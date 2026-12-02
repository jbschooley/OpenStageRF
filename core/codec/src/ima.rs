// SPDX-License-Identifier: AGPL-3.0-or-later
//! IMA ADPCM, 4 bits per sample: 384 kb/s stereo, zero delay.  The bring-up
//! codec: a hundred lines, frameless, backward adaptive, and it already
//! fits the radio budget.  Quality is ~50 dB SNR with a signal-independent
//! noise floor, audible on quiet passages.

use crate::{
    clamp24, push_bits, BitReader, Decoder, Encoder, Group, GroupBits, HoldConceal, GROUP,
};

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const INDEX_TABLE: [i8; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

#[derive(Clone, Copy, Default)]
pub struct ImaState {
    predictor: i32, // 16-bit domain
    index: i32,
    /// Per-sample predictor leak in 1/65536 units (0 = standard IMA).  A
    /// leak makes a decoder that missed groups converge back: standard IMA
    /// keeps any predictor offset forever.  65536 − 32 ≈ 0.9995, a ~4 Hz
    /// high-pass on the reconstruction; 65536 − 256 ≈ 0.996 is ~30 Hz and
    /// heals a lost group in ~5 ms, which is what a lowest-latency mode needs.
    leak: i32,
}

impl ImaState {
    pub fn leaky() -> Self {
        ImaState {
            predictor: 0,
            index: 0,
            leak: 256,
        }
    }

    /// Encode one 16-bit sample, returning the 4-bit code and updating state.
    pub fn encode(&mut self, sample16: i32) -> u8 {
        let step = STEP_TABLE[self.index as usize];
        let mut diff = sample16 - self.predictor;
        let sign = if diff < 0 {
            diff = -diff;
            8u8
        } else {
            0
        };
        let mut code = 0u8;
        let mut delta = step >> 3;
        let mut s = step;
        for bit in [4u8, 2, 1] {
            if diff >= s {
                code |= bit;
                diff -= s;
                delta += s;
            }
            s >>= 1;
        }
        let code = code | sign;
        self.apply(code, delta);
        code
    }

    /// Decode one 4-bit code to a 16-bit sample.
    pub fn decode(&mut self, code: u8) -> i32 {
        let step = STEP_TABLE[self.index as usize];
        let mut delta = step >> 3;
        if code & 4 != 0 {
            delta += step;
        }
        if code & 2 != 0 {
            delta += step >> 1;
        }
        if code & 1 != 0 {
            delta += step >> 2;
        }
        self.apply(code, delta);
        self.predictor
    }

    fn apply(&mut self, code: u8, delta: i32) {
        if code & 8 != 0 {
            self.predictor -= delta;
        } else {
            self.predictor += delta;
        }
        if self.leak != 0 {
            self.predictor -= (self.predictor * self.leak) >> 16;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.index = (self.index + INDEX_TABLE[(code & 7) as usize] as i32).clamp(0, 88);
    }
}

#[derive(Default)]
pub struct ImaAdpcm {
    l: ImaState,
    r: ImaState,
    conceal: HoldConceal,
    leaky: bool,
}

impl ImaAdpcm {
    pub fn new() -> Self {
        Self::default()
    }
    /// IMA with a predictor leak so lost groups heal (not bit-compatible with standard IMA).
    pub fn leaky() -> Self {
        ImaAdpcm {
            l: ImaState::leaky(),
            r: ImaState::leaky(),
            conceal: HoldConceal::new(),
            leaky: true,
        }
    }
    fn fresh(&self) -> ImaState {
        if self.leaky {
            ImaState::leaky()
        } else {
            ImaState::default()
        }
    }
}

impl Encoder for ImaAdpcm {
    fn bits_per_group(&self) -> u32 {
        (GROUP * 2 * 4) as u32
    }
    fn algorithmic_delay(&self) -> u32 {
        0
    }
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        let mut w = GroupBits::EMPTY;
        for i in 0..GROUP {
            push_bits(&mut w, self.l.encode(clamp24(left[i]) >> 8) as u32, 4);
            push_bits(&mut w, self.r.encode(clamp24(right[i]) >> 8) as u32, 4);
        }
        w
    }
    fn reset(&mut self) {
        self.l = self.fresh();
        self.r = self.fresh();
    }
}

impl Decoder for ImaAdpcm {
    fn decode(&mut self, bits: GroupBits, left: &mut Group, right: &mut Group) {
        let mut rd = BitReader::new(bits);
        for i in 0..GROUP {
            left[i] = self.l.decode(rd.pop(4) as u8) << 8;
            right[i] = self.r.decode(rd.pop(4) as u8) << 8;
        }
        self.conceal.remember(left, right);
    }
    fn conceal(&mut self, left: &mut Group, right: &mut Group) {
        // Hold the output; leave predictor/index alone so the next good
        // group lands near the right place.  A mismatch with the encoder
        // decays because the step index re-tracks within a few groups.
        self.conceal.fill(left, right);
    }
    fn reset(&mut self) {
        self.l = self.fresh();
        self.r = self.fresh();
        self.conceal.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FULL_SCALE;

    #[test]
    fn sine_round_trip_snr_is_reasonable() {
        // 1 kHz at −6 dBFS, one second.
        let mut enc = ImaAdpcm::new();
        let mut dec = ImaAdpcm::new();
        let mut sig = 0f64;
        let mut err = 0f64;
        let mut ph = 0f64;
        for _ in 0..12_000 {
            let mut l = [0i32; GROUP];
            let mut r = [0i32; GROUP];
            for i in 0..GROUP {
                let v = (libm_sin(ph) * 0.5 * FULL_SCALE as f64) as i32;
                ph += core::f64::consts::TAU * 1000.0 / 48_000.0;
                l[i] = v;
                r[i] = -v;
            }
            let b = enc.encode(&l, &r);
            assert_eq!(b.len, 32);
            let (mut dl, mut dr) = ([0; GROUP], [0; GROUP]);
            dec.decode(b, &mut dl, &mut dr);
            for i in 0..GROUP {
                let x = l[i] as f64;
                sig += x * x;
                let e = x - dl[i] as f64;
                err += e * e;
            }
        }
        let snr = 10.0 * libm_log10(sig / err);
        assert!(
            snr > 35.0,
            "IMA SNR on a sine should exceed 35 dB, got {snr:.1}"
        );
    }

    // Tiny libm stand-ins so the test stays no_std-clean.
    fn libm_sin(x: f64) -> f64 {
        // Reduce to [-pi, pi] then Taylor to 11th order; ample for a test.
        let mut x = x % core::f64::consts::TAU;
        if x > core::f64::consts::PI {
            x -= core::f64::consts::TAU;
        }
        let x2 = x * x;
        x * (1.0
            - x2 / 6.0
                * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0)))))
    }
    fn libm_log10(v: f64) -> f64 {
        // log10 via repeated halving; good to ~1e-6 for a test assertion.
        let mut v = v;
        let mut e = 0f64;
        while v >= 10.0 {
            v /= 10.0;
            e += 1.0;
        }
        while v < 1.0 {
            v *= 10.0;
            e -= 1.0;
        }
        // ln(v) for v in [1,10) by series on (v-1)/(v+1)
        let t = (v - 1.0) / (v + 1.0);
        let t2 = t * t;
        let mut term = t;
        let mut ln = 0.0;
        for k in 0..40 {
            ln += term / (2 * k + 1) as f64;
            term *= t2;
        }
        ln *= 2.0;
        e + ln / core::f64::consts::LN_10
    }
}
