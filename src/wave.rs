// SPDX-License-Identifier: GPL-2.0-or-later
//! The other deck's waveform, for the CDJ-350's stacked phase meter.
//!
//! Each deck uploads the detailed waveform it has read from its own export
//! (`CMD_WAVE_PUT`) and fetches the other deck's (`CMD_WAVE_GET`). The bridge
//! only stores it. Both start with a 512-byte header (big-endian):
//!
//! | Bytes | |
//! | --- | --- |
//! | 0..4 | `UDJW` |
//! | 4..6 | revision, given by the bridge (0 in an upload) |
//! | 6..8 | the deck's track number |
//! | 8..12 | 1/75 s frames in the track |
//! | 12..16 | a data byte covers 1 << this many frames |
//! | 16..20 | data bytes |
//! | 32..64 | height 0..31 to dots |
//!
//! Where each deck is in its track goes over EP0 (`0xc0`/`0x5f`), next to the
//! phase exchange: the request carries the other deck's place, the reply this one's.
use crate::link::Transport;
use crate::phase::Peers;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) const HEADER: usize = 512;
const MAGIC: &[u8; 4] = b"UDJW";
const REPLY_MAGIC: &[u8; 4] = b"UDJV";
const REPLY_BYTES: u8 = 20;
/// The most a deck has room for.
const MAX_DATA: usize = 0xf000;
const MAX_AGE: Duration = Duration::from_millis(500);
const MOVING: u16 = 0x8000;
/// 1.0x in a speed.
const SPEED_ONE: u64 = 512;
const SPEED_BITS: u32 = 10;
const FRAME_BITS: u32 = 17;
const NO_FRAME: u32 = (1 << FRAME_BITS) - 1;

pub(crate) fn matches_reply(setup: [u8; 8], response: &[u8]) -> bool {
    response.len() == usize::from(setup[6])
        && response.starts_with(REPLY_MAGIC)
        && response[4..8] == [setup[3], setup[2], setup[5], setup[4]]
}

pub(crate) fn is_reply(response: &[u8]) -> bool {
    response.starts_with(REPLY_MAGIC)
}

struct Blob {
    track: u16,
    revision: u16,
    bytes: usize,
    data: Vec<u8>,
}

struct Place {
    at: Instant,
    frame: u32,
    speed: u16,
    moving: bool,
    track: u16,
}

impl Place {
    fn frame(&self, now: Instant) -> u32 {
        let age = now.saturating_duration_since(self.at).as_micros() as u64;
        let moved = if self.moving {
            age * 75 * u64::from(self.speed) / (SPEED_ONE * 1_000_000)
        } else {
            0
        };
        self.frame.saturating_add(moved as u32)
    }
}

#[derive(Default)]
struct Deck {
    upload: Option<Blob>,
    ready: Option<Blob>,
    place: Option<Place>,
}

impl Deck {
    /// The waveform and the place in it, while both are of the same track.
    fn shown(&self, now: Instant) -> Option<(&Blob, &Place)> {
        let (blob, place) = (self.ready.as_ref()?, self.place.as_ref()?);
        (blob.track == place.track && now.saturating_duration_since(place.at) <= MAX_AGE)
            .then_some((blob, place))
    }
}

#[derive(Default)]
struct State {
    decks: BTreeMap<u32, Deck>,
    revision: u16,
}

/// Which deck to compare with: the sync master, or else a playing deck, or else any.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Master {
    None,
    Deck(u32),
    /// A player on the LAN, whose waveform the bridge does not have.
    Lan,
}

impl State {
    fn other(&self, id: u32, master: Master, now: Instant) -> Option<(&Blob, &Place)> {
        if master == Master::Lan {
            return None;
        }
        self.decks
            .iter()
            .filter(|(&other, _)| other != id)
            .filter_map(|(&other, deck)| Some((other, deck.shown(now)?)))
            .min_by_key(|(other, (_, place))| (master != Master::Deck(*other), !place.moving))
            .map(|(_, shown)| shown)
    }

    fn put(&mut self, id: u32, offset: u64, data: &[u8]) -> bool {
        let deck = self.decks.entry(id).or_default();
        if offset == 0 {
            deck.upload = None;
            deck.ready = None;
            if data.len() != HEADER || !data.starts_with(MAGIC) {
                return false;
            }
            let bytes = u32::from_be_bytes(data[16..20].try_into().unwrap()) as usize;
            if bytes == 0 || bytes > MAX_DATA {
                return false;
            }
            self.revision = self.revision.checked_add(1).unwrap_or(1);
            let mut data = data.to_vec();
            data[4..6].copy_from_slice(&self.revision.to_be_bytes());
            deck.upload = Some(Blob {
                track: u16::from_be_bytes([data[6], data[7]]),
                revision: self.revision,
                bytes,
                data,
            });
            return true;
        }
        let Some(mut blob) = deck
            .upload
            .take()
            .filter(|blob| blob.data.len() as u64 == offset && blob.data.len() < HEADER + blob.bytes)
        else {
            return false;
        };
        blob.data.extend_from_slice(data);
        if blob.data.len() >= HEADER + blob.bytes {
            blob.data.truncate(HEADER + blob.bytes);
            deck.ready = Some(blob);
        } else {
            deck.upload = Some(blob);
        }
        true
    }

    fn get(
        &self,
        id: u32,
        master: Master,
        revision: u16,
        offset: u64,
        length: usize,
        now: Instant,
    ) -> Option<Vec<u8>> {
        let other = self.other(id, master, now);
        let mut out = vec![0; length];
        if offset == 0 {
            // No waveform yet: a header of zeros.
            if let Some((blob, _)) = other {
                let n = length.min(HEADER);
                out[..n].copy_from_slice(&blob.data[..n]);
            }
            return Some(out);
        }
        let (blob, _) = other.filter(|(blob, _)| blob.revision == revision)?;
        let start = usize::try_from(offset).ok().filter(|&at| at < blob.data.len())?;
        let part = &blob.data[start..blob.data.len().min(start + length)];
        out[..part.len()].copy_from_slice(part);
        Some(out)
    }

    /// The other deck's place, as the EP0 request's value and index.
    fn wire(&self, id: u32, master: Master, now: Instant) -> u32 {
        let Some((blob, place)) = self.other(id, master, now) else {
            return NO_FRAME;
        };
        let frame = place.frame(now).min(NO_FRAME);
        let speed = u32::from(place.speed).min((1 << SPEED_BITS) - 1);
        u32::from(place.moving) << 31
            | speed << (FRAME_BITS + 4)
            | u32::from(blob.revision & 15) << FRAME_BITS
            | frame
    }
}

#[derive(Default)]
pub(crate) struct Waves(Mutex<State>);

/// One deck's side of the exchange.
pub(crate) struct Session<'a> {
    peers: &'a Peers,
    id: u32,
    skip: bool,
}

impl<'a> Session<'a> {
    pub(crate) fn new(peers: &'a Peers, id: u32) -> Self {
        Self { peers, id, skip: false }
    }

    pub(crate) fn put(&self, offset: u64, data: &[u8]) -> bool {
        self.peers.waves().0.lock().unwrap().put(self.id, offset, data)
    }

    pub(crate) fn get(&self, revision: u16, offset: u64, length: usize) -> Option<Vec<u8>> {
        let master = self.peers.master();
        let waves = self.peers.waves().0.lock().unwrap();
        waves.get(self.id, master, revision, offset, length, Instant::now())
    }

    /// Exchange places, at every second call: the deck moves the picture on by itself.
    pub(crate) fn poll(&mut self, transport: &impl Transport) -> io::Result<()> {
        self.skip = !self.skip;
        if self.skip {
            return Ok(());
        }
        let master = self.peers.master();
        let start = Instant::now();
        let wire = self.peers.waves().0.lock().unwrap().wire(self.id, master, start);
        let [b3, b2, b1, b0] = wire.to_be_bytes();
        let setup = [0xc0, 0x5f, b2, b3, b0, b1, REPLY_BYTES, 0];
        let response = match transport.wave_exchange(setup) {
            Ok(response) => response,
            Err(error) if error.kind() == ErrorKind::ConnectionAborted => return Err(error),
            Err(_) => return Ok(()), // The last place expires.
        };
        let end = Instant::now();
        if !matches_reply(setup, &response) {
            return Ok(());
        }
        let half = |at: usize| u16::from_be_bytes([response[at], response[at + 1]]);
        let word = |at: usize| u32::from_be_bytes(response[at..at + 4].try_into().unwrap());
        let age = Duration::from_millis(word(16).into());
        let place = (word(8) < NO_FRAME && age <= MAX_AGE)
            .then(|| (start + (end - start) / 2).checked_sub(age))
            .flatten()
            .map(|at| Place {
                at,
                frame: word(8),
                speed: half(12) & !MOVING,
                moving: half(12) & MOVING != 0,
                track: half(14),
            });
        let mut waves = self.peers.waves().0.lock().unwrap();
        waves.decks.entry(self.id).or_default().place = place;
        Ok(())
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        self.peers.waves().0.lock().unwrap().decks.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(track: u16, bytes: u32) -> Vec<u8> {
        let mut header = vec![0; HEADER];
        header[..4].copy_from_slice(MAGIC);
        header[6..8].copy_from_slice(&track.to_be_bytes());
        header[16..20].copy_from_slice(&bytes.to_be_bytes());
        header
    }

    fn place(at: Instant, track: u16, moving: bool) -> Option<Place> {
        Some(Place { at, frame: 1000, speed: 512, moving, track })
    }

    fn upload(state: &mut State, id: u32, track: u16, fill: u8) {
        assert!(state.put(id, 0, &header(track, 700)));
        assert!(state.put(id, 512, &[fill; 512]));
        assert!(state.decks[&id].ready.is_none(), "not whole yet");
        assert!(state.put(id, 1024, &[fill; 512]));
    }

    #[test]
    fn a_deck_gets_the_other_decks_waveform() {
        let now = Instant::now();
        let mut state = State::default();
        upload(&mut state, 1, 12, 7);
        assert_eq!(state.get(2, Master::None, 1, 0, 512, now).unwrap(), [0; 512], "no place yet");
        state.decks.get_mut(&1).unwrap().place = place(now, 12, true);
        let head = state.get(2, Master::None, 1, 0, 512, now).unwrap();
        assert_eq!(&head[..8], b"UDJW\0\x01\0\x0c");
        let data = state.get(2, Master::None, 1, 512, 1024, now).unwrap();
        assert_eq!((&data[..700], &data[700..]), (&[7; 700][..], &[0; 324][..]));
        assert!(state.get(2, Master::None, 2, 512, 512, now).is_none(), "another revision");
        assert!(state.get(2, Master::None, 1, 4096, 512, now).is_none(), "past the end");
        assert_eq!(state.get(1, Master::None, 1, 0, 512, now).unwrap(), [0; 512], "not its own");
    }

    #[test]
    fn a_waveform_goes_with_its_track() {
        let now = Instant::now();
        let mut state = State::default();
        upload(&mut state, 1, 12, 7);
        state.decks.get_mut(&1).unwrap().place = place(now, 13, true);
        assert_eq!(state.wire(2, Master::None, now), NO_FRAME);
        state.decks.get_mut(&1).unwrap().place = place(now, 12, true);
        assert_ne!(state.wire(2, Master::None, now), NO_FRAME);
        assert_eq!(state.wire(2, Master::None, now + MAX_AGE * 2), NO_FRAME, "too old");
        assert!(state.put(1, 0, &header(13, 700)));
        assert_eq!(state.wire(2, Master::None, now), NO_FRAME, "a new upload has begun");
    }

    #[test]
    fn a_broken_upload_is_refused() {
        let mut state = State::default();
        assert!(!state.put(1, 512, &[0; 512]), "no header");
        assert!(!state.put(1, 0, &[0; 512]), "no magic");
        assert!(!state.put(1, 0, &header(1, MAX_DATA as u32 + 1)), "too long");
        assert!(state.put(1, 0, &header(1, 700)));
        assert!(!state.put(1, 1024, &[0; 512]), "a gap");
        assert!(!state.put(1, 512, &[0; 512]), "the upload is over");
    }

    #[test]
    fn the_place_moves_on_with_the_speed() {
        let now = Instant::now();
        let mut state = State::default();
        upload(&mut state, 1, 12, 7);
        let mut at = place(now, 12, true);
        at.as_mut().unwrap().speed = 1024; // more than fits
        state.decks.get_mut(&1).unwrap().place = at;
        let wire = state.wire(2, Master::None, now + Duration::from_millis(200));
        assert_eq!(wire, 1 << 31 | 1023 << 21 | 1 << 17 | 1030);
        state.decks.get_mut(&1).unwrap().place = place(now, 12, false);
        let wire = state.wire(2, Master::None, now + Duration::from_millis(200));
        assert_eq!(wire, 512 << 21 | 1 << 17 | 1000);
    }

    #[test]
    fn the_master_comes_first_then_a_playing_deck() {
        let now = Instant::now();
        let mut state = State::default();
        for (id, moving) in [(1, false), (2, true), (3, true), (4, false)] {
            upload(&mut state, id, 12, id as u8);
            state.decks.get_mut(&id).unwrap().place = place(now, 12, moving);
        }
        let shown = |master, id| state.other(id, master, now).map(|(blob, _)| blob.data[600]);
        assert_eq!(shown(Master::None, 4), Some(2));
        assert_eq!(shown(Master::None, 2), Some(3));
        assert_eq!(shown(Master::Deck(3), 1), Some(3));
        assert_eq!(shown(Master::Deck(3), 3), Some(2), "the master compares with another");
        assert_eq!(shown(Master::Lan, 1), None);
    }

    #[test]
    fn late_reply_cannot_match_the_next_request() {
        let setup = [0xc0, 0x5f, 0x34, 0x12, 0xf4, 0x01, REPLY_BYTES, 0];
        let mut reply = [0; REPLY_BYTES as usize];
        reply[..8].copy_from_slice(b"UDJV\x12\x34\x01\xf4");
        assert!(matches_reply(setup, &reply));
        reply[5] ^= 1;
        assert!(!matches_reply(setup, &reply));
    }
}
