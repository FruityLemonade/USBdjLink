# SPDX-License-Identifier: GPL-2.0-or-later
"""What the CDJ-850's mods share: the shape of its MAIN and DSP images (v1.13)."""
from dsppatch import DspShiProfile
from sigpatch import Cave, ImageProfile

# Service-mode gate (docs/cdj850-modding.md, "Service mode gate"): no mod may
# act while either byte is nonzero.
#   0x0C1E109A  1 or 2 once panel_keys_to_internal_words (0x0C0ED00E) saw
#               RELOOP held at power-on (USB/CD firmware update); its only
#               store in MAIN, 0 in .data otherwise.
#   0x0C1E10AA  1 in .data until that function has looked at the power-on
#               keys (cleared at 0x0C0ECF58, never set again): the mode is
#               not known yet, so mods stay out until it is.
SERVICE_GATE = (0x0C1E109A, 0x0C1E10AA)

# MAIN runs in place from flash 0x0C000000 on the big-endian SH7263 (SH-2A).
# Erased flash in the image is sparse, so routines go into six unused debug
# shell handlers (1,118 bytes) that only the shell command table points to.
MAIN_PROFILE = ImageProfile(
    flash_base=0x0C000000, loadtab_off=0, loadtab_n=0,
    ram_base=None, ram_end=None, byteorder='>',
    cave=Cave(
        handlers=(b'show semaphore info', b'show event flag info',
                  b'show data queue info', b'show mail box info',
                  b'show mutex info'),
        end=b'show message buffer info',
        sha256='891c18aac15fe3179e6b6f72df866a24c9bdb443359cfdd63fe2465e0ee6bba8',
    ),
    gate=SERVICE_GATE,
)

# Pool words inside the static boot-critical closure that a mod redirects
# through the service-mode gate. The validator checks that each jumps to its
# stock callee whenever either SERVICE_GATE byte is nonzero.
#   0x0C063124  display_stage_jog_flags (0x0C064D10), read at 0x0C062FE2 in
#               FUN_0C062F80 (loop_roll_jog).
#   0x0C063128  display_stage_active_cue_column (0x0C0642CC), read at 0x0C062FE6
#               in FUN_0C062F80 (waveform_cue_column).
#   0x0C064DD8  panel_tx_waveform (0x0C0662AE), read at 0x0C064CEC in the
#               DisplayTask display-update routine (waveform_tx_waveform).
#   0x0C064DDC  panel_tx_saved_cues (0x0C0664A8), read at 0x0C064CF2 in the
#               DisplayTask display-update routine (waveform_center_marker).
#   0x0C0F54D8  FUN_0C008C8A (the ring read request), read only at 0x0C0F534C, the
#               USB cue prefill of the audio task (hot_cues_prefill).
#   0x0C014E8C  FUN_0C0F65F0 (USB play tick), read only at 0x0C014D2E in AudioTask
#               for audio state 3 (hot_cues_play_tick, background cue pre-cache).
#   0x0C014E90  player_tick_usb_playback (0x0C0F6E6C), read only at 0x0C014D40 in
#               AudioTask for audio states 4/5 (hot_cues_usb_tick).
#   0x0C0BE0CC  FUN_0C0BEBA0 (decode dispatch), read only at 0x0C0BDFB4 in
#               mp3ActTask (hot_cues_beba0, diverted cue pre-cache decode).
#   0x0C064DBC  display_build_1 (0x0C066046), read at 0x0C064CBE to serialize
#               the DisplayTask text rows (usbb_link_display).
#   0x0C10B3A8  USB function interrupt handler (0x0C10D298), read at
#               0x0C10B222 in the USB interrupt dispatcher (usbb_link_irq).
#   0x0C0E4CF4  BPM Lock / pitch command (0x0C0D1F14), read at 0x0C0E4AF4
#               to obtain the pitch for stock transport (usbb_tempo_pitch).
# The exfat mod's 25 type-3 backend pool words of the file-system dispatcher
# 0x0C10E150..0x0C10ED9C (mods/exfat/cdj850/patch.py CALLS): the USB update
# reads its file through these dispatchers, so in service mode the gate sends
# every call to the stock FAT library.
EXFAT_POOLS = frozenset((
                 0x0C10E304, 0x0C10E310, 0x0C10E318, 0x0C10E328, 0x0C10E590,
                 0x0C10E5A0, 0x0C10E5AC, 0x0C10E5B4, 0x0C10E5BC, 0x0C10E5C0,
                 0x0C10E5C8, 0x0C10E800, 0x0C10E808, 0x0C10E818, 0x0C10E83C,
                 0x0C10EA64, 0x0C10EA70, 0x0C10EA78, 0x0C10EA88, 0x0C10EA90,
                 0x0C10EAA0, 0x0C10ECC8, 0x0C10ECD0, 0x0C10ECDC, 0x0C10ED94,
))
GATED_BOOT_POOLS = frozenset((0x0C063124, 0x0C063128, 0x0C064DD8, 0x0C064DDC, 0x0C0F54D8,
                              0x0C014E8C, 0x0C014E90, 0x0C0BE0CC, 0x0C064DBC, 0x0C10B3A8,
                              0x0C0E4CF4)) | EXFAT_POOLS

# The DSP56371 program MAIN uploads over SHI as four contiguous big-endian
# segments (0x0C155B28..0x0C1593A1, 0x3879 bytes). Segments 1-3 are stage
# loaders that re-enter the DSP bootstrap ROM via JMP $FF0000; segment 4 holds
# the main application with unused zero vector space P:0080..P:00FE.
DSP_PROFILE = DspShiProfile(
    head=(0x000009, 0x000000, 0x300013, 0x04D03F),
    length=0x3879,
    seg_count=4,
    free=(0x0080, 0x00FE),
)
