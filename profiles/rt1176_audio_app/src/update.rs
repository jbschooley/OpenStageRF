// SPDX-License-Identifier: AGPL-3.0-or-later
//! Firmware update over the USB log port (`log = "usb"` builds), no debugger needed.
//!
//! The host (`tools/rt1176_update.py`) sends, on the CDC port the defmt log goes out on:
//!
//! 1. a 16-byte header: `b"OSRFUPD1"`, the image length (u32 LE), its CRC-32 (zlib, u32 LE);
//! 2. after the firmware answers `READY`, the image: a flat binary from 0x3000_0000 (FCB at
//!    +0x400, IVT at +0x1000), as `rust-objcopy -O binary` writes it.
//!
//! The image is staged in RAM: the rack's SDRAM once it passed its boot test ([`use_sdram`]: up
//! to [`MAX_IMAGE_BYTES`], plain or compressed), else OCRAM2 ([`STAGE_ADDR`], [`STAGE_BYTES`]; the
//! bring-up app, and a rack whose SDRAM failed or was skipped); nothing touches the NOR until
//! all of it has arrived, its CRC matches and it passes `osrf_board_rt1176::image::check_image`
//! (FCB, IVT, boot data, our tag naming the same board as the running image), and the FCB the
//! chip booted with passes `check_fcb` (4 KiB sectors, 256-byte pages: the ROM erases in
//! sectorSize steps); else `REFUSED <step << 16 | reason>` and nothing is written.  These
//! receive-time checks run a bounded step at a time from the caller's loop ([`check_step`]),
//! with interrupts on and the caller's other work (the rack's audio) running between the steps;
//! `RECEIVED` once they pass.  The image then waits in [`pending`] until the caller applies it
//! (the VisionCB rack: once a person confirms it, `osrf_rt1176_ipc::confirm`) or drops it
//! ([`drop_waiting`]); a new header replaces it.  Then
//! [`apply`] (the caller stops the audio) masks interrupts, re-checks the staged CRC and both
//! checks, erases only the sectors the image covers, programs it through the boot ROM's FlexSPI
//! NOR API (configured from the boot FCB, copied at start-up by [`capture_boot_header`]),
//! CRC-checks the NOR against the header and answers the host; the caller resets the chip on
//! success and, on a failure, stays up serving USB so the update can be sent again (after a
//! failed erase, program or verify the NOR holds no bootable image).  A power cut between the
//! erase and the end of the program leaves no bootable image: recover with the debugger
//! (`tools/flash_rt1176.py`) or the ROM's serial downloader (J803).  A header or image the host
//! stops sending for [`RX_TIMEOUT_US`] is dropped (`TIMEOUT`).
//!
//! Replies are raw packets ahead of the log data (`imxrt_log::send_raw`): `\0OSRF:<text>\0`
//! (READY, TOOBIG, CRCFAIL <crc>, REFUSED <code>, RECEIVED, TIMEOUT, FLASH OK <crc>,
//! FLASH ERR <step> <status>; the rack app adds WAITING <seconds>, CONFIRMED, CANCELLED,
//! EXPIRED, REPLACED around its confirmation, `profiles/rt1176_rack_app/src/staged.rs`).
//!
//! Compressed updates (`osrf_board_rt1176::zimage`, for images bigger than the staging
//! buffer): a 24-byte header, `b"OSRFUPD2"`, the compressed length and CRC-32, the image's length
//! and CRC-32; the same replies.  The compressed bytes are staged (in OCRAM2 at most
//! [`STAGE_Z_BYTES`]: the top of OCRAM2 holds the inflater, [`WORK_ADDR`], which stays there when
//! the SDRAM stages), their CRC checked (`CRCFAIL`), then a
//! full inflate (stepped as above, `zimage::Verify`) checks the image's length, CRC and
//! `check_image` (and the boot FCB) before `RECEIVED`, or `REFUSED <step << 16 | reason>` (step 10: the stream, `zimage::Bad`; 2 and 9
//! as above) with nothing written.  [`apply`] does it all again, then erases and programs while
//! inflating a second time, and reads back against the image's CRC (`zimage::install`).
//!
//! Per DUAL_CORE_PLAN DC3 flash writes belong to the control side; on this single-core bring-up
//! the audio is stopped for the whole write instead.

use core::cell::RefCell;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

use critical_section::Mutex;
use osrf_board_rt1176::image;
use osrf_board_rt1176::romapi::{self, Nor, NorConfig};
use osrf_board_rt1176::zimage::{self, Hdr, Header2, HeaderBuf};

/// The staging buffer: OCRAM2, above everything the linker places (the `.uninit` DMA buffers sit
/// at the start of OCRAM1) and away from the low OCRAM1 the boot ROM works in.
const STAGE_ADDR: usize = 0x202C_0000;
/// OCRAM2's size: the largest image this path takes.
pub const STAGE_BYTES: usize = 512 * 1024;

/// The compressed path's inflater state and window (`zimage::Work`): the top of OCRAM2, above
/// the most a compressed image may stage ([`STAGE_Z_BYTES`]).  Used only by the compressed path,
/// so a plain image may still fill all of OCRAM2.
const WORK_ADDR: usize = STAGE_ADDR + STAGE_BYTES - WORK_RESERVED;
const WORK_RESERVED: usize = zimage::WORK_BYTES.div_ceil(4096) * 4096;
/// The longest compressed image this path stages.
pub const STAGE_Z_BYTES: usize = STAGE_BYTES - WORK_RESERVED;
const _: () = assert!(WORK_ADDR % 8 == 0 && WORK_ADDR + zimage::WORK_BYTES <= STAGE_ADDR + STAGE_BYTES);
const _: () = assert!(STAGE_ADDR + STAGE_Z_BYTES <= WORK_ADDR);
// tools/rt1176_update.py's STAGE_Z_BYTES
const _: () = assert!(STAGE_Z_BYTES == 460 * 1024);
/// The largest image any staging takes, plain or inflated: the NOR from 0 to here is the
/// image's; the rack's settings store lives far above it (`osrf_persist`, from 0x7C_0000: the
/// rack app asserts it).
pub const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;

/// Whether the unsigned `OSRFUPD1`/`OSRFUPD2` formats are taken ([`refuse_legacy`]).
static LEGACY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
/// `REFUSED` for a legacy header in a build that refuses them (step 11, reason 1).
pub const LEGACY_REFUSED: u32 = 11 << 16 | 1;

/// From now on refuse the unsigned legacy formats (`REFUSED 000b0001`, nothing staged): the
/// VisionCB rack's product builds, which update through signed packages only
/// (docs/FIRMWARE_UPDATE_PACKAGES.md Q8, decided 2026-10-27; the 134-baud serial downloader
/// stays the service path).  Development builds (`unattended-update`) keep taking them.
#[allow(dead_code)]
pub fn refuse_legacy() {
    LEGACY.store(false, Relaxed);
}

/// The address this image is linked to run from: its tag's (`__osrf_image_tag`, build.rs) less
/// the tag's offset.  0x3000_0000 for the bring-up app; slot A's (0x3002_0000,
/// `osrf_board_rt1176::slots::LINK_BASE`) for the A/B rack, whose images all link there.  A new
/// image must be linked for the same address (`image::check_image_at`).
pub fn image_base() -> u32 {
    extern "C" {
        static __osrf_image_tag: u8;
    }
    // SAFETY: only the symbol's address is taken
    (unsafe { core::ptr::addr_of!(__osrf_image_tag) } as u32).wrapping_sub(image::TAG_OFFSET as u32)
}

/// The NOR offset an image is written at: the running image's own (in place, the bring-up app)
/// until [`set_target`] names another (the A/B rack: the slot not running).
static TARGET: AtomicU32 = AtomicU32::new(u32::MAX);

/// The largest image [`set_target`]'s place takes (bytes; `u32::MAX`: [`MAX_IMAGE_BYTES`]).
static TARGET_MAX: AtomicU32 = AtomicU32::new(u32::MAX);

/// Write images at this NOR offset from now on, at most `max` bytes (the A/B rack's inactive
/// slot); a longer image is refused at `apply` (step 1).
#[allow(dead_code)]
pub fn set_target(offset: u32, max: u32) {
    TARGET_MAX.store(max, Relaxed);
    TARGET.store(offset, Relaxed);
}

fn too_big(len: usize) -> bool {
    len as u64 > TARGET_MAX.load(Relaxed) as u64
}

fn target() -> u32 {
    match TARGET.load(Relaxed) {
        u32::MAX => image_base() - image::FLASH_BASE,
        t => t,
    }
}

/// The FCB the chip booted with (for a caller that writes the NOR itself: the rack's package).
#[allow(dead_code)]
pub fn boot_fcb() -> NorConfig {
    critical_section::with(|cs| BOOT.borrow(cs).borrow().fcb.clone())
}

/// The running image's tag (board name and length).
#[allow(dead_code)]
pub fn boot_tag() -> [u8; image::TAG_BYTES] {
    critical_section::with(|cs| BOOT.borrow(cs).borrow().tag)
}

/// The SDRAM staging buffer ([`use_sdram`]): its address and size, 0 while there is none.
static SDRAM_ADDR: AtomicUsize = AtomicUsize::new(0);
static SDRAM_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Stage from now on in the SDRAM at `addr`, `bytes` long (at most [`MAX_IMAGE_BYTES`] are used),
/// instead of OCRAM2: the rack app, once its SDRAM passed its boot test and this core's window
/// onto it is open (Normal, not cacheable: nothing to clean or invalidate).  A transfer already
/// under way keeps the buffer its header took.
#[allow(dead_code)]
pub fn use_sdram(addr: usize, bytes: usize) {
    assert!(addr % 8 == 0 && bytes >= STAGE_BYTES);
    SDRAM_BYTES.store(bytes.min(MAX_IMAGE_BYTES), Relaxed);
    SDRAM_ADDR.store(addr, Relaxed);
}

/// Where a header arriving now stages: (address, the largest plain image, the largest
/// compressed stream).
fn stage_for_header() -> (usize, usize, usize) {
    match SDRAM_ADDR.load(Relaxed) {
        0 => (STAGE_ADDR, STAGE_BYTES, STAGE_Z_BYTES),
        a => {
            let n = SDRAM_BYTES.load(Relaxed);
            (a, n, n)
        }
    }
}

const SECTOR: u32 = image::SECTOR_BYTES;
const PAGE: usize = image::PAGE_BYTES as usize;
/// A header or image transfer with no bytes for this long is dropped.
pub const RX_TIMEOUT_US: u32 = 3_000_000;
/// [`check_step`]'s step sizes: staged bytes CRC-checked, compressed bytes inflated, inflated
/// bytes CRC-checked.  Small: the rack's USB task runs a step per pass on the encoder's
/// executor, and the radio port's ring (12 words, 384 us) underran with 1 KiB CRC steps (66 us
/// from OCRAM2, 119 us from the SDRAM: 2-4 underruns and hundreds of blocks concealed at the
/// pack per upload, measured 2026-10-27).
const CRC_STEP: usize = 256;
const INFLATE_IN_STEP: usize = 64;
const INFLATE_OUT_STEP: usize = 256;

/// Bumped each time a new transfer takes the staging buffer (OCRAM2): this updater's header
/// taken, or (the rack app) the panel updater's, which shares the buffer.  Whatever was staged
/// before is gone from then on.
pub static STAGE_GEN: AtomicU32 = AtomicU32::new(0);

/// Where [`apply`] is, for a caller that shows it (the rack app: the front panel's Updating
/// screen through the M4): `fn(step, done, total)` with `osrf_rt1176_ipc::confirm::step`'s
/// values, called with interrupts masked (plain stores only).  0: none.
static PROGRESS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// [`apply`]'s progress steps (`osrf_rt1176_ipc::confirm::step`).
pub mod step {
    pub const CHECK: u32 = 1;
    pub const ERASE: u32 = 2;
    pub const WRITE: u32 = 3;
    pub const VERIFY: u32 = 4;
}
/// Progress reports at most every this many bytes.
const PROGRESS_BYTES: usize = 16 * 1024;

/// Set [`apply`]'s progress callback.
#[allow(dead_code)]
pub fn set_progress(f: fn(u32, u32, u32)) {
    PROGRESS.store(f as usize, Relaxed);
}

fn progress(step: u32, done: usize, total: usize) {
    let f = PROGRESS.load(Relaxed);
    if f != 0 {
        // SAFETY: only set_progress stores here, a `fn(u32, u32, u32)`
        let f: fn(u32, u32, u32) = unsafe { core::mem::transmute::<usize, fn(u32, u32, u32)>(f) };
        f(step, done as u32, total as u32);
    }
}

/// The NOR through `zimage::install`, reporting [`progress`] as pages go by.
struct Reporting<'a> {
    nor: &'a mut Nor,
    total: usize,
    /// The image's NOR offset ([`target`]): `zimage::install` writes from 0.
    at: u32,
}
impl zimage::Flash for Reporting<'_> {
    fn erase(&mut self, offset: u32, len: u32) -> Result<(), i32> {
        progress(step::ERASE, 0, len as usize);
        self.nor.erase(self.at + offset, len)
    }
    fn program_page(&mut self, offset: u32, page: &[u32; PAGE / 4]) -> Result<(), i32> {
        if offset as usize % PROGRESS_BYTES == 0 {
            progress(step::WRITE, offset as usize, self.total);
        }
        self.nor.program_page(self.at + offset, page)
    }
    fn read(&mut self, offset: u32, buf: &mut [u32; PAGE / 4]) -> Result<(), i32> {
        if offset as usize % PROGRESS_BYTES == 0 {
            progress(step::VERIFY, offset as usize, self.total);
        }
        self.nor.read(self.at + offset, buf)
    }
}

/// A transfer arriving: (bytes taken, of how many), for a progress display.
#[allow(dead_code)]
pub fn receiving() -> Option<(usize, usize)> {
    critical_section::with(|cs| match &*STATE.borrow(cs).borrow() {
        State::Data { len, got, .. } => Some((*got, *len)),
        _ => None,
    })
}

/// A received image's check running: (progress, of how much) in bytes (a compressed image's
/// staged bytes count twice: their CRC, then the inflate).
#[allow(dead_code)]
pub fn checking() -> Option<(usize, usize)> {
    critical_section::with(|cs| match &*STATE.borrow(cs).borrow() {
        State::Checking { len, z, check, .. } => {
            let total = if z.is_some() { 2 * *len } else { *len };
            Some(match check {
                Check::Crc { at, .. } => (*at, total),
                Check::Inflate(v) => (*len + v.input_done(), total),
            })
        }
        _ => None,
    })
}

#[derive(Clone, Copy)]
enum Check {
    /// The staged bytes' CRC, `at` of them so far.
    Crc { at: usize, have: u32 },
    /// A compressed image's inflate check.
    Inflate(zimage::Verify),
}

enum State {
    /// Collecting the header (16 bytes, or 24 for `b"OSRFUPD2"`).
    Header(HeaderBuf),
    /// Receiving `len` bytes into the buffer at `at`, `got` so far (compressed: `z` the header);
    /// `copy_us` the longest copy of one call's bytes into it.
    Data { at: usize, len: usize, crc: u32, got: usize, z: Option<Header2>, copy_us: u32 },
    /// All of it in: [`check_step`] runs the receive-time checks; host bytes are dropped.
    Checking { at: usize, len: usize, crc: u32, z: Option<Header2>, check: Check, started: u32, steps: u32, longest: u32, copy_us: u32 },
    /// Checked: waiting for the caller to [`apply`] it.  `next` collects a new header, which
    /// replaces it; once `locked` (the caller is about to apply it) host bytes are dropped.
    Ready { at: usize, len: usize, crc: u32, z: Option<Header2>, next: HeaderBuf, locked: bool },
}

const IDLE: State = State::Header(HeaderBuf::new());

static STATE: Mutex<RefCell<State>> = Mutex::new(RefCell::new(IDLE));
/// When the host's last bytes came (GPT1 us).
static LAST_RX_US: Mutex<core::cell::Cell<u32>> = Mutex::new(core::cell::Cell::new(0));

/// The FCB and image tag of the image the chip booted (0x3000_0400, 0x3000_0600).
struct BootHeader {
    fcb: NorConfig,
    tag: [u8; image::TAG_BYTES],
}

static BOOT: Mutex<RefCell<BootHeader>> =
    Mutex::new(RefCell::new(BootHeader { fcb: NorConfig([0; 512]), tag: [0; image::TAG_BYTES] }));

/// Copy the boot FCB and tag out of the NOR (AHB reads), before anything can write it: main,
/// before the host's bytes are taken.
pub fn capture_boot_header() {
    critical_section::with(|cs| {
        let mut b = BOOT.borrow(cs).borrow_mut();
        for (i, v) in b.fcb.0.iter_mut().enumerate() {
            // SAFETY: the boot NOR's AHB window, the FCB this firmware booted with
            *v = unsafe { core::ptr::read_volatile((romapi::FLEXSPI1_AMBA_BASE as usize + image::FCB_OFFSET + i) as *const u8) };
        }
        for (i, v) in b.tag.iter_mut().enumerate() {
            // SAFETY: as above, the image tag
            *v = unsafe { core::ptr::read_volatile((image_base() as usize + image::TAG_OFFSET + i) as *const u8) };
        }
    });
}

/// The staged image may be written: the image's checks (step 2) and the boot FCB's (step 9),
/// the status being `image::Reject::code`.
fn check_staged(at: usize, len: usize) -> Result<(), Failed> {
    critical_section::with(|cs| {
        let b = BOOT.borrow(cs).borrow();
        image::check_image_at(staged(at, len), &b.tag, image_base()).map_err(|r| Failed(2, r.code() as i32))?;
        image::check_fcb(&b.fcb.0).map_err(|r| Failed(9, r.code() as i32))
    })
}

/// The compressed path's work area, zeroed.
fn work() -> &'static mut zimage::Work {
    // SAFETY: OCRAM2's top WORK_RESERVED bytes, 8-aligned (asserted), used by nothing else: the
    // compressed path stages below them, and one caller at a time uses them (the receive-time
    // check, `check_step`, while no host bytes are taken; `apply` with interrupts masked)
    let w = unsafe { zimage::Work::from_zeroed(WORK_ADDR as *mut u8) };
    w.set_base(image_base());
    w
}

/// The boot FCB passes (step 9), for the compressed path's receive-time check.
fn check_boot_fcb() -> Result<(), Failed> {
    critical_section::with(|cs| image::check_fcb(&BOOT.borrow(cs).borrow().fcb.0).map_err(|r| Failed(9, r.code() as i32)))
}

/// A reply to the host (`\0OSRF:<text>\0`, module comment).
/// `imxrt_log::send_raw` holds one packet at a time: a reply that finds one still queued
/// waits here (and goes out from [`flush_replies`], which the logger's poll calls), so two
/// replies in a row (`RECEIVED`, `WAITING`) both reach the host.  Full: the newest waiting one
/// gives way.
pub fn reply(text: &[u8]) {
    let mut p = [0u8; 64];
    let n = text.len().min(64 - 7);
    p[1..6].copy_from_slice(b"OSRF:");
    p[6..6 + n].copy_from_slice(&text[..n]);
    // p[0] and p[6 + n] stay 0: the frame delimiters
    critical_section::with(|cs| {
        let mut q = REPLIES.borrow_ref_mut(cs);
        if q.n == 0 && imxrt_log::send_raw(&p[..7 + n]) {
            return;
        }
        let at = (q.head + q.n.min(REPLY_SLOTS - 1)) % REPLY_SLOTS;
        q.lines[at] = (p, 7 + n);
        q.n = (q.n + 1).min(REPLY_SLOTS);
    });
}

/// Replies that waited for the logger ([`reply`]), out as it takes them: after each poll.
pub fn flush_replies() {
    critical_section::with(|cs| {
        let mut q = REPLIES.borrow_ref_mut(cs);
        while q.n > 0 {
            let (p, n) = q.lines[q.head];
            if !imxrt_log::send_raw(&p[..n]) {
                break;
            }
            q.head = (q.head + 1) % REPLY_SLOTS;
            q.n -= 1;
        }
    });
}

const REPLY_SLOTS: usize = 4;
struct Replies {
    lines: [([u8; 64], usize); REPLY_SLOTS],
    head: usize,
    n: usize,
}
static REPLIES: Mutex<RefCell<Replies>> = Mutex::new(RefCell::new(Replies { lines: [([0; 64], 0); REPLY_SLOTS], head: 0, n: 0 }));

/// [`reply`] with ` <v as 8 hex digits>` after `prefix`.
pub fn reply_hex(prefix: &[u8], v: u32) {
    let mut t = [0u8; 48];
    let n = prefix.len().min(38);
    t[..n].copy_from_slice(&prefix[..n]);
    t[n] = b' ';
    for i in 0..8 {
        let d = ((v >> (28 - 4 * i)) & 0xF) as u8;
        t[n + 1 + i] = if d < 10 { b'0' + d } else { b'a' + d - 10 };
    }
    reply(&t[..n + 9]);
}

/// The CDC receive sink (`imxrt_log::set_host_rx`), called from the logger's poll.  Only moves
/// bytes (a USB packet at a time); the checks run in [`check_step`].
pub fn on_host_bytes(mut data: &[u8]) {
    critical_section::with(|cs| {
        LAST_RX_US.borrow(cs).set(crate::time::now_us());
        let mut st = STATE.borrow(cs).borrow_mut();
        while !data.is_empty() {
            match &mut *st {
                State::Header(h) | State::Ready { next: h, locked: false, .. } => {
                    let (at, plain_max, z_max) = stage_for_header();
                    let (took, hdr) = h.push(data, z_max);
                    data = &data[took..];
                    let start = match hdr {
                        None => None,
                        // a product build takes signed packages only (Q8, 2026-10-27)
                        Some(_) if !LEGACY.load(Relaxed) => {
                            reply_hex(b"REFUSED", LEGACY_REFUSED);
                            None
                        }
                        Some(Hdr::Plain { len, crc }) if (0x2000..=plain_max).contains(&len) => Some(State::Data { at, len, crc, got: 0, z: None, copy_us: 0 }),
                        Some(Hdr::Plain { .. }) | Some(Hdr::Z(None)) => {
                            reply(b"TOOBIG");
                            None
                        }
                        Some(Hdr::Z(Some(h))) => Some(State::Data { at, len: h.zlen, crc: h.zcrc, got: 0, z: Some(h), copy_us: 0 }),
                    };
                    if let Some(next) = start {
                        // a staged image waiting is replaced: its bytes are overwritten from here
                        *st = next;
                        STAGE_GEN.fetch_add(1, Relaxed);
                        reply(b"READY");
                    }
                }
                State::Data { at, len, crc, got, z, copy_us } => {
                    let take = (*len - *got).min(data.len());
                    let t0 = crate::time::now_us();
                    // SAFETY: the staging buffer its header took (`stage_for_header`: OCRAM2, or
                    // the SDRAM through this core's uncached window), `got + take <= len`, at
                    // most its size
                    unsafe {
                        core::ptr::copy_nonoverlapping(data.as_ptr(), (*at as *mut u8).add(*got), take);
                    }
                    *copy_us = (*copy_us).max(crate::time::now_us().wrapping_sub(t0));
                    *got += take;
                    data = &data[take..];
                    if *got == *len {
                        let (at, len, crc, z, copy_us) = (*at, *len, *crc, *z, *copy_us);
                        let started = crate::time::now_us();
                        let check = Check::Crc { at: 0, have: 0 };
                        *st = State::Checking { at, len, crc, z, check, started, steps: 0, longest: 0, copy_us };
                    }
                }
                // a complete image is being checked, or is about to be written: anything more
                // is dropped
                State::Checking { .. } | State::Ready { locked: true, .. } => data = &[],
            }
        }
    });
}

/// How a receive-time check ended ([`check_step`]).
pub enum Checked {
    /// Passed (`RECEIVED` sent): `pending` has it.  The time it took and its longest step (us),
    /// the longest copy of received bytes into the buffer (us), and whether it is the SDRAM.
    Passed {
        len: usize,
        crc: u32,
        us: u32,
        longest_us: u32,
        steps: u32,
        #[allow(dead_code)]
        copy_us: u32,
        #[allow(dead_code)]
        sdram: bool,
    },
    /// Refused (`CRCFAIL` or `REFUSED` sent), dropped: the step and status as [`Failed`].
    Refused(Failed),
}

/// Run the receive-time checks of a fully received image for about `budget_us` (at least one
/// step), with interrupts on; the caller's loop calls it again until it returns a verdict.
/// `None` while checking (or with nothing to check).
pub fn check_step(budget_us: u32) -> Option<Checked> {
    let t0 = crate::time::now_us();
    let (at, len, crc, z, mut check, started, mut steps, mut longest, copy_us) = critical_section::with(|cs| match &*STATE.borrow(cs).borrow() {
        State::Checking { at, len, crc, z, check, started, steps, longest, copy_us } => Some((*at, *len, *crc, *z, *check, *started, *steps, *longest, *copy_us)),
        _ => None,
    })?;
    let tag = critical_section::with(|cs| BOOT.borrow(cs).borrow().tag);
    let mut verdict = None;
    loop {
        let s0 = crate::time::now_us();
        match &mut check {
            Check::Crc { at: done, have } => {
                let n = CRC_STEP.min(len - *done);
                // copied out first: the ROM's CRC reads a byte at a time, and the SDRAM is
                // uncached (a bus access per read); measured 2026-10-27, a 1 KiB step took
                // 276 us in place and 119 us copied
                let mut buf = [0u8; CRC_STEP];
                buf[..n].copy_from_slice(&staged(at, len)[*done..*done + n]);
                *have = romapi::crc32_update(*have, &buf[..n]);
                *done += n;
                if *done == len {
                    if *have != crc {
                        verdict = Some(Err(Failed(1, *have as i32)));
                    } else if z.is_none() {
                        verdict = Some(check_staged(at, len));
                    } else {
                        // the work area, zeroed once here (a plain image may have filled it)
                        let _ = work();
                        check = Check::Inflate(zimage::Verify::new());
                    }
                }
            }
            Check::Inflate(v) => {
                let h = z.expect("inflate check of a compressed image");
                // SAFETY: as `work`, zeroed when this check began; this check is its only user
                let w = unsafe { &mut *(WORK_ADDR as *mut zimage::Work) };
                if let Some(r) = v.step(staged(at, h.zlen), &h, w, &tag, INFLATE_IN_STEP, INFLATE_OUT_STEP) {
                    verdict = Some(r.map_err(|zimage::Fail(s, st)| Failed(s, st)).and_then(|()| check_boot_fcb()));
                }
            }
        }
        steps += 1;
        let now = crate::time::now_us();
        longest = longest.max(now.wrapping_sub(s0));
        if verdict.is_some() || now.wrapping_sub(t0) >= budget_us {
            break;
        }
    }
    critical_section::with(|cs| {
        let mut st = STATE.borrow(cs).borrow_mut();
        let State::Checking { check: c, steps: n, longest: l, .. } = &mut *st else { return None };
        let Some(v) = verdict else {
            (*c, *n, *l) = (check, steps, longest);
            return None;
        };
        Some(match v {
            Ok(()) => {
                *st = State::Ready { at, len, crc, z, next: HeaderBuf::new(), locked: false };
                reply(b"RECEIVED");
                let us = crate::time::now_us().wrapping_sub(started);
                Checked::Passed { len, crc, us, longest_us: longest, steps, copy_us, sdram: at != STAGE_ADDR }
            }
            Err(Failed(1, have)) => {
                *st = IDLE;
                reply_hex(b"CRCFAIL", have as u32);
                Checked::Refused(Failed(1, have))
            }
            Err(Failed(step, why)) => {
                *st = IDLE;
                reply_hex(b"REFUSED", (step << 16) | why as u32);
                Checked::Refused(Failed(step, why))
            }
        })
    })
}

fn staged(at: usize, len: usize) -> &'static [u8] {
    // SAFETY: the staging buffer a header took (OCRAM2, or the SDRAM through this core's
    // uncached window), written only by `on_host_bytes`, `len` at most its size
    unsafe { core::slice::from_raw_parts(at as *const u8, len) }
}

/// Drop a header or image the host stopped sending ([`RX_TIMEOUT_US`]); the main loop's.
/// Returns the bytes dropped when it did.
pub fn poll_timeout() -> Option<usize> {
    let now = crate::time::now_us();
    critical_section::with(|cs| {
        let mut st = STATE.borrow(cs).borrow_mut();
        let got = match &mut *st {
            State::Header(h) if h.len() == 0 => return None,
            State::Checking { .. } | State::Ready { locked: true, .. } => return None,
            // part of a new header after a staged image: that part dropped, the image kept
            State::Ready { next, .. } => {
                if next.len() > 0 && now.wrapping_sub(LAST_RX_US.borrow(cs).get()) > RX_TIMEOUT_US {
                    *next = HeaderBuf::new();
                }
                return None;
            }
            State::Header(h) => h.len(),
            State::Data { got, z, .. } => (if z.is_some() { zimage::HEADER2_BYTES } else { 16 }) + *got,
        };
        if now.wrapping_sub(LAST_RX_US.borrow(cs).get()) <= RX_TIMEOUT_US {
            return None;
        }
        *st = IDLE;
        reply(b"TIMEOUT");
        Some(got)
    })
}

/// Back to waiting for a header (after a failed write: the update can be sent again).
pub fn restart() {
    critical_section::with(|cs| {
        *STATE.borrow(cs).borrow_mut() = IDLE;
        LAST_RX_US.borrow(cs).set(crate::time::now_us());
    });
}

/// No update in progress (nothing received past a header's first byte, nothing staged).
pub fn idle() -> bool {
    critical_section::with(|cs| matches!(&*STATE.borrow(cs).borrow(), State::Header(h) if h.len() == 0))
}

/// The host stream is this updater's: its magic matched, an image is arriving, being checked or
/// about to be written (the rack's Pico panel updater shares the stream:
/// `osrf_rt1176_ipc::panel::dispatch`).  A checked image waiting does not hold the stream: a new
/// header of either updater replaces it.
#[allow(dead_code)]
pub fn claimed() -> bool {
    critical_section::with(|cs| match &*STATE.borrow(cs).borrow() {
        // the buffer holds 8 bytes or more only once they are one of the two magics
        State::Header(h) | State::Ready { next: h, locked: false, .. } => h.len() >= 8,
        State::Data { .. } | State::Checking { .. } | State::Ready { locked: true, .. } => true,
    })
}

/// A staged, checked image waiting to be written, if one is.
pub fn pending() -> Option<(usize, u32)> {
    critical_section::with(|cs| match &*STATE.borrow(cs).borrow() {
        State::Ready { len, crc, .. } => Some((*len, *crc)),
        _ => None,
    })
}

/// The staged image `(len, crc)` is to be written: host bytes are dropped from now on, so no new
/// header can replace it.  False if it is no longer the one waiting.
#[allow(dead_code)]
pub fn lock_waiting(len: usize, crc: u32) -> bool {
    critical_section::with(|cs| match &mut *STATE.borrow(cs).borrow_mut() {
        State::Ready { len: l, crc: c, locked, .. } if (*l, *c) == (len, crc) => {
            *locked = true;
            true
        }
        _ => false,
    })
}

/// Drop a staged image waiting to be written (cancelled, expired, or the buffer taken by the
/// panel updater); true if there was one.  A partly collected new header goes with it.
#[allow(dead_code)]
pub fn drop_waiting() -> bool {
    critical_section::with(|cs| {
        let mut st = STATE.borrow(cs).borrow_mut();
        let was = matches!(&*st, State::Ready { locked: false, .. });
        if was {
            *st = IDLE;
        }
        was
    })
}

/// Why `apply` stopped: the step (1 staged CRC, 2 image check, 3 init, 4 LUT, 5 erase,
/// 6 program, 7 verify, 9 the boot FCB's check, 10 a compressed stream's check) and the ROM
/// status (0 for our own checks; the `image::Reject` code for steps 2 and 9, `zimage::Bad`'s
/// for 10; step 6 with status 0: a compressed image's second inflate failed).  Steps 5-7 leave
/// the NOR without a bootable image.
pub struct Failed(pub u32, pub i32);

/// Write the staged image to the NOR (module comment).  The caller has stopped the audio; this
/// masks interrupts for the whole write.  On success the NOR holds the image and its CRC-32.
pub fn apply(len: usize, crc: u32) -> Result<u32, Failed> {
    cortex_m::interrupt::disable();
    let (at, z) = critical_section::with(|cs| match &*STATE.borrow(cs).borrow() {
        State::Ready { at, len: l, crc: c, z, .. } if (*l, *c) == (len, crc) => Ok((*at, *z)),
        _ => Err(Failed(1, 0)),
    })?;
    if let Some(h) = z {
        if too_big(h.len) {
            return Err(Failed(1, 3));
        }
        return apply_z(at, &h);
    }
    if too_big(len) {
        return Err(Failed(1, 3));
    }
    let img = staged(at, len);
    progress(step::CHECK, 0, 0);
    if romapi::crc32_update(0, img) != crc {
        return Err(Failed(1, 0));
    }
    check_staged(at, len)?;
    // the FCB this firmware booted with (copied at start-up, `capture_boot_header`), not the
    // new image's: it is the one known to work with this NOR, and check_staged has checked it
    let fcb = critical_section::with(|cs| BOOT.borrow(cs).borrow().fcb.clone());
    let mut nor = Nor::init(&fcb).map_err(|s| Failed(3, s))?;
    nor.enable_writes().map_err(|s| Failed(4, s))?;
    let erase_len = (len as u32).div_ceil(SECTOR) * SECTOR;
    progress(step::ERASE, 0, erase_len as usize);
    let at0 = target();
    nor.erase(at0, erase_len).map_err(|s| Failed(5, s))?;
    // check_fcb: the boot FCB's pageSize is 256
    let page = PAGE;
    let mut buf = [0u32; 64];
    let mut off = 0usize;
    while off < len {
        let n = page.min(len - off);
        // SAFETY: `buf` is 64 words = 256 bytes, viewed as bytes for the page copy
        let bytes: &mut [u8; 256] = unsafe { &mut *(buf.as_mut_ptr() as *mut [u8; 256]) };
        bytes[..page].fill(0xFF);
        bytes[..n].copy_from_slice(&img[off..off + n]);
        if off % PROGRESS_BYTES == 0 {
            progress(step::WRITE, off, len);
        }
        nor.program_page(at0 + off as u32, &buf[..page / 4]).map_err(|s| Failed(6, s))?;
        off += page;
    }
    // verify through the ROM's reads (IP commands, so no stale AHB prefetch data)
    let mut got = 0u32;
    let mut off = 0usize;
    while off < len {
        let n = 256.min(len - off);
        if off % PROGRESS_BYTES == 0 {
            progress(step::VERIFY, off, len);
        }
        nor.read(at0 + off as u32, &mut buf).map_err(|s| Failed(7, s))?;
        // SAFETY: plain words as bytes
        let bytes = unsafe { core::slice::from_raw_parts(buf.as_ptr() as *const u8, n) };
        got = romapi::crc32_update(got, bytes);
        off += n;
    }
    nor.clear_cache();
    if got != crc {
        return Err(Failed(7, 0));
    }
    Ok(got)
}

/// [`apply`] for a compressed image (`zimage::install`: the staged CRC, the full inflate check
/// and the boot FCB's before the NOR is opened, then erase, program while inflating, read-back
/// against the image's CRC).
fn apply_z(at: usize, h: &Header2) -> Result<u32, Failed> {
    let (fcb, tag) = critical_section::with(|cs| {
        let b = BOOT.borrow(cs).borrow();
        (b.fcb.clone(), b.tag)
    });
    let mut opened: Option<Nor> = None;
    let (slot, boot_fcb) = (&mut opened, &fcb);
    progress(step::CHECK, 0, 0);
    let total = h.len;
    let r = zimage::install(staged(at, h.zlen), h, work(), &tag, &fcb.0, move || {
        // the boot FCB (as `apply`'s), checked by `install` before this runs
        let mut nor = Nor::init(boot_fcb).map_err(|s| zimage::Fail(3, s))?;
        nor.enable_writes().map_err(|s| zimage::Fail(4, s))?;
        Ok(Reporting { nor: slot.insert(nor), total, at: target() })
    });
    if let Some(nor) = opened.as_mut() {
        nor.clear_cache();
    }
    r.map_err(|zimage::Fail(s, st)| Failed(s, st))
}

/// Report the result of [`apply`] to the host.
pub fn report(r: &Result<u32, Failed>) {
    match r {
        Ok(crc) => reply_hex(b"FLASH OK", *crc),
        Err(Failed(step, status)) => {
            let mut t = *b"FLASH ERR ss";
            let n = if *step >= 10 {
                t[10] = b'0' + (*step / 10 % 10) as u8;
                t[11] = b'0' + (*step % 10) as u8;
                12
            } else {
                t[10] = b'0' + (*step as u8 % 10);
                11
            };
            reply_hex(&t[..n], *status as u32);
        }
    }
}

/// Let the M7's SYSRESETREQ reset the system: pyOCD's RT1170 target sets SRC SRMR bits 13:12 to
/// "reset nothing" on connect, and the setting outlives a system reset [measured 2026-10-15:
/// the ROM's `runBootloader`, which ends in SYSRESETREQ, then sat waiting].
fn allow_sysresetreq() {
    const SRC_SRMR: *mut u32 = 0x40C0_4004 as *mut u32;
    // SAFETY: SRC's reset-mode register; we are about to reset anyway
    unsafe { core::ptr::write_volatile(SRC_SRMR, core::ptr::read_volatile(SRC_SRMR) & !(3 << 12)) };
}

/// A system reset (SYSRESETREQ, [`allow_sysresetreq`]).  The boot ROM then boots the NOR's image,
/// unless a debugger holds the debug port powered (it then waits in the ROM).
pub fn reset() -> ! {
    allow_sysresetreq();
    cortex_m::peripheral::SCB::sys_reset()
}

/// Leave for the boot ROM's serial downloader (NXP SDP) on USB, for recovery with NXP's tools
/// (`romapi::BOOTLOADER_SERIAL_DOWNLOADER`).  The ROM keeps the argument in SRC GPR4 (seen
/// holding 0xEB10_0000) and resets; the next boot serves the serial downloader.
pub fn serial_downloader() -> ! {
    cortex_m::interrupt::disable();
    allow_sysresetreq();
    // SAFETY: we leave the application
    unsafe { romapi::run_bootloader(romapi::BOOTLOADER_SERIAL_DOWNLOADER) }
}
