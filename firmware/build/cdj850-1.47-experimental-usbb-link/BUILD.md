# CDJ-850 1.47 — Experimental + USB link

`C850MAIN.UPD` was built from the original Pioneer 1.13 update with the Experimental + USB link selections and validated by the patcher.

SHA-256 `c3742607f80eebba316b3efed2107fe1d2cedb1136809febcf1357fe9b5e8a9c`

Fixes the crackling audio of 1.45 and 1.46. On two decks, playing over the link with sync off, 1.44 was clean and 1.45 crackled. 1.45 differed from 1.44 only in the receive path: double-buffered pipes, plus reading up to 16 packets behind one FIFO switch (trusting BSTS and FRDY right after each buffer toggle) and filling both IN buffers at once. 1.47 keeps the double-buffered pipes and goes back to 1.44's handling: one packet per port switch, at most 8 per poll, one IN packet at a time. It also keeps 1.46's quantized CUE (CUE while paused snaps to the LOOP IN point when Quantize is on). Payload end is `0x0DE72490`.

QEMU, load key to playback on one fresh GRID128 image: 1.44 source 928 guest ms, 1.45 source 824, 1.47 760. `check_usbb_link.py` passed all 12 checks, `check_usbb_tag_list.py` all 4 and `check_usbb_lan.py` both (no peer). The emulator cannot reproduce the crackles, so the deck is the test. If 1.47 still crackles, use 1.48 (1.44's link code exactly, with quantized CUE).

On the decks (2026-12-09): the user reports 1.47 plays "a lot better" than 1.45 over the link.
