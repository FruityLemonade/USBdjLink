// SPDX-License-Identifier: GPL-2.0-or-later
//! Append a shared set History to a rekordbox `export.pdb`.
//!
//! A CDJ-850 records its own History in the export it plays from: one row in the
//! `history_playlists` table (11) named `HISTORY nnn`, and one `(track, playlist,
//! entry)` row per play in `history_entries` (12). The bridge writes the same rows
//! for every linked deck, so rekordbox imports one ordered list for the set.
//!
//! Pages are written in place. A table's next page is its "empty candidate"; the
//! bridge only uses a candidate that already lies inside the file, and [`reserve`]
//! grows the file for that before any deck mounts it, so the file never grows, and
//! no FAT cluster moves, while decks read it.
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};

const PAGE: usize = 4096;
const HEADER: usize = 0x28;
const TRACKS: u32 = 0;
const HISTORY_PLAYLISTS: u32 = 11;
const HISTORY_ENTRIES: u32 = 12;
const DATA_FLAGS: u8 = 0x24;
const INDEX_PAGE: u8 = 0x40;
const NO_PAGE: u32 = 0x03ff_ffff;
const MAX_ROWS: u32 = 256;
/// The stock player also stops a History playlist at 999 entries.
pub(crate) const MAX_ENTRIES: u32 = 999;
const GROUP: usize = 0x24;

pub(crate) trait PdbFile {
    fn len(&self) -> u64;
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()>;
    fn extend(&mut self, len: u64) -> io::Result<()>;
    fn sync(&self) -> io::Result<()>;
}

/// A track's audio file: its path as the deck will look it up, such as
/// `/Contents/Artist/Album/Title.mp3`, and its size when it was exported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrackFile {
    pub path: String,
    pub size: u32,
}

/// The History playlist this bridge run appends to.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(crate) struct Session {
    pub playlist: Option<(u32, String)>,
    pub entries: u32,
    /// The track of the last entry.
    pub last: u32,
}

struct Table {
    slot: usize,
    candidate: u32,
    first: u32,
    last: u32,
}

struct Db<'a, F: PdbFile + ?Sized> {
    file: &'a F,
    pages: BTreeMap<u32, Box<[u8; PAGE]>>,
    touched: Vec<u32>,
    file_pages: u64,
}

impl<'a, F: PdbFile + ?Sized> Db<'a, F> {
    fn open(file: &'a F) -> io::Result<Self> {
        let mut db = Self {
            file,
            pages: BTreeMap::new(),
            touched: Vec::new(),
            file_pages: file.len() / PAGE as u64,
        };
        let header = db.page(0)?;
        if le32(header, 0) != 0 || le32(header, 4) != PAGE as u32 {
            return Err(invalid("export.pdb does not use 4096-byte pages"));
        }
        Ok(db)
    }

    fn page(&mut self, index: u32) -> io::Result<&mut [u8; PAGE]> {
        if !self.pages.contains_key(&index) {
            if u64::from(index) >= self.file_pages {
                return Err(io::Error::new(
                    ErrorKind::StorageFull,
                    "no reserved page left in export.pdb",
                ));
            }
            let mut data = Box::new([0; PAGE]);
            self.file.read_at(u64::from(index) * PAGE as u64, &mut data[..])?;
            self.pages.insert(index, data);
        }
        Ok(self.pages.get_mut(&index).unwrap())
    }

    fn touch(&mut self, index: u32) {
        if !self.touched.contains(&index) {
            self.touched.push(index);
        }
    }

    fn table(&mut self, kind: u32) -> io::Result<Table> {
        let header = self.page(0)?;
        let count = le32(header, 8) as usize;
        for slot in 0..count.min((PAGE - 0x1c) / 16) {
            let at = 0x1c + slot * 16;
            if le32(header, at) == kind {
                return Ok(Table {
                    slot,
                    candidate: le32(header, at + 4),
                    first: le32(header, at + 8),
                    last: le32(header, at + 12),
                });
            }
        }
        Err(invalid("export.pdb has no History tables"))
    }

    fn store_table(&mut self, table: &Table) -> io::Result<()> {
        let header = self.page(0)?;
        let at = 0x1c + table.slot * 16;
        put32(header, at + 4, table.candidate);
        put32(header, at + 8, table.first);
        put32(header, at + 12, table.last);
        self.touch(0);
        Ok(())
    }

    /// Every present row of a table, in page order.
    fn rows(&mut self, kind: u32) -> io::Result<Vec<Vec<u8>>> {
        let table = self.table(kind)?;
        let mut rows = Vec::new();
        let mut index = table.first;
        for _ in 0..self.file_pages {
            let page = self.page(index)?;
            if page[0x1b] & INDEX_PAGE == 0 && le32(page, 8) == kind {
                let offsets = (le24(page, 0x18) & 0x1fff) as usize;
                for row in 0..offsets {
                    let base = PAGE - (row / 16) * GROUP;
                    let present = le16(page, base - 4) & (1 << (row % 16)) != 0;
                    let at = HEADER + le16(page, base - 6 - 2 * (row % 16)) as usize;
                    if present && at < PAGE {
                        rows.push(page[at..].to_vec());
                    }
                }
            }
            let next = le32(page, 0x0c);
            if index == table.last || next == 0 || next == NO_PAGE {
                break;
            }
            index = next;
        }
        Ok(rows)
    }

    /// An id that no History playlist has, nor any entry: a playlist whose name
    /// row was lost still owns its entries.
    fn free_playlist_id(&mut self, playlists: &[Vec<u8>]) -> io::Result<u32> {
        let named = playlists.iter().filter(|row| row.len() >= 4).map(|row| le32(row, 0));
        let entries = self.rows(HISTORY_ENTRIES)?;
        let used = entries.iter().filter(|row| row.len() >= 8).map(|row| le32(row, 4));
        Ok(named.chain(used).max().unwrap_or(0) + 1)
    }

    fn bump_sequence(&mut self, index: u32) -> io::Result<()> {
        if self.touched.contains(&index) {
            return Ok(());
        }
        let header = self.page(0)?;
        let sequence = le32(header, 0x14);
        put32(header, 0x14, sequence.wrapping_add(1));
        self.touch(0);
        put32(self.page(index)?, 0x10, sequence);
        self.touch(index);
        Ok(())
    }

    fn insert(&mut self, kind: u32, row: &[u8]) -> io::Result<()> {
        let mut table = self.table(kind)?;
        let last = table.last;
        let page = self.page(last)?;
        let is_data = page[0x1b] & INDEX_PAGE == 0 && le32(page, 8) == kind;
        let room = is_data && fits(page, row.len());
        if !room {
            let fresh = table.candidate;
            let header = self.page(0)?;
            let next_unused = le32(header, 0x0c);
            {
                let page = self.page(fresh)?;
                page.fill(0);
                put32(page, 4, fresh);
                put32(page, 8, kind);
                put32(page, 0x0c, next_unused);
                page[0x1b] = DATA_FLAGS;
                put16(page, 0x1c, (PAGE - HEADER) as u16);
                put16(page, 0x20, 1);
            }
            if is_data {
                put32(self.page(last)?, 0x0c, fresh);
                self.touch(last);
            } else {
                let index = self.page(table.first)?;
                if le32(index, HEADER + 4) == NO_PAGE {
                    put32(index, HEADER + 4, fresh);
                }
                put32(index, 0x0c, fresh);
                self.touch(table.first);
            }
            put32(self.page(0)?, 0x0c, next_unused + 1);
            table.last = fresh;
            table.candidate = next_unused;
            self.store_table(&table)?;
        }
        let target = table.last;
        self.bump_sequence(target)?;
        append(self.page(target)?, row);
        Ok(())
    }

    /// Data and index pages first, then the header that points at them.
    fn into_writes(mut self) -> Vec<(u64, Box<[u8; PAGE]>)> {
        let mut order: Vec<u32> = self.touched.iter().copied().filter(|&p| p != 0).collect();
        order.sort_unstable();
        if self.touched.contains(&0) {
            order.push(0);
        }
        order
            .into_iter()
            .map(|index| (u64::from(index) * PAGE as u64, self.pages.remove(&index).unwrap()))
            .collect()
    }
}

/// Every track's audio file.
pub(crate) fn track_files<F: PdbFile + ?Sized>(file: &F) -> io::Result<Vec<TrackFile>> {
    let rows = Db::open(file)?.rows(TRACKS)?;
    Ok(rows
        .iter()
        .filter(|row| row.len() >= 0x88)
        .filter_map(|row| {
            // The last of the 21 string offsets.
            let path = string(row.get(le16(row, 0x5e + 2 * 20) as usize..)?)?;
            Some(TrackFile { path, size: le32(row, 0x10) })
        })
        .collect())
}

/// A DeviceSQL string: short ASCII, long ASCII, or long little-endian UTF-16.
fn string(data: &[u8]) -> Option<String> {
    let kind = *data.first()?;
    if kind & 1 != 0 {
        let text = data.get(1..usize::from(kind >> 1))?;
        return String::from_utf8(text.to_vec()).ok();
    }
    let text = data.get(4..usize::from(le16(data.get(..4)?, 1)))?;
    if kind == 0x90 {
        let units: Vec<u16> = text.chunks_exact(2).map(|unit| le16(unit, 0)).collect();
        String::from_utf16(&units).ok()
    } else {
        String::from_utf8(text.to_vec()).ok()
    }
}

fn row_length(len: usize) -> usize {
    len.next_multiple_of(4)
}

fn index_size(offsets: usize) -> usize {
    offsets * 2 + offsets.div_ceil(16) * 4
}

fn fits(page: &[u8; PAGE], len: usize) -> bool {
    let counts = le24(page, 0x18);
    let offsets = (counts & 0x1fff) as usize;
    let rows = counts >> 13;
    let used = row_length(le16(page, 0x1e) as usize);
    rows < MAX_ROWS && HEADER + used + row_length(len) + index_size(offsets + 1) <= PAGE
}

fn append(page: &mut [u8; PAGE], row: &[u8]) {
    let counts = le24(page, 0x18);
    let offsets = (counts & 0x1fff) as usize;
    let rows = (counts >> 13) + 1;
    let start = row_length(le16(page, 0x1e) as usize);
    let len = row_length(row.len());
    page[HEADER + start..HEADER + start + row.len()].copy_from_slice(row);
    let base = PAGE - (offsets / 16) * GROUP;
    let bit = offsets % 16;
    put16(page, base - 6 - 2 * bit, start as u16);
    let flags = le16(page, base - 4) | (1 << bit);
    put16(page, base - 4, flags);
    // Each play is its own transaction: its row is the only one marked as
    // changed, +0x20 counts the marked rows and +0x22 is the last one's index.
    // rekordbox clears marks until that count reaches zero, so a page with more
    // marks than its count sends it past the start of the page.
    for group in 0..=offsets / 16 {
        put16(page, PAGE - group * GROUP - 2, 0);
    }
    put16(page, base - 2, 1 << bit);
    put16(page, 0x20, 1);
    put16(page, 0x22, offsets as u16);
    let offsets = offsets + 1;
    put24(page, 0x18, (offsets as u32 & 0x1fff) | (rows << 13));
    let used = start + len;
    put16(page, 0x1e, used as u16);
    put16(page, 0x1c, (PAGE - HEADER - used - index_size(offsets)) as u16);
}

fn text(data: &[u8]) -> Option<String> {
    let kind = *data.first()?;
    if kind & 1 == 1 {
        let len = usize::from(kind >> 1).checked_sub(1)?;
        return data.get(1..1 + len).map(|b| String::from_utf8_lossy(b).into_owned());
    }
    let len = usize::from(u16::from_le_bytes(data.get(1..3)?.try_into().ok()?));
    let body = data.get(4..len)?;
    match kind {
        0x40 => Some(String::from_utf8_lossy(body).into_owned()),
        0x90 => {
            let units: Vec<u16> = body
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            Some(String::from_utf16_lossy(&units))
        }
        _ => None,
    }
}

fn short_text(text: &str) -> Vec<u8> {
    let mut out = vec![(((text.len() + 1) << 1) | 1) as u8];
    out.extend_from_slice(text.as_bytes());
    out
}

fn history_number(name: &str) -> Option<u32> {
    name.strip_prefix("HISTORY ")?.trim().parse().ok()
}

/// Grow the file so both History tables' next pages lie inside it.
pub(crate) fn reserve<F: PdbFile + ?Sized>(file: &mut F) -> io::Result<bool> {
    let needed = {
        let mut db = Db::open(&*file)?;
        let playlists = db.table(HISTORY_PLAYLISTS)?;
        let entries = db.table(HISTORY_ENTRIES)?;
        u64::from(playlists.candidate.max(entries.candidate)) + 1
    };
    if needed > (1 << 16) {
        return Err(invalid("implausible export.pdb page number"));
    }
    if needed * PAGE as u64 <= file.len() {
        return Ok(false);
    }
    file.extend(needed * PAGE as u64)?;
    file.sync()?;
    Ok(true)
}

/// Whether the export's newest History is the one `session` wrote, untouched.
pub(crate) fn ends_with<F: PdbFile + ?Sized>(file: &F, session: &Session) -> io::Result<bool> {
    let Some((id, name)) = &session.playlist else {
        return Ok(false);
    };
    let mut db = Db::open(file)?;
    let playlists = db.rows(HISTORY_PLAYLISTS)?;
    let newest = playlists
        .iter()
        .filter(|row| row.len() > 4)
        .max_by_key(|row| text(&row[4..]).as_deref().and_then(history_number));
    if !newest.is_some_and(|row| le32(row, 0) == *id && text(&row[4..]).as_ref() == Some(name)) {
        return Ok(false);
    }
    let entries = db.rows(HISTORY_ENTRIES)?;
    let mine: Vec<_> =
        entries.iter().filter(|row| row.len() >= 12 && le32(row, 4) == *id).collect();
    Ok(mine.len() == session.entries as usize
        && mine.last().is_some_and(|row| le32(row, 0) == session.last))
}

/// Append plays to this run's History playlist, creating it on the first play.
/// Nothing is written unless every page fits; `session` changes only on success.
pub(crate) fn append_history<F: PdbFile + ?Sized>(
    file: &mut F,
    session: &mut Session,
    tracks: &[u32],
) -> io::Result<()> {
    if tracks.is_empty() {
        return Ok(());
    }
    let mut next = session.clone();
    let mut db = Db::open(&*file)?;
    for &track in tracks {
        if next.playlist.is_none() || next.entries >= MAX_ENTRIES {
            let rows = db.rows(HISTORY_PLAYLISTS)?;
            let id = db.free_playlist_id(&rows)?;
            let number = rows
                .iter()
                .filter_map(|row| text(row.get(4..)?).as_deref().and_then(history_number))
                .max()
                .unwrap_or(0)
                + 1;
            let name = format!("HISTORY {number:03}");
            let mut row = id.to_le_bytes().to_vec();
            row.extend(short_text(&name));
            db.insert(HISTORY_PLAYLISTS, &row)?;
            next.playlist = Some((id, name));
            next.entries = 0;
        }
        next.entries += 1;
        next.last = track;
        let playlist = next.playlist.as_ref().unwrap().0;
        let mut row = Vec::with_capacity(12);
        for word in [track, playlist, next.entries] {
            row.extend(word.to_le_bytes());
        }
        db.insert(HISTORY_ENTRIES, &row)?;
    }
    for (offset, page) in db.into_writes() {
        file.write_at(offset, &page[..])?;
    }
    file.sync()?;
    *session = next;
    Ok(())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

fn le16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn le24(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], 0])
}

fn le32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

fn put16(data: &mut [u8], at: usize, value: u16) {
    data[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put24(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 3].copy_from_slice(&value.to_le_bytes()[..3]);
}

fn put32(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) struct MemPdb(pub Vec<u8>);

    impl PdbFile for MemPdb {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            let at = offset as usize;
            buf.copy_from_slice(
                self.0
                    .get(at..at + buf.len())
                    .ok_or_else(|| invalid("read past end"))?,
            );
            Ok(())
        }
        fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
            let at = offset as usize;
            if self.0.len() < at + data.len() {
                return Err(invalid("write past end"));
            }
            self.0[at..at + data.len()].copy_from_slice(data);
            Ok(())
        }
        fn extend(&mut self, len: u64) -> io::Result<()> {
            self.0.resize(len as usize, 0);
            Ok(())
        }
        fn sync(&self) -> io::Result<()> {
            Ok(())
        }
    }

    fn index_page(index: u32, kind: u32, next: u32) -> [u8; PAGE] {
        let mut page = [0; PAGE];
        put32(&mut page, 4, index);
        put32(&mut page, 8, kind);
        put32(&mut page, 0x0c, next);
        put32(&mut page, 0x10, 1);
        page[0x1b] = 0x64;
        put32(&mut page, HEADER, index);
        put32(&mut page, HEADER + 4, NO_PAGE);
        page
    }

    /// The History tables of a fresh rekordbox export, as in the trace stick:
    /// index pages 1 and 2, empty candidates 3 and 4, five pages in the file.
    pub(crate) fn fresh_export() -> Vec<u8> {
        let mut data = vec![0; 5 * PAGE];
        put32(&mut data, 4, PAGE as u32);
        put32(&mut data, 8, 2);
        put32(&mut data, 0x0c, 5);
        put32(&mut data, 0x14, 20);
        for (slot, (kind, index, candidate)) in
            [(HISTORY_PLAYLISTS, 1, 3), (HISTORY_ENTRIES, 2, 4)].into_iter().enumerate()
        {
            let at = 0x1c + slot * 16;
            put32(&mut data, at, kind);
            put32(&mut data, at + 4, candidate);
            put32(&mut data, at + 8, index);
            put32(&mut data, at + 12, index);
            data[index as usize * PAGE..(index as usize + 1) * PAGE]
                .copy_from_slice(&index_page(index, kind, candidate));
        }
        data
    }

    /// An export with only a track table, holding these paths and sizes.
    pub(crate) fn track_export(tracks: &[(&str, u32)]) -> Vec<u8> {
        let mut data = vec![0; 3 * PAGE];
        put32(&mut data, 4, PAGE as u32);
        put32(&mut data, 8, 1);
        put32(&mut data, 0x1c + 4, 3);
        put32(&mut data, 0x1c + 8, 1);
        put32(&mut data, 0x1c + 12, 2);
        data[PAGE..2 * PAGE].copy_from_slice(&index_page(1, TRACKS, 2));
        let page = &mut data[2 * PAGE..];
        put32(page, 4, 2);
        put32(page, 0x18, (tracks.len() as u32) << 13 | tracks.len() as u32);
        page[0x1b] = DATA_FLAGS;
        let mut at = 0;
        for (slot, (path, size)) in tracks.iter().enumerate() {
            let row = &mut page[HEADER + at..];
            put32(row, 0x10, *size);
            put16(row, 0x5e + 40, 0x88);
            let text: Vec<u8> = path.encode_utf16().flat_map(u16::to_le_bytes).collect();
            row[0x88] = 0x90;
            put16(row, 0x89, text.len() as u16 + 4);
            row[0x8c..0x8c + text.len()].copy_from_slice(&text);
            put16(page, PAGE - 6 - 2 * slot, at as u16);
            page[PAGE - 4] |= 1 << slot;
            at += row_length(0x8c + text.len());
        }
        data
    }

    #[test]
    fn track_files_reads_every_kind_of_path() {
        let data = track_export(&[("/Contents/a – b.mp3", 7), ("/Contents/x.mp3", 9)]);
        let files = track_files(&MemPdb(data)).unwrap();
        assert_eq!(files[0], TrackFile { path: "/Contents/a – b.mp3".into(), size: 7 });
        assert_eq!(files[1], TrackFile { path: "/Contents/x.mp3".into(), size: 9 });
        assert_eq!(string(b"\x09abc").as_deref(), Some("abc"));
        assert_eq!(string(b"\x40\x07\x00\x00abc").as_deref(), Some("abc"));
        assert_eq!(string(b"\x90\xff\x00\x00ab"), None);
    }

    fn page(data: &[u8], index: usize) -> &[u8] {
        &data[index * PAGE..(index + 1) * PAGE]
    }

    fn entries(data: &[u8]) -> Vec<[u32; 3]> {
        let file = MemPdb(data.to_vec());
        let mut db = Db::open(&file).unwrap();
        db.rows(HISTORY_ENTRIES)
            .unwrap()
            .iter()
            .map(|row| [le32(row, 0), le32(row, 4), le32(row, 8)])
            .collect()
    }

    fn playlists(data: &[u8]) -> Vec<(u32, String)> {
        let file = MemPdb(data.to_vec());
        let mut db = Db::open(&file).unwrap();
        db.rows(HISTORY_PLAYLISTS)
            .unwrap()
            .iter()
            .map(|row| (le32(row, 0), text(&row[4..]).unwrap()))
            .collect()
    }

    #[test]
    fn first_play_matches_the_stock_players_pages() {
        let mut file = MemPdb(fresh_export());
        let mut session = Session::default();
        append_history(&mut file, &mut session, &[1]).unwrap();
        let data = &file.0;

        // Header: next unused 5 -> 7, sequence 20 -> 22, new candidates 5 and 6.
        assert_eq!(le32(data, 0x0c), 7);
        assert_eq!(le32(data, 0x14), 22);
        assert_eq!(&data[0x1c..0x3c], &[
            11, 0, 0, 0, 5, 0, 0, 0, 1, 0, 0, 0, 3, 0, 0, 0,
            12, 0, 0, 0, 6, 0, 0, 0, 2, 0, 0, 0, 4, 0, 0, 0,
        ]);
        // The index pages now name their first data page.
        assert_eq!(le32(page(data, 1), HEADER + 4), 3);
        assert_eq!(le32(page(data, 2), HEADER + 4), 4);

        // Byte layout captured from a stock CDJ-850 writing HISTORY 001.
        let playlist = page(data, 3);
        assert_eq!(
            &playlist[..0x28],
            &[
                0, 0, 0, 0, 3, 0, 0, 0, 11, 0, 0, 0, 5, 0, 0, 0, 20, 0, 0, 0, 0, 0, 0, 0,
                0x01, 0x20, 0x00, 0x24, 0xc2, 0x0f, 0x10, 0x00, 0x01, 0x00, 0, 0, 0, 0, 0, 0,
            ][..]
        );
        assert_eq!(&playlist[0x28..0x38], b"\x01\0\0\0\x19HISTORY 001");
        assert_eq!(&playlist[PAGE - 6..], &[0, 0, 1, 0, 1, 0]);
        let entry = page(data, 4);
        assert_eq!(&entry[0x18..0x24], &[0x01, 0x20, 0x00, 0x24, 0xc6, 0x0f, 0x0c, 0x00, 0x01, 0x00, 0, 0]);
        assert_eq!(le32(entry, 0x10), 21);
        assert_eq!(&entry[0x28..0x34], &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]);

        assert_eq!(session, Session { playlist: Some((1, "HISTORY 001".into())), entries: 1, last: 1 });
    }

    #[test]
    fn a_history_is_only_taken_up_again_when_it_is_the_newest_and_untouched() {
        let mut file = MemPdb(fresh_export());
        let mut session = Session::default();
        assert!(!ends_with(&file, &session).unwrap());
        append_history(&mut file, &mut session, &[7, 3]).unwrap();
        assert!(ends_with(&file, &session).unwrap());
        // Another drive of the same name with a History as long.
        let mut other = MemPdb(fresh_export());
        append_history(&mut other, &mut Session::default(), &[7, 4]).unwrap();
        assert!(!ends_with(&other, &session).unwrap());
        // A deck or rekordbox has added to it, or begun a newer one.
        append_history(&mut file, &mut session.clone(), &[9]).unwrap();
        assert!(!ends_with(&file, &session).unwrap());
        append_history(&mut file, &mut Session::default(), &[7, 3]).unwrap();
        assert!(!ends_with(&file, &session).unwrap());
    }

    #[test]
    fn later_plays_append_in_order_and_a_new_run_starts_a_new_playlist() {
        let mut file = MemPdb(fresh_export());
        let mut session = Session::default();
        append_history(&mut file, &mut session, &[7, 3]).unwrap();
        append_history(&mut file, &mut session, &[7]).unwrap();
        assert_eq!(entries(&file.0), vec![[7, 1, 1], [3, 1, 2], [7, 1, 3]]);

        // A second bridge run reuses the pages that still have room.
        let mut second = Session::default();
        append_history(&mut file, &mut second, &[9]).unwrap();
        assert_eq!(
            playlists(&file.0),
            vec![(1, "HISTORY 001".into()), (2, "HISTORY 002".into())]
        );
        assert_eq!(entries(&file.0)[3], [9, 2, 1]);
    }

    /// Rows marked as changed in the last transaction, and the page's count and
    /// index of them.
    fn transaction(page: &[u8]) -> (Vec<usize>, u16, u16) {
        let rows = (le24(page, 0x18) & 0x1fff) as usize;
        let marked = (0..rows)
            .filter(|row| le16(page, PAGE - (row / 16) * GROUP - 2) & (1 << (row % 16)) != 0)
            .collect();
        (marked, le16(page, 0x20), le16(page, 0x22))
    }

    #[test]
    fn only_the_last_play_is_marked_as_changed() {
        let mut file = MemPdb(fresh_export());
        let mut session = Session::default();
        // Across the boundaries of the 16-row groups, one play at a time.
        for play in 0..40 {
            append_history(&mut file, &mut session, &[play + 1]).unwrap();
            let last = play as usize;
            assert_eq!(transaction(page(&file.0, 4)), (vec![last], 1, last as u16));
        }
        // Several plays saved at once, and the second playlist's name.
        append_history(&mut file, &mut Session::default(), &[1, 2, 3]).unwrap();
        assert_eq!(transaction(page(&file.0, 4)), (vec![42], 1, 42));
        assert_eq!(transaction(page(&file.0, 3)), (vec![1], 1, 1));
    }

    #[test]
    fn a_page_with_wrong_or_cleared_marks_is_put_right_by_the_next_play() {
        let mut file = MemPdb(fresh_export());
        let mut session = Session::default();
        let tracks: Vec<u32> = (1..=20).collect();
        append_history(&mut file, &mut session, &tracks).unwrap();
        // As earlier bridge versions left it: every row marked, one counted.
        let at = 4 * PAGE;
        put16(&mut file.0, at + PAGE - 2, 0xffff);
        put16(&mut file.0, at + PAGE - GROUP - 2, 0x000f);
        append_history(&mut file, &mut session, &[21]).unwrap();
        assert_eq!(transaction(page(&file.0, 4)), (vec![20], 1, 20));
        // As rekordbox leaves a page whose marks it has cleared.
        put16(&mut file.0, at + PAGE - GROUP - 2, 0);
        put16(&mut file.0, at + 0x20, 0x1fff);
        put16(&mut file.0, at + 0x22, 0x1fff);
        append_history(&mut file, &mut session, &[22]).unwrap();
        assert_eq!(transaction(page(&file.0, 4)), (vec![21], 1, 21));
    }

    #[test]
    fn a_playlist_that_lost_its_name_keeps_its_id() {
        let mut file = MemPdb(fresh_export());
        append_history(&mut file, &mut Session::default(), &[1]).unwrap();
        append_history(&mut file, &mut Session::default(), &[2]).unwrap();
        // Drop the second playlist's name row; its entry stays.
        put16(&mut file.0, 3 * PAGE + PAGE - 4, 1);
        assert_eq!(playlists(&file.0), vec![(1, "HISTORY 001".into())]);
        let mut session = Session::default();
        append_history(&mut file, &mut session, &[3]).unwrap();
        assert_eq!(session.playlist.unwrap().0, 3);
        assert_eq!(entries(&file.0), vec![[1, 1, 1], [2, 2, 1], [3, 3, 1]]);
    }

    #[test]
    fn a_new_page_past_the_end_waits_for_reserve() {
        let mut data = fresh_export();
        data.resize(5 * PAGE, 0);
        let mut file = MemPdb(data);
        let mut session = Session::default();
        let tracks: Vec<u32> = (1..=256).collect();
        append_history(&mut file, &mut session, &tracks).unwrap();
        // Page 4 is full and the next candidate, page 6, lies past the end.
        let before = file.0.clone();
        let mut next = session.clone();
        let error = append_history(&mut file, &mut next, &[999]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::StorageFull);
        assert_eq!(file.0, before, "a failed append writes nothing");
        assert_eq!(next, session);
        assert!(reserve(&mut file).unwrap());
        assert_eq!(file.0.len(), 7 * PAGE);
        assert!(!reserve(&mut file).unwrap());
        append_history(&mut file, &mut next, &[999]).unwrap();
        assert_eq!(entries(&file.0).last(), Some(&[999, 1, 257]));
    }

    #[test]
    fn a_full_page_continues_on_the_candidate_page() {
        let mut data = fresh_export();
        data.resize(9 * PAGE, 0);
        let mut file = MemPdb(data);
        let mut session = Session::default();
        let tracks: Vec<u32> = (1..=300).collect();
        append_history(&mut file, &mut session, &tracks).unwrap();
        let rows = entries(&file.0);
        assert_eq!(rows.len(), 300);
        assert!(rows.iter().enumerate().all(|(i, row)| row == &[i as u32 + 1, 1, i as u32 + 1]));
        // 256 rows on page 4, the rest on candidate 6; page 4 links to it.
        assert_eq!(le32(page(&file.0, 4), 0x0c), 6);
        assert_eq!(le24(page(&file.0, 4), 0x18) >> 13, 256);
        assert_eq!(le32(page(&file.0, 2), HEADER + 4), 4);
    }

    #[test]
    fn a_playlist_stops_at_999_entries() {
        let mut data = fresh_export();
        data.resize(12 * PAGE, 0);
        let mut file = MemPdb(data);
        let mut session = Session::default();
        let tracks: Vec<u32> = (1..=1000).collect();
        append_history(&mut file, &mut session, &tracks).unwrap();
        assert_eq!(session.playlist, Some((2, "HISTORY 002".into())));
        assert_eq!(session.entries, 1);
        assert_eq!(entries(&file.0).last(), Some(&[1000, 2, 1]));
    }

    #[test]
    fn reads_long_names() {
        assert_eq!(text(b"\x40\x08\0\0ABCD").as_deref(), Some("ABCD"));
        assert_eq!(text(b"\x90\x08\0\0A\0B\0").as_deref(), Some("AB"));
        assert_eq!(history_number("HISTORY 012"), Some(12));
        assert_eq!(history_number("SET"), None);
    }
}

#[cfg(test)]
mod capture {
    use super::tests::MemPdb;
    use super::*;

    /// Set PDB_BEFORE and PDB_AFTER to an export.pdb before and after a stock
    /// CDJ-850 recorded its first play of track 1.
    #[test]
    #[ignore]
    fn matches_a_stock_capture() {
        let before = std::fs::read(std::env::var("PDB_BEFORE").unwrap()).unwrap();
        let after = std::fs::read(std::env::var("PDB_AFTER").unwrap()).unwrap();
        let mut file = MemPdb(before);
        append_history(&mut file, &mut Session::default(), &[1]).unwrap();
        for (index, (ours, stock)) in file.0.chunks(PAGE).zip(after.chunks(PAGE)).enumerate() {
            assert_eq!(ours, stock, "page {index}");
        }
        assert_eq!(file.0.len(), after.len());
    }
}
