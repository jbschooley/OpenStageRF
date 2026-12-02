// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
// Index loops over fixed-size sample/band arrays read better than iterator
// chains in this DSP code, and the filter tables carry the precision they
// were designed with.
#![allow(
    clippy::needless_range_loop,
    clippy::excessive_precision,
    clippy::len_without_is_empty
)]

//! Low-latency audio codecs for the wireless audio link.
//!
//! Every codec here works on a **group**: [`GROUP`] samples per channel
//! (4 samples, 83 µs at 48 kHz), and emits a **fixed** number of bits per
//! group.  There is no frame, no bit reservoir, no lookahead, and no
//! adaptation that spans groups other than the backward-adaptive state
//! that ADPCM-family codecs carry (which the decoder tracks from the
//! bitstream alone).  That is what lets the transport put a group's bits
//! on air the moment the codec produces them; see `PLATFORM_PLAN.md`
//! §4.6.
//!
//! Sample format: `i32`, 24-bit full scale (±`FULL_SCALE`).  Callers
//! feeding 16-bit audio shift left by 8.
//!
//! Codecs:
//!
//! | name          | bits/group | kb/s stereo | delay (samples) | notes |
//! |---------------|-----------:|------------:|----------------:|-------|
//! | [`pcm::Pcm16`]         | 128 |  1536 | 0 | bench reference only; does not fit a 1 Mb/s radio |
//! | [`pcm::PcmLink`]       | 128 |  1536 | 0 | the `pcm` link mode (one stereo mix per ~2 Mb/s carrier) |
//! | [`mulaw::MuLaw`]       |  64 |   768 | 0 | 8-bit log, ~38 dB SNR, signal-tracking noise floor |
//! | [`ima::ImaAdpcm`]      |  32 |   384 | 0 | bring-up codec, ~50 dB SNR |
//! | [`sbadpcm::SubbandAdpcm`] | 21–48 | 252–576 | 3·(N−2) | 4-band QMF + per-band ADPCM, fixed allocation, adaptive M/S–L/R stereo; `sb384as` is the default |
//! | [`fullband::FullbandAdpcm`] | 32–40 | 384–480 | 0 | the same band coder on the full-band signal: lowest latency, no filter bank |
//!
//! Floating point is used in the sub-band codec.  The RP2350 has an FPU;
//! a fixed-point port is a later optimisation, not a design change.

pub mod adpcm;
pub mod fullband;
/// Integer build of `sbadpcm` for the RP2350; same presets, own bit-exact pair.
pub mod fx;
/// `fx`'s quantiser table capacity: bands up to 8 bits, every shipping preset.
const FX_MAX_LEVELS: usize = 128;
#[cfg(any(test, feature = "hq"))]
pub mod hq;
#[cfg(test)]
mod fx_direct_ref;
#[cfg(test)]
mod fx_subband_ref;
pub mod ima;
pub mod mulaw;
pub mod pcm;
pub mod qmf;
pub mod sbadpcm;
pub mod twoband;

/// Samples per channel per group.
pub const GROUP: usize = 4;
/// Sample rate every codec assumes.
pub const SAMPLE_RATE: u32 = 48_000;
/// Groups per second at [`SAMPLE_RATE`].
pub const GROUPS_PER_SECOND: u32 = SAMPLE_RATE / GROUP as u32;
/// Full-scale magnitude of a sample (24-bit).
pub const FULL_SCALE: i32 = 1 << 23;

/// One channel's worth of one group.
pub type Group = [i32; GROUP];

/// The bits one codec emits for one group.  MSB-first, `len` ≤ 128.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupBits {
    pub bits: u128,
    pub len: u8,
}

impl GroupBits {
    pub const EMPTY: GroupBits = GroupBits { bits: 0, len: 0 };
}

/// Append `n` bits (from the low end of `v`) to `w`, MSB-first.
#[inline]
pub fn push_bits(w: &mut GroupBits, v: u32, n: u8) {
    debug_assert!(n <= 32 && (w.len as u32 + n as u32) <= 128);
    let mask = if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
    w.bits = (w.bits << n) | (v & mask) as u128;
    w.len += n;
}

/// Reader that pops fields from a [`GroupBits`] in the order they were pushed.
pub struct BitReader {
    bits: u128,
    remaining: u8,
}

impl BitReader {
    pub fn new(b: GroupBits) -> Self {
        BitReader {
            bits: b.bits,
            remaining: b.len,
        }
    }
    /// Pop `n` bits.  Missing bits (a short group) read as zero.
    #[inline]
    pub fn pop(&mut self, n: u8) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.remaining < n {
            self.remaining = 0;
            return 0;
        }
        self.remaining -= n;
        let v = self.bits >> self.remaining;
        let mask = if n == 32 {
            u128::from(u32::MAX)
        } else {
            (1u128 << n) - 1
        };
        (v & mask) as u32
    }
}

/// Encoder side of a codec.
pub trait Encoder {
    /// Bits emitted per group.  Constant for the life of the encoder.
    fn bits_per_group(&self) -> u32;
    /// End-to-end algorithmic delay of encoder + matching decoder, in
    /// samples, excluding the group itself.
    fn algorithmic_delay(&self) -> u32;
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits;
    fn reset(&mut self);
    /// Audio channels this codec carries: 2 (stereo) or 1.  A mono codec
    /// encodes `left` only and its decoder writes the same signal to both
    /// outputs; whatever feeds it decides what "left" is (a mono feed, or
    /// one side of a stereo one).
    fn channels(&self) -> u8 {
        2
    }
    /// Backward-adaptive state the decoder must share to decode the *next*
    /// group (e.g. the stereo domain of [`sbadpcm::SubbandAdpcm`]).  Both
    /// ends derive it from the decoded signal, so it costs no bits in the
    /// codec stream; the transport carries it in the frame header so a
    /// decoder that lost groups re-synchronises.  Zero when unused.
    fn side_info(&self) -> u8 {
        0
    }
    /// Bits of the per-block resync field (0 = none): one band's quantised log2 step size,
    /// the band chosen by the block's period (see [`resync_band`]), so a decoder that lost
    /// blocks gets its step sizes back within a cycle of bands instead of waiting for its
    /// leaks (the step sizes are what a decoder is wrong about after a loss: restoring them
    /// took 11-16 dB off the error in the 11 ms after the return, codec lab 2026-09-30).
    fn resync_bits(&self) -> u8 {
        0
    }
    /// The resync field for the block of `period`, taken before the block's groups are
    /// encoded.  The encoder sets its own step for that band to what the field says (as the
    /// decoder does on receiving it), so both ends stay bit-exact: call it once per block.
    fn resync_field(&mut self, _period: u32) -> u32 {
        0
    }
}

/// log2 step resolution of a resync field: half a step of log2 (Q16).
pub const RESYNC_STEP_Q16: i32 = 1 << 15;

/// Which band (0..bands: channel A's four, then channel B's) a block's resync field carries.
pub const fn resync_band(period: u32, bands: u32) -> usize {
    (period % bands) as usize
}

/// A log2 step (Q16) as a resync field of `bits` bits above `floor` (Q16).
pub fn resync_quantize(log_step: i32, floor: i32, bits: u8) -> u32 {
    let q = (log_step - floor + RESYNC_STEP_Q16 / 2) / RESYNC_STEP_Q16;
    q.clamp(0, (1 << bits) - 1) as u32
}

/// A resync field back to a log2 step (Q16).
pub fn resync_dequantize(field: u32, floor: i32) -> i32 {
    floor + field as i32 * RESYNC_STEP_Q16
}

/// Decoder side of a codec.
pub trait Decoder {
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group);
    /// Produce output for a group that never arrived.  Keeps the codec
    /// state coherent enough that the next good group decodes.  The sub-band
    /// codecs output silence and leave their state as it was (the output
    /// concealment, `osrf_audio::plc`, makes what is heard).
    fn conceal(&mut self, left: &mut Group, right: &mut Group);
    fn reset(&mut self);
    /// Apply the encoder's [`Encoder::side_info`] for the group about to be
    /// decoded.  A decoder that has tracked correctly finds it a no-op.
    fn apply_side_info(&mut self, _info: u8) {}
    /// A block's resync field (see [`Encoder::resync_field`]), before its groups are
    /// decoded.  Applied in every block that carries one (2026-10-11; until then only once
    /// per band after a concealment): the encoder set the same step when it sent it.
    fn apply_resync(&mut self, _period: u32, _field: u32) {}
    /// After a block's groups: the samples (bit s = sample s of the block, both channels) whose
    /// protected bits failed their check (the `pcm` link mode, a codeword that could not be
    /// corrected).  The transport fills them in the output (`osrf_audio::conceal_samples`); a
    /// codec has nothing to do (the default).  A recorder of the calls (`osrf_audio::DecodeJob`)
    /// keeps the mask so its replay fills the same samples.
    fn erase_samples(&mut self, _mask: u16) {}
}

/// Bit rate in kb/s for a given bits-per-group figure.
pub fn kbps(bits_per_group: u32) -> f32 {
    bits_per_group as f32 * GROUPS_PER_SECOND as f32 / 1000.0
}

/// Simple hold-and-decay concealment shared by the sample-domain codecs.
#[derive(Clone, Copy, Default)]
pub struct HoldConceal {
    last_l: Group,
    last_r: Group,
}

impl HoldConceal {
    pub const fn new() -> Self {
        HoldConceal {
            last_l: [0; GROUP],
            last_r: [0; GROUP],
        }
    }
    pub fn remember(&mut self, l: &Group, r: &Group) {
        self.last_l = *l;
        self.last_r = *r;
    }
    /// Repeat the last group at −3 dB; successive calls decay further.
    pub fn fill(&mut self, l: &mut Group, r: &mut Group) {
        for i in 0..GROUP {
            self.last_l[i] = self.last_l[i] * 45 / 64;
            self.last_r[i] = self.last_r[i] * 45 / 64;
        }
        *l = self.last_l;
        *r = self.last_r;
    }
    pub fn reset(&mut self) {
        *self = HoldConceal::new();
    }
}

#[inline]
pub(crate) fn clamp24(v: i32) -> i32 {
    v.clamp(-FULL_SCALE, FULL_SCALE - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_round_trip() {
        let mut w = GroupBits::EMPTY;
        push_bits(&mut w, 0b101, 3);
        push_bits(&mut w, 0xffff_ffff, 32);
        push_bits(&mut w, 0, 1);
        push_bits(&mut w, 0x2a, 6);
        assert_eq!(w.len, 42);
        let mut r = BitReader::new(w);
        assert_eq!(r.pop(3), 0b101);
        assert_eq!(r.pop(32), 0xffff_ffff);
        assert_eq!(r.pop(1), 0);
        assert_eq!(r.pop(6), 0x2a);
        assert_eq!(r.pop(4), 0, "reading past the end yields zeros");
    }

    #[test]
    fn kbps_of_known_rates() {
        assert_eq!(kbps(128), 1536.0);
        assert_eq!(kbps(32), 384.0);
        assert_eq!(kbps(27), 324.0);
    }
}
