// SPDX-License-Identifier: AGPL-3.0-or-later
//! The bench's input: a deterministic programme the board and the host generate bit for
//! bit alike (integer arithmetic and a table the compiler builds), or a PCM excerpt.
//!
//! The synthetic programme cycles through eight 250 ms sections built to make the adaptive
//! stereo codec switch its domain at every boundary (a domain is chosen by which of side,
//! right or left carries the least energy): centred notes (mid/side), hard left (left/right),
//! hard right (right/left), wide stereo with two voices, digital silence, full-scale clicks,
//! a pan sweep and loud independent noise on both channels.  Notes are three partials with a
//! decaying envelope and a little noise, a new pitch every 125 ms.

use osrf_codec::{Group, GROUP};

/// Samples per section (250 ms).
pub const SECTION: u32 = 12_000;
/// Sections in one cycle of the programme.
pub const SECTIONS: u32 = 8;
/// Samples per note.
const NOTE: u32 = 6_000;
/// Where mix `m` starts in the programme, in samples: far enough apart that the mixes sit
/// in different sections at any time.
pub const MIX_OFFSET: u32 = 349_001;

const SIN_BITS: u32 = 10;
const SIN_LEN: usize = 1 << SIN_BITS;
/// One cycle of a sine, 24-bit full scale (Taylor series in the compiler, so host and board
/// share every value).
static SIN: [i32; SIN_LEN] = {
    let mut t = [0i32; SIN_LEN];
    let mut i = 0;
    while i < SIN_LEN {
        let mut x = i as f64 * 2.0 * core::f64::consts::PI / SIN_LEN as f64;
        if x > core::f64::consts::PI {
            x -= 2.0 * core::f64::consts::PI;
        }
        let x2 = x * x;
        let s = x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0 * (1.0 - x2 / 156.0))))));
        t[i] = (s * 8_388_607.0) as i32;
        i += 1;
    }
    t
};

/// An address in .rodata (where the build put the codec tables too).
pub fn rodata_probe() -> usize {
    SIN.as_ptr() as usize
}

fn sin(phase: u32) -> i32 {
    SIN[(phase >> (32 - SIN_BITS)) as usize]
}

/// Phase step per sample of `hz` at 48 kHz.
const fn step(hz: u32) -> u32 {
    (((hz as u64) << 32) / 48_000) as u32
}

/// A pentatonic scale over two octaves (Hz).
const SCALE: [u32; 8] = [220, 247, 277, 330, 370, 440, 494, 554];

/// A hash of the sample index: white noise, about ±2^23.
fn noise(n: u32, salt: u32) -> i32 {
    let mut x = n.wrapping_mul(0x9E37_79B9) ^ salt.wrapping_mul(0x85EB_CA6B) ^ 0x6A09_E667;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    x = x.wrapping_mul(0x297A_2D39);
    x ^= x >> 15;
    (x as i32) >> 8
}

/// A note voice at sample `n`: three partials under a decaying envelope, ~0.6 of full scale
/// at the onset, with noise 48 dB down.
fn voice(n: u32, salt: u32) -> i32 {
    let k = n / NOTE;
    let f = SCALE[(noise(k, salt ^ 0x51) as u32 >> 8) as usize % SCALE.len()];
    let p = n.wrapping_mul(step(f));
    let s = sin(p) as i64 + (sin(p.wrapping_mul(2)) as i64 >> 1) + (sin(p.wrapping_mul(3)) as i64 >> 2);
    // envelope (1 - t)^2, t the time into the note, Q15
    let rest = (NOTE - n % NOTE) as i64;
    let env = rest * rest * 32_768 / (NOTE as i64 * NOTE as i64);
    let v = s * env / 32_768 * 6 / 10 * 4 / 7;
    (v + (noise(n, salt) >> 8) as i64) as i32
}

/// Sample `n` of the synthetic programme, (left, right).
pub fn synth(n: u32) -> (i32, i32) {
    let section = (n / SECTION) % SECTIONS;
    let local = n % SECTION;
    match section {
        0 => {
            let v = voice(n, 0);
            (v, v)
        }
        1 => (voice(n, 1), 0),
        2 => (0, voice(n, 2)),
        3 => (voice(n, 3) + (noise(n, 31) >> 5), voice(n.wrapping_add(2_500), 4) + (noise(n, 32) >> 5)),
        4 => (0, 0),
        5 => {
            let v = if n % 480 < 2 {
                if (n / 480) % 2 == 0 { 7_900_000 } else { -7_900_000 }
            } else {
                noise(n, 5) >> 10
            };
            (v, v)
        }
        6 => {
            let v = voice(n, 6) as i64;
            ((v * (SECTION - local) as i64 / SECTION as i64) as i32, (v * local as i64 / SECTION as i64) as i32)
        }
        _ => (noise(n, 71) * 3 / 4, noise(n, 72) * 3 / 4),
    }
}

/// The bench's input.
#[derive(Clone, Copy)]
pub struct Program<'a> {
    /// A PCM excerpt (s16le, stereo interleaved, 48 kHz), looped; empty for the synthetic
    /// programme.
    pub pcm: &'a [u8],
}

impl Program<'_> {
    pub const SYNTH: Program<'static> = Program { pcm: &[] };

    /// Frames in the PCM excerpt (0 = synthetic).
    pub fn pcm_frames(&self) -> u32 {
        (self.pcm.len() / 4) as u32
    }

    /// Mix `mix`'s group number `group` (counted from the start of the run).
    pub fn group(&self, mix: u32, group: u32, l: &mut Group, r: &mut Group) {
        let base = group.wrapping_mul(GROUP as u32).wrapping_add(mix.wrapping_mul(MIX_OFFSET));
        let frames = self.pcm_frames();
        for i in 0..GROUP {
            let n = base.wrapping_add(i as u32);
            if frames == 0 {
                (l[i], r[i]) = synth(n);
            } else {
                let at = (n % frames) as usize * 4;
                let s = |k: usize| i16::from_le_bytes([self.pcm[at + k], self.pcm[at + k + 1]]) as i32 * 256;
                l[i] = s(0);
                r[i] = s(2);
            }
        }
    }

    /// Which synthetic section mix `mix`'s group `group` starts in.
    pub fn section(&self, mix: u32, group: u32) -> u32 {
        let n = group.wrapping_mul(GROUP as u32).wrapping_add(mix.wrapping_mul(MIX_OFFSET));
        (n / SECTION) % SECTIONS
    }
}
