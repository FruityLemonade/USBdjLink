#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Verify live played markers and memory cues/loops across two CDJ-850s."""

import argparse
from contextlib import ExitStack
import hashlib
from pathlib import Path
import struct
import subprocess

from check_usbb_link import ROOT, TICK_MS, boot, free_udp_port, tbl
from check_usbb_phase import PLAY_FRAME, load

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


def check(args):
    ports = [free_udp_port()]
    while len(ports) < 2:
        port = free_udp_port()
        if port != ports[0]:
            ports.append(port)
    with args.stick.open("rb") as stream:
        original = hashlib.file_digest(stream, "sha256").digest()
    args.work_dir.mkdir(parents=True, exist_ok=True)
    with (args.work_dir / "bridge.log").open("w") as log, ExitStack() as stack:
        bridge = subprocess.Popen(
            [args.bridge, "link", "--port", str(ports[0]), "--port", str(ports[1]),
             "--drive", f"{DRIVE}={args.stick}"],
            stdout=log, stderr=subprocess.STDOUT,
        )
        stack.callback(bridge.wait, 5)
        stack.callback(bridge.terminate)
        decks = []
        for index, port in enumerate(ports, 1):
            deck = stack.enter_context(boot(
                args, args.stick, port, "6000:usb:300,6050:pc:300",
                icount=args.icount,
                extra_env={"CDJ_PANEL_KEYSOCK": f"shared-deck-{port}",
                           "CDJ850_SCIF1_CAPTURE": str(args.work_dir / f"deck-{index}.scif1")},
            ))
            decks.append(deck)
        first, second = decks
        load(first, DRIVE, TITLE)
        started = first.rw(TICK_MS)
        load(second, DRIVE, TITLE)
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
        first.wait("new cue point settled", lambda: first.rw(CUE_FRAME) > loop[2])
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
    with args.stick.open("rb") as stream:
        assert hashlib.file_digest(stream, "sha256").digest() == original
    print("PASS both decks completed without link errors and the source image hash stayed identical",
          flush=True)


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
