#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Check that a Pro DJ Link tempo master on the LAN drives a synced CDJ-850.

The bridge runs with `--lan-interface lo0 --lan-serve`, so its own player
announces on loopback and watches the master's status and beats there.
examples/lan_master.rs stands in for a LAN deck: a playing, synced tempo master
at 128 BPM that unicasts status and beat packets to the bridge. One emulated
850 plays a 124 BPM track and engages Tempo Sync; it must take the master's
tempo. When the master stops, it must keep the tempo it had.
"""

import argparse
import subprocess
import sys
import tempfile
from contextlib import ExitStack
from pathlib import Path

from check_usbb_link import ROOT, TICK_MS, boot, free_udp_port, tr
from check_usbb_phase import DRIVE, load
from check_usbb_tempo import DSP_PITCH, FADER_PITCH, FOLLOWING, expect_dsp_speed, expect_pitch, \
    signed_pitch, sync_state, toggle_sync

TITLE = "GRID124"
MASTER_BPM = 128


def stop(process):
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()


def check(args, image, work):
    port = free_udp_port()
    log_path = work / "bridge.log"
    with log_path.open("w") as log, ExitStack() as stack:
        bridge = subprocess.Popen(
            [args.bridge, "link", "--port", str(port), "--lan-interface", "lo0", "--lan-serve",
             "--drive", f"{DRIVE}={image}"],
            stdout=log, stderr=subprocess.STDOUT)
        stack.callback(lambda: stop(bridge))
        deck = stack.enter_context(boot(args, image, port, "6000:usb:300,6050:pc:300",
                                        icount="shift=4,sleep=off",
                                        extra_env={"CDJ_PANEL_KEYSOCK": f"lan-master-{port}"}))
        load(deck, DRIVE, TITLE)

        master = subprocess.Popen([args.master, "127.0.0.1", str(MASTER_BPM), "3600"],
                                  stdout=(work / "master.log").open("w"), stderr=subprocess.STDOUT)
        stack.callback(lambda: stop(master))
        deck.wait("bridge follows the LAN master",
                  lambda: "is tempo master" in log_path.read_text())
        print("PASS the bridge takes player 2 as the network's tempo master", flush=True)

        toggle_sync(deck)
        deck.wait("Tempo Sync engaged", lambda: sync_state(deck) == FOLLOWING)
        pitch = round((MASTER_BPM / 124 - 1) * 10000)
        expect_pitch(deck, pitch, tolerance=2)
        expect_dsp_speed(deck, signed_pitch(deck, DSP_PITCH))
        assert signed_pitch(deck, FADER_PITCH) == 0
        print(f"PASS a 124 BPM deck in Tempo Sync plays at {MASTER_BPM} BPM from the LAN master",
              flush=True)

        held = signed_pitch(deck, DSP_PITCH)
        stop(master)
        deck.wait("bridge drops the stopped master",
                  lambda: "stopped leading" in log_path.read_text())
        # Three guest seconds without a master: past the firmware's 1.5 s grace.
        since = deck.rw(TICK_MS)
        deck.wait("3 s without a master", lambda: deck.rw(TICK_MS) - since > 3000)
        expect_pitch(deck, held, tolerance=2)
        expect_dsp_speed(deck, signed_pitch(deck, DSP_PITCH))
        print("PASS the deck keeps the master's tempo after the master stops", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flash", required=True)
    parser.add_argument("--map", required=True)
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"))
    parser.add_argument("--master", default=str(ROOT / "target/debug/examples/lan_master"))
    parser.add_argument("--limit", type=float, default=120, help="host seconds per wait")
    parser.add_argument("--stick", type=Path, help="existing GRID124 fixture")
    parser.add_argument("--work-dir", type=Path, help="retain the logs here")
    args = parser.parse_args()

    def run(work):
        work.mkdir(parents=True, exist_ok=True)
        image = args.stick or tr.build_stick(work / f"{TITLE}.img", {
            "device_name": TITLE, "playlist": "Tempo",
            "tracks": [{"title": TITLE, "bpm": 124, "first_downbeat": 0, "bars": 48}],
        })
        try:
            check(args, image, work)
        except Exception:
            print((work / "bridge.log").read_text(errors="replace")[-2600:], file=sys.stderr)
            raise

    if args.work_dir:
        run(args.work_dir)
    else:
        with tempfile.TemporaryDirectory(prefix="usbdjlink-lan-master-") as work:
            run(Path(work))


if __name__ == "__main__":
    main()
