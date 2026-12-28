#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Eject a stick with USB STOP from emulated decks, with a real mount behind it.

Linux only, run as root: the export is copied to a small ext4 image and mounted
through a loop device, which a debug bridge takes for a USB stick. The bridge has
to close its files and unmount it for the check to pass. Two decks share it.
"""

import argparse
import os
import shutil
import subprocess
import time
from pathlib import Path

from check_usbb_link import LIST, MOUNTED, ROOT, TICK_MS, USB_MOUNTED, boot, free_udp_port, tbl
from check_usbb_shared_media import close_cues, cues, files, find_anlz, memory_cues

EJECTING = 8
LABEL = "EJECT ME"
HOLD_MS = 2000


class Stick:
    """An export on a mounted loop device."""

    def __init__(self, work, export):
        self.image, self.path = work / "stick.ext4", work / LABEL
        self.path.mkdir(parents=True, exist_ok=True)
        with self.image.open("wb") as image:
            image.truncate(128 << 20)
        subprocess.run(["mkfs.ext4", "-q", "-F", self.image], check=True)
        self.device = subprocess.check_output(
            ["losetup", "--find", "--show", self.image], text=True).strip()
        self.mount()
        for name, data in files(export).items():
            target = self.path / name.lstrip("/")
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
        self.umount()
        self.mount()

    def mounted(self):
        return any(line.split()[0] == self.device for line in open("/proc/self/mounts"))

    def mount(self):
        subprocess.run(["mount", self.device, self.path], check=True)

    def umount(self):
        subprocess.run(["umount", self.path], check=True)

    def close(self):
        if self.mounted():
            self.umount()
        subprocess.run(["losetup", "--detach", self.device], check=True)

    def fsck(self):
        subprocess.run(["e2fsck", "-fn", self.image], check=True, capture_output=True)


def ticks(deck, ms):
    started = deck.rw(TICK_MS)
    deck.wait(f"{ms} ms", lambda: deck.rw(TICK_MS) - started >= ms)


def stop(deck, hold=HOLD_MS):
    deck.key("usb_stop", hold)


def to_track_list(deck, title, start=0):
    start, _ = deck.display(f"[{LABEL}]", start=start)
    ticks(deck, 300)
    deck.press("enter")
    start, line = deck.display("[.ARTIST.]", "[.TRACK.]", start=start)
    deck.wait_for_library()
    if "tag=25/02/03" in line:
        deck.turn(2)
        start, _ = deck.display("tag=01/02/27", "[.TRACK.]", start=start)
    deck.press("enter")
    deck.display(f"[{title}]", start=start)


def play(deck, title):
    deck.press("enter")
    deck.wait("playing", lambda: deck.rb(tbl.STATE_USB) == 3)
    ticks(deck, 2000)


def select(deck, stick):
    """Wait until the drive list holds the stick again."""
    assert stick.mounted()
    deck.wait("stick listed", lambda: deck.link("drives") == 1)
    ticks(deck, 500)


def ejected(deck, stick, start):
    deck.display(f"[{LABEL}] | [SAFE TO REMOVE]", start=start)
    assert not stick.mounted(), "the deck said SAFE TO REMOVE with the stick still mounted"
    assert deck.link("status") == LIST and deck.link("drive") == 0
    assert not deck.rb(USB_MOUNTED)


def check(args):
    work = args.work_dir
    work.mkdir(parents=True, exist_ok=True)
    stick = Stick(work, args.stick)
    ports = [free_udp_port(), free_udp_port()]
    log_path = work / "bridge.log"
    script = "6000:usb:300,6050:pc:300"
    exported = files(args.stick)

    def deck(port):
        return boot(args, args.stick, port, script, icount=args.icount,
                    extra_env={"CDJ_PANEL_KEYSOCK": f"eject-{port}"})

    with log_path.open("w") as log:
        bridge = subprocess.Popen(
            [args.bridge, "link", "--auto-usb", "--port", str(ports[0]), "--port", str(ports[1])],
            env={**os.environ, "USBDJLINK_TEST_DISK": stick.device},
            stdout=log, stderr=subprocess.STDOUT)
        try:
            with deck(ports[0]) as a, deck(ports[1]) as b:
                to_track_list(a, args.title)
                to_track_list(b, args.title)
                play(a, args.title)

                stop(a, 500)
                ticks(a, 2500)
                assert a.rb(tbl.STATE_USB) == 3 and a.link("status") == MOUNTED
                print("PASS a short press of USB STOP does nothing", flush=True)

                start = len(a.lines)
                stop(a)
                a.display(f"[{LABEL}] | [STILL IN USE]", start=start)
                ticks(a, 3500)
                assert a.rb(tbl.STATE_USB) == 3 and a.link("status") == MOUNTED
                assert stick.mounted() and b.link("status") == MOUNTED
                print("PASS a stick another deck has open is refused, and playback goes on",
                      flush=True)

                for _ in range(4):
                    if b.link("status") == LIST:
                        break
                    b.press("back")
                    ticks(b, 1200)
                assert b.link("status") == LIST
                time.sleep(5)
                other = len(b.lines)

                holder = (stick.path / "holder").open("w")
                start = len(a.lines)
                stop(a)
                a.display("[EJECTING]", start=start)
                start, _ = a.display(f"[{LABEL}] | [STILL IN USE]", start=start)
                assert stick.mounted()
                holder.close()
                a.wait("message over", lambda: a.link("drives") == 1)
                ticks(a, 3500)
                print("PASS a stick another program keeps busy is not called safe, and comes back",
                      flush=True)

                to_track_list(a, args.title, start)
                play(a, args.title)
                before = cues(a)
                a.press("beat_4")
                a.wait("looping", lambda: a.rb(tbl.STATE_USB) == 4)
                start = len(a.lines)
                stop(a)
                ticks(a, 1000)
                a.press("memory")           # with USB STOP already down
                a.wait("loop stored", lambda: len(cues(a)) == len(before) + 1)
                stored = cues(a)
                ejected(a, stick, start)
                assert a.rb(tbl.STATE_USB) not in (3, 4)
                b.display("[NO DEVICE]", start=other)
                print("PASS USB STOP while playing unmounts the stick and takes it off both decks",
                      flush=True)

                stick.mount()
                saved = memory_cues((stick.path / find_anlz(exported, args.title).lstrip("/"))
                                    .read_bytes())
                assert close_cues(stored, saved) and close_cues(saved, stored), (stored, saved)
                print("PASS a loop saved just before the eject is on the stick", flush=True)
                select(a, stick)
                stop(a)                     # SAFE TO REMOVE is still up
                ticks(a, 3500)
                assert stick.mounted() and a.link("status") == LIST
                print("PASS with a message over the drive list, USB STOP only closes it", flush=True)

                # A mount that only another mount namespace can see.
                hidden = subprocess.Popen(["unshare", "--mount", "--propagation", "private",
                                           "sleep", "1000"])
                try:
                    time.sleep(1)
                    start = len(a.lines)
                    stop(a)
                    a.display(f"[{LABEL}] | [STILL IN USE]", start=start)
                    assert not stick.mounted()
                finally:
                    hidden.terminate()
                    hidden.wait()
                print("PASS a mount in another namespace is not called safe", flush=True)

                stick.fsck()
                stick.mount()
                select(a, stick)
                ticks(a, 3500)
                start = len(a.lines)
                stop(a)
                ejected(a, stick, start)
                print("PASS USB STOP in the drive list ejects the highlighted stick", flush=True)
                for d in (a, b):
                    for counter in ("timeouts", "errors", "rx_bad", "mount_error"):
                        assert d.link(counter) == 0, f"nonzero link counter {counter}"
        except Exception:
            print(log_path.read_text()[-3000:], flush=True)
            raise
        finally:
            bridge.terminate()
            bridge.wait(timeout=5)
            stick.close()
            shutil.rmtree(stick.path, ignore_errors=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flash", required=True)
    parser.add_argument("--map", required=True)
    parser.add_argument("--stick", type=Path, required=True, help="FAT image of an export")
    parser.add_argument("--title", default="GRID128", help="first title in its TRACK list")
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"))
    parser.add_argument("--limit", type=float, default=60, help="host seconds per wait")
    parser.add_argument("--icount", default="shift=4,sleep=off")
    parser.add_argument("--work-dir", type=Path, required=True)
    check(parser.parse_args())
