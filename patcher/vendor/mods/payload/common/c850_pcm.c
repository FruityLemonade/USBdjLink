/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * c850_pcm.c -- the PCM ring writer, shared by the mods that read or divert
 * what the decoder puts into the ring.
 *
 * pcm_ring_write(src, n_longwords) (0x0C0EFB9A) copies decoded stereo frames
 * into the ring slot at 0x0CE6DB94, from frame 0x0CE6DB90 of it, moving on to
 * the next slot (wrapping to 0 after slot 2400: 2401 slots) at every 588
 * frames. Its only call is the decoder's (FUN_0C0C02D4, pool 0x0C0C056C). One
 * pool word can point at one routine, so every mod that wants it redirects the
 * word to c850_pcm_write (the second redirect finds it 'present') and names
 * 'c850_pcm' in PAYLOAD_COMMON. The dispatcher:
 *
 *   hot_cues_pcm_write   (mods/hot_cues)  diverts a background cue decode to
 *                                         its SDRAM cache, else the stock write
 *   waveform_ring_changed (mods/waveform) then drops the cached levels of the
 *                                         slots the write touched
 *
 * The weak definitions below stand in for a mod that is not built. A mod that
 * fills ring slots itself (hot_cues' cache restore) calls
 * c850_pcm_ring_changed() for them.
 *
 * Context: mp3ActTask (the decoder); no RTOS calls, small frames.
 */
#include "c850.h"

#define PCM_STOCK_WRITE C850_FN(0x0C0EFB9A, void, (u32 src, u32 n_longwords))
#define PCM_SECTOR_FRAMES 588u

void hot_cues_pcm_write(u32 src, u32 n_longwords) __attribute__((weak, noinline));
void hot_cues_pcm_write(u32 src, u32 n_longwords)
{
    PCM_STOCK_WRITE(src, n_longwords);
}

void waveform_ring_changed(u32 slot, u32 count) __attribute__((weak, noinline));
void waveform_ring_changed(u32 slot, u32 count)
{
    (void)slot;
    (void)count;
}

/* `count` ring slots from `slot` (wrapping as the stock writer does) now hold
 * other audio than the readers may have cached. */
void c850_pcm_ring_changed(u32 slot, u32 count)
{
    waveform_ring_changed(slot, count);
}

/* Pool 0x0C0C056C (FUN_0C0C02D4). The slots are read before the write moves
 * them on; the readers are told after it, so a scan that ran meanwhile and
 * saw half a sector is dropped as well. A diverted write leaves the ring as it
 * is and only costs the reader a rescan. */
void c850_pcm_write(u32 src, u32 n_longwords)
{
    u32 slot = C850_PCM_WRITE_SLOT;
    u32 frames = C850_PCM_WRITE_POS + n_longwords;
    u32 count = 0;

    hot_cues_pcm_write(src, n_longwords);
    while (frames != 0u && count <= C850_PCM_RING_LAST_SLOT) {
        count++;
        frames = frames > PCM_SECTOR_FRAMES ? frames - PCM_SECTOR_FRAMES : 0u;
    }
    c850_pcm_ring_changed(slot, count);
}
