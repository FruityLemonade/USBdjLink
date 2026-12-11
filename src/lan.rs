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
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use prolink::consume::nfs::EXPORT_PDB;
use prolink::consume::{Mount, NfsClient, NfsConfig, RemoteFile};
use prolink::serve::{Medium, ServedSlot, VirtualPlayer, VirtualPlayerConfig};
use prolink::{
    BeatPosition, DeviceEvent, DeviceNumber, Discovery, Interface, Monitor, MonitorEvent, Pitch,
    Numbering, Playback, Slot, VirtualCdj, VirtualCdjConfig,
};
use prolink_rekordbox::Library;
use tokio::runtime::Handle;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{mpsc, Mutex, OnceCell};

use crate::phase::{DeckState, LanBeat, Peers};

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
    /// Also be a player: offer the bridge's own drives to the LAN players.
    pub(crate) serve: bool,
    /// Put each connected 850 on the LAN as a player of its own, one address
    /// each, in the order the 850s connect. The addresses must be aliases on
    /// the interface already.
    pub(crate) deck_addresses: Vec<Ipv4Addr>,
}

impl Options {
    pub(crate) fn enabled(&self) -> bool {
        self.interface.is_some()
            || !self.peers.is_empty()
            || self.serve
            || !self.deck_addresses.is_empty()
    }
}

/// A drive the bridge offers to LAN players, or takes back.
enum Offer {
    Mount { key: String, name: String, root: PathBuf },
    Unmount(String),
}

/// Where to send the bridge's drives as they come and go, while serving.
pub(crate) struct Offers(mpsc::UnboundedSender<Offer>);

impl Offers {
    /// Offer the folder behind a drive. `key` names it for [`Self::unmount`].
    pub(crate) fn mount(&self, key: String, name: &str, root: &Path) {
        let _ = self.0.send(Offer::Mount { key, name: name.to_owned(), root: root.to_owned() });
    }

    /// Take a drive back; nothing happens if it was not being served.
    pub(crate) fn unmount(&self, key: String) {
        let _ = self.0.send(Offer::Unmount(key));
    }
}

/// Start watching for player media; changes arrive on `changes`. With
/// [`Options::serve`] the returned [`Offers`] takes the drives to serve.
pub(crate) fn watch(
    options: Options,
    changes: Sender<VolumeChange>,
    decks: Arc<Peers>,
) -> io::Result<Option<Offers>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("lan")
        .enable_all()
        .build()?;
    let interface = match options.interface.as_deref() {
        None if options.serve || !options.deck_addresses.is_empty() => Some(Interface::best_guess().map_err(io::Error::other)?),
        None => None,
        Some("") => Some(Interface::best_guess().map_err(io::Error::other)?),
        Some("lo0" | "lo") => Some(loopback()),
        Some(name) => Some(Interface::named(name).map_err(io::Error::other)?),
    };
    let (offers, offered) = mpsc::unbounded_channel();
    let offered = options.serve.then_some(offered);
    let handle = runtime.handle().clone();
    std::thread::Builder::new().name("lan".into()).spawn(move || {
        runtime.block_on(run(
            handle,
            interface,
            options.peers,
            changes,
            offered,
            decks,
            options.deck_addresses,
        ));
    })?;
    Ok(options.serve.then_some(Offers(offers)))
}

/// The loopback interface, for tests on one host: it has no hardware address,
/// so it gets a locally administered one, and nothing it sends leaves the host.
fn loopback() -> Interface {
    Interface {
        name: if cfg!(target_os = "macos") { "lo0" } else { "lo" }.into(),
        index: 1,
        ip: std::net::Ipv4Addr::LOCALHOST,
        netmask: std::net::Ipv4Addr::new(255, 0, 0, 0),
        mac: prolink::MacAddress([0x02, 0x00, 0x00, 0x00, 0x00, 0x7f]),
    }
}

/// Be a player on `interface` and serve the drives `offered` names, the
/// first two in its USB and SD slots. Real players browse only devices that
/// answer the portmapper on UDP 111, so this needs root.
async fn start_player(
    interface: &Interface,
    offered: mpsc::UnboundedReceiver<Offer>,
) -> Option<Arc<VirtualPlayer>> {
    let config = VirtualPlayerConfig::new(interface.clone());
    let player = match VirtualPlayer::start(config, []).await {
        Ok(player) => Arc::new(player),
        Err(error) => {
            eprintln!("LAN: cannot serve drives to players on {}: {error}", interface.name);
            return None;
        }
    };
    let ports = player.nfs_ports();
    println!(
        "LAN: serving drives as player {} (portmap {}, nfs {}, dbserver {})",
        player.device_number(),
        ports.portmap,
        ports.nfs,
        player.dbserver_port()
    );
    tokio::spawn(serve_offers(Arc::clone(&player), offered));
    Some(player)
}

/// Let the network's tempo master drive the 850s that are in sync (Phase 5d).
///
/// Needs the bridge's own player: who is master is said only in status
/// packets, which players unicast to peers that have announced themselves. The
/// master's beat packets then give its tempo and its place in the bar.
async fn follow_master(interface: Interface, player: Arc<VirtualPlayer>, decks: Arc<Peers>) {
    let monitor = match Monitor::with_status(interface.clone(), player.cdj()).await {
        Ok(monitor) => monitor,
        Err(error) => {
            eprintln!("LAN: cannot watch the tempo master on {}: {error}", interface.name);
            return;
        }
    };
    let ours = player.cdj().number();
    let mut events = monitor.subscribe();
    let mut following: Option<DeviceNumber> = None;
    loop {
        let event = match events.recv().await {
            Ok(event) => event,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => break,
        };
        let master = monitor.tempo_master().filter(|&device| device != ours);
        let beat = match &event {
            MonitorEvent::Beat(state) if Some(state.device) == master => state.beat,
            _ => None,
        };
        if let Some(observed) = beat {
            let bpm = observed.effective_bpm();
            let Some(in_bar) = observed.beat.beat_in_bar.filter(|_| (20.0..=300.0).contains(&bpm))
            else {
                continue;
            };
            if following != master {
                following = master;
                println!(
                    "LAN: player {} is tempo master; decks in sync follow it ({bpm:.2} BPM)",
                    observed.beat.device
                );
            }
            decks.set_lan_master(Some(LanBeat {
                at: Instant::now().checked_sub(observed.age).unwrap_or_else(Instant::now),
                beat_in_bar: in_bar.index(),
                bpm100: (bpm * 100.0).round() as u16,
            }));
            continue;
        }
        let lost = match event {
            MonitorEvent::TempoMaster(_) => following.is_some() && master != following,
            MonitorEvent::Stopped(device) | MonitorEvent::Gone(device) => following == Some(device),
            _ => false,
        };
        if let Some(device) = following.filter(|_| lost) {
            println!("LAN: player {device} stopped leading; the decks keep their own master");
            following = None;
            decks.set_lan_master(None);
        }
    }
}

/// One 850 as a LAN player sees it, in prolink's terms.
///
/// prolink counts beats from the start of a track and takes the bar from that
/// count. The 850 reports only its place in the bar, from its own grid, so this
/// counts whole bars itself: the beat within the bar is the 850's, the bar
/// number is ours.
#[derive(Default)]
pub(crate) struct Announced {
    bars: u32,
    last: Option<u16>,
}

impl Announced {
    const BEAT: u16 = 1024;

    pub(crate) fn playback(&mut self, state: &DeckState) -> Playback {
        let beat = state.phase.map(|phase| {
            // A wrap from the end of a bar to the start; small steps back are
            // jitter or a nudge, not a new bar.
            if self.last.is_some_and(|last| last > phase && last - phase > 2 * Self::BEAT) {
                self.bars = self.bars.saturating_add(1);
            }
            self.last = Some(phase);
            BeatPosition {
                number: self.bars.saturating_mul(4) + u32::from(phase / Self::BEAT) + 1,
                fraction: f64::from(phase % Self::BEAT) / f64::from(Self::BEAT),
            }
        });
        if beat.is_none() {
            self.last = None;
        }
        Playback {
            // The 850 reports its effective tempo only, so the pitch stays at
            // unity and the track tempo carries the fader.
            bpm_centi: state.bpm100,
            pitch: Pitch::UNITY,
            playing: state.playing && beat.is_some(),
            beat,
            scratching: false,
        }
    }

    /// Put the 850's state on its player.
    pub(crate) fn announce(&mut self, cdj: &VirtualCdj, state: &DeckState) {
        cdj.set_playback(self.playback(state));
        cdj.set_synced(state.synced);
        cdj.set_tempo_master(state.master);
    }
}

/// An 850's player on the LAN: its address, and the player once it holds a number.
struct Identity {
    address: Ipv4Addr,
    starting: Option<tokio::task::JoinHandle<prolink::Result<(Discovery, VirtualCdj)>>>,
    player: Option<(Discovery, VirtualCdj)>,
    announced: Announced,
    retry_at: Option<Instant>,
}

/// The interface an 850's player uses: the bridge's, at the 850's alias, with
/// a made-up hardware address of its own. prolink ignores its own hardware
/// address in discovery, so players sharing one would hide each other.
fn alias(interface: &Interface, address: Ipv4Addr) -> Interface {
    let [a, b, c, d] = address.octets();
    Interface {
        ip: address,
        mac: prolink::MacAddress([0x02, 0x85, a, b, c, d]),
        ..interface.clone()
    }
}

async fn start_identity(interface: Interface) -> prolink::Result<(Discovery, VirtualCdj)> {
    let discovery = Discovery::start(interface).await?;
    let config = VirtualCdjConfig {
        name: prolink::DeviceName::new("CDJ-850"),
        numbering: Numbering::Claim { preferred: None },
        ..VirtualCdjConfig::default()
    };
    let cdj = VirtualCdj::observe(&discovery, config).await?;
    Ok((discovery, cdj))
}

/// Put each connected 850 on the network as a player (Phase 5c), and keep its
/// status and beats current from the bridge's phase samples.
async fn announce_decks(interface: Interface, addresses: Vec<Ipv4Addr>, decks: Arc<Peers>) {
    let mut identities: Vec<(u32, Identity)> = Vec::new();
    let mut tick = tokio::time::interval(crate::phase::INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let states = decks.states();
        identities.retain(|(id, identity)| {
            let connected = states.iter().any(|state| state.id == *id);
            if !connected {
                if let Some(starting) = &identity.starting {
                    starting.abort();
                }
                if let Some((_, cdj)) = &identity.player {
                    println!("LAN: an 850 disconnected; player {} leaves the network", cdj.number());
                }
            }
            connected
        });
        for state in &states {
            if identities.iter().any(|(id, _)| *id == state.id) {
                continue;
            }
            let Some(&address) = addresses
                .iter()
                .find(|address| identities.iter().all(|(_, identity)| identity.address != **address))
            else {
                continue; // More 850s than addresses: the rest stay off the LAN.
            };
            identities.push((
                state.id,
                Identity {
                    address,
                    starting: None,
                    player: None,
                    announced: Announced::default(),
                    retry_at: None,
                },
            ));
        }
        let now = Instant::now();
        for (id, identity) in &mut identities {
            if identity.player.is_none() && identity.starting.is_none() {
                if identity.retry_at.is_some_and(|at| now < at) {
                    continue;
                }
                let alias = alias(&interface, identity.address);
                identity.starting = Some(tokio::spawn(start_identity(alias)));
            }
            if identity.starting.as_ref().is_some_and(|starting| starting.is_finished()) {
                match identity.starting.take().unwrap().await {
                    Ok(Ok((discovery, cdj))) => {
                        println!(
                            "LAN: an 850 joins the network as player {} at {}",
                            cdj.number(),
                            identity.address
                        );
                        identity.player = Some((discovery, cdj));
                    }
                    Ok(Err(error)) => {
                        if identity.retry_at.is_none() {
                            eprintln!(
                                "LAN: an 850 cannot join the network at {} (is it an alias on {}?): {error}",
                                identity.address, interface.name
                            );
                        }
                        identity.retry_at = Some(now + RETRY);
                    }
                    Err(_) => identity.retry_at = Some(now + RETRY),
                }
            }
            if let (Some((_, cdj)), Some(state)) =
                (&identity.player, states.iter().find(|state| state.id == *id))
            {
                identity.announced.announce(cdj, state);
            }
        }
    }
}

async fn serve_offers(player: Arc<VirtualPlayer>, mut offered: mpsc::UnboundedReceiver<Offer>) {
    const SERVED: [ServedSlot; 2] = [ServedSlot::USB, ServedSlot::SD];
    let mut slots: [Option<String>; 2] = [None, None];
    while let Some(offer) = offered.recv().await {
        match offer {
            Offer::Mount { key, name, root } => {
                let index = slots
                    .iter()
                    .position(|held| held.as_deref() == Some(key.as_str()))
                    .or_else(|| slots.iter().position(Option::is_none));
                let Some(index) = index else {
                    println!("LAN: {name} is not offered to players: both slots are in use");
                    continue;
                };
                let slot = SERVED[index];
                let opened = tokio::task::spawn_blocking(move || Medium::open(&root, slot)).await;
                let medium = match opened {
                    Ok(Ok(medium)) => medium,
                    Ok(Err(error)) => {
                        eprintln!("LAN: cannot offer {name} to players: {error}");
                        continue;
                    }
                    Err(_) => continue,
                };
                let tracks = medium.track_count();
                match player.mount(Arc::new(medium)) {
                    Ok(()) => {
                        println!(
                            "LAN: players see {name} as {} at PLAYER{} ({tracks} tracks)",
                            slot_name(slot.slot()),
                            player.device_number()
                        );
                        slots[index] = Some(key);
                    }
                    Err(error) => eprintln!("LAN: cannot offer {name} to players: {error}"),
                }
            }
            Offer::Unmount(key) => {
                if let Some(index) = slots.iter().position(|held| held.as_deref() == Some(key.as_str())) {
                    player.unmount(SERVED[index].slot()).await;
                    slots[index] = None;
                    println!("LAN: {key} withdrawn from players");
                }
            }
        }
    }
}

async fn run(
    handle: Handle,
    interface: Option<Interface>,
    peers: Vec<(Ipv4Addr, u16)>,
    changes: Sender<VolumeChange>,
    offered: Option<mpsc::UnboundedReceiver<Offer>>,
    decks: Arc<Peers>,
    deck_addresses: Vec<Ipv4Addr>,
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
    if !deck_addresses.is_empty() {
        tokio::spawn(announce_decks(interface.clone(), deck_addresses, Arc::clone(&decks)));
    }
    // A player of our own already listens on UDP 50000; a second listener
    // would share the port, so read its discovery instead.
    let player = match offered {
        Some(offered) => start_player(&interface, offered).await,
        None => None,
    };
    if let Some(player) = &player {
        tokio::spawn(follow_master(interface.clone(), Arc::clone(player), decks));
    }
    let own;
    let discovery = match &player {
        Some(player) => player.discovery(),
        None => match Discovery::start(interface.clone()).await {
            Ok(discovery) => {
                own = discovery;
                &own
            }
            Err(error) => {
                eprintln!("LAN: cannot listen for players on {}: {error}", interface.name);
                return;
            }
        },
    };
    println!("LAN: listening for players on {} ({})", interface.name, interface.ip);
    let mut events = discovery.subscribe();
    let mut followed: HashMap<Ipv4Addr, tokio::task::JoinHandle<()>> = HashMap::new();
    let start = |followed: &mut HashMap<_, _>, device: &prolink::Device| {
        // Our own player is on the network too; its drives are already ours.
        if !device.number.is_player() || followed.contains_key(&device.ip) || device.ip == interface.ip {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn state(phase: Option<u16>) -> DeckState {
        DeckState {
            id: 7,
            playing: true,
            synced: true,
            master: false,
            bpm100: phase.map(|_| 12450),
            phase,
        }
    }

    #[test]
    fn an_850s_bar_phase_becomes_a_beat_count_on_its_own_grid() {
        let mut deck = Announced::default();
        let playback = deck.playback(&state(Some(2048 + 256)));
        assert_eq!(playback.beat, Some(BeatPosition { number: 3, fraction: 0.25 }));
        assert_eq!(playback.beat.unwrap().in_bar().get(), 3);
        assert_eq!(playback.bpm_centi, Some(12450));
        assert_eq!(playback.pitch, Pitch::UNITY);
        assert!(playback.playing);

        // A nudge back is not a new bar; the wrap after beat 4 is.
        assert_eq!(deck.playback(&state(Some(2040))).beat.unwrap().number, 2);
        assert_eq!(deck.playback(&state(Some(4000))).beat.unwrap().number, 4);
        let next = deck.playback(&state(Some(10))).beat.unwrap();
        assert_eq!((next.number, next.in_bar().get()), (5, 1));
    }

    #[test]
    fn an_850_without_a_fresh_clock_is_not_playing_on_the_lan() {
        let mut deck = Announced::default();
        deck.playback(&state(Some(4000)));
        let playback = deck.playback(&state(None));
        assert_eq!((playback.beat, playback.bpm_centi, playback.playing), (None, None, false));
        // After a gap a low phase is a fresh start, not a wrapped bar.
        assert_eq!(deck.playback(&state(Some(10))).beat.unwrap().number, 1);
    }
}
