# SPDX-License-Identifier: GPL-2.0-or-later
"""hires on the CDJ-850 MAIN 1.13: 96 kHz and 88.2 kHz WAV and AIFF.

Three PoolRedirects into the payload (payload/hires.c):

* hires: pool word 0x0C08D404, read by track_playable_check (0x0C08D316) at
  0x0C08D32C to call track_check_rate (0x0C08E460). It is the only reader of
  the word and the only way the function is reached. hires_track_check_rate
  accepts WAV/AIFF at 96000 and 88200 and tail-jumps to the stock check otherwise.
* hires_rate_init: pool word 0x0C0BF814, read by usb_decode_fill (0x0C0BF6BA)
  at 0x0C0BF746 to call pcm_rate_init (0x0C0F95C0). For 96000 the payload
  sets the 48 kHz block pair (160 -> 147) after the stock init; for 88200 it
  runs the stock init as 44100, so pcm_rate_copy copies samples unchanged.
* hires_rate_copy: pool word 0x0C0BFA4C, read by usb_decode_fill at
  0x0C0BF894 to call pcm_rate_copy (0x0C0F95E6). For both rates the payload
  first halves each block with a halfband FIR (96 -> 48 kHz, 88.2 -> 44.1 kHz).

Two DataPatches for the browser's tag readers, which have their own
44.1/48 kHz whitelist and otherwise give up before the title (file name or
INFO/ID3 tags) reaches the loaded track's DB record, leaving the title blank:

* hires_wav_tags: wav_tag_read (0x0C08993E, file type 11) at 0x0C089A76.
* hires_aiff_tags: aiff_tag_read (0x0C089E40, file type 12) at 0x0C089FD8.

Each turns the 48000 compare (cmp/eq) into cmp/ge, so every rate from 48000
up passes (44100 is compared just before). The readers only fill the tag
record; whether a file plays is still decided by track_check_rate, so
176.4/192 kHz files get their tags read but stay Not Loaded.

Each pool word has that one reader in MAIN 1.13. The two rate redirects
belong to the hires mod (MOD_ENV) and do nothing on their own for other rates.
"""
from sigpatch import Anchor, DataPatch, Edit, PoolRedirect


def _redirect(what, sig, index, old, routine):
    return PoolRedirect(what=what, target='main', fw_versions=('1.13',),
                        anchor=Anchor(sig=sig, index=index, literal=True),
                        old=old, routine='payload:' + routine)


MODS = {
    # track_playable_check: tst r0,r0; bt <fail>; mov.l @(0x0C08D404),r3;
    # jsr @r3; mov r14,r4; tst r0,r0; bt. Index 2 is the mov.l at 0x0C08D32C.
    'hires': _redirect('96/88.2 kHz WAV/AIFF: sample-rate check called through the payload',
                       [0x2008, 0x8910, 0xD335, 0x430B, 0x64E3, 0x2008, 0x890B], 2,
                       0x0C08E460, 'hires_track_check_rate'),
    # usb_decode_fill: bsr; nop; mov r11,r4; mov.l @(0x0C0BF814),r7; jsr @r7;
    # mov #0,r11; mov.l. Index 3 is the mov.l at 0x0C0BF746.
    'hires_rate_init': _redirect('96/88.2 kHz WAV/AIFF: rate setup for the decimated stream',
                                 [0xB1D3, 0x0009, 0x64B3, 0xD733, 0x470B, 0xEB00, 0xD21F], 3,
                                 0x0C0F95C0, 'hires_pcm_rate_init'),
    # usb_decode_fill: mov.l; mov.l @(16,r15),r5; add r10,r4; mov.l @(4,r15),r7;
    # mov.l @(0x0C0BFA4C),r10; jsr @r10; mov #2,r6. Index 4 is the mov.l at 0x0C0BF894.
    'hires_rate_copy': _redirect('96/88.2 kHz WAV/AIFF: halfband decimation by 2 before the stock copy',
                                 [0xD46E, 0x55F4, 0x34AC, 0x57F1, 0xDA6D, 0x4A0B, 0xE602], 4,
                                 0x0C0F95E6, 'hires_pcm_rate_copy'),
    # wav_tag_read: cmp/eq r13,r0 (44100); bt/s ok; mov r0,r14; movi20 #48000,r13;
    # cmp/eq r13,r14 -> cmp/ge r13,r14; bt ok; bra fail.
    'hires_wav_tags': DataPatch(
        what='96/88.2 kHz WAV/AIFF: WAV tag reader accepts rates from 48000 up (title)',
        target='main', fw_versions=('1.13',),
        table=bytes.fromhex('30d08d066e030d00bb80'), before=0, reach=14,
        edits=(Edit(bytes.fromhex('3ed08901'), bytes.fromhex('3ed38901')),)),
    # aiff_tag_read: bt/s ok; lds r7,fpscr; movi20 #48000,r6;
    # cmp/eq r6,r4 -> cmp/ge r6,r4; bt ok; bra fail.
    'hires_aiff_tags': DataPatch(
        what='96/88.2 kHz WAV/AIFF: AIFF tag reader accepts rates from 48000 up (title)',
        target='main', fw_versions=('1.13',),
        table=bytes.fromhex('8d06476a0600bb80'), before=0, reach=12,
        edits=(Edit(bytes.fromhex('34608901'), bytes.fromhex('34638901')),)),
}
