# CDJ-850 1.48 — Experimental + USB link (fallback)

`C850MAIN.UPD` was built from the original Pioneer 1.13 update with the Experimental + USB link selections and validated by the patcher.

SHA-256 `97432d85a66bfabc3d2a8a66e3b91abc91e4a0f863023598e10a331b10cc3ffc`

Fallback for 1.47: the link code is 1.44's exactly (single-buffered pipes, which played clean on two decks), plus 1.46's quantized CUE. Built from `link.c` at 5952da2; the source tree keeps 1.47's `link.c`. Payload end is `0x0DE72498`.

QEMU on a fresh GRID128 image: load key to playback 902 guest ms. `check_usbb_tag_list.py` passed all 4 and `check_usbb_lan.py` both (no peer). `check_usbb_link.py` timed out once at the bridge reconnecting after a re-enumeration and then passed all 12 on a rerun.
