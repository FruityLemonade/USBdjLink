# CDJ-850 1.34 update: Experimental build + usbb_link (bulk link through CFIFO)

Same mods and recipe as `../cdj850-1.27-experimental-usbb-link/BUILD.md`, with `--version 1.34`. On a deck, 1.32 and 1.33 enumerated and answered the hello, but every bulk IN request packet arrived empty.

The link's bulk pipes (4 OUT, 5 IN) went through D1FIFO, which the stock code uses for DMA (it sets and clears DREQE there). 1.33's guess, BIGEND in D1FIFOSEL, was wrong: on the SH7263 byte order is set in DnFBCFG, and DnFIFOSEL bit 8 is TRCLR. 1.34 moves the bulk pipes to CFIFO, the port the stock code writes bytes to and that carries the EP0 replies whole on the deck: select the pipe (ISEL clear), settle, 8-bit access, wait for FRDY. Every place that hands CFIFO back to the stock selection now settles after it. D1FIFO is no longer touched.

SHA-256 of `C850MAIN.UPD`: `7d7d32e204c2d0e11d40b75fbb2595ea52ffb295c83635aa515c0538eeec0b97`

The validator passed ("all checks passed"). `tools/check_usbb_link.py`: the first run passed 9 of 12 checks, then timed out on "USB+PC can re-enumerate from stock PC mode", the check 1.29 also failed once. A rerun passed all 12.

**On a deck (2026-12-03): POM 2 mounted and 23 reads were served, then a reply stalled ("cannot access library"); superseded by 1.35.** Keep the original v1.13 update for recovery.
