// SPDX-License-Identifier: GPL-2.0-or-later
use crate::link::Transport;
use crate::wave::Master;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) const INTERVAL: Duration = Duration::from_millis(32);
const MAX_AGE: Duration = Duration::from_millis(160);
const REQUEST_LEASE: Duration = Duration::from_secs(2);
const BEAT: u32 = 1024;
const BAR_MASK: u16 = (4 * BEAT - 1) as u16;
const GRANTED: u16 = 0x8000;
const BUSY: u16 = 0x4000;
const MASTER: u16 = GRANTED | BUSY;
const BEAT_CONTROL_BYTES: u8 = 24;
const NUDGE_CONTROL_BYTES: u8 = 28;
const REQUESTED: u8 = 1;
const BEAT_SYNC: u8 = 2;
const FOLLOWING: u8 = 4;
const PLAYING: u8 = 8;
/// The deck asks to be the master (BEAT SELECT + MASTER TEMPO).
const CLAIM_MASTER: u8 = 16;
/// The master asks another deck to take over (the same keys on the master).
const YIELD_MASTER: u8 = 32;
/// The master nudged its jog rim: followers drop from Beat Sync to Tempo Sync.
const MASTER_NUDGE: u8 = 64;
/// How long the old master may take to accept the follower role it is offered.
const OFFER_LEASE: Duration = Duration::from_secs(1);
/// The lease starts anew while the new master has no tempo to follow, as during
/// its start-up right after Play, but the offer never stands longer than this.
const OFFER_LIMIT: Duration = Duration::from_secs(5);
/// In a request that offers the follower role: follow in Beat Sync, not Tempo Sync.
const OFFER_BEAT_SYNC: u16 = 0x8000;
/// In a 28-byte exchange: the master nudged its jog rim.
const MASTER_NUDGE_BIT: u16 = 0x4000;
/// The pseudo-deck that stands for a tempo master on the Pro DJ Link LAN.
const LAN: u32 = u32::MAX;

pub(crate) fn is_reply(response: &[u8]) -> bool {
    response.starts_with(b"UDJP")
}

pub(crate) fn matches_reply(setup: [u8; 8], response: &[u8]) -> bool {
    response.len() == usize::from(setup[6])
        && is_reply(response)
        && response[4..8] == [setup[3], setup[2], setup[5], setup[4]]
}

struct Sample {
    at: Instant,
    phase: u16,
    period_ms: u16,
    bpm100: u16,
    max_age: Duration,
}

impl Sample {
    fn at(&self, now: Instant) -> Option<(u16, u16)> {
        let age = now.saturating_duration_since(self.at);
        (age <= self.max_age).then(|| {
            let advance = age.as_micros() as u32 * BEAT / (u32::from(self.period_ms) * 1000);
            (
                self.phase.wrapping_add(advance as u16) & BAR_MASK,
                self.period_ms,
            )
        })
    }
}

struct Deck {
    sample: Option<Sample>,
    seen: Instant,
    flags: u8,
    track: Option<u16>,
    loaded: Option<Loaded>,
}

/// The rekordbox track a deck has loaded, and the drive it came from.
#[cfg_attr(not(feature = "lan"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Loaded {
    /// The drive's key in the drive list (see `link::drive_key`).
    pub drive: Arc<str>,
    /// The track's rekordbox ID on that drive.
    pub id: u32,
}

impl Deck {
    fn requested(&self, now: Instant) -> bool {
        // The extended exchange reports transport state for the whole session.
        // Legacy requests have no transport status and keep their time limit.
        self.flags & REQUESTED != 0
            && (self.track.is_some() || now.saturating_duration_since(self.seen) <= REQUEST_LEASE)
    }

    fn playing(&self, track: u16) -> bool {
        self.track == Some(track) && self.flags & PLAYING != 0
    }
}

/// A follower role, held for an old master that has not asked for it.
struct Offer {
    to: u32,
    until: Instant,
    limit: Instant,
    beat_sync: bool,
}

#[derive(Default)]
struct Decks {
    decks: BTreeMap<u32, Deck>,
    /// Every deck that follows the master.
    followers: BTreeSet<u32>,
    master: Option<(u32, u16)>,
    master_revision: bool,
    offer: Option<Offer>,
    /// A deck that asked for the master role while a LAN player holds it.
    lan_claim: Option<(u32, Instant)>,
    /// The master, asking to pass its role on when no other 850 can take it.
    lan_yield: Option<(u32, Instant)>,
    /// The key of each deck's loaded track, with that track's number.
    keys: BTreeMap<u32, (u16, u8)>,
}

impl Decks {
    fn set_master(&mut self, master: Option<(u32, u16)>) {
        if self.master != master {
            self.master = master;
            if let Some((id, _)) = master {
                self.master_revision = !self.master_revision;
                self.followers.remove(&id);
            }
        }
    }

    /// The playing deck `id` asks to be the master. If it was following, the
    /// two swap roles: the old master is offered the follower role, in the same
    /// sync mode. Until it reports a request of its own the offer is a lease,
    /// because older firmware ignores it. Every other follower follows on.
    fn claim_master(&mut self, id: u32, now: Instant) {
        self.update_master(now);
        let Some(deck) = self.decks.get(&id) else {
            return;
        };
        let Some(track) = deck.track.filter(|&track| deck.playing(track)) else {
            return;
        };
        if self.decks.contains_key(&LAN) {
            // The LAN's master outranks the decks: it has to be asked first.
            self.lan_claim = Some((id, now));
            return;
        }
        if self.master == Some((id, track)) {
            return;
        }
        let beat_sync = deck.flags & BEAT_SYNC != 0;
        let following = self.followers.contains(&id) && deck.flags & FOLLOWING != 0;
        let old = self.master.map(|(old, _)| old);
        self.offer = None;
        if let Some(old) = old.filter(|old| following && self.decks.contains_key(old)) {
            self.followers.insert(old);
            self.offer = Some(Offer {
                to: old,
                until: now + OFFER_LEASE,
                limit: now + OFFER_LIMIT,
                beat_sync,
            });
        }
        self.set_master(Some((id, track)));
    }

    /// The master passes the role to a follower, or else to another playing deck.
    fn yield_master(&mut self, id: u32, now: Instant) {
        if self.master.is_none_or(|(master, _)| master != id) {
            return;
        }
        let ready = |other: u32| {
            other != id
                && self
                    .decks
                    .get(&other)
                    .is_some_and(|deck| deck.track.is_some_and(|track| deck.playing(track)))
        };
        let next = self
            .followers
            .iter()
            .chain(self.decks.keys())
            .copied()
            .find(|&other| ready(other));
        match next {
            Some(next) => self.claim_master(next, now),
            None => self.lan_yield = Some((id, now)),
        }
    }

    /// Whether `id` holds an offer it has yet to take up, and in which mode.
    fn offered(&self, id: u32, now: Instant) -> Option<bool> {
        self.offer
            .as_ref()
            .filter(|offer| offer.to == id && now <= offer.until && self.followers.contains(&id))
            .map(|offer| offer.beat_sync)
    }

    /// Whether the current master (another deck) recently reported a jog rim nudge.
    fn master_nudged(&self, id: u32, now: Instant) -> bool {
        let Some((master, track)) = self.master else {
            return false;
        };
        master != id
            && self.decks.get(&master).is_some_and(|deck| {
                deck.playing(track)
                    && deck.flags & MASTER_NUDGE != 0
                    && now.saturating_duration_since(deck.seen) <= MAX_AGE
            })
    }

    fn update_master(&mut self, now: Instant) {
        let Some((id, track)) = self.master else {
            return;
        };
        if self.decks.get(&id).is_some_and(|deck| deck.playing(track)) {
            // Bulk I/O can delay a control poll. Transport state changes only
            // on a new report or disconnect, while the beat clock ages out.
            return;
        }
        // A jog nudge clears Beat Sync while a deck still follows the
        // master's tempo. It remains eligible to take over.
        let candidates: Vec<u32> = self
            .followers
            .iter()
            .copied()
            .filter(|id| {
                self.decks
                    .get(id)
                    .is_some_and(|deck| deck.flags & FOLLOWING != 0 && deck.requested(now))
            })
            .collect();
        let playing = |id: &u32| {
            let deck = self.decks.get(id)?;
            Some((*id, deck.track.filter(|&track| deck.playing(track))?))
        };
        // A playing follower takes over, and the others follow it. While they
        // all wait at their cues, the master may play its next track, or
        // another deck may play.
        let next = candidates
            .iter()
            .find_map(playing)
            .or_else(|| self.decks.keys().find_map(playing));
        if candidates.is_empty() {
            self.set_master(None);
        } else if next.is_some() {
            self.set_master(next);
        }
        // Otherwise a follower's playing report can lag just behind a start.
        // Keep the handoff pending while it still requests sync.
    }

    /// With no master anywhere, a playing deck leads: the first one to start, as
    /// on Pioneer's players. Of several found at once (the bridge has just
    /// started), one that does not ask to follow. A track without a beat grid
    /// has no tempo to follow, so it does not lead.
    fn lead(&mut self, now: Instant) {
        self.update_master(now);
        if self.master.is_none() {
            let playing = self
                .decks
                .iter()
                .filter_map(|(&id, deck)| {
                    let track = deck.track.filter(|&track| deck.playing(track))?;
                    deck.sample.as_ref()?.at(now)?;
                    Some((deck.requested(now), id, track))
                })
                .min()
                .map(|(_, id, track)| (id, track));
            self.set_master(playing);
        }
    }

    fn reference(&mut self, id: u32, now: Instant, reply_len: u8) -> (u16, u16, bool) {
        let beat_control = reply_len >= BEAT_CONTROL_BYTES;
        if beat_control {
            self.lead(now);
        } else {
            self.update_master(now);
        }
        let requested = |id| self.decks.get(&id).is_some_and(|deck| deck.requested(now));
        let wants = requested(id);
        let followers: BTreeSet<u32> = self
            .followers
            .iter()
            .copied()
            .filter(|&id| requested(id) || self.offered(id, now).is_some())
            .collect();
        let is_master = self.master.is_some_and(|(master, track)| {
            master == id && self.decks.get(&id).is_some_and(|deck| deck.playing(track))
        });
        let peers = self.decks.iter().filter_map(|(&peer_id, deck)| {
            if peer_id == id
                || (!is_master
                    && self
                        .master
                        .is_some_and(|(master, track)| peer_id != master || !deck.playing(track)))
                || (deck.track.is_some() && deck.flags & PLAYING == 0)
            {
                return None;
            }
            let sample = deck.sample.as_ref()?;
            let (phase, period) = sample.at(now)?;
            Some((peer_id, phase, period, sample.bpm100))
        });
        // Without a master, a deck that does not ask to follow is the one to lead.
        let peer = peers.min_by_key(|&(peer_id, ..)| self.master.is_none() && requested(peer_id));
        if peer.is_none() && self.offered(id, now).is_some() {
            if let Some(offer) = &mut self.offer {
                offer.until = (now + OFFER_LEASE).min(offer.limit);
            }
        }
        let (_, phase, period, bpm100) = peer.unwrap_or_default();
        if reply_len == 16 {
            return (phase, period, false);
        }
        if beat_control && is_master {
            return (phase, MASTER | wire_bpm(bpm100), self.master_revision);
        }
        self.followers = followers;
        if beat_control && wants && self.master.is_none() {
            if let Some((peer_id, _, _, _)) = peer {
                // Tempo Sync too, or a deck that keeps sync on for its next track
                // would pull the playing follower to its own tempo.
                let deck = &self.decks[&peer_id];
                if let Some(track) = deck.track.filter(|&track| deck.playing(track)) {
                    self.set_master(Some((peer_id, track)));
                }
            }
        }
        // Every deck that asks follows the master. Older firmware reports no
        // transport state, so it has no master, and two decks that follow each
        // other would drift: there, one follows at a time.
        let free = self.master.is_some() || self.followers.iter().all(|&other| other == id);
        if wants && peer.is_some() && free {
            self.followers.insert(id);
        }
        let role = if self.followers.contains(&id) {
            GRANTED
        } else if free {
            0
        } else {
            BUSY
        };
        (phase, role | wire_bpm(bpm100), self.master_revision)
    }

    fn forget(&mut self, id: u32) {
        self.decks.remove(&id);
        self.followers.remove(&id);
        self.keys.remove(&id);
    }

    /// The key of the master's track. None without a master or if unknown, as
    /// for a master on the LAN.
    fn master_key(&self) -> Option<u8> {
        self.master.and_then(|(master, track)| {
            let &(key_track, key) = self.keys.get(&master)?;
            let playing = self.decks.get(&master)?.playing(track);
            (playing && key_track == track).then_some(key)
        })
    }
}

fn wire_bpm(bpm100: u16) -> u16 {
    ((u32::from(bpm100) + 2) / 4).min(0x3fff) as u16
}

/// A beat from the tempo master on the Pro DJ Link LAN.
#[cfg_attr(not(feature = "lan"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LanBeat {
    /// When the beat happened.
    pub at: Instant,
    /// 0 on the downbeat, up to 3.
    pub beat_in_bar: u8,
    /// The master's effective tempo (track tempo times pitch), × 100.
    pub bpm100: u16,
    /// The master's player number.
    pub player: u8,
}

#[cfg_attr(not(feature = "lan"), allow(dead_code))]
impl Decks {
    /// A LAN tempo master outranks the decks' own: the network has one master.
    /// A deck gets the role from it with [`Self::take_from_lan`].
    /// When it goes, a synced deck that is playing takes over as usual.
    fn set_lan(&mut self, beat: Option<LanBeat>, now: Instant) {
        let Some(beat) = beat.filter(|beat| beat.bpm100 >= 2000 && beat.beat_in_bar < 4) else {
            if self.decks.remove(&LAN).is_some() {
                self.update_master(now);
            }
            return;
        };
        let period_ms = (6_000_000 / u32::from(beat.bpm100)) as u16;
        self.decks.insert(
            LAN,
            Deck {
                sample: Some(Sample {
                    at: beat.at,
                    phase: u16::from(beat.beat_in_bar) * BEAT as u16,
                    period_ms,
                    bpm100: beat.bpm100,
                    // Beats arrive once a beat; carry the clock across one lost packet.
                    max_age: Duration::from_millis(u64::from(period_ms) * 2).max(MAX_AGE),
                }),
                seen: now,
                flags: PLAYING,
                track: Some(beat.player.into()),
                loaded: None,
            },
        );
        // Another player taking over on the LAN counts as a new master.
        self.set_master(Some((LAN, beat.player.into())));
    }

    /// The LAN's master hands its role to deck `id`. False if it is not playing.
    fn take_from_lan(&mut self, id: u32) -> bool {
        let track = self
            .decks
            .get(&id)
            .and_then(|deck| deck.track.filter(|&track| deck.playing(track)));
        if let Some(track) = track {
            self.lan_claim = None;
            self.offer = None;
            self.decks.remove(&LAN);
            self.set_master(Some((id, track)));
        }
        track.is_some()
    }

}

/// What one 850 is doing, as LAN decks should see it.
#[cfg_attr(not(feature = "lan"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DeckState {
    /// The deck's session id.
    pub id: u32,
    pub playing: bool,
    /// Beat Sync armed or Tempo Sync following.
    pub synced: bool,
    pub master: bool,
    /// Effective tempo × 100, while the deck's beat clock is fresh.
    pub bpm100: Option<u16>,
    /// Place in the bar now, 0..4096 with 1024 a beat, from the 850's own grid.
    pub phase: Option<u16>,
    /// What the deck has loaded, once it has said so.
    pub loaded: Option<Loaded>,
}

#[cfg_attr(not(feature = "lan"), allow(dead_code))]
impl Decks {
    fn states(&self, now: Instant) -> Vec<DeckState> {
        self.decks
            .iter()
            .filter(|(&id, _)| id != LAN)
            .map(|(&id, deck)| {
                let clock = deck
                    .sample
                    .as_ref()
                    .and_then(|sample| Some((sample.at(now)?.0, sample.bpm100)));
                DeckState {
                    id,
                    playing: deck.flags & PLAYING != 0,
                    synced: deck.flags & (BEAT_SYNC | FOLLOWING) != 0,
                    master: self
                        .master
                        .is_some_and(|(master, track)| master == id && deck.playing(track)),
                    bpm100: clock.map(|(_, bpm100)| bpm100),
                    phase: clock.map(|(phase, _)| phase),
                    loaded: deck.loaded.clone(),
                }
            })
            .collect()
    }
}

#[derive(Default)]
pub(crate) struct Peers(Mutex<Decks>, crate::wave::Waves);

impl Peers {
    pub(crate) fn waves(&self) -> &crate::wave::Waves {
        &self.1
    }

    /// The key the decks mark tracks for, None for no marks.
    pub(crate) fn master_key(&self) -> Option<u8> {
        self.0.lock().unwrap().master_key()
    }

    /// Deck `id` reports the key of its loaded track.
    pub(crate) fn set_key(&self, id: u32, track: u16, key: Option<u8>) {
        let mut decks = self.0.lock().unwrap();
        match key {
            Some(key) => decks.keys.insert(id, (track, key)),
            None => decks.keys.remove(&id),
        };
    }

    /// The tempo master, which the other decks compare their waveform with.
    pub(crate) fn master(&self) -> Master {
        match self.0.lock().unwrap().master {
            None => Master::None,
            Some((LAN, _)) => Master::Lan,
            Some((id, _)) => Master::Deck(id),
        }
    }
}

#[cfg_attr(not(feature = "lan"), allow(dead_code))]
impl Peers {
    /// Follow a tempo master on the LAN from its latest beat, or stop following
    /// it with `None`.
    pub(crate) fn set_lan_master(&self, beat: Option<LanBeat>) {
        self.0.lock().unwrap().set_lan(beat, Instant::now());
    }

    /// The 850 whose DJ is asking for the master role a LAN player holds.
    pub(crate) fn lan_claim(&self) -> Option<u32> {
        recent(self.0.lock().unwrap().lan_claim)
    }

    /// The 850 that is master and asks a LAN player to take over.
    pub(crate) fn lan_yield(&self) -> Option<u32> {
        recent(self.0.lock().unwrap().lan_yield)
    }

    /// The LAN's master hands its role to this 850. False if it is not playing.
    pub(crate) fn take_from_lan(&self, id: u32) -> bool {
        self.0.lock().unwrap().take_from_lan(id)
    }

    /// Make a playing 850 the master if there is none, so LAN players can follow.
    pub(crate) fn lead(&self) {
        self.0.lock().unwrap().lead(Instant::now());
    }

    /// Each connected 850's state now, for announcing it on the LAN.
    pub(crate) fn states(&self) -> Vec<DeckState> {
        self.0.lock().unwrap().states(Instant::now())
    }
}

/// A button press the deck still reports: it repeats it with every exchange.
#[cfg_attr(not(feature = "lan"), allow(dead_code))]
fn recent(press: Option<(u32, Instant)>) -> Option<u32> {
    press.filter(|(_, at)| at.elapsed() <= MAX_AGE).map(|(id, _)| id)
}

#[cfg(all(test, feature = "lan"))]
impl Peers {
    /// Stand in for a deck's report, `beats` into its track.
    pub(crate) fn report(&self, id: u32, playing: bool, sync: bool, claim: bool, bpm100: u16, beats: f64) {
        let now = Instant::now();
        let mut flags = 0;
        for (on, flag) in [
            (playing, PLAYING),
            (sync, REQUESTED | BEAT_SYNC | FOLLOWING),
            (claim, CLAIM_MASTER),
        ] {
            flags |= if on { flag } else { 0 };
        }
        let mut decks = self.0.lock().unwrap();
        let sample = playing.then(|| Sample {
            at: now,
            phase: (beats * f64::from(BEAT)) as u32 as u16 & BAR_MASK,
            period_ms: (6_000_000 / u32::from(bpm100)) as u16,
            bpm100,
            max_age: MAX_AGE,
        });
        let loaded = Some(Loaded { drive: "drive 1".into(), id: 100 + id });
        decks.decks.insert(id, Deck { sample, seen: now, flags, track: Some(id as u16), loaded });
        if claim {
            decks.claim_master(id, now);
        }
        decks.reference(id, now, BEAT_CONTROL_BYTES);
    }
}

pub(crate) struct Session<'a> {
    peers: &'a Peers,
    id: u32,
    tag: u16,
    loaded: Option<Loaded>,
}

impl<'a> Session<'a> {
    pub(crate) fn new(peers: &'a Peers, id: u32) -> Self {
        // The hello's random id must not be the LAN master's.
        let id = if id == LAN { id ^ 1 } else { id };
        Self {
            peers,
            id,
            tag: 0,
            loaded: None,
        }
    }

    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    /// Report the deck's loaded track with its next phase sample.
    pub(crate) fn set_loaded(&mut self, loaded: Option<&Loaded>) {
        if self.loaded.as_ref() != loaded {
            self.loaded = loaded.cloned();
        }
    }

    fn clear(&self) {
        self.peers.0.lock().unwrap().forget(self.id);
    }

    pub(crate) fn poll(&mut self, transport: &impl Transport, caps: u8) -> io::Result<()> {
        let start = Instant::now();
        let reply_len = if caps & crate::link::NUDGE_CAPABILITY != 0 {
            NUDGE_CONTROL_BYTES
        } else if caps & crate::link::BEAT_CONTROL_CAPABILITY != 0 {
            BEAT_CONTROL_BYTES
        } else if caps & crate::link::TEMPO_SYNC_CAPABILITY != 0 {
            20
        } else {
            16
        };
        let ((phase, index, revision), offered, nudged) = {
            let mut decks = self.peers.0.lock().unwrap();
            let reference = decks.reference(self.id, start, reply_len);
            (
                reference,
                decks.offered(self.id, start),
                decks.master_nudged(self.id, start),
            )
        };
        self.tag = self.tag.wrapping_add(1);
        // The longer exchange also carries the master revision in bit 12.
        let tag = if reply_len == NUDGE_CONTROL_BYTES {
            let seq = ((self.tag & 2) << 2) | ((self.tag & 1) << 1);
            let tag = seq | u16::from(revision) | if nudged { MASTER_NUDGE_BIT >> 12 } else { 0 };
            match offered {
                Some(beat_sync) => tag & 7 | if beat_sync { OFFER_BEAT_SYNC >> 12 } else { 0 },
                None => tag,
            }
        } else if reply_len == BEAT_CONTROL_BYTES {
            let tag = (self.tag << 1) | u16::from(revision);
            match offered {
                // An offer spends the top sequence bit on the sync mode.
                Some(beat_sync) => tag & 7 | if beat_sync { OFFER_BEAT_SYNC >> 12 } else { 0 },
                None => tag,
            }
        } else {
            self.tag
        };
        let value = (tag << 12) | phase;
        let setup = [
            0xc0,
            0x5e,
            value as u8,
            (value >> 8) as u8,
            index as u8,
            (index >> 8) as u8,
            reply_len,
            0,
        ];
        let response = match transport.phase_exchange(setup) {
            Ok(response) => response,
            Err(error) if error.kind() == ErrorKind::ConnectionAborted => return Err(error),
            Err(_) => return Ok(()), // A missed sample expires independently of media I/O.
        };
        let end = Instant::now();
        if !matches_reply(setup, &response) {
            return Ok(());
        }
        let phase = u16::from_be_bytes([response[8], response[9]]);
        let period_ms = u16::from_be_bytes([response[10], response[11]]);
        let age =
            Duration::from_millis(u32::from_be_bytes(response[12..16].try_into().unwrap()).into());
        let (flags, bpm100) = if reply_len >= 20 {
            (
                response[17],
                u16::from_be_bytes([response[18], response[19]]),
            )
        } else {
            (0, (6_000_000 / u32::from(period_ms.max(100))) as u16)
        };
        let track = (reply_len >= BEAT_CONTROL_BYTES)
            .then(|| u16::from_be_bytes([response[22], response[23]]));
        // The deck reports its snapshot's age at setup. Use the transfer midpoint
        // as that processing time. A paused deck can still request sync.
        let sample = if phase <= BAR_MASK
            && (100..=3000).contains(&period_ms)
            && bpm100 != 0
            && age <= MAX_AGE
        {
            (start + (end - start) / 2)
                .checked_sub(age)
                .map(|at| Sample {
                    at,
                    phase,
                    period_ms,
                    bpm100,
                    max_age: MAX_AGE,
                })
        } else {
            None
        };
        let mut decks = self.peers.0.lock().unwrap();
        decks.decks.insert(
            self.id,
            Deck {
                sample,
                seen: end,
                flags,
                track,
                loaded: self.loaded.clone(),
            },
        );
        if decks.decks[&self.id].requested(end)
            && decks.offer.as_ref().is_some_and(|offer| offer.to == self.id)
        {
            decks.offer = None; // Taken up: an ordinary request from here on.
        }
        if flags & CLAIM_MASTER != 0 {
            decks.claim_master(self.id, end);
        } else if flags & YIELD_MASTER != 0 {
            decks.yield_master(self.id, end);
        }
        Ok(())
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_advances_and_wraps_then_expires() {
        let at = Instant::now();
        let sample = Sample {
            at,
            phase: 4 * BEAT as u16 - 128,
            period_ms: 500,
            bpm100: 12000,
            max_age: MAX_AGE,
        };
        assert_eq!(sample.at(at + Duration::from_millis(125)), Some((128, 500)));
        assert_eq!(sample.at(at + MAX_AGE + Duration::from_millis(1)), None);
    }

    #[test]
    fn late_reply_cannot_match_the_next_request() {
        let setup = [0xc0, 0x5e, 0x34, 0x12, 0xf4, 0x01, 16, 0];
        let mut reply = [0; 16];
        reply[..8].copy_from_slice(b"UDJP\x12\x34\x01\xf4");
        assert!(matches_reply(setup, &reply));
        reply[4] ^= 0x10;
        assert!(!matches_reply(setup, &reply));
    }

    #[test]
    fn without_a_master_one_deck_follows_and_drops_its_grant_when_it_leaves() {
        let now = Instant::now();
        let mut decks = Decks::default();
        for id in [1, 2] {
            decks.decks.insert(
                id,
                Deck {
                    sample: Some(Sample {
                        at: now,
                        phase: id as u16,
                        period_ms: 500,
                        bpm100: 12000,
                        max_age: MAX_AGE,
                    }),
                    seen: now,
                    flags: REQUESTED,
                    track: None,
                    loaded: None,
                },
            );
        }
        assert_eq!(decks.reference(2, now, 20), (1, GRANTED | 3000, false));
        assert_eq!(decks.reference(1, now, 20), (2, BUSY | 3000, false));
        decks.forget(2);
        assert!(decks.followers.is_empty());
        assert_eq!(decks.reference(1, now, 20), (0, 0, false));
    }

    #[test]
    fn playing_follower_takes_the_master_role_in_both_sync_modes() {
        let now = Instant::now();
        for (track_change, jogged) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut decks = Decks::default();
            for id in [1, 2] {
                decks.decks.insert(
                    id,
                    Deck {
                        sample: Some(Sample {
                            at: now,
                            phase: id as u16,
                            period_ms: 500,
                            bpm100: 12000,
                            max_age: MAX_AGE,
                        }),
                        seen: now,
                        flags: PLAYING,
                        track: Some(12),
                        loaded: None,
                    },
                );
            }
            decks.decks.get_mut(&2).unwrap().flags |= REQUESTED | BEAT_SYNC | FOLLOWING;
            assert_eq!(
                decks.reference(2, now, BEAT_CONTROL_BYTES),
                (1, GRANTED | 3000, true)
            );
            assert_eq!(
                decks.reference(1, now, BEAT_CONTROL_BYTES),
                (2, MASTER | 3000, true)
            );

            if jogged {
                decks.decks.get_mut(&2).unwrap().flags &= !BEAT_SYNC;
                assert_eq!(
                    decks.reference(2, now, BEAT_CONTROL_BYTES),
                    (1, GRANTED | 3000, true)
                );
            }

            let old = decks.decks.get_mut(&1).unwrap();
            old.sample = None;
            // A missing phase sample alone is normal during a jog or scratch.
            assert_eq!(
                decks.reference(2, now, BEAT_CONTROL_BYTES),
                (0, GRANTED, true)
            );
            assert_eq!(
                decks.reference(2, now + REQUEST_LEASE * 2, BEAT_CONTROL_BYTES),
                (0, GRANTED, true)
            );
            let old = decks.decks.get_mut(&1).unwrap();
            if track_change {
                old.track = Some(13);
            } else {
                old.flags = 0;
                decks.decks.get_mut(&2).unwrap().flags &= !PLAYING;
                assert_eq!(
                    decks.reference(2, now, BEAT_CONTROL_BYTES),
                    (0, GRANTED, true)
                );
                decks.decks.get_mut(&2).unwrap().flags |= PLAYING;
            }
            assert_eq!(
                decks.reference(2, now, BEAT_CONTROL_BYTES),
                (0, MASTER, false)
            );
            assert_eq!(decks.master, Some((2, 12)));
            assert!(decks.followers.is_empty());

            decks.decks.get_mut(&1).unwrap().flags = PLAYING;
            assert_eq!(
                decks.reference(1, now, BEAT_CONTROL_BYTES),
                (2, 3000, false)
            );
            assert_eq!(decks.master, Some((2, 12)));
        }
    }

    fn deck(now: Instant, flags: u8) -> Deck {
        Deck {
            sample: Some(Sample {
                at: now,
                phase: 0,
                period_ms: 500,
                bpm100: 12000,
                max_age: MAX_AGE,
            }),
            seen: now,
            flags,
            track: Some(12),
            loaded: None,
        }
    }

    fn lan_beat(at: Instant, beat_in_bar: u8) -> Option<LanBeat> {
        Some(LanBeat {
            at,
            beat_in_bar,
            bpm100: 12800,
            player: 2,
        })
    }

    #[test]
    fn the_decks_get_the_key_of_the_masters_playing_track() {
        let now = Instant::now();
        let mut decks = Decks::default();
        for id in 1..=2 {
            decks.decks.insert(id, deck(now, PLAYING));
            decks.keys.insert(id, (12, 14 + 2 * id as u8));
        }
        assert_eq!(decks.master_key(), None); // Two decks play, but none is master.
        decks.set_master(Some((2, 12)));
        assert_eq!(decks.master_key(), Some(18));

        decks.keys.insert(2, (11, 18)); // The key of its track before.
        assert_eq!(decks.master_key(), None);
        decks.keys.insert(2, (12, 18));
        decks.decks.get_mut(&2).unwrap().flags = 0;
        assert_eq!(decks.master_key(), None);
        decks.set_master(Some((LAN, 1)));
        assert_eq!(decks.master_key(), None);
    }

    #[test]
    fn deck_states_report_each_850_but_not_the_lan_master() {
        let now = Instant::now();
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, PLAYING));
        decks.decks.insert(2, deck(now, REQUESTED | FOLLOWING));
        decks.set_master(Some((1, 12)));
        let later = now + Duration::from_millis(125);
        assert_eq!(
            decks.states(later),
            [
                DeckState {
                    id: 1,
                    playing: true,
                    synced: false,
                    master: true,
                    bpm100: Some(12000),
                    phase: Some(256),
                    loaded: None,
                },
                DeckState {
                    id: 2,
                    playing: false,
                    synced: true,
                    master: false,
                    bpm100: Some(12000),
                    phase: Some(256),
                    loaded: None,
                },
            ]
        );
        // A stale clock leaves the tempo and place unknown.
        let states = decks.states(now + MAX_AGE * 2);
        assert_eq!((states[0].bpm100, states[0].phase), (None, None));

        decks.set_lan(lan_beat(now, 0), now);
        let states = decks.states(now);
        assert_eq!(states.len(), 2);
        assert!(!states[0].master, "the LAN master outranks deck 1");
    }

    #[test]
    fn a_lan_master_drives_a_synced_deck_between_beats() {
        let now = Instant::now();
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, PLAYING | REQUESTED | BEAT_SYNC | FOLLOWING));
        decks.set_lan(lan_beat(now, 2), now);
        assert_eq!(decks.master, Some((LAN, 2)));
        // 128 BPM is a 468 ms beat; 117 ms later the phase is 2.25 beats.
        let (phase, index, _) =
            decks.reference(1, now + Duration::from_millis(117), BEAT_CONTROL_BYTES);
        assert_eq!((phase, index), (2 * 1024 + 256, GRANTED | 3200));
        // One lost beat packet is bridged; two are not.
        let (phase, _, _) =
            decks.reference(1, now + Duration::from_millis(900), BEAT_CONTROL_BYTES);
        assert_eq!(phase, (2 * 1024 + 900_000u32 * 1024 / 468_000) as u16 & BAR_MASK);
        let (phase, index, _) =
            decks.reference(1, now + Duration::from_millis(1000), BEAT_CONTROL_BYTES);
        assert_eq!((phase, index), (0, GRANTED));
    }

    #[test]
    fn a_lan_master_outranks_a_deck_master_and_hands_back_when_it_stops() {
        let now = Instant::now();
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, PLAYING));
        decks.decks.insert(2, deck(now, PLAYING | REQUESTED | BEAT_SYNC | FOLLOWING));
        decks.reference(2, now, BEAT_CONTROL_BYTES);
        assert_eq!(decks.master, Some((1, 12)));

        decks.set_lan(lan_beat(now, 0), now);
        let (_, index, _) = decks.reference(1, now, BEAT_CONTROL_BYTES);
        assert_eq!(index & MASTER, 0, "deck 1 is no longer master, and may follow too");
        assert_eq!(decks.reference(2, now, BEAT_CONTROL_BYTES).1, GRANTED | 3200);

        // The LAN master stops: the synced, playing deck takes over.
        decks.set_lan(None, now);
        assert_eq!(decks.master, Some((2, 12)));
        assert_eq!(decks.reference(2, now, BEAT_CONTROL_BYTES).1 & MASTER, MASTER);
    }

    #[test]
    fn a_session_cannot_take_the_lan_masters_id() {
        let peers = Peers::default();
        assert_ne!(Session::new(&peers, LAN).id, LAN);
    }

    fn role(decks: &mut Decks, id: u32, now: Instant) -> u16 {
        decks.reference(id, now, BEAT_CONTROL_BYTES).1 & MASTER
    }

    #[test]
    fn a_claiming_follower_swaps_roles_with_the_master() {
        let now = Instant::now();
        for beat_sync in [true, false] {
            let mode = if beat_sync { BEAT_SYNC } else { 0 };
            let mut decks = Decks::default();
            decks.decks.insert(1, deck(now, PLAYING));
            decks
                .decks
                .insert(2, deck(now, PLAYING | REQUESTED | FOLLOWING | mode));
            assert_eq!(role(&mut decks, 2, now), GRANTED);
            assert_eq!(role(&mut decks, 1, now), MASTER);

            decks.claim_master(2, now);
            decks.claim_master(2, now); // The flag stays up until the deck sees the role.
            assert_eq!(decks.master, Some((2, 12)));
            assert_eq!(role(&mut decks, 2, now), MASTER);
            assert_eq!(role(&mut decks, 1, now), GRANTED);
            assert_eq!(decks.offered(1, now), Some(beat_sync));

            // Older firmware lets the offer lapse.
            let late = now + OFFER_LEASE + Duration::from_millis(1);
            assert_eq!(decks.offered(1, late), None);
            assert_eq!(role(&mut decks, 1, late), 0);

            // Taken up in time, it is an ordinary request.
            decks.claim_master(2, now);
            decks.followers = BTreeSet::from([1]);
            decks
                .decks
                .insert(1, deck(now, PLAYING | REQUESTED | FOLLOWING | mode));
            assert_eq!(role(&mut decks, 1, late), GRANTED);
        }
    }

    #[test]
    fn an_offer_waits_for_the_new_masters_tempo() {
        let now = Instant::now();
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, PLAYING));
        decks
            .decks
            .insert(2, deck(now, PLAYING | REQUESTED | BEAT_SYNC | FOLLOWING));
        assert_eq!(role(&mut decks, 2, now), GRANTED);
        // Deck 2 has just started: it plays, but has no beat clock yet.
        decks.decks.get_mut(&2).unwrap().sample = None;
        decks.claim_master(2, now);
        let mut at = now;
        while at < now + OFFER_LIMIT {
            assert_eq!(role(&mut decks, 1, at), GRANTED);
            at += OFFER_LEASE / 2;
        }
        at = now + OFFER_LIMIT + Duration::from_millis(1);
        assert_eq!(role(&mut decks, 1, at), 0);
    }

    #[test]
    fn the_master_passes_its_role_to_a_playing_deck() {
        let now = Instant::now();
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, PLAYING));
        decks.decks.insert(2, deck(now, 0));
        decks.claim_master(1, now);
        decks.yield_master(1, now);
        assert_eq!(decks.master, Some((1, 12)), "nobody else plays");
        decks
            .decks
            .insert(2, deck(now, PLAYING | REQUESTED | BEAT_SYNC | FOLLOWING));
        assert_eq!(role(&mut decks, 2, now), GRANTED);
        decks.yield_master(1, now);
        decks.yield_master(1, now); // Still set in the next report: no longer the master.
        assert_eq!(decks.master, Some((2, 12)));
        assert_eq!(decks.followers, BTreeSet::from([1]));
        assert_eq!(decks.offered(1, now), Some(true));
    }

    #[test]
    fn the_first_deck_to_play_is_the_master() {
        let now = Instant::now();
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, 0));
        decks.decks.insert(2, deck(now, 0));
        assert_eq!(role(&mut decks, 2, now), 0);
        assert_eq!(decks.master, None);
        decks.decks.insert(2, deck(now, PLAYING));
        assert_eq!(role(&mut decks, 2, now), MASTER);
        // Another deck starting later leaves it the role, with sync on or off.
        for sync in [0, REQUESTED | BEAT_SYNC] {
            decks.decks.insert(1, deck(now, PLAYING | sync));
            role(&mut decks, 1, now);
            assert_eq!(decks.master, Some((2, 12)));
        }
        // It stops: the deck still playing leads. All stop: the next to play.
        decks.decks.insert(1, deck(now, PLAYING));
        decks.decks.insert(2, deck(now, 0));
        role(&mut decks, 2, now);
        assert_eq!(decks.master, Some((1, 12)));
        decks.decks.insert(1, deck(now, 0));
        role(&mut decks, 1, now);
        assert_eq!(decks.master, None);
        decks.decks.insert(2, deck(now, PLAYING));
        assert_eq!(role(&mut decks, 2, now), MASTER);
    }

    #[test]
    fn a_track_without_a_beat_grid_does_not_lead() {
        let now = Instant::now();
        let mut decks = Decks::default();
        let mut plain = deck(now, PLAYING);
        plain.sample = None;
        decks.decks.insert(1, plain);
        role(&mut decks, 1, now);
        assert_eq!(decks.master, None);
        decks.decks.insert(2, deck(now, PLAYING));
        assert_eq!(role(&mut decks, 2, now), MASTER);
    }

    #[test]
    fn a_claim_needs_a_playing_deck_and_no_lan_master() {
        let now = Instant::now();
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, PLAYING));
        decks.decks.insert(2, deck(now, 0));
        decks.claim_master(2, now);
        assert_eq!(decks.master, None);
        // Not following: nobody is made to follow the new master.
        decks.claim_master(1, now);
        assert_eq!(decks.master, Some((1, 12)));
        assert!(decks.followers.is_empty());
        decks.set_lan(lan_beat(now, 0), now);
        decks.claim_master(1, now);
        assert_eq!(decks.master, Some((LAN, 2)));
    }

    #[test]
    fn a_cued_follower_gets_the_masters_next_track() {
        let now = Instant::now();
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, PLAYING));
        decks
            .decks
            .insert(2, deck(now, REQUESTED | BEAT_SYNC | FOLLOWING));
        assert_eq!(role(&mut decks, 2, now), GRANTED);
        // Stopped, then playing another track, while deck 2 waits at its cue.
        decks.decks.get_mut(&1).unwrap().flags = 0;
        assert_eq!(role(&mut decks, 2, now), GRANTED);
        let first = decks.decks.get_mut(&1).unwrap();
        first.flags = PLAYING;
        first.track = Some(13);
        assert_eq!(
            decks.reference(2, now, BEAT_CONTROL_BYTES).1,
            GRANTED | 3000
        );
        assert_eq!(decks.master, Some((1, 13)));
    }

    #[test]
    fn a_tempo_sync_follower_takes_over_and_the_old_master_can_follow_it() {
        let now = Instant::now();
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, PLAYING));
        decks
            .decks
            .insert(2, deck(now, PLAYING | REQUESTED | FOLLOWING));
        assert_eq!(role(&mut decks, 2, now), GRANTED);
        // Deck 1 loads its next track with sync still on.
        let first = decks.decks.get_mut(&1).unwrap();
        first.flags = REQUESTED;
        first.track = Some(13);
        assert_eq!(role(&mut decks, 2, now), MASTER);
        assert_eq!(role(&mut decks, 1, now), GRANTED);
    }

    #[test]
    fn tempo_sync_follower_takes_over_at_track_end_or_detach() {
        #[derive(Clone, Copy, Debug)]
        enum Exit {
            TrackEnd,
            Detach,
        }
        let now = Instant::now();
        for exit in [Exit::TrackEnd, Exit::Detach] {
            let mut decks = Decks::default();
            for id in [1, 2] {
                decks.decks.insert(
                    id,
                    Deck {
                        sample: Some(Sample {
                            at: now,
                            phase: id as u16,
                            period_ms: 500,
                            bpm100: 12000,
                            max_age: MAX_AGE,
                        }),
                        seen: now,
                        flags: PLAYING,
                        track: Some(12),
                        loaded: None,
                    },
                );
            }
            decks.decks.get_mut(&2).unwrap().flags |= REQUESTED | BEAT_SYNC | FOLLOWING;
            decks.reference(2, now, BEAT_CONTROL_BYTES);
            assert_eq!(decks.master, Some((1, 12)));
            // A jog nudge leaves the follower in Tempo Sync.
            decks.decks.get_mut(&2).unwrap().flags &= !BEAT_SYNC;

            let at = match exit {
                Exit::TrackEnd => {
                    // A finished track clears PLAYING but keeps the same track.
                    let old = decks.decks.get_mut(&1).unwrap();
                    old.flags = 0;
                    old.sample = None;
                    now
                }
                Exit::Detach => {
                    decks.forget(1);
                    now
                }
            };
            let (_, index, _) = decks.reference(2, at, BEAT_CONTROL_BYTES);
            assert_eq!(index, MASTER, "{exit:?}");
            assert_eq!(decks.master, Some((2, 12)), "{exit:?}");
            assert!(decks.followers.is_empty(), "{exit:?}");
        }
    }

    #[test]
    fn every_deck_that_asks_follows_the_master() {
        let now = Instant::now();
        let sync = PLAYING | REQUESTED | BEAT_SYNC;
        let mut decks = Decks::default();
        // The master has the highest id, so order alone cannot pick it.
        decks.decks.insert(1, deck(now, sync));
        decks.decks.insert(2, deck(now, sync));
        decks.decks.insert(3, deck(now, sync));
        decks.decks.insert(4, deck(now, PLAYING));
        for id in 1..=3 {
            assert_eq!(role(&mut decks, id, now), GRANTED, "deck {id}");
            assert_eq!(decks.master, Some((4, 12)));
        }
        assert_eq!(role(&mut decks, 4, now), MASTER);
        for id in 1..=3 {
            decks.decks.get_mut(&id).unwrap().flags |= FOLLOWING;
        }

        // Deck 2 claims: the old master is offered its place, the rest follow on.
        decks.claim_master(2, now);
        assert_eq!(role(&mut decks, 2, now), MASTER);
        for id in [1, 3, 4] {
            assert_eq!(role(&mut decks, id, now), GRANTED, "deck {id}");
        }
        assert_eq!(decks.offered(4, now), Some(true));

        // The master stops: one follower takes over, the other follows it.
        decks.forget(4);
        decks.decks.get_mut(&2).unwrap().flags = 0;
        assert_eq!(role(&mut decks, 3, now), GRANTED);
        assert_eq!(decks.master, Some((1, 12)));
        assert_eq!(role(&mut decks, 1, now), MASTER);

        // One follower leaving does not touch the other.
        decks.decks.insert(2, deck(now, sync));
        assert_eq!(role(&mut decks, 2, now), GRANTED);
        decks.decks.get_mut(&3).unwrap().flags = PLAYING;
        assert_eq!(role(&mut decks, 3, now), 0);
        assert_eq!(role(&mut decks, 2, now), GRANTED);
        assert_eq!(decks.followers, BTreeSet::from([2]));
    }

    #[test]
    fn a_playing_follower_takes_over_before_one_waiting_at_its_cue() {
        let now = Instant::now();
        let sync = REQUESTED | BEAT_SYNC | FOLLOWING;
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, sync));
        decks.decks.insert(2, deck(now, PLAYING | sync));
        decks.decks.insert(3, deck(now, PLAYING));
        assert_eq!(role(&mut decks, 1, now), GRANTED);
        assert_eq!(role(&mut decks, 2, now), GRANTED);
        assert_eq!(decks.master, Some((3, 12)));
        decks.decks.get_mut(&3).unwrap().flags = 0;
        assert_eq!(role(&mut decks, 1, now), GRANTED);
        assert_eq!(decks.master, Some((2, 12)));
    }

    #[test]
    fn a_deck_asks_the_lan_master_and_takes_the_role_when_it_is_handed_over() {
        let now = Instant::now();
        let sync = PLAYING | REQUESTED | BEAT_SYNC | FOLLOWING;
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, sync));
        decks.decks.insert(2, deck(now, sync));
        decks.set_lan(lan_beat(now, 0), now);
        assert_eq!(role(&mut decks, 1, now), GRANTED);
        assert_eq!(role(&mut decks, 2, now), GRANTED);

        decks.claim_master(2, now);
        assert_eq!(decks.master, Some((LAN, 2)), "not before the LAN agrees");
        assert_eq!(recent(decks.lan_claim), Some(2));
        assert!(decks.take_from_lan(2));
        assert_eq!(decks.lan_claim, None);
        assert_eq!(role(&mut decks, 2, now), MASTER);
        assert_eq!(role(&mut decks, 1, now), GRANTED);

        decks.decks.get_mut(&1).unwrap().flags = 0;
        assert!(!decks.take_from_lan(1), "a stopped deck cannot lead");
    }

    #[test]
    fn a_lone_playing_deck_leads_the_lan_and_can_pass_the_role_there() {
        let now = Instant::now();
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, 0));
        decks.decks.insert(2, deck(now, PLAYING));
        decks.lead(now);
        assert_eq!(decks.master, Some((2, 12)));
        decks.yield_master(2, now);
        assert_eq!(decks.master, Some((2, 12)), "until a LAN player takes it");
        assert_eq!(recent(decks.lan_yield), Some(2));
    }

    #[test]
    fn a_new_lan_master_starts_a_new_phase_relation() {
        let now = Instant::now();
        let mut decks = Decks::default();
        decks.set_lan(lan_beat(now, 0), now);
        let revision = decks.master_revision;
        decks.set_lan(lan_beat(now, 1), now);
        assert_eq!(decks.master_revision, revision);
        let beat = lan_beat(now, 1).map(|beat| LanBeat { player: 3, ..beat });
        decks.set_lan(beat, now);
        assert_ne!(decks.master_revision, revision);
    }

    #[test]
    fn master_nudge_is_reported_to_followers_only() {
        let now = Instant::now();
        let mut decks = Decks::default();
        decks.decks.insert(1, deck(now, PLAYING));
        decks.decks.insert(2, deck(now, PLAYING | REQUESTED | BEAT_SYNC | FOLLOWING));
        assert_eq!(role(&mut decks, 2, now), GRANTED);
        assert_eq!(decks.master, Some((1, 12)));
        assert!(!decks.master_nudged(2, now));

        decks.decks.get_mut(&1).unwrap().flags |= MASTER_NUDGE;
        assert!(decks.master_nudged(2, now));
        assert!(!decks.master_nudged(1, now), "master does not receive its own nudge");
        assert!(
            !decks.master_nudged(2, now + MAX_AGE + Duration::from_millis(1)),
            "stale nudge expires"
        );
    }
}
