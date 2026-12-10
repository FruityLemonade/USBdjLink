# SPDX-License-Identifier: GPL-2.0-or-later
"""Browser adapter for the emulator project's CDJ-850 tools, with the USBdjLink mod."""
import hashlib
import json
from pathlib import Path

import c850_repack as repack
import modelfw
import patch_main
import payloadbuild
import validate
from patch_update import conf_rows

MODEL = "cdj850"

# Every mod here except HIRES and LINK has been tested on a CDJ-850. This site
# offers one modded build: the cdj-850-mods Experimental set (Standard, the mods
# with minor known issues, and HIRES) plus the USBdjLink mod.
ALWAYS_ON = (
    "version_display",
    "bpm999",
    "flac",
    "tempo_wide",
    "loop_resize",
    "auto_standby",
    "wav_swap_half",
    "wav_one_pass",
    "beat_jump",
)
SWITCHABLE = (
    "quant_loops",
    "bpm_decimals",
    "bpm_lock",
    "info_order",
    "browse",
)
KNOWN_ISSUES = (
    "hot_cues",
    "waveform",
    "loop_roll",
)
# Always on in Experimental; no UTILITY item.
HIRES = (
    "hires",
)
# USBdjLink (firmware/mods/usbb_link, copied into vendor/mods by build.py).
# Emulator-tested only; no UTILITY item.
LINK = (
    "usbb_link",
)

ALWAYS_ON_LABELS = [
    "Version display (VERSION No. in UTILITY)",
    "BPM up to 999",
    "USB FLAC playback (16/24-bit, 44.1/48 kHz)",
    "USB WIDE tempo (±100%)",
    "Loop resize (CUE/LOOP CALL ◀ / ▶ in a loop)",
    "Auto standby (20 / 40 / 60 / 120 min, set in UTILITY)",
    "Faster USB WAV decode (byte-swaps only the decoded PCM)",
    "USB WAV decode in one pass (experimental)",
    "Beat Jump (prototype): BEAT SELECT + SEARCH ◀◀ / ▶▶ by the beat-loop size",
]
SWITCHABLE_LABELS = [
    "Quantized loops (UTILITY: QUANTIZE, QUANTIZE SIZE + BEAT SELECT + LOOP IN)",
    "BPM decimals in INFO (UTILITY: BPM DECIMALS)",
    "BPM lock, ±100% (UTILITY: BPM LOCK)",
    "USBdjLink phase meter on INFO Page 2 (UTILITY: PHASE METER)",
    "INFO screen order (UTILITY: INFO ORDER)",
    "Browse played markers & BPM/key sort (UTILITY: BROWSE MODS)",
]
HIRES_LABELS = [
    "96/88.2 kHz WAV/AIFF playback (experimental, emulator-tested only)",
]
LINK_LABELS = [
    "USBdjLink: rear USB-B exports, Tempo Sync (BEAT SELECT + TEMPO) and Beat Sync (BEAT SELECT + INFO)",
]
KNOWN_ISSUES_LABELS = [
    "Hot cues on BEAT 1/2/4 (UTILITY: HOT CUES + BEAT SELECT + RELOOP)",
    "Zoomed scrolling waveform (UTILITY: WAVEFORM, WAVE PLAYHEAD)",
    "Slip mode: loop roll, reverse, scratch & pause (UTILITY: SLIP MODE + BEAT SELECT + LOOP OUT)",
]

BUILDS = {
    "experimental_link": {
        "title": "Experimental + USB link",
        "badge": "Emulator-tested link",
        "description": (
            "The cdj-850-mods Experimental build plus USBdjLink, which mounts a computer's rekordbox "
            "export as the deck's USB source over the rear USB-B port. The link has only been tested "
            "in the emulator."
        ),
        "alwaysOn": ALWAYS_ON_LABELS + HIRES_LABELS + LINK_LABELS,
        "toggleable": SWITCHABLE_LABELS + KNOWN_ISSUES_LABELS,
        "mods": ALWAYS_ON + SWITCHABLE + KNOWN_ISSUES + HIRES + LINK,
    },
    "stock": {
        "title": "Restore stock",
        "badge": "Original",
        "description": (
            "The unmodified Pioneer v1.13 firmware with a new version number, "
            "to roll back over a modded build."
        ),
        "alwaysOn": [],
        "toggleable": [],
        "mods": (),
    },
}

rows = conf_rows()
MODS = {name: rows[name] for name in ALWAYS_ON + SWITCHABLE + KNOWN_ISSUES + HIRES + LINK}


def prebuilt_payload(folders, model):
    """Load the exact payload combination that the site compiled at build time."""
    key = "+".join(sorted(folders))
    base = Path(__file__).with_name("payloads") / key
    try:
        blob = base.with_suffix(".bin").read_bytes()
        symbols = json.loads(base.with_suffix(".json").read_text(encoding="utf-8"))
    except OSError as error:
        raise payloadbuild.PayloadError("Missing prebuilt payload for " + key) from error
    return payloadbuild.Payload(blob, symbols, tuple(folders), "", {})


def patch_update(stock, build_id, version, progress):
    if build_id not in BUILDS:
        raise ValueError("Choose a valid firmware build option.")
    if hashlib.sha256(stock).hexdigest() != modelfw.main_file(MODEL)[1]:
        raise ValueError("Choose the original CDJ-850 firmware version 1.13.")

    selections = BUILDS[build_id]["mods"]
    relabelled = repack.set_version(stock, version)
    if not selections:
        progress("Verifying the stock update…")
        if repack.check_upd(relabelled):
            raise ValueError("The stock update did not pass validation.")
        return relabelled

    progress("Applying modifications…")
    image = repack.unpack_main(stock)
    names = list(dict.fromkeys(patch for key in selections for patch in MODS[key]))
    names = patch_main.with_loader(names, MODEL)
    report, spans = {}, {}
    patched = patch_main.patch(image, names, MODEL, report, spans)
    if any(report.get(name, (None,))[0] not in ("applied", "present") for name in names):
        raise ValueError("A modification could not be applied.")
    if patched == image:
        raise ValueError("The selected build produced no changes.")

    progress("Compressing the modified firmware…")
    output = repack.build_upd(stock, patched, version=version)
    progress("Verifying the repacked update…")
    profile = patch_main.PATCH_SETS[MODEL].profile
    checks = validate.verify(
        stock, output, MODEL, {"main"}, {"main": spans}, {"main": profile}
    )
    if checks.exit_code:
        print(checks.text())
        raise ValueError("The repacked firmware did not pass validation.")
    return output
