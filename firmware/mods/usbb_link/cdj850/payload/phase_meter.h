/* SPDX-License-Identifier: GPL-2.0-or-later */
#ifndef USBB_PHASE_METER_H
#define USBB_PHASE_METER_H

#include "c850.h"

#define PHASE_BEAT   1024u
#define PHASE_BAR    (4u * PHASE_BEAT)
#define PHASE_MASK   (PHASE_BAR - 1u)
#define PHASE_MAX_AGE_MS 160u

/* Beat period in wall milliseconds in the low word. Zero means unavailable.
 * The high word is the fraction of a four-beat bar in 1/1024 beats. */
u32 usbb_phase_sample(u32 *bpm100);
u32 usbb_beat_clock(void);
u32 usbb_grid_clock(void);
u32 usbb_grid_bpm100(void);
int usbb_grid_snap_delta(u32 pos, u32 phase, s32 *delta);
u32 usbb_phase_peer(void);

#endif
