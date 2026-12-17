# Phase 1 bench checklist — one physical CDJ-850

Use the deck's top USB-A port to establish a known-good reference, then repeat the same actions through the rear USB-B bridge. Build 1.37 opened the library but loaded slowly and played warbled audio. The question for 1.38 is whether the same track now loads and plays cleanly, including after seeks and reconnects. [1.38 build notes and image checksum](https://github.com/FruityLemonade/cdj-850-mods/blob/main/docs/usbb-link-builds/cdj850-1.38-experimental-usbb-link/BUILD.md) · [Roadmap](roadmap.md)

## 1. Set up and identify the run

- [ ] Use a CDJ-850 already running the Experimental + USB link build under test. Record the installed version and, if available, the update file's SHA-256. Use 1.38 to qualify that specific fix. Label a run on any other build with its actual version.
- [ ] Prepare a known-good FAT stick with a **legacy rekordbox Device Library**. Pick a playlist with two recognizable tracks. Use one test track with a known BPM, waveform, and a saved memory cue well away from its start. Write down its expected cue time. For USB-B, use a raw FAT image of that export or move the same stick to the Mac as described below.
- [ ] Connect the deck's analog output to a recorder or audio interface. Use the same input level and deck settings for both paths. Center the tempo fader, note Auto Cue and jog mode, and use a stopwatch or panel video for timings.
- [ ] From the USBdjLink project directory, prepare the bridge and a fresh log directory. These commands are for the bench operator.

```sh
cargo build --locked --release
run_dir=$(mktemp -d "${TMPDIR:-/tmp}/usbdjlink-phase1.XXXXXX")
echo "$run_dir"
git rev-parse --short HEAD
git status --short
```

| Record before testing | Value |
| --- | --- |
| Date, installed deck build, update checksum if known | |
| Bridge commit and local changes, host OS, USB cable/hub | |
| Stick or image, playlist, test track and audio format | |
| Reference BPM at center pitch, saved cue time, deck settings | |
| Audio recording names and bridge log directory | |

## 2. Establish the USB-A reference

- [ ] Insert the stick in the **top USB-A port**. Press **USB**, open the playlist with the rotary selector, and load the test track. Confirm its title, BPM, and waveform on **INFO**.
- [ ] Start recording. Press **PLAY/PAUSE**, listen to the same uninterrupted passage you will use on USB-B, and mark its start and end. Use at least 60 seconds per run if the track allows.
- [ ] Recall the saved point with **CUE/LOOP CALL**. Note the displayed position and verify that playback resumes at the expected sound. In pause, seek forward and backward with the jog wheel, then play from each new position. Listen for glitches after playback resumes.
- [ ] Use the table below for three trials. Before each timed load, load the other track, then select the test track again. If playback already warbles, the cue is missing, or analysis is wrong on USB-A, resolve the reference first and record Phase 1 as **blocked**.

## 3. Repeat over rear USB-B

- [ ] Stop playback and use **USB STOP** on the deck before removing the stick. Connect the rear USB-B cable to the computer. Choose **one** bridge command below and leave it running in the terminal where you set `run_dir`.

**Raw image.** Replace the sample path with the actual image. The selector will display `PHASE1`.

```sh
./target/release/cdj850-bridge link-usb --drive "PHASE1=/absolute/path/to/export.img" 2>&1 | tee "$run_dir/bridge.log"
```

**Same physical stick on macOS.** Plug the stick into the Mac and wait for it to mount. This mode uses raw-volume read access and requires FAT media with 512-byte sectors. Choose the stick by its volume name. [Direct-stick setup](../README.md#libraries-the-bridge-can-serve)

```sh
sudo ./target/release/cdj850-bridge link-usb 2>&1 | tee "$run_dir/bridge.log"
```

- [ ] Press **USB + PC** together. Confirm the bridge prints `configured link interface 5` and the deck lists the source. Turn and push the selector, open the same playlist, and confirm the title, grid BPM at center pitch, and INFO waveform against USB-A. Record the deck display and last bridge message if setup stalls.
- [ ] Repeat the three USB-A trials, including the same passage, memory cue, and jog movements. Start a separate audio recording. For each dropout, warble, or unexpected silence, note the recording timestamp and action. Count audible events as observed dropouts. An exact internal underrun count requires separate instrumentation.
- [ ] From the top of the rekordbox browser, press **BACK** to return to the drive list. Select the export again and load the other track to confirm the new mount is usable.

**Timing method.** Start load timing on the rotary press that selects the track and stop when it is ready to play. Start cue timing on the cue-call press and stop when the deck settles at the saved position. Use the same observable endpoints for both paths. Report all attempts, including timeouts.

| Path / trial | Load (s) | Cue recall (s) | Recalled position | Audio issues / timestamp | Jog resumes correctly? |
| --- | --- | --- | --- | --- | --- |
| USB-A 1 | | | | | |
| USB-A 2 | | | | | |
| USB-A 3 | | | | | |
| USB-B 1 | | | | | |
| USB-B 2 | | | | | |
| USB-B 3 | | | | | |

## 4. Interrupt a load and recover

- [ ] With the bridge running, select the other track. While the deck is still loading, unplug **the rear USB-B cable**. Keep the computer's source mounted. Note what the deck displays, whether its controls respond, and what the bridge logs. If the track was already ready, repeat with a longer-loading track and mark which attempt caught the load.
- [ ] Reconnect the cable with the same bridge process running. If needed, exit link mode with **USB** and re-enter with **USB + PC**. Record any manual steps and the elapsed time until the source reappears. Remount it and play the test track without rebooting the deck.
- [ ] Return to the drive list and leave link mode with **USB**. Put the reference stick back in the deck's top port. If you served the stick from macOS, stop the bridge with **Ctrl-C** and eject the stick in Finder before moving it. Verify the deck browses and plays the USB-A track again.
- [ ] Repeat the USB-B entry and exit until you have three attempts. Also try the second exit gesture, **USB + PC**. Record each first-attempt success, retry, timeout, or reboot. When testing with a Mac-hosted stick, move it back to the Mac before each USB-B run and restart the bridge with a fresh log filename.

| Recovery observation | Result / elapsed time |
| --- | --- |
| Interrupted load and deck display | |
| Reconnect, remount, and playback | |
| USB-B entry/exit attempts 1, 2, 3 | |
| Return to USB-A and play | |

## 5. Call the result

- [ ] **Pass** when all three USB-B trials load the correct track, match USB-A for metadata and cue position, and play the recorded passage and post-seek audio without observed dropouts or warble. Both exit gestures, reconnect/remount, and return to USB-A must work without a reboot. Report any retries and the USB-A/USB-B load and cue timings. The project has no fixed timing limit yet. Flag a persistent slowdown for review before closing Phase 1.
- [ ] **Fail** if a required behavior fails, including an intermittent stall. Keep the first failure in the record even if a retry succeeds. Mark **blocked** if the reference, recording, or interrupted-load check could not be completed.
- [ ] Save the completed tables, both recordings, bridge log, and any panel photos together. Include the action and timestamp of the first failure so another operator can reproduce it.

**Outcome:** __________   **First failure or remaining question:** __________   **Evidence location:** __________
