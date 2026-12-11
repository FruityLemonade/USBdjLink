# Phase 2 bench checklist — shared media on two CDJ-850s

Run one bridge process throughout. Connect both decks to the Mac over rear USB-B, and record each deck's analog output on a separate channel or pair of channels of the same interface. Turn off Tempo Sync and Beat Sync so the test measures media access independently of timing. [Roadmap](roadmap.md) · [Shared media setup](../README.md#share-a-library-across-usb-connected-cdj-850s)

## Set up the run

- Record the installed firmware version on each deck, the bridge commit and local changes, the macOS version, the USB cables and hubs, and the recording input assigned to each deck.
- Prepare an image and a removable stick, both with FAT, 512-byte sectors, and a legacy rekordbox Device Library. Give them distinct selector names, and choose long tracks that make gaps easy to hear. On the image, identify a test track and a position where it has no existing memory cue.
- Build the bridge and run it with the image and automatic stick detection. Keep the stick unplugged initially. Replace the sample path with the actual image path.

```sh
cargo build --locked --release
run_dir=$(mktemp -d "${TMPDIR:-/tmp}/usbdjlink-phase2.XXXXXX")
echo "$run_dir"
shasum -a 256 "/absolute/path/to/export.img" > "$run_dir/image-before.sha256"
sudo ./target/release/cdj850-bridge link-usb --auto-usb \
  --drive "PHASE2 IMAGE=/absolute/path/to/export.img" 2>&1 | tee "$run_dir/bridge.log"
```

- Start recording and press **USB + PC** on both decks. Confirm the image appears on both selectors and that the bridge opens a session for each deck.

## Run the checks

| Check | Actions and expected result | Result and recording timestamp |
| --- | --- | --- |
| Same export | Play the image on deck A. On deck B, load another track from the same image, seek forward and back and resume playback. Repeat with the decks exchanged. The deck left playing stays audible throughout. | |
| Separate exports | Return both decks to the selector and plug the stick into the Mac. Both selectors show it. Play the image on A and the stick on B. Load and seek on each deck while the other plays. Use the recording to check whether the other deck's audio changes. | |
| Remove and reinsert the stick | Keep A playing from the image. Eject the stick on the Mac and unplug it while B is using it. B returns to the selector and A keeps playing. Reinsert the stick, confirm B lists it, and reload a track from it. After checking A's audio, return A to the selector and confirm it also lists the stick. Repeat with both selectors open to observe the stick disappearing and reappearing on both. | |
| Disconnect and rejoin one deck | Play the image on A and begin a track load on B. Unplug B's rear USB cable during the load. Reconnect B with the same bridge running, re-enter **USB + PC** if needed, select a source, and play a track. A's recording stays continuous. Record the time from reconnect to the usable selector and any recovery steps. | |
| Shared edits and persistence on 1.41 or later | Load the same image track on both decks. On A, save a new cue and loop with **MEMORY**. Recall each on B without reloading the track. After the recall settles, press **DELETE** on B and check that the entry disappears on A. Pause B and open the track list. After A plays the track for 60 seconds, confirm B shows the played marker. Stop the bridge, restart it with the same image, reload the test track, and verify the remaining cues and loops are still present and recall. | |
| Tag List and set History | Run the bridge on the writable image. On A, press **TAG TRACK** on two tracks in the browser. Connect B afterwards and open **TAG LIST**: both tracks appear in the same order. With A's **TAG LIST** open, remove one track on B; it disappears from A's open list. Play one track on A and then a different one on B, each for at least 70 seconds; the bridge log prints `HISTORY nnn entry 1` and `entry 2`. Stop the bridge, open the image's export in rekordbox (or on a stock deck under **HISTORY**), and confirm the set playlist lists both tracks in play order. | |
| Private cue writes on 1.38 | Load the same image track on both decks. Save a cue on A, load another track, then return to the test track and recall the cue. On B, remount the export and verify the cue is absent. Disconnect and rejoin A, remount the image and verify A's temporary cue is gone. | |
| Source checksum | Stop the bridge and compare the image with `$run_dir/image-before.sha256`. On a writable image the only difference must be the test track's `ANLZ0000.DAT` memory-cue section; parse the image with `pyfatfs` to confirm every other file is unchanged. On a read-only image the hash must match exactly and the bridge log must say edits stay in memory. | |

Keep the recording, bridge log, checksum and completed table together. Mark the time of each load, seek, eject, unplug and reconnect so it can be located in the recording. Keep any first failure in the table if a retry succeeds.

**Pass** when the deck left playing has continuous audio during the other deck's loads, seeks and disconnect, both selectors track source removal and reinsertion, the rejoined deck can play again without a bridge restart, the shared cues and loops survive a bridge restart, and the source check for the installed firmware and the source checksum both pass. Record missing observations as pending.
