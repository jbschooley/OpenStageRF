// SPDX-License-Identifier: AGPL-3.0-or-later
//! Intermodulation of wide carriers, and the margin of a set of carriers.
//!
//! A product `sum(k_i * f_i)` (with `sum(k_i) = 1`) of carriers with widths `W_i` occupies
//! `sum(|k_i| * W_i)` centred on `sum(k_i * f_i)`: each `f_i` ranges over its own span and the
//! extremes add up.  So `2f1 - f2` spans `2*W1 + W2` and `f1 + f2 - f3` spans `W1 + W2 + W3`.
//!
//! A *term* is one thing that can go wrong: two carriers too close (`TxTx`), or one product too
//! close to a victim carrier that is not one of its own sources.  Its margin is the edge-to-edge
//! gap minus the victim's guard for that kind; a set is compatible when every term's margin is at
//! least zero.  Victims that are a product's own sources are left out: a product of `f1` and `f2`
//! reaches `f1` only when the two are closer than about twice their width, which the Tx-Tx guard
//! is there to cover.

use crate::device::{Device, Guards};
use crate::{Hz, Span};

/// What a term checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    TxTx,
    /// 2-transmitter 3rd order, `2f1 - f2`.
    Im3x2,
    /// 3-transmitter 3rd order, `f1 + f2 - f3`.
    Im3x3,
    /// 2-transmitter 5th order, `3f1 - 2f2`.
    Im5x2,
    /// 3-transmitter 5th order, `3f1 - f2 - f3` and `2f1 + f2 - 2f3`.
    Im5x3,
    /// 2-transmitter 7th order, `4f1 - 3f2`.
    Im7x2,
}

impl Kind {
    pub const fn label(self) -> &'static str {
        match self {
            Kind::TxTx => "tx-tx",
            Kind::Im3x2 => "3rd order 2-tx",
            Kind::Im3x3 => "3rd order 3-tx",
            Kind::Im5x2 => "5th order 2-tx",
            Kind::Im5x3 => "5th order 3-tx",
            Kind::Im7x2 => "7th order 2-tx",
        }
    }
    pub const fn guard(self, g: &Guards) -> Option<Hz> {
        match self {
            Kind::TxTx => Some(g.tx_tx),
            Kind::Im3x2 => g.im3_2tx,
            Kind::Im3x3 => g.im3_3tx,
            Kind::Im5x2 => g.im5_2tx,
            Kind::Im5x3 => g.im5_3tx,
            Kind::Im7x2 => g.im7_2tx,
        }
    }
}

/// Which width of each source sets a product's span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidthBasis {
    /// The occupied (declared) width.
    Occupied,
    /// The -30 dB width (falls back to occupied when unknown).
    Skirt,
    /// Products as points (zero width), as narrowband coordination tools treat them; the guard
    /// then carries all the clearance (a centre-to-centre margin `m` against a victim of width B
    /// is a guard of `m - B/2`).
    Point,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub basis: WidthBasis,
}

impl Options {
    pub const DEFAULT: Options = Options {
        basis: WidthBasis::Occupied,
    };
}

impl Default for Options {
    fn default() -> Self {
        Options::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carrier<'a> {
    pub centre: Hz,
    pub dev: &'a Device<'a>,
}

impl<'a> Carrier<'a> {
    pub const fn new(centre: Hz, dev: &'a Device<'a>) -> Self {
        Carrier { centre, dev }
    }
    pub const fn occupied(&self) -> Span {
        Span::centred(self.centre, self.dev.spectrum.occupied)
    }
    const fn width(&self, basis: WidthBasis) -> Hz {
        match basis {
            WidthBasis::Occupied => self.dev.spectrum.occupied,
            WidthBasis::Skirt => self.dev.spectrum.skirt_or_occupied(),
            WidthBasis::Point => 0,
        }
    }
}

/// One checked term.  Indices count the chosen carriers first, then the fixed ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Term {
    pub kind: Kind,
    /// Coefficients of the sources (`[2, -1, 0]` for `2f1 - f2`); for `TxTx`, `[1, 0, 0]`.
    pub coeffs: [i8; 3],
    pub sources: [u16; 3],
    pub n_sources: u8,
    pub victim: u16,
    /// The product's span (for `TxTx`, the first carrier's occupied span).
    pub product: Span,
    /// Edge gap between `product` and the victim's occupied span.
    pub gap: Hz,
    pub guard: Hz,
    /// `gap - guard`; negative means a conflict.
    pub margin: Hz,
}

/// A set being checked: carriers being placed, plus fixed carriers already on air (other
/// systems) that are sources and victims too.  Terms made only of fixed carriers are not ours to
/// check and are skipped.
#[derive(Clone, Copy, Debug)]
pub struct View<'s, 'a> {
    pub chosen: &'s [Carrier<'a>],
    pub fixed: &'s [Carrier<'a>],
}

impl<'s, 'a> View<'s, 'a> {
    pub const fn new(chosen: &'s [Carrier<'a>], fixed: &'s [Carrier<'a>]) -> Self {
        View { chosen, fixed }
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.chosen.len() + self.fixed.len()
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[inline]
    pub fn get(&self, i: usize) -> &Carrier<'a> {
        if i < self.chosen.len() {
            &self.chosen[i]
        } else {
            &self.fixed[i - self.chosen.len()]
        }
    }
}

struct Pattern {
    kind: Kind,
    k: [i8; 3],
    n: usize,
    /// Two equal coefficients at these positions: enumerate them in index order only.
    sym: Option<(usize, usize)>,
}

const PATTERNS: [Pattern; 6] = [
    Pattern {
        kind: Kind::Im3x2,
        k: [2, -1, 0],
        n: 2,
        sym: None,
    },
    Pattern {
        kind: Kind::Im3x3,
        k: [1, 1, -1],
        n: 3,
        sym: Some((0, 1)),
    },
    Pattern {
        kind: Kind::Im5x2,
        k: [3, -2, 0],
        n: 2,
        sym: None,
    },
    Pattern {
        kind: Kind::Im5x3,
        k: [3, -1, -1],
        n: 3,
        sym: Some((1, 2)),
    },
    Pattern {
        kind: Kind::Im5x3,
        k: [2, 1, -2],
        n: 3,
        sym: None,
    },
    Pattern {
        kind: Kind::Im7x2,
        k: [4, -3, 0],
        n: 2,
        sym: None,
    },
];

/// Calls `f` with every term of `view`, or only the terms involving carrier `involve` (as a source
/// or the victim) when it is given.  Stops when `f` returns `false`.  Kinds that no carrier in the
/// view has a guard for are skipped whole.
pub fn walk<F: FnMut(&Term) -> bool>(
    view: &View,
    involve: Option<usize>,
    opts: &Options,
    mut f: F,
) {
    let n = view.len();
    let nc = view.chosen.len();
    let ours = |idx: &[usize]| idx.iter().any(|&i| i < nc);

    // Tx-Tx.
    for i in 0..n {
        for j in i + 1..n {
            if let Some(x) = involve {
                if x != i && x != j {
                    continue;
                }
            }
            if !ours(&[i, j]) {
                continue;
            }
            let (a, b) = (view.get(i), view.get(j));
            let guard = a.dev.guards.tx_tx.max(b.dev.guards.tx_tx);
            let gap = a.occupied().gap(b.occupied());
            let t = Term {
                kind: Kind::TxTx,
                coeffs: [1, 0, 0],
                sources: [i as u16, 0, 0],
                n_sources: 1,
                victim: j as u16,
                product: a.occupied(),
                gap,
                guard,
                margin: gap - guard,
            };
            if !f(&t) {
                return;
            }
        }
    }

    for p in PATTERNS.iter() {
        let any_guard = (0..n).any(|v| p.kind.guard(&view.get(v).dev.guards).is_some());
        if !any_guard || n < p.n + 1 {
            continue;
        }
        let mut idx = [0usize; 3];
        let total = match p.n {
            2 => n * n,
            _ => n * n * n,
        };
        for code in 0..total {
            idx[0] = code % n;
            idx[1] = (code / n) % n;
            idx[2] = if p.n == 3 { code / (n * n) } else { 0 };
            let src = &idx[..p.n];
            if src[0] == src[1] || (p.n == 3 && (src[2] == src[0] || src[2] == src[1])) {
                continue;
            }
            if let Some((a, b)) = p.sym {
                if src[a] > src[b] {
                    continue;
                }
            }
            let src_has_x = involve.map(|x| src.contains(&x));
            let mut centre: Hz = 0;
            let mut width: Hz = 0;
            for (s, &k) in src.iter().zip(p.k.iter()) {
                let c = view.get(*s);
                centre += k as Hz * c.centre;
                width += (k as Hz).abs() * c.width(opts.basis);
            }
            let product = Span::centred(centre, width);
            let src_ours = ours(src);
            let check = |v: usize, f: &mut F| -> bool {
                if src.contains(&v) {
                    return true;
                }
                if !src_ours && v >= nc {
                    return true;
                }
                let victim = view.get(v);
                let Some(guard) = p.kind.guard(&victim.dev.guards) else {
                    return true;
                };
                let gap = product.gap(victim.occupied());
                let mut sources = [0u16; 3];
                for (o, s) in sources.iter_mut().zip(src.iter()) {
                    *o = *s as u16;
                }
                let t = Term {
                    kind: p.kind,
                    coeffs: p.k,
                    sources,
                    n_sources: p.n as u8,
                    victim: v as u16,
                    product,
                    gap,
                    guard,
                    margin: gap - guard,
                };
                f(&t)
            };
            match src_has_x {
                // Only the given carrier as the victim.
                Some(false) => {
                    if !check(involve.unwrap(), &mut f) {
                        return;
                    }
                }
                _ => {
                    for v in 0..n {
                        if !check(v, &mut f) {
                            return;
                        }
                    }
                }
            }
        }
    }
}

/// The worst term overall and the worst product term (Tx-Tx left out).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Worst {
    pub any: Option<Term>,
    pub imd: Option<Term>,
}

impl Worst {
    /// The smallest margin, or `Hz::MAX` when there is no term (a single carrier alone).
    pub fn margin(&self) -> Hz {
        self.any.map(|t| t.margin).unwrap_or(Hz::MAX)
    }
}

fn better(a: &Term, b: &Option<Term>) -> bool {
    match b {
        None => true,
        Some(b) => a.margin < b.margin,
    }
}

/// The worst terms of `view` (or of those involving `involve`).
pub fn assess(view: &View, involve: Option<usize>, opts: &Options) -> Worst {
    let mut w = Worst::default();
    walk(view, involve, opts, |t| {
        if better(t, &w.any) {
            w.any = Some(*t);
        }
        if t.kind != Kind::TxTx && better(t, &w.imd) {
            w.imd = Some(*t);
        }
        true
    });
    w
}

/// The smallest margin of the terms involving `involve`, stopping early (and returning a value
/// below `floor`) as soon as one falls below `floor`.  `Hz::MAX` when there is no term.
pub fn margin_floor(view: &View, involve: Option<usize>, opts: &Options, floor: Hz) -> Hz {
    let mut m = Hz::MAX;
    walk(view, involve, opts, |t| {
        m = m.min(t.margin);
        m >= floor
    });
    m
}
