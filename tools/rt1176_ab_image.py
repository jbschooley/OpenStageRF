#!/usr/bin/env python3
"""Build the A/B rack's install image: one flat binary from NOR offset 0 holding the first stage,
erased boot records and a main image in slot A (boards/rt1176/src/slots.rs has the layout).

    tools/rt1176_ab_image.py out.bin FIRST_STAGE.bin MAIN.bin

FIRST_STAGE.bin: `rust-objcopy -O binary` of profiles/rt1176_first_stage (FCB at 0x400, IVT at
0x1000, at most 64 KiB).  MAIN.bin: a rack image linked for slot A (IVT self pointer 0x3002_1000).
The boot records (0x1_0000..0x2_0000) are written erased, so the first stage boots slot A by its
tag and the main records itself, confirmed, on its first boot.  Slot B is not touched.

The output also carries an image tag at 0x600 covering its whole length (the main's board name),
so it passes `rt1176_update.check_image` as a flat image from 0x3000_0000.  Install it through the
debug port: `tools/flash_rt1176.py out.bin --reset` (it erases only the sectors the image covers).
"""
import struct
import sys

import rt1176_update as u

FIRST_STAGE_BYTES = 0x1_0000
RECORDS = 0x1_0000
SLOT_A = 0x2_0000
SLOT_BYTES = 0x20_0000


def build(first_stage, main):
    if len(first_stage) > FIRST_STAGE_BYTES:
        raise SystemExit(f"first stage of {len(first_stage)} bytes: over {FIRST_STAGE_BYTES}")
    if first_stage[0x400:0x404] != b"FCFB" or first_stage[0x1000] != 0xD1:
        raise SystemExit("first stage: no FCB at 0x400 or IVT at 0x1000")
    if struct.unpack_from("<I", first_stage, 0x1014)[0] != u.FLASH_BASE + 0x1000:
        raise SystemExit("first stage: not linked at 0x3000_0000")
    if len(set(first_stage[0x600:0x620])) != 1:
        raise SystemExit("first stage: 0x600..0x620 not padding (the tag goes there)")
    if len(main) > SLOT_BYTES:
        raise SystemExit(f"main image of {len(main)} bytes: over the {SLOT_BYTES}-byte slot")
    if struct.unpack_from("<I", main, 0x1014)[0] != u.SLOT_LINK_BASE + 0x1000:
        raise SystemExit("main image: not linked for slot A (IVT self pointer not 0x3002_1000)")
    u.check_image(main)
    board = main[0x608:0x618].rstrip(b"\0")
    out = bytearray(b"\xff" * (SLOT_A + len(main)))
    out[:len(first_stage)] = first_stage
    out[SLOT_A:] = main
    out[0x600:0x620] = u.make_tag(board, len(out))
    u.check_image(bytes(out), board=board)
    return bytes(out)


def main():
    if len(sys.argv) != 4:
        raise SystemExit(__doc__)
    out = build(open(sys.argv[2], "rb").read(), open(sys.argv[3], "rb").read())
    open(sys.argv[1], "wb").write(out)
    print(f"{sys.argv[1]}: {len(out)} bytes (first stage, erased records, slot A)")


if __name__ == "__main__":
    main()
