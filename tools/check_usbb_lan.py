#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Check that a link deck browses and plays a LAN player's stick through the bridge.

A loopback NFS server (examples/nfs_peer.rs, built from prolink) stands in for a
Pro DJ Link player's USB slot. The bridge reads it with --lan-peer, so no
discovery traffic is involved. The check plays a track from the player's
stick, seeks back to its start, ejects the stick by stopping the server, and
inserts it again.
"""

import argparse
import shutil
import subprocess
import tempfile
from contextlib import ExitStack
from pathlib import Path

from check_usb_hotplug import quiesce
from check_usbb_link import LIST, ROOT, TICK_MS, boot, free_udp_port, tbl
from check_usbb_phase import load
from check_usbb_shared_media import PLAY_FRAME, TITLE, files

DRIVE = "USB at 127.0.0.1"


def extract(image, folder):
    for path, data in files(image).items():
        target = folder / path.lstrip("/")
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)


def start_peer(args, folder, port, log):
    peer = subprocess.Popen([args.peer, str(folder), str(port)], stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True)
    for line in peer.stdout:
        log.write(line)
        log.flush()
        if line.strip() == "ready":
            return peer
    raise RuntimeError(f"NFS peer exited with {peer.wait()}")


def stop(process):
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()


def wait_log(deck, path, text, what):
    deck.wait(what, lambda: text in path.read_text())


def check(args, folder):
    port, portmap = free_udp_port(), free_udp_port()
    log_path = args.work_dir / "bridge.log"
    peer_log = (args.work_dir / "peer.log").open("w")
    with log_path.open("w") as log, ExitStack() as stack:
        peer = start_peer(args, folder, portmap, peer_log)
        stack.callback(lambda: stop(peer))
        bridge = subprocess.Popen(
            [args.bridge, "link", "--port", str(port), "--lan-peer", f"127.0.0.1:{portmap}"],
            stdout=log, stderr=subprocess.STDOUT)
        stack.callback(lambda: stop(bridge))
        deck = stack.enter_context(boot(args, args.stick, port, "6000:usb:300,6050:pc:300",
                                        icount=args.icount,
                                        extra_env={"CDJ_PANEL_KEYSOCK": f"lan-deck-{port}"}))
        wait_log(deck, log_path, f"Drive available: {DRIVE}", "bridge mounts the player's USB")
        start = load(deck, DRIVE, TITLE)
        print(f"PASS the selector lists {DRIVE} and it loads and plays {TITLE}", flush=True)

        played = deck.rw(TICK_MS)
        deck.wait("10 s of playback", lambda: deck.rw(TICK_MS) - played > 10000)
        assert deck.rb(tbl.STATE_USB) == 3, deck.rb(tbl.STATE_USB)
        for counter in ("timeouts", "errors", "rx_bad", "mount_error"):
            assert deck.link(counter) == 0, f"nonzero link counter {counter}"
        print("PASS 10 s of playback from the player's stick with zero link errors", flush=True)

        before = deck.rw(PLAY_FRAME)
        deck.press("prev")
        deck.wait("jump back to the track start", lambda: deck.rw(PLAY_FRAME) < before // 2)
        restart = deck.rw(PLAY_FRAME)
        deck.wait("playback from the start",
                  lambda: deck.rb(tbl.STATE_USB) == 3 and deck.rw(PLAY_FRAME) > restart + 300)
        assert deck.link("errors") == 0 and deck.link("timeouts") == 0
        print(f"PASS TRACK SEARCH seeks back from frame {before} to {restart} "
              "and playback continues", flush=True)

        start = len(deck.lines)
        stop(peer)
        wait_log(deck, log_path, "was removed", "bridge notices the eject")
        start, _ = deck.display("[NO DEVICE]", start=start)
        assert deck.link("drive") == 0 and deck.link("status") == LIST
        print("PASS ejecting the player's stick returns the deck to an empty selector", flush=True)

        peer = start_peer(args, folder, portmap, peer_log)
        start, _ = deck.display(f"[{DRIVE}]", start=start)
        quiesce(deck)
        load(deck, DRIVE, TITLE, start=start)
        print("PASS the stick returns to the selector and plays again", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--flash", required=True)
    parser.add_argument("--map", required=True)
    parser.add_argument("--stick", type=Path, required=True, help=f"export with a {TITLE} track")
    parser.add_argument("--bridge", default=str(ROOT / "target/debug/cdj850-bridge"))
    parser.add_argument("--peer", default=str(ROOT / "target/debug/examples/nfs_peer"),
                        help="build with: cargo build --example nfs_peer")
    parser.add_argument("--limit", type=float, default=240, help="host seconds per wait")
    parser.add_argument("--icount", default="shift=4,sleep=off")
    parser.add_argument("--work-dir", type=Path, required=True)
    args = parser.parse_args()
    args.work_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="usbdjlink-lan-") as work:
        folder = Path(work) / "stick"
        extract(args.stick, folder)
        check(args, folder)


if __name__ == "__main__":
    main()
