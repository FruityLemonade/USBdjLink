#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Check that `link --lan-serve` serves a folder export to Pro DJ Link players.

The bridge runs on loopback (`--lan-interface lo0`), so nothing is sent on a
real network. examples/lan_client.rs, built from prolink's own clients, then
does what a deck does after it has found the bridge: it asks for the dbserver
port, browses the root menu and the track list, reads one track's metadata and
track info, mounts the USB slot over NFS and reads export.pdb.

Discovery and status are not covered: a deck on the network is needed for
those. The portmapper binds UDP 111, which macOS allows without root.

  usage: tools/check_lan_serve.py EXPORT_FOLDER
         [--bridge target/debug/cdj850-bridge]
         [--client target/debug/examples/lan_client]
"""

import argparse
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("export", type=Path)
    parser.add_argument("--bridge", default=ROOT / "target/debug/cdj850-bridge")
    parser.add_argument("--client", default=ROOT / "target/debug/examples/lan_client")
    parser.add_argument("--timeout", type=float, default=30)
    args = parser.parse_args()

    pdb = args.export / "PIONEER/rekordbox/export.pdb"
    if not pdb.is_file():
        sys.exit(f"{args.export} has no PIONEER/rekordbox/export.pdb")

    bridge = subprocess.Popen(
        [args.bridge, "link", "--lan-interface", "lo0", "--lan-serve", str(args.export)],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    failed = False
    try:
        deadline = time.monotonic() + args.timeout
        for line in bridge.stdout:
            print(f"  bridge: {line.rstrip()}", flush=True)
            if "players see" in line:
                break
            if "cannot serve" in line or time.monotonic() > deadline:
                sys.exit("FAIL the bridge did not offer the export to players")
        else:
            sys.exit(f"FAIL the bridge exited with {bridge.wait()}")
        print("PASS the bridge claims a player number and mounts the export as USB", flush=True)

        client = subprocess.run([args.client, "127.0.0.1", "usb"], capture_output=True,
                                text=True, timeout=args.timeout)
        output = client.stdout + client.stderr
        for line in output.splitlines():
            print(f"  client: {line[:160]}")
        checks = [
            ("dbserver answers the root menu", "root menu:" in output and "TRACK" in output),
            ("the track list is not empty",
             any(line.startswith("tracks: ") and line != "tracks: 0" for line in output.splitlines())),
            ("track info carries a path and size", "path: \"/" in output and "size: 0," not in output),
            ("NFS reads export.pdb whole", f"export.pdb: {pdb.stat().st_size} bytes" in output),
            ("the client finished", client.returncode == 0 and output.rstrip().endswith("ok")),
        ]
        for what, passed in checks:
            print(f"{'PASS' if passed else 'FAIL'} {what}", flush=True)
            failed |= not passed
    finally:
        bridge.terminate()
        try:
            bridge.wait(timeout=5)
        except subprocess.TimeoutExpired:
            bridge.kill()
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
