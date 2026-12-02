// SPDX-License-Identifier: AGPL-3.0-or-later
//! 16-bit PCM passthrough.  Bench reference: 1536 kb/s stereo, zero delay.
//! It does not fit the Si4463's 1 Mb/s and exists so every other codec can
//! be A/B'd against "no codec" through the same pipeline.

use crate::{
    clamp24, push_bits, BitReader, Decoder, Encoder, Group, GroupBits, HoldConceal, GROUP,
};

#[derive(Default)]
pub struct Pcm16 {
    conceal: HoldConceal,
}

impl Pcm16 {
    pub const fn new() -> Self {
        Pcm16 {
            conceal: HoldConceal::new(),
        }
    }
}

impl Encoder for Pcm16 {
    fn bits_per_group(&self) -> u32 {
        (GROUP * 2 * 16) as u32
    }
    fn algorithmic_delay(&self) -> u32 {
        0
    }
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        let mut w = GroupBits::EMPTY;
        for i in 0..GROUP {
            push_bits(&mut w, ((clamp24(left[i]) >> 8) as i16) as u16 as u32, 16);
            push_bits(&mut w, ((clamp24(right[i]) >> 8) as i16) as u16 as u32, 16);
        }
        w
    }
    fn reset(&mut self) {}
}

impl Decoder for Pcm16 {
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        let mut r = BitReader::new(bits);
        for i in 0..GROUP {
            left[i] = (r.pop(16) as u16 as i16 as i32) << 8;
            right[i] = (r.pop(16) as u16 as i16 as i32) << 8;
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

/// The `pcm` link mode's codec (`docs/link/pcm_mode.md`): 16-bit PCM, no state, no delay.  A
/// group is each sample's 16-bit two's-complement code, MSB first, left then right sample by
/// sample (as [`Pcm16`]); a mono codec carries `left` only and decodes it to both outputs.  The
/// transport protects the top [`PcmConfig::protected_msbs`] bits of every code; the rest pass
/// as they come.  A lost group decodes to silence and moves nothing (the output concealment,
/// `osrf_audio::plc`, makes what is heard; a sample whose top bits failed their check is
/// filled by the transport, `osrf_audio::conceal_samples`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmConfig {
    /// 2 (stereo) or 1.
    pub channels: u8,
    /// Top bits of each 16-bit code under the link's error correction.
    pub protected_msbs: u8,
}

impl PcmConfig {
    pub const fn bits_per_group(&self) -> u32 {
        16 * GROUP as u32 * self.channels as u32
    }
}

pub mod presets {
    use super::PcmConfig;
    /// The `pcm` link mode's stereo codec: 1536 kb/s, the top 10 bits of every sample protected.
    pub const PCM16: PcmConfig = PcmConfig {
        channels: 2,
        protected_msbs: 10,
    };
    /// Its mono codec (768 kb/s); no carrier layout offers it yet.
    pub const PCM16M: PcmConfig = PcmConfig {
        channels: 1,
        protected_msbs: 10,
    };
    pub const ALL: [(&str, &PcmConfig); 2] = [("pcm16", &PCM16), ("pcm16m", &PCM16M)];
}

#[derive(Clone, Copy, Debug)]
pub struct PcmLink {
    cfg: PcmConfig,
}

impl PcmLink {
    pub const fn new(cfg: PcmConfig) -> Self {
        PcmLink { cfg }
    }
    pub const fn config(&self) -> &PcmConfig {
        &self.cfg
    }
}

impl Encoder for PcmLink {
    fn bits_per_group(&self) -> u32 {
        self.cfg.bits_per_group()
    }
    fn algorithmic_delay(&self) -> u32 {
        0
    }
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        let mut w = GroupBits::EMPTY;
        for i in 0..GROUP {
            push_bits(&mut w, ((clamp24(left[i]) >> 8) as i16) as u16 as u32, 16);
            if self.cfg.channels == 2 {
                push_bits(&mut w, ((clamp24(right[i]) >> 8) as i16) as u16 as u32, 16);
            }
        }
        w
    }
    fn reset(&mut self) {}
    fn channels(&self) -> u8 {
        self.cfg.channels
    }
}

impl Decoder for PcmLink {
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        let mut r = BitReader::new(bits);
        for i in 0..GROUP {
            left[i] = (r.pop(16) as u16 as i16 as i32) << 8;
            right[i] = if self.cfg.channels == 2 {
                (r.pop(16) as u16 as i16 as i32) << 8
            } else {
                left[i]
            };
        }
    }
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        *left = [0; GROUP];
        *right = [0; GROUP];
    }
    fn reset(&mut self) {}
}

/// No state to save: a pipelined pack's redo of a block decodes it again from nothing.
impl crate::fx::DecoderSnapshot for PcmLink {
    type State = ();
    fn save_decoder(&self) {}
    fn save_decoder_into(&self, _s: &mut ()) {}
    fn restore_decoder(&mut self, _s: &()) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_link_round_trip_and_silent_conceal() {
        let l: Group = [0, 1 << 8, -(1 << 8), (1 << 23) - 256];
        let r: Group = [-(1 << 23), 12345 << 8, -(777 << 8), 0];
        let mut s = PcmLink::new(presets::PCM16);
        let b = s.encode(&l, &r);
        assert_eq!(b.len, 128);
        // the same bits as the bench codec
        assert_eq!(b, Pcm16::new().encode(&l, &r));
        let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
        s.decode(b, &mut dl, &mut dr);
        assert_eq!((dl, dr), (l, r));
        s.conceal(&mut dl, &mut dr);
        assert_eq!((dl, dr), ([0; GROUP], [0; GROUP]));
        let mut m = PcmLink::new(presets::PCM16M);
        let b = m.encode(&l, &r);
        assert_eq!(b.len, 64);
        m.decode(b, &mut dl, &mut dr);
        assert_eq!((dl, dr), (l, l));
    }

    #[test]
    fn round_trip_is_exact_at_16_bits() {
        let mut c = Pcm16::new();
        let l: Group = [0, 1 << 8, -(1 << 8), (1 << 23) - 256];
        let r: Group = [-(1 << 23), 12345 << 8, -(777 << 8), 0];
        let b = c.encode(&l, &r);
        assert_eq!(b.len, 128);
        let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
        c.decode(b, &mut dl, &mut dr);
        assert_eq!(dl, l);
        assert_eq!(dr, r);
    }
}
