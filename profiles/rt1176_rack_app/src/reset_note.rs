// SPDX-License-Identifier: AGPL-3.0-or-later
//! Why the last boot ended.  The watchdog's interrupt, `HardFault` and `DefaultHandler` reset
//! without a log line (the USB logger cannot run there), so each leaves a note in OCRAM that the
//! next boot prints, next to SRC SRSR (the chip's own reset-cause flags, cleared once read).
//!
//! The note is in `.uninit` (not cleared at boot), checked by a magic word and a sum; a power-on
//! reset leaves garbage that fails the check, and a reset with no note (a software reset, a
//! panic, which logs for itself) prints none.  The block is its own uncached MPU region
//! ([`mpu`]): a reset drops dirty cache lines, so a cached note would not reach the RAM.

use core::cell::UnsafeCell;
use core::mem::MaybeUninit;

use crate::ral;

const MAGIC: u32 = 0x4E54_5352; // "RSTN"
const WORDS: usize = 24;
/// The note sits 0x380 into a 1 KiB block: `.uninit` starts at OCRAM1's base, whose first
/// 0x300 bytes the boot ROM's NOR API overwrites (build.rs), and the linker may put this first.
const OFFSET: usize = 0x380 / 4;

/// What left the note.
pub const KIND_WATCHDOG: u32 = 1;
pub const KIND_HARDFAULT: u32 = 2;
pub const KIND_DEFAULT: u32 = 3;
/// The panic handler (a = the panic's line, b = its column).
pub const KIND_PANIC: u32 = 4;

const BLOCK_BYTES: usize = 1024;

#[repr(C, align(1024))]
struct Note(UnsafeCell<MaybeUninit<[u32; 256]>>);
const _: () = assert!(OFFSET + WORDS + 2 <= SDRAM_MARK);
// SAFETY: written by the handlers that end a boot, read and cleared by the next boot's main
unsafe impl Sync for Note {}

#[link_section = ".uninit.osrf_reset_note"]
static NOTE: Note = Note(UnsafeCell::new(MaybeUninit::uninit()));

/// MPU region [`crate::m4::mpu_region::RESET_NOTE`] over the block: normal memory, not cacheable, shareable, never executed (as
/// `flexio2::mpu_uncached`).  Before the data cache is turned on.
pub fn mpu(mpu: &mut cortex_m::peripheral::MPU) {
    const _: () = assert!(core::mem::size_of::<Note>() == BLOCK_BYTES);
    // SAFETY: the MPU off while the region is written, then on as it was; nothing else uses it
    unsafe {
        let ctrl = mpu.ctrl.read();
        mpu.ctrl.write(0);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        mpu.rnr.write(crate::m4::mpu_region::RESET_NOTE);
        mpu.rbar.write(NOTE.0.get() as u32);
        const SIZE: u32 = (BLOCK_BYTES.trailing_zeros() - 1) << 1;
        mpu.rasr.write((1 << 28) | (0b011 << 24) | (0b001 << 19) | (1 << 18) | SIZE | 1);
        mpu.ctrl.write(if ctrl & 1 != 0 { ctrl } else { 0b101 });
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
    }
}

fn word(i: usize) -> *mut u32 {
    // SAFETY: in bounds
    unsafe { NOTE.0.get().cast::<u32>().add(OFFSET + i) }
}

/// Leave the note: `kind`, two words of the handler's own (PC/LR, the IRQ number) and the
/// radio/ADC DMA and FlexIO state.  Register reads and volatile writes only (handler context).
pub fn leave(kind: u32, a: u32, b: u32) {
    // SAFETY: status reads of the eDMA, FlexIO2 and SCB fault registers
    let (dma, f, scb) = unsafe {
        (
            ral::dma::DMA::instance(),
            ral::flexio::FLEXIO2::instance(),
            &*cortex_m::peripheral::SCB::PTR,
        )
    };
    let tx = &dma.TCD[3];
    let rx = &dma.TCD[crate::flexio2::I2S_DMA_CH];
    let (fill_words, underruns, level, stops, primed) = crate::flexio2::note_state();
    let v: [u32; WORDS] = [
        kind,
        a,
        b,
        crate::time::now_us(),
        dma.CR.read(),
        dma.ES.read(),
        dma.ERQ.read(),
        dma.INT.read(),
        tx.TCD_SADDR.read(),
        ((tx.TCD_CITER_ELINKNO.read() as u32) << 16) | tx.TCD_CSR.read() as u32,
        tx.TCD_DLASTSGA.read(),
        rx.TCD_DADDR.read(),
        ((rx.TCD_CITER_ELINKNO.read() as u32) << 16) | rx.TCD_CSR.read() as u32,
        ral::read_reg!(ral::flexio, f, SHIFTSTAT),
        ral::read_reg!(ral::flexio, f, SHIFTERR),
        ral::read_reg!(ral::flexio, f, SHIFTSDEN),
        fill_words,
        underruns,
        level,
        stops | ((primed as u32) << 31),
        scb.cfsr.read(),
        scb.hfsr.read(),
        scb.bfar.read(),
        crate::flexio2::isr_calls(),
    ];
    let mut sum = MAGIC;
    for (i, x) in v.iter().enumerate() {
        // SAFETY: in bounds; nothing else writes the note
        unsafe { core::ptr::write_volatile(word(i + 1), *x) };
        sum = sum.rotate_left(5) ^ x;
    }
    unsafe {
        core::ptr::write_volatile(word(WORDS + 1), sum);
        core::ptr::write_volatile(word(0), MAGIC);
    }
    cortex_m::asm::dsb();
}

/// SRC SRSR's flags, cleared (write 1 to clear) so the next boot sees only its own cause.
fn take_srsr() -> u32 {
    if let Some(v) = SRSR.get() {
        return v;
    }
    // SAFETY: SRC's reset status register, read then cleared by writing its bits back
    unsafe {
        let src = &*ral::src::SRC;
        let v = src.SRSR.read();
        src.SRSR.write(v);
        SRSR.set(v);
        v
    }
}

/// This boot's SRSR once [`early`] read it.
struct Once(core::cell::Cell<Option<u32>>);
// SAFETY: written once by main before anything else reads it, thread mode only
unsafe impl Sync for Once {}
impl Once {
    fn get(&self) -> Option<u32> {
        self.0.get()
    }
    fn set(&self, v: u32) {
        self.0.set(Some(v))
    }
}
static SRSR: Once = Once(core::cell::Cell::new(None));

/// SRSR bits of a reset that ended a boot by a fault rather than by power or by a request:
/// M7 lockup (2), WDOG1 (5), WDOG2 (6), WDOG3 (8), WDOG4 (9).  (A panic resets by a request,
/// bit 1, and leaves a [`KIND_PANIC`] note instead.)
const FAULT_BITS: u32 = (1 << 2) | (1 << 5) | (1 << 6) | (1 << 8) | (1 << 9);

/// Early in main, before the logger: this boot's SRSR (read and cleared; [`report`] logs it)
/// and whether to come back fast: the last boot was streaming ([`mark_streaming`]) and ended
/// by a fault (a watchdog or lockup in SRSR, or a fault, watchdog or panic handler's note), not
/// by a power-on reset (bit 0).  A software reset by request alone (the updater, the serial
/// downloader's way back) is not a fault; a boot that faults before it streams is not either,
/// so a boot loop keeps the USB wait (the updater's window) on every boot.
pub fn early() -> (u32, bool) {
    let srsr = take_srsr();
    let streamed = streaming_marked();
    set_streaming(false);
    if srsr & 1 != 0 || !streamed {
        return (srsr, false);
    }
    let kind = match read_note() {
        Some(v) => v[0],
        None => 0,
    };
    (srsr, srsr & FAULT_BITS != 0 || (KIND_WATCHDOG..=KIND_PANIC).contains(&kind))
}

/// The stream started this boot ([`early`] reads it at the next boot): two words at the end
/// of the block.
const STREAM_MARK: usize = SDRAM_MARK + 2;
const STREAM_MAGIC: u32 = 0x5354_524D; // "STRM"
const _: () = assert!(STREAM_MARK + 2 <= 256);

pub fn mark_streaming() {
    set_streaming(true);
}

fn set_streaming(on: bool) {
    let (a, b) = if on { (STREAM_MAGIC, !STREAM_MAGIC) } else { (0, 0) };
    // SAFETY: in the block; only this module writes these two words
    unsafe {
        let p = NOTE.0.get().cast::<u32>();
        core::ptr::write_volatile(p.add(STREAM_MARK), a);
        core::ptr::write_volatile(p.add(STREAM_MARK + 1), b);
    }
    cortex_m::asm::dsb();
}

fn streaming_marked() -> bool {
    // SAFETY: in the block, read-only
    let (a, b) = unsafe {
        let p = NOTE.0.get().cast::<u32>();
        (core::ptr::read_volatile(p.add(STREAM_MARK)), core::ptr::read_volatile(p.add(STREAM_MARK + 1)))
    };
    a == STREAM_MAGIC && b == !STREAM_MAGIC
}

/// The note's words if its magic and sum hold.
fn read_note() -> Option<[u32; WORDS]> {
    let mut v = [0u32; WORDS];
    let mut sum = MAGIC;
    for (i, x) in v.iter_mut().enumerate() {
        // SAFETY: in bounds
        *x = unsafe { core::ptr::read_volatile(word(i + 1)) };
        sum = sum.rotate_left(5) ^ *x;
    }
    let ok = unsafe { core::ptr::read_volatile(word(0)) } == MAGIC
        && unsafe { core::ptr::read_volatile(word(WORDS + 1)) } == sum;
    ok.then_some(v)
}

/// What the M4 found of the two ADCs (`control.adc1` / `adc2`), kept for the next boot: a boot
/// after a fault starts the stream before the M4 reports, and takes the default routes from
/// this.  Two words after the note (packed, and its complement with a magic).
const ADC_WORDS: usize = OFFSET + WORDS + 2;
const ADC_MAGIC: u32 = 0x4144_4353; // "ADCS"
const _: () = assert!(ADC_WORDS + 2 <= SDRAM_MARK);

pub fn remember_adcs(adc1: u32, adc2: u32) {
    let v = (adc1 & 0xFFFF) | (adc2 << 16);
    // SAFETY: in the block, only this module writes these two words
    unsafe {
        let p = NOTE.0.get().cast::<u32>();
        core::ptr::write_volatile(p.add(ADC_WORDS), v);
        core::ptr::write_volatile(p.add(ADC_WORDS + 1), !v ^ ADC_MAGIC);
    }
    cortex_m::asm::dsb();
}

/// [`remember_adcs`]'s two states, if the words hold.
pub fn remembered_adcs() -> Option<(u32, u32)> {
    // SAFETY: in the block, read-only
    let (v, c) = unsafe {
        let p = NOTE.0.get().cast::<u32>();
        (core::ptr::read_volatile(p.add(ADC_WORDS)), core::ptr::read_volatile(p.add(ADC_WORDS + 1)))
    };
    (c == !v ^ ADC_MAGIC).then_some((v & 0xFFFF, v >> 16))
}

/// A package's parts attempts this power-up (`crate::pkg`), beside its NOR journal's count:
/// should the journal's records not be written (a NOR fault), the attempts still run out instead
/// of every boot trying again and resetting with the radio off (review 2026-10-27).  Two words
/// above the boot ROM's 0x300 bytes and below the note.
const PARTS_MARK: usize = 0x300 / 4;
const _: () = assert!(PARTS_MARK + 2 <= OFFSET);

/// The attempts marked for the package `tag` (0 if none or another package's).
pub fn parts_attempts(tag: u32) -> u32 {
    // SAFETY: in the block, read-only
    let (n, c) = unsafe {
        let p = NOTE.0.get().cast::<u32>();
        (core::ptr::read_volatile(p.add(PARTS_MARK)), core::ptr::read_volatile(p.add(PARTS_MARK + 1)))
    };
    if c == !(n ^ tag) { n } else { 0 }
}

/// Mark `n` attempts for the package `tag`.
pub fn set_parts_attempts(tag: u32, n: u32) {
    // SAFETY: in the block; only crate::pkg writes these two words
    unsafe {
        let p = NOTE.0.get().cast::<u32>();
        core::ptr::write_volatile(p.add(PARTS_MARK), n);
        core::ptr::write_volatile(p.add(PARTS_MARK + 1), !(n ^ tag));
    }
    cortex_m::asm::dsb();
}

/// The SDRAM bring-up's attempt marker (`crate::sdram`): two words after the note, in the same
/// uncached block, so it survives the same resets the note does.
const SDRAM_MARK: usize = 252;
const SDRAM_MAGIC: u32 = 0x5344_5241; // "SDRA"

/// Whether an SDRAM attempt was marked and never cleared (both words agree).
pub fn sdram_attempt_marked() -> bool {
    // SAFETY: in the block (SDRAM_MARK + 1 < 256), read-only
    let (a, b) = unsafe {
        let p = NOTE.0.get().cast::<u32>();
        (core::ptr::read_volatile(p.add(SDRAM_MARK)), core::ptr::read_volatile(p.add(SDRAM_MARK + 1)))
    };
    a == SDRAM_MAGIC && b == !SDRAM_MAGIC
}

/// Set (before the SDRAM bring-up starts) or clear (once its test has finished) the marker.
pub fn set_sdram_attempt(on: bool) {
    let (a, b) = if on { (SDRAM_MAGIC, !SDRAM_MAGIC) } else { (0, 0) };
    // SAFETY: in the block; only crate::sdram writes these two words
    unsafe {
        let p = NOTE.0.get().cast::<u32>();
        core::ptr::write_volatile(p.add(SDRAM_MARK), a);
        core::ptr::write_volatile(p.add(SDRAM_MARK + 1), b);
    }
    cortex_m::asm::dsb();
}

/// Log the last boot's end (main, once the logger runs) and clear the note.  Returns the SRC
/// SRSR it read (and cleared).
pub fn report() -> u32 {
    let srsr = take_srsr();
    defmt::info!(
        "last reset: SRC SRSR {=u32:#010x} (bit0 POR, 1 M7 request, 2 M7 lockup, 5 WDOG1, 8 WDOG3, 11 M4 request, 12 M4 lockup)",
        srsr
    );
    let note = read_note();
    unsafe { core::ptr::write_volatile(word(0), 0) };
    // kind 0: this boot got here; a later handler overwrites it, so a kind 0 next boot means
    // no handler ran before the reset
    leave(0, srsr, 0);
    let Some(v) = note else {
        defmt::info!("last reset: no handler note");
        return srsr;
    };
    if v[0] == 0 {
        // the previous boot's own kind-0 note: it reached main and no handler ran before its reset
        defmt::info!("last reset: no fault or watchdog handler ran (that boot's SRSR {=u32:#010x})", v[1]);
        return srsr;
    }
    defmt::error!(
        "last reset note: kind {=u32} (0 none ran: boot reached main, a = its SRSR; 1 watchdog IRQ, 2 HardFault, 3 DefaultHandler, 4 panic: a line, b column) a (PC) {=u32:#010x} b (LR) {=u32:#010x} at {=u32} us",
        v[0], v[1], v[2], v[3]
    );
    defmt::error!(
        "last reset note: DMA CR {=u32:#010x} ES {=u32:#010x} ERQ {=u32:#010x} INT {=u32:#010x}; TX SADDR {=u32:#010x} CITER|CSR {=u32:#010x} DLASTSGA {=u32:#010x}; ADC DADDR {=u32:#010x} CITER|CSR {=u32:#010x}",
        v[4], v[5], v[6], v[7], v[8], v[9], v[10], v[11], v[12]
    );
    defmt::error!(
        "last reset note: FlexIO SHIFTSTAT {=u32:#x} SHIFTERR {=u32:#x} SHIFTSDEN {=u32:#x}; port words {=u32} underruns {=u32} level {=u32} stops|primed {=u32:#010x} isr {=u32}; CFSR {=u32:#010x} HFSR {=u32:#010x} BFAR {=u32:#010x}",
        v[13], v[14], v[15], v[16], v[17], v[18], v[19], v[23], v[20], v[21], v[22]
    );
    srsr
}
