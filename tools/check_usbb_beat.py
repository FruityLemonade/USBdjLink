#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Verify nearest-beat snaps and a jog nudge's switch to Tempo Sync."""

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

from check_usbb_link import ROOT, TICK_MS, boot, cdj_panelsock, free_udp_port, tbl, tr
from check_usbb_phase import DRIVE, PLAY_FRAME, load, phase_page
from check_usbb_tempo import (
    FOLLOWING, DSP_PITCH, DSP_SPEED, K0, expect_pitch, set_fader, signed_pitch, sync_state,
    toggle_sync,
)

BPM = 128
FRAMES_PER_SECOND = 75
FRAMES_PER_BEAT = FRAMES_PER_SECOND * 60 / BPM
BEATS_PER_BAR = 4
PANEL_JOG_POSITION = 0x0CE6C988


class AlignmentSample(NamedTuple):
    reference_frame: int
    error: float
    bend: int
    locked: bool


def beat_error(reference, follower, cycle=1):
    return ((reference - follower) / FRAMES_PER_BEAT + cycle / 2) % cycle - cycle / 2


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


def create_offset(reference, follower, offset):
    for deck in (reference, follower):
        deck.wait("two seconds of playback", lambda: deck.rw(PLAY_FRAME) >= 2 * FRAMES_PER_SECOND)
    # Offset the two guests before measuring. During acquisition both decks
    # run continuously against the same host clock.
    reference.q("stop")
    try:
        anchor = reference.rw(PLAY_FRAME)
        frame = follower.rw(PLAY_FRAME)
        goal = frame + round((anchor + offset * FRAMES_PER_BEAT - frame)
                             % (BEATS_PER_BAR * FRAMES_PER_BEAT))
        deadline = time.monotonic() + follower.limit
        while follower.rw(PLAY_FRAME) < goal:
            if time.monotonic() >= deadline:
                raise TimeoutError("follower did not reach the intended bar offset")
            time.sleep(0.005)
    finally:
        reference.q("cont")
    reference.wait("reference playback resumed", lambda: reference.rw(PLAY_FRAME) > anchor + 15)
    follower.wait("fresh reference clock after resume", lambda: follower.rw(follower.symbols["phase_peer"])
                  and follower.rw(TICK_MS) - follower.rw(follower.symbols["phase_peer_at"]) < 100)


def check_alignment(pool, reference, follower, work, offset, *, sustain=False):
    samples = []
    lock_address = follower.symbols["usbb_beat_locked"]
    bend_address = follower.symbols["usbb_beat_bend"]
    snap_address = follower.symbols["usbb_beat_snaps"]
    snap_blocks = follower.symbols["usbb_beat_snap_blocks"]
    snaps = follower.rw(snap_address)
    snap = 0
    snap_frame = None
    aligned = False
    direction = 1 if offset > 1.5 else -1

    # Issue the chord without blocking on key release. Keep watching the
    # playhead throughout engagement and acquisition.
    follower.hold("beat_select")
    key_held = True
    try:
        follower.wait("BEAT SELECT held", lambda: follower.rh(K0) & 0x40)
        # A guest can briefly run ahead as the reference resumes. Check
        # the actual phase before sending the chord.
        for _ in range(3):
            create_offset(reference, follower, offset)
            previous = paired_frames(pool, reference, follower)
            first_ref, first_follow = (sample[1] for sample in previous)
            initial = beat_error(first_ref, first_follow, BEATS_PER_BAR)
            if abs(initial) >= 0.75 and 0.14 <= direction * beat_error(first_ref, first_follow) <= 0.4:
                break
        else:
            raise AssertionError(f"could not establish the intended snap direction from {initial:+.3f} beats")
        ref = first_ref
        started = time.monotonic()
        follower.key("tempo", 120)
        with (work / f"alignment-{direction:+d}.csv").open("w", buffering=1) as out:
            out.write("seconds,reference_frame,follower_frame,error_beats,bar_error,snaps,locked\n")
            while (ref - first_ref < 8 * FRAMES_PER_SECOND
                   and time.monotonic() - started < follower.limit):
                current = paired_frames(pool, reference, follower)
                check_playhead(previous[0], current[0], extra_frames=6)
                count = follower.rw(snap_address)
                if count != snaps and not snap:
                    assert count == snaps + 1
                    snap = follower.rw(snap_blocks)
                    if snap & 0x80000000:
                        snap -= 1 << 32
                    assert 0 < direction * snap <= FRAMES_PER_BEAT * 7 / 2 + 1, snap
                    assert current[0][1] - first_ref < FRAMES_PER_BEAT * 1.5
                    snap_frame = current[0][1]
                previous = current
                (ref_time, ref), (follow_time, follow) = current
                if key_held and follow_time - started > 0.25:
                    follower.release("beat_select")
                    key_held = False
                if abs(ref_time - follow_time) < 0.025:
                    error = beat_error(ref, follow)
                    bar_error = beat_error(ref, follow, BEATS_PER_BAR)
                    bend = follower.rw(bend_address)
                    if bend & 0x80000000:
                        bend -= 1 << 32
                    locked = follower.rw(lock_address)
                    samples.append(AlignmentSample(ref, abs(error), bend, bool(locked)))
                    out.write(f"{follow_time - started:.5f},{ref},{follow},{error:.5f},"
                              f"{bar_error:.5f},{count - snaps},{locked}\n")
                    if not aligned and snap_frame is not None:
                        assert ref - snap_frame < FRAMES_PER_BEAT / 2, "snap did not align beats"
                        if abs(error) <= 0.125 and abs(bar_error) >= 0.75:
                            aligned = True
                            print(f"PASS follower snapped {snap:+d} PCM blocks with the bars still "
                                  f"{abs(bar_error):.2f} beats apart", flush=True)
                            if not sustain:
                                break
                    if len(samples) >= 20:
                        tail = [row for row in samples
                                if ref - row.reference_frame <= 1.5 * FRAMES_PER_SECOND]
                        span = tail[-1].reference_frame - tail[0].reference_frame
                        if aligned and abs(bar_error) >= 0.75 and span >= 1.35 * FRAMES_PER_SECOND and all(
                            row.error <= 0.125 and row.locked for row in tail
                        ):
                            break
                time.sleep(0.04)
            else:
                raise AssertionError((f"beats never settled from {initial:+.3f} beats",
                                      snap, samples[-10:]))
    finally:
        if key_held:
            follower.release("beat_select")

    assert follower.rw(snap_address) == snaps + 1
    assert max(abs(row.bend) for row in samples) <= 400
    assert signed_pitch(reference, DSP_PITCH) == 0
    assert sync_state(follower) == FOLLOWING
    assert both_playing(reference, follower)
    if sustain:
        print(f"PASS sustained nearest-beat lock at "
              f"{statistics.median(row.error for row in tail):.3f} beat median", flush=True)


def both_playing(reference, follower):
    return reference.rb(tbl.STATE_USB) == follower.rb(tbl.STATE_USB) == 3


def check_jog(reference, follower, direction):
    symbols = follower.symbols
    position = follower.rh(PANEL_JOG_POSITION)
    bend = symbols["usbb_beat_bend"]
    locked = symbols["usbb_beat_locked"]
    enabled = symbols["beat_enabled"]
    snap_address = symbols["usbb_beat_snaps"]
    snaps = follower.rw(snap_address)
    assert follower.rb(enabled) and sync_state(follower) == FOLLOWING
    phase_address = reference.symbols["phase_local"]
    reference.wait("reference is publishing phase", lambda: reference.rw(phase_address) & 0xFFFF)
    reference_period = reference.rw(phase_address) & 0xFFFF
    reference_bpm = reference.rw(reference.symbols["phase_local_bpm"])
    normal_speed = follower.rw(DSP_SPEED) & 0x3FFFFF

    def send(message):
        cdj_panelsock.send(follower.keysock, message)

    def nudged():
        nonlocal position
        position = (position + direction * 80) & 0xFFFF
        send(f"0x09:{position >> 8}:0:lvl")
        send(f"0x0a:{position & 255}:0:lvl")
        send("0x0b:1:0:lvl")
        send("0x0c:22:0:lvl")  # Period 278.
        send("0x0d:0xc0:180:or" if direction > 0 else "0x0d:0x80:180:or")
        speed = follower.rw(DSP_SPEED) & 0x3FFFFF
        period = follower.rw(symbols["phase_local"]) & 0xFFFF
        return (not follower.rb(enabled) and direction * (speed - normal_speed) > 0x2000
                and period and direction * (reference_period - period) > 4 and not follower.rw(bend))

    try:
        follower.wait("jog bends the DSP and switches the follower to Tempo Sync", nudged)
        assert abs(follower.rw(symbols["phase_local_bpm"]) - reference_bpm) <= 5
    finally:
        send("0x0b:0:0:lvl")
        send("0x0c:0:0:lvl")

    released = follower.rw(TICK_MS)
    follower.wait("playback continues after releasing the jog",
                  lambda: follower.rw(TICK_MS) - released >= 700)
    assert not follower.rb(enabled) and not follower.rw(locked) and not follower.rw(bend)
    assert follower.rw(snap_address) == snaps and sync_state(follower) == FOLLOWING
    assert both_playing(reference, follower)
    print(f"PASS {'forward' if direction > 0 else 'backward'} jog leaves Tempo Sync active "
          "after release without snapping", flush=True)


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
        return boot(args, image, port, "6000:usb:300,6050:pc:300", icount=icount,
                    extra_env={"CDJ_PANEL_KEYSOCK": f"beat-deck-{port}",
                               "CDJ_ICOUNT_MAXLAG_MS": "5",
                               "CDJ850_SCIF1_CAPTURE": str(work / f"deck-{index + 1}.scif1")})

    with (work / "bridge.log").open("w") as log:
        bridge = subprocess.Popen([args.bridge, "link", "--port", str(ports[0]),
                                   "--port", str(ports[1]), "--drive", f"{DRIVE}={image}"],
                                  stdout=log, stderr=subprocess.STDOUT)
        try:
            with ExitStack() as decks, ThreadPoolExecutor(max_workers=2) as pool:
                reference = decks.enter_context(launch(0))
                reference.display(f"[{DRIVE}]")
                reference.q("stop")
                try:
                    follower = decks.enter_context(launch(1))
                    follower.display(f"[{DRIVE}]")
                finally:
                    reference.q("cont")
                _, start = pool.map(load, (reference, follower))
                check_alignment(pool, reference, follower, work, 1.27)
                check_jog(reference, follower, 1)
                start = phase_page(follower, start, "TEMPO SYNC")
                try:
                    set_fader(reference, 0x6000)
                    reference.wait("master's tempo changed",
                                   lambda: signed_pitch(reference, DSP_PITCH) > 100)
                    expect_pitch(follower, signed_pitch(reference, DSP_PITCH), tolerance=2)
                    assert not follower.rb(follower.symbols["beat_enabled"])
                finally:
                    set_fader(reference, 0x8000)
                expect_pitch(reference, 0)
                expect_pitch(follower, 0, tolerance=2)
                print("PASS the nudged follower tracks changes to the master's BPM", flush=True)
                toggle_sync(follower)
                follower.wait("sync off", lambda: sync_state(follower) != FOLLOWING)
                check_alignment(pool, reference, follower, work, 1.73, sustain=True)
                follower.display("[PHASE METER]", "[BEAT SYNC]", start=start)
                print("PASS switching sync off and on snaps to the nearest beat and restores Beat Sync",
                      flush=True)
                check_jog(reference, follower, -1)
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
