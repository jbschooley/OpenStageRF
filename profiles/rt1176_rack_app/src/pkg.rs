// SPDX-License-Identifier: AGPL-3.0-or-later
//! The signed one-file firmware package, `OSRFPKG1`, phase A (docs/FIRMWARE_UPDATE_PACKAGES.md;
//! `fw-update`).  Main and panel are applied; radio, I/O module and pack entries are parsed,
//! checked and reported, not applied.
//!
//! **Upload and check, audio running.**  The host (`tools/osrf_pkg.py send`) sends the FU1
//! header form, `b"OSRFPKG1"`, the container's length and CRC-32, and after `READY` the
//! container.  It stages whole in the SDRAM ([`ipc::RACK_UPDATE_SDRAM_ADDR`], up to
//! [`MAX_PACKAGE`]; a rack whose SDRAM failed answers `TOOBIG`).  [`check_step`] then checks it a
//! piece at a time from the USB task (`staged.rs`'s 20 us budget a pass, as the rack image's):
//! the transfer CRC, the head (`osrf_fw_package::format::parse`, fail closed), the signer among
//! the compiled-in keys, the Ed25519 signature over the manifest (stepped), every payload's
//! SHA-256, then this rack's own rules ([`plan`]): the rack board, the main image's checks
//! (`image::check_image` against the running tag), the panel `.osp` header, the package's
//! `requires` and `min_running_main`.  Only then `PKG STAGED`; a refusal is `PKG REFUSED <code>`
//! (`osrf_fw_package::check::Fail::code`, or this module's codes `0x6xx`..`0xAxx`) with nothing
//! written.  Entries the target already runs (same version and image hash: the main's own,
//! hashed from the NOR at boot; the panel's, as it reports it, `osrf_panel::system::Ident`) are
//! `same`; a package with nothing to apply is answered `PKG SAME` and dropped.
//!
//! **Confirmation.**  As any staged update (FU16, `staged.rs`): the front panel or the
//! password-protected control API; `unattended-update` builds apply at once.
//!
//! **Apply** ([`apply`], interrupts masked, audio stopped by `main`): the whole check again from
//! the SDRAM; then the package's head and the payloads applied after a reset (the panel's) go to
//! the NOR staging area ([`NOR_STAGING`], docs §5), read back, and a journal record (`BEGIN`) is
//! written ([`JOURNAL`]); then the main image is written in place at 0 as the rack image
//! updater writes it (single slot: A/B is phase B), read back against its SHA-256; `PKG RESET`,
//! and the chip resets.  The SDRAM does not keep data across a reset (no refresh while the chip
//! resets, and the boot test writes it), so what the new main needs lives in the NOR.
//!
//! **Parts, after the reset** ([`pending_parts`], [`run_parts`]): the new main finds the journal
//! open, keeps the radio off, checks the staged head's signature and the panel payload's hash
//! again (from the NOR) and that the image it runs is the package's main, copies the `.osp` to
//! OCRAM2 and gives it to the M4's panel job (`pico_update`), records `TRY` before and
//! `DONE`/`FAILED` after, and resets once more; that boot brings audio back.  Three `TRY`s
//! without an outcome close the journal as failed.
//!
//! Seams for phase B: the first stage, A/B slots and confirm-or-revert replace [`apply`]'s
//! in-place main write; radio, I/O module and pack jobs join [`run_parts`] after the panel.
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use critical_section::Mutex;
use osrf_board_rt1176::{image, romapi};
use osrf_fw_package::{
    check::{self, Check, Fail},
    format::{self, Entry, Head, Kind, Target},
    keys::PROJECT_KEYS,
};
use osrf_rt1176_ipc::{
    self as ipc,
    package::{action, Component, Info},
    panel::Sink,
};
use sha2::{Digest, Sha256};

use crate::{time, update};

/// The SDRAM staging buffer (the rack image updater's; one transfer at a time, `STAGE_GEN`).
const SDRAM_AT: usize = ipc::RACK_UPDATE_SDRAM_ADDR;
/// The NOR staging area (docs §5): 8 MiB from 8 MiB; its last sector is the journal.
pub const NOR_STAGING: u32 = 0x80_0000;
const STAGING_BYTES: u32 = 0x80_0000;
pub const JOURNAL: u32 = NOR_STAGING + STAGING_BYTES - SECTOR;
const SECTOR: u32 = image::SECTOR_BYTES;
/// The largest package: the SDRAM staging, and the NOR staging without its journal sector.
pub const MAX_PACKAGE: usize = (STAGING_BYTES - SECTOR) as usize;
const _: () = assert!(MAX_PACKAGE <= ipc::RACK_UPDATE_SDRAM_BYTES);
const _: () = assert!(NOR_STAGING >= osrf_persist::mix_names::REGION + 0x4_0000 && NOR_STAGING as usize >= update::MAX_IMAGE_BYTES);
const MAGIC: [u8; 8] = format::MAGIC;
/// A header or package the host stops sending for this long is dropped (as the image's).
const RX_TIMEOUT_US: u32 = update::RX_TIMEOUT_US;
/// Parts attempts after a reset before the journal is closed as failed.
const MAX_TRIES: usize = 3;

/// This image's version, as a package names it: the crate's, and the build number build.rs
/// stamped (`OSRF_FW_BUILD`, else the git commit count).
pub const OWN_VERSION: format::Version = format::Version::new(
    parse(env!("CARGO_PKG_VERSION_MAJOR")) as u16,
    parse(env!("CARGO_PKG_VERSION_MINOR")) as u16,
    parse(env!("CARGO_PKG_VERSION_PATCH")) as u16,
    parse(env!("OSRF_FW_BUILD_NUM")),
);

/// [`OWN_VERSION`] where the package tool finds it in the flat image (`tools/osrf_pkg.py`
/// reads the main entry's version from here, so a package cannot name a version its image does
/// not carry): `OSRFVER1`, major, minor, patch (u16 LE), 0 (u16), build (u32 LE).  The tool
/// wants exactly one in the image.
#[used]
#[link_section = ".rodata.osrf_version"]
pub static VERSION_RECORD: [u8; 20] = version_record(OWN_VERSION);

const fn version_record(v: format::Version) -> [u8; 20] {
    let mut r = [0u8; 20];
    let magic = *b"OSRFVER1";
    let mut i = 0;
    while i < 8 {
        r[i] = magic[i];
        i += 1;
    }
    let f = [v.major.to_le_bytes(), v.minor.to_le_bytes(), v.patch.to_le_bytes(), [0, 0]];
    let mut k = 0;
    while k < 4 {
        r[8 + 2 * k] = f[k][0];
        r[9 + 2 * k] = f[k][1];
        k += 1;
    }
    let b = v.build.to_le_bytes();
    let mut k = 0;
    while k < 4 {
        r[16 + k] = b[k];
        k += 1;
    }
    r
}

const fn parse(s: &str) -> u32 {
    let b = s.as_bytes();
    let mut v = 0u32;
    let mut i = 0;
    while i < b.len() {
        assert!(b[i].is_ascii_digit(), "a version field is not a number");
        v = v * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    v
}

/// Refusal codes of this rack's own rules (the check's are `Fail::code`'s, 0x1xx..0x5xx).
mod refuse {
    /// The package's `rack_board` or its main entry's board is not this rack's.
    pub const WRONG_BOARD: u32 = 0x600;
    /// A requirement or `min_running_main` this rack does not meet: detail 1 the panel's board,
    /// 3 min_running_main, 4 a main requirement, 5 a panel requirement (no panel identity), 6 a
    /// radio / I/O module / pack requirement (none is known here).
    pub const INCOMPATIBLE: u32 = 0x700;
    /// Not applicable by this firmware: detail 1 a compressed main or panel, 2 a main image
    /// over 4 MiB, 3 a panel package over OCRAM2.
    pub const UNSUPPORTED: u32 = 0x800;
    /// The main image fails `image::check_image` (detail: `image::Reject::code`).
    pub const MAIN_IMAGE: u32 = 0x900;
    /// The panel `.osp` header fails (detail: `osrf_panel::update::Error::code`, 0xF the length).
    pub const PANEL_OSP: u32 = 0xA00;
    /// The transfer's CRC-32 (detail: none; the computed CRC is in the log).
    pub const TRANSFER: u32 = 0xB00;
    /// Not now: detail 1 this boot is a trial not yet confirmed (slots.rs; nothing is applied
    /// until it is), 2 no slot may be written (the boot records are not kept or are full).
    pub const SLOTS: u32 = 0xC00;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    Update,
    Same,
}

/// What applying a checked package does.
#[derive(Clone, Copy)]
pub struct Plan {
    main: Option<(usize, Act)>,
    panel: Option<(usize, Act)>,
    total: usize,
    head_len: usize,
    /// The package carries pack images: stored on the rack (the pack update is not built).
    packs: bool,
}

impl Plan {
    fn anything(&self) -> bool {
        matches!(self.main, Some((_, Act::Update))) || matches!(self.panel, Some((_, Act::Update))) || self.packs
    }
    fn panel_pending(&self) -> Option<usize> {
        self.panel.filter(|p| p.1 == Act::Update).map(|p| p.0)
    }
}

enum Rx {
    /// Collecting a header (`n` bytes of it).
    Header { buf: [u8; 16], n: usize },
    /// Receiving `len` bytes, `got` so far.
    Data { len: usize, crc: u32, got: usize },
    /// All in: [`check_step`] runs; host bytes dropped.
    Checking { len: usize, crc: u32 },
    /// Checked and waiting for its confirmation (`staged.rs`); once `locked`, about to apply.
    /// `next` collects a new header, which replaces it.
    Ready { len: usize, crc: u32, gen: u32, plan: Plan, locked: bool, next: ([u8; 16], usize) },
}

const IDLE: Rx = Rx::Header { buf: [0; 16], n: 0 };
static RX: Mutex<RefCell<Rx>> = Mutex::new(RefCell::new(IDLE));
static LAST_RX_US: Mutex<Cell<u32>> = Mutex::new(Cell::new(0));
/// The SDRAM passed its boot test (`enable`): packages stage there; none without it.
static SDRAM: AtomicBool = AtomicBool::new(false);
/// SHA-256 of the image this chip booted (the NOR from 0, the tag's length), from [`boot`].
static RUNNING_SHA: Mutex<Cell<Option<[u8; 32]>>> = Mutex::new(Cell::new(None));

/// The receive-time check's state: touched only from the USB task (thread mode), never from an
/// interrupt; [`check_step`] runs it with interrupts on.
struct Checker {
    len: usize,
    crc: u32,
    gen: u32,
    at: usize,
    have: u32,
    check: Option<(Check, Head<'static>)>,
    started: u32,
    longest: u32,
    steps: u32,
    /// The longest step of each part: transfer CRC, head parse, signature, payload hashes, the
    /// rack's rules.
    part_us: [u32; 5],
}
/// In the OCRAM code region (build.rs `OCRAM_CODE`, `.osrf_cold.*`: about 3 KB, the signature
/// check's state): the DTCM is full, and OCRAM1's `.uninit` has no room left.  Made by [`boot`].
#[link_section = ".osrf_cold.pkg_checker"]
static mut CHECKER: core::mem::MaybeUninit<Option<Checker>> = core::mem::MaybeUninit::uninit();

/// The most a package's head can be (header, manifest with every entry and require, signature).
const HEAD_MAX: usize = format::HEADER_BYTES + format::PACKAGE_BYTES + format::MAX_ENTRIES * format::ENTRY_BYTES + format::MAX_REQUIRES * format::REQUIRE_BYTES + format::SIG_BYTES;

/// A copy of the staged package's head, taken during the transfer CRC: the SDRAM is uncached,
/// and parsing the head in place cost a byte-wide bus read per field (a 158 us step, measured
/// 2026-10-27).  Beside `CHECKER`; written only by [`step`].
#[link_section = ".osrf_cold.pkg_head"]
static mut HEAD_BUF: [u8; HEAD_MAX] = [0; HEAD_MAX];

fn head_buf() -> &'static mut [u8; HEAD_MAX] {
    // SAFETY: as `checker`: the USB task only
    unsafe { &mut *core::ptr::addr_of_mut!(HEAD_BUF) }
}

fn checker() -> &'static mut Option<Checker> {
    // SAFETY: made by `boot` before the USB task takes host bytes; only the USB task (thread
    // mode, one at a time) calls the functions that use it (module comment of `Checker`)
    unsafe { (*core::ptr::addr_of_mut!(CHECKER)).assume_init_mut() }
}

fn staged(len: usize) -> &'static [u8] {
    // SAFETY: the SDRAM staging buffer (this core's uncached window, open once the SDRAM passed:
    // `enable`), `len <= MAX_PACKAGE <= RACK_UPDATE_SDRAM_BYTES`
    unsafe { core::slice::from_raw_parts(SDRAM_AT as *const u8, len) }
}

fn nor(offset: u32, len: usize) -> &'static [u8] {
    // SAFETY: the NOR's AHB window (16 MiB, the strict map's read-only region 4); nothing here
    // writes the NOR while the slice lives (the parts job writes only the journal sector, which
    // it reads before)
    unsafe { core::slice::from_raw_parts((romapi::FLEXSPI1_AMBA_BASE + offset) as *const u8, len) }
}

/// At boot, after `update::capture_boot_header`: packages stage in the SDRAM when it passed;
/// hash the running image unless `fast` (a fast boot after a fault keeps its seconds; a package
/// then cannot call the main `same`).
#[inline(never)]
pub fn boot(sdram_ok: bool, fast: bool) {
    // SAFETY: once, from main, before anything uses it (the USB receive sink only stages bytes
    // into it after `SDRAM` is set, below)
    unsafe { (*core::ptr::addr_of_mut!(CHECKER)).write(None) };
    SDRAM.store(sdram_ok, Relaxed);
    if fast {
        return;
    }
    let tag = update::boot_tag();
    let Some((_, len)) = image::parse_tag(&tag) else {
        defmt::warn!("package: the running image has no tag; its hash is unknown");
        return;
    };
    let t0 = time::now_us();
    // the link window: the running slot's image (slots.rs; the first stage's remap for slot B)
    let sha: [u8; 32] = Sha256::digest(nor(osrf_board_rt1176::slots::SLOT_A, len as usize)).into();
    critical_section::with(|cs| RUNNING_SHA.borrow(cs).set(Some(sha)));
    defmt::info!(
        "package: version {=u16}.{=u16}.{=u16}+{=u32}, image of {=u32} bytes hashed in {=u32} us ({=[u8]:02x}..); trusted signing keys: {=usize} (DEV key {=[u8]:a} only)",
        OWN_VERSION.major,
        OWN_VERSION.minor,
        OWN_VERSION.patch,
        OWN_VERSION.build,
        len,
        time::now_us().wrapping_sub(t0),
        sha[..4],
        PROJECT_KEYS.len(),
        check::fingerprint(&check::key_id(&osrf_fw_package::keys::DEV_KEY.public))
    );
}

/// This updater as a host-stream parser (`osrf_rt1176_ipc::panel::dispatch`).
pub struct Pkg;
impl Sink for Pkg {
    fn claimed(&self) -> bool {
        critical_section::with(|cs| match &*RX.borrow(cs).borrow() {
            Rx::Header { n, .. } | Rx::Ready { next: (_, n), locked: false, .. } => *n >= MAGIC.len(),
            Rx::Data { .. } | Rx::Checking { .. } | Rx::Ready { locked: true, .. } => true,
        })
    }
    fn feed(&mut self, data: &[u8]) {
        on_host_bytes(data)
    }
}

/// Two parsers as one (`dispatch` takes two): `a` first.
pub struct Pair<A, B>(pub A, pub B);
impl<A: Sink, B: Sink> Sink for Pair<A, B> {
    fn claimed(&self) -> bool {
        self.0.claimed() || self.1.claimed()
    }
    fn feed(&mut self, data: &[u8]) {
        ipc::panel::dispatch(data, &mut self.0, &mut self.1)
    }
}

/// One header byte into `buf` (`n` so far): `Some((len, crc))` once 16 bytes starting with the
/// magic are in.
fn push_header(buf: &mut [u8; 16], n: &mut usize, b: u8) -> Option<(usize, u32)> {
    if *n < MAGIC.len() && b != MAGIC[*n] {
        // not this magic: start over (this byte may begin it)
        *n = 0;
        if b != MAGIC[0] {
            return None;
        }
    }
    buf[*n] = b;
    *n += 1;
    if *n < 16 {
        return None;
    }
    *n = 0;
    Some((u32::from_le_bytes(buf[8..12].try_into().unwrap()) as usize, u32::from_le_bytes(buf[12..16].try_into().unwrap())))
}

fn on_host_bytes(mut data: &[u8]) {
    let now = time::now_us();
    let mut started = false;
    critical_section::with(|cs| {
        LAST_RX_US.borrow(cs).set(now);
        let mut rx = RX.borrow(cs).borrow_mut();
        while !data.is_empty() {
            match &mut *rx {
                // a header; with a checked package waiting, a new one replaces it only once whole
                Rx::Header { buf, n } | Rx::Ready { next: (buf, n), locked: false, .. } => {
                    let b = data[0];
                    data = &data[1..];
                    let Some((len, crc)) = push_header(buf, n, b) else { continue };
                    if !SDRAM.load(Relaxed) || !(format::HEADER_BYTES..=MAX_PACKAGE).contains(&len) {
                        update::reply(b"TOOBIG");
                        continue;
                    }
                    ipc::shared().package.publish(None);
                    *rx = Rx::Data { len, crc, got: 0 };
                    started = true;
                }
                Rx::Data { len, crc, got } => {
                    let take = (*len - *got).min(data.len());
                    // SAFETY: the SDRAM staging buffer, `got + take <= len <= MAX_PACKAGE`
                    unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), (SDRAM_AT as *mut u8).add(*got), take) };
                    *got += take;
                    data = &data[take..];
                    if *got == *len {
                        let (len, crc) = (*len, *crc);
                        *rx = Rx::Checking { len, crc };
                    }
                }
                // a package being checked, or about to be applied: anything more is dropped
                Rx::Checking { .. } | Rx::Ready { locked: true, .. } => data = &[],
            }
        }
    });
    if started {
        // the staging buffer is this transfer's from here: a rack image or a package waiting is
        // gone, and `staged.rs` withdraws its offer
        update::STAGE_GEN.fetch_add(1, Relaxed);
        if update::drop_waiting() {
            defmt::warn!("update: the staged rack image is replaced by a firmware package");
        }
        *checker() = None;
        defmt::info!("package: header taken, receiving");
        update::reply(b"READY");
    }
}

/// Drop a header or package the host stopped sending; the main loop's (`usb_requests`).
pub fn poll_timeout() -> Option<usize> {
    let now = time::now_us();
    critical_section::with(|cs| {
        let mut rx = RX.borrow(cs).borrow_mut();
        let got = match &mut *rx {
            Rx::Header { n, .. } if *n > 0 => *n,
            Rx::Data { got, .. } => 16 + *got,
            // part of a new header after a checked package: that part dropped, the package kept
            Rx::Ready { next, locked: false, .. } => {
                if next.1 > 0 && now.wrapping_sub(LAST_RX_US.borrow(cs).get()) > RX_TIMEOUT_US {
                    next.1 = 0;
                }
                return None;
            }
            _ => return None,
        };
        if now.wrapping_sub(LAST_RX_US.borrow(cs).get()) <= RX_TIMEOUT_US {
            return None;
        }
        *rx = IDLE;
        update::reply(b"TIMEOUT");
        Some(got)
    })
}

/// A package arriving: (bytes, of how many).
pub fn receiving() -> Option<(usize, usize)> {
    critical_section::with(|cs| match &*RX.borrow(cs).borrow() {
        Rx::Data { len, got, .. } => Some((*got, *len)),
        _ => None,
    })
}

/// A package being checked: (progress, of how much), the bytes hashed (CRC and payloads).
pub fn checking() -> Option<(usize, usize)> {
    let len = critical_section::with(|cs| match &*RX.borrow(cs).borrow() {
        Rx::Checking { len, .. } => Some(*len),
        _ => None,
    })?;
    let at = checker().as_ref().map_or(0, |c| c.at);
    Some((at, 2 * len))
}

/// A checked package waiting for its confirmation: (len, crc, its staging generation).
pub fn checked() -> Option<(u32, u32, u32)> {
    critical_section::with(|cs| match &*RX.borrow(cs).borrow() {
        Rx::Ready { len, crc, gen, .. } => Some((*len as u32, *crc, *gen)),
        _ => None,
    })
}

pub fn drop_waiting() -> bool {
    critical_section::with(|cs| {
        let mut rx = RX.borrow(cs).borrow_mut();
        let was = matches!(&*rx, Rx::Ready { locked: false, .. });
        if was {
            *rx = IDLE;
            ipc::shared().package.publish(None);
        }
        was
    })
}

pub fn lock_waiting(len: u32, crc: u32) -> bool {
    critical_section::with(|cs| match &mut *RX.borrow(cs).borrow_mut() {
        Rx::Ready { len: l, crc: c, locked, .. } if (*l as u32, *c) == (len, crc) => {
            *locked = true;
            true
        }
        _ => false,
    })
}

/// How a receive-time check ended.
pub enum Checked {
    /// Staged (`PKG STAGED`), waiting for its confirmation; the check's time and longest step.
    Staged { len: usize, us: u32, longest_us: u32, steps: u32 },
    /// Every entry is already what its target runs (`PKG SAME`): dropped, nothing to do.
    Same,
    /// Refused (`PKG REFUSED <code>`), dropped.
    Refused(u32),
}

/// Run the receive-time check for about `budget_us` (at least one step); the caller's loop calls
/// it again until it returns a verdict.
pub fn check_step(budget_us: u32) -> Option<Checked> {
    let (len, crc) = critical_section::with(|cs| match &*RX.borrow(cs).borrow() {
        Rx::Checking { len, crc } => Some((*len, *crc)),
        _ => None,
    })?;
    let gen = update::STAGE_GEN.load(Relaxed);
    let c = checker();
    if c.as_ref().is_none_or(|c| c.gen != gen || (c.len, c.crc) != (len, crc)) {
        *c = Some(Checker { len, crc, gen, at: 0, have: 0, check: None, started: time::now_us(), longest: 0, steps: 0, part_us: [0; 5] });
    }
    let c = c.as_mut().unwrap();
    let pkg = staged(len);
    let t0 = time::now_us();
    let verdict: Option<Result<Plan, u32>> = loop {
        let s0 = time::now_us();
        let part = match &c.check {
            _ if c.at < c.len => 0,
            None => 1,
            Some((ch, _)) if !ch.signature_done() => 2,
            Some(_) => 3,
        };
        let v = step(c, pkg);
        c.steps += 1;
        let now = time::now_us();
        let d = now.wrapping_sub(s0);
        c.longest = c.longest.max(d);
        // the step that ends the payload hashes also runs the rack's rules
        let part = if v.is_some() && part == 3 { 4 } else { part };
        c.part_us[part] = c.part_us[part].max(d);
        if v.is_some() || now.wrapping_sub(t0) >= budget_us {
            break v;
        }
    };
    let v = verdict?;
    let (us, longest_us, steps) = (time::now_us().wrapping_sub(c.started), c.longest, c.steps);
    defmt::info!(
        "package: longest check step by part (us): CRC {=u32}, head {=u32}, signature {=u32}, payload hashes {=u32}, rack rules {=u32}",
        c.part_us[0],
        c.part_us[1],
        c.part_us[2],
        c.part_us[3],
        c.part_us[4]
    );
    *checker() = None;
    Some(critical_section::with(|cs| {
        let mut rx = RX.borrow(cs).borrow_mut();
        match v {
            Ok(plan) if plan.anything() => {
                *rx = Rx::Ready { len, crc, gen, plan, locked: false, next: ([0; 16], 0) };
                update::reply(b"PKG STAGED");
                Checked::Staged { len, us, longest_us, steps }
            }
            Ok(_) => {
                *rx = IDLE;
                ipc::shared().package.publish(None);
                update::reply(b"PKG STAGED");
                update::reply(b"PKG SAME");
                Checked::Same
            }
            Err(code) => {
                *rx = IDLE;
                ipc::shared().package.publish(None);
                update::reply_hex(b"PKG REFUSED", code);
                Checked::Refused(code)
            }
        }
    }))
}

/// One piece of the check: the transfer CRC (256 bytes), then the package's own check, then the
/// rack's rules.
fn step(c: &mut Checker, pkg: &'static [u8]) -> Option<Result<Plan, u32>> {
    if c.at < c.len {
        let n = 256.min(c.len - c.at);
        let mut buf = [0u8; 256];
        buf[..n].copy_from_slice(&pkg[c.at..c.at + n]);
        c.have = romapi::crc32_update(c.have, &buf[..n]);
        if c.at < HEAD_MAX {
            let k = n.min(HEAD_MAX - c.at);
            head_buf()[c.at..c.at + k].copy_from_slice(&buf[..k]);
        }
        c.at += n;
        if c.at == c.len && c.have != c.crc {
            defmt::warn!("package: transfer CRC {=u32:#010x}, the header said {=u32:#010x}", c.have, c.crc);
            return Some(Err(refuse::TRANSFER));
        }
        return None;
    }
    if c.check.is_none() {
        let head: &'static [u8] = &head_buf()[..c.len.min(HEAD_MAX)];
        match Check::new_split(head, c.len, MAX_PACKAGE, PROJECT_KEYS) {
            Ok(ch) => c.check = Some(ch),
            Err(f) => return Some(Err(f.code())),
        }
        return None;
    }
    let (ch, head) = c.check.as_mut().unwrap();
    let r = ch.step(pkg, head)?;
    if let Err(f) = r {
        log_fail(f);
        return Some(Err(f.code()));
    }
    let head = *head;
    Some(plan(pkg, &head))
}

fn log_fail(f: Fail) {
    match f {
        Fail::UnknownKey => defmt::warn!("package: signed by a key this rack does not trust"),
        Fail::BadSignature => defmt::warn!("package: the signature does not verify"),
        Fail::Hash(n) => defmt::warn!("package: entry {=u8}'s payload does not match its SHA-256", n),
        Fail::NeedsProjectKey(n) => defmt::warn!("package: entry {=u8} needs a project key", n),
        Fail::Package(e) => defmt::warn!("package: malformed (parser error {=u8})", e.code()),
    }
}

/// The panel's identity as the M4 last read it.
fn panel_ident() -> Option<ipc::package::Ident> {
    ipc::shared().panel_ident.read()
}

static SEEN_IDENT: Mutex<Cell<Option<Option<ipc::package::Ident>>>> = Mutex::new(Cell::new(None));

/// From the USB task: the panel's firmware identity logged when it changes.
#[inline(never)]
pub fn watch_panel() {
    let now = Some(panel_ident());
    let was = critical_section::with(|cs| SEEN_IDENT.borrow(cs).replace(now));
    if was == now {
        return;
    }
    match now.flatten() {
        Some(i) => defmt::info!(
            "panel firmware: {=u8}.{=u8}.{=u8}+{=u32}, board {=u8}, app SHA-256 {=[u8]:02x}..",
            i.major,
            i.minor,
            i.patch,
            i.build,
            i.board,
            i.sha[..]
        ),
        None => defmt::info!("panel firmware: no identity reported (no panel, or a panel before configuration schema 11)"),
    }
}

fn v4(v: format::Version) -> ipc::package::Version {
    (v.major, v.minor, v.patch, v.build)
}

/// This rack's rules for a package whose signature and hashes passed: board, the main image and
/// the panel `.osp`, requirements; what is the same as what runs.  Publishes the summary for
/// the control API.
fn plan(pkg: &[u8], head: &Head) -> Result<Plan, u32> {
    if crate::slots::trial() {
        return Err(refuse::SLOTS | 1);
    }
    let tag = update::boot_tag();
    // the tag's board field is NUL-padded; the package's names compare without the padding
    let board = image::parse_tag(&tag).map(|(b, _)| b).unwrap_or(&[]);
    let board = &board[..board.iter().position(|&c| c == 0).unwrap_or(board.len())];
    if head.info.rack_board_name() != board {
        return Err(refuse::WRONG_BOARD);
    }
    if OWN_VERSION < head.info.min_running_main {
        return Err(refuse::INCOMPATIBLE | 3);
    }
    let ident = panel_ident();
    // pack images to store: not when the NOR staging area already holds this very head (a
    // package applied before: its payloads were written and read back with it)
    let packs = head.find(Kind::Pack).is_some() && nor(NOR_STAGING, head.head_len()) != head.bytes;
    let mut p = Plan { main: None, panel: None, total: head.total_len as usize, head_len: head.head_len(), packs };
    let mut info = Info {
        crc: 0,
        version: v4(head.info.version),
        signer: head.key_id,
        count: head.entry_count.min(ipc::package::COMPONENTS) as u8,
        ..Info::default()
    };
    for (i, e) in head.entries().enumerate() {
        let data = &pkg[e.offset as usize..(e.offset + e.stored_len) as usize];
        let (act, from) = match e.kind {
            Kind::Main => {
                if e.target.board_name() != board {
                    return Err(refuse::WRONG_BOARD);
                }
                if e.deflated() {
                    return Err(refuse::UNSUPPORTED | 1);
                }
                if data.len() > osrf_board_rt1176::slots::SLOT_BYTES as usize {
                    return Err(refuse::UNSUPPORTED | 2);
                }
                image::check_image_at(data, &tag, update::image_base()).map_err(|r| refuse::MAIN_IMAGE | r.code())?;
                let running = critical_section::with(|cs| RUNNING_SHA.borrow(cs).get());
                let same = e.version == OWN_VERSION && running == Some(e.image_sha256);
                let a = if same { Act::Same } else { Act::Update };
                if a == Act::Update && crate::slots::write_target().is_none() {
                    return Err(refuse::SLOTS | 2);
                }
                p.main = Some((i, a));
                (if same { action::SAME } else { action::UPDATE }, Some(v4(OWN_VERSION)))
            }
            Kind::Panel => {
                let osp_board = match e.target.board_name() {
                    b"pico" => osrf_panel::update::BOARD_2040,
                    b"pico2" => osrf_panel::update::BOARD_2350,
                    _ => return Err(refuse::INCOMPATIBLE | 1),
                };
                if ident.is_some_and(|i| i.board != osp_board) {
                    return Err(refuse::INCOMPATIBLE | 1);
                }
                if e.deflated() {
                    return Err(refuse::UNSUPPORTED | 1);
                }
                if data.len() > ipc::panel::MAX_PACKAGE {
                    return Err(refuse::UNSUPPORTED | 3);
                }
                let h = osp_header(data, osp_board)?;
                let same = ident.is_some_and(|i| {
                    (i.major as u16, i.minor as u16, i.patch as u16, i.build) == v4(e.version)
                        && i.sha[..] == h.bytes[20..20 + 5]
                });
                p.panel = Some((i, if same { Act::Same } else { Act::Update }));
                let from = ident.map(|i| (i.major as u16, i.minor as u16, i.patch as u16, i.build));
                (if same { action::SAME } else { action::UPDATE }, from)
            }
            // carried and checked (signature, hash), not applied in phase A
            Kind::Radio | Kind::IoModule | Kind::Pack => (action::NOT_APPLIED, None),
        };
        if i < ipc::package::COMPONENTS {
            info.components[i] = Component { kind: e.kind as u8, action: act, to: v4(e.version), from };
        }
    }
    for k in 0..head.require_count {
        let r = head.require(k);
        let ok = match r.kind {
            Kind::Main => OWN_VERSION >= r.min,
            Kind::Panel => match ident {
                Some(i) => format::Version::new(i.major as u16, i.minor as u16, i.patch as u16, i.build) >= r.min,
                None => return Err(refuse::INCOMPATIBLE | 5),
            },
            Kind::Radio | Kind::IoModule | Kind::Pack => return Err(refuse::INCOMPATIBLE | 6),
        };
        if !ok {
            return Err(refuse::INCOMPATIBLE | 4);
        }
    }
    info.crc = critical_section::with(|cs| match &*RX.borrow(cs).borrow() {
        Rx::Checking { crc, .. } => *crc,
        _ => 0,
    });
    ipc::shared().package.publish(Some(&info));
    Ok(p)
}

/// The panel `.osp`'s header, checked as the M4's job will (header, board, bounds) and its
/// length against the entry.
fn osp_header(data: &[u8], board: u8) -> Result<osrf_panel::update::Header, u32> {
    if data.len() < ipc::panel::MIN_PACKAGE {
        return Err(refuse::PANEL_OSP | 0xF);
    }
    let h = osrf_panel::update::Header::parse(data[..64].try_into().unwrap(), board).map_err(|e| refuse::PANEL_OSP | e.code() as u32)?;
    if h.len() as usize + 64 != data.len() {
        return Err(refuse::PANEL_OSP | 0xF);
    }
    Ok(h)
}

// --- apply -------------------------------------------------------------------------------------

/// Why [`apply`] stopped: the step and the ROM status.  1 the re-check, 3 init, 4 write enable,
/// 5-7 the NOR staging's erase, program, read-back, 8 the journal; 15-17 the main image's erase,
/// program, read-back into the slot not running, 18 its boot records (slots.rs); the running
/// slot is untouched by all of them.
pub struct Failed(pub u32, pub i32);

impl Failed {
    /// The NOR holds no bootable image after this failure: never with A/B slots (the main goes
    /// to the slot not running; the records point at the running one until the new one is
    /// written and read back).
    pub fn no_image(&self) -> bool {
        false
    }
}

/// The confirmed package's plan, if `(len, crc)` is the one locked.
fn locked(len: u32, crc: u32) -> Option<Plan> {
    critical_section::with(|cs| match &*RX.borrow(cs).borrow() {
        Rx::Ready { len: l, crc: c, plan, locked: true, .. } if (*l as u32, *c) == (len, crc) => Some(*plan),
        _ => None,
    })
}

/// Write the confirmed package (module comment).  The caller has stopped the audio, turned the
/// data cache off and taken the NOR from the M4; this masks interrupts.  `Ok(parts)`: done,
/// reset now (`parts`: the new main applies the panel after the reset).
pub fn apply(len: u32, crc: u32) -> Result<bool, Failed> {
    cortex_m::interrupt::disable();
    let plan = locked(len, crc).ok_or(Failed(1, 0))?;
    let pkg = staged(len as usize);
    // the whole check again, now from the SDRAM as it is
    progress(1, 0, 0);
    if romapi::crc32_update(0, pkg) != crc {
        return Err(Failed(1, 1));
    }
    let (mut ch, head) = Check::new(pkg, MAX_PACKAGE, PROJECT_KEYS).map_err(|f| Failed(1, f.code() as i32))?;
    ch.run(pkg, &head).map_err(|f| Failed(1, f.code() as i32))?;
    let replan = plan_quiet(pkg, &head)?;
    if replan.main.map(|m| m.0) != plan.main.map(|m| m.0) || replan.panel.map(|m| m.0) != plan.panel.map(|m| m.0) {
        return Err(Failed(1, 2));
    }
    let fcb = update::boot_fcb();
    let mut nor = romapi::Nor::init(&fcb).map_err(|s| Failed(3, s))?;
    nor.enable_writes().map_err(|s| Failed(4, s))?;
    crate::slots::reassert();
    let parts = plan.panel_pending();
    nor.erase(JOURNAL, SECTOR).map_err(|s| Failed(5, s))?;
    // pack images are stored on the rack for the pack update (a separate process, not built:
    // docs §7); they stay in the staging area until the next package
    let packs = head.entries().filter(|e| e.kind == Kind::Pack).count();
    if parts.is_some() || packs > 0 {
        // the head, and the payloads kept at their own offsets: the staging area mirrors the
        // package where the parts job (and later the pack update) reads it
        write_region(&mut nor, NOR_STAGING, &pkg[..plan.head_len], (5, 6, 7))?;
        for (i, e) in head.entries().enumerate() {
            if e.kind == Kind::Pack || Some(i) == parts {
                write_region(&mut nor, NOR_STAGING + e.offset, &pkg[e.offset as usize..(e.offset + e.stored_len) as usize], (5, 6, 7))?;
            }
        }
    }
    if let Some(p) = parts {
        let msha: [u8; 32] = Sha256::digest(head.manifest).into();
        let rec = record(op::BEGIN, p as u8, 0, &msha, plan.total as u32);
        let mut page = [0xFFu8; 256];
        page[..32].copy_from_slice(&rec);
        program(&mut nor, JOURNAL, &page).map_err(|s| Failed(8, s))?;
    }
    if let Some((m, Act::Update)) = plan.main {
        let e = head.entry(m);
        let img = &pkg[e.offset as usize..(e.offset + e.stored_len) as usize];
        progress(2, 0, img.len());
        let v = (e.version.major, e.version.minor, e.version.patch, e.version.build);
        let slot = crate::slots::write_trial(&mut nor, img.len(), Some(e.image_sha256), v, |nor, at| {
            write_region(nor, at, img, (15, 16, 17)).map_err(|f| (f.0, f.1))
        })
        .map_err(|(step, st)| Failed(if step == 1 { 18 } else if step == 3 { 17 } else { step }, st))?;
        defmt::warn!("package: the new main is in slot {=u8}, on trial", slot);
    }
    nor.clear_cache();
    Ok(parts.is_some())
}

/// [`plan`] without publishing the summary (the re-check before writing).
fn plan_quiet(pkg: &[u8], head: &Head) -> Result<Plan, Failed> {
    let saved = ipc::shared().package.read();
    let r = plan(pkg, head).map_err(|c| Failed(1, c as i32));
    ipc::shared().package.publish(saved.as_ref());
    r
}

fn progress(step: u32, done: usize, total: usize) {
    crate::staged::progress(step, done as u32, total as u32);
}

/// Erase the sectors `bytes` covers at `offset`, program them and compare them read back;
/// `steps` names the three failures.
fn write_region(nor: &mut romapi::Nor, offset: u32, bytes: &[u8], steps: (u32, u32, u32)) -> Result<(), Failed> {
    let span = (bytes.len() as u32).div_ceil(SECTOR) * SECTOR;
    nor.erase(offset, span).map_err(|s| Failed(steps.0, s))?;
    let mut page = [0u8; 256];
    for (k, chunk) in bytes.chunks(256).enumerate() {
        page.fill(0xFF);
        page[..chunk.len()].copy_from_slice(chunk);
        if k % 64 == 0 {
            progress(3, k * 256, bytes.len());
            crate::slots::mid_write(k * 256, bytes.len());
        }
        program(nor, offset + (k * 256) as u32, &page).map_err(|s| Failed(steps.1, s))?;
    }
    let mut buf = [0u32; 64];
    for (k, chunk) in bytes.chunks(256).enumerate() {
        if k % 64 == 0 {
            progress(4, k * 256, bytes.len());
        }
        nor.read(offset + (k * 256) as u32, &mut buf).map_err(|s| Failed(steps.2, s))?;
        // SAFETY: plain words as bytes
        let got = unsafe { core::slice::from_raw_parts(buf.as_ptr() as *const u8, chunk.len()) };
        if got != chunk {
            return Err(Failed(steps.2, 0));
        }
    }
    Ok(())
}

fn program(nor: &mut romapi::Nor, offset: u32, page: &[u8; 256]) -> Result<(), i32> {
    let mut w = [0u32; 64];
    for (i, x) in w.iter_mut().enumerate() {
        *x = u32::from_le_bytes(page[4 * i..4 * i + 4].try_into().unwrap());
    }
    nor.program_page(offset, &w)
}

/// SHA-256 of `len` NOR bytes at `offset`, read through the ROM (IP commands: no stale AHB data).
fn sha_nor(nor: &mut romapi::Nor, offset: u32, len: usize) -> Result<[u8; 32], i32> {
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

// --- the journal and the parts after the reset ---------------------------------------------------

mod op {
    pub const BEGIN: u8 = 1;
    pub const TRY: u8 = 2;
    pub const DONE: u8 = 3;
    pub const FAILED: u8 = 4;
}
const RECORD: usize = 32;
const RECORD_MAGIC: [u8; 4] = *b"PKJ1";

/// A journal record: magic, op, entry, code (u16), the manifest's SHA-256 (16 bytes), the
/// package's length, CRC-32 of the rest.
fn record(op: u8, entry: u8, code: u16, manifest_sha: &[u8; 32], total: u32) -> [u8; RECORD] {
    let mut r = [0u8; RECORD];
    r[0..4].copy_from_slice(&RECORD_MAGIC);
    r[4] = op;
    r[5] = entry;
    r[6..8].copy_from_slice(&code.to_le_bytes());
    r[8..24].copy_from_slice(&manifest_sha[..16]);
    r[24..28].copy_from_slice(&total.to_le_bytes());
    let c = romapi::crc32_update(0, &r[..28]);
    r[28..32].copy_from_slice(&c.to_le_bytes());
    r
}

fn record_ok(r: &[u8]) -> bool {
    r[0..4] == RECORD_MAGIC && romapi::crc32_update(0, &r[..28]).to_le_bytes() == r[28..32]
}

/// An open journal: the package's head in the NOR staging area waits for its parts.
pub struct PartsJob {
    entry: u8,
    manifest_sha: [u8; 32],
    total: u32,
    tries: usize,
    /// The next free record.
    slot: usize,
}

/// At boot (AHB reads only): the journal's open package, if any.
#[inline(never)]
pub fn pending_parts() -> Option<PartsJob> {
    let j = nor(JOURNAL, SECTOR as usize);
    let first = &j[..RECORD];
    if !record_ok(first) || first[4] != op::BEGIN {
        return None;
    }
    let mut manifest_sha = [0u8; 32];
    manifest_sha[..16].copy_from_slice(&first[8..24]);
    let mut job = PartsJob { entry: first[5], manifest_sha, total: u32::from_le_bytes(first[24..28].try_into().unwrap()), tries: 0, slot: 1 };
    for (k, r) in j.chunks(RECORD).enumerate().skip(1) {
        if r.iter().all(|&b| b == 0xFF) {
            job.slot = k;
            // the attempts this power-up, should the journal's records not have been written
            let ram = crate::reset_note::parts_attempts(parts_tag(&job)) as usize;
            if ram > MAX_TRIES {
                defmt::error!("package: the parts were given up this power-up (the journal could not be closed); booting without them");
                return None;
            }
            job.tries = job.tries.max(ram);
            return Some(job);
        }
        // a torn record counts as an attempt
        if record_ok(r) && matches!(r[4], op::DONE | op::FAILED) {
            return None;
        }
        job.tries += 1;
    }
    // full: closed by being full
    None
}

/// Early in main (AHB reads only): whether a package's parts wait in the journal.
pub fn parts_waiting() -> bool {
    pending_parts().is_some()
}

/// The tag of a job's package in the reset note's attempt marker.
fn parts_tag(job: &PartsJob) -> u32 {
    u32::from_le_bytes(job.manifest_sha[..4].try_into().unwrap())
}

/// Append a record (the M4 may be running: through the settings store's driver and its lock).
async fn append(job: &mut PartsJob, op: u8, code: u16) -> bool {
    if job.slot * RECORD >= SECTOR as usize {
        return false;
    }
    let rec = record(op, job.entry, code, &job.manifest_sha, job.total);
    let at = JOURNAL + (job.slot * RECORD) as u32;
    let r = {
        let _g = crate::nor_flash::lock().await;
        crate::nor_flash::program_page(at, &rec).await
    };
    job.slot += 1;
    r.is_ok()
}

/// The parts after the main's reset (module comment): from `main`, with the M4 ready and the
/// radio not configured.  Ends in a reset.  Polled out of line ([`Cold`]): its code stays out of
/// main's future, in OCRAM with this module's.
pub fn run_parts(job: PartsJob) -> Cold<impl core::future::Future<Output = core::convert::Infallible>> {
    Cold(parts(job))
}

/// A future polled out of line (this module's code runs from OCRAM, build.rs `OCRAM_CODE`).
pub struct Cold<F>(F);
impl<F: core::future::Future> core::future::Future for Cold<F> {
    type Output = F::Output;
    #[inline(never)]
    fn poll(self: core::pin::Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> core::task::Poll<F::Output> {
        // SAFETY: projecting the pinned future does not move it
        unsafe { self.map_unchecked_mut(|s| &mut s.0) }.poll(cx)
    }
}

async fn parts(mut job: PartsJob) -> core::convert::Infallible {
    crate::radio_off::disarm();
    defmt::warn!("package: applying the parts of the staged package (attempt {=usize}); audio stays off until the rack resets", job.tries + 1);
    update::reply(b"PKG PARTS");
    if job.tries >= MAX_TRIES {
        defmt::error!("package: {=usize} attempts without an outcome; the panel update is given up", job.tries);
        // given up this power-up even if the journal's FAILED does not reach the NOR
        crate::reset_note::set_parts_attempts(parts_tag(&job), MAX_TRIES as u32 + 1);
        append(&mut job, op::FAILED, 0xFF).await;
        finish_parts(false, 0xFF).await
    }
    crate::reset_note::set_parts_attempts(parts_tag(&job), job.tries as u32 + 1);
    // the NOR read in place (AHB): not while the settings task erases or programs it
    let r = {
        let _nor = crate::nor_flash::FLASH_LOCK.lock().await;
        check_parts(&job).map(|(entry, osp)| {
            // the .osp to OCRAM2 for the M4 (the panel job's buffer), out of this core's cache
            // SAFETY: OCRAM2, the panel job's staging buffer (`ipc::STAGE_ADDR`, at least
            // `panel::MAX_PACKAGE`, checked by `plan`); nothing else uses it in this boot
            unsafe {
                core::ptr::copy_nonoverlapping(osp.as_ptr(), ipc::STAGE_ADDR as *mut u8, osp.len());
                cortex_m::Peripherals::steal().SCB.clean_dcache_by_address(ipc::STAGE_ADDR, osp.len());
            }
            (entry.stored_len, romapi::crc32_update(0, osp))
        })
    };
    let (len, crc) = match r {
        Ok(x) => x,
        Err(code) => {
            defmt::error!("package: the staged package does not check out ({=u16:#x}); dropped", code);
            append(&mut job, op::FAILED, code).await;
            finish_parts(false, code as u32).await
        }
    };
    append(&mut job, op::TRY, 0).await;
    crate::staged::installing(ipc::confirm::kind::PANEL, len);
    crate::staged::sending(0, 0);
    let (ok, code) = if ipc::shared().control.ready.load(core::sync::atomic::Ordering::Acquire) != 1 {
        defmt::error!("package: the M4 is not ready; the panel cannot be updated this boot");
        (false, 0xFE)
    } else {
        if crate::pico_update::post(len, crc) {
            while !crate::pico_update::poll() {
                crate::poll_log();
                embassy_futures::yield_now().await;
            }
        }
        crate::pico_update::outcome()
    };
    if ok {
        defmt::warn!("package: panel updated");
        append(&mut job, op::DONE, 0).await;
    } else {
        defmt::error!("package: the panel update failed (code {=u32:#x})", code);
        append(&mut job, op::FAILED, code as u16).await;
    }
    finish_parts(ok, code).await
}

/// The journal's package, checked again from the NOR staging area: the signature over the head,
/// the panel payload's hash, and the main this chip runs being the package's.
fn check_parts(job: &PartsJob) -> Result<(Entry, &'static [u8]), u16> {
    let total = job.total as usize;
    if total > MAX_PACKAGE {
        return Err(1);
    }
    let pkg = nor(NOR_STAGING, total);
    let (mut ch, head) = Check::new(pkg, MAX_PACKAGE, PROJECT_KEYS).map_err(|f| f.code() as u16)?;
    let msha: [u8; 32] = Sha256::digest(head.manifest).into();
    if msha[..16] != job.manifest_sha[..16] {
        return Err(2);
    }
    let i = job.entry as usize;
    if i >= head.entry_count || head.entry(i).kind != Kind::Panel {
        return Err(3);
    }
    ch.only(1 << i);
    ch.run(pkg, &head).map_err(|f| f.code() as u16)?;
    if let Some((_, m)) = head.find(Kind::Main) {
        let running = critical_section::with(|cs| RUNNING_SHA.borrow(cs).get());
        if running != Some(m.image_sha256) {
            // not the main this package installed (another image went in meanwhile)
            return Err(4);
        }
    }
    let e = head.entry(i);
    let board = match e.target {
        Target::Board(_) if e.target.board_name() == b"pico" => osrf_panel::update::BOARD_2040,
        _ => osrf_panel::update::BOARD_2350,
    };
    let osp = &pkg[e.offset as usize..(e.offset + e.stored_len) as usize];
    osp_header(osp, board).map_err(|c| c as u16)?;
    Ok((e, osp))
}

/// The parts' outcome on the panel and the API a moment, then the last reset.
async fn finish_parts(ok: bool, code: u32) -> ! {
    crate::staged::finished(ok, ipc::confirm::step::SEND, code as i32);
    update::reply(if ok { &b"PKG OK"[..] } else { &b"PKG ERR PARTS"[..] });
    crate::flush_log(2_000_000);
    crate::pico_update::resetting();
    let start = time::now_us();
    while !crate::pico_update::poll() && time::now_us().wrapping_sub(start) < 1_000_000 {
        crate::poll_log();
    }
    defmt::warn!("package: finished; resetting the rack (audio back after this boot)");
    crate::flush_log(500_000);
    update::reset()
}
