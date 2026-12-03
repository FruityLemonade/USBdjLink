# Firmware patcher

The browser patcher published at <https://fruitylemonade.github.io/USBdjLink/>. It is the [cdj-850-mods](https://github.com/FruityLemonade/cdj-850-mods) patcher (commit `9341f09`, emulator `7f75171`) with two changes:

- `patcher.py` offers two builds: **Experimental + USB link** (the cdj-850-mods Experimental mods plus `usbb_link`) and **Restore stock**.
- `vendor/mods/players/cdj850.py` adds the usbb_link pool words `0x0C064DBC` and `0x0C10B3A8` to `GATED_BOOT_POOLS`, so the validator accepts them in the boot-critical closure.

`build.py` copies [`firmware/mods/usbb_link`](../firmware/mods/usbb_link) into `vendor/mods/usbb_link` before building, so that folder stays the only copy. Git ignores the mirrored folder and `dist/`.

## Building

Install the [CDJ-850 SH-2A toolchain](https://github.com/FruityLemonade/cdj-850-emulator/blob/main/scripts/build/sh_elf_toolchain.sh) and point `CDJ850_SH_ELF` at its prefix, then run from the repository root:

```sh
CDJ850_SH_ELF=~/Documents/cdj-nxs2/tools/sh-elf/bin/sh-elf- python3 patcher/build.py
python3 -m http.server 8123 --directory patcher/dist
```

The [pages workflow](../.github/workflows/pages.yml) runs the same build on every push that touches `patcher/` or `firmware/mods/` and publishes `main` with GitHub Pages.

`sync_vendor.py path/to/cdj-850-emulator` replaces `vendor/` with an emulator checkout's tools and mods. Until the emulator commits the two pool words, a sync drops them, so add them back before building.

The patching runs in a Web Worker on a pinned Pyodide runtime from jsDelivr. The firmware file never leaves the browser. See [LICENSE](LICENSE) (GPL-2.0-or-later, as upstream).
