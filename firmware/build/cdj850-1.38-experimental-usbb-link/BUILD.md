# CDJ-850 1.38 update: Experimental build + usbb_link (link pipes hidden from the stock handler)

Same mods and recipe as `../cdj850-1.27-experimental-usbb-link/BUILD.md`, with `--version 1.38`. On 1.37 the library opened, but tracks loaded slowly and played warbled.

Likely cause: the stock USB interrupt handler (0x0C10D298) runs after the link's own code. It sees a pipe's BRDY bit when a packet arrives during the interrupt, and for a pipe that has no transfer of its own it stops the pipe. That clears pipe 4's BRDYENB bit, which matches 1.36's state dump. From then on, each 64-byte link packet waited for the 1 ms poll, which caps the link at about 64 KB/s. The 1.37 guard put the pipe back, but only on the next poll.

1.38:
- clears the link pipes' BRDYENB bits around the call to the stock handler and restores them afterwards, so the stock handler never sees them;
- reads up to 8 OUT packets per poll, not one.

SHA-256 of `C850MAIN.UPD`: `cfa83fca646f4e8a10d152463d14a82206311eaa7fba93d862678d2283cd6f4a`

The validator passed ("all checks passed"). `tools/check_usbb_link.py` passed all 12 checks on two of three runs. On the third it timed out at the re-enumeration step after 9 passes, the same flake seen with 1.34.

On 4 December 2026, the operator reported two decks on 1.38 loading and playing a bridge-hosted export. In the follow-up transport check, one release bridge connected to both decks and served shared and separate exports without read/write errors or resends during the loads. The operator reported somewhat slower loads than USB-A. Matched load timings and recorded audio are pending. [Roadmap](../../../docs/roadmap.md)
