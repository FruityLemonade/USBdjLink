# Handoff — persistent memory cues and loops

**Date:** 4 December 2026
**Repository:** `/Users/julius/Documents/USBdjLink`
**Branch:** `main` (local; `persist-cue-edits` was merged fast-forward and deleted)
**HEAD:** `f55380c` — `Fix cue persistence review findings`
**Feature base:** `90dcad5` — `Pick up Codex's shared-media and sync work`
**Remote:** not pushed. `main` is 6 commits ahead of `origin/main`.

This handoff is for an agent who needs to verify the work, not to redo it.
Read the spec and plan first:

- `docs/superpowers/specs/2026-12-04-persist-cue-edits-design.md`
- `docs/superpowers/plans/2026-12-04-persist-cue-edits.md`

## What the work does

The bridge now saves CDJ-850 memory cues and loops into the source export, in
the same file a CDJ-850 writes on USB-A:

```
<PIONEER or .PIONEER>/USBANLZ/P.../<key>/ANLZ0000.DAT
```

Only the memory-cue `PCOB` (type 0) is rewritten. Hot cues (`PCOB` type 1) and
every other ANLZ section are preserved byte for byte. Live two-deck sharing
still works through the existing metadata exchange. The source is written by
one coordinated bridge writer; the decks never forward raw FAT writes to it.

Default behaviour is on. Image exports are opened read-write when possible. A
read-only image or stick keeps the live shared edit, warns once, and leaves the
source unchanged. Writes that fail are retried on the next metadata exchange.

## Commit range

| Commit | Contents |
| --- | --- |
| `90dcad5` | Baseline: Codex's uncommitted shared-media, phase and tempo work, committed before this feature. |
| `1d5592f` | Design and implementation plan. |
| `29a66c0` | Firmware/catalogue protocol: ANLZ path, complete delete/save diff, `PERSIST_CAPABILITY`. |
| `13b1298` | `src/anlz.rs` memory-PCOB rewriter and `src/fat.rs` FAT16/FAT32 file writer. |
| `80b1074` | `Export::write_cues`, pending retry, metadata-lock persistence, mount path and media checks. |
| `b9a3e89` | README/block-layer/roadmap/checklist updates, two-deck check assertions, 1.41 build notes. |
| `f55380c` | Fixes from the fresh-context code review (see below). |

`git diff --stat 90dcad5..f55380c` is the feature diff. Note that it includes
the whole baseline commit's files because the feature base is `90dcad5`, not
`7d652d6`.

## Verification commands that currently pass

```sh
cd /Users/julius/Documents/USBdjLink
git status --short                 # expected: empty
git log -1 --oneline               # expected: f55380c Fix cue persistence review findings
cargo test --locked                # expected: 34 passed; 0 failed
python3 -m py_compile tools/*.py   # expected: no output
git diff --check                   # expected: no output
```

The tests that matter most:

```sh
cargo test --locked anlz::tests::point_times_round_trip_exactly
cargo test --locked anlz::tests::rewrites_memory_pcob_and_keeps_hot_cues
cargo test --locked anlz::tests::a_bad_pcpt_length_is_rejected
cargo test --locked anlz::tests::a_short_pcob_is_rejected
cargo test --locked anlz::tests::two_memory_pcobs_are_rejected
cargo test --locked fat::tests::grows_and_shrinks_an_existing_file
cargo test --locked fat::tests::fat32_round_trip
cargo test --locked fat::tests::rejects_a_fat_that_cannot_cover_the_clusters
cargo test --locked link::tests::image_export_write_cues_updates_the_anlz
cargo test --locked link::tests::mount_write_replaces_the_file_and_cleans_up
cargo test --locked volumes::tests::mount_source_reports_the_root_volume
```

## The one open verification: the two-deck emulator run

**This is the most important thing to check, and it is not currently passing.**

The check is `tools/check_usbb_shared_media.py`. It was extended to:

- copy the stick so the user's image is untouched;
- run the save/delete/point sequence on two decks;
- stop the bridge and compare every image file, expecting only the track's
  `ANLZ0000.DAT` to change;
- parse the memory `PCOB`, assert its cues and `PMAI` total;
- restart the bridge with the same image and reload the cues;
- run a read-only copy, save a cue, and assert the image hash is unchanged and
  the bridge logged the read-only fallback.

In this environment the run stalls before any cue is saved:

```
TimeoutError: could not reach the TRACK category
```

The display is stuck on

```
mode=0x01 tag=25/02/03 [.ARTIST.] | [.ALBUM.] | [.TRACK.]
```

The live rotary/enter injection does not move the stock browser to the TRACK
category after the link drive is mounted. This was reproduced with:

- the 1.41 firmware built from this tree;
- the older `/tmp/usbdjlink-shared-media/flash.bin` (1.40), with the same
  bridge and the baseline shared-media check;
- the original live `turn(2)` and a later panel-script variant using
  `rot+2`.

The baseline check also failed at the same category screen with the old
firmware, so the first thing to determine is whether this is an emulator/panel
key-injection environment problem or a real link-mode browser-key regression.
Do not assume the persistence path is broken until a clean emulator or physical
run reaches the cue save.

### Reproducing the emulator setup

The emulator checkout is `~/Documents/cdj-nxs2`. Build its flash and payload
with the full USBdjLink mod list from the README:

```sh
export CDJ850_EMU_DIR="$HOME/Documents/cdj-nxs2"
mkdir -p /tmp/usbdjlink-persist
(
  cd "$CDJ850_EMU_DIR"
  python3 mods/patch_main.py --model cdj850 --flash extract/cdj850/flash_cdj850.bin \
    /tmp/usbdjlink-persist/flash.bin \
    usbb_link usbb_link_irq usbb_link_source usbb_link_keys \
    usbb_link_display usbb_phase_display usbb_phase_tx \
    usbb_tempo_keys usbb_tempo_pitch usbb_tempo_display usbb_tempo_flash \
    usbb_save_cue usbb_delete_cue usbb_store_memory_cue \
    usbb_remove_memory_cue usbb_remove_legacy_cue
  python3 mods/payloadbuild.py /tmp/usbdjlink-persist/payload.bin usbb_link
)
cargo build --locked
```

Use a GRID128 fixture image. The one used in the runs was
`/tmp/usbdjlink-tempo-codex.yFI78K/GRID128.img`; the check copies it into the
work directory. Run:

```sh
"$CDJ850_EMU_DIR/.venv/bin/python" tools/check_usbb_shared_media.py \
  --flash /tmp/usbdjlink-persist/flash.bin \
  --map /tmp/usbdjlink-persist/payload.map \
  --stick /tmp/usbdjlink-tempo-codex.yFI78K/GRID128.img \
  --work-dir /tmp/usbdjlink-persist/verify \
  --limit 180
```

Expected if the harness is healthy: the six `PASS` lines, including
`PASS the source image changed only in the track ANLZ and holds the final cues`
and `PASS the persisted point and the other cues survive a bridge restart`.

The check file itself is committed. `check_usbb_phase.py` was left with its
original `turn(2)` navigation; an intermediate panel-script `enter_link`/
`scripted_load` experiment was reverted because it also failed and is not part
of the tree.

## What the fresh-context review found and what was fixed

The review is not repeated here. It found one Critical and nine Important
issues. `f55380c` fixed them:

- **Critical:** point cue times were rounded to nearest ms, but the deck floors
  `time * 75 / divisor` on reload, so most points came back one frame early.
  Points now use a ceiling conversion (`(frame * 1000 + 74) / 75`), with a
  property test over representative frames.
- Malformed `PCPT` header/total lengths, a short `PCOB`, and multiple memory
  `PCOB`s are refused with `InvalidData`; tests assert the source bytes are not
  rewritten.
- `.PIONEER` now maps to `PIONEER` for the macOS mount path as well as images.
- `Volume::check` now verifies the mount path's `statfs` source as well as the
  media ID, so a remounted or reused path cannot redirect a write. This added
  `libc` as a macOS-only dependency; `Cargo.lock` is updated.
- FAT32 zero-length rewrites update the FSInfo free count.
- The FAT size is validated against the cluster count, so a corrupt BPB cannot
  make the allocator hand out another file's clusters.
- New loops use the stock out `+1` (`end * 2 + 1`). Points keep the
  rekordbox-export divisor-1000 form because the 850 trace's stock point
  records use divisor 1000; loops use the stock divisor 150. (Superseded 2026-12-06: a USB-A capture shows stock points also use divisor 150 with linked records; the bridge now writes that form.) This decision is
  recorded in the spec and plan.
- Added tests for `write_mount`, `Volume::check` (via `mount_source`), a full
  `Export::write_cues` image round-trip, FAT32 shrink/zero, and the check's
  `PMAI` total and read-only ready state.
- The firmware reserves room for two full cue lists before the stock cue
  handler so `publish_edit` cannot drop the whole replacement diff.

### Deferred minors (not fixed)

- `PCOB +0x10`/`+0x14` unknown fields are preserved rather than recomputed.
- `Metadata::edit` compares the four position words the ANLZ writer does not
  persist; a change limited to those words can be a disk no-op.
- The two-deck check finds the track ANLZ by title text and still allows ±1
  frame for pre-existing cues.
- Image writes are in place; a process crash mid-write can tear the image.
  Mount writes use temp-file/rename. A copy-on-write image backend or a
  read/write lock would close this.
- The emulator replacement scenario and the two-deck end-to-end run are still
  open (see above).

## 1.41 firmware build

**Local file:** `firmware/build/cdj850-1.41-experimental-usbb-link/C850MAIN.UPD`
(git-ignored; `BUILD.md` is tracked).
**SHA-256:** `72788e1d158312edcf74eddc90100bd2dee966ecc3fb491a72dca33eb4e7d369`

It was built from the original v1.13 UPD at
`~/Documents/cdj850-emu/C850MAIN.UPD` with the browser patcher's
`experimental_link` selections. The payload includes this tree's
`firmware/mods/usbb_link` sources.

To rebuild:

```sh
cd /Users/julius/Documents/USBdjLink
CDJ850_SH_ELF="$HOME/Documents/cdj-nxs2/tools/sh-elf/bin/sh-elf-" python3 patcher/build.py
# Extract the new payload group from patcher/dist/assets/<new>/patcher.zip
# into patcher/payloads/, then:
CDJ850_SH_ELF="$HOME/Documents/cdj-nxs2/tools/sh-elf/bin/sh-elf-" python3 - <<'PY'
import sys
from pathlib import Path
sys.path[:0] = ['patcher', 'patcher/vendor', 'patcher/vendor/mods',
                'patcher/vendor/scripts/firmware']
import patcher
stock = Path.home() / 'Documents' / 'cdj850-emu' / 'C850MAIN.UPD'
out = patcher.patch_update(stock.read_bytes(), 'experimental_link', '1.41', print)
Path('firmware/build/cdj850-1.41-experimental-usbb-link/C850MAIN.UPD').write_bytes(out)
PY
shasum -a 256 firmware/build/cdj850-1.41-experimental-usbb-link/C850MAIN.UPD
```

`patcher/payloads/`, `patcher/dist/`, and the `.UPD` are generated and ignored;
remove `patcher/payloads/` after the build to keep the tree clean.

## Physical bench checklist

Use a real CDJ-850 with the 1.41 UPD and `link-usb` from this tree:

1. Insert a FAT stick or serve the image; press **USB+PC**; open the export.
2. Save a memory point and a loop. Confirm the bridge log does not report a
   persistence error.
3. Stop the bridge; restart it; reload the track. Confirm the cues reload and
   recall at the intended frames.
4. Stop the bridge, eject the stick, put it in the deck's USB-A port. Confirm
   the cues are visible and recall correctly.
5. Compare the source image with `pyfatfs`: only the track's `ANLZ0000.DAT`
   content should differ; verify the `PMAI` total equals the file length.
6. Repeat with a write-protected stick/image. Confirm live sharing still works,
   the source hash is unchanged, and the bridge logged `source is read-only`.
7. Run the check's replacement scenario manually: recall an existing cue, move
   and save **MEMORY** over the same start, and confirm the old record is gone
   on disk and on the other deck.

## Where to look

| Area | Files |
| --- | --- |
| Protocol, path, applied edits, pending | `src/metadata.rs` |
| ANLZ memory-PCOB rewrite | `src/anlz.rs` |
| FAT16/FAT32 image writer | `src/fat.rs` |
| Export writer, mount write, retry, lock | `src/link.rs` |
| USB mount path and media check | `src/volumes.rs` |
| Firmware cue diff and ANLZ path | `firmware/mods/usbb_link/cdj850/payload/shared_media.c` |
| Hello capability | `firmware/mods/usbb_link/cdj850/payload/link.c` |
| Two-deck persistence check | `tools/check_usbb_shared_media.py` |
| Design and plan | `docs/superpowers/{specs,plans}/2026-12-04-persist-cue-edits-*.md` |
| 1.41 build notes | `firmware/build/cdj850-1.41-experimental-usbb-link/BUILD.md` |

## Bottom line for the verifier

The writer, protocol, firmware build and unit tests are green. The end-to-end
two-deck persistence proof is not: the emulator's browser-key injection stalls
before a cue is saved. Verify that first, then run the physical checklist
before treating the feature as production-ready.
