// SPDX-License-Identifier: AGPL-3.0-or-later
//! A staged package's check in bounded steps (docs/FIRMWARE_UPDATE_PACKAGES.md §4): the head
//! parsed ([`crate::format::parse`]), the signer looked up among the trusted keys, the Ed25519
//! signature over the manifest verified (`ed25519_compact::SteppedVerify`), then every payload's
//! SHA-256 against its entry.  Each [`Check::step`] does one piece: a chunk of the manifest
//! hashed, a few field operations of the signature, or a chunk of a payload hashed, so a caller
//! on a cooperative executor can run it between time-critical work.
//!
//! What the check does not decide is the caller's: the rack's board, the targets present, what
//! is the same as what runs (`osrf-profile-rt1176-rack-app` `pkg.rs`).
use ed25519_compact::{PublicKey, Signature, SteppedVerify};
use sha2::{Digest, Sha256};

use crate::format::{self, flag, Head, Kind};
use crate::keys::TrustedKey;

/// Bytes hashed per step (manifest or payload).
pub const CHUNK: usize = 256;
/// Field operations per signature step (one bit of the scalar multiplication is about twenty,
/// whatever this says).
pub const SIG_OPS: u32 = 8;

/// Why a package was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    /// The container itself ([`format::Error`]).
    Package(format::Error),
    /// Signed by a key this rack does not trust.
    UnknownKey,
    /// The signature does not verify (or is malformed).
    BadSignature,
    /// Entry `n` needs a project key (a radio image, or flagged so) and an owner key signed it.
    NeedsProjectKey(u8),
    /// Entry `n`'s stored bytes do not hash to its `stored_sha256`.
    Hash(u8),
}

impl Fail {
    /// The control API's error code (docs §9).
    pub fn api_code(self) -> &'static str {
        match self {
            Fail::Package(format::Error::TotalLen) => "too_big",
            Fail::Package(_) | Fail::Hash(_) => "bad_package",
            Fail::UnknownKey => "untrusted_key",
            Fail::BadSignature | Fail::NeedsProjectKey(_) => "bad_signature",
        }
    }
    /// A number for a log line or a USB reply: the class in the high byte, the detail below.
    pub fn code(self) -> u32 {
        match self {
            Fail::Package(e) => 0x100 | e.code() as u32,
            Fail::UnknownKey => 0x200,
            Fail::BadSignature => 0x300,
            Fail::NeedsProjectKey(n) => 0x400 | n as u32,
            Fail::Hash(n) => 0x500 | n as u32,
        }
    }
}

enum Stage {
    /// Hashing the manifest into the signature check, `at` bytes so far.
    Absorb { at: usize },
    Signature,
    /// Hashing entry `entry`'s payload, `at` bytes so far.
    Payload { entry: usize, at: usize },
    /// The verdict, kept: a step after it returns the same one (review 2026-10-27: an `Ok` here
    /// turned a refusal into a pass on one more call).
    Done(Result<(), Fail>),
}

/// The check of one staged package (module comment).
pub struct Check {
    verify: SteppedVerify,
    sha: Sha256,
    stage: Stage,
    /// The signer: index into the caller's key list.
    pub signer: usize,
    pub steps: u32,
    /// The entries whose payloads are hashed (bit n: entry n; all by default, [`Check::only`]).
    mask: u32,
}

/// The `key_id` of a public key: the first 8 bytes of its SHA-256 (FU10).
pub fn key_id(public: &[u8; 32]) -> [u8; 8] {
    let h = Sha256::digest(public);
    let mut id = [0u8; 8];
    id.copy_from_slice(&h[..8]);
    id
}

/// The fingerprint shown to people, `XXXX-XXXX-XXXX-XXXX` (upper-case hex of the key_id).
pub fn fingerprint(id: &[u8; 8]) -> [u8; 19] {
    let mut out = [b'-'; 19];
    let hex = b"0123456789ABCDEF";
    let mut o = 0;
    for (i, b) in id.iter().enumerate() {
        if i > 0 && i % 2 == 0 {
            o += 1;
        }
        out[o] = hex[(b >> 4) as usize];
        out[o + 1] = hex[(b & 15) as usize];
        o += 2;
    }
    out
}

impl Check {
    /// Parse `package`'s head and find its signer among `keys`; the rest is [`Check::step`]'s.
    /// `package` must hold the whole package (`total_len` bytes) before any payload step.
    pub fn new<'a>(package: &'a [u8], max_total: usize, keys: &[TrustedKey]) -> Result<(Check, Head<'a>), Fail> {
        Self::new_split(package, package.len(), max_total, keys)
    }

    /// [`Check::new`] with the head parsed from `head` (a copy of the package's first bytes, at
    /// least the head: a caller whose package sits in slow memory keeps the head in fast memory)
    /// and the package `package_len` bytes long; [`Check::step`] then takes the package itself.
    pub fn new_split<'a>(head: &'a [u8], package_len: usize, max_total: usize, keys: &[TrustedKey]) -> Result<(Check, Head<'a>), Fail> {
        let head = format::parse(head, max_total).map_err(Fail::Package)?;
        if package_len < head.total_len as usize {
            return Err(Fail::Package(format::Error::Short));
        }
        let signer = keys.iter().position(|k| key_id(&k.public) == head.key_id).ok_or(Fail::UnknownKey)?;
        let key = &keys[signer];
        if !key.project {
            for (i, e) in head.entries().enumerate() {
                if e.kind == Kind::Radio || e.flags & flag::PROJECT_KEY_ONLY != 0 {
                    return Err(Fail::NeedsProjectKey(i as u8));
                }
            }
        }
        let verify = SteppedVerify::new(&PublicKey::new(key.public), &Signature::new(head.signature)).map_err(|_| Fail::BadSignature)?;
        Ok((Check { verify, sha: Sha256::new(), stage: Stage::Absorb { at: 0 }, signer, steps: 0, mask: u32::MAX }, head))
    }

    /// Hash only the payloads of the entries in `mask` (bit n: entry n): a caller that holds the
    /// others elsewhere, or not at all (the rack's NOR staging keeps only what it applies after
    /// a reset).  The signature is checked whatever this says.
    pub fn only(&mut self, mask: u32) {
        self.mask = mask;
    }

}

/// The first entry at or after `from` whose payload `mask` selects.
fn next_entry(mask: u32, head: &Head, from: usize) -> Option<usize> {
    (from..head.entry_count).find(|i| mask >> i & 1 != 0)
}

impl Check {

    /// One piece of the check (module comment); `Some(verdict)` once it is complete.  `package`
    /// and `head` as given to (returned by) [`Check::new`].
    pub fn step(&mut self, package: &[u8], head: &Head) -> Option<Result<(), Fail>> {
        self.steps += 1;
        match &mut self.stage {
            Stage::Done(v) => return Some(*v),
            Stage::Absorb { at } => {
                let m = head.manifest;
                let n = CHUNK.min(m.len() - *at);
                self.verify.absorb(&m[*at..*at + n]);
                *at += n;
                if *at == m.len() {
                    self.stage = Stage::Signature;
                }
            }
            Stage::Signature => match self.verify.step(SIG_OPS)? {
                Ok(()) => match next_entry(self.mask, head, 0) {
                    Some(entry) => self.stage = Stage::Payload { entry, at: 0 },
                    None => {
                        self.stage = Stage::Done(Ok(()));
                        return Some(Ok(()));
                    }
                },
                Err(_) => {
                    self.stage = Stage::Done(Err(Fail::BadSignature));
                    return Some(Err(Fail::BadSignature));
                }
            },
            Stage::Payload { entry, at } => {
                let e = head.entry(*entry);
                let len = e.stored_len as usize;
                let n = CHUNK.min(len - *at);
                // through a local copy: the caller's buffer may be uncached memory, read here
                // in one burst
                let mut buf = [0u8; CHUNK];
                let from = e.offset as usize + *at;
                buf[..n].copy_from_slice(&package[from..from + n]);
                self.sha.update(&buf[..n]);
                *at += n;
                if *at == len {
                    let got = core::mem::replace(&mut self.sha, Sha256::new()).finalize();
                    if got[..] != e.stored_sha256[..] {
                        let i = *entry as u8;
                        self.stage = Stage::Done(Err(Fail::Hash(i)));
                        return Some(Err(Fail::Hash(i)));
                    }
                    match next_entry(self.mask, head, *entry + 1) {
                        Some(next) => self.stage = Stage::Payload { entry: next, at: 0 },
                        None => {
                            self.stage = Stage::Done(Ok(()));
                            return Some(Ok(()));
                        }
                    }
                }
            }
        }
        None
    }

    /// The whole check at once (no time limit).
    pub fn run(&mut self, package: &[u8], head: &Head) -> Result<(), Fail> {
        loop {
            if let Some(v) = self.step(package, head) {
                return v;
            }
        }
    }

    /// The signature has verified (the payload hashes may still be running).
    pub fn signature_done(&self) -> bool {
        matches!(self.stage, Stage::Payload { .. } | Stage::Done(Ok(())) | Stage::Done(Err(Fail::Hash(_))))
    }
}

/// SHA-256 of `data` (a convenience for callers that compare an image with an entry).
pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Whether `kind` is one this phase applies (main and panel; the others are carried, parsed and
/// checked, and reported as not applied).
pub fn applied_in_phase_a(kind: Kind) -> bool {
    matches!(kind, Kind::Main | Kind::Panel)
}
