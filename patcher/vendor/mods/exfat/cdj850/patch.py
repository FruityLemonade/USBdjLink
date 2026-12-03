# SPDX-License-Identifier: GPL-2.0-or-later
"""exFAT USB sticks (docs/cdj850-modding.md 4b.14; C in ../payload and payload/).

Two pool redirects inside the stick's mount (usb_volume_mount 0x0C01D10A,
outside the boot-critical closure) let an exFAT volume mount. The other 25
are the type-3 (USB FAT library) backend pool words of the file-system
dispatcher 0x0C10E150..0x0C10ED9C: every one of them is inside the
boot-critical closure (the USB firmware update reads its file through them),
so each is in players/cdj850.GATED_BOOT_POOLS and reaches the payload only
through the service-mode gate: in an update the stock FAT code runs, and the
update file has to be on a FAT stick as before. Each payload routine hands
FAT volumes straight to the stock function it replaced.

Anchors: six halfwords somewhere near each reader (some dispatchers are
byte-identical around the load itself), `index` from there to the mov.l;
each verified unique in MAIN 1.13 by tests/test_cdj850_exfat.py.
"""
from sigpatch import Anchor, PoolRedirect

# (name, pool word, stock function, anchor sig, index, reader)
CALLS = (
    ("part_scan", 0x0C01D224, 0x0C098830, [0xD236, 0x420B, 0x64E3, 0x4011, 0x8F74, 0xEDFF], 0, 0xc01d14a),
    ("bpb", 0x0C01D22C, 0x0C098748, [0xD22D, 0x420B, 0x64E3, 0x88FF, 0x8B05, 0xD52C], 0, 0xc01d174),
    ("open", 0x0C10E304, 0x0C091714, [0xD25A, 0x420B, 0x65D3, 0xD157, 0x6412, 0x4415], 0, 0xc10e198),
    ("open_at", 0x0C10E310, 0x0C0973EC, [0xD23E, 0x420B, 0x67B3, 0xD138, 0x6412, 0x4415], 0, 0xc10e214),
    ("close", 0x0C10E318, 0x0C0923DC, [0xD227, 0x420B, 0x64E3, 0xD61F, 0x6462, 0x4415], 0, 0xc10e278),
    ("flush", 0x0C10E328, 0x0C092766, [0xD113, 0x410B, 0x2570, 0xE600, 0xD50F, 0xA001], -9, 0xc10e2ca),
    ("read", 0x0C10E590, 0x0C092EEA, [0xD28A, 0x420B, 0x67C3, 0xA009, 0x0009, 0xD986], 0, 0xc10e366),
    ("write", 0x0C10E5A0, 0x0C0932BE, [0xD264, 0x420B, 0x64D3, 0xA008, 0x0009, 0x0429], 0, 0xc10e40e),
    ("seek", 0x0C10E5AC, 0x0C0939A4, [0xD252, 0x422B, 0x6413, 0x6142, 0xE00C, 0x3211], 0, 0xc10e462),
    ("tell", 0x0C10E5B4, 0x0C093D50, [0xE0FF, 0xD249, 0x422B, 0x0009, 0x6142, 0xE00C], 1, 0xc10e48e),
    ("eof", 0x0C10E5BC, 0x0C093D8E, [0xD240, 0x422B, 0x0009, 0x4F22, 0x6641, 0xE761], 0, 0xc10e4ba),
    ("op_e4c0", 0x0C10E5C0, 0x0C093DD8, [0xE09D, 0xE0F4, 0x4F26, 0x006B, 0x4F22, 0x6641], -18, 0xc10e4fe),
    ("remove", 0x0C10E5C8, 0x0C09424C, [0xD115, 0x410B, 0x2570, 0xE600, 0xD507, 0xA027], -9, 0xc10e564),
    ("rename", 0x0C10E800, 0x0C09A0A8, [0xE561, 0x6263, 0x862D, 0x622E, 0x3253, 0x8B1B], -25, 0xc10e614),
    ("getattr", 0x0C10E808, 0x0C09AF06, [0xD264, 0x424B, 0xA008, 0x0009, 0xD263, 0x420B], 0, 0xc10e674),
    ("setattr", 0x0C10E818, 0x0C09A90A, [0x6513, 0xD244, 0x422B, 0x6513, 0x000B, 0xE09D], -2, 0xc10e702),
    ("size", 0x0C10E83C, 0x0C09B6F0, [0xD213, 0x422B, 0x0009, 0x0CEE, 0x7404, 0x0C1E], 0, 0xc10e7ee),
    ("truncate", 0x0C10EA64, 0x0C09B3BA, [0xD27F, 0x422B, 0x0009, 0x4F22, 0x6641, 0xE561], 0, 0xc10e864),
    ("mkdir", 0x0C10EA70, 0x0C09BDC4, [0xD16F, 0x410B, 0x2570, 0xE600, 0xD56B, 0xA003], -9, 0xc10e8a4),
    ("dir_open", 0x0C10EA78, 0x0C09C5A4, [0xD25D, 0x7F04, 0x422B, 0x4F26, 0xD55C, 0x454B], 0, 0xc10e902),
    ("dir_open_at", 0x0C10EA88, 0x0C097AE0, [0xD23F, 0x420B, 0x6573, 0xA015, 0x0009, 0x6073], 0, 0xc10e988),
    ("dir_close", 0x0C10EA90, 0x0C09CA0A, [0xD229, 0x4EF4, 0x422B, 0x0009, 0xD128, 0x410B], 0, 0xc10e9e8),
    ("dir_read", 0x0C10EAA0, 0x0C097F4A, [0xE000, 0xD21C, 0x422B, 0x0009, 0x6142, 0xE00C], 1, 0xc10ea2c),
    ("space_total", 0x0C10ECC8, 0x0C09B79E, [0x4E0B, 0x6673, 0xA003, 0x0009, 0xA001, 0xE000], -6, 0xc10eadc),
    ("space_free", 0x0C10ECD0, 0x0C09B8C6, [0x4E0B, 0x6673, 0xA003, 0x0009, 0xA001, 0xE09D], -6, 0xc10eb2e),
    ("label", 0x0C10ECDC, 0x0C09C5E0, [0xDE48, 0x4E0B, 0x64D3, 0x2008, 0x8B13, 0x57FC], 0, 0xc10ebb8),
    ("shortpath", 0x0C10ED94, 0x0C0945C8, [0xD211, 0x422B, 0x6513, 0x4EF0, 0xEE00, 0xD50F], 0, 0xc10ed4e),
)

# The dispatcher's pool words (all but the two of the mount).
GATED = frozenset(pool for name, pool, *_ in CALLS if name not in ("part_scan", "bpb"))

WHAT = {
    "part_scan": "mount: an exFAT volume when the stock partition scan finds no FAT one",
    "bpb": "mount: the volume figures of an exFAT boot sector",
    "open": "fopen",
    "open_at": "open by directory location",
    "close": "fclose",
    "flush": "fflush",
    "read": "fread",
    "write": "fwrite",
    "seek": "fseek",
    "tell": "ftell",
    "eof": "feof",
    "op_e4c0": "path op 0x0C10E4C0 (refused)",
    "remove": "remove",
    "rename": "rename",
    "getattr": "attributes",
    "setattr": "set attributes",
    "size": "file size",
    "truncate": "truncate (chsize)",
    "mkdir": "mkdir",
    "dir_open": "opendir by path",
    "dir_open_at": "opendir by location",
    "dir_close": "closedir",
    "dir_read": "readdir",
    "space_total": "volume size",
    "space_free": "free space",
    "label": "volume label",
    "shortpath": "8.3 path",
}


def _redirect(name, pool, old, sig, index):
    return PoolRedirect(what="exFAT: " + WHAT[name], target="main", fw_versions=("1.13",),
                        anchor=Anchor(sig=list(sig), index=index, literal=True),
                        old=old, routine="payload:exfat_" + name)


MODS = {("exfat" if name == "part_scan" else "exfat_" + name): _redirect(name, pool, old, sig, index)
        for name, pool, old, sig, index, _ in CALLS}
