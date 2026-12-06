# CDJ-850 1.42 — Experimental + USB link

`C850MAIN.UPD` was built from the original Pioneer 1.13 update with the Experimental + USB link selections and validated by the patcher.

SHA-256 `1173e78f432fdefa18e5e32c64f71e4796afe780bb43b9e79e357a3f23eb6d94`

- **Beat Sync** aligns downbeats by gradually bending playback speed within the selected tempo range. Large offsets take several seconds to close.
- **INFO Page 2** displays two bars for each deck. The wider markers are downbeats.
- **Jog nudges** use the stock bend. Phase correction resumes 450 ms after the wheel stops moving.
- **Quantized Play** starts the follower at the next matching position in the master's bar.

Use the existing USBdjLink bridge with both decks. Engage Beat Sync on the follower with **BEAT SELECT + INFO**, then open INFO Page 2 to watch alignment. Use the [two-deck bench checklist](../../../docs/cdj850-phase-3-checklist.md) for audio timing, jog response, and master handoff.

The bridge's 34 unit tests passed. On the packaged firmware, QEMU verified the two-bar panel output and forward and backward jog nudges. One synchronized playhead trace closed an offset of about one beat to a median of 0.028 beat after lock. Other runs lost sustained lock when guest playback rates diverged. With aligned emulator timing, quantized Play started within 0.024 beat of the target bar position and master handoff on pause preserved playback speed. The track-end handoff check timed out before the emulated track reached its end. Physical audio measurements are pending.
