// SPDX-License-Identifier: GPL-2.0-or-later
mod anlz;
mod fat;
#[cfg(feature = "lan")]
mod lan;
#[cfg(not(feature = "lan"))]
mod lan {
    //! Built without the `lan` feature: no player media.
    #[derive(Clone, Debug, Default)]
    pub struct Options;
    impl Options {
        pub(crate) fn enabled(&self) -> bool {
            false
        }
    }
    pub(crate) struct Offers;
    impl Offers {
        pub(crate) fn mount(&self, _: String, _: &str, _: &std::path::Path) {}
        pub(crate) fn unmount(&self, _: String) {}
    }
    pub(crate) fn watch(
        _: Options,
        _: std::sync::mpsc::Sender<crate::link::VolumeChange>,
        _: std::sync::Arc<crate::phase::Peers>,
    ) -> std::io::Result<Option<Offers>> {
        Ok(None)
    }
}
mod key;
mod link;
mod metadata;
mod nbd;
mod pdb;
mod phase;
mod pio;
mod usb;
mod usbb;
mod vfat;
#[cfg(target_os = "macos")]
mod volumes;
mod wave;
#[cfg(not(target_os = "macos"))]
#[path = "mounts.rs"]
mod volumes;

use std::io;
use std::path::Path;

const VERSION: &str = concat!("USBdjLink ", env!("CARGO_PKG_VERSION"));
const USAGE: &str =
    "usage: cdj850-bridge serve EXPORT.img [PORT] | probe [PORT] | read-sector EXPORT.img [PORT]\n\
     cdj850-bridge link [--port PORT]... [LAN] (EXPORT | --drive NAME=PATH)...\n\
     cdj850-bridge link-usb [--auto-usb] [LAN] [EXPORT | --drive NAME=PATH]...\n\
     LAN is [--lan | --lan-interface IF] [--lan-serve] [--lan-deck-address IP[,IP]].\n\
     EXPORT is a FAT image, or a folder served read-only. --lan adds the media in\n\
     Pro DJ Link players on the network. --lan-serve also offers the first two\n\
     folders and sticks to those players as a player's USB and SD slots;\n\
     --lan-interface lo0 serves on loopback only, for tests. --lan-deck-address\n\
     puts each connected 850 on the network as a player at one of these\n\
     addresses, which must be aliases on the interface already and lower than\n\
     the computer's own address there.";

fn port(arg: Option<&String>, default: u16) -> io::Result<u16> {
    arg.map_or(Ok(default), |arg| {
        arg.parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "expected a numeric port"))
    })
}

fn run_link(mut args: &[String], emulator: bool) -> io::Result<()> {
    let mut exports = Vec::new();
    let mut relay_ports = Vec::new();
    let mut auto_usb = args.is_empty() && !emulator;
    #[cfg_attr(not(feature = "lan"), allow(unused_mut))]
    let mut lan = lan::Options::default();
    // Keep the original `link FILE PORT` invocation.
    if emulator && args.len() == 2 && !args[0].starts_with('-') {
        if let Ok(legacy_port) = args[1].parse() {
            relay_ports.push(legacy_port);
            args = &args[..1];
        }
    }
    while let Some((arg, rest)) = args.split_first() {
        args = rest;
        match arg.as_str() {
            "--drive" => {
                let Some((name, path)) = args.first().and_then(|arg| arg.split_once('=')) else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "expected --drive NAME=PATH",
                    ));
                };
                if name.trim().is_empty() || path.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "drive name and path must be nonempty",
                    ));
                }
                exports.push((Path::new(path), Some(name)));
                args = &args[1..];
            }
            "--port" if emulator && !args.is_empty() => {
                relay_ports.push(port(args.first(), 27020)?);
                args = &args[1..];
            }
            // Emulated decks with this computer's real sticks: debug builds only.
            "--auto-usb" if !emulator || cfg!(debug_assertions) => auto_usb = true,
            #[cfg(feature = "lan")]
            "--lan" => lan.interface = Some(String::new()),
            #[cfg(feature = "lan")]
            "--lan-serve" => lan.serve = true,
            #[cfg(feature = "lan")]
            "--lan-deck-address" if !args.is_empty() => {
                for address in args[0].split(',') {
                    lan.deck_addresses.push(address.parse().map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidInput, "expected --lan-deck-address IP[,IP]")
                    })?);
                }
                args = &args[1..];
            }
            #[cfg(feature = "lan")]
            "--lan-interface" if !args.is_empty() => {
                lan.interface = Some(args[0].clone());
                args = &args[1..];
            }
            // Read one player directly, with its portmapper on PORT (111 on
            // real hardware). For tests against a local NFS server.
            #[cfg(feature = "lan")]
            "--lan-peer" if !args.is_empty() => {
                let (ip, portmap) = args[0].split_once(':').unwrap_or((&args[0], "111"));
                let bad = || io::Error::new(io::ErrorKind::InvalidInput, "expected --lan-peer IP[:PORT]");
                lan.peers.push((ip.parse().map_err(|_| bad())?, portmap.parse().map_err(|_| bad())?));
                args = &args[1..];
            }
            _ if !arg.starts_with('-') => exports.push((Path::new(arg), None)),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE)),
        }
    }
    eprintln!("{VERSION}");
    if emulator {
        if relay_ports.is_empty() {
            relay_ports.push(27020);
        }
        link::serve(&exports, &relay_ports, auto_usb, lan)
    } else {
        link::serve_usb(&exports, auto_usb, lan)
    }
}

fn run() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [arg] if arg == "--help" || arg == "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        [arg] if arg == "--version" || arg == "-V" => {
            println!("{VERSION}");
            Ok(())
        }
        [command, rest @ ..] if command == "serve" && (1..=2).contains(&rest.len()) => {
            nbd::serve(Path::new(&rest[0]), port(rest.get(1), 10809)?)
        }
        [command, rest @ ..] if command == "probe" && rest.len() <= 1 => {
            usbb::probe(port(rest.first(), 27020)?)
        }
        [command, rest @ ..] if command == "read-sector" && (1..=2).contains(&rest.len()) => {
            usbb::read_sector(Path::new(&rest[0]), port(rest.get(1), 27020)?)
        }
        [command, rest @ ..] if command == "link" => run_link(rest, true),
        [command, rest @ ..] if command == "link-usb" => run_link(rest, false),
        #[cfg(debug_assertions)]
        [command, folder, out] if command == "dump-volume" => {
            link::dump_volume(Path::new(folder), Path::new(out))
        }
        #[cfg(debug_assertions)]
        [command, rest @ ..] if command == "fixture" && rest.len() <= 1 => {
            link::fixture(port(rest.first(), 27020)?)
        }
        _ => Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE)),
    }
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}
