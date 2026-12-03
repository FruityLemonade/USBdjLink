# CDJ-850 1.32 update: Experimental build + usbb_link (DCP buffer cleared before each EP0 packet)

Same mods and recipe as `../cdj850-1.27-experimental-usbb-link/BUILD.md`, with `--version 1.32`. On a deck, both 1.30 and (as far as the probe could tell) 1.31 stalled every configuration descriptor request: they wait for FRDY before writing, and FRDY stays low while the DCP buffer still holds an earlier reply the host abandoned. 1.29 wrote over such leftovers anyway, which is where its hellos with descriptor bytes in front came from.

1.32 does what Linux's r8a66597 driver does before every EP0 IN packet: select CFIFO for the DCP (ISEL and CURPIPE only), settle, set 8-bit access, clear the buffer (BCLR), then wait up to 100000 polls for FRDY. Packets after the first are sent only after BEMP, so the clear never drops data. The D1FIFO path is unchanged from 1.31.

SHA-256 of `C850MAIN.UPD`: `d409ec360f351d6c8e086b0f88ae8a11eb17e46d49b456a3bab960f0aa23813e`

The validator passed ("all checks passed"), and `tools/check_usbb_link.py` passed all 12 checks in the emulator (which does not model the port-switch delay or leftover buffer data).

**On a deck (2026-12-03): the deck enumerated and every hello was correct, but each bulk IN request packet arrived empty; superseded by 1.33.** Keep the original v1.13 update for recovery.
