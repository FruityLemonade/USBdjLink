# CDJ-850 1.35 update: Experimental build + usbb_link (link data never stranded)

Same mods and recipe as `../cdj850-1.27-experimental-usbb-link/BUILD.md`, with `--version 1.35`. On a deck, 1.34 mounted the export and served 23 reads, then the deck stopped taking a reply: the bridge's 5 s send timed out, the deck's request timed out, and the deck said "cannot access library".

Up to 1.34, the mod cleared the OUT pipe's BRDY before selecting CFIFO. A select that missed FRDY then left the reply in the buffer with no interrupt to come. 1.35 adds `link_poll()`, which moves data whenever PIPE4CTR/PIPE5CTR BSTS shows a pipe is ready, BRDY or not. It runs on every USB interrupt and every millisecond while a request waits, with interrupts masked. The FRDY wait for link pipes goes from 1000 to 10000 polls.

SHA-256 of `C850MAIN.UPD`: `6a766461c980e7e4dfc13aeaa53c21bfee7e540edc23f8636c19fb318d89a258`

The validator passed ("all checks passed"), and `tools/check_usbb_link.py` passed all 12 checks in the emulator.

**On a deck (2026-12-03): browsing, loading and playing tracks from the content folder worked over the link. The deck still said "cannot access library", showed "USB ERROR" while loading, and once stalled on a write reply; superseded by 1.36.** Keep the original v1.13 update for recovery.
