// SPDX-License-Identifier: AGPL-3.0-or-later
//! Candidate frequencies, the compatible-set search, and TV-channel windows for groups.
//!
//! The search is a depth-first branch and bound over candidates in frequency order.  It maximises
//! the number of carriers, then the worst margin.  Its first descent is the greedy lowest-first
//! fill, so a search stopped by its node budget still returns at least that.  The count bound is
//! exact for the spacing constraint alone (the most carriers at `Device::min_spacing` among the
//! remaining candidates), and margins only fall as carriers are added, so a branch that cannot
//! beat the best on count, or tie it with a better margin, is cut.  Same inputs, same result: no
//! randomness, no hashing, no floating point.
//!
//! Memory: candidates and the bound table are caller buffers (8 + 2 bytes per candidate); the
//! working set is `MAX_SET` carriers on the stack.  Cost per node is one incremental margin
//! (O(n^3) for 3-transmitter products of n carriers).

use crate::device::Device;
use crate::imd::{self, Carrier, Options, View, Worst};
use crate::region::{place, Env, Segment};
use crate::{Hz, Span};

/// Most carriers in one set (chosen, not counting fixed ones).
pub const MAX_SET: usize = 32;

/// What to place, where, among what.
#[derive(Clone, Copy, Debug)]
pub struct Problem<'a> {
    pub dev: &'a Device<'a>,
    pub env: &'a Env<'a>,
    /// Carriers already on air (other systems, other racks): sources and victims, never moved.
    pub fixed: &'a [Carrier<'a>],
    pub opts: Options,
}

/// Fills `out` with the centres where one carrier of `p.dev` may sit with its occupied span
/// inside `window`, ascending.  Within each placement region (a TV channel for a WMAS, else a
/// segment) it takes the lowest legal centre, then every `step` above it, then the highest
/// legal centre.  Candidates already in conflict with a fixed carrier are dropped.  Returns the
/// count (at most `out.len()`).
pub fn candidates(p: &Problem, window: Span, step: Hz, out: &mut [Hz]) -> usize {
    let dev = p.dev;
    let raster = dev.raster.max(1);
    let step = ((step.max(raster) + raster - 1) / raster) * raster;
    let b = dev.spectrum.occupied;
    let mut n = 0;
    let mut last = Hz::MIN;
    for seg in p.env.region.segments.iter() {
        if !seg.allows(dev.class) {
            continue;
        }
        let mut push_region = |r: Span, n: &mut usize, last: &mut Hz| {
            let r = Span::new(r.lo.max(window.lo), r.hi.min(window.hi));
            // The floor (`place`'s BelowMinEdge) as a lower bound, so the first candidate is the
            // lowest centre it allows rather than the next step above a refused one.
            let lo = (r.lo + b / 2).max(dev.lowest_centre());
            let hi = r.hi - (b - b / 2);
            if hi < lo {
                return;
            }
            for t in dev.tuning.iter() {
                let a = lo.max(t.lo);
                let z = hi.min(t.hi);
                if z < a {
                    continue;
                }
                let a = a.div_euclid(raster) * raster
                    + if a.rem_euclid(raster) != 0 { raster } else { 0 };
                let z = z.div_euclid(raster) * raster;
                let mut f = a;
                loop {
                    if f > z {
                        break;
                    }
                    try_push(p, f, out, n, last);
                    if f == z {
                        break;
                    }
                    f = (f + step).min(z);
                }
            }
        };
        if seg.channelised() && region_per_channel(seg, dev) {
            let first = seg.first_channel;
            let last_ch = seg.last_channel().unwrap_or(first);
            for ch in first..=last_ch {
                if let Some(s) = seg.channel_span(ch) {
                    push_region(s, &mut n, &mut last);
                }
            }
        } else {
            push_region(seg.span, &mut n, &mut last);
        }
    }
    n
}

fn region_per_channel(seg: &Segment, dev: &Device) -> bool {
    match dev.class {
        crate::device::Class::Wmas => seg.wmas.map(|w| w.single_channel).unwrap_or(false),
        crate::device::Class::WirelessMic => false,
    }
}

fn try_push(p: &Problem, f: Hz, out: &mut [Hz], n: &mut usize, last: &mut Hz) {
    if *n >= out.len() || f <= *last {
        return;
    }
    if place(p.dev, p.env, f).is_err() {
        return;
    }
    if !p.fixed.is_empty() {
        let c = [Carrier::new(f, p.dev)];
        let view = View::new(&c, p.fixed);
        if imd::margin_floor(&view, Some(0), &p.opts, 0) < 0 {
            return;
        }
    }
    out[*n] = f;
    *n += 1;
    *last = f;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Stop growing a set at this many carriers (at most `MAX_SET`).
    pub max_n: usize,
    /// Candidate checks (one incremental margin each) before giving up on proving the result
    /// best.  This bounds the run time; the result is still compatible when it runs out.
    pub budget: u32,
}

/// The best set found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub n: usize,
    pub centres: [Hz; MAX_SET],
    /// Worst margin, `Hz::MAX` when no term applies (one carrier and nothing fixed).
    pub margin: Hz,
    /// The search finished inside its budget, so no better set exists among the candidates.
    pub exhaustive: bool,
    /// Candidate checks used.
    pub checks: u32,
}

impl Found {
    pub fn centres(&self) -> &[Hz] {
        &self.centres[..self.n]
    }
}

/// Working memory for [`best_set`].  `ub` needs one more entry than there are candidates; `idx`
/// and `margin` (the same length) hold the candidate lists of every level of the search, so
/// `candidates * (deepest set + 1)` entries always suffice and a fraction of that usually does.
/// Running out counts as running out of budget.
pub struct Scratch<'s> {
    pub ub: &'s mut [u16],
    pub idx: &'s mut [u16],
    pub margin: &'s mut [Hz],
}

struct Dfs<'p, 'a, 's> {
    p: &'p Problem<'a>,
    cands: &'p [Hz],
    ub: &'s [u16],
    idx: &'s mut [u16],
    mg: &'s mut [Hz],
    lim: Limits,
    set: [Carrier<'a>; MAX_SET],
    n: usize,
    best: Found,
    checks: u32,
    out_of_budget: bool,
}

impl<'p, 'a, 's> Dfs<'p, 'a, 's> {
    /// Explores extensions of the current set by the candidates listed at `idx[start..start +
    /// len]`, each already known to fit the set, with its incremental margin in `mg`.
    fn run(&mut self, start: usize, len: usize, margin: Hz) {
        if self.n > self.best.n || (self.n == self.best.n && margin > self.best.margin) {
            self.best.n = self.n;
            for i in 0..self.n {
                self.best.centres[i] = self.set[i].centre;
            }
            self.best.margin = margin;
        }
        if self.out_of_budget || self.n >= self.lim.max_n {
            return;
        }
        for pos in 0..len {
            let ci = self.idx[start + pos] as usize;
            let mi = self.mg[start + pos];
            let bound = (self.n + (self.ub[ci] as usize).min(len - pos)).min(self.lim.max_n);
            if bound < self.best.n || (bound == self.best.n && margin <= self.best.margin) {
                break;
            }
            let new_margin = margin.min(mi);
            if bound == self.best.n && new_margin <= self.best.margin {
                continue;
            }
            self.set[self.n] = Carrier::new(self.cands[ci], self.p.dev);
            self.n += 1;
            // The candidates above ci that still fit, with their margins against the new set.
            let child = start + len;
            let mut clen = 0;
            if self.n < self.lim.max_n {
                for q in pos + 1..len {
                    if self.checks >= self.lim.budget || child + clen >= self.idx.len() {
                        self.out_of_budget = true;
                        break;
                    }
                    self.checks += 1;
                    let cj = self.idx[start + q];
                    self.set[self.n] = Carrier::new(self.cands[cj as usize], self.p.dev);
                    let view = View::new(&self.set[..self.n + 1], self.p.fixed);
                    let m = imd::margin_floor(&view, Some(self.n), &self.p.opts, 0);
                    if m >= 0 {
                        self.idx[child + clen] = cj;
                        self.mg[child + clen] = m;
                        clen += 1;
                    }
                }
            }
            self.run(child, clen, new_margin);
            self.n -= 1;
            if self.out_of_budget {
                return;
            }
        }
    }
}

/// Fills `ub[i]` with the most candidates from `cands[i..]` that are pairwise at least
/// `spacing` apart (greedy from the low end is optimal for this).  `ub.len() > cands.len()`.
pub fn spacing_bound(cands: &[Hz], spacing: Hz, ub: &mut [u16]) {
    let n = cands.len();
    ub[n] = 0;
    // j: the first index above i whose candidate is at least `spacing` above cands[i] (or n).
    // It only moves down as i does.
    let mut j = n;
    for i in (0..n).rev() {
        while j > i + 1 && cands[j - 1] - cands[i] >= spacing {
            j -= 1;
        }
        ub[i] = (1 + ub[j]).max(ub[i + 1]);
    }
}

/// The best compatible set among `cands` (ascending, at most 65535 of them): most carriers, then
/// the largest worst margin.
///
/// Depth-first with forward checking: each level keeps only the candidates that still fit the
/// set so far, with their incremental margins, so a branch's count bound is the smaller of that
/// list's length and the spacing bound, and taking a candidate needs no second margin pass.
pub fn best_set(p: &Problem, cands: &[Hz], scratch: &mut Scratch, lim: Limits) -> Found {
    let lim = Limits {
        max_n: lim.max_n.min(MAX_SET),
        budget: lim.budget,
    };
    let nc = cands
        .len()
        .min(u16::MAX as usize)
        .min(scratch.ub.len().saturating_sub(1));
    let cands = &cands[..nc];
    spacing_bound(cands, p.dev.min_spacing(), scratch.ub);
    let slab = scratch.idx.len().min(scratch.margin.len());
    let mut d = Dfs {
        p,
        cands,
        ub: &scratch.ub[..nc + 1],
        idx: &mut scratch.idx[..slab],
        mg: &mut scratch.margin[..slab],
        lim,
        set: [Carrier::new(0, p.dev); MAX_SET],
        n: 0,
        best: Found {
            n: 0,
            centres: [0; MAX_SET],
            margin: Hz::MIN,
            exhaustive: false,
            checks: 0,
        },
        checks: 0,
        out_of_budget: false,
    };
    // The root list: every candidate, with its margin against the fixed carriers.
    let mut len = 0;
    for (i, &c) in cands.iter().enumerate() {
        if len >= slab {
            d.out_of_budget = true;
            break;
        }
        let m = if p.fixed.is_empty() {
            Hz::MAX
        } else {
            let one = [Carrier::new(c, p.dev)];
            imd::margin_floor(&View::new(&one, p.fixed), Some(0), &p.opts, 0)
        };
        if m >= 0 {
            d.idx[len] = i as u16;
            d.mg[len] = m;
            len += 1;
        }
    }
    d.run(0, len, Hz::MAX);
    d.best.exhaustive = !d.out_of_budget;
    d.best.checks = d.checks;
    d.best
}

/// The worst terms of a found set against the fixed carriers.
pub fn assess_set(p: &Problem, centres: &[Hz]) -> Worst {
    let mut set = [Carrier::new(0, p.dev); MAX_SET];
    let n = centres.len().min(MAX_SET);
    for i in 0..n {
        set[i] = Carrier::new(centres[i], p.dev);
    }
    imd::assess(&View::new(&set[..n], p.fixed), None, &p.opts)
}

/// A window a group lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub span: Span,
    /// TV channels it covers (`0, 0` for a segment that is not channelised).
    pub first_channel: u8,
    pub last_channel: u8,
}

/// Windows of `per_group` consecutive TV channels (by number, within one segment), tiled from
/// the lowest channel the device can use, plus one window per non-channelised segment that
/// allows the device's class.  Windows with no candidate are left out.  `probe` is scratch for
/// the candidate check.
pub fn tv_windows(p: &Problem, per_group: u8, probe: &mut [Hz], out: &mut [Window]) -> usize {
    let per = per_group.max(1);
    let mut n = 0;
    for seg in p.env.region.segments.iter() {
        if !seg.allows(p.dev.class) {
            continue;
        }
        if !seg.channelised() {
            if candidates(p, seg.span, seg.span.width(), probe) > 0 && n < out.len() {
                out[n] = Window {
                    span: seg.span,
                    first_channel: 0,
                    last_channel: 0,
                };
                n += 1;
            }
            continue;
        }
        let (first, last) = (
            seg.first_channel,
            seg.last_channel().unwrap_or(seg.first_channel),
        );
        // Lowest usable channel in this segment.
        let mut start = None;
        for ch in first..=last {
            let s = seg.channel_span(ch).unwrap();
            if candidates(p, s, s.width(), probe) > 0 {
                start = Some(ch);
                break;
            }
        }
        let Some(mut ch) = start else { continue };
        while ch <= last {
            let hi_ch = ch.saturating_add(per - 1).min(last);
            let lo = seg.channel_span(ch).unwrap().lo;
            let hi = seg.channel_span(hi_ch).unwrap().hi;
            let span = Span::new(lo, hi);
            if candidates(p, span, span.width(), probe) > 0 && n < out.len() {
                out[n] = Window {
                    span,
                    first_channel: ch,
                    last_channel: hi_ch,
                };
                n += 1;
            }
            ch = match hi_ch.checked_add(1) {
                Some(c) => c,
                None => break,
            };
        }
    }
    n
}
