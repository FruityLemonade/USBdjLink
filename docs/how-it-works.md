# How USBdjLink works

This page explains what happens between the computer and the deck. For setup and use, see the [README](../README.md). For the firmware addresses and the exact wire format, see the [block layer notes](cdj850-block-layer.md).

## The short version

A stock CDJ-850 can read a USB stick from its top USB-A port, and it can act as a MIDI/HID controller on its rear USB-B port (**PC** mode), but not both at once: one USB controller serves both ports. USBdjLink keeps the deck a player while its rear port is connected to a computer, and makes the computer look like a USB stick.

```text
 computer                                   CDJ-850 (usbb_link firmware)
 ┌──────────────────────────────┐   USB    ┌──────────────────────────────┐
 │ cdj850-bridge                │  cable   │ rear USB-B, vendor iface 5   │
 │  - list of exports (≤ 8)     │◄────────►│  - drive selector (USB+PC)   │
 │  - block reads / writes      │  bulk    │  - payload block driver      │
 │  - shared cues, Tag List,    │  + EP0   │  - stock FAT + rekordbox     │
 │    History, beat phase       │          │    browser on drive C        │
 └──────────────────────────────┘          └──────────────────────────────┘
```

1. **The firmware mod.** The `usbb_link` mod in [cdj-850-mods](https://github.com/FruityLemonade/cdj-850-mods/tree/main/mods/usbb_link) switches the shared USB controller to the rear port when you press **USB+PC**, without entering stock PC mode, so playback keeps working. It adds a vendor interface (number 5) with one bulk OUT endpoint (`0x04`) and one bulk IN endpoint (`0x85`) next to the deck's stock MIDI and HID interfaces.
2. **Hello.** The bridge finds the deck (USB ID `08e4:0157`, or `08e4:0156` for the CDJ-350) and sends a vendor control request on endpoint 0. The deck answers with `UDJL`, its protocol version and the bulk endpoint addresses.
3. **Drive list.** The deck asks the bridge which exports it has and shows them in its own selector screen. The bridge can keep this list live, so sticks plugged into or pulled out of the computer show up or disappear.
4. **Block requests.** When you pick an export, the mod's block driver mounts it as drive `C` by replaying the deck's own USB mass-storage attach sequence. From then on the stock FAT driver and rekordbox browser run unchanged. Every sector they read becomes an [NBD](https://github.com/NetworkBlockDevice/nbd/blob/master/doc/proto.md)-style request on bulk IN; the bridge answers on bulk OUT with the data.
5. **Back out.** **BACK** at the export's top menu unmounts it and returns to the selector. **USB** alone, or **USB+PC** again, hands the controller back to the top USB-A port.

## What the bridge serves

The deck only ever sees a FAT volume. The bridge builds one from whatever source you give it:

| Source | How it reaches the deck |
| --- | --- |
| FAT16/FAT32 image file | Served block for block. |
| FAT stick on macOS (512-byte sectors) | Read raw from the disk device, which needs `sudo`. |
| Folder, exFAT, HFS+, any stick on Linux/Windows | Read through the computer's file system and presented as a read-only FAT32 volume built on the fly (`src/vfat.rs`). Files of 4 GiB or more are left out. |
| A LAN player's USB or SD slot (`--lan`) | Read over NFS from the player; the volume holds the files its `export.pdb` names. Always read-only. |

## Writes

The deck writes small files of its own while it uses a stick. The bridge keeps those writes in a separate in-memory overlay for each deck, so decks never corrupt the source or each other. There are two exceptions, both written by the bridge itself, never by a deck's raw FAT write:

- **Memory cues and loops.** When a deck saves or deletes one, the bridge rewrites the memory-cue section of that track's `PIONEER/USBANLZ/.../ANLZ0000.DAT` in the same form a CDJ-850 writes on USB-A. Hot cues and every other section stay byte for byte. On a stick it checks the disk's identity before each write.
- **History.** The bridge keeps one History for the whole set, in play order across all decks, and appends it to `export.pdb` as a `HISTORY nnn` playlist, so rekordbox can import it. It reserves the pages it needs when it opens the export, so the file never grows while a deck has it mounted. Each deck adds its own plays to the same playlist in its view of the drive.

On a read-only source both stay in bridge memory, and the bridge prints a warning.

## Sharing between decks

Each deck regularly sends a shared-metadata exchange for the loaded track. The bridge keeps one record per export and replies with what the other decks changed:

- memory cues and loops,
- played markers (with the Browse mod),
- the Tag List, which, like the stock list, lives in memory only.

## Beat phase and sync

About every 32 ms each deck reports its playing state, beat grid position and tempo to the bridge over endpoint 0. The bridge relays the other deck's timing back, which drives the INFO page 2 phase meter. For Tempo Sync and Beat Sync the bridge also assigns roles: one deck is master, and every deck that asks for sync follows it. When the master pauses or finishes its track, a playing follower takes over as master at its current speed, and the others follow that one. A playing deck can also claim the role (**BEAT SELECT + MASTER TEMPO**); if it was following, the old master is offered its place. Role handling lives in [`src/phase.rs`](../src/phase.rs); [`src/lan.rs`](../src/lan.rs) passes the role on to and from Pro DJ Link players.

## Transports

The same protocol runs over two transports:

- `link-usb`: a real USB cable, through [nusb](https://github.com/kevinmehall/nusb).
- `link`: the emulator's loopback UDP relay (`CDJ_USBF_HOST`), so everything can be tested in [cdj-850-emulator](https://github.com/FruityLemonade/cdj-850-emulator) first. See [Running against the emulator](emulator-and-tests.md).

## Design for playback over USB-B

These were the steps that took the link from a proof of concept to playback:

1. **Keep the FAT volume and switch its backing transport.** The browser resolves tracks through `export.pdb` and loads their analysis and audio through the same mounted file system. The block I/O adapter is the volume's driver function at `vol+0x18`, the stock SCSI dispatcher `0x0C01D2BC`. Both FAT and HFS+ read through it. A payload driver mounts the USB-B medium as drive `C` by replaying the stock attach sequence in `usbh_msc_attach_drive` (`0x0C01CC54`), so the stock USB source UI works unchanged. The 850 stays electrically in USB device mode. The `usbb_ramdisk` mod checked this in the emulator by mounting a FAT image from RAM as drive `C`.
2. **Extend the sector proof to a deck-initiated read transport.** On **USB+PC**, the mod switches the controller to the rear port and keeps the deck in player mode. After the app's hello on EP0, the deck sends its catalogue and NBD requests on bulk IN, and the replies come back on bulk OUT.
3. **Mount and exercise native playback.** Preserve `PQTZ` and the waveform tags in `ANLZ` files byte for byte. `bpm_decimals` uses the firmware's current grid beat and pitch. The waveform mod gets its moving detail from decoded PCM and uses analysis for fallback and beat markers.
4. **Measure random reads.** Start with 8 KiB reads and verify a memory cue jump and repeated jog seeks. Record load time, cue time and audio underruns. Test disconnect during a read and a clean remount. Profile the firmware workload with the SH7263 cache model, then repeat on the physical deck with `link-usb`.

The 850 switches one USB controller between its top and rear ports, so a stick in that same deck's top port cannot be shared live; the roadmap uses sticks connected to the computer or to an Ethernet-linked player instead.

## Open-source components and prior work

- **rekordbox exports and fixtures.** Keep real rekordbox exports intact. The fixture builder uses [baken](https://github.com/M-Igashi/baken), which writes the conventional Device Library and can reuse existing analysis files, to generate test exports with known grids and cue positions.
- **LAN integration.** [prolink](https://github.com/usr-ein/prolink) has Rust implementations of discovery, virtual-player behaviour, dbserver and NFS, and its `prolink-rekordbox` crate reads the library and analysis files. The bridge uses its discovery, NFS client and library reader for `--lan`, and its NFS server as the loopback player in `tools/check_usbb_lan.py`. See [Pro DJ Link integration](pro-dj-link-integration.md) for what full LAN support still needs.
- **USB device implementation.** The Linux [R8A66597 gadget driver](https://github.com/torvalds/linux/blob/master/drivers/usb/gadget/udc/r8a66597-udc.c) is the reference for pipe and FIFO behaviour, with the SH7263 register offsets already implemented by the emulator.
- **USB Link Export precedent.** Pioneer shipped [USB Link Export on the CDJ-2000NXS2](https://www.pioneerdj.com/en/news/2016/cdj-2000nxs2-driver-update/). Its release note establishes the feature but gives no protocol specification or CDJ-850 compatibility.
