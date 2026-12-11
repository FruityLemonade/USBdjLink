# USBdjLink

The Rust app serves a computer-hosted rekordbox export to QEMU over NBD with `serve`, checks rear USB-B communication with `probe`, verifies a 512-byte export sector through USB-B with `read-sector`, and serves exports to the CDJ-850's USB+PC drive selector with `link` (emulator) or `link-usb` (USB cable). The bridge builds for macOS, Linux and Windows. `link-usb` can serve flash drives directly as they are plugged in.

## Repository scope

This repository is the bridge application only. The CDJ-850 firmware side (the `usbb_link`, `usbb_ramdisk` and `usbb_sector` mods, their documentation and build records, and the browser patcher that builds a CDJ-850 update) lives in [cdj-850-mods](https://github.com/FruityLemonade/cdj-850-mods): see its `mods/usbb_*` folders and [docs/usbb-link-firmware.md](https://github.com/FruityLemonade/cdj-850-mods/blob/main/docs/usbb-link-firmware.md). The CDJ-850 emulator is [cdj-850-emulator](https://github.com/FruityLemonade/cdj-850-emulator).

The commands below, and the check scripts in `tools/`, expect both checkouts next to this one (`../cdj-850-mods`, `../cdj-850-emulator`). Set `CDJ_MODS` and `CDJ_EMULATOR` to use other locations; `CDJ850_EMU_DIR` is still accepted for the emulator. A script exits with a message when a checkout is missing.

## Browse and play a computer-hosted export

Run these commands from the USBdjLink project folder. Set `CDJ_EMULATOR` to the emulator checkout in each terminal that runs its tools. Start with a legacy rekordbox Device Library export whose root contains `PIONEER/rekordbox/export.pdb`, the analysis tree, and the audio files. Use the existing raw FAT stick image if the emulator setup already made one.

```sh
export CDJ_EMULATOR="$HOME/Documents/cdj-850-emulator"
"$CDJ_EMULATOR/.venv/bin/python" "$CDJ_EMULATOR/scripts/media/make_usb_image.py" \
  /path/to/export /tmp/cdj850-export.img 256
cargo run --locked -- serve /tmp/cdj850-export.img
```

The Rust server is useful on an emulator checkout that builds QEMU without its tools. If `qemu-nbd` is available, it can serve the same image at the same address.

```sh
qemu-nbd --persistent --shared=4 --read-only --format=raw \
  --bind=127.0.0.1 --port=10809 /tmp/cdj850-export.img
```

The emulator binary also has QEMU's embedded NBD server. To use it, run a second QEMU process with an empty machine, then start the server from its monitor. In the deck launch command below, use `nbd://127.0.0.1:10809/export` for this named export.

```sh
"$CDJ_EMULATOR/qemu-build-eb/qemu-system-sh4eb" -M none -nodefaults -display none -monitor stdio \
  -drive if=none,id=export,format=raw,file=/tmp/cdj850-export.img,readonly=on
```

```text
(qemu) nbd_server_start 127.0.0.1:10809
(qemu) nbd_server_add export
```

In another terminal, launch the deck. Replace the flash path with a build containing `waveform` and `bpm_decimals` to check the mods. QEMU takes all guest writes in a disposable overlay, so the deck can open files for update while Rust serves the original read-only image over [NBD](https://github.com/NetworkBlockDevice/nbd/blob/master/doc/proto.md).

```sh
"$CDJ_EMULATOR/qemu-build-eb/qemu-system-sh4eb" -M cdj850 \
  -drive "if=pflash,format=raw,file=$CDJ_EMULATOR/extract/cdj850/flash_cdj850.bin,snapshot=on" \
  -drive if=none,id=export,format=raw,file=nbd://127.0.0.1:10809/,snapshot=on \
  -device usb-storage,drive=export,port=1
```

Select **USB**, use the rotary encoder to open a playlist and load a track, then use **PLAY/PAUSE** and **CUE**. For audible output on macOS, set `CDJ_DSP_AUDIO=1:3000:150:450` and add `-audio coreaudio` to QEMU. Check **INFO** for the waveform and the grid BPM. A track with a fractional or variable grid BPM makes it easy to tell whether `bpm_decimals` is following the grid. Check beat markers in the waveform's close or mid zoom.

## Probe the rear USB-B port

```sh
cargo run --locked -- probe
```

Start a fresh deck with `CDJ_USBF_HOST=27020` and press **PC**. The app asks the emulator's USB host relay to send a real control transfer to the guest firmware. Success prints `Verified CDJ-850 USB-B GET_DESCRIPTOR round trip (08e4:0157)`.

```sh
CDJ_USBF_HOST=27020 CDJ850_PANEL_SCRIPT=3000:pc:300 \
  "$CDJ_EMULATOR/qemu-build-eb/qemu-system-sh4eb" -M cdj850 -display none -monitor none -serial none \
  -icount shift=5,sleep=off \
  -drive "if=pflash,format=raw,file=$CDJ_EMULATOR/extract/cdj850/flash_cdj850.bin,snapshot=on"
```

## Read sector 0 through the rear USB-B port

The firmware mods live in cdj-850-mods (`mods/usbb_sector`, see [docs/usbb-link-firmware.md](https://github.com/FruityLemonade/cdj-850-mods/blob/main/docs/usbb-link-firmware.md)). The mod tools run from that checkout and read the stock flash from the emulator's `extract/` folder.

Build a separate emulator flash with the `usbb_sector` firmware mod for CDJ-850 MAIN 1.13. Use the same raw export image as for the NBD setup.

```sh
export CDJ_EMULATOR="$HOME/Documents/cdj-850-emulator"
export CDJ_MODS="$HOME/Documents/cdj-850-mods"
(
  cd "$CDJ_MODS"
  python3 mods/patch_main.py --model cdj850 --flash "$CDJ_EMULATOR/extract/cdj850/flash_cdj850.bin" \
    /tmp/usbdjlink-sector-flash.bin usbb_sector
)
cargo run --locked -- read-sector /tmp/cdj850-export.img
```

With the Rust app listening, start the emulated deck in a second terminal. The panel script presses **PC** so the deck enumerates over its rear port.

```sh
CDJ_USBF_HOST=27020 CDJ850_PANEL_SCRIPT=6000:pc:300 \
  "$CDJ_EMULATOR/qemu-build-eb/qemu-system-sh4eb" -M cdj850 -display none -monitor none -serial none \
  -icount shift=5,sleep=off \
  -drive if=pflash,format=raw,file=/tmp/usbdjlink-sector-flash.bin,snapshot=on
```

A successful run prints `Verified all 512 bytes of export sector 0 through the CDJ-850 USB-B port`.

The app reads the first 512 bytes of the export image and sends them over endpoint 0 using vendor request `0x5a` (`bmRequestType=0x40`). The guest firmware receives the sector in RAM. The app requests the same bytes back (`bmRequestType=0xc0`) and exits successfully only if all 512 bytes match. Both requests use zero for `wValue` and `wIndex`, and 512 for `wLength`. The app and QEMU use the existing loopback UDP control relay. This exercises the port and guest firmware in PC mode. FAT mounting and playback over USB-B are later steps.

## Play an export over the rear USB-B port

Build an emulator flash with the `usbb_link` firmware mod for CDJ-850 MAIN 1.13. Press **USB** and **PC** together to open the drive list. A second press within 250 ms counts as the same gesture, and a key that drops out of the panel frames for less than 60 ms still counts as held. Turn and push the rotary selector to mount an export as drive `C` and open its stock rekordbox browser. **BACK** at the export's top menu returns to the drive list. Press **USB** alone or repeat **USB+PC** to restore USB-A host mode. The check script exercises two exports and also tests boot, USB-A browsing and stock PC mode.

```sh
export CDJ_EMULATOR="$HOME/Documents/cdj-850-emulator"
export CDJ_MODS="$HOME/Documents/cdj-850-mods"
(
  cd "$CDJ_MODS"
  python3 mods/patch_main.py --model cdj850 --flash "$CDJ_EMULATOR/extract/cdj850/flash_cdj850.bin" \
    /tmp/usbdjlink-link-flash.bin usbb_link usbb_link_irq usbb_link_source usbb_link_keys \
    usbb_link_display usbb_phase_display usbb_phase_tx \
    usbb_tempo_keys usbb_tempo_pitch usbb_tempo_display usbb_tempo_flash \
    usbb_save_cue usbb_delete_cue usbb_store_memory_cue \
    usbb_remove_memory_cue usbb_remove_legacy_cue usbb_record_history usbb_prepare_toggle
  python3 mods/payloadbuild.py /tmp/usbb_link_payload.bin usbb_link
)
cargo build --locked
"$CDJ_EMULATOR/.venv/bin/python" tools/check_usbb_link.py \
  --flash /tmp/usbdjlink-link-flash.bin --map /tmp/usbb_link_payload.map
```

`tools/check_usbb_shared_media.py` copies the stick it is given, saves and deletes cues on two decks, verifies that only the track's `ANLZ0000.DAT` changed, and restarts the bridge to confirm the cues persist. Its source image stays untouched.

`tools/check_usb_hotplug.py` (like every check script, it also needs `CDJ_MODS`, which supplies `trace_block_layer.py`) uses the same flash and map. It inserts sticks into an empty selector, ejects a source above the highlighted one, pulls the playing source and reinserts a stick under a reused BSD device name. The test drives the debug bridge's `fixture` command, where stdin lines stand in for Disk Arbitration events.

```sh
"$CDJ_EMULATOR/.venv/bin/python" tools/check_usb_hotplug.py \
  --flash /tmp/usbdjlink-link-flash.bin --map /tmp/usbb_link_payload.map
```

To drive the emulator yourself, start the bridge and boot the deck with this flash and `CDJ_USBF_HOST=27020`. Both bridge commands accept up to eight images. An unnamed image uses its FAT volume label, with the file stem as a fallback. A folder holding an export works in place of an image: the bridge presents it as a read-only FAT32 volume, so cue edits and History stay in bridge memory.

```sh
cargo run --locked -- link /tmp/cdj850-export.img --drive 'SECOND SET=/tmp/second-export.img'
```

Point `GUI_QEMU` at a current CDJ-850 QEMU build when running the emulator check. It needs vendor bulk endpoints on USB-B and a fresh USB-A attach event when the controller returns to host mode. See the [block layer notes](docs/cdj850-block-layer.md#usb-b-drive-selector) for the updated wire protocol.

### Share a library across USB-connected CDJ-850s

Run one bridge process for the library, then connect each CDJ-850's rear USB-B port to the same computer and press **USB+PC** on each deck. Use the same `usbb_link` firmware you use for one deck.

```sh
cargo run --locked --release -- link-usb /tmp/cdj850-export.img
```

Each deck can independently browse, load and play from the same export, and can join or leave while another deck is playing. **MEMORY** and **DELETE** share saved memory cues and loops live, and the bridge writes them to the track's `PIONEER/USBANLZ/.../ANLZ0000.DAT` as a CDJ-850 does on USB-A. That write is one coordinated bridge write per export, never a deck's raw FAT write; the source is no longer read-only. A read-only image or stick is served read-only and the bridge warns that edits stay in memory. Played markers remain session-shared, hot cues are unchanged, and every other block write stays in each deck's temporary overlay.

**TAG TRACK** shares one Tag List per export, as linked NXS2 players share one per storage device. A track tagged or removed on one deck appears on the others, an open **TAG LIST** view updates in place, and a deck that connects later receives the current list. A deck applies changes from the others while its browser is open, which is when the stock Tag List can change, and catches up when you next open it. Like the stock list, it lives in memory and is cleared when the bridge stops. Adding a whole folder with one press is not shared yet.

Every deck still writes its own History into its overlay, as on USB-A. The bridge also keeps one History for the whole set, in play order across all decks, and skips a track that repeats the previous entry. It appends this to the export's `PIONEER/rekordbox/export.pdb` as a `HISTORY nnn` playlist, starting a new one for each bridge run, so rekordbox can import the set as it does a stock player's History. The bridge reserves free pages in `export.pdb` when it opens a writable export, so the file never grows while decks have it mounted. When those pages run out, or on a read-only source, the set's History stays in bridge memory and the bridge prints a warning.

### Compare beat phase on two CDJ-850s

Connect both decks to the same bridge process and play two tracks with rekordbox beat grids. On either deck, press **INFO** and turn the rotary selector to **Page 2**. The bottom dot-matrix row shows two bars of your deck's scrolling beat grid, and the red strip below it shows two bars of the other deck's grid. The wider markers are downbeats. The center tick in the bottom row marks the current playback instant. If the other deck pauses or its timing expires, the red strip clears and the local grid stays visible. In the experimental build, **UTILITY → PHASE METER** enables or disables the page.

The emulator uses a separate relay port for each deck. Pass both ports to one bridge, using the corresponding `CDJ_USBF_HOST` in each deck's environment.

```sh
cargo run --locked -- link --port 27020 --port 27021 /tmp/cdj850-export.img
```

The two-deck check verifies the dot-matrix and red-strip packets through the emulated panel link, as well as INFO navigation and peer pause, resume, and disconnect.

```sh
"$CDJ_EMULATOR/.venv/bin/python" tools/check_usbb_phase.py \
  --flash /tmp/usbdjlink-link-flash.bin --map /tmp/usbb_link_payload.map
```

### Match tempo on two CDJ-850s

Play rekordbox-analyzed tracks on both linked decks. On the deck you want to follow, hold **BEAT SELECT** and tap **TEMPO**. The other deck's tempo fader sets the reference. **INFO → Page 2** shows `TEMPO SYNC` while the follower is tracking the reference. Choose a tempo range on the follower that covers the required pitch.

Repeat **BEAT SELECT + TEMPO** to turn sync off. While the bridge keeps the follower's role, the deck holds its last synced tempo even if the master stops sending timing, for example in the last moments of its track. It exits sync after 1.5 seconds without a valid reference once that role is gone. If the fader is away from the applied pitch, the deck shows `MATCH FADER` and holds that speed until the fader crosses it.

```sh
"$CDJ_EMULATOR/.venv/bin/python" tools/check_usbb_tempo.py \
  --flash /tmp/usbdjlink-link-flash.bin --map /tmp/usbb_link_payload.map
```

### Align beats on two CDJ-850s

Hold **BEAT SELECT** and tap **INFO** on the follower to start Beat Sync. You can also use this chord while Tempo Sync is active to switch between the two modes. INFO Page 2 shows `BEAT ALIGN` while the beats converge and `BEAT SYNC` when they settle.

When Beat Sync engages during playback, the follower snaps forward or backward to the nearest position on its beat grid that matches the master's beat phase. The jump uses buffered audio. The bar positions can stay different, and INFO Page 2 still shows each deck's downbeats. Once the beats line up, a small speed bend tracks the remaining timing error. Cueing, scratching, reverse, and local loops suspend correction until normal forward playback resumes.

A jog nudge during playback switches the follower to **Tempo Sync**. The wheel applies the stock bend, your timing adjustment stays in place, and the deck keeps following the master's BPM. INFO Page 2 shows `TEMPO SYNC`. Press **BEAT SELECT + INFO** again to snap back to the nearest matching beat.

Beat Sync never bends the follower's tempo to chase a jump. If either deck jumps off the beat grid while Beat Sync is engaged, for example with an off-beat Hot Cue, a loop that is not a whole number of beats, a loop exit, REV or a scratch, the follower switches to **Tempo Sync** at the master's tempo and keeps the new offset. Jumps by whole beats, such as quantized Hot Cues, whole-beat loops and Slip returns, keep Beat Sync. Press **BEAT SELECT + INFO** to snap back to the nearest matching beat.

With **Beat Sync** and **Quantize** on, press **PLAY** on the cued or paused follower to start at the next matching beat phase on the master. A cue on a beat starts on the next usable master beat. Press PLAY again before the start to cancel. A cue or track change also cancels the queued start. If the master clock is unavailable when you press PLAY or drops before the scheduled beat, the deck starts normally from the cue or paused position.

When the master pauses or finishes its track, its playing follower automatically takes over at its current speed in either Beat Sync or Tempo Sync. This includes a follower you just nudged. **INFO → Page 2** shows `SYNC MASTER`. If the fader is away from the held speed, move it across that setting to take local control. The new master keeps its role if the former master resumes.

The two-deck checks use QEMU's real-time clock mode. The alignment check exercises snaps in both directions, checks for sustained lock within one eighth of a beat while the downbeats remain offset, and verifies that a jog nudge leaves the follower in Tempo Sync until Beat Sync is re-engaged. The transport check exercises queued Play with and without clock loss, a pause handoff after a jog nudge, and a handoff at natural track end. Pass `--work-dir` to retain the logs and panel captures.

```sh
"$CDJ_EMULATOR/.venv/bin/python" tools/check_usbb_beat.py \
  --flash /tmp/usbdjlink-link-flash.bin --map /tmp/usbb_link_payload.map
"$CDJ_EMULATOR/.venv/bin/python" tools/check_usbb_sync_transport.py \
  --flash /tmp/usbdjlink-link-flash.bin --map /tmp/usbb_link_payload.map
```

### Serve flash drives directly on macOS

Build the bridge, then run the compiled binary with `sudo` for read access to the raw USB volumes. You can start with no sticks plugged in.

```sh
cargo build --locked --release
sudo ./target/release/cdj850-bridge link-usb
```

Connect each deck's rear USB-B port and press **USB+PC** on each. Plug sticks holding a legacy rekordbox Device Library (`PIONEER/rekordbox/export.pdb`) into the Mac. FAT32 and FAT16 sticks with 512-byte sectors are read raw, which is what needs `sudo`. exFAT and Mac OS Extended (HFS+) sticks are read through their macOS mount point and served to the deck as a FAT32 volume built from their files; files of 4 GiB or more are left out. On every format, memory cues and History are saved to the stick. The current `usbb_link` firmware refreshes each deck's selector as macOS mounts or ejects sticks. With older drive-selector firmware, leave and reenter USB+PC mode to reload the list. The bridge can stay running either way.

The deck mounts one source at a time. Return to the selector with **BACK** from the top-level rekordbox menu before ejecting the active stick. If the active stick disappears, the updated firmware returns to the selector; if it was playing, Browse reopens by itself once the next stick finishes mounting. Saving a memory cue or loop writes the track's ANLZ file on the stick through the macOS mount point; the bridge rechecks the disk's media ID and mount path before each write. Stop the bridge and eject the stick before removing it.

Add `--auto-usb` when combining automatic detection with explicit images, for example `sudo ./target/release/cdj850-bridge link-usb --auto-usb /tmp/cdj850-export.img`. Images and sticks share the eight-entry selector.

### Run the bridge on Linux or Windows

`cargo build --locked --release` builds the same commands on Linux and Windows. Two steps differ from macOS:

- **Linux:** the deck needs a udev rule so the bridge can claim its link interface without root. Install [tools/linux/70-cdj850-bridge.rules](tools/linux/70-cdj850-bridge.rules) and replug the deck. The kernel configures the deck itself, and ALSA keeps its audio and MIDI interfaces.
- **Windows:** interface 5 of the deck needs the WinUSB driver. In [Zadig](https://zadig.akeo.ie/), choose **Options > List All Devices**, pick the CDJ-850's interface 5 and install WinUSB. This is needed once per deck and USB port. Leave the other interfaces on their Windows drivers.

With `link-usb` and no exports, or with `--auto-usb`, the bridge serves every mounted stick that holds `PIONEER/rekordbox/export.pdb`. On Linux that includes any mount of a block device on a USB bus. On Windows it includes any removable or fixed drive letter other than the system drive. The bridge checks for new sticks once a second. Every file system is read through its mount and served to the deck as a FAT32 volume built from its files, so no raw access or root is needed. Files of 4 GiB or more are left out. Memory cues and History are written through the mount. The bridge checks the device (Linux) or volume serial number (Windows) before each write.

`--lan` works on both. On Windows, allow the bridge through the firewall when asked. A Windows build with LAN support needs [patches/0002](patches/0002-Build-on-Windows-Unix-only-volume-helpers-fall-back.patch) applied to prolink until the upstream crate builds on Windows. Without it, use `--no-default-features`. Neither platform has been run against a deck yet; CI only builds them and runs the tests.

### Browse a LAN player's stick

Add `--lan` to either bridge command to list the USB and SD media of Pro DJ Link players on the network, such as a CDJ-2000 or an XDJ-1000, in each 850's selector as `USB at PLAYER2` or `SD at PLAYER2`. Use `--lan-interface en5` to pick the network interface instead of guessing. The bridge only listens for players and reads their media over NFS; it never announces itself, so it cannot take a player number. A player's stick is read-only: cue edits and History made on the 850 stay in bridge memory.

```sh
sudo ./target/release/cdj850-bridge link-usb --auto-usb --lan
```

Players export their media without sharing a directory listing, so the bridge builds each drive from the files that `export.pdb` names: audio, analysis and artwork. Other files on the stick are not visible. The bridge checks each mounted slot every 3 seconds and replaces the drive when the stick is ejected or its export changes. This has run only in the emulator against a loopback NFS server (`tools/check_usbb_lan.py`), not yet against a physical player.

LAN support uses [prolink](https://github.com/usr-ein/prolink), which is GPL-3.0-only, so a bridge built with it is distributed under GPL-3.0. `cargo build --no-default-features` builds the bridge without LAN support under GPL-2.0-or-later.

## Design for playback over USB-B

1. **Keep the FAT volume and switch its backing transport.** The current browser resolves tracks through `export.pdb` and loads their analysis and audio through the same mounted filesystem. The block I/O adapter is the volume's driver function at `vol+0x18`, the stock SCSI dispatcher `0x0C01D2BC`. Both FAT and HFS+ read through it. A payload driver can mount the USB-B medium as drive `C` by replaying the stock attach sequence in `usbh_msc_attach_drive` (`0x0C01CC54`), so the stock USB source UI works unchanged. The 850 stays electrically in USB device mode. The `usbb_ramdisk` mod checks this in the emulator. With USB-A empty, it mounts a FAT image from RAM as drive `C` through a payload driver, and the deck selects USB, loads and plays from it. See [the block layer notes](docs/cdj850-block-layer.md) for the addresses, the mount sequence and how to rerun the check.
2. **Extend the sector proof to a deck-initiated read transport.** Both ports share one USB controller. On **USB+PC**, the mod switches it to the rear port and keeps the deck in player mode. The mod adds vendor interface 5 with bulk OUT `0x04` and bulk IN `0x85`. After the app's hello on EP0, the deck sends its catalogue and NBD requests on bulk IN, and the replies come back on bulk OUT. The `link-usb` command uses the same protocol over a cable through [nusb](https://github.com/kevinmehall/nusb).
3. **Mount and exercise native playback.** Feed the same image used by the NBD setup to the USB-B implementation. Preserve `PQTZ` and the waveform tags in `ANLZ` files byte for byte. `bpm_decimals` uses the firmware's current grid beat and pitch. The waveform mod gets its moving detail from decoded PCM and uses analysis for fallback and beat markers. Match the same playlist, loaded title, BPM, waveform and cue position in both runs. The bridge keeps ordinary firmware writes in a disposable overlay for each deck; the shared memory-cue ANLZ write is the one coordinated source write.
4. **Measure random reads.** Start with 8 KiB reads and verify a memory cue jump and repeated jog seeks. Record load time, cue time and audio underruns. Test disconnect during a read and a clean remount. Profile the resulting firmware workload with the SH7263 cache model. Then repeat these on the physical deck with `link-usb`.

The first USB-B playback milestone is a title from a computer-hosted playlist loaded, played and cued using the deck's controls, with the grid BPM and waveform visible. LAN integration can use the same host-side media backend after that milestone.

## Open-source components and prior work

- **rekordbox exports and fixtures.** Keep real rekordbox exports intact. The repository's fixture builder already uses [baken](https://github.com/M-Igashi/baken), which can write the conventional Device Library and reuse existing analysis files. This provides a way to generate test exports with a known grid and cue positions.
- **LAN integration.** [prolink](https://github.com/usr-ein/prolink) has Rust implementations of discovery, virtual-player behavior, dbserver and NFS. Its `prolink-rekordbox` crate also reads the library and analysis files independently of the deck. The bridge uses its discovery, NFS client and library reader for `--lan`, and its NFS server as the loopback player in `tools/check_usbb_lan.py`. Its server support can later advertise a computer-hosted export to LAN players.
- **USB device implementation.** Keep the 850's existing enumeration and use the Linux [R8A66597 gadget driver](https://github.com/torvalds/linux/blob/master/drivers/usb/gadget/udc/r8a66597-udc.c) as a reference for pipe and FIFO behavior. Use the SH7263 register offsets already implemented by the emulator.
- **USB Link Export precedent.** Pioneer shipped [USB Link Export on the CDJ-2000NXS2](https://www.pioneerdj.com/en/news/2016/cdj-2000nxs2-driver-update/). A descriptor and traffic capture from that setup could help identify the transport. Pioneer’s release note establishes the feature but provides no specification for the USB protocol or CDJ-850 compatibility.
