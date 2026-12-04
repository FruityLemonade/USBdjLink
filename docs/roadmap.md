# USBdjLink roadmap

The next milestone is one physical CDJ-850 reliably playing a computer-hosted rekordbox export. The larger goal is for an 850 on USB-B and a player on Ethernet to browse shared media and exchange sync timing through the computer. Start with the [Phase 1 bench checklist](cdj850-phase-1-checklist.md).

## Status as of 4 December 2026

| Capability | Evidence | Still open |
| --- | --- | --- |
| Native browsing and playback over USB-B | QEMU played tracks from two named exports and returned to USB-A. A physical 850 opened the rekordbox library on 1.37, but tracks loaded slowly and audio warbled. [Selector results](cdj850-block-layer.md#usb-b-drive-selector) | The 1.38 throughput change has no recorded hardware result. Two of three emulator runs passed. The third timed out during USB re-enumeration. [1.38 build notes](../firmware/build/cdj850-1.38-experimental-usbb-link/BUILD.md) |
| Shared computer media | One bridge serves up to eight sources, with private temporary writes per deck. Emulator checks covered removal and reinsertion. [Catalogue and hotplug results](cdj850-block-layer.md#usb-b-drive-selector) | Concurrent physical playback and recovery when a stick or deck leaves. Automatic stick detection currently targets macOS, FAT volumes with 512-byte sectors, and legacy Device Library exports. [Supported media](../README.md#serve-flash-drives-directly-on-macos) |
| USB timing and sync | Phase display, Tempo Sync, Beat Sync, quantized Play, and automatic master handoff exist in the working tree. In two-deck emulator runs, median settled beat error was 0.033 beat over the final 1.5 seconds, an off-beat Play started within 0.092 beat of the master, and handoff passed on pause and natural track end. [Two-deck checks](../README.md#align-beats-on-two-cdj-850s) | Audible timing and handoff on physical decks. The bridge currently grants one follower at a time. Explicit **Set Master** remains a proposed control. [Role handling](../src/phase.rs) |
| LAN media and timing | The original selector design reserved network players for a later phase. [Original handoff](usb-link-mode-handoff.md#decisions-the-user-made) | Discover and read a LAN player's media, advertise a computer export to LAN players, and exchange timing and master ownership across USB and LAN. [LAN roadmap](../README.md#open-source-components-and-prior-work) |

The 850 switches one USB controller between its top USB-A and rear USB-B ports. Live sharing of a stick in that same 850's top port would require a second hardware data path. The roadmap uses sticks connected to the computer or to an Ethernet-linked player. [Playback design](../README.md#design-for-playback-over-usb-b)

## Phase 1 — Qualify playback on one physical CDJ-850

Compare USB-A and USB-B on the same deck with the same export. Measure load and cue times, check waveform and grid BPM, record sustained playback, exercise seeks, and interrupt a track load.

**Exit when** repeated runs produce clean audio, the expected track and cue position, and a working remount without rebooting. Retain the timing comparison, audio, and bridge log. [Run the checklist](cdj850-phase-1-checklist.md)

## Phase 2 — Qualify shared media on two physical 850s

Play from one export on both decks. Load and seek on one while recording the other. Repeat with separate exports, remove and reinsert a computer stick, then disconnect and rejoin one deck.

**Exit when** loading or disconnecting one deck leaves the other's audio uninterrupted, both selectors reflect source removal and reinsertion, and each deck's temporary writes stay private. [Shared-library behavior](../README.md#share-a-library-across-usb-connected-cdj-850s)

## Phase 3 — Qualify two-deck sync and settle master controls

Record both deck outputs into the same audio interface. Measure settled beat alignment, start accuracy, and fader pickup separately. Exercise variable grids, cueing, jogging, loops, and master pause, track end, and disconnect. Use the physical results to decide whether to add an explicit **Set Master** control.

**Exit when** the measurements establish audible timing under load, the decks agree on master ownership, and handoff preserves playback speed. The proposed initial target is a 95th-percentile absolute offset of 27 ms or less after lock. Record quantized-start accuracy separately. [Current sync behavior](../README.md#align-beats-on-two-cdj-850s)

## Phase 4 — Browse a LAN player's stick on the 850

Start with one Ethernet-linked player and one USB-connected 850. Discover the player and its media, show the source by name in the 850 selector, and supply its library, analysis, and seekable audio. This work can proceed alongside Phases 2 and 3 once Phase 1 passes.

**Exit when** the 850 can select the remote stick, open a playlist, load, play, cue, and seek a track. Ejecting the remote stick removes the source cleanly. [Selector scope](usb-link-mode-handoff.md#what-the-user-asked-for)

## Phase 5 — Serve LAN players and exchange sync timing

Advertise a computer-hosted export to a LAN player. Then have the 850 follow a LAN master, lead through the bridge, and hand the role back.

**Exit when** a LAN deck and a USB-connected 850 can use the computer export at the same time. In a separate mixed-deck timing run, both players agree on the master, maintain measured alignment, and recover when either player leaves. [LAN integration plan](../README.md#open-source-components-and-prior-work)
