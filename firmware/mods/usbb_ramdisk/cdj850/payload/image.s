/* SPDX-License-Identifier: GPL-2.0-or-later */
/* The FAT partition usbb_ramdisk serves; writable, since the deck writes at mount. */
        .section .data
        .align  4
        .global _usbb_ramdisk_image
_usbb_ramdisk_image:
        .incbin "usbb_ramdisk.img"
        .global _usbb_ramdisk_image_end
_usbb_ramdisk_image_end:
        .align  4
