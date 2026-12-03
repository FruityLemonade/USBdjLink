# CDJ-850 1.29 update: Experimental build + usbb_link (D1FIFO fix)

Same mods and recipe as `../cdj850-1.27-experimental-usbb-link/BUILD.md`, with `--version 1.29`. On top of 1.28's EP0 fix, `usbb_link` now waits for the D1FIFO pipe switch (CURPIPE read back, then FRDY) before it touches the bulk pipes. On a deck running 1.28 the bridge received an empty bulk IN packet where the 28-byte request header belonged. The interrupt handler also retries a pending send on every interrupt, because a timed-out select leaves no BRDY to come.

SHA-256 of `C850MAIN.UPD`: `5cac18b4136eeee85254ce7df79e621fa1b67a65abca26ebec7c94781ba5d8bb`

The validator passed ("all checks passed"). `tools/check_usbb_link.py` was run twice in the emulator: the first run failed "USB+PC can re-enumerate from stock PC mode" (the deck did not re-enumerate after the detach), and the second passed all 12 checks. 1.28 passed all 12 on its one run with the same bridge.

**On a deck (2026-12-03):** the link came up but did not serve: some hello replies were empty or started with stale bytes (`80 bb 00` before `L`, version, endpoints), and the bridge kept recovering from empty request packets. Waiting for the CURPIPE readback and FRDY is not enough on the real controller; 1.30 adds the stock settle delay. Keep the original v1.13 update for recovery.
