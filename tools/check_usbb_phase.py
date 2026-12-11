#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Verify the INFO Page 2 phase meter on two decks connected to one bridge."""

import argparse
from contextlib import ExitStack
from pathlib import Path
import subprocess
import sys
import tempfile

from check_usbb_link import ROOT, boot, free_udp_port, tbl, tr

TITLE = "GRID128"
DRIVE = "PHASE FIXTURE"
PLAY_FRAME = 0x0C7F647C
INFO_CURSOR = 0x0CE6D1E4


def load(deck, drive=DRIVE, title=TITLE, *, start=0):
    start, _ = deck.display(f"[{drive}]", start=start)
    deck.press("enter")
    start, line = deck.display("[.ARTIST.]", "[.TRACK.]", start=start)
    deck.wait_for_library()
    if "tag=25/02/03" in line:
        deck.turn(2)
        start, _ = deck.display("tag=01/02/27", "[.TRACK.]", start=start)
    deck.press("enter")
    start, _ = deck.display(f"[{title}]", start=start)
    deck.press("enter")
    deck.wait("track playing", lambda: deck.rb(tbl.STATE_USB) == 3)
    start, _ = deck.display("mode=0x0a", start=start)
    return start


def phase_page(deck, start, status):
    deck.press("info")
    while deck.rb(INFO_CURSOR) < 2:
        cursor = deck.rb(INFO_CURSOR)
        deck.turn(1)
        deck.wait("next INFO item", lambda: deck.rb(INFO_CURSOR) != cursor)
    start, _ = deck.display("[PHASE METER]", f"[{status}]", start=start)
    assert deck.rb(INFO_CURSOR) == 2
    return start


def phase_frames(capture, start):
    """Yield the bottom-row samples and red bitmap from complete panel bursts."""
    overview = None
    with capture.open() as stream:
        stream.seek(start)
        for line in stream:
            if not line.startswith("T ") or not line.endswith("\n"):
                continue
            for entry in line.split()[5:]:
                packet = bytes.fromhex(entry.split(":", 1)[1])
                if len(packet) != 16:
                    continue
                page = packet[0]
                if page == 0x60 or 0x70 <= page <= 0x77:
                    assert (sum(packet[:15]) - 1) % 255 + 1 == packet[15]
                if page == 0x70:
                    overview = bytearray(packet[3:15])
                    next_page = 0x71
                elif overview is not None and 0x71 <= page <= 0x77:
                    if page != next_page:
                        overview = None
                        continue
                    overview.extend(packet[1:5] if page == 0x77 else packet[1:15])
                    next_page += 1
                elif page == 0x60 and overview is not None and len(overview) == 100:
                    red = tuple(i for i in range(100) if packet[2 + i // 8] & (0x80 >> (i % 8)))
                    yield overview, red
                    overview = None


def check_rails(deck, capture, offset, *, peer):
    local_frames, peer_frames = set(), set()
    distinct = False

    def moving():
        nonlocal distinct
        for local, red in phase_frames(capture, offset):
            downbeat = tuple(i for i, sample in enumerate(local) if sample == 15)
            beats = tuple(i for i, sample in enumerate(local) if sample == 9)
            if len(downbeat) == 4 and len(beats) == 6 and len(red) == (10 if peer else 0):
                assert any(
                    {(i + n) % 100 for n in (0, 1, 50, 51)} == set(downbeat)
                    and {(i + n + bar) % 100 for n in (step, 25, 25 + step)
                         for bar in (0, 50)} == set(beats)
                    for i in downbeat for step in (12, 13)
                )
                if peer:
                    assert any(
                        {(i + n + bar) % 100 for n in (0, 1, step, 25, 25 + step)
                         for bar in (0, 50)} == set(red)
                        for i in red for step in (12, 13)
                    )
                local_frames.add(downbeat)
                peer_frames.add(red)
                distinct |= bool(red and set(downbeat + beats) != set(red))
        return (len(local_frames) >= 3 and len(peer_frames) >= (3 if peer else 1)
                and (distinct or not peer))

    deck.wait("moving local and peer rails" if peer else "moving local rail and clear red strip", moving)


def check(args, image, work):
    ports = [free_udp_port()]
    while len(ports) < 2:
        second = free_udp_port()
        if second != ports[0]:
            ports.append(second)
    captures = [work / f"deck-{i}.scif1" for i in (1, 2)]

    def launch(index):
        port = ports[index]
        return boot(args, image, port, "6000:usb:300,6050:pc:300",
                    icount="shift=4,sleep=off",
                    extra_env={"CDJ_PANEL_KEYSOCK": f"phase-deck-{port}",
                               "CDJ850_SCIF1_CAPTURE": str(captures[index])})

    with (work / "bridge.log").open("w") as log:
        bridge = subprocess.Popen([args.bridge, "link", "--port", str(ports[0]),
                                   "--port", str(ports[1]), "--drive", f"{DRIVE}={image}"],
                                  stdout=log, stderr=subprocess.STDOUT)
        try:
            with ExitStack() as decks:
                first = decks.enter_context(launch(0))
                first_start = load(first)
                first_start = phase_page(first, first_start, "NO PLAYING PEER")
                check_rails(first, captures[0], captures[0].stat().st_size, peer=False)
                print("PASS one playing deck shows a local grid and a clear red strip", flush=True)

                second = decks.enter_context(launch(1))
                second_start = load(second)
                second_start = phase_page(second, second_start, "YOU / PEER")
                first_start, _ = first.display("[YOU / PEER]", start=first_start)
                offsets = [path.stat().st_size for path in captures]
                for deck, capture, offset in zip((first, second), captures, offsets):
                    check_rails(deck, capture, offset, peer=True)
                    assert deck.rb(tbl.STATE_USB) == 3
                print("PASS both decks send distinct moving beat grids to the bottom row and red strip",
                      flush=True)

                first.turn(1)
                first_start, _ = first.display("mode=0x0b", start=first_start)
                assert first.rb(INFO_CURSOR) == 5
                first.turn(-1)
                first_start, _ = first.display("[PHASE METER]", "[YOU / PEER]", start=first_start)
                assert first.rb(INFO_CURSOR) == 2
                print("PASS INFO page 3 and the rotary shortcut back to page 2", flush=True)

                second.press("play")
                second.wait("peer paused", lambda: second.rb(tbl.STATE_USB) != 3)
                first_start, _ = first.display("[NO PLAYING PEER]", start=first_start)
                check_rails(first, captures[0], captures[0].stat().st_size, peer=False)
                before = first.rw(PLAY_FRAME)
                second.press("play")
                second.wait("peer playing again", lambda: second.rb(tbl.STATE_USB) == 3)
                first_start, _ = first.display("[YOU / PEER]", start=first_start)
                check_rails(first, captures[0], captures[0].stat().st_size, peer=True)
                assert first.rw(PLAY_FRAME) > before
                print("PASS peer pause clears the red strip and resume reacquires it during local playback",
                      flush=True)

                second.chord()
                first.display("[NO PLAYING PEER]", start=first_start)
                check_rails(first, captures[0], captures[0].stat().st_size, peer=False)
                print("PASS peer disconnect clears the red strip while the other deck keeps playing",
                      flush=True)
        finally:
            bridge.terminate()
            bridge.wait(timeout=5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flash", required=True, help="flash with the USBdjLink phase meter")
    parser.add_argument("--map", required=True, help="matching payload map")
    parser.add_argument("--stick", type=Path, help=f"existing fixture export with a {TITLE} track")
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"))
    parser.add_argument("--limit", type=float, default=60, help="host seconds per wait")
    parser.add_argument("--work-dir", type=Path, help="retain the SCIF1 captures and bridge log here")
    args = parser.parse_args()

    def run(work):
        work.mkdir(parents=True, exist_ok=True)
        image = args.stick or tr.build_stick(work / "phase.img", {
            "device_name": "PHASE", "playlist": "Phase",
            "tracks": [{"title": TITLE, "bpm": 128, "first_downbeat": 0, "bars": 48,
                        "memory_cues": [3, 7]}],
        })
        try:
            check(args, image, work)
        except Exception:
            print((work / "bridge.log").read_text(errors="replace")[-3000:], file=sys.stderr)
            raise

    if args.work_dir:
        run(args.work_dir)
    else:
        with tempfile.TemporaryDirectory(prefix="usbdjlink-phase-") as work:
            run(Path(work))


if __name__ == "__main__":
    main()
