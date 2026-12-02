// SPDX-License-Identifier: AGPL-3.0-or-later
//! The main's side of the A/B slots (docs/FIRMWARE_UPDATE_PACKAGES.md §6;
//! `osrf_board_rt1176::slots` has the layout and the records, `profiles/rt1176_first_stage` the
//! boot side).
//!
//! * [`boot`] (early in main): which slot runs (the FlexSPI remap the first stage left: on =
//!   slot B), the first stage's hand-off (its cycles), and the boot records read back.  A boot
//!   the records do not know (a rack just installed: the first stage booted slot A by its tag)
//!   is recorded by [`task`] as that slot's image, confirmed.
//! * A **trial** boot (the records hold this slot on trial): [`task`] confirms it once the rack
//!   is on air and healthy (the first block went to the radio, the M4 ready when it was
//!   started) and [`CONFIRM_AFTER_S`] more seconds passed without a reset; it resets the rack
//!   if that has not happened [`TRIAL_DEADLINE_S`] after boot, so a trial that never gets there
//!   uses its boots up and the first stage boots the confirmed slot again.  Package parts
//!   waiting in the journal are not applied on a trial: after the confirmation the rack resets
//!   and the confirmed boot applies them (pkg.rs).
//! * Writing a new main ([`write_trial`], pkg.rs `apply` and the development path's legacy
//!   images): only ever the slot not running, and only from a confirmed boot.  Its record is
//!   cleared first, the slot written and read back, then `SLOT` and `TRIAL` recorded; a reset
//!   anywhere before the `TRIAL` leaves the running slot the one the first stage boots.
//!
//! The records sector is compacted into the other sector here when it runs low
//! ([`MIN_FREE`]); the first stage only appends.
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering::Relaxed};

use critical_section::Mutex;
use core::cell::Cell;
use embassy_time::Timer;
use osrf_board_rt1176::{
    image, romapi,
    slots::{self as s, op, Desc, Record, State},
};
use sha2::{Digest, Sha256};

use crate::{time, update};

/// Seconds on air and healthy before a trial confirms itself.
pub const CONFIRM_AFTER_S: u64 = 10;
/// A trial not confirmed this long after its boot resets the rack (one of its boots used).
pub const TRIAL_DEADLINE_S: u32 = 120;
/// Free records the live sector keeps (a package's write takes 3, a trial's boots up to 3).
const MIN_FREE: usize = 12;

static RUNNING: AtomicU8 = AtomicU8::new(0);
static TRIAL: AtomicBool = AtomicBool::new(false);
/// The boot records as this boot knows them (read at boot, kept up to date by its appends).
static STATE: Mutex<Cell<Option<State>>> = Mutex::new(Cell::new(None));
/// The first stage's hand-off: its cycles, and COMP2 (magic | slot | flags), 0 if none.
static HANDOFF: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
/// The cycle counter at [`handoff`] (from the first stage's start, at the ROM's clock).
static CYC_AT_MAIN: AtomicU32 = AtomicU32::new(0);
/// (cycles, GPT1 us) at the two [`clock_mark`]s: the ROM's core clock, measured over the boot's
/// own steps between them (no wait added).
static CLOCK_MARK: [[AtomicU32; 2]; 2] = [[AtomicU32::new(0), AtomicU32::new(0)], [AtomicU32::new(0), AtomicU32::new(0)]];

/// Main marks the cycle counter against GPT1 after `time::init` (`k` 0) and before the M7's
/// clock is raised (`k` 1).
#[inline(always)]
pub fn clock_mark(k: usize) {
    CLOCK_MARK[k][0].store(cortex_m::peripheral::DWT::cycle_count(), Relaxed);
    CLOCK_MARK[k][1].store(time::now_us(), Relaxed);
}

/// The ROM's core clock from the marks, Hz (0 if unknown).
fn rom_hz() -> u32 {
    let dc = CLOCK_MARK[1][0].load(Relaxed).wrapping_sub(CLOCK_MARK[0][0].load(Relaxed)) as u64;
    let du = CLOCK_MARK[1][1].load(Relaxed).wrapping_sub(CLOCK_MARK[0][1].load(Relaxed)) as u64;
    if du == 0 {
        0
    } else {
        (dc * 1_000_000 / du) as u32
    }
}

const FLEXSPI1: u32 = 0x400C_C000;
const HADDRSTART: *mut u32 = (FLEXSPI1 + 0x420) as *mut u32;
const HADDREND: *mut u32 = (FLEXSPI1 + 0x424) as *mut u32;
const HADDROFFSET: *mut u32 = (FLEXSPI1 + 0x428) as *mut u32;
const DWT_COMP1: *mut u32 = 0xE000_1030 as *mut u32;
const DWT_COMP2: *mut u32 = 0xE000_1040 as *mut u32;
const HANDOFF_MAGIC: u32 = 0x05F5_0000;

/// This image's version (as pkg.rs `OWN_VERSION`, without needing `fw-update`).
const VERSION: (u16, u16, u16, u32) = (
    num(env!("CARGO_PKG_VERSION_MAJOR")) as u16,
    num(env!("CARGO_PKG_VERSION_MINOR")) as u16,
    num(env!("CARGO_PKG_VERSION_PATCH")) as u16,
    num(env!("OSRF_FW_BUILD_NUM")),
);

const fn num(t: &str) -> u32 {
    let b = t.as_bytes();
    let mut v = 0u32;
    let mut i = 0;
    while i < b.len() {
        v = v * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    v
}

fn ahb(offset: u32, len: usize) -> &'static [u8] {
    // SAFETY: the NOR's AHB window (the records, outside the remapped slot window), read only
    unsafe { core::slice::from_raw_parts((image::FLASH_BASE + offset) as *const u8, len) }
}

fn remap_regs() -> (u32, u32, u32) {
    // SAFETY: FlexSPI1's remap registers, read
    unsafe { (core::ptr::read_volatile(HADDRSTART), core::ptr::read_volatile(HADDREND), core::ptr::read_volatile(HADDROFFSET)) }
}

/// The slot this image runs from: B when the first stage's remap is on.
pub fn running() -> u8 {
    RUNNING.load(Relaxed)
}

/// This boot is its slot's trial (not confirmed yet).
pub fn trial() -> bool {
    TRIAL.load(Relaxed)
}

fn state() -> Option<State> {
    critical_section::with(|cs| STATE.borrow(cs).get())
}

fn set_state(st: State) {
    critical_section::with(|cs| STATE.borrow(cs).set(Some(st)));
}

/// The slot a new main goes to, if one may be written now: the one not running, and only from
/// a confirmed boot of a rack whose records are kept (never during a trial: its fallback is the
/// other slot).
#[inline(never)]
pub fn write_target() -> Option<u8> {
    let st = state()?;
    (st.tracked && !trial() && st.slots[running() as usize].good()).then_some(1 - running())
}

/// The first thing in main: the first stage's hand-off and the cycle counter (still at the
/// ROM's clock, counting from the first stage's start).
#[inline(always)]
pub fn handoff() {
    // SAFETY: the debug block's comparator registers the first stage wrote (module comment of
    // the first stage); nothing in this image arms them
    let (c1, c2) = unsafe { (core::ptr::read_volatile(DWT_COMP1), core::ptr::read_volatile(DWT_COMP2)) };
    CYC_AT_MAIN.store(cortex_m::peripheral::DWT::cycle_count(), Relaxed);
    if c2 & 0xFFFF_0000 == HANDOFF_MAGIC {
        HANDOFF[0].store(c1, Relaxed);
        HANDOFF[1].store(c2, Relaxed);
        // SAFETY: as above, cleared so a later boot without the first stage does not read them
        unsafe {
            core::ptr::write_volatile(DWT_COMP1, 0);
            core::ptr::write_volatile(DWT_COMP2, 0);
        }
    }
}

/// Early in main, before anything writes the NOR: the running slot and the records.  Also
/// points the legacy image path (update.rs) at the slot not running.
#[inline(never)]
pub fn boot() {
    let r = remap_regs();
    let slot = if Some(r) == s::remap(1) { 1 } else { 0 };
    RUNNING.store(slot, Relaxed);
    let st = State::read([ahb(s::RECORDS, s::SECTOR_BYTES as usize), ahb(s::RECORDS + s::SECTOR_BYTES, s::SECTOR_BYTES as usize)]);
    TRIAL.store(st.trial.is_some_and(|t| t.0 == slot), Relaxed);
    set_state(st);
    update::set_target(s::slot_offset(1 - slot), s::SLOT_BYTES);
}

/// The boot's slots line (after the logger started).
#[inline(never)]
pub fn log() {
    let st = state().unwrap_or_default();
    let (h0, h1) = (HANDOFF[0].load(Relaxed), HANDOFF[1].load(Relaxed));
    let name = |s: u8| if s == 0 { "A" } else { "B" };
    let ver = |s: usize| st.slots[s].desc.map(|d| d.version).unwrap_or_default();
    let (va, vb) = (ver(0), ver(1));
    defmt::warn!(
        "slots: running slot {=str} ({=str}); first stage {=u32} cycles = {=u32} us at the ROM's {=u32} Hz (hand-off {=u32:#010x}; {=u32} us from its start to main); records: tracked {}, gen {=u32}, {=usize} free; A {=u16}.{=u16}.{=u16}+{=u32} confirmed {} bad {}; B {=u16}.{=u16}.{=u16}+{=u32} confirmed {} bad {}; active {}, trial {}; remap {=u32:#010x} {=u32:#010x} {=u32:#010x}",
        name(running()),
        if trial() { "TRIAL" } else if st.slots[running() as usize].good() { "confirmed" } else { "not recorded" },
        h0,
        (h0 as u64 * 1_000_000 / rom_hz().max(1) as u64) as u32,
        rom_hz(),
        h1,
        (CYC_AT_MAIN.load(Relaxed) as u64 * 1_000_000 / rom_hz().max(1) as u64) as u32,
        st.tracked,
        st.gen,
        st.free(),
        va.0, va.1, va.2, va.3,
        st.slots[0].confirmed,
        st.slots[0].bad,
        vb.0, vb.1, vb.2, vb.3,
        st.slots[1].confirmed,
        st.slots[1].bad,
        st.active,
        st.trial,
        remap_regs().0,
        remap_regs().1,
        remap_regs().2
    );
    for k in 0..2 {
        if let Some(why) = st.slots[k].bad {
            let v = ver(k);
            defmt::error!(
                "slots: slot {=str} ({=u16}.{=u16}.{=u16}+{=u32}) is marked bad ({=str}); this rack runs the confirmed slot",
                name(k as u8),
                v.0, v.1, v.2, v.3,
                if why == s::bad::NOT_CONFIRMED { "its trial never confirmed: rolled back" } else { "its image did not check out" }
            );
        }
    }
}

/// The FlexSPI remap set again for the running slot (after something that may have reset the
/// controller's configuration: the ROM NOR driver's `init`).
#[inline(never)]
pub fn reassert() {
    let (st, e, o) = s::remap(running()).unwrap_or((0, 0, 0));
    if remap_regs() != (st, e, o) {
        // SAFETY: FlexSPI1's remap registers; nothing here runs from the NOR
        unsafe {
            core::ptr::write_volatile(HADDRSTART, 0);
            core::ptr::write_volatile(HADDREND, e);
            core::ptr::write_volatile(HADDROFFSET, o);
            core::ptr::write_volatile(HADDRSTART, st);
        }
    }
}

// --- appends ------------------------------------------------------------------------------

/// Append through the settings driver (the M4 may be running; its lock taken).  The next
/// record is used whatever the outcome: a torn one is skipped by the replay.
async fn append(r: &Record) -> bool {
    let Some(mut st) = state() else { return false };
    if !st.tracked || st.free() == 0 {
        return false;
    }
    let at = s::record_offset(st.sector, st.next);
    let ok = {
        let _g = crate::nor_flash::lock().await;
        crate::nor_flash::program_page(at, &r.encode()).await.is_ok()
    };
    st.next += 1;
    st.apply(r);
    set_state(st);
    ok
}

/// The records rewritten into the other sector (or the first sector of a rack with none):
/// erase, the snapshot, the header last.
async fn compact() -> bool {
    let mut st = state().unwrap_or_default();
    let to = if st.tracked { 1 - st.sector } else { 0 };
    let (recs, n) = st.snapshot();
    let _g = crate::nor_flash::lock().await;
    if crate::nor_flash::erase_sector(s::record_offset(to, 0)).await.is_err() {
        return false;
    }
    for (k, r) in recs[..n].iter().enumerate() {
        if crate::nor_flash::program_page(s::record_offset(to, k + 1), &r.encode()).await.is_err() {
            return false;
        }
    }
    let gen = st.gen.wrapping_add(1);
    if crate::nor_flash::program_page(s::record_offset(to, 0), &Record::header(gen).encode()).await.is_err() {
        return false;
    }
    st.tracked = true;
    st.sector = to;
    st.gen = gen;
    st.next = n + 1;
    set_state(st);
    defmt::info!("slots: records compacted into sector {=usize} (generation {=u32}, {=usize} records)", to, gen, n);
    true
}

/// Append with interrupts masked and the NOR driven by the ROM (`apply`'s context).
fn append_sync(nor: &mut romapi::Nor, r: &Record) -> Result<(), i32> {
    let mut st = state().ok_or(-1)?;
    if !st.tracked || st.free() == 0 {
        return Err(-2);
    }
    let at = s::record_offset(st.sector, st.next);
    st.next += 1;
    st.apply(r);
    set_state(st);
    let mut page = [0xFFFF_FFFFu32; 64];
    let w0 = (at % 256) as usize / 4;
    for (i, c) in r.encode().chunks(4).enumerate() {
        page[w0 + i] = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
    }
    nor.program_page(at & !255, &page)?;
    let mut back = [0u32; 16];
    nor.read(at, &mut back)?;
    if back[..] != page[w0..w0 + 16] {
        return Err(-3);
    }
    Ok(())
}

/// SHA-256 of `len` NOR bytes at `offset`, read through the ROM (IP commands).
pub fn sha_nor(nor: &mut romapi::Nor, offset: u32, len: usize) -> Result<[u8; 32], i32> {
    let mut sha = Sha256::new();
    let mut buf = [0u32; 64];
    let mut at = 0;
    while at < len {
        let n = 256.min(len - at);
        nor.read(offset + at as u32, &mut buf)?;
        // SAFETY: plain words as bytes
        sha.update(unsafe { core::slice::from_raw_parts(buf.as_ptr() as *const u8, n) });
        at += n;
    }
    Ok(sha.finalize().into())
}

/// A new main into the slot not running (module comment), with interrupts masked and `nor`
/// open for writes: `write(nor, offset)` writes and reads back the image at `offset`; then its
/// SHA-256 read back is compared with `sha` (when given) and the slot recorded as holding it,
/// on trial.  Err: (step, status), step 1 the records, 2 the write, 3 the read-back.
#[inline(never)]
pub fn write_trial(
    nor: &mut romapi::Nor,
    len: usize,
    sha: Option<[u8; 32]>,
    version: (u16, u16, u16, u32),
    write: impl FnOnce(&mut romapi::Nor, u32) -> Result<(), (u32, i32)>,
) -> Result<u8, (u32, i32)> {
    let target = write_target().ok_or((1, -10))?;
    if len > s::SLOT_BYTES as usize {
        return Err((1, -11));
    }
    if state().map_or(0, |st| st.free()) < 4 {
        return Err((1, -12));
    }
    let off = s::slot_offset(target);
    append_sync(nor, &Record::slot(target, Desc::default())).map_err(|e| (1, e))?;
    #[cfg(feature = "ab-reset-mid-write")]
    MID_WRITE_RESET.store(true, Relaxed);
    write(nor, off)?;
    let got = sha_nor(nor, off, len).map_err(|e| (3, e))?;
    if sha.is_some_and(|w| w != got) {
        return Err((3, 0));
    }
    append_sync(nor, &Record::slot(target, Desc { len: len as u32, sha: got, version })).map_err(|e| (1, e))?;
    append_sync(nor, &Record::new(op::TRIAL, target, s::TRIAL_ATTEMPTS)).map_err(|e| (1, e))?;
    nor.clear_cache();
    reassert();
    Ok(target)
}

/// Bench (`ab-reset-mid-write`): the NOR write resets the chip half way (pkg.rs / update.rs
/// call [`mid_write`] per page), to show that a reset mid-write leaves the old slot booting.
#[cfg(feature = "ab-reset-mid-write")]
static MID_WRITE_RESET: AtomicBool = AtomicBool::new(false);

/// Called per page written: under `ab-reset-mid-write`, a reset once half the slot image is in.
#[allow(unused_variables)]
#[inline(always)]
pub fn mid_write(done: usize, total: usize) {
    #[cfg(feature = "ab-reset-mid-write")]
    if MID_WRITE_RESET.load(Relaxed) && done >= total / 2 {
        update::reset();
    }
}

/// The development path's legacy image (update.rs, written at [`update::set_target`]'s slot):
/// clear the slot's record before update.rs erases it.  Opens its own ROM driver.
#[inline(never)]
pub fn legacy_before_write() -> bool {
    let Some(target) = write_target() else { return false };
    if state().map_or(0, |st| st.free()) < 4 {
        return false;
    }
    let Ok(mut nor) = romapi::Nor::init(&update::boot_fcb()) else { return false };
    let ok = nor.enable_writes().is_ok() && append_sync(&mut nor, &Record::slot(target, Desc::default())).is_ok();
    reassert();
    ok
}

/// ... and after update.rs wrote and verified it: hashed back (its length from its tag, read
/// back: a compressed image's staged length is not its own), recorded, on trial.
#[inline(never)]
pub fn legacy_after_write() -> bool {
    let Some(target) = write_target() else { return false };
    let Ok(mut nor) = romapi::Nor::init(&update::boot_fcb()) else { return false };
    let mut tag = [0u32; 8];
    let len = match nor.read(s::slot_offset(target) + image::TAG_OFFSET as u32, &mut tag) {
        // SAFETY: plain words as bytes
        Ok(()) => image::parse_tag(unsafe { core::slice::from_raw_parts(tag.as_ptr() as *const u8, 32) }).map(|t| t.1 as usize),
        Err(_) => None,
    };
    let Some(len) = len.filter(|&l| l <= s::SLOT_BYTES as usize) else {
        reassert();
        return false;
    };
    let ok = nor.enable_writes().is_ok()
        && sha_nor(&mut nor, s::slot_offset(target), len).is_ok_and(|sha| {
            append_sync(&mut nor, &Record::slot(target, Desc { len: len as u32, sha, version: (0, 0, 0, 0) })).is_ok()
                && append_sync(&mut nor, &Record::new(op::TRIAL, target, s::TRIAL_ATTEMPTS)).is_ok()
        });
    nor.clear_cache();
    reassert();
    ok
}

// --- the task -------------------------------------------------------------------------------

/// The running image's SHA-256 (its tag's length, through the link window: this slot).
fn running_sha() -> Option<(u32, [u8; 32])> {
    let tag = update::boot_tag();
    let (_, len) = image::parse_tag(&tag)?;
    // SAFETY: the link window (the remap shows the running slot there), read only
    let img = unsafe { core::slice::from_raw_parts(s::LINK_BASE as *const u8, len as usize) };
    Some((len, Sha256::digest(img).into()))
}

/// The records' upkeep and a trial's confirmation (module comment).  `m4_started`: the M4
/// was started this boot (so a trial waits for it to be ready).
#[embassy_executor::task]
pub async fn task(m4_started: bool) {
    Cold(run(m4_started)).await
}

/// A future polled out of line (this module's code runs from OCRAM, build.rs `OCRAM_CODE`).
struct Cold<F>(F);
impl<F: core::future::Future> core::future::Future for Cold<F> {
    type Output = F::Output;
    #[inline(never)]
    fn poll(self: core::pin::Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> core::task::Poll<F::Output> {
        // SAFETY: projecting the pinned future does not move it
        unsafe { self.map_unchecked_mut(|s| &mut s.0) }.poll(cx)
    }
}

async fn run(m4_started: bool) {
    // the boot's slots line again once a host has had time to open the log port (a fast boot
    // does not wait for one, and lines before it are lost)
    Timer::after_secs(6).await;
    log();
    let Some(st) = state() else { return };
    let me = running();
    if !st.tracked || (!st.slots[me as usize].good() && !trial()) {
        // a boot the records do not know (just installed): this image, confirmed
        let r = {
            let _nor = crate::nor_flash::FLASH_LOCK.lock().await;
            running_sha()
        };
        let Some((len, sha)) = r else {
            defmt::error!("slots: the running image has no tag; not recorded");
            return;
        };
        let ok = (st.tracked || compact().await)
            && append(&Record::slot(me, Desc { len, sha, version: VERSION })).await
            && append(&Record::new(op::CONFIRM, me, 0)).await;
        defmt::warn!("slots: running slot {=u8} recorded as {=u32} bytes, SHA-256 {=[u8]:02x}.., confirmed: {}", me, len, sha[..4], ok);
    }
    if state().is_some_and(|st| st.free() < MIN_FREE) {
        compact().await;
    }
    if !trial() {
        return;
    }
    defmt::warn!(
        "slots: TRIAL boot of slot {=u8}: confirming once on air and healthy for {=u64} s; the rack resets {=u32} s after boot otherwise",
        me,
        CONFIRM_AFTER_S,
        TRIAL_DEADLINE_S
    );
    let deadline_us = TRIAL_DEADLINE_S * 1_000_000;
    let healthy = || {
        crate::flexio2::FIRST_PRIME_US.load(Relaxed) != 0
            && (!m4_started || osrf_rt1176_ipc::shared().control.ready.load(core::sync::atomic::Ordering::Acquire) == 1)
    };
    loop {
        if time::now_us() >= deadline_us {
            defmt::error!("slots: the trial is not confirmed {=u32} s after boot; resetting (the first stage counts the boot)", TRIAL_DEADLINE_S);
            crate::flush_log(500_000);
            update::reset();
        }
        if healthy() {
            Timer::after_secs(CONFIRM_AFTER_S).await;
            if healthy() {
                break;
            }
        }
        Timer::after_millis(200).await;
    }
    if cfg!(feature = "ab-skip-confirm") {
        defmt::warn!("slots: bench build (ab-skip-confirm): the trial does not confirm itself");
        while time::now_us() < deadline_us {
            Timer::after_millis(500).await;
        }
        defmt::error!("slots: the trial is not confirmed {=u32} s after boot; resetting (the first stage counts the boot)", TRIAL_DEADLINE_S);
        crate::flush_log(500_000);
        update::reset();
    }
    let ok = append(&Record::new(op::CONFIRM, me, 0)).await;
    TRIAL.store(!ok, Relaxed);
    defmt::warn!("slots: slot {=u8} CONFIRMED ({=u32} ms after boot): {}", me, time::now_us() / 1000, ok);
    #[cfg(feature = "fw-update")]
    {
        let parts = {
            let _nor = crate::nor_flash::FLASH_LOCK.lock().await;
            crate::pkg::pending_parts().is_some()
        };
        if ok && parts {
            defmt::warn!("slots: the package's parts wait; resetting so the confirmed main applies them");
            // the radio off and the watchdog off first, as every update reset: left running,
            // the run phase (1 s, fed by the bit port) ran out in the log flush and the next
            // boot came back as a fault (fast boot), which skipped the parts (bench 2026-10-28)
            crate::radio_off::radio_off();
            crate::radio_off::disarm();
            crate::flush_log(1_000_000);
            update::reset();
        }
    }
}
