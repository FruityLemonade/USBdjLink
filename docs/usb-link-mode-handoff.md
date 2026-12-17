# Handoff: USB+PC link mode with a drive-select level

The drive selector is implemented for CDJ-850 MAIN 1.13. The list uses the stock three-row text serializer, and each selected export opens in the stock rekordbox browser. The bridge supplies the list over bulk USB and keeps an overlay per export. A bridge restart refreshes the list and detaches the old volume. See the [README](emulator-and-tests.md#play-an-export-over-the-rear-usb-b-port) for the build and emulator check and the [block layer notes](cdj850-block-layer.md#usb-b-drive-selector) for the implementation and wire protocol. Physical USB-B testing remains open.

The original design handoff follows.

## What the user asked for

1. **Activation.** Press **USB** and **PC** together to enter USB link mode.
2. **Browse.** It opens a browse menu like the normal USB one. The first level picks a drive or player, like **SOURCE** on newer CDJs. Picking an entry mounts it, and the stock rekordbox browse (ARTIST, ALBUM, TRACK, PLAYLIST, ...) follows. BACK at that root should return to the drive list.

## Decisions the user made

- **List contents:** computer drives only for now. The bridge serves several exports, each listed by name. Other players over PRO DJ LINK come later, so keep the list generic: an entry has a kind, a name and a source.
- **Start:** the combo only. Remove the current auto-switch at boot (the second MSC poll pass in `usbb_link_poll` posts message 31 when USB-A is empty). The deck boots stock, so USB-A and stock PC mode work as before until the combo is pressed.

## Current state (`mods/usbb_link` in cdj-850-mods)

- `usbb_link_poll` (pool redirect of the LUN getter `0x0C01C634`) switches to USB-B on its second call. Then it mounts drive `C` after the first hello.
- `usbb_link_irq` adds interface 5 (bulk OUT `0x04` on pipe 4, bulk IN `0x85` on pipe 5) and carries NBD read and write requests.
- `usbb_link_enter_source` drops message 29 while the link is up.
- The bridge (`src/link.rs`, `src/usb.rs`) serves **one** image and has no notion of several drives.

## Findings from this session

**Buttons** (`docs/cdj850-modding.md` in cdj-850-mods §4b.1)
- **USB** is internal K0 bit `0x0001` (`u16 0x0CE6CA08`). **PC** is the button the docs call `LINK`: K2 bit `0x0001` (`u16 0x0CE6CA0C`), panel word 3 `0x0001` "PC (LINK)".
- The clean hook point for combos is the `bsr panel_keys_to_internal_words` at `0x0C0ED1FA` in the DjControlTask loop. After that call, K0..K2 hold the level state. A mod keeps its own previous copy, detects that both bits are newly held, and clears both bits before the state tick `FUN_0C0EC73C`, so that neither stock USB-source entry nor PC mode fires.
- Watch the press order. Users rarely press both on the same frame. Options: delay acting on a lone USB or PC press by about 150 ms, or detect the second key while the first is still held and undo the first one's effect. The first is simpler. Clearing a bit for a few cycles hides it from the stock edge rule.

**Browse internals** (§"Browse history and sort" there, plus `mods/browse` in cdj-850-mods)
- The browser is a DB client. Requests go through the menu cache `0x0C0BBABE` (pool `0x0C051CEC`), with selection low half `0x0301` for USB. Request `0x1000` is the top menu, and its rows have types `0x81..` (categories `0x63` on the dot-matrix row). Results pass the finalizer `0x0C0BABAC` (pool `0x0C0BB804`), with rows at `+0x44`, `0x14` bytes each.
- The stock firmware already has a **player/media select screen for LINK**: the strings `USB at PLAYER%d`, `SD at PLAYER%d`, `%s@PLAYER%d` and `PLAYER%d` (around `0x0C151980`–`0x0C151B28`) and `dbcl_Connect()` (`0x0C150A08`). Not traced yet. This is the closest stock analogue to SOURCE and the best candidate for the first level. If its list can be fed synthetic entries, "other players" later comes almost for free.
- `player_enter_usb_source` `0x0C0EEFB0` is the only named source function. The 850's own PC/LINK source entry (`0x0C0EF112`, which sends message 31 via `0x0C10B4FE`) is in the same area.

## Suggested design

**Firmware (`usbb_link`)**
1. Drop the boot auto-switch. Add a state machine: `OFF → SWITCHING (post msg 31) → LINK_UP (hello seen) → LIST → MOUNTED(drive i)`.
2. Add a combo hook at `0x0C0ED1FA` (a `Mod` with `hook=True`, like `browse_played`). On the USB+PC edge, if a stick holds `C`, unmount it first (message 31 already does `0x0C10EC5A(67)`). Then post message 31 and enter the USB source UI.
3. Get the drive list from the computer with a new EP0 vendor request (for example `0xC0`/`0x5C` "list": count, then per drive an id and a 32-char UTF-8 name), or as an NBD-like request type 2 on bulk IN. Add an "attach drive i" request. Each NBD request then carries the drive id (the NBD flags/handle high bits, or a per-session selected drive on the bridge).
4. First level, two options. Settle this first:
   - **A. Reuse the stock LINK player-select screen.** Trace the code behind `USB at PLAYER%d`. Inject one entry per computer drive, and route a pick to the local mount instead of `dbcl_Connect`. This needs more tracing, but it matches SOURCE and fits other players later.
   - **B. Synthetic top menu.** While in LIST, answer request `0x1000` (top menu) with one row per drive, of a new item type. Intercept selection of that type: mount drive `i` and reissue `0x1000` for the real export. Hook BACK at the export root to unmount and return to LIST. Simpler, but `mods/browse` also keys off `0x1000` and the category rows, so check for conflicts.
5. Switching drives: run the detach sequence (`0x0C01D028`'s steps for slot 0: close files `0x0C01D376`, FAT teardown, `0x0C10E0E0('C')`, clear `0x0C806758[0]`, unmount notify `0x0C10DBA6`), then mount the new one. Detach is already an open item in block-layer.md, so this feature forces it.
6. Leaving link mode: press USB alone, or the combo again. Restore host mode the way leaving PC mode does (message 29 path, `0x0C0D1A90`, then the host restart). Stop dropping message 29 at that point.

**Bridge (Rust)**
- `link` / `link-usb` take several exports: `link a.img b.img` or `--drive NAME=PATH`. Use the FAT volume label as the default name.
- Answer the list and attach requests. Keep a per-drive write overlay.
- `Transport` trait in `src/link.rs`: the protocol change goes in the shared layer, so the emulator relay and nusb both get it.

## Checks to add

- Emulator: a panel script that presses USB+PC (check `CDJ850_PANEL_SCRIPT` syntax for simultaneous keys; `pc` already exists), with two images served. The check should assert that the list shows both names, that picking 2 plays a track from image 2, and that BACK and picking 1 plays from image 1.
- Regression: a lone USB press with a stick still browses USB-A; a lone PC press still enters stock PC mode; boot with USB-A empty no longer switches.

## Open questions to settle early

- Does the LINK player-select screen work with no LAN peers, and can it be entered without the network stack (option A's feasibility)?
- The UI on combo when the computer isn't connected yet: show an empty list with "NO DEVICE"-style text, or wait.
- Hardware: after the combo the descriptor gains interface 5 only after re-enumeration. Message 31 restarts the function stack, so the host should see a fresh enumeration. Verify on a real deck with `link-usb`.
