#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Check hotplug on the drive selector: insert, eject, pull the playing export, reinsert.

Runs the `usbb_link` firmware in the emulator against a debug bridge in its
`fixture` mode, where stdin lines stand in for Disk Arbitration events:

    add<TAB>device<TAB>label<TAB>path
    remove<TAB>device

The check needs the cdj-850-mods and cdj-850-emulator checkouts (see tools/check_usbb_link.py) and a flash
image built with the usbb_link mod.
"""

import argparse
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
import check_usbb_link as check  # noqa: E402  (also puts cdj-850-mods/tools on sys.path)

tbl = check.tbl

GRID_TITLE = "GRID128"


def serve_fixture(bridge_path, port, log):
    return subprocess.Popen([bridge_path, "fixture", str(port)],
                            stdin=subprocess.PIPE, text=True,
                            stdout=log, stderr=subprocess.STDOUT)


def quiesce(deck, quiet=2.5, limit=30):
    """Wait until the panel has drawn nothing new for a while.

    A removal while the selector is open makes the deck re-enumerate about a
    second later. Keys pressed during that window are dropped, so let the
    PLEASE WAIT / NO USB flash and the redraw finish before touching the UI.
    """
    deadline = time.monotonic() + limit
    last = len(deck.lines)
    stable = time.monotonic()
    while time.monotonic() < deadline:
        time.sleep(0.1)
        if len(deck.lines) != last:
            last = len(deck.lines)
            stable = time.monotonic()
        elif time.monotonic() - stable >= quiet:
            return


def check_hotplug(args, first, second):
    port = check.free_udp_port()
    with (args.log or Path(tempfile.gettempdir()) / "usbdjlink-hotplug-bridge.log").open("w") as log:
        bridge = serve_fixture(args.bridge, port, log)

        def change(*fields):
            bridge.stdin.write("\t".join(map(str, fields)) + "\n")
            bridge.stdin.flush()

        try:
            with check.boot(args, first, port, args.script) as deck:
                start, _ = deck.display("[NO DEVICE]")
                change("add", "disk4s1", "HOT ONE", first)
                start, _ = deck.display("[HOT ONE]", start=start)
                assert deck.link("drives") == 1
                print("PASS empty selector refreshes after insertion", flush=True)

                change("add", "disk5s1", "HOT TWO", second)
                start, _ = deck.display("[HOT ONE]", "[HOT TWO]", start=start)
                deck.turn(1)
                start, _ = deck.display("tag=01/26/03", "[HOT TWO]", start=start)
                change("remove", "disk4s1")
                deck.wait("removed preceding source", lambda: deck.link("drives") == 1)
                start, _ = deck.display("[HOT TWO]", start=start)
                quiesce(deck)
                try:
                    start = check.play_export(deck, 256, check.SECOND_TITLE, start, args.play_secs)
                except TimeoutError:
                    print("\n".join(line for line in deck.lines[start:]
                                    if "display mode" in line)[-4000:], flush=True)
                    raise
                print("PASS removal preserves the highlighted source and its extended ID", flush=True)

                change("add", "disk6s1", "HOT THREE", first)
                deck.wait("still playing across insertion", lambda: deck.rb(tbl.STATE_USB) == 3)
                start = len(deck.lines)
                change("remove", "disk5s1")
                start, _ = deck.display("[HOT THREE]", start=start)
                assert deck.link("drive") == 0 and deck.link("status") == check.LIST
                print("PASS unplugging the playing source returns to the refreshed selector", flush=True)

                change("remove", "disk6s1")
                start, _ = deck.display("[NO DEVICE]", start=start)
                change("add", "disk5s1", "HOT BACK", first)
                start, _ = deck.display("[HOT BACK]", start=start)
                quiesce(deck)
                try:
                    check.play_export(deck, 258, GRID_TITLE, start, args.play_secs)
                except TimeoutError:
                    print(f'reinserted state={deck.link("status")} drive={deck.link("drive")} '
                          f'mounted={deck.rb(check.USB_MOUNTED)} view={deck.rb(0x0CE6D0FD)}',
                          flush=True)
                    debug_start = len(deck.lines)
                    deck.press("browse")
                    try:
                        print("manual browse:",
                              deck.display("[.ARTIST.]", "[.TRACK.]", start=debug_start)[1],
                              flush=True)
                    except TimeoutError:
                        pass
                    raise
                print("PASS the same BSD device name can return as a new export "
                      "without a bridge restart", flush=True)
        finally:
            bridge.terminate()
            try:
                bridge.wait(timeout=5)
            except subprocess.TimeoutExpired:
                bridge.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--flash", required=True, help="flash image with the usbb_link mods")
    parser.add_argument("--map", required=True, help="matching payload map")
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"),
                        help="debug bridge binary with the fixture command")
    parser.add_argument("--script", default="6000:usb:300,6050:pc:300",
                        help="panel script to activate USB link mode")
    parser.add_argument("--play-secs", type=float, default=2,
                        help="guest seconds of sustained playback")
    parser.add_argument("--limit", type=float, default=35, help="host seconds per wait")
    parser.add_argument("--log", type=Path, help="bridge log path")
    args = parser.parse_args()

    with tempfile.TemporaryDirectory(prefix="usbdjlink-hotplug-") as work:
        first = check.tr.build_stick(Path(work) / "first.img")
        second = check.tr.build_stick(Path(work) / "second.img", {
            "device_name": "LINKTWO", "playlist": "Second",
            "tracks": [{"title": check.SECOND_TITLE, "bpm": 104, "first_downbeat": 0,
                        "bars": 36, "memory_cues": [3, 7], "hot_cues": [2, 5]}],
        })
        check_hotplug(args, first, second)


if __name__ == "__main__":
    main()
