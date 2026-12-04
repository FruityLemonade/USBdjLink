# Firmware patcher

The browser patcher published at <https://fruitylemonade.github.io/USBdjLink/> is based on the [cdj-850-mods](https://github.com/FruityLemonade/cdj-850-mods) patcher (commit `9341f09`, emulator `7f75171`).

- `patcher.py` offers two builds: **Experimental + USB link** and **Restore stock**. In the experimental build, USBdjLink supplies the INFO Page 2 phase meter in place of the upstream standalone `phase_meter` mod.
- With **BROWSE MODS** enabled, tap **MENU** on a track in the open playlist to cycle **BPM → KEY → DEFAULT**. The played marker appears after 60 seconds of accumulated playback.
- The USB link's display, USB interrupt and tempo pitch redirects use service gates. The phase display and Waveform share the service-gated saved-cue serializer.

`build.py` copies [`firmware/mods/usbb_link`](../firmware/mods/usbb_link) into `vendor/mods/usbb_link` before building, so that folder stays the only copy. Git ignores the mirrored folder and `dist/`.

## Building

Install the [CDJ-850 SH-2A toolchain](https://github.com/FruityLemonade/cdj-850-emulator/blob/main/scripts/build/sh_elf_toolchain.sh) and point `CDJ850_SH_ELF` at its prefix, then run from the repository root:

```sh
CDJ850_SH_ELF=~/Documents/cdj-nxs2/tools/sh-elf/bin/sh-elf- python3 patcher/build.py
python3 -m http.server 8123 --directory patcher/dist
```

The [pages workflow](../.github/workflows/pages.yml) runs the same build on every push that touches `patcher/` or `firmware/mods/` and publishes `main` with GitHub Pages.

`sync_vendor.py path/to/cdj-850-emulator` replaces `vendor/` with an emulator checkout's tools and mods. Use a checkout with the matching Browse, Waveform and service-gate changes.

The patching runs in a Web Worker on a pinned Pyodide runtime from jsDelivr. The firmware file never leaves the browser. See [LICENSE](LICENSE) (GPL-2.0-or-later, as upstream).
