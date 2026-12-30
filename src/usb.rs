// SPDX-License-Identifier: GPL-2.0-or-later
//! The link over a real USB cable: the `usbb_link` vendor interface of a CDJ-850
//! or CDJ-350 plugged into this computer, through nusb.
//!
//! The deck's audio, MIDI and HID interfaces stay with the system's drivers; only
//! the vendor interface (5) is claimed. It has no kernel driver on macOS or Linux.
//! On Windows it needs WinUSB bound to interface 5 (for example with Zadig).
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{self, ErrorKind};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nusb::transfer::{Bulk, ControlIn, ControlType, In, Out, Recipient, TransferError};
use nusb::{DeviceId, Endpoint, Interface, MaybeFuture};

use crate::link::{Endpoints, Transport};

const VENDOR_ID: u16 = 0x08e4;
/// The players with the link, by USB product ID.
const PLAYERS: [(u16, &str); 2] = [(0x0157, "CDJ-850"), (0x0156, "CDJ-350")];
const LINK_INTERFACE: u8 = 5;
/// Bulk IN transfers kept queued, one packet each, as the relay delivers them.
const IN_FLIGHT: usize = 8;
const OUT_TIMEOUT: Duration = Duration::from_secs(5);
const DISCOVERY_INTERVAL: Duration = Duration::from_millis(500);
/// How long the deck may sit on USB unconfigured before the bridge says so.
const UNCONFIGURED_WARNING: Duration = Duration::from_secs(8);

/// The model name of a player that can run the link.
fn player_name(vendor_id: u16, product_id: u16) -> Option<&'static str> {
    PLAYERS
        .iter()
        .find(|(id, _)| vendor_id == VENDOR_ID && *id == product_id)
        .map(|(_, name)| *name)
}

pub(crate) struct UsbLink {
    interface: Interface,
    endpoints: Endpoints,
    bulk_in: RefCell<Endpoint<Bulk, In>>,
    bulk_out: RefCell<Endpoint<Bulk, Out>>,
}

fn detached() -> io::Error {
    io::Error::new(ErrorKind::ConnectionAborted, "player detached")
}

fn device_error(error: nusb::Error) -> io::Error {
    match error.kind() {
        nusb::ErrorKind::Disconnected => detached(),
        // Gone between listing and opening, as while the deck re-enumerates.
        nusb::ErrorKind::NotFound => io::Error::new(ErrorKind::NotFound, error),
        _ => io::Error::other(error),
    }
}

/// A failed bulk transfer: anything but a detach makes the link say hello again.
fn bulk_error(error: TransferError) -> io::Error {
    match error {
        TransferError::Disconnected => detached(),
        error => io::Error::new(ErrorKind::Interrupted, format!("bulk transfer: {error}")),
    }
}

/// The bulk IN and OUT endpoints of the link interface, as the deck describes them.
fn link_endpoints(device: &nusb::Device) -> io::Result<Endpoints> {
    // Unconfigured: the host is still enumerating the deck, or gave up on it.
    let config = device
        .active_configuration()
        .map_err(|error| io::Error::new(ErrorKind::WouldBlock, error))?;
    let interface = config
        .interface_alt_settings()
        .find(|i| i.interface_number() == LINK_INTERFACE && i.alternate_setting() == 0)
        .filter(|i| i.class() == 0xff)
        .ok_or_else(|| {
            io::Error::new(
                ErrorKind::NotFound,
                "the player has no active link interface",
            )
        })?;
    let bulk = |dir: nusb::transfer::Direction| {
        interface
            .endpoints()
            .find(|e| {
                e.direction() == dir && e.transfer_type() == nusb::descriptors::TransferType::Bulk
            })
            .map(|e| e.address())
    };
    match (
        bulk(nusb::transfer::Direction::In),
        bulk(nusb::transfer::Direction::Out),
    ) {
        (Some(bulk_in), Some(bulk_out)) => Ok(Endpoints { bulk_in, bulk_out }),
        _ => Err(io::Error::new(
            ErrorKind::InvalidData,
            "the player's link interface lacks a bulk endpoint",
        )),
    }
}

impl UsbLink {
    fn open(info: &nusb::DeviceInfo) -> io::Result<Self> {
        let device = info.open().wait().map_err(device_error)?;
        // macOS enumerates the deck but never selects its configuration (no
        // driver of its own claims it), so the link does.
        if device.active_configuration().is_err() {
            device.set_configuration(1).wait().map_err(|error| {
                match error.kind() {
                    nusb::ErrorKind::Disconnected => detached(),
                    // Not ready (kIOReturnNotReady while the deck is still
                    // enumerating) or opened by another process for a moment:
                    // try again on the next poll.
                    _ => io::Error::new(ErrorKind::WouldBlock, error),
                }
            })?;
        }
        let endpoints = link_endpoints(&device)?;
        let interface = device
            .claim_interface(LINK_INTERFACE)
            .wait()
            .map_err(device_error)?;
        let bulk_in = interface
            .endpoint::<Bulk, In>(endpoints.bulk_in)
            .map_err(device_error)?;
        let bulk_out = interface
            .endpoint::<Bulk, Out>(endpoints.bulk_out)
            .map_err(device_error)?;
        Ok(Self {
            interface,
            endpoints,
            bulk_in: RefCell::new(bulk_in),
            bulk_out: RefCell::new(bulk_out),
        })
    }

    /// Keep discovering players while each claimed interface runs independently.
    pub(crate) fn serve_all(
        mut on_poll: impl FnMut(),
        serve: impl Fn(&Self, &str) -> io::Result<()> + Send + Sync + 'static,
    ) -> io::Result<()> {
        let serve = Arc::new(serve);
        let mut players: HashMap<DeviceId, JoinHandle<()>> = HashMap::new();
        let mut open_failures = HashMap::new();
        let mut listing_failed = false;
        println!("Watching for CDJ-850 and CDJ-350 USB links (press USB+PC on each deck)");
        loop {
            on_poll();
            players.retain(|_, player| !player.is_finished());
            let devices = match nusb::list_devices().wait() {
                Ok(devices) => {
                    listing_failed = false;
                    devices.filter(|d| player_name(d.vendor_id(), d.product_id()).is_some())
                }
                Err(error) => {
                    if !listing_failed {
                        eprintln!("USB device scan failed ({error}). Still trying.");
                        listing_failed = true;
                    }
                    thread::sleep(DISCOVERY_INTERVAL);
                    continue;
                }
            };
            let mut present = HashSet::new();
            for info in devices {
                // Identical players may report the same serial number.
                let id = info.id();
                present.insert(id);
                if players.contains_key(&id) {
                    continue;
                }
                let model = player_name(info.vendor_id(), info.product_id()).unwrap_or("Player");
                let name = format!("{model} USB {}:{}", info.bus_id(), info.device_address());
                let link = match Self::open(&info) {
                    Ok(link) => link,
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::NotFound | ErrorKind::ConnectionAborted
                        ) =>
                    {
                        continue;
                    }
                    Err(error) => {
                        let (since, warned) =
                            open_failures.entry(id).or_insert((Instant::now(), false));
                        if !*warned
                            && (error.kind() != ErrorKind::WouldBlock
                                || since.elapsed() >= UNCONFIGURED_WARNING)
                        {
                            eprintln!(
                                "{name}: cannot open link interface ({error}). Still trying."
                            );
                            *warned = true;
                        }
                        continue;
                    }
                };
                open_failures.remove(&id);
                let serve = Arc::clone(&serve);
                let worker = thread::Builder::new().name(name.clone()).spawn(move || {
                    println!(
                        "{name}: configured link interface {LINK_INTERFACE} \
                         (bulk IN 0x{:02x}, bulk OUT 0x{:02x})",
                        link.endpoints.bulk_in, link.endpoints.bulk_out
                    );
                    match serve(&link, &name) {
                        Err(error) if error.kind() == ErrorKind::ConnectionAborted => {
                            println!("{name}: detached");
                        }
                        Err(error) => eprintln!("{name}: {error}. Reopening link interface."),
                        Ok(()) => {}
                    }
                });
                match worker {
                    Ok(worker) => {
                        players.insert(id, worker);
                    }
                    Err(error) => {
                        eprintln!("Cannot start a player's link session ({error}). Still trying.")
                    }
                }
            }
            open_failures.retain(|id, _| present.contains(id));
            thread::sleep(DISCOVERY_INTERVAL);
        }
    }
}

impl Transport for UsbLink {
    /// Takes back every queued bulk IN transfer and resets both data toggles. The
    /// hello that follows restarts the deck's pipes at DATA0 too, then posts the
    /// pending request again; the deck holds it until a transfer is queued.
    fn reset(&self) -> io::Result<()> {
        let mut bulk_in = self.bulk_in.borrow_mut();
        bulk_in.cancel_all();
        while bulk_in.pending() > 0 {
            match bulk_in.wait_next_complete(Duration::from_secs(1)) {
                Some(c) if c.status == Err(TransferError::Disconnected) => return Err(detached()),
                _ => {}
            }
        }
        bulk_in.clear_halt().wait().map_err(device_error)?;
        self.bulk_out
            .borrow_mut()
            .clear_halt()
            .wait()
            .map_err(device_error)
    }

    fn control_in(&self, setup: [u8; 8], deadline: Instant) -> io::Result<Vec<u8>> {
        let [kind, request, v0, v1, i0, i1, l0, l1] = setup;
        if kind != 0xc0 {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "only vendor device IN requests go to the deck",
            ));
        }
        let timeout = deadline.saturating_duration_since(Instant::now());
        self.interface
            .control_in(
                ControlIn {
                    control_type: ControlType::Vendor,
                    recipient: Recipient::Device,
                    request,
                    value: u16::from_le_bytes([v0, v1]),
                    index: u16::from_le_bytes([i0, i1]),
                    length: u16::from_le_bytes([l0, l1]),
                },
                timeout.max(Duration::from_millis(1)),
            )
            .wait()
            .map_err(|error| match error {
                TransferError::Disconnected => detached(),
                // A stall: the deck is not ready for the link yet.
                TransferError::Stall => io::Error::other(format!(
                    "USB control request 0x{kind:02x}/0x{request:02x} stalled"
                )),
                error => io::Error::new(ErrorKind::TimedOut, error),
            })
    }

    fn start(&self, endpoints: &Endpoints) -> io::Result<()> {
        if endpoints.bulk_in != self.endpoints.bulk_in
            || endpoints.bulk_out != self.endpoints.bulk_out
        {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "the deck's hello names other endpoints than its descriptor",
            ));
        }
        let mut bulk_in = self.bulk_in.borrow_mut();
        let packet = bulk_in.max_packet_size();
        while bulk_in.pending() < IN_FLIGHT {
            let buffer = bulk_in.allocate(packet);
            bulk_in.submit(buffer);
        }
        Ok(())
    }

    fn bulk_packet(&self, deadline: Instant) -> io::Result<Vec<u8>> {
        let mut bulk_in = self.bulk_in.borrow_mut();
        if bulk_in.pending() == 0 {
            return Err(io::Error::new(
                ErrorKind::Interrupted,
                "no bulk IN transfer queued",
            ));
        }
        let timeout = deadline.saturating_duration_since(Instant::now());
        let completion = bulk_in.wait_next_complete(timeout).ok_or_else(|| {
            io::Error::new(ErrorKind::TimedOut, "no bulk IN packet from the deck")
        })?;
        completion.status.map_err(bulk_error)?;
        let packet = completion.buffer[..completion.actual_len].to_vec();
        let empty = packet.is_empty();
        let mut buffer = completion.buffer;
        buffer.clear();
        buffer.set_requested_len(bulk_in.max_packet_size());
        bulk_in.submit(buffer);
        if empty {
            // Older usbb_link builds could commit a request header before the
            // FIFO switched pipes. A hello makes the deck send it again.
            return Err(io::Error::new(
                ErrorKind::Interrupted,
                "empty bulk IN packet from the deck",
            ));
        }
        Ok(packet)
    }

    fn send(&self, _endpoint: u8, data: &[u8]) -> io::Result<()> {
        let completion = self
            .bulk_out
            .borrow_mut()
            .transfer_blocking(data.to_vec().into(), OUT_TIMEOUT);
        completion.status.map_err(|error| match error {
            TransferError::Cancelled => io::Error::new(
                ErrorKind::Interrupted,
                format!(
                    "the deck took {} of {} reply bytes within {} s",
                    completion.actual_len,
                    data.len(),
                    OUT_TIMEOUT.as_secs()
                ),
            ),
            error => bulk_error(error),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::player_name;

    #[test]
    fn both_players_are_recognised_by_product_id() {
        assert_eq!(player_name(0x08e4, 0x0157), Some("CDJ-850"));
        assert_eq!(player_name(0x08e4, 0x0156), Some("CDJ-350"));
        assert_eq!(player_name(0x08e4, 0x0155), None);
        assert_eq!(player_name(0x1234, 0x0156), None);
    }
}
