// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! Link modes: the rack-menu choices that combine a codec preset with a
//! forward-error-correction scheme, the way Sennheiser Spectera offers a
//! short list of "link modes" trading latency against range.  Everything a
//! mode implies (bits on air, block layout, latency) is *derived* here from
//! the codec preset and the FEC choice, so the numbers in `PLATFORM_PLAN.md`
//! §4.6 and the numbers the firmware bakes in cannot drift apart.
//!
//! A mode is selected per carrier at run time on the rack; the stream frame
//! carries the codec id and the codec side info, so a pack follows whatever
//! the rack sends.  Which modes a build offers is the config key
//! `link_modes` (like `band_plans`); the first entry is the boot default.
//!
//! Three levers, deliberately separate:
//!
//! 1. **Link mode** (this crate, per carrier): codec family + FEC, i.e. the
//!    latency/range trade.  Each mode names a stereo codec and the matching
//!    mono codec at half the bits.
//! 2. **Carrier layout** (rack, per carrier): the ordered list of mixes and
//!    each one's [`Width`], a row of the fixed layout table ([`layouts`],
//!    `docs/link/layouts_any.md`): `[Stereo, Stereo]` (default), `[Mono; 4]`,
//!    `[Stereo]`, `[Mono]`, and any other order of stereo and mono mixes
//!    whose plan fits a radio profile's block (`[Stereo, Mono, Mono]`,
//!    `[Mono, Mono, Stereo]` on the 1 Mb/s carrier; up to eight mixes on the
//!    PROVISIONAL ~2 Mb/s one).  A mono mix takes about half a stereo slot.
//!    The legacy five modes fit two stereo or four mono mixes on the 1 Mb/s carrier
//!    (`low_latency`'s four mono without the in-band control bit).
//! 3. **Listen** (pack, per pack): which mix to decode and, for a stereo
//!    mix, stereo / left / right / sum.  Pack-side only; nothing on air
//!    changes.  This is how one stereo mix doubles as two mono mixes on
//!    packs that pick opposite sides.  Either end can decide to go mono:
//!    the rack by sending a mono mix, the pack by picking a side.  The pack
//!    always decodes what the rack sends (the codec id in the stream frame
//!    says which); on a mono mix the side preference is moot and the UI
//!    does not offer it ([`Listen::resolve`]).
//!
//! | mode | stereo codec | mono codec | FEC | on air, 2 stereo | 4 mono | latency |
//! |------|--------------|------------|-----|-----------------:|-------:|--------:|
//! | `direct` | `fb384` | `fb192m` | one-error BCH on every bit | 936 kb/s | 972 | ~1.1 ms |
//! | `low_latency` | `sb384as` | `sb192m` | detect only | 936 kb/s | 984 | ~1.6 ms |
//! | `standard` (default) | `sb372hf_a` | `sb192m_m168` | BCH on every bit | 981 kb/s | 981 | ~1.6 ms |
//! | `clear` | `sb372hf_c` | `sb192m_m168` | BCH on every bit | 981 kb/s | 981 | ~1.6 ms |
//! | `range` | `sb324as` | `sb168m` | BCH on every bit | 912 kb/s | 960 | ~1.9 ms |
//!
//! On air = 24-bit PHY header + 8-bit block descriptor + 8-bit keyed tag
//! + per-mix codec bits and parity, per 333 µs block.  `standard` and `clear` were 978 / 972
//! kb/s with the low-band codes alone under the BCH (families 7 and 8) until 2026-10-24; with
//! every bit under it ([`OneCodeword::FillAll`], `docs/link/detect_all.md`) the codeword takes
//! the slot's spare bits as parity too (the 38-byte slot is sent whole either way), so the
//! codec bits are the same and only the nominal rate moves.
//!
//! The rack encodes `standard`'s and `clear`'s stereo mixes with band 0's coding noise shaped
//! (`sb372hf_a_nsc` / `sb372hf_c_nsc`, [`LinkMode::stereo_shaped`], 2026-10-17): an encoder-only
//! change, the stream above, so packs and the profile ids do not change.
//!
//! One more mode needs the PROVISIONAL ~2 Mb/s carrier ([`radio::FG23_4GFSK_2M`]) and is not in
//! the 1 Mb/s menu ([`ALL`]): [`PCM`], one stereo mix of 16-bit PCM (1536 kb/s, no codec delay)
//! with its top 10 bits under two BCH(m 8, t 6) codewords ([`Fec::PcmUep`],
//! `docs/link/pcm_mode.md`).
//!
//! Latency is analog in to analog out with the stage figures of §4.6, which
//! are goals until step C measures them.  The `[Mono; 4]` layout is also the
//! regulatory floor: four audio channels on a ~1.3 MHz carrier is 3.08 per
//! MHz under the strictest reading of the WMAS rule (plan R14).

pub mod carrier;

/// Stable rack-wide mix IDs, independent of a single carrier's active layout.
pub const MAX_RACK_MIXES: usize = 16;
// Preserve the API while sharing the dependency-free policy with small UI MCUs.
pub use osrf_mix_label as label;

use osrf_codec::fullband::presets as fb;
use osrf_codec::pcm::presets as pcm_presets;
use osrf_codec::sbadpcm::presets as sb;
use osrf_codec::{fullband, pcm, sbadpcm, GROUP, GROUPS_PER_SECOND, SAMPLE_RATE};
use osrf_fec::Bch;

/// Air rate of the first product's `dual` carrier (D2, D11), bits per second.
pub const AIR_BITS_PER_SECOND: u32 = 1_000_000;
/// Groups per FEC / sync block (333 µs).
pub const GROUPS_PER_BLOCK: u32 = 4;
/// Block header on air, owned by the PHY adapter: sync word + sequence byte.
pub const BLOCK_HEADER_BITS: u32 = 24;
/// Block descriptor inside the payload (`core/audio`): link mode, layout,
/// codec side info.
pub const BLOCK_DESC_BITS: u32 = 8;
/// One-byte keyed tag over the descriptor and every mix's protected bits
/// (`osrf_crypto::stream`), present in every mode.
pub const BLOCK_TAG_BITS: u32 = 8;
/// Detection-only parity per group per mix in the unprotected modes.
pub const DETECT_PARITY_BITS: u32 = 2;
/// Declared bandwidth of the `dual` carrier in kHz (4-GFSK at 498 ksym/s,
/// inner deviation 62.5 kHz, BT 0.5; §3.7 and `docs/regulatory/wmas_mask_check.md`).
pub const CARRIER_KHZ: u32 = 1300;
/// Air rate and payload of the `narrow` carrier: one stereo mix, 220 bits
/// per block (`core/stream::NARROW_660K`), ~0.9 MHz declared.
pub const NARROW_AIR_BITS_PER_SECOND: u32 = 660_000;
/// The `narrow` carrier's plan bits per block (24 payload bytes of its 220-bit block,
/// `core/stream::NARROW_660K`, sent whole like the 1 Mb/s slot).  A [`OneCodeword::FillAll`]
/// plan whose per-mix plan fits it fills this block rather than the 1 Mb/s one, so a layout
/// that ran on `narrow` still does (one stereo mix, and by the 2x rule two mono ones).
pub const NARROW_PLAN_BITS: u32 = 24 * 8;
/// The WMAS spectral-efficiency floor: audio channels per MHz a mode must be capable of.
pub const WMAS_CHANNELS_PER_MHZ: u32 = 3;

/// Width of one mix on the carrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Width {
    Stereo,
    Mono,
}

impl Width {
    /// Audio channels this mix counts as.  `strict` counts a stereo mix as
    /// one channel (the reading of the WMAS rule least favourable to us).
    pub const fn audio_channels(self, strict: bool) -> u32 {
        match (self, strict) {
            (Width::Stereo, false) => 2,
            _ => 1,
        }
    }
}

/// A pack's listen preference for the mix it has selected.  Pack-side only.
///
/// The width of what is on air is the rack's decision and travels in the
/// stream frame as the mix's codec id; the pack never guesses it.  A
/// preference that only makes sense for a stereo mix collapses to
/// [`Listen::Mono`] when the rack sends mono, see [`Listen::resolve`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Listen {
    /// Both channels as sent.
    Stereo,
    /// Left channel to both ears.
    Left,
    /// Right channel to both ears.
    Right,
    /// (L + R) / 2 to both ears.
    Sum,
    /// A mono mix: the one channel to both ears.  Not selectable; what every
    /// preference becomes on a mono mix.
    Mono,
}

impl Listen {
    /// What the pack actually does for a mix of the given width.
    pub const fn resolve(self, width: Width) -> Listen {
        match width {
            Width::Mono => Listen::Mono,
            Width::Stereo => match self {
                Listen::Mono => Listen::Stereo,
                other => other,
            },
        }
    }
    /// Whether the pack UI should offer the side choice at all.
    pub const fn selectable(width: Width) -> bool {
        matches!(width, Width::Stereo)
    }
}

/// The first product's default layout: two stereo mixes.
pub const DUAL_STEREO: [Width; 2] = [Width::Stereo, Width::Stereo];
/// Four mono mixes: mono IFB feeds, and the WMAS regulatory floor.
pub const QUAD_MONO: [Width; 4] = [Width::Mono; 4];
/// One stereo mix (the `single_narrow` carrier).
pub const SINGLE_STEREO: [Width; 1] = [Width::Stereo];
/// One mono mix: the microphone / instrument link, and the SX1262 bring-up link.
pub const SINGLE_MONO: [Width; 1] = [Width::Mono];
/// EXPERIMENTAL (lab branch `air-2m-quad`, 2026-10-15; not a product decision, launch is two
/// stereo mixes a carrier): four stereo mixes on the PROVISIONAL ~2 Mb/s carrier
/// ([`radio::FG23_4GFSK_2M`]).  `docs/link/air_2m_quad.md`.
pub const QUAD_STEREO: [Width; 4] = [Width::Stereo; 4];
/// EXPERIMENTAL, as [`QUAD_STEREO`]: eight mono mixes on the ~2 Mb/s carrier.
pub const OCT_MONO: [Width; 8] = [Width::Mono; 8];

/// Bits of an adaptive-stereo codec's side info (`osrf_codec::Encoder::side_info`) a mix sends.
pub const SIDE_INFO_BITS: u32 = 2;
/// Mix positions whose side info rides in the block descriptor (its low four bits, two a
/// position, whatever the position's width).  A stereo mix at a later position (`[Mono, Mono,
/// Stereo]`, the ~2 Mb/s layouts' third stereo mix and on) sends its side info in a field of its
/// own beside its resync field, inside the codeword and the tag ([`LinkMode::side_bits`]).
pub const DESC_SIDE_MIXES: usize = 2;

/// The carrier layouts: a fixed, pre-enumerated table of ordered stereo / mono sequences, each a
/// row with a stable id (`docs/link/layouts_any.md`).  The operator picks a row as part of the
/// carrier's link profile; nothing places or moves mixes in slots at run time.
/// Position p of a row is the pack's mix p: `[Stereo, Mono]` and `[Mono,
/// Stereo]` are different rows.
///
/// **Ids** ([`number`]): the four 2026 layouts keep 0-3 (`[S, S]` 0, `[M; 4]` 1, `[S]` 2, `[M]`
/// 3).  Every other sequence of 1..=[`MAX_MIXES`] mixes and at most [`MAX_UNITS`] slot units
/// (a stereo mix 2, a mono mix 1) is numbered from 4 in a fixed order: by units, then by mix
/// count, then position by position with stereo before mono.  The id is a function of the
/// sequence alone, never of what fits, so a codec change that lets more rows fit never renumbers
/// one; the numbering covers 220 sequences (ids 0..=219), so 36 of the 256 variant ids stay free.
///
/// **Rows** ([`REGISTRY`]): the numbered sequences whose block plan fits some radio profile
/// ([`radio::REGISTRY`]) in at least one link mode of the menu ([`ALL`](crate::ALL)).  Which
/// rows a mode offers on a radio is [`valid`]; a row has a link profile for each mode whose
/// plan fits some radio profile ([`profiles::REGISTRY`]).  Generated at compile time from the
/// codec and FEC numbers, so rack and pack hold the same table.
pub mod layouts {
    use super::*;
    pub type LayoutId = u8;
    /// The four 2026 layouts of the ~1 Mb/s carrier, ids 0-3 (every 2026 link mode offers them).
    pub const ALL: [&[Width]; 4] = [&DUAL_STEREO, &QUAD_MONO, &SINGLE_STEREO, &SINGLE_MONO];
    /// EXPERIMENTAL examples of rows that need the PROVISIONAL ~2 Mb/s carrier (`air-2m-quad`;
    /// ids [`number`]`(&QUAD_STEREO)` = 53 and `(&OCT_MONO)` = 86, no longer 4 and 5).
    pub const WIDE: [&[Width]; 2] = [&QUAD_STEREO, &OCT_MONO];
    /// Most mixes a row has (the numbering's limit): how many a carrier can ever hold (the
    /// control API's `mixes_per_carrier`, the mix names a pack can learn).
    pub const MAX_MIXES: usize = 8;
    /// Most slot units a numbered sequence has (stereo 2, mono 1).  The ~2 Mb/s carrier holds 8
    /// in every mode and 9 in `range`; 10 keeps room for denser codecs without renumbering.
    pub const MAX_UNITS: u32 = 10;

    /// Slot units of a layout: 2 a stereo mix, 1 a mono mix.
    pub const fn units(layout: &[Width]) -> u32 {
        let mut u = 0;
        let mut i = 0;
        while i < layout.len() {
            u += match layout[i] {
                Width::Stereo => 2,
                Width::Mono => 1,
            };
            i += 1;
        }
        u
    }
    /// A layout as (mix count, mask): bit n - 1 - p of the mask set when position p is mono.
    /// `None` past [`MAX_MIXES`].
    pub const fn key(layout: &[Width]) -> Option<(u8, u8)> {
        let n = layout.len();
        if n == 0 || n > MAX_MIXES {
            return None;
        }
        let mut mask = 0u8;
        let mut p = 0;
        while p < n {
            if matches!(layout[p], Width::Mono) {
                mask |= 1 << (n - 1 - p);
            }
            p += 1;
        }
        Some((n as u8, mask))
    }
    const fn key_units(n: u8, mask: u8) -> u32 {
        // stereo 2, mono 1: n + the stereo count
        n as u32 + (n as u32 - mask.count_ones())
    }
    const fn widths_of(n: u8, mask: u8) -> [Width; MAX_MIXES] {
        let mut w = [Width::Mono; MAX_MIXES];
        let mut p = 0;
        while p < n as usize {
            if mask & (1 << (n as usize - 1 - p)) == 0 {
                w[p] = Width::Stereo;
            }
            p += 1;
        }
        w
    }
    /// The 2026 layouts' (count, mask), by id.
    const LEGACY: [(u8, u8); 4] = [(2, 0b00), (4, 0b1111), (1, 0b0), (1, 0b1)];
    const fn legacy(n: u8, mask: u8) -> Option<u8> {
        let mut i = 0;
        while i < LEGACY.len() {
            if LEGACY[i].0 == n && LEGACY[i].1 == mask {
                return Some(i as u8);
            }
            i += 1;
        }
        None
    }
    /// A sequence's id in the fixed numbering (see the module docs), whether or not it is a
    /// row; `None` past [`MAX_MIXES`] mixes or [`MAX_UNITS`] units.
    pub const fn number(layout: &[Width]) -> Option<LayoutId> {
        let Some((n, mask)) = key(layout) else {
            return None;
        };
        number_key(n, mask)
    }
    const fn number_key(n: u8, mask: u8) -> Option<LayoutId> {
        if let Some(i) = legacy(n, mask) {
            return Some(i);
        }
        let u = key_units(n, mask);
        if u > MAX_UNITS {
            return None;
        }
        // the sequences before this one in the order (units, count, mask), less the 2026 ones
        let mut before = 0u32;
        let mut uu = 1;
        while uu <= u {
            let mut nn = 1u8;
            while nn as usize <= MAX_MIXES {
                let mut mm = 0u32;
                while mm < (1u32 << nn) {
                    let k = (nn, mm as u8);
                    if key_units(k.0, k.1) == uu {
                        if uu == u && nn == n && mm as u8 == mask {
                            return Some((4 + before) as u8);
                        }
                        if legacy(k.0, k.1).is_none() {
                            before += 1;
                        }
                    }
                    mm += 1;
                }
                nn += 1;
            }
            uu += 1;
        }
        None
    }
    /// Whether a mode's block plan for `layout` fits some radio profile's block.
    pub const fn fits_some_radio(mode: &LinkMode, layout: &[Width]) -> bool {
        let mut i = 0;
        while i < radio::REGISTRY.len() {
            if mode.fits_profile(layout, radio::REGISTRY[i]) {
                return true;
            }
            i += 1;
        }
        false
    }
    /// Whether a numbered sequence is a row: some mode of the menu fits it on some radio.
    const fn is_row(layout: &[Width]) -> bool {
        let mut i = 0;
        while i < crate::ALL.len() {
            if fits_some_radio(crate::ALL[i], layout) {
                return true;
            }
            i += 1;
        }
        false
    }

    /// One row of the table.
    #[derive(Clone, Copy, Debug)]
    pub struct Row {
        pub id: LayoutId,
        n: u8,
        mask: u8,
        widths: [Width; MAX_MIXES],
    }
    impl Row {
        pub const fn widths(&self) -> &[Width] {
            self.widths.split_at(self.n as usize).0
        }
    }

    /// The table's rows in id order and their count (compile time; `N` 0 just counts): the
    /// 2026 layouts first (ids 0-3), then the numbering's order, which is id order.
    const fn rows_or_count<const N: usize>() -> ([Row; N], usize) {
        let mut out = [Row { id: 0, n: 0, mask: 0, widths: [Width::Mono; MAX_MIXES] }; N];
        let mut k = 0;
        let mut i = 0;
        while i < LEGACY.len() {
            let (n, mask) = LEGACY[i];
            let w = widths_of(n, mask);
            if is_row(w.split_at(n as usize).0) {
                if k < N {
                    out[k] = Row { id: i as u8, n, mask, widths: w };
                }
                k += 1;
            }
            i += 1;
        }
        let mut id = 4u32;
        let mut u = 1;
        while u <= MAX_UNITS {
            let mut n = 1u8;
            while n as usize <= MAX_MIXES {
                let mut m = 0u32;
                while m < (1u32 << n) {
                    let mask = m as u8;
                    if key_units(n, mask) == u && legacy(n, mask).is_none() {
                        let w = widths_of(n, mask);
                        if is_row(w.split_at(n as usize).0) {
                            if k < N {
                                out[k] = Row { id: id as u8, n, mask, widths: w };
                            }
                            k += 1;
                        }
                        id += 1;
                    }
                    m += 1;
                }
                n += 1;
            }
            u += 1;
        }
        assert!(id <= 256, "the numbering outgrew the variant byte");
        (out, k)
    }
    /// Rows in the table.
    pub const ROWS: usize = rows_or_count::<0>().1;
    static TABLE: [Row; ROWS] = rows_or_count::<ROWS>().0;
    /// (id, layout) of every row, in id order.
    pub static REGISTRY: [(LayoutId, &[Width]); ROWS] = {
        let mut out: [(LayoutId, &[Width]); ROWS] = [(0, &[]); ROWS];
        let mut i = 0;
        while i < ROWS {
            out[i] = (TABLE[i].id, TABLE[i].widths());
            i += 1;
        }
        out
    };
    /// The row of a layout, if it is one.
    pub fn row(layout: &[Width]) -> Option<&'static Row> {
        let (n, mask) = key(layout)?;
        TABLE.iter().find(|r| r.n == n && r.mask == mask)
    }
    /// Air id of a layout (the profile id's low byte), if it is a row.
    pub fn id(layout: &[Width]) -> Option<LayoutId> {
        row(layout).map(|r| r.id)
    }
    pub fn by_id(id: LayoutId) -> Option<&'static [Width]> {
        TABLE.iter().find(|r| r.id == id).map(|r| r.widths())
    }
    /// Whether `mode` offers `layout` on `radio`: a row with a link profile for the mode whose
    /// plan (and the in-band control bit) fits the radio profile's block.  What the control API
    /// and the UI offer; nothing else.
    pub fn valid(mode: &LinkMode, layout: &[Width], radio: &radio::RadioProfile) -> bool {
        profiles::find(mode, layout).is_some() && mode.fits_profile(layout, radio)
            && units(layout) <= mode.unit_capacity(radio.block_payload_bytes as u32, true) as u32
    }
    /// The rows `mode` offers on `radio`, in id order.
    pub fn offered<'a>(mode: &'a LinkMode, radio: &'a radio::RadioProfile) -> impl Iterator<Item = (LayoutId, &'static [Width])> + 'a {
        REGISTRY.iter().copied().filter(move |(_, l)| valid(mode, l, radio))
    }
}

/// Link profiles: what the beacon names, by a 16-bit id (air format 3, `docs/link/mode_profile_id.md`
/// MP2).  A link profile is a link mode (codec preset pair and FEC) on a carrier layout: everything
/// a pack needs to build its block plan and its decoder.  Both ends hold this table in firmware;
/// the air carries only the id.  An id a pack does not have (a newer rack) is "unsupported": the
/// pack mutes and says so, it never guesses (MP6).
pub mod profiles {
    use super::*;
    /// High byte: the family (the link mode: codec preset pair and FEC); low byte: the variant
    /// (the carrier layout).  New families (PCM, high quality) and new variants (2 Mb/s layouts)
    /// take new numbers; 0xFFFF is never a profile.
    pub type ProfileId = u16;

    #[derive(Clone, Copy, Debug)]
    pub struct LinkProfile {
        /// Stable id on air.  Never reused or renumbered.
        pub id: ProfileId,
        pub mode: &'static LinkMode,
        pub layout: &'static [Width],
    }

    /// A profile's id: the link mode's air family ([`LinkMode::family`]) as the high byte, the
    /// layout id as the variant. Air families are independent of local menu ids.
    pub const fn legacy_id(mode: &LinkMode, layout_id: u8) -> ProfileId {
        ((mode.family as u16) << 8) | layout_id as u16
    }
    /// Profile families that once went on air and must never be given to another codec: a pack
    /// that still has one decodes it with the old codec.  Family 0 was `standard` with
    /// `sb372rs_m168` (air format 3, 2026-10-14 to 10-15); `standard` was family 5 since
    /// (`docs/link/mode_profile_id.md` MP10).  Families 5 (`standard`) and 4 (`clear`) with one
    /// BCH codeword per mix were retired for one codeword per block (families 7 and 8,
    /// `docs/link/one_codeword.md`), and so were 3 (`range`) and 2 (`direct`): families 9 and 10.
    /// Low latency family 1 used 192 kb/s mono; family 13 uses 180 kb/s mono.  Families 7
    /// (`standard`), 8 (`clear`), 11 (`high_quality`) and 12 (`max_quality`), whose one codeword
    /// covered only the low band(s) and left the other codec bits bare, were retired for one
    /// codeword over every bit ([`OneCodeword::FillAll`], `docs/link/detect_all.md`, 2026-10-24):
    /// families 14, 15, 16 and 17.  Family 17 (`max_quality` with the 384 kb/s mono `sb384maxm`)
    /// was retired for family 18, whose mono `sb360maxm` gives two bits a group to the codeword
    /// (2026-10-25, `docs/link/detect_all.md` §5).
    /// The 8-bit sync word (`osrf_stream::DUAL_994K_S8`, 2026-10-25) gives every 1 Mb/s block 8
    /// more bits, which `FillAll` / `Fill` give to the codeword: the modes whose 1 Mb/s plans
    /// grew took new families (`standard` 14 -> 19, `clear` 15 -> 20, `max_quality` 18 -> 21,
    /// `range` 9 -> 22, `direct` 10 -> 23); `high_quality` (its `[S]` at the fill's t 7 + 8
    /// already), `low_latency` and `pcm` keep theirs.
    pub const RETIRED_FAMILIES: [u8; 16] = [0, 1, 2, 3, 4, 5, 7, 8, 9, 10, 11, 12, 14, 15, 17, 18];
    pub const fn family(id: ProfileId) -> u8 {
        (id >> 8) as u8
    }
    pub const fn variant(id: ProfileId) -> u8 {
        id as u8
    }
    /// A mode on a layout: the id from the layout's number ([`layouts::number`]).
    const fn p(mode: &'static LinkMode, layout: &'static [Width]) -> LinkProfile {
        let Some(v) = layouts::number(layout) else {
            panic!("a profile's layout has no number");
        };
        LinkProfile { id: legacy_id(mode, v), mode, layout }
    }
    /// The menu's modes ([`ALL`](crate::ALL)) on every row of the layout table each fits on some
    /// radio profile, mode by mode in menu order, rows in id order; then PCM; then the modes off
    /// the menu that have rows ([`WIDE_MODES`](crate::WIDE_MODES)) the same way (`N` 0 just
    /// counts).
    const fn generate<const N: usize>() -> ([LinkProfile; N], usize) {
        let mut out = [LinkProfile { id: 0xFFFF, mode: &PCM, layout: &SINGLE_STEREO }; N];
        let mut k = 0;
        let mut i = 0;
        while i < crate::ALL.len() {
            let mode = crate::ALL[i];
            let mut r = 0;
            while r < layouts::REGISTRY.len() {
                let (v, layout) = layouts::REGISTRY[r];
                if layouts::fits_some_radio(mode, layout) {
                    if k < N {
                        out[k] = LinkProfile { id: legacy_id(mode, v), mode, layout };
                    }
                    k += 1;
                }
                r += 1;
            }
            i += 1;
        }
        // PCM on the PROVISIONAL ~2 Mb/s carrier: one stereo mix only (0x0602)
        if k < N {
            out[k] = p(&PCM, &SINGLE_STEREO);
        }
        k += 1;
        // the modes off the menu with rows ([`WIDE_MODES`]: `high_quality`, family 11), the
        // same way, after PCM so that no earlier profile moves in the table
        let mut i = 0;
        while i < crate::WIDE_MODES.len() {
            let mode = crate::WIDE_MODES[i];
            let mut r = 0;
            while r < layouts::REGISTRY.len() {
                let (v, layout) = layouts::REGISTRY[r];
                if layouts::fits_some_radio(mode, layout) {
                    if k < N {
                        out[k] = LinkProfile { id: legacy_id(mode, v), mode, layout };
                    }
                    k += 1;
                }
                r += 1;
            }
            i += 1;
        }
        (out, k)
    }
    /// Profiles in [`REGISTRY`].
    pub const COUNT: usize = generate::<0>().1;
    /// Every link profile this build can decode: each menu mode on each layout row whose plan
    /// fits some radio profile (`docs/link/layouts_any.md`), PCM, and `high_quality` (family 11)
    /// on each row it fits (`docs/codec/hq_modes.md`).  The 2026 profiles keep
    /// their ids (layouts 0-3); a profile whose plan fits only the ~2 Mb/s block is refused by a
    /// build whose block buffers cannot hold it (`osrf-audio` without `air-2m`, every board
    /// image) and a pack mutes as for any unknown profile (MP6).
    pub static REGISTRY: [LinkProfile; COUNT] = generate::<COUNT>().0;
    /// The one-codeword lab variants' profiles (`docs/link/one_codeword.md`): the four 2026
    /// layouts, ids family 0x81.. as [`legacy_id`], and `standard`'s variants on the ~2 Mb/s
    /// examples ([`layouts::WIDE`]).  Only the `lab` feature's [`by_id`] and [`find`] see them.
    pub const LAB_REGISTRY: [LinkProfile; 64] = {
        let mut out = [p(&lab::STANDARD_1CW, &DUAL_STEREO); 64];
        let mut i = 0;
        while i < lab::ALL.len() {
            out[4 * i] = p(lab::ALL[i], &DUAL_STEREO);
            out[4 * i + 1] = p(lab::ALL[i], &QUAD_MONO);
            out[4 * i + 2] = p(lab::ALL[i], &SINGLE_STEREO);
            out[4 * i + 3] = p(lab::ALL[i], &SINGLE_MONO);
            i += 1;
        }
        // `standard`'s variants on the EXPERIMENTAL ~2 Mb/s layouts (`air-2m-quad`)
        let mut j = 0;
        while j < 3 {
            out[44 + 2 * j] = p(lab::ALL[j], &QUAD_STEREO);
            out[44 + 2 * j + 1] = p(lab::ALL[j], &OCT_MONO);
            j += 1;
        }
        out[50] = p(&lab::STANDARD_1CW_P36, &QUAD_STEREO);
        out[51] = p(&lab::STANDARD_1CW_P36, &OCT_MONO);
        // every bit under the one codeword (`docs/link/detect_all.md`), the four 2026 layouts
        let mut k = 0;
        while k < lab::DETECT_ALL.len() {
            out[52 + 4 * k] = p(lab::DETECT_ALL[k], &DUAL_STEREO);
            out[52 + 4 * k + 1] = p(lab::DETECT_ALL[k], &QUAD_MONO);
            out[52 + 4 * k + 2] = p(lab::DETECT_ALL[k], &SINGLE_STEREO);
            out[52 + 4 * k + 3] = p(lab::DETECT_ALL[k], &SINGLE_MONO);
            k += 1;
        }
        out
    };
    fn all() -> impl Iterator<Item = &'static LinkProfile> {
        let lab: &'static [LinkProfile] = if cfg!(feature = "lab") { &LAB_REGISTRY } else { &[] };
        REGISTRY.iter().chain(lab.iter())
    }
    pub fn by_id(id: ProfileId) -> Option<&'static LinkProfile> {
        all().find(|p| p.id == id)
    }
    /// The profile for a mode on a layout, if there is one.
    pub fn find(mode: &LinkMode, layout: &[Width]) -> Option<&'static LinkProfile> {
        all().find(|p| p.mode.id == mode.id && p.layout == layout)
    }
}

/// Radio profiles: how a carrier is modulated and how many payload bits a 333 us block gives
/// (`docs/link/mode_profile_id.md` MP4).  A radio profile is **never named on air**
/// (no broadcast field chooses the control channel's modulation): the rack's operator
/// picks it, and a pack finds it by trying the profiles of its own configured list until a
/// beacon verifies (`osrf_audio_runtime::ProfileScan`).  The ids are local configuration
/// keys, stable so that a stored setting keeps its meaning.
pub mod radio {
    pub type RadioProfileId = u8;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RadioProfile {
        pub id: RadioProfileId,
        pub name: &'static str,
        /// What the radio sends, for people.
        pub modulation: &'static str,
        /// Raw air rate, bits per second.
        pub air_bits_per_second: u32,
        /// Payload bytes per 333 us block after the PHY's own framing (the audio plan plus the
        /// in-band control bit must fit).
        pub block_payload_bytes: usize,
        /// Not run on hardware: numbers from the plan, not a bench.
        pub provisional: bool,
    }

    /// The Si4463 `dual_gapless` carrier every bench rack and pack runs (4-GFSK, ~1 Mb/s,
    /// `osrf_stream::phy::DUAL_RAW`): 39-byte blocks behind an 8-bit sync word since
    /// 2026-10-25 (`osrf_stream::DUAL_994K_S8`; 38 behind 16 bits before).
    pub const SI4463_DUAL_1M: RadioProfile = RadioProfile {
        id: 1,
        name: "si4463_dual_1m",
        modulation: "4-GFSK 498 ksym/s (dual_gapless)",
        air_bits_per_second: 1_000_000,
        block_payload_bytes: 39,
        provisional: false,
    };
    /// PROVISIONAL: a 2 Mb/s 4-GFSK carrier on the EFR32FG23 (D56), for the two-profile host
    /// tests and the 2 Mb/s layouts.  Payload: the provisional framed block of `pcm-link`
    /// (below); nothing here has been measured, and a build without `osrf-audio`'s `air-2m` or
    /// `pcm` (`MAX_BLOCK_BYTES` 64) cannot use all of it.
    pub const FG23_4GFSK_2M: RadioProfile = RadioProfile {
        id: 2,
        name: "fg23_4gfsk_2m",
        modulation: "4-GFSK ~1 Msym/s (FG23, provisional)",
        air_bits_per_second: 2_000_000,
        // the 660-bit block of `osrf_stream::DUAL_2M_PROVISIONAL` (sync 16, header 8, payload
        // 632, guard 4, 3000 a second): 79 bytes, so a plan may use 631 bits and the control bit
        // the last (80 until 2026-10-16: 2 Mb/s x 333 us less the header, without the guard
        // bits; `docs/link/layouts_any.md` §2)
        block_payload_bytes: 79,
        provisional: true,
    };
    /// The `dual_gapless` block behind the 16-bit sync word (`osrf_stream::DUAL_994K`), which
    /// the [`crate::LinkMode::dual_sync16`] modes keep on [`SI4463_DUAL_1M`].
    pub const SI4463_DUAL_1M_SYNC16_BYTES: usize = 38;
    pub const REGISTRY: [&RadioProfile; 2] = [&SI4463_DUAL_1M, &FG23_4GFSK_2M];
    pub fn by_id(id: RadioProfileId) -> Option<&'static RadioProfile> {
        REGISTRY.iter().copied().find(|p| p.id == id)
    }
    pub fn by_name(name: &str) -> Option<&'static RadioProfile> {
        REGISTRY.iter().copied().find(|p| p.name == name)
    }
}

/// Forward error correction applied by the transport (D6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Fec {
    /// Two parity bits per group: a hit group is detected and concealed, never corrected.
    DetectOnly,
    /// Rate-4/5 block code over the two channels' lowest-band codes of a block
    /// (unequal error protection); the other bands are unprotected.
    Block45LowBand,
    /// Rate-4/5 block code over every codec bit of a block.
    Block45All,
    /// A one-error BCH over every codec bit of a block (direct, 2026-10-01): any single bit
    /// error is corrected, and since the tag then covers every bit too, two fail the tag and
    /// the block is concealed instead of a wrong low bit swelling the decoder's step size.
    Block1All,
    /// The `pcm` mode's unequal protection ([`pcm_uep`], `docs/link/pcm_mode.md`): the top bits
    /// of every sample under [`pcm_uep::CODEWORDS`] BCH(m 8, t 6) codewords, codeword j over
    /// the samples whose index in the block is j mod 2 (both channels), each with the
    /// descriptor, the tag and a few detection parity bits; the low bits bare.  A codeword
    /// that fails costs only its samples, filled from their neighbours.
    PcmUep,
    /// A BCH over the two channels' **two** lowest bands' codes (0-12 kHz) of a block, the
    /// other bands unprotected: [`Fec::Block45LowBand`] one band higher, for the high-rate
    /// codecs whose 7-8-bit 6-12 kHz codes a bare hit would swell (`docs/codec/hq_modes.md`).
    /// Only with one codeword per block; the per-mix codes ([`LinkMode::bch`]) are the parity
    /// budget a [`OneCodeword`] rule starts from.
    LowBands2,
    /// Max quality: the same protected bands, with a 24-bit stereo baseline
    /// parity budget. All mixes still share one codeword per block.
    LowBands2Strong,
}

/// [`Fec::PcmUep`]'s numbers.  The 2 Mb/s block (PROVISIONAL, 660 bits: sync 16, header 8,
/// payload 632, guard 4) less the descriptor 8, the tag 8, the in-band control bit and 512 PCM
/// bits leaves 103: two BCH(m 8, t 6) codewords take 96 (another error on one of them needs 8
/// more), and the last 7 are detection parity inside the codewords (4 and 3).
pub mod pcm_uep {
    /// Codewords per block: codeword j carries the samples with index j mod 2.
    pub const CODEWORDS: usize = 2;
    pub const M: u8 = 8;
    pub const T: u8 = 6;
    /// Detection parity bits at the end of each codeword's data: check c is the parity of the
    /// codeword's data bits i (descriptor, tag, protected bits) with i mod n = c.
    pub const DETECT_BITS: [u32; CODEWORDS] = [4, 3];
    /// Parity bits a block carries for one stereo mix: BCH and detection parity.
    pub const PARITY_BITS: u32 =
        CODEWORDS as u32 * M as u32 * T as u32 + DETECT_BITS[0] + DETECT_BITS[1];
}

/// A codec preset a link mode can name.
#[derive(Clone, Copy, Debug)]
pub enum Codec {
    Subband(&'static sbadpcm::Config),
    Fullband(&'static fullband::Config),
    /// 16-bit PCM (`osrf_codec::pcm::PcmLink`).
    Pcm(&'static pcm::PcmConfig),
}

impl Codec {
    /// Codec bits per group for one stereo mix.
    pub const fn bits_per_group(&self) -> u32 {
        match self {
            Codec::Subband(c) => c.bits_per_group(),
            Codec::Fullband(c) => (c.bits_a as u32 + c.bits_b as u32) * GROUP as u32,
            Codec::Pcm(c) => c.bits_per_group(),
        }
    }
    /// The widest band code in bits (a sub-band codec's widest band; 0 for the others, which
    /// have no bands): over 8 needs the 10-bit fixed-point build (`osrf_codec::hq::fx`).
    pub const fn max_band_bits(&self) -> u8 {
        match self {
            Codec::Subband(c) => {
                let mut m = 0;
                let mut i = 0;
                while i < 4 {
                    if c.alloc_a[i] > m {
                        m = c.alloc_a[i];
                    }
                    if !c.mono && c.alloc_b[i] > m {
                        m = c.alloc_b[i];
                    }
                    i += 1;
                }
                m
            }
            Codec::Fullband(_) | Codec::Pcm(_) => 0,
        }
    }
    /// Bits of the per-block step-size resync field (see `osrf_codec::Encoder::resync_bits`).
    pub const fn resync_bits(&self) -> u32 {
        match self {
            Codec::Subband(c) => c.resync_bits as u32,
            Codec::Fullband(_) | Codec::Pcm(_) => 0,
        }
    }
    /// Bits per group that [`Fec::Block45LowBand`] protects: the lowest band
    /// of both channels.  The full-band codec has no bands: the top
    /// `fullband::PROTECTED_MSBS` of every sample code, which it puts first.
    pub const fn low_band_bits_per_group(&self) -> u32 {
        match self {
            Codec::Subband(c) => c.alloc_a[0] as u32 + c.alloc_b[0] as u32,
            Codec::Fullband(c) => fullband::protected_bits_per_group(c),
            // the top bits of every sample code (not contiguous: [`Fec::PcmUep`] gathers them)
            Codec::Pcm(c) => c.protected_msbs as u32 * GROUP as u32 * c.channels as u32,
        }
    }
    /// Bits per group that [`Fec::LowBands2`] protects: the two lowest bands of both channels
    /// (a sub-band codec only; the others as [`Codec::low_band_bits_per_group`]).
    pub const fn low_bands2_bits_per_group(&self) -> u32 {
        let [(_, a), (_, b)] = self.low_bands2_ranges();
        a + b
    }
    /// [`Codec::protected_ranges`] for [`Fec::LowBands2`]: channel A's bands 0 and 1 (one run:
    /// they are adjacent in the group), then channel B's (len 0 when absent).
    pub const fn low_bands2_ranges(&self) -> [(u32, u32); 2] {
        match self {
            Codec::Subband(c) => {
                let a = (c.alloc_a[0] + c.alloc_a[1] + c.alloc_a[2] + c.alloc_a[3]) as u32;
                let b01 = if c.mono { 0 } else { (c.alloc_b[0] + c.alloc_b[1]) as u32 };
                [(0, (c.alloc_a[0] + c.alloc_a[1]) as u32), (a, b01)]
            }
            _ => self.protected_ranges(),
        }
    }
    /// Bit ranges within one group that [`Fec::Block45LowBand`] protects,
    /// as (offset, len): channel A's lowest band, then channel B's (len 0
    /// when absent).  Group bits are channel A's four band codes then
    /// channel B's, MSB-first (`osrf_codec::sbadpcm`).
    pub const fn protected_ranges(&self) -> [(u32, u32); 2] {
        match self {
            Codec::Subband(c) => {
                let a = (c.alloc_a[0] + c.alloc_a[1] + c.alloc_a[2] + c.alloc_a[3]) as u32;
                let b0 = if c.mono { 0 } else { c.alloc_b[0] as u32 };
                [(0, c.alloc_a[0] as u32), (a, b0)]
            }
            // the top bits of every code, which the full-band codec packs first
            Codec::Fullband(c) => [(0, fullband::protected_bits_per_group(c)), (0, 0)],
            // not two ranges: each code's top bits (`osrf_audio`'s PCM plan places them itself)
            Codec::Pcm(_) => [(0, 0), (0, 0)],
        }
    }
    /// Encoder + decoder algorithmic delay in samples.
    pub const fn delay_samples(&self) -> u32 {
        match self {
            Codec::Subband(c) => osrf_codec::qmf::tree4_delay(c.taps),
            Codec::Fullband(_) | Codec::Pcm(_) => 0,
        }
    }
}

/// Stage latencies other than the codec and the FEC wait, in microseconds
/// (`PLATFORM_PLAN.md` §4.6; goals, not measurements).
pub mod stages {
    /// ADC with its low-latency decimation filter, plus TDM.
    pub const ADC_US: u32 = 200;
    /// One group of samples before the encoder can run.
    pub const GROUP_US: u32 = 83;
    /// Serialisation of one group of both mixes plus the air.
    pub const AIR_US: u32 = 150;
    /// Jitter buffer and diversity merge: one group.
    pub const MERGE_US: u32 = 100;
    /// DAC with its low-latency interpolation filter.
    pub const DAC_US: u32 = 200;
}

/// A link mode's stable local id: what settings store and the menu passes around.  Never on
/// air since air format 3 (the beacon names a [`profiles::LinkProfile`]).  Never reused or
/// renumbered; the four 2026 modes keep the numbers they had as indices of [`ALL`] (0-3), so a
/// stored setting keeps meaning the same mode.
pub type PresetId = u8;

#[derive(Clone, Copy, Debug)]
pub struct LinkMode {
    /// Stable local id ([`PresetId`]).
    pub id: PresetId,
    /// Air family: the high byte of the mode's link-profile ids ([`profiles::legacy_id`]).  It
    /// names what is on air (the codec pair and the FEC), so it changes whenever either does,
    /// while [`LinkMode::id`] (the operator's choice) stays; a family once used is never given
    /// to other bits ([`profiles::RETIRED_FAMILIES`]).
    pub family: u8,
    /// Config / menu identifier.
    pub name: &'static str,
    /// Rack menu label.
    pub label: &'static str,
    /// Stereo codec preset name as `osrf_codec` knows it (carried in the stream frame as the codec id).
    pub stereo_name: &'static str,
    pub stereo: Codec,
    /// The rack's encoder preset for a stereo mix when its noise shaping is on
    /// ([`LinkMode::encoder_codec`]): `stereo` with an encoder-side shaper
    /// (`osrf_codec::fx::SubbandAdpcmNsFx`), the same stream, decoded by `stereo`'s decoder, so
    /// nothing on air (codec id, family, profile id) names it.  `None`: the rack encodes with
    /// `stereo`.
    pub stereo_shaped: Option<&'static sbadpcm::Config>,
    /// The matching mono codec, half the bits.
    pub mono_name: &'static str,
    pub mono: Codec,
    pub fec: Fec,
    /// `None`: one BCH codeword per mix (every shipping mode).  `Some`: one codeword per block
    /// over every mix's protected bits ([`OneCodeword`], a lab variant;
    /// `docs/link/one_codeword.md`).
    pub one_codeword: Option<OneCodeword>,
}

/// How a one-codeword variant spends its parity (lab, `docs/link/one_codeword.md`).  The
/// codeword covers what the per-mix codewords cover together: the descriptor, the tag, and
/// every mix's protected bits and resync field, each once.  Its field is the smallest m
/// (7..=10) whose code is long enough; its t comes from a parity budget, the per-mix codes'
/// total parity on the layout ([`LinkMode::per_mix_parity_bits`]) plus [`OneCodeword::Plus`]'s
/// extra.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum OneCodeword {
    /// The most errors whose m·t parity bits fit the per-mix codes' total; the bits left over
    /// are not sent (the block gets shorter).
    Lean,
    /// [`OneCodeword::Lean`]'s code, and the bits left over as detection parity inside the
    /// codeword (check c over the data bits i with i mod n = c, as [`pcm_uep`]): the same
    /// parity total as the per-mix codes.
    Same,
    /// The most errors whose parity fits the per-mix total plus this many bits.
    Plus(u8),
    /// Every bit the block leaves beside the plan (with the in-band control bit): the most
    /// errors that fit, up to [`FILL_T_MAX`], and the rest (up to 8) as detection parity; bits
    /// past those are idle.  The block is the smallest radio profile's that holds the layout
    /// with the per-mix codes' parity: the 1 Mb/s block ([`radio::SI4463_DUAL_1M`]) for every
    /// layout it holds, the ~2 Mb/s one for the rest (`docs/link/layouts_any.md`).  The slot is
    /// sent whole whatever the plan's length, so these bits cost no air time.  A one-mix layout
    /// keeps its per-mix code ([`OneCodeword::Same`]).
    Fill,
    /// Lab (`docs/link/detect_all.md`): exactly this many parity bits, BCH and detection
    /// together, whatever the per-mix codes would take: the most errors whose m·t fits (at most
    /// the second number, 0 = no cap), the rest as detection parity inside the codeword (as
    /// [`OneCodeword::Same`]).  For [`Fec::Block45All`] over a codec whose per-mix codes would
    /// not fit the block (`standard`'s codecs with every bit protected).
    Budget(u8, u8),
    /// **Every** codec bit in the codeword, and every bit the block leaves as its parity
    /// (`docs/link/detect_all.md`, 2026-10-24): [`OneCodeword::Fill`] with the codeword over the
    /// descriptor, the tag, every mix's resync / side-info field and **all** its codec bits,
    /// whatever [`LinkMode::fec`] protects on its own ([`LinkMode::protected_bits_per_group`]),
    /// so no bit is ever played unchecked and the keyed tag (over what the codeword covers)
    /// covers every bit too.  The block is the one the mode's per-mix plan
    /// ([`LinkMode::per_mix_bits_per_block`]) fits, as for [`OneCodeword::Fill`], so a layout
    /// fits the same radio profiles as before, and the codec bits do not change; only the parity
    /// grows into the slot's spare bits (up to [`FILL_T_MAX`] errors and 8 detection bits, the
    /// rest idle).  A layout whose per-mix plan fits the `narrow` carrier's block
    /// ([`NARROW_PLAN_BITS`]: one stereo mix, or two mono, or one mono) fills that block instead
    /// of the 1 Mb/s slot, so it still runs on `narrow`.  (The SX1262 packet PHY carries no
    /// audio, so its blocks per packet constrain nothing.)
    FillAll,
}

/// Most errors a [`OneCodeword::Fill`] code corrects: `range`'s two-stereo BCH(m 9, t 7), the
/// costliest decoder of the 2026 layouts (`docs/link/one_codeword.md` §6).  A layout with more
/// room (one stereo and one mono mix, the ~2 Mb/s layouts) leaves the rest idle rather than
/// raise the pack's worst-case check (`docs/link/layouts_any.md`).
pub const FILL_T_MAX: u32 = 7;

impl LinkMode {
    /// The codec used for a mix of the given width.
    pub const fn codec(&self, width: Width) -> Codec {
        match width {
            Width::Stereo => self.stereo,
            Width::Mono => self.mono,
        }
    }
    /// The codec the rack encodes a mix of `width` with: [`LinkMode::stereo_shaped`] for a
    /// stereo mix when `shaped` (the rack's build switch) and the mode has one, else
    /// [`LinkMode::codec`].  The stream is [`LinkMode::codec`]'s either way.
    pub const fn encoder_codec(&self, width: Width, shaped: bool) -> Codec {
        match (width, self.stereo_shaped) {
            (Width::Stereo, Some(cfg)) if shaped => Codec::Subband(cfg),
            _ => self.codec(width),
        }
    }
    pub const fn codec_name(&self, width: Width) -> &'static str {
        match width {
            Width::Stereo => self.stereo_name,
            Width::Mono => self.mono_name,
        }
    }
    /// BCH field size and correctable errors for one mix of the given
    /// width, if the mode corrects rather than detects.  The data length is
    /// the transport's business (`core/audio` shortens the code to the
    /// block descriptor plus the protected bits); the parity count is m·t
    /// regardless of shortening, which is why the mono codes take one
    /// fewer correctable error: four mono mixes must fit the same block as
    /// two stereo ones.
    pub const fn bch(&self, width: Width) -> Option<(u8, u8)> {
        match (self.fec, width) {
            (Fec::DetectOnly, _) => None,
            (Fec::Block45LowBand, Width::Stereo) => Some((7, 2)),
            (Fec::Block45LowBand, Width::Mono) => Some((7, 1)),
            (Fec::Block45All, Width::Stereo) => Some((8, 3)),
            (Fec::Block45All, Width::Mono) => Some((7, 2)),
            (Fec::Block1All, Width::Stereo) => Some((8, 1)),
            (Fec::Block1All, Width::Mono) => Some((7, 1)),
            // a parity budget for the one-codeword rules, never a code of its own on a block
            // of two or more mixes: 16 bits a stereo mix, 8 a mono (three stereo leave a
            // BCH(m 9, t 7) room on the ~2 Mb/s block, six mono a (9, 6))
            (Fec::LowBands2, Width::Stereo) => Some((8, 2)),
            (Fec::LowBands2, Width::Mono) => Some((8, 1)),
            (Fec::LowBands2Strong, Width::Stereo) => Some((8, 3)),
            (Fec::LowBands2Strong, Width::Mono) => Some((8, 1)),
            // per codeword ([`pcm_uep::CODEWORDS`] of them)
            (Fec::PcmUep, _) => Some((pcm_uep::M, pcm_uep::T)),
        }
    }
    /// The code for one mix, shortened to `data_bits`.  `None` for [`Fec::PcmUep`] too: its
    /// codewords are `osrf_fec::WideBch` (t = 6 is past `Bch`), built by the transport.
    pub const fn code(&self, width: Width, data_bits: u16) -> Option<Bch> {
        match (self.fec, self.bch(width)) {
            (Fec::PcmUep, _) | (_, None) => None,
            (_, Some((m, t))) => Bch::new(m, t, data_bits),
        }
    }
    /// Parity bits per block for one mix of the given width.
    pub const fn parity_bits_per_block(&self, width: Width) -> u32 {
        match (self.fec, self.bch(width)) {
            (Fec::PcmUep, _) => pcm_uep::PARITY_BITS,
            (_, None) => DETECT_PARITY_BITS * GROUPS_PER_BLOCK,
            (_, Some((m, t))) => m as u32 * t as u32,
        }
    }
    /// Bits of mix `index`'s own side-info field: [`SIDE_INFO_BITS`] for a stereo mix past
    /// the [`DESC_SIDE_MIXES`] positions the descriptor has room for, else 0 (so none of the
    /// four 2026 layouts has one; `[Mono, Mono, Stereo]` does).
    pub const fn side_bits(index: usize, width: Width) -> u32 {
        match width {
            Width::Stereo if index >= DESC_SIDE_MIXES => SIDE_INFO_BITS,
            _ => 0,
        }
    }
    /// The per-mix codes' parity bits on a layout, summed (what the shipping modes send).
    pub const fn per_mix_parity_bits(&self, layout: &[Width]) -> u32 {
        let mut bits = 0;
        let mut i = 0;
        while i < layout.len() {
            bits += self.parity_bits_per_block(layout[i]);
            i += 1;
        }
        bits
    }
    /// Bits per group of one mix that the codes protect: the low band ([`Fec::Block45LowBand`])
    /// or every codec bit; 0 in the modes without a BCH.
    pub const fn protected_bits_per_group(&self, width: Width) -> u32 {
        if matches!(self.one_codeword, Some(OneCodeword::FillAll)) && !matches!(self.fec, Fec::DetectOnly | Fec::PcmUep) {
            return self.codec(width).bits_per_group();
        }
        match self.fec {
            Fec::Block45LowBand => self.codec(width).low_band_bits_per_group(),
            Fec::LowBands2 | Fec::LowBands2Strong => self.codec(width).low_bands2_bits_per_group(),
            Fec::Block45All | Fec::Block1All => self.codec(width).bits_per_group(),
            Fec::DetectOnly | Fec::PcmUep => 0,
        }
    }
    /// A one-codeword variant's data bits on a layout (before any detection parity): the
    /// descriptor, the tag, and every mix's protected bits, side-info field (the ~2 Mb/s
    /// layouts' mixes 2 and 3) and resync field.
    pub const fn one_codeword_data_bits(&self, layout: &[Width]) -> u32 {
        let mut bits = BLOCK_DESC_BITS + BLOCK_TAG_BITS;
        let mut i = 0;
        while i < layout.len() {
            bits += self.protected_bits_per_group(layout[i]) * GROUPS_PER_BLOCK + self.codec(layout[i]).resync_bits() + Self::side_bits(i, layout[i]);
            i += 1;
        }
        bits
    }
    /// A one-codeword variant's code on a layout: (m, t, detection parity bits), or `None` for
    /// a per-mix mode, a mode without a BCH, or a layout no code of m 7..=10, t ≤ 12 fits.
    pub const fn one_code(&self, layout: &[Width]) -> Option<(u8, u8, u32)> {
        self.one_code_in(layout, radio::SI4463_DUAL_1M.block_payload_bytes)
    }
    /// [`LinkMode::one_code`] as if the 1 Mb/s block ([`radio::SI4463_DUAL_1M`]) held
    /// `dual_bytes` payload bytes (the other radio profiles as they are): what
    /// [`LinkMode::dual_sync16`] compares at 38 and 39 bytes.
    pub const fn one_code_in(&self, layout: &[Width], dual_bytes: usize) -> Option<(u8, u8, u32)> {
        let Some(rule) = self.one_codeword else {
            return None;
        };
        if matches!(self.fec, Fec::DetectOnly | Fec::PcmUep) {
            return None;
        }
        let base = self.per_mix_parity_bits(layout);
        let data = self.one_codeword_data_bits(layout);
        let budget = match rule {
            OneCodeword::Lean | OneCodeword::Same => base,
            OneCodeword::Plus(x) => base + x as u32,
            OneCodeword::Budget(n, _) => n as u32,
            // one mix: the per-mix code is the block's one codeword already
            OneCodeword::Fill if layout.len() < 2 => base,
            // (`FillAll`: the same room; `bare` is then every bit the codeword covers)
            OneCodeword::Fill | OneCodeword::FillAll => {
                // the plan less the per-mix parity, against the payload less the control bit of
                // the smallest radio profile's block it fits with never less parity than the
                // per-mix codes (the 1 Mb/s block for every layout it holds, so those plans do
                // not depend on the radio); a layout no block holds that way does not fit
                let bare = self.per_mix_bits_per_block(layout) - base - BLOCK_HEADER_BITS;
                let mut room = 0;
                let mut i = 0;
                while i < radio::REGISTRY.len() {
                    let bytes = if radio::REGISTRY[i].id == radio::SI4463_DUAL_1M.id {
                        dual_bytes
                    } else {
                        radio::REGISTRY[i].block_payload_bytes
                    };
                    let r = bytes as u32 * 8 - 1;
                    if bare + base <= r && (room == 0 || r < room) {
                        room = r;
                    }
                    i += 1;
                }
                if room == 0 {
                    return None;
                }
                // `FillAll` on a layout whose per-mix plan fits the `narrow` carrier's block (one
                // stereo mix, so by the 2x rule two mono ones too): fill that block, not the
                // 1 Mb/s one, so the layout still runs on `narrow`
                if matches!(rule, OneCodeword::FillAll) && bare + base <= NARROW_PLAN_BITS && NARROW_PLAN_BITS < room {
                    room = NARROW_PLAN_BITS;
                }
                room - bare
            }
        };
        Self::code_for(rule, budget, data)
    }
    /// The code a one-codeword rule spends `budget` parity bits on: the smallest field (m 7..=10)
    /// whose code holds the data and the parity ([`LinkMode::one_code`]).
    const fn code_for(rule: OneCodeword, budget: u32, data: u32) -> Option<(u8, u8, u32)> {
        let mut m = 7u32;
        while m <= 10 {
            let mut t = budget / m;
            if t > 12 {
                t = 12;
            }
            if matches!(rule, OneCodeword::Fill | OneCodeword::FillAll) && t > FILL_T_MAX {
                t = FILL_T_MAX;
            }
            if let OneCodeword::Budget(_, cap) = rule {
                if cap > 0 && t > cap as u32 {
                    t = cap as u32;
                }
            }
            let detect = match rule {
                OneCodeword::Same | OneCodeword::Budget(..) => budget - m * t,
                // at most 8 detection bits; any bits past them stay unused
                OneCodeword::Fill | OneCodeword::FillAll => {
                    let d = budget - m * t;
                    if d > 8 {
                        8
                    } else {
                        d
                    }
                }
                _ => 0,
            };
            if t >= 1 && data + detect + m * t < (1 << m) {
                return Some((m as u8, t as u8, detect));
            }
            m += 1;
        }
        None
    }
    /// [`LinkMode::bits_per_block`] with one codeword per mix (what the mode sent before one
    /// codeword per block).
    pub const fn per_mix_bits_per_block(&self, layout: &[Width]) -> u32 {
        LinkMode { one_codeword: None, ..*self }.bits_per_block(layout)
    }
    /// Bits on air per block for a carrier layout.
    pub const fn bits_per_block(&self, layout: &[Width]) -> u32 {
        let mut bits = BLOCK_HEADER_BITS + BLOCK_DESC_BITS + BLOCK_TAG_BITS;
        let one = self.one_codeword.is_some();
        let mut i = 0;
        while i < layout.len() {
            bits += self.codec(layout[i]).bits_per_group() * GROUPS_PER_BLOCK
                + self.codec(layout[i]).resync_bits()
                + Self::side_bits(i, layout[i]);
            if !one {
                bits += self.parity_bits_per_block(layout[i]);
            }
            i += 1;
        }
        if one {
            // a layout no code fits has no plan (`osrf_audio::BlockPlan::new` refuses it): count
            // it with the per-mix parity, so it does not fit where a fill found no room
            match self.one_code(layout) {
                Some((m, t, detect)) => bits += m as u32 * t as u32 + detect,
                None => bits += self.per_mix_parity_bits(layout),
            }
        }
        bits
    }
    /// Air rate a layout needs, bits per second.
    pub const fn air_bits_per_second(&self, layout: &[Width]) -> u32 {
        self.bits_per_block(layout) * (GROUPS_PER_SECOND / GROUPS_PER_BLOCK)
    }
    /// Whether a layout fits the `dual` carrier: its block ([`radio::SI4463_DUAL_1M`], plan and
    /// control bit).  Was the nominal rate against [`AIR_BITS_PER_SECOND`] until the 8-bit sync
    /// word (2026-10-25): [`Self::air_bits_per_second`] counts a 24-bit header, which the
    /// 39-byte block's 16-bit one no longer is, so a full block reads 1,005 kb/s.
    pub const fn fits(&self, layout: &[Width]) -> bool {
        self.fits_profile(layout, &radio::SI4463_DUAL_1M)
    }
    /// Whether a layout fits a radio profile's block: the plan (less the 24-bit header the PHY
    /// owns) and the in-band control bit.
    pub const fn fits_profile(&self, layout: &[Width], profile: &radio::RadioProfile) -> bool {
        // Low latency v2 keeps its advertised density fixed; do not introduce
        // new odd-width rows just because the leaner mono coder has spare bits.
        (self.id != 1 || layouts::units(layout) <= self.unit_capacity(profile.block_payload_bytes as u32, true) as u32)
            && self.bits_per_block(layout) - BLOCK_HEADER_BITS < profile.block_payload_bytes as u32 * 8
    }
    /// Whether this mode's blocks keep the 16-bit sync word on the `dual_gapless` carrier
    /// (`osrf_stream::DUAL_994K`, [`radio::SI4463_DUAL_1M_SYNC16_BYTES`] = 38 bytes) rather than
    /// the 8-bit one (`DUAL_994K_S8`, 39; 2026-10-25): when the 39th byte would buy the mode
    /// nothing, so it would only lose sync margin (Jacob, 2026-10-25).  That is: for every layout
    /// the mode offers on [`radio::SI4463_DUAL_1M`] (a layout row whose plan fits the 39-byte
    /// block and the control bit, within [`Self::unit_capacity`]; the const stand-in for
    /// [`layouts::valid`], whose [`profiles::find`] is not const and holds for every such row of
    /// a registry mode), the one codeword's protection (BCH m, t and detection bits,
    /// [`Self::one_code_in`]) is the same with a 38-byte block as with a 39-byte one, and the plan
    /// (then the same at both sizes) fits 38 bytes with the control bit.  A mode without a
    /// one-codeword rule (`one_codeword: None`) has the same plan at both sizes, so only the fit
    /// counts.  A mode that offers no layout there (`pcm`) keeps the carrier's 39 bytes.  Today
    /// that is `high_quality` (its `[S]` already at the fill's t 7 + 8; simulated
    /// at 0.07 mutes/s at BER 3e-3 on 16 bits, 0.74 on 8) and `low_latency` (at most 290 bits).
    pub const fn dual_sync16(&self) -> bool {
        let full = radio::SI4463_DUAL_1M.block_payload_bytes;
        let short = radio::SI4463_DUAL_1M_SYNC16_BYTES;
        let mut any = false;
        let mut r = 0;
        while r < layouts::REGISTRY.len() {
            let layout = layouts::REGISTRY[r].1;
            let offered = self.fits_profile(layout, &radio::SI4463_DUAL_1M)
                && layouts::units(layout) <= self.unit_capacity(full as u32, true) as u32;
            if offered {
                any = true;
                let same = match (self.one_code_in(layout, short), self.one_code_in(layout, full)) {
                    (None, None) => true,
                    (Some((m0, t0, d0)), Some((m1, t1, d1))) => m0 == m1 && t0 == t1 && d0 == d1,
                    _ => false,
                };
                // the plan at 39 bytes, then also the plan at 38; plus the in-band control bit
                let fits_short = self.bits_per_block(layout) - BLOCK_HEADER_BITS + 1 <= short as u32 * 8;
                if !same || !fits_short {
                    return false;
                }
            }
            r += 1;
        }
        any
    }
    /// Whether a pack plays this mode's blocks a group at a time as they arrive, before the
    /// block's check (D49 streaming), rather than whole checked blocks.  None (Jacob,
    /// 2026-10-25): with one codeword over the whole block (`FillAll`) every streamed group is
    /// played from uncorrected bits, and a correction can only fix the groups not yet out, which
    /// ticked at BER 3e-3 on the bench (`docs/link/detect_all.md`); and streaming bought no
    /// latency (the pack's take is anchored to the block's last bit off the air): measured end
    /// to end, `standard` 3.78 ms streamed vs 3.77 whole, `direct` 2.74 vs 2.75.
    pub const fn streams_play(&self) -> bool {
        false
    }
    /// The payload bytes this mode's blocks take on a carrier of `carrier_bytes` a block (the
    /// stream PHY's frame, the in-band control bit its last bit): on the `dual_gapless` carrier
    /// ([`radio::SI4463_DUAL_1M`]) [`radio::SI4463_DUAL_1M_SYNC16_BYTES`] for a
    /// [`Self::dual_sync16`] mode; otherwise the carrier's.  Rack and pack both take it from the
    /// mode (the pack's deframer reads either format, by its sync word).
    pub const fn dual_frame_bytes(&self, carrier_bytes: usize) -> usize {
        if carrier_bytes == radio::SI4463_DUAL_1M.block_payload_bytes && self.dual_sync16() {
            radio::SI4463_DUAL_1M_SYNC16_BYTES
        } else {
            carrier_bytes
        }
    }
    /// Whether a layout fits the `narrow` carrier (one stereo mix).
    pub const fn fits_narrow(&self, layout: &[Width]) -> bool {
        self.air_bits_per_second(layout) <= NARROW_AIR_BITS_PER_SECOND
    }
    /// Operator-visible capacity in mono units (stereo uses two). Keep a
    /// consistent 2:1 width ratio even when raw packing could squeeze an odd
    /// extra unit into one ordering. Legacy registered rows stay decodable.
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
    #[inline(never)]
    pub const fn unit_capacity(&self, payload_bytes: u32, in_band: bool) -> u16 {
        let stereo = [Width::Stereo; layouts::MAX_MIXES];
        let (mut n, mut best) = (1, 0);
        while n <= stereo.len() {
            if self.bits_per_block(stereo.split_at(n).0) - BLOCK_HEADER_BITS + in_band as u32 <= payload_bytes * 8 {
                best = n as u16 * 2;
            }
            n += 1;
        }
        best
    }
    /// Audio channels per MHz of declared carrier bandwidth, times 10 (so 3.3 → 33).
    pub const fn channels_per_mhz_x10(layout: &[Width], strict: bool) -> u32 {
        let mut ch = 0;
        let mut i = 0;
        while i < layout.len() {
            ch += layout[i].audio_channels(strict);
            i += 1;
        }
        ch * 10_000 / CARRIER_KHZ
    }
    /// Whether a layout meets the WMAS three-channels-per-MHz floor.
    pub const fn meets_wmas_floor(layout: &[Width], strict: bool) -> bool {
        Self::channels_per_mhz_x10(layout, strict) >= WMAS_CHANNELS_PER_MHZ * 10
    }
    /// Extra wait the FEC decoder needs before it can hand out the first group of a block.
    pub const fn fec_wait_us(&self) -> u32 {
        match self.fec {
            Fec::DetectOnly => 0,
            Fec::Block45LowBand | Fec::LowBands2 | Fec::LowBands2Strong | Fec::Block45All | Fec::Block1All | Fec::PcmUep => {
                (GROUPS_PER_BLOCK - 1) * (GROUP as u32) * 1_000_000 / SAMPLE_RATE
                    + GROUP as u32 * 1_000_000 / SAMPLE_RATE
            }
        }
    }
    /// Estimated analog-in to analog-out latency in microseconds (the mono
    /// codec of a mode has the same delay as its stereo codec).
    pub const fn latency_us(&self) -> u32 {
        let codec_us = self.stereo.delay_samples() * 1_000_000 / SAMPLE_RATE;
        stages::ADC_US
            + stages::GROUP_US
            + codec_us
            + stages::AIR_US
            + self.fec_wait_us()
            + stages::MERGE_US
            + stages::DAC_US
    }
}

/// Lowest latency: full-band codec, no filter bank.  Every bit of every sample code is under
/// a one-error BCH and the tag (2026-10-01).  Detection only (until 2026-09-30) popped at every
/// bit error; BCH on the top two bits then left the lower bits bare, and one wrong low bit
/// swelled the decoder's step size, a ~6 ms burst up to +5 dB on a test tone.
pub const DIRECT: LinkMode = LinkMode {
    id: 2,
    // family 2 (one one-error BCH per mix) retired for one codeword per block; family 10 for
    // the 8-bit sync word's 39-byte block (`docs/link/air_overhead.md`, 2026-10-25)
    family: 23,
    name: "direct",
    label: "Direct",
    stereo_name: "fb384",
    stereo: Codec::Fullband(&fb::FB384),
    stereo_shaped: None,
    mono_name: "fb192m",
    mono: Codec::Fullband(&fb::FB192M),
    fec: Fec::Block1All,
    // one BCH(m 9, t 3) and 4 detection bits over both mixes (four mono), in the bits the
    // block left free (31 against 2 x 8 or 4 x 7; `docs/link/one_codeword.md`)
    one_codeword: Some(OneCodeword::Fill),
};
/// The sub-band codec on the 8-tap tree (0.375 ms of filter delay, not
/// 0.875), no correction: for a small stage where hits are rare and every
/// half millisecond counts. Family 13 replaces family 1: its leaner mono
/// member fits four mono with control; unchanged stereo and detection/latency.
pub const LOW_LATENCY: LinkMode = LinkMode {
    id: 1,
    family: 13,
    name: "low_latency",
    label: "Low latency",
    stereo_name: "sb384as_t8",
    stereo: Codec::Subband(&sb::SB384AS_T8),
    stereo_shaped: None,
    mono_name: "sb180m_t8",
    mono: Codec::Subband(&sb::SB180M_T8),
    fec: Fec::DetectOnly,
    one_codeword: None,
};
/// **Default.** Best sound with the bits that matter protected.
pub const STANDARD: LinkMode = LinkMode {
    id: 0,
    // family 0 (sb372rs_m168) retired 2026-10-15: same bits, other codec, so a new id; family 5
    // (one codeword per mix) retired with one codeword per block (`docs/link/one_codeword.md`);
    // family 7 (that codeword over the low band only) retired with every bit under it
    // (`docs/link/detect_all.md`, 2026-10-24); family 14 for
    // the 8-bit sync word's 39-byte block (`docs/link/air_overhead.md`, 2026-10-25)
    family: 19,
    name: "standard",
    label: "Standard",
    // sb384as with a per-block step-size resync (2026-09-30): a lost block's error is
    // gone 3-7 dB sooner, for one bit per group of channel B's 18-24 kHz band; on the
    // mixed 16+8 tree since 2026-10-01 (0.34 ms less filter delay, not heard in a blind
    // test).  Since 2026-10-15 `sb372hf_a`: the 18-24 kHz bands' 4 bits a group moved to
    // 6-18 kHz (same 31 bits, resync field and BCH groups; docs/codec/hf_realloc.md);
    // `sb372rs_m168` before.
    stereo_name: "sb372hf_a",
    stereo: Codec::Subband(&sb::SB372HF_A),
    // the rack's encoder since 2026-10-17: band 0's noise shaped (`_nsc`, docs/codec/ns_cheap.md),
    // the same stream: packs decode it as sb372hf_a
    stereo_shaped: Some(&sb::SB372HF_A_NSC),
    mono_name: "sb192m_m168",
    mono: Codec::Subband(&sb::SB192M_M168),
    // the per-mix codes' budget and the block they fit (`Fill`'s room); the codeword covers more
    fec: Fec::Block45LowBand,
    // every bit of the block (descriptor, tag, resync fields and **every** codec bit, 274 on two
    // stereo) under one BCH(m 9, t 3) and 2 detection bits: the 29 bits the block leaves, where
    // family 7 had one BCH(m 8, t 3) and 4 detection bits over the 138 low-band data bits and the
    // other 136 codec bits bare (`docs/link/detect_all.md`)
    one_codeword: Some(OneCodeword::FillAll),
};
/// `standard` with one more band-0 bit in channel B (`sb372hf_c`, 2026-10-15): slightly better
/// by ear in a blind listen, but its BCH groups carry 15 protected bits a group instead of 14
/// under the same (7, 2) code, so at a high bit error rate ~12 % more groups are concealed
/// (lab).  For where the signal is good.  The operator picks it: with no pack-to-rack link the
/// rack cannot know a pack's signal.  The mono codec is `standard`'s.
pub const CLEAR: LinkMode = LinkMode {
    id: 4,
    // family 4 (one codeword per mix) retired with one codeword per block; family 8 (that
    // codeword over the low band only) with every bit under it (`docs/link/detect_all.md`);
    // family 15 for the 8-bit sync word's 39-byte block (`docs/link/air_overhead.md`, 2026-10-25)
    family: 20,
    name: "clear",
    label: "Clear",
    stereo_name: "sb372hf_c",
    stereo: Codec::Subband(&sb::SB372HF_C),
    // as `standard`'s: `_c_nsc`, the same stream as sb372hf_c
    stereo_shaped: Some(&sb::SB372HF_C_NSC),
    mono_name: "sb192m_m168",
    mono: Codec::Subband(&sb::SB192M_M168),
    fec: Fec::Block45LowBand,
    // as `standard`: every bit under one codeword (two stereo: BCH(m 9, t 3) + 2 over 274)
    one_codeword: Some(OneCodeword::FillAll),
};
/// Every bit protected at a slightly lower codec rate: the back of the room.
pub const RANGE: LinkMode = LinkMode {
    id: 3,
    // family 3 (one BCH per mix) retired for one codeword per block; family 9 for
    // the 8-bit sync word's 39-byte block (`docs/link/air_overhead.md`, 2026-10-25)
    family: 22,
    name: "range",
    label: "Range",
    stereo_name: "sb324as",
    stereo: Codec::Subband(&sb::SB324AS),
    stereo_shaped: None,
    mono_name: "sb168m",
    mono: Codec::Subband(&sb::SB168M),
    fec: Fec::Block45All,
    // one BCH(m 9, t 7) over every mix (and 8 detection bits on two stereo), in the bits the
    // block left free (71 / 63 against 48 / 56; `docs/link/one_codeword.md`)
    one_codeword: Some(OneCodeword::Fill),
};

/// Uncompressed: one stereo mix of 16-bit PCM (1536 kb/s), no codec delay, the top 10 bits of
/// every sample under two BCH(m 8, t 6) codewords and a codeword's failure filled sample by
/// sample ([`Fec::PcmUep`], `docs/link/pcm_mode.md`).  Needs the PROVISIONAL ~2 Mb/s carrier
/// ([`radio::FG23_4GFSK_2M`]); its one layout is [`SINGLE_STEREO`] (profile 0x0602).  Not in
/// the 1 Mb/s menu [`ALL`].  Local id 5 and family 6: `clear` has id and family 4 and
/// `standard` family 5 (MP10), so `pcm` takes the next free of each (`mode_profile_id.md`).
pub const PCM: LinkMode = LinkMode {
    id: 5,
    family: 6,
    name: "pcm",
    label: "PCM",
    stereo_name: "pcm16",
    stereo: Codec::Pcm(&pcm_presets::PCM16),
    // the struct needs one; no layout offers a mono PCM mix
    stereo_shaped: None,
    mono_name: "pcm16m",
    mono: Codec::Pcm(&pcm_presets::PCM16M),
    fec: Fec::PcmUep,
    one_codeword: None,
};

/// High quality: three stereo mixes on the PROVISIONAL ~2 Mb/s carrier ([`radio::FG23_4GFSK_2M`],
/// the `[S, S, S]` row, profile 0x0B13) where `standard` carries four, each with 42 % more codec
/// bits (`sb528hq`, 528 kb/s; `docs/codec/hq_modes.md`).  Most of them go to the 0-6 kHz band
/// (channel A 10 bits, B 10), so band 0 needs the 10-bit fixed-point build
/// (`osrf_codec::hq::fx`, the `hq` feature) at both ends; nothing above ~18 kHz, as `standard`.
/// Both channels' two lowest bands (0-12 kHz) under the block's one codeword, which fills the
/// bits the block leaves ([`OneCodeword::Fill`]: on `[S, S, S]` a BCH(m 9, t 7) + 7 detection
/// bits, `range`'s two-stereo code, over 441 data bits).  The mono member (`sb264hqm`, 264 kb/s,
/// with a resync field) takes about half a stereo slot, so every row of at most 6 slot units fits
/// the ~2 Mb/s block (`[M; 6]`, `[S, S, M, M]`, ...) and `[S]`, `[M]` and `[M, M]` the 1 Mb/s one
/// (32 rows). Excluded from legacy [`ALL`]; the experimental `hq-menu` feature
/// appends it to [`MENU`], with ten-bit app integration required. Local id 6 and family 11, the next free of each
/// (families 0-10 are taken or retired).
pub const HIGH_QUALITY: LinkMode = LinkMode {
    id: 6,
    // family 11 (the codeword over 0-12 kHz only) retired with every bit under it
    // (`docs/link/detect_all.md`)
    family: 16,
    name: "high_quality",
    label: "High quality",
    stereo_name: "sb528hq",
    stereo: Codec::Subband(&sb::SB528HQ),
    stereo_shaped: None,
    mono_name: "sb264hqm",
    mono: Codec::Subband(&sb::SB264HQM),
    fec: Fec::LowBands2,
    // every bit under the one codeword (`docs/link/detect_all.md`): `[S]` BCH(m 9, t 7) + 8 over
    // 197 data bits where family 11 had (8, 2) over 157 and 40 bits bare; `[S, S, S]` (10, 7)
    // over 561 where it had (9, 7) + 7 over 441 and 120 bare
    one_codeword: Some(OneCodeword::FillAll),
};

/// Max quality: 768 kb/s stereo or 360 kb/s mono (384 until family 17). One stereo or two mono
/// fit the 1 Mb/s carrier; two stereo or four mono fit the provisional 2 Mb/s
/// carrier. Requires the ten-bit codec at both ends. Not exposed by board menus
/// without the experimental `hq-menu` feature; board timing/listening remain unqualified.
/// Local id 7 / family 12 extend, and never renumber, the existing registry.
pub const MAX_QUALITY: LinkMode = LinkMode {
    id: 7,
    // family 12 (the codeword over 0-12 kHz only) retired with every bit under it, and 17
    // (every bit under it, the 384 kb/s mono) for the 360 kb/s mono (`docs/link/detect_all.md`);
    // family 18 for the 8-bit sync word's 39-byte block (`docs/link/air_overhead.md`, 2026-10-25)
    family: 21,
    name: "max_quality",
    label: "Max quality",
    stereo_name: "sb768rs_m168",
    stereo: Codec::Subband(&sb::SB768RS_M168),
    stereo_shaped: None,
    // `sb384maxm` until family 17; two bits a group off (12-18 and 18-24 kHz) go to the
    // codeword: `[M, M]` BCH(m 9, t 4) + 1 where family 17 had (9, 2) + 3
    mono_name: "sb360maxm",
    mono: Codec::Subband(&sb::SB360MAXM),
    fec: Fec::LowBands2Strong,
    // every bit under the one codeword (`docs/link/detect_all.md`): on `[S]` (1 Mb/s) that is
    // BCH(m 9, t 2) + 8 over 277 data bits, where family 12 had (8, 3) over 169 and 108 bits bare
    // (fewer errors corrected, none played: the trade in detect_all.md §5); `[S, S]` (10, 7) + 8
    // over 538 where it had (9, 7) + 8 over 322
    one_codeword: Some(OneCodeword::FillAll),
};

/// Lab variants with one BCH codeword per block instead of one per mix (`docs/link/one_codeword.md`,
/// 2026-10-15).  Same codecs, same protected bits, same tag, resync fields and descriptor as the mode
/// each is made from; only the codeword grouping and the parity differ.  **Not shipping**: not
/// in [`ALL`] or [`REGISTRY`]; their profiles resolve only with the `lab` feature
/// ([`profiles::LAB_REGISTRY`]).  Families and local ids from 0x81 up, so they can never meet a
/// shipping number.
pub mod lab {
    use super::*;
    const fn one(base: LinkMode, id: u8, name: &'static str, label: &'static str, rule: OneCodeword) -> LinkMode {
        LinkMode { id, family: id, name, label, one_codeword: Some(rule), ..base }
    }
    /// `standard`, one BCH(m 8, t 3) over the block (24 parity bits against 2 x 14 or 4 x 7).
    pub const STANDARD_1CW: LinkMode = one(STANDARD, 0x81, "standard_1cw", "Standard 1cw", OneCodeword::Lean);
    /// `standard`, one BCH(m 8, t 3) and 4 detection parity bits in it (28, as today).
    pub const STANDARD_1CW_S: LinkMode = one(STANDARD, 0x82, "standard_1cw_s", "Standard 1cw same", OneCodeword::Same);
    /// `standard`, one BCH(m 8, t 4) (32 parity bits, 4 more than today: does not fit the
    /// Si4463 block with the control bit; for comparison).
    pub const STANDARD_1CW_T4: LinkMode = one(STANDARD, 0x83, "standard_1cw_t4", "Standard 1cw t4", OneCodeword::Plus(4));
    pub const CLEAR_1CW: LinkMode = one(CLEAR, 0x84, "clear_1cw", "Clear 1cw", OneCodeword::Lean);
    pub const CLEAR_1CW_S: LinkMode = one(CLEAR, 0x85, "clear_1cw_s", "Clear 1cw same", OneCodeword::Same);
    pub const RANGE_1CW: LinkMode = one(RANGE, 0x86, "range_1cw", "Range 1cw", OneCodeword::Lean);
    pub const RANGE_1CW_S: LinkMode = one(RANGE, 0x87, "range_1cw_s", "Range 1cw same", OneCodeword::Same);
    pub const DIRECT_1CW: LinkMode = one(DIRECT, 0x88, "direct_1cw", "Direct 1cw", OneCodeword::Lean);
    pub const DIRECT_1CW_S: LinkMode = one(DIRECT, 0x89, "direct_1cw_s", "Direct 1cw same", OneCodeword::Same);
    /// EXPERIMENTAL (`air-2m-quad`): `standard`, one codeword spending 36 of the ~2 Mb/s
    /// block's spare bits as well (39 / 47 spare): BCH(m 9, t 10), 90 parity bits against the
    /// per-mix codes' 56.  Its profiles are the ~2 Mb/s layouts' only (0x8A04, 0x8A05).
    pub const STANDARD_1CW_P36: LinkMode = one(STANDARD, 0x8A, "standard_1cw_p36", "Standard 1cw +36", OneCodeword::Plus(36));
    /// `direct` and `range` with the block's spare bits too ([`OneCodeword::Fill`]): `direct`
    /// leaves 31 of the 1 Mb/s block's bits for parity on either layout, one BCH(m 9, t 3) and 4
    /// detection bits; `range` 71 / 63, one BCH(m 9, t 7) and 8 / 0.
    pub const DIRECT_1CW_F: LinkMode = one(DIRECT, 0x8B, "direct_1cw_f", "Direct 1cw fill", OneCodeword::Fill);
    pub const RANGE_1CW_F: LinkMode = one(RANGE, 0x8C, "range_1cw_f", "Range 1cw fill", OneCodeword::Fill);
    pub const ALL: [&LinkMode; 11] = [
        &STANDARD_1CW,
        &STANDARD_1CW_S,
        &STANDARD_1CW_T4,
        &CLEAR_1CW,
        &CLEAR_1CW_S,
        &RANGE_1CW,
        &RANGE_1CW_S,
        &DIRECT_1CW,
        &DIRECT_1CW_S,
        &DIRECT_1CW_F,
        &RANGE_1CW_F,
    ];
    /// `standard` with **every** bit under the block's one codeword (`docs/link/detect_all.md`,
    /// 2026-10-24): the same codecs and codec bits, the same block length, and the keyed tag over
    /// every bit (it covers what the codeword covers), so no bit is ever played unchecked.  Only
    /// the parity's grouping differs from `standard`: today's 28 bits (BCH(m 8, t 3) + 4 detection
    /// over the 138 low-band data bits) become one BCH(m 9, t 3) + 1 detection bit over all 274
    /// (two stereo; four mono 272).  `_s` also spends the block's one spare bit (2 detection
    /// bits, 327 of 327); `_t2` the same 29 bits as BCH(m 9, t 2) + 11 detection bits.
    /// **Not shipping**: not in [`lab::ALL`], [`ALL`] or [`REGISTRY`]; profiles only with the
    /// `lab` feature.
    const fn all(id: u8, name: &'static str, label: &'static str, rule: OneCodeword) -> LinkMode {
        LinkMode { id, family: id, name, label, fec: Fec::Block45All, one_codeword: Some(rule), ..STANDARD }
    }
    pub const STANDARD_ALL: LinkMode = all(0x8D, "standard_all", "Standard all bits", OneCodeword::Budget(28, 0));
    pub const STANDARD_ALL_S: LinkMode = all(0x8E, "standard_all_s", "Standard all bits +1", OneCodeword::Budget(29, 0));
    pub const STANDARD_ALL_T2: LinkMode = all(0x8F, "standard_all_t2", "Standard all bits t2", OneCodeword::Budget(29, 2));
    pub const DETECT_ALL: [&LinkMode; 3] = [&STANDARD_ALL, &STANDARD_ALL_S, &STANDARD_ALL_T2];
    /// Codec bits for parity on the rows whose block is full once every bit is under the
    /// codeword (`docs/link/detect_all.md` §5, 2026-10-25): the shipping mode with a lab mono
    /// (and for `standard_b1` also stereo) codec.  **Not shipping**; for Jacob to pick.
    const fn mono(base: LinkMode, id: u8, name: &'static str, label: &'static str, mono_name: &'static str, mono: &'static sbadpcm::Config) -> LinkMode {
        LinkMode { id, family: id, name, label, mono_name, mono: Codec::Subband(mono), ..base }
    }
    pub const MAX_QUALITY_MB1: LinkMode = mono(MAX_QUALITY, 0x90, "max_quality_mb1", "Max quality mono -1", "sb384maxm_b1", &sb::SB384MAXM_B1);
    pub const MAX_QUALITY_MB2: LinkMode = mono(MAX_QUALITY, 0x91, "max_quality_mb2", "Max quality mono -2", "sb384maxm_b2", &sb::SB384MAXM_B2);
    pub const HIGH_QUALITY_MB1: LinkMode = mono(HIGH_QUALITY, 0x92, "high_quality_mb1", "High quality mono -1", "sb264hqm_b1", &sb::SB264HQM_B1);
    pub const STANDARD_MB1: LinkMode = mono(STANDARD, 0x93, "standard_mb1", "Standard mono -1", "sb192m_m168_b1", &sb::SB192M_M168_B1);
    pub const STANDARD_SB1: LinkMode = LinkMode { id: 0x94, family: 0x94, name: "standard_sb1", label: "Standard stereo -1", stereo_name: "sb372hf_a_b1", stereo: Codec::Subband(&sb::SB372HF_A_B1), stereo_shaped: None, ..STANDARD };
    pub const STANDARD_B1: LinkMode = mono(STANDARD_SB1, 0x95, "standard_b1", "Standard mono and stereo -1", "sb192m_m168_b1", &sb::SB192M_M168_B1);
    pub const MONO_BITS: [&LinkMode; 6] = [&MAX_QUALITY_MB1, &MAX_QUALITY_MB2, &HIGH_QUALITY_MB1, &STANDARD_MB1, &STANDARD_SB1, &STANDARD_B1];
    /// The per-mix mode a lab variant is made from.
    pub fn base(mode: &LinkMode) -> Option<&'static LinkMode> {
        // (a lab mode's own fields never match a shipping one's `one_codeword: None`; the
        // codecs and the FEC do)
        REGISTRY.iter().copied().find(|m| m.stereo_name == mode.stereo_name && m.mono_name == mode.mono_name && m.fec == mode.fec)
    }
}

/// Shipping link modes, in menu order.  [`STANDARD`] is the default.  Menu order is not the
/// air id: that is [`LinkMode::id`] (until air format 3 the index here was the mode's 2-bit id
/// in the block descriptor).
/// `clear` came last (2026-10-15) so the rack's mode indices and stored settings keep their meaning.
pub const ALL: [&LinkMode; 5] = [&STANDARD, &LOW_LATENCY, &DIRECT, &RANGE, &CLEAR];
/// Modes available to applications in this build. Original menu indices 0–4
/// stay fixed; HQ appends at index 5 and Max at 6 (their stable IDs are 6 and 7).
/// Ten-bit codec/runtime integration is separately required by the application.
#[cfg(feature = "hq-menu")]
pub const MENU: &[&LinkMode] = &[&STANDARD, &LOW_LATENCY, &DIRECT, &RANGE, &CLEAR, &HIGH_QUALITY, &MAX_QUALITY];
#[cfg(not(feature = "hq-menu"))]
pub const MENU: &[&LinkMode] = &ALL;

pub const DEFAULT: &LinkMode = &STANDARD;

/// Every link mode this build knows, by stable id.  New presets (PCM, higher quality) are
/// added here as data, with a new id, and reach the air through [`profiles::REGISTRY`].
pub const REGISTRY: [&LinkMode; 8] = [&STANDARD, &LOW_LATENCY, &DIRECT, &RANGE, &CLEAR, &PCM, &HIGH_QUALITY, &MAX_QUALITY];
/// The modes off the 1 Mb/s menu that still have link profiles on every layout row they fit
/// (on some radio profile), as the menu's modes do: [`HIGH_QUALITY`] and [`MAX_QUALITY`].  ([`PCM`] has its one
/// row only.)
pub const WIDE_MODES: [&LinkMode; 2] = [&HIGH_QUALITY, &MAX_QUALITY];

/// Stable id of a mode.
pub const fn id(mode: &LinkMode) -> PresetId {
    mode.id
}
/// The mode with id `id`, if this build knows it.
pub fn by_id(id: PresetId) -> Option<&'static LinkMode> {
    REGISTRY.iter().copied().find(|m| m.id == id)
}

/// Look a mode up by its config name in this build's [`MENU`].
pub fn by_name(name: &str) -> Option<&'static LinkMode> {
    MENU.iter().copied().find(|m| m.name == name)
}
/// Look any mode this build knows up by name ([`REGISTRY`]: [`PCM`] too; with the `lab`
/// feature [`lab::ALL`] too).
pub fn by_name_any(name: &str) -> Option<&'static LinkMode> {
    REGISTRY.iter().copied().find(|m| m.name == name).or_else(|| {
        if cfg!(feature = "lab") {
            lab::ALL.iter().copied().chain([&lab::STANDARD_1CW_P36]).chain(lab::DETECT_ALL).chain(lab::MONO_BITS).find(|m| m.name == name)
        } else {
            None
        }
    })
}
/// A mode's index in [`MENU`] (the rack menu's and the codec cores' mode number), found by its
/// [`LinkMode::id`]; `None` for a mode not in this build's menu ([`PCM`]).  Never compare modes
/// by address (`core::ptr::eq`): a `const` item has no one address, so `&CLEAR` in one crate
/// and `ALL`'s entry in another may differ (a review reproduced it in a debug build, 2026-10-15).
pub fn menu_index(mode: &LinkMode) -> Option<u8> {
    MENU.iter().position(|m| m.id == mode.id).map(|i| i as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;

    /// [`LinkMode::dual_sync16`] against an independent computation: per offered 1 Mb/s layout
    /// ([`layouts::offered`], the runtime rule), the one codeword's (m, t, detect) with the 1 Mb/s
    /// block at 38 and at 39 bytes, and the plan's fit in 38.  Prints the per-mode table
    /// (`--nocapture`).
    #[test]
    fn dual_sync16_is_where_the_39th_byte_buys_nothing() {
        let r39 = &radio::SI4463_DUAL_1M;
        let mut modes: std::vec::Vec<&LinkMode> = ALL.iter().copied().chain(WIDE_MODES).chain([&PCM]).collect();
        modes.extend(lab::ALL.iter().copied().chain(lab::DETECT_ALL).chain(lab::MONO_BITS));
        for mode in modes {
            let mut all_same = true;
            let mut any = false;
            let mut rows = std::string::String::new();
            for (id, layout) in layouts::REGISTRY.iter().copied() {
                // lab modes have no shipping profile: take the fit rule alone for them
                let offered = if mode.id >= 0x81 {
                    mode.fits_profile(layout, r39) && layouts::units(layout) <= mode.unit_capacity(39, true) as u32
                } else {
                    layouts::valid(mode, layout, r39)
                };
                if !offered {
                    continue;
                }
                let c38 = mode.one_code_in(layout, 38);
                let c39 = mode.one_code_in(layout, 39);
                let fit38 = mode.bits_per_block(layout) - BLOCK_HEADER_BITS + 1 <= 38 * 8;
                let same = c38 == c39 && fit38;
                any = true;
                all_same &= same;
                let f = |c: Option<(u8, u8, u32)>| c.map(|(m, t, d)| std::format!("m{m} t{t} d{d}")).unwrap_or("-".into());
                rows += &std::format!(" [{id}: {} / {} plan {}{}]", f(c38), f(c39), mode.bits_per_block(layout) - BLOCK_HEADER_BITS, if same { "" } else { " *" });
            }
            std::println!("{:18} sync{} {} bytes:{rows}", mode.name, if mode.dual_sync16() { 16 } else { 8 }, mode.dual_frame_bytes(39));
            assert_eq!(mode.dual_sync16(), any && all_same, "{}", mode.name);
        }
        // today's result (Jacob, 2026-10-25)
        for mode in ALL.iter().copied().chain(WIDE_MODES).chain([&PCM]) {
            let expect = mode.name == "high_quality" || mode.name == "low_latency";
            assert_eq!(mode.dual_sync16(), expect, "{}", mode.name);
        }
    }

    #[test]
    fn every_visible_mode_has_twice_as_many_mono_as_stereo_mixes() {
        for mode in ALL.iter().copied().chain([&HIGH_QUALITY, &MAX_QUALITY]) {
            for radio in radio::REGISTRY {
                let rows: std::vec::Vec<_> = layouts::offered(mode, radio).map(|(_, l)| l).collect();
                let stereo = rows.iter().filter(|l| l.iter().all(|w| *w == Width::Stereo)).map(|l| l.len()).max().unwrap_or(0);
                let mono = rows.iter().filter(|l| l.iter().all(|w| *w == Width::Mono)).map(|l| l.len()).max().unwrap_or(0);
                assert!(stereo > 0, "{} {}", mode.name, radio.name);
                assert_eq!(mono, stereo * 2, "{} {}", mode.name, radio.name);
                assert!(rows.iter().all(|l| layouts::units(l) <= mono as u32), "{} {}", mode.name, radio.name);
            }
        }
        assert_eq!(LOW_LATENCY.mono.bits_per_group(), 15);
        assert_eq!(LOW_LATENCY.latency_us(), LinkMode { mono: Codec::Subband(&sb::SB192M_T8), ..LOW_LATENCY }.latency_us());
        assert!(profiles::by_id(0x0100).is_none());
        assert_eq!(profiles::find(&LOW_LATENCY, &QUAD_MONO).unwrap().id, 0x0d01);
    }

    #[test]
    fn every_mode_fits_two_stereo_or_four_mono_mixes() {
        for m in ALL {
            assert!(
                m.fits(&DUAL_STEREO),
                "{} needs {} kb/s for two stereo mixes",
                m.name,
                m.air_bits_per_second(&DUAL_STEREO) / 1000
            );
            assert!(
                m.fits(&QUAD_MONO),
                "{} needs {} kb/s for four mono mixes",
                m.name,
                m.air_bits_per_second(&QUAD_MONO) / 1000
            );
            assert!(m.fits(&SINGLE_STEREO), "{}", m.name);
            assert!(m.fits(&SINGLE_MONO), "{}", m.name);
            assert!(
                !m.fits(&[Width::Stereo, Width::Stereo, Width::Mono]),
                "{} unexpectedly fits 2 stereo + 1 mono",
                m.name
            );
        }
    }

    /// A mode's shaped encoder codes its stereo codec's stream: the same preset but for the
    /// encoder-only `ns_*` fields, so packs decode it unchanged and nothing on air changes.
    #[test]
    fn shaped_encoders_code_the_stereo_codecs_stream() {
        let mut shaped = 0;
        for m in REGISTRY {
            let Some(enc) = m.stereo_shaped else { continue };
            shaped += 1;
            let Codec::Subband(cfg) = m.stereo else { panic!("{}: a shaped encoder needs a sub-band codec", m.name) };
            assert!(enc.shaped() && !cfg.shaped(), "{}", m.name);
            assert!(enc.unshaped() == *cfg, "{}: the shaped encoder's stream differs from {}", m.name, m.stereo_name);
            match m.encoder_codec(Width::Stereo, true) {
                Codec::Subband(c) => assert!(*c == *enc, "{}", m.name),
                _ => panic!("{}", m.name),
            }
            // off, and for mono mixes: the mode's own codecs
            for (w, on) in [(Width::Stereo, false), (Width::Mono, true), (Width::Mono, false)] {
                match (m.encoder_codec(w, on), m.codec(w)) {
                    (Codec::Subband(a), Codec::Subband(b)) => assert!(*a == *b, "{}", m.name),
                    _ => panic!("{}", m.name),
                }
            }
        }
        // standard and clear (2026-10-17); no other mode was listened to with it
        assert_eq!(shaped, 2);
        assert!(STANDARD.stereo_shaped.is_some() && CLEAR.stereo_shaped.is_some());
    }

    #[test]
    fn budget_matches_the_plan() {
        // PLATFORM_PLAN.md §4.6 table, 2026-09-10.
        // 936 until 2026-09-30 (detection only), 972 until 2026-10-01 (BCH t=2 over the top
        // two bits); one-error BCH over every bit: 8 parity bits a mix
        // since one codeword per block (fill, PROPOSED): 327 bits a block, every bit of the
        // 38-byte slot but the control bit; 335 since the 8-bit sync word's 39-byte slot
        // (2026-10-25; the nominal rate counts a 24-bit header, so a full slot reads 1,005 kb/s)
        assert_eq!(DIRECT.per_mix_bits_per_block(&DUAL_STEREO) * 3000, 936_000);
        assert_eq!(DIRECT.air_bits_per_second(&DUAL_STEREO), 1_005_000);
        assert_eq!(DIRECT.parity_bits_per_block(Width::Stereo), 8);
        assert_eq!(DIRECT.parity_bits_per_block(Width::Mono), 7);
        assert_eq!(LOW_LATENCY.air_bits_per_second(&DUAL_STEREO), 936_000);
        // 972 until 2026-09-30: sb372rs gives 12 kb/s of channel B's top band per mix for a
        // 5-bit resync field per block (15 kb/s)
        // 978 until 2026-10-24 (family 7); since every bit is under the one codeword it fills
        // the slot's spare bit too (`FillAll`, `docs/link/detect_all.md`): 327 bits, the same
        // 38-byte slot, the same codec bits
        assert_eq!(STANDARD.per_mix_bits_per_block(&DUAL_STEREO) * 3000, 978_000);
        assert_eq!(STANDARD.air_bits_per_second(&DUAL_STEREO), 1_005_000);
        // clear: the same bits, one more of them in band 0 (2026-10-15)
        assert_eq!(CLEAR.air_bits_per_second(&DUAL_STEREO), 1_005_000);
        assert_eq!(CLEAR.per_mix_bits_per_block(&QUAD_MONO) * 3000, 972_000);
        assert_eq!(CLEAR.air_bits_per_second(&QUAD_MONO), 1_005_000);
        assert_eq!(CLEAR.parity_bits_per_block(Width::Stereo), 14);
        assert_eq!(RANGE.per_mix_bits_per_block(&DUAL_STEREO) * 3000, 912_000);
        assert_eq!(RANGE.air_bits_per_second(&DUAL_STEREO), 981_000);
        assert_eq!(STANDARD.parity_bits_per_block(Width::Stereo), 14);
        assert_eq!(STANDARD.parity_bits_per_block(Width::Mono), 7);
        assert_eq!(RANGE.parity_bits_per_block(Width::Stereo), 24);
        assert_eq!(RANGE.parity_bits_per_block(Width::Mono), 14);
        assert_eq!(
            STANDARD.code(Width::Stereo, 64).unwrap().codeword_bits(),
            78
        );
        assert_eq!(RANGE.code(Width::Stereo, 116).unwrap().codeword_bits(), 140);
        assert_eq!(DIRECT.per_mix_bits_per_block(&QUAD_MONO) * 3000, 972_000);
        assert_eq!(DIRECT.air_bits_per_second(&QUAD_MONO), 1_005_000);
        assert_eq!(LOW_LATENCY.air_bits_per_second(&QUAD_MONO), 936_000);
        assert_eq!(STANDARD.per_mix_bits_per_block(&QUAD_MONO) * 3000, 972_000);
        assert_eq!(STANDARD.air_bits_per_second(&QUAD_MONO), 1_005_000);
        assert_eq!(RANGE.per_mix_bits_per_block(&QUAD_MONO) * 3000, 960_000);
        assert_eq!(RANGE.air_bits_per_second(&QUAD_MONO), 1_005_000);
        // Every layout of every mode fits the 39-byte payload of the stream slot (38 behind the
        // 16-bit sync word until 2026-10-25).
        for m in ALL {
            for l in layouts::ALL {
                assert!(
                    m.bits_per_block(l) - BLOCK_HEADER_BITS <= 39 * 8,
                    "{} {:?}",
                    m.name,
                    l
                );
            }
        }
    }

    #[test]
    fn mono_codecs_are_half_the_stereo_ones_and_same_delay() {
        for m in ALL {
            let (s, mo) = (m.stereo.bits_per_group(), m.mono.bits_per_group());
            assert!(
                (mo * 2).abs_diff(s) <= if m.id == LOW_LATENCY.id { 2 } else { 1 },
                "{}: stereo {s} vs mono {mo}",
                m.name
            );
            assert_eq!(
                m.stereo.delay_samples(),
                m.mono.delay_samples(),
                "{}",
                m.name
            );
        }
    }

    #[test]
    fn wmas_floor() {
        // Two stereo mixes pass only if a stereo mix counts as two channels (plan R14);
        // four mono mixes pass under the strictest reading.
        assert!(LinkMode::meets_wmas_floor(&DUAL_STEREO, false));
        assert!(!LinkMode::meets_wmas_floor(&DUAL_STEREO, true));
        assert!(LinkMode::meets_wmas_floor(&QUAD_MONO, true));
        assert_eq!(LinkMode::channels_per_mhz_x10(&QUAD_MONO, true), 30);
        assert_eq!(LinkMode::channels_per_mhz_x10(&DUAL_STEREO, false), 30);
        assert!(!LinkMode::meets_wmas_floor(&SINGLE_STEREO, false));
    }

    #[test]
    fn every_mode_fits_one_stereo_mix_on_the_narrow_carrier() {
        for m in ALL {
            assert!(
                m.fits_narrow(&SINGLE_STEREO),
                "{} needs {} kb/s for one stereo mix",
                m.name,
                m.air_bits_per_second(&SINGLE_STEREO) / 1000
            );
            // The stream framing gives 24 payload bytes per 220-bit block.
            assert!(m.bits_per_block(&SINGLE_STEREO) - BLOCK_HEADER_BITS <= 24 * 8);
        }
    }

    #[test]
    fn latency_estimates() {
        let ms = |m: &LinkMode| m.latency_us() as f32 / 1000.0;
        // the model's FEC wait, 0.33 ms, counts against direct since it corrects (2026-09-30)
        assert!((ms(&DIRECT) - 1.06).abs() < 0.02, "{}", ms(&DIRECT));
        // the 8-tap tree: 0.5 ms less than standard's 16-tap one (2026-09-29)
        assert!(
            (ms(&LOW_LATENCY) - 1.11).abs() < 0.02,
            "{}",
            ms(&LOW_LATENCY)
        );
        // the mixed 16+8 tree: 26 samples of filter delay against 42 (2026-10-01)
        assert!((ms(&STANDARD) - 1.61).abs() < 0.02, "{}", ms(&STANDARD));
        assert_eq!(CLEAR.latency_us(), STANDARD.latency_us());
        assert!((ms(&RANGE) - 1.94).abs() < 0.02, "{}", ms(&RANGE));
    }

    #[test]
    fn three_stereo_mixes_need_a_smaller_codec() {
        // R14 insurance is now QUAD_MONO; three stereo mixes stay out of reach.
        let triple = [Width::Stereo; 3];
        for m in ALL {
            assert!(
                !m.fits(&triple),
                "{} unexpectedly fits three stereo mixes",
                m.name
            );
        }
    }

    #[test]
    fn listen_follows_what_the_rack_sends() {
        for l in [
            Listen::Stereo,
            Listen::Left,
            Listen::Right,
            Listen::Sum,
            Listen::Mono,
        ] {
            assert_eq!(l.resolve(Width::Mono), Listen::Mono);
        }
        assert_eq!(Listen::Left.resolve(Width::Stereo), Listen::Left);
        assert_eq!(Listen::Mono.resolve(Width::Stereo), Listen::Stereo);
        assert!(Listen::selectable(Width::Stereo));
        assert!(!Listen::selectable(Width::Mono));
    }

    #[test]
    fn names_resolve_and_codecs_are_shipping_presets() {
        for m in ALL {
            assert_eq!(by_name(m.name).unwrap().name, m.name);
            for w in [Width::Stereo, Width::Mono] {
                let n = m.codec_name(w);
                let shipping =
                    sb::ALL.iter().any(|(k, _)| *k == n) || fb::ALL.iter().any(|(k, _)| *k == n);
                assert!(shipping, "{} names a non-shipping codec {}", m.name, n);
                assert!(m.codec(w).bits_per_group() > 0);
            }
        }
        assert_eq!(DEFAULT.name, "standard");
        // the 2026 modes keep their old descriptor numbers as stable ids (stored settings)
        for (i, m) in ALL.iter().enumerate() {
            assert_eq!(id(m), i as PresetId);
            assert_eq!(by_id(i as PresetId).unwrap().name, m.name);
        }
        for (i, a) in REGISTRY.iter().enumerate() {
            for b in &REGISTRY[i + 1..] {
                assert_ne!(a.id, b.id, "{} and {} share an id", a.name, b.name);
            }
        }
        assert!(by_id(0xEE).is_none());
        for (i, a) in profiles::REGISTRY.iter().enumerate() {
            assert_eq!(profiles::by_id(a.id).map(|p| p.id), Some(a.id));
            assert!(a.id != 0xFFFF);
            assert_eq!(profiles::family(a.id), a.mode.family);
            assert!(!profiles::RETIRED_FAMILIES.contains(&a.mode.family), "{} uses a retired family", a.mode.name);
            assert_eq!(Some(profiles::variant(a.id)), layouts::id(a.layout));
            for b in &profiles::REGISTRY[i + 1..] {
                assert_ne!(a.id, b.id);
            }
            assert_eq!(profiles::find(a.mode, a.layout).map(|p| p.id), Some(a.id));
        }
        for m in ALL {
            for l in layouts::ALL {
                assert!(
                    profiles::find(m, l).is_some(),
                    "{} {:?} has no profile",
                    m.name,
                    l
                );
            }
        }
        // standard's family 0 (sb372rs_m168) is retired: an old pack mutes on the new standard
        // and a new pack on the old one, neither decodes the other's codec (MP10)
        // and families 5 and 4 (one codeword per mix) since one codeword per block: an old pack
        // mutes on the new blocks and a new pack on the old ones (`docs/link/one_codeword.md`)
        // and families 7 and 8 (the one codeword over the low band only) since every bit is under
        // it (`docs/link/detect_all.md`)
        // and families 14 and 15 since the 8-bit sync word's 39-byte block
        // (`docs/link/air_overhead.md`)
        assert_eq!(profiles::find(&STANDARD, &DUAL_STEREO).unwrap().id, 0x1300);
        assert_eq!(profiles::find(&CLEAR, &DUAL_STEREO).unwrap().id, 0x1400);
        for f in profiles::RETIRED_FAMILIES {
            for v in 0..4u16 {
                let id = (f as u16) << 8 | v;
                assert!(profiles::by_id(id).is_none(), "retired profile {id:#06x} is back");
            }
        }
        for (i, a) in REGISTRY.iter().enumerate() {
            for b in &REGISTRY[i + 1..] {
                assert_ne!(a.family, b.family, "{} and {} share a family", a.name, b.name);
            }
        }
        // families 10 and 9 until the 8-bit sync word's 39-byte block (2026-10-25)
        assert_eq!(profiles::find(&DIRECT, &DUAL_STEREO).unwrap().id, 0x1700);
        assert_eq!(profiles::find(&RANGE, &SINGLE_MONO).unwrap().id, 0x1603);
        for p in radio::REGISTRY {
            assert_eq!(radio::by_id(p.id), Some(p));
            assert_eq!(radio::by_name(p.name), Some(p));
        }
        for m in ALL {
            for l in layouts::ALL {
                assert!(m.fits_profile(l, &radio::SI4463_DUAL_1M), "{} {l:?}", m.name);
                assert!(m.fits_profile(l, &radio::FG23_4GFSK_2M));
            }
        }
        for (i, l) in layouts::ALL.iter().enumerate() {
            assert_eq!(layouts::id(l), Some(i as u8));
            assert_eq!(layouts::by_id(i as u8), Some(*l));
        }
    }

    /// EXPERIMENTAL (`air-2m-quad`): four stereo or eight mono `standard` mixes on the
    /// PROVISIONAL ~2 Mb/s carrier (`docs/link/air_2m_quad.md` §1).
    #[test]
    fn standard_fits_four_stereo_or_eight_mono_mixes_on_the_2m_carrier() {
        // the 2 Mb/s block of `pcm-link` (`osrf_stream::DUAL_2M_PROVISIONAL`): 79 payload
        // bytes, the in-band control bit the last of them
        const PAYLOAD_2M_BITS: u32 = 79 * 8;
        // per stereo mix: 31 bits a group x 4 + 5 resync + 14 BCH parity = 143; mixes 2 and 3
        // add their 2-bit side info (the descriptor holds only mixes 0 and 1's)
        assert_eq!(STANDARD.stereo.bits_per_group() * GROUPS_PER_BLOCK + STANDARD.stereo.resync_bits() + STANDARD.parity_bits_per_block(Width::Stereo), 143);
        // (the per-mix plan: since `FillAll` the one codeword takes more of the spare bits)
        assert_eq!(STANDARD.per_mix_bits_per_block(&QUAD_STEREO), 24 + 8 + 8 + 4 * 143 + 2 * 2);
        assert_eq!(STANDARD.per_mix_bits_per_block(&QUAD_STEREO), 616);
        assert_eq!(STANDARD.per_mix_bits_per_block(&QUAD_STEREO) * 3000, 1_848_000);
        // per mono mix: 16 x 4 + 7 parity = 71, no resync field, no side info
        assert_eq!(STANDARD.per_mix_bits_per_block(&OCT_MONO), 24 + 8 + 8 + 8 * 71);
        assert_eq!(STANDARD.per_mix_bits_per_block(&OCT_MONO) * 3000, 1_824_000);
        for l in layouts::WIDE {
            let plan = STANDARD.bits_per_block(l) - BLOCK_HEADER_BITS;
            // the plan and the control bit fit the 79-byte block, and not the 1 Mb/s one
            assert!(plan < PAYLOAD_2M_BITS, "{l:?}: {plan}");
            assert!(STANDARD.fits_profile(l, &radio::FG23_4GFSK_2M));
            assert!(!STANDARD.fits_profile(l, &radio::SI4463_DUAL_1M));
            assert!(!STANDARD.fits(l));
        }
        // spare bits beside the plan and the control bit: 39 and 47
        assert_eq!(PAYLOAD_2M_BITS - 1 - (STANDARD.per_mix_bits_per_block(&QUAD_STEREO) - BLOCK_HEADER_BITS), 39);
        assert_eq!(PAYLOAD_2M_BITS - 1 - (STANDARD.per_mix_bits_per_block(&OCT_MONO) - BLOCK_HEADER_BITS), 47);
        // a fifth stereo mix does not fit
        let five = [Width::Stereo; 5];
        assert!(STANDARD.bits_per_block(&five) - BLOCK_HEADER_BITS > PAYLOAD_2M_BITS - 1);
        // side info: only stereo mixes past the second have a field of their own
        assert_eq!(LinkMode::side_bits(1, Width::Stereo), 0);
        assert_eq!(LinkMode::side_bits(2, Width::Stereo), 2);
        assert_eq!(LinkMode::side_bits(3, Width::Mono), 0);
        for m in ALL {
            for l in layouts::ALL {
                for (i, &w) in l.iter().enumerate() {
                    assert_eq!(LinkMode::side_bits(i, w), 0, "{} {l:?}: the 1 Mb/s layouts are unchanged", m.name);
                }
            }
        }
        // ids from the layout table's numbering since `layouts-any` (4 and 5 on `air-2m-quad`,
        // never shipped); every menu mode has both, on the ~2 Mb/s block only
        assert_eq!(profiles::find(&STANDARD, &QUAD_STEREO).unwrap().id, 0x1335);
        assert_eq!(profiles::find(&STANDARD, &OCT_MONO).unwrap().id, 0x1356);
        assert_eq!(layouts::id(&QUAD_STEREO), Some(53));
        assert_eq!(layouts::id(&OCT_MONO), Some(86));
        for m in ALL {
            for l in layouts::WIDE {
                assert!(profiles::find(m, l).is_some(), "{} {l:?}", m.name);
                assert!(layouts::valid(m, l, &radio::FG23_4GFSK_2M) && !layouts::valid(m, l, &radio::SI4463_DUAL_1M), "{} {l:?}", m.name);
            }
        }
    }

    #[test]
    fn menu_index_is_by_id_not_address() {
        for (i, m) in ALL.iter().enumerate() {
            // a copy has another address: only the id can find it
            let copy: LinkMode = **m;
            assert_eq!(menu_index(&copy), Some(i as u8), "{}", m.name);
            assert_eq!(menu_index(m), Some(i as u8), "{}", m.name);
        }
        assert_eq!(menu_index(&CLEAR), Some(4));
        assert_eq!(menu_index(by_name("clear").unwrap()), Some(4));
        assert_eq!(menu_index(&PCM), None);
    }

    #[test]
    fn pcm_fits_the_2m_block_and_uses_every_spare_bit() {
        let l = &SINGLE_STEREO[..];
        // 16 samples x 2 channels x 16 bits, 103 bits of BCH and detection parity
        assert_eq!(PCM.stereo.bits_per_group() * GROUPS_PER_BLOCK, 512);
        assert_eq!(PCM.parity_bits_per_block(Width::Stereo), 2 * 48 + 7);
        assert_eq!(PCM.bits_per_block(l), BLOCK_HEADER_BITS + 8 + 8 + 512 + 103);
        // the provisional 660-bit block: 632 payload bits, the last the in-band control bit
        assert_eq!(PCM.bits_per_block(l) - BLOCK_HEADER_BITS, 632 - 1);
        assert!(PCM.fits_profile(l, &radio::FG23_4GFSK_2M));
        assert!(!PCM.fits_profile(l, &radio::SI4463_DUAL_1M));
        assert!(!PCM.fits(l), "PCM does not fit the 1 Mb/s carrier");
        assert_eq!(PCM.code(Width::Stereo, 179).map(|c| c.parity_bits()), None);
        assert_eq!(PCM.bch(Width::Stereo), Some((8, 6)));
        // no codec delay: the model's stages and the block's FEC wait only, as direct
        assert_eq!(PCM.stereo.delay_samples(), 0);
        assert_eq!(PCM.latency_us(), DIRECT.latency_us());
        assert_eq!(profiles::find(&PCM, l).unwrap().id, 0x0602);
        assert!(profiles::find(&PCM, &DUAL_STEREO).is_none());
        assert_eq!(by_name_any("pcm").map(|m| m.id), Some(5));
        assert!(by_name("pcm").is_none(), "not in the 1 Mb/s menu");
        assert_eq!(by_id(5).map(|m| m.name), Some("pcm"));
        assert_eq!(by_id(4).map(|m| m.name), Some("clear"));
        assert_eq!(profiles::by_id(0x1402).map(|p| p.mode.name), Some("clear"));
        assert!(!ALL.iter().any(|m| m.id == PCM.id));
    }

    #[test]
    fn one_codeword_codes() {
        // print the table the doc quotes (cargo test -- --nocapture one_codeword_codes)
        for m in lab::ALL {
            let base = lab::base(m).unwrap();
            for l in layouts::ALL {
                let (mm, t, d) = m.one_code(l).unwrap();
                std::println!(
                    "{:16} {:?}: data {} -> BCH(m {mm}, t {t}) + {d} detect = {} parity (per mix: {}), codeword {}, block {} bits ({} per mix), fits si4463 {}",
                    m.name,
                    l,
                    m.one_codeword_data_bits(l),
                    mm as u32 * t as u32 + d,
                    base.per_mix_parity_bits(l),
                    m.one_codeword_data_bits(l) + d + mm as u32 * t as u32,
                    m.bits_per_block(l),
                    base.per_mix_bits_per_block(l),
                    m.fits_profile(l, &radio::SI4463_DUAL_1M)
                );
                // the same codec bits and fields as the base mode; only the parity differs
                assert_eq!(
                    m.bits_per_block(l) - (mm as u32 * t as u32 + d),
                    base.per_mix_bits_per_block(l) - base.per_mix_parity_bits(l)
                );
                match m.one_codeword.unwrap() {
                    OneCodeword::Lean => assert!(mm as u32 * t as u32 <= base.per_mix_parity_bits(l)),
                    OneCodeword::Same => assert_eq!(mm as u32 * t as u32 + d, base.per_mix_parity_bits(l)),
                    OneCodeword::Plus(x) => assert!(mm as u32 * t as u32 <= base.per_mix_parity_bits(l) + x as u32),
                    // the plan and the control bit fill the 1 Mb/s block (one mix: as `Same`)
                    OneCodeword::Fill if l.len() < 2 => assert_eq!(mm as u32 * t as u32 + d, base.per_mix_parity_bits(l)),
                    OneCodeword::Budget(n, _) => assert_eq!(mm as u32 * t as u32 + d, n as u32),
                    OneCodeword::Fill | OneCodeword::FillAll => {
                        assert!(m.fits_profile(l, &radio::SI4463_DUAL_1M));
                        assert!(m.bits_per_block(l) - BLOCK_HEADER_BITS + mm as u32 > radio::SI4463_DUAL_1M.block_payload_bytes as u32 * 8 - 1);
                    }
                }
            }
        }
        // the expected numbers for standard's two stereo mixes
        assert_eq!(lab::STANDARD_1CW.one_code(&DUAL_STEREO), Some((8, 3, 0)));
        assert_eq!(lab::STANDARD_1CW_S.one_code(&DUAL_STEREO), Some((8, 3, 4)));
        assert_eq!(lab::STANDARD_1CW_T4.one_code(&DUAL_STEREO), Some((8, 4, 0)));
        assert!(lab::STANDARD_1CW.fits_profile(&DUAL_STEREO, &radio::SI4463_DUAL_1M));
        assert!(lab::STANDARD_1CW_S.fits_profile(&DUAL_STEREO, &radio::SI4463_DUAL_1M));
        // fits since the 39-byte block (2026-10-25); did not on the 38-byte one
        assert!(lab::STANDARD_1CW_T4.fits_profile(&DUAL_STEREO, &radio::SI4463_DUAL_1M));
        for (i, p) in profiles::LAB_REGISTRY.iter().enumerate() {
            assert!(profiles::LAB_REGISTRY[i + 1..].iter().all(|q| q.id != p.id), "{:#06x} twice", p.id);
            assert!(profiles::REGISTRY.iter().all(|q| q.id != p.id && q.mode.family != p.mode.family));
            assert_eq!(profiles::family(p.id), p.mode.family);
            assert_eq!(Some(profiles::variant(p.id)), layouts::id(p.layout));
            assert!(!ALL.iter().any(|m| m.id == p.mode.id));
        }
        // not seen without the feature
        assert_eq!(profiles::by_id(0x8100).is_some(), cfg!(feature = "lab"));
        // the EXPERIMENTAL ~2 Mb/s layouts (`air-2m-quad`): `standard`'s variants
        for m in [&lab::STANDARD_1CW, &lab::STANDARD_1CW_S, &lab::STANDARD_1CW_T4, &lab::STANDARD_1CW_P36] {
            for l in layouts::WIDE {
                let (mm, t, d) = m.one_code(l).unwrap();
                std::println!(
                    "{:16} {:?}: data {} -> BCH(m {mm}, t {t}) + {d} detect = {} parity (per mix: {}), block {} bits ({} per mix), fits fg23 {}",
                    m.name,
                    l,
                    m.one_codeword_data_bits(l),
                    mm as u32 * t as u32 + d,
                    STANDARD.per_mix_parity_bits(l),
                    m.bits_per_block(l),
                    STANDARD.bits_per_block(l),
                    m.fits_profile(l, &radio::FG23_4GFSK_2M)
                );
                assert!(m.fits_profile(l, &radio::FG23_4GFSK_2M));
                assert!(profiles::LAB_REGISTRY.iter().any(|p| p.mode.id == m.id && p.layout == l));
            }
        }
    }

    #[test]
    fn detect_all_codes() {
        // every bit of `standard`'s block under the one codeword, at `standard`'s block length
        // (cargo test -p osrf-link-mode --features lab -- --nocapture detect_all_codes)
        for m in lab::DETECT_ALL {
            for l in layouts::ALL {
                let (mm, t, d) = m.one_code(l).unwrap();
                std::println!(
                    "{:16} {:?}: data {} -> BCH(m {mm}, t {t}) + {d} detect, block {} bits (standard {}), fits si4463 {}",
                    m.name,
                    l,
                    m.one_codeword_data_bits(l),
                    m.bits_per_block(l),
                    STANDARD.bits_per_block(l),
                    m.fits_profile(l, &radio::SI4463_DUAL_1M)
                );
                assert!(m.fits_profile(l, &radio::SI4463_DUAL_1M));
                // the same codec bits and fields as `standard`; every one of them in the codeword
                assert_eq!(m.one_codeword_data_bits(l) + mm as u32 * t as u32 + d + BLOCK_HEADER_BITS, m.bits_per_block(l));
                assert_eq!(m.bits_per_block(l) - (mm as u32 * t as u32 + d), STANDARD.per_mix_bits_per_block(l) - STANDARD.per_mix_parity_bits(l));
            }
        }
        assert_eq!(lab::STANDARD_ALL.one_code(&DUAL_STEREO), Some((9, 3, 1)));
        assert_eq!(lab::STANDARD_ALL.bits_per_block(&DUAL_STEREO), STANDARD.per_mix_bits_per_block(&DUAL_STEREO));
        // the shipping form was `_s` (`OneCodeword::FillAll`, family 14) from 2026-10-24; since the
        // 8-bit sync word's 39-byte block (family 19) the fill is 8 bits more: (9, 4) + 1
        assert_eq!(lab::STANDARD_ALL_S.one_code(&DUAL_STEREO), Some((9, 3, 2)));
        assert_eq!(STANDARD.one_code(&DUAL_STEREO), Some((9, 4, 1)));
        assert_eq!(lab::STANDARD_ALL_T2.one_code(&DUAL_STEREO), Some((9, 2, 11)));
        assert_eq!(by_name_any("standard_all").is_some(), cfg!(feature = "lab"));
    }

    /// Jacob's rule (2026-10-24): a mode's mono codec carries twice the channels of its stereo
    /// one in the same radio bandwidth, so `[M; 2k]` fits wherever `[S; k]` does, on every radio
    /// profile and on the `narrow` carrier.
    #[test]
    fn two_mono_mixes_fit_wherever_one_stereo_does() {
        let s = [Width::Stereo; 4];
        let m = [Width::Mono; 8];
        for mode in [&STANDARD, &CLEAR, &HIGH_QUALITY, &MAX_QUALITY] {
            for k in 1..=4 {
                let (sk, m2k) = (&s[..k], &m[..2 * k]);
                for r in radio::REGISTRY {
                    if mode.fits_profile(sk, r) {
                        assert!(mode.fits_profile(m2k, r), "{} {:?} on {}", mode.name, m2k, r.name);
                    }
                }
                if mode.fits_narrow(sk) {
                    assert!(mode.fits_narrow(m2k), "{} {:?} on narrow", mode.name, m2k);
                }
            }
        }
    }

    #[test]
    fn protected_ranges_are_the_lowest_band_codes() {
        let c = STANDARD.stereo;
        assert_eq!(c.protected_ranges(), [(0, 8), (17, 6)]);
        assert_eq!(c.low_band_bits_per_group(), 14);
        // clear: channel B's band 0 is 7 bits (sb372hf_c)
        assert_eq!(CLEAR.stereo.protected_ranges(), [(0, 8), (17, 7)]);
        assert_eq!(CLEAR.stereo.low_band_bits_per_group(), 15);
        let m = STANDARD.mono;
        assert_eq!(m.protected_ranges(), [(0, 7), (16, 0)]);
        // full band: the top two bits of the group's 8 codes (4 of the mono group's), first
        let d = DIRECT.stereo;
        assert_eq!(d.protected_ranges(), [(0, 16), (0, 0)]);
        assert_eq!(DIRECT.mono.protected_ranges(), [(0, 8), (0, 0)]);
    }

    /// `high_quality` (family 11, `docs/codec/hq_modes.md`): its rows, codes and profiles.
    /// `-- --nocapture high_quality` prints the table the doc quotes.
    #[test]
    fn high_quality_rows_and_codes() {
        use Width::{Mono as M, Stereo as S};
        let hq = &HIGH_QUALITY;
        let (r1, r2) = (&radio::SI4463_DUAL_1M, &radio::FG23_4GFSK_2M);
        // band 0 at 10 bits: the 10-bit fixed-point build (`osrf_codec::hq::fx`) runs it, never
        // over its limit; groups within the transport's 64-bit packing
        for w in [S, M] {
            let Codec::Subband(c) = hq.codec(w) else { panic!() };
            assert!(c.alloc_a.iter().chain(c.alloc_b.iter()).all(|&b| b <= 10), "{w:?}");
            assert_eq!(c.alloc_a[0], 10);
            assert!(c.bits_per_group() <= 64);
            assert!(sb::HQ.iter().any(|(n, _)| *n == hq.codec_name(w)));
        }
        // three stereo mixes fill the ~2 Mb/s block's 631 bits; since every bit is under the one
        // codeword (family 16, `docs/link/detect_all.md`) a BCH(m 10, t 7) over 561 data bits,
        // where family 11 had `range`'s (9, 7) + 7 over 441 and 120 bits bare
        let sss = [S, S, S];
        assert_eq!(hq.bits_per_block(&sss) - BLOCK_HEADER_BITS, 631);
        assert_eq!(hq.one_code(&sss), Some((10, 7, 0)));
        // one stereo mix is too long for `narrow`, so it fills the 1 Mb/s slot (`FillAll`):
        // (9, 7) + 8 over 197 bits, where family 11 had (8, 2) over 157 and 40 bare
        assert_eq!(hq.one_code(&[S]), Some((9, 7, 8)));
        // the rows whose per-mix plan fits `narrow` (one stereo mix, two mono, one mono) fill its
        // 192-bit block (`FillAll`): t 2 or more and detection bits where the per-mix codes had
        // t 1 or 2
        assert_eq!(hq.one_code(&[M]), Some((8, 7, 8)));
        assert_eq!(STANDARD.one_code(&[S]), Some((8, 5, 7)));
        assert_eq!(STANDARD.one_code(&[M]), Some((8, 7, 8)));
        assert_eq!(CLEAR.one_code(&[M]), Some((8, 7, 8)));
        assert_eq!(STANDARD.one_code(&[M, M]), Some((8, 6, 0)));
        // (8, 5) + 3 until family 17; the 360 kb/s mono's 8 bits more parity give t 6
        assert_eq!(MAX_QUALITY.one_code(&[M]), Some((8, 6, 3)));
        for m in [&STANDARD, &CLEAR] {
            for l in [&[S][..], &[M], &[M, M]] {
                assert!(m.bits_per_block(l) - BLOCK_HEADER_BITS <= NARROW_PLAN_BITS, "{} {}", m.name, name(l));
                assert!(m.fits_narrow(l), "{} {}", m.name, name(l));
            }
        }
        assert!(hq.fits_profile(&sss, r2) && !hq.fits_profile(&sss, r1));
        assert_eq!(profiles::find(hq, &sss).unwrap().id, 0x1013);
        // a fourth stereo mix does not fit; nor a seventh slot unit
        assert!(!layouts::fits_some_radio(hq, &[S, S, S, S]));
        assert!(!layouts::fits_some_radio(hq, &[S, S, S, M]));
        // the 1 Mb/s rows: one stereo, one or two mono
        let at1: std::vec::Vec<_> = layouts::offered(hq, r1).map(|(i, _)| i).collect();
        assert_eq!(at1, std::vec![2, 3, 4]);
        // the ~2 Mb/s rows: every row of at most 6 slot units
        let mut n2 = 0;
        for (i, l) in layouts::REGISTRY.iter() {
            let ok = layouts::valid(hq, l, r2);
            assert_eq!(ok, layouts::units(l) <= 6, "{} ({i})", name(l));
            n2 += ok as usize;
            // a row the mode fits is a row some menu mode fits too (the table is the menu's)
            if layouts::fits_some_radio(hq, l) {
                assert!(ALL.iter().any(|m| layouts::fits_some_radio(m, l)));
            }
        }
        assert_eq!(n2, 32);
        // profiles: family 16 (11 until 2026-10-24), one per row it fits, never a menu mode's or a
        // retired family
        assert!(!profiles::RETIRED_FAMILIES.contains(&hq.family));
        assert!(REGISTRY.iter().filter(|m| m.family == hq.family).count() == 1);
        assert!(REGISTRY.iter().filter(|m| m.id == hq.id).count() == 1);
        let fam: std::vec::Vec<_> = profiles::REGISTRY.iter().filter(|p| p.mode.id == hq.id).collect();
        assert_eq!(fam.len(), 32);
        for p in &fam {
            assert_eq!(profiles::family(p.id), 16);
            assert_eq!(profiles::by_id(p.id).map(|q| q.mode.name), Some("high_quality"));
        }
        assert_eq!(profiles::COUNT, 4 * 87 + 113 + 1 + 32 + 11);
        assert_eq!(by_name_any("high_quality").map(|m| m.id), Some(6));
        assert_eq!(by_name("high_quality").is_some(), cfg!(feature = "hq-menu"));
        assert_eq!(menu_index(hq), if cfg!(feature = "hq-menu") { Some(5) } else { None });
        // the codes: one codeword per block, within FILL_T_MAX
        for p in &fam {
            let (_, t, d) = hq.one_code(p.layout).unwrap();
            assert!(t as u32 <= FILL_T_MAX && d <= 8);
        }
        // the protected bits: both channels' bands 0 and 1
        let Codec::Subband(c) = hq.stereo else { panic!() };
        let a = c.alloc_a.iter().map(|&b| b as u32).sum::<u32>();
        assert_eq!(hq.stereo.low_bands2_ranges(), [(0, (c.alloc_a[0] + c.alloc_a[1]) as u32), (a, (c.alloc_b[0] + c.alloc_b[1]) as u32)]);
        assert_eq!(hq.mono.low_bands2_ranges()[1].1, 0);
        // the latency of `standard` (same tree, same FEC wait)
        assert_eq!(hq.latency_us(), STANDARD.latency_us());
        for (i, l) in layouts::REGISTRY.iter().filter(|(_, l)| profiles::find(hq, l).is_some()) {
            let (m, t, d) = hq.one_code(l).unwrap();
            let rate = if hq.fits_profile(l, r1) { "1+2" } else { "2" };
            std::println!(
                "| {i:3} | {:8} | {:#06x} | {} {rate} ({m},{t})+{d} | data {} |",
                name(l),
                profiles::find(hq, l).unwrap().id,
                hq.bits_per_block(l) - BLOCK_HEADER_BITS,
                hq.one_codeword_data_bits(l)
            );
        }
    }

    #[test]
    fn max_quality_rows_and_codes() {
        use Width::{Mono as M, Stereo as S};
        let mode = &MAX_QUALITY;
        let (r1, r2) = (&radio::SI4463_DUAL_1M, &radio::FG23_4GFSK_2M);
        // family 12 retired for 17 (every bit under the codeword, `docs/link/detect_all.md`), 17
        // for 18 (the 360 kb/s mono, §5), 18 for 21 (the 8-bit sync word's 39-byte block)
        assert_eq!((mode.id, mode.family), (7, 21));
        assert_eq!(by_name_any("max_quality").unwrap().id, 7);
        assert_eq!(mode.codec(S).bits_per_group(), 64);
        assert_eq!(mode.codec(M).bits_per_group(), 30);
        assert_eq!(mode.mono_name, "sb360maxm");
        // family 12: 301 bits, (8, 3) over 169 data bits and 108 bare; every bit under the
        // codeword leaves room for t 2 only on one stereo mix (the trade in detect_all.md §5)
        assert_eq!(mode.per_mix_bits_per_block(&[S]) - BLOCK_HEADER_BITS, 301);
        // the 39-byte block (family 21): 311 plan bits; (9, 2) + 8 on the 38-byte one
        assert_eq!(mode.bits_per_block(&[S]) - BLOCK_HEADER_BITS, 311);
        assert_eq!(mode.one_code(&[S]), Some((9, 3, 7)));
        assert_eq!(mode.bits_per_block(&[M, M]) - BLOCK_HEADER_BITS, 311);
        // family 17 (the 384 kb/s mono) had (9, 2) + 3 over 282 data bits; two bits a group off
        // the mono gave (9, 4) + 1 over 266 (family 18), and the 39-byte block (9, 5)
        assert_eq!(mode.one_code(&[M, M]), Some((9, 5, 0)));
        assert_eq!(mode.one_codeword_data_bits(&[M, M]), 266);
        assert_eq!(layouts::offered(mode, r1).count(), 3);
        assert_eq!(layouts::offered(mode, r2).count(), 11);
        for (_, layout) in layouts::REGISTRY.iter() {
            assert_eq!(mode.fits_profile(layout, r1), layouts::units(layout) <= 2, "{layout:?}");
            assert_eq!(mode.fits_profile(layout, r2), layouts::units(layout) <= 4, "{layout:?}");
            if let Some(p) = profiles::find(mode, layout) {
                assert_eq!(profiles::by_id(p.id).unwrap().mode.id, 7);
                assert_eq!(profiles::family(p.id), 21);
                assert!(mode.one_code(layout).is_some());
            }
        }
        assert!(!profiles::RETIRED_FAMILIES.contains(&21) && [12, 17, 18].iter().all(|f| profiles::RETIRED_FAMILIES.contains(f)));
        assert_eq!(mode.latency_us(), STANDARD.latency_us());
        assert_eq!(menu_index(mode), if cfg!(feature = "hq-menu") { Some(6) } else { None });
    }

    fn name(l: &[Width]) -> std::string::String {
        l.iter().map(|w| if *w == Width::Stereo { 'S' } else { 'M' }).collect()
    }

    /// The layout table (`docs/link/layouts_any.md`): the numbering, the rows, what each mode
    /// offers at 1 and ~2 Mb/s, and the profiles.  `-- --nocapture layout_table` prints the
    /// table the doc quotes.
    #[test]
    fn layout_table() {
        use std::vec::Vec;
        // every sequence of 1..=8 mixes
        let mut all: Vec<Vec<Width>> = Vec::new();
        for n in 1..=8usize {
            for mask in 0..(1u32 << n) {
                all.push((0..n).map(|p| if mask & (1 << (n - 1 - p)) != 0 { Width::Mono } else { Width::Stereo }).collect());
            }
        }
        // the numbering: a bijection from the sequences of at most 10 units onto 0..220, the
        // 2026 layouts keeping 0-3, the rest in (units, count, stereo-first) order
        let mut ids: Vec<(u8, Vec<Width>)> = all.iter().filter_map(|l| layouts::number(l).map(|i| (i, l.clone()))).collect();
        ids.sort_by_key(|(i, _)| *i);
        assert_eq!(ids.len(), 220);
        assert!(ids.iter().enumerate().all(|(k, (i, _))| *i as usize == k), "ids 0..220, each once");
        for l in &all {
            assert_eq!(layouts::number(l).is_some(), layouts::units(l) <= layouts::MAX_UNITS, "{}", name(l));
        }
        for (i, l) in layouts::ALL.iter().enumerate() {
            assert_eq!(layouts::number(l), Some(i as u8));
        }
        let order: Vec<_> = ids[4..].iter().map(|(_, l)| (layouts::units(l), l.len(), name(l).replace('S', "0").replace('M', "1"))).collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "units, then count, then stereo first");
        use Width::{Mono as M, Stereo as S};
        let first: [(&[Width], u8); 7] = [(&[M, M], 4), (&[S, M], 5), (&[M, S], 6), (&[M, M, M], 7), (&[S, M, M], 8), (&[M, S, M], 9), (&[M, M, S], 10)];
        for (l, i) in first {
            assert_eq!(layouts::number(l), Some(i), "{}", name(l));
        }
        // the rows: numbered sequences some menu mode fits on some radio profile; in id order
        assert_eq!(layouts::ROWS, 113);
        assert!(layouts::REGISTRY.windows(2).all(|w| w[0].0 < w[1].0));
        for (i, l) in layouts::REGISTRY.iter() {
            assert_eq!(layouts::id(l), Some(*i));
            assert_eq!(layouts::by_id(*i), Some(*l));
            assert_eq!(layouts::number(l), Some(*i));
        }
        for (i, l) in &ids {
            let fits = ALL.iter().any(|m| layouts::fits_some_radio(m, l));
            assert_eq!(layouts::id(l).is_some(), fits, "{} ({i})", name(l));
        }
        assert_eq!(layouts::REGISTRY.iter().map(|(_, l)| l.len()).max(), Some(layouts::MAX_MIXES));
        // Every normal mode offers four units at 1 Mb/s and eight at 2 Mb/s.
        // Range's old nine-unit rows remain registered for decoding, not offered.
        let r1 = &radio::SI4463_DUAL_1M;
        let r2 = &radio::FG23_4GFSK_2M;
        for m in ALL {
            let at1: Vec<_> = layouts::offered(m, r1).map(|(i, _)| i).collect();
            let want1: Vec<u8> = (0..=10).collect();
            assert_eq!(at1, want1, "{}", m.name);
            let at2 = layouts::offered(m, r2).count();
            assert_eq!(at2, 87, "{}", m.name);
            for (_, l) in layouts::offered(m, r2) {
                assert!(layouts::units(l) <= 8);
            }
            // every 1 Mb/s row also runs on the ~2 Mb/s radio
            assert!(layouts::offered(m, r1).all(|(_, l)| layouts::valid(m, l, r2)));
        }
        // Low latency v2's four mono now fit with in-band control.
        assert!(LOW_LATENCY.fits(&QUAD_MONO) && LOW_LATENCY.fits_profile(&QUAD_MONO, r1));
        // 615 bits for the mixes at ~2 Mb/s (79 bytes less the control bit, the descriptor and
        // the tag), not 623 (80 bytes): `direct`'s four stereo and a mono (621) does not fit
        assert_eq!(r2.block_payload_bytes as u32 * 8 - 1 - BLOCK_DESC_BITS - BLOCK_TAG_BITS, 615);
        assert!(!DIRECT.fits_profile(&[S, S, S, S, M], r2));
        assert!(RANGE.fits_profile(&[S, S, S, S, M], r2));
        // profiles: each menu mode on each row it fits on some radio, PCM, and `high_quality` on
        // its 32 rows (`high_quality_rows_and_codes`)
        assert_eq!(profiles::COUNT, 4 * 87 + 113 + 1 + 32 + 11);
        let mut seen = std::collections::BTreeSet::new();
        for p in profiles::REGISTRY.iter() {
            assert!(seen.insert(p.id), "{:#06x} twice", p.id);
            assert_eq!(Some(profiles::variant(p.id)), layouts::id(p.layout));
            assert_eq!(profiles::family(p.id), p.mode.family);
            assert!(layouts::fits_some_radio(p.mode, p.layout), "{:#06x}", p.id);
            assert_eq!(profiles::by_id(p.id).map(|q| q.id), Some(p.id));
        }
        // the 2026 profiles keep their ids and layouts
        // (families 7 and 8 retired for 14 and 15 on 2026-10-24, `docs/link/detect_all.md`; 14,
        // 15, 10 and 9 for 19, 20, 23 and 22 on 2026-10-25, the 8-bit sync word)
        for (f, m) in [(19u16, &STANDARD), (13, &LOW_LATENCY), (23, &DIRECT), (22, &RANGE), (20, &CLEAR)] {
            for (v, l) in layouts::ALL.iter().enumerate() {
                let p = profiles::by_id(f << 8 | v as u16).unwrap();
                assert_eq!((p.mode.id, p.layout), (m.id, *l));
            }
        }
        // the codes: one codeword per block in every BCH mode, `Fill` within FILL_T_MAX, the 2026
        // rows' codes as before
        for m in ALL.iter().filter(|m| m.fec != Fec::DetectOnly) {
            for (_, l) in layouts::REGISTRY.iter().filter(|(_, l)| profiles::find(m, l).is_some()) {
                let (_, t, d) = m.one_code(l).unwrap_or_else(|| panic!("{} {}", m.name, name(l)));
                if matches!(m.one_codeword, Some(OneCodeword::Fill | OneCodeword::FillAll)) {
                    assert!(t as u32 <= FILL_T_MAX && d <= 8);
                }
                // `FillAll`: every codec bit in the codeword, and no layout leaves the radio
                // profiles it fitted with the low band(s) alone
                if matches!(m.one_codeword, Some(OneCodeword::FillAll)) {
                    let (mm, t, d) = m.one_code(l).unwrap();
                    assert_eq!(m.one_codeword_data_bits(l) + mm as u32 * t as u32 + d + BLOCK_HEADER_BITS, m.bits_per_block(l));
                    for r in radio::REGISTRY {
                        assert_eq!(m.fits_profile(l, r), LinkMode { one_codeword: Some(OneCodeword::Same), ..**m }.fits_profile(l, r), "{} {}", m.name, name(l));
                    }
                }
            }
        }
        // the same for the modes off the 1 Mb/s menu: every row of `high_quality` and
        // `max_quality` (their ~2 Mb/s `[S, S, S]` and `[S, S]` included) fits exactly the radio
        // profiles it fitted with the low bands alone under the codeword
        for m in WIDE_MODES {
            assert_eq!(m.one_codeword, Some(OneCodeword::FillAll));
            for (_, l) in layouts::REGISTRY.iter() {
                for r in radio::REGISTRY {
                    assert_eq!(m.fits_profile(l, r), LinkMode { one_codeword: Some(OneCodeword::Fill), ..*m }.fits_profile(l, r), "{} {}", m.name, name(l));
                }
            }
        }
        // (family 7: (8, 3, 4) on both, over the low band only; families 14 / 9 / 10 on the
        // 38-byte block: (9, 3, 2) / (9, 3, 4), (9, 7, 8) / (9, 7, 0), (9, 3, 4) / (9, 3, 4))
        assert_eq!(STANDARD.one_code(&DUAL_STEREO), Some((9, 4, 1)));
        assert_eq!(STANDARD.one_code(&QUAD_MONO), Some((9, 4, 3)));
        assert_eq!(RANGE.one_code(&DUAL_STEREO), Some((9, 7, 8)));
        assert_eq!(RANGE.one_code(&QUAD_MONO), Some((9, 7, 8)));
        assert_eq!(DIRECT.one_code(&DUAL_STEREO), Some((9, 4, 3)));
        assert_eq!(DIRECT.one_code(&QUAD_MONO), Some((9, 4, 3)));
        // print the table
        for (i, l) in layouts::REGISTRY.iter() {
            let mut line = std::format!("| {i:3} | {:8} |", name(l));
            for m in ALL {
                let cell = if profiles::find(m, l).is_none() {
                    std::string::String::from("-")
                } else {
                    let rate = match (m.fits_profile(l, r1), m.fits_profile(l, r2)) {
                        (true, _) => "1+2",
                        (false, true) => "2",
                        _ => unreachable!(),
                    };
                    let code = m.one_code(l).map(|(a, b, c)| std::format!(" ({a},{b})+{c}")).unwrap_or_default();
                    std::format!("{} {rate}{code}", m.bits_per_block(l) - BLOCK_HEADER_BITS)
                };
                line += &std::format!(" {cell} |");
            }
            std::println!("{line}");
        }
    }
}
