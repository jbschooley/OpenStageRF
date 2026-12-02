// SPDX-License-Identifier: AGPL-3.0-or-later
//! Four-band sub-band ADPCM with fixed per-band bit allocation and optional
//! mid/side stereo.  This is the candidate production codec from
//! `ROADMAP.md` "Codec engineering", minus adaptive allocation and noise
//! shaping, which are deliberately left out so the codec is frameless.
//!
//! Per group (4 samples per channel) each channel's QMF tree yields one
//! sample per band; each band has its own [`BandCoder`] with a fixed bit
//! depth.  The group's bits are the concatenation of channel A's four
//! codes then channel B's, MSB-first.  Channel A/B are L/R, or M/S when
//! `mid_side` is set (M = (L+R)/2, S = (L−R)/2; the side channel usually
//! deserves fewer bits).
//!
//! With `adaptive_stereo` the A/B domain follows the music: M/S for normal
//! mixes, L/R or R/L (channel A, the better-provisioned one, on the louder
//! side) for hard-panned material, where fixed M/S leaks the codec's noise
//! into the silent ear.  The decision is **backward adaptive**: both ends
//! derive it from the reconstructed band samples, so it costs no bits and
//! no delay.  At a switch every piece of linear state (filter banks,
//! histories, emphasis) is transformed exactly into the new domain.  After
//! loss the decoder's decision can diverge; [`Encoder::side_info`] carries
//! the current domain for the transport to put in its frame header.

use crate::adpcm::{BandCoder, Leaks, Trellis};
use crate::qmf::{tree4_delay, Taps, Tree4Analysis, Tree4Synthesis};
use crate::{clamp24, push_bits, BitReader, Decoder, Encoder, Group, GroupBits, FULL_SCALE, GROUP};

/// Bits per band, ordered by frequency (0–6, 6–12, 12–18, 18–24 kHz).
pub type Alloc = [u8; 4];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    pub taps: Taps,
    /// One channel only: channel A carries `left`, `alloc_b` is unused and
    /// `mid_side` / `adaptive_stereo` are ignored.
    pub mono: bool,
    pub mid_side: bool,
    /// Switch A/B between M/S, L/R and R/L from the decoded signal (see module docs).
    pub adaptive_stereo: bool,
    pub alloc_a: Alloc,
    pub alloc_b: Alloc,
    /// Per-band predictor order (2 poles + order−2 zeros), by band.
    pub pred_orders: [u8; 4],
    /// Scale on the step-adaptation log-multipliers (1.0 = classic Jayant).
    pub adapt: f32,
    /// Quantiser loading thresholds, fractions of the level count (classic: 0.5 / 0.5).
    pub shrink: f32,
    pub grow: f32,
    /// log2 of the smallest quantiser step (noise floor vs. slope-overload trade).
    pub floor: f32,
    /// Residual companding strength (0 = uniform quantiser).
    pub mu: f32,
    /// Extra step growth per consecutive top code (transient attack).
    pub attack: f32,
    /// Subtractive dither from the code history.
    pub dither: bool,
    /// Noise-feedback shaping strength γ (encoder only, 0 = off).
    pub nfc: f32,
    /// Pre-emphasis coefficient α (0 = off): y = x − α·x[n−1] before coding, inverse after.
    pub preemph: f32,
    /// State forgetting rates (recovery after loss vs. steady-state gain).
    pub leaks: Leaks,
    /// Lab (2026-10-02): a band's own pole leak, 0 = `leaks.pole`.  A slower leak lets a
    /// steady tone's predictor settle (an 8 kHz sine 7.8 dB less noise at 0.999 in every
    /// band) at the price of slower recovery after a loss; slow only in the upper bands, the
    /// low band (most of the energy) still recovers fast.  The fixed-point codec takes it as
    /// 1 - 2^-s, s rounded.
    pub pole_leaks: [f32; 4],
    /// Lab (2026-10-02): a band's limit on the second pole coefficient |a2|, 0 = the usual 0.75
    /// (the first follows the stability triangle |a1| <= 1 - a2 - 1/16).  Closer to 1 lets the
    /// pole pair sit near the unit circle at low frequencies (a sub-bass tone).
    pub pole_a2_max: [f32; 4],
    /// Lab (2026-10-02): a fixed first-order emphasis on band 0 alone, β (0 = off): the encoder
    /// codes x0[n] − β·x0[n−1], the decoder adds β·y0[n−1] back, so band 0's noise is shaped
    /// down toward 6 kHz and up under a bass note; bands 1-3 are untouched.
    pub band0_emph: f32,
    /// Bits of the per-block step-size resync field (0 = none, 5 = half-step log2 over
    /// 16 log2 units above the floor); see [`crate::Encoder::resync_bits`].
    pub resync_bits: u8,
    /// Lab (2026-09-30): delayed-decision encoding, `trellis_k` paths (0 = greedy) committing
    /// `trellis_d` band samples late (see [`crate::adpcm::Trellis`]); adds `4 × trellis_d`
    /// samples of delay.  Encoder only; not with `adaptive_stereo` (a domain switch re-points
    /// the committed coders, which the paths running ahead cannot follow).
    pub trellis_k: u8,
    pub trellis_d: u8,
    /// Lab (2026-10-15, fixed point only, [`crate::fx::SubbandAdpcmNsFx`]): in-band noise
    /// feedback strength γ by band (0 = off).  Encoder only: each band's coding error is
    /// shaped by 1/A(z/γ), A an LPC of the band's own recent input, so the noise follows
    /// the signal's spectrum inside the band.  No look-ahead, no added delay, no bits; the
    /// decoder is the shipping one.  Ships as
    /// [`presets::SB372HF_A_NSC`] / [`presets::SB372HF_C_NSC`] (2026-10-17), the rest is lab.
    pub ns_gamma: [f32; 4],
    /// LPC order of that shaping (≤ [`crate::fx::NSB_MAX_ORDER`]).
    pub ns_order: u8,
    /// Lab (2026-10-15): a fixed first-order tilt in the same feedback, β by band (0 = none):
    /// the error is further shaped by 1/(1 − β z^−1), away from the band's sub-band Nyquist
    /// (6 kHz for bands 0 and 1: the edge the 8-tap second split leaks across).
    pub ns_tilt: [f32; 4],
    /// Lab (2026-10-15, `codec-ns-cheap`): band samples between the shaping LPC's refits
    /// (0 = 16, every 4 blocks).
    pub ns_hop: u8,
    /// Lab: the shaping's autocorrelation decimation: 0 = a running sum decayed every band
    /// sample (the first build); d ≥ 1 = the lag products of every d-th band sample, decayed
    /// every 16 (fewer multiplies, the same window in steps).
    pub ns_dec: u8,
    /// Lab: shape channel A's bands only (B coded plain).
    pub ns_a_only: bool,
    /// Lab: the shaping's per-sample feedback in integer arithmetic (Q28 taps) instead of f32.
    pub ns_int: bool,
    /// Lab (2026-10-15, float codec only): a backward-adaptive LPC predictor of this order
    /// by band in place of the two poles (0 = the poles); see `BandCoder::with_blpc`.  Both
    /// ends: a different stream from the same codes.
    pub blpc: [u8; 4],
    /// Lab: that LPC's forgetting factor 1 − 2^−shift (0 = 7) and bandwidth expansion (0 = 1).
    pub blpc_shift: u8,
    pub blpc_bw: f32,
}

impl Config {
    /// Bands a resync field cycles over: every coded band, four per channel (a 0-bit band,
    /// which codes nothing and whose step never moves, is skipped).
    pub const fn resync_bands(&self) -> u32 {
        let mut n = 0;
        let mut k = 0;
        while k < 8 {
            if self.band_bits(k) != 0 {
                n += 1;
            }
            k += 1;
        }
        if n == 0 {
            1
        } else {
            n
        }
    }
    /// Bits of band `k` (0..8: channel A's four bands, then channel B's; channel B is 0 in a
    /// mono preset).
    pub const fn band_bits(&self, k: usize) -> u8 {
        if k < 4 {
            self.alloc_a[k]
        } else if self.mono {
            0
        } else {
            self.alloc_b[k - 4]
        }
    }
    /// The band (0..8, as [`Self::band_bits`]) whose step the block of `period` carries in its
    /// resync field: the coded bands in turn.  With every band coded (every preset before
    /// 2026-10-15) this is `crate::resync_band(period, 4 or 8)`.
    pub const fn resync_band(&self, period: u32) -> usize {
        let mut i = crate::resync_band(period, self.resync_bands());
        let mut k = 0;
        while k < 7 {
            if self.band_bits(k) != 0 {
                if i == 0 {
                    return k;
                }
                i -= 1;
            }
            k += 1;
        }
        k
    }
    pub const fn bits_per_group(&self) -> u32 {
        let a = (self.alloc_a[0] + self.alloc_a[1] + self.alloc_a[2] + self.alloc_a[3]) as u32;
        if self.mono {
            return a;
        }
        a + (self.alloc_b[0] + self.alloc_b[1] + self.alloc_b[2] + self.alloc_b[3]) as u32
    }
    pub const fn channels(&self) -> u8 {
        if self.mono {
            1
        } else {
            2
        }
    }
    /// Whether the encoder shapes its noise ([`crate::fx::SubbandAdpcmNsFx`]): a band with a
    /// feedback strength or a tilt.  Encoder only: the stream is [`Self::unshaped`]'s.
    pub const fn shaped(&self) -> bool {
        let mut k = 0;
        while k < 4 {
            if self.ns_gamma[k] > 0.0 || self.ns_tilt[k] != 0.0 {
                return true;
            }
            k += 1;
        }
        false
    }
    /// This preset without its encoder's noise shaping: the preset whose stream (and decoder)
    /// it is.  Every `ns_*` field back to its default; nothing else changes.
    pub const fn unshaped(&self) -> Config {
        Config {
            ns_gamma: [0.0; 4],
            ns_order: 0,
            ns_tilt: [0.0; 4],
            ns_hop: 0,
            ns_dec: 0,
            ns_a_only: false,
            ns_int: false,
            ..*self
        }
    }
}

/// Named presets.  Rates are stereo kb/s at 48 kHz.
///
/// **Shipping presets** (`ALL`), frozen 2026-09-10 after three tracks of blind
/// listening plus a hard-panned test: `sb384as` (default), `sb324as`
/// (extra-FEC / 3-mix mode); the zero-delay `fb384` lives in
/// [`crate::fullband`].  Everything else is a **lab preset** (`LAB`) kept
/// for `codec-lab` comparisons and tuning.
///
/// Tuning: 16-tap QMF (0.875 ms round trip), 2 poles + 24 zeros in the two
/// low bands and + 12 zeros in the two high bands, µ = 8 companding, step
/// floor −14 (−84 dBFS), Jayant offsets scaled 0.7, pre-emphasis 0.6, leaks
/// set for loss recovery, adaptive stereo (M/S, L/R or R/L from the music).
/// Allocations follow the aptX / aptX HD split.
pub mod presets {
    use super::{Alloc, Config};
    use crate::adpcm::Leaks;
    use crate::qmf::Taps;

    const fn cfg(taps: Taps, mid_side: bool, a: Alloc, b: Alloc, nfc: f32) -> Config {
        Config {
            taps,
            mono: false,
            mid_side,
            adaptive_stereo: false,
            alloc_a: a,
            alloc_b: b,
            pred_orders: [26, 26, 14, 14],
            adapt: 0.7,
            shrink: 0.5,
            grow: 0.5,
            floor: -14.0,
            mu: 8.0,
            attack: 0.0,
            dither: false,
            nfc,
            preemph: 0.6,
            leaks: Leaks::DEFAULT,
            pole_leaks: [0.0; 4],
            pole_a2_max: [0.0; 4],
            band0_emph: 0.0,
            resync_bits: 0,
            trellis_k: 0,
            trellis_d: 0,
            ns_gamma: [0.0; 4],
            ns_order: 0,
            ns_tilt: [0.0; 4],
            ns_hop: 0,
            ns_dec: 0,
            ns_a_only: false,
            ns_int: false,
            blpc: [0; 4],
            blpc_shift: 0,
            blpc_bw: 0.0,
        }
    }
    /// **Default.** 384 kb/s adaptive stereo (M/S normally), A [8,4,2,3] B [6,4,2,3], 16-tap QMF (0.875 ms).
    pub const SB384AS: Config = Config {
        adaptive_stereo: true,
        ..SB384MS
    };
    /// `sb384as` with a step-size resync: channel B's top band (18-24 kHz) gives up a bit per
    /// group (A [8,4,2,3] B [6,4,2,2], 372 kb/s: 0.0 dB segSNR in the lab) and each block
    /// carries one band's step in 5 bits, so the stream is 5 bits a block over 372 kb/s.
    pub const SB372RS: Config = Config {
        alloc_b: [6, 4, 2, 2],
        resync_bits: 5,
        ..SB384AS
    };
    /// `sb372rs` on the mixed tree (16-tap first stage, 8-tap second, 0.54 ms of filter delay
    /// against 0.875): `standard` from 2026-10-01 to 10-15 (now a lab / legacy preset; `standard`
    /// is `SB372HF_A` since); heard as the 16-tap tree in a blind test,
    /// and in the lab it keeps standard's 6-18 kHz band NMR.  Since 2026-10-02 with channel
    /// A's 18-24 kHz bit moved to its 6-12 kHz band (A [8,5,2,2], same 372 kb/s): an 8 kHz
    /// sine 5.7 dB less noise, bright pads and supersaws 1.4 dB (fixed point, A-weighted);
    /// 18-24 kHz noise +3-4 dB.  Heard as better on the 8 kHz note in a blind test.  Step
    /// floor -18 (-108 dBFS, was -14): with the fixed-point sign fix (a zero history value no
    /// longer moves the predictor; before it, quiet passages drifted the predictor and a soft
    /// onset came out as a -12..-17 dBFS burst), a soft electric piano 7.5 dB less noise and a
    /// -50 dBFS sine 18 dB less; no ticks in a blind listen (2026-10-02).  -18 is as low as the
    /// floor goes: the 5-bit resync spans 16 log2 steps above it, up to the -2 ceiling.
    /// No band-0 emphasis (reverted 2026-10-11).  β 0.7 (2026-10-03 to 10-11) cut a sub-bass
    /// note's band-0 buzz but moved band 0's noise up toward 3-6 kHz, and it was heard: on the
    /// synth-notes excerpt whole-file SNR fell 37.9 -> 17.0 dB (fixed point) and Jacob heard it
    /// as noise/scratching, and Final Frontier and Creation of Earth lost ~3 dB.  In a blind
    /// listen (codec_listen/emphasis_check) the codec without it sounded better.  The lab keeps
    /// the emphasis as `sb372rs_m168_e07`.
    pub const SB372RS_M168: Config = Config { taps: Taps::M16x8, alloc_a: [8, 5, 2, 2], floor: -18.0, ..SB372RS };
    /// Lab: `standard` with band-0 emphasis β 0.7 (shipped 2026-10-03 to 10-11).
    pub const SB372RS_M168_E07: Config = Config { band0_emph: 0.7, ..SB372RS_M168 };
    /// Lab: `standard` before 2026-10-02 (A [8,4,2,3], floor -14).
    pub const SB372RS_M168_V1: Config = Config { taps: Taps::M16x8, ..SB372RS };
    /// `sb372rs_m168` with its 18-24 kHz bits (2 a channel, 48 kb/s) moved into
    /// the bands below, same 31 bits a group, 5-bit resync field and BCH groups (drop-in for
    /// `standard`'s block layout).  A 0-bit band codes nothing and decodes as silence; the
    /// filter tree is then the low-pass (-3 dB near 17.2 kHz, -12 dB at 19 kHz, -21 dB at
    /// 20 kHz).  `_a` A [8,6,3,0] B [6,5,3,0] (a bit to each 6-12 and 12-18 kHz band), `_b`
    /// A [8,6,4,0] B [6,4,3,0] (mostly 12-18 kHz, the 8 kHz gain kept), `_c` A [8,5,4,0]
    /// B [7,4,3,0] (12-18 kHz and channel B's 0-6 kHz).  Since 2026-10-15 (a blind listen: all
    /// four good, `_c` slightly better, `_a`/`_b` hard to tell apart) `_a` is `standard`'s
    /// stereo codec and `_c` the `clear` link mode's (shipping); `_b` stays in the lab.
    pub const SB372HF_A: Config = Config { alloc_a: [8, 6, 3, 0], alloc_b: [6, 5, 3, 0], ..SB372RS_M168 };
    pub const SB372HF_B: Config = Config { alloc_a: [8, 6, 4, 0], alloc_b: [6, 4, 3, 0], ..SB372RS_M168 };
    pub const SB372HF_C: Config = Config { alloc_a: [8, 5, 4, 0], alloc_b: [7, 4, 3, 0], ..SB372RS_M168 };
    /// Lab (2026-10-15, `docs/codec/quality1.md`): `standard` / `clear` with in-band noise
    /// feedback on band 0 (γ 0.7, 4th-order LPC of the band's input; fixed point only:
    /// [`crate::fx::SubbandAdpcmNsFx`]).  Encoder only: the stream is the shipping preset's,
    /// decoded by today's packs.  Band 0's flat noise moves under the bass and away from
    /// 3-6 kHz (and from the 6 kHz edge the 8-tap split leaks across): masked NMR 1.4-5.5 dB
    /// better on the reference tracks, segSNR 0.8-2.4 dB lower.
    pub const SB372HF_A_NS: Config = Config { ns_gamma: [0.7, 0.0, 0.0, 0.0], ns_order: 4, ..SB372HF_A };
    pub const SB372HF_C_NS: Config = Config { ns_gamma: [0.7, 0.0, 0.0, 0.0], ns_order: 4, ..SB372HF_C };
    /// Lab (2026-10-15): `_ns` with the step's loading thresholds at 0.375 of the levels
    /// (0.5 before): the step sits ~4 dB higher, fewer attack overloads.  Changes the decoder
    /// (same air format and bit rate, a new link profile to ship): masked NMR 2.9-5.2 dB better
    /// than `standard`, segSNR 0.2-2.3 dB lower.
    pub const SB372HF_A_NSL: Config = Config { shrink: 0.375, grow: 0.375, ..SB372HF_A_NS };
    pub const SB372HF_C_NSL: Config = Config { shrink: 0.375, grow: 0.375, ..SB372HF_C_NS };
    /// `_ns` made cheap (2026-10-15, `docs/codec/ns_cheap.md`): the autocorrelation in
    /// 16-sample batches, the fit every 64 band samples (16 blocks) instead of 16, the
    /// per-sample feedback in integer arithmetic, and γ 0.75 (free).  Masked NMR within
    /// 0.06 dB of `_ns` on every reference track (better on two); +1.83k cycles a stereo
    /// mix-block on the RT1176's M7 (measured, `CAPACITY.md` §8.2) against `_ns`'s 5.0k.
    /// Encoder only; same rules as `_ns`.  **Shipping** since 2026-10-17
    /// (a blind listen: the shaped files sounded a little better): the rack's encoder for
    /// `standard` (`_a`) and `clear` (`_c`) stereo mixes (`osrf_link_mode::LinkMode::stereo_shaped`);
    /// on air and at the pack they are `sb372hf_a` / `sb372hf_c` ([`Config::unshaped`]).
    pub const SB372HF_A_NSC: Config = Config {
        ns_gamma: [0.75, 0.0, 0.0, 0.0],
        ns_hop: 64,
        ns_dec: 1,
        ns_int: true,
        ..SB372HF_A_NS
    };
    pub const SB372HF_C_NSC: Config = Config {
        ns_gamma: [0.75, 0.0, 0.0, 0.0],
        ns_hop: 64,
        ns_dec: 1,
        ns_int: true,
        ..SB372HF_C_NS
    };
    /// Lab (2026-10-15): `_nsc` at order 2: within 0.3 dB of `_ns`, ~1.3k cycles.
    pub const SB372HF_A_NSC2: Config = Config { ns_order: 2, ..SB372HF_A_NSC };
    /// Lab (2026-10-15): the cheapest shaping still clearly better than `standard`: a fixed
    /// first-order tilt β 0.8 on band 0's error, no fit at all (no autocorrelation, no
    /// Levinson), integer.  1.1-3.7 dB better than `standard`, up to 1.8 dB short of `_ns`;
    /// ~0.9k cycles.
    pub const SB372HF_A_NST: Config = Config { ns_tilt: [0.8, 0.0, 0.0, 0.0], ns_int: true, ..SB372HF_A };
    /// Lab (2026-10-15): the best of the 1-bit top bands, A [8,5,3,1] B [6,4,3,1]: worse than
    /// dropping the band on every track (a 1-bit coder's noise leaks into 12-18 kHz through
    /// the 8-tap split, and it does not code 18-24 kHz well enough to cancel the aliasing).
    pub const SB372HF_1B: Config = Config { alloc_a: [8, 5, 3, 1], alloc_b: [6, 4, 3, 1], ..SB372RS_M168 };
    /// 324 kb/s adaptive stereo, A [7,4,2,3] B [5,3,1,2]: the extra-FEC / 3-mix mode.
    pub const SB324AS: Config = Config {
        adaptive_stereo: true,
        ..SB324MS
    };
    /// `sb384as` on the 8-tap tree (0.375 ms instead of 0.875): the low-latency mode's
    /// codec.  The 8-tap prototype (Johnston's; a numerical redesign lands on the same
    /// coefficients) separates the bands poorly (−9 dB past 0.65 π), which costs ~1.5 dB
    /// of SNR and ~5 dB in quiet passages on the reference tracks (2026-09-29).
    pub const SB384AS_T8: Config = Config {
        taps: Taps::T8,
        ..SB384AS
    };
    /// `sb192m` on the 8-tap tree: the low-latency mode's mono codec.
    pub const SB192M_T8: Config = Config {
        taps: Taps::T8,
        ..SB192M
    };

    /// Low latency mono v2: 180 kb/s, [7,4,2,2] on the same 8-tap tree.
    /// Two mono codec payloads plus their existing group detection bits cost
    /// exactly one stereo payload. Four mono leave room for in-band control.
    pub const SB180M_T8: Config = Config {
        alloc_a: [7, 4, 2, 2],
        ..SB192M_T8
    };

    /// 192 kb/s mono, [7,4,2,3]: one mono mix in half a stereo slot (pairs with `sb384as`).
    pub const SB192M: Config = Config {
        mono: true,
        ..cfg(Taps::T16, false, [7, 4, 2, 3], [0, 0, 0, 0], 0.0)
    };
    /// `sb192m` on the mixed tree: `standard`'s mono codec (same delay as its stereo one).
    /// Since 2026-10-02 with the stereo codec's bit move (`SB372RS_M168`): [7,5,2,2], one bit
    /// from 18-24 kHz to 6-12 kHz, still 192 kb/s; floor -14 (the stereo codec's -18 is not
    /// tried on it yet).
    pub const SB192M_M168: Config = Config { taps: Taps::M16x8, alloc_a: [7, 5, 2, 2], ..SB192M };
    /// Lab: `standard`'s mono codec before 2026-10-02 ([7,4,2,3], floor -14).
    pub const SB192M_M168_V1: Config = Config { taps: Taps::M16x8, ..SB192M };
    /// 168 kb/s mono, [6,4,2,2]: the `range` link mode's mono codec (pairs with `sb324as`).
    pub const SB168M: Config = Config {
        mono: true,
        ..cfg(Taps::T16, false, [6, 4, 2, 2], [0, 0, 0, 0], 0.0)
    };

    /// The `high_quality` link mode's stereo codec (2026-10-16, `docs/codec/hq_modes.md`): three
    /// stereo mixes on the ~2 Mb/s carrier, 44 bits a group (528 kb/s), A [10,8,5,0] B [10,6,5,0].
    /// `sb540rs_m168`'s step adaptation (loading thresholds 0.375) and tree; the bits go to band 0
    /// (masked NMR, codec-lab `masked_nmr.py`: band 0's noise over quiet 3-6 kHz is where the
    /// codec is heard; 8 -> 9 -> 10 bits in channel A's band 0 moved the five-track mean
    /// -18.1 -> -21.4 -> -24.4 dB at 44 bits, best allocations of each) and none to 18-24 kHz
    /// (3 bits a channel there cost ~1.4 dB below 18 kHz; the metric does not score above it).
    /// 10-bit band 0: the 10-bit fixed-point build (`crate::hq::fx`).
    pub const SB528HQ: Config = Config { alloc_a: [10, 8, 5, 0], alloc_b: [10, 6, 5, 0], shrink: 0.375, grow: 0.375, ..SB372RS_M168 };
    /// The `high_quality` link mode's mono codec: [10,7,5,0] (22 bits a group, 264 kb/s) and a
    /// 5-bit resync field (the mono presets before had none), floor -18 and loading 0.375 as the
    /// stereo one.  [10,8,4,0] measured 0.3 dB better but its 0-12 kHz bits make `[M; 6]`'s
    /// codeword too long for m 9.
    pub const SB264HQM: Config = Config { alloc_a: [10, 7, 5, 0], floor: -18.0, shrink: 0.375, grow: 0.375, resync_bits: 5, ..SB192M_M168 };

    /// Shipping presets.
    pub const ALL: [(&str, Config); 11] = [
        ("sb384as", SB384AS),
        ("sb372rs", SB372RS),
        ("sb372hf_a", SB372HF_A),
        ("sb372hf_c", SB372HF_C),
        ("sb192m_m168", SB192M_M168),
        ("sb324as", SB324AS),
        ("sb192m", SB192M),
        ("sb168m", SB168M),
        ("sb384as_t8", SB384AS_T8),
        ("sb192m_t8", SB192M_T8),
        ("sb180m_t8", SB180M_T8),
    ];

    // ---- lab presets: comparisons and tuning only ----
    /// The default without adaptive stereo (fixed M/S): leaks codec noise into the silent ear of a hard pan.
    pub const SB384MS: Config = cfg(Taps::T16, true, [8, 4, 2, 3], [6, 4, 2, 3], 0.0);
    /// Lab: standard's allocation on fixed mid/side (the trellis's baseline), greedy and
    /// with a 4-path, 2-band-sample trellis (+0.17 ms), on the 16-tap and the mixed 16+8 tree.
    pub const SB372MS: Config = cfg(Taps::T16, true, [8, 4, 2, 3], [6, 4, 2, 2], 0.0);
    pub const SB372MS_TR: Config = Config { trellis_k: 4, trellis_d: 2, ..SB372MS };
    pub const SB372MS_M168: Config = Config { taps: Taps::M16x8, ..SB372MS };
    pub const SB372MS_TR_M168: Config = Config { taps: Taps::M16x8, ..SB372MS_TR };
    /// `sb324as` without adaptive stereo.
    pub const SB324MS: Config = cfg(Taps::T16, true, [7, 4, 2, 3], [5, 3, 1, 2], 0.0);
    /// 576 kb/s L/R, [9,6,4,5] each (aptX HD split).
    pub const SB576: Config = cfg(Taps::T16, false, [9, 6, 4, 5], [9, 6, 4, 5], 0.0);
    /// 480 kb/s L/R, [8,5,3,4] each.
    pub const SB480: Config = cfg(Taps::T16, false, [8, 5, 3, 4], [8, 5, 3, 4], 0.0);
    /// 384 kb/s L/R, [7,4,2,3] each (aptX split).
    pub const SB384: Config = cfg(Taps::T16, false, [7, 4, 2, 3], [7, 4, 2, 3], 0.0);
    /// 384 kb/s L/R with noise-feedback shaping.
    pub const SB384_NFC: Config = cfg(Taps::T16, false, [7, 4, 2, 3], [7, 4, 2, 3], 0.5);
    /// Fixed M/S on the 24-tap QMF (+0.5 ms, +1–2 dB): the "quality" option.
    pub const SB384MS_T24: Config = cfg(Taps::T24, true, [8, 4, 2, 3], [6, 4, 2, 3], 0.0);
    /// Fixed M/S with noise-feedback shaping.
    pub const SB384MS_NFC: Config = cfg(Taps::T16, true, [8, 4, 2, 3], [6, 4, 2, 3], 0.5);
    /// 252 kb/s M/S, M [6,3,2,2] S [4,2,1,1]: audibly short; route-B territory.
    pub const SB252MS: Config = cfg(Taps::T16, true, [6, 3, 2, 2], [4, 2, 1, 1], 0.0);
    /// `sb384as` with half-length predictors (2 poles + 12 / 6 zeros): 0.0–0.5 dB
    /// segSNR below the default on the three reference tracks (2026-09-12) for
    /// about half the predictor work on the RP2350.  Candidate for listening.
    pub const SB384AS_O14: Config = Config {
        pred_orders: [14, 14, 8, 8],
        ..SB384AS
    };

    /// 144 kb/s mono, [5,3,2,2]: candidate for a single mono link in a 200 kHz channel (mic / instrument pack).
    pub const SB144M: Config = Config {
        mono: true,
        ..cfg(Taps::T16, false, [5, 3, 2, 2], [0, 0, 0, 0], 0.0)
    };
    /// 132 kb/s mono, [5,3,1,2]: same, one bit less in the 12–18 kHz band.
    pub const SB132M: Config = Config {
        mono: true,
        ..cfg(Taps::T16, false, [5, 3, 1, 2], [0, 0, 0, 0], 0.0)
    };
    /// 120 kb/s mono, [5,2,1,2].
    pub const SB120M: Config = Config {
        mono: true,
        ..cfg(Taps::T16, false, [5, 2, 1, 2], [0, 0, 0, 0], 0.0)
    };
    /// 96 kb/s mono, [4,2,1,1]: a deliberately low-rate mono codec so one
    /// mix fits the SX1262 bench link (300 kb/s, which cannot carry the
    /// 192 kb/s `sb192m` frame with margin — R21).  Quality is well below
    /// the product target; this is for validating the link, not for
    /// shipping.
    pub const SB96M: Config = Config {
        mono: true,
        // [2,2,2,2] = 8 bits/group = 96 kb/s (a 1-bit band faults the
        // fixed-point coder on-target).  Low predictor orders: a 2-bit
        // quantiser cannot correct the default order-26 predictor's error,
        // so it diverged to full scale on the rack's near-silent input
        // (full-scale idle spikes + crackle, 2026-09-14).  Order 4/2 is
        // stable at this rate.
        pred_orders: [4, 4, 2, 2],
        // Strong leak: detect-only FEC over the bench link means a lost or
        // corrupted block desyncs the encoder and decoder predictors, and
        // without correction they must re-converge on their own or the
        // distortion snowballs ("crustier until you can't hear it",
        // 2026-09-14).  A hard pole/step leak bounds and recovers the drift
        // at a small steady-state quality cost.
        leaks: crate::adpcm::Leaks { pole: 0.90, zero: 0.95, zero_mu: 0.0035, step: 1.0 / 32.0 },
        ..cfg(Taps::T16, false, [2, 2, 2, 2], [0, 0, 0, 0], 0.0)
    };

    // ---- high-rate lab presets (2026-10-14): wider carriers, not on the air ----
    //
    // `standard` (sb372rs_m168) with the bits a wider block leaves for one mix: the same tree
    // (16+8, 0.54 ms), predictors, floor, emphasis, adaptive stereo and 5-bit resync field, two
    // changes: more bits in every band, most of them above 6 kHz (standard's 12-18 kHz band at
    // 2 bits is where its noise shows, codec-lab bandNMR), and the step adaptation's loading
    // thresholds at 0.375 of the levels instead of 0.5 (the step sits higher, leaving the
    // quantiser ~4 dB more headroom for an attack: with bits to spare, segSNR +5 to +9 dB on
    // the two dense reference tracks and -0.4 to -0.7 dB on the piano, float codec, codec-lab
    // 2026-10-14; standard itself gains less, +1.2 / +1.8 / -0.5).  Bands over 8 bits need the 10-bit
    // fixed-point build (`crate::hq::fx`); groups over 64 bits do not fit the transport.
    // Neither is a link mode: the block descriptor's 2-bit mode id is full, and wider carriers'
    // layouts are not decided (docs/codec/hq_presets.md).

    /// Lab: 540 kb/s stereo, A [9,6,5,4] B [8,5,5,3] (45 bits a group): three stereo mixes on
    /// a ~2 Mb/s carrier (660-bit blocks: 16-bit sync, 8-bit header, 632 payload bits; a 16-bit
    /// descriptor, the tag and a control bit leave 202 bits a mix for resync, codes and a
    /// (7, 2) BCH over the low band).
    pub const SB540RS_M168: Config = Config { alloc_a: [9, 6, 5, 4], alloc_b: [8, 5, 5, 3], shrink: 0.375, grow: 0.375, ..SB372RS_M168 };
    /// Lab: 804 kb/s stereo, A [10,9,9,6] B [10,9,8,6] (67 bits a group): one stereo mix in the
    /// block two `standard` mixes share today (the 1 Mb/s carrier's 304 payload bits less the
    /// descriptor, tag, control bit, one resync field and one (7, 2) BCH).
    pub const SB804RS_M168: Config = Config { alloc_a: [10, 9, 9, 6], alloc_b: [10, 9, 8, 6], shrink: 0.375, grow: 0.375, ..SB372RS_M168 };

    /// Lab: `sb540rs_m168`'s budget with two bits a group handed to the FEC, A [9,6,5,3]
    /// B [8,5,4,3] (43 bits, 516 kb/s), for an (8, 3) BCH over both channels' two lowest bands
    /// (0-12 kHz) instead of (7, 2) over the lowest: in the lab's bit-error model segSNR +1 to
    /// +3 dB at BER 1e-3 and +8 dB at 3e-3 against `sb540rs_m168`, for ~2 dB of band NMR clean.
    pub const SB516RS_M168: Config = Config { alloc_a: [9, 6, 5, 3], alloc_b: [8, 5, 4, 3], ..SB540RS_M168 };
    /// Lab: `sb804rs_m168`'s budget the same way, A [10,9,8,6] B [10,8,8,5] (64 bits, 768 kb/s)
    /// with an (8, 3) BCH over the two lowest bands; 64 bits a group also fits the transport's
    /// one-word group packing.
    pub const SB768RS_M168: Config = Config { alloc_a: [10, 9, 8, 6], alloc_b: [10, 8, 8, 5], ..SB804RS_M168 };

    /// Max quality mono: 384 kb/s (32 bits/group), matching the stereo member's
    /// mixed 16/8-tap tree, loading and per-block step resync. The allocation is
    /// fixed; listening qualification is still required before deployment.
    pub const SB384MAXM: Config = Config {
        alloc_a: [10, 8, 8, 6],
        ..SB264HQM
    };
    /// Max quality mono since family 18 (2026-10-25, Jacob): `sb384maxm` with one bit a group off
    /// each of its 12-18 and 18-24 kHz bands ([10,8,7,5], 30 bits a group, 360 kb/s; the lab's
    /// `sb384maxm_b2`).  The two bits go to parity: `max_quality` `[M, M]` gets BCH(m 9, t 4) + 1
    /// instead of (9, 2) + 3 (`docs/link/detect_all.md` §5).  Listening qualification pending.
    pub const SB360MAXM: Config = Config { alloc_a: [10, 8, 7, 5], ..SB384MAXM };

    /// High-rate presets (bands over 8 bits: the fixed-point codec is `crate::hq::fx`): the
    /// `high_quality` link mode's two first, then the lab ones.
    /// Lab (2026-10-25, `docs/link/detect_all.md` §5): the mono codecs with codec bits taken for
    /// parity, for the rows whose block is full once every bit is under the one codeword.
    /// `max_quality`'s mono with one bit a group off its 18-24 kHz band (`_b1`, [10,8,8,5]) or one
    /// off each of 12-18 and 18-24 kHz (`_b2`, [10,8,7,5]): `[M, M]` gets BCH(m 9, t 3) + 2 or
    /// (9, 4) + 1 instead of (9, 2) + 3.  `high_quality`'s mono with one off 6-12 kHz (`_b1`,
    /// [10,6,5,0]): `[M; 6]` and `[S, S, M, M]` get t 7.  Not shipping.
    pub const SB384MAXM_B1: Config = Config { alloc_a: [10, 8, 8, 5], ..SB384MAXM };
    pub const SB384MAXM_B2: Config = Config { alloc_a: [10, 8, 7, 5], ..SB384MAXM };
    pub const SB264HQM_B1: Config = Config { alloc_a: [10, 6, 5, 0], ..SB264HQM };
    pub const HQ: [(&str, Config); 11] = [
        ("sb528hq", SB528HQ),
        ("sb264hqm", SB264HQM),
        ("sb540rs_m168", SB540RS_M168),
        ("sb516rs_m168", SB516RS_M168),
        ("sb804rs_m168", SB804RS_M168),
        ("sb768rs_m168", SB768RS_M168),
        ("sb384maxm", SB384MAXM),
        ("sb360maxm", SB360MAXM),
        ("sb384maxm_b1", SB384MAXM_B1),
        ("sb384maxm_b2", SB384MAXM_B2),
        ("sb264hqm_b1", SB264HQM_B1),
    ];

    /// Lab (2026-10-25, `docs/link/detect_all.md` §5): `standard`'s mono codec with one bit a group
    /// off its 6-12 kHz band ([7,4,2,2], was [7,5,2,2]) and its stereo codec with one off channel
    /// A's 6-12 kHz (A [8,5,3,0], was [8,6,3,0]), for `[S, M, M]` / `[M, M, S]`.  Not shipping.
    pub const SB192M_M168_B1: Config = Config { alloc_a: [7, 4, 2, 2], ..SB192M_M168 };
    pub const SB372HF_A_B1: Config = Config { alloc_a: [8, 5, 3, 0], ..SB372HF_A };
    pub const LAB: [(&str, Config); 34] = [
        ("sb192m_m168_b1", SB192M_M168_B1),
        ("sb372hf_a_b1", SB372HF_A_B1),
        ("sb372hf_a_ns", SB372HF_A_NS),
        ("sb372hf_a_nsl", SB372HF_A_NSL),
        ("sb372hf_c_ns", SB372HF_C_NS),
        ("sb372hf_c_nsl", SB372HF_C_NSL),
        ("sb372hf_a_nsc", SB372HF_A_NSC),
        ("sb372hf_c_nsc", SB372HF_C_NSC),
        ("sb372hf_a_nsc2", SB372HF_A_NSC2),
        ("sb372hf_a_nst", SB372HF_A_NST),
        ("sb372rs_m168", SB372RS_M168),
        ("sb372rs_m168_e07", SB372RS_M168_E07),
        ("sb372hf_b", SB372HF_B),
        ("sb372hf_1b", SB372HF_1B),
        ("sb372rs_m168_v1", SB372RS_M168_V1),
        ("sb192m_m168_v1", SB192M_M168_V1),
        ("sb372ms", SB372MS),
        ("sb372ms_tr", SB372MS_TR),
        ("sb372ms_m168", SB372MS_M168),
        ("sb372ms_tr_m168", SB372MS_TR_M168),
        ("sb384ms", SB384MS),
        ("sb384as_o14", SB384AS_O14),
        ("sb324ms", SB324MS),
        ("sb144m", SB144M),
        ("sb132m", SB132M),
        ("sb120m", SB120M),
        ("sb96m", SB96M),
        ("sb576", SB576),
        ("sb480", SB480),
        ("sb384", SB384),
        ("sb384_nfc", SB384_NFC),
        ("sb384ms_t24", SB384MS_T24),
        ("sb384ms_nfc", SB384MS_NFC),
        ("sb252ms", SB252MS),
    ];
}

/// Which signals channels A and B carry.  Channel A gets `alloc_a`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum StereoMode {
    /// A = (L+R)/2, B = (L−R)/2.
    MidSide = 0,
    /// A = L, B = R.
    LeftRight = 1,
    /// A = R, B = L.
    RightLeft = 2,
}

impl StereoMode {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(StereoMode::MidSide),
            1 => Some(StereoMode::LeftRight),
            2 => Some(StereoMode::RightLeft),
            _ => None,
        }
    }
    /// (L, R) → (A, B).
    fn forward(self) -> [[f32; 2]; 2] {
        match self {
            StereoMode::MidSide => [[0.5, 0.5], [0.5, -0.5]],
            StereoMode::LeftRight => [[1.0, 0.0], [0.0, 1.0]],
            StereoMode::RightLeft => [[0.0, 1.0], [1.0, 0.0]],
        }
    }
    /// (A, B) → (L, R).
    fn inverse(self) -> [[f32; 2]; 2] {
        match self {
            StereoMode::MidSide => [[1.0, 1.0], [1.0, -1.0]],
            StereoMode::LeftRight => [[1.0, 0.0], [0.0, 1.0]],
            StereoMode::RightLeft => [[0.0, 1.0], [1.0, 0.0]],
        }
    }
}

/// Smoothing per group for the stereo-mode energies (~21 ms).
const MODE_SMOOTH: f32 = 1.0 / 256.0;
/// A candidate domain must beat the current one by this factor on the
/// weaker channel's energy (6 dB) before a switch.
const MODE_HYSTERESIS: f32 = 0.25;
/// Minimum groups between switches (8 ms).
const MODE_DWELL: u32 = 96;

#[derive(Clone)]
struct Channel {
    analysis: Tree4Analysis,
    synthesis: Tree4Synthesis,
    bands: [BandCoder; 4],
    pre: f32, // pre-emphasis state (encoder): last input sample
    de: f32,  // de-emphasis state (decoder): last output sample
    e0_pre: f32, // band 0 emphasis (encoder): last band-0 sample
    e0_de: f32,  // band 0 de-emphasis (decoder): last band-0 output
    /// Encoder trellises (lab), one a band; `bands` then mirror the decoder.
    trellis: [Option<Trellis>; 4],
}

impl Channel {
    fn new(taps: Taps, alloc: Alloc, cfg: &Config) -> Self {
        let mk = |k: usize| {
            BandCoder::with_all4(
                alloc[k],
                cfg.pred_orders[k],
                cfg.adapt,
                cfg.shrink,
                cfg.grow,
                cfg.floor,
                cfg.mu,
                cfg.attack,
                cfg.dither,
                cfg.nfc,
                Leaks { pole: if cfg.pole_leaks[k] > 0.0 { cfg.pole_leaks[k] } else { cfg.leaks.pole }, ..cfg.leaks },
            )
            .with_a2_max(cfg.pole_a2_max[k])
            .with_blpc(cfg.blpc[k])
            .with_blpc_params(cfg.blpc_shift, cfg.blpc_bw)
        };
        let tr = |k: usize| {
            if cfg.trellis_k > 0 {
                Some(Trellis::new(mk(k), cfg.trellis_k as usize, cfg.trellis_d as usize))
            } else {
                None
            }
        };
        Channel {
            analysis: Tree4Analysis::new(taps),
            synthesis: Tree4Synthesis::new(taps),
            bands: [mk(0), mk(1), mk(2), mk(3)],
            pre: 0.0,
            de: 0.0,
            e0_pre: 0.0,
            e0_de: 0.0,
            trellis: [tr(0), tr(1), tr(2), tr(3)],
        }
    }
    /// Encode band `k`'s sample: greedy, or the trellis's committed code (then decoded into
    /// `bands[k]` so it tracks the decoder).
    fn encode_band(&mut self, k: usize, x: f32) -> u32 {
        match &mut self.trellis[k] {
            Some(t) => {
                let code = t.step(x).unwrap_or(0);
                self.bands[k].decode(code);
                code
            }
            None => self.bands[k].encode(x),
        }
    }
    fn reset(&mut self) {
        self.analysis.reset();
        self.synthesis.reset();
        for b in &mut self.bands {
            b.reset();
        }
        for k in 0..4 {
            if let Some(t) = &mut self.trellis[k] {
                *t = Trellis::new(self.bands[k], t.k(), t.d());
            }
        }
        self.pre = 0.0;
        self.de = 0.0;
        self.e0_pre = 0.0;
        self.e0_de = 0.0;
    }
    /// Re-point this channel at `wa·A + wb·B`; see [`BandCoder::combine`].
    fn combine(&mut self, a: &Channel, wa: f32, b: &Channel, wb: f32) {
        self.analysis.combine(&a.analysis, wa, &b.analysis, wb);
        self.synthesis.combine(&a.synthesis, wa, &b.synthesis, wb);
        for k in 0..4 {
            self.bands[k].combine(&a.bands[k], wa, &b.bands[k], wb);
            // a 0-bit band (lab) stays silent: its state set back to the power-on state it never
            // left.  Not a decoder reset: only an uncoded band's state, which
            // carries no bits, put back where it always sits; a fixed step of every
            // stereo-domain combine, keyed to nothing in the signal or the link
            if self.bands[k].bits() == 0 {
                self.bands[k].reset();
            }
        }
        self.pre = wa * a.pre + wb * b.pre;
        self.de = wa * a.de + wb * b.de;
        self.e0_pre = wa * a.e0_pre + wb * b.e0_pre;
        self.e0_de = wa * a.e0_de + wb * b.e0_de;
    }
}

pub struct SubbandAdpcm {
    cfg: Config,
    a: Channel,
    b: Channel,
    mode: StereoMode,
    /// Smoothed energies of the reconstructed S, R and L (the "weaker"
    /// channel of each candidate mode, indexed by `StereoMode as usize`).
    energy: [f32; 3],
    dwell: u32,
    switches: u32,
}

impl SubbandAdpcm {
    pub fn new(cfg: Config) -> Self {
        let mode = if cfg.mid_side && !cfg.mono {
            StereoMode::MidSide
        } else {
            StereoMode::LeftRight
        };
        SubbandAdpcm {
            cfg,
            a: Channel::new(cfg.taps, cfg.alloc_a, &cfg),
            b: Channel::new(cfg.taps, cfg.alloc_b, &cfg),
            mode,
            energy: [0.0; 3],
            dwell: 0,
            switches: 0,
        }
    }
    pub fn config(&self) -> &Config {
        &self.cfg
    }
    /// Current stereo domain.
    pub fn stereo_mode(&self) -> StereoMode {
        self.mode
    }
    /// Number of domain switches since reset (metering).
    pub fn stereo_switches(&self) -> u32 {
        self.switches
    }

    fn reset_mode(&mut self) {
        self.mode = if self.cfg.mid_side && !self.cfg.mono {
            StereoMode::MidSide
        } else {
            StereoMode::LeftRight
        };
        self.energy = [0.0; 3];
        self.dwell = 0;
        self.switches = 0;
    }

    /// Move every piece of state into `new`'s domain.
    fn switch_mode(&mut self, new: StereoMode) {
        if new == self.mode {
            return;
        }
        // T = forward(new) · inverse(old): (A, B)_old → (A, B)_new.
        let f = new.forward();
        let g = self.mode.inverse();
        let mut t = [[0f32; 2]; 2];
        for i in 0..2 {
            for j in 0..2 {
                t[i][j] = f[i][0] * g[0][j] + f[i][1] * g[1][j];
            }
        }
        let a0 = self.a.clone();
        let b0 = self.b.clone();
        self.a.combine(&a0, t[0][0], &b0, t[0][1]);
        self.b.combine(&a0, t[1][0], &b0, t[1][1]);
        self.mode = new;
        self.dwell = 0;
        self.switches += 1;
    }

    /// Update the domain statistics from the band samples just
    /// reconstructed (identical at both ends) and switch if another domain
    /// would leave clearly less energy in the weaker channel.
    fn adapt_mode(&mut self) {
        if !self.cfg.adaptive_stereo || self.cfg.mono {
            return;
        }
        let g = self.mode.inverse();
        let (mut el, mut er, mut es) = (0f32, 0f32, 0f32);
        for k in 0..4 {
            let (a, b) = (self.a.bands[k].last(), self.b.bands[k].last());
            let l = g[0][0] * a + g[0][1] * b;
            let r = g[1][0] * a + g[1][1] * b;
            let s = 0.5 * (l - r);
            el += l * l;
            er += r * r;
            es += s * s;
        }
        let fresh = [es, er, el];
        for i in 0..3 {
            self.energy[i] += MODE_SMOOTH * (fresh[i] - self.energy[i]);
        }
        self.dwell = self.dwell.saturating_add(1);
        if self.dwell < MODE_DWELL {
            return;
        }
        let cur = self.energy[self.mode as usize];
        let mut best = self.mode;
        let mut best_e = cur;
        for m in [
            StereoMode::MidSide,
            StereoMode::LeftRight,
            StereoMode::RightLeft,
        ] {
            let e = self.energy[m as usize];
            if e < best_e {
                best = m;
                best_e = e;
            }
        }
        if best != self.mode && best_e < cur * MODE_HYSTERESIS {
            self.switch_mode(best);
        }
    }

    #[inline]
    fn to_f(v: i32) -> f32 {
        v as f32 / FULL_SCALE as f32
    }
    #[inline]
    fn to_i(v: f32) -> i32 {
        clamp24((v * FULL_SCALE as f32) as i32)
    }
}

impl Encoder for SubbandAdpcm {
    fn bits_per_group(&self) -> u32 {
        self.cfg.bits_per_group()
    }
    fn resync_bits(&self) -> u8 {
        self.cfg.resync_bits
    }
    fn resync_field(&mut self, period: u32) -> u32 {
        if self.cfg.resync_bits == 0 {
            return 0;
        }
        // (a trellis encoder's paths hold band coders of their own, which this does not reach)
        debug_assert!(self.cfg.trellis_k == 0, "resync with a trellis encoder");
        let k = self.cfg.resync_band(period);
        let q16 = |v: f32| (v * 65536.0) as i32;
        let field = crate::resync_quantize(q16(self.band_log_step(k)), q16(self.cfg.floor), self.cfg.resync_bits);
        // the decoder's step from the field (apply_resync), set here too: both ends stay in
        // step, and the field is applied in every block, not only after a loss
        self.set_band_log_step(k, self.resync_log_step(field));
        field
    }
    fn algorithmic_delay(&self) -> u32 {
        tree4_delay(self.cfg.taps) + 4 * self.cfg.trellis_d as u32 * (self.cfg.trellis_k > 0) as u32
    }
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        let mut xa = [0f32; GROUP];
        let mut xb = [0f32; GROUP];
        let f = self.mode.forward();
        for i in 0..GROUP {
            let l = Self::to_f(left[i]);
            let r = Self::to_f(right[i]);
            xa[i] = f[0][0] * l + f[0][1] * r;
            xb[i] = f[1][0] * l + f[1][1] * r;
        }
        let alpha = self.cfg.preemph;
        if alpha != 0.0 {
            for i in 0..GROUP {
                let (va, vb) = (xa[i], xb[i]);
                xa[i] = va - alpha * self.a.pre;
                xb[i] = vb - alpha * self.b.pre;
                self.a.pre = va;
                self.b.pre = vb;
            }
        }
        let mut ba = self.a.analysis.process(&xa);
        let beta = self.cfg.band0_emph;
        if beta != 0.0 {
            let v = ba[0];
            ba[0] = v - beta * self.a.e0_pre;
            self.a.e0_pre = v;
        }
        let mut w = GroupBits::EMPTY;
        for k in 0..4 {
            let c = self.a.encode_band(k, ba[k]);
            push_bits(&mut w, c, self.a.bands[k].bits());
        }
        if self.cfg.mono {
            return w;
        }
        let mut bb = self.b.analysis.process(&xb);
        if beta != 0.0 {
            let v = bb[0];
            bb[0] = v - beta * self.b.e0_pre;
            self.b.e0_pre = v;
        }
        for k in 0..4 {
            let c = self.b.encode_band(k, bb[k]);
            push_bits(&mut w, c, self.b.bands[k].bits());
        }
        self.adapt_mode();
        w
    }
    fn channels(&self) -> u8 {
        self.cfg.channels()
    }
    fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
        self.reset_mode();
    }
    fn side_info(&self) -> u8 {
        self.mode as u8
    }
}

impl SubbandAdpcm {
    /// Lab only: take parts of another instance's state (see [`BandCoder::copy_state_from`];
    /// `parts` bit 4 = the adaptive-stereo mode and its energies).
    pub fn sync_from(&mut self, src: &SubbandAdpcm, parts: u8) {
        for k in 0..4 {
            self.a.bands[k].copy_state_from(&src.a.bands[k], parts);
            self.b.bands[k].copy_state_from(&src.b.bands[k], parts);
        }
        if parts & 16 != 0 {
            self.mode = src.mode;
            self.energy = src.energy;
            self.dwell = src.dwell;
        }
    }
    /// Band `k` (0..8: channel A's four bands, then channel B's) step size, log2.
    pub fn band_log_step(&self, k: usize) -> f32 {
        if k < 4 { self.a.bands[k].log_step() } else { self.b.bands[k - 4].log_step() }
    }
    /// A resync field back to a log2 step, as both ends set it.
    fn resync_log_step(&self, field: u32) -> f32 {
        crate::resync_dequantize(field, (self.cfg.floor * 65536.0) as i32) as f32 / 65536.0
    }
    pub fn set_band_log_step(&mut self, k: usize, v: f32) {
        if k < 4 { self.a.bands[k].set_log_step(v) } else { self.b.bands[k - 4].set_log_step(v) }
    }
    fn emit(&mut self, mut ya: [f32; 4], mut yb: [f32; 4], left: &mut Group, right: &mut Group) {
        let beta = self.cfg.band0_emph;
        if beta != 0.0 {
            ya[0] += beta * self.a.e0_de;
            self.a.e0_de = ya[0];
            yb[0] += beta * self.b.e0_de;
            self.b.e0_de = yb[0];
        }
        let mut oa = self.a.synthesis.process(&ya);
        let alpha = self.cfg.preemph;
        if self.cfg.mono {
            for i in 0..GROUP {
                if alpha != 0.0 {
                    oa[i] += alpha * self.a.de;
                    self.a.de = oa[i];
                }
                left[i] = Self::to_i(oa[i]);
                right[i] = left[i];
            }
            return;
        }
        let mut ob = self.b.synthesis.process(&yb);
        if alpha != 0.0 {
            for i in 0..GROUP {
                oa[i] += alpha * self.a.de;
                ob[i] += alpha * self.b.de;
                self.a.de = oa[i];
                self.b.de = ob[i];
            }
        }
        let g = self.mode.inverse();
        for i in 0..GROUP {
            left[i] = Self::to_i(g[0][0] * oa[i] + g[0][1] * ob[i]);
            right[i] = Self::to_i(g[1][0] * oa[i] + g[1][1] * ob[i]);
        }
        self.adapt_mode();
    }
}

impl Decoder for SubbandAdpcm {
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        let mut rd = BitReader::new(bits);
        let mut ya = [0f32; 4];
        let mut yb = [0f32; 4];
        for k in 0..4 {
            let c = rd.pop(self.a.bands[k].bits());
            ya[k] = self.a.bands[k].decode(c);
        }
        if !self.cfg.mono {
            for k in 0..4 {
                let c = rd.pop(self.b.bands[k].bits());
                yb[k] = self.b.bands[k].decode(c);
            }
        }
        self.emit(ya, yb, left, right);
    }
    /// A lost group: silence, and no state moves (band coders, filter banks, emphasis,
    /// stereo statistics).  What is heard is the output concealment's (`osrf_audio::plc`).
    /// No per-band replacement is made or synthesised (until 2026-10-11
    /// each band coasted its predictor through the synthesis bank).
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        *left = [0; GROUP];
        *right = [0; GROUP];
    }
    fn reset(&mut self) {
        self.a.reset();
        self.b.reset();
        self.reset_mode();
    }
    fn apply_resync(&mut self, period: u32, field: u32) {
        if self.cfg.resync_bits == 0 {
            return;
        }
        // every block, whatever came before it: the encoder set the same step (resync_field)
        let k = self.cfg.resync_band(period);
        self.set_band_log_step(k, self.resync_log_step(field));
    }
    fn apply_side_info(&mut self, info: u8) {
        if self.cfg.adaptive_stereo && !self.cfg.mono {
            if let Some(m) = StereoMode::from_u8(info) {
                self.switch_mode(m);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// Float codec: the resync field in every block keeps encoder and decoder in step, and a
    /// concealed group is silence that moves nothing.
    #[test]
    fn resync_every_block_and_frozen_conceal() {
        let cfg = presets::SB372RS_M168;
        let (mut e, mut d, mut frozen) = (SubbandAdpcm::new(cfg), SubbandAdpcm::new(cfg), SubbandAdpcm::new(cfg));
        let mut n = 0f32;
        for g in 0..6000u32 {
            if g % 4 == 0 {
                let f = e.resync_field(g / 4);
                for x in [&mut d, &mut frozen] {
                    x.apply_side_info(e.side_info());
                    x.apply_resync(g / 4, f);
                }
            }
            let mut l = [0i32; GROUP];
            for v in l.iter_mut() {
                n += 1.0;
                *v = ((n * 0.021).sin() * 0.3 * (1.0 + (n * 0.0003).sin()) * FULL_SCALE as f32) as i32;
            }
            let r = l.map(|v| v / 3);
            let bits = e.encode(&l, &r);
            let (mut a, mut b, mut c, mut dd) = ([0; GROUP], [0; GROUP], [0; GROUP], [0; GROUP]);
            d.decode(bits, &mut a, &mut b);
            if (3000..3040).contains(&g) {
                // 'frozen' loses these groups and then rejoins d's stream at the same state
                frozen.conceal(&mut c, &mut dd);
                assert_eq!((c, dd), ([0; GROUP], [0; GROUP]));
            } else if g < 3000 {
                frozen.decode(bits, &mut c, &mut dd);
                assert_eq!((a, b), (c, dd));
            }
            for k in 0..8 {
                assert_eq!(e.band_log_step(k), d.band_log_step(k), "group {g} band {k}");
            }
        }
    }

    /// The resync field cycles over the coded bands: every band in turn when all are coded
    /// (the mapping every preset had before 2026-10-15), and never a 0-bit band.
    #[test]
    fn resync_cycles_over_the_coded_bands() {
        for (name, cfg) in presets::ALL.iter().chain(presets::LAB.iter()) {
            let coded = (0..8).filter(|&k| cfg.band_bits(k) != 0).count() as u32;
            assert_eq!(cfg.resync_bands(), coded, "{name}");
            let mut seen = [0u32; 8];
            for p in 0..1000u32 {
                let k = cfg.resync_band(p);
                assert!(cfg.band_bits(k) != 0, "{name}: period {p} carries 0-bit band {k}");
                seen[k] += 1;
                if coded == cfg.channels() as u32 * 4 {
                    assert_eq!(k, crate::resync_band(p, coded), "{name}");
                }
            }
            for k in 0..8 {
                assert!(cfg.band_bits(k) == 0 || seen[k] > 0, "{name}: band {k} never resynced");
            }
        }
        let top0 = Config { alloc_a: [8, 6, 3, 0], alloc_b: [6, 5, 3, 0], ..presets::SB372RS_M168 };
        assert_eq!(top0.resync_bands(), 6);
        assert_eq!((0..6).map(|p| top0.resync_band(p)).collect::<Vec<_>>(), [0, 1, 2, 4, 5, 6]);
    }

    /// Float codec: a 0-bit band codes nothing and stays at its power-on step at both ends;
    /// the pair stays in step through resync fields and stereo switches.
    #[test]
    fn zero_bit_band_float_pair_stays_in_step() {
        let cfg = Config { alloc_a: [8, 6, 3, 1], alloc_b: [6, 5, 2, 0], ..presets::SB372RS_M168 };
        let (mut e, mut d) = (SubbandAdpcm::new(cfg), SubbandAdpcm::new(cfg));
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
                let v = ((0.3 * (6283.2 * t).sin() + 0.1 * (131_947.0 * t).sin()) * FULL_SCALE as f32) as i32;
                match g / n {
                    0 => l[i] = v,
                    1 => (l[i], r[i]) = (v, v),
                    _ => r[i] = v,
                }
            }
            let bits = e.encode(&l, &r);
            assert_eq!(bits.len as u32, 31);
            let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
            d.decode(bits, &mut dl, &mut dr);
            assert_eq!(e.stereo_mode(), d.stereo_mode());
            for k in 0..8 {
                assert_eq!(e.band_log_step(k), d.band_log_step(k), "group {g} band {k}");
            }
            assert_eq!(e.band_log_step(7), cfg.floor);
            assert_eq!((e.b.bands[3].last(), d.b.bands[3].last()), (0.0, 0.0));
        }
        assert!(e.stereo_switches() >= 2);
    }

    #[test]
    fn preset_rates() {
        assert_eq!(presets::SB384MS.bits_per_group(), 32);
        assert_eq!(presets::SB324MS.bits_per_group(), 27);
        assert_eq!(presets::SB576.bits_per_group(), 48);
        assert_eq!(presets::SB480.bits_per_group(), 40);
        assert_eq!(presets::SB384.bits_per_group(), 32);
        assert_eq!(presets::SB384_NFC.bits_per_group(), 32);
        assert_eq!(presets::SB384MS_NFC.bits_per_group(), 32);
        assert_eq!(presets::SB384MS_T24.bits_per_group(), 32);
        assert_eq!(presets::SB252MS.bits_per_group(), 21);
        assert_eq!(presets::SB384AS.bits_per_group(), 32);
        assert_eq!(presets::SB324AS.bits_per_group(), 27);
        assert_eq!(presets::SB192M.bits_per_group(), 16);
        assert_eq!(presets::SB168M.bits_per_group(), 14);
        assert_eq!(presets::SB192M.channels(), 1);
        assert_eq!(presets::SB540RS_M168.bits_per_group(), 45);
        assert_eq!(presets::SB804RS_M168.bits_per_group(), 67);
    }

    /// The mono codec carries `left`, ignores `right`, and plays the same
    /// signal to both ears at the stereo codec's per-channel quality.
    #[test]
    fn mono_round_trip() {
        let mut e = SubbandAdpcm::new(presets::SB192M);
        let mut d = SubbandAdpcm::new(presets::SB192M);
        let delay = e.algorithmic_delay() as usize;
        assert_eq!(e.channels(), 1);
        let mut ph = 0f32;
        let (mut inp, mut outl, mut outr) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..6000 {
            let mut l = [0i32; GROUP];
            let mut r = [0i32; GROUP];
            for i in 0..GROUP {
                ph += 0.05;
                l[i] = (((ph % 2.0) - 1.0) * 0.4 * FULL_SCALE as f32) as i32;
                r[i] = FULL_SCALE / 2; // must be ignored
            }
            let b = e.encode(&l, &r);
            assert_eq!(b.len, 16);
            let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
            d.decode(b, &mut dl, &mut dr);
            inp.extend_from_slice(&l);
            outl.extend_from_slice(&dl);
            outr.extend_from_slice(&dr);
        }
        assert_eq!(outl, outr);
        let (mut sig, mut err) = (0f64, 0f64);
        for i in 12_000..inp.len() - delay {
            let (x, y) = (inp[i] as f64, outl[i + delay] as f64);
            sig += x * x;
            err += (x - y) * (x - y);
        }
        let snr = 10.0 * (sig / err).log10();
        assert!(snr > 10.0, "mono SNR {snr:.1}");
    }

    /// Hard-left, then centred, then hard-right material: the adaptive
    /// codec must visit L/R, M/S and R/L, the decoder must follow without
    /// side info, and the silent ear must stay far quieter than fixed M/S
    /// leaves it.
    #[test]
    fn adaptive_stereo_follows_panning_and_stays_in_sync() {
        fn run(cfg: Config) -> (f64, f64, u32, StereoMode, StereoMode, StereoMode) {
            let mut e = SubbandAdpcm::new(cfg);
            let mut d = SubbandAdpcm::new(cfg);
            let delay = e.algorithmic_delay() as usize;
            let mut ph = 0f32;
            let mut seen = [StereoMode::MidSide; 3];
            let n = 6000;
            // Input and output sample streams, compared with the codec delay removed.
            let (mut inl, mut inr, mut outl, mut outr) =
                (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for g in 0..3 * n {
                let mut l = [0i32; GROUP];
                let mut r = [0i32; GROUP];
                for i in 0..GROUP {
                    ph += 0.05;
                    let t = ((ph % 2.0) - 1.0) * 0.4 * FULL_SCALE as f32;
                    let v = t as i32;
                    match g / n {
                        0 => l[i] = v,
                        1 => {
                            l[i] = v;
                            r[i] = v;
                        }
                        _ => r[i] = v,
                    }
                }
                let b = e.encode(&l, &r);
                let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
                d.decode(b, &mut dl, &mut dr);
                assert_eq!(
                    e.stereo_mode(),
                    d.stereo_mode(),
                    "decoder lost track at group {g}"
                );
                if g % n == n - 1 {
                    seen[g / n] = e.stereo_mode();
                }
                inl.extend_from_slice(&l);
                inr.extend_from_slice(&r);
                outl.extend_from_slice(&dl);
                outr.extend_from_slice(&dr);
            }
            let (mut sig, mut err, mut silent) = (0f64, 0f64, 0f64);
            let ns = n * GROUP;
            for idx in 0..3 * ns - delay {
                let section = idx / ns;
                // Measure the second half of each section (after settling).
                if idx % ns < ns / 2 {
                    continue;
                }
                let (x, y) = (inl[idx] as f64, inr[idx] as f64);
                let (u, v) = (outl[idx + delay] as f64, outr[idx + delay] as f64);
                sig += x * x + y * y;
                err += (x - u).powi(2) + (y - v).powi(2);
                if section == 0 {
                    silent += v * v;
                } else if section == 2 {
                    silent += u * u;
                }
            }
            (
                10.0 * (sig / err).log10(),
                10.0 * (silent / sig).log10(),
                e.stereo_switches(),
                seen[0],
                seen[1],
                seen[2],
            )
        }
        let (snr_a, bleed_a, sw, m0, m1, m2) = run(presets::SB384AS);
        let (snr_f, bleed_f, _, _, _, _) = run(presets::SB384MS);
        assert_eq!(
            (m0, m1, m2),
            (
                StereoMode::LeftRight,
                StereoMode::MidSide,
                StereoMode::RightLeft
            )
        );
        assert!(sw <= 4, "too many switches: {sw}");
        assert!(snr_a > 10.0, "adaptive SNR {snr_a:.1} (fixed {snr_f:.1}, bleed {bleed_a:.1} vs {bleed_f:.1}, switches {sw})");
        assert!(
            snr_a > snr_f - 1.0,
            "adaptive {snr_a:.1} vs fixed {snr_f:.1}"
        );
        assert!(
            bleed_a < bleed_f - 10.0,
            "silent-ear bleed: adaptive {bleed_a:.1} dB vs fixed {bleed_f:.1} dB"
        );
    }

    /// Switching the domain and switching back leaves the linear state
    /// (histories, filter banks) where it was.
    #[test]
    fn switch_mode_round_trip_is_identity_on_linear_state() {
        let cfg = presets::SB384AS;
        let mut c = SubbandAdpcm::new(cfg);
        let mut ph = 0f32;
        for _ in 0..500 {
            let mut l = [0i32; GROUP];
            let mut r = [0i32; GROUP];
            for i in 0..GROUP {
                ph += 0.07;
                l[i] = (((ph % 2.0) - 1.0) * 0.3 * FULL_SCALE as f32) as i32;
                r[i] = (((ph * 1.3 % 2.0) - 1.0) * 0.2 * FULL_SCALE as f32) as i32;
            }
            c.encode(&l, &r);
        }
        let before: [f32; 8] = core::array::from_fn(|k| {
            if k < 4 {
                c.a.bands[k].last()
            } else {
                c.b.bands[k - 4].last()
            }
        });
        let mode = c.stereo_mode();
        c.switch_mode(StereoMode::RightLeft);
        c.switch_mode(StereoMode::LeftRight);
        c.switch_mode(mode);
        let after: [f32; 8] = core::array::from_fn(|k| {
            if k < 4 {
                c.a.bands[k].last()
            } else {
                c.b.bands[k - 4].last()
            }
        });
        for k in 0..8 {
            assert!(
                (before[k] - after[k]).abs() < 1e-6,
                "band {k}: {} vs {}",
                before[k],
                after[k]
            );
        }
    }

    #[test]
    fn encoder_output_width_matches_config_and_decoder_tracks() {
        for (_, cfg) in presets::ALL.iter().chain(presets::LAB.iter()).chain(presets::HQ.iter()).copied() {
            let mut e = SubbandAdpcm::new(cfg);
            let mut d = SubbandAdpcm::new(cfg);
            let mut ph = 0f32;
            for _ in 0..3000 {
                let mut l = [0i32; GROUP];
                let mut r = [0i32; GROUP];
                for i in 0..GROUP {
                    ph += 0.05;
                    // crude two-tone: triangle-ish
                    let t = (ph % 2.0) - 1.0;
                    l[i] = (t * 0.4 * FULL_SCALE as f32) as i32;
                    r[i] = (t * -0.3 * FULL_SCALE as f32) as i32;
                }
                let b = e.encode(&l, &r);
                assert_eq!(b.len as u32, cfg.bits_per_group());
                let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
                d.decode(b, &mut dl, &mut dr);
                for i in 0..GROUP {
                    // 0.4 FS in must not blow up to clipping out.
                    assert!(
                        dl[i].abs() < FULL_SCALE * 9 / 10 && dr[i].abs() < FULL_SCALE * 9 / 10,
                        "clipping in {cfg:?}"
                    );
                }
            }
        }
    }
}
