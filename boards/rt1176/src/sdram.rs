// SPDX-License-Identifier: AGPL-3.0-or-later
//! The VisionSOM-RT1176's SDRAM on the SEMC: its register set-up and a memory test.
//!
//! **Source.** SoMLabs' XIP DCD for the module (SLS14RT1176_800C_64R_16QSPI; `xip_dcd/dcd.c`,
//! MCUXpresso Config Tools DCDx v3.0 output dated 2024-03-11), byte for byte the same as NXP's
//! EVK-MIMXRT1170 DCD except two words (below).  From the DCD, unchanged:
//!
//! * pads: SW_MUX_CTL GPIO_EMC_B1_00..38 and GPIO_EMC_B2_00..17 = 0 (ALT0, SEMC), GPIO_EMC_B1_39
//!   = 0x10 (ALT0 + SION: SEMC_DQS, read back as the dummy read strobe); SW_PAD_CTL of all of
//!   them = 0x08.  None of these pads is used by the VisionCB rack (it uses GPIO_EMC_B1_41 and
//!   GPIO_EMC_B2_19/20 for the Ethernet PHY's reset and MDC/MDIO).
//! * MCR 0x1000_0004 (bus timeout 0x10, DQSMD), BMCR0/BMCR1 0x81.
//! * SDRAMCR0: 32-bit port, burst 8, 9 column bits, CAS latency 3, 4 banks.
//! * SDRAMCR1 0x0077_2A22 and SDRAMCR2 0x0001_0A0D (minimum times in SEMC clocks, field =
//!   clocks - 1: PRE2ACT 3, ACT2RW 3, RFRC 11, WRC 2, CKEOFF 8, ACT2PRE 8; SRRC 14, REF2REF 11,
//!   ACT2ACT 2, idle timeout 256 prescaler periods).
//! * the start-up commands: IPCR0 = 0x8000_0000, IPCR1 = 2, IPCR2 = 0, PRECHARGE ALL, AUTO
//!   REFRESH twice, MODE SET 0x33 (burst 8, CAS 3), then refresh on.
//!
//! **Differences from the DCD (ours).**
//! * SEMC clock: the DCD sets the SEMC root to 0x703 (SYS_PLL3 PFD0 / 4).  Our firmware never
//!   sets PFD0, and `clocks::Analog::sys_pll3_div2_on` gates every SYS_PLL3 PFD when it has to
//!   power the PLL itself, so PFD0's frequency here is unknown and may be no clock at all.  The
//!   root is set to [`SEMC_ROOT_MUX`] = SYS_PLL2 (the boot ROM's 528 MHz, [`crate::clocks::SYS_PLL2_HZ`],
//!   already running: the caller checks, nothing here starts or changes a PLL) / [`SEMC_ROOT_DIV`]
//!   = 4 = **132 MHz** ([`SEMC_HZ`]).  The DCD's numbers are NXP's EVK numbers, written for its
//!   166 MHz SEMC (EVK board files; assumed here, not verified for the module).  A slower clock
//!   only lengthens the minimum times of SDRAMCR1/2 (in clocks, unchanged), so they are kept.
//! * Refresh (SDRAMCR3): the DCD's 0x2121_0409 (prescaler 65 clocks, RT 34 periods, burst 5) is
//!   in clocks too, and a slower clock stretches the refresh interval, which is a maximum.  It is
//!   derived instead ([`SDRAMCR3`]) from the geometry: 64 MiB / 4 bytes / 4 banks / 512 columns
//!   = 8192 rows in 32 ms (half JEDEC's 64 ms: the extended-temperature rate, as the module's
//!   part is not known) = 3.906 us per refresh command; one row a refresh (burst 1, as NXP's
//!   SDK example) every 7 x 65 = 455 clocks = 3.447 us at 132 MHz.
//! * SDRAMCR0: the DCD's 0xF36 sets bit 2, which the RT1176 header lists as reserved (NXP's EVK
//!   DCD has 0xF32): written as 0xF32.
//! * BR0: the DCD's comment says 0x8000_001D (64 MiB at 0x8000_0000) but its bytes say
//!   0x8000_001F (128 MiB).  The geometry above is 64 MiB (the part name's "64R"): 0x8000_001D.
//! * Every IP command waits for IPCMDDONE with a time limit and checks IPCMDERR (the DCD waits
//!   with NOPs and checks nothing), and the controller is soft-reset first (the SDK's
//!   `SEMC_Init`).
//!
//! Untested on hardware.

use core::ptr::{read_volatile, write_volatile};

/// The SDRAM window and its size.
pub const BASE: u32 = 0x8000_0000;
pub const BYTES: usize = 64 * 1024 * 1024;
pub const WORDS: usize = BYTES / 4;

/// The SEMC's clock root (`kCLOCK_Root_Semc`), its LPCG (`kCLOCK_Semc`) and its observer
/// (`CCM_OBS_SEMC_CLK_ROOT`).
pub const ROOT: usize = 4;
pub const LPCG: usize = 33;
pub const OBS: (u32, usize) = (132, 2);
/// `kCLOCK_SEMC_ClockRoot_MuxSysPll2Out`.
pub const SEMC_ROOT_MUX: u32 = 5;
pub const SEMC_ROOT_DIV: u32 = 4;
pub const SEMC_HZ: u32 = (crate::clocks::SYS_PLL2_HZ / SEMC_ROOT_DIV as u64) as u32;
const _: () = assert!(SEMC_HZ == 132_000_000 && SEMC_HZ <= 166_000_000);

// --- SEMC registers (0x400D_4000, the DCD's addresses) ---------------------------------------
const SEMC: u32 = 0x400D_4000;
const MCR: u32 = 0x00;
const BMCR0: u32 = 0x08;
const BMCR1: u32 = 0x0C;
const BR0: u32 = 0x10;
const INTR: u32 = 0x3C;
const SDRAMCR0_R: u32 = 0x40;
const SDRAMCR1_R: u32 = 0x44;
const SDRAMCR2_R: u32 = 0x48;
const SDRAMCR3_R: u32 = 0x4C;
const IPCR0: u32 = 0x90;
const IPCR1: u32 = 0x94;
const IPCR2: u32 = 0x98;
const IPCMD: u32 = 0x9C;
const IPTXDAT: u32 = 0xA0;
const STS0: u32 = 0xC0;

const MCR_SWRST: u32 = 1;
const INTR_IPCMDDONE: u32 = 1;
const INTR_IPCMDERR: u32 = 2;
const IPCMD_KEY: u32 = 0xA55A << 16;
const CMD_MODESET: u32 = 0x0A;
const CMD_AUTOREFRESH: u32 = 0x0C;
const CMD_PRECHARGE_ALL: u32 = 0x0F;

pub const MCR_VALUE: u32 = 0x1000_0004;
pub const BMCR_VALUE: u32 = 0x81;
pub const BR0_VALUE: u32 = BASE | (14 << 1) | 1; // MS 14 = 64 MiB, valid
const _: () = assert!(BR0_VALUE == 0x8000_001D);
pub const SDRAMCR0: u32 = 0b10 | (0b011 << 4) | (0b11 << 8) | (0b11 << 10);
const _: () = assert!(SDRAMCR0 == 0xF32);
pub const SDRAMCR1: u32 = 0x0077_2A22;
pub const SDRAMCR2: u32 = 0x0001_0A0D;
/// The mode register: burst 8 (3), CAS 3 (<< 4), as the DCD.
pub const MODE: u32 = 0x33;

/// The geometry's rows (13 row bits), from 64 MiB, 32 bits, 4 banks, 9 column bits.
pub const ROWS: u32 = (BYTES / 4 / 4 / 512) as u32;
const _: () = assert!(ROWS == 8192);
/// Every row each 32 ms (JEDEC's 64 ms halved, for a part refreshed at the extended-temperature
/// rate), in picoseconds per refresh command.
pub const REFRESH_PS: u64 = 32_000_000_000 / ROWS as u64;
/// Prescaler period = PRESCALE x 16 + 1 clocks (the DCD's 4: 65 clocks).
pub const PRESCALE: u32 = 4;
pub const PRESCALE_CLOCKS: u32 = PRESCALE * 16 + 1;
/// Refresh every (RT + 1) prescaler periods: the largest RT inside [`REFRESH_PS`].
pub const RT: u32 = refresh_rt(SEMC_HZ);
pub const fn refresh_rt(hz: u32) -> u32 {
    let period_ps = PRESCALE_CLOCKS as u64 * 1_000_000_000_000 / hz as u64;
    (REFRESH_PS / period_ps) as u32 - 1
}
/// UT as the DCD (equal to RT), burst 1 (REBL 0), refresh enable left to [`init`].
pub const SDRAMCR3: u32 = (RT << 24) | (RT << 16) | (PRESCALE << 8);
const _: () = assert!(RT == 6 && SDRAMCR3 == 0x0606_0400);

/// The refresh interval [`SDRAMCR3`] gives, in picoseconds.
pub const fn refresh_interval_ps(hz: u32) -> u64 {
    (refresh_rt(hz) as u64 + 1) * PRESCALE_CLOCKS as u64 * 1_000_000_000_000 / hz as u64
}
const _: () = assert!(refresh_interval_ps(SEMC_HZ) <= REFRESH_PS);

/// A minimum time in SDRAMCR1/2 (field = clocks - 1) in picoseconds at `hz`.
pub const fn field_ps(field: u32, hz: u32) -> u64 {
    (field as u64 + 1) * 1_000_000_000_000 / hz as u64
}

// --- pads (IOMUXC, the DCD's addresses) ------------------------------------------------------
const MUX_EMC_B1_00: u32 = 0x400E_8010;
const MUX_EMC_B2_00: u32 = 0x400E_80B8;
const PAD_EMC_B1_00: u32 = 0x400E_8254;
const PAD_EMC_B2_00: u32 = 0x400E_82FC;
const PAD_CTL: u32 = 0x08;
/// SION on the DQS pad (B1_39).
const MUX_DQS: u32 = 0x10;

/// Why [`init`] stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, defmt::Format)]
pub enum InitError {
    /// MCR SWRST did not clear.
    ResetTimeout,
    /// An IP command did not report done in time: `cmd`.
    CmdTimeout(u32),
    /// An IP command reported an error: `cmd`, INTR.
    CmdError(u32, u32),
    /// The controller did not read idle (STS0) before the commands.
    NotIdle,
}

fn reg(off: u32) -> *mut u32 {
    (SEMC + off) as *mut u32
}

/// The DCD's pads.  The caller owns them (nothing else in the image uses GPIO_EMC_B1_00..39 or
/// GPIO_EMC_B2_00..17) and has the IOMUXC clock on.
pub fn pads() {
    // SAFETY: IOMUXC registers of pads only the SDRAM uses (module doc)
    unsafe {
        for i in 0..40u32 {
            write_volatile((MUX_EMC_B1_00 + 4 * i) as *mut u32, if i == 39 { MUX_DQS } else { 0 });
            write_volatile((PAD_EMC_B1_00 + 4 * i) as *mut u32, PAD_CTL);
        }
        for i in 0..18u32 {
            write_volatile((MUX_EMC_B2_00 + 4 * i) as *mut u32, 0);
            write_volatile((PAD_EMC_B2_00 + 4 * i) as *mut u32, PAD_CTL);
        }
    }
}

/// One IP command to the SDRAM at [`BASE`], waiting up to `limit_us` for it.
fn ip_command(cmd: u32, now_us: &impl Fn() -> u32, limit_us: u32) -> Result<(), InitError> {
    // SAFETY: SEMC registers, the caller's
    unsafe {
        write_volatile(reg(INTR), INTR_IPCMDDONE | INTR_IPCMDERR); // write 1 to clear
        write_volatile(reg(IPCMD), IPCMD_KEY | cmd);
        let start = now_us();
        loop {
            let intr = read_volatile(reg(INTR));
            if intr & INTR_IPCMDDONE != 0 {
                write_volatile(reg(INTR), INTR_IPCMDDONE | INTR_IPCMDERR);
                if intr & INTR_IPCMDERR != 0 {
                    return Err(InitError::CmdError(cmd, intr));
                }
                return Ok(());
            }
            if now_us().wrapping_sub(start) > limit_us {
                return Err(InitError::CmdTimeout(cmd));
            }
        }
    }
}

/// The SEMC set up for the SDRAM and the chip's start-up commands sent (module doc).  The
/// caller has set the SEMC's clock root, turned its LPCG on, set the [`pads`] and waited for the
/// chip's power-up time with the clock running.  Every wait is bounded (`now_us` in
/// microseconds); nothing here reads or writes the SDRAM window itself.
pub fn init(now_us: impl Fn() -> u32) -> Result<(), InitError> {
    const LIMIT_US: u32 = 10_000;
    // SAFETY: SEMC registers; the caller owns the controller
    unsafe {
        write_volatile(reg(MCR), MCR_SWRST);
        let start = now_us();
        while read_volatile(reg(MCR)) & MCR_SWRST != 0 {
            if now_us().wrapping_sub(start) > LIMIT_US {
                return Err(InitError::ResetTimeout);
            }
        }
        write_volatile(reg(MCR), MCR_VALUE);
        write_volatile(reg(BMCR0), BMCR_VALUE);
        write_volatile(reg(BMCR1), BMCR_VALUE);
        write_volatile(reg(BR0), BR0_VALUE);
        write_volatile(reg(SDRAMCR0_R), SDRAMCR0);
        write_volatile(reg(SDRAMCR1_R), SDRAMCR1);
        write_volatile(reg(SDRAMCR2_R), SDRAMCR2);
        write_volatile(reg(SDRAMCR3_R), SDRAMCR3);
        write_volatile(reg(IPCR0), BASE);
        write_volatile(reg(IPCR1), 2);
        write_volatile(reg(IPCR2), 0);
        let start = now_us();
        while read_volatile(reg(STS0)) & 1 == 0 {
            if now_us().wrapping_sub(start) > LIMIT_US {
                return Err(InitError::NotIdle);
            }
        }
    }
    ip_command(CMD_PRECHARGE_ALL, &now_us, LIMIT_US)?;
    ip_command(CMD_AUTOREFRESH, &now_us, LIMIT_US)?;
    ip_command(CMD_AUTOREFRESH, &now_us, LIMIT_US)?;
    // SAFETY: as above
    unsafe { write_volatile(reg(IPTXDAT), MODE) };
    ip_command(CMD_MODESET, &now_us, LIMIT_US)?;
    // SAFETY: as above
    unsafe { write_volatile(reg(SDRAMCR3_R), SDRAMCR3 | 1) };
    Ok(())
}

/// Turn the SEMC back off after a failed bring-up (MDIS), so it issues nothing.
pub fn disable() {
    // SAFETY: the SEMC's MCR, the caller's
    unsafe { write_volatile(reg(MCR), MCR_VALUE | 2) };
}

// --- the memory test -------------------------------------------------------------------------

/// Word-addressed memory under test.
pub trait Mem {
    fn words(&self) -> usize;
    fn read(&mut self, i: usize) -> u32;
    fn write(&mut self, i: usize, v: u32);
}

/// The SDRAM window by volatile word accesses.  Only with the window mapped.
pub struct Window;

impl Mem for Window {
    fn words(&self) -> usize {
        WORDS
    }
    fn read(&mut self, i: usize) -> u32 {
        debug_assert!(i < WORDS);
        // SAFETY: inside the SDRAM window, which the caller has mapped
        unsafe { read_volatile((BASE as *const u32).add(i)) }
    }
    fn write(&mut self, i: usize, v: u32) {
        debug_assert!(i < WORDS);
        // SAFETY: as `read`
        unsafe { write_volatile((BASE as *mut u32).add(i), v) }
    }
}

/// Which part of the test found a fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq, defmt::Format)]
pub enum Part {
    DataBus,
    AddressBus,
    Pattern,
}

/// A word that read back wrong: its byte offset from [`BASE`], what was written, what came back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, defmt::Format)]
pub struct Fault {
    pub part: Part,
    pub offset: u32,
    pub wrote: u32,
    pub read: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    More,
    Pass,
    Fail(Fault),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    DataBus,
    AddressBus,
    Fill,
    Check,
    Done,
}

/// The pattern word for word `i`: unique per address (an aliased address line reads another
/// word's value) and about half the bits set, varying from word to word.
pub const fn pattern(i: usize) -> u32 {
    (i as u32).wrapping_mul(0x9E37_79B1) ^ 0xA5C3_5A3C
}

/// The test, a few words at a time ([`MemTest::step`]) so the caller can yield between steps:
/// the data bus (walking ones and walking zeros at word 0), the address bus (every power-of-two
/// word offset against word 0, Barr's test: an address line stuck high or low, or two shorted),
/// then a pattern pass ([`pattern`]): every `stride`-th word written, then read back.
pub struct MemTest<M: Mem> {
    mem: M,
    phase: Phase,
    i: usize,
    stride: usize,
}

impl<M: Mem> MemTest<M> {
    pub fn new(mem: M) -> Self {
        assert!(mem.words().is_power_of_two() && mem.words() >= 2);
        MemTest { mem, phase: Phase::DataBus, i: 0, stride: 1 }
    }

    /// The pattern pass's stride in words.
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// Words of the pattern pass done so far (written, then read) out of `2 x words / stride`.
    pub fn pattern_done(&self) -> usize {
        match self.phase {
            Phase::Fill => self.i / self.stride,
            Phase::Check => (self.mem.words() + self.i) / self.stride,
            Phase::Done => 2 * self.mem.words() / self.stride,
            _ => 0,
        }
    }

    /// Restart the pattern pass with every `stride`-th word only (a power of two).  Words already
    /// written are left as they are.
    pub fn restart_pattern(&mut self, stride: usize) {
        assert!(stride.is_power_of_two() && stride <= self.mem.words());
        if matches!(self.phase, Phase::Fill | Phase::Check) {
            self.phase = Phase::Fill;
            self.i = 0;
        }
        self.stride = stride;
    }

    fn fault(&self, part: Part, i: usize, wrote: u32, read: u32) -> Step {
        Step::Fail(Fault { part, offset: (i * 4) as u32, wrote, read })
    }

    /// Up to about `budget` word accesses (the bus tests run whole in one step: 64 and
    /// ~log2(words)^2 accesses).
    pub fn step(&mut self, budget: usize) -> Step {
        let words = self.mem.words();
        match self.phase {
            Phase::DataBus => {
                for bit in 0..32 {
                    for v in [1u32 << bit, !(1u32 << bit)] {
                        self.mem.write(0, v);
                        let r = self.mem.read(0);
                        if r != v {
                            return self.fault(Part::DataBus, 0, v, r);
                        }
                    }
                }
                self.phase = Phase::AddressBus;
                Step::More
            }
            Phase::AddressBus => {
                const PAT: u32 = 0xAAAA_AAAA;
                const ANTI: u32 = 0x5555_5555;
                let offs = || core::iter::successors(Some(1usize), |o| Some(o << 1)).take_while(|o| *o < words);
                for o in offs() {
                    self.mem.write(o, PAT);
                }
                self.mem.write(0, ANTI);
                for o in offs() {
                    let r = self.mem.read(o);
                    if r != PAT {
                        return self.fault(Part::AddressBus, o, PAT, r);
                    }
                }
                self.mem.write(0, PAT);
                for t in offs() {
                    self.mem.write(t, ANTI);
                    let r = self.mem.read(0);
                    if r != PAT {
                        return self.fault(Part::AddressBus, 0, PAT, r);
                    }
                    for o in offs().filter(|o| *o != t) {
                        let r = self.mem.read(o);
                        if r != PAT {
                            return self.fault(Part::AddressBus, o, PAT, r);
                        }
                    }
                    self.mem.write(t, PAT);
                }
                self.phase = Phase::Fill;
                self.i = 0;
                Step::More
            }
            Phase::Fill => {
                let mut n = 0;
                while self.i < words && n < budget {
                    self.mem.write(self.i, pattern(self.i));
                    self.i += self.stride;
                    n += 1;
                }
                if self.i >= words {
                    self.phase = Phase::Check;
                    self.i = 0;
                }
                Step::More
            }
            Phase::Check => {
                let mut n = 0;
                while self.i < words && n < budget {
                    let (w, r) = (pattern(self.i), self.mem.read(self.i));
                    if r != w {
                        return self.fault(Part::Pattern, self.i, w, r);
                    }
                    self.i += self.stride;
                    n += 1;
                }
                if self.i >= words {
                    self.phase = Phase::Done;
                    return Step::Pass;
                }
                Step::More
            }
            Phase::Done => Step::Pass,
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;
    use std::vec::Vec;

    /// Host memory with optional faults: a data bit stuck at 0, an address bit ignored
    /// (aliasing).
    struct Ram {
        m: Vec<u32>,
        stuck_low: u32,
        alias_bit: Option<usize>,
    }
    impl Ram {
        fn new(words: usize) -> Ram {
            Ram { m: vec![0; words], stuck_low: 0, alias_bit: None }
        }
        fn at(&self, i: usize) -> usize {
            match self.alias_bit {
                Some(b) => i & !(1 << b),
                None => i,
            }
        }
    }
    impl Mem for Ram {
        fn words(&self) -> usize {
            self.m.len()
        }
        fn read(&mut self, i: usize) -> u32 {
            self.m[self.at(i)]
        }
        fn write(&mut self, i: usize, v: u32) {
            let a = self.at(i);
            self.m[a] = v & !self.stuck_low;
        }
    }

    fn run<M: Mem>(t: &mut MemTest<M>) -> Step {
        loop {
            match t.step(1000) {
                Step::More => continue,
                s => return s,
            }
        }
    }

    #[test]
    fn good_memory_passes_full_and_sparse() {
        let mut t = MemTest::new(Ram::new(1 << 16));
        assert_eq!(run(&mut t), Step::Pass);
        assert_eq!(t.pattern_done(), 2 << 16);
        let mut t = MemTest::new(Ram::new(1 << 16));
        // the first steps, then sparse
        for _ in 0..4 {
            assert_eq!(t.step(1000), Step::More);
        }
        t.restart_pattern(256);
        assert_eq!(run(&mut t), Step::Pass);
        assert_eq!(t.pattern_done(), 2 * (1 << 16) / 256);
    }

    #[test]
    fn stuck_data_bit_fails_the_data_bus() {
        let mut ram = Ram::new(1 << 12);
        ram.stuck_low = 1 << 17;
        match run(&mut MemTest::new(ram)) {
            Step::Fail(f) => assert_eq!((f.part, f.wrote ^ f.read), (Part::DataBus, 1 << 17)),
            s => panic!("{s:?}"),
        }
    }

    #[test]
    fn aliased_address_line_fails_the_address_bus() {
        for b in [0, 5, 11] {
            let mut ram = Ram::new(1 << 12);
            ram.alias_bit = Some(b);
            match run(&mut MemTest::new(ram)) {
                Step::Fail(f) => assert_eq!(f.part, Part::AddressBus, "bit {b}"),
                s => panic!("bit {b}: {s:?}"),
            }
        }
    }

    #[test]
    fn pattern_is_unique_per_word() {
        // odd multiplier: a bijection on u32, so no two words of the window share a value
        let mut v: Vec<u32> = (0..1 << 16).map(pattern).collect();
        v.sort_unstable();
        v.dedup();
        assert_eq!(v.len(), 1 << 16);
    }

    #[test]
    fn timings_at_132_mhz_cover_the_dcds_at_166() {
        // every SDRAMCR1/2 minimum time is at least as long at our clock as at the DCD's
        for (reg, fields) in [(SDRAMCR1, [(0, 4), (4, 4), (8, 5), (13, 3), (16, 4), (20, 4)].as_slice()),
                              (SDRAMCR2, [(0, 8), (8, 8), (16, 8)].as_slice())] {
            for &(sh, w) in fields {
                let f = (reg >> sh) & ((1 << w) - 1);
                assert!(field_ps(f, SEMC_HZ) >= field_ps(f, 166_000_000));
            }
        }
        // the refresh: one command at most every 3.906 us; the DCD's at 166 MHz was 5 rows a
        // 13.3 us burst (2.66 us a row), ours one row each 3.447 us
        assert_eq!(REFRESH_PS, 3_906_250);
        assert_eq!(refresh_interval_ps(SEMC_HZ), 3_446_969);
        let dcd_ps = 34u64 * 65 * 1_000_000_000_000 / 166_000_000;
        assert_eq!(dcd_ps, 13_313_253);
        // CR1's decoded fields, as in the module doc
        assert_eq!((SDRAMCR1 & 0xF, (SDRAMCR1 >> 8) & 0x1F, (SDRAMCR1 >> 13) & 7), (2, 10, 1));
    }
}
