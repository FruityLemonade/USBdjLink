# SPDX-License-Identifier: GPL-2.0-or-later
"""Played markers and BPM / key order of every USB track list (TRACK,
playlists, an album's tracks, ...) for the CDJ-350 USB browser on MAIN 1.14.

Code is C in payload/browse.c (and payload/results_hook.s) plus the shared
payload/common/c350_ui.c (the SORT item in UTILITY); every patch but
browse_sort_results is a pool-word redirect. docs/cdj350.md, "Browse".

* browse_played: pool 0x0C0AE44C (keys_tick_1ms 0x0C0C6EBC, read at 0x0C0AE422
  in the 1 ms tick): counts the loaded USB track's play time.
* browse_rows: pool 0x0C02CE98 (the reply item adder 0x0C02B900, read at
  0x0C02CDF2 for the browse reply loop): '*' before a title played > 20 s.
* browse_mount / browse_unmount: pools 0x0C053D94 (load sort menu 0x0C06CC04
  after export.pdb opens) and 0x0C0542E4 (DB unmount 0x0C04CA9C): reset and
  drop the played table.
* browse_sort_cache: pool 0x0C04F478 (menu cache 0x0C0B083C): the order goes
  into argument word 7 of every USB request's cache key.
* browse_sort_results: a hook at 0x0C0AFB5A in finish_results 0x0C0AFA30:
  a USB list whose rows are all tracks gets its index reordered by the rows'
  BPM or key ID from one pass over a content cursor.
* browse_utility_scroll / _select / _draw: the shared UTILITY list (as
  quant_loops'), item SORT DEFAULT / BPM / KEY, saved in the mod flags.
"""
from sigpatch import Anchor, Mod, PoolRedirect

PAYLOAD_COMMON = ('c350_ui',)


def _redirect(what, sig, index, old, routine):
    return PoolRedirect(what=what, target='main', fw_versions=('1.14',),
                        anchor=Anchor(sig=sig, index=index, literal=True),
                        old=old, routine='payload:' + routine)


MODS = {
    'browse_played': _redirect(
        'Measure playback time for rekordbox USB tracks',
        [0x440B, 0x2212, 0xD50A, 0x454B], 2, 0x0C0C6EBC, 'browse_tick'),
    'browse_rows': _redirect(
        'Prefix played track titles in USB browse replies',
        [0x6493, 0xED00, 0xDB29, 0x4B0B], 2, 0x0C02B900, 'browse_add_item'),
    'browse_mount': _redirect(
        'Reset played markers for each mounted rekordbox export',
        [0x420B, 0x66A3, 0xD239, 0x420B, 0x64A3, 0xE501], 2, 0x0C06CC04, 'browse_mount_export'),
    'browse_unmount': _redirect(
        'Drop played markers when the USB database closes',
        [0x65C3, 0x64D3, 0xD692, 0x460B, 0x6583], 2, 0x0C04CA9C, 'browse_unmount_export'),
    'browse_sort_cache': _redirect(
        'Key the USB menu cache by sort order',
        [0x55D5, 0x7714, 0xD210, 0x420B], 2, 0x0C0B083C, 'browse_track_cache'),
    # finish_results (0x0C0AFA30) is called with bsr: hook its success path
    # after the index is built and before the rows are numbered from it.
    # The span is the tick call and the elapsed-time store; r12 holds the
    # results (results_hook.s passes it on).
    'browse_sort_results': Mod(
        what='Order USB track lists by BPM or key in finish_results',
        target='main', fw_versions=('1.14',), args=[], literal=False,
        hook=True, routine='payload:browse_results_hook',
        sig=[0x88FE, 0x8937, 0xD25D, 0x424B, 0x56CE, 0x3068, 0x1C0E, 0x54CC, 0x2448],
        start=2, end=8,
    ),
    # The UTILITY words of quant_loops (mods/quant_loops/cdj350/patch.py), same routines.
    'browse_utility_scroll': _redirect(
        'Browse: UTILITY list continues after Ver (shared c350_ui items)',
        [0x8802, 0x8B07, 0x34F1, 0x4018, 0x35F1, 0x401C, 0xD34B, 0x434B], 6,
        0x0C0D641A, 'c350_ui_utility_scroll'),
    'browse_utility_select': _redirect(
        'Browse: SORT DEFAULT / BPM / KEY in UTILITY (shared c350_ui items)',
        [0x8802, 0x8B07, 0xD645, 0x3561, 0x8000, 0xD345, 0x430B, 0xE403], 5,
        0x0C0D6374, 'c350_ui_utility_select'),
    'browse_utility_draw': _redirect(
        'Browse: UTILITY rows of the mod items (shared c350_ui items)',
        [0xD230, 0x3021, 0x8000, 0x8802, 0x8B02, 0xD32E, 0x432B, 0x4F26], 5,
        0x0C063C88, 'c350_ui_utility_draw'),
}
