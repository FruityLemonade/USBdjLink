# SPDX-License-Identifier: GPL-2.0-or-later
"""CDJ-850 MAIN 1.13 USB-B sector transfer on the function interrupt path."""

from sigpatch import Anchor, PoolRedirect

MODS = {
    'usbb_sector': PoolRedirect(
        what='USB-B EP0 sector transfer in PC mode',
        target='main',
        fw_versions=('1.13',),
        # 0x0C10B222 loads the USB function handler from 0x0C10B3A8.
        anchor=Anchor(sig=[0xD664, 0x6062, 0x8801, 0x8B02, 0xD263, 0x422B, 0x0009,
                           0x8802, 0x8901, 0x8803, 0x8B02, 0xD261, 0x422B, 0x0009,
                           0x006B, 0xD65D, 0x6062, 0x8801, 0x8B02, 0xD25E, 0x422B, 0xE407],
                      index=11, literal=True),
        old=0x0C10D298,
        routine='payload:usbb_sector_irq',
    ),
}
