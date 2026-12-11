// SPDX-License-Identifier: GPL-3.0-only
//! Test peer: serve FOLDER as a Pro DJ Link player's USB slot over NFS on
//! loopback, with the portmapper on PORT, for `--lan-peer 127.0.0.1:PORT`.
//! Prints `ready` once the servers answer. No announcement is sent.
use std::path::Path;
use std::sync::{Arc, RwLock};

use prolink::serve::nfs::{NfsConfig, NfsServer};
use prolink::serve::Vfs;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [folder, port] = args.as_slice() else {
        return Err("usage: nfs_peer FOLDER PORTMAP_PORT".into());
    };
    let mut vfs = Vfs::new();
    let files = vfs.mount("/C", Path::new(folder))?;
    let server = NfsServer::start(
        Arc::new(RwLock::new(vfs)),
        NfsConfig {
            interface: None,
            portmap_port: port.parse()?,
            mount_port: 0,
            nfs_port: 0,
        },
    )
    .await?;
    println!("serving {files} files, ports {:?}", server.ports());
    println!("ready");
    std::future::pending::<()>().await;
    Ok(())
}
