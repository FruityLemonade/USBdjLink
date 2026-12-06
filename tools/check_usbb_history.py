#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Verify that the bridge writes a link deck's plays into export.pdb History."""

import argparse
import shutil
import struct
import subprocess
from pathlib import Path

from check_usbb_link import ROOT, TICK_MS, boot, free_udp_port, tbl
from check_usbb_phase import load
from check_usbb_shared_media import DRIVE, TITLE, files

PDB = "/PIONEER/rekordbox/export.pdb"
HISTORY_PLAYLISTS, HISTORY_ENTRIES = 11, 12


def rows(pdb, table):
    """Return the present rows of one DeviceSQL table as byte strings."""
    size, count = struct.unpack_from("<II", pdb, 4)
    for index in range(count):
        kind, _, first, last = struct.unpack_from("<IIII", pdb, 0x1C + 16 * index)
        if kind == table:
            break
    else:
        raise AssertionError(f"no table {table}")
    result, page = [], first
    while True:
        base = page * size
        flags = pdb[base + 0x1B]
        if not flags & 0x40:
            packed = int.from_bytes(pdb[base + 0x18:base + 0x1B], "little")
            offsets = packed & 0x1FFF
            for row in range(offsets):
                group, slot = divmod(row, 16)
                end = base + size - group * 0x24
                present = struct.unpack_from("<H", pdb, end - 4)[0]
                if present >> slot & 1:
                    offset = struct.unpack_from("<H", pdb, end - 6 - 2 * slot)[0]
                    result.append(pdb[base + 0x28 + offset:base + 0x28 + offset + 64])
        if page == last:
            return result
        page = struct.unpack_from("<I", pdb, base + 0x0C)[0]


def history(image):
    pdb = files(image)[PDB]
    playlists = {}
    for row in rows(pdb, HISTORY_PLAYLISTS):
        number = struct.unpack_from("<I", row)[0]
        length = (row[4] >> 1) - 1
        playlists[number] = row[5:5 + length].decode()
    entries = sorted(
        (playlists[playlist], index, track)
        for track, playlist, index in (struct.unpack_from("<III", row)
                                       for row in rows(pdb, HISTORY_ENTRIES)))
    return entries


def play(args, image, log_name):
    port = free_udp_port()
    log_path = args.work_dir / log_name
    with log_path.open("w") as log:
        bridge = subprocess.Popen(
            [args.bridge, "link", "--port", str(port), "--drive", f"{DRIVE}={image}"],
            stdout=log, stderr=subprocess.STDOUT)
        try:
            with boot(args, image, port, "6000:usb:300,6050:pc:300", icount=args.icount,
                      extra_env={"CDJ_PANEL_KEYSOCK": f"history-deck-{port}"}) as deck:
                load(deck, DRIVE, TITLE)
                started = deck.rw(TICK_MS)
                deck.wait("bridge records the play",
                          lambda: "HISTORY" in log_path.read_text() or "cannot save History" in log_path.read_text()
                          or deck.rw(TICK_MS) - started > args.play * 1000)
                for counter in ("timeouts", "errors", "rx_bad", "mount_error"):
                    assert deck.link(counter) == 0, f"nonzero link counter {counter}"
                played = (deck.rw(TICK_MS) - started) / 1000
        finally:
            bridge.terminate()
            bridge.wait(timeout=5)
    text = log_path.read_text()
    assert "HISTORY" in text, text[-2000:]
    print(f"  recorded after {played:.1f} s of playback", flush=True)
    return text


def check(args):
    args.work_dir.mkdir(parents=True, exist_ok=True)
    image = args.work_dir / "stick.img"
    shutil.copyfile(args.stick, image)
    before = files(image)
    assert history(image) == [], history(image)

    text = play(args, image, "bridge-1.log")
    assert "HISTORY 001 entry 1 is track" in text, text[-2000:]
    first = history(image)
    assert len(first) == 1 and first[0][:2] == ("HISTORY 001", 1), first
    after = files(image)
    changed = {p for p in set(before) | set(after) if before.get(p) != after.get(p)}
    assert changed == {PDB}, changed
    print(f"PASS a link deck's play lands in export.pdb as {first}", flush=True)

    text = play(args, image, "bridge-2.log")
    assert "HISTORY 002 entry 1 is track" in text, text[-2000:]
    second = history(image)
    assert second == first + [("HISTORY 002", 1, first[0][2])], second
    print("PASS a new bridge run starts HISTORY 002 and keeps HISTORY 001", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flash", required=True)
    parser.add_argument("--map", required=True)
    parser.add_argument("--stick", type=Path, required=True, help=f"export with a {TITLE} track")
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"))
    parser.add_argument("--limit", type=float, default=240, help="host seconds per wait")
    parser.add_argument("--play", type=float, default=150, help="guest seconds to wait for History")
    parser.add_argument("--icount", default="shift=4,sleep=off")
    parser.add_argument("--work-dir", type=Path, required=True)
    check(parser.parse_args())
