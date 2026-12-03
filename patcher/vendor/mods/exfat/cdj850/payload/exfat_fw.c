/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * exfat_fw.c -- exFAT USB sticks on CDJ-850 MAIN 1.13 (docs/cdj850-modding.md 4b.14).
 *
 * Mount: two pool redirects inside usb_volume_mount (0x0C01D10A, outside the
 * boot-critical closure). exfat_part_scan runs the stock partition scan and,
 * when that finds no FAT partition, looks for an exFAT volume (exfat_core.c);
 * exfat_bpb fills the stock volume struct for an exFAT boot sector so the
 * mount returns 0 and the driver marks the volume mounted (vol+0x6E bit 7).
 *
 * Files: every type-3 backend pool word of the file-system dispatcher
 * (0x0C10E150..0x0C10ED9C) is redirected here through the service-mode gate
 * (players/cdj850.GATED_BOOT_POOLS: the dispatchers are boot-critical). Each
 * routine checks whether its path, handle or directory belongs to the exFAT
 * volume and otherwise tail-calls the stock FAT library, so FAT sticks run
 * stock code. Handles and directories live in the stock slot tables
 * (*0x0C9E841C, 0x14C0 bytes per slot; *0x0C9E8424, 0x254 bytes per slot):
 * handle[0] / dir[0] is the stock volume, as the dispatchers expect, slot
 * +0x1040 starts with "<letter>:" like the stock path copy (the FAT
 * library's volume cleanup 0x0C099998 matches slots by it), and the stock
 * removal path (usb_volume_close_files) closes our handles through
 * usb_file_close like its own.
 *
 * Writes: every fopen mode. "w" and "a" create a missing file, "w" empties
 * an existing one; writes grow files, truncate is chsize like the stock one,
 * mkdir makes directories (exfat_core.c allocates through the bitmap; names
 * the deck creates are ASCII) and attributes change. Files are removed and
 * renamed (the disc memory's PDJ/BAK safe-save, the ANLZ DAT/CHK swap); a
 * file with an open handle is refused like stock (-7), folders are not
 * removed (stock answers -3), and a folder is renamed only within its parent.
 */
#include "c850.h"
#include "exfat_core.h"

/* ---- MAIN 1.13 ---------------------------------------------------------- */
#define VOL_READ        C850_FN(0x0C01D0D6, int, (u32 vol, u32 lba, void *buf, u32 n))
#define VOL_WRITE       C850_FN(0x0C01D0F0, int, (u32 vol, u32 lba, void *buf, u32 n))
#define SET_ERRNO       C850_FN(0x0C0951BE, u32, (int err, u32 ret))
/* errno = err, handle +0x14 = err (handle 0: none); 0, or -1 when err < 0 */
#define SET_ERRNO_RET   C850_FN(0x0C09519A, int, (int err, u32 handle))
#define DELAY_MS        C850_FN(0x0C0CE5E8, int, (int ms))

#define VOL_TYPE(v)     C850_U8((v) + 0x10)
#define VOL_LETTER(v)   C850_U8((v) + 0x11)
#define VOL_MOUNTED(v)  (C850_U8((v) + 0x6E) & 0x80)

#define FILES           C850_U32(0x0C9E841C)
#define FILE_COUNT      C850_S16(0x0C9E8420)
#define FILE_STRIDE     0x14C0
#define FILE_INUSE      0x1246
#define FILE_MAGIC      0x1240
#define FILE_APPEND     0x1244               /* our "a" mode flag (nothing stock reads it) */
#define FILE_PATH       0x1040               /* stock path copy: the FAT library's cleanup reads the letter */
#define FILE_STATE      0x1048               /* struct exf_file */
#define FILE_BUF        0x40                 /* sector buffer, up to FILE_PATH */

#define DIRS            C850_U32(0x0C9E8424)
#define DIR_COUNT       C850_S16(0x0C9E8428)
#define DIR_STRIDE      0x254
#define DIR_INUSE       4
#define DIR_STATE       0x08                 /* struct exf_dir, below the dirent */
#define DIR_MAGIC       0x24
#define DIRENT          0x38                 /* what usb_dir_read returns */
#define DIRENT_NAME     0x4A
#define EXFAT_DIRS      16

#define MAGIC           0x45584631u          /* 'EXF1' */
#define E_UNSUPPORTED   (-99)

/* Stock backends (the PoolRedirects' `old`). */
typedef int fn_scan(u32, const u8 *);
#define S_PART_SCAN     ((fn_scan *)0x0C098830)
#define S_BPB           ((fn_scan *)0x0C098748)
#define S_OPEN          C850_FN(0x0C091714, u32, (const u16 *, const char *))
#define S_OPEN_AT       C850_FN(0x0C0973EC, u32, (int, u32, int, const char *))
#define S_CLOSE         C850_FN(0x0C0923DC, int, (u32))
#define S_FLUSH         C850_FN(0x0C092766, int, (u32))
#define S_READ          C850_FN(0x0C092EEA, u32, (void *, u32, u32, u32))
#define S_WRITE         C850_FN(0x0C0932BE, u32, (const void *, u32, u32, u32))
#define S_SEEK          C850_FN(0x0C0939A4, int, (u32, int, int))
#define S_TELL          C850_FN(0x0C093D50, u32, (u32))
#define S_EOF           C850_FN(0x0C093D8E, int, (u32))
#define S_OP_E4C0       C850_FN(0x0C093DD8, int, (const u16 *, u32))
#define S_REMOVE        C850_FN(0x0C09424C, int, (const u16 *))
#define S_RENAME        C850_FN(0x0C09A0A8, int, (const u16 *, const u16 *))
#define S_GETATTR       C850_FN(0x0C09AF06, int, (const u16 *))
#define S_SETATTR       C850_FN(0x0C09A90A, int, (const u16 *, u32))
#define S_SIZE          C850_FN(0x0C09B6F0, int, (u32, u32 *))
#define S_TRUNCATE      C850_FN(0x0C09B3BA, int, (u32, u32))
#define S_MKDIR         C850_FN(0x0C09BDC4, int, (const u16 *, void *))
#define S_DIR_OPEN      C850_FN(0x0C09C5A4, u32, (const u16 *))
#define S_DIR_OPEN_AT   C850_FN(0x0C097AE0, u32, (int, u32, int))
#define S_DIR_CLOSE     C850_FN(0x0C09CA0A, int, (u32))
#define S_DIR_READ      C850_FN(0x0C097F4A, u32, (u32))
#define S_SPACE_TOTAL   C850_FN(0x0C09B79E, int, (int, u32 *, u32 *))
#define S_SPACE_FREE    C850_FN(0x0C09B8C6, int, (int, u32 *, u32 *))
#define S_LABEL         C850_FN(0x0C09C5E0, int, (int, u8 *))
#define S_SHORTPATH     C850_FN(0x0C0945C8, int, (const u16 *, void *))

/* ---- state ---------------------------------------------------------------- */
static struct exf_vol ev;
static u8 ev_win[EXF_SECTOR] __attribute__((aligned(16)));
static u32 ev_stock;                         /* the stock volume mounted as exFAT, 0 = none */
static struct exf_ent ent;                   /* scratch, under the lock */
static struct exf_dir dscratch;
static u8 dir_raw[EXFAT_DIRS][32] __attribute__((aligned(4)));
static u8 lockbyte;

/* For tests and traces (read over QMP): calls into exFAT paths per routine, refusals. */
struct exfat_stats {
    u32 mounts, opens, reads, writes, dirs, refused, errors;
    u32 last_refused;                        /* routine id of the last refused call */
    int last_error;
    u32 nlog;                                /* failed calls: log[nlog % 8] = call site, core error */
    u32 log[8][2];
};
struct exfat_stats exfat_stats;

/* R_REMOVE and R_RENAME are no longer refused; the ids stay as they were. */
enum { R_OPEN_MODE = 1, R_OP_E4C0, R_REMOVE, R_RENAME, R_SETATTR, R_TRUNCATE, R_MKDIR, R_SHORTPATH,
       R_DIR_AT, R_NO_SLOT, R_WRITE };

/* ---- lock: tas.b on the uncached alias, sleeping 1 ms between tries ----------- */
static void lock(void)
{
    volatile u8 *b = (volatile u8 *)((u32)&lockbyte | 0x20000000u);
    int got;
    for (;;) {
        __asm__ volatile("tas.b @%1\n\tmovt %0" : "=r"(got) : "r"(b) : "t", "memory");
        if (got)
            return;
        if (DELAY_MS(1))
            ;                                /* not a task context: spin */
    }
}

static void unlock(void)
{
    __asm__ volatile("" ::: "memory");
    *(volatile u8 *)((u32)&lockbyte | 0x20000000u) = 0;
}

static int io_read(void *ctx, u32 lba, void *buf, u32 n) { return VOL_READ((u32)ctx, lba, buf, n); }
static int io_write(void *ctx, u32 lba, void *buf, u32 n) { return VOL_WRITE((u32)ctx, lba, buf, n); }

static void zero(void *p, u32 n)
{
    u8 *d = p;
    while (n--)
        *d++ = 0;
}

/* exfat_core errors as stock errno values: -2 exists, -3 not found, -5 read-only, -11 full. */
static int __attribute__((noinline)) err_of(int r)
{
    u32 *e = exfat_stats.log[exfat_stats.nlog++ & 7];
    e[0] = (u32)__builtin_return_address(0);
    e[1] = (u32)r;
    if (r != EXF_ENOENT && r != EXF_ENOTDIR && r != EXF_EEXIST) {
        exfat_stats.errors++;              /* not-found answers are normal */
        exfat_stats.last_error = r;
    }
    switch (r) {
    case EXF_ENOENT: case EXF_ENOTDIR: return -3;
    case EXF_EROFS: return -5;
    case EXF_ESPACE: return -11;
    case EXF_EEXIST: return -2;
    case EXF_EINVAL: return -12;
    default: return -1;
    }
}

static u32 refuse(u32 id, u32 ret)
{
    u32 *e = exfat_stats.log[exfat_stats.nlog++ & 7];
    e[0] = 0xEEEE0000u | id;
    e[1] = 0;
    exfat_stats.refused++;
    exfat_stats.last_refused = id;
    return SET_ERRNO(E_UNSUPPORTED, ret);
}

/* ---- which calls are ours ------------------------------------------------ */
static int ours_letter(int c)
{
    return ev_stock && VOL_MOUNTED(ev_stock) && ((VOL_LETTER(ev_stock) | 0x20) == ((c & 0xFF) | 0x20));
}

static int ours_path(const u16 *path) { return path && ours_letter(path[0]); }

static int ours_handle(u32 h)
{
    return h && ev_stock && C850_U32(h) == ev_stock && C850_U32(h + FILE_MAGIC) == MAGIC;
}

static int ours_dir(u32 d)
{
    return d && ev_stock && C850_U32(d) == ev_stock && C850_U32(d + DIR_MAGIC) == MAGIC;
}

static struct exf_file *file_of(u32 h) { return (struct exf_file *)(h + FILE_STATE); }
static struct exf_dir *dir_of(u32 d) { return (struct exf_dir *)(d + DIR_STATE); }

/* "X:" then the path proper */
static const u16 *rest(const u16 *path) { return path[1] == ':' ? path + 2 : path + 1; }

/* ---- mount ----------------------------------------------------------------- */
int exfat_part_scan(u32 vol, const u8 *sector)
{
    int r = S_PART_SCAN(vol, sector);
    if (r == 0)
        return 0;                            /* a FAT partition: exfat_bpb sees its boot sector */
    lock();
    zero(&ev, sizeof ev);
    ev.read = io_read;
    ev.write = io_write;
    ev.ctx = (void *)vol;
    ev.win = ev_win;
    if (exf_mount(&ev) == 0) {
        ev_stock = vol;
        C850_U32(vol + 0x2C) = ev.vol_lba;
        /* The FAT library's mount loop (0x0C099928) runs the mount until the
         * scan state is 1 or 4, then again until it is 1 or 7: 1 ends both. */
        C850_U16(vol + 0x68) = 1;
        exfat_stats.mounts++;
        r = 0;
    } else if (ev_stock == vol) {
        ev_stock = 0;
    }
    unlock();
    return r;
}

int exfat_bpb(u32 vol, const u8 *vbr)
{
    static const char name[8] = {'E', 'X', 'F', 'A', 'T', ' ', ' ', ' '};
    u32 spc;
    int i;

    if (vol != ev_stock)
        return S_BPB(vol, vbr);
    for (i = 0; i < 8; i++)
        if (vbr[3 + i] != (u8)name[i]) {
            ev_stock = 0;                    /* the stock scan chose a FAT partition */
            return S_BPB(vol, vbr);
        }
    /* Plausible FAT16-shaped figures, so stock code that reads them divides
     * by nothing small; no stock routine reaches the FAT itself for this
     * volume. Type 0x10 also keeps the mount from reading a FAT32 FSInfo. */
    spc = 1u << ev.spc_shift;
    VOL_TYPE(vol) = 0x10;
    C850_U16(vol + 4) = spc > 0x8000 ? 0x8000 : spc;
    C850_U16(vol + 6) = 1;
    C850_U16(vol + 8) = 1;
    C850_U16(vol + 10) = 0;
    C850_U32(vol + 0x0C) = ev.heap_lba - ev.fat_lba;
    C850_U32(vol + 0x14) = ev.vol_sectors;
    C850_U32(vol + 0x30) = ev.root;
    return 0;
}

/* ---- handles ----------------------------------------------------------------- */
static u32 slot_alloc(void)
{
    u32 base = FILES, s;
    int i, n = FILE_COUNT;
    for (i = 0; i < n; i++) {
        s = base + (u32)i * FILE_STRIDE;
        if (!C850_U8(s + FILE_INUSE))
            return s;
    }
    return 0;
}

static void sync_size(u32 s)
{
    C850_U32(s + 0x30) = file_of(s)->data.size;  /* stock [0xC]/[0xD]: size */
    C850_U32(s + 0x34) = file_of(s)->data.size;
}

enum { M_READ, M_UPDATE, M_WRITE, M_APPEND };

static u32 open_ent(int mode)
{
    struct exf_file *f;
    u32 s, buf;
    int writable = mode != M_READ, r;

    if (ent.attr & EXF_ATTR_DIR)
        return SET_ERRNO(-4, 0);
    if (writable && (ent.attr & EXF_ATTR_RO))
        return SET_ERRNO(-5, 0);
    s = slot_alloc();
    if (!s)
        return refuse(R_NO_SLOT, 0);
    zero((void *)s, FILE_BUF);
    zero((void *)(s + FILE_PATH), FILE_STATE - FILE_PATH + sizeof(struct exf_file));
    f = file_of(s);
    buf = (s + FILE_BUF + 15) & ~15u;
    if (exf_open(&ev, &ent, f, (u8 *)buf, (s + FILE_PATH - buf) / EXF_SECTOR, writable))
        return SET_ERRNO(-1, 0);
    C850_U16(s + FILE_PATH) = VOL_LETTER(ev_stock);
    C850_U16(s + FILE_PATH + 2) = ':';
    if (mode == M_WRITE && (r = exf_truncate(f, 0)) != 0) {
        exf_flush(f);
        return SET_ERRNO(err_of(r), 0);
    }
    C850_U32(s) = ev_stock;
    C850_U32(s + FILE_MAGIC) = MAGIC;
    C850_U8(s + FILE_APPEND) = mode == M_APPEND;
    C850_U8(s + FILE_INUSE) = writable ? 0x11 : 0x01;
    sync_size(s);
    exfat_stats.opens++;
    return SET_ERRNO(0, s);
}

/* "r", "r+", "w", "w+", "a", "a+", with or without "b"; -1 for anything else. */
static int mode_of(const char *mode)
{
    int plus = mode[1] == '+' || (mode[1] == 'b' && mode[2] == '+');
    switch (mode[0]) {
    case 'r': return plus ? M_UPDATE : M_READ;
    case 'w': return M_WRITE;
    case 'a': return M_APPEND;
    default: return -1;
    }
}

u32 exfat_open(const u16 *path, const char *mode)
{
    int m, r;
    u32 h;
    if (!ours_path(path))
        return S_OPEN(path, mode);
    m = mode_of(mode);
    if (m < 0)
        return refuse(R_OPEN_MODE, 0);
    lock();
    r = exf_lookup(&ev, rest(path), &ent, &dscratch);
    if (r == EXF_ENOENT && (m == M_WRITE || m == M_APPEND))
        r = exf_create(&ev, rest(path), 0, &ent, &dscratch);
    h = r ? SET_ERRNO(err_of(r), 0) : open_ent(m);
    unlock();
    return h;
}

/* Locations (open_at, dir_open_at, the dirent's +8/+0xC): the directory's
 * first cluster with NoFatChain in bit 31, and the File entry's index. */
static u32 loc_of(const struct exf_run *dir) { return dir->first | (dir->nofat ? 0x80000000u : 0); }

static int ent_at(u32 loc, int index)
{
    struct exf_run d;
    d.first = loc & 0x7FFFFFFFu;
    d.nofat = loc >> 31;
    d.size = 0xFFFFFFFFu;
    return exf_entry_at(&ev, &d, (u32)index & 0xFFFF, &ent);
}

u32 exfat_open_at(int letter, u32 loc, int index, const char *mode)
{
    int m;
    u32 h;
    if (!ours_letter(letter))
        return S_OPEN_AT(letter, loc, index, mode);
    m = mode_of(mode);
    if (m < 0)
        return refuse(R_OPEN_MODE, 0);
    lock();
    h = ent_at(loc, index) ? SET_ERRNO(-3, 0) : open_ent(m);
    unlock();
    return h;
}

static int close_slot(u32 h)
{
    int r;
    lock();
    r = exf_flush(file_of(h));
    C850_U32(h + FILE_MAGIC) = 0;
    C850_U8(h + FILE_INUSE) = 0;
    unlock();
    if (r) {
        exfat_stats.errors++;
        exfat_stats.last_error = r;
    }
    return r ? -1 : 0;
}

int exfat_close(u32 h)
{
    if (!ours_handle(h))
        return S_CLOSE(h);
    return close_slot(h);
}

int exfat_flush(u32 h)
{
    int r;
    if (!ours_handle(h))
        return S_FLUSH(h);
    lock();
    r = exf_flush(file_of(h));
    unlock();
    return r ? -1 : 0;
}

u32 exfat_read(void *buf, u32 size, u32 count, u32 h)
{
    int r;
    if (!ours_handle(h))
        return S_READ(buf, size, count, h);
    if (!size || !count)
        return 0;
    lock();
    r = exf_read(file_of(h), buf, size * count);
    unlock();
    exfat_stats.reads++;
    if (r < 0) {
        exfat_stats.errors++;
        exfat_stats.last_error = r;
        return SET_ERRNO(-8, 0);
    }
    return (u32)r / size;
}

u32 exfat_write(const void *buf, u32 size, u32 count, u32 h)
{
    struct exf_file *f;
    int r;
    if (!ours_handle(h))
        return S_WRITE(buf, size, count, h);
    if (!size || !count)
        return 0;
    f = file_of(h);
    lock();
    if (C850_U8(h + FILE_APPEND))
        exf_seek(f, f->data.size);
    r = exf_write(f, buf, size * count);
    sync_size(h);
    unlock();
    exfat_stats.writes++;
    if (r < 0)
        return SET_ERRNO(err_of(r), 0);
    if ((u32)r < size * count)
        SET_ERRNO(-11, 0);                   /* the stick filled up */
    return (u32)r / size;
}

int exfat_seek(u32 h, int off, int whence)
{
    struct exf_file *f;
    u32 base;
    int r;
    if (!ours_handle(h))
        return S_SEEK(h, off, whence);
    f = file_of(h);
    base = whence == 1 ? f->pos : whence == 2 ? f->data.size : 0;
    if (off < 0 && (u32)-off > base)
        return SET_ERRNO(-1, (u32)-1);
    lock();
    r = exf_seek(f, base + (u32)off);
    unlock();
    return r ? (int)SET_ERRNO(-1, (u32)-1) : 0;
}

u32 exfat_tell(u32 h)
{
    if (!ours_handle(h))
        return S_TELL(h);
    return file_of(h)->pos;
}

int exfat_eof(u32 h)
{
    if (!ours_handle(h))
        return S_EOF(h);
    return file_of(h)->pos >= file_of(h)->data.size;
}

/* size(handle, &out): 0 and the size in *out (as the flac mod's redirect of the same call has it). */
int exfat_size(u32 h, u32 *out)
{
    if (!ours_handle(h))
        return S_SIZE(h, out);
    *out = file_of(h)->data.size;
    return 0;
}

/* ---- remove and rename ------------------------------------------------------------ */
/* errno -99 (stock's own "failed"), and -1 back like the stock routines (0x0C09519A). Its only
 * callers are dead code. */
int exfat_op_e4c0(const u16 *path, u32 arg)
{
    return ours_path(path) ? (int)refuse(R_OP_E4C0, (u32)-1) : S_OP_E4C0(path, arg);
}

/* errno for `ent` (just looked up, r its result): -7 when a handle has it open (stock compares
 * the path with every handle's and answers -7; a handle here caches the set's location, which
 * remove and rename end), else the core's answer. */
static int busy_or(int r)
{
    u32 s = FILES;
    int i;
    if (r)
        return err_of(r);
    for (i = 0; i < FILE_COUNT; i++, s += FILE_STRIDE)
        if (ours_handle(s) && C850_U8(s + FILE_INUSE) && file_of(s)->index == ent.index
            && file_of(s)->dir.first == ent.dir.first)
            return -7;
    return 0;
}

/* Stock remove (0x0C09424C) and rename (0x0C09A0A8) end in 0x0C09519A(errno, 0): 0, or -1 for
 * a negative errno. Stock errnos: -3 not found (and remove of a folder), -7 open, -2 rename
 * onto an existing name, -12 rename across drives. */
int exfat_remove(const u16 *path)
{
    int r;
    if (!ours_path(path))
        return S_REMOVE(path);
    lock();
    r = busy_or(exf_lookup(&ev, rest(path), &ent, &dscratch));
    if (!r && (ent.attr & EXF_ATTR_DIR))
        r = -3;
    else if (!r && (r = exf_remove(&ev, &ent)) != 0)
        r = err_of(r);
    unlock();
    return SET_ERRNO_RET(r, 0);
}

int exfat_rename(const u16 *from, const u16 *to)
{
    int r;
    if (!ours_path(from) && !ours_path(to))
        return S_RENAME(from, to);
    if (!ours_path(from) || !ours_path(to))
        return SET_ERRNO_RET(-12, 0);
    lock();
    r = busy_or(exf_lookup(&ev, rest(from), &ent, &dscratch));
    if (!r && (r = exf_rename(&ev, &ent, rest(to), &ent, &dscratch)) != 0)
        r = err_of(r);
    unlock();
    return SET_ERRNO_RET(r, 0);
}

/* Like the stock routine, which tail-jumps into 0x0C09519A(errno, 0): 0, or -1 for a negative
 * errno. The hide-folder wrapper 0x0C0892E4 takes non-zero as failure (USB ERROR). */
int exfat_setattr(const u16 *path, u32 attr)
{
    int r;
    if (!ours_path(path))
        return S_SETATTR(path, attr);
    lock();
    r = exf_lookup(&ev, rest(path), &ent, &dscratch);
    if (!r)
        r = exf_setattr(&ev, &ent, attr & 0xFF);
    unlock();
    return SET_ERRNO_RET(r ? err_of(r) : 0, 0);
}

/* chsize. Like the stock routine, which ends in FUN_0C09519A(errno, handle): errno is set and
 * kept in the handle (+0x14), and the result is 0, or -1 for a negative errno. The ANLZ writer's
 * wrapper 0x0C08915A takes anything else as a failure (the hot-cue save then skips the header
 * rewrite and the USBMNG.DAT flag and returns -3). */
int exfat_truncate(u32 h, u32 size)
{
    int r;
    if (!ours_handle(h))
        return S_TRUNCATE(h, size);
    if (C850_U8(h + FILE_INUSE) == 0x01)
        return SET_ERRNO_RET(-5, h);
    lock();
    r = exf_truncate(file_of(h), size);
    sync_size(h);
    unlock();
    return SET_ERRNO_RET(r ? err_of(r) : 0, h);
}

/* The stock mkdir ends in 0x0C09519A(errno, 0): 0, or -1 for a negative errno, and leaves
 * `out` alone. A folder that is already there is -1 with errno -2 in stock; here it is not an
 * error the deck has to see (0 back, errno -2 as stock would set it). */
int exfat_mkdir(const u16 *path, void *out)
{
    int r;
    if (!ours_path(path))
        return S_MKDIR(path, out);
    lock();
    r = exf_create(&ev, rest(path), 1, &ent, &dscratch);
    unlock();
    if (r == EXF_EEXIST)
        return (int)SET_ERRNO(-2, 0);
    return SET_ERRNO_RET(r ? err_of(r) : 0, 0);
}


int exfat_getattr(const u16 *path)
{
    int r;
    if (!ours_path(path))
        return S_GETATTR(path);
    lock();
    r = exf_lookup(&ev, rest(path), &ent, &dscratch);
    r = r ? (int)SET_ERRNO(-3, (u32)-1) : (ent.attr & 0x3F);
    unlock();
    return r;
}

/* ---- directories ---------------------------------------------------------------- */
static u32 dir_alloc(int *slot)
{
    u32 base = DIRS, d;
    int i, n = DIR_COUNT;
    for (i = 0; i < n && i < EXFAT_DIRS; i++) {
        d = base + (u32)i * DIR_STRIDE;
        if (!C850_U8(d + DIR_INUSE)) {
            *slot = i;
            return d;
        }
    }
    return 0;
}

static u32 open_dir_ent(void)
{
    int slot;
    u32 d;
    if (!(ent.attr & EXF_ATTR_DIR))
        return SET_ERRNO(-4, 0);
    d = dir_alloc(&slot);
    if (!d)
        return refuse(R_NO_SLOT, 0);
    zero((void *)d, DIR_STRIDE);
    exf_dir_open(&ent, dir_of(d));
    C850_U32(d) = ev_stock;
    C850_U8(d + DIR_INUSE) = 1;
    C850_U8(d + 5) = 1;
    C850_U32(d + DIR_MAGIC) = MAGIC;
    exfat_stats.dirs++;
    return SET_ERRNO(0, d);
}

u32 exfat_dir_open(const u16 *path)
{
    u32 d;
    if (!ours_path(path))
        return S_DIR_OPEN(path);
    lock();
    d = exf_lookup(&ev, rest(path), &ent, &dscratch) ? SET_ERRNO(-3, 0) : open_dir_ent();
    unlock();
    return d;
}

u32 exfat_dir_open_at(int letter, u32 loc, int index)
{
    u32 d;
    if (!ours_letter(letter))
        return S_DIR_OPEN_AT(letter, loc, index);
    if (loc == 0xFFFFFFFFu)
        return refuse(R_DIR_AT, 0);          /* the root comes through exfat_dir_open */
    lock();
    d = ent_at(loc, index) ? SET_ERRNO(-3, 0) : open_dir_ent();
    unlock();
    return d;
}

int exfat_dir_close(u32 d)
{
    if (!ours_dir(d))
        return S_DIR_CLOSE(d);
    C850_U32(d + DIR_MAGIC) = 0;
    C850_U8(d + DIR_INUSE) = 0;
    return 0;
}

static void le16(u8 *p, u32 v) { p[0] = (u8)v; p[1] = (u8)(v >> 8); }

/* exFAT keeps no 8.3 names: this makes one from the long name, the same each
 * time. A name that fits 8.3 is used uppercased; another becomes its first
 * character, five hex digits of a hash of the whole name and "~1", then up
 * to three characters of its extension, so different long names in a
 * folder (the memory-cue keys of usb_short_path) stay apart. */
static int sfn_char(u32 c)
{
    if (c >= 'a' && c <= 'z')
        return (int)(c - 32);
    if ((c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9'))
        return (int)c;
    switch (c) {
    case '!': case '#': case '$': case '%': case '&': case '\'': case '(': case ')':
    case '-': case '@': case '^': case '_': case '`': case '{': case '}': case '~':
        return (int)c;
    }
    return -1;
}

static void short_name(const struct exf_ent *e, u8 raw[11])
{
    static const char hex[] = "0123456789ABCDEF";
    int i, k, dot = -1, fits = 1, c;
    u32 h = 0x811C9DC5u;

    for (i = 0; i < e->namelen; i++)
        if (e->name[i] == '.')
            dot = i;
    for (i = 0; i < 11; i++)
        raw[i] = ' ';
    if (dot == 0 || (dot < 0 ? e->namelen : dot) > 8 || (dot >= 0 && e->namelen - dot - 1 > 3))
        fits = 0;
    for (i = 0; i < e->namelen; i++) {
        h = (h ^ e->name[i]) * 0x01000193u;
        if (i != dot && sfn_char(e->name[i]) < 0)
            fits = 0;
    }
    for (i = 0, k = 0; i < e->namelen && (dot < 0 || i < dot) && k < 8; i++)
        if ((c = sfn_char(e->name[i])) >= 0)
            raw[k++] = (u8)c;
    if (!fits || !k) {
        raw[0] = k ? raw[0] : '_';
        for (k = 1; k < 6; k++)
            raw[k] = (u8)hex[(h >> (4 * (5 - k))) & 15];
        raw[6] = '~';
        raw[7] = '1';
    }
    for (i = dot + 1, k = 8; dot >= 0 && i < e->namelen && k < 11; i++)
        if ((c = sfn_char(e->name[i])) >= 0)
            raw[k++] = (u8)c;
}

/* The 32-byte FAT directory entry the stock readers look at (attribute at
 * +0xB, cluster at +0x14/+0x1A, size at +0x1C, times) and an 8.3 name made
 * from the long one; the long name goes to dirent +0x12 as the stock reader
 * leaves it. */
static void fill_dirent(u32 d, int slot)
{
    u8 *raw = dir_raw[slot];
    u16 *name = (u16 *)(d + DIRENT_NAME);
    int i;

    short_name(&ent, raw);
    for (i = 12; i < 32; i++)
        raw[i] = 0;
    raw[11] = (u8)(ent.attr & 0x37);
    le16(raw + 22, ent.mtime & 0xFFFF);
    le16(raw + 24, ent.mtime >> 16);
    le16(raw + 20, ent.data.first >> 16);
    le16(raw + 26, ent.data.first);
    le16(raw + 28, ent.data.size);
    le16(raw + 30, ent.data.size >> 16);

    C850_U32(d + DIRENT) = (u32)raw;
    C850_U32(d + DIRENT + 4) = ent.dir.first;
    C850_U32(d + DIRENT + 8) = loc_of(&ent.dir);
    C850_U32(d + DIRENT + 12) = ent.index;
    for (i = 0; i < ent.namelen && i < 255; i++)
        name[i] = ent.name[i];
    name[i] = 0;
    name[i + 1] = 0;
}

u32 exfat_dir_read(u32 d)
{
    int r, slot;
    u32 out = 0;
    if (!ours_dir(d))
        return S_DIR_READ(d);
    slot = (int)((d - DIRS) / DIR_STRIDE);
    lock();
    r = exf_dir_next(&ev, dir_of(d), &ent);
    if (r > 0) {
        fill_dirent(d, slot);
        out = d + DIRENT;
    } else if (r < 0) {
        exfat_stats.errors++;
        exfat_stats.last_error = r;
    }
    unlock();
    return SET_ERRNO(0, out);
}

/* ---- volume figures (units of 8 MB plus bytes, as the stock FUN_0C09BD84 writes them) ---- */
static void bytes_of(u32 clusters, u32 *units, u32 *rest_bytes)
{
    u32 cshift = ev.spc_shift + 9u;
    if (cshift >= 23) {
        *units = clusters << (cshift - 23);
        *rest_bytes = 0;
    } else {
        *units = clusters >> (23 - cshift);
        *rest_bytes = (clusters & ((1u << (23 - cshift)) - 1)) << cshift;
    }
}

int exfat_space_total(int letter, u32 *units, u32 *rest_bytes)
{
    if (!ours_letter(letter))
        return S_SPACE_TOTAL(letter, units, rest_bytes);
    bytes_of(ev.clusters, units, rest_bytes);
    return SET_ERRNO(0, 0);
}

int exfat_space_free(int letter, u32 *units, u32 *rest_bytes)
{
    u32 n;
    int p;
    if (!ours_letter(letter))
        return S_SPACE_FREE(letter, units, rest_bytes);
    lock();
    if (exf_free_clusters(&ev, &n)) {
        /* no bitmap to count: the boot sector's estimate */
        p = exf_percent_in_use(&ev);
        n = p < 0 ? 0 : ev.clusters / 100 * (u32)(100 - p);
    }
    unlock();
    bytes_of(n, units, rest_bytes);
    return SET_ERRNO(0, 0);
}

int exfat_label(int letter, u8 *out)
{
    u16 label[12];
    int i;
    if (!ours_letter(letter))
        return S_LABEL(letter, out);
    lock();
    exf_label(&ev, label);
    unlock();
    for (i = 0; label[i] && i < 11; i++)
        out[i] = label[i] < 0x80 ? (u8)label[i] : '_';
    out[i] = 0;
    return SET_ERRNO(0, 0);
}

/* usb_short_path(path, out): per path component a 0x18-byte record: drive
 * letter, the 8.3 name as "NAME.EXT\0" from +1, location (+0x10) and entry
 * index (+0x14), as the stock FUN_0x0C094676 writes them. 0, or -1 and errno.
 * The memory-cue code (0x0C0D23E8) joins the names into its USBMNG.DAT key. */
static u16 sp_buf[264];

int exfat_shortpath(const u16 *path, void *out)
{
    const u16 *p;
    u8 *o = out, raw[11];
    int n = 0, i, k, r = 0, sep;
    if (!ours_path(path))
        return S_SHORTPATH(path, out);
    p = rest(path);
    for (n = 0; p[n] && n < 263; n++)
        sp_buf[n] = p[n];
    sp_buf[n] = 0;
    lock();
    for (i = 0; ; ) {
        while (sp_buf[i] == '/' || sp_buf[i] == '\\')
            i++;
        if (!sp_buf[i])
            break;
        while (sp_buf[i] && sp_buf[i] != '/' && sp_buf[i] != '\\')
            i++;
        sep = sp_buf[i];
        sp_buf[i] = 0;
        r = exf_lookup(&ev, sp_buf, &ent, &dscratch);
        sp_buf[i] = (u16)sep;
        if (r)
            break;
        short_name(&ent, raw);
        zero(o, 0x18);
        o[0] = VOL_LETTER(ev_stock);
        for (k = 0, n = 1; k < 8 && raw[k] != ' '; k++)
            o[n++] = raw[k];
        if (raw[8] != ' ') {
            o[n++] = '.';
            for (k = 8; k < 11 && raw[k] != ' '; k++)
                o[n++] = raw[k];
        }
        C850_U32((u32)o + 0x10) = loc_of(&ent.dir);
        C850_U32((u32)o + 0x14) = ent.index;
        o += 0x18;
        if (!sep)
            break;
    }
    unlock();
    return r ? (int)SET_ERRNO(err_of(r), (u32)-1) : 0;
}
