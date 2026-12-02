// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! Channel-plan engine (`docs/rf/channel_plan.md`).
//!
//! Places carriers of any width where a region's rules and a device's synthesizer allow them,
//! checks a set of carriers for transmitter-to-transmitter spacing and intermodulation (IMD) of
//! wide carriers, and searches for compatible sets and groups.  It knows nothing about
//! OpenStageRF's air format: a carrier is a centre, an occupied width and a -30 dB width, and a
//! device is data (tuning ranges, raster, spectrum, guards).  That keeps it usable as the core of
//! a multi-vendor coordination tool later.
//!
//! * [`region`]: band segments per region, the US rules as data (47 CFR 15.236, 74.802, 74.861,
//!   73.603), and [`region::place`], which says whether one carrier may sit at a frequency.
//! * [`device`]: device profiles (spectrum, tuning, raster, guards) and the built-in ones.
//! * [`imd`]: the product model (orders, spans from the constituent widths) and the margin of a
//!   set.
//! * [`search`]: candidate frequencies in a window, the compatible-set search, TV-channel windows
//!   for groups.
//! * [`spur`]: our own hardware's lines (clock harmonics, measured lines) per platform and rig,
//!   which [`region::place`] keeps out of a carrier's band; [`hardware`]: the built-in platforms
//!   and rigs.
//!
//! All frequencies are `i64` Hz.  Nothing allocates; the search takes caller buffers and keeps
//! its working set in fixed arrays of [`search::MAX_SET`] carriers.
//!
//! **Host only (Jacob, 2026-10-15):** the firmware never runs this engine.  `cargo chanplan`
//! (tools/chanplan) turns its groups and pair checks into tables that the firmware compiles in
//! (`core/chanplan_tables`).  The crate stays `no_std` and device-agnostic so the coordination
//! software can reuse or reimplement it; the generated tables and their tests are the contract.
//!
//! **Scope**: this crate computes plans and margins.  It must not
//! be wired so that the rack picks a frequency itself, changes how it
//! runs its radios from carrier spacing, or hands packs backup lists.  Group tables
//! are operator-facing data; see the design note.

pub mod device;
pub mod hardware;
pub mod imd;
pub mod region;
pub mod search;
pub mod spur;

/// A frequency or a width, in hertz.
pub type Hz = i64;
pub const KHZ: Hz = 1_000;
pub const MHZ: Hz = 1_000_000;

/// A closed frequency interval `[lo, hi]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub lo: Hz,
    pub hi: Hz,
}

impl Span {
    pub const fn new(lo: Hz, hi: Hz) -> Self {
        Span { lo, hi }
    }
    /// The interval of `width` centred on `centre` (an odd width puts the extra hertz on top).
    pub const fn centred(centre: Hz, width: Hz) -> Self {
        Span {
            lo: centre - width / 2,
            hi: centre + (width - width / 2),
        }
    }
    pub const fn width(&self) -> Hz {
        self.hi - self.lo
    }
    pub const fn centre(&self) -> Hz {
        self.lo + (self.hi - self.lo) / 2
    }
    pub const fn contains(&self, other: Span) -> bool {
        other.lo >= self.lo && other.hi <= self.hi
    }
    pub const fn contains_point(&self, f: Hz) -> bool {
        f >= self.lo && f <= self.hi
    }
    /// Edge-to-edge distance to `other`: positive when apart, zero when touching, minus the
    /// overlap when they overlap.
    pub const fn gap(&self, other: Span) -> Hz {
        let above = other.lo - self.hi;
        let below = self.lo - other.hi;
        if above > below {
            above
        } else {
            below
        }
    }
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests;
