// SPDX-License-Identifier: AGPL-3.0-or-later
//! The keys a rack trusts to sign packages (FU12: project keys compiled in; owner keys from the
//! settings store are not built yet).
//!
//! **Only a DEVELOPMENT key is here.**  Its private half lives on the developer's machine
//! (`~/.osrf/signing/dev-ed25519.key`, never in the repository).  The product signing key's
//! custody is not decided yet; when it is, its public key goes into [`PROJECT_KEYS`] and the
//! development key comes out of product builds (the hook: this list, nothing else reads keys).

/// A key packages may be signed with.
#[derive(Clone, Copy, Debug)]
pub struct TrustedKey {
    pub name: &'static str,
    pub public: [u8; 32],
    /// A project key (may sign radio images, FU14); an owner key may not.
    pub project: bool,
}

/// The development project key, fingerprint 4346-FA3B-A911-9019 (generated 2026-10-27 with
/// `tools/rt1176_fw_update.py keygen`).  DEV ONLY: anyone with that developer machine's key
/// file can sign for every rack built with it.
pub const DEV_KEY: TrustedKey = TrustedKey {
    name: "DEV project key (development only)",
    public: [
        0x25, 0x4e, 0x51, 0x8d, 0x1b, 0xa8, 0x64, 0x3f, 0x98, 0xd2, 0xaa, 0x88, 0xfc, 0xea, 0x1e, 0x91,
        0x0e, 0xd5, 0xa7, 0xf8, 0x04, 0x61, 0x4f, 0x99, 0xcf, 0x5c, 0x74, 0x0f, 0xf1, 0xd4, 0x56, 0x3e,
    ],
    project: true,
};

/// The project keys compiled into this build (the product key joins here once it exists).
pub const PROJECT_KEYS: &[TrustedKey] = &[DEV_KEY];
