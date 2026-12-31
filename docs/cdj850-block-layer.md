# CDJ-850 USB storage block layer

This note covers the CDJ-850 MAIN 1.13 path from a file open to a SCSI read on the USB-A stick. It also covers where a second medium, backed by the rear USB-B port, can be attached. Every address was read in Ghidra and `sh-elf-objdump` from `extract/cdj850/main_unpacked.bin`, which is loaded at `0x0C000000`. The driver seam and the mount calls were then confirmed in the emulator; see [Emulator trace](#emulator-trace). A payload driver that serves a RAM image then mounted and played through the same seam; see [RAM-backed driver check](#ram-backed-driver-check). The same driver then served a computer-hosted export over the rear USB-B port; see [USB-B link check](#usb-b-link-check). Everything else is **[static]**.

## Layers, top to bottom

| Layer | Address | Role |
| --- | --- | --- |
| Player database | `0x0C056560` | Opens `<drive>:/PIONEER/rekordbox/export.pdb`. Uses drive `C` for USB (`B` when its source argument is 2). Asks the drive type through `0x0C10ECB4`. Type 4 selects the HFS+ path names. |
| File layer | `0x0C10E150` `usb_file_open`, `0x0C10E330` read, `0x0C10E434` seek, and so on | Picks a file system by drive letter from the drive table `0x0CEE7404 + letter*0xC` (entry `+0` = `u16` type). Type 3 is FAT (open `0x0C091714`, read `0x0C092EEA`). Type 4 is HFS+ (open `0x0C0A7C88`, read `0x0C0A852A`). |
| Drive registration | `0x0C10E094(letter, type, r6, r7)` | Writes the table entry. The attach routine passes `'C'`, `3 + (vol[0x1DC] bit 7)` and `0`, `0`. The unmount routine `0x0C10E0E0(letter)` clears it. |
| Volume (`0x1E4` bytes each) | `0x0C8167E0 + slot*0x1E4` | Shared by both file systems. `+0x11` drive letter, `+0x18` **driver function**, `+0x1C` driver argument, `+0x24` SCSI LUN handle, `+0x2C` partition start LBA, `+0x70` sector size, `+0x1DC` bit 7 = HFS+. |
| Driver dispatcher | `0x0C01D2BC(vol, cmd, sector, buf, count)` | The one function both file systems call through `vol+0x18`. `count` is the fifth argument, passed on the stack. Details below. |
| SCSI | `0x0C01D612(lun, buf, lba, count)` read with retry. `0x0C01D674` write with retry | `READ(10)` `0x0C01D982`, `WRITE(10)` `0x0C01D9D0`, `INQUIRY` `0x0C01D7F4`, `REQUEST SENSE` `0x0C01D8BE`. Transfer length = `count * lun[+0x5C]` (block size). |
| Bulk-only transport | `lun+0x34` → `0x0C01C8C0` | Builds the 31-byte `USBC` CBW, sends it and checks the `USBS` CSW. |

### Driver dispatcher commands (`0x0C01D2BC`)

| `cmd` | Action |
| --- | --- |
| 1 | Read: `0x0C01D0D6(vol, vol[0x2C] + sector, buf, count)` → `0x0C01D612(vol[0x24], buf, lba, count)` |
| 2 | Write: `0x0C01D0F0` → `0x0C01D674`, with the same partition offset |
| 5 | Attach: `vol[0x24] = 0x0C8169C4[(vol[0x11] - 'C')]` (the slot's LUN handle) |
| 7 | Media check/mount (`0x0C01D260` → `0x0C01D10A`). Rereads the boot sector and sets `vol[0x6E]` bit 7 |
| 8 | Release (`0x0C01D296`). Clears `vol[0x6E]` bit 7 |
| 10 | `0x0C01D490` |
| other | Returns `-16` |

## Mount: `usbh_msc_attach_drive` (`0x0C01CC54`)

This routine has no Ghidra function. The decompiler skips it, so read it with the sh-elf toolchain from cdj-850-mods (`tools/sh_elf_toolchain.sh` builds it): `$CDJ_MODS/tools/sh-elf/bin/sh-elf-objdump -b binary -m sh2a -EB --adjust-vma=0x0c000000`. The MSC poll loop calls it at `0x0C01D7A8`, through pool `0x0C01DA20`, once the LUN state `+0x60` is 1. Its arguments are `r4` = LUN and `r5` = `LUN+0x38` (inquiry strings). In order:

1. Takes a slot through `0x0C01DAF2`. There is only one slot (`slot < 1`).
2. **`fs_get_partition` (`0x0C09835C`) reads the MBR by calling the SCSI read `0x0C01D612` directly, through pool `0x0C0985F0`.** This is the only read that bypasses the dispatcher. It checks `0x55AA` at `+0x1FE`.
3. Fills the slot tables: `0x0C836BC8[slot] = 1`, `0x0C806758[slot] = 'C' + slot`, and `0x0C8169C4[slot] = LUN`.
4. Calls `ini_disk_sect` (`0x0C099510(vol, _, driver, arg, removable, sector_size)`) with driver `0x0C01D2BC`. It stores the drive letter at `+0x11`, the driver at `+0x18`, the argument at `+0x1C` and the sector size at `+0x70`.
5. Sets `vol[0x2C]` = partition start.
6. Probes HFS+ (`0x0C0B25CC`, which reads through `vol+0x18`).
   - **FAT:** `ini_cache` `0x0C094998` (cache buffer `0x0C80675C + slot*0x10084`), `ini_blk_cache_dir` `0x0C094BCE`, `refresh_cache` `0x0C09505C`, `0x0C0986C6`, then `ct_mount_disk` `0x0C099802`.
   - **HFS+:** `hfs_mount_disk` `0x0C0B2F98`.
7. Registers the drive with `0x0C10E094('C', 3 or 4, 0, 0)`.
8. Posts the mount event with `0x0C10DB3A`, which sends a message to mailbox 3. Before posting, it sets `0x0CEE7804` = 1.

Detach is `0x0C01D028`. It runs when the LUN reports a removal (`0x0C01D5F4`, state `+0x60 == 1`). It closes files on the drive (`0x0C01D376`), tears down FAT or HFS+ (by `+0x1DC` bit 7), unlinks the volume, unregisters the letter with `0x0C10E0E0` and clears `0x0C806758[slot]`.

## What this means for a USB-B medium

- **The seam is `vol+0x18`.** Both file systems read and write only through the driver function stored there. A payload driver with the same signature as `0x0C01D2BC` can answer `cmd` 1 from the USB-B transport and leave the FAT, cache, database and audio code unchanged.
- **Mount it as drive `C`.** The player database, ANLZ manager and audio path all use `'C'` for the USB source. The MSC layer has only one slot, and that slot is `'C'`. The first prototype can therefore present the USB-B medium *as* the USB stick, with no stick in the USB-A port. The stock USB source UI (`usb_stick_mounted` `0x0CE6D147`, browse, load) then works as it is.
- **Replay steps 3 to 8 from a payload, not from the MSC poll loop.** The payload calls `ini_disk_sect` with its own driver and sets `vol[0x2C]` itself. It needs no SCSI LUN, so `0x0C8169C4[slot]` can stay 0 as long as it never sends dispatcher `cmd` 5. Then come the FAT calls, `0x0C10E094('C', 3, 0, 0)` and `0x0C10DB3A`. Skip `fs_get_partition`, or give it a matching MBR, because it calls the SCSI read directly. A raw image with an MBR (the output of `make_usb_image.py`) can have its partition start read once by the Rust app and passed to the payload.
- **Reads block the calling task.** File reads come from `mp3ActTask` (audio, 8 KiB reads, see `docs/cdj850-modding.md` §13) and from the database and browse tasks. The driver must send a request over USB-B and wait on a kernel semaphore or event until the reply lands. Busy-waiting in the USB interrupt is not an option. Return a negative value on timeout so `usb_audio_read_retry` (`0x0C0583AA`) takes its existing retry path.
- **Writes.** On mount the deck opens `export.pdb` `"r+"`, creates `USBMNG.DAT` and writes `MEPCUE.PDJ`/`ANLZ` updates. Map ordinary `cmd` 2 writes to the per-deck disposable overlay. The shared memory-cue catalog is the exception: the bridge rewrites the track's ANLZ `PCOB` type 0 itself, one coordinated write per export, so the saved cues survive a restart and appear on USB-A.
- **Detach.** On USB-B disconnect, call the same teardown as `0x0C01D028`: close files, release FAT, call `0x0C10E0E0('C')` and clear the slot. `0x0C01D028` itself looks the slot up through the MSC table. It can be reused only if the payload fills that table consistently.

## Emulator trace

[`tools/trace_block_layer.py`](https://github.com/FruityLemonade/cdj-850-mods/blob/main/tools/trace_block_layer.py) (cdj-850-mods) boots the stock MAIN 1.13 flash with the emulator's trace stick: a 32 MB FAT16 image with the tracks GRID128 and GRID96, built by `cdj850_trace.build_stick`. It sets gdbstub breakpoints on the dispatcher, the SCSI read and write, the attach routine, `0x0C10E094` and `0x0C10DB3A`. It then selects USB, loads GRID128 and records about 15 s of playback. The run below ended in state 3 (playing), with 3,556 stops in 64 s of host time **[emu]**.

```sh
export CDJ_EMULATOR=~/Documents/cdj-850-emulator CDJ_MODS=~/Documents/cdj-850-mods
"$CDJ_EMULATOR/.venv/bin/python" "$CDJ_MODS/tools/trace_block_layer.py" --out /tmp/block_layer_trace.json
```

- **Only one SCSI read skips the driver.** 1,744 of 1,745 SCSI reads came from `0x0C01D0D6`, the dispatcher's read path. The other one was `fs_get_partition`, which read LBA 0, one sector, from `0x0C09837E`. All 32 SCSI writes came from the dispatcher's write path.
- **Dispatcher callers.** Plain FAT reads (`cmd` 1, 1,740 calls) come from the FAT cache at `0x0C095310`. FAT writes (`cmd` 2, 32 calls) come from `0x0C09536A`. The HFS+ probe made one read (`0x0C0B2624`). `ini_disk_sect` sent `cmd` 5 once (`0x0C0995A8`), and `ct_mount_disk` sent `cmd` 7 twice (`0x0C09994C`, `0x0C09997A`).
- **Mount.** `usbh_msc_attach_drive` ran once, 5.35 s after start (return address `0x0C01D7AC`). It called `0x0C10E094('C', 3, 0, 0)` and then `0x0C10DB3A`, as read statically.
- **Read sizes.** Mount and browse used 1- and 4-sector reads. Track load and playback read in pairs of 4 and 12 sectors. Each pair is one 8 KiB audio read split at a cluster boundary: 345 pairs while playing, matching the 345 reads per 16 s in `docs/cdj850-modding.md` §13.
- **Writes at mount.** Within 1 s of mounting, the deck wrote about 800 sectors. Most were three 256-sector runs (the new `USBMNG.DAT`), plus both FAT copies (sectors 56/57 and 120/121, relative to the partition) and directory sectors. It wrote one more 4-sector block when the track loaded (37 s). A USB-B medium has to accept these writes, so the per-deck overlay is needed from the first mount.

## RAM-backed driver check

The `usbb_ramdisk` mod ([`mods/usbb_ramdisk`](https://github.com/FruityLemonade/cdj-850-mods/blob/main/mods/usbb_ramdisk) in cdj-850-mods; see [docs/usbb-link-firmware.md](https://github.com/FruityLemonade/cdj-850-mods/blob/main/docs/usbb-link-firmware.md)) replaces the SCSI dispatcher with a payload driver that serves a FAT partition linked into the payload. It mounted that partition as drive `C` with USB-A empty, and the deck loaded and played GRID128 from it **[emu]**.

- **Image.** [`tools/make_ram_image.py`](https://github.com/FruityLemonade/cdj-850-mods/blob/main/tools/make_ram_image.py) (cdj-850-mods) builds a 1,200 KiB FAT12 partition with one 1-bar GRID128 track (2.9 s of WAV, 737 KB of files) and about 470 KB free for `USBMNG.DAT`. It writes the bare partition to `<out>.part` and an MBR copy to `<out>`. The payload region holds 1,507,292 bytes, so this payload is 1,230,256 bytes. The stock deck mounts and plays the MBR copy from USB-A too, so the firmware accepts FAT12.
- **Driver** `usbb_ramdisk_driver(vol, cmd, sector, buf, count)`. `cmd` 1 copies from the image and returns 0 (−8 out of range). `cmd` 2 copies into it and returns 0 (−9 out of range). `cmd` 5 returns 0. `cmd` 7 repeats the stock media check `0x0C01D10A` on the image: it reads sector `vol[0x60]` into `0x0C098830`, the boot sector `vol[0x2C]` into `0x0C098748`, and the FSInfo sector into `0x0C098724` on FAT32. Then it sets `vol[0x6E]` bit 7. `cmd` 8 clears that bit. Every other `cmd` returns −16.
- **Mount.** A pool redirect of the MSC poll task's LUN getter (`0x0C01C634`, pool word `0x0C01D76C`, loaded only at `0x0C01D70E`) calls `usbb_ramdisk_poll` once per loop, about once a second. On the second call it replays the FAT branch of the attach routine: `find_drive('C')` (`0x0C01D34A`, gives up if a stick holds `C`), the slot tables, `0x0C1E12D8 = -1` (`0x0C10EDAC`), `ini_disk_sect`, `vol[0x2C] = vol[0x74] = 0`, `ini_cache`, `ini_blk_cache_dir`, `refresh_cache`, `0x0C0986C6(vol, 0)`, `ct_mount_disk`, `0x0C10E094('C', 3, 0, 0)` and `0x0C10DB3A()`. It skips `fs_get_partition` and the HFS+ probe. The stock getter's result is passed through, so the MSC task works as before.
- **Calling convention.** `ini_cache` (`0x0C094998`) takes a third argument, the cache size `0x10084`, in `r6`. The attach routine leaves it there from computing the slot offset, so it is easy to miss. Without it `ini_cache` jumps to a garbage address. The other calls take the arguments listed in [Mount](#mount-usbh_msc_attach_drive-0x0c01cc54). `ini_blk_cache_dir` is `(vol, 0x0C8169C8, 0x20000, 4, 0x0C8369C8)` for slot 0.
- **Result.** The mount finished at 5.2 s. Status was 0, and nothing was left in `usbb_ramdisk_other`. There were 250 reads (1,326 sectors), all from the FAT cache `0x0C095310`, and 28 writes (816 sectors) from `0x0C09536A`. There were no SCSI calls. A stock USB-A run of the same image made the same 250 FAT reads and 28 writes, plus the MBR read and the HFS+ probe read that the mod skips. The player state was 3 (playing).

```sh
export CDJ_EMULATOR=~/Documents/cdj-850-emulator CDJ_MODS=~/Documents/cdj-850-mods
cd "$CDJ_MODS"
"$CDJ_EMULATOR/.venv/bin/python" tools/make_ram_image.py /tmp/usbdjlink-ram.img
cp /tmp/usbdjlink-ram.img.part mods/usbb_ramdisk/cdj850/payload/include/usbb_ramdisk.img
python3 mods/patch_main.py --model cdj850 --flash "$CDJ_EMULATOR/extract/cdj850/flash_cdj850.bin" \
  /tmp/usbdjlink-ramdisk-flash.bin usbb_ramdisk
python3 mods/payloadbuild.py /tmp/usbb_ramdisk_payload.bin usbb_ramdisk
"$CDJ_EMULATOR/.venv/bin/python" tools/trace_block_layer.py --stick /tmp/usbdjlink-ram.img \
  --flash /tmp/usbdjlink-ramdisk-flash.bin --no-stick --map /tmp/usbb_ramdisk_payload.map \
  --out /tmp/ramdisk_trace.json --play-secs 3
```

## USB-B drive selector

The CDJ-850 MAIN 1.13 mod starts in USB-A host mode. Its playertask tick runs through pool `0x0C0EC838`, before the stock source-button handlers. It reads the panel source word at `0x0CE6C992`, holds the first USB or PC press for up to 250 ms, and forwards a lone press to the stock handler. That word is the newest panel frame, before the stock debounce, so the mod treats a key as released only after 60 ms without it. A bounce would otherwise turn USB+PC into a lone PC press. USB+PC sends USB-task message 31 and enters the USB view. If the controller is already in PC mode, the mod cycles it through host mode first to get a new enumeration.

The drive selector uses the stock three-row matrix serializer, wrapping its call through pool `0x0C064DBC`. It substitutes the rows and text header just for transmission. After selection the MSC poll hook attaches the selected export as drive `C` and posts the standard mount event. On BACK at the export's top menu, it closes open files, tears down FAT, clears the drive registration and posts the unmount event. USB alone or a second USB+PC gesture exits the link through USB-task message 29, which resets the function stack and restarts the USB-A host controller. The first screen shows `NO DEVICE` until the bridge supplies the list.

The bridge accepts up to eight drives. All USB sessions share the catalogue and backing files. Each session keeps its own in-memory write overlay for each drive until it disconnects; the bridge's coordinated memory-cue ANLZ write is the only write to the source itself. Protocol 2 uses the same interface, endpoints and NBD packet framing as the original link:

| Field | Protocol 2 |
| --- | --- |
| Hello | The setup words carry the bridge process's 32-bit session ID (low half in `wValue`, high half in `wIndex`). The reply is `UDJL`, version 2, and the bulk IN and OUT endpoint addresses. A new session clears the previous mount and drive list. |
| Read and write requests (types 0 and 1) | The big-endian word at request bytes 4–5 carries the drive's source ID. The bridge keeps each ID tied to one volume for the life of the process. |
| Drive list request (type 2) | Offset is zero. Source is zero for the initial query and one for subsequent queries when the host advertises live lists. Request length is 548 bytes, received after the standard simple reply header. |
| Drive list payload | One count byte, one flags byte, two reserved bytes and eight fixed 68-byte entries. Flags bit 0 advertises live lists, bit 1 shared metadata and bit 2 eject requests. Each entry has a kind byte (1 = computer drive), low and high source-ID bytes, one reserved byte and 32 big-endian UTF-16 code units, zero-padded. A source-zero query returns only IDs representable by older firmware (1–255). |
| Shared metadata exchange (type 3) | Uses the mounted source ID, an offset of 512 times the played-marker cursor, a 512-byte request payload and a 512-byte response. Firmware sends this exchange only when the bridge advertises bit 1. Cue edits carry the loaded track's UTF-16 ANLZ path in the last 128 bytes of the request. Hello capability bit 3 (8) means the firmware supplies that path. |
| Eject request (type 4) | Source ID of the drive, length 4. Offset 0 asks whether the drive may be ejected and changes nothing. Offset 512 ejects it, and is repeated until the answer is not 1. The reply is one word: 1 busy, 2 done (or allowed), 3 in use, 4 failed, 5 not a stick the bridge can eject. Firmware sends it only when the bridge advertises bit 2. |

Both bridge transports use this protocol. The new bridge also accepts the original version 1 hello and serves its first export for those clients. See the [README](emulator-and-tests.md#play-an-export-over-the-rear-usb-b-port) for the current firmware build and emulator check.

For shared metadata, the bridge keeps one played journal and one cue catalog per export in memory. Exchanges use big-endian 32-bit words. The request starts with the loaded rekordbox track ID, then an optional edit serial, operation, and target ID. Operation 1 marks a track played, 2 saves a memory cue or loop, and 3 deletes it. The firmware compares the pre-edit and post-edit cue lists and enqueues a DELETE for every cue removed and a SAVE for every cue added; a save that replaces a point or resizes a loop is therefore a delete followed by a save, and the bridge's catalog stays exact. Each cue edit carries the deck's pre-edit list so the bridge can seed existing cues on the first write, and the track's UTF-16 ANLZ path from DB record `+0x3C8`. The reply returns up to 16 new played IDs and the latest cue revision and list for the loaded track. Decks apply replies to their runtime lists.

Operation 4 records a History entry. The firmware wraps the stock History insert `0x0C085618` (r4 History playlist, r5 track ID, r6 medium; called from DB message `0x3001` through pool `0x0C0534F0`) and enqueues the track when the medium is 3, drive C. In a playlist the deck created itself the stock insert still runs and writes into the deck's overlay. Response word 106 is the ID of the bridge's History playlist, zero while it has none. The firmware keeps the first one it gets after a mount: that playlist was on the drive when the deck opened its database. The stock handler creates a playlist of its own before the first play of a mount (`0x0C04F0E4`, r4 DB, r5 medium, through pool `0x0C0534EC`); with a known ID the firmware stores that in the DB's playlist slot (`+0x27EC + 4 * medium`) instead, skips the stock insert, and the deck reads the rows the bridge writes. It shows no second History. A deck that mounted earlier creates its own, which gets the same number and ID as the bridge's. The bridge keeps one set History per export and skips a track that repeats the previous entry. It appends each entry to `export.pdb` in place: table 11 (`history_playlists`) gets one `HISTORY nnn` row per bridge run (a drive that comes back goes on in the one it has, if nothing else has written to it), and table 12 (`history_entries`) gets a 12-byte `(track, playlist, index)` row. A new playlist starts after 999 entries, the stock cap. The DeviceSQL pages match a stock CDJ-850's own History write byte-for-byte, as captured on USB-A in QEMU. When it opens a writable export, the bridge grows `export.pdb` so that both History tables' empty-candidate pages lie inside the file. This happens before any deck mounts it, so no FAT cluster moves while a deck has the file open. A write that would need a page past the end fails and writes nothing.

Operations 5 and 6 add and remove one Tag List track. The firmware wraps the DB server's Tag List handler `0x0C083C92` (r4 DB, r5 `0x0008MM01` for medium MM, r6 track, r7 add; DB message `0x3002` through pool `0x0C053774`). For medium 3 it records the change in a mirror of its list, and enqueues it unless it is the bridge event the deck is applying. The bridge keeps the export's ordered Tag List and an event stream. Each event is a track ID, with bit 31 set for a removal; a change that leaves the list as it was adds no event. The request carries the deck's Tag List cursor at word 114. The reply carries up to 16 events at word 89 (a count, then events). The UI task applies one event at a time through the stock client call `0x0C02072E` (handle, 6, track, add), the same call TAG TRACK makes. The browse context `0x0CF7D6AC` keeps one DB client per view at `+0x2BB8 + 4n`; a client's first word is its session and is zero while that view is closed, so the firmware uses the first client with an open session and waits while none is open. The DB server makes the change later in its own task, so the event stays in flight until the server hook has recorded it in the mirror. It is sent again after 64 ticks, at most 8 times. While an event is in flight, the hook does not send that same change back to the bridge. An event the mirror says is already applied is skipped. Once a sent event lands, the firmware calls `0x0C02A4C4(0x0CF7D6AC)` for the tag count. If the browse context's mode word is 1 (TAG LIST open), it also calls `0x0C0366FE(1)`. That function sends browse message 1801 `{1, 0, 4, 1}`, the request that opens TAG LIST, and the open view reloads. A deck resets its cursor and mirror on every mount, so it replays the whole stream. The stock CDJ-850 Tag List is RAM-only; on USB-A it writes nothing to the stick.

The bridge is the only writer of the source. On an accepted cue edit it rewrites `PCOB` type 0 (memory cues) in `ANLZ0000.DAT`: every record takes the stock CDJ-850 form a USB-A save writes (status 1, divisor 150, half-frame times, a frame position, and `next<<16 | prev` links in time order), the header's word at +0x14 names the earliest cue, and hot cues (`PCOB` type 1) and other sections stay byte-for-byte. Image exports go through the in-tree FAT16/FAT32 file rewriter; a real stick goes through its macOS mount point with a media-ID and mount-path check and a temp-file rename. A read-only source is served read-only and the bridge warns that edits stay in memory. Firmware leaves native USB-A writes on the stock path, and all other USB-B block writes still use per-session overlays.

For live lists, the firmware polls while the selector is open and while an export is mounted. A successful response that omits the mounted source triggers the normal detach sequence. If that happens during playback, the stock UI stays on its now-empty playback screen; the mod marks the detach and, once the next export finishes mounting, presses BROWSE once so the browser replaces the stale screen. macOS detection uses Disk Arbitration mount and removal events. The bridge opens the FAT partition read-only for each block read and checks its I/O Registry identity before use. Ejecting a drive removes its catalogue entry and invalidates that source's overlays on every deck.

Holding **USB STOP** for 1.5 seconds, about as long as the stock deck wants on USB-A, ejects the mounted export or, in the selector, the highlighted one. The stock handler does nothing in link mode, and the mod clears the key (K2 `0x0008`). The firmware asks first, while the export is still mounted, so a refusal leaves the deck playing. It then sends the cue edits and History entries still in its queue, detaches `C`, and repeats the eject until the bridge answers, for up to 30 seconds. The bridge refuses a stick that another deck's session has read, written or asked metadata for in the last 4 seconds; a mounted deck asks about once a second. Otherwise it drops every export on that disk, which closes their files, and unmounts every mount of the disk without force. It answers "done" only when the mount table has none left and, where the bridge may open the disk, the kernel grants it an exclusive open, which it refuses while another mount namespace still has the stick mounted. A mount that stays busy for 10 seconds counts as in use, and the stick returns to the list under a new ID.

In QEMU, the check displayed both exports, played `SECOND104` from the second image, returned to the drive list with BACK, and played `GRID128` from the first image. It also checked both exit gestures, re-entry from stock PC mode, and a bridge restart during a mount. A hotplug run inserts a stick into an empty selector, ejects the source above the highlighted one without moving the selection, pulls the playing source and lands on the refreshed selector, then reinserts a stick under a reused BSD device name and plays from it. In the reinsertion case the deck was playing when the source disappeared, so the mod reopened Browse on the new mount. The emulator forgets the previous USB-A attach report when PB10 selects USB-B so an inserted stick is detected again when USB-A resumes. The SH7263 cache model reported zero coherency findings through drive selection and mount.

### Synthesized volumes (folders and LAN players)

A folder export and a LAN player's slot are served as a read-only FAT32 volume built by the bridge (`src/vfat.rs`): 32 KiB clusters, at least 65,600 clusters so the deck sees FAT32, every directory and file contiguous, FAT sectors computed from the extent table. The deck finds rekordbox's files by their 8.3 names, so a short name must be the plain truncation a stock formatter writes (`REKORDBO`, `EXPORT  PDB`, with the long name beside it). With `~1` tails (`REKORD~1`, `EXPORT~1.PDB`) the deck opened the root and `PIONEER`, never read `export.pdb`, and fell back to the folder browser. A tail is used only on a clash, where a stock stick would have one too. As on an image, the deck writes a file of its own on mount; those writes go to the per-deck overlay. A LAN slot's files come from the names in its `export.pdb`, because players answer `READDIR` with `PROC_UNAVAIL`. Set `USBDJLINK_TRACE=1` to log every request's sector range.

## USB-B link check

These results describe the original single-export prototype.

The `usbb_link` mod ([`mods/usbb_link`](https://github.com/FruityLemonade/cdj-850-mods/blob/main/mods/usbb_link) in cdj-850-mods, three pool redirects and about 3 KB of payload) serves drive `C` from the computer over the rear USB-B port. With USB-A empty, the deck in the emulator loaded and played GRID128 from the 32 MB trace stick that `cdj850-bridge link` served.

**USB-B while the deck stays a player.** Both ports share the SH7263's single USB controller, so stock **PC** mode cannot carry the link. The **[emu]** runs showed three things:

- With a stock flash, pressing PC stops the player. It drops from playing (`3`) to `10`. In PC mode the USB source cannot be browsed.
- With the RAM disk mounted, PC mode never enumerates.
- Entering the USB source while USB-B is up drops the port.

The firmware explains all three **[static]**:

- The USB task `0x0C10B564` keeps the mode word `0x0CEE505C`: `1` is host (USB-A), `2` is function (USB-B), `3` is paused. The interrupt dispatcher `0x0C10B20C` picks the host handler or the function handler `0x0C10D298` by that word.
- The task takes messages on mailbox 9:
  - Code 29 comes from `player_enter_usb_source` through `0x0C10B432`.
  - Code 30 comes from `player_select_disc` through `0x0C10B498`.
  - Code 31 comes from the PC-mode entry `0x0C0EF112` through `0x0C10B4FE`.
- Code 31 first unmounts `C` (`0x0C10EC5A(67)`). Then `0x0C10B2B6` waits until the host side reports no stick (`0x0CEE7804 == 2`). The mount notify `0x0C10DB3A` sets that word to `1`, and the unmount notify `0x0C10DBA6` sets it to `2`. The routine then stops the host stack (`0x0C01C1F0`), clears `PB10`/`PB11` (`PBDRL` `0xFFFE3882`, mirror `0x0CEE34A4`) and sets the mode to `2`. After 500 ms it starts the function stack (`0x0C10D130`, which calls `0x0C0D19F8` and then `0x0C10B9D4`).
- In function mode, code 29 calls `0x0C0D1A90`. That routine clears `SYSCFG` `DPRPU`, which is a soft disconnect, and restarts the function stack.

So the mod posts code 31 itself, from the MSC poll task's second pass, before it mounts anything. The UI never enters PC mode. A redirect of the pool word `0x0C0EF1F4` drops code 29 while the link is up. The deck then enumerates as `08e4:0157` with the stock MIDI and HID interfaces. It stayed configured through boot, source entry, load and playback.

**Transport.** In PC mode the stock stack uses pipe 3 (bulk IN, EP3), pipe 6 (interrupt OUT, EP6) and pipe 7 (interrupt IN, EP7), all through `CFIFO`. Pipes 4 and 5 and `D1FIFO` are free.

The stock configuration descriptor (`0x0C1E0874`, 198 bytes, 5 interfaces) has no endpoint free for the link. Interface 0 is audio control and interface 1 is audio streaming, whose alternate setting 1 owns EP1 OUT (isochronous, 200 bytes, 44.1 and 48 kHz). Interfaces 2 and 3 are MIDI (bulk IN `0x83`), and interface 4 is HID (`0x06`, `0x87`). EP1 cannot carry the link on a real computer, so the mod adds interface 5 instead. It is vendor class, with bulk OUT `0x04` on pipe 4 and bulk IN `0x85` on pipe 5, 64-byte packets. The deck runs at full speed. The interrupt handler answers `GET_DESCRIPTOR(configuration)` itself while the link is on (221 bytes, 6 interfaces), along with `SET_INTERFACE`/`GET_INTERFACE` for interface 5 and `CLEAR_FEATURE(ENDPOINT_HALT)` for its endpoints. The firmware's own table stays unchanged.

The link carries NBD's request and simple reply, big-endian:

| Direction | Carrier | Content |
| --- | --- | --- |
| computer → deck | EP0 IN, `0xc0`/`0x5b`, `wLength` 64 | Hello. The reply is `UDJL`, version 1, then the bulk IN and OUT endpoint addresses. The drive mounts after the first hello, and each hello sends the pending request again. |
| deck → computer | bulk IN `0x85`, pipe 5 | A request (magic, type 0 read or 1 write, handle, byte offset, length) as one 28-byte packet, then a write's data in 64-byte packets |
| computer → deck | bulk OUT `0x04`, pipe 4 | Reply (magic, error, handle), then a read's data, split in any way |

A computer keeps a bulk IN read pending, so nothing polls EP0. Requests used to go out on EP0 polls, and writes went a sector at a time on EP0.

The redirected function interrupt handler sets up pipes 4 and 5 once the device is configured. It uses `D1FIFO` for both, 8 bits at a time. The first build read 32 bits at a time and got every word in the wrong byte order. The handler sends the next bulk IN packet on each pipe 5 `BRDY`. The driver posts a request from the task with interrupts masked (`c850_irq_save` `0x0C0C688A`). The handler answers the link's EP0 requests and passes everything else to `0x0C10D298`. The driver (`cmd` 1, `cmd` 2 and the `cmd` 7 media check) queues one request. It waits in 1 ms steps of the delay `0x0C0CE5E8` until the interrupt side marks it done, and gives up after 5 s with `-8`/`-9`. The mount is the one from the [RAM-backed driver check](#ram-backed-driver-check). It runs once the computer has polled.

`cdj850-bridge link EXPORT.img` serves the first FAT partition of the image (behind an MBR when there is one). Writes go to an overlay in memory, the same behaviour as QEMU's `snapshot=on`.

**The emulator's relay.** `hw/cdj/common/usbf_host.c` in the emulator checkout now also finds a vendor interface's bulk endpoints and polls its IN endpoint, as it does for MIDI and HID. Its `configured` line gains `vendor_in=` and `vendor_out=`. This change is uncommitted there. The relay polls up to 19 packets an IN endpoint per 1 ms tick, so a write moves about 1.2 KB a tick, where EP0 moved 64 bytes. It used to hand the deck one OUT packet per tick; it now hands over up to 19, as a full-speed frame carries, until the deck refuses one (NAK), and the next one is tried on the next tick. It also models `DBLB` on a receiving pipe: a second packet waits in the other buffer while the deck reads the first.

While the deck task idles, the emulator's clock runs ahead of real time. The relay does not wait for the bridge, so on a long write it can overrun the bridge's socket. The macOS UDP counters showed hundreds of drops on runs that failed. The bridge asks for an 8 MiB receive buffer. If a write's data still pauses for 500 ms, it says hello again, and the deck sends the pending request and its data again. On a real computer USB does not drop packets, so this never triggers there.

**Result** **[emu]**, with the descriptor and bulk IN transport:

- The relay enumerated the deck with the 221-byte configuration and found `vendor_in=85 vendor_out=04`.
- The bridge's hello returned both endpoints.
- A typical run had status `0`, 1,396 driver reads (9,008 sectors) and 32 writes (840 sectors), with no timeouts, errors, stray reply words or resends.
- The player went `10` → `2` → `3` and played GRID128 for the 40 s watched.
- Three more runs of 20 s each passed the same way.

Two earlier runs, before the bridge's larger socket buffer, lost datagrams on the 286-sector write and failed, as described above. The resend path has not run yet, because no run since has dropped a packet. The first build (EP0 polls) had made 816 reads and the same 32 writes, and played for 40 s. Whether the audio is free of underruns was not measured.

### Beat phase

Hello byte 7 bit 0 advertises the phase extension to link protocol version 2. The bridge sends a 16-byte vendor control IN request (`0xC0/0x5E`) between bulk requests. The setup's `wValue` contains a four-bit request tag and the peer's 12-bit phase, measured in 1/1024 beats around a four-beat bar. `wIndex` contains the peer's effective beat period in milliseconds, or zero when there is no fresh peer sample.

The reply is `UDJP`, the echoed value and index as two big-endian words, the local phase and local period in the same format as two big-endian words, and the snapshot's age as a 32-bit big-endian millisecond count. The bridge timestamps the snapshot using the transfer midpoint and advances it to the next peer request. A deck only publishes while playing forward at a stable speed with a resident rekordbox grid. The bridge and firmware expire phase timing after 160 ms.

INFO Page 2 stages the normal loaded-track layout to access its bottom matrix pixels. After the standard serializers run, the phase hook replaces the `0x70..0x77` overview frames and the `0x60` red bitmap. SCIF1 adds the normal checksums. The hook passes through other views, including the waveform on INFO Page 1.

### The other deck's waveform (CDJ-350)

Hello byte 7 bit 4 says that the deck takes part; bit 3 of the second byte of the drive list says that the bridge does. The format of the waveform's header is in [`src/wave.rs`](../src/wave.rs).

- Bulk request 5 uploads the deck's waveform: a 512-byte header at offset 0, then the data in order. A new header drops the old waveform.
- Bulk request 6 fetches the other deck's: the header at offset 0 (zeros when there is none), then the data, with the header's revision in the drive field. Another revision answers with an error, and the deck starts over.
- Control IN `0xC0/0x5F`, 20 bytes, at every second phase exchange: `wValue:wIndex` is the other deck's place, `moving << 31 | speed << 21 | revision << 17 | frame` (speed 512 = 1.0x, frame 1/75 s, `0x1FFFF` = none). The reply is `UDJV`, the request's word, this deck's frame, `moving << 15 | speed` and its track number as halfwords, and the age of all that in milliseconds.
- Control IN `0xC0/0x60`, 16 bytes, about twice a second, for decks that set bit 5 of the hello's capabilities: the low byte of `wValue` is the key of the master deck's track (0 = no key or no master), the high byte a sequence number. The reply is `UDJK`, `wValue` and `wIndex` again, this deck's track number and its key as halfwords, and 4 zero bytes. Both are the key you hear: with MASTER TEMPO off, a deck's tempo moves it. A key is its Camelot number times 2, plus 1 for major: 8A is 16, 12B is 25. The deck marks the tracks in its list that mix with it.

### Tempo Sync

Hello byte 7 bit 1 adds a 20-byte form of the same exchange. The low 14 bits of `wIndex` carry the peer's effective BPM × 25, with zero meaning unavailable. Bit 15 grants the receiver the follower role and bit 14 means another deck has the grant. The 16-byte reply prefix is unchanged, followed by two big-endian words for local flags (bit 0 requests the follower role) and local effective BPM × 100. With the 24-byte exchange the bridge grants every request, and all followers get the master's timing. Decks that know only this 20-byte form report no transport state, so among those it grants one request at a time. It releases a grant when the deck cancels, detaches, or stops renewing its request. Bit 14 is set only for a deck that could not be granted.

The CDJ derives the pitch from the reference BPM and its unpitched grid BPM and, since firmware 1.65 (normal) and 1.66 (development), sets the smallest tempo range that reaches it (older firmware only checks the selected one). While it follows, the range only grows. It supplies the pitch to the stock speed calculation through command 9 at pool `0x0C0E4CF4`. Turning sync off or losing the reference holds the last pitch until the local fader crosses it. Pending and active sync state live in RAM.

Beat Sync takes the fractional beat from the published four-beat phase. On engagement during forward playback, it finds the closest occurrence of that fraction in the resident PQTZ grid, using the individual beat intervals for variable grids. It then moves the IRQ7 feeder's read pointer and sector together within buffered PCM, using the shared `c850_ring_jump` helper. A target outside the ring is retried once it is available. The phase meter and wire format retain the bar position. After the snap, modulo-one-beat error is smoothed and slewed onto the Tempo Sync pitch, capped at four percentage points within the selected range. A jog nudge on the follower clears the automatic phase bend and switches to Tempo Sync while the stock jog bend moves the playhead. Re-engaging Beat Sync requests another nearest-beat snap. Each fresh phase measurement is compared with the filtered error, or across a gap in samples (a follower loop, REV, scratch or master scratch) with the last error held before it. A step larger than one eighth of a beat that persists for five player ticks counts as a jump on either deck: Beat Sync is cleared, the bend drops to zero and the follower stays in Tempo Sync at the master's pitch, following the CDJ-3000 ver. 2.03 rule that a master's Hot Cue or scratch must not change other decks' tempo. A step of whole beats wraps to zero and keeps Beat Sync. A pause or cue, a snap, queued Play and a master revision change start a new comparison. `usbb_beat_jumps` counts the switches. The published phase period uses the DSP target speed, including the jog bend. The published BPM continues to represent the underlying pitch.

Hello byte 7 bit 2 advertises a 24-byte phase reply for quantized starts and master handoff. The first 20 bytes retain the same layout. Reply flags 1, 2 and 3 indicate Beat Sync armed, following and playing, respectively. Reply flag 4 claims the master role (below). Bytes 20–23 hold the loaded track number as a big-endian word. In this form, both role bits set in `wIndex` mean the receiver is the master. The low bit of the request tag toggles when the bridge changes masters, and the remaining three bits sequence requests. The 16- and 20-byte forms remain available to older peers.

The bridge retains the selected master while it reports transport playback on the same track. It promotes the playing follower when that master stops (pause or natural track end), changes track or loses its session (detach). The follower is eligible in Beat Sync and in Tempo Sync after a jog nudge. The deck keeps its current playback speed on promotion and uses fader pickup for the transfer back to local control. Phase timing expires independently of the sync role. While the phase sample is stale and the bridge still grants the follower role, the follower holds the last reference tempo in either mode and Beat Sync slews its bend back to zero. A Tempo Sync follower therefore survives the window at a master's track end in which its transport still reports playing but no phase is published, and stays eligible for promotion. The 1.5 s grace before `NO PLAYING PEER` applies only once the role is withdrawn or with a bridge that lacks beat control.

A playing deck claims the master role by setting reply flag 4 until it sees both role bits, for up to one second. If it was the follower, the bridge makes it master and offers the old master its place: it grants the follower role to a deck that has not requested it. In such an offer bit 15 of `wValue`, otherwise the top sequence bit, is set for Beat Sync and clear for Tempo Sync. The old master accepts by requesting the role in its next reply. The offer lapses after one second with a tempo to follow, or five seconds at most, so older firmware simply keeps playing. Reply flag 5 is the reverse, set by the master: the role goes to its follower, or else to another playing deck. A LAN master outranks claims.

Hello byte 7 bit 6 makes the exchange 28 bytes long. The first 24 bytes keep their layout; the bridge does not read the last four. Reply flag 6, set by the master, says that its jog rim was nudged. While that report is fresh (160 ms), the bridge sets bit 14 of `wValue` for the other decks that use this form, and a deck following in Beat Sync switches to Tempo Sync. The request sequence then has two bits, 13 and 15, and an offer takes bit 15 as before.

That sync is on is kept in RAM across tracks (`usbb_sync_wanted`). The deck requests the follower role in Beat Sync whenever a new track loads or it has been stopped for half a second. If it plays for 1.5 s without a grant, it withdraws the request, so that a deck started later cannot change the tempo of a playing track. If the master is not playing while the follower waits at its cue, the role goes to whichever other deck plays, which covers a master that has loaded its next track.

For a cued or paused follower with Quantize enabled, the key filter queues a Play edge for the next master beat phase matching the follower's cue position. The player tick injects that edge into the stock Play handler with time for the startup path. If the master clock expires, the master changes, or the scheduled beat is missed, the pending edge goes to the stock Play handler immediately. Changing the cue, track, or local source cancels the queued edge. Once both tracks play, the regular speed bend removes any remaining phase error.

### Pipe buffers

The link's buffers fit next to the stock ones; no change was needed. The SH7263 has 8 KB of USB buffer memory, 128 blocks of 64 bytes, and `PIPEBUF` takes block numbers `0x06` to `0x7F` for pipes 1 to 5 (manual R01UH0459EJ0400, 25.3.33 and 25.4.4). Blocks 0 to 3 belong to the control pipe, and blocks 4 and 5 are the fixed buffers of pipes 6 and 7. The stock function-mode pipes come from a table at `0x0C1E0C2C`, ten bytes an entry (pipe, `PIPECFG`, `PIPEBUF`, `PIPEMAXP`, `PIPEPERI`):

| Pipe | Endpoint | `PIPECFG` | `PIPEBUF` | Blocks |
|---|---|---|---|---|
| 1 | `0x01` isochronous OUT, 200 bytes (interface 1, alternate setting 1) | `0xC001` | `0x0806` | `0x06`–`0x08` |
| 3 | `0x83` bulk IN, 64 bytes (MIDI) | `0x4013` | `0x000B` | `0x0B` |
| 6 | `0x06` interrupt OUT, 36 bytes (HID) | `0x8006` | `0xFC04` | `0x04` (fixed) |
| 7 | `0x87` interrupt IN, 20 bytes (HID) | `0x8017` | `0xFC05` | `0x05` (fixed) |
| 4 | `0x04` bulk OUT, the link (1.45, double-buffered) | `0x4204` | `0x0040` | `0x40`–`0x41` |
| 5 | `0x85` bulk IN, the link (1.45, double-buffered) | `0x4215` | `0x0042` | `0x42`–`0x43` |

The emulator check's exit dump showed the same values for pipes 3 to 7; the check now reports them under `pipes`. Pipe 1 never shows there, because the relay's host does not select the audio alternate setting, but a computer that streams audio to the deck would. Its buffer is three blocks (192 bytes) for a 200-byte maximum packet, a stock quirk the link does not touch. The register offsets the mod uses (`PIPECFG` `+0x66`, `PIPEBUF` `+0x68`, `PIPEMAXP` `+0x6A`) match the manual's register table.

### Load speed

A track load is many small reads. Loading GRID128 and playing 10 s in the emulator took about 1,400 requests: 632 reads of 4 sectors, 518 of 12, 208 of 1, and 31 writes (the deck's own file on mount, 420 KiB). The 4- and 12-sector reads alternate in order through a file, 8 KiB per pair, and two files are read side by side. Each request costs a 28-byte request packet, the reply, and the deck's wait, which checks for completion in 1 ms steps of `0x0C0CE5E8` (the RTOS's timed wait; task state `0x32`).

Up to 1.44 each link pipe had one 64-byte buffer. The host's next OUT packet was refused (NAK) until the interrupt handler had read the last one out, and the host retries a refused packet only later. 1.45 gives both pipes two buffers (`DBLB`), still inside the blocks the link used before. `link_receive()` takes every packet already there behind one `CFIFO` switch (up to 16), and `in_next()` fills both IN buffers. In the emulator, with its host sending up to 19 packets a tick, opening the library took 3,267 guest ms (was 3,388) and the load key to playback took 973 ms (was 1,166). The emulator's numbers only compare builds; a deck's speed depends on the real host's retry timing, which has not been measured.

Waking the waiting task from the interrupt instead of the 1 ms step would save up to a millisecond a request. It needs an RTOS wake-up call that is safe from the USB interrupt, and none has been identified.

For a LAN player, the bridge reads each file in 16 KiB chunks and keeps the last 2 MiB. Once a file is read in order, it fetches the next four chunks in the background, so the deck's next reads usually find them already there.

## Next step

- **Run `link-usb` against a deck.** Verify that USB+PC causes a fresh enumeration with interface 5, that the deck browses and switches between two exports, and that leaving the link restores USB-A.
- **Measure playback.** Check audio underruns, memory cue jumps and jog seeks (README design steps 3 and 4).
