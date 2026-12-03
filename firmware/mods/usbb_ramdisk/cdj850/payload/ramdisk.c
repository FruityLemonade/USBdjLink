/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * usbb_ramdisk: a FAT partition in the payload, mounted as the USB drive C.
 *
 * usbb_ramdisk_driver   the volume's block driver (vol+0x18), in place of the
 *                       SCSI dispatcher 0x0C01D2BC: (vol, cmd, sector, buf,
 *                       count), count the low 16 bits of the stack word.
 * usbb_ramdisk_poll     pool redirect of the MSC poll task's LUN getter
 *                       0x0C01C634; on its second call it replays the FAT
 *                       branch of usbh_msc_attach_drive (0x0C01CC54) with this
 *                       driver and no LUN, then returns the stock getter's
 *                       result, so a stick in USB-A still works when C is free.
 *
 * Addresses: USBdjLink docs/cdj850-block-layer.md (MAIN 1.13).
 */
#include "c850.h"

extern u8 usbb_ramdisk_image[], usbb_ramdisk_image_end[];

enum { SECTOR = 512, LETTER = 'C', MOUNT_CALL = 2 };

#define VOL0            ((u8 *)0x0C8167E0)      /* slot 0's volume, 0x1E4 bytes */
#define SLOT_STATE      ((volatile u32 *)0x0C836BC8)
#define SLOT_LETTER     ((volatile u8 *)0x0C806758)
#define SLOT_LUN        ((volatile u32 *)0x0C8169C4)
#define FAT_CACHE0      ((void *)0x0C80675C)    /* 0x10084 bytes */
#define DIR_CACHE0      ((void *)0x0C8169C8)    /* 0x20000 bytes */
#define DIR_SECT0       ((void *)0x0C8369C8)
#define USB_LAST_ERR    C850_U32(0x0C1E12D8)    /* set to -1 by 0x0C10EDAC */

#define find_drive          C850_FN(0x0C01D34A, void *, (int letter))
#define lun_get             C850_FN(0x0C01C634, void *, (int idx))
#define ini_disk_sect       C850_FN(0x0C099510, int, (u8 *vol, int letter, void *drv, u32 arg, int removable, int sector_size))
#define ini_cache           C850_FN(0x0C094998, int, (u8 *vol, void *cache, u32 size))
#define ini_blk_cache_dir   C850_FN(0x0C094BCE, int, (u8 *vol, void *buf, u32 size, int n, void *sect))
#define refresh_cache       C850_FN(0x0C09505C, int, (u8 *vol))
#define set_partition       C850_FN(0x0C0986C6, void, (u8 *vol, int idx))
#define ct_mount_disk       C850_FN(0x0C099802, int, (u8 *vol))
#define drive_register      C850_FN(0x0C10E094, void, (int letter, int type, int a, int b))
#define mount_notify        C850_FN(0x0C10DB3A, void, (void))
#define check_sector        C850_FN(0x0C098830, int, (u8 *vol, u8 *buf))
#define check_boot          C850_FN(0x0C098748, int, (u8 *vol, u8 *buf))
#define check_fsinfo        C850_FN(0x0C098724, int, (u8 *vol, u8 *buf))

#define V32(vol, off)   (*(volatile u32 *)((vol) + (off)))

/* Read by the emulator check (gdb): mount result and driver traffic. */
volatile int usbb_ramdisk_status = 1;   /* 1 waiting, 0 mounted, <0 failed step */
volatile u32 usbb_ramdisk_polls;
volatile u32 usbb_ramdisk_reads, usbb_ramdisk_read_sectors;
volatile u32 usbb_ramdisk_writes, usbb_ramdisk_write_sectors;
volatile u32 usbb_ramdisk_other;        /* (cmd << 16) | count of the last other command */

static u8 check_buf[SECTOR] __attribute__((aligned(4)));

static void copy(u8 *dst, const u8 *src, u32 n)
{
    if ((((u32)dst | (u32)src) & 3) == 0) {
        u32 *d = (u32 *)dst;
        const u32 *s = (const u32 *)src;
        for (; n >= 4; n -= 4)
            *d++ = *s++;
        dst = (u8 *)d;
        src = (const u8 *)s;
    }
    while (n--)
        *dst++ = *src++;
}

static int span(u32 sector, u32 count)
{
    u32 total = (u32)(usbb_ramdisk_image_end - usbb_ramdisk_image) / SECTOR;
    return sector < total && count <= total - sector;
}

static int rd(u32 sector, u8 *buf, u32 count)
{
    if (!span(sector, count))
        return -8;
    copy(buf, usbb_ramdisk_image + sector * SECTOR, count * SECTOR);
    return 0;
}

/* Dispatcher cmd 7 (0x0C01D10A): the stock media check, on the RAM image. */
static int media_check(u8 *vol)
{
    if (rd(V32(vol, 0x60), check_buf, 1) < 0 || check_sector(vol, check_buf) < 0)
        return -1;
    if (rd(V32(vol, 0x2C), check_buf, 1) < 0 || check_boot(vol, check_buf) == -1)
        return -1;
    if (vol[0x10] == 32) {
        if (rd(V32(vol, 0x2C) + *(volatile u16 *)(vol + 0x36), check_buf, 1) < 0)
            return -1;
        check_fsinfo(vol, check_buf);
    }
    return 0;
}

int usbb_ramdisk_driver(u8 *vol, int cmd, u32 sector, u8 *buf, u32 count)
{
    count &= 0xFFFF;
    switch (cmd) {
    case 1:
        usbb_ramdisk_reads++;
        usbb_ramdisk_read_sectors += count;
        return rd(V32(vol, 0x2C) + sector, buf, count);
    case 2:
        sector += V32(vol, 0x2C);
        if (!span(sector, count))
            return -9;
        usbb_ramdisk_writes++;
        usbb_ramdisk_write_sectors += count;
        copy(usbb_ramdisk_image + sector * SECTOR, buf, count * SECTOR);
        return 0;
    case 5:                     /* attach a LUN: there is none */
        return 0;
    case 7:
        if (media_check(vol))
            return -1;
        vol[0x6E] |= 0x80;
        return 0;
    case 8:
        vol[0x6E] &= 0x7F;
        return 0;
    default:
        usbb_ramdisk_other = ((u32)cmd << 16) | count;
        return -16;
    }
}

/* The FAT branch of usbh_msc_attach_drive, slot 0, partition start 0. */
static int mount(void)
{
    u8 *vol = VOL0;

    if (find_drive(LETTER))
        return -1;              /* a stick in USB-A has C */
    SLOT_STATE[0] = 1;
    SLOT_LETTER[0] = LETTER;
    SLOT_LUN[0] = 0;
    USB_LAST_ERR = (u32)-1;
    if (ini_disk_sect(vol, LETTER, (void *)usbb_ramdisk_driver, 0, 1, SECTOR))
        return -2;
    V32(vol, 0x2C) = 0;
    V32(vol, 0x74) = 0;
    if (ini_cache(vol, FAT_CACHE0, 0x10084))
        return -3;
    if (ini_blk_cache_dir(vol, DIR_CACHE0, 0x20000, 4, DIR_SECT0))
        return -4;
    if (refresh_cache(vol))
        return -5;
    set_partition(vol, 0);
    if (ct_mount_disk(vol))
        return -6;
    drive_register(LETTER, 3 + (vol[0x1DC] >> 7), 0, 0);
    mount_notify();
    return 0;
}

void *usbb_ramdisk_poll(int idx)
{
    if (++usbb_ramdisk_polls == MOUNT_CALL)
        usbb_ramdisk_status = mount();
    return lun_get(idx);
}
