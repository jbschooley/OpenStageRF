// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rack's first stage (docs/FIRMWARE_UPDATE_PACKAGES.md §6): the boot ROM boots it from NOR
//! offset 0; it reads the boot records, picks a slot (`osrf_board_rt1176::slots::decide`),
//! checks that slot's image against its record (length, tag, SHA-256), records a trial's boot
//! before giving it, and jumps into the slot's image.  For slot B it first turns on the FlexSPI
//! AHB remap so slot A's addresses (where every main is linked) read slot B.
//!
//! It is never updated by a package (decided 2026-10-27): a fix goes in through the debug port
//! or the ROM's serial downloader.  So it is small and does as little as it can: no clocks, no
//! pads, no interrupts, no log.  It writes the NOR only to append a record (a trial's `ATTEMPT`,
//! a `BAD` mark), through the boot ROM's NOR API with its code in ITCM.  With nothing bootable
//! it enters the ROM's serial downloader.
//!
//! What it leaves for the main: the chip as the ROM left it except for the remap (on for slot
//! B), the data cache off (as found), the cycle counter running from this stage's start, and
//! two DWT comparator registers (unused by the main: no watchpoint is armed with them) holding
//! a hand-off: COMP1 = cycles this stage took, COMP2 = [`HANDOFF_MAGIC`] | slot | flags.
#![no_std]
#![no_main]

use core::ptr::{read_volatile, write_volatile};

use imxrt_rt::entry;
use osrf_board_rt1176::{
    image,
    romapi::{self, Nor, NorConfig},
    slots::{self, Boot, Desc, Record, State},
};
use sha2::{Digest, Sha256};

const FLEXSPI1: u32 = 0x400C_C000;
const MCR0: *mut u32 = FLEXSPI1 as *mut u32;
const HADDRSTART: *mut u32 = (FLEXSPI1 + 0x420) as *mut u32;
const HADDREND: *mut u32 = (FLEXSPI1 + 0x424) as *mut u32;
const HADDROFFSET: *mut u32 = (FLEXSPI1 + 0x428) as *mut u32;

const DWT_CYCCNT: *mut u32 = 0xE000_1004 as *mut u32;
const DWT_CTRL: *mut u32 = 0xE000_1000 as *mut u32;
const DWT_COMP1: *mut u32 = 0xE000_1030 as *mut u32;
const DWT_COMP2: *mut u32 = 0xE000_1040 as *mut u32;
const DEMCR: *mut u32 = 0xE000_EDFC as *mut u32;

/// COMP2's top half; low byte: slot, bit 8 trial, bit 9 untracked, bit 10 records written.
pub const HANDOFF_MAGIC: u32 = 0x05F5_0000;

fn ahb(offset: u32, len: usize) -> &'static [u8] {
    // SAFETY: the NOR's AHB window, read only; nothing here writes the NOR while a slice lives
    // (appends go through the ROM and are followed by `flush`)
    unsafe { core::slice::from_raw_parts((image::FLASH_BASE + offset) as *const u8, len) }
}

/// FlexSPI software reset: the AHB read buffers drop what they prefetched.
fn flush() {
    // SAFETY: FlexSPI1 MCR0; this code runs from ITCM
    unsafe {
        write_volatile(MCR0, read_volatile(MCR0) | 1);
        while read_volatile(MCR0) & 1 != 0 {}
    }
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
}

fn set_remap(r: Option<(u32, u32, u32)>) {
    let (s, e, o) = r.unwrap_or((0, 0, 0));
    // SAFETY: FlexSPI1's remap registers; nothing runs from the window being remapped
    unsafe {
        write_volatile(HADDRSTART, 0);
        write_volatile(HADDREND, e);
        write_volatile(HADDROFFSET, o);
        write_volatile(HADDRSTART, s);
    }
}

/// The slot's image has a valid tag at its length (and an IVT), within the slot.
fn tagged_len(s: u8) -> Option<u32> {
    let at = slots::slot_offset(s);
    let (_, len) = image::parse_tag(ahb(at + image::TAG_OFFSET as u32, image::TAG_BYTES))?;
    (len as usize >= image::HEADER_BYTES && len <= slots::SLOT_BYTES && ahb(at + image::IVT_OFFSET as u32, 1)[0] == 0xD1).then_some(len)
}

fn check(s: u8, d: &Desc) -> bool {
    if tagged_len(s) != Some(d.len) {
        return false;
    }
    let sha: [u8; 32] = Sha256::digest(ahb(slots::slot_offset(s), d.len as usize)).into();
    sha == d.sha
}

/// Appends records to the live sector (the ROM driver opened on first use).
struct Writer {
    nor: Option<Nor>,
    sector: usize,
    next: usize,
    wrote: bool,
}

impl Writer {
    fn append(&mut self, r: &Record) -> bool {
        if self.next >= slots::RECORDS_PER_SECTOR {
            return false;
        }
        if self.nor.is_none() {
            let mut fcb = NorConfig([0; 512]);
            fcb.0.copy_from_slice(ahb(image::FCB_OFFSET as u32, 512));
            let Ok(mut nor) = Nor::init(&fcb) else { return false };
            if nor.enable_writes().is_err() {
                return false;
            }
            self.nor = Some(nor);
        }
        let nor = self.nor.as_mut().unwrap();
        let at = slots::record_offset(self.sector, self.next);
        // the next record is used whatever happens: a torn one is skipped by the replay
        self.next += 1;
        self.wrote = true;
        let mut page = [0xFFFF_FFFFu32; 64];
        let rec = r.encode();
        let w0 = (at % 256) as usize / 4;
        for (i, c) in rec.chunks(4).enumerate() {
            page[w0 + i] = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        }
        if nor.program_page(at & !255, &page).is_err() {
            return false;
        }
        let mut back = [0u32; 16];
        if nor.read(at, &mut back).is_err() {
            return false;
        }
        back[..] == page[w0..w0 + 16]
    }
}

#[entry]
fn main() -> ! {
    // SAFETY: the debug block's trace enable and the cycle counter (left running for the main)
    unsafe {
        write_volatile(DEMCR, read_volatile(DEMCR) | 1 << 24);
        write_volatile(DWT_CYCCNT, 0);
        write_volatile(DWT_CTRL, read_volatile(DWT_CTRL) | 1);
    }
    // a remap left over from before a warm reset would show slot B where slot A is read
    set_remap(None);
    flush();
    // the caches on for the hash (the NOR read through the data cache; the default memory map,
    // MPU off, makes the AHB window cacheable), and back as found before the jump
    // SAFETY: this stage's core peripherals; nothing else runs
    let mut cp = unsafe { cortex_m::Peripherals::steal() };
    let (ic, dc) = (cortex_m::peripheral::SCB::icache_enabled(), cortex_m::peripheral::SCB::dcache_enabled());
    if !ic {
        cp.SCB.enable_icache();
    }
    if !dc {
        cp.SCB.enable_dcache(&mut cp.CPUID);
    }

    let st = State::read([
        ahb(slots::RECORDS, slots::SECTOR_BYTES as usize),
        ahb(slots::RECORDS + slots::SECTOR_BYTES, slots::SECTOR_BYTES as usize),
    ]);
    let mut w = Writer { nor: None, sector: st.sector, next: st.next, wrote: false };
    let boot = slots::decide(&st, check, |s| tagged_len(s).is_some(), |r| w.append(r));
    if w.wrote {
        flush();
    }
    let (slot, flags) = match boot {
        Boot::Slot { slot, trial } => (slot, if trial { 1 << 8 } else { 0 }),
        Boot::Untracked(slot) => (slot, 1 << 9),
        // SAFETY: we leave for the ROM; nothing of ours is needed
        Boot::Nothing => unsafe { romapi::run_bootloader(romapi::BOOTLOADER_SERIAL_DOWNLOADER) },
    };
    // the image's vector table: the IVT's entry, linked at slots::LINK_BASE, read from the slot
    let base = slots::slot_offset(slot);
    let word = |off: u32| u32::from_le_bytes(ahb(base + off, 4).try_into().unwrap());
    let vt = word(image::IVT_OFFSET as u32 + 4);
    let vt_off = vt.wrapping_sub(slots::LINK_BASE);
    let (sp, reset) = (word(vt_off), word(vt_off + 4));

    // nothing of slot A's addresses may linger in the caches; both left as the ROM left them
    if dc {
        cp.SCB.clean_invalidate_dcache(&mut cp.CPUID);
    } else {
        cp.SCB.disable_dcache(&mut cp.CPUID);
    }
    if ic {
        cp.SCB.invalidate_icache();
    } else {
        cp.SCB.disable_icache();
    }
    set_remap(slots::remap(slot));
    flush();
    let elapsed = unsafe { read_volatile(DWT_CYCCNT) };
    // SAFETY: the hand-off words (module comment); then into the image as the ROM would enter
    // it: VTOR at its vector table, MSP from it, its reset handler
    unsafe {
        write_volatile(DWT_COMP1, elapsed);
        write_volatile(DWT_COMP2, HANDOFF_MAGIC | flags | slot as u32 | if w.wrote { 1 << 10 } else { 0 });
        let scb = &*cortex_m::peripheral::SCB::PTR;
        scb.vtor.write(vt);
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        cortex_m::asm::bootstrap(sp as *const u32, reset as *const u32)
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // SAFETY: nothing to return to; the ROM's recovery path
    unsafe { romapi::run_bootloader(romapi::BOOTLOADER_SERIAL_DOWNLOADER) }
}

/// The FlexSPI configuration block the ROM reads at 0x3000_0400.
#[no_mangle]
#[link_section = ".fcb"]
pub static FLEXSPI_CONFIGURATION_BLOCK: imxrt_boot_gen::serial_flash::nor::ConfigurationBlock = osrf_board_rt1176::fcb::VISIONSOM_QSPI;
