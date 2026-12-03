# CDJ-850 1.31 update: Experimental build + usbb_link (stock FIFO select, with fallback)

Same mods and recipe as `../cdj850-1.27-experimental-usbb-link/BUILD.md`, with `--version 1.31`. On a deck, 1.30 stalled every EP0 reply of the mod. 1.31 selects CFIFO and D1FIFO as the stock helper `0x0C0021C4` does: it changes ISEL and CURPIPE (mask 0x27) alone, waits the fixed settle delay, then trusts FRDY, with no check of the select register's read-back. If FRDY does not come, it retries with 1.29's whole-register select, which reached FRDY on the deck, before it stalls. It then sets 8-bit access before the byte writes, as `0x0C00229C` does.

SHA-256 of `C850MAIN.UPD`: `891f5864310007ffd18c979f234f45f2431cd2f4d4efd42ced84f5bee00e3613`

The validator passed ("all checks passed"), and `tools/check_usbb_link.py` passed all 12 checks in the emulator (which does not model the port-switch delay).

**On a deck (probe, 2026-12-03): the device descriptor still came back, but every configuration descriptor request stalled, as on 1.30; superseded by 1.32.** Keep the original v1.13 update for recovery.
