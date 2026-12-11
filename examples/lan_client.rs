// SPDX-License-Identifier: GPL-3.0-only
//! Test client: browse and read a Pro DJ Link player's slot the way a deck does,
//! without discovery. Asks PEER for its dbserver port, lists the slot's root
//! menu and tracks, reads the first track's metadata, then mounts the slot over
//! NFS and reads `/PIONEER/rekordbox/export.pdb` and the first track's file.
//! For `cdj850-bridge link --lan-serve`, from the same host.
//!
//!   usage: lan_client PEER_IP [usb|sd]
use std::net::Ipv4Addr;

use prolink::consume::{DbClient, NfsClient};
use prolink::{BrowsableDeviceNumber, Slot};
use prolink_proto::dbserver::SortOrder;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (peer, slot) = match args.as_slice() {
        [peer] => (peer, Slot::USB),
        [peer, slot] if slot == "usb" => (peer, Slot::USB),
        [peer, slot] if slot == "sd" => (peer, Slot::SD),
        _ => return Err("usage: lan_client PEER_IP [usb|sd]".into()),
    };
    let peer: Ipv4Addr = peer.parse()?;
    // A real deck browses as its own player number; 4 is free on a test bench.
    let us = BrowsableDeviceNumber::new(4).ok_or("bad device number")?;

    let mut db = DbClient::connect(peer, us).await?;
    let root = db.root_menu(slot).await?;
    println!(
        "root menu: {}",
        root.iter()
            .map(|item| item.label1.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let tracks = db.tracks(slot, SortOrder::DEFAULT).await?;
    println!("tracks: {}", tracks.len());
    for track in &tracks {
        println!("  {} {}", track.id, track.label1);
    }
    let first = tracks.first().ok_or("no tracks")?;
    let metadata = db.metadata(slot, first.id).await?;
    println!(
        "metadata: {} / {} ({:?})",
        metadata.title,
        metadata.artist,
        metadata.tempo()
    );
    let info = db.track_info(slot, first.id).await?;
    println!("track info: {info:?}");
    db.close().await?;

    let mut nfs = NfsClient::connect(peer, None).await?;
    let mount = nfs.mount_slot(slot).await?;
    let pdb = nfs.open(&mount, "/PIONEER/rekordbox/export.pdb").await?;
    let bytes = nfs.read_file(&pdb).await?;
    println!("export.pdb: {} bytes", bytes.len());
    println!("ok");
    Ok(())
}
