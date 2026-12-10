# SPDX-License-Identifier: GPL-2.0-or-later
"""wav_one_pass on the CDJ-850 MAIN 1.13: the USB WAV decoder in one pass.

wav_decode_block (0x0C058FF2) reads one block of little-endian file PCM
(16/24-bit, mono or stereo; FLAC's virtual WAV too) from the cached window of
the USB reader, copies it into the uncached decode buffer 0x2DFE0000 as
16-bit stereo, and then byte-swaps that buffer in place to big-endian
(0x0C0590DC..0x0C05910C), over twice the block (wav_swap_half). Every output
halfword is written, loaded and written again through the uncached alias.

* wav_one_pass: an EntryRedirect at 0x0C058FF2. Its only caller is the bsr
  at 0x0C058CEA in usb_decoder_read; no pool word holds the address. The 10
  entry bytes (movmu.l r9,@-r15; add #-8,r15; mov.l @(0x0C059210),r7;
  mov.l @r7,r1; mov r5,r12) become mov.l/jmp/nop/.long to
  __gate_wav_one_pass_decode_block (payload/wav_one_pass.c). The moved entry
  wav_one_pass_stock (payload/stock.S) runs them and goes on at 0x0C058FFC;
  the pc-relative mov.l loads 0x0C9CECA0 from a literal of its own, and the
  stock literal 0x0C059210 is not touched (its other readers are AIFF's and
  the WAV seek's).

wav_one_pass_decode_block converts 16/24-bit mono/stereo itself: the stock
steps up to the read, then one pass from the cached source to the
destination, one 32-bit store per frame (payload/wav1_loops.s), then the
stock count and end-of-file handling. Every other format goes to the moved
entry, i.e. stock. The site is in the USB decode task, outside the
boot-critical closure (tests/test_cdj850_wav_one_pass.py).
"""
from sigpatch import Anchor, EntryRedirect

ENTRY = 0x0C058FF2
REC_LITERAL = 0x0C059210            # the pool word the moved mov.l reads: 0x0C9CECA0
REC_POINTER = 0x0C9CECA0
ENTRY_BYTES = bytes.fromhex("49f07ff8d78661726c53")

MODS = {
    "wav_one_pass": EntryRedirect(
        what="WAV decode in one pass: read once, write big-endian 16-bit stereo, one store per frame",
        target="main", fw_versions=("1.13",),
        # the stock code behind the 10 replaced bytes (0x0C058FFC: mov r4,r10; mov #0,r9;
        # movu.b @(930,r1),r0; mov.l @r1,r2; mov.l @(16,r1),r5), unique in MAIN 1.13
        anchor=Anchor(sig=[0x6A43, 0xE900, 0x3011, 0x83A2, 0x6212, 0x5514], index=-5, literal=False),
        old=ENTRY_BYTES,
        routine="payload:wav_one_pass_decode_block",
        stock="payload:wav_one_pass_stock",
        pcrel=((2, REC_POINTER),)),
}
