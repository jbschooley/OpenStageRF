// SPDX-License-Identifier: AGPL-3.0-or-later
//! G.711 µ-law, 8 bits per sample: 768 kb/s stereo, zero delay.  The
//! quantisation noise scales with the signal (about 38 dB below it), so
//! quiet passages stay clean where fixed-step ADPCM does not.  Table-free
//! segment/mantissa implementation on 14-bit input.

use crate::{
    clamp24, push_bits, BitReader, Decoder, Encoder, Group, GroupBits, HoldConceal, GROUP,
};

const BIAS: i32 = 0x84;
const CLIP: i32 = 32635;

/// Encode one 16-bit sample to a µ-law byte (standard G.711 layout, inverted).
pub fn encode_sample(pcm16: i32) -> u8 {
    let mut s = pcm16;
    let sign = if s < 0 {
        s = -s;
        0x80u8
    } else {
        0
    };
    if s > CLIP {
        s = CLIP;
    }
    s += BIAS;
    // Segment = position of the highest set bit above bit 7.
    let mut seg = 0u8;
    let mut t = s >> 8;
    while t > 0 && seg < 7 {
        seg += 1;
        t >>= 1;
    }
    let mantissa = ((s >> (seg + 3)) & 0x0f) as u8;
    !(sign | (seg << 4) | mantissa)
}

/// Decode a µ-law byte to a 16-bit sample.
pub fn decode_sample(byte: u8) -> i32 {
    let u = !byte;
    let sign = u & 0x80;
    let seg = ((u >> 4) & 0x07) as i32;
    let mantissa = (u & 0x0f) as i32;
    let mut s = ((mantissa << 3) + BIAS) << seg;
    s -= BIAS;
    if sign != 0 {
        -s
    } else {
        s
    }
}

#[derive(Default)]
pub struct MuLaw {
    conceal: HoldConceal,
}

impl MuLaw {
    pub const fn new() -> Self {
        MuLaw {
            conceal: HoldConceal::new(),
        }
    }
}

impl Encoder for MuLaw {
    fn bits_per_group(&self) -> u32 {
        (GROUP * 2 * 8) as u32
    }
    fn algorithmic_delay(&self) -> u32 {
        0
    }
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        let mut w = GroupBits::EMPTY;
        for i in 0..GROUP {
            push_bits(&mut w, encode_sample(clamp24(left[i]) >> 8) as u32, 8);
            push_bits(&mut w, encode_sample(clamp24(right[i]) >> 8) as u32, 8);
        }
        w
    }
    fn reset(&mut self) {}
}

impl Decoder for MuLaw {
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        let mut r = BitReader::new(bits);
        for i in 0..GROUP {
            left[i] = decode_sample(r.pop(8) as u8) << 8;
            right[i] = decode_sample(r.pop(8) as u8) << 8;
        }
        self.conceal.remember(left, right);
    }
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        self.conceal.fill(left, right);
    }
    fn reset(&mut self) {
        self.conceal.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_values_and_monotonic() {
        assert_eq!(encode_sample(0), 0xff);
        assert_eq!(decode_sample(0xff), 0);
        assert_eq!(decode_sample(0x80), 32124); // largest positive code
        let mut last = i32::MIN;
        for s in (-32768..32768).step_by(97) {
            let d = decode_sample(encode_sample(s));
            assert!(d >= last, "decode must be monotonic in input");
            last = d;
            // Relative error bounded by the 4-bit mantissa (~3 %) plus the bias.
            let err = (d - s).abs();
            assert!(err <= s.abs() / 16 + 33, "s={s} d={d}");
        }
    }
}
