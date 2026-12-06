# CDJ-850 1.44 — Experimental + USB link

`C850MAIN.UPD` was built from the original Pioneer 1.13 update with the Experimental + USB link selections and validated by the patcher.

SHA-256 `81831d9ef2c42a48608ce14372e02bdc3e3c2ec770e5240f3bbd95b9b23285c1`

Adds a shared Tag List per export and a durable set History on top of 1.43. **TAG TRACK** changes on one linked deck reach the others, including a **TAG LIST** view that is already open, and a deck that connects later replays the list. The bridge appends each deck's plays to `export.pdb` as `HISTORY nnn`, one playlist per bridge run.

The shared played-marker table now holds 2048 tracks (was 4096) to keep the payload under a QEMU-observed size limit. Payload end is `0x0DE7243C`.

QEMU: `check_usbb_tag_list.py` passed all four checks twice, and `check_usbb_history.py` passed both. `check_usbb_shared_media.py` passes all seven checks with a bridge built after this image: the bridge now writes memory cues in the stock linked `PCOB` form, which the deck needs to reload them after a restart. A stock USB-A deck also loads the cue the bridge wrote. The firmware image is unchanged by that fix. All 46 bridge unit tests passed. Physical verification is pending.
