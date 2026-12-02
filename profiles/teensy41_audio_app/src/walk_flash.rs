// SPDX-License-Identifier: AGPL-3.0-or-later
//! The walk trace (`walk.rs`) saved to the boot NOR, so a power cycle keeps it: a walk on a USB
//! power bank is read back after the pack is plugged into the Mac again.
//!
//! Where: [`SLOTS`] slots of 128 KB (32 4 KB sectors; a save erases the 27 its 2.5-hour trace
//! fills) at [`REGION`] = 0x680000..0x780000 of the W25Q64JV (8 MB on FlexSPI1).  The image sits
//! at the bottom (build.rs declares 1984 KB, up to 0x1F0000; this pack image is ~430 KB); the
//! gig image's record is at 0x790000 (`gig.rs`), PJRC's EEPROM emulation (and the restore image)
//! 0x7C0000 up.  Nothing else in the pack image touches the NOR (`rack_names.rs` is the rack's,
//! not built into a pack).  Other images' areas this overlaps (boards/teensy41's nor_storage
//! bench at 0x200000..0x720000; until 2026-11-06 this trace's own 16 KB slots at 0x7A0000) are
//! gone after a reflash anyway: a reflash wipes everything (HalfKay erases all but PJRC's
//! area); a power cycle does not.
//!
//! A slot: page 0 the header (magic, version, save number, the boot session, uptime, the data's
//! length and CRC-32, the header's own CRC-32), pages 1.. the walk log as it is in RAM
//! (`walk::Log`).  A save erases the slot, programs the data pages, reads each back, and
//! programs the header last, so a power cut mid-save leaves that slot without a valid header
//! and the older slots as they were.  At boot the slot with the highest save number whose
//! header and data CRCs check is the last boot's trace; this boot never writes that slot
//! (its saves go round the other seven), so it can be read all through the next boot.  It is
//! printed straight from the flash (no RAM copy: the 2.5-hour log is ~105 KB) as `WS` / `WSX`
//! / `WSY` records under a "walk (saved)" line every 60 s for the first ten minutes
//! (`replay_task`), holding [`FLASH_LOCK`] over each record's reads; a save holds it throughout.
//! Saves every [`SAVE_EVERY_S`] once the trace has a minute; each slot's sectors are erased once
//! per seven saves (~3.5 min), 100k cycles = ~8 months of continuous run.
//!
//! The audio: the driver is the rack-load bench's (`rackload/flash.rs` on rack-load-bench,
//! boards/teensy41's nor_storage with interrupts left on during the commands, as NXP's
//! fsl_flexspi does: masked, the commands held interrupts off up to 35 us and the pack lost
//! periods; unmasked, 0 in 2140 pages and 134 erases).  It runs in this low-priority thread
//! executor task (below every audio and radio interrupt); all code runs from ITCM and .rodata
//! from OCRAM (build.rs), so nothing fetches from the flash while it is busy.  The erases are
//! one sector at a time with a pause between, the BUSY waits are timer waits, and the task
//! yields after every page.  Only the LUT writes and the size change are masked (a few
//! register writes each).

use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU8, Ordering::{Acquire, Relaxed, Release}};

use super::walk::{self, Log};
use embassy_time::{Duration, Instant, Timer};

const PAGE: u32 = 256;
const SECTOR: u32 = 4096;
const SLOT_BYTES: u32 = 32 * SECTOR;
pub const SLOTS: u32 = 8;
pub const REGION: u32 = 0x0068_0000;
pub const END: u32 = REGION + SLOTS * SLOT_BYTES;
// above the image's 1984 KB (build.rs), below the gig record (0x790000) and PJRC's 0x7C0000
const _: () = assert!(REGION % SECTOR == 0 && REGION >= 0x0020_0000 && END <= 0x0079_0000);
const DATA_LEN: usize = core::mem::size_of::<Log>();
const DATA_PAGES: u32 = (DATA_LEN as u32).div_ceil(PAGE);
/// The sectors a save erases: the header page and the data.
const USED_SECTORS: u32 = ((1 + DATA_PAGES) * PAGE).div_ceil(SECTOR);
const _: () = assert!(USED_SECTORS * SECTOR <= SLOT_BYTES && DATA_LEN % 4 == 0);
/// Seconds between saves, and the trace's length before the first.
pub const SAVE_EVERY_S: u64 = 30;
const FIRST_SAVE_S: u32 = 60;

const HDR_MAGIC: u32 = 0x5357_4B57; // "WKWS"
const HDR_VERSION: u32 = 2;
const HDR_WORDS: usize = 9;

fn slot_addr(i: u32) -> u32 {
    REGION + i * SLOT_BYTES
}

use crate::nor_flash::{timed, Cost, COST};
pub(super) use crate::nor_flash::{erase_sector, program_page, read, software_reset, widen_to_8mb, FErr, FLASH_LOCK};

// --- CRC-32 (IEEE) ------------------------------------------------------------------------------

const CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

fn crc32_update(mut c: u32, data: &[u8]) -> u32 {
    for &b in data {
        c = CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    c
}

fn crc32(data: &[u8]) -> u32 {
    !crc32_update(0xFFFF_FFFF, data)
}

// --- the slots ----------------------------------------------------------------------------------

/// A slot's header: magic, version, save number (all boots), boot session, uptime at the save
/// (s), data length, data CRC-32, the walk log's magic, then the CRC-32 of those eight words.
#[derive(Clone, Copy)]
struct Header {
    seq: u32,
    session: u32,
    uptime_s: u32,
    data_crc: u32,
}

impl Header {
    fn words(&self) -> [u32; HDR_WORDS] {
        let mut w = [HDR_MAGIC, HDR_VERSION, self.seq, self.session, self.uptime_s, DATA_LEN as u32, self.data_crc, walk::MAGIC, 0];
        w[8] = crc32(&words_bytes(&w[..8]));
        w
    }
    fn parse(b: &[u8]) -> Option<Header> {
        let w: [u32; HDR_WORDS] = core::array::from_fn(|i| u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]));
        let ok = w[0] == HDR_MAGIC && w[1] == HDR_VERSION && w[5] == DATA_LEN as u32 && w[7] == walk::MAGIC && w[8] == crc32(&words_bytes(&w[..8]));
        ok.then_some(Header { seq: w[2], session: w[3], uptime_s: w[4], data_crc: w[6] })
    }
}

fn words_bytes(w: &[u32]) -> [u8; 32] {
    let mut b = [0u8; 32];
    for (i, x) in w.iter().enumerate().take(8) {
        b[4 * i..4 * i + 4].copy_from_slice(&x.to_le_bytes());
    }
    b
}

/// The snapshot a save writes from (OCRAM, `.uninit`: ~105 KB kept out of DTCM).
#[unsafe(link_section = ".uninit.osrf_walk_snap")]
static mut SNAP: MaybeUninit<Log> = MaybeUninit::uninit();

fn log_bytes(l: *mut MaybeUninit<Log>) -> &'static mut [u8] {
    // SAFETY: a `Log` is plain u32 words (any bytes are a valid one); `SNAP` is this task's only
    unsafe { core::slice::from_raw_parts_mut(l as *mut u8, DATA_LEN) }
}

/// The boot scan's outcome for the replay task: 0 not yet, 1 none, 2 one checked (`LOADED_HDR`).
static LOADED: AtomicU8 = AtomicU8::new(0);
/// What the replay line says about the saved trace.
static mut LOADED_HDR: Option<(u32, Header)> = None;

/// Check slot `i`'s data against `h`, a page at a time.
fn check_data(i: u32, h: &Header) -> Result<bool, FErr> {
    let base = slot_addr(i) + PAGE;
    let mut off = 0usize;
    let mut c = 0xFFFF_FFFF;
    while off < DATA_LEN {
        let n = (DATA_LEN - off).min(PAGE as usize);
        let mut page = [0u8; PAGE as usize];
        // whole multiples of 8 bytes (a short read leaves the padded unit, nor_storage L8)
        let want = n.div_ceil(8) * 8;
        read(base + off as u32, &mut page[..want])?;
        c = crc32_update(c, &page[..n]);
        off += n;
    }
    Ok(!c == h.data_crc)
}

/// Word `w` of the `Log` saved in slot `i` (0 if the read fails: an empty entry).
fn saved_word(i: u32, w: usize) -> u32 {
    let at = slot_addr(i) + PAGE + 4 * w as u32;
    let mut b = [0u8; 8];
    match read(at & !7, &mut b) {
        Ok(()) => {
            let k = (at & 4) as usize;
            u32::from_le_bytes([b[k], b[k + 1], b[k + 2], b[k + 3]])
        }
        Err(_) => 0,
    }
}

/// At boot: every slot's header; the newest whose data checks.  Returns that slot (the one this
/// boot never writes), the highest save number seen and the session.
fn scan() -> (Option<(u32, Header)>, u32, u32) {
    let mut hdrs: [Option<Header>; SLOTS as usize] = [None; SLOTS as usize];
    let mut max_seq = 0u32;
    let mut max_session = 0u32;
    for i in 0..SLOTS {
        let mut b = [0u8; 64];
        match read(slot_addr(i), &mut b) {
            Ok(()) => {
                if let Some(h) = Header::parse(&b) {
                    max_seq = max_seq.max(h.seq);
                    max_session = max_session.max(h.session);
                    hdrs[i as usize] = Some(h);
                    defmt::info!("walk flash: slot {} save #{} session {} at uptime {} s", i, h.seq, h.session, h.uptime_s);
                }
            }
            Err(e) => defmt::warn!("walk flash: slot {} header read failed: {}", i, e),
        }
    }
    loop {
        let best = (0..SLOTS).filter_map(|i| hdrs[i as usize].map(|h| (i, h))).max_by_key(|(_, h)| h.seq);
        let Some((i, h)) = best else { return (None, max_seq, max_session) };
        match check_data(i, &h) {
            Ok(true) => return (Some((i, h)), max_seq, max_session),
            Ok(false) => defmt::warn!("walk flash: slot {} save #{}: data CRC fails, passed over", i, h.seq),
            Err(e) => defmt::warn!("walk flash: slot {} data read failed: {}", i, e),
        }
        hdrs[i as usize] = None;
    }
}

/// Save statistics for the line after each save.
#[derive(Default)]
struct SaveStats {
    erase_ms_max: u32,
    page_us_max: u32,
    pages: u32,
}

/// One save of `SNAP` into slot `i`: erase, the data pages (each read back), the header last.
async fn save(i: u32, h: &Header, st: &mut SaveStats) -> Result<(), FErr> {
    let base = slot_addr(i);
    for s in 0..USED_SECTORS {
        let t = erase_sector(base + s * SECTOR).await?;
        st.erase_ms_max = st.erase_ms_max.max(t / 1000);
        Timer::after_millis(5).await;
    }
    let data = log_bytes(core::ptr::addr_of_mut!(SNAP));
    let mut off = 0usize;
    while off < DATA_LEN {
        let n = (DATA_LEN - off).min(PAGE as usize);
        let mut page = [0xFFu8; PAGE as usize];
        page[..n].copy_from_slice(&data[off..off + n]);
        program_checked(base + PAGE + off as u32, &page, st).await?;
        off += n;
    }
    let mut page = [0xFFu8; PAGE as usize];
    for (k, w) in h.words().iter().enumerate() {
        page[4 * k..4 * k + 4].copy_from_slice(&w.to_le_bytes());
    }
    program_checked(base, &page, st).await
}

async fn program_checked(addr: u32, page: &[u8; PAGE as usize], st: &mut SaveStats) -> Result<(), FErr> {
    let t = program_page(addr, page).await?;
    st.page_us_max = st.page_us_max.max(t);
    st.pages += 1;
    let mut back = [0u8; PAGE as usize];
    read(addr, &mut back)?;
    if back != *page {
        return Err(FErr::Verify);
    }
    // the next page after a pause: the thread executor's other tasks (the logger) run between
    Timer::after_millis(1).await;
    Ok(())
}

/// Polls `F` from OCRAM (`.osrf_cold`, build.rs), not ITCM: the walk tasks' futures, inlined
/// into the executor's poll, overflowed ITCM by 2.5 KB with the 2.5-hour trace (2026-11-06).
struct Cold<F>(F);

impl<F: core::future::Future> core::future::Future for Cold<F> {
    type Output = F::Output;
    #[inline(never)]
    #[unsafe(link_section = ".osrf_cold.walk_flash")]
    fn poll(self: core::pin::Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> core::task::Poll<F::Output> {
        // SAFETY: the one field is pinned with the wrapper and never moved out
        unsafe { self.map_unchecked_mut(|c| &mut c.0) }.poll(cx)
    }
}

/// The flash task (thread executor, the lowest priority): the boot scan, then a save every
/// [`SAVE_EVERY_S`].
#[embassy_executor::task]
pub async fn task() {
    Cold(saves()).await
}

async fn saves() {
    let mhz = super::MHZ;
    #[cfg(osrf_gig)]
    let gig_lock = FLASH_LOCK.lock().await;
    widen_to_8mb();
    let t0 = cortex_m::peripheral::DWT::cycle_count();
    let (prev, max_seq, max_session) = scan();
    #[cfg(osrf_gig)]
    drop(gig_lock);
    let scan_us = cortex_m::peripheral::DWT::cycle_count().wrapping_sub(t0) / mhz;
    // SAFETY: set before LOADED says so; read only after
    unsafe { *core::ptr::addr_of_mut!(LOADED_HDR) = prev };
    LOADED.store(if prev.is_some() { 2 } else { 1 }, Release);
    let keep = prev.map(|(i, _)| i);
    let session = max_session.wrapping_add(1);
    let mut seq = max_seq;
    defmt::info!("walk flash: region {=u32:#x}, {} slots of {} KB; boot scan {} us; last trace {}; this boot is session {}, saves every {} s, slot {} kept",
        REGION, SLOTS, SLOT_BYTES / 1024, scan_us, prev.map(|(i, h)| (i, h.seq, h.session)), session, SAVE_EVERY_S, keep);
    let mut slot = keep.map_or(0, |k| (k + 1) % SLOTS);
    let mut saves = 0u32;
    let mut fails = 0u32;
    let mut ticker = embassy_time::Ticker::every(Duration::from_secs(SAVE_EVERY_S));
    loop {
        ticker.next().await;
        // SAFETY: SNAP is this task's only, see `log_bytes`; any bytes are a valid `Log`
        walk::snapshot(unsafe { (*core::ptr::addr_of_mut!(SNAP)).assume_init_mut() });
        // SAFETY: just written
        let next = unsafe { (*core::ptr::addr_of!(SNAP)).assume_init_ref().next };
        let snap = log_bytes(core::ptr::addr_of_mut!(SNAP));
        let uptime_s = Instant::now().as_secs() as u32;
        if next < FIRST_SAVE_S || uptime_s < FIRST_SAVE_S {
            continue;
        }
        if Some(slot) == keep {
            slot = (slot + 1) % SLOTS;
        }
        seq = seq.wrapping_add(1);
        let c0 = cortex_m::peripheral::DWT::cycle_count();
        let h = Header { seq, session, uptime_s, data_crc: crc32(snap) };
        let crc_us = cortex_m::peripheral::DWT::cycle_count().wrapping_sub(c0) / mhz;
        // SAFETY: see `timed`
        unsafe { *core::ptr::addr_of_mut!(COST) = Cost { sum: 0, max: 0 } };
        let mut st = SaveStats::default();
        let w0 = Instant::now();
        // the replay reads the kept slot between this task's flash commands otherwise
        let lock = FLASH_LOCK.lock().await;
        let r = save(slot, &h, &mut st).await;
        drop(lock);
        let wall_ms = w0.elapsed().as_millis() as u32;
        // SAFETY: see `timed`
        let (cpu_us, cpu_max_us) = unsafe { let c = &*core::ptr::addr_of!(COST); (c.sum / mhz, c.max / mhz) };
        match r {
            Ok(()) => {
                saves += 1;
                defmt::info!("walk save #{} slot {} (session {}): {} s of trace at uptime {} s; {} pages, erase busy max {} ms, page busy max {} us; {} ms in all, flash calls {} us of cpu (longest {} us), crc {} us; {} saves {} failed",
                    seq, slot, session, next.min(walk::SECONDS as u32), uptime_s, st.pages, st.erase_ms_max, st.page_us_max, wall_ms, cpu_us, cpu_max_us, crc_us, saves, fails);
            }
            Err(e) => {
                fails += 1;
                defmt::warn!("walk save #{} slot {} failed after {} pages: {} ({} saves {} failed)", seq, slot, st.pages, e, saves, fails);
                timed(software_reset);
            }
        }
        slot = (slot + 1) % SLOTS;
    }
}

/// The last boot's trace on the log: a "walk (saved)" line and its `WS` / `WSX` records, every
/// 60 s from 20 s after boot for the first ten minutes (the Mac's capture can start late).
#[embassy_executor::task]
pub async fn replay_task() {
    Cold(replay()).await
}

async fn replay() {
    Timer::after_secs(20).await;
    while LOADED.load(Acquire) == 0 {
        Timer::after_millis(100).await;
    }
    // SAFETY: written before LOADED was set
    let Some((slot, h)) = (unsafe { *core::ptr::addr_of!(LOADED_HDR) }) else {
        defmt::info!("walk (saved): none in flash ({} slots looked at)", SLOTS);
        return;
    };
    let (boots, next) = {
        let _g = FLASH_LOCK.lock().await;
        (saved_word(slot, core::mem::offset_of!(Log, boots) / 4), saved_word(slot, core::mem::offset_of!(Log, next) / 4))
    };
    let mut round = 0u32;
    while Instant::now().as_secs() < 600 {
        round += 1;
        defmt::info!("walk (saved): the last trace saved before this boot, from flash: session {}, save #{} in slot {}, saved at its uptime {} s; {} s recorded, walk boots {}; WS/WSX/WSY records follow (round {})",
            h.session, h.seq, slot, h.uptime_s, next.min(walk::SECONDS as u32), boots, round);
        walk::dump_from(|w| saved_word(slot, w), true, Some(&FLASH_LOCK)).await;
        Timer::after_secs(60).await;
    }
}
