/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * loop_load_reset: loading a track forgets the previous track's loop (see ../patch.py).
 *
 * player_track_load (0x0C0D7ED6) sets player_state = 2 and ends with a call
 * to player_loop_exit (0x0C0DB2E8) through the pool word 0x0C0D8320. That
 * routine is also RELOOP/EXIT's: it clears "loop active" (0x0CE6D0ED), moves
 * the auto-loop beat count (0x0C1E1088) to 0x0CE6D155 for a later RELOOP and
 * keeps the loop points (0x0CE6D0EC, 0x0CE6D0EE). After a load the new track
 * so inherits the old loop: RELOOP stays lit and replays the old loop, and
 * the BEAT LED of the old length can blink.
 *
 * loop_load_reset_exit runs the stock exit and then clears what a load
 * should not carry over, leaving the state of a fresh boot's first load.
 */
#include "c850.h"

void loop_load_reset_exit(u32 r4, u32 r5, u32 r6, u32 r7)
{
    c850_player_loop_exit(r4, r5, r6, r7);
    C850_CUE_OR_LOOP_EXISTS = 0;
    C850_LOOP_FLAG2 = 0;
    C850_RELOOP_BEATS = 0;
    C850_AUTO_LOOP_BEATS = 0;
}
