# SPDX-License-Identifier: GPL-2.0-or-later
"""beat_jump on the CDJ-850 MAIN 1.13: BEAT SELECT + SEARCH << / >> jumps by beats.

One pool-word redirect and one display hook, no cave bytes beyond the hook's
trampoline slot; the code is C in payload/beat_jump.c (shared SDRAM payload,
mods/payloadbuild.py) plus the shared payload/common/c850_ui.c (key filter
chain, display flash).

* beat_jump_keys: pool 0x0C0ED038 (FUN_0C0DD492), read only by the mov.l at
  0x0C0ECEFC in panel_keys_to_internal_words right after K0..K2 are rebuilt:
  the shared key filter chain c850_ui_keys (also hot_cues, quant_loops, ...;
  the second redirect finds the word already there). beat_jump's filter takes
  SEARCH << / >> pressed while BEAT SELECT is held (c850_ui_shift: undoes the
  BEAT SELECT fraction toggle, hides both keys from the stock handlers until
  released), so the stock SEARCH never runs on the combo.
* beat_jump_flash: c850_ui_flash_hook on the tail of display_stage_bpm, the
  1.5 s dot-matrix message (BEAT JUMP +4 / refusals).

The jump runs from the shared state tick (c850_ui_tick, pool 0x0C0EC838,
redirected by bpm_lock and hot_cues too) as a registered tick hook; this mod
redirects that word as well so it works alone.
"""
from sigpatch import Anchor, Mod, PoolRedirect

PAYLOAD_COMMON = ('c850_ui', 'c850_loop_out')

# Tail of display_stage_bpm, as in mods/bpm999/cdj850/patch.py.
BPM_SITE = dict(
    sig=[0xD62E, 0x6260, 0x2228, 0x8902, 0xD62A, 0x6061, 0x8154],
    start=0,
    end=7,
)


def _redirect(what, sig, index, old, routine):
    return PoolRedirect(what=what, target='main', fw_versions=('1.13',),
                        anchor=Anchor(sig=sig, index=index, literal=True),
                        old=old, routine='payload:' + routine)


MODS = {
    # 0x0C0ECEF8: shared key filter chain c850_ui_keys (pool 0x0C0ED038).
    'beat_jump_keys': _redirect(
        'beat jump: BEAT SELECT + SEARCH << / >> (shared key filter)',
        [0xD44E, 0x2AD1, 0xDE4E, 0x4E0B, 0x2401, 0xD94E], 2,
        0x0C0DD492, 'c850_ui_keys'),
    # 0x0C0EC73A: shared state tick c850_ui_tick (pool 0x0C0EC838).
    'beat_jump_tick': _redirect(
        'beat jump: the jump itself runs from the shared state tick',
        [0x4F16, 0x4BF0, 0xD33E, 0x434B, 0xD63E, 0x6060], 2,
        0x0C0EB388, 'c850_ui_tick'),
    'beat_jump_flash': Mod(
        what='beat jump: BEAT JUMP +N / -N and refusals on the dot matrix',
        target='main',
        fw_versions=('1.13',),
        args=[],
        literal=False,
        hook=True,
        after=('bpm_decimals', 'phase_meter'),
        routine='payload:c850_ui_flash_hook',
        **BPM_SITE,
    ),
}
