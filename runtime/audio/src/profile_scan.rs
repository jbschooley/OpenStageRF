// SPDX-License-Identifier: AGPL-3.0-or-later
//! A pack finding its rack's radio profile (`docs/link/mode_profile_id.md` MP4).
//!
//! A radio profile (modulation, rate, block framing) is never named on air (no
//! broadcast field chooses the control channel's modulation).  The rack's
//! operator picks one and the rack retunes at a period of its own choosing; a pack that loses
//! the rack tries the radio profiles of **its own configured list** on the same frequency, the
//! last one it locked on first (what the pack learned itself, never a
//! list from the rack), and stays on one only once a beacon verifies there (magic,
//! tag and fingerprint).  Both of a pack's radios take every retune together, and
//! the pack never transmits.
//!
//! Pure logic on the pack's own microsecond clock: the runtime feeds it what the radios and
//! the audio task saw and applies the [`ScanAction`]s it returns
//! (`osrf_phy_api::Phy::set_radio_profile` on every radio).

use osrf_link_mode::radio::RadioProfileId;

/// Most radio profiles a pack's list holds.
pub const MAX_PROFILES: usize = 8;

/// The scan's timing, microseconds.  The defaults are design values, not bench measurements:
/// `sync_dwell_us` is what a radio needs after a retune to find the stream's sync words if the
/// rack is there (UNVERIFIED on hardware, see the bench plan in the design doc).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanConfig {
    /// Locked, nothing good this long: the rack is gone from this profile; start scanning.
    pub lock_timeout_us: u32,
    /// On a candidate with no block at all this long: next candidate.
    pub sync_dwell_us: u32,
    /// On a candidate where blocks arrive but no beacon has verified this long: next candidate.
    /// Two in-band beacon windows (300 periods each) and the beacon's own length.
    pub verify_dwell_us: u32,
}

impl ScanConfig {
    pub const DEFAULT: ScanConfig = ScanConfig {
        lock_timeout_us: 250_000,
        sync_dwell_us: 10_000,
        verify_dwell_us: 250_000,
    };
}

/// What the runtime must do now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanAction {
    /// Run every radio on this profile from now.
    Retune(RadioProfileId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanState {
    /// On the rack's profile: good blocks or beacons keep coming.
    Locked,
    /// Trying candidate `idx` of the scan order since `since_us`; `synced` once a block arrived.
    Searching {
        idx: usize,
        since_us: u64,
        synced: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanStats {
    /// Times the lock was lost and a scan began.
    pub scans: u32,
    /// Retunes asked for.
    pub retunes: u32,
    /// Candidates given up on without a block / with blocks but no beacon.
    pub no_sync: u32,
    pub no_beacon: u32,
    /// Locks found by a scan, and how long the last scan took (lock lost to beacon verified).
    pub locks: u32,
    pub last_scan_us: u64,
    /// The last scan's time on the profile it locked on: from moving there (the retune asked
    /// for, or the scan's start if it was the first tried) to the beacon verifying.
    pub last_verify_us: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct ProfileScan {
    list: [RadioProfileId; MAX_PROFILES],
    n: usize,
    /// The scan order's first entry: the profile last locked on.
    last_good: RadioProfileId,
    current: RadioProfileId,
    state: ScanState,
    last_ok_us: u64,
    scan_began_us: u64,
    cfg: ScanConfig,
    pub stats: ScanStats,
}

impl ProfileScan {
    /// A pack configured for `list` (its own, in its order of preference; at most
    /// [`MAX_PROFILES`]), running `current` now and treating it as locked from `now_us`.
    pub fn new(
        list: &[RadioProfileId],
        current: RadioProfileId,
        cfg: ScanConfig,
        now_us: u64,
    ) -> Self {
        let mut l = [0; MAX_PROFILES];
        let n = list.len().min(MAX_PROFILES);
        l[..n].copy_from_slice(&list[..n]);
        ProfileScan {
            list: l,
            n,
            last_good: current,
            current,
            state: ScanState::Locked,
            last_ok_us: now_us,
            scan_began_us: now_us,
            cfg,
            stats: ScanStats::default(),
        }
    }
    pub fn current(&self) -> RadioProfileId {
        self.current
    }
    pub fn state(&self) -> ScanState {
        self.state
    }
    pub fn locked(&self) -> bool {
        self.state == ScanState::Locked
    }
    /// The scan order's length: the last good profile, then the list without it.
    fn order_len(&self) -> usize {
        1 + self.list[..self.n]
            .iter()
            .filter(|&&p| p != self.last_good)
            .count()
    }
    fn order(&self, idx: usize) -> RadioProfileId {
        if idx == 0 {
            return self.last_good;
        }
        self.list[..self.n]
            .iter()
            .copied()
            .filter(|&p| p != self.last_good)
            .nth(idx - 1)
            .unwrap_or(self.last_good)
    }
    /// A block arrived on the current profile (the radio found the stream's sync), good or not.
    pub fn on_block(&mut self, _now_us: u64) {
        if let ScanState::Searching { synced, .. } = &mut self.state {
            *synced = true;
        }
    }
    /// A block passed its tag on the current profile: proof of the rack while locked.  (While
    /// searching only a beacon locks.)
    pub fn on_good(&mut self, now_us: u64) {
        self.on_block(now_us);
        if self.locked() {
            self.last_ok_us = now_us;
        }
    }
    /// A beacon verified on the current profile: locked here.
    pub fn on_beacon(&mut self, now_us: u64) {
        if let ScanState::Searching { since_us, .. } = self.state {
            self.stats.locks = self.stats.locks.wrapping_add(1);
            self.stats.last_scan_us = now_us.saturating_sub(self.scan_began_us);
            self.stats.last_verify_us = now_us.saturating_sub(since_us);
        }
        self.state = ScanState::Locked;
        self.last_good = self.current;
        self.last_ok_us = now_us;
    }
    /// Time passes: the retune to make, if any.
    pub fn poll(&mut self, now_us: u64) -> Option<ScanAction> {
        match self.state {
            ScanState::Locked => {
                if now_us.saturating_sub(self.last_ok_us) > self.cfg.lock_timeout_us as u64 {
                    // lost: the scan starts on the profile it was on (a fade, not a switch, is
                    // the common case), with no retune
                    self.stats.scans = self.stats.scans.wrapping_add(1);
                    self.scan_began_us = self.last_ok_us;
                    self.state = ScanState::Searching {
                        idx: 0,
                        since_us: now_us,
                        synced: false,
                    };
                    self.current = self.last_good;
                }
                None
            }
            ScanState::Searching {
                idx,
                since_us,
                synced,
            } => {
                let dwell = if synced {
                    self.cfg.verify_dwell_us
                } else {
                    self.cfg.sync_dwell_us
                };
                if now_us.saturating_sub(since_us) <= dwell as u64 {
                    return None;
                }
                if synced {
                    self.stats.no_beacon = self.stats.no_beacon.wrapping_add(1);
                } else {
                    self.stats.no_sync = self.stats.no_sync.wrapping_add(1);
                }
                let next = (idx + 1) % self.order_len();
                self.state = ScanState::Searching {
                    idx: next,
                    since_us: now_us,
                    synced: false,
                };
                let p = self.order(next);
                if p == self.current {
                    return None;
                }
                self.current = p;
                self.stats.retunes = self.stats.retunes.wrapping_add(1);
                Some(ScanAction::Retune(p))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_lock_tries_the_last_profile_then_the_list_and_locks_on_a_beacon() {
        let cfg = ScanConfig::DEFAULT;
        let mut s = ProfileScan::new(&[1, 2, 3, 4], 3, cfg, 0);
        // good blocks keep it locked
        for t in (0..1_000_000u64).step_by(1000) {
            s.on_good(t);
            assert_eq!(s.poll(t), None);
        }
        // silence: after the timeout it searches, on profile 3 first, no retune
        let t0 = 1_000_000u64;
        let mut t = t0;
        let mut tried = std::vec::Vec::new();
        while t < t0 + 2_000_000 {
            if let Some(ScanAction::Retune(p)) = s.poll(t) {
                tried.push(p);
                if p == 2 {
                    break;
                }
            }
            t += 100;
        }
        assert_eq!(
            tried,
            [1, 2],
            "3 (the last good) first, then the list without it"
        );
        assert!(!s.locked());
        // the rack is on 2: blocks, then a beacon
        s.on_block(t + 1000);
        assert_eq!(
            s.poll(t + 50_000),
            None,
            "synced: it waits for a beacon, not the sync dwell"
        );
        s.on_beacon(t + 90_000);
        assert!(s.locked());
        assert_eq!(s.current(), 2);
        assert_eq!(s.stats.locks, 1);
        // next loss starts on 2
        let mut t = t + 90_000;
        let mut first = None;
        for _ in 0..10_000 {
            t += 100;
            if let Some(ScanAction::Retune(p)) = s.poll(t) {
                first = Some(p);
                break;
            }
        }
        assert_eq!(first, Some(1), "2 tried first in place, then 1");
    }

    #[test]
    fn synced_but_no_beacon_moves_on_after_the_verify_dwell() {
        let cfg = ScanConfig::DEFAULT;
        let mut s = ProfileScan::new(&[1, 2], 1, cfg, 0);
        let mut t = cfg.lock_timeout_us as u64 + 1;
        assert_eq!(s.poll(t), None);
        assert!(!s.locked());
        // blocks keep arriving (another system on profile 1), no beacon of ours
        let mut retuned_at = None;
        while t < 1_000_000 {
            t += 1000;
            s.on_block(t);
            if s.poll(t).is_some() {
                retuned_at = Some(t);
                break;
            }
        }
        let at = retuned_at.unwrap();
        assert!(at > cfg.lock_timeout_us as u64 + cfg.verify_dwell_us as u64);
        assert_eq!(s.current(), 2);
        assert_eq!(s.stats.no_beacon, 1);
    }

    #[test]
    fn a_list_of_one_never_retunes() {
        let mut s = ProfileScan::new(&[1], 1, ScanConfig::DEFAULT, 0);
        for t in (0..5_000_000u64).step_by(500) {
            assert_eq!(s.poll(t), None);
        }
        assert!(s.stats.scans == 1 && s.stats.retunes == 0);
    }
}
