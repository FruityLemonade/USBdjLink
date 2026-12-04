#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Check quantized Play and both automatic Beat Sync master handoffs."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from pathlib import Path
import subprocess
import tempfile
import time

from check_usbb_beat import FRAMES_PER_BEAT, beat_error, check_playhead, frame_at, paired_frames
from check_usbb_link import ROOT, TICK_MS, boot, free_udp_port, tbl, tr
from check_usbb_phase import DRIVE, PLAY_FRAME, load, phase_page
from check_usbb_tempo import (
    DSP_PITCH, FOLLOWER_DRIVE, FOLLOWER_TITLE, FOLLOWING, OFF, signed_pitch, sync_state, toggle_sync,
)

TRACK_LENGTH = 0x0C7F650C
AUDIO_STATE = 0x0C7F6627
PLAYING = (3, 4)
ATTACH_ATTEMPTS = 3
ARMED = 1


def is_playing(deck):
    return deck.rb(tbl.STATE_USB) in PLAYING and deck.rb(AUDIO_STATE) == 3


def symbol(deck, name):
    return deck.rw(deck.symbols[f"usbb_{name}"])


def clock_status(deck):
    return {name: deck.rw(deck.symbols[name]) for name in (
        "phase_local", "phase_local_flags", "phase_peer", "phase_peer_at", "tempo_reference",
    )} | {"tick": deck.rw(TICK_MS), "state": deck.rb(tbl.STATE_USB),
          "audio": deck.rb(AUDIO_STATE), "sync": sync_state(deck),
          "frame": deck.rw(PLAY_FRAME), "length": deck.rw(TRACK_LENGTH),
          "master": symbol(deck, "sync_master"), "plays": symbol(deck, "quantized_plays")}


def wait_for_clock(deck):
    deck.wait("fresh master beat clock", lambda: deck.rw(deck.symbols["phase_peer"])
              and deck.rw(TICK_MS) - deck.rw(deck.symbols["phase_peer_at"]) < 100)


def arm_follower(deck):
    for _ in range(3):
        wait_for_clock(deck)
        toggle_sync(deck, "info")
        deck.wait("Beat Sync request resolved", lambda: sync_state(deck) != ARMED)
        state = sync_state(deck)
        if state == FOLLOWING:
            return
        if state != OFF:
            break
        # If the startup clock expired before the request was answered,
        # arm again once the two guests have exchanged a fresh sample.
    raise AssertionError("follower did not arm Beat Sync")


def check_start(pool, master, follower):
    follower.wait("follower paused", lambda: follower.rb(tbl.STATE_USB) in (5, 6))
    # Stock playback can report state 3 before it publishes stable phase.
    # A guest resumed after setup may also need to catch up on control polls.
    arm_follower(follower)
    master.wait("reference is master", lambda: symbol(master, "sync_master"))

    # Start deliberately off the beat. Read both playheads concurrently to
    # timestamp the first advancing follower frame against the master's grid.
    follower.wait("master partway through a beat",
                  lambda: 0.26 <= beat_error(master.rw(PLAY_FRAME), 0) <= 0.48)
    presses = symbol(follower, "quantized_plays")
    pressed_tick = follower.rw(TICK_MS)
    (_, master_frame), (_, cue_frame) = paired_frames(pool, master, follower)
    next_beat = int(master_frame / FRAMES_PER_BEAT) + 1
    pressed_at = time.monotonic()
    follower.key("play", 120)
    wall_deadline = pressed_at + 2
    while time.monotonic() < wall_deadline:
        (master_at, master_frame), (started_at, frame) = paired_frames(pool, master, follower)
        if frame > cue_frame:
            error = master_frame / FRAMES_PER_BEAT - next_beat
            assert symbol(follower, "quantized_plays") == presses + 1, "Play bypassed the queue"
            assert abs(master_at - started_at) < 0.025
            assert abs(error) <= 0.125, f"first advancing frame was {error:+.3f} beats off"
            assert symbol(follower, "quantized_play_tick_ms") - pressed_tick >= 100
            print(f"PASS off-beat Play started within {abs(error):.3f} beat of the master", flush=True)
            return
        time.sleep(0.005)
    raise AssertionError("queued Play did not start")


def check_handoff(deck, stop, *, ending=False):
    assert not symbol(deck, "sync_master")
    assert sync_state(deck) == FOLLOWING
    previous = frame_at(deck)
    if not ending:
        stop.key("play", 120)
    deadline = time.monotonic() + deck.limit
    last_playing_frame = 0
    length = stop.rw(TRACK_LENGTH)
    while time.monotonic() < deadline:
        # Track the outgoing master's final frames so a simulated stop can't
        # accidentally satisfy the natural-end case.
        if ending and is_playing(stop):
            last_playing_frame = max(last_playing_frame, stop.rw(PLAY_FRAME))
        current = frame_at(deck)
        # A QEMU real-time scheduling burst can publish multiple DSP frames
        # together. Leave headroom for that across the full track-end wait.
        check_playhead(previous, current, extra_frames=6)
        previous = current
        if symbol(deck, "sync_master"):
            assert is_playing(deck) and not is_playing(stop)
            if ending:
                assert last_playing_frame >= length - 20, (last_playing_frame, length)
            assert not symbol(deck, "beat_bend")
            held = signed_pitch(deck, DSP_PITCH)
            if not ending:
                # The follower was playing a 124 BPM track at about 128 BPM.
                assert held > 200, "promotion returned pitch to the centered fader"
            time.sleep(0.12)
            assert signed_pitch(deck, DSP_PITCH) == held
            print(f"PASS automatic master handoff {'at track end' if ending else 'on pause'} "
                  f"with continuous playback at {held / 100:+.2f}% pitch", flush=True)
            return
        time.sleep(0.035)
    raise AssertionError(f"playing follower did not become master (outgoing frame "
                         f"{last_playing_frame}/{length})")


def check(args, images, work):
    ports = []
    while len(ports) < 2 * ATTACH_ATTEMPTS:
        port = free_udp_port()
        if port not in ports:
            ports.append(port)

    def launch(index, attempt):
        # A QEMU process that quit before enumeration completed may leave a
        # relay session waiting for its old peer. Give each boot a fresh port.
        port = ports[index * ATTACH_ATTEMPTS + attempt]
        icount = False if args.icount_shift is None else f"shift={args.icount_shift},align=on"
        capture = work / f"deck-{index + 1}-boot-{attempt + 1}.scif1"
        return boot(args, images[index], port, icount=icount,
                    extra_env={"CDJ_PANEL_KEYSOCK": f"sync-transport-{port}",
                               "CDJ_ICOUNT_MAXLAG_MS": "5",
                               "CDJ850_SCIF1_CAPTURE": str(capture)})

    @contextmanager
    def connect(index):
        for attempt in range(ATTACH_ATTEMPTS):
            with launch(index, attempt) as deck:
                deck.display("[NO DISC]")
                deck.wait("player boot settled", lambda: deck.rw(TICK_MS) >= 4500)
                deck.chord()
                try:
                    deck.wait_line("display mode", f"[{DRIVE}]", timeout=18)
                except TimeoutError:
                    if attempt == ATTACH_ATTEMPTS - 1:
                        raise
                    print(f"Retrying deck {index + 1} after USB attachment timed out", flush=True)
                else:
                    yield deck
                    return

    @contextmanager
    def suspend(deck):
        # Boot and mount one guest at a time. Both guests run in real time
        # throughout the actual playback and handoff checks.
        deck.q("stop")
        try:
            yield
        finally:
            deck.q("cont")

    with (work / "bridge.log").open("w") as log:
        port_args = [arg for port in ports for arg in ("--port", str(port))]
        bridge = subprocess.Popen([args.bridge, "link", *port_args, "--drive", f"{DRIVE}={images[0]}",
                                   "--drive", f"{FOLLOWER_DRIVE}={images[1]}"],
                                  stdout=log, stderr=subprocess.STDOUT)
        try:
            with ExitStack() as decks, ThreadPoolExecutor(max_workers=2) as pool:
                first = decks.enter_context(connect(0))
                with suspend(first):
                    second = decks.enter_context(connect(1))
                    second.turn(1)
                    start, _ = second.display("tag=01/26/03", f"[{FOLLOWER_DRIVE}]")
                    second_start = load(second, FOLLOWER_DRIVE, FOLLOWER_TITLE, start=start - 1)
                    second.press("play")
                    second.wait("follower paused during setup", lambda: not is_playing(second))
                with suspend(second):
                    first_start = load(first)

                try:
                    check_start(pool, first, second)
                    check_handoff(second, first)
                    phase_page(second, second_start, "SYNC MASTER")

                    first.press("play")
                    first.wait("former master playing again", lambda: is_playing(first))
                    assert symbol(second, "sync_master") and not symbol(first, "sync_master")
                    arm_follower(first)
                    check_handoff(first, second, ending=True)
                    phase_page(first, first_start, "SYNC MASTER")
                except (AssertionError, TimeoutError):
                    print(f"Deck 1 timing {clock_status(first)}", flush=True)
                    print(f"Deck 2 timing {clock_status(second)}", flush=True)
                    raise
                print("PASS INFO Page 2 identifies the promoted master on either deck", flush=True)
        finally:
            bridge.terminate()
            bridge.wait(timeout=5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flash", required=True)
    parser.add_argument("--map", required=True)
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"))
    parser.add_argument("--limit", type=float, default=120, help="host seconds per wait")
    parser.add_argument("--icount-shift", type=int,
                        help="use aligned QEMU instruction counting instead of real-time mode")
    parser.add_argument("--reference", type=Path, help="existing GRID128 fixture")
    parser.add_argument("--follower", type=Path, help="existing short GRID124 fixture")
    parser.add_argument("--work-dir", type=Path, help="retain the panel captures and bridge log")
    args = parser.parse_args()

    with ExitStack() as stack:
        work = args.work_dir or Path(stack.enter_context(tempfile.TemporaryDirectory(
            prefix="usbdjlink-sync-transport-")))
        work.mkdir(parents=True, exist_ok=True)
        images = [image or tr.build_stick(work / f"{title}.img", {
            "device_name": title, "playlist": "Sync transport",
            "tracks": [{"title": title, "bpm": bpm, "first_downbeat": 0, "bars": bars}],
        }) for image, title, bpm, bars in ((args.reference, "GRID128", 128, 48),
                                           (args.follower, FOLLOWER_TITLE, 124, 16))]
        try:
            check(args, images, work)
        except Exception:
            print((work / "bridge.log").read_text(errors="replace")[-2600:], flush=True)
            raise


if __name__ == "__main__":
    main()
