#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Verify that two link decks share one Tag List for the bridge's export."""

import argparse
from contextlib import ExitStack
import shutil
import subprocess
from pathlib import Path

from check_usbb_link import ROOT, boot, free_udp_port
from check_usbb_shared_media import DRIVE, TITLE


def browse_to_track(deck, start=0):
    """Open the export's track list and leave the cursor on TITLE."""
    start, _ = deck.display(f"[{DRIVE}]", start=start)
    deck.press("enter")
    start, line = deck.display("[.ARTIST.]", "[.TRACK.]", start=start)
    deck.wait_for_library()
    if "tag=25/02/03" in line:
        deck.turn(2)
        start, _ = deck.display("tag=01/02/27", "[.TRACK.]", start=start)
    deck.press("enter")
    start, _ = deck.display(f"[{TITLE}]", start=start)
    return start


def open_tag_list(deck, start):
    """Press TAG LIST and return the index past the lamp, so later matches
    come from the list view and not from the browse rows before it."""
    deck.press("tag")
    index, _ = deck.wait_line("display tag_list=1", timeout=deck.limit, start=start)
    return index + 1


def wait_log(deck, path, text, what):
    deck.wait(what, lambda: text in path.read_text())


def check(args):
    args.work_dir.mkdir(parents=True, exist_ok=True)
    image = args.work_dir / "stick.img"
    shutil.copyfile(args.stick, image)
    ports = [free_udp_port()]
    while len(ports) < 2:
        port = free_udp_port()
        if port != ports[0]:
            ports.append(port)
    log_path = args.work_dir / "bridge.log"
    with log_path.open("w") as log, ExitStack() as stack:
        bridge = subprocess.Popen(
            [args.bridge, "link", "--port", str(ports[0]), "--port", str(ports[1]),
             "--drive", f"{DRIVE}={image}"],
            stdout=log, stderr=subprocess.STDOUT)
        stack.callback(bridge.wait, 5)
        stack.callback(bridge.terminate)

        def deck(port):
            return stack.enter_context(boot(
                args, image, port, "6000:usb:300,6050:pc:300", icount=args.icount,
                extra_env={"CDJ_PANEL_KEYSOCK": f"tag-deck-{port}"}))

        decks = []

        def report():
            for number, player in enumerate(decks, 1):
                lines = [line for line in player.lines if "display" in line or "input" in line]
                print(f"deck {number}:", *lines[-15:], sep="\n  ", flush=True)

        stack.callback(lambda: report() if failed else None)
        failed = True
        first = deck(ports[0])
        decks.append(first)
        index = browse_to_track(first)
        first.press("tag_track")
        wait_log(first, log_path, "Tag List adds track", "bridge takes the tag")
        print("PASS TAG TRACK on a browse row reaches the bridge", flush=True)

        # The second deck mounts after the tag and replays the list.
        second = deck(ports[1])
        decks.append(second)
        second_index = browse_to_track(second)
        second_index = open_tag_list(second, second_index)
        second_index, _ = second.display(f"[{TITLE}]", "tag=25/02/03", start=second_index)
        print("PASS a deck that mounts later shows the other deck's tag", flush=True)

        index = open_tag_list(first, index)
        index, _ = first.display(f"[{TITLE}]", "tag=25/02/03", start=index)
        second.press("tag_track")
        second.display("[EMPTY]", start=second_index)
        wait_log(second, log_path, "Tag List removes track", "bridge takes the removal")
        first.display("[EMPTY]", start=index)
        print("PASS removing the track on one deck empties the open TAG LIST on the other",
              flush=True)

        failed = False
        for player in (first, second):
            for counter in ("timeouts", "errors", "rx_bad", "mount_error"):
                assert player.link(counter) == 0, f"nonzero link counter {counter}"
    text = log_path.read_text()
    assert text.count("Tag List adds track") == 1, text[-2000:]
    assert text.count("Tag List removes track") == 1, text[-2000:]
    print("PASS each deck's echo of the other's change stays out of the shared list", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flash", required=True)
    parser.add_argument("--map", required=True)
    parser.add_argument("--stick", type=Path, required=True, help=f"export with a {TITLE} track")
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"))
    parser.add_argument("--limit", type=float, default=240, help="host seconds per wait")
    parser.add_argument("--icount", default="shift=4,sleep=off")
    parser.add_argument("--work-dir", type=Path, required=True)
    check(parser.parse_args())
