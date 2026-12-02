// SPDX-License-Identifier: AGPL-3.0-or-later
//! One BCH codeword per block (lab, `docs/link/one_codeword.md`): the one-codeword variants of
//! the BCH link modes ([`osrf_link_mode::lab`]) put the descriptor, the tag and every mix's
//! protected bits and resync field (and side-info field, on the ~2 Mb/s layouts) under **one** codeword, where the shipping modes have one
//! codeword per mix.  Everything else is the base mode's: the codecs, which bits are protected,
//! the group-major layout, the one keyed tag over every mix, the resync fields, the descriptor,
//! the in-band control bit.
//!
//! ```text
//! desc │ resync fields │ g0: mix0 mix1 … │ … │ g3 … │ detect │ BCH parity │ tag
//! ```
//!
//! The codeword's bit order (what [`gather`] builds): the descriptor (8), the tag (8), then mix
//! by mix its protected bits group by group and its resync field (the tag input's order), then
//! the detection parity ([`OneCodeword::Same`](osrf_link_mode::OneCodeword::Same): check c
//! over the data bits i with i mod n = c, as the `pcm` mode's), then the BCH parity.  A codeword
//! that decodes but fails its detection parity is one that did not decode.
//!
//! A pack corrected every mix's codeword before (the tag covers them all), so it already lost
//! the whole block when any mix's codeword failed; with one codeword that is all there is.
//! A code with lookup tables here (`standard`'s and `clear`'s BCH(m 8, t 3), and the lab
//! variants' m 9 codes) runs on [`osrf_fec::WideBch`]; any other on [`osrf_fec::Bch`] where it has
//! the code, else `WideBch` without tables.

use super::*;
use osrf_fec::{WideBch, WideTables};

/// Scratch for one codeword: never longer than the block it lies in (m 10 on the ~2 Mb/s
/// layouts: at most the 631-bit plan), and 64 bytes as before where the blocks are shorter.
pub(crate) const CW_BYTES: usize = if MAX_BLOCK_BYTES > 64 { MAX_BLOCK_BYTES } else { 64 };

macro_rules! wide_tables {
    // in RAM on the XIP-flash parts, as the shipping Bch's tables (`osrf_fec`, ram-code)
    (hot $name:ident, $m:expr, $t:expr) => {
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
        static $name: WideTables<$t> = match WideBch::new($m, $t, 1) {
            Some(c) => c.tables(),
            None => panic!("one-codeword wide code"),
        };
    };
    // in flash (.rodata) everywhere
    ($name:ident, $m:expr, $t:expr) => {
        static $name: WideTables<$t> = match WideBch::new($m, $t, 1) {
            Some(c) => c.tables(),
            None => panic!("one-codeword wide code"),
        };
    };
}
// `standard` and `clear` on two stereo / four mono (one BCH(m 9, t 3) over every bit since
// 2026-10-24, `docs/link/detect_all.md`; `direct`'s code too): the decoder with tables, ~2.7x
// faster than `Bch`'s general path in the worst case (emulated M7, `docs/link/one_codeword.md`).
// Every block's remainder pass reads its `rem` (and an errored block its `syn`), so it stays in
// RAM: the Pico 2 pack boots `standard`.  (m 8, t 3) was `standard`'s code until then and was
// the hot one; now only `range`'s one-stereo row uses it, so it moved to flash.  **Unverified on
// the boards:** the RAM the m 9 tables take in place of the m 8 ones (a Pico 2 image with more
// tables in RAM hung at boot on 2026-10-17, a stack overflow suspected).
// Since the 8-bit sync word's 39-byte block (2026-10-25, `docs/link/air_overhead.md`) these rows'
// code is (m 9, t 4) and it is the hot one; (m 9, t 3) is `max_quality` `[S]`'s, in flash.
wide_tables!(hot W9_4, 9, 4);
wide_tables!(W9_3, 9, 3);
wide_tables!(W8_3, 8, 3);
// `range` (m 9, t 7) on the 1 Mb/s block's free bits.  In flash, not RAM: the Pico 2 pack boots
// `standard` and this is read only once the rack's beacon moves it to another mode or layout
// (then from flash through the XIP cache: the same results, slower).  In RAM its tables with
// (m 9, t 3)'s (20 KB) helped leave the pack's core-0 stack at 43 KB, under next's measured
// 54 KB boot peak, and that image hung at boot (2026-10-17; a stack overflow suspected).
wide_tables!(W9_7, 9, 7);
// `max_quality` on two mono ((m 9, t 5) on the 39-byte block, 2026-10-25; its one stereo mix is
// (9, 3), `W9_3`): without tables a check runs bit-serially (13.5k cycles on the emulated M7
// for (9, 2) against 6.7k with them).  In flash: not the Pico 2 pack's boot mode (as `W9_7`).
// (m 9, t 2), these rows' code on the 38-byte block, is a lab table now.
wide_tables!(W9_5, 9, 5);
// The ~2 Mb/s rows' code since every bit is under the codeword (`docs/link/detect_all.md`): one
// BCH(m 10, t 7) over `high_quality`'s three stereo mixes, `max_quality`'s two, and the menu
// modes' wide rows.  Without tables its worst paired check took longer than a 333 us block on the
// emulated M7.  Only with `air-2m` (no board builds it: no radio of theirs carries the 79-byte
// block), and then in RAM, as the codes the block paths read every block (10 KB).
#[cfg(any(test, feature = "air-2m"))]
wide_tables!(hot W10_7, 10, 7);
// the lab variants' other codes (`one_codeword_codes` in `osrf_link_mode` prints them)
#[cfg(any(test, feature = "one-codeword"))]
mod lab_tables {
    use super::*;
    wide_tables!(hot W8_4, 8, 4);
    wide_tables!(hot W9_1, 9, 1);
    wide_tables!(W9_2, 9, 2);
    wide_tables!(hot W9_6, 9, 6);
    pub(super) fn has(m: u8, t: u8) -> bool {
        matches!((m, t), (8, 4) | (9, 1) | (9, 2) | (9, 6))
    }
    pub(super) fn with(c: WideBch, m: u8, t: u8) -> WideBch {
        match (m, t) {
            (8, 4) => c.with_tables(&W8_4),
            (9, 1) => c.with_tables(&W9_1),
            (9, 2) => c.with_tables(&W9_2),
            (9, 6) => c.with_tables(&W9_6),
            _ => c,
        }
    }
}

/// Whether tables are built for the (m, t) code (the tables are typed by t: [`with_wide_tables`]
/// attaches them).
fn has_wide_tables(m: u8, t: u8) -> bool {
    match (m, t) {
        (8, 3) | (9, 3) | (9, 4) | (9, 5) | (9, 7) => return true,
        #[cfg(any(test, feature = "air-2m"))]
        (10, 7) => return true,
        _ => {}
    }
    #[cfg(any(test, feature = "one-codeword"))]
    return lab_tables::has(m, t);
    #[cfg(not(any(test, feature = "one-codeword")))]
    false
}

/// The code with its tables, where [`has_wide_tables`]; as it came otherwise.
fn with_wide_tables(c: WideBch, m: u8, t: u8) -> WideBch {
    match (m, t) {
        (8, 3) => return c.with_tables(&W8_3),
        (9, 3) => return c.with_tables(&W9_3),
        (9, 4) => return c.with_tables(&W9_4),
        (9, 5) => return c.with_tables(&W9_5),
        (9, 7) => return c.with_tables(&W9_7),
        #[cfg(any(test, feature = "air-2m"))]
        (10, 7) => return c.with_tables(&W10_7),
        _ => {}
    }
    #[cfg(any(test, feature = "one-codeword"))]
    return lab_tables::with(c, m, t);
    #[cfg(not(any(test, feature = "one-codeword")))]
    c
}

/// The block's code.
#[derive(Clone, Copy, Debug)]
pub enum OneCode {
    Bch(Bch),
    Wide(WideBch),
}

impl OneCode {
    fn new(m: u8, t: u8, k: u16) -> Option<OneCode> {
        // a code with tables goes to `WideBch` (its Chien search divides out each root and
        // solves the last two in closed form); the rest to `Bch` where it has the code
        if !has_wide_tables(m, t) {
            if let Some(c) = Bch::new(m, t, k) {
                return Some(OneCode::Bch(c));
            }
        }
        let c = WideBch::new(m, t, k)?;
        Some(OneCode::Wide(with_wide_tables(c, m, t)))
    }
    pub fn parity_bits(&self) -> usize {
        match self {
            OneCode::Bch(c) => c.parity_bits(),
            OneCode::Wide(c) => c.parity_bits(),
        }
    }
    pub fn corrects(&self) -> usize {
        match self {
            OneCode::Bch(c) => c.corrects(),
            OneCode::Wide(c) => c.corrects(),
        }
    }
    pub fn field_bits(&self) -> u8 {
        match self {
            OneCode::Bch(c) => (c.parity_bits() / c.corrects()) as u8,
            OneCode::Wide(c) => c.field_bits(),
        }
    }
    fn encode(&self, bytes: &mut [u8]) {
        match self {
            OneCode::Bch(c) => c.encode(bytes, 0),
            OneCode::Wide(c) => c.encode(bytes, 0),
        }
    }
    fn decode(&self, bytes: &mut [u8]) -> Option<usize> {
        match self {
            OneCode::Bch(c) => c.decode(bytes, 0),
            OneCode::Wide(c) => c.decode(bytes, 0),
        }
    }
}

/// Where the block's codeword is.
#[derive(Clone, Copy, Debug)]
pub struct OnePlan {
    pub code: OneCode,
    /// Data bits before the detection parity: descriptor, tag, every mix's protected bits and
    /// resync field.
    pub covered: u32,
    /// Detection parity bits (inside the codeword, after the covered bits).
    pub detect_bits: u32,
    /// Block offset of the detection parity; the BCH parity follows it.
    pub start: u32,
}

impl OnePlan {
    /// The plan for `mode` on `layout` with its codeword's parity from block bit `start`.
    pub(crate) fn new(mode: &LinkMode, layout: &[Width], start: u32) -> Option<OnePlan> {
        let (m, t, detect) = mode.one_code(layout)?;
        let covered = mode.one_codeword_data_bits(layout);
        let code = OneCode::new(m, t, (covered + detect) as u16)?;
        Some(OnePlan {
            code,
            covered,
            detect_bits: detect,
            start,
        })
    }
    /// Detection and BCH parity bits in the block.
    pub fn parity_bits(&self) -> u32 {
        self.detect_bits + self.code.parity_bits() as u32
    }
    pub fn codeword_bits(&self) -> u32 {
        self.covered + self.parity_bits()
    }
}

/// Detection parity of the first `len` bits of `s` into `p` checks (bit c = the parity of the
/// bits i with i mod p = c).  Runs of `p · ⌊32 / p⌋` bits, so every run starts on check 0.
fn det_parity(s: &[u8], len: u32, p: u32) -> u32 {
    debug_assert!((1..=16).contains(&p));
    let (run, masks) = (RUNS[p as usize], &MASKS[p as usize]);
    let mut acc = 0u32;
    let mut i = 0;
    while i < len {
        let n = (len - i).min(run);
        acc ^= peek_bits(s, i, n) << (32 - n);
        i += n;
    }
    let mut v = 0;
    for c in 0..p as usize {
        v |= ((acc & masks[c]).count_ones() & 1) << c;
    }
    v
}

/// [`det_parity`]'s run length for p checks: the most bits ≤ 32 that are a multiple of p.
const RUNS: [u32; 17] = {
    let mut r = [0u32; 17];
    let mut p = 1;
    while p <= 16 {
        r[p] = (p as u32) * (32 / p as u32);
        p += 1;
    }
    r
};
/// [`det_parity`]'s masks: `MASKS[p][c]` has the run's MSB-first positions b with b mod p = c.
const MASKS: [[u32; 16]; 17] = {
    let mut m = [[0u32; 16]; 17];
    let mut p = 1;
    while p <= 16 {
        let mut b = 0;
        while b < RUNS[p] {
            m[p][(b % p as u32) as usize] |= 1 << (31 - b);
            b += 1;
        }
        p += 1;
    }
    m
};

/// The block's codeword into `scratch` from bit 0: its data (descriptor, tag, every mix's
/// protected bits and resync field), then the detection and BCH parity as they are in `block`.
pub(crate) fn gather(plan: &BlockPlan, block: &[u8], scratch: &mut [u8]) {
    let one = plan.one().unwrap();
    let mut s = BitSink::new(scratch);
    s.push(block, 0, BLOCK_DESC_BITS);
    s.push(block, plan.tag_start, BLOCK_TAG_BITS);
    for mix in 0..plan.n_mixes {
        let m = &plan.mixes[mix];
        for g in 0..GROUPS_PER_BLOCK {
            s.push(block, m.prot_at(g), m.prot_bits);
        }
        s.push(block, m.field_start(), m.field_bits());
    }
    s.push(block, one.start, one.parity_bits());
    let n = s.finish();
    debug_assert_eq!(n, one.codeword_bits());
}

/// Inverse of [`gather`] for the covered bits (after a correction).
pub(crate) fn scatter(plan: &BlockPlan, scratch: &[u8], block: &mut [u8]) {
    copy_bits(block, 0, scratch, 0, BLOCK_DESC_BITS);
    copy_bits(
        block,
        plan.tag_start,
        scratch,
        BLOCK_DESC_BITS,
        BLOCK_TAG_BITS,
    );
    let mut o = BLOCK_DESC_BITS + BLOCK_TAG_BITS;
    for mix in 0..plan.n_mixes {
        let m = &plan.mixes[mix];
        for g in 0..GROUPS_PER_BLOCK {
            copy_bits(block, m.prot_at(g), scratch, o, m.prot_bits);
            o += m.prot_bits;
        }
        copy_bits(block, m.field_start(), scratch, o, m.field_bits());
        o += m.field_bits();
    }
}

/// The codeword's detection and BCH parity into `block` (its tag already written).
pub(crate) fn encode(plan: &BlockPlan, block: &mut [u8]) {
    let one = plan.one().unwrap();
    let mut s = [0u8; CW_BYTES];
    gather(plan, block, &mut s);
    if one.detect_bits > 0 {
        let d = det_parity(&s, one.covered, one.detect_bits);
        poke_bits(&mut s, one.covered, d, one.detect_bits);
    }
    one.code.encode(&mut s);
    copy_bits(block, one.start, &s, one.covered, one.parity_bits());
}

/// The block bit that holds codeword bit `q` of the covered bits (the data [`scatter`] writes
/// back: descriptor, tag, every mix's protected bits and resync field), walking the ranges
/// in [`gather`]'s order; `None` for a bit of the parity.
fn block_bit(plan: &BlockPlan, q: u32) -> Option<u32> {
    let one = plan.one().unwrap();
    if q >= one.covered {
        return None;
    }
    if q < BLOCK_DESC_BITS {
        return Some(q);
    }
    let mut o = BLOCK_DESC_BITS;
    if q < o + BLOCK_TAG_BITS {
        return Some(plan.tag_start + (q - o));
    }
    o += BLOCK_TAG_BITS;
    for mix in 0..plan.n_mixes {
        let m = &plan.mixes[mix];
        for g in 0..GROUPS_PER_BLOCK {
            if q < o + m.prot_bits {
                return Some(m.prot_at(g) + (q - o));
            }
            o += m.prot_bits;
        }
        if q < o + m.field_bits() {
            return Some(m.field_start() + (q - o));
        }
        o += m.field_bits();
    }
    None
}

/// The block's codeword corrected in place: the bits corrected, or `None` when it does not
/// decode or decodes but fails its detection parity (the block is then left as it came).  The
/// corrected data bits are flipped in the block one by one (the few that changed, through
/// [`block_bit`]): the same block [`scatter`] of the corrected codeword leaves
/// (`tests::correct_flips_what_scatter_writes`), at a fraction of its cost.
pub(crate) fn correct(plan: &BlockPlan, block: &mut [u8]) -> Option<usize> {
    let one = plan.one().unwrap();
    let mut s = [0u8; CW_BYTES];
    gather(plan, block, &mut s);
    let before = s;
    let k = one.code.decode(&mut s)?;
    if one.detect_bits > 0
        && det_parity(&s, one.covered, one.detect_bits)
            != peek_bits(&s, one.covered, one.detect_bits)
    {
        return None;
    }
    if k > 0 {
        for i in 0..CW_BYTES {
            let mut d = before[i] ^ s[i];
            while d != 0 {
                let bit = d.leading_zeros();
                d &= !(0x80 >> bit);
                if let Some(p) = block_bit(plan, i as u32 * 8 + bit) {
                    flip_bit(block, p as usize);
                }
            }
        }
    }
    Some(k)
}

#[cfg(test)]
mod tests {
    use super::*;
    use osrf_link_mode::lab;

    #[test]
    fn det_parity_matches_the_bit_loop() {
        let mut s = [0u8; CW_BYTES];
        let mut x = 0x1234_5678u32;
        for b in s.iter_mut() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = x as u8;
        }
        for p in 1..=16u32 {
            for len in [1u32, 31, 32, 33, 138, 166, 280, 300] {
                let mut want = 0u32;
                for i in 0..len {
                    if get_bit(&s, i as usize) {
                        want ^= 1 << (i % p);
                    }
                }
                assert_eq!(det_parity(&s, len, p), want, "p {p} len {len}");
            }
        }
    }

    /// [`correct`] (the corrected bits flipped in place) against the codeword decoded and
    /// scattered back whole, on random blocks with 0 to t + 3 bit errors anywhere in the block,
    /// for every one-codeword plan: the same verdict and the same block after.
    #[test]
    fn correct_flips_what_scatter_writes() {
        let mut x = 0x2545_F491u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut cases = 0;
        let shipping: [&LinkMode; 6] = [&osrf_link_mode::STANDARD, &osrf_link_mode::CLEAR, &osrf_link_mode::HIGH_QUALITY, &osrf_link_mode::MAX_QUALITY, &osrf_link_mode::RANGE, &osrf_link_mode::DIRECT];
        for mode in lab::ALL.iter().chain(shipping.iter()) {
            for l in osrf_link_mode::layouts::ALL.iter().chain(osrf_link_mode::layouts::WIDE.iter()) {
                let Ok(plan) = BlockPlan::new(mode, l) else { continue };
                let Some(one) = plan.one() else { continue };
                let t = one.code.corrects();
                let bytes = plan.bytes();
                for _ in 0..400 {
                    let mut block = [0u8; MAX_BLOCK_BYTES];
                    for b in block[..bytes].iter_mut() {
                        *b = next() as u8;
                    }
                    encode(&plan, &mut block);
                    let e = (next() as usize) % (t + 4);
                    for _ in 0..e {
                        flip_bit(&mut block, (next() as usize) % (bytes * 8));
                    }
                    let mut want = block;
                    let want_k = {
                        let mut s = [0u8; CW_BYTES];
                        gather(&plan, &want, &mut s);
                        match one.code.decode(&mut s) {
                            Some(k) if one.detect_bits == 0 || det_parity(&s, one.covered, one.detect_bits) == peek_bits(&s, one.covered, one.detect_bits) => {
                                if k > 0 {
                                    scatter(&plan, &s, &mut want);
                                }
                                Some(k)
                            }
                            _ => None,
                        }
                    };
                    let mut got = block;
                    let got_k = correct(&plan, &mut got);
                    assert_eq!(got_k, want_k, "{} {:?} e {e}", mode.name, l);
                    assert_eq!(got, want, "{} {:?} e {e}", mode.name, l);
                    cases += 1;
                }
            }
        }
        assert!(cases > 10_000, "{cases}");
    }

    #[test]
    fn every_lab_plan_places_every_bit_once() {
        for mode in lab::ALL {
            for l in osrf_link_mode::layouts::ALL.iter().chain(osrf_link_mode::layouts::WIDE.iter()) {
                let Ok(plan) = BlockPlan::new(mode, l) else {
                    // the ~2 Mb/s layouts have `standard`'s variants only
                    assert!(osrf_link_mode::layouts::WIDE.contains(l) && osrf_link_mode::profiles::find(mode, l).is_none());
                    continue;
                };
                let one = *plan.one().unwrap();
                assert_eq!(
                    plan.total_bits + osrf_link_mode::BLOCK_HEADER_BITS,
                    mode.bits_per_block(l),
                    "{} {l:?}",
                    mode.name
                );
                let mut owner = [0u8; MAX_BLOCK_BYTES * 8];
                let mut mark = |o: u32, n: u32| {
                    for b in o..o + n {
                        assert_eq!(owner[b as usize], 0, "{} {l:?} bit {b} twice", mode.name);
                        owner[b as usize] = 1;
                    }
                };
                mark(0, BLOCK_DESC_BITS);
                for m in &plan.mixes[..plan.n_mixes] {
                    mark(m.field_start(), m.field_bits());
                    for g in 0..GROUPS_PER_BLOCK {
                        mark(m.group_start[g], m.bits_per_group);
                    }
                }
                mark(one.start, one.parity_bits());
                mark(plan.tag_start, BLOCK_TAG_BITS);
                assert!(
                    owner[..plan.total_bits as usize].iter().all(|&o| o == 1),
                    "{} {l:?}",
                    mode.name
                );
                assert_eq!(plan.tag_start + BLOCK_TAG_BITS, plan.total_bits);
            }
        }
    }
}
