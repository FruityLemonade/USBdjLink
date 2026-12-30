#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Check that two decks follow one master at the same time.

Checks roles and tempo only. Three emulated decks can run below real time, so
this says nothing about how closely the beats line up.
"""

import argparse
from contextlib import ExitStack, contextmanager
from pathlib import Path
import subprocess
import tempfile

from check_usbb_link import ROOT, TICK_MS, boot, free_udp_port, tr
from check_usbb_phase import load
from check_usbb_sync_transport import (
    ATTACH_ATTEMPTS, is_playing, suspended, symbol, wait_for_clock,
)
from check_usbb_tempo import (
    DSP_PITCH, FOLLOWING, OFF, PICKUP, signed_pitch, sync_state, toggle_sync,
)

BPMS = (128, 124, 126)
GRANTED, MASTER = 0x8000, 0xC000     # in the bridge's answer to a deck


def effective_bpm(deck, base):
    return base * (10000 + signed_pitch(deck, DSP_PITCH)) / 10000


def role(deck):
    return deck.rw(deck.symbols["tempo_reference"]) & MASTER


def one_leads(decks):
    """An emulated deck whose audio stalls loses the lead or drops its request: ask again."""
    for deck in reversed(decks):
        # The first request makes one of the other decks the master.
        led = any(symbol(other, "sync_master") for other in decks if other is not deck)
        nobody_leads = not any(symbol(other, "sync_master") for other in decks)
        if sync_state(deck) in (OFF, PICKUP) and (led or nobody_leads and deck is decks[-1]):
            toggle_sync(deck)
            start = deck.rw(TICK_MS)
            deck.wait("an answer", lambda: sync_state(deck) == FOLLOWING or deck.rw(TICK_MS) - start > 3000)
    return settled(decks)


def settled(decks):
    roles = sorted((role(deck), sync_state(deck) == FOLLOWING) for deck in decks)
    return roles == [(GRANTED, True), (GRANTED, True), (MASTER, False)]


def same_tempo(decks):
    tempos = [effective_bpm(deck, bpm) for deck, bpm in zip(decks, BPMS)]
    return max(tempos) - min(tempos) < 0.05


@contextmanager
def connect(args, image, ports):
    """Boot a deck and open the drive list. A boot now and then misses the USB
    attachment, so each deck has spare ports for another try."""
    for port in ports:
        with boot(args, image, port, icount=False,
                  extra_env={"CDJ_PANEL_KEYSOCK": f"three-decks-{port}"}) as deck:
            deck.display("[NO DISC]")
            deck.wait("player boot settled", lambda: deck.rw(TICK_MS) >= 4500)
            deck.chord()
            try:
                deck.wait_line("display mode", f"[SET {BPMS[0]}]", timeout=18)
            except TimeoutError:
                if port == ports[-1]:
                    raise
                print("Retrying a deck after USB attachment timed out", flush=True)
            else:
                yield deck
                return


def check(args, images, work):
    ports = [free_udp_port() for _ in range(len(BPMS) * ATTACH_ATTEMPTS)]
    with (work / "bridge.log").open("w") as log, ExitStack() as stack:
        bridge = subprocess.Popen(
            [args.bridge, "link", *(arg for port in ports for arg in ("--port", str(port))),
             *(arg for bpm, image in zip(BPMS, images) for arg in ("--drive", f"SET {bpm}={image}"))],
            stdout=log, stderr=subprocess.STDOUT)
        stack.callback(bridge.wait)
        stack.callback(bridge.terminate)
        decks = []
        for index, (bpm, image) in enumerate(zip(BPMS, images)):
            # The decks that are ready stand still while the next one boots.
            with ExitStack() as still:
                for deck in decks:
                    still.enter_context(suspended(deck))
                deck = stack.enter_context(connect(args, image, ports[index::len(BPMS)]))
                start, _ = deck.display(f"[SET {BPMS[0]}]")
                if index:
                    deck.turn(index)
                    start, _ = deck.display("tag=01/", f"[SET {bpm}]", start=start)
                load(deck, f"SET {bpm}", f"GRID{bpm}", start=max(start - 1, 0))
                # The emulated audio does not come back if it is stopped while playing.
                deck.press("play")
                deck.wait("track paused", lambda: not is_playing(deck))
            decks.append(deck)
        third = decks[-1]
        for deck in decks:
            deck.press("play")
            deck.wait("track playing", lambda: is_playing(deck))
        for deck in decks:
            wait_for_clock(deck)
        try:
            third.wait("two decks follow the third", lambda: one_leads(decks))
            start = third.rw(TICK_MS)
            third.wait("2 s in sync", lambda: third.rw(TICK_MS) - start > 2000)
            assert settled(decks), "a deck lost its role"
            third.wait("one tempo on all three", lambda: same_tempo(decks))
        except (AssertionError, TimeoutError):
            for deck, bpm in zip(decks, BPMS):
                print(f"{bpm}: role {role(deck):#x}, sync state {sync_state(deck)}, "
                      f"playing {is_playing(deck)}, {effective_bpm(deck, bpm):.2f} BPM", flush=True)
            raise
        leader = next(deck for deck in decks if role(deck) == MASTER)
        index = decks.index(leader)
        print(f"PASS two decks follow deck {index + 1} at {effective_bpm(leader, BPMS[index]):.2f} BPM", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flash", required=True)
    parser.add_argument("--map", required=True)
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"))
    parser.add_argument("--limit", type=float, default=120, help="host seconds per wait")
    parser.add_argument("--work-dir", type=Path, help="retain the logs here")
    args = parser.parse_args()

    with ExitStack() as stack:
        work = args.work_dir or Path(stack.enter_context(
            tempfile.TemporaryDirectory(prefix="usbdjlink-three-decks-")))
        work.mkdir(parents=True, exist_ok=True)
        images = [tr.build_stick(work / f"{bpm}.img", {
            "device_name": f"SET {bpm}", "playlist": "Three",
            "tracks": [{"title": f"GRID{bpm}", "bpm": bpm, "first_downbeat": 0, "bars": 80}],
        }) for bpm in BPMS]
        try:
            check(args, images, work)
        except Exception:
            print((work / "bridge.log").read_text(errors="replace")[-2600:], flush=True)
            raise


if __name__ == "__main__":
    main()
