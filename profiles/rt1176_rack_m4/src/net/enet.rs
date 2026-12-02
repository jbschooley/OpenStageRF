// SPDX-License-Identifier: AGPL-3.0-or-later
//! ENET_1G in RGMII mode at 10/100 Mb/s, polled (no interrupts), as a `smoltcp` device.
//!
//! In-repo because `imxrt-enet` 0.1.0 takes only the 10/100 `ENET` instance; the register use and
//! the enhanced buffer descriptors follow that crate (`imxrt-enet` 0.1.0 `lib.rs` / `bd/*.rs`,
//! MIT OR Apache-2.0: little-endian descriptors with ECR.DBSWP, EN1588 for the 32-byte enhanced
//! layout, store-and-forward both ways) and NXP's SDK `fsl_enet.c` for the ENET_1G parts
//! (`ENET_SetMacController`: RCR.RGMII_EN with MII_MODE for RGMII; `ENET_SetMII`: ECR.SPEED clear
//! for 10/100, RCR.RMII_10T for 10).  Differences from the crate: descriptors are written with
//! plain volatile word stores (no atomic read-modify-writes on OCRAM shared with a DMA master),
//! checksums are left to smoltcp (no TACC/RACC offload), and the receive side has a per-pass
//! frame budget ([`Enet::set_budget`]) so the M4's loop does bounded work.
//!
//! Rings and buffers live in `.ocram_bss` (memory.x): bus masters see the M4's TCMs at other
//! addresses.  The M4's LMEM system bus cache is on and holds these lines whatever the MPU says
//! [measured 2026-10-26] (`super::lmem`): forced write-through, so the M4's descriptor and
//! frame stores reach the OCRAM at once and the ordering needed on that side is a DMB between a
//! descriptor's fields and its ownership bit and a DSB before the doorbell write; every read of
//! what the DMA writes (a descriptor's words, a received frame's bytes) comes after an
//! invalidate of its lines ([`desc_fresh`], [`RxToken`]'s `consume`).

use core::ptr::{read_volatile, write_volatile};

use imxrt_ral as ral;
use ral::enet_1g as e;

pub const RX_N: usize = 4;
pub const TX_N: usize = 4;
/// Buffer size: a multiple of 16 (MRBR), more than a 1518-byte frame.
pub const BUF: usize = 1536;
/// The largest frame handed to the MAC (without the CRC it appends).
pub const MTU: usize = 1514;

// descriptor word 0: flags << 16 | length (little-endian with DBSWP)
const RX_EMPTY: u32 = 1 << (15 + 16);
const WRAP: u32 = 1 << (13 + 16);
const RX_LAST: u32 = 1 << (11 + 16);
/// LG, NO, CR, OV, TR: too long, non-octet, CRC, overrun, truncated.
const RX_ERRORS: u32 = (1 << (5 + 16)) | (1 << (4 + 16)) | (1 << (2 + 16)) | (1 << (1 + 16)) | (1 << 16);
const TX_READY: u32 = 1 << (15 + 16);
const TX_LAST: u32 = 1 << (11 + 16);
const TX_CRC: u32 = 1 << (10 + 16);
/// Enhanced TX word 2, low half: TXE (any transmit error).
const TX_ERR: u32 = 1 << 15;

/// 224.0.0.251's MAC (RFC 1112 §6.4: 01:00:5E and the group's low 23 bits).
const MDNS_MAC: [u8; 6] = [0x01, 0x00, 0x5E, 0x00, 0x00, 0xFB];

/// The (GAUR, GALR) bit for a group MAC: the top 6 bits of the CRC-32 (reflected, 0xEDB88320,
/// from all ones, not inverted) of its 6 bytes, NXP SDK `fsl_enet.c` `ENET_AddMulticastGroup`
/// (Linux `fec_main.c` `set_multicast_list` the same).
const fn group_hash(mac: &[u8; 6]) -> (u32, u32) {
    let mut crc = 0xFFFF_FFFFu32;
    let mut i = 0;
    while i < 6 {
        let mut c = mac[i] as u32;
        let mut k = 0;
        while k < 8 {
            let x = (c ^ crc) & 1;
            crc >>= 1;
            c >>= 1;
            if x != 0 {
                crc ^= 0xEDB8_8320;
            }
            k += 1;
        }
        i += 1;
    }
    let h = crc >> 26;
    if h & 0x20 != 0 {
        (1 << (h & 0x1F), 0)
    } else {
        (0, 1 << (h & 0x1F))
    }
}

#[repr(C, align(64))]
struct Ring<const N: usize>([[u32; 8]; N]);
#[repr(C, align(64))]
struct Buffers<const N: usize>([[u8; BUF]; N]);

#[link_section = ".ocram_bss.enet_rx_ring"]
static mut RX_RING: Ring<RX_N> = Ring([[0; 8]; RX_N]);
#[link_section = ".ocram_bss.enet_tx_ring"]
static mut TX_RING: Ring<TX_N> = Ring([[0; 8]; TX_N]);
#[link_section = ".ocram_bss.enet_rx_buf"]
static mut RX_BUF: Buffers<RX_N> = Buffers([[0; BUF]; RX_N]);
#[link_section = ".ocram_bss.enet_tx_buf"]
static mut TX_BUF: Buffers<TX_N> = Buffers([[0; BUF]; TX_N]);

fn regs() -> &'static e::RegisterBlock {
    // SAFETY: ENET_1G's register block; the M4's network code is its only user (the M7 only
    // turned its clock on, enet_prep.rs)
    unsafe { &*e::ENET_1G }
}

fn rx_desc(i: usize) -> *mut u32 {
    // SAFETY: an element of the static ring, by raw pointer (shared with the DMA)
    unsafe { core::ptr::addr_of_mut!(RX_RING.0[i]).cast() }
}
fn tx_desc(i: usize) -> *mut u32 {
    // SAFETY: as rx_desc
    unsafe { core::ptr::addr_of_mut!(TX_RING.0[i]).cast() }
}
/// The cache lines of descriptor `d` (32 bytes: one 32-byte line or two 16-byte ones, `super::lmem`) invalidated,
/// before reading any word the DMA writes back in it.
fn desc_fresh(d: *mut u32) {
    super::lmem::invalidate(d as usize, 32);
}
fn rx_buf(i: usize) -> *mut u8 {
    // SAFETY: as rx_desc
    unsafe { core::ptr::addr_of_mut!(RX_BUF.0[i]).cast() }
}
fn tx_buf(i: usize) -> *mut u8 {
    // SAFETY: as rx_desc
    unsafe { core::ptr::addr_of_mut!(TX_BUF.0[i]).cast() }
}

/// One direction's ring position and counts.
#[derive(Clone, Copy, Default)]
pub struct Side {
    i: usize,
    pub frames: u32,
    pub errors: u32,
}

pub struct Enet {
    pub rx: Side,
    pub tx: Side,
    budget: u32,
    cycles_per_us: u32,
    pub mdio_max_us: u32,
}

/// Spin `us` microseconds on the core's cycle counter (no bus access).
pub fn spin_us(cycles_per_us: u32, us: u32) {
    let start = cortex_m::peripheral::DWT::cycle_count();
    let n = cycles_per_us.saturating_mul(us);
    while cortex_m::peripheral::DWT::cycle_count().wrapping_sub(start) < n {
        core::hint::spin_loop();
    }
}

impl Enet {
    /// Reset the MAC and set it up (RGMII, 100 Mb/s full duplex until the PHY says otherwise),
    /// MAC disabled.  `bus_hz` is the IPG clock (the MDC divider).  None if the reset bit did not
    /// clear within 1 ms.
    pub fn new(mac: &[u8; 6], bus_hz: u32, cycles_per_us: u32) -> Option<Enet> {
        let r = regs();
        r.ECR.write(r.ECR.read() | e::ECR::RESET::mask);
        let mut waited = 0;
        while r.ECR.read() & e::ECR::RESET::mask != 0 {
            if waited >= 1000 {
                return None;
            }
            spin_us(cycles_per_us, 1);
            waited += 1;
        }
        r.EIMR.write(0);
        r.EIR.write(0xFFFF_FFFF);
        // MDC <= 2.5 MHz (IEEE 802.3), hold >= 10 ns
        let mii_speed = bus_hz.div_ceil(2 * 2_500_000) - 1;
        let hold = (bus_hz / 100_000_000).min(7);
        r.MSCR.write((mii_speed << e::MSCR::MII_SPEED::offset) | (hold << e::MSCR::HOLDTIME::offset));
        r.MRBR.write(((BUF as u32) >> 4) << 4);
        r.RCR.write(
            (1518 << e::RCR::MAX_FL::offset)
                | e::RCR::CRCFWD::mask
                | e::RCR::PADEN::mask
                | e::RCR::RGMII_EN::mask
                | e::RCR::MII_MODE::mask,
        );
        r.TCR.write(e::TCR::FDEN::mask);
        r.TFWR.write(e::TFWR::STRFWD::mask);
        r.RSFL.write(0);
        r.TACC.write(0);
        r.RACC.write(0);
        // unicast to us, broadcast, and the one multicast group the stack joins (mDNS): its
        // bit in the group hash filter (any other group sharing the bit gets through too, and
        // smoltcp drops it)
        let (gaur, galr) = group_hash(&MDNS_MAC);
        r.GAUR.write(gaur);
        r.GALR.write(galr);
        r.IAUR.write(0);
        r.IALR.write(0);
        r.PALR.write(u32::from_be_bytes([mac[0], mac[1], mac[2], mac[3]]));
        r.PAUR.write(u32::from_be_bytes([mac[4], mac[5], 0, 0]) | 0x8808);
        // MIB counters on, cleared
        r.MIBC.write(e::MIBC::MIB_CLEAR::mask);
        r.MIBC.write(0);
        let mut enet = Enet {
            rx: Side::default(),
            tx: Side::default(),
            budget: 0,
            cycles_per_us,
            mdio_max_us: 0,
        };
        enet.rings();
        Some(enet)
    }

    /// Descriptors to their start state and the ring registers (the MAC must be disabled: that
    /// also resets its own ring pointers).
    fn rings(&mut self) {
        for i in 0..RX_N {
            let d = rx_desc(i);
            // SAFETY: the descriptor's words; the MAC is disabled, nothing else uses them
            unsafe {
                for w in 1..8 {
                    write_volatile(d.add(w), 0);
                }
                write_volatile(d.add(1), rx_buf(i) as u32);
                cortex_m::asm::dmb();
                write_volatile(d, RX_EMPTY | if i == RX_N - 1 { WRAP } else { 0 });
            }
        }
        for i in 0..TX_N {
            let d = tx_desc(i);
            // SAFETY: as above
            unsafe {
                for w in 1..8 {
                    write_volatile(d.add(w), 0);
                }
                write_volatile(d.add(1), tx_buf(i) as u32);
                cortex_m::asm::dmb();
                write_volatile(d, if i == TX_N - 1 { WRAP } else { 0 });
            }
        }
        cortex_m::asm::dsb();
        self.rx.i = 0;
        self.tx.i = 0;
        let r = regs();
        r.RDSR.write(rx_desc(0) as u32);
        r.TDSR.write(tx_desc(0) as u32);
    }

    /// The MAC off, set for the link (Mb/s, duplex), rings reset, on again.
    pub fn start(&mut self, mbps: u32, full_duplex: bool) {
        let r = regs();
        r.ECR.write(r.ECR.read() & !e::ECR::ETHEREN::mask);
        let mut rcr = r.RCR.read() & !(e::RCR::RMII_10T::mask | e::RCR::DRT::mask);
        if mbps == 10 {
            rcr |= e::RCR::RMII_10T::mask;
        }
        if !full_duplex {
            rcr |= e::RCR::DRT::mask;
        }
        r.RCR.write(rcr);
        let tcr = r.TCR.read() & !e::TCR::FDEN::mask;
        r.TCR.write(tcr | if full_duplex { e::TCR::FDEN::mask } else { 0 });
        self.rings();
        // ETHEREN 1 -> 0 clears MRBR on this part (read over SWD 2026-10-26: 0x600 -> 0 at the
        // clear, the rest of the set-up kept), so a link that came back after a cable pull, or
        // a MAC restart, received only zero-length descriptors: written again on every start
        r.MRBR.write(((BUF as u32) >> 4) << 4);
        let ecr = r.ECR.read() & !e::ECR::SPEED::mask;
        r.ECR.write(ecr | e::ECR::DBSWP::mask | e::ECR::EN1588::mask | e::ECR::ETHEREN::mask);
        cortex_m::asm::dsb();
        r.RDAR.write(e::RDAR::RDAR::mask);
    }

    /// The MAC off (link down).
    pub fn stop(&mut self) {
        let r = regs();
        r.ECR.write(r.ECR.read() & !e::ECR::ETHEREN::mask);
    }

    /// Frames smoltcp may take in this pass.
    pub fn set_budget(&mut self, frames: u32) {
        self.budget = frames;
    }

    /// The MAC's MIB counters: frames received OK, CRC errors, dropped, frames sent OK.
    pub fn mib(&self) -> (u32, u32, u32, u32) {
        let r = regs();
        (
            r.IEEE_R_FRAME_OK.read(),
            r.IEEE_R_CRC.read(),
            r.IEEE_R_DROP.read(),
            r.IEEE_T_FRAME_OK.read(),
        )
    }

    /// One clause-22 MDIO frame; the data half of MMFR after it, or None on a 1 ms timeout.
    /// Waits on the core's cycle counter, reading EIR once every 4 us (the frame takes ~32 us
    /// at ~2 MHz), so the bus sees a few reads per transaction.
    fn mdio(&mut self, frame: u32) -> Option<u16> {
        let r = regs();
        r.EIR.write(e::EIR::MII::mask);
        r.MMFR.write(frame);
        spin_us(self.cycles_per_us, 28);
        let mut us = 28;
        loop {
            if r.EIR.read() & e::EIR::MII::mask != 0 {
                r.EIR.write(e::EIR::MII::mask);
                self.mdio_max_us = self.mdio_max_us.max(us);
                return Some(r.MMFR.read() as u16);
            }
            if us >= 1000 {
                return None;
            }
            spin_us(self.cycles_per_us, 4);
            us += 4;
        }
    }

    pub fn mdio_read(&mut self, phy: u8, reg: u8) -> Option<u16> {
        self.mdio((0b01 << 30) | (0b10 << 28) | ((phy as u32 & 31) << 23) | ((reg as u32 & 31) << 18) | (0b10 << 16))
    }

    pub fn mdio_write(&mut self, phy: u8, reg: u8, value: u16) -> Option<()> {
        self.mdio(
            (0b01 << 30) | (0b01 << 28) | ((phy as u32 & 31) << 23) | ((reg as u32 & 31) << 18) | (0b10 << 16) | value as u32,
        )
        .map(|_| ())
    }

    /// Whether the next transmit descriptor is the driver's.  When it is not (all [`TX_N`] are
    /// the MAC's) and TDAR reads 0, the DMA has stopped with frames still ready: TDAR is
    /// written again.  i.MX ENET erratum ERR006358 (Linux `FEC_QUIRK_ERR006358`, the same
    /// re-kick in `fec_enet_tx_queue`): TDAR can clear while a ready descriptor remains, and
    /// only a new 0 -> 1 write restarts the DMA (whether ENET_1G on the RT1170 has it is
    /// unverified: a guard, not a measured fix).  Here a full ring means no new write ever comes, and [`Device::receive`](smoltcp::phy::Device::receive) waits on a free
    /// transmit descriptor too, so the stall would stop the network both ways for good.
    /// Harmless when the DMA is running (it rescans).
    fn tx_free(&self) -> bool {
        if !self.tx_full() {
            return true;
        }
        let r = regs();
        if r.TDAR.read() & e::TDAR::TDAR::mask == 0 {
            r.TDAR.write(e::TDAR::TDAR::mask);
        }
        false
    }

    /// Every transmit descriptor is the MAC's (the next one to fill is still READY).
    pub fn tx_full(&self) -> bool {
        let d = tx_desc(self.tx.i);
        // the DMA clears READY
        desc_fresh(d);
        // SAFETY: word 0 of the current transmit descriptor
        unsafe { read_volatile(d) & TX_READY != 0 }
    }

    /// Whether the MAC is enabled.  The ENET clears ETHEREN itself on a DMA bus error
    /// (EIR.EBERR, as the i.MX reference manuals describe it; not checked on this part), and
    /// then moves no frame until it is started again.
    pub fn enabled(&self) -> bool {
        regs().ECR.read() & e::ECR::ETHEREN::mask != 0
    }
}

pub struct RxToken<'a> {
    len: usize,
    side: &'a mut Side,
}

pub struct TxToken<'a> {
    side: &'a mut Side,
}

impl smoltcp::phy::RxToken for RxToken<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        let i = self.side.i;
        // the bytes the MAC wrote, after the descriptor that said so was read (`receive`): their
        // lines may hold the frame this buffer carried last time
        super::lmem::invalidate(rx_buf(i) as usize, self.len);
        // SAFETY: the descriptor is ours (EMPTY clear) until it is handed back below; the MAC
        // wrote `len` (at most MAX_FL) bytes
        let frame = unsafe { core::slice::from_raw_parts(rx_buf(i), self.len) };
        let result = f(frame);
        rearm_rx(i);
        self.side.i = (i + 1) % RX_N;
        self.side.frames = self.side.frames.wrapping_add(1);
        result
    }
}

fn rearm_rx(i: usize) {
    let d = rx_desc(i);
    // SAFETY: the descriptor is the driver's until EMPTY is set
    unsafe {
        write_volatile(d.add(2), 0);
        cortex_m::asm::dmb();
        write_volatile(d, RX_EMPTY | if i == RX_N - 1 { WRAP } else { 0 });
    }
    cortex_m::asm::dsb();
    regs().RDAR.write(e::RDAR::RDAR::mask);
}

impl smoltcp::phy::TxToken for TxToken<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let len = len.min(MTU);
        let i = self.side.i;
        let d = tx_desc(i);
        // word 2 is the DMA's write-back of the frame this descriptor carried last time (the
        // READY test in `tx_free` invalidated these lines already; again here in case anything
        // came between)
        desc_fresh(d);
        // SAFETY: READY is clear: the descriptor and its buffer are the driver's
        let (result, err) = unsafe {
            // the error bit of the frame this descriptor carried last time
            let err = read_volatile(d.add(2)) & TX_ERR != 0;
            let buf = core::slice::from_raw_parts_mut(tx_buf(i), len);
            let result = f(buf);
            write_volatile(d.add(2), 0);
            cortex_m::asm::dmb();
            write_volatile(d, TX_READY | TX_LAST | TX_CRC | if i == TX_N - 1 { WRAP } else { 0 } | len as u32);
            (result, err)
        };
        cortex_m::asm::dsb();
        regs().TDAR.write(e::TDAR::TDAR::mask);
        self.side.i = (i + 1) % TX_N;
        self.side.frames = self.side.frames.wrapping_add(1);
        if err {
            self.side.errors = self.side.errors.wrapping_add(1);
        }
        result
    }
}

impl smoltcp::phy::Device for Enet {
    type RxToken<'a> = RxToken<'a>;
    type TxToken<'a> = TxToken<'a>;

    fn receive(&mut self, _: smoltcp::time::Instant) -> Option<(RxToken<'_>, TxToken<'_>)> {
        if self.budget == 0 || !self.tx_free() {
            return None;
        }
        // skip (and count) damaged frames: at most a ring's worth per call
        for _ in 0..RX_N {
            // the DMA writes EMPTY, the flags and the length back
            desc_fresh(rx_desc(self.rx.i));
            // SAFETY: word 0 of the current receive descriptor
            let w0 = unsafe { read_volatile(rx_desc(self.rx.i)) };
            if w0 & RX_EMPTY != 0 {
                return None;
            }
            if w0 & RX_LAST == 0 || w0 & RX_ERRORS != 0 {
                self.rx.errors = self.rx.errors.wrapping_add(1);
                rearm_rx(self.rx.i);
                self.rx.i = (self.rx.i + 1) % RX_N;
                continue;
            }
            self.budget -= 1;
            let len = ((w0 & 0xFFFF) as usize).min(BUF);
            return Some((RxToken { len, side: &mut self.rx }, TxToken { side: &mut self.tx }));
        }
        None
    }

    fn transmit(&mut self, _: smoltcp::time::Instant) -> Option<TxToken<'_>> {
        if !self.tx_free() {
            return None;
        }
        Some(TxToken { side: &mut self.tx })
    }

    fn capabilities(&self) -> smoltcp::phy::DeviceCapabilities {
        let mut caps = smoltcp::phy::DeviceCapabilities::default();
        caps.medium = smoltcp::phy::Medium::Ethernet;
        caps.max_transmission_unit = MTU;
        caps.max_burst_size = Some(1);
        caps
    }
}
