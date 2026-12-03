# SPDX-License-Identifier: GPL-2.0-or-later
"""loop_load_reset on the CDJ-850 MAIN 1.13: a loaded track does not inherit the old loop.

Stock bug (#55, also on an unmodified deck): set a loop, pause, load another
track. RELOOP stays lit and replays the old loop on the new track, and the BEAT
LED of the old loop length can keep blinking.

player_track_load (0x0C0D7ED6) sets player_state = 2 (loading) and ends with
player_loop_exit (0x0C0DB2E8), RELOOP/EXIT's routine, which keeps the loop
points for a later RELOOP. One pool-word redirect, no hook, no cave bytes:

* loop_load_reset: pool 0x0C0D8320 (player_loop_exit), read only by the mov.l
  at 0x0C0D829A, the last call of player_track_load. The payload's
  loop_load_reset_exit calls player_loop_exit and then clears 0x0CE6D0EC
  (cue/loop point exists), 0x0CE6D0EE (loop flag 2), 0x0CE6D155 (the beat count
  RELOOP restores) and 0x0C1E1088 (auto-loop beats), as after the first load.

The pool word and its reader are outside the boot-critical closure
(mods/bootcrit.py; tests/test_cdj850_loop_load_reset.py).
"""
from sigpatch import Anchor, PoolRedirect

MODS = {
    # 0x0C0D8292: mov #0,r13; mov.l @(..),r14; mov.l @(..),r6; mov.b r13,@r14;
    # mov.l @(0x0C0D8320),r3; jsr @r3; mov.b r13,@r6; add #24,r15; movmu.l @r15+,r13; rts/n
    'loop_load_reset': PoolRedirect(
        what='loop load reset: loading a track clears the previous loop (RELOOP, BEAT LED)',
        target='main',
        fw_versions=('1.13',),
        anchor=Anchor(sig=[0xED00, 0xDE20, 0xD621, 0x2ED0, 0xD321, 0x430B, 0x26D0, 0x7F18, 0x4DF4, 0x006B],
                      index=4, literal=True),
        old=0x0C0DB2E8,
        routine='payload:loop_load_reset_exit',
    ),
}
