# Contributing to USBdjLink

Bug reports, test results from real decks and fixes are all welcome. This page covers where things go and what a pull request needs. The [README](README.md) explains how to use the bridge.

Reports are most useful for what we haven't tried ourselves: the Windows build with a real deck, real Pro DJ Link players with `--lan`, and a real CDJ-350.

## Is this the right repository?

USBdjLink has two halves: the bridge app on the computer, and a mod on the deck. This repository has the bridge.

| Your change is about | Repository |
|---|---|
| The bridge, `cdj850-bridge` | This one |
| What the CDJ-850 does or shows (`mods/usbb_link`) | [cdj-850-mods](https://github.com/FruityLemonade/cdj-850-mods) |
| What the CDJ-350 does or shows (`mods/usbb_link`) | [cdj-350-mods](https://github.com/FruityLemonade/cdj-350-mods) |
| The emulator | [cdj-850-emulator](https://github.com/FruityLemonade/cdj-850-emulator) |

## Report a problem

[Open an issue](https://github.com/FruityLemonade/USBdjLink/issues/new) with:

- what happened, what you expected, and the steps to make it happen again
- the output of `cdj850-bridge --version`, your system, and the full command you ran
- the player, and the version its **UTILITY** menu shows
- what the bridge printed around the problem

Please don't attach your rekordbox export. It holds your music and your library.

## Set up

Install Rust from [rustup.rs](https://rustup.rs/). It picks the version in `rust-toolchain.toml` by itself.

```sh
git clone https://github.com/FruityLemonade/USBdjLink.git
cd USBdjLink
cargo build --locked
cargo test --locked
```

On Windows, add `--no-default-features` to both, which leaves out LAN support.

You don't need a deck for most work. [Running against the emulator](docs/emulator-and-tests.md) shows how to connect the bridge to an emulated CDJ-850 and how to run the check scripts.

## Where things go

| Path | What's in it |
|---|---|
| `src/main.rs` | The commands |
| `src/link.rs`, `src/usbb.rs`, `src/usb.rs` | The link to the deck, in the emulator and over a real cable |
| `src/phase.rs`, `src/wave.rs` | Sync, phase meter and waveforms |
| `src/anlz.rs`, `src/pdb.rs`, `src/metadata.rs` | rekordbox files, cues, the Tag List and History |
| `src/fat.rs`, `src/vfat.rs`, `src/mounts.rs`, `src/volumes.rs` | Images, folders and USB sticks |
| `src/lan.rs`, `examples/` | Pro DJ Link players on the network |
| `tools/check_*.py` | Checks that run the bridge against the emulator |
| `patches/` | Changes the prolink library still needs |
| `docs/` | How it works, the wire protocol and the [roadmap](docs/roadmap.md) |

Unit tests go at the bottom of the file they test.

## Change the bridge

- **The link protocol** has two ends. If you change what is sent, the mod has to change too, so open a pull request in each repository and link them. Keep older firmware working where you can, say which firmware version the change needs, and update the [protocol notes](docs/cdj850-block-layer.md).
- **Be careful with writes.** People run this with the stick that holds their set. The bridge writes cues and History to the source and keeps every other write of the deck away from it. A change to that needs tests.
- **Keep it building without `lan`.** The LAN library doesn't build on Windows yet, and it has a different license (see below). Run `cargo test --locked --no-default-features` too.
- **Don't reformat whole files.** The code isn't formatted with `cargo fmt`, so running it buries your change.

## Rules

- **Never commit Pioneer's firmware**, a rekordbox export or music.
- **"Tested" means tested on a real deck.** The emulator and a simulated player don't count. Say exactly what you ran and where. "Not tested on a deck" is a fine answer.
- **Trust the code over the docs.** If you find a page that is wrong, fix it in the same pull request.
- **Start new source files** with an `SPDX-License-Identifier: GPL-2.0-or-later` comment, like the others.

## Open a pull request

Branch from `main` and keep each pull request to one topic. Two small ones are easier to review than one large one. Before you open it, run:

```sh
cargo test --locked
cargo test --locked --no-default-features
```

If you changed sync, cues, the drive list or ejecting, run the matching [check script](docs/emulator-and-tests.md#check-scripts) too.

In the description, say:

- what changes for the person using it
- how you tested it: unit tests, emulator, or a real deck, and on which system
- what is still open

GitHub builds and tests code changes on macOS, Linux and Windows. The owner merges, sets the version number and publishes the release.

By contributing, you agree that your work is released under [GPL-2.0-or-later](LICENSE), like the rest of the bridge. A bridge built with LAN support is distributed under GPL-3.0, because of the library it uses ([details](README.md#licence)).
