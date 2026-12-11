# Persist memory cues and loops to the export — design

## Intent

Decks sharing an export through the bridge already see each other's memory cues,
loops and played markers while the bridge runs. Those edits live in bridge memory
and disappear when the export is removed or the bridge exits. This change makes
memory cues and loops survive: the bridge writes them to the same rekordbox
analysis file a CDJ-850 writes when the stick is in its USB-A port.

## Goals

- Saving or deleting a memory cue or loop on any connected deck updates the source
  export's ANLZ file (`PIONEER/USBANLZ/P.../<key>/ANLZ0000.DAT`).
- Live sharing across decks keeps working as it does now.
- Images and real FAT sticks both work.
- Writes are serialized per export: one coordinated writer, never the decks' raw
  overlapping FAT writes.
- A source that cannot be written (read-only image, read-only or ejected stick) still
  serves and shares edits live; persistence falls back and is logged.

## Non-goals

- Played markers and history. The stock CDJ-850 keeps these in RAM; they stay
  session-shared over the bridge.
- Hot cues. The stock 850 writes those through `ANLZ` too, but the shared protocol
  currently carries memory cues and loops only.
- Bypassing permissions. A read-only image is served read-only, and a read-only stick
  keeps its edits in bridge memory; the bridge logs that persistence is unavailable.
- Creating missing ANLZ files or directories. If the deck cannot give a usable path,
  the edit is shared live and the persistence error is logged.

## Approaches considered

1. **Let the decks' raw writes through.** The stock cue handlers already rewrite the
   ANLZ through FAT, so forwarding their block writes is the most literal "same way a
   player does it". Rejected: two decks cache FAT independently, so one deck's
   allocation is invisible to the other and concurrent writes can corrupt the volume.
   A real stick is also mounted by macOS while the bridge reads it raw.
2. **Sidecar journal.** Keep the cue catalog next to the image and merge it on restart
   or with a separate command. Safe, but the edits are not on the library and are not
   visible when the stick goes back into a deck. Does not meet the request.
3. **One coordinated bridge-side writer (chosen).** The bridge already has the merged
   cue catalog. On each accepted save/delete it rewrites the memory-cue section of the
   track's ANLZ file itself. The deck never writes raw blocks to the source. This keeps
   live sharing and gives real persistence through a single writer.
4. **Serve a writable copy of the export.** The deck writes to the copy. Rejected: the
   copy is not the operator's library, and the original stick still lacks the edits.

## Design

### Default behaviour

`link` and `link-usb` persist memory cues and loops by default. Image exports are
opened read-write when possible; if that fails, the bridge opens them read-only, prints
one warning and keeps serving. Real sticks are written through their macOS mount point.
There is no extra flag. `serve` (NBD) stays read-only.

The existing shared-media check's source-checksum assertion changes for a writable
source: the check must allow and verify the ANLZ edit instead of requiring an identical
image. A read-only source still has to stay identical.

### Firmware side

The metadata exchange already carries the track ID, operation, one cue record and the
pre-edit cue list. Extend it with the track's ANLZ path and make replacements explicit:

- `publish_edit` already compares the pre-edit and post-edit lists. Enqueue **every**
  difference, not only the first new cue: a `DELETE` for each cue present before but
  not after, and a `SAVE` for each cue present after but not before. A save that
  replaces a point or resizes a loop therefore becomes a delete plus a save, and the
  bridge's existing delete/insert catalog handling stays exact. A repeated save that
  changes nothing enqueues nothing.
- `shared_media.c` keeps a 64-code-unit UTF-16 path for the loaded track, copied from
  the DB record at `+0x3C8` (`C:/PIONEER/USBANLZ/P.../<key>/ANLZ0000.DAT`).
- `struct edit` gains `u16 path[64]` after the existing pre-edit list. The request is
  456 bytes, inside the existing 512-byte exchange.
- The hello advertises a new `PERSIST_CAPABILITY` bit (8). An older firmware leaves the
  path empty and the bridge simply does not persist.

The path is the one the deck itself resolved, so the bridge does not need to parse
`export.pdb` or reproduce Pioneer's path hash.

The deck's list is capped at 10 entries. If the existing memory `PCOB` holds more than
10 records, the bridge refuses to rewrite that track (log and keep the live shared
state) rather than silently dropping cues it cannot represent.

### Bridge writer

`Metadata::exchange` gains a "changed" result. When a save/delete was accepted:

1. The export's metadata mutex stays locked, so edits serialize across all decks.
2. Read the ANLZ file named by the path.
3. Parse `PMAI` and its sections. Find the memory-cue `PCOB` (type 0). If it is
   missing, append a new empty type 0 `PCOB` after the last section (the common first
   cue case); this is a section, not a new file or directory.
4. Build a new `PCPT` list from the authoritative cue list:
   - sort by start, then loop end;
   - keep an existing `PCPT` byte-for-byte when its `time`/`loop` convert to the list
     cue's start/end frames, so untouched cues keep their original times and fields;
   - synthesize new point cues the way the stock player writes them: `PCPT`, header
     length `0x1C`, total length `0x38`, cue number 0, type 1, divisor 1000, time in
     ms, loop end `0xFFFFFFFF`, `+0x14 = 0x00010000`, `+0x18 = 0xFFFFFFFF`;
   - synthesize new loops the way the stock player writes them: type 2, divisor 150,
     time = start frame * 2, loop end = end frame * 2 + 1, `+0x10 = 1`,
     `+0x18 = 0xFFFF0001`, `+0x28 = start frame`, `+0x30 = 0xFFFFFFFF`;
   - point frame-to-ms is rounded **up** (`(frame * 1000 + 74) / 75`) so the deck's
     floored `time * 75 / divisor` reload recovers the exact frame. New points use
     the rekordbox-export point form (divisor 1000); the 850 trace's stock point
     records also use divisor 1000, while loops use 150.
5. Replace the `PCOB` payload, rebuild the file, and update the `PMAI` total length.
   All other sections, including hot cues (`PCOB` type 1), stay byte-for-byte.
6. Write the file.

Writing backends:

- **Image:** open the image read-write and rewrite the existing ANLZ file through a
  small in-tree FAT16/FAT32 writer. It follows the 8.3 path components, reads the old
  cluster chain, allocates or frees clusters as needed, updates every FAT copy and the
  directory entry size, and writes the new bytes. FAT12 is rejected with a clear error.
  This writer touches only image files; no new crate dependency is needed.
- **Real USB volume:** the volume is mounted by macOS. `Volume` keeps the exact mount
  path and media ID. Before every write it re-checks that the BSD name still maps to
  the same media ID and that the mount path still exists, so a reused disk name or a
  remounted volume cannot redirect the write. It writes a temporary file in the same
  directory, fsyncs it and renames it over the ANLZ. This keeps the host filesystem's
  FAT cache coherent. Raw reads by the deck continue through `/dev/rdiskN`. The
  watcher treats a mount-path change for the same media ID as a remove/re-add so the
  stored path cannot go stale.

If the write fails (read-only image, ejected stick, malformed ANLZ, missing file), the
live shared edit still succeeds. The bridge keeps that track's `(track, path)` pending
and retries on the next metadata exchange, so a transient failure (e.g. a stick that
was briefly busy) does not require a new edit. A later edit replaces the pending
state. The error is logged when it first occurs and when the retry succeeds; repeated
identical failures are not logged every 500 ms.

Path handling rejects empty paths, `..`, absolute paths after the drive prefix, and
paths that do not end in `ANLZ*.DAT`. The accepted path is relative to the volume root
(`PIONEER/...` or `.PIONEER/...`).

## What the operator sees

- A saved memory cue or loop is on the library immediately. Restart the bridge, or put
  the stick into a deck's USB-A port, and the cues are still there.
- On a read-only source: the edit is shared until the export is removed or the bridge
  exits, and the bridge warns that it could not save to the source.
- The bridge still shares cues live on both decks, so neither deck needs a remount.
- Reloading the same track on the same mount without a remount is **not** a persistence
  test: the deck may still use its cached FAT/directory view and the ANLZ manager's
  cached file. Live sharing covers that session. Persistence is verified after a
  remount, bridge restart, or the stick moving to another deck.

## Testing

- Unit tests for the ANLZ rewriter: golden `PMAI`/`PCOB` fixture, add/delete a point and
  a loop, replace an existing cue, preserve untouched records byte-for-byte, unchanged
  hot cues and other sections, `PMAI` length updates, point vs loop divisors and times,
  and a missing memory `PCOB`.
- Unit tests for path normalization and rejection.
- Unit tests for the FAT writer using a generated FAT16 image and a FAT32 image: grow a
  file across a cluster boundary, shrink it, delete all cues (zero-length rewrite), keep
  every other file byte-identical, and read the result back with the same reader.
- Unit test for the mounted-path writer on a temporary directory tree.
- Emulator integration (new or extended check): copy a fixture image, run one bridge
  with two decks, save a loop on A, recall it on B, delete it on B, save a point on A,
  replace a cue on A with a different position; stop the bridge; parse the image with
  `pyfatfs` and check the memory-cue `PCOB` (including the exact PCPT fields the stock
  player writes); restart the bridge and verify the remaining cues load and recall on a
  deck. Include a failed write against a read-only copy, verify the live edit still
  works and the source is unchanged.
- The existing shared-media check is updated to expect and verify the persisted ANLZ
  change on a writable source. A separate read-only run proves the fallback.
- Physical stick write-back and the macOS mounted-path flush remain a bench item.

## Risks / open points

- The in-tree FAT writer is the riskiest new code. It is used only for image exports,
  never for a real stick (those go through macOS's FAT driver). It refuses FAT12 and any
  inconsistent chain, and allocates before it changes data. A read-only image falls back
  to read-only serving.
- The deck's DB record path and the ANLZ PCPT layout were verified in the emulator
  (`+0x3C8` path, `PCPT` fields). Physical decks use the same MAIN 1.13 layout.
- A real stick mounted by macOS needs the mounted-path write to be visible to the
  bridge's raw reads. The writer fsyncs before returning; physical validation is still
  required.
- The current shared protocol caps a track list at 10 cues, matching the deck.
