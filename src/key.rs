// SPDX-License-Identifier: GPL-2.0-or-later
//! The key of the master deck's track, for the marks in the track list.
//!
//! A deck marks the tracks whose key mixes with the master deck's, and cannot
//! know that key by itself. Without a master there are no marks. Over EP0 (`0xc0`/`0x60`, capability bit 5 of
//! the hello) the bridge tells it, and learns the deck's own key in return:
//!
//! - setup value: a sequence number in the high byte, that key in the low
//!   byte; index: 0
//! - 16-byte reply, big-endian: `"UDJK"`, the value and index again, the deck's
//!   loaded track number (16 bits), its key (16 bits), 4 bytes unused
//!
//! A key is its Camelot number times 2, plus 1 for major: 8A is 16, 12B is 25.
//! 0 means no key, or no master. A deck reports the
//! key you hear: with MASTER TEMPO off its tempo moves it.

use crate::link::Transport;
use crate::phase::Peers;
use std::io::{self, ErrorKind};

pub(crate) const REPLY_BYTES: u8 = 16;
/// An exchange with every 16th phase sample, about twice a second.
const EVERY: u8 = 16;

pub(crate) fn is_reply(response: &[u8]) -> bool {
    response.starts_with(b"UDJK")
}

pub(crate) fn matches_reply(setup: [u8; 8], response: &[u8]) -> bool {
    response.len() == usize::from(setup[6])
        && is_reply(response)
        && response[4..8] == [setup[3], setup[2], setup[5], setup[4]]
}

/// The key in a deck's reply, None if it has none.
fn reported(response: &[u8]) -> Option<u8> {
    let key = u16::from_be_bytes([response[10], response[11]]);
    u8::try_from(key).ok().filter(|key| (2..=25).contains(key))
}

/// One deck's side of the exchange.
pub(crate) struct Session<'a> {
    peers: &'a Peers,
    id: u32,
    calls: u8,
    tag: u8,
}

impl<'a> Session<'a> {
    pub(crate) fn new(peers: &'a Peers, id: u32) -> Self {
        Self { peers, id, calls: 0, tag: 0 }
    }

    /// Call after each phase sample.
    pub(crate) fn poll(&mut self, transport: &impl Transport) -> io::Result<()> {
        self.calls = (self.calls + 1) % EVERY;
        if self.calls != 0 {
            return Ok(());
        }
        self.tag = self.tag.wrapping_add(1);
        let key = self.peers.master_key().unwrap_or(0);
        let setup = [0xc0, 0x60, key, self.tag, 0, 0, REPLY_BYTES, 0];
        let response = match transport.key_exchange(setup) {
            Ok(response) => response,
            Err(error) if error.kind() == ErrorKind::ConnectionAborted => return Err(error),
            Err(_) => return Ok(()), // The next one is half a second away.
        };
        if matches_reply(setup, &response) {
            let track = u16::from_be_bytes([response[8], response[9]]);
            self.peers.set_key(self.id, track, reported(&response));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_must_echo_its_request() {
        let setup = [0xc0, 0x60, 17, 3, 0, 0, REPLY_BYTES, 0];
        let mut reply = b"UDJK\x03\x11\0\0\0\x07\0\x10\0\0\0\0".to_vec();
        assert!(matches_reply(setup, &reply));
        assert_eq!(reported(&reply), Some(16));
        reply[4] = 2;
        assert!(!matches_reply(setup, &reply));
        assert!(!matches_reply(setup, b"UDJK"));
        reply[11] = 0;
        assert_eq!(reported(&reply), None);
    }
}
