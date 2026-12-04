# CDJ-850 1.40 — Experimental + USB link

The browser patcher built this local update from Pioneer v1.13 using **Experimental + USB link** and version label **1.40**. Pair it with a bridge built from the same workspace.

SHA-256 of `C850MAIN.UPD` is `a51042a5f1bdea300d5476f6b6c5e223c5ff52638eb8a339db70ded55581e214`.

- Decks mounting the same export share **MEMORY** and **DELETE** edits for saved cues and loops.
- After 60 seconds of accumulated playback, the played marker appears in Browse on both decks.
- The bridge holds shared edits in memory for the lifetime of the export. Other block writes go to each deck's temporary overlay.

The patcher validator, bridge tests, and standalone Browse tests passed. Physical qualification is pending. [Two-deck emulator check](../../../tools/check_usbb_shared_media.py) · [Block protocol](../../../docs/cdj850-block-layer.md)
