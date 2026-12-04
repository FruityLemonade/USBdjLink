/* SPDX-License-Identifier: GPL-2.0-or-later */
#include "c850_ui.h"
#include "shared_media.h"

enum {
    EDIT_QUEUE = 32, PLAYED_CAPACITY = 4096, PLAYED_PAGE = 16, MAX_CUES = 10,
    MARK_PLAYED = 1, SAVE_CUE = 2, DELETE_CUE = 3,
};

/* Preserve the stock timing fields used during CALL. Track numbers belong
 * to each deck's current browse list, so the receiving deck supplies them. */
struct cue {
    u32 flags, frame, end, position[4];
};
struct cue_list {
    u32 count;
    struct cue cue[MAX_CUES];
};
struct edit {
    u32 serial, operation, track;
    struct cue cue;
    struct cue_list before;
    u16 path[64];
};
struct cue_reply {
    u32 track, revision;
    struct cue_list list;
};
static union {
    struct {
        u32 query;
        struct edit edit;
    } request;
    struct {
        u32 count, played[PLAYED_PAGE], revision;
        struct cue_list cues;
    } response;
    u8 bytes[SHARED_MEDIA_BYTES];
} wire;

typedef char shared_media_request_fits[
    (sizeof(wire.request) <= SHARED_MEDIA_BYTES) ? 1 : -1];

#define DB_RECORD_ANLZ_PATH 0x3C8u
#define irq_save     C850_FN(0x0C0C688A, u32, (void))
#define irq_restore  C850_FN(0x0C0C6894, void, (u32))
#define CUE_TRACK    C850_S16(0x0CE6585C)
#define LOADED_TRACK C850_S16(0x0C7F6484)
#define CUE_ORDER    C850_U16(0x0C7F6488)
#define RUNTIME_CUES ((volatile u32 (*)[9])C850_MEMCUE_LIST)

static struct edit edits[EDIT_QUEUE];
static volatile u32 head, tail;
static u32 serial;
static volatile u32 enabled;
static volatile u32 wanted_track;
static u32 requested_track, sent_serial;
static struct cue_reply reply;
static u32 applied_track, applied_revision;
static u32 played_cursor;
static volatile u32 played_revision;
static volatile u32 played_ids[PLAYED_CAPACITY];
static u16 current_anlz_path[64];

/* Only the player task calls the native save/delete handlers. */
static struct cue_list before, after;
static int bridge_saves_cue;

void shared_media_reset(int active)
{
    unsigned i;
    u32 sr = irq_save();

    enabled = 0;
    head = tail = 0;
    wanted_track = reply.track = 0;
    applied_track = applied_revision = 0;
    played_cursor = 0;
    played_revision = 0;
    current_anlz_path[0] = 0;
    irq_restore(sr);
    if (active) {
        for (i = 0; i < PLAYED_CAPACITY; i++)
            played_ids[i] = 0;
        enabled = 1;
    }
}

static volatile u32 *played_slot(u32 track)
{
    unsigned first = (track ^ (track >> 12)) & (PLAYED_CAPACITY - 1);
    unsigned index = first;

    do {
        if (!played_ids[index] || played_ids[index] == track)
            return &played_ids[index];
        index = (index + 1) & (PLAYED_CAPACITY - 1);
    } while (index != first);
    return 0;
}

int usbb_shared_was_played(u32 track)
{
    volatile u32 *slot;

    if (!enabled || !track)
        return 0;
    slot = played_slot(track);
    return slot && *slot == track;
}

u32 usbb_shared_played_revision(void)
{
    return enabled ? played_revision : 0;
}

static int enqueue(u32 operation, u32 track, const struct cue *cue)
{
    struct edit *edit;
    unsigned i;
    u32 sr = irq_save();

    if (!enabled || head - tail == EDIT_QUEUE) {
        irq_restore(sr);
        return 0;
    }
    edit = &edits[head % EDIT_QUEUE];
    if (!++serial)
        ++serial;
    edit->serial = serial;
    edit->operation = operation;
    edit->track = track;
    if (cue) {
        edit->cue = *cue;
        edit->before = before;
    }
    for (i = 0; i < 64; i++)
        edit->path[i] = current_anlz_path[i];
    head++;
    irq_restore(sr);
    return 1;
}

int usbb_shared_mark_played(u32 track)
{
    return !enabled || usbb_shared_was_played(track) || enqueue(MARK_PLAYED, track, 0);
}

u8 *shared_media_prepare(u32 *cursor)
{
    unsigned i;
    u32 sr;

    if (!enabled)
        return 0;
    for (i = 0; i < SHARED_MEDIA_BYTES; i++)
        wire.bytes[i] = 0;
    sr = irq_save();
    wire.request.query = requested_track = wanted_track;
    sent_serial = 0;
    if (head != tail) {
        wire.request.edit = edits[tail % EDIT_QUEUE];
        sent_serial = wire.request.edit.serial;
    } else {
        for (i = 0; i < 64; i++)
            wire.request.edit.path[i] = current_anlz_path[i];
    }
    *cursor = played_cursor;
    irq_restore(sr);
    return wire.bytes;
}

void shared_media_received(void)
{
    unsigned i, count = wire.response.count;
    u32 sr;

    if (count > PLAYED_PAGE || wire.response.cues.count > MAX_CUES)
        return;
    sr = irq_save();
    if (count) {
        for (i = 0; i < count; i++) {
            u32 track = wire.response.played[i];
            volatile u32 *slot = played_slot(track);

            if (slot)
                *slot = track;
        }
        played_cursor += count;
        played_revision++;
    }
    if (head != tail && edits[tail % EDIT_QUEUE].serial == sent_serial)
        tail++;
    reply.track = requested_track;
    reply.revision = wire.response.revision;
    reply.list = wire.response.cues;
    irq_restore(sr);
}

static u32 current_track(void)
{
    const volatile u16 *src;
    unsigned i;
    u32 state, row, track;

    current_anlz_path[0] = 0;
    if (!enabled || C850_SOURCE_INDEX != 2 || !C850_IS_USB_MODE ||
        CUE_TRACK != LOADED_TRACK || C850_MEMCUE_COUNT > MAX_CUES)
        return 0;
    state = C850_PLAYER_STATE;
    if (state < C850_STATE_PLAYING || state > C850_STATE_CUED)
        return 0;
    row = c850_db_record_of_track(LOADED_TRACK);
    track = row ? C850_DB_RECORD_ID(row) : 0;
    if (track == 0xFFFFFFFFu)
        return 0;
    if (track) {
        src = (const volatile u16 *)(row + DB_RECORD_ANLZ_PATH);
        for (i = 0; i < 63; i++) {
            current_anlz_path[i] = src[i];
            if (!src[i])
                break;
        }
        current_anlz_path[63] = 0;
    }
    return track;
}

void shared_media_tick(void)
{
    u32 i, j, track = current_track();
    u32 sr = irq_save();
    int changed = 0;

    wanted_track = track;
    if (track != applied_track) {
        applied_track = track;
        applied_revision = 0;
    }
    if (track && reply.track == track && reply.revision && reply.revision != applied_revision) {
        for (i = tail; i != head; i++)
            if (edits[i % EDIT_QUEUE].track == track &&
                edits[i % EDIT_QUEUE].operation != MARK_PLAYED)
                break;
        if (i == head) {
            for (i = 0; i < reply.list.count; i++) {
                const struct cue *cue = &reply.list.cue[i];
                volatile u32 *row = RUNTIME_CUES[i];

                row[0] = cue->flags;
                row[1] = CUE_ORDER;
                row[2] = cue->flags & 1 ? CUE_ORDER : 0;
                row[3] = cue->frame;
                row[4] = cue->end;
                for (j = 0; j < 4; j++)
                    row[5 + j] = cue->position[j];
            }
            for (; i <= MAX_CUES; i++)
                RUNTIME_CUES[i][0] = 0xFFFFFFFFu;
            C850_MEMCUE_COUNT = reply.list.count;
            applied_revision = reply.revision;
            changed = 1;
        }
    }
    irq_restore(sr);
    if (changed)
        C850_FN(0x0C0D5978, void, (void))();
}

static void capture_cues(struct cue_list *list)
{
    unsigned i, j;

    list->count = C850_MEMCUE_COUNT;
    for (i = 0; i < list->count; i++) {
        const volatile u32 *row = RUNTIME_CUES[i];
        struct cue *cue = &list->cue[i];

        cue->flags = row[0];
        cue->frame = row[3];
        cue->end = row[4];
        for (j = 0; j < 4; j++)
            cue->position[j] = row[5 + j];
    }
}

static int same_cue(const struct cue *a, const struct cue *b)
{
    return a->frame == b->frame &&
           ((a->flags ^ b->flags) & 1) == 0 &&
           (!(a->flags & 1) || a->end == b->end);
}

static int found_in(const struct cue_list *list, const struct cue *cue)
{
    unsigned i;

    for (i = 0; i < list->count; i++)
        if (same_cue(&list->cue[i], cue))
            return 1;
    return 0;
}

static void publish_edit(u32 track)
{
    unsigned i, count = 0;

    for (i = 0; i < before.count; i++)
        if (!found_in(&after, &before.cue[i]))
            count++;
    for (i = 0; i < after.count; i++)
        if (!found_in(&before, &after.cue[i]))
            count++;
    if (!count)
        return;
    if (head - tail + count > EDIT_QUEUE) {
        c850_ui_flash("LINK BUSY");
        return;
    }
    for (i = 0; i < before.count; i++)
        if (!found_in(&after, &before.cue[i]) &&
            enqueue(DELETE_CUE, track, &before.cue[i]))
            applied_revision = 0;
    for (i = 0; i < after.count; i++)
        if (!found_in(&before, &after.cue[i]) &&
            enqueue(SAVE_CUE, track, &after.cue[i]))
            applied_revision = 0;
}

static u32 edit_cue(u32 source, u32 mode, u32 (*stock)(u32, u32))
{
    u32 track = source == 2 ? current_track() : 0;
    u32 result;

    if (!track)
        return stock(source, mode);
    /* A stock save can replace/evict several cues; keep room for two full
     * lists so publish_edit can queue the whole difference. */
    if (head - tail > EDIT_QUEUE - 2 * MAX_CUES) {
        c850_ui_flash("LINK BUSY");
        return 0;
    }
    capture_cues(&before);
    bridge_saves_cue = 1;
    result = stock(source, mode);
    bridge_saves_cue = 0;
    if (current_track() == track) {
        capture_cues(&after);
        publish_edit(track);
    }
    return result;
}

u32 usbb_save_cue(u32 source, u32 mode)
{
    return edit_cue(source, mode, C850_FN(0x0C0D2BC8, u32, (u32, u32)));
}

u32 usbb_delete_cue(u32 source, u32 mode)
{
    return edit_cue(source, mode, C850_FN(0x0C0D301C, u32, (u32, u32)));
}

/* Let the stock handlers update their runtime list. The bridge owns
 * these edits when sharing is enabled, so the disk callbacks succeed
 * without writing to a deck's private FAT overlay. */
int usbb_store_memory_cue(u32 ctx, u32 path, u32 record, u32 hot)
{
    if (bridge_saves_cue)
        return 0;
    return C850_FN(0x0C0C1442, int, (u32, u32, u32, u32))(ctx, path, record, hot);
}

int usbb_remove_memory_cue(u32 ctx, u32 path, u32 record)
{
    if (bridge_saves_cue)
        return 0;
    return C850_FN(0x0C0C1D46, int, (u32, u32, u32))(ctx, path, record);
}

int usbb_remove_legacy_cue(u32 ctx, u32 path, u32 record)
{
    if (bridge_saves_cue)
        return 0;
    return C850_FN(0x0C0BD260, int, (u32, u32, u32))(ctx, path, record);
}
