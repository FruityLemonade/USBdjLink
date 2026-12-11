#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Check USB+PC, two export selections, BACK and normal CDJ-850 source buttons.

Needs a cdj-850-mods checkout (CDJ_MODS, default ../cdj-850-mods) and a
cdj-850-emulator checkout (CDJ_EMULATOR or CDJ850_EMU_DIR, default
../cdj-850-emulator).
"""

import argparse
from contextlib import contextmanager, nullcontext
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]


def checkout(env, default, marker, what):
    """Find a sibling checkout (env var, else ../<default>) or exit with a clear message."""
    path = Path(os.environ.get(env) or ROOT.parent / default).expanduser().resolve()
    if not (path / marker).exists():
        sys.exit(f"{what} not found at {path} (no {marker}). Clone it next to this "
                 f"repository or set {env} to its path.")
    return path


# cdj-850-mods: the usbb_* firmware mods, patch_main.py and tools/trace_block_layer.py.
MODS = checkout("CDJ_MODS", "cdj-850-mods", "tools/trace_block_layer.py", "cdj-850-mods checkout")
# cdj-850-emulator: QEMU, scripts/ and the .venv. CDJ850_EMU_DIR is the older name.
EMU = checkout("CDJ_EMULATOR" if os.environ.get("CDJ_EMULATOR") else "CDJ850_EMU_DIR",
               "cdj-850-emulator", "scripts/debug/cdj850_trace.py", "cdj-850-emulator checkout")
sys.path[:0] = [str(MODS / "tools")] + [str(EMU / "scripts" / subdir) for subdir in ("debug", "run")]
import cdj850_trace as tr  # noqa: E402
import cdj_panelsock  # noqa: E402
import trace_block_layer as tbl  # noqa: E402

USB_MODE = 0x0CEE505C
PC_DISPLAY = 0x0C1E109F
USB_MOUNTED = 0x0CE6D147
TICK_MS = 0x0CE49F54
OFF, LIST, MOUNTED = 1, 3, 0
DRIVE_ONE, DRIVE_TWO = "EXPORT ONE", "EXPORT TWO"
SECOND_TITLE = "SECOND104"


def free_udp_port():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Deck(tr.Deck):
    def __init__(self, args, image, port, script, extra_env=None):
        self.limit = args.limit
        self.symbols = tbl.payload_symbols(args.map)
        env = {"CDJ_USBF_HOST": str(port), **(extra_env or {})}
        super().__init__(image, script=script, flash=args.flash, extra_env=env)
        self.keysock = env.get("CDJ_PANEL_KEYSOCK", self.keysock)

    def link(self, name):
        return self.rw(self.symbols[f"usbb_link_{name}"])

    def wait(self, description, predicate):
        deadline = time.monotonic() + self.limit
        while time.monotonic() < deadline and self.p.poll() is None:
            if predicate():
                return
            time.sleep(0.1)
        raise TimeoutError(description)

    def display(self, *text, start=0):
        index, line = self.wait_line("display mode", *text, timeout=self.limit, start=start)
        return index + 1, line

    def wait_for_library(self):
        # The database replaces the first root screen as it finishes loading.
        started = self.rw(TICK_MS)
        self.wait("library ready", lambda: self.rw(TICK_MS) - started >= 1400)

    def turn(self, steps):
        cdj_panelsock.send(self.keysock, f"3:{steps}:0:rot")

    def press(self, key):
        started = self.rw(TICK_MS)
        self.key(key, 300)
        self.wait(f"{key} release", lambda: self.rw(TICK_MS) - started >= 400)

    def chord(self):
        started = self.rw(TICK_MS)
        cdj_panelsock.send(self.keysock, "0x16:3:300:or")  # USB and PC on one frame.
        self.wait("USB+PC release", lambda: self.rw(TICK_MS) - started >= 400)


@contextmanager
def boot(args, image, port, script="", *, usb_a=False, extra_env=None, icount=None):
    popen = tr.subprocess.Popen
    def launch(command, **kw):
        if not usb_a:
            command = tbl.drop_stick(command)
        if icount is not None:
            i = command.index("-icount")
            if icount is False:
                del command[i:i + 2]
            else:
                command[i + 1] = icount
        return popen(command, **kw)

    wrapper = nullcontext() if usb_a and icount is None else patch.object(
        tr.subprocess, "Popen", launch)
    with wrapper:
        deck = Deck(args, image, port, script, extra_env)
    try:
        with deck:
            yield deck
    except Exception:
        lines = [line for line in deck.lines if "display mode" in line or "usb host" in line]
        print("\n".join(lines[-20:]), file=sys.stderr)
        raise


def check_stock(args, image):
    port = free_udp_port()
    with boot(args, image, port) as deck:
        deck.wait("boot with USB-A empty", lambda: deck.rw(TICK_MS) >= 8000)
        assert deck.rw(USB_MODE) == 1 and deck.link("status") == OFF
        print("PASS boot stays in USB host mode with USB-A empty", flush=True)

        deck.press("link")  # The panel socket uses LINK for PC.
        deck.wait("stock PC mode", lambda: deck.rw(USB_MODE) == 2 and deck.rb(PC_DISPLAY))
        assert deck.link("status") == OFF
        print("PASS PC alone enters stock PC mode", flush=True)

    with boot(args, image, port, usb_a=True) as deck:
        deck.wait("USB-A stick mounted", lambda: deck.rb(USB_MOUNTED))
        deck.press("usb")
        start, _ = deck.display("[.ARTIST.]", "[.TRACK.]")
        assert deck.rw(USB_MODE) == 1 and deck.link("status") == OFF
        print("PASS USB alone opens the stock USB-A browser", flush=True)

        deck.chord()
        deck.display("[NO DEVICE]", start=start)
        deck.wait("USB-A stick unmounted for the link",
                  lambda: deck.rw(USB_MODE) == 2 and not deck.rb(USB_MOUNTED))
        deck.press("usb")
        deck.wait("USB-A stick remounted after leaving the link",
                  lambda: deck.rw(USB_MODE) == 1 and deck.link("status") == OFF
                  and deck.rb(USB_MOUNTED))
        print("PASS leaving link mode remounts a stick still inserted at USB-A", flush=True)


def play_export(deck, source, title, start, play_secs):
    deck.press("enter")
    start, _ = deck.display("tag=25/02/03", "[.ARTIST.]", "[.TRACK.]", start=start)
    assert deck.link("drive") == source and deck.link("status") == MOUNTED
    deck.wait_for_library()
    deck.turn(2)
    start, _ = deck.display("tag=01/02/27", "[.TRACK.]", start=start)

    # Prove that BACK from inside an export still goes up one stock level.
    deck.press("enter")
    start, _ = deck.display(f"[{title}]", start=start)
    deck.press("back")
    start, line = deck.display("[.ARTIST.]", "[.TRACK.]", start=start)
    assert deck.link("drive") == source and deck.link("status") == MOUNTED

    # The stock browser may restore the category cursor to TRACK or ARTIST.
    if "tag=25/02/03" in line:
        deck.turn(2)
        start, _ = deck.display("tag=01/02/27", "[.TRACK.]", start=start)
    deck.press("enter")
    start, _ = deck.display(f"[{title}]", start=start)
    deck.press("enter")
    deck.wait(f"{title} playing", lambda: deck.rb(tbl.STATE_USB) == 3)
    start, _ = deck.display("mode=0x0a", f"[{title}]", start=start)
    started = deck.rw(TICK_MS)
    deck.wait(f"{title} sustained playback",
              lambda: deck.rw(TICK_MS) - started >= play_secs * 1000)
    assert deck.rb(tbl.STATE_USB) == 3
    print(f"PASS selected drive {source} and played {title}", flush=True)
    return start


def check_link(args, first, second, log_path):
    port = free_udp_port()
    bridge = None
    with log_path.open("w") as log:
        def serve(one, two):
            return subprocess.Popen(
                [args.bridge, "link", "--port", str(port),
                 "--drive", one, "--drive", two],
                stdout=log, stderr=subprocess.STDOUT,
            )

        try:
            with boot(args, first, port, args.script) as deck:
                start, _ = deck.display("[NO DEVICE]")
                assert deck.link("drive") == 0
                bridge = serve(f"{DRIVE_ONE}={first}", f"{DRIVE_TWO}={second}")
                start, _ = deck.display("tag=25/02/03", f"[{DRIVE_ONE}]", f"[{DRIVE_TWO}]", start=start)
                assert deck.link("drives") == 2 and deck.link("status") == LIST
                print("PASS USB+PC opens the two-drive list when the bridge connects", flush=True)
                deck.turn(1)
                start, _ = deck.display("tag=01/26/03", f"[{DRIVE_TWO}]", start=start)
                start = play_export(deck, 2, SECOND_TITLE, start, args.play_secs)

                deck.press("browse")
                start, _ = deck.display("mode=0x01", start=start)
                for _ in range(3):
                    deck.press("back")
                    start, line = deck.display("mode=0x01", start=start)
                    if f"[{DRIVE_ONE}]" in line and f"[{DRIVE_TWO}]" in line:
                        break
                else:
                    raise AssertionError("BACK did not return to the drive list")
                assert deck.link("drive") == 0 and deck.link("status") == LIST
                print("PASS BACK at the export root restores the drive list", flush=True)

                deck.turn(-1)
                start, _ = deck.display("tag=25/02/03", f"[{DRIVE_ONE}]", start=start)
                play_export(deck, 1, args.title, start, args.play_secs)
                for counter in ("timeouts", "errors", "rx_bad", "mount_error"):
                    assert deck.link(counter) == 0, f"nonzero link counter {counter}"

                deck.press("usb")
                deck.wait("return to USB-A host mode",
                          lambda: deck.rw(USB_MODE) == 1 and deck.link("status") == OFF)
                assert deck.link("drive") == 0
                print("PASS USB alone leaves link mode and restores USB-A", flush=True)

                start = len(deck.lines)
                deck.press("link")
                deck.wait("stock PC mode after the link exits",
                          lambda: deck.rw(USB_MODE) == 2 and deck.rb(PC_DISPLAY))
                deck.wait_line("usb host: deck 08e4:0157 configured", start=start, timeout=args.limit)
                start = len(deck.lines)
                deck.chord()
                start, _ = deck.display(f"[{DRIVE_ONE}]", f"[{DRIVE_TWO}]", start=start)
                print("PASS USB+PC can re-enumerate from stock PC mode", flush=True)

                deck.press("enter")
                deck.display("[.ARTIST.]", "[.TRACK.]", start=start)
                assert deck.link("drive") == 1
                bridge.terminate()
                bridge.wait(timeout=5)
                start = len(deck.lines)
                bridge = serve(f"NEW FIRST={second}", f"NEW SECOND={first}")
                deck.display("[NEW FIRST]", "[NEW SECOND]", start=start)
                assert deck.link("drive") == 0 and deck.link("status") == LIST
                print("PASS a replacement bridge detaches the old drive and refreshes the list", flush=True)

                deck.chord()
                deck.wait("USB+PC exits link mode",
                          lambda: deck.rw(USB_MODE) == 1 and deck.link("status") == OFF)
                print("PASS a second USB+PC gesture restores USB-A", flush=True)
        finally:
            if bridge is not None:
                bridge.terminate()
                bridge.wait(timeout=5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flash", required=True, help="flash image with the usbb_link mods")
    parser.add_argument("--map", required=True, help="matching payload map")
    parser.add_argument("--stick", type=Path, help="optional first export image")
    parser.add_argument("--second", type=Path, help=f"optional second export with {SECOND_TITLE}")
    parser.add_argument("--title", default="GRID128", help="first title in the first export's TRACK list")
    parser.add_argument("--script", default="6000:usb:300,6050:pc:300",
                        help="panel script to activate USB link mode")
    parser.add_argument("--play-secs", type=float, default=2, help="guest seconds of sustained playback")
    parser.add_argument("--limit", type=float, default=60, help="host seconds per wait")
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"))
    parser.add_argument("--check", choices=("all", "link", "stock"), default="all")
    args = parser.parse_args()

    with tempfile.TemporaryDirectory(prefix="usbdjlink-check-") as work:
        first = args.stick or tr.build_stick(Path(work) / "first.img")
        if args.check in ("all", "stock"):
            check_stock(args, first)
        if args.check in ("all", "link"):
            second = args.second or tr.build_stick(Path(work) / "second.img", {
                "device_name": "LINKTWO", "playlist": "Second",
                "tracks": [{"title": SECOND_TITLE, "bpm": 104, "first_downbeat": 0,
                            "bars": 36, "memory_cues": [3, 7], "hot_cues": [2, 5]}],
            })
            log_path = Path(work) / "bridge.log"
            try:
                check_link(args, first, second, log_path)
            except Exception:
                print(log_path.read_text(errors="replace")[-3000:], file=sys.stderr)
                raise


if __name__ == "__main__":
    main()
