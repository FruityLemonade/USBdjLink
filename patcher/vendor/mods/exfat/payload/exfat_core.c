/* SPDX-License-Identifier: GPL-2.0-or-later */
/* exfat_core.c -- see include/exfat_core.h. Written from the exFAT
 * specification (Microsoft, 2019); on-disk values are little-endian and are
 * read byte by byte, so the code is the same on the big-endian SH-2A. */
#include "exfat_core.h"

#define EOC 0xFFFFFFFFu
#define EXF_MAX_IO 64u                     /* sectors per sector call */

static exf_u32 le16(const exf_u8 *p) { return (exf_u32)p[0] | (exf_u32)p[1] << 8; }
static exf_u32 le32(const exf_u8 *p)
{
    return (exf_u32)p[0] | (exf_u32)p[1] << 8 | (exf_u32)p[2] << 16 | (exf_u32)p[3] << 24;
}

static void st16(exf_u8 *p, exf_u32 x) { p[0] = (exf_u8)x; p[1] = (exf_u8)(x >> 8); }
static void st32(exf_u8 *p, exf_u32 x) { st16(p, x); st16(p + 2, x >> 16); }

static void copy(void *dst, const void *src, exf_u32 n)
{
    exf_u8 *d = dst;
    const exf_u8 *s = src;
    while (n--)
        *d++ = *s++;
}

static void zero(void *dst, exf_u32 n)
{
    exf_u8 *d = dst;
    while (n--)
        *d++ = 0;
}

static int aligned16(const void *p) { return ((unsigned long)p & 15u) == 0; }

/* ---- the metadata window (one sector) ------------------------------------ */

static const exf_u8 *win(struct exf_vol *v, exf_u32 lba)
{
    if (!v->win_valid || v->win_lba != lba) {
        v->win_valid = 0;
        if (v->read(v->ctx, lba, v->win, 1))
            return 0;
        v->win_lba = lba;
        v->win_valid = 1;
    }
    return v->win;
}

/* Writes the window back after a change made through win_w(). */
static exf_u8 *win_w(struct exf_vol *v, exf_u32 lba) { return (exf_u8 *)win(v, lba); }

static int win_put(struct exf_vol *v)
{
    if (v->write(v->ctx, v->win_lba, v->win, 1)) {
        v->win_valid = 0;
        return EXF_EIO;
    }
    return 0;
}

/* ---- clusters -------------------------------------------------------------- */

static exf_u32 cluster_lba(const struct exf_vol *v, exf_u32 cl)
{
    return v->heap_lba + ((cl - 2) << v->spc_shift);
}

static int valid_cluster(const struct exf_vol *v, exf_u32 cl)
{
    return cl >= 2 && cl - 2 < v->clusters;
}

/* Clusters that hold `bytes`. */
static exf_u32 clusters_of(const struct exf_vol *v, exf_u32 bytes)
{
    exf_u32 cshift = v->spc_shift + 9u;
    return (bytes >> cshift) + ((bytes & ((1u << cshift) - 1)) != 0);
}

static int fat_next(struct exf_vol *v, exf_u32 cl, exf_u32 *next)
{
    const exf_u8 *s = win(v, v->fat_lba + (cl >> 7));
    if (!s)
        return EXF_EIO;
    *next = le32(s + (cl & 127) * 4);
    return 0;
}

/* Cluster number of cluster index `idx` of `run`: 0 and *out = EOC past the
 * end of a chain. The cache (ci, cc) keeps the last answer; cc == 0 means none. */
static int run_cluster(struct exf_vol *v, const struct exf_run *run, exf_u32 idx,
                       exf_u32 *ci, exf_u32 *cc, exf_u32 *out)
{
    exf_u32 i, cl;
    int r;

    if (run->nofat) {
        cl = run->first + idx;
        if (cl < run->first || !valid_cluster(v, cl))
            return EXF_ECORRUPT;
        *out = cl;
        return 0;
    }
    if (*cc && *ci <= idx) {
        i = *ci;
        cl = *cc;
    } else {
        i = 0;
        cl = run->first;
    }
    while (i < idx) {
        if (!valid_cluster(v, cl))
            return EXF_ECORRUPT;
        r = fat_next(v, cl, &cl);
        if (r)
            return r;
        if (cl >= 0xFFFFFFF8u) {
            *out = EOC;
            return 0;
        }
        i++;
    }
    if (!valid_cluster(v, cl))
        return EXF_ECORRUPT;
    *ci = i;
    *cc = cl;
    *out = cl;
    return 0;
}

/* ---- mount ----------------------------------------------------------------- */

static int is_vbr(const exf_u8 *s)
{
    static const char name[8] = {'E', 'X', 'F', 'A', 'T', ' ', ' ', ' '};
    int i;
    for (i = 0; i < 8; i++)
        if (s[3 + i] != (exf_u8)name[i])
            return 0;
    for (i = 11; i < 64; i++)
        if (s[i])
            return 0;
    return s[510] == 0x55 && s[511] == 0xAA && s[108] == 9 && s[109] <= 16 && (s[110] == 1 || s[110] == 2);
}

static int take_vbr(struct exf_vol *v, exf_u32 lba)
{
    const exf_u8 *s = win(v, lba);
    if (!s)
        return EXF_EIO;
    if (!is_vbr(s))
        return EXF_ENOFS;
    v->vol_lba = lba;
    v->vol_sectors = le32(s + 72);
    v->fat_lba = lba + le32(s + 80);
    v->heap_lba = lba + le32(s + 88);
    v->clusters = le32(s + 92);
    v->root = le32(s + 96);
    v->serial = le32(s + 100);
    v->spc_shift = s[109];
    v->percent_in_use = s[112];
    v->nfats = s[110];
    v->was_dirty = (s[106] & 2) != 0;
    if (!v->clusters || !valid_cluster(v, v->root) || le32(s + 84) * 128u < v->clusters + 2)
        return EXF_ECORRUPT;
    return 0;
}

static const exf_u8 basic_data[16] = {0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44,
                                      0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7};

static int find_gpt(struct exf_vol *v)
{
    exf_u32 table, count, size, i;
    const exf_u8 *s = win(v, 1);
    if (!s)
        return EXF_EIO;
    if (s[0] != 'E' || s[1] != 'F' || s[2] != 'I' || s[3] != ' ' || s[4] != 'P' || s[5] != 'A'
        || s[6] != 'R' || s[7] != 'T')
        return EXF_ENOFS;
    table = le32(s + 72);
    count = le32(s + 80);
    size = le32(s + 84);
    if (size < 128 || size > EXF_SECTOR || EXF_SECTOR % size || count > 256)
        return EXF_ENOFS;
    for (i = 0; i < count; i++) {
        exf_u32 off = i * size, j;
        const exf_u8 *e = win(v, table + off / EXF_SECTOR);
        if (!e)
            return EXF_EIO;
        e += off % EXF_SECTOR;
        for (j = 0; j < 16 && e[j] == basic_data[j]; j++)
            ;
        if (j == 16 && !le32(e + 36)) {
            exf_u32 first = le32(e + 32);
            int r = take_vbr(v, first);
            if (r != EXF_ENOFS)
                return r;
        }
    }
    return EXF_ENOFS;
}

static int find_volume(struct exf_vol *v)
{
    const exf_u8 *s;
    exf_u8 types[4];
    exf_u32 lbas[4];
    int i, r;

    v->win_valid = 0;
    s = win(v, 0);
    if (!s)
        return EXF_EIO;
    if (is_vbr(s))
        return take_vbr(v, 0);
    if (s[510] != 0x55 || s[511] != 0xAA)
        return EXF_ENOFS;
    for (i = 0; i < 4; i++) {
        types[i] = s[0x1BE + 16 * i + 4];
        lbas[i] = le32(s + 0x1BE + 16 * i + 8);
    }
    for (i = 0; i < 4; i++) {
        if (types[i] == 0x07 && lbas[i]) {
            r = take_vbr(v, lbas[i]);
            if (r != EXF_ENOFS)
                return r;
        } else if (types[i] == 0xEE) {
            r = find_gpt(v);
            if (r != EXF_ENOFS)
                return r;
        }
    }
    return EXF_ENOFS;
}

static void find_bitmap(struct exf_vol *v);

int exf_mount(struct exf_vol *v)
{
    int r = find_volume(v);
    v->bm_first = 0;
    v->bm_ci = v->bm_cc = 0;
    v->hint = 2;
    v->free_cl = EOC;
    v->busy = 0;
    if (!r)
        find_bitmap(v);
    return r;
}

/* ---- directories ----------------------------------------------------------- */

/* Loads the sector of entry `index` of `d`'s run into the window; *at is the
 * entry in it. 0, 1 at the end of the run, or < 0. */
static int entry_win(struct exf_vol *v, struct exf_dir *d, exf_u32 index, exf_u8 **at)
{
    exf_u32 off = index * 32, cl, cshift = v->spc_shift + 9;
    exf_u8 *s;
    int r;

    if (index >= 0x8000000u || off >= d->run.size)
        return 1;
    r = run_cluster(v, &d->run, off >> cshift, &d->cl_idx, &d->cl, &cl);
    if (r)
        return r;
    if (cl == EOC)
        return 1;
    s = win_w(v, cluster_lba(v, cl) + ((off >> 9) & ((1u << v->spc_shift) - 1)));
    if (!s)
        return EXF_EIO;
    *at = s + (off & 511);
    return 0;
}

/* Copies entry `index` of `d`'s run into e32; 0, 1 at the end of the run, or < 0. */
static int read_entry(struct exf_vol *v, struct exf_dir *d, exf_u32 index, exf_u8 *e32)
{
    exf_u8 *at;
    int r = entry_win(v, d, index, &at);
    if (!r)
        copy(e32, at, 32);
    return r;
}

static int write_entry(struct exf_vol *v, struct exf_dir *d, exf_u32 index, const exf_u8 *e32)
{
    exf_u8 *at;
    int r = entry_win(v, d, index, &at);
    if (r)
        return r < 0 ? r : EXF_ECORRUPT;
    copy(at, e32, 32);
    return win_put(v);
}

int exf_root(struct exf_vol *v, struct exf_dir *d)
{
    d->run.first = v->root;
    d->run.size = EOC;
    d->run.nofat = 0;
    d->index = 0;
    d->cl_idx = d->cl = 0;
    return 0;
}

int exf_dir_open(const struct exf_ent *e, struct exf_dir *d)
{
    if (!(e->attr & EXF_ATTR_DIR))
        return EXF_ENOTDIR;
    d->run = e->data;
    d->index = 0;
    d->cl_idx = d->cl = 0;
    return 0;
}

static exf_u32 cap(exf_u32 lo, exf_u32 hi) { return hi ? 0xFFFFFFFFu : lo; }

/* Decodes the set whose File entry is `first` at `index`; returns the number
 * of entries it spans, or < 0 (EXF_ECORRUPT for a broken set). */
static int decode_set(struct exf_vol *v, struct exf_dir *d, exf_u32 index, const exf_u8 *first,
                      struct exf_ent *e)
{
    exf_u8 s[32];
    exf_u32 n = first[1], i, k, sum = 0, name_len = 0;
    int r;

    if (n < 2 || n > 18)
        return EXF_ECORRUPT;
    for (k = 0; k < 32; k++)
        if (k != 2 && k != 3)
            sum = (((sum & 1) ? 0x8000u : 0) + (sum >> 1) + first[k]) & 0xFFFFu;
    e->attr = (exf_u16)le16(first + 4);
    e->mtime = le32(first + 12);
    for (i = 1; i <= n; i++) {
        r = read_entry(v, d, index + i, s);
        if (r)
            return r < 0 ? r : EXF_ECORRUPT;
        for (k = 0; k < 32; k++)
            sum = (((sum & 1) ? 0x8000u : 0) + (sum >> 1) + s[k]) & 0xFFFFu;
        if (i == 1) {
            if (s[0] != 0xC0)
                return EXF_ECORRUPT;
            e->data.nofat = (s[1] & 2) != 0;
            name_len = s[3];
            e->valid = cap(le32(s + 8), le32(s + 12));
            e->data.first = le32(s + 20);
            e->size_hi = le32(s + 28);
            e->data.size = cap(le32(s + 24), e->size_hi);
        } else if (s[0] == 0xC1) {
            for (k = 0; k < 15; k++) {
                exf_u32 at = (i - 2) * 15 + k;
                if (at < EXF_NAME_MAX)
                    e->name[at] = (exf_u16)le16(s + 2 + 2 * k);
            }
        }
    }
    if (sum != le16(first + 2) || !name_len || name_len > (n - 1) * 15)
        return EXF_ECORRUPT;
    e->namelen = (exf_u8)name_len;
    e->name[name_len] = 0;
    e->dir = d->run;
    e->index = index;
    if (e->data.size && !valid_cluster(v, e->data.first))
        return EXF_ECORRUPT;
    if (e->attr & EXF_ATTR_DIR)
        e->valid = e->data.size;
    if (e->valid > e->data.size)
        e->valid = e->data.size;
    return (int)n + 1;
}

int exf_dir_next(struct exf_vol *v, struct exf_dir *d, struct exf_ent *e)
{
    exf_u8 s[32];
    int r;

    for (;;) {
        r = read_entry(v, d, d->index, s);
        if (r)
            return r < 0 ? r : 0;
        if (s[0] == 0)
            return 0;                     /* end of directory marker */
        if (s[0] != 0x85) {
            d->index++;                   /* unused, deleted, bitmap, up-case, label, vendor */
            continue;
        }
        r = decode_set(v, d, d->index, s, e);
        if (r == EXF_ECORRUPT) {
            d->index++;                   /* skip a broken set, keep listing */
            continue;
        }
        if (r < 0)
            return r;
        d->index += (exf_u32)r;
        return 1;
    }
}

int exf_entry_at(struct exf_vol *v, const struct exf_run *dir, exf_u32 index, struct exf_ent *e)
{
    struct exf_dir d;
    exf_u8 s[32];
    int r;

    d.run = *dir;
    d.index = index;
    d.cl_idx = d.cl = 0;
    r = read_entry(v, &d, index, s);
    if (r)
        return r < 0 ? r : EXF_ENOENT;
    if (s[0] != 0x85)
        return EXF_ENOENT;
    r = decode_set(v, &d, index, s, e);
    return r < 0 ? r : 0;
}

int exf_label(struct exf_vol *v, exf_u16 out[12])
{
    struct exf_dir d;
    exf_u8 s[32];
    exf_u32 i, n;
    int r;

    out[0] = 0;
    exf_root(v, &d);
    for (; d.index < 4096; d.index++) {
        r = read_entry(v, &d, d.index, s);
        if (r)
            return r < 0 ? r : 0;
        if (s[0] == 0)
            return 0;
        if (s[0] == 0x83) {
            n = s[1] > 11 ? 11 : s[1];
            for (i = 0; i < n; i++)
                out[i] = (exf_u16)le16(s + 2 + 2 * i);
            out[n] = 0;
            return 0;
        }
    }
    return 0;
}

int exf_percent_in_use(struct exf_vol *v)
{
    return v->percent_in_use <= 100 ? v->percent_in_use : -1;
}

static exf_u32 fold(exf_u32 c)
{
    if (c >= 'a' && c <= 'z')
        return c - 32;
    if (c >= 0xE0 && c <= 0xFE && c != 0xF7)
        return c - 32;
    if (c == 0xFF)
        return 0x178;
    return c;
}

/* 0 = equal exactly, 1 = equal when folded, 2 = different. */
static int name_cmp(const exf_u16 *a, exf_u32 alen, const exf_u16 *b, exf_u32 blen)
{
    exf_u32 i;
    int folded = 0;
    if (alen != blen)
        return 2;
    for (i = 0; i < alen; i++)
        if (a[i] != b[i]) {
            if (fold(a[i]) != fold(b[i]))
                return 2;
            folded = 1;
        }
    return folded;
}

static int is_sep(exf_u16 c) { return c == '/' || c == '\\'; }

/* exf_lookup of the path [path, end). */
static int lookup_n(struct exf_vol *v, const exf_u16 *path, const exf_u16 *end, struct exf_ent *e,
                    struct exf_dir *d)
{
    exf_u32 len, best_index = 0;
    struct exf_run best_dir = {0, 0, 0};
    int r, have;

    exf_root(v, d);
    while (path < end && is_sep(*path))
        path++;
    if (path == end) {
        zero(e, sizeof *e);
        e->attr = EXF_ATTR_DIR;
        e->data = d->run;
        e->valid = e->data.size;
        e->index = EXF_ROOT_INDEX;
        return 0;
    }
    for (;;) {
        for (len = 0; path + len < end && !is_sep(path[len]); len++)
            ;
        if (len > EXF_NAME_MAX)
            return EXF_ENOENT;
        have = 0;
        /* An exact match wins; the first folded match is the fallback. */
        while ((r = exf_dir_next(v, d, e)) > 0) {
            int c = name_cmp(e->name, e->namelen, path, len);
            if (c == 0) {
                have = 2;
                break;
            }
            if (c == 1 && !have) {
                have = 1;
                best_dir = e->dir;
                best_index = e->index;
            }
        }
        if (r < 0)
            return r;
        if (have == 1) {
            r = exf_entry_at(v, &best_dir, best_index, e);
            if (r)
                return r;
        } else if (!have) {
            return EXF_ENOENT;
        }
        path += len;
        while (path < end && is_sep(*path))
            path++;
        if (path == end)
            return 0;
        r = exf_dir_open(e, d);
        if (r)
            return r;
    }
}

int exf_lookup(struct exf_vol *v, const exf_u16 *path, struct exf_ent *e, struct exf_dir *d)
{
    const exf_u16 *end = path;
    while (*end)
        end++;
    return lookup_n(v, path, end, e, d);
}

/* ---- files ----------------------------------------------------------------- */

int exf_open(struct exf_vol *v, const struct exf_ent *e, struct exf_file *f,
             exf_u8 *buf, exf_u32 buf_sectors, int writable)
{
    if (e->attr & EXF_ATTR_DIR)
        return EXF_EINVAL;
    if (!buf || !buf_sectors || !aligned16(buf))
        return EXF_EINVAL;
    f->vol = v;
    f->data = e->data;
    f->valid = e->valid;
    f->pos = 0;
    f->cl_idx = f->cl = 0;
    f->buf = buf;
    f->buf_sectors = buf_sectors;
    f->buf_lba = 0;
    f->buf_n = 0;
    f->buf_dirty = 0;
    f->writable = writable ? 1 : 0;
    f->big = e->size_hi != 0;
    f->meta = 0;
    f->alloc = clusters_of(v, e->data.size);
    f->dir = e->dir;
    f->index = e->index;
    return 0;
}

static int flush_buf(struct exf_file *f)
{
    if (f->buf_dirty) {
        if (f->vol->write(f->vol->ctx, f->buf_lba, f->buf, f->buf_n))
            return EXF_EIO;
        f->buf_dirty = 0;
    }
    return 0;
}

/* The sector of file offset `pos` and how many sectors of the same cluster follow it (itself included). */
static int locate(struct exf_file *f, exf_u32 pos, exf_u32 *lba, exf_u32 *left)
{
    struct exf_vol *v = f->vol;
    exf_u32 cshift = v->spc_shift + 9, cl, sec;
    int r = run_cluster(v, &f->data, pos >> cshift, &f->cl_idx, &f->cl, &cl);
    if (r)
        return r;
    if (cl == EOC)
        return EXF_ECORRUPT;              /* the chain is shorter than DataLength */
    sec = (pos >> 9) & ((1u << v->spc_shift) - 1);
    *lba = cluster_lba(v, cl) + sec;
    *left = (1u << v->spc_shift) - sec;
    return 0;
}

/* Makes the file buffer hold `lba` (reading ahead up to `left` sectors); returns its slot. */
/* `noread`: the caller overwrites the whole sector, so it is not read. */
static int buffer(struct exf_file *f, exf_u32 lba, exf_u32 left, exf_u8 **at, int noread)
{
    exf_u32 n;
    int r;
    if (f->buf_n && lba >= f->buf_lba && lba < f->buf_lba + f->buf_n) {
        *at = f->buf + (lba - f->buf_lba) * EXF_SECTOR;
        return 0;
    }
    r = flush_buf(f);
    if (r)
        return r;
    n = noread ? 1 : left < f->buf_sectors ? left : f->buf_sectors;
    f->buf_n = 0;
    if (!noread && f->vol->read(f->vol->ctx, lba, f->buf, n))
        return EXF_EIO;
    f->buf_lba = lba;
    f->buf_n = n;
    *at = f->buf;
    return 0;
}

int exf_read(struct exf_file *f, void *dst, exf_u32 n)
{
    exf_u8 *d = dst, *at;
    exf_u32 done = 0, lba, left, off, k;
    int r;

    if (f->pos >= f->data.size)
        return 0;
    if (n > f->data.size - f->pos)
        n = f->data.size - f->pos;
    while (done < n) {
        exf_u32 pos = f->pos;
        if (pos >= f->valid) {            /* past ValidDataLength the content is zero */
            k = n - done;
            zero(d + done, k);
            f->pos += k;
            done += k;
            break;
        }
        r = locate(f, pos, &lba, &left);
        if (r)
            return done ? (int)done : r;
        off = pos & 511;
        k = n - done;
        if (k > f->valid - pos)
            k = f->valid - pos;
        if (!off && k >= EXF_SECTOR && aligned16(d + done)
            && !(f->buf_n && f->buf_lba < lba + left && lba < f->buf_lba + f->buf_n)) {
            /* Whole sectors straight into the caller's buffer (no buffered sector overlaps them). */
            exf_u32 secs = k >> 9;
            if (secs > left)
                secs = left;
            if (secs > EXF_MAX_IO)
                secs = EXF_MAX_IO;
            if (f->vol->read(f->vol->ctx, lba, d + done, secs))
                return done ? (int)done : EXF_EIO;
            k = secs << 9;
        } else {
            r = buffer(f, lba, left, &at, 0);
            if (r)
                return done ? (int)done : r;
            if (k > EXF_SECTOR - off)
                k = EXF_SECTOR - off;
            copy(d + done, at + off, k);
        }
        f->pos += k;
        done += k;
    }
    return (int)done;
}

int exf_seek(struct exf_file *f, exf_u32 pos)
{
    if (pos > f->data.size)
        return EXF_EINVAL;
    f->pos = pos;
    return 0;
}

/* ---- allocation ------------------------------------------------------------- */

static void find_bitmap(struct exf_vol *v)
{
    struct exf_dir d;
    exf_u8 s[32];
    exf_u32 i, first, bytes;

    if (v->nfats != 1)
        return;                           /* TexFAT: two FATs and bitmaps, not written */
    exf_root(v, &d);
    for (i = 0; i < 64; i++) {
        if (read_entry(v, &d, i, s) || !s[0])
            return;
        if (s[0] == 0x81) {
            first = le32(s + 20);
            bytes = le32(s + 24);
            if (le32(s + 28) || !valid_cluster(v, first) || bytes < (v->clusters + 7) >> 3)
                return;
            v->bm_first = first;
            v->bm_bytes = bytes;
            return;
        }
    }
}

/* VolumeDirty in the boot sector while metadata changes are in flight. */
static int vol_flags(struct exf_vol *v, int dirty)
{
    exf_u8 *s;
    if (v->was_dirty)
        return 0;                         /* leave a dirty volume for a checker */
    s = win_w(v, v->vol_lba);
    if (!s)
        return EXF_EIO;
    s[106] = (exf_u8)(dirty ? s[106] | 2 : s[106] & ~2);
    s[112] = 0xFF;                        /* PercentInUse: not known any more */
    return win_put(v);
}

static int meta_begin(struct exf_vol *v) { return v->busy++ ? 0 : vol_flags(v, 1); }
static int meta_end(struct exf_vol *v) { return v->busy && !--v->busy ? vol_flags(v, 0) : 0; }

static int fat_set(struct exf_vol *v, exf_u32 cl, exf_u32 val)
{
    exf_u8 *s = win_w(v, v->fat_lba + (cl >> 7));
    if (!s)
        return EXF_EIO;
    st32(s + (cl & 127) * 4, val);
    return win_put(v);
}

/* The window holds the bitmap sector of cluster `cl`; *p is its byte. */
static int bm_byte(struct exf_vol *v, exf_u32 cl, exf_u8 **p)
{
    exf_u32 b = (cl - 2) >> 3, cshift = v->spc_shift + 9u, c;
    struct exf_run run;
    int r;

    run.first = v->bm_first;
    run.size = v->bm_bytes;
    run.nofat = 0;
    if (b >= v->bm_bytes)
        return EXF_ECORRUPT;
    r = run_cluster(v, &run, b >> cshift, &v->bm_ci, &v->bm_cc, &c);
    if (r)
        return r;
    if (c == EOC)
        return EXF_ECORRUPT;
    *p = win_w(v, cluster_lba(v, c) + ((b >> 9) & ((1u << v->spc_shift) - 1)));
    if (!*p)
        return EXF_EIO;
    *p += b & 511;
    return 0;
}

int exf_free_clusters(struct exf_vol *v, exf_u32 *out)
{
    exf_u32 c, n = 0, k, i;
    exf_u8 *p;
    int r;

    if (!v->bm_first)
        return EXF_EROFS;
    if (v->free_cl == EOC) {
        /* a bitmap sector (4096 clusters) at a time */
        for (c = 2; c - 2 < v->clusters; c += 4096) {
            r = bm_byte(v, c, &p);
            if (r)
                return r;
            k = v->clusters - (c - 2);
            if (k > 4096)
                k = 4096;
            for (i = 0; i < k; i++)
                if (!(p[i >> 3] >> (i & 7) & 1))
                    n++;
        }
        v->free_cl = n;
    }
    *out = v->free_cl;
    return 0;
}

/* Takes a free cluster, `want` if it is free, else the next free one after it. */
static int alloc_cluster(struct exf_vol *v, exf_u32 want, exf_u32 *out)
{
    exf_u32 c, n, bit;
    exf_u8 *p;
    int r;

    if (!v->bm_first)
        return EXF_EROFS;
    c = valid_cluster(v, want) ? want : valid_cluster(v, v->hint) ? v->hint : 2;
    for (n = 0; n < v->clusters;) {
        r = bm_byte(v, c, &p);
        if (r)
            return r;
        bit = (c - 2) & 7;
        if (*p == 0xFF && !bit) {
            n += 8;
            c += 8;
        } else if (*p >> bit & 1) {
            n++;
            c++;
        } else {
            *p = (exf_u8)(*p | 1u << bit);
            r = win_put(v);
            if (r)
                return r;
            if (v->free_cl != EOC)
                v->free_cl--;
            v->hint = c + 1;
            *out = c;
            return 0;
        }
        if (c - 2 >= v->clusters)
            c = 2;
    }
    return EXF_ESPACE;
}

static int free_cluster(struct exf_vol *v, exf_u32 c)
{
    exf_u8 *p;
    int r = bm_byte(v, c, &p);
    if (r)
        return r;
    *p = (exf_u8)(*p & ~(1u << ((c - 2) & 7)));
    r = win_put(v);
    if (!r && v->free_cl != EOC)
        v->free_cl++;
    return r;
}

static int zero_cluster(struct exf_vol *v, exf_u32 c)
{
    exf_u32 i, lba = cluster_lba(v, c);
    v->win_valid = 0;
    zero(v->win, EXF_SECTOR);
    for (i = 0; i < 1u << v->spc_shift; i++)
        if (v->write(v->ctx, lba + i, v->win, 1))
            return EXF_EIO;
    return 0;
}

/* Appends a cluster to `run`, which holds `have` clusters, the last being
 * `last` (zeroed first when `clear`). A NoFatChain run stays one if the next
 * cluster is free, else it becomes a FAT chain. The new cluster is linked
 * only once it is ready. */
static int extend_run(struct exf_vol *v, struct exf_run *run, exf_u32 have, exf_u32 last, int clear,
                      exf_u32 *newc)
{
    exf_u32 c, i;
    int r = alloc_cluster(v, have ? last + 1 : 0, &c);
    if (r)
        return r;
    if (clear && (r = zero_cluster(v, c)) != 0)
        return r;
    if (!have) {
        run->first = c;
        run->nofat = 1;
    } else if (!run->nofat || c != last + 1) {
        if (run->nofat)
            for (i = 0; i + 1 < have; i++)
                if ((r = fat_set(v, run->first + i, run->first + i + 1)) != 0)
                    return r;
        if ((r = fat_set(v, c, EOC)) != 0 || (r = fat_set(v, last, c)) != 0)
            return r;
        run->nofat = 0;
    }
    *newc = c;
    return 0;
}

/* Frees clusters `keep`.. of a run of `total`, ending the chain at `keep`. */
static int free_run(struct exf_vol *v, const struct exf_run *run, exf_u32 keep, exf_u32 total)
{
    exf_u32 i, c, next, ci = 0, cc = 0;
    int r;

    if (keep >= total)
        return 0;
    if (run->nofat) {
        for (i = keep; i < total; i++)
            if ((r = free_cluster(v, run->first + i)) != 0)
                return r;
        return 0;
    }
    c = run->first;
    if (keep) {
        r = run_cluster(v, run, keep - 1, &ci, &cc, &c);
        if (r)
            return r;
        if (c == EOC)
            return EXF_ECORRUPT;
        if ((r = fat_next(v, c, &next)) != 0 || (r = fat_set(v, c, EOC)) != 0)
            return r;
        c = next;
    }
    for (i = keep; i < total && valid_cluster(v, c); i++) {
        if ((r = fat_next(v, c, &next)) != 0 || (r = free_cluster(v, c)) != 0)
            return r;
        c = next;
    }
    return 0;
}

/* ---- entry sets ----------------------------------------------------------- */

static exf_u32 rot16(exf_u32 h, exf_u32 b) { return (((h & 1) ? 0x8000u : 0) + (h >> 1) + b) & 0xFFFFu; }

static int set_checksum(struct exf_vol *v, struct exf_dir *d, exf_u32 index)
{
    exf_u8 f[32], s[32];
    exf_u32 i, k, sum = 0;
    int r = read_entry(v, d, index, f);
    if (r)
        return r < 0 ? r : EXF_ECORRUPT;
    for (k = 0; k < 32; k++)
        if (k != 2 && k != 3)
            sum = rot16(sum, f[k]);
    for (i = 1; i <= f[1]; i++) {
        r = read_entry(v, d, index + i, s);
        if (r)
            return r < 0 ? r : EXF_ECORRUPT;
        for (k = 0; k < 32; k++)
            sum = rot16(sum, s[k]);
    }
    st16(f + 2, sum);
    return write_entry(v, d, index, f);
}

static int update_set(struct exf_vol *v, const struct exf_run *dir, exf_u32 index,
                      const struct exf_run *data, exf_u32 size, exf_u32 valid)
{
    struct exf_dir d;
    exf_u8 s[32];
    int r;

    d.run = *dir;
    d.cl_idx = d.cl = 0;
    r = read_entry(v, &d, index + 1, s);
    if (r)
        return r < 0 ? r : EXF_ECORRUPT;
    if (s[0] != 0xC0)
        return EXF_ECORRUPT;
    s[1] = (exf_u8)((s[1] & ~3u) | 1u | (data->nofat ? 2u : 0));
    st32(s + 8, valid);
    st32(s + 12, 0);
    st32(s + 20, data->first);
    st32(s + 24, size);
    st32(s + 28, 0);
    r = write_entry(v, &d, index + 1, s);
    return r ? r : set_checksum(v, &d, index);
}

/* ---- writing files ----------------------------------------------------------- */

static int mark(struct exf_file *f)
{
    if (f->meta)
        return 0;
    f->meta = 1;
    return meta_begin(f->vol);
}

static int commit(struct exf_file *f)
{
    int r, e;
    if (!f->meta)
        return 0;
    r = update_set(f->vol, &f->dir, f->index, &f->data, f->data.size, f->valid);
    f->meta = 0;
    e = meta_end(f->vol);
    return r ? r : e;
}

int exf_flush(struct exf_file *f)
{
    int r = flush_buf(f);
    return r ? r : commit(f);
}

/* Writes `n` bytes of `src` (zeros when src is 0) at the position, allocating as it goes. */
static int span(struct exf_file *f, const exf_u8 *src, exf_u32 n)
{
    struct exf_vol *v = f->vol;
    exf_u32 cshift = v->spc_shift + 9u, done = 0, lba, left, off, k, c, last;
    exf_u8 *at;
    int r;

    while (done < n) {
        if (f->pos >> cshift >= f->alloc) {
            last = 0;
            if (f->alloc) {
                r = run_cluster(v, &f->data, f->alloc - 1, &f->cl_idx, &f->cl, &last);
                if (!r && last == EOC)
                    r = EXF_ECORRUPT;
                if (r)
                    return done ? (int)done : r;
            }
            r = mark(f);
            if (!r)
                r = extend_run(v, &f->data, f->alloc, last, 0, &c);
            if (r)
                return done ? (int)done : r;
            f->alloc++;
        }
        r = locate(f, f->pos, &lba, &left);
        if (r)
            return done ? (int)done : r;
        off = f->pos & 511;
        k = n - done;
        if (k > EXF_SECTOR - off)
            k = EXF_SECTOR - off;
        r = buffer(f, lba, k == EXF_SECTOR ? 1 : left, &at, k == EXF_SECTOR);
        if (r)
            return done ? (int)done : r;
        if (src)
            copy(at + off, src + done, k);
        else
            zero(at + off, k);
        f->buf_dirty = 1;
        f->pos += k;
        done += k;
        if (f->pos > f->valid || f->pos > f->data.size) {
            if (f->pos > f->valid)
                f->valid = f->pos;
            if (f->pos > f->data.size)
                f->data.size = f->pos;
            r = mark(f);
            if (r)
                return (int)done;
        }
    }
    return (int)done;
}

static int write_at(struct exf_file *f, const exf_u8 *src, exf_u32 n)
{
    exf_u32 to;
    int r;

    if (!f->writable || f->big)
        return EXF_EROFS;
    if (n > 0x7FFFFFFFu || n > EOC - f->pos)
        return EXF_ESPACE;
    if (f->pos > f->valid) {
        /* the bytes between the valid data length and here read as zero: make them so */
        to = f->pos;
        f->pos = f->valid;
        r = span(f, 0, to - f->valid);
        if (r < 0 || f->pos != to) {
            f->pos = to;
            return r < 0 ? r : EXF_ESPACE;
        }
    }
    return span(f, src, n);
}

int exf_write(struct exf_file *f, const void *src, exf_u32 n)
{
    return write_at(f, src, n);
}

int exf_truncate(struct exf_file *f, exf_u32 size)
{
    struct exf_vol *v = f->vol;
    struct exf_run old;
    exf_u32 pos = f->pos, keep, total;
    int r, e;

    if (!f->writable || f->big)
        return EXF_EROFS;
    if (size >= f->data.size) {
        if (size == f->data.size)
            return 0;
        f->pos = f->data.size;
        r = write_at(f, 0, size - f->data.size);
        f->pos = pos;
        return r < 0 ? r : f->data.size == size ? 0 : EXF_ESPACE;
    }
    r = flush_buf(f);
    if (r)
        return r;
    f->buf_n = 0;
    old = f->data;
    total = f->alloc;
    keep = clusters_of(v, size);
    f->data.size = size;
    if (f->valid > size)
        f->valid = size;
    if (!keep) {
        f->data.first = 0;
        f->data.nofat = 0;
    }
    /* The entry first, then the clusters: a torn change leaks clusters, never shares them. */
    r = meta_begin(v);
    if (!r)
        r = mark(f);
    if (!r)
        r = commit(f);
    if (!r)
        r = free_run(v, &old, keep, total);
    f->alloc = keep;
    f->cl_idx = f->cl = 0;
    e = meta_end(v);
    return r ? r : e;
}

/* ---- creating entries ------------------------------------------------------------ */

static int name_ok(const exf_u16 *name, exf_u32 len)
{
    static const char bad[] = "\"*/:<>?\\|";
    exf_u32 i, j;
    if (!len || len > EXF_NAME_MAX)
        return 0;
    if (name[0] == '.' && (len == 1 || (len == 2 && name[1] == '.')))
        return 0;
    for (i = 0; i < len; i++) {
        if (name[i] < 0x20 || name[i] > 0x7E)
            return 0;
        for (j = 0; bad[j]; j++)
            if (name[i] == (exf_u16)bad[j])
                return 0;
    }
    return 1;
}

static const exf_u32 STAMP = 0x5C210000u;    /* 2026-01-01 00:00:00: the deck has no clock */

/* Grows directory `run` (`have` clusters) by a zeroed cluster; a subdirectory's
 * own entry set (in `pdir` at `pindex`) gets the new size. */
static int grow_dir(struct exf_vol *v, struct exf_run *run, exf_u32 have, const struct exf_run *pdir,
                    exf_u32 pindex)
{
    exf_u32 last, c, ci = 0, cc = 0;
    int r = run_cluster(v, run, have - 1, &ci, &cc, &last);
    if (!r && last == EOC)
        r = EXF_ECORRUPT;
    if (!r)
        r = extend_run(v, run, have, last, 1, &c);
    if (r)
        return r;
    if (pindex == EXF_ROOT_INDEX)
        return 0;
    run->size += 1u << (v->spc_shift + 9u);
    return update_set(v, pdir, pindex, run, run->size, run->size);
}

/* Where a new name goes: the last component of a path and its parent directory. */
struct place {
    const exf_u16 *name;
    exf_u32 len, pindex;
    struct exf_run parent, pdir;
};

/* Resolves the parent of `path` into *p. EXF_EEXIST when the name is taken
 * (folded match), with *e that entry. `d` is scratch. */
static int place_of(struct exf_vol *v, const exf_u16 *path, struct place *p, struct exf_ent *e,
                    struct exf_dir *d)
{
    const exf_u16 *end = path, *name;
    int r;

    while (*end)
        end++;
    while (end > path && is_sep(end[-1]))
        end--;
    for (name = end; name > path && !is_sep(name[-1]); name--)
        ;
    p->name = name;
    p->len = (exf_u32)(end - name);
    if (!name_ok(name, p->len))
        return EXF_EINVAL;
    if (!v->bm_first)
        return EXF_EROFS;
    r = lookup_n(v, path, name, e, d);
    if (r)
        return r;
    if (!(e->attr & EXF_ATTR_DIR))
        return EXF_ENOTDIR;
    p->parent = e->data;
    p->pdir = e->dir;
    p->pindex = e->index;
    exf_dir_open(e, d);
    while ((r = exf_dir_next(v, d, e)) > 0)
        if (name_cmp(e->name, e->namelen, name, p->len) != 2)
            return EXF_EEXIST;
    return r;
}

/* Writes the set File `f` + Stream Extension `s` + the name of *p into
 * unused entries of p->parent (grown when there are none), the File entry,
 * which makes the set live, last. Under meta_begin. *e is the new entry. */
static int put_set(struct exf_vol *v, struct place *p, exf_u8 *f, exf_u8 *s, struct exf_ent *e,
                   struct exf_dir *d)
{
    exf_u32 need, i, k, start = 0, free_n = 0, hash = 0, sum = 0;
    exf_u8 x[32];
    int r;

    /* File, Stream Extension, one File Name per 15 characters */
    need = 2 + (p->len + 14) / 15;
    d->run = p->parent;
    d->cl_idx = d->cl = 0;
    for (i = 0; free_n < need;) {
        r = read_entry(v, d, i, x);
        if (r == 1) {
            r = grow_dir(v, &p->parent, (i * 32) >> (v->spc_shift + 9u), &p->pdir, p->pindex);
            d->run = p->parent;
            d->cl_idx = d->cl = 0;
            if (r)
                return r;
            continue;
        }
        if (r)
            return r;
        if (x[0] & 0x80)
            free_n = 0;
        else if (!free_n++)
            start = i;
        i++;
    }
    for (k = 0; k < p->len; k++) {
        exf_u32 u = fold(p->name[k]);
        hash = rot16(rot16(hash, u & 0xFF), u >> 8);
    }
    f[0] = 0x85;
    f[1] = (exf_u8)(need - 1);
    s[0] = 0xC0;
    s[3] = (exf_u8)p->len;
    st16(s + 4, hash);
    for (k = 0; k < 32; k++)
        if (k != 2 && k != 3)
            sum = rot16(sum, f[k]);
    for (i = 1; i < need; i++) {
        if (i > 1) {
            s = x;
            zero(s, 32);
            s[0] = 0xC1;
            for (k = 0; k < 15 && (i - 2) * 15 + k < p->len; k++)
                st16(s + 2 + 2 * k, p->name[(i - 2) * 15 + k]);
        }
        for (k = 0; k < 32; k++)
            sum = rot16(sum, s[k]);
        r = write_entry(v, d, start + i, s);
        if (r)
            return r;
    }
    st16(f + 2, sum);
    r = write_entry(v, d, start, f);
    return r ? r : exf_entry_at(v, &p->parent, start, e);
}

int exf_create(struct exf_vol *v, const exf_u16 *path, int dir, struct exf_ent *e, struct exf_dir *d)
{
    struct place p;
    struct exf_run data;
    exf_u8 f[32], s[32];
    exf_u32 k;
    int r, e2;

    r = place_of(v, path, &p, e, d);
    if (r)
        return r;
    r = meta_begin(v);
    if (r)
        return r;
    data.first = 0;
    data.size = 0;
    data.nofat = 0;
    if (dir) {
        r = extend_run(v, &data, 0, 0, 1, &k);
        if (r)
            goto out;
        data.size = 1u << (v->spc_shift + 9u);
    }
    zero(f, 32);
    zero(s, 32);
    st16(f + 4, dir ? EXF_ATTR_DIR : 0x20);
    st32(f + 8, STAMP);
    st32(f + 12, STAMP);
    st32(f + 16, STAMP);
    s[1] = (exf_u8)(1u | (data.nofat ? 2u : 0));
    st32(s + 8, data.size);
    st32(s + 20, data.first);
    st32(s + 24, data.size);
    r = put_set(v, &p, f, s, e, d);
    if (r && dir)
        free_run(v, &data, 0, 1);
out:
    e2 = meta_end(v);
    return r ? r : e2;
}

/* Marks the set at `index` of `dir` unused, its File entry first. */
static int kill_set(struct exf_vol *v, const struct exf_run *dir, exf_u32 index)
{
    struct exf_dir d;
    exf_u8 s[32];
    exf_u32 i, n = 0;
    int r;

    d.run = *dir;
    d.cl_idx = d.cl = 0;
    for (i = 0; i <= n; i++) {
        r = read_entry(v, &d, index + i, s);
        if (r)
            return r < 0 ? r : EXF_ECORRUPT;
        if (!i) {
            if (s[0] != 0x85)
                return EXF_ECORRUPT;
            n = s[1];
        }
        s[0] &= 0x7F;
        r = write_entry(v, &d, index + i, s);
        if (r)
            return r;
    }
    return 0;
}

int exf_remove(struct exf_vol *v, const struct exf_ent *e)
{
    int r, r2;

    if (e->index == EXF_ROOT_INDEX || (e->attr & EXF_ATTR_DIR))
        return EXF_EINVAL;
    if (!v->bm_first || e->size_hi)
        return EXF_EROFS;
    r = meta_begin(v);
    if (r)
        return r;
    /* The set first, then the clusters: a torn remove leaks clusters, never shares them. */
    r = kill_set(v, &e->dir, e->index);
    if (!r)
        r = free_run(v, &e->data, 0, clusters_of(v, e->data.size));
    r2 = meta_end(v);
    return r ? r : r2;
}

int exf_rename(struct exf_vol *v, const struct exf_ent *src, const exf_u16 *to, struct exf_ent *e,
               struct exf_dir *d)
{
    struct place p;
    struct exf_run sdir = src->dir;
    exf_u32 sindex = src->index, sattr = src->attr;
    exf_u8 f[32], s[32];
    int r, r2;

    if (sindex == EXF_ROOT_INDEX)
        return EXF_EINVAL;
    r = place_of(v, to, &p, e, d);
    /* the name may be taken by the entry itself (a change of case) */
    if (r == EXF_EEXIST && (e->index != sindex || e->dir.first != sdir.first))
        return r;
    if (r && r != EXF_EEXIST)
        return r;
    /* a directory stays in its parent (no moves into its own subtree) */
    if ((sattr & EXF_ATTR_DIR) && p.parent.first != sdir.first)
        return EXF_EINVAL;
    d->run = sdir;
    d->cl_idx = d->cl = 0;
    if ((r = read_entry(v, d, sindex, f)) != 0 || (r = read_entry(v, d, sindex + 1, s)) != 0)
        return r < 0 ? r : EXF_ECORRUPT;
    if (f[0] != 0x85 || s[0] != 0xC0)
        return EXF_ECORRUPT;
    r = meta_begin(v);
    if (r)
        return r;
    /* The new set first, then the old one goes: a torn rename leaves both names. */
    r = put_set(v, &p, f, s, e, d);
    if (!r)
        r = kill_set(v, &sdir, sindex);
    r2 = meta_end(v);
    return r ? r : r2;
}

int exf_setattr(struct exf_vol *v, const struct exf_ent *e, exf_u32 attr)
{
    struct exf_dir d;
    exf_u8 f[32];
    int r, r2;

    if (e->index == EXF_ROOT_INDEX)
        return EXF_EINVAL;
    if (!v->bm_first)
        return EXF_EROFS;
    d.run = e->dir;
    d.cl_idx = d.cl = 0;
    r = read_entry(v, &d, e->index, f);
    if (r)
        return r < 0 ? r : EXF_ECORRUPT;
    if (f[0] != 0x85)
        return EXF_ECORRUPT;
    attr = (le16(f + 4) & EXF_ATTR_DIR) | (attr & 0x27);   /* read-only, hidden, system, archive */
    if (attr == le16(f + 4))
        return 0;
    r = meta_begin(v);
    if (!r) {
        st16(f + 4, attr);
        r = write_entry(v, &d, e->index, f);
        if (!r)
            r = set_checksum(v, &d, e->index);
    }
    r2 = meta_end(v);
    return r ? r : r2;
}
