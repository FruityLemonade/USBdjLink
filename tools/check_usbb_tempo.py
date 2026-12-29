#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Verify Tempo Sync, stock DSP speed and fader pickup on two emulated CDJ-850s."""

import argparse
from contextlib import ExitStack
from pathlib import Path
import subprocess
import sys
import tempfile

from check_usbb_link import ROOT, TICK_MS, USB_MODE, boot, cdj_panelsock, free_udp_port, tbl, tr
from check_usbb_phase import DRIVE, PLAY_FRAME, load, phase_page

FOLLOWER_DRIVE = "TEMPO FOLLOWER"
FOLLOWER_TITLE = "GRID124"
FADER_SAMPLE = 0x0CE6CA48
FADER_PITCH = 0x0CE6CA50
DSP_PITCH = 0x0CE6C932
DSP_SPEED = 0x0CE6C940
TEMPO_RANGE = 0x0CE6D0E1
PANEL_JOG_POSITION = 0x0CE6C988
K0 = 0x0CE6CA08
OFF, FOLLOWING, PICKUP = 0, 2, 3


def signed_pitch(deck, address):
    return (deck.rh(address) ^ 0x8000) - 0x8000


def sync_state(deck):
    return deck.rw(deck.symbols["usbb_tempo_state"])


def set_fader(deck, raw):
    cdj_panelsock.send(deck.keysock, f"0x05:{raw >> 8}:0:lvl")
    cdj_panelsock.send(deck.keysock, f"0x06:{raw & 255}:0:lvl")
    deck.wait("tempo fader input", lambda: deck.rh(FADER_SAMPLE) == raw)


def toggle_sync(deck, key="tempo"):
    tempo_range = deck.rb(TEMPO_RANGE)
    deck.hold("beat_select")
    try:
        deck.wait("BEAT SELECT held", lambda: deck.rh(K0) & 0x40)
        deck.press(key)
    finally:
        deck.release("beat_select")
        deck.wait("BEAT SELECT released", lambda: not deck.rh(deck.symbols["c850_ui_kt"]) & 0x40)
    assert deck.rb(TEMPO_RANGE) == tempo_range


def nudge(deck):
    """Turn the jog rim a little and let go."""
    position = deck.rh(PANEL_JOG_POSITION)

    def send(message):
        cdj_panelsock.send(deck.keysock, message)

    def released():
        nonlocal position
        position = (position + 80) & 0xFFFF
        for message in (f"0x09:{position >> 8}:0:lvl", f"0x0a:{position & 255}:0:lvl",
                        "0x0b:1:0:lvl", "0x0c:22:0:lvl", "0x0d:0xc0:180:or"):
            send(message)
        return not deck.rb(deck.symbols["beat_enabled"])

    try:
        deck.wait("a nudge drops to Tempo Sync", released)
    finally:
        send("0x0b:0:0:lvl")
        send("0x0c:0:0:lvl")


def tempo_sync(deck):
    """BEAT SELECT + TEMPO, then a jog nudge."""
    toggle_sync(deck)
    deck.wait("sync engaged", lambda: sync_state(deck) == FOLLOWING)
    nudge(deck)
    assert sync_state(deck) == FOLLOWING


def expect_pitch(deck, expected, *, address=DSP_PITCH, tolerance=0):
    deck.wait(f"pitch at {address:#x} = {expected:+d}",
              lambda: abs(signed_pitch(deck, address) - expected) <= tolerance)


def expect_dsp_speed(deck, pitch):
    # The low bits are the playback multiplier. The other bits carry flags
    # such as Master Tempo. Compare the rate going to the stock DSP path.
    expected = round(0x80000 * (10000 + pitch) / 10000)
    deck.wait(f"DSP rate for pitch {pitch:+d}",
              lambda: abs((deck.rw(DSP_SPEED) & 0x3FFFFF) - expected) <= 64)


def check(args, reference_image, follower_image, work):
    ports = [free_udp_port()]
    while len(ports) < 2:
        second = free_udp_port()
        if second != ports[0]:
            ports.append(second)

    def launch(index, image):
        port = ports[index]
        return boot(args, image, port, "6000:usb:300,6050:pc:300",
                    icount="shift=4,sleep=off",
                    extra_env={"CDJ_PANEL_KEYSOCK": f"tempo-deck-{port}",
                               "CDJ850_SCIF1_CAPTURE": str(work / f"deck-{index + 1}.scif1")})

    with (work / "bridge.log").open("w") as log:
        bridge = subprocess.Popen([args.bridge, "link", "--port", str(ports[0]),
                                   "--port", str(ports[1]), "--drive", f"{DRIVE}={reference_image}",
                                   "--drive", f"{FOLLOWER_DRIVE}={follower_image}"],
                                  stdout=log, stderr=subprocess.STDOUT)
        try:
            with ExitStack() as decks:
                reference = decks.enter_context(launch(0, reference_image))
                ref_start = load(reference)
                follower = decks.enter_context(launch(1, follower_image))
                start, _ = follower.display("tag=25/02/03", f"[{FOLLOWER_DRIVE}]")
                follower.turn(1)
                start, _ = follower.display("tag=01/26/03", f"[{FOLLOWER_DRIVE}]", start=start)
                follower_start = load(follower, FOLLOWER_DRIVE, FOLLOWER_TITLE, start=start - 1)

                before_frame = follower.rw(PLAY_FRAME)
                before_tick = follower.rw(TICK_MS)
                tempo_sync(follower)
                pitch = round((128 / 124 - 1) * 10000)
                expect_pitch(follower, pitch, tolerance=2)
                expect_dsp_speed(follower, signed_pitch(follower, DSP_PITCH))
                follower_start = phase_page(follower, follower_start, "TEMPO SYNC")
                elapsed = follower.rw(TICK_MS) - before_tick
                advanced = follower.rw(PLAY_FRAME) - before_frame
                assert 0 < advanced < elapsed * 75 * 1.16 / 1000 + 5, (advanced, elapsed)
                assert sync_state(reference) == OFF
                assert signed_pitch(follower, FADER_PITCH) == 0
                print("PASS 124 BPM follows 128 BPM through the stock DSP rate", flush=True)

                toggle_sync(reference)
                ref_start, _ = reference.display("[BEAT SYNC ON]", start=ref_start)
                assert sync_state(reference) == OFF and sync_state(follower) == FOLLOWING
                expect_pitch(reference, 0)
                print("PASS the sync combo on the master sets its next track and leaves it in manual control",
                      flush=True)

                set_fader(reference, 0x6000)
                reference.wait("reference pitch changed", lambda: signed_pitch(reference, DSP_PITCH) > 100)
                ref_pitch = signed_pitch(reference, DSP_PITCH)
                pitch = round(128 * (10000 + ref_pitch) / 124 - 10000)
                expect_pitch(follower, pitch, tolerance=2)
                expect_dsp_speed(follower, signed_pitch(follower, DSP_PITCH))
                print("PASS moving the reference fader updates the follower's DSP rate", flush=True)

                held = signed_pitch(follower, DSP_PITCH)
                toggle_sync(follower)
                follower.wait("fader pickup after Sync Off", lambda: sync_state(follower) == PICKUP)
                expect_pitch(follower, held)
                set_fader(follower, 0x7000)
                assert sync_state(follower) == PICKUP
                expect_pitch(follower, held)
                limit = {1: 600, 2: 1000, 3: 1600, 4: 10000}[follower.rb(TEMPO_RANGE)]
                crossing = 0x8000 - (held + 12) * 32000 // limit
                set_fader(follower, crossing)
                follower.wait("physical fader takes over", lambda: sync_state(follower) == OFF)
                expect_pitch(follower, signed_pitch(follower, FADER_PITCH))
                print("PASS Sync Off holds the applied pitch until the local fader crosses it", flush=True)

                set_fader(follower, 0x8000)
                expect_pitch(follower, 0)
                tempo_sync(follower)
                expect_pitch(follower, pitch, tolerance=2)
                held = signed_pitch(follower, DSP_PITCH)
                reference.chord()
                reference.wait("reference leaves USB link", lambda: reference.rw(USB_MODE) == 1)
                follower.wait("fader pickup after reference disconnect", lambda: sync_state(follower) == PICKUP)
                expect_pitch(follower, held)
                expect_dsp_speed(follower, held)
                assert follower.rb(tbl.STATE_USB) == 3
                print("PASS the reference leaving USB link leaves the follower at its last applied rate",
                      flush=True)
        finally:
            bridge.terminate()
            bridge.wait(timeout=5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flash", required=True)
    parser.add_argument("--map", required=True)
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"))
    parser.add_argument("--limit", type=float, default=120, help="host seconds per wait")
    parser.add_argument("--reference", type=Path, help="existing GRID128 fixture")
    parser.add_argument("--follower", type=Path, help="existing GRID124 fixture")
    parser.add_argument("--work-dir", type=Path, help="retain the captures and bridge log here")
    args = parser.parse_args()

    def run(work):
        work.mkdir(parents=True, exist_ok=True)
        images = []
        for provided, title, bpm in ((args.reference, "GRID128", 128),
                                     (args.follower, FOLLOWER_TITLE, 124)):
            images.append(provided or tr.build_stick(work / f"{title}.img", {
                "device_name": title, "playlist": "Tempo",
                "tracks": [{"title": title, "bpm": bpm, "first_downbeat": 0, "bars": 48}],
            }))
        try:
            check(args, *images, work)
        except Exception:
            print((work / "bridge.log").read_text(errors="replace")[-2600:], file=sys.stderr)
            raise

    if args.work_dir:
        run(args.work_dir)
    else:
        with tempfile.TemporaryDirectory(prefix="usbdjlink-tempo-") as work:
            run(Path(work))


if __name__ == "__main__":
    main()
