// SPDX-License-Identifier: GPL-2.0-or-later
use std::collections::{BTreeMap, HashMap, HashSet};

pub const BYTES: usize = 512;
const WORDS: usize = BYTES / 4;
const CUE_WORDS: usize = 7;
const MAX_CUES: usize = 10;
const PLAYED_PAGE: usize = 16;
const MAX_PLAYED: usize = 4096;

const MARK_PLAYED: u32 = 1;
const SAVE_CUE: u32 = 2;
const DELETE_CUE: u32 = 3;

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
}

impl Metadata {
    pub fn exchange(
        &mut self,
        cursor: usize,
        data: &[u8; BYTES],
        last_edit: &mut u32,
    ) -> [u8; BYTES] {
        let mut request = [0; WORDS];
        for (word, bytes) in request.iter_mut().zip(data.chunks_exact(4)) {
            *word = u32::from_be_bytes(bytes.try_into().unwrap());
        }
        let [query, serial, operation, track] = request[..4].try_into().unwrap();
        if serial != 0 && serial != *last_edit && track != 0 && track != u32::MAX {
            self.edit(operation, track, &request);
            *last_edit = serial;
        }

        let mut response = [0u32; WORDS];
        let start = cursor.min(self.played.len());
        let page = &self.played[start..(start + PLAYED_PAGE).min(self.played.len())];
        response[0] = page.len() as u32;
        response[1..1 + page.len()].copy_from_slice(page);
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
        result
    }

    fn edit(&mut self, operation: u32, track: u32, request: &[u32; WORDS]) {
        if operation == MARK_PLAYED {
            if self.played.len() < MAX_PLAYED && self.played_ids.insert(track) {
                self.played.push(track);
            }
            return;
        }
        let count = request[11] as usize;
        let cue: Cue = request[4..11].try_into().unwrap();
        if !matches!(operation, SAVE_CUE | DELETE_CUE) || count > MAX_CUES || !valid_cue(&cue) {
            return;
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
        }
    }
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
}
