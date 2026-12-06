// SPDX-License-Identifier: GPL-2.0-or-later
mod anlz;
mod fat;
mod link;
mod metadata;
mod nbd;
mod pdb;
mod phase;
mod usb;
mod usbb;
#[cfg(target_os = "macos")]
mod volumes;

use std::io;
use std::path::Path;

const USAGE: &str =
    "usage: cdj850-bridge serve EXPORT.img [PORT] | probe [PORT] | read-sector EXPORT.img [PORT]\n\
     cdj850-bridge link [--port PORT]... (EXPORT.img | --drive NAME=PATH)...\n\
     cdj850-bridge link-usb [--auto-usb] [EXPORT.img | --drive NAME=PATH]...";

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
            "--auto-usb" if !emulator => auto_usb = true,
            _ if !arg.starts_with('-') => exports.push((Path::new(arg), None)),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE)),
        }
    }
    if emulator {
        if relay_ports.is_empty() {
            relay_ports.push(27020);
        }
        link::serve(&exports, &relay_ports)
    } else {
        link::serve_usb(&exports, auto_usb)
    }
}

fn run() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [arg] if arg == "--help" || arg == "-h" => {
            println!("{USAGE}");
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
