#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Build the small FAT12 rekordbox export the `usbb_ramdisk` firmware mod serves from RAM.

The payload region of the CDJ-850 loader holds 1,507,292 bytes for code and data, so
the export has one short track (GRID128, 1 bar at 128 BPM, 2.9 s of WAV) and room for
the USBMNG.DAT the deck writes at mount (384 KB). Writes {OUT}.part (the bare FAT12
partition the payload links) and {OUT} (the same partition behind an MBR at LBA 63,
for a stock USB-A run).

  CDJ850_EMU_DIR=~/Documents/cdj-nxs2 \\
    $CDJ850_EMU_DIR/.venv/bin/python tools/make_ram_image.py /tmp/usbdjlink-ram.img
"""
import argparse
import os
import struct
import sys
import tempfile
from pathlib import Path

EMU = Path(os.environ.get("CDJ850_EMU_DIR", Path.home() / "Documents" / "cdj-nxs2")).resolve()
sys.path.insert(0, str(EMU / "scripts" / "debug"))
import cdj850_trace as tr  # noqa: E402
from pyfatfs.PyFat import PyFat  # noqa: E402
from pyfatfs.PyFatFS import PyFatFS  # noqa: E402

SECTOR = 512
PART_LBA = 63
SPEC = {
    "device_name": "RAMDISK",
    "playlist": "Trace",
    "tracks": [{"title": "GRID128", "bpm": 128, "first_downbeat": 0, "bars": 1}],
}


def copy_tree(src, dst, path="/"):
    for name in sorted(src.listdir(path)):
        p = path.rstrip("/") + "/" + name
        if src.getinfo(p).is_dir:
            dst.makedir(p)
            copy_tree(src, dst, p)
        else:
            dst.writebytes(p, src.readbytes(p))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out", help="MBR image; the bare partition goes to <out>.part")
    ap.add_argument("--kib", type=int, default=1200, help="partition size in KiB")
    a = ap.parse_args()
    out = Path(a.out)
    part = Path(str(out) + ".part")

    work = Path(tempfile.mkdtemp(prefix="usbdjlink-ram-"))
    big = work / "stick.img"
    tr.build_stick(big, SPEC)
    big_part = work / "stick.part"
    with open(big, "rb") as f, open(big_part, "wb") as g:
        f.seek(PART_LBA * SECTOR)
        g.write(f.read())

    sectors = a.kib * 1024 // SECTOR
    with open(part, "wb") as f:
        f.truncate(sectors * SECTOR)
    pf = PyFat()
    pf.mkfs(str(part), PyFat.FAT_TYPE_FAT12, size=sectors * SECTOR, label="CDJ")
    pf.close()
    src = PyFatFS(str(big_part), preserve_case=True)
    dst = PyFatFS(str(part), preserve_case=True)
    copy_tree(src, dst)
    src.close()
    dst.close()

    # The payload driver serves the partition alone (vol+0x2C = 0); hidden sectors 0.
    blob = part.read_bytes()
    mbr = bytearray(SECTOR)
    mbr[0x1BE:0x1CE] = struct.pack("<B3sB3sII", 0x80, b"\x01\x01\x00", 0x01, b"\xfe\xff\xff",
                                   PART_LBA, sectors)
    mbr[0x1FE:0x200] = b"\x55\xaa"
    hidden = bytearray(blob[:SECTOR])
    hidden[0x1C:0x20] = struct.pack("<I", PART_LBA)
    out.write_bytes(bytes(mbr) + bytes(SECTOR * (PART_LBA - 1)) + bytes(hidden) + blob[SECTOR:])
    print("%s: FAT12, %d sectors, partition %s" % (out, sectors, part))


if __name__ == "__main__":
    main()
