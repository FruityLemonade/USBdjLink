// SPDX-License-Identifier: GPL-2.0-or-later
//! Media in Pro DJ Link players on the LAN, served to the 850 as drives.
//!
//! Players export their USB and SD slots over NFSv2 to the link-local subnet,
//! so reading them needs no announcement (the [prolink] crate documents the
//! quirks). For each slot holding a rekordbox export the bridge reads
//! `export.pdb`, lists the files the library names (audio, analysis, artwork),
//! looks up their sizes, and presents them as a read-only FAT32 volume
//! ([`crate::vfat`]). Data clusters are read from the player on demand.
//!
//! A deck cannot list a player's directories (it answers `READDIR` with
//! `PROC_UNAVAIL`), which is why the file list comes from the database.
//!
//! [prolink]: https://github.com/usr-ein/prolink

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io;
use std::net::Ipv4Addr;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use prolink::consume::nfs::EXPORT_PDB;
use prolink::consume::{Mount, NfsClient, NfsConfig, RemoteFile};
use prolink::{DeviceEvent, Discovery, Interface, Slot};
use prolink_rekordbox::Library;
use tokio::runtime::Handle;
use tokio::sync::{Mutex, OnceCell};

use crate::link::{Export, VolumeChange};
use crate::vfat::{FileSource, SourceFile, VirtualFat};

/// How often a mounted slot is checked for an eject or a new export.
const POLL: Duration = Duration::from_secs(3);
/// How long to wait before retrying a player whose slots could not be read.
const RETRY: Duration = Duration::from_secs(5);
/// Files beside the database that a deck may read when they exist.
const EXTRAS: [&str; 5] = [
    "/PIONEER/rekordbox/exportExt.pdb",
    "/PIONEER/MYSETTING.DAT",
    "/PIONEER/MYSETTING2.DAT",
    "/PIONEER/DJMMYSETTING.DAT",
    "/PIONEER/DEVSETTING.DAT",
];

/// Where to look for players.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Listen for players on this interface (`Some("")` picks one).
    pub(crate) interface: Option<String>,
    /// Players to read without discovery, with their portmapper port.
    pub(crate) peers: Vec<(Ipv4Addr, u16)>,
}

impl Options {
    pub(crate) fn enabled(&self) -> bool {
        self.interface.is_some() || !self.peers.is_empty()
    }
}

/// Start watching for player media; changes arrive on `changes`.
pub(crate) fn watch(options: Options, changes: Sender<VolumeChange>) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("lan")
        .enable_all()
        .build()?;
    let interface = match options.interface.as_deref() {
        None => None,
        Some("") => Some(Interface::best_guess().map_err(io::Error::other)?),
        Some(name) => Some(Interface::named(name).map_err(io::Error::other)?),
    };
    let handle = runtime.handle().clone();
    std::thread::Builder::new().name("lan".into()).spawn(move || {
        runtime.block_on(run(handle, interface, options.peers, changes));
    })?;
    Ok(())
}

async fn run(
    handle: Handle,
    interface: Option<Interface>,
    peers: Vec<(Ipv4Addr, u16)>,
    changes: Sender<VolumeChange>,
) {
    for (ip, portmap) in peers {
        let player = Player {
            ip,
            label: ip.to_string(),
            portmap,
            interface: interface.clone(),
        };
        tokio::spawn(player.follow(handle.clone(), changes.clone()));
    }
    let Some(interface) = interface else {
        std::future::pending::<()>().await;
        return;
    };
    let discovery = match Discovery::start(interface.clone()).await {
        Ok(discovery) => discovery,
        Err(error) => {
            eprintln!("LAN: cannot listen for players on {}: {error}", interface.name);
            return;
        }
    };
    println!("LAN: listening for players on {} ({})", interface.name, interface.ip);
    let mut events = discovery.subscribe();
    let mut followed: HashMap<Ipv4Addr, tokio::task::JoinHandle<()>> = HashMap::new();
    let start = |followed: &mut HashMap<_, _>, device: &prolink::Device| {
        if !device.number.is_player() || followed.contains_key(&device.ip) {
            return;
        }
        println!(
            "LAN: found {} as player {} at {}",
            device.name,
            device.number.get(),
            device.ip
        );
        let player = Player {
            ip: device.ip,
            label: format!("PLAYER{}", device.number.get()),
            portmap: NfsConfig::default().portmap_port,
            interface: Some(interface.clone()),
        };
        followed.insert(device.ip, tokio::spawn(player.follow(handle.clone(), changes.clone())));
    };
    for device in discovery.online() {
        start(&mut followed, &device);
    }
    loop {
        match events.recv().await {
            Ok(DeviceEvent::Found(device) | DeviceEvent::CameBack(device)) => start(&mut followed, &device),
            Ok(DeviceEvent::WentOffline(device) | DeviceEvent::Forgotten(device)) => {
                if let Some(task) = followed.remove(&device.ip) {
                    println!("LAN: player at {} went offline", device.ip);
                    task.abort();
                    for slot in SLOTS {
                        let _ = changes.send(VolumeChange::Unmounted(key(device.ip, slot)));
                    }
                }
            }
            Ok(DeviceEvent::Updated(_)) => {}
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// Size and modification time of `export.pdb`: a change means a new export.
macro_rules! stamp {
    ($attr:expr) => {
        ($attr.size, $attr.mtime_sec, $attr.mtime_usec)
    };
}

const SLOTS: [Slot; 2] = [Slot::USB, Slot::SD];

fn slot_name(slot: Slot) -> &'static str {
    if slot == Slot::SD {
        "SD"
    } else {
        "USB"
    }
}

fn key(ip: Ipv4Addr, slot: Slot) -> String {
    format!("lan:{ip}:{}", slot_name(slot))
}

struct Player {
    ip: Ipv4Addr,
    label: String,
    portmap: u16,
    interface: Option<Interface>,
}

/// What is mounted from one slot, to notice an eject or a new export.
struct Mounted {
    client: Arc<Mutex<NfsClient>>,
    mount: Mount,
    pdb: RemoteFile,
    stamp: (u32, u32, u32),
}

impl Player {
    /// Keep this player's slots in the drive list until the task is aborted.
    async fn follow(self, handle: Handle, changes: Sender<VolumeChange>) {
        let mut mounted: HashMap<Slot, Mounted> = HashMap::new();
        let mut reported = BTreeSet::new();
        loop {
            for slot in SLOTS {
                let key = key(self.ip, slot);
                if let Some(current) = mounted.get(&slot) {
                    let stamp = {
                        let mut client = current.client.lock().await;
                        client.attributes(current.pdb.handle()).await.map(|a| stamp!(a))
                    };
                    match stamp {
                        Ok(stamp) if stamp == current.stamp => continue,
                        Ok(_) => println!("LAN: {} {} has a new export", self.label, slot_name(slot)),
                        Err(_) => println!("LAN: {} {} was removed", self.label, slot_name(slot)),
                    }
                    let gone = mounted.remove(&slot).unwrap();
                    let _ = gone.client.lock().await.unmount(&gone.mount).await;
                    let _ = changes.send(VolumeChange::Unmounted(key.clone()));
                }
                match self.open(slot, handle.clone()).await {
                    Ok((export, state)) => {
                        reported.remove(&key);
                        mounted.insert(slot, state);
                        if changes.send(VolumeChange::Mounted(key, export)).is_err() {
                            return;
                        }
                    }
                    Err(error) => {
                        if reported.insert(key) {
                            println!(
                                "LAN: {} {}: no rekordbox export ({error})",
                                self.label,
                                slot_name(slot)
                            );
                        }
                    }
                }
            }
            let wait = if mounted.is_empty() { RETRY } else { POLL };
            tokio::time::sleep(wait).await;
        }
    }

    async fn open(&self, slot: Slot, handle: Handle) -> io::Result<(Export, Mounted)> {
        let config = NfsConfig {
            portmap_port: self.portmap,
            ..NfsConfig::default()
        };
        let mut client = NfsClient::connect_with(self.ip, self.interface.as_ref(), config)
            .await
            .map_err(io::Error::other)?;
        let mount = client.mount_slot(slot).await.map_err(io::Error::other)?;
        let pdb = client.open(&mount, EXPORT_PDB).await.map_err(io::Error::other)?;
        let attr = client.attributes(pdb.handle()).await.map_err(io::Error::other)?;
        let pdb_stamp = stamp!(attr);
        let data = client.read_file(&pdb).await.map_err(io::Error::other)?;
        let library = Library::parse(&data).map_err(io::Error::other)?;

        let mut wanted = BTreeSet::new();
        for track in library.track_list() {
            wanted.insert(track.file_path.clone());
            if !track.analyze_path.is_empty() {
                wanted.insert(track.analyze_path.clone());
                if let Some((stem, _)) = track.analyze_path.rsplit_once('.') {
                    wanted.insert(format!("{stem}.EXT"));
                    wanted.insert(format!("{stem}.2EX"));
                }
            }
            if !track.artwork_path.is_empty() {
                wanted.insert(track.artwork_path.clone());
            }
        }
        wanted.extend(EXTRAS.iter().map(|path| (*path).to_owned()));
        wanted.retain(|path| !path.is_empty() && path != EXPORT_PDB);

        let mut files = vec![SourceFile {
            path: EXPORT_PDB.to_owned(),
            size: pdb.size(),
        }];
        let mut remote = vec![pdb.clone()];
        let mut missing = 0;
        for path in wanted {
            match client.open(&mount, &path).await {
                Ok(file) => {
                    files.push(SourceFile {
                        path: path.clone(),
                        size: file.size(),
                    });
                    remote.push(file);
                }
                Err(_) => missing += 1,
            }
        }
        let tracks = library.track_list().len();
        let name = format!("{} at {}", slot_name(slot), self.label);
        let client = Arc::new(Mutex::new(client));
        let source = NfsSource {
            handle,
            client: Arc::clone(&client),
            files: Arc::new(remote),
            chunks: Arc::default(),
        };
        let fat = VirtualFat::new(&name, &files, Box::new(source));
        println!(
            "LAN: {name}: {tracks} tracks, {} files ({missing} named files not found)",
            fat.file_count()
        );
        let state = Mounted {
            client,
            mount,
            pdb,
            stamp: pdb_stamp,
        };
        Ok((Export::synthesized(name, fat), state))
    }
}


/// Bytes of a file read from a player at a time, and cached.
const CHUNK: u64 = 16 * 1024;
/// Chunks read ahead of a file the deck reads in order.
const READ_AHEAD: u64 = 4;
/// Chunks kept, the oldest dropped first (2 MiB).
const CACHED_CHUNKS: usize = 128;

type Chunk = Arc<OnceCell<Arc<Vec<u8>>>>;

/// Recently read chunks, by file index and chunk number. A chunk is in the map
/// as soon as someone starts reading it, so a read that wants a chunk being
/// read ahead waits for that read instead of starting another.
#[derive(Default)]
struct Chunks {
    map: HashMap<(usize, u64), Chunk>,
    order: VecDeque<(usize, u64)>,
}

impl Chunks {
    fn entry(&mut self, key: (usize, u64)) -> Chunk {
        if let Some(chunk) = self.map.get(&key) {
            return Arc::clone(chunk);
        }
        while self.order.len() >= CACHED_CHUNKS {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
        let chunk = Chunk::default();
        self.map.insert(key, Arc::clone(&chunk));
        self.order.push_back(key);
        chunk
    }

    fn has(&self, key: (usize, u64)) -> bool {
        self.map.get(&key).is_some_and(|chunk| chunk.initialized())
    }
}

/// Reads a slot's files over NFS for the synthesized volume.
///
/// The deck reads a track 2 to 6 KiB at a time, and every read used to be a
/// round trip to the player. Reads now go by 16 KiB chunks, and once a file is
/// read in order the next chunks are fetched while the deck is still busy
/// with this one.
struct NfsSource {
    handle: Handle,
    client: Arc<Mutex<NfsClient>>,
    files: Arc<Vec<RemoteFile>>,
    chunks: Arc<std::sync::Mutex<Chunks>>,
}

async fn chunk(
    client: Arc<Mutex<NfsClient>>,
    files: Arc<Vec<RemoteFile>>,
    chunks: Arc<std::sync::Mutex<Chunks>>,
    index: usize,
    number: u64,
) -> io::Result<Arc<Vec<u8>>> {
    let cell = chunks.lock().unwrap().entry((index, number));
    let data = cell
        .get_or_try_init(|| async {
            let file = &files[index];
            let offset = number * CHUNK;
            let len = CHUNK.min(file.size().saturating_sub(offset));
            let data = client.lock().await.read_range(file, offset, len).await;
            data.map(Arc::new).map_err(io::Error::other)
        })
        .await?;
    Ok(Arc::clone(data))
}

impl NfsSource {
    fn chunk(&self, index: usize, number: u64) -> impl std::future::Future<Output = io::Result<Arc<Vec<u8>>>> + use<> {
        chunk(
            Arc::clone(&self.client),
            Arc::clone(&self.files),
            Arc::clone(&self.chunks),
            index,
            number,
        )
    }
}

impl FileSource for NfsSource {
    fn read(&self, index: usize, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let file = &self.files[index];
        if buf.is_empty() {
            return Ok(());
        }
        let end = offset + buf.len() as u64;
        if end > file.size() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("{}: read past the end of the file", file.path()),
            ));
        }
        let first = offset / CHUNK;
        let last = (end - 1) / CHUNK;
        let in_order = first > 0 && self.chunks.lock().unwrap().has((index, first - 1));
        self.handle.block_on(async {
            for number in first..=last {
                let data = self.chunk(index, number).await?;
                let start = number * CHUNK;
                let from = offset.max(start);
                let to = end.min(start + CHUNK);
                if data.len() as u64 != CHUNK.min(file.size() - start) {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("{}: short read from the player", file.path()),
                    ));
                }
                buf[(from - offset) as usize..(to - offset) as usize]
                    .copy_from_slice(&data[(from - start) as usize..(to - start) as usize]);
            }
            Ok::<(), io::Error>(())
        })?;
        if in_order {
            let chunks = file.size().div_ceil(CHUNK);
            for number in last + 1..(last + 1 + READ_AHEAD).min(chunks) {
                let read = self.chunk(index, number);
                self.handle.spawn(async move {
                    let _ = read.await;
                });
            }
        }
        Ok(())
    }
}
