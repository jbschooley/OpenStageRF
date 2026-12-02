// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! Software FEC for the audio block (`PLATFORM_PLAN.md` S5, D6).
//!
//! Applied by the transport when `PhyCaps::fec == FecCaps::None`.  Two
//! tools:
//!
//! * [`parity`]: even parity over a run of bits, the "detect only" mode.
//!   Two bits per group per mix; a hit group is concealed, never corrected.
//! * [`Bch`]: binary BCH codes over GF(2^7) and GF(2^8), shortened to the
//!   block's data length.  The link modes' rate-4/5 budgets are exactly
//!   these codes:
//!
//!   | use | data bits | parity | code | corrects |
//!   |-----|----------:|-------:|------|---------:|
//!   | `standard`, low bands of a stereo mix (14 b/group × 4) | 56 | 14 | BCH(127,113) shortened to (70,56) | 2 errors |
//!   | `standard`, low bands of a mono mix (7 × 4) | 28 | 14 | same code shortened to (42,28) | 2 |
//!   | `range`, whole stereo mix (27 b/group × 4) | 108 | 24 | BCH(255,231) shortened to (132,108) | 3 |
//!   | `range`, whole mono mix (14 × 4) | 56 | 14 | BCH(127,113) shortened to (70,56) | 2 |
//!
//!   A shortened code keeps the full code's parity count (m·t bits), which
//!   is why the mono codes take one fewer correctable error: four mono
//!   mixes have to fit the same block as two stereo ones.
//!
//! * [`WideBch`]: longer and stronger codes, GF(2^7) to GF(2^10), up to 12 errors and 120
//!   parity bits, for the `pcm` link mode's two BCH(m 8, t 6) codewords over the top bits of
//!   every sample (`docs/link/pcm_mode.md`).  A separate type, so the shipping codes' path
//!   above is unchanged.
//!
//! Bits are handled as MSB-first bit vectors in `u8` slices so the
//! transport can pack codewords straight into the block.
//!
//! Decoding is syndrome → Berlekamp–Massey → Chien search, all in small
//! fixed arrays; no allocation, no tables beyond the two field logs.

mod wide;
pub use wide::{WideBch, WideTables, WIDE_R_MAX, WIDE_T_MAX};

/// Bit access, MSB-first within each byte.
#[inline]
pub fn get_bit(bytes: &[u8], i: usize) -> bool {
    (bytes[i >> 3] >> (7 - (i & 7))) & 1 == 1
}
#[inline]
pub fn set_bit(bytes: &mut [u8], i: usize, v: bool) {
    let m = 1u8 << (7 - (i & 7));
    if v {
        bytes[i >> 3] |= m;
    } else {
        bytes[i >> 3] &= !m;
    }
}
#[inline]
pub fn flip_bit(bytes: &mut [u8], i: usize) {
    bytes[i >> 3] ^= 1u8 << (7 - (i & 7));
}

/// Even parity of bits `[start, start + n)`.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")] // runs from RAM: the pack decodes every block with this (2026-09-14)
pub fn parity(bytes: &[u8], start: usize, n: usize) -> bool {
    let mut p = false;
    for i in start..start + n {
        p ^= get_bit(bytes, i);
    }
    p
}

/// A binary BCH code over GF(2^m), designed distance 2t + 1, shortened
/// to `k` data bits.  `n = k + m·t` bits per codeword (the parity count is
/// exactly `m·t` for the codes here; verified by `Bch::new`).
#[derive(Clone, Copy, Debug)]
pub struct Bch {
    m: u8,
    t: u8,
    /// Data bits per codeword after shortening.
    k: u16,
    /// Parity bits.
    r: u16,
    /// Generator polynomial, coefficient i at bit i, degree `r`.
    gen: [u8; 8],
    /// The decoder's tables for this (m, t), built once per pair as
    /// statics: a `Bch` stays 16 bytes (a `BlockPlan` holds four, and is
    /// copied by value; with the tables inline it was 5 KB and the rack's
    /// stack died at boot, 2026-09-28).
    tables: &'static SynTables,
}

/// Most parity bits supported (m·t ≤ 32).
const R_MAX: usize = 32;

/// The syndrome tables of one generator (one (m, t) pair).
pub struct SynTables {
    /// Byte-wise remainder step for g(x): the remainder of (b · x^r) mod
    /// g(x) for each byte value b, used when r ≥ 8.
    rem_table: [u32; 256],
    /// α^((2k+1)·j) for j < r: the odd syndromes read off the remainder.
    pows: [[u16; R_MAX]; T_MAX],
}

impl core::fmt::Debug for SynTables {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SynTables")
    }
}

impl SynTables {
    const EMPTY: SynTables = SynTables { rem_table: [0; 256], pows: [[0; R_MAX]; T_MAX] };
    /// The tables for `m`, `t`: from the generator polynomial `g` (bit i = coefficient i)
    /// of degree `r`.
    const fn build(m: u8, t: u8, prim: u16, g: &[u8; 8], r: u16) -> SynTables {
        let mut gpoly = 0u32;
        let mut i = 0;
        while i < r as usize {
            if (g[i >> 3] >> (i & 7)) & 1 == 1 {
                gpoly |= 1 << i;
            }
            i += 1;
        }
        let mask: u32 = if r == 32 { u32::MAX } else { (1u32 << r) - 1 };
        let mut rem_table = [0u32; 256];
        let mut b = 0usize;
        // (a code with fewer than 8 parity bits -- the mono standard code, r = 7 -- goes
        // bit-serially; its table stays unused)
        while r >= 8 && b < 256 {
            let mut rem = ((b as u32) << (r - 8)) & mask;
            let mut step = 0;
            while step < 8 {
                let top = (rem >> (r - 1)) & 1 == 1;
                rem = (rem << 1) & mask;
                if top {
                    rem ^= gpoly;
                }
                step += 1;
            }
            rem_table[b] = rem;
            b += 1;
        }
        let mut pows = [[0u16; R_MAX]; T_MAX];
        let mut kk = 0;
        while kk < t as usize {
            let alpha_i = {
                // α^(2kk+1)
                let mut x = 1u16;
                let mut e = 0;
                while e < 2 * kk + 1 {
                    x = gf_mul_const(x, 2, m, prim);
                    e += 1;
                }
                x
            };
            let mut p = 1u16;
            let mut j = 0;
            while j < r as usize {
                pows[kk][j] = p;
                p = gf_mul_const(p, alpha_i, m, prim);
                j += 1;
            }
            kk += 1;
        }
        SynTables { rem_table, pows }
    }
}

/// The generator of (m, t) as (g, r), or None when the pair gives no code with m·t parity bits.
const fn generator(m: u8, t: u8) -> Option<([u8; 8], u16)> {
    match Bch::new(m, t, 1) {
        Some(c) => Some((c.gen, c.r)),
        None => None,
    }
}
const fn tables_for(m: u8, t: u8) -> SynTables {
    match generator(m, t) {
        Some((g, r)) => SynTables::build(m, t, prim_of(m), &g, r),
        None => SynTables::EMPTY,
    }
}
const fn prim_of(m: u8) -> u16 {
    match m {
        7 => 0b1000_1001,
        _ => 0b1_0001_1101,
    }
}
/// The generator of each (m, t) this crate supports ([`Bch::build_generator`]), at compile
/// time: index (m − 7) · 4 + (t − 1).
const GENERATORS: [Option<([u8; 8], u16)>; 8] = [
    Bch::build_generator(7, 1),
    Bch::build_generator(7, 2),
    Bch::build_generator(7, 3),
    Bch::build_generator(7, 4),
    Bch::build_generator(8, 1),
    Bch::build_generator(8, 2),
    Bch::build_generator(8, 3),
    Bch::build_generator(8, 4),
];
/// One set per (m, t) this crate supports: index (m − 7) · 4 + (t − 1).
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")] // in RAM with the decoder: from flash the pack's FEC cost 2k cycles more a block (2026-09-28)
static TABLES: [SynTables; 8] = [
    tables_for(7, 1),
    tables_for(7, 2),
    tables_for(7, 3),
    tables_for(7, 4),
    tables_for(8, 1),
    tables_for(8, 2),
    tables_for(8, 3),
    tables_for(8, 4),
];

/// Log and antilog tables of GF(2^m) for the fields the codes use (m 7 and 8): `exp` twice
/// over so a sum of two logs indexes it directly, `log[0]` unused.  The decoder's multiplies
/// were bit-serial and its Chien search raised α to each position by square-and-multiply:
/// ~500 us for a block with an error on the pack's core 0, which held the audio task and cost
/// the next blocks their decode in time (2026-09-30).
struct GfTables {
    exp: [u16; 2 * FIELD_MAX],
    log: [u16; FIELD_MAX],
    /// `quad[c]`: a y with y² + y = c (the other is y + 1), or `NO_ROOT`: the two-error
    /// locator's roots without a Chien search (`Bch::decode`).
    quad: [u16; FIELD_MAX],
}

const NO_ROOT: u16 = 0xFFFF;

impl GfTables {
    const fn build(m: u8) -> GfTables {
        let n = (1usize << m) - 1;
        let prim = prim_of(m);
        let mut exp = [0u16; 2 * FIELD_MAX];
        let mut log = [0u16; FIELD_MAX];
        let mut x = 1u16;
        let mut i = 0;
        while i < n {
            exp[i] = x;
            exp[i + n] = x;
            log[x as usize] = i as u16;
            x <<= 1;
            if x & (1 << m) != 0 {
                x ^= prim;
            }
            i += 1;
        }
        let mut quad = [NO_ROOT; FIELD_MAX];
        let mut y = 0usize;
        while y <= n {
            let sq = if y == 0 { 0 } else { exp[(2 * log[y] as usize) % n] };
            let c = (sq ^ y as u16) as usize;
            if quad[c] == NO_ROOT {
                quad[c] = y as u16;
            }
            y += 1;
        }
        GfTables { exp, log, quad }
    }
}

/// Index m − 7.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
static GF: [GfTables; 2] = [GfTables::build(7), GfTables::build(8)];

/// Largest field: GF(2^8), 255 elements.
const FIELD_MAX: usize = 256;
/// Most correctable errors supported.
const T_MAX: usize = 4;

impl Bch {
    /// Build the code.  `m` is 7 or 8, `t` ≤ 4, `k` ≤ 2^m − 1 − m·t.
    /// Returns `None` if the parameters do not give a code with exactly
    /// `m·t` parity bits (true for every (m, t) used here; other pairs can
    /// have fewer because minimal polynomials coincide).
    ///
    /// The generator comes from [`GENERATORS`], built at compile time: building it here (the
    /// field, then the product over the cyclotomic cosets, bit-serial multiplies) made a
    /// two-mix `BlockPlan::new` cost ~1.2 us on the host, twelve ChaCha20-Poly1305 block tags'
    /// worth (so ~150-300 us on the Pico 2's core 0, estimated from that ratio, not measured),
    /// and the pack builds a plan at every beacon it verifies (air format 3, ten a second in
    /// band, on the audio task), 2026-10-14.
    pub const fn new(m: u8, t: u8, k: u16) -> Option<Bch> {
        if !matches!(m, 7 | 8) || t as usize > T_MAX || t == 0 {
            return None;
        }
        let Some((g, r)) = GENERATORS[(m as usize - 7) * 4 + (t as usize - 1)] else {
            return None;
        };
        let n_full = (1u32 << m) - 1;
        if k as u32 + r as u32 > n_full {
            return None;
        }
        if r as usize > R_MAX {
            return None;
        }
        Some(Bch {
            m,
            t,
            k,
            r,
            gen: g,
            tables: &TABLES[(m as usize - 7) * 4 + (t as usize - 1)],
        })
    }

    /// The generator polynomial of (m, t) as (g, r), g's bit i the coefficient of x^i, or
    /// None when the pair gives no binary code with exactly m·t parity bits.  Compile time only
    /// ([`GENERATORS`]).
    const fn build_generator(m: u8, t: u8) -> Option<([u8; 8], u16)> {
        let prim: u16 = match m {
            7 => 0b1000_1001,   // x^7 + x^3 + 1
            8 => 0b1_0001_1101, // x^8 + x^4 + x^3 + x^2 + 1
            _ => return None,
        };
        if t as usize > T_MAX || t == 0 {
            return None;
        }
        let n_full = (1u32 << m) - 1;
        // Field tables: exp[i] = α^i.
        let mut exp = [0u16; FIELD_MAX];
        let mut x = 1u16;
        let mut i = 0;
        while i < n_full as usize {
            exp[i] = x;
            x <<= 1;
            if x & (1 << m) != 0 {
                x ^= prim;
            }
            i += 1;
        }
        // Generator = lcm of minimal polynomials of α^1, α^3, …, α^(2t−1).
        // Build it as the product over the cyclotomic cosets of those
        // exponents, multiplying (x − α^j) for each j in the coset.  A
        // polynomial over GF(2^m) with coefficients in a fixed array; it
        // ends up binary.
        let mut gen = [0u16; 64]; // coefficients over GF(2^m), degree ≤ 32
        gen[0] = 1;
        let mut deg = 0usize;
        let mut used = [false; FIELD_MAX];
        let mut odd = 1u32;
        while odd <= 2 * t as u32 - 1 {
            let mut j = odd;
            // Walk the coset {odd, 2·odd, 4·odd, …} mod n_full.
            let mut first = true;
            while first || j != odd {
                first = false;
                if !used[j as usize] {
                    used[j as usize] = true;
                    // gen *= (x + α^j)
                    let root = exp[j as usize];
                    let mut d = deg + 1;
                    while d > 0 {
                        // new[d] = old[d-1] + old[d]*root
                        let lo = if d >= 1 { gen[d - 1] } else { 0 };
                        let hi = gen[d];
                        gen[d] = lo ^ gf_mul_const(hi, root, m, prim);
                        d -= 1;
                    }
                    gen[0] = gf_mul_const(gen[0], root, m, prim);
                    deg += 1;
                }
                j = (j * 2) % n_full;
            }
            odd += 2;
        }
        let r = deg as u16;
        if r != m as u16 * t as u16 || r > 64 {
            return None;
        }
        // Must be binary.
        let mut g = [0u8; 8];
        let mut i = 0;
        while i <= deg {
            if gen[i] > 1 {
                return None;
            }
            if gen[i] == 1 {
                g[i >> 3] |= 1 << (i & 7);
            }
            i += 1;
        }
        Some((g, r))
    }

    /// The remainder of the codeword polynomial at `[start, start+n)` mod
    /// g(x), coefficient of x^i at bit i: a byte at a time through the
    /// table where the bits are byte-aligned, bit-serially at the ends.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
    fn remainder(&self, bytes: &[u8], start: usize) -> u32 {
        let n = self.codeword_bits();
        let r = self.r as usize;
        let mask: u32 = if r == 32 { u32::MAX } else { (1u32 << r) - 1 };
        let mut gpoly = 0u32;
        for i in 0..r {
            if self.gen_bit(i) {
                gpoly |= 1 << i;
            }
        }
        let mut rem = 0u32;
        let mut idx = 0usize;
        // rem ← rem·x + bit (mod g): the new bit enters at x^0 and the
        // coefficient shifted out at x^r is reduced (not the augmented form
        // `encode` uses, which computes data·x^r mod g)
        let bit_in = |rem: &mut u32, bit: bool| {
            let top = (*rem >> (r - 1)) & 1 == 1;
            *rem = ((*rem << 1) & mask) | bit as u32;
            if top {
                *rem ^= gpoly;
            }
        };
        while idx < n && (start + idx) & 7 != 0 {
            bit_in(&mut rem, get_bit(bytes, start + idx));
            idx += 1;
        }
        while r >= 8 && idx + 8 <= n {
            // rem·x^8 + byte(x) = top·x^r + (low·x^8 + byte): the table holds top·x^r mod g
            let byte = bytes[(start + idx) >> 3];
            let top = ((rem >> (r - 8)) & 0xFF) as usize;
            rem = ((rem << 8) & mask) ^ byte as u32 ^ self.tables.rem_table[top];
            idx += 8;
        }
        while idx < n {
            bit_in(&mut rem, get_bit(bytes, start + idx));
            idx += 1;
        }
        rem
    }

    /// Syndromes S_1 .. S_2t of the codeword at `start`: S_i = c(α^i) =
    /// R(α^i) with R = c mod g, since g(α^i) = 0; the even ones are the
    /// squares of the odd ones (binary BCH).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
    fn syndromes(&self, bytes: &[u8], start: usize) -> [u16; 2 * T_MAX] {
        let t = self.t as usize;
        let r = self.r as usize;
        let rem = self.remainder(bytes, start);
        let mut syn = [0u16; 2 * T_MAX];
        for kk in 0..t {
            let mut s = 0u16;
            let mut bits = rem;
            let mut j = 0;
            while bits != 0 && j < r {
                if bits & 1 == 1 {
                    s ^= self.tables.pows[kk][j];
                }
                bits >>= 1;
                j += 1;
            }
            syn[2 * kk] = s;
        }
        for i in 1..=t {
            let s = syn[i - 1];
            syn[2 * i - 1] = self.gf_mul(s, s);
        }
        syn
    }

    pub const fn data_bits(&self) -> usize {
        self.k as usize
    }
    pub const fn parity_bits(&self) -> usize {
        self.r as usize
    }
    pub const fn codeword_bits(&self) -> usize {
        (self.k + self.r) as usize
    }
    pub const fn corrects(&self) -> usize {
        self.t as usize
    }

    #[inline]
    fn gen_bit(&self, i: usize) -> bool {
        (self.gen[i >> 3] >> (i & 7)) & 1 == 1
    }

    /// Systematic encode: the `k` data bits at `[start, start+k)` of
    /// `bytes` are read and the `r` parity bits are written at
    /// `[start+k, start+k+r)`.  Parity = (data · x^r) mod g(x).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")] // runs from RAM: the pack decodes every block with this (2026-09-14)
    pub fn encode(&self, bytes: &mut [u8], start: usize) {
        let k = self.k as usize;
        let r = self.r as usize;
        // Remainder register, bit i = coefficient of x^i, r bits.
        let mut rem: u64 = 0;
        let mask: u64 = if r == 64 { u64::MAX } else { (1u64 << r) - 1 };
        let mut gpoly: u64 = 0;
        for i in 0..r {
            if self.gen_bit(i) {
                gpoly |= 1 << i;
            }
        }
        for i in 0..k {
            // Data bit i is the coefficient of x^(k-1-i) in the message;
            // process MSB first: shift in.
            let top = (rem >> (r - 1)) & 1 == 1;
            let d = get_bit(bytes, start + i);
            rem = (rem << 1) & mask;
            if top ^ d {
                rem ^= gpoly;
            }
        }
        // Parity bits: coefficient of x^(r-1) first.
        for i in 0..r {
            set_bit(bytes, start + k + i, (rem >> (r - 1 - i)) & 1 == 1);
        }
    }

    #[inline]
    fn gf(&self) -> &'static GfTables {
        &GF[(self.m - 7) as usize]
    }
    #[inline]
    fn gf_mul(&self, a: u16, b: u16) -> u16 {
        if a == 0 || b == 0 {
            return 0;
        }
        let g = self.gf();
        g.exp[g.log[a as usize] as usize + g.log[b as usize] as usize]
    }
    /// α^e.
    #[cfg(test)]
    fn gf_pow_alpha(&self, e: u32) -> u16 {
        let n = (1u32 << self.m) - 1;
        self.gf().exp[(e % n) as usize]
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
    fn gf_inv(&self, a: u16) -> u16 {
        let n = (1usize << self.m) - 1;
        let g = self.gf();
        g.exp[(n - g.log[a as usize] as usize) % n]
    }

    /// Decode in place: reads the codeword at `[start, start+k+r)`, fixes
    /// up to `t` bit errors, and returns how many it corrected, or `None`
    /// if there were more than `t` (the bits are then left untouched
    /// except where a wrong correction was undone).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")] // runs from RAM: the pack decodes every block with this (2026-09-14)
    pub fn decode(&self, bytes: &mut [u8], start: usize) -> Option<usize> {
        let n = self.codeword_bits();
        let t = self.t as usize;
        // Syndromes from the remainder mod g(x) (a byte-table pass and a
        // few lookups; the per-bit antilog loop this replaces was ~2 000
        // cycles per 70-bit codeword on the RP2350, 2026-09-28).
        let syn = self.syndromes(bytes, start);
        let all_zero = syn.iter().all(|&s| s == 0);
        if all_zero {
            return Some(0);
        }
        // Berlekamp–Massey for the error locator Λ(x), binary simplification not
        // used; general form, t ≤ 4 so arrays are tiny.
        let mut lambda = [0u16; T_MAX + 1];
        let mut b = [0u16; T_MAX + 1];
        lambda[0] = 1;
        b[0] = 1;
        let mut l = 0usize;
        let mut mm = 1usize;
        let mut bb = 1u16;
        for nn in 0..2 * t {
            // discrepancy d = S_n + Σ_{i=1}^{l} λ_i S_{n−i}
            let mut d = syn[nn];
            for i in 1..=l {
                if nn >= i {
                    d ^= self.gf_mul(lambda[i], syn[nn - i]);
                }
            }
            if d == 0 {
                mm += 1;
                continue;
            }
            let coef = self.gf_mul(d, self.gf_inv(bb));
            let mut tnew = lambda;
            // λ(x) -= coef · x^m · b(x)
            for i in 0..=T_MAX {
                if i + mm <= T_MAX {
                    tnew[i + mm] ^= self.gf_mul(coef, b[i]);
                }
            }
            if 2 * l <= nn {
                l = nn + 1 - l;
                if l > T_MAX {
                    // More errors than any supported code corrects: give up
                    // before the locator outgrows its array.
                    return None;
                }
                b = lambda;
                bb = d;
                mm = 1;
            } else {
                mm += 1;
            }
            lambda = tnew;
        }
        if l > t {
            return None;
        }
        let nfull = (1usize << self.m) - 1;
        let g = self.gf();
        // One or two errors: the error locators X = α^j straight from Λ (Λ = Π(1 + X·x)), a
        // few lookups.  The Chien search below costs n·(l+1) steps with a divide each, and a
        // burst of corrected blocks (a fast fade) held the pack's checks past their DAC slots:
        // every corrected block concealed although none was lost (2026-10-06).
        let mut fixes = [0usize; T_MAX];
        let mut nfix = 0usize;
        let direct = match l {
            1 if lambda[1] != 0 => {
                let j = g.log[lambda[1] as usize] as usize;
                if j >= n {
                    return None;
                }
                fixes[0] = n - 1 - j;
                nfix = 1;
                true
            }
            2 if lambda[1] != 0 && lambda[2] != 0 => {
                // X1, X2 are the roots of z² + λ1·z + λ2; with z = λ1·y: y² + y = λ2 / λ1²
                let l1 = g.log[lambda[1] as usize] as usize;
                let l2 = g.log[lambda[2] as usize] as usize;
                let c = g.exp[(l2 + 2 * (nfull - l1)) % nfull];
                let y = g.quad[c as usize];
                if y == NO_ROOT || y == 0 {
                    return None;
                }
                let x1 = g.exp[g.log[y as usize] as usize + l1];
                let x2 = x1 ^ lambda[1];
                if x2 == 0 {
                    return None;
                }
                let (j1, j2) = (g.log[x1 as usize] as usize, g.log[x2 as usize] as usize);
                if j1 >= n || j2 >= n || j1 == j2 {
                    return None;
                }
                fixes[0] = n - 1 - j1;
                fixes[1] = n - 1 - j2;
                nfix = 2;
                true
            }
            _ => false,
        };
        if direct {
            if !self.errors_match(&syn, n, &fixes[..nfix]) {
                return None;
            }
            for &f in &fixes[..nfix] {
                flip_bit(bytes, start + f);
            }
            return Some(nfix);
        }
        // Chien search: roots of Λ(x) are α^(−j) for error positions j.  Term i of Λ(α^(−j))
        // is λ_i·α^(−ij): kept as its log, which steps down by i each position.
        let mut term_log = [0usize; T_MAX + 1];
        for i in 0..=l {
            term_log[i] = if lambda[i] == 0 { usize::MAX } else { g.log[lambda[i] as usize] as usize };
        }
        for j in 0..n as u32 {
            let mut v = 0u16;
            for i in 0..=l {
                let tl = term_log[i];
                if tl != usize::MAX {
                    v ^= g.exp[tl];
                    term_log[i] = (tl + nfull - i) % nfull;
                }
            }
            if v == 0 {
                if nfix == T_MAX {
                    return None;
                }
                // position j counts from the last transmitted bit (x^0).
                fixes[nfix] = n - 1 - j as usize;
                nfix += 1;
            }
        }
        if nfix != l {
            return None;
        }
        // Verify: the corrected word's syndromes must vanish, else the bits stay as they came.
        if !self.errors_match(&syn, n, &fixes[..nfix]) {
            return None;
        }
        for &f in &fixes[..nfix] {
            flip_bit(bytes, start + f);
        }
        Some(nfix)
    }

    /// Whether bit errors at the positions `fixes` give the received odd syndromes S_j
    /// (Σ α^(j·x), x = n − 1 − position, j = 1, 3, …, 2t − 1).  The syndromes are linear in the
    /// word and the even ones are squares of the others, so this holds exactly when the word
    /// with those bits flipped has every syndrome zero: the decoder's check, which it made by
    /// flipping, a second remainder pass and an undo (~1/3 of a one-error decode on the M7
    /// model; bch-fast, 2026-10-15), now a few table reads, flipping only what passes.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
    fn errors_match(&self, syn: &[u16; 2 * T_MAX], n: usize, fixes: &[usize]) -> bool {
        let nfull = (1usize << self.m) - 1;
        let g = self.gf();
        // α^(j·x) stepped from j to j + 2: exponent j·x and its step 2x, both mod 2^m − 1
        let mut e = [0usize; T_MAX];
        let mut e2 = [0usize; T_MAX];
        for (i, &f) in fixes.iter().enumerate() {
            let x = n - 1 - f;
            e[i] = x % nfull;
            e2[i] = (2 * x) % nfull;
        }
        for kk in 0..self.t as usize {
            let mut v = 0u16;
            for i in 0..fixes.len() {
                v ^= g.exp[e[i]];
                e[i] += e2[i];
                if e[i] >= nfull {
                    e[i] -= nfull;
                }
            }
            if v != syn[2 * kk] {
                return false;
            }
        }
        true
    }
}

/// GF(2^m) multiply by shift-and-add with the primitive polynomial.

const fn gf_mul_const(a: u16, b: u16, m: u8, prim: u16) -> u16 {
    let mut a = a;
    let mut b = b;
    let mut p = 0u16;
    let hi = 1u16 << m;
    while b != 0 {
        if b & 1 == 1 {
            p ^= a;
        }
        b >>= 1;
        a <<= 1;
        if a & hi != 0 {
            a ^= prim;
        }
    }
    p
}

/// The codes the link modes use, at their nominal data lengths (the
/// transport shortens them further or less depending on what it folds in).
pub mod codes {
    use super::Bch;
    const fn must(c: Option<Bch>) -> Bch {
        match c {
            Some(c) => c,
            None => panic!("bad code"),
        }
    }
    /// Low-band protection of one stereo mix in `standard`: (70,56), t = 2.
    pub const STANDARD_STEREO: Bch = must(Bch::new(7, 2, 56));
    /// Low-band protection of one mono mix in `standard`: (35,28), t = 1.
    pub const STANDARD_MONO: Bch = must(Bch::new(7, 1, 28));
    /// Whole stereo mix in `range`: (132,108), t = 3.
    pub const RANGE_STEREO: Bch = must(Bch::new(8, 3, 108));
    /// Whole mono mix in `range`: (70,56), t = 2.
    pub const RANGE_MONO: Bch = must(Bch::new(7, 2, 56));
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 11
        }
    }

    fn random_data(rng: &mut Lcg, bytes: &mut [u8], start: usize, k: usize) {
        for i in 0..k {
            set_bit(bytes, start + i, rng.next() & 1 == 1);
        }
    }

    /// `Bch::decode` as it was before bch-fast (2026-10-15), kept verbatim as the reference
    /// (`self` renamed): the new one must make the same decisions and the same corrected words.
    mod reference {
        use super::super::*;

        /// Decode in place: reads the codeword at `[start, start+k+r)`, fixes
        /// up to `t` bit errors, and returns how many it corrected, or `None`
        /// if there were more than `t` (the bits are then left untouched
        /// except where a wrong correction was undone).
        pub(super) fn decode(code: &Bch, bytes: &mut [u8], start: usize) -> Option<usize> {
            let n = code.codeword_bits();
            let t = code.t as usize;
            // Syndromes from the remainder mod g(x) (a byte-table pass and a
            // few lookups; the per-bit antilog loop this replaces was ~2 000
            // cycles per 70-bit codeword on the RP2350, 2026-09-28).
            let syn = code.syndromes(bytes, start);
            let all_zero = syn.iter().all(|&s| s == 0);
            if all_zero {
                return Some(0);
            }
            // Berlekamp–Massey for the error locator Λ(x), binary simplification not
            // used; general form, t ≤ 4 so arrays are tiny.
            let mut lambda = [0u16; T_MAX + 1];
            let mut b = [0u16; T_MAX + 1];
            lambda[0] = 1;
            b[0] = 1;
            let mut l = 0usize;
            let mut mm = 1usize;
            let mut bb = 1u16;
            for nn in 0..2 * t {
                // discrepancy d = S_n + Σ_{i=1}^{l} λ_i S_{n−i}
                let mut d = syn[nn];
                for i in 1..=l {
                    if nn >= i {
                        d ^= code.gf_mul(lambda[i], syn[nn - i]);
                    }
                }
                if d == 0 {
                    mm += 1;
                    continue;
                }
                let coef = code.gf_mul(d, code.gf_inv(bb));
                let mut tnew = lambda;
                // λ(x) -= coef · x^m · b(x)
                for i in 0..=T_MAX {
                    if i + mm <= T_MAX {
                        tnew[i + mm] ^= code.gf_mul(coef, b[i]);
                    }
                }
                if 2 * l <= nn {
                    l = nn + 1 - l;
                    if l > T_MAX {
                        // More errors than any supported code corrects: give up
                        // before the locator outgrows its array.
                        return None;
                    }
                    b = lambda;
                    bb = d;
                    mm = 1;
                } else {
                    mm += 1;
                }
                lambda = tnew;
            }
            if l > t {
                return None;
            }
            let nfull = (1usize << code.m) - 1;
            let g = code.gf();
            // One or two errors: the error locators X = α^j straight from Λ (Λ = Π(1 + X·x)), a
            // few lookups.  The Chien search below costs n·(l+1) steps with a divide each, and a
            // burst of corrected blocks (a fast fade) held the pack's checks past their DAC slots:
            // every corrected block concealed although none was lost (2026-10-06).
            let mut fixes = [0usize; T_MAX];
            let mut nfix = 0usize;
            let direct = match l {
                1 if lambda[1] != 0 => {
                    let j = g.log[lambda[1] as usize] as usize;
                    if j >= n {
                        return None;
                    }
                    fixes[0] = n - 1 - j;
                    nfix = 1;
                    true
                }
                2 if lambda[1] != 0 && lambda[2] != 0 => {
                    // X1, X2 are the roots of z² + λ1·z + λ2; with z = λ1·y: y² + y = λ2 / λ1²
                    let l1 = g.log[lambda[1] as usize] as usize;
                    let l2 = g.log[lambda[2] as usize] as usize;
                    let c = g.exp[(l2 + 2 * (nfull - l1)) % nfull];
                    let y = g.quad[c as usize];
                    if y == NO_ROOT || y == 0 {
                        return None;
                    }
                    let x1 = g.exp[g.log[y as usize] as usize + l1];
                    let x2 = x1 ^ lambda[1];
                    if x2 == 0 {
                        return None;
                    }
                    let (j1, j2) = (g.log[x1 as usize] as usize, g.log[x2 as usize] as usize);
                    if j1 >= n || j2 >= n || j1 == j2 {
                        return None;
                    }
                    fixes[0] = n - 1 - j1;
                    fixes[1] = n - 1 - j2;
                    nfix = 2;
                    true
                }
                _ => false,
            };
            if direct {
                for &f in &fixes[..nfix] {
                    flip_bit(bytes, start + f);
                }
                let ok = code.syndromes(bytes, start)[..2 * t].iter().all(|&s| s == 0);
                if !ok {
                    for &f in &fixes[..nfix] {
                        flip_bit(bytes, start + f);
                    }
                    return None;
                }
                return Some(nfix);
            }
            // Chien search: roots of Λ(x) are α^(−j) for error positions j.  Term i of Λ(α^(−j))
            // is λ_i·α^(−ij): kept as its log, which steps down by i each position.
            let mut term_log = [0usize; T_MAX + 1];
            for i in 0..=l {
                term_log[i] = if lambda[i] == 0 { usize::MAX } else { g.log[lambda[i] as usize] as usize };
            }
            for j in 0..n as u32 {
                let mut v = 0u16;
                for i in 0..=l {
                    let tl = term_log[i];
                    if tl != usize::MAX {
                        v ^= g.exp[tl];
                        term_log[i] = (tl + nfull - i) % nfull;
                    }
                }
                if v == 0 {
                    if nfix == T_MAX {
                        return None;
                    }
                    // position j counts from the last transmitted bit (x^0).
                    fixes[nfix] = n - 1 - j as usize;
                    nfix += 1;
                }
            }
            if nfix != l {
                return None;
            }
            for &f in &fixes[..nfix] {
                flip_bit(bytes, start + f);
            }
            // Verify: syndromes must now vanish; otherwise undo.
            let ok = code.syndromes(bytes, start)[..2 * t].iter().all(|&s| s == 0);
            if !ok {
                for &f in &fixes[..nfix] {
                    flip_bit(bytes, start + f);
                }
                return None;
            }
            Some(nfix)
        }
    }

    /// Every remainder a received word can have (2^r: a codeword plus each parity pattern), so
    /// every input the decoder can see: the new decoder and the reference give the same result
    /// and the same bits.
    fn every_remainder_matches_reference(code: Bch, start: usize, seed: u64) {
        let mut rng = Lcg(seed);
        let n = code.codeword_bits();
        let r = code.parity_bits();
        let mut buf = [0u8; 48];
        random_data(&mut rng, &mut buf, start, code.data_bits());
        code.encode(&mut buf, start);
        let mut fixed = 0u64;
        for p in 0u64..1 << r {
            let mut x = buf;
            for i in 0..r {
                if (p >> i) & 1 == 1 {
                    flip_bit(&mut x, start + n - 1 - i);
                }
            }
            let mut y = x;
            let a = code.decode(&mut x, start);
            let b = reference::decode(&code, &mut y, start);
            assert_eq!(a, b, "{code:?} parity {p:#x}");
            assert_eq!(x, y, "{code:?} parity {p:#x}");
            fixed += a.is_some() as u64;
        }
        assert!(fixed > 0);
    }

    /// The link modes' codes (r 7 to 24) and the other m 7 / 8 codes up to r 21.
    #[test]
    fn every_remainder_of_the_shipping_codes_matches_reference() {
        every_remainder_matches_reference(codes::STANDARD_STEREO, 5, 1);
        every_remainder_matches_reference(codes::STANDARD_MONO, 0, 2);
        every_remainder_matches_reference(codes::RANGE_MONO, 3, 3);
        every_remainder_matches_reference(Bch::new(7, 2, 77).unwrap(), 0, 4); // pcm's codec-lab standard
        every_remainder_matches_reference(Bch::new(7, 2, 113).unwrap(), 0, 5);
        every_remainder_matches_reference(Bch::new(8, 1, 247).unwrap(), 2, 6);
        every_remainder_matches_reference(Bch::new(8, 1, 100).unwrap(), 2, 7);
        every_remainder_matches_reference(Bch::new(8, 2, 120).unwrap(), 1, 8);
        every_remainder_matches_reference(Bch::new(7, 3, 60).unwrap(), 0, 9);
    }

    /// r 24 (`range`'s stereo code, the Chien search path): 16.8 M words.
    #[test]
    #[ignore]
    fn every_remainder_of_range_stereo_matches_reference() {
        every_remainder_matches_reference(codes::RANGE_STEREO, 3, 10);
        every_remainder_matches_reference(Bch::new(8, 3, 30).unwrap(), 0, 11);
    }

    /// r 28 and 32 (m 7 / 8, t 4: no link mode uses them): random words, every error count.
    #[test]
    fn t4_codes_match_reference() {
        let mut rng = Lcg(12);
        for code in [Bch::new(7, 4, 70).unwrap(), Bch::new(8, 4, 200).unwrap()] {
            let n = code.codeword_bits();
            for trial in 0..200_000 {
                let start = trial % 8;
                let mut buf = [0u8; 48];
                random_data(&mut rng, &mut buf, start, code.data_bits());
                code.encode(&mut buf, start);
                let e = trial % 12;
                for _ in 0..e {
                    flip_bit(&mut buf, start + (rng.next() as usize) % n);
                }
                let mut y = buf;
                let a = code.decode(&mut buf, start);
                let b = reference::decode(&code, &mut y, start);
                assert_eq!(a, b);
                assert_eq!(buf, y);
            }
        }
    }

    fn check(code: Bch, errors: usize, trials: usize, seed: u64) -> usize {
        let mut rng = Lcg(seed);
        let n = code.codeword_bits();
        let start = 5; // unaligned on purpose
        let mut failures = 0;
        for _ in 0..trials {
            let mut buf = [0u8; 64];
            random_data(&mut rng, &mut buf, start, code.data_bits());
            code.encode(&mut buf, start);
            let clean = buf;
            // Distinct error positions.
            let mut pos = [usize::MAX; 8];
            let mut placed = 0;
            while placed < errors {
                let p = (rng.next() as usize) % n;
                if !pos[..placed].contains(&p) {
                    pos[placed] = p;
                    placed += 1;
                }
            }
            for &p in &pos[..placed] {
                flip_bit(&mut buf, start + p);
            }
            match code.decode(&mut buf, start) {
                Some(c) if c == errors && buf == clean => {}
                _ => failures += 1,
            }
        }
        failures
    }

    #[test]
    fn code_parameters_match_the_link_mode_budgets() {
        assert_eq!(
            (
                codes::STANDARD_STEREO.data_bits(),
                codes::STANDARD_STEREO.parity_bits(),
                codes::STANDARD_STEREO.corrects()
            ),
            (56, 14, 2)
        );
        assert_eq!(
            (
                codes::STANDARD_MONO.data_bits(),
                codes::STANDARD_MONO.parity_bits(),
                codes::STANDARD_MONO.corrects()
            ),
            (28, 7, 1)
        );
        assert_eq!(
            (
                codes::RANGE_STEREO.data_bits(),
                codes::RANGE_STEREO.parity_bits(),
                codes::RANGE_STEREO.corrects()
            ),
            (108, 24, 3)
        );
        assert_eq!(
            (
                codes::RANGE_MONO.data_bits(),
                codes::RANGE_MONO.parity_bits(),
                codes::RANGE_MONO.corrects()
            ),
            (56, 14, 2)
        );
    }

    /// The remainder-based syndromes against the definition S_i = c(α^i)
    /// evaluated bit by bit (Horner), for random words with random errors,
    /// at aligned and unaligned starts, every code.
    #[test]
    fn syndromes_match_the_definition() {
        let mut rng = Lcg(7);
        for code in [codes::STANDARD_STEREO, codes::STANDARD_MONO, codes::RANGE_STEREO, codes::RANGE_MONO] {
            let n = code.codeword_bits();
            for start in [0usize, 3, 5, 8, 13] {
                for _ in 0..200 {
                    let mut buf = [0u8; 64];
                    random_data(&mut rng, &mut buf, start, code.data_bits());
                    code.encode(&mut buf, start);
                    let errors = (rng.next() % 5) as usize;
                    for _ in 0..errors {
                        let p = (rng.next() as usize) % n;
                        flip_bit(&mut buf, start + p);
                    }
                    let fast = code.syndromes(&buf, start);
                    for i in 1..=2 * code.t as usize {
                        let alpha_i = code.gf_pow_alpha(i as u32);
                        let mut s = 0u16;
                        for idx in 0..n {
                            s = code.gf_mul(s, alpha_i);
                            if get_bit(&buf, start + idx) {
                                s ^= 1;
                            }
                        }
                        assert_eq!(fast[i - 1], s, "code {:?} start {} S_{}", (code.m, code.t), start, i);
                    }
                }
            }
        }
    }

    /// The byte-table remainder against a bit-serial one.
    #[test]
    fn remainder_table_matches_bit_serial() {
        let mut rng = Lcg(3);
        for code in [codes::STANDARD_STEREO, codes::RANGE_STEREO] {
            let n = code.codeword_bits();
            let r = code.r as usize;
            let mask: u32 = (1u32 << r) - 1;
            let mut gpoly = 0u32;
            for i in 0..r {
                if code.gen_bit(i) {
                    gpoly |= 1 << i;
                }
            }
            for start in [0usize, 5] {
                let mut buf = [0u8; 64];
                random_data(&mut rng, &mut buf, start, n);
                let mut rem = 0u32;
                for idx in 0..n {
                    let top = (rem >> (r - 1)) & 1 == 1;
                    rem = ((rem << 1) & mask) | get_bit(&buf, start + idx) as u32;
                    if top {
                        rem ^= gpoly;
                    }
                }
                assert_eq!(code.remainder(&buf, start), rem, "code {:?} start {}", (code.m, code.t), start);
            }
        }
    }

    #[test]
    fn corrects_up_to_t_errors() {
        for code in [
            codes::STANDARD_STEREO,
            codes::STANDARD_MONO,
            codes::RANGE_STEREO,
            codes::RANGE_MONO,
        ] {
            for e in 0..=code.corrects() {
                assert_eq!(
                    check(code, e, 300, 7 + e as u64),
                    0,
                    "{} errors on ({},{})",
                    e,
                    code.codeword_bits(),
                    code.data_bits()
                );
            }
        }
    }

    /// Every single error and every pair, at every position, on each code with t ≤ 2 (the
    /// closed-form locator path): corrected back to the exact codeword, the count right.
    #[test]
    fn one_and_two_errors_are_corrected_at_every_position() {
        // the codes constants, and the ones the pack's blocks use (shortened to the plan's data
        // bits: standard stereo (86,72), mono (51,44), BlockPlan 2026-10-06)
        let plan_stereo = Bch::new(7, 2, 72).unwrap();
        let plan_mono = Bch::new(7, 1, 44).unwrap();
        for code in [codes::STANDARD_STEREO, codes::STANDARD_MONO, plan_stereo, plan_mono] {
            let n = code.codeword_bits();
            let k = code.data_bits();
            let mut clean = [0u8; 64];
            let mut x = 0x1234_5678u32;
            for i in 0..k {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                if x & 1 == 1 {
                    flip_bit(&mut clean, 3 + i);
                }
            }
            code.encode(&mut clean, 3);
            assert_eq!(code.decode(&mut clean.clone(), 3), Some(0));
            for a in 0..n {
                let mut b = clean;
                flip_bit(&mut b, 3 + a);
                assert_eq!(code.decode(&mut b, 3), Some(1), "one error at {a} of {n}");
                assert_eq!(b, clean, "one error at {a} of {n}: not restored");
                if code.corrects() >= 2 {
                    for c in a + 1..n {
                        let mut b = clean;
                        flip_bit(&mut b, 3 + a);
                        flip_bit(&mut b, 3 + c);
                        assert_eq!(code.decode(&mut b, 3), Some(2), "errors at {a} and {c} of {n}");
                        assert_eq!(b, clean, "errors at {a} and {c} of {n}: not restored");
                    }
                }
            }
        }
    }

    #[test]
    fn more_than_t_errors_is_detected_or_at_least_not_silently_wrong() {
        // With t+1 errors a BCH decoder may miscorrect; it must never
        // return Some(c) with a codeword that differs from a valid one in
        // a way the syndromes miss.  We only require: never claims success
        // while leaving a non-codeword (the verify pass).
        let code = codes::STANDARD_STEREO;
        let mut rng = Lcg(99);
        let n = code.codeword_bits();
        let mut miscorrected = 0;
        for _ in 0..500 {
            let mut buf = [0u8; 32];
            random_data(&mut rng, &mut buf, 0, code.data_bits());
            code.encode(&mut buf, 0);
            let clean = buf;
            let mut pos = [usize::MAX; 3];
            let mut placed = 0;
            while placed < 3 {
                let p = (rng.next() as usize) % n;
                if !pos[..placed].contains(&p) {
                    pos[placed] = p;
                    placed += 1;
                }
            }
            for &p in &pos {
                flip_bit(&mut buf, p);
            }
            if let Some(_) = code.decode(&mut buf, 0) {
                if buf != clean {
                    miscorrected += 1;
                }
                // Whatever it returned must be a codeword.
                let mut check = buf;
                assert_eq!(code.decode(&mut check, 0), Some(0));
            }
        }
        // Informational: t+1 errors miscorrect some of the time for BCH.
        assert!(miscorrected < 500);
    }

    #[test]
    fn garbage_input_never_panics_and_rarely_passes() {
        let mut rng = Lcg(5);
        for code in [
            codes::STANDARD_STEREO,
            codes::RANGE_STEREO,
            Bch::new(8, 3, 124).unwrap(),
            Bch::new(7, 1, 44).unwrap(),
        ] {
            let mut accepted = 0;
            for _ in 0..2000 {
                let mut buf = [0u8; 32];
                for b in buf.iter_mut() {
                    *b = rng.next() as u8;
                }
                if code.decode(&mut buf, 0).is_some() {
                    accepted += 1;
                    let mut check = buf;
                    assert_eq!(
                        code.decode(&mut check, 0),
                        Some(0),
                        "accepted word must be a codeword"
                    );
                }
            }
            // The fraction of random words within distance t of a codeword:
            // Σ_{i≤t} C(n,i) / 2^r.  A t=1 code with 7 parity bits accepts
            // ~40 % of garbage, which is why the transport's tag, not the
            // FEC, is the garbage gate.
            let n = code.codeword_bits() as f64;
            let mut expect = 0f64;
            let mut c = 1f64;
            for i in 0..=code.corrects() {
                expect += c;
                c = c * (n - i as f64) / (i as f64 + 1.0);
            }
            expect /= (1u64 << code.parity_bits()) as f64;
            let frac = accepted as f64 / 2000.0;
            assert!(
                (frac - expect).abs() < 0.05,
                "({},{}) accepted {frac:.3}, expected {expect:.3}",
                code.codeword_bits(),
                code.data_bits()
            );
        }
    }

    #[test]
    fn parity_detects_single_errors() {
        let mut b = [0u8; 4];
        set_bit(&mut b, 3, true);
        set_bit(&mut b, 17, true);
        assert!(!parity(&b, 0, 32));
        flip_bit(&mut b, 9);
        assert!(parity(&b, 0, 32));
        assert!(parity(&b, 16, 8) && !parity(&b, 24, 8), "sub-range parity");
    }
}
