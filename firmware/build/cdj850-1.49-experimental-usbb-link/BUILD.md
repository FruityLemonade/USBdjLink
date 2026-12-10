# CDJ-850 1.49 — Experimental + USB link

`C850MAIN.UPD` was built from the original Pioneer 1.13 update with the Experimental + USB link selections and validated by the patcher.

SHA-256 `104657cf13fbcfe82ac7d73705e1dc171805d4952dfd8cfdea509b02de3e5ebb`

1.47's link code plus the mods added to cdj-850-emulator since: Beat Jump and Loop Move (BEAT SELECT + SEARCH, size from BEAT SELECT + BEAT 1/2/4/8; prototype), `wav_swap_half` and `wav_one_pass` (faster USB WAV decode, same audio; `wav_one_pass` from its branch, not yet on emulator main), waveform levels dropped when their ring slot is refilled, hot-cue PCM writes through the shared `c850_pcm`. Keeps quantized CUE. Vendor is emulator main d08dfd5 merged with the local edits; `beat_jump/mod.conf` fixed locally (upstream names a nonexistent `beat_jump` patch instead of `beat_jump_tick`).

Payload end is `0x0DE73ABC`, past the old USB+PC cliff (~0x0DE73300), but USB+PC worked: `check_usbb_link.py` passed all 12 on the second run; the first stopped at "USB+PC can re-enumerate from stock PC mode" on a loaded host (as 1.48 once did). Not run: tag list, LAN, beat sync checks; WAV and Beat Jump not exercised on this build. Untested on a deck.
