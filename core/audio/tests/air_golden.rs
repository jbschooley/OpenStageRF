// SPDX-License-Identifier: AGPL-3.0-or-later
//! Golden: every 2026 link profile's blocks on air, and what a pack decodes from them, for a
//! fixed key and input, with bit errors on some blocks.  The digests of families 0-3 were taken
//! at 34d9d142 (d49-offline, before the `pcm` link mode), those of `clear` (family 4) and of
//! `standard` on `sb372hf_a` (family 5) at fd574f9e (`next` with codec-hf-ship, before `pcm`);
//! a change that moves a byte of any of these modes fails here.  Family 0 (`standard` on
//! `sb372rs_m168`) is retired (`profiles::RETIRED_FAMILIES`): its rows stay as the record and
//! are no longer checked.  So are families 2-5 (`direct`, `range`, `clear` and `standard` with one
//! codeword per mix) since one codeword per block (families 10, 9, 8 and 7, digests taken on
//! `one-codeword-ship`).
//! The ~2 Mb/s layouts are not checked here (this test builds without the `air-2m` feature),
//! Low latency v2 (family13) changes mono to180kb/s; retired family1 hashes are
//! retained as history. New v2 hashes were recorded separately in2026-10-22.
//! Except `high_quality`'s (family 11), whose ~2 Mb/s rows are checked with `--features air-2m`.

use osrf_audio::{
    BlockPlan, MixBlock, Receiver, StreamKey, Transmitter, GROUPS_PER_BLOCK, MAX_BLOCK_BYTES,
};
use osrf_codec::fullband::FullbandAdpcm;
use osrf_codec::sbadpcm::SubbandAdpcm;
use osrf_codec::{Decoder, Encoder, GROUP};
use osrf_link_mode::{profiles, Codec, Listen, Width};

trait Both: Encoder + Decoder {}
impl<T: Encoder + Decoder> Both for T {}

fn codec(c: Codec) -> Box<dyn Both> {
    match c {
        Codec::Subband(cfg) => Box::new(SubbandAdpcm::new(*cfg)),
        Codec::Fullband(cfg) => Box::new(FullbandAdpcm::new(*cfg)),
        #[allow(unreachable_patterns)]
        _ => unreachable!("only the 2026 modes here"),
    }
}

fn audio(k: usize, mix: usize) -> MixBlock {
    let mut b = MixBlock::SILENCE;
    for g in 0..GROUPS_PER_BLOCK {
        for i in 0..GROUP {
            let n = (k * GROUPS_PER_BLOCK * GROUP + g * GROUP + i) as f32;
            let f = 0.031 * (mix as f32 + 1.0);
            b.left[g][i] =
                ((n * f).sin() * 3_000_000.0) as i32 + ((n * 0.37).sin() * 600_000.0) as i32;
            b.right[g][i] = ((n * f * 1.3 + 0.5).sin() * 2_500_000.0) as i32;
        }
    }
    b
}

struct Fnv(u64);
impl Fnv {
    fn eat(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x100_0000_01b3);
        }
    }
}

/// (air digest, decoded digest) for one profile.
fn digests(p: &profiles::LinkProfile) -> (u64, u64) {
    let plan = BlockPlan::new(p.mode, p.layout).unwrap();
    let key = StreamKey::new(&[0x42; osrf_crypto::KEY_LEN], 0x1234);
    let mut tx = Transmitter::new(plan, key.clone());
    let mut encs: Vec<Box<dyn Both>> = p.layout.iter().map(|&w| codec(p.mode.codec(w))).collect();
    let mix = p.layout.len() - 1;
    let mut rx = Receiver::new(plan, key, mix, Listen::Stereo);
    let mut dec = codec(p.mode.codec(p.layout[mix]));
    let (mut air, mut out_d) = (Fnv(0xcbf2_9ce4_8422_2325), Fnv(0xcbf2_9ce4_8422_2325));
    for k in 0..300usize {
        let a: Vec<MixBlock> = (0..p.layout.len()).map(|m| {
            let mut input = audio(k, m);
            // These wire goldens predate paired-input mono summing. Preserve the
            // original mono encoder signal by feeding it on both sides. Sum/split
            // routing is tested separately; no golden bytes are regenerated here.
            if p.layout[m] == Width::Mono {
                input.right = input.left;
            }
            input
        }).collect();
        let mut er: Vec<&mut dyn Encoder> = encs
            .iter_mut()
            .map(|e| e.as_mut() as &mut dyn Encoder)
            .collect();
        let mut buf = [0u8; MAX_BLOCK_BYTES];
        let n = tx.encode_block(k as u32, &mut er, &a, &mut buf);
        air.eat(&buf[..n]);
        // bit errors: one in every 7th block, three in every 31st
        if k % 7 == 3 {
            buf[(k * 5) % n] ^= 0x10;
        }
        if k % 31 == 5 {
            buf[1] ^= 0x81;
            buf[n / 2] ^= 0x04;
        }
        rx.offer(k as u32, &buf[..n]);
        let mut out = MixBlock::SILENCE;
        let o = rx.take(k as u32, dec.as_mut() as &mut dyn Decoder, &mut out);
        out_d.eat(format!("{o:?}").as_bytes());
        for g in 0..GROUPS_PER_BLOCK {
            for i in 0..GROUP {
                out_d.eat(&out.left[g][i].to_le_bytes());
                out_d.eat(&out.right[g][i].to_le_bytes());
            }
        }
    }
    let _ = Width::Stereo;
    (air.0, out_d.0)
}

/// The 2026 profiles (families 0-5, 7-10, 14 and 15; families 0, 2, 3, 4, 5, 7 and 8 retired,
/// `pcm`'s family 6 has its own tests).
const GOLDEN: [(u16, u64, u64); 68] = [
    (0x0000, 0x4b0e2a51d2edc196, 0x701d1868f1473b18),
    (0x0001, 0x9da73bf02e6a5a6d, 0x1fba2373f9b46550),
    (0x0002, 0xf751ccec62a67bf2, 0x0a2b50ded6261c2e),
    (0x0003, 0xb712d79033043b9c, 0x61d2e6ec69cd6385),
    (0x0100, 0x9e756332d23cf68f, 0x1f1f5a6010c4ce58),
    (0x0101, 0x6676fbb8f5d498c1, 0xa662e6809495a862),
    (0x0102, 0x44a461596e4bee8a, 0xdea61f504b6dcf6a),
    (0x0103, 0x84c433d4b9be8736, 0x08cc8bc23bef2432),
    (0x0200, 0x580a8cb25aa5a6e1, 0xa1125336a0581658),
    (0x0201, 0x81d0467e0dee7844, 0x614b329c8fa25c3d),
    (0x0202, 0x2f7b27a4a4f0d071, 0x72729bbbd2241774),
    (0x0203, 0xea440d03988cc9d2, 0x8168dd77520b1ed6),
    (0x0300, 0xfb4097d6776d0f62, 0x8e7ce597a02bef30),
    (0x0301, 0x2a9bd278c73f4041, 0xb45629692e9280f0),
    (0x0302, 0x35b7568c46b5c3dd, 0x9ff38bbaf85f12bc),
    (0x0303, 0x45bdb364ebe39128, 0x43a91fa4d1dc1d9a),
    (0x0400, 0xe6387d3b6830171e, 0xfba2545c3623f375),
    (0x0401, 0x9da73bf02e6a5a6d, 0x1fba2373f9b46550),
    (0x0402, 0x6958e64a2ec80bb3, 0x9da971c9fab3ff8e),
    (0x0403, 0xb712d79033043b9c, 0x61d2e6ec69cd6385),
    (0x0500, 0xc6afd90f11a59d57, 0xb4362f96eebf0322),
    (0x0501, 0x9da73bf02e6a5a6d, 0x1fba2373f9b46550),
    (0x0502, 0x47d9f847ee3b7a70, 0xfb71873e2fa5f54d),
    (0x0503, 0xb712d79033043b9c, 0x61d2e6ec69cd6385),
    // one codeword per block (`docs/link/one_codeword.md`): the one-mix layouts' blocks are the
    // ones of families 5 and 4 bit for bit (one codeword either way)
    (0x0700, 0x69d361c31fcb3cdc, 0x6c518cd84292d331),
    (0x0701, 0x037afa2d9b3378e6, 0xdb39eefdb35a809e),
    (0x0702, 0x47d9f847ee3b7a70, 0xfb71873e2fa5f54d),
    (0x0703, 0xb712d79033043b9c, 0x61d2e6ec69cd6385),
    (0x0800, 0xb34384f9b4349ea7, 0x3802efd079fcda5a),
    (0x0801, 0x037afa2d9b3378e6, 0xdb39eefdb35a809e),
    (0x0802, 0x6958e64a2ec80bb3, 0x9da971c9fab3ff8e),
    (0x0803, 0xb712d79033043b9c, 0x61d2e6ec69cd6385),
    // `range` and `direct` with one codeword in the block's free bits (families 9 and 10; the
    // one-mix layouts equal to 0x0302/0x0303 and 0x0202/0x0203)
    (0x0900, 0x2179125a34e7d7b1, 0xb5648ac2ef49afae),
    (0x0901, 0x91102c8f515221ca, 0x0af8791e53151fa0),
    (0x0902, 0x35b7568c46b5c3dd, 0x9ff38bbaf85f12bc),
    (0x0903, 0x45bdb364ebe39128, 0x43a91fa4d1dc1d9a),
    (0x0a00, 0xe5f3d40548e7e5d5, 0xbc61252b94962b7b),
    (0x0a01, 0x7c590485f62c08f3, 0x4e44edf9b122e441),
    (0x0a02, 0x2f7b27a4a4f0d071, 0x72729bbbd2241774),
    (0x0a03, 0xea440d03988cc9d2, 0x8168dd77520b1ed6),
    // Low latency v2: family13, mono180 with existing detection bits.
    (0x0d00, 0x9e756332d23cf68f, 0x1f1f5a6010c4ce58),
    (0x0d01, 0xe166946eb93c35cf, 0x12bb48458025c1c3),
    (0x0d02, 0x44a461596e4bee8a, 0xdea61f504b6dcf6a),
    (0x0d03, 0x48f9cb0c5d65cf7a, 0x166baa975b8b68e8),
    // every bit under the one codeword (families 14-17, `docs/link/detect_all.md`, 2026-10-24); families
    // 7, 8 and 11 above are retired and stay as the record
    (0x0e00, 0x7aa523217dcd3549, 0xff44fa7f5a60369f),
    (0x0e01, 0x8253af7837f4d4a7, 0x4ac3d8290ee9e739),
    (0x0e02, 0x4dce1de461d4d200, 0xb7480d4dfac72550),
    (0x0e03, 0x8815aa93e1135c59, 0x05fd44e7c750b6c8),
    (0x0f00, 0x51b8f4e2ae09fb55, 0xd64a1932577e3bfa),
    (0x0f01, 0x8253af7837f4d4a7, 0x4ac3d8290ee9e739),
    (0x0f02, 0xdc47b7d7df1f6e66, 0x42356cb07bf113bb),
    (0x0f03, 0x8815aa93e1135c59, 0x05fd44e7c750b6c8),
    // families 19, 20, 22, 23 (the 8-bit sync word's 39-byte block, 2026-10-25): taken on bench-candidate, a regression baseline
    (0x1301, 0xeb2a674ed466c98f, 0xcd22f0f843039050),
    (0x1302, 0x4dce1de461d4d200, 0xb7480d4dfac72550),
    (0x1303, 0x8815aa93e1135c59, 0x05fd44e7c750b6c8),
    (0x1700, 0x8a61858745dacdb2, 0x059ed0f7c9c3eaaf),
    (0x1701, 0x77c0828b2678408b, 0xd5af79753aeeefbc),
    (0x1702, 0x2f7b27a4a4f0d071, 0x72729bbbd2241774),
    (0x1703, 0xea440d03988cc9d2, 0x8168dd77520b1ed6),
    (0x1600, 0x2179125a34e7d7b1, 0xb5648ac2ef49afae),
    (0x1601, 0x54043850f379e901, 0x0af8791e53151fa0),
    (0x1602, 0x35b7568c46b5c3dd, 0x9ff38bbaf85f12bc),
    (0x1603, 0x45bdb364ebe39128, 0x43a91fa4d1dc1d9a),
    (0x1400, 0x42a281ad590e5f7c, 0xd1473f33c23d51f4),
    (0x1401, 0xeb2a674ed466c98f, 0xcd22f0f843039050),
    (0x1402, 0xdc47b7d7df1f6e66, 0x42356cb07bf113bb),
    (0x1403, 0x8815aa93e1135c59, 0x05fd44e7c750b6c8),
    (0x1300, 0x551e89d4b337565e, 0x09da59d65a069f65),
];

/// A build without the `pcm` feature (the boards) keeps its 64-byte blocks and refuses the PCM
/// plan, so a pack reports profile 0x0602 unsupported (MP6); with it, the plan builds.
#[test]
fn pcm_only_with_the_feature() {
    let plan = BlockPlan::new(&osrf_link_mode::PCM, &osrf_link_mode::SINGLE_STEREO);
    assert_eq!(plan.is_ok(), cfg!(feature = "pcm"));
    // (80 with `air-2m` too: the ~2 Mb/s rows, `high_quality_rows_are_byte_identical`)
    assert_eq!(MAX_BLOCK_BYTES, if cfg!(any(feature = "pcm", feature = "air-2m")) { 80 } else { 64 });
}

#[test]
fn existing_profiles_are_byte_identical() {
    let mut fails = Vec::new();
    for p in profiles::REGISTRY.iter().filter(|p| the_2026(p)) {
        let (a, d) = digests(p);
        println!("({:#06x}, {a:#018x}, {d:#018x}),", p.id);
        match GOLDEN.iter().find(|g| g.0 == p.id) {
            Some(&(_, ga, gd)) if ga == a && gd == d => {}
            g => fails.push(format!(
                "{:#06x}: got ({a:#018x}, {d:#018x}), golden {g:?}",
                p.id
            )),
        }
    }
    assert!(fails.is_empty(), "{fails:#?}");
    // every checked profile has a row: a new family adds its digests here
    for p in profiles::REGISTRY.iter().filter(|p| the_2026(p)) {
        assert!(GOLDEN.iter().any(|g| g.0 == p.id), "{:#06x} has no golden row", p.id);
    }
}

/// The 2026 profiles: the codec modes on the four 2026 layouts (ids 0-3).
fn the_2026(p: &profiles::LinkProfile) -> bool {
    p.mode.family != osrf_link_mode::PCM.family && !hq(p) && p.mode.family != osrf_link_mode::MAX_QUALITY.family && profiles::variant(p.id) < 4
}

/// `high_quality`'s profiles (family 11, `docs/codec/hq_modes.md`), checked on their own.
fn hq(p: &profiles::LinkProfile) -> bool {
    p.mode.family == osrf_link_mode::HIGH_QUALITY.family
}

/// The layout table's other 1 Mb/s rows (`docs/link/layouts_any.md`: ids 4-10, `[M, M]` to
/// `[M, M, S]`), every menu mode, digests taken on `layouts-any`: a change that moves a byte of
/// them fails here too.  (The ~2 Mb/s rows need the `air-2m` feature, which this test builds
/// without.)
#[test]
fn new_1m_rows_are_byte_identical() {
    let mut fails = Vec::new();
    let r1 = &osrf_link_mode::radio::SI4463_DUAL_1M;
    let mut n = 0;
    for p in profiles::REGISTRY.iter().filter(|p| !the_2026(p) && !hq(p) && p.mode.family != osrf_link_mode::MAX_QUALITY.family && p.mode.family != osrf_link_mode::PCM.family && p.mode.fits_profile(p.layout, r1)) {
        let (a, d) = digests(p);
        println!("({:#06x}, {a:#018x}, {d:#018x}),", p.id);
        match GOLDEN_ROWS.iter().find(|g| g.0 == p.id) {
            Some(&(_, ga, gd)) if ga == a && gd == d => {}
            g => fails.push(format!("{:#06x}: got ({a:#018x}, {d:#018x}), golden {g:?}", p.id)),
        }
        n += 1;
    }
    assert!(fails.is_empty(), "{fails:#?}");
    assert_eq!(n, GOLDEN_ROWS.iter().filter(|(id,_,_)| !profiles::RETIRED_FAMILIES.contains(&profiles::family(*id))).count());
}

const GOLDEN_ROWS: [(u16, u64, u64); 84] = [
    (0x0704, 0x9d450b8c39fb7423, 0xb52efe45e04e228f),
    (0x0705, 0x25517cbd8f9a57e7, 0x4a2f0b9c4e036c36),
    (0x0706, 0x453a9696899786e7, 0x1be635119de5eb0f),
    (0x0707, 0x51c3258bf4965608, 0x13c557646dbc7be3),
    (0x0708, 0x829ea2a628a14bc6, 0x090a76d5248babe9),
    (0x0709, 0xca1a7b7aebc213a0, 0xe6cb2e33f22da2e9),
    (0x070a, 0x80c0480fa7c2fd4f, 0xbc7d6e04169c5014),
    (0x0104, 0x07ff5aa152adbe1f, 0x3a4c9774b2449a52),
    (0x0105, 0x199ef0c758f127a3, 0x763b7d750f15ae09),
    (0x0106, 0x333f80dca3084dbd, 0x765a0194631f3df8),
    (0x0107, 0x478615b9a3b31d29, 0x24a82b16d999768a),
    (0x0108, 0xe4c85517e93e1fd0, 0xd062bf3699a1c000),
    (0x0109, 0x3a82c17af6645f64, 0xfb0ad1c819299c22),
    (0x010a, 0xe70b096f6d1f6618, 0xd3acaabd868f008e),
    (0x0a04, 0xea9a9d33c2eae73f, 0x7c2c719877fa5508),
    (0x0a05, 0x6cecef6eb01cad68, 0x7c2c719877fa5508),
    (0x0a06, 0xa7165608923d372a, 0x059ed0f7c9c3eaaf),
    (0x0a07, 0x05acdfd2a2c09b33, 0x9047210a36faaaa8),
    (0x0a08, 0x4d7e58d51f286c95, 0xc7e7cdec3f8d64d5),
    (0x0a09, 0x07128ad093fbbba0, 0xc7e7cdec3f8d64d5),
    (0x0a0a, 0x14bf080c86d09d76, 0x5c3a4c04bebe1f73),
    (0x0904, 0xeebe9ab20049b529, 0x2090768998251bf8),
    (0x0905, 0x98f2b3e1df0a52a9, 0x2090768998251bf8),
    (0x0906, 0xfab946a860188be4, 0xb5648ac2ef49afae),
    (0x0907, 0x7c1cefe06b2615fb, 0x4eb7a8e039e766bc),
    (0x0908, 0xa4eb20bbc114f44b, 0x4eb7a8e039e766bc),
    (0x0909, 0x54700273ebc03eaa, 0x4eb7a8e039e766bc),
    (0x090a, 0x946b3ebf24f178fc, 0x8f2a1150eac2cf07),
    (0x0804, 0x9d450b8c39fb7423, 0xb52efe45e04e228f),
    (0x0805, 0x53f1c3f7e445bc2e, 0x1f92e101dbec5b7e),
    (0x0806, 0x6ea915667180e907, 0x4a825e00d9eae28a),
    (0x0807, 0x51c3258bf4965608, 0x13c557646dbc7be3),
    (0x0808, 0xab1244eb9578f62b, 0x5c2e317753f52499),
    (0x0809, 0x30f5c8e8239e2bf7, 0x4e5bc730391e9eee),
    (0x080a, 0xc6ba1f97e158c924, 0x34af9b34267a206f),
    // Family1 remains above as history; v2 mono changes are isolated here.
    (0x0d04, 0x4cec052e6c228672, 0x7725fd764507f5f8),
    (0x0d05, 0x6d9e59a9a6c2463e, 0xca446ff8dd4a4d4d),
    (0x0d06, 0xb0d2bb5381c2ccbb, 0xbd3846534508d60a),
    (0x0d07, 0x0e26d23d11618235, 0x6e5ce1712f68bf9d),
    (0x0d08, 0xea2e8c511ad52c12, 0x220f9f74107a117e),
    (0x0d09, 0xec62fb77059d8aaf, 0x1bb6605f134de8db),
    (0x0d0a, 0x6784d33e77274e70, 0x9e9b57dc850318f9),
    // every bit under the one codeword (families 14-17, `docs/link/detect_all.md`, 2026-10-24); families
    // 7, 8 and 11 above are retired and stay as the record
    (0x0e04, 0x642180f64add40d8, 0x7e3cc4601d3ae728),
    (0x0e05, 0xa3392c372278e714, 0x7e3cc4601d3ae728),
    (0x0e06, 0xfe5b1423a10d0de4, 0x09da59d65a069f65),
    (0x0e07, 0x6020846ef0f99187, 0x4015fe6fb6547bdc),
    (0x0e08, 0x58054b7b668523ab, 0x977c4655b1f44331),
    (0x0e09, 0x73352d0dc77cfadd, 0x977c4655b1f44331),
    (0x0e0a, 0x0e0ccb06c3450217, 0x455df20eaddd2805),
    (0x0f04, 0x642180f64add40d8, 0x7e3cc4601d3ae728),
    (0x0f05, 0x2ee58a63e4cce57f, 0x7e3cc4601d3ae728),
    (0x0f06, 0xd4090614e0b4ab7f, 0xd1473f33c23d51f4),
    (0x0f07, 0x6020846ef0f99187, 0x4015fe6fb6547bdc),
    (0x0f08, 0xbee95dea1fc14017, 0x977c4655b1f44331),
    (0x0f09, 0x0d0808e7bf874429, 0x977c4655b1f44331),
    (0x0f0a, 0x452713dcad658573, 0xc70425a73a545ee8),
    // families 19, 20, 22, 23 (the 8-bit sync word's 39-byte block, 2026-10-25): taken on bench-candidate, a regression baseline
    (0x1305, 0xa3392c372278e714, 0x7e3cc4601d3ae728),
    (0x1306, 0xfe5b1423a10d0de4, 0x09da59d65a069f65),
    (0x1307, 0x6020846ef0f99187, 0x4015fe6fb6547bdc),
    (0x1308, 0x6e29b0725cf007ac, 0x4015fe6fb6547bdc),
    (0x1309, 0x81144a518c8ceab8, 0x4015fe6fb6547bdc),
    (0x130a, 0xa596dde5ed5dc29a, 0xcc766f5db7b13e35),
    (0x1704, 0xea9a9d33c2eae73f, 0x7c2c719877fa5508),
    (0x1705, 0x6cecef6eb01cad68, 0x7c2c719877fa5508),
    (0x1706, 0xa7165608923d372a, 0x059ed0f7c9c3eaaf),
    (0x1707, 0x05acdfd2a2c09b33, 0x9047210a36faaaa8),
    (0x1708, 0xca65f432e4a20ec3, 0x9047210a36faaaa8),
    (0x1709, 0x4a3b4781dd487a5c, 0x9047210a36faaaa8),
    (0x170a, 0xc3f7faec29ec4cc4, 0x431fde7630be4b4b),
    (0x1604, 0xeebe9ab20049b529, 0x2090768998251bf8),
    (0x1605, 0x98f2b3e1df0a52a9, 0x2090768998251bf8),
    (0x1606, 0xfab946a860188be4, 0xb5648ac2ef49afae),
    (0x1607, 0x7c1cefe06b2615fb, 0x4eb7a8e039e766bc),
    (0x1608, 0xe37f3afa5fe67105, 0x0a22817f1a46ebb7),
    (0x1609, 0x0caab1772d872af3, 0x0a22817f1a46ebb7),
    (0x160a, 0x96392ce1dcc42308, 0x8f2a1150eac2cf07),
    (0x1404, 0x642180f64add40d8, 0x7e3cc4601d3ae728),
    (0x1405, 0x2ee58a63e4cce57f, 0x7e3cc4601d3ae728),
    (0x1406, 0xd4090614e0b4ab7f, 0xd1473f33c23d51f4),
    (0x1407, 0x6020846ef0f99187, 0x4015fe6fb6547bdc),
    (0x1408, 0x769bbb3533a77f4f, 0x4015fe6fb6547bdc),
    (0x1409, 0xf2b8387f1b2bb3a0, 0x4015fe6fb6547bdc),
    (0x140a, 0x731a82fc64350ee5, 0x6f73d36168917cd5),
    (0x1304, 0x642180f64add40d8, 0x7e3cc4601d3ae728),
];

/// `high_quality` (family 11, `docs/codec/hq_modes.md`), digests taken on `hq-modes`, with the
/// `hq` feature: its 1 Mb/s rows (`[S]`, `[M]`, `[M, M]`), and every row with `air-2m` too
/// (`cargo test -p osrf-audio --features air-2m,hq --test air_golden`; `[S, S, S]` is 0x0b13).
/// Without `hq` (the boards) every `high_quality` plan is refused, so a pack mutes on it.
#[test]
fn high_quality_rows_are_byte_identical() {
    let r1 = &osrf_link_mode::radio::SI4463_DUAL_1M;
    if !cfg!(feature = "hq") {
        for p in profiles::REGISTRY.iter().filter(|p| hq(p)) {
            assert!(BlockPlan::new(p.mode, p.layout).is_err(), "{:#06x} planned without `hq`", p.id);
        }
        return;
    }
    let mut fails = Vec::new();
    let mut n = 0;
    for p in profiles::REGISTRY.iter().filter(|p| hq(p) && (cfg!(feature = "air-2m") || p.mode.fits_profile(p.layout, r1))) {
        let (a, d) = digests(p);
        println!("({:#06x}, {a:#018x}, {d:#018x}),", p.id);
        match GOLDEN_HQ.iter().find(|g| g.0 == p.id) {
            Some(&(_, ga, gd)) if ga == a && gd == d => {}
            g => fails.push(format!("{:#06x}: got ({a:#018x}, {d:#018x}), golden {g:?}", p.id)),
        }
        n += 1;
    }
    assert!(fails.is_empty(), "{fails:#?}");
    assert_eq!(n, if cfg!(feature = "air-2m") { GOLDEN_HQ.iter().filter(|(id, _, _)| !profiles::RETIRED_FAMILIES.contains(&profiles::family(*id))).count() } else { 3 });
}

/// `max_quality` (family 18, since 2026-10-25 21: `sb768rs_m168` / `sb360maxm`, every bit under the one codeword,
/// `docs/link/detect_all.md` §5), with the `hq` feature: its 1 Mb/s rows (`[S]`, `[M]`,
/// `[M, M]`), and every row with `air-2m` too.  **A regression baseline taken on
/// `bench-candidate` (2026-10-25), not an independent check.**
#[test]
fn max_quality_rows_match_the_baseline() {
    if !cfg!(feature = "hq") {
        return;
    }
    let r1 = &osrf_link_mode::radio::SI4463_DUAL_1M;
    let mq = |p: &profiles::LinkProfile| p.mode.family == osrf_link_mode::MAX_QUALITY.family;
    let mut fails = Vec::new();
    let mut n = 0;
    for p in profiles::REGISTRY.iter().filter(|p| mq(p) && (cfg!(feature = "air-2m") || p.mode.fits_profile(p.layout, r1))) {
        let (a, d) = digests(p);
        println!("({:#06x}, {a:#018x}, {d:#018x}),", p.id);
        match GOLDEN_MQ.iter().find(|g| g.0 == p.id) {
            Some(&(_, ga, gd)) if ga == a && gd == d => {}
            g => fails.push(format!("{:#06x}: got ({a:#018x}, {d:#018x}), golden {g:?}", p.id)),
        }
        n += 1;
    }
    assert!(fails.is_empty(), "{fails:#?}");
    assert_eq!(n, if cfg!(feature = "air-2m") { GOLDEN_MQ.iter().filter(|(id, _, _)| !profiles::RETIRED_FAMILIES.contains(&profiles::family(*id))).count() } else { 3 });
}

const GOLDEN_MQ: [(u16, u64, u64); 22] = [
    (0x1200, 0xbae50d933d12cd7e, 0x7fc42d9e164f1887),
    (0x1201, 0x4e0d00b84ee0ea96, 0x6ff78146efbe6860),
    (0x1202, 0x8c792500f035bbae, 0xce68aaa3a32aae64),
    (0x1203, 0x4ec7132eebe1e5f6, 0x77d63f8e72f794d4),
    (0x1204, 0x2462f3b777ed246d, 0x305517efa9d1086c),
    (0x1205, 0x2c50b6f6c7462a4e, 0x305517efa9d1086c),
    (0x1206, 0xe481cc03d90a880c, 0x7fc42d9e164f1887),
    (0x1207, 0x384cc8bf636e004e, 0x86168506210044ec),
    (0x1208, 0x639346689283d899, 0x86168506210044ec),
    (0x1209, 0x4300d66f1581275e, 0x86168506210044ec),
    (0x120a, 0x59236c4b17efe294, 0xdd16c3c44dd8b515),
    // family 21 (the 8-bit sync word's 39-byte block, 2026-10-25), the same kind of baseline
    (0x1500, 0xbae50d933d12cd7e, 0x7fc42d9e164f1887),
    (0x1501, 0x4e0d00b84ee0ea96, 0x6ff78146efbe6860),
    (0x1502, 0x09ec421973068231, 0x220be78f2bd0ecf1),
    (0x1503, 0x4ec7132eebe1e5f6, 0x77d63f8e72f794d4),
    (0x1504, 0xcb895662bb176d60, 0x305517efa9d1086c),
    (0x1505, 0x2c50b6f6c7462a4e, 0x305517efa9d1086c),
    (0x1506, 0xe481cc03d90a880c, 0x7fc42d9e164f1887),
    (0x1507, 0x384cc8bf636e004e, 0x86168506210044ec),
    (0x1508, 0x639346689283d899, 0x86168506210044ec),
    (0x1509, 0x4300d66f1581275e, 0x86168506210044ec),
    (0x150a, 0x59236c4b17efe294, 0xdd16c3c44dd8b515),
];

/// Unsupported boards must mute on the new family, never run the eight-bit
/// engine on a ten-bit allocation. With HQ enabled every registered row plans.
#[test]
fn max_quality_requires_the_ten_bit_engine() {
    for p in profiles::REGISTRY.iter().filter(|p| p.mode.family == osrf_link_mode::MAX_QUALITY.family) {
        let supported = cfg!(feature = "hq") &&
            (cfg!(feature = "air-2m") || p.mode.fits_profile(p.layout, &osrf_link_mode::radio::SI4463_DUAL_1M));
        assert_eq!(BlockPlan::new(p.mode, p.layout).is_ok(), supported, "{:#06x}", p.id);
    }
}

const GOLDEN_HQ: [(u16, u64, u64); 64] = [
    (0x0b00, 0x6df1de83831aa4da, 0xec1279a20b8d95ba),
    (0x0b01, 0x872c70303e9d969c, 0x76f3bee9e8c9b193),
    (0x0b02, 0x5293aaaaabbb7b4e, 0x3b009fd544d09221),
    (0x0b03, 0x78b75175be52fef9, 0xa5876292064712ca),
    (0x0b04, 0xa04df3ebd2f4a297, 0x6d0ea7b9b005f946),
    (0x0b05, 0xc4f95af13bfc5834, 0x64aedc959cfd43f6),
    (0x0b06, 0x48a3db896328bf4a, 0x1b4f0ea537e16006),
    (0x0b07, 0x9544fd1f9c85f0b8, 0xe7b2db3b756e40d4),
    (0x0b08, 0x4efafe246cc578b3, 0x4c89648fd0e9341a),
    (0x0b09, 0xd64d04df5898e96a, 0xeb077583589fa4e0),
    (0x0b0a, 0x07c71a1b4221bf96, 0xcdbfed026f5e8a9b),
    (0x0b0b, 0xe705e0ad77a05578, 0x29d83fdba9d6b605),
    (0x0b0c, 0x187e6d8ab9dfc684, 0x8a3cabdba78fa238),
    (0x0b0d, 0x6b91de9556194788, 0x6a9422ca622ea8b3),
    (0x0b0e, 0x1de0a16aab61fe20, 0x450f29a862f060f3),
    (0x0b0f, 0xd446b5b57e27a0b3, 0x900a65126341c92d),
    (0x0b10, 0x9039d5f6fbf41548, 0x47066f70821cec0f),
    (0x0b11, 0xc5b6095c010afee6, 0x26d435d774eceb8c),
    (0x0b12, 0x47b939953b2f7348, 0x77ad18492d8ae438),
    (0x0b13, 0x6353b49ad31d4c6d, 0x0e643a87ac099afc),
    (0x0b14, 0xc2d4ec19d9cd3fa7, 0xe452f928e91be542),
    (0x0b15, 0x1d932e3b93499dc6, 0x38258f682a79c2fb),
    (0x0b16, 0x74a90eadf5001cbd, 0xc7b16f7781c790f8),
    (0x0b17, 0x91e2bf1a8b2e2941, 0x2dc3d6d48aeba2a3),
    (0x0b18, 0xc6fe5797b10130d3, 0xcdd2054245bf6718),
    (0x0b19, 0xe4ab4f941e13fd9a, 0x3378cb11c964a558),
    (0x0b1a, 0xbbb98a7f6ef31961, 0xf370d2f6d0cd229f),
    (0x0b1b, 0xa4a6d5969b1b8f60, 0x11bd03c2d120121e),
    (0x0b1c, 0x9f5d9670037c1963, 0x5300d53ef9618ea2),
    (0x0b1d, 0x13fc784ee38b5875, 0x88633601819972fd),
    (0x0b1e, 0xaf7b232eb14de64e, 0x47821d1016901592),
    (0x0b1f, 0x3ab6aadad6ba76b3, 0xda7461b3f56dc58f),
    // every bit under the one codeword (families 14-17, `docs/link/detect_all.md`, 2026-10-24); families
    // 7, 8 and 11 above are retired and stay as the record
    (0x1000, 0x979e857f671b2dcb, 0xefa93fb826b30714),
    (0x1001, 0x919c71dfb852cd28, 0x0818392b13a37973),
    (0x1002, 0xc258799cc0c63c59, 0x126bbce847f102fb),
    (0x1003, 0x1e87d8c44fc66f2e, 0x303bb985d6676dbc),
    (0x1004, 0x9f34f77376b2b651, 0x33a20c8ac7e67fa0),
    (0x1005, 0xb69aadd7c0df7589, 0x4469d2061e5b7fdb),
    (0x1006, 0x72e40feba31031fc, 0x897ee1d115a2e438),
    (0x1007, 0xdf7bd94843e05897, 0x3ee35abd877be784),
    (0x1008, 0x14b9646ead95d766, 0x3ee35abd877be784),
    (0x1009, 0x176737a8b5fd6261, 0x3ee35abd877be784),
    (0x100a, 0x568304b1d070f649, 0xcc3c11e819cd5db2),
    (0x100b, 0x17204647feac8311, 0x3ee35abd877be784),
    (0x100c, 0xa9bc7cda2e8360fb, 0xcc3c11e819cd5db2),
    (0x100d, 0x5201eb06950ac5c4, 0xcc3c11e819cd5db2),
    (0x100e, 0xee0e1bb9ee605b52, 0xaf28411513f1e800),
    (0x100f, 0x1773917128a99c1a, 0xaf28411513f1e800),
    (0x1010, 0x696207ff9a6bd1b6, 0xaf28411513f1e800),
    (0x1011, 0xa2b0ed968e2a31c5, 0xe3690f23e0acb354),
    (0x1012, 0x78a2ed322264986e, 0x1134c76d42b24364),
    (0x1013, 0x3edc8ee642e30c47, 0xcc3c11e819cd5db2),
    (0x1014, 0x248a589b6b6fda49, 0xaf28411513f1e800),
    (0x1015, 0x826af26f0515502f, 0xaf28411513f1e800),
    (0x1016, 0x7ea9338bc7269eab, 0xe3690f23e0acb354),
    (0x1017, 0x832046e7a09fd9f8, 0xaf28411513f1e800),
    (0x1018, 0x3a4dd1e658afcea2, 0xe3690f23e0acb354),
    (0x1019, 0xb0cfff1e67482dcf, 0xe3690f23e0acb354),
    (0x101a, 0xafde500becf43761, 0x1134c76d42b24364),
    (0x101b, 0x386ea7a3b213a64a, 0x1134c76d42b24364),
    (0x101c, 0xce684c12daac1c0c, 0x1134c76d42b24364),
    (0x101d, 0x13931d622d3c3eaa, 0x1134c76d42b24364),
    (0x101e, 0x0dc157f61f7f129a, 0x99f3b542cefc2c65),
    (0x101f, 0x37d6d37f2c7efc89, 0x8fcccab3a5a3d660),
];
