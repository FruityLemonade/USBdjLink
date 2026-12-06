# CDJ-850 1.43 — Experimental + USB link

`C850MAIN.UPD` was built from the original Pioneer 1.13 update with the Experimental + USB link selections and validated by the patcher.

SHA-256 `7e445fb328c439845a8e52e4ffb77c30253282861fbf7090022ac9a0be9d02fb`

INFO Page 2 sends its own two-bar grids and suppresses the waveform and active-cue marker. INFO Page 1 shows the waveform and its cue marker again when you return to it.

QEMU panel captures with an active loop verified both page transitions and one set of beat-grid packets per phase burst. All 34 bridge unit tests passed. Physical display verification is pending.
