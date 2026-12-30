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

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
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
    Numbering, Playback, PlayerState, Slot, VirtualCdj, VirtualCdjConfig,
};
use prolink::monitor::StatusObservation;
use prolink_proto::dbserver::TrackType;
use prolink_proto::status::LoadedTrack;
use prolink_rekordbox::Library;
use tokio::runtime::Handle;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{mpsc, Mutex, OnceCell};

use crate::phase::{DeckState, LanBeat, Loaded, Peers};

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
    if let Some(interface) = &interface {
        check_deck_addresses(interface.ip, &options.deck_addresses)?;
    }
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

/// An 850's address has to be below the computer's own.
///
/// prolink sends an 850's number claims from the computer's address, and hears
/// them itself. Of two players that claim one number the lower address wins, so
/// an 850 with a higher address would lose every number to its own claim.
fn check_deck_addresses(own: Ipv4Addr, decks: &[Ipv4Addr]) -> io::Result<()> {
    match decks.iter().find(|&&address| address > own) {
        Some(address) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("--lan-deck-address {address} has to be lower than this computer's {own}"),
        )),
        None => Ok(()),
    }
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
    served: &Served,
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
    tokio::spawn(serve_offers(Arc::clone(&player), offered, Arc::clone(served)));
    Some(player)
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

}

/// An 850's player on the LAN: its address, and the player once it holds a number.
struct Identity {
    address: Ipv4Addr,
    starting: Option<tokio::task::JoinHandle<prolink::Result<Joined>>>,
    player: Option<Joined>,
    announced: Announced,
    retry_at: Option<Instant>,
    /// When its player named a successor, while it hands the master role over.
    yielding: Option<Instant>,
}

struct Joined {
    discovery: Discovery,
    cdj: VirtualCdj,
    /// What this player hears. Status is unicast, so each player has its own.
    monitor: Monitor,
}

/// How long a player's status counts. It sends one every 200 ms.
const STATUS_FRESH: Duration = Duration::from_secs(1);
/// A master that hands over names its successor at least this long, so that
/// every player sees it: a CDJ-2000NXS lets go 67 to 133 ms after the request.
const YIELD_MIN: Duration = Duration::from_millis(100);
/// How long a successor may take to pick the role up.
const YIELD_MAX: Duration = Duration::from_secs(1);
/// How often a LAN master is asked again while a DJ's claim stands.
const ASK_AGAIN: Duration = Duration::from_millis(300);

/// What the monitors know about the network's other players.
#[derive(Clone, Debug, Default, PartialEq)]
struct Network {
    /// The tempo master, unless it is handing the role to one of ours.
    master: Option<DeviceNumber>,
    /// One of our numbers, named as its successor by a master.
    offered: Option<DeviceNumber>,
    /// A player that plays in sync, and so can take the master role.
    follower: Option<DeviceNumber>,
    /// Whether any other player is there.
    peers: bool,
    /// The master's latest beat.
    beat: Option<LanBeat>,
}

impl Network {
    /// `players` holds what each monitor heard: a player can be in it more than
    /// once. `ours` are the numbers of the bridge's own players, whose packets
    /// come back to it and must not pass for another deck's.
    fn read(players: &[PlayerState], ours: &BTreeSet<DeviceNumber>) -> Self {
        let mut network = Self::default();
        let others = || players.iter().filter(|player| !ours.contains(&player.device));
        let mut latest: BTreeMap<DeviceNumber, StatusObservation> = BTreeMap::new();
        for player in others() {
            let Some(seen) = player.status.filter(|seen| seen.age < STATUS_FRESH) else {
                continue;
            };
            let held = latest.entry(player.device).or_insert(seen);
            if seen.age < held.age {
                *held = seen;
            }
        }
        for (&device, seen) in &latest {
            let status = seen.status;
            network.peers = true;
            let successor = status.yielding_to.filter(|_| status.is_tempo_master);
            if let Some(successor) = successor.filter(|to| ours.contains(to)) {
                network.offered = Some(successor);
            } else if status.is_tempo_master {
                // While one CDJ hands over to another, both claim the role.
                if successor.is_none() || network.master.is_none() {
                    network.master = Some(device);
                }
            } else if status.is_synced && status.is_playing && network.follower.is_none() {
                network.follower = Some(device);
            }
        }
        network.beat = network.master.and_then(|master| {
            let heard = others()
                .filter(|player| player.device == master)
                .filter_map(|player| player.beat)
                .min_by_key(|beat| beat.age)
                .filter(|beat| !beat.is_stale())?;
            let bpm = heard.effective_bpm();
            Some(LanBeat {
                at: Instant::now().checked_sub(heard.age)?,
                beat_in_bar: heard.beat.beat_in_bar?.index(),
                bpm100: (20.0..=300.0).contains(&bpm).then(|| (bpm * 100.0).round() as u16)?,
                player: master.get(),
            })
        });
        network
    }
}

/// What an 850's player does about the master role now.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Role {
    Keep,
    Claim,
    /// Name this player as the successor, and claim until it takes over.
    HandTo(DeviceNumber),
    Drop,
    /// End a handover: the successor has the role, or no longer matters.
    FinishYield,
    /// Nobody took the role up, and the 850 still leads.
    WithdrawOffer,
}

/// Decide the master role of one 850's player. `leads` says whether it should
/// be the network's master, `claims` whether it says so now, `yielding` for how
/// long it has named a successor. `leader` is the number of our player that
/// leads, if one does.
fn role(
    network: &Network,
    leads: bool,
    claims: bool,
    yielding: Option<Duration>,
    leader: Option<DeviceNumber>,
) -> Role {
    if let Some(since) = yielding {
        let taken = network.master.is_some() || (leader.is_some() && !leads);
        return match (taken, leads) {
            (true, _) if since >= YIELD_MIN => Role::FinishYield,
            (false, true) if since >= YIELD_MAX => Role::WithdrawOffer,
            (false, false) if since >= YIELD_MAX => Role::FinishYield,
            _ => Role::Keep,
        };
    }
    match (leads, claims) {
        (true, false) => Role::Claim,
        // Another player just took the role: there is nothing left to hand over.
        (false, true) if network.master.is_some() => Role::Drop,
        (false, true) => leader.or(network.follower).map_or(Role::Drop, Role::HandTo),
        _ => Role::Keep,
    }
}

/// The slots of the bridge's own player, by the key of the drive in them.
type Served = Arc<std::sync::Mutex<HashMap<String, Slot>>>;

/// A loaded track in Pro DJ Link terms: whose slot it came from, and its ID.
///
/// A CDJ does not follow a master that names no track. A drive that is not on
/// the network (a disk image, or any drive without `--lan-serve`) is given as
/// the 850's own USB slot, which is what it is to the 850.
fn loaded_track(
    loaded: &Loaded,
    own: DeviceNumber,
    bridge: Option<DeviceNumber>,
    served: &HashMap<String, Slot>,
    number_of: impl Fn(Ipv4Addr) -> Option<DeviceNumber>,
) -> LoadedTrack {
    let on_bridge = || Some((bridge?, *served.get(&*loaded.drive)?));
    let on_player = || {
        let (ip, slot) = loaded.drive.strip_prefix("lan:")?.rsplit_once(':')?;
        let slot = SLOTS.into_iter().find(|&known| slot_name(known) == slot)?;
        Some((number_of(ip.parse().ok()?)?, slot))
    };
    let (source_player, slot) = on_bridge().or_else(on_player).unwrap_or((own, Slot::USB));
    LoadedTrack { source_player, slot, id: loaded.id, track_type: TrackType::REKORDBOX }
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

async fn start_identity(
    interface: Interface,
    requests: mpsc::UnboundedSender<DeviceNumber>,
) -> prolink::Result<Joined> {
    let discovery = Discovery::start(interface.clone()).await?;
    let config = VirtualCdjConfig {
        name: prolink::DeviceName::new("CDJ-850"),
        numbering: Numbering::Claim { preferred: None },
        ..VirtualCdjConfig::default()
    };
    let cdj = VirtualCdj::observe(&discovery, config).await?;
    let monitor = Monitor::with_status(interface, &cdj).await?;
    forward_requests(&monitor, requests);
    Ok(Joined { discovery, cdj, monitor })
}

/// Pass on every request for the master role that reaches `monitor`, until it
/// closes. Our players share the beat port, so any of them can get a request
/// that is meant for another.
fn forward_requests(monitor: &Monitor, requests: mpsc::UnboundedSender<DeviceNumber>) {
    let mut events = monitor.subscribe();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(MonitorEvent::MasterRequested(device)) => {
                    let _ = requests.send(device);
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            }
        }
    });
}

fn address_of(discovery: &Discovery, number: DeviceNumber) -> Option<Ipv4Addr> {
    let online = discovery.online();
    online.iter().find(|device| device.number == number).map(|device| device.ip)
}

/// The bridge's side of sync with the LAN: the players that stand for the 850s,
/// and what they and the bridge's own player hear.
struct LanSync {
    interface: Interface,
    /// One address for each 850 that gets a player.
    addresses: Vec<Ipv4Addr>,
    decks: Arc<Peers>,
    /// The bridge's own player with `--lan-serve`, and what it hears.
    bridge: Option<(Arc<VirtualPlayer>, Monitor)>,
    served: Served,
    identities: Vec<(u32, Identity)>,
    requests: mpsc::UnboundedSender<DeviceNumber>,
    /// The LAN master the decks follow.
    following: Option<DeviceNumber>,
    /// When a LAN master was last asked for the role.
    asked: Option<Instant>,
}

/// Keep the 850s and the LAN players in one sync group: each connected 850 is a
/// player on the network if it has an address, a LAN master drives the 850s that
/// are in sync, and the master role passes between them as it does between CDJs.
///
/// Who is master is said only in status packets, which players unicast to peers
/// that have announced themselves. So this needs the bridge's own player or an
/// 850's.
async fn sync_with_lan(
    interface: Interface,
    addresses: Vec<Ipv4Addr>,
    decks: Arc<Peers>,
    player: Option<Arc<VirtualPlayer>>,
    served: Served,
) {
    let (requests, mut requested) = mpsc::unbounded_channel();
    let bridge = match player {
        Some(player) => match Monitor::with_status(interface.clone(), player.cdj()).await {
            Ok(monitor) => {
                forward_requests(&monitor, requests.clone());
                Some((player, monitor))
            }
            Err(error) => {
                eprintln!("LAN: cannot watch the tempo master on {}: {error}", interface.name);
                None
            }
        },
        None => None,
    };
    let mut lan = LanSync {
        interface,
        addresses,
        decks,
        bridge,
        served,
        identities: Vec::new(),
        requests,
        following: None,
        asked: None,
    };
    let mut tick = tokio::time::interval(crate::phase::INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = tick.tick() => {
                lan.connect().await;
                lan.update();
            }
            // A CDJ answers within 5 ms, so this does not wait for the tick.
            Some(device) = requested.recv() => lan.answer(device),
        }
    }
}

impl LanSync {
    /// Give each connected 850 a player, and take it back when the 850 goes.
    async fn connect(&mut self) {
        let states = self.decks.states();
        self.identities.retain(|(id, identity)| {
            let connected = states.iter().any(|state| state.id == *id);
            if !connected {
                if let Some(starting) = &identity.starting {
                    starting.abort();
                }
                if let Some(joined) = &identity.player {
                    println!(
                        "LAN: an 850 disconnected; player {} leaves the network",
                        joined.cdj.number()
                    );
                }
            }
            connected
        });
        for state in &states {
            if self.identities.iter().any(|(id, _)| *id == state.id) {
                continue;
            }
            let Some(&address) = self.addresses.iter().find(|address| {
                self.identities.iter().all(|(_, identity)| identity.address != **address)
            }) else {
                continue; // More 850s than addresses: the rest stay off the LAN.
            };
            self.identities.push((
                state.id,
                Identity {
                    address,
                    starting: None,
                    player: None,
                    announced: Announced::default(),
                    retry_at: None,
                    yielding: None,
                },
            ));
        }
        let now = Instant::now();
        // One at a time, so that they do not compete for a number.
        let mut busy = self.identities.iter().any(|(_, identity)| identity.starting.is_some());
        for (_, identity) in &mut self.identities {
            if identity.player.is_none() && identity.starting.is_none() && !busy {
                if identity.retry_at.is_some_and(|at| now < at) {
                    continue;
                }
                let alias = alias(&self.interface, identity.address);
                let requests = self.requests.clone();
                identity.starting = Some(tokio::spawn(start_identity(alias, requests)));
                busy = true;
            }
            if identity.starting.as_ref().is_some_and(|starting| starting.is_finished()) {
                match identity.starting.take().unwrap().await {
                    Ok(Ok(joined)) => {
                        println!(
                            "LAN: an 850 joins the network as player {} at {}",
                            joined.cdj.number(),
                            identity.address
                        );
                        identity.player = Some(joined);
                    }
                    Ok(Err(error)) => {
                        if identity.retry_at.is_none() {
                            eprintln!(
                                "LAN: an 850 cannot join the network at {} (is it an alias on {}?): {error}",
                                identity.address, self.interface.name
                            );
                        }
                        identity.retry_at = Some(now + RETRY);
                    }
                    Err(_) => identity.retry_at = Some(now + RETRY),
                }
            }
        }
    }

    fn joined(&self, id: u32) -> Option<&Joined> {
        let (_, identity) = self.identities.iter().find(|(other, _)| *other == id)?;
        identity.player.as_ref()
    }

    fn network(&self) -> Network {
        let joined = || self.identities.iter().filter_map(|(_, identity)| identity.player.as_ref());
        let ours = joined()
            .map(|joined| joined.cdj.number())
            .chain(self.bridge.iter().map(|(player, _)| player.cdj().number()))
            .collect();
        let players: Vec<PlayerState> = joined()
            .map(|joined| &joined.monitor)
            .chain(self.bridge.iter().map(|(_, monitor)| monitor))
            .flat_map(Monitor::players)
            .collect();
        Network::read(&players, &ours)
    }

    /// Bring the 850s and their players in line with the network, and back.
    fn update(&mut self) {
        let network = self.network();
        if let Some(number) = network.offered {
            let named = self.identities.iter().find(|(_, identity)| {
                identity.player.as_ref().is_some_and(|joined| joined.cdj.number() == number)
            });
            if let Some(&(id, _)) = named {
                let leads = self.decks.states().iter().any(|state| state.id == id && state.master);
                if !leads && self.decks.take_from_lan(id) {
                    println!("LAN: player {number}, an 850, takes over as tempo master");
                }
            }
        }
        self.follow(&network);
        self.ask(&network);
        // As between CDJs, the first deck to play is master even with sync off.
        // During a handover the successor is already named.
        let joined = self.identities.iter().any(|(_, identity)| identity.player.is_some());
        let yielding = self.identities.iter().any(|(_, identity)| identity.yielding.is_some());
        if joined && !yielding && network.peers && network.master.is_none() {
            self.decks.lead();
        }
        self.announce(&network);
    }

    /// Let the network's master drive the 850s that are in sync.
    fn follow(&mut self, network: &Network) {
        if let (Some(master), Some(beat)) = (network.master, network.beat) {
            if self.following != Some(master) {
                self.following = Some(master);
                println!(
                    "LAN: player {master} is tempo master; decks in sync follow it ({:.2} BPM)",
                    f64::from(beat.bpm100) / 100.0
                );
            }
            self.decks.set_lan_master(Some(beat));
        } else if let Some(device) = self.following.take() {
            println!("LAN: player {device} stopped leading; the decks keep their own master");
            self.decks.set_lan_master(None);
        }
    }

    /// Ask the LAN's master for its role when a DJ presses for it on an 850.
    fn ask(&mut self, network: &Network) {
        let Some(id) = self.decks.lan_claim() else {
            self.asked = None;
            return;
        };
        if self.asked.is_some_and(|at| at.elapsed() < ASK_AGAIN) {
            return;
        }
        let (Some(holder), Some(joined)) = (network.master, self.joined(id)) else {
            return;
        };
        let Some(address) = address_of(&joined.discovery, holder) else {
            return;
        };
        if let Err(error) = joined.cdj.request_tempo_master(address) {
            eprintln!("LAN: cannot ask player {holder} for the master role: {error}");
        }
        self.asked = Some(Instant::now());
    }

    /// A LAN player pressed MASTER: whichever 850 leads names it as successor.
    fn answer(&mut self, device: DeviceNumber) {
        for (_, identity) in &mut self.identities {
            let Some(joined) = identity.player.as_ref().filter(|joined| joined.cdj.is_tempo_master())
            else {
                continue;
            };
            let Some(address) = address_of(&joined.discovery, device) else {
                continue;
            };
            match joined.cdj.yield_tempo_master(device, address) {
                Ok(()) => {
                    println!("LAN: player {device} asks for the master role and gets it");
                    identity.yielding = Some(Instant::now());
                }
                Err(error) => eprintln!("LAN: cannot answer player {device}: {error}"),
            }
        }
    }

    /// Put each 850's state on its player.
    fn announce(&mut self, network: &Network) {
        let states = self.decks.states();
        let leading = states
            .iter()
            .find(|state| state.master && network.master.is_none())
            .map(|state| state.id);
        let leader = leading.and_then(|id| Some(self.joined(id)?.cdj.number()));
        let passing = self.decks.lan_yield().filter(|&id| leading == Some(id));
        let bridge = self.bridge.as_ref().map(|(player, _)| player.cdj().number());
        let served = self.served.lock().unwrap();
        for (id, identity) in &mut self.identities {
            let (Some(joined), Some(state)) =
                (&identity.player, states.iter().find(|state| state.id == *id))
            else {
                continue;
            };
            let cdj = &joined.cdj;
            cdj.set_playback(identity.announced.playback(state));
            cdj.set_synced(state.synced);
            cdj.set_loaded_track(state.loaded.as_ref().map(|loaded| {
                loaded_track(loaded, cdj.number(), bridge, &served, |ip| {
                    let online = joined.discovery.online();
                    online.iter().find(|device| device.ip == ip).map(|device| device.number)
                })
            }));
            let leads = leading == Some(*id);
            let mut next = role(
                network,
                leads,
                cdj.is_tempo_master(),
                identity.yielding.map(|at| at.elapsed()),
                leader,
            );
            if next == Role::Keep && identity.yielding.is_none() && passing == Some(*id) {
                next = network.follower.map_or(Role::Keep, Role::HandTo);
            }
            match next {
                Role::Keep => {}
                Role::Claim => cdj.set_tempo_master(true),
                Role::Drop => cdj.set_tempo_master(false),
                Role::HandTo(successor) => {
                    if cdj.offer_tempo_master(successor) {
                        identity.yielding = Some(Instant::now());
                    }
                }
                Role::FinishYield => {
                    cdj.finish_yield();
                    identity.yielding = None;
                }
                Role::WithdrawOffer => {
                    cdj.withdraw_offer();
                    identity.yielding = None;
                }
            }
        }
    }
}

async fn serve_offers(
    player: Arc<VirtualPlayer>,
    mut offered: mpsc::UnboundedReceiver<Offer>,
    served: Served,
) {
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
                        served.lock().unwrap().insert(key.clone(), slot.slot());
                        slots[index] = Some(key);
                    }
                    Err(error) => eprintln!("LAN: cannot offer {name} to players: {error}"),
                }
            }
            Offer::Unmount(key) => {
                if let Some(index) = slots.iter().position(|held| held.as_deref() == Some(key.as_str())) {
                    player.unmount(SERVED[index].slot()).await;
                    slots[index] = None;
                    served.lock().unwrap().remove(&key);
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
    let served = Served::default();
    // A player of our own already listens on UDP 50000; a second listener
    // would share the port, so read its discovery instead.
    let player = match offered {
        Some(offered) => start_player(&interface, offered, &served).await,
        None => None,
    };
    if player.is_some() || !deck_addresses.is_empty() {
        tokio::spawn(sync_with_lan(
            interface.clone(),
            deck_addresses.clone(),
            decks,
            player.clone(),
            served,
        ));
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
        // Our own players are on the network too: the bridge's, whose drives are
        // already ours, and the 850s', which have none.
        let ours = device.ip == interface.ip || deck_addresses.contains(&device.ip);
        if !device.number.is_player() || followed.contains_key(&device.ip) || ours {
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
            loaded: None,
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

    fn number(number: u8) -> DeviceNumber {
        DeviceNumber::new(number).unwrap()
    }

    fn heard(device: u8, master: bool, yielding_to: Option<u8>, synced: bool) -> PlayerState {
        PlayerState {
            device: number(device),
            name: prolink::DeviceName::new("CDJ-2000nexus"),
            beat: None,
            status: Some(StatusObservation {
                status: prolink::monitor::PlayerStatus {
                    play_state: prolink::monitor::PlayState::PLAYING,
                    track: None,
                    bpm_centi: Some(12000),
                    pitch: Some(Pitch::UNITY),
                    is_tempo_master: master,
                    is_synced: synced,
                    is_playing: true,
                    yielding_to: yielding_to.map(number),
                    beat: None,
                    beat_in_bar: None,
                },
                age: Duration::ZERO,
            }),
        }
    }

    #[test]
    fn our_own_players_are_not_mistaken_for_a_lan_master() {
        let ours = BTreeSet::from([number(1), number(2)]);
        let own = heard(1, true, None, false);
        assert_eq!(Network::read(&[own.clone()], &ours), Network::default());

        let network = Network::read(&[own, heard(3, false, None, true)], &ours);
        assert_eq!((network.master, network.follower), (None, Some(number(3))));
        assert!(network.peers);
    }

    #[test]
    fn a_handover_on_the_lan_names_one_master() {
        let ours = BTreeSet::from([number(1)]);
        let old = heard(3, true, Some(1), false);
        let network = Network::read(&[old], &ours);
        assert_eq!((network.master, network.offered), (None, Some(number(1))));

        // Between two CDJs both claim the role for a moment.
        for (old, new) in [(2, 3), (3, 2)] {
            let players = [heard(old, true, Some(new), false), heard(new, true, None, false)];
            assert_eq!(Network::read(&players, &ours).master, Some(number(new)));
        }

        // Two monitors heard the same player: the later status counts.
        let mut stale = heard(3, true, None, false);
        stale.status.as_mut().unwrap().age = Duration::from_millis(300);
        let network = Network::read(&[heard(3, false, None, false), stale.clone()], &ours);
        assert_eq!(network.master, None);
        stale.status.as_mut().unwrap().age = STATUS_FRESH;
        assert!(!Network::read(&[stale], &ours).peers);
    }

    #[test]
    fn the_master_role_is_handed_over_and_not_just_dropped() {
        let ms = |ms| Some(Duration::from_millis(ms));
        let quiet = Network::default();
        let led = Network { master: Some(number(3)), ..Network::default() };
        let synced = Network { follower: Some(number(3)), ..Network::default() };
        let other = Some(number(2));

        assert_eq!(role(&quiet, true, false, None, other), Role::Claim);
        assert_eq!(role(&quiet, true, true, None, other), Role::Keep);
        // To the 850 that leads now, or else to a synced LAN player.
        assert_eq!(role(&synced, false, true, None, other), Role::HandTo(number(2)));
        assert_eq!(role(&synced, false, true, None, None), Role::HandTo(number(3)));
        assert_eq!(role(&quiet, false, true, None, None), Role::Drop);
        assert_eq!(role(&led, false, true, None, None), Role::Drop);
        // The successor stays named long enough for everyone to see it.
        assert_eq!(role(&led, false, true, ms(40), None), Role::Keep);
        assert_eq!(role(&led, false, true, ms(120), None), Role::FinishYield);
        // Nobody took it: the 850 keeps the role if it still plays.
        assert_eq!(role(&quiet, true, true, ms(500), other), Role::Keep);
        assert_eq!(role(&quiet, true, true, ms(1000), other), Role::WithdrawOffer);
        assert_eq!(role(&synced, false, true, ms(1000), None), Role::FinishYield);
    }

    #[test]
    fn an_850_needs_an_address_below_the_computers() {
        let ip = |last| Ipv4Addr::new(169, 254, 20, last);
        assert!(check_deck_addresses(ip(9), &[ip(2), ip(9)]).is_ok());
        assert!(check_deck_addresses(ip(9), &[ip(2), ip(10)]).is_err());
    }

    #[test]
    fn a_loaded_track_names_the_player_it_came_from() {
        let served = HashMap::from([("disk4s1".to_owned(), Slot::SD)]);
        let track = |drive: &str, bridge| {
            let loaded = Loaded { drive: drive.into(), id: 182 };
            let of = |ip| (ip == Ipv4Addr::new(10, 0, 0, 9)).then(|| number(3));
            let track = loaded_track(&loaded, number(2), bridge, &served, of);
            assert_eq!((track.id, track.track_type), (182, TrackType::REKORDBOX));
            (track.source_player.get(), track.slot)
        };
        assert_eq!(track("disk4s1", Some(number(4))), (4, Slot::SD));
        assert_eq!(track("lan:10.0.0.9:SD", None), (3, Slot::SD));
        // Not on the network: the 850's own USB slot.
        assert_eq!(track("lan:10.0.0.7:USB", None), (2, Slot::USB));
        assert_eq!(track("disk4s1", None), (2, Slot::USB));
        assert_eq!(track("drive 1", Some(number(4))), (2, Slot::USB));
    }

    /// Two 850s and a player on a real network link; `tools/check_lan_sync.sh`
    /// sets it up and runs `examples/lan_deck.rs` as the player. The 850s'
    /// reports are made up here; everything on the network is real.
    #[test]
    #[ignore = "needs the network tools/check_lan_sync.sh sets up"]
    fn the_master_role_goes_round_a_real_network() {
        let interface = std::env::var("CHECK_INTERFACE").unwrap();
        let addresses: Vec<Ipv4Addr> = std::env::var("CHECK_ADDRESSES")
            .unwrap()
            .split(',')
            .map(|address| address.parse().unwrap())
            .collect();
        let decks = Arc::new(Peers::default());
        let options = Options {
            interface: Some(interface),
            serve: std::env::var_os("CHECK_SERVE").is_some(),
            deck_addresses: addresses,
            ..Options::default()
        };
        let (changes, _volumes) = std::sync::mpsc::channel();
        let _offers = watch(options, changes, Arc::clone(&decks)).unwrap();

        // Deck 1 plays at 128 BPM. Deck 2 plays in Beat Sync.
        let start = Instant::now();
        let mut playing = [true, true];
        let mut claiming = None;
        let wait = |what: &str, playing: [bool; 2], claiming: Option<u32>, done: &dyn Fn(&[DeckState]) -> bool| {
            let since = Instant::now();
            loop {
                let beats = start.elapsed().as_secs_f64() * 128.0 / 60.0;
                for id in [1, 2] {
                    let on = playing[id as usize - 1];
                    decks.report(id, on, id == 2, claiming == Some(id), 12800, beats);
                }
                std::thread::sleep(Duration::from_millis(10));
                if done(&decks.states()) {
                    println!("CHECK {what} ({} ms)", since.elapsed().as_millis());
                    return;
                }
                assert!(since.elapsed() < Duration::from_secs(25), "no: {what}");
            }
        };
        let leads = |id: u32| move |states: &[DeckState]| states.iter().any(|s| s.id == id && s.master);
        let lan = |_: &[DeckState]| decks.master() == crate::wave::Master::Lan;
        wait("deck 1 leads", playing, claiming, &leads(1));
        wait("the LAN player takes the role with its MASTER button", playing, claiming, &lan);
        assert!(!decks.states()[0].master);
        claiming = Some(2);
        wait("deck 2 gets the role with its MASTER button", playing, claiming, &leads(2));
        claiming = None;
        let settled = Instant::now();
        wait("deck 2 keeps it", playing, claiming, &|states| {
            assert!(leads(2)(states));
            settled.elapsed() > Duration::from_secs(2)
        });
        playing = [false, false];
        wait("deck 2 stops, and the LAN player takes over", playing, claiming, &lan);
        playing = [false, true];
        wait("the LAN player stops, and names deck 2", playing, claiming, &leads(2));
        let settled = Instant::now();
        wait("the player sees deck 2 lead", playing, claiming, &|_| {
            settled.elapsed() > Duration::from_secs(1)
        });
    }
}
