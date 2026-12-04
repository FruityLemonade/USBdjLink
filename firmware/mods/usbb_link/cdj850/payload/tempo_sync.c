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
/* Play passes through the stock player and DSP startup path. Give it one
 * player tick of lead and let the phase loop remove any residual offset. */
#define PLAY_LEAD_MS 10u
#define PLAY_LATE_MS 30

volatile u32 usbb_tempo_state;
volatile s32 usbb_tempo_applied_pitch;
volatile s32 usbb_beat_bend;
volatile u32 usbb_beat_locked;
volatile u32 usbb_sync_master;
volatile u32 usbb_quantized_plays;
volatile u32 usbb_quantized_play_tick_ms;
static u32 reference_at;
static int pickup_side;
static u8 toggle_pending, beat_pending, link_mounted, beat_enabled;
static u8 beat_sample_valid;
static u32 beat_good_samples;
static s32 beat_filtered, nominal_pitch;
static u8 play_queued, play_pulse;
static u16 play_track;
static u32 play_phase, play_expires, play_frame, play_revision;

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

static int can_quantize_play(u32 reference, u32 peer)
{
    return beat_enabled && usbb_tempo_state == TEMPO_FOLLOWING && peer &&
           (reference & (TEMPO_REF_BEAT_CONTROL | TEMPO_REF_ROLE)) ==
               (TEMPO_REF_BEAT_CONTROL | TEMPO_REF_GRANTED) &&
           play_ready() && c850_ui_quantize();
}

static s32 wrap_beat(s32 value, u32 units)
{
    return (s32)((u32)(value + (s32)(units / 2u)) & (units - 1u)) - (s32)(units / 2u);
}

static int queue_play(void)
{
    u32 peer, reference = usbb_tempo_reference(&peer);
    u32 period, phase, delay;

    if (!can_quantize_play(reference, peer))
        return 0;
    period = peer & 0xFFFFu;
    phase = peer >> 16;
    play_phase = (phase & ~(PHASE_BEAT - 1u)) + PHASE_BEAT;
    delay = (play_phase - phase) * period / PHASE_BEAT;
    if (delay < PLAY_LEAD_MS)
        play_phase += PHASE_BEAT;
    play_phase &= PHASE_MASK;
    play_expires = C850_TICK_MS + 2u * period + PHASE_MAX_AGE_MS;
    play_track = USBB_LOADED_TRACK;
    play_frame = C850_PLAY_FRAME;
    play_revision = reference & TEMPO_REF_REVISION;
    play_queued = 1;
    return 1;
}

void usbb_quantized_play_tick(void)
{
    u32 reference, peer;
    s32 until;

    if (play_pulse) {
        C850_K0 &= ~C850_K0_PLAY;
        play_pulse = 0;
    }
    if (!play_queued)
        return;
    reference = usbb_tempo_reference(&peer);
    if (!can_quantize_play(reference, peer) || toggle_pending || beat_pending ||
        (s32)(C850_TICK_MS - play_expires) >= 0 ||
        (reference & TEMPO_REF_REVISION) != play_revision ||
        USBB_LOADED_TRACK != play_track || C850_PLAY_FRAME != play_frame ||
        (C850_K0 & (C850_K0_PLAY | C850_K0_CUE | C850_K0_REV | C850_K0_SEARCH_REV |
                    C850_K0_SEARCH_FWD | C850_K0_TRACK_NEXT | C850_K0_TRACK_PREV)) ||
        (C850_K2 & (C850_K2_CALL_NEXT | C850_K2_CALL_PREV))) {
        play_queued = 0;
        return;
    }
    /* Follow the selected beat as new clock samples arrive. An estimate made
     * at the key press can drift if the master bends or its clock stalls. */
    until = wrap_beat((s32)play_phase - (s32)(peer >> 16), PHASE_MASK + 1u) *
            (s32)(peer & 0xFFFFu) / (s32)PHASE_BEAT;
    if (until > (s32)PLAY_LEAD_MS)
        return;
    play_queued = 0;
    if (until >= -PLAY_LATE_MS) {
        C850_K0 |= C850_K0_PLAY;
        play_pulse = 1;
        usbb_quantized_play_tick_ms = C850_TICK_MS;
        usbb_quantized_plays++;
    }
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
        } else if (beat_enabled && play_ready() && queue_play()) {
            owned[0] |= C850_K0_PLAY;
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

static void release_pitch(const char *message)
{
    play_queued = 0;
    beat_enabled = 0;
    reset_beat_tracking();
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

static void apply_beat_bend(u32 local, u32 peer, s32 limit)
{
    s32 bend = usbb_beat_bend;
    s32 wanted = 0;

    if (beat_enabled && local && peer) {
        s32 delta = (s32)(peer >> 16) - (s32)(local >> 16);
        s32 measurement = wrap_beat(delta * 8, PHASE_BEAT * 8u);
        s32 error, magnitude;

        if (!beat_sample_valid) {
            beat_filtered = measurement;
            beat_sample_valid = 1;
        } else {
            s32 residual = wrap_beat(measurement - beat_filtered, PHASE_BEAT * 8u);
            beat_filtered = wrap_beat(beat_filtered + residual / 8, PHASE_BEAT * 8u);
        }
        error = beat_filtered / 8;
        magnitude = error < 0 ? -error : error;
        if (magnitude > BEAT_DEADBAND)
            wanted = clamp(error * 2, -BEAT_MAX_BEND, BEAT_MAX_BEND);
        /* Around half a beat either direction works. Keep the direction
         * already in use when measurement jitter crosses that boundary. */
        if (magnitude > 440 && bend)
            wanted = bend < 0 ? -BEAT_MAX_BEND : BEAT_MAX_BEND;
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
    if (limit) {
        s32 low = limit == 10000 ? -9999 : -limit;
        bend = clamp(bend, low - nominal_pitch, limit - nominal_pitch);
    }
    usbb_beat_bend = bend;
    usbb_tempo_applied_pitch = nominal_pitch + bend;
}

void usbb_tempo_tick(int mounted, u32 reference, u32 peer_phase)
{
    u32 now = C850_TICK_MS;
    u32 peer_bpm = reference & TEMPO_REF_BPM_MASK;
    u8 state = C850_PLAYER_STATE;
    int toggle = toggle_pending;
    int beat_toggle = beat_pending;
    s32 limit, target;
    u32 base;

    toggle_pending = 0;
    beat_pending = 0;
    link_mounted = mounted && usb_source();
    if (!usb_source() || C850_BPMLOCK_ACTIVE || C850_BPMLOCK_EDIT) {
        usbb_tempo_state = TEMPO_OFF;
        usbb_sync_master = 0;
        play_queued = 0;
        beat_enabled = 0;
        usbb_beat_bend = 0;
        reset_beat_tracking();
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
            beat_enabled = !beat_enabled;
            reset_beat_tracking();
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
        beat_enabled = beat_toggle;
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
    if (!(reference & TEMPO_REF_GRANTED) || !peer_bpm) {
        if (beat_enabled && usbb_tempo_state == TEMPO_FOLLOWING &&
            (reference & (TEMPO_REF_BEAT_CONTROL | TEMPO_REF_GRANTED)) ==
                (TEMPO_REF_BEAT_CONTROL | TEMPO_REF_GRANTED)) {
            /* The bridge still has a master, but its phase may be stale
             * during a read or a jog. Hold pitch until fresh timing returns. */
            reference_at = now;
            reset_beat_tracking();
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

        /* On resume or leaving a loop, reacquire from fresh forward phase. */
        if (beat_enabled && state == C850_STATE_PLAYING && !C850_AUDIO_LOOP_PLAYING)
            local = usbb_beat_clock();
        apply_beat_bend(local, peer_phase, limit);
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
