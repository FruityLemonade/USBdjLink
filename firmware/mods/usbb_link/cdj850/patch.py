# SPDX-License-Identifier: GPL-2.0-or-later
"""CDJ-850 MAIN 1.13: USB+PC selects an export served by USBdjLink.

The deck switches its USB controller to the B port and displays the computer's
drives. The selected export mounts as C for the stock USB browser.
"""
from sigpatch import Anchor, Mod, PoolRedirect

PAYLOAD_COMMON = ('c850_ui',)

BPM_SITE = dict(
    sig=[0xD62E, 0x6260, 0x2228, 0x8902, 0xD62A, 0x6061, 0x8154],
    start=0, end=7, args=[], literal=False, hook=True,
)

MODS = {
    'usbb_link': PoolRedirect(
        what='USBdjLink: fetch the drive list and mount the selected export from the MSC poll task',
        target='main',
        fw_versions=('1.13',),
        # The MSC poll task 0x0C01D70A: the LUN getter 0x0C01C634 through pool
        # 0x0C01D76C (index 2), read nowhere else; called once a pass.
        anchor=Anchor(sig=[0x7FF4, 0xDB16, 0xDC17, 0xDA17, 0x0D00, 0x03E8, 0xE900, 0xE801,
                           0x4B0B, 0x64D3, 0x4C0B],
                      index=2, literal=True),
        old=0x0C01C634,
        routine='payload:usbb_link_poll',
    ),
    'usbb_link_irq': PoolRedirect(
        what='USBdjLink: the link interface, its EP0 requests and its two bulk pipes',
        target='main',
        fw_versions=('1.13',),
        # 0x0C10B222 loads the USB function handler from 0x0C10B3A8.
        anchor=Anchor(sig=[0xD664, 0x6062, 0x8801, 0x8B02, 0xD263, 0x422B, 0x0009,
                           0x8802, 0x8901, 0x8803, 0x8B02, 0xD261, 0x422B, 0x0009,
                           0x006B, 0xD65D, 0x6062, 0x8801, 0x8B02, 0xD25E, 0x422B, 0xE407],
                      index=11, literal=True),
        old=0x0C10D298,
        routine='payload:usbb_link_irq',
    ),
    'usbb_link_source': PoolRedirect(
        what='USBdjLink: keep USB-B connected when the USB source is entered',
        target='main',
        fw_versions=('1.13',),
        # player_enter_usb_source 0x0C0EEFB0 calls 0x0C10B432 (message 29 to the
        # USB task, which in function mode soft-disconnects USB-B through
        # 0x0C0D1A90) through pool 0x0C0EF1F4, read nowhere else.
        anchor=Anchor(sig=[0x4F22, 0xD190, 0x414B, 0xE400, 0xD18F, 0x2140, 0xD58F, 0x450B,
                           0xE400, 0xE700],
                      index=1, literal=True),
        old=0x0C10B432,
        routine='payload:usbb_link_enter_source',
    ),
    'usbb_link_keys': PoolRedirect(
        what='USBdjLink: recognize USB+PC and handle the drive list controls',
        target='main',
        fw_versions=('1.13',),
        anchor=Anchor(sig=[0x4F16, 0x4BF0, 0xD33E, 0x434B, 0xD63E, 0x6060],
                      index=2, literal=True),
        old=0x0C0EB388,
        routine='payload:c850_ui_tick',
    ),
    'usbb_link_display': PoolRedirect(
        what='USBdjLink: show drive names and selection on the browse display',
        target='main',
        fw_versions=('1.13',),
        # Text rows are serialized through pool 0x0C064DBC, after the header.
        anchor=Anchor(sig=[0x2622, 0xD33F, 0x434B, 0xD33F, 0x434B, 0xD13F, 0x5011, 0x8801],
                      index=3, literal=True),
        old=0x0C066046,
        routine='payload:usbb_link_display',
    ),
    'usbb_phase_display': Mod(
        what='USBdjLink: use the bottom matrix row for the local beat grid on INFO Page 2',
        target='main', fw_versions=('1.13',),
        after=('bpm999', 'bpm_decimals', 'bpm_lock_display', 'info_order', 'waveform',
               'bpm_lock_flash', 'hot_cues_flash', 'quant_loops_flash', 'usbb_tempo_flash'),
        routine='payload:usbb_phase_display',
        **BPM_SITE,
    ),
    'usbb_phase_tx': PoolRedirect(
        what='USBdjLink: draw the local and peer grids on the overview and red strip',
        target='main', fw_versions=('1.13',),
        # The saved-cue serializer is the last before the frame count is
        # published. Share its service-gated redirect with Waveform.
        anchor=Anchor(sig=[0xD23A, 0x6122, 0xD43A, 0xD63A, 0x2410,
                           0xD33A, 0x430B, 0x2610, 0xD33A, 0x434B],
                      index=8, literal=True),
        old=0x0C0664A8, routine='payload:c850_ui_tx_saved_cues',
    ),
    'usbb_tempo_keys': PoolRedirect(
        what='USBdjLink: register BEAT SELECT + TEMPO with the shared key filter',
        target='main', fw_versions=('1.13',),
        anchor=Anchor(sig=[0xD44E, 0x2AD1, 0xDE4E, 0x4E0B, 0x2401, 0xD94E],
                      index=2, literal=True),
        old=0x0C0DD492, routine='payload:c850_ui_keys',
    ),
    'usbb_tempo_pitch': PoolRedirect(
        what='USBdjLink: supply the linked pitch to the stock playback speed calculation',
        target='main', fw_versions=('1.13',),
        # player_keys_latch_prev calls command 9 through pool 0x0C0E4CF4.
        anchor=Anchor(sig=[0xE600, 0xE409, 0xD27F, 0x420B, 0x6563, 0xD47F, 0x2401],
                      index=2, literal=True),
        old=0x0C0D1F14, routine='payload:usbb_tempo_pitch',
    ),
    'usbb_tempo_display': Mod(
        what='USBdjLink: show the applied sync BPM and pitch in the numeric display',
        target='main', fw_versions=('1.13',),
        after=('bpm999', 'bpm_lock_display'),
        routine='payload:usbb_tempo_display',
        **BPM_SITE,
    ),
    'usbb_tempo_flash': Mod(
        what='USBdjLink: show Tempo Sync and fader pickup messages',
        target='main', fw_versions=('1.13',),
        after=('usbb_tempo_display', 'bpm_decimals'),
        routine='payload:c850_ui_flash_hook',
        **BPM_SITE,
    ),
    'usbb_save_cue': PoolRedirect(
        what='USBdjLink: publish saved memory cues and loops to the selected export',
        target='main', fw_versions=('1.13',),
        anchor=Anchor(sig=[0x6060, 0x8801, 0x891A, 0xD358, 0x430B, 0xE502, 0xA01C],
                      index=3, literal=True),
        old=0x0C0D2BC8, routine='payload:usbb_save_cue',
    ),
    'usbb_delete_cue': PoolRedirect(
        what='USBdjLink: publish deleted memory cues and loops',
        target='main', fw_versions=('1.13',),
        anchor=Anchor(sig=[0x2510, 0x8801, 0x8904, 0xD339, 0x430B, 0xE502, 0xA00B],
                      index=3, literal=True),
        old=0x0C0D301C, routine='payload:usbb_delete_cue',
    ),
    'usbb_store_memory_cue': PoolRedirect(
        what='USBdjLink: route shared memory cue saves around ANLZ storage',
        target='main', fw_versions=('1.13',),
        anchor=Anchor(sig=[0x6412, 0x7504, 0xD243, 0x420B, 0xE700, 0x2008],
                      index=2, literal=True),
        old=0x0C0C1442, routine='payload:usbb_store_memory_cue',
    ),
    'usbb_remove_memory_cue': PoolRedirect(
        what='USBdjLink: route shared memory cue deletions around ANLZ storage',
        target='main', fw_versions=('1.13',),
        anchor=Anchor(sig=[0xD17C, 0x6543, 0x36F1, 0x6011, 0xD27B, 0x420B, 0x6412, 0x2008],
                      index=4, literal=True),
        old=0x0C0C1D46, routine='payload:usbb_remove_memory_cue',
    ),
    'usbb_remove_legacy_cue': PoolRedirect(
        what='USBdjLink: route shared legacy memory cue deletions around storage',
        target='main', fw_versions=('1.13',),
        anchor=Anchor(sig=[0xD15B, 0x66C2, 0x55C3, 0xD25B, 0x420B, 0x6412, 0x1C01],
                      index=3, literal=True),
        old=0x0C0BD260, routine='payload:usbb_remove_legacy_cue',
    ),
    'usbb_record_history': PoolRedirect(
        what='USBdjLink: share each History entry with the bridge',
        target='main', fw_versions=('1.13',),
        # DB message 0x3001 inserts a play into djdbSongHistory through pool
        # 0x0C0534F0 (r4 History playlist, r5 track ID, r6 medium), read nowhere else.
        anchor=Anchor(sig=[0x5591, 0x60E3, 0x04DE, 0xD26B, 0x420B, 0x66B3],
                      index=3, literal=True),
        old=0x0C085618, routine='payload:usbb_record_history',
    ),
    'usbb_prepare_toggle': PoolRedirect(
        what='USBdjLink: share Tag List adds and removals with the bridge',
        target='main', fw_versions=('1.13',),
        # DB message 0x3002 adds or removes one Tag List track through pool
        # 0x0C053774 (r4 DB, r5 0x0008MM01 for medium MM, r6 track, r7 add),
        # read nowhere else.
        anchor=Anchor(sig=[0x57E2, 0x64C3, 0x56E1, 0xDE73, 0x4E0B, 0x6513],
                      index=3, literal=True),
        old=0x0C083C92, routine='payload:usbb_prepare_toggle',
    ),
}
