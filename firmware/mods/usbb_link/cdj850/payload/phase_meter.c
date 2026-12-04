/* SPDX-License-Identifier: GPL-2.0-or-later */
/* INFO Page 2 navigation is based on the vendored CDJ-850 phase_meter mod. */
#include "c850_ui.h"
#include "phase_meter.h"
#include "tempo_sync.h"

#define PM_MAX_ITEMS    18
#define PM_REC_COUNT(r) C850_U8((r) + 0x851u)
#define PM_REC_TRACK(r) C850_S16((r) + 0x14u)
#define PM_REC_VALID    3u
#define PM_GRID_VALID   C850_U32(C850_GRID_CTX + 0x70u)

#define PM_CODE_0       0x13u
#define PM_CODE_1       0x14u
#define PM_CODE_2       0x15u

static u8 pm_last_cursor;

static int pm_page_index(const volatile u8 *list, int n)
{
    int i;

    for (i = 2; i + 2 < n; i++) {
        if (list[i] == PM_CODE_0 && list[i + 1] == PM_CODE_1 && list[i + 2] == PM_CODE_2)
            return i;
    }
    return -1;
}

/* Insert {PM_CODE_0, PM_CODE_1, PM_CODE_2} at indices 2..4 of `list[0..n)`.
 * Returns the new count (<= PM_MAX_ITEMS), or 0 if unchanged. */
static int pm_insert_items(volatile u8 *list, int n)
{
    int i, page, out_n;

    if (n < 2 || n > PM_MAX_ITEMS)
        return 0;
    page = pm_page_index(list, n);
    if (page == 2)
        return 0;
    /* INFO ORDER can move the placeholder run after the real metadata. */
    if (page >= 0) {
        for (i = page + 3; i < n; i++)
            list[i - 3] = list[i];
        n -= 3;
    }

    out_n = n + 3;
    if (out_n > PM_MAX_ITEMS)
        out_n = PM_MAX_ITEMS;
    for (i = out_n - 1; i >= 5; i--)
        list[i] = list[i - 3];
    list[2] = PM_CODE_0;
    list[3] = PM_CODE_1;
    list[4] = PM_CODE_2;
    return out_n;
}

static void pm_update_records(void)
{
    u32 rec = C850_DB_RECORDS;
    int i;

    for (i = 0; i < 3; i++, rec += C850_DB_RECORD_SIZE) {
        int new_n;

        if (C850_U32(rec) != PM_REC_VALID)
            continue;
        new_n = pm_insert_items((volatile u8 *)(rec + 0x852u), PM_REC_COUNT(rec));
        if (new_n) {
            PM_REC_COUNT(rec) = (u8)new_n;
            if (PM_REC_TRACK(rec) == C850_INFO_TRACK)
                C850_INFO_COUNT = (u8)new_n;
        }
    }
}

static void pm_strip_records(void)
{
    u32 rec = C850_DB_RECORDS;
    int i;

    for (i = 0; i < 3; i++, rec += C850_DB_RECORD_SIZE) {
        volatile u8 *list = (volatile u8 *)(rec + 0x852u);
        int n, k, page;

        if (C850_U32(rec) != PM_REC_VALID)
            continue;
        n = (int)PM_REC_COUNT(rec);
        if (n > PM_MAX_ITEMS)
            continue;
        page = pm_page_index(list, n);
        if (page < 0)
            continue;
        for (k = page + 3; k < n; k++)
            list[k - 3] = list[k];
        n -= 3;
        PM_REC_COUNT(rec) = (u8)n;
        if (PM_REC_TRACK(rec) == C850_INFO_TRACK) {
            C850_INFO_COUNT = (u8)n;
            if (C850_INFO_CURSOR >= (u8)n)
                C850_INFO_CURSOR = (u8)(n - 1);
        }
    }
}

/* Read the resident PQTZ window without paging it in from the USB volume. */
static u32 pm_grid_clock(u32 *base_bpm)
{
    u32 window = C850_GRID_WINDOW_INDEX;
    u32 first = window * 500u, total = C850_GRID_BEAT_COUNT;
    u32 ms = C850_PLAY_FRAME * 40u / 3u;
    u32 n, lo, hi, start, duration, beat;
    u32 bpm;
    s32 offset, speed;

    *base_bpm = 0;
    if (C850_IS_USB_MODE != 1 || PM_GRID_VALID != 1u || total <= first)
        return 0;
    n = total - first;
    if (n > 1000u)
        n = 1000u;
    if ((ms < C850_GRID_TIME_MS(0) && window != 0u) ||
        (ms >= C850_GRID_TIME_MS(n - 1u) && first + n < total))
        return 0;

    lo = 0;
    hi = n;
    while (hi - lo > 1u) {
        u32 mid = (lo + hi) / 2u;
        if (C850_GRID_TIME_MS(mid) <= ms)
            lo = mid;
        else
            hi = mid;
    }
    start = C850_GRID_TIME_MS(lo);
    beat = C850_GRID_BEAT_IN_BAR(lo);
    if (beat < 1u || beat > 4u)
        return 0;
    if (lo + 1u < n && C850_GRID_TIME_MS(lo + 1u) > start)
        duration = C850_GRID_TIME_MS(lo + 1u) - start;
    else if (C850_GRID_BPM100(lo))
        duration = 6000000u / C850_GRID_BPM100(lo);
    else
        return 0;
    if (duration < 50u || duration > 6000u)
        return 0;
    if (PM_GRID_VALID != 1u || C850_GRID_WINDOW_INDEX != window)
        return 0;
    bpm = C850_GRID_BPM100(lo);
    *base_bpm = bpm ? bpm : (6000000u + duration / 2u) / duration;
    offset = (s32)(ms - start) % (s32)(4u * duration);
    if (offset < 0)
        offset += 4u * duration;
    speed = 10000 + c850_effective_pitch();
    if (speed <= 0)
        return 0;
    {
        u32 period = duration * 10000u / (u32)speed;
        u32 phase = ((beat - 1u) * PHASE_BEAT + (u32)offset * PHASE_BEAT / duration) & PHASE_MASK;
        if (period >= 100u && period <= 3000u)
            return phase << 16 | period;
    }
    return 0;
}

u32 usbb_grid_bpm100(void)
{
    u32 base;

    pm_grid_clock(&base);
    return base;
}

u32 usbb_phase_sample(u32 *bpm100)
{
    u8 state = C850_PLAYER_STATE;

    *bpm100 = 0;
    if ((state == C850_STATE_PLAYING || state == C850_STATE_LOOPING) &&
        C850_AUDIO_STATE == 3 && !C850_AUDIO_REVERSE && !C850_SPEED_SUBSTATE) {
        u32 base, clock = pm_grid_clock(&base);
        if (clock)
            *bpm100 = usbb_playing_bpm100(base);
        return clock;
    }
    return 0;
}

u32 usbb_beat_clock(void)
{
    u32 base;

    if (C850_AUDIO_STATE == 3 && !C850_AUDIO_REVERSE && !C850_SPEED_SUBSTATE &&
        !C850_JOG_TOUCHED && !(C850_K0 & (C850_K0_CUE | C850_K0_REV |
                                        C850_K0_SEARCH_REV | C850_K0_SEARCH_FWD)))
        return pm_grid_clock(&base);
    return 0;
}

enum { MODE_TITLE = 10, MODE_INFO = 11, COLUMNS = 100, BEAT_COLUMNS = 25 };
#define TX_FRAME(i) ((volatile u8 *)(0x0C9D07D0u + (i) * 16u))
#define TX_LAST        C850_U32(0x0C9D0AC0)
#define TX_TEXT_LAST   C850_U8(0x0C9D0B15)
#define RED_SEQUENCE   C850_U8(0x0C9D1200)
#define RED_DIRTY      C850_U32(0x0C9D1214)

static u8 pm_open;
static u32 pm_local, pm_peer;

static void pm_row(int r, u8 type, const char *text)
{
    volatile u8 *row = (volatile u8 *)C850_MATRIX_ROW(r);
    volatile u8 *source = (volatile u8 *)C850_ROW_SOURCE(r);
    unsigned n;

    row[0] = (u8)(r + 1);
    row[1] = type;
    row[2] = row[3] = 0;
    for (n = 0; text[n]; n++) {
        row[5 + n] = (u8)text[n];
        source[n] = (u8)text[n];
    }
    source[n] = 0;
    row[4] = (u8)n;
}

static const char *pm_utility_value(void)
{
    return c850_ui_flag(C850_UI_FLAG_PHASE_METER_OFF) ? "OFF" : "ON";
}

static void pm_utility_select(void)
{
    c850_ui_set_flag(C850_UI_FLAG_PHASE_METER_OFF,
                    !c850_ui_flag(C850_UI_FLAG_PHASE_METER_OFF));
}

static const c850_ui_utility_item pm_utility_item = {
    50u, "PHASE METER", pm_utility_value, pm_utility_select,
};
C850_UI_UTILITY_ITEM(pm_utility_item);

void usbb_phase_display(u32 *regs, u32 *sp)
{
    const char *status;
    u32 base;
    u8 cursor;
    int was_open = pm_open;

    (void)regs;
    (void)sp;
    pm_open = 0;
    if (c850_ui_flag(C850_UI_FLAG_PHASE_METER_OFF)) {
        if (C850_IS_USB_MODE == 1)
            pm_strip_records();
        goto leave;
    }
    if (C850_IS_USB_MODE != 1)
        goto leave;

    pm_update_records();
    if (C850_DISPLAY_MODE != MODE_INFO)
        goto leave;
    cursor = C850_INFO_CURSOR;
    if (cursor == 3u || cursor == 4u) {
        cursor = pm_last_cursor == 2u && C850_INFO_COUNT > 5u ? 5u : 2u;
        C850_INFO_CURSOR = cursor;
    }
    if (cursor != 2u)
        goto leave;

    pm_local = pm_grid_clock(&base);
    pm_peer = usbb_phase_peer();
    status = usbb_tempo_status();
    if (!status)
        status = !pm_local ? "NO BEAT GRID" : !pm_peer ? "NO PLAYING PEER" : "YOU / PEER";
    pm_row(0, 0x02, "PHASE METER");
    pm_row(1, 0x0D, status);
    pm_row(2, 0, "");
    /* Title mode gives the bottom five matrix pixels to the overview packets. */
    C850_DISPLAY_MODE = MODE_TITLE;
    C850_U8(0x0C9D0AFCu) = C850_U8(0x0C9D0AFDu) = 0;
    C850_U16(0x0C9D0AFEu) = C850_U16(0x0C9D0B00u) = 0;
    C850_U8(0x0C9D0B14u) &= 0x1Fu;
    pm_open = 1;
leave:
    pm_last_cursor = C850_INFO_CURSOR;
    if (was_open && !pm_open) {
        C850_WAVEFORM_CHANGED = 1u;
        RED_DIRTY = 1u;
    }
}

static unsigned pm_column(u32 clock, unsigned beat)
{
    unsigned elapsed = ((clock >> 16) * COLUMNS) / (4u * PHASE_BEAT);
    return (COLUMNS + COLUMNS / 2 + beat * BEAT_COLUMNS - elapsed) % COLUMNS;
}

/* Replace the two auxiliary displays just before MAIN publishes the TX length.
 * The stock serializer still owns the header, text rows and SCIF1 checksum. */
void usbb_phase_tx(void)
{
    unsigned i, beat, last = TX_TEXT_LAST;
    u8 local[COLUMNS];
    volatile u8 *frame;

    if (!pm_open || TX_FRAME(0)[2] != MODE_TITLE || last > 0x25u)
        return;

    for (i = 0; i < COLUMNS; i++)
        local[i] = pm_local ? 3u : 0;
    if (pm_local) {
        for (beat = 0; beat < 4; beat++) {
            unsigned col = pm_column(pm_local, beat);
            local[col] = beat == 0 ? 15u : 9u;
            if (beat == 0)
                local[(col + 1u) % COLUMNS] = 15u;
        }
        if (local[COLUMNS / 2] < 6u)
            local[COLUMNS / 2] = 6u;
    }
    i = 0;
    for (beat = 0; beat < 8; beat++) {
        unsigned b = beat == 0 ? 3u : 1u;
        frame = TX_FRAME(++last);
        frame[0] = (u8)(0x70u + beat);
        if (beat == 0) {
            frame[1] = ++C850_WAVEFORM_SEQUENCE;
            frame[2] = 0;
        }
        for (; b < 15u; b++)
            frame[b] = i < COLUMNS ? local[i++] : 0;
    }

    frame = TX_FRAME(++last);
    frame[0] = 0x60u;
    frame[1] = ++RED_SEQUENCE;
    for (i = 2; i < 15; i++)
        frame[i] = 0;
    if (pm_peer) {
        for (beat = 0; beat < 4; beat++) {
            unsigned col = pm_column(pm_peer, beat);
            frame[2 + col / 8] |= (u8)(0x80u >> (col % 8u));
            if (beat == 0) {
                col = (col + 1u) % COLUMNS;
                frame[2 + col / 8] |= (u8)(0x80u >> (col % 8u));
            }
        }
    }
    TX_LAST = last;
}
