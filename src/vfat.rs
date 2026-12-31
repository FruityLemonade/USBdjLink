// SPDX-License-Identifier: GPL-2.0-or-later
//! A read-only FAT32 volume synthesized from a list of files.
//!
//! The deck only reads block devices, so a medium the bridge reaches file by
//! file (a local folder, or a LAN player's stick over NFS) is presented as a
//! FAT32 volume: boot sector, FSInfo, FAT and directory clusters are built in
//! memory, and data clusters map to byte ranges of the source's files. Every
//! directory and file is contiguous, so a FAT sector is computed from the
//! extent table on demand.
//!
//! The deck never writes the volume, but the bridge may rewrite a file in the
//! source (an analysis file whose memory cues changed): [`VirtualFat::resize`]
//! then takes its new size. Analysis files get a spare cluster for that, so a
//! rewrite never moves anything.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

use crate::fat::BlockDevice;

const SECTOR: u64 = 512;
const SECTORS_PER_CLUSTER: u64 = 64;
const CLUSTER: u64 = SECTOR * SECTORS_PER_CLUSTER;
const RESERVED: u64 = 32;
const FATS: u64 = 2;
/// FAT32 is recognized by cluster count, so smaller media get free clusters.
const MIN_CLUSTERS: u64 = 65_600;
/// Free space behind the files, 64 MiB. The deck writes files of its own (into
/// the bridge's overlay). On a full volume it looks for room through the whole
/// FAT, a sector at a time, and its writes and track loads wait or fail.
const FREE_CLUSTERS: u64 = 2048;
const EOC: u32 = 0x0fff_ffff;
const ROOT_CLUSTER: u32 = 2;
const ATTR_LABEL: u8 = 0x08;
const ATTR_DIR: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LFN: u8 = 0x0f;

/// Where the bytes of the volume's files come from.
pub(crate) trait FileSource: Send + Sync {
    /// Fill `buf` from file `index` (its position in [`VirtualFat::new`]'s list)
    /// at `offset`. The range always lies inside the file.
    fn read(&self, index: usize, offset: u64, buf: &mut [u8]) -> io::Result<()>;

    /// File `index` was replaced in the source: drop anything cached for it.
    fn reopen(&self, _index: usize) {}
}

/// A file to place on the volume: its path (with `/` separators) and size.
#[derive(Clone, Debug)]
pub(crate) struct SourceFile {
    pub(crate) path: String,
    pub(crate) size: u64,
}

enum Node {
    Dir(usize),
    File(usize),
}

struct Dir {
    name: String,
    parent: usize,
    /// Upper-cased name to child; the first spelling seen wins.
    children: BTreeMap<String, Node>,
    cluster: u32,
    bytes: RwLock<Vec<u8>>,
}

struct Placed {
    name: String,
    size: AtomicU64,
    first: u32,
    clusters: u32,
    index: usize,
    /// The directory holding the file's short entry, and the entry's offset.
    entry: (usize, usize),
}

/// Spare bytes for a file the bridge may rewrite larger: analysis files,
/// whose memory cue tags grow when a cue is added.
fn room(name: &str) -> u64 {
    let name = name.to_ascii_uppercase();
    if name.starts_with("ANLZ")
        && [".DAT", ".EXT", ".2EX"].iter().any(|ext| name.ends_with(ext))
    {
        CLUSTER
    } else {
        0
    }
}

struct Extent {
    first: u32,
    clusters: u32,
    content: Node,
}

pub(crate) struct VirtualFat {
    source: Box<dyn FileSource>,
    files: Vec<Placed>,
    dirs: Vec<Dir>,
    extents: Vec<Extent>,
    fat_sectors: u64,
    total_clusters: u64,
    boot: [u8; SECTOR as usize],
    fsinfo: [u8; SECTOR as usize],
}

impl VirtualFat {
    /// Build the volume. A path that clashes with a directory, repeats an
    /// earlier path case-insensitively, or reaches FAT32's 4 GiB limit is skipped.
    pub(crate) fn new(label: &str, files: &[SourceFile], source: Box<dyn FileSource>) -> Self {
        let mut dirs = vec![Dir {
            name: String::new(),
            parent: 0,
            children: BTreeMap::new(),
            cluster: ROOT_CLUSTER,
            bytes: RwLock::default(),
        }];
        let mut placed = Vec::new();
        'files: for (index, file) in files.iter().enumerate() {
            let parts: Vec<&str> = file
                .path
                .split('/')
                .filter(|part| !part.is_empty() && *part != ".")
                .collect();
            let Some((leaf, folders)) = parts.split_last() else {
                continue;
            };
            if parts.contains(&"..") || file.size >= 1 << 32 {
                continue;
            }
            let mut dir = 0;
            for part in folders {
                let next = dirs.len();
                match dirs[dir].children.get(&part.to_uppercase()) {
                    Some(Node::Dir(child)) => dir = *child,
                    Some(Node::File(_)) => continue 'files,
                    None => {
                        dirs[dir].children.insert(part.to_uppercase(), Node::Dir(next));
                        dirs.push(Dir {
                            name: (*part).to_owned(),
                            parent: dir,
                            children: BTreeMap::new(),
                            cluster: 0,
                            bytes: RwLock::default(),
                        });
                        dir = next;
                    }
                }
            }
            if dirs[dir].children.contains_key(&leaf.to_uppercase()) {
                continue;
            }
            dirs[dir]
                .children
                .insert(leaf.to_uppercase(), Node::File(placed.len()));
            placed.push(Placed {
                name: (*leaf).to_owned(),
                size: AtomicU64::new(file.size),
                first: 0,
                clusters: 0,
                index,
                entry: (0, 0),
            });
        }

        // A directory's size depends only on its names, so every cluster is
        // allocated before any directory is rendered.
        let mut extents = Vec::new();
        let mut next = ROOT_CLUSTER;
        let mut names = Vec::with_capacity(dirs.len());
        for index in 0..dirs.len() {
            let entries = dir_entries(&dirs, index, &placed, label);
            let clusters = (entries.len() as u64 * 32).div_ceil(CLUSTER).max(1) as u32;
            dirs[index].cluster = next;
            extents.push(Extent {
                first: next,
                clusters,
                content: Node::Dir(index),
            });
            next += clusters;
            names.push(entries);
        }
        for (slot, file) in placed.iter_mut().enumerate() {
            let size = *file.size.get_mut();
            let clusters = (size + if size > 0 { room(&file.name) } else { 0 })
                .div_ceil(CLUSTER) as u32;
            file.clusters = clusters;
            if clusters > 0 {
                file.first = next;
                extents.push(Extent {
                    first: next,
                    clusters,
                    content: Node::File(slot),
                });
                next += clusters;
            }
        }
        for (index, entries) in names.into_iter().enumerate() {
            let (bytes, offsets) = render_dir(&dirs, entries, &placed);
            dirs[index].bytes = RwLock::new(bytes);
            for (slot, offset) in offsets {
                placed[slot].entry = (index, offset);
            }
        }

        let used = u64::from(next - ROOT_CLUSTER);
        let spare: u64 = placed
            .iter_mut()
            .filter(|file| file.clusters > 0)
            .map(|file| u64::from(file.clusters) - file.size.get_mut().div_ceil(CLUSTER).max(1))
            .sum();
        let total_clusters = (used + FREE_CLUSTERS).max(MIN_CLUSTERS);
        let fat_sectors = ((total_clusters + 2) * 4).div_ceil(SECTOR);
        let total_sectors = RESERVED + FATS * fat_sectors + total_clusters * SECTORS_PER_CLUSTER;
        Self {
            source,
            files: placed,
            dirs,
            extents,
            fat_sectors,
            total_clusters,
            boot: boot_sector(label, total_sectors as u32, fat_sectors as u32),
            // Spare clusters count as free, as the FAT shows them.
            fsinfo: fsinfo_sector((total_clusters - used + spare) as u32, next),
        }
    }

    pub(crate) fn sectors(&self) -> u64 {
        RESERVED + FATS * self.fat_sectors + self.total_clusters * SECTORS_PER_CLUSTER
    }

    pub(crate) fn file_count(&self) -> usize {
        self.files.len()
    }

    /// The file at `path` (separated by `/`, any case), by its slot.
    fn find(&self, path: &str) -> Option<usize> {
        let mut dir = 0;
        let mut parts = path.split('/').filter(|part| !part.is_empty()).peekable();
        while let Some(part) = parts.next() {
            match (self.dirs[dir].children.get(&part.to_uppercase())?, parts.peek()) {
                (Node::Dir(child), Some(_)) => dir = *child,
                (Node::File(slot), None) => return Some(*slot),
                _ => return None,
            }
        }
        None
    }

    /// How large the file at `path` may grow without moving: its clusters.
    pub(crate) fn capacity(&self, path: &str) -> io::Result<u64> {
        let slot = self.find(path).ok_or_else(|| missing(path))?;
        Ok(u64::from(self.files[slot].clusters) * CLUSTER)
    }

    /// The source replaced the file at `path`, now `size` bytes long.
    pub(crate) fn resize(&self, path: &str, size: u64) -> io::Result<()> {
        let slot = self.find(path).ok_or_else(|| missing(path))?;
        let file = &self.files[slot];
        if size > u64::from(file.clusters) * CLUSTER {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                format!("{path} grew past its {} clusters", file.clusters),
            ));
        }
        let (dir, offset) = file.entry;
        let mut bytes = self.dirs[dir].bytes.write().unwrap();
        file.size.store(size, Ordering::SeqCst);
        bytes[offset + 28..offset + 32].copy_from_slice(&(size as u32).to_le_bytes());
        self.source.reopen(file.index);
        Ok(())
    }

    /// Read whole sectors starting at `sector`.
    pub(crate) fn read_sectors(&self, mut sector: u64, buf: &mut [u8]) -> io::Result<()> {
        if buf.len() as u64 % SECTOR != 0 || sector + buf.len() as u64 / SECTOR > self.sectors() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "read outside the volume",
            ));
        }
        let data_start = RESERVED + FATS * self.fat_sectors;
        let mut rest = buf;
        while !rest.is_empty() {
            if sector < data_start {
                let (one, tail) = rest.split_at_mut(SECTOR as usize);
                if sector < RESERVED {
                    self.reserved_sector(sector, one);
                } else {
                    self.fat_sector((sector - RESERVED) % self.fat_sectors, one);
                }
                sector += 1;
                rest = tail;
                continue;
            }
            let cluster = ((sector - data_start) / SECTORS_PER_CLUSTER) as u32 + ROOT_CLUSTER;
            let within = (sector - data_start) % SECTORS_PER_CLUSTER * SECTOR;
            let found = self.extent(cluster);
            let run = match found {
                Some(extent) => {
                    u64::from(extent.first + extent.clusters - cluster) * CLUSTER - within
                }
                // Free space runs up to the next extent.
                None => self
                    .extents
                    .get(self.extents.partition_point(|e| e.first <= cluster))
                    .map_or(u64::MAX, |e| u64::from(e.first - cluster) * CLUSTER - within),
            };
            let run = run.min(rest.len() as u64) as usize;
            let (part, tail) = rest.split_at_mut(run);
            match found {
                Some(extent) => {
                    let offset = u64::from(cluster - extent.first) * CLUSTER + within;
                    self.content(extent, offset, part)?;
                }
                None => part.fill(0),
            }
            sector += run as u64 / SECTOR;
            rest = tail;
        }
        Ok(())
    }

    fn extent(&self, cluster: u32) -> Option<&Extent> {
        let index = self.extents.partition_point(|e| e.first <= cluster);
        let extent = self.extents.get(index.checked_sub(1)?)?;
        (cluster < extent.first + extent.clusters).then_some(extent)
    }

    fn content(&self, extent: &Extent, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        match extent.content {
            Node::Dir(index) => {
                let bytes = self.dirs[index].bytes.read().unwrap();
                let have = (bytes.len() as u64).saturating_sub(offset).min(buf.len() as u64);
                let (data, pad) = buf.split_at_mut(have as usize);
                data.copy_from_slice(&bytes[offset as usize..offset as usize + data.len()]);
                pad.fill(0);
            }
            Node::File(slot) => {
                let file = &self.files[slot];
                let len = file.size.load(Ordering::SeqCst);
                let have = len.saturating_sub(offset).min(buf.len() as u64);
                let (data, pad) = buf.split_at_mut(have as usize);
                if !data.is_empty() {
                    self.source.read(file.index, offset, data)?;
                }
                pad.fill(0);
            }
        }
        Ok(())
    }

    /// Clusters in the extent's chain: all of a directory's, a file's size.
    fn chain(&self, extent: &Extent) -> u32 {
        match extent.content {
            Node::Dir(_) => extent.clusters,
            Node::File(slot) => {
                let size = self.files[slot].size.load(Ordering::SeqCst);
                (size.div_ceil(CLUSTER) as u32).clamp(1, extent.clusters)
            }
        }
    }

    fn reserved_sector(&self, sector: u64, out: &mut [u8]) {
        out.fill(0);
        match sector {
            0 | 6 => out.copy_from_slice(&self.boot),
            1 | 7 => out.copy_from_slice(&self.fsinfo),
            2 | 8 => out[510..].copy_from_slice(&[0x55, 0xaa]),
            _ => {}
        }
    }

    fn fat_sector(&self, index: u64, out: &mut [u8]) {
        let first = index * (SECTOR / 4);
        for (i, word) in out.chunks_exact_mut(4).enumerate() {
            let cluster = first + i as u64;
            let value = match cluster {
                0 => 0x0fff_fff8,
                1 => EOC,
                _ if cluster >= self.total_clusters + 2 => 0,
                _ => match self.extent(cluster as u32) {
                    Some(e) => {
                        // A file's chain covers its size; its spare cluster
                        // stays free in the FAT until a rewrite grows into it.
                        let last = e.first + self.chain(e) - 1;
                        match (cluster as u32).cmp(&last) {
                            std::cmp::Ordering::Less => cluster as u32 + 1,
                            std::cmp::Ordering::Equal => EOC,
                            std::cmp::Ordering::Greater => 0,
                        }
                    }
                    None => 0,
                },
            };
            word.copy_from_slice(&value.to_le_bytes());
        }
    }
}

impl BlockDevice for VirtualFat {
    fn len(&self) -> u64 {
        self.sectors() * SECTOR
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let first = offset / SECTOR;
        let end = (offset + buf.len() as u64).div_ceil(SECTOR);
        let mut sectors = vec![0; ((end - first) * SECTOR) as usize];
        self.read_sectors(first, &mut sectors)?;
        let skip = (offset % SECTOR) as usize;
        buf.copy_from_slice(&sectors[skip..skip + buf.len()]);
        Ok(())
    }

    fn write_at(&self, _: u64, _: &[u8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "source is read-only",
        ))
    }

    fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}

/// How often a failed read is tried again, and the pause before each try.
const READ_RETRIES: u32 = 2;
const READ_PAUSE: std::time::Duration = std::time::Duration::from_millis(50);

/// Files under a local folder, read live from disk.
pub(crate) struct Folder {
    paths: Vec<std::path::PathBuf>,
    open: std::sync::Mutex<std::collections::HashMap<usize, std::fs::File>>,
}

/// macOS and Windows bookkeeping that no deck reads.
fn skipped(name: &str) -> bool {
    name.starts_with("._")
        || matches!(
            name,
            ".DS_Store" | ".Spotlight-V100" | ".fseventsd" | ".Trashes" | ".TemporaryItems"
                | "System Volume Information" | ".DocumentRevisions-V100" | ".journal"
                | ".journal_info_block" | ".HFS+ Private Directory Data\r"
                | ".HFS+ Private Directory Data"
        )
}

/// A name as text. In a character set that is not UTF-8, each byte outside
/// ASCII becomes a `?`, as Linux writes a character its set does not have.
fn readable(name: &std::ffi::OsStr) -> String {
    match name.to_str() {
        Some(name) => name.to_owned(),
        #[cfg(unix)]
        None => std::os::unix::ffi::OsStrExt::as_bytes(name)
            .iter()
            .map(|&byte| if byte.is_ascii() { byte as char } else { '?' })
            .collect(),
        #[cfg(not(unix))]
        None => name.to_string_lossy().replace('\u{fffd}', "?"),
    }
}

/// Give files back the names the deck looks for. Linux mounts FAT with a
/// character set, on a Raspberry Pi plain ASCII unless told otherwise, and
/// lists every other UTF-16 unit of a name as `?`. The file still opens under
/// that name, but the deck asks for the path in export.pdb and would answer
/// `E-8306`. No FAT name holds a real `?`.
///
/// Returns how many names were restored, and how many tracks still have none.
fn restore_names(files: &mut [SourceFile], tracks: &[crate::pdb::TrackFile]) -> (usize, usize) {
    // Tracks by path length, so each file is held against few of them.
    let mut known: std::collections::HashMap<usize, Vec<(Vec<u16>, usize)>> = Default::default();
    for (index, track) in tracks.iter().enumerate() {
        if !track.path.is_ascii() {
            let units: Vec<u16> = track.path.encode_utf16().collect();
            known.entry(units.len()).or_default().push((units, index));
        }
    }
    let same = |shown: u16, unit: u16| {
        shown == unit
            || (shown == u16::from(b'?') && unit > 0x7f)
            || (shown < 0x80
                && unit < 0x80
                && (shown as u8).eq_ignore_ascii_case(&(unit as u8)))
    };
    let mut found: HashSet<&str> =
        files.iter().filter(|file| !file.path.is_ascii()).map(|file| file.path.as_str()).collect();
    let mut names = Vec::new();
    for (index, file) in files.iter().enumerate() {
        if !file.path.contains('?') {
            continue;
        }
        let shown: Vec<u16> = file.path.encode_utf16().collect();
        let fits: Vec<_> = known
            .get(&shown.len())
            .into_iter()
            .flatten()
            .filter(|(units, _)| shown.iter().zip(units).all(|(&a, &b)| same(a, b)))
            .map(|&(_, track)| &tracks[track])
            .collect();
        // Names that look alike all open the same file; its size tells whose
        // it is. Rather no file than another track's.
        let first = fits.first().map(|track| track.path.as_str());
        let name = if fits.iter().all(|track| Some(track.path.as_str()) == first) {
            first
        } else {
            let mut sized = fits.iter().filter(|track| u64::from(track.size) == file.size);
            sized.next().filter(|_| sized.next().is_none()).map(|track| track.path.as_str())
        };
        if let Some(name) = name {
            if found.insert(name) {
                names.push((index, name.to_owned()));
            }
        }
    }
    let missing: HashSet<&str> = tracks
        .iter()
        .map(|track| track.path.as_str())
        .filter(|path| !path.is_ascii() && !found.contains(path))
        .collect();
    let missing = missing.len();
    let restored = names.len();
    for (index, name) in names {
        files[index].path = name;
    }
    (restored, missing)
}

impl Folder {
    /// Walk `root` and list its files for [`VirtualFat::new`].
    pub(crate) fn scan(root: &std::path::Path) -> io::Result<(Self, Vec<SourceFile>)> {
        let mut paths = Vec::new();
        let mut files = Vec::new();
        let mut pending = vec![(root.to_owned(), String::new())];
        while let Some((dir, prefix)) = pending.pop() {
            // A folder this user cannot list holds nothing rekordbox wrote.
            let listed = std::fs::read_dir(&dir).and_then(|dir| dir.collect::<io::Result<Vec<_>>>());
            let mut entries = match listed {
                Ok(entries) => entries,
                Err(error) if prefix.is_empty() => return Err(error),
                Err(_) => continue,
            };
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let name = readable(&entry.file_name());
                if skipped(&name) {
                    continue;
                }
                let path = entry.path();
                let Ok(meta) = std::fs::metadata(&path) else {
                    continue;
                };
                let relative = format!("{prefix}/{name}");
                if meta.is_dir() {
                    pending.push((path, relative));
                } else if meta.is_file() {
                    files.push(SourceFile {
                        path: relative,
                        size: meta.len(),
                    });
                    paths.push(path);
                }
            }
        }
        if files.iter().any(|file| file.path.contains('?')) {
            let pdb = crate::link::PDB_PATHS
                .iter()
                .find_map(|pdb| std::fs::File::open(root.join(pdb)).ok());
            if let Some(Ok(tracks)) = pdb.map(|pdb| crate::pdb::track_files(&pdb)) {
                let (restored, missing) = restore_names(&mut files, &tracks);
                if restored > 0 {
                    println!(
                        "{}: took {restored} file names with special characters from export.pdb",
                        root.display()
                    );
                }
                if missing > 0 {
                    eprintln!(
                        "{}: {missing} tracks with special characters in their file name \
                         cannot be told apart and will not load (E-8306). Mount the drive \
                         with the option utf8.",
                        root.display()
                    );
                }
            }
        }
        let folder = Self {
            paths,
            open: Default::default(),
        };
        Ok((folder, files))
    }
}

impl Folder {
    fn read_open(&self, index: usize, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        use crate::pio::FileAt;
        let mut open = self.open.lock().unwrap();
        if !open.contains_key(&index) {
            if open.len() >= 64 {
                open.clear();
            }
            open.insert(index, std::fs::File::open(&self.paths[index])?);
        }
        open[&index].read_exact_at(buf, offset)
    }
}

impl FileSource for Folder {
    fn read(&self, index: usize, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut error = match self.read_open(index, offset, buf) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        // One failed read is enough for the deck to refuse a track, so a file
        // that cannot be read for a moment is opened afresh and read again.
        for _ in 0..READ_RETRIES {
            self.reopen(index);
            std::thread::sleep(READ_PAUSE);
            match self.read_open(index, offset, buf) {
                Ok(()) => return Ok(()),
                Err(again) => error = again,
            }
        }
        self.reopen(index);
        Err(io::Error::new(
            error.kind(),
            format!("{} at byte {offset}: {error}", self.paths[index].display()),
        ))
    }

    fn reopen(&self, index: usize) {
        self.open.lock().unwrap().remove(&index);
    }
}

/// One named entry of a directory, before clusters are known.
struct Named {
    long: Option<Vec<u16>>,
    short: [u8; 11],
    node: Option<Node>,
}

/// The entries of directory `index` in on-disk order: label or dot entries
/// first, then each child as its long-name slots and short entry.
fn dir_entries(dirs: &[Dir], index: usize, files: &[Placed], label: &str) -> Vec<Named> {
    let mut out = Vec::new();
    if index == 0 {
        out.push(Named {
            long: None,
            short: label_name(label),
            node: None,
        });
    } else {
        out.push(Named {
            long: None,
            short: *b".          ",
            node: Some(Node::Dir(index)),
        });
        out.push(Named {
            long: None,
            short: *b"..         ",
            node: Some(Node::Dir(dirs[index].parent)),
        });
    }
    let mut used = HashSet::new();
    for node in dirs[index].children.values() {
        let name = match *node {
            Node::Dir(child) => &dirs[child].name,
            Node::File(slot) => &files[slot].name,
        };
        let (short, exact) = short_name(name, &mut used);
        let long = (!exact).then(|| name.encode_utf16().collect::<Vec<_>>());
        let slots = long.as_ref().map_or(0, |units| units.len().div_ceil(13));
        for _ in 0..slots {
            out.push(Named {
                long: None,
                short: [0; 11],
                node: None,
            });
        }
        // The long name rides on the short entry; its slots above are placeholders.
        out.push(Named {
            long,
            short,
            node: Some(match *node {
                Node::Dir(child) => Node::Dir(child),
                Node::File(slot) => Node::File(slot),
            }),
        });
    }
    out
}

/// The directory's bytes, and where each file's short entry lies in them.
fn render_dir(dirs: &[Dir], entries: Vec<Named>, files: &[Placed]) -> (Vec<u8>, Vec<(usize, usize)>) {
    let mut bytes = vec![0; entries.len() * 32];
    let mut offsets = Vec::new();
    for (i, named) in entries.iter().enumerate() {
        let entry = &mut bytes[i * 32..i * 32 + 32];
        if named.node.is_none() && named.short == [0; 11] {
            continue; // a long-name slot, written with its short entry
        }
        entry[..11].copy_from_slice(&named.short);
        let (attr, first, size) = match named.node {
            None => (ATTR_LABEL, 0, 0),
            Some(Node::Dir(dir)) => {
                // ".." pointing at the root is written as cluster 0.
                let cluster = if dir == 0 { 0 } else { dirs[dir].cluster };
                (ATTR_DIR, cluster, 0)
            }
            Some(Node::File(slot)) => {
                offsets.push((slot, i * 32));
                let size = files[slot].size.load(Ordering::SeqCst) as u32;
                (ATTR_ARCHIVE, files[slot].first, size)
            }
        };
        entry[11] = attr;
        entry[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
        entry[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        entry[28..32].copy_from_slice(&size.to_le_bytes());
        // 2026-01-01 00:00, so tools that show dates show a sane one.
        let date: u16 = (46 << 9) | (1 << 5) | 1;
        for at in [16, 18, 24] {
            entry[at..at + 2].copy_from_slice(&date.to_le_bytes());
        }
        let Some(units) = &named.long else {
            continue;
        };
        let sum = checksum(&named.short);
        let slots = units.len().div_ceil(13);
        for n in 0..slots {
            // Slot n (1-based ordinal n + 1) sits n + 1 entries above the short entry.
            let at = (i - 1 - n) * 32;
            let slot = &mut bytes[at..at + 32];
            slot[0] = (n + 1) as u8 | if n + 1 == slots { 0x40 } else { 0 };
            slot[11] = ATTR_LFN;
            slot[13] = sum;
            let chunk: Vec<u16> = (0..13)
                .map(|k| match (n * 13 + k).cmp(&units.len()) {
                    std::cmp::Ordering::Less => units[n * 13 + k],
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 0xffff,
                })
                .collect();
            for (k, unit) in chunk.iter().enumerate() {
                let at = match k {
                    0..=4 => 1 + k * 2,
                    5..=10 => 14 + (k - 5) * 2,
                    _ => 28 + (k - 11) * 2,
                };
                slot[at..at + 2].copy_from_slice(&unit.to_le_bytes());
            }
        }
    }
    (bytes, offsets)
}

fn missing(path: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("{path} is not on the volume"))
}

fn checksum(short: &[u8; 11]) -> u8 {
    short
        .iter()
        .fold(0u8, |sum, &c| (sum >> 1 | sum << 7).wrapping_add(c))
}

fn short_char(c: char) -> Option<u8> {
    match c {
        'A'..='Z' | '0'..='9' => Some(c as u8),
        'a'..='z' => Some(c.to_ascii_uppercase() as u8),
        '!' | '#' | '$' | '%' | '&' | '\'' | '(' | ')' | '-' | '@' | '^' | '_' | '`' | '{'
        | '}' | '~' => Some(c as u8),
        _ => None,
    }
}

/// The 8.3 name for `name`, unique in `used`, and whether it spells `name`
/// exactly (so no long name is needed).
fn short_name(name: &str, used: &mut HashSet<[u8; 11]>) -> ([u8; 11], bool) {
    let (base, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot + 1..]),
        _ => (name, ""),
    };
    let exact_part = |part: &str, max: usize| {
        part.chars().count() <= max
            && part
                .chars()
                .all(|c| !c.is_ascii_lowercase() && short_char(c).is_some())
    };
    let exact = !base.is_empty() && exact_part(base, 8) && exact_part(ext, 3);
    let clean = |part: &str| -> Vec<u8> {
        part.chars()
            .filter(|&c| c != ' ' && c != '.')
            .map(|c| short_char(c).unwrap_or(b'_'))
            .collect()
    };
    let mut short = [b' '; 11];
    let ext_bytes = clean(ext);
    for (dst, src) in short[8..].iter_mut().zip(&ext_bytes) {
        *dst = *src;
    }
    let base_bytes = clean(base);
    let base_bytes = if base_bytes.is_empty() {
        b"_".to_vec()
    } else {
        base_bytes
    };
    // Like the stock sticks' formatter: a plain truncation, and a numeric
    // tail only on a clash. The deck finds rekordbox's files by that name.
    let keep = base_bytes.len().min(8);
    short[..keep].copy_from_slice(&base_bytes[..keep]);
    if used.insert(short) {
        return (short, exact);
    }
    for n in 1u32.. {
        let tail = format!("~{n}");
        let keep = base_bytes.len().min(8 - tail.len());
        let mut candidate = short;
        candidate[..8].fill(b' ');
        candidate[..keep].copy_from_slice(&base_bytes[..keep]);
        candidate[keep..keep + tail.len()].copy_from_slice(tail.as_bytes());
        if used.insert(candidate) {
            return (candidate, false);
        }
    }
    unreachable!()
}

fn label_name(label: &str) -> [u8; 11] {
    let mut out = [b' '; 11];
    let chars = label.chars().map(|c| match c {
        ' ' => b' ',
        _ => short_char(c).unwrap_or(b'_'),
    });
    for (dst, src) in out.iter_mut().zip(chars) {
        *dst = src;
    }
    if out == [b' '; 11] {
        out = *b"NO NAME    ";
    }
    out
}

fn boot_sector(label: &str, total_sectors: u32, fat_sectors: u32) -> [u8; SECTOR as usize] {
    let mut b = [0; SECTOR as usize];
    b[..3].copy_from_slice(&[0xeb, 0x58, 0x90]);
    b[3..11].copy_from_slice(b"USBDJLNK");
    b[11..13].copy_from_slice(&(SECTOR as u16).to_le_bytes());
    b[13] = SECTORS_PER_CLUSTER as u8;
    b[14..16].copy_from_slice(&(RESERVED as u16).to_le_bytes());
    b[16] = FATS as u8;
    b[21] = 0xf8;
    b[24..26].copy_from_slice(&63u16.to_le_bytes());
    b[26..28].copy_from_slice(&255u16.to_le_bytes());
    b[32..36].copy_from_slice(&total_sectors.to_le_bytes());
    b[36..40].copy_from_slice(&fat_sectors.to_le_bytes());
    b[44..48].copy_from_slice(&ROOT_CLUSTER.to_le_bytes());
    b[48..50].copy_from_slice(&1u16.to_le_bytes());
    b[50..52].copy_from_slice(&6u16.to_le_bytes());
    b[64] = 0x80;
    b[66] = 0x29;
    let serial = label
        .bytes()
        .fold(0x811c_9dc5u32, |h, c| (h ^ u32::from(c)).wrapping_mul(0x0100_0193));
    b[67..71].copy_from_slice(&serial.to_le_bytes());
    b[71..82].copy_from_slice(&label_name(label));
    b[82..90].copy_from_slice(b"FAT32   ");
    b[510..].copy_from_slice(&[0x55, 0xaa]);
    b
}

fn fsinfo_sector(free: u32, next: u32) -> [u8; SECTOR as usize] {
    let mut s = [0; SECTOR as usize];
    s[..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
    s[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
    s[488..492].copy_from_slice(&free.to_le_bytes());
    s[492..496].copy_from_slice(&next.to_le_bytes());
    s[508..].copy_from_slice(&0xaa55_0000u32.to_le_bytes());
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fat::Volume;

    struct Memory(Vec<Vec<u8>>);

    impl FileSource for Memory {
        fn read(&self, index: usize, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            let data = &self.0[index];
            assert!(offset as usize + buf.len() <= data.len(), "read past the file");
            buf.copy_from_slice(&data[offset as usize..offset as usize + buf.len()]);
            Ok(())
        }
    }

    fn pattern(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    fn volume(paths: &[(&str, Vec<u8>)]) -> VirtualFat {
        let files: Vec<_> = paths
            .iter()
            .map(|(path, data)| SourceFile {
                path: (*path).to_owned(),
                size: data.len() as u64,
            })
            .collect();
        let data = paths.iter().map(|(_, data)| data.clone()).collect();
        VirtualFat::new("REMOTE", &files, Box::new(Memory(data)))
    }

    #[test]
    fn files_read_back_through_the_fat_reader() {
        let pdb = pattern(70_000, 1);
        let dat = pattern(3_000, 2);
        let audio = pattern(200_001, 3);
        let fat = volume(&[
            ("/PIONEER/rekordbox/export.pdb", pdb.clone()),
            ("/PIONEER/USBANLZ/P016/0000875E/ANLZ0000.DAT", dat.clone()),
            ("/Contents/Some Artist/A long album name/01 Track – título.mp3", audio.clone()),
            ("/PIONEER/rekordbox/EMPTY.DAT", Vec::new()),
        ]);
        assert_eq!(fat.file_count(), 4);
        let volume = Volume::new(fat).unwrap();
        assert_eq!(volume.read_file("PIONEER/rekordbox/export.pdb").unwrap(), pdb);
        assert_eq!(volume.read_file("PIONEER/USBANLZ/P016/0000875E/ANLZ0000.DAT").unwrap(), dat);
        assert_eq!(
            volume
                .read_file("Contents/Some Artist/A long album name/01 Track – título.mp3")
                .unwrap(),
            audio
        );
        assert_eq!(volume.read_file("PIONEER/rekordbox/EMPTY.DAT").unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn layout_is_fat32_and_reads_span_regions() {
        let fat = volume(&[("/a.bin", pattern(100_000, 9))]);
        let mut boot = [0; 512];
        fat.read_sectors(0, &mut boot).unwrap();
        assert_eq!(&boot[82..90], b"FAT32   ");
        let data_start = RESERVED + FATS * fat.fat_sectors;
        assert!(fat.total_clusters >= MIN_CLUSTERS);
        // One read across the reserved area, both FATs and into the data.
        let mut all = vec![0; ((data_start + 2 * SECTORS_PER_CLUSTER + 3) * SECTOR) as usize];
        fat.read_sectors(0, &mut all).unwrap();
        let fat0 = &all[(RESERVED * SECTOR) as usize..];
        // Root at 2 (one cluster, EOC); a.bin at 3..=6 (four 32 KiB clusters).
        let word = |n: usize| u32::from_le_bytes(fat0[n * 4..n * 4 + 4].try_into().unwrap());
        assert_eq!(word(2), EOC);
        assert_eq!((word(3), word(4), word(5), word(6), word(7)), (4, 5, 6, EOC, 0));
        // The tail of the second FAT matches the first.
        let fat1 = &all[((RESERVED + fat.fat_sectors) * SECTOR) as usize..];
        assert_eq!(fat0[..512], fat1[..512]);
        // The file's first bytes sit at cluster 3.
        let start = ((data_start + SECTORS_PER_CLUSTER) * SECTOR) as usize;
        assert_eq!(all[start..start + 512], pattern(100_000, 9)[..512]);
    }

    #[test]
    fn short_names_are_unique_and_exact_when_possible() {
        let mut used = HashSet::new();
        assert_eq!(short_name("ANLZ0000.DAT", &mut used), (*b"ANLZ0000DAT", true));
        assert_eq!(short_name("export.pdb", &mut used), (*b"EXPORT  PDB", false));
        assert_eq!(short_name("Export.PDB", &mut used), (*b"EXPORT~1PDB", false));
        assert_eq!(short_name("rekordbox", &mut used), (*b"REKORDBO   ", false));
        assert_eq!(short_name("Some Artist", &mut used), (*b"SOMEARTI   ", false));
        assert_eq!(short_name("Some Artists", &mut used), (*b"SOMEAR~1   ", false));
        assert_eq!(short_name(".hidden", &mut used), (*b"HIDDEN     ", false));
    }

    #[test]
    fn case_insensitive_duplicates_and_clashes_are_skipped() {
        let fat = volume(&[
            ("/A/b.bin", pattern(10, 1)),
            ("/a/B.BIN", pattern(10, 2)),
            ("/A/b.bin/c", pattern(10, 3)),
            ("/../x", pattern(10, 4)),
        ]);
        assert_eq!(fat.file_count(), 1);
        let volume = Volume::new(fat).unwrap();
        assert_eq!(volume.read_file("a/B.BIN").unwrap(), pattern(10, 1));
    }

    #[test]
    fn a_rewritten_analysis_file_takes_its_new_size_in_place() {
        let dir = std::env::temp_dir().join(format!("vfat-resize-{}", std::process::id()));
        let anlz = dir.join("PIONEER/USBANLZ/P001/0000ABCD");
        std::fs::create_dir_all(&anlz).unwrap();
        let path = anlz.join("ANLZ0000.DAT");
        std::fs::write(&path, pattern(CLUSTER as usize - 10, 4)).unwrap();
        std::fs::write(dir.join("after.bin"), pattern(1000, 5)).unwrap();
        let (source, files) = Folder::scan(&dir).unwrap();
        let fat = VirtualFat::new("STICK", &files, Box::new(source));
        let name = "PIONEER/USBANLZ/P001/0000ABCD/ANLZ0000.DAT";
        // One spare cluster: the file may grow to two.
        assert_eq!(fat.capacity(name).unwrap(), 2 * CLUSTER);
        let volume = Volume::new(fat).unwrap();
        assert_eq!(volume.read_file(name).unwrap(), pattern(CLUSTER as usize - 10, 4));

        // Replaced by a rename, as the bridge saves cues, and now larger.
        let grown = pattern(CLUSTER as usize + 300, 6);
        std::fs::write(anlz.join("new"), &grown).unwrap();
        std::fs::rename(anlz.join("new"), &path).unwrap();
        let fat = volume.into_device();
        fat.resize(&name.to_lowercase(), grown.len() as u64).unwrap();
        let volume = Volume::new(fat).unwrap();
        assert_eq!(volume.read_file(name).unwrap(), grown);
        assert_eq!(volume.read_file("after.bin").unwrap(), pattern(1000, 5));

        let fat = volume.into_device();
        let err = fat.resize(name, 2 * CLUSTER + 1).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
        assert_eq!(fat.resize("PIONEER/nothing.DAT", 1).unwrap_err().kind(), io::ErrorKind::NotFound);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The deck writes files of its own; without a free cluster it searches the
    /// whole FAT each time.
    #[test]
    fn a_large_library_leaves_free_space_where_the_deck_looks_first() {
        struct Empty;
        impl FileSource for Empty {
            fn read(&self, _: usize, _: u64, buf: &mut [u8]) -> io::Result<()> {
                buf.fill(0);
                Ok(())
            }
        }
        let files: Vec<SourceFile> = (0..3)
            .map(|n| SourceFile { path: format!("/{n}.wav"), size: 3 << 30 })
            .collect();
        let fat = VirtualFat::new("BIG", &files, Box::new(Empty));
        let mut info = [0; SECTOR as usize];
        fat.read_sectors(1, &mut info).unwrap();
        let word = |at: usize| u32::from_le_bytes(info[at..at + 4].try_into().unwrap());
        let (free, next) = (word(488), u64::from(word(492)));
        assert!(u64::from(free) >= FREE_CLUSTERS);
        let mut table = [0; SECTOR as usize];
        fat.read_sectors(RESERVED + next / 128, &mut table).unwrap();
        let at = (next % 128 * 4) as usize;
        assert_eq!(table[at..at + 4], [0; 4]);
        assert!(next + FREE_CLUSTERS <= fat.total_clusters + 2);
    }

    #[test]
    fn a_failed_read_opens_the_file_again() {
        let dir = std::env::temp_dir().join(format!("usbdjlink-reread-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let song = dir.join("song.mp3");
        std::fs::write(&song, b"first version").unwrap();
        let (folder, _) = Folder::scan(&dir).unwrap();
        let mut buf = [0; 5];
        folder.read(0, 8, &mut buf).unwrap();
        // The open file ends early now, while a good one has taken its place.
        std::fs::OpenOptions::new().write(true).open(&song).unwrap().set_len(3).unwrap();
        let error = folder.read(0, 8, &mut buf).unwrap_err();
        assert!(error.to_string().contains("song.mp3"));
        folder.read(0, 0, &mut buf[..3]).unwrap();
        std::fs::write(dir.join("new"), b"other content").unwrap();
        std::fs::rename(dir.join("new"), &song).unwrap();
        folder.read(0, 8, &mut buf).unwrap();
        assert_eq!(&buf, b"ntent");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn track(path: &str, size: u32) -> crate::pdb::TrackFile {
        crate::pdb::TrackFile { path: path.to_owned(), size }
    }

    fn restored(files: &[(&str, u64)], tracks: &[crate::pdb::TrackFile]) -> (Vec<String>, (usize, usize)) {
        let mut files: Vec<_> = files
            .iter()
            .map(|&(path, size)| SourceFile { path: path.to_owned(), size })
            .collect();
        let count = restore_names(&mut files, tracks);
        (files.into_iter().map(|file| file.path).collect(), count)
    }

    #[test]
    fn names_shown_with_question_marks_come_from_the_export() {
        let tracks = [
            track("/Contents/Sigma/Back/12. Sigma – Blow.mp3", 5),
            track("/Contents/Plain/One.mp3", 6),
            // One character outside the BMP is two units, so two marks.
            track("/Contents/Müller/x 🎧.mp3", 7),
        ];
        let (names, count) = restored(
            &[
                ("/Contents/Sigma/Back/12. Sigma ? Blow.mp3", 5),
                ("/Contents/Plain/One.mp3", 6),
                ("/Contents/M?ller/x ??.mp3", 7),
                ("/Contents/Other/not in the export ?.mp3", 8),
            ],
            &tracks,
        );
        assert_eq!(names[0], tracks[0].path);
        assert_eq!(names[1], tracks[1].path);
        assert_eq!(names[2], tracks[2].path);
        assert_eq!(names[3], "/Contents/Other/not in the export ?.mp3");
        assert_eq!(count, (2, 0));
    }

    #[test]
    fn names_that_look_alike_are_told_apart_by_size() {
        // Linux opens the first of the two under either listing.
        let tracks = [track("/Contents/é.mp3", 5), track("/Contents/è.mp3", 6)];
        let (names, count) = restored(&[("/Contents/?.mp3", 6), ("/Contents/?.mp3", 6)], &tracks);
        assert_eq!(names[0], "/Contents/è.mp3");
        assert_eq!(names[1], "/Contents/?.mp3");
        assert_eq!(count, (1, 1));
        // No size fits: better no track than the wrong one.
        let (names, count) = restored(&[("/Contents/?.mp3", 9)], &tracks);
        assert_eq!(names[0], "/Contents/?.mp3");
        assert_eq!(count, (0, 2));
    }

    // macOS refuses a name that is not UTF-8.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_with_garbled_names_serves_the_exports_names() {
        use std::os::unix::ffi::OsStrExt;
        let root = std::env::temp_dir().join(format!("usbdjlink-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("PIONEER/rekordbox")).unwrap();
        std::fs::create_dir_all(root.join("Contents")).unwrap();
        std::fs::write(
            root.join("PIONEER/rekordbox/export.pdb"),
            crate::pdb::tests::track_export(&[
                ("/Contents/a – b.mp3", 3),
                ("/Contents/caf\u{e9}.mp3", 4),
            ]),
        )
        .unwrap();
        std::fs::write(root.join("Contents/a ? b.mp3"), b"abc").unwrap();
        // The same mount with iocharset=iso8859-1.
        std::fs::write(
            root.join("Contents").join(std::ffi::OsStr::from_bytes(b"caf\xe9.mp3")),
            b"cafe",
        )
        .unwrap();
        let (folder, files) = Folder::scan(&root).unwrap();
        let volume =
            Volume::new(VirtualFat::new("STICK", &files, Box::new(folder))).unwrap();
        assert_eq!(volume.read_file("Contents/a – b.mp3").unwrap(), b"abc");
        assert_eq!(volume.read_file("Contents/café.mp3").unwrap(), b"cafe");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn large_directories_span_clusters() {
        let names: Vec<String> = (0..1500).map(|n| format!("/D/track number {n:04}.mp3")).collect();
        let paths: Vec<(&str, Vec<u8>)> =
            names.iter().map(|n| (n.as_str(), pattern(5, 7))).collect();
        let volume = Volume::new(volume(&paths)).unwrap();
        assert_eq!(volume.read_file("D/track number 1499.mp3").unwrap(), pattern(5, 7));
    }
}
