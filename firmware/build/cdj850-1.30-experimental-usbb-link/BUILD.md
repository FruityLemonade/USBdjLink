# CDJ-850 1.30 update: Experimental build + usbb_link (stock FIFO select order)

Same mods and recipe as `../cdj850-1.27-experimental-usbb-link/BUILD.md`, with `--version 1.30`. 1.29 on a deck still lost the first bytes after a FIFO port switch (stale bytes in the hello, empty request packets). `usbb_link` now switches CFIFO and D1FIFO the way the stock helpers `0x0C0021C4` and `0x0C00229C` do: it changes the pipe bits alone, waits a fixed settle delay, polls FRDY, and only then sets 8-bit access. An EP0 reply whose FIFO is not ready is stalled instead of sent, so the computer asks again rather than reading stale or empty data.

SHA-256 of `C850MAIN.UPD`: `fb7ab3217fa404a3309aa8670793fd3af2ebd255ab6154428547e64b1caaeb8e`

The validator passed ("all checks passed"), and `tools/check_usbb_link.py` passed all 12 checks in the emulator (which does not model the port-switch delay).

**On a deck (2026-12-03):** every configuration descriptor request stalled (the device descriptor, served by stock code, still worked), so macOS could not configure the deck and the bridge got kIOReturnNotReady. The select register's read-back gate (mask 0x2F) or the read-modify-write select never let `cfifo_tx` succeed. Fixed in 1.31. Keep the original v1.13 update for recovery.
