// SPDX-License-Identifier: GPL-3.0-only
//! Test peer: play the tempo master of a Pro DJ Link network at BPM for SECONDS,
//! then stop. Unicasts a playing, synced master's status (UDP 50002) every
//! 200 ms and a beat packet (UDP 50001) on every beat to TARGET, which is the
//! bridge's own address. No announcement or number claim is sent, so this runs
//! beside the bridge on loopback (`--lan-interface lo0`).
//!
//!   usage: lan_master TARGET_IP BPM SECONDS [DEVICE]
use std::net::{Ipv4Addr, UdpSocket};
use std::time::{Duration, Instant};

use prolink_proto::beat::{Beat, BeatInBar, Pitch, Timings};
use prolink_proto::dbserver::TrackType;
use prolink_proto::status::{CdjStatus, LoadedTrack};
use prolink_proto::{DeviceName, DeviceNumber, Slot};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (target, bpm, seconds, device) = match args.as_slice() {
        [target, bpm, seconds] => (target, bpm, seconds, "2"),
        [target, bpm, seconds, device] => (target, bpm, seconds, device.as_str()),
        _ => return Err("usage: lan_master TARGET_IP BPM SECONDS [DEVICE]".into()),
    };
    let target: Ipv4Addr = target.parse()?;
    let bpm: f64 = bpm.parse()?;
    let run = Duration::from_secs_f64(seconds.parse()?);
    let device = DeviceNumber::new(device.parse()?).ok_or("bad device number")?;
    let name = DeviceName::new("CDJ-2000nexus");
    let bpm_centi = (bpm * 100.0).round() as u16;
    let period = Duration::from_secs_f64(60.0 / bpm);
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;

    let start = Instant::now();
    let mut next_beat = start;
    let mut next_status = start;
    let mut beat_number = 0u32;
    let mut counter = 0u32;
    println!("master: player {} at {bpm} BPM for {run:?}", device.get());
    while start.elapsed() < run {
        let now = Instant::now();
        if now >= next_beat {
            beat_number += 1;
            let in_bar = BeatInBar::new(((beat_number - 1) % 4 + 1) as u8);
            let beat = Beat {
                name,
                device,
                timings: Timings {
                    next_beat: Some(period),
                    second_beat: Some(period * 2),
                    next_bar: Some(period * (4 - (beat_number - 1) % 4)),
                    fourth_beat: Some(period * 4),
                    second_bar: Some(period * (8 - (beat_number - 1) % 4)),
                    eighth_beat: Some(period * 8),
                },
                pitch: Pitch::UNITY,
                bpm_centi,
                beat_in_bar: in_bar,
                scratching: false,
            };
            socket.send_to(&beat.encode(), (target, prolink_proto::BEAT_PORT))?;
            next_beat += period;
        }
        if now >= next_status {
            counter += 1;
            let status = CdjStatus::builder()
                .device_number(device)
                .name(name)
                .packet_counter(counter)
                .tempo(Some(bpm_centi), Pitch::UNITY)
                .playing(true)
                .synced(true)
                .tempo_master(true)
                .loaded_track(Some(LoadedTrack {
                    source_player: device,
                    slot: Slot::USB,
                    id: 1,
                    track_type: TrackType::REKORDBOX,
                }))
                .beat(
                    Some(beat_number),
                    BeatInBar::new(((beat_number.max(1) - 1) % 4 + 1) as u8),
                )
                .build();
            socket.send_to(status.as_bytes(), (target, prolink_proto::STATUS_PORT))?;
            next_status += Duration::from_millis(200);
        }
        std::thread::sleep(
            next_beat
                .min(next_status)
                .saturating_duration_since(Instant::now()),
        );
    }
    println!("master: stopped after {beat_number} beats");
    Ok(())
}
