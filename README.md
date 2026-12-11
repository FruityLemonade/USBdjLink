# USBdjLink

The Rust app serves a computer-hosted rekordbox export to QEMU over NBD with `serve`, checks rear USB-B communication with `probe`, verifies a 512-byte export sector through USB-B with `read-sector`, and serves exports to the CDJ-850's USB+PC drive selector with `link` (emulator) or `link-usb` (USB cable). On macOS, `link-usb` can serve flash drives directly as they are plugged in.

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
    /tmp/usbdjlink-link-flash.bin usbb_link usbb_link_irq usbb_link_source usbb_link_keys usbb_link_display
  python3 mods/payloadbuild.py /tmp/usbb_link_payload.bin usbb_link
)
cargo build --locked
"$CDJ_EMULATOR/.venv/bin/python" tools/check_usbb_link.py \
  --flash /tmp/usbdjlink-link-flash.bin --map /tmp/usbb_link_payload.map
```

`tools/check_usb_hotplug.py` (both scripts also need `CDJ_MODS`, which supplies `trace_block_layer.py`) uses the same flash and map. It inserts sticks into an empty selector, ejects a source above the highlighted one, pulls the playing source and reinserts a stick under a reused BSD device name. The test drives the debug bridge's `fixture` command, where stdin lines stand in for Disk Arbitration events.

```sh
"$CDJ_EMULATOR/.venv/bin/python" tools/check_usb_hotplug.py \
  --flash /tmp/usbdjlink-link-flash.bin --map /tmp/usbb_link_payload.map
```

To drive the emulator yourself, start the bridge and boot the deck with this flash and `CDJ_USBF_HOST=27020`. Both bridge commands accept up to eight images. An unnamed image uses its FAT volume label, with the file stem as a fallback.

```sh
cargo run --locked -- link /tmp/cdj850-export.img --drive 'SECOND SET=/tmp/second-export.img'
```

Point `GUI_QEMU` at a current CDJ-850 QEMU build when running the emulator check. It needs vendor bulk endpoints on USB-B and a fresh USB-A attach event when the controller returns to host mode. See the [block layer notes](docs/cdj850-block-layer.md#usb-b-drive-selector) for the updated wire protocol.

### Share a library across USB-connected CDJ-850s

Run one bridge process for the library, then connect each CDJ-850's rear USB-B port to the same computer and press **USB+PC** on each deck. Use the same `usbb_link` firmware you use for one deck.

```sh
cargo run --locked --release -- link-usb /tmp/cdj850-export.img
```

Each deck can independently browse, load and play from the same export, and can join or leave while another deck is playing. Each USB session keeps its own temporary write overlay for each export. Those writes disappear when that session ends. The source image and the copies seen by other decks stay untouched.

### Serve flash drives directly on macOS

Build the bridge, then run the compiled binary with `sudo` for read access to the raw USB volumes. You can start with no sticks plugged in.

```sh
cargo build --locked --release
sudo ./target/release/cdj850-bridge link-usb
```

Connect each deck's rear USB-B port and press **USB+PC** on each. Plug FAT-formatted sticks with 512-byte sectors and a legacy rekordbox Device Library (`PIONEER/rekordbox/export.pdb`) into the Mac. The current `usbb_link` firmware refreshes each deck's selector as macOS mounts or ejects sticks. With older drive-selector firmware, leave and reenter USB+PC mode to reload the list. The bridge can stay running either way.

The deck mounts one source at a time. Return to the selector with **BACK** from the top-level rekordbox menu before ejecting the active stick. If the active stick disappears, the updated firmware returns to the selector; if it was playing, Browse reopens by itself once the next stick finishes mounting. Deck writes are held in memory. Keep the export unchanged on the Mac while the deck has it open.

Add `--auto-usb` when combining automatic detection with explicit images, for example `sudo ./target/release/cdj850-bridge link-usb --auto-usb /tmp/cdj850-export.img`. Images and sticks share the eight-entry selector.

## Design for playback over USB-B

1. **Keep the FAT volume and switch its backing transport.** The current browser resolves tracks through `export.pdb` and loads their analysis and audio through the same mounted filesystem. The block I/O adapter is the volume's driver function at `vol+0x18`, the stock SCSI dispatcher `0x0C01D2BC`. Both FAT and HFS+ read through it. A payload driver can mount the USB-B medium as drive `C` by replaying the stock attach sequence in `usbh_msc_attach_drive` (`0x0C01CC54`), so the stock USB source UI works unchanged. The 850 stays electrically in USB device mode. The `usbb_ramdisk` mod checks this in the emulator. With USB-A empty, it mounts a FAT image from RAM as drive `C` through a payload driver, and the deck selects USB, loads and plays from it. See [the block layer notes](docs/cdj850-block-layer.md) for the addresses, the mount sequence and how to rerun the check.
2. **Extend the sector proof to a deck-initiated read transport.** Both ports share one USB controller. On **USB+PC**, the mod switches it to the rear port and keeps the deck in player mode. The mod adds vendor interface 5 with bulk OUT `0x04` and bulk IN `0x85`. After the app's hello on EP0, the deck sends its catalogue and NBD requests on bulk IN, and the replies come back on bulk OUT. The `link-usb` command uses the same protocol over a cable through [nusb](https://github.com/kevinmehall/nusb).
3. **Mount and exercise native playback.** Feed the same image used by the NBD setup to the USB-B implementation. Preserve `PQTZ` and the waveform tags in `ANLZ` files byte for byte. `bpm_decimals` uses the firmware's current grid beat and pitch. The waveform mod gets its moving detail from decoded PCM and uses analysis for fallback and beat markers. Match the same playlist, loaded title, BPM, waveform and cue position in both runs. The bridge keeps firmware writes in a disposable overlay for each deck.
4. **Measure random reads.** Start with 8 KiB reads and verify a memory cue jump and repeated jog seeks. Record load time, cue time and audio underruns. Test disconnect during a read and a clean remount. Profile the resulting firmware workload with the SH7263 cache model. Then repeat these on the physical deck with `link-usb`.

The first USB-B playback milestone is a title from a computer-hosted playlist loaded, played and cued using the deck's controls, with the grid BPM and waveform visible. LAN integration can use the same host-side media backend after that milestone.

## Open-source components and prior work

- **rekordbox exports and fixtures.** Keep real rekordbox exports intact. The repository's fixture builder already uses [baken](https://github.com/M-Igashi/baken), which can write the conventional Device Library and reuse existing analysis files. This provides a way to generate test exports with a known grid and cue positions.
- **LAN integration.** [prolink](https://github.com/usr-ein/prolink) has Rust implementations of discovery, virtual-player behavior, dbserver and NFS. Its `prolink-rekordbox` crate also reads the library and analysis files independently of the deck. Verify its client path against one LAN deck first, then use its server support to advertise a computer-hosted export. The first 850 test only needs the local image.
- **USB device implementation.** Keep the 850's existing enumeration and use the Linux [R8A66597 gadget driver](https://github.com/torvalds/linux/blob/master/drivers/usb/gadget/udc/r8a66597-udc.c) as a reference for pipe and FIFO behavior. Use the SH7263 register offsets already implemented by the emulator.
- **USB Link Export precedent.** Pioneer shipped [USB Link Export on the CDJ-2000NXS2](https://www.pioneerdj.com/en/news/2016/cdj-2000nxs2-driver-update/). A descriptor and traffic capture from that setup could help identify the transport. Pioneer’s release note establishes the feature but provides no specification for the USB protocol or CDJ-850 compatibility.
