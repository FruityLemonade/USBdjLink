# SPDX-License-Identifier: GPL-2.0-or-later
"""CDJ-850 MAIN 1.13: USB+PC selects an export served by USBdjLink.

The deck switches its USB controller to the B port and displays the computer's
drives. The selected export mounts as C for the stock USB browser.
"""
from sigpatch import Anchor, PoolRedirect

PAYLOAD_COMMON = ('c850_ui',)

MODS = {
    'usbb_link': PoolRedirect(
        what='USBdjLink: fetch the drive list and mount the selected export from the MSC poll task',
        target='main',
        fw_versions=('1.13',),
        # The MSC poll task 0x0C01D70A: the LUN getter 0x0C01C634 through pool
        # 0x0C01D76C (index 2), read nowhere else; called once a pass.
        anchor=Anchor(sig=[0x7FF4, 0xDB16, 0xDC17, 0xDA17, 0x0D00, 0x03E8, 0xE900, 0xE801,
                           0x4B0B, 0x64D3, 0x4C0B],
                      index=2, literal=True),
        old=0x0C01C634,
        routine='payload:usbb_link_poll',
    ),
    'usbb_link_irq': PoolRedirect(
        what='USBdjLink: the link interface, its EP0 requests and its two bulk pipes',
        target='main',
        fw_versions=('1.13',),
        # 0x0C10B222 loads the USB function handler from 0x0C10B3A8.
        anchor=Anchor(sig=[0xD664, 0x6062, 0x8801, 0x8B02, 0xD263, 0x422B, 0x0009,
                           0x8802, 0x8901, 0x8803, 0x8B02, 0xD261, 0x422B, 0x0009,
                           0x006B, 0xD65D, 0x6062, 0x8801, 0x8B02, 0xD25E, 0x422B, 0xE407],
                      index=11, literal=True),
        old=0x0C10D298,
        routine='payload:usbb_link_irq',
    ),
    'usbb_link_source': PoolRedirect(
        what='USBdjLink: keep USB-B connected when the USB source is entered',
        target='main',
        fw_versions=('1.13',),
        # player_enter_usb_source 0x0C0EEFB0 calls 0x0C10B432 (message 29 to the
        # USB task, which in function mode soft-disconnects USB-B through
        # 0x0C0D1A90) through pool 0x0C0EF1F4, read nowhere else.
        anchor=Anchor(sig=[0x4F22, 0xD190, 0x414B, 0xE400, 0xD18F, 0x2140, 0xD58F, 0x450B,
                           0xE400, 0xE700],
                      index=1, literal=True),
        old=0x0C10B432,
        routine='payload:usbb_link_enter_source',
    ),
    'usbb_link_keys': PoolRedirect(
        what='USBdjLink: recognize USB+PC and handle the drive list controls',
        target='main',
        fw_versions=('1.13',),
        anchor=Anchor(sig=[0x4F16, 0x4BF0, 0xD33E, 0x434B, 0xD63E, 0x6060],
                      index=2, literal=True),
        old=0x0C0EB388,
        routine='payload:c850_ui_tick',
    ),
    'usbb_link_display': PoolRedirect(
        what='USBdjLink: show drive names and selection on the browse display',
        target='main',
        fw_versions=('1.13',),
        # Text rows are serialized through pool 0x0C064DBC, after the header.
        anchor=Anchor(sig=[0x2622, 0xD33F, 0x434B, 0xD33F, 0x434B, 0xD13F, 0x5011, 0x8801],
                      index=3, literal=True),
        old=0x0C066046,
        routine='payload:usbb_link_display',
    ),
}
