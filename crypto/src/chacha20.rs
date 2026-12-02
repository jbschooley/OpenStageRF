// SPDX-License-Identifier: AGPL-3.0-or-later
//! ChaCha20 (RFC 8439 §2.3) and Poly1305 (§2.5) for the audio stream, as
//! plain functions whose code sits in RAM on the targets: the `chacha20`
//! and `poly1305` crates run from flash, and in the running pack the XIP
//! cache made them 3-4x their cold-start cost (a 40-byte tag 13 700 cycles
//! against 3 900 measured at boot, 2026-09-28).  Checked bit-for-bit
//! against those crates and the RFC vectors in this module's tests.

#[inline(always)]
fn qr(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(7);
}

/// One 64-byte ChaCha20 block for `key`, `nonce` and `counter`.
#[cfg_attr(all(target_os = "none", not(feature = "text-code")), link_section = ".data.osrf_crypto_chacha")]
pub fn chacha20_block(key: &[u8; 32], nonce: &[u8; 12], counter: u32) -> [u8; 64] {
    let mut s = [0u32; 16];
    s[0] = 0x6170_7865;
    s[1] = 0x3320_646e;
    s[2] = 0x7962_2d32;
    s[3] = 0x6b20_6574;
    for i in 0..8 {
        s[4 + i] = u32::from_le_bytes([key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]]);
    }
    s[12] = counter;
    for i in 0..3 {
        s[13 + i] = u32::from_le_bytes([nonce[4 * i], nonce[4 * i + 1], nonce[4 * i + 2], nonce[4 * i + 3]]);
    }
    let init = s;
    for _ in 0..10 {
        qr(&mut s, 0, 4, 8, 12);
        qr(&mut s, 1, 5, 9, 13);
        qr(&mut s, 2, 6, 10, 14);
        qr(&mut s, 3, 7, 11, 15);
        qr(&mut s, 0, 5, 10, 15);
        qr(&mut s, 1, 6, 11, 12);
        qr(&mut s, 2, 7, 8, 13);
        qr(&mut s, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 {
        out[4 * i..4 * i + 4].copy_from_slice(&s[i].wrapping_add(init[i]).to_le_bytes());
    }
    out
}

/// XOR the ChaCha20 keystream from block `counter` on into `buf`.
#[cfg_attr(all(target_os = "none", not(feature = "text-code")), link_section = ".data.osrf_crypto_chacha")]
pub fn chacha20_xor(key: &[u8; 32], nonce: &[u8; 12], counter: u32, buf: &mut [u8]) {
    let mut ctr = counter;
    for chunk in buf.chunks_mut(64) {
        let k = chacha20_block(key, nonce, ctr);
        for (x, k) in chunk.iter_mut().zip(k.iter()) {
            *x ^= k;
        }
        ctr = ctr.wrapping_add(1);
    }
}

/// Poly1305 over `msg` (its blocks padded to 16 bytes as RFC 8439 does
/// for the AEAD; the last block padded with the 0x01 terminator only) under
/// the one-time `key` (r || s).  26-bit limbs, the poly1305-donna-32 shape.
#[cfg_attr(all(target_os = "none", not(feature = "text-code")), link_section = ".data.osrf_crypto_chacha")]
pub fn poly1305(key: &[u8; 32], msg: &[u8]) -> [u8; 16] {
    let le32 = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    // r, clamped, in 26-bit limbs
    let r0 = le32(&key[0..4]) & 0x3ff_ffff;
    let r1 = (le32(&key[3..7]) >> 2) & 0x3ff_ff03;
    let r2 = (le32(&key[6..10]) >> 4) & 0x3ff_c0ff;
    let r3 = (le32(&key[9..13]) >> 6) & 0x3f0_3fff;
    let r4 = (le32(&key[12..16]) >> 8) & 0x00f_ffff;
    let (s1, s2, s3, s4) = (r1 * 5, r2 * 5, r3 * 5, r4 * 5);
    let (mut h0, mut h1, mut h2, mut h3, mut h4) = (0u32, 0u32, 0u32, 0u32, 0u32);
    let mut i = 0;
    while i < msg.len() {
        let n = (msg.len() - i).min(16);
        let mut block = [0u8; 17];
        block[..n].copy_from_slice(&msg[i..i + n]);
        block[n] = 1;
        i += n;
        // h += block (as a 130-bit little-endian number with the 1 bit)
        h0 = h0.wrapping_add(le32(&block[0..4]) & 0x3ff_ffff);
        h1 = h1.wrapping_add((le32(&block[3..7]) >> 2) & 0x3ff_ffff);
        h2 = h2.wrapping_add((le32(&block[6..10]) >> 4) & 0x3ff_ffff);
        h3 = h3.wrapping_add((le32(&block[9..13]) >> 6) & 0x3ff_ffff);
        // bits 104..130: the terminator at byte 16 (a full block) or inside (a short one)
        h4 = h4.wrapping_add(le32(&block[13..17]) & 0x3ff_ffff);
        // h *= r mod 2^130 - 5
        let d0 = h0 as u64 * r0 as u64 + h1 as u64 * s4 as u64 + h2 as u64 * s3 as u64 + h3 as u64 * s2 as u64 + h4 as u64 * s1 as u64;
        let d1 = h0 as u64 * r1 as u64 + h1 as u64 * r0 as u64 + h2 as u64 * s4 as u64 + h3 as u64 * s3 as u64 + h4 as u64 * s2 as u64;
        let d2 = h0 as u64 * r2 as u64 + h1 as u64 * r1 as u64 + h2 as u64 * r0 as u64 + h3 as u64 * s4 as u64 + h4 as u64 * s3 as u64;
        let d3 = h0 as u64 * r3 as u64 + h1 as u64 * r2 as u64 + h2 as u64 * r1 as u64 + h3 as u64 * r0 as u64 + h4 as u64 * s4 as u64;
        let d4 = h0 as u64 * r4 as u64 + h1 as u64 * r3 as u64 + h2 as u64 * r2 as u64 + h3 as u64 * r1 as u64 + h4 as u64 * r0 as u64;
        let mut c = (d0 >> 26) as u32;
        h0 = d0 as u32 & 0x3ff_ffff;
        let d1 = d1 + c as u64;
        c = (d1 >> 26) as u32;
        h1 = d1 as u32 & 0x3ff_ffff;
        let d2 = d2 + c as u64;
        c = (d2 >> 26) as u32;
        h2 = d2 as u32 & 0x3ff_ffff;
        let d3 = d3 + c as u64;
        c = (d3 >> 26) as u32;
        h3 = d3 as u32 & 0x3ff_ffff;
        let d4 = d4 + c as u64;
        c = (d4 >> 26) as u32;
        h4 = d4 as u32 & 0x3ff_ffff;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x3ff_ffff;
        h1 += c;
    }
    // full carry
    let mut c = h1 >> 26;
    h1 &= 0x3ff_ffff;
    h2 += c;
    c = h2 >> 26;
    h2 &= 0x3ff_ffff;
    h3 += c;
    c = h3 >> 26;
    h3 &= 0x3ff_ffff;
    h4 += c;
    c = h4 >> 26;
    h4 &= 0x3ff_ffff;
    h0 += c * 5;
    c = h0 >> 26;
    h0 &= 0x3ff_ffff;
    h1 += c;
    // h + -p, keep it if no borrow
    let mut g0 = h0.wrapping_add(5);
    c = g0 >> 26;
    g0 &= 0x3ff_ffff;
    let mut g1 = h1.wrapping_add(c);
    c = g1 >> 26;
    g1 &= 0x3ff_ffff;
    let mut g2 = h2.wrapping_add(c);
    c = g2 >> 26;
    g2 &= 0x3ff_ffff;
    let mut g3 = h3.wrapping_add(c);
    c = g3 >> 26;
    g3 &= 0x3ff_ffff;
    let g4 = h4.wrapping_add(c).wrapping_sub(1 << 26);
    let mask = (g4 >> 31).wrapping_sub(1); // all ones when g4 >= 0 (no borrow)
    h0 = (h0 & !mask) | (g0 & mask);
    h1 = (h1 & !mask) | (g1 & mask);
    h2 = (h2 & !mask) | (g2 & mask);
    h3 = (h3 & !mask) | (g3 & mask);
    h4 = (h4 & !mask) | (g4 & mask);
    // h = h % 2^128, then + s
    let f0 = (h0 | (h1 << 26)) as u64 + le32(&key[16..20]) as u64;
    let f1 = ((h1 >> 6) | (h2 << 20)) as u64 + le32(&key[20..24]) as u64 + (f0 >> 32);
    let f2 = ((h2 >> 12) | (h3 << 14)) as u64 + le32(&key[24..28]) as u64 + (f1 >> 32);
    let f3 = ((h3 >> 18) | (h4 << 8)) as u64 + le32(&key[28..32]) as u64 + (f2 >> 32);
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&(f0 as u32).to_le_bytes());
    out[4..8].copy_from_slice(&(f1 as u32).to_le_bytes());
    out[8..12].copy_from_slice(&(f2 as u32).to_le_bytes());
    out[12..16].copy_from_slice(&(f3 as u32).to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn chacha20_block_rfc_8439_vector() {
        let key: [u8; 32] = core::array::from_fn(|i| i as u8);
        let nonce = [0u8, 0, 0, 9, 0, 0, 0, 0x4a, 0, 0, 0, 0];
        let b = chacha20_block(&key, &nonce, 1);
        assert_eq!(&b[..8], &[0x10, 0xf1, 0xe7, 0xe4, 0xd1, 0x3b, 0x59, 0x15]);
        assert_eq!(&b[8..16], &[0x50, 0x0f, 0xdd, 0x1f, 0xa3, 0x20, 0x71, 0xc4]);
    }

    #[test]
    fn poly1305_rfc_8439_vector() {
        let key = [
            0x85, 0xd6, 0xbe, 0x78, 0x57, 0x55, 0x6d, 0x33, 0x7f, 0x44, 0x52, 0xfe, 0x42, 0xd5, 0x06, 0xa8, 0x01, 0x03, 0x80, 0x8a, 0xfb, 0x0d, 0xb2, 0xfd, 0x4a, 0xbf,
            0xf6, 0xaf, 0x41, 0x49, 0xf5, 0x1b,
        ];
        let tag = poly1305(&key, b"Cryptographic Forum Research Group");
        assert_eq!(tag, [0xa8, 0x06, 0x1d, 0xc1, 0x30, 0x51, 0x36, 0xc6, 0xc2, 0x2b, 0x8b, 0xaf, 0x0c, 0x01, 0x27, 0xa9]);
    }

    /// Against the `chacha20` and `poly1305` crates on random keys, nonces,
    /// counters and lengths (the stream feeds 16-byte-padded blocks: this
    /// Poly1305 pads a short last block with the terminator only, as the
    /// crate's `update_padded` does for whole blocks plus a partial one).
    #[test]
    fn matches_the_crates() {
        use chacha20::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
        use poly1305::universal_hash::{KeyInit, UniversalHash};
        let mut x = 0x9e37_79b9u32;
        let mut rnd = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        for _ in 0..300 {
            let key: [u8; 32] = core::array::from_fn(|_| rnd() as u8);
            let nonce: [u8; 12] = core::array::from_fn(|_| rnd() as u8);
            let counter = rnd() % 4;
            let len = (rnd() % 100) as usize;
            let plain: std::vec::Vec<u8> = (0..len).map(|_| rnd() as u8).collect();
            let mut a = plain.clone();
            chacha20_xor(&key, &nonce, counter, &mut a);
            let mut b = plain.clone();
            let mut c = chacha20::ChaCha20::new((&key).into(), (&nonce).into());
            c.seek(counter as u64 * 64);
            c.apply_keystream(&mut b);
            assert_eq!(a, b, "chacha len {len} counter {counter}");
            // Poly1305 over whole 16-byte blocks: the crate's update_padded pads the last
            let mut p = poly1305::Poly1305::new((&key).into());
            p.update_padded(&plain);
            let t: [u8; 16] = p.finalize().into();
            // ours pads the last block with the terminator only; the AEAD pads with zeros
            // to 16 and then the terminator -- so compare on whole-block messages, and
            // check the padded form explicitly below
            if len % 16 == 0 {
                assert_eq!(poly1305(&key, &plain), t, "poly len {len}");
            } else {
                let mut padded = plain.clone();
                padded.resize(len.div_ceil(16) * 16, 0);
                assert_eq!(poly1305(&key, &padded), t, "poly padded len {len}");
            }
        }
    }
}
