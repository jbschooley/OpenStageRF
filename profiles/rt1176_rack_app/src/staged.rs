// SPDX-License-Identifier: AGPL-3.0-or-later
//! A staged update waits for a person (docs/VISIONCB_FIRMWARE_UPDATER.md FU16; owner's decision
//! 2026-10-26: plugging a USB host in and sending data must never stop a show).
//!
//! From the USB task ([`poll`], every pass): the receive-time checks of a staged rack image
//! (`update::check_step`) and panel package (`pico_update::check_step`) a few steps at a time,
//! audio running; a checked one is offered (`osrf_rt1176_ipc::confirm`): `WAITING <seconds>` to
//! the host, the offer published in the shared block for the M4, which shows it to the front panel
//! (a two-step prompt) and the control API (`GET /api/v1/update`, `POST .../confirm|cancel`).
//! Audio keeps running until a person confirms it there; then `CONFIRMED`, the image is locked
//! (no new header replaces it) and [`confirmed`] hands it to `main`, which stops the audio and
//! runs the update as before.  A cancel (`CANCELLED`) or nobody deciding within
//! `confirm::TIMEOUT_US` (`EXPIRED`) drops it; a new transfer replaces it (`REPLACED`).
//!
//! With `unattended-update` (development benches) a checked image is confirmed at once, as
//! before this step existed.  Without `http-api` nothing can confirm (no panel System screens,
//! no API): a checked image is dropped at once (`NOCONFIRM`).
use core::cell::RefCell;
use core::sync::atomic::Ordering::Relaxed;

use critical_section::Mutex;
use osrf_rt1176_ipc::{
    self as ipc,
    confirm::{self, kind, Ended, Gate, Waiting},
};

use crate::{time, update};

/// The checks' share of each pass of the USB task (each check, at least one step): about one
/// step a pass.  The USB task shares the encoder's executor; 100 us here (one or two 1 KiB CRC
/// steps a pass) underran the radio port's ring during a rack image's check, measured
/// 2026-10-27 (update.rs `CRC_STEP`).
const CHECK_BUDGET_US: u32 = 20;

/// Whether a staged update waits for a person (module comment).
pub const CONFIRM: bool = !cfg!(feature = "unattended-update");
/// Whether this image can confirm one (the panel's System screens and the API are `http-api`'s).
const CAN_CONFIRM: bool = cfg!(feature = "http-api");

/// A confirmed update for `main` to run.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Go {
    Rack { len: usize, crc: u32 },
    #[allow(dead_code)]
    Panel { len: u32, crc: u32 },
    /// A signed firmware package (`pkg.rs`).
    #[allow(dead_code)]
    Package { len: u32, crc: u32 },
}

/// This module's kind for a firmware package (`pkg.rs`); offered to the M4 as `kind::RACK` (the
/// panel's prompt says "Main"; the API names the package from `ipc::package::Summary`).
const PACKAGE: u32 = 0x100;

/// The kind the shared block shows for `k`.
fn shown_kind(k: u32) -> u32 {
    if k == PACKAGE {
        kind::RACK
    } else {
        k
    }
}

struct Offered {
    id: u32,
    kind: u32,
    len: u32,
    crc: u32,
    /// `update::STAGE_GEN` when it was staged.
    gen: u32,
}

struct St {
    gate: Gate,
    offered: Option<Offered>,
    /// What the shared block shows ([`show`]).
    shown: Option<Waiting>,
    go: Option<Go>,
}

static ST: Mutex<RefCell<St>> = Mutex::new(RefCell::new(St { gate: Gate::new(), offered: None, shown: None, go: None }));

/// Publish `w` for the M4 (the API, the panel's prompt and Updating screen) when it differs from
/// what is shown: a new offer, phase or second, or progress moved by a percent or more.
fn show(st: &mut St, w: Option<Waiting>) {
    let same = match (&st.shown, &w) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            let step = (b.total / 100).max(1);
            (a.id, a.kind, a.phase, a.step, a.left_s, a.total) == (b.id, b.kind, b.phase, b.step, b.left_s, b.total)
                && a.done.abs_diff(b.done) < step
                && (b.done != b.total || a.done == b.done)
        }
        _ => false,
    };
    if !same {
        ipc::shared().confirm.publish(w);
        st.shown = w;
    }
}

/// An upload arriving or being checked, as shown while nothing is offered.
fn activity() -> Option<Waiting> {
    use confirm::phase;
    let a = |kind, phase, done: usize, total: usize| Waiting {
        id: confirm::activity_id(update::STAGE_GEN.load(Relaxed)),
        kind,
        phase,
        len: total as u32,
        crc: 0,
        left_s: 0,
        step: confirm::step::NONE,
        done: done as u32,
        total: total as u32,
        reason: 0,
    };
    if let Some((d, t)) = update::receiving() {
        return Some(a(kind::RACK, phase::UPLOADING, d, t));
    }
    if let Some((d, t)) = update::checking() {
        return Some(a(kind::RACK, phase::CHECKING, d, t));
    }
    #[cfg(feature = "fw-update")]
    {
        if let Some((d, t)) = crate::pkg::receiving() {
            return Some(a(kind::RACK, phase::UPLOADING, d, t));
        }
        if let Some((d, t)) = crate::pkg::checking() {
            return Some(a(kind::RACK, phase::CHECKING, d, t));
        }
        if let Some((d, t)) = crate::pico_update::receiving() {
            return Some(a(kind::PANEL, phase::UPLOADING, d as usize, t as usize));
        }
        if let Some((d, t)) = crate::pico_update::checking() {
            return Some(a(kind::PANEL, phase::CHECKING, d as usize, t as usize));
        }
    }
    None
}

/// The confirmed update is being installed (`kind`, `len` bytes): the Updating screen's
/// component; `update::apply`'s progress callback ([`on_progress`]) then fills in the steps.
pub fn installing(kind: u32, len: u32) {
    critical_section::with(|cs| {
        let mut st = ST.borrow_ref_mut(cs);
        let id = st.shown.map_or(confirm::activity_id(update::STAGE_GEN.load(Relaxed)), |w| w.id);
        let w = Waiting { id, kind, phase: confirm::phase::INSTALLING, len, crc: 0, left_s: 0, step: confirm::step::NONE, done: 0, total: len, reason: 0 };
        show(&mut st, Some(w));
    });
    update::set_progress(on_progress);
}

/// A package's apply progress (`pkg.rs`), as `update::apply`'s.
#[allow(dead_code)]
pub fn progress(step: u32, done: u32, total: u32) {
    on_progress(step, done, total)
}

/// `update::apply`'s progress (interrupts masked: plain stores to the shared block, which the M4
/// keeps showing on the panel while this core writes the NOR).
fn on_progress(step: u32, done: u32, total: u32) {
    let b = &ipc::shared().confirm;
    b.step.store(step, Relaxed);
    b.done.store(done, Relaxed);
    b.total.store(total, Relaxed);
}

/// A panel job's progress (`pico_update::poll`): sending `done` of `total` app bytes.
#[allow(dead_code)]
pub fn sending(done: u32, total: u32) {
    on_progress(confirm::step::SEND, done, total);
}

/// The install's outcome for the Updating screen: done, or failed at `step` with `status`
/// (its low byte shown).  The caller holds the rack up a moment before it resets so the panel
/// can show it.
pub fn finished(ok: bool, step: u32, status: i32) {
    critical_section::with(|cs| {
        let mut st = ST.borrow_ref_mut(cs);
        let b = &ipc::shared().confirm;
        let Some(mut w) = st.shown else { return };
        w.phase = if ok { confirm::phase::DONE } else { confirm::phase::FAILED };
        w.step = if ok { b.step.load(Relaxed) } else { step };
        w.done = b.done.load(Relaxed);
        w.total = b.total.load(Relaxed);
        w.reason = status as u32 & 0xFF;
        st.shown = None;
        show(&mut st, Some(w));
    });
}

/// The confirmed update, once there is one (it stays: `main` runs it and the rack resets).
pub fn confirmed() -> Option<Go> {
    critical_section::with(|cs| ST.borrow_ref(cs).go)
}

/// To the host that sent `kind`: the rack updater's replies, or the panel's (`PANEL ...`).
fn say(kind: u32, text: &[u8], value: Option<u32>) {
    if kind == kind::PANEL {
        #[cfg(feature = "fw-update")]
        crate::pico_update::say(text, value);
    } else {
        match value {
            Some(v) => update::reply_hex(text, v),
            None => update::reply(text),
        }
    }
}

fn name(kind: u32) -> &'static str {
    match kind {
        kind::PANEL => "panel package",
        PACKAGE => "firmware package",
        _ => "rack image",
    }
}

/// The staged image `o` is still there, checked, unreplaced.
fn still_there(o: &Offered) -> bool {
    if update::STAGE_GEN.load(Relaxed) != o.gen {
        return false;
    }
    match o.kind {
        kind::RACK => update::pending() == Some((o.len as usize, o.crc)),
        #[cfg(feature = "fw-update")]
        kind::PANEL => crate::pico_update::checked().is_some_and(|(l, c, _)| (l, c) == (o.len, o.crc)),
        #[cfg(feature = "fw-update")]
        PACKAGE => crate::pkg::checked().is_some_and(|(l, c, _)| (l, c) == (o.len, o.crc)),
        _ => false,
    }
}

fn drop_staged(kind: u32) {
    match kind {
        #[cfg(feature = "fw-update")]
        kind::PANEL => {
            crate::pico_update::drop_waiting();
        }
        #[cfg(feature = "fw-update")]
        PACKAGE => {
            crate::pkg::drop_waiting();
        }
        _ => {
            update::drop_waiting();
        }
    }
}

/// Lock the confirmed image against replacement; false if it is gone.
fn lock(kind: u32, len: u32, crc: u32) -> bool {
    match kind {
        kind::RACK => update::lock_waiting(len as usize, crc),
        #[cfg(feature = "fw-update")]
        kind::PANEL => crate::pico_update::lock_waiting(len, crc),
        #[cfg(feature = "fw-update")]
        PACKAGE => crate::pkg::lock_waiting(len, crc),
        _ => false,
    }
}

fn go(kind: u32, len: u32, crc: u32) -> Go {
    match kind {
        kind::PANEL => Go::Panel { len, crc },
        PACKAGE => Go::Package { len, crc },
        _ => Go::Rack { len: len as usize, crc },
    }
}

/// One pass of the USB task (module comment); the confirmed update, if any, as [`confirmed`].
/// Not inlined: it runs from OCRAM (build.rs `OCRAM_CODE`), not in the USB task's ITCM code.
#[inline(never)]
pub fn poll() -> Option<Go> {
    if let Some(g) = confirmed() {
        return Some(g);
    }
    match update::check_step(CHECK_BUDGET_US) {
        Some(update::Checked::Passed { len, crc, us, longest_us, steps, copy_us, sdram }) => defmt::info!(
            "update: rack image of {=usize} bytes (CRC {=u32:#010x}) staged in {=str}, checked in {=u32} us, audio running ({=u32} steps, longest {=u32} us; longest copy of received bytes {=u32} us)",
            len,
            crc,
            if sdram { "the SDRAM" } else { "OCRAM2" },
            us,
            steps,
            longest_us,
            copy_us
        ),
        Some(update::Checked::Refused(update::Failed(step, status))) => defmt::warn!(
            "update: rack image refused by its check (step {=u32}, status {=i32}); nothing written",
            step,
            status
        ),
        None => {}
    }
    #[cfg(feature = "fw-update")]
    match crate::pico_update::check_step(CHECK_BUDGET_US) {
        Some(crate::pico_update::Checked::Passed { len, us, longest_us }) => defmt::info!(
            "panel update: package of {=u32} bytes checked in {=u32} us, audio running (longest step {=u32} us)",
            len,
            us,
            longest_us
        ),
        Some(crate::pico_update::Checked::Refused(f)) => {
            let why = match f {
                osrf_panel::update::PackageFault::Transfer(_) => "the transfer's CRC-32",
                osrf_panel::update::PackageFault::Header(_) => "the .osp header",
                osrf_panel::update::PackageFault::Image => "the app's length, CRC-32, SHA-256 or vectors",
            };
            defmt::warn!("panel update: package refused by its check ({=str}); dropped", why)
        }
        None => {}
    }
    #[cfg(feature = "fw-update")]
    match crate::pkg::check_step(CHECK_BUDGET_US) {
        Some(crate::pkg::Checked::Staged { len, us, longest_us, steps }) => defmt::info!(
            "package: {=usize} bytes staged in the SDRAM and checked in {=u32} us, audio running ({=u32} steps, longest {=u32} us)",
            len,
            us,
            steps,
            longest_us
        ),
        Some(crate::pkg::Checked::Same) => defmt::warn!("package: every component is already what its target runs; nothing to do, dropped"),
        Some(crate::pkg::Checked::Refused(code)) => defmt::warn!("package: refused ({=u32:#x}); nothing written", code),
        None => {}
    }
    let now = time::now_us();
    let board = &ipc::shared().confirm;
    let go = critical_section::with(|cs| {
        let mut st = ST.borrow_ref_mut(cs);
        let st = &mut *st;
        // the offer's image gone (a new transfer took the buffer, or it was dropped)
        if let Some(o) = st.offered.as_ref().filter(|o| !still_there(o)) {
            let k = o.kind;
            st.gate.withdraw();
            st.offered = None;
            defmt::warn!("update: the {=str} waiting for confirmation is replaced by a new transfer", name(k));
            say(k, b"REPLACED", None);
        }
        if st.offered.is_none() {
            let gen = update::STAGE_GEN.load(Relaxed);
            let candidate = update::pending().map(|(l, c)| (kind::RACK, l as u32, c));
            #[cfg(feature = "fw-update")]
            let candidate = candidate.or_else(|| crate::pico_update::checked().filter(|c| c.2 == gen).map(|(l, c, _)| (kind::PANEL, l, c)));
            #[cfg(feature = "fw-update")]
            let candidate = candidate.or_else(|| crate::pkg::checked().filter(|c| c.2 == gen).map(|(l, c, _)| (PACKAGE, l, c)));
            if let Some((k, len, crc)) = candidate {
                if !CONFIRM {
                    if lock(k, len, crc) {
                        defmt::warn!("update: {=str} checked; written at once (unattended-update build)", name(k));
                        let id = confirm::activity_id(gen);
                        show(st, Some(Waiting { id, kind: shown_kind(k), phase: confirm::phase::INSTALLING, len, crc, left_s: 0, step: 0, done: 0, total: len, reason: 0 }));
                        return Some(go(k, len, crc));
                    }
                } else if !CAN_CONFIRM {
                    drop_staged(k);
                    defmt::error!(
                        "update: {=str} checked but dropped: this image has no way to confirm it (no http-api: no panel System screens, no API); build with http-api, or unattended-update on a bench",
                        name(k)
                    );
                    say(k, b"NOCONFIRM", None);
                } else {
                    let id = st.gate.offer(shown_kind(k), len, crc, now);
                    st.offered = Some(Offered { id, kind: k, len, crc, gen });
                    let left = confirm::TIMEOUT_US / 1_000_000;
                    defmt::warn!(
                        "update: {=str} of {=u32} bytes (CRC {=u32:#010x}) staged and checked; audio keeps running until it is confirmed on the front panel or through the control API (dropped in {=u32} s)",
                        name(k),
                        len,
                        crc,
                        left
                    );
                    say(k, b"WAITING", Some(left));
                }
            }
        }
        let Some(o) = st.offered.as_ref() else {
            // nothing offered: an upload arriving or being checked, or nothing
            let w = activity();
            show(st, w);
            return None;
        };
        let (id, k) = (o.id, o.kind);
        let ended = st.gate.poll(now, board.decision());
        match ended {
            None => {
                let w = st.gate.waiting(now);
                show(st, w);
                None
            }
            Some(Ended::Confirmed { len, crc, .. }) => {
                st.offered = None;
                if !lock(k, len, crc) {
                    // not expected: still_there just held
                    show(st, None);
                    return None;
                }
                show(st, Some(Waiting { id, kind: shown_kind(k), phase: confirm::phase::INSTALLING, len, crc, left_s: 0, step: 0, done: 0, total: len, reason: 0 }));
                defmt::warn!("update: {=str} confirmed; stopping the audio for the update", name(k));
                say(k, b"CONFIRMED", None);
                Some(go(k, len, crc))
            }
            Some(e) => {
                st.offered = None;
                drop_staged(k);
                show(st, None);
                if matches!(e, Ended::Cancelled { .. }) {
                    defmt::warn!("update: {=str} cancelled (front panel or control API); dropped, audio untouched", name(k));
                    say(k, b"CANCELLED", None);
                } else {
                    defmt::warn!("update: nobody confirmed the {=str} within 5 minutes; dropped, audio untouched", name(k));
                    say(k, b"EXPIRED", None);
                }
                None
            }
        }
    });
    if let Some(g) = go {
        critical_section::with(|cs| ST.borrow_ref_mut(cs).go = Some(g));
    }
    go
}
