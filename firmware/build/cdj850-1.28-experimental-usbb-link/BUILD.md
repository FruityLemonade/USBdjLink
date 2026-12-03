# CDJ-850 1.28 update: Experimental build + usbb_link (EP0 FIFO fix)

Same mods and recipe as `../cdj850-1.27-experimental-usbb-link/BUILD.md`, with `--version 1.28` and the `usbb_link` EP0 fix: the configuration descriptor (221 bytes, four EP0 packets) stalled after its first packet on a real deck, so macOS left the deck unconfigured. The mod now selects CFIFO and waits for FRDY before each packet, as the stock helper `0x0C0021C4` does, and sends the remaining packets from the setup interrupt.

SHA-256 of `C850MAIN.UPD`: `a6ac1411b5a10d8502d155c2e002ac9a89826caccca4ada2b0b831011cf1531d`

Built from the repo's `patcher/vendor/mods` with `firmware/mods/usbb_link` mirrored in. The validator passed ("all checks passed"). `tools/check_usbb_link.py` passed all 12 checks in the emulator on this image (flash = the UPD padded to 4 MiB with 0xFF, map from `payloadbuild.py`).

**Not yet run on a deck.** Keep the original v1.13 update for recovery.
