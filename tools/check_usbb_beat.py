#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Verify that two 128 BPM decks close an intentional beat offset by changing speed."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time
from typing import NamedTuple

from check_usbb_link import ROOT, TICK_MS, boot, free_udp_port, tbl, tr
from check_usbb_phase import DRIVE, PLAY_FRAME, load, phase_page
from check_usbb_tempo import FOLLOWING, DSP_PITCH, K0, set_fader, signed_pitch, sync_state

BPM = 128
FRAMES_PER_SECOND = 75
FRAMES_PER_BEAT = FRAMES_PER_SECOND * 60 / BPM


class AlignmentSample(NamedTuple):
    reference_frame: int
    error: float
    bend: int
    locked: bool


def beat_error(reference, follower):
    return ((reference - follower) / FRAMES_PER_BEAT + 0.5) % 1.0 - 0.5


def frame_at(deck):
    now = time.monotonic()
    frame = deck.rw(PLAY_FRAME)
    return (now + time.monotonic()) / 2, frame


def paired_frames(pool, reference, follower):
    return tuple(pool.map(frame_at, (reference, follower)))


def check_playhead(previous, current, *, extra_frames=3):
    last_time, last_frame = previous
    now, frame = current
    # Allow for frame quantization and QMP sampling at either edge of a read.
    allowance = (now - last_time) * FRAMES_PER_SECOND * 1.06 + extra_frames
    assert 0 <= frame - last_frame <= allowance, (last_frame, frame, allowance)


def create_offset(pool, reference, follower):
    # Let the follower drift under manual pitch before turning on Beat Sync.
    # Both decks already have buffered audio when the test interval begins.
    set_fader(follower, 0x6000)
    follower.wait("manual pitch offset", lambda: signed_pitch(follower, DSP_PITCH) > 100)

    def offset():
        (ref_time, ref), (follow_time, follow) = paired_frames(pool, reference, follower)
        return abs(ref_time - follow_time) < 0.025 and -0.37 <= beat_error(ref, follow) <= -0.26

    follower.wait("follower is about a third of a beat ahead", offset)


def check_alignment(pool, reference, follower, work):
    create_offset(pool, reference, follower)
    samples = []
    lock_address = follower.symbols["usbb_beat_locked"]
    bend_address = follower.symbols["usbb_beat_bend"]

    # Issue the chord without blocking on key release. Keep watching the
    # playhead throughout engagement and acquisition.
    follower.hold("beat_select")
    key_held = True
    try:
        follower.wait("BEAT SELECT held", lambda: follower.rh(K0) & 0x40)
        previous = paired_frames(pool, reference, follower)
        first_ref, first_follow = (sample[1] for sample in previous)
        initial = abs(beat_error(first_ref, first_follow))
        ref = first_ref
        started = time.monotonic()
        follower.key("info", 120)
        with (work / "alignment.csv").open("w", buffering=1) as out:
            out.write("seconds,reference_frame,follower_frame,error_beats,bend_hundredths,locked\n")
            while (ref - first_ref < 20 * FRAMES_PER_SECOND
                   and time.monotonic() - started < follower.limit):
                current = paired_frames(pool, reference, follower)
                for before, after in zip(previous, current):
                    check_playhead(before, after)
                previous = current
                (ref_time, ref), (follow_time, follow) = current
                if key_held and follow_time - started > 0.25:
                    follower.release("beat_select")
                    key_held = False
                if abs(ref_time - follow_time) < 0.025:
                    error = beat_error(ref, follow)
                    bend = follower.rw(bend_address)
                    if bend & 0x80000000:
                        bend -= 1 << 32
                    locked = follower.rw(lock_address)
                    samples.append(AlignmentSample(ref, abs(error), bend, bool(locked)))
                    out.write(f"{follow_time - started:.5f},{ref},{follow},{error:.5f},{bend},{locked}\n")
                    if len(samples) >= 20:
                        tail = [row for row in samples
                                if ref - row.reference_frame <= 1.5 * FRAMES_PER_SECOND]
                        span = tail[-1].reference_frame - tail[0].reference_frame
                        if span >= 1.35 * FRAMES_PER_SECOND and all(
                            row.error <= 0.125 and row.locked for row in tail
                        ):
                            break
                time.sleep(0.022)
            else:
                raise AssertionError((f"beats never settled from {initial:.3f} beat", samples[-10:]))
    finally:
        if key_held:
            follower.release("beat_select")

    assert 0.18 <= initial <= 0.5
    assert any(row.bend for row in samples)
    assert max(abs(row.bend) for row in samples) <= 400
    assert signed_pitch(reference, DSP_PITCH) == 0
    assert sync_state(follower) == FOLLOWING
    assert both_playing(reference, follower)
    print(f"PASS phase offset {initial:.3f} beat → "
          f"{statistics.median(row.error for row in tail):.3f} beat median "
          f"(max {max(row.error for row in tail):.3f} over the last 1.5 s of playback)", flush=True)
    print("PASS the follower used bounded speed changes and both playheads advanced continuously",
          flush=True)


def both_playing(reference, follower):
    return reference.rb(tbl.STATE_USB) == follower.rb(tbl.STATE_USB) == 3


def check(args, image, work):
    ports = [free_udp_port()]
    while len(ports) < 2:
        port = free_udp_port()
        if port != ports[0]:
            ports.append(port)

    def launch(index):
        port = ports[index]
        # The bridge extrapolates phase on the host clock. Use QEMU's real-time
        # mode by default so both decks share its clock rate under load.
        icount = False if args.icount_shift is None else f"shift={args.icount_shift},align=on"
        return boot(args, image, port, icount=icount,
                    extra_env={"CDJ_PANEL_KEYSOCK": f"beat-deck-{port}",
                               "CDJ_ICOUNT_MAXLAG_MS": "5",
                               "CDJ850_SCIF1_CAPTURE": str(work / f"deck-{index + 1}.scif1")})

    def connect(deck):
        deck.display("[NO DISC]")
        # The idle screen can appear before the player finishes booting.
        deck.wait("player boot settled", lambda: deck.rw(TICK_MS) >= 4500)
        deck.chord()
        deck.display(f"[{DRIVE}]")

    with (work / "bridge.log").open("w") as log:
        bridge = subprocess.Popen([args.bridge, "link", "--port", str(ports[0]),
                                   "--port", str(ports[1]), "--drive", f"{DRIVE}={image}"],
                                  stdout=log, stderr=subprocess.STDOUT)
        try:
            with ExitStack() as decks, ThreadPoolExecutor(max_workers=2) as pool:
                reference = decks.enter_context(launch(0))
                connect(reference)
                follower = decks.enter_context(launch(1))
                connect(follower)
                _, start = pool.map(load, (reference, follower))
                check_alignment(pool, reference, follower, work)
                phase_page(follower, start, "BEAT SYNC")
                print("PASS INFO Page 2 reports BEAT SYNC", flush=True)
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
    parser.add_argument("--stick", type=Path, help="existing GRID128 fixture")
    parser.add_argument("--work-dir", type=Path, help="retain the alignment trace and panel captures here")
    args = parser.parse_args()

    def run(work):
        work.mkdir(parents=True, exist_ok=True)
        image = args.stick or tr.build_stick(work / "beat.img", {
            "device_name": "BEAT", "playlist": "Beat",
            "tracks": [{"title": "GRID128", "bpm": BPM, "first_downbeat": 0, "bars": 48}],
        })
        try:
            check(args, image, work)
        except Exception:
            log = work / "bridge.log"
            if log.is_file():
                print(log.read_text(errors="replace")[-2600:], file=sys.stderr)
            raise

    if args.work_dir:
        run(args.work_dir)
    else:
        with tempfile.TemporaryDirectory(prefix="usbdjlink-beat-") as work:
            run(Path(work))


if __name__ == "__main__":
    main()
