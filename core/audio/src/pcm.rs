// SPDX-License-Identifier: AGPL-3.0-or-later
//! The `pcm` link mode's block ([`osrf_link_mode::Fec::PcmUep`], `docs/link/pcm_mode.md`):
//! one stereo mix of 16-bit PCM, the top `k` bits of every sample under two BCH(m 8, t 6)
//! codewords, the low bits bare.
//!
//! ```text
//! desc(8) │ g0 │ g1 │ g2 │ g3 │ det0(4) par0(48) │ det1(3) par1(48) │ tag(8)        = 631 bits
//!           each group: sample i of the group, left 16 bits then right 16, i = 0..3, MSB first
//! ```
//!
//! Codeword j covers the descriptor, the tag, the top `k` bits of both channels of every
//! sample s of the block with s mod 2 = j (in sample order, left then right) and its detection
//! parity bits; its BCH parity follows its detection parity on air.  So the samples' bits go
//! out in time order a group at a time (the rack's group streaming, D49 S3, is unchanged), and
//! a codeword that cannot be corrected costs every other sample, which is filled from its two
//! neighbours ([`conceal_samples`]).  The codewords share the descriptor and the tag as the
//! mixes of the other modes do: the first decoded writes them back corrected for the second.
//!
//! Detection parity: check c of codeword j is the parity of its data bits i with i mod n_j = c
//! (n = 4, 3), over the descriptor, tag and protected bits, inside the codeword (so the BCH
//! corrects it with the rest).  A codeword that decodes but fails it is treated as one that
//! did not decode: a wrong correction passes 1 time in 2^n.  It matters where the keyed tag
//! cannot be checked: a block with one codeword lost plays the other's samples.

use super::*;
use osrf_fec::{WideBch, WideTables};
use osrf_link_mode::pcm_uep;

/// The codewords' lookup tables (they depend on m and t only), built at compile time.
static TABLES: WideTables<{ pcm_uep::T as usize }> = match WideBch::new(pcm_uep::M, pcm_uep::T, 1) {
    Some(c) => c.tables(),
    None => panic!("pcm code"),
};

/// Where a PCM plan's bits are (offsets in the block).
#[derive(Clone, Copy, Debug)]
pub struct PcmPlan {
    pub codes: [WideBch; pcm_uep::CODEWORDS],
    /// Top bits of each sample code under the codewords.
    pub k: u32,
    pub channels: u32,
    /// Detection parity of each codeword: offset and length; its BCH parity follows it.
    pub det_start: [u32; pcm_uep::CODEWORDS],
    pub det_bits: [u32; pcm_uep::CODEWORDS],
}

impl PcmPlan {
    /// The plan for `cfg` with its groups from `first` (the bit after the descriptor):
    /// (plan, the groups' starts, the bit after the last codeword's parity).
    pub(crate) fn new(
        cfg: &osrf_codec::pcm::PcmConfig,
        first: u32,
    ) -> Option<(PcmPlan, [u32; GROUPS_PER_BLOCK], u32)> {
        let channels = cfg.channels as u32;
        let k = cfg.protected_msbs as u32;
        if !(1..=16).contains(&k) || !(1..=2).contains(&channels) {
            return None;
        }
        let per_group = cfg.bits_per_group();
        let group_start: [u32; GROUPS_PER_BLOCK] =
            core::array::from_fn(|g| first + g as u32 * per_group);
        let mut bit = first + GROUPS_PER_BLOCK as u32 * per_group;
        let mut codes = [WideBch::new(pcm_uep::M, pcm_uep::T, 1)?; pcm_uep::CODEWORDS];
        let mut det_start = [0; pcm_uep::CODEWORDS];
        for j in 0..pcm_uep::CODEWORDS {
            let samples = (0..SAMPLES_PER_BLOCK)
                .filter(|s| s % pcm_uep::CODEWORDS == j)
                .count() as u32;
            let data =
                BLOCK_DESC_BITS + BLOCK_TAG_BITS + samples * channels * k + pcm_uep::DETECT_BITS[j];
            codes[j] = WideBch::new(pcm_uep::M, pcm_uep::T, data as u16)?.with_tables(&TABLES);
            det_start[j] = bit;
            bit += pcm_uep::DETECT_BITS[j] + codes[j].parity_bits() as u32;
        }
        Some((
            PcmPlan {
                codes,
                k,
                channels,
                det_start,
                det_bits: pcm_uep::DETECT_BITS,
            },
            group_start,
            bit,
        ))
    }
    /// Bits of codeword j's data before its detection parity: descriptor, tag, protected bits.
    fn covered(&self, j: usize) -> u32 {
        self.codes[j].data_bits() as u32 - self.det_bits[j]
    }
}

/// Offset of sample `s`'s 16-bit code in channel `ch`.
#[inline]
fn sample_at(plan: &BlockPlan, s: usize, ch: u32) -> u32 {
    let p = plan.pcm.as_ref().unwrap();
    plan.mixes[0].group_start[s / GROUP] + ((s % GROUP) as u32 * p.channels + ch) * 16
}

/// The samples codeword `j` carries, as a mask (bit s = sample s).
pub const fn samples_of(j: usize) -> u16 {
    // CODEWORDS = 2: even samples, odd samples
    0x5555 << j
}

/// Detection parity of the first `len` bits of `scratch` into `p` checks: bit c of the result
/// is the parity of the bits i with i mod p = c.
fn det_parity(scratch: &[u8], len: u32, p: u32) -> u32 {
    debug_assert!((1..=8).contains(&p) && 24 % p == 0 || p == 8);
    // 24-bit runs (24 is a multiple of 3 and 4, so every run starts on check 0): check c is
    // the parity of the run's bits under mask c, MSB-first positions b with b mod p = c
    let mut masks = [0u32; 8];
    for b in 0..24 {
        masks[(b % p) as usize] |= 1 << (23 - b);
    }
    let mut acc = [0u32; 8];
    let mut i = 0;
    while i < len {
        let n = (len - i).min(24);
        let w = peek_bits(scratch, i, n) << (24 - n);
        for c in 0..p as usize {
            acc[c] ^= w & masks[c];
        }
        i += n;
    }
    let mut v = 0u32;
    for c in 0..p as usize {
        v |= (acc[c].count_ones() & 1) << c;
    }
    v
}

/// Codeword `j`'s data (descriptor, tag, protected bits, detection parity) and, with `parity`,
/// its BCH parity, from `block` into `scratch` from bit 0.
fn gather(plan: &BlockPlan, j: usize, block: &[u8], scratch: &mut [u8], parity: bool) {
    let p = plan.pcm.as_ref().unwrap();
    copy_bits(scratch, 0, block, 0, BLOCK_DESC_BITS);
    copy_bits(
        scratch,
        BLOCK_DESC_BITS,
        block,
        plan.tag_start,
        BLOCK_TAG_BITS,
    );
    let mut o = BLOCK_DESC_BITS + BLOCK_TAG_BITS;
    for s in (j..SAMPLES_PER_BLOCK).step_by(pcm_uep::CODEWORDS) {
        for ch in 0..p.channels {
            copy_bits(scratch, o, block, sample_at(plan, s, ch), p.k);
            o += p.k;
        }
    }
    let tail = p.det_bits[j]
        + if parity {
            p.codes[j].parity_bits() as u32
        } else {
            0
        };
    copy_bits(scratch, o, block, p.det_start[j], tail);
}

/// Codeword `j` whole (data and parity) from bit 0 of `scratch` (diversity scoring).
pub(crate) fn gather_codeword(plan: &BlockPlan, j: usize, block: &[u8], scratch: &mut [u8]) {
    gather(plan, j, block, scratch, true)
}

/// Inverse of [`gather`] for the data (after a correction).
fn scatter(plan: &BlockPlan, j: usize, scratch: &[u8], block: &mut [u8]) {
    let p = plan.pcm.as_ref().unwrap();
    copy_bits(block, 0, scratch, 0, BLOCK_DESC_BITS);
    copy_bits(
        block,
        plan.tag_start,
        scratch,
        BLOCK_DESC_BITS,
        BLOCK_TAG_BITS,
    );
    let mut o = BLOCK_DESC_BITS + BLOCK_TAG_BITS;
    for s in (j..SAMPLES_PER_BLOCK).step_by(pcm_uep::CODEWORDS) {
        for ch in 0..p.channels {
            copy_bits(block, sample_at(plan, s, ch), scratch, o, p.k);
            o += p.k;
        }
    }
    copy_bits(block, p.det_start[j], scratch, o, p.det_bits[j]);
}

/// The transmitter's part: every codeword's detection parity and BCH parity into `plain`
/// (descriptor, tag and samples already there).
pub(crate) fn encode(plan: &BlockPlan, plain: &mut [u8]) {
    let p = plan.pcm.as_ref().unwrap();
    for j in 0..pcm_uep::CODEWORDS {
        let mut scratch = [0u8; 32];
        gather(plan, j, plain, &mut scratch, false);
        let covered = p.covered(j);
        let d = det_parity(&scratch, covered, p.det_bits[j]);
        poke_bits(&mut scratch, covered, d, p.det_bits[j]);
        p.codes[j].encode(&mut scratch, 0);
        copy_bits(
            plain,
            p.det_start[j],
            &scratch,
            covered,
            p.det_bits[j] + p.codes[j].parity_bits() as u32,
        );
    }
}

/// The receiver's part: every codeword corrected in turn (each written back, the shared
/// descriptor and tag included, before the next is gathered) and its detection parity checked.
/// Returns (bits corrected, the codewords that failed as a mask).
pub(crate) fn correct(plan: &BlockPlan, block: &mut [u8]) -> (u32, u8) {
    let p = plan.pcm.as_ref().unwrap();
    let (mut fixed, mut failed) = (0u32, 0u8);
    for j in 0..pcm_uep::CODEWORDS {
        let mut scratch = [0u8; 32];
        gather(plan, j, block, &mut scratch, true);
        let covered = p.covered(j);
        let ok = p.codes[j].decode(&mut scratch, 0).filter(|_| {
            det_parity(&scratch, covered, p.det_bits[j])
                == peek_bits(&scratch, covered, p.det_bits[j])
        });
        match ok {
            Some(n) => {
                fixed += n as u32;
                if n > 0 {
                    scatter(plan, j, &scratch, block);
                }
            }
            None => failed |= 1 << j,
        }
    }
    (fixed, failed)
}

/// The tag's input for a PCM block: the descriptor, then the top `k` bits of every sample code
/// in block order (sample, then channel).  Returns the byte length.
pub(crate) fn tag_input(plan: &BlockPlan, block: &[u8], scratch: &mut [u8]) -> usize {
    let p = plan.pcm.as_ref().unwrap();
    copy_bits(scratch, 0, block, 0, BLOCK_DESC_BITS);
    let mut o = BLOCK_DESC_BITS;
    for s in 0..SAMPLES_PER_BLOCK {
        for ch in 0..p.channels {
            copy_bits(scratch, o, block, sample_at(plan, s, ch), p.k);
            o += p.k;
        }
    }
    (o as usize).div_ceil(8)
}

/// The samples the failed codewords (`failed`, bit j = codeword j) carried.
pub const fn erased_samples(failed: u8) -> u16 {
    let mut m = 0u16;
    let mut j = 0;
    while j < pcm_uep::CODEWORDS {
        if failed & (1 << j) != 0 {
            m |= samples_of(j);
        }
        j += 1;
    }
    m
}

/// Fill the samples in `mask` (bit s = sample s of the block) of both channels, alike, from
/// the samples of the same block that arrived: a sample between two good ones is the straight
/// line between them (their mean, for the one-sample gaps a lost codeword leaves); with good
/// samples on one side only, the nearest is held.  Nothing outside the block is used: no
/// earlier output and no later block (no look-ahead into later
/// blocks); a block with no good sample is left as it is (the whole-block concealment's job).
pub fn conceal_samples(out: &mut MixBlock, mask: u16) {
    if mask == 0 || mask == u16::MAX {
        return;
    }
    let bad = |s: usize| mask & (1 << s) != 0;
    for ch in 0..2 {
        let mut v = [0i32; SAMPLES_PER_BLOCK];
        for s in 0..SAMPLES_PER_BLOCK {
            v[s] = if ch == 0 {
                out.left[s / GROUP][s % GROUP]
            } else {
                out.right[s / GROUP][s % GROUP]
            };
        }
        let mut s = 0;
        while s < SAMPLES_PER_BLOCK {
            if !bad(s) {
                s += 1;
                continue;
            }
            let mut e = s;
            while e < SAMPLES_PER_BLOCK && bad(e) {
                e += 1;
            }
            match (s.checked_sub(1), (e < SAMPLES_PER_BLOCK).then_some(e)) {
                (Some(a), Some(b)) => {
                    let (l, r, span) = (v[a] as i64, v[b] as i64, (b - a) as i64);
                    for x in s..e {
                        v[x] = (l + (r - l) * (x - a) as i64 / span) as i32;
                    }
                }
                (Some(a), None) => {
                    let h = v[a];
                    v[s..e].fill(h);
                }
                (None, Some(b)) => {
                    let h = v[b];
                    v[s..e].fill(h);
                }
                (None, None) => {}
            }
            s = e;
        }
        for s in 0..SAMPLES_PER_BLOCK {
            if ch == 0 {
                out.left[s / GROUP][s % GROUP] = v[s];
            } else {
                out.right[s / GROUP][s % GROUP] = v[s];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osrf_codec::pcm::{presets, PcmLink};
    use osrf_link_mode::{profiles, PCM, SINGLE_STEREO};

    extern crate std;
    use std::vec::Vec;

    fn plan() -> BlockPlan {
        BlockPlan::new(&PCM, &SINGLE_STEREO).unwrap()
    }
    fn key() -> StreamKey {
        StreamKey::new(&[0x37; osrf_crypto::KEY_LEN], 0x55)
    }
    /// 16-bit-exact audio (the codec's domain) with some of everything: full scale both ways,
    /// a tone, noise in the low bits.
    fn audio(k: u32) -> MixBlock {
        let mut b = MixBlock::SILENCE;
        let mut x = k.wrapping_mul(2_654_435_761) | 1;
        for s in 0..SAMPLES_PER_BLOCK {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let n = (k as usize * SAMPLES_PER_BLOCK + s) as f32;
            let tone = ((n * 0.05).sin() * 20_000.0) as i32;
            let l = match (k + s as u32) % 41 {
                0 => 32767,
                1 => -32768,
                _ => tone + (x & 0x3F) as i32 - 32,
            };
            let r = (((n * 0.013).cos() * 30_000.0) as i32 + ((x >> 8) & 0xFF) as i32 - 128)
                .clamp(-32768, 32767);
            b.left[s / GROUP][s % GROUP] = l << 8;
            b.right[s / GROUP][s % GROUP] = r << 8;
        }
        b
    }
    /// The air bits codeword `j` covers: descriptor, tag, its samples' top bits, its detection
    /// and BCH parity.
    fn codeword_bits(plan: &BlockPlan, j: usize) -> Vec<u32> {
        let p = plan.pcm.unwrap();
        let mut v: Vec<u32> = (0..BLOCK_DESC_BITS)
            .chain(plan.tag_start..plan.tag_start + BLOCK_TAG_BITS)
            .collect();
        for s in (j..SAMPLES_PER_BLOCK).step_by(2) {
            for ch in 0..2 {
                v.extend((0..p.k).map(|b| sample_at(plan, s, ch) + b));
            }
        }
        v.extend(p.det_start[j]..p.det_start[j] + p.det_bits[j] + p.codes[j].parity_bits() as u32);
        v
    }
    fn send(tx: &mut Transmitter, enc: &mut PcmLink, k: u32) -> ([u8; MAX_BLOCK_BYTES], usize) {
        let mut buf = [0u8; MAX_BLOCK_BYTES];
        let n = tx.encode_block(k, &mut [enc as &mut dyn Encoder], &[audio(k)], &mut buf);
        (buf, n)
    }

    #[test]
    fn plan_layout_and_budget() {
        let p = plan();
        assert_eq!(p.profile().map(|x| x.id), Some(0x0602));
        assert_eq!((p.total_bits, p.bytes(), p.tag_start), (631, 79, 623));
        assert_eq!(p.mixes[0].group_start, [8, 136, 264, 392]);
        let pp = p.pcm.unwrap();
        assert_eq!((pp.det_start, pp.det_bits), ([520, 572], [4, 3]));
        assert_eq!(
            [pp.codes[0].codeword_bits(), pp.codes[1].codeword_bits()],
            [16 + 160 + 4 + 48, 16 + 160 + 3 + 48]
        );
        assert_eq!([pp.codes[0].corrects(), pp.codes[1].corrects()], [6, 6]);
        // every bit of the 631 belongs to exactly one field
        let mut seen = [0u8; 631];
        for b in (0..8).chain(8..520).chain(520..623).chain(623..631) {
            seen[b] += 1;
        }
        assert!(seen.iter().all(|&x| x == 1));
        // the in-band control bit is the 632nd, the provisional block's last
        assert!(p.total_bits < 79 * 8);
        // no other layout
        assert!(BlockPlan::new(&PCM, &osrf_link_mode::DUAL_STEREO).is_err());
        assert!(BlockPlan::new(&PCM, &osrf_link_mode::SINGLE_MONO).is_err());
        assert!(profiles::by_id(0x0602).unwrap().plan_ok());
    }

    trait PlanOk {
        fn plan_ok(&self) -> bool;
    }
    impl PlanOk for profiles::LinkProfile {
        fn plan_ok(&self) -> bool {
            BlockPlan::new(self.mode, self.layout).is_ok()
        }
    }

    #[test]
    fn round_trip_is_bit_exact() {
        let (mut tx, mut rx) = (
            Transmitter::new(plan(), key()),
            Receiver::new(plan(), key(), 0, Listen::Stereo),
        );
        let (mut enc, mut dec) = (PcmLink::new(presets::PCM16), PcmLink::new(presets::PCM16));
        for k in 0..500 {
            let (buf, n) = send(&mut tx, &mut enc, k);
            assert_eq!(n, 79);
            rx.offer(k, &buf[..n]);
            let mut out = MixBlock::SILENCE;
            assert_eq!(
                rx.take(k, &mut dec, &mut out),
                Outcome::Decoded {
                    corrected: 0,
                    concealed: 0
                }
            );
            assert_eq!(out, audio(k), "block {k}");
        }
        assert_eq!(rx.stats.erased_samples, 0);
    }

    #[test]
    fn corrects_up_to_t_in_each_codeword() {
        let p = plan();
        let (mut tx, mut rx) = (
            Transmitter::new(p, key()),
            Receiver::new(p, key(), 0, Listen::Stereo),
        );
        let (mut enc, mut dec) = (PcmLink::new(presets::PCM16), PcmLink::new(presets::PCM16));
        let cw: [Vec<u32>; 2] = [codeword_bits(&p, 0), codeword_bits(&p, 1)];
        let mut x = 7u32;
        for k in 0..400u32 {
            let (mut buf, n) = send(&mut tx, &mut enc, k);
            // up to t errors in each codeword, on bits only that codeword covers (the shared
            // descriptor and tag counted against codeword 0)
            let e = [(k % 7) as usize, ((k / 7) % 7) as usize];
            let mut hit: Vec<u32> = Vec::new();
            for j in 0..2 {
                let own: Vec<u32> = cw[j]
                    .iter()
                    .copied()
                    .filter(|b| j == 0 || !cw[0].contains(b))
                    .collect();
                while hit.iter().filter(|b| own.contains(b)).count() < e[j] {
                    x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let b = own[(x >> 8) as usize % own.len()];
                    if !hit.contains(&b) {
                        hit.push(b);
                    }
                }
            }
            for &b in &hit {
                osrf_fec::flip_bit(&mut buf, b as usize);
            }
            rx.offer(k, &buf[..n]);
            let mut out = MixBlock::SILENCE;
            let o = rx.take(k, &mut dec, &mut out);
            assert_eq!(
                o,
                Outcome::Decoded {
                    corrected: (e[0] + e[1]) as u8,
                    concealed: 0
                },
                "block {k}"
            );
            assert_eq!(out, audio(k), "block {k}");
        }
    }

    #[test]
    fn a_lost_codeword_costs_only_its_samples() {
        let p = plan();
        let (mut tx, mut rx) = (
            Transmitter::new(p, key()),
            Receiver::new(p, key(), 0, Listen::Stereo),
        );
        let (mut enc, mut dec) = (PcmLink::new(presets::PCM16), PcmLink::new(presets::PCM16));
        let cw1: Vec<u32> = codeword_bits(&p, 1)
            .into_iter()
            .filter(|b| *b >= 8 && *b < p.tag_start)
            .collect();
        for k in 0..60u32 {
            let (mut buf, n) = send(&mut tx, &mut enc, k);
            let lose = k % 3 == 1;
            if lose {
                // 12 errors in codeword 1's own bits: past t = 6
                for i in 0..12 {
                    osrf_fec::flip_bit(&mut buf, cw1[(i * 17 + k as usize) % cw1.len()] as usize);
                }
            }
            rx.offer(k, &buf[..n]);
            let mut out = MixBlock::SILENCE;
            let o = rx.take(k, &mut dec, &mut out);
            // played either way, and the next clean block plays too (no re-arm)
            assert_eq!(
                o,
                Outcome::Decoded {
                    corrected: 0,
                    concealed: 0
                },
                "block {k}"
            );
            let mut want = audio(k);
            if lose {
                conceal_samples(&mut want, samples_of(1));
            }
            assert_eq!(out, want, "block {k}");
            // the even samples, codeword 0's, exactly as sent
            for s in (0..SAMPLES_PER_BLOCK).step_by(2) {
                assert_eq!(
                    out.left[s / GROUP][s % GROUP],
                    audio(k).left[s / GROUP][s % GROUP]
                );
            }
        }
        assert_eq!(rx.stats.erased_samples, 20 * 8);
        assert_eq!(rx.stats.uncorrectable, 0);
    }

    #[test]
    fn both_codewords_lost_is_a_lost_block_and_rearms() {
        let p = plan();
        let (mut tx, mut rx) = (
            Transmitter::new(p, key()),
            Receiver::new(p, key(), 0, Listen::Stereo),
        );
        let (mut enc, mut dec) = (PcmLink::new(presets::PCM16), PcmLink::new(presets::PCM16));
        let mut outcomes = Vec::new();
        for k in 0..4u32 {
            let (mut buf, n) = send(&mut tx, &mut enc, k);
            if k == 1 {
                for j in 0..2 {
                    let own: Vec<u32> = codeword_bits(&p, j)
                        .into_iter()
                        .filter(|b| *b >= 8 && *b < p.tag_start)
                        .collect();
                    for i in 0..10 {
                        osrf_fec::flip_bit(&mut buf, own[i * 13] as usize);
                    }
                }
            }
            rx.offer(k, &buf[..n]);
            let mut out = MixBlock::SILENCE;
            outcomes.push(rx.take(k, &mut dec, &mut out));
        }
        assert_eq!(outcomes[1], Outcome::Uncorrectable);
        assert_eq!(outcomes[2], Outcome::Rearmed);
        assert_eq!(
            outcomes[3],
            Outcome::Decoded {
                corrected: 0,
                concealed: 0
            }
        );
    }

    #[test]
    fn low_bits_pass_through_uncorrected() {
        let p = plan();
        let (mut tx, mut rx) = (
            Transmitter::new(p, key()),
            Receiver::new(p, key(), 0, Listen::Stereo),
        );
        let (mut enc, mut dec) = (PcmLink::new(presets::PCM16), PcmLink::new(presets::PCM16));
        let (mut buf, n) = send(&mut tx, &mut enc, 0);
        // the LSB of sample 5's right code and bit 10 (the top unprotected one) of sample 6's left
        osrf_fec::flip_bit(&mut buf, (sample_at(&p, 5, 1) + 15) as usize);
        osrf_fec::flip_bit(&mut buf, (sample_at(&p, 6, 0) + 10) as usize);
        rx.offer(0, &buf[..n]);
        let mut out = MixBlock::SILENCE;
        assert_eq!(
            rx.take(0, &mut dec, &mut out),
            Outcome::Decoded {
                corrected: 0,
                concealed: 0
            }
        );
        let mut want = audio(0);
        want.right[1][1] = (((want.right[1][1] >> 8) as u16 ^ 1) as i16 as i32) << 8;
        want.left[1][2] = (((want.left[1][2] >> 8) as u16 ^ (1 << 5)) as i16 as i32) << 8;
        assert_eq!(out, want);
    }

    #[test]
    fn a_stranger_fails_the_tag() {
        let p = plan();
        let mut tx = Transmitter::new(p, StreamKey::new(&[0x11; osrf_crypto::KEY_LEN], 0x55));
        let mut rx = Receiver::new(p, key(), 0, Listen::Stereo);
        let (mut enc, mut dec) = (PcmLink::new(presets::PCM16), PcmLink::new(presets::PCM16));
        let mut played = 0;
        for k in 0..300u32 {
            let (buf, n) = send(&mut tx, &mut enc, k);
            rx.offer(k, &buf[..n]);
            let mut out = MixBlock::SILENCE;
            if matches!(rx.take(k, &mut dec, &mut out), Outcome::Decoded { .. }) {
                played += 1;
            }
        }
        assert_eq!(played, 0, "{:?}", rx.stats);
    }

    #[test]
    fn a_decode_job_replays_the_same_audio() {
        let p = plan();
        let (mut tx, mut rx) = (
            Transmitter::new(p, key()),
            Receiver::new(p, key(), 0, Listen::Stereo),
        );
        let (mut enc, mut dec) = (PcmLink::new(presets::PCM16), PcmLink::new(presets::PCM16));
        let cw0: Vec<u32> = codeword_bits(&p, 0)
            .into_iter()
            .filter(|b| *b >= 8 && *b < p.tag_start)
            .collect();
        for k in 0..20u32 {
            let (mut buf, n) = send(&mut tx, &mut enc, k);
            if k % 2 == 1 {
                for i in 0..9 {
                    osrf_fec::flip_bit(&mut buf, cw0[i * 19] as usize);
                }
            }
            rx.offer(k, &buf[..n]);
            let mut job = DecodeJob::new(Listen::Stereo);
            let mut scratch = MixBlock::SILENCE;
            let o = rx.take(k, &mut job, &mut scratch);
            assert_eq!(
                o,
                Outcome::Decoded {
                    corrected: 0,
                    concealed: 0
                }
            );
            assert_eq!(job.erased, if k % 2 == 1 { samples_of(0) } else { 0 });
            let mut out = MixBlock::SILENCE;
            job.replay(&mut dec, &mut out);
            let mut want = audio(k);
            conceal_samples(&mut want, job.erased);
            assert_eq!(out, want, "block {k}");
        }
    }

    #[test]
    fn diversity_plays_the_copy_that_plays_more() {
        let p = plan();
        let (mut enc, mut dec) = (PcmLink::new(presets::PCM16), PcmLink::new(presets::PCM16));
        let own = |j: usize| -> Vec<u32> {
            codeword_bits(&p, j)
                .into_iter()
                .filter(|b| *b >= 8 && *b < p.tag_start)
                .collect()
        };
        let (cw0, cw1) = (own(0), own(1));
        let mut tx = Transmitter::new(p, key());
        let mut rx = Receiver::new(p, key(), 0, Listen::Stereo);
        for k in 0..30u32 {
            let (clean, n) = send(&mut tx, &mut enc, k);
            let (mut a, mut b) = (clean, clean);
            match k % 3 {
                // A loses codeword 1, B is whole: B plays, all of it
                0 => (0..10).for_each(|i| osrf_fec::flip_bit(&mut a, cw1[i * 7] as usize)),
                // A whole with a few errors, B loses codeword 0: A
                1 => {
                    (0..3).for_each(|i| osrf_fec::flip_bit(&mut a, cw0[i * 11] as usize));
                    (0..10).for_each(|i| osrf_fec::flip_bit(&mut b, cw0[i * 7] as usize));
                }
                // each loses a different codeword: the first (preferred) copy, its samples filled
                _ => {
                    (0..10).for_each(|i| osrf_fec::flip_bit(&mut a, cw1[i * 7] as usize));
                    (0..10).for_each(|i| osrf_fec::flip_bit(&mut b, cw0[i * 7] as usize));
                }
            }
            rx.offer(k, &a[..n]);
            rx.offer(k, &b[..n]);
            let mut out = MixBlock::SILENCE;
            let o = rx.take(k, &mut dec, &mut out);
            assert!(
                matches!(o, Outcome::Decoded { concealed: 0, .. }),
                "block {k}: {o:?}"
            );
            let mut want = audio(k);
            if k % 3 == 2 {
                conceal_samples(&mut want, samples_of(1));
            }
            assert_eq!(out, want, "block {k}");
        }
        assert_eq!(rx.stats.paired, 30);
    }

    #[test]
    fn host_cost_of_a_block_check() {
        // not an assertion of speed: the numbers `docs/link/pcm_mode.md` quotes (host ns a
        // block, the whole check: both codewords, the tag; and the standard mode's for scale)
        let p = plan();
        let (cw0, cw1) = (codeword_bits(&p, 0), codeword_bits(&p, 1));
        let own1: Vec<u32> = cw1.iter().copied().filter(|b| !cw0.contains(b)).collect();
        let time = |plan: &BlockPlan, ins: &[CheckIn]| -> (f64, u32) {
            let mut best = f64::MAX;
            let mut ok = 0;
            for _ in 0..20 {
                ok = 0;
                let t0 = std::time::Instant::now();
                for i in ins {
                    ok += check_block(plan, 0, &key(), i).tag_ok as u32;
                }
                best = best.min(t0.elapsed().as_nanos() as f64 / ins.len() as f64);
            }
            (best, ok)
        };
        let mut tx = Transmitter::new(p, key());
        let mut enc = PcmLink::new(presets::PCM16);
        for (name, e0, e1) in [
            ("clean", 0usize, 0usize),
            ("1 + 1 errors", 1, 1),
            ("3 + 3", 3, 3),
            ("6 + 6 (t each)", 6, 6),
            ("6 + 9 (one lost)", 6, 9),
        ] {
            let mut ins = Vec::new();
            for k in 0..64u32 {
                let (mut buf, n) = send(&mut tx, &mut enc, k);
                for i in 0..e0 {
                    osrf_fec::flip_bit(
                        &mut buf,
                        cw0[(20 + i * 23 + k as usize) % cw0.len()] as usize,
                    );
                }
                for i in 0..e1 {
                    osrf_fec::flip_bit(
                        &mut buf,
                        own1[(7 + i * 19 + k as usize) % own1.len()] as usize,
                    );
                }
                let mut block = buf;
                key().xor_keystream(k, &mut block[..n]);
                ins.push(CheckIn {
                    period: k,
                    len: n as u16,
                    block,
                });
            }
            let (ns, ok) = time(&p, &ins);
            std::println!(
                "pcm check_block, {name}: {ns:.0} ns a block on the host ({ok} of 64 tags ok)"
            );
            if e1 <= 6 {
                assert_eq!(ok, 64);
            }
        }
        // standard, two stereo mixes, for scale (its clean check, the tag included)
        let sp = BlockPlan::new(&osrf_link_mode::STANDARD, &osrf_link_mode::DUAL_STEREO).unwrap();
        let mut stx = Transmitter::new(sp, key());
        let mut encs: Vec<osrf_codec::sbadpcm::SubbandAdpcm> = (0..2)
            .map(|_| match osrf_link_mode::STANDARD.stereo {
                osrf_link_mode::Codec::Subband(c) => osrf_codec::sbadpcm::SubbandAdpcm::new(*c),
                _ => unreachable!(),
            })
            .collect();
        let mut ins = Vec::new();
        for k in 0..64u32 {
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            let (a, b) = encs.split_at_mut(1);
            let n = stx.encode_block(
                k,
                &mut [&mut a[0] as &mut dyn Encoder, &mut b[0]],
                &[audio(k), audio(k + 1)],
                &mut buf,
            );
            key().xor_keystream(k, &mut buf[..n]);
            ins.push(CheckIn {
                period: k,
                len: n as u16,
                block: buf,
            });
        }
        let (ns, ok) = time(&sp, &ins);
        std::println!(
            "standard check_block, clean: {ns:.0} ns a block on the host ({ok} of 64 tags ok)"
        );
        // the parts of a clean pcm check: the codewords' remainder passes, and the tag
        let mut blocks = Vec::new();
        for k in 0..64u32 {
            let (mut b, n) = send(&mut tx, &mut enc, k);
            key().xor_keystream(k, &mut b[..n]);
            blocks.push(b);
        }
        let t0 = std::time::Instant::now();
        for _ in 0..20 {
            for b in &blocks {
                let mut x = *b;
                std::hint::black_box(correct(&p, &mut x));
            }
        }
        let codes = t0.elapsed().as_nanos() as f64 / (20.0 * 64.0);
        let t0 = std::time::Instant::now();
        for _ in 0..20 {
            for (k, b) in blocks.iter().enumerate() {
                std::hint::black_box(bench_tag_check(&p, &key(), k as u32, b, None));
            }
        }
        let tag = t0.elapsed().as_nanos() as f64 / (20.0 * 64.0);
        std::println!("pcm clean check's parts: codewords {codes:.0} ns, tag {tag:.0} ns");
        // the rack's side: a block from the codec's groups (parity, tag, keystream)
        let encoded: Vec<EncodedBlock> = (0..64u32)
            .map(|k| encode_groups(&mut [&mut enc as &mut dyn Encoder], &[audio(k)], 1, k))
            .collect();
        let t0 = std::time::Instant::now();
        let mut out = [0u8; MAX_BLOCK_BYTES];
        for _ in 0..20 {
            for (k, e) in encoded.iter().enumerate() {
                std::hint::black_box(tx.pack_block(k as u32, e, &mut out));
            }
        }
        let pack = t0.elapsed().as_nanos() as f64 / (20.0 * 64.0);
        let sencoded: Vec<EncodedBlock> = (0..64u32)
            .map(|k| {
                let (a, b) = encs.split_at_mut(1);
                encode_groups(
                    &mut [&mut a[0] as &mut dyn Encoder, &mut b[0]],
                    &[audio(k), audio(k + 1)],
                    2,
                    k,
                )
            })
            .collect();
        let t0 = std::time::Instant::now();
        for _ in 0..20 {
            for (k, e) in sencoded.iter().enumerate() {
                std::hint::black_box(stx.pack_block(k as u32, e, &mut out));
            }
        }
        let spack = t0.elapsed().as_nanos() as f64 / (20.0 * 64.0);
        std::println!("pack_block (rack, codecs' output to the block): pcm {pack:.0} ns, standard two mixes {spack:.0} ns");
    }

    #[test]
    fn detection_parity_matches_bit_by_bit() {
        let mut buf = [0u8; 32];
        let mut x = 0x1234_5678u32;
        for b in buf.iter_mut() {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            *b = (x >> 16) as u8;
        }
        for (len, p) in [(176u32, 4u32), (175, 3), (33, 4), (7, 3), (0, 4)] {
            let mut want = 0u32;
            for i in 0..len {
                if osrf_fec::get_bit(&buf, i as usize) {
                    want ^= 1 << (i % p);
                }
            }
            assert_eq!(det_parity(&buf, len, p), want, "{len} {p}");
        }
    }

    #[test]
    fn conceal_samples_fills_from_neighbours_inside_the_block() {
        let mut b = MixBlock::SILENCE;
        for s in 0..16 {
            b.left[s / 4][s % 4] = 100 * s as i32;
            b.right[s / 4][s % 4] = -(10 * s as i32);
        }
        let want = b;
        // every other sample (a lost codeword): the means of the neighbours, the edge held
        for j in 0..2 {
            let mut x = want;
            for s in 0..16 {
                if samples_of(j) & (1 << s) != 0 {
                    x.left[s / 4][s % 4] = 7777;
                    x.right[s / 4][s % 4] = -7777;
                }
            }
            conceal_samples(&mut x, samples_of(j));
            for s in 0..16 {
                let (l, r) = (x.left[s / 4][s % 4], x.right[s / 4][s % 4]);
                if (j == 0 && s == 0) || (j == 1 && s == 15) {
                    // held from the one neighbour in the block
                    let n = if s == 0 { 1 } else { 14 };
                    assert_eq!((l, r), (100 * n, -10 * n));
                } else {
                    assert_eq!((l, r), (100 * s as i32, -(10 * s as i32)), "j {j} s {s}");
                }
            }
        }
        // a run: a straight line between its ends
        let mut x = want;
        conceal_samples(&mut x, 0b0000_0000_0111_1000);
        assert_eq!(x, want);
        let mut x = want;
        conceal_samples(&mut x, u16::MAX);
        assert_eq!(x, want, "nothing to fill from: left alone");
    }
}
