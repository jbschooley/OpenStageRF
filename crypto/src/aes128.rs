// SPDX-License-Identifier: AGPL-3.0-or-later
//! AES-128 encryption for the audio stream's keystream and tag: a plain
//! T-table implementation whose one table and code sit in RAM on the
//! RP2350.  The `aes` crate's constant-time software cipher costs ~30 µs a
//! block there (2026-09-14) and the stream needs three per 333 µs block;
//! this one is a few µs.  The stream's blocks are the period counter and
//! the salt, never secret data, and the tag key is derived, so a
//! table lookup's cache timing gives nothing away here.  MIDI's AEAD keeps
//! the `aes` / `chacha20poly1305` crates.
//!
//! Checked bit-for-bit against the `aes` crate in this module's tests.

#[cfg_attr(all(target_os = "none", not(feature = "text-code")), link_section = ".data.osrf_crypto_aes")]
static TE0: [u32; 256] = build_te0();

const fn xtime(x: u8) -> u8 {
    (x << 1) ^ (if x & 0x80 != 0 { 0x1b } else { 0 })
}

const fn build_sbox() -> [u8; 256] {
    // Multiplicative inverse by exhaustive product, then the affine map.
    let mut sbox = [0u8; 256];
    let mut p: u8 = 1;
    let mut q: u8 = 1;
    loop {
        // p *= 3
        p = p ^ (p << 1) ^ (if p & 0x80 != 0 { 0x1b } else { 0 });
        // q /= 3
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        let x = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4);
        sbox[p as usize] = x ^ 0x63;
        if p == 1 {
            break;
        }
    }
    sbox[0] = 0x63;
    sbox
}

const SBOX: [u8; 256] = build_sbox();

const fn build_te0() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let s = SBOX[i];
        let s2 = xtime(s);
        let s3 = s2 ^ s;
        t[i] = ((s2 as u32) << 24) | ((s as u32) << 16) | ((s as u32) << 8) | s3 as u32;
        i += 1;
    }
    t
}

/// Expanded AES-128 key: eleven round keys.
#[derive(Clone)]
pub struct Aes128Enc {
    rk: [u32; 44],
}

impl Aes128Enc {
    pub fn new(key: &[u8; 16]) -> Self {
        let mut rk = [0u32; 44];
        let mut i = 0;
        while i < 4 {
            rk[i] = u32::from_be_bytes([key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]]);
            i += 1;
        }
        let mut rcon: u8 = 1;
        while i < 44 {
            let mut t = rk[i - 1];
            if i % 4 == 0 {
                t = t.rotate_left(8);
                t = ((SBOX[(t >> 24) as usize] as u32) << 24)
                    | ((SBOX[((t >> 16) & 0xff) as usize] as u32) << 16)
                    | ((SBOX[((t >> 8) & 0xff) as usize] as u32) << 8)
                    | SBOX[(t & 0xff) as usize] as u32;
                t ^= (rcon as u32) << 24;
                rcon = xtime(rcon);
            }
            rk[i] = rk[i - 4] ^ t;
            i += 1;
        }
        Aes128Enc { rk }
    }

    /// Encrypt one block in place.
    #[cfg_attr(all(target_os = "none", not(feature = "text-code")), link_section = ".data.osrf_crypto_aes")]
    #[inline(never)]
    pub fn encrypt_block(&self, block: &mut [u8; 16]) {
        let rk = &self.rk;
        let mut s0 = u32::from_be_bytes([block[0], block[1], block[2], block[3]]) ^ rk[0];
        let mut s1 = u32::from_be_bytes([block[4], block[5], block[6], block[7]]) ^ rk[1];
        let mut s2 = u32::from_be_bytes([block[8], block[9], block[10], block[11]]) ^ rk[2];
        let mut s3 = u32::from_be_bytes([block[12], block[13], block[14], block[15]]) ^ rk[3];
        #[inline(always)]
        fn te(i: u32, k: u32) -> u32 {
            // Te_k(x) = Te0(x) rotated right by 8·k bits
            TE0[i as usize].rotate_right(8 * k)
        }
        let mut r = 1;
        while r < 10 {
            let t0 = te(s0 >> 24, 0) ^ te((s1 >> 16) & 0xff, 1) ^ te((s2 >> 8) & 0xff, 2) ^ te(s3 & 0xff, 3) ^ rk[4 * r];
            let t1 = te(s1 >> 24, 0) ^ te((s2 >> 16) & 0xff, 1) ^ te((s3 >> 8) & 0xff, 2) ^ te(s0 & 0xff, 3) ^ rk[4 * r + 1];
            let t2 = te(s2 >> 24, 0) ^ te((s3 >> 16) & 0xff, 1) ^ te((s0 >> 8) & 0xff, 2) ^ te(s1 & 0xff, 3) ^ rk[4 * r + 2];
            let t3 = te(s3 >> 24, 0) ^ te((s0 >> 16) & 0xff, 1) ^ te((s1 >> 8) & 0xff, 2) ^ te(s2 & 0xff, 3) ^ rk[4 * r + 3];
            s0 = t0;
            s1 = t1;
            s2 = t2;
            s3 = t3;
            r += 1;
        }
        // final round: SubBytes + ShiftRows + AddRoundKey; the S-box is byte 1 of Te0
        #[inline(always)]
        fn sb(i: u32) -> u32 {
            (TE0[i as usize] >> 16) & 0xff
        }
        let o0 = (sb(s0 >> 24) << 24) | (sb((s1 >> 16) & 0xff) << 16) | (sb((s2 >> 8) & 0xff) << 8) | sb(s3 & 0xff);
        let o1 = (sb(s1 >> 24) << 24) | (sb((s2 >> 16) & 0xff) << 16) | (sb((s3 >> 8) & 0xff) << 8) | sb(s0 & 0xff);
        let o2 = (sb(s2 >> 24) << 24) | (sb((s3 >> 16) & 0xff) << 16) | (sb((s0 >> 8) & 0xff) << 8) | sb(s1 & 0xff);
        let o3 = (sb(s3 >> 24) << 24) | (sb((s0 >> 16) & 0xff) << 16) | (sb((s1 >> 8) & 0xff) << 8) | sb(s2 & 0xff);
        block[0..4].copy_from_slice(&(o0 ^ rk[40]).to_be_bytes());
        block[4..8].copy_from_slice(&(o1 ^ rk[41]).to_be_bytes());
        block[8..12].copy_from_slice(&(o2 ^ rk[42]).to_be_bytes());
        block[12..16].copy_from_slice(&(o3 ^ rk[43]).to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{BlockEncrypt, KeyInit};

    #[test]
    fn fips197_vector() {
        let key = [0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f];
        let mut b = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
        Aes128Enc::new(&key).encrypt_block(&mut b);
        assert_eq!(
            b,
            [0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4, 0xc5, 0x5a]
        );
    }

    #[test]
    fn matches_the_aes_crate() {
        let mut seed = 0x9e37_79b9u32;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        };
        for _ in 0..2000 {
            let mut key = [0u8; 16];
            let mut blk = [0u8; 16];
            key.iter_mut().for_each(|b| *b = rnd());
            blk.iter_mut().for_each(|b| *b = rnd());
            let mut ours = blk;
            Aes128Enc::new(&key).encrypt_block(&mut ours);
            let mut theirs = aes::Block::clone_from_slice(&blk);
            aes::Aes128::new(aes::Block::from_slice(&key)).encrypt_block(&mut theirs);
            assert_eq!(&ours[..], &theirs[..]);
        }
    }
}
