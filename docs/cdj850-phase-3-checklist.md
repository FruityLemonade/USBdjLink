# Phase 3 bench checklist — timing and master handoff

Use two rear USB-B sessions on the same bridge. The firmware on both decks must expose **INFO → Page 2**, Tempo Sync, Beat Sync and Quantize. Record the exact build on each deck because the 1.38 throughput result and the current sync build are separate qualification records. [Roadmap](roadmap.md) · [Sync controls](../README.md#align-beats-on-two-cdj-850s)

## Capture both decks

- Record one analog output from each deck on two channels of the same interface, at 48 kHz or higher, with effects and automatic level adjustments disabled. Label the channels A and B. Use a single recording file per trial.
- Start with tracks whose grid beats coincide with isolated audible clicks. Include a pair with different grid BPMs so fader pickup and handoff happen at a pitch visibly different from the fader setting. Use the same click track on both decks with Sync off for a reference run.
- Record the track titles, grid BPMs, tempo ranges, Quantize setting, and markings for each control press. Keep the bridge log and panel video if available. Use a long click track for measurements during a deck load or seek that may take several seconds.

## Measure timing and recovery

| Trial | What to exercise | What to record |
| --- | --- | --- |
| Settled alignment | Start the master and follower deliberately off beat, then engage Beat Sync on the follower. Capture at least 20 seconds of simultaneous playback after **BEAT SYNC** appears. Repeat with the decks exchanged, and run once from the same export and once from separate exports. | Lock time, both roles, matched beat count, median signed and 95th-percentile absolute offsets in ms, and any missing beats or audio gaps. |
| Quantized Play | With Beat Sync and Quantize on, cue or pause the follower at an audible grid beat. Press PLAY between master beats. Repeat from different parts of the beat. | For each attempt, record the intended master beat and the offset of the follower's first onset in ms. Record missed starts or an extra beat of delay separately. |
| Fader pickup | Use Tempo Sync and a follower pitch visibly displaced from its physical fader. Exit sync and move the fader slowly through the held pitch. Repeat after automatic promotion. | Applied speed before and after the crossing, **MATCH FADER** behavior, and any step in audible beat spacing. |
| Grid and transport | Repeat with a track whose grid BPM changes. Cue, jog, loop and reload a track on the follower while the master keeps playing. Use an audible marker at the grid change and note the loop length. Re-engage sync if the reload clears it. | Loop or cue result, whether correction suspends and resumes, re-lock time and any audible discontinuity on either channel. |
| Master handoff | With both tracks playing and locked, pause the master, then resume it once the follower takes over. Reset and repeat as the master reaches natural track end, then with the master's USB cable disconnected. Swap deck roles and repeat. | Which deck reports **SYNC MASTER** before and after, handoff time, and the promoted deck's audible beat spacing and applied pitch on each side of the event. Confirm the former master does not take the role back on resume or reconnect. |

For the settled result, identify corresponding grid-aligned audible onsets on both channels. For each pair, subtract the master onset time from the follower onset time. Positive values mean the follower is late. Use the sample rate to convert sample differences to milliseconds, and keep the signed offsets and the measurement window with the recording. Keep missing or ambiguous onsets in the trial notes. For a changing grid, pair each onset with its corresponding beat through the change.

Use the roadmap's proposed settled target of **95th-percentile absolute offset ≤ 27 ms** after lock. Report the quantized-start measurements and fader pickup separately. Record any cases where an operator needed to choose a master explicitly, with the controls used and both decks' displayed roles. Use those observations to decide whether to add **Set Master**.
