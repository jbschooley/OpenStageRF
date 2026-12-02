// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fixed-point (integer) implementation of the four-band sub-band ADPCM
//! codec of [`crate::sbadpcm`], for the Cortex-M33 and, later, an FPGA.
//!
//! Same algorithm, same [`Config`](crate::sbadpcm::Config) presets, same
//! bit stream format (a decoder of this module reads what its encoder
//! wrote; it is *not* bit-compatible with the float codec, whose rounding
//! differs).  Every quantity is an integer:
//!
//! * samples and predictions: `i32` in the 24-bit input scale (full scale
//!   = 2^23), products accumulated in `i64`;
//! * predictor coefficients: Q13 halfword pairs, histories 16-bit, one
//!   `SMLALD` per two taps and lane-wise leak/update instructions (the
//!   Cortex-M33 DSP extension, with portable bit-exact twins: [`dsp`]);
//! * the Jayant step: log2 in Q16, the step itself from a 2^x table
//!   (257 entries, Q30) with linear interpolation, then in sample units;
//! * the µ-law quantiser: per band, the cell boundaries and the cell
//!   centres in the residual-over-step domain are tables (Q30) built at
//!   construction, so quantising is a binary search over `bits − 1`
//!   comparisons and reconstruction one multiply, no division, no log;
//! * the Jayant log-multipliers: a per-band table in Q16;
//! * QMF prototypes: Q30.
//!
//! What is deliberately not implemented (no shipping preset uses it):
//! subtractive dither and noise-feedback coding; both are ignored.  The
//! float module stays the reference for the lab and for tuning.
//!
//! On the RP2350 the codec's entry points are placed in RAM
//! (`link_section = ".data.osrf_codec_fx"`, copied by cortex-m-rt at
//! start): code fetched through the XIP flash cache cost the encoder 30 %
//! and the stereo decision 4× (measured 2026-09-13 with the DWT counter,
//! `apps/codec_bench`).  With that, at 150 MHz one stereo `sb384as`
//! encoder is 2400 cycles per stereo sample (76 % of a core), its decoder
//! 2700 (86 %), the mono `sb192m` 1175 / 1320, and `sb384as_o14` 1920 /
//! 2220.  The band coders' predictor loops and the QMF filters take most
//! of it; the M33's packed 16-bit multiply-adds are the remaining lever.

use crate::adpcm::{exp2f, log2f, Leaks, MAX_ORDER};
use crate::qmf::{Taps, H16, H24, H32, H8, L32D5, L32D7, L32D9};
use crate::sbadpcm::{Alloc, Config, StereoMode};
use crate::{clamp24, Decoder, Encoder, Group, GroupBits, GROUP};

// ------------------------------------------------------------- fixed-point helpers

const Q16: i32 = 1 << 16;
const Q30: i64 = 1 << 30;

/// 2^(k/256) for k = 0..=256, Q30 (the last entry is 2^31).
#[rustfmt::skip]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
pub(crate) static EXP2_TAB: [u32; 257] = [
    1073741824, 1076653033, 1079572136, 1082499153, 1085434106, 1088377016,
    1091327906, 1094286796, 1097253708, 1100228665, 1103211687, 1106202798,
    1109202018, 1112209370, 1115224875, 1118248556, 1121280436, 1124320536,
    1127368878, 1130425485, 1133490379, 1136563583, 1139645120, 1142735011,
    1145833280, 1148939949, 1152055042, 1155178580, 1158310587, 1161451085,
    1164600099, 1167757650, 1170923762, 1174098458, 1177281762, 1180473697,
    1183674286, 1186883552, 1190101520, 1193328213, 1196563654, 1199807867,
    1203060876, 1206322705, 1209593378, 1212872918, 1216161350, 1219458698,
    1222764986, 1226080238, 1229404479, 1232737732, 1236080024, 1239431376,
    1242791816, 1246161366, 1249540052, 1252927899, 1256324931, 1259731174,
    1263146652, 1266571390, 1270005413, 1273448747, 1276901417, 1280363448,
    1283834865, 1287315695, 1290805962, 1294305692, 1297814910, 1301333643,
    1304861917, 1308399756, 1311947188, 1315504238, 1319070932, 1322647296,
    1326233356, 1329829140, 1333434672, 1337049980, 1340675091, 1344310030,
    1347954824, 1351609500, 1355274085, 1358948606, 1362633090, 1366327563,
    1370032052, 1373746586, 1377471191, 1381205894, 1384950723, 1388705706,
    1392470869, 1396246240, 1400031848, 1403827719, 1407633882, 1411450365,
    1415277195, 1419114401, 1422962010, 1426820052, 1430688553, 1434567544,
    1438457051, 1442357104, 1446267730, 1450188960, 1454120821, 1458063343,
    1462016553, 1465980482, 1469955159, 1473940611, 1477936870, 1481943963,
    1485961921, 1489990772, 1494030547, 1498081275, 1502142985, 1506215708,
    1510299473, 1514394310, 1518500250, 1522617322, 1526745556, 1530884983,
    1535035634, 1539197537, 1543370725, 1547555228, 1551751076, 1555958300,
    1560176931, 1564406999, 1568648537, 1572901575, 1577166143, 1581442275,
    1585730000, 1590029350, 1594340357, 1598663052, 1602997467, 1607343634,
    1611701585, 1616071351, 1620452965, 1624846459, 1629251865, 1633669214,
    1638098541, 1642539877, 1646993254, 1651458706, 1655936265, 1660425963,
    1664927835, 1669441912, 1673968228, 1678506817, 1683057710, 1687620943,
    1692196547, 1696784557, 1701385007, 1705997930, 1710623359, 1715261330,
    1719911875, 1724575029, 1729250827, 1733939301, 1738640488, 1743354420,
    1748081133, 1752820662, 1757573041, 1762338305, 1767116489, 1771907628,
    1776711757, 1781528911, 1786359126, 1791202437, 1796058879, 1800928489,
    1805811301, 1810707353, 1815616678, 1820539314, 1825475297, 1830424663,
    1835387448, 1840363688, 1845353420, 1850356681, 1855373507, 1860403934,
    1865448001, 1870505744, 1875577199, 1880662405, 1885761398, 1890874216,
    1896000896, 1901141476, 1906295993, 1911464486, 1916646992, 1921843549,
    1927054196, 1932278970, 1937517909, 1942771053, 1948038440, 1953320108,
    1958616096, 1963926443, 1969251188, 1974590370, 1979944027, 1985312200,
    1990694927, 1996092249, 2001504204, 2006930832, 2012372174, 2017828268,
    2023299156, 2028784876, 2034285470, 2039800978, 2045331439, 2050876895,
    2056437387, 2062012954, 2067603638, 2073209480, 2078830522, 2084466803,
    2090118366, 2095785251, 2101467502, 2107165158, 2112878262, 2118606857,
    2124350982, 2130110682, 2135885998, 2141676973, 2147483648,
];

/// 2^(x/65536) as Q30 for x in [−31·65536, 0].  Result in [2^−31, 1]·2^30.
#[inline]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn exp2_q16_to_q30(x: i32) -> u32 {
    let x = x.clamp(-31 * Q16, 0);
    let n = ((-x) + (Q16 - 1)) >> 16; // shift right by n = ceil(−x / 2^16); the fraction f = x + n·2^16 is in [0, 2^16)
    let f = x + (n << 16);
    let k = (f >> 8) as usize;
    let r = (f & 255) as u64;
    let lo = EXP2_TAB[k] as u64;
    let hi = EXP2_TAB[k + 1] as u64;
    let t = lo + (((hi - lo) * r) >> 8);
    (t >> n) as u32
}

/// log2 of a Q30 value in (0, 2^31): Q16 result in [−30, 1]·65536.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn log2_q30_to_q16(v: u32) -> i32 {
    if v == 0 {
        return -31 * Q16;
    }
    let lz = v.leading_zeros() as i32; // 0 for [2^31, 2^32), 1 for [2^30, 2^31) ...
    let n = 1 - lz; // integer part: v ≈ 2^(30 + n)
    let m = if lz >= 1 { v << (lz - 1) } else { v }; // normalised to [2^30, 2^31)
    // binary search k with TAB[k] ≤ m < TAB[k+1] (k ≤ 255): the largest such k, a bit at a
    // time, eight steps with no branch on the data (the table is increasing, so this is the
    // k a bisection of [0, 256] finds, 255 when m is past the table's top)
    let mut a = 0usize;
    let mut step = 128;
    while step > 0 {
        a += if EXP2_TAB[a + step] <= m { step } else { 0 };
        step >>= 1;
    }
    let lo = EXP2_TAB[a];
    let hi = EXP2_TAB[a + 1];
    // 0..256 → 1/65536 units.  For v below 2^31 (m normalised, below the table's top) in 32
    // bits: m − lo < hi − lo < 2^23 (the table's widest step, `log2_division_fits_32_bits`),
    // so the dividend is below 2^31 and the quotient is the one the 64-bit division gives.  The
    // M7 has a 32-bit divide; a 64-bit one is a library call.
    let frac = if lz >= 1 {
        ((m - lo) << 8) / (hi - lo).max(1)
    } else {
        (((m as u64 - lo as u64) << 8) / (hi - lo).max(1) as u64) as u32
    };
    n * Q16 + ((a as i32) << 8) + frac as i32
}

#[inline]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn q30(x: f32) -> i32 {
    (x * Q30 as f32 + if x >= 0.0 { 0.5 } else { -0.5 }) as i32
}
#[inline]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn q16(x: f32) -> i32 {
    (x * Q16 as f32 + if x >= 0.0 { 0.5 } else { -0.5 }) as i32
}


// ------------------------------------------------------------- DSP primitives

/// The few Cortex-M33 DSP-extension operations the inner loops are written
/// in, each with a portable twin that computes the identical result, so the
/// lab (host) and the chip stay bit-exact.  [`dsp_self_test`] checks the two
/// against each other on the chip.
pub mod dsp {
    /// Portable definitions; the reference semantics.
    pub mod portable {
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn lo(p: u32) -> i32 {
            (p as u16 as i16) as i32
        }
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn hi(p: u32) -> i32 {
            ((p >> 16) as u16 as i16) as i32
        }
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn pack(lo: i32, hi: i32) -> u32 {
            (lo as u16 as u32) | ((hi as u16 as u32) << 16)
        }
        /// acc + a.lo·b.lo + a.hi·b.hi (SMLALD).
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn smlald(acc: i64, a: u32, b: u32) -> i64 {
            acc.wrapping_add((lo(a) * lo(b)) as i64).wrapping_add((hi(a) * hi(b)) as i64)
        }
        /// acc + x·h with a 64-bit accumulator (SMLAL).
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn smlal(acc: i64, x: i32, h: i32) -> i64 {
            acc.wrapping_add(x as i64 * h as i64)
        }
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        fn sat16(v: i32) -> i32 {
            v.clamp(-32768, 32767)
        }
        /// Lane-wise saturating subtract (QSUB16).
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn qsub16(a: u32, b: u32) -> u32 {
            pack(sat16(lo(a) - lo(b)), sat16(hi(a) - hi(b)))
        }
        /// Lane-wise saturating add (QADD16).
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn qadd16(a: u32, b: u32) -> u32 {
            pack(sat16(lo(a) + lo(b)), sat16(hi(a) + hi(b)))
        }
        /// Lane-wise arithmetic shift right by 8 (SXTB16 of ROR #8).
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn shr8x2(a: u32) -> u32 {
            pack(lo(a) >> 8, hi(a) >> 8)
        }
        /// Lane-wise saturate to 15 bits, ±16383 (SSAT16 #15).
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn ssat15x2(a: u32) -> u32 {
            pack(lo(a).clamp(-16384, 16383), hi(a).clamp(-16384, 16383))
        }
        /// Per lane: `pos` where the lane of `d` is ≥ 0, else `neg` (SADD16 with 0, then SEL).
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn sel_nonneg(d: u32, pos: u32, neg: u32) -> u32 {
            pack(
                if lo(d) >= 0 { lo(pos) } else { lo(neg) },
                if hi(d) >= 0 { hi(pos) } else { hi(neg) },
            )
        }
        /// Per lane: `pos` where the lane of `d` is > 0, `neg` where it is < 0, and `pos + neg`
        /// (0 for the LMS's ±mu) where it is 0: a sign-sign update that leaves a coefficient
        /// alone when its history value is zero.
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn sel_sign(d: u32, pos: u32, neg: u32) -> u32 {
            let lane = |v: i32, p: i32, n: i32| -> i32 {
                if v > 0 { p } else if v < 0 { n } else { (p + n).clamp(-32768, 32767) }
            };
            pack(lane(lo(d), lo(pos), lo(neg)), lane(hi(d), hi(pos), hi(neg)))
        }

        // ---- the loop kernels; the assembly versions are single asm blocks with the loop inside

        /// acc + Σ over `np` pairs of coefficient pair · history pair (histories
        /// read as unaligned words from `d`).
        #[inline]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn predict_pairs(mut acc: i64, b: &[u32], d: *const i16, np: usize) -> i64 {
            for j in 0..np {
                // SAFETY: the caller guarantees d[2j + 1] is readable for j < np.
                let dp = unsafe { core::ptr::read_unaligned(d.add(2 * j) as *const u32) };
                acc = smlald(acc, b[j], dp);
            }
            acc
        }
        /// Sign-sign LMS update of `np` coefficient pairs: b ← sat15(b − b>>8 + (±mu by the sign of d)).
        #[inline]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn update_pairs(b: &mut [u32], d: *const i16, np: usize, pos: u32, neg: u32) {
            for j in 0..np {
                let dp = unsafe { core::ptr::read_unaligned(d.add(2 * j) as *const u32) };
                let bj = b[j];
                let leaked = qsub16(bj, shr8x2(bj));
                b[j] = ssat15x2(qadd16(leaked, sel_sign(dp, pos, neg)));
            }
        }
        /// The band coders' fused step ([`super::super::FastBandFx`]): per pair, the sign-sign
        /// LMS update of [`update_pairs`] with the step already per lane in `s` (the history
        /// value's sign × zero_mu, read as unaligned words: the history *before* the newest value),
        /// added for `dir` > 0, subtracted for `dir` < 0, none for 0; then Σ of the new
        /// coefficient pairs · the history pairs at `d` (the history *with* the newest value): the
        /// next sample's zero prediction.  The same coefficients as `update_pairs` with
        /// `pos`/`neg` = ±zero_mu by the sign of dq (qadd16(x, −S) = qsub16(x, S) lane for lane
        /// while no lane of S is −32768).
        #[inline]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
        pub fn update_predict_pairs(b: &mut [u32], s: *const i16, d: *const i16, np: usize, dir: i32) -> i64 {
            let mut acc = 0i64;
            for j in 0..np {
                // SAFETY: the caller guarantees s[2j + 1] and d[2j + 1] are readable for j < np.
                let sp = unsafe { core::ptr::read_unaligned(s.add(2 * j) as *const u32) };
                let dp = unsafe { core::ptr::read_unaligned(d.add(2 * j) as *const u32) };
                let bj = b[j];
                let leaked = qsub16(bj, shr8x2(bj));
                let v = if dir > 0 {
                    qadd16(leaked, sp)
                } else if dir < 0 {
                    qsub16(leaked, sp)
                } else {
                    leaked
                };
                b[j] = ssat15x2(v);
                acc = smlald(acc, b[j], dp);
            }
            acc
        }
        /// (Σ x[2i]·h[2i], Σ x[2i+1]·h[2i+1]) over `np` pairs.
        #[inline]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn fir_even_odd(x: &[i32], h: &[i32], np: usize) -> (i64, i64) {
            let (mut even, mut odd) = (0i64, 0i64);
            for i in 0..np {
                even = smlal(even, x[2 * i], h[2 * i]);
                odd = smlal(odd, x[2 * i + 1], h[2 * i + 1]);
            }
            (even, odd)
        }
        /// (Σ (l[i] − h[i])·c[2i], Σ (l[i] + h[i])·c[2i+1]) over `n` taps.
        #[inline]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn synth_pairs(l: &[i32], h: &[i32], c: &[i32], n: usize) -> (i64, i64) {
            let (mut y0, mut y1) = (0i64, 0i64);
            for i in 0..n {
                y0 = smlal(y0, l[i].wrapping_sub(h[i]), c[2 * i]);
                y1 = smlal(y1, l[i].wrapping_add(h[i]), c[2 * i + 1]);
            }
            (y0, y1)
        }
    }

    #[cfg(all(target_arch = "arm", feature = "arm-dsp"))]
    mod arm {
        use core::arch::asm;
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn smlald(acc: i64, a: u32, b: u32) -> i64 {
            let mut lo = acc as u32;
            let mut hi = (acc >> 32) as u32;
            // SAFETY: pure register arithmetic.
            unsafe { asm!("smlald {lo}, {hi}, {a}, {b}", lo = inout(reg) lo, hi = inout(reg) hi, a = in(reg) a, b = in(reg) b, options(pure, nomem, nostack)) };
            (((hi as u64) << 32) | lo as u64) as i64
        }
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn smlal(acc: i64, x: i32, h: i32) -> i64 {
            let mut lo = acc as u32;
            let mut hi = (acc >> 32) as u32;
            unsafe { asm!("smlal {lo}, {hi}, {x}, {h}", lo = inout(reg) lo, hi = inout(reg) hi, x = in(reg) x, h = in(reg) h, options(pure, nomem, nostack)) };
            (((hi as u64) << 32) | lo as u64) as i64
        }
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn qsub16(a: u32, b: u32) -> u32 {
            let r: u32;
            unsafe { asm!("qsub16 {r}, {a}, {b}", r = out(reg) r, a = in(reg) a, b = in(reg) b, options(pure, nomem, nostack)) };
            r
        }
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn qadd16(a: u32, b: u32) -> u32 {
            let r: u32;
            unsafe { asm!("qadd16 {r}, {a}, {b}", r = out(reg) r, a = in(reg) a, b = in(reg) b, options(pure, nomem, nostack)) };
            r
        }
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn shr8x2(a: u32) -> u32 {
            let r: u32;
            unsafe { asm!("sxtb16 {r}, {a}, ror #8", r = out(reg) r, a = in(reg) a, options(pure, nomem, nostack)) };
            r
        }
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn ssat15x2(a: u32) -> u32 {
            let r: u32;
            unsafe { asm!("ssat16 {r}, #15, {a}", r = out(reg) r, a = in(reg) a, options(pure, nomem, nostack)) };
            r
        }
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn sel_nonneg(d: u32, pos: u32, neg: u32) -> u32 {
            let r: u32;
            let t: u32;
            // sadd16 with zero sets the GE flags per lane (lane ≥ 0); sel picks by them
            unsafe { asm!("sadd16 {t}, {d}, {z}", "sel {r}, {p}, {n}", t = out(reg) t, r = out(reg) r, d = in(reg) d, z = in(reg) 0u32, p = in(reg) pos, n = in(reg) neg, options(pure, nomem, nostack)) };
            let _ = t;
            r
        }
        #[inline(always)]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn sel_sign(d: u32, pos: u32, neg: u32) -> u32 {
            let r: u32;
            // pos where d ≥ 0 (SADD16 with zero sets GE per lane), neg where d ≤ 0 (SSUB16 from zero:
            // GE is the sign of the full 17-bit difference, so -32768 counts as ≤ 0), then the
            // saturating sum: pos, neg, or pos + neg where d = 0
            unsafe {
                asm!("sadd16 {t}, {d}, {z}", "sel {a}, {p}, {z}", "ssub16 {t}, {z}, {d}", "sel {b}, {n}, {z}", "qadd16 {r}, {a}, {b}",
                     t = out(reg) _, a = out(reg) _, b = out(reg) _, r = lateout(reg) r,
                     d = in(reg) d, z = in(reg) 0u32, p = in(reg) pos, n = in(reg) neg, options(pure, nomem, nostack))
            };
            r
        }

        /// One loop: two loads, one SMLALD, count, branch per pair of taps.
        #[inline]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn predict_pairs(acc: i64, b: &[u32], d: *const i16, np: usize) -> i64 {
            if np == 0 {
                return acc;
            }
            debug_assert!(b.len() >= np);
            let mut lo = acc as u32;
            let mut hi = (acc >> 32) as u32;
            let mut pb = b.as_ptr();
            let mut pd = d as *const u32;
            let mut n = np;
            // SAFETY: reads np words from b and np (unaligned) words from d, both in bounds per the caller.
            unsafe {
                asm!(
                    "2:",
                    "ldr {t0}, [{pb}], #4",
                    "ldr {t1}, [{pd}], #4",
                    "smlald {lo}, {hi}, {t0}, {t1}",
                    "subs {n}, {n}, #1",
                    "bne 2b",
                    lo = inout(reg) lo, hi = inout(reg) hi, pb = inout(reg) pb, pd = inout(reg) pd, n = inout(reg) n,
                    t0 = out(reg) _, t1 = out(reg) _,
                    options(nostack, readonly)
                )
            };
            (((hi as u64) << 32) | lo as u64) as i64
        }
        #[inline]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn update_pairs(b: &mut [u32], d: *const i16, np: usize, pos: u32, neg: u32) {
            if np == 0 {
                return;
            }
            debug_assert!(b.len() >= np);
            let mut pb = b.as_mut_ptr();
            let mut pd = d as *const u32;
            let mut n = np;
            // SAFETY: as above; writes back the np coefficient words.
            unsafe {
                asm!(
                    "2:",
                    "ldr {t0}, [{pb}]",
                    "ldr {t1}, [{pd}], #4",
                    "sxtb16 {t2}, {t0}, ror #8",
                    "qsub16 {t0}, {t0}, {t2}",
                    // the step by the sign of the history value, nothing where it is 0 (sel_sign)
                    "sadd16 {t2}, {t1}, {z}",
                    "sel {t2}, {p}, {z}",
                    "ssub16 {t3}, {z}, {t1}",
                    "sel {t3}, {q}, {z}",
                    "qadd16 {t2}, {t2}, {t3}",
                    "qadd16 {t0}, {t0}, {t2}",
                    "ssat16 {t0}, #15, {t0}",
                    "str {t0}, [{pb}], #4",
                    "subs {n}, {n}, #1",
                    "bne 2b",
                    pb = inout(reg) pb, pd = inout(reg) pd, n = inout(reg) n,
                    z = in(reg) 0u32, p = in(reg) pos, q = in(reg) neg,
                    t0 = out(reg) _, t1 = out(reg) _, t2 = out(reg) _, t3 = out(reg) _,
                    options(nostack)
                )
            };
        }
        /// One loop per sign of dq, two pairs an iteration (an odd pair first): load, leak,
        /// step, saturate, store, multiply-add.
        #[inline]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
        pub fn update_predict_pairs(b: &mut [u32], s: *const i16, d: *const i16, np: usize, dir: i32) -> i64 {
            if np == 0 {
                return 0;
            }
            debug_assert!(b.len() >= np);
            let (mut lo, mut hi) = (0u32, 0u32);
            let mut pb = b.as_mut_ptr();
            let mut ps = s as *const u32;
            let mut pd = d as *const u32;
            let mut n = np;
            // SAFETY: reads np (unaligned) words from s and d and np words from b (word-aligned:
            // LDRD/STRD), writes the np words of b back; all in bounds per the caller.
            unsafe {
                if dir > 0 {
                    asm!(
                        "tst {n}, #1",
                        "beq 3f",
                        "ldr {t0}, [{pb}]",
                        "ldr {t1}, [{ps}], #4",
                        "ldr {t4}, [{pd}], #4",
                        "sxtb16 {t3}, {t0}, ror #8",
                        "qsub16 {t0}, {t0}, {t3}",
                        "qadd16 {t0}, {t0}, {t1}",
                        "ssat16 {t0}, #15, {t0}",
                        "str {t0}, [{pb}], #4",
                        "smlald {lo}, {hi}, {t0}, {t4}",
                        "subs {n}, {n}, #1",
                        "beq 4f",
                        "3:",
                        "ldrd {t0}, {t4}, [{pb}]",
                        "ldr {t1}, [{ps}], #4",
                        "sxtb16 {t3}, {t0}, ror #8",
                        "qsub16 {t0}, {t0}, {t3}",
                        "qadd16 {t0}, {t0}, {t1}",
                        "sxtb16 {t3}, {t4}, ror #8",
                        "ldr {t1}, [{ps}], #4",
                        "qsub16 {t4}, {t4}, {t3}",
                        "ssat16 {t0}, #15, {t0}",
                        "qadd16 {t4}, {t4}, {t1}",
                        "ssat16 {t4}, #15, {t4}",
                        "ldr {t1}, [{pd}], #4",
                        "ldr {t3}, [{pd}], #4",
                        "strd {t0}, {t4}, [{pb}], #8",
                        "smlald {lo}, {hi}, {t0}, {t1}",
                        "smlald {lo}, {hi}, {t4}, {t3}",
                        "subs {n}, {n}, #2",
                        "bne 3b",
                        "4:",
                        lo = inout(reg) lo, hi = inout(reg) hi, pb = inout(reg) pb, pd = inout(reg) pd, n = inout(reg) n,
                        ps = inout(reg) ps, t0 = out(reg) _, t1 = out(reg) _, t3 = out(reg) _, t4 = out(reg) _,
                        options(nostack)
                    );
                } else if dir < 0 {
                    asm!(
                        "tst {n}, #1",
                        "beq 3f",
                        "ldr {t0}, [{pb}]",
                        "ldr {t1}, [{ps}], #4",
                        "ldr {t4}, [{pd}], #4",
                        "sxtb16 {t3}, {t0}, ror #8",
                        "qsub16 {t0}, {t0}, {t3}",
                        "qsub16 {t0}, {t0}, {t1}",
                        "ssat16 {t0}, #15, {t0}",
                        "str {t0}, [{pb}], #4",
                        "smlald {lo}, {hi}, {t0}, {t4}",
                        "subs {n}, {n}, #1",
                        "beq 4f",
                        "3:",
                        "ldrd {t0}, {t4}, [{pb}]",
                        "ldr {t1}, [{ps}], #4",
                        "sxtb16 {t3}, {t0}, ror #8",
                        "qsub16 {t0}, {t0}, {t3}",
                        "qsub16 {t0}, {t0}, {t1}",
                        "sxtb16 {t3}, {t4}, ror #8",
                        "ldr {t1}, [{ps}], #4",
                        "qsub16 {t4}, {t4}, {t3}",
                        "ssat16 {t0}, #15, {t0}",
                        "qsub16 {t4}, {t4}, {t1}",
                        "ssat16 {t4}, #15, {t4}",
                        "ldr {t1}, [{pd}], #4",
                        "ldr {t3}, [{pd}], #4",
                        "strd {t0}, {t4}, [{pb}], #8",
                        "smlald {lo}, {hi}, {t0}, {t1}",
                        "smlald {lo}, {hi}, {t4}, {t3}",
                        "subs {n}, {n}, #2",
                        "bne 3b",
                        "4:",
                        lo = inout(reg) lo, hi = inout(reg) hi, pb = inout(reg) pb, pd = inout(reg) pd, n = inout(reg) n,
                        ps = inout(reg) ps, t0 = out(reg) _, t1 = out(reg) _, t3 = out(reg) _, t4 = out(reg) _,
                        options(nostack)
                    );
                } else {
                    let _ = &mut ps;
                    asm!(
                        "tst {n}, #1",
                        "beq 3f",
                        "ldr {t0}, [{pb}]",
                        "ldr {t4}, [{pd}], #4",
                        "sxtb16 {t3}, {t0}, ror #8",
                        "qsub16 {t0}, {t0}, {t3}",
                        "ssat16 {t0}, #15, {t0}",
                        "str {t0}, [{pb}], #4",
                        "smlald {lo}, {hi}, {t0}, {t4}",
                        "subs {n}, {n}, #1",
                        "beq 4f",
                        "3:",
                        "ldrd {t0}, {t4}, [{pb}]",
                        "sxtb16 {t3}, {t0}, ror #8",
                        "qsub16 {t0}, {t0}, {t3}",
                        "sxtb16 {t3}, {t4}, ror #8",
                        "qsub16 {t4}, {t4}, {t3}",
                        "ssat16 {t0}, #15, {t0}",
                        "ssat16 {t4}, #15, {t4}",
                        "ldr {t1}, [{pd}], #4",
                        "ldr {t3}, [{pd}], #4",
                        "strd {t0}, {t4}, [{pb}], #8",
                        "smlald {lo}, {hi}, {t0}, {t1}",
                        "smlald {lo}, {hi}, {t4}, {t3}",
                        "subs {n}, {n}, #2",
                        "bne 3b",
                        "4:",
                        lo = inout(reg) lo, hi = inout(reg) hi, pb = inout(reg) pb, pd = inout(reg) pd, n = inout(reg) n,
                        t0 = out(reg) _, t1 = out(reg) _, t3 = out(reg) _, t4 = out(reg) _,
                        options(nostack)
                    );
                }
            };
            (((hi as u64) << 32) | lo as u64) as i64
        }
        #[inline]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn fir_even_odd(x: &[i32], h: &[i32], np: usize) -> (i64, i64) {
            if np == 0 {
                return (0, 0);
            }
            debug_assert!(x.len() >= 2 * np && h.len() >= 2 * np);
            let (mut el, mut eh, mut ol, mut oh) = (0u32, 0u32, 0u32, 0u32);
            let mut px = x.as_ptr();
            let mut ph = h.as_ptr();
            let mut n = np;
            // SAFETY: reads 2·np words from x and h, in bounds per the caller.  Two pairs an
            // iteration (an odd pair first): the loop's count and branch once per four taps.
            unsafe {
                asm!(
                    "tst {n}, #1",
                    "beq 3f",
                    "ldrd {t0}, {t1}, [{px}], #8",
                    "ldrd {t2}, {t3}, [{ph}], #8",
                    "smlal {el}, {eh}, {t0}, {t2}",
                    "smlal {ol}, {oh}, {t1}, {t3}",
                    "subs {n}, {n}, #1",
                    "beq 4f",
                    "3:",
                    "ldrd {t0}, {t1}, [{px}], #8",
                    "ldrd {t2}, {t3}, [{ph}], #8",
                    "smlal {el}, {eh}, {t0}, {t2}",
                    "smlal {ol}, {oh}, {t1}, {t3}",
                    "ldrd {t0}, {t1}, [{px}], #8",
                    "ldrd {t2}, {t3}, [{ph}], #8",
                    "smlal {el}, {eh}, {t0}, {t2}",
                    "smlal {ol}, {oh}, {t1}, {t3}",
                    "subs {n}, {n}, #2",
                    "bne 3b",
                    "4:",
                    el = inout(reg) el, eh = inout(reg) eh, ol = inout(reg) ol, oh = inout(reg) oh,
                    px = inout(reg) px, ph = inout(reg) ph, n = inout(reg) n,
                    t0 = out(reg) _, t1 = out(reg) _, t2 = out(reg) _, t3 = out(reg) _,
                    options(nostack, readonly)
                )
            };
            (
                (((eh as u64) << 32) | el as u64) as i64,
                (((oh as u64) << 32) | ol as u64) as i64,
            )
        }
        #[inline]
        #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
        pub fn synth_pairs(l: &[i32], h: &[i32], c: &[i32], n: usize) -> (i64, i64) {
            if n == 0 {
                return (0, 0);
            }
            debug_assert!(l.len() >= n && h.len() >= n && c.len() >= 2 * n);
            let (mut al, mut ah, mut bl, mut bh) = (0u32, 0u32, 0u32, 0u32);
            let mut pl = l.as_ptr();
            let mut ph = h.as_ptr();
            let mut pc = c.as_ptr();
            let mut k = n;
            // SAFETY: reads n words from l and h and 2·n from c, in bounds per the caller.  Two
            // taps an iteration (an odd one first).
            unsafe {
                asm!(
                    "tst {k}, #1",
                    "beq 3f",
                    "ldr {t0}, [{pl}], #4",
                    "ldr {t1}, [{ph}], #4",
                    "ldrd {t2}, {t3}, [{pc}], #8",
                    "sub {t4}, {t0}, {t1}",
                    "add {t0}, {t0}, {t1}",
                    "smlal {al}, {ah}, {t4}, {t2}",
                    "smlal {bl}, {bh}, {t0}, {t3}",
                    "subs {k}, {k}, #1",
                    "beq 4f",
                    "3:",
                    "ldr {t0}, [{pl}], #4",
                    "ldr {t1}, [{ph}], #4",
                    "ldrd {t2}, {t3}, [{pc}], #8",
                    "sub {t4}, {t0}, {t1}",
                    "add {t0}, {t0}, {t1}",
                    "smlal {al}, {ah}, {t4}, {t2}",
                    "smlal {bl}, {bh}, {t0}, {t3}",
                    "ldr {t0}, [{pl}], #4",
                    "ldr {t1}, [{ph}], #4",
                    "ldrd {t2}, {t3}, [{pc}], #8",
                    "sub {t4}, {t0}, {t1}",
                    "add {t0}, {t0}, {t1}",
                    "smlal {al}, {ah}, {t4}, {t2}",
                    "smlal {bl}, {bh}, {t0}, {t3}",
                    "subs {k}, {k}, #2",
                    "bne 3b",
                    "4:",
                    al = inout(reg) al, ah = inout(reg) ah, bl = inout(reg) bl, bh = inout(reg) bh,
                    pl = inout(reg) pl, ph = inout(reg) ph, pc = inout(reg) pc, k = inout(reg) k,
                    t0 = out(reg) _, t1 = out(reg) _, t2 = out(reg) _, t3 = out(reg) _, t4 = out(reg) _,
                    options(nostack, readonly)
                )
            };
            (
                (((ah as u64) << 32) | al as u64) as i64,
                (((bh as u64) << 32) | bl as u64) as i64,
            )
        }
    }

    #[cfg(all(target_arch = "arm", feature = "arm-dsp"))]
    pub use arm::{fir_even_odd, predict_pairs, qadd16, qsub16, sel_nonneg, sel_sign, shr8x2, smlal, smlald, ssat15x2, synth_pairs, update_pairs, update_predict_pairs};
    #[cfg(not(all(target_arch = "arm", feature = "arm-dsp")))]
    pub use portable::{fir_even_odd, predict_pairs, qadd16, qsub16, sel_nonneg, sel_sign, shr8x2, smlal, smlald, ssat15x2, synth_pairs, update_pairs, update_predict_pairs};
    pub use portable::{hi, lo, pack};

    /// On a chip with the DSP extension, check the assembly against the
    /// portable definitions on pseudo-random inputs; `None` elsewhere.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn self_test() -> Option<bool> {
        #[cfg(all(target_arch = "arm", feature = "arm-dsp"))]
        {
            let mut seed = 0x2545_f491u32;
            let mut next = || {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed
            };
            for _ in 0..20_000 {
                let (a, b, c) = (next(), next(), next());
                let acc = ((next() as i64) << 20) - (1 << 51);
                if arm::smlald(acc, a, b) != portable::smlald(acc, a, b)
                    || arm::smlal(acc, a as i32, b as i32) != portable::smlal(acc, a as i32, b as i32)
                    || arm::qsub16(a, b) != portable::qsub16(a, b)
                    || arm::qadd16(a, b) != portable::qadd16(a, b)
                    || arm::shr8x2(a) != portable::shr8x2(a)
                    || arm::ssat15x2(a) != portable::ssat15x2(a)
                    || arm::sel_nonneg(a, b, c) != portable::sel_nonneg(a, b, c)
                    || arm::sel_sign(a, b, c) != portable::sel_sign(a, b, c)
                    || arm::sel_sign(a & 0x0001_FFFF, b, c) != portable::sel_sign(a & 0x0001_FFFF, b, c)
                {
                    return Some(false);
                }
            }
            // the loop kernels on random vectors
            let mut bw = [0u32; 12];
            let mut bw2 = [0u32; 12];
            let mut dh = [0i16; 26];
            let mut xs = [0i32; 24];
            let mut hs = [0i32; 24];
            for _ in 0..200 {
                for v in bw.iter_mut() {
                    *v = next() & 0x3fff_3fff;
                }
                bw2 = bw;
                for v in dh.iter_mut() {
                    *v = (next() >> 16) as i16;
                }
                for v in xs.iter_mut() {
                    *v = (next() >> 4) as i32 - (1 << 27);
                }
                for v in hs.iter_mut() {
                    *v = (next() >> 2) as i32 - (1 << 29);
                }
                let (pos, neg) = (0x001d_001d, 0xffe3_ffe3);
                let off = (next() % 2) as usize;
                let dp = dh.as_ptr().wrapping_add(off);
                if arm::predict_pairs(-5, &bw, dp, 12) != portable::predict_pairs(-5, &bw, dp, 12) {
                    return Some(false);
                }
                // the filter kernels (two pairs / taps an iteration since standard-fast): even
                // counts, odd ones (one first), one
                for n in [12, 11, 8, 4, 3, 1] {
                    if arm::fir_even_odd(&xs, &hs, n) != portable::fir_even_odd(&xs, &hs, n)
                        || arm::synth_pairs(&xs[..n], &xs[12..12 + n], &hs, n) != portable::synth_pairs(&xs[..n], &xs[12..12 + n], &hs, n)
                    {
                        return Some(false);
                    }
                }
                arm::update_pairs(&mut bw, dp, 12, pos, neg);
                portable::update_pairs(&mut bw2, dp, 12, pos, neg);
                if bw != bw2 {
                    return Some(false);
                }
                // the fused full-band kernel, each sign of dq, steps of ±29 or 0 by lane
                let mut sh = [0i16; 26];
                for v in sh.iter_mut() {
                    *v = [29i16, -29, 0][(next() % 3) as usize];
                }
                let sp = sh.as_ptr().wrapping_add((next() % 2) as usize);
                for dir in [1, -1, 0] {
                    // an even count (the two-pair loop), odd ones (the single pair first), one
                    for np in [12, 11, 1] {
                        let r1 = arm::update_predict_pairs(&mut bw, sp, dp, np, dir);
                        let r2 = portable::update_predict_pairs(&mut bw2, sp, dp, np, dir);
                        if r1 != r2 || bw != bw2 {
                            return Some(false);
                        }
                    }
                }
            }
            Some(true)
        }
        #[cfg(not(all(target_arch = "arm", feature = "arm-dsp")))]
        {
            None
        }
    }
}

/// See [`dsp::self_test`].
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
pub fn dsp_self_test() -> Option<bool> {
    dsp::self_test()
}

// ------------------------------------------------------------- band coder

const LOG_STEP_MAX: i32 = -2 * Q16;
const LOG_STEP_MAX_1BIT: i32 = -3 * Q16;
const LMS_MU_F: f32 = 0.004;
/// Quantiser table capacity: 128 (bands up to 8 bits) here, 512 (up to 10 bits) in the second
/// build of this file for the high-rate lab presets (`crate::hq::fx`).
const MAX_LEVELS: usize = super::FX_MAX_LEVELS;
/// Groups over 64 bits (the high-rate build): each channel's codes are packed in a u64 of its
/// own.  A constant, so the shipping build compiles only the one-word path.
const WIDE_GROUPS: bool = MAX_LEVELS > 128;

/// Predictor arithmetic is packed 16-bit: coefficients in Q13 (±4.0) as
/// halfword pairs, the reconstructed-sample and difference histories as
/// 16-bit values (the 24-bit band sample scaled down by 256), so each pair
/// of taps is one `SMLALD` and each pair of coefficient updates a handful
/// of lane-wise instructions.  The precision cost was measured at
/// ≤ 0.1 dB before this was written (the `_fx16` lab variant).  The
/// difference history is a mirrored ring of halfwords: every value is
/// written at `pos` and `pos + MAX_ORDER`, so the newest `n` are the
/// contiguous halfwords `d[pos..pos + n]`, read as pairs (unaligned word
/// reads, which the M33 does natively).
const RING: usize = 2 * MAX_ORDER;
const PAIRS: usize = MAX_ORDER / 2;
/// One sample-unit (2^-23 of full scale) history value is 1/256 of a halfword.
const HIST_SHIFT: u32 = 8;
/// Coefficients are Q13; a product with a history value is pred·2^13/2^8 = pred·32.
const PRED_SHIFT: u32 = 13 - HIST_SHIFT;
const Q13: i32 = 1 << 13;

#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn to_hist(v: i32) -> i32 {
    ((v + (1 << (HIST_SHIFT - 1))) >> HIST_SHIFT).clamp(-32768, 32767)
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(PartialEq, Debug))] // the stereo switch's equivalence test
pub struct BandCoderFx {
    bits: u8,
    zeros: u8, // even
    levels: i32,
    floor: i32, // Q16
    attack: i32, // Q16
    zero_mu2: u32,       // ±zero_mu in Q13, both lanes
    zero_mu2_neg: u32,
    step_leak_shift: u8, // leak fraction is 2^-shift (Leaks::step must be one over a power of two)
    /// The pole leak as 1 - 2^-shift; 0: the default 1 - 2^-7 + 2^-9 (see [`leak_pole`]).
    pole_leak_shift: u8,
    /// The limit on |a2|, Q13 (0.75 unless set: `sbadpcm::Config::pole_a2_max`).
    a2_max: i32,
    /// Cell boundaries in the |residual| / (levels·step) domain, Q30, index b = 1..levels−1.
    thresh: [i32; MAX_LEVELS],
    /// Cell centres, same domain, index m = 0..levels−1.
    centre: [i32; MAX_LEVELS],
    /// Jayant log-multipliers by magnitude index, Q16, already × adapt.
    lm: [i32; MAX_LEVELS],
    lm_same_sign: i32, // 1-bit bands
    lm_diff_sign: i32,
    top_run: u8,
    last_sign: i8,
    log_step: i32,   // Q16
    a: u32,          // poles (a0 lo, a1 hi), Q13
    x: u32,          // reconstructed history (x0 lo = newest, x1 hi), 16-bit
    b: [u32; PAIRS], // zeros, Q13, pairs (even index in the low lane)
    d: [i16; RING],  // reconstructed-difference history, mirrored ring, d[dpos] newest
    dpos: usize,
}

#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn q13(x: f32) -> i32 {
    (x * Q13 as f32 + if x >= 0.0 { 0.5 } else { -0.5 }) as i32
}

/// Pole leak on a Q13 scalar: 1 − 2^−7 + 2^−9 = 0.9902 (the float codec's 0.99).
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn leak_pole(v: i32) -> i32 {
    v - (v >> 7) + (v >> 9)
}

/// What a [`BandCoderFx`] changes as it codes (the quantiser tables are fixed): enough to put
/// a decoder back where it was (D49 streaming).
#[derive(Clone, Copy)]
pub struct BandState {
    top_run: u8,
    last_sign: i8,
    log_step: i32,
    a: u32,
    x: u32,
    b: [u32; PAIRS],
    d: [i16; RING],
    dpos: usize,
}

impl BandCoderFx {
    fn state_into(&self, s: &mut BandState) {
        s.top_run = self.top_run;
        s.last_sign = self.last_sign;
        s.log_step = self.log_step;
        s.a = self.a;
        s.x = self.x;
        s.b = self.b;
        s.d = self.d;
        s.dpos = self.dpos;
    }
    fn state(&self) -> BandState {
        BandState { top_run: self.top_run, last_sign: self.last_sign, log_step: self.log_step, a: self.a, x: self.x, b: self.b, d: self.d, dpos: self.dpos }
    }
    fn set_state(&mut self, s: &BandState) {
        self.top_run = s.top_run;
        self.last_sign = s.last_sign;
        self.log_step = s.log_step;
        self.a = s.a;
        self.x = s.x;
        self.b = s.b;
        self.d = s.d;
        self.dpos = s.dpos;
    }
}

/// A decoder's state, saved and put back: a pack copies it at a streamed block's start and
/// restores it when the block's check changed a group already decoded (D49).  Only what the
/// decoder changes, not the tables or the encoder's half: a few hundred bytes to ~2 KB,
/// where a copy of the whole codec was 8.5-18.8 KB and ~90 us on the RP2350 (2026-10-01).
pub trait DecoderSnapshot {
    type State: Copy;
    fn save_decoder(&self) -> Self::State;
    /// The same into an existing state, written in place.
    fn save_decoder_into(&self, s: &mut Self::State);
    fn restore_decoder(&mut self, s: &Self::State);
}

impl BandCoderFx {
    /// Same parameters as [`crate::adpcm::BandCoder::with_all4`].  The pole
    /// and zero leaks are fixed shifts (0.9902 and 1 − 2^−8 = 0.9961);
    /// `leaks.step` must be one over a power of two; `order − 2` (the zero
    /// count) is rounded up to even.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn new(
        bits: u8,
        order: u8,
        adapt: f32,
        shrink: f32,
        grow: f32,
        floor: f32,
        mu: f32,
        attack: f32,
        leaks: Leaks,
    ) -> Self {
        let order = order.clamp(2, (MAX_ORDER + 2) as u8);
        let zeros = ((order - 2) + 1) & !1;
        let levels = if bits == 0 { 0 } else { 1i32 << (bits - 1) }; // 0: an unused band (mono presets' channel B)
        let l = levels as f32;
        let mut thresh = [0i32; MAX_LEVELS];
        let mut centre = [0i32; MAX_LEVELS];
        let mut lm = [0i32; MAX_LEVELS];
        // µ-law companding: y = log2(1 + µ|x|) / log2(1 + µ); cell b of the
        // mid-rise quantiser covers y in [b/l, (b+1)/l); its centre is (b+0.5)/l.
        let expand = |y: f32| -> f32 {
            if mu <= 0.0 {
                y
            } else {
                (exp2f(y * log2f(1.0 + mu)) - 1.0) / mu
            }
        };
        for b in 1..levels as usize {
            thresh[b] = q30(expand(b as f32 / l).min(1.0));
        }
        for m in 0..levels as usize {
            centre[m] = q30(expand((m as f32 + 0.5) / l).min(1.0));
        }
        for m in 0..levels as usize {
            let v = if levels == 2 {
                if m == 0 {
                    -0.152
                } else {
                    1.0
                }
            } else {
                let mf = m as f32;
                let s_th = shrink * l;
                let g_th = grow * l;
                if mf < s_th {
                    -0.152
                } else if mf >= g_th {
                    let span = (l - g_th).max(1.0);
                    log2f(1.0 + 1.5 * (mf - g_th + 1.0) / span)
                } else {
                    0.0
                }
            };
            lm[m] = q16(v * adapt);
        }
        let mut shift = 0u8;
        while shift < 15 && (1.0 / (1u32 << (shift + 1)) as f32) >= leaks.step {
            shift += 1;
        }
        let zm = q13(leaks.zero_mu).max(1);
        BandCoderFx {
            bits,
            zeros,
            levels,
            floor: q16(floor),
            attack: q16(attack),
            zero_mu2: dsp::pack(zm, zm),
            zero_mu2_neg: dsp::pack(-zm, -zm),
            step_leak_shift: shift,
            pole_leak_shift: 0,
            a2_max: q13(0.75),
            thresh,
            centre,
            lm,
            lm_same_sign: q16(0.263 * adapt),
            lm_diff_sign: q16(-0.322 * adapt),
            top_run: 0,
            last_sign: 0,
            log_step: q16(floor),
            a: 0,
            x: 0,
            b: [0; PAIRS],
            d: [0; RING],
            dpos: 0,
        }
    }

    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    /// A pole leak of its own (`sbadpcm::Config::pole_leaks`): 0 keeps the default, any other
    /// leak becomes 1 - 2^-s with s rounded.
    pub fn with_pole_leak(mut self, leak: f32) -> Self {
        if leak > 0.0 && leak < 1.0 {
            self.pole_leak_shift = (-log2f(1.0 - leak) + 0.5) as u8;
        }
        self
    }
    /// A limit of its own on |a2| (`sbadpcm::Config::pole_a2_max`): 0 keeps 0.75.
    pub fn with_a2_max(mut self, a2_max: f32) -> Self {
        if a2_max > 0.0 && a2_max < 1.0 {
            self.a2_max = q13(a2_max);
        }
        self
    }
    /// log2 of the step size, Q16, and its floor (resync).
    pub fn log_step_q16(&self) -> i32 {
        self.log_step
    }
    pub fn floor_q16(&self) -> i32 {
        self.floor
    }
    /// Set the step (resync), within the floor and the band's ceiling.
    pub fn set_log_step_q16(&mut self, v: i32) {
        let max = if self.bits == 1 { LOG_STEP_MAX_1BIT } else { LOG_STEP_MAX };
        self.log_step = v.clamp(self.floor, max);
    }
    pub fn bits(&self) -> u8 {
        self.bits
    }

    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn reset(&mut self) {
        self.top_run = 0;
        self.last_sign = 0;
        self.log_step = self.floor;
        self.a = 0;
        self.x = 0;
        self.b = [0; PAIRS];
        self.d = [0; RING];
        self.dpos = 0;
    }

    /// Step in sample units (full scale 2^23), from the Q16 log2 step.
    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn step_samples(&self) -> i32 {
        // 2^log_step · 2^23 = (2^log_step · 2^30) >> 7
        (exp2_q16_to_q30(self.log_step) >> 7) as i32
    }

    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn push_d(&mut self, v: i16) {
        self.dpos = if self.dpos == 0 { MAX_ORDER - 1 } else { self.dpos - 1 };
        self.d[self.dpos] = v;
        self.d[self.dpos + MAX_ORDER] = v;
    }

    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn predict(&self) -> i32 {
        let acc = dsp::smlald(0, self.a, self.x);
        let np = self.zeros as usize / 2;
        // SAFETY of the kernel's reads: dpos + zeros ≤ MAX_ORDER - 1 + MAX_ORDER < RING.
        let acc = dsp::predict_pairs(acc, &self.b, unsafe { self.d.as_ptr().add(self.dpos) }, np);
        (acc >> PRED_SHIFT) as i32
    }

    // always inlined: out of line (LLVM's choice in every RT1176 bench image, and in the probe
    // image once it also called the decoder) it cost ~0.8k cycles a stereo mix-block on the M7
    // for ~190 more instructions (RT1176 CAPACITY.md §8)
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn update(&mut self, pred: i32, code_mag: i32, residual_sign: i32, recon: i32) {
        let dq = recon.wrapping_sub(pred);
        // poles: sign-sign LMS with leakage, clamped to the stability triangle (scalar, two taps)
        let (x0, x1) = (dsp::lo(self.x), dsp::hi(self.x));
        // sign-sign: a zero history value moves nothing (counting it positive drifted every
        // coefficient one way in quiet passages, where steps below the 256-count history
        // resolution leave the history at zero: soft onsets came out as loud bursts, 2026-10-02)
        let s0: i32 = x0.signum();
        let s1: i32 = x1.signum();
        let mu = q13(LMS_MU_F);
        let (l0, l1) = if self.pole_leak_shift == 0 {
            (leak_pole(dsp::lo(self.a)), leak_pole(dsp::hi(self.a)))
        } else {
            let s = self.pole_leak_shift;
            (dsp::lo(self.a) - (dsp::lo(self.a) >> s), dsp::hi(self.a) - (dsp::hi(self.a) >> s))
        };
        let a0 = l0 + mu * residual_sign * s0;
        let a1 = l1 + mu * residual_sign * s1;
        let a1 = a1.clamp(-self.a2_max, self.a2_max);
        let lim = q13(1.0 - 0.0625) - a1;
        let a0 = a0.clamp(-q13(1.9), q13(1.9)).clamp(-lim, lim);
        self.a = dsp::pack(a0, a1);
        // zeros: per pair, leak (b − b>>8) then ±zero_mu by the sign of d[i]·dq, saturate to ±2.0
        // (and an exact-zero dq, common in silence, moves none of them)
        let (pos, neg) = if dq > 0 {
            (self.zero_mu2, self.zero_mu2_neg)
        } else if dq < 0 {
            (self.zero_mu2_neg, self.zero_mu2)
        } else {
            (0, 0)
        };
        let np = self.zeros as usize / 2;
        let dptr = unsafe { self.d.as_ptr().add(self.dpos) };
        dsp::update_pairs(&mut self.b, dptr, np, pos, neg);
        self.push_d(to_hist(dq) as i16);
        self.x = dsp::pack(to_hist(recon), x0);
        // step: leaky log-domain Jayant
        let mut lm = if self.levels == 1 {
            if residual_sign as i8 == self.last_sign {
                self.lm_same_sign
            } else {
                self.lm_diff_sign
            }
        } else {
            self.lm[code_mag as usize]
        };
        if self.bits > 1 && code_mag == self.levels - 1 {
            lm += self.attack * self.top_run as i32;
            if self.top_run < 4 {
                self.top_run += 1;
            }
        } else {
            self.top_run = 0;
        }
        self.last_sign = residual_sign as i8;
        let max = if self.bits == 1 { LOG_STEP_MAX_1BIT } else { LOG_STEP_MAX };
        let ls = self.log_step;
        let leaked = ls + ((self.floor - ls) >> self.step_leak_shift);
        self.log_step = (leaked + lm).clamp(self.floor, max);
    }

    /// Magnitude index of |e| against the cell boundaries scaled by k = levels·step.
    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn quantise_mag(&self, e_abs: i64, k: i32) -> i32 {
        let l = self.levels as usize;
        if l == 1 {
            return 0;
        }
        // thresholds thresh[1..l] are increasing; find the largest b with e_abs ≥ thresh[b]·k
        // thresh·k >> 30 as the high word of the 64-bit product shifted by 2: one
        // SMULL and no 64-bit shift (the two low bits dropped are below 2^-21 FS)
        let e_hi = (e_abs >> 2).min(i32::MAX as i64) as i32;
        let (mut lo, mut hi) = (0usize, l); // answer in [lo, hi)
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            let t = ((self.thresh[mid] as i64 * k as i64) >> 32) as i32;
            if e_hi >= t {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo as i32
    }

    /// Encode one band sample (24-bit scale).  Returns the `bits`-wide code.
    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn encode(&mut self, sample: i32) -> u32 {
        self.encode_recon(sample).0
    }

    /// [`Self::encode`], also returning the reconstruction the decoder will produce (what an
    /// encoder-side noise shaper needs).
    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
    pub fn encode_recon(&mut self, sample: i32) -> (u32, i32) {
        let pred = self.predict();
        let k = self.levels * self.step_samples(); // ≤ 128 · 2^21
        let e = sample as i64 - pred as i64;
        let (sign, e_abs) = if e >= 0 { (1i32, e) } else { (-1i32, -e) };
        let mag = self.quantise_mag(e_abs, k);
        let res = ((self.centre[mag as usize] as i64 * k as i64) >> 30) as i32;
        let recon = pred.wrapping_add(sign * res);
        let q = if sign > 0 { mag } else { -mag - 1 };
        let code = (q & ((1 << self.bits) - 1)) as u32;
        self.update(pred, mag, sign, recon);
        (code, recon)
    }

    /// The quantiser's range, levels·step, in sample units (lab: the noise shaper's bound).
    #[inline]
    pub fn range(&self) -> i32 {
        self.levels * self.step_samples()
    }

    /// Decode one code to a band sample.
    #[inline]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn decode(&mut self, code: u32) -> i32 {
        let shift = 32 - self.bits as u32;
        let q = ((code << shift) as i32) >> shift;
        let pred = self.predict();
        let k = self.levels * self.step_samples();
        let (sign, mag) = if q >= 0 { (1, q) } else { (-1, -q - 1) };
        let res = ((self.centre[mag as usize] as i64 * k as i64) >> 30) as i32;
        let recon = pred.wrapping_add(sign * res);
        self.update(pred, mag, sign, recon);
        recon
    }

    /// Decoder-side concealment for the full-band codec ([`FullbandAdpcmFx`], one coder on
    /// the whole signal): a slightly decayed prediction, histories kept consistent, step held
    /// (see the float version).  The sub-band codec does not use it: it freezes on a loss
    /// ([`SubbandAdpcmFx`]'s `conceal`).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn conceal(&mut self) -> i32 {
        let pred = self.predict();
        let out = ((pred as i64 * 65_405) >> 16) as i32; // × 0.998 (see the float version)
        self.push_d(to_hist(out.wrapping_sub(pred)) as i16);
        self.x = dsp::pack(to_hist(out), dsp::lo(self.x));
        out
    }

    /// Last reconstructed sample, in the 16-bit history scale × 256.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn last(&self) -> i32 {
        dsp::lo(self.x) << HIST_SHIFT
    }

    /// Re-point at `wa·A + wb·B` with weights in half units (`wa2 = 2·wa`,
    /// each of −2, −1, 0, 1, 2), the exact linear transform the stereo
    /// domain switch needs.  See [`crate::adpcm::BandCoder::combine`].
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn combine(&mut self, a: &Self, wa2: i32, b: &Self, wb2: i32) {
        debug_assert!(a.dpos == b.dpos);
        let dom = if wb2.abs() > wa2.abs() { b } else { a };
        let mix = |p: i32, q: i32| -> i32 { ((wa2 * p + wb2 * q) >> 1).clamp(-32768, 32767) };
        self.x = dsp::pack(mix(dsp::lo(a.x), dsp::lo(b.x)), mix(dsp::hi(a.x), dsp::hi(b.x)));
        for i in 0..RING {
            self.d[i] = mix(a.d[i] as i32, b.d[i] as i32) as i16;
        }
        self.dpos = a.dpos;
        self.a = dom.a;
        self.b = dom.b;
        let max = if self.bits == 1 { LOG_STEP_MAX_1BIT } else { LOG_STEP_MAX };
        let sa = exp2_q16_to_q30(a.log_step) as u64;
        let sb = exp2_q16_to_q30(b.log_step) as u64;
        let step2 = wa2.unsigned_abs() as u64 * sa + wb2.unsigned_abs() as u64 * sb; // 2·step, Q30
        let floor2 = 2 * exp2_q16_to_q30(self.floor) as u64;
        let v = step2.max(floor2).min(u32::MAX as u64) as u32;
        self.log_step = (log2_q30_to_q16(v) - Q16).clamp(self.floor, max);
        self.last_sign = dom.last_sign;
        self.top_run = 0;
    }

    /// [`Self::combine`] on both coders of a pair at once, in place: `a` becomes
    /// `combine(a, t[0][0], b, t[0][1])` and `b` becomes `combine(a, t[1][0], b, t[1][1])` of
    /// the old pair, the same function bit for bit with no copy of either coder (see
    /// [`ChannelFx::switch_pair`]).  Every element of the histories is read once, before
    /// either output is written.
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn switch_pair(a: &mut Self, b: &mut Self, t: [[i32; 2]; 2]) {
        debug_assert!(a.dpos == b.dpos);
        let (ax, bx) = (a.x, b.x);
        let (lo, hi) = ((dsp::lo(ax), dsp::lo(bx)), (dsp::hi(ax), dsp::hi(bx)));
        a.x = dsp::pack(mix_hist(t[0], lo.0, lo.1), mix_hist(t[0], hi.0, hi.1));
        b.x = dsp::pack(mix_hist(t[1], lo.0, lo.1), mix_hist(t[1], hi.0, hi.1));
        mix_hist_pair_in_place(&mut a.d, &mut b.d, t);
        b.dpos = a.dpos;
        // the predictor and the last sign come from the heavier input (combine's `dom`)
        match (t[0][1].abs() > t[0][0].abs(), t[1][1].abs() > t[1][0].abs()) {
            (false, true) => {}
            (true, false) => {
                core::mem::swap(&mut a.a, &mut b.a);
                core::mem::swap(&mut a.b, &mut b.b);
                core::mem::swap(&mut a.last_sign, &mut b.last_sign);
            }
            (false, false) => {
                b.a = a.a;
                b.b = a.b;
                b.last_sign = a.last_sign;
            }
            (true, true) => {
                a.a = b.a;
                a.b = b.b;
                a.last_sign = b.last_sign;
            }
        }
        let (la, lb) = (a.log_step, b.log_step);
        a.log_step = a.combined_log_step(la, t[0][0], lb, t[0][1]);
        b.log_step = b.combined_log_step(la, t[1][0], lb, t[1][1]);
        a.top_run = 0;
        b.top_run = 0;
    }

    /// [`Self::combine`]'s step: `log2(|wa2|·2^la + |wb2|·2^lb)` (the weights in half units),
    /// held to this coder's floor and ceiling.  A zero weight's 2^x is not computed (it is
    /// multiplied by 0 in combine).
    #[inline(never)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn combined_log_step(&self, la: i32, wa2: i32, lb: i32, wb2: i32) -> i32 {
        let max = if self.bits == 1 { LOG_STEP_MAX_1BIT } else { LOG_STEP_MAX };
        let term = |w: i32, l: i32| if w == 0 { 0 } else { w.unsigned_abs() as u64 * exp2_q16_to_q30(l) as u64 };
        let step2 = term(wa2, la) + term(wb2, lb); // 2·step, Q30
        let floor2 = 2 * exp2_q16_to_q30(self.floor) as u64;
        let v = step2.max(floor2).min(u32::MAX as u64) as u32;
        (log2_q30_to_q16(v) - Q16).clamp(self.floor, max)
    }
}

// ------------------------------------------------------------- QMF

// ------------------------------------------------------------- the running band coder

/// [`exp2_q16_to_q30`] in 32-bit arithmetic, the same value for every input (an exhaustive test):
/// the interpolation's product is below 2^32 ((hi − lo) < 2^23, r < 2^8) and the sum ≤ 2^31,
/// so the M7/M33 does it in a MUL instead of a 64-bit multiply and shifts.
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
fn exp2_q16_to_q30_u32(x: i32) -> u32 {
    let x = x.clamp(-31 * Q16, 0);
    let n = ((-x) + (Q16 - 1)) >> 16; // 0..=31
    let f = x + (n << 16); // 0..2^16
    let k = ((f >> 8) & 0xFF) as usize; // the mask is a no-op: it lets k + 1 ≤ 256 go unchecked
    let r = (f & 255) as u32;
    let lo = EXP2_TAB[k];
    let hi = EXP2_TAB[k + 1];
    (lo + (((hi - lo) * r) >> 8)) >> n
}

#[cfg(test)]
pub(crate) fn exp2_u32_for_test(x: i32) -> u32 {
    exp2_q16_to_q30_u32(x)
}

/// The largest `b` in `[0, 2·half)` with `e_hi ≥ t(b)` (`t(0)` taken as −∞), `t` increasing: a
/// bisection a bit at a time, high bit first.  For a power-of-two interval it probes exactly
/// what [`BandCoderFx::quantise_mag`]'s `(lo + hi) / 2` bisection probes; `half` a constant at
/// every call, so the steps unroll.
#[inline(always)]
fn bisect(e_hi: i32, mut half: usize, t: impl Fn(usize) -> i32) -> usize {
    let mut lo = 0usize;
    while half > 0 {
        if e_hi >= t(lo + half) {
            lo += half;
        }
        half >>= 1;
    }
    lo
}

/// [`BandCoderFx`] as the codecs run it (the sub-band codec's band coders since `standard-fast`,
/// the full-band `direct` codec's since `direct-fast`, 2026-10-16): the same coder bit for bit
/// (`fx_subband_ref` and `fx_direct_ref` hold it to the code as it was), with two things carried
/// from one sample to the next so its zeros cost one pass a sample, not two:
///
/// * `s`: per history value, the step its zero coefficient takes, sign(d)·zero_mu, in the same
///   mirrored ring as `d` (the sign-sign update's per-pair sign selection, done once when the
///   value is pushed instead of for every pair every sample);
/// * `zsum`: Σ b·d over the zero pairs at the current position, the next prediction's zero
///   part, computed in the same pass that updates b (the update needs b and the old history,
///   the next prediction the new b and the new history: one load and one store of b per pair).
///
/// The prediction is then `zsum` plus the two poles, the same i64 sum in another order (no term
/// overflows: |b| ≤ 2^14, |d| ≤ 2^15, 24 taps).  Both are derived state: whatever writes the
/// coder's histories or coefficients in bulk ([`Self::set_state`], [`Self::reset`], the stereo
/// domain switch [`Self::switch_pair`], a concealment) recomputes them.  `BandState` (the
/// decoder snapshot) is unchanged.  Read access to the coder ([`BandCoderFx`]) is by `Deref`;
/// nothing outside this type writes it.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(PartialEq, Debug))]
pub struct FastBandFx {
    c: BandCoderFx,
    s: [i16; RING],
    zsum: i64,
}

impl core::ops::Deref for FastBandFx {
    type Target = BandCoderFx;
    #[inline(always)]
    fn deref(&self) -> &BandCoderFx {
        &self.c
    }
}

impl FastBandFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
    fn new(c: BandCoderFx) -> Self {
        // the kernel subtracts the step for a negative dq: no lane may be −32768
        debug_assert!(dsp::lo(c.zero_mu2) > -32768 && dsp::lo(c.zero_mu2_neg) > -32768);
        let mut f = FastBandFx { c, s: [0; RING], zsum: 0 };
        f.refresh();
        f
    }
    /// The step a zero coefficient takes for history value `v` when dq > 0: the lane
    /// [`dsp::sel_sign`] picks (`zero_mu2` where v > 0, `zero_mu2_neg` where v < 0, 0 at 0).
    #[inline(always)]
    fn step_of(&self, v: i16) -> i16 {
        if v > 0 {
            dsp::lo(self.c.zero_mu2) as i16
        } else if v < 0 {
            dsp::lo(self.c.zero_mu2_neg) as i16
        } else {
            0
        }
    }
    /// `s` and `zsum` from the coder's histories and coefficients.  `s` a pair at a time with
    /// [`dsp::sel_sign`]: `zero_mu2` where the value is > 0, `zero_mu2_neg` where < 0, their
    /// (saturating) sum 0 at 0, as the step [`Self::update`] gives a value it pushes.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
    fn refresh(&mut self) {
        let (pos, neg) = (self.c.zero_mu2, self.c.zero_mu2_neg);
        for i in 0..RING / 2 {
            // SAFETY: 2i + 1 < RING in both rings (unaligned halfword pairs)
            unsafe {
                let d = core::ptr::read_unaligned(self.c.d.as_ptr().add(2 * i) as *const u32);
                core::ptr::write_unaligned(self.s.as_mut_ptr().add(2 * i) as *mut u32, dsp::sel_sign(d, pos, neg));
            }
        }
        let np = self.c.zeros as usize / 2;
        // SAFETY: dpos + zeros ≤ MAX_ORDER - 1 + MAX_ORDER < RING
        self.zsum = dsp::predict_pairs(0, &self.c.b, unsafe { self.c.d.as_ptr().add(self.c.dpos) }, np);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
    pub fn reset(&mut self) {
        self.c.reset();
        self.s = [0; RING];
        self.zsum = 0;
    }
    fn state(&self) -> BandState {
        self.c.state()
    }
    fn state_into(&self, s: &mut BandState) {
        self.c.state_into(s)
    }
    fn set_state(&mut self, s: &BandState) {
        self.c.set_state(s);
        self.refresh();
    }
    /// [`BandCoderFx::set_log_step_q16`] (the step is not derived state).
    pub fn set_log_step_q16(&mut self, v: i32) {
        self.c.set_log_step_q16(v);
    }
    /// [`BandCoderFx::switch_pair`] (the stereo domain switch) on the coders.  The caller then
    /// rebuilds the derived state ([`Self::refresh`]) of each coder that codes; a 0-bit one is
    /// reset instead (see [`ChannelFx::switch_pair`]).
    #[inline(always)]
    fn switch_pair(a: &mut Self, b: &mut Self, t: [[i32; 2]; 2]) {
        BandCoderFx::switch_pair(&mut a.c, &mut b.c, t);
    }

    /// [`BandCoderFx::predict`]: the cached zero part plus the poles.
    #[inline(always)]
    fn predict(&self) -> i32 {
        (dsp::smlald(self.zsum, self.c.a, self.c.x) >> PRED_SHIFT) as i32
    }
    /// levels · step, as [`BandCoderFx::encode_recon`] computes it.
    #[inline(always)]
    fn range(&self) -> i32 {
        self.c.levels * (exp2_q16_to_q30_u32(self.c.log_step) >> 7) as i32
    }
    /// [`BandCoderFx::quantise_mag`] for an |e| below 2^32: the same bisection (levels is a power
    /// of two, so its interval halves exactly), unrolled for each level count, without the
    /// 64-bit compare.
    #[inline(always)]
    fn quantise_mag(&self, e_abs: u32, k: i32) -> i32 {
        // (e_abs >> 2) < 2^30: the original's i64 value, whose min with i32::MAX never bites
        let e_hi = (e_abs >> 2) as i32;
        let t = |i: usize| ((self.c.thresh[i & (MAX_LEVELS - 1)] as i64 * k as i64) >> 32) as i32;
        (match self.c.levels {
            8 => bisect(e_hi, 4, t), // 4-bit codes: every shipping `direct` preset, sub-band band 2
            128 => bisect(e_hi, 64, t),
            32 => bisect(e_hi, 16, t),
            16 => bisect(e_hi, 8, t),
            64 => bisect(e_hi, 32, t),
            4 => bisect(e_hi, 2, t),
            2 => bisect(e_hi, 1, t),
            // 0- and 1-level coders: magnitude 0, as the original; any other count (none: levels
            // is 2^(bits − 1)) by the loop
            l => bisect(e_hi, l as usize / 2, t),
        }) as i32
    }

    /// [`BandCoderFx::encode`], bit for bit.
    #[inline(always)]
    pub fn encode(&mut self, sample: i32) -> u32 {
        self.encode_recon(sample).0
    }

    /// [`BandCoderFx::encode_recon`], bit for bit, for any i32 `sample`: the residual's magnitude
    /// is taken in 32 bits (|prediction| < 2^29: 24 zeros ≤ 2^14 · 2^15 and two poles ≤ 2^14 ·
    /// 2^15, over 2^5; so |sample − prediction| < 2^31 + 2^29 fits a u32), where the original
    /// took the residual in i64.
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
    pub fn encode_recon(&mut self, sample: i32) -> (u32, i32) {
        self.encode_recon_with::<false>(sample)
    }

    /// [`Self::encode_recon`] for a 4-bit coder (8 levels: the `direct` presets'), the
    /// quantiser's bisection without the level-count dispatch.
    #[inline(always)]
    fn encode_recon_4bit(&mut self, sample: i32) -> (u32, i32) {
        debug_assert!(self.c.levels == 8);
        self.encode_recon_with::<true>(sample)
    }

    /// `FOUR_BIT`: the coder has 8 levels (see [`Self::encode_recon_4bit`]).
    #[inline(always)]
    fn encode_recon_with<const FOUR_BIT: bool>(&mut self, sample: i32) -> (u32, i32) {
        let pred = self.predict();
        let k = self.range();
        let e = sample.wrapping_sub(pred) as u32; // the residual mod 2^32
        let (sign, e_abs) = if sample >= pred { (1i32, e) } else { (-1i32, e.wrapping_neg()) };
        let mag = if FOUR_BIT {
            let t = |i: usize| ((self.c.thresh[i & (MAX_LEVELS - 1)] as i64 * k as i64) >> 32) as i32;
            bisect((e_abs >> 2) as i32, 4, t) as i32
        } else {
            self.quantise_mag(e_abs, k)
        };
        let res = (dsp::smlal(0, self.c.centre[mag as usize & (MAX_LEVELS - 1)], k) >> 30) as i32;
        let recon = pred.wrapping_add(sign * res);
        let q = if sign > 0 { mag } else { -mag - 1 };
        let code = (q & ((1 << self.c.bits) - 1)) as u32;
        self.update(mag, sign, sign * res, recon);
        (code, recon)
    }

    /// [`BandCoderFx::decode`], bit for bit.
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
    pub fn decode(&mut self, code: u32) -> i32 {
        let shift = 32 - self.c.bits as u32;
        let q = ((code << shift) as i32) >> shift;
        let pred = self.predict();
        let k = self.range();
        let (sign, mag) = if q >= 0 { (1, q) } else { (-1, -q - 1) };
        let res = (dsp::smlal(0, self.c.centre[mag as usize & (MAX_LEVELS - 1)], k) >> 30) as i32;
        let recon = pred.wrapping_add(sign * res);
        self.update(mag, sign, sign * res, recon);
        recon
    }

    /// [`BandCoderFx::conceal`]: the prediction decayed, the histories pushed, b unchanged; the
    /// cached zero part recomputed for the moved history.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
    fn conceal(&mut self) -> i32 {
        let pred = self.predict();
        let out = ((pred as i64 * 65_405) >> 16) as i32; // × 0.998 (see the float version)
        let v = to_hist(out.wrapping_sub(pred)) as i16;
        self.c.push_d(v);
        let st = self.step_of(v);
        self.s[self.c.dpos] = st;
        self.s[self.c.dpos + MAX_ORDER] = st;
        self.c.x = dsp::pack(to_hist(out), dsp::lo(self.c.x));
        let np = self.c.zeros as usize / 2;
        // SAFETY: as in refresh
        self.zsum = dsp::predict_pairs(0, &self.c.b, unsafe { self.c.d.as_ptr().add(self.c.dpos) }, np);
        out
    }

    /// [`BandCoderFx::update`] with dq = recon − pred given (= sign·res exactly, wrapping or
    /// not), the zeros' update fused with the next prediction's zero sum.
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
    fn update(&mut self, code_mag: i32, residual_sign: i32, dq: i32, recon: i32) {
        let c = &mut self.c;
        // poles: as BandCoderFx::update
        let (x0, x1) = (dsp::lo(c.x), dsp::hi(c.x));
        let s0: i32 = x0.signum();
        let s1: i32 = x1.signum();
        let mu = q13(LMS_MU_F);
        let (l0, l1) = if c.pole_leak_shift == 0 {
            (leak_pole(dsp::lo(c.a)), leak_pole(dsp::hi(c.a)))
        } else {
            let s = c.pole_leak_shift;
            (dsp::lo(c.a) - (dsp::lo(c.a) >> s), dsp::hi(c.a) - (dsp::hi(c.a) >> s))
        };
        let a0 = l0 + mu * residual_sign * s0;
        let a1 = l1 + mu * residual_sign * s1;
        // the clamps as max/min: the same values (each lower bound ≤ its upper bound: a2_max ≥ 0,
        // and lim = 0.9375 − a1 > 0 for |a1| ≤ a2_max < 0.9375), without clamp's panic check
        let a1 = a1.max(-c.a2_max).min(c.a2_max);
        let lim = q13(1.0 - 0.0625) - a1;
        let a0 = a0.max(-q13(1.9)).min(q13(1.9)).max(-lim).min(lim);
        c.a = dsp::pack(a0, a1);
        // zeros: push the new difference (dpos moves to it), then per pair update b by the steps
        // of the history before it (s at dpos + 1: the old position) and sum b · the history
        // with it (d at dpos), then the new value's step
        let v = to_hist(dq) as i16;
        let p = if c.dpos == 0 { MAX_ORDER - 1 } else { c.dpos - 1 };
        c.dpos = p;
        // SAFETY: p < MAX_ORDER, RING = 2 · MAX_ORDER (push_d without its bounds checks)
        unsafe {
            *c.d.get_unchecked_mut(p) = v;
            *c.d.get_unchecked_mut(p + MAX_ORDER) = v;
        }
        let np = c.zeros as usize / 2;
        // SAFETY: p + 1 + 2·np − 1 ≤ MAX_ORDER − 1 + MAX_ORDER < RING (s), p + 2·np − 1 < RING (d)
        self.zsum = unsafe { dsp::update_predict_pairs(&mut c.b, self.s.as_ptr().add(p + 1), c.d.as_ptr().add(p), np, dq.signum()) };
        let st = if v > 0 {
            dsp::lo(c.zero_mu2) as i16
        } else if v < 0 {
            dsp::lo(c.zero_mu2_neg) as i16
        } else {
            0
        };
        // SAFETY: p < MAX_ORDER (push_d)
        unsafe {
            *self.s.get_unchecked_mut(p) = st;
            *self.s.get_unchecked_mut(p + MAX_ORDER) = st;
        }
        c.x = dsp::pack(to_hist(recon), x0);
        // step: as BandCoderFx::update
        let mut lm = if c.levels == 1 {
            if residual_sign as i8 == c.last_sign {
                c.lm_same_sign
            } else {
                c.lm_diff_sign
            }
        } else {
            c.lm[code_mag as usize & (MAX_LEVELS - 1)]
        };
        if c.bits > 1 && code_mag == c.levels - 1 {
            lm += c.attack * c.top_run as i32;
            if c.top_run < 4 {
                c.top_run += 1;
            }
        } else {
            c.top_run = 0;
        }
        c.last_sign = residual_sign as i8;
        let max = if c.bits == 1 { LOG_STEP_MAX_1BIT } else { LOG_STEP_MAX };
        let ls = c.log_step;
        let leaked = ls + ((c.floor - ls) >> c.step_leak_shift);
        // floor ≤ max (floor ≤ −2: the presets' −14; set_log_step clamps the same way)
        c.log_step = (leaked + lm).max(c.floor).min(max);
    }
}

const MAX_TAPS: usize = 32;
const TAP_RING: usize = 2 * MAX_TAPS;

#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn coefs(taps: Taps) -> [i32; MAX_TAPS] {
    let mut c = [0i32; MAX_TAPS];
    let src: &[f32] = match taps {
        Taps::T8 => &H8,
        Taps::T16 => &H16,
        Taps::T24 => &H24,
        Taps::T32 => &H32,
        Taps::L32D9 => &L32D9,
        Taps::L32D7 => &L32D7,
        Taps::L32D5 => &L32D5,
        // the trees build each stage from its own prototype (Taps::stage1 / stage2)
        Taps::M16x8 | Taps::M16xD9 => &H16,
    };
    for (i, v) in src.iter().enumerate() {
        c[i] = q30(*v);
    }
    c
}

#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq, Debug))] // the stereo switch's equivalence test
pub struct AnalysisFx {
    n: usize,
    h: [i32; MAX_TAPS],
    hist: [i32; TAP_RING], // mirrored ring, newest at pos
    pos: usize,
}

impl AnalysisFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn new(taps: Taps) -> Self {
        AnalysisFx {
            n: taps.len(),
            h: coefs(taps),
            hist: [0; TAP_RING],
            pos: 0,
        }
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn reset(&mut self) {
        self.hist = [0; TAP_RING];
        self.pos = 0;
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn combine(&mut self, a: &Self, wa2: i32, b: &Self, wb2: i32) {
        debug_assert!(a.pos == b.pos);
        for i in 0..TAP_RING {
            self.hist[i] = ((wa2 as i64 * a.hist[i] as i64 + wb2 as i64 * b.hist[i] as i64) >> 1) as i32;
        }
        self.pos = a.pos;
    }
    /// [`Self::combine`] on a pair in place (as [`BandCoderFx::switch_pair`]).
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn switch_pair(a: &mut Self, b: &mut Self, t: [[i32; 2]; 2]) {
        debug_assert!(a.pos == b.pos);
        mix_pair_in_place(&mut a.hist, &mut b.hist, t);
        b.pos = a.pos;
    }
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn push(&mut self, x: i32) {
        let p = if self.pos == 0 { MAX_TAPS - 1 } else { self.pos - 1 };
        self.pos = p;
        // SAFETY: p < MAX_TAPS, TAP_RING = 2 · MAX_TAPS
        unsafe {
            *self.hist.get_unchecked_mut(p) = x;
            *self.hist.get_unchecked_mut(p + MAX_TAPS) = x;
        }
    }
    /// Two samples in, (low, high) out at half rate.  Inlined into the tree, its ring and window
    /// unchecked (pos < MAX_TAPS and n ≤ MAX_TAPS by construction: [`Taps::len`] ≤ 32).
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn process(&mut self, x0: i32, x1: i32) -> (i32, i32) {
        self.push(x0);
        self.push(x1);
        let n = self.n;
        debug_assert!(n <= MAX_TAPS && n % 2 == 0);
        // SAFETY: pos + n ≤ MAX_TAPS − 1 + MAX_TAPS < TAP_RING; n ≤ MAX_TAPS
        let (win, h) = unsafe { (self.hist.get_unchecked(self.pos..self.pos + n), self.h.get_unchecked(..n)) };
        let (even, odd) = dsp::fir_even_odd(win, h, n / 2); // taps with even k, odd k
        (((even + odd) >> 30) as i32, ((even - odd) >> 30) as i32)
    }
}

#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq, Debug))] // the stereo switch's equivalence test
pub struct SynthesisFx {
    half: usize,
    h: [i32; MAX_TAPS],
    lo_hist: [i32; MAX_TAPS], // mirrored rings of MAX_TAPS / 2, newest at pos
    hi_hist: [i32; MAX_TAPS],
    pos: usize,
}

impl SynthesisFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn new(taps: Taps) -> Self {
        SynthesisFx {
            half: taps.len() / 2,
            h: coefs(taps),
            lo_hist: [0; MAX_TAPS],
            hi_hist: [0; MAX_TAPS],
            pos: 0,
        }
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn reset(&mut self) {
        self.lo_hist = [0; MAX_TAPS];
        self.hi_hist = [0; MAX_TAPS];
        self.pos = 0;
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn combine(&mut self, a: &Self, wa2: i32, b: &Self, wb2: i32) {
        debug_assert!(a.pos == b.pos);
        for i in 0..MAX_TAPS {
            self.lo_hist[i] = ((wa2 as i64 * a.lo_hist[i] as i64 + wb2 as i64 * b.lo_hist[i] as i64) >> 1) as i32;
            self.hi_hist[i] = ((wa2 as i64 * a.hi_hist[i] as i64 + wb2 as i64 * b.hi_hist[i] as i64) >> 1) as i32;
        }
        self.pos = a.pos;
    }
    /// [`Self::combine`] on a pair in place (as [`BandCoderFx::switch_pair`]).
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn switch_pair(a: &mut Self, b: &mut Self, t: [[i32; 2]; 2]) {
        debug_assert!(a.pos == b.pos);
        mix_pair_in_place(&mut a.lo_hist, &mut b.lo_hist, t);
        mix_pair_in_place(&mut a.hi_hist, &mut b.hi_hist, t);
        b.pos = a.pos;
    }
    /// One (low, high) pair in, two samples out.  Inlined into the tree, its rings and windows
    /// unchecked (pos < MAX_TAPS / 2 and half ≤ MAX_TAPS / 2 by construction).
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn process(&mut self, lo: i32, hi: i32) -> (i32, i32) {
        const HALF_RING: usize = MAX_TAPS / 2;
        let half = self.half;
        debug_assert!(half <= HALF_RING);
        let p = if self.pos == 0 { HALF_RING - 1 } else { self.pos - 1 };
        self.pos = p;
        // SAFETY: p < HALF_RING, p + half ≤ 2 · HALF_RING − 1 < MAX_TAPS (the rings' length), and
        // 2 · half ≤ MAX_TAPS
        let (y0, y1) = unsafe {
            *self.lo_hist.get_unchecked_mut(p) = lo;
            *self.lo_hist.get_unchecked_mut(p + HALF_RING) = lo;
            *self.hi_hist.get_unchecked_mut(p) = hi;
            *self.hi_hist.get_unchecked_mut(p + HALF_RING) = hi;
            let lw = self.lo_hist.get_unchecked(p..p + half);
            let hw = self.hi_hist.get_unchecked(p..p + half);
            dsp::synth_pairs(lw, hw, self.h.get_unchecked(..2 * half), half)
        };
        ((y0 >> 29) as i32, (y1 >> 29) as i32)
    }
}

#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq, Debug))] // the stereo switch's equivalence test
pub struct Tree4AnalysisFx {
    s1: AnalysisFx,
    s2_lo: AnalysisFx,
    s2_hi: AnalysisFx,
}

impl Tree4AnalysisFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn new(taps: Taps) -> Self {
        Tree4AnalysisFx {
            s1: AnalysisFx::new(taps.stage1()),
            s2_lo: AnalysisFx::new(taps.stage2()),
            s2_hi: AnalysisFx::new(taps.stage2()),
        }
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn reset(&mut self) {
        self.s1.reset();
        self.s2_lo.reset();
        self.s2_hi.reset();
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn combine(&mut self, a: &Self, wa2: i32, b: &Self, wb2: i32) {
        self.s1.combine(&a.s1, wa2, &b.s1, wb2);
        self.s2_lo.combine(&a.s2_lo, wa2, &b.s2_lo, wb2);
        self.s2_hi.combine(&a.s2_hi, wa2, &b.s2_hi, wb2);
    }
    /// [`Self::combine`] on a pair in place (as [`BandCoderFx::switch_pair`]).
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn switch_pair(a: &mut Self, b: &mut Self, t: [[i32; 2]; 2]) {
        AnalysisFx::switch_pair(&mut a.s1, &mut b.s1, t);
        AnalysisFx::switch_pair(&mut a.s2_lo, &mut b.s2_lo, t);
        AnalysisFx::switch_pair(&mut a.s2_hi, &mut b.s2_hi, t);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn process(&mut self, x: &[i32; 4]) -> [i32; 4] {
        let (l0, h0) = self.s1.process(x[0], x[1]);
        let (l1, h1) = self.s1.process(x[2], x[3]);
        let (ll, lh) = self.s2_lo.process(l0, l1);
        let (hl, hh) = self.s2_hi.process(h0, h1);
        [ll, lh, hh, hl]
    }
}

#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq, Debug))] // the stereo switch's equivalence test
pub struct Tree4SynthesisFx {
    s2_lo: SynthesisFx,
    s2_hi: SynthesisFx,
    s1: SynthesisFx,
}

impl Tree4SynthesisFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn new(taps: Taps) -> Self {
        Tree4SynthesisFx {
            s2_lo: SynthesisFx::new(taps.stage2()),
            s2_hi: SynthesisFx::new(taps.stage2()),
            s1: SynthesisFx::new(taps.stage1()),
        }
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn reset(&mut self) {
        self.s2_lo.reset();
        self.s2_hi.reset();
        self.s1.reset();
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn combine(&mut self, a: &Self, wa2: i32, b: &Self, wb2: i32) {
        self.s2_lo.combine(&a.s2_lo, wa2, &b.s2_lo, wb2);
        self.s2_hi.combine(&a.s2_hi, wa2, &b.s2_hi, wb2);
        self.s1.combine(&a.s1, wa2, &b.s1, wb2);
    }
    /// [`Self::combine`] on a pair in place (as [`BandCoderFx::switch_pair`]).
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn switch_pair(a: &mut Self, b: &mut Self, t: [[i32; 2]; 2]) {
        SynthesisFx::switch_pair(&mut a.s2_lo, &mut b.s2_lo, t);
        SynthesisFx::switch_pair(&mut a.s2_hi, &mut b.s2_hi, t);
        SynthesisFx::switch_pair(&mut a.s1, &mut b.s1, t);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn process(&mut self, bands: &[i32; 4]) -> [i32; 4] {
        let [ll, lh, hh, hl] = *bands;
        let (l0, l1) = self.s2_lo.process(ll, lh);
        let (h0, h1) = self.s2_hi.process(hl, hh);
        let (y0, y1) = self.s1.process(l0, h0);
        let (y2, y3) = self.s1.process(l1, h1);
        [y0, y1, y2, y3]
    }
}


/// Cycle profile of the pieces, for the on-chip bench: `cyc` reads a cycle
/// counter.  Returns cycles per call for (band encode order 26, band decode
/// order 26, band encode order 14, QMF analysis per group, QMF synthesis
/// per group, exp2 step, quantise 8-bit).  Runs in this crate's build
/// profile and from RAM like the codec itself.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
pub fn profile(cyc: fn() -> u32) -> [u32; 7] {
    const N: u32 = 4000;
    let mut seed = 0x9e37_79b9u32;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed >> 9) as i32 - (1 << 22)
    };
    let mut out = [0u32; 7];
    // the band coder as the codecs run it (FastBandFx since standard-fast)
    let mut e26 = FastBandFx::new(BandCoderFx::new(8, 26, 0.7, 0.5, 0.5, -14.0, 8.0, 0.0, Leaks::DEFAULT));
    let mut d26 = e26;
    let mut e14 = FastBandFx::new(BandCoderFx::new(8, 14, 0.7, 0.5, 0.5, -14.0, 8.0, 0.0, Leaks::DEFAULT));
    let (mut c0, mut c1, mut c2) = (0u64, 0u64, 0u64);
    for _ in 0..N {
        let x = noise();
        let t0 = cyc();
        let code = e26.encode(x);
        let t1 = cyc();
        let _ = d26.decode(code);
        let t2 = cyc();
        let _ = e14.encode(x);
        let t3 = cyc();
        c0 += t1.wrapping_sub(t0) as u64;
        c1 += t2.wrapping_sub(t1) as u64;
        c2 += t3.wrapping_sub(t2) as u64;
    }
    out[0] = (c0 / N as u64) as u32;
    out[1] = (c1 / N as u64) as u32;
    out[2] = (c2 / N as u64) as u32;
    let mut an = Tree4AnalysisFx::new(Taps::T16);
    let mut sy = Tree4SynthesisFx::new(Taps::T16);
    let (mut c3, mut c4) = (0u64, 0u64);
    for _ in 0..N {
        let x = [noise(), noise(), noise(), noise()];
        let t0 = cyc();
        let b = an.process(&x);
        let t1 = cyc();
        let _ = sy.process(&b);
        let t2 = cyc();
        c3 += t1.wrapping_sub(t0) as u64;
        c4 += t2.wrapping_sub(t1) as u64;
    }
    out[3] = (c3 / N as u64) as u32;
    out[4] = (c4 / N as u64) as u32;
    let (mut c5, mut c6) = (0u64, 0u64);
    let mut acc = 0i32;
    for i in 0..N {
        let ls = -14 * Q16 + (i as i32 % 700) * 1000;
        let t0 = cyc();
        let st = (exp2_q16_to_q30(ls) >> 7) as i32;
        let t1 = cyc();
        let m = e26.quantise_mag(noise().unsigned_abs() << 2, 128 * st.max(1));
        let t2 = cyc();
        acc = acc.wrapping_add(st).wrapping_add(m);
        c5 += t1.wrapping_sub(t0) as u64;
        c6 += t2.wrapping_sub(t1) as u64;
    }
    out[5] = (c5 / N as u64) as u32;
    out[6] = (c6 / N as u64) as u32 + (acc == 0x7fff_ffff) as u32;
    out
}

// ------------------------------------------------------------- the codec

const MODE_SMOOTH_SHIFT: u32 = 8; // 1/256 per group
const MODE_DWELL: u32 = 96;

#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq, Debug))] // the stereo switch's equivalence test
struct ChannelFx {
    analysis: Tree4AnalysisFx,
    synthesis: Tree4SynthesisFx,
    bands: [FastBandFx; 4],
    pre: i32,
    de: i32,
    e0_pre: i32,
    e0_de: i32,
}

impl ChannelFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn new(taps: Taps, alloc: Alloc, cfg: &Config) -> Self {
        let mk = |k: usize| {
            FastBandFx::new(
                BandCoderFx::new(
                    alloc[k],
                    cfg.pred_orders[k],
                    cfg.adapt,
                    cfg.shrink,
                    cfg.grow,
                    cfg.floor,
                    cfg.mu,
                    cfg.attack,
                    cfg.leaks,
                )
                .with_pole_leak(cfg.pole_leaks[k])
                .with_a2_max(cfg.pole_a2_max[k]),
            )
        };
        ChannelFx {
            analysis: Tree4AnalysisFx::new(taps),
            synthesis: Tree4SynthesisFx::new(taps),
            bands: [mk(0), mk(1), mk(2), mk(3)],
            pre: 0,
            de: 0,
            e0_pre: 0,
            e0_de: 0,
        }
    }
    /// [`Self::new`] written into `p` a part at a time (see [`SubbandAdpcmFx::write_at`]).
    ///
    /// # Safety
    /// `p` is valid for writes and aligned.
    #[inline(never)]
    unsafe fn write_at(p: *mut Self, taps: Taps, alloc: Alloc, cfg: &Config) {
        // every field is written below: adding one to ChannelFx fails this pattern
        let _ = |c: &Self| {
            let ChannelFx { analysis: _, synthesis: _, bands: _, pre: _, de: _, e0_pre: _, e0_de: _ } = c;
        };
        use core::ptr::addr_of_mut;
        addr_of_mut!((*p).analysis).write(Tree4AnalysisFx::new(taps));
        addr_of_mut!((*p).synthesis).write(Tree4SynthesisFx::new(taps));
        let bands = addr_of_mut!((*p).bands) as *mut FastBandFx;
        for k in 0..4 {
            bands.add(k).write(FastBandFx::new(
                BandCoderFx::new(alloc[k], cfg.pred_orders[k], cfg.adapt, cfg.shrink, cfg.grow, cfg.floor, cfg.mu, cfg.attack, cfg.leaks)
                    .with_pole_leak(cfg.pole_leaks[k])
                    .with_a2_max(cfg.pole_a2_max[k]),
            ));
        }
        addr_of_mut!((*p).pre).write(0);
        addr_of_mut!((*p).de).write(0);
        addr_of_mut!((*p).e0_pre).write(0);
        addr_of_mut!((*p).e0_de).write(0);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn reset(&mut self) {
        self.analysis.reset();
        self.synthesis.reset();
        for b in &mut self.bands {
            b.reset();
        }
        self.pre = 0;
        self.de = 0;
        self.e0_pre = 0;
        self.e0_de = 0;
    }
    /// The stereo domain switch on both channels at once: `a` becomes `t[0]` of the old pair,
    /// `b` becomes `t[1]`, every component as its `combine` (`a.combine(a0, t[0][0], b0,
    /// t[0][1])`, `b.combine(a0, t[1][0], b0, t[1][1])` over the old `a0`, `b0`) and bit for bit
    /// the same.  Each component is done in place, element by element (every output element
    /// reads only the same element of the old pair), so nothing is copied: copying the old
    /// pair a component at a time and combining it back was 21.0 kcycles a switch on the M7
    /// (half of it the copies), ~4.4x a group (2026-10-13, `osrf-app-m7-bench`).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn switch_pair(a: &mut ChannelFx, b: &mut ChannelFx, t: [[i32; 2]; 2]) {
        Tree4AnalysisFx::switch_pair(&mut a.analysis, &mut b.analysis, t);
        Tree4SynthesisFx::switch_pair(&mut a.synthesis, &mut b.synthesis, t);
        for (ba, bb) in a.bands.iter_mut().zip(b.bands.iter_mut()) {
            // a 0-bit band (lab) never moves: its ring is all zeros, so its position may follow
            // the coded partner's (the pair's histories are mixed position by position)
            if ba.bits == 0 {
                ba.c.dpos = bb.dpos;
            } else if bb.bits == 0 {
                bb.c.dpos = ba.dpos;
            }
            FastBandFx::switch_pair(ba, bb, t);
            // and it stays silent: its state set back to the power-on state it never left (its
            // part in the other coder's new state was that state: zero histories, floor step).
            // Not a decoder reset: only an uncoded band's state, which
            // carries no bits, put back where it always sits; a fixed step of every
            // stereo-domain switch, keyed to nothing in the signal or the link.  A coded one's
            // derived state follows its mixed histories and new coefficients
            for c in [ba, bb] {
                if c.bits == 0 {
                    c.reset();
                } else {
                    c.refresh();
                }
            }
        }
        // band 0's emphasis state into the new basis, as the float codec does
        for (p, q) in [(&mut a.pre, &mut b.pre), (&mut a.de, &mut b.de), (&mut a.e0_pre, &mut b.e0_pre), (&mut a.e0_de, &mut b.e0_de)] {
            (*p, *q) = (mix_wide(t[0], *p, *q), mix_wide(t[1], *p, *q));
        }
    }
}

/// `(w[0]·p + w[1]·q) / 2` in i64, rounded down, wrapped to i32: the filter banks' and the
/// emphasis' combine.
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn mix_wide(w: [i32; 2], p: i32, q: i32) -> i32 {
    ((w[0] as i64 * p as i64 + w[1] as i64 * q as i64) >> 1) as i32
}

/// `(w[0]·p + w[1]·q) / 2` rounded down and held to 16 bits: the band coders' history
/// combine (`p`, `q` are 16-bit, so the sum never overflows an i32).
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn mix_hist(w: [i32; 2], p: i32, q: i32) -> i32 {
    ((w[0] * p + w[1] * q) >> 1).clamp(-32768, 32767)
}

/// Runs `$body` with `$t` a constant for each of the five transforms a switch uses
/// ([`stereo_transform`]), and as given for any other: each gets its own copy of the loop with
/// its weights folded in as constants.
macro_rules! with_const_transform {
    ($t:ident, $body:expr) => {
        match $t {
            [[0, 2], [2, 0]] => {
                let $t = [[0, 2], [2, 0]];
                $body
            }
            [[1, 1], [1, -1]] => {
                let $t = [[1, 1], [1, -1]];
                $body
            }
            [[1, 1], [-1, 1]] => {
                let $t = [[1, 1], [-1, 1]];
                $body
            }
            [[2, 2], [2, -2]] => {
                let $t = [[2, 2], [2, -2]];
                $body
            }
            [[2, -2], [2, 2]] => {
                let $t = [[2, -2], [2, 2]];
                $body
            }
            _ => $body,
        }
    };
}

/// A pair of filter histories into the new basis, in place: `a[i]` becomes `mix_wide(t[0],
/// a[i], b[i])` and `b[i]` `mix_wide(t[1], a[i], b[i])` of the old values.
#[inline(never)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn mix_pair_in_place(a: &mut [i32], b: &mut [i32], t: [[i32; 2]; 2]) {
    // each arm is mix_wide with the weights put in, in 32-bit operations (see half_sum)
    match t {
        [[0, 2], [2, 0]] => each(a, b, |p, q| (q, p)),
        [[1, 1], [1, -1]] => each(a, b, |p, q| (half_sum(p, q), half_diff(p, q))),
        [[1, 1], [-1, 1]] => each(a, b, |p, q| (half_sum(p, q), half_diff(q, p))),
        [[2, 2], [2, -2]] => each(a, b, |p, q| (p.wrapping_add(q), p.wrapping_sub(q))),
        [[2, -2], [2, 2]] => each(a, b, |p, q| (p.wrapping_sub(q), p.wrapping_add(q))),
        _ => each(a, b, |p, q| (mix_wide(t[0], p, q), mix_wide(t[1], p, q))),
    }
}

/// `(a[i], b[i]) = f(a[i], b[i])` for every i, `f` inlined.
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn each<T: Copy>(a: &mut [T], b: &mut [T], f: impl Fn(T, T) -> (T, T)) {
    for (p, q) in a.iter_mut().zip(b.iter_mut()) {
        (*p, *q) = f(*p, *q);
    }
}

/// ⌊(p + q) / 2⌋ with no wider type: p + q = (p ^ q) + 2·(p & q), and the shift of the odd
/// part rounds down as the i64 sum's would (`mix_wide([1, 1], p, q)`, exactly, for every
/// p, q; the result always fits).
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn half_sum(p: i32, q: i32) -> i32 {
    (p & q).wrapping_add((p ^ q) >> 1)
}

/// ⌊(p − q) / 2⌋: p − q = (p ^ q) − 2·(!p & q) (`mix_wide([1, -1], p, q)`, exactly).
#[inline(always)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn half_diff(p: i32, q: i32) -> i32 {
    ((p ^ q) >> 1).wrapping_sub(!p & q)
}

/// The same for a pair of band-coder difference histories, with [`mix_hist`].
#[inline(never)]
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn mix_hist_pair_in_place(a: &mut [i16], b: &mut [i16], t: [[i32; 2]; 2]) {
    with_const_transform!(t, {
        for (p, q) in a.iter_mut().zip(b.iter_mut()) {
            let (dp, dq) = (*p as i32, *q as i32);
            (*p, *q) = (mix_hist(t[0], dp, dq) as i16, mix_hist(t[1], dp, dq) as i16);
        }
    })
}

/// T = forward(new) · inverse(old) in half units (`t2 = f2 · g1`): the state transform of a
/// switch from `old` to `new`.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn stereo_transform(old: StereoMode, new: StereoMode) -> [[i32; 2]; 2] {
    let f = forward2(new);
    let g = inverse1(old);
    let mut t = [[0i32; 2]; 2];
    for i in 0..2 {
        for j in 0..2 {
            t[i][j] = f[i][0] * g[0][j] + f[i][1] * g[1][j];
        }
    }
    t
}

/// (L, R) → (A, B) in half units: A = (f[0][0]·L + f[0][1]·R) / 2.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn forward2(m: StereoMode) -> [[i32; 2]; 2] {
    match m {
        StereoMode::MidSide => [[1, 1], [1, -1]],
        StereoMode::LeftRight => [[2, 0], [0, 2]],
        StereoMode::RightLeft => [[0, 2], [2, 0]],
    }
}
/// (A, B) → (L, R), whole units.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
fn inverse1(m: StereoMode) -> [[i32; 2]; 2] {
    match m {
        StereoMode::MidSide => [[1, 1], [1, -1]],
        StereoMode::LeftRight => [[1, 0], [0, 1]],
        StereoMode::RightLeft => [[0, 1], [1, 0]],
    }
}

/// The fixed-point four-band sub-band ADPCM codec.  Construct with any
/// [`crate::sbadpcm::presets`] config.  `Clone`: a pack copies its decoder's state at a
/// streamed block's start and puts it back if the block's check changed a group (D49).
#[derive(Clone)]
pub struct SubbandAdpcmFx {
    cfg: Config,
    a: ChannelFx,
    b: ChannelFx,
    mode: StereoMode,
    energy: [i64; 3],
    dwell: u32,
    switches: u32,
    preemph: i32, // Q15
    band0_emph: i32, // Q15 (Config::band0_emph)
    /// Bits a group ([`Config::bits_per_group`]): at most 32, the group is packed and unpacked
    /// in 32-bit words (a u64 shift by a variable count is ~8 instructions on a 32-bit core).
    group_bits: u8,
}

impl SubbandAdpcmFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn new(cfg: Config) -> Self {
        let mode = if cfg.mid_side && !cfg.mono {
            StereoMode::MidSide
        } else {
            StereoMode::LeftRight
        };
        SubbandAdpcmFx {
            cfg,
            a: ChannelFx::new(cfg.taps, cfg.alloc_a, &cfg),
            b: ChannelFx::new(cfg.taps, cfg.alloc_b, &cfg),
            mode,
            energy: [0; 3],
            dwell: 0,
            switches: 0,
            preemph: (cfg.preemph * 32768.0 + 0.5) as i32,
            band0_emph: (cfg.band0_emph * 32768.0 + 0.5) as i32,
            group_bits: cfg.bits_per_group() as u8,
        }
    }
    /// [`Self::new`] built straight into `slot`.  By value a codec (8.5-18.8 KB) is a temporary in
    /// the caller's frame, and every caller up to where it is stored reserves that stack; here
    /// the largest temporary is one filter bank or band coder (~1.7 KB) (2026-10-08, the
    /// Teensy pack's stack).
    pub fn new_in(slot: &mut core::mem::MaybeUninit<Self>, cfg: Config) -> &mut Self {
        // SAFETY: a MaybeUninit's pointer is valid and aligned; write_at writes every field
        unsafe {
            Self::write_at(slot.as_mut_ptr(), cfg);
            slot.assume_init_mut()
        }
    }
    /// [`Self::new`] over this codec, in place (a mode change).
    pub fn rebuild(&mut self, cfg: Config) {
        // SAFETY: from a &mut; the old value needs no drop (no field has one)
        unsafe { Self::write_at(self, cfg) }
    }
    /// [`Self::new`] written into `p` a part at a time; whatever was there is overwritten, not
    /// dropped.  The same state as `new`, field for field.
    ///
    /// # Safety
    /// `p` is valid for writes and aligned.
    #[inline(never)]
    pub unsafe fn write_at(p: *mut Self, cfg: Config) {
        // every field is written below: adding one to SubbandAdpcmFx fails this pattern
        let _ = |c: &Self| {
            let SubbandAdpcmFx {
                cfg: _,
                a: _,
                b: _,
                mode: _,
                energy: _,
                dwell: _,
                switches: _,
                preemph: _,
                band0_emph: _,
                group_bits: _,
            } = c;
        };
        use core::ptr::addr_of_mut;
        let mode = if cfg.mid_side && !cfg.mono {
            StereoMode::MidSide
        } else {
            StereoMode::LeftRight
        };
        addr_of_mut!((*p).cfg).write(cfg);
        ChannelFx::write_at(addr_of_mut!((*p).a), cfg.taps, cfg.alloc_a, &cfg);
        ChannelFx::write_at(addr_of_mut!((*p).b), cfg.taps, cfg.alloc_b, &cfg);
        addr_of_mut!((*p).mode).write(mode);
        addr_of_mut!((*p).energy).write([0; 3]);
        addr_of_mut!((*p).dwell).write(0);
        addr_of_mut!((*p).switches).write(0);
        addr_of_mut!((*p).preemph).write((cfg.preemph * 32768.0 + 0.5) as i32);
        addr_of_mut!((*p).band0_emph).write((cfg.band0_emph * 32768.0 + 0.5) as i32);
        addr_of_mut!((*p).group_bits).write(cfg.bits_per_group() as u8);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn config(&self) -> &Config {
        &self.cfg
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn stereo_mode(&self) -> StereoMode {
        self.mode
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    pub fn stereo_switches(&self) -> u32 {
        self.switches
    }

    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn reset_mode(&mut self) {
        self.mode = if self.cfg.mid_side && !self.cfg.mono {
            StereoMode::MidSide
        } else {
            StereoMode::LeftRight
        };
        self.energy = [0; 3];
        self.dwell = 0;
        self.switches = 0;
    }

    // out of line: its code stays out of every group's `adapt_mode` / `apply_side_info`
    #[inline(never)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn switch_mode(&mut self, new: StereoMode) {
        if new == self.mode {
            return;
        }
        ChannelFx::switch_pair(&mut self.a, &mut self.b, stereo_transform(self.mode, new));
        self.mode = new;
        self.dwell = 0;
        self.switches += 1;
    }

    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn adapt_mode(&mut self) {
        if !self.cfg.adaptive_stereo || self.cfg.mono {
            return;
        }
        // the bands' last samples are 16-bit history values × 256 (`last`), and the inverse's
        // weights are 0 and ±1: with A, B the history values, l = L·2^8 and r = R·2^8 for
        // |L|, |R| ≤ 2^16, and (l − r) >> 1 = (L − R)·2^7 exactly.  So each square is a 32 × 32
        // → 64-bit product of the small values, shifted once at the end: the same sums as the
        // i64 products of the scaled values (no term or sum overflows: 4 · 2^34 · 2^16 < 2^63)
        let (mut sl, mut sr, mut ss) = (0i64, 0i64, 0i64);
        for k in 0..4 {
            let (a, b) = (dsp::lo(self.a.bands[k].x), dsp::lo(self.b.bands[k].x));
            let (l, r) = match self.mode {
                StereoMode::MidSide => (a + b, a - b),
                StereoMode::LeftRight => (a, b),
                StereoMode::RightLeft => (b, a),
            };
            let d = l - r;
            sl += l as i64 * l as i64;
            sr += r as i64 * r as i64;
            ss += d as i64 * d as i64;
        }
        let fresh = [ss << 14, sr << 16, sl << 16];
        for i in 0..3 {
            self.energy[i] += (fresh[i] - self.energy[i]) >> MODE_SMOOTH_SHIFT;
        }
        self.dwell = self.dwell.saturating_add(1);
        if self.dwell < MODE_DWELL {
            return;
        }
        let cur = self.energy[self.mode as usize];
        let mut best = self.mode;
        let mut best_e = cur;
        for m in [StereoMode::MidSide, StereoMode::LeftRight, StereoMode::RightLeft] {
            let e = self.energy[m as usize];
            if e < best_e {
                best = m;
                best_e = e;
            }
        }
        if best != self.mode && best_e * 4 < cur {
            self.switch_mode(best);
        }
    }

    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn emit(&mut self, mut ya: [i32; 4], mut yb: [i32; 4], left: &mut Group, right: &mut Group) {
        let beta = self.band0_emph as i64;
        if beta != 0 {
            ya[0] = ya[0].wrapping_add(((beta * self.a.e0_de as i64) >> 15) as i32);
            self.a.e0_de = ya[0];
            yb[0] = yb[0].wrapping_add(((beta * self.b.e0_de as i64) >> 15) as i32);
            self.b.e0_de = yb[0];
        }
        let mut oa = self.a.synthesis.process(&ya);
        let alpha = self.preemph as i64;
        if self.cfg.mono {
            for i in 0..GROUP {
                if alpha != 0 {
                    oa[i] = oa[i].wrapping_add(((alpha * self.a.de as i64) >> 15) as i32);
                    self.a.de = oa[i];
                }
                left[i] = clamp24(oa[i]);
                right[i] = left[i];
            }
            return;
        }
        let mut ob = self.b.synthesis.process(&yb);
        if alpha != 0 {
            for i in 0..GROUP {
                oa[i] = oa[i].wrapping_add(((alpha * self.a.de as i64) >> 15) as i32);
                ob[i] = ob[i].wrapping_add(((alpha * self.b.de as i64) >> 15) as i32);
                self.a.de = oa[i];
                self.b.de = ob[i];
            }
        }
        let g = inverse1(self.mode);
        for i in 0..GROUP {
            left[i] = clamp24(g[0][0] * oa[i] + g[0][1] * ob[i]);
            right[i] = clamp24(g[1][0] * oa[i] + g[1][1] * ob[i]);
        }
        self.adapt_mode();
    }

    /// [`Decoder::decode`] in the high-rate build ([`WIDE_GROUPS`]): channel A's codes, then
    /// channel B's, each run read from a u64 of its own.
    fn decode_wide(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        let lenb: u32 = if self.cfg.mono { 0 } else { self.b.bands.iter().map(|b| b.bits() as u32).sum() };
        let wa = (bits.bits >> lenb) as u64;
        let wb = (bits.bits & ((1u128 << lenb) - 1)) as u64;
        let pop = |word: u64, remaining: &mut u32, n: u8| -> u32 {
            *remaining -= n as u32;
            ((word >> *remaining) as u32) & ((1u32 << n) - 1)
        };
        let (mut ra, mut rb) = (bits.len as u32 - lenb, lenb);
        let mut ya = [0i32; 4];
        let mut yb = [0i32; 4];
        // a 0-bit band (lab) has no code: it decodes as silence and its coder never moves
        for k in 0..4 {
            let n = self.a.bands[k].bits();
            if n != 0 {
                ya[k] = self.a.bands[k].decode(pop(wa, &mut ra, n));
            }
        }
        if !self.cfg.mono {
            for k in 0..4 {
                let n = self.b.bands[k].bits();
                if n != 0 {
                    yb[k] = self.b.bands[k].decode(pop(wb, &mut rb, n));
                }
            }
        }
        self.emit(ya, yb, left, right);
    }
}

impl Encoder for SubbandAdpcmFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn bits_per_group(&self) -> u32 {
        self.cfg.bits_per_group()
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn algorithmic_delay(&self) -> u32 {
        crate::qmf::tree4_delay(self.cfg.taps)
    }
    fn resync_bits(&self) -> u8 {
        self.cfg.resync_bits
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn resync_field(&mut self, period: u32) -> u32 {
        if self.cfg.resync_bits == 0 {
            return 0;
        }
        let k = self.cfg.resync_band(period);
        let b = if k < 4 { &mut self.a.bands[k] } else { &mut self.b.bands[k - 4] };
        let field = crate::resync_quantize(b.log_step_q16(), b.floor_q16(), self.cfg.resync_bits);
        // the step the decoder will set from the field (apply_resync), set here too: both ends
        // stay bit-exact, and the field is applied in every block, not only after a loss
        let v = crate::resync_dequantize(field, b.floor_q16());
        b.set_log_step_q16(v);
        field
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        self.encode_with(left, right, Plain)
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn channels(&self) -> u8 {
        self.cfg.channels()
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
        self.reset_mode();
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn side_info(&self) -> u8 {
        self.mode as u8
    }
}

/// How [`SubbandAdpcmFx::encode_with`] codes a band sample: `code(channel, band, coder,
/// sample)`.  A trait rather than a closure so where the coder goes is chosen here: [`Plain`]'s
/// is one out-of-line function for every band (the coder inlined into the band loop instead,
/// twice, was ~100 cycles a stereo block slower on the M7: register pressure,
/// tools/codec_m7count); closures still work (the tests' references).
trait CodeBand {
    fn code(&mut self, ch: usize, k: usize, b: &mut FastBandFx, x: i32) -> u32;
}

/// The shipping encoder: `coder.encode(sample)`.
struct Plain;

/// The noise-shaped encoder ([`SubbandAdpcmNsFx`]): a shaped band through its shaper, the rest
/// as [`Plain`].
struct Shaped<'a>(&'a mut [[BandShaper; 4]; 2]);

impl CodeBand for Shaped<'_> {
    #[inline(always)]
    fn code(&mut self, ch: usize, k: usize, b: &mut FastBandFx, x: i32) -> u32 {
        let s = &mut self.0[ch][k];
        if s.active() {
            s.code(b, x)
        } else {
            Plain.code(ch, k, b, x)
        }
    }
}

impl CodeBand for Plain {
    #[inline(never)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn code(&mut self, _: usize, _: usize, b: &mut FastBandFx, x: i32) -> u32 {
        b.encode(x)
    }
}

impl<F: FnMut(usize, usize, &mut FastBandFx, i32) -> u32> CodeBand for F {
    #[inline(always)]
    fn code(&mut self, ch: usize, k: usize, b: &mut FastBandFx, x: i32) -> u32 {
        self(ch, k, b, x)
    }
}

impl SubbandAdpcmFx {
    /// The encoder, each band sample coded by `code` ([`CodeBand`]; the shipping encoder:
    /// `coder.encode(sample)`; the lab's noise-shaped one wraps it).
    #[inline(always)]
    fn encode_with(&mut self, left: &Group, right: &Group, mut code: impl CodeBand) -> GroupBits {
        let mut xa = [0i32; GROUP];
        let mut xb = [0i32; GROUP];
        let f = forward2(self.mode);
        for i in 0..GROUP {
            let (l, r) = (left[i], right[i]);
            xa[i] = (f[0][0] * l + f[0][1] * r) >> 1;
            xb[i] = (f[1][0] * l + f[1][1] * r) >> 1;
        }
        let alpha = self.preemph as i64;
        if alpha != 0 {
            for i in 0..GROUP {
                let (va, vb) = (xa[i], xb[i]);
                xa[i] = va - ((alpha * self.a.pre as i64) >> 15) as i32;
                xb[i] = vb - ((alpha * self.b.pre as i64) >> 15) as i32;
                self.a.pre = va;
                self.b.pre = vb;
            }
        }
        // the group is packed in a u64 (every sub-band preset is ≤ 64 bits) and
        // widened once: u128 shifts are library calls on a 32-bit core
        let mut ba = self.a.analysis.process(&xa);
        let beta = self.band0_emph as i64;
        if beta != 0 {
            let v = ba[0];
            ba[0] = v.wrapping_sub(((beta * self.a.e0_pre as i64) >> 15) as i32);
            self.a.e0_pre = v;
        }
        // a group of at most 32 bits in a u32 (the same value: nothing is shifted past bit 31)
        let narrow = self.group_bits <= 32;
        let (mut w, mut w32, mut len) = (0u64, 0u32, 0u8);
        for k in 0..4 {
            let n = self.a.bands[k].bits();
            // a 0-bit band (lab) codes nothing and its coder never moves: the band is silent
            if n == 0 {
                continue;
            }
            let c = code.code(0, k, &mut self.a.bands[k], ba[k]);
            if narrow {
                w32 = (w32 << n) | c;
            } else {
                w = (w << n) | c as u64;
            }
            len += n;
        }
        if self.cfg.mono {
            return GroupBits { bits: if narrow { w32 as u128 } else { w as u128 }, len };
        }
        let mut bb = self.b.analysis.process(&xb);
        if beta != 0 {
            let v = bb[0];
            bb[0] = v.wrapping_sub(((beta * self.b.e0_pre as i64) >> 15) as i32);
            self.b.e0_pre = v;
        }
        if WIDE_GROUPS {
            // channel B in a u64 of its own, the two joined once (groups up to 80 bits)
            let (mut wb, mut lenb) = (0u64, 0u8);
            for k in 0..4 {
                let n = self.b.bands[k].bits();
                if n == 0 {
                    continue;
                }
                let c = code.code(1, k, &mut self.b.bands[k], bb[k]);
                wb = (wb << n) | c as u64;
                lenb += n;
            }
            self.adapt_mode();
            // channel A's codes: in the u32 when the group is narrow (standard-fast)
            let wa = if narrow { w32 as u64 } else { w };
            return GroupBits { bits: ((wa as u128) << lenb) | wb as u128, len: len + lenb };
        }
        for k in 0..4 {
            let n = self.b.bands[k].bits();
            if n == 0 {
                continue;
            }
            let c = code.code(1, k, &mut self.b.bands[k], bb[k]);
            if narrow {
                w32 = (w32 << n) | c;
            } else {
                w = (w << n) | c as u64;
            }
            len += n;
        }
        self.adapt_mode();
        GroupBits { bits: if narrow { w32 as u128 } else { w as u128 }, len }
    }

    /// The decoder, each band's code taken by `pop(bits)` (the group's fields, first in first
    /// out).
    #[inline(always)]
    fn decode_with(&mut self, mut pop: impl FnMut(u8) -> u32, left: &mut Group, right: &mut Group) {
        let mut ya = [0i32; 4];
        let mut yb = [0i32; 4];
        // a 0-bit band (lab) has no code: it decodes as silence and its coder never moves
        for k in 0..4 {
            let n = self.a.bands[k].bits();
            if n != 0 {
                ya[k] = self.a.bands[k].decode(pop(n));
            }
        }
        if !self.cfg.mono {
            for k in 0..4 {
                let n = self.b.bands[k].bits();
                if n != 0 {
                    yb[k] = self.b.bands[k].decode(pop(n));
                }
            }
        }
        self.emit(ya, yb, left, right);
    }
}

impl Decoder for SubbandAdpcmFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        if WIDE_GROUPS {
            return self.decode_wide(bits, left, right);
        }
        // fields come out in the order they went in; the whole group fits a u64.  A group of at
        // most 32 bits as long as the codec's (a short group's field arithmetic wraps, and its
        // shifts then differ between widths): in a u32, the same fields (each lies in bits
        // [0, len) ⊂ [0, 32) of the word)
        if self.group_bits <= bits.len && bits.len <= 32 {
            let word = bits.bits as u32;
            let mut remaining = bits.len as u32;
            self.decode_with(
                |n: u8| -> u32 {
                    remaining -= n as u32;
                    (word >> remaining) & ((1u32 << n) - 1)
                },
                left,
                right,
            );
        } else {
            let word = bits.bits as u64;
            let mut remaining = bits.len as u32;
            self.decode_with(
                |n: u8| -> u32 {
                    remaining -= n as u32;
                    ((word >> remaining) as u32) & ((1u32 << n) - 1)
                },
                left,
                right,
            );
        }
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    /// A lost group: silence, and no state moves.  The band coders (predictors, histories,
    /// steps), the filter banks, the emphasis and the stereo statistics stay as they were;
    /// what is heard is the output concealment's (`osrf_audio::plc`).  No per-band
    /// replacement is made or synthesised (until 2026-10-11 each band coasted its predictor through the synthesis bank).
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        *left = [0; GROUP];
        *right = [0; GROUP];
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
        self.reset_mode();
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn apply_resync(&mut self, period: u32, field: u32) {
        if self.cfg.resync_bits == 0 {
            return;
        }
        // every block, whatever came before it: the encoder set the same step when it sent
        // the field (resync_field)
        let k = self.cfg.resync_band(period);
        let b = if k < 4 { &mut self.a.bands[k] } else { &mut self.b.bands[k - 4] };
        let v = crate::resync_dequantize(field, b.floor_q16());
        b.set_log_step_q16(v);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // whole codec in RAM: core 1 spent 2.4x the cycles on flash fetches (2026-09-25)
    fn apply_side_info(&mut self, info: u8) {
        if self.cfg.adaptive_stereo && !self.cfg.mono {
            let m = match info {
                0 => Some(StereoMode::MidSide),
                1 => Some(StereoMode::LeftRight),
                2 => Some(StereoMode::RightLeft),
                _ => None,
            };
            if let Some(m) = m {
                self.switch_mode(m);
            }
        }
    }
}

// ------------------------------------------------------------- lab: in-band noise feedback

/// Most taps of a band shaper's LPC.
pub const NSB_MAX_ORDER: usize = 16;
/// Band samples between refits of a band shaper's LPC (1.33 ms at the 12 kHz band rate).
const NSB_HOP: u16 = 16;
/// Forgetting factor of the shaper's running autocorrelation: 1 − 2^−7 a band sample, a
/// ~10.7 ms time constant at 12 kHz.
const NSB_LAMBDA: f32 = 1.0 - 1.0 / 128.0;
/// The autocorrelation's white floor: the fit of a band quieter than about −100 dBFS goes flat.
const NSB_FLOOR: f32 = 1e-10 * 128.0;
/// Band samples (24-bit scale) to the shaper's float scale (full scale 1.0).
const NSB_SCALE: f32 = 1.0 / (1u32 << 23) as f32;
/// Lag window: λ^(k/2), which makes the running sums the exact autocorrelation of an
/// exponentially windowed signal (positive definite: without it a pure tone's fit failed at
/// order 2), times a Gaussian, 60 Hz at the 12 kHz band rate (bandwidth expansion).
static NSB_LAG: [f32; NSB_MAX_ORDER + 1] = {
    let mut l = [1f32; NSB_MAX_ORDER + 1];
    let w = 2.0 * core::f32::consts::PI * 60.0 / 12_000.0;
    let mut sq = 1f32;
    let mut k = 0;
    while k <= NSB_MAX_ORDER {
        let x = 0.5 * (w * k as f32) * (w * k as f32);
        l[k] = (1.0 - x + x * x / 2.0 - x * x * x / 6.0) * sq;
        sq *= 0.996_086_1; // √λ
        k += 1;
    }
    l
};

/// Band samples a batched autocorrelation update covers (`Config::ns_dec` ≥ 1).
const NSB_BATCH: usize = 16;
/// λ^16: the batched autocorrelation's decay per batch.
const NSB_LAMBDA16: f32 = {
    let mut v = 1f32;
    let mut i = 0;
    while i < NSB_BATCH {
        v *= NSB_LAMBDA;
        i += 1;
    }
    v
};

/// Lab (2026-10-15): encoder-side noise feedback for one band coder.
///
/// The coder is given `x + Σ c_k·e[n−k]` instead of the band sample `x`, where `e` is the
/// coding error **recon − x** (the reconstruction against the original band sample, never
/// against the quantiser's input).  With 1 − Σ c_k z^−k =
/// A(z/γ)·(1 − β z^−1) the error becomes E(z) = Q(z) / (A(z/γ)·(1 − β z^−1)): white
/// quantisation noise Q coloured by the band signal's own envelope 1/A (A(z) = 1 − Σ α_k z^−k,
/// an LPC of the band's recent input: a running autocorrelation refitted every `hop`
/// samples, [`NSB_HOP`] unless set) and by a fixed tilt β away from the band's sub-band
/// Nyquist.  Past samples only: no look-ahead, no delay, and the decoder never sees any of
/// it.  A failed Levinson step keeps the fit of the order before it: no
/// reflection-coefficient threshold switches the shaping off or ramps it back.
/// f32: the rack's encoder cores have an FPU.
///
/// The autocorrelation either decays every band sample (`dec` 0, as first built) or
/// (2026-10-15, `codec-ns-cheap`) is updated in batches: the inputs are kept, and every 16 band
/// samples the lag products of every `dec`-th one are added at once and the sums decayed by
/// λ^16 (the same ~10.7 ms window in steps; one store a sample instead of `order` + 1
/// multiply-adds and the history shift).
///
/// With `int` (2026-10-15, `codec-ns-cheap`) the per-sample feedback is integer: the taps in
/// Q28, the errors in sample units (the same ±full-scale bound), a 64-bit sum; the fit stays
/// f32.  No float conversion a sample, and the form an FPGA datapath would take.
#[derive(Clone, Copy)]
pub struct BandShaper {
    gamma: f32,
    tilt: f32,
    order: u8,
    /// Feedback taps in use: `order`, plus one with a tilt.
    taps: u8,
    /// Band samples between refits.
    hop: u16,
    /// 0: the autocorrelation decays every sample; d ≥ 1: batched, every d-th sample's lag
    /// products.
    dec: u8,
    /// Batched: where the next input goes in `xb`.
    pos: u8,
    /// Integer feedback (`ci`, `ei`).
    int: bool,
    count: u16,
    r: [f32; NSB_MAX_ORDER + 1],
    /// Past inputs, newest first (`dec` 0).
    x: [f32; NSB_MAX_ORDER],
    /// Batched: the `order` inputs before the batch, then the batch, oldest first.
    xb: [f32; NSB_MAX_ORDER + NSB_BATCH],
    /// Past coding errors recon − x, newest first.
    e: [f32; NSB_MAX_ORDER + 1],
    /// Feedback taps.
    c: [f32; NSB_MAX_ORDER + 1],
    /// Integer feedback: the taps, Q28.
    ci: [i32; NSB_MAX_ORDER + 1],
    /// Integer feedback: past errors recon − x in sample units, newest first.
    ei: [i32; NSB_MAX_ORDER + 1],
}

/// The integer feedback's taps: Q28 (|c| < 8: an order-4 fit of a pure tone at γ 1 reaches 6).
const NSB_CI_SHIFT: u32 = 28;

/// The coder's input for band sample `x` and feedback `fb` (full scale 1.0): the feedback
/// bounded to ±the quantiser's range so a bad fit or an overload cannot run away.  (i32
/// throughout: the values were the same as i64, and an f32-i64 conversion is a library call
/// on the M7.)  The range's exp2 only when the feedback is past its power-of-two floor: the
/// same bound, mostly without the table.
#[inline(always)]
fn ns_input(x: i32, fb: f32, b: &BandCoderFx) -> i32 {
    let fb = fb * (1u32 << 23) as f32;
    let floor = ns_range_pow2(b) as f32;
    let fb = if fb < -floor || fb > floor {
        let lim = ns_range(b) as f32;
        clampf(fb, -lim, lim)
    } else {
        fb
    };
    (x + fb as i32).clamp(-(1 << 24), 1 << 24)
}

/// `f32::clamp` for `lo` ≤ `hi` without its panic path, and without `f32::max`/`min`, which
/// are library calls on the M7's FPU.
#[inline(always)]
fn clampf(v: f32, lo: f32, hi: f32) -> f32 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

/// [`BandCoderFx::range`], the same value in 32-bit arithmetic: [`exp2_q16_to_q30`]'s
/// interpolation product is below 2^32 (table steps < 5.9·10^6, times ≤ 255), and the 64-bit
/// one cost the shaper ~45 cycles a sample on the M7.
#[inline(always)]
fn ns_range(b: &BandCoderFx) -> i32 {
    let x = b.log_step.clamp(-31 * Q16, 0);
    let n = ((-x) + (Q16 - 1)) >> 16;
    let f = x + (n << 16);
    let k = (f >> 8) as usize;
    let r = (f & 255) as u32;
    let lo = EXP2_TAB[k];
    let hi = EXP2_TAB[k + 1];
    let t = lo + (((hi - lo) * r) >> 8);
    b.levels * ((t >> n) >> 7) as i32
}

/// A lower bound of [`BandCoderFx::range`] within a factor 2: levels · 2^floor(log2 step) (no
/// table, no interpolation: the table's entries are ≥ 2^30).
#[inline(always)]
fn ns_range_pow2(b: &BandCoderFx) -> i32 {
    let x = b.log_step.clamp(-31 * Q16, 0);
    let n = ((-x) + (Q16 - 1)) >> 16;
    b.levels * (((1u32 << 30) >> n) >> 7) as i32
}

impl BandShaper {
    pub const fn new(gamma: f32, order: u8, tilt: f32) -> Self {
        let order = if gamma <= 0.0 {
            0
        } else if order as usize > NSB_MAX_ORDER {
            NSB_MAX_ORDER as u8
        } else {
            order
        };
        let mut c = [0.0; NSB_MAX_ORDER + 1];
        c[0] = tilt; // until the first fit: the tilt alone
        BandShaper {
            gamma,
            tilt,
            order,
            taps: order + (tilt != 0.0) as u8,
            hop: NSB_HOP,
            dec: 0,
            pos: order,
            int: false,
            count: 0,
            r: [0.0; NSB_MAX_ORDER + 1],
            x: [0.0; NSB_MAX_ORDER],
            xb: [0.0; NSB_MAX_ORDER + NSB_BATCH],
            e: [0.0; NSB_MAX_ORDER + 1],
            c,
            ci: [0; NSB_MAX_ORDER + 1],
            ei: [0; NSB_MAX_ORDER + 1],
        }
        .with_taps_q28()
    }
    /// `ci` from `c`.
    const fn with_taps_q28(mut self) -> Self {
        let mut k = 0;
        while k <= NSB_MAX_ORDER {
            self.ci[k] = q28(self.c[k]);
            k += 1;
        }
        self
    }
    /// Refit every `hop` band samples (0: [`NSB_HOP`]); autocorrelation `dec` (0: decayed every
    /// sample; d ≥ 1: batched, every d-th sample's lag products; see the type's docs).
    pub const fn with_update(mut self, hop: u8, dec: u8) -> Self {
        self.hop = if hop == 0 { NSB_HOP } else { hop as u16 };
        self.dec = dec;
        self
    }
    /// Integer per-sample feedback (see the type's docs).
    pub const fn with_int(mut self, int: bool) -> Self {
        self.int = int;
        self
    }
    pub fn reset(&mut self) {
        let (hop, dec, int) = (self.hop, self.dec, self.int);
        *self = BandShaper::new(self.gamma, self.order, self.tilt).with_update(0, dec).with_int(int);
        self.hop = hop;
    }
    /// Forget the error history (the coder's signal changed under it: a stereo domain switch).
    pub fn clear_errors(&mut self) {
        self.e = [0.0; NSB_MAX_ORDER + 1];
        self.ei = [0; NSB_MAX_ORDER + 1];
    }
    pub fn active(&self) -> bool {
        self.taps > 0
    }
    /// The coder's input for band sample `x` coded on `b` (the feedback bounded by `b`'s range).
    #[inline]
    pub fn target(&self, x: i32, b: &BandCoderFx) -> i32 {
        ns_input(x, self.feedback(self.taps as usize), b)
    }
    #[inline(always)]
    fn feedback(&self, taps: usize) -> f32 {
        let mut fb = 0f32;
        for k in 0..taps {
            fb += self.c[k] * self.e[k];
        }
        fb
    }
    /// After band sample `x` was coded to `recon`.
    #[inline]
    pub fn update(&mut self, x: i32, recon: i32) {
        self.update_n(self.taps as usize, self.order as usize, x, recon);
    }
    #[inline(always)]
    fn update_n(&mut self, n: usize, p: usize, x: i32, recon: i32) {
        if self.int {
            let e = (recon - x).clamp(-(1 << 23), 1 << 23);
            for k in (1..n).rev() {
                self.ei[k] = self.ei[k - 1];
            }
            if n > 0 {
                self.ei[0] = e;
            }
        } else {
            let e = (recon - x) as f32 * NSB_SCALE;
            for k in (1..n).rev() {
                self.e[k] = self.e[k - 1];
            }
            if n > 0 {
                self.e[0] = clampf(e, -1.0, 1.0);
            }
        }
        if p == 0 {
            return;
        }
        let xf = x as f32 * NSB_SCALE;
        if self.dec == 0 {
            self.r[0] = NSB_LAMBDA * self.r[0] + xf * xf;
            for k in 1..p + 1 {
                self.r[k] = NSB_LAMBDA * self.r[k] + xf * self.x[k - 1];
            }
            for k in (1..p).rev() {
                self.x[k] = self.x[k - 1];
            }
            self.x[0] = xf;
        } else {
            let i = self.pos as usize;
            if i < NSB_MAX_ORDER + NSB_BATCH {
                self.xb[i] = xf;
            }
            self.pos += 1;
            if self.pos as usize == p + NSB_BATCH {
                self.batch(p);
            }
        }
        self.count += 1;
        if self.count >= self.hop {
            self.count = 0;
            self.refit_any(p);
        }
    }
    /// The batched autocorrelation update (out of line: once every 16 samples).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM with the rest of the shipping encoder (rack, `standard` / `clear`)
    #[inline(never)]
    fn batch(&mut self, p: usize) {
        // the common (order, stride) pairs unrolled, their sums in registers
        match (p, self.dec) {
            (4, 1) => self.batch_k::<4, 1>(),
            (4, 2) => self.batch_k::<4, 2>(),
            (3, 1) => self.batch_k::<3, 1>(),
            (2, 1) => self.batch_k::<2, 1>(),
            (2, 2) => self.batch_k::<2, 2>(),
            (1, 1) => self.batch_k::<1, 1>(),
            (p, d) => self.batch_n(p, d as usize),
        }
    }
    /// [`Self::batch_n`] for a fixed order and stride: every lag's sum at once, sample by
    /// sample (P + 1 independent accumulations; one lag after another waited on the FPU's
    /// multiply-add latency at every step).
    #[inline(always)]
    fn batch_k<const P: usize, const D: usize>(&mut self) {
        let mut s = [0f32; 8];
        let mut i = P;
        while i < P + NSB_BATCH {
            let x = self.xb[i];
            for k in 0..P + 1 {
                s[k] += x * self.xb[i - k];
            }
            i += D;
        }
        for k in 0..P + 1 {
            self.r[k] = NSB_LAMBDA16 * self.r[k] + s[k];
        }
        for k in 0..P {
            self.xb[k] = self.xb[NSB_BATCH + k];
        }
        self.pos = P as u8;
    }
    #[inline(always)]
    fn batch_n(&mut self, p: usize, d: usize) {
        let mut s = [0f32; NSB_MAX_ORDER + 1];
        let mut i = p;
        while i < p + NSB_BATCH {
            let x = self.xb[i];
            for k in 0..p + 1 {
                s[k] += x * self.xb[i - k];
            }
            i += d;
        }
        for k in 0..p + 1 {
            self.r[k] = NSB_LAMBDA16 * self.r[k] + s[k];
        }
        for k in 0..p {
            self.xb[k] = self.xb[NSB_BATCH + k];
        }
        self.pos = p as u8;
    }
    /// Code band sample `x` on `b` with the feedback (the shaped encoder's step for a shaped
    /// band), out of line: the unshaped bands' calls stay as cheap as the plain encoder's.
    #[inline(never)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")]
    pub fn code(&mut self, b: &mut FastBandFx, x: i32) -> u32 {
        // the common shapes with their loops unrolled (taps, order); the rest out of line
        match (self.taps, self.order) {
            (4, 4) => self.code_n(b, x, 4, 4),
            (3, 3) => self.code_n(b, x, 3, 3),
            (2, 2) => self.code_n(b, x, 2, 2),
            (1, 1) => self.code_n(b, x, 1, 1),
            (1, 0) => self.code_n(b, x, 1, 0), // a fixed tilt, no fit
            _ => self.code_any(b, x),
        }
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM with the rest of the shipping encoder (rack, `standard` / `clear`)
    #[inline(never)]
    fn code_any(&mut self, b: &mut FastBandFx, x: i32) -> u32 {
        self.code_n(b, x, self.taps as usize, self.order as usize)
    }
    #[inline(always)]
    fn code_n(&mut self, b: &mut FastBandFx, x: i32, n: usize, p: usize) -> u32 {
        // the range again inside encode_recon (~30 cycles): a variant of encode_recon taking
        // it made BandCoderFx::update a second call site, and the shipping encoder's inlining
        // of it moved (+1.5 % on the M7, tools/codec_m7count)
        let input = if self.int {
            let mut acc = 0i64;
            for k in 0..n {
                acc += self.ci[k] as i64 * self.ei[k] as i64;
            }
            let fb = (acc >> NSB_CI_SHIFT) as i32;
            let floor = ns_range_pow2(b);
            let fb = if fb.unsigned_abs() > floor as u32 {
                let lim = ns_range(b);
                fb.clamp(-lim, lim)
            } else {
                fb
            };
            (x + fb).clamp(-(1 << 24), 1 << 24)
        } else {
            ns_input(x, self.feedback(n), b)
        };
        let (code, recon) = b.encode_recon(input);
        self.update_n(n, p, x, recon);
        code
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM with the rest of the shipping encoder (rack, `standard` / `clear`)
    #[inline(never)]
    fn refit_any(&mut self, p: usize) {
        if p < 8 {
            self.refit::<8>();
        } else {
            self.refit::<{ NSB_MAX_ORDER + 1 }>();
        }
    }
    /// Levinson-Durbin on the lag-windowed autocorrelation with a white floor, then the taps
    /// of A(z/γ)·(1 − β z^−1).  `N` > order: the scratch arrays' size.
    #[inline(always)]
    fn refit<const N: usize>(&mut self) {
        let p = self.order as usize;
        let mut r = [0f32; N];
        for k in 0..p + 1 {
            r[k] = self.r[k] * NSB_LAG[k];
        }
        if self.dec > 1 {
            // every dec-th sample summed: the white floor on the same scale
            let s = self.dec as f32;
            for v in r.iter_mut().take(p + 1) {
                *v *= s;
            }
        }
        r[0] = r[0] * 1.0001 + NSB_FLOOR;
        let mut a = [0f32; N];
        let mut err = r[0];
        for i in 1..p + 1 {
            let mut acc = r[i];
            for j in 1..i {
                acc -= a[j] * r[i - j];
            }
            let k = acc / err;
            if !(k.abs() < 1.0) {
                break; // keep the order-(i − 1) fit
            }
            // a[j] − k·a[i − j] for j = 1..i − 1, in place a pair at a time (the same values)
            let (mut j, mut l) = (1, i - 1);
            while j < l {
                let (aj, al) = (a[j], a[l]);
                a[j] = aj - k * al;
                a[l] = al - k * aj;
                j += 1;
                l -= 1;
            }
            if j == l {
                a[j] = a[j] - k * a[j];
            }
            a[i] = k;
            err *= 1.0 - k * k;
        }
        // 1 − C(z) = (1 − Σ g_k z^−k)(1 − β z^−1), g_k = α_k γ^k
        let b = self.tilt;
        let mut g = self.gamma;
        let mut prev = 0f32;
        for k in 0..p {
            let gk = a[k + 1] * g;
            self.c[k] = gk - b * prev + if k == 0 { b } else { 0.0 };
            prev = gk;
            g *= self.gamma;
        }
        if b != 0.0 {
            self.c[p] = -b * prev;
        }
        if self.int {
            for k in 0..p + 1 {
                self.ci[k] = q28(self.c[k]);
            }
        }
    }
}

/// A feedback tap in Q28, rounded and saturated (|c| < 8).
#[inline(always)]
const fn q28(c: f32) -> i32 {
    let v = c * (1u32 << NSB_CI_SHIFT) as f32;
    let v = if v > 2_147_483_520.0 { 2_147_483_520.0 } else if v < -2_147_483_520.0 { -2_147_483_520.0 } else { v };
    (v + if v >= 0.0 { 0.5 } else { -0.5 }) as i32
}

/// Lab (2026-10-15): [`SubbandAdpcmFx`] with in-band noise feedback in its encoder
/// ([`BandShaper`], `Config::ns_gamma` / `ns_order`).  Same stream, same decoder: the
/// decoder half is the shipping one, untouched.  Not with a trellis (none in fixed point).
#[derive(Clone)]
pub struct SubbandAdpcmNsFx {
    inner: SubbandAdpcmFx,
    ns: [[BandShaper; 4]; 2],
    switches: u32,
}

impl SubbandAdpcmNsFx {
    pub fn new(cfg: Config) -> Self {
        SubbandAdpcmNsFx { inner: SubbandAdpcmFx::new(cfg), ns: Self::shapers(&cfg), switches: 0 }
    }
    /// The band shapers `cfg` asks for, channel A's then B's (`ns_a_only`: B's off).
    fn shapers(cfg: &Config) -> [[BandShaper; 4]; 2] {
        let mk = |k: usize, on: bool| Self::shaper(cfg, k, on);
        let b = !cfg.ns_a_only;
        [[mk(0, true), mk(1, true), mk(2, true), mk(3, true)], [mk(0, b), mk(1, b), mk(2, b), mk(3, b)]]
    }
    /// [`Self::new`] built straight into `slot` (see [`SubbandAdpcmFx::new_in`]).
    pub fn new_in(slot: &mut core::mem::MaybeUninit<Self>, cfg: Config) -> &mut Self {
        // SAFETY: a MaybeUninit's pointer is valid and aligned; write_at writes every field
        unsafe {
            Self::write_at(slot.as_mut_ptr(), cfg);
            slot.assume_init_mut()
        }
    }
    /// [`Self::new`] written into `p` a part at a time (the rack builds its codecs in place):
    /// the inner codec through its own `write_at`, then one shaper at a time, so the largest
    /// temporary is one shaper, not the ~4.3 KB set.  The same state as `new`, field for field.
    ///
    /// # Safety
    /// `p` is valid for writes and aligned.
    #[inline(never)]
    pub unsafe fn write_at(p: *mut Self, cfg: Config) {
        // every field is written below: adding one to SubbandAdpcmNsFx fails this pattern
        let _ = |c: &Self| {
            let SubbandAdpcmNsFx { inner: _, ns: _, switches: _ } = c;
        };
        use core::ptr::addr_of_mut;
        SubbandAdpcmFx::write_at(addr_of_mut!((*p).inner), cfg);
        let ns = addr_of_mut!((*p).ns) as *mut BandShaper;
        let b = !cfg.ns_a_only;
        for ch in 0..2 {
            for k in 0..4 {
                let on = ch == 0 || b;
                ns.add(ch * 4 + k).write(Self::shaper(&cfg, k, on));
            }
        }
        addr_of_mut!((*p).switches).write(0);
    }
    /// Band `k`'s shaper (`on` false: off, as channel B's with `ns_a_only`).
    fn shaper(cfg: &Config, k: usize, on: bool) -> BandShaper {
        let g = if on { cfg.ns_gamma[k] } else { 0.0 };
        let t = if on { cfg.ns_tilt[k] } else { 0.0 };
        BandShaper::new(g, cfg.ns_order, t).with_update(cfg.ns_hop, cfg.ns_dec).with_int(cfg.ns_int)
    }
    pub fn inner(&self) -> &SubbandAdpcmFx {
        &self.inner
    }
    /// The inner (shipping) codec, whose decoder half this codec's decoder is.
    pub fn inner_mut(&mut self) -> &mut SubbandAdpcmFx {
        &mut self.inner
    }
}

impl Encoder for SubbandAdpcmNsFx {
    fn bits_per_group(&self) -> u32 {
        self.inner.bits_per_group()
    }
    fn algorithmic_delay(&self) -> u32 {
        self.inner.algorithmic_delay()
    }
    fn resync_bits(&self) -> u8 {
        self.inner.resync_bits()
    }
    fn resync_field(&mut self, period: u32) -> u32 {
        self.inner.resync_field(period)
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        // the shaped bands out of line (BandShaper::code), the rest as the plain encoder, inlined
        // (as one function it ran its whole prologue for every band, shaped or not: ~1k of the
        // first build's +5.0k cycles a block on the M7)
        let bits = self.inner.encode_with(left, right, Shaped(&mut self.ns));
        if self.inner.switches != self.switches {
            // a stereo domain switch: the band signals changed under the shapers
            self.switches = self.inner.switches;
            for ch in &mut self.ns {
                for s in ch {
                    s.clear_errors();
                }
            }
        }
        bits
    }
    fn channels(&self) -> u8 {
        Encoder::channels(&self.inner)
    }
    fn reset(&mut self) {
        Encoder::reset(&mut self.inner);
        for ch in &mut self.ns {
            for s in ch {
                s.reset();
            }
        }
        self.switches = 0;
    }
    fn side_info(&self) -> u8 {
        self.inner.side_info()
    }
}

impl Decoder for SubbandAdpcmNsFx {
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        self.inner.decode(bits, left, right)
    }
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        self.inner.conceal(left, right)
    }
    fn reset(&mut self) {
        Decoder::reset(&mut self.inner)
    }
    fn apply_resync(&mut self, period: u32, field: u32) {
        self.inner.apply_resync(period, field)
    }
    fn apply_side_info(&mut self, info: u8) {
        self.inner.apply_side_info(info)
    }
}

// ------------------------------------------------------------- full band

/// The fixed-point full-band ADPCM codec: [`crate::fullband::FullbandAdpcm`]'s structure
/// (one band coder per channel, first-order pre-emphasis, no filter bank, zero delay) on
/// [`BandCoderFx`].  The float one costs the pack's decoder core 315 us of every 333 us
/// block for `fb384`, so `direct` mode ran late and most blocks went stale (2026-09-30).
/// Both ends must use this one: an ADPCM decoder tracks its encoder's arithmetic.
/// Construct with any [`crate::fullband::presets`] config.  `Clone` as [`SubbandAdpcmFx`].
#[derive(Clone)]
pub struct FullbandAdpcmFx {
    cfg: crate::fullband::Config,
    a: FastBandFx,
    b: FastBandFx,
    /// Noise shaping on (`Config::shape` ≠ 0): off, the shapers are not called at all.
    shaped: bool,
    preemph: i32, // Q15
    pre: [i32; 2],
    de: [i32; 2],
    /// Encoder-side noise shapers, one a channel (`Config::shape`).
    shapers: [NoiseShaper; 2],
}

/// Window, hop and order of the noise shaper's LPC.
const NS_WIN: usize = 256;
const NS_HOP: usize = 128;
const NS_ORDER: usize = 16;

/// Welch (parabolic) analysis window.
static NS_WELCH: [f32; NS_WIN] = {
    let mut w = [0f32; NS_WIN];
    let half = NS_WIN as f32 / 2.0;
    let mut i = 0;
    while i < NS_WIN {
        let t = (i as f32 + 0.5 - half) / half;
        w[i] = 1.0 - t * t;
        i += 1;
    }
    w
};
/// Gaussian lag window, ~60 Hz (exp(−x), x ≤ 0.008: three Taylor terms are exact to f32).
static NS_LAG: [f32; NS_ORDER + 1] = {
    let mut l = [1f32; NS_ORDER + 1];
    let w = 2.0 * core::f32::consts::PI * 60.0 / 48_000.0;
    let mut k = 0;
    while k <= NS_ORDER {
        let x = 0.5 * (w * k as f32) * (w * k as f32);
        l[k] = 1.0 - x + x * x / 2.0 - x * x * x / 6.0;
        k += 1;
    }
    l
};
/// Refit phases handed out to shapers, so the rack's four (two mixes, two channels) never
/// refit on the same block: four at once made 445 us steps and underran the transmitter.
static NS_PHASE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Encoder-side noise feedback for the full-band coder: the coder's output error is shaped
/// by N(z) = A(z/γ2)/A(z/γ1), A a 16th-order LPC of the recent input (γ2 = 0: 1/A(z/γ1)),
/// so it follows the signal's own spectral envelope, low where the music is quiet.  No
/// lookahead: the LPC is of samples already coded and the feedback is of past errors, so
/// it adds no delay.  f32 (the rack's M7 has an FPU; the pack never encodes).
#[derive(Clone)]
struct NoiseShaper {
    gamma: f32,
    gamma2: f32,
    /// d = (N − 1)·q: d[n] = Σ pole_k d[n−k] + Σ zero_k q[n−k], pole_k = α_k γ1^k,
    /// zero_k = α_k (γ1^k − γ2^k).
    pole: [f32; NS_ORDER],
    zero: [f32; NS_ORDER],
    /// Past d and q (q = reconstruction − target), mirrored rings, newest at `pos`.
    d: [f32; 2 * NS_ORDER],
    q: [f32; 2 * NS_ORDER],
    pos: usize,
    /// This sample's d, from `target` to `update`.
    pending: f32,
    /// Input history, mirrored: the last NS_WIN inputs in order are hist[hpos..hpos + NS_WIN].
    hist: [f32; 2 * NS_WIN],
    hpos: usize,
    count: usize,
}

impl NoiseShaper {
    fn new(gamma: f32, gamma2: f32) -> Self {
        let phase = NS_PHASE.fetch_add(NS_HOP as u32 / 4, core::sync::atomic::Ordering::Relaxed) as usize % NS_HOP;
        NoiseShaper {
            gamma,
            gamma2,
            pole: [0.0; NS_ORDER],
            zero: [0.0; NS_ORDER],
            d: [0.0; 2 * NS_ORDER],
            q: [0.0; 2 * NS_ORDER],
            pos: 0,
            pending: 0.0,
            hist: [0.0; 2 * NS_WIN],
            hpos: 0,
            count: phase,
        }
    }
    fn reset(&mut self) {
        let (g, g2, c) = (self.gamma, self.gamma2, self.count % NS_HOP);
        *self = NoiseShaper::new(g, g2);
        self.count = c;
    }
    /// The coder's target for input `x`: x plus the shaped past error.
    #[inline]
    fn target(&mut self, x: i32) -> i32 {
        if self.gamma == 0.0 {
            return x;
        }
        let (dw, qw) = (&self.d[self.pos..self.pos + NS_ORDER], &self.q[self.pos..self.pos + NS_ORDER]);
        let mut fb = 0f32;
        for k in 0..NS_ORDER {
            fb += self.pole[k] * dw[k] + self.zero[k] * qw[k];
        }
        // the feedback is a fraction of the noise; bound it so a bad LPC cannot run away
        let fb = fb.clamp(-(1 << 21) as f32, (1 << 21) as f32);
        self.pending = fb;
        (x as i64 + fb as i64).clamp(-(1 << 23), (1 << 23) - 1) as i32
    }
    /// After coding `x` (the input before shaping) to `recon`.
    #[inline]
    fn update(&mut self, x: i32, recon: i32) {
        if self.gamma == 0.0 {
            return;
        }
        let e = (recon as i64 - x as i64).clamp(-(1 << 22), 1 << 22) as f32;
        let d = self.pending;
        let q = (e - d).clamp(-(1 << 22) as f32, (1 << 22) as f32);
        self.pos = if self.pos == 0 { NS_ORDER - 1 } else { self.pos - 1 };
        self.d[self.pos] = d;
        self.d[self.pos + NS_ORDER] = d;
        self.q[self.pos] = q;
        self.q[self.pos + NS_ORDER] = q;
        let xf = x as f32;
        self.hist[self.hpos] = xf;
        self.hist[self.hpos + NS_WIN] = xf;
        self.hpos = if self.hpos + 1 == NS_WIN { 0 } else { self.hpos + 1 };
        self.count += 1;
        if self.count >= NS_HOP {
            self.count = 0;
            self.refit();
        }
    }
    /// LPC of the last NS_WIN inputs (Welch window, lag window, −40 dB white floor, Levinson).
    fn refit(&mut self) {
        let mut xw = [0f32; NS_WIN];
        let src = &self.hist[self.hpos..self.hpos + NS_WIN];
        for i in 0..NS_WIN {
            xw[i] = src[i] * NS_WELCH[i];
        }
        let mut r = [0f32; NS_ORDER + 1];
        for k in 0..=NS_ORDER {
            let (a, b) = (&xw[k..], &xw[..NS_WIN - k]);
            let mut acc = 0f32;
            for i in 0..NS_WIN - k {
                acc += a[i] * b[i];
            }
            r[k] = acc * NS_LAG[k];
        }
        if r[0] <= 1.0 {
            self.pole = [0.0; NS_ORDER];
            self.zero = [0.0; NS_ORDER];
            return; // silence: nothing to shape around
        }
        r[0] *= 1.0001;
        // Levinson-Durbin: a[1..=p] with A(z) = 1 − Σ a_k z^−k
        let mut a = [0f32; NS_ORDER + 1];
        let mut tmp = [0f32; NS_ORDER + 1];
        let mut err = r[0];
        for i in 1..=NS_ORDER {
            let mut acc = r[i];
            for j in 1..i {
                acc -= a[j] * r[i - j];
            }
            let k = acc / err;
            if !(k.abs() < 1.0) {
                self.pole = [0.0; NS_ORDER];
                self.zero = [0.0; NS_ORDER];
                return;
            }
            tmp[..i].copy_from_slice(&a[..i]);
            a[i] = k;
            for j in 1..i {
                a[j] = tmp[j] - k * tmp[i - j];
            }
            err *= 1.0 - k * k;
        }
        let (mut g1, mut g2) = (self.gamma, self.gamma2);
        for k in 0..NS_ORDER {
            self.pole[k] = a[k + 1] * g1;
            self.zero[k] = a[k + 1] * (g1 - g2);
            g1 *= self.gamma;
            g2 *= self.gamma2;
        }
    }
}

impl FullbandAdpcmFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    pub fn new(cfg: crate::fullband::Config) -> Self {
        // the float version's with_all4(bits, order, adapt, 0.5, 0.5, floor, mu, 0.0, no dither,
        // no noise feedback, leaks)
        let mk = |bits: u8| FastBandFx::new(BandCoderFx::new(bits, cfg.pred_order, cfg.adapt, 0.5, 0.5, cfg.floor, cfg.mu, 0.0, cfg.leaks));
        FullbandAdpcmFx {
            cfg,
            a: mk(cfg.bits_a),
            b: mk(cfg.bits_b),
            shaped: cfg.shape != 0.0,
            preemph: (cfg.preemph * 32768.0 + 0.5) as i32,
            pre: [0; 2],
            de: [0; 2],
            shapers: [NoiseShaper::new(cfg.shape, cfg.shape_zero), NoiseShaper::new(cfg.shape, cfg.shape_zero)],
        }
    }
    /// [`Self::new`] built straight into `slot` (see [`SubbandAdpcmFx::new_in`]); the largest
    /// temporary is one noise shaper (~4.4 KB).
    pub fn new_in(slot: &mut core::mem::MaybeUninit<Self>, cfg: crate::fullband::Config) -> &mut Self {
        // SAFETY: a MaybeUninit's pointer is valid and aligned; write_at writes every field
        unsafe {
            Self::write_at(slot.as_mut_ptr(), cfg);
            slot.assume_init_mut()
        }
    }
    /// [`Self::new`] over this codec, in place (a mode change).
    pub fn rebuild(&mut self, cfg: crate::fullband::Config) {
        // SAFETY: from a &mut; the old value needs no drop (no field has one)
        unsafe { Self::write_at(self, cfg) }
    }
    /// [`Self::new`] written into `p` a part at a time; whatever was there is overwritten, not
    /// dropped.  The same state as `new`, field for field (the shapers take their phases in
    /// the same order).
    ///
    /// # Safety
    /// `p` is valid for writes and aligned.
    #[inline(never)]
    pub unsafe fn write_at(p: *mut Self, cfg: crate::fullband::Config) {
        // every field is written below: adding one to FullbandAdpcmFx fails this pattern
        let _ = |c: &Self| {
            let FullbandAdpcmFx { cfg: _, a: _, b: _, shaped: _, preemph: _, pre: _, de: _, shapers: _ } = c;
        };
        use core::ptr::addr_of_mut;
        let mk = |bits: u8| FastBandFx::new(BandCoderFx::new(bits, cfg.pred_order, cfg.adapt, 0.5, 0.5, cfg.floor, cfg.mu, 0.0, cfg.leaks));
        addr_of_mut!((*p).cfg).write(cfg);
        addr_of_mut!((*p).a).write(mk(cfg.bits_a));
        addr_of_mut!((*p).b).write(mk(cfg.bits_b));
        addr_of_mut!((*p).shaped).write(cfg.shape != 0.0);
        addr_of_mut!((*p).preemph).write((cfg.preemph * 32768.0 + 0.5) as i32);
        addr_of_mut!((*p).pre).write([0; 2]);
        addr_of_mut!((*p).de).write([0; 2]);
        let shapers = addr_of_mut!((*p).shapers) as *mut NoiseShaper;
        for k in 0..2 {
            shapers.add(k).write(NoiseShaper::new(cfg.shape, cfg.shape_zero));
        }
    }
    /// One channel's four samples, unshaped.
    #[inline(never)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn encode_run(c: &mut FastBandFx, x: &[i32; GROUP], codes: &mut [u32; GROUP]) {
        if c.levels == 8 {
            // 4-bit codes, every shipping preset: the quantiser's steps without a dispatch
            for i in 0..GROUP {
                codes[i] = c.encode_recon_4bit(x[i]).0;
            }
        } else {
            for i in 0..GROUP {
                codes[i] = c.encode_recon(x[i]).0;
            }
        }
    }
    /// One channel's four samples through its noise shaper (lab presets; the coder out of line:
    /// this path is not worth its code size).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn encode_shaped(c: &mut FastBandFx, sh: &mut NoiseShaper, x: &[i32; GROUP], codes: &mut [u32; GROUP]) {
        #[inline(never)]
        fn one(c: &mut FastBandFx, t: i32) -> (u32, i32) {
            c.encode_recon(t)
        }
        for i in 0..GROUP {
            let t = sh.target(x[i]);
            let (code, recon) = one(c, t);
            sh.update(x[i], recon);
            codes[i] = code;
        }
    }
    /// One channel's four codes.
    #[inline(never)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn decode_run(c: &mut FastBandFx, codes: &[u32; GROUP], y: &mut [i32; GROUP]) {
        for i in 0..GROUP {
            y[i] = c.decode(codes[i]);
        }
    }
    /// The plane layout's 32-bit case: the protected run and the rest each ≤ 32 bits, every
    /// code with at least one protected and one unprotected bit (fb384, fb192m, fb384ms).
    /// (protected bits a and b, rest a and b) or None for the general u64 packing.
    #[inline(always)]
    fn planes32(&self) -> Option<(u32, u32, u32, u32)> {
        let cfg = &self.cfg;
        let pa = cfg.bits_a.min(crate::fullband::PROTECTED_MSBS) as u32;
        let pb = if cfg.mono { 0 } else { cfg.bits_b.min(crate::fullband::PROTECTED_MSBS) as u32 };
        let ra = cfg.bits_a as u32 - pa;
        let rb = if cfg.mono { 0 } else { cfg.bits_b as u32 - pb };
        let ok = GROUP as u32 * (pa + pb) <= 32
            && GROUP as u32 * (ra + rb) <= 32
            && pa >= 1
            && ra >= 1
            && (cfg.mono || (pb >= 1 && rb >= 1));
        if ok {
            Some((pa, pb, ra, rb))
        } else {
            None
        }
    }
    /// [`crate::fullband::pack_planes`] of the interleaved codes (A, B a sample; A only, mono).
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn pack(&self, ca: &[u32; GROUP], cb: &[u32; GROUP]) -> GroupBits {
        if let Some((pa, pb, ra, rb)) = self.planes32() {
            let (ma, mb) = ((1u32 << ra) - 1, (1u32 << rb) - 1);
            let (mut hi, mut lo) = (0u32, 0u32);
            for i in 0..GROUP {
                hi = (hi << pa) | (ca[i] >> ra);
                lo = (lo << ra) | (ca[i] & ma);
                if !self.cfg.mono {
                    hi = (hi << pb) | (cb[i] >> rb);
                    lo = (lo << rb) | (cb[i] & mb);
                }
            }
            let lo_len = GROUP as u32 * (ra + rb);
            let len = GROUP as u32 * (pa + pb + ra + rb);
            return GroupBits { bits: (((hi as u64) << lo_len) | lo as u64) as u128, len: len as u8 };
        }
        let mut codes = [0u32; 2 * GROUP];
        for i in 0..GROUP {
            if self.cfg.mono {
                codes[i] = ca[i];
            } else {
                codes[2 * i] = ca[i];
                codes[2 * i + 1] = cb[i];
            }
        }
        crate::fullband::pack_planes(&self.cfg, &codes)
    }
    /// [`crate::fullband::unpack_planes`], de-interleaved.
    #[inline(always)]
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn unpack(&self, bits: GroupBits) -> ([u32; GROUP], [u32; GROUP]) {
        let (mut ca, mut cb) = ([0u32; GROUP], [0u32; GROUP]);
        if let Some((pa, pb, ra, rb)) = self.planes32() {
            let total = GROUP as u32 * (pa + pb + ra + rb);
            // right-align what arrived as if the whole group had (a short group's missing bits
            // read as zero), as unpack_planes
            let word = if (bits.len as u32) >= total { bits.bits as u64 } else { (bits.bits as u64) << (total - bits.len as u32) };
            let lo_len = GROUP as u32 * (ra + rb);
            let mut hl = GROUP as u32 * (pa + pb);
            let mut ll = lo_len;
            let hi = (word >> lo_len) as u32 & (((1u64 << hl) - 1) as u32);
            let lo = word as u32 & (((1u64 << ll) - 1) as u32);
            let (ma, mb, ha, hb) = ((1u32 << ra) - 1, (1u32 << rb) - 1, (1u32 << pa) - 1, (1u32 << pb) - 1);
            for i in 0..GROUP {
                hl -= pa;
                ll -= ra;
                ca[i] = (((hi >> hl) & ha) << ra) | ((lo >> ll) & ma);
                if !self.cfg.mono {
                    hl -= pb;
                    ll -= rb;
                    cb[i] = (((hi >> hl) & hb) << rb) | ((lo >> ll) & mb);
                }
            }
            return (ca, cb);
        }
        let c = crate::fullband::unpack_planes(&self.cfg, bits);
        for i in 0..GROUP {
            if self.cfg.mono {
                ca[i] = c[i];
            } else {
                ca[i] = c[2 * i];
                cb[i] = c[2 * i + 1];
            }
        }
        (ca, cb)
    }
    /// Test hook: the noise shapers' refit phases (`fx_direct_ref`'s comparison).
    #[cfg(test)]
    pub(crate) fn shaper_phases(&self) -> [usize; 2] {
        [self.shapers[0].count, self.shapers[1].count]
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn emit(&mut self, ya: [i32; GROUP], yb: [i32; GROUP], left: &mut Group, right: &mut Group) {
        let alpha = self.preemph as i64;
        for i in 0..GROUP {
            let (mut oa, mut ob) = (ya[i], yb[i]);
            if alpha != 0 {
                oa = oa.wrapping_add(((alpha * self.de[0] as i64) >> 15) as i32);
                ob = ob.wrapping_add(((alpha * self.de[1] as i64) >> 15) as i32);
                self.de = [oa, ob];
            }
            let (l, r) = if self.cfg.mono {
                (oa, oa)
            } else if self.cfg.mid_side {
                (oa.wrapping_add(ob), oa.wrapping_sub(ob))
            } else {
                (oa, ob)
            };
            left[i] = clamp24(l);
            right[i] = clamp24(r);
        }
    }
}

impl Encoder for FullbandAdpcmFx {
    fn bits_per_group(&self) -> u32 {
        (GROUP as u32) * (self.cfg.bits_a as u32 + self.cfg.bits_b as u32)
    }
    fn algorithmic_delay(&self) -> u32 {
        0
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        let alpha = self.preemph as i64;
        let mut xa = [0i32; GROUP];
        let mut xb = [0i32; GROUP];
        for i in 0..GROUP {
            let (l, r) = (left[i], right[i]);
            let (mut va, mut vb) = if self.cfg.mono {
                (l, 0)
            } else if self.cfg.mid_side {
                ((l + r) >> 1, (l - r) >> 1)
            } else {
                (l, r)
            };
            if alpha != 0 {
                let (pa, pb) = (va, vb);
                va = pa - ((alpha * self.pre[0] as i64) >> 15) as i32;
                vb = pb - ((alpha * self.pre[1] as i64) >> 15) as i32;
                self.pre = [pa, pb];
            }
            xa[i] = va;
            xb[i] = vb;
        }
        // the channels are independent (coders and shapers): each coded as a run of four
        let mut ca = [0u32; GROUP];
        let mut cb = [0u32; GROUP];
        if self.shaped {
            Self::encode_shaped(&mut self.a, &mut self.shapers[0], &xa, &mut ca);
            if !self.cfg.mono {
                Self::encode_shaped(&mut self.b, &mut self.shapers[1], &xb, &mut cb);
            }
        } else {
            Self::encode_run(&mut self.a, &xa, &mut ca);
            if !self.cfg.mono {
                Self::encode_run(&mut self.b, &xb, &mut cb);
            }
        }
        // the float codec's layout: every code's top bits first (the BCH-protected run)
        self.pack(&ca, &cb)
    }
    fn channels(&self) -> u8 {
        if self.cfg.mono {
            1
        } else {
            2
        }
    }
    fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
        self.pre = [0; 2];
        for s in &mut self.shapers {
            s.reset();
        }
    }
}

impl Decoder for FullbandAdpcmFx {
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        let (ca, cb) = self.unpack(bits);
        let mut ya = [0i32; GROUP];
        let mut yb = [0i32; GROUP];
        Self::decode_run(&mut self.a, &ca, &mut ya);
        if !self.cfg.mono {
            Self::decode_run(&mut self.b, &cb, &mut yb);
        }
        self.emit(ya, yb, left, right);
    }
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_codec_fx")] // runs from RAM (see module docs)
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        let mut ya = [0i32; GROUP];
        let mut yb = [0i32; GROUP];
        for i in 0..GROUP {
            ya[i] = self.a.conceal();
        }
        for i in 0..GROUP {
            yb[i] = self.b.conceal();
        }
        self.emit(ya, yb, left, right);
    }
    fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
        self.de = [0; 2];
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::sbadpcm::{presets, SubbandAdpcm};
    use crate::FULL_SCALE;
    use std::vec::Vec;

    #[test]
    fn exp2_and_log2_tables_agree_with_the_float_helpers() {
        for x in [-14.0f32, -13.37, -9.0, -5.5, -2.0, -0.01] {
            let got = exp2_q16_to_q30(q16(x)) as f32 / Q30 as f32;
            let want = exp2f(x);
            assert!((got - want).abs() / want < 3e-5, "exp2({x}) {got} vs {want}");
            let back = log2_q30_to_q16(exp2_q16_to_q30(q16(x))) as f32 / Q16 as f32;
            assert!((back - x).abs() < 2e-4, "log2(exp2({x})) = {back}");
        }
    }

    /// Encode and decode `n` groups of a stereo signal (segments of L only, R only, M, S and
    /// noise; side info every 4 groups, a concealment every 97) with two codec pairs, asserting
    /// every code and sample matches.
    fn same_output<E: Encoder + Decoder>(x: &mut E, y: &mut E, dx: &mut E, dy: &mut E, n: usize) {
        let mut seed = 0x1234_5678u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed as i32) >> 9
        };
        let mut ph = 0f32;
        for g in 0..n {
            let (mut l, mut r) = ([0i32; GROUP], [0i32; GROUP]);
            for i in 0..GROUP {
                let t = tri(&mut ph, 0.031, 0.5);
                let w = noise();
                (l[i], r[i]) = match (g / 300) % 5 {
                    0 => (t, 0),
                    1 => (0, t),
                    2 => (t, t),
                    3 => (t, -t),
                    _ => (w, noise()),
                };
            }
            let (bx, by) = (x.encode(&l, &r), y.encode(&l, &r));
            assert_eq!(bx, by, "group {g}");
            if g % 4 == 0 {
                assert_eq!(x.side_info(), y.side_info(), "group {g}");
                dx.apply_side_info(x.side_info());
                dy.apply_side_info(y.side_info());
            }
            let (mut a, mut b, mut c, mut d) = ([0; GROUP], [0; GROUP], [0; GROUP], [0; GROUP]);
            if g % 97 == 96 {
                dx.conceal(&mut a, &mut b);
                dy.conceal(&mut c, &mut d);
            } else {
                dx.decode(bx, &mut a, &mut b);
                dy.decode(by, &mut c, &mut d);
            }
            assert_eq!((a, b), (c, d), "group {g}");
        }
    }

    #[test]
    fn in_place_construction_matches_new() {
        let subband = presets::ALL.iter().map(|(_, c)| *c).chain([presets::SB372MS, presets::SB372MS_M168, presets::SB372RS_M168]);
        for cfg in subband {
            let (mut s1, mut s2) = (core::mem::MaybeUninit::uninit(), core::mem::MaybeUninit::uninit());
            let mut x = SubbandAdpcmFx::new(cfg);
            let y = SubbandAdpcmFx::new_in(&mut s1, cfg);
            let mut dx = SubbandAdpcmFx::new(cfg);
            let dy = SubbandAdpcmFx::new_in(&mut s2, cfg);
            same_output(&mut x, y, &mut dx, dy, 3000);
            // rebuilt over a used codec of another preset: as good as new
            let other = if cfg.mono { presets::SB372MS } else { presets::SB192M };
            let (mut y, mut dy) = (SubbandAdpcmFx::new(other), SubbandAdpcmFx::new(other));
            same_output(&mut y.clone(), &mut y, &mut dy.clone(), &mut dy, 500);
            y.rebuild(cfg);
            dy.rebuild(cfg);
            let (mut x, mut dx) = (SubbandAdpcmFx::new(cfg), SubbandAdpcmFx::new(cfg));
            same_output(&mut x, &mut y, &mut dx, &mut dy, 3000);
        }
        for (_, cfg) in crate::fullband::presets::ALL.iter().chain(crate::fullband::presets::LAB.iter()) {
            let cfg = *cfg;
            let (mut s1, mut s2) = (core::mem::MaybeUninit::uninit(), core::mem::MaybeUninit::uninit());
            let mut x = FullbandAdpcmFx::new(cfg);
            let y = FullbandAdpcmFx::new_in(&mut s1, cfg);
            let mut dx = FullbandAdpcmFx::new(cfg);
            let dy = FullbandAdpcmFx::new_in(&mut s2, cfg);
            // each shaper takes the next phase from a shared counter: give both the same
            for k in 0..2 {
                y.shapers[k].count = x.shapers[k].count;
                dy.shapers[k].count = dx.shapers[k].count;
            }
            same_output(&mut x, y, &mut dx, dy, 3000);
        }
    }

    /// The shaped encoder built in place (the rack's codecs, `MixCodec::write_at`), fresh and
    /// over a used state of another preset: the same codes as `new`.
    #[test]
    fn shaped_in_place_construction_matches_new() {
        let a_only = Config { ns_a_only: true, ..presets::SB372HF_A_NSC };
        for cfg in [
            presets::SB372HF_A_NSC,
            presets::SB372HF_C_NSC,
            presets::SB372HF_A_NSC2,
            presets::SB372HF_A_NS,
            presets::SB372HF_A_NST,
            a_only,
        ] {
            let (mut s1, mut s2) = (core::mem::MaybeUninit::uninit(), core::mem::MaybeUninit::uninit());
            let mut x = SubbandAdpcmNsFx::new(cfg);
            let y = SubbandAdpcmNsFx::new_in(&mut s1, cfg);
            let mut dx = SubbandAdpcmNsFx::new(cfg);
            let dy = SubbandAdpcmNsFx::new_in(&mut s2, cfg);
            same_output(&mut x, y, &mut dx, dy, 3000);
            let mut used = SubbandAdpcmNsFx::new(presets::SB372HF_C_NS);
            same_output(&mut used.clone(), &mut used, &mut SubbandAdpcmNsFx::new(cfg), &mut SubbandAdpcmNsFx::new(cfg), 500);
            // SAFETY: from a &mut; nothing in the codec needs a drop
            unsafe { SubbandAdpcmNsFx::write_at(&mut used, cfg) };
            let (mut x, mut dx, mut dy) = (SubbandAdpcmNsFx::new(cfg), SubbandAdpcmNsFx::new(cfg), SubbandAdpcmNsFx::new(cfg));
            same_output(&mut x, &mut used, &mut dx, &mut dy, 3000);
        }
    }

    fn tri(ph: &mut f32, step: f32, amp: f32) -> i32 {
        *ph += step;
        (((*ph % 2.0) - 1.0) * amp * FULL_SCALE as f32) as i32
    }

    fn snr(cfg: Config, fixed: bool, n: usize) -> f64 {
        let (mut ef, mut df) = (SubbandAdpcm::new(cfg), SubbandAdpcm::new(cfg));
        let (mut ex, mut dx) = (SubbandAdpcmFx::new(cfg), SubbandAdpcmFx::new(cfg));
        let delay = ef.algorithmic_delay() as usize;
        let (mut ph, mut ph2) = (0f32, 0f32);
        let (mut inl, mut inr, mut outl, mut outr) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for _ in 0..n {
            let mut l = [0i32; GROUP];
            let mut r = [0i32; GROUP];
            for i in 0..GROUP {
                let a = tri(&mut ph, 0.05, 0.4);
                let b = tri(&mut ph2, 0.013, 0.2);
                l[i] = a + b / 3;
                r[i] = a / 2 - b;
            }
            let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
            if fixed {
                let bits = ex.encode(&l, &r);
                dx.decode(bits, &mut dl, &mut dr);
                assert_eq!(ex.stereo_mode(), dx.stereo_mode());
            } else {
                let bits = ef.encode(&l, &r);
                df.decode(bits, &mut dl, &mut dr);
            }
            inl.extend_from_slice(&l);
            inr.extend_from_slice(&r);
            outl.extend_from_slice(&dl);
            outr.extend_from_slice(&dr);
        }
        let (mut sig, mut err) = (0f64, 0f64);
        for i in 4000..inl.len() - delay {
            let (x, y) = (inl[i] as f64, inr[i] as f64);
            let (u, v) = (outl[i + delay] as f64, outr[i + delay] as f64);
            sig += x * x + y * y;
            err += (x - u).powi(2) + (y - v).powi(2);
        }
        10.0 * (sig / err).log10()
    }

    fn fullband_snr(cfg: crate::fullband::Config, fixed: bool, n: usize, lose_every: usize) -> f64 {
        use crate::fullband::FullbandAdpcm;
        let (mut ef, mut df) = (FullbandAdpcm::new(cfg), FullbandAdpcm::new(cfg));
        let (mut ex, mut dx) = (FullbandAdpcmFx::new(cfg), FullbandAdpcmFx::new(cfg));
        let (mut sig, mut err) = (0f64, 0f64);
        let mut seed = 0x2545_f491u32;
        for g in 0..n {
            let mut l = [0i32; GROUP];
            let mut r = [0i32; GROUP];
            for i in 0..GROUP {
                // music-like: two tones and a little noise (a full-band coder at 4 bits a
                // sample has no business coding the sub-band test's harmonic-rich triangles)
                let t = (g * GROUP + i) as f32 / 48_000.0;
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let nz = (seed as i32 >> 8) as f32 / (1 << 23) as f32 * 0.005;
                let a = 0.3 * (2.0 * core::f32::consts::PI * 440.0 * t).sin();
                let b = 0.15 * (2.0 * core::f32::consts::PI * 1700.0 * t).sin();
                l[i] = ((a + b + nz) * FULL_SCALE as f32) as i32;
                r[i] = ((a * 0.5 - b + nz) * FULL_SCALE as f32) as i32;
            }
            let lost = lose_every != 0 && g % lose_every == 0;
            let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
            if fixed {
                let bits = ex.encode(&l, &r);
                if lost {
                    dx.conceal(&mut dl, &mut dr);
                } else {
                    dx.decode(bits, &mut dl, &mut dr);
                }
            } else {
                let bits = ef.encode(&l, &r);
                if lost {
                    df.conceal(&mut dl, &mut dr);
                } else {
                    df.decode(bits, &mut dl, &mut dr);
                }
            }
            if g >= 1000 {
                for i in 0..GROUP {
                    let (x, y) = (l[i] as f64, if cfg.mono { l[i] } else { r[i] } as f64);
                    sig += x * x + y * y;
                    err += (x - dl[i] as f64).powi(2) + (y - dr[i] as f64).powi(2);
                }
            }
        }
        10.0 * (sig / err).log10()
    }

    /// The fixed-point full-band codec is no more than a dB worse than the float one on every
    /// preset, clean and with a lost group in every 500 (concealed, then recovered).  (It
    /// comes out ahead on fb384, 41.2 against 39.5 dB clean: its leaks are fixed shifts.)
    #[test]
    fn fullband_matches_the_float_codec_within_a_db() {
        // (shaped presets excluded: noise shaping raises the noise power by design, and the float
        // codec does not shape)
        for (name, cfg) in crate::fullband::presets::ALL.iter().chain(crate::fullband::presets::LAB.iter()).filter(|(_, c)| c.shape == 0.0) {
            for lose in [0, 500] {
                let f = fullband_snr(*cfg, false, 6000, lose);
                let x = fullband_snr(*cfg, true, 6000, lose);
                assert!(x > 10.0, "{name} lose {lose}: fixed {x:.2} dB");
                assert!(x > f - 1.0, "{name} lose {lose}: float {f:.2} dB, fixed {x:.2} dB");
            }
        }
    }

    /// The integer codec must land within a dB of the float one on every
    /// shipping preset (their rounding differs, their behaviour must not).
    #[test]
    fn matches_the_float_codec_within_a_db() {
        for (name, cfg) in presets::ALL {
            let f = snr(cfg, false, 6000);
            let x = snr(cfg, true, 6000);
            assert!((f - x).abs() < 1.0, "{name}: float {f:.2} dB, fixed {x:.2} dB");
        }
    }

    /// Encoder and decoder of the integer codec are bit-exact: the decoder's
    /// band reconstruction equals the encoder's.
    #[test]
    fn decoder_tracks_encoder_exactly() {
        let cfg = presets::SB384AS;
        let (mut e, mut d) = (SubbandAdpcmFx::new(cfg), SubbandAdpcmFx::new(cfg));
        let mut ph = 0f32;
        for _ in 0..3000 {
            let mut l = [0i32; GROUP];
            let mut r = [0i32; GROUP];
            for i in 0..GROUP {
                l[i] = tri(&mut ph, 0.07, 0.5);
                r[i] = -l[i] / 3;
            }
            let bits = e.encode(&l, &r);
            let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
            d.decode(bits, &mut dl, &mut dr);
            for k in 0..4 {
                assert_eq!(e.a.bands[k].last(), d.a.bands[k].last());
                assert_eq!(e.b.bands[k].last(), d.b.bands[k].last());
                assert_eq!(e.a.bands[k].log_step, d.a.bands[k].log_step);
            }
        }
    }

    /// A lost group is silence and moves nothing: a decoder that concealed any number of
    /// groups decodes what follows exactly as one that never saw the loss.
    #[test]
    fn conceal_is_silence_and_freezes_the_state() {
        for cfg in [presets::SB372RS_M168, presets::SB384AS_T8, presets::SB192M_M168] {
            let mut e = SubbandAdpcmFx::new(cfg);
            let (mut d, mut frozen) = (SubbandAdpcmFx::new(cfg), SubbandAdpcmFx::new(cfg));
            let mut ph = 0f32;
            let mut groups = Vec::new();
            for _ in 0..800 {
                let mut l = [0i32; GROUP];
                for v in l.iter_mut() {
                    *v = tri(&mut ph, 0.05, 0.4);
                }
                let r = l.map(|v| v / 2);
                groups.push(e.encode(&l, &r));
            }
            let (mut a, mut b) = ([0; GROUP], [0; GROUP]);
            for &bits in &groups[..400] {
                d.decode(bits, &mut a, &mut b);
                frozen.decode(bits, &mut a, &mut b);
            }
            for _ in 0..37 {
                let (mut l, mut r) = ([1; GROUP], [1; GROUP]);
                frozen.conceal(&mut l, &mut r);
                assert_eq!((l, r), ([0; GROUP], [0; GROUP]));
            }
            for &bits in &groups[400..] {
                let (mut c, mut dd) = ([0; GROUP], [0; GROUP]);
                d.decode(bits, &mut a, &mut b);
                frozen.decode(bits, &mut c, &mut dd);
                assert_eq!((a, b), (c, dd));
            }
        }
    }

    /// The resync field in every block: the encoder sets the step it
    /// sends, the decoder sets it on receiving it, and the two stay bit-exact on a clean link.
    #[test]
    fn resync_every_block_keeps_the_pair_bit_exact() {
        let cfg = presets::SB372RS_M168;
        let (mut e, mut d) = (SubbandAdpcmFx::new(cfg), SubbandAdpcmFx::new(cfg));
        let mut ph = 0f32;
        let mut moved = 0;
        for g in 0..12_000u32 {
            if g % 4 == 0 {
                let before = [0, 1, 2, 3].map(|k| e.a.bands[k].log_step).into_iter().chain([0, 1, 2, 3].map(|k| e.b.bands[k].log_step)).collect::<Vec<_>>();
                let f = e.resync_field(g / 4);
                let k = cfg.resync_band(g / 4);
                let after = if k < 4 { e.a.bands[k].log_step } else { e.b.bands[k - 4].log_step };
                moved += (after != before[k]) as u32;
                d.apply_side_info(e.side_info());
                d.apply_resync(g / 4, f);
            }
            let mut l = [0i32; GROUP];
            for v in l.iter_mut() {
                *v = tri(&mut ph, 0.013 + (g / 3000) as f32 * 0.02, 0.05 + 0.1 * (g % 1000) as f32 / 1000.0);
            }
            let r = l.map(|v| -v / 3);
            let bits = e.encode(&l, &r);
            let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
            d.decode(bits, &mut dl, &mut dr);
            for k in 0..4 {
                assert_eq!(e.a.bands[k].log_step, d.a.bands[k].log_step, "group {g} band {k}");
                assert_eq!(e.b.bands[k].log_step, d.b.bands[k].log_step, "group {g} band B{k}");
                assert_eq!(e.a.bands[k].last(), d.a.bands[k].last(), "group {g}");
            }
        }
        assert!(moved > 100, "the field moved the encoder's step only {moved} times");
    }

    /// The high-rate presets (the 10-bit build, `crate::hq::fx`; nothing to do in the shipping
    /// one): every group is its preset's width, the decoder's band states follow the
    /// encoder's bit for bit through resync fields, side info and domain switches, and a
    /// second pair codes the same programme to the same bits and samples.
    #[test]
    fn hq_presets_pair_is_bit_exact() {
        if !WIDE_GROUPS {
            return;
        }
        let mut wide = false;
        for (name, cfg) in presets::HQ {
            let (mut e, mut d) = (SubbandAdpcmFx::new(cfg), SubbandAdpcmFx::new(cfg));
            let (mut e2, mut d2) = (SubbandAdpcmFx::new(cfg), SubbandAdpcmFx::new(cfg));
            let mut ph = 0f32;
            let mut seed = 0x2545_f491u32;
            for g in 0..12_000u32 {
                if g % 4 == 0 {
                    let (f, f2) = (e.resync_field(g / 4), e2.resync_field(g / 4));
                    assert_eq!(f, f2, "{name} group {g}");
                    for x in [&mut d, &mut d2] {
                        x.apply_side_info(e.side_info());
                        x.apply_resync(g / 4, f);
                    }
                }
                let (mut l, mut r) = ([0i32; GROUP], [0i32; GROUP]);
                for i in 0..GROUP {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    let t = tri(&mut ph, 0.011 + (g / 2000) as f32 * 0.017, 0.05 + 0.4 * (g % 1500) as f32 / 1500.0);
                    let n = (seed as i32) >> 12;
                    // left only, centred, right only, then wide: the domain switches
                    (l[i], r[i]) = match (g / 2000) % 4 {
                        0 => (t + n, 0),
                        1 => (t, t + n),
                        2 => (0, t - n),
                        _ => (t, n - t / 2),
                    };
                }
                let (bits, bits2) = (e.encode(&l, &r), e2.encode(&l, &r));
                assert_eq!(bits, bits2, "{name} group {g}");
                assert_eq!(bits.len as u32, cfg.bits_per_group(), "{name}");
                wide |= bits.len > 64;
                let (mut a, mut b, mut c, mut dd) = ([0; GROUP], [0; GROUP], [0; GROUP], [0; GROUP]);
                d.decode(bits, &mut a, &mut b);
                d2.decode(bits2, &mut c, &mut dd);
                assert_eq!((a, b), (c, dd), "{name} group {g}");
                for k in 0..4 {
                    assert_eq!(e.a.bands[k].log_step, d.a.bands[k].log_step, "{name} group {g} band {k}");
                    assert_eq!(e.b.bands[k].log_step, d.b.bands[k].log_step, "{name} group {g} band B{k}");
                    assert_eq!(e.a.bands[k].last(), d.a.bands[k].last(), "{name} group {g}");
                    assert_eq!(e.b.bands[k].last(), d.b.bands[k].last(), "{name} group {g}");
                }
                assert_eq!(e.stereo_mode(), d.stereo_mode(), "{name} group {g}");
            }
            // (a mono preset, `sb264hqm`, has no stereo domain)
            assert!(cfg.mono || e.stereo_switches() >= 2, "{name}: {} domain switches", e.stereo_switches());
        }
        assert!(wide, "no preset coded a group over 64 bits");
    }

    fn tail_snr_with_loss(lose: bool) -> f64 {
        let cfg = presets::SB384AS;
        let (mut e, mut d) = (SubbandAdpcmFx::new(cfg), SubbandAdpcmFx::new(cfg));
        let delay = e.algorithmic_delay() as usize;
        let mut ph = 0f32;
        let (mut inl, mut outl) = (Vec::new(), Vec::new());
        for g in 0..12_000 {
            let mut l = [0i32; GROUP];
            let mut r = [0i32; GROUP];
            for i in 0..GROUP {
                l[i] = tri(&mut ph, 0.03, 0.4);
                r[i] = l[i];
            }
            let info = e.side_info(); // the domain as the group starts, as the transport carries it
            let bits = e.encode(&l, &r);
            let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
            if lose && (3000..3060).contains(&g) {
                d.conceal(&mut dl, &mut dr);
            } else {
                d.apply_side_info(info);
                d.decode(bits, &mut dl, &mut dr);
            }
            inl.extend_from_slice(&l);
            outl.extend_from_slice(&dl);
        }
        let (mut sig, mut err) = (0f64, 0f64);
        for i in 9000 * GROUP..inl.len() - delay {
            let x = inl[i] as f64;
            sig += x * x;
            err += (x - outl[i + delay] as f64).powi(2);
        }
        10.0 * (sig / err).log10()
    }

    /// 60 lost groups (5 ms) at 3000; by group 9000 the decoder must be back
    /// on the encoder: the tail SNR equals the no-loss tail SNR.
    #[test]
    fn recovers_after_lost_groups() {
        let clean = tail_snr_with_loss(false);
        let lossy = tail_snr_with_loss(true);
        assert!(lossy > clean - 0.5, "tail SNR after a loss {lossy:.1} dB vs {clean:.1} dB without");
    }

    /// Allocations with a 0-bit band (lab, 2026-10-15: `standard`'s 18-24 kHz bits moved down):
    /// the band codes nothing, its coder never leaves the power-on state at either end (through
    /// resync fields, side info and stereo domain switches), and the pair stays bit-exact.
    #[test]
    fn zero_bit_bands_stay_silent_and_the_pair_bit_exact() {
        let base = presets::SB372RS_M168;
        for (a, b) in [([8, 6, 3, 0], [6, 5, 3, 0]), ([8, 6, 3, 1], [6, 5, 2, 0]), ([8, 6, 2, 0], [6, 5, 3, 1]), ([8, 6, 2, 1], [6, 5, 2, 1])] {
            let cfg = Config { alloc_a: a, alloc_b: b, ..base };
            assert_eq!(cfg.bits_per_group(), base.bits_per_group());
            let (mut e, mut d) = (SubbandAdpcmFx::new(cfg), SubbandAdpcmFx::new(cfg));
            let fresh = SubbandAdpcmFx::new(cfg);
            let n = 4000u32;
            for g in 0..3 * n {
                if g % 4 == 0 {
                    let f = e.resync_field(g / 4);
                    d.apply_side_info(e.side_info());
                    d.apply_resync(g / 4, f);
                }
                let (mut l, mut r) = ([0i32; GROUP], [0i32; GROUP]);
                for i in 0..GROUP {
                    let t = (g as usize * GROUP + i) as f32 / 48_000.0;
                    let w = |f: f32| (2.0 * core::f32::consts::PI * f * t).sin();
                    let v = ((0.3 * w(1000.0) + 0.1 * w(21_000.0) + 0.05 * w(15_500.0)) * FULL_SCALE as f32) as i32;
                    // hard left, centre, hard right: the domain must switch (L/R, M/S, R/L)
                    match g / n {
                        0 => l[i] = v,
                        1 => (l[i], r[i]) = (v, v),
                        _ => r[i] = v,
                    }
                }
                let bits = e.encode(&l, &r);
                assert_eq!(bits.len as u32, cfg.bits_per_group());
                let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
                d.decode(bits, &mut dl, &mut dr);
                assert_eq!(e.stereo_mode(), d.stereo_mode(), "{a:?}/{b:?} group {g}");
                for (x, y, z) in [(&e.a, &d.a, &fresh.a), (&e.b, &d.b, &fresh.b)] {
                    for k in 0..4 {
                        assert_eq!(x.bands[k].log_step, y.bands[k].log_step, "{a:?}/{b:?} group {g} band {k}");
                        assert_eq!(x.bands[k].last(), y.bands[k].last(), "{a:?}/{b:?} group {g} band {k}");
                        if x.bands[k].bits() == 0 {
                            assert_eq!(x.bands[k], z.bands[k], "{a:?}/{b:?} group {g}: a 0-bit band's coder moved");
                            assert_eq!(y.bands[k], z.bands[k], "{a:?}/{b:?} group {g}: a 0-bit band's coder moved");
                        }
                    }
                }
            }
            assert!(e.stereo_switches() >= 2, "{a:?}/{b:?}: {} switches", e.stereo_switches());
        }
    }

    /// Gain (dB) of the codec at a sine of `f` Hz (the output's component at `f`, both
    /// channels, over the last half of 6000 groups, the codec delay removed), and the whole
    /// output's RMS against the input's (the tone plus whatever else came out: aliases).
    fn tone_gain_db(cfg: Config, f: f32, amp: f32) -> (f64, f64) {
        let (mut e, mut d) = (SubbandAdpcmFx::new(cfg), SubbandAdpcmFx::new(cfg));
        let delay = e.algorithmic_delay() as usize;
        let (mut inp, mut out) = (Vec::new(), Vec::new());
        for g in 0..6000u32 {
            if g % 4 == 0 {
                let x = e.resync_field(g / 4);
                d.apply_resync(g / 4, x);
            }
            let l: Group = core::array::from_fn(|i| {
                let t = (g as usize * GROUP + i) as f32 / 48_000.0;
                (amp * (2.0 * core::f32::consts::PI * f * t).sin() * FULL_SCALE as f32) as i32
            });
            let r = l.map(|v| v / 2);
            let bits = e.encode(&l, &r);
            let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
            d.decode(bits, &mut dl, &mut dr);
            inp.extend(l.iter().zip(&r).map(|(&x, &y)| (x as f64, y as f64)));
            out.extend(dl.iter().zip(&dr).map(|(&x, &y)| (x as f64, y as f64)));
        }
        let (mut si, mut so) = (0f64, 0f64);
        let (mut c, mut s, mut ci, mut sin_) = ([0f64; 2], [0f64; 2], [0f64; 2], [0f64; 2]);
        for i in inp.len() / 2..inp.len() - delay {
            si += inp[i].0 * inp[i].0 + inp[i].1 * inp[i].1;
            so += out[i + delay].0 * out[i + delay].0 + out[i + delay].1 * out[i + delay].1;
            let w = 2.0 * core::f64::consts::PI * f as f64 * i as f64 / 48_000.0;
            for (ch, (x, y)) in [(inp[i].0, out[i + delay].0), (inp[i].1, out[i + delay].1)].into_iter().enumerate() {
                ci[ch] += x * w.cos();
                sin_[ch] += x * w.sin();
                c[ch] += y * w.cos();
                s[ch] += y * w.sin();
            }
        }
        let at_f = (0..2).map(|ch| c[ch] * c[ch] + s[ch] * s[ch]).sum::<f64>() / (0..2).map(|ch| ci[ch] * ci[ch] + sin_[ch] * sin_[ch]).sum::<f64>();
        (10.0 * at_f.log10(), 10.0 * (so / si).log10())
    }

    /// With both channels' 18-24 kHz band at 0 bits the filter tree is the low-pass: a 21 kHz
    /// tone is gone, a 15 kHz one passes (`standard` passes both).  What is left of a strong
    /// 21 kHz tone is the tree's uncancelled alias at 15 kHz (-17.6 dB in codec-lab, 2026-10-15):
    /// the whole output stays 15 dB down.
    #[test]
    fn a_zero_bit_top_band_is_a_low_pass() {
        let top0 = presets::SB372HF_A;
        let (g21, all21) = tone_gain_db(top0, 21_000.0, 0.25);
        let (g15, _) = tone_gain_db(top0, 15_000.0, 0.25);
        let (s21, _) = tone_gain_db(presets::SB372RS_M168, 21_000.0, 0.25);
        assert!(g21 < -30.0, "21 kHz through the 0-bit top band: {g21:.1} dB");
        assert!(all21 < -15.0, "21 kHz through the 0-bit top band, whole output: {all21:.1} dB");
        assert!(g15.abs() < 1.0, "15 kHz: {g15:.1} dB");
        assert!(s21.abs() < 3.0, "21 kHz through standard: {s21:.1} dB");
    }

    /// The fixed-point codec stays within a dB of the float one on the lab allocations with
    /// 1- and 0-bit top bands, as on the shipping presets.
    #[test]
    fn hf_lab_presets_match_the_float_codec_within_a_db() {
        for (name, cfg) in presets::ALL.iter().chain(presets::LAB.iter()).filter(|(n, _)| n.starts_with("sb372hf")) {
            let f = snr(*cfg, false, 6000);
            let x = snr(*cfg, true, 6000);
            assert!((f - x).abs() < 1.0, "{name}: float {f:.2} dB, fixed {x:.2} dB");
        }
    }

    // ---------------------------------------------------------- the stereo switch in place

    /// The stereo switch as it was until 2026-10-13: the old pair copied a component at a
    /// time, then each output combined from the copies.  The reference `ChannelFx::switch_pair`
    /// must match bit for bit.
    fn switch_pair_reference(a: &mut ChannelFx, b: &mut ChannelFx, t: [[i32; 2]; 2]) {
        fn component<T: Clone>(a: &mut T, b: &mut T, t: [[i32; 2]; 2], combine: fn(&mut T, &T, i32, &T, i32)) {
            let (a0, b0) = (a.clone(), b.clone());
            combine(a, &a0, t[0][0], &b0, t[0][1]);
            combine(b, &a0, t[1][0], &b0, t[1][1]);
        }
        component(&mut a.analysis, &mut b.analysis, t, Tree4AnalysisFx::combine);
        component(&mut a.synthesis, &mut b.synthesis, t, Tree4SynthesisFx::combine);
        for k in 0..4 {
            // the 0-bit band rule (2026-10-15, `ChannelFx::switch_pair`): the silent coder's ring
            // position follows its coded partner's, and it is back at power-on afterwards
            if a.bands[k].bits == 0 {
                a.bands[k].c.dpos = b.bands[k].dpos;
            } else if b.bands[k].bits == 0 {
                b.bands[k].c.dpos = a.bands[k].dpos;
            }
            component(&mut a.bands[k].c, &mut b.bands[k].c, t, BandCoderFx::combine);
            for c in [&mut a.bands[k], &mut b.bands[k]] {
                if c.bits == 0 {
                    c.reset();
                } else {
                    // standard-fast: the running coder's derived state, rebuilt from scratch
                    c.refresh();
                }
            }
        }
        let mix = |w: [i32; 2], p: i32, q: i32| ((w[0] as i64 * p as i64 + w[1] as i64 * q as i64) >> 1) as i32;
        let (pre, de) = ((a.pre, b.pre), (a.de, b.de));
        let (e0_pre, e0_de) = ((a.e0_pre, b.e0_pre), (a.e0_de, b.e0_de));
        a.pre = mix(t[0], pre.0, pre.1);
        b.pre = mix(t[1], pre.0, pre.1);
        a.de = mix(t[0], de.0, de.1);
        b.de = mix(t[1], de.0, de.1);
        a.e0_pre = mix(t[0], e0_pre.0, e0_pre.1);
        b.e0_pre = mix(t[1], e0_pre.0, e0_pre.1);
        a.e0_de = mix(t[0], e0_de.0, e0_de.1);
        b.e0_de = mix(t[1], e0_de.0, e0_de.1);
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            // xorshift64*
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
        /// Anything an i32 holds, weighted to the edges and to small values.
        fn i32(&mut self) -> i32 {
            match self.below(8) {
                0 => [i32::MIN, i32::MIN + 1, -1, 0, 1, i32::MAX - 1, i32::MAX][self.below(7) as usize],
                1 | 2 => (self.next() as i32) >> (self.below(31) as u32),
                3 => (self.next() as i32) >> 8, // a 24-bit sample
                _ => self.next() as i32,
            }
        }
        fn i16(&mut self) -> i16 {
            match self.below(4) {
                0 => [i16::MIN, i16::MIN + 1, -1, 0, 1, i16::MAX][self.below(6) as usize],
                _ => self.next() as i16,
            }
        }
    }

    /// Every state field of a channel pair at random (the configuration -- coefficients, band
    /// tables -- stays the codec's); the rings' positions and band history positions are
    /// equal in both channels, as the codec keeps them.
    fn randomise(a: &mut ChannelFx, b: &mut ChannelFx, r: &mut Rng) {
        fn filt(f: &mut AnalysisFx, r: &mut Rng, pos: usize) {
            f.hist.iter_mut().for_each(|v| *v = r.i32());
            f.pos = pos;
        }
        fn synth(f: &mut SynthesisFx, r: &mut Rng, pos: usize) {
            f.lo_hist.iter_mut().for_each(|v| *v = r.i32());
            f.hi_hist.iter_mut().for_each(|v| *v = r.i32());
            f.pos = pos;
        }
        let pa = [r.below(MAX_TAPS as u64) as usize, r.below(MAX_TAPS as u64) as usize, r.below(MAX_TAPS as u64) as usize];
        let ps = [r.below(MAX_TAPS as u64 / 2) as usize, r.below(MAX_TAPS as u64 / 2) as usize, r.below(MAX_TAPS as u64 / 2) as usize];
        let dpos: [usize; 4] = core::array::from_fn(|_| r.below(MAX_ORDER as u64) as usize);
        for c in [&mut *a, &mut *b] {
            filt(&mut c.analysis.s1, r, pa[0]);
            filt(&mut c.analysis.s2_lo, r, pa[1]);
            filt(&mut c.analysis.s2_hi, r, pa[2]);
            synth(&mut c.synthesis.s2_lo, r, ps[0]);
            synth(&mut c.synthesis.s2_hi, r, ps[1]);
            synth(&mut c.synthesis.s1, r, ps[2]);
            for (k, fast) in c.bands.iter_mut().enumerate() {
                let band = &mut fast.c;
                band.x = r.next() as u32;
                band.d.iter_mut().for_each(|v| *v = r.i16());
                band.dpos = dpos[k];
                band.a = r.next() as u32;
                band.b.iter_mut().for_each(|v| *v = r.next() as u32);
                band.last_sign = r.next() as i8;
                band.top_run = r.next() as u8;
                band.log_step = match r.below(4) {
                    0 => r.i32(),
                    // around the coder's working range
                    _ => -(r.below(40 * Q16 as u64) as i32) + 4 * Q16,
                };
                fast.refresh();
            }
            c.pre = r.i32();
            c.de = r.i32();
            c.e0_pre = r.i32();
            c.e0_de = r.i32();
        }
    }

    fn stereo_configs() -> Vec<(&'static str, Config)> {
        let mut v: Vec<(&'static str, Config)> = presets::ALL.iter().copied().filter(|(_, c)| !c.mono).collect();
        v.push(("sb372rs_m168", presets::SB372RS_M168));
        v.push(("sb372rs_m168_e07", presets::SB372RS_M168_E07));
        v.push(("sb384ms_t24", presets::SB384MS_T24));
        v.push(("t32_as", Config { taps: Taps::T32, ..presets::SB324AS }));
        assert!(v.len() >= 5);
        v
    }

    const MODES: [StereoMode; 3] = [StereoMode::MidSide, StereoMode::LeftRight, StereoMode::RightLeft];

    /// The in-place switch equals the copy-and-combine one, field for field, for every
    /// transform between the stereo domains, on random states over every value range.
    #[test]
    fn switch_in_place_matches_the_reference_on_random_states() {
        let mut r = Rng(0x5eed_0f_5a17c4);
        for (name, cfg) in stereo_configs() {
            let codec = SubbandAdpcmFx::new(cfg);
            for old in MODES {
                for new in MODES {
                    if old == new {
                        continue;
                    }
                    let t = stereo_transform(old, new);
                    for trial in 0..200 {
                        let (mut a, mut b) = (codec.a.clone(), codec.b.clone());
                        randomise(&mut a, &mut b, &mut r);
                        let (mut ra, mut rb) = (a.clone(), b.clone());
                        ChannelFx::switch_pair(&mut a, &mut b, t);
                        switch_pair_reference(&mut ra, &mut rb, t);
                        assert!(a == ra && b == rb, "{name} {old:?} -> {new:?} (t {t:?}) trial {trial}");
                    }
                }
            }
        }
    }

    /// `log2_q30_to_q16` divides in 32 bits: every step of the table is below 2^23, so
    /// `(m − lo) << 8` (m below the step's top) fits.  And the result (search and division)
    /// equals the bisection and 64-bit division it replaced at every table step's edges, at
    /// every scale, and for 10^6 random v.
    #[test]
    fn log2_division_fits_32_bits() {
        let widest = EXP2_TAB.windows(2).map(|w| w[1] - w[0]).max().unwrap();
        assert!(widest > 0 && widest < 1 << 23, "{widest}");
        assert!(EXP2_TAB.windows(2).all(|w| w[1] > w[0]));
        let wide = |v: u32| -> i32 {
            // the 64-bit form, as it was
            let lz = v.leading_zeros() as i32;
            let n = 1 - lz;
            let m = if lz >= 1 { v << (lz - 1) } else { v };
            let (mut a, mut b) = (0usize, 256usize);
            while b - a > 1 {
                let mid = (a + b) / 2;
                if EXP2_TAB[mid] <= m {
                    a = mid;
                } else {
                    b = mid;
                }
            }
            let lo = EXP2_TAB[a] as u64;
            let hi = EXP2_TAB[a + 1] as u64;
            let frac = ((m as u64 - lo) << 8) / (hi - lo).max(1);
            n * Q16 + ((a as i32) << 8) + frac as i32
        };
        let mut vs: Vec<u32> = std::vec![1, 2, 3, u32::MAX, u32::MAX - 1, 1 << 31, (1 << 31) - 1, 1 << 30];
        for &t in EXP2_TAB.iter() {
            for d in [-2i64, -1, 0, 1, 2] {
                for sh in 0..31 {
                    let v = ((t as i64 + d) >> sh).clamp(1, u32::MAX as i64) as u32;
                    vs.push(v);
                }
            }
        }
        let mut r = Rng(0x1062_0005);
        vs.extend((0..1_000_000).map(|_| (r.next() as u32) >> r.below(32)).filter(|&v| v != 0));
        for v in vs {
            assert_eq!(log2_q30_to_q16(v), wide(v), "v {v}");
        }
    }

    /// The 32-bit closed forms equal the i64 mix for every pair of edge values (all pairs of
    /// ±0..3 around 0, ±2^k and the i32 limits) and 10^6 random pairs.
    #[test]
    fn half_sum_and_half_diff_are_the_wide_mix() {
        let mut edges = Vec::new();
        for k in 0..31 {
            for d in -3i64..=3 {
                for v in [(1i64 << k) + d, -(1i64 << k) + d, d] {
                    edges.push(v.clamp(i32::MIN as i64, i32::MAX as i64) as i32);
                }
            }
        }
        edges.extend([i32::MIN, i32::MIN + 1, i32::MAX - 1, i32::MAX]);
        let check = |p: i32, q: i32| {
            assert_eq!(half_sum(p, q), mix_wide([1, 1], p, q), "{p} {q}");
            assert_eq!(half_diff(p, q), mix_wide([1, -1], p, q), "{p} {q}");
            assert_eq!(half_diff(q, p), mix_wide([-1, 1], p, q), "{p} {q}");
            assert_eq!(p.wrapping_add(q), mix_wide([2, 2], p, q), "{p} {q}");
            assert_eq!(p.wrapping_sub(q), mix_wide([2, -2], p, q), "{p} {q}");
            assert_eq!((q, p), (mix_wide([0, 2], p, q), mix_wide([2, 0], p, q)), "{p} {q}");
        };
        for &p in &edges {
            for &q in &edges {
                check(p, q);
            }
        }
        let mut r = Rng(0xa5a5_5a5a);
        for _ in 0..1_000_000 {
            check(r.i32(), r.i32());
        }
    }

    /// Every weight matrix in {−2..2}² (the five a switch uses and the general path).
    #[test]
    fn switch_in_place_matches_the_reference_for_any_weights() {
        let mut r = Rng(0x0dd_ba11);
        let codec = SubbandAdpcmFx::new(presets::SB372RS_M168);
        for n in 0..625 {
            let w = |k: u32| (n / 5u32.pow(k)) as i32 % 5 - 2;
            let t = [[w(0), w(1)], [w(2), w(3)]];
            for _ in 0..4 {
                let (mut a, mut b) = (codec.a.clone(), codec.b.clone());
                randomise(&mut a, &mut b, &mut r);
                let (mut ra, mut rb) = (a.clone(), b.clone());
                ChannelFx::switch_pair(&mut a, &mut b, t);
                switch_pair_reference(&mut ra, &mut rb, t);
                assert!(a == ra && b == rb, "t {t:?}");
            }
        }
    }

    /// The same on states a codec reached by coding: a random programme (pans, anti-phase,
    /// noise, sines, silence) run for a random number of groups, then every switch tried from
    /// there.  The encoder's own switches inside the run take the in-place path too.
    #[test]
    fn switch_in_place_matches_the_reference_on_coded_states() {
        for (name, cfg) in stereo_configs() {
            // a programme per preset, whatever the list's order and length
            let mut r = Rng(name.bytes().fold(0xc0de_c0de_u64, |h, c| (h ^ c as u64).wrapping_mul(0x100_0000_01b3)));
            let mut enc = SubbandAdpcmFx::new(cfg);
            let mut dec = SubbandAdpcmFx::new(cfg);
            let (mut l, mut rr) = ([0i32; GROUP], [0i32; GROUP]);
            let mut ph = 0u32;
            for seg in 0..40 {
                let kind = r.below(6);
                let level = 1i64 << (8 + r.below(16));
                let groups = 1 + r.below(400);
                for _ in 0..groups {
                    for i in 0..GROUP {
                        ph = ph.wrapping_add(0x0123_4567);
                        let s = ((((ph >> 16) as i16) as i64 * level) >> 15) as i32;
                        let n = (((r.next() as i32) >> 8) as i64 * level >> 23) as i32;
                        let (x, y) = match kind {
                            0 => (s, 0),
                            1 => (0, s + n),
                            2 => (s, -s),
                            3 => (s + n, s),
                            4 => (0, 0),
                            _ => (n, (r.next() as i32) >> 9),
                        };
                        l[i] = x.clamp(-(1 << 23), (1 << 23) - 1);
                        rr[i] = y.clamp(-(1 << 23), (1 << 23) - 1);
                    }
                    let bits = enc.encode(&l, &rr);
                    dec.apply_side_info(enc.side_info());
                    dec.decode(bits, &mut l, &mut rr);
                }
                for codec in [&enc, &dec] {
                    for old in MODES {
                        for new in MODES {
                            if old == new {
                                continue;
                            }
                            let t = stereo_transform(old, new);
                            let (mut a, mut b) = (codec.a.clone(), codec.b.clone());
                            let (mut ra, mut rb) = (a.clone(), b.clone());
                            ChannelFx::switch_pair(&mut a, &mut b, t);
                            switch_pair_reference(&mut ra, &mut rb, t);
                            assert!(a == ra && b == rb, "{name} segment {seg} {old:?} -> {new:?}");
                        }
                    }
                }
            }
            assert!(enc.stereo_switches() > 0 || !cfg.adaptive_stereo, "{name}: the programme never switched");
        }
    }

    /// Host timing of one switch, in place and by the reference (`cargo test --release -p
    /// osrf-codec -- --ignored --nocapture switch_timing`); for scale only.
    #[test]
    #[ignore]
    fn switch_timing() {
        let mut r = Rng(7);
        let codec = SubbandAdpcmFx::new(presets::SB372RS_M168);
        let (mut a, mut b) = (codec.a.clone(), codec.b.clone());
        randomise(&mut a, &mut b, &mut r);
        const N: u32 = 200_000;
        for old in MODES {
            for new in MODES {
                if old == new {
                    continue;
                }
                let t = stereo_transform(old, new);
                let t0 = std::time::Instant::now();
                for _ in 0..N {
                    ChannelFx::switch_pair(core::hint::black_box(&mut a), core::hint::black_box(&mut b), core::hint::black_box(t));
                }
                let new_ns = t0.elapsed().as_nanos() as f64 / N as f64;
                randomise(&mut a, &mut b, &mut r);
                let t0 = std::time::Instant::now();
                for _ in 0..N {
                    switch_pair_reference(core::hint::black_box(&mut a), core::hint::black_box(&mut b), core::hint::black_box(t));
                }
                let ref_ns = t0.elapsed().as_nanos() as f64 / N as f64;
                randomise(&mut a, &mut b, &mut r);
                std::println!("{old:?} -> {new:?}: in place {new_ns:.0} ns, reference {ref_ns:.0} ns");
            }
        }
    }
}

/// [`FullbandAdpcmFx`]'s decoder state: both band coders and the de-emphasis.
#[derive(Clone, Copy)]
pub struct FullbandDecState {
    a: BandState,
    b: BandState,
    de: [i32; 2],
}

impl DecoderSnapshot for FullbandAdpcmFx {
    type State = FullbandDecState;
    fn save_decoder(&self) -> FullbandDecState {
        FullbandDecState { a: self.a.state(), b: self.b.state(), de: self.de }
    }
    fn save_decoder_into(&self, s: &mut FullbandDecState) {
        self.a.state_into(&mut s.a);
        self.b.state_into(&mut s.b);
        s.de = self.de;
    }
    fn restore_decoder(&mut self, s: &FullbandDecState) {
        self.a.set_state(&s.a);
        self.b.set_state(&s.b);
        self.de = s.de;
    }
}

/// [`SubbandAdpcmFx`]'s decoder state: per channel the synthesis tree, the band coders and
/// the de-emphasis; the stereo mode.
#[derive(Clone, Copy)]
pub struct SubbandDecState {
    synthesis: [Tree4SynthesisState; 2],
    bands: [[BandState; 4]; 2],
    de: [i32; 2],
    /// Band 0's de-emphasis state (`Config::band0_emph`).
    e0_de: [i32; 2],
    mode: StereoMode,
}

/// A synthesis filter's ring length: its `lo_hist` / `hi_hist` hold the ring twice (as
/// `SynthesisFx::process` keeps them, its `HALF_RING`).
const SYNTH_RING: usize = MAX_TAPS / 2;

/// The synthesis tree's history (its coefficients are fixed): each filter's rings are
/// mirrored (`hist[i] == hist[i + SYNTH_RING]`), so one half of each is the state; copying both
/// made the streaming pack's per-block snapshot ~4.3 kcycles on the decoder core (2026-10-02).
#[derive(Clone, Copy)]
struct Tree4SynthesisState {
    hist: [([i32; SYNTH_RING], [i32; SYNTH_RING], usize); 3],
}

impl Tree4SynthesisFx {
    fn state_into(&self, s: &mut Tree4SynthesisState) {
        for (f, h) in [&self.s2_lo, &self.s2_hi, &self.s1].into_iter().zip(s.hist.iter_mut()) {
            h.0.copy_from_slice(&f.lo_hist[..SYNTH_RING]);
            h.1.copy_from_slice(&f.hi_hist[..SYNTH_RING]);
            h.2 = f.pos;
        }
    }
    fn state(&self) -> Tree4SynthesisState {
        let mut s = Tree4SynthesisState { hist: [([0; SYNTH_RING], [0; SYNTH_RING], 0); 3] };
        self.state_into(&mut s);
        s
    }
    fn set_state(&mut self, s: &Tree4SynthesisState) {
        for (f, h) in [&mut self.s2_lo, &mut self.s2_hi, &mut self.s1].into_iter().zip(s.hist.iter()) {
            f.lo_hist[..SYNTH_RING].copy_from_slice(&h.0);
            f.lo_hist[SYNTH_RING..].copy_from_slice(&h.0);
            f.hi_hist[..SYNTH_RING].copy_from_slice(&h.1);
            f.hi_hist[SYNTH_RING..].copy_from_slice(&h.1);
            f.pos = h.2;
        }
    }
}

impl DecoderSnapshot for SubbandAdpcmFx {
    type State = SubbandDecState;
    fn save_decoder(&self) -> SubbandDecState {
        let bands = |c: &ChannelFx| [c.bands[0].state(), c.bands[1].state(), c.bands[2].state(), c.bands[3].state()];
        SubbandDecState {
            synthesis: [self.a.synthesis.state(), self.b.synthesis.state()],
            bands: [bands(&self.a), bands(&self.b)],
            de: [self.a.de, self.b.de],
            e0_de: [self.a.e0_de, self.b.e0_de],
            mode: self.mode,
        }
    }
    fn save_decoder_into(&self, s: &mut SubbandDecState) {
        for (c, k) in [&self.a, &self.b].into_iter().zip(0..2) {
            c.synthesis.state_into(&mut s.synthesis[k]);
            for (band, st) in c.bands.iter().zip(s.bands[k].iter_mut()) {
                band.state_into(st);
            }
            s.de[k] = c.de;
            s.e0_de[k] = c.e0_de;
        }
        s.mode = self.mode;
    }
    fn restore_decoder(&mut self, s: &SubbandDecState) {
        for (c, k) in [&mut self.a, &mut self.b].into_iter().zip(0..2) {
            c.synthesis.set_state(&s.synthesis[k]);
            for (band, st) in c.bands.iter_mut().zip(s.bands[k].iter()) {
                band.set_state(st);
            }
            c.de = s.de[k];
            c.e0_de = s.e0_de[k];
        }
        self.mode = s.mode;
    }
}

#[cfg(test)]
mod ns_tests {
    extern crate std;
    use super::*;
    use crate::sbadpcm::presets;
    use crate::FULL_SCALE;
    use std::vec::Vec;

    /// A deterministic test signal with music's falling spectrum: a bass tone, a quieter mid
    /// one and low-passed noise (two one-pole sections, ~-12 dB/octave above ~400 Hz),
    /// panned apart for part of the time so the stereo domain switches.
    fn signal(n: usize) -> Vec<(Group, Group)> {
        let mut seed = 0x2468_ace1u32;
        let (mut n1, mut n2) = (0f32, 0f32);
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let w = ((seed >> 8) as i32 - (1 << 23)) as f32;
            n1 += 0.05 * (w - n1);
            n2 += 0.05 * (n1 - n2);
            (n2 * 0.5) as i32
        };
        let mut out = Vec::with_capacity(n);
        for g in 0..n {
            let (mut l, mut r) = ([0i32; GROUP], [0i32; GROUP]);
            for i in 0..GROUP {
                let t = (g * GROUP + i) as f32 / 48_000.0;
                let bass = (0.3 * (2.0 * core::f32::consts::PI * 110.0 * t).sin() * (1 << 23) as f32) as i32;
                let mid = (0.03 * (2.0 * core::f32::consts::PI * 1300.0 * t).sin() * (1 << 23) as f32) as i32;
                let hard_left = (g / 6000) % 2 == 1;
                l[i] = bass + mid + noise();
                r[i] = if hard_left { 0 } else { bass - mid + noise() };
            }
            out.push((l, r));
        }
        out
    }

    /// With no shaping the wrapper is the shipping encoder, bit for bit (resync fields, side
    /// info and stereo switches included).
    #[test]
    fn noise_shaping_off_is_the_shipping_encoder() {
        let cfg = presets::SB372HF_A;
        let (mut a, mut b) = (SubbandAdpcmFx::new(cfg), SubbandAdpcmNsFx::new(cfg));
        for (g, (l, r)) in signal(30_000).iter().enumerate() {
            if g % 4 == 0 {
                let p = (g / 4) as u32;
                assert_eq!(a.resync_field(p), b.resync_field(p));
            }
            assert_eq!(a.encode(l, r), b.encode(l, r), "group {g}");
            assert_eq!(a.side_info(), b.side_info());
        }
        assert!(a.stereo_switches() > 0);
    }

    /// The shaped encoder's stream is an ordinary stream: the shipping decoder stays in step
    /// with the encoder's own band coders (every band's reconstruction equal, every group),
    /// through resync fields and stereo switches.
    #[test]
    fn noise_shaped_stream_decodes_on_the_shipping_decoder() {
        for cfg in [
            presets::SB372HF_A_NS,
            presets::SB372HF_C_NS,
            presets::SB372HF_A_NSL,
            presets::SB372HF_A_NSC,
            presets::SB372HF_C_NSC,
            presets::SB372HF_A_NSC2,
            presets::SB372HF_A_NST,
        ] {
            let mut enc = SubbandAdpcmNsFx::new(cfg);
            let mut dec = SubbandAdpcmFx::new(Config { ns_gamma: [0.0; 4], ns_order: 0, ns_tilt: [0.0; 4], ..cfg });
            let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
            for (g, (l, r)) in signal(30_000).iter().enumerate() {
                if g % 4 == 0 {
                    let p = (g / 4) as u32;
                    let f = enc.resync_field(p);
                    dec.apply_resync(p, f);
                }
                // the side info is the domain the group is coded in: read before encoding it
                let info = enc.side_info();
                let bits = enc.encode(l, r);
                dec.apply_side_info(info);
                dec.decode(bits, &mut dl, &mut dr);
                for k in 0..4 {
                    assert_eq!(enc.inner.a.bands[k].last(), dec.a.bands[k].last(), "group {g} A{k}");
                    assert_eq!(enc.inner.b.bands[k].last(), dec.b.bands[k].last(), "group {g} B{k}");
                }
            }
            assert!(enc.inner.stereo_switches() > 0);
        }
    }

    /// Error power at 3-5.5 kHz (dB, arbitrary reference; Hann frames of 1024, a plain DFT at
    /// those bins), and the plain SNR, of a codec on a bass-heavy signal.  (Below 1.5 kHz the
    /// error is dominated by the filter tree's own small gain error at the tone lines.)
    fn hf_share_and_snr(cfg: Config) -> (f64, f64) {
        let mut enc = SubbandAdpcmNsFx::new(cfg);
        let mut dec = SubbandAdpcmFx::new(cfg);
        let delay = Encoder::algorithmic_delay(&enc) as usize;
        let (mut x, mut y) = (Vec::new(), Vec::new());
        let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
        for (l, r) in signal(12_000).iter() {
            let info = enc.side_info();
            let bits = enc.encode(l, r);
            dec.apply_side_info(info);
            dec.decode(bits, &mut dl, &mut dr);
            x.extend_from_slice(l);
            y.extend_from_slice(&dl);
        }
        let e: Vec<f64> = (4000..x.len() - delay).map(|i| (y[i + delay] - x[i]) as f64).collect();
        let s: f64 = (4000..x.len() - delay).map(|i| (x[i] as f64).powi(2)).sum();
        let tot: f64 = e.iter().map(|v| v * v).sum();
        const N: usize = 1024;
        let power = |lo: f64, hi: f64| -> f64 {
            let (b0, b1) = ((lo * N as f64 / 48_000.0) as usize, (hi * N as f64 / 48_000.0) as usize);
            let mut p = 0.0;
            for f in e.chunks_exact(N).step_by(4) {
                for b in b0..=b1 {
                    let (mut re, mut im) = (0.0, 0.0);
                    for (n, v) in f.iter().enumerate() {
                        let w = 0.5 - 0.5 * (2.0 * core::f64::consts::PI * n as f64 / N as f64).cos();
                        let a = 2.0 * core::f64::consts::PI * (b * n) as f64 / N as f64;
                        re += v * w * a.cos();
                        im -= v * w * a.sin();
                    }
                    p += re * re + im * im;
                }
            }
            p / (b1 - b0 + 1) as f64
        };
        (10.0 * power(3000.0, 5500.0).log10(), 10.0 * (s / tot).log10())
    }

    /// Band 0's shaping moves the coding error toward the bass: the error at 3-5.5 kHz, where
    /// this signal has nothing to mask it, falls by several dB, for at most a few dB of total
    /// SNR (the error follows the signal instead of lying flat under it).
    #[test]
    fn band0_shaping_moves_the_error_under_the_bass() {
        let (flat_hf, flat_snr) = hf_share_and_snr(presets::SB372HF_A);
        for cfg in [presets::SB372HF_A_NS, presets::SB372HF_A_NSC, presets::SB372HF_A_NSC2] {
            let (ns_hf, ns_snr) = hf_share_and_snr(cfg);
            std::println!("3-5.5 kHz error {flat_hf:.1} -> {ns_hf:.1} dB, SNR {flat_snr:.1} -> {ns_snr:.1} dB");
            assert!(ns_hf < flat_hf - 3.0, "3-5.5 kHz error {flat_hf:.1} -> {ns_hf:.1} dB");
            assert!(ns_snr > flat_snr - 6.0, "SNR {flat_snr:.1} -> {ns_snr:.1} dB");
        }
        // the fixed tilt pushes the error down in frequency too, less than a fit
        let (t_hf, t_snr) = hf_share_and_snr(presets::SB372HF_A_NST);
        std::println!("tilt: 3-5.5 kHz error {flat_hf:.1} -> {t_hf:.1} dB, SNR {flat_snr:.1} -> {t_snr:.1} dB");
        assert!(t_hf < flat_hf - 1.0, "tilt: 3-5.5 kHz error {flat_hf:.1} -> {t_hf:.1} dB");
        assert!(t_snr > flat_snr - 6.0, "tilt: SNR {flat_snr:.1} -> {t_snr:.1} dB");
    }

    /// The shaper's fit of a steady tone goes past order 1 (the running sums need the
    /// λ^(k/2) lag window to stay positive definite) and its feedback taps are A(z/γ)'s.
    #[test]
    fn band_shaper_fits_a_tone() {
        let tone = |i: i32| (0.2 * (2.0 * core::f32::consts::PI * 1000.0 * i as f32 / 12_000.0).sin() * (1 << 23) as f32) as i32;
        let mut s = BandShaper::new(0.7, 2, 0.0);
        let mut t = BandShaper::new(0.7, 2, 0.5);
        for i in 0..4000 {
            s.update(tone(i), tone(i));
            t.update(tone(i), tone(i));
        }
        // a pure tone, order 2: A(z) ≈ 1 − 2cos(ω) z^−1 + z^−2, so c ≈ [2cos(ω)·γ, −γ²]
        let w = 2.0 * core::f32::consts::PI * 1000.0 / 12_000.0;
        assert!((s.c[0] - 2.0 * w.cos() * 0.7).abs() < 0.05, "c0 {}", s.c[0]);
        assert!((s.c[1] + 0.49).abs() < 0.05, "c1 {}", s.c[1]);
        // a tilt adds one tap: (1 − Σ g z^−k)(1 − β z^−1)
        assert!((t.c[0] - (s.c[0] + 0.5)).abs() < 1e-6);
        assert!((t.c[1] - (s.c[1] - 0.5 * s.c[0])).abs() < 1e-6);
        assert!((t.c[2] + 0.5 * s.c[1]).abs() < 1e-6);
    }

    /// Hostile input (full-scale noise, a full-scale square wave, silence, clicks) stays
    /// bounded: the feedback is clamped to the quantiser's range, so the shaped codec's peak
    /// error is never far above the unshaped one's.
    #[test]
    fn noise_shaping_stays_bounded_on_hostile_input() {
        let run = |cfg: Config| -> f64 {
            let mut enc = SubbandAdpcmNsFx::new(cfg);
            let mut dec = SubbandAdpcmFx::new(cfg);
            let delay = Encoder::algorithmic_delay(&enc) as usize;
            let mut seed = 1u32;
            let (mut x, mut y) = (Vec::new(), Vec::new());
            let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
            for g in 0..24_000usize {
                let mut l = [0i32; GROUP];
                for i in 0..GROUP {
                    let n = g * GROUP + i;
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    l[i] = match (g / 4000) % 4 {
                        0 => (seed >> 8) as i32 - (1 << 23),
                        1 => if (n / 120) % 2 == 0 { FULL_SCALE - 1 } else { -FULL_SCALE },
                        2 => 0,
                        _ => if n % 4800 == 0 { FULL_SCALE - 1 } else { 0 },
                    };
                }
                let info = enc.side_info();
                let bits = enc.encode(&l, &l);
                dec.apply_side_info(info);
                dec.decode(bits, &mut dl, &mut dr);
                x.extend_from_slice(&l);
                y.extend_from_slice(&dl);
            }
            let peak = (0..x.len() - delay).map(|i| (y[i + delay] - x[i]).unsigned_abs()).max().unwrap();
            20.0 * (peak as f64 / FULL_SCALE as f64).log10()
        };
        let flat = run(presets::SB372HF_A);
        for cfg in [
            presets::SB372HF_A_NS,
            presets::SB372HF_A_NSL,
            presets::SB372HF_A_NSC,
            presets::SB372HF_A_NSC2,
            presets::SB372HF_A_NST,
        ] {
            let ns = run(cfg);
            std::println!("peak error {flat:.1} -> {ns:.1} dBFS");
            assert!(ns < flat + 3.0, "peak error {flat:.1} -> {ns:.1} dBFS");
        }
    }

    /// The shaper as first built (codec-quality d2511a67), verbatim but for its name: the
    /// reference the rewritten one must match bit for bit in its first-build mode (`dec` 0,
    /// float feedback), so `_ns`'s published results and blind set stay what it codes.
    #[derive(Clone, Copy)]
    struct FirstBuild {
        gamma: f32,
        tilt: f32,
        order: u8,
        taps: u8,
        count: u16,
        r: [f32; NSB_MAX_ORDER + 1],
        x: [f32; NSB_MAX_ORDER],
        e: [f32; NSB_MAX_ORDER + 1],
        c: [f32; NSB_MAX_ORDER + 1],
    }

    impl FirstBuild {
        fn new(gamma: f32, order: u8, tilt: f32) -> Self {
            let order = if gamma <= 0.0 {
                0
            } else if order as usize > NSB_MAX_ORDER {
                NSB_MAX_ORDER as u8
            } else {
                order
            };
            let mut c = [0.0; NSB_MAX_ORDER + 1];
            c[0] = tilt;
            FirstBuild {
                gamma,
                tilt,
                order,
                taps: order + (tilt != 0.0) as u8,
                count: 0,
                r: [0.0; NSB_MAX_ORDER + 1],
                x: [0.0; NSB_MAX_ORDER],
                e: [0.0; NSB_MAX_ORDER + 1],
                c,
            }
        }
        fn target(&self, x: i32, range: i32) -> i32 {
            let mut fb = 0f32;
            for k in 0..self.taps as usize {
                fb += self.c[k] * self.e[k];
            }
            let lim = range as f32;
            let fb = (fb * (1u32 << 23) as f32).clamp(-lim, lim);
            (x as i64 + fb as i64).clamp(-(1 << 24), 1 << 24) as i32
        }
        fn update(&mut self, x: i32, recon: i32) {
            let n = self.taps as usize;
            let e = (recon as i64 - x as i64) as f32 * NSB_SCALE;
            for k in (1..n).rev() {
                self.e[k] = self.e[k - 1];
            }
            if n > 0 {
                self.e[0] = e.clamp(-1.0, 1.0);
            }
            let p = self.order as usize;
            if p == 0 {
                return;
            }
            let xf = x as f32 * NSB_SCALE;
            self.r[0] = NSB_LAMBDA * self.r[0] + xf * xf;
            for k in 1..=p {
                self.r[k] = NSB_LAMBDA * self.r[k] + xf * self.x[k - 1];
            }
            for k in (1..p).rev() {
                self.x[k] = self.x[k - 1];
            }
            self.x[0] = xf;
            self.count += 1;
            if self.count >= NSB_HOP {
                self.count = 0;
                self.refit();
            }
        }
        fn refit(&mut self) {
            let p = self.order as usize;
            let mut r = [0f32; NSB_MAX_ORDER + 1];
            for k in 0..=p {
                r[k] = self.r[k] * NSB_LAG[k];
            }
            r[0] = r[0] * 1.0001 + NSB_FLOOR;
            let mut a = [0f32; NSB_MAX_ORDER + 1];
            let mut tmp = [0f32; NSB_MAX_ORDER + 1];
            let mut err = r[0];
            for i in 1..=p {
                let mut acc = r[i];
                for j in 1..i {
                    acc -= a[j] * r[i - j];
                }
                let k = acc / err;
                if !(k.abs() < 1.0) {
                    break;
                }
                tmp[..i].copy_from_slice(&a[..i]);
                a[i] = k;
                for j in 1..i {
                    a[j] = tmp[j] - k * tmp[i - j];
                }
                err *= 1.0 - k * k;
            }
            let b = self.tilt;
            let mut g = self.gamma;
            let mut prev = 0f32;
            for k in 0..p {
                let gk = a[k + 1] * g;
                self.c[k] = gk - b * prev + if k == 0 { b } else { 0.0 };
                prev = gk;
                g *= self.gamma;
            }
            if b != 0.0 {
                self.c[p] = -b * prev;
            }
        }
    }

    /// The rewritten shaper (2026-10-15, codec-ns-cheap: shaped bands out of line, i32 instead
    /// of i64 conversions, the range in 32-bit arithmetic, loops unrolled) codes exactly what
    /// the first build coded, group for group, through stereo switches: tilt, order 2/4/8 and
    /// every band shaped (the generic path) included.
    #[test]
    fn rewritten_shaper_codes_what_the_first_build_coded() {
        let tilted = Config { ns_tilt: [0.5, 0.0, 0.0, 0.0], ..presets::SB372HF_A_NS };
        let o2 = Config { ns_order: 2, ..presets::SB372HF_A_NS };
        let o8 = Config { ns_order: 8, ..presets::SB372HF_A_NS };
        let every = Config { ns_gamma: [0.85; 4], ns_order: 8, ..presets::SB372HF_A };
        let tilt_only = Config { ns_tilt: [0.8, 0.0, 0.0, 0.0], ..presets::SB372HF_A };
        for cfg in [presets::SB372HF_A_NS, presets::SB372HF_C_NSL, tilted, o2, o8, every, tilt_only] {
            let mut new = SubbandAdpcmNsFx::new(cfg);
            let mut old = SubbandAdpcmFx::new(cfg);
            let mk = |k: usize| FirstBuild::new(cfg.ns_gamma[k], cfg.ns_order, cfg.ns_tilt[k]);
            let ch = [mk(0), mk(1), mk(2), mk(3)];
            let mut ns = [ch, ch];
            let mut switches = 0;
            for (g, (l, r)) in signal(30_000).iter().enumerate() {
                if g % 4 == 0 {
                    let p = (g / 4) as u32;
                    assert_eq!(new.resync_field(p), old.resync_field(p));
                }
                let a = new.encode(l, r);
                let b = old.encode_with(l, r, |c: usize, k: usize, coder: &mut FastBandFx, x: i32| {
                    let s = &mut ns[c][k];
                    if s.taps == 0 {
                        return coder.encode(x);
                    }
                    let (code, recon) = coder.encode_recon(s.target(x, coder.range()));
                    s.update(x, recon);
                    code
                });
                if old.switches != switches {
                    switches = old.switches;
                    for c in &mut ns {
                        for s in c {
                            s.e = [0.0; NSB_MAX_ORDER + 1];
                        }
                    }
                }
                assert_eq!(a, b, "group {g}");
            }
            assert!(old.stereo_switches() > 0);
        }
    }

    /// The batched autocorrelation and the integer feedback fit a steady tone as the running
    /// sum does (A(z/γ) of a tone at order 2), and the integer taps are the float ones in Q28.
    #[test]
    fn batched_integer_shaper_fits_a_tone() {
        let tone = |i: i32| (0.2 * (2.0 * core::f32::consts::PI * 1000.0 * i as f32 / 12_000.0).sin() * (1 << 23) as f32) as i32;
        for (hop, dec) in [(64, 1), (16, 1), (64, 2)] {
            let mut s = BandShaper::new(0.7, 2, 0.0).with_update(hop, dec).with_int(true);
            for i in 0..4000 {
                s.update(tone(i), tone(i));
            }
            let w = 2.0 * core::f32::consts::PI * 1000.0 / 12_000.0;
            assert!((s.c[0] - 2.0 * w.cos() * 0.7).abs() < 0.05, "hop {hop} dec {dec}: c0 {}", s.c[0]);
            assert!((s.c[1] + 0.49).abs() < 0.05, "hop {hop} dec {dec}: c1 {}", s.c[1]);
            for k in 0..3 {
                assert_eq!(s.ci[k], q28(s.c[k]));
            }
        }
    }
}
