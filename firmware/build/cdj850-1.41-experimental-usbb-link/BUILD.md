# CDJ-850 1.41 — Experimental + USB link

The browser patcher builds this local update from Pioneer v1.13 using **Experimental + USB link** and version label **1.41**. Pair it with a bridge built from the same workspace.

SHA-256 of `C850MAIN.UPD` is `e1ffeab5ac60c6ae8c43e3b6e742ad5571ffb6f6d6782153be97efba03380d52`.

- Memory cues and loops are shared live and, on a writable export, written to the track's `PIONEER/USBANLZ/.../ANLZ0000.DAT` memory-cue section.
- A save that replaces a cue or resizes a loop is published as a delete plus a save, so the bridge's catalogue and the ANLZ stay exact.
- A read-only image or stick keeps the live shared edit and warns that it could not be saved to the source.
- Played markers stay session-shared. Other block writes stay in each deck's temporary overlay.

The patcher validator, bridge tests, and ANLZ/FAT unit tests passed. The two-deck emulator persistence check is ready; the browser-key injection stalled in this environment, so physical and stable-emulator qualification remain pending. [Two-deck check](../../../tools/check_usbb_shared_media.py) · [Block protocol](../../../docs/cdj850-block-layer.md)
