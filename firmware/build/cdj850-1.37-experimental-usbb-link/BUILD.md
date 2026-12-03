# CDJ-850 1.37 update: Experimental build + usbb_link (link pipes guarded)

Same mods and recipe as `../cdj850-1.27-experimental-usbb-link/BUILD.md`, with `--version 1.37`. On a deck, 1.36's state request explained the stalled reply: PIPE4CTR read 0 (NAK) and BRDYENB 0x0062 had lost pipe 4's bit. Request and reply state were normal, with no select misses. The mod never does that. The stock code's generic pipe stop routine (0x0C002D42, used from many places) does, and something on the deck ran it on pipe 4 while the link was up, around opening the library.

1.37 adds `link_guard()` to `link_poll()`, so it runs on every USB interrupt and every millisecond while a request waits. When a link pipe's PID is not BUF, or its BRDYENB bit is clear, it checks PIPE4/5 CFG, BUF and MAXP. If those are intact, it sets BUF and BRDYENB again (counted as a fix). If they were reconfigured, it sets the pipes up again and counts a reset. Word 14 of the state request now carries fixes:resets.

SHA-256 of `C850MAIN.UPD`: `be0d41db34ba802b2db90a915dd5e94f65f83611c97e18dffe8d345f1ad432fa`

The validator passed ("all checks passed"), and `tools/check_usbb_link.py` passed all 12 checks in the emulator.

**On a deck:** with the export folder fixed in the image, the rekordbox library opens. Tracks load slowly and play warbled; folder view had played cleanly on 1.35. Superseded by 1.38.
