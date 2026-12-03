/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * hires: 96 kHz and 88.2 kHz WAV and AIFF on the CDJ-850 MAIN 1.13
 * (see ../patch.py).
 *
 * hires_track_check_rate  pool word 0x0C08D404 (track_playable_check):
 *     accepts WAV/AIFF at rate index 0 (96000) or 1 (88200), else the
 *     stock check.
 * hires_pcm_rate_init     pool word 0x0C0BF814 (usb_decode_fill):
 *     96000: stock init, then the 48 kHz block pair 160/147 and a fresh filter.
 *     88200: stock init as 44100 (pcm_rate_copy then copies samples as they
 *     are) and a fresh filter. Stock's own 88200 block pair (640 frames in) is
 *     never used.
 * hires_pcm_rate_copy     pool word 0x0C0BFA4C (usb_decode_fill): decimates
 *     the block by 2 in place with a halfband FIR, then hands the frames to
 *     the stock copy: at 48 kHz its cubic resampler makes 44.1 kHz as for a
 *     48 kHz file; at 44.1 kHz it copies them.
 *
 * Filters, Kaiser windowed, Q15, 2 * ncoef - 1 frames of delay, not compensated:
 *   96 kHz:   63 taps, beta 7.75. Ripple 0.002 dB to 20 kHz, 77 dB from
 *             28 kHz (24-28 kHz folds to 20-24 kHz at 48 kHz). 31 frames.
 *   88.2 kHz: 107 taps, beta 8. Ripple 0.0013 dB to 20 kHz, 76 dB from
 *             24.1 kHz (22.05-24.1 kHz folds to 20-22.05 kHz). 53 frames.
 * One MAC.W per tap (2 * ncoef) per output sample and channel.
 *
 * How the filter is computed (the result is bit-exact with the plain form
 * "w[c] << 14 plus coef[k] * (w[c - 2k - 1] + w[c + 2k + 1]) per output sample,
 * rounded, >> 15, clipped to 16 bits", which earlier builds ran):
 * every other input frame ("T" frames, the ones that trigger an output) is the
 * tap position of every output; the frames in between ("C" frames) are only
 * ever a centre tap, weight 1/2. So each channel's T frames are kept in one
 * array, and an output is a plain dot product of the newest 2 * ncoef T frames
 * with the symmetric coefficient list (hb_cf, built at init from the half
 * tables below), plus the centre C frame: one MAC.W per tap, both operands
 * post-incremented. Each product is taken on its own (coef * a + coef * b) so
 * every term fits 16 x 16 bits; MAC.W adds into MACH:MACL, and only MACL (the
 * low 32 bits, what the plain form wraps to as well) is read. Peak |sum| is
 * 32768 * (16384 + 2 * sum |coef|) = 1.81e9 (96 kHz) and 1.92e9 (88.2 kHz)
 * against 2^31, so not even a partial sum reaches the 32-bit saturation that
 * SR.S would turn on for MAC.W.
 * The arrays are append-only: the history a window needs is not moved after
 * every block, only when an array is full (every 2 chunks or more).
 *
 * MACH/MACL: -mrenesas makes them callee-saved and the asm names them as
 * clobbers, so GCC saves and restores them once per call of the routine.
 * The accumulation spans one dot product (at most 54 instructions), so
 * it relies, as every mul/mac sequence of the firmware does, on an interrupt
 * handler that uses MACH/MACL saving them.
 */
#include "c850.h"

#define HB_NMAX   27                       /* coefficients of the longest filter */
#define HB_HT     (2 * HB_NMAX - 1)        /* T frames kept before the first new one */
#define HB_HC     HB_NMAX                  /* C frames kept (a centre tap is at most ncoef - 1 back) */
#define HB_CHUNK  512                      /* input frames per pass */
#define HB_TCAP   (HB_HT + 2 * (HB_CHUNK / 2))   /* two chunks fit before the arrays are rewound */
#define HB_CCAP   (HB_HC + 2 * (HB_CHUNK / 2))

static const s16 hb_coef_96[16] = {
    10391, -3361, 1898, -1236, 849, -593, 413, -283,
    189, -122, 75, -44, 23, -11, 4, -1,
};

static const s16 hb_coef_88[27] = {
    10417, -3439, 2022, -1402, 1048, -815, 649, -524, 426,
    -347, 282, -229, 185, -148, 118, -92, 72, -55,
    41, -30, 22, -15, 10, -7, 4, -2, 1,
};

static u32 hb_ncoef;                       /* 0: filter off (not a 96/88.2 kHz track) */
static u8 hb_phase;                        /* 1: the next input frame is a T frame (yields an output) */
static u32 hb_pt, hb_pc;                   /* next free entry of the T and C arrays */
static s16 hb_tl[HB_TCAP], hb_tr[HB_TCAP]; /* T frames, left and right */
static s16 hb_cl[HB_CCAP], hb_cr[HB_CCAP]; /* C frames, left and right */
static s16 hb_cf[2 * HB_NMAX];             /* the symmetric coefficient list: coef[n-1] .. coef[0], coef[0] .. coef[n-1] */

volatile struct {
    u32 inits, blocks, frames_in, frames_out;
} hires_diagnostics;

int hires_track_check_rate(const void *track)
{
    u32 codec = C850_TRACK_CODEC(track);
    u32 index = C850_TRACK_RATE_INDEX(track);

    if ((codec == C850_CODEC_WAV || codec == C850_CODEC_AIFF) &&
        (index == C850_RATE_INDEX_96000 || index == C850_RATE_INDEX_88200))
        return 1;
    return c850_track_check_rate(track);    /* compiled as a tail jump */
}

void hires_pcm_rate_init(u32 rate)
{
    const s16 *coef;
    u32 n;

    hb_ncoef = 0;
    if (rate == 88200) {
        c850_pcm_rate_init(44100);
        coef = hb_coef_88;
        n = 27;
    } else {
        c850_pcm_rate_init(rate);
        if (rate != 96000)
            return;
        C850_PCM_RATIO_IN = 160;           /* pcm_rate_ratio(48000) */
        C850_PCM_RATIO_OUT = 147;
        coef = hb_coef_96;
        n = 16;
    }
    for (u32 k = 0; k < n; ++k)
        hb_cf[n - 1 - k] = hb_cf[n + k] = coef[k];
    for (u32 i = 0; i < HB_HT; ++i)
        hb_tl[i] = hb_tr[i] = 0;
    for (u32 i = 0; i < HB_HC; ++i)
        hb_cl[i] = hb_cr[i] = 0;
    hb_pt = HB_HT;
    hb_pc = HB_HC;
    hb_phase = 0;
    hb_ncoef = n;
    hires_diagnostics.inits++;
}

static s16 clip16(s32 v)
{
    if ((u32)(v + 32768) > 65535u)
        return v < 0 ? -32768 : 32767;
    return (s16)v;
}

/* acc += sum of the NT products x[i] * cf[i], i = 0..NT-1; x and cf end up NT
 * entries on. The MAC.W run is written out line by line (not with .rept) so
 * that GCC sees its length when it places literal pools. The portable form is
 * the host test's reference for the asm. */
#ifdef __sh__
#define HB_M1  "mac.w @%2+,@%1+\n\t"
#define HB_M2  HB_M1 HB_M1
#define HB_M4  HB_M2 HB_M2
#define HB_M8  HB_M4 HB_M4
#define HB_M16 HB_M8 HB_M8
#define HB_M32 HB_M16 HB_M16
#define HB_RUN_32 HB_M32
#define HB_RUN_54 HB_M32 HB_M16 HB_M4 HB_M2
#define HB_DOT(acc, x, cf, RUN) \
    __asm__("lds %0,macl\n\t" RUN "sts macl,%0" \
            : "+r"(acc), "+r"(x), "+r"(cf) : : "mach", "macl", "memory")
#else
#define HB_RUN_32 32
#define HB_RUN_54 54
#define HB_DOT(acc, x, cf, RUN) \
    do { u32 sum_ = (u32)(acc); \
         for (u32 i_ = 0; i_ < (RUN); ++i_) sum_ += (u32)((s32)*(x)++ * *(cf)++); \
         (acc) = (s32)sum_; } while (0)
#endif

/* The outputs of one chunk. Output j has the window of the 2 * N newest T
 * frames ending at xl[2N-1+j] (xl, xr: where the first window starts) and the
 * centre frame cl[j] (cl, cr: the first one). Written with N a constant so the
 * MAC.W run is straight-line code. Returns the next output frame. */
#define HB_PASS(N, RUN) \
static s16 *hb_pass_##N(s16 *out, u32 count, const s16 *xl, const s16 *xr, const s16 *cl, const s16 *cr) \
{ \
    while (count--) { \
        s32 a = ((s32)*cl++ << 14) + (1 << 14); \
        s32 b = ((s32)*cr++ << 14) + (1 << 14); \
        const s16 *c = hb_cf; \
        HB_DOT(a, xl, c, RUN); \
        c = hb_cf; \
        HB_DOT(b, xr, c, RUN); \
        xl += 1 - 2 * N; \
        xr += 1 - 2 * N; \
        out[0] = clip16(a >> 15); \
        out[1] = clip16(b >> 15); \
        out += 2; \
    } \
    return out; \
}
HB_PASS(16, HB_RUN_32)
HB_PASS(27, HB_RUN_54)

/* Decimates `frames` stereo frames of `src` by 2 into `out` (may be src).
 * Returns the output frame count. */
static u32 decimate(const s16 *src, u32 frames, s16 *out)
{
    const u32 n_coef = hb_ncoef;
    const s16 *start = out;

    while (frames) {
        u32 n = frames < HB_CHUNK ? frames : HB_CHUNK;
        u32 first, centre, left = n, outs;
        s16 *tl, *tr, *cl, *cr;

        if (hb_pt + HB_CHUNK / 2 > HB_TCAP || hb_pc + HB_CHUNK / 2 > HB_CCAP) {
            for (u32 i = 0; i < HB_HT; ++i) {          /* rewind: the history back to the front */
                hb_tl[i] = hb_tl[hb_pt - HB_HT + i];
                hb_tr[i] = hb_tr[hb_pt - HB_HT + i];
            }
            for (u32 i = 0; i < HB_HC; ++i) {
                hb_cl[i] = hb_cl[hb_pc - HB_HC + i];
                hb_cr[i] = hb_cr[hb_pc - HB_HC + i];
            }
            hb_pt = HB_HT;
            hb_pc = HB_HC;
        }
        /* The j-th new T frame is entry hb_pt + j. Its own C frame is the one
         * stored just before it, entry hb_pc - hb_phase + j; its output centres
         * on the one ncoef - 1 entries earlier. */
        first = hb_pt + 1 - 2 * n_coef;                /* window start of output 0 */
        centre = hb_pc - hb_phase + 1 - n_coef;
        tl = hb_tl + hb_pt;
        tr = hb_tr + hb_pt;
        cl = hb_cl + hb_pc;
        cr = hb_cr + hb_pc;
        if (hb_phase) {                                /* split the chunk: T C T C .. or C T C T .. */
            *tl++ = src[0];
            *tr++ = src[1];
            src += 2;
            left--;
        }
        for (; left >= 2; left -= 2, src += 4) {
            *cl++ = src[0];
            *cr++ = src[1];
            *tl++ = src[2];
            *tr++ = src[3];
        }
        if (left) {
            *cl++ = src[0];
            *cr++ = src[1];
            src += 2;
        }
        outs = (u32)(tl - hb_tl) - hb_pt;
        out = n_coef == 16 ? hb_pass_16(out, outs, hb_tl + first, hb_tr + first, hb_cl + centre, hb_cr + centre)
                           : hb_pass_27(out, outs, hb_tl + first, hb_tr + first, hb_cl + centre, hb_cr + centre);
        hb_pt = (u32)(tl - hb_tl);
        hb_pc = (u32)(cl - hb_cl);
        hb_phase ^= n & 1;
        frames -= n;
    }
    return (u32)(out - start) / 2;
}

u32 hires_pcm_rate_copy(s16 *src, void *dst, u32 channels, u32 samples, u32 *frames_out)
{
    if (hb_ncoef && channels == 2) {
        u32 frames = samples / 2;
        u32 half = decimate(src, frames, src);
        hires_diagnostics.blocks++;
        hires_diagnostics.frames_in += frames;
        hires_diagnostics.frames_out += half;
        samples = half * 2;
    }
    return c850_pcm_rate_copy(src, dst, channels, samples, frames_out);
}
