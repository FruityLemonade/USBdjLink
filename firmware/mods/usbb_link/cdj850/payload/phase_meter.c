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
#define DSP_SPEED_ONE  0x080000u
#define DSP_SPEED_MASK 0x3FFFFFu /* SHI word 1 without Master Tempo */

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
static int pm_grid_position(u32 ms, u32 *window, u32 *count, u32 *index)
{
    u32 page = C850_GRID_WINDOW_INDEX;
    u32 first = page * 500u, total = C850_GRID_BEAT_COUNT;
    u32 n, lo, hi;

    if (C850_IS_USB_MODE != 1 || PM_GRID_VALID != 1u || total <= first)
        return 0;
    n = total - first;
    if (n > 1000u)
        n = 1000u;
    if ((ms < C850_GRID_TIME_MS(0) && page != 0u) ||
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
    *window = page;
    *count = n;
    *index = lo;
    return 1;
}

static u32 pm_beat_duration(u32 index, u32 count, u32 start)
{
    u32 next = index + 1u < count ? C850_GRID_TIME_MS(index + 1u) : 0;
    u32 bpm = C850_GRID_BPM100(index);
    u32 duration = next > start ? next - start : bpm ? 6000000u / bpm : 0;

    return duration >= 50u && duration <= 6000u ? duration : 0;
}

static u32 pm_grid_clock(u32 *base_bpm, u32 speed)
{
    u32 ms = C850_PLAY_FRAME * 40u / 3u;
    u32 window, n, index, start, duration, beat, bpm;
    s32 offset;

    *base_bpm = 0;
    if (!pm_grid_position(ms, &window, &n, &index))
        return 0;
    start = C850_GRID_TIME_MS(index);
    beat = C850_GRID_BEAT_IN_BAR(index);
    if (beat < 1u || beat > 4u)
        return 0;
    duration = pm_beat_duration(index, n, start);
    if (!duration)
        return 0;
    bpm = C850_GRID_BPM100(index);
    if (PM_GRID_VALID != 1u || C850_GRID_WINDOW_INDEX != window)
        return 0;
    *base_bpm = bpm ? bpm : (6000000u + duration / 2u) / duration;
    offset = (s32)(ms - start) % (s32)(4u * duration);
    if (offset < 0)
        offset += 4u * duration;
    if (speed) {
        u32 period = (duration * DSP_SPEED_ONE + speed / 2u) / speed;
        u32 phase = ((beat - 1u) * PHASE_BEAT + (u32)offset * PHASE_BEAT / duration) & PHASE_MASK;
        if (period >= 100u && period <= 3000u)
            return phase << 16 | period;
    }
    return 0;
}

static int pm_snap_delta(u32 pos, u32 phase, u32 index, u32 count, s32 *delta)
{
    u32 start = C850_GRID_TIME_MS(index);
    u32 duration = pm_beat_duration(index, count, start);
    /* Seven PCM blocks per 75 Hz frame gives 21 blocks per 40 ms. */
    u32 scale = 40u * PHASE_BEAT;
    u32 target;

    if (!duration)
        return 0;
    target = start / 40u * 21u +
        (((start % 40u) * PHASE_BEAT + duration * phase) * 21u + scale / 2u) / scale;
    *delta = (s32)target - (s32)pos;
    return 1;
}

/* Find the closest occurrence of the master's fractional beat. Adjacent
 * intervals can have different lengths on a variable grid. */
int usbb_grid_snap_delta(u32 pos, u32 phase, s32 *delta)
{
    u32 ms = pos / 21u * 40u + pos % 21u * 40u / 21u;
    u32 window, n, index;
    s32 current, adjacent;

    if (!pm_grid_position(ms, &window, &n, &index) ||
        !pm_snap_delta(pos, phase, index, n, &current))
        return 0;
    if (((current < 0 && index + 1u < n) || (current > 0 && index > 0)) &&
        pm_snap_delta(pos, phase, current < 0 ? index + 1u : index - 1u, n, &adjacent)) {
        s32 distance = current < 0 ? -current : current;
        s32 other_distance = adjacent < 0 ? -adjacent : adjacent;
        if (other_distance < distance)
            current = adjacent;
    } else {
        /* Don't substitute a long jump when the nearest occurrence could
         * lie outside the resident grid or before the first beat. */
        u32 duration = pm_beat_duration(index, n, C850_GRID_TIME_MS(index));
        if ((u32)(current < 0 ? -current : current) > duration * 21u / 80u)
            return 0;
    }
    if (PM_GRID_VALID != 1u || C850_GRID_WINDOW_INDEX != window)
        return 0;
    *delta = current;
    return 1;
}

u32 usbb_grid_clock(void)
{
    u32 base;

    return pm_grid_clock(&base, DSP_SPEED_ONE);
}

u32 usbb_grid_bpm100(void)
{
    u32 base;

    pm_grid_clock(&base, DSP_SPEED_ONE);
    return base;
}

u32 usbb_phase_sample(u32 *bpm100)
{
    u8 state = C850_PLAYER_STATE;

    *bpm100 = 0;
    if ((state == C850_STATE_PLAYING || state == C850_STATE_LOOPING) &&
        C850_AUDIO_STATE == 3 && !C850_AUDIO_REVERSE && !C850_SPEED_SUBSTATE) {
        /* The phase estimate follows the stock DSP rate during a rim nudge.
         * Keep BPM at the underlying pitch so the follower's tempo stays put. */
        u32 base, clock = pm_grid_clock(&base, C850_DSP_TARGET_SPEED & DSP_SPEED_MASK);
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
        return pm_grid_clock(&base, C850_DSP_TARGET_SPEED & DSP_SPEED_MASK);
    return 0;
}

enum { MODE_TITLE = 10, MODE_INFO = 11, COLUMNS = 100, DISPLAY_BEATS = 8 };
#define TX_FRAME(i) ((volatile u8 *)(0x0C9D07D0u + (i) * 16u))
#define TX_LAST        C850_U32(0x0C9D0AC0)
#define TX_TEXT_LAST   C850_U8(0x0C9D0B15)
#define RED_SEQUENCE   C850_U8(0x0C9D1200)
#define RED_DIRTY      C850_U32(0x0C9D1214)

static u8 pm_open;
static u32 pm_local, pm_peer;

int usbb_phase_active(void)
{
    return pm_open;
}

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

    pm_local = usbb_grid_clock();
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
    unsigned span = DISPLAY_BEATS * PHASE_BEAT;
    unsigned distance = (span + beat * PHASE_BEAT - (clock >> 16)) % span;

    return (COLUMNS / 2 + distance * COLUMNS / span) % COLUMNS;
}

/* Emit the two auxiliary displays just before MAIN publishes the TX length.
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
        for (beat = 0; beat < DISPLAY_BEATS; beat++) {
            unsigned col = pm_column(pm_local, beat);
            int downbeat = beat % (PHASE_BAR / PHASE_BEAT) == 0;
            local[col] = downbeat ? 15u : 9u;
            if (downbeat)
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
        for (beat = 0; beat < DISPLAY_BEATS; beat++) {
            unsigned col = pm_column(pm_peer, beat);
            frame[2 + col / 8] |= (u8)(0x80u >> (col % 8u));
            if (beat % (PHASE_BAR / PHASE_BEAT) == 0) {
                col = (col + 1u) % COLUMNS;
                frame[2 + col / 8] |= (u8)(0x80u >> (col % 8u));
            }
        }
    }
    TX_LAST = last;
}
