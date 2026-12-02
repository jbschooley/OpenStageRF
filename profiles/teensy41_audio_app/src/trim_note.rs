// SPDX-License-Identifier: AGPL-3.0-or-later
//! The DAC trim's clocks' difference kept across a reset (the watchdog, a panic, a fault), so a
//! pack that reset is heard ~1.5 s sooner (`DacTrim::restore_offset`; host simulation
//! `pack_runtime_restored_clock_fit`: 4.0 s -> 2.5 s to the output on).
//!
//! The note is in `.uninit` (OCRAM, not cleared at boot), checked by a magic word and a sum; a
//! power-on leaves garbage that fails the check, and a cold start learns as before.  OCRAM is
//! cached here and a reset drops dirty lines, so each write is cleaned to the RAM.  As the rack's
//! reset note (`rt1176_rack_app/src/reset_note.rs`), it sits 0x380 into a 1 KiB block, clear of
//! the start of `.uninit`, which the boot ROM's NOR API may use.  The note does not say which
//! rack it was learned against: a different rack under the same key starts from a difference
//! wrong by both crystals': more than `FIT_WRONG_PPM` (20 ppm) off, the trim replaces it at its
//! first fast fit; less, the full fit smooths it in while the air-to-take loop holds the setpoint
//! (the simulation's 30 ppm-wrong runs: no later heard than a cold start, and as clean after).

use core::cell::UnsafeCell;
use core::mem::MaybeUninit;

const MAGIC: u32 = 0x5452_4D31; // "TRM1"
const WORDS: usize = 3;
const OFFSET: usize = 0x380 / 4;
const BLOCK_BYTES: usize = 1024;

#[repr(C, align(1024))]
struct Note(UnsafeCell<MaybeUninit<[u32; 256]>>);
const _: () = assert!(core::mem::size_of::<Note>() == BLOCK_BYTES && OFFSET + WORDS <= 256);
// SAFETY: one user, the DAC trim task (the thread executor)
unsafe impl Sync for Note {}

#[link_section = ".uninit.osrf_trim_note"]
static NOTE: Note = Note(UnsafeCell::new(MaybeUninit::uninit()));

fn word(i: usize) -> *mut u32 {
    // SAFETY: in bounds (the assert above)
    unsafe { NOTE.0.get().cast::<u32>().add(OFFSET + i) }
}

fn sum(ppm_bits: u32) -> u32 {
    (MAGIC ^ ppm_bits).rotate_left(7).wrapping_add(0x9E37_79B9)
}

/// The difference the boot before kept, if a reset (not a power cycle) left one.
pub fn kept() -> Option<f32> {
    // SAFETY: plain words, any bytes are valid
    let (m, p, s) = unsafe { (word(0).read_volatile(), word(1).read_volatile(), word(2).read_volatile()) };
    let ppm = f32::from_bits(p);
    if option_env!("OSRF_TRIM_NOTE_TRACE").is_some() {
        defmt::info!("trim note at boot: {=u32:#010x} {=u32:#010x} {=u32:#010x} (want {=u32:#010x})", m, p, s, sum(p));
    }
    (m == MAGIC && s == sum(p) && ppm.is_finite() && ppm.abs() <= 100.0).then_some(ppm)
}

/// Keep `ppm` for the boot after a reset.
pub fn keep(ppm: f32) {
    let p = ppm.to_bits();
    // SAFETY: the note's words (one user); then its cache line cleaned to the RAM (a data cache
    // maintenance write by address: no state of its own)
    unsafe {
        word(0).write_volatile(MAGIC);
        word(1).write_volatile(p);
        word(2).write_volatile(sum(p));
        let mut cp = cortex_m::Peripherals::steal();
        cp.SCB.clean_dcache_by_address(word(0) as usize, WORDS * 4);
    }
    if option_env!("OSRF_TRIM_NOTE_TRACE").is_some() {
        // SAFETY: as above
        let back = unsafe { (word(0).read_volatile(), word(1).read_volatile(), word(2).read_volatile()) };
        defmt::info!("trim note kept {} ppm at {=u32:#010x}: {=u32:#010x} {=u32:#010x} {=u32:#010x}", ppm, word(0) as u32, back.0, back.1, back.2);
    }
}
