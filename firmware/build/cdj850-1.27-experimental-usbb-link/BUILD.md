# CDJ-850 1.27 update: Experimental build + usbb_link

`C850MAIN.UPD` is the CDJ-850 MAIN update, label **1.27**, built from the original v1.13 file (SHA-256 `12ed3453…beac3b7`).

SHA-256 of `C850MAIN.UPD`: `223146497e54cc8c33647cf79a08cb17d185e3014bbdab4d230fea83b725f6df`

## Mods

The developmental build is the **Experimental** build of the [cdj-850-mods patcher](https://fruitylemonade.github.io/cdj-850-mods/) ([source](https://github.com/FruityLemonade/cdj-850-mods), checked out at `sites/cdj850-patcher`), from `origin/main` (commit `9341f09`, emulator `7f75171`). It has 16 mods:

| Group | Mods |
| --- | --- |
| Standard, always on | version_display, bpm999, flac, tempo_wide, loop_resize, auto_standby |
| Standard, switchable | quant_loops, bpm_decimals, bpm_lock, phase_meter, info_order, browse |
| Known issues | hot_cues, waveform, loop_roll |
| Experimental | hires |

Plus the link mod from `firmware/mods/usbb_link`: `usbb_link`, `usbb_link_irq`, `usbb_link_source`, `usbb_link_keys`, `usbb_link_display`.

## Build

The patcher's vendored tools were extracted from `origin/main` into a scratch folder. `usbb_link` was copied in, and the patch was run with the emulator's SH-2A toolchain:

```bash
CDJ850_SH_ELF=~/Documents/cdj-nxs2/tools/sh-elf/bin/sh-elf- \
  python3 patch_update.py --version 1.27 \
  ~/Documents/cdj850-emu/C850MAIN.UPD firmware/build/cdj850-1.27-experimental-usbb-link/C850MAIN.UPD \
  version_display bpm999 flac tempo_wide loop_resize auto_standby quant_loops bpm_decimals \
  bpm_lock phase_meter info_order browse hot_cues waveform loop_roll hires \
  usbb_link usbb_link_irq usbb_link_source usbb_link_keys usbb_link_display
```

One change was needed. The patcher's `players/cdj850.py` allowlist (`GATED_BOOT_POOLS`) did not yet include the two usbb_link pool words, `0x0C064DBC` and `0x0C10B3A8`. The emulator's uncommitted working copy lists both. The scratch copy adds them, and the validator still checks each word's generated service gate. The same change is on the patcher branch `usbb-link-gated-pools` (commit `48f3f6b` off `origin/main`, not pushed).

## Checks

The validator passed on the output with "all checks passed". It confirmed the label 1.27, the boot SHA-256 and sum16, the 107 declared writes, and the boot-critical pool overlaps. The validator's own not-checked list still applies: the patched code has not been run.

**Untested:** the image has not been run in the emulator or on a deck. Keep the original v1.13 update for recovery.
