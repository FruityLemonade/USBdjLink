// SPDX-License-Identifier: GPL-2.0-or-later
use std::collections::{BTreeMap, HashMap, HashSet};

pub const BYTES: usize = 512;
const WORDS: usize = BYTES / 4;
const CUE_WORDS: usize = 7;
const MAX_CUES: usize = 10;
const PLAYED_PAGE: usize = 16;
const MAX_PLAYED: usize = 4096;
const PATH_UNITS: usize = 64;
const PATH_OFFSET: usize = (1 + 3 + CUE_WORDS + 1 + MAX_CUES * CUE_WORDS) * 4;
const TAG_CURSOR: usize = PATH_OFFSET / 4 + PATH_UNITS / 2;
const TAG_RESPONSE: usize = 1 + PLAYED_PAGE + 2 + MAX_CUES * CUE_WORDS;
/// The ID of the History playlist the bridge writes, after the Tag List page.
const HISTORY_RESPONSE: usize = TAG_RESPONSE + 1 + TAG_PAGE;
const TAG_PAGE: usize = 16;
const MAX_TAG_EVENTS: usize = 65536;
/// Marks a Tag List event as a removal.
const TAG_REMOVED: u32 = 0x8000_0000;

const MARK_PLAYED: u32 = 1;
const SAVE_CUE: u32 = 2;
const DELETE_CUE: u32 = 3;
pub(crate) const RECORD_HISTORY: u32 = 4;
pub(crate) const TAG_ADD: u32 = 5;
pub(crate) const TAG_REMOVE: u32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Applied {
    pub operation: u32,
    pub track: u32,
}

type Cue = [u32; CUE_WORDS]; // flags, start, end, and four stock position words

#[derive(Default)]
struct Cues {
    revision: u32,
    entries: BTreeMap<(u32, u32), Cue>,
}

#[derive(Default)]
pub struct Metadata {
    played: Vec<u32>,
    played_ids: HashSet<u32>,
    cues: HashMap<u32, Cues>,
    pub(crate) pending: Option<(u32, String)>,
    pub(crate) pending_reported: bool,
    /// Every deck's plays, in the order the decks recorded them.
    pub(crate) history: Vec<u32>,
    /// How many of `history` are in the export's History playlist.
    pub(crate) history_saved: usize,
    pub(crate) history_session: crate::pdb::Session,
    pub(crate) history_reported: bool,
    /// The export's shared Tag List, in the order tracks were tagged.
    pub(crate) tags: Vec<u32>,
    /// Every change to `tags`; each deck replays it from its own cursor.
    tag_events: Vec<u32>,
}

impl Metadata {
    pub fn exchange(
        &mut self,
        cursor: usize,
        data: &[u8; BYTES],
        last_edit: &mut u32,
    ) -> ([u8; BYTES], Option<Applied>) {
        let mut request = [0; WORDS];
        for (word, bytes) in request.iter_mut().zip(data.chunks_exact(4)) {
            *word = u32::from_be_bytes(bytes.try_into().unwrap());
        }
        let [query, serial, operation, track] = request[..4].try_into().unwrap();
        let applied = if serial != 0 && serial != *last_edit && track != 0 && track != u32::MAX {
            let applied = self.edit(operation, track, &request);
            *last_edit = serial;
            applied
        } else {
            None
        };

        let mut response = [0u32; WORDS];
        let start = cursor.min(self.played.len());
        let page = &self.played[start..(start + PLAYED_PAGE).min(self.played.len())];
        response[0] = page.len() as u32;
        response[1..1 + page.len()].copy_from_slice(page);
        let start = (request[TAG_CURSOR] as usize).min(self.tag_events.len());
        let page = &self.tag_events[start..(start + TAG_PAGE).min(self.tag_events.len())];
        response[TAG_RESPONSE] = page.len() as u32;
        // A deck that finds this playlist on the drive adds its plays to it.
        response[HISTORY_RESPONSE] =
            self.history_session.playlist.as_ref().map_or(0, |&(id, _)| id);
        response[TAG_RESPONSE + 1..TAG_RESPONSE + 1 + page.len()].copy_from_slice(page);
        if let Some(cues) = self.cues.get(&query) {
            response[17] = cues.revision;
            response[18] = cues.entries.len() as u32;
            for (dest, cue) in response[19..]
                .chunks_exact_mut(CUE_WORDS)
                .zip(cues.entries.values())
            {
                dest.copy_from_slice(cue);
            }
        }

        let mut result = [0; BYTES];
        for (bytes, word) in result.chunks_exact_mut(4).zip(response) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
        (result, applied)
    }

    pub(crate) fn cue_list(&self, track: u32) -> Vec<[u32; 7]> {
        self.cues
            .get(&track)
            .map(|cues| cues.entries.values().copied().collect())
            .unwrap_or_default()
    }

    fn edit(&mut self, operation: u32, track: u32, request: &[u32; WORDS]) -> Option<Applied> {
        if operation == RECORD_HISTORY {
            // A stock player skips a repeat of its last entry; so does the set.
            if self.history.last() == Some(&track) {
                return None;
            }
            self.history.push(track);
            return Some(Applied { operation, track });
        }
        if matches!(operation, TAG_ADD | TAG_REMOVE) {
            if track & TAG_REMOVED != 0 || self.tag_events.len() >= MAX_TAG_EVENTS {
                return None;
            }
            let index = self.tags.iter().position(|&tagged| tagged == track);
            match (operation, index) {
                (TAG_ADD, None) => self.tags.push(track),
                (TAG_REMOVE, Some(index)) => {
                    self.tags.remove(index);
                }
                _ => return None,
            }
            self.tag_events
                .push(if operation == TAG_ADD { track } else { track | TAG_REMOVED });
            return Some(Applied { operation, track });
        }
        if operation == MARK_PLAYED {
            if self.played.len() < MAX_PLAYED && self.played_ids.insert(track) {
                self.played.push(track);
            }
            return None;
        }
        let count = request[11] as usize;
        let cue: Cue = request[4..11].try_into().unwrap();
        if !matches!(operation, SAVE_CUE | DELETE_CUE) || count > MAX_CUES || !valid_cue(&cue) {
            return None;
        }
        let cues = self.cues.entry(track).or_insert_with(|| Cues {
            revision: 1,
            entries: request[12..12 + count * CUE_WORDS]
                .chunks_exact(CUE_WORDS)
                .map(|words| <Cue>::try_from(words).unwrap())
                .filter(valid_cue)
                .map(|cue| (cue_key(&cue), cue))
                .collect(),
        });
        let key = cue_key(&cue);
        let changed = match operation {
            SAVE_CUE if cues.entries.len() < MAX_CUES || cues.entries.contains_key(&key) => {
                cues.entries.insert(key, cue) != Some(cue)
            }
            DELETE_CUE => cues.entries.remove(&key).is_some(),
            _ => false,
        };
        if changed {
            cues.revision = cues.revision.wrapping_add(1).max(1);
            Some(Applied { operation, track })
        } else {
            None
        }
    }
}

pub(crate) fn path(data: &[u8; BYTES]) -> Option<String> {
    let mut units = Vec::new();
    for chunk in data[PATH_OFFSET..PATH_OFFSET + PATH_UNITS * 2].chunks_exact(2) {
        let unit = u16::from_be_bytes([chunk[0], chunk[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    (!units.is_empty()).then(|| String::from_utf16_lossy(&units))
}

fn valid_cue(cue: &Cue) -> bool {
    cue[0] != u32::MAX && cue[1] != u32::MAX && (cue[0] & 1 == 0 || cue[2] > cue[1])
}

fn cue_key(cue: &Cue) -> (u32, u32) {
    (cue[1], if cue[0] & 1 == 0 { 0 } else { cue[2] })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(metadata: &mut Metadata, serial: &mut u32, cue: Cue, original: Cue) {
        let mut words = [0; WORDS];
        words[..4].copy_from_slice(&[42, 1, SAVE_CUE, 42]);
        words[4..11].copy_from_slice(&cue);
        words[11] = 1;
        words[12..19].copy_from_slice(&original);
        let mut payload = [0; BYTES];
        for (bytes, word) in payload.chunks_exact_mut(4).zip(words) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
        metadata.exchange(0, &payload, serial);
    }

    #[test]
    fn simultaneous_saves_preserve_the_original_and_both_edits() {
        let mut metadata = Metadata::default();
        let original = [0, 100, 0, 0, 0, 0, 0];
        let first = [1, 200, 300, 0, 0, 0, 0];
        let second = [0, 400, 0, 0, 0, 0, 0];
        let (mut first_serial, mut second_serial) = (0, 0);
        save(&mut metadata, &mut first_serial, first, original);
        save(&mut metadata, &mut second_serial, second, original);
        let stored = &metadata.cues[&42].entries;
        assert_eq!(
            stored.values().copied().collect::<Vec<_>>(),
            vec![original, first, second],
        );
    }

    fn edit_list(
        metadata: &mut Metadata,
        serial: &mut u32,
        last: &mut u32,
        before: &[Cue],
        after: &[Cue],
    ) {
        for cue in before {
            if !after.contains(cue) {
                send(metadata, serial, last, DELETE_CUE, *cue, before);
            }
        }
        for cue in after {
            if !before.contains(cue) {
                send(metadata, serial, last, SAVE_CUE, *cue, before);
            }
        }
    }

    fn send(
        metadata: &mut Metadata,
        serial: &mut u32,
        last: &mut u32,
        operation: u32,
        cue: Cue,
        list: &[Cue],
    ) {
        *serial = serial.wrapping_add(1).max(1);
        let mut words = [0; WORDS];
        words[..4].copy_from_slice(&[42, *serial, operation, 42]);
        words[4..11].copy_from_slice(&cue);
        words[11] = list.len() as u32;
        for (index, item) in list.iter().enumerate() {
            words[12 + index * CUE_WORDS..12 + (index + 1) * CUE_WORDS].copy_from_slice(item);
        }
        let mut payload = [0; BYTES];
        for (bytes, word) in payload.chunks_exact_mut(4).zip(words) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
        metadata.exchange(0, &payload, last);
    }

    fn record(metadata: &mut Metadata, last: &mut u32, serial: u32, track: u32) {
        let mut words = [0; WORDS];
        words[..4].copy_from_slice(&[0, serial, RECORD_HISTORY, track]);
        let mut payload = [0; BYTES];
        for (bytes, word) in payload.chunks_exact_mut(4).zip(words) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
        metadata.exchange(0, &payload, last);
    }

    /// Send one Tag List edit (or none, with serial 0) and return the events
    /// the response carries from `cursor`.
    fn tag(
        metadata: &mut Metadata,
        last: &mut u32,
        serial: u32,
        operation: u32,
        track: u32,
        cursor: u32,
    ) -> Vec<u32> {
        let mut words = [0; WORDS];
        words[..4].copy_from_slice(&[0, serial, operation, track]);
        words[TAG_CURSOR] = cursor;
        let mut payload = [0; BYTES];
        for (bytes, word) in payload.chunks_exact_mut(4).zip(words) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
        let (response, _) = metadata.exchange(0, &payload, last);
        let word = |index: usize| {
            u32::from_be_bytes(response[index * 4..index * 4 + 4].try_into().unwrap())
        };
        (0..word(TAG_RESPONSE) as usize).map(|index| word(TAG_RESPONSE + 1 + index)).collect()
    }

    #[test]
    fn the_tag_list_is_shared_in_order_and_replayed_from_each_cursor() {
        let mut metadata = Metadata::default();
        let (mut a, mut b) = (0, 0);
        assert_eq!(tag(&mut metadata, &mut a, 1, TAG_ADD, 7, 0), [7]);
        assert_eq!(tag(&mut metadata, &mut b, 1, TAG_ADD, 9, 0), [7, 9]);
        // An echo of a deck applying the other's add changes nothing.
        assert_eq!(tag(&mut metadata, &mut b, 2, TAG_ADD, 7, 2), []);
        assert_eq!(tag(&mut metadata, &mut b, 3, TAG_REMOVE, 7, 2), [7 | TAG_REMOVED]);
        assert_eq!(tag(&mut metadata, &mut a, 2, TAG_REMOVE, 8, 1), [9, 7 | TAG_REMOVED]);
        assert_eq!(metadata.tags, [9]);
        assert!(metadata.played.is_empty() && metadata.history.is_empty());
        // A deck that joins later replays the whole stream to the same list.
        assert_eq!(tag(&mut metadata, &mut 0, 0, 0, 0, 0), [7, 9, 7 | TAG_REMOVED]);
    }

    #[test]
    fn tag_events_arrive_in_pages_of_sixteen() {
        let mut metadata = Metadata::default();
        let mut last = 0;
        for track in 1..=20 {
            tag(&mut metadata, &mut last, track, TAG_ADD, track, 0);
        }
        assert_eq!(tag(&mut metadata, &mut 0, 0, 0, 0, 0), (1..=16).collect::<Vec<_>>());
        assert_eq!(tag(&mut metadata, &mut 0, 0, 0, 0, 16), [17, 18, 19, 20]);
        assert_eq!(tag(&mut metadata, &mut 0, 0, 0, 0, 99), []);
    }

    #[test]
    fn decks_are_told_which_history_the_bridge_writes() {
        let mut metadata = Metadata::default();
        let told = |metadata: &mut Metadata| {
            let (response, _) = metadata.exchange(0, &[0; BYTES], &mut Default::default());
            u32::from_be_bytes(response[424..428].try_into().unwrap())
        };
        assert_eq!(told(&mut metadata), 0);
        metadata.history_session.playlist = Some((4, "HISTORY 004".into()));
        assert_eq!(told(&mut metadata), 4);
    }

    #[test]
    fn history_keeps_the_order_of_both_decks_without_repeats() {
        let mut metadata = Metadata::default();
        let (mut a, mut b) = (0, 0);
        record(&mut metadata, &mut a, 1, 5);
        record(&mut metadata, &mut b, 1, 9);
        record(&mut metadata, &mut b, 1, 9); // a resend of B's edit
        record(&mut metadata, &mut b, 2, 9); // B's next play of the same track
        record(&mut metadata, &mut a, 2, 5);
        assert_eq!(metadata.history, vec![5, 9, 5]);
        assert!(metadata.played.is_empty(), "history does not mark tracks played");
    }

    #[test]
    fn path_is_read_from_the_edit_tail() {
        let mut data = [0; BYTES];
        let text: Vec<u16> = "C:/PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT"
            .encode_utf16()
            .collect();
        for (i, unit) in text.iter().enumerate() {
            data[PATH_OFFSET + i * 2..PATH_OFFSET + i * 2 + 2].copy_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(
            path(&data).as_deref(),
            Some("C:/PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT")
        );
    }

    #[test]
    fn a_save_that_replaces_a_cue_removes_the_old_entry() {
        let mut metadata = Metadata::default();
        let original = [0, 100, 0, 0, 0, 0, 0];
        let replacement = [0, 200, 0, 0, 0, 0, 0];
        let (mut serial, mut last) = (0, 0);
        edit_list(&mut metadata, &mut serial, &mut last, &[], &[original]);
        edit_list(
            &mut metadata,
            &mut serial,
            &mut last,
            &[original],
            &[replacement],
        );
        assert_eq!(metadata.cue_list(42), vec![replacement]);
    }
}
