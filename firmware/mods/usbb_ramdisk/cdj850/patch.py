# SPDX-License-Identifier: GPL-2.0-or-later
"""CDJ-850 MAIN 1.13: mount a RAM-backed FAT image as the USB drive C.

The check for USBdjLink's block driver seam (USBdjLink docs/cdj850-block-layer.md):
the payload's usbb_ramdisk_driver takes the place of the SCSI dispatcher
0x0C01D2BC at vol+0x18, and usbb_ramdisk_poll replays the FAT branch of
usbh_msc_attach_drive (0x0C01CC54) once, from the MSC poll task, with no LUN.

The image is payload/include/usbb_ramdisk.img, a bare FAT partition (no MBR);
USBdjLink's tools/make_ram_image.py writes it.
"""
from sigpatch import Anchor, PoolRedirect

MODS = {
    'usbb_ramdisk': PoolRedirect(
        what='USBdjLink RAM disk mounted as USB drive C from the MSC poll task',
        target='main',
        fw_versions=('1.13',),
        # The MSC poll task 0x0C01D70A: add #-12,r15; then mov.l @(pool) of the
        # delay 0x0C0CE5E8, the LUN getter 0x0C01C634 (index 2, pool 0x0C01D76C,
        # read nowhere else) and 0x0C01C6D2; the loop calls r12 once a pass.
        anchor=Anchor(sig=[0x7FF4, 0xDB16, 0xDC17, 0xDA17, 0x0D00, 0x03E8, 0xE900, 0xE801,
                           0x4B0B, 0x64D3, 0x4C0B],
                      index=2, literal=True),
        old=0x0C01C634,
        routine='payload:usbb_ramdisk_poll',
    ),
}
