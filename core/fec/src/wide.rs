// SPDX-License-Identifier: AGPL-3.0-or-later
//! Long, strong binary BCH codes: GF(2^7) to GF(2^10), up to [`WIDE_T_MAX`] errors and
//! [`WIDE_R_MAX`] parity bits (the `pcm` link mode's one codeword over the top bits of every
//! sample, `docs/link/pcm_mode.md`).  [`crate::Bch`] stays as it is for the shipping modes
//! (m 7 and 8, t ≤ 4, ≤ 32 parity bits, two-error shortcut, tables in RAM on the RP2350);
//! this is a separate type so that nothing in their path changes.
//!
//! Same conventions as [`crate::Bch`]: MSB-first bit vectors, data bit i is the coefficient of
//! x^(n-1-i), the parity follows the data with the coefficient of x^(r-1) first, and the
//! primitive polynomials for m 7 and 8 are the same, so for every (m, t) both types support
//! the codes are identical (tested).
//!
//! Decoding: remainder of c(x)·x^r mod g(x) (a byte table when one is given, else
//! bit-serially), the odd syndromes read off it, Berlekamp–Massey, then a Chien search over the
//! shortened code's positions only, dividing out each root it finds and solving the last one or
//! two directly (`locate`), and a check of the positions against the syndromes before any bit
//! flips.  A clean codeword costs the remainder pass alone.  Speed-up of 2026-10-15
//! (`docs/link/pcm_mode.md` §5.2): same decisions and corrected words as before, the old decoder
//! kept in `tests` as the reference.

use crate::{flip_bit, get_bit, set_bit};

/// Most correctable errors.
pub const WIDE_T_MAX: usize = 12;
/// Most parity bits (m·t): the remainder register is a `u128`.
pub const WIDE_R_MAX: usize = 120;

/// Every (m, t)'s generator ([`WideBch::generator`]), built at compile time: index
/// (m − 7) · [`WIDE_T_MAX`] + (t − 1).
const WIDE_GENERATORS: [Option<(u128, u16)>; 4 * WIDE_T_MAX] = {
    let mut out = [None; 4 * WIDE_T_MAX];
    let mut i = 0;
    while i < out.len() {
        out[i] = WideBch::generator(7 + (i / WIDE_T_MAX) as u8, 1 + (i % WIDE_T_MAX) as u8);
        i += 1;
    }
    out
};

/// GF(2^m) for m in 7..=10: `exp` twice over (a sum of two logs indexes it directly).
struct Field {
    m: u8,
    /// 2^m − 1.
    n: usize,
    exp: &'static [u16],
    log: &'static [u16],
}

const fn prim(m: u8) -> u16 {
    match m {
        7 => 0b1000_1001,     // x^7 + x^3 + 1 (as crate::Bch)
        8 => 0b1_0001_1101,   // x^8 + x^4 + x^3 + x^2 + 1 (as crate::Bch)
        9 => 0b10_0001_0001,  // x^9 + x^4 + 1
        _ => 0b100_0000_1001, // x^10 + x^3 + 1
    }
}

const fn build_exp<const L: usize>(m: u8) -> [u16; L] {
    let n = (1usize << m) - 1;
    let mut exp = [0u16; L];
    let mut x = 1u16;
    let mut i = 0;
    while i < n {
        exp[i] = x;
        exp[i + n] = x;
        x <<= 1;
        if x & (1 << m) != 0 {
            x ^= prim(m);
        }
        i += 1;
    }
    exp
}
const fn build_log<const L: usize>(m: u8) -> [u16; L] {
    let n = (1usize << m) - 1;
    let mut log = [0u16; L];
    let mut x = 1u16;
    let mut i = 0;
    while i < n {
        log[x as usize] = i as u16;
        x <<= 1;
        if x & (1 << m) != 0 {
            x ^= prim(m);
        }
        i += 1;
    }
    log
}

static EXP7: [u16; 254] = build_exp::<254>(7);
static LOG7: [u16; 128] = build_log::<128>(7);
// 512, not 510: `Gf8` indexes it masked to 9 bits (the last two entries are never read)
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
static EXP8: [u16; 512] = build_exp::<512>(8);
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
static LOG8: [u16; 256] = build_log::<256>(8);
// two zero entries past α^(2n−1) (1022, 1023), as `EXP10`'s.  In flash: the Pico 2 pack's
// core-0 stack had ~1.6 KB above its 64 KB floor (2026-10-24), less than these 3 KB
static EXP9: [u16; 1024] = build_exp::<1024>(9);
static LOG9: [u16; 512] = build_log::<512>(9);
// two zero entries past α^(2n−1) (2046, 2047), where `scan_fixed` parks a zero term.  In
// flash, not RAM with ram-code: only the ~2 Mb/s rows use GF(2^10), and no board builds them.
static EXP10: [u16; 2048] = build_exp::<2048>(10);
static LOG10: [u16; 1024] = build_log::<1024>(10);

/// `quad[c]`: a y with y² + y = c (the other is y + 1), or [`crate::NO_ROOT`]: the last two
/// roots of a locator in closed form (`locate`), as `crate::GF`'s for m 7 and 8.  `L` = 2^m.
#[cfg(not(feature = "ram-code"))]
const fn build_quad<const L: usize>(m: u8) -> [u16; L] {
    let n = L - 1;
    let mut quad = [crate::NO_ROOT; L];
    // y = 0 (and 1) give c = 0: entered as 0, which the decoder refuses, as `crate::GF`'s
    quad[0] = 0;
    let mut y = 1u16;
    let mut i = 0;
    // y² + y over the non-zero y as α^i
    while i < n {
        let sq = gf_mul_const(y, y, m);
        let c = (sq ^ y) as usize;
        if quad[c] == crate::NO_ROOT {
            quad[c] = y;
        }
        y <<= 1;
        if y & (1 << m) != 0 {
            y ^= prim(m);
        }
        i += 1;
    }
    quad
}
// (m 9 and 10: the one-codeword rows' fields; not with ram-code, whose Pico 2 RAM is short and
// whose decoder takes the scan)
#[cfg(not(feature = "ram-code"))]
static QUAD9: [u16; 512] = build_quad::<512>(9);
#[cfg(all(not(feature = "ram-code"), any(test, feature = "gf10")))]
static QUAD10: [u16; 1024] = build_quad::<1024>(10);

fn field(m: u8) -> Field {
    let (exp, log): (&'static [u16], &'static [u16]) = match m {
        7 => (&EXP7, &LOG7),
        8 => (&EXP8, &LOG8),
        9 => (&EXP9, &LOG9),
        _ => (&EXP10, &LOG10),
    };
    Field {
        m,
        n: (1usize << m) - 1,
        exp,
        log,
    }
}

/// (the reference decoder in `tests` multiplies with these)
#[cfg(test)]
impl Field {
    #[inline]
    fn mul(&self, a: u16, b: u16) -> u16 {
        if a == 0 || b == 0 {
            0
        } else {
            self.exp[self.log[a as usize] as usize + self.log[b as usize] as usize]
        }
    }
    #[inline]
    fn inv(&self, a: u16) -> u16 {
        self.exp[(self.n - self.log[a as usize] as usize) % self.n]
    }
}

/// The field arithmetic the decoder runs on: [`Field`] for any m, [`Gf8`] for GF(2^8) with
/// its table reads bounded by their index types (no bounds checks in the hot loops).
trait Gf {
    fn m(&self) -> u8;
    /// 2^m − 1.
    fn n(&self) -> usize;
    /// α^e for e < 2n.
    fn exp(&self, e: usize) -> u16;
    /// log_α a for a non-zero element a: < n.
    fn log(&self, a: u16) -> usize;
    #[inline]
    fn mul(&self, a: u16, b: u16) -> u16 {
        if a == 0 || b == 0 {
            0
        } else {
            self.exp(self.log(a) + self.log(b))
        }
    }
}

impl Gf for Field {
    #[inline]
    fn m(&self) -> u8 {
        self.m
    }
    #[inline]
    fn n(&self) -> usize {
        self.n
    }
    #[inline]
    fn exp(&self, e: usize) -> u16 {
        self.exp[e]
    }
    #[inline]
    fn log(&self, a: u16) -> usize {
        self.log[a as usize] as usize
    }
}

/// GF(2^8) (the pcm code's field): elements are below 256 and exponents below 510, so the
/// byte cast and the 9-bit mask change no index the decoder makes; they only let the compiler
/// drop the bounds checks.
struct Gf8;

impl Gf for Gf8 {
    #[inline]
    fn m(&self) -> u8 {
        8
    }
    #[inline]
    fn n(&self) -> usize {
        255
    }
    #[inline]
    fn exp(&self, e: usize) -> u16 {
        EXP8[e & 511]
    }
    #[inline]
    fn log(&self, a: u16) -> usize {
        LOG8[a as u8 as usize] as usize
    }
}

/// GF(2^9) and GF(2^10) (the one-codeword rows' fields) the same way: elements below 2^m and
/// exponents below 2n, so the masks change no index and only drop the bounds checks.
struct Gf9;

impl Gf for Gf9 {
    #[inline]
    fn m(&self) -> u8 {
        9
    }
    #[inline]
    fn n(&self) -> usize {
        511
    }
    #[inline]
    fn exp(&self, e: usize) -> u16 {
        EXP9[e & 1023]
    }
    #[inline]
    fn log(&self, a: u16) -> usize {
        LOG9[a as usize & 511] as usize
    }
}

#[cfg(any(test, feature = "gf10"))]
struct Gf10;

#[cfg(any(test, feature = "gf10"))]
impl Gf for Gf10 {
    #[inline]
    fn m(&self) -> u8 {
        10
    }
    #[inline]
    fn n(&self) -> usize {
        1023
    }
    #[inline]
    fn exp(&self, e: usize) -> u16 {
        EXP10[e & 2047]
    }
    #[inline]
    fn log(&self, a: u16) -> usize {
        LOG10[a as usize & 1023] as usize
    }
}

/// GF(2^m) multiply by shift-and-add (compile time).
const fn gf_mul_const(a: u16, b: u16, m: u8) -> u16 {
    let (mut a, mut b, mut p) = (a, b, 0u16);
    while b != 0 {
        if b & 1 == 1 {
            p ^= a;
        }
        b >>= 1;
        a <<= 1;
        if a & (1 << m) != 0 {
            a ^= prim(m);
        }
    }
    p
}

/// One code's lookup tables (4 KB + 512 B a syndrome: `T` rows, at least the code's t; a
/// code known at compile time takes `T` = its t, one built at run time for any t
/// [`WIDE_T_MAX`]), built by [`WideBch::tables`] at compile time (`static T: WideTables<3> =
/// CODE.tables();`) or at run time, and handed to the code with [`WideBch::with_tables`].
/// Without them the code runs bit-serially (same results, ~5-8× the time for the remainder and
/// the syndromes).
pub struct WideTables<const T: usize> {
    /// `rem[b]`: the remainder register after shifting the byte `b` through it from empty,
    /// shifted up to the top of the `u128` (bit r − 1 at bit 127): the remainder pass goes a
    /// byte at a time, and a code with r ≤ 64 reads only the entry's high word.
    rem: [u128; 256],
    /// `syn[i][b]` = b(α^(2i+1)), b's bit c the coefficient of x^c: an odd syndrome is a Horner
    /// pass over the remainder's bytes, one table read and one multiply a byte.
    syn: [[u16; 256]; T],
}

impl<const T: usize> core::fmt::Debug for WideTables<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("WideTables")
    }
}

/// A code's view of its [`WideTables`].
#[derive(Clone, Copy, Debug)]
struct TableRefs {
    rem: &'static [u128; 256],
    syn: &'static [[u16; 256]],
}

/// A binary BCH code over GF(2^m), m 7..=10, designed distance 2t + 1, shortened to `k` data
/// bits; `r = m·t` parity bits.
#[derive(Clone, Copy, Debug)]
pub struct WideBch {
    m: u8,
    t: u8,
    k: u16,
    r: u16,
    /// g(x) less its leading x^r: bit i = coefficient of x^i.
    gen: u128,
    tables: Option<TableRefs>,
}

impl WideBch {
    /// The code, or `None` when m is not 7..=10, t is 0 or over [`WIDE_T_MAX`], the generator
    /// does not have exactly m·t parity bits (minimal polynomials that coincide or are shorter
    /// than m), m·t is over [`WIDE_R_MAX`], or k + m·t is longer than 2^m − 1.
    pub const fn new(m: u8, t: u8, k: u16) -> Option<WideBch> {
        if m < 7 || m > 10 || t == 0 || t as usize > WIDE_T_MAX {
            return None;
        }
        // from the table built at compile time, as `Bch::new` (2026-10-14): building it here
        // (the field, then the product over the cyclotomic cosets) made every one-codeword
        // `BlockPlan::new` cost ~1.7 us on the host, and the pack builds plans at every beacon
        // on the audio task: the Pico 2 pack's beacon handling went from ~25 to ~280 us and gave
        // ~10 late block starts a second (2026-10-17)
        let Some((gen, r)) = WIDE_GENERATORS[(m as usize - 7) * WIDE_T_MAX + (t as usize - 1)] else {
            return None;
        };
        if r as usize > WIDE_R_MAX || k as u32 + r as u32 > (1u32 << m) - 1 {
            return None;
        }
        Some(WideBch {
            m,
            t,
            k,
            r,
            gen,
            tables: None,
        })
    }

    /// The same code with lookup tables ([`Self::tables`], which must be this code's: built
    /// from a code of the same m and t, with at least t rows).
    pub const fn with_tables<const T: usize>(mut self, tables: &'static WideTables<T>) -> WideBch {
        assert!(T >= self.t as usize, "WideTables with fewer rows than the code's t");
        self.tables = Some(TableRefs {
            rem: &tables.rem,
            syn: &tables.syn,
        });
        self
    }

    /// This code's tables, with `T` syndrome rows (at least its t; the rows past it zero).
    pub const fn tables<const T: usize>(&self) -> WideTables<T> {
        assert!(T >= self.t as usize, "WideTables with fewer rows than the code's t");
        let r = self.r as u32;
        let mask = Self::mask(r);
        let mut rem = [0u128; 256];
        let mut b = 0usize;
        while r >= 8 && b < 256 {
            let mut x = (b as u128) << (r - 8);
            let mut s = 0;
            while s < 8 {
                let top = (x >> (r - 1)) & 1 == 1;
                x = (x << 1) & mask;
                if top {
                    x ^= self.gen;
                }
                s += 1;
            }
            rem[b] = x << (128 - r);
            b += 1;
        }
        let mut syn = [[0u16; 256]; T];
        let mut i = 0usize;
        while i < self.t as usize {
            let j = 2 * i as u32 + 1;
            // α^(j·c) for c < 8
            let mut pw = [0u16; 8];
            let mut a = 1u16;
            let mut aj = 1u16;
            let mut e = 0;
            while e < j {
                aj = gf_mul_const(aj, 2, self.m);
                e += 1;
            }
            let mut c = 0;
            while c < 8 {
                pw[c] = a;
                a = gf_mul_const(a, aj, self.m);
                c += 1;
            }
            let mut v = 0usize;
            while v < 256 {
                let mut s = 0u16;
                let mut c = 0;
                while c < 8 {
                    if (v >> c) & 1 == 1 {
                        s ^= pw[c];
                    }
                    c += 1;
                }
                syn[i][v] = s;
                v += 1;
            }
            i += 1;
        }
        WideTables { rem, syn }
    }

    const fn mask(r: u32) -> u128 {
        if r >= 128 {
            u128::MAX
        } else {
            (1u128 << r) - 1
        }
    }

    /// g(x) = lcm of the minimal polynomials of α, α^3, …, α^(2t−1), built as the product of
    /// (x + α^j) over their cyclotomic cosets.  Returns (g less x^r, r).
    const fn generator(m: u8, t: u8) -> Option<(u128, u16)> {
        let n = (1usize << m) - 1;
        let mut exp = [0u16; 1024];
        let mut x = 1u16;
        let mut i = 0;
        while i < n {
            exp[i] = x;
            x <<= 1;
            if x & (1 << m) != 0 {
                x ^= prim(m);
            }
            i += 1;
        }
        let mut g = [0u16; WIDE_R_MAX + 2];
        g[0] = 1;
        let mut deg = 0usize;
        let mut used = [false; 1024];
        let mut odd = 1usize;
        while odd < 2 * t as usize {
            let mut j = odd;
            let mut first = true;
            while first || j != odd {
                first = false;
                if !used[j] {
                    used[j] = true;
                    if deg + 1 > WIDE_R_MAX {
                        return None;
                    }
                    let root = exp[j];
                    let mut d = deg + 1;
                    while d > 0 {
                        g[d] = g[d - 1] ^ gf_mul_const(g[d], root, m);
                        d -= 1;
                    }
                    g[0] = gf_mul_const(g[0], root, m);
                    deg += 1;
                }
                j = (j * 2) % n;
            }
            odd += 2;
        }
        if deg != m as usize * t as usize {
            return None;
        }
        let mut gen = 0u128;
        let mut i = 0;
        while i < deg {
            if g[i] > 1 {
                return None;
            }
            if g[i] == 1 {
                gen |= 1u128 << i;
            }
            i += 1;
        }
        if g[deg] != 1 {
            return None;
        }
        Some((gen, deg as u16))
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
    pub const fn field_bits(&self) -> u8 {
        self.m
    }

    /// (x^r · the `len` bits at `start`) mod g(x): the CRC-style register after shifting them
    /// in, MSB-first.  A byte at a time through the table once aligned, when there is one.  The
    /// register is kept shifted up to the top of its integer (bit r − 1 at the top bit), so
    /// its top byte is a fixed shift; a code with at most 64 parity bits (the pcm code's 48)
    /// keeps it in a `u64`, two words on a 32-bit core, not four (2026-10-15: ~1/3 of the
    /// right-aligned `u128` register's time on the M7 model).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
    fn shift_in(&self, bytes: &[u8], start: usize, len: usize) -> u128 {
        if self.r <= 64 {
            return self.shift_in64(bytes, start, len) as u128;
        }
        let up = 128 - self.r as u32;
        let gen = self.gen << up;
        let mut reg = 0u128;
        let mut i = 0usize;
        let bit = |reg: u128, d: bool| -> u128 {
            let top = (reg >> 127) as u8 ^ d as u8;
            if top == 1 {
                (reg << 1) ^ gen
            } else {
                reg << 1
            }
        };
        if let (Some(t), true) = (self.tables, self.r >= 8) {
            let t = &t.rem;
            while i < len && (start + i) & 7 != 0 {
                reg = bit(reg, get_bit(bytes, start + i));
                i += 1;
            }
            // the whole bytes as a slice (no index check a byte); the register as two words
            let whole = &bytes[(start + i) >> 3..(start + len) >> 3];
            let (mut hi, mut lo) = ((reg >> 64) as u64, reg as u64);
            for &b in whole {
                let e = t[((hi >> 56) as u8 ^ b) as usize];
                hi = ((hi << 8) | (lo >> 56)) ^ (e >> 64) as u64;
                lo = (lo << 8) ^ e as u64;
            }
            reg = ((hi as u128) << 64) | lo as u128;
            i += whole.len() * 8;
        }
        while i < len {
            reg = bit(reg, get_bit(bytes, start + i));
            i += 1;
        }
        reg >> up
    }

    /// [`Self::shift_in`] for r ≤ 64.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
    fn shift_in64(&self, bytes: &[u8], start: usize, len: usize) -> u64 {
        let up = 64 - self.r as u32;
        let gen = (self.gen as u64) << up;
        let mut reg = 0u64;
        let mut i = 0usize;
        let bit = |reg: u64, d: bool| -> u64 {
            let top = (reg >> 63) as u8 ^ d as u8;
            if top == 1 {
                (reg << 1) ^ gen
            } else {
                reg << 1
            }
        };
        if let (Some(t), true) = (self.tables, self.r >= 8) {
            let t = &t.rem;
            while i < len && (start + i) & 7 != 0 {
                reg = bit(reg, get_bit(bytes, start + i));
                i += 1;
            }
            // the whole bytes as a slice (no index check a byte)
            let whole = &bytes[(start + i) >> 3..(start + len) >> 3];
            for &b in whole {
                // the entry's high word is the register's 64 bits (r ≤ 64: its low word is zero)
                reg = (reg << 8) ^ (t[((reg >> 56) as u8 ^ b) as usize] >> 64) as u64;
            }
            i += whole.len() * 8;
        }
        while i < len {
            reg = bit(reg, get_bit(bytes, start + i));
            i += 1;
        }
        reg >> up
    }

    /// Systematic encode: the `k` data bits at `[start, start + k)` are read and the `r`
    /// parity bits written at `[start + k, start + k + r)`.
    pub fn encode(&self, bytes: &mut [u8], start: usize) {
        let k = self.k as usize;
        let r = self.r as usize;
        let rem = self.shift_in(bytes, start, k);
        for i in 0..r {
            set_bit(bytes, start + k + i, (rem >> (r - 1 - i)) & 1 == 1);
        }
    }

    /// Whether the word at `start` is a codeword (no error the code can see).
    pub fn is_codeword(&self, bytes: &[u8], start: usize) -> bool {
        self.shift_in(bytes, start, self.codeword_bits()) == 0
    }

    /// The odd syndromes S_1, S_3, … from the register R = c·x^r mod g:
    /// S_j = c(α^j) = R(α^j) · α^(−j·r), since g(α^j) = 0.  Returns all 2t (S_2i = S_i²).
    /// The exponents 8j and j·r are stepped mod 2^m − 1 from one odd j to the next, not divided.
    #[inline(never)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
    fn syndromes<F: Gf>(&self, f: &F, rem: u128) -> [u16; 2 * WIDE_T_MAX] {
        let t = self.t as usize;
        let r = self.r as usize;
        let nf = f.n();
        let mut syn = [0u16; 2 * WIDE_T_MAX];
        // 8j and j·r mod n for j = 1, and their increments for j → j + 2
        let (mut step, step2) = (8 % nf, 16 % nf);
        let (mut jr, jr2) = (r % nf, (2 * r) % nf);
        // the remainder's bytes once (a variable u128 shift is a long sequence on a 32-bit core)
        let bytes = rem.to_le_bytes();
        let nbytes = r.div_ceil(8);
        let mut i = 0usize;
        while i < t {
            let j = 2 * i + 1;
            let s = match self.tables {
                // Horner over the remainder's bytes, top first: S = S·α^(8j) + byte(α^j)
                Some(tb) => {
                    let row = &tb.syn[i];
                    let mut s = 0u16;
                    let mut c = nbytes;
                    while c > 0 {
                        c -= 1;
                        if s != 0 {
                            s = f.exp(f.log(s) + step);
                        }
                        s ^= row[bytes[c] as usize];
                    }
                    s
                }
                // R(α^j) = Σ_c R_c α^(j·c), with j·c kept mod n incrementally
                None => {
                    let mut s = 0u16;
                    let mut e = 0usize;
                    let mut bits = rem;
                    while bits != 0 {
                        if bits & 1 == 1 {
                            s ^= f.exp(e);
                        }
                        bits >>= 1;
                        e += j;
                        if e >= nf {
                            e -= nf;
                        }
                    }
                    s
                }
            };
            // times α^(−j·r)
            let back = if jr == 0 { 0 } else { nf - jr };
            syn[j - 1] = if s == 0 { 0 } else { f.exp(f.log(s) + back) };
            step += step2;
            if step >= nf {
                step -= nf;
            }
            jr += jr2;
            if jr >= nf {
                jr -= nf;
            }
            i += 1;
        }
        let mut i = 1usize;
        while i <= t {
            let s = syn[i - 1];
            syn[2 * i - 1] = f.mul(s, s);
            i += 1;
        }
        syn
    }

    /// Berlekamp–Massey over all 2t syndromes: (Λ, its degree l), or `None` once l passes t.
    /// The step on an even syndrome S_2i (nn odd) has a zero discrepancy whenever S_2i = S_i²
    /// (a binary code's syndromes, as [`Self::syndromes`] makes them, from any word), so it
    /// is taken without computing it: the same Λ as the full run (`tests::bm_skips_nothing`).
    #[inline(never)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
    fn berlekamp_massey<F: Gf>(
        &self,
        f: &F,
        syn: &[u16; 2 * WIDE_T_MAX],
    ) -> Option<([u16; WIDE_T_MAX + 2], usize)> {
        let t = self.t as usize;
        let mut lambda = [0u16; WIDE_T_MAX + 2];
        let mut b = [0u16; WIDE_T_MAX + 2];
        lambda[0] = 1;
        b[0] = 1;
        let (mut l, mut mm, mut bb) = (0usize, 1usize, 1u16);
        let mut nn = 0usize;
        while nn < 2 * t {
            if nn & 1 == 1 {
                mm += 1;
                nn += 1;
                continue;
            }
            let mut d = syn[nn];
            let top = if l < nn { l } else { nn };
            let mut i = 1usize;
            while i <= top {
                d ^= f.mul(lambda[i], syn[nn - i]);
                i += 1;
            }
            if d == 0 {
                mm += 1;
                nn += 1;
                continue;
            }
            // next = Λ + (d / bb)·x^mm·B, the product through the logs once
            let coef = f.log(d) + f.n() - f.log(bb);
            let mut next = lambda;
            let mut i = 0usize;
            while i + mm <= t + 1 {
                let bi = b[i];
                if bi != 0 {
                    let e = coef + f.log(bi);
                    // coef < 2n, the log < n: at most two n to take off
                    let e = if e >= 2 * f.n() {
                        e - 2 * f.n()
                    } else if e >= f.n() {
                        e - f.n()
                    } else {
                        e
                    };
                    next[i + mm] ^= f.exp(e);
                }
                i += 1;
            }
            if 2 * l <= nn {
                l = nn + 1 - l;
                if l > t {
                    return None;
                }
                b = lambda;
                bb = d;
                mm = 1;
            } else {
                mm += 1;
            }
            lambda = next;
            nn += 1;
        }
        Some((lambda, l))
    }

    /// Decode in place: fixes up to `t` bit errors in the codeword at `[start, start + n)` and
    /// returns how many, or `None` when the word is not within `t` of a codeword of the
    /// shortened code (the bits are then as they came).
    ///
    /// Remainder; if not zero, the syndromes, Berlekamp–Massey, then the error positions
    /// (`locate`: the locator's roots by a Chien search that divides each root out as it finds
    /// it, and the last one or two in closed form); then the check that the positions found
    /// give the received syndromes, so the corrected word is a codeword, before any bit flips.
    /// The decisions and corrected words are those of the plain decoder this replaced (a Chien
    /// search of the whole locator, flip, a second remainder pass, undo on a non-zero one),
    /// which `tests` keeps as the reference and compares against.
    // in RAM with ram-code, as `Bch`'s decoder (with the error path and the m 8 tables): the
    // one-codeword Pico 2 pack checks every block with it on core 1, which shares the XIP cache
    // with core 0
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
    pub fn decode(&self, bytes: &mut [u8], start: usize) -> Option<usize> {
        let n = self.codeword_bits();
        let rem = self.shift_in(bytes, start, n);
        if rem == 0 {
            return Some(0);
        }
        match self.m {
            8 => self.correct(&Gf8, bytes, start, rem),
            9 => self.correct(&Gf9, bytes, start, rem),
            #[cfg(any(test, feature = "gf10"))]
            10 => self.correct(&Gf10, bytes, start, rem),
            _ => self.correct(&field(self.m), bytes, start, rem),
        }
    }

    /// [`Self::decode`] from a non-zero remainder.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
    fn correct<F: Gf>(&self, f: &F, bytes: &mut [u8], start: usize, rem: u128) -> Option<usize> {
        let n = self.codeword_bits();
        let syn = self.syndromes(f, rem);
        let (lambda, l) = self.berlekamp_massey(f, &syn)?;
        if l == 0 || lambda[l] == 0 {
            return None;
        }
        // error exponents: bit n − 1 − x is the coefficient of x^x
        let mut errs = [0usize; WIDE_T_MAX];
        let nerr = locate(f, &lambda, l, n, &mut errs)?;
        if !errors_give_syndromes(f, &syn, self.t as usize, &errs[..nerr]) {
            return None;
        }
        for &x in &errs[..nerr] {
            flip_bit(bytes, start + n - 1 - x);
        }
        Some(nerr)
    }
}

/// Whether bit errors at the exponents `errs` give the received odd syndromes S_j (j = 1, 3, …,
/// 2t − 1): Σ_k α^(j·x_k) = S_j.  Then the corrected word has S_j = 0 for every odd j < 2t,
/// so every minimal polynomial of g divides it: it is a codeword, exactly when the remainder
/// pass over it would give zero (what the decoder checked before, at a whole pass's cost).
#[inline(never)]
fn errors_give_syndromes<F: Gf>(
    f: &F,
    syn: &[u16; 2 * WIDE_T_MAX],
    t: usize,
    errs: &[usize],
) -> bool {
    let nf = f.n();
    let mut e = [0usize; WIDE_T_MAX];
    let mut e2 = [0usize; WIDE_T_MAX];
    let k = errs.len();
    let mut i = 0;
    while i < k {
        e[i] = errs[i] % nf;
        e2[i] = (2 * errs[i]) % nf;
        i += 1;
    }
    let mut s = 0;
    while s < t {
        let mut v = 0u16;
        let mut i = 0;
        while i < k {
            v ^= f.exp(e[i]);
            e[i] += e2[i];
            if e[i] >= nf {
                e[i] -= nf;
            }
            i += 1;
        }
        if v != syn[2 * s] {
            return false;
        }
        s += 1;
    }
    true
}

/// x · α^(−i) in GF(2^8) for i = 1..=[`WIDE_T_MAX`] (row i − 1): the m 8 Chien search steps
/// each locator term with one byte lookup.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
static STEP8: [[u8; 256]; WIDE_T_MAX] = {
    let mut s = [[0u8; 256]; WIDE_T_MAX];
    let mut i = 0;
    while i < WIDE_T_MAX {
        // α^(−(i+1)) = α^(255 − (i + 1))
        let mut a = 1u16;
        let mut e = 0;
        while e < 255 - (i + 1) {
            a = gf_mul_const(a, 2, 8);
            e += 1;
        }
        let mut x = 0usize;
        while x < 256 {
            s[i][x] = gf_mul_const(x as u16, a, 8) as u8;
            x += 1;
        }
        i += 1;
    }
    s
};

/// Degrees the GF(2^9) / GF(2^10) step tables cover: the one-codeword rows' codes go to t 7.
#[cfg(not(feature = "ram-code"))]
const STEP_DEGREES: usize = 7;

/// x · α^(−i) in GF(2^m) for i = 1..=[`STEP_DEGREES`] (row i − 1), m 9 and 10: the Chien search
/// steps each locator term with one table read, as [`STEP8`] for m 8 (`scan_step`).  Not with
/// ram-code (the Pico 2's RAM is short; its decoder takes `scan_fixed`); the m 10 tables, `Gf10`
/// and `QUAD10` only with `gf10` (the ~2 Mb/s rows' field: `osrf-audio`'s `air-2m` turns it on,
/// no board builds it, and they would take 16 KB of a board's .rodata and the m 10 decoder's
/// code its ITCM).  Without it an m 10 code decodes through `Field` and `scan_fixed`: the same
/// results.
#[cfg(not(feature = "ram-code"))]
const fn build_step<const L: usize>(m: u8) -> [[u16; L]; STEP_DEGREES] {
    let n = L - 1;
    let mut s = [[0u16; L]; STEP_DEGREES];
    let mut i = 0;
    while i < STEP_DEGREES {
        // α^(−(i+1)) = α^(n − (i + 1))
        let mut a = 1u16;
        let mut e = 0;
        while e < n - (i + 1) {
            a = gf_mul_const(a, 2, m);
            e += 1;
        }
        let mut x = 0usize;
        while x < L {
            s[i][x] = gf_mul_const(x as u16, a, m);
            x += 1;
        }
        i += 1;
    }
    s
}
#[cfg(not(feature = "ram-code"))]
static STEP9: [[u16; 512]; STEP_DEGREES] = build_step::<512>(9);
#[cfg(all(not(feature = "ram-code"), any(test, feature = "gf10")))]
static STEP10: [[u16; 1024]; STEP_DEGREES] = build_step::<1024>(10);

/// The error exponents (x: the error is in bit n − 1 − x) from the locator Λ of degree `l`,
/// Λ(0) = 1: the x < n with Λ(α^(−x)) = 0, in `errs`; `None` unless Λ has `l` distinct roots
/// there (the decoder then refuses).
///
/// `w` holds the locator still to search with its variable scaled to the next position j:
/// w_i is the coefficient of y^i of Λ'(α^(−j)·y), so position j is a root when Σ w_i = 0 and
/// the step to j + 1 multiplies w_i by α^(−i).  A root found is divided out ((1 + y), no
/// multiplies), so the search runs on a locator one degree lower from there; at degree two or
/// one (m 7 and 8: the shipping code's half-trace table, `crate::GF`) the rest comes in closed
/// form.  Λ's roots after the found ones are the quotient's, so this finds the same positions
/// a full Chien search would; a repeated root is found once and leaves too few.
#[inline(never)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
fn locate<F: Gf>(
    f: &F,
    lambda: &[u16; WIDE_T_MAX + 2],
    l: usize,
    n: usize,
    errs: &mut [usize; WIDE_T_MAX],
) -> Option<usize> {
    let mut w = [0u16; WIDE_T_MAX + 1];
    w[..=l].copy_from_slice(&lambda[..=l]);
    let quad: Option<&[u16]> = match f.m() {
        7 => Some(&crate::GF[0].quad),
        8 => Some(&crate::GF[1].quad),
        #[cfg(not(feature = "ram-code"))]
        9 => Some(&QUAD9),
        #[cfg(all(not(feature = "ram-code"), any(test, feature = "gf10")))]
        10 => Some(&QUAD10),
        _ => None,
    };
    let mut d = l;
    let mut j = 0usize;
    let mut nfix = 0usize;
    loop {
        // roots of 1 + w1·y (+ w2·y²) at y = α^(−δ), δ = log Z for Z the roots of z (² + w1·z) + w2:
        // positions j + δ, each must be < n
        if d == 1 {
            let x = j + f.log(w[1]);
            if x >= n {
                return None;
            }
            errs[nfix] = x;
            return Some(nfix + 1);
        }
        if d == 2 {
            if let Some(q) = quad {
                if w[1] == 0 {
                    return None; // a double root: one position
                }
                let l1 = f.log(w[1]);
                let l2 = f.log(w[2]);
                // z = w1·y: y² + y = w2 / w1²
                let c = f.exp((l2 + 2 * (f.n() - l1)) % f.n());
                let y = q[c as usize];
                if y == crate::NO_ROOT || y == 0 {
                    return None;
                }
                let z1 = f.exp(f.log(y) + l1);
                let z2 = z1 ^ w[1];
                let x1 = j + f.log(z1);
                let x2 = j + f.log(z2);
                if x1 >= n || x2 >= n {
                    return None;
                }
                errs[nfix] = x1;
                errs[nfix + 1] = x2;
                return Some(nfix + 2);
            }
        }
        // fewer positions left than roots to find
        if n - j < d {
            return None;
        }
        j = if f.m() == 8 {
            match d {
                3 => scan8::<3>(&mut w, j, n),
                4 => scan8::<4>(&mut w, j, n),
                5 => scan8::<5>(&mut w, j, n),
                6 => scan8::<6>(&mut w, j, n),
                7 => scan8::<7>(&mut w, j, n),
                8 => scan8::<8>(&mut w, j, n),
                9 => scan8::<9>(&mut w, j, n),
                10 => scan8::<10>(&mut w, j, n),
                11 => scan8::<11>(&mut w, j, n),
                _ => scan8::<12>(&mut w, j, n),
            }
        } else if f.m() == 9 || f.m() == 10 {
            let (exp, log, nf): (&'static [u16], &'static [u16], u16) = if f.m() == 9 { (&EXP9, &LOG9, 511) } else { (&EXP10, &LOG10, 1023) };
            // the terms stepped by table, the degree unrolled, where the code and the tables
            // are in flash or TCM anyway; with ram-code (the Pico 2, whose RAM is short) one
            // loop in the log domain
            #[cfg(feature = "ram-code")]
            {
                scan_fixed(exp, log, nf, &mut w, d, j, n)
            }
            #[cfg(not(feature = "ram-code"))]
            {
                match (f.m(), d) {
                    (9, 2) => scan_step::<2, 512>(&STEP9, &mut w, j, n),
                    (9, 3) => scan_step::<3, 512>(&STEP9, &mut w, j, n),
                    (9, 4) => scan_step::<4, 512>(&STEP9, &mut w, j, n),
                    (9, 5) => scan_step::<5, 512>(&STEP9, &mut w, j, n),
                    (9, 6) => scan_step::<6, 512>(&STEP9, &mut w, j, n),
                    (9, 7) => scan_step::<7, 512>(&STEP9, &mut w, j, n),
                    #[cfg(any(test, feature = "gf10"))]
                    (10, 2) => scan_step::<2, 1024>(&STEP10, &mut w, j, n),
                    #[cfg(any(test, feature = "gf10"))]
                    (10, 3) => scan_step::<3, 1024>(&STEP10, &mut w, j, n),
                    #[cfg(any(test, feature = "gf10"))]
                    (10, 4) => scan_step::<4, 1024>(&STEP10, &mut w, j, n),
                    #[cfg(any(test, feature = "gf10"))]
                    (10, 5) => scan_step::<5, 1024>(&STEP10, &mut w, j, n),
                    #[cfg(any(test, feature = "gf10"))]
                    (10, 6) => scan_step::<6, 1024>(&STEP10, &mut w, j, n),
                    #[cfg(any(test, feature = "gf10"))]
                    (10, 7) => scan_step::<7, 1024>(&STEP10, &mut w, j, n),
                    _ => scan_fixed(exp, log, nf, &mut w, d, j, n),
                }
            }
        } else {
            scan(f, &mut w, d, j, n)
        };
        if j >= n {
            return None;
        }
        errs[nfix] = j;
        nfix += 1;
        // Λ'(y) = (1 + y)·Q(y): q_(d−1) = w_d, q_(i−1) = w_i + q_i (q_0 = w_0 = 1)
        let mut q = w[d];
        w[d] = 0;
        let mut i = d - 1;
        while i >= 1 {
            let wi = w[i];
            w[i] = q;
            q ^= wi;
            i -= 1;
        }
        d -= 1;
        if d == 0 {
            return Some(nfix);
        }
        // on to j + 1
        let mut i = 1;
        while i <= d {
            if w[i] != 0 {
                let e = f.log(w[i]) + f.n() - i;
                w[i] = f.exp(e);
            }
            i += 1;
        }
        j += 1;
    }
}

/// From position `j`, the first position < n where 1 + Σ w_i (i = 1..=D) is zero, or n; `w`
/// left scaled to it.  GF(2^8): coefficients in bytes, a step one table read each.
#[inline(never)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
fn scan8<const D: usize>(w: &mut [u16; WIDE_T_MAX + 1], mut j: usize, n: usize) -> usize {
    let mut c = [0u8; D];
    let mut i = 0;
    while i < D {
        c[i] = w[i + 1] as u8;
        i += 1;
    }
    while j < n {
        let mut v = 1u8;
        let mut i = 0;
        while i < D {
            v ^= c[i];
            i += 1;
        }
        if v == 0 {
            break;
        }
        let mut i = 0;
        while i < D {
            c[i] = STEP8[i][c[i] as usize];
            i += 1;
        }
        j += 1;
    }
    let mut i = 0;
    while i < D {
        w[i + 1] = c[i] as u16;
        i += 1;
    }
    j
}

/// [`scan`] in GF(2^9) or GF(2^10): each term a `u16` log stepped down by its index mod
/// n = 2^m − 1 and one table read a position, with no branch for a zero term.  `exp` is `EXP9` /
/// `EXP10` (a power-of-two length with zeros in its last two entries), `log` `LOG9` / `LOG10`;
/// a zero term parks at the last entry, where `exp` reads 0, with a step of 0.  The same
/// positions and the same `w` left as [`scan`].  One function for both fields and every degree,
/// so the RAM it takes with ram-code stays small (the Pico 2 pack's core-0 stack floor).
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
fn scan_fixed(exp: &[u16], log: &[u16], nf: u16, w: &mut [u16; WIDE_T_MAX + 1], d: usize, mut j: usize, n: usize) -> usize {
    let em = exp.len() - 1; // 1023 or 2047: the park, and the index mask
    let lm = log.len() - 1;
    let park = em as u16;
    let d = d.min(WIDE_T_MAX);
    let mut tl = [park; WIDE_T_MAX];
    let mut st = [0u16; WIDE_T_MAX];
    let mut i = 0;
    while i < d {
        if w[i + 1] != 0 {
            tl[i] = log[w[i + 1] as usize & lm];
            st[i] = (i + 1) as u16;
        }
        i += 1;
    }
    let (tl, st) = (&mut tl[..d], &st[..d]);
    while j < n {
        let mut v = 1u16;
        for &e in tl.iter() {
            v ^= exp[e as usize & em];
        }
        if v == 0 {
            break;
        }
        for (e, &s) in tl.iter_mut().zip(st) {
            let x = e.wrapping_sub(s);
            // below zero: back up by n (a zero term never steps)
            *e = if x > park { x.wrapping_add(nf) } else { x };
        }
        j += 1;
    }
    for (i, &e) in tl.iter().enumerate() {
        w[i + 1] = exp[e as usize & em];
    }
    j
}

/// [`scan8`] in GF(2^9) or GF(2^10): the terms kept as field elements, each stepped by one
/// read of `step` ([`STEP9`] / [`STEP10`]: x · α^(−i), row i − 1), a zero term staying zero,
/// the degree `D` a constant (the loops unrolled).  `L` = 2^m masks the index (every term is
/// below 2^m: the mask changes nothing and lets the compiler drop the bounds check).  The same
/// positions and the same `w` left as [`scan`] and [`scan_fixed`].  Not placed in RAM: only
/// builds without ram-code call it.
#[cfg(not(feature = "ram-code"))]
#[inline(never)]
fn scan_step<const D: usize, const L: usize>(step: &[[u16; L]; STEP_DEGREES], w: &mut [u16; WIDE_T_MAX + 1], mut j: usize, n: usize) -> usize {
    let mut c = [0u16; D];
    let mut i = 0;
    while i < D {
        c[i] = w[i + 1];
        i += 1;
    }
    while j < n {
        let mut v = 1u16;
        let mut i = 0;
        while i < D {
            v ^= c[i];
            i += 1;
        }
        if v == 0 {
            break;
        }
        let mut i = 0;
        while i < D {
            c[i] = step[i][c[i] as usize & (L - 1)];
            i += 1;
        }
        j += 1;
    }
    let mut i = 0;
    while i < D {
        w[i + 1] = c[i];
        i += 1;
    }
    j
}

/// [`scan8`] for any field: the terms kept as logs (`usize::MAX` for a zero one).
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_fec_hot")]
fn scan<F: Gf>(f: &F, w: &mut [u16; WIDE_T_MAX + 1], d: usize, mut j: usize, n: usize) -> usize {
    let mut tl = [usize::MAX; WIDE_T_MAX + 1];
    let mut i = 1;
    while i <= d {
        if w[i] != 0 {
            tl[i] = f.log(w[i]);
        }
        i += 1;
    }
    while j < n {
        let mut v = 1u16;
        let mut i = 1;
        while i <= d {
            if tl[i] != usize::MAX {
                v ^= f.exp(tl[i]);
            }
            i += 1;
        }
        if v == 0 {
            break;
        }
        let mut i = 1;
        while i <= d {
            let e = tl[i];
            if e != usize::MAX {
                tl[i] = if e >= i { e - i } else { e + f.n() - i };
            }
            i += 1;
        }
        j += 1;
    }
    let mut i = 1;
    while i <= d {
        w[i] = if tl[i] == usize::MAX { 0 } else { f.exp(tl[i]) };
        i += 1;
    }
    j
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::Bch;

    /// The compile-time generators are the ones built at run time, for every (m, t).
    #[test]
    fn generator_table_matches_the_build() {
        for m in 7u8..=10 {
            for t in 1u8..=WIDE_T_MAX as u8 {
                let built = std::hint::black_box(WideBch::generator)(m, t);
                assert_eq!(WIDE_GENERATORS[(m as usize - 7) * WIDE_T_MAX + (t as usize - 1)], built, "m {m} t {t}");
                if let Some(c) = WideBch::new(m, t, 1) {
                    assert_eq!((c.gen, c.r), built.unwrap(), "m {m} t {t}");
                }
            }
        }
    }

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

    fn fill(rng: &mut Lcg, buf: &mut [u8], start: usize, k: usize) {
        for i in 0..k {
            set_bit(buf, start + i, rng.next() & 1 == 1);
        }
    }

    /// The decoder as it was before the 2026-10-15 speed-up (bch-fast), kept verbatim as the
    /// reference: the new one must make the same decisions and the same corrected words.
    mod reference {
        use super::super::*;

        /// (x^r · the `len` bits at `start`) mod g(x): the CRC-style register after shifting them
        /// in, MSB-first.  A byte at a time through the table once aligned, when there is one.
        fn shift_in(code: &WideBch, rem: u128, bytes: &[u8], start: usize, len: usize) -> u128 {
            let r = code.r as u32;
            let mask = WideBch::mask(r);
            let mut rem = rem;
            let mut i = 0usize;
            let bit = |rem: u128, d: bool| -> u128 {
                let top = ((rem >> (r - 1)) & 1 == 1) ^ d;
                let rem = (rem << 1) & mask;
                if top {
                    rem ^ code.gen
                } else {
                    rem
                }
            };
            if let (Some(t), true) = (code.tables, r >= 8) {
                let t = &t.rem;
                while i < len && (start + i) & 7 != 0 {
                    rem = bit(rem, get_bit(bytes, start + i));
                    i += 1;
                }
                while i + 8 <= len {
                    let b = bytes[(start + i) >> 3];
                    let idx = ((rem >> (r - 8)) as u8 ^ b) as usize;
                    // (the table is stored shifted up since bch-fast: its old entry is t >> (128 − r))
                    rem = ((rem << 8) & mask) ^ (t[idx] >> (128 - r));
                    i += 8;
                }
            }
            while i < len {
                rem = bit(rem, get_bit(bytes, start + i));
                i += 1;
            }
            rem
        }

        /// The odd syndromes S_1, S_3, … from the register R = c·x^r mod g:
        /// S_j = c(α^j) = R(α^j) · α^(−j·r), since g(α^j) = 0.  Returns all 2t (S_2i = S_i²).
        fn syndromes(code: &WideBch, f: &Field, rem: u128) -> [u16; 2 * WIDE_T_MAX] {
            let t = code.t as usize;
            let r = code.r as usize;
            let mut syn = [0u16; 2 * WIDE_T_MAX];
            for i in 0..t {
                let j = 2 * i + 1;
                let s = match code.tables {
                    // Horner over the remainder's bytes, top first: S = S·α^(8j) + byte(α^j)
                    Some(tb) => {
                        let step = (8 * j) % f.n;
                        let mut s = 0u16;
                        let mut c = r.div_ceil(8);
                        while c > 0 {
                            c -= 1;
                            if s != 0 {
                                s = f.exp[f.log[s as usize] as usize + step];
                            }
                            s ^= tb.syn[i][((rem >> (8 * c)) & 0xFF) as usize];
                        }
                        s
                    }
                    // R(α^j) = Σ_c R_c α^(j·c), with j·c kept mod n incrementally
                    None => {
                        let mut s = 0u16;
                        let mut e = 0usize;
                        let mut bits = rem;
                        while bits != 0 {
                            if bits & 1 == 1 {
                                s ^= f.exp[e];
                            }
                            bits >>= 1;
                            e += j;
                            if e >= f.n {
                                e -= f.n;
                            }
                        }
                        s
                    }
                };
                // times α^(−j·r)
                let back = (f.n - (j * r) % f.n) % f.n;
                syn[j - 1] = if s == 0 {
                    0
                } else {
                    f.exp[f.log[s as usize] as usize + back]
                };
            }
            for i in 1..=t {
                let s = syn[i - 1];
                syn[2 * i - 1] = f.mul(s, s);
            }
            syn
        }

        /// Decode in place: fixes up to `t` bit errors in the codeword at `[start, start + n)` and
        /// returns how many, or `None` when the word is not within `t` of a codeword of the
        /// shortened code (the bits are then as they came).
        pub(super) fn decode(code: &WideBch, bytes: &mut [u8], start: usize) -> Option<usize> {
            let n = code.codeword_bits();
            let t = code.t as usize;
            let rem = shift_in(code, 0, bytes, start, n);
            if rem == 0 {
                return Some(0);
            }
            let f = field(code.m);
            debug_assert_eq!(f.m, code.m);
            let syn = syndromes(code, &f, rem);
            // Berlekamp–Massey
            let mut lambda = [0u16; WIDE_T_MAX + 2];
            let mut b = [0u16; WIDE_T_MAX + 2];
            lambda[0] = 1;
            b[0] = 1;
            let (mut l, mut mm, mut bb) = (0usize, 1usize, 1u16);
            for nn in 0..2 * t {
                let mut d = syn[nn];
                for i in 1..=l.min(nn) {
                    d ^= f.mul(lambda[i], syn[nn - i]);
                }
                if d == 0 {
                    mm += 1;
                    continue;
                }
                let coef = f.mul(d, f.inv(bb));
                let mut next = lambda;
                for i in 0..=t + 1 {
                    if i + mm <= t + 1 {
                        next[i + mm] ^= f.mul(coef, b[i]);
                    }
                }
                if 2 * l <= nn {
                    l = nn + 1 - l;
                    if l > t {
                        return None;
                    }
                    b = lambda;
                    bb = d;
                    mm = 1;
                } else {
                    mm += 1;
                }
                lambda = next;
            }
            if l == 0 || l > t || lambda[l] == 0 {
                return None;
            }
            let mut fixes = [0usize; WIDE_T_MAX];
            let mut nfix = 0usize;
            if l == 1 {
                // Λ = 1 + X·x: the one error's locator X = α^j is λ1
                let j = f.log[lambda[1] as usize] as usize;
                if j >= n {
                    return None;
                }
                fixes[0] = n - 1 - j;
                nfix = 1;
            } else {
                // Chien search over the shortened positions j < n: Λ(α^(−j)) = 0.  Term i is
                // λ_i·α^(−ij), kept as its log, which steps down by i a position.
                let mut tl = [usize::MAX; WIDE_T_MAX + 1];
                for i in 0..=l {
                    if lambda[i] != 0 {
                        tl[i] = f.log[lambda[i] as usize] as usize;
                    }
                }
                for j in 0..n {
                    let mut v = 0u16;
                    for i in 0..=l {
                        let e = tl[i];
                        if e != usize::MAX {
                            v ^= f.exp[e];
                            tl[i] = if e >= i { e - i } else { e + f.n - i };
                        }
                    }
                    if v == 0 {
                        fixes[nfix] = n - 1 - j;
                        nfix += 1;
                        if nfix == l {
                            // a degree-l locator has no more roots: the rest of the search is moot
                            break;
                        }
                    }
                }
                if nfix != l {
                    return None;
                }
            }
            for &p in &fixes[..nfix] {
                flip_bit(bytes, start + p);
            }
            if shift_in(code, 0, bytes, start, n) != 0 {
                for &p in &fixes[..nfix] {
                    flip_bit(bytes, start + p);
                }
                return None;
            }
            Some(nfix)
        }
    }

    /// New decoder against the reference on one received word: same result, same bits after.
    fn same_as_reference(code: &WideBch, buf: &[u8], start: usize) -> Option<usize> {
        let mut a = std::vec::Vec::from(buf);
        let mut b = a.clone();
        let ra = code.decode(&mut a, start);
        let rb = reference::decode(code, &mut b, start);
        assert_eq!(ra, rb, "{code:?} start {start} word {buf:02x?}");
        assert_eq!(a, b, "{code:?} start {start} word {buf:02x?}");
        ra
    }

    fn with_tables(c: WideBch) -> [WideBch; 2] {
        let t: &'static WideTables<WIDE_T_MAX> = std::boxed::Box::leak(std::boxed::Box::new(c.tables()));
        [c, c.with_tables(t)]
    }

    /// Every remainder a received word can have (2^r of them: a codeword with each parity
    /// pattern added, as p ↦ p·x^r mod g is one to one), so every input the decoder can see,
    /// for codes small enough to list: the m 7 and 8 closed forms, the m 8 byte search at
    /// degree 3, the any-field search (m 7 at degree 3, m 9 and 10 at degree 2), long and
    /// shortened.
    fn every_remainder(m: u8, t: u8, k: u16, start: usize) {
        let mut rng = Lcg(m as u64 * 1000 + t as u64 * 100 + k as u64);
        for code in with_tables(WideBch::new(m, t, k).unwrap()) {
            let n = code.codeword_bits();
            let r = code.parity_bits();
            let mut buf = [0u8; 160];
            fill(&mut rng, &mut buf, start, k as usize);
            code.encode(&mut buf, start);
            let (mut fixed, mut refused) = (0u32, 0u32);
            for p in 0u32..1 << r {
                let mut x = buf;
                for i in 0..r {
                    if (p >> i) & 1 == 1 {
                        flip_bit(&mut x, start + n - 1 - i);
                    }
                }
                match same_as_reference(&code, &x[..(start + n).div_ceil(8)], start) {
                    Some(_) => fixed += 1,
                    None => refused += 1,
                }
            }
            assert_eq!(fixed + refused, 1 << r);
            // (a perfect code, the full Hamming (255, 247), refuses nothing)
            assert!(fixed > 0);
        }
    }

    #[test]
    fn every_remainder_t2_codes() {
        every_remainder(7, 2, 56, 0); // standard's low-band code (r 14)
        every_remainder(7, 2, 113, 3); // unshortened
        every_remainder(8, 2, 100, 5);
        every_remainder(9, 2, 40, 0); // any-field search at degree 2
        every_remainder(10, 2, 50, 1);
        every_remainder(7, 1, 20, 0);
        every_remainder(8, 1, 247, 0);
    }

    #[test]
    fn every_remainder_m7_t3() {
        every_remainder(7, 3, 60, 0); // r 21, degree 3 on the any-field search
        every_remainder(7, 3, 20, 6);
    }

    /// r 24: 16.8 M words a table setting (~a minute in release).
    #[test]
    #[ignore]
    fn every_remainder_m8_t3() {
        every_remainder(8, 3, 108, 0); // the m 8 byte search at degree 3
        every_remainder(8, 3, 20, 2);
    }

    /// The pcm codewords (`pcm_uep`: m 8, t 6, 180 and 179 data bits): every pattern of one and
    /// two bit errors, then random words with 3 to 12 and 13 to 60 errors, and random garbage.
    fn pcm_against_reference(trials: usize, threes: bool) {
        let mut rng = Lcg(2026);
        for k in [180u16, 179] {
            for code in with_tables(WideBch::new(8, 6, k).unwrap()) {
                let n = code.codeword_bits();
                for start in [0usize, 3] {
                    let mut buf = [0u8; 40];
                    fill(&mut rng, &mut buf, start, k as usize);
                    code.encode(&mut buf, start);
                    for a in 0..n {
                        let mut x = buf;
                        flip_bit(&mut x, start + a);
                        assert_eq!(same_as_reference(&code, &x, start), Some(1));
                        for b in a + 1..n {
                            let mut y = x;
                            flip_bit(&mut y, start + b);
                            assert_eq!(same_as_reference(&code, &y, start), Some(2));
                            if threes {
                                for c in b + 1..n {
                                    let mut z = y;
                                    flip_bit(&mut z, start + c);
                                    assert_eq!(same_as_reference(&code, &z, start), Some(3));
                                }
                            }
                        }
                    }
                    let mut refused = 0;
                    for trial in 0..trials {
                        let mut x = buf;
                        let e = match trial % 3 {
                            0 => 3 + (rng.next() as usize) % 10,
                            1 => 13 + (rng.next() as usize) % 48,
                            _ => 0,
                        };
                        if e == 0 {
                            fill(&mut rng, &mut x, start, n);
                        }
                        let mut pos = std::vec::Vec::new();
                        while pos.len() < e {
                            let p = (rng.next() as usize) % n;
                            if !pos.contains(&p) {
                                pos.push(p);
                            }
                        }
                        for &p in &pos {
                            flip_bit(&mut x, start + p);
                        }
                        let got = same_as_reference(&code, &x, start);
                        if e > 0 && e <= 6 {
                            assert_eq!(got, Some(e));
                        }
                        refused += got.is_none() as usize;
                    }
                    assert!(refused > trials / 2);
                }
            }
        }
    }

    #[test]
    fn pcm_code_matches_reference() {
        pcm_against_reference(30_000, false);
    }

    /// Every three-error pattern too (2 M a codeword) and 2 M random words a codeword.
    #[test]
    #[ignore]
    fn pcm_code_matches_reference_long() {
        pcm_against_reference(2_000_000, true);
    }

    /// The other long codes, random error counts around t, with and without tables.
    #[test]
    fn long_codes_match_reference() {
        let mut rng = Lcg(77);
        for (m, t, k) in [
            (9u8, 11u8, 272u16),
            (9, 11, 412),
            (10, 10, 500),
            (10, 12, 300),
            (8, 6, 104),
            (8, 8, 100),
            (8, 4, 200),
            (7, 4, 70),
            (7, 5, 20),
            (9, 1, 30),
            (9, 3, 100),
        ] {
            for code in with_tables(WideBch::new(m, t, k).unwrap()) {
                let n = code.codeword_bits();
                for trial in 0..3000 {
                    let start = trial % 9;
                    let mut buf = [0u8; 160];
                    fill(&mut rng, &mut buf, start, k as usize);
                    code.encode(&mut buf, start);
                    let e = (rng.next() as usize) % (2 * t as usize + 6);
                    let mut pos = std::vec::Vec::new();
                    while pos.len() < e.min(n) {
                        let p = (rng.next() as usize) % n;
                        if !pos.contains(&p) {
                            pos.push(p);
                        }
                    }
                    for &p in &pos {
                        flip_bit(&mut buf, start + p);
                    }
                    let got = same_as_reference(&code, &buf, start);
                    if e <= t as usize {
                        assert_eq!(got, Some(e), "({m},{t},{k}) e={e}");
                    }
                }
            }
        }
    }

    /// Every one- and two-error word, then random words: `t_max` and fewer errors must be
    /// fixed with exactly that many flips, more errors and garbage answered as the reference.
    fn code_matches_reference(m: u8, t: u8, ks: &[u16], seed: u64, trials: usize) {
        let mut rng = Lcg(seed);
        for (ki, &k) in ks.iter().enumerate() {
            for code in with_tables(WideBch::new(m, t, k).unwrap()) {
                let n = code.codeword_bits();
                let start = ki * 3;
                let mut buf = [0u8; 160];
                fill(&mut rng, &mut buf, start, k as usize);
                code.encode(&mut buf, start);
                for a in 0..n {
                    let mut x = buf;
                    flip_bit(&mut x, start + a);
                    assert_eq!(same_as_reference(&code, &x, start), Some(1));
                    if ki == 0 {
                        for b in a + 1..n {
                            let mut y = x;
                            flip_bit(&mut y, start + b);
                            assert_eq!(same_as_reference(&code, &y, start), Some(2));
                        }
                    }
                }
                let mut refused = 0;
                for trial in 0..trials {
                    let mut x = buf;
                    let e = match trial % 3 {
                        0 => 3.min(t as usize) + (rng.next() as usize) % (t as usize - 3.min(t as usize) + 1),
                        1 => t as usize + 1 + (rng.next() as usize) % 13,
                        _ => 0,
                    };
                    if e == 0 {
                        fill(&mut rng, &mut x, start, n);
                    }
                    let mut pos = std::vec::Vec::new();
                    while pos.len() < e {
                        let p = (rng.next() as usize) % n;
                        if !pos.contains(&p) {
                            pos.push(p);
                        }
                    }
                    for &p in &pos {
                        flip_bit(&mut x, start + p);
                    }
                    let got = same_as_reference(&code, &x, start);
                    if e > 0 && e <= t as usize {
                        // (e fixes of e ≤ t errors: the sent word, the only codeword that near)
                        assert_eq!(got, Some(e));
                    }
                    refused += got.is_none() as usize;
                }
                // beyond t most words are refused (a miscorrection needs a word within t of
                // another codeword)
                assert!(refused > trials / 2, "(m {m}, t {t}, k {k}) refused {refused}");
            }
        }
    }

    /// The ~2 Mb/s rows' one codeword since every bit is under it (`docs/link/detect_all.md`):
    /// BCH(m 10, t 7) over `high_quality`'s three stereo mixes (561 data bits), `max_quality`'s
    /// two (538 + 8 detection) and `standard`'s four (536 + 8), with and without tables, against
    /// the reference decoder (the table-driven remainder and syndromes and the unrolled Chien
    /// search, `scan_fixed`, against the plain decoder).
    #[test]
    fn m10_t7_codes_match_reference() {
        code_matches_reference(10, 7, &[561, 546, 544], 1010, 20_000);
    }

    /// `standard`'s and `clear`'s one codeword on two stereo / four mono mixes since every bit is
    /// under it: BCH(m 9, t 3) over 274 + 2 and 272 + 4 data bits.
    #[test]
    fn m9_t3_codes_match_reference() {
        code_matches_reference(9, 3, &[276, 276, 272], 909, 30_000);
        // `max_quality` `[S]` on the 39-byte block (8-bit sync word, 2026-10-25): 277 + 7
        code_matches_reference(9, 3, &[284], 939, 10_000);
    }

    /// The one codeword on the 39-byte block (8-bit sync word, 2026-10-25): `standard`, `clear`
    /// and `direct` on two stereo / four mono / one stereo and two mono, BCH(m 9, t 4) over
    /// 275 bits with the detection bits; `max_quality` `[M, M]` (9, 5) over 266.
    #[test]
    fn m9_t4_t5_codes_match_reference() {
        code_matches_reference(9, 4, &[275, 275, 275], 949, 30_000);
        code_matches_reference(9, 5, &[266, 266, 266], 959, 20_000);
    }

    /// The two GF(2^9) / GF(2^10) Chien loops (`scan_fixed`, which the ram-code builds run, and
    /// `scan_step`, which the others run) against the plain `scan`, on random locator states
    /// of degree 2-7 (some terms zero) from random starting positions: the same position and the
    /// same `w` left.  (The decoder tests above reach only the path of the build they run in.)
    #[test]
    fn chien_loops_agree() {
        let mut rng = Lcg(4242);
        for m in [9u8, 10] {
            let f = field(m);
            let (exp, log, nf): (&'static [u16], &'static [u16], u16) = if m == 9 { (&EXP9, &LOG9, 511) } else { (&EXP10, &LOG10, 1023) };
            for trial in 0..20_000 {
                let d = 2 + trial % 6;
                let mut w = [0u16; WIDE_T_MAX + 1];
                w[0] = 1;
                for i in 1..=d {
                    w[i] = if rng.next() % 5 == 0 { 0 } else { (rng.next() % nf as u64) as u16 + 1 };
                }
                w[d] = w[d].max(1);
                let n = 50 + (rng.next() as usize) % (nf as usize - 50);
                let j = (rng.next() as usize) % 40;
                let (mut a, mut b, mut c) = (w, w, w);
                let ja = scan(&f, &mut a, d, j, n);
                let jb = scan_fixed(exp, log, nf, &mut b, d, j, n);
                #[cfg(not(feature = "ram-code"))]
                let jc = match (m, d) {
                    (9, 2) => scan_step::<2, 512>(&STEP9, &mut c, j, n),
                    (9, 3) => scan_step::<3, 512>(&STEP9, &mut c, j, n),
                    (9, 4) => scan_step::<4, 512>(&STEP9, &mut c, j, n),
                    (9, 5) => scan_step::<5, 512>(&STEP9, &mut c, j, n),
                    (9, 6) => scan_step::<6, 512>(&STEP9, &mut c, j, n),
                    (9, _) => scan_step::<7, 512>(&STEP9, &mut c, j, n),
                    (_, 2) => scan_step::<2, 1024>(&STEP10, &mut c, j, n),
                    (_, 3) => scan_step::<3, 1024>(&STEP10, &mut c, j, n),
                    (_, 4) => scan_step::<4, 1024>(&STEP10, &mut c, j, n),
                    (_, 5) => scan_step::<5, 1024>(&STEP10, &mut c, j, n),
                    (_, 6) => scan_step::<6, 1024>(&STEP10, &mut c, j, n),
                    _ => scan_step::<7, 1024>(&STEP10, &mut c, j, n),
                };
                #[cfg(feature = "ram-code")]
                let jc = scan_fixed(exp, log, nf, &mut c, d, j, n);
                assert_eq!((ja, a), (jb, b), "m {m} d {d} w {w:?}");
                assert_eq!((ja, a), (jc, c), "m {m} d {d} w {w:?}");
            }
        }
    }

    /// Berlekamp–Massey with every step computed (the decoder's before 2026-10-25, verbatim).
    fn bm_full<F: Gf>(f: &F, t: usize, syn: &[u16; 2 * WIDE_T_MAX]) -> Option<([u16; WIDE_T_MAX + 2], usize)> {
        let mut lambda = [0u16; WIDE_T_MAX + 2];
        let mut b = [0u16; WIDE_T_MAX + 2];
        lambda[0] = 1;
        b[0] = 1;
        let (mut l, mut mm, mut bb) = (0usize, 1usize, 1u16);
        for nn in 0..2 * t {
            let mut d = syn[nn];
            for i in 1..=l.min(nn) {
                d ^= f.mul(lambda[i], syn[nn - i]);
            }
            if d == 0 {
                mm += 1;
                continue;
            }
            let coef = f.log(d) + f.n() - f.log(bb);
            let mut next = lambda;
            for i in 0..=t + 1 {
                if i + mm <= t + 1 && b[i] != 0 {
                    next[i + mm] ^= f.exp((coef + f.log(b[i])) % f.n());
                }
            }
            if 2 * l <= nn {
                l = nn + 1 - l;
                if l > t {
                    return None;
                }
                b = lambda;
                bb = d;
                mm = 1;
            } else {
                mm += 1;
            }
            lambda = next;
        }
        Some((lambda, l))
    }

    /// The decoder's Berlekamp–Massey, which takes the even-syndrome steps without computing
    /// their discrepancy, against the full run: the same Λ (or refusal) on random syndrome
    /// sets with S_2i = S_i² (every word's, decodable or not: the odd syndromes are free), for
    /// every field and t.
    #[test]
    fn bm_skips_nothing() {
        let mut rng = Lcg(2025);
        for m in 7u8..=10 {
            let f = field(m);
            for t in 1u8..=WIDE_T_MAX as u8 {
                let Some(code) = WideBch::new(m, t, 1) else { continue };
                for trial in 0..3000 {
                    let mut syn = [0u16; 2 * WIDE_T_MAX];
                    // a few sets with zero odd syndromes among them (a short locator)
                    let zeros = trial % 4 == 0;
                    for k in 0..t as usize {
                        syn[2 * k] = if zeros && rng.next() % 2 == 0 { 0 } else { (rng.next() % (f.n as u64 + 1)) as u16 };
                    }
                    for i in 1..=t as usize {
                        syn[2 * i - 1] = f.mul(syn[i - 1], syn[i - 1]);
                    }
                    let want = bm_full(&f, t as usize, &syn);
                    let got = match m {
                        8 => code.berlekamp_massey(&Gf8, &syn),
                        9 => code.berlekamp_massey(&Gf9, &syn),
                        10 => code.berlekamp_massey(&Gf10, &syn),
                        _ => code.berlekamp_massey(&f, &syn),
                    };
                    assert_eq!(got, want, "m {m} t {t} syn {syn:?}");
                }
            }
        }
    }

    #[test]
    fn same_codes_as_bch_where_both_exist() {
        let mut rng = Lcg(3);
        for (m, t, k) in [
            (7u8, 1u8, 28u16),
            (7, 2, 56),
            (7, 2, 77),
            (8, 1, 200),
            (8, 3, 108),
            (8, 3, 169),
            (7, 3, 60),
            (8, 4, 90),
        ] {
            let a = Bch::new(m, t, k).unwrap();
            let b = WideBch::new(m, t, k).unwrap();
            assert_eq!(a.parity_bits(), b.parity_bits());
            for start in [0usize, 3, 8] {
                for _ in 0..50 {
                    let mut x = [0u8; 96];
                    fill(&mut rng, &mut x, start, k as usize);
                    let mut y = x;
                    a.encode(&mut x, start);
                    b.encode(&mut y, start);
                    assert_eq!(x, y, "({m},{t},{k}) start {start}");
                }
            }
        }
    }

    #[test]
    fn parameters_of_the_long_codes() {
        for (m, t) in [(8u8, 6u8), (9, 5), (9, 11), (9, 12), (10, 10), (10, 12)] {
            let c = WideBch::new(m, t, 10).unwrap();
            assert_eq!(c.parity_bits(), m as usize * t as usize, "({m},{t})");
        }
        // GF(2^8): α^17's coset has 4 elements, so t = 9 has 68 parity bits, not 72: refused
        assert!(WideBch::new(8, 9, 10).is_none());
        assert!(WideBch::new(9, 11, 412).is_some());
        assert!(WideBch::new(9, 11, 413).is_none()); // 413 + 99 > 511
        assert!(WideBch::new(6, 2, 10).is_none());
    }

    /// Up to t random errors anywhere in the codeword are corrected exactly, with and without
    /// the byte table, at aligned and unaligned starts.
    #[test]
    fn corrects_up_to_t() {
        let mut rng = Lcg(11);
        for (m, t, k) in [
            (9u8, 11u8, 272u16),
            (9, 11, 400),
            (8, 6, 104),
            (10, 10, 500),
            (7, 3, 60),
            (9, 1, 30),
        ] {
            let plain = WideBch::new(m, t, k).unwrap();
            let tables: &'static WideTables<WIDE_T_MAX> =
                std::boxed::Box::leak(std::boxed::Box::new(plain.tables()));
            for code in [plain, plain.with_tables(tables)] {
                let n = code.codeword_bits();
                for start in [0usize, 5, 8] {
                    for e in 0..=t as usize {
                        for _ in 0..20 {
                            let mut buf = [0u8; 160];
                            fill(&mut rng, &mut buf, start, k as usize);
                            code.encode(&mut buf, start);
                            assert!(code.is_codeword(&buf, start));
                            let clean = buf;
                            let mut pos = std::vec::Vec::new();
                            while pos.len() < e {
                                let p = (rng.next() as usize) % n;
                                if !pos.contains(&p) {
                                    pos.push(p);
                                }
                            }
                            for &p in &pos {
                                flip_bit(&mut buf, start + p);
                            }
                            assert_eq!(
                                code.decode(&mut buf, start),
                                Some(e),
                                "({m},{t},{k}) e={e}"
                            );
                            assert_eq!(buf, clean);
                        }
                    }
                }
            }
        }
    }

    /// Beyond t: the decoder either refuses (bits untouched) or lands on another codeword; for
    /// the pcm code that second case is rare (≈ V(n, t) / 2^r).
    #[test]
    fn beyond_t_refuses_or_lands_on_a_codeword() {
        let mut rng = Lcg(5);
        let code = WideBch::new(9, 11, 272).unwrap();
        let n = code.codeword_bits();
        let (mut refused, mut wrong) = (0, 0);
        for trial in 0..400 {
            let e = 12 + trial % 20;
            let mut buf = [0u8; 64];
            fill(&mut rng, &mut buf, 0, 272);
            code.encode(&mut buf, 0);
            let clean = buf;
            for _ in 0..e {
                flip_bit(&mut buf, (rng.next() as usize) % n);
            }
            let rx = buf;
            match code.decode(&mut buf, 0) {
                None => {
                    assert_eq!(buf, rx);
                    refused += 1;
                }
                Some(_) => {
                    assert!(code.is_codeword(&buf, 0));
                    if buf != clean {
                        wrong += 1;
                    }
                }
            }
        }
        assert!(refused > 390, "refused {refused}, wrong {wrong}");
    }
}
