# CDJ-850 1.39 — Experimental + USB link

The browser patcher built this update from Pioneer v1.13 using the **Experimental + USB link** selection and version label **1.39**. The update stays local to the workspace.

SHA-256 of `C850MAIN.UPD` is `b56ece63824aff9e09423b96790e0c0ca321afa4618e8b0f42b4d5fa9e1c4231`.

- In an open USB playlist, tap **MENU** on a track to cycle **BPM → KEY → DEFAULT**. The deck refreshes the list at its current position.
- Browse adds the played marker at 60 seconds of accumulated playback.
- The phase display and waveform share the service-gated saved-cue serializer. The tempo pitch redirect also returns to its stock function in service mode.

The patcher validator accepted the update. The CDJ-850 browse tests passed at 59,999 ms and 60,000 ms. QEMU cycled the live playlist through all three orders over USB-B using the packaged firmware. The two-deck checks passed for the phase display, Tempo Sync, fader pickup and peer disconnect. Physical qualification for this build is pending. [Patcher source](../../../patcher/README.md) · [Roadmap](../../../docs/roadmap.md)
