// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![allow(clippy::needless_range_loop)]
#![allow(async_fn_in_trait)]

//! The audio transport (`PLATFORM_PLAN.md` A2, §4.6).
//!
//! Air time is divided into **blocks** of four codec groups (333 µs at
//! 48 kHz).  One block carries every mix on the carrier:
//!
//! ```text
//! desc(8) │ resync fields │ g0: mix0 mix1 … │ g1: mix0 mix1 … │ … │ mix0 parity │ mix1 parity │ … │ tag(8)
//! ```
//!
//! `desc` = profile generation (2 bits) │ 0 (2) │ codec side info of mix 0 (2) │
//! of mix 1 (2).  The generation counts the rack's link-profile switches mod 4;
//! the beacon names the profile of the current generation and of the next by
//! one-byte link-profile ids (air format 3, `docs/link/mode_profile_id.md` MP3).
//! Until format 3 these four bits were a 2-bit mode id and a 2-bit layout id.  In the BCH modes every mix's codeword covers the
//! descriptor as well as that mix's protected bits, so the side info is
//! as safe as the low band.  The PHY adapter adds its own sync word and
//! sequence outside this payload; the sequence arrives here as the block
//! **period**.
//!
//! **Protection** (`osrf_crypto::stream`, plan R16): everything but the
//! tag byte is XORed with an AES keystream indexed by the period, and the
//! tag is a one-byte keyed MAC:
//!
//! * in the BCH modes over the descriptor and every mix's protected bits
//!   (the low-band codes, or everything in `range`); the tag byte itself
//!   sits inside every mix's codeword, so the receiver corrects first and
//!   verifies second, and a hit the FEC fixes, in data or in the tag, does
//!   not fail it;
//! * in the detect-only modes over the descriptor and every mix's parity
//!   bits, so a data hit still costs only its group (the per-group parity
//!   catches it) while a block that is not ours fails the tag.
//!
//! A block that is not ours (interference that matched the sync word, a
//! stranger's transmitter, a forgery) has a 1-in-256 chance of passing
//! the tag, and after any failure the receiver **re-arms**: the next
//! passing block is still concealed and only the one after it plays.  So
//! reaching the decoder takes two passes in a row, 1 in 65 536, while a
//! genuine fade costs one extra concealed block (333 µs) on the way back.
//! What does not reach the decoder is concealed, which is silence
//! decaying, never a burst of noise.  A block whose descriptor names
//! another generation the receiver knows ([`Receiver::set_entries`], from the
//! beacon) is re-checked under *that* generation's plan and tag layout;
//! only if it authenticates there, [`MISMATCH_RUN`] blocks in a row, is it
//! reported as [`Outcome::PlanMismatch`] for the runtime to rebuild.
//! Garbage with a garbage descriptor is just a bad tag.
//!
//! The transmitter fills a block from every mix's encoder.  A receiver
//! (a pack) is interested in **one** mix: it checks or corrects only that
//! mix's parity, decodes only that mix's groups, and never touches the
//! others.  Losses are handled per group where the FEC allows (detection
//! parity is per group, so a hit group is concealed and its neighbours
//! play) and per block otherwise.  Diversity: [`Receiver::offer`] from any
//! branch keeps both copies of a period, and a take with two copies that
//! differ decodes both and plays the better one whole ([`check_pair`]).
//!
//! The `pcm` link mode ([`Fec::PcmUep`]) has a block of its own ([`pcm`]): 16-bit samples in
//! time order, two BCH codewords over their top bits (even and odd samples), and a codeword
//! that fails costs only its samples, filled from their neighbours ([`conceal_samples`]).
//!
//! Nothing here is async or PHY-specific.  A runtime pumps bytes between
//! [`Transmitter`] / [`Receiver`] and a [`osrf_phy_api::Phy`]; the tests
//! do the same with the simulator.

use osrf_codec::{Decoder, Encoder, Group, GroupBits, GROUP};
use osrf_fec::{flip_bit, get_bit, parity, set_bit, Bch};
use osrf_link_mode::profiles::{LinkProfile, ProfileId};
use osrf_link_mode::{layouts, Fec, LinkMode, Listen, Width, BLOCK_DESC_BITS, BLOCK_TAG_BITS, DETECT_PARITY_BITS};

pub use osrf_crypto::stream::{StreamKey, TagPrefix};
pub use osrf_link_mode::{DUAL_STEREO, OCT_MONO, QUAD_MONO, QUAD_STEREO, SINGLE_MONO, SINGLE_STEREO};

pub mod control;
pub mod follow;
pub mod frame;
pub mod gain;
pub mod input;
pub mod io;
pub mod one;
pub mod pcm;
pub mod playout;
pub mod plc;
pub mod rate;

pub use pcm::conceal_samples;

/// The "open" key: all zero, salt 0.  A link without pairing still gets
/// the tag as a garbage gate, just not as protection from a stranger who
/// reads this source.
pub fn open_key() -> StreamKey {
    StreamKey::new(&[0u8; osrf_crypto::KEY_LEN], 0)
}

/// Groups per block.
pub const GROUPS_PER_BLOCK: usize = osrf_link_mode::GROUPS_PER_BLOCK as usize;
/// Samples per channel per block.
pub const SAMPLES_PER_BLOCK: usize = GROUPS_PER_BLOCK * GROUP;
/// The EXPERIMENTAL ~2 Mb/s layouts (`[Stereo; 4]`, `[Mono; 8]`, branch `air-2m-quad`) are
/// built: the `air-2m` feature, and this crate's own tests.
const AIR_2M_ON: bool = cfg!(any(test, feature = "air-2m"));
/// The `pcm` link mode's block paths are built (the `pcm` feature, and this crate's own tests).
const PCM_ON: bool = cfg!(any(test, feature = "pcm"));
/// Plans of codecs with bands over 8 bits (`high_quality`, `docs/codec/hq_modes.md`) are made:
/// the `hq` feature (the 10-bit fixed-point codec built), and this crate's own tests.
const HQ_ON: bool = cfg!(any(test, feature = "hq"));
/// Most mixes a block can carry: 4, or 8 with the `air-2m` feature (`[Mono; 8]`).
pub const MAX_MIXES: usize = if AIR_2M_ON { 8 } else { 4 };
/// Largest block payload any mode/layout produces (bytes).  The Si4463
/// stream slot is 38; buffers are sized generously.  80 with the `air-2m` feature or the `pcm`
/// link mode's block built in (the PROVISIONAL ~2 Mb/s radio profile's block), else 64 as
/// before, so a board's buffers do not grow for a block none of its radios carries.
pub const MAX_BLOCK_BYTES: usize = if AIR_2M_ON || PCM_ON { 80 } else { 64 };
/// Decoder state copies a decoder's owner keeps for streamed blocks (`DecodeJob::slot`): one
/// for each block that may be streamed ahead of its check, and the one being checked.
pub const STATE_SLOTS: usize = 4;
/// Consecutive blocks that authenticate under another plan's descriptor
/// before the receiver believes the rack has changed mode.
pub const MISMATCH_RUN: u32 = 2;

/// One block of routed input audio. Both source channels survive a format change;
/// the transport folds them before passing a mono signal to a left-only codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MixBlock {
    pub left: [Group; GROUPS_PER_BLOCK],
    pub right: [Group; GROUPS_PER_BLOCK],
}

impl MixBlock {
    pub const SILENCE: MixBlock = MixBlock {
        left: [[0; GROUP]; GROUPS_PER_BLOCK],
        right: [[0; GROUP]; GROUPS_PER_BLOCK],
    };
}

/// Where one mix's bits live in the block.
#[derive(Clone, Copy, Debug)]
pub struct MixPlan {
    pub width: Width,
    pub bits_per_group: u32,
    /// Where each of this mix's groups starts.  Group-major (D49 S1, 2026-10-01): every mix's
    /// group 0, then every mix's group 1, ..., so a group is whole as soon as its bits have
    /// landed; within a group the protected bits, then the rest, then (detect-only modes) its
    /// two parity bits.  The FEC and the tag gather the protected bits a group at a time.
    pub group_start: [u32; GROUPS_PER_BLOCK],
    /// Bits per group the code and the tag cover, and the rest.
    pub prot_bits: u32,
    pub rest_bits: u32,
    /// This mix's step-size resync field (see `osrf_codec::Encoder::resync_field`): bit
    /// offset and width (0 = none).  Right after the descriptor, before group 0 (2026-10-11;
    /// it sat after the groups until then): the decoder applies it before the block's first
    /// group, and a pack decoding a block a group at a time (D49) has it with group 0.
    pub resync_start: u32,
    pub resync_bits: u32,
    /// This mix's own side-info field ([`osrf_link_mode::LinkMode::side_bits`]): a stereo mix
    /// past the two whose side info the descriptor holds (the ~2 Mb/s `[Stereo; 4]` layout's
    /// mixes 2 and 3).  Right before its resync field, so the two are one run in the codeword
    /// and the tag input ([`MixPlan::field_start`]).  Width 0 (and `side_start` =
    /// `resync_start`) on every other mix, so the 1 Mb/s plans are unchanged.
    pub side_start: u32,
    pub side_bits: u32,
    /// Bit offset of this mix's BCH parity (contiguous, after every group); in the
    /// detect-only modes the parity sits in the groups ([`MixPlan::detect_at`]) and this is
    /// unused.
    pub parity_start: u32,
    pub parity_bits: u32,
    /// `None` = per-group detection parity; `Some` = BCH over the block
    /// descriptor and the protected ranges of the four groups.
    pub code: Option<Bch>,
    /// Ranges within a group the code and the tag cover (offset, len):
    /// the lowest band of each channel, or the whole group in `range`.
    pub protected: [(u32, u32); 2],
}

/// Profile generations a block descriptor tells apart (2 bits, MP3).
pub const GENERATIONS: u8 = 4;

/// What one generation of the block descriptor means, as the beacon names it (MP3): a link
/// profile, by its one-byte id in the shared table.
#[derive(Clone, Copy, Debug)]
pub struct PlanEntry {
    /// 0..[`GENERATIONS`], the descriptor's top two bits.
    pub generation: u8,
    pub profile: &'static LinkProfile,
}

impl PlanEntry {
    /// The entry for a profile id, if this build has the profile.
    pub fn from_id(generation: u8, profile: ProfileId) -> Option<PlanEntry> {
        Some(PlanEntry { generation: generation % GENERATIONS, profile: osrf_link_mode::profiles::by_id(profile)? })
    }
    pub fn plan(&self) -> Result<BlockPlan, PlanError> {
        Ok(BlockPlan::new(self.profile.mode, self.profile.layout)?.with_generation(self.generation))
    }
    /// Same generation and profile.
    pub fn same(&self, other: &PlanEntry) -> bool {
        self.generation == other.generation && self.profile.id == other.profile.id
    }
}

/// Bit layout of a block for one mode and layout.
#[derive(Clone, Copy, Debug)]
pub struct BlockPlan {
    pub mode: &'static LinkMode,
    pub layout: &'static [Width],
    /// The profile generation the descriptor carries (0..[`GENERATIONS`], MP3).
    /// [`BlockPlan::new`] gives 0, a rack's boot generation.
    pub generation: u8,
    pub mixes: [MixPlan; MAX_MIXES],
    pub n_mixes: usize,
    pub total_bits: u32,
    /// Bit offset of the tag: the block's last field.
    pub tag_start: u32,
    /// The `pcm` mode's codewords ([`Fec::PcmUep`]); `None` in every other mode.
    pub pcm: Option<pcm::PcmPlan>,
    /// The block's one BCH codeword ([`one`]) in the one-codeword modes; `None` in the
    /// detect-only modes, `pcm` and the per-mix lab references.  Read it through
    /// [`BlockPlan::one`].
    one: Option<one::OnePlan>,
}

impl MixPlan {
    /// Bit offset of group `g`'s protected bits.
    pub const fn prot_at(&self, g: usize) -> u32 {
        self.group_start[g]
    }
    /// Bit offset of group `g`'s other bits.
    pub const fn rest_at(&self, g: usize) -> u32 {
        self.group_start[g] + self.prot_bits
    }
    /// Bit offset of group `g`'s two detection parity bits (detect-only modes).
    pub const fn detect_at(&self, g: usize) -> u32 {
        self.group_start[g] + self.bits_per_group
    }
    /// The mix's per-block fields as one run: its side-info field (if any), then its resync
    /// field.  What the codeword and the tag cover after the protected bits.
    pub const fn field_start(&self) -> u32 {
        self.side_start
    }
    pub const fn field_bits(&self) -> u32 {
        self.side_bits + self.resync_bits
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// More than [`MAX_MIXES`] mixes, an unknown layout, or a block longer than
    /// [`MAX_BLOCK_BYTES`] (a ~2 Mb/s layout in a build without the `air-2m` feature).
    Layout,
}

impl BlockPlan {
    pub fn new(mode: &'static LinkMode, layout: &'static [Width]) -> Result<BlockPlan, PlanError> {
        if layout.len() > MAX_MIXES || layout.is_empty() || layouts::id(layout).is_none() {
            return Err(PlanError::Layout);
        }
        let mut mixes = [MixPlan {
            width: Width::Mono,
            bits_per_group: 0,
            group_start: [0; GROUPS_PER_BLOCK],
            prot_bits: 0,
            rest_bits: 0,
            resync_start: 0,
            resync_bits: 0,
            side_start: 0,
            side_bits: 0,
            parity_start: 0,
            parity_bits: 0,
            code: None,
            protected: [(0, 0); 2],
        }; MAX_MIXES];
        if mode.fec == Fec::PcmUep {
            if !PCM_ON {
                return Err(PlanError::Layout);
            }
            // one stereo mix: descriptor, the groups whole in time order, the two codewords'
            // detection and BCH parity, the tag (`pcm`)
            let osrf_link_mode::Codec::Pcm(cfg) = mode.codec(Width::Stereo) else {
                return Err(PlanError::Layout);
            };
            if layout != &osrf_link_mode::SINGLE_STEREO[..] {
                return Err(PlanError::Layout);
            }
            let (pp, group_start, end) = pcm::PcmPlan::new(cfg, BLOCK_DESC_BITS).ok_or(PlanError::Layout)?;
            let bpg = cfg.bits_per_group();
            mixes[0] = MixPlan {
                width: Width::Stereo,
                bits_per_group: bpg,
                group_start,
                // the whole group, as one run (its protected bits are each code's top bits)
                prot_bits: bpg,
                rest_bits: 0,
                side_start: BLOCK_DESC_BITS,
                side_bits: 0,
                resync_start: BLOCK_DESC_BITS,
                resync_bits: 0,
                parity_start: group_start[GROUPS_PER_BLOCK - 1] + bpg,
                parity_bits: mode.parity_bits_per_block(Width::Stereo),
                code: None,
                protected: [(0, 0); 2],
            };
            debug_assert_eq!(end - mixes[0].parity_start, mixes[0].parity_bits);
            return Ok(BlockPlan {
                mode,
                layout,
                generation: 0,
                mixes,
                n_mixes: 1,
                total_bits: end + BLOCK_TAG_BITS,
                tag_start: end,
                pcm: Some(pp),
                one: None,
            });
        }
        // a codec band over 8 bits needs the 10-bit fixed-point build: a build without it (every
        // board) refuses the plan, and a pack mutes on the profile (MP6) instead of building a
        // codec that cannot code it
        if !HQ_ON && layout.iter().any(|&w| mode.codec(w).max_band_bits() > 8) {
            return Err(PlanError::Layout);
        }
        let one_cw = mode.one_codeword.is_some();
        // descriptor, tag, every mix's protected bits, every mix's other bits, parity
        for (i, &w) in layout.iter().enumerate() {
            let codec = mode.codec(w);
            mixes[i].width = w;
            mixes[i].bits_per_group = codec.bits_per_group();
            // `FillAll`: every codec bit in the codeword whatever the FEC names (`detect_all.md`)
            let all = matches!(mode.one_codeword, Some(osrf_link_mode::OneCodeword::FillAll)) && !matches!(mode.fec, Fec::DetectOnly | Fec::PcmUep);
            mixes[i].protected = match mode.fec {
                _ if all => [(0, codec.bits_per_group()), (0, 0)],
                Fec::DetectOnly | Fec::Block45LowBand => codec.protected_ranges(),
                Fec::LowBands2 | Fec::LowBands2Strong => codec.low_bands2_ranges(),
                Fec::Block45All | Fec::Block1All | Fec::PcmUep => [(0, codec.bits_per_group()), (0, 0)],
            };
            let [(o0, l0), (o1, l1)] = mixes[i].protected;
            debug_assert!(l1 == 0 || o0 + l0 <= o1, "protected ranges in order");
            debug_assert!(o0 + l0 <= codec.bits_per_group() && (l1 == 0 || o1 + l1 <= codec.bits_per_group()));
            mixes[i].prot_bits = l0 + l1;
            mixes[i].rest_bits = codec.bits_per_group() - mixes[i].prot_bits;
            mixes[i].resync_bits = codec.resync_bits();
            mixes[i].side_bits = LinkMode::side_bits(i, w);
            // the mix's resync field is in its codeword too (2026-10-11): it moves the decoder's
            // steps in every block, so a hit on it must be corrected or caught, not decoded; so
            // is its own side-info field (the ~2 Mb/s layouts' mixes 2 and 3), as the
            // descriptor's side info is in every codeword
            let data_bits = BLOCK_DESC_BITS + BLOCK_TAG_BITS + mixes[i].prot_bits * GROUPS_PER_BLOCK as u32 + mixes[i].field_bits();
            if one_cw {
                // the block's one codeword ([`one`]) instead of the mix's own
                continue;
            }
            mixes[i].code = mode.code(w, data_bits as u16);
            mixes[i].parity_bits = mode.parity_bits_per_block(w);
            if let Some(c) = mixes[i].code {
                debug_assert_eq!(c.parity_bits() as u32, mixes[i].parity_bits);
            }
        }
        // descriptor, the resync fields (each after its mix's side-info field, if it has
        // one), then group by group every mix's bits (and detection parity), the BCH parity,
        // and the tag last (it is computed last)
        let mut bit = BLOCK_DESC_BITS;
        for i in 0..layout.len() {
            mixes[i].side_start = bit;
            bit += mixes[i].side_bits;
            mixes[i].resync_start = bit;
            bit += mixes[i].resync_bits;
        }
        for g in 0..GROUPS_PER_BLOCK {
            for i in 0..layout.len() {
                mixes[i].group_start[g] = bit;
                bit += mixes[i].bits_per_group;
                if mixes[i].code.is_none() && !one_cw {
                    bit += DETECT_PARITY_BITS;
                }
            }
        }
        for i in 0..layout.len() {
            mixes[i].parity_start = bit;
            if mixes[i].code.is_some() {
                bit += mixes[i].parity_bits;
            }
        }
        let one = if one_cw {
            // the codeword's detection and BCH parity where the mixes' parity would be
            let o = one::OnePlan::new(mode, layout, bit).ok_or(PlanError::Layout)?;
            bit += o.parity_bits();
            Some(o)
        } else {
            None
        };
        let tag_start = bit;
        bit += BLOCK_TAG_BITS;
        if (bit as usize).div_ceil(8) > MAX_BLOCK_BYTES {
            return Err(PlanError::Layout);
        }
        Ok(BlockPlan {
            mode,
            layout,
            generation: 0,
            mixes,
            n_mixes: layout.len(),
            total_bits: bit,
            tag_start,
            pcm: None,
            one,
        })
    }
    /// This plan as generation `generation` (taken mod [`GENERATIONS`]).
    pub fn with_generation(mut self, generation: u8) -> BlockPlan {
        self.generation = generation % GENERATIONS;
        self
    }
    /// The link profile this plan is, if the shared table has it.
    pub fn profile(&self) -> Option<&'static LinkProfile> {
        osrf_link_mode::profiles::find(self.mode, self.layout)
    }
    /// The plan's entry (generation and profile), if the shared table has its profile.
    pub fn plan_entry(&self) -> Option<PlanEntry> {
        Some(PlanEntry { generation: self.generation, profile: self.profile()? })
    }
    pub fn bytes(&self) -> usize {
        (self.total_bits as usize).div_ceil(8)
    }
    /// The descriptor byte's constant part: the profile generation in the top two bits, then
    /// two zero bits (air format 3).  Which profile a generation is the beacon says; the tag
    /// covers the descriptor.
    pub fn desc_base(&self) -> u8 {
        self.generation << 6
    }
    /// Data bits of a mix's BCH codeword: descriptor, tag, the protected bits and the resync
    /// field (after the mix's side-info field, if it has one).
    fn protected_bits(&self, mix: usize) -> u32 {
        BLOCK_DESC_BITS + BLOCK_TAG_BITS + self.mixes[mix].prot_bits * GROUPS_PER_BLOCK as u32 + self.mixes[mix].field_bits()
    }
    #[inline(always)]
    fn detect_only(&self) -> bool {
        // through the accessors: in a build without `pcm` (every board) that one is constant
        !self.is_pcm() && self.one().is_none() && self.mixes[0].code.is_none()
    }
    /// The block's one codeword, in a one-codeword plan ([`one`]).
    #[inline(always)]
    pub fn one(&self) -> Option<&one::OnePlan> {
        self.one.as_ref()
    }
    /// Whether this is a `pcm` plan.  Always false in a build without the `pcm` feature (the
    /// boards today: none of their radios carries the 79-byte block, and the PCM paths, ~10 KB
    /// of code, overflowed the Teensy pack's debug image's ITCM), so those paths are not linked
    /// there; such a build refuses a PCM plan ([`PlanError::Layout`]) and a pack reports the
    /// profile unsupported (MP6).
    #[inline(always)]
    pub fn is_pcm(&self) -> bool {
        PCM_ON && self.pcm.is_some()
    }
    /// Bits of tag input: the descriptor plus every mix's protected bits
    /// (BCH modes) or parity bits (detect-only modes), and every mix's resync field.
    fn tag_input_bits(&self) -> u32 {
        let mut n = BLOCK_DESC_BITS;
        for i in 0..self.n_mixes {
            n += if self.detect_only() {
                self.mixes[i].parity_bits
            } else {
                self.mixes[i].prot_bits * GROUPS_PER_BLOCK as u32
            };
            n += self.mixes[i].field_bits();
        }
        n
    }
}

// ---- bit helpers ---------------------------------------------------------
//
// Bits are MSB-first within bytes (osrf_fec's convention).  Everything
// moves runs of bits through 32-bit windows: the bit-at-a-time loops these
// replaced cost ~150 µs per block on the RP2350 (2026-09-14), more than
// the codec.

/// Up to 32 bits starting at bit `off`, MSB-first, right-aligned.
#[inline]
fn peek_bits(buf: &[u8], off: u32, n: u32) -> u32 {
    debug_assert!(n <= 32);
    if n == 0 {
        return 0;
    }
    let byte = (off >> 3) as usize;
    let shift = off & 7;
    // A 40-bit window covers any 32-bit run at any alignment.
    let mut w = 0u64;
    for k in 0..5 {
        w = (w << 8) | buf.get(byte + k).copied().unwrap_or(0) as u64;
    }
    ((w << shift) >> (40 - n)) as u32 & (u32::MAX >> (32 - n))
}

/// Write the low `n` bits of `v` (MSB-first) at bit `off`.
#[inline]
fn poke_bits(buf: &mut [u8], off: u32, v: u32, n: u32) {
    debug_assert!(n <= 32);
    if n == 0 {
        return;
    }
    let byte = (off >> 3) as usize;
    let shift = off & 7;
    let mask = (u32::MAX >> (32 - n)) as u64;
    // Place the run in a 40-bit window: bits [40-shift-n, 40-shift).
    let pos = 40 - shift - n;
    let m = mask << pos;
    let val = ((v as u64) & mask) << pos;
    for k in 0..5 {
        let sh = 32 - 8 * k as u32;
        let mb = ((m >> sh) & 0xFF) as u8;
        if mb == 0 {
            continue;
        }
        let vb = ((val >> sh) & 0xFF) as u8;
        let b = &mut buf[byte + k];
        *b = (*b & !mb) | vb;
    }
}

/// Copy `len` bits from `src` at `soff` to `dst` at `doff`.  Source bits past the end of
/// `src` read as 0 (as [`peek_bits`]); only the destination bits `[doff, doff + len)` are
/// written.  A destination byte at a time from a 16-bit source window slid a byte a step
/// (the source shift is the same for every byte of a run), the partial first and last bytes
/// masked.  Replaced the 32-bit peek / poke pairs on 2026-10-25 (same bits:
/// `tests::copy_bits_matches_the_peek_poke_loop`); the block gathers were ~half of a clean
/// block check on the emulated M7.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
fn copy_bits(dst: &mut [u8], doff: u32, src: &[u8], soff: u32, len: u32) {
    if len == 0 {
        return;
    }
    let at = |i: usize| src.get(i).copied().unwrap_or(0);
    let (mut d, mut s, mut left) = (doff, soff, len);
    // the partial first destination byte: its bits [dbit, dbit + n), from the 8 source bits
    // at s (a 16-bit window)
    let dbit = d & 7;
    if dbit != 0 {
        let n = (8 - dbit).min(left);
        let shift = 8 - dbit - n;
        let mask = (((1u16 << n) - 1) as u8) << shift;
        let sb = (s >> 3) as usize;
        let w = ((at(sb) as u16) << 8) | at(sb + 1) as u16;
        let v = ((w >> (8 - (s & 7))) as u8 >> (8 - n)) << shift;
        let b = &mut dst[(d >> 3) as usize];
        *b = (*b & !mask) | v;
        d += n;
        s += n;
        left -= n;
    }
    // whole destination bytes: the window holds the source byte before the next 8 bits
    let sh = s & 7;
    let mut sb = (s >> 3) as usize;
    let mut db = (d >> 3) as usize;
    let mut w = at(sb) as u16;
    if sh == 0 {
        while left >= 8 {
            dst[db] = w as u8;
            sb += 1;
            w = at(sb) as u16;
            db += 1;
            left -= 8;
        }
    } else {
        while left >= 8 {
            sb += 1;
            w = (w << 8) | at(sb) as u16;
            dst[db] = (w >> (8 - sh)) as u8;
            db += 1;
            left -= 8;
        }
    }
    // the partial last byte: its top `left` bits
    if left > 0 {
        let v = if sh == 0 { w as u8 } else { (((w << 8) | at(sb + 1) as u16) >> (8 - sh)) as u8 };
        let mask = 0xFFu8 << (8 - left);
        let b = &mut dst[db];
        *b = (*b & !mask) | (v & mask);
    }
}

/// Appends bit runs to a buffer from its bit 0 on, a whole byte written as it fills (no
/// read-modify-write, no destination alignment): the gathers that build a codeword or the tag
/// input front to back ([`gather`], [`gather_tag_input`], `one::gather`).  Same bytes as
/// [`copy_bits`] to the running offset (`tests::gathers_match_copy_bits`); ~half its cost on
/// the emulated M7.
struct BitSink<'a> {
    out: &'a mut [u8],
    /// Bits appended and not yet written, in the low `nacc` bits.
    acc: u32,
    nacc: u32,
    byte: usize,
}

impl<'a> BitSink<'a> {
    #[inline]
    fn new(out: &'a mut [u8]) -> BitSink<'a> {
        BitSink { out, acc: 0, nacc: 0, byte: 0 }
    }
    /// Append the `len` bits of `src` at `off` (bits past the end of `src` read as 0).
    #[inline]
    fn push(&mut self, src: &[u8], mut off: u32, mut len: u32) {
        while len > 0 {
            // up to 24 bits a step from a 32-bit window: the accumulator holds < 8 + 24
            let n = len.min(24);
            let b = (off >> 3) as usize;
            let w = match src.get(b..b + 4) {
                Some(x) => u32::from_be_bytes([x[0], x[1], x[2], x[3]]),
                None => {
                    let at = |i: usize| src.get(i).copied().unwrap_or(0) as u32;
                    (at(b) << 24) | (at(b + 1) << 16) | (at(b + 2) << 8) | at(b + 3)
                }
            };
            let v = (w << (off & 7)) >> (32 - n);
            self.acc = (self.acc << n) | v;
            self.nacc += n;
            while self.nacc >= 8 {
                self.nacc -= 8;
                self.out[self.byte] = (self.acc >> self.nacc) as u8;
                self.byte += 1;
            }
            off += n;
            len -= n;
        }
    }
    /// Write the partial last byte (its other bits as they were) and return the bit length.
    #[inline]
    fn finish(self) -> u32 {
        if self.nacc > 0 {
            let mask = 0xFFu8 << (8 - self.nacc);
            let v = ((self.acc << (8 - self.nacc)) as u8) & mask;
            let b = &mut self.out[self.byte];
            *b = (*b & !mask) | v;
        }
        self.byte as u32 * 8 + self.nacc
    }
}

#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")] // runs from RAM: the XIP cache cost this path ~2× live (2026-09-14)
fn write_bits(buf: &mut [u8], offset: u32, v: u128, len: u32) {
    let mut done = 0;
    while done < len {
        let n = (len - done).min(32);
        let chunk = (v >> (len - done - n)) as u32;
        poke_bits(buf, offset + done, chunk, n);
        done += n;
    }
}
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")] // runs from RAM: the XIP cache cost this path ~2× live (2026-09-14)
fn read_bits(buf: &[u8], offset: u32, len: u32) -> u128 {
    let mut v = 0u128;
    let mut done = 0;
    while done < len {
        let n = (len - done).min(32);
        v = (v << n) | peek_bits(buf, offset + done, n) as u128;
        done += n;
    }
    v
}

/// Bits `[from, from + n)` of a group value of `len` bits (position 0 is
/// the most significant).  64-bit: no codec here has more than 64 bits a
/// group, and a u128 shift is a dozen instructions on a Cortex-M.
#[inline(always)]
fn slice_bits(v: u64, len: u32, from: u32, n: u32) -> u64 {
    if n == 0 {
        0
    } else {
        (v >> (len - from - n)) & (u64::MAX >> (64 - n))
    }
}
/// `v << n` that gives 0 for `n` = 64: a group whose bits are all protected (`max_quality`'s
/// 64-bit groups under [`osrf_link_mode::OneCodeword::FillAll`]) shifts an empty part by 64.
#[inline(always)]
fn shl(v: u64, n: u32) -> u64 {
    if n >= 64 {
        0
    } else {
        v << n
    }
}
/// A group's bits as (protected, rest): the protected ranges concatenated
/// in order, and everything else in order.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
fn split_group(v: u64, len: u32, prot: [(u32, u32); 2]) -> (u64, u64) {
    debug_assert!(len <= 64);
    let [(o0, l0), (o1, l1)] = prot;
    let p = (slice_bits(v, len, o0, l0) << l1) | slice_bits(v, len, o1, l1);
    let mut r = slice_bits(v, len, 0, o0);
    if l1 == 0 {
        let tail = len - (o0 + l0);
        r = shl(r, tail) | slice_bits(v, len, o0 + l0, tail);
    } else {
        let mid = o1 - (o0 + l0);
        let tail = len - (o1 + l1);
        r = shl(r, mid) | slice_bits(v, len, o0 + l0, mid);
        r = shl(r, tail) | slice_bits(v, len, o1 + l1, tail);
    }
    (p, r)
}
/// Inverse of [`split_group`].
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
fn join_group(p: u64, r: u64, len: u32, prot: [(u32, u32); 2]) -> u64 {
    debug_assert!(len <= 64);
    let [(o0, l0), (o1, l1)] = prot;
    let rlen = len - l0 - l1;
    let mut v = slice_bits(r, rlen, 0, o0);
    v = shl(v, l0) | slice_bits(p, l0 + l1, 0, l0);
    if l1 == 0 {
        let tail = len - (o0 + l0);
        v = shl(v, tail) | slice_bits(r, rlen, o0, tail);
    } else {
        let mid = o1 - (o0 + l0);
        let tail = len - (o1 + l1);
        v = shl(v, mid) | slice_bits(r, rlen, o0, mid);
        v = shl(v, l1) | slice_bits(p, l0 + l1, l0, l1);
        v = shl(v, tail) | slice_bits(r, rlen, o0 + mid, tail);
    }
    v
}
/// `n` ≤ 64 bits at `off` as a u64 (one or two 32-bit windows).
#[inline(always)]
fn read_bits64(buf: &[u8], off: u32, n: u32) -> u64 {
    if n <= 32 {
        peek_bits(buf, off, n) as u64
    } else {
        ((peek_bits(buf, off, 32) as u64) << (n - 32)) | peek_bits(buf, off + 32, n - 32) as u64
    }
}

/// Gather a mix's protected bits (all four groups) and its resync field into `scratch`,
/// followed by its parity, as one contiguous BCH codeword.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")] // runs from RAM: the XIP cache cost this path ~2× live (2026-09-14)
fn gather(plan: &BlockPlan, mix: usize, block: &[u8], scratch: &mut [u8]) {
    let m = &plan.mixes[mix];
    let mut s = BitSink::new(scratch);
    s.push(block, 0, BLOCK_DESC_BITS);
    s.push(block, plan.tag_start, BLOCK_TAG_BITS);
    for g in 0..GROUPS_PER_BLOCK {
        s.push(block, m.prot_at(g), m.prot_bits);
    }
    s.push(block, m.field_start(), m.field_bits());
    s.push(block, m.parity_start, m.parity_bits);
    s.finish();
}
/// Inverse of [`gather`] for the data bits only (after a correction).
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")] // runs from RAM: the XIP cache cost this path ~2× live (2026-09-14)
fn scatter(plan: &BlockPlan, mix: usize, scratch: &[u8], block: &mut [u8]) {
    let m = &plan.mixes[mix];
    copy_bits(block, 0, scratch, 0, BLOCK_DESC_BITS);
    copy_bits(block, plan.tag_start, scratch, BLOCK_DESC_BITS, BLOCK_TAG_BITS);
    let mut o = BLOCK_DESC_BITS + BLOCK_TAG_BITS;
    for g in 0..GROUPS_PER_BLOCK {
        copy_bits(block, m.prot_at(g), scratch, o, m.prot_bits);
        o += m.prot_bits;
    }
    copy_bits(block, m.field_start(), scratch, o, m.field_bits());
}

/// The tag's input: the descriptor byte, then every mix's protected bits
/// of every group (detect-only modes: its parity bits) and its resync field.  Returns the
/// byte length.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")] // runs from RAM: the XIP cache cost this path ~2× live (2026-09-14)
fn gather_tag_input(plan: &BlockPlan, block: &[u8], scratch: &mut [u8]) -> usize {
    if plan.is_pcm() {
        return pcm::tag_input(plan, block, scratch);
    }
    let mut s = BitSink::new(scratch);
    s.push(block, 0, BLOCK_DESC_BITS);
    for mix in 0..plan.n_mixes {
        let m = &plan.mixes[mix];
        for g in 0..GROUPS_PER_BLOCK {
            if plan.detect_only() {
                s.push(block, m.detect_at(g), DETECT_PARITY_BITS);
            } else {
                s.push(block, m.prot_at(g), m.prot_bits);
            }
        }
        s.push(block, m.field_start(), m.field_bits());
    }
    (s.finish() as usize).div_ceil(8)
}
/// Tag input buffer: 48 bytes, or with the ~2 Mb/s layouts the largest block (the tag input is
/// part of the block; `range` on `[Stereo; 4]`, which has no profile, needs more than 48).
const TAG_SCRATCH: usize = if AIR_2M_ON { MAX_BLOCK_BYTES } else { 48 };

/// Detection parity for one group: two bits, over the even and the odd
/// bit positions of the group.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")] // runs from RAM: the XIP cache cost this path ~2× live (2026-09-14)
fn group_parity(v: u128, len: u32) -> (bool, bool) {
    // Position i of the group is bit (len - 1 - i) of `v`: with an even
    // `len` the even positions sit on the odd bits, and the other way round.
    const ODD: u128 = 0xAAAA_AAAA_AAAA_AAAA_AAAA_AAAA_AAAA_AAAA;
    const EVEN: u128 = !ODD;
    let (me, mo) = if len & 1 == 0 { (ODD, EVEN) } else { (EVEN, ODD) };
    ((v & me).count_ones() & 1 == 1, (v & mo).count_ones() & 1 == 1)
}

// ---- bench probes -------------------------------------------------------------

/// Cycle counts of the receiver's decode stages, accumulated for a bench
/// to print (keystream, FEC, tag, unpack, blocks): reads the Cortex-M DWT
/// cycle counter, which the profile enables.
/// Cycle counts of the transmitter's `pack_block` stages (data bits + parity, tag,
/// BCH, keystream, blocks), for a bench to print.
/// Bench: keystreams made where a block was unmasked (not prefetched).
pub static KS_ON_DEMAND: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static ENCODE_PROBE: [core::sync::atomic::AtomicU32; 5] = [
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
];
pub static DECODE_PROBE: [core::sync::atomic::AtomicU32; 6] = [
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
];

#[inline(always)]
fn cyc() -> u32 {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::ptr::read_volatile(0xE000_1004 as *const u32)
    }
    #[cfg(not(target_arch = "arm"))]
    {
        0
    }
}

/// Bench: the receiver's paired checks (two radios' copies of a period that differ,
/// [`check_pair_tie`] in `take_finish`): cycles summed, checks, and the most one took, for a
/// profile to print and reset.
pub static PAIR_PROBE: [core::sync::atomic::AtomicU32; 3] = [
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
];

fn probe_add(i: usize, cycles: u32) {
    DECODE_PROBE[i].fetch_add(cycles, core::sync::atomic::Ordering::Relaxed);
}

// ---- a decode deferred to another core --------------------------------------

/// What a receiver asked its decoder to do for one period, recorded
/// instead of done: give it to [`Receiver::take`] or [`Receiver::skip`]
/// as the decoder, then [`DecodeJob::replay`] it on the real decoder
/// (on another core, a period later).  Records the side info, the resync
/// field, each group's bits or a concealment, and the listen mode to apply after.
#[derive(Clone, Copy)]
pub struct DecodeJob {
    pub side_info: Option<u8>,
    /// The block's resync field as (period, field) ([`Decoder::apply_resync`]), applied with
    /// the side info before group 0.  Until 2026-10-11 the job did not record it, so a pack
    /// decoding through jobs never applied the field.
    pub resync: Option<(u32, u32)>,
    pub groups: [Option<GroupBits>; GROUPS_PER_BLOCK],
    next: usize,
    pub listen: Listen,
    /// The groups `first..end` are this job's (D49: a block decoded a group at a time); the
    /// side info only goes with group 0.
    pub first: u8,
    pub end: u8,
    /// Copy the decoder's state before this job (a streamed block's first groups), or put
    /// the copy back first (its groups changed when the whole block was checked: decode it
    /// again from the block's start, for the state).  The decoder's owner does both.
    pub snapshot: bool,
    pub restore: bool,
    /// Which of the decoder owner's state copies `snapshot` and `restore` use: the block's
    /// period % `STATE_SLOTS`.  A block streams while the ones before it are still unchecked,
    /// so each of their starting states is kept (D49).
    pub slot: u8,
    /// Samples to fill after the groups ([`Decoder::erase_samples`], the `pcm` mode).
    pub erased: u16,
}

impl DecodeJob {
    pub const fn new(listen: Listen) -> Self {
        DecodeJob {
            side_info: None,
            resync: None,
            groups: [None; GROUPS_PER_BLOCK],
            next: 0,
            listen,
            first: 0,
            end: GROUPS_PER_BLOCK as u8,
            snapshot: false,
            restore: false,
            slot: 0,
            erased: 0,
        }
    }
    /// The same recorded calls (side info and groups) as `other` for groups `0..end`.
    pub fn same_as(&self, other: &DecodeJob, end: usize) -> bool {
        self.side_info == other.side_info
            && self.resync == other.resync
            && self.erased == other.erased
            && (0..end).all(|g| match (self.groups[g], other.groups[g]) {
                (Some(a), Some(b)) => a.bits == b.bits && a.len == b.len,
                (None, None) => true,
                _ => false,
            })
    }
    /// Run the recorded calls on `decoder` into `out` and apply the listen
    /// mode.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn replay(&self, decoder: &mut dyn Decoder, out: &mut MixBlock) {
        if self.first == 0 {
            if let Some(info) = self.side_info {
                decoder.apply_side_info(info);
            }
            if let Some((period, field)) = self.resync {
                decoder.apply_resync(period, field);
            }
        }
        for g in self.first as usize..(self.end as usize).min(GROUPS_PER_BLOCK) {
            match self.groups[g] {
                Some(bits) => decoder.decode(bits, &mut out.left[g], &mut out.right[g]),
                None => decoder.conceal(&mut out.left[g], &mut out.right[g]),
            }
        }
        if PCM_ON && self.erased != 0 {
            decoder.erase_samples(self.erased);
            conceal_samples(out, self.erased);
        }
        apply_listen(self.listen, out);
    }
}

impl Decoder for DecodeJob {
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        if self.next < GROUPS_PER_BLOCK {
            self.groups[self.next] = Some(bits);
            self.next += 1;
        }
        *left = [0; GROUP];
        *right = [0; GROUP];
    }
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        if self.next < GROUPS_PER_BLOCK {
            self.groups[self.next] = None;
            self.next += 1;
        }
        *left = [0; GROUP];
        *right = [0; GROUP];
    }
    fn reset(&mut self) {}
    fn apply_side_info(&mut self, info: u8) {
        self.side_info = Some(info);
    }
    fn apply_resync(&mut self, period: u32, field: u32) {
        self.resync = Some((period, field));
    }
    fn erase_samples(&mut self, mask: u16) {
        self.erased = mask;
    }
}

/// The listen mode's channel mapping on a decoded block.
fn apply_listen(listen: Listen, out: &mut MixBlock) {
    match listen {
        Listen::Stereo | Listen::Mono => {}
        Listen::Left => out.right = out.left,
        Listen::Right => out.left = out.right,
        Listen::Sum => {
            for g in 0..GROUPS_PER_BLOCK {
                for i in 0..GROUP {
                    let s = ((out.left[g][i] as i64 + out.right[g][i] as i64) / 2) as i32;
                    out.left[g][i] = s;
                    out.right[g][i] = s;
                }
            }
        }
    }
}

// ---- transmitter ---------------------------------------------------------

/// One period's codec output for every mix: what [`encode_groups`]
/// produces and [`Transmitter::pack_block`] consumes.  The two halves of
/// [`Transmitter::encode_block`] can run on different cores.
#[derive(Clone, Copy)]
pub struct EncodedBlock {
    pub groups: [[GroupBits; GROUPS_PER_BLOCK]; MAX_MIXES],
    /// Each encoder's side info as this block starts (descriptor bits).
    pub side: [u8; MAX_MIXES],
    /// Each encoder's resync field for this block, taken before its groups.
    pub resync: [u32; MAX_MIXES],
}

impl EncodedBlock {
    pub const EMPTY: EncodedBlock = EncodedBlock {
        groups: [[GroupBits { bits: 0, len: 0 }; GROUPS_PER_BLOCK]; MAX_MIXES],
        side: [0; MAX_MIXES],
        resync: [0; MAX_MIXES],
    };
}

/// Encode routed inputs without losing the right input when a mix becomes mono.
/// The route keeps both source identities: mono averages them with headroom,
/// stereo sends them independently. Duplicate mono inputs retain their level.
#[inline(always)]
pub fn encode_input_group(encoder: &mut dyn Encoder, left: &Group, right: &Group) -> GroupBits {
    if encoder.channels() == 1 {
        let mono = core::array::from_fn(|i| ((left[i] as i64 + right[i] as i64) / 2) as i32);
        encoder.encode(&mono, &mono)
    } else {
        encoder.encode(left, right)
    }
}

#[cfg(test)]
mod mono_input_tests {
    use super::*;
    struct Probe {
        channels: u8,
        seen: [(Group, Group); GROUPS_PER_BLOCK],
        count: usize,
    }
    impl Encoder for Probe {
        fn bits_per_group(&self) -> u32 { 0 }
        fn algorithmic_delay(&self) -> u32 { 0 }
        fn reset(&mut self) { self.count = 0; }
        fn channels(&self) -> u8 { self.channels }
        fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
            self.seen[self.count] = (*left, *right);
            self.count += 1;
            GroupBits::EMPTY
        }
    }
    #[test]
    fn stereo_pair_becomes_a_safe_mono_sum_and_splits_back_without_changing_sources() {
        let mut input = MixBlock::SILENCE;
        for g in 0..GROUPS_PER_BLOCK {
            input.left[g] = [i32::MAX, i32::MIN, 0, 6000];
            input.right[g] = [i32::MAX, i32::MIN, 8000, -2000];
        }
        let original = input;
        let sum = [i32::MAX, i32::MIN, 4000, 2000];
        let mut encoder = Probe { channels: 2, seen: [([0; GROUP], [0; GROUP]); GROUPS_PER_BLOCK], count: 0 };
        for channels in [2, 1, 2] {
            encoder.channels = channels;
            encoder.reset();
            encode_groups(&mut [&mut encoder], &[input], 1, 0);
            assert_eq!(encoder.count, GROUPS_PER_BLOCK);
            for g in 0..GROUPS_PER_BLOCK {
                assert_eq!(encoder.seen[g], if channels == 1 { (sum, sum) } else { (input.left[g], input.right[g]) });
            }
            assert_eq!(input, original); // routing identities and unsummed source data survive
        }
        // Group-at-a-time uses the same helper; a single channel routed to both
        // sides is not attenuated or doubled, including at either i32 extreme.
        encoder.channels = 1;
        encoder.reset();
        encode_input_group(&mut encoder, &input.left[0], &input.left[0]);
        assert_eq!(encoder.seen[0], (input.left[0], input.left[0]));
    }
    #[test]
    fn standard_mono_encoder_receives_the_sum_bit_exactly() {
        let osrf_link_mode::Codec::Subband(cfg) = osrf_link_mode::STANDARD.mono else { panic!() };
        let mut actual = osrf_codec::fx::SubbandAdpcmFx::new(*cfg);
        let mut reference = osrf_codec::fx::SubbandAdpcmFx::new(*cfg);
        assert_eq!(actual.channels(), 1);
        for group in 0..64 {
            let left = core::array::from_fn(|i| ((group * GROUP + i) as i32 % 23 - 11) * 20_000);
            let right = core::array::from_fn(|i| ((group * GROUP + i) as i32 % 37 - 18) * 40_000);
            let mono = core::array::from_fn(|i| ((left[i] as i64 + right[i] as i64) / 2) as i32);
            let got = encode_input_group(&mut actual, &left, &right);
            let expected = reference.encode(&mono, &mono);
            assert_eq!((got.bits, got.len), (expected.bits, expected.len));
        }
    }
}

/// Run every mix's encoder over its block of audio, using the same mono
/// input summing as the runtime's group-at-a-time encoder path.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
pub fn encode_groups(encoders: &mut [&mut dyn Encoder], audio: &[MixBlock], n_mixes: usize, period: u32) -> EncodedBlock {
    let mut enc = EncodedBlock::EMPTY;
    for mix in 0..n_mixes {
        let e = &mut *encoders[mix];
        enc.resync[mix] = e.resync_field(period);
        // the side info as the block starts: the receiver applies it before the block's first
        // group.  Taken after the groups it was the domain the encoder had switched to inside
        // the block, and a decoder in step switched early and decoded the groups before the
        // switch in the wrong domain (up to -3 dB of the peak, ~-20 dB for a few ms after,
        // at every adaptive-stereo switch: side_info_keeps_a_tracking_decoder_bit_exact)
        enc.side[mix] = e.side_info();
        for g in 0..GROUPS_PER_BLOCK {
            enc.groups[mix][g] = encode_input_group(e, &audio[mix].left[g], &audio[mix].right[g]);
        }
    }
    enc
}

/// Fills blocks from every mix's encoder.
pub struct Transmitter {
    plan: BlockPlan,
    key: StreamKey,
    /// Blocks produced since reset (the PHY carries its own sequence; this
    /// is for stats and the runtime's period bookkeeping).
    pub blocks: u32,
}

impl Transmitter {
    pub fn new(plan: BlockPlan, key: StreamKey) -> Self {
        Transmitter {
            plan,
            key,
            blocks: 0,
        }
    }
    pub fn plan(&self) -> &BlockPlan {
        &self.plan
    }
    /// Encode one block for `period` (the PHY's block sequence, which the
    /// receiver also sees).  `encoders[i]` and `audio[i]` belong to mix
    /// `i` of the layout.  Returns the payload length in bytes.
    pub fn encode_block(
        &mut self,
        period: u32,
        encoders: &mut [&mut dyn Encoder],
        audio: &[MixBlock],
        out: &mut [u8],
    ) -> usize {
        let enc = encode_groups(encoders, audio, self.plan.n_mixes, period);
        self.pack_block(period, &enc, out)
    }

    /// The second half of [`Self::encode_block`]: the block from the
    /// codecs' output.  Descriptor, then the groups' bits, then the
    /// parity, tag, BCH parity and keystream.  Runs on the core that owns
    /// the key and the frame; the codecs can run elsewhere.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")] // runs from RAM: the XIP cache cost this path ~2× live (2026-09-14)
    pub fn pack_block(&mut self, period: u32, enc: &EncodedBlock, out: &mut [u8]) -> usize {
        let mut w = self.begin_block(period, &enc.side, &enc.resync);
        for g in 0..GROUPS_PER_BLOCK {
            let groups: [GroupBits; MAX_MIXES] = core::array::from_fn(|mix| enc.groups[mix][g]);
            self.put_group(&mut w, g, &groups);
        }
        let n = self.finish_block(&mut w);
        out[..n].copy_from_slice(&w.air[..n]);
        n
    }
    /// Start writing `period`'s block a group at a time (D49 S3: the rack sends each group as
    /// soon as it is encoded): the descriptor (`side`, each encoder's side info as the block
    /// starts) and the resync fields now, the block's keystream computed once.
    /// [`Self::put_group`] then adds the groups in order and says how many bytes of
    /// [`BlockWriter::air`] are final; [`Self::finish_block`] adds the BCH parity and the tag.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn begin_block(&self, period: u32, side: &[u8; MAX_MIXES], resync: &[u32; MAX_MIXES]) -> BlockWriter {
        let n = self.plan.bytes();
        let c0 = cyc();
        let mut w = BlockWriter { period, plain: [0; MAX_BLOCK_BYTES], ks: [0; MAX_BLOCK_BYTES], air: [0; MAX_BLOCK_BYTES], ready: 0, next_group: 0 };
        self.key.xor_keystream(period, &mut w.ks[..n]);
        ENCODE_PROBE[3].fetch_add(cyc().wrapping_sub(c0), core::sync::atomic::Ordering::Relaxed);
        let mut desc = self.plan.desc_base();
        for mix in 0..self.plan.n_mixes.min(2) {
            desc |= (side[mix] & 3) << (2 - 2 * mix as u8);
        }
        w.plain[0] = desc;
        for mix in 0..self.plan.n_mixes {
            let m = self.plan.mixes[mix];
            if m.side_bits > 0 {
                poke_bits(&mut w.plain, m.side_start, side[mix] as u32, m.side_bits);
            }
            if m.resync_bits > 0 {
                poke_bits(&mut w.plain, m.resync_start, resync[mix], m.resync_bits);
            }
        }
        w
    }
    /// Group `g` of every mix (`groups[mix]`), the next group in order, into `w`.  Returns how
    /// many bytes of `w.air` are now final: every bit before the next group's (or after the
    /// last, the BCH parity's) start, with its keystream.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn put_group(&self, w: &mut BlockWriter, g: usize, groups: &[GroupBits; MAX_MIXES]) -> usize {
        debug_assert_eq!(g, w.next_group, "groups in order");
        let c0 = cyc();
        for mix in 0..self.plan.n_mixes {
            let m = self.plan.mixes[mix];
            let bits = groups[mix];
            debug_assert_eq!(bits.len as u32, m.bits_per_group);
            if self.plan.is_pcm() {
                // the group as the codec made it: each sample's codes, MSB first
                write_bits(&mut w.plain, m.group_start[g], bits.bits, m.bits_per_group);
                continue;
            }
            let (p, r) = split_group(bits.bits as u64, m.bits_per_group, m.protected);
            write_bits(&mut w.plain, m.prot_at(g), p as u128, m.prot_bits);
            if m.rest_bits > 0 {
                write_bits(&mut w.plain, m.rest_at(g), r as u128, m.rest_bits);
            }
            if self.plan.detect_only() {
                let (e, o) = group_parity(bits.bits, m.bits_per_group);
                set_bit(&mut w.plain, m.detect_at(g) as usize, e);
                set_bit(&mut w.plain, m.detect_at(g) as usize + 1, o);
            }
        }
        w.next_group = g + 1;
        let end = if g + 1 < GROUPS_PER_BLOCK { self.plan.mixes[0].group_start[g + 1] } else { self.plan.mixes[0].parity_start };
        let fin = (end / 8) as usize;
        for i in w.ready..fin {
            w.air[i] = w.plain[i] ^ w.ks[i];
        }
        w.ready = w.ready.max(fin);
        ENCODE_PROBE[0].fetch_add(cyc().wrapping_sub(c0), core::sync::atomic::Ordering::Relaxed);
        w.ready
    }
    /// The tag over the plaintext (descriptor + protected bits, or + parity bits), then the
    /// BCH codewords over descriptor + tag + protected bits, and the keystream over the rest
    /// of the block (the tag too since it moved to the end, 2026-10-01).  Returns the block's
    /// length; `w.air[..n]` is the block as sent.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn finish_block(&mut self, w: &mut BlockWriter) -> usize {
        debug_assert_eq!(w.next_group, GROUPS_PER_BLOCK, "every group first");
        let n = self.plan.bytes();
        let c1 = cyc();
        let mut scratch = [0u8; TAG_SCRATCH];
        let tl = gather_tag_input(&self.plan, &w.plain, &mut scratch);
        let tag = self.key.tag8(w.period, &scratch[..tl]);
        write_bits(&mut w.plain, self.plan.tag_start, tag as u128, BLOCK_TAG_BITS);
        let c2 = cyc();
        if self.plan.is_pcm() {
            pcm::encode(&self.plan, &mut w.plain);
        }
        if self.plan.one().is_some() {
            one::encode(&self.plan, &mut w.plain);
        }
        for mix in 0..self.plan.n_mixes {
            let m = self.plan.mixes[mix];
            if let Some(code) = &m.code {
                let mut scratch = [0u8; 32];
                gather(&self.plan, mix, &w.plain, &mut scratch);
                code.encode(&mut scratch, 0);
                let k = self.plan.protected_bits(mix);
                copy_bits(&mut w.plain, m.parity_start, &scratch, k, m.parity_bits);
            }
        }
        let c3 = cyc();
        for i in w.ready..n {
            w.air[i] = w.plain[i] ^ w.ks[i];
        }
        w.ready = n;
        let c4 = cyc();
        for (i, d) in [0, c2.wrapping_sub(c1), c3.wrapping_sub(c2), c4.wrapping_sub(c3), 1].into_iter().enumerate() {
            ENCODE_PROBE[i].fetch_add(d, core::sync::atomic::Ordering::Relaxed);
        }
        self.blocks = self.blocks.wrapping_add(1);
        n
    }
}

/// A block being written a group at a time ([`Transmitter::begin_block`]): the plaintext
/// (the tag and the FEC are computed over it), the block's keystream, and the block as sent,
/// final up to `ready` bytes.
#[derive(Clone, Copy)]
pub struct BlockWriter {
    pub period: u32,
    plain: [u8; MAX_BLOCK_BYTES],
    ks: [u8; MAX_BLOCK_BYTES],
    pub air: [u8; MAX_BLOCK_BYTES],
    pub ready: usize,
    next_group: usize,
}

// ---- receiver ------------------------------------------------------------

/// What [`Receiver::take`] did for a period.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Decoded; `corrected` bit errors fixed by the FEC, `concealed`
    /// groups concealed (detection parity failed on them).
    Decoded { corrected: u8, concealed: u8 },
    /// No block for this period from any branch: all groups concealed.
    Lost,
    /// A block arrived whose descriptor names another mode or layout;
    /// concealed, and the runtime should rebuild from [`Receiver::observed`].
    PlanMismatch,
    /// Block arrived but the FEC could not correct it: concealed.
    Uncorrectable,
    /// Block arrived, corrected, and failed the tag: not ours, or hit
    /// beyond what the FEC can see.  Concealed, never decoded.
    BadTag,
    /// Block passed, but the previous one had failed: concealed once more
    /// so that garbage has to pass twice in a row.
    Rearmed,
    /// The receiver is muted ([`Receiver::set_blocked`]): concealed, not checked.
    Muted,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RxStats {
    pub blocks: u32,
    /// Periods concealed because the receiver was muted ([`Receiver::set_blocked`]).
    pub muted: u32,
    pub lost: u32,
    pub uncorrectable: u32,
    /// The last uncorrectable blocks: (period mod 750, bytes received, mix whose code failed;
    /// mix 0xFF = truncated), newest at `uncorrectable % 8`.
    pub last_uncorrectable: [(u16, u8, u8); 8],
    pub corrected_bits: u32,
    pub concealed_groups: u32,
    /// The `pcm` mode: samples (of each channel) filled because their codeword failed while
    /// the block's other codeword decoded.
    pub erased_samples: u32,
    pub duplicates: u32,
    /// Paired takes ([`check_pair`]) that played the second copy: the first copy was the worse
    /// one (the runtime's preferred-branch evidence).  Not the ties ([`Self::tie_seconds`]).
    pub alternates: u32,
    /// Paired takes whose copies tied and that played the second copy, the preferred branch's
    /// ([`Receiver::set_preferred`]).
    pub tie_seconds: u32,
    /// Paired takes whose copies tied (either way).
    pub ties: u32,
    /// Of those, the ones that played radio A's copy (branch 0) and radio B's (branch 1).
    pub tie_played: [u32; 2],
    /// Takes whose two branches' copies differed and were both decoded ([`check_pair`]).
    pub paired: u32,
    /// Tags computed by paired takes beyond the first copy's check (their main cost).
    pub paired_tags: u32,
    pub stale: u32,
    /// Blocks under a period far ahead of the takes that gave up, or were refused, a jitter
    /// buffer slot for a period near them ([`Receiver::offer`]).
    pub evicted: u32,
    pub mismatched: u32,
    pub bad_tag: u32,
    /// Blocks that passed but were concealed because the receiver was re-arming after a failure.
    pub rearmed: u32,
    /// Control-block periods concealed by design.
    pub control: u32,
}

/// Blocks a receiver can hold ahead of playout (224 × 333 µs = 75 ms):
/// the jitter buffer for packet PHYs that deliver several blocks per
/// frame.  The playout lets its lead grow to twice its depth before it
/// skips, so this holds twice the four-frame lead of the SX1262 bench
/// plus a frame.
/// 64 blocks (21 ms; was 224, 75 ms): the arrival-driven pack takes a block the moment it
/// arrives, so the buffer only ever holds the arrival jitter, and each slot is ~45 bytes
/// of the audio task's future (2026-09-29).
pub const PENDING_DEPTH: usize = 64;
/// Second copies a receiver keeps (diversity), by period % ALT_DEPTH: a duplicate of a period
/// waiting in the buffer, or a copy of one whose take has begun.  Two branches' copies of a
/// period land within a frame of each other, and a take's check finishes within a few periods.
const ALT_DEPTH: usize = 8;

#[derive(Clone, Copy)]
struct Pending {
    period: u32,
    len: u8,
    /// The branch (radio) the copy came from ([`Receiver::offer_from`]; 0 from
    /// [`Receiver::offer`]).
    branch: u8,
    bytes: [u8; MAX_BLOCK_BYTES],
}

/// A taken block for its check: as it came, unmasked (D49: the check may run on another
/// core).
#[derive(Clone, Copy)]
pub struct CheckIn {
    pub period: u32,
    pub len: u16,
    pub block: [u8; MAX_BLOCK_BYTES],
}
/// A block's check: the block with every mix's protected bits corrected, the bits corrected
/// (our mix's and all), the first mix whose code failed, and whether the tag passed.
#[derive(Clone, Copy)]
pub struct CheckOut {
    pub block: [u8; MAX_BLOCK_BYTES],
    pub corrected_mine: u8,
    pub corrected_all: u32,
    pub uncorrectable: Option<u8>,
    /// The `pcm` mode: the codewords that failed (bit j), when some but not all did; their
    /// samples are filled ([`conceal_samples`]) and the tag, which covers them, is not checked.
    pub erased: u8,
    pub tag_ok: bool,
    /// The period's tag prefix the check made ([`StreamKey::tag_prefix`]), for checking
    /// another copy of the same period without making it again ([`check_pair_reusing`]).
    pub tag_prefix: Option<TagPrefix>,
}
static CTX_GEN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
fn next_ctx_gen() -> u32 {
    CTX_GEN.fetch_add(1, core::sync::atomic::Ordering::Relaxed).wrapping_add(1)
}
/// What `Receiver::take_begin` found.
pub enum TakeBegin {
    Lost,
    Check(CheckIn),
}

/// Bench: the last 32 corrections a block check made, three words each: the period, then
/// mix (bits 28-31), bits corrected (24-27) and up to two codeword bit positions (12-23 the
/// first, 0-11 the second, 0xFFF none).  Codeword bit order is `gather`'s: the descriptor (8),
/// the tag (8), the mix's protected bits group by group, its side-info field (the ~2 Mb/s layouts' mixes 2-3) and resync field, then its BCH parity.  Written only when a code corrects
/// something, so free otherwise.  The third word: the cycle counter at the correction (DWT on
/// the target).  `CORRECTIONS_N` counts them.
pub static CORRECTIONS: [[core::sync::atomic::AtomicU32; 3]; 32] = [const { [const { core::sync::atomic::AtomicU32::new(0) }; 3] }; 32];
pub static CORRECTIONS_N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The `pcm` mode's codewords corrected into `out.block` (`pcm::correct`): every one failed is
/// `uncorrectable` (mix 0), some failed is `erased`.  Whether all decoded.
fn correct_pcm(plan: &BlockPlan, out: &mut CheckOut) -> bool {
    let (fixed, failed) = pcm::correct(plan, &mut out.block);
    out.corrected_mine = fixed.min(255) as u8;
    out.corrected_all = fixed;
    if failed == (1 << osrf_link_mode::pcm_uep::CODEWORDS) - 1 {
        out.uncorrectable = Some(0);
    } else {
        out.erased = failed;
    }
    failed == 0
}

/// A one-codeword plan's codeword corrected into `out.block` ([`one::correct`]); a failure is
/// `uncorrectable` (reported as our mix: the codeword covers it).  Whether it decoded.
fn correct_one(plan: &BlockPlan, mix: usize, out: &mut CheckOut) -> bool {
    match one::correct(plan, &mut out.block) {
        Some(k) => {
            out.corrected_mine = k.min(255) as u8;
            out.corrected_all = k as u32;
            true
        }
        None => {
            out.uncorrectable = Some(mix as u8);
            false
        }
    }
}

/// A taken block's check, the costly part of a take (~12 kcycles on the pack: every mix's
/// code, then the tag over them all): pure, so another core can run it.  `mix` is ours; the
/// tag covers every mix.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
pub fn check_block(plan: &BlockPlan, mix: usize, key: &StreamKey, input: &CheckIn) -> CheckOut {
    let mut out = CheckOut { block: input.block, corrected_mine: 0, corrected_all: 0, uncorrectable: None, erased: 0, tag_ok: false, tag_prefix: None };
    if (input.len as usize) < plan.bytes() {
        return out;
    }
    let c1 = cyc();
    if plan.is_pcm() {
        // every codeword, whatever the other's result; the tag only when all
        // decoded (it covers every sample's top bits)
        if !correct_pcm(plan, &mut out) {
            return out;
        }
    }
    if plan.one().is_some() && !correct_one(plan, mix, &mut out) {
        return out;
    }
    // Correct every mix's protected bits (the tag covers them all), then check the tag.
    for m in 0..plan.n_mixes {
        if let Some(code) = &plan.mixes[m].code {
            let mut scratch = [0u8; 32];
            gather(plan, m, &out.block, &mut scratch);
            match code.decode(&mut scratch, 0) {
                Some(0) => {}
                Some(k) => {
                    if m == mix {
                        out.corrected_mine = k as u8;
                    }
                    out.corrected_all += k as u32;
                    {
                        // bench: where (the block still holds the uncorrected bits)
                        use core::sync::atomic::Ordering::Relaxed;
                        let mut before = [0u8; 32];
                        gather(plan, m, &out.block, &mut before);
                        let mut pos = [0xFFFu32; 2];
                        let mut n = 0;
                        for i in 0..code.codeword_bits() {
                            if get_bit(&before, i) != get_bit(&scratch, i) && n < 2 {
                                pos[n] = i as u32;
                                n += 1;
                            }
                        }
                        let j = CORRECTIONS_N.fetch_add(1, Relaxed) as usize % CORRECTIONS.len();
                        CORRECTIONS[j][0].store(input.period, Relaxed);
                        CORRECTIONS[j][1].store(((m as u32) << 28) | ((k as u32 & 0xF) << 24) | (pos[0] << 12) | pos[1], Relaxed);
                        CORRECTIONS[j][2].store(cyc(), Relaxed);
                    }
                    scatter(plan, m, &scratch, &mut out.block);
                }
                None => {
                    out.uncorrectable = Some(m as u8);
                    return out;
                }
            }
        }
    }
    // After correction the tag in the block is the sent one.
    let c2 = cyc();
    probe_add(1, c2.wrapping_sub(c1));
    let tag = peek_bits(&out.block, plan.tag_start, BLOCK_TAG_BITS) as u8;
    let mut scratch = [0u8; TAG_SCRATCH];
    let tl = gather_tag_input(plan, &out.block, &mut scratch);
    probe_add(5, cyc().wrapping_sub(c2));
    let prefix = key.tag_prefix(input.period, tl);
    out.tag_ok = key.tag8_with(&prefix, input.period, &scratch[..tl]) == tag;
    out.tag_prefix = Some(prefix);
    probe_add(2, cyc().wrapping_sub(c2));
    out
}

/// The tag of a checked block: whether it is the one sent for `period`.
/// `prefix`, the period's tag prefix when one is at hand, saves making it (it is made here
/// otherwise and handed back for the next copy).
fn tag_matches(plan: &BlockPlan, key: &StreamKey, period: u32, block: &[u8], prefix: &mut Option<TagPrefix>) -> bool {
    let tag = peek_bits(block, plan.tag_start, BLOCK_TAG_BITS) as u8;
    let mut scratch = [0u8; TAG_SCRATCH];
    let tl = gather_tag_input(plan, block, &mut scratch);
    let p = *prefix.get_or_insert_with(|| key.tag_prefix(period, tl));
    key.tag8_with(&p, period, &scratch[..tl]) == tag
}

/// Bench only: one tag check of a checked block, as a paired take makes it (the period's
/// prefix from `prefix` when given, made otherwise).
#[doc(hidden)]
pub fn bench_tag_check(plan: &BlockPlan, key: &StreamKey, period: u32, block: &[u8], prefix: Option<TagPrefix>) -> bool {
    let mut p = prefix;
    tag_matches(plan, key, period, block, &mut p)
}

/// What [`check_pair`] made of two copies of one period.
#[derive(Clone, Copy)]
pub struct PairCheck {
    /// The copy chosen, checked as [`check_block`] reports one.
    pub out: CheckOut,
    /// The copy chosen was the second.
    pub second: bool,
    /// The copies tied (both decoded with equal tag verdicts and equal scores, or neither
    /// decoded): the choice was the tie's ([`check_pair_tie`]).
    pub tie: bool,
    /// Tags computed here (each about a block check's cost; a reused first-copy check's not
    /// counted).
    pub tags: u8,
}

/// A block's codewords corrected, its tag not checked: [`check_block`]'s first part.
fn correct_block(plan: &BlockPlan, mix: usize, input: &CheckIn) -> CheckOut {
    let mut out = CheckOut { block: input.block, corrected_mine: 0, corrected_all: 0, uncorrectable: None, erased: 0, tag_ok: false, tag_prefix: None };
    if (input.len as usize) < plan.bytes() {
        return out;
    }
    if plan.is_pcm() {
        correct_pcm(plan, &mut out);
        return out;
    }
    if plan.one().is_some() {
        correct_one(plan, mix, &mut out);
        return out;
    }
    for m in 0..plan.n_mixes {
        if let Some(code) = &plan.mixes[m].code {
            let mut scratch = [0u8; 32];
            gather(plan, m, &out.block, &mut scratch);
            match code.decode(&mut scratch, 0) {
                Some(k) => {
                    if m == mix {
                        out.corrected_mine = k as u8;
                    }
                    out.corrected_all += k as u32;
                    scatter(plan, m, &scratch, &mut out.block);
                }
                None => {
                    out.uncorrectable = Some(m as u8);
                    return out;
                }
            }
        }
    }
    out
}

/// [`correct_block`] of `b`, beside `a` and its correction `ca`: when every mix's codeword
/// bits (descriptor, tag, protected bits and parity) came the same in both copies, the
/// correction is the same too (the codewords share the descriptor and tag, so it is all of
/// them or nothing), and `ca`'s is applied to `b` instead of running the decoder again.
/// Per-mix codewords; a one-codeword plan's copies are [`check_pair_tie`]'s own.
fn correct_block_beside(plan: &BlockPlan, mix: usize, b: &CheckIn, a: &CheckIn, ca: &CheckOut) -> CheckOut {
    if plan.is_pcm() {
        return correct_block(plan, mix, b);
    }
    let need = plan.bytes();
    let same_codewords = (a.len as usize) >= need && (b.len as usize) >= need && (0..plan.n_mixes).all(|m| {
        plan.mixes[m].code.is_none() || {
            let (mut ga, mut gb) = ([0u8; 32], [0u8; 32]);
            gather(plan, m, &a.block, &mut ga);
            gather(plan, m, &b.block, &mut gb);
            ga == gb
        }
    });
    if !same_codewords {
        return correct_block(plan, mix, b);
    }
    let mut out = CheckOut { block: b.block, corrected_mine: ca.corrected_mine, corrected_all: ca.corrected_all, uncorrectable: ca.uncorrectable, erased: 0, tag_ok: false, tag_prefix: None };
    if ca.uncorrectable.is_none() {
        for m in 0..plan.n_mixes {
            if plan.mixes[m].code.is_some() {
                let mut gc = [0u8; 32];
                gather(plan, m, &ca.block, &mut gc);
                scatter(plan, m, &gc, &mut out.block);
            }
        }
    }
    out
}

/// Diversity with both copies of a period.  When two branches' copies differ, each is decoded
/// on its own, every time, whatever the other's check said; then the one copy whose decoding
/// sits closest to *both* received copies plays, whole:
///
/// * BCH modes: each copy's codewords decoded (errors only); its score is d(c, A) + d(c, B)
///   over every mix's codeword c it decoded to (Chase's code-combining distance), so a
///   miscorrection that strays from the other copy loses to the decoding both copies support;
/// * detect-only modes: its score is the number of groups whose parity fails in it.
///
/// A copy that does not decode is out, and every copy that decodes has its tag checked: a copy
/// that passes beats one that fails, then the lower score wins, a tie going to the first copy
/// (a take passes the preferred branch's copy as `a`, or asks for the tie to go to `b`,
/// [`check_pair_tie`]).  No bit is ever moved from one copy into the other, and neither
/// copy's check decides whether the other is decoded or checked: each copy is decoded and scored
/// on its own, and no copy is changed where the two differ or spliced from their parts.  `a` and `b` are unmasked, as [`check_block`] takes them.
/// Pure, like [`check_block`].
pub fn check_pair(plan: &BlockPlan, mix: usize, key: &StreamKey, a: &CheckIn, b: &CheckIn) -> PairCheck {
    check_pair_reusing(plan, mix, key, a, None, b)
}

/// [`check_pair`], given `a`'s [`check_block`] when it has been made already (a take's first
/// copy, checked before the second is looked at): its correction and its tag are not redone.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
pub fn check_pair_reusing(plan: &BlockPlan, mix: usize, key: &StreamKey, a: &CheckIn, a_chk: Option<&CheckOut>, b: &CheckIn) -> PairCheck {
    check_pair_tie(plan, mix, key, a, a_chk, b, false)
}

/// [`check_pair_reusing`] with the tie's side given: `tie_to_b` when `b` is the preferred
/// branch's copy and `a` (whose check `a_chk` may be) is not.  A tie is two copies that rank
/// alike: both decode, their tags agree and their scores are equal; or neither decodes (in the
/// `pcm` mode, neither would play anything).  Only a tie looks at the preference: nothing else here depends on which copy is `a`.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
pub fn check_pair_tie(plan: &BlockPlan, mix: usize, key: &StreamKey, a: &CheckIn, a_chk: Option<&CheckOut>, b: &CheckIn, tie_to_b: bool) -> PairCheck {
    let need = plan.bytes();
    let (a_whole, b_whole) = ((a.len as usize) >= need, (b.len as usize) >= need);
    if !b_whole || (a_whole && a.block[..need] == b.block[..need]) {
        // one copy's worth: a truncated second copy, or the same bits twice
        let (out, tags) = match a_chk {
            Some(c) => (*c, 0),
            None => (check_block(plan, mix, key, a), 1),
        };
        return PairCheck { out, second: false, tie: false, tags };
    }
    if !a_whole {
        return PairCheck { out: check_block(plan, mix, key, b), second: true, tie: false, tags: 1 };
    }
    if plan.is_pcm() {
        return check_pair_pcm(plan, mix, key, a, a_chk, b, tie_to_b);
    }
    let ca = match a_chk {
        Some(c) => *c,
        None => correct_block(plan, mix, a),
    };
    // One codeword: each copy decoded on its own and (below) scored from its own corrected
    // codeword against the two received words.  The copies are never compared bit by bit: no
    // XOR of the two received copies, no mask of where they differ, is formed anywhere here
    // (`tests::pairing_forms_no_copy_difference`).
    let cb = if plan.one().is_some() { correct_block(plan, mix, b) } else { correct_block_beside(plan, mix, b, a, &ca) };
    // The score of a copy (lower is better), counted only where the two corrected copies
    // differ: elsewhere both copies score the same, so the ranking does not change.
    // BCH modes: d(c, A) + d(c, B) over each mix's codeword c the copy decoded to (a mix both
    // decoded alike adds the same to both); detect-only modes: the groups whose parity fails.
    let scores = || -> (u32, u32) {
        let (mut s_a, mut s_b) = (0u32, 0u32);
        if plan.one().is_some() {
            // d(C, A) + d(C, B) over the codeword, for each copy's own corrected codeword C
            // against the two received words (when both copies corrected to the same codeword
            // the two sums are equal: a tie, as the 0 and 0 of the loop this replaced)
            let (mut ga, mut gb) = ([0u8; one::CW_BYTES], [0u8; one::CW_BYTES]);
            one::gather(plan, &a.block, &mut ga);
            one::gather(plan, &b.block, &mut gb);
            let score = |c: &CheckOut| -> u32 {
                let mut gc = [0u8; one::CW_BYTES];
                one::gather(plan, &c.block, &mut gc);
                let mut s = 0u32;
                for ((cw, aw), bw) in gc.chunks_exact(4).zip(ga.chunks_exact(4)).zip(gb.chunks_exact(4)) {
                    let c = u32::from_ne_bytes([cw[0], cw[1], cw[2], cw[3]]);
                    let ra = u32::from_ne_bytes([aw[0], aw[1], aw[2], aw[3]]);
                    let rb = u32::from_ne_bytes([bw[0], bw[1], bw[2], bw[3]]);
                    s += (c ^ ra).count_ones() + (c ^ rb).count_ones();
                }
                s
            };
            s_a = score(&ca);
            s_b = score(&cb);
        } else if plan.detect_only() {
            for m in 0..plan.n_mixes {
                let mp = &plan.mixes[m];
                for g in 0..GROUPS_PER_BLOCK {
                    let span = mp.bits_per_group + DETECT_PARITY_BITS;
                    if read_bits(&ca.block, mp.group_start[g], span) == read_bits(&cb.block, mp.group_start[g], span) {
                        continue;
                    }
                    let fails = |c: &CheckOut| {
                        let p = read_bits64(&c.block, mp.prot_at(g), mp.prot_bits);
                        let r = if mp.rest_bits > 0 { read_bits64(&c.block, mp.rest_at(g), mp.rest_bits) } else { 0 };
                        let v = join_group(p, r, mp.bits_per_group, mp.protected) as u128;
                        let pe = get_bit(&c.block, mp.detect_at(g) as usize);
                        let po = get_bit(&c.block, mp.detect_at(g) as usize + 1);
                        (group_parity(v, mp.bits_per_group) != (pe, po)) as u32
                    };
                    s_a += fails(&ca);
                    s_b += fails(&cb);
                }
            }
        } else {
            for m in 0..plan.n_mixes {
                if plan.mixes[m].code.is_none() {
                    continue;
                }
                let (mut gca, mut gcb) = ([0u8; 32], [0u8; 32]);
                gather(plan, m, &ca.block, &mut gca);
                gather(plan, m, &cb.block, &mut gcb);
                if gca == gcb {
                    continue;
                }
                let (mut ga, mut gb) = ([0u8; 32], [0u8; 32]);
                gather(plan, m, &a.block, &mut ga);
                gather(plan, m, &b.block, &mut gb);
                for i in 0..32 {
                    s_a += (gca[i] ^ ga[i]).count_ones() + (gca[i] ^ gb[i]).count_ones();
                    s_b += (gcb[i] ^ ga[i]).count_ones() + (gcb[i] ^ gb[i]).count_ones();
                }
            }
        }
        (s_a, s_b)
    };
    // every copy that decodes has its tag checked, whatever the other's verdict; the score
    // chooses among the copies that pass (or, when none does, among those that decoded)
    let mut tags = 0u8;
    // one tag prefix for the period, whichever copy's check made it first
    let mut prefix = a_chk.and_then(|c| c.tag_prefix);
    let mut verdict = |c: &CheckOut, input: &CheckIn, known: Option<bool>| -> bool {
        if c.uncorrectable.is_some() {
            return false;
        }
        known.unwrap_or_else(|| {
            tags += 1;
            tag_matches(plan, key, input.period, &c.block, &mut prefix)
        })
    };
    let ta = verdict(&ca, a, a_chk.map(|c| c.tag_ok));
    // the tag is a function of the bits it covers and the tag byte: where the corrected copies
    // agree on all of those, the verdicts agree, and the second is not computed
    let same_tag_input = ca.uncorrectable.is_none() && cb.uncorrectable.is_none() && {
        let (mut sa, mut sb) = ([0u8; TAG_SCRATCH], [0u8; TAG_SCRATCH]);
        let la = gather_tag_input(plan, &ca.block, &mut sa);
        gather_tag_input(plan, &cb.block, &mut sb);
        sa[..la] == sb[..la] && peek_bits(&ca.block, plan.tag_start, BLOCK_TAG_BITS) == peek_bits(&cb.block, plan.tag_start, BLOCK_TAG_BITS)
    };
    let tb = verdict(&cb, b, same_tag_input.then_some(ta));
    // a copy that decoded beats one that did not; then one whose tag passes beats one whose
    // tag fails; then the lower score (computed only for that last case); a tie (equal
    // scores, or neither decoded) to `tie_to_b`'s side
    let mut tie = false;
    let second = match (ca.uncorrectable.is_none(), cb.uncorrectable.is_none()) {
        (true, true) if ta != tb => tb,
        (true, true) => {
            let (s_a, s_b) = scores();
            tie = s_a == s_b;
            if tie {
                tie_to_b
            } else {
                s_b < s_a
            }
        }
        (false, true) => true,
        (true, false) => false,
        (false, false) => {
            tie = true;
            tie_to_b
        }
    };
    let mut out = if second { cb } else { ca };
    out.tag_ok = if second { tb } else { ta };
    PairCheck { out, second, tie, tags }
}

/// [`check_pair_reusing`] for the `pcm` mode: both copies checked whole ([`check_block`]: every
/// codeword, the tag when all decoded), then one whole copy plays, chosen by what it would
/// play: every codeword decoded and the tag passing, then fewer codewords lost (a copy with a
/// lost codeword plays its other samples; one whose tag fails plays nothing), then the lower
/// d(c, A) + d(c, B) over the codewords both decoded, a tie to the first copy (to the second
/// with `tie_to_b`).  Nothing is moved between the copies.
fn check_pair_pcm(plan: &BlockPlan, mix: usize, key: &StreamKey, a: &CheckIn, a_chk: Option<&CheckOut>, b: &CheckIn, tie_to_b: bool) -> PairCheck {
    let mut tags = 0u8;
    let ca = match a_chk {
        Some(c) => *c,
        None => {
            tags += 1;
            check_block(plan, mix, key, a)
        }
    };
    let cb = check_block(plan, mix, key, b);
    tags += 1;
    let n = osrf_link_mode::pcm_uep::CODEWORDS as u32;
    // what a copy would play: 2n + 1 whole, n - lost .. partial, 0 nothing
    let rank = |c: &CheckOut| -> u32 {
        if c.uncorrectable.is_some() {
            0
        } else if c.erased != 0 {
            1 + n - c.erased.count_ones()
        } else if c.tag_ok {
            2 * n + 1
        } else {
            0
        }
    };
    let (ra, rb) = (rank(&ca), rank(&cb));
    let mut tie = false;
    let second = if ra != rb {
        rb > ra
    } else if ra == 0 {
        tie = true;
        tie_to_b
    } else {
        // the corrected copies' distance to both received ones, over the codewords both decoded
        let (mut s_a, mut s_b) = (0u32, 0u32);
        for j in 0..osrf_link_mode::pcm_uep::CODEWORDS {
            if (ca.erased | cb.erased) & (1 << j) != 0 {
                continue;
            }
            let (mut gca, mut gcb, mut ga, mut gb) = ([0u8; 32], [0u8; 32], [0u8; 32], [0u8; 32]);
            pcm::gather_codeword(plan, j, &ca.block, &mut gca);
            pcm::gather_codeword(plan, j, &cb.block, &mut gcb);
            if gca == gcb {
                continue;
            }
            pcm::gather_codeword(plan, j, &a.block, &mut ga);
            pcm::gather_codeword(plan, j, &b.block, &mut gb);
            for i in 0..32 {
                s_a += (gca[i] ^ ga[i]).count_ones() + (gca[i] ^ gb[i]).count_ones();
                s_b += (gcb[i] ^ ga[i]).count_ones() + (gcb[i] ^ gb[i]).count_ones();
            }
        }
        tie = s_a == s_b;
        if tie {
            tie_to_b
        } else {
            s_b < s_a
        }
    };
    PairCheck { out: if second { cb } else { ca }, second, tie, tags }
}

/// Decodes one mix of the carrier.
pub struct Receiver {
    plan: BlockPlan,
    key: StreamKey,
    /// Recent periods' keystreams (a block's worth each), by period % STATE_SLOTS: a
    /// streamed block is unmasked by each speculation and again by its take: making the
    /// ChaCha block each time took it from ~5 % to ~8 % of the streaming pack's core 0
    /// (2026-10-01), and with blocks streamed ahead of their takes one period's worth missed
    /// again (10 %, 2026-10-02).
    ks: [core::cell::Cell<Option<(u32, [u8; MAX_BLOCK_BYTES])>>; STATE_SLOTS],
    /// Which key, plan and mix `check_context` hands out: new with each receiver and key.
    ctx_gen: u32,
    mix: usize,
    listen: Listen,
    pending: [Option<Pending>; PENDING_DEPTH],
    /// Second copies (see [`ALT_DEPTH`]).
    alt: [Option<Pending>; ALT_DEPTH],
    /// The branch of each taken period's first copy, by period % ALT_DEPTH (set as the take
    /// begins): which copy a paired take's tie goes to.
    taken_branch: [(u32, u8); ALT_DEPTH],
    /// Diversity: the branch a paired take's tie goes to ([`Self::set_preferred`]).
    preferred: u8,
    /// Newest period offered so far (valid once `any_offered`).
    newest: u32,
    any_offered: bool,
    /// The block being decoded by `take`.
    period: u32,
    block: [u8; MAX_BLOCK_BYTES],
    len: usize,
    mismatch_run: u32,
    /// Set by any failure; the next passing block is concealed and clears it.
    armed: bool,
    /// The last period decoded after passing its tag: a block may be decoded while still
    /// arriving only right after one ([`Receiver::speculate`]).
    last_ok: Option<u32>,
    /// Descriptor of the last block whose mode/layout did not match.
    pub observed: Option<u8>,
    /// The generations the last verified beacon described (the current one and the one
    /// announced next): a block naming one of them that is not ours is checked under its plan
    /// (MP3).
    entries: [Option<PlanEntry>; 2],
    /// Muted (MP6): every block is concealed, nothing is decoded or streamed.  For a rack on
    /// a mode this pack cannot decode, and from a beacon naming another plan until the rebuild.
    blocked: bool,
    pub stats: RxStats,
}

impl Receiver {
    /// Listen to mix `mix` of the layout with the given preference.
    pub fn new(plan: BlockPlan, key: StreamKey, mix: usize, listen: Listen) -> Self {
        Receiver {
            plan,
            key,
            ks: [const { core::cell::Cell::new(None) }; STATE_SLOTS],
            ctx_gen: next_ctx_gen(),
            mix: mix.min(plan.n_mixes - 1),
            listen,
            pending: [None; PENDING_DEPTH],
            alt: [None; ALT_DEPTH],
            taken_branch: [(u32::MAX, 0); ALT_DEPTH],
            preferred: 0,
            newest: 0,
            any_offered: false,
            period: 0,
            block: [0; MAX_BLOCK_BYTES],
            len: 0,
            mismatch_run: 0,
            armed: false,
            last_ok: None,
            observed: None,
            entries: [None; 2],
            blocked: false,
            stats: RxStats::default(),
        }
    }
    /// The generations the last verified beacon described (MP3).
    pub fn set_entries(&mut self, entries: [Option<PlanEntry>; 2]) {
        self.entries = entries;
    }
    pub fn entries(&self) -> [Option<PlanEntry>; 2] {
        self.entries
    }
    /// What generation `generation` is, if the beacon described it.
    pub fn entry(&self, generation: u8) -> Option<PlanEntry> {
        self.entries.iter().flatten().copied().find(|e| e.generation == generation)
    }
    /// Mute (MP6): conceal every period, decode and stream nothing, until cleared.  A block
    /// that verifies under our plan while muted proves nothing about what it means.
    pub fn set_blocked(&mut self, on: bool) {
        if on && !self.blocked {
            self.armed = true;
        }
        self.blocked = on;
    }
    pub fn blocked(&self) -> bool {
        self.blocked
    }
    /// Newest period offered so far, if any.
    /// The period the playout is at.
    pub fn period(&self) -> u32 {
        self.period
    }
    pub fn newest(&self) -> Option<u32> {
        self.any_offered.then_some(self.newest)
    }
    /// Blocks waiting in the jitter buffer.
    /// Blocks waiting in the jitter buffer that the playout has not passed
    /// (older ones sit in their slots until reused).
    pub fn pending(&self) -> usize {
        self.pending
            .iter()
            .filter(|p| match p {
                Some(p) => self.stats.blocks == 0 || p.period.wrapping_sub(self.period) < u32::MAX / 2,
                None => false,
            })
            .count()
    }
    /// Whether a block for `period` is waiting to be taken.
    pub fn has(&self, period: u32) -> bool {
        matches!(&self.pending[period as usize % PENDING_DEPTH], Some(p) if p.period == period)
    }
    pub fn plan(&self) -> &BlockPlan {
        &self.plan
    }
    pub fn width(&self) -> Width {
        self.plan.mixes[self.mix].width
    }
    /// What the pack actually plays, given the mix's width.
    pub fn effective_listen(&self) -> Listen {
        self.listen.resolve(self.width())
    }
    pub fn set_listen(&mut self, l: Listen) {
        self.listen = l;
    }
    pub fn listen(&self) -> Listen {
        self.listen
    }
    /// Decode another mix of the same carrier from the next block on.
    /// The caller swaps in a decoder of that mix's width; the first block
    /// after the change is concealed so the new decoder starts clean.
    pub fn set_mix(&mut self, mix: usize) {
        let mix = mix.min(self.plan.n_mixes - 1);
        if mix != self.mix {
            self.mix = mix;
            self.armed = true;
        }
    }

    /// A block arrived from some branch for `period`.  Kept in the jitter
    /// buffer unless the period is already there (a diversity duplicate),
    /// older than the last one taken (stale), or the buffer is full of
    /// newer blocks.  Returns whether it was kept.  A duplicate, or a copy of a period
    /// whose take has begun, is kept aside as the period's second copy: a take with two copies
    /// that differ decodes both and plays the better one whole ([`Self::take_finish`],
    /// [`check_pair`]).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")] // runs from RAM: the XIP cache cost this path ~2× live (2026-09-14)
    pub fn offer(&mut self, period: u32, bytes: &[u8]) -> bool {
        self.offer_from(period, bytes, 0)
    }
    /// Diversity: the branch a paired take's tie goes to (the only place the
    /// preference enters; a copy is never chosen by it otherwise).  Two copies from the same
    /// branch, or a tie where neither copy is the preferred branch's, go to the first.
    pub fn set_preferred(&mut self, branch: u8) {
        self.preferred = branch;
    }
    pub fn preferred(&self) -> u8 {
        self.preferred
    }
    /// [`Self::offer`] of a copy from `branch` (diversity: the radio it came from), kept with
    /// the copy for a paired take's tie ([`Self::set_preferred`]).
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn offer_from(&mut self, period: u32, bytes: &[u8], branch: u8) -> bool {
        // The slot is fixed-size on air, so a block is only ever short
        // when the PHY truncated it or another plan is in use; the
        // descriptor is checked first in `take`, so keep what came.
        if bytes.is_empty() {
            return false;
        }
        if self.stats.blocks > 0 && period.wrapping_sub(self.period) > u32::MAX / 2 {
            // a take begun, its check perhaps still out: the second copy may yet be wanted
            if self.period.wrapping_sub(period) < ALT_DEPTH as u32 {
                self.keep_alt(period, bytes, branch);
            }
            self.stats.stale += 1;
            return false;
        }
        if self.stats.blocks > 0 && period == self.period {
            self.keep_alt(period, bytes, branch);
            self.stats.duplicates += 1;
            return false;
        }
        // Slots are indexed by period: no scan (a linear search of the
        // buffer per offer and per take was ~250 µs a block on the RP2350
        // once the buffer held 224 blocks, 2026-09-14).  A slot holding a
        // newer period than the one offered means this one is more than
        // the buffer's depth behind the stream: too late -- unless the newer one is further
        // ahead of the takes than any block can be (`Self::near`): a block handed up under a
        // wrong period, far in the future (a radio's deframer that slipped its numbering; the
        // radio's own guard lets a run of three through, and the playout ignores them while the
        // other radio's arrivals break the run).  No take ever reaches it, and it held its slot
        // for good: every real period landing there was turned away as stale and concealed.
        // Bench 2026-10-15, Teensy diversity pack: a third of the periods lost for minutes at
        // full signal (B), and every period lost until a reboot near the rack's range (A, twice);
        // host simulation `sim_pack::pack_runtime_far_slipped_branch`.  Such a block gives its
        // slot up to a period near the takes, and does not take one from it.
        let idx = period as usize % PENDING_DEPTH;
        match &self.pending[idx] {
            Some(p) if p.period == period => {
                self.keep_alt(period, bytes, branch);
                self.stats.duplicates += 1;
                return false;
            }
            Some(p) if period.wrapping_sub(p.period) > u32::MAX / 2 => {
                if self.near(p.period) || !self.near(period) {
                    self.stats.stale += 1;
                    return false;
                }
                self.stats.evicted += 1;
            }
            Some(p) if !self.near(period) && self.near(p.period) => {
                // far ahead of the takes, over a block still to be taken
                self.stats.evicted += 1;
                return false;
            }
            Some(_) => self.stats.stale += 1, // the older block it held is past
            None => {}
        }
        let n = bytes.len().min(MAX_BLOCK_BYTES);
        let mut p = Pending {
            period,
            len: n as u8,
            branch,
            bytes: [0; MAX_BLOCK_BYTES],
        };
        p.bytes[..n].copy_from_slice(&bytes[..n]);
        self.pending[idx] = Some(p);
        if !self.any_offered || period.wrapping_sub(self.newest) < u32::MAX / 2 {
            self.newest = period;
        }
        self.any_offered = true;
        true
    }

    /// Whether a block of `period` may be one a take will reach: no further ahead of the last
    /// period taken than twice the buffer (blocks wait in it for the arrival jitter only, and a
    /// playout-driven pack's lead is a few frames).  Before the first take, any.
    fn near(&self, period: u32) -> bool {
        self.stats.blocks == 0 || period.wrapping_sub(self.period) < 2 * PENDING_DEPTH as u32
    }

    /// Keep `bytes` as `period`'s second copy, unless a copy of it is kept already (the
    /// first second copy is as good as any later one).
    fn keep_alt(&mut self, period: u32, bytes: &[u8], branch: u8) {
        let slot = &mut self.alt[period as usize % ALT_DEPTH];
        if slot.is_some_and(|a| a.period == period) {
            return;
        }
        let n = bytes.len().min(MAX_BLOCK_BYTES);
        let mut p = Pending { period, len: n as u8, branch, bytes: [0; MAX_BLOCK_BYTES] };
        p.bytes[..n].copy_from_slice(&bytes[..n]);
        *slot = Some(p);
    }

    /// `period`'s second copy, taken, unmasked as [`Self::take_begin`] does, with its branch.
    fn take_alt(&mut self, period: u32) -> Option<(CheckIn, u8)> {
        let slot = &mut self.alt[period as usize % ALT_DEPTH];
        let a = slot.filter(|a| a.period == period)?;
        *slot = None;
        let mut block = a.bytes;
        let len = a.len as usize;
        if len >= self.plan.bytes() {
            let n = len.min(MAX_BLOCK_BYTES);
            self.unmask(period, &mut block[..n]);
        }
        Some((CheckIn { period, len: len as u16, block }, a.branch))
    }
    /// Diversity: the branch of `period`'s one copy waiting here (`None`: no copy, or a second
    /// copy kept too), for a take that may wait for the other branch's copy.
    pub fn lone_copy(&self, period: u32) -> Option<u8> {
        let p = self.pending[period as usize % PENDING_DEPTH].as_ref().filter(|p| p.period == period)?;
        (!self.alt[period as usize % ALT_DEPTH].is_some_and(|a| a.period == period)).then_some(p.branch)
    }
    /// Whether `period`'s copy waiting here would be concealed by its take (uncorrectable, or
    /// the tag failed): checked as [`Self::take`] will check it, with its keystream made once
    /// for both.  `false` with no copy, or muted (every block is).
    pub fn pending_fails(&self, period: u32) -> bool {
        let Some(p) = self.pending[period as usize % PENDING_DEPTH].as_ref().filter(|p| p.period == period) else { return false };
        if self.blocked {
            return false;
        }
        let mut block = p.bytes;
        let len = p.len as usize;
        if len >= self.plan.bytes() {
            self.unmask(period, &mut block[..len.min(MAX_BLOCK_BYTES)]);
        }
        let chk = check_block(&self.plan, self.mix, &self.key, &CheckIn { period, len: len as u16, block });
        chk.uncorrectable.is_some() || (!chk.tag_ok && chk.erased == 0)
    }
    /// Whether `bytes`, a whole block offered as `period`, would pass its take: correctable and
    /// its tag right, checked under the current plan and key whether muted or not.
    pub fn block_verifies(&self, period: u32, bytes: &[u8]) -> bool {
        let len = bytes.len().min(MAX_BLOCK_BYTES);
        if len < self.plan.bytes() {
            return false;
        }
        let mut block = [0u8; MAX_BLOCK_BYTES];
        block[..len].copy_from_slice(&bytes[..len]);
        self.unmask(period, &mut block[..len]);
        let chk = check_block(&self.plan, self.mix, &self.key, &CheckIn { period, len: len as u16, block });
        chk.uncorrectable.is_none() && chk.tag_ok
    }

    /// Pull the block for `period` out of the jitter buffer, discarding
    /// anything older.
    fn pop(&mut self, period: u32) -> bool {
        let idx = period as usize % PENDING_DEPTH;
        match &self.pending[idx] {
            Some(p) if p.period == period => {
                self.block = p.bytes;
                self.len = p.len as usize;
                self.taken_branch[period as usize % ALT_DEPTH] = (period, p.branch);
                self.pending[idx] = None;
                true
            }
            _ => false,
        }
    }

    /// Produce this mix's audio for `period`, from the offered block if it
    /// is the one, otherwise by concealment.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")] // runs from RAM: the XIP cache cost this path ~2× live (2026-09-14)
    /// Our mix's groups of a block still arriving (D49 S2b, play before verify): `prefix`
    /// holds its first `bits` bits as they came, and the groups before `from` went out
    /// already.  Only once a block has passed its tag under the current key and not while
    /// re-arming after a failure (a block that failed its check, ours or a stranger's, stops
    /// streaming until one passes again), and with our plan's descriptor; otherwise `None`.
    /// A lost block does not stop it: the pack's one DAC timeline needs every block on time.
    /// Writes into `job` the side info and the resync field (with group 0) and every group after `from` whose
    /// bits are all in (detect-only modes: up to the first group failing its parity), sets
    /// `first`/`end`/`snapshot`, and returns the new `end`.  The whole block is still taken
    /// with [`Receiver::take`]; [`DecodeJob::same_as`] then says whether anything changed.
    /// The payload bits a block must have for each of this mix's groups to be whole, as
    /// [`Self::speculate`] counts them.
    pub fn group_end_bits(&self) -> [u32; GROUPS_PER_BLOCK] {
        let m = self.plan.mixes[self.mix];
        let tail = if self.plan.detect_only() { DETECT_PARITY_BITS } else { 0 };
        core::array::from_fn(|g| m.group_start[g] + m.bits_per_group + tail)
    }
    /// Whether `speculate` may give groups now: a block has passed its check under the
    /// current key and none has failed since.
    pub fn can_speculate(&self) -> bool {
        // not the `pcm` mode: its groups' top bits are only right once the block's codewords
        // are corrected, at the block's end
        !self.armed && !self.blocked && self.last_ok.is_some() && !self.plan.is_pcm()
    }
    pub fn speculate(&self, period: u32, prefix: &[u8], bits: u32, from: usize, job: &mut DecodeJob) -> Option<usize> {
        if !self.can_speculate() {
            return None;
        }
        let mut buf = [0u8; MAX_BLOCK_BYTES];
        let n = prefix.len().min(MAX_BLOCK_BYTES);
        buf[..n].copy_from_slice(&prefix[..n]);
        self.unmask(period, &mut buf[..n]);
        let desc = buf[0];
        if n == 0 || desc & 0xF0 != self.plan.desc_base() {
            return None;
        }
        let m = self.plan.mixes[self.mix];
        let tail = if self.plan.detect_only() { DETECT_PARITY_BITS } else { 0 };
        let mut end = from;
        while end < GROUPS_PER_BLOCK && m.group_start[end] + m.bits_per_group + tail <= bits.min(n as u32 * 8) {
            end += 1;
        }
        *job = DecodeJob::new(self.effective_listen());
        if from == 0 && self.mix < 2 {
            job.side_info = Some((desc >> (2 - 2 * self.mix as u8)) & 3);
        } else if from == 0 && end > 0 && m.side_bits > 0 {
            // a mix with a side-info field of its own: it sits before group 0, like the resync
            job.side_info = Some(peek_bits(&buf, m.side_start, m.side_bits) as u8);
        }
        // the resync field sits before group 0: in whenever a group is
        if from == 0 && end > 0 && m.resync_bits > 0 {
            job.resync = Some((period, peek_bits(&buf, m.resync_start, m.resync_bits)));
        }
        for g in from..end {
            let p = read_bits64(&buf, m.prot_at(g), m.prot_bits);
            let r = if m.rest_bits > 0 { read_bits64(&buf, m.rest_at(g), m.rest_bits) } else { 0 };
            let v = join_group(p, r, m.bits_per_group, m.protected) as u128;
            let good = !self.plan.detect_only() || {
                let (e, o) = group_parity(v, m.bits_per_group);
                e == get_bit(&buf, m.detect_at(g) as usize) && o == get_bit(&buf, m.detect_at(g) as usize + 1)
            };
            if !good {
                // a group failing its parity is not handed out: the codec's concealment is
                // silence (2026-10-11), and the block's take marks it lost so the output
                // concealment fills it from here on
                end = g;
                break;
            }
            job.groups[g] = Some(GroupBits { bits: v, len: m.bits_per_group as u8 });
        }
        if from == 0 && end == 0 {
            job.resync = None;
        }
        job.first = from as u8;
        job.end = end as u8;
        job.snapshot = from == 0;
        job.slot = (period % STATE_SLOTS as u32) as u8;
        Some(end)
    }
    pub fn take(&mut self, period: u32, decoder: &mut dyn Decoder, out: &mut MixBlock) -> Outcome {
        match self.take_begin(period) {
            TakeBegin::Lost => self.take_lost(decoder, out),
            TakeBegin::Check(input) => {
                let chk = check_block(&self.plan, self.mix, &self.key, &input);
                self.take_finish(&input, &chk, decoder, out)
            }
        }
    }
    /// A take in parts (D49: the check, the costly middle, may run on another core):
    /// `take_begin`, then `take_lost` or `check_block` and `take_finish`.  The parts of
    /// successive takes go in period order.
    pub fn take_begin(&mut self, period: u32) -> TakeBegin {
        self.stats.blocks += 1;
        self.period = period;
        if !self.pop(period) {
            return TakeBegin::Lost;
        }
        let mut block = self.block;
        if self.len >= self.plan.bytes() {
            // the whole payload as it came: a foreign plan's block may be longer than ours,
            // and its tag sits at its own end (bits past any plan are not keystreamed; nothing
            // reads them)
            let n = self.len.min(MAX_BLOCK_BYTES);
            let c0 = cyc();
            self.unmask(period, &mut block[..n]);
            probe_add(0, cyc().wrapping_sub(c0));
        }
        TakeBegin::Check(CheckIn { period, len: self.len as u16, block })
    }
    /// The `n` periods from `first`, of which no block came, counted lost as [`Self::take`]
    /// counts them, with no decoder calls: for a pack whose sink side has played past them, and
    /// only with the sub-band codecs, whose lost group is silence and moves no state (a decoder
    /// that never saw the periods decodes on exactly as one that concealed them).
    pub fn pass_lost(&mut self, first: u32, n: u32) {
        self.stats.blocks += n;
        self.period = first.wrapping_add(n).wrapping_sub(1);
        self.stats.concealed_groups += n * GROUPS_PER_BLOCK as u32;
        self.stats.lost += n;
    }
    /// The period `take_begin` found no block for: concealed.
    pub fn take_lost(&mut self, decoder: &mut dyn Decoder, out: &mut MixBlock) -> Outcome {
        self.conceal_all(decoder, out);
        self.stats.lost += 1;
        self.apply_listen(out);
        Outcome::Lost
    }
    /// The take's rest after `check_block`.  With a second copy of the period kept (diversity,
    /// [`Self::offer`]) that differs from the first, both are decoded here ([`check_pair`]) and
    /// the better one plays; a tie goes to the preferred branch's copy ([`Self::set_preferred`]).
    pub fn take_finish(&mut self, input: &CheckIn, chk: &CheckOut, decoder: &mut dyn Decoder, out: &mut MixBlock) -> Outcome {
        // Diversity: with the other branch's copy of the period here, both copies are decoded
        // and the better one plays (`check_pair`), whatever the first one's check said;
        // identical copies are one copy, and `chk` stands.
        let need = self.plan.bytes();
        let alt = self.take_alt(input.period);
        let outcome = match alt {
            // (a truncated second copy has nothing to add)
            Some((b_in, b_branch)) if (b_in.len as usize) >= need && ((input.len as usize) < need || input.block[..need] != b_in.block[..need]) => {
                // the tie to the preferred branch: the second copy's when it is that branch's
                // and the first is not
                let tb = self.taken_branch[input.period as usize % ALT_DEPTH];
                let a_branch = if tb.0 == input.period { tb.1 } else { b_branch };
                let tie_to_b = b_branch == self.preferred && a_branch != self.preferred;
                let c0 = cyc();
                let pc = check_pair_tie(&self.plan, self.mix, &self.key, input, Some(chk), &b_in, tie_to_b);
                let dc = cyc().wrapping_sub(c0);
                PAIR_PROBE[0].fetch_add(dc, core::sync::atomic::Ordering::Relaxed);
                PAIR_PROBE[1].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                PAIR_PROBE[2].fetch_max(dc, core::sync::atomic::Ordering::Relaxed);
                self.stats.paired += 1;
                self.stats.paired_tags += pc.tags as u32;
                if pc.tie {
                    self.stats.ties += 1;
                    self.stats.tie_played[(if pc.second { b_branch } else { a_branch } & 1) as usize] += 1;
                }
                if pc.second {
                    if pc.tie {
                        self.stats.tie_seconds += 1;
                    } else {
                        self.stats.alternates += 1;
                    }
                    self.take_end(&b_in, &pc.out, decoder, out)
                } else {
                    self.take_end(input, &pc.out, decoder, out)
                }
            }
            _ => self.take_end(input, chk, decoder, out),
        };
        self.apply_listen(out);
        outcome
    }
    /// What `check_block` needs besides the block: the plan, our mix and the key, with a
    /// number that changes whenever they may have (another receiver, another key).
    pub fn check_context(&self) -> (u32, BlockPlan, usize, &StreamKey) {
        (self.ctx_gen, self.plan, self.mix, &self.key)
    }

    /// The decrypted block names another plan: does its tag verify under
    /// that plan?  Returns the descriptor if so.
    fn foreign_plan_authenticated(&self, block: &[u8; MAX_BLOCK_BYTES]) -> Option<u8> {
        let desc = block[0];
        // only a generation the beacon described: one we cannot resolve is just a bad tag
        if desc & 0x30 != 0 {
            return None;
        }
        let plan = self.entry(desc >> 6)?.plan().ok()?;
        if self.len < plan.bytes() {
            return None;
        }
        let tag = peek_bits(block, plan.tag_start, BLOCK_TAG_BITS) as u8;
        let mut scratch = [0u8; TAG_SCRATCH];
        let tl = gather_tag_input(&plan, block, &mut scratch);
        (self.key.tag8(self.period, &scratch[..tl]) == tag).then_some(desc)
    }

    /// Bookkeeping for a block that failed under our plan while naming
    /// another: `Some(outcome)` when it is time to report a plan change.
    fn note_foreign(&mut self, raw: &[u8; MAX_BLOCK_BYTES], decoder: &mut dyn Decoder, out: &mut MixBlock) -> Option<Outcome> {
        match self.foreign_plan_authenticated(raw) {
            Some(desc) => {
                self.mismatch_run += 1;
                self.stats.mismatched += 1;
                if self.mismatch_run >= MISMATCH_RUN {
                    self.observed = Some(desc);
                    self.conceal_all(decoder, out);
                    return Some(Outcome::PlanMismatch);
                }
                None
            }
            None => {
                self.mismatch_run = 0;
                None
            }
        }
    }

    /// A control period (beacon or labels chunk): conceal it without counting it as lost.
    /// A period that is not part of the audio at all (control, or the PHY's
    /// own): nothing is decoded or concealed, the period just passes.
    pub fn drop_period(&mut self, period: u32) {
        self.period = period;
        self.pop(period);
        self.stats.control += 1;
    }
    pub fn skip(&mut self, period: u32, decoder: &mut dyn Decoder, out: &mut MixBlock) {
        self.period = period;
        self.pop(period);
        self.stats.control += 1;
        self.conceal_all(decoder, out);
        self.apply_listen(out);
    }

    pub fn key(&self) -> &StreamKey {
        &self.key
    }
    pub fn mix(&self) -> usize {
        self.mix
    }
    /// Replace the key (a beacon named a different key or salt).
    /// Make `period`'s keystream now, if its slot does not hold it: called for the next period
    /// as a block lands, so the next block's first group is not unmasked behind a keystream
    /// (ChaCha20, ~10 us on the Pico 2 pack).  It takes the slot of the period four back,
    /// which a late check of that one makes again if it needs it.
    pub fn prefetch_keystream(&self, period: u32) {
        let cache = &self.ks[period as usize % STATE_SLOTS];
        if !matches!(cache.get(), Some((p, _)) if p == period) {
            let mut ks = [0u8; MAX_BLOCK_BYTES];
            self.key.xor_keystream(period, &mut ks);
            cache.set(Some((period, ks)));
        }
    }
    /// `buf` (at most a block) unmasked with `period`'s keystream, made once per period.
    fn unmask(&self, period: u32, buf: &mut [u8]) {
        Self::unmask_with(&self.ks[period as usize % STATE_SLOTS], &self.key, period, buf);
    }
    fn unmask_with(cache: &core::cell::Cell<Option<(u32, [u8; MAX_BLOCK_BYTES])>>, key: &StreamKey, period: u32, buf: &mut [u8]) {
        let ks = match cache.get() {
            Some((p, ks)) if p == period => ks,
            _ => {
                KS_ON_DEMAND.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                let mut ks = [0u8; MAX_BLOCK_BYTES];
                key.xor_keystream(period, &mut ks);
                cache.set(Some((period, ks)));
                ks
            }
        };
        for (b, k) in buf.iter_mut().zip(ks.iter()) {
            *b ^= k;
        }
    }
    pub fn set_key(&mut self, key: StreamKey) {
        self.key = key;
        for k in self.ks.iter() {
            k.set(None);
        }
        self.ctx_gen = next_ctx_gen();
        self.armed = true;
        self.last_ok = None;
    }

    fn conceal_all(&mut self, decoder: &mut dyn Decoder, out: &mut MixBlock) {
        for g in 0..GROUPS_PER_BLOCK {
            decoder.conceal(&mut out.left[g], &mut out.right[g]);
        }
        self.stats.concealed_groups += GROUPS_PER_BLOCK as u32;
    }

    /// The taken block's rest, after its check (`check_block`, on this core or another):
    /// the outcome, the receiver's state, and our mix's groups into `decoder`.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")] // runs from RAM: the XIP cache cost this path ~2× live (2026-09-14)
    fn take_end(&mut self, input: &CheckIn, chk: &CheckOut, decoder: &mut dyn Decoder, out: &mut MixBlock) -> Outcome {
        self.period = input.period;
        self.len = input.len as usize;
        if self.len < self.plan.bytes() {
            // Truncated by the PHY: nothing trustworthy to decode.
            self.stats.last_uncorrectable[self.stats.uncorrectable as usize % 8] = ((self.period % 750) as u16, self.len.min(255) as u8, 0xFF);
            self.stats.uncorrectable += 1;
            self.conceal_all(decoder, out);
            return Outcome::Uncorrectable;
        }
        if self.blocked {
            // muted (MP6): a block naming an entry we know may still announce the rebuild
            if input.block[0] & 0xF0 != self.plan.desc_base() {
                if let Some(o) = self.note_foreign(&input.block, decoder, out) {
                    return o;
                }
            }
            self.stats.muted += 1;
            self.conceal_all(decoder, out);
            return Outcome::Muted;
        }
        let m = self.plan.mixes[self.mix];
        let mut good = [true; GROUPS_PER_BLOCK];
        // a block naming another plan is checked under that plan as it came, before our
        // plan's codes have "corrected" it (they would scramble a foreign layout's bits)
        let raw_mismatch = input.block[0] & 0xF0 != self.plan.desc_base();
        let raw = if raw_mismatch { Some(input.block) } else { None };
        self.block = chk.block;
        self.stats.corrected_bits += chk.corrected_all;
        let corrected = chk.corrected_mine;
        if let Some(mix) = chk.uncorrectable {
            // A foreign plan's block fails our code too: see whether it authenticates
            // under its own plan.
            if let Some(raw) = &raw {
                if let Some(o) = self.note_foreign(raw, decoder, out) {
                    return o;
                }
            }
            self.armed = true;
            self.stats.last_uncorrectable[self.stats.uncorrectable as usize % 8] = ((self.period % 750) as u16, self.len.min(255) as u8, mix);
            self.stats.uncorrectable += 1;
            self.conceal_all(decoder, out);
            return Outcome::Uncorrectable;
        }
        let c3 = cyc();
        if self.plan.is_pcm() && chk.erased != 0 {
            // `pcm`: one codeword lost, the other decoded.  Its samples play, the lost one's are
            // filled, unless the receiver is re-arming; the tag cannot be checked (it covers the
            // lost samples), so this block neither passes nor fails it.
            let desc_ok = self.block[0] & 0xF0 == self.plan.desc_base();
            if !desc_ok || self.armed {
                if !desc_ok {
                    if let Some(raw) = &raw {
                        if let Some(o) = self.note_foreign(raw, decoder, out) {
                            return o;
                        }
                    }
                    self.armed = true;
                    self.stats.uncorrectable += 1;
                    self.conceal_all(decoder, out);
                    return Outcome::Uncorrectable;
                }
                self.stats.rearmed += 1;
                self.conceal_all(decoder, out);
                return Outcome::Rearmed;
            }
            let mask = pcm::erased_samples(chk.erased);
            self.decode_pcm(decoder, out, mask);
            self.stats.erased_samples += mask.count_ones();
            probe_add(3, cyc().wrapping_sub(c3));
            probe_add(4, 1);
            return Outcome::Decoded { corrected, concealed: 0 };
        }
        if !chk.tag_ok {
            if let Some(raw) = &raw {
                if let Some(o) = self.note_foreign(raw, decoder, out) {
                    return o;
                }
            }
            self.armed = true;
            self.stats.bad_tag += 1;
            self.conceal_all(decoder, out);
            return Outcome::BadTag;
        }
        // The tag passed with another generation's descriptor.  With every bit under the one
        // codeword two profiles can share a block layout (`standard` and `clear` since
        // `OneCodeword::FillAll`, `docs/link/detect_all.md`), and then the tag (over the
        // descriptor as received) verifies for that generation's blocks under our plan too: the
        // block is that generation's, not a 1-in-256 collision.  Never decode it with our
        // codec; see whether it authenticates under its own plan, as for a failed block.
        if self.block[0] & 0xF0 != self.plan.desc_base() {
            if let Some(raw) = &raw {
                if let Some(o) = self.note_foreign(raw, decoder, out) {
                    return o;
                }
            }
            self.armed = true;
            self.stats.bad_tag += 1;
            self.conceal_all(decoder, out);
            return Outcome::BadTag;
        }
        self.mismatch_run = 0;
        if self.armed {
            self.armed = false;
            self.stats.rearmed += 1;
            self.conceal_all(decoder, out);
            return Outcome::Rearmed;
        }
        if self.plan.is_pcm() {
            self.decode_pcm(decoder, out, 0);
            probe_add(3, cyc().wrapping_sub(c3));
            probe_add(4, 1);
            self.last_ok = Some(self.period);
            return Outcome::Decoded { corrected, concealed: 0 };
        }
        let mut groups = [0u128; GROUPS_PER_BLOCK];
        for (g, v) in groups.iter_mut().enumerate() {
            let p = read_bits64(&self.block, m.prot_at(g), m.prot_bits);
            let r = if m.rest_bits > 0 {
                read_bits64(&self.block, m.rest_at(g), m.rest_bits)
            } else {
                0
            };
            *v = join_group(p, r, m.bits_per_group, m.protected) as u128;
        }
        if self.plan.detect_only() {
            for g in 0..GROUPS_PER_BLOCK {
                let (e, o) = group_parity(groups[g], m.bits_per_group);
                let pe = get_bit(&self.block, m.detect_at(g) as usize);
                let po = get_bit(&self.block, m.detect_at(g) as usize + 1);
                good[g] = e == pe && o == po;
            }
        }
        let desc = self.block[0];
        // The tag covers the descriptor, so a foreign descriptor here is a
        // 1-in-256 collision: treat it as a hit and skip the side info.
        let desc_ok = desc & 0xF0 == self.plan.desc_base();
        if desc_ok && self.mix < 2 {
            decoder.apply_side_info((desc >> (2 - 2 * self.mix as u8)) & 3);
        } else if desc_ok && m.side_bits > 0 {
            decoder.apply_side_info(peek_bits(&self.block, m.side_start, m.side_bits) as u8);
        }
        if m.resync_bits > 0 {
            decoder.apply_resync(self.period, peek_bits(&self.block, m.resync_start, m.resync_bits));
        }
        let mut concealed = 0u8;
        for g in 0..GROUPS_PER_BLOCK {
            if good[g] {
                decoder.decode(
                    GroupBits {
                        bits: groups[g],
                        len: m.bits_per_group as u8,
                    },
                    &mut out.left[g],
                    &mut out.right[g],
                );
            } else {
                decoder.conceal(&mut out.left[g], &mut out.right[g]);
                concealed += 1;
            }
        }
        self.stats.concealed_groups += concealed as u32;
        probe_add(3, cyc().wrapping_sub(c3));
        probe_add(4, 1);
        self.last_ok = Some(self.period);
        Outcome::Decoded {
            corrected,
            concealed,
        }
    }

    fn apply_listen(&self, out: &mut MixBlock) {
        apply_listen(self.effective_listen(), out)
    }

    /// A checked `pcm` block's groups into `decoder`, then the samples in `erased` filled.
    fn decode_pcm(&mut self, decoder: &mut dyn Decoder, out: &mut MixBlock, erased: u16) {
        let m = self.plan.mixes[0];
        for g in 0..GROUPS_PER_BLOCK {
            let bits = read_bits(&self.block, m.group_start[g], m.bits_per_group);
            decoder.decode(GroupBits { bits, len: m.bits_per_group as u8 }, &mut out.left[g], &mut out.right[g]);
        }
        if erased != 0 {
            decoder.erase_samples(erased);
            conceal_samples(out, erased);
        }
    }
}

/// Keep `flip_bit` reachable for tests and tools that inject errors.
pub fn inject_bit_error(block: &mut [u8], bit: usize) {
    flip_bit(block, bit);
}
/// Detection parity helper re-export for tools.
pub fn block_parity(block: &[u8], start: usize, n: usize) -> bool {
    parity(block, start, n)
}

#[cfg(test)]
mod tests {
    /// The Si4463 carrier's slot: 39 bytes behind the 8-bit sync word since 2026-10-25 (38 behind
    /// the 16-bit one before).
    const SLOT_1M: usize = osrf_link_mode::radio::SI4463_DUAL_1M.block_payload_bytes;

    /// The windowed bit movers against the bit-at-a-time definitions they
    /// replaced, at every alignment and length that occurs in a block.
    #[test]
    fn bit_helpers_match_the_bit_loops() {
        fn set(b: &mut [u8], i: usize, v: bool) {
            osrf_fec::set_bit(b, i, v)
        }
        fn get(b: &[u8], i: usize) -> bool {
            osrf_fec::get_bit(b, i)
        }
        let mut seed = 0x1234_5678u32;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for _ in 0..2000 {
            let mut src = [0u8; 48];
            for b in src.iter_mut() {
                *b = rnd() as u8;
            }
            let len = rnd() % 70;
            let soff = rnd() % (48 * 8 - 70);
            let doff = rnd() % (48 * 8 - 70);
            // copy_bits
            let mut a = [0u8; 48];
            let mut b = [0u8; 48];
            for x in a.iter_mut() {
                *x = rnd() as u8;
            }
            b.copy_from_slice(&a);
            copy_bits(&mut a, doff, &src, soff, len);
            for i in 0..len {
                set(&mut b, (doff + i) as usize, get(&src, (soff + i) as usize));
            }
            assert_eq!(a, b, "copy_bits len {len} soff {soff} doff {doff}");
            // read_bits / write_bits
            let v = read_bits(&src, soff, len);
            let mut r = 0u128;
            for i in 0..len {
                r = (r << 1) | get(&src, (soff + i) as usize) as u128;
            }
            assert_eq!(v, r, "read_bits len {len} soff {soff}");
            let mut c = a;
            let mut d = a;
            write_bits(&mut c, doff, v, len);
            for i in 0..len {
                set(&mut d, (doff + i) as usize, (v >> (len - 1 - i)) & 1 == 1);
            }
            assert_eq!(c, d, "write_bits len {len} doff {doff}");
            // group_parity
            let (e, o) = group_parity(read_bits(&src, soff, len), len);
            let (mut re, mut ro) = (false, false);
            for i in 0..len {
                let bit = get(&src, (soff + i) as usize);
                if i & 1 == 0 {
                    re ^= bit;
                } else {
                    ro ^= bit;
                }
            }
            assert_eq!((e, o), (re, ro), "group_parity len {len} soff {soff}");
        }
    }
    extern crate std;
    use super::*;

    /// The gathers through [`BitSink`] against the same runs through [`copy_bits`]: the
    /// per-mix codeword, the tag input and the one-codeword gather, on random blocks for every
    /// plan of the shipping and lab modes.
    #[test]
    fn gathers_match_copy_bits() {
        use osrf_link_mode::lab;
        let mut rng = Lcg(606);
        let shipping: [&LinkMode; 8] = [&STANDARD, &CLEAR, &RANGE, &DIRECT, &LOW_LATENCY, &osrf_link_mode::HIGH_QUALITY, &osrf_link_mode::MAX_QUALITY, &osrf_link_mode::PCM];
        let mut plans = 0;
        for mode in shipping.iter().chain(lab::ALL.iter()) {
            for l in layouts::ALL.iter().chain(layouts::WIDE.iter()) {
                let Ok(plan) = BlockPlan::new(mode, l) else { continue };
                plans += 1;
                for _ in 0..50 {
                    let mut block = [0u8; MAX_BLOCK_BYTES];
                    for b in block.iter_mut() {
                        *b = rng.next() as u8;
                    }
                    // (the per-mix codeword is gathered for a mix with its own code)
                    for mix in (0..plan.n_mixes).filter(|&m| plan.mixes[m].code.is_some()) {
                        let m = &plan.mixes[mix];
                        let (mut want, mut got) = ([0u8; 32], [0u8; 32]);
                        copy_bits(&mut want, 0, &block, 0, BLOCK_DESC_BITS);
                        copy_bits(&mut want, BLOCK_DESC_BITS, &block, plan.tag_start, BLOCK_TAG_BITS);
                        let mut o = BLOCK_DESC_BITS + BLOCK_TAG_BITS;
                        for g in 0..GROUPS_PER_BLOCK {
                            copy_bits(&mut want, o, &block, m.prot_at(g), m.prot_bits);
                            o += m.prot_bits;
                        }
                        copy_bits(&mut want, o, &block, m.field_start(), m.field_bits());
                        o += m.field_bits();
                        copy_bits(&mut want, o, &block, m.parity_start, m.parity_bits);
                        gather(&plan, mix, &block, &mut got);
                        assert_eq!(got, want, "{} {l:?} mix {mix}", mode.name);
                    }
                    if !plan.is_pcm() {
                        let (mut want, mut got) = ([0u8; TAG_SCRATCH], [0u8; TAG_SCRATCH]);
                        let mut o = 0u32;
                        copy_bits(&mut want, 0, &block, 0, BLOCK_DESC_BITS);
                        o += BLOCK_DESC_BITS;
                        for mix in 0..plan.n_mixes {
                            let m = &plan.mixes[mix];
                            for g in 0..GROUPS_PER_BLOCK {
                                if plan.detect_only() {
                                    copy_bits(&mut want, o, &block, m.detect_at(g), DETECT_PARITY_BITS);
                                    o += DETECT_PARITY_BITS;
                                } else {
                                    copy_bits(&mut want, o, &block, m.prot_at(g), m.prot_bits);
                                    o += m.prot_bits;
                                }
                            }
                            copy_bits(&mut want, o, &block, m.field_start(), m.field_bits());
                            o += m.field_bits();
                        }
                        let n = gather_tag_input(&plan, &block, &mut got);
                        assert_eq!((n, got), ((o as usize).div_ceil(8), want), "{} {l:?} tag input", mode.name);
                    }
                    if let Some(one) = plan.one() {
                        let (mut want, mut got) = ([0u8; one::CW_BYTES], [0u8; one::CW_BYTES]);
                        copy_bits(&mut want, 0, &block, 0, BLOCK_DESC_BITS);
                        copy_bits(&mut want, BLOCK_DESC_BITS, &block, plan.tag_start, BLOCK_TAG_BITS);
                        let mut o = BLOCK_DESC_BITS + BLOCK_TAG_BITS;
                        for mix in 0..plan.n_mixes {
                            let m = &plan.mixes[mix];
                            for g in 0..GROUPS_PER_BLOCK {
                                copy_bits(&mut want, o, &block, m.prot_at(g), m.prot_bits);
                                o += m.prot_bits;
                            }
                            copy_bits(&mut want, o, &block, m.field_start(), m.field_bits());
                            o += m.field_bits();
                        }
                        copy_bits(&mut want, o, &block, one.start, one.parity_bits());
                        one::gather(&plan, &block, &mut got);
                        assert_eq!(got, want, "{} {l:?} one codeword", mode.name);
                    }
                }
            }
        }
        assert!(plans > 20, "{plans}");
    }

    /// [`copy_bits`] against the 32-bit peek / poke loop it replaced, on random runs at every
    /// alignment, within the source and running past its end.
    #[test]
    fn copy_bits_matches_the_peek_poke_loop() {
        fn reference(dst: &mut [u8], doff: u32, src: &[u8], soff: u32, len: u32) {
            let mut done = 0;
            while done < len {
                let n = (len - done).min(32);
                let v = peek_bits(src, soff + done, n);
                poke_bits(dst, doff + done, v, n);
                done += n;
            }
        }
        let mut x = 0x9E37_79B9u32;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        for trial in 0..200_000 {
            let mut src = [0u8; 24];
            let mut dst = [0u8; 24];
            for b in src.iter_mut().chain(dst.iter_mut()) {
                *b = next() as u8;
            }
            let slen = 8 + (next() % 17) as usize;
            let len = next() % 100;
            let soff = next() % (slen as u32 * 8 + 16);
            let doff = next() % (24 * 8 - len.max(1) + 1);
            let (mut a, mut b) = (dst, dst);
            reference(&mut a, doff, &src[..slen], soff, len);
            copy_bits(&mut b, doff, &src[..slen], soff, len);
            assert_eq!(a, b, "trial {trial} doff {doff} soff {soff} len {len} slen {slen}");
        }
    }
    use osrf_codec::fullband::FullbandAdpcm;
    use osrf_codec::sbadpcm::SubbandAdpcm;
    use osrf_link_mode::{Codec, LinkMode, ALL, CLEAR, DIRECT, LOW_LATENCY, RANGE, STANDARD};
    use std::boxed::Box;
    use std::vec::Vec;

    trait Both: Encoder + Decoder {}
    impl<T: Encoder + Decoder> Both for T {}

    fn make(c: Codec) -> Box<dyn Both> {
        match c {
            Codec::Subband(cfg) => Box::new(SubbandAdpcm::new(*cfg)),
            Codec::Fullband(cfg) => Box::new(FullbandAdpcm::new(*cfg)),
            Codec::Pcm(cfg) => Box::new(osrf_codec::pcm::PcmLink::new(*cfg)),
        }
    }

    /// D49 S2b: a block decoded a group at a time as its prefix arrives, then checked whole
    /// (and, if the check changed a group, decoded again from a copy of the decoder taken at
    /// the block's start) ends every block in the same state, with the same output, as the
    /// block decoded whole; with a corrected bit in an early group every seventh block too, and
    /// through a lost block every 80 (the blocks after it carry the resync field the decoder
    /// must apply before their first group, streamed or not).
    fn streamed_matches_whole<T: Encoder + Decoder + osrf_codec::fx::DecoderSnapshot>(mode: &'static LinkMode, mk: impl Fn() -> T, flip: bool) {
        streamed_matches_whole_on(mode, &DUAL_STEREO, 0, |_| mk(), flip)
    }
    /// [`streamed_matches_whole`] for mix `mix` of `layout` (each mix on `mk`'s codec for its
    /// width).
    fn streamed_matches_whole_on<T: Encoder + Decoder + osrf_codec::fx::DecoderSnapshot>(
        mode: &'static LinkMode,
        layout: &'static [Width],
        mix: usize,
        mk: impl Fn(Width) -> T,
        flip: bool,
    ) {
        let plan = BlockPlan::new(mode, layout).unwrap();
        let mut encs: Vec<T> = layout.iter().map(|&w| mk(w)).collect();
        let (mut dec_ref, mut dec_s) = (mk(layout[mix]), mk(layout[mix]));
        let mut saved = mk(layout[mix]).save_decoder();
        let mut tx = Transmitter::new(plan, open_key());
        let mut rx_ref = Receiver::new(plan, open_key(), mix, Listen::Stereo);
        let mut rx_s = Receiver::new(plan, open_key(), mix, Listen::Stereo);
        let (mut streamed, mut redone) = (0, 0);
        // what arrives: the 1 Mb/s slot's 38 bytes, or a longer plan's own; handed up in
        // steps of 64 bits from 72, then whole (72, 136, 200, 264, 304 on the 38-byte slot)
        let whole = plan.bytes().max(SLOT_1M);
        let mut steps: Vec<u32> = (0u32..).map(|i| 72 + 64 * i).take_while(|&b| b < whole as u32 * 8).collect();
        steps.push(whole as u32 * 8);
        for k in 0..400u32 {
            let audio: Vec<MixBlock> = (0..layout.len()).map(|i| tone_block(k as usize + 7 * i, if i == 0 { 0.3 } else { 0.2 })).collect();
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| e as &mut dyn Encoder).collect();
            tx.encode_block(k, &mut er, &audio, &mut buf);
            if flip && k % 7 == 3 {
                let at = plan.mixes[mix].prot_at(1) + 2;
                buf[at as usize / 8] ^= 0x80 >> (at % 8);
            }
            let (mut out_ref, mut out_s) = (MixBlock::SILENCE, MixBlock::SILENCE);
            let lost = k % 80 == 40;
            if !lost {
                assert!(rx_ref.offer(k, &buf[..whole]));
            }
            rx_ref.take(k, &mut dec_ref, &mut out_ref);
            // the prefix in steps as a reader would hand it up
            let mut from = 0;
            let mut spec = DecodeJob::new(Listen::Stereo);
            for bits in if lost { [0u32; 0].as_slice() } else { steps.as_slice() } {
                let bits = *bits;
                let mut job = DecodeJob::new(Listen::Stereo);
                let Some(end) = rx_s.speculate(k, &buf[..bits as usize / 8], bits, from, &mut job) else { break };
                if end > from {
                    if job.snapshot {
                        dec_s.save_decoder_into(&mut saved);
                        spec.side_info = job.side_info;
                        spec.resync = job.resync;
                    }
                    job.replay(&mut dec_s, &mut out_s);
                    spec.groups[from..end].copy_from_slice(&job.groups[from..end]);
                    from = end;
                }
            }
            if !lost {
                assert!(rx_s.offer(k, &buf[..whole]));
            }
            let mut full = DecodeJob::new(Listen::Stereo);
            let mut scratch = MixBlock::SILENCE;
            rx_s.take(k, &mut full, &mut scratch);
            if from > 0 {
                streamed += 1;
                if full.same_as(&spec, from) {
                    full.first = from as u8;
                } else {
                    redone += 1;
                    dec_s.restore_decoder(&saved);
                }
            }
            full.replay(&mut dec_s, &mut out_s);
            assert_eq!(out_s.left, out_ref.left, "{} {layout:?} mix {mix} block {k}", mode.name);
            assert_eq!(out_s.right, out_ref.right, "{} {layout:?} mix {mix} block {k}", mode.name);
        }
        assert!(streamed > 390, "{}: {streamed} streamed", mode.name);
        if flip {
            assert!(redone >= 50, "{}: {redone} redone", mode.name);
        } else {
            assert_eq!(redone, 0, "{}", mode.name);
        }
    }

    #[test]
    fn streamed_decode_matches_whole_block_decode() {
        use osrf_codec::fx::{FullbandAdpcmFx, SubbandAdpcmFx};
        let Codec::Fullband(fb) = DIRECT.codec(Width::Stereo) else { panic!() };
        let Codec::Subband(sb) = STANDARD.codec(Width::Stereo) else { panic!() };
        let Codec::Subband(sbm) = STANDARD.codec(Width::Mono) else { panic!() };
        for flip in [false, true] {
            streamed_matches_whole(&DIRECT, || FullbandAdpcmFx::new(*fb), flip);
            streamed_matches_whole(&STANDARD, || SubbandAdpcmFx::new(*sb), flip);
            // EXPERIMENTAL ~2 Mb/s layouts (`air-2m-quad`): the last mix, whose side info (on
            // the stereo layout) comes from its own field, not the descriptor
            streamed_matches_whole_on(&STANDARD, &QUAD_STEREO, 3, |_| SubbandAdpcmFx::new(*sb), flip);
            streamed_matches_whole_on(&STANDARD, &OCT_MONO, 7, |_| SubbandAdpcmFx::new(*sbm), flip);
        }
        // a mixed row: every mix on its own width's codec, the stereo one past the descriptor's
        // positions (`[M, M, S]`) and a mono one between stereo ones (`[S, M, M, S, S]`)
        let by_width = |w: Width| SubbandAdpcmFx::new(if w == Width::Stereo { *sb } else { *sbm });
        for flip in [false, true] {
            streamed_matches_whole_on(&STANDARD, &MMS, 2, by_width, flip);
            streamed_matches_whole_on(&STANDARD, &SMMSS, 1, by_width, flip);
            streamed_matches_whole_on(&STANDARD, &SMMSS, 4, by_width, flip);
        }
    }

    /// `standard`'s resync field is inside the mix's BCH codeword and under the tag: a hit on
    /// it is corrected (it moves the decoder's steps in every block since 2026-10-11).
    #[test]
    fn a_hit_on_the_resync_field_is_corrected() {
        let plan = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
        assert!(plan.mixes[0].resync_bits > 0);
        let mut encs: Vec<Box<dyn Both>> = (0..2).map(|_| make(STANDARD.codec(Width::Stereo))).collect();
        let mut tx = Transmitter::new(plan, open_key());
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let mut sent_rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        for k in 0..40u32 {
            let audio = [tone_block(k as usize, 0.3), tone_block(k as usize + 7, 0.2)];
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
            let n = tx.encode_block(k, &mut er, &audio, &mut buf);
            let mut hit = buf;
            if k >= 2 {
                // one field bit of mix 0 or mix 1, by turns
                let m = plan.mixes[(k % 2) as usize];
                flip_bit(&mut hit, (m.resync_start + k % m.resync_bits) as usize);
            }
            assert!(rx.offer(k, &hit[..n]));
            assert!(sent_rx.offer(k, &buf[..n]));
            let (mut job, mut want) = (DecodeJob::new(Listen::Stereo), DecodeJob::new(Listen::Stereo));
            let mut scratch = MixBlock::SILENCE;
            let o = rx.take(k, &mut job, &mut scratch);
            sent_rx.take(k, &mut want, &mut scratch);
            assert!(matches!(o, Outcome::Decoded { .. }), "block {k}: {o:?}");
            assert_eq!(job.resync, want.resync, "block {k}");
            assert!(job.resync.is_some());
        }
    }

    /// Detect-only modes: speculation hands out the groups before the first one failing its
    /// parity and stops there (the codec's concealment is silence; the take marks the block
    /// lost and the output concealment fills it from that group on).
    #[test]
    fn speculation_stops_at_a_group_failing_its_parity() {
        let plan = BlockPlan::new(&LOW_LATENCY, &DUAL_STEREO).unwrap();
        let mut encs: Vec<Box<dyn Both>> = (0..2).map(|_| make(LOW_LATENCY.codec(Width::Stereo))).collect();
        let mut tx = Transmitter::new(plan, open_key());
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        for k in 0..3u32 {
            let audio = [tone_block(k as usize, 0.3), tone_block(k as usize + 7, 0.2)];
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
            let n = tx.encode_block(k, &mut er, &audio, &mut buf);
            if k == 2 {
                let at = plan.mixes[0].group_start[2] + 3;
                buf[at as usize / 8] ^= 0x80 >> (at % 8);
                let mut job = DecodeJob::new(Listen::Stereo);
                let end = rx.speculate(k, &buf[..n], n as u32 * 8, 0, &mut job);
                assert_eq!(end, Some(2));
                assert!(job.groups[..2].iter().all(|g| g.is_some()));
                assert_eq!(rx.speculate(k, &buf[..n], n as u32 * 8, 2, &mut job), Some(2));
            }
            assert!(rx.offer(k, &buf[..n]));
            let mut out = MixBlock::SILENCE;
            let mut dec = DecodeJob::new(Listen::Stereo);
            let o = rx.take(k, &mut dec, &mut out);
            if k == 2 {
                assert_eq!(o, Outcome::Decoded { corrected: 0, concealed: 1 });
            }
        }
    }

    /// A take recorded as a [`DecodeJob`] and replayed (the pipelined pack) decodes as the take
    /// straight into the decoder, through lost blocks too: the job carries the resync field.
    /// Before 2026-10-11 it did not, and the two parted at the first block after a loss.
    #[test]
    fn decode_job_replay_matches_a_direct_take() {
        use osrf_codec::fx::SubbandAdpcmFx;
        let Codec::Subband(sb) = STANDARD.codec(Width::Stereo) else { panic!() };
        let plan = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
        let mut encs = [SubbandAdpcmFx::new(*sb), SubbandAdpcmFx::new(*sb)];
        let (mut dec_ref, mut dec) = (SubbandAdpcmFx::new(*sb), SubbandAdpcmFx::new(*sb));
        let mut tx = Transmitter::new(plan, open_key());
        let mut rx_ref = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let mut with_field = 0;
        for k in 0..600u32 {
            let audio = [tone_block(k as usize, 0.3), tone_block(k as usize + 7, 0.2)];
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            let [e0, e1] = &mut encs;
            let mut er: [&mut dyn Encoder; 2] = [e0, e1];
            tx.encode_block(k, &mut er, &audio, &mut buf);
            // a 5-block fade every 100 blocks
            if k % 100 >= 5 {
                assert!(rx_ref.offer(k, &buf[..plan.bytes()]));
                assert!(rx.offer(k, &buf[..plan.bytes()]));
            }
            let (mut out_ref, mut out) = (MixBlock::SILENCE, MixBlock::SILENCE);
            rx_ref.take(k, &mut dec_ref, &mut out_ref);
            let mut job = DecodeJob::new(Listen::Stereo);
            let mut scratch = MixBlock::SILENCE;
            rx.take(k, &mut job, &mut scratch);
            with_field += job.resync.is_some() as u32;
            job.replay(&mut dec, &mut out);
            assert_eq!((out.left, out.right), (out_ref.left, out_ref.right), "block {k}");
        }
        assert!(with_field > 500, "{with_field} jobs carried a resync field");
    }

    /// The descriptor's side info (the adaptive-stereo domain) through the transport: a
    /// decoder that tracked its encoder must decode every block as one fed the groups (and
    /// each block's resync field) alone.
    /// Material panned hard to one side and then the other makes the encoder switch domain.
    #[test]
    fn side_info_keeps_a_tracking_decoder_bit_exact() {
        use osrf_codec::fx::SubbandAdpcmFx;
        let Codec::Subband(sb) = STANDARD.codec(Width::Stereo) else { panic!() };
        let plan = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
        let mut encs = [SubbandAdpcmFx::new(*sb), SubbandAdpcmFx::new(*sb)];
        let mut enc_ref = SubbandAdpcmFx::new(*sb);
        let mut dec_ref = SubbandAdpcmFx::new(*sb);
        let mut dec = SubbandAdpcmFx::new(*sb);
        let mut tx = Transmitter::new(plan, open_key());
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let (mut bad, mut first_bad) = (0, None);
        for k in 0..3000u32 {
            // ~0.33 s on the left, then ~0.33 s on the right
            let mut audio = [tone_block(k as usize, 0.3), tone_block(k as usize + 7, 0.2)];
            let left_side = (k / 1000) % 2 == 0;
            for g in 0..GROUPS_PER_BLOCK {
                for i in 0..GROUP {
                    let v = audio[0].left[g][i];
                    audio[0].left[g][i] = if left_side { v } else { v / 64 };
                    audio[0].right[g][i] = if left_side { v / 64 } else { v };
                }
            }
            let mut out_ref = MixBlock::SILENCE;
            // the reference pair gets the resync field too: since 2026-10-11 it moves both
            // ends' steps in every block
            let field = enc_ref.resync_field(k);
            dec_ref.apply_resync(k, field);
            for g in 0..GROUPS_PER_BLOCK {
                let bits = enc_ref.encode(&audio[0].left[g], &audio[0].right[g]);
                dec_ref.decode(bits, &mut out_ref.left[g], &mut out_ref.right[g]);
            }
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            let [e0, e1] = &mut encs;
            let mut er: [&mut dyn Encoder; 2] = [e0, e1];
            tx.encode_block(k, &mut er, &audio, &mut buf);
            let mut out = MixBlock::SILENCE;
            assert!(rx.offer(k, &buf[..plan.bytes()]));
            rx.take(k, &mut dec, &mut out);
            if k > 0 && (out.left != out_ref.left || out.right != out_ref.right) {
                bad += 1;
                first_bad.get_or_insert(k);
            }
        }
        assert!(encs[0].stereo_switches() > 0, "the material never switched the stereo domain");
        assert_eq!(bad, 0, "{bad} blocks decoded differently through the transport (first {first_bad:?}); {} domain switches", encs[0].stereo_switches());
    }

    /// D49 S3: a block written a group at a time hands out bytes as final that the whole block
    /// never changes, the first of them after group 0, in every mode and layout.
    #[test]
    fn group_writer_bytes_are_final_when_handed_out() {
        for mode in ALL {
            for layout in osrf_link_mode::layouts::ALL.iter().chain(osrf_link_mode::layouts::WIDE.iter()) {
                let Ok(plan) = BlockPlan::new(mode, layout) else { continue };
                let mut encs: Vec<Box<dyn Both>> = (0..plan.n_mixes).map(|i| make(mode.codec(layout[i]))).collect();
                let mut tx = Transmitter::new(plan, open_key());
                for k in 0..50u32 {
                    let audio: Vec<MixBlock> = (0..plan.n_mixes).map(|i| tone_block(k as usize + 3 * i, 0.3)).collect();
                    let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
                    let enc = encode_groups(&mut er, &audio, plan.n_mixes, k);
                    let mut w = tx.begin_block(k, &enc.side, &enc.resync);
                    let mut handed = Vec::new();
                    for g in 0..GROUPS_PER_BLOCK {
                        let groups: [GroupBits; MAX_MIXES] = core::array::from_fn(|m| enc.groups[m][g]);
                        let r = tx.put_group(&mut w, g, &groups);
                        handed.push((r, w.air));
                    }
                    let n = tx.finish_block(&mut w);
                    assert!(handed[0].0 > 0, "{}: nothing final after group 0", mode.name);
                    for (g, (r, air)) in handed.iter().enumerate() {
                        assert_eq!(&air[..*r], &w.air[..*r], "{} block {k}: a byte handed out after group {g} changed", mode.name);
                    }
                    // and the block decodes
                    let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
                    assert!(rx.offer(k, &w.air[..n]));
                }
            }
        }
    }

    /// Golden: the rack's feed (router at its defaults) into `standard`'s encoders and the
    /// block, a group at a time and whole by turns, over full-scale triangles with clipped
    /// peaks, noise and out-of-range samples.  The hashes are the router's output and the
    /// blocks as they were before the master gain stage (`private/switch-fast` f33cd0ce): with
    /// the stage at its default, 0 dB unmuted, the rack sends the same bits.
    #[test]
    fn default_feed_sends_the_same_bits_as_before_the_master_gain() {
        use crate::input::{ChannelBlock, ChannelSource, Route, Router};
        use crate::io::MixFeed;
        use osrf_phy_api::block_on;
        struct Src(usize);
        impl ChannelSource for Src {
            type Error = ();
            fn channels(&self) -> usize {
                3
            }
            async fn read_channels(&mut self, out: &mut [ChannelBlock]) -> Result<(), ()> {
                for g in 0..GROUPS_PER_BLOCK {
                    for i in 0..GROUP {
                        // integer only, so the hashes hold on any host
                        let n = (self.0 * SAMPLES_PER_BLOCK + g * GROUP + i) as i64;
                        let tri = |p: i64, a: i64| ((n % p) * 4 * a / p - a).abs() * 2 - a;
                        let a = tri(83, 11_000_000) + tri(17, 1_500_000);
                        out[0][g][i] = a.clamp(-(1 << 23), (1 << 23) - 1) as i32;
                        let h = (n as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40;
                        out[1][g][i] = (h as i64 - (1 << 23)) as i32 / 3 + tri(1201, 3_000_000) as i32;
                        // a capture is not bound to 24 bits: the feed passes what it gets
                        out[2][g][i] = tri(29, 12_000_000) as i32;
                    }
                }
                self.0 += 1;
                Ok(())
            }
        }
        fn fnv(h: &mut u64, bytes: &[u8]) {
            for b in bytes {
                *h = (*h ^ *b as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
        // the golden was taken with `standard` on sb372rs_m168 (its codec until 2026-10-15) and
        // one codeword per mix (until one per block)
        const LEGACY: LinkMode = LinkMode {
            stereo_name: "sb372rs_m168",
            stereo: Codec::Subband(&osrf_codec::sbadpcm::presets::SB372RS_M168),
            one_codeword: None,
            stereo_shaped: None,
            ..STANDARD
        };
        let plan = BlockPlan::new(&LEGACY, &DUAL_STEREO).unwrap();
        let mut encs: Vec<Box<dyn Both>> = (0..2).map(|_| make(LEGACY.codec(Width::Stereo))).collect();
        let mut tx = Transmitter::new(plan, open_key());
        let mut routes = [Route::SILENT; MAX_MIXES];
        routes[0] = Route::stereo(0, 1);
        routes[1] = Route::stereo(2, 0);
        let mut feed = Router::new(Src(0), routes);
        let (mut hs, mut hb) = (0xcbf2_9ce4_8422_2325u64, 0xcbf2_9ce4_8422_2325u64);
        for k in 0..3000u32 {
            let mut audio = [MixBlock::SILENCE; 2];
            if k % 2 == 0 {
                block_on(feed.read_mixes(&mut audio)).unwrap();
            } else {
                for g in 0..GROUPS_PER_BLOCK {
                    block_on(feed.read_mixes_group(g, &mut audio)).unwrap();
                }
            }
            for m in &audio {
                for s in m.left.iter().chain(m.right.iter()).flatten() {
                    fnv(&mut hs, &s.to_le_bytes());
                }
            }
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
            let n = tx.encode_block(k, &mut er, &audio, &mut buf);
            fnv(&mut hb, &buf[..n]);
        }
        std::println!("golden: samples {hs:#018x} blocks {hb:#018x}");
        assert_eq!((hs, hb), (0xf3fc_01e5_69c4_bad0, 0x1442_97b7_311e_e4a7));
    }

    fn tone_block(k: usize, gain: f32) -> MixBlock {
        let mut b = MixBlock::SILENCE;
        for g in 0..GROUPS_PER_BLOCK {
            for i in 0..GROUP {
                let n = (k * SAMPLES_PER_BLOCK + g * GROUP + i) as f32;
                let t =
                    (n * 0.0577).sin() * 0.6 + (n * 0.211).sin() * 0.3 + (n * 0.013).sin() * 0.1;
                b.left[g][i] = (t * gain * 8_000_000.0) as i32;
                b.right[g][i] = ((n * 0.0577 + 1.0).sin() * 0.5 * gain * 8_000_000.0) as i32;
            }
        }
        b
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

    fn snr(refs: &[i32], outs: &[i32], delay: usize) -> f64 {
        let (mut s, mut e) = (0f64, 0f64);
        for i in 0..refs.len() - delay {
            let x = refs[i] as f64;
            let y = outs[i + delay] as f64;
            s += x * x;
            e += (x - y) * (x - y);
        }
        10.0 * (s / e.max(1e-9)).log10()
    }

    /// Run `blocks` blocks of every mode × layout through pack/unpack with
    /// an error injector; returns SNR of mix `mix`'s left channel.
    fn run(
        mode: &'static LinkMode,
        layout: &'static [Width],
        mix: usize,
        blocks: usize,
        mut damage: impl FnMut(&mut [u8], usize, &mut Lcg) -> bool,
    ) -> (f64, RxStats) {
        let plan = BlockPlan::new(mode, layout).unwrap();
        // the 1 Mb/s slot's 38 bytes; a plan that fits only the ~2 Mb/s block the 79 of
        // `pcm-link`'s 2 Mb/s block
        let slot = if plan.bytes() <= SLOT_1M { SLOT_1M } else { 79 };
        assert!(
            // the one-codeword lab variant with 4 more parity bits is over (`one`)
            plan.bytes() <= slot || mode.one_codeword == Some(osrf_link_mode::OneCodeword::Plus(4)),
            "{} {:?} = {} bytes",
            mode.name,
            layout,
            plan.bytes()
        );
        let mut encs: Vec<Box<dyn Both>> = layout.iter().map(|&w| make(mode.codec(w))).collect();
        let mut dec = make(mode.codec(layout[mix]));
        let delay = encs[mix].algorithmic_delay() as usize;
        let mut tx = Transmitter::new(plan, open_key());
        let mut rx = Receiver::new(plan, open_key(), mix, Listen::Stereo);
        let mut rng = Lcg(3);
        let (mut refs, mut outs) = (Vec::new(), Vec::new());
        let mut buf = [0u8; MAX_BLOCK_BYTES];
        for k in 0..blocks {
            let audio: Vec<MixBlock> = (0..layout.len())
                .map(|i| tone_block(k + 1000 * i, 0.5))
                .collect();
            let mut er: Vec<&mut dyn Encoder> = encs
                .iter_mut()
                .map(|e| &mut **e as &mut dyn Encoder)
                .collect();
            let n = tx.encode_block(k as u32, &mut er, &audio, &mut buf);
            let deliver = damage(&mut buf[..n], k, &mut rng);
            if deliver {
                assert!(rx.offer(k as u32, &buf[..n]));
            }
            let mut out = MixBlock::SILENCE;
            rx.take(k as u32, dec.as_mut() as &mut dyn Decoder, &mut out);
            for g in 0..GROUPS_PER_BLOCK {
                // Mono transport now sums the assigned pair; compare against
                // that signal, rather than the former left-only reference.
                if layout[mix] == Width::Mono {
                    for i in 0..GROUP {
                        refs.push(((audio[mix].left[g][i] as i64 + audio[mix].right[g][i] as i64) / 2) as i32);
                    }
                } else {
                    refs.extend_from_slice(&audio[mix].left[g]);
                }
                outs.extend_from_slice(&out.left[g]);
            }
        }
        (snr(&refs, &outs, delay), rx.stats)
    }

    #[test]
    fn every_mode_and_layout_round_trips_cleanly() {
        for m in ALL {
            // narrow96 is a deliberately low-rate SX1262-bench mode (sb96m
            // at 96 kb/s); it is below the 20 dB quality bar by design.
            if m.name == "narrow96" {
                continue;
            }
            for l in layouts::ALL {
                for mix in 0..l.len() {
                    let (s, st) = run(m, l, mix, 300, |_, _, _| true);
                    assert!(s > 20.0, "{} {:?} mix {mix}: {s:.1} dB", m.name, l);
                    assert_eq!(
                        (
                            st.lost,
                            st.uncorrectable,
                            st.bad_tag,
                            st.concealed_groups,
                            st.corrected_bits
                        ),
                        (0, 0, 0, 0, 0),
                        "{} {:?}",
                        m.name,
                        l
                    );
                }
            }
        }
    }

    #[test]
    fn plan_sizes_match_link_mode_budgets() {
        for m in ALL {
            for l in layouts::ALL {
                let p = BlockPlan::new(m, l).unwrap();
                assert_eq!(
                    p.total_bits + osrf_link_mode::BLOCK_HEADER_BITS,
                    m.bits_per_block(l),
                    "{} {:?}",
                    m.name,
                    l
                );
            }
        }
        assert_eq!(BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap().bytes(), SLOT_1M);
        assert_eq!(BlockPlan::new(&DIRECT, &QUAD_MONO).unwrap().bytes(), SLOT_1M);
    }

    /// `split_group` / `join_group` are inverses on every codec's ranges,
    /// and the protected half is the ranges' bits in order.
    #[test]
    fn group_split_and_join_are_inverses() {
        let mut x = 0x2545_F491u64;
        let mut rnd = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for mode in osrf_link_mode::ALL {
            for w in [Width::Mono, Width::Stereo] {
                let plan = BlockPlan::new(mode, if w == Width::Mono { &QUAD_MONO[..] } else { &DUAL_STEREO[..] }).unwrap();
                let m = plan.mixes[0];
                let len = m.bits_per_group;
                for _ in 0..200 {
                    assert!(len <= 64, "{} {:?}: {len} bits a group", mode.name, w);
                    let v = rnd() & (u64::MAX >> (64 - len));
                    let (p, r) = split_group(v, len, m.protected);
                    assert!(p >> m.prot_bits == 0 && (m.rest_bits == 64 || r >> m.rest_bits == 0));
                    assert_eq!(join_group(p, r, len, m.protected), v, "{} {:?}", mode.name, w);
                    let [(o0, l0), (o1, l1)] = m.protected;
                    let expect = (slice_bits(v, len, o0, l0) << l1) | slice_bits(v, len, o1, l1);
                    assert_eq!(p, expect);
                }
            }
        }
    }

    /// One codeword per block (lab, [`one`]): every mix of every layout round-trips; t errors
    /// anywhere in the codeword (any mix's protected bits, the descriptor, the tag, the parity)
    /// are corrected for every mix; t + 1 fail the block for every mix; bare bits are not
    /// corrected; a one-mix layout's block is bit for bit the base mode's (one codeword either
    /// way).
    #[test]
    fn one_codeword_plans_correct_t_errors_anywhere_in_the_block() {
        use osrf_link_mode::lab;
        for mode in lab::ALL {
            let base = lab::base(mode).unwrap();
            for l in layouts::ALL {
                let plan = BlockPlan::new(mode, l).unwrap();
                // (standard_1cw_t4 on two stereo / four mono was over the 38-byte block)
                assert!(plan.bytes() <= SLOT_1M, "{} {l:?}", mode.name);
                let one = *plan.one().unwrap();
                let t = one.code.corrects();
                // the codeword's bits in the block
                let mut cw_bits = Vec::new();
                cw_bits.extend(0..BLOCK_DESC_BITS);
                cw_bits.extend(plan.tag_start..plan.tag_start + BLOCK_TAG_BITS);
                for m in &plan.mixes[..plan.n_mixes] {
                    for g in 0..GROUPS_PER_BLOCK {
                        cw_bits.extend(m.prot_at(g)..m.prot_at(g) + m.prot_bits);
                    }
                    cw_bits.extend(m.field_start()..m.field_start() + m.field_bits());
                }
                cw_bits.extend(one.start..one.start + one.parity_bits());
                assert_eq!(cw_bits.len() as u32, one.codeword_bits());
                for mix in 0..l.len() {
                    let (s, st) = run(mode, l, mix, 200, |_, _, _| true);
                    assert!(s > 18.0, "{} {l:?} mix {mix}: {s:.1} dB clean", mode.name);
                    assert_eq!((st.uncorrectable, st.bad_tag, st.corrected_bits), (0, 0, 0));
                    let cw = cw_bits.clone();
                    let (s2, st) = run(mode, l, mix, 200, |b, k, rng| {
                        let mut hit = Vec::new();
                        while hit.len() < t {
                            let x = cw[(rng.next() as usize) % cw.len()];
                            if !hit.contains(&x) {
                                hit.push(x);
                            }
                        }
                        if k % 2 == 0 {
                            for x in hit {
                                inject_bit_error(b, x as usize);
                            }
                        }
                        true
                    });
                    assert_eq!((st.uncorrectable, st.bad_tag), (0, 0), "{} {l:?} mix {mix}", mode.name);
                    assert_eq!(st.corrected_bits, 100 * t as u32, "{} {l:?} mix {mix}", mode.name);
                    assert!((s2 - s).abs() < 1e-9, "{} {l:?} mix {mix}: corrected output differs", mode.name);
                    let cw = cw_bits.clone();
                    let (_, st) = run(mode, l, mix, 200, |b, k, rng| {
                        if k % 4 == 0 {
                            let mut hit = Vec::new();
                            while hit.len() < t + 1 {
                                let x = cw[(rng.next() as usize) % cw.len()];
                                if !hit.contains(&x) {
                                    hit.push(x);
                                }
                            }
                            for x in hit {
                                inject_bit_error(b, x as usize);
                            }
                        }
                        true
                    });
                    // t + 1 errors never decode to the sent word; a miscorrection is caught by
                    // the detection parity or the tag (1 in 256 passes it)
                    assert!(st.uncorrectable + st.bad_tag >= 49, "{} {l:?} mix {mix}: {st:?}", mode.name);
                }
                if l.len() == 1 {
                    // a one-mix block: one codeword either way, the same bits on air
                    // (against the per-mix plan: the base mode's own one-mix plan fills since
                    // `FillAll`, `docs/link/detect_all.md`)
                    let base_per_mix: &'static osrf_link_mode::LinkMode = Box::leak(Box::new(osrf_link_mode::LinkMode { one_codeword: None, ..*base }));
                    let (pa, pb) = (plan, BlockPlan::new(base_per_mix, l).unwrap());
                    assert_eq!(pa.total_bits, pb.total_bits);
                    let mut ea: Vec<Box<dyn Both>> = l.iter().map(|&w| make(mode.codec(w))).collect();
                    let mut eb: Vec<Box<dyn Both>> = l.iter().map(|&w| make(base.codec(w))).collect();
                    let (mut ta, mut tb) = (Transmitter::new(pa, open_key()), Transmitter::new(pb, open_key()));
                    for k in 0..50u32 {
                        let audio = [tone_block(k as usize, 0.5)];
                        let (mut ba, mut bb) = ([0u8; MAX_BLOCK_BYTES], [0u8; MAX_BLOCK_BYTES]);
                        let mut ra: Vec<&mut dyn Encoder> = ea.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
                        let na = ta.encode_block(k, &mut ra, &audio, &mut ba);
                        let mut rb: Vec<&mut dyn Encoder> = eb.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
                        let nb = tb.encode_block(k, &mut rb, &audio, &mut bb);
                        assert_eq!(ba[..na], bb[..nb], "{} {l:?} block {k}", mode.name);
                    }
                }
            }
        }
    }

    /// Pairing (D51) on one-codeword plans: two damaged copies, each decoded on its own; the
    /// one played is whole and its tag passes whenever either copy could have.
    #[test]
    fn one_codeword_pairing_plays_a_copy_that_decodes() {
        use osrf_link_mode::lab;
        for mode in [&lab::STANDARD_1CW, &lab::STANDARD_1CW_S, &lab::RANGE_1CW] {
            for l in [&DUAL_STEREO[..], &QUAD_MONO[..]] {
                let plan = BlockPlan::new(mode, l).unwrap();
                let t = plan.one().unwrap().code.corrects();
                let mut encs: Vec<Box<dyn Both>> = l.iter().map(|&w| make(mode.codec(w))).collect();
                let mut tx = Transmitter::new(plan, open_key());
                let mut rng = Lcg(11);
                let mut either = 0;
                let mut played = 0;
                for k in 0..400u32 {
                    let audio: Vec<MixBlock> = (0..l.len()).map(|i| tone_block(k as usize + 1000 * i, 0.5)).collect();
                    let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
                    let mut sent = [0u8; MAX_BLOCK_BYTES];
                    let n = tx.encode_block(k, &mut er, &audio, &mut sent);
                    let mut key_buf = [0u8; MAX_BLOCK_BYTES];
                    key_buf[..n].copy_from_slice(&sent[..n]);
                    open_key().xor_keystream(k, &mut key_buf[..n]);
                    let mut copies = [key_buf; 2];
                    let hits = [(rng.next() % (t as u64 + 3)) as usize, (rng.next() % (t as u64 + 3)) as usize];
                    for c in 0..2 {
                        for _ in 0..hits[c] {
                            let b = (rng.next() as usize) % plan.total_bits as usize;
                            inject_bit_error(&mut copies[c], b);
                        }
                    }
                    let ci = |c: usize| CheckIn { period: k, len: n as u16, block: copies[c] };
                    let (a, b) = (ci(0), ci(1));
                    let pc = check_pair(&plan, 0, &open_key(), &a, &b);
                    // the codeword's data bits (the bare bits and the parity are not corrected in the block)
                    let cw = |blk: &[u8]| {
                        let mut g = [0u8; one::CW_BYTES];
                        one::gather(&plan, blk, &mut g);
                        for i in plan.one().unwrap().covered as usize..one::CW_BYTES * 8 {
                            set_bit(&mut g, i, false);
                        }
                        g
                    };
                    let ok = |x: &CheckIn| {
                        let o = check_block(&plan, 0, &open_key(), x);
                        o.uncorrectable.is_none() && o.tag_ok && cw(&o.block) == cw(&key_buf)
                    };
                    if ok(&a) || ok(&b) {
                        either += 1;
                        assert!(pc.out.tag_ok && pc.out.uncorrectable.is_none(), "{} {l:?} p{k}", mode.name);
                    }
                    if pc.out.tag_ok && pc.out.uncorrectable.is_none() {
                        played += 1;
                        assert!(cw(&pc.out.block) == cw(&key_buf), "{} {l:?} p{k}: a wrong block played", mode.name);
                    }
                }
                std::println!("{} {l:?}: {either} of 400 periods had a good copy, {played} played", mode.name);
                assert!(either > 200);
            }
        }
    }

    /// Why `standard`'s profile id changed with its codec (2026-10-15, `mode_profile_id.md`
    /// MP10): `standard` on `sb372rs_m168` (the old images) and on `sb372hf_a` build the same
    /// block plan, so a receiver of one passes every block of the other (BCH and tag) and
    /// decodes it with the wrong codec.  Only the beacon's profile id can tell them apart.
    #[test]
    fn old_and_new_standard_share_the_plan_but_not_the_codec() {
        const OLD: LinkMode = LinkMode {
            stereo_name: "sb372rs_m168",
            stereo: Codec::Subband(&osrf_codec::sbadpcm::presets::SB372RS_M168),
            stereo_shaped: None,
            ..STANDARD
        };
        for (tx_mode, rx_mode) in [(&OLD, &STANDARD), (&STANDARD, &OLD), (&STANDARD, &STANDARD)] {
            let (txp, rxp) = (BlockPlan::new(tx_mode, &DUAL_STEREO).unwrap(), BlockPlan::new(rx_mode, &DUAL_STEREO).unwrap());
            assert_eq!(txp.bytes(), rxp.bytes());
            let mut encs: Vec<Box<dyn Both>> = DUAL_STEREO.iter().map(|&w| make(tx_mode.codec(w))).collect();
            let mut dec = make(rx_mode.codec(Width::Stereo));
            let delay = encs[0].algorithmic_delay() as usize;
            let mut tx = Transmitter::new(txp, open_key());
            let mut rx = Receiver::new(rxp, open_key(), 0, Listen::Stereo);
            let (mut refs, mut outs, mut decoded) = (Vec::new(), Vec::new(), 0);
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            for k in 0..600usize {
                let audio = [tone_block(k, 0.5), tone_block(k + 1000, 0.5)];
                let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
                let n = tx.encode_block(k as u32, &mut er, &audio, &mut buf);
                rx.offer(k as u32, &buf[..n]);
                let mut out = MixBlock::SILENCE;
                if matches!(rx.take(k as u32, dec.as_mut() as &mut dyn Decoder, &mut out), Outcome::Decoded { .. }) {
                    decoded += 1;
                }
                for g in 0..GROUPS_PER_BLOCK {
                    refs.extend_from_slice(&audio[0].left[g]);
                    outs.extend_from_slice(&out.left[g]);
                }
            }
            let s = snr(&refs, &outs, delay);
            std::println!("{} -> {}: {decoded} of 600 blocks decoded, {s:.1} dB", tx_mode.stereo_name, rx_mode.stereo_name);
            assert_eq!(decoded, 600, "the plan cannot tell the codecs apart");
            if tx_mode.stereo_name == rx_mode.stereo_name {
                assert!(s > 20.0, "{s:.1} dB");
            } else {
                assert!(s < 10.0, "{} decoded as {}: {s:.1} dB", tx_mode.stereo_name, rx_mode.stereo_name);
            }
        }
    }

    /// The rack's shaped encoders (`LinkMode::stereo_shaped`, 2026-10-17) on air: the mode's
    /// plan, every block passes a pack's receiver and decodes in the pack's plain fixed-point
    /// decoder; and the shaper is on (the codes differ from the plain encoder's).
    #[test]
    fn shaped_encoders_decode_on_a_plain_pack() {
        use osrf_codec::fx::{SubbandAdpcmFx, SubbandAdpcmNsFx};
        for mode in [&STANDARD, &CLEAR] {
            let (Codec::Subband(cfg), Some(shaped)) = (mode.stereo, mode.stereo_shaped) else { panic!("{}", mode.name) };
            let plan = BlockPlan::new(mode, &DUAL_STEREO).unwrap();
            let mut encs = [SubbandAdpcmNsFx::new(*shaped), SubbandAdpcmNsFx::new(*shaped)];
            let mut plain = SubbandAdpcmFx::new(*cfg);
            let mut dec = SubbandAdpcmFx::new(*cfg);
            let delay = encs[0].algorithmic_delay() as usize;
            let mut tx = Transmitter::new(plan, open_key());
            let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
            let (mut refs, mut outs, mut decoded, mut differ) = (Vec::new(), Vec::new(), 0, 0);
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            for k in 0..600usize {
                let audio = [tone_block(k, 0.5), tone_block(k + 1000, 0.5)];
                // the plain encoder and a reference decoder of mix 0's codes, outside the link
                let mut shadow = encs[0].clone();
                for g in 0..GROUPS_PER_BLOCK {
                    let (a, b) = (shadow.encode(&audio[0].left[g], &audio[0].right[g]), plain.encode(&audio[0].left[g], &audio[0].right[g]));
                    differ += (a != b) as u32;
                }
                let [e0, e1] = &mut encs;
                let mut er: [&mut dyn Encoder; 2] = [e0, e1];
                let n = tx.encode_block(k as u32, &mut er, &audio, &mut buf);
                rx.offer(k as u32, &buf[..n]);
                let mut out = MixBlock::SILENCE;
                if matches!(rx.take(k as u32, &mut dec as &mut dyn Decoder, &mut out), Outcome::Decoded { .. }) {
                    decoded += 1;
                }
                for g in 0..GROUPS_PER_BLOCK {
                    refs.extend_from_slice(&audio[0].left[g]);
                    outs.extend_from_slice(&out.left[g]);
                }
            }
            let s = snr(&refs, &outs, delay);
            std::println!("{} shaped ({} groups of 2400 coded differently from the plain encoder): {decoded} of 600 decoded, {s:.1} dB", mode.name, differ);
            assert_eq!(decoded, 600, "{}", mode.name);
            assert!(s > 20.0, "{}: {s:.1} dB", mode.name);
            assert!(differ > 1000, "{}: the shaper is not shaping ({differ})", mode.name);
        }
    }

    #[test]
    fn bch_modes_correct_bit_errors_in_the_protected_bits() {
        for (m, l) in [
            (&STANDARD, &DUAL_STEREO[..]),
            (&CLEAR, &DUAL_STEREO[..]),
            (&CLEAR, &QUAD_MONO[..]),
            (&RANGE, &DUAL_STEREO[..]),
            (&STANDARD, &QUAD_MONO[..]),
            (&RANGE, &QUAD_MONO[..]),
            // EXPERIMENTAL ~2 Mb/s layouts (`air-2m-quad`)
            (&STANDARD, &QUAD_STEREO[..]),
            (&STANDARD, &OCT_MONO[..]),
        ] {
            let plan = BlockPlan::new(m, l).unwrap();
            let mp = plan.mixes[0];
            // the block's one codeword, or (range) the mix's own
            let t = plan.one().map(|o| o.code.corrects()).unwrap_or_else(|| mp.code.unwrap().corrects());
            // Flip t random protected bits of mix 0 in every block.
            let (s, st) = run(m, l, 0, 200, move |b, _, rng| {
                for _ in 0..t {
                    let g = (rng.next() % GROUPS_PER_BLOCK as u64) as u32;
                    // the first protected range sits at the start of the group's protected run
                    let (_, len) = mp.protected[0];
                    let i = (rng.next() % len as u64) as u32;
                    flip_bit(b, (mp.prot_at(g as usize) + i) as usize);
                }
                true
            });
            // Two flips can land on the same bit and cancel, so allow a little slack: about
            // C(t, 2) / positions of the blocks lose two corrections
            let positions = mp.protected[0].1 * GROUPS_PER_BLOCK as u32;
            let slack = 20 + 2 * 200 * (t as u32 * (t as u32 - 1) / 2) * 2 / positions;
            assert!(
                st.corrected_bits >= 200 * t as u32 - slack,
                "{} {:?}: corrected {}",
                m.name,
                l,
                st.corrected_bits
            );
            assert_eq!(st.uncorrectable, 0);
            assert!(s > 20.0, "{} {:?}: {s:.1}", m.name, l);
        }
    }

    #[test]
    fn detection_modes_conceal_only_the_hit_group() {
        let plan = BlockPlan::new(&LOW_LATENCY, &DUAL_STEREO).unwrap();
        let mp = plan.mixes[1];
        // Hit a low-band bit of group 2 of mix 1 in every 50th block; mix 0
        // must be untouched and mix 1 loses just that group (the tag covers
        // the parity bits, not the data, in detect-only modes).
        let (s0, st0) = run(&LOW_LATENCY, &DUAL_STEREO, 0, 300, move |b, k, _| {
            if k % 50 == 0 {
                flip_bit(b, (mp.prot_at(2) + 3) as usize);
            }
            true
        });
        assert_eq!(st0.concealed_groups, 0);
        assert!(s0 > 20.0);
        let (s1, st1) = run(&LOW_LATENCY, &DUAL_STEREO, 1, 300, move |b, k, _| {
            if k % 50 == 0 {
                flip_bit(b, (mp.prot_at(2) + 3) as usize);
            }
            true
        });
        assert_eq!((st1.concealed_groups, st1.bad_tag), (6, 0));
        assert!(s1 > 12.0, "{s1:.1}");
        // A hit in a parity bit fails the tag: block concealed, plus the re-arm block.
        let (_, st2) = run(&LOW_LATENCY, &DUAL_STEREO, 1, 300, move |b, k, _| {
            if k % 50 == 0 {
                flip_bit(b, (mp.detect_at(2) + 1) as usize);
            }
            true
        });
        assert_eq!((st2.bad_tag, st2.rearmed, st2.concealed_groups), (6, 6, 48));
    }

    #[test]
    fn lost_blocks_are_concealed_and_the_stream_recovers() {
        let (s, st) = run(&STANDARD, &DUAL_STEREO, 0, 2000, |_, k, _| k % 400 != 100);
        assert_eq!(st.lost, 5);
        assert_eq!(st.concealed_groups, 20);
        assert!(s > 15.0, "{s:.1}");
    }

    /// Every stream construction carries a block end to end; a receiver on
    /// another construction (same key) gates every block.
    #[test]
    fn every_stream_kind_round_trips() {
        use osrf_crypto::StreamKind;
        let plan = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
        let key = [0x42u8; osrf_crypto::KEY_LEN];
        for kind in [StreamKind::Aes128, StreamKind::Sha256, StreamKind::ChaCha20Poly1305] {
            let mut encs: Vec<Box<dyn Both>> = DUAL_STEREO.iter().map(|&w| make(STANDARD.codec(w))).collect();
            let mut dec = make(STANDARD.codec(Width::Stereo));
            let mut tx = Transmitter::new(plan, StreamKey::with_kind(kind, &key, 5));
            let mut rx = Receiver::new(plan, StreamKey::with_kind(kind, &key, 5), 1, Listen::Stereo);
            let other = match kind {
                StreamKind::Aes128 => StreamKind::Sha256,
                _ => StreamKind::Aes128,
            };
            let mut rx_other = Receiver::new(plan, StreamKey::with_kind(other, &key, 5), 1, Listen::Stereo);
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            let mut out = MixBlock::SILENCE;
            let audio = [tone_block(0, 0.4); 2];
            let (mut decoded, mut gated) = (0, 0);
            for k in 0..200u32 {
                let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| e.as_mut() as &mut dyn Encoder).collect();
                let n = tx.encode_block(k, &mut er, &audio, &mut buf);
                rx.offer(k, &buf[..n]);
                if matches!(rx.take(k, dec.as_mut() as &mut dyn Decoder, &mut out), Outcome::Decoded { .. }) {
                    decoded += 1;
                }
                rx_other.offer(k, &buf[..n]);
                if !matches!(rx_other.take(k, dec.as_mut() as &mut dyn Decoder, &mut out), Outcome::Decoded { .. }) {
                    gated += 1;
                }
            }
            assert_eq!(decoded, 200, "{:?}", kind);
            assert!(gated >= 195, "{:?}: {} gated", kind, gated);
        }
    }

    #[test]
    fn descriptor_hits_are_corrected_by_the_bch_modes_and_gated_by_the_tag_elsewhere() {
        // Flip a descriptor bit (mode id, then side info) in every 7th block.
        for m in ALL {
            let (s, st) = run(m, &DUAL_STEREO, 0, 700, |b, k, _| {
                if k % 7 == 0 {
                    flip_bit(b, 0);
                }
                if k % 7 == 3 {
                    flip_bit(b, 5);
                }
                true
            });
            assert_eq!(st.lost, 0, "{}", m.name);
            if m.code(Width::Stereo, 8).is_some() {
                assert_eq!(
                    (st.concealed_groups, st.bad_tag),
                    (0, 0),
                    "{}: descriptor hits must be corrected",
                    m.name
                );
                assert!(s > 20.0, "{}: {s:.1} dB", m.name);
            } else {
                // Detect-only: the hit fails the tag and the block is concealed,
                // never decoded wrong; the block after it is concealed by the
                // re-arm.  One in 256 hits collides with the tag and slips
                // through as a hit.
                assert!(st.bad_tag >= 197, "{}: bad_tag {}", m.name, st.bad_tag);
                assert!(st.rearmed >= 197, "{}: rearmed {}", m.name, st.rearmed);
                assert!(st.concealed_groups >= 2 * 788, "{}", m.name);
                assert!(
                    st.mismatched < 5,
                    "{}: a garbage descriptor must not count as a plan change ({})",
                    m.name,
                    st.mismatched
                );
            }
        }
    }

    #[test]
    fn garbage_and_foreign_blocks_are_gated_by_the_tag() {
        // Random bytes in every block: with the tag, at most ~1/256 reach the
        // decoder; without it, every block would.
        let (_, st) = run(&STANDARD, &DUAL_STEREO, 0, 2000, |b, _, rng| {
            for x in b.iter_mut() {
                *x = rng.next() as u8;
            }
            true
        });
        let gated = st.uncorrectable + st.bad_tag + st.mismatched + st.rearmed;
        assert!(
            gated >= 1999,
            "gated {gated} of 2000 (uncorrectable {}, bad tag {}, foreign {}, rearmed {})",
            st.uncorrectable,
            st.bad_tag,
            st.mismatched,
            st.rearmed
        );
        // A transmitter with a different key: every block is gated.
        let plan = BlockPlan::new(&LOW_LATENCY, &DUAL_STEREO).unwrap();
        let mut encs: Vec<Box<dyn Both>> = DUAL_STEREO
            .iter()
            .map(|&w| make(LOW_LATENCY.codec(w)))
            .collect();
        let mut dec = make(LOW_LATENCY.codec(Width::Stereo));
        let mut other = [0u8; osrf_crypto::KEY_LEN];
        other[3] = 9;
        let mut tx = Transmitter::new(plan, StreamKey::new(&other, 77));
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let mut buf = [0u8; MAX_BLOCK_BYTES];
        let mut out = MixBlock::SILENCE;
        let audio = [tone_block(0, 0.4); 2];
        let mut bad = 0;
        for k in 0..500u32 {
            let mut er: Vec<&mut dyn Encoder> = encs
                .iter_mut()
                .map(|e| &mut **e as &mut dyn Encoder)
                .collect();
            let n = tx.encode_block(k, &mut er, &audio, &mut buf);
            rx.offer(k, &buf[..n]);
            if matches!(
                rx.take(k, dec.as_mut() as &mut dyn Decoder, &mut out),
                Outcome::BadTag | Outcome::Rearmed | Outcome::Uncorrectable
            ) {
                bad += 1;
            }
        }
        assert!(bad >= 499, "wrong key: {bad} of 500 gated");
        assert!(
            out.left.iter().flatten().all(|&v| v.abs() < 1000),
            "gated blocks must decay to silence, not noise"
        );
    }

    /// Diversity: two branches' copies of each period, the first of every third one damaged
    /// (bytes flipped: its code or tag fails).  Both copies are decoded and the period plays
    /// from the one that passes, offered before the take, or after the take began with its check still
    /// out (the streaming pack checks on another core); only a period with both copies damaged
    /// is lost.  The output matches a receiver that saw only good copies.
    #[test]
    fn diversity_recovers_a_damaged_first_copy() {
        let plan = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
        let mut encs: Vec<Box<dyn Both>> = DUAL_STEREO.iter().map(|&w| make(STANDARD.codec(w))).collect();
        let mut tx = Transmitter::new(plan, open_key());
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let mut clean = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let mut dec = make(STANDARD.codec(Width::Stereo));
        let mut clean_dec = make(STANDARD.codec(Width::Stereo));
        let (mut out, mut clean_out) = (MixBlock::SILENCE, MixBlock::SILENCE);
        let damage = |b: &mut [u8]| {
            for at in [3usize, 9, 21, 30] {
                b[at] ^= 0xA5;
            }
        };
        let mut lost = 0;
        for k in 0..600u32 {
            let audio = [tone_block(k as usize, 0.4); 2];
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
            let n = tx.encode_block(k, &mut er, &audio, &mut buf);
            let good = buf;
            let mut first = buf;
            if k % 3 == 0 {
                damage(&mut first[..n]);
            }
            let mut second = good;
            let both_bad = k % 60 == 0;
            if both_bad {
                damage(&mut second[..n]);
            }
            if k % 60 == 2 {
                // two periods after a loss (and the re-arm after it): both decoders afresh, so
                // the outputs compare bit for bit from here
                // (new ones, as when this test was written: then `reset` left the sub-band
                // codec's resync-pending flags, which the concealment set; there are none since
                // 2026-10-11)
                dec = make(STANDARD.codec(Width::Stereo));
                clean_dec = make(STANDARD.codec(Width::Stereo));
            }
            clean.offer(k, &good[..n]);
            let clean_outcome = clean.take(k, clean_dec.as_mut() as &mut dyn Decoder, &mut clean_out);
            assert!(matches!(clean_outcome, Outcome::Decoded { .. }), "clean p{k}: {clean_outcome:?}");
            // even periods: both copies in before the take; odd: the second after it began
            rx.offer(k, &first[..n]);
            let outcome = if k % 2 == 0 {
                assert!(!rx.offer(k, &second[..n]));
                rx.take(k, dec.as_mut() as &mut dyn Decoder, &mut out)
            } else {
                match rx.take_begin(k) {
                    TakeBegin::Check(input) => {
                        let chk = check_block(&plan, 0, &open_key(), &input);
                        assert!(!rx.offer(k, &second[..n]), "a copy of a period begun is kept aside");
                        rx.take_finish(&input, &chk, dec.as_mut() as &mut dyn Decoder, &mut out)
                    }
                    TakeBegin::Lost => panic!("p{k} offered"),
                }
            };
            if both_bad {
                assert!(!matches!(outcome, Outcome::Decoded { .. }), "p{k}: both copies damaged, yet {outcome:?}");
                lost += 1;
                continue;
            }
            if k % 60 <= 1 {
                // the period after a loss is concealed once more (re-arming): not compared
                continue;
            }
            assert!(matches!(outcome, Outcome::Decoded { .. }), "p{k}: {outcome:?}");
            assert_eq!(out, clean_out, "p{k} played other audio than the good copy");
        }
        assert_eq!(lost, 10);
        assert_eq!(rx.stats.alternates, 200 - 10, "every damaged first copy but the doubly damaged ones");
    }

    /// One encoded block of `plan` for period `k` (masked, as it goes on air), and its length.
    fn air_block(plan: BlockPlan, tx: &mut Transmitter, encs: &mut [Box<dyn Both>], k: u32) -> ([u8; MAX_BLOCK_BYTES], usize) {
        let audio: Vec<MixBlock> = (0..plan.n_mixes).map(|i| tone_block(k as usize + 3 * i, 0.4)).collect();
        let mut buf = [0u8; MAX_BLOCK_BYTES];
        let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
        let n = tx.encode_block(k, &mut er, &audio, &mut buf);
        (buf, n)
    }
    /// A copy as a take hands it to a check: unmasked.
    fn check_in(k: u32, raw: &[u8; MAX_BLOCK_BYTES], n: usize) -> CheckIn {
        let mut block = *raw;
        open_key().xor_keystream(k, &mut block[..n]);
        CheckIn { period: k, len: n as u16, block }
    }

    /// The rack's group streaming (`TxPump::step_streamed`, D49 S3) sends each group's bytes as
    /// `put_group` marks them final, then the rest after `finish_block`: the bytes on air must be
    /// the finished block's, on every 1 Mb/s profile (the 8-bit sync word's first bench image
    /// sent bytes that `finish_block` then wrote, 2026-10-25: every block failed its check).
    #[test]
    fn streamed_groups_send_the_finished_block() {
        let r1 = &osrf_link_mode::radio::SI4463_DUAL_1M;
        let mut bad = Vec::new();
        for p in osrf_link_mode::profiles::REGISTRY.iter().filter(|p| p.mode.fits_profile(p.layout, r1)) {
            let Ok(plan) = BlockPlan::new(p.mode, p.layout) else { continue };
            if plan.is_pcm() {
                continue;
            }
            let mut tx = Transmitter::new(plan, open_key());
            let side = [0u8; MAX_MIXES];
            let resync = [0u32; MAX_MIXES];
            let mut w = tx.begin_block(9, &side, &resync);
            let mut on_air = [0u8; MAX_BLOCK_BYTES];
            let mut sent = 0;
            let mut x = 0x9E37_79B9u64;
            for g in 0..GROUPS_PER_BLOCK {
                let groups: [osrf_codec::GroupBits; MAX_MIXES] = core::array::from_fn(|m| {
                    if m < plan.n_mixes {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        let len = plan.mixes[m].bits_per_group;
                        osrf_codec::GroupBits { bits: x as u128 & ((1u128 << len) - 1), len: len as u8 }
                    } else {
                        osrf_codec::GroupBits { bits: 0, len: 0 }
                    }
                });
                let ready = tx.put_group(&mut w, g, &groups);
                on_air[sent..ready].copy_from_slice(&w.air[sent..ready]);
                sent = ready;
            }
            let len = tx.finish_block(&mut w);
            on_air[sent..len].copy_from_slice(&w.air[sent..len]);
            if on_air[..len] != w.air[..len] {
                let first = (0..len).find(|&i| on_air[i] != w.air[i]).unwrap();
                bad.push(std::format!("{:#06x} {} {:?}: byte {first} sent before finish_block wrote it (sent {sent} of {len})", p.id, p.mode.name, p.layout));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn pairing_decodes_both_copies_and_plays_one_whole() {
        // A hit beyond its code in group 0, B correctable: B plays, unchanged; A correctable, B
        // beyond: A plays.  The block played is always one copy's own correction, never a mix.
        let plan = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
        let mut encs: Vec<Box<dyn Both>> = DUAL_STEREO.iter().map(|&w| make(STANDARD.codec(w))).collect();
        let mut tx = Transmitter::new(plan, open_key());
        let mp = plan.mixes[0];
        // t + 1 hits: beyond the block's one BCH (m 9, t 4 on the 39-byte block)
        let t = plan.one().unwrap().code.corrects();
        let mut collisions = 0;
        for k in 0..100u32 {
            let (raw, n) = air_block(plan, &mut tx, &mut encs, k);
            let clean = check_in(k, &raw, n);
            let want = check_block(&plan, 0, &open_key(), &clean);
            let (mut bad, mut ok) = (clean, clean);
            assert!(t + 1 <= 8);
            for i in [1u32, 5, 9, 13, 17, 21, 25, 29].into_iter().take(t + 1) {
                flip_bit(&mut bad.block, (mp.prot_at(0) + i) as usize);
            }
            flip_bit(&mut ok.block, (mp.prot_at(2) + 3) as usize);
            // t + 1 hits are beyond the code, but now and then they decode to another codeword
            // whose tag passes (1 in 256 of those): then "bad" is a valid block and the test's
            // premise does not hold (p91 since the resync field joined the codeword, 2026-10-11)
            let bc = check_block(&plan, 0, &open_key(), &bad);
            if bc.uncorrectable.is_none() && bc.tag_ok {
                collisions += 1;
                continue;
            }
            for (a, b, second) in [(&bad, &ok, true), (&ok, &bad, false)] {
                let pc = check_pair(&plan, 0, &open_key(), a, b);
                assert_eq!(pc.second, second, "p{k}");
                assert!(pc.out.tag_ok && pc.out.uncorrectable.is_none(), "p{k}");
                assert_eq!(pc.out.block[..n], want.block[..n], "p{k}");
                assert_eq!(pc.out.corrected_mine, 1, "p{k}: the playing copy's own correction");
                // the first copy's own check reused: the same verdict
                let a_chk = check_block(&plan, 0, &open_key(), a);
                let pr = check_pair_reusing(&plan, 0, &open_key(), a, Some(&a_chk), b);
                assert_eq!((pr.second, pr.out.block[..n] == pc.out.block[..n]), (second, true), "p{k}");
            }
        }
        assert!(collisions <= 2, "{collisions} tag collisions in 100 blocks");
    }

    /// The pairing decision as first written (2026-10-10): both copies corrected in full, both
    /// tags made, both scores over everything.  `check_pair_reusing` skips work whose answer is
    /// already known; it must choose the same copy and hand back the same block.
    fn check_pair_reference(plan: &BlockPlan, mix: usize, key: &StreamKey, a: &CheckIn, b: &CheckIn) -> (bool, CheckOut) {
        let ca = correct_block(plan, mix, a);
        let cb = correct_block(plan, mix, b);
        let tag = |c: &CheckOut, i: &CheckIn| c.uncorrectable.is_none() && tag_matches(plan, key, i.period, &c.block, &mut None);
        let score = |c: &CheckOut| -> u32 {
            let mut s = 0;
            if plan.detect_only() {
                for m in 0..plan.n_mixes {
                    let mp = &plan.mixes[m];
                    for g in 0..GROUPS_PER_BLOCK {
                        let p = read_bits64(&c.block, mp.prot_at(g), mp.prot_bits);
                        let r = if mp.rest_bits > 0 { read_bits64(&c.block, mp.rest_at(g), mp.rest_bits) } else { 0 };
                        let v = join_group(p, r, mp.bits_per_group, mp.protected) as u128;
                        let pe = get_bit(&c.block, mp.detect_at(g) as usize);
                        let po = get_bit(&c.block, mp.detect_at(g) as usize + 1);
                        s += (group_parity(v, mp.bits_per_group) != (pe, po)) as u32;
                    }
                }
            } else {
                for m in 0..plan.n_mixes {
                    let (mut gc, mut ga, mut gb) = ([0u8; 32], [0u8; 32], [0u8; 32]);
                    gather(plan, m, &c.block, &mut gc);
                    gather(plan, m, &a.block, &mut ga);
                    gather(plan, m, &b.block, &mut gb);
                    for i in 0..32 {
                        s += (gc[i] ^ ga[i]).count_ones() + (gc[i] ^ gb[i]).count_ones();
                    }
                }
            }
            s
        };
        let rank = |c: &CheckOut, tg: bool| c.uncorrectable.is_none().then(|| (!tg, score(c)));
        let (ta, tb) = (tag(&ca, a), tag(&cb, b));
        let second = match (rank(&ca, ta), rank(&cb, tb)) {
            (Some(ra), Some(rb)) => rb < ra,
            (None, Some(_)) => true,
            _ => false,
        };
        let mut out = if second { cb } else { ca };
        out.tag_ok = if second { tb } else { ta };
        (second, out)
    }


    /// The pairing as it was before 2026-10-25 (`check_pair_tie` and `correct_block_beside`
    /// verbatim, renamed): a one-codeword plan's copies were compared and scored through four
    /// more gathers of the codeword.  `check_pair_tie` must make the same choice with the same
    /// tie, tags and block.
    mod before {
        use super::super::*;

    /// [`correct_block`] of `b`, beside `a` and its correction `ca`: when every mix's codeword
    /// bits (descriptor, tag, protected bits and parity) came the same in both copies, the
    /// correction is the same too (the codewords share the descriptor and tag, so it is all of
    /// them or nothing), and `ca`'s is applied to `b` instead of running the decoder again.
    fn correct_block_beside_before(plan: &BlockPlan, mix: usize, b: &CheckIn, a: &CheckIn, ca: &CheckOut) -> CheckOut {
        if plan.is_pcm() {
            return correct_block(plan, mix, b);
        }
        let need = plan.bytes();
        if plan.one().is_some() {
            let same = (a.len as usize) >= need && (b.len as usize) >= need && {
                let (mut ga, mut gb) = ([0u8; one::CW_BYTES], [0u8; one::CW_BYTES]);
                one::gather(plan, &a.block, &mut ga);
                one::gather(plan, &b.block, &mut gb);
                ga == gb
            };
            if !same {
                return correct_block(plan, mix, b);
            }
            let mut out = CheckOut { block: b.block, corrected_mine: ca.corrected_mine, corrected_all: ca.corrected_all, uncorrectable: ca.uncorrectable, erased: 0, tag_ok: false, tag_prefix: None };
            if ca.uncorrectable.is_none() {
                let mut gc = [0u8; one::CW_BYTES];
                one::gather(plan, &ca.block, &mut gc);
                one::scatter(plan, &gc, &mut out.block);
            }
            return out;
        }
        let same_codewords = (a.len as usize) >= need && (b.len as usize) >= need && (0..plan.n_mixes).all(|m| {
            plan.mixes[m].code.is_none() || {
                let (mut ga, mut gb) = ([0u8; 32], [0u8; 32]);
                gather(plan, m, &a.block, &mut ga);
                gather(plan, m, &b.block, &mut gb);
                ga == gb
            }
        });
        if !same_codewords {
            return correct_block(plan, mix, b);
        }
        let mut out = CheckOut { block: b.block, corrected_mine: ca.corrected_mine, corrected_all: ca.corrected_all, uncorrectable: ca.uncorrectable, erased: 0, tag_ok: false, tag_prefix: None };
        if ca.uncorrectable.is_none() {
            for m in 0..plan.n_mixes {
                if plan.mixes[m].code.is_some() {
                    let mut gc = [0u8; 32];
                    gather(plan, m, &ca.block, &mut gc);
                    scatter(plan, m, &gc, &mut out.block);
                }
            }
        }
        out
    }

    /// [`check_pair_reusing`] with the tie's side given: `tie_to_b` when `b` is the preferred
    /// branch's copy and `a` (whose check `a_chk` may be) is not.  A tie is two copies that rank
    /// alike: both decode, their tags agree and their scores are equal; or neither decodes (in the
    /// `pcm` mode, neither would play anything).  Only a tie looks at the preference: nothing else here depends on which copy is `a`.
    pub(super) fn check_pair_tie_before(plan: &BlockPlan, mix: usize, key: &StreamKey, a: &CheckIn, a_chk: Option<&CheckOut>, b: &CheckIn, tie_to_b: bool) -> PairCheck {
        let need = plan.bytes();
        let (a_whole, b_whole) = ((a.len as usize) >= need, (b.len as usize) >= need);
        if !b_whole || (a_whole && a.block[..need] == b.block[..need]) {
            // one copy's worth: a truncated second copy, or the same bits twice
            let (out, tags) = match a_chk {
                Some(c) => (*c, 0),
                None => (check_block(plan, mix, key, a), 1),
            };
            return PairCheck { out, second: false, tie: false, tags };
        }
        if !a_whole {
            return PairCheck { out: check_block(plan, mix, key, b), second: true, tie: false, tags: 1 };
        }
        if plan.is_pcm() {
            return check_pair_pcm(plan, mix, key, a, a_chk, b, tie_to_b);
        }
        let ca = match a_chk {
            Some(c) => *c,
            None => correct_block(plan, mix, a),
        };
        let cb = correct_block_beside_before(plan, mix, b, a, &ca);
        // The score of a copy (lower is better), counted only where the two corrected copies
        // differ: elsewhere both copies score the same, so the ranking does not change.
        // BCH modes: d(c, A) + d(c, B) over each mix's codeword c the copy decoded to (a mix both
        // decoded alike adds the same to both); detect-only modes: the groups whose parity fails.
        let scores = || -> (u32, u32) {
            let (mut s_a, mut s_b) = (0u32, 0u32);
            if plan.detect_only() {
                for m in 0..plan.n_mixes {
                    let mp = &plan.mixes[m];
                    for g in 0..GROUPS_PER_BLOCK {
                        let span = mp.bits_per_group + DETECT_PARITY_BITS;
                        if read_bits(&ca.block, mp.group_start[g], span) == read_bits(&cb.block, mp.group_start[g], span) {
                            continue;
                        }
                        let fails = |c: &CheckOut| {
                            let p = read_bits64(&c.block, mp.prot_at(g), mp.prot_bits);
                            let r = if mp.rest_bits > 0 { read_bits64(&c.block, mp.rest_at(g), mp.rest_bits) } else { 0 };
                            let v = join_group(p, r, mp.bits_per_group, mp.protected) as u128;
                            let pe = get_bit(&c.block, mp.detect_at(g) as usize);
                            let po = get_bit(&c.block, mp.detect_at(g) as usize + 1);
                            (group_parity(v, mp.bits_per_group) != (pe, po)) as u32
                        };
                        s_a += fails(&ca);
                        s_b += fails(&cb);
                    }
                }
            } else if plan.one().is_some() {
                let (mut gca, mut gcb) = ([0u8; one::CW_BYTES], [0u8; one::CW_BYTES]);
                one::gather(plan, &ca.block, &mut gca);
                one::gather(plan, &cb.block, &mut gcb);
                if gca != gcb {
                    let (mut ga, mut gb) = ([0u8; one::CW_BYTES], [0u8; one::CW_BYTES]);
                    one::gather(plan, &a.block, &mut ga);
                    one::gather(plan, &b.block, &mut gb);
                    for i in 0..one::CW_BYTES {
                        s_a += (gca[i] ^ ga[i]).count_ones() + (gca[i] ^ gb[i]).count_ones();
                        s_b += (gcb[i] ^ ga[i]).count_ones() + (gcb[i] ^ gb[i]).count_ones();
                    }
                }
            } else {
                for m in 0..plan.n_mixes {
                    if plan.mixes[m].code.is_none() {
                        continue;
                    }
                    let (mut gca, mut gcb) = ([0u8; 32], [0u8; 32]);
                    gather(plan, m, &ca.block, &mut gca);
                    gather(plan, m, &cb.block, &mut gcb);
                    if gca == gcb {
                        continue;
                    }
                    let (mut ga, mut gb) = ([0u8; 32], [0u8; 32]);
                    gather(plan, m, &a.block, &mut ga);
                    gather(plan, m, &b.block, &mut gb);
                    for i in 0..32 {
                        s_a += (gca[i] ^ ga[i]).count_ones() + (gca[i] ^ gb[i]).count_ones();
                        s_b += (gcb[i] ^ ga[i]).count_ones() + (gcb[i] ^ gb[i]).count_ones();
                    }
                }
            }
            (s_a, s_b)
        };
        // every copy that decodes has its tag checked, whatever the other's verdict; the score
        // chooses among the copies that pass (or, when none does, among those that decoded)
        let mut tags = 0u8;
        // one tag prefix for the period, whichever copy's check made it first
        let mut prefix = a_chk.and_then(|c| c.tag_prefix);
        let mut verdict = |c: &CheckOut, input: &CheckIn, known: Option<bool>| -> bool {
            if c.uncorrectable.is_some() {
                return false;
            }
            known.unwrap_or_else(|| {
                tags += 1;
                tag_matches(plan, key, input.period, &c.block, &mut prefix)
            })
        };
        let ta = verdict(&ca, a, a_chk.map(|c| c.tag_ok));
        // the tag is a function of the bits it covers and the tag byte: where the corrected copies
        // agree on all of those, the verdicts agree, and the second is not computed
        let same_tag_input = ca.uncorrectable.is_none() && cb.uncorrectable.is_none() && {
            let (mut sa, mut sb) = ([0u8; TAG_SCRATCH], [0u8; TAG_SCRATCH]);
            let la = gather_tag_input(plan, &ca.block, &mut sa);
            gather_tag_input(plan, &cb.block, &mut sb);
            sa[..la] == sb[..la] && peek_bits(&ca.block, plan.tag_start, BLOCK_TAG_BITS) == peek_bits(&cb.block, plan.tag_start, BLOCK_TAG_BITS)
        };
        let tb = verdict(&cb, b, same_tag_input.then_some(ta));
        // a copy that decoded beats one that did not; then one whose tag passes beats one whose
        // tag fails; then the lower score (computed only for that last case); a tie (equal
        // scores, or neither decoded) to `tie_to_b`'s side
        let mut tie = false;
        let second = match (ca.uncorrectable.is_none(), cb.uncorrectable.is_none()) {
            (true, true) if ta != tb => tb,
            (true, true) => {
                let (s_a, s_b) = scores();
                tie = s_a == s_b;
                if tie {
                    tie_to_b
                } else {
                    s_b < s_a
                }
            }
            (false, true) => true,
            (true, false) => false,
            (false, false) => {
                tie = true;
                tie_to_b
            }
        };
        let mut out = if second { cb } else { ca };
        out.tag_ok = if second { tb } else { ta };
        PairCheck { out, second, tie, tags }
    }

    }

    /// The pairing path forms no mask of where the two received copies differ (each copy is decoded and scored on its own): in `check_pair_tie`'s source every
    /// XOR has a corrected codeword as one operand (a distance from a copy's own decoded word)
    /// and never two received words (`ga` / `gb` / `ra` / `rb`, `a.block` / `b.block`), and
    /// nothing named as a copy difference exists.
    #[test]
    fn pairing_forms_no_copy_difference() {
        let src = include_str!("lib.rs");
        let start = src.find("pub fn check_pair_tie(").unwrap();
        let end = start + src[start..].find("\n}\n").unwrap();
        let body = &src[start..end];
        let received = |op: &str| ["ga", "gb", "ra", "rb", "a.block", "b.block"].iter().any(|r| op.starts_with(r) && !op.starts_with("gc"));
        let ident = |c: char| c.is_ascii_alphanumeric() || "_.[]".contains(c);
        let mut xors = 0;
        for (n, line) in body.lines().enumerate() {
            let code = line.split("//").next().unwrap();
            assert!(!code.contains("^="), "check_pair_tie line {n}: an XOR assignment: {line}");
            for (k, _) in code.match_indices(" ^ ") {
                let left: std::string::String = code[..k].chars().rev().take_while(|&c| ident(c)).collect::<std::string::String>().chars().rev().collect();
                let right: std::string::String = code[k + 3..].chars().take_while(|&c| ident(c)).collect();
                assert!(!(received(&left) && received(&right)), "check_pair_tie line {n}: two received words XORed ({left} ^ {right}): {line}");
                xors += 1;
            }
        }
        assert!(xors >= 4, "{xors} XORs seen: the scan missed the score code");
        let code: std::string::String = body.lines().map(|l| l.split("//").next().unwrap()).collect::<std::vec::Vec<_>>().join("\n");
        for forbidden in ["one_diff", "diff", "mask"] {
            assert!(!code.contains(forbidden), "{forbidden} in check_pair_tie's code");
        }
    }

    /// `check_pair_tie` against `before::check_pair_tie_before` on one-codeword plans: random
    /// blocks (random group bits through the transmitter), each copy with its own errors at
    /// rates from clean to 3 %, both tie sides, with and without the first copy's check.
    #[test]
    fn one_codeword_pairing_as_before() {
        let sk = StreamKey::with_kind(osrf_crypto::stream::StreamKind::ChaCha20Poly1305, &[9u8; osrf_crypto::KEY_LEN], 31);
        use osrf_link_mode::{HIGH_QUALITY, MAX_QUALITY};
        let mut rows: std::vec::Vec<(&LinkMode, &[Width])> = std::vec![(&STANDARD, &DUAL_STEREO[..]), (&STANDARD, &QUAD_MONO[..]), (&CLEAR, &DUAL_STEREO[..]), (&HIGH_QUALITY, &[Width::Stereo][..]), (&MAX_QUALITY, &[Width::Stereo][..]), (&MAX_QUALITY, &[Width::Mono, Width::Mono][..]), (&RANGE, &DUAL_STEREO[..])];
        if AIR_2M_ON {
            rows.push((&HIGH_QUALITY, &[Width::Stereo; 3][..]));
            rows.push((&MAX_QUALITY, &DUAL_STEREO[..]));
            rows.push((&STANDARD, &QUAD_STEREO[..]));
        }
        let mut rng = Lcg(2026);
        for (mode, layout) in rows {
            // (the ten-bit modes' plans need the `hq` feature)
            let Ok(plan) = BlockPlan::new(mode, layout) else { continue };
            assert!(plan.one().is_some(), "{}", mode.name);
            let mut tx = Transmitter::new(plan, sk.clone());
            let n = plan.bytes();
            let (mut differing, mut second, mut ties) = (0, 0, 0);
            for k in 0..1500u32 {
                let mut e = EncodedBlock::EMPTY;
                for m in 0..plan.n_mixes {
                    let len = plan.mixes[m].bits_per_group;
                    for g in 0..GROUPS_PER_BLOCK {
                        let mut bits = 0u128;
                        for _ in 0..4 {
                            bits = (bits << 32) | (rng.next() as u32) as u128;
                        }
                        e.groups[m][g] = GroupBits { bits: bits & ((1u128 << len) - 1), len: len as u8 };
                    }
                    e.side[m] = (rng.next() & 3) as u8;
                    e.resync[m] = (rng.next() as u32) & ((1u32 << plan.mixes[m].resync_bits) - 1);
                }
                let mut buf = [0u8; MAX_BLOCK_BYTES];
                assert_eq!(tx.pack_block(k, &e, &mut buf), n);
                sk.xor_keystream(k, &mut buf[..n]);
                let ci = CheckIn { period: k, len: n as u16, block: buf };
                let mut c = [ci, ci];
                // per copy a bit error rate of 0, 1, 3, 10 or 30 per mille
                let rates = [0u64, 1, 3, 10, 30];
                let ber = [rates[(k % 5) as usize], rates[((k / 5) % 5) as usize]];
                for (x, r) in c.iter_mut().zip(ber) {
                    for i in 0..n * 8 {
                        if rng.next() % 1000 < r {
                            flip_bit(&mut x.block, i);
                        }
                    }
                }
                if c[0].block[..n] != c[1].block[..n] {
                    differing += 1;
                }
                for tie_to_b in [false, true] {
                    for a_chk in [None, Some(check_block(&plan, 0, &sk, &c[0]))] {
                        let want = before::check_pair_tie_before(&plan, 0, &sk, &c[0], a_chk.as_ref(), &c[1], tie_to_b);
                        let got = check_pair_tie(&plan, 0, &sk, &c[0], a_chk.as_ref(), &c[1], tie_to_b);
                        assert_eq!((got.second, got.tie, got.tags), (want.second, want.tie, want.tags), "{} {:?} p{k} ber {ber:?} tie_to_b {tie_to_b}", mode.name, layout);
                        assert_eq!(
                            (got.out.block, got.out.tag_ok, got.out.uncorrectable, got.out.corrected_mine, got.out.corrected_all, got.out.erased),
                            (want.out.block, want.out.tag_ok, want.out.uncorrectable, want.out.corrected_mine, want.out.corrected_all, want.out.erased),
                            "{} {:?} p{k} ber {ber:?} tie_to_b {tie_to_b}", mode.name, layout
                        );
                        second += got.second as usize;
                        ties += got.tie as usize;
                    }
                }
            }
            assert!(differing > 1000 && second > 100 && ties > 100, "{}: {differing} differing, {second} second, {ties} ties", mode.name);
        }
    }

    #[test]
    fn pairing_shortcuts_choose_as_the_full_decision_does() {
        use osrf_crypto::stream::StreamKind;
        for kind in [StreamKind::ChaCha20Poly1305, StreamKind::Aes128] {
            let sk = StreamKey::with_kind(kind, &[5u8; osrf_crypto::KEY_LEN], 77);
            for (mode, layout) in [(&STANDARD, &DUAL_STEREO[..]), (&RANGE, &DUAL_STEREO[..]), (&STANDARD, &QUAD_MONO[..]), (&LOW_LATENCY, &DUAL_STEREO[..]), (&DIRECT, &DUAL_STEREO[..])] {
                let plan = BlockPlan::new(mode, layout).unwrap();
                let mut encs: Vec<Box<dyn Both>> = layout.iter().map(|&w| make(mode.codec(w))).collect();
                let mut tx = Transmitter::new(plan, sk.clone());
                let mut rng = Lcg(23);
                let mut differing = 0;
                for k in 0..3000u32 {
                    let audio: Vec<MixBlock> = (0..plan.n_mixes).map(|i| tone_block(k as usize + 3 * i, 0.4)).collect();
                    let mut buf = [0u8; MAX_BLOCK_BYTES];
                    let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
                    let n = tx.encode_block(k, &mut er, &audio, &mut buf);
                    let mut block = buf;
                    sk.xor_keystream(k, &mut block[..n]);
                    let ci = CheckIn { period: k, len: n as u16, block };
                    let mut c = [ci, ci];
                    // per copy a bit error rate from 0 to 3 %, so every case comes up
                    let ber = [(k % 7) as u64 * 5, (k % 5) as u64 * 7];
                    for (x, r) in c.iter_mut().zip(ber) {
                        for i in 0..n * 8 {
                            if rng.next() % 1000 < r {
                                flip_bit(&mut x.block, i);
                            }
                        }
                    }
                    if c[0].block[..n] == c[1].block[..n] {
                        continue;
                    }
                    differing += 1;
                    let (want_second, want) = check_pair_reference(&plan, 0, &sk, &c[0], &c[1]);
                    for a_chk in [None, Some(check_block(&plan, 0, &sk, &c[0]))] {
                        let got = check_pair_reusing(&plan, 0, &sk, &c[0], a_chk.as_ref(), &c[1]);
                        assert_eq!(got.second, want_second, "{} {kind:?} p{k}", mode.name);
                        assert_eq!(
                            (got.out.block[..n] == want.block[..n], got.out.tag_ok, got.out.uncorrectable, got.out.corrected_mine),
                            (true, want.tag_ok, want.uncorrectable, want.corrected_mine),
                            "{} {kind:?} p{k}", mode.name
                        );
                    }
                }
                assert!(differing > 2000, "{}: {differing}", mode.name);
            }
        }
    }

    #[test]
    fn pairing_in_detect_modes_plays_the_copy_with_fewer_failed_groups() {
        // low_latency: A hit in groups 1 and 2, B in group 3 (data bits): B plays, one group
        // concealed; the other way round, A.
        let plan = BlockPlan::new(&LOW_LATENCY, &DUAL_STEREO).unwrap();
        let mut encs: Vec<Box<dyn Both>> = DUAL_STEREO.iter().map(|&w| make(LOW_LATENCY.codec(w))).collect();
        let mut tx = Transmitter::new(plan, open_key());
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let mut dec = make(LOW_LATENCY.codec(Width::Stereo));
        let mut out = MixBlock::SILENCE;
        let mp = plan.mixes[0];
        for k in 0..100u32 {
            let (raw, n) = air_block(plan, &mut tx, &mut encs, k);
            let (mut a, mut b) = (raw, raw);
            // the keystream is XOR: flipping a masked bit flips the same unmasked bit
            flip_bit(&mut a, (mp.prot_at(1) + 2) as usize);
            flip_bit(&mut a, (mp.prot_at(2) + 2) as usize);
            flip_bit(&mut b, (mp.prot_at(3) + 4) as usize);
            let (first, second) = if k % 2 == 0 { (a, b) } else { (b, a) };
            rx.offer(k, &first[..n]);
            rx.offer(k, &second[..n]);
            let o = rx.take(k, dec.as_mut() as &mut dyn Decoder, &mut out);
            assert_eq!(o, Outcome::Decoded { corrected: 0, concealed: 1 }, "p{k}");
        }
        assert_eq!(rx.stats.paired, 100);
        assert_eq!(rx.stats.alternates, 50, "the second copy played when it was B");
    }

    /// Pairing against selection (check the first copy, the second only if it fails: what the
    /// receiver did before) at random bit errors on both copies (independent, as two antennas'
    /// noise is): blocks lost (failed or bad tag) and, of those that play, groups concealed and
    /// bits of our mix still wrong.  Printed; asserted that pairing never loses more blocks
    /// than selection (it plays one whole copy too, so its gain is small: it only differs when
    /// both copies decode, to different blocks).
    #[test]
    fn pairing_against_selection_at_random_bit_errors() {
        for (mode, label) in [(&STANDARD, "standard"), (&RANGE, "range"), (&LOW_LATENCY, "low_latency")] {
            let plan = BlockPlan::new(mode, &DUAL_STEREO).unwrap();
            let mut encs: Vec<Box<dyn Both>> = DUAL_STEREO.iter().map(|&w| make(mode.codec(w))).collect();
            let mut tx = Transmitter::new(plan, open_key());
            let mp = plan.mixes[0];
            let mut rng = Lcg(11);
            std::println!("{label}, 4000 blocks: BER | blocks lost: one copy / selection / pairing | groups concealed (of played blocks) | wrong bits of mix 0 per played block");
            for ber in [1e-3f64, 3e-3, 1e-2, 2e-2, 3e-2] {
                let blocks = 4000u32;
                let (mut lost, mut conc, mut bad) = ([0u32; 3], [0u32; 3], [0u32; 3]);
                for k in 0..blocks {
                    let (raw, n) = air_block(plan, &mut tx, &mut encs, k);
                    let clean = check_in(k, &raw, n);
                    let want = check_block(&plan, 0, &open_key(), &clean).block;
                    let mut copies = [clean, clean];
                    for c in copies.iter_mut() {
                        for i in 0..n * 8 {
                            if ((rng.next() % 1_000_000) as f64) < ber * 1e6 {
                                flip_bit(&mut c.block, i);
                            }
                        }
                    }
                    let one = check_block(&plan, 0, &open_key(), &copies[0]);
                    let ok = |c: &CheckOut| c.uncorrectable.is_none() && c.tag_ok;
                    let sel = if ok(&one) { one } else { check_block(&plan, 0, &open_key(), &copies[1]) };
                    let comb = check_pair(&plan, 0, &open_key(), &copies[0], &copies[1]).out;
                    for (j, c) in [one, sel, comb].iter().enumerate() {
                        if !ok(c) {
                            lost[j] += 1;
                            continue;
                        }
                        for g in 0..GROUPS_PER_BLOCK {
                            let value = |blk: &[u8]| {
                                let p = read_bits64(blk, mp.prot_at(g), mp.prot_bits);
                                let r = if mp.rest_bits > 0 { read_bits64(blk, mp.rest_at(g), mp.rest_bits) } else { 0 };
                                join_group(p, r, mp.bits_per_group, mp.protected) as u128
                            };
                            let (v, w) = (value(&c.block), value(&want));
                            if plan.detect_only() {
                                let pe = get_bit(&c.block, mp.detect_at(g) as usize);
                                let po = get_bit(&c.block, mp.detect_at(g) as usize + 1);
                                if group_parity(v, mp.bits_per_group) != (pe, po) {
                                    conc[j] += 1;
                                    continue;
                                }
                            }
                            bad[j] += (v ^ w).count_ones();
                        }
                    }
                }
                let per = |j: usize| bad[j] as f64 / (blocks - lost[j]).max(1) as f64;
                std::println!(
                    "  {ber:.0e} | {:5} / {:5} / {:5} | {:5} / {:5} / {:5} | {:.2} / {:.2} / {:.2}",
                    lost[0], lost[1], lost[2], conc[0], conc[1], conc[2], per(0), per(1), per(2)
                );
                assert!(lost[2] <= lost[1], "{label} {ber}: pairing lost {} > selection {}", lost[2], lost[1]);
            }
        }
    }

    /// Host timing, not run by default: a paired take's extra work against one block's check,
    /// per mode, at a bit error rate that makes most copies differ.
    #[test]
    #[ignore]
    fn pairing_cost_against_one_check() {
        use osrf_crypto::stream::StreamKind;
        let sk = StreamKey::with_kind(StreamKind::ChaCha20Poly1305, &[5u8; osrf_crypto::KEY_LEN], 77);
        for (mode, label) in [(&STANDARD, "standard"), (&RANGE, "range"), (&LOW_LATENCY, "low_latency"), (&DIRECT, "direct")] {
            let plan = BlockPlan::new(mode, &DUAL_STEREO).unwrap();
            let mut encs: Vec<Box<dyn Both>> = DUAL_STEREO.iter().map(|&w| make(mode.codec(w))).collect();
            let mut tx = Transmitter::new(plan, sk.clone());
            let mut rng = Lcg(5);
            let mut pairs = Vec::new();
            for k in 0..2000u32 {
                let audio: Vec<MixBlock> = (0..plan.n_mixes).map(|i| tone_block(k as usize + 3 * i, 0.4)).collect();
                let mut buf = [0u8; MAX_BLOCK_BYTES];
                let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
                let n = tx.encode_block(k, &mut er, &audio, &mut buf);
                let mut block = buf;
                sk.xor_keystream(k, &mut block[..n]);
                let ci = CheckIn { period: k, len: n as u16, block };
                let mut c = [ci, ci];
                for x in c.iter_mut() {
                    for i in 0..n * 8 {
                        if rng.next() % 1000 < 3 {
                            flip_bit(&mut x.block, i);
                        }
                    }
                }
                pairs.push(c);
            }
            let reps = 20;
            let time = |f: &dyn Fn(&[CheckIn; 2], &CheckOut) -> bool, chks: &[CheckOut]| {
                let t0 = std::time::Instant::now();
                let mut sink = 0u32;
                for _ in 0..reps {
                    for (c, a) in pairs.iter().zip(chks.iter()) {
                        sink += f(c, a) as u32;
                    }
                }
                (t0.elapsed().as_secs_f64(), sink)
            };
            let chks: Vec<CheckOut> = pairs.iter().map(|c| check_block(&plan, 0, &sk, &c[0])).collect();
            let no_prefix: Vec<CheckOut> = chks.iter().map(|c| CheckOut { tag_prefix: None, ..*c }).collect();
            let (one, _) = time(&|c, _| check_block(&plan, 0, &sk, &c[0]).tag_ok, &chks);
            let (fresh, _) = time(&|c, a| check_pair_reusing(&plan, 0, &sk, &c[0], Some(a), &c[1]).out.tag_ok, &no_prefix);
            let (reused, _) = time(&|c, a| check_pair_reusing(&plan, 0, &sk, &c[0], Some(a), &c[1]).out.tag_ok, &chks);
            std::println!("{label} (chacha): a paired take's extra work = {:.2} x one block's check with the tag prefix made again, {:.2} x reused", fresh / one, reused / one);
        }
    }

    /// Blocks under periods far ahead of the takes (a radio that slipped its numbering) fill
    /// slots no take reaches: the real periods landing in those slots after them are kept, and
    /// a far-ahead block arriving over a real one waiting does not replace it.  Until
    /// 2026-10-15 every such slot turned its real periods away as stale for good.
    #[test]
    fn far_ahead_blocks_do_not_hold_slots() {
        let plan = BlockPlan::new(&DIRECT, &DUAL_STEREO).unwrap();
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let b = [0u8; MAX_BLOCK_BYTES];
        let mut dec = make(DIRECT.codec(Width::Stereo));
        let mut out = MixBlock::SILENCE;
        assert!(rx.offer(1000, &b));
        rx.take(1000, dec.as_mut() as &mut dyn Decoder, &mut out);
        // a slipped radio's run, ten million periods on: every slot taken
        for k in 0..PENDING_DEPTH as u32 {
            rx.offer(10_001_000 + k, &b);
        }
        // the stream goes on: every period kept and found by its take
        for p in 1001..1001 + 3 * PENDING_DEPTH as u32 {
            assert!(rx.offer(p, &b), "p{p} turned away");
            assert!(rx.has(p));
            rx.take(p, dec.as_mut() as &mut dyn Decoder, &mut out);
        }
        assert_eq!(rx.stats.stale, 0);
        assert_eq!(rx.stats.lost, 0);
        assert_eq!(rx.stats.evicted, PENDING_DEPTH as u32);
        // a far-ahead block over a period still to be taken: refused, the period kept
        let p = 1001 + 3 * PENDING_DEPTH as u32;
        assert!(rx.offer(p, &b));
        assert!(!rx.offer(p + 10_000_000 - 10_000_000 % PENDING_DEPTH as u32, &b));
        assert!(rx.has(p));
        // blocks a playout-driven pack's lead ahead (a few frames) are kept as before, and a
        // slot holding one still turns an older period landing there away
        assert!(rx.offer(p + 40, &b));
        assert!(!rx.offer(p + 40 - PENDING_DEPTH as u32, &b));
        assert_eq!(rx.stats.stale, 1);
    }

    /// Review (2026-10-15): `far_ahead_blocks_do_not_hold_slots` across the u32 wrap of the
    /// period numbering (16.6 days of a rack's uptime at 3000 periods a second).
    #[test]
    fn review_far_ahead_eviction_across_the_period_wrap() {
        let plan = BlockPlan::new(&DIRECT, &DUAL_STEREO).unwrap();
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let b = [0u8; MAX_BLOCK_BYTES];
        let mut dec = make(DIRECT.codec(Width::Stereo));
        let mut out = MixBlock::SILENCE;
        let start = u32::MAX - 100;
        assert!(rx.offer(start, &b));
        rx.take(start, dec.as_mut() as &mut dyn Decoder, &mut out);
        for k in 0..PENDING_DEPTH as u32 {
            rx.offer(start.wrapping_add(10_000_000 + k), &b);
        }
        let mut p = start.wrapping_add(1);
        for _ in 0..3 * PENDING_DEPTH as u32 {
            assert!(rx.offer(p, &b), "p{p} turned away");
            assert!(rx.has(p));
            rx.take(p, dec.as_mut() as &mut dyn Decoder, &mut out);
            p = p.wrapping_add(1);
        }
        assert_eq!((rx.stats.stale, rx.stats.lost), (0, 0));
    }

    /// Review (2026-10-15): a block handed up under a period 64..127 ahead of the takes (a
    /// smaller slip than `far_ahead_blocks_do_not_hold_slots`'s) is still "near", so it keeps its
    /// slot over the real period landing there: that period is turned away stale and lost.
    /// A known limit, not fixed: ignored until it is (Jacob left finding 4 as is, 2026-10-15).
    #[test]
    #[ignore = "known limit, not fixed: slips of 64..127 periods cost a period, larger ones resync (review finding 4, left as is 2026-10-15)"]
    fn review_slip_inside_the_near_window_costs_a_period() {
        let plan = BlockPlan::new(&DIRECT, &DUAL_STEREO).unwrap();
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let b = [0u8; MAX_BLOCK_BYTES];
        let mut dec = make(DIRECT.codec(Width::Stereo));
        let mut out = MixBlock::SILENCE;
        assert!(rx.offer(1000, &b));
        rx.take(1000, dec.as_mut() as &mut dyn Decoder, &mut out);
        // a slipped copy of period 1003, labelled 1003 + 100
        rx.offer(1103, &b);
        for p in 1001..1001 + 3 * PENDING_DEPTH as u32 {
            rx.offer(p, &b);
            rx.take(p, dec.as_mut() as &mut dyn Decoder, &mut out);
        }
        assert_eq!((rx.stats.stale, rx.stats.lost), (0, 0), "stale, lost");
    }

    /// When the two copies of a period tie (their codewords and tag agree, and
    /// they differ in unprotected bits only), the take plays the preferred radio's copy whole,
    /// its own unprotected bits included, whichever copy was offered first, whether the second
    /// came before the take or after it began, and muted too (the choice is made, nothing
    /// plays).  Until 2026-10-18 the tie went to the copy offered first.  Also: a tie where
    /// neither copy is the preferred one's, and two copies from the same radio, go to the first.
    #[test]
    fn pairing_ties_go_to_the_preferred_radio() {
        // a mode with unprotected bits: since 2026-10-24 no shipping BCH mode has any (every bit
        // under the one codeword, `docs/link/detect_all.md`), so `standard`'s family-7 form (the
        // codeword over the low band only), kept as a lab variant; the pairing code is the same
        const TIE_MODE: osrf_link_mode::LinkMode = osrf_link_mode::lab::STANDARD_1CW_S;
        let plan = BlockPlan::new(&TIE_MODE, &DUAL_STEREO).unwrap();
        let mp = plan.mixes[0];
        assert!(mp.rest_bits > 0, "the tie mode has unprotected bits");
        // one unprotected bit of mix 0 each: group 1's in A's copy, group 2's in B's
        let (flip_a, flip_b) = (mp.rest_at(1) as usize, mp.rest_at(2) as usize);
        for preferred in [0u8, 1] {
            for b_first in [false, true] {
                for after_begin in [false, true] {
                    for muted in [false, true] {
                        let what = std::format!("preferred {preferred}, B first {b_first}, second after the take began {after_begin}, muted {muted}");
                        let mut encs: Vec<Box<dyn Both>> = DUAL_STEREO.iter().map(|&w| make(TIE_MODE.codec(w))).collect();
                        let mut tx = Transmitter::new(plan, open_key());
                        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
                        rx.set_preferred(preferred);
                        rx.set_blocked(muted);
                        // the reference: the preferred radio's copy alone
                        let mut want_rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
                        let (mut dec, mut want_dec) = (make(TIE_MODE.codec(Width::Stereo)), make(TIE_MODE.codec(Width::Stereo)));
                        let (mut out, mut want_out) = (MixBlock::SILENCE, MixBlock::SILENCE);
                        for k in 0..60u32 {
                            let (raw, n) = air_block(plan, &mut tx, &mut encs, k);
                            let (mut a, mut b) = (raw, raw);
                            flip_bit(&mut a, flip_a);
                            flip_bit(&mut b, flip_b);
                            let copies = [(0u8, a), (1u8, b)];
                            let (first, second) = if b_first { (copies[1], copies[0]) } else { (copies[0], copies[1]) };
                            let want = copies[preferred as usize].1;
                            want_rx.offer(k, &want[..n]);
                            want_rx.take(k, want_dec.as_mut() as &mut dyn Decoder, &mut want_out);
                            assert!(rx.offer_from(k, &first.1[..n], first.0), "{what} p{k}");
                            let outcome = if !after_begin {
                                assert!(!rx.offer_from(k, &second.1[..n], second.0), "{what} p{k}");
                                rx.take(k, dec.as_mut() as &mut dyn Decoder, &mut out)
                            } else {
                                match rx.take_begin(k) {
                                    TakeBegin::Check(input) => {
                                        let chk = check_block(&plan, 0, &open_key(), &input);
                                        assert!(!rx.offer_from(k, &second.1[..n], second.0), "{what} p{k}");
                                        rx.take_finish(&input, &chk, dec.as_mut() as &mut dyn Decoder, &mut out)
                                    }
                                    TakeBegin::Lost => panic!("{what} p{k} offered"),
                                }
                            };
                            if muted {
                                assert!(matches!(outcome, Outcome::Muted), "{what} p{k}: {outcome:?}");
                            } else if k > 0 {
                                assert!(matches!(outcome, Outcome::Decoded { .. }), "{what} p{k}: {outcome:?}");
                                assert_eq!(out, want_out, "{what} p{k}: played other audio than the preferred radio's copy");
                            }
                        }
                        assert_eq!(rx.stats.paired, 60, "{what}");
                        assert_eq!(rx.stats.ties, 60, "{what}");
                        assert_eq!(rx.stats.alternates, 0, "{what}: no copy won outright");
                        assert_eq!(rx.stats.tie_played[preferred as usize], 60, "{what}");
                        assert_eq!(rx.stats.tie_seconds, if b_first == (preferred == 0) { 60 } else { 0 }, "{what}");
                    }
                }
            }
        }
        // a tie where neither copy is the preferred radio's, or both copies from one radio: the first
        let mut encs: Vec<Box<dyn Both>> = DUAL_STEREO.iter().map(|&w| make(TIE_MODE.codec(w))).collect();
        let mut tx = Transmitter::new(plan, open_key());
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let mut dec = make(TIE_MODE.codec(Width::Stereo));
        let mut out = MixBlock::SILENCE;
        rx.set_preferred(1);
        for k in 0..10u32 {
            let (raw, n) = air_block(plan, &mut tx, &mut encs, k);
            let (mut a, mut b) = (raw, raw);
            flip_bit(&mut a, flip_a);
            flip_bit(&mut b, flip_b);
            rx.offer_from(k, &a[..n], 0);
            rx.offer_from(k, &b[..n], 0);
            rx.take(k, dec.as_mut() as &mut dyn Decoder, &mut out);
        }
        assert_eq!((rx.stats.ties, rx.stats.tie_seconds, rx.stats.tie_played), (10, 0, [10, 0]));
        // the pure check: a tie goes to `tie_to_b`'s side; a copy that decodes better wins
        // whatever `tie_to_b` says; neither decoding is a tie too
        let mut tx = Transmitter::new(plan, open_key());
        let (raw, n) = air_block(plan, &mut tx, &mut encs, 0);
        let clean = check_in(0, &raw, n);
        let (mut a, mut b) = (clean, clean);
        flip_bit(&mut a.block, flip_a);
        flip_bit(&mut b.block, flip_b);
        for tie_to_b in [false, true] {
            let pc = check_pair_tie(&plan, 0, &open_key(), &a, None, &b, tie_to_b);
            assert!(pc.tie && pc.second == tie_to_b && pc.out.tag_ok, "tie_to_b {tie_to_b}");
            let want = check_block(&plan, 0, &open_key(), if tie_to_b { &b } else { &a });
            assert_eq!(pc.out.block[..n], want.block[..n], "tie_to_b {tie_to_b}: that copy's own bits");
            // A beyond its code (or, now and then, miscorrected to a codeword whose tag
            // fails): B wins outright either way
            let t = plan.one().unwrap().code.corrects();
            let mut a1 = a;
            for i in [1u32, 5, 9, 13, 17].into_iter().take(t + 1) {
                flip_bit(&mut a1.block, (mp.prot_at(0) + i) as usize);
            }
            let c1 = check_block(&plan, 0, &open_key(), &a1);
            assert!(c1.uncorrectable.is_some() || !c1.tag_ok, "A beyond its code");
            let pc = check_pair_tie(&plan, 0, &open_key(), &a1, None, &b, tie_to_b);
            assert!(!pc.tie && pc.second, "tie_to_b {tie_to_b}: the better copy");
            let pc = check_pair_tie(&plan, 0, &open_key(), &b, None, &a1, tie_to_b);
            assert!(!pc.tie && !pc.second, "tie_to_b {tie_to_b}: the better copy, first");
            // neither decodes
            let (mut a2, mut b2) = (a, b);
            for i in [1u32, 5, 9, 13, 17].into_iter().take(t + 1) {
                flip_bit(&mut a2.block, (mp.prot_at(0) + i) as usize);
                flip_bit(&mut b2.block, (mp.prot_at(1) + i) as usize);
            }
            assert!(check_block(&plan, 0, &open_key(), &a2).uncorrectable.is_some() && check_block(&plan, 0, &open_key(), &b2).uncorrectable.is_some());
            let pc = check_pair_tie(&plan, 0, &open_key(), &a2, None, &b2, tie_to_b);
            assert!(pc.tie && pc.second == tie_to_b && pc.out.uncorrectable.is_some(), "tie_to_b {tie_to_b}: neither decodes");
        }
    }

    #[test]
    fn diversity_dedup_and_stale_handling() {
        let plan = BlockPlan::new(&DIRECT, &DUAL_STEREO).unwrap();
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let b = [0u8; MAX_BLOCK_BYTES];
        assert!(rx.offer(5, &b));
        assert!(!rx.offer(5, &b), "second branch copy is a duplicate");
        assert!(rx.offer(4, &b), "an older period not yet played is fine");
        assert_eq!(rx.pending(), 2);
        let mut dec = make(DIRECT.codec(Width::Stereo));
        let mut out = MixBlock::SILENCE;
        rx.take(5, dec.as_mut() as &mut dyn Decoder, &mut out);
        assert_eq!(rx.pending(), 0, "period 4 is past the playout");
        assert!(!rx.offer(3, &b), "older than the last one played is stale");
        assert_eq!((rx.stats.duplicates, rx.stats.stale), (1, 1));
        assert!(!rx.offer(6, &b[..0]), "empty block refused");
        // Fill the buffer and check eviction keeps the newest.
        for p in 10..10 + PENDING_DEPTH as u32 + 4 {
            rx.offer(p, &b);
        }
        assert_eq!(rx.pending(), PENDING_DEPTH);
        assert_eq!(rx.newest(), Some(10 + PENDING_DEPTH as u32 + 3));
    }

    /// Bench: decode blocks captured off the air (`OSRF_AIR_BLOCKS` = lines of
    /// `<period> <76 hex chars>` from the pin capture, `OSRF_AIR_KEYS` = comma-separated
    /// 64-hex keys to try) with the standard one-stereo plan and print the outcome tally.
    #[test]
    fn decode_air_capture() {
        let Ok(path) = std::env::var("OSRF_AIR_BLOCKS") else { return };
        let keys = std::env::var("OSRF_AIR_KEYS").unwrap_or_default();
        let text = std::fs::read_to_string(path).unwrap();
        let blocks: Vec<(u32, Vec<u8>)> = text
            .lines()
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                let p: u32 = it.next()?.parse().ok()?;
                let h = it.next()?;
                let b: Vec<u8> = (0..h.len() / 2).map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap()).collect();
                Some((p, b))
            })
            .collect();
        std::println!("{} blocks, periods {}..{}", blocks.len(), blocks.first().map(|b| b.0).unwrap_or(0), blocks.last().map(|b| b.0).unwrap_or(0));
        const ONE: [Width; 1] = [Width::Stereo];
        for (ki, kh) in keys.split(',').enumerate() {
            let mut key = [0u8; osrf_crypto::KEY_LEN];
            for i in 0..key.len().min(kh.len() / 2) {
                key[i] = u8::from_str_radix(&kh[2 * i..2 * i + 2], 16).unwrap();
            }
            for kid in [1u32, 0] {
                let plan = BlockPlan::new(&STANDARD, &ONE[..]).unwrap();
                let mut rx = Receiver::new(plan, StreamKey::new(&key, kid), 0, Listen::Stereo);
                let mut dec = make(STANDARD.codec(Width::Stereo));
                let mut out = MixBlock::SILENCE;
                let mut tally: std::collections::BTreeMap<std::string::String, u32> = Default::default();
                for (p, b) in &blocks {
                    let n = b.len().min(SLOT_1M);
                    rx.offer(*p, &b[..n]);
                    let o = rx.take(*p, dec.as_mut() as &mut dyn Decoder, &mut out);
                    let name = std::format!("{o:?}");
                    let name = std::string::String::from(name.split(|c| c == ' ' || c == '{').next().unwrap());
                    *tally.entry(name).or_default() += 1;
                }
                std::println!("key {ki} id {kid}: {tally:?}; observed descriptor {:?}", rx.observed);
            }
        }
    }

    #[test]
    fn plan_mismatch_is_reported_not_decoded() {
        // the rack runs `range` as generation 1, the pack `standard` as generation 0
        let plan_tx = BlockPlan::new(&RANGE, &DUAL_STEREO).unwrap().with_generation(1);
        let plan_rx = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
        let run = |known: bool| {
            let mut encs: Vec<Box<dyn Both>> = DUAL_STEREO.iter().map(|&w| make(RANGE.codec(w))).collect();
            let mut dec = make(STANDARD.codec(Width::Stereo));
            let mut tx = Transmitter::new(plan_tx, open_key());
            let mut rx = Receiver::new(plan_rx, open_key(), 0, Listen::Stereo);
            if known {
                // the beacon described generation 1
                rx.set_entries([plan_rx.plan_entry(), plan_tx.plan_entry()]);
            }
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            let audio = [tone_block(0, 0.3); 2];
            let mut out = MixBlock::SILENCE;
            let mut outcomes = Vec::new();
            for k in 0..MISMATCH_RUN + 2 {
                let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
                let n = tx.encode_block(k, &mut er, &audio, &mut buf);
                // The slot is fixed-size on air: pad to the stream slot's bytes.
                assert!(n <= SLOT_1M);
                assert!(rx.offer(k, &buf[..SLOT_1M]));
                outcomes.push(rx.take(k, dec.as_mut() as &mut dyn Decoder, &mut out));
            }
            (outcomes, rx.observed)
        };
        let (o, observed) = run(true);
        assert!(
            matches!(o[0], Outcome::Uncorrectable | Outcome::BadTag),
            "a lone mismatch is a hit, got {:?}",
            o[0]
        );
        assert_eq!(o[MISMATCH_RUN as usize - 1], Outcome::PlanMismatch);
        assert_eq!(observed.map(|d| d >> 6), Some(1));
        // a generation no beacon described is never believed: only a failed block, never decoded
        let (o, observed) = run(false);
        assert!(o.iter().all(|x| matches!(x, Outcome::Uncorrectable | Outcome::BadTag)), "{o:?}");
        assert_eq!(observed, None);
    }

    #[test]
    fn a_muted_receiver_conceals_and_decodes_nothing() {
        let plan = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
        let mut encs: Vec<Box<dyn Both>> = DUAL_STEREO.iter().map(|&w| make(STANDARD.codec(w))).collect();
        let mut dec = make(STANDARD.codec(Width::Stereo));
        let mut tx = Transmitter::new(plan, open_key());
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
        let mut buf = [0u8; MAX_BLOCK_BYTES];
        let audio = [tone_block(0, 0.3); 2];
        let mut take = |rx: &mut Receiver, k: u32| {
            let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| &mut **e as &mut dyn Encoder).collect();
            tx.encode_block(k, &mut er, &audio, &mut buf);
            rx.offer(k, &buf[..SLOT_1M]);
            let mut out = MixBlock::SILENCE;
            let o = rx.take(k, dec.as_mut() as &mut dyn Decoder, &mut out);
            (o, out)
        };
        for k in 0..4 {
            take(&mut rx, k);
        }
        assert!(matches!(take(&mut rx, 4).0, Outcome::Decoded { .. }));
        rx.set_blocked(true);
        assert!(!rx.can_speculate());
        for k in 5..10 {
            let (o, out) = take(&mut rx, k);
            assert_eq!(o, Outcome::Muted);
            assert!(out.left.iter().flatten().all(|&v| v == 0), "muted output is silence");
        }
        assert_eq!(rx.stats.muted, 5);
        // unmuted: re-armed, the next good block is concealed and the one after plays
        rx.set_blocked(false);
        assert_eq!(take(&mut rx, 10).0, Outcome::Rearmed);
        assert!(matches!(take(&mut rx, 11).0, Outcome::Decoded { .. }));
    }

    #[test]
    fn listen_left_and_sum_and_mono() {
        let plan = BlockPlan::new(&DIRECT, &QUAD_MONO).unwrap();
        // A mono mix with a stereo preference resolves to Mono.
        let mut rx2 = Receiver::new(plan, open_key(), 2, Listen::Right);
        assert_eq!(rx2.effective_listen(), Listen::Mono);
        rx2.set_listen(Listen::Sum);
        assert_eq!(rx2.effective_listen(), Listen::Mono);
        let plan = BlockPlan::new(&DIRECT, &DUAL_STEREO).unwrap();
        // Stereo mix 0, listen Left → both channels equal left.
        let mut encs: Vec<Box<dyn Both>> =
            DUAL_STEREO.iter().map(|&w| make(DIRECT.codec(w))).collect();
        let mut dec = make(DIRECT.codec(Width::Stereo));
        let mut tx = Transmitter::new(plan, open_key());
        let mut rx = Receiver::new(plan, open_key(), 0, Listen::Left);
        let mut buf = [0u8; MAX_BLOCK_BYTES];
        let mut out = MixBlock::SILENCE;
        for k in 0..50 {
            let audio = [tone_block(k, 0.5), tone_block(k, 0.2)];
            let mut er: Vec<&mut dyn Encoder> = encs
                .iter_mut()
                .map(|e| &mut **e as &mut dyn Encoder)
                .collect();
            let n = tx.encode_block(k as u32, &mut er, &audio, &mut buf);
            rx.offer(k as u32, &buf[..n]);
            rx.take(k as u32, dec.as_mut() as &mut dyn Decoder, &mut out);
        }
        assert_eq!(out.left, out.right);
        assert!(out.left.iter().flatten().any(|&v| v != 0));
    }

    // ---- every row of the layout table (docs/link/layouts_any.md; the ~2 Mb/s rows since
    // `air-2m-quad`, docs/link/air_2m_quad.md) ----

    use osrf_link_mode::Width::{Mono as M, Stereo as S};
    const SMM: [Width; 3] = [S, M, M];
    const MSM: [Width; 3] = [M, S, M];
    const MMS: [Width; 3] = [M, M, S];
    const SMMSS: [Width; 5] = [S, M, M, S, S];

    /// How many fields claim each bit of `plan`'s block.
    fn coverage(plan: &BlockPlan) -> Vec<u8> {
        let mut owner = std::vec![0u8; plan.total_bits as usize];
        let mut mark = |from: u32, n: u32| {
            for b in from..from + n {
                owner[b as usize] += 1;
            }
        };
        mark(0, BLOCK_DESC_BITS);
        let detect = plan.detect_only();
        for i in 0..plan.n_mixes {
            let m = plan.mixes[i];
            mark(m.side_start, m.side_bits);
            mark(m.resync_start, m.resync_bits);
            for g in 0..GROUPS_PER_BLOCK {
                mark(m.group_start[g], m.bits_per_group + if detect { DETECT_PARITY_BITS } else { 0 });
            }
            if m.code.is_some() {
                mark(m.parity_start, m.parity_bits);
            }
        }
        if let Some(o) = plan.one() {
            mark(o.start, o.parity_bits());
        }
        mark(plan.tag_start, BLOCK_TAG_BITS);
        owner
    }

    /// Every (mode, row) pair the profile table has, but PCM's.
    fn every_profile() -> impl Iterator<Item = (&'static LinkMode, &'static [Width])> {
        osrf_link_mode::profiles::REGISTRY.iter().filter(|p| p.mode.fec != Fec::PcmUep).map(|p| (p.mode, p.layout))
    }

    /// The table's rows: every bit of every (mode, row) plan belongs to exactly one field; the
    /// side fields are exactly the stereo mixes past the descriptor's two positions; the BCH
    /// modes have one codeword over every mix and no per-mix code (`range` and `direct`'s
    /// within [`osrf_link_mode::FILL_T_MAX`]); the plan and the control bit fit the 1 Mb/s
    /// block exactly when `fits_profile` says so, and the ~2 Mb/s block always.
    #[test]
    fn every_row_plans_every_bit_once() {
        let mut n = 0;
        for (m, l) in every_profile() {
            let p = BlockPlan::new(m, l).unwrap_or_else(|e| panic!("{} {l:?}: {e:?}", m.name));
            assert_eq!(p.total_bits + osrf_link_mode::BLOCK_HEADER_BITS, m.bits_per_block(l), "{} {l:?}", m.name);
            assert!(coverage(&p).iter().all(|&c| c == 1), "{} {l:?}", m.name);
            for i in 0..p.n_mixes {
                let x = p.mixes[i];
                let want = if l[i] == Width::Stereo && i >= osrf_link_mode::DESC_SIDE_MIXES { 2 } else { 0 };
                assert_eq!(x.side_bits, want, "{} {l:?} mix {i}", m.name);
                assert_eq!(x.side_start + x.side_bits, x.resync_start, "{} {l:?} mix {i}", m.name);
                assert!(x.code.is_none(), "{} {l:?}: a per-mix code", m.name);
            }
            match m.fec {
                Fec::DetectOnly => assert!(p.one().is_none() && p.detect_only()),
                _ => {
                    let o = p.one().unwrap_or_else(|| panic!("{} {l:?}: no codeword", m.name));
                    assert_eq!(o.covered, m.one_codeword_data_bits(l));
                    if m.one_codeword == Some(osrf_link_mode::OneCodeword::Fill) {
                        assert!(o.code.corrects() as u32 <= osrf_link_mode::FILL_T_MAX, "{} {l:?}", m.name);
                    }
                }
            }
            let fits_1m = m.fits_profile(l, &osrf_link_mode::radio::SI4463_DUAL_1M);
            assert_eq!(p.total_bits < SLOT_1M as u32 * 8, fits_1m, "{} {l:?}", m.name);
            assert!(p.total_bits < 79 * 8, "{} {l:?}", m.name);
            if fits_1m {
                assert!(p.bytes() <= SLOT_1M);
            }
            assert_eq!(p.profile().map(|q| q.id), osrf_link_mode::profiles::find(m, l).map(|q| q.id));
            n += 1;
        }
        assert_eq!(n, osrf_link_mode::profiles::COUNT - 1);
        // a few offsets: `[M, M, S]` at 1 Mb/s, mix 2's side info in its own field before its
        // resync field (the descriptor's two positions are the mono mixes')
        let q = BlockPlan::new(&STANDARD, &MMS).unwrap();
        let f: Vec<(u32, u32, u32, u32)> = (0..3).map(|i| (q.mixes[i].side_start, q.mixes[i].side_bits, q.mixes[i].resync_start, q.mixes[i].resync_bits)).collect();
        assert_eq!(f, [(8, 0, 8, 0), (8, 0, 8, 0), (8, 2, 10, 5)]);
        assert_eq!(q.mixes[0].group_start, [15, 15 + 63, 15 + 2 * 63, 15 + 3 * 63]);
        assert_eq!((q.total_bits, q.bytes()), (311, SLOT_1M));
        // four stereo at ~2 Mb/s (`air-2m-quad`'s offsets; one BCH(m 10, t 7) + 8 detection bits
        // over every bit since 2026-10-24, where its four (7, 2) codes were, and then one (9, 6)
        // + 2 over the low bands, `docs/link/detect_all.md`)
        let q = BlockPlan::new(&STANDARD, &QUAD_STEREO).unwrap();
        let f: Vec<(u32, u32, u32, u32)> = (0..4).map(|i| (q.mixes[i].side_start, q.mixes[i].side_bits, q.mixes[i].resync_start, q.mixes[i].resync_bits)).collect();
        assert_eq!(f, [(8, 0, 8, 5), (13, 0, 13, 5), (18, 2, 20, 5), (25, 2, 27, 5)]);
        assert_eq!(q.mixes[0].group_start, [32, 156, 280, 404]);
        let o = q.one().unwrap();
        assert_eq!((o.code.corrects(), o.code.field_bits(), o.detect_bits, o.start, q.tag_start, q.total_bits), (7, 10, 8, 528, 606, 614));
    }

    /// Every mix of every (mode, row) round-trips with nothing lost, corrected or concealed.
    #[test]
    fn every_row_round_trips_on_every_mix() {
        let mut worst = (f64::MAX, "", std::string::String::new());
        for (m, l) in every_profile() {
            for mix in 0..l.len() {
                let (s, st) = run(m, l, mix, 300, |_, _, _| true);
                assert_eq!((st.lost, st.uncorrectable, st.bad_tag, st.concealed_groups, st.corrected_bits), (0, 0, 0, 0, 0), "{} {l:?} mix {mix}", m.name);
                if s < worst.0 {
                    worst = (s, m.name, std::format!("{l:?} mix {mix}"));
                }
                assert!(s > 20.0, "{} {l:?} mix {mix}: {s:.1} dB", m.name);
            }
        }
        std::println!("worst SNR over every row and mix: {:.1} dB ({} {})", worst.0, worst.1, worst.2);
    }

    /// The block's one codeword on every row of every BCH mode: t errors anywhere in it
    /// (descriptor, tag, any mix's protected bits, side or resync field, parity) are corrected
    /// for the first and the last mix, and the output is the clean run's; t + 1 are caught by
    /// the code, the detection bits or the tag.
    #[test]
    fn every_row_corrects_t_errors_in_its_one_codeword() {
        let (mut hits, mut caught) = (0u32, 0u32);
        for (m, l) in every_profile().filter(|(m, _)| m.fec != Fec::DetectOnly) {
            let plan = BlockPlan::new(m, l).unwrap();
            let one = *plan.one().unwrap();
            let t = one.code.corrects();
            let mut cw_bits = Vec::new();
            cw_bits.extend(0..BLOCK_DESC_BITS);
            cw_bits.extend(plan.tag_start..plan.tag_start + BLOCK_TAG_BITS);
            for x in &plan.mixes[..plan.n_mixes] {
                for g in 0..GROUPS_PER_BLOCK {
                    cw_bits.extend(x.prot_at(g)..x.prot_at(g) + x.prot_bits);
                }
                cw_bits.extend(x.field_start()..x.field_start() + x.field_bits());
            }
            cw_bits.extend(one.start..one.start + one.parity_bits());
            assert_eq!(cw_bits.len() as u32, one.codeword_bits(), "{} {l:?}", m.name);
            let mixes: Vec<usize> = if l.len() > 1 { std::vec![0, l.len() - 1] } else { std::vec![0] };
            for mix in mixes {
                let (s, _) = run(m, l, mix, 80, |_, _, _| true);
                let cw = cw_bits.clone();
                let (s2, st) = run(m, l, mix, 80, |b, k, rng| {
                    if k % 2 == 0 {
                        let mut hit = Vec::new();
                        while hit.len() < t {
                            let x = cw[(rng.next() as usize) % cw.len()];
                            if !hit.contains(&x) {
                                hit.push(x);
                            }
                        }
                        for x in hit {
                            inject_bit_error(b, x as usize);
                        }
                    }
                    true
                });
                assert_eq!((st.uncorrectable, st.bad_tag, st.corrected_bits), (0, 0, 40 * t as u32), "{} {l:?} mix {mix}", m.name);
                assert!((s2 - s).abs() < 1e-9, "{} {l:?} mix {mix}: corrected output differs", m.name);
                let cw = cw_bits.clone();
                let (_, st) = run(m, l, mix, 80, |b, k, rng| {
                    if k % 4 == 0 {
                        let mut hit = Vec::new();
                        while hit.len() < t + 1 {
                            let x = cw[(rng.next() as usize) % cw.len()];
                            if !hit.contains(&x) {
                                hit.push(x);
                            }
                        }
                        for x in hit {
                            inject_bit_error(b, x as usize);
                        }
                    }
                    true
                });
                hits += 20;
                caught += st.uncorrectable + st.bad_tag;
            }
        }
        std::println!("t + 1 errors: {caught} of {hits} blocks caught");
        // a miscorrection that passes the detection bits passes the tag 1 time in 256
        assert!(caught * 1000 >= hits * 995, "{caught} of {hits}");
    }

    /// More errors in a stereo mix's own side-info field (and its resync field, then its
    /// protected bits) than the block's code corrects: the block is never played with that side
    /// info (the code fails, or the tag over the field does, and the block after a failure is
    /// the re-arm block).  `[M, M, S]` at 1 Mb/s and four stereo and `[S, M, M, S, S]` at
    /// ~2 Mb/s, the first mix with such a field.
    #[test]
    fn an_uncorrectable_side_field_is_never_played() {
        for (mode, l) in [(&STANDARD, &MMS[..]), (&RANGE, &MMS[..]), (&DIRECT, &MMS[..]), (&STANDARD, &QUAD_STEREO[..]), (&RANGE, &SMMSS[..])] {
            let plan = BlockPlan::new(mode, l).unwrap();
            let mix = (0..l.len()).find(|&i| plan.mixes[i].side_bits > 0).unwrap();
            let mp = plan.mixes[mix];
            let t = plan.one().unwrap().code.corrects();
            let mut bits: Vec<u32> = (mp.side_start..mp.resync_start + mp.resync_bits).collect();
            for g in 0..GROUPS_PER_BLOCK {
                bits.extend(mp.prot_at(g)..mp.prot_at(g) + mp.prot_bits);
            }
            assert!(mp.side_bits == 2 && bits.len() > t);
            let (_, st) = run(mode, l, mix, 100, move |b, k, _| {
                if k >= 10 {
                    for &x in &bits[..t + 1] {
                        flip_bit(b, x as usize);
                    }
                }
                true
            });
            // each of the 90 hit blocks failed its code or its tag, or was a re-arm block
            assert_eq!(st.uncorrectable + st.bad_tag + st.rearmed, 90, "{} {l:?}: {st:?}", mode.name);
        }
    }

    /// The side info of a stereo mix past the descriptor's two positions travels in its own
    /// field and keeps a tracking decoder bit-exact through the adaptive-stereo switches (as the
    /// descriptor does for mixes 0 and 1: `side_info_keeps_a_tracking_decoder_bit_exact`): four
    /// stereo's mixes 2 and 3, `[M, M, S]`'s mix 2, `[S, M, M, S, S]`'s mixes 3 and 4.
    #[test]
    fn side_fields_keep_a_tracking_decoder_bit_exact() {
        use osrf_codec::fx::SubbandAdpcmFx;
        let Codec::Subband(sb) = STANDARD.codec(Width::Stereo) else { panic!() };
        let Codec::Subband(sbm) = STANDARD.codec(Width::Mono) else { panic!() };
        for (layout, mix) in [(&QUAD_STEREO[..], 2usize), (&QUAD_STEREO[..], 3), (&MMS[..], 2), (&SMMSS[..], 3), (&SMMSS[..], 4)] {
            let plan = BlockPlan::new(&STANDARD, layout).unwrap();
            assert_eq!(plan.mixes[mix].side_bits, 2);
            let mut encs: Vec<SubbandAdpcmFx> = layout.iter().map(|&w| SubbandAdpcmFx::new(if w == Width::Stereo { *sb } else { *sbm })).collect();
            let mut enc_ref = SubbandAdpcmFx::new(*sb);
            let mut dec_ref = SubbandAdpcmFx::new(*sb);
            let mut dec = SubbandAdpcmFx::new(*sb);
            let mut tx = Transmitter::new(plan, open_key());
            let mut rx = Receiver::new(plan, open_key(), mix, Listen::Stereo);
            let (mut bad, mut first_bad) = (0, None);
            for k in 0..3000u32 {
                let mut audio: Vec<MixBlock> = (0..layout.len()).map(|i| tone_block(k as usize + 7 * i, 0.2)).collect();
                // ~0.33 s on the left, then ~0.33 s on the right, on the mix under test
                let left_side = (k / 1000) % 2 == 0;
                for g in 0..GROUPS_PER_BLOCK {
                    for i in 0..GROUP {
                        let v = audio[mix].left[g][i];
                        audio[mix].left[g][i] = if left_side { v } else { v / 64 };
                        audio[mix].right[g][i] = if left_side { v / 64 } else { v };
                    }
                }
                let mut out_ref = MixBlock::SILENCE;
                let field = enc_ref.resync_field(k);
                dec_ref.apply_resync(k, field);
                for g in 0..GROUPS_PER_BLOCK {
                    let bits = enc_ref.encode(&audio[mix].left[g], &audio[mix].right[g]);
                    dec_ref.decode(bits, &mut out_ref.left[g], &mut out_ref.right[g]);
                }
                let mut buf = [0u8; MAX_BLOCK_BYTES];
                let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| e as &mut dyn Encoder).collect();
                tx.encode_block(k, &mut er, &audio, &mut buf);
                let mut out = MixBlock::SILENCE;
                assert!(rx.offer(k, &buf[..plan.bytes()]));
                rx.take(k, &mut dec, &mut out);
                if k > 0 && (out.left != out_ref.left || out.right != out_ref.right) {
                    bad += 1;
                    first_bad.get_or_insert(k);
                }
            }
            std::println!("{layout:?} mix {mix}: {} domain switches, {bad} blocks off", encs[mix].stereo_switches());
            assert!(encs[mix].stereo_switches() > 0, "the material never switched the stereo domain");
            assert_eq!(bad, 0, "mix {mix}: {bad} blocks decoded differently (first {first_bad:?})");
        }
    }
}

/// Every bit under the one codeword (`docs/link/detect_all.md`): the review's injection, on every
/// mono row of the modes that took it.
#[cfg(test)]
mod detect_all_tests {
    extern crate std;
    use super::*;
    use osrf_codec::sbadpcm::SubbandAdpcm;
    use osrf_link_mode::Width::{Mono as M, Stereo as S};
    use osrf_link_mode::{Codec, Fec, CLEAR, HIGH_QUALITY, MAX_QUALITY, STANDARD};
    use std::vec::Vec;

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 11
        }
    }

    /// 1..=t+2 bit errors among the bits the retired families sent bare (every mix's codec bits
    /// outside its lowest band, or two lowest for `high_quality` / `max_quality`), checked as the
    /// pack checks a copy (`check_block`): a block that passes (codeword decoded, detection bits
    /// and tag good) must carry exactly the bits that were sent, the descriptor, every resync
    /// field and every codec bit of every mix.  The target is 0 wrong.  The rows whose plan this
    /// build cannot make (`high_quality` / `max_quality` without `hq`) are skipped.
    fn inject(modes: &[&'static osrf_link_mode::LinkMode]) -> (u32, u32, u32, u32) {
        const ROWS: [&[osrf_link_mode::Width]; 12] = [
            &[M], &[M, M], &[M, M, M, M], &[M, M, M, M, M, M], &[M, M, M, M, M, M, M, M], &[S, M], &[M, S], &[S, M, M], &[M, M, S],
            &[S, S, M, M], &[S, M, M, M, M], &[S],
        ];
        let key = open_key();
        let (mut total, mut wrong, mut passed_hit, mut rows) = (0u32, 0u32, 0u32, 0u32);
        for &mode in modes {
            for l in ROWS {
                let Some(row) = osrf_link_mode::layouts::row(l) else { continue };
                let l = row.widths();
                if osrf_link_mode::profiles::find(mode, l).is_none() {
                    continue;
                }
                let Ok(plan) = BlockPlan::new(mode, l) else { continue };
                rows += 1;
                let t = plan.one().unwrap().code.corrects();
                // the formerly bare bits
                let mut bare = Vec::new();
                for (i, &w) in l.iter().enumerate() {
                    let c = mode.codec(w);
                    let ranges = match mode.fec {
                        Fec::LowBands2 | Fec::LowBands2Strong => c.low_bands2_ranges(),
                        _ => c.protected_ranges(),
                    };
                    let mp = &plan.mixes[i];
                    for g in 0..GROUPS_PER_BLOCK {
                        for b in 0..mp.bits_per_group {
                            if !ranges.iter().any(|&(o, n)| b >= o && b < o + n) {
                                bare.push(mp.group_start[g] + b);
                            }
                        }
                    }
                }
                let mut encs: Vec<SubbandAdpcm> = l
                    .iter()
                    .map(|&w| match mode.codec(w) {
                        Codec::Subband(cfg) => SubbandAdpcm::new(*cfg),
                        _ => unreachable!(),
                    })
                    .collect();
                let mut tx = Transmitter::new(plan, open_key());
                let mut rng = Lcg(77 + rows as u64);
                let mut buf = [0u8; MAX_BLOCK_BYTES];
                let mix = l.iter().position(|&w| w == M).unwrap_or(0);
                for k in 0..(40 * (t + 2)) as u32 {
                    let audio: Vec<MixBlock> = (0..l.len()).map(|i| tone(k as usize + 977 * i)).collect();
                    let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| e as &mut dyn Encoder).collect();
                    let n = tx.encode_block(k, &mut er, &audio, &mut buf);
                    let mut sent = buf;
                    key.xor_keystream(k, &mut sent[..n]);
                    let e = 1 + (k as usize) % (t + 2);
                    let mut input = CheckIn { period: k, len: n as u16, block: sent };
                    let mut hit = Vec::new();
                    while hit.len() < e {
                        let x = bare[(rng.next() as usize) % bare.len()];
                        if !hit.contains(&x) {
                            hit.push(x);
                        }
                    }
                    for x in hit {
                        inject_bit_error(&mut input.block[..n], x as usize);
                    }
                    let c = check_block(&plan, mix, &key, &input);
                    total += 1;
                    if c.uncorrectable.is_none() && c.tag_ok {
                        if e > t {
                            passed_hit += 1;
                        }
                        // every data bit as sent (the codeword's data are the whole block but
                        // its parity)
                        let get = |b: &[u8], i: u32| b[(i / 8) as usize] >> (7 - i % 8) & 1;
                        let mut same = (0..BLOCK_DESC_BITS).all(|i| get(&c.block, i) == get(&sent, i));
                        for mp in &plan.mixes[..plan.n_mixes] {
                            same &= (mp.field_start()..mp.field_start() + mp.field_bits()).all(|i| get(&c.block, i) == get(&sent, i));
                            for g in 0..GROUPS_PER_BLOCK {
                                same &= (mp.group_start[g]..mp.group_start[g] + mp.bits_per_group).all(|i| get(&c.block, i) == get(&sent, i));
                            }
                        }
                        if !same {
                            wrong += 1;
                        }
                    }
                }
            }
        }
        (rows, total, passed_hit, wrong)
    }

    #[test]
    fn mono_rows_pass_no_wrong_block_on_formerly_bare_hits() {
        let (rows, total, passed, wrong) = inject(&[&STANDARD, &CLEAR, &HIGH_QUALITY, &MAX_QUALITY]);
        std::println!("injection: {rows} rows, {total} blocks, {passed} with more than t errors passed, {wrong} wrong");
        assert!(rows >= 20, "{rows} rows");
        assert_eq!(wrong, 0);
        // the same injection sees the retired families' wrong plays (their bare bits are in no
        // codeword: every hit there passes): it can see a wrong block
        let retired: Vec<&'static osrf_link_mode::LinkMode> = [(&STANDARD, osrf_link_mode::OneCodeword::Same), (&MAX_QUALITY, osrf_link_mode::OneCodeword::Fill)]
            .iter()
            .map(|&(m, r)| &*std::boxed::Box::leak(std::boxed::Box::new(osrf_link_mode::LinkMode { one_codeword: Some(r), ..*m })))
            .collect();
        let (rows, total, _, wrong) = inject(&retired);
        std::println!("injection on families 7 / 12: {rows} rows, {total} blocks, {wrong} wrong");
        if rows > 0 {
            assert!(wrong > total / 2, "{wrong} of {total}");
        }
    }

    fn tone(k: usize) -> MixBlock {
        let mut b = MixBlock::SILENCE;
        for g in 0..GROUPS_PER_BLOCK {
            for i in 0..osrf_codec::GROUP {
                let n = (k * SAMPLES_PER_BLOCK + g * osrf_codec::GROUP + i) as f32;
                b.left[g][i] = (((n * 0.0577).sin() * 0.6 + (n * 0.211).sin() * 0.3) * 4_000_000.0) as i32;
                b.right[g][i] = ((n * 0.0491 + 1.0).sin() * 0.5 * 4_000_000.0) as i32;
            }
        }
        b
    }
}
