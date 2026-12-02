// SPDX-License-Identifier: AGPL-3.0-or-later
//! Block-stream protection for the audio link (`PLATFORM_PLAN.md` R16).
//!
//! The audio transport sends a 333 µs block every 333 µs and has no room
//! for a 16-byte AEAD tag (that would be 384 kb/s of a 1 Mb/s carrier).
//! It gets two cheaper things instead:
//!
//! * **Confidentiality** from a keystream indexed by the block's period
//!   counter: XOR, zero bits on air.  Three constructions ([`StreamKind`]):
//!   SHA-256 in counter mode (the RP2350's hash block), AES-128 CTR, or
//!   ChaCha20.
//! * **A one-byte tag** over the block's descriptor and the bits the FEC
//!   protects, computed *after* correction on the receiver, so a bit hit
//!   the FEC fixes does not fail it.  One byte is not an authentication
//!   guarantee in the cryptographic sense; it is a gate that turns 255 of
//!   256 forged or garbage blocks into a concealed block instead of a burst
//!   of noise, on top of the sync word, sequence and FEC that already have
//!   to line up.
//!
//! Keys: the 32-byte link key of [`crate::KEY_LEN`]; the AES kind uses the
//! lower 16 bytes, the others all 32.  The tag uses a separate derived key
//! (AES: a constant block encrypted; SHA: a hash of the key; ChaCha: a
//! one-time Poly1305 key per period), so a key never both encrypts and
//! authenticates.
//!
//! Nonce/salt: `salt` must differ between carriers and sessions (the rack
//! picks it at start-up and puts it in the pairing data); `period` is the
//! PHY's block sequence and must not repeat within a session.  32 bits of
//! period at 3000 blocks/s wraps after 16 days, well beyond a session.

use crate::aes128::Aes128Enc;

type Block = [u8; 16];

/// The construction a stream runs on.  The rack announces it in its beacon;
/// a pack builds the matching key.  Measured on the Pico 2 pack (200 MHz
/// Cortex-M33, 2026-09-28) for one 38-byte block: keystream + tag.
///
/// * `ChaCha20Poly1305`: ChaCha20 keystream and a Poly1305 tag under a
///   per-period one-time key (the RFC 8439 shape, without the AEAD
///   framing): constant-time software, 2 300 + 3 900 cycles.  **The
///   default** (2026-09-28): the same cost as the AES, the same family as
///   the MIDI link, and one ChaCha20 call covers a 64-byte block, so a
///   four-mix carrier costs a pack no more keystream than a two-mix one.
/// * `Aes128`: AES-128 CTR and CBC-MAC, a single-table software AES here
///   (2 700 + 3 600 cycles); for parts with an AES engine.
/// * `Sha256`: SHA-256 in counter mode for the keystream and HMAC-SHA256
///   for the tag.  A board can install a hardware digest ([`install_sha256`];
///   the Pico pack's block): 1 800 + 2 200 cycles there, ~5 000 in software
///   (`sha2`) -- four short digests a block, each paying the block's setup,
///   so no better than the AES in the running receiver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[repr(u8)]
pub enum StreamKind {
    Aes128 = 0,
    Sha256 = 1,
    ChaCha20Poly1305 = 2,
}

impl StreamKind {
    pub const DEFAULT: StreamKind = StreamKind::ChaCha20Poly1305;
    pub fn from_u8(v: u8) -> Option<StreamKind> {
        match v {
            0 => Some(StreamKind::Aes128),
            1 => Some(StreamKind::Sha256),
            2 => Some(StreamKind::ChaCha20Poly1305),
            _ => None,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            StreamKind::Aes128 => "aes128",
            StreamKind::Sha256 => "sha256",
            StreamKind::ChaCha20Poly1305 => "chacha20poly1305",
        }
    }
    pub fn from_name(s: &str) -> Option<StreamKind> {
        match s {
            "aes128" => Some(StreamKind::Aes128),
            "sha256" => Some(StreamKind::Sha256),
            "chacha20poly1305" => Some(StreamKind::ChaCha20Poly1305),
            _ => None,
        }
    }
}

/// A SHA-256 digest function a board can install (the RP2350's hash block);
/// the software `sha2` otherwise.  Called from one context at a time: the
/// stream's key operations happen on one task.
static SHA256_HW: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
pub fn install_sha256(f: fn(&[u8]) -> [u8; 32]) {
    SHA256_HW.store(f as usize, core::sync::atomic::Ordering::Release);
}
fn sha256(msg: &[u8]) -> [u8; 32] {
    let f = SHA256_HW.load(core::sync::atomic::Ordering::Acquire);
    if f != 0 {
        // SAFETY: only ever set by `install_sha256` from a fn pointer of this type
        let f: fn(&[u8]) -> [u8; 32] = unsafe { core::mem::transmute(f) };
        return f(msg);
    }
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(msg);
    h.finalize().into()
}

/// Per-link stream keys.
#[derive(Clone)]
pub struct StreamKey {
    kind: StreamKind,
    /// The link key (all 32 bytes for the SHA and ChaCha kinds).
    key: [u8; crate::KEY_LEN],
    enc: Aes128Enc,
    mac: Aes128Enc,
    /// HMAC-SHA256's inner and outer key blocks (the derived MAC key padded
    /// and XORed with ipad / opad), ready to hash.
    hmac_ipad: [u8; 64],
    hmac_opad: [u8; 64],
    salt: u32,
}

impl StreamKey {
    /// The AES-128 kind (the original construction).
    pub fn new(key: &[u8; crate::KEY_LEN], salt: u32) -> Self {
        Self::with_kind(StreamKind::Aes128, key, salt)
    }
    /// `key` is the 32-byte link key.
    pub fn with_kind(kind: StreamKind, key: &[u8; crate::KEY_LEN], salt: u32) -> Self {
        let mut k = [0u8; 16];
        k.copy_from_slice(&key[..16]);
        let enc = Aes128Enc::new(&k);
        // AES MAC key = AES_k(0x4d 'M' ... ) : a fixed, distinct block.
        let mut b: Block = [0x4d; 16];
        enc.encrypt_block(&mut b);
        let mac = Aes128Enc::new(&b);
        // SHA MAC key = SHA-256('M' || key): distinct from the keystream's use of the key
        let mut m = [0u8; 33];
        m[0] = 0x4d;
        m[1..].copy_from_slice(key);
        let mac_key = sha256(&m);
        let mut hmac_ipad = [0x36u8; 64];
        let mut hmac_opad = [0x5cu8; 64];
        for i in 0..32 {
            hmac_ipad[i] ^= mac_key[i];
            hmac_opad[i] ^= mac_key[i];
        }
        StreamKey { kind, key: *key, enc, mac, hmac_ipad, hmac_opad, salt }
    }
    pub fn kind(&self) -> StreamKind {
        self.kind
    }

    /// XOR the keystream for `period` into `buf` (encrypt and decrypt are
    /// the same operation).  `buf` may be up to 4096 bytes.
    pub fn xor_keystream(&self, period: u32, buf: &mut [u8]) {
        match self.kind {
            StreamKind::Aes128 => {
                let mut ctr = 0u8;
                for chunk in buf.chunks_mut(16) {
                    let mut b: Block = [0; 16];
                    b[0..4].copy_from_slice(&self.salt.to_be_bytes());
                    b[4..8].copy_from_slice(&period.to_be_bytes());
                    b[8] = 0x53; // 'S' domain: stream keystream
                    b[15] = ctr;
                    self.enc.encrypt_block(&mut b);
                    for (x, k) in chunk.iter_mut().zip(b.iter()) {
                        *x ^= k;
                    }
                    ctr = ctr.wrapping_add(1);
                }
            }
            StreamKind::Sha256 => {
                // digest j = SHA-256(key || salt || period || 'S' || j): 32 bytes of keystream
                let mut m = [0u8; 42];
                m[..32].copy_from_slice(&self.key);
                m[32..36].copy_from_slice(&self.salt.to_be_bytes());
                m[36..40].copy_from_slice(&period.to_be_bytes());
                m[40] = 0x53;
                for (j, chunk) in buf.chunks_mut(32).enumerate() {
                    m[41] = j as u8;
                    let d = sha256(&m);
                    for (x, k) in chunk.iter_mut().zip(d.iter()) {
                        *x ^= k;
                    }
                }
            }
            StreamKind::ChaCha20Poly1305 => {
                // block 0 is the tag's one-time key (under the 'T' nonce; here for symmetry)
                crate::chacha20::chacha20_xor(&self.key, &self.nonce(period, 0x53), 1, buf);
            }
        }
    }

    /// One-byte tag over `data` for `period`.  One byte is a gate, not an
    /// authentication guarantee (see the module doc).
    pub fn tag8(&self, period: u32, data: &[u8]) -> u8 {
        self.mac_block(period, data)[0]
    }

    /// The part of `period`'s tag over `len` bytes that does not depend on the data: the
    /// ChaCha kind's one-time Poly1305 key (a ChaCha20 block), the AES kind's encrypted header
    /// block.  Made once per period, it serves every copy of the period's block
    /// ([`Self::tag8_with`]): a diversity receiver checking both radios' copies pays it once.
    /// The SHA kind has none (its tag is taken whole).
    pub fn tag_prefix(&self, period: u32, len: usize) -> TagPrefix {
        let mut p = TagPrefix { period, len: len as u16, state: [0; 32], has: true };
        match self.kind {
            StreamKind::Aes128 => {
                let mut h = self.tag_header(period, len);
                self.mac.encrypt_block(&mut h);
                p.state[..16].copy_from_slice(&h);
            }
            StreamKind::ChaCha20Poly1305 => {
                let block0 = crate::chacha20::chacha20_block(&self.key, &self.nonce(period, 0x54), 0);
                p.state.copy_from_slice(&block0[..32]);
            }
            StreamKind::Sha256 => p.has = false,
        }
        p
    }

    /// [`Self::tag8`], from a [`Self::tag_prefix`] made for this period and length (otherwise
    /// the tag is made whole, as [`Self::tag8`] does): the same byte.
    pub fn tag8_with(&self, prefix: &TagPrefix, period: u32, data: &[u8]) -> u8 {
        if !prefix.has || prefix.period != period || prefix.len as usize != data.len() {
            return self.tag8(period, data);
        }
        match self.kind {
            StreamKind::Aes128 => {
                let mut state: Block = [0; 16];
                state.copy_from_slice(&prefix.state[..16]);
                for chunk in data.chunks(16) {
                    for (s, d) in state.iter_mut().zip(chunk.iter()) {
                        *s ^= d;
                    }
                    self.mac.encrypt_block(&mut state);
                }
                state[0]
            }
            StreamKind::ChaCha20Poly1305 => {
                let mut m = [0u8; 16 + 64];
                m[..16].copy_from_slice(&self.tag_header(period, data.len()));
                let n = data.len().min(64);
                m[16..16 + n].copy_from_slice(&data[..n]);
                let padded = 16 + n.div_ceil(16) * 16;
                crate::chacha20::poly1305(&prefix.state, &m[..padded])[0]
            }
            StreamKind::Sha256 => self.tag8(period, data),
        }
    }

    /// Two-byte tag, for the once-a-second control block where there is
    /// room for it (1 in 65 536 instead of 1 in 256).
    pub fn tag16(&self, period: u32, data: &[u8]) -> [u8; 2] {
        let b = self.mac_block(period, data);
        [b[0], b[1]]
    }
    /// Four-byte tag: the beacon's, which picks a pack's key and mode (1 in 2^32; the same
    /// MAC block, more of it kept).
    pub fn tag32(&self, period: u32, data: &[u8]) -> [u8; 4] {
        let b = self.mac_block(period, data);
        [b[0], b[1], b[2], b[3]]
    }

    pub fn salt(&self) -> u32 {
        self.salt
    }

    /// 12-byte nonce for the ChaCha kind: salt, period, domain.
    fn nonce(&self, period: u32, domain: u8) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[0..4].copy_from_slice(&self.salt.to_be_bytes());
        n[4..8].copy_from_slice(&period.to_be_bytes());
        n[8] = domain;
        n
    }

    /// The tag's header: salt, period, domain 'T' and the data length (the
    /// message length is fixed per link plan, so a plain CBC-MAC is sound).
    fn tag_header(&self, period: u32, len: usize) -> Block {
        let mut h: Block = [0; 16];
        h[0..4].copy_from_slice(&self.salt.to_be_bytes());
        h[4..8].copy_from_slice(&period.to_be_bytes());
        h[8] = 0x54; // 'T' domain: tag
        h[9..13].copy_from_slice(&(len as u32).to_be_bytes());
        h
    }

    fn mac_block(&self, period: u32, data: &[u8]) -> Block {
        match self.kind {
            StreamKind::Aes128 => {
                let mut state = self.tag_header(period, data.len());
                self.mac.encrypt_block(&mut state);
                for chunk in data.chunks(16) {
                    for (s, d) in state.iter_mut().zip(chunk.iter()) {
                        *s ^= d;
                    }
                    self.mac.encrypt_block(&mut state);
                }
                state
            }
            StreamKind::Sha256 => {
                // HMAC-SHA256(mac_key, header || data), the first 16 bytes
                let mut inner = [0u8; 64 + 16 + 64];
                inner[..64].copy_from_slice(&self.hmac_ipad);
                inner[64..80].copy_from_slice(&self.tag_header(period, data.len()));
                let n = data.len().min(64);
                inner[80..80 + n].copy_from_slice(&data[..n]);
                let ih = sha256(&inner[..80 + n]);
                let mut outer = [0u8; 96];
                outer[..64].copy_from_slice(&self.hmac_opad);
                outer[64..].copy_from_slice(&ih);
                let oh = sha256(&outer);
                let mut b: Block = [0; 16];
                b.copy_from_slice(&oh[..16]);
                b
            }
            StreamKind::ChaCha20Poly1305 => {
                // one-time Poly1305 key: ChaCha20 block 0 under the 'T' nonce; the MAC over
                // the 16-byte header and the data padded to whole blocks
                let block0 = crate::chacha20::chacha20_block(&self.key, &self.nonce(period, 0x54), 0);
                let mut otk = [0u8; 32];
                otk.copy_from_slice(&block0[..32]);
                let mut m = [0u8; 16 + 64];
                m[..16].copy_from_slice(&self.tag_header(period, data.len()));
                let n = data.len().min(64);
                m[16..16 + n].copy_from_slice(&data[..n]);
                let padded = 16 + n.div_ceil(16) * 16;
                crate::chacha20::poly1305(&otk, &m[..padded])
            }
        }
    }
}

/// The data-independent part of one period's tag ([`StreamKey::tag_prefix`]).
#[derive(Clone, Copy)]
pub struct TagPrefix {
    period: u32,
    len: u16,
    state: [u8; 32],
    has: bool,
}

/// 24-bit fingerprint of a link key as the control block advertises it:
/// the crate's [`crate::fingerprint`] under the AES cipher id (the stream
/// kind is carried beside it, not folded in).
pub fn key_fingerprint(key: &[u8; crate::KEY_LEN]) -> u32 {
    crate::fingerprint(crate::CipherId::Aes128Ccm, key) & 0x00FF_FFFF
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn tag_from_a_prefix_is_the_tag() {
        for kind in [StreamKind::Aes128, StreamKind::Sha256, StreamKind::ChaCha20Poly1305] {
            let k = StreamKey::with_kind(kind, &[9u8; crate::KEY_LEN], 0x1234);
            for len in [5usize, 16, 23, 48, 64] {
                let data: std::vec::Vec<u8> = (0..len).map(|i| (i * 31 + 7) as u8).collect();
                for period in [0u32, 1, 77, 0xFFFF_FFFF] {
                    let p = k.tag_prefix(period, len);
                    assert_eq!(k.tag8_with(&p, period, &data), k.tag8(period, &data), "{kind:?} len {len} p{period}");
                    // a prefix for another period or length falls back to the whole tag
                    let other = k.tag_prefix(period.wrapping_add(1), len);
                    assert_eq!(k.tag8_with(&other, period, &data), k.tag8(period, &data));
                }
            }
        }
    }

    fn key() -> StreamKey {
        let mut k = [0u8; crate::KEY_LEN];
        for (i, b) in k.iter_mut().enumerate() {
            *b = i as u8 * 7 + 3;
        }
        StreamKey::new(&k, 0xC0FFEE)
    }

    #[test]
    fn keystream_round_trips_and_differs_per_period() {
        let k = key();
        let plain: [u8; 38] = core::array::from_fn(|i| i as u8);
        let mut a = plain;
        k.xor_keystream(7, &mut a);
        assert_ne!(a, plain);
        let mut b = plain;
        k.xor_keystream(8, &mut b);
        assert_ne!(a, b);
        k.xor_keystream(7, &mut a);
        assert_eq!(a, plain);
    }

    #[test]
    fn tag_depends_on_every_input() {
        let k = key();
        let data = [0x5au8; 20];
        let t = k.tag8(1, &data);
        assert_ne!(t, k.tag8(2, &data));
        let mut d2 = data;
        d2[19] ^= 1;
        assert_ne!(t, k.tag8(1, &d2));
        let mut other = [0u8; crate::KEY_LEN];
        other[0] = 1;
        assert_ne!(t, StreamKey::new(&other, 0xC0FFEE).tag8(1, &data));
        assert_ne!(
            t,
            StreamKey::new(&[0u8; crate::KEY_LEN], 0xC0FFEF).tag8(1, &data)
        );
        assert_eq!(t, key().tag8(1, &data), "deterministic");
    }

    /// Every kind: the keystream round-trips and differs per period, the
    /// tag depends on period, data, key and salt, and no two kinds agree.
    #[test]
    fn every_kind_round_trips_and_tags() {
        let mut k = [0u8; crate::KEY_LEN];
        for (i, b) in k.iter_mut().enumerate() {
            *b = i as u8 * 7 + 3;
        }
        let plain: [u8; 38] = core::array::from_fn(|i| i as u8);
        let data = [0x5au8; 40];
        let mut tags = std::vec::Vec::new();
        for kind in [StreamKind::Aes128, StreamKind::Sha256, StreamKind::ChaCha20Poly1305] {
            let key = StreamKey::with_kind(kind, &k, 0xC0FFEE);
            assert_eq!(key.kind(), kind);
            let mut a = plain;
            key.xor_keystream(7, &mut a);
            assert_ne!(a, plain, "{:?}", kind);
            let mut b = plain;
            key.xor_keystream(8, &mut b);
            assert_ne!(a, b, "{:?}", kind);
            key.xor_keystream(7, &mut a);
            assert_eq!(a, plain, "{:?}", kind);
            let t = key.tag8(1, &data);
            assert_ne!(t, key.tag8(2, &data), "{:?} period", kind);
            let mut d2 = data;
            d2[39] ^= 1;
            assert_ne!(t, key.tag8(1, &d2), "{:?} data", kind);
            let mut other = k;
            other[0] ^= 1;
            assert_ne!(t, StreamKey::with_kind(kind, &other, 0xC0FFEE).tag8(1, &data), "{:?} key", kind);
            assert_ne!(t, StreamKey::with_kind(kind, &k, 0xC0FFEF).tag8(1, &data), "{:?} salt", kind);
            assert_eq!(t, StreamKey::with_kind(kind, &k, 0xC0FFEE).tag8(1, &data), "{:?} deterministic", kind);
            tags.push(key.tag16(1, &data));
        }
        assert_ne!(tags[0], tags[1]);
        assert_ne!(tags[1], tags[2]);
        assert_ne!(tags[0], tags[2]);
        assert_eq!(StreamKind::from_u8(1), Some(StreamKind::Sha256));
        assert_eq!(StreamKind::from_u8(3), None);
        assert_eq!(StreamKind::from_name("chacha20poly1305"), Some(StreamKind::ChaCha20Poly1305));
    }

    /// The HMAC path against RFC 4231 test case 2 (key "Jefe"), through the
    /// same inner/outer blocks the stream tag uses.
    #[test]
    fn hmac_sha256_matches_rfc_4231() {
        let key = b"Jefe";
        let msg = b"what do ya want for nothing?";
        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5cu8; 64];
        for i in 0..key.len() {
            ipad[i] ^= key[i];
            opad[i] ^= key[i];
        }
        let mut inner = std::vec::Vec::new();
        inner.extend_from_slice(&ipad);
        inner.extend_from_slice(msg);
        let ih = sha256(&inner);
        let mut outer = std::vec::Vec::new();
        outer.extend_from_slice(&opad);
        outer.extend_from_slice(&ih);
        let oh = sha256(&outer);
        assert_eq!(&oh[..4], &[0x5b, 0xdc, 0xc1, 0x46]);
        assert_eq!(&oh[28..], &[0x64, 0xec, 0x38, 0x43]);
    }

    #[test]
    fn a_random_block_passes_the_tag_about_one_time_in_256() {
        let k = key();
        let mut hits = 0;
        let mut x = 0x1234_5678u32;
        for p in 0..20_000u32 {
            let mut d = [0u8; 12];
            for b in d.iter_mut() {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *b = (x >> 24) as u8;
            }
            if k.tag8(p, &d) == 0 {
                hits += 1;
            }
        }
        assert!(hits > 40 && hits < 120, "{hits}");
    }
}
