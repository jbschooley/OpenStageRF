#!/usr/bin/env python3
"""Write an image to the VisionSOM-RT1176's boot NOR through the debugger and the boot ROM's
FlexSPI NOR API (no CMSIS flash algorithm).

The RAM flasher (tools/rt1176_ramflasher, built to target/rt1176_ramflasher.bin) is written to
ITCM and run on the halted M7; this script drives it through its mailbox in DTCM: init the ROM
driver from the image's own FCB (offset 0x400), read the JEDEC ID, back up the region it is
about to erase, erase only the sectors the image covers, program, CRC-check the NOR against the
image, and optionally reset the chip so it boots the new image.

Needs pyOCD (tested with 0.45.1; the carrier's LPC11U35 CMSIS-DAP at 500 kHz) and the image as a
flat binary starting at 0x3000_0000 (FCB at +0x400, IVT at +0x1000):

    tools/flash_rt1176.py image.bin                  erase + program + verify
    tools/flash_rt1176.py image.bin --reset          ... then reset the chip so it boots the new image
    tools/flash_rt1176.py --id                       only init the ROM driver and print the JEDEC ID
    tools/flash_rt1176.py --boot                     only reset the chip so it boots the NOR (no write)
    tools/flash_rt1176.py image.bin --fcb factory.bin  init from another image's FCB (offset 0x400)
    tools/flash_rt1176.py data.bin --offset 0x220000   write raw bytes at a NOR offset (the A/B
                                                     rack's slots, bench tests); the FCB is the
                                                     NOR's own (0x3000_0400) unless --fcb

Options: --probe <unique id> (default 0201800C, the VisionCB's on-board CMSIS-DAP), --target
(default mimxrt1170_cm7), --khz (default 500), --flasher <bin> (default: build
tools/rt1176_ramflasher with cargo + rust-objcopy into target/rt1176_ramflasher.bin),
--backup-dir <dir> (default ~/osrf_soak/rt1176_backups).
"""
import argparse
import os
import struct
import subprocess
import sys
import time
import zlib

from pyocd.core.helpers import ConnectHelper

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEFAULT_FLASHER = os.path.join(REPO, "target", "rt1176_ramflasher.bin")

MAILBOX = 0x2000_0000
STACK_TOP = 0x2000_F000
ENTRY = 0x40                  # flasher_entry (checked against the image's vector 1)
BUF = 0x2001_0000             # host buffer in DTCM
# 2026-10-22 RT1176 B0: a 64KiB ROM IP read corrupted its last word;
# 32KiB reads matched an independent AHB backup byte-for-byte and ROM CRC.
BUF_LEN = 0x8000              # bound ROM reads and program staging to 32KiB
SECTOR = 0x1000
PAGE = 0x100
MAGIC_READY = 0x5244_5952

CMD_INIT, CMD_ERASE, CMD_PROGRAM, CMD_CRC, CMD_READ, CMD_RESET = 1, 2, 3, 4, 5, 6
OFF_MAGIC, OFF_CMD, OFF_STATUS, OFF_A0, OFF_A1, OFF_A2, OFF_R0, OFF_R1, OFF_DONE, OFF_FCB = (
    0x00, 0x04, 0x08, 0x0C, 0x10, 0x14, 0x18, 0x1C, 0x20, 0x40)

ERRORS = {-1: "not initialised", -2: "bad arguments", -3: "no FCFB tag in the FCB",
          -4: "unknown command", -0x0FA0: "fault in the flasher"}

DIFPROG = 0x40C8_4800
CCR = 0xE000_ED14
MPU_CTRL = 0xE000_ED94
DEMCR = 0xE000_EDFC
DHCSR = 0xE000_EDF0
IOMUXC_LPSR_GPR26 = 0x40C0_C068
SRC_SRSR = 0x40C0_4010
SRC_GPR4 = 0x40C0_4020  # the ROM's runBootloader argument across its reset (seen 0xEB100000)
WDOG1_WCR = 0x4003_0000


def le_words(b):
    if len(b) % 4:
        b = b + b"\xff" * (4 - len(b) % 4)
    return list(struct.unpack("<%dI" % (len(b) // 4), b))


class Flasher:
    def __init__(self, target):
        self.t = target

    def call(self, cmd, a0=0, a1=0, a2=0, timeout=120.0):
        t = self.t
        t.write32(MAILBOX + OFF_A0, a0)
        t.write32(MAILBOX + OFF_A1, a1)
        t.write32(MAILBOX + OFF_A2, a2)
        t.write32(MAILBOX + OFF_STATUS, 0xFFFF_FFFF)
        t.write32(MAILBOX + OFF_CMD, cmd)
        end = time.time() + timeout
        while t.read32(MAILBOX + OFF_CMD) != 0:
            if time.time() > end:
                raise SystemExit(f"flasher: command {cmd} timed out (pc {t.read_core_register('pc'):#x})"
                                 if t.is_halted() else f"flasher: command {cmd} timed out")
            time.sleep(0.02)
        status = struct.unpack("<i", struct.pack("<I", t.read32(MAILBOX + OFF_STATUS)))[0]
        r0, r1 = t.read32(MAILBOX + OFF_R0), t.read32(MAILBOX + OFF_R1)
        if status != 0:
            raise SystemExit(f"flasher: command {cmd} failed: status {status} "
                             f"({ERRORS.get(status, 'ROM status')}), r0 {r0:#x} r1 {r1:#x}")
        return r0, r1


def start_flasher(t, blob):
    """Halt the M7, put the flasher in ITCM and run it."""
    t.halt()
    # The previous image may have handed USB/NOR operations to CM4. Halt it too
    # before the M7 RAM helper takes ownership of the same FlexSPI controller.
    m4 = t.aps[1]
    m4.write32(DHCSR, 0xA05F_0003)
    deadline = time.time() + 0.5
    while not m4.read32(DHCSR) & (1 << 17):
        if time.time() > deadline:
            raise SystemExit("CM4 did not halt; refusing concurrent NOR access")
        time.sleep(0.01)
    print("CM4 halted before ROM NOR access")
    print(f"halted at pc {t.read_core_register('pc'):#x}, sp {t.read_core_register('sp'):#x}")
    print(f"silicon DIFPROG {t.read32(DIFPROG):#x}")
    ccr = t.read32(CCR)
    if ccr & ((1 << 16) | (1 << 17)):
        # the flasher's mailbox and buffer are in DTCM (not cached), but the ROM driver's reads
        # and the debugger's view of OCRAM must not go through a stale cache: switch both off
        # (no clean: nothing of the halted program is kept)
        print(f"CCR {ccr:#x}: caches on, switching them off")
        t.write32(CCR, ccr & ~((1 << 16) | (1 << 17)))
    if t.read32(MPU_CTRL) & 1:
        print("MPU on, switching it off")
        t.write32(MPU_CTRL, 0)
    wdog = []
    for name, addr in (("WDOG1", 0x4003_0000), ("WDOG2", 0x4003_4000)):
        if t.read16(addr) & (1 << 2):
            wdog.append(name)
    for name, addr in (("RTWDOG3", 0x4003_8000), ("RTWDOG4", 0x40C1_0000)):
        if t.read32(addr) & (1 << 7):
            wdog.append(name)
    if wdog:
        print(f"warning: watchdog(s) enabled: {', '.join(wdog)} (the halted program left them on); "
              "a reset may interrupt the flasher")
    # RAM check: ITCM where the flasher goes, DTCM mailbox and buffer
    for addr in (0x0, 0x8000, MAILBOX, BUF, BUF + BUF_LEN - 4):
        t.write32(addr, 0xA5C3_5A3C ^ addr)
        if t.read32(addr) != 0xA5C3_5A3C ^ addr:
            raise SystemExit(f"RAM at {addr:#x} does not read back (FlexRAM not as expected)")
    words = le_words(blob)
    if words[1] & ~1 != ENTRY:
        raise SystemExit(f"flasher image entry {words[1]:#x}, expected {ENTRY | 1:#x}: rebuild it")
    t.write_memory_block32(0x0, words)
    if t.read_memory_block32(0x0, len(words)) != words:
        raise SystemExit("flasher image did not read back from ITCM")
    t.write_memory_block32(MAILBOX, [0] * (0x240 // 4))
    t.write_core_register("sp", STACK_TOP)
    t.write_core_register("msp", STACK_TOP)
    t.write_core_register("pc", ENTRY)
    t.write_core_register("xpsr", 0x0100_0000)
    t.write_core_register("primask", 1)
    t.resume()
    end = time.time() + 5
    while t.read32(MAILBOX + OFF_MAGIC) != MAGIC_READY:
        if time.time() > end:
            t.halt()
            raise SystemExit(f"flasher did not start (pc {t.read_core_register('pc'):#x}, "
                             f"status {t.read32(MAILBOX + OFF_STATUS):#x})")
        time.sleep(0.02)
    print("flasher running")


def boot_reset(t):
    """Reset the chip so the boot ROM boots the NOR, with the debugger out of the way.

    Measured on the VisionSOM 2026-10-15: after a system reset (SYSRESETREQ or WDOG1) with the
    debug port still powered (DP CTRL/STAT power-up requests set, as pyOCD leaves them), the B0
    boot ROM reads the FCB and IVT and then waits in a loop at 0x223104 instead of entering the
    image; with the power-up requests dropped before the reset it boots the image.  pyOCD's
    mimxrt1170 target also sets SRC SRMR bits 13:12 (M7 SYSRESETREQ = "reset nothing") and points
    the M7's reset vector (IOMUXC_LPSR GPR26) at that ROM loop on every connect, so a plain
    SYSRESETREQ does nothing.  Hence: WDOG1 armed for ~1 s, halting debug off, debug port
    powered down, and the watchdog's system reset boots the image.  SRC GPR4 is cleared first:
    the ROM's runBootloader leaves its argument there (0xEB100000 after a serial-downloader
    request), and the boot after the reset honours it.
    """
    t.halt()
    t.write32(DEMCR, 0)                         # no vector catch
    t.write32(IOMUXC_LPSR_GPR26, 0x0020_0000 >> 7)  # M7 reset vector table: the ROM's (reset value)
    t.write32(SRC_SRSR, 0xFFFF_FFFF)            # clear the reset causes (sticky)
    t.write32(SRC_GPR4, 0)                      # no pending runBootloader request (serial downloader)
    t.write32(DHCSR, 0xA05F_0000)               # C_DEBUGEN off: the core runs (the flasher's idle loop)
    t.write16(WDOG1_WCR, (1 << 8) | 0x34)       # WDOG1: timeout 1 s, enabled, runs in debug
    t.dp.write_reg(0x4, 0)                      # DP CTRL/STAT: drop the power-up requests
    print("WDOG1 armed (1 s), debug port powered down: the chip resets and boots the NOR")


def read_nor(f, t, offset, length):
    """Read `length` bytes of the NOR at `offset` through the ROM (via the DTCM buffer)."""
    out = bytearray()
    while len(out) < length:
        n = min(BUF_LEN, length - len(out))
        n4 = (n + 3) & ~3
        f.call(CMD_READ, offset + len(out), n4, BUF)
        out += bytes(t.read_memory_block8(BUF, n4))[:n]
    return bytes(out)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("image", nargs="?")
    ap.add_argument("--id", action="store_true", help="init and print the JEDEC ID only")
    ap.add_argument("--fcb", help="take the FCB from this image (offset 0x400) instead")
    ap.add_argument("--offset", type=lambda v: int(v, 0), default=0,
                    help="write the file at this NOR offset (sector aligned; no FCB/IVT checks on it)")
    ap.add_argument("--boot", action="store_true", help="only reset the chip so it boots the NOR")
    ap.add_argument("--reset", action="store_true", help="after a verified write, reset so the ROM boots it (boot_reset)")
    ap.add_argument("--probe", default="0201800C")
    ap.add_argument("--target", default="mimxrt1170_cm7")
    ap.add_argument("--khz", type=int, default=500)
    ap.add_argument("--flasher", default=DEFAULT_FLASHER, help="a prebuilt flasher image (default: build it)")
    ap.add_argument("--backup-dir", default=os.path.expanduser("~/osrf_soak/rt1176_backups"))
    a = ap.parse_args()
    if not a.id and not a.boot and not a.image:
        ap.error("an image, --id or --boot")

    image = open(a.image, "rb").read() if a.image else None
    if a.offset % SECTOR:
        ap.error("--offset must be a multiple of 4 KiB")
    fcb_src = open(a.fcb, "rb").read() if a.fcb else (image if a.offset == 0 else None)
    if a.flasher == DEFAULT_FLASHER:
        # (re)build it: cargo + rust-objcopy (cargo-binutils); a second or so when up to date
        subprocess.check_call(["cargo", "build", "--release", "--target", "thumbv7em-none-eabihf",
                               "-p", "osrf-rt1176-ramflasher"], cwd=REPO)
        subprocess.check_call(["rust-objcopy", "-O", "binary",
                               os.path.join(REPO, "target", "thumbv7em-none-eabihf", "release", "rt1176_ramflasher"),
                               a.flasher])
    blob = open(a.flasher, "rb").read()
    if image is not None and a.offset == 0:
        if image[0x400:0x404] != b"FCFB":
            raise SystemExit(f"{a.image}: no FCB (FCFB) at offset 0x400: not a flat image from 0x3000_0000")
        if image[0x1000] != 0xD1:
            raise SystemExit(f"{a.image}: no IVT (tag 0xD1) at offset 0x1000")
    if image is not None:
        if a.offset + len(image) > 16 * 1024 * 1024:
            raise SystemExit("image larger than the 16 MiB NOR")

    opts = dict(target_override=a.target, frequency=a.khz * 1000, connect_mode="attach")
    with ConnectHelper.session_with_chosen_probe(unique_id=a.probe, options=opts) as s:
        t = s.target
        if a.boot:
            boot_reset(t)
            return
        start_flasher(t, blob)
        f = Flasher(t)
        if fcb_src is None:
            # --id alone, or --offset: the FCB in the NOR now
            fcb = bytes(t.read_memory_block8(0x3000_0400, 512))
            print("FCB: the one in the NOR (0x3000_0400, read over AHB)")
        else:
            fcb = fcb_src[0x400:0x600]
            print(f"FCB: offset 0x400 of {a.fcb or a.image}")
        if not a.id and struct.unpack_from("<I", fcb, 0x1C4)[0] != SECTOR:
            # the ROM erases in sectorSize steps with the LUT's erase command (0x20, 4 KiB here):
            # SoMLabs' factory block says 64 KiB, so an erase through it skips 15 of every 16
            # sectors (measured 2026-10-15)
            raise SystemExit(f"FCB sectorSize {struct.unpack_from('<I', fcb, 0x1C4)[0]:#x}, not {SECTOR:#x}: "
                             "use --fcb with an image whose FCB says 4 KiB (ours)")
        t.write_memory_block8(MAILBOX + OFF_FCB, list(fcb))
        jedec, rom = f.call(CMD_INIT)
        print(f"ROM API version {rom:#010x}; JEDEC ID {jedec & 0xFF:02X} {(jedec >> 8) & 0xFF:02X} "
              f"{(jedec >> 16) & 0xFF:02X} (manufacturer, type, capacity)")
        head = read_nor(f, t, 0x400, 4)
        print(f"ROM read at NOR offset 0x400: {head!r}")
        if a.id:
            t.halt()
            return

        length = (len(image) + PAGE - 1) // PAGE * PAGE
        erase_len = (length + SECTOR - 1) // SECTOR * SECTOR
        padded = image + b"\xff" * (length - len(image))

        os.makedirs(a.backup_dir, exist_ok=True)
        at = a.offset
        backup = os.path.join(a.backup_dir, time.strftime(f"nor_{at:#x}_%Y%m%d_%H%M%S.bin"))
        t0 = time.time()
        old = read_nor(f, t, at, erase_len)
        open(backup, "wb").write(old)
        print(f"backed up NOR {at:#x}..{at + erase_len:#x} to {backup} ({time.time() - t0:.1f} s)")

        t0 = time.time()
        f.call(CMD_ERASE, at, erase_len)
        print(f"erased {at:#x}..{at + erase_len:#x} ({erase_len // SECTOR} sectors, {time.time() - t0:.1f} s)")
        (crc_erased, _) = f.call(CMD_CRC, at, erase_len)
        if crc_erased != zlib.crc32(b"\xff" * erase_len):
            raise SystemExit(f"erase check failed: CRC {crc_erased:#010x}, not all 0xFF")

        t0 = time.time()
        for off in range(0, length, BUF_LEN):
            chunk = padded[off:off + BUF_LEN]
            t.write_memory_block32(BUF, le_words(chunk))
            f.call(CMD_PROGRAM, at + off, len(chunk), BUF)
            print(f"  programmed {off + len(chunk):#x} / {length:#x}")
        print(f"programmed {length} bytes ({time.time() - t0:.1f} s)")

        (crc, _) = f.call(CMD_CRC, at, len(image))
        want = zlib.crc32(image)
        if crc != want:
            raise SystemExit(f"VERIFY FAILED: NOR CRC {crc:#010x}, image {want:#010x} "
                             f"(old contents in {backup})")
        back = read_nor(f, t, at, min(0x2000, len(image)))
        if back != image[:len(back)]:
            raise SystemExit("VERIFY FAILED: FCB/IVT read-back differs")
        print(f"verified: CRC-32 {crc:#010x} over {len(image)} bytes, FCB/IVT read back identical")

        if a.reset:
            boot_reset(t)
        else:
            t.halt()
            print("left the M7 halted in the flasher: reset or power-cycle the board to boot")


if __name__ == "__main__":
    main()
