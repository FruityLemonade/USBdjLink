# CDJ-850 1.33 update: Experimental build + usbb_link (D1FIFO byte order)

Same mods and recipe as `../cdj850-1.27-experimental-usbb-link/BUILD.md`, with `--version 1.33`. On a deck, 1.32 fixed enumeration and the hello, but every bulk IN request packet reached the computer empty.

The mod writes the request header to D1FIFO one byte at a time at the port's base address, as the stock code does for CFIFO. On this big-endian CPU that lands in the FIFO only with BIGEND set in the port's select register; the stock code sets it for CFIFO, while D1FIFO keeps what the stock code left there. 1.33 copies CFIFOSEL's BIGEND into D1FIFOSEL whenever it selects a link pipe, for both sending and receiving. EP0 is unchanged from 1.32.

SHA-256 of `C850MAIN.UPD`: `be774043100b804d05e0d02e5d97b06fb0ffa444067efc5957de10f2331417be`

The validator passed ("all checks passed"), and `tools/check_usbb_link.py` passed all 12 checks in the emulator (which does not model FIFO byte lanes).

**On a deck (2026-12-03): still every bulk IN request packet arrived empty; superseded by 1.34.** Keep the original v1.13 update for recovery.
