# Running USBdjLink against the emulator

This page is for development. It shows how to run the bridge against an emulated CDJ-850 from [cdj-850-emulator](https://github.com/FruityLemonade/cdj-850-emulator), and how to run the check scripts in `tools/`. For everyday use with real decks, see the [README](../README.md).

## Setup

The commands below, and the check scripts in `tools/`, expect these checkouts next to this one:

| Checkout | Used for |
| --- | --- |
| `../cdj-850-emulator` | QEMU build, stock flash in `extract/`, Python venv and media tools |
| `../cdj-850-mods` | The `usbb_*` firmware mods, `patch_main.py`, `payloadbuild.py` and `tools/trace_block_layer.py` |

Set `CDJ_EMULATOR` and `CDJ_MODS` to use other locations (`CDJ850_EMU_DIR` is still accepted for the emulator). A script exits with a message when a checkout is missing. Run the commands from the USBdjLink folder.

```sh
export CDJ_EMULATOR="$HOME/Documents/cdj-850-emulator"
export CDJ_MODS="$HOME/Documents/cdj-850-mods"
```

Start with a legacy rekordbox Device Library export whose root contains `PIONEER/rekordbox/export.pdb`, the analysis tree and the audio files. Turn it into a raw FAT image (or reuse the stick image the emulator setup already made):

```sh
"$CDJ_EMULATOR/.venv/bin/python" "$CDJ_EMULATOR/scripts/media/make_usb_image.py" \
  /path/to/export /tmp/cdj850-export.img 256
```

## Bridge commands

| Command | What it does |
| --- | --- |
| `serve IMAGE` | Serves an image to QEMU's USB-A port over [NBD](https://github.com/NetworkBlockDevice/nbd/blob/master/doc/proto.md), read-only. |
| `probe` | Sends a real `GET_DESCRIPTOR` control transfer to the emulated deck's rear USB-B port. |
| `read-sector IMAGE` | Round-trips sector 0 of an image through the `usbb_sector` mod. |
| `link IMAGE...` | Serves exports to the `usbb_link` drive selector through the emulator's UDP relay. |
| `link-usb [IMAGE...]` | The same over a real USB cable (see the README). |

## Browse and play an export over NBD (USB-A)

```sh
cargo run --locked -- serve /tmp/cdj850-export.img
```

The Rust server is useful on an emulator checkout that builds QEMU without its tools. If `qemu-nbd` is available, it can serve the same image at the same address:

```sh
qemu-nbd --persistent --shared=4 --read-only --format=raw \
  --bind=127.0.0.1 --port=10809 /tmp/cdj850-export.img
```

The emulator binary also has QEMU's embedded NBD server. Run a second QEMU process with an empty machine, then start the server from its monitor. In the deck launch command below, use `nbd://127.0.0.1:10809/export` for this named export.

```sh
"$CDJ_EMULATOR/qemu-build-eb/qemu-system-sh4eb" -M none -nodefaults -display none -monitor stdio \
  -drive if=none,id=export,format=raw,file=/tmp/cdj850-export.img,readonly=on
```

```text
(qemu) nbd_server_start 127.0.0.1:10809
(qemu) nbd_server_add export
```

In another terminal, launch the deck. Replace the flash path with a build containing `waveform` and `bpm_decimals` to check those mods. QEMU takes all guest writes in a disposable overlay, so the deck can open files for update while the bridge serves the original read-only image.

```sh
"$CDJ_EMULATOR/qemu-build-eb/qemu-system-sh4eb" -M cdj850 \
  -drive "if=pflash,format=raw,file=$CDJ_EMULATOR/extract/cdj850/flash_cdj850.bin,snapshot=on" \
  -drive if=none,id=export,format=raw,file=nbd://127.0.0.1:10809/,snapshot=on \
  -device usb-storage,drive=export,port=1
```

Select **USB**, use the rotary encoder to open a playlist and load a track, then use **PLAY/PAUSE** and **CUE**. For audible output on macOS, set `CDJ_DSP_AUDIO=1:3000:150:450` and add `-audio coreaudio` to QEMU. Check **INFO** for the waveform and the grid BPM. A track with a fractional or variable grid BPM makes it easy to tell whether `bpm_decimals` follows the grid. Check beat markers in the waveform's close or mid zoom.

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

Build a separate emulator flash with the `usbb_sector` mod for CDJ-850 MAIN 1.13 (see [usbb-link-firmware.md](https://github.com/FruityLemonade/cdj-850-mods/blob/main/docs/usbb-link-firmware.md) in cdj-850-mods). Use the same raw export image as for NBD.

```sh
(
  cd "$CDJ_MODS"
  python3 mods/patch_main.py --model cdj850 --flash "$CDJ_EMULATOR/extract/cdj850/flash_cdj850.bin" \
    /tmp/usbdjlink-sector-flash.bin usbb_sector
)
cargo run --locked -- read-sector /tmp/cdj850-export.img
```

With the bridge listening, start the emulated deck in a second terminal. The panel script presses **PC** so the deck enumerates over its rear port.

```sh
CDJ_USBF_HOST=27020 CDJ850_PANEL_SCRIPT=6000:pc:300 \
  "$CDJ_EMULATOR/qemu-build-eb/qemu-system-sh4eb" -M cdj850 -display none -monitor none -serial none \
  -icount shift=5,sleep=off \
  -drive if=pflash,format=raw,file=/tmp/usbdjlink-sector-flash.bin,snapshot=on
```

A successful run prints `Verified all 512 bytes of export sector 0 through the CDJ-850 USB-B port`.

The app sends the first 512 bytes of the image over endpoint 0 with vendor request `0x5a` (`bmRequestType=0x40`). The guest firmware keeps the sector in RAM. The app requests the same bytes back (`bmRequestType=0xc0`) and exits successfully only if all 512 bytes match. Both requests use zero for `wValue` and `wIndex`, and 512 for `wLength`, over the emulator's loopback UDP control relay.

## Play an export over the rear USB-B port

Build an emulator flash with the `usbb_link` mod and its payload map:

```sh
(
  cd "$CDJ_MODS"
  python3 mods/patch_main.py --model cdj850 --flash "$CDJ_EMULATOR/extract/cdj850/flash_cdj850.bin" \
    /tmp/usbdjlink-link-flash.bin usbb_link usbb_link_irq usbb_link_source usbb_link_keys \
    usbb_link_display usbb_phase_display usbb_phase_tx \
    usbb_tempo_keys usbb_tempo_pitch usbb_tempo_display usbb_master_led usbb_tempo_flash \
    usbb_save_cue usbb_delete_cue usbb_store_memory_cue \
    usbb_remove_memory_cue usbb_remove_legacy_cue usbb_create_history usbb_record_history usbb_prepare_toggle
  python3 mods/payloadbuild.py /tmp/usbb_link_payload.bin usbb_link
)
cargo build --locked
```

To drive the emulator yourself, start the bridge and boot the deck with this flash and `CDJ_USBF_HOST=27020`. Both bridge commands accept up to eight images; `--drive 'NAME=PATH'` names one. An unnamed image uses its FAT volume label, with the file stem as a fallback. A folder holding an export works in place of an image.

```sh
cargo run --locked -- link /tmp/cdj850-export.img --drive 'SECOND SET=/tmp/second-export.img'
```

For two emulated decks, give each its own relay port and pass both to one bridge, using the matching `CDJ_USBF_HOST` in each deck's environment:

```sh
cargo run --locked -- link --port 27020 --port 27021 /tmp/cdj850-export.img
```

Point `GUI_QEMU` at a current CDJ-850 QEMU build when running the emulator checks. It needs vendor bulk endpoints on USB-B and a fresh USB-A attach event when the controller returns to host mode. See the [block layer notes](cdj850-block-layer.md#usb-b-drive-selector) for the wire protocol.

## Check scripts

All checks take the flash and map built above and run with the emulator's Python:

```sh
"$CDJ_EMULATOR/.venv/bin/python" tools/check_usbb_link.py \
  --flash /tmp/usbdjlink-link-flash.bin --map /tmp/usbb_link_payload.map
```

| Script | What it checks |
| --- | --- |
| `check_usbb_link.py` | Two exports in the selector, boot, USB-A browsing, stock PC mode, both exit gestures and a bridge restart during a mount. |
| `check_usbb_shared_media.py` | Copies the stick it is given, saves and deletes cues on two decks, verifies that only the track's `ANLZ0000.DAT` changed, and restarts the bridge to confirm the cues persist. The source image stays untouched. |
| `check_usb_hotplug.py` | Inserts sticks into an empty selector, ejects a source above the highlighted one, pulls the playing source and reinserts a stick under a reused BSD device name. It drives the bridge's `fixture` command, where stdin lines stand in for Disk Arbitration events. |
| `check_usbb_eject.py` | Linux, as root. Two decks share an export on a real loop mount: USB STOP is refused while the other deck or another program uses it, then unmounts it while playing and from the drive list. A loop saved during the press must be on the stick, and a mount in another namespace must not be called safe. Needs a debug bridge. |
| `check_usbb_phase.py` | The two-deck phase meter: dot-matrix and red-strip packets, INFO navigation, and peer pause, resume and disconnect. |
| `check_usbb_tempo.py` | Tempo Sync on two decks. |
| `check_usbb_beat.py` | Beat Sync snaps in both directions, sustained lock within one eighth of a beat while downbeats stay offset, and a jog nudge leaving the follower in Tempo Sync. |
| `check_usbb_sync_transport.py` | Queued Play with and without clock loss, a pause handoff after a jog nudge, and a handoff at natural track end. |
| `check_usbb_master.py` | BEAT SELECT + MASTER TEMPO on the follower and on the master, in both sync modes, and sync carrying over to the next track on either until it is switched off. |
| `check_usbb_three_decks.py` | Two decks follow a third at its tempo at the same time, whichever leads. Roles and tempo only: three emulated decks run too slowly to check the beats or a handoff. |
| `check_usbb_history.py`, `check_usbb_tag_list.py` | The shared set History and Tag List. |
| `check_usbb_lan.py`, `check_usbb_lan_master.py`, `check_lan_serve.py` | LAN player media against a loopback NFS server built from prolink. |
| `check_lan_sync.sh` | Linux, as root; no emulator. The master role passing between two 850s with made-up reports and a prolink player, over a virtual network cable. |

Every Python check script also needs `CDJ_MODS`, which supplies `trace_block_layer.py`. The two-deck sync checks use QEMU's real-time clock mode. Pass `--work-dir` to keep the logs and panel captures.

## Unit tests

```sh
cargo test --locked
```

CI ([bridge.yml](../.github/workflows/bridge.yml)) builds and tests on macOS, Linux and Windows. Windows builds with `--no-default-features` until [patches/0002](../patches/0002-Build-on-Windows-Unix-only-volume-helpers-fall-back.patch) is in prolink upstream.
