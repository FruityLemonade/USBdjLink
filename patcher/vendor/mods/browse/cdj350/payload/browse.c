/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * browse (CDJ-350 MAIN 1.14): played markers and BPM / key order of every
 * USB track list (TRACK, playlists, an album's tracks, ...) in the
 * rekordbox USB browser (see ../patch.py and docs/cdj350.md, "Browse").
 *
 * The rekordbox DB client is the same library as the CDJ-850's, so the
 * played table and the sort hooks follow mods/browse/cdj850/payload/browse.c.
 * What differs on the CDJ-350: the played time counts in the 1 ms key tick
 * (no display-pass hook), the sort order is a UTILITY item (SORT DEFAULT /
 * BPM / KEY, saved; the CDJ-350's MENU key is DISPLAY), and the sort hooks
 * a span inside finish_results (called with bsr, not through a pool word).
 */
#include "c350_ui.h"

#define PLAYED_MS       20001u
#define HISTORY_SIZE    1024u
#define TITLE_WORDS     128
#define DB_ID_COL       0u
#define DB_BPM_COL      8u
#define DB_KEY_COL      0x14u
#define DB_USB_DRIVE    3u
#define DB_USB_TRACKS   0x0301u                 /* drive 3, rekordbox DB kind 1 */
#define CACHE_TITLE_OFF 0x14u                   /* UTF-16 title after a cache entry's track id */
#define DB_REQUEST_SPARE_ARG 7u                 /* menu cache key word, zero in USB browse requests */
#define DB_ITEM_TRACK   0x04u

/* finish_results' results object and its 0x14-byte rows (as the CDJ-850's) */
#define RESULTS_COUNT(r)     C350_U16((r) + 2)
#define RESULTS_SELECTION(r) C350_U32((r) + 0xC)
#define RESULTS_INDEX(r)     C350_U32((r) + 0x2C)  /* u16 row numbers in display order */
#define RESULTS_ROWS(r)      C350_U32((r) + 0x44)
#define RESULTS_NUMBERED(r)  C350_U8((r) + 7)      /* finish_results numbers the rows (+0x0A) */
#define RESULTS_MAGIC_OFF    0x48u
#define RESULTS_MAGIC        0xAFD837B9u           /* checked by finish_results (0x0C0AFCEC) */
#define ROW_SIZE             0x14u
#define ROW_ID(row)          C350_U32(row)          /* content ID of a track row */
#define ROW_TYPE(row)        C350_U8((row) + 0x0C)  /* item type, 4 = track */

#define TICK_MS         C350_U32(0x0CD2DCC0)    /* +1 per 1 ms tick */
#define VIEW_SHOWN      C350_U8(0x0CD48534)     /* 1: the track view shows 0x0CD48546 */
#define VIEW_TRACK_A    C350_S16(0x0CD48546)
#define VIEW_TRACK_B    C350_S16(0x0C9B8162)

#define STOCK_KEYS_TICK     C350_FN(0x0C0C6EBC, void, (void))
#define STOCK_ADD_ITEM      C350_FN(0x0C02B900, int, (u32, u32, u32, u32))
#define STOCK_SORT_MENU     C350_FN(0x0C06CC04, void, (u32))
#define STOCK_UNMOUNT       C350_FN(0x0C04CA9C, int, (u32, u32))
#define STOCK_MENU_CACHE    C350_FN(0x0C0B083C, int, (u32, u32, u32, volatile u32 *))
#define STOCK_TRACK_QUERY   C350_FN(0x0C073C68, u32, (u32, u32, u32, u32, u32, u32))
#define STOCK_BROWSE_REDRAW C350_FN(0x0C036902, void, (void))  /* display side: cmd 3 / 0, current level */
#define BROWSE_UI_STATE     C350_U32(0x0C9998F0)                /* 4 idle, 2 waiting for a reply */
#define STOCK_CURSOR_NEXT   C350_FN(0x0C107712, u32, (u32, u32 *))
#define STOCK_ROW_COLUMN    C350_FN(0x0C107786, u32 *, (u32, u32, u8 *))
#define STOCK_CURSOR_CLOSE  C350_FN(0x0C10753C, int, (u32))
#define STOCK_MALLOC        C350_FN(0x0C07F49C, void *, (u32))   /* edbmalloc */
#define STOCK_FREE          C350_FN(0x0C07F508, void, (void *))  /* edbfree, NULL ok */

volatile u32 browse_on = 1;

struct played_track {
    u32 id;
    u32 elapsed;
};

/* The 1 ms tick is the only writer of the table. The database task
 * publishes the mount generation and reads the table to format replies. */
static volatile struct played_track played[HISTORY_SIZE];
static volatile u32 mount_generation;
static volatile u8 export_mounted;
static volatile u32 history_generation;
static u32 previous_id;

volatile u32 browse_marked;             /* evidence: titles prefixed */
volatile u32 browse_sorted;             /* evidence: sorted USB track lists */
volatile u32 browse_resorted;           /* evidence: open lists reordered by a SORT change */
static u32 open_results;                /* the open track list (track list sort, below) */

/* Pool 0x0C053D94 (read at 0x0C053CAC): the successful export.pdb open
 * loads the sort menu; a new USB export clears the played table. */
void browse_mount_export(u32 drive)
{
    STOCK_SORT_MENU(drive);
    if (drive == DB_USB_DRIVE) {
        mount_generation++;
        export_mounted = 1;
    }
}

/* Pool 0x0C0542E4 (read at 0x0C05409A): the DB closes a drive. */
int browse_unmount_export(u32 db, u32 drive)
{
    if (drive == DB_USB_DRIVE) {
        export_mounted = 0;
        open_results = 0;
    }
    return STOCK_UNMOUNT(db, drive);
}

static volatile struct played_track *history_slot(u32 id)
{
    u32 start = (id ^ (id >> 10)) & (HISTORY_SIZE - 1);
    u32 index = start;

    do {
        if (!played[index].id || played[index].id == id)
            return &played[index];
        index = (index + 1) & (HISTORY_SIZE - 1);
    } while (index != start);
    return 0;
}

/* The rekordbox id of the loaded USB track, 0 if none. */
static u32 loaded_id(void)
{
    int track = VIEW_SHOWN == 1 ? VIEW_TRACK_A : VIEW_TRACK_B;
    u32 rec;

    if (track == 0 || track == -1)
        return 0;
    rec = c350_record_of_track(track);
    return rec ? C350_REC_ID(rec) : 0;
}

/* Pool 0x0C0AE44C (read at 0x0C0AE422 in the 1 ms tick): keys_tick_1ms,
 * then one millisecond for the loaded track while it plays or loops. */
void browse_tick(void)
{
    volatile struct played_track *slot;
    u32 generation = mount_generation;
    u32 state, id, i;

    STOCK_KEYS_TICK();
    if (generation != history_generation) {
        for (i = 0; i < HISTORY_SIZE; i++) {
            played[i].id = 0;
            played[i].elapsed = 0;
        }
        previous_id = 0;
        history_generation = generation;
    }
    if (!browse_on || !export_mounted || C350_SOURCE_INDEX != 2 || C350_IS_USB_MODE != 1) {
        previous_id = 0;
        return;
    }
    state = C350_PLAYER_STATE;
    if (state != C350_STATE_PLAYING && state != C350_STATE_LOOPING) {
        previous_id = 0;
        return;
    }
    id = loaded_id();
    if (id && id == previous_id) {
        slot = history_slot(id);
        if (slot && slot->elapsed < PLAYED_MS) {
            slot->id = id;
            slot->elapsed++;
        }
    }
    previous_id = id;
}

int browse_played(u32 id)
{
    volatile struct played_track *slot = history_slot(id);

    return slot && slot->id == id && slot->elapsed >= PLAYED_MS;
}

/* Pool 0x0C02CE98 (read at 0x0C02CDF2): the browse reply adds its header
 * and each item through this routine (r5 item type, r7 the UTF-16 title in
 * the 0x114-byte cache entry). A played track's title gets a '*'. */
int browse_add_item(u32 reply, u32 type, u32 attr, u32 title)
{
    static u16 marked_title[TITLE_WORDS];
    const volatile u16 *t = (const volatile u16 *)title;
    u32 id;
    int n;

    type &= 0xFFu;
    if (!browse_on || !export_mounted || history_generation != mount_generation ||
        C350_SOURCE_INDEX != 2 || (type != 0x04 && type != 0x5A && type != 0x5D) ||
        !title || (title & 1))
        return STOCK_ADD_ITEM(reply, type, attr, title);
    id = C350_U32(title - CACHE_TITLE_OFF);
    if (!id || id == 0xFFFFFFFFu || !t[0] || !browse_played(id))
        return STOCK_ADD_ITEM(reply, type, attr, title);
    marked_title[0] = '*';
    for (n = 1; n < TITLE_WORDS - 1 && t[n - 1]; n++)
        marked_title[n] = t[n - 1];
    if (marked_title[n - 1] >= 0xD800 && marked_title[n - 1] <= 0xDBFF)
        n--;
    marked_title[n] = 0;
    browse_marked++;
    return STOCK_ADD_ITEM(reply, type, attr, (u32)marked_title);
}

/* ---- track list sort ---- */

enum sort_mode { SORT_DEFAULT, SORT_BPM, SORT_KEY };

static u8 request_sort;     /* database task: the order of the request being served */
static volatile u32 sort_generation;    /* +1 per SORT change: older cached lists never match */

/* The open track list: the results finish_results last built for a USB
 * track list, with its stock index (the list's own order) and each row's
 * BPM and key, so a SORT change can reorder it in place without the
 * database. Buffers from edbmalloc, in the database task. */
static u32 open_results;
static u32 open_rows;
static u32 open_index;
static u32 open_count;
static u16 *open_stock;
static u32 *open_bpm;       /* by row number */
static u32 *open_key;
static void *open_work;     /* count struct id_row for order_index */

static u32 selected_sort(void)
{
    u32 s = c350_ui_field(C350_UI_FLAG_SORT_MASK, C350_UI_FLAG_SORT_SHIFT);

    return s <= SORT_KEY ? s : SORT_DEFAULT;
}

static int usb_request(u32 selection)
{
    return browse_on && export_mounted && (selection & 0xFFFFu) == DB_USB_TRACKS;
}

/* Pool 0x0C04F478 (read at 0x0C04F434): every database request passes the
 * menu cache, which compares the request, the selection's media byte and
 * argument words 1..7 (0x0C0AF370). Word 7 is zero in every USB browse
 * request, so it carries the order: a list cached in one order is never
 * reused in another, and with the SORT generation above it no list cached
 * before a SORT change is reused after it. Playlists (0x1105) skip the cache
 * and are rebuilt. */
int browse_track_cache(u32 cache, u32 selection, u32 request, volatile u32 *arguments)
{
    request_sort = SORT_DEFAULT;
    if (usb_request(selection)) {
        request_sort = (u8)selected_sort();
        arguments[DB_REQUEST_SPARE_ARG] = request_sort | sort_generation << 8;
    }
    return STOCK_MENU_CACHE(cache, selection, request, arguments);
}

struct id_row {
    u32 id;
    u32 row;
};

static void sort_id_rows(struct id_row *v, u32 n)
{
    u32 gap, i, j;

    for (gap = n / 2; gap; gap /= 2)
        for (i = gap; i < n; i++) {
            struct id_row t = v[i];

            for (j = i; j >= gap && t.id < v[j - gap].id; j -= gap)
                v[j] = v[j - gap];
            v[j] = t;
        }
}

static const struct id_row *find_id(const struct id_row *v, u32 n, u32 id)
{
    u32 lo = 0, hi = n;

    while (lo < hi) {
        u32 mid = (lo + hi) / 2;

        if (v[mid].id < id)
            lo = mid + 1;
        else
            hi = mid;
    }
    return lo < n && v[lo].id == id ? &v[lo] : 0;
}

static u32 column_u32(u32 row, u32 column)
{
    u8 converted = 0;
    u32 *value = STOCK_ROW_COLUMN(row, column, &converted);
    u32 v = value ? *value : 0;

    if (converted)
        STOCK_FREE(value);
    return v;
}

/* One pass over djdbContent: the BPM and key of every result row, by the
 * row's content ID (ids sorted by ID). Rows whose ID the table lacks keep
 * 0xFFFFFFFF (last). */
static int content_values(u32 selection, const struct id_row *ids, u32 count, u32 *bpm, u32 *key)
{
    u32 cursor, row, error = 0, i;

    for (i = 0; i < count; i++)
        bpm[i] = key[i] = 0xFFFFFFFFu;
    cursor = STOCK_TRACK_QUERY(0, 4, 0xFFFFFFFFu, 0xFFFFFFFFu, 0xFFFFFFFFu, selection);
    if (!cursor)
        return 0;
    while ((row = STOCK_CURSOR_NEXT(cursor, &error)) != 0) {
        const struct id_row *hit = find_id(ids, count, column_u32(row, DB_ID_COL));

        if (hit) {
            u32 b = column_u32(row, DB_BPM_COL), k = column_u32(row, DB_KEY_COL);
            const struct id_row *first = hit;

            /* a playlist may hold the same track twice */
            while (first > ids && first[-1].id == hit->id)
                first--;
            for (; first < ids + count && first->id == hit->id; first++) {
                bpm[first->row] = b;
                key[first->row] = k;
            }
        }
    }
    STOCK_CURSOR_CLOSE(cursor);
    return 1;
}

/* Reorder the index by value, keeping the stock order (title, playlist
 * position, ...) among equal values. The index holds the stock order on
 * entry. No database call, no allocation: also safe from the key task. */
static void order_index(volatile u16 *index, u32 count, const u32 *values, struct id_row *work)
{
    u32 gap, i, j;

    for (i = 0; i < count; i++) {
        work[i].id = values[index[i]];
        work[i].row = (i << 16) | index[i];
    }
    for (gap = count / 2; gap; gap /= 2)
        for (i = gap; i < count; i++) {
            struct id_row t = work[i];

            for (j = i; j >= gap && (t.id < work[j - gap].id ||
                 (t.id == work[j - gap].id && t.row < work[j - gap].row)); j -= gap)
                work[j] = work[j - gap];
            work[j] = t;
        }
    for (i = 0; i < count; i++)
        index[i] = (u16)work[i].row;
}

static int track_list(u32 results)
{
    u32 rows = RESULTS_ROWS(results);
    u32 count = RESULTS_COUNT(results);
    u32 i;

    if (!RESULTS_INDEX(results) || !rows || !count)
        return 0;
    for (i = 0; i < count; i++)
        if (ROW_TYPE(rows + i * ROW_SIZE) != DB_ITEM_TRACK)
            return 0;   /* not a track list (artists, playlists, keys, ...) */
    return 1;
}

static void forget_open(void)
{
    open_results = 0;
    STOCK_FREE(open_stock);
    STOCK_FREE(open_bpm);
    STOCK_FREE(open_key);
    STOCK_FREE(open_work);
    open_stock = 0;
    open_bpm = open_key = 0;
    open_work = 0;
}

/* Keep the new list: its stock index and each row's BPM and key. */
static int remember_open(u32 results)
{
    const volatile u16 *index = (const volatile u16 *)RESULTS_INDEX(results);
    u32 rows = RESULTS_ROWS(results);
    u32 count = RESULTS_COUNT(results);
    struct id_row *ids;
    u32 i;

    forget_open();
    open_stock = STOCK_MALLOC(count * sizeof *open_stock);
    open_bpm = STOCK_MALLOC(count * sizeof *open_bpm);
    open_key = STOCK_MALLOC(count * sizeof *open_key);
    open_work = ids = STOCK_MALLOC(count * sizeof *ids);
    if (!open_stock || !open_bpm || !open_key || !ids) {
        forget_open();
        return 0;
    }
    for (i = 0; i < count; i++) {
        open_stock[i] = index[i];
        ids[i].id = ROW_ID(rows + i * ROW_SIZE);
        ids[i].row = i;
    }
    sort_id_rows(ids, count);
    if (!content_values(RESULTS_SELECTION(results), ids, count, open_bpm, open_key)) {
        forget_open();
        return 0;
    }
    open_rows = rows;
    open_index = (u32)index;
    open_count = count;
    open_results = results;
    return 1;
}

/* Hook on finish_results (0x0C0AFA30, called with bsr) at 0x0C0AFB5A, the
 * success path after the index (+0x2C) is built in the list's own order and
 * before the rows are numbered from it. results_hook.s passes the results
 * (r12 there) as the third argument. Track lists are reordered by BPM or
 * key: TRACK, playlists, an artist's or album's tracks, a key's tracks, ... */
void browse_sort_results(u32 *regs, u32 *sp, u32 results)
{
    (void)regs;
    (void)sp;
    if (!results || !usb_request(RESULTS_SELECTION(results)) || !track_list(results) ||
        !remember_open(results))
        return;
    if (request_sort != SORT_DEFAULT && open_count > 1) {
        order_index((volatile u16 *)open_index, open_count,
                    request_sort == SORT_BPM ? open_bpm : open_key, open_work);
        browse_sorted++;
    }
}

/* A SORT change reorders the open list where it is: the browser reads its
 * rows from these results on every redraw (request 0x3000) and sends no new
 * request while the list stays open. Only while the results still hold that
 * list (magic, rows, index and count unchanged). Runs in the key task: it
 * only rewrites the u16 index (each entry a valid row at every moment) and
 * the row numbers. */
static void resort_open(u32 order)
{
    u32 r = open_results;
    volatile u16 *index;
    u32 i;

    sort_generation++;
    if (!r || !export_mounted || C350_U32(r + RESULTS_MAGIC_OFF) != RESULTS_MAGIC ||
        RESULTS_ROWS(r) != open_rows || RESULTS_INDEX(r) != open_index ||
        RESULTS_COUNT(r) != open_count || !usb_request(RESULTS_SELECTION(r)))
        return;
    index = (volatile u16 *)open_index;
    for (i = 0; i < open_count; i++)
        index[i] = open_stock[i];
    if (order != SORT_DEFAULT && open_count > 1)
        order_index(index, open_count, order == SORT_BPM ? open_bpm : open_key, open_work);
    if (RESULTS_NUMBERED(r))
        for (i = 0; i < open_count; i++)
            C350_U16(open_rows + index[i] * ROW_SIZE + 0x0A) = (u16)(i + 1);
    browse_resorted++;
    /* Have the browser fetch the visible rows again (it keeps its own copy
     * of the window), as the stock refresh 0x0C036924 does: only when idle.
     * Busy, the next request it sends reads the reordered results anyway. */
    if (BROWSE_UI_STATE == 4)
        STOCK_BROWSE_REDRAW();
}

/* UTILITY: SORT DEFAULT / BPM / KEY (c350_ui.c owns the list). */
static const char *br_sort_value(void)
{
    static const char *const names[] = { "DEFAULT", "BPM", "KEY" };

    if (!browse_on)
        return 0;
    return names[selected_sort()];
}

static void br_sort_select(void)
{
    u32 order = (selected_sort() + 1u) % 3u;

    c350_ui_set_field(C350_UI_FLAG_SORT_MASK, C350_UI_FLAG_SORT_SHIFT, order);
    resort_open(order);
}

static const c350_ui_utility_item br_sort_item = {
    30u, "SORT", br_sort_value, br_sort_select,
};
C350_UI_UTILITY_ITEM(br_sort_item);
