// SPDX-License-Identifier: AGPL-3.0-or-later
//! Prototype WebAssembly wrapper over `osrf-chanplan` for the RFutils fit check.
//!
//! Raw C ABI, no wasm-bindgen: the host writes f64 values into `cp_in()`, calls an entry point
//! with f64 scalars, and reads f64 results from `cp_out()`.  Frequencies and widths are Hz (exact
//! in f64 up to 2^53).  A guard of NaN means "this product kind is off for this victim" (`None`).
//!
//! Carrier record (`REC` f64 values):
//!   0 centre, 1 occupied width, 2 -30 dB width (0 = unknown), 3 tx_tx guard,
//!   4 im3_2tx, 5 im3_3tx, 6 im5_2tx, 7 im5_3tx, 8 im7_2tx guards, 9 class (0 mic, 1 WMAS)
#![no_std]

use core::ptr::{addr_of, addr_of_mut};
use osrf_chanplan::device::{self, Class, Device, Guards, Spectrum};
use osrf_chanplan::imd::{self, Carrier, Kind, Options, View, WidthBasis};
use osrf_chanplan::region::{self, Env, Refusal};
use osrf_chanplan::search::{self, Limits, Problem, Scratch};
use osrf_chanplan::{Hz, Span};

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

const REC: usize = 10;
const MAXC: usize = 64;
const IN_LEN: usize = MAXC * REC + 256;
const OUT_LEN: usize = 16 * 1024;
const MAXCAND: usize = 4096;
const SLAB: usize = MAXCAND * (search::MAX_SET + 1);

static mut IN: [f64; IN_LEN] = [0.0; IN_LEN];
static mut OUT: [f64; OUT_LEN] = [0.0; OUT_LEN];
static mut CANDS: [Hz; MAXCAND] = [0; MAXCAND];
static mut UB: [u16; MAXCAND + 1] = [0; MAXCAND + 1];
static mut IDX: [u16; SLAB] = [0; SLAB];
static mut MG: [Hz; SLAB] = [0; SLAB];

#[no_mangle]
pub extern "C" fn cp_in() -> *mut f64 {
    addr_of_mut!(IN) as *mut f64
}
#[no_mangle]
pub extern "C" fn cp_out() -> *const f64 {
    addr_of!(OUT) as *const f64
}
#[no_mangle]
pub extern "C" fn cp_in_len() -> u32 {
    IN_LEN as u32
}
#[no_mangle]
pub extern "C" fn cp_out_len() -> u32 {
    OUT_LEN as u32
}

fn inp() -> &'static [f64; IN_LEN] {
    unsafe { &*addr_of!(IN) }
}
fn out() -> &'static mut [f64; OUT_LEN] {
    unsafe { &mut *addr_of_mut!(OUT) }
}

fn opt_guard(x: f64) -> Option<Hz> {
    if x.is_nan() {
        None
    } else {
        Some(x as Hz)
    }
}

fn basis(b: f64) -> Options {
    Options {
        basis: match b as u32 {
            1 => WidthBasis::Skirt,
            2 => WidthBasis::Point,
            _ => WidthBasis::Occupied,
        },
    }
}

const TEMPLATE: Device<'static> = Device {
    name: "",
    radio_profile: "",
    summary: "",
    class: Class::WirelessMic,
    spectrum: Spectrum {
        occupied: 0,
        skirt: 0,
        mask40: 0,
    },
    tuning: &[],
    min_edge: 0,
    raster: 0,
    guards: Guards {
        tx_tx: 0,
        im3_2tx: None,
        im3_3tx: None,
        im5_2tx: None,
        im5_3tx: None,
        im7_2tx: None,
        forbidden: 0,
    },
    provisional: true,
    source: "",
};

/// Devices and centres for `n` carrier records starting at `IN[off]`.
fn read_devices(off: usize, n: usize) -> ([Device<'static>; MAXC], [Hz; MAXC]) {
    let mut devs = [TEMPLATE; MAXC];
    let mut centres = [0 as Hz; MAXC];
    let a = inp();
    for i in 0..n.min(MAXC) {
        let r = &a[off + i * REC..off + (i + 1) * REC];
        centres[i] = r[0] as Hz;
        devs[i].spectrum = Spectrum {
            occupied: r[1] as Hz,
            skirt: r[2] as Hz,
            mask40: 0,
        };
        devs[i].guards = Guards {
            tx_tx: r[3] as Hz,
            im3_2tx: opt_guard(r[4]),
            im3_3tx: opt_guard(r[5]),
            im5_2tx: opt_guard(r[6]),
            im5_3tx: opt_guard(r[7]),
            im7_2tx: opt_guard(r[8]),
            forbidden: 0,
        };
        devs[i].class = if r[9] as u32 == 1 {
            Class::Wmas
        } else {
            Class::WirelessMic
        };
    }
    (devs, centres)
}

fn kind_code(k: Kind) -> f64 {
    match k {
        Kind::TxTx => 0.0,
        Kind::Im3x2 => 1.0,
        Kind::Im3x3 => 2.0,
        Kind::Im5x2 => 3.0,
        Kind::Im5x3 => 4.0,
        Kind::Im7x2 => 5.0,
    }
}

const TERM: usize = 14;

/// Assess `n` carriers from `IN` (the first `n_chosen` are being placed, the rest are fixed).
/// OUT[0] worst margin (any term), OUT[1] worst product margin, OUT[2] conflicts written, then
/// per conflict (margin < 0): kind, k0, k1, k2, s0, s1, s2, n_sources, victim, product lo,
/// product hi, gap, guard, margin.  Returns the number of conflicts found (may exceed written).
#[no_mangle]
pub extern "C" fn cp_assess(n: f64, n_chosen: f64, b: f64) -> f64 {
    let n = (n as usize).min(MAXC);
    let nc = (n_chosen as usize).min(n);
    let (devs, centres) = read_devices(0, n);
    let mut cs = [Carrier::new(0, &devs[0]); MAXC];
    for i in 0..n {
        cs[i] = Carrier::new(centres[i], &devs[i]);
    }
    let view = View::new(&cs[..nc], &cs[nc..n]);
    let opts = basis(b);
    let o = out();
    let w = imd::assess(&view, None, &opts);
    o[0] = w.any.map(|t| t.margin as f64).unwrap_or(f64::INFINITY);
    o[1] = w.imd.map(|t| t.margin as f64).unwrap_or(f64::INFINITY);
    let mut found = 0usize;
    let mut written = 0usize;
    imd::walk(&view, None, &opts, |t| {
        if t.margin < 0 {
            found += 1;
            let at = 3 + written * TERM;
            if at + TERM <= OUT_LEN {
                let v = [
                    kind_code(t.kind),
                    t.coeffs[0] as f64,
                    t.coeffs[1] as f64,
                    t.coeffs[2] as f64,
                    t.sources[0] as f64,
                    t.sources[1] as f64,
                    t.sources[2] as f64,
                    t.n_sources as f64,
                    t.victim as f64,
                    t.product.lo as f64,
                    t.product.hi as f64,
                    t.gap as f64,
                    t.guard as f64,
                    t.margin as f64,
                ];
                o[at..at + TERM].copy_from_slice(&v);
                written += 1;
            }
        }
        true
    });
    o[2] = written as f64;
    found as f64
}

/// Smallest margin of the terms involving carrier `idx` among `n` carriers (all being placed),
/// stopping early below 0.  +inf when no term applies.
#[no_mangle]
pub extern "C" fn cp_margin_involving(n: f64, idx: f64, b: f64) -> f64 {
    let n = (n as usize).min(MAXC);
    let (devs, centres) = read_devices(0, n);
    let mut cs = [Carrier::new(0, &devs[0]); MAXC];
    for i in 0..n {
        cs[i] = Carrier::new(centres[i], &devs[i]);
    }
    let view = View::new(&cs[..n], &[]);
    let m = imd::margin_floor(&view, Some(idx as usize), &basis(b), 0);
    if m == Hz::MAX {
        f64::INFINITY
    } else {
        m as f64
    }
}

fn refusal_code(r: Refusal) -> (f64, f64) {
    match r {
        Refusal::NotTunable => (1.0, 0.0),
        Refusal::BelowMinEdge => (2.0, 0.0),
        Refusal::OffRaster => (3.0, 0.0),
        Refusal::OutsideBand => (4.0, 0.0),
        Refusal::ClassNotAllowed => (5.0, 0.0),
        Refusal::TooWide => (6.0, 0.0),
        Refusal::StraddlesTvChannel => (7.0, 0.0),
        Refusal::ExcludedTvChannel(c) => (8.0, c as f64),
        Refusal::Forbidden(i) => (9.0, i as f64),
    }
}

#[no_mangle]
pub extern "C" fn cp_device_count() -> f64 {
    device::BUILTIN.len() as f64
}

/// Built-in device `i` into OUT: occupied, skirt, mask40, tuning span count, then lo/hi pairs.
#[no_mangle]
pub extern "C" fn cp_device_info(i: f64) -> f64 {
    let Some(d) = device::BUILTIN.get(i as usize) else {
        return -1.0;
    };
    let o = out();
    o[0] = d.spectrum.occupied as f64;
    o[1] = d.spectrum.skirt as f64;
    o[2] = d.spectrum.mask40 as f64;
    o[3] = d.tuning.len() as f64;
    for (k, t) in d.tuning.iter().enumerate() {
        o[4 + 2 * k] = t.lo as f64;
        o[5 + 2 * k] = t.hi as f64;
    }
    o[4 + 2 * d.tuning.len()] = d.min_edge as f64;
    o[5 + 2 * d.tuning.len()] = d.guards.tx_tx as f64;
    0.0
}

fn read_excl(off: usize, n: usize, buf: &mut [u8; 64]) -> usize {
    let a = inp();
    let n = n.min(64);
    for i in 0..n {
        buf[i] = a[off + i] as u8;
    }
    n
}

/// May built-in device `dev` sit at `centre` in region `reg` with the `n_excl` excluded TV
/// channels at IN[0..]?  0 = yes (OUT[0] TV channel or 0, OUT[1] power mW), else a refusal code
/// (OUT[0] the excluded channel or forbidden index).
#[no_mangle]
pub extern "C" fn cp_place(dev: f64, reg: f64, centre: f64, n_excl: f64) -> f64 {
    let (Some(d), Some(r)) = (
        device::BUILTIN.get(dev as usize),
        region::REGIONS.get(reg as usize),
    ) else {
        return -1.0;
    };
    let mut ex = [0u8; 64];
    let ne = read_excl(0, n_excl as usize, &mut ex);
    let env = Env {
        region: r,
        excluded_tv: &ex[..ne],
        forbidden: &[],
    };
    let o = out();
    match region::place(d, &env, centre as Hz) {
        Ok(p) => {
            o[0] = p.channel.unwrap_or(0) as f64;
            o[1] = p.power_mw as f64;
            0.0
        }
        Err(e) => {
            let (c, x) = refusal_code(e);
            o[0] = x;
            c
        }
    }
}

/// Best set of built-in device `dev` in region `reg` inside [win_lo, win_hi], among `n_fixed`
/// fixed carrier records at IN[0..] and `n_excl` excluded TV channels after them.  OUT[0] count,
/// OUT[1] worst margin, OUT[2] exhaustive, OUT[3] checks, OUT[4] candidates, OUT[5..] centres.
#[no_mangle]
pub extern "C" fn cp_best_set(
    dev: f64,
    reg: f64,
    win_lo: f64,
    win_hi: f64,
    step: f64,
    n_fixed: f64,
    n_excl: f64,
    max_n: f64,
    budget: f64,
    b: f64,
) -> f64 {
    let (Some(d), Some(r)) = (
        device::BUILTIN.get(dev as usize),
        region::REGIONS.get(reg as usize),
    ) else {
        return -1.0;
    };
    let nf = (n_fixed as usize).min(MAXC);
    let (devs, centres) = read_devices(0, nf);
    let mut fixed = [Carrier::new(0, &devs[0]); MAXC];
    for i in 0..nf {
        fixed[i] = Carrier::new(centres[i], &devs[i]);
    }
    let mut ex = [0u8; 64];
    let ne = read_excl(nf * REC, n_excl as usize, &mut ex);
    let env = Env {
        region: r,
        excluded_tv: &ex[..ne],
        forbidden: &[],
    };
    let p = Problem {
        dev: d,
        env: &env,
        fixed: &fixed[..nf],
        opts: basis(b),
    };
    let cands = unsafe { &mut *addr_of_mut!(CANDS) };
    let nc = search::candidates(&p, Span::new(win_lo as Hz, win_hi as Hz), step as Hz, cands);
    let mut scratch = Scratch {
        ub: unsafe { &mut *addr_of_mut!(UB) },
        idx: unsafe { &mut *addr_of_mut!(IDX) },
        margin: unsafe { &mut *addr_of_mut!(MG) },
    };
    let f = search::best_set(
        &p,
        &cands[..nc],
        &mut scratch,
        Limits {
            max_n: max_n as usize,
            budget: budget as u32,
        },
    );
    let o = out();
    o[0] = f.n as f64;
    o[1] = if f.margin == Hz::MAX {
        f64::INFINITY
    } else {
        f.margin as f64
    };
    o[2] = if f.exhaustive { 1.0 } else { 0.0 };
    o[3] = f.checks as f64;
    o[4] = nc as f64;
    for (i, c) in f.centres().iter().enumerate() {
        o[5 + i] = *c as f64;
    }
    f.n as f64
}
