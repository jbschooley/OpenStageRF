// SPDX-License-Identifier: AGPL-3.0-or-later
//! D39 storage tier 1 on the Teensy 4.1: the boot NOR (Winbond W25Q64JV, 8 MB,
//! on FlexSPI1) driven through FlexSPI **IP commands** at register level.
//!
//! What it does, once at boot, logging every step over the USB CDC logger:
//!
//! 1. Computes where the running image ends in flash from the linker symbols
//!    (`__sidata + (__edata - __sdata)`, the load address of the last copied
//!    section) and checks it is inside the reserved first 2 MB.
//! 2. Widens `FLSHA1CR0[FLSHSZ]` to 8 MB: the bsp boots with `teensy4-fcb`'s
//!    FCB, which declares a **2 MB** device (`flash_size(A1, 0x0020_0000)`,
//!    the Teensy 4.0's W25Q16JV; read back from the built image's `.boot`
//!    section: `sflashA1Size` at FCB+0x50 = 0x00200000), so the ROM leaves the
//!    controller believing the chip ends at 2 MB and any command above that
//!    would go to the next chip select.
//! 3. Reads the JEDEC ID (0x9F) and compares it with EF 40 17.
//! 4. Settings journal: a 64 KB block walked one 256-byte page at a time
//!    (256 records before any sector is erased twice); each record carries a
//!    magic, kind, sequence number and CRC-32.  Finds the latest, appends the
//!    next (boot count + 1), reads it back through the IP path *and* through
//!    the AHB (memory-mapped) path and compares bit-exact.
//! 5. A/B slot table (D39): the same record mechanism in its own 64 KB block;
//!    written once when absent (slot A = the running image, confirmed), read
//!    back on later boots.
//! 6. Prints `PASS` / `FAIL`, then blinks the LED (slow = PASS, fast = FAIL)
//!    with a 5 s status line that repeats every value needed to diagnose a
//!    failure (the boot lines can be missed if the host attaches late).
//!
//! # Region map (8 MB)
//!
//! | region        | start      | size    | note                                              |
//! |---------------|------------|---------|---------------------------------------------------|
//! | running image | 0x00000000 | 2 MB    | FCB/IVT/image; never touched (image end checked)   |
//! | slot A        | 0x00200000 | 2.5 MB  | D39 image slot                                     |
//! | slot B        | 0x00480000 | 2.5 MB  | D39 image slot                                     |
//! | slot table    | 0x00700000 | 64 KB   | journal of `SlotTable` records                     |
//! | settings      | 0x00710000 | 64 KB   | journal of `Settings` records                      |
//! | spare         | 0x00720000 | 640 KB  |                                                    |
//! | (Teensyduino) | 0x007C0000 | 252 KB  | PJRC's EEPROM emulation lives here; left alone     |
//!
//! # Why this is safe while the code runs
//!
//! Nothing executes from or reads the flash after boot: `teensy4-bsp`'s
//! `build.rs` places `.text` in ITCM and (imxrt-rt's default) `.rodata` in
//! OCRAM, `.data`/`.bss`/vectors in DTCM; a built ELF confirms it (`.text` at
//! 0x00000000, `.rodata` at 0x20200000, only the FCB/IVT/`Reset`/
//! `copy_from_flash` stay at 0x6000xxxx and run once at boot).  XIP is
//! therefore only the boot copy; erase and program cannot pull the rug from
//! under the CPU.  Every FlexSPI command sequence still runs with interrupts
//! masked (`cortex_m::interrupt::free`), and busy-waits on the flash's BUSY
//! bit happen with interrupts on, polling the USB logger.
//!
//! # Register-level recipe and its sources
//!
//! imxrt-hal 0.6 has no FlexSPI driver, so this is `imxrt-ral` on the
//! `FLEXSPI1` block, following PJRC's hardware-proven `teensy4/eeprom.c`
//! (its EEPROM emulation programs this very chip): LUT sequences programmed
//! after the `5AF05AF0` key + `LUTCR[UNLOCK]` and left unlocked, IPCR0 =
//! flash offset, IPCR1 = size | sequence, IPCMD[TRG], transmit data pushed
//! eight bytes at a time on `INTR[IPTXWE]`, receive data read from
//! `RFDR0/1` once `INTR[IPCMDDONE]` is set (for tails shorter than the
//! 8-byte watermark the RM says `IPRXWA` must *not* be waited on -- the first
//! run of this binary did, and that is the most likely reason its JEDEC read
//! timed out), `MCR0[SWRESET]` after every program/erase to purge the AHB
//! read buffers.  LUT layout and instruction opcodes are from the RT1170 RM
//! FlexSPI chapter (same IP family) and match the ROM's own FCB sequence 0
//! (`0x0a1804eb` = CMD_SDR 0xEB, RADDR quad 24).  Flash commands: 0x9F JEDEC
//! ID, 0x06 WREN, 0x05 RDSR-1 (BUSY bit 0, WEL bit 1), 0x35 RDSR-2 (QE bit
//! 1), 0x20 4 KB sector erase, 0x02 page program (single line), 0x0B fast
//! read (8 dummy clocks).  Sequences 12..15 are used; the ROM's FCB populates
//! 0..11.  The FCB sets the IP-command serial clock to 30 MHz, so single-line
//! commands are well within the part's limits.
//!
//! Status: rev 2 PASSED its first boot on hardware (2026-09-17: JEDEC EF 70
//! 17, FLSHSZ 2048->8192, erase 55 ms, program 364 us); rev 3 found that the
//! IP read path came back shifted by one FIFO unit after a sub-watermark
//! read (fixed in this rev 4 by clearing `IPRXWA` with the FIFO before every
//! command and popping the padded tail unit).  Rev 4 has NOT run yet; a
//! power-cycle boot must show `IP==AHB true` on every scanned page.

#![no_std]
#![no_main]

use core::ptr::{addr_of, read_volatile};

use teensy4_bsp as bsp;
use teensy4_panic as _;

use bsp::board;
use bsp::hal;
use bsp::hal::pit::Channel;
use bsp::ral;

// --- geometry --------------------------------------------------------------------------------

const FLASH_BASE: u32 = 0x6000_0000;
const FLASH_SIZE: u32 = 8 * 1024 * 1024;
const PAGE: u32 = 256;
const SECTOR: u32 = 4096;
const BLOCK: u32 = 65536;

const RESERVED_END: u32 = 0x0020_0000;
#[allow(dead_code)]
const SLOT_A: (u32, u32) = (0x0020_0000, 0x0028_0000);
#[allow(dead_code)]
const SLOT_B: (u32, u32) = (0x0048_0000, 0x0028_0000);
const SLOT_TABLE_BLOCK: u32 = 0x0070_0000;
const SETTINGS_BLOCK: u32 = 0x0071_0000;
const _: () = assert!(SLOT_A.0 + SLOT_A.1 == SLOT_B.0);
const _: () = assert!(SLOT_B.0 + SLOT_B.1 <= SLOT_TABLE_BLOCK);
const _: () = assert!(SETTINGS_BLOCK + BLOCK <= 0x007C_0000);

/// Winbond W25Q64JV: manufacturer EF, memory type 40, capacity 17 (64 Mbit).
/// Winbond W25Q64JV: memory type 0x40 = -IQ/JQ (SPI), 0x70 = -IM/JM (DTR-capable). The Teensy 4.1
/// answered EF 70 17 on 2026-09-17 -- the -IM part; same 8 MB, same command set.
const JEDEC_W25Q64JV: [u8; 3] = [0xEF, 0x40, 0x17];
const JEDEC_W25Q64JV_IM: [u8; 3] = [0xEF, 0x70, 0x17];

// --- FlexSPI LUT --------------------------------------------------------------------------------

/// Instruction opcodes (RM table "Instruction set").
const OP_STOP: u16 = 0x00;
const OP_CMD_SDR: u16 = 0x01;
const OP_RADDR_SDR: u16 = 0x02;
const OP_WRITE_SDR: u16 = 0x08;
const OP_READ_SDR: u16 = 0x09;
const OP_DUMMY_SDR: u16 = 0x0C;
const PADS_1: u16 = 0;

const fn instr(op: u16, pads: u16, operand: u8) -> u16 {
    op << 10 | pads << 8 | operand as u16
}

/// LUT sequence indices (the FCB's own sequences occupy 0..=11).
const SEQ_JEDEC: u32 = 12;
const SEQ_RDSR1: u32 = 13;
const SEQ_WREN: u32 = 14;
/// Rewritten per operation: erase, program, fast read, read status-2.
const SEQ_DYN: u32 = 15;

const LUT_KEY: u32 = 0x5AF0_5AF0;

// Flash commands.
const CMD_JEDEC_ID: u8 = 0x9F;
const CMD_WREN: u8 = 0x06;
const CMD_RDSR1: u8 = 0x05;
const CMD_RDSR2: u8 = 0x35;
const CMD_SECTOR_ERASE: u8 = 0x20;
const CMD_PAGE_PROGRAM: u8 = 0x02;
const CMD_FAST_READ: u8 = 0x0B;
const SR1_BUSY: u8 = 1 << 0;
const SR1_WEL: u8 = 1 << 1;
const SR2_QE: u8 = 1 << 1;

const SEQ_JEDEC_INSTRS: [u16; 8] = [
    instr(OP_CMD_SDR, PADS_1, CMD_JEDEC_ID),
    instr(OP_READ_SDR, PADS_1, 3),
    0, 0, 0, 0, 0, 0,
];
const SEQ_RDSR1_INSTRS: [u16; 8] = [
    instr(OP_CMD_SDR, PADS_1, CMD_RDSR1),
    instr(OP_READ_SDR, PADS_1, 1),
    0, 0, 0, 0, 0, 0,
];
const SEQ_RDSR2_INSTRS: [u16; 8] = [
    instr(OP_CMD_SDR, PADS_1, CMD_RDSR2),
    instr(OP_READ_SDR, PADS_1, 1),
    0, 0, 0, 0, 0, 0,
];
const SEQ_WREN_INSTRS: [u16; 8] = [instr(OP_CMD_SDR, PADS_1, CMD_WREN), 0, 0, 0, 0, 0, 0, 0];
const SEQ_ERASE_INSTRS: [u16; 8] = [
    instr(OP_CMD_SDR, PADS_1, CMD_SECTOR_ERASE),
    instr(OP_RADDR_SDR, PADS_1, 24),
    0, 0, 0, 0, 0, 0,
];
const SEQ_PROGRAM_INSTRS: [u16; 8] = [
    instr(OP_CMD_SDR, PADS_1, CMD_PAGE_PROGRAM),
    instr(OP_RADDR_SDR, PADS_1, 24),
    instr(OP_WRITE_SDR, PADS_1, 0x80),
    0, 0, 0, 0, 0,
];
const SEQ_READ_INSTRS: [u16; 8] = [
    instr(OP_CMD_SDR, PADS_1, CMD_FAST_READ),
    instr(OP_RADDR_SDR, PADS_1, 24),
    instr(OP_DUMMY_SDR, PADS_1, 8),
    instr(OP_READ_SDR, PADS_1, 0x80),
    0, 0, 0, 0,
];
const _: () = assert!(OP_STOP == 0);

// --- a microsecond clock (GPT1 on PERCLK = 1 MHz) -----------------------------------------------

const _: () = assert!(board::PERCLK_FREQUENCY == 1_000_000);

struct Clock {
    gpt: hal::gpt::Gpt,
    last: u32,
    high: u64,
}

impl Clock {
    fn new(mut gpt: hal::gpt::Gpt) -> Self {
        gpt.set_clock_source(hal::gpt::ClockSource::PeripheralClock);
        gpt.set_divider(1);
        gpt.set_mode(hal::gpt::Mode::FreeRunning);
        gpt.set_reset_on_enable(true);
        gpt.enable();
        Clock { gpt, last: 0, high: 0 }
    }
    fn now_us(&mut self) -> u64 {
        let c = self.gpt.count();
        if c < self.last {
            self.high += 1 << 32;
        }
        self.last = c;
        self.high | c as u64
    }
}

// --- logging helpers -----------------------------------------------------------------------------

/// Poll the USB logger for a while so the frames just logged go out before
/// the next lines are queued (imxrt-log's ring is 1 KB; a burst of lines
/// without polling overflows it and the early ones are lost).
fn log_flush(poller: &mut imxrt_log::Poller) {
    for _ in 0..40_000u32 {
        poller.poll();
    }
}

/// Wait for the host to enumerate the CDC port, polling the logger.
fn wait_for_host_ms(pit: &mut hal::pit::Pit, poller: &mut imxrt_log::Poller, ms: u32) {
    pit.set_load_timer_value(Channel::Chan1, board::PERCLK_FREQUENCY / 1_000 * ms);
    pit.enable(Channel::Chan1);
    while !pit.is_elapsed(Channel::Chan1) {
        poller.poll();
    }
    pit.clear_elapsed(Channel::Chan1);
    pit.disable(Channel::Chan1);
}

// --- the FlexSPI driver ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlashError {
    /// STS0 never showed ARBIDLE+SEQIDLE.
    NotIdle { sts0: u32 },
    /// A flag did not appear within the spin budget: which one, INTR and IPRXFSTS at that moment.
    Timeout { waiting: u32, intr: u32, rxfsts: u32 },
    /// INTR[IPCMDERR]; the STS1 value.
    Command { sts1: u32 },
    /// WEL did not set after WREN; the SR1 value.
    NoWel { sr1: u8 },
    /// BUSY never cleared; the last SR1 value.
    Busy { sr1: u8 },
    /// Readback differs from what was written.
    Verify { byte: usize, wrote: u8, ip: u8, ahb: u8 },
    /// A page that should be blank is not, even after erasing its sector.
    NotBlank { addr: u32, first: u8 },
}

impl FlashError {
    fn code(&self) -> u8 {
        match self {
            FlashError::NotIdle { .. } => 1,
            FlashError::Timeout { .. } => 2,
            FlashError::Command { .. } => 3,
            FlashError::NoWel { .. } => 4,
            FlashError::Busy { .. } => 5,
            FlashError::Verify { .. } => 6,
            FlashError::NotBlank { .. } => 7,
        }
    }
    /// The four numbers that describe the error, for the status line.
    fn detail(&self) -> [u32; 4] {
        match *self {
            FlashError::NotIdle { sts0 } => [sts0, 0, 0, 0],
            FlashError::Timeout { waiting, intr, rxfsts } => [waiting, intr, rxfsts, 0],
            FlashError::Command { sts1 } => [sts1, 0, 0, 0],
            FlashError::NoWel { sr1 } => [sr1 as u32, 0, 0, 0],
            FlashError::Busy { sr1 } => [sr1 as u32, 0, 0, 0],
            FlashError::Verify { byte, wrote, ip, ahb } => [byte as u32, wrote as u32, ip as u32, ahb as u32],
            FlashError::NotBlank { addr, first } => [addr, first as u32, 0, 0],
        }
    }
}

struct Nor {
    f: ral::flexspi::FLEXSPI1,
}

/// Flags cleared before each command (write-1-to-clear).  IPRXWA / IPTXWE are
/// left alone: writing 1 to them pops / pushes FIFO data.
fn intr_clear_mask() -> u32 {
    use ral::flexspi::INTR::*;
    IPCMDDONE::mask | IPCMDGE::mask | AHBCMDGE::mask | IPCMDERR::mask | AHBCMDERR::mask | SEQTIMEOUT::mask | AHBBUSTIMEOUT::mask
}

/// Register-poll budget for one flag inside a masked command (~tens of ms).
const SPIN_LIMIT: u32 = 4_000_000;

impl Nor {
    fn new() -> Self {
        // SAFETY: the bsp does not hand out FlexSPI1 (the ROM configured it for
        // XIP boot); after `copy_from_flash` nothing else touches it.
        Nor { f: unsafe { ral::flexspi::FLEXSPI1::instance() } }
    }

    /// Program one LUT sequence.  Unlocked with the key and left unlocked,
    /// as PJRC's code does.
    fn lut_program(&self, seq: u32, instrs: &[u16; 8]) {
        let f = &self.f;
        cortex_m::interrupt::free(|_| {
            ral::write_reg!(ral::flexspi, f, LUTKEY, LUT_KEY);
            ral::write_reg!(ral::flexspi, f, LUTCR, UNLOCK: 1, LOCK: 0);
            for i in 0..4 {
                let lo = instrs[2 * i] as u32;
                let hi = instrs[2 * i + 1] as u32;
                ral::write_reg!(ral::flexspi, f, LUT[(seq * 4) as usize + i], lo | hi << 16);
            }
        });
    }

    fn wait_flag(&self, mask: u32) -> Result<(), FlashError> {
        for _ in 0..SPIN_LIMIT {
            let intr = ral::read_reg!(ral::flexspi, self.f, INTR);
            if intr & mask != 0 {
                return Ok(());
            }
            if intr & ral::flexspi::INTR::IPCMDERR::mask != 0 {
                let sts1 = ral::read_reg!(ral::flexspi, self.f, STS1);
                ral::write_reg!(ral::flexspi, self.f, INTR, IPCMDERR: 1);
                return Err(FlashError::Command { sts1 });
            }
        }
        Err(FlashError::Timeout {
            waiting: mask,
            intr: ral::read_reg!(ral::flexspi, self.f, INTR),
            rxfsts: ral::read_reg!(ral::flexspi, self.f, IPRXFSTS),
        })
    }

    /// One IP command: `tx` bytes go out through the WRITE instruction, `rx`
    /// bytes come back through READ.  Transmit in 8-byte watermark units on
    /// IPTXWE (PJRC's loop); receive full 8-byte units on IPRXWA and any
    /// shorter tail straight from RFDR0/1 after IPCMDDONE (PJRC's status
    /// read; the RM says a partial last unit is not signalled by IPRXWA).
    /// Interrupts are masked for the duration.
    fn ip_command(&self, seq: u32, addr: u32, tx: &[u8], rx: &mut [u8]) -> Result<(), FlashError> {
        debug_assert!(rx.len() <= 256 && tx.len() <= 256);
        cortex_m::interrupt::free(|_| {
            let f = &self.f;
            let idle_mask = ral::flexspi::STS0::ARBIDLE::mask | ral::flexspi::STS0::SEQIDLE::mask;
            let mut idle = false;
            for _ in 0..SPIN_LIMIT {
                if ral::read_reg!(ral::flexspi, f, STS0) & idle_mask == idle_mask {
                    idle = true;
                    break;
                }
            }
            if !idle {
                return Err(FlashError::NotIdle { sts0: ral::read_reg!(ral::flexspi, f, STS0) });
            }
            ral::write_reg!(ral::flexspi, f, INTR, intr_clear_mask());
            ral::write_reg!(ral::flexspi, f, IPRXFCR, CLRIPRXF: 1, RXWMRK: 0);
            ral::write_reg!(ral::flexspi, f, IPTXFCR, CLRIPTXF: 1, TXWMRK: 0);
            // A sub-watermark read (JEDEC, status) still gets a zero-padded
            // 8-byte push, so IPRXWA is set and stays set across CLRIPRXF;
            // the first bulk read after it would then harvest stale RFDR0/1
            // before any data arrived and come back shifted by one unit
            // (seen on hardware 2026-09-17).  Clear the flag with the FIFO.
            ral::write_reg!(ral::flexspi, f, INTR, IPRXWA: 1);
            let size = tx.len().max(rx.len()) as u32;
            ral::write_reg!(ral::flexspi, f, IPCR0, SFAR: addr);
            ral::write_reg!(ral::flexspi, f, IPCR1, IDATSZ: size, ISEQID: seq, ISEQNUM: 0, IPAREN: 0);
            ral::write_reg!(ral::flexspi, f, IPCMD, TRG: 1);

            // Transmit.
            let mut sent = 0;
            while sent < tx.len() {
                self.wait_flag(ral::flexspi::INTR::IPTXWE::mask)?;
                let mut words = [0u32; 2];
                for (i, b) in tx[sent..].iter().take(8).enumerate() {
                    words[i / 4] |= (*b as u32) << (8 * (i % 4));
                }
                ral::write_reg!(ral::flexspi, f, TFDR[0], words[0]);
                ral::write_reg!(ral::flexspi, f, TFDR[1], words[1]);
                ral::write_reg!(ral::flexspi, f, INTR, IPTXWE: 1);
                sent += 8;
            }

            // Receive: full units on the watermark flag, popping each.
            let mut got = 0;
            while rx.len() - got >= 8 {
                self.wait_flag(ral::flexspi::INTR::IPRXWA::mask)?;
                let words = [ral::read_reg!(ral::flexspi, f, RFDR[0]), ral::read_reg!(ral::flexspi, f, RFDR[1])];
                for (i, b) in rx[got..got + 8].iter_mut().enumerate() {
                    *b = (words[i / 4] >> (8 * (i % 4))) as u8;
                }
                ral::write_reg!(ral::flexspi, f, INTR, IPRXWA: 1);
                got += 8;
            }
            // Command completion, then the tail (if any) straight from the FIFO.
            self.wait_flag(ral::flexspi::INTR::IPCMDDONE::mask)?;
            if got < rx.len() {
                let words = [ral::read_reg!(ral::flexspi, f, RFDR[0]), ral::read_reg!(ral::flexspi, f, RFDR[1])];
                for (i, b) in rx[got..].iter_mut().enumerate() {
                    *b = (words[i / 4] >> (8 * (i % 4))) as u8;
                }
                // Pop the padded unit so neither it nor its flag outlives the command.
                ral::write_reg!(ral::flexspi, f, INTR, IPRXWA: 1);
            }
            let intr = ral::read_reg!(ral::flexspi, f, INTR);
            ral::write_reg!(ral::flexspi, f, INTR, IPCMDDONE: 1);
            ral::write_reg!(ral::flexspi, f, IPRXFCR, CLRIPRXF: 1, RXWMRK: 0);
            if intr & ral::flexspi::INTR::IPCMDERR::mask != 0 {
                let sts1 = ral::read_reg!(ral::flexspi, f, STS1);
                ral::write_reg!(ral::flexspi, f, INTR, IPCMDERR: 1);
                return Err(FlashError::Command { sts1 });
            }
            Ok(())
        })
    }

    /// Purge the AHB read buffers (PJRC does this after every program/erase).
    fn software_reset(&self) {
        cortex_m::interrupt::free(|_| {
            ral::modify_reg!(ral::flexspi, self.f, MCR0, SWRESET: 1);
            while ral::read_reg!(ral::flexspi, self.f, MCR0, SWRESET == 1) {}
        });
    }

    /// `FLSHA1CR0[FLSHSZ]` in KB, as the ROM left it.
    fn flash_size_kb(&self) -> u32 {
        ral::read_reg!(ral::flexspi, self.f, FLSHA1CR0, FLSHSZ)
    }

    /// Tell the controller the real size of chip select A1 (module-stop while
    /// changing it, as the RM's init sequence does), then a software reset.
    fn set_flash_size_kb(&self, kb: u32) {
        cortex_m::interrupt::free(|_| {
            ral::modify_reg!(ral::flexspi, self.f, MCR0, MDIS: 1);
            ral::modify_reg!(ral::flexspi, self.f, FLSHA1CR0, FLSHSZ: kb);
            ral::modify_reg!(ral::flexspi, self.f, MCR0, MDIS: 0);
        });
        self.software_reset();
    }

    fn jedec_id(&self) -> Result<[u8; 3], FlashError> {
        let mut id = [0u8; 3];
        self.ip_command(SEQ_JEDEC, 0, &[], &mut id)?;
        Ok(id)
    }

    fn status1(&self) -> Result<u8, FlashError> {
        let mut s = [0u8; 1];
        self.ip_command(SEQ_RDSR1, 0, &[], &mut s)?;
        Ok(s[0])
    }

    fn status2(&self) -> Result<u8, FlashError> {
        self.lut_program(SEQ_DYN, &SEQ_RDSR2_INSTRS);
        let mut s = [0u8; 1];
        self.ip_command(SEQ_DYN, 0, &[], &mut s)?;
        Ok(s[0])
    }

    fn write_enable(&self) -> Result<(), FlashError> {
        self.ip_command(SEQ_WREN, 0, &[], &mut [])?;
        let sr1 = self.status1()?;
        if sr1 & SR1_WEL == 0 {
            return Err(FlashError::NoWel { sr1 });
        }
        Ok(())
    }

    /// Poll BUSY with interrupts enabled, keeping the USB logger alive.
    fn wait_ready(&self, poller: &mut imxrt_log::Poller, clock: &mut Clock, budget_us: u64) -> Result<u64, FlashError> {
        let start = clock.now_us();
        loop {
            let sr1 = self.status1()?;
            if sr1 & SR1_BUSY == 0 {
                return Ok(clock.now_us() - start);
            }
            poller.poll();
            if clock.now_us() - start > budget_us {
                return Err(FlashError::Busy { sr1 });
            }
        }
    }

    fn erase_sector(&self, addr: u32, poller: &mut imxrt_log::Poller, clock: &mut Clock) -> Result<u64, FlashError> {
        debug_assert!(addr % SECTOR == 0 && addr >= RESERVED_END);
        self.lut_program(SEQ_DYN, &SEQ_ERASE_INSTRS);
        self.write_enable()?;
        self.ip_command(SEQ_DYN, addr, &[], &mut [])?;
        // W25Q64JV sector erase: typ 45 ms, max 400 ms.
        let t = self.wait_ready(poller, clock, 2_000_000)?;
        self.software_reset();
        Ok(t)
    }

    fn program_page(&self, addr: u32, data: &[u8], poller: &mut imxrt_log::Poller, clock: &mut Clock) -> Result<u64, FlashError> {
        debug_assert!(data.len() <= PAGE as usize && addr % PAGE == 0 && addr >= RESERVED_END);
        self.lut_program(SEQ_DYN, &SEQ_PROGRAM_INSTRS);
        self.write_enable()?;
        self.ip_command(SEQ_DYN, addr, data, &mut [])?;
        // Page program: max 3 ms.
        let t = self.wait_ready(poller, clock, 100_000)?;
        self.software_reset();
        Ok(t)
    }

    /// Fast read through the IP path, in page-sized commands.
    fn read(&self, addr: u32, buf: &mut [u8]) -> Result<(), FlashError> {
        self.lut_program(SEQ_DYN, &SEQ_READ_INSTRS);
        for (i, chunk) in buf.chunks_mut(PAGE as usize).enumerate() {
            self.ip_command(SEQ_DYN, addr + (i as u32) * PAGE, &[], chunk)?;
        }
        Ok(())
    }

    /// The memory-mapped view (AHB read through the FCB's sequence 0).
    fn ahb_read(&self, addr: u32, buf: &mut [u8]) {
        for (i, b) in buf.iter_mut().enumerate() {
            // SAFETY: flash is mapped read-only at FLASH_BASE for its whole size.
            *b = unsafe { read_volatile((FLASH_BASE + addr + i as u32) as *const u8) };
        }
    }
}

// --- records -----------------------------------------------------------------------------------

/// IEEE CRC-32 (reflected, poly 0xEDB88320, init/xorout 0xFFFFFFFF).
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for b in data {
        crc ^= *b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

const RECORD_MAGIC: u32 = 0x4F53_5246; // "OSRF"
const RECORD_VERSION: u8 = 1;
const PAYLOAD_LEN: usize = 240;
const RECORD_LEN: usize = 256;
const _: () = assert!(4 + 1 + 1 + 2 + 4 + PAYLOAD_LEN + 4 == RECORD_LEN);

const KIND_SETTINGS: u8 = 1;
const KIND_SLOT_TABLE: u8 = 2;

/// One journal entry: magic | kind | version | len | seq | payload | crc32.
#[derive(Clone, Copy)]
struct Record {
    kind: u8,
    len: u16,
    seq: u32,
    payload: [u8; PAYLOAD_LEN],
}

impl Record {
    fn encode(&self) -> [u8; RECORD_LEN] {
        let mut b = [0xFFu8; RECORD_LEN];
        b[0..4].copy_from_slice(&RECORD_MAGIC.to_le_bytes());
        b[4] = self.kind;
        b[5] = RECORD_VERSION;
        b[6..8].copy_from_slice(&self.len.to_le_bytes());
        b[8..12].copy_from_slice(&self.seq.to_le_bytes());
        b[12..12 + PAYLOAD_LEN].copy_from_slice(&self.payload);
        let crc = crc32(&b[..RECORD_LEN - 4]);
        b[RECORD_LEN - 4..].copy_from_slice(&crc.to_le_bytes());
        b
    }

    /// Parse a page, saying which check failed (a blank page fails `magic`).
    fn decode_reason(b: &[u8; RECORD_LEN], kind: u8) -> Result<Record, &'static str> {
        if u32::from_le_bytes([b[0], b[1], b[2], b[3]]) != RECORD_MAGIC {
            return Err("magic");
        }
        if b[4] != kind {
            return Err("kind");
        }
        if b[5] != RECORD_VERSION {
            return Err("version");
        }
        let crc = u32::from_le_bytes([b[252], b[253], b[254], b[255]]);
        if crc != crc32(&b[..RECORD_LEN - 4]) {
            return Err("crc");
        }
        let mut payload = [0u8; PAYLOAD_LEN];
        payload.copy_from_slice(&b[12..12 + PAYLOAD_LEN]);
        Ok(Record {
            kind,
            len: u16::from_le_bytes([b[6], b[7]]),
            seq: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            payload,
        })
    }
}

/// Outcome of one journal append, kept for the status line.
#[derive(Clone, Copy, Default)]
struct AppendReport {
    page: u32,
    erased: bool,
    erase_us: u64,
    program_us: u64,
    ip_match: bool,
    ahb_match: bool,
}

/// Pages whose IP-path read differed from the AHB-path read, over all scans.
static IP_AHB_MISMATCHES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// A 64 KB block used as an append-only journal of 256-byte records: 16
/// sectors x 16 pages.  Records are appended page by page; entering a sector
/// erases it first, so the block wears evenly and the newest record is the
/// valid one with the highest sequence number.
struct Journal {
    block: u32,
    kind: u8,
}

const PAGES_PER_BLOCK: u32 = BLOCK / PAGE;
const PAGES_PER_SECTOR: u32 = SECTOR / PAGE;

impl Journal {
    fn page_addr(&self, index: u32) -> u32 {
        self.block + index * PAGE
    }

    /// (page index, record) of the newest valid record, and how many pages
    /// are in use.  Every page is read through the IP path; a page that is
    /// not blank and does not decode is re-read through the AHB path so the
    /// log says whether the flash content or the IP read path is wrong (the
    /// first `DIAG_PAGES` such pages are logged with their first bytes and
    /// the check that failed).  If only the AHB copy decodes, it is used.
    fn latest(&self, nor: &Nor, poller: &mut imxrt_log::Poller) -> Result<(Option<(u32, Record)>, u32), FlashError> {
        const DIAG_PAGES: u32 = 4;
        let mut best: Option<(u32, Record)> = None;
        let mut used = 0;
        let mut diag = 0;
        let mut mismatches = 0;
        let mut page = [0u8; RECORD_LEN];
        let mut ahb = [0u8; RECORD_LEN];
        for i in 0..PAGES_PER_BLOCK {
            let addr = self.page_addr(i);
            nor.read(addr, &mut page)?;
            if page.iter().all(|b| *b == 0xFF) {
                continue;
            }
            used += 1;
            nor.ahb_read(addr, &mut ahb);
            let same = page == ahb;
            if !same {
                mismatches += 1;
            }
            let ip_result = Record::decode_reason(&page, self.kind);
            let ahb_result = Record::decode_reason(&ahb, self.kind);
            if diag < DIAG_PAGES || !same {
                diag += 1;
                defmt::info!(
                    "journal {=u32:#x}: page {=u32} at {=u32:#08x}: IP decode {=str}, AHB decode {=str}, IP==AHB {=bool}; IP bytes {=[u8]:#04x} .. crc {=[u8]:#04x}; AHB bytes {=[u8]:#04x}",
                    self.block,
                    i,
                    addr,
                    match ip_result {
                        Ok(_) => "ok",
                        Err(w) => w,
                    },
                    match ahb_result {
                        Ok(_) => "ok",
                        Err(w) => w,
                    },
                    same,
                    &page[..12],
                    &page[252..],
                    &ahb[..12]
                );
                log_flush(poller);
            }
            let record = ip_result.ok().or(ahb_result.ok());
            if let Some(r) = record {
                if best.map_or(true, |(_, b)| r.seq > b.seq) {
                    best = Some((i, r));
                }
            }
        }
        if mismatches > 0 {
            defmt::error!("journal {=u32:#x}: {=u32} of {=u32} non-blank pages read differently through IP and AHB", self.block, mismatches, used);
            log_flush(poller);
        }
        IP_AHB_MISMATCHES.fetch_add(mismatches, core::sync::atomic::Ordering::Relaxed);
        Ok((best, used))
    }

    /// Append `record` after the newest one, erase-on-entry per sector, and
    /// verify it through both read paths.
    fn append(&self, nor: &Nor, record: &Record, poller: &mut imxrt_log::Poller, clock: &mut Clock, report: &mut AppendReport) -> Result<(), FlashError> {
        let (latest, used) = self.latest(nor, poller)?;
        let next = latest.map_or(0, |(i, _)| (i + 1) % PAGES_PER_BLOCK);
        let addr = self.page_addr(next);
        report.page = next;
        match latest {
            Some((i, r)) => defmt::info!(
                "journal {=u32:#x}: previous seq {=u32} found at page {=u32} ({=u32} pages in use); appending seq {=u32} at page {=u32}, {=str}",
                self.block,
                r.seq,
                i,
                used,
                record.seq,
                next,
                if next % PAGES_PER_SECTOR == 0 { "erasing the sector it enters" } else { "no erase" }
            ),
            None => defmt::info!(
                "journal {=u32:#x}: no valid record ({=u32} non-blank pages); appending seq {=u32} at page 0, erasing sector 0",
                self.block,
                used,
                record.seq
            ),
        }
        log_flush(poller);
        if next % PAGES_PER_SECTOR == 0 {
            report.erase_us = nor.erase_sector(addr, poller, clock)?;
            report.erased = true;
            defmt::info!("journal {=u32:#x}: entering sector at {=u32:#08x}, erased in {=u64} us", self.block, addr, report.erase_us);
            log_flush(poller);
        }
        let mut page = [0u8; RECORD_LEN];
        nor.read(addr, &mut page)?;
        if !page.iter().all(|b| *b == 0xFF) {
            defmt::warn!("journal {=u32:#x}: page {=u32} at {=u32:#08x} not blank (first byte {=u8:#04x}); erasing its sector", self.block, next, addr, page[0]);
            log_flush(poller);
            report.erase_us = nor.erase_sector(addr & !(SECTOR - 1), poller, clock)?;
            report.erased = true;
            nor.read(addr, &mut page)?;
            if !page.iter().all(|b| *b == 0xFF) {
                return Err(FlashError::NotBlank { addr, first: page[0] });
            }
        }
        let bytes = record.encode();
        report.program_us = nor.program_page(addr, &bytes, poller, clock)?;
        let mut ip_back = [0u8; RECORD_LEN];
        nor.read(addr, &mut ip_back)?;
        let mut ahb_back = [0u8; RECORD_LEN];
        nor.ahb_read(addr, &mut ahb_back);
        report.ip_match = ip_back == bytes;
        report.ahb_match = ahb_back == bytes;
        defmt::info!(
            "journal {=u32:#x}: page {=u32} at {=u32:#08x} programmed in {=u64} us; readback IP {=str}, AHB {=str}",
            self.block,
            next,
            addr,
            report.program_us,
            if report.ip_match { "match" } else { "MISMATCH" },
            if report.ahb_match { "match" } else { "MISMATCH" }
        );
        log_flush(poller);
        if !report.ip_match || !report.ahb_match {
            let byte = (0..RECORD_LEN).find(|&i| ip_back[i] != bytes[i] || ahb_back[i] != bytes[i]).unwrap_or(0);
            return Err(FlashError::Verify { byte, wrote: bytes[byte], ip: ip_back[byte], ahb: ahb_back[byte] });
        }
        Ok(())
    }
}

// --- payloads ------------------------------------------------------------------------------------

/// What the settings record carries for now: a boot counter and a tag.
struct Settings {
    boot_count: u32,
}

impl Settings {
    fn to_payload(&self) -> [u8; PAYLOAD_LEN] {
        let mut p = [0u8; PAYLOAD_LEN];
        p[0..4].copy_from_slice(&self.boot_count.to_le_bytes());
        p[4..8].copy_from_slice(b"T41s");
        p
    }
    fn from_payload(p: &[u8; PAYLOAD_LEN]) -> Self {
        Settings { boot_count: u32::from_le_bytes([p[0], p[1], p[2], p[3]]) }
    }
}

const SLOT_EMPTY: u8 = 0;
#[allow(dead_code)]
const SLOT_VALID: u8 = 1;
const SLOT_CONFIRMED: u8 = 2;

/// D39 A/B slot table: per slot state / version / image length / image CRC /
/// boot attempts, plus which slot is active.
struct SlotTable {
    active: u8,
    slots: [SlotEntry; 2],
}

#[derive(Clone, Copy)]
struct SlotEntry {
    state: u8,
    version: u32,
    len: u32,
    crc: u32,
    attempts: u8,
}

impl SlotTable {
    const ENTRY_LEN: usize = 16;
    fn to_payload(&self) -> [u8; PAYLOAD_LEN] {
        let mut p = [0u8; PAYLOAD_LEN];
        p[0] = self.active;
        for (i, s) in self.slots.iter().enumerate() {
            let o = 4 + i * Self::ENTRY_LEN;
            p[o] = s.state;
            p[o + 1] = s.attempts;
            p[o + 4..o + 8].copy_from_slice(&s.version.to_le_bytes());
            p[o + 8..o + 12].copy_from_slice(&s.len.to_le_bytes());
            p[o + 12..o + 16].copy_from_slice(&s.crc.to_le_bytes());
        }
        p
    }
    fn from_payload(p: &[u8; PAYLOAD_LEN]) -> Self {
        let mut slots = [SlotEntry { state: 0, version: 0, len: 0, crc: 0, attempts: 0 }; 2];
        for (i, s) in slots.iter_mut().enumerate() {
            let o = 4 + i * Self::ENTRY_LEN;
            s.state = p[o];
            s.attempts = p[o + 1];
            s.version = u32::from_le_bytes([p[o + 4], p[o + 5], p[o + 6], p[o + 7]]);
            s.len = u32::from_le_bytes([p[o + 8], p[o + 9], p[o + 10], p[o + 11]]);
            s.crc = u32::from_le_bytes([p[o + 12], p[o + 13], p[o + 14], p[o + 15]]);
        }
        SlotTable { active: p[0], slots }
    }
}

// --- diagnostics for the status line --------------------------------------------------------------

/// Everything the periodic line repeats, so a missed boot log still tells
/// which stage failed and what the registers said.
struct Diag {
    /// Name of the first stage that failed ("" while nothing has).
    stage: &'static str,
    err: Option<FlashError>,
    image_end: u32,
    mcr0: u32,
    flshsz_before_kb: u32,
    flshsz_after_kb: u32,
    lutcr: u32,
    fcb_tag: u32,
    fcb_a1_size: u32,
    jedec: [u8; 3],
    sr1: u8,
    sr2: u8,
    settings_seq: u32,
    settings: AppendReport,
    slots_seq: u32,
    slots: AppendReport,
}

impl Diag {
    fn fail(&mut self, stage: &'static str, err: Option<FlashError>) {
        if self.stage.is_empty() {
            self.stage = stage;
            self.err = err;
        }
    }
    fn passed(&self) -> bool {
        self.stage.is_empty()
    }
}

// --- main ----------------------------------------------------------------------------------------

unsafe extern "C" {
    static __sidata: u32;
    static __sdata: u32;
    static __edata: u32;
}

/// Where the flash image ends: the load address of `.data` (the last section
/// `copy_from_flash` copies) plus its size, as a flash offset.
fn image_end_offset() -> u32 {
    let (sidata, sdata, edata) = (addr_of!(__sidata) as u32, addr_of!(__sdata) as u32, addr_of!(__edata) as u32);
    sidata + (edata - sdata) - FLASH_BASE
}

fn fcb_u32(offset: u32) -> u32 {
    // SAFETY: the FCB is the first 512 bytes of the mapped flash, read-only.
    unsafe { read_volatile((FLASH_BASE + offset) as *const u32) }
}

#[bsp::rt::entry]
fn main() -> ! {
    let board::Resources {
        pins,
        mut gpio2,
        mut pit,
        gpt1,
        usb,
        ..
    } = board::t41(board::instances());
    let led = board::led(&mut gpio2, pins.p13);
    let mut poller = imxrt_log::defmt::usbd(usb, imxrt_log::Interrupts::Disabled)
        .ok()
        .expect("USB logger initialised once");
    pit.set_interrupt_enable(Channel::Chan1, false);
    // Let the host enumerate and open the CDC port before the first line.
    wait_for_host_ms(&mut pit, &mut poller, 2000);
    let mut clock = Clock::new(gpt1);

    defmt::info!("OpenStageRF nor_storage -- Teensy 4.1 W25Q64JV on FlexSPI1, IP commands over imxrt-ral (rev 2: PJRC-style FIFO reads)");
    log_flush(&mut poller);

    let mut d = Diag {
        stage: "",
        err: None,
        image_end: 0,
        mcr0: 0,
        flshsz_before_kb: 0,
        flshsz_after_kb: 0,
        lutcr: 0,
        fcb_tag: 0,
        fcb_a1_size: 0,
        jedec: [0; 3],
        sr1: 0,
        sr2: 0,
        settings_seq: 0,
        settings: AppendReport::default(),
        slots_seq: 0,
        slots: AppendReport::default(),
    };

    // 1. Where the running image lives.
    d.image_end = image_end_offset();
    defmt::info!(
        "image: FCB/IVT/text/rodata/data occupy flash 0x000000..{=u32:#08x} ({=u32} bytes); reserved region ends at {=u32:#08x}",
        d.image_end,
        d.image_end,
        RESERVED_END
    );
    log_flush(&mut poller);
    if d.image_end > RESERVED_END {
        defmt::error!("image end beyond the reserved region: refusing to touch the flash");
        d.fail("image-end", None);
    }
    defmt::info!(
        "map: slot A {=u32:#08x}+{=u32:#x}, slot B {=u32:#08x}+{=u32:#x}, slot table {=u32:#08x}, settings {=u32:#08x} (64 KB each)",
        SLOT_A.0,
        SLOT_A.1,
        SLOT_B.0,
        SLOT_B.1,
        SLOT_TABLE_BLOCK,
        SETTINGS_BLOCK
    );
    log_flush(&mut poller);

    // 2. The controller as the ROM left it.
    let nor = Nor::new();
    d.fcb_tag = fcb_u32(0x00);
    d.fcb_a1_size = fcb_u32(0x50);
    d.mcr0 = ral::read_reg!(ral::flexspi, nor.f, MCR0);
    d.flshsz_before_kb = nor.flash_size_kb();
    d.lutcr = ral::read_reg!(ral::flexspi, nor.f, LUTCR);
    defmt::info!(
        "FlexSPI1: MCR0={=u32:#010x} FLSHA1CR0={=u32:#010x} (A1 size {=u32} KB) LUTCR={=u32:#x} INTR={=u32:#010x} STS0={=u32:#010x} | FCB tag {=u32:#010x} (expect 0x42464346 'FCFB'), FCB sflashA1Size {=u32:#010x}",
        d.mcr0,
        ral::read_reg!(ral::flexspi, nor.f, FLSHA1CR0),
        d.flshsz_before_kb,
        d.lutcr,
        ral::read_reg!(ral::flexspi, nor.f, INTR),
        ral::read_reg!(ral::flexspi, nor.f, STS0),
        d.fcb_tag,
        d.fcb_a1_size
    );
    log_flush(&mut poller);
    if d.passed() && d.flshsz_before_kb != FLASH_SIZE / 1024 {
        nor.set_flash_size_kb(FLASH_SIZE / 1024);
    }
    d.flshsz_after_kb = nor.flash_size_kb();
    defmt::info!("FLSHA1CR0[FLSHSZ]: {=u32} KB before, {=u32} KB after (want {=u32})", d.flshsz_before_kb, d.flshsz_after_kb, FLASH_SIZE / 1024);
    log_flush(&mut poller);
    if d.flshsz_after_kb != FLASH_SIZE / 1024 {
        d.fail("flshsz", None);
    }
    nor.lut_program(SEQ_JEDEC, &SEQ_JEDEC_INSTRS);
    nor.lut_program(SEQ_RDSR1, &SEQ_RDSR1_INSTRS);
    nor.lut_program(SEQ_WREN, &SEQ_WREN_INSTRS);
    d.lutcr = ral::read_reg!(ral::flexspi, nor.f, LUTCR);
    defmt::info!(
        "LUT: seq {=u32}..{=u32} programmed, LUTCR now {=u32:#x}; LUT[48..50] readback {=u32:#010x} {=u32:#010x}",
        SEQ_JEDEC,
        SEQ_DYN,
        d.lutcr,
        ral::read_reg!(ral::flexspi, nor.f, LUT[48]),
        ral::read_reg!(ral::flexspi, nor.f, LUT[49])
    );
    log_flush(&mut poller);

    // 3. Identify the chip.
    match nor.jedec_id() {
        Ok(id) => {
            d.jedec = id;
            let ok = id == JEDEC_W25Q64JV || id == JEDEC_W25Q64JV_IM;
            defmt::info!(
                "JEDEC ID: {=[u8; 3]:#04x} (expected W25Q64JV {=[u8; 3]:#04x}) -> {=str}",
                id,
                JEDEC_W25Q64JV,
                if ok { "MATCH" } else { "MISMATCH" }
            );
            if !ok {
                d.fail("jedec-mismatch", None);
            }
        }
        Err(e) => {
            defmt::error!("JEDEC ID read failed: {=?}", defmt::Debug2Format(&e));
            d.fail("jedec", Some(e));
        }
    }
    log_flush(&mut poller);
    match (nor.status1(), nor.status2()) {
        (Ok(s1), Ok(s2)) => {
            d.sr1 = s1;
            d.sr2 = s2;
            defmt::info!(
                "status: SR1={=u8:#04x} (BUSY={=bool} WEL={=bool}) SR2={=u8:#04x} (QE={=bool})",
                s1,
                s1 & SR1_BUSY != 0,
                s1 & SR1_WEL != 0,
                s2,
                s2 & SR2_QE != 0
            );
        }
        (r1, r2) => {
            let e = r1.err().or(r2.err());
            defmt::error!("status register read failed: {=?}", defmt::Debug2Format(&e));
            d.fail("status", e);
        }
    }
    log_flush(&mut poller);

    // 4. Settings journal.
    let settings = Journal { block: SETTINGS_BLOCK, kind: KIND_SETTINGS };
    let slots = Journal { block: SLOT_TABLE_BLOCK, kind: KIND_SLOT_TABLE };
    if d.passed() {
        match settings.latest(&nor, &mut poller) {
            Ok((latest, used)) => {
                let (seq, boot_count) = match latest {
                    Some((i, r)) => {
                        let s = Settings::from_payload(&r.payload);
                        defmt::info!("settings: latest record seq {=u32} at page {=u32}, boot_count {=u32}, {=u32} pages in use", r.seq, i, s.boot_count, used);
                        (r.seq, s.boot_count)
                    }
                    None => {
                        defmt::info!("settings: journal empty ({=u32} non-blank pages), starting at seq 1", used);
                        (0, 0)
                    }
                };
                log_flush(&mut poller);
                d.settings_seq = seq + 1;
                let record = Record {
                    kind: KIND_SETTINGS,
                    len: 8,
                    seq: seq + 1,
                    payload: Settings { boot_count: boot_count + 1 }.to_payload(),
                };
                match settings.append(&nor, &record, &mut poller, &mut clock, &mut d.settings) {
                    Ok(()) => match settings.latest(&nor, &mut poller) {
                        Ok((Some((i, r)), _)) if i == d.settings.page && r.seq == seq + 1 => {
                            defmt::info!("settings: seq {=u32} (boot_count {=u32}) written and re-found at page {=u32}", r.seq, boot_count + 1, i);
                        }
                        Ok(_) => {
                            defmt::error!("settings: written record not re-found as latest");
                            d.fail("settings-refind", None);
                        }
                        Err(e) => {
                            defmt::error!("settings: re-scan failed: {=?}", defmt::Debug2Format(&e));
                            d.fail("settings-rescan", Some(e));
                        }
                    },
                    Err(e) => {
                        defmt::error!("settings: append failed: {=?}", defmt::Debug2Format(&e));
                        d.fail("settings-append", Some(e));
                    }
                }
            }
            Err(e) => {
                defmt::error!("settings: scan failed: {=?}", defmt::Debug2Format(&e));
                d.fail("settings-scan", Some(e));
            }
        }
        log_flush(&mut poller);
    }

    // 5. Slot table.
    if d.passed() {
        match slots.latest(&nor, &mut poller) {
            Ok((Some((i, r)), _)) => {
                let t = SlotTable::from_payload(&r.payload);
                d.slots_seq = r.seq;
                d.slots.page = i;
                defmt::info!(
                    "slot table: seq {=u32} at page {=u32}: active={=u8} A{{state {=u8} v{=u32} len {=u32} crc {=u32:#010x} attempts {=u8}}} B{{state {=u8} v{=u32} len {=u32} crc {=u32:#010x} attempts {=u8}}}",
                    r.seq,
                    i,
                    t.active,
                    t.slots[0].state,
                    t.slots[0].version,
                    t.slots[0].len,
                    t.slots[0].crc,
                    t.slots[0].attempts,
                    t.slots[1].state,
                    t.slots[1].version,
                    t.slots[1].len,
                    t.slots[1].crc,
                    t.slots[1].attempts
                );
            }
            Ok((None, used)) => {
                defmt::info!("slot table: none yet ({=u32} non-blank pages); writing the initial table (A = this image, confirmed)", used);
                log_flush(&mut poller);
                let table = SlotTable {
                    active: 0,
                    slots: [
                        SlotEntry { state: SLOT_CONFIRMED, version: 0, len: d.image_end, crc: 0, attempts: 0 },
                        SlotEntry { state: SLOT_EMPTY, version: 0, len: 0, crc: 0, attempts: 0 },
                    ],
                };
                let record = Record { kind: KIND_SLOT_TABLE, len: (4 + 2 * SlotTable::ENTRY_LEN) as u16, seq: 1, payload: table.to_payload() };
                d.slots_seq = 1;
                match slots.append(&nor, &record, &mut poller, &mut clock, &mut d.slots) {
                    Ok(()) => defmt::info!("slot table: written at page {=u32}", d.slots.page),
                    Err(e) => {
                        defmt::error!("slot table: append failed: {=?}", defmt::Debug2Format(&e));
                        d.fail("slots-append", Some(e));
                    }
                }
            }
            Err(e) => {
                defmt::error!("slot table: scan failed: {=?}", defmt::Debug2Format(&e));
                d.fail("slots-scan", Some(e));
            }
        }
        log_flush(&mut poller);
    }

    let mismatches = IP_AHB_MISMATCHES.load(core::sync::atomic::Ordering::Relaxed);
    if mismatches > 0 {
        defmt::error!("{=u32} page(s) read differently through the IP and AHB paths", mismatches);
        d.fail("ip-ahb-mismatch", None);
    }
    if d.passed() {
        defmt::info!("PASS: JEDEC ID matched, settings record erased/programmed/verified through IP and AHB reads, slot table present, every scanned page identical on both read paths");
    } else {
        defmt::error!("FAIL at stage {=str}", d.stage);
    }
    log_flush(&mut poller);

    let mut last = clock.now_us();
    let mut last_blink = last;
    let blink_us: u64 = if d.passed() { 500_000 } else { 100_000 };
    loop {
        poller.poll();
        let now = clock.now_us();
        if now - last_blink >= blink_us {
            last_blink = now;
            led.toggle();
        }
        if now - last >= 5_000_000 {
            last = now;
            if d.passed() {
                defmt::info!(
                    "nor_storage PASS, uptime {=u64} s: JEDEC {=[u8; 3]:#04x}, FLSHSZ {=u32}->{=u32} KB, settings seq {=u32} @page {=u32} (erase {=u64} us, program {=u64} us), slots seq {=u32} @page {=u32}, IP/AHB mismatches {=u32}",
                    now / 1_000_000,
                    d.jedec,
                    d.flshsz_before_kb,
                    d.flshsz_after_kb,
                    d.settings_seq,
                    d.settings.page,
                    d.settings.erase_us,
                    d.settings.program_us,
                    d.slots_seq,
                    d.slots.page,
                    mismatches
                );
            } else {
                let (code, detail) = match d.err {
                    Some(e) => (e.code(), e.detail()),
                    None => (0, [0; 4]),
                };
                defmt::error!(
                    "nor_storage FAIL at stage {=str} (err code {=u8}: 1 NotIdle[sts0] 2 Timeout[waiting,intr,rxfsts] 3 Command[sts1] 4 NoWel[sr1] 5 Busy[sr1] 6 Verify[byte,wrote,ip,ahb] 7 NotBlank[addr,first]; detail {=u32:#010x} {=u32:#010x} {=u32:#010x} {=u32:#010x}), uptime {=u64} s | image_end {=u32:#08x} MCR0 {=u32:#010x} FLSHSZ {=u32}->{=u32} KB LUTCR {=u32:#x} FCB tag {=u32:#010x} size {=u32:#010x} | JEDEC {=[u8; 3]:#04x} SR1 {=u8:#04x} SR2 {=u8:#04x} | settings seq {=u32} page {=u32} erased={=bool} ({=u64} us) programmed {=u64} us ip_match={=bool} ahb_match={=bool} | slots seq {=u32} page {=u32} ip_match={=bool} ahb_match={=bool} | IP/AHB mismatches {=u32} | INTR now {=u32:#010x} STS0 {=u32:#010x} STS1 {=u32:#010x}",
                    d.stage,
                    code,
                    detail[0],
                    detail[1],
                    detail[2],
                    detail[3],
                    now / 1_000_000,
                    d.image_end,
                    d.mcr0,
                    d.flshsz_before_kb,
                    d.flshsz_after_kb,
                    d.lutcr,
                    d.fcb_tag,
                    d.fcb_a1_size,
                    d.jedec,
                    d.sr1,
                    d.sr2,
                    d.settings_seq,
                    d.settings.page,
                    d.settings.erased,
                    d.settings.erase_us,
                    d.settings.program_us,
                    d.settings.ip_match,
                    d.settings.ahb_match,
                    d.slots_seq,
                    d.slots.page,
                    d.slots.ip_match,
                    d.slots.ahb_match,
                    mismatches,
                    ral::read_reg!(ral::flexspi, nor.f, INTR),
                    ral::read_reg!(ral::flexspi, nor.f, STS0),
                    ral::read_reg!(ral::flexspi, nor.f, STS1)
                );
            }
            log_flush(&mut poller);
        }
    }
}
