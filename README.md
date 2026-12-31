# USBdjLink

**Play a rekordbox library from your computer on a Pioneer CDJ-850, over a USB cable.**

USBdjLink connects a computer to the rear USB-B port of one or more CDJ-850s. The deck shows the computer's rekordbox exports in a drive list, and you browse and play them with the deck's normal USB browser, as if a stick were plugged into the top. Two decks on the same computer can share memory cues, the Tag List and History, see each other's beat phase, and sync tempo and beats.

<p align="center">
  <img src="docs/images/connections.svg" width="800" alt="USB sticks with rekordbox exports plug into a computer running cdj850-bridge; the computer connects to each CDJ-850's rear USB-B port with a USB A-to-B cable, and optionally reaches Pro DJ Link players over Ethernet">
</p>

The sticks go into the computer, not the decks: while a deck is linked, its own top USB port is not used.

It has two halves:

| Part | Where it lives |
| --- | --- |
| **The bridge** (`cdj850-bridge`), a small command-line app for macOS, Linux and Windows | This repository |
| **The `usbb_link` firmware mod** for the CDJ-850 | [cdj-850-mods](https://github.com/FruityLemonade/cdj-850-mods), and in both builds of the [CDJ-850 firmware patcher](https://fruitylemonade.github.io/cdj-850-mods/) |

> [!WARNING]
> USBdjLink has been tested with real CDJ-850s, from macOS and from Linux on a Raspberry Pi 4. The Windows build has not been run against a deck yet, and LAN player support has only been tried against a simulated player. Keep a normal USB stick with you. The CDJ-350 link has only run in the emulator.

## What you need

- A Pioneer CDJ-850 running custom firmware from the [CDJ-850 patcher](https://fruitylemonade.github.io/cdj-850-mods/) (normal 1.65 or development 1.66; both include the link). Builds 1.60 and 1.61 work too, without the features marked below. A CDJ-350 works too, in the emulator so far, with the Experimental build 1.25 or later from the [CDJ-350 patcher](https://fruitylemonade.github.io/cdj-350-mods/).
- A USB A-to-B cable for each deck (a printer-style cable).
- A computer with macOS, Linux or Windows.
- A rekordbox **Device Library** export, the kind rekordbox writes to a USB stick: its root holds `PIONEER/rekordbox/export.pdb`, the analysis files and the music. It can be on a stick plugged into the computer, in a folder, or in a disk image.

## Quick start

### 1. Install the firmware

Open the [CDJ-850 patcher](https://fruitylemonade.github.io/cdj-850-mods/), give it the original Pioneer v1.13 `C850MAIN.UPD`, choose the **normal build**, and install the downloaded file from a FAT32 stick (hold **USB SELECT + RELOOP** while powering on). The patcher page has the full steps.

### 2. Download or build the bridge

Download the archive for your platform from [GitHub Releases](https://github.com/FruityLemonade/USBdjLink/releases/latest) and extract it:

- **macOS:** `aarch64` (Apple Silicon) or `x86_64` (Intel)
- **Linux:** `x86_64` or `aarch64` (Raspberry Pi / ARM64), statically linked and including `tools/linux/`
- **Windows:** `x86_64` (built without `--lan`)

The extracted folder contains `cdj850-bridge` (`cdj850-bridge.exe` on Windows).

Or build from source (install Rust from [rustup.rs](https://rustup.rs/) first):

```sh
git clone https://github.com/FruityLemonade/USBdjLink.git
cd USBdjLink
cargo build --locked --release
```

A source build puts the binary at `target/release/cdj850-bridge` (`target/release/cdj850-bridge.exe` on Windows); if you downloaded a prebuilt archive, run `./cdj850-bridge` from the extracted folder instead. Linux and Windows need one extra step the first time; see [Linux and Windows](#linux-and-windows).

### 3. Start it

Plug a stick with your rekordbox export into the computer and run:

```sh
sudo ./target/release/cdj850-bridge link-usb
```

It prints its version first, for example `USBdjLink 0.4.1`; `cdj850-bridge --version` shows it too. You can start with no sticks plugged in; the bridge picks them up as you insert them. `sudo` is only needed on macOS, to read FAT sticks directly. To serve a folder or image instead of a stick, name it:

```sh
./target/release/cdj850-bridge link-usb /path/to/export-folder
```

### 4. Play

1. Connect the deck's rear **USB-B** port to the computer.
2. Press **USB** and **PC** together. The deck shows a list of the bridge's drives.
3. Turn the rotary selector to an export and push it. The normal rekordbox browser opens.
4. Load and play tracks as usual.

**BACK** at the export's top menu returns to the drive list. Press **USB** alone, or **USB+PC** again, to go back to the top USB port. Before pulling a stick, [eject it with **USB STOP**](#eject-a-stick) on Linux, or stop the bridge and eject the stick on the computer.

## Features

### Libraries the bridge can serve

| Source | Notes |
| --- | --- |
| USB sticks plugged into the computer | Found automatically. FAT32, FAT16, exFAT and Mac OS Extended (HFS+) on macOS; any mounted file system on Linux and Windows. |
| A folder holding an export | Served read-only, so cue edits and History stay in the bridge's memory. |
| A FAT disk image | Useful for testing. |
| Media in Pro DJ Link players on the network | With `--lan`; see [LAN players](#browse-a-lan-players-stick). |

Up to eight drives appear in each deck's list at once. Files of 4 GiB or more are left out of sticks that are not FAT. Add `--auto-usb` to serve plugged-in sticks alongside named images or folders, and `--drive 'NAME=PATH'` to give a drive its own name in the list; otherwise it uses the volume label.

### Eject a stick

With the bridge on Linux, such as a Raspberry Pi, hold **USB STOP** for about two seconds to eject a stick from the deck. In the browser or while playing, it ejects the stick you are on and stops the track. In the drive list, it ejects the highlighted one. Pull the stick once the deck shows `SAFE TO REMOVE` under its name: the bridge has then closed its files and unmounted it.

| Message | Meaning |
| --- | --- |
| `SAFE TO REMOVE` | The stick is unmounted. Plug it in again to use it again. |
| `STILL IN USE` | Do not pull it. Another deck has the stick open and nothing was stopped, or another program on the computer is using it and the stick returns to the list. |
| `EJECT FAILED` | Do not pull it. The computer could not unmount the stick; the bridge prints why. The bridge is probably not allowed to, see [Linux and Windows](#linux-and-windows). |
| `CANNOT EJECT` | The drive is a folder, a disk image or a LAN player's stick. |

This needs deck firmware with the eject and a bridge that has it. With an older version of either, or a bridge on macOS or Windows, **USB STOP** does nothing in link mode. LAN players reading a stick through `--lan-serve` do not count as using it.

### Share a library across decks

Connect every CDJ-850 to the same computer and press **USB+PC** on each. One bridge serves them all, and decks can join or leave while another is playing.

- **Memory cues and loops** saved with **MEMORY** or removed with **DELETE** show up on the other decks straight away, and are written to the track's analysis file on the stick, the same way a CDJ-850 saves them on its top port. You see them later on USB-A or in rekordbox. Hot cues are not changed.
- **Tag List**: one list per export, shared live, as linked NXS2 players do. Like the stock list it is cleared when the bridge stops. Adding a whole folder with one press is not shared yet.
- **History**: the bridge writes one History for the whole set, in play order across all decks, to the export as a `HISTORY nnn` playlist that rekordbox can import. With CDJ-850 firmware 1.65 (normal) or 1.66 (development), or later, the decks use that one too. With older firmware each deck also keeps its own.
- **Played markers** (`*` in the browser, with the Browse mod) are shared for the session.

On a read-only source these edits stay in the bridge's memory, and it prints a warning.

### Beat phase meter

Press **INFO**, then push the rotary selector to open the phase meter, and push it again to go back to the waveform. The first row shows the sync status, the second the other deck's beats and the third your deck's, two bars at a time. Wider markers are downbeats, and the centre mark is the current moment. The other deck's beats clear if it pauses. **UTILITY → PHASE METER** turns it on or off. It only shows in USB link mode.

With CDJ-850 firmware before 1.65, turn the rotary selector to **Page 2** instead: your deck's beats are in the bottom row, the other deck's on the red strip below it. The CDJ-350 has its own version of the meter.

### Key marks

With CDJ-850 firmware 1.65 (normal) or 1.66 (development), or later, the track list puts a `!` in front of every key that mixes with the track on the master deck: the same Camelot number, one up or down, or the other letter. It goes by the keys you hear, so with **MASTER TEMPO** off the tempo counts. While no deck is master there are no marks.

### Beat Sync and Tempo Sync

Hold **BEAT SELECT** and tap **TEMPO** on the deck you want to follow the other (CDJ-350: hold **BPM LOCK** and tap **TEMPO RANGE**). It works like **SYNC** on Pioneer DJ's own players: press once for Beat Sync, press again to switch sync off.

- **Beat Sync** jumps to the nearest beat that matches the master's beat phase, then keeps the beats locked with small speed corrections. The phase meter shows `BEAT ALIGN`, then `BEAT SYNC` once locked. Bars can still differ; the meter shows each deck's downbeats.
- **Nudging the jog** drops to **Tempo Sync**: only the tempo stays matched, and your adjustment is kept. The phase meter shows `TEMPO SYNC`. To lock the beats again, switch sync off and on. Nudging the master does the same to the decks that follow it, with CDJ-850 firmware 1.65 (normal) or 1.66 (development), or later.
- **The tempo fader** has no effect while sync is on. When sync ends, the deck holds the speed (`MATCH FADER`) until you move the fader across it.
- **Sync stays on for the next track.** The deck waits (`SYNC WAIT`) and follows in Beat Sync as soon as the new track is loaded and the other deck plays. A track without a beat grid or outside the tempo range does not sync; the track after it can. A deck that is already playing on its own is not pulled to a deck started later; press **BEAT SELECT + TEMPO** for that. Switching the deck off clears the setting.

With CDJ-850 firmware 1.65 (normal) or 1.66 (development), or later, the INFO screen shows `SYNC`, `MASTR` or `OFF` below the BPM, and switching sync on picks the smallest tempo range that reaches the master. **WIDE** counts too, so a 174 BPM track follows an 87 BPM master at half speed. With older firmware, and on the CDJ-350, pick a range on the follower that covers the pitch it needs. For the closest sync, install the same patcher build on both decks.

- **Off-beat jumps** (an off-beat hot cue, a loop that is not a whole number of beats, a loop exit, **REV** or a scratch) also switch to Tempo Sync. Whole-beat jumps, such as quantized hot cues and whole-beat loops, keep Beat Sync.
- **Cueing, scratching, reverse and loops** pause the correction until normal playback resumes.
- **Quantized start**: with Beat Sync and **Quantize** on, pressing **PLAY** on a cued or paused follower starts it on the next matching master beat. A press up to a quarter beat late counts for the beat just passed: the deck starts at once and skips ahead by what it missed. Press PLAY again before the beat to cancel.

### Choose the master

Hold **BEAT SELECT** (CDJ-350: **BPM LOCK**) and tap **MASTER TEMPO** on a playing deck to make it the master. Master Tempo itself does not change. While a deck is the sync master its **PC** button is lit next to **USB**; the other deck lights only **USB**. If the deck was following, the two swap places: the old master now follows it in the same sync mode, without a jump. On the master itself, the same keys pass the role to another playing deck. This needs matching versions of the bridge and the deck firmware. If the deck does not become master (older firmware shows `MASTER REFUSED`), the bridge is older, or a player on the LAN is the master and did not hand the role over.

- **More than two decks**: every deck with sync on follows the master. This has not been tested with three real decks yet.
- **First deck to play**: while no deck is master, the first one that plays a track with a beat grid takes the role.
- **Master handoff**: when the master pauses, ends its track or loads another, a playing follower takes over as master at its current speed, and any other followers follow it. If sync is on for the old master, it follows with its next track.

### Sync with LAN players

**Not tested with a real player yet**, only with a simulated one. Each CDJ-850 can join a Pro DJ Link network as a player of its own, so that it follows the master there, and other players can follow it. **MASTER** on a player and **BEAT SELECT + MASTER TEMPO** on an 850 take the role from each other.

Each 850 needs its own address on the computer's network interface. It has to be free, in the same network and lower than the computer's address. On a Mac at `169.254.20.9`, for two 850s:

```sh
sudo ifconfig en5 alias 169.254.20.2 netmask 255.255.255.255
sudo ifconfig en5 alias 169.254.20.3 netmask 255.255.255.255
sudo ./target/release/cdj850-bridge link-usb --auto-usb --lan-interface en5 \
  --lan-deck-address 169.254.20.2,169.254.20.3
```

The addresses are gone after a restart. Players have the numbers 1 to 4, so two 850s leave room for two others. Close rekordbox first: it uses the same network ports.

### Browse a LAN player's stick

Add `--lan` to list the USB and SD media of Pro DJ Link players on the same network, such as a CDJ-2000 or XDJ-1000, in each CDJ-850's drive list as `USB at PLAYER2` or `SD at PLAYER2`.

```sh
sudo ./target/release/cdj850-bridge link-usb --auto-usb --lan
```

Use `--lan-interface en5` to pick the network interface. With `--lan` alone the bridge only listens; it never joins the network as a player. A player's media is read-only, and only the files its `export.pdb` names (music, analysis, artwork) are visible. Ejecting the stick on the player removes it from the list within a few seconds. This has so far run only in the emulator against a simulated player.

## Linux and Windows

The same build and commands work. One setup step differs from macOS:

- **Linux**: install the udev rule [tools/linux/70-cdj850-bridge.rules](tools/linux/70-cdj850-bridge.rules) (for example into `/etc/udev/rules.d/`) and replug the deck, so the bridge can use it without root. The deck's audio and MIDI interfaces keep working. The same steps apply on a Raspberry Pi; the bridge has been tested on a Raspberry Pi 4. To [eject sticks with **USB STOP**](#eject-a-stick), the bridge must be allowed to unmount them: it runs `umount`, then `udisksctl unmount`. Both work as root. If the bridge runs as another user and root mounts the sticks, for example from a udev rule, polkit refuses this until you allow it:
  1. Install the rule file for your polkit version (`pkaction --version`), after changing `pi` in it to the bridge's user: [50-cdj850-bridge-unmount.pkla](tools/linux/50-cdj850-bridge-unmount.pkla) for 0.105 (Debian 11), or [50-cdj850-bridge-unmount.rules](tools/linux/50-cdj850-bridge-unmount.rules) for 0.106 and later (Debian 12). Each says where it goes. It lets that user unmount any drive through udisks, not only USB sticks.
  2. To check it, stop the bridge and run `udisksctl unmount --no-user-interaction -b /dev/sda1` as that user, with your stick's partition. It should print `Unmounted`.
- **Linux, if you mount sticks yourself or automatically**: add the mount option `utf8` for FAT sticks. Without it, a Raspberry Pi lists characters such as `–` or `é` in file names as `?`. The bridge then takes the names from `export.pdb`, but it can't tell two apart that differ only in such characters.
- **Linux, if you mount sticks automatically**: turn off automatic repair. `systemd-mount` checks a stick each time it mounts it, and on FAT32 that can write repairs without asking. The repair tool renames files and folders to `FSCK0000.000`, and rekordbox and the decks then no longer find those tracks. Add `--fsck=no` to the `systemd-mount` command, or end the stick's `/etc/fstab` line with `0`.
- **Windows**: the deck's interface 5 needs the WinUSB driver. In [Zadig](https://zadig.akeo.ie/), choose **Options > List All Devices**, select the CDJ-850's interface 5 and install WinUSB. Do this once per deck and USB port, and leave the other interfaces alone. Allow the bridge through the firewall if you use `--lan`.

On both, every mounted stick holding `PIONEER/rekordbox/export.pdb` is served (on Windows, every drive letter except the system drive), with no root or raw access. The bridge checks the stick's identity before each write.

A Windows build with LAN support needs [patches/0002](patches/0002-Build-on-Windows-Unix-only-volume-helpers-fall-back.patch) applied to prolink until the upstream crate builds on Windows. Without it, build with `cargo build --locked --release --no-default-features`.

## Troubleshooting

- **The drive list says `NO DEVICE`.** The bridge is not running or cannot reach the deck. On Linux check the udev rule, on Windows the WinUSB driver.
- **A stick does not appear.** It needs a rekordbox Device Library (`PIONEER/rekordbox/export.pdb`) at its root. On macOS, FAT sticks need `sudo`. With old drive-selector firmware, leave and re-enter USB+PC to reload the list.
- **I want to eject the stick I'm playing from.** On Linux, hold [**USB STOP**](#eject-a-stick). Elsewhere, press **BACK** at the export's top menu first, then eject it on the computer. The bridge can keep files on a stick open after **BACK**, so if the computer says it is in use, stop the bridge first. If a playing stick disappears, the deck returns to the drive list and reopens the browser when the next one mounts.
- **Cue edits did not stick.** The source is read-only (a folder, a LAN player, or a read-only image). The bridge prints a warning when that is the case.

## How it works

The firmware mod adds a small vendor interface to the deck's rear USB port and, on **USB+PC**, switches the deck's single USB controller to that port while keeping it a player. The deck asks the bridge for its list of drives, then mounts the one you pick as its normal USB drive. Every sector the deck's own file system code reads is sent to the bridge as a block request, and the bridge answers it from the stick, folder or image. The deck's writes go to a temporary copy per deck, except for memory cues and History, which the bridge writes to the source itself. The same link carries each deck's beat timing, which the bridge relays to the others for the phase meter and sync.

More detail: [How USBdjLink works](docs/how-it-works.md) · [Wire protocol and firmware notes](docs/cdj850-block-layer.md) · [Pro DJ Link integration plan](docs/pro-dj-link-integration.md)

## Development

- [Contributing](CONTRIBUTING.md): where things go and what a pull request needs.
- [Changelog](CHANGELOG.md)
- [Running against the emulator](docs/emulator-and-tests.md): every bridge command, how to boot an emulated deck with the link firmware, and the check scripts in `tools/`.
- [Roadmap](docs/roadmap.md) and the phase checklists in `docs/`.
- `cargo test --locked` runs the unit tests. CI builds and tests on macOS, Linux and Windows.

The firmware side (`usbb_link`, `usbb_ramdisk`, `usbb_sector` and their build notes) is in [cdj-850-mods](https://github.com/FruityLemonade/cdj-850-mods): see its `mods/usbb_*` folders and [docs/usbb-link-firmware.md](https://github.com/FruityLemonade/cdj-850-mods/blob/main/docs/usbb-link-firmware.md).

## Related projects

| Project | What it is |
| --- | --- |
| [cdj-850-mods](https://github.com/FruityLemonade/cdj-850-mods) | Firmware mods for the CDJ-850 and their browser patcher |
| [cdj-350-mods](https://github.com/FruityLemonade/cdj-350-mods) | Firmware mods for the CDJ-350 and their browser patcher |
| [cdj-850-emulator](https://github.com/FruityLemonade/cdj-850-emulator) | Emulator for the CDJ-850, CDJ-350 and CDJ-400, used to develop and test the mods and this bridge |

## Licence

The bridge is [GPL-2.0-or-later](LICENSE). LAN support uses [prolink](https://github.com/usr-ein/prolink), which is GPL-3.0-only, so a bridge built with it (the default) is distributed under [GPL-3.0](LICENSES/GPL-3.0.txt). That covers the macOS and Linux downloads; the Windows one is built without it. `cargo build --no-default-features` builds it without LAN support under GPL-2.0-or-later.

USBdjLink is an unofficial project and is not affiliated with Pioneer DJ or AlphaTheta.
