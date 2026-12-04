# Persist Cue Edits Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Save memory cues and loops into the source export's ANLZ file, exactly where a CDJ-850 writes them from USB-A, while keeping the bridge's live two-deck sharing.

**Architecture:** The deck sends its `ANLZ0000.DAT` path and every cue-list difference over the existing metadata exchange. One bridge-side writer rewrites only the memory-cue `PCOB` (type 0) in that ANLZ file: an in-tree FAT16/FAT32 file rewriter for images, and a temp-file/rename through the macOS mount point for real sticks. The decks never write raw blocks to the source.

**Tech Stack:** Rust 2021, existing `nusb` link, no new crates; CDJ-850 MAIN 1.13 payload C (`firmware/mods/usbb_link`), existing emulator/patcher checks.

**Spec:** `docs/superpowers/specs/2026-12-04-persist-cue-edits-design.md`

## Global Constraints

- Persistence is on by default for `link` and `link-usb`; `serve` (NBD) stays read-only.
- Only memory cues and loops are persisted. Played markers, history and hot cues are unchanged.
- The source is written by one coordinated writer per export; never forward deck raw block writes to it.
- A read-only or unwritable source must still serve and share edits live; log the fallback once and keep the source unchanged.
- FAT12 is refused with a clear error. Images use the in-tree FAT writer; real sticks use the macOS mount path, never raw writes.
- The ANLZ rewrite preserves every section except the memory-cue `PCOB` (type 0), including hot cues (`PCOB` type 1), byte for byte.
- The deck's cue list is capped at 10. Refuse to rewrite a track whose existing memory `PCOB` has more than 10 records.
- Path handling rejects empty paths, `..`, absolute paths, and anything not ending in `ANLZ*.DAT`; `.PIONEER` maps to the 8.3 `PIONEER` directory.
- The hello capability bit is `8` (`PERSIST_CAPABILITY`); the bridge persists only when the bit is present and the path is non-empty.
- `cargo test --locked` and `git diff --check` must pass at every commit.

## Review Focus

- A malformed or truncated ANLZ must leave the source unchanged, not partially rewritten.
- A missing memory `PCOB` must append one instead of failing the first cue save.
- The FAT writer must not lose or corrupt other files when a file grows across a cluster boundary, shrinks, or becomes zero-length.
- Two decks saving/deleting on the same export must serialize and end with both edits in the ANLZ.
- A real stick whose mount path changed or whose BSD name was reused must fail the write, not write to the wrong media.
- The stock MEMORY handler can replace or evict a cue; the ANLZ must not keep the old record.

---

### Task 1: Extend the metadata protocol with the ANLZ path and complete edit differences

**Files:**
- Modify: `firmware/mods/usbb_link/cdj850/payload/shared_media.c`
- Modify: `firmware/mods/usbb_link/cdj850/payload/link.c:612-635` (hello)
- Modify: `src/metadata.rs`
- Test: `src/metadata.rs` (unit tests)

**Interfaces:**
- Consumes: existing `struct edit`, `wire.request`, `publish_edit`, `Metadata::exchange`.
- Produces:
  - `pub(crate) const PERSIST_CAPABILITY: u8 = 8;` in `src/link.rs`.
  - `pub(crate) fn path(data: &[u8; BYTES]) -> Option<String>` in `src/metadata.rs`.
  - `pub(crate) fn cue_list(&self, track: u32) -> Vec<[u32; 7]>` in `src/metadata.rs`.
  - `Metadata::exchange(...) -> ([u8; BYTES], Option<Applied>)` where `Applied { operation: u32, track: u32 }` marks an accepted `SAVE_CUE`/`DELETE_CUE`.
  - `PATH_OFFSET = 328`, `PATH_UNITS = 64` in `src/metadata.rs`.

- [ ] **Step 1: Write the failing Rust path test**

```rust
#[test]
fn path_is_read_from_the_edit_tail() {
    let mut data = [0; BYTES];
    let text: Vec<u16> = "C:/PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT".encode_utf16().collect();
    for (i, unit) in text.iter().enumerate() {
        data[PATH_OFFSET + i * 2..PATH_OFFSET + i * 2 + 2].copy_from_slice(&unit.to_be_bytes());
    }
    assert_eq!(path(&data).as_deref(), Some("C:/PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT"));
}
```

- [ ] **Step 2: Run it and confirm it fails**

Run: `cargo test --locked metadata::tests::path_is_read_from_the_edit_tail`
Expected: FAIL because `PATH_OFFSET`/`path` do not exist.

- [ ] **Step 3: Implement the path field and parser**

In `src/metadata.rs`, add the constants and:

```rust
pub(crate) fn path(data: &[u8; BYTES]) -> Option<String> {
    let mut units = Vec::new();
    for chunk in data[PATH_OFFSET..PATH_OFFSET + PATH_UNITS * 2].chunks_exact(2) {
        let unit = u16::from_be_bytes([chunk[0], chunk[1]]);
        if unit == 0 { break; }
        units.push(unit);
    }
    (!units.is_empty()).then(|| String::from_utf16_lossy(&units))
}
```

Add `cue_list` returning `self.cues.get(&track).map(|c| c.entries.values().copied().collect()).unwrap_or_default()`.

- [ ] **Step 4: Add the failing metadata replacement test**

```rust
#[test]
fn a_save_that_replaces_a_cue_removes_the_old_entry() {
    let mut metadata = Metadata::default();
    let original = [0, 100, 0, 0, 0, 0, 0];
    let replacement = [0, 200, 0, 0, 0, 0, 0];
    let mut serial = 0;
    replace_list(&mut metadata, &mut serial, &[original]);
    replace_list(&mut metadata, &mut serial, &[replacement]);
    assert_eq!(metadata.cue_list(42), vec![replacement]);
}
```

(`replace_list` is a test helper that sends a `SAVE_CUE` with the pre-edit list and the new cue, mirroring the two edits Task 1 sends.)

- [ ] **Step 5: Implement `exchange`'s applied result and replacement-aware test helper**

Change `exchange` to return `([u8; BYTES], Option<Applied>)`. Keep `last_edit` duplicate suppression. Return `Some(Applied)` only when a `SAVE_CUE`/`DELETE_CUE` actually changed the catalog. For `SAVE_CUE`, insert as now; for `DELETE_CUE`, remove as now; the firmware will send a DELETE edit for a replaced cue before the SAVE edit.

- [ ] **Step 6: Run the Rust tests**

Run: `cargo test --locked metadata`
Expected: PASS.

- [ ] **Step 7: Update the firmware wire struct and hello**

In `shared_media.c`:
- Add `u16 path[64];` at the end of `struct edit`.
- Add `#define DB_RECORD_ANLZ_PATH 0x3C8u` and a `static u16 current_anlz_path[64];`.
- In `current_track()`, after finding `row`, copy the UTF-16 path from `(const volatile u16 *)(row + DB_RECORD_ANLZ_PATH)` up to 63 units, NUL-terminated; clear it when `row`/track is invalid.
- In `shared_media_prepare()`, copy `current_anlz_path` into `wire.request.edit.path` before returning.
- Add a compile-time size guard: `typedef char shared_media_request_fits[(sizeof(wire.request) <= SHARED_MEDIA_BYTES) ? 1 : -1];`
- In `publish_edit()`, enqueue **all** differences: each pre-edit cue absent from post-edit becomes `DELETE_CUE`; each post-edit cue absent from pre-edit becomes `SAVE_CUE`. Use the existing `same_cue` comparison. Check capacity for the whole diff before enqueuing (leave at least the diff count free slots); flash `LINK BUSY` and skip if not.
- In `link.c` `serve_hello`, OR `PERSIST_CAPABILITY` (`8`) into `p[7]`.

- [ ] **Step 8: Build the payload and run the existing shared-media check**

Build the patched flash/payload with the documented `patch_main.py`/`payloadbuild.py` commands and run:

```sh
"$CDJ850_EMU_DIR/.venv/bin/python" tools/check_usbb_shared_media.py \
  --flash /tmp/usbdjlink-link-flash.bin --map /tmp/usbb_link_payload.map \
  --stick /tmp/usbdjlink-link.img --work-dir /tmp/usbdjlink-persist-check
```

Expected: the existing live-share assertions pass. The check's source-checksum assertion is not yet changed; expect it to fail after the first persisted edit. That failure is the next task's target.

- [ ] **Step 9: Commit**

```bash
git add src/metadata.rs firmware/mods/usbb_link/cdj850/payload/shared_media.c \
  firmware/mods/usbb_link/cdj850/payload/link.c
git commit -m "Send the ANLZ path and every cue edit difference"
```

---

### Task 2: Rewrite the memory-cue PCOB in an ANLZ file

**Files:**
- Create: `src/anlz.rs`
- Modify: `src/main.rs` (add `mod anlz;`)
- Test: `src/anlz.rs` (unit tests)

**Interfaces:**
- Consumes: `&[[u32; 7]]` cue records (`[flags, start, end, position0..3]`).
- Produces: `pub(crate) fn rewrite_memory_cues(data: &[u8], cues: &[[u32; 7]]) -> io::Result<Vec<u8>>`.

- [ ] **Step 1: Write the failing point/loop test**

```rust
#[test]
fn rewrites_memory_pcob_and_keeps_hot_cues() {
    let original = fixture_with_point(22500);
    let out = rewrite_memory_cues(&original, &[[0, 1687, 0, 0, 0, 0, 0], [1, 2250, 2340, 0, 0, 0, 0]]).unwrap();
    let pcobs = parse_pcobs(&out);
    assert_eq!(pcobs[1].len(), 2);       // type 0: original point + new loop
    assert_eq!(pcobs[0], parse_pcobs(&original)[0]); // type 1 hot cues untouched
    assert_eq!(be32(&out, 8) as usize, out.len());
}
```

- [ ] **Step 2: Run it and confirm it fails**

Run: `cargo test --locked anlz::tests::rewrites_memory_pcob_and_keeps_hot_cues`
Expected: FAIL because `src/anlz.rs` does not exist.

- [ ] **Step 3: Implement `rewrite_memory_cues`**

Implement `PMAI`/section parsing with `InvalidData` on malformed input:
- top-level `PMAI` header length 28; inner sections start at that length; inner and outer totals must match the file length.
- find `PCOB` type 0; if absent, append a new one with `header_len = 0x18`, count 0, `+0x14 = 0xFFFFFFFF`.
- preserve an existing `PCPT` byte-for-byte when `frames = units * 75 / divisor` matches the cue's start (and loop end); use type 1/type 2 to decide.
- new point: type 1, divisor 1000, `time = (frame * 1000 + 74) / 75` (ceiling so the deck floors back to the exact frame), loop `0xFFFFFFFF`, `+0x14 = 0x00010000`, `+0x18 = 0xFFFFFFFF`.
- new loop: type 2, divisor 150, `time = start * 2`, loop `end * 2 + 1`, `+0x10 = 1`, `+0x18 = 0xFFFF0001`, `+0x28 = start`, `+0x30 = 0xFFFFFFFF`.
- refuse if the existing type 0 count is greater than 10 or any `PCPT` is not 56 bytes.
- rebuild the file with the new `PCOB`, update the `PMAI` total at offset 8, and keep every other section byte-for-byte.

- [ ] **Step 4: Add tests for delete-all, missing PCOB, and replacement**

- Deleting all cues produces a type 0 `PCOB` with count 0 and leaves type 1 unchanged.
- A file with no type 0 `PCOB` gains one at the end.
- A cue whose start matches an existing point but whose end is a loop produces a new type 2 record and removes the old point.

- [ ] **Step 5: Run the ANLZ tests**

Run: `cargo test --locked anlz`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add src/anlz.rs src/main.rs
git commit -m "Rewrite the ANLZ memory-cue section"
```

---

### Task 3: Rewrite an existing file through FAT16/FAT32

**Files:**
- Create: `src/fat.rs`
- Modify: `src/main.rs` (add `mod fat;`)
- Test: `src/fat.rs` (unit tests)

**Interfaces:**
- Consumes: a `BlockDevice` with `read_at`/`write_at`/`len`.
- Produces:
  - `pub(crate) trait BlockDevice`
  - `pub(crate) struct FileDevice` with `FileDevice::new(file: File, base: u64, len: u64)`
  - `pub(crate) struct Volume<D: BlockDevice>` with `Volume::new(device: D) -> io::Result<Self>`, `read_file(&self, path: &str) -> io::Result<Vec<u8>>`, `write_file(&self, path: &str, data: &[u8]) -> io::Result<()>`.

- [ ] **Step 1: Write the failing FAT16 grow/shrink test**

Build an in-memory 4 MiB FAT16 volume with the path `PIONEER/USBANLZ/P07A/0001E2B4/ANLZ0000.DAT` and a 1500-byte file. Then:
- write 5000 bytes, read it back, assert equality and that a second file is unchanged;
- write 100 bytes, read it back, assert equality;
- write zero bytes, assert the entry size/first cluster are zero and the file reads empty.

- [ ] **Step 2: Run it and confirm it fails**

Run: `cargo test --locked fat::tests::grows_and_shrinks_an_existing_file`
Expected: FAIL because `src/fat.rs` does not exist.

- [ ] **Step 3: Implement the FAT parser and reader**

Parse the BPB at the volume start: 512-byte sectors, sectors per cluster, reserved sectors, FAT count, root entries, total sectors, FAT size, root cluster. Derive FAT16/FAT32; reject FAT12 (`root_entries != 0` and cluster count < 4085) with `InvalidInput`.

Implement 8.3 path resolution:
- normalize `C:/...` and leading `/`; reject `.`/`..`; map `.PIONEER` to `PIONEER`;
- walk directories from the fixed root (FAT16) or root cluster chain (FAT32), skipping deleted entries, volume labels, LFN entries and `.`/`..`;
- match the 11-byte name case-insensitively; return the entry offset, attributes, first cluster and size.

Implement `read_file` by following the FAT chain, with a cycle/length sanity limit.

- [ ] **Step 4: Implement `write_file`**

- Grow: allocate free clusters before writing; link them; write data; update the directory entry first-cluster and size last.
- Shrink: write the smaller directory entry first, then free trailing clusters and set the last retained FAT entry to EOC.
- Zero length: set size/first cluster to zero first, then free the chain.
- Update every FAT copy for each changed entry. For FAT32, update the FSInfo free count when its signatures are valid.
- Write full data clusters, sync, and return.

- [ ] **Step 5: Add FAT32 and failure tests**

- A FAT32 volume with `root_entries = 0` resolves the same path and grows/shrinks.
- A path with `..` or a missing component fails without changing any bytes.
- A volume with no free cluster fails before changing the file.
- A FAT12 volume fails with `InvalidInput`.

- [ ] **Step 6: Run the FAT tests**

Run: `cargo test --locked fat`
Expected: PASS.

- [ ] **Step 7: Commit**

```bash
git add src/fat.rs src/main.rs
git commit -m "Add a FAT16/FAT32 file rewriter for image exports"
```

---

### Task 4: Wire persistence into the export and player

**Files:**
- Modify: `src/link.rs`
- Modify: `src/main.rs`
- Modify: `src/volumes.rs`
- Test: `src/link.rs` (unit tests), `src/volumes.rs` (if testable)

**Interfaces:**
- Consumes: `metadata::path`, `metadata::cue_list`, `metadata::exchange` from Task 1; `anlz::rewrite_memory_cues` from Task 2; `fat::Volume`/`FileDevice` from Task 3; `Volume` mount path from `volumes.rs`.
- Produces:
  - `Export::write_cues(&self, path: &str, cues: &[[u32; 7]]) -> io::Result<()>`
  - `Export::retry_pending(&self) -> io::Result<()>`
  - `PERSIST_CAPABILITY: u8 = 8` and `Player.persist_cap: bool`
  - `Volume.path: PathBuf`, `Volume::check(&self) -> io::Result<()>`, watcher path-change handling.

- [ ] **Step 1: Open image exports read-write with a read-only fallback**

Change `Export::open` to try `OpenOptions::new().read(true).write(true).open(path)`; on `PermissionDenied`/`ReadOnlyFilesystem`, fall back to `File::open(path)`, set `writable = false`, and print one warning. Store `image_path` and `writable` in `Backing::Image { file, path, writable }`. `Export::usb` stores the mount path from `Volume`.

- [ ] **Step 2: Add the writer and pending retry**

- `write_cues` normalizes the path, reads the current ANLZ (via `fat::Volume` for an image, `std::fs::read` for a mount path), calls `anlz::rewrite_memory_cues`, and if the bytes changed writes them back.
- Image: open `OpenOptions::read(true).write(true)`, build `fat::Volume`, `write_file`.
- Mount: verify `Volume::check()` (media ID and path still match), write a temp file `.<name>.usbdjlink-tmp` in the same directory, `sync_all`, rename over the ANLZ, then sync the directory best-effort.
- `retry_pending` locks `export.metadata`, takes `pending: Option<(u32, String)>`, gets `cue_list`, and calls `write_cues`; on failure put the pending back. Log the first failure and the success only.
- Add `pending: Option<(u32, String)>` to `Metadata`.

- [ ] **Step 3: Persist on an accepted metadata edit**

In `serve_request`'s `CMD_METADATA` branch, parse `metadata::path(data)`, hold the metadata mutex across `exchange`, and if the returned `Applied` is a cue edit and `player.persist_cap` and the export is writable, call `export.write_cues`. On error, set `metadata.pending`. Before each exchange, call `export.retry_pending` (or retry after; use one lock order).

- [ ] **Step 4: Set the capability in `serve_player`**

After the hello, set `player.persist_cap = caps & PERSIST_CAPABILITY != 0`. If `--write` is gone, no CLI flag is needed; persistence is attempted for every export. If the cap is absent, do not persist and log once per attach.

- [ ] **Step 5: Add the mount path to `Volume` and revalidate it**

- `Volume { bsd, id, path: PathBuf }`.
- `Volume::check` verifies `media_id(&bsd) == Some(id)` and `path.is_dir()`.
- `Volume::open` uses the same check.
- `Watcher::update` stores `(id, path)`; if the media ID is the same but the mount path changed, remove and re-add the volume. `Export::usb` stores `volume.path.clone()`.

- [ ] **Step 6: Add unit tests**

- A `TestLink`-style metadata request with a path and a cue edit calls a fake writer? Refactor `Export::write_cues` to be testable with a temp image (use `pyfatfs`? no). At minimum test `metadata::path` and the `Applied` return; the FAT/ANLZ tests cover the writer.
- Test that a read-only image export has `writable == false` and `link` still serves (existing tests).
- Test `Volume::check` path/media mismatch with a fake path (if the macOS functions are not available on CI, gate the test).

- [ ] **Step 7: Run all Rust tests**

Run: `cargo test --locked`
Expected: PASS.

- [ ] **Step 8: Commit**

```bash
git add src/link.rs src/main.rs src/volumes.rs
git commit -m "Persist cue edits from the bridge writer"
```

---

### Task 5: Update the emulator check and verify persistence across a restart

**Files:**
- Modify: `tools/check_usbb_shared_media.py` (or add `tools/check_usbb_persist.py`)
- Test: the check itself

**Interfaces:**
- Consumes: the built firmware/payload and the bridge from Task 4.
- Produces: a check that fails on a missing/incorrect ANLZ persistence.

- [ ] **Step 1: Add a writable copy and expected ANLZ helper**

Copy the fixture image to a work directory before starting the bridge. After the two-deck save/delete/replace steps, stop the bridge and parse the copied image with `pyfatfs`:
- find the track's `ANLZ0000.DAT` (the path is in the run's bridge log or match the title);
- assert the memory `PCOB` (type 0) contains the expected cues and not the deleted/replaced ones;
- assert all other files (except `USBMNG.DAT`, which the deck mounts write to its overlay) are byte-identical;
- assert the `PMAI` total equals the file length.

- [ ] **Step 2: Restart and reload**

Start a new bridge with the same image and one deck; load the track; assert the remaining cues appear in the runtime list (`0x0CE649D4`) and a CALL recalls the saved point/loop. This proves the ANLZ, not just bridge memory.

- [ ] **Step 3: Add the read-only fallback case**

Copy the image, chmod it read-only (or use a read-only file), start the bridge, save a cue, assert live sharing works, stop, and assert the image bytes are unchanged and the bridge logged the fallback.

- [ ] **Step 4: Update the existing checksum assertion**

The current check asserts the source hash is identical. On a writable image, change it to assert the hash **changed only in the expected ANLZ file** (parse before/after with `pyfatfs` and compare every other file). Keep a read-only run that asserts an identical hash.

- [ ] **Step 5: Run the check**

Run the build commands from the README, then:

```sh
"$CDJ850_EMU_DIR/.venv/bin/python" tools/check_usbb_shared_media.py \
  --flash /tmp/usbdjlink-link-flash.bin --map /tmp/usbb_link_payload.map \
  --stick /tmp/usbdjlink-link.img --work-dir /tmp/usbdjlink-persist-final
```

Expected: all PASS lines, including persistence and restart reload.

- [ ] **Step 6: Commit**

```bash
git add tools/check_usbb_shared_media.py
git commit -m "Check persisted cue edits across a bridge restart"
```

---

### Task 6: Documentation and build notes

**Files:**
- Modify: `README.md`
- Modify: `docs/cdj850-block-layer.md`
- Modify: `docs/roadmap.md`
- Modify: `docs/cdj850-phase-2-checklist.md`
- Modify: `firmware/README.md`
- Create: `firmware/build/cdj850-1.41-experimental-usbb-link/BUILD.md`
- Test: `git diff --check`, Markdown review

- [ ] **Step 1: Update the README**

- Remove "The source export is read-only" and the "deck writes are held in memory" wording.
- State that memory cues and loops are written to the source's ANLZ `PCOB` by default; played markers remain session-shared; hot cues are unchanged.
- Explain the read-only fallback and that `serve` stays read-only.
- Update the shared-media section and the checksum warning.

- [ ] **Step 2: Update the protocol notes**

In `docs/cdj850-block-layer.md`, document:
- the `PERSIST_CAPABILITY` bit 8;
- the 64-unit UTF-16 path at DB record `+0x3C8`;
- the diff edits (a replacement is DELETE+SAVE);
- the ANLZ `PCOB` type 0 rewrite, stock PCPT fields, and that the bridge is the only writer.

- [ ] **Step 3: Update the roadmap and phase 2 checklist**

- Roadmap: shared edits now persist to the source; physical stick write-back remains open.
- Phase 2: replace the "source read-only" check with "persisted edits" plus a read-only fallback row; the checksum now changes only in the ANLZ on a writable source.

- [ ] **Step 4: Add the 1.41 build notes**

Build the patched `C850MAIN.UPD` with the same commands as 1.40, copy it (ignored) into `firmware/build/cdj850-1.41-experimental-usbb-link/`, record its SHA-256, and describe persistence. Update `firmware/README.md`'s mod table.

- [ ] **Step 5: Verify**

Run: `git diff --check && cargo test --locked && python3 -m py_compile tools/*.py`
Expected: no whitespace errors, all tests pass, no Python syntax errors.

- [ ] **Step 6: Commit**

```bash
git add README.md docs/cdj850-block-layer.md docs/roadmap.md \
  docs/cdj850-phase-2-checklist.md firmware/README.md \
  firmware/build/cdj850-1.41-experimental-usbb-link/BUILD.md
git commit -m "Document persistent cue edits and the 1.41 build"
```

---

## Self-Review

- **Spec coverage:** Task 1 covers the path/diff protocol; Task 2 the ANLZ rewrite; Task 3 the image FAT writer; Task 4 the mount path, read-only fallback, serialization and retry; Task 5 the integration/restart; Task 6 the docs and build. The real-stick physical run is explicitly left as a bench item.
- **Type consistency:** `metadata::path`, `metadata::cue_list`, `Applied`, `anlz::rewrite_memory_cues`, `fat::Volume`, `Export::write_cues`, `PERSIST_CAPABILITY` are named consistently across tasks.
- **Review Focus:** Each line above maps to a test in Tasks 2–5 (malformed/missing PCOB, FAT grow/shrink/zero, concurrent serialization via the metadata mutex, media-ID/path revalidation, read-only fallback, replacement diff).
- **Proportion:** The plan names interfaces and tests; the implementer writes the bodies, using the spec's exact PCPT and FAT field values.
