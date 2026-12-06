/* SPDX-License-Identifier: GPL-2.0-or-later */
#include "c850_ui.h"
#include "phase_meter.h"
#include "tempo_sync.h"

enum { TEMPO_OFF, TEMPO_ARMED, TEMPO_FOLLOWING, TEMPO_PICKUP };
#define TEMPO_GRACE_MS 1500u
/* Units are hundredths of a percent for pitch and 1/1024 beat for phase.
 * The player samples once per 10 ms. Limit both the correction and its slew. */
#define BEAT_MAX_BEND 400
#define BEAT_BEND_STEP 12
#define BEAT_DEADBAND 40
#define BEAT_LOCK_WINDOW 64
#define BEAT_UNLOCK_WINDOW 96
#define BEAT_LOCK_SAMPLES 30u
#define BEAT_SNAP_TOLERANCE 2
/* A step in the beat error larger than this, on either deck, is a jump: a Hot
 * Cue, a loop wrap or exit, or the offset a scratch or REV left behind. The
 * follower then keeps its tempo in Tempo Sync rather than bending to chase it.
 * The step must persist for several player ticks. */
#define BEAT_JUMP_WINDOW 128
#define BEAT_JUMP_SAMPLES 5u
#define PCM_BEHIND_INDEX C850_U16(0x0C7F6460u)
#define PCM_SEGMENT_SOURCE C850_U32(0x0C7F677Cu)
#define AUDIO_TRACK_FRAMES C850_U32(0x0C7F650Cu)
/* Panel RX type 1, bytes 9–10, unpacked by the stock panel handler. */
#define PANEL_JOG_POSITION C850_U16(0x0CE6C988u)
/* Play passes through the stock player and DSP startup path. Give it one
 * player tick of lead and let the phase loop remove any residual offset. */
#define PLAY_LEAD_MS 10u
#define PLAY_LATE_MS 30

volatile u32 usbb_tempo_state;
volatile s32 usbb_tempo_applied_pitch;
volatile s32 usbb_beat_bend;
volatile u32 usbb_beat_locked;
volatile u32 usbb_beat_snaps;
volatile s32 usbb_beat_snap_blocks;
volatile u32 usbb_sync_master;
volatile u32 usbb_quantized_plays;
volatile u32 usbb_quantized_play_tick_ms;
static u32 reference_at;
static int pickup_side;
static u8 toggle_pending, beat_pending, link_mounted, beat_enabled;
static u8 beat_sample_valid, beat_snap_pending;
/* The beat error before the last gap in samples, in the filter's 1/8 units. */
static u8 beat_anchor_valid, beat_jump_samples, beat_revision;
static s32 beat_anchor;
static u32 beat_good_samples;
static s32 beat_filtered, nominal_pitch;
static u16 last_jog_position;
static u8 play_queued, play_pulse;
static u16 play_track;
static u32 play_phase, play_expires, play_frame, play_revision;
static s32 play_remaining;
volatile u32 usbb_beat_jumps;

/* Phase moved on purpose (snap, queued start, pause, new master). */
static void forget_beat_anchor(void)
{
    beat_anchor_valid = 0;
    beat_jump_samples = 0;
}

unsigned usbb_tempo_requested(void)
{
    return usbb_tempo_state == TEMPO_ARMED || usbb_tempo_state == TEMPO_FOLLOWING;
}

static int usb_source(void)
{
    return C850_SOURCE_INDEX == 2u && C850_IS_USB_MODE == 1u;
}

static int transport_playing(u8 state)
{
    /* A VINYL pause can leave audio state 3, and a finished track can
     * leave player state 3 (audio state 8 at its final frame). */
    return (state == C850_STATE_PLAYING || state == C850_STATE_LOOPING) &&
           C850_AUDIO_STATE == 3;
}

unsigned usbb_tempo_flags(void)
{
    u8 state = C850_PLAYER_STATE;
    unsigned flags = usbb_tempo_requested() ? TEMPO_FLAGS_REQUESTED : 0;

    if (beat_enabled)
        flags |= TEMPO_FLAGS_BEAT_SYNC;
    if (usbb_tempo_state == TEMPO_FOLLOWING)
        flags |= TEMPO_FLAGS_FOLLOWING;
    if (usb_source() && transport_playing(state))
        flags |= TEMPO_FLAGS_PLAYING;
    return flags;
}

static int owns_pitch(void)
{
    u32 state = usbb_tempo_state;

    return (state == TEMPO_FOLLOWING || state == TEMPO_PICKUP) &&
           usb_source() && !C850_BPMLOCK_ACTIVE && !C850_BPMLOCK_EDIT;
}

/* Command 9 from player_keys_latch_prev goes through this provider. The
 * stock speed calculation still handles jog, key lock, scratch, and ramps. */
s32 usbb_tempo_pitch(u32 command, u32 a, u32 b)
{
    if (command == 9u && owns_pitch())
        return usbb_tempo_applied_pitch;
    return (s32)c850_bpm_lock_cmd(command, a, b);
}

u32 usbb_playing_bpm100(u32 base)
{
    s32 speed = 10000 + c850_effective_pitch();
    u32 bpm = speed > 0 ? (base * (u32)speed + 5000u) / 10000u : 0;
    return bpm > 65535u ? 65535u : bpm;
}

static int play_ready(void)
{
    u8 state = C850_PLAYER_STATE;
    u8 audio = C850_AUDIO_STATE;

    /* A VINYL pause leaves the DSP task in its play state. A cued deck
     * must have finished its stock audio prefill before it accepts Play. */
    return link_mounted && usb_source() && C850_UI_LOCK == 0 && !C850_JOG_TOUCHED &&
           (state == C850_STATE_PAUSED_CDJ ||
            (state == C850_STATE_CUED && (audio == 5 || audio == 6)));
}

static int quantized_play_ready(void)
{
    return beat_enabled && usbb_tempo_state == TEMPO_FOLLOWING &&
           !C850_BPMLOCK_ACTIVE && !C850_BPMLOCK_EDIT && play_ready() && c850_ui_quantize();
}

static int play_clock_valid(u32 reference, u32 peer)
{
    return peer && (reference & (TEMPO_REF_BEAT_CONTROL | TEMPO_REF_ROLE)) ==
                       (TEMPO_REF_BEAT_CONTROL | TEMPO_REF_GRANTED);
}

static s32 wrap_phase(s32 value, u32 units)
{
    return (s32)((u32)(value + (s32)(units / 2u)) & (units - 1u)) - (s32)(units / 2u);
}

static int queue_play(void)
{
    u32 peer, reference = usbb_tempo_reference(&peer);
    u32 period, local;

    if (!quantized_play_ready() || !play_clock_valid(reference, peer))
        return 0;
    local = usbb_grid_clock();
    if (!local)
        return 0;
    period = peer & 0xFFFFu;
    play_phase = peer >> 16;
    play_remaining = (s32)(((local >> 16) - play_phase) & (PHASE_BEAT - 1u));
    if ((u32)play_remaining * period / PHASE_BEAT < PLAY_LEAD_MS)
        play_remaining += PHASE_BEAT;
    play_expires = C850_TICK_MS + 2u * period + PHASE_MAX_AGE_MS;
    play_track = USBB_LOADED_TRACK;
    play_frame = C850_PLAY_FRAME;
    play_revision = reference & TEMPO_REF_REVISION;
    play_queued = 1;
    return 1;
}

static void start_queued_play(int quantized)
{
    play_queued = 0;
    C850_K0 |= C850_K0_PLAY;
    play_pulse = 1;
    beat_snap_pending = 0;
    forget_beat_anchor();
    if (quantized) {
        usbb_quantized_play_tick_ms = C850_TICK_MS;
        usbb_quantized_plays++;
    }
}

void usbb_quantized_play_tick(int source_ready)
{
    u32 reference, peer, phase;
    s32 until;

    if (play_pulse) {
        C850_K0 &= ~C850_K0_PLAY;
        play_pulse = 0;
    }
    if (!play_queued)
        return;
    if (!source_ready || !quantized_play_ready() || toggle_pending || beat_pending ||
        USBB_LOADED_TRACK != play_track || C850_PLAY_FRAME != play_frame ||
        (C850_K0 & (C850_K0_PLAY | C850_K0_CUE | C850_K0_REV | C850_K0_SEARCH_REV |
                    C850_K0_SEARCH_FWD | C850_K0_TRACK_NEXT | C850_K0_TRACK_PREV)) ||
        (C850_K2 & (C850_K2_CALL_NEXT | C850_K2_CALL_PREV))) {
        play_queued = 0;
        return;
    }
    reference = usbb_tempo_reference(&peer);
    if (!play_clock_valid(reference, peer) ||
        (reference & TEMPO_REF_REVISION) != play_revision ||
        (s32)(C850_TICK_MS - play_expires) >= 0) {
        /* The original press still applies to this cue. Play it immediately
         * when its scheduled beat can no longer be trusted. */
        start_queued_play(0);
        return;
    }
    /* Track forward progress on the master's bar clock, even across a
     * wrap, while scheduling the start within a single beat. */
    phase = peer >> 16;
    play_remaining -= wrap_phase((s32)phase - (s32)play_phase, PHASE_BAR);
    play_phase = phase;
    until = play_remaining * (s32)(peer & 0xFFFFu) / (s32)PHASE_BEAT;
    if (until <= (s32)PLAY_LEAD_MS)
        start_queued_play(until >= -PLAY_LATE_MS);
}

static void sync_keys(const u16 *keys, const u16 *pressed, u16 *owned)
{
    if (!link_mounted)
        return;
    if (c850_ui_shift_k1(keys, pressed, owned, C850_K1_TEMPO))
        toggle_pending = 1;
    else if (c850_ui_shift_k1(keys, pressed, owned, C850_K1_INFO))
        beat_pending = 1;
    if ((pressed[0] & C850_K0_PLAY) && !(owned[0] & C850_K0_PLAY)) {
        play_pulse = 0;
        if (play_queued) {
            play_queued = 0;
            owned[0] |= C850_K0_PLAY;
        } else if (beat_enabled && play_ready()) {
            if (queue_play())
                owned[0] |= C850_K0_PLAY;
            else
                beat_snap_pending = 1;
        }
    }
}
C850_UI_KEY_FILTER(sync_keys);

static void reset_beat_tracking(void)
{
    beat_sample_valid = 0;
    beat_good_samples = 0;
    usbb_beat_locked = 0;
}

static void set_beat_sync(int enabled)
{
    beat_enabled = enabled;
    beat_snap_pending = enabled;
    play_queued = 0;
    reset_beat_tracking();
    forget_beat_anchor();
}

static void release_pitch(const char *message)
{
    set_beat_sync(0);
    usbb_beat_bend = 0;
    if (usbb_tempo_state == TEMPO_FOLLOWING && C850_PITCH != usbb_tempo_applied_pitch) {
        pickup_side = C850_PITCH < usbb_tempo_applied_pitch ? -1 : 1;
        usbb_tempo_state = TEMPO_PICKUP;
        c850_ui_flash("MATCH FADER");
    } else {
        usbb_tempo_state = TEMPO_OFF;
        c850_ui_flash(message);
    }
}

static s32 pitch_limit(void)
{
    static const s32 ranges[] = {0, 600, 1000, 1600, 10000};
    u32 range = C850_TEMPO_RANGE;

    return range < 5u ? ranges[range] : 0;
}

static s32 clamp(s32 value, s32 low, s32 high)
{
    if (value < low)
        return low;
    if (value > high)
        return high;
    return value;
}

static int snap_ready(void)
{
    u32 ptr = C850_PCM_READ_PTR;

    return C850_AUDIO_STATE == 3 && !C850_AUDIO_REVERSE && !C850_SPEED_SUBSTATE &&
           !C850_AUDIO_LOOP_PLAYING && PCM_SEGMENT_SOURCE == 0xFFFFFFFFu &&
           ptr >= C850_PCM_RING_BASE &&
           ptr < C850_PCM_RING_BASE + C850_PCM_RING_SLOTS * C850_PCM_SECTOR_BYTES &&
           (ptr - C850_PCM_RING_BASE) % C850_PCM_BLOCK_BYTES == 0;
}

static int snap_to_peer(u32 peer)
{
    u32 sr, position;
    s32 delta, frame_delta, target;
    int moved = 0;

    sr = c850_irq_save();
    if (!snap_ready()) {
        c850_irq_restore(sr);
        return 0;
    }
    position = c850_read_pos();
    c850_irq_restore(sr);

    if (!usbb_grid_snap_delta(position, (peer >> 16) & (PHASE_BEAT - 1u), &delta))
        return 0;
    if (delta >= -BEAT_SNAP_TOLERANCE && delta <= BEAT_SNAP_TOLERANCE)
        return 1;

    /* Rebase the correction on the live read pointer. The feeder can
     * advance while the grid is searched, so move both ring fields together. */
    sr = c850_irq_save();
    if (snap_ready()) {
        position = c850_read_pos();
        target = (s32)position + delta;
        if (target >= 0 && (u32)target / C850_BLOCKS_PER_FRAME < AUDIO_TRACK_FRAMES) {
            u32 behind = (C850_RING_READ_INDEX + C850_PCM_RING_SLOTS - PCM_BEHIND_INDEX) %
                         C850_PCM_RING_SLOTS;
            frame_delta = target / (s32)C850_BLOCKS_PER_FRAME -
                          (s32)(position / C850_BLOCKS_PER_FRAME);
            if (frame_delta >= -(s32)behind)
                moved = c850_ring_jump((u32)target);
        }
    }
    c850_irq_restore(sr);
    if (moved) {
        usbb_beat_snap_blocks = delta;
        usbb_beat_snaps++;
    }
    return moved;
}

/* Returns 1 when the beat error stepped by more than BEAT_JUMP_WINDOW. */
static int apply_beat_bend(u32 local, u32 peer, s32 limit)
{
    s32 bend = usbb_beat_bend;
    s32 wanted = 0;
    s32 low = limit == 10000 ? -9999 : -limit;

    if (beat_enabled && local && peer) {
        s32 delta = (s32)(peer >> 16) - (s32)(local >> 16);
        s32 measurement = wrap_phase(delta * 8, PHASE_BEAT * 8u);
        s32 error, magnitude, step = 0;
        int compare = beat_sample_valid || beat_anchor_valid;

        if (compare)
            step = wrap_phase(measurement - (beat_sample_valid ? beat_filtered : beat_anchor),
                              PHASE_BEAT * 8u);
        if (compare && (step > BEAT_JUMP_WINDOW * 8 || step < -BEAT_JUMP_WINDOW * 8)) {
            /* Hold the correction until the step proves persistent. */
            if (++beat_jump_samples >= BEAT_JUMP_SAMPLES)
                return 1;
            return 0;
        }
        beat_jump_samples = 0;
        if (!beat_sample_valid) {
            beat_filtered = measurement;
            beat_sample_valid = 1;
        } else {
            beat_filtered = wrap_phase(beat_filtered + step / 8, PHASE_BEAT * 8u);
        }
        beat_anchor = beat_filtered;
        beat_anchor_valid = 1;
        error = beat_filtered / 8;
        magnitude = error < 0 ? -error : error;
        if (magnitude > BEAT_DEADBAND)
            wanted = clamp(error * 2, -BEAT_MAX_BEND, BEAT_MAX_BEND);
        if (magnitude <= BEAT_LOCK_WINDOW) {
            if (beat_good_samples < BEAT_LOCK_SAMPLES)
                beat_good_samples++;
            if (beat_good_samples == BEAT_LOCK_SAMPLES)
                usbb_beat_locked = 1;
        } else {
            beat_good_samples = 0;
            if (magnitude >= BEAT_UNLOCK_WINDOW)
                usbb_beat_locked = 0;
        }
    } else {
        reset_beat_tracking();
    }

    bend += clamp(wanted - bend, -BEAT_BEND_STEP, BEAT_BEND_STEP);
    if (limit)
        bend = clamp(bend, low - nominal_pitch, limit - nominal_pitch);
    usbb_beat_bend = bend;
    usbb_tempo_applied_pitch = nominal_pitch + bend;
    return 0;
}

/* Keep following the master's tempo without the phase correction. */
static void leave_beat_sync(void)
{
    set_beat_sync(0);
    usbb_beat_bend = 0;
    usbb_tempo_applied_pitch = nominal_pitch;
    c850_ui_flash("TEMPO SYNC ON");
}

void usbb_tempo_tick(int mounted, u32 reference, u32 peer_phase)
{
    u32 now = C850_TICK_MS;
    u32 peer_bpm = reference & TEMPO_REF_BPM_MASK;
    u8 state = C850_PLAYER_STATE;
    u16 jog_position = PANEL_JOG_POSITION;
    int jog_moved = jog_position != last_jog_position;
    int toggle = toggle_pending;
    int beat_toggle = beat_pending;
    s32 limit, target;
    u32 base;

    toggle_pending = 0;
    beat_pending = 0;
    last_jog_position = jog_position;
    link_mounted = mounted && usb_source();
    if (!usb_source() || C850_BPMLOCK_ACTIVE || C850_BPMLOCK_EDIT) {
        usbb_tempo_state = TEMPO_OFF;
        usbb_sync_master = 0;
        set_beat_sync(0);
        usbb_beat_bend = 0;
        if (toggle || beat_toggle)
            c850_ui_flash("BPM LOCK ACTIVE");
        return;
    }
    if (usbb_tempo_state == TEMPO_PICKUP &&
        (pickup_side < 0 ? C850_PITCH >= usbb_tempo_applied_pitch :
                           C850_PITCH <= usbb_tempo_applied_pitch)) {
        usbb_tempo_state = TEMPO_OFF;
        c850_ui_flash("FADER ACTIVE");
    }
    if (transport_playing(state) &&
        (reference & (TEMPO_REF_BEAT_CONTROL | TEMPO_REF_ROLE)) ==
            (TEMPO_REF_BEAT_CONTROL | TEMPO_REF_MASTER)) {
        if (!usbb_sync_master) {
            usbb_sync_master = 1;
            if (usbb_tempo_requested())
                release_pitch("SYNC MASTER");
        }
        if (toggle || beat_toggle)
            c850_ui_flash("SYNC MASTER");
        return;
    }
    usbb_sync_master = 0;
    if (toggle || beat_toggle) {
        if (toggle && usbb_tempo_requested()) {
            release_pitch("SYNC OFF");
            return;
        }
        if (usbb_tempo_requested()) {
            set_beat_sync(!beat_enabled);
            c850_ui_flash(beat_enabled ? "BEAT ALIGN" : "TEMPO SYNC ON");
            return;
        }
        if (usbb_tempo_state == TEMPO_PICKUP) {
            c850_ui_flash("MATCH FADER");
            return;
        }
        if (!link_mounted || !(reference & TEMPO_REF_SUPPORTED)) {
            c850_ui_flash("SYNC NEEDS LINK");
            return;
        }
        if (state < 3u || state > 6u || !usbb_grid_bpm100()) {
            c850_ui_flash("NO BEAT GRID");
            return;
        }
        set_beat_sync(beat_toggle);
        usbb_tempo_state = TEMPO_ARMED;
        reference_at = now;
        c850_ui_flash("SYNC WAIT");
    }
    if (!usbb_tempo_requested())
        return;
    if (!link_mounted || state < 3u || state > 6u) {
        release_pitch("SYNC OFF");
        return;
    }
    if (reference & TEMPO_REF_BUSY) {
        release_pitch("PEER SYNC ON");
        return;
    }
    if (beat_enabled && usbb_tempo_state == TEMPO_FOLLOWING && jog_moved &&
        transport_playing(state) && !C850_JOG_TOUCHED && !C850_AUDIO_REVERSE) {
        /* Let the stock jog bend set the new phase while retaining live BPM sync. */
        leave_beat_sync();
    }
    if ((state != C850_STATE_PLAYING && state != C850_STATE_LOOPING) ||
        !(reference & TEMPO_REF_REVISION) != !beat_revision) {
        /* A pause, cue or new master starts a new phase relation. */
        beat_revision = (reference & TEMPO_REF_REVISION) != 0;
        forget_beat_anchor();
        reset_beat_tracking();
    }
    if (!(reference & TEMPO_REF_GRANTED) || !peer_bpm) {
        if (usbb_tempo_state == TEMPO_FOLLOWING &&
            (reference & (TEMPO_REF_BEAT_CONTROL | TEMPO_REF_GRANTED)) ==
                (TEMPO_REF_BEAT_CONTROL | TEMPO_REF_GRANTED)) {
            /* The bridge still names a master but its phase sample is stale,
             * as at the end of its track before its transport stops. Keep the
             * last tempo in either sync mode, slewing off any phase correction,
             * so this deck is still following when the bridge promotes it. */
            reference_at = now;
            apply_beat_bend(0, 0, pitch_limit());
        } else if (now - reference_at >= TEMPO_GRACE_MS)
            release_pitch("NO PLAYING PEER");
        else if (beat_enabled && (reference & TEMPO_REF_BEAT_CONTROL))
            reset_beat_tracking();
        else if (usbb_tempo_state == TEMPO_FOLLOWING && (beat_enabled || usbb_beat_bend))
            apply_beat_bend(0, 0, pitch_limit());
        return;
    }
    base = usbb_grid_bpm100();
    if (!base) {
        if (now - reference_at >= TEMPO_GRACE_MS)
            release_pitch("NO BEAT GRID");
        else if (usbb_tempo_state == TEMPO_FOLLOWING && (beat_enabled || usbb_beat_bend))
            apply_beat_bend(0, 0, pitch_limit());
        return;
    }
    limit = pitch_limit();
    /* Peer tempo is BPM x 25 and the local grid gives BPM x 100. */
    target = (s32)((peer_bpm * 40000u + base / 2u) / base) - 10000;
    if (!limit || target <= -10000 || target < -limit || target > limit) {
        release_pitch("OUT OF RANGE");
        return;
    }
    reference_at = now;
    if (usbb_tempo_state == TEMPO_ARMED)
        c850_ui_flash(beat_enabled ? "BEAT ALIGN" : "TEMPO SYNC ON");
    nominal_pitch = target;
    if (beat_enabled || usbb_beat_bend) {
        u32 local = 0;

        if (beat_enabled && !jog_moved && state == C850_STATE_PLAYING && !C850_AUDIO_LOOP_PLAYING)
            local = usbb_beat_clock();
        if (beat_snap_pending && local && peer_phase) {
            if (snap_to_peer(peer_phase)) {
                beat_snap_pending = 0;
                forget_beat_anchor();
            }
            /* Wait for the next sample after a jump, or try again when the
             * destination is buffered. Keep matching the master's tempo. */
            local = 0;
        }
        if (apply_beat_bend(local, peer_phase, limit)) {
            usbb_beat_jumps++;
            leave_beat_sync();
        }
    } else {
        usbb_tempo_applied_pitch = target;
    }
    usbb_tempo_state = TEMPO_FOLLOWING;
}

const char *usbb_tempo_status(void)
{
    if (usbb_sync_master)
        return "SYNC MASTER";
    switch (usbb_tempo_state) {
    case TEMPO_ARMED: return "SYNC WAIT";
    case TEMPO_FOLLOWING:
        if (!beat_enabled)
            return "TEMPO SYNC";
        if (usbb_beat_locked)
            return "BEAT SYNC";
        return beat_sample_valid ? "BEAT ALIGN" : "BEAT WAIT";
    case TEMPO_PICKUP: return "MATCH FADER";
    default: return 0;
    }
}

void usbb_tempo_display(u32 *regs, u32 *sp)
{
    s32 pitch;
    u32 base, bpm;
    u8 sign;

    (void)regs;
    (void)sp;
    if (!owns_pitch())
        return;
    base = usbb_grid_bpm100();
    if (base && C850_BPM_STAGING != 0xFFFFu) {
        bpm = (usbb_playing_bpm100(base) + 50u) / 100u;
        C850_BPM_STAGING = bpm < 1000u ? (u16)bpm : 999u;
    }
    pitch = usbb_tempo_applied_pitch;
    sign = pitch > 0 ? 3u : pitch < 0 ? 2u : 0u;
    C850_STAGING_S18 = (C850_STAGING_S18 & ~3u) | sign;
    if (pitch < 0)
        pitch = -pitch;
    C850_PITCH_STAGING = (u16)(C850_PITCH_WIDE ? pitch / 10 : pitch);
}
