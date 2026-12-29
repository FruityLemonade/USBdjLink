#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Check BEAT SELECT + MASTER TEMPO on two decks, and sync left on for the next track."""

import argparse
from contextlib import ExitStack
from pathlib import Path
import tempfile
import time

from check_usbb_beat import paired_frames
from check_usbb_link import ROOT, TICK_MS, tr
from check_usbb_phase import PLAY_FRAME
from check_usbb_sync_transport import (
    LOADED_TRACK, arm_follower, is_playing, symbol, two_decks, wait_for_clock,
)
from check_usbb_tempo import DSP_PITCH, FOLLOWING, OFF, PICKUP, nudge, signed_pitch, sync_state, toggle_sync

MASTER_TEMPO = 0x0CE6D0E0
PANEL_LEDS, PC_LED, USB_LED = 0x0C9D07BD, 0x04, 0x80     # status page 2 byte 5, as sent to the panel
BPM = {"first": (128, 126), "second": (124, 130)}


def effective_bpm(deck, base):
    return base * (10000 + signed_pitch(deck, DSP_PITCH)) / 10000


def started_in_beat_sync(deck, jumps):
    """The guests' clocks can drift apart under load, which Beat Sync takes for a jump and leaves
    for Tempo Sync. Such a step is counted."""
    return bool(deck.rb(deck.symbols["beat_enabled"])) or symbol(deck, "beat_jumps") > jumps


def fresh_beat_sync(deck):
    """The deck follows in Beat Sync now, whatever the emulated clocks did to it before."""
    if not deck.rb(deck.symbols["beat_enabled"]):
        toggle_sync(deck)
        deck.wait("sync off", lambda: sync_state(deck) in (OFF, PICKUP))
        arm_follower(deck)
    deck.wait("snapped to the beat", lambda: not deck.rb(deck.symbols["beat_snap_pending"]))


def claim(pool, new, old, new_bpm, old_bpm, what, beat, on=None):
    """BEAT SELECT + MASTER TEMPO on the follower (or `on`): roles swap and neither track is disturbed."""
    key_lock = new.rb(MASTER_TEMPO)
    snaps, jumps = symbol(old, "beat_snaps"), symbol(old, "beat_jumps")
    while True:
        new_jumps = symbol(new, "beat_jumps")
        if not beat or new.rb(new.symbols["beat_enabled"]):
            break
        fresh_beat_sync(new)
    tempo = effective_bpm(old, old_bpm)
    before = paired_frames(pool, new, old)
    toggle_sync(on or new, "master_tempo")
    new.wait(f"{what} is master", lambda: symbol(new, "sync_master"))
    old.wait("old master follows", lambda: sync_state(old) == FOLLOWING and not symbol(old, "sync_master"))
    after = paired_frames(pool, new, old)
    if symbol(new, "beat_jumps") == new_jumps:
        assert started_in_beat_sync(old, jumps) == beat, "the old master follows in the other mode"
    assert new.rb(MASTER_TEMPO) == key_lock, "the combo switched Master Tempo"
    assert is_playing(new) and is_playing(old)
    for (then, start), (now, end) in zip(before, after):
        assert end > start and end - start <= (now - then) * 75 * 1.2 + 8, "a playhead jumped"
    old.wait("same tempo on both", lambda: abs(effective_bpm(old, old_bpm) - effective_bpm(new, new_bpm)) < 0.05)
    assert abs(effective_bpm(new, new_bpm) - tempo) < 0.3, "the tempo changed with the roles"
    assert symbol(old, "beat_snaps") == snaps, "the old master jumped"
    lamps(new, True)
    lamps(old, False)
    print(f"PASS {what}: master at {effective_bpm(new, new_bpm):.2f} BPM, the old master follows", flush=True)


def lamps(deck, master):
    """The master lights PC and USB, any other deck only USB."""
    want = USB_LED | (PC_LED if master else 0)
    deck.wait("PC lamp " + ("on" if master else "off"),
              lambda: deck.rb(PANEL_LEDS) & (USB_LED | PC_LED) == want)


def next_track(deck, key="next"):
    track = deck.rh(LOADED_TRACK)
    for _ in range(4):              # the first "prev" goes to the start of the track
        deck.press(key)
        # A second "next" before the load shows would skip a track. "prev" needs quick presses.
        pressed = deck.rw(TICK_MS)
        while key == "next" and deck.rh(LOADED_TRACK) == track and deck.rw(TICK_MS) - pressed < 1000:
            time.sleep(0.05)
        if deck.rh(LOADED_TRACK) != track:
            break
    deck.wait("another track loaded", lambda: deck.rh(LOADED_TRACK) not in (0, track))
    deck.wait("it plays", lambda: is_playing(deck) and deck.rw(PLAY_FRAME) > 20)


def settled_ms(deck, ms):
    start = deck.rw(TICK_MS)
    deck.wait(f"{ms} ms", lambda: deck.rw(TICK_MS) - start >= ms)


def check(args, images, work):
    (first_bpm, first_next), (second_bpm, second_next) = BPM["first"], BPM["second"]
    with two_decks(args, images, work) as (pool, first, second, *_):
        lamps(first, symbol(first, "sync_master"))
        lamps(second, False)
        # Not following yet: the claim takes the role and nobody is made to follow.
        toggle_sync(first, "master_tempo")
        first.wait("first deck claimed", lambda: symbol(first, "sync_master"))
        assert sync_state(second) == OFF
        lamps(first, True)
        lamps(second, False)
        print("PASS a deck without a follower becomes master", flush=True)
        toggle_sync(second, "master_tempo")
        settled_ms(second, 300)
        assert symbol(first, "sync_master") and not symbol(second, "sync_master")
        print("PASS a paused deck does not take the role", flush=True)

        arm_follower(second)
        second.press("play")
        second.wait("follower playing", lambda: is_playing(second))
        claim(pool, second, first, second_bpm, first_bpm, "the follower in Beat Sync", 1)
        # On the master the same keys pass the role back.
        claim(pool, first, second, first_bpm, second_bpm, "passed back by the master", 1, on=second)
        fresh_beat_sync(second)
        nudge(second)
        claim(pool, second, first, second_bpm, first_bpm, "the follower in Tempo Sync", 0)
        claim(pool, first, second, first_bpm, second_bpm, "claimed back", 0)

        jumps = symbol(second, "beat_jumps")
        next_track(second)
        second.wait("the follower's next track in Beat Sync", lambda: sync_state(second) == FOLLOWING
                    and started_in_beat_sync(second, jumps))
        assert symbol(first, "sync_master")
        assert abs(effective_bpm(second, second_next) - effective_bpm(first, first_bpm)) < 6
        print("PASS the follower's next track is in Beat Sync by itself", flush=True)

        # It has been following once, so its sync is on.
        assert symbol(first, "sync_wanted")
        jumps = symbol(first, "beat_jumps")
        next_track(first)
        second.wait("the follower took over", lambda: symbol(second, "sync_master"))
        first.wait("the old master's next track follows", lambda: sync_state(first) == FOLLOWING)
        first.wait("same tempo", lambda: abs(effective_bpm(first, first_next)
                                             - effective_bpm(second, second_next)) < 0.05)
        assert started_in_beat_sync(first, jumps)
        print("PASS the master's next track follows the deck that took over", flush=True)

        toggle_sync(first)
        first.wait("sync off", lambda: sync_state(first) in (OFF, PICKUP))
        next_track(first, "prev")
        wait_for_clock(first)
        settled_ms(first, 2500)
        assert sync_state(first) in (OFF, PICKUP) and symbol(second, "sync_master")
        print("PASS sync switched off stays off for the next track", flush=True)

        second.press("play")
        second.wait("the paused deck is no longer master", lambda: not symbol(second, "sync_master"))
        lamps(second, False)
        print("PASS the PC lamp follows the master role", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flash", required=True)
    parser.add_argument("--map", required=True)
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"))
    parser.add_argument("--limit", type=float, default=120, help="host seconds per wait")
    parser.add_argument("--icount-shift", type=int,
                        help="use aligned QEMU instruction counting instead of real-time mode")
    parser.add_argument("--work-dir", type=Path, help="retain the panel captures and bridge log")
    args = parser.parse_args()

    with ExitStack() as stack:
        work = args.work_dir or Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="usbdjlink-master-")))
        work.mkdir(parents=True, exist_ok=True)
        images = [tr.build_stick(work / f"{name}.img", {
            "device_name": name.upper(), "playlist": "Master",
            "tracks": [{"title": title + str(bpm), "bpm": bpm, "first_downbeat": 0, "bars": bars}
                       for title, bpm, bars in zip(("GRID", "NEXT"), bpms, (50, 32))],
        }) for name, bpms in BPM.items()]
        try:
            check(args, images, work)
        except Exception:
            print((work / "bridge.log").read_text(errors="replace")[-2600:], flush=True)
            raise


if __name__ == "__main__":
    main()
