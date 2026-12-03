# Firmware mods

Payload mods for CDJ-850 MAIN 1.13, built with the emulator checkout's `mods/patch_main.py` and `mods/payloadbuild.py`.

| Mod | Routines to select | What it does |
| --- | --- | --- |
| `usbb_sector` | `usbb_sector` | Serves one 512-byte sector over EP0 in PC mode (milestone 1). |
| `usbb_ramdisk` | `usbb_ramdisk` | Mounts a FAT image linked into the payload as drive `C`. The image is `cdj850/payload/include/usbb_ramdisk.img`, built by `tools/make_ram_image.py`. |
| `usbb_link` | `usbb_link usbb_link_irq usbb_link_source usbb_link_keys usbb_link_display` (all five are in its `MOD_ENV`) | Opens a computer-drive selector on USB+PC. The selected export mounts as `C` over the rear port's vendor interface (bulk OUT `0x04`, bulk IN `0x85`). |

The emulator's tools only find mods directly under its `mods` folder, so link each one there. Run this once per checkout:

```sh
export CDJ850_EMU_DIR=~/Documents/cdj-nxs2
for m in usbb_sector usbb_ramdisk usbb_link; do
  ln -sfn "$PWD/firmware/mods/$m" "$CDJ850_EMU_DIR/mods/$m"
done
```

The links in `~/Documents/cdj-nxs2/mods` are relative (`../../USBdjLink/firmware/mods/<mod>`), so they break if either folder moves.
