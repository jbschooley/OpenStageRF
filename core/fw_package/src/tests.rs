// SPDX-License-Identifier: AGPL-3.0-or-later
extern crate std;
use std::{vec, vec::Vec};

use ed25519_compact::{KeyPair, PublicKey, Seed, Signature, SteppedVerify};

use crate::check::{self, Check, Fail};
use crate::format::{self, flag, Entry, Error, Kind, PackageInfo, Require, Target, Version, ALIGN};
use crate::keys::TrustedKey;

const MAX: usize = 8 * 1024 * 1024;

fn pair(n: u8) -> KeyPair {
    KeyPair::from_seed(Seed::new([n; 32]))
}

fn trusted(kp: &KeyPair, project: bool) -> TrustedKey {
    TrustedKey { name: "test", public: *kp.pk, project }
}

struct Part {
    kind: Kind,
    flags: u8,
    target: Target,
    data: Vec<u8>,
}

fn part(kind: Kind, target: Target, len: usize, seed: u8) -> Part {
    Part { kind, flags: 0, target, data: (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect() }
}

fn info() -> PackageInfo {
    let mut rack_board = [0u8; 16];
    rack_board[..15].copy_from_slice(b"rt1176-visioncb");
    PackageInfo { version: Version::new(0, 2, 0, 7), created: 1_793_000_000, rack_board, min_running_main: Version::new(0, 1, 0, 0) }
}

/// A package as the host tool lays it out: payloads in entry order from the first 4 KiB
/// boundary after the head.
fn build(parts: &[Part], requires: &[Require], kp: &KeyPair) -> Vec<u8> {
    let m = format::PACKAGE_BYTES + parts.len() * format::ENTRY_BYTES + requires.len() * format::REQUIRE_BYTES;
    let head = format::HEADER_BYTES + m + format::SIG_BYTES;
    let mut off = head.div_ceil(ALIGN) * ALIGN;
    let mut entries = Vec::new();
    for p in parts {
        let sha = check::sha256(&p.data);
        entries.push(Entry {
            kind: p.kind,
            flags: p.flags,
            target: p.target,
            version: Version::new(1, 2, 3, 4),
            iface_min: 1,
            iface_max: 3,
            offset: off as u32,
            stored_len: p.data.len() as u32,
            stored_sha256: sha,
            image_len: p.data.len() as u32,
            image_sha256: sha,
        });
        off += p.data.len();
        off = off.div_ceil(ALIGN) * ALIGN;
    }
    let total = entries.last().map(|e| (e.offset + e.stored_len) as usize).unwrap();
    let mut manifest = Vec::new();
    manifest.extend_from_slice(&info().encode(parts.len() as u16, requires.len() as u16));
    for e in &entries {
        manifest.extend_from_slice(&e.encode());
    }
    for r in requires {
        manifest.extend_from_slice(&r.encode());
    }
    let sig = kp.sk.sign(&manifest, None);
    let mut out = vec![0xFFu8; total];
    out[..64].copy_from_slice(&format::encode_header(m as u32, 72, total as u32));
    out[64..64 + m].copy_from_slice(&manifest);
    out[64 + m..64 + m + 8].copy_from_slice(&check::key_id(&kp.pk));
    out[64 + m + 8..64 + m + 72].copy_from_slice(&sig[..]);
    for (p, e) in parts.iter().zip(&entries) {
        out[e.offset as usize..e.offset as usize + p.data.len()].copy_from_slice(&p.data);
    }
    out
}

fn standard() -> Vec<Part> {
    vec![
        part(Kind::Main, Target::board("rt1176-visioncb"), 20_000, 1),
        part(Kind::Panel, Target::board("pico2"), 9_000, 2),
        part(Kind::Radio, Target::Module { type_id: 1, hw_rev_min: 0, hw_rev_max: 2 }, 5_000, 3),
        part(Kind::IoModule, Target::Module { type_id: 7, hw_rev_min: 1, hw_rev_max: 1 }, 100, 4),
        part(Kind::Pack, Target::board("teensy40-pack"), 4096, 5),
    ]
}

fn run(pkg: &[u8], keys: &[TrustedKey]) -> Result<(), Fail> {
    let (mut c, head) = Check::new(pkg, MAX, keys)?;
    c.run(pkg, &head)
}

/// Rewrite the header's CRC after a test edits it.
fn fix_crc(pkg: &mut [u8]) {
    let c = format::crc32(&pkg[..60]);
    pkg[60..64].copy_from_slice(&c.to_le_bytes());
}

#[test]
fn good_package_parses_and_checks() {
    let kp = pair(9);
    let pkg = build(&standard(), &[], &kp);
    let head = format::parse(&pkg, MAX).unwrap();
    assert_eq!(head.entry_count, 5);
    let kinds: Vec<Kind> = head.entries().map(|e| e.kind).collect();
    assert_eq!(kinds, [Kind::Main, Kind::Panel, Kind::Radio, Kind::IoModule, Kind::Pack]);
    for e in head.entries() {
        assert_eq!(e.offset as usize % ALIGN, 0);
    }
    assert_eq!(head.info.rack_board_name(), b"rt1176-visioncb");
    assert_eq!(head.find(Kind::Panel).unwrap().1.target.board_name(), b"pico2");
    assert_eq!(run(&pkg, &[trusted(&kp, true)]), Ok(()));
}

#[test]
fn checks_in_bounded_steps() {
    let kp = pair(3);
    let pkg = build(&standard(), &[], &kp);
    let (mut c, head) = Check::new(&pkg, MAX, &[trusted(&kp, true)]).unwrap();
    let v = loop {
        if let Some(v) = c.step(&pkg, &head) {
            break v;
        }
    };
    assert_eq!(v, Ok(()));
    // manifest chunks + signature pieces + payload chunks: hundreds of steps, none unbounded
    assert!(c.steps > 300, "{}", c.steps);
}

#[test]
fn refusals() {
    let kp = pair(1);
    let keys = [trusted(&kp, true)];
    let good = build(&standard(), &[], &kp);
    let head = format::parse(&good, MAX).unwrap();
    let panel_off = head.entry(1).offset as usize;
    let m = head.manifest.len();

    // a payload byte changed
    let mut p = good.clone();
    p[panel_off + 17] ^= 1;
    assert_eq!(run(&p, &keys), Err(Fail::Hash(1)));
    // ... unless only the others are hashed (a caller holding only some payloads)
    let (mut c, h) = Check::new(&p, MAX, &keys).unwrap();
    c.only(!(1 << 1));
    assert_eq!(c.run(&p, &h), Ok(()));
    let (mut c, h) = Check::new(&p, MAX, &keys).unwrap();
    c.only(0);
    assert_eq!(c.run(&p, &h), Ok(()));
    // the last payload's last byte
    let mut p = good.clone();
    let n = p.len();
    p[n - 1] ^= 0x80;
    assert_eq!(run(&p, &keys), Err(Fail::Hash(4)));
    // a manifest byte (the package version): the signature no longer verifies
    let mut p = good.clone();
    p[64 + 1] ^= 1;
    assert_eq!(run(&p, &keys), Err(Fail::BadSignature));
    // a signature byte
    let mut p = good.clone();
    p[64 + m + 8 + 5] ^= 1;
    assert_eq!(run(&p, &keys), Err(Fail::BadSignature));
    // a verdict is kept: more steps after a refusal give the same refusal, never a pass
    // (review 2026-10-27)
    let (mut c, h) = Check::new(&p, MAX, &keys).unwrap();
    assert_eq!(c.run(&p, &h), Err(Fail::BadSignature));
    for _ in 0..3 {
        assert_eq!(c.step(&p, &h), Some(Err(Fail::BadSignature)));
    }
    assert!(!c.signature_done());
    let mut q = good.clone();
    q[panel_off + 17] ^= 1;
    let (mut c, h) = Check::new(&q, MAX, &keys).unwrap();
    assert_eq!(c.run(&q, &h), Err(Fail::Hash(1)));
    assert_eq!(c.step(&q, &h), Some(Err(Fail::Hash(1))));
    // the key id of a key nobody trusts
    assert_eq!(run(&good, &[trusted(&pair(2), true)]).err(), Some(Fail::UnknownKey));
    // signed by another key that claims the trusted key's id
    let mut p = build(&standard(), &[], &pair(2));
    p[64 + m..64 + m + 8].copy_from_slice(&check::key_id(&kp.pk));
    assert_eq!(run(&p, &keys), Err(Fail::BadSignature));
    // truncated anywhere: refused before any check step
    for cut in [10, 64, 64 + m, 64 + m + 71, panel_off, good.len() - 1] {
        assert!(matches!(run(&good[..cut], &keys), Err(Fail::Package(Error::Short))), "cut {cut}");
    }
    // the header's CRC
    let mut p = good.clone();
    p[13] ^= 1;
    assert_eq!(run(&p, &keys), Err(Fail::Package(Error::HeaderCrc)));
    // too big for the caller
    assert_eq!(Check::new(&good, good.len() - 1, &keys).err(), Some(Fail::Package(Error::TotalLen)));
    // an owner key may not sign a radio image
    assert_eq!(run(&good, &[trusted(&kp, false)]), Err(Fail::NeedsProjectKey(2)));
    let mut parts = standard();
    parts.remove(2);
    parts[0].flags = flag::PROJECT_KEY_ONLY;
    let p = build(&parts, &[], &kp);
    assert_eq!(run(&p, &[trusted(&kp, false)]), Err(Fail::NeedsProjectKey(0)));
    parts[0].flags = 0;
    let p = build(&parts, &[], &kp);
    assert_eq!(run(&p, &[trusted(&kp, false)]), Ok(()));
}

/// Edit the manifest (then re-sign, so only the parser can refuse it).
fn edit(kp: &KeyPair, f: impl Fn(&mut Vec<u8>, usize)) -> Result<(), Fail> {
    let mut p = build(&standard(), &[], kp);
    let m = format::parse(&p, MAX).unwrap().manifest.len();
    f(&mut p, m);
    let manifest = p[64..64 + m].to_vec();
    let sig = kp.sk.sign(&manifest, None);
    p[64 + m + 8..64 + m + 72].copy_from_slice(&sig[..]);
    fix_crc(&mut p);
    run(&p, &[trusted(kp, true)])
}

fn entry_at(i: usize) -> usize {
    64 + format::PACKAGE_BYTES + i * format::ENTRY_BYTES
}

#[test]
fn parser_fails_closed() {
    let kp = pair(5);
    let e = |f: &dyn Fn(&mut Vec<u8>, usize)| edit(&kp, f).err();
    let pk = |x| Some(Fail::Package(x));
    // misaligned payload
    assert_eq!(e(&|p, _| p[entry_at(1) + 34] = 1), pk(Error::EntryPlacement));
    // overlapping payloads: the panel moved onto the main's
    assert_eq!(
        e(&|p, _| {
            let main = p[entry_at(0) + 34..entry_at(0) + 38].to_vec();
            p[entry_at(1) + 34..entry_at(1) + 38].copy_from_slice(&main);
        }),
        pk(Error::EntryPlacement)
    );
    // a payload inside the head
    assert_eq!(e(&|p, _| p[entry_at(0) + 34..entry_at(0) + 38].copy_from_slice(&0u32.to_le_bytes())), pk(Error::EntryPlacement));
    // a length past total_len
    assert_eq!(e(&|p, _| p[entry_at(4) + 38..entry_at(4) + 42].copy_from_slice(&5000u32.to_le_bytes())), pk(Error::EntryLength));
    // stored and image lengths disagree without compression
    assert_eq!(e(&|p, _| p[entry_at(4) + 74] ^= 1), pk(Error::EntryLength));
    // a length wrapping the offset
    assert_eq!(
        e(&|p, _| {
            p[entry_at(4) + 38..entry_at(4) + 42].copy_from_slice(&u32::MAX.to_le_bytes());
            p[entry_at(4) + 74..entry_at(4) + 78].copy_from_slice(&u32::MAX.to_le_bytes());
        }),
        pk(Error::EntryPlacement)
    );
    // unknown kind, flag, reserved bytes, a bad board name, hardware revisions backwards
    assert_eq!(e(&|p, _| p[entry_at(2)] = 9), pk(Error::EntryKind));
    assert_eq!(e(&|p, _| p[entry_at(2) + 1] = 0x80), pk(Error::EntryFlags));
    assert_eq!(e(&|p, _| p[entry_at(2) + 2] = 1), pk(Error::Reserved));
    assert_eq!(e(&|p, _| p[entry_at(2) + 127] = 1), pk(Error::Reserved));
    assert_eq!(e(&|p, _| p[entry_at(1) + 4 + 7] = b'x'), pk(Error::EntryTarget));
    assert_eq!(e(&|p, _| p[entry_at(1) + 4] = 0), pk(Error::EntryTarget));
    assert_eq!(e(&|p, _| p[entry_at(2) + 4 + 2] = 3), pk(Error::EntryTarget));
    assert_eq!(e(&|p, _| p[entry_at(0) + 30] = 5), pk(Error::EntryIface));
    // two panels
    assert_eq!(e(&|p, _| p[entry_at(4)] = Kind::Panel as u8), pk(Error::Duplicate));
    // the counts and manifest_len disagree; zero entries
    assert_eq!(e(&|p, _| p[64 + 44] = 4), pk(Error::ManifestLen));
    assert_eq!(e(&|p, _| p[64 + 44] = 0), pk(Error::EntryCount));
    assert_eq!(e(&|p, _| p[64 + 50] = 1), pk(Error::Reserved));
    assert_eq!(e(&|p, _| p[64 + 18] = 0), pk(Error::RackBoard));
    // header fields
    let good = build(&standard(), &[], &kp);
    let hdr = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut p = good.clone();
        f(&mut p);
        fix_crc(&mut p);
        format::parse(&p, MAX).err()
    };
    assert_eq!(hdr(&|p| p[0] = b'X'), Some(Error::Magic));
    assert_eq!(hdr(&|p| p[8] = 2), Some(Error::Format));
    assert_eq!(hdr(&|p| p[10] = 65), Some(Error::HeaderLen));
    assert_eq!(hdr(&|p| p[16] = 71), Some(Error::SigLen));
    assert_eq!(hdr(&|p| p[30] = 1), Some(Error::Reserved));
    assert_eq!(hdr(&|p| p[20..24].copy_from_slice(&(good.len() as u32 + 1).to_le_bytes())), Some(Error::TotalLen));
    assert_eq!(hdr(&|p| p[20..24].copy_from_slice(&(good.len() as u32 - 1).to_le_bytes())), Some(Error::EntryPlacement));
    assert_eq!(hdr(&|p| p[12] = 0), Some(Error::ManifestLen));
}

#[test]
fn requires_round_trip() {
    let kp = pair(6);
    let reqs = [Require { kind: Kind::Radio, target: Target::Module { type_id: 1, hw_rev_min: 0, hw_rev_max: 255 }, min: Version::new(1, 2, 0, 0) }];
    let pkg = build(&standard(), &reqs, &kp);
    let head = format::parse(&pkg, MAX).unwrap();
    assert_eq!(head.require_count, 1);
    assert_eq!(head.require(0), reqs[0]);
    assert_eq!(run(&pkg, &[trusted(&kp, true)]), Ok(()));
}

#[test]
fn fingerprint_format() {
    assert_eq!(&check::fingerprint(&[0x43, 0x46, 0xFA, 0x3B, 0xA9, 0x11, 0x90, 0x19]), b"4346-FA3B-A911-9019");
    // the compiled-in development key is the one the fingerprint in keys.rs names
    let id = check::key_id(&crate::keys::DEV_KEY.public);
    assert_eq!(&check::fingerprint(&id), b"4346-FA3B-A911-9019");
}

/// `SteppedVerify` agrees with the crate's own `verify` on good, altered and malformed
/// signatures, and no step does more than a bounded piece of work.
#[test]
fn stepped_verify_matches_verify() {
    let mut x = 0x1234_5678u32;
    let mut rnd = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x
    };
    for round in 0..40 {
        let kp = pair(round as u8 + 20);
        let msg: Vec<u8> = (0..(rnd() % 700)).map(|_| rnd() as u8).collect();
        let mut sig = *kp.sk.sign(&msg, None);
        let mut m2 = msg.clone();
        match round % 5 {
            0 => {}
            1 if !m2.is_empty() => m2[rnd() as usize % msg.len()] ^= 1 << (rnd() % 8),
            2 => sig[rnd() as usize % 32] ^= 1 << (rnd() % 8),
            3 => sig[32 + rnd() as usize % 32] ^= 1 << (rnd() % 8),
            _ => sig[63] |= 0xF0, // s not canonical
        }
        let pk = PublicKey::new(*kp.pk);
        let s = Signature::new(sig);
        let want = pk.verify(&m2, &s);
        let got = match SteppedVerify::new(&pk, &s) {
            Err(e) => Err(e),
            Ok(mut v) => {
                for c in m2.chunks(37) {
                    v.absorb(c);
                }
                let mut steps = 0;
                loop {
                    steps += 1;
                    if let Some(r) = v.step(8) {
                        break r;
                    }
                    assert!(steps < 2000);
                }
            }
        };
        assert_eq!(got, want, "round {round}");
    }
    // a public key that is not a point, and a small-order one
    let bad = PublicKey::new([0xFF; 32]);
    let s = Signature::new([0; 64]);
    assert_eq!(SteppedVerify::new(&bad, &s).err(), bad.verify(b"", &s).err());
    let mut ident = [0u8; 32];
    ident[0] = 1;
    let small = PublicKey::new(ident);
    let mut v = SteppedVerify::new(&small, &s).unwrap();
    let r = loop {
        if let Some(r) = v.step(8) {
            break r;
        }
    };
    assert_eq!(Err(r.unwrap_err()), small.verify(b"", &s));
}

/// A package made by the host tool (`tools/osrf_pkg.py`, test seed, fixed time): the two
/// implementations of the layout agree.  Regenerate with
/// `python3 tools/test_osrf_pkg.py --write-fixture core/fw_package/src/fixture.osrfpkg`.
#[test]
fn host_tool_fixture() {
    let pkg = include_bytes!("fixture.osrfpkg");
    let seed = [0x42u8; 32];
    let kp = KeyPair::from_seed(Seed::new(seed));
    let head = format::parse(pkg, MAX).unwrap();
    assert_eq!(head.info.rack_board_name(), b"rt1176-visioncb");
    assert_eq!(head.entry_count, 3);
    assert_eq!(head.entry(0).kind, Kind::Main);
    assert_eq!(head.entry(1).kind, Kind::Panel);
    assert_eq!(head.entry(2).kind, Kind::Radio);
    assert_eq!(head.entry(1).version, Version::new(0, 1, 0, 3));
    assert_eq!(run(pkg, &[trusted(&kp, true)]), Ok(()));
}
