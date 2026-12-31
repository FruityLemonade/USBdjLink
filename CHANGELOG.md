# Changelog

All notable changes to USBdjLink are documented in this file.

## 0.4.1 — 2026-12-31

**The new sync has not run on real hardware yet**, neither on real decks nor with a real Pro DJ Link player. It was checked with emulated CDJ-850s and a simulated network player. Passing the master between two CDJ-850s worked on real decks in 0.2.0, but the code behind it has changed since. If something is off, go back to [0.3.0](https://github.com/FruityLemonade/USBdjLink/releases/tag/v0.3.0) and please open an issue.

### Added
- **Key marks in the track list:** the bridge tells each deck the key of the track on the master deck, so the CDJ-850 can mark the tracks that mix with it. With MASTER TEMPO off, the shift from the tempo counts. While no deck is master, there are no marks. It needs CDJ-850 firmware development 1.67 or later on both decks, and has only run with emulated decks so far.
- **Nudging the master:** nudging the jog wheel's rim on the master switches the decks following it in Beat Sync to Tempo Sync. It needs CDJ-850 firmware development 1.77 or normal 1.76, or later, on the decks, and has not run on real decks yet.
- **Any number of decks in sync:** every deck with sync on follows the master. Before, one deck could follow and the next one showed `PEER SYNC ON`. When the master stops, one playing follower takes over and the others follow it. The decks need no new firmware for it.
- **Sync with Pro DJ Link players:** with `--lan-deck-address`, the master role passes between the CDJ-850s and the players on the network, with the MASTER button on either side or when the master stops. Each 850 also tells the network which track it has loaded, and the first deck to play becomes master.

### Changed
- **The first deck to play becomes master**, also between two CDJ-850s with no network player. Before, there was no master until someone set one or a deck asked to sync.
- **One History per set and drive:** a drive that is unplugged and plugged in again goes on in the `HISTORY nnn` it already has. Restarting the bridge still begins a new one.
- `--lan-deck-address` alone is enough to follow a master on the network; `--lan-serve` is no longer needed for that.
- An address for `--lan-deck-address` has to be lower than the computer's own. With a higher one the 850 could never get a player number; the bridge now says so.

### Fixed
- **`E-8306` on tracks with a dash or an accent in the file name:** Linux, on a Raspberry Pi above all, mounts FAT sticks so that it lists characters such as `–`, `é` or `ø` as `?`. The bridge passed that name on, and the deck did not find the track, although it played from the stick directly. The bridge now takes the real names from the stick's `export.pdb`. Two files in one folder whose names differ only in such characters can't be told apart; the bridge says so, and mounting the stick with the option `utf8` helps.
- **Large drives:** drives served from their files, which on Linux and Windows is every drive, looked completely full to the deck when they held more than about 2 GB. A deck that wanted to store something then searched the whole drive for room, and nothing else loaded meanwhile.
- A file that cannot be read for a moment is opened again and read up to twice more before the deck gets an error, and the bridge prints which file it was.
- **The same History twice:** a deck that joined after another had played listed the shared `HISTORY nnn` and one of its own with the same tracks. It now uses the shared one. It needs CDJ-850 firmware development 1.79 or normal 1.78, or later.
- With `--lan-serve` and `--lan-deck-address` together, the bridge could take its own 850 for another player's master.

## 0.3.0 — 2026-12-30

### Added
- **CDJ-350:** the bridge accepts the CDJ-350 (USB product `0x0156`) and names the player's model. It needs CDJ-350 firmware Experimental 1.25 or later. Sync is **BPM LOCK** + **TEMPO RANGE**, the master is **BPM LOCK** + **MASTER TEMPO**, and holding **USB STOP** ejects a stick, as on the CDJ-850. Checked with two emulated CDJ-350s, not on a real one yet.
- **CDJ-350, stacked waveforms:** the bridge passes each deck's waveform and place in the track to the other deck, for the CDJ-350's stacked phase meter. CDJ-850s don't use it.

## 0.2.0 — 2026-12-30

Tested on real CDJ-850s together with CDJ-850 firmware **1.60** (development) and **1.61** (normal).

### Added
- **Version reporting:** prints `USBdjLink 0.2.0` at startup and supports `--version`.
- **Master role claim and handoff:** a playing deck can claim the sync master role or pass it to the other playing deck (`BEAT SELECT + MASTER TEMPO`). The old master is offered the follower role without a jump (older firmware ignores the offer and keeps playing).
- **Master lamp coordination:** pairs with the firmware update that lights **PC** alongside **USB** on the sync master.
- **Checks and docs:** added `tools/check_usbb_master.py` and documented quantized late `PLAY` presses (`tools/check_usbb_sync_transport.py`), the `normal`/`development` patcher build names, and USB-link-only phase meter display.

### Fixed
- **Tempo Sync master handoff:** stopping the master in Tempo Sync now hands over the master role, matching Beat Sync.
- **Sync across track loads:** a follower waiting at its cue now receives the master's next track instead of staying stuck on the previous one.
