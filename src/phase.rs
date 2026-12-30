// SPDX-License-Identifier: GPL-2.0-or-later
use crate::link::Transport;
use crate::wave::Master;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::sync::Mutex;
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
const REQUESTED: u8 = 1;
const BEAT_SYNC: u8 = 2;
const FOLLOWING: u8 = 4;
const PLAYING: u8 = 8;
/// The deck asks to be the master (BEAT SELECT + MASTER TEMPO).
const CLAIM_MASTER: u8 = 16;
/// The master asks another deck to take over (the same keys on the master).
const YIELD_MASTER: u8 = 32;
/// How long the old master may take to accept the follower role it is offered.
const OFFER_LEASE: Duration = Duration::from_secs(1);
/// The lease starts anew while the new master has no tempo to follow, as during
/// its start-up right after Play, but the offer never stands longer than this.
const OFFER_LIMIT: Duration = Duration::from_secs(5);
/// In a request that offers the follower role: follow in Beat Sync, not Tempo Sync.
const OFFER_BEAT_SYNC: u16 = 0x8000;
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

/// The follower role, held for an old master that has not asked for it.
struct Offer {
    to: u32,
    until: Instant,
    limit: Instant,
    beat_sync: bool,
}

#[derive(Default)]
struct Decks {
    decks: BTreeMap<u32, Deck>,
    follower: Option<u32>,
    master: Option<(u32, u16)>,
    master_revision: bool,
    offer: Option<Offer>,
}

impl Decks {
    fn set_master(&mut self, master: Option<(u32, u16)>) {
        if self.master != master {
            self.master = master;
            if master.is_some() {
                self.master_revision = !self.master_revision;
            }
        }
    }

    /// The playing deck `id` asks to be the master. If it was following, the
    /// two swap roles: the old master is offered the follower role, in the same
    /// sync mode. Until it reports a request of its own the offer is a lease,
    /// because older firmware ignores it.
    fn claim_master(&mut self, id: u32, now: Instant) {
        self.update_master(now);
        let Some(deck) = self.decks.get(&id) else {
            return;
        };
        let Some(track) = deck.track.filter(|&track| deck.playing(track)) else {
            return;
        };
        // The LAN's master outranks the decks, and it takes no requests.
        if self.master == Some((id, track)) || self.decks.contains_key(&LAN) {
            return;
        }
        let beat_sync = deck.flags & BEAT_SYNC != 0;
        let following = self.follower == Some(id) && deck.flags & FOLLOWING != 0;
        let old = self.master.map(|(old, _)| old);
        self.offer = None;
        if self.follower == Some(id) {
            self.follower = None;
        }
        if let Some(old) = old.filter(|old| following && self.decks.contains_key(old)) {
            self.follower = Some(old);
            self.offer = Some(Offer {
                to: old,
                until: now + OFFER_LEASE,
                limit: now + OFFER_LIMIT,
                beat_sync,
            });
        }
        self.set_master(Some((id, track)));
    }

    /// The master passes the role to its follower, or else to another playing deck.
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
            .follower
            .filter(|&other| ready(other))
            .or_else(|| self.decks.keys().copied().find(|&other| ready(other)));
        if let Some(next) = next {
            self.claim_master(next, now);
        }
    }

    /// Whether `id` holds an offer it has yet to take up, and in which mode.
    fn offered(&self, id: u32, now: Instant) -> Option<bool> {
        self.offer
            .as_ref()
            .filter(|offer| offer.to == id && now <= offer.until && self.follower == Some(id))
            .map(|offer| offer.beat_sync)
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
        let candidate = self.follower.and_then(|id| {
            let deck = self.decks.get(&id)?;
            // A jog nudge clears Beat Sync while the deck still follows the
            // master's tempo. It remains eligible to take over.
            (deck.flags & FOLLOWING != 0 && deck.requested(now)).then_some((id, deck))
        });
        if let Some((id, deck)) = candidate {
            if let Some(track) = deck.track.filter(|&track| deck.playing(track)) {
                self.follower = None;
                self.set_master(Some((id, track)));
            } else if let Some((id, track)) = self.decks.iter().find_map(|(&other, deck)| {
                let track = deck.track.filter(|&track| deck.playing(track))?;
                (other != id).then_some((other, track))
            }) {
                // The follower waits at its cue while the master plays its
                // next track, or while another deck plays.
                self.set_master(Some((id, track)));
            }
            // A follower's playing report can lag just behind a start. Keep
            // the handoff pending while it still requests sync.
        } else {
            self.set_master(None);
        }
    }

    fn reference(&mut self, id: u32, now: Instant, reply_len: u8) -> (u16, u16, bool) {
        self.update_master(now);
        let beat_control = reply_len == BEAT_CONTROL_BYTES;
        let requested = |id| self.decks.get(&id).is_some_and(|deck| deck.requested(now));
        let owner = self
            .follower
            .filter(|&id| requested(id) || self.offered(id, now).is_some());
        let is_master = self.master.is_some_and(|(master, track)| {
            master == id && self.decks.get(&id).is_some_and(|deck| deck.playing(track))
        });
        let peer = self.decks.iter().find_map(|(&peer_id, deck)| {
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
        self.follower = owner.or_else(|| (requested(id) && peer.is_some()).then_some(id));
        if beat_control && self.master.is_none() {
            if let Some((peer_id, _, _, _)) = peer {
                // Tempo Sync too, or a deck that keeps sync on for its next track
                // would pull the playing follower to its own tempo.
                if self.follower == Some(id) {
                    let deck = &self.decks[&peer_id];
                    if let Some(track) = deck.track.filter(|&track| deck.playing(track)) {
                        self.set_master(Some((peer_id, track)));
                    }
                }
            }
        }
        let role = match self.follower {
            Some(follower) if follower == id => GRANTED,
            Some(_) => BUSY,
            None => 0,
        };
        (phase, role | wire_bpm(bpm100), self.master_revision)
    }

    fn forget(&mut self, id: u32) {
        self.decks.remove(&id);
        if self.follower == Some(id) {
            self.follower = None;
        }
    }
}

fn wire_bpm(bpm100: u16) -> u16 {
    ((u32::from(bpm100) + 2) / 4).min(0x3fff) as u16
}

/// A beat from the tempo master on the Pro DJ Link LAN.
#[cfg_attr(not(feature = "lan"), allow(dead_code))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct LanBeat {
    /// When the beat happened.
    pub at: Instant,
    /// 0 on the downbeat, up to 3.
    pub beat_in_bar: u8,
    /// The master's effective tempo (track tempo times pitch), × 100.
    pub bpm100: u16,
}

#[cfg_attr(not(feature = "lan"), allow(dead_code))]
impl Decks {
    /// A LAN tempo master outranks the decks' own: the network has one master,
    /// and until the decks announce themselves they cannot claim it there.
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
                track: Some(0),
            },
        );
        if self.follower == Some(LAN) {
            self.follower = None;
        }
        self.set_master(Some((LAN, 0)));
    }
}

/// What one 850 is doing, as LAN decks should see it.
#[cfg_attr(not(feature = "lan"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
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

    /// Each connected 850's state now, for announcing it on the LAN.
    pub(crate) fn states(&self) -> Vec<DeckState> {
        self.0.lock().unwrap().states(Instant::now())
    }
}

pub(crate) struct Session<'a> {
    peers: &'a Peers,
    id: u32,
    tag: u16,
}

impl<'a> Session<'a> {
    pub(crate) fn new(peers: &'a Peers, id: u32) -> Self {
        // The hello's random id must not be the LAN master's.
        let id = if id == LAN { id ^ 1 } else { id };
        Self { peers, id, tag: 0 }
    }

    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    fn clear(&self) {
        self.peers.0.lock().unwrap().forget(self.id);
    }

    pub(crate) fn poll(&mut self, transport: &impl Transport, caps: u8) -> io::Result<()> {
        let start = Instant::now();
        let reply_len = if caps & crate::link::BEAT_CONTROL_CAPABILITY != 0 {
            BEAT_CONTROL_BYTES
        } else if caps & crate::link::TEMPO_SYNC_CAPABILITY != 0 {
            20
        } else {
            16
        };
        let ((phase, index, revision), offered) = {
            let mut decks = self.peers.0.lock().unwrap();
            let reference = decks.reference(self.id, start, reply_len);
            (reference, decks.offered(self.id, start))
        };
        self.tag = self.tag.wrapping_add(1);
        // The longer exchange also carries the master revision in bit 12.
        let tag = if reply_len == BEAT_CONTROL_BYTES {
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
        let track = (reply_len == BEAT_CONTROL_BYTES)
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
    fn only_one_deck_can_follow_and_it_drops_its_grant_when_it_leaves() {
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
                },
            );
        }
        assert_eq!(decks.reference(2, now, 20), (1, GRANTED | 3000, false));
        assert_eq!(decks.reference(1, now, 20), (2, BUSY | 3000, false));
        decks.forget(2);
        assert_eq!(decks.follower, None);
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
            assert_eq!(decks.follower, None);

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
        }
    }

    fn lan_beat(at: Instant, beat_in_bar: u8) -> Option<LanBeat> {
        Some(LanBeat {
            at,
            beat_in_bar,
            bpm100: 12800,
        })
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
                },
                DeckState {
                    id: 2,
                    playing: false,
                    synced: true,
                    master: false,
                    bpm100: Some(12000),
                    phase: Some(256),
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
        assert_eq!(decks.master, Some((LAN, 0)));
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
        assert_eq!(index & MASTER, BUSY, "deck 1 is no longer master; deck 2 follows");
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
            decks.follower = Some(1);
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
        assert_eq!((decks.master, decks.follower), (Some((2, 12)), Some(1)));
        assert_eq!(decks.offered(1, now), Some(true));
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
        assert_eq!((decks.master, decks.follower), (Some((1, 12)), None));
        decks.set_lan(lan_beat(now, 0), now);
        decks.claim_master(1, now);
        assert_eq!(decks.master, Some((LAN, 0)));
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
            assert_eq!(decks.follower, None, "{exit:?}");
        }
    }
}
