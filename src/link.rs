// SPDX-License-Identifier: GPL-2.0-or-later
//! Serve FAT exports to the `usbb_link` firmware mod over the CDJ-850's rear USB-B port.
//!
//! The mod adds a vendor interface (5) with two bulk endpoints to the deck's
//! configuration. The app says hello with a vendor control IN request on EP0
//! (`0xc0`/`0x5b`, 64 bytes), which also tells it the endpoints. The deck's block
//! driver then sends one NBD request at a time on bulk IN, a 28-byte packet followed
//! by a write's data, and the app sends the NBD simple reply, with a read's data, to
//! bulk OUT. Ordinary writes go to an in-memory overlay. The shared memory-cue
//! ANLZ write and the set's History rows in `export.pdb` are the exceptions: the
//! bridge writes those on the source.
//!
//! Two transports carry it: the emulator's UDP relay, and a real USB cable (nusb).
use std::collections::{hash_map::RandomState, BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::hash::BuildHasher;
use std::io::{self, ErrorKind, Write};
use crate::pio::FileAt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc::Receiver, Arc, Mutex};
use std::time::{Duration, Instant};

use crate::anlz;
use crate::fat::{self, FileDevice};
use crate::metadata::{self, Metadata, RECORD_HISTORY, TAG_ADD, TAG_REMOVE};
use crate::key;
use crate::pdb::{self, PdbFile};
use crate::phase::{self, Peers};
use crate::usb::UsbLink;
use crate::usbb::{listen, Relay};
use crate::vfat::{self, VirtualFat};
use crate::wave;

const SECTOR: u64 = 512;
const REQUEST_MAGIC: u32 = 0x2560_9513;
const REPLY_MAGIC: u32 = 0x6744_6698;
const CMD_READ: u16 = 0;
const CMD_WRITE: u16 = 1;
const CMD_LIST: u16 = 2;
const CMD_METADATA: u16 = 3;
const CMD_EJECT: u16 = 4;
/// Upload this deck's waveform, fetch the other deck's (see `wave`).
const CMD_WAVE_PUT: u16 = 5;
const CMD_WAVE_GET: u16 = 6;
/// A CMD_EJECT request's offset: ask first, while the deck still has the
/// drive mounted, then eject. The deck repeats EJECT_NOW until it is done.
const EJECT_ASK: u64 = 0;
const EJECT_NOW: u64 = SECTOR;
/// How long after a deck's last request a drive counts as in use by it. A
/// mounted deck asks for shared metadata about once a second.
const IN_USE: Duration = Duration::from_secs(4);
const HELLO: [u8; 8] = [0xc0, 0x5b, 0, 0, 0, 0, 64, 0];
const HELLO_MAGIC: &[u8; 4] = b"UDJL";
const PHASE_CAPABILITY: u8 = 1;
pub(crate) const TEMPO_SYNC_CAPABILITY: u8 = 2;
pub(crate) const BEAT_CONTROL_CAPABILITY: u8 = 4;
pub(crate) const PERSIST_CAPABILITY: u8 = 8;
const WAVE_CAPABILITY: u8 = 16;
const KEY_CAPABILITY: u8 = 32;
pub(crate) const NUDGE_CAPABILITY: u8 = 64;
/// Malformed hello replies in a row before the link gives up.
const BAD_HELLO_RETRIES: u32 = 5;
const MAX_DRIVES: usize = 8;
const NAME_UNITS: usize = 32;
const DRIVE_BYTES: usize = 4 + NAME_UNITS * 2;
const LIST_BYTES: usize = 4 + MAX_DRIVES * DRIVE_BYTES;
const COMPUTER_DRIVE: u8 = 1;
const LIVE_LIST: u16 = 1;
const SHARED_METADATA: u8 = 2;
const CAN_EJECT: u8 = 4;
const PEER_WAVEFORM: u8 = 8;
const MAX_TRANSFER: u32 = u16::MAX as u32 * SECTOR as u32;
const EIO: u32 = 5;
/// Longest pause inside a write's data before the request is asked for again.
const DATA_GAP: Duration = Duration::from_millis(500);

type Overlay = HashMap<u64, [u8; SECTOR as usize]>;

pub(crate) struct Export {
    name: String,
    backing: Backing,
    /// Byte offset of the FAT partition in the image.
    base: u64,
    sectors: u64,
    metadata: Mutex<Metadata>,
    /// The folder behind the volume, when there is one: a served folder or a
    /// stick's mount point. Only these can be offered to LAN players.
    root: Option<PathBuf>,
    /// The whole disk behind a stick that USB STOP can eject.
    disk: Option<String>,
}

enum Backing {
    Image {
        file: File,
        path: PathBuf,
        writable: bool,
    },
    #[cfg(target_os = "macos")]
    Usb {
        volume: crate::volumes::Volume,
        path: PathBuf,
    },
    /// A FAT32 volume synthesized from files (a folder, or a LAN player's stick).
    Virtual(VirtualFat),
    /// A stick the deck cannot read itself (exFAT, Mac OS Extended): its files
    /// are served as a synthesized FAT32 volume, and cues and History are
    /// written through the mount.
    Mounted {
        volume: crate::volumes::Volume,
        path: PathBuf,
        fat: VirtualFat,
    },
}

/// The Histories this bridge run has written, by drive name, newest last.
static RECENT_HISTORY: Mutex<Vec<(String, pdb::Session)>> = Mutex::new(Vec::new());

/// A drive that was unplugged during the set goes on in the History it already
/// has, instead of starting another one.
fn earlier_history<F: PdbFile + ?Sized>(drive: &str, file: &F) -> pdb::Session {
    let recent = RECENT_HISTORY.lock().unwrap();
    recent
        .iter()
        .rev()
        .find(|(name, known)| name == drive && pdb::ends_with(file, known).unwrap_or(false))
        .map(|(_, known)| known.clone())
        .unwrap_or_default()
}

impl Export {
    fn open(path: &Path, name: Option<&str>) -> io::Result<Self> {
        if path.is_dir() {
            return Self::folder(path, name);
        }
        let (file, writable) = match OpenOptions::new().read(true).write(true).open(path) {
            Ok(file) => (file, true),
            Err(error) => match File::open(path) {
                Ok(file) => (file, false),
                Err(_) => return Err(error),
            },
        };
        let len = file.metadata()?.len();
        let mut sector0 = [0; SECTOR as usize];
        file.read_exact_at(&mut sector0, 0)?;
        let base = partition_start(&sector0) * SECTOR;
        if base >= len {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "partition starts past the image end",
            ));
        }
        let name = match name {
            Some(name) => name.to_owned(),
            None => fat_label(&file, base).unwrap_or_else(|| {
                path.file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("USB DRIVE")
                    .to_owned()
            }),
        };
        println!(
            "Serving {name}: {} sectors of {} (partition at byte {base})",
            (len - base) / SECTOR,
            path.display()
        );
        if !writable {
            eprintln!(
                "Serving {name}: source is read-only; cue edits and History stay in bridge memory"
            );
        }
        let export = Self {
            name,
            backing: Backing::Image {
                file,
                path: path.to_owned(),
                writable,
            },
            base,
            sectors: (len - base) / SECTOR,
            metadata: Mutex::default(),
            root: None,
            disk: None,
        };
        if writable {
            export.reserve_history();
        }
        Ok(export)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn usb(volume: crate::volumes::Volume, name: String, size: u64) -> io::Result<Self> {
        let mut boot = [0; SECTOR as usize];
        volume.open()?.read_exact_at(&mut boot, 0)?;
        if !matches!(boot[0], 0xeb | 0xe9)
            || u16::from_le_bytes([boot[11], boot[12]]) as u64 != SECTOR
            || boot[510..] != [0x55, 0xaa]
        {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "expected a 512-byte-sector FAT volume",
            ));
        }
        let path = volume.path.clone();
        let export = Self {
            name,
            root: Some(path.clone()),
            backing: Backing::Usb { volume, path },
            base: 0,
            sectors: size / SECTOR,
            metadata: Mutex::default(),
            disk: None,
        };
        export.reserve_history();
        Ok(export)
    }

    /// Serve a mounted stick from its files as a FAT32 volume: on macOS one
    /// the deck cannot read itself (exFAT, Mac OS Extended), elsewhere any.
    /// History pages are reserved before the files are listed, so the sizes
    /// the deck sees already include them.
    pub(crate) fn mounted(
        volume: crate::volumes::Volume,
        name: String,
        kind: &str,
    ) -> io::Result<Self> {
        let path = volume.path.clone();
        volume.check()?;
        let mut metadata = Metadata::default();
        let reserved = PDB_PATHS.iter().find_map(|relative| {
            let mut file = OpenOptions::new().read(true).write(true).open(path.join(relative)).ok()?;
            Some(pdb::reserve(&mut file).inspect(|_| {
                metadata.history_session = earlier_history(&name, &file);
            }))
        });
        match reserved {
            Some(Ok(true)) => println!("{name}: reserved export.pdb pages for the set's History"),
            Some(Ok(false)) => {}
            Some(Err(error)) => eprintln!("{name}: History will not be saved: {error}"),
            None => eprintln!("{name}: History will not be saved: export.pdb is not writable"),
        }
        let (source, files) = vfat::Folder::scan(&path)?;
        let fat = VirtualFat::new(&path_label(&path), &files, Box::new(source));
        println!("Serving {name}: {} files of a {kind} stick as FAT32", fat.file_count());
        Ok(Self {
            name,
            base: 0,
            sectors: fat.sectors(),
            root: Some(path.clone()),
            disk: volume.disk().map(str::to_owned),
            backing: Backing::Mounted { volume, path, fat },
            metadata: Mutex::new(metadata),
        })
    }

    /// Serve a folder holding an export as a read-only FAT32 volume.
    fn folder(path: &Path, name: Option<&str>) -> io::Result<Self> {
        let (source, files) = vfat::Folder::scan(path)?;
        let name = name.map(str::to_owned).unwrap_or_else(|| {
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("FOLDER")
                .to_owned()
        });
        if !files.iter().any(|file| {
            PDB_PATHS
                .iter()
                .any(|pdb| file.path[1..].eq_ignore_ascii_case(pdb))
        }) {
            eprintln!("Serving {name}: {} has no rekordbox export.pdb", path.display());
        }
        let mut export =
            Self::synthesized(name, VirtualFat::new(&path_label(path), &files, Box::new(source)));
        export.root = Some(path.to_owned());
        println!(
            "Serving {}: {} files of {} as a read-only volume",
            export.name,
            export.file_count(),
            path.display()
        );
        Ok(export)
    }

    pub(crate) fn synthesized(name: String, fat: VirtualFat) -> Self {
        Self {
            name,
            base: 0,
            sectors: fat.sectors(),
            backing: Backing::Virtual(fat),
            metadata: Mutex::default(),
            root: None,
            disk: None,
        }
    }

    fn file_count(&self) -> usize {
        match &self.backing {
            Backing::Virtual(fat) => fat.file_count(),
            Backing::Mounted { fat, .. } => fat.file_count(),
            _ => 0,
        }
    }

    /// Run `edit` on the export's rekordbox database, written in place.
    fn with_pdb<T>(&self, edit: impl FnOnce(&mut dyn PdbFile) -> io::Result<T>) -> io::Result<T> {
        match &self.backing {
            Backing::Image {
                path: image,
                writable: true,
                ..
            } => {
                let file = OpenOptions::new().read(true).write(true).open(image)?;
                let device = FileDevice::new(file, self.base, self.sectors * SECTOR)?;
                let volume = fat::Volume::new(device)?;
                let mut error = None;
                for path in PDB_PATHS {
                    match volume.open_pdb(path) {
                        Ok(file) => return edit(&mut ImagePdb { volume, file }),
                        Err(e) => error = Some(e),
                    }
                }
                Err(error.unwrap())
            }
            Backing::Image {
                writable: false, ..
            }
            | Backing::Virtual(_) => Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "source is read-only",
            )),
            #[cfg(target_os = "macos")]
            Backing::Usb { volume, path } => {
                volume.check()?;
                let mut error = None;
                for relative in PDB_PATHS {
                    // Never create or truncate: pages are written in place.
                    match OpenOptions::new().read(true).write(true).open(path.join(relative)) {
                        Ok(mut file) => return edit(&mut file),
                        Err(e) => error = Some(e),
                    }
                }
                Err(error.unwrap())
            }
            Backing::Mounted { volume, path, fat } => {
                volume.check()?;
                let mut error = None;
                for relative in PDB_PATHS {
                    match OpenOptions::new().read(true).write(true).open(path.join(relative)) {
                        Ok(mut file) => {
                            let before = file.metadata()?.len();
                            let result = edit(&mut file);
                            // Pages were reserved before the deck saw the
                            // file; a later growth must still fit its clusters.
                            let after = file.metadata()?.len();
                            if after != before {
                                fat.resize(relative, after)?;
                            }
                            return result;
                        }
                        Err(e) => error = Some(e),
                    }
                }
                Err(error.unwrap())
            }
        }
    }

    /// Grow `export.pdb` before any deck mounts it, so History pages already
    /// lie inside the file and later writes never move a FAT cluster.
    fn reserve_history(&self) {
        let reserved = self.with_pdb(|file| {
            let grown = pdb::reserve(file)?;
            self.metadata.lock().unwrap().history_session = earlier_history(&self.name, file);
            Ok(grown)
        });
        match reserved {
            Ok(true) => println!("{}: reserved export.pdb pages for the set's History", self.name),
            Ok(false) => {}
            Err(error) => eprintln!("{}: History will not be saved: {error}", self.name),
        }
    }

    /// Append the plays not yet saved to this bridge run's History playlist.
    pub(crate) fn save_history(&self, metadata: &mut Metadata, player: &str) {
        if metadata.history_saved >= metadata.history.len() {
            return;
        }
        let pending = metadata.history[metadata.history_saved..].to_vec();
        let mut session = metadata.history_session.clone();
        match self.with_pdb(|file| pdb::append_history(file, &mut session, &pending)) {
            Ok(()) => {
                let mut recent = RECENT_HISTORY.lock().unwrap();
                recent.retain(|(name, known)| {
                    name != &self.name || known.playlist != session.playlist
                });
                recent.push((self.name.clone(), session.clone()));
                metadata.history_saved = metadata.history.len();
                metadata.history_reported = false;
                if let Some((_, playlist)) = &session.playlist {
                    println!(
                        "{}: {playlist} entry {} is track {} from {player}",
                        self.name,
                        session.entries,
                        pending.last().unwrap()
                    );
                }
                metadata.history_session = session;
            }
            Err(error) => {
                if !metadata.history_reported {
                    eprintln!(
                        "{}: cannot save History to export.pdb: {error}; \
                         the set's History stays in bridge memory",
                        self.name
                    );
                    metadata.history_reported = true;
                }
            }
        }
    }

    fn read(&self, sector: u64, buf: &mut [u8], overlay: Option<&Overlay>) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        let raw;
        let file: &dyn fat::BlockDevice = match &self.backing {
            Backing::Image { file, .. } => file,
            #[cfg(target_os = "macos")]
            Backing::Usb { volume, .. } => {
                raw = volume.open()?;
                &raw
            }
            Backing::Virtual(fat) => fat,
            Backing::Mounted { fat, .. } => fat,
        };
        let Some(overlay) = overlay else {
            return file.read_at(self.base + sector * SECTOR, buf);
        };
        let width = SECTOR as usize;
        let mut start = 0;
        for (i, n) in (sector..).take(buf.len() / width).enumerate() {
            let Some(data) = overlay.get(&n) else {
                continue;
            };
            if start < i {
                file.read_at(
                    self.base + (sector + start as u64) * SECTOR,
                    &mut buf[start * width..i * width],
                )?;
            }
            buf[i * width..(i + 1) * width].copy_from_slice(data);
            start = i + 1;
        }
        if start * width < buf.len() {
            file.read_at(
                self.base + (sector + start as u64) * SECTOR,
                &mut buf[start * width..],
            )?;
        }
        Ok(())
    }

    pub(crate) fn write_cues(&self, path: &str, cues: &[[u32; 7]]) -> io::Result<()> {
        let relative = fat::relative_path(path)?;
        match &self.backing {
            Backing::Image {
                path: image,
                writable: true,
                ..
            } => {
                let file = OpenOptions::new().read(true).write(true).open(image)?;
                let device = FileDevice::new(file, self.base, self.sectors * SECTOR)?;
                let volume = fat::Volume::new(device)?;
                let current = volume.read_file(&relative)?;
                let next = anlz::rewrite_memory_cues(&current, cues)?;
                if next != current {
                    volume.write_file(&relative, &next)?;
                }
                Ok(())
            }
            Backing::Image {
                writable: false, ..
            }
            | Backing::Virtual(_) => Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "source is read-only",
            )),
            #[cfg(target_os = "macos")]
            Backing::Usb { volume, path } => {
                volume.check()?;
                let target = path.join(&relative);
                let current = std::fs::read(&target)?;
                let next = anlz::rewrite_memory_cues(&current, cues)?;
                if next != current {
                    write_mount(&target, &next)?;
                }
                Ok(())
            }
            Backing::Mounted { volume, path, fat } => {
                volume.check()?;
                let target = path.join(&relative);
                let current = std::fs::read(&target)?;
                let next = anlz::rewrite_memory_cues(&current, cues)?;
                if next != current {
                    if next.len() as u64 > fat.capacity(&relative)? {
                        return Err(io::Error::new(
                            ErrorKind::StorageFull,
                            "the new cues do not fit the file's room on the served volume",
                        ));
                    }
                    write_mount(&target, &next)?;
                    fat.resize(&relative, next.len() as u64)?;
                }
                Ok(())
            }
        }
    }

    pub(crate) fn flush_pending(&self, metadata: &mut Metadata, name: &str) {
        let Some((track, path)) = metadata.pending.clone() else {
            return;
        };
        let cues = metadata.cue_list(track);
        match self.write_cues(&path, &cues) {
            Ok(()) => {
                metadata.pending = None;
                metadata.pending_reported = false;
            }
            Err(error) => {
                if !metadata.pending_reported {
                    eprintln!("{name}: cannot save cues to {path}: {error}");
                    metadata.pending_reported = true;
                }
            }
        }
    }
}

pub(crate) const PDB_PATHS: [&str; 2] = ["PIONEER/rekordbox/export.pdb", ".PIONEER/rekordbox/export.pdb"];

fn path_label(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_uppercase()
}

/// A plain file read as a block device, for [`Export::read`].
impl fat::BlockDevice for File {
    fn len(&self) -> u64 {
        self.metadata().map_or(0, |meta| meta.len())
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.read_exact_at(buf, offset)
    }
    fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.write_all_at(buf, offset)
    }
    fn sync(&self) -> io::Result<()> {
        self.sync_all()
    }
}

struct ImagePdb {
    volume: fat::Volume<FileDevice>,
    file: fat::FatFile,
}

impl PdbFile for ImagePdb {
    fn len(&self) -> u64 {
        self.file.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.volume.read_file_at(&self.file, offset, buf)
    }
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.volume.write_file_at(&self.file, offset, data)
    }
    fn extend(&mut self, len: u64) -> io::Result<()> {
        self.volume.extend_file(&mut self.file, len)
    }
    fn sync(&self) -> io::Result<()> {
        self.volume.sync()
    }
}

impl PdbFile for File {
    fn len(&self) -> u64 {
        self.metadata().map_or(0, |metadata| metadata.len())
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.read_exact_at(buf, offset)
    }
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.write_all_at(data, offset)
    }
    fn extend(&mut self, len: u64) -> io::Result<()> {
        self.set_len(len)
    }
    fn sync(&self) -> io::Result<()> {
        self.sync_all()
    }
}

fn write_mount(target: &Path, data: &[u8]) -> io::Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "ANLZ path has no parent"))?;
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("ANLZ0000.DAT");
    let temp = parent.join(format!(".{name}.{}.usbdjlink-tmp", std::process::id()));
    let result = (|| {
        let mut file = File::create(&temp)?;
        file.write_all(data)?;
        file.sync_all()?;
        std::fs::rename(&temp, target)?;
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn label_text(bytes: &[u8]) -> Option<String> {
    let label = String::from_utf8_lossy(bytes);
    let label = label.trim_matches([' ', '\0']);
    (!label.is_empty() && label != "NO NAME").then(|| label.to_owned())
}

fn fat_label(file: &File, base: u64) -> Option<String> {
    let mut boot = [0; SECTOR as usize];
    file.read_exact_at(&mut boot, base).ok()?;
    let word = |offset| u16::from_le_bytes([boot[offset], boot[offset + 1]]) as u64;
    let long =
        |offset: usize| u32::from_le_bytes(boot[offset..offset + 4].try_into().unwrap()) as u64;
    if boot[510..] != [0x55, 0xaa] || word(11) != SECTOR {
        return None;
    }
    let root_entries = word(17);
    let fat32 = root_entries == 0;
    let fat_start = word(14);
    let fat_size = if fat32 { long(36) } else { word(22) };
    let root_start = fat_start + u64::from(boot[16]) * fat_size;
    let label_offset = if fat32 { 66 } else { 38 };
    let boot_label = matches!(boot[label_offset], 0x29)
        .then(|| label_text(&boot[label_offset + 5..label_offset + 16]))
        .flatten();
    let mut cluster = if fat32 { long(44) } else { 0 };
    let cluster_sectors = u64::from(boot[13]);
    let mut seen = HashSet::new();
    let mut sector = [0; SECTOR as usize];
    loop {
        let (first, count) = if fat32 {
            if !(2..0x0fff_fff0).contains(&cluster)
                || cluster * 4 + 4 > fat_size * SECTOR
                || !cluster_sectors.is_power_of_two()
                || !seen.insert(cluster)
            {
                break;
            }
            (
                root_start + (cluster - 2) * cluster_sectors,
                cluster_sectors,
            )
        } else {
            (root_start, (root_entries * 32).div_ceil(SECTOR))
        };
        for lba in first..first + count {
            if file
                .read_exact_at(&mut sector, base + lba * SECTOR)
                .is_err()
            {
                return boot_label;
            }
            for entry in sector.chunks_exact(32) {
                match entry[0] {
                    0 => return boot_label,
                    0xe5 => continue,
                    _ if entry[11] == 8 => return label_text(&entry[..11]).or(boot_label),
                    _ => {}
                }
            }
        }
        if !fat32 {
            break;
        }
        let mut next = [0; 4];
        if file
            .read_exact_at(&mut next, base + fat_start * SECTOR + cluster * 4)
            .is_err()
        {
            break;
        }
        cluster = u64::from(u32::from_le_bytes(next) & 0x0fff_ffff);
    }
    boot_label
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) enum VolumeChange {
    Mounted(String, Export),
    Unmounted(String),
}

/// How an eject went, as the deck is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Ejected {
    Busy = 1,
    /// Every mount of the stick is gone, or (to EJECT_ASK) it may be ejected.
    Done = 2,
    InUse = 3,
    Failed = 4,
    Unsupported = 5,
}

/// Asks the volume watcher to unmount a whole disk and to say how it went.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) struct Eject {
    pub(crate) disk: String,
    pub(crate) done: std::sync::mpsc::Sender<Ejected>,
}

struct Ejection {
    result: Ejected,
    done: Receiver<Ejected>,
}

struct Drives {
    exports: BTreeMap<u16, Arc<Export>>,
    volumes: HashMap<String, u16>,
    next_id: Option<u16>,
    changes: Option<Receiver<VolumeChange>>,
    live: bool,
    /// Where ejects go; none where the bridge cannot unmount a stick.
    ejector: Option<std::sync::mpsc::Sender<Eject>>,
    ejections: HashMap<u16, Ejection>,
    /// The drive each deck last used, and when.
    uses: HashMap<String, (u16, Instant)>,
}

impl Drives {
    fn new(
        exports: Vec<Export>,
        changes: Option<Receiver<VolumeChange>>,
        ejector: Option<std::sync::mpsc::Sender<Eject>>,
    ) -> Self {
        Self {
            ejector,
            ejections: HashMap::new(),
            uses: HashMap::new(),
            next_id: Some(exports.len() as u16 + 1),
            exports: (1..).zip(exports.into_iter().map(Arc::new)).collect(),
            volumes: HashMap::new(),
            live: changes.is_some(),
            changes,
        }
    }

    /// The key of a drive in the list, by the ID decks use for it.
    fn key(&self, id: u16) -> Arc<str> {
        let device = self.volumes.iter().find(|(_, &volume)| volume == id);
        device.map_or_else(|| drive_key(id).into(), |(device, _)| device.as_str().into())
    }

    fn remove(&mut self, device: &str) {
        if let Some(id) = self.volumes.remove(device) {
            if let Some(export) = self.exports.remove(&id) {
                println!("Drive removed: {} ({device})", export.name);
            }
        }
    }

    fn eject(&mut self, id: u16, player: &str, now: bool) -> Ejected {
        if let Some(ejection) = self.ejections.get_mut(&id) {
            if ejection.result == Ejected::Busy {
                use std::sync::mpsc::TryRecvError;
                match ejection.done.try_recv() {
                    Ok(result) => ejection.result = result,
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => ejection.result = Ejected::Failed,
                }
            }
            return ejection.result;
        }
        let Some(export) = self.exports.get(&id) else {
            return Ejected::Failed;
        };
        let (Some(ejector), Some(disk)) = (&self.ejector, &export.disk) else {
            return Ejected::Unsupported;
        };
        // A stick can hold more than one export, one to a partition.
        let on_disk: Vec<u16> = self
            .exports
            .iter()
            .filter(|(_, export)| export.disk.as_ref() == Some(disk))
            .map(|(&id, _)| id)
            .collect();
        if let Some((other, _)) = self.uses.iter().find(|(other, (drive, at))| {
            other.as_str() != player && on_disk.contains(drive) && at.elapsed() < IN_USE
        }) {
            println!("{player}: {} is not ejected, {other} is using it", export.name);
            return Ejected::InUse;
        }
        if !now {
            return Ejected::Done;
        }
        println!("{player}: ejecting {}", export.name);
        let (disk, ejector) = (disk.clone(), ejector.clone());
        // Saves come first: once asked, the watcher can unmount at any moment.
        // Dropping an export closes its files, so the stick can be unmounted.
        for id in on_disk {
            if let Some(export) = self.exports.remove(&id) {
                export.flush_pending(&mut export.metadata.lock().unwrap(), player);
            }
        }
        let (done, result) = std::sync::mpsc::channel();
        // If the watcher is gone, `result` disconnects, which reads as failed.
        let _ = ejector.send(Eject { disk, done });
        self.ejections.insert(
            id,
            Ejection {
                result: Ejected::Busy,
                done: result,
            },
        );
        Ejected::Busy
    }

    fn refresh(&mut self) {
        use std::sync::mpsc::TryRecvError;
        while let Some(changes) = &self.changes {
            match changes.try_recv() {
                Ok(VolumeChange::Mounted(device, export)) => {
                    self.remove(&device);
                    // A stale deck request must never reach a different stick.
                    let Some(id) = self.next_id else {
                        eprintln!("Drive {device}: bridge session ran out of source IDs");
                        continue;
                    };
                    self.next_id = id.checked_add(1);
                    println!("Drive available: {} ({device})", export.name);
                    self.volumes.insert(device, id);
                    self.exports.insert(id, Arc::new(export));
                }
                Ok(VolumeChange::Unmounted(device)) => self.remove(&device),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.changes = None;
                    for (_, id) in self.volumes.drain() {
                        self.exports.remove(&id);
                    }
                    eprintln!("Drive detection stopped");
                }
            }
        }
    }
}

fn catalogue(drives: &Drives, extended: bool) -> [u8; LIST_BYTES] {
    let mut list = [0; LIST_BYTES];
    list[1] = SHARED_METADATA
        | PEER_WAVEFORM
        | if drives.live { LIVE_LIST as u8 } else { 0 }
        | if drives.ejector.is_some() { CAN_EJECT } else { 0 };
    let visible = drives
        .exports
        .iter()
        .filter(|&(&id, _)| extended || id <= u8::MAX.into())
        .take(MAX_DRIVES);
    for (index, (&id, export)) in visible.enumerate() {
        list[0] += 1;
        let start = 4 + index * DRIVE_BYTES;
        list[start] = COMPUTER_DRIVE;
        let [high, low] = id.to_be_bytes();
        list[start + 1] = low;
        list[start + 2] = high;
        let mut dest = list[start + 4..start + DRIVE_BYTES].chunks_exact_mut(2);
        for ch in export
            .name
            .chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch })
        {
            if dest.len() < ch.len_utf16() {
                break;
            }
            for word in ch.encode_utf16(&mut [0; 2]) {
                dest.next().unwrap().copy_from_slice(&word.to_be_bytes());
            }
        }
    }
    list
}

/// The first partition's start when sector 0 is an MBR rather than a FAT boot sector.
fn partition_start(sector0: &[u8]) -> u64 {
    let boot_sector = matches!(sector0[0], 0xeb | 0xe9) && sector0[11..13] == [0x00, 0x02];
    if boot_sector || sector0[510..512] != [0x55, 0xaa] {
        return 0;
    }
    u64::from(u32::from_le_bytes(sector0[454..458].try_into().unwrap()))
}

struct Request {
    kind: u16,
    drive: u16,
    handle: u64,
    offset: u64,
    length: u32,
}

pub(crate) struct Endpoints {
    pub(crate) bulk_in: u8,
    pub(crate) bulk_out: u8,
}

/// What the link needs from the way to the deck.
///
/// Errors: `ConnectionAborted` when the deck is gone, `Other` when it stalls the
/// hello (not ready), `TimedOut` when nothing came, `Interrupted` when the link
/// must say hello again.
pub(crate) trait Transport {
    /// Forget what the deck sent so far, ready for a hello.
    fn reset(&self) -> io::Result<()>;
    /// A control IN request on EP0.
    fn control_in(&self, setup: [u8; 8], deadline: Instant) -> io::Result<Vec<u8>>;
    /// One phase sample, with a shorter deadline on the physical USB bus.
    fn phase_exchange(&self, setup: [u8; 8]) -> io::Result<Vec<u8>> {
        self.control_in(setup, Instant::now() + Duration::from_millis(30))
    }
    /// One exchange of the decks' places in their tracks.
    fn wave_exchange(&self, setup: [u8; 8]) -> io::Result<Vec<u8>> {
        self.control_in(setup, Instant::now() + Duration::from_millis(30))
    }
    /// One exchange of the decks' keys.
    fn key_exchange(&self, setup: [u8; 8]) -> io::Result<Vec<u8>> {
        self.control_in(setup, Instant::now() + Duration::from_millis(30))
    }
    /// After the hello: take bulk IN packets from now on.
    fn start(&self, endpoints: &Endpoints) -> io::Result<()>;
    /// The next bulk IN packet.
    fn bulk_packet(&self, deadline: Instant) -> io::Result<Vec<u8>>;
    /// A whole reply to the bulk OUT endpoint.
    fn send(&self, endpoint: u8, data: &[u8]) -> io::Result<()>;
}

/// Bulk OUT datagram payload: the relay's buffer holds 1024 bytes.
const CHUNK: usize = 1024;

impl Transport for Relay<'_> {
    fn reset(&self) -> io::Result<()> {
        // The relay delivers bulk IN packets whether asked or not; keep the ones
        // that come during the hello, which makes the deck post its request again.
        self.watch_bulk_in(0x85);
        Ok(())
    }

    fn control_in(&self, setup: [u8; 8], deadline: Instant) -> io::Result<Vec<u8>> {
        self.control_matching(setup, &[], deadline, |data| {
            !phase::is_reply(data)
                && !wave::is_reply(data)
                && !key::is_reply(data)
                && (setup[1] != HELLO[1] || !data.starts_with(b"UDJS"))
        })
    }

    fn phase_exchange(&self, setup: [u8; 8]) -> io::Result<Vec<u8>> {
        // QEMU schedules each stage in guest time. A slow guest can return the
        // previous request after the bridge has already sent the next one.
        self.control_matching(
            setup,
            &[],
            Instant::now() + Duration::from_millis(100),
            |data| phase::matches_reply(setup, data),
        )
    }

    fn wave_exchange(&self, setup: [u8; 8]) -> io::Result<Vec<u8>> {
        self.control_matching(
            setup,
            &[],
            Instant::now() + Duration::from_millis(100),
            |data| wave::matches_reply(setup, data),
        )
    }

    fn key_exchange(&self, setup: [u8; 8]) -> io::Result<Vec<u8>> {
        self.control_matching(
            setup,
            &[],
            Instant::now() + Duration::from_millis(100),
            |data| key::matches_reply(setup, data),
        )
    }

    fn start(&self, endpoints: &Endpoints) -> io::Result<()> {
        if endpoints.bulk_in != 0x85 {
            self.watch_bulk_in(endpoints.bulk_in);
        }
        Ok(())
    }

    fn bulk_packet(&self, deadline: Instant) -> io::Result<Vec<u8>> {
        Relay::bulk_packet(self, deadline)
    }

    fn send(&self, endpoint: u8, data: &[u8]) -> io::Result<()> {
        // The relay hands the deck one datagram per millisecond tick, in order.
        for chunk in data.chunks(CHUNK) {
            Relay::send(self, endpoint, chunk)?;
        }
        Ok(())
    }
}

fn parse_hello(reply: &[u8]) -> io::Result<(u8, Endpoints)> {
    match reply {
        [m0, m1, m2, m3, version @ (1 | 2), bulk_in, bulk_out, ..]
            if [*m0, *m1, *m2, *m3] == *HELLO_MAGIC
                && bulk_in & 0x80 != 0
                && bulk_out & 0x80 == 0 =>
        {
            Ok((
                *version,
                Endpoints {
                    bulk_in: *bulk_in,
                    bulk_out: *bulk_out,
                },
            ))
        }
        _ => Err(io::Error::new(
            ErrorKind::InvalidData,
            "unsupported usbb_link hello",
        )),
    }
}

fn parse_request(packet: &[u8]) -> io::Result<Request> {
    if packet.len() != 28 {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("link request packet of {} bytes", packet.len()),
        ));
    }
    let be32 = |i: usize| u32::from_be_bytes(packet[i..i + 4].try_into().unwrap());
    let be64 = |i: usize| u64::from_be_bytes(packet[i..i + 8].try_into().unwrap());
    match be32(0) {
        REQUEST_MAGIC => Ok(Request {
            kind: u16::from_be_bytes([packet[6], packet[7]]),
            drive: u16::from_be_bytes([packet[4], packet[5]]),
            handle: be64(8),
            offset: be64(16),
            length: be32(24),
        }),
        magic => Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("unexpected link request magic 0x{magic:08x}"),
        )),
    }
}

#[derive(Default)]
struct Stats {
    reads: u64,
    read_bytes: u64,
    writes: u64,
    write_bytes: u64,
    errors: u64,
    resends: u64,
}

struct Player<'a> {
    name: &'a str,
    hello_setup: [u8; 8],
    overlays: HashMap<u16, Overlay>,
    last_metadata_edit: u32,
    persist_cap: bool,
    /// The track the deck last said it has loaded.
    loaded: Option<phase::Loaded>,
    stats: Stats,
    reported: Instant,
}

impl<'a> Player<'a> {
    fn new(name: &'a str) -> Self {
        // Keep the handshake ID during transport retries. A new player session
        // tells the firmware to discard any mount backed by an old overlay.
        let mut hello_setup = HELLO;
        let session = RandomState::new().hash_one(std::process::id()) as u32;
        hello_setup[2..6].copy_from_slice(&session.to_le_bytes());
        Self {
            name,
            hello_setup,
            overlays: HashMap::new(),
            last_metadata_edit: 0,
            persist_cap: false,
            loaded: None,
            stats: Stats::default(),
            reported: Instant::now(),
        }
    }
}

fn reply(
    link: &impl Transport,
    ep: &Endpoints,
    handle: u64,
    error: u32,
    data: &[u8],
) -> io::Result<()> {
    let mut stream = Vec::with_capacity(16 + data.len());
    stream.extend(REPLY_MAGIC.to_be_bytes());
    stream.extend(error.to_be_bytes());
    stream.extend(handle.to_be_bytes());
    stream.extend_from_slice(data);
    link.send(ep.bulk_out, &stream)
}

fn serve_request(
    relay: &impl Transport,
    ep: &Endpoints,
    version: u8,
    drives: &Mutex<Drives>,
    waves: &wave::Session<'_>,
    request: Request,
    player: &mut Player<'_>,
) -> io::Result<()> {
    if request.length > MAX_TRANSFER {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "link request exceeds transfer limit",
        ));
    }
    let stats = &mut player.stats;
    let name = player.name;
    let mut write_data = Vec::new();
    if matches!(request.kind, CMD_WRITE | CMD_METADATA | CMD_WAVE_PUT) {
        // Consume the payload even for invalid writes. The shared catalogue is
        // only consulted once all packets arrive, so ejections can proceed.
        write_data.reserve_exact(request.length as usize);
        while write_data.len() < request.length as usize {
            let packet = match relay.bulk_packet(Instant::now() + DATA_GAP) {
                Err(error) if error.kind() == ErrorKind::TimedOut => {
                    stats.resends += 1;
                    return Err(io::Error::new(
                        ErrorKind::Interrupted,
                        "write data stopped short",
                    ));
                }
                packet => packet?,
            };
            if packet.is_empty() || write_data.len() + packet.len() > request.length as usize {
                stats.resends += 1;
                return Err(io::Error::new(
                    ErrorKind::Interrupted,
                    format!(
                        "write data from the deck does not match its request \
                         ({} of {} bytes, then a {}-byte packet)",
                        write_data.len(),
                        request.length,
                        packet.len()
                    ),
                ));
            }
            write_data.extend_from_slice(&packet);
        }
    }
    if request.kind == CMD_WAVE_PUT {
        let error = if waves.put(request.offset, &write_data) { 0 } else { EIO };
        return reply(relay, ep, request.handle, error, &[]);
    }
    if request.kind == CMD_WAVE_GET {
        return match waves.get(request.drive, request.offset, request.length as usize) {
            Some(data) => reply(relay, ep, request.handle, 0, &data),
            None => reply(relay, ep, request.handle, EIO, &[]),
        };
    }
    let drive = match (version, request.drive) {
        (1, 0) => 1,
        (2, drive) => drive,
        _ => 0,
    };
    let export = {
        let mut drives = drives.lock().unwrap();
        drives.refresh();
        player
            .overlays
            .retain(|id, _| drives.exports.contains_key(id));
        if request.kind == CMD_LIST
            && version == 2
            && (request.drive == 0 || (request.drive == LIVE_LIST && drives.live))
            && request.offset == 0
            && request.length as usize == LIST_BYTES
        {
            let list = catalogue(&drives, request.drive == LIVE_LIST);
            drop(drives);
            return reply(relay, ep, request.handle, 0, &list);
        }
        if request.kind == CMD_EJECT
            && version == 2
            && matches!(request.offset, EJECT_ASK | EJECT_NOW)
            && request.length == 4
        {
            let result = drives.eject(drive, name, request.offset == EJECT_NOW);
            drop(drives);
            return reply(relay, ep, request.handle, 0, &(result as u32).to_be_bytes());
        }
        if matches!(request.kind, CMD_READ | CMD_WRITE | CMD_METADATA) {
            drives.uses.insert(name.to_owned(), (drive, Instant::now()));
        }
        if request.kind == CMD_METADATA {
            // The exchange opens with the rekordbox ID of the loaded track.
            player.loaded = write_data
                .first_chunk()
                .map(|id| u32::from_be_bytes(*id))
                .filter(|id| !matches!(id, 0 | &u32::MAX))
                .map(|id| phase::Loaded { drive: drives.key(drive), id });
        }
        // Release the catalogue before reading the backing or talking to USB.
        drives.exports.get(&drive).cloned()
    };
    let aligned =
        request.offset.is_multiple_of(SECTOR) && u64::from(request.length).is_multiple_of(SECTOR);
    let first = request.offset / SECTOR;
    if request.kind == CMD_METADATA {
        let data = <&[u8; metadata::BYTES]>::try_from(write_data.as_slice());
        let (Some(export), Ok(data)) = (export.filter(|_| version == 2 && aligned), data) else {
            return reply(relay, ep, request.handle, EIO, &[]);
        };
        let cursor = usize::try_from(first).unwrap_or(usize::MAX);
        let path = metadata::path(data);
        let mut metadata = export.metadata.lock().unwrap();
        export.flush_pending(&mut metadata, name);
        let (response, applied) = metadata.exchange(cursor, data, &mut player.last_metadata_edit);
        if applied.is_some_and(|applied| applied.operation == RECORD_HISTORY) {
            export.save_history(&mut metadata, name);
        } else if let Some(applied) =
            applied.filter(|applied| matches!(applied.operation, TAG_ADD | TAG_REMOVE))
        {
            println!(
                "{}: Tag List {} track {} from {name} ({} tracks)",
                export.name,
                if applied.operation == TAG_ADD { "adds" } else { "removes" },
                applied.track,
                metadata.tags.len()
            );
        } else if let Some(applied) = applied {
            if player.persist_cap {
                match path {
                    Some(path) => {
                        let cues = metadata.cue_list(applied.track);
                        match export.write_cues(&path, &cues) {
                            Ok(()) => {
                                if metadata
                                    .pending
                                    .as_ref()
                                    .is_some_and(|(track, _)| *track == applied.track)
                                {
                                    metadata.pending = None;
                                    metadata.pending_reported = false;
                                }
                            }
                            Err(error) => {
                                let same = metadata.pending.as_ref()
                                    == Some(&(applied.track, path.clone()));
                                if !same || !metadata.pending_reported {
                                    eprintln!(
                                        "{name}: cannot save cue edit {} for track {} to \
                                         {path}: {error}",
                                        applied.operation, applied.track
                                    );
                                    metadata.pending_reported = true;
                                }
                                metadata.pending = Some((applied.track, path));
                            }
                        }
                    }
                    None => {
                        if !metadata.pending_reported {
                            eprintln!(
                                "{name}: no ANLZ path for the cue edit; shared but not saved"
                            );
                            metadata.pending_reported = true;
                        }
                    }
                }
            }
        }
        drop(metadata);
        return reply(relay, ep, request.handle, 0, &response);
    }
    let count = u64::from(request.length) / SECTOR;
    let in_range = aligned
        && first
            .checked_add(count)
            .is_some_and(|end| export.as_ref().is_some_and(|export| end <= export.sectors));
    if std::env::var_os("USBDJLINK_TRACE").is_some() {
        eprintln!("{name}: trace kind {} drive {drive} sector {first} count {count}", request.kind);
    }
    match request.kind {
        CMD_READ => {
            stats.reads += 1;
            if !in_range {
                stats.errors += 1;
                eprintln!(
                    "{name}: read outside export {} at sector {first} ({count} sectors)",
                    request.drive
                );
                return reply(relay, ep, request.handle, EIO, &[]);
            }
            let mut data = vec![0; request.length as usize];
            let export = export.unwrap();
            if let Err(error) = export.read(first, &mut data, player.overlays.get(&drive)) {
                stats.errors += 1;
                eprintln!("{name}: cannot read {}: {error}", export.name);
                return reply(relay, ep, request.handle, EIO, &[]);
            }
            stats.read_bytes += data.len() as u64;
            reply(relay, ep, request.handle, 0, &data)
        }
        CMD_WRITE => {
            stats.writes += 1;
            if !in_range {
                stats.errors += 1;
                eprintln!(
                    "{name}: write outside export {} at sector {first} ({count} sectors)",
                    request.drive
                );
                return reply(relay, ep, request.handle, EIO, &[]);
            }
            let overlay = player.overlays.entry(drive).or_default();
            for (i, sector) in write_data.chunks_exact(SECTOR as usize).enumerate() {
                overlay.insert(first + i as u64, sector.try_into().unwrap());
            }
            stats.write_bytes += u64::from(request.length);
            reply(relay, ep, request.handle, 0, &[])
        }
        _ => {
            stats.errors += 1;
            reply(relay, ep, request.handle, EIO, &[])
        }
    }
}

fn open_exports(paths: &[(&Path, Option<&str>)], live: bool) -> io::Result<Vec<Export>> {
    if paths.len() > MAX_DRIVES || (paths.is_empty() && !live) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("expected 1 to {MAX_DRIVES} export images"),
        ));
    }
    paths
        .iter()
        .map(|(path, name)| Export::open(path, *name))
        .collect()
}

/// The key of a drive that is there from the start, by its place in the list.
/// Drives that come and go have the device name they arrive with.
fn drive_key(id: u16) -> String {
    format!("drive {id}")
}

/// Merge the sources of drives that come and go: computer sticks and LAN players.
/// With `--lan-serve`, the drives that have a folder behind them, `exports` and
/// sticks alike, are also offered to the LAN players.
fn volume_changes(
    exports: &[Export],
    auto_usb: bool,
    lan: Lan,
    peers: &Arc<Peers>,
) -> io::Result<(Option<Receiver<VolumeChange>>, Option<std::sync::mpsc::Sender<Eject>>)> {
    if !auto_usb && !lan.enabled() {
        return Ok((None, None));
    }
    let mut ejector = None;
    let (sender, changes) = std::sync::mpsc::channel();
    let offers = if lan.enabled() {
        crate::lan::watch(lan, sender.clone(), Arc::clone(peers))?
    } else {
        None
    };
    if let Some(offers) = &offers {
        for (index, export) in exports.iter().enumerate() {
            if let Some(root) = &export.root {
                offers.mount(drive_key(index as u16 + 1), &export.name, root);
            }
        }
    }
    if auto_usb {
        let (usb, eject) = crate::volumes::watch()?;
        ejector = eject;
            std::thread::Builder::new()
                .name("usb volumes".into())
                .spawn(move || {
                    for change in usb {
                        if let Some(offers) = &offers {
                            match &change {
                                VolumeChange::Mounted(device, export) => match &export.root {
                                    Some(root) => offers.mount(device.clone(), &export.name, root),
                                    None => offers.unmount(device.clone()),
                                },
                                VolumeChange::Unmounted(device) => offers.unmount(device.clone()),
                            }
                        }
                        if sender.send(change).is_err() {
                            break;
                        }
                    }
                })?;
    }
    Ok((Some(changes), ejector))
}

type Lan = crate::lan::Options;

/// Serve exports to a deck in the emulator, through the relay on this UDP port.
pub fn serve(
    paths: &[(&Path, Option<&str>)],
    ports: &[u16],
    auto_usb: bool,
    lan: Lan,
) -> io::Result<()> {
    let exports = open_exports(paths, auto_usb || lan.enabled())?;
    let peers = Arc::new(Peers::default());
    let (changes, ejector) = volume_changes(&exports, auto_usb, lan, &peers)?;
    let sockets = ports
        .iter()
        .copied()
        .map(listen)
        .collect::<io::Result<Vec<_>>>()?;
    let drives = Arc::new(Mutex::new(Drives::new(exports, changes, ejector)));
    let (done, results) = std::sync::mpsc::channel();
    for socket in sockets {
        let drives = Arc::clone(&drives);
        let peers = Arc::clone(&peers);
        let done = done.clone();
        let name = format!("CDJ-850 relay {}", socket.local_addr()?.port());
        std::thread::Builder::new()
            .name(name.clone())
            .spawn(move || {
                let result = serve_with(&drives, &peers, &name, || {
                    Relay::wait_for_link(&socket, Instant::now() + Duration::from_secs(3600))
                });
                let _ = done.send(result);
            })?;
    }
    drop(done);
    results.recv().map_err(io::Error::other)?
}

/// Test fixture: volumes arrive as `add device label path` and `remove device`
/// lines on stdin, so a host test can exercise hotplug without Disk Arbitration.
/// Debug builds only; release binaries have no `fixture` command.
#[cfg(debug_assertions)]
pub fn fixture(port: u16) -> io::Result<()> {
    use std::io::BufRead;

    let (sender, events) = std::sync::mpsc::channel();
    let mut drives = Drives::new(Vec::new(), Some(events), None);
    drives.next_id = Some(255);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            let mut fields = line.splitn(4, '\t');
            let mode = fields.next().unwrap_or("");
            let device = fields.next().unwrap_or("").to_owned();
            let change = match mode {
                "add" => {
                    let label = fields.next().unwrap_or("");
                    let path = fields.next().unwrap_or("");
                    match Export::open(Path::new(path), Some(label)) {
                        Ok(export) => VolumeChange::Mounted(device, export),
                        Err(error) => {
                            eprintln!("fixture: {path}: {error}");
                            continue;
                        }
                    }
                }
                "remove" => VolumeChange::Unmounted(device),
                _ => continue,
            };
            if sender.send(change).is_err() {
                break;
            }
        }
    });
    let socket = listen(port)?;
    serve_with(&Mutex::new(drives), &Peers::default(), "link", || {
        Relay::wait_for_link(&socket, Instant::now() + Duration::from_secs(120))
    })
}

/// Debug aid: write the volume a folder is served as to a sparse image file,
/// so a host FAT driver can check it. Debug builds only.
#[cfg(debug_assertions)]
pub fn dump_volume(folder: &Path, out: &Path) -> io::Result<()> {
    let export = Export::open(folder, None)?;
    let file = File::create(out)?;
    file.set_len(export.sectors * SECTOR)?;
    let mut buf = vec![0; 2048 * SECTOR as usize];
    let mut sector = 0;
    while sector < export.sectors {
        let count = (export.sectors - sector).min(2048);
        let chunk = &mut buf[..(count * SECTOR) as usize];
        export.read(sector, chunk, None)?;
        for (i, part) in chunk.chunks(SECTOR as usize).enumerate() {
            if part.iter().any(|&b| b != 0) {
                file.write_all_at(part, (sector + i as u64) * SECTOR)?;
            }
        }
        sector += count;
    }
    Ok(())
}

/// Serve the same exports to every deck plugged into this computer's USB.
pub fn serve_usb(paths: &[(&Path, Option<&str>)], auto_usb: bool, lan: Lan) -> io::Result<()> {
    let exports = open_exports(paths, auto_usb || lan.enabled())?;
    let peers = Arc::new(Peers::default());
    let (changes, ejector) = volume_changes(&exports, auto_usb, lan, &peers)?;
    let drives = Arc::new(Mutex::new(Drives::new(exports, changes, ejector)));
    let library = Arc::clone(&drives);
    UsbLink::serve_all(
        || drives.lock().unwrap().refresh(),
        move |link, name| serve_player(link, &library, &peers, &mut Player::new(name)),
    )
}

/// Asks the deck for its link state (usbb_link 1.36 and later; word 14 is
/// the last timeout's request state in 1.36, pipe fixes:resets from 1.37) and logs it,
/// after a transfer stalled. Older builds stall the request; nothing is logged.
fn log_deck_state(relay: &impl Transport, name: &str) {
    const NAMES: [&str; 15] = [
        "pipe4ctr:pipe5ctr",
        "cfifosel:cfifoctr",
        "brdysts:brdyenb",
        "intenb0:intsts0",
        "request",
        "reply",
        "d0fifosel:d1fifosel",
        "hellos",
        "posts",
        "timeouts",
        "bad replies",
        "select misses",
        "receives",
        "pipe fixes:resets",
        "stall pipe5",
    ];
    let setup = [0xc0, 0x5d, 0, 0, 0, 0, 64, 0];
    let Ok(reply) = relay.control_in(setup, Instant::now() + Duration::from_secs(1)) else {
        return;
    };
    if reply.len() < 64 || &reply[..4] != b"UDJS" {
        return;
    }
    let words = reply[4..64]
        .chunks_exact(4)
        .zip(NAMES)
        .map(|(w, name)| format!("{name} {:08x}", u32::from_be_bytes(w.try_into().unwrap())))
        .collect::<Vec<_>>();
    eprintln!("{name}: deck state: {}", words.join(", "));
}

fn serve_with<T: Transport>(
    drives: &Mutex<Drives>,
    peers: &Peers,
    name: &str,
    mut connect: impl FnMut() -> io::Result<T>,
) -> io::Result<()> {
    let mut player = Player::new(name);
    loop {
        let relay = connect()?;
        match serve_player(&relay, drives, peers, &mut player) {
            Err(error) if error.kind() == ErrorKind::ConnectionAborted => {
                println!("CDJ-850 detached; waiting for it again");
            }
            result => return result,
        }
    }
}

fn serve_player(
    relay: &impl Transport,
    drives: &Mutex<Drives>,
    peers: &Peers,
    player: &mut Player<'_>,
) -> io::Result<()> {
    let name = player.name;
    let session_id = u32::from_le_bytes(player.hello_setup[2..6].try_into().unwrap());
    let mut phase = phase::Session::new(peers, session_id);
    let mut waves = wave::Session::new(peers, phase.id());
    let mut keys = key::Session::new(peers, phase.id());
    let mut stalled_hello = false;
    let mut resuming_write = false;
    let reads_at_attach = player.stats.reads;
    'attached: loop {
        let mut bad_hellos = 0;
        let (version, ep, caps) = loop {
            // The hello also makes the deck send a pending request again.
            let hello = relay.reset().and_then(|()| {
                relay.control_in(player.hello_setup, Instant::now() + Duration::from_secs(10))
            });
            match hello {
                Ok(reply) => match parse_hello(&reply) {
                    Ok((version, ep)) => {
                        let caps = reply.get(7).copied().unwrap_or(0);
                        break (version, ep, if version == 2 { caps } else { 0 });
                    }
                    // Seen once right after the computer configured the deck.
                    Err(error) if bad_hellos < BAD_HELLO_RETRIES => {
                        bad_hellos += 1;
                        eprintln!(
                            "{name}: {error} ({} bytes: {:02x?}), saying hello again",
                            reply.len(),
                            &reply[..reply.len().min(8)]
                        );
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    Err(error) => {
                        return Err(io::Error::new(
                            error.kind(),
                            format!("{error}: {:02x?}", &reply[..reply.len().min(8)]),
                        ));
                    }
                },
                // A stall: the firmware without the mod, or not ready yet.
                Err(error) if error.kind() == ErrorKind::Other => {
                    if !stalled_hello {
                        eprintln!("{name}: no hello yet ({error}), still trying");
                        stalled_hello = true;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(error) => return Err(error),
            }
        };
        relay.start(&ep)?;
        let phase_enabled = caps & PHASE_CAPABILITY != 0;
        player.persist_cap = caps & PERSIST_CAPABILITY != 0;
        println!(
            "{name}: hello from usbb_link, bulk IN 0x{:02x}, bulk OUT 0x{:02x}{}",
            ep.bulk_in,
            ep.bulk_out,
            if caps & PERSIST_CAPABILITY != 0 {
                ", cue persistence"
            } else {
                ""
            }
        );
        let mut next_phase = Instant::now() + phase::INTERVAL;
        let mut refresh_at = Instant::now() + Duration::from_secs(5);
        loop {
            // A deck cannot publish a link clock until it has mounted an
            // export. Leave EP0 free while the deck opens the drive list.
            let poll_phase = phase_enabled && player.stats.reads != reads_at_attach;
            let deadline = if poll_phase {
                next_phase.min(refresh_at)
            } else {
                refresh_at
            };
            let result = match relay.bulk_packet(deadline) {
                Ok(packet) => match parse_request(&packet) {
                    Ok(request) => {
                        resuming_write = false;
                        serve_request(relay, &ep, version, drives, &waves, request, player)
                    }
                    // The hello resets the deck's pipes, but any already sent
                    // write fragments can still arrive before the new header.
                    Err(_) if resuming_write => Ok(()),
                    Err(error) => Err(error),
                },
                Err(error) if error.kind() == ErrorKind::TimedOut => Ok(()),
                Err(error) => Err(error),
            };
            match result {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::Interrupted => {
                    eprintln!("{name}: {error}, saying hello again");
                    resuming_write = true;
                    log_deck_state(relay, name);
                    continue 'attached;
                }
                Err(error) => return Err(error),
            }
            if poll_phase && Instant::now() >= next_phase {
                next_phase = Instant::now() + phase::INTERVAL;
                phase.set_loaded(player.loaded.as_ref());
                phase.poll(relay, caps)?;
                if caps & WAVE_CAPABILITY != 0 {
                    waves.poll(relay)?;
                }
                if caps & KEY_CAPABILITY != 0 {
                    keys.poll(relay)?;
                }
            }
            if Instant::now() >= refresh_at {
                refresh_at = Instant::now() + Duration::from_secs(5);
                drives.lock().unwrap().refresh();
            }
            if player.reported.elapsed() >= Duration::from_secs(5) {
                player.reported = Instant::now();
                let stats = &player.stats;
                println!(
                        "{name}: {} reads ({} KiB), {} writes ({} KiB), {} errors, {} resends, {} sectors in the overlay",
                        stats.reads,
                        stats.read_bytes / 1024,
                        stats.writes,
                        stats.write_bytes / 1024,
                        stats.errors,
                        stats.resends,
                        player.overlays.values().map(HashMap::len).sum::<usize>()
                    );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn players_share_the_export_with_independent_io_and_overlays() {
        use std::sync::mpsc::{channel, sync_channel, RecvTimeoutError, Sender, SyncSender};

        struct TestLink {
            requests: Receiver<Vec<u8>>,
            ready: Sender<()>,
            replies: SyncSender<Vec<u8>>,
        }

        impl Transport for TestLink {
            fn reset(&self) -> io::Result<()> {
                Ok(())
            }

            fn control_in(&self, _: [u8; 8], _: Instant) -> io::Result<Vec<u8>> {
                Ok(b"UDJL\x02\x85\x04".to_vec())
            }

            fn start(&self, _: &Endpoints) -> io::Result<()> {
                Ok(())
            }

            fn bulk_packet(&self, deadline: Instant) -> io::Result<Vec<u8>> {
                self.requests
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .map_err(|error| match error {
                        RecvTimeoutError::Timeout => ErrorKind::TimedOut.into(),
                        RecvTimeoutError::Disconnected => ErrorKind::ConnectionAborted.into(),
                    })
            }

            fn send(&self, _: u8, data: &[u8]) -> io::Result<()> {
                self.ready
                    .send(())
                    .map_err(|_| ErrorKind::ConnectionAborted)?;
                self.replies
                    .send(data.to_vec())
                    .map_err(|_| ErrorKind::ConnectionAborted.into())
            }
        }

        struct TestDeck {
            requests: Sender<Vec<u8>>,
            ready: Receiver<()>,
            replies: Receiver<Vec<u8>>,
        }

        impl TestDeck {
            fn request(&self, kind: u16, drive: u16, length: usize, payload: &[u8]) {
                let mut packet = Vec::new();
                packet.extend(REQUEST_MAGIC.to_be_bytes());
                packet.extend(drive.to_be_bytes());
                packet.extend(kind.to_be_bytes());
                packet.extend(1u64.to_be_bytes()); // Same handle on both decks.
                packet.extend(0u64.to_be_bytes()); // Sector zero.
                packet.extend((length as u32).to_be_bytes());
                self.requests.send(packet).unwrap();
                if !payload.is_empty() {
                    self.requests.send(payload.to_vec()).unwrap();
                }
                self.ready.recv_timeout(Duration::from_secs(2)).unwrap();
            }

            fn reply(&self) -> Vec<u8> {
                let reply = self.replies.recv_timeout(Duration::from_secs(2)).unwrap();
                assert_eq!(&reply[..4], &REPLY_MAGIC.to_be_bytes());
                assert_eq!(&reply[4..8], &[0; 4]);
                assert_eq!(&reply[8..16], &1u64.to_be_bytes());
                reply[16..].to_vec()
            }

            fn metadata(&self, drive: u16, words: &[u32]) -> Vec<u32> {
                let mut payload = [0; metadata::BYTES];
                for (bytes, word) in payload.chunks_exact_mut(4).zip(words) {
                    bytes.copy_from_slice(&word.to_be_bytes());
                }
                self.request(CMD_METADATA, drive, payload.len(), &payload);
                self.reply()
                    .chunks_exact(4)
                    .map(|bytes| u32::from_be_bytes(bytes.try_into().unwrap()))
                    .collect()
            }
        }

        let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md"));
        let export = Export::open(path, Some("Shared library")).unwrap();
        let mut original = [0; SECTOR as usize];
        export.read(0, &mut original, None).unwrap();
        let other = Export::open(path, Some("Separate library")).unwrap();
        let drives = &Mutex::new(Drives::new(vec![export, other], None, None));
        let peers = &Peers::default();
        let sector = SECTOR as usize;

        std::thread::scope(|scope| {
            let connect = |name| {
                let (requests, incoming) = channel();
                let (outgoing, replies) = sync_channel(0);
                let (ready_signal, ready) = channel();
                scope.spawn(move || {
                    let link = TestLink {
                        requests: incoming,
                        replies: outgoing,
                        ready: ready_signal,
                    };
                    let result = serve_player(&link, drives, peers, &mut Player::new(name));
                    assert_eq!(result.unwrap_err().kind(), ErrorKind::ConnectionAborted);
                });
                TestDeck {
                    requests,
                    ready,
                    replies,
                }
            };

            let first = connect("first player");
            first.request(CMD_LIST, 0, LIST_BYTES, &[]);
            let list = first.reply();
            let second = connect("second player");
            second.request(CMD_LIST, 0, LIST_BYTES, &[]);
            assert_eq!(second.reply(), list);
            assert_ne!(list[1] & 2, 0);

            let track = 42;
            assert_eq!(&first.metadata(1, &[track, 1, 1, track])[..2], &[1, track]);
            assert_eq!(&second.metadata(1, &[track])[..2], &[1, track]);
            assert_eq!(&second.metadata(2, &[track])[..19], &[0; 19]);

            let save = [track, 2, 2, track, 1, 500, 700, 4, 5, 6, 7, 0];
            first.metadata(1, &save);
            let snapshot = second.metadata(1, &[track]);
            assert_ne!(snapshot[17], 0);
            assert_eq!(&snapshot[18..26], &[1, 1, 500, 700, 4, 5, 6, 7]);
            let delete = [track, 1, 3, track, 1, 500, 700, 4, 5, 6, 7, 0];
            second.metadata(1, &delete);
            let after_retry = first.metadata(1, &save);
            assert_ne!(after_retry[17], snapshot[17]);
            assert_eq!(after_retry[18], 0);

            first.request(CMD_READ, 1, sector, &[]); // Leave this reply waiting on USB.
            second.request(CMD_READ, 1, sector, &[]);
            assert_eq!(second.reply(), original);
            assert_eq!(first.reply(), original);

            first.request(CMD_WRITE, 1, sector, &vec![7; sector]);
            assert!(first.reply().is_empty());
            first.request(CMD_READ, 1, sector, &[]);
            assert_eq!(first.reply(), vec![7; sector]);
            drop(first);

            second.request(CMD_READ, 1, sector, &[]);
            assert_eq!(second.reply(), original);
            let reconnected = connect("first player");
            reconnected.request(CMD_READ, 1, sector, &[]);
            assert_eq!(reconnected.reply(), original);
            assert_eq!(reconnected.metadata(1, &[track]), after_retry);
        });
    }

    #[test]
    fn hotplug_keeps_source_ids_bound_to_the_original_volume() {
        fn export(name: &str) -> Export {
            Export {
                name: name.into(),
                backing: Backing::Image {
                    file: File::open(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap(),
                    path: PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")),
                    writable: false,
                },
                base: 0,
                sectors: 1,
                metadata: Mutex::default(),
                root: None,
                disk: None,
            }
        }

        let (sender, events) = std::sync::mpsc::channel();
        let mut drives = Drives::new(vec![export("Image")], Some(events), None);
        drives.next_id = Some(255);
        sender
            .send(VolumeChange::Mounted("disk4s1".into(), export("First")))
            .unwrap();
        sender
            .send(VolumeChange::Mounted("disk5s1".into(), export("Second")))
            .unwrap();
        drives.refresh();
        assert_eq!(&catalogue(&drives, false)[..4], &[2, 11, 0, 0]);
        let list = catalogue(&drives, true);
        assert_eq!(list[0], 3);
        let second = 4 + 2 * DRIVE_BYTES;
        assert_eq!(&list[second..second + 3], &[COMPUTER_DRIVE, 0, 1]);
        sender
            .send(VolumeChange::Unmounted("disk4s1".into()))
            .unwrap();
        sender
            .send(VolumeChange::Mounted(
                "disk4s1".into(),
                export("Replacement"),
            ))
            .unwrap();
        drives.refresh();
        assert!(!drives.exports.contains_key(&255));
        assert_eq!(drives.exports[&256].name, "Second");
        assert_eq!(drives.exports[&257].name, "Replacement");

        drop(sender);
        drives.refresh();
        assert_eq!(drives.exports.keys().copied().collect::<Vec<_>>(), vec![1]);
    }

    #[test]
    fn eject_refuses_a_drive_in_use_and_takes_the_whole_disk_out() {
        fn stick(name: &str, disk: Option<&str>) -> Export {
            let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
            let mut export = Export::open(path, Some(name)).unwrap();
            export.disk = disk.map(str::to_owned);
            export
        }

        let exports = || vec![stick("One", Some("sda")), stick("Two", Some("sda")), stick("Image", None)];
        let mut without = Drives::new(exports(), None, None);
        assert_eq!(catalogue(&without, true)[1] & CAN_EJECT, 0);
        assert_eq!(without.eject(1, "A", false), Ejected::Unsupported);

        let (ejector, requests) = std::sync::mpsc::channel();
        let mut drives = Drives::new(exports(), None, Some(ejector));
        assert_ne!(catalogue(&drives, true)[1] & CAN_EJECT, 0);
        assert_eq!(drives.eject(3, "A", true), Ejected::Unsupported);
        assert_eq!(drives.eject(9, "A", true), Ejected::Failed);

        // Deck B plays from the same stick's other partition.
        drives.uses.insert("A".into(), (1, Instant::now()));
        drives.uses.insert("B".into(), (2, Instant::now()));
        assert_eq!(drives.eject(1, "A", false), Ejected::InUse);
        assert_eq!(drives.eject(1, "A", true), Ejected::InUse);
        assert!(requests.try_recv().is_err());
        assert_eq!(drives.exports.len(), 3);

        // B moved to another drive. Asking changes nothing yet.
        drives.uses.insert("B".into(), (3, Instant::now()));
        assert_eq!(drives.eject(1, "A", false), Ejected::Done);
        assert_eq!(drives.exports.len(), 3);
        assert_eq!(drives.eject(1, "A", true), Ejected::Busy);
        assert_eq!(drives.exports.keys().copied().collect::<Vec<_>>(), [3]);
        assert_eq!(drives.eject(1, "A", true), Ejected::Busy);
        let request = requests.try_recv().unwrap();
        assert_eq!(request.disk, "sda");
        assert!(requests.try_recv().is_err(), "one request for repeated asks");
        request.done.send(Ejected::Done).unwrap();
        drop(request);
        assert_eq!(drives.eject(1, "A", true), Ejected::Done);
        assert_eq!(drives.eject(1, "A", true), Ejected::Done);
    }

    #[test]
    fn partition_start_skips_an_mbr_only() {
        let mut mbr = [0u8; 512];
        mbr[454..458].copy_from_slice(&63u32.to_le_bytes());
        mbr[510..512].copy_from_slice(&[0x55, 0xaa]);
        assert_eq!(partition_start(&mbr), 63);

        let mut boot = mbr;
        boot[0] = 0xeb;
        boot[11..13].copy_from_slice(&[0x00, 0x02]);
        assert_eq!(partition_start(&boot), 0);
        assert_eq!(partition_start(&[0u8; 512]), 0);
    }

    #[test]
    fn parse_request_reads_the_nbd_header() {
        let mut packet = [0u8; 28];
        assert!(parse_request(&packet).is_err());
        packet[0..4].copy_from_slice(&REQUEST_MAGIC.to_be_bytes());
        packet[4..6].copy_from_slice(&2u16.to_be_bytes());
        packet[6..8].copy_from_slice(&CMD_WRITE.to_be_bytes());
        packet[8..16].copy_from_slice(&7u64.to_be_bytes());
        packet[16..24].copy_from_slice(&(3 * SECTOR).to_be_bytes());
        packet[24..28].copy_from_slice(&1024u32.to_be_bytes());
        let request = parse_request(&packet).unwrap();
        assert_eq!(
            (
                request.kind,
                request.drive,
                request.handle,
                request.offset,
                request.length
            ),
            (CMD_WRITE, 2, 7, 3 * SECTOR, 1024)
        );
        packet[0] = 0x11;
        assert!(parse_request(&packet).is_err());
        assert!(parse_request(&[0u8; 64]).is_err());
    }

    #[test]
    fn parse_hello_takes_the_endpoints() {
        let mut hello = [0u8; 64];
        hello[..7].copy_from_slice(b"UDJL\x01\x85\x04");
        let (_, ep) = parse_hello(&hello).unwrap();
        assert_eq!((ep.bulk_in, ep.bulk_out), (0x85, 0x04));
        hello[4] = 2;
        assert_eq!(parse_hello(&hello).unwrap().0, 2);
        hello[4] = 3;
        assert!(parse_hello(&hello).is_err());
    }

    #[test]
    fn image_export_write_cues_updates_the_anlz() {
        let path = std::env::temp_dir().join(format!(
            "usbdjlink-image-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, crate::fat::tests::sample_anlz_image()).unwrap();
        let export = Export::open(&path, Some("Persist test")).unwrap();
        export
            .write_cues(
                "C:/PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT",
                &[[0, 100, 0, 0, 0, 0, 0]],
            )
            .unwrap();
        let device =
            crate::fat::FileDevice::new(File::open(&path).unwrap(), 0, 4 * 1024 * 1024).unwrap();
        let volume = fat::Volume::new(device).unwrap();
        let data = volume
            .read_file("PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT")
            .unwrap();
        assert_eq!(&data[..4], b"PMAI");
        assert_eq!(&data[28..32], b"PCOB");
        assert_eq!(u16::from_be_bytes(data[46..48].try_into().unwrap()), 1);
        assert_eq!(
            u32::from_be_bytes(data[8..12].try_into().unwrap()),
            data.len() as u32
        );
        std::fs::remove_file(path).unwrap();
    }

    /// A drive that is unplugged and comes back during a set.
    #[test]
    fn a_drive_that_comes_back_goes_on_in_its_history() {
        let dir = std::env::temp_dir().join(format!("usbdjlink-history-{}", std::process::id()));
        let pdb_path = dir.join("export").join(PDB_PATHS[0]);
        std::fs::create_dir_all(pdb_path.parent().unwrap()).unwrap();
        let mut database = pdb::tests::fresh_export();
        database.resize(database.len() + 64 * 4096, 0);
        std::fs::write(&pdb_path, database).unwrap();
        // The folder's own FAT32 volume, as a writable image.
        let folder = Export::open(&dir.join("export"), None).unwrap();
        let mut start = vec![0; 4 << 20];
        folder.read(0, &mut start, None).unwrap();
        let image = dir.join("stick.img");
        std::fs::write(&image, start).unwrap();
        let file = OpenOptions::new().write(true).open(&image).unwrap();
        file.set_len(folder.sectors * SECTOR).unwrap();

        let play = |tracks: &[u32]| {
            let export = Export::open(&image, Some("Came back")).unwrap();
            let mut metadata = export.metadata.lock().unwrap();
            metadata.history = tracks.to_vec();
            export.save_history(&mut metadata, "A");
            assert_eq!(metadata.history_saved, tracks.len());
            let session = metadata.history_session.clone();
            (session.playlist.unwrap().1, session.entries)
        };
        assert_eq!(play(&[5, 9]), ("HISTORY 001".into(), 2));
        assert_eq!(play(&[7]), ("HISTORY 001".into(), 3));
        // As after a restart of the bridge.
        RECENT_HISTORY.lock().unwrap().retain(|(name, _)| name != "Came back");
        assert_eq!(play(&[8]), ("HISTORY 002".into(), 1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Saves cues to a mounted stick (exFAT or Mac OS Extended on macOS) holding the
    /// GRID128 test export, and reads them back as the deck would.
    /// `USBDJLINK_MOUNT=/path/to/mount cargo test -- --ignored mounted_stick`
    #[test]
    #[ignore]
    fn mounted_stick_saves_cues_the_deck_reads_back() {
        struct Served<'a>(&'a Export);
        impl fat::BlockDevice for Served<'_> {
            fn len(&self) -> u64 {
                self.0.sectors * SECTOR
            }
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
                let first = offset / SECTOR;
                let end = (offset + buf.len() as u64).div_ceil(SECTOR);
                let mut data = vec![0; ((end - first) * SECTOR) as usize];
                self.0.read(first, &mut data, None)?;
                let skip = (offset % SECTOR) as usize;
                buf.copy_from_slice(&data[skip..skip + buf.len()]);
                Ok(())
            }
            fn write_at(&self, _: u64, _: &[u8]) -> io::Result<()> {
                unreachable!()
            }
            fn sync(&self) -> io::Result<()> {
                Ok(())
            }
        }
        let mount = PathBuf::from(std::env::var("USBDJLINK_MOUNT").unwrap());
        let volume = crate::volumes::Volume::at(&mount).unwrap();
        let export = Export::mounted(volume, "Mounted test".into(), "test").unwrap();
        let name = "PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT";
        let before = std::fs::read(mount.join(name)).unwrap();
        // Enough cues to cross a 32 KiB cluster boundary when the file is near one.
        let cues: Vec<[u32; 7]> = (0..10).map(|n| [n, 1000 * (n + 1), 0, 0, 0, 0, 0]).collect();
        export.write_cues(&format!("C:/{name}"), &cues).unwrap();
        let on_stick = std::fs::read(mount.join(name)).unwrap();
        assert!(on_stick.len() > before.len());
        let served = fat::Volume::new(Served(&export)).unwrap();
        assert_eq!(served.read_file(name).unwrap(), on_stick);
        export.write_cues(&format!("C:/{name}"), &[]).unwrap();
        let on_stick = std::fs::read(mount.join(name)).unwrap();
        assert_eq!(served.read_file(name).unwrap(), on_stick);
        let pdb = served.read_file("PIONEER/rekordbox/export.pdb").unwrap();
        assert_eq!(pdb, std::fs::read(mount.join("PIONEER/rekordbox/export.pdb")).unwrap());
    }

    #[test]
    fn mount_write_replaces_the_file_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!(
            "usbdjlink-mount-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("ANLZ0000.DAT");
        std::fs::write(&target, b"old").unwrap();
        write_mount(&target, b"new").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().contains("usbdjlink-tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
