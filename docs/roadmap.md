# USBdjLink roadmap

Two physical CDJ-850s have loaded tracks from the bridge. The bench work now needs matched USB-A and USB-B timings and recordings of concurrent playback. The larger goal is for an 850 on USB-B and a player on Ethernet to browse shared media and exchange sync timing through the computer.

## Status as of 4 December 2026

| Capability | Evidence | Still open |
| --- | --- | --- |
| Native browsing and playback over USB-B | Both physical 850s on 1.38 loaded and played a bridge-hosted export in a first pass. The operator reported somewhat slower loads than USB-A. A prior 1.37 run had slow loads and warbled audio. [1.38 build notes](https://github.com/FruityLemonade/cdj-850-mods/blob/main/docs/usbb-link-builds/cdj850-1.38-experimental-usbb-link/BUILD.md) | Matched USB-A and USB-B timings, recorded audio and the full single-deck recovery checklist. Two of three 1.38 emulator runs passed and one timed out during re-enumeration. |
| Shared computer media | On 4 December, one release bridge served two physical 1.38 decks. Each read the shared export, and the operator confirmed GRID128 at 128 BPM and GRID124 at 124 BPM from separate exports. The bridge reported zero read/write errors or resends during those loads and later opened a fresh session after one deck detached. The current bridge shares saved cues, loops, and played markers; memory cues and loops are also written to the track's ANLZ on a writable source. The emulator check restarts the bridge and reloads the persisted cues. [1.40 build notes](https://github.com/FruityLemonade/cdj-850-mods/blob/main/docs/usbb-link-builds/cdj850-1.40-experimental-usbb-link/BUILD.md) | Persisted cue edits on physical decks and physical stick write-back, concurrent audio recording, source removal and reinsertion on physical selectors, and playback after a deck reconnects. Automatic stick detection targets macOS, FAT media with 512-byte sectors, and legacy Device Library exports. [Supported media](../README.md#libraries-the-bridge-can-serve) |
| USB timing and sync | The 1.39 update builds and validates with Phase display, Tempo Sync, Beat Sync, quantized Play, and automatic master handoff. Its two-deck phase display passed in QEMU. In earlier emulator runs, median settled beat error was 0.033 beat over the final 1.5 seconds, an off-beat Play started within 0.092 beat of the master, and handoff passed on pause and natural track end. [1.39 build](https://github.com/FruityLemonade/cdj-850-mods/blob/main/docs/usbb-link-builds/cdj850-1.39-experimental-usbb-link/BUILD.md) · [Two-deck checks](../README.md#beat-sync) | Audible timing and handoff on physical decks. Three or more physical decks: every deck in sync follows the master, so far checked in unit tests and with three emulated decks. [Role handling](../src/phase.rs) |
| LAN media and timing | `--lan` lists LAN players' USB and SD media in the 850 selector: the bridge reads each slot over NFS and serves the files `export.pdb` names as a read-only FAT32 volume. In the emulator, against a loopback NFS server built from [prolink](https://github.com/usr-ein/prolink) `ae895ad`, a deck loaded and played GRID128 for 10 s with zero link errors, sought back to the track start, returned to an empty selector when the stick was ejected, and played again after reinsertion. [LAN check](../tools/check_usbb_lan.py) · [Usage](../README.md#browse-a-lan-players-stick) | Discovery and NFS reads against a physical player (the first planned peer is an original CDJ-2000 or an XDJ-1000), load times over a real network, and the player-number label. LAN export serving and mixed-deck timing remain open. |

The 850 switches one USB controller between its top USB-A and rear USB-B ports. Live sharing of a stick in that same 850's top port would require a second hardware data path. The roadmap uses sticks connected to the computer or to an Ethernet-linked player. [Playback design](how-it-works.md#design-for-playback-over-usb-b)

## Phase 1 — Qualify playback on one physical CDJ-850

Compare USB-A and USB-B on the same deck with the same export. Measure load and cue times, check waveform and grid BPM, record sustained playback, exercise seeks, and interrupt a track load.

**Exit when** repeated runs produce clean audio, the expected track and cue position, and a working remount without rebooting. Retain the timing comparison, audio, and bridge log. [Run the checklist](cdj850-phase-1-checklist.md)

## Phase 2 — Qualify shared media on two physical 850s

Play from one export on both decks. Load and seek on one while recording the other. Repeat with separate exports, remove and reinsert a computer stick, then disconnect and rejoin one deck.

**Exit when** loading or disconnecting one deck leaves the other's audio uninterrupted, both selectors reflect source removal and reinsertion, both decks see memory cue, loop and played-marker changes on the shared export, and saved memory cues and loops survive a bridge restart and appear when the medium is used on USB-A. On a writable image the source changes only in the track's ANLZ; a read-only source stays identical. [Run the checklist](cdj850-phase-2-checklist.md) · [Shared-library behavior](../README.md#share-a-library-across-decks)

## Phase 3 — Qualify two-deck sync and settle master controls

Record both deck outputs into the same audio interface. Measure settled beat alignment, start accuracy, and fader pickup separately. Exercise variable grids, cueing, jogging, loops, and master pause, track end, and disconnect. Use the physical results to decide whether to add an explicit **Set Master** control.

**Exit when** the measurements establish audible timing under load, the decks agree on master ownership, and handoff preserves playback speed. The proposed initial target is a 95th-percentile absolute offset of 27 ms or less after lock. Record quantized-start accuracy separately. [Run the checklist](cdj850-phase-3-checklist.md) · [Current sync behavior](../README.md#beat-sync)

## Phase 4 — Browse a LAN player's stick on the 850

Start with one Ethernet-linked player and one USB-connected 850. Discover the player and its media, show the source by name in the 850 selector, and supply its library, analysis, and seekable audio. This work can proceed alongside Phases 2 and 3 once Phase 1 passes.

**Exit when** the 850 can select the remote stick, open a playlist, load, play, cue, and seek a track. Ejecting the remote stick removes the source cleanly. [Selector scope](usb-link-mode-handoff.md#what-the-user-asked-for)

**Status, 6 December 2026:** implemented in the bridge with no firmware change, and checked in the emulator against a loopback NFS server: select, load, play, seek with TRACK SEARCH, eject and reinsert pass. Still open: a physical player and discovery on a real network, opening a playlist and calling memory cues on the remote stick (the test stick has no memory cues), and load times over Ethernet.

## Phase 5 — Serve LAN players and exchange sync timing

Advertise a computer-hosted export to a LAN player. Then have the 850 follow a LAN master, lead through the bridge, and hand the role back.

**Exit when** a LAN deck and a USB-connected 850 can use the computer export at the same time. In a separate mixed-deck timing run, both players agree on the master, maintain measured alignment, and recover when either player leaves. [LAN integration plan](how-it-works.md#open-source-components-and-prior-work)

**Status, 6 December 2026:** started. [What full integration needs](pro-dj-link-integration.md) lists the gaps found in prolink, dysentery and beat-link, and the order of work (5a–5f).
