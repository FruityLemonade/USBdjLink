// SPDX-License-Identifier: GPL-2.0-or-later
use crate::link::Transport;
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
}

impl Sample {
    fn at(&self, now: Instant) -> Option<(u16, u16)> {
        let age = now.saturating_duration_since(self.at);
        (age <= MAX_AGE).then(|| {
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

#[derive(Default)]
struct Decks {
    decks: BTreeMap<u32, Deck>,
    follower: Option<u32>,
    master: Option<(u32, u16)>,
    master_revision: bool,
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
        let owner = self.follower.filter(|&id| requested(id));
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
                if self.follower == Some(id) && self.decks[&id].flags & BEAT_SYNC != 0 {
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

#[derive(Default)]
pub(crate) struct Peers(Mutex<Decks>);

pub(crate) struct Session<'a> {
    peers: &'a Peers,
    id: u32,
    tag: u16,
}

impl<'a> Session<'a> {
    pub(crate) fn new(peers: &'a Peers, id: u32) -> Self {
        Self { peers, id, tag: 0 }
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
        let (phase, index, revision) = self
            .peers
            .0
            .lock()
            .unwrap()
            .reference(self.id, start, reply_len);
        self.tag = self.tag.wrapping_add(1);
        // The longer exchange also carries the master revision in bit 12.
        let tag = if reply_len == BEAT_CONTROL_BYTES {
            (self.tag << 1) | u16::from(revision)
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
                })
        } else {
            None
        };
        self.peers.0.lock().unwrap().decks.insert(
            self.id,
            Deck {
                sample,
                seen: end,
                flags,
                track,
            },
        );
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
