// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Teensy gig pack (`OSRF_PACK_GIG=1` at build): a temporary image for the Teensy pack
//! until it has a screen.
//!
//! **A private bench/gig-only exception, decided by Jacob 2026-10-18: never for a product
//! build.**  The scan itself (the last channel, then channel-plan group 1, both radios together)
//! is the pack's frequency-follow tuner with the gig's waits and raster
//! (`osrf_audio::follow::gig`, host tested there); the mix is stable mix id 1
//! (`osrf_app_audio_link::pack_audio_with`).  This module is the board's side of it:
//!
//! * [`boot`]: the flash record read before the radio task starts: the tuner resumes from it
//!   (`osrf_app_audio_link::GIG_RESUME`) and both radios start on its last channel;
//! * [`task`] (thread executor, the lowest priority): one short quiet beep at the first verified
//!   beacon after power-on (`sai_out::beep`), and the record written when what the tuner learned
//!   changes (`osrf_app_audio_link::GIG_MEMORY`, looked at every 5 s).
//!
//! The watchdog this image armed first (2026-10-18) is every pack's since 2026-10-26
//! (`pack_watchdog.rs`), fed on the audio pipeline's progress.
//!
//! The record: [`SECTORS`] 4 KB sectors at [`REGION`] of the boot NOR (free: see
//! `walk_flash.rs` for the map; just above the walk trace's region), [`SLOT`]-byte slots, each an
//! `osrf_audio::follow::gig::Record` (magic, sequence number, CRC).  A write takes the next slot
//! after the newest; the first slot of a sector erases that sector first, so the other sector
//! still holds the newest record should the power go mid-write.  A reflash wipes it (HalfKay
//! erases all but PJRC's area): a new image starts on its configured channel.

use super::walk_flash::{self, FLASH_LOCK};
use core::sync::atomic::Ordering::Relaxed;
use embassy_time::Timer;
use osrf_audio::follow::gig::{self, Record, RECORD_BYTES};
use osrf_audio::follow::Memory;

const _: () = assert!(gig::ON, "osrf_gig without OSRF_PACK_GIG=1 seen by the libraries");

const SECTOR: u32 = 4096;
pub const SECTORS: u32 = 2;
pub const REGION: u32 = 0x0079_0000;
pub const SLOT: u32 = 64;
const SLOTS_PER_SECTOR: u32 = SECTOR / SLOT;
const SLOTS: u32 = SECTORS * SLOTS_PER_SECTOR;
const _: () = assert!(REGION % SECTOR == 0 && REGION >= walk_flash::END && REGION + SECTORS * SECTOR <= 0x007C_0000);
const _: () = assert!(RECORD_BYTES as u32 <= SLOT && RECORD_BYTES % 8 == 0 && 256 % SLOT == 0);

fn slot_addr(i: u32) -> u32 {
    REGION + i * SLOT
}

/// What flash holds now (the newest record) and its slot.
struct Stored {
    slot: Option<u32>,
    seq: u32,
    memory: Option<Memory>,
}
static mut STORED: Stored = Stored { slot: None, seq: 0, memory: None };

/// At boot, before the radio task: the newest record; the tuner's memory from it when it is for
/// `config_khz` (`gig::boot_memory`).  Returns the channel both radios start on.
pub async fn boot(config_khz: u32) -> u32 {
    let _g = FLASH_LOCK.lock().await;
    walk_flash::widen_to_8mb();
    let mut newest: Option<(u32, Record)> = None;
    let mut bad = 0u32;
    for i in 0..SLOTS {
        let mut b = [0u8; RECORD_BYTES];
        match walk_flash::read(slot_addr(i), &mut b) {
            Ok(()) => {
                if let Some(r) = Record::decode(&b) {
                    if newest.is_none_or(|(_, n)| r.seq > n.seq) {
                        newest = Some((i, r));
                    }
                }
            }
            Err(_) => bad += 1,
        }
    }
    let m = gig::boot_memory(config_khz, newest.as_ref().map(|(_, r)| r));
    // SAFETY: STORED is this module's: boot runs before `task` is spawned
    unsafe {
        let s = &mut *core::ptr::addr_of_mut!(STORED);
        s.slot = newest.map(|(i, _)| i);
        s.seq = newest.map_or(0, |(_, r)| r.seq);
        s.memory = newest.filter(|(_, r)| r.paired_khz == config_khz).map(|(_, r)| r.memory);
    }
    match newest {
        Some((i, r)) if r.paired_khz == config_khz => defmt::info!(
            "gig: record #{} (slot {}): last {} kHz, pending {} kHz, history {}: both radios start on {} kHz",
            r.seq, i, r.memory.last, r.memory.pending.unwrap_or(0), &r.memory.history[..r.memory.hist_len as usize], m.last
        ),
        Some((i, r)) => defmt::info!(
            "gig: record #{} (slot {}) is for {} kHz, not this image's {} kHz: dropped, starting on {} kHz",
            r.seq, i, r.paired_khz, config_khz, m.last
        ),
        None => defmt::info!("gig: no channel record ({} read errors): starting on the configured {} kHz", bad, m.last),
    }
    osrf_app_audio_link::GIG_RESUME.lock(|c| c.set(Some(m)));
    m.last
}

/// Write `m` into the next slot (erasing a sector first when the slot is its first).
async fn save(config_khz: u32, m: Memory) -> Result<u32, walk_flash::FErr> {
    let _g = FLASH_LOCK.lock().await;
    // SAFETY: STORED is touched by `boot` (before) and this task only
    let s = unsafe { &mut *core::ptr::addr_of_mut!(STORED) };
    let slot = s.slot.map_or(0, |i| (i + 1) % SLOTS);
    let seq = s.seq.wrapping_add(1);
    if slot % SLOTS_PER_SECTOR == 0 {
        walk_flash::erase_sector(REGION + (slot / SLOTS_PER_SECTOR) * SECTOR).await?;
    }
    let rec = Record { seq, paired_khz: config_khz, memory: m };
    let bytes = rec.encode();
    walk_flash::program_page(slot_addr(slot), &bytes).await?;
    let mut back = [0u8; RECORD_BYTES];
    walk_flash::read(slot_addr(slot), &mut back)?;
    // the slot is used either way: a failed check moves on to the next one
    s.slot = Some(slot);
    s.seq = seq;
    if Record::decode(&back) != Some(rec) {
        return Err(walk_flash::FErr::Verify);
    }
    s.memory = Some(m);
    Ok(slot)
}

/// Seconds between looks at the tuner's memory: a change is written at most this often.
const SAVE_CHECK_S: u32 = 5;

/// The gig image's board task: the beep and the record (see the module doc).
#[embassy_executor::task]
pub async fn task(config_khz: u32, link: &'static osrf_app_audio_link::PackLink) {
    let mut beeped = false;
    let mut ticks = 0u32;
    let mut saves = 0u32;
    let mut fails = 0u32;
    loop {
        Timer::after_millis(100).await;
        ticks = ticks.wrapping_add(1);
        // the first verified beacon of the pack's rack after power-on: one beep
        if !beeped && link.beacons.load(Relaxed) > 0 {
            beeped = true;
            crate::sai_out::beep();
            defmt::info!("gig: locked: the rack's beacon verified; beep");
        }
        if ticks % (SAVE_CHECK_S * 10) != 0 {
            continue;
        }
        let Some(m) = osrf_app_audio_link::GIG_MEMORY.lock(|c| c.get()) else { continue };
        // SAFETY: see `save`
        let stored = unsafe { (*core::ptr::addr_of!(STORED)).memory };
        if !gig::needs_save(stored.as_ref(), &m) {
            continue;
        }
        match save(config_khz, m).await {
            Ok(slot) => {
                saves += 1;
                defmt::info!("gig: record saved (slot {}): last {} kHz, pending {} kHz, history {}; {} saves, {} failed",
                    slot, m.last, m.pending.unwrap_or(0), &m.history[..m.hist_len as usize], saves, fails);
            }
            Err(e) => {
                fails += 1;
                defmt::warn!("gig: record save failed: {} ({} saves, {} failed)", e, saves, fails);
                walk_flash::software_reset();
            }
        }
    }
}
