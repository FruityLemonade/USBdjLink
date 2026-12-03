# SPDX-License-Identifier: GPL-2.0-or-later
"""CDJ-350 MAIN v1.14 patch and startup layout."""
from c850loader import Startup
from sigpatch import Cave, ImageProfile

# The panel power-on check clears the pending byte and latches 1 (USB) or
# 2 (CD) into the update-mode byte when the corresponding keys are held.
# Hook trampolines (browse_sort_results) go into five unused debug shell
# handlers, 0x0C017782..0x0C017BD0 (1,102 bytes), as on the CDJ-850: only the
# shell command table (0x0C1399EC.., read by the shell at 0x0C0175E8) points
# to them.
MAIN_PROFILE = ImageProfile(
    flash_base=0x0C000000, loadtab_off=0, loadtab_n=0,
    ram_base=None, ram_end=None, byteorder='>',
    cave=Cave(
        handlers=(b'show semaphore info', b'show event flag info',
                  b'show data queue info', b'show mail box info',
                  b'show mutex info'),
        end=b'show message buffer info',
        sha256='7b4f4bbae8f7698eea22c85453deb87e58c3989184174f55317cc927f189f905',
    ),
    gate=(0x0C1CAF3D, 0x0C1CAF4A),
)
LOADER_STARTUP = Startup(
    clear=0x0C0AE3F4, bounds=0x0C139864,
    statics=0x0C1CC678, statics_end=0x0DCC2D34, blob_addr=0x0C1CC700,
)

# These pool words fall in the static boot-critical closure: the USB audio
# words (flac) and utility_display's word for utility_draw_list (0x0C0666A4,
# read at 0x0C0665E8 only at UTILITY level 2; quant_loops' shared c350_ui
# list). The validator requires the stock branches of their service-mode gates.
GATED_BOOT_POOLS = frozenset((0x0C055BA4, 0x0C055634, 0x0C055644, 0x0C0B32D0, 0x0C0666A4))
