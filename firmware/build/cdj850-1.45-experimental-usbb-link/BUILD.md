# CDJ-850 1.45 — Experimental + USB link

`C850MAIN.UPD` was built from the original Pioneer 1.13 update with the Experimental + USB link selections and validated by the patcher.

SHA-256 `64b1f8f827eb2824ec191f8e2e00773c732b42aaea1e850377f80cd03e5f4456`

Aims at faster loads and fewer buffering stalls on top of 1.44. Both link pipes are now double-buffered: the computer can send the next 64-byte packet while the deck reads the last one, instead of being refused until the deck has caught up. The deck also reads every packet already waiting behind one FIFO switch, and fills both outgoing buffers. See "Load speed" in `docs/cdj850-block-layer.md`. Payload end is `0x0DE7248C`.

QEMU (an emulator whose host now sends up to 19 OUT packets a 1 ms tick and models double-buffered receive): `check_usbb_link.py` passed all 12 checks, `check_usbb_tag_list.py` all 4, and `check_usbb_lan.py` all 5. The load key to playback took 973 guest ms against 1,166 for 1.44's source. All 51 bridge unit tests passed. Physical verification is pending: if the link fails to mount or stalls, go back to 1.44 and report the bridge log.
