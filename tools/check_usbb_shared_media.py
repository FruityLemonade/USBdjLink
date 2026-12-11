#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Verify live played markers and memory cues/loops across two CDJ-850s."""

import argparse
from contextlib import ExitStack
import hashlib
from pathlib import Path
import shutil
import struct
import subprocess

from check_usbb_link import ROOT, TICK_MS, boot, free_udp_port, tbl
from check_usbb_phase import load, PLAY_FRAME

DRIVE, TITLE = "SHARED FIXTURE", "GRID128"
MEMORY = 0x0CE649D4
CUE_FRAME = 0x0CE6D158
LOOP_ACTIVE = 0x0CE6D0ED
LOOP_IN = 0x0C7F6498


def cues(deck):
    rows = struct.iter_unpack(">9I", deck.dump(MEMORY, 11 * 36))
    result = set()
    for flags, _, _, start, end, *_ in rows:
        if flags == 0xFFFFFFFF:
            break
        result.add((flags & 1, start, end if flags & 1 else 0))
    return result


def recall(deck, cue):
    for _ in range(10):
        deck.press("call_next")
        if deck.rb(tbl.STATE_USB) == 6 and deck.rw(CUE_FRAME) == cue[1]:
            deck.wait("recalled position ready",
                      lambda: deck.rw(PLAY_FRAME) == cue[1]
                      and deck.rb(LOOP_ACTIVE) == cue[0]
                      and (not cue[0] or deck.rw(LOOP_IN) == cue[1]))
            return
    raise AssertionError(f"Unable to recall {cue}")


def partition_offset(image):
    data = Path(image).read_bytes()[:512]
    boot = data[0] in (0xEB, 0xE9) and data[11:13] == b"\x00\x02"
    if boot or data[510:512] != b"\x55\xaa":
        return 0
    for index in range(4):
        entry = data[446 + 16 * index:446 + 16 * (index + 1)]
        if entry[4]:
            return struct.unpack_from("<I", entry, 8)[0] * 512
    return 0


def files(image):
    from pyfatfs.PyFatFS import PyFatFS

    fs = PyFatFS(str(image), read_only=True, offset=partition_offset(image))
    result = {}

    def walk(path):
        for info in fs.scandir(path):
            full = path.rstrip("/") + "/" + info.name
            if info.is_dir:
                walk(full)
            else:
                result[full] = fs.getbytes(full)

    walk("/")
    return result


def find_anlz(all_files, title):
    matches = [
        path for path, data in all_files.items()
        if path.upper().endswith(".DAT") and title.encode("utf-16-be") in data
    ]
    assert len(matches) == 1, matches
    return matches[0]


def memory_cues(data):
    assert struct.unpack_from(">I", data, 8)[0] == len(data), "PMAI total does not match"
    offset = struct.unpack_from(">I", data, 4)[0]
    while offset + 12 <= len(data):
        tag = data[offset:offset + 4]
        header, length = struct.unpack_from(">II", data, offset + 4)
        if length == 0:
            break
        if tag == b"PCOB" and struct.unpack_from(">I", data, offset + 12)[0] == 0:
            count = struct.unpack_from(">H", data, offset + 18)[0]
            cursor = offset + header
            result = set()
            for _ in range(count):
                typ = data[cursor + 0x1C]
                divisor = struct.unpack_from(">H", data, cursor + 0x1E)[0]
                time = struct.unpack_from(">I", data, cursor + 0x20)[0]
                end = struct.unpack_from(">I", data, cursor + 0x24)[0]
                frames = lambda units: units * 75 // divisor
                result.add((1 if typ == 2 else 0, frames(time),
                            frames(end) if typ == 2 else 0))
                cursor += struct.unpack_from(">I", data, cursor + 8)[0]
            return result
        offset += length
    return set()


def close_cues(left, right):
    remaining = list(right)
    for cue in left:
        for index, other in enumerate(remaining):
            if (cue[0] == other[0] and abs(cue[1] - other[1]) <= 1
                    and (not cue[0] or abs(cue[2] - other[2]) <= 1)):
                remaining.pop(index)
                break
        else:
            return False
    return not remaining


def check(args):
    ports = [free_udp_port()]
    while len(ports) < 2:
        port = free_udp_port()
        if port != ports[0]:
            ports.append(port)
    args.work_dir.mkdir(parents=True, exist_ok=True)
    source_image = args.stick
    args.stick = args.work_dir / "stick.img"
    shutil.copyfile(source_image, args.stick)
    with args.stick.open("rb") as stream:
        original = hashlib.file_digest(stream, "sha256").digest()
    before_image = args.work_dir / "before.img"
    shutil.copyfile(args.stick, before_image)
    with (args.work_dir / "bridge.log").open("w") as log, ExitStack() as stack:
        bridge = subprocess.Popen(
            [args.bridge, "link", "--port", str(ports[0]), "--port", str(ports[1]),
             "--drive", f"{DRIVE}={args.stick}"],
            stdout=log, stderr=subprocess.STDOUT,
        )
        stack.callback(bridge.wait, 5)
        stack.callback(bridge.terminate)
        first = stack.enter_context(boot(
            args, args.stick, ports[0], "6000:usb:300,6050:pc:300",
            icount=args.icount,
            extra_env={"CDJ_PANEL_KEYSOCK": f"shared-deck-{ports[0]}",
                       "CDJ850_SCIF1_CAPTURE": str(args.work_dir / "deck-1.scif1")},
        ))
        load(first, DRIVE, TITLE)
        started = first.rw(TICK_MS)
        second = stack.enter_context(boot(
            args, args.stick, ports[1], "6000:usb:300,6050:pc:300",
            icount=args.icount,
            extra_env={"CDJ_PANEL_KEYSOCK": f"shared-deck-{ports[1]}",
                       "CDJ850_SCIF1_CAPTURE": str(args.work_dir / "deck-2.scif1")},
        ))
        load(second, DRIVE, TITLE)
        decks = [first, second]
        second.press("play")
        second.wait("second deck paused", lambda: second.rb(tbl.STATE_USB) != 3)
        initial = cues(first)
        assert cues(second) == initial

        first.press("beat_4")
        first.wait("first deck looping", lambda: first.rb(tbl.STATE_USB) == 4)
        first.press("memory")
        first.wait("loop stored locally", lambda: len(cues(first)) == len(initial) + 1)
        loop, = cues(first) - initial
        assert loop[0] == 1 and loop[2] > loop[1]
        second.wait("remote loop appears while loaded", lambda: cues(second) == initial | {loop})
        recall(second, loop)
        print("PASS a new loop appears and can be recalled on the other deck", flush=True)

        second.press("delete")
        second.wait("loop removed locally", lambda: cues(second) == initial)
        first.wait("remote delete removes the loop", lambda: cues(first) == initial)
        print("PASS deleting the recalled loop removes it from both decks", flush=True)

        # A keeps playing its active loop. B stays paused with the list open.
        index = len(second.lines)
        second.press("browse")
        index, _ = second.display(f"[{TITLE}]", start=index)
        assert second.rb(tbl.STATE_USB) != 3
        first.wait("60 seconds of playback", lambda: first.rw(TICK_MS) - started >= 61_000)
        second.display(f"[*{TITLE}]", start=index)
        print("PASS the played marker updates the already-open browser after 60 seconds", flush=True)

        # Save a point cue from a paused frame distinct from the original entries.
        first.press("reloop")
        first.wait("first deck exits its active loop", lambda: first.rb(tbl.STATE_USB) == 3)
        first.wait("play past the loop", lambda: first.rw(PLAY_FRAME) > loop[2] + 30)
        first.press("play")
        first.press("cue")
        # CUE_FRAME only follows a called memory cue. Setting the cue while
        # paused also moves the loop-in point, so that shows the new cue.
        first.wait("new cue point settled",
                   lambda: first.rb(tbl.STATE_USB) == 6 and first.rw(LOOP_IN) > loop[2])
        first.press("memory")
        first.wait("point stored locally", lambda: len(cues(first)) == len(initial) + 1)
        point, = cues(first) - initial
        assert point[0] == 0 and point[1] > loop[2]
        second.wait("remote point appears", lambda: cues(second) == initial | {point})
        second.press("browse")
        recall(second, point)
        print("PASS a new point cue appears and can be recalled on the other deck", flush=True)

        for deck in decks:
            for counter in ("timeouts", "errors", "rx_bad", "mount_error"):
                assert deck.link(counter) == 0, f"nonzero link counter {counter}"
        final_cues = cues(first)

    before_files = files(before_image)
    after_files = files(args.stick)
    changed = {
        path for path in set(before_files) | set(after_files)
        if before_files.get(path) != after_files.get(path)
    }
    anlz = find_anlz(after_files, TITLE)
    # The first deck played past 60 seconds, so the bridge also appended the
    # set History to export.pdb, and nothing else.
    from check_usbb_history import PDB, history
    assert changed == {anlz, PDB}, changed
    assert history(before_image) == [], history(before_image)
    played = history(args.stick)
    assert len(played) == 1 and played[0][:2] == ("HISTORY 001", 1), played
    persisted = memory_cues(after_files[anlz])
    assert close_cues(final_cues, persisted) and close_cues(persisted, final_cues), (
        final_cues, persisted)
    assert hashlib.sha256(args.stick.read_bytes()).digest() != original
    print("PASS the source image changed only in the track ANLZ, which holds the final cues,"
          " and in the export.pdb History",
          flush=True)

    port = free_udp_port()
    with (args.work_dir / "restart-bridge.log").open("w") as log:
        restart_bridge = subprocess.Popen(
            [args.bridge, "link", "--port", str(port),
             "--drive", f"{DRIVE}={args.stick}"],
            stdout=log, stderr=subprocess.STDOUT,
        )
        try:
            with boot(args, args.stick, port, "6000:usb:300,6050:pc:300",
                      icount=args.icount,
                      extra_env={"CDJ_PANEL_KEYSOCK": f"restart-deck-{port}"}) as deck:
                load(deck, DRIVE, TITLE)
                loaded = cues(deck)
                assert close_cues(loaded, final_cues) and close_cues(final_cues, loaded), (
                    loaded, final_cues)
                persisted_point = next(
                    cue for cue in loaded if cue[0] == 0 and abs(cue[1] - point[1]) <= 1)
                recall(deck, persisted_point)
        finally:
            restart_bridge.terminate()
            restart_bridge.wait(timeout=5)
    print("PASS the persisted point and the other cues survive a bridge restart", flush=True)

    read_only = args.work_dir / "read-only.img"
    shutil.copyfile(source_image, read_only)
    read_only.chmod(0o444)
    read_only_hash = hashlib.sha256(read_only.read_bytes()).digest()
    port = free_udp_port()
    with (args.work_dir / "read-only-bridge.log").open("w") as log:
        read_only_bridge = subprocess.Popen(
            [args.bridge, "link", "--port", str(port),
             "--drive", f"{DRIVE}={read_only}"],
            stdout=log, stderr=subprocess.STDOUT,
        )
        try:
            with boot(args, read_only, port, "6000:usb:300,6050:pc:300",
                      icount=args.icount,
                      extra_env={"CDJ_PANEL_KEYSOCK": f"read-only-deck-{port}"}) as deck:
                load(deck, DRIVE, TITLE)
                deck.wait("read-only deck ready",
                          lambda: deck.rb(tbl.STATE_USB) in (3, 6))
                initial = cues(deck)
                # As on USB-A, MEMORY stores a cue point you set, not the
                # playing position: pause later in the track and set CUE.
                deck.wait("read-only deck plays on", lambda: deck.rw(PLAY_FRAME) > 300)
                deck.press("play")
                deck.press("cue")
                deck.wait("read-only cue point set",
                          lambda: deck.rb(tbl.STATE_USB) == 6 and deck.rw(LOOP_IN) > 300)
                deck.press("memory")
                deck.wait("read-only cue shared locally",
                          lambda: len(cues(deck)) == len(initial) + 1)
        finally:
            read_only_bridge.terminate()
            read_only_bridge.wait(timeout=5)
    assert hashlib.sha256(read_only.read_bytes()).digest() == read_only_hash
    log_text = (args.work_dir / "read-only-bridge.log").read_text()
    assert "source is read-only" in log_text, log_text[-1000:]
    read_only.chmod(0o644)
    print("PASS a read-only source shares the edit live and stays byte-identical", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flash", required=True)
    parser.add_argument("--map", required=True)
    parser.add_argument("--stick", type=Path, required=True, help=f"export with a {TITLE} track")
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"))
    parser.add_argument("--limit", type=float, default=120, help="host seconds per wait")
    parser.add_argument("--icount", default="shift=4,sleep=off")
    parser.add_argument("--work-dir", type=Path, required=True)
    check(parser.parse_args())
