// SPDX-License-Identifier: GPL-2.0-or-later
//! Rewrite an existing file on a FAT16 or FAT32 volume.
//!
//! The bridge uses this only for image exports: it rewrites a track's ANLZ file
//! and writes `export.pdb` pages in place, keeps every other file untouched, and
//! refuses FAT12. Paths match 8.3 or VFAT long names.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

const SECTOR: u64 = 512;
const MAX_CUES: u32 = 10;
const FIRST_CLUSTER: u32 = 2;

pub(crate) trait BlockDevice {
    fn len(&self) -> u64;
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()>;
    fn sync(&self) -> io::Result<()>;
}

pub(crate) struct FileDevice {
    file: File,
    base: u64,
    len: u64,
}

impl FileDevice {
    pub(crate) fn new(file: File, base: u64, len: u64) -> io::Result<Self> {
        base.checked_add(len)
            .ok_or_else(|| invalid("image offset overflows"))?;
        Ok(Self { file, base, len })
    }
}

impl BlockDevice for FileDevice {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if offset
            .checked_add(buf.len() as u64)
            .map_or(true, |end| end > self.len)
        {
            return Err(invalid("read outside the FAT volume"));
        }
        self.file.read_exact_at(buf, self.base + offset)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        if offset
            .checked_add(buf.len() as u64)
            .map_or(true, |end| end > self.len)
        {
            return Err(invalid("write outside the FAT volume"));
        }
        self.file.write_all_at(buf, self.base + offset)
    }

    fn sync(&self) -> io::Result<()> {
        self.file.sync_all()
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    offset: u64,
    first: u32,
    size: u32,
    dir: bool,
}

/// An open file whose clusters are written in place.
pub(crate) struct FatFile {
    entry: Entry,
    chain: Vec<u32>,
}

impl FatFile {
    pub(crate) fn len(&self) -> u64 {
        u64::from(self.entry.size)
    }
}

#[derive(Clone, Copy)]
enum Dir {
    Root,
    Cluster(u32),
}

pub(crate) struct Volume<D: BlockDevice> {
    dev: D,
    fat32: bool,
    cluster_size: u64,
    cluster_count: u32,
    entry_size: u64,
    fat_start: u64,
    fat_size: u32,
    num_fats: u32,
    root_start: u64,
    root_entries: u32,
    root_cluster: u32,
    data_start: u64,
    fsinfo_sector: u16,
}

impl<D: BlockDevice> Volume<D> {
    #[cfg(test)]
    pub(crate) fn into_device(self) -> D {
        self.dev
    }

    pub(crate) fn new(dev: D) -> io::Result<Self> {
        let mut boot = [0; SECTOR as usize];
        dev.read_at(0, &mut boot)?;
        if boot[510..] != [0x55, 0xaa] || le16(&boot, 11) as u64 != SECTOR {
            return Err(invalid("expected a 512-byte-sector FAT volume"));
        }
        let spc = boot[13] as u64;
        let reserved = le16(&boot, 14) as u64;
        let num_fats = boot[16] as u64;
        let root_entries = le16(&boot, 17) as u64;
        let total16 = le16(&boot, 19) as u64;
        let total32 = le32(&boot, 32) as u64;
        let total = if total16 != 0 { total16 } else { total32 };
        let fat16 = le16(&boot, 22) as u64;
        let fat32 = le32(&boot, 36) as u64;
        let fat_size = if fat16 != 0 { fat16 } else { fat32 };
        let fat32_layout = root_entries == 0;
        if spc == 0 || !spc.is_power_of_two() || num_fats == 0 || fat_size == 0 || total == 0 {
            return Err(invalid("bad FAT boot sector"));
        }
        let root_sectors = (root_entries * 32).div_ceil(SECTOR);
        let root_start_sector = reserved + num_fats * fat_size;
        let data_start_sector = root_start_sector + root_sectors;
        if data_start_sector >= total {
            return Err(invalid("FAT data starts past the volume"));
        }
        let cluster_count = ((total - data_start_sector) / spc) as u32;
        if cluster_count == 0 || (!fat32_layout && cluster_count < 4085) {
            return Err(invalid("FAT12 or empty volume is not supported"));
        }
        if total * SECTOR > dev.len() {
            return Err(invalid("FAT volume is larger than the image"));
        }
        let entry_size = if fat32_layout { 4 } else { 2 };
        if fat_size * SECTOR / entry_size < u64::from(cluster_count) + 2 {
            return Err(invalid("FAT is too small for the volume"));
        }
        let root_cluster = le32(&boot, 44);
        if fat32_layout && (root_cluster < FIRST_CLUSTER || root_cluster > cluster_count + 1) {
            return Err(invalid("bad FAT32 root cluster"));
        }
        Ok(Self {
            dev,
            fat32: fat32_layout,
            cluster_size: spc * SECTOR,
            cluster_count,
            entry_size,
            fat_start: reserved * SECTOR,
            fat_size: fat_size as u32,
            num_fats: num_fats as u32,
            root_start: root_start_sector * SECTOR,
            root_entries: root_entries as u32,
            root_cluster,
            data_start: data_start_sector * SECTOR,
            fsinfo_sector: le16(&boot, 48),
        })
    }

    pub(crate) fn read_file(&self, path: &str) -> io::Result<Vec<u8>> {
        let entry = self.find(path)?;
        if entry.dir {
            return Err(invalid("not a file"));
        }
        if u64::from(entry.size) > self.dev.len() {
            return Err(invalid("file size is larger than the volume"));
        }
        let chain = self.chain(entry.first)?;
        let mut data = Vec::with_capacity(entry.size as usize);
        for cluster in chain {
            let take = (entry.size as usize - data.len()).min(self.cluster_size as usize);
            if take == 0 {
                break;
            }
            let mut buf = vec![0; take];
            self.dev.read_at(self.cluster_offset(cluster), &mut buf)?;
            data.extend_from_slice(&buf);
        }
        if data.len() != entry.size as usize {
            return Err(invalid("file chain is shorter than its size"));
        }
        Ok(data)
    }

    pub(crate) fn write_file(&self, path: &str, data: &[u8]) -> io::Result<()> {
        if !is_anlz(path) {
            return Err(invalid("refusing to rewrite a non-ANLZ file"));
        }
        let entry = self.find(path)?;
        if entry.dir {
            return Err(invalid("not a file"));
        }
        let old_chain = self.chain(entry.first)?;
        let need = data.len().div_ceil(self.cluster_size as usize);
        if need > MAX_CUES as usize * 16 {
            return Err(invalid("refusing an implausibly large ANLZ rewrite"));
        }
        if need == 0 {
            let freed = old_chain.len() as u32;
            self.set_entry(entry, 0, 0)?;
            for cluster in old_chain {
                self.set_fat(cluster, 0)?;
            }
            self.update_fsinfo(0, freed, None)?;
            self.dev.sync()?;
            return Ok(());
        }

        let mut allocated = Vec::new();
        let mut freed = Vec::new();
        if old_chain.len() < need {
            allocated = self.allocate(need - old_chain.len())?;
            if old_chain.is_empty() {
                self.set_entry(entry, allocated[0], data.len() as u32)?;
            } else {
                self.set_fat(*old_chain.last().unwrap(), allocated[0])?;
            }
            for (i, cluster) in allocated.iter().enumerate() {
                let next = allocated.get(i + 1).copied().unwrap_or_else(|| self.eoc());
                self.set_fat(*cluster, next)?;
            }
            let mut chain = old_chain;
            chain.extend_from_slice(&allocated);
            self.write_data(&chain, data)?;
            self.set_entry(entry, chain[0], data.len() as u32)?;
        } else {
            let keep = &old_chain[..need];
            let extra = &old_chain[need..];
            self.set_entry(entry, keep[0], data.len() as u32)?;
            self.set_fat(*keep.last().unwrap(), self.eoc())?;
            for cluster in extra {
                self.set_fat(*cluster, 0)?;
                freed.push(*cluster);
            }
            self.write_data(keep, data)?;
        }
        self.update_fsinfo(
            allocated.len() as u32,
            freed.len() as u32,
            allocated.first().copied(),
        )?;
        self.dev.sync()
    }

    fn find(&self, path: &str) -> io::Result<Entry> {
        let parts = normalize(path)?;
        let mut dir = if self.fat32 {
            Dir::Cluster(self.root_cluster)
        } else {
            Dir::Root
        };
        for (index, part) in parts.iter().enumerate() {
            let entry = self.find_in(dir, part)?;
            if index + 1 == parts.len() {
                return Ok(entry);
            }
            if !entry.dir || entry.first < FIRST_CLUSTER {
                return Err(invalid("path component is not a directory"));
            }
            dir = Dir::Cluster(entry.first);
        }
        Err(invalid("empty path"))
    }

    fn find_in(&self, dir: Dir, part: &str) -> io::Result<Entry> {
        let short = short_name(part).ok();
        match dir {
            Dir::Root => self
                .scan(self.root_start, self.root_entries as usize, short, part)?
                .ok_or_else(|| invalid("file not found")),
            Dir::Cluster(first) => {
                for cluster in self.chain(first)? {
                    let count = self.cluster_size as usize / 32;
                    if let Some(entry) =
                        self.scan(self.cluster_offset(cluster), count, short, part)?
                    {
                        return Ok(entry);
                    }
                }
                Err(invalid("file not found"))
            }
        }
    }

    /// Match an entry by its 8.3 name or by its VFAT long name.
    fn scan(
        &self,
        start: u64,
        count: usize,
        short: Option<[u8; 11]>,
        long: &str,
    ) -> io::Result<Option<Entry>> {
        let mut lfn: Vec<u16> = Vec::new();
        for index in 0..count {
            let offset = start + index as u64 * 32;
            let mut raw = [0; 32];
            self.dev.read_at(offset, &mut raw)?;
            if raw[0] == 0 {
                break;
            }
            if raw[0] == 0xe5 {
                lfn.clear();
                continue;
            }
            if raw[11] == 0x0f {
                if raw[0] & 0x40 != 0 {
                    lfn.clear();
                }
                let mut piece = Vec::with_capacity(13);
                for at in [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30] {
                    piece.push(le16(&raw, at));
                }
                piece.extend_from_slice(&lfn);
                lfn = piece;
                continue;
            }
            let long_name = lfn
                .iter()
                .copied()
                .take_while(|&unit| unit != 0 && unit != 0xffff)
                .collect::<Vec<_>>();
            lfn.clear();
            if raw[11] & 0x08 != 0 || raw[0] == b'.' {
                continue;
            }
            let long_match = !long_name.is_empty()
                && String::from_utf16_lossy(&long_name).eq_ignore_ascii_case(long);
            if long_match || short.is_some_and(|name| raw[..11].eq_ignore_ascii_case(&name)) {
                let first = if self.fat32 {
                    u32::from(le16(&raw, 26)) | (u32::from(le16(&raw, 20)) << 16)
                } else {
                    u32::from(le16(&raw, 26))
                };
                return Ok(Some(Entry {
                    offset,
                    first,
                    size: le32(&raw, 28),
                    dir: raw[11] & 0x10 != 0,
                }));
            }
        }
        Ok(None)
    }

    /// Open the rekordbox database for in-place page writes.
    pub(crate) fn open_pdb(&self, path: &str) -> io::Result<FatFile> {
        if !is_pdb(path) {
            return Err(invalid("refusing to write a file other than export.pdb"));
        }
        let entry = self.find(path)?;
        if entry.dir {
            return Err(invalid("not a file"));
        }
        let chain = self.chain(entry.first)?;
        if (chain.len() as u64) * self.cluster_size < u64::from(entry.size) {
            return Err(invalid("file chain is shorter than its size"));
        }
        Ok(FatFile { entry, chain })
    }

    fn file_span(&self, file: &FatFile, offset: u64, len: usize) -> io::Result<Vec<(u64, usize)>> {
        let end = offset
            .checked_add(len as u64)
            .filter(|&end| end <= u64::from(file.entry.size))
            .ok_or_else(|| invalid("access outside the file"))?;
        let mut spans = Vec::new();
        let mut at = offset;
        while at < end {
            let cluster = file.chain[(at / self.cluster_size) as usize];
            let within = at % self.cluster_size;
            let take = (self.cluster_size - within).min(end - at);
            spans.push((self.cluster_offset(cluster) + within, take as usize));
            at += take;
        }
        Ok(spans)
    }

    pub(crate) fn read_file_at(&self, file: &FatFile, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        for (at, take) in self.file_span(file, offset, buf.len())? {
            self.dev.read_at(at, &mut buf[done..done + take])?;
            done += take;
        }
        Ok(())
    }

    /// Write inside the file's current size, in its existing clusters.
    pub(crate) fn write_file_at(&self, file: &FatFile, offset: u64, data: &[u8]) -> io::Result<()> {
        let mut done = 0;
        for (at, take) in self.file_span(file, offset, data.len())? {
            self.dev.write_at(at, &data[done..done + take])?;
            done += take;
        }
        Ok(())
    }

    /// Grow the file with zeroed clusters. Existing clusters never move.
    pub(crate) fn extend_file(&self, file: &mut FatFile, len: u64) -> io::Result<()> {
        let size = u64::from(file.entry.size);
        if len <= size {
            return Ok(());
        }
        let len32 = u32::try_from(len).map_err(|_| invalid("file too large"))?;
        let need = len.div_ceil(self.cluster_size) as usize;
        let allocated = self.allocate(need.saturating_sub(file.chain.len()))?;
        let zero = vec![0; self.cluster_size as usize];
        for cluster in &allocated {
            self.dev.write_at(self.cluster_offset(*cluster), &zero)?;
        }
        for (i, cluster) in allocated.iter().enumerate() {
            let next = allocated.get(i + 1).copied().unwrap_or_else(|| self.eoc());
            self.set_fat(*cluster, next)?;
        }
        // Zero the slack between the old end and the old last cluster's end.
        let slack_end = (file.chain.len() as u64 * self.cluster_size).min(len);
        if slack_end > size {
            let cluster = file.chain[(size / self.cluster_size) as usize];
            let within = size % self.cluster_size;
            self.dev.write_at(
                self.cluster_offset(cluster) + within,
                &zero[..(slack_end - size) as usize],
            )?;
        }
        if let (Some(&last), Some(&first)) = (file.chain.last(), allocated.first()) {
            self.set_fat(last, first)?;
        }
        file.chain.extend_from_slice(&allocated);
        self.set_entry(file.entry, file.chain[0], len32)?;
        file.entry.size = len32;
        file.entry.first = file.chain[0];
        self.update_fsinfo(allocated.len() as u32, 0, allocated.first().copied())?;
        Ok(())
    }

    pub(crate) fn sync(&self) -> io::Result<()> {
        self.dev.sync()
    }

    fn chain(&self, first: u32) -> io::Result<Vec<u32>> {
        if first == 0 {
            return Ok(Vec::new());
        }
        let mut chain = Vec::new();
        let mut cluster = first;
        loop {
            if cluster < FIRST_CLUSTER || cluster > self.cluster_count + 1 {
                return Err(invalid("cluster outside the volume"));
            }
            chain.push(cluster);
            if chain.len() > self.cluster_count as usize + 2 {
                return Err(invalid("FAT chain loop"));
            }
            let next = self.fat_entry(cluster)?;
            if self.is_eoc(next) {
                break;
            }
            if next < FIRST_CLUSTER || next > self.cluster_count + 1 {
                return Err(invalid("broken FAT chain"));
            }
            cluster = next;
        }
        Ok(chain)
    }

    fn read_fat_entry(&self, cluster: u32) -> io::Result<u32> {
        let offset = self.fat_start + u64::from(cluster) * self.entry_size;
        let mut raw = [0; 4];
        self.dev
            .read_at(offset, &mut raw[..self.entry_size as usize])?;
        Ok(if self.fat32 {
            le32(&raw, 0) & 0x0fff_ffff
        } else {
            u32::from(le16(&raw, 0))
        })
    }

    fn fat_entry(&self, cluster: u32) -> io::Result<u32> {
        self.read_fat_entry(cluster)
    }

    fn set_fat(&self, cluster: u32, value: u32) -> io::Result<()> {
        for copy in 0..self.num_fats {
            let offset = self.fat_start
                + u64::from(copy) * u64::from(self.fat_size) * SECTOR
                + u64::from(cluster) * self.entry_size;
            let mut raw = [0; 4];
            if self.fat32 {
                raw[..4].copy_from_slice(&(value & 0x0fff_ffff).to_le_bytes());
            } else {
                raw[..2].copy_from_slice(&(value as u16).to_le_bytes());
            }
            self.dev
                .write_at(offset, &raw[..self.entry_size as usize])?;
        }
        Ok(())
    }

    fn allocate(&self, count: usize) -> io::Result<Vec<u32>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut free = Vec::with_capacity(count);
        for cluster in FIRST_CLUSTER..=self.cluster_count + 1 {
            if self.read_fat_entry(cluster)? == 0 {
                free.push(cluster);
                if free.len() == count {
                    return Ok(free);
                }
            }
        }
        Err(invalid("not enough free clusters"))
    }

    fn write_data(&self, chain: &[u32], data: &[u8]) -> io::Result<()> {
        let mut offset = 0;
        for cluster in chain {
            if offset == data.len() {
                break;
            }
            let take = (data.len() - offset).min(self.cluster_size as usize);
            self.dev
                .write_at(self.cluster_offset(*cluster), &data[offset..offset + take])?;
            offset += take;
        }
        Ok(())
    }

    fn set_entry(&self, entry: Entry, first: u32, size: u32) -> io::Result<()> {
        let mut raw = [0; 32];
        self.dev.read_at(entry.offset, &mut raw)?;
        raw[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        let high = if self.fat32 { (first >> 16) as u16 } else { 0 };
        raw[20..22].copy_from_slice(&high.to_le_bytes());
        raw[28..32].copy_from_slice(&size.to_le_bytes());
        self.dev.write_at(entry.offset, &raw)
    }

    fn update_fsinfo(&self, allocated: u32, freed: u32, next: Option<u32>) -> io::Result<()> {
        if !self.fat32 || self.fsinfo_sector == 0 || self.fsinfo_sector == 0xffff {
            return Ok(());
        }
        let offset = u64::from(self.fsinfo_sector) * SECTOR;
        let mut raw = [0; SECTOR as usize];
        self.dev.read_at(offset, &mut raw)?;
        if le32(&raw, 0) != 0x4161_5252 || le32(&raw, 484) != 0x6141_7272 {
            return Ok(());
        }
        let free = le32(&raw, 488);
        if free != 0xffff_ffff {
            let value = free.wrapping_sub(allocated).wrapping_add(freed);
            raw[488..492].copy_from_slice(&value.to_le_bytes());
        }
        if let Some(cluster) = next {
            raw[492..496].copy_from_slice(&cluster.to_le_bytes());
        }
        self.dev.write_at(offset, &raw)
    }

    fn cluster_offset(&self, cluster: u32) -> u64 {
        self.data_start + (u64::from(cluster) - 2) * self.cluster_size
    }

    fn eoc(&self) -> u32 {
        if self.fat32 {
            0x0fff_ffff
        } else {
            0xffff
        }
    }

    fn is_eoc(&self, value: u32) -> bool {
        if self.fat32 {
            value >= 0x0fff_fff8
        } else {
            value >= 0xfff8
        }
    }
}

fn normalize(path: &str) -> io::Result<Vec<String>> {
    let path = path.strip_prefix("C:").unwrap_or(path);
    let path = path.trim_start_matches('/');
    if path.is_empty() || path.contains('\\') {
        return Err(invalid("empty or unsupported ANLZ path"));
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(invalid("unsafe ANLZ path"));
        }
        parts.push(part.to_owned());
    }
    Ok(parts)
}

pub(crate) fn relative_path(path: &str) -> io::Result<String> {
    if !is_anlz(path) {
        return Err(invalid("refusing to rewrite a non-ANLZ file"));
    }
    let mut parts = normalize(path)?;
    if parts
        .first()
        .is_some_and(|part| part.eq_ignore_ascii_case(".PIONEER"))
    {
        parts[0] = "PIONEER".to_owned();
    }
    Ok(parts.join("/"))
}

fn is_anlz(path: &str) -> bool {
    let name = path
        .strip_prefix("C:")
        .unwrap_or(path)
        .trim_start_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    name.starts_with("ANLZ") && name.ends_with(".DAT")
}

fn is_pdb(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("export.pdb"))
}

fn short_name(part: &str) -> io::Result<[u8; 11]> {
    let part = part.strip_prefix('.').unwrap_or(part);
    let (base, ext) = part.split_once('.').unwrap_or((part, ""));
    if base.is_empty() || base.len() > 8 || ext.len() > 3 {
        return Err(invalid("ANLZ path is not 8.3"));
    }
    let mut name = [b' '; 11];
    for (i, byte) in base.bytes().enumerate() {
        name[i] = byte.to_ascii_uppercase();
    }
    for (i, byte) in ext.bytes().enumerate() {
        name[8 + i] = byte.to_ascii_uppercase();
    }
    Ok(name)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn le16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(data[offset..offset + 2].try_into().unwrap())
}

fn le32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    struct MemDevice {
        data: Mutex<Vec<u8>>,
    }

    impl MemDevice {
        fn new(data: Vec<u8>) -> Self {
            Self {
                data: Mutex::new(data),
            }
        }

        fn snapshot(&self) -> Vec<u8> {
            self.data.lock().unwrap().clone()
        }
    }

    impl BlockDevice for MemDevice {
        fn len(&self) -> u64 {
            self.data.lock().unwrap().len() as u64
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            let data = self.data.lock().unwrap();
            let end = offset as usize + buf.len();
            if end > data.len() {
                return Err(invalid("read outside memory volume"));
            }
            buf.copy_from_slice(&data[offset as usize..end]);
            Ok(())
        }

        fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
            let mut data = self.data.lock().unwrap();
            let end = offset as usize + buf.len();
            if end > data.len() {
                return Err(invalid("write outside memory volume"));
            }
            data[offset as usize..end].copy_from_slice(buf);
            Ok(())
        }

        fn sync(&self) -> io::Result<()> {
            Ok(())
        }
    }

    fn le16_set(data: &mut [u8], offset: usize, value: u16) {
        data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn le32_set(data: &mut [u8], offset: usize, value: u32) {
        data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn entry(base: &mut [u8], offset: usize, name: &[u8; 11], attr: u8, first: u32, size: u32) {
        let raw = &mut base[offset..offset + 32];
        raw[..11].copy_from_slice(name);
        raw[11] = attr;
        le16_set(raw, 26, first as u16);
        le16_set(raw, 20, (first >> 16) as u16);
        le32_set(raw, 28, size);
    }

    fn name(text: &str) -> [u8; 11] {
        let mut out = [b' '; 11];
        out[..text.len()].copy_from_slice(text.as_bytes());
        out
    }

    fn boot16(data: &mut [u8], fat_size: u16) {
        data[0] = 0xeb;
        data[1] = 0x3c;
        data[2] = 0x90;
        data[3..11].copy_from_slice(b"MSWIN4.1");
        le16_set(data, 11, 512);
        data[13] = 1;
        le16_set(data, 14, 1);
        data[16] = 2;
        le16_set(data, 17, 16);
        le16_set(data, 19, 8192);
        data[21] = 0xf8;
        le16_set(data, 22, fat_size);
        le16_set(data, 24, 32);
        le16_set(data, 26, 64);
        data[510] = 0x55;
        data[511] = 0xaa;
    }

    fn boot32(data: &mut [u8], fat_size: u32) {
        data[0] = 0xeb;
        data[1] = 0x3c;
        data[2] = 0x90;
        data[3..11].copy_from_slice(b"MSWIN4.1");
        le16_set(data, 11, 512);
        data[13] = 1;
        le16_set(data, 14, 32);
        data[16] = 2;
        le16_set(data, 17, 0);
        le16_set(data, 19, 0);
        data[21] = 0xf8;
        le16_set(data, 22, 0);
        le16_set(data, 24, 32);
        le16_set(data, 26, 64);
        le32_set(data, 32, 8192);
        le16_set(data, 36, fat_size as u16);
        le32_set(data, 44, 2);
        le16_set(data, 48, 1);
        data[510] = 0x55;
        data[511] = 0xaa;
        le32_set(data, 512, 0x4161_5252);
        le32_set(data, 512 + 484, 0x6141_7272);
        le32_set(data, 512 + 488, 8000);
        le32_set(data, 512 + 492, 7);
    }

    pub(crate) fn sample_anlz_image() -> Vec<u8> {
        let mut anlz = vec![0; 52];
        anlz[..4].copy_from_slice(b"PMAI");
        anlz[4..8].copy_from_slice(&28u32.to_be_bytes());
        anlz[8..12].copy_from_slice(&52u32.to_be_bytes());
        anlz[28..32].copy_from_slice(b"PCOB");
        anlz[32..36].copy_from_slice(&0x18u32.to_be_bytes());
        anlz[36..40].copy_from_slice(&0x18u32.to_be_bytes());
        anlz[40..44].copy_from_slice(&0u32.to_be_bytes());
        anlz[46..48].copy_from_slice(&0u16.to_be_bytes());
        anlz[48..52].copy_from_slice(&0xffff_ffffu32.to_be_bytes());
        image_with_file(&anlz)
    }

    fn image_with_file(contents: &[u8]) -> Vec<u8> {
        let mut data = vec![0u8; 4 * 1024 * 1024];
        boot16(&mut data, 32);
        let fat = 512;
        let root = (1 + 2 * 32) * 512;
        let data_start = root + 512;
        let fat_set = |data: &mut [u8], cluster: usize, value: u16| {
            le16_set(data, fat + cluster * 2, value);
        };
        fat_set(&mut data, 0, 0xfff8);
        fat_set(&mut data, 1, 0xffff);
        for cluster in 2..=9 {
            fat_set(&mut data, cluster, 0xffff);
        }
        let clusters = contents.len().div_ceil(512).max(1);
        for index in 0..clusters {
            let next = if index + 1 == clusters {
                0xffff
            } else {
                (6 + index + 1) as u16
            };
            fat_set(&mut data, 6 + index, next);
        }
        entry(&mut data, root, &name("PIONEER"), 0x10, 2, 0);
        entry(&mut data, root + 32, &name("OTHER   TXT"), 0x20, 9, 10);
        let dir =
            |data: &mut [u8], cluster: usize, parent: u32, child: &str, child_cluster: u32| {
                let base = data_start + (cluster - 2) * 512;
                entry(data, base, &name("."), 0x10, cluster as u32, 0);
                entry(data, base + 32, &name(".."), 0x10, parent, 0);
                entry(data, base + 64, &name(child), 0x10, child_cluster, 0);
            };
        dir(&mut data, 2, 0, "USBANLZ", 3);
        dir(&mut data, 3, 2, "P07A", 4);
        dir(&mut data, 4, 3, "0001E2B4", 5);
        let key = data_start + (5 - 2) * 512;
        entry(&mut data, key, &name("."), 0x10, 5, 0);
        entry(&mut data, key + 32, &name(".."), 0x10, 4, 0);
        entry(
            &mut data,
            key + 64,
            &name("ANLZ0000DAT"),
            0x20,
            6,
            contents.len() as u32,
        );
        let file = data_start + (6 - 2) * 512;
        data[file..file + contents.len()].copy_from_slice(contents);
        let other = data_start + (9 - 2) * 512;
        data[other..other + 10].copy_from_slice(b"0123456789");
        data
    }

    fn fat16_image() -> MemDevice {
        MemDevice::new(image_with_file(&vec![0x5a; 1500]))
    }

    fn fat32_image() -> MemDevice {
        let mut data = vec![0u8; 4 * 1024 * 1024];
        boot32(&mut data, 64);
        let fat = 32 * 512;
        let data_start = (32 + 2 * 64) * 512;
        let fat_set = |data: &mut [u8], cluster: usize, value: u32| {
            le32_set(data, fat + cluster * 4, value);
        };
        fat_set(&mut data, 0, 0x0fff_fff8);
        fat_set(&mut data, 1, 0x0fff_ffff);
        for cluster in 2..=10 {
            fat_set(&mut data, cluster, 0x0fff_ffff);
        }
        fat_set(&mut data, 7, 8);
        fat_set(&mut data, 8, 9);
        let root = data_start;
        entry(&mut data, root, &name("."), 0x10, 2, 0);
        entry(&mut data, root + 32, &name(".."), 0x10, 2, 0);
        entry(&mut data, root + 64, &name("PIONEER"), 0x10, 3, 0);
        entry(&mut data, root + 96, &name("OTHER   TXT"), 0x20, 10, 10);
        let dir =
            |data: &mut [u8], cluster: usize, parent: u32, child: &str, child_cluster: u32| {
                let base = data_start + (cluster - 2) * 512;
                entry(data, base, &name("."), 0x10, cluster as u32, 0);
                entry(data, base + 32, &name(".."), 0x10, parent, 0);
                entry(data, base + 64, &name(child), 0x10, child_cluster, 0);
            };
        dir(&mut data, 3, 2, "USBANLZ", 4);
        dir(&mut data, 4, 3, "P07A", 5);
        dir(&mut data, 5, 4, "0001E2B4", 6);
        let key = data_start + (6 - 2) * 512;
        entry(&mut data, key, &name("."), 0x10, 6, 0);
        entry(&mut data, key + 32, &name(".."), 0x10, 5, 0);
        entry(&mut data, key + 64, &name("ANLZ0000DAT"), 0x20, 7, 1500);
        let file = data_start + (7 - 2) * 512;
        data[file..file + 1500].fill(0x5a);
        let other = data_start + (10 - 2) * 512;
        data[other..other + 10].copy_from_slice(b"0123456789");
        MemDevice::new(data)
    }

    /// Add `PIONEER/rekordbox/export.pdb` (a VFAT long directory name) with
    /// 1000 bytes in clusters 11 and 12.
    fn image_with_pdb() -> MemDevice {
        let mut data = image_with_file(&[0x5a; 100]);
        let fat = 512;
        let data_start = (1 + 2 * 32) * 512 + 512;
        for (cluster, value) in [(10, 0xffff), (11, 12), (12, 0xffff)] {
            le16_set(&mut data, fat + cluster * 2, value);
        }
        let pioneer = data_start;
        let lfn = &mut data[pioneer + 96..pioneer + 128];
        lfn[0] = 0x41;
        lfn[11] = 0x0f;
        let units: Vec<u16> = "rekordbox".encode_utf16().chain([0]).chain([0xffff; 3]).collect();
        for (unit, at) in units.iter().zip([1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30]) {
            le16_set(lfn, at, *unit);
        }
        entry(&mut data, pioneer + 128, &name("REKORD~1"), 0x10, 10, 0);
        let dir = data_start + (10 - 2) * 512;
        entry(&mut data, dir, &name("."), 0x10, 10, 0);
        entry(&mut data, dir + 32, &name(".."), 0x10, 2, 0);
        entry(&mut data, dir + 64, &name("EXPORT  PDB"), 0x20, 11, 1000);
        let file = data_start + (11 - 2) * 512;
        for (i, byte) in data[file..file + 1000].iter_mut().enumerate() {
            *byte = i as u8;
        }
        MemDevice::new(data)
    }

    #[test]
    fn writes_export_pdb_in_place_through_a_long_name() {
        let volume = Volume::new(image_with_pdb()).unwrap();
        assert!(volume.open_pdb("PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT").is_err());
        assert!(volume.open_pdb("PIONEER/rekordbax/export.pdb").is_err());
        let mut file = volume.open_pdb("PIONEER/rekordbox/export.pdb").unwrap();
        assert_eq!(file.len(), 1000);
        let mut buf = [0; 20];
        volume.read_file_at(&file, 500, &mut buf).unwrap();
        assert_eq!(buf.to_vec(), (500..520).map(|i| i as u8).collect::<Vec<_>>());

        // A write across the cluster boundary stays in the same clusters.
        volume.write_file_at(&file, 505, &[0xee; 10]).unwrap();
        assert!(volume.write_file_at(&file, 995, &[0; 10]).is_err());
        let before = volume.dev.snapshot();
        let mut again = volume.open_pdb("PIONEER/.././rekordbox/export.pdb");
        assert!(again.is_err());
        again = volume.open_pdb("PIONEER/REKORD~1/EXPORT.PDB");
        assert_eq!(again.unwrap().len(), 1000);

        volume.extend_file(&mut file, 2000).unwrap();
        assert_eq!(file.len(), 2000);
        let after = volume.dev.snapshot();
        let data_start = (1 + 2 * 32) * 512 + 512;
        // The original clusters keep their bytes; only the tail is new.
        assert_eq!(
            before[data_start + 9 * 512..data_start + 11 * 512],
            after[data_start + 9 * 512..data_start + 11 * 512]
        );
        let mut tail = [0xff; 1000];
        volume.read_file_at(&file, 1000, &mut tail).unwrap();
        assert!(tail.iter().all(|&byte| byte == 0));
        let mut edited = [0; 10];
        volume.read_file_at(&file, 505, &mut edited).unwrap();
        assert_eq!(edited, [0xee; 10]);
        assert_eq!(volume.read_file("OTHER.TXT").unwrap(), b"0123456789");
        let reopened = volume.open_pdb("PIONEER/rekordbox/export.pdb").unwrap();
        assert_eq!(reopened.len(), 2000);
    }

    #[test]
    fn grows_and_shrinks_an_existing_file() {
        let device = fat16_image();
        let volume = Volume::new(device).unwrap();
        let path = "C:/PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT";
        let original = volume.read_file(path).unwrap();
        assert_eq!(original, vec![0x5a; 1500]);
        assert_eq!(volume.read_file("OTHER.TXT").unwrap(), b"0123456789");

        let larger = vec![0x42; 5000];
        volume.write_file(path, &larger).unwrap();
        assert_eq!(volume.read_file(path).unwrap(), larger);
        assert_eq!(volume.read_file("OTHER.TXT").unwrap(), b"0123456789");

        volume.write_file(path, &[0x24; 100]).unwrap();
        assert_eq!(volume.read_file(path).unwrap(), vec![0x24; 100]);
        assert_eq!(volume.read_file("OTHER.TXT").unwrap(), b"0123456789");

        volume.write_file(path, &[]).unwrap();
        assert!(volume.read_file(path).unwrap().is_empty());
        assert_eq!(volume.read_file("OTHER.TXT").unwrap(), b"0123456789");
        let image = volume.dev.snapshot();
        let entry = ((1 + 2 * 32) * 512 + 512) + (5 - 2) * 512 + 64;
        assert_eq!(&image[entry + 26..entry + 28], &[0, 0]);
        assert_eq!(&image[entry + 28..entry + 32], &[0, 0, 0, 0]);
    }

    #[test]
    fn fat32_round_trip() {
        let device = fat32_image();
        let volume = Volume::new(device).unwrap();
        let path = "C:/PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT";
        let larger = vec![0x33; 5000];
        volume.write_file(path, &larger).unwrap();
        assert_eq!(volume.read_file(path).unwrap(), larger);
        assert_eq!(volume.read_file("OTHER.TXT").unwrap(), b"0123456789");
        volume.write_file(path, &[0x44; 100]).unwrap();
        assert_eq!(volume.read_file(path).unwrap(), vec![0x44; 100]);
        volume.write_file(path, &[]).unwrap();
        assert!(volume.read_file(path).unwrap().is_empty());
        assert_eq!(volume.read_file("OTHER.TXT").unwrap(), b"0123456789");
        let image = volume.dev.snapshot();
        let free = u32::from_le_bytes(image[512 + 488..512 + 492].try_into().unwrap());
        assert_eq!(free, 8003);
    }

    #[test]
    fn file_device_reads_a_partition_slice() {
        let path = std::env::temp_dir().join(format!(
            "usbdjlink-fat-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, b"..hello..").unwrap();
        let device = FileDevice::new(File::open(&path).unwrap(), 2, 5).unwrap();
        let mut buf = [0; 5];
        device.read_at(0, &mut buf).unwrap();
        assert_eq!(&buf, b"hello");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn relative_path_normalizes_the_drive_and_requires_an_anlz_name() {
        assert_eq!(
            relative_path("C:/PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT").unwrap(),
            "PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT"
        );
        assert_eq!(
            relative_path("C:/.PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT").unwrap(),
            "PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT"
        );
        assert!(relative_path("C:/PIONEER/USBANLZ/P07A/0001E2B4/OTHER.TXT").is_err());
        assert!(relative_path("C:/PIONEER/../ANLZ0000.DAT").is_err());
    }

    #[test]
    fn rejects_unsafe_paths_without_changing_the_image() {
        let device = fat16_image();
        let volume = Volume::new(device).unwrap();
        let before = volume.dev.snapshot();
        assert!(volume.write_file("PIONEER/../ANLZ0000.DAT", b"x").is_err());
        assert!(volume
            .write_file("PIONEER/USBANLZ/P07A/0001E2B4/OTHER.TXT", b"x")
            .is_err());
        assert_eq!(volume.dev.snapshot(), before);
    }

    #[test]
    fn rejects_a_fat_that_cannot_cover_the_clusters() {
        let mut data = vec![0u8; 4 * 1024 * 1024];
        boot16(&mut data, 1);
        assert!(Volume::new(MemDevice::new(data)).is_err());
    }

    #[test]
    fn rejects_a_fat12_volume() {
        let mut data = vec![0u8; 1024 * 1024];
        boot16(&mut data, 4);
        le16_set(&mut data, 19, 2048);
        let device = MemDevice::new(data);
        assert!(Volume::new(device).is_err());
    }

    #[test]
    fn no_free_cluster_leaves_the_file_unchanged() {
        let device = fat16_image();
        {
            let mut data = device.data.lock().unwrap();
            let fat = 512;
            for cluster in 10..=8127 {
                le16_set(&mut data, fat + cluster * 2, 0xffff);
            }
        }
        let volume = Volume::new(device).unwrap();
        let path = "C:/PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT";
        let before = volume.read_file(path).unwrap();
        assert!(volume.write_file(path, &vec![0x11; 5000]).is_err());
        assert_eq!(volume.read_file(path).unwrap(), before);
    }
}
