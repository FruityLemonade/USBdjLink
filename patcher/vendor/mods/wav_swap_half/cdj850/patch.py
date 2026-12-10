# SPDX-License-Identifier: GPL-2.0-or-later
"""wav_swap_half on the CDJ-850 MAIN 1.13: the USB WAV decoder swaps only what it decoded.

wav_decode_block (0x0C058FF2) converts one block of the little-endian file PCM
(16/24-bit, mono or stereo; FLAC's virtual WAV too) into 16-bit stereo and then
byte-swaps it in place in the uncached buffer usb_pcm_decode_buf (0x2DFE0000,
cached alias 0x0DFE0000) to the big-endian order the rest of the chain reads.
The swap limit is computed at 0x0C0590DC..0x0C0590F0:

    r7 = ((r1 * 16) / r11) * 2 / r13        (r1 source bytes, r11 bits, r13 channels)

which is the number of output BYTES, but the loop (0x0C0590F6..0x0C05910A,
movu.w / swap / mov.w, one halfword per pass) counts HALFWORDS. A 320-frame
block (1,280 B) is so swapped over 2,560 B. The second half is stale buffer
data that nothing reads (pcm_rate_copy consumes 1,280 B), so the cost is 1,280
wasted uncached loads and stores per block and no wrong audio.

* wav_swap_half: one DataPatch, one halfword. The `shll r7` (0x4700) at
  0x0C0590EE, between the two divides, becomes `nop` (0x0009). The limit is
  then ((r1 * 16) / r11) / r13 = the halfwords produced. Same in every format.

The site is in the USB decode task, outside the boot-critical closure
(tests/test_cdj850_wav_swap_half.py). No payload and no loader needed.
"""
from sigpatch import DataPatch, Edit

MODS = {
    # 0x0C0590DC: mov.l @(4,r15),r1; mov r11,r0; mov r10,r5; mov #0,r4; mov r1,r7;
    # shll2 r7; shll2 r7; divu r0,r7; mov r13,r0; [shll r7]; divu r0,r7; bra
    'wav_swap_half': DataPatch(
        what='WAV decode: byte swap runs over the decoded halfwords only (limit halved)',
        target='main',
        fw_versions=('1.13',),
        table=bytes.fromhex('51f160b365a3e400671347084708478460d3'),
        before=0,
        reach=22,
        edits=(Edit(bytes.fromhex('47004784'), bytes.fromhex('00094784')),),
    ),
}
