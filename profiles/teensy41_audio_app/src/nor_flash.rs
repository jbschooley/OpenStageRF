// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared interrupt-friendly Teensy boot NOR commands, extracted unchanged from walk_flash.
//! Callers run in the thread executor; concurrent journal tasks hold FLASH_LOCK across
//! commands and BUSY waits (the non-gig pack has only one flash task).
//! All code/rodata run from RAM; only LUT/size register writes briefly mask interrupts.
use crate::ral;
use embassy_time::{Instant, Timer};
pub(crate) static FLASH_LOCK: embassy_sync::mutex::Mutex<embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex, ()> = embassy_sync::mutex::Mutex::new(());

/// [`FLASH_LOCK`], and on the RT1176 rack whose M4 reads data in place from the NOR
/// (`osrf_m4_nor`) the cross-core gate as well (`osrf_rt1176_ipc::NorGate`): no M4 read of the
/// NOR while this is held, nor one still going when it is taken.
#[cfg(osrf_m4_nor)]
pub(crate) async fn lock() -> Lock {
    let g = FLASH_LOCK.lock().await;
    #[cfg(osrf_m4_nor)]
    {
        let gate = &osrf_rt1176_ipc::shared().nor;
        let t0 = Instant::now();
        // the M4 copies one piece of a file (a socket's room, a few KB) per read
        while !gate.m7_take() {
            if t0.elapsed().as_millis() >= M4_READ_WAIT_MS {
                defmt::warn!("flash: the M4 still reads the NOR after {=u64} ms; going ahead", M4_READ_WAIT_MS);
                break;
            }
            Timer::after_micros(50).await;
        }
    }
    Lock { _g: g }
}

/// [`FLASH_LOCK`] alone where no other core reads the NOR (the Teensy builds).
#[cfg(not(osrf_m4_nor))]
pub(crate) fn lock() -> impl core::future::Future<Output = Guard> {
    FLASH_LOCK.lock()
}

type Guard = embassy_sync::mutex::MutexGuard<'static, embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex, ()>;

/// The longest [`lock`] waits for an M4 read to end (one is ~0.1 ms; longer, the M4 is stuck).
#[cfg(osrf_m4_nor)]
const M4_READ_WAIT_MS: u64 = 20;

/// [`lock`]'s hold (forgotten: held for good).
#[cfg(osrf_m4_nor)]
pub(crate) struct Lock {
    _g: Guard,
}

#[cfg(osrf_m4_nor)]
impl Drop for Lock {
    fn drop(&mut self) {
        osrf_rt1176_ipc::shared().nor.m7_release();
    }
}

/// The gate of [`lock`] taken for good, without the task lock, where nothing else runs (the
/// update's write, interrupts masked; the chip resets after it, or the NOR holds no image).
/// Waits at most [`M4_READ_WAIT_MS`] on `now_us`.
#[cfg(osrf_m4_nor)]
pub(crate) fn gate_for_good(now_us: fn() -> u32) {
    let gate = &osrf_rt1176_ipc::shared().nor;
    let t0 = now_us();
    while !gate.m7_take() && now_us().wrapping_sub(t0) < (M4_READ_WAIT_MS * 1000) as u32 {}
}
// --- the driver (rack-load bench, rackload/flash.rs) --------------------------------------------

const OP_CMD_SDR: u16 = 0x01;
const OP_RADDR_SDR: u16 = 0x02;
const OP_WRITE_SDR: u16 = 0x08;
const OP_READ_SDR: u16 = 0x09;
const OP_DUMMY_SDR: u16 = 0x0C;
const fn instr(op: u16, operand: u8) -> u16 {
    op << 10 | operand as u16
}
const SEQ_RDSR1: u32 = 13;
const SEQ_WREN: u32 = 14;
const SEQ_DYN: u32 = 15;
const LUT_KEY: u32 = 0x5AF0_5AF0;
const SR1_BUSY: u8 = 1;
const SR1_WEL: u8 = 2;
const SEQ_RDSR1_INSTRS: [u16; 8] = [instr(OP_CMD_SDR, 0x05), instr(OP_READ_SDR, 1), 0, 0, 0, 0, 0, 0];
const SEQ_WREN_INSTRS: [u16; 8] = [instr(OP_CMD_SDR, 0x06), 0, 0, 0, 0, 0, 0, 0];
const SEQ_ERASE_INSTRS: [u16; 8] = [instr(OP_CMD_SDR, 0x20), instr(OP_RADDR_SDR, 24), 0, 0, 0, 0, 0, 0];
const SEQ_PROGRAM_INSTRS: [u16; 8] = [instr(OP_CMD_SDR, 0x02), instr(OP_RADDR_SDR, 24), instr(OP_WRITE_SDR, 0x80), 0, 0, 0, 0, 0];
const SEQ_READ_INSTRS: [u16; 8] = [instr(OP_CMD_SDR, 0x0B), instr(OP_RADDR_SDR, 24), instr(OP_DUMMY_SDR, 8), instr(OP_READ_SDR, 0x80), 0, 0, 0, 0];

#[derive(Debug, Clone, Copy, defmt::Format)]
pub(super) enum FErr {
    NotIdle,
    Timeout,
    Command,
    NoWel,
    Busy,
    Verify,
}

fn f() -> &'static ral::flexspi::RegisterBlock {
    // SAFETY: FlexSPI1; after the boot copy nothing else uses it (all code runs from RAM), and
    // only this module's one task issues commands
    unsafe { &*ral::flexspi::FLEXSPI1 }
}

/// INTR bit 10: AHBBUSTIMEOUT on the 1060s, AHBBUSERROR on the 1170 (the RT1176 rack shares
/// this file).
const INTR_AHB_BUS: u32 = 1 << 10;

fn intr_clear_mask() -> u32 {
    use ral::flexspi::INTR::*;
    IPCMDDONE::mask | IPCMDGE::mask | AHBCMDGE::mask | IPCMDERR::mask | AHBCMDERR::mask | SEQTIMEOUT::mask | INTR_AHB_BUS
}

/// The cost of the synchronous flash calls (cycles, interrupts that preempted them included):
/// their sum and the longest since the last save line.
pub(super) struct Cost {
    pub(super) sum: u32,
    pub(super) max: u32,
}
pub(super) static mut COST: Cost = Cost { sum: 0, max: 0 };

pub(super) fn timed<R>(body: impl FnOnce() -> R) -> R {
    let t0 = cortex_m::peripheral::DWT::cycle_count();
    let r = body();
    let dt = cortex_m::peripheral::DWT::cycle_count().wrapping_sub(t0);
    // SAFETY: COST is touched by this module's task only (one task, the thread executor)
    unsafe {
        let c = &mut *core::ptr::addr_of_mut!(COST);
        c.sum = c.sum.wrapping_add(dt);
        c.max = c.max.max(dt);
    }
    r
}

/// Interrupts masked for a few register writes (the LUT, the flash size).
fn masked<R>(body: impl FnOnce() -> R) -> R {
    cortex_m::interrupt::free(|_| body())
}

fn lut_program(seq: u32, instrs: &[u16; 8]) {
    let r = f();
    masked(|| {
        ral::write_reg!(ral::flexspi, r, LUTKEY, LUT_KEY);
        ral::write_reg!(ral::flexspi, r, LUTCR, UNLOCK: 1, LOCK: 0);
        for i in 0..4 {
            ral::write_reg!(ral::flexspi, r, LUT[(seq * 4) as usize + i], instrs[2 * i] as u32 | (instrs[2 * i + 1] as u32) << 16);
        }
    });
}

fn wait_flag(mask: u32) -> Result<(), FErr> {
    let r = f();
    for _ in 0..4_000_000 {
        let intr = ral::read_reg!(ral::flexspi, r, INTR);
        if intr & mask != 0 {
            return Ok(());
        }
        if intr & ral::flexspi::INTR::IPCMDERR::mask != 0 {
            ral::write_reg!(ral::flexspi, r, INTR, IPCMDERR: 1);
            return Err(FErr::Command);
        }
    }
    Err(FErr::Timeout)
}

/// nor_storage's `Nor::ip_command` with interrupts on (see the module doc).
fn ip_command(seq: u32, addr: u32, tx: &[u8], rx: &mut [u8]) -> Result<(), FErr> {
    let r = f();
    let idle = ral::flexspi::STS0::ARBIDLE::mask | ral::flexspi::STS0::SEQIDLE::mask;
    let mut ok = false;
    for _ in 0..4_000_000 {
        if ral::read_reg!(ral::flexspi, r, STS0) & idle == idle {
            ok = true;
            break;
        }
    }
    if !ok {
        return Err(FErr::NotIdle);
    }
    ral::write_reg!(ral::flexspi, r, INTR, intr_clear_mask());
    ral::write_reg!(ral::flexspi, r, IPRXFCR, CLRIPRXF: 1, RXWMRK: 0);
    ral::write_reg!(ral::flexspi, r, IPTXFCR, CLRIPTXF: 1, TXWMRK: 0);
    ral::write_reg!(ral::flexspi, r, INTR, IPRXWA: 1);
    let size = tx.len().max(rx.len()) as u32;
    ral::write_reg!(ral::flexspi, r, IPCR0, SFAR: addr);
    ral::write_reg!(ral::flexspi, r, IPCR1, IDATSZ: size, ISEQID: seq, ISEQNUM: 0, IPAREN: 0);
    ral::write_reg!(ral::flexspi, r, IPCMD, TRG: 1);
    let mut sent = 0;
    while sent < tx.len() {
        wait_flag(ral::flexspi::INTR::IPTXWE::mask)?;
        let mut words = [0u32; 2];
        for (i, b) in tx[sent..].iter().take(8).enumerate() {
            words[i / 4] |= (*b as u32) << (8 * (i % 4));
        }
        ral::write_reg!(ral::flexspi, r, TFDR[0], words[0]);
        ral::write_reg!(ral::flexspi, r, TFDR[1], words[1]);
        ral::write_reg!(ral::flexspi, r, INTR, IPTXWE: 1);
        sent += 8;
    }
    let mut got = 0;
    while rx.len() - got >= 8 {
        wait_flag(ral::flexspi::INTR::IPRXWA::mask)?;
        let words = [ral::read_reg!(ral::flexspi, r, RFDR[0]), ral::read_reg!(ral::flexspi, r, RFDR[1])];
        for (i, b) in rx[got..got + 8].iter_mut().enumerate() {
            *b = (words[i / 4] >> (8 * (i % 4))) as u8;
        }
        ral::write_reg!(ral::flexspi, r, INTR, IPRXWA: 1);
        got += 8;
    }
    wait_flag(ral::flexspi::INTR::IPCMDDONE::mask)?;
    if got < rx.len() {
        let words = [ral::read_reg!(ral::flexspi, r, RFDR[0]), ral::read_reg!(ral::flexspi, r, RFDR[1])];
        for (i, b) in rx[got..].iter_mut().enumerate() {
            *b = (words[i / 4] >> (8 * (i % 4))) as u8;
        }
        ral::write_reg!(ral::flexspi, r, INTR, IPRXWA: 1);
    }
    let intr = ral::read_reg!(ral::flexspi, r, INTR);
    ral::write_reg!(ral::flexspi, r, INTR, IPCMDDONE: 1);
    ral::write_reg!(ral::flexspi, r, IPRXFCR, CLRIPRXF: 1, RXWMRK: 0);
    if intr & ral::flexspi::INTR::IPCMDERR::mask != 0 {
        ral::write_reg!(ral::flexspi, r, INTR, IPCMDERR: 1);
        return Err(FErr::Command);
    }
    Ok(())
}

pub(super) fn software_reset() {
    let r = f();
    ral::modify_reg!(ral::flexspi, r, MCR0, SWRESET: 1);
    while ral::read_reg!(ral::flexspi, r, MCR0, SWRESET == 1) {}
}

fn status1() -> Result<u8, FErr> {
    let mut s = [0u8; 1];
    timed(|| ip_command(SEQ_RDSR1, 0, &[], &mut s))?;
    Ok(s[0])
}

fn write_enable() -> Result<(), FErr> {
    timed(|| ip_command(SEQ_WREN, 0, &[], &mut []))?;
    if status1()? & SR1_WEL == 0 {
        return Err(FErr::NoWel);
    }
    Ok(())
}

/// BUSY polled every `every_us`, everything else running between; the busy time in us.
pub(super) async fn wait_ready(every_us: u64, budget_us: u64) -> Result<u32, FErr> {
    let t0 = Instant::now();
    loop {
        if status1()? & SR1_BUSY == 0 {
            return Ok(t0.elapsed().as_micros() as u32);
        }
        if t0.elapsed().as_micros() > budget_us {
            return Err(FErr::Busy);
        }
        Timer::after_micros(every_us).await;
    }
}

pub(super) async fn erase_sector(addr: u32) -> Result<u32, FErr> {
    lut_program(SEQ_DYN, &SEQ_ERASE_INSTRS);
    write_enable()?;
    timed(|| ip_command(SEQ_DYN, addr, &[], &mut []))?;
    let t = wait_ready(1000, 2_000_000).await?;
    timed(software_reset);
    Ok(t)
}

pub(super) async fn program_page(addr: u32, data: &[u8]) -> Result<u32, FErr> {
    lut_program(SEQ_DYN, &SEQ_PROGRAM_INSTRS);
    write_enable()?;
    timed(|| ip_command(SEQ_DYN, addr, data, &mut []))?;
    let t = wait_ready(200, 100_000).await?;
    timed(software_reset);
    Ok(t)
}

#[inline(never)]
#[link_section = ".osrf_cold.flash_read"]
pub(super) fn read(addr: u32, buf: &mut [u8]) -> Result<(), FErr> {
    lut_program(SEQ_DYN, &SEQ_READ_INSTRS);
    timed(|| ip_command(SEQ_DYN, addr, &[], buf))
}

/// FLSHA1CR0[FLSHSZ]: the bsp's FCB says 2 MB (the Teensy 4.0's chip), so IP commands above it
/// would go to the next chip select; widened to the 8 MB part (nor_storage, the rack-load bench).
pub(super) fn widen_to_8mb() {
    let r = f();
    if ral::read_reg!(ral::flexspi, r, FLSHA1CR0, FLSHSZ) < 8192 {
        masked(|| {
            ral::modify_reg!(ral::flexspi, r, MCR0, MDIS: 1);
            ral::modify_reg!(ral::flexspi, r, FLSHA1CR0, FLSHSZ: 8192);
            ral::modify_reg!(ral::flexspi, r, MCR0, MDIS: 0);
        });
        software_reset();
    }
    lut_program(SEQ_RDSR1, &SEQ_RDSR1_INSTRS);
    lut_program(SEQ_WREN, &SEQ_WREN_INSTRS);
}
