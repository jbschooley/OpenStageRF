// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pico panel firmware update, the M7's half (`fw-update`; docs/VISIONCB_FIRMWARE_UPDATER.md).
//!
//! The host (`tools/rt1176_panel_update.py`) sends a `.osp` panel package on the USB log port,
//! framed as a rack image but with the magic `OSRFPNL1` (`osrf_rt1176_ipc::panel`).  This core
//! copies the bytes into OCRAM2 (cleaning them out of its data cache) while audio runs, then
//! checks the package a step at a time with audio still running ([`check_step`]: the transfer
//! CRC, the `.osp` header, the app's CRC-32, SHA-256 and vector table) and answers `RECEIVED`.
//! The checked package then waits ([`checked`]) for a person's confirmation (`staged.rs`); once
//! confirmed, `main` stops the radio and capture, posts the job to the M4 ([`post`]), serves only
//! the log and [`poll`] until the job's verdict, and resets the rack (maintenance mode, FU2).  The
//! M4 checks the package again and sends it; this core never touches the panel's bus.
//!
//! Replies are raw packets ahead of the log data, as the rack updater's: `\0OSRF:PANEL <text>\0`
//! (READY, TOOBIG <len>, REFUSED <code>, BUSY, RECEIVED <crc>, TIMEOUT <bytes>, WAITING <s>,
//! CONFIRMED, CANCELLED, EXPIRED, REPLACED, NOCONFIRM, PAUSED, CHECK <done> <total>,
//! SEND <done> <total>, OK, ERR <code> <arg>, ERR M4, RESET).
use core::cell::{Cell, RefCell};
use core::sync::atomic::{
    AtomicBool,
    Ordering::{Acquire, Relaxed},
};

use critical_section::Mutex;
use osrf_panel::update::{PackageCheck, PackageFault};
use osrf_rt1176_ipc::{
    self as ipc,
    panel::{self, phase, Outcome, Receiver, Reply, Sink},
};

use crate::{time, update};

/// Refusal codes (`PANEL REFUSED <code>`).
const NO_M4: u8 = 1;
const RACK_UPDATE: u8 = 2;
const JOB_RUNNING: u8 = 3;
/// The staged package's CRC-32 is not the header's (the transfer was damaged).
const BAD_TRANSFER: u8 = 4;
/// The package failed its own checks (header, length, CRC-32, SHA-256, vector table).
const BAD_PACKAGE: u8 = 5;
/// An unsigned `OSRFPNL1` package in a product build: signed packages only (`pkg.rs`; Q8 of
/// docs/FIRMWARE_UPDATE_PACKAGES.md, decided 2026-10-27, extended to the panel's unsigned format).
const LEGACY: u8 = 6;
/// Package bytes checked per step ([`check_step`]; tens of microseconds with the SHA-256).
const CHECK_STEP: usize = 1024;

/// The M4 is taken as gone when its beat (every 10 ms) has not moved for this long.
const M4_GONE_US: u32 = 5_000_000;
/// Progress replies at most every this many bytes.
const PROGRESS_BYTES: u32 = 16 * 1024;

static RX: Mutex<RefCell<Receiver>> = Mutex::new(RefCell::new(Receiver::holding()));

/// The posted job, watched from here.
#[derive(Clone, Copy)]
struct Watch {
    seq: u32,
    beat: u32,
    beat_us: u32,
    phase: u32,
    reported: u32,
}
static JOB: Mutex<Cell<Option<Watch>>> = Mutex::new(Cell::new(None));

/// The check of the package waiting ([`check_step`]).
struct Checking {
    len: u32,
    crc: u32,
    /// `update::STAGE_GEN` when the package was staged: another transfer since overwrote it.
    gen: u32,
    check: PackageCheck,
    started: u32,
    longest: u32,
}
static CHECK: Mutex<RefCell<Option<Checking>>> = Mutex::new(RefCell::new(None));
/// The package waiting passed its check: its length, CRC and staging generation.
static CHECKED: Mutex<Cell<Option<(u32, u32, u32)>>> = Mutex::new(Cell::new(None));
/// The posted job has its verdict (or was given up).
static DONE: AtomicBool = AtomicBool::new(false);
/// The verdict: installed, or the failure's code (`PANEL ERR <code>`; 0xFF the M4 gone, 0xFE refused).
static OUTCOME: Mutex<Cell<(bool, u32)>> = Mutex::new(Cell::new((false, 0)));

/// The finished job's verdict: (installed, the failure's code).
pub fn outcome() -> (bool, u32) {
    critical_section::with(|cs| OUTCOME.borrow(cs).get())
}

fn set_outcome(ok: bool, code: u32) {
    critical_section::with(|cs| OUTCOME.borrow(cs).set((ok, code)));
}

/// A reply's text (at most 57 bytes: `\0OSRF:` + text + `\0` in one 64-byte packet).
#[derive(Clone, Copy)]
struct Line {
    b: [u8; 57],
    n: usize,
}
impl Line {
    const fn new() -> Self {
        Line { b: [0; 57], n: 0 }
    }
    fn text(mut self, t: &[u8]) -> Self {
        let k = t.len().min(self.b.len() - self.n);
        self.b[self.n..self.n + k].copy_from_slice(&t[..k]);
        self.n += k;
        self
    }
    fn hex(self, v: u32) -> Self {
        let mut t = [b' '; 9];
        for i in 0..8 {
            let d = ((v >> (28 - 4 * i)) & 0xF) as u8;
            t[1 + i] = if d < 10 { b'0' + d } else { b'a' + d - 10 };
        }
        self.text(&t)
    }
}

/// Replies waiting for the logger: `send_raw` holds one packet at a time.
const OUT: usize = 4;
struct Outbox {
    lines: [Line; OUT],
    head: usize,
    n: usize,
}
static OUTBOX: Mutex<RefCell<Outbox>> = Mutex::new(RefCell::new(Outbox {
    lines: [Line::new(); OUT],
    head: 0,
    n: 0,
}));

fn queue(line: Line) {
    critical_section::with(|cs| {
        let mut o = OUTBOX.borrow_ref_mut(cs);
        // full: the newest waiting line gives way (only progress is queued that often)
        let at = (o.head + o.n.min(OUT - 1)) % OUT;
        o.lines[at] = line;
        o.n = (o.n + 1).min(OUT);
    });
}

fn queue_empty() -> bool {
    critical_section::with(|cs| OUTBOX.borrow_ref(cs).n == 0)
}

fn flush() {
    let line = critical_section::with(|cs| {
        let o = OUTBOX.borrow_ref(cs);
        (o.n > 0).then(|| o.lines[o.head])
    });
    if let Some(line) = line {
        let mut p = [0u8; 64];
        p[1..6].copy_from_slice(b"OSRF:");
        p[6..6 + line.n].copy_from_slice(&line.b[..line.n]);
        if imxrt_log::send_raw(&p[..7 + line.n]) {
            critical_section::with(|cs| {
                let mut o = OUTBOX.borrow_ref_mut(cs);
                o.head = (o.head + 1) % OUT;
                o.n -= 1;
            });
        }
    }
}

fn panel() -> Line {
    Line::new().text(b"PANEL ")
}

/// The rack image updater (`update.rs`) as a [`Sink`].
struct Rack;
impl Sink for Rack {
    fn claimed(&self) -> bool {
        update::claimed()
    }
    fn feed(&mut self, data: &[u8]) {
        let gen = update::STAGE_GEN.load(Relaxed);
        update::on_host_bytes(data);
        // a rack image's header taken: the staging buffer is its from here, so a package
        // waiting (or being checked) is gone
        if update::STAGE_GEN.load(Relaxed) != gen {
            if drop_waiting() {
                defmt::warn!("panel update: the waiting package is replaced by a rack image");
            }
            // a staged firmware package shares the staging area too: its offer goes with it,
            // or a confirm would stop audio for an apply that fails its check (review 2026-10-27)
            if crate::pkg::drop_waiting() {
                defmt::warn!("package: the waiting package is replaced by a rack image");
            }
        }
    }
}

/// This updater as a [`Sink`].
struct Panel;
impl Sink for Panel {
    fn claimed(&self) -> bool {
        critical_section::with(|cs| RX.borrow_ref(cs).claimed())
    }
    fn feed(&mut self, data: &[u8]) {
        feed(data)
    }
}

/// The CDC receive sink (`imxrt_log::set_host_rx`) in place of `update::on_host_bytes`: the rack
/// updater keeps every byte it would have had except a panel header and package.
pub fn on_host_bytes(data: &[u8]) {
    panel::dispatch(data, &mut Rack, &mut crate::pkg::Pair(Panel, crate::pkg::Pkg))
}

fn gate() -> Result<(), u8> {
    if !cfg!(feature = "unattended-update") {
        return Err(LEGACY);
    }
    let sh = ipc::shared();
    if sh.control.ready.load(Acquire) != 1 {
        return Err(NO_M4);
    }
    // a rack image arriving, being checked or written; one only waiting for its confirmation
    // is replaced by this package (staged.rs answers its host)
    if update::claimed() {
        return Err(RACK_UPDATE);
    }
    if !sh.panel.idle() {
        return Err(JOB_RUNNING);
    }
    Ok(())
}

/// Package bytes to OCRAM2, then out of this core's data cache so the M4 (caches off) reads them.
fn stage(at: usize, bytes: &[u8]) {
    let dst = (ipc::STAGE_ADDR + at) as *mut u8;
    // SAFETY: OCRAM2, the staging buffer; `at + bytes.len() <= MAX_PACKAGE = STAGE_BYTES`
    // (Receiver::feed); no job reads it while a package is arriving (one job at a time)
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        let mut cp = cortex_m::Peripherals::steal();
        cp.SCB.clean_dcache_by_address(dst as usize, bytes.len());
    }
}

fn feed(data: &[u8]) {
    let now = time::now_us();
    let mut replies = [None; 4];
    let mut k = 0;
    critical_section::with(|cs| {
        let Ok(mut rx) = RX.borrow(cs).try_borrow_mut() else {
            return;
        };
        rx.feed(data, now, gate, stage, |r| {
            if k < replies.len() {
                replies[k] = Some(r);
                k += 1;
            }
        });
    });
    for r in replies.into_iter().flatten() {
        handle(r);
    }
}

fn handle(r: Reply) {
    match r {
        Reply::Ready => {
            defmt::info!("panel update: header taken, receiving the package");
            // the staging buffer is this transfer's from here: a rack image waiting is gone
            update::STAGE_GEN.fetch_add(1, Relaxed);
            if update::drop_waiting() {
                defmt::warn!("update: the staged rack image is replaced by a panel package");
            }
            queue(panel().text(b"READY"));
        }
        Reply::Replaced { len, .. } => {
            defmt::warn!("panel update: the waiting package ({=u32} bytes) is replaced by a new one", len);
            critical_section::with(|cs| {
                CHECK.borrow_ref_mut(cs).take();
                CHECKED.borrow(cs).set(None);
            });
        }
        Reply::TooBig(len) => {
            defmt::warn!(
                "panel update: package of {=u32} bytes refused (bounds)",
                len
            );
            queue(panel().text(b"TOOBIG").hex(len));
        }
        Reply::Refused(code) => {
            defmt::warn!(
                "panel update: refused, code {=u8} (1 no M4, 2 rack update, 3 job running)",
                code
            );
            queue(panel().text(b"REFUSED").hex(code as u32));
        }
        Reply::Busy => queue(panel().text(b"BUSY")),
        Reply::Timeout(got) => {
            defmt::warn!(
                "panel update: the host stopped sending ({=u32} bytes taken); dropped",
                got
            );
            queue(panel().text(b"TIMEOUT").hex(got));
        }
        Reply::Received { len, crc } => {
            defmt::info!(
                "panel update: {=u32} bytes staged (CRC {=u32:#010x}); checking it, audio running",
                len,
                crc
            );
            let now = time::now_us();
            let gen = update::STAGE_GEN.load(Relaxed);
            critical_section::with(|cs| {
                *CHECK.borrow_ref_mut(cs) = Some(Checking { len, crc, gen, check: PackageCheck::new(), started: now, longest: 0 });
                CHECKED.borrow(cs).set(None);
            });
        }
    }
}

/// How a package's check ended ([`check_step`]).
pub enum Checked {
    /// Passed (`PANEL RECEIVED <crc>` sent): [`checked`] has it.  Its time and longest step (us).
    Passed { len: u32, us: u32, longest_us: u32 },
    /// Refused (`PANEL REFUSED <code>` sent) and dropped.
    Refused(PackageFault),
}

/// Check the package waiting for about `budget_us` (at least one step), interrupts on; `None`
/// until the verdict (or with nothing to check).  The package's bytes are read in place
/// (OCRAM2, written by this core); a transfer that takes the buffer meanwhile ends the check.
pub fn check_step(budget_us: u32) -> Option<Checked> {
    let t0 = time::now_us();
    let mut c = critical_section::with(|cs| CHECK.borrow_ref_mut(cs).take())?;
    let waiting = critical_section::with(|cs| RX.borrow_ref(cs).waiting());
    if waiting != Some((c.len, c.crc)) || update::STAGE_GEN.load(Relaxed) != c.gen {
        // replaced or dropped meanwhile
        return None;
    }
    // SAFETY: OCRAM2, the staging buffer, `len <= MAX_PACKAGE`; nothing writes it while the
    // package waits (a new transfer moves STAGE_GEN first, checked above, and runs only from
    // the logger's poll, not during this call)
    let package = unsafe { core::slice::from_raw_parts(ipc::STAGE_ADDR as *const u8, c.len as usize) };
    let verdict = loop {
        let s0 = time::now_us();
        let r = c.check.step(package, c.crc, CHECK_STEP);
        let now = time::now_us();
        c.longest = c.longest.max(now.wrapping_sub(s0));
        if r.is_some() || now.wrapping_sub(t0) >= budget_us {
            break r;
        }
    };
    let Some(v) = verdict else {
        critical_section::with(|cs| *CHECK.borrow_ref_mut(cs) = Some(c));
        return None;
    };
    Some(match v {
        Ok(_) => {
            critical_section::with(|cs| CHECKED.borrow(cs).set(Some((c.len, c.crc, c.gen))));
            queue(panel().text(b"RECEIVED").hex(c.crc));
            Checked::Passed { len: c.len, us: time::now_us().wrapping_sub(c.started), longest_us: c.longest }
        }
        Err(f) => {
            critical_section::with(|cs| RX.borrow_ref_mut(cs).drop_waiting());
            let code = if matches!(f, PackageFault::Transfer(_)) { BAD_TRANSFER } else { BAD_PACKAGE };
            queue(panel().text(b"REFUSED").hex(code as u32));
            Checked::Refused(f)
        }
    })
}

/// A package arriving: (bytes taken, of how many).
pub fn receiving() -> Option<(u32, u32)> {
    critical_section::with(|cs| RX.borrow_ref(cs).receiving())
}

/// A received package's check running: (bytes checked, of how many).
pub fn checking() -> Option<(u32, u32)> {
    critical_section::with(|cs| CHECK.borrow_ref(cs).as_ref().map(|c| (c.check.checked_bytes() as u32, c.len)))
}

/// The package waiting for its confirmation, checked: its length, CRC and the staging
/// generation it was staged in.
pub fn checked() -> Option<(u32, u32, u32)> {
    let c = critical_section::with(|cs| CHECKED.borrow(cs).get())?;
    let waiting = critical_section::with(|cs| RX.borrow_ref(cs).waiting());
    (waiting == Some((c.0, c.1))).then_some(c)
}

/// Drop the package waiting (cancelled, expired, or no way to confirm it); true if there was one.
pub fn drop_waiting() -> bool {
    critical_section::with(|cs| {
        CHECK.borrow_ref_mut(cs).take();
        CHECKED.borrow(cs).set(None);
        RX.borrow_ref_mut(cs).drop_waiting()
    })
}

/// The package `(len, crc)` is confirmed: the host stream is held (nothing replaces it) until
/// the job's verdict.  False if it is no longer the one waiting.
pub fn lock_waiting(len: u32, crc: u32) -> bool {
    critical_section::with(|cs| {
        CHECKED.borrow(cs).set(None);
        RX.borrow_ref_mut(cs).post_waiting(len, crc)
    })
}

/// A reply to the host about the package (`PANEL <text>`), from `staged.rs`.
pub fn say(text: &[u8], value: Option<u32>) {
    let l = panel().text(text);
    queue(match value {
        Some(v) => l.hex(v),
        None => l,
    });
}

/// A panel package arriving or its job posted: the M4's restart waits (`m4_restart`).  One only
/// waiting for its confirmation does not hold it (the M4 is not involved until the job is posted).
pub fn busy() -> bool {
    critical_section::with(|cs| {
        let rx = RX.borrow_ref(cs);
        !rx.idle() || rx.posted().is_some() || JOB.borrow(cs).get().is_some()
    })
}

/// After the radio and capture are stopped: the confirmed package ([`lock_waiting`]) to the M4.
/// False if the M4 already has a job (not expected: one job at a time); the host is told and
/// [`poll`] reports done.
pub fn post(len: u32, crc: u32) -> bool {
    queue(panel().text(b"PAUSED"));
    let sh = ipc::shared();
    match sh.panel.post(len, crc) {
        Some(seq) => {
            defmt::info!("panel update: job {=u32} posted to the M4", seq);
            let beat = sh.control.beat.load(Acquire);
            let now = time::now_us();
            critical_section::with(|cs| {
                JOB.borrow(cs).set(Some(Watch {
                    seq,
                    beat,
                    beat_us: now,
                    phase: phase::IDLE,
                    reported: 0,
                }))
            });
            true
        }
        None => {
            queue(panel().text(b"REFUSED").hex(JOB_RUNNING as u32));
            set_outcome(false, 0xFE);
            finish();
            false
        }
    }
}

fn finish() {
    critical_section::with(|cs| {
        JOB.borrow(cs).set(None);
        RX.borrow_ref_mut(cs).release();
    });
    DONE.store(true, Relaxed);
}

/// Queue the last line (`RESET`) before `main` resets the rack.
pub fn resetting() {
    queue(panel().text(b"RESET"));
}

/// From `usb_requests` and the maintenance loop: timeouts, the job's progress and outcome, the
/// replies out.  True once a posted job has its verdict and every reply has gone out.
pub fn poll() -> bool {
    let (receiving, job) = critical_section::with(|cs| {
        let rx = RX.borrow_ref(cs);
        (!rx.idle() && rx.posted().is_none(), JOB.borrow(cs).get())
    });
    if receiving {
        let now = time::now_us();
        if let Some(r) = critical_section::with(|cs| {
            RX.borrow(cs)
                .try_borrow_mut()
                .ok()
                .and_then(|mut rx| rx.poll_timeout(now))
        }) {
            handle(r);
        }
    }
    if let Some(mut w) = job {
        let now = time::now_us();
        let sh = ipc::shared();
        match sh.panel.outcome(w.seq) {
            Some(Some(Outcome::Installed)) => {
                defmt::info!(
                    "panel update: job {=u32} done, the Pico runs the new panel app",
                    w.seq
                );
                queue(panel().text(b"OK"));
                set_outcome(true, 0);
                finish();
            }
            Some(outcome) => {
                let (code, arg) = outcome.map_or((0, 0), |o| o.code());
                defmt::error!(
                    "panel update: job {=u32} failed, code {=u32} arg {=u32:#x} (2 length, 3 CRC, 4 package, 5 I2C, 6 status, 7 loader refused, 8 readback)",
                    w.seq,
                    code,
                    arg
                );
                queue(panel().text(b"ERR").hex(code).hex(arg));
                set_outcome(false, code);
                finish();
            }
            None => {
                let beat = sh.control.beat.load(Acquire);
                if beat != w.beat {
                    w.beat = beat;
                    w.beat_us = now;
                }
                if sh.control.ready.load(Acquire) == 3 || now.wrapping_sub(w.beat_us) > M4_GONE_US {
                    sh.panel.abandon(w.seq);
                    defmt::error!(
                        "panel update: the M4 stopped (ready {=u32}); job {=u32} given up",
                        sh.control.ready.load(Acquire),
                        w.seq
                    );
                    queue(panel().text(b"ERR M4"));
                    set_outcome(false, 0xFF);
                    finish();
                } else {
                    let ph = sh.panel.phase.load(Acquire);
                    let staged = sh.panel.staged.load(Relaxed);
                    let total = sh.panel.total.load(Relaxed);
                    // for the Updating screen and the API (the panel itself is in its loader by now)
                    if ph == phase::SEND {
                        crate::staged::sending(staged, total);
                    }
                    let moved = ph != w.phase
                        || staged >= w.reported.saturating_add(PROGRESS_BYTES)
                        || (staged == total && staged != w.reported);
                    if moved && queue_empty() {
                        let what: &[u8] = if ph == phase::CHECK {
                            b"CHECK"
                        } else {
                            b"SEND"
                        };
                        queue(panel().text(what).hex(staged).hex(total));
                        if ph != w.phase {
                            defmt::info!(
                                "panel update: phase {=u32} (1 check, 2 send), {=u32}/{=u32}",
                                ph,
                                staged,
                                total
                            );
                        }
                        w.phase = ph;
                        w.reported = staged;
                    }
                    critical_section::with(|cs| JOB.borrow(cs).set(Some(w)));
                }
            }
        }
    }
    flush();
    DONE.load(Relaxed) && queue_empty()
}
