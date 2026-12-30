// SPDX-License-Identifier: GPL-2.0-or-later
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::time::{Duration, Instant};

const CDJ850_ID: [u8; 4] = [0xe4, 0x08, 0x57, 0x01];
/// What the relay reports for a configured CDJ-850 and CDJ-350.
const PLAYERS: [&[u8]; 2] = [
    b"configured vid=08e4 pid=0157 ",
    b"configured vid=08e4 pid=0156 ",
];
const SECTOR_SIZE: u16 = 512;
const SECTOR_REQUEST: u8 = 0x5a;

/// Room for a long run of bulk IN packets: the emulator's clock can run ahead of
/// the bridge while the deck idles, and the relay does not wait for it.
#[cfg(unix)]
fn grow_receive_buffer(socket: &UdpSocket) {
    use std::os::fd::AsRawFd;
    use std::os::raw::{c_int, c_void};
    unsafe extern "C" {
        fn setsockopt(
            fd: c_int,
            level: c_int,
            name: c_int,
            value: *const c_void,
            len: u32,
        ) -> c_int;
    }
    #[cfg(target_os = "linux")]
    const SOCKET_LEVEL_AND_RCVBUF: (c_int, c_int) = (1, 8);
    #[cfg(not(target_os = "linux"))]
    const SOCKET_LEVEL_AND_RCVBUF: (c_int, c_int) = (0xffff, 0x1002);
    let (level, name) = SOCKET_LEVEL_AND_RCVBUF;
    // The largest size the system takes, from 8 MiB down.
    let mut size: c_int = 8 << 20;
    while size >= 1 << 20 {
        let value = &size as *const c_int as *const c_void;
        // SAFETY: a valid socket and a c_int option value of the given length.
        if unsafe { setsockopt(socket.as_raw_fd(), level, name, value, 4) } == 0 {
            return;
        }
        size /= 2;
    }
}

#[cfg(not(unix))]
fn grow_receive_buffer(_socket: &UdpSocket) {}

pub(crate) fn listen(port: u16) -> io::Result<UdpSocket> {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, port))?;
    grow_receive_buffer(&socket);
    println!(
        "Waiting for CDJ-850 USB-B relay on {}",
        socket.local_addr()?
    );
    Ok(socket)
}

pub(crate) struct Relay<'a> {
    socket: &'a UdpSocket,
    peer: SocketAddr,
    /// The bulk IN endpoint whose packets are kept while a control transfer runs.
    bulk_in: Cell<u8>,
    queued: RefCell<VecDeque<Vec<u8>>>,
}

/// A deck -> host datagram: endpoint byte, 8 bytes of guest time, payload.
fn bulk_payload(datagram: &[u8], endpoint: u8) -> Option<&[u8]> {
    match datagram {
        [ep, _, _, _, _, _, _, _, _, data @ ..] if *ep == endpoint => Some(data),
        _ => None,
    }
}

fn detached(datagram: &[u8]) -> bool {
    matches!(datagram, [0, status @ ..] if status == b"detached")
}

fn detached_error() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "CDJ-850 detached")
}

impl<'a> Relay<'a> {
    /// One datagram to an OUT endpoint of the deck.
    pub(crate) fn send(&self, endpoint: u8, data: &[u8]) -> io::Result<()> {
        let mut packet = Vec::with_capacity(1 + data.len());
        packet.push(endpoint);
        packet.extend_from_slice(data);
        self.socket.send_to(&packet, self.peer)?;
        Ok(())
    }

    pub(crate) fn wait(socket: &'a UdpSocket, deadline: Instant) -> io::Result<Self> {
        Self::wait_configured(socket, deadline, false)
    }

    pub(crate) fn wait_for_link(socket: &'a UdpSocket, deadline: Instant) -> io::Result<Self> {
        Self::wait_configured(socket, deadline, true)
    }

    fn wait_configured(socket: &'a UdpSocket, deadline: Instant, link: bool) -> io::Result<Self> {
        let mut buf = [0; 2048];
        loop {
            let (len, peer) = receive(socket, &mut buf, deadline)?;
            if let [0, status @ ..] = &buf[..len] {
                if PLAYERS.iter().any(|player| status.starts_with(player))
                    && (!link
                        || status
                            .split(|&b| b == b' ')
                            .any(|part| part == b"vendor_in=85"))
                {
                    println!("{}", String::from_utf8_lossy(status));
                    return Ok(Self {
                        socket,
                        peer,
                        bulk_in: Cell::new(0),
                        queued: RefCell::new(VecDeque::new()),
                    });
                }
            }
        }
    }

    pub(crate) fn control(
        &self,
        setup: [u8; 8],
        out: &[u8],
        deadline: Instant,
    ) -> io::Result<Vec<u8>> {
        self.control_matching(setup, out, deadline, |_| true)
    }

    pub(crate) fn control_matching(
        &self,
        setup: [u8; 8],
        out: &[u8],
        deadline: Instant,
        matches_reply: impl Fn(&[u8]) -> bool,
    ) -> io::Result<Vec<u8>> {
        let mut packet = Vec::with_capacity(9 + out.len());
        packet.push(0x80);
        packet.extend_from_slice(&setup);
        packet.extend_from_slice(out);
        self.socket.send_to(&packet, self.peer)?;

        let mut buf = [0; 2048];
        loop {
            let (len, from) = receive(self.socket, &mut buf, deadline)?;
            if from != self.peer {
                continue;
            }
            match &buf[..len] {
                datagram if detached(datagram) => return Err(detached_error()),
                [0x80, _, _, _, _, _, _, _, _, 0, data @ ..] => {
                    if matches_reply(data) {
                        return Ok(data.to_vec());
                    }
                }
                [0x80, _, _, _, _, _, _, _, _, _, ..] => {
                    return Err(io::Error::other(format!(
                        "CDJ-850 USB control request 0x{:02x}/0x{:02x} stalled or timed out",
                        setup[0], setup[1]
                    )));
                }
                datagram => self.keep(datagram),
            }
        }
    }

    fn keep(&self, datagram: &[u8]) {
        let endpoint = self.bulk_in.get();
        if endpoint != 0 {
            if let Some(data) = bulk_payload(datagram, endpoint) {
                self.queued.borrow_mut().push_back(data.to_vec());
            }
        }
    }

    /// Keep the packets of this bulk IN endpoint from now on, dropping any kept before.
    pub(crate) fn watch_bulk_in(&self, endpoint: u8) {
        self.bulk_in.set(endpoint);
        self.queued.borrow_mut().clear();
    }

    /// The next packet from the watched bulk IN endpoint.
    pub(crate) fn bulk_packet(&self, deadline: Instant) -> io::Result<Vec<u8>> {
        if let Some(packet) = self.queued.borrow_mut().pop_front() {
            return Ok(packet);
        }
        let endpoint = self.bulk_in.get();
        let mut buf = [0; 2048];
        loop {
            let (len, from) = receive(self.socket, &mut buf, deadline)?;
            if from != self.peer {
                continue;
            }
            if detached(&buf[..len]) {
                return Err(detached_error());
            }
            if let Some(data) = bulk_payload(&buf[..len], endpoint) {
                return Ok(data.to_vec());
            }
        }
    }
}

fn receive(
    socket: &UdpSocket,
    buf: &mut [u8],
    deadline: Instant,
) -> io::Result<(usize, SocketAddr)> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if !remaining.is_zero() {
        socket.set_read_timeout(Some(remaining))?;
        match socket.recv_from(buf) {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            result => return result,
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "timed out waiting for the CDJ-850 USB-B relay",
    ))
}

pub fn probe(port: u16) -> io::Result<()> {
    let socket = listen(port)?;
    let deadline = Instant::now() + Duration::from_secs(60);
    let desc = loop {
        let relay = Relay::wait(&socket, deadline)?;
        match relay.control([0x80, 0x06, 0, 1, 0, 0, 18, 0], &[], deadline) {
            Err(error) if error.kind() == io::ErrorKind::ConnectionAborted => continue,
            result => break result?,
        }
    };
    if desc.len() != 18 || desc[..2] != [18, 1] || desc[8..12] != CDJ850_ID {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected USB device descriptor reply",
        ));
    }
    println!("Verified CDJ-850 USB-B GET_DESCRIPTOR round trip (08e4:0157)");
    Ok(())
}

pub fn read_sector(path: &Path, port: u16) -> io::Result<()> {
    let mut sector = [0; SECTOR_SIZE as usize];
    File::open(path)?.read_exact(&mut sector)?;

    let socket = listen(port)?;
    let relay = Relay::wait(&socket, Instant::now() + Duration::from_secs(180))?;
    let transfer_timeout = Duration::from_secs(20);
    let [lo, hi] = SECTOR_SIZE.to_le_bytes();
    let reply = relay.control(
        [0x40, SECTOR_REQUEST, 0, 0, 0, 0, lo, hi],
        &sector,
        Instant::now() + transfer_timeout,
    )?;
    if !reply.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected data in USB OUT reply",
        ));
    }
    let reply = relay.control(
        [0xc0, SECTOR_REQUEST, 0, 0, 0, 0, lo, hi],
        &[],
        Instant::now() + transfer_timeout,
    )?;
    if reply != sector {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "CDJ-850 sector readback differs from the export ({} bytes received)",
                reply.len()
            ),
        ));
    }
    println!("Verified all 512 bytes of export sector 0 through the CDJ-850 USB-B port");
    Ok(())
}
