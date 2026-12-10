/* SPDX-License-Identifier: GPL-2.0-or-later */
/* wav_decode_block's entry, moved: patch.py's EntryRedirect replaces the 10
 * bytes at 0x0C058FF2 with a jump into the payload. This runs them and goes
 * on at 0x0C058FFC, i.e. it is the stock wav_decode_block. The stock
 * `mov.l @(0x0C059210),r7` is pc-relative, so it loads the same word
 * (0x0C9CECA0, the track record pointer) from a literal of its own. r0 is
 * free for the jump: the stock code writes it (movu.b @(930,r1),r0 at
 * 0x0C059000) before reading it. The service-mode gate
 * __gate_wav_one_pass_decode_block jumps here, and wav_one_pass_decode_block
 * tail-jumps here for every format it does not convert itself. */
    .text
    .align 2

    .global _wav_one_pass_stock
    .type _wav_one_pass_stock, @function
_wav_one_pass_stock:
    .word 0x49f0, 0x7ff8        /* movmu.l r9,@-r15; add #-8,r15 */
    mov.l 1f,r7                 /* stock: mov.l @(0x0C059210),r7 */
    .word 0x6172, 0x6c53        /* mov.l @r7,r1; mov r5,r12 */
    mov.l 2f,r0
    jmp @r0
    nop
    .align 2
1:  .long 0x0c9ceca0
2:  .long 0x0c058ffc
    .size _wav_one_pass_stock, . - _wav_one_pass_stock
