// SPDX-License-Identifier: AGPL-3.0-or-later
//! The M4's Ethernet status for the M7's log (the rack's `http-api` feature,
//! `docs/control/VISIONCB_HTTP_API.md` §7 stage B).  The M4 writes every field; the M7 only reads
//! them for its `net:` line.  All zero when the M4 image has no network (the default build).

use core::sync::atomic::AtomicU32;

/// [`Net::state`] values.
pub mod state {
    /// No network in this M4 image (or not started yet).
    pub const OFF: u32 = 0;
    /// MAC and PHY being brought up.
    pub const INIT: u32 = 1;
    /// No PHY answered on MDIO (every address read back 0xFFFF or 0).
    pub const NO_PHY: u32 = 2;
    /// PHY found, no link.
    pub const LINK_DOWN: u32 = 3;
    /// Link up, no IPv4 address yet (DHCP running).
    pub const LINK_UP: u32 = 4;
    /// Link up with an IPv4 address (DHCP lease or the static address).
    pub const BOUND: u32 = 5;
    /// The MAC did not come out of its reset.
    pub const MAC_FAIL: u32 = 6;
}

/// [`Net::dhcp`] values.
pub mod dhcp {
    pub const OFF: u32 = 0;
    /// The static address is in use (no DHCP client).
    pub const STATIC: u32 = 1;
    /// Discovering / requesting.
    pub const SEARCHING: u32 = 2;
    /// A lease is held.
    pub const BOUND: u32 = 3;
}

#[repr(C)]
pub struct Net {
    /// [`state`] value.
    pub state: AtomicU32,
    /// The MAC address: bytes 0..4 big-endian in `mac_hi`, bytes 4..6 in the high half of `mac_lo`.
    pub mac_hi: AtomicU32,
    pub mac_lo: AtomicU32,
    /// The raw OCOTP words the MAC was derived from.
    pub uid0: AtomicU32,
    pub uid1: AtomicU32,
    /// PHY: MDIO address (0xFF none), ID (reg 2 << 16 | reg 3), BMSR (reg 1), the KSZ9031's
    /// PHY control (reg 0x1F: speed and duplex status).
    pub phy_addr: AtomicU32,
    pub phy_id: AtomicU32,
    pub phy_bmsr: AtomicU32,
    pub phy_ctrl: AtomicU32,
    /// Link: Mb/s (0 down), 1 full duplex; times it came up.
    pub speed: AtomicU32,
    pub full_duplex: AtomicU32,
    pub link_ups: AtomicU32,
    /// Times the M4 started the MAC again with the link up: it had disabled itself (a DMA bus
    /// error) or its transmit ring stayed full for a second.
    pub mac_restarts: AtomicU32,
    /// [`dhcp`] value, leases taken.
    pub dhcp: AtomicU32,
    pub leases: AtomicU32,
    /// IPv4 address and gateway, big-endian (a.b.c.d = a << 24 ...), prefix length.
    pub ipv4: AtomicU32,
    pub prefix: AtomicU32,
    pub gateway: AtomicU32,
    /// Frames the driver handed to / took from smoltcp; receive descriptors with an error
    /// (dropped); transmit descriptors with an error.
    pub rx_frames: AtomicU32,
    pub tx_frames: AtomicU32,
    pub rx_errors: AtomicU32,
    pub tx_errors: AtomicU32,
    /// The MAC's own counters (MIB): frames received OK, CRC errors, dropped for want of a
    /// descriptor, frames sent OK.
    pub mib_rx_ok: AtomicU32,
    pub mib_rx_crc: AtomicU32,
    pub mib_rx_drop: AtomicU32,
    pub mib_tx_ok: AtomicU32,
    /// Network passes of the M4 loop; the longest one in microseconds over the last whole 5 s
    /// window of the M4's clock, and since boot.
    pub polls: AtomicU32,
    pub poll_max_us: AtomicU32,
    pub poll_max_ever_us: AtomicU32,
    /// Longest MDIO transaction in microseconds (link checks every 500 ms).
    pub mdio_max_us: AtomicU32,
    /// The API server (stage C): HTTP requests taken, WebSocket clients now and ever opened,
    /// WebSocket messages taken, `changed` messages and meter frames sent, connections answered
    /// `503`, WebSocket clients dropped for not reading.
    pub http_requests: AtomicU32,
    pub ws_clients: AtomicU32,
    pub ws_opened: AtomicU32,
    pub ws_messages: AtomicU32,
    pub changed_sent: AtomicU32,
    pub meter_frames: AtomicU32,
    pub refused_503: AtomicU32,
    pub dropped_clients: AtomicU32,
    /// API requests to the M7 (wire v2): sent, answered, refused by the M7; requests pending in
    /// the API now.
    pub api_sent: AtomicU32,
    pub api_answers: AtomicU32,
    pub api_refused: AtomicU32,
    pub api_pending: AtomicU32,
    /// The M4's stack never touched since boot (bytes, from a painted pattern), lowest seen.
    pub stack_free: AtomicU32,
}

/// The network setting in the M7's settings store (`/config/network`): the M7 writes it, the M4
/// reads it at start (DHCP or the static address) and for the API.  A sequence lock: `seq` is
/// odd while the M7 writes, even (and not 0) once a setting is there.
#[repr(C)]
pub struct Stored {
    pub seq: AtomicU32,
    /// 1 DHCP, 0 static.
    pub dhcp: AtomicU32,
    /// Big-endian a.b.c.d, as [`Net::ipv4`].
    pub ip: AtomicU32,
    pub prefix: AtomicU32,
    pub gateway: AtomicU32,
    /// Big-endian a.b.c.d, 0 = none.
    pub dns: AtomicU32,
    /// 1 = networking off.
    pub off: AtomicU32,
}

/// One consistent read of [`Stored`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredSetting {
    pub dhcp: bool,
    pub ip: u32,
    pub prefix: u32,
    pub gateway: u32,
    pub dns: u32,
    pub off: bool,
}

impl Stored {
    pub const fn new() -> Stored {
        Stored {
            seq: AtomicU32::new(0),
            dhcp: AtomicU32::new(0),
            ip: AtomicU32::new(0),
            prefix: AtomicU32::new(0),
            gateway: AtomicU32::new(0),
            dns: AtomicU32::new(0),
            off: AtomicU32::new(0),
        }
    }

    /// M7: publish a setting.
    pub fn publish(&self, s: StoredSetting) {
        use core::sync::atomic::Ordering::{Relaxed, Release};
        let seq = self.seq.load(Relaxed);
        let start = if seq % 2 == 0 { seq.wrapping_add(1) } else { seq };
        self.seq.store(start, Release);
        core::sync::atomic::fence(Release);
        self.dhcp.store(s.dhcp as u32, Relaxed);
        self.ip.store(s.ip, Relaxed);
        self.prefix.store(s.prefix, Relaxed);
        self.gateway.store(s.gateway, Relaxed);
        self.dns.store(s.dns, Relaxed);
        self.off.store(s.off as u32, Relaxed);
        self.seq.store(start.wrapping_add(1).max(2), Release);
    }

    /// M4: the setting and its sequence number, `None` until the M7 published one (or while
    /// it writes).
    pub fn read(&self) -> Option<(u32, StoredSetting)> {
        use core::sync::atomic::Ordering::{Acquire, Relaxed};
        // each read of the M7's words after an invalidate of their lines: the sequence, the
        // fields, the sequence again (crate::invalidate)
        crate::invalidate_of(&self.seq);
        let a = self.seq.load(Acquire);
        if a == 0 || a % 2 == 1 {
            return None;
        }
        crate::invalidate(&self.dhcp as *const _ as usize, core::mem::size_of::<Stored>() - 4);
        let s = StoredSetting {
            dhcp: self.dhcp.load(Relaxed) != 0,
            ip: self.ip.load(Relaxed),
            prefix: self.prefix.load(Relaxed),
            gateway: self.gateway.load(Relaxed),
            dns: self.dns.load(Relaxed),
            off: self.off.load(Relaxed) != 0,
        };
        core::sync::atomic::fence(Acquire);
        crate::invalidate_of(&self.seq);
        (self.seq.load(Relaxed) == a).then_some((a, s))
    }
}

/// The system settings record in the M7's settings store (`system/settings`,
/// `osrf_control::settings`): opaque here; the M7 writes it after its boot load (a default
/// record when none is kept) and after each save, the M4 reads it.  A sequence lock as [`Stored`].
#[repr(C)]
pub struct System {
    pub seq: AtomicU32,
    words: [AtomicU32; SYSTEM_WORDS],
}

pub const SYSTEM_BYTES: usize = 64;
const SYSTEM_WORDS: usize = SYSTEM_BYTES / 4;

impl System {
    pub const fn new() -> System {
        System { seq: AtomicU32::new(0), words: [const { AtomicU32::new(0) }; SYSTEM_WORDS] }
    }

    /// M7: publish the record.
    pub fn publish(&self, r: &[u8; SYSTEM_BYTES]) {
        use core::sync::atomic::Ordering::{Relaxed, Release};
        let seq = self.seq.load(Relaxed);
        let start = if seq % 2 == 0 { seq.wrapping_add(1) } else { seq };
        self.seq.store(start, Release);
        core::sync::atomic::fence(Release);
        for (k, w) in self.words.iter().enumerate() {
            w.store(u32::from_le_bytes(r[4 * k..4 * k + 4].try_into().unwrap()), Relaxed);
        }
        self.seq.store(start.wrapping_add(1).max(2), Release);
    }

    /// M4: the record and its sequence number, `None` until the M7 published one (or while it
    /// writes).
    pub fn read(&self) -> Option<(u32, [u8; SYSTEM_BYTES])> {
        use core::sync::atomic::Ordering::{Acquire, Relaxed};
        // as Stored::read: sequence, words, sequence, each after an invalidate of its lines
        crate::invalidate_of(&self.seq);
        let a = self.seq.load(Acquire);
        if a == 0 || a % 2 == 1 {
            return None;
        }
        crate::invalidate_of(&self.words);
        let mut r = [0u8; SYSTEM_BYTES];
        for (k, w) in self.words.iter().enumerate() {
            r[4 * k..4 * k + 4].copy_from_slice(&w.load(Relaxed).to_le_bytes());
        }
        core::sync::atomic::fence(Acquire);
        crate::invalidate_of(&self.seq);
        (self.seq.load(Relaxed) == a).then_some((a, r))
    }
}

impl Default for System {
    fn default() -> Self {
        Self::new()
    }
}

impl Default for Stored {
    fn default() -> Self {
        Self::new()
    }
}

impl Net {
    pub const fn new() -> Net {
        Net {
            state: AtomicU32::new(0),
            mac_hi: AtomicU32::new(0),
            mac_lo: AtomicU32::new(0),
            uid0: AtomicU32::new(0),
            uid1: AtomicU32::new(0),
            phy_addr: AtomicU32::new(0),
            phy_id: AtomicU32::new(0),
            phy_bmsr: AtomicU32::new(0),
            phy_ctrl: AtomicU32::new(0),
            speed: AtomicU32::new(0),
            full_duplex: AtomicU32::new(0),
            link_ups: AtomicU32::new(0),
            mac_restarts: AtomicU32::new(0),
            dhcp: AtomicU32::new(0),
            leases: AtomicU32::new(0),
            ipv4: AtomicU32::new(0),
            prefix: AtomicU32::new(0),
            gateway: AtomicU32::new(0),
            rx_frames: AtomicU32::new(0),
            tx_frames: AtomicU32::new(0),
            rx_errors: AtomicU32::new(0),
            tx_errors: AtomicU32::new(0),
            mib_rx_ok: AtomicU32::new(0),
            mib_rx_crc: AtomicU32::new(0),
            mib_rx_drop: AtomicU32::new(0),
            mib_tx_ok: AtomicU32::new(0),
            polls: AtomicU32::new(0),
            poll_max_us: AtomicU32::new(0),
            poll_max_ever_us: AtomicU32::new(0),
            mdio_max_us: AtomicU32::new(0),
            http_requests: AtomicU32::new(0),
            ws_clients: AtomicU32::new(0),
            ws_opened: AtomicU32::new(0),
            ws_messages: AtomicU32::new(0),
            changed_sent: AtomicU32::new(0),
            meter_frames: AtomicU32::new(0),
            refused_503: AtomicU32::new(0),
            dropped_clients: AtomicU32::new(0),
            api_sent: AtomicU32::new(0),
            api_answers: AtomicU32::new(0),
            api_refused: AtomicU32::new(0),
            api_pending: AtomicU32::new(0),
            stack_free: AtomicU32::new(0),
        }
    }
}

impl Default for Net {
    fn default() -> Self {
        Self::new()
    }
}
