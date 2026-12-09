# CDJ-850 1.46 — Experimental + USB link

`C850MAIN.UPD` was built from the original Pioneer 1.13 update with the Experimental + USB link selections and validated by the patcher.

SHA-256 `182224b7e2a9d38321b3954306efb5d79a109b04b6d43bf49d1848a96413a961`

Adds quantized CUE on top of 1.45. With Quantize on and a rekordbox grid, CUE pressed while paused (or with a VINYL hand on the jog) sets the cue on the point LOOP IN would take, using the UTILITY quantize value, and the deck parks there. The stock CUE-in-pause path takes the cue from the same in-sector word as LOOP IN, so `quant_loops_cue_in` redirects its call (pool `0x0C0E0D48`, read only at `0x0C0E0C1E`, outside the boot-critical closure) to the LOOP IN snap. Payload end is `0x0DE724F0`. The link code is unchanged from 1.45.

QEMU: pausing at frames 432, 702 and 982 of the 128 BPM grid track and pressing CUE gave cues at 450, 712 and 975, the LOOP IN points. The deck parked there in state 6, and PLAY started from the cue. The quant_loops static and interpreter tests pass. Physical verification is pending.
