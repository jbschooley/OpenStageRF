// SPDX-License-Identifier: AGPL-3.0-or-later
//! The high-rate lab presets' fixed-point codec ([`crate::sbadpcm::presets::HQ`], 2026-10-14):
//! `fx.rs` built a second time, with quantiser tables for bands up to 10 bits and groups over
//! 64 bits.  A second build of the same source rather than a generic parameter, so the shipping
//! codec ([`crate::fx`]) compiles to exactly the code it did; behind the `hq` cargo feature (and
//! in this crate's tests). Experimental board builds opt in explicitly.
//!
//! Used by `high_quality` (family 16: `sb528hq` / `sb264hqm`) and
//! `max_quality` (family 18: `sb768rs_m168` / `sb360maxm`) in host transport
//! tests and the opt-in Teensy HQ build. Both need it at both ends; board
//! timing and listening qualification remain pending.
//! `sb804rs_m168` remains lab-only: its 67-bit groups exceed the transport's
//! 64-bit group packing.

/// 512 levels a sign: bands up to 10 bits.  10 is also the arithmetic's limit: the quantiser
/// range `levels · step` must stay below 2^31 with the step at its ceiling (2^-2 of full
/// scale, 2^21 sample units).
const FX_MAX_LEVELS: usize = 512;

/// [`crate::fx`] with 10-bit tables (a codec's state 55.8 KB against 18.9 KB on a 64-bit host).
#[allow(clippy::duplicate_mod)] // the point: the same source, a second build
#[path = "fx.rs"]
pub mod fx;

#[cfg(test)]
mod tests {
    use crate::sbadpcm::presets;
    use crate::{Decoder, Encoder, GROUP};

    /// Enabling HQ also changes Standard/Clear's shaped engine. Their emitted
    /// bits and decoded samples must remain identical to the eight-bit build.
    #[test]
    fn shaped_standard_and_clear_keep_their_bitstreams() {
        for cfg in [presets::SB372HF_A_NSC, presets::SB372HF_C_NSC] {
            let mut old = crate::fx::SubbandAdpcmNsFx::new(cfg);
            let mut wide = super::fx::SubbandAdpcmNsFx::new(cfg);
            let mut d1 = crate::fx::SubbandAdpcmFx::new(cfg);
            let mut d2 = super::fx::SubbandAdpcmFx::new(cfg);
            for g in 0..2048u32 {
                if g % 4 == 0 {
                    let (a, b) = (old.resync_field(g / 4), wide.resync_field(g / 4));
                    assert_eq!(a, b);
                    d1.apply_resync(g / 4, a); d2.apply_resync(g / 4, b);
                    d1.apply_side_info(old.side_info()); d2.apply_side_info(wide.side_info());
                }
                let left = core::array::from_fn(|i| ((g as i32 * 4 + i as i32) % 97 - 48) * 90_000);
                let right = left.map(|v| if g % 800 < 400 { v / 3 } else { -v });
                let (a, b) = (old.encode(&left, &right), wide.encode(&left, &right));
                assert_eq!(a, b, "group {g}");
                let (mut x, mut y, mut z, mut w) = ([0; GROUP], [0; GROUP], [0; GROUP], [0; GROUP]);
                d1.decode(a, &mut x, &mut y); d2.decode(b, &mut z, &mut w);
                assert_eq!((x, y), (z, w), "group {g}");
            }
        }
    }

    /// The two builds are one codec: on every shipping preset the 10-bit build sends the same
    /// bits and decodes the same samples as the shipping one.
    #[test]
    fn same_codec_as_the_shipping_build() {
        for (name, cfg) in presets::ALL {
            let (mut e1, mut d1) = (crate::fx::SubbandAdpcmFx::new(cfg), crate::fx::SubbandAdpcmFx::new(cfg));
            let (mut e2, mut d2) = (super::fx::SubbandAdpcmFx::new(cfg), super::fx::SubbandAdpcmFx::new(cfg));
            let mut seed = 0x9e37_79b9u32;
            for g in 0..6000u32 {
                if g % 4 == 0 {
                    let (f1, f2) = (e1.resync_field(g / 4), e2.resync_field(g / 4));
                    assert_eq!(f1, f2, "{name} group {g}");
                    d1.apply_resync(g / 4, f1);
                    d2.apply_resync(g / 4, f2);
                    d1.apply_side_info(e1.side_info());
                    d2.apply_side_info(e2.side_info());
                }
                let (mut l, mut r) = ([0i32; GROUP], [0i32; GROUP]);
                for i in 0..GROUP {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    let n = (seed as i32) >> (9 + (g / 1500) * 3);
                    let t = ((g as i32 * 4 + i as i32) % 97 - 48) * 60_000;
                    (l[i], r[i]) = if (g / 750) % 2 == 0 { (t + n, n) } else { (n, t - n) };
                }
                let (b1, b2) = (e1.encode(&l, &r), e2.encode(&l, &r));
                assert_eq!(b1, b2, "{name} group {g}");
                let (mut a1, mut c1, mut a2, mut c2) = ([0; GROUP], [0; GROUP], [0; GROUP], [0; GROUP]);
                d1.decode(b1, &mut a1, &mut c1);
                d2.decode(b2, &mut a2, &mut c2);
                assert_eq!((a1, c1), (a2, c2), "{name} group {g}");
            }
        }
    }
}
