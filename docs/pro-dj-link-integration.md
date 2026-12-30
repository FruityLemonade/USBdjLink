# Pro DJ Link integration: what Phase 5 needs

This note records what the published reverse-engineering work covers, what the bridge already does, and what is left before a USB-connected CDJ-850 behaves as a full member of a Pro DJ Link network. It was written on 6 December 2026 as the start of [Phase 5](roadmap.md#phase-5--serve-lan-players-and-exchange-sync-timing).

## Sources studied

| Source | What it is | Use to us |
| --- | --- | --- |
| [prolink](https://github.com/usr-ein/prolink) `ae895ad` (Rust, GPL-3.0) | Consumes **and serves**: virtual CDJ, NFS and dbserver clients and servers, beat and status codecs, a monitor. Built from 37 captures of two CDJ-2000NXS on 1.44, 805 tests, with a work log per hardware finding. | Already a dependency (`--lan`). Its serve side has loaded and played on real CDJ-2000NXS. The main building block for Phase 5. |
| [dysentery](https://github.com/Deep-Symmetry/dysentery) protocol analysis | The reference packet-by-packet description: startup and number claims, status, beats, sync and master handoff, media queries, dbserver, load commands, mixer integration, CDJ-3000 variants. | Packet layouts that prolink has not modelled (sync control, load track, fader start, CDJ-3000 templates). |
| [beat-link](https://github.com/Deep-Symmetry/beat-link) (Java) | The most complete *active* client: sends status and beats, becomes tempo master with the `0x26` request, sends Sync on/off, load-track, fader-start and on-air commands, reads CDJ-3000 precise position, poses as rekordbox for all-in-one units. | Reference behaviour for the control packets prolink does not send. |
| [crate-digger](https://github.com/Deep-Symmetry/crate-digger) (Java) | `export.pdb` and ANLZ parsing, NFS client, and Device Library Plus (`exportLibrary.db`) access. | Confirms that newer exports carry an SQLite library beside `export.pdb`. |
| [prolink-connect](https://github.com/evanpurkhiser/prolink-connect) (TypeScript), [python-prodj-link](https://github.com/flesniak/python-prodj-link) | Earlier consumers: virtual CDJ, remote database, NFS. | Nothing beyond the three above; useful only as cross-checks. |

## Ports and roles

| Port | Transport | Carries |
| --- | --- | --- |
| UDP 50000 | broadcast | announcement, number claim (1–4, or 1–6 with CDJ-3000 templates), keep-alive, channel conflict |
| UDP 50001 | broadcast and unicast | beat packets (broadcast), master request `0x26` and response `0x27`, sync and master control `0x2a`, fader start, on-air, CDJ-3000 precise position (about every 30 ms) |
| UDP 50002 | **unicast to announced peers** | CDJ status (play state, loaded track, pitch, BPM, master `0x9e`, yield `0x9f`), media query and response, load-track command, settings |
| UDP 111, 2049, 48276 | unicast | portmap, nfsd and mountd: the audio and analysis files |
| TCP 12523, 1051 | unicast | dbserver: the LINK browse menus, metadata, analysis, Tag List |

## What a LAN deck needs from the bridge

### 1. Serve the computer's exports to LAN players

A CDJ lists a remote source only if the device holding it does all of the following (prolink `docs/PROTOCOL.md` §6, each learned on hardware):

1. Claims a device number **1–4**. A device on any other number is accepted and then never browsed.
2. Unicasts status to every peer every 200 ms, with the slot state set.
3. Answers media queries with true track and playlist counts.
4. Serves a portmapper on **UDP 111**, then mountd and nfsd. Without the portmapper a deck retries forever and never lists the source. macOS (since 10.14) lets an ordinary user bind ports below 1024 on all addresses, so the bridge needs no root for this; Linux needs root or `CAP_NET_BIND_SERVICE`.
5. Answers the port query on 12523, then dbserver, and never answers an unknown request with an error.
6. Ejects in order (`0x02`, `0x03`, `0x04`) before going away, so readers unmount.

prolink's `VirtualPlayer` does all six and accepts media hot-plug. **Gap:** `Medium::open` takes a mounted directory. The bridge's drives are either macOS volumes (works as is) or disk images read through our FAT layer (needs a VFS adapter or a read-only mount of the image).

**Known gaps on prolink's serve side:** the key-matching indicator does not light on a deck browsing it (open, `work_log/028`), and every hardware result so far is on the CDJ-2000NXS. Its Tag List is kept per browsing deck and in memory; ours is shared per drive and written to the export, so the bridge must answer `0x3002` and `0x100f` from its own Tag List rather than prolink's.

### 2. Put each 850 on the network as a player

Each USB-connected 850 should appear to LAN decks as a player with a number, a status stream and a beat stream. The bridge already holds what is needed: for each deck every 32 ms, the bar phase, beat period, BPM and the playing, sync and master flags (`src/phase.rs`).

| Field | Source in the bridge | prolink support |
| --- | --- | --- |
| Beat packets on each beat (BPM, pitch, beat in bar, next-beat timings) | phase samples | `VirtualCdj::set_playback` projects a position forward and emits beats |
| Status: playing, synced, master, on-air, pitch, BPM | phase flags | status emitter; `set_synced`, `set_tempo_master` |
| Status: loaded track (device, slot, rekordbox ID) | the track the 850 loaded from a bridge drive | `set_loaded_track` |
| Bar alignment | the 850's own grid, so downbeats are real | prolink counts bars from beat 1 by convention, so we must pass the 850's beat number rather than let it count |

**Several identities on one host** (decided: one alias per 850; see the 5c design below). Two 850s need two device numbers, but everything else on the network keys on IP: status is unicast to an address, `0x26` is sent to the master's address, dbserver and NFS belong to the address that owns a slot. Neither prolink nor beat-link runs two players from one address, and no capture shows how a deck treats two numbers on one IP. Options, in order of preference:

1. One IP alias per 850 on the LAN interface (`ifconfig en0 alias 169.254.x.y`), each with its own `VirtualCdj`. Clean on the wire. Needs root, and macOS must route each socket out the right source address.
2. One identity for the bridge (the media server and the master proxy), and the 850s visible only through it. Simple, but LAN decks would see one player where there are two.

This needs a capture with two numbers on one address before choosing.

**Device-number budget.** Older players browse only 1–4. Two 850s and two LAN decks fill it. Six players need CDJ-3000 claim and keep-alive templates (byte `0x21` and byte `0x35` differ, and the wrong value kicks a 3000 on 5 or 6 off the network).

### 3. Exchange the tempo master

| Step | Wire | prolink | Work |
| --- | --- | --- | --- |
| A LAN deck becomes master while an 850 is master | `0x26` arrives at the bridge; answer `0x27`, set `0x9f`, drop `0x9e` when the new master claims | `yield_tempo_master` | wire it to the 850's handoff in `phase.rs` |
| An 850 presses MASTER while a LAN deck is master | send `0x26` to the LAN master, wait for `0x27` and its `0x9f`, then claim | **not implemented** (prolink notes the beat port is held by the monitor) | add it; beat-link `becomeTempoMaster` is the reference |
| Unsolicited handoff: a stopped master names a synced, playing deck in `0x9f` | status only | read side done | take over when `0x9f` names one of our numbers |
| A LAN master's tempo and phase drive a synced 850 | beat packets (and precise position from a CDJ-3000) | `Monitor` | feed them to `phase.rs` as a master sample, at the 850's 32 ms rate |
| The 850's sync state shown and set from the network | flag bit 4; `0x2a` with `0x10` and `0x20` | flag only; `0x2a` not modelled | add `0x2a` receive so a DJM touchscreen can toggle sync on an 850 |
| A mixer as master | mixer status packets carry the master flag and BPM | monitor reads them | treat a DJM master as a tempo-only master (no beat grid) |

Two details matter for timing: a synced follower's pitch field holds `bpm × pitch` equal to the master's, not its fader position, and both decks claim master for about 80 ms during a handoff, so master changes must be read from `0x9f` and `0x9e` together.

### 4. Lower priority

- **Load-track command** (`0x19` on 50002): lets rekordbox or a LAN deck tell an 850 to load a track. The 850 has no firmware hook for this yet.
- **Fader start and on-air** from a DJM: could start and stop an 850 and light its on-air state.
- **CDJ-3000 precise position** sent by us, so 3000 followers lock tighter.
- **Device Library Plus.** Newer rekordbox exports include an SQLite `exportLibrary.db`. CDJ-3000-era decks and the Opus Quad can use it instead of `export.pdb`. The bridge reads and serves only `export.pdb`.
- **All-in-one units** (XDJ-XZ, XDJ-RX, Opus Quad): they do not broadcast media slot packets, defend their numbers badly on the laptop port, and some accept load commands only from rekordbox. Out of scope until someone has one.

## Testing

- **No hardware:** prolink's own clients against our servers over loopback (as `tools/check_usbb_lan.py` already does for NFS), and prolink's committed capture corpus for codec checks. The cdj-nxs2 emulator runs the 850 and 400, not a networked NXS-class deck, so emulator runs can check the 850 side of a handoff but not a LAN deck's reaction.
- **Hardware:** one Ethernet player (CDJ-2000 or later) and one 850 on USB-B, with a capture taken through a mirror port so deck-to-bridge unicast is recorded. Verify the tap shows port 2049 and 50002 unicast before trusting it.

## Status of 5a (6 December 2026)

- `link --lan-serve` starts a prolink `VirtualPlayer` in the bridge, claims a number in 1–4, and offers the first two drives that have a folder behind them (folder exports and macOS sticks) as its USB and SD slots. Sticks are offered and withdrawn as they come and go. Disk-image drives are not offered yet (5f).
- `tools/check_lan_serve.py EXPORT_FOLDER` runs the bridge on loopback (`--lan-interface lo0`, a test-only interface with a made-up MAC, so nothing reaches a real network) and drives it with `examples/lan_client.rs`, which is built from prolink's own dbserver and NFS clients. It passes: the root menu, the track list, metadata and track info (path and size) come back, and `export.pdb` is read whole over NFS.
- **Not yet verified:** discovery, status and media queries with a real or emulated deck, and a deck loading and playing from the bridge. The CDJ-2000NXS2 emulator (cdj850-emu fork, firmware 1.87) boots, loads from its own stick, takes a DHCP lease on its QEMU multicast segment and completes the number claim (`0x0a`, `0x00`, `0x02`, `0x04`, then `0x06` keep-alives). On a network where host multicast does not loop back on the default interface, the segment has to be pinned to loopback (`-netdev socket,mcast=…,localaddr=127.0.0.1`, and the helper scripts joined on `127.0.0.1`). The segment carries raw Ethernet frames, so it still cannot reach the bridge's host sockets; joining it to the host needs vmnet, which needs root (`socket_vmnet` installed once, or `sudo` per run).
- **Tag List:** prolink keeps its server's Tag List in a private per-deck store (`serve/dbserver.rs`, `TagLists`) with no hook, so a LAN deck's tags stay in prolink and the 850s' shared list is not shown to LAN decks. Answering `TAG_LIST_ADD`, `TAG_LIST_CLEAR` and `MENU_TAG_LIST` from the bridge needs a change to prolink: a tag-store trait passed through `VirtualPlayerConfig`, or a patched fork pinned in `Cargo.toml`.

## Status of 5d (6 December 2026)

- With `--lan-serve`, the bridge's own player watches the network (prolink `Monitor` with status, since who is master is only in unicast status). The tempo master's beat packets become a pseudo-deck in `src/phase.rs`: its tempo, and its place in the bar from the beat number, carried between beats for up to two beat periods.
- A LAN tempo master outranks a master among the 850s, because the network has one master and the 850s cannot claim it there until 5c and 5e. When the LAN master stops sending beats, gives up master, or goes away, the usual handoff applies: a synced 850 that is playing takes over, and one in Tempo Sync keeps the tempo it had.
- Checks: unit tests in `src/phase.rs`; `tools/check_usbb_lan_master.py` (one emulated 850 and `examples/lan_master.rs`, a fake 128 BPM master on loopback) passes all three steps: the bridge takes the master, a 124 BPM deck in Tempo Sync plays at 128 BPM, and it keeps that tempo after the master stops.
- **Not yet verified:** Beat Sync phase alignment against a LAN master in the emulator (unit-tested only), and any real or emulated LAN deck. Network delay is not compensated; on one switch it is well under a millisecond.

## Design of 5c: one player per 850 (6 December 2026)

Chosen over a single bridge identity: LAN decks see each 850 as its own player, with its own number, status and beats, on its own address.

- **Addresses.** One IP alias per 850 on the LAN interface (`ifconfig en0 alias A.B.C.D netmask 255.255.255.255`), plus the bridge's own player on the primary address. Aliases need root, once per boot; the bridge does not run `sudo`. For loopback tests: `sudo ifconfig lo0 alias 127.0.0.2` (and `.3`). macOS has only `127.0.0.1` on `lo0` by default.
- **Per identity:** a prolink `Interface` with the alias address and a made-up, locally administered MAC (`02:…`), its own `Discovery` (so it claims its own number) and its own `VirtualCdj`. Distinct MACs are required: prolink's discovery ignores its own MAC, so identities sharing one would hide each other.
- **Sockets.** prolink sends status (`virtual_cdj.rs` 1058) and beats (1131) from a socket bound at `interface.ip`, so those leave from the alias. The keep-alive leaves from the discovery socket at `0.0.0.0:50000`, so the source address is the primary one; the payload carries the alias. Decks key on the payload address as far as the studied sources show; **5b must confirm this.** The status **receive** socket binds `0.0.0.0:50002` (545). With several identities in one process, unicast status for one alias could land on another identity's socket. On macOS a socket bound to a specific address takes all unicast to that address over a `0.0.0.0` socket on the same port, in either bind order (checked on loopback), so the fix is to bind that socket at `interface.ip`. That is a small prolink change, kept as a local patch (`[patch]` in `Cargo.toml`) until it can go upstream; it matters for 5e (`0x26` requests), not for announcing.
- **State.** `Peers::states()` in `src/phase.rs` gives, for each 850 session: playing, synced (Beat Sync armed or Tempo Sync following), master (only when no LAN master outranks it), effective BPM and place in the bar while its clock is fresh. `Announced` in `src/lan.rs` turns that into prolink's `Playback`. The 850 reports its effective tempo only, so pitch stays at unity and the track tempo carries the fader. prolink counts beats from the start of a track; the 850 reports only its place in the bar, so the bridge counts bars itself. The beat within the bar is the 850's own, so downbeats line up; the bar number does not match the track's. Both are unit-tested.
- **Loaded track.** Not announced yet. Status needs the source player, slot and rekordbox ID; the phase reply's track number is not a rekordbox ID. The shared-metadata exchange (type 3) already carries the loaded rekordbox ID, and the drive a deck reads from maps to the bridge's served slot, so this can be filled from there.
- **Number budget.** Two 850s plus the bridge's own player take three numbers in 1–4. The bridge's own player is only needed while it serves media; without `--lan-serve` the 850s can take 1–4 with LAN decks.
- **Wiring.** `link --lan-deck-address IP[,IP]` gives each 850 session the next free address, in order of arrival, and starts its player there (prolink `Discovery` and `VirtualCdj` named `CDJ-850`, claiming any number in 1–4). Every 32 ms it puts `Peers::states()` on that player; when the session ends the player is dropped and its address freed. More 850s than addresses stay off the LAN. An address that is not on the interface is reported once and retried every 5 s, so an alias can be added while the bridge runs.
- **prolink patch.** `patches/0001-Bind-the-status-receive-socket-at-the-interface-addr.patch` binds the status receive socket at the player's address. It is applied in a local clone at `../prolink` and used through `.cargo/config.toml` (ignored by git), which also rewrites the prolink entries in `Cargo.lock` to path sources: do not commit that lock change. The patch stops the player from receiving status broadcast to 50002; every captured status packet was unicast.
- **Checked on loopback** (one emulated 850, no root): with `--lan-deck-address 127.0.0.1` the 850 joins as player 4 at `127.0.0.1`; with `127.0.0.2`, which is not on `lo0`, the bridge reports that the address cannot be bound. macOS does not deliver broadcasts on `lo0`, so beats and keep-alives cannot be observed there.
- **Left to verify:** with `sudo ifconfig lo0 alias 127.0.0.2` and `.3`, two 850s as two players, and status and beats as a LAN deck reads them (an observer on another alias, or the NXS2 emulator once it is joined to the host). Then 5b on hardware.

## Status of 5c, 5d and 5e (30 December 2026)

This replaces the parts of the sections above that differ. `sync_with_lan` in `src/lan.rs` now runs the 850s' players and follows the LAN master in one place.

- **Followers.** Every synced 850 follows the master, on the LAN or among the 850s.
- **Following a LAN master** needs an announced player of ours, so `--lan-serve` or `--lan-deck-address`. `--lan` alone only listens and cannot learn who is master.
- **Whose master.** The bridge hears its own players' packets. Their numbers are left out before it looks for a LAN master.
- **Handoff.** An 850's claim sends `0x26` to the holder and takes the role when the holder names that 850 in `0x9f`. A `0x26` from a player is answered with `0x27` and `0x9f`. A master that stops names the next one, in both directions. An 850 keeps naming its successor for at least 100 ms and gives up after 1 s.
- **First master.** With other players on the network and no master, a playing 850 becomes master.
- **Loaded track.** The rekordbox ID comes from the shared-metadata exchange, about once a second. The source is the bridge's served slot or the LAN player's slot. A drive that is not on the network is announced as the 850's own USB slot, which other players cannot browse.
- **Addresses.** An 850's address must be lower than the computer's. prolink sends the final number claim from the computer's own address and hears it back; it lets the lower address win, so with a higher alias an 850 loses every number to itself.
- **Status sockets.** Without `patches/0001`, unicast status and `0x26` for one of our players can arrive at another. Each player therefore has its own monitor, and the bridge combines what they hear. Media queries are not covered by this, so using `--lan-serve` and `--lan-deck-address` together still wants the patch.
- **Checked** with `tools/check_lan_sync.sh`: two 850s with made-up reports and a prolink player in another network namespace on Linux. **Not checked:** a real player, macOS, the emulated firmware's side of a LAN handoff.
- **Open:** `0x2a`, pitch (still sent as 0% with the effective tempo as the track tempo), a mixer as master, and the sync counter some documents describe.

## Proposed order

1. **5a Serve:** run a `VirtualPlayer` in the bridge with `--lan-serve`, mount the bridge's macOS-volume drives on it, and answer the Tag List from the bridge's shared list. Exit: a LAN deck browses, loads and plays a computer export while an 850 plays from the same drive.
2. **5b Capture:** two device numbers on one IP versus IP aliases, against a real deck. Decide the identity model.
3. **5c Announce the 850s:** status and beat packets from `phase.rs`, with the loaded track pointing at the served drive.
4. **5d Follow a LAN master:** LAN beats into `phase.rs`; the 850 follows a CDJ master.
5. **5e Hand off both ways:** answer `0x26`, send `0x26`, unsolicited handoff, `0x2a`. Exit: the mixed-deck timing run in the roadmap.
6. **5f Images and newer gear:** VFS over disk-image drives, CDJ-3000 templates and precise position, Device Library Plus.
