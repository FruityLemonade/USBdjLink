// SPDX-License-Identifier: GPL-3.0-only
//! Test peer for `tools/check_lan_sync.sh`: a synced player on a real network
//! link that passes the tempo master role back and forth with the bridge's 850s
//! as a CDJ does, and fails if a step does not happen.
//!
//!   usage: lan_deck INTERFACE
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use prolink::{
    BeatPosition, DeviceName, DeviceNumber, Discovery, Interface, Monitor, MonitorEvent, Numbering,
    Pitch, Playback, PlayerState, VirtualCdj, VirtualCdjConfig,
};

const LIMIT: Duration = Duration::from_secs(20);
const TICK: Duration = Duration::from_millis(5);

struct Deck {
    discovery: Discovery,
    cdj: Arc<VirtualCdj>,
    monitor: Monitor,
}

impl Deck {
    /// The other players that claim the role, and whom each hands it to.
    fn masters(&self) -> Vec<(DeviceNumber, Option<DeviceNumber>)> {
        let players = self.monitor.players();
        let masters = players.iter().filter(|player| player.is_tempo_master() == Some(true));
        masters.map(|player| (player.device, player.yielding_to())).collect()
    }

    async fn wait<T>(&self, what: &str, mut done: impl FnMut() -> Option<T>) -> T {
        let since = Instant::now();
        loop {
            if let Some(value) = done() {
                println!("PLAYER {what} ({} ms)", since.elapsed().as_millis());
                return value;
            }
            assert!(since.elapsed() < LIMIT, "no: {what}; masters {:?}", self.masters());
            tokio::time::sleep(TICK).await;
        }
    }

    /// A single master, and it is not handing the role over.
    fn sole_master(&self) -> Option<DeviceNumber> {
        match self.masters()[..] {
            [(device, None)] => Some(device),
            _ => None,
        }
    }

    /// Take the role from whoever names this player as the successor.
    async fn take(&self, what: &str) {
        let ours = Some(self.cdj.number());
        self.wait(what, || self.masters().iter().any(|&(_, to)| to == ours).then_some(())).await;
        self.cdj.set_tempo_master(true);
        self.wait("the old master lets go", || self.masters().is_empty().then_some(())).await;
    }

    async fn finish_yield(&self, what: &str) {
        let ours = self.cdj.number();
        self.wait(what, || self.masters().iter().any(|&(device, _)| device != ours).then_some(())).await;
        tokio::time::sleep(Duration::from_millis(70)).await;
        self.cdj.finish_yield();
    }
}

fn playback(playing: bool, beats: f64) -> Playback {
    Playback {
        bpm_centi: Some(12600),
        pitch: Pitch::UNITY,
        playing,
        beat: Some(BeatPosition { number: beats as u32 + 1, fraction: beats.fract() }),
        scratching: false,
    }
}

fn loaded(player: &PlayerState) -> Option<u32> {
    player.track().map(|track| track.id)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let interface = Interface::named(&std::env::args().nth(1).ok_or("usage: lan_deck INTERFACE")?)?;
    let discovery = Discovery::start(interface.clone()).await?;
    let config = VirtualCdjConfig {
        name: DeviceName::new("CDJ-2000nexus"),
        numbering: Numbering::Claim { preferred: None },
        ..VirtualCdjConfig::default()
    };
    let cdj = VirtualCdj::observe(&discovery, config).await?;
    let monitor = Monitor::with_status(interface, &cdj).await?;
    let mut events = monitor.subscribe();
    println!("PLAYER joined as player {}", cdj.number());
    let deck = Deck { discovery, cdj: Arc::new(cdj), monitor };
    // The player takes a playback that is not refreshed for a stopped deck.
    let playing = Arc::new(AtomicBool::new(true));
    let (cdj, plays, start) = (Arc::clone(&deck.cdj), Arc::clone(&playing), Instant::now());
    tokio::spawn(async move {
        loop {
            let beats = start.elapsed().as_secs_f64() * 126.0 / 60.0;
            cdj.set_playback(playback(plays.load(Ordering::Relaxed), beats));
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    });
    deck.cdj.set_synced(true);

    let first = deck.wait("one 850 is master, and names its track", || {
        let device = deck.sole_master()?;
        let player = deck.monitor.player(device)?;
        (loaded(&player) == Some(101)).then_some(device)
    });
    let first = first.await;
    let beats = deck.wait("its beats arrive at 128 BPM", || {
        let player = deck.monitor.player(first)?;
        player.effective_bpm().filter(|bpm| (bpm - 128.0).abs() < 0.01)
    });
    beats.await;

    // This DJ presses MASTER.
    let online = deck.discovery.online();
    let holder = online.iter().find(|device| device.number == first).ok_or("master not online")?;
    deck.cdj.request_tempo_master(holder.ip)?;
    deck.take("the 850 names this player as successor").await;

    // Then somebody presses it on the second 850.
    let requester = loop {
        match tokio::time::timeout(LIMIT, events.recv()).await?? {
            MonitorEvent::MasterRequested(device) => break device,
            _ => {}
        }
    };
    println!("PLAYER player {requester} asks for the role");
    assert_ne!(requester, first);
    let online = deck.discovery.online();
    let address = online.iter().find(|device| device.number == requester).ok_or("not online")?.ip;
    deck.cdj.yield_tempo_master(requester, address)?;
    deck.finish_yield("the 850 claims the role").await;
    let second = deck.wait("it is the only master", || deck.sole_master()).await;
    assert_eq!(second, requester);

    // It stops, and names this player, which plays in sync.
    deck.take("the stopped 850 names this player").await;
    tokio::time::sleep(Duration::from_secs(2)).await;

    // This player stops in turn, and names the 850 once that plays again.
    deck.wait("the 850 plays again", || {
        let status = deck.monitor.player(second)?.status?.status;
        (status.is_playing && status.is_synced).then_some(())
    })
    .await;
    playing.store(false, Ordering::Relaxed);
    assert!(deck.cdj.offer_tempo_master(second));
    deck.finish_yield("the 850 takes the role it is handed").await;
    let last = deck.wait("it is the only master", || deck.sole_master()).await;
    assert_eq!(last, second);
    println!("PLAYER done");
    Ok(())
}
