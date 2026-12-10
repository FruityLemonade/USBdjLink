! SPDX-License-Identifier: GPL-2.0-or-later
! The one-pass conversion loops of wav_one_pass (wav_one_pass.c).
!
! Each turns `frames` (r6, >= 1) frames of little-endian WAV PCM at the
! source (r5, the cached window of the USB reader) into big-endian 16-bit
! stereo at the destination (r4, 4-aligned: the uncached decode buffer
! 0x2DFE0000), ONE 32-bit store per frame:
!
!     out = hi(L) lo(L) hi(R) lo(R)        hi/lo: the top 16 bits of a sample
!
! 16-bit samples are byte-swapped; 24-bit ones keep bytes 2 (hi) and 1 (lo);
! mono is written to both channels. Nothing past frames * 4 bytes of the
! destination is written, and only the frames' own source bytes are read.
! Each routine is for one source alignment; wav_one_pass.c picks it:
!
!     wav1_s16_w   16-bit stereo, source 4-aligned: word loads
!     wav1_s16_h   16-bit stereo, source 2 mod 4: halfword loads
!     wav1_m16_h   16-bit mono, source even: halfword loads
!     wav1_s16_b   16-bit stereo, source odd: byte loads
!     wav1_m16_b   16-bit mono, source odd: byte loads
!     wav1_s24     24-bit stereo, any alignment: byte loads
!     wav1_m24     24-bit mono, any alignment: byte loads
!
! The frame count is split as bit 0 (one frame), bit 1 (two frames) and the
! rest (loops of four, or two for the byte loops). Registers: r0-r3, r7 and
! T only (caller-saved); no stack, no MACH/MACL.

    .text
    .align 2

! ---- one frame of each kind ----

! the word in \r, source order lo(L) hi(L) lo(R) hi(R), to hi(L) lo(L) hi(R) lo(R)
    .macro SWAP4 r
    swap.b  \r,\r
    swap.w  \r,\r
    swap.b  \r,\r
    swap.w  \r,\r
    .endm

! 16-bit stereo, halfword loads: L into \l, R into \r, result stored through r0
    .macro S16H l, r
    mov.w   @r5+,\l             ! s s lo(L) hi(L)
    mov.w   @r5+,\r             ! s s lo(R) hi(R)
    swap.b  \l,\l               ! s s hi(L) lo(L)
    swap.b  \r,\r               ! s s hi(R) lo(R)
    swap.w  \r,r0               ! hi(R) lo(R) s s
    xtrct   \l,r0               ! hi(L) lo(L) hi(R) lo(R)
    mov.l   r0,@r4+
    .endm

! 16-bit mono, halfword load into \m, duplicated, stored through r0
    .macro M16H m
    mov.w   @r5+,\m             ! s s lo hi
    swap.b  \m,\m               ! s s hi lo
    swap.w  \m,r0               ! hi lo s s
    xtrct   \m,r0               ! hi lo hi lo
    mov.l   r0,@r4+
    .endm

! stereo from bytes at r5 + \o: L's lo/hi at +\ll/+\lh, R's at +\rl/+\rh
    .macro SB o, ll, lh, rl, rh
    mov.b   @(\o+\lh,r5),r0     ! hi(L), its sign bits are shifted out
    movu.b  @(\o+\ll,r5),r1
    movu.b  @(\o+\rh,r5),r2
    movu.b  @(\o+\rl,r5),r3
    shll8   r0
    or      r1,r0
    shll8   r0
    or      r2,r0
    shll8   r0
    or      r3,r0               ! hi(L) lo(L) hi(R) lo(R)
    mov.l   r0,@r4+
    .endm

! mono from bytes at r5 + \o: lo/hi at +\lo/+\hi, duplicated
    .macro MB o, lo, hi
    mov.b   @(\o+\hi,r5),r1
    movu.b  @(\o+\lo,r5),r2
    shll8   r1
    or      r2,r1               ! s s hi lo
    swap.w  r1,r0               ! hi lo s s
    xtrct   r1,r0               ! hi lo hi lo
    mov.l   r0,@r4+
    .endm

! ---- 16-bit stereo, source 4-aligned: 6.75 instructions per frame ----
    .global _wav1_s16_w
    .type _wav1_s16_w, @function
_wav1_s16_w:
    shlr    r6                  ! T = frames & 1
    bf      1f
    mov.l   @r5+,r0
    SWAP4   r0
    mov.l   r0,@r4+
1:  shlr    r6                  ! T = frames & 2
    bf      2f
    mov.l   @r5+,r0
    mov.l   @r5+,r1
    SWAP4   r0
    SWAP4   r1
    mov.l   r0,@r4
    mov.l   r1,@(4,r4)
    add     #8,r4
2:  tst     r6,r6               ! r6 = frames / 4
    bt      9f
3:  mov.l   @r5+,r0
    mov.l   @r5+,r1
    mov.l   @r5+,r2
    mov.l   @r5+,r3
    SWAP4   r0
    SWAP4   r1
    SWAP4   r2
    SWAP4   r3
    mov.l   r0,@r4
    mov.l   r1,@(4,r4)
    mov.l   r2,@(8,r4)
    mov.l   r3,@(12,r4)
    dt      r6
    bf/s    3b
    add     #16,r4
9:  rts/n
    .size _wav1_s16_w, . - _wav1_s16_w

! ---- 16-bit stereo, source 2 mod 4: 7.75 instructions per frame ----
    .global _wav1_s16_h
    .type _wav1_s16_h, @function
_wav1_s16_h:
    shlr    r6
    bf      1f
    S16H    r1, r2
1:  shlr    r6
    bf      2f
    S16H    r1, r2
    S16H    r3, r7
2:  tst     r6,r6
    bt      9f
3:  S16H    r1, r2
    S16H    r3, r7
    S16H    r1, r2
    S16H    r3, r7
    dt      r6
    bf      3b
9:  rts/n
    .size _wav1_s16_h, . - _wav1_s16_h

! ---- 16-bit mono, source even: 5.75 instructions per frame ----
    .global _wav1_m16_h
    .type _wav1_m16_h, @function
_wav1_m16_h:
    shlr    r6
    bf      1f
    M16H    r1
1:  shlr    r6
    bf      2f
    M16H    r1
    M16H    r2
2:  tst     r6,r6
    bt      9f
3:  M16H    r1
    M16H    r2
    M16H    r3
    M16H    r7
    dt      r6
    bf      3b
9:  rts/n
    .size _wav1_m16_h, . - _wav1_m16_h

! ---- 16-bit stereo, source odd ----
    .global _wav1_s16_b
    .type _wav1_s16_b, @function
_wav1_s16_b:
    shlr    r6
    bf      2f
    SB      0, 0, 1, 2, 3
    add     #4,r5
2:  tst     r6,r6
    bt      9f
3:  SB      0, 0, 1, 2, 3
    SB      4, 0, 1, 2, 3
    dt      r6
    bf/s    3b
    add     #8,r5
9:  rts/n
    .size _wav1_s16_b, . - _wav1_s16_b

! ---- 16-bit mono, source odd ----
    .global _wav1_m16_b
    .type _wav1_m16_b, @function
_wav1_m16_b:
    shlr    r6
    bf      2f
    MB      0, 0, 1
    add     #2,r5
2:  tst     r6,r6
    bt      9f
3:  MB      0, 0, 1
    MB      2, 0, 1
    dt      r6
    bf/s    3b
    add     #4,r5
9:  rts/n
    .size _wav1_m16_b, . - _wav1_m16_b

! ---- 24-bit stereo, any alignment: 12.5 instructions per frame ----
    .global _wav1_s24
    .type _wav1_s24, @function
_wav1_s24:
    shlr    r6
    bf      2f
    SB      0, 1, 2, 4, 5
    add     #6,r5
2:  tst     r6,r6
    bt      9f
3:  SB      0, 1, 2, 4, 5
    SB      6, 1, 2, 4, 5
    dt      r6
    bf/s    3b
    add     #12,r5
9:  rts/n
    .size _wav1_s24, . - _wav1_s24

! ---- 24-bit mono, any alignment: 8.5 instructions per frame ----
    .global _wav1_m24
    .type _wav1_m24, @function
_wav1_m24:
    shlr    r6
    bf      2f
    MB      0, 1, 2
    add     #3,r5
2:  tst     r6,r6
    bt      9f
3:  MB      0, 1, 2
    MB      3, 1, 2
    dt      r6
    bf/s    3b
    add     #6,r5
9:  rts/n
    .size _wav1_m24, . - _wav1_m24
