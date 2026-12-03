# CDJ-850 1.36 update: Experimental build + usbb_link (link state request)

Same mods and recipe as `../cdj850-1.27-experimental-usbb-link/BUILD.md`, with `--version 1.36`. On a deck, 1.35 browsed, loaded and played tracks from the content folder, with thousands of reads. The deck still said "cannot access library", and it showed "USB ERROR" while loading a track. Once, the deck took none of a 16-byte write reply within 5 s.

1.36 adds EP0 IN `0xC0/0x5D` (wLength 64), which returns the link's state: PIPE4/5CTR, CFIFOSEL/CTR, BRDYSTS/ENB, INTENB0/INTSTS0, request and reply parser state, D0/D1FIFOSEL, and the counters (hellos, posts, timeouts, bad replies, select misses, OUT buffers read, and the last timeout's snapshot). The bridge reads it and logs it whenever it says hello again after a stall. Selecting a pipe on CFIFO now clears all of CURPIPE (0x2F), not just pipes 0-7 (0x27).

SHA-256 of `C850MAIN.UPD`: `015bed3c93dec18d5e64d10593e40470d89af180865af642677036feea368421`

The validator passed ("all checks passed"), and `tools/check_usbb_link.py` passed all 12 checks in the emulator. The emulator check does not send the state request.

**On a deck (2026-12-03): the state request worked; a stall showed PIPE4CTR NAK and pipe 4 missing from BRDYENB, changed by stock code; superseded by 1.37.** Keep the original v1.13 update for recovery.
