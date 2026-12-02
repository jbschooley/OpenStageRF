// SPDX-License-Identifier: AGPL-3.0-or-later
//! A staged firmware package's summary for the control API, and the front panel's own firmware
//! identity (docs/FIRMWARE_UPDATE_PACKAGES.md §9; the rack's `pkg.rs` and the M4's API).
//!
//! * [`Summary`]: the M7 writes it before it offers a checked package (`confirm::Board`, kind
//!   `RACK`) and clears it when the package is gone; the M4 shows it in `GET /api/v1/update`
//!   when its `crc` is the offer's.
//! * [`PanelIdent`]: the M4 writes what the panel's system INFO reply reports
//!   (`osrf_panel::system::Ident`); the M7 reads it to skip a package's panel image the panel
//!   already runs.
use core::sync::atomic::{AtomicU32, Ordering::*};

/// Components a [`Summary`] lists (a package may carry more; the rest are not listed).
pub const COMPONENTS: usize = 6;

/// What the rack will do with a component ([`Component::action`]).
pub mod action {
    /// Written when the package is applied.
    pub const UPDATE: u8 = 1;
    /// The target already runs this version and image: skipped.
    pub const SAME: u8 = 2;
    /// Carried and checked, not applied by this firmware (radio, I/O module, pack: phase A).
    pub const NOT_APPLIED: u8 = 3;
}

/// A version as the package carries it: major, minor, patch, build.
pub type Version = (u16, u16, u16, u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Component {
    /// `osrf_fw_package::format::Kind` as a number (1 main, 2 panel, 3 radio, 4 I/O module, 5 pack).
    pub kind: u8,
    pub action: u8,
    pub to: Version,
    /// What the target runs now, when the rack knows.
    pub from: Option<Version>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Info {
    /// The CRC-32 the package was staged with (the offer's `crc`).
    pub crc: u32,
    pub version: Version,
    /// The signer's key id (its fingerprint's bytes).
    pub signer: [u8; 8],
    pub count: u8,
    pub components: [Component; COMPONENTS],
}

const WORDS: usize = 8 + COMPONENTS * 7;

/// The shared words ([`Summary::publish`], [`Summary::read`]); `valid` written last.
pub struct Summary {
    valid: AtomicU32,
    w: [AtomicU32; WORDS],
}

impl Default for Summary {
    fn default() -> Self {
        Self::new()
    }
}

fn mm(v: Version) -> u32 {
    v.0 as u32 | (v.1 as u32) << 16
}

impl Summary {
    pub const fn new() -> Self {
        Summary { valid: AtomicU32::new(0), w: [const { AtomicU32::new(0) }; WORDS] }
    }

    /// M7: the package now offered (`None`: none).
    pub fn publish(&self, i: Option<&Info>) {
        self.valid.store(0, Release);
        let Some(i) = i else { return };
        let mut v = [0u32; WORDS];
        v[0] = i.crc;
        v[1] = mm(i.version);
        v[2] = i.version.2 as u32 | (i.count as u32) << 16;
        v[3] = i.version.3;
        v[4] = u32::from_le_bytes(i.signer[0..4].try_into().unwrap());
        v[5] = u32::from_le_bytes(i.signer[4..8].try_into().unwrap());
        for (k, c) in i.components.iter().enumerate().take(i.count.min(COMPONENTS as u8) as usize) {
            let b = 8 + k * 7;
            let f = c.from.unwrap_or_default();
            v[b] = c.kind as u32 | (c.action as u32) << 8 | (c.from.is_some() as u32) << 16;
            v[b + 1] = mm(c.to);
            v[b + 2] = c.to.2 as u32;
            v[b + 3] = c.to.3;
            v[b + 4] = mm(f);
            v[b + 5] = f.2 as u32;
            v[b + 6] = f.3;
        }
        for (a, x) in self.w.iter().zip(v) {
            a.store(x, Relaxed);
        }
        self.valid.store(1, Release);
    }

    /// M4: the package summary, if one is published.
    pub fn read(&self) -> Option<Info> {
        crate::invalidate_of(self);
        if self.valid.load(Acquire) != 1 {
            return None;
        }
        let v: [u32; WORDS] = core::array::from_fn(|k| self.w[k].load(Relaxed));
        let ver = |a: u32, b: u32, c: u32| (a as u16, (a >> 16) as u16, b as u16, c);
        let mut i = Info {
            crc: v[0],
            version: ver(v[1], v[2], v[3]),
            count: ((v[2] >> 16) as u8).min(COMPONENTS as u8),
            ..Info::default()
        };
        i.signer[0..4].copy_from_slice(&v[4].to_le_bytes());
        i.signer[4..8].copy_from_slice(&v[5].to_le_bytes());
        for k in 0..i.count as usize {
            let b = 8 + k * 7;
            i.components[k] = Component {
                kind: v[b] as u8,
                action: (v[b] >> 8) as u8,
                to: ver(v[b + 1], v[b + 2], v[b + 3]),
                from: (v[b] >> 16 & 1 != 0).then(|| ver(v[b + 4], v[b + 5], v[b + 6])),
            };
        }
        crate::invalidate_of(&self.valid);
        (self.valid.load(Acquire) == 1).then_some(i)
    }
}

/// The panel's identity as its INFO reply reports it (`osrf_panel::system::Ident`'s fields).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Ident {
    pub major: u8,
    pub minor: u8,
    pub patch: u8,
    pub build: u32,
    pub board: u8,
    pub sha: [u8; 5],
}

/// The shared words: `[present | board << 8 | sha[4] << 16, major | minor << 8 | patch << 16,
/// build, sha[0..4]]`.
pub struct PanelIdent {
    w: [AtomicU32; 4],
}

impl Default for PanelIdent {
    fn default() -> Self {
        Self::new()
    }
}

impl PanelIdent {
    pub const fn new() -> Self {
        PanelIdent { w: [const { AtomicU32::new(0) }; 4] }
    }
    /// M4: what the panel reports now (`None`: no panel, or one that reports none).
    pub fn publish(&self, i: Option<Ident>) {
        let Some(i) = i else {
            self.w[0].store(0, Release);
            return;
        };
        let want = [
            1 | (i.board as u32) << 8 | (i.sha[4] as u32) << 16,
            i.major as u32 | (i.minor as u32) << 8 | (i.patch as u32) << 16,
            i.build,
            u32::from_le_bytes([i.sha[0], i.sha[1], i.sha[2], i.sha[3]]),
        ];
        if (0..4).all(|k| self.w[k].load(Relaxed) == want[k]) {
            return;
        }
        self.w[0].store(0, Release);
        for k in 1..4 {
            self.w[k].store(want[k], Relaxed);
        }
        self.w[0].store(want[0], Release);
    }
    /// M7: the panel's identity, if the M4 has one.
    pub fn read(&self) -> Option<Ident> {
        let w0 = self.w[0].load(Acquire);
        if w0 & 1 == 0 {
            return None;
        }
        let v = self.w[1].load(Relaxed);
        let s = self.w[3].load(Relaxed).to_le_bytes();
        let i = Ident {
            major: v as u8,
            minor: (v >> 8) as u8,
            patch: (v >> 16) as u8,
            build: self.w[2].load(Relaxed),
            board: (w0 >> 8) as u8,
            sha: [s[0], s[1], s[2], s[3], (w0 >> 16) as u8],
        };
        (self.w[0].load(Acquire) == w0).then_some(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_round_trip() {
        let s = Summary::new();
        assert_eq!(s.read(), None);
        let mut i = Info { crc: 0xDEAD_BEEF, version: (0, 2, 1, 9), signer: [1, 2, 3, 4, 5, 6, 7, 8], count: 3, ..Info::default() };
        i.components[0] = Component { kind: 1, action: action::UPDATE, to: (0, 1, 0, 9), from: Some((0, 1, 0, 8)) };
        i.components[1] = Component { kind: 2, action: action::SAME, to: (0, 1, 0, 3), from: Some((0, 1, 0, 3)) };
        i.components[2] = Component { kind: 3, action: action::NOT_APPLIED, to: (1, 2, 0, 0), from: None };
        s.publish(Some(&i));
        assert_eq!(s.read(), Some(i));
        s.publish(None);
        assert_eq!(s.read(), None);
    }

    #[test]
    fn panel_ident_round_trip() {
        let p = PanelIdent::new();
        assert_eq!(p.read(), None);
        let i = Ident { major: 0, minor: 1, patch: 0, build: 4, board: 2, sha: [9, 8, 7, 6, 5] };
        p.publish(Some(i));
        assert_eq!(p.read(), Some(i));
        p.publish(None);
        assert_eq!(p.read(), None);
    }
}
