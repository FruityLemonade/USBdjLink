#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Trace the CDJ-850 USB storage block layer in the emulator (MAIN 1.13, stock flash).

Boots a deck with a rekordbox test stick in USB-A, sets gdbstub breakpoints on the
driver dispatcher (vol+0x18), the SCSI read/write and the mount calls, loads the
first track, lets it play, and writes a JSON summary. See docs/cdj850-block-layer.md.

With --map (the payload map of a `usbb_ramdisk` flash, given with --flash and usually
--no-stick) the breakpoint goes on the payload driver instead of the stock dispatcher,
and the mod's status and counters are read at the end.

  CDJ850_EMU_DIR=~/Documents/cdj-nxs2 \
    $CDJ850_EMU_DIR/.venv/bin/python tools/trace_block_layer.py [--stick IMG] [--out JSON]
    [--flash FLASH --no-stick --map PAYLOAD.map]
"""
import argparse
import collections
import json
import os
import socket
import sys
import time
from pathlib import Path

EMU = Path(os.environ.get("CDJ850_EMU_DIR", Path.home() / "Documents" / "cdj-nxs2")).resolve()
sys.path.insert(0, str(EMU / "scripts" / "debug"))
import cdj850_trace as tr  # noqa: E402

DISPATCH = 0x0C01D2BC   # driver at vol+0x18: (vol, cmd, sector, buf, count on stack)
SCSI_READ = 0x0C01D612  # (lun, buf, lba, count)
SCSI_WRITE = 0x0C01D674
ATTACH = 0x0C01CC54     # usbh_msc_attach_drive
REGISTER = 0x0C10E094   # (letter, type, r6, r7)
NOTIFY = 0x0C10DB3A
STATE_USB = 0x0CE6D25F  # player state of source 2 (3 = playing)
NAMES = {DISPATCH: "dispatch", SCSI_READ: "scsi_read", SCSI_WRITE: "scsi_write",
         ATTACH: "attach", REGISTER: "register", NOTIFY: "notify"}


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def payload_symbols(path):
    syms = {}
    for line in open(path):
        parts = line.split()
        if len(parts) == 2 and not line.startswith("#"):
            syms[parts[1].lstrip("_")] = int(parts[0], 16)
    return syms


def drop_stick(args):
    """Popen wrapper body: the deck's QEMU command line without the USB-A stick."""
    out, skip = [], 0
    for i, x in enumerate(args):
        if skip:
            skip -= 1
            continue
        if x in ("-drive", "-device") and i + 1 < len(args) and "usbstk" in args[i + 1]:
            skip = 1
            continue
        out.append(x)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--stick", help="FAT image; built with the trace recipe when missing")
    ap.add_argument("--out", default="block_layer_trace.json")
    ap.add_argument("--play-secs", type=float, default=20, help="host seconds to watch playback")
    ap.add_argument("--limit", type=float, default=600, help="host seconds before giving up")
    ap.add_argument("--flash", help="flash image to boot (default: the stock one)")
    ap.add_argument("--no-stick", action="store_true", help="boot with USB-A empty")
    ap.add_argument("--map", help="payload map of a usbb_ramdisk build")
    a = ap.parse_args()

    names = dict(NAMES)
    syms = payload_symbols(a.map) if a.map else {}
    driver = syms.get("usbb_ramdisk_driver", DISPATCH)
    if driver != DISPATCH:
        del names[DISPATCH]
        names[driver] = "dispatch"
    if a.no_stick:
        popen = tr.subprocess.Popen
        tr.subprocess.Popen = lambda args, **kw: popen(drop_stick(args), **kw)

    stick = Path(a.stick or "/tmp/usbdjlink-trace-stick.img")
    if not stick.exists():
        print("building", stick, flush=True)
        tr.build_stick(stick)

    events = []
    port = free_port()
    log = open(Path(a.out).with_suffix(".qemu.log"), "w")
    with tr.Deck(stick, flash=a.flash, gdb_port=port, log=log) as d:
        g = tr.Gdb(port)
        for addr in names:
            assert g.cmd("Z0,%x,2" % addr) == "OK", hex(addr)
        g._send("c")
        start = time.monotonic()
        playing_at = None
        while time.monotonic() - start < a.limit:
            try:
                reply = g._recv(timeout=1.0)
            except socket.timeout:
                if d.rb(STATE_USB) == 3 and playing_at is None:
                    playing_at = time.monotonic()
                    print("playing", round(playing_at - start, 1), "s", flush=True)
                if playing_at and time.monotonic() - playing_at > a.play_secs:
                    break
                continue
            if not reply.startswith(("T", "S")):
                print("stub:", reply, flush=True)
                break
            r = g.regs()
            pc = r["pc"]
            ev = {"t": round(time.monotonic() - start, 3), "fn": names.get(pc, hex(pc)),
                  "pr": "%08x" % r["pr"], "r4": "%08x" % r["r4"], "r5": r["r5"],
                  "r6": r["r6"], "r7": r["r7"], "state": None}
            if pc == driver:
                ev["count"] = int.from_bytes(g.mem(r["r15"], 4), "big") & 0xFFFF
            if pc == REGISTER:
                ev["letter"] = chr(r["r4"] & 0xFF)
            events.append(ev)
            if pc in names:
                # QEMU's stub stops again on the same breakpoint after "c": lift it, step, re-arm
                g.cmd("z0,%x,2" % pc)
                g.cmd("s")
                g.cmd("Z0,%x,2" % pc)
            g._send("c")
        g.stop()
        state = d.rb(STATE_USB)
        counters = {k: int.from_bytes(g.mem(v, 4), "big") for k, v in syms.items()
                    if k.startswith("usbb_ramdisk_") and k != "usbb_ramdisk_image_end"
                    and v >= syms.get("usbb_ramdisk_image_end", 1 << 32)}
        if counters.get("usbb_ramdisk_status", 0) >= 1 << 31:
            counters["usbb_ramdisk_status"] -= 1 << 32
        g.detach()

    reads = [e for e in events if e["fn"] == "scsi_read"]
    writes = [e for e in events if e["fn"] == "scsi_write"]
    disp = [e for e in events if e["fn"] == "dispatch"]
    via_dispatch_pr = "0c01d0e4"  # 0x0C01D0D6: jsr @r2 at 0x0C01D0E0 -> pr = +4
    summary = {
        "final_state": state,
        "ramdisk": counters,
        "events": len(events),
        "dispatch_cmds": collections.Counter(e["r5"] for e in disp),
        "dispatch_callers": collections.Counter(e["pr"] for e in disp),
        "scsi_read_callers": collections.Counter(e["pr"] for e in reads),
        "scsi_write_callers": collections.Counter(e["pr"] for e in writes),
        "scsi_reads_outside_dispatch": [e for e in reads if e["pr"] != via_dispatch_pr],
        "read_counts": collections.Counter(e["r7"] for e in reads),
        "mount": [e for e in events if e["fn"] in ("attach", "register", "notify")],
    }
    Path(a.out).write_text(json.dumps({"summary": summary, "events": events}, indent=1))
    print(json.dumps(summary, indent=1)[:6000])


if __name__ == "__main__":
    main()
