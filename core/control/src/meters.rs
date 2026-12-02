// SPDX-License-Identifier: AGPL-3.0-or-later
//! The binary meter frame (API.md §4, C8).
//!
//! ```text
//! 0  u8   0x4D 'M'
//! 1  u8   version 1
//! 2  u16  sequence (LE)
//! 4  u16  topo, low 16 bits
//! 6  u8   n_in    input meters, in the order of `inputs[]`
//! 7  u8   n_mix   mix channel meters: per mix on air in id order, L,R or mono
//! 8  u8   n_aux   reserved, 0
//! 9  u8   flags   0
//! 10 ..   (peak, rms) x n_in, (peak, rms) x n_mix, aux x n_aux
//! ```
//! Level code: `round(2 * (dBFS + 127.5))` clamped to 0..255 (255 = 0 dBFS,
//! 0.5 dB a step, 0 = silence).

use crate::*;

pub const MAGIC: u8 = 0x4D;
pub const VERSION: u8 = 1;
pub const HEADER: usize = 10;
/// Most mix channels: every mix stereo.
pub const MAX_MIX_CHANNELS: usize = 2 * MAX_MIXES;
/// Largest frame: the whole input space and every mix stereo.
pub const MAX_FRAME: usize = HEADER + 2 * (MAX_INPUTS + MAX_MIX_CHANNELS);

/// dBFS to the level code.
pub fn code(dbfs: f32) -> u8 {
    if !(dbfs > -127.5) {
        return 0;
    }
    let v = 2.0 * (dbfs + 127.5) + 0.5;
    if v >= 255.0 {
        255
    } else {
        v as u8
    }
}

/// Level code to dBFS (`None` for silence).
pub fn dbfs(code: u8) -> Option<f32> {
    if code == 0 {
        None
    } else {
        Some(code as f32 / 2.0 - 127.5)
    }
}

/// The mixes on air in meter order, with their channel counts.
pub fn mix_channels(st: &State) -> impl Iterator<Item = (usize, u8)> + '_ {
    (0..MAX_MIXES).filter_map(move |m| {
        st.mix_placement(m)
            .map(|(_, _, w)| (m, if w == Width::Stereo { 2 } else { 1 }))
    })
}

pub fn frame_len(n_in: usize, n_mix: usize) -> usize {
    HEADER + 2 * (n_in + n_mix)
}

/// Writes a frame; `inputs` and `mixes` are (peak, rms) codes.  Returns the length.
pub fn encode(
    seq: u16,
    topo: u16,
    inputs: &[[u8; 2]],
    mixes: &[[u8; 2]],
    out: &mut [u8],
) -> Option<usize> {
    let len = frame_len(inputs.len(), mixes.len());
    if out.len() < len || inputs.len() > 255 || mixes.len() > 255 {
        return None;
    }
    out[0] = MAGIC;
    out[1] = VERSION;
    out[2..4].copy_from_slice(&seq.to_le_bytes());
    out[4..6].copy_from_slice(&topo.to_le_bytes());
    out[6] = inputs.len() as u8;
    out[7] = mixes.len() as u8;
    out[8] = 0;
    out[9] = 0;
    let mut k = HEADER;
    for pr in inputs.iter().chain(mixes.iter()) {
        out[k] = pr[0];
        out[k + 1] = pr[1];
        k += 2;
    }
    Some(len)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Header {
    pub seq: u16,
    pub topo: u16,
    pub n_in: u8,
    pub n_mix: u8,
    pub n_aux: u8,
}

pub fn decode_header(b: &[u8]) -> Option<Header> {
    if b.len() < HEADER || b[0] != MAGIC || b[1] != VERSION {
        return None;
    }
    let h = Header {
        seq: u16::from_le_bytes([b[2], b[3]]),
        topo: u16::from_le_bytes([b[4], b[5]]),
        n_in: b[6],
        n_mix: b[7],
        n_aux: b[8],
    };
    if b.len() < frame_len(h.n_in as usize, h.n_mix as usize) + h.n_aux as usize {
        return None;
    }
    Some(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        assert_eq!(code(0.0), 255);
        assert_eq!(code(6.0), 255);
        assert_eq!(code(-0.5), 254);
        assert_eq!(code(-127.5), 0);
        assert_eq!(code(f32::NEG_INFINITY), 0);
        assert_eq!(code(f32::NAN), 0);
        assert_eq!(dbfs(code(-18.0)), Some(-18.0));
    }

    #[test]
    fn sizes_match_the_spec() {
        // API.md §4 table.
        assert_eq!(frame_len(4, 8), 34);
        assert_eq!(frame_len(32, 8), 90);
        assert_eq!(frame_len(48, 16), 138);
        assert_eq!(MAX_FRAME, 202);
    }

    #[test]
    fn round_trip_and_launch_layout() {
        let mut st = State::new();
        st.slots[0].module = Some(analog_module("a"));
        st.slots[1].module = Some(analog_module("b"));
        let n_mix: u8 = mix_channels(&st).map(|(_, n)| n).sum();
        assert_eq!(n_mix, 8); // 2 carriers x 2 stereo
        let ins = [[200, 180]; 4];
        let mixes = [[100, 90]; 8];
        let mut buf = [0u8; MAX_FRAME];
        let n = encode(7, 3, &ins, &mixes, &mut buf).unwrap();
        assert_eq!(n, 34);
        let h = decode_header(&buf[..n]).unwrap();
        assert_eq!(
            h,
            Header {
                seq: 7,
                topo: 3,
                n_in: 4,
                n_mix: 8,
                n_aux: 0
            }
        );
        assert_eq!(buf[HEADER], 200);
        assert_eq!(buf[n - 1], 90);
        assert!(decode_header(&buf[..n - 1]).is_none());
    }
}
