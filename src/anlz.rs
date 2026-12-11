// SPDX-License-Identifier: GPL-2.0-or-later
//! Rewrite the memory-cue section of a rekordbox ANLZ file.
//!
//! The stock CDJ-850 writes saved memory cues and loops into `PCOB` type 0 of
//! the track's `ANLZ0000.DAT`. This module changes only that section: hot cues
//! (`PCOB` type 1) and every other section stay byte-for-byte.
//!
//! The deck reads a memory `PCOB` as a list linked in time order, not in
//! storage order: the header's `+0x14` names the earliest entry, and each
//! `PCPT` keeps the next and previous entries' indices at `+0x18`, `0xFFFF`
//! for none. A stock CDJ-850 also sets `+0x10` to 3 and writes every point and
//! loop with status 1 and divisor 150 (half-frames); see `synthesize`.

use std::io;

const PCPT_LEN: usize = 0x38;
const PCOB_HEADER: usize = 0x18;
const MAX_CUES: usize = 10;
const MEMORY_PCOB: u32 = 0;

pub(crate) fn rewrite_memory_cues(data: &[u8], cues: &[[u32; 7]]) -> io::Result<Vec<u8>> {
    if cues.len() > MAX_CUES {
        return Err(invalid("more than 10 memory cues requested"));
    }
    let (header_len, sections) = parse_sections(data)?;
    let mut memory_sections = 0;
    for (tag, section) in &sections {
        if *tag == *b"PCOB" {
            if section.len() < PCOB_HEADER {
                return Err(invalid("PCOB is shorter than its header"));
            }
            if section_type(section) == Some(MEMORY_PCOB) {
                memory_sections += 1;
            }
        }
    }
    if memory_sections > 1 {
        return Err(invalid("more than one memory PCOB"));
    }
    let mut records = Vec::with_capacity(cues.len());
    let mut existing = memory_records(&sections)?;
    if existing.len() > MAX_CUES {
        return Err(invalid("more than 10 memory cues in the ANLZ file"));
    }
    for cue in cues {
        let matched = existing
            .iter()
            .position(|record| record_matches(record, cue));
        match matched {
            Some(index) => records.push(existing.swap_remove(index)),
            None => records.push(synthesize(cue)),
        }
    }
    let head = link(&mut records, cues);

    let mut replaced = false;
    let mut body = Vec::new();
    body.extend_from_slice(&data[..header_len]);
    for (tag, section) in &sections {
        if *tag == *b"PCOB" && section_type(section) == Some(MEMORY_PCOB) {
            body.extend_from_slice(&build_pcob(section, &records, head)?);
            replaced = true;
        } else {
            body.extend_from_slice(section);
        }
    }
    if !replaced {
        body.extend_from_slice(&build_pcob(&empty_pcob(), &records, head)?);
    }
    let total = body.len() as u32;
    put_be32(&mut body, 8, total);
    Ok(body)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn parse_sections(data: &[u8]) -> io::Result<(usize, Vec<([u8; 4], &[u8])>)> {
    if data.len() < 28 || &data[..4] != b"PMAI" {
        return Err(invalid("not a PMAI file"));
    }
    let header_len = be32(data, 4) as usize;
    let total = be32(data, 8) as usize;
    // A stock CDJ-850 that removes a cue rewrites the sections and the PMAI
    // total but leaves the file its old size, so stale bytes can follow
    // `total`. The deck reads only up to `total`; so do we, and the rewrite
    // drops the stale tail.
    if header_len < 28 || header_len > total || total > data.len() {
        return Err(invalid("bad PMAI lengths"));
    }
    let data = &data[..total];
    let mut sections = Vec::new();
    let mut offset = header_len;
    while offset < total {
        if offset + 12 > total {
            return Err(invalid("truncated ANLZ section header"));
        }
        let tag: [u8; 4] = data[offset..offset + 4].try_into().unwrap();
        let length = be32(data, offset + 8) as usize;
        if length < 12 || offset + length > total {
            return Err(invalid("bad ANLZ section length"));
        }
        sections.push((tag, &data[offset..offset + length]));
        offset += length;
    }
    Ok((header_len, sections))
}

fn section_type(section: &[u8]) -> Option<u32> {
    (section.len() >= PCOB_HEADER && &section[..4] == b"PCOB").then(|| be32(section, 12))
}

fn memory_records(sections: &[([u8; 4], &[u8])]) -> io::Result<Vec<Vec<u8>>> {
    for (tag, section) in sections {
        if *tag == *b"PCOB" && section_type(section) == Some(MEMORY_PCOB) {
            let header = be32(section, 4) as usize;
            let count = be16(section, 18) as usize;
            if header < PCOB_HEADER
                || count > MAX_CUES
                || header + count * PCPT_LEN != section.len()
            {
                return Err(invalid("bad memory PCOB header"));
            }
            let mut records = Vec::with_capacity(count);
            let mut offset = header;
            for _ in 0..count {
                if offset + PCPT_LEN > section.len()
                    || &section[offset..offset + 4] != b"PCPT"
                    || be32(section, offset + 4) != 0x1c
                    || be32(section, offset + 8) != PCPT_LEN as u32
                {
                    return Err(invalid("bad memory PCPT"));
                }
                records.push(section[offset..offset + PCPT_LEN].to_vec());
                offset += PCPT_LEN;
            }
            return Ok(records);
        }
    }
    Ok(Vec::new())
}

fn record_matches(record: &[u8], cue: &[u32; 7]) -> bool {
    let typ = record[0x1c];
    let divisor = be16(record, 0x1e) as u64;
    if divisor == 0 {
        return false;
    }
    let frames = |units: u32| (u64::from(units) * 75 / divisor) as u32;
    let is_loop = cue[0] & 1 != 0;
    if is_loop != (typ == 2) {
        return false;
    }
    frames(be32(record, 0x20)) == cue[1] && (!is_loop || frames(be32(record, 0x24)) == cue[2])
}

/// A record as a stock CDJ-850 writes it from USB-A: status 1, divisor 150,
/// start and end in half-frames (end `2 * end + 1`, or 1 for a point), and the
/// start frame again at `+0x28`. `link` fills in `+0x18`.
fn synthesize(cue: &[u32; 7]) -> Vec<u8> {
    let is_loop = cue[0] & 1 != 0;
    let mut record = vec![0; PCPT_LEN];
    record[..4].copy_from_slice(b"PCPT");
    put_be32(&mut record, 4, 0x1c);
    put_be32(&mut record, 8, PCPT_LEN as u32);
    put_be32(&mut record, 0x10, 1);
    put_be32(&mut record, 0x18, 0xffff_ffff);
    record[0x1c] = if is_loop { 2 } else { 1 };
    put_be16(&mut record, 0x1e, 150);
    put_be32(&mut record, 0x20, cue[1].saturating_mul(2));
    let end = if is_loop { cue[2].saturating_mul(2) } else { 0 };
    put_be32(&mut record, 0x24, end.saturating_add(1));
    put_be32(&mut record, 0x28, cue[1]);
    put_be32(&mut record, 0x30, 0xffff_ffff);
    record
}

/// Chain the records in time order and return the earliest one's index.
fn link(records: &mut [Vec<u8>], cues: &[[u32; 7]]) -> u32 {
    let mut order: Vec<usize> = (0..records.len()).collect();
    order.sort_by_key(|&index| (cues[index][1], cues[index][0] & 1, index));
    let none = 0xffff_u32;
    for (rank, &index) in order.iter().enumerate() {
        let next = order.get(rank + 1).map_or(none, |&i| i as u32);
        let previous = rank.checked_sub(1).map_or(none, |r| order[r] as u32);
        put_be32(&mut records[index], 0x18, next << 16 | previous);
    }
    order.first().map_or(0xffff_ffff, |&index| index as u32)
}

fn empty_pcob() -> Vec<u8> {
    let mut section = vec![0; PCOB_HEADER];
    section[..4].copy_from_slice(b"PCOB");
    put_be32(&mut section, 4, PCOB_HEADER as u32);
    put_be32(&mut section, 8, PCOB_HEADER as u32);
    put_be32(&mut section, 12, MEMORY_PCOB);
    put_be16(&mut section, 18, 0);
    put_be32(&mut section, 20, 0xffff_ffff);
    section
}

fn build_pcob(original: &[u8], records: &[Vec<u8>], head: u32) -> io::Result<Vec<u8>> {
    let header = be32(original, 4) as usize;
    if header < PCOB_HEADER || header > original.len() {
        return Err(invalid("bad memory PCOB header"));
    }
    let mut section = original[..header].to_vec();
    put_be32(&mut section, 8, (header + records.len() * PCPT_LEN) as u32);
    if !records.is_empty() {
        put_be16(&mut section, 16, 3);
    }
    put_be16(&mut section, 18, records.len() as u16);
    put_be32(&mut section, 20, head);
    for record in records {
        section.extend_from_slice(record);
    }
    Ok(section)
}

fn be16(data: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes(data[offset..offset + 2].try_into().unwrap())
}

fn be32(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap())
}

fn put_be16(data: &mut [u8], offset: usize, value: u16) {
    data[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
}

fn put_be32(data: &mut [u8], offset: usize, value: u32) {
    data[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(ms: u32) -> Vec<u8> {
        pcpt(1, 1000, ms, 0xffff_ffff, 0, 0xffff_ffff)
    }

    fn pcpt(typ: u8, divisor: u16, time: u32, end: u32, num: u32, flag: u32) -> Vec<u8> {
        let mut record = vec![0; PCPT_LEN];
        record[..4].copy_from_slice(b"PCPT");
        put_be32(&mut record, 4, 0x1c);
        put_be32(&mut record, 8, PCPT_LEN as u32);
        put_be32(&mut record, 0x0c, num);
        record[0x1c] = typ;
        put_be16(&mut record, 0x1e, divisor);
        put_be32(&mut record, 0x20, time);
        put_be32(&mut record, 0x24, end);
        put_be32(&mut record, 0x18, flag);
        record
    }

    fn pcob(typ: u32, records: &[Vec<u8>]) -> Vec<u8> {
        let mut section = empty_pcob();
        put_be32(&mut section, 12, typ);
        put_be32(
            &mut section,
            8,
            (PCOB_HEADER + records.len() * PCPT_LEN) as u32,
        );
        put_be16(&mut section, 18, records.len() as u16);
        for record in records {
            section.extend_from_slice(record);
        }
        section
    }

    fn pqt() -> Vec<u8> {
        let mut section = vec![0; 20];
        section[..4].copy_from_slice(b"PQTZ");
        put_be32(&mut section, 4, 12);
        put_be32(&mut section, 8, 20);
        section
    }

    fn from_sections(sections: &[Vec<u8>]) -> Vec<u8> {
        let total = 28 + sections.iter().map(Vec::len).sum::<usize>();
        let mut out = vec![0; 28];
        out[..4].copy_from_slice(b"PMAI");
        put_be32(&mut out, 4, 28);
        put_be32(&mut out, 8, total as u32);
        for section in sections {
            out.extend_from_slice(section);
        }
        out
    }

    fn anlz(memory: &[Vec<u8>], hot: &[Vec<u8>]) -> Vec<u8> {
        from_sections(&[pqt(), pcob(1, hot), pcob(0, memory)])
    }

    fn memory_section_offset(data: &[u8]) -> usize {
        let (_, sections) = parse_sections(data).unwrap();
        let (_, section) = sections
            .iter()
            .find(|(tag, section)| *tag == *b"PCOB" && section_type(section) == Some(MEMORY_PCOB))
            .unwrap();
        section.as_ptr() as usize - data.as_ptr() as usize
    }

    fn parse(data: &[u8]) -> Vec<(u32, Vec<Vec<u8>>)> {
        let (_, sections) = parse_sections(data).unwrap();
        sections
            .into_iter()
            .filter(|(tag, section)| *tag == *b"PCOB" && section_type(section).is_some())
            .map(|(_, section)| {
                let count = be16(section, 18) as usize;
                let offset = be32(section, 4) as usize;
                let records = (0..count)
                    .map(|i| section[offset + i * PCPT_LEN..offset + (i + 1) * PCPT_LEN].to_vec())
                    .collect();
                (be32(section, 12), records)
            })
            .collect()
    }

    #[test]
    fn rewrites_memory_pcob_and_keeps_hot_cues() {
        let hot = vec![pcpt(1, 1000, 15_000, 0xffff_ffff, 1, 0xffff_ffff)];
        let original = anlz(&[point(22_500)], &hot);
        let out = rewrite_memory_cues(
            &original,
            &[[0, 1687, 0, 0, 0, 0, 0], [1, 2250, 2340, 0, 0, 0, 0]],
        )
        .unwrap();
        let pcobs = parse(&out);
        assert_eq!(pcobs[0].0, 1);
        assert_eq!(pcobs[0].1, hot);
        assert_eq!(pcobs[1].0, 0);
        assert_eq!(pcobs[1].1.len(), 2);
        // The matched record is kept except for its links.
        let (kept, before) = (&pcobs[1].1[0], &parse(&original)[1].1[0]);
        assert_eq!(kept[..0x18], before[..0x18]);
        assert_eq!(kept[0x1c..], before[0x1c..]);
        assert_eq!(be32(kept, 0x18), 0x0001_ffff);
        let loop_cue = &pcobs[1].1[1];
        assert_eq!(loop_cue[0x1c], 2);
        assert_eq!(be16(loop_cue, 0x1e), 150);
        assert_eq!(be32(loop_cue, 0x20), 4500);
        assert_eq!(be32(loop_cue, 0x24), 4681);
        assert_eq!(be32(loop_cue, 0x28), 2250);
        assert_eq!(be32(&out, 8) as usize, out.len());
    }

    fn words(hex: &str) -> Vec<u8> {
        hex.split_whitespace()
            .flat_map(|word| u32::from_str_radix(word, 16).unwrap().to_be_bytes())
            .collect()
    }

    /// A point, a loop and a later point, as a stock CDJ-850 saved them from
    /// USB-A in QEMU, newest first. The stock deck loads all three back.
    #[test]
    fn new_cues_match_a_stock_usb_a_save() {
        let stock = [
            "50435054 0000001c 00000038 00000000 00000001 00000000 ffff0001 01000096 \
             000012c6 00000001 00000963 00000000 ffffffff 00000000",
            "50435054 0000001c 00000038 00000000 00000001 00000000 00000002 02000096 \
             00000d58 00000e71 000006ac 00000000 ffffffff 00000000",
            "50435054 0000001c 00000038 00000000 00000001 00000000 0001ffff 01000096 \
             00000a30 00000001 00000518 00000000 ffffffff 00000000",
        ]
        .map(words);
        let cues = [
            [0, 2403, 0, 0, 0, 0, 0],
            [1, 1708, 1848, 0, 0, 0, 0],
            [0, 1304, 0, 0, 0, 0, 0],
        ];
        let out = rewrite_memory_cues(&anlz(&[], &[]), &cues).unwrap();
        let section = &out[memory_section_offset(&out)..];
        assert_eq!(
            section[..PCOB_HEADER],
            words("50434f42 00000018 000000c0 00000000 00030003 00000002")[..]
        );
        assert_eq!(parse(&out)[1].1, stock);
    }

    #[test]
    fn deleting_all_cues_leaves_an_empty_memory_pcob() {
        let hot = vec![pcpt(1, 1000, 15_000, 0xffff_ffff, 1, 0xffff_ffff)];
        let original = anlz(&[point(22_500)], &hot);
        let out = rewrite_memory_cues(&original, &[]).unwrap();
        let pcobs = parse(&out);
        assert_eq!(pcobs[0].1, hot);
        assert_eq!(pcobs[1].1.len(), 0);
        let section = &out[memory_section_offset(&out)..];
        assert_eq!(be32(section, 20), 0xffff_ffff);
    }

    #[test]
    fn appends_a_memory_pcob_when_the_file_has_none() {
        let hot = vec![pcpt(1, 1000, 15_000, 0xffff_ffff, 1, 0xffff_ffff)];
        let original = anlz(&[], &hot);
        let out = rewrite_memory_cues(&original, &[[0, 100, 0, 0, 0, 0, 0]]).unwrap();
        let pcobs = parse(&out);
        assert_eq!(pcobs[1].1.len(), 1);
        assert_eq!(pcobs[1].1[0][0x1c], 1);
        assert_eq!(be32(&out, 8) as usize, out.len());
    }

    #[test]
    fn a_loop_replaces_the_point_at_the_same_start() {
        let original = anlz(&[point(22_500)], &[]);
        let out = rewrite_memory_cues(&original, &[[1, 1687, 1750, 0, 0, 0, 0]]).unwrap();
        let pcobs = parse(&out);
        let memory = pcobs.iter().find(|(kind, _)| *kind == 0).unwrap();
        assert_eq!(memory.1.len(), 1);
        assert_eq!(memory.1[0][0x1c], 2);
    }

    #[test]
    fn malformed_input_is_rejected() {
        assert!(rewrite_memory_cues(&[0; 12], &[]).is_err());
        let mut truncated = anlz(&[point(22_500)], &[]);
        truncated.truncate(40);
        assert!(rewrite_memory_cues(&truncated, &[]).is_err());
    }

    #[test]
    fn stale_bytes_after_the_pmai_total_are_dropped() {
        // As a stock CDJ-850 leaves a file after removing a memory cue: the
        // PMAI total covers two points, a stale third record follows.
        let mut original = anlz(&[point(22_500), point(30_000)], &[]);
        let valid = original.len();
        original.extend_from_slice(&point(30_000));
        let out = rewrite_memory_cues(&original, &[[0, 1687, 0, 0, 0, 0, 0]]).unwrap();
        assert_eq!(be32(&out, 8) as usize, out.len());
        let memory = parse(&out).into_iter().find(|(kind, _)| *kind == 0).unwrap();
        assert_eq!(memory.1.len(), 1);
        let kept = rewrite_memory_cues(&original, &[]).unwrap();
        assert!(kept.len() < valid);
    }

    #[test]
    fn more_than_ten_memory_cues_are_rejected() {
        let records: Vec<_> = (0..11).map(|i| point(1000 + i * 100)).collect();
        let original = anlz(&records, &[]);
        assert!(rewrite_memory_cues(&original, &[]).is_err());
        let too_many = vec![[0, 1, 0, 0, 0, 0, 0]; 11];
        assert!(rewrite_memory_cues(&anlz(&[], &[]), &too_many).is_err());
    }

    #[test]
    fn point_times_round_trip_exactly() {
        for frame in [0, 1, 2, 4, 13, 74, 75, 100, 1687, 10_000] {
            let record = synthesize(&[0, frame, 0, 0, 0, 0, 0]);
            let divisor = be16(&record, 0x1e) as u64;
            let frames = u64::from(be32(&record, 0x20)) * 75 / divisor;
            assert_eq!(frames as u32, frame, "frame {frame}");
        }
    }

    #[test]
    fn a_bad_pcpt_length_is_rejected() {
        let mut data = anlz(&[point(1000)], &[]);
        let offset = memory_section_offset(&data) + PCOB_HEADER;
        put_be32(&mut data, offset + 8, 0x40);
        assert!(rewrite_memory_cues(&data, &[]).is_err());
    }

    #[test]
    fn a_short_pcob_is_rejected() {
        let mut short = vec![0; 12];
        short[..4].copy_from_slice(b"PCOB");
        put_be32(&mut short, 4, 12);
        put_be32(&mut short, 8, 12);
        let data = from_sections(&[pqt(), pcob(0, &[point(1000)]), short]);
        assert!(rewrite_memory_cues(&data, &[]).is_err());
    }

    #[test]
    fn two_memory_pcobs_are_rejected() {
        let data = from_sections(&[pqt(), pcob(0, &[point(1000)]), pcob(0, &[])]);
        assert!(rewrite_memory_cues(&data, &[]).is_err());
    }
}
