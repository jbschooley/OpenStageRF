// SPDX-License-Identifier: AGPL-3.0-or-later
//! Optional system-settings extension to semantic protocol v2 (configuration schema 7): the
//! rack's name, network and firmware for the panel's System screens, and the panel's requests to
//! change them.  The rack side is the control API's settings path (`osrf_control::rack_server`:
//! the rack name through the settings record, the network through the same trial the web page
//! gets), so a change from the panel reaches every client and the panel shows only what the rack
//! reports back (`docs/control/API.md` C14).
//!
//! Wire, rack to panel: a [`Status`] of at most [`MAX_BYTES`] bytes in 16-byte chunks ([`DATA`]:
//! `[DATA, index, len lo, len hi, crc lo, crc hi, payload..]` plus the packet CRC), kept by the
//! panel once every chunk of one `(len, crc)` arrived and it decodes.  [`INFO`] reads back
//! `[VERSION, present, len (2), crc (2), pending request sequence (2), ..]` (24 bytes, CRC over
//! the first 22).  Panel to rack: [`REQUEST`] reads the pending request (`[sequence (2), kind,
//! payload (19)]` + CRC); the rack answers with [`RESULT`] (`[RESULT, sequence (2), code]` + CRC).
//! A new host session clears all of it.  A panel reporting configuration schema 7 or later
//! (`state::INFO` byte 19) has these registers; the rack sends nothing to an older one.
//!
//! Configuration schema 8 ([`UPDATE_SCHEMA`]) adds a firmware update staged on the rack and
//! waiting for a person's confirmation ([`Status::update`]: flag bit 6 and 8 bytes after the
//! texts) and the panel's confirm or cancel of it ([`Request::UpdateConfirm`],
//! [`Request::UpdateCancel`]); the rack sends `update` only to a panel reporting schema 8 or
//! later (an older one refuses a status carrying it), and an older rack never offers one.
//!
//! Configuration schema 9 ([`PROGRESS_SCHEMA`]) adds an update in progress ([`Status::progress`]:
//! flag bit 7 and [`PROGRESS_BYTES`] after the update's bytes): what is updated, the stage
//! (uploading, checking, installing, done, failed), the step now with its place in the
//! update's steps ("step 4 of 9", [`place`]) and `done` of `total` bytes, for the panel's
//! Updating screen.  Sent only to a panel reporting schema 9 or later; the values are
//! plain bytes so a later component (a radio, an I/O module) needs no new format.
//!
//! Configuration schema 10 ([`RF_SCHEMA`], 2026-10-26) adds the RF switches ([`Status::rf`]: two
//! bytes after everything else, `['R', bits]`, bit 0 the system switch on, bits 1..2 each radio's
//! own switch on; the panel shows RF OFF over a radio's column, or over the screen for the
//! system switch) and the panel's hold to turn the system switch ([`Request::RfSystem`]: hold X
//! [`RF_HOLD_MS`]; the panel refuses it itself while its own show lock is engaged, as Install).
//! Sent only to a panel reporting schema 10 or later (an older one refuses a status carrying it).
//!
//! Configuration schema 11 ([`IDENT_SCHEMA`], 2026-10-27) adds the panel's own firmware
//! identity to its [`INFO`] reply ([`Ident`]: bytes 8..22, byte 8 = 1 when present): its version
//! and build, its board and the first bytes of its app's SHA-256 (the loader's ACTIVE record),
//! so the rack can list it (`GET /api/v1/firmware`) and skip a package's panel image that is the
//! one already running.  An older panel leaves those bytes zero.
use crate::{crc16, host::HostError, Error};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use embedded_hal_async::i2c::I2c;
use heapless::{String, Vec};

pub const DATA: u8 = 0x28;
pub const INFO: u8 = 0x29;
pub const REQUEST: u8 = 0x2a;
pub const RESULT: u8 = 0x2b;
pub const VERSION: u8 = 1;
/// The configuration schema a panel reports (INFO byte 19) when it has this extension.
pub const SCHEMA: u8 = 7;
/// The configuration schema of a panel that shows a staged update and confirms it.
pub const UPDATE_SCHEMA: u8 = 8;
/// The configuration schema of a panel that shows an update in progress ([`Progress`]).
pub const PROGRESS_SCHEMA: u8 = 9;
/// The configuration schema of a panel that shows the RF switches and turns the system one
/// ([`Rf`], [`Request::RfSystem`]).
pub const RF_SCHEMA: u8 = 10;
/// The configuration schema of a panel that reports its own firmware identity ([`Ident`]).
pub const IDENT_SCHEMA: u8 = 11;
/// How long X is held to turn the system RF switch (Jacob 2026-10-26: 5 s, like a
/// transmitter's front-panel RF hold).
pub const RF_HOLD_MS: u32 = 5000;
/// Rack name, host name, firmware version and build: at most this many characters each.
pub const TEXT_LEN: usize = 16;
const HEAD: usize = 54;
const UPDATE_BYTES: usize = 8;
pub const PROGRESS_BYTES: usize = 14;
const RF_BYTES: usize = 2;
const RF_TAG: u8 = b'R';
pub const MAX_BYTES: usize = HEAD + 4 * (1 + TEXT_LEN) + UPDATE_BYTES + PROGRESS_BYTES + RF_BYTES;
const CHUNK: usize = 16;
const _: () = assert!(MAX_BYTES.div_ceil(CHUNK) <= 32);

/// [`RESULT`] codes.  0..=3 as `state`'s; the rest name why a settings request was refused.
pub const ACCEPTED: u8 = 0;
pub const BUSY: u8 = 1;
pub const INVALID: u8 = 3;
/// The panel is locked from the web (`/system/panel/lock`).
pub const LOCKED: u8 = 4;
/// A network change is waiting for its confirmation.
pub const CONFLICT: u8 = 5;
/// Confirm or put back with no network change waiting.
pub const NO_TRIAL: u8 = 6;
/// This rack image cannot change the setting.
pub const UNAVAILABLE: u8 = 7;
/// Confirm or cancel of an update that is not (or no longer) the one waiting.
pub const NO_UPDATE: u8 = 8;

pub type Text = String<TEXT_LEN>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Dhcp,
    Static,
    Off,
}

/// A network setting as the rack's `/config/network` has it: DHCP, a static address (with its
/// prefix length, gateway and name server; 0.0.0.0 = none) or networking off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Net {
    pub mode: Mode,
    pub ip: [u8; 4],
    pub prefix: u8,
    pub gateway: [u8; 4],
    pub dns: [u8; 4],
}
impl Net {
    pub const DHCP: Net = Net { mode: Mode::Dhcp, ip: [0; 4], prefix: 0, gateway: [0; 4], dns: [0; 4] };
    pub const OFF: Net = Net { mode: Mode::Off, ..Net::DHCP };
    pub fn encode(&self) -> [u8; 14] {
        let mut b = [0u8; 14];
        b[0] = match self.mode {
            Mode::Dhcp => 0,
            Mode::Static => 1,
            Mode::Off => 2,
        };
        b[1..5].copy_from_slice(&self.ip);
        b[5] = self.prefix;
        b[6..10].copy_from_slice(&self.gateway);
        b[10..14].copy_from_slice(&self.dns);
        b
    }
    pub fn decode(b: &[u8]) -> Option<Net> {
        if b.len() < 14 || b[5] > 32 {
            return None;
        }
        let mode = match b[0] {
            0 => Mode::Dhcp,
            1 => Mode::Static,
            2 => Mode::Off,
            _ => return None,
        };
        Some(Net {
            mode,
            ip: b[1..5].try_into().ok()?,
            prefix: b[5],
            gateway: b[6..10].try_into().ok()?,
            dns: b[10..14].try_into().ok()?,
        })
    }
    /// The same rule as the rack's (`osrf_control::rack_server::NetConfig::valid`), so the panel
    /// can say what is wrong before sending; the rack checks again.
    pub fn problem(&self) -> Option<&'static str> {
        if self.mode != Mode::Static {
            return None;
        }
        let d = self.dns;
        if d != [0; 4] && (d[0] == 0 || d[0] == 127 || d[0] >= 224) {
            return Some("DNS must be a unicast address");
        }
        if !(1..=30).contains(&self.prefix) {
            return Some("Mask must leave host addresses");
        }
        let ip = u32::from_be_bytes(self.ip);
        let mask = u32::MAX << (32 - self.prefix);
        if ip == 0 || self.ip[0] >= 224 || self.ip[0] == 127 || ip & !mask == 0 || ip & !mask == !mask {
            return Some("Address is not usable");
        }
        let gw = u32::from_be_bytes(self.gateway);
        if gw != 0 && (gw & mask != ip & mask || gw == ip) {
            return Some("Gateway must be in the subnet");
        }
        None
    }
}

/// A network change in use for a trial: put back unless confirmed (`/config/network`'s trial).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trial {
    pub want: Net,
    /// In use already (else it starts within a second).
    pub applied: bool,
    pub revert_in_s: u16,
}

/// What a staged update is ([`Update::kind`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateKind {
    /// The rack's own firmware.
    Rack,
    /// The front panel's app (this panel's).
    Panel,
}

/// A firmware update staged over the rack's USB port and checked, waiting for a person to
/// confirm it (audio runs until then), or confirmed and installing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Update {
    /// Names the offer; a confirm or cancel carries it.
    pub id: u32,
    pub kind: UpdateKind,
    pub installing: bool,
    /// Seconds until the rack drops it unconfirmed.
    pub left_s: u16,
}

/// [`Progress::component`]: what is updated.  Others may come; the panel names them "Firmware".
pub mod component {
    /// The rack's own firmware ("Main").
    pub const MAIN: u8 = 1;
    /// The front panel's app ("UI").
    pub const UI: u8 = 2;
    /// Reserved: a radio module.
    pub const RADIO: u8 = 3;
    /// Reserved: an audio I/O module.
    pub const IO: u8 = 4;
}
/// [`Progress::stage`].
pub mod stage {
    /// Arriving at the rack (over USB today; the web or a flash drive later).
    pub const UPLOADING: u8 = 1;
    /// Arrived; the rack checks it (audio still running).
    pub const CHECKING: u8 = 2;
    /// Confirmed and being installed: audio stopped.
    pub const INSTALLING: u8 = 3;
    pub const DONE: u8 = 4;
    pub const FAILED: u8 = 5;
}
/// [`Progress::step`]: what happens now.  1..=5 are `osrf_rt1176_ipc::confirm::step`'s; the
/// list may grow (a panel names a step it does not know "Working"), 0..=63 reserved for it.
pub mod step {
    pub const NONE: u8 = 0;
    pub const CHECK: u8 = 1;
    pub const ERASE: u8 = 2;
    pub const WRITE: u8 = 3;
    pub const VERIFY: u8 = 4;
    /// Sent to the part (the panel's loader).
    pub const SEND: u8 = 5;
    /// Arriving over USB.
    pub const RECEIVE: u8 = 6;
    pub const WAIT_CONFIRM: u8 = 7;
    pub const STOP_AUDIO: u8 = 8;
    pub const RESTART: u8 = 9;
}

/// The steps of an update of `component`, in order (the rack's own image's and the panel app's;
/// a part not updatable yet has none).  The check before the write repeats `CHECK`.
pub fn steps(component: u8) -> &'static [u8] {
    use step::*;
    match component {
        component::MAIN => &[RECEIVE, CHECK, WAIT_CONFIRM, STOP_AUDIO, CHECK, ERASE, WRITE, VERIFY, RESTART],
        component::UI => &[RECEIVE, CHECK, WAIT_CONFIRM, STOP_AUDIO, SEND, RESTART],
        _ => &[],
    }
}

/// Where `step` is in [`steps`]: (1-based index, count), (0, 0) when not known.  `installing`:
/// the step is past the confirmation (so a `CHECK` is the one before the write).
pub fn place(component: u8, installing: bool, step: u8) -> (u8, u8) {
    let all = steps(component);
    let from = if installing { all.iter().position(|s| *s == step::STOP_AUDIO).unwrap_or(0) } else { 0 };
    match all[from..].iter().position(|s| *s == step) {
        Some(k) => ((from + k + 1) as u8, all.len() as u8),
        None => (0, 0),
    }
}

/// An update in progress (schema 9, [`PROGRESS_SCHEMA`]): plain values, so a new component or
/// step needs no new format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub component: u8,
    pub stage: u8,
    pub step: u8,
    /// Why it failed: a status's low byte (0 none).
    pub reason: u8,
    /// The step's place: `index` of `count` ([`place`]; 0 of 0: not known).
    pub index: u8,
    pub count: u8,
    /// The step's progress: `done` of `total` bytes (0 of 0: not known).
    pub done: u32,
    pub total: u32,
}

/// The rack's RF switches (schema 10): a radio transmits only while both its own switch and
/// the system switch are on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rf {
    pub system: bool,
    /// Each radio's own switch, by radio (the home screen's columns).
    pub radios: [bool; 2],
}
impl Rf {
    pub const ON: Rf = Rf { system: true, radios: [true; 2] };
    fn encode(&self) -> u8 {
        self.system as u8 | (self.radios[0] as u8) << 1 | (self.radios[1] as u8) << 2
    }
    fn decode(b: u8) -> Option<Rf> {
        (b < 8).then(|| Rf { system: b & 1 != 0, radios: [b & 2 != 0, b & 4 != 0] })
    }
}

/// What the System screens show: the rack's settings as it keeps them and the network in use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub name: Text,
    pub hostname: Text,
    pub firmware: Text,
    pub build: Text,
    /// Panel changes are refused (`/system/panel/lock`, set on the web page).
    pub lock: bool,
    /// An admin password is set (the panel needs none).
    pub auth: bool,
    /// What the rack keeps for its next start (`None` until it reported one).
    pub stored: Option<Net>,
    /// What it uses now; `ip` 0.0.0.0 while it has no address.
    pub in_use: Net,
    /// Link speed in Mb/s (0 down).
    pub link_mbps: u16,
    pub full_duplex: bool,
    pub mac: [u8; 6],
    pub trial: Option<Trial>,
    /// A staged update waiting for its confirmation (schema 8, [`UPDATE_SCHEMA`]).
    pub update: Option<Update>,
    /// An update in progress (schema 9, [`PROGRESS_SCHEMA`]).
    pub progress: Option<Progress>,
    /// The RF switches (schema 10, [`RF_SCHEMA`]).
    pub rf: Option<Rf>,
}
impl Status {
    pub fn empty() -> Self {
        Self {
            name: Text::new(),
            hostname: Text::new(),
            firmware: Text::new(),
            build: Text::new(),
            lock: false,
            auth: false,
            stored: None,
            in_use: Net::DHCP,
            link_mbps: 0,
            full_duplex: false,
            mac: [0; 6],
            trial: None,
            update: None,
            progress: None,
            rf: None,
        }
    }
    pub fn encode(&self) -> Vec<u8, MAX_BYTES> {
        let mut b = [0u8; HEAD];
        b[0] = VERSION;
        b[1] = self.lock as u8
            | (self.auth as u8) << 1
            | (self.full_duplex as u8) << 2
            | (self.stored.is_some() as u8) << 3
            | (self.trial.is_some() as u8) << 4
            | (self.trial.is_some_and(|t| t.applied) as u8) << 5
            | (self.update.is_some() as u8) << 6
            | (self.progress.is_some() as u8) << 7;
        b[2..4].copy_from_slice(&self.link_mbps.to_le_bytes());
        b[4..10].copy_from_slice(&self.mac);
        b[10..24].copy_from_slice(&self.in_use.encode());
        b[24..38].copy_from_slice(&self.stored.unwrap_or(Net::DHCP).encode());
        if let Some(t) = self.trial {
            b[38..52].copy_from_slice(&t.want.encode());
            b[52..54].copy_from_slice(&t.revert_in_s.to_le_bytes());
        }
        let mut out = Vec::new();
        let _ = out.extend_from_slice(&b);
        for t in [&self.name, &self.hostname, &self.firmware, &self.build] {
            let _ = out.push(t.len() as u8);
            let _ = out.extend_from_slice(t.as_bytes());
        }
        if let Some(u) = self.update {
            let _ = out.extend_from_slice(&u.id.to_le_bytes());
            let _ = out.push(match u.kind {
                UpdateKind::Rack => 1,
                UpdateKind::Panel => 2,
            });
            let _ = out.push(u.installing as u8);
            let _ = out.extend_from_slice(&u.left_s.to_le_bytes());
        }
        if let Some(p) = self.progress {
            let _ = out.extend_from_slice(&[p.component, p.stage, p.step, p.reason, p.index, p.count]);
            let _ = out.extend_from_slice(&p.done.to_le_bytes());
            let _ = out.extend_from_slice(&p.total.to_le_bytes());
        }
        if let Some(r) = self.rf {
            let _ = out.extend_from_slice(&[RF_TAG, r.encode()]);
        }
        out
    }
    pub fn decode(b: &[u8]) -> Result<Self, Error> {
        if b.len() < HEAD || b[0] != VERSION {
            return Err(Error::Format);
        }
        let f = b[1];
        let net = |at: usize| Net::decode(&b[at..at + 14]).ok_or(Error::Format);
        let mut s = Status::empty();
        s.lock = f & 1 != 0;
        s.auth = f & 2 != 0;
        s.full_duplex = f & 4 != 0;
        s.link_mbps = u16::from_le_bytes([b[2], b[3]]);
        s.mac.copy_from_slice(&b[4..10]);
        s.in_use = net(10)?;
        s.stored = if f & 8 != 0 { Some(net(24)?) } else { None };
        s.trial = if f & 16 != 0 {
            Some(Trial { want: net(38)?, applied: f & 32 != 0, revert_in_s: u16::from_le_bytes([b[52], b[53]]) })
        } else {
            None
        };
        let mut at = HEAD;
        for t in [&mut s.name, &mut s.hostname, &mut s.firmware, &mut s.build] {
            let n = *b.get(at).ok_or(Error::Format)? as usize;
            let text = b.get(at + 1..at + 1 + n).ok_or(Error::Format)?;
            if n > TEXT_LEN || !text.iter().all(|c| (0x20..0x7f).contains(c)) {
                return Err(Error::Format);
            }
            t.push_str(core::str::from_utf8(text).map_err(|_| Error::Format)?).map_err(|_| Error::Format)?;
            at += 1 + n;
        }
        if f & 64 != 0 {
            let u = b.get(at..at + UPDATE_BYTES).ok_or(Error::Format)?;
            let kind = match u[4] {
                1 => UpdateKind::Rack,
                2 => UpdateKind::Panel,
                _ => return Err(Error::Format),
            };
            if u[5] > 1 {
                return Err(Error::Format);
            }
            s.update = Some(Update { id: u32::from_le_bytes([u[0], u[1], u[2], u[3]]), kind, installing: u[5] == 1, left_s: u16::from_le_bytes([u[6], u[7]]) });
            at += UPDATE_BYTES;
        }
        if f & 128 != 0 {
            let p = b.get(at..at + PROGRESS_BYTES).ok_or(Error::Format)?;
            let word = |k: usize| u32::from_le_bytes([p[k], p[k + 1], p[k + 2], p[k + 3]]);
            s.progress = Some(Progress { component: p[0], stage: p[1], step: p[2], reason: p[3], index: p[4], count: p[5], done: word(6), total: word(10) });
            at += PROGRESS_BYTES;
        }
        if b.len() == at + RF_BYTES && b[at] == RF_TAG {
            s.rf = Some(Rf::decode(b[at + 1]).ok_or(Error::Format)?);
            at += RF_BYTES;
        }
        if at != b.len() {
            return Err(Error::Format);
        }
        Ok(s)
    }
}

/// Text cut to [`TEXT_LEN`] printable characters (others become `?`).
pub fn text(s: &str) -> Text {
    let mut t = Text::new();
    for c in s.chars().take(TEXT_LEN) {
        let _ = t.push(if (' '..='~').contains(&c) { c } else { '?' });
    }
    t
}

/// A rack name the rack takes (`osrf_control::settings::name_valid`): 1 to 16 printable ASCII
/// characters, no spaces around them.
pub fn name_valid(n: &str) -> bool {
    !n.is_empty() && n.len() <= TEXT_LEN && n.bytes().all(|c| (0x20..0x7f).contains(&c)) && n.trim() == n
}

/// A change the panel asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Name(Text),
    Net(Net),
    /// Keep the network change on trial.
    Confirm,
    /// Put the network change on trial back now.
    Revert,
    /// Replace the rack's system settings record with the defaults: no password, the default
    /// name (and host name), panel defaults, network DHCP.  The panel asks twice before sending
    /// it (`design::system`).  A rack image without it answers nothing and the panel's request
    /// times out; such a rack's host also ends the panel session on the unknown kind.
    Reset,
    /// Install the staged update this id names ([`Status::update`]): the rack stops its audio,
    /// runs it and restarts.  The panel asks twice before sending it (`design::system`).
    UpdateConfirm(u32),
    /// Drop the staged update this id names; the audio is not touched.
    UpdateCancel(u32),
    /// Turn the system RF switch on or off (schema 10): the panel sends it after X was held
    /// [`RF_HOLD_MS`], unless its own show lock is engaged.
    RfSystem(bool),
}

/// The payload a [`Request::Reset`] carries, so that only this request (not a stray kind byte
/// under a good checksum) resets the rack's settings.
const RESET_MAGIC: &[u8; 8] = b"RESET-SY";
/// The payload before an update request's id (as [`RESET_MAGIC`]).
const UPDATE_MAGIC: &[u8; 8] = b"UPDATE-G";
/// The payload before an RF switch request's on/off byte (as [`RESET_MAGIC`]).
const RF_MAGIC: &[u8; 8] = b"RFSWITCH";
impl Request {
    fn encode(&self, sequence: u16) -> [u8; 24] {
        let mut out = [0u8; 24];
        out[..2].copy_from_slice(&sequence.to_le_bytes());
        match self {
            Request::Name(n) => {
                out[2] = 1;
                out[3] = n.len() as u8;
                out[4..4 + n.len()].copy_from_slice(n.as_bytes());
            }
            Request::Net(c) => {
                out[2] = 2;
                out[3..17].copy_from_slice(&c.encode());
            }
            Request::Confirm => out[2] = 3,
            Request::Revert => out[2] = 4,
            Request::Reset => {
                out[2] = 5;
                out[3..11].copy_from_slice(RESET_MAGIC);
            }
            Request::UpdateConfirm(id) | Request::UpdateCancel(id) => {
                out[2] = if matches!(self, Request::UpdateConfirm(_)) { 6 } else { 7 };
                out[3..11].copy_from_slice(UPDATE_MAGIC);
                out[11..15].copy_from_slice(&id.to_le_bytes());
            }
            Request::RfSystem(on) => {
                out[2] = 8;
                out[3..11].copy_from_slice(RF_MAGIC);
                out[11] = *on as u8;
            }
        }
        let crc = crc16(&out[..22]);
        out[22..].copy_from_slice(&crc.to_le_bytes());
        out
    }
    fn decode(b: &[u8; 24]) -> Result<(u16, Request), Error> {
        if crc16(&b[..22]) != u16::from_le_bytes([b[22], b[23]]) {
            return Err(Error::Checksum);
        }
        let seq = u16::from_le_bytes([b[0], b[1]]);
        let r = match b[2] {
            1 => {
                let n = b[3] as usize;
                if n > TEXT_LEN {
                    return Err(Error::Format);
                }
                let s = core::str::from_utf8(&b[4..4 + n]).map_err(|_| Error::Format)?;
                if !name_valid(s) {
                    return Err(Error::Format);
                }
                Request::Name(text(s))
            }
            2 => Request::Net(Net::decode(&b[3..17]).ok_or(Error::Format)?),
            3 => Request::Confirm,
            4 => Request::Revert,
            5 if &b[3..11] == RESET_MAGIC => Request::Reset,
            6 if &b[3..11] == UPDATE_MAGIC => Request::UpdateConfirm(u32::from_le_bytes([b[11], b[12], b[13], b[14]])),
            7 if &b[3..11] == UPDATE_MAGIC => Request::UpdateCancel(u32::from_le_bytes([b[11], b[12], b[13], b[14]])),
            8 if &b[3..11] == RF_MAGIC && b[11] <= 1 => Request::RfSystem(b[11] == 1),
            _ => return Err(Error::Format),
        };
        if seq == 0 {
            return Err(Error::Sequence);
        }
        Ok((seq, r))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ack {
    pub sequence: u16,
    pub result: u8,
}

struct Stage {
    bytes: [u8; MAX_BYTES],
    len: usize,
    crc: u16,
    seen: u32,
}

/// A panel's own firmware identity ([`IDENT_SCHEMA`]): version, build, board (the `.osp`
/// header's: 1 RP2040, 2 RP2350) and the first [`Ident::SHA_BYTES`] bytes of its app's SHA-256
/// (the `.osp` header's, as its loader recorded it; zeros when the panel could not read it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Ident {
    pub major: u8,
    pub minor: u8,
    pub patch: u8,
    pub build: u32,
    pub board: u8,
    pub sha: [u8; Ident::SHA_BYTES],
}
impl Ident {
    pub const SHA_BYTES: usize = 5;
    /// INFO bytes 8..22.
    pub fn encode(&self) -> [u8; 14] {
        let mut b = [0u8; 14];
        b[0] = 1;
        b[1] = self.major;
        b[2] = self.minor;
        b[3] = self.patch;
        b[4..8].copy_from_slice(&self.build.to_le_bytes());
        b[8] = self.board;
        b[9..14].copy_from_slice(&self.sha);
        b
    }
    pub fn decode(b: &[u8]) -> Option<Ident> {
        if b.len() < 14 || b[0] != 1 {
            return None;
        }
        let mut sha = [0u8; Ident::SHA_BYTES];
        sha.copy_from_slice(&b[9..14]);
        Some(Ident { major: b[1], minor: b[2], patch: b[3], build: u32::from_le_bytes([b[4], b[5], b[6], b[7]]), board: b[8], sha })
    }
    /// `major.minor.patch+build`.
    pub fn version_text(&self) -> String<24> {
        let mut t = String::new();
        let _ = core::fmt::write(&mut t, format_args!("{}.{}.{}+{}", self.major, self.minor, self.patch, self.build));
        t
    }
}

/// This panel's own identity, set once at start-up by its firmware ([`set_own_ident`]); words
/// so the INFO reply and the System screen read it without a lock.
static OWN: [AtomicU32; 4] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];

/// The panel firmware's identity, reported from here on ([`IDENT_SCHEMA`]).
pub fn set_own_ident(i: &Ident) {
    let b = i.encode();
    OWN[1].store(u32::from_le_bytes([b[1], b[2], b[3], b[8]]), Relaxed);
    OWN[2].store(i.build, Relaxed);
    OWN[3].store(u32::from_le_bytes([b[9], b[10], b[11], b[12]]), Relaxed);
    OWN[0].store(1 | (b[13] as u32) << 8, Relaxed);
}

/// What [`set_own_ident`] stored, if anything.
pub fn own_ident() -> Option<Ident> {
    let w0 = OWN[0].load(Relaxed);
    if w0 & 1 == 0 {
        return None;
    }
    let v = OWN[1].load(Relaxed).to_le_bytes();
    let s = OWN[3].load(Relaxed).to_le_bytes();
    Some(Ident { major: v[0], minor: v[1], patch: v[2], build: OWN[2].load(Relaxed), board: v[3], sha: [s[0], s[1], s[2], s[3], (w0 >> 8) as u8] })
}

/// The panel's side: the status as received, the pending request, and the rack's answer.
pub struct Target {
    status: Option<Status>,
    stage: Option<Stage>,
    len: u16,
    crc: u16,
    pending: Option<(u16, Request, u32)>,
    next: u16,
    ack: Option<Ack>,
}
impl Target {
    pub const fn new() -> Self {
        Self { status: None, stage: None, len: 0, crc: 0, pending: None, next: 1, ack: None }
    }
    pub fn status(&self) -> Option<&Status> {
        self.status.as_ref()
    }
    pub fn ack(&self) -> Option<Ack> {
        self.ack
    }
    pub fn has_request(&self) -> bool {
        self.pending.is_some()
    }
    pub fn disconnect(&mut self) {
        self.status = None;
        self.stage = None;
        self.len = 0;
        self.crc = 0;
        self.pending = None;
        self.ack = None;
    }
    /// A request the rack has not answered in 3 s is dropped (the UI times out first).
    pub fn expire(&mut self, now: u32) {
        if self.pending.as_ref().is_some_and(|(_, _, at)| now.wrapping_sub(*at) >= 3000) {
            self.pending = None;
        }
    }
    /// Queues `r`; its sequence number, which the rack's [`Ack`] carries.  One at a time.
    pub fn queue(&mut self, r: Request, now: u32) -> Result<u16, Error> {
        self.expire(now);
        if self.pending.is_some() || self.status.is_none() {
            return Err(Error::Sequence);
        }
        if let Request::Name(n) = &r {
            if !name_valid(n) {
                return Err(Error::Format);
            }
        }
        let seq = self.next;
        self.next = seq.wrapping_add(1).max(1);
        self.pending = Some((seq, r, now));
        Ok(seq)
    }
    /// `None` when `bytes` is not for this extension; `Ok(true)` when a status was kept or a
    /// request answered.
    pub fn write(&mut self, bytes: &[u8]) -> Option<Result<bool, Error>> {
        match bytes.first()? {
            &INFO | &REQUEST if bytes.len() == 1 => return Some(Ok(false)),
            &DATA | &RESULT => {}
            _ => return None,
        }
        Some((|| {
            if bytes.len() < 4
                || crc16(&bytes[..bytes.len() - 2]) != u16::from_le_bytes(bytes[bytes.len() - 2..].try_into().unwrap())
            {
                return Err(Error::Checksum);
            }
            let b = &bytes[..bytes.len() - 2];
            if b[0] == RESULT {
                if b.len() != 4 {
                    return Err(Error::Format);
                }
                let seq = u16::from_le_bytes([b[1], b[2]]);
                if self.pending.as_ref().is_some_and(|(s, _, _)| *s == seq) {
                    self.pending = None;
                    self.ack = Some(Ack { sequence: seq, result: b[3] });
                    return Ok(true);
                }
                return Ok(false);
            }
            if b.len() < 7 {
                return Err(Error::Format);
            }
            let i = b[1] as usize;
            let len = u16::from_le_bytes([b[2], b[3]]) as usize;
            let crc = u16::from_le_bytes([b[4], b[5]]);
            let at = i * CHUNK;
            if len < HEAD || len > MAX_BYTES || at >= len || b.len() - 6 != (len - at).min(CHUNK) {
                return Err(Error::Format);
            }
            if !self.stage.as_ref().is_some_and(|s| s.len == len && s.crc == crc) {
                self.stage = Some(Stage { bytes: [0; MAX_BYTES], len, crc, seen: 0 });
            }
            let s = self.stage.as_mut().unwrap();
            s.bytes[at..at + b.len() - 6].copy_from_slice(&b[6..]);
            s.seen |= 1 << i;
            if s.seen != (1u32 << len.div_ceil(CHUNK)) - 1 {
                return Ok(false);
            }
            let s = self.stage.take().unwrap();
            if crc16(&s.bytes[..len]) != crc {
                return Err(Error::Checksum);
            }
            self.status = Some(Status::decode(&s.bytes[..len])?);
            self.len = len as u16;
            self.crc = crc;
            Ok(true)
        })())
    }
    /// The reply for register `selected` (24 bytes), if it is one of this extension's.
    pub fn read(&self, selected: u8) -> Option<[u8; 24]> {
        match selected {
            INFO => {
                let mut out = [0; 24];
                out[0] = VERSION;
                if self.status.is_some() {
                    out[1] = 1;
                    out[2..4].copy_from_slice(&self.len.to_le_bytes());
                    out[4..6].copy_from_slice(&self.crc.to_le_bytes());
                }
                if let Some((seq, _, _)) = &self.pending {
                    out[6..8].copy_from_slice(&seq.to_le_bytes());
                }
                if let Some(i) = own_ident() {
                    out[8..22].copy_from_slice(&i.encode());
                }
                let crc = crc16(&out[..22]);
                out[22..].copy_from_slice(&crc.to_le_bytes());
                Some(out)
            }
            REQUEST => Some(match &self.pending {
                Some((seq, r, _)) => r.encode(*seq),
                None => {
                    let mut out = [0; 24];
                    let crc = crc16(&out[..22]);
                    out[22..].copy_from_slice(&crc.to_le_bytes());
                    out
                }
            }),
            _ => None,
        }
    }
}

/// The rack's side of the wire: sends the status when it changed, takes the panel's requests one
/// at a time and answers them once the platform decided.
pub struct Host {
    /// `(len, crc)` of the status the panel holds.
    sent: Option<(u16, u16)>,
    /// A request handed to the platform, not answered yet.
    waiting: Option<u16>,
    /// The last request answered (the panel drops it once it reads the answer).
    answered: Option<u16>,
    /// The panel's own firmware identity from its last INFO reply ([`IDENT_SCHEMA`]).
    ident: Option<Ident>,
}
impl Host {
    pub const fn new() -> Self {
        Self { sent: None, waiting: None, answered: None, ident: None }
    }
    /// The panel's firmware identity, once an INFO reply carried one ([`IDENT_SCHEMA`]).
    pub fn ident(&self) -> Option<Ident> {
        self.ident
    }
    pub fn disconnect(&mut self) {
        *self = Self::new();
    }
    /// The request waiting for the platform's decision.
    pub fn waiting(&self) -> Option<u16> {
        self.waiting
    }
    /// One pass.  `status`: the encoded [`Status`] to show (empty: none yet), sent when it is not
    /// what the panel holds.  `decided`: the platform's answer to the waiting request.  With
    /// `poll`, [`INFO`] is read and a new request returned for the platform to decide.
    pub async fn service<I: I2c>(
        &mut self,
        bus: &mut I,
        status: &[u8],
        decided: Option<(u16, u8)>,
        poll: bool,
    ) -> Result<Option<(u16, Request)>, HostError<I::Error>> {
        if let Some((seq, code)) = decided.filter(|(s, _)| Some(*s) == self.waiting) {
            let s = seq.to_le_bytes();
            let mut p = [RESULT, s[0], s[1], code, 0, 0];
            let c = crc16(&p[..4]).to_le_bytes();
            p[4..].copy_from_slice(&c);
            bus.write(crate::ADDRESS, &p).await.map_err(HostError::Bus)?;
            self.waiting = None;
            self.answered = Some(seq);
        }
        let want = (!status.is_empty()).then(|| (status.len() as u16, crc16(status)));
        let mut verify = false;
        if want.is_some() && want != self.sent {
            let (len, crc) = want.unwrap();
            let (l, c) = (len.to_le_bytes(), crc.to_le_bytes());
            for (i, chunk) in status.chunks(CHUNK).enumerate() {
                let mut p = Vec::<u8, 24>::new();
                let e = |_| HostError::Protocol;
                p.extend_from_slice(&[DATA, i as u8, l[0], l[1], c[0], c[1]]).map_err(e)?;
                p.extend_from_slice(chunk).map_err(e)?;
                let k = crc16(&p).to_le_bytes();
                p.extend_from_slice(&k).map_err(e)?;
                bus.write(crate::ADDRESS, &p).await.map_err(HostError::Bus)?;
            }
            self.sent = None;
            verify = true;
        }
        if !poll && !verify {
            return Ok(None);
        }
        let mut info = [0u8; 24];
        bus.write_read(crate::ADDRESS, &[INFO], &mut info).await.map_err(HostError::Bus)?;
        if crc16(&info[..22]) != u16::from_le_bytes([info[22], info[23]]) || info[0] != VERSION {
            return Err(HostError::Protocol);
        }
        self.ident = Ident::decode(&info[8..22]);
        let held = (info[1] == 1).then(|| (u16::from_le_bytes([info[2], info[3]]), u16::from_le_bytes([info[4], info[5]])));
        if verify && held != want {
            return Err(HostError::Readback);
        }
        // a panel that lost it (or a new one) gets it again on the next pass
        self.sent = held.filter(|h| Some(*h) == want);
        let pending = u16::from_le_bytes([info[6], info[7]]);
        if pending == 0 || self.waiting.is_some() || Some(pending) == self.answered {
            return Ok(None);
        }
        let mut b = [0u8; 24];
        bus.write_read(crate::ADDRESS, &[REQUEST], &mut b).await.map_err(HostError::Bus)?;
        match Request::decode(&b) {
            Ok((seq, r)) if seq == pending => {
                self.waiting = Some(seq);
                Ok(Some((seq, r)))
            }
            Ok(_) => Ok(None),
            Err(_) => Err(HostError::Protocol),
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{
        boxed::Box,
        task::{Context, Poll, Waker},
    };

    pub(crate) fn sample() -> Status {
        let mut s = Status::empty();
        s.name = text("FOH Rack #2");
        s.hostname = text("foh-rack-2");
        s.firmware = text("0.1.0");
        s.build = text("c41c3944");
        s.in_use = Net { mode: Mode::Dhcp, ip: [192, 168, 0, 155], prefix: 24, gateway: [192, 168, 0, 2], dns: [192, 168, 0, 2] };
        s.stored = Some(Net::DHCP);
        s.link_mbps = 100;
        s.full_duplex = true;
        s.mac = [2, 0, 0, 1, 2, 3];
        s
    }

    fn run<F: core::future::Future>(future: F) -> F::Output {
        let mut f = Box::pin(future);
        match f.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("mock blocks"),
        }
    }
    struct Bus {
        target: Target,
        selected: u8,
        writes: usize,
    }
    impl embedded_hal_async::i2c::ErrorType for Bus {
        type Error = core::convert::Infallible;
    }
    impl I2c for Bus {
        async fn transaction(&mut self, address: u8, ops: &mut [embedded_hal_async::i2c::Operation<'_>]) -> Result<(), Self::Error> {
            assert_eq!(address, crate::ADDRESS);
            for op in ops {
                match op {
                    embedded_hal_async::i2c::Operation::Write(bytes) => {
                        assert!(bytes.len() <= 32);
                        self.writes += 1;
                        self.selected = bytes[0];
                        self.target.write(bytes).expect("ours").unwrap();
                    }
                    embedded_hal_async::i2c::Operation::Read(out) => {
                        out.copy_from_slice(&self.target.read(self.selected).unwrap());
                    }
                }
            }
            Ok(())
        }
    }

    #[test]
    fn rf_switches_round_trip_and_an_old_status_has_none() {
        let mut s = sample();
        assert_eq!(Status::decode(&s.encode()).unwrap().rf, None, "a schema-9 rack's status");
        for bits in 0..8u8 {
            s.rf = Rf::decode(bits);
            let b = s.encode();
            assert_eq!(&b[b.len() - 2..], &[b'R', bits]);
            assert_eq!(Status::decode(&b), Ok(s.clone()));
        }
        let mut b = s.encode();
        let n = b.len();
        b[n - 1] = 8;
        assert!(Status::decode(&b).is_err(), "a stray bit");
        b[n - 1] = 1;
        b[n - 2] = b'Q';
        assert!(Status::decode(&b).is_err(), "not the RF block");
        // the panel's hold: the request round-trips; only its magic makes it one
        for on in [false, true] {
            let e = Request::RfSystem(on).encode(9);
            assert_eq!(Request::decode(&e), Ok((9, Request::RfSystem(on))));
        }
        let mut e = Request::RfSystem(true).encode(9);
        e[4] ^= 1;
        let crc = crc16(&e[..22]);
        e[22..].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(Request::decode(&e), Err(Error::Format));
    }

    #[test]
    fn status_round_trips_and_rejects_bad_records() {
        let mut s = sample();
        s.trial = Some(Trial { want: Net { mode: Mode::Static, ip: [10, 0, 0, 5], prefix: 8, gateway: [0; 4], dns: [0; 4] }, applied: true, revert_in_s: 42 });
        s.lock = true;
        let b = s.encode();
        assert!(b.len() <= MAX_BYTES);
        assert_eq!(Status::decode(&b), Ok(s.clone()));
        let mut long = sample();
        long.name = text("ABCDEFGHIJKLMNOPQRS");
        long.hostname = text("abcdefghijklmnop");
        long.firmware = text("0123456789abcdef");
        long.build = text("0123456789abcdef");
        // a schema-7 status (no update) is as long as it was; the update adds its 8 bytes, the
        // progress its 14, the RF switches their 2
        assert_eq!(long.encode().len(), MAX_BYTES - UPDATE_BYTES - PROGRESS_BYTES - RF_BYTES);
        long.update = Some(Update { id: 0x0102_0304, kind: UpdateKind::Panel, installing: false, left_s: 299 });
        assert_eq!(long.encode().len(), MAX_BYTES - PROGRESS_BYTES - RF_BYTES);
        long.progress = Some(Progress { component: component::UI, stage: stage::INSTALLING, step: step::SEND, reason: 0, index: 5, count: 6, done: 1, total: 2 });
        assert_eq!(long.encode().len(), MAX_BYTES - RF_BYTES);
        long.rf = Some(Rf { system: false, radios: [true, false] });
        assert_eq!(long.encode().len(), MAX_BYTES);
        assert_eq!(Status::decode(&long.encode()), Ok(long.clone()));
        let mut bad = b.clone();
        bad[0] = 2;
        assert!(Status::decode(&bad).is_err());
        assert!(Status::decode(&b[..b.len() - 1]).is_err());
        let mut bad = b.clone();
        bad[10] = 9; // mode
        assert!(Status::decode(&bad).is_err());
    }

    #[test]
    fn a_staged_update_rides_the_status_and_old_panels_never_see_it() {
        let mut s = sample();
        let plain = s.encode();
        // without an update the record is the schema-7 one, byte for byte (flag bit 6 clear)
        assert_eq!(plain[1] & 64, 0);
        s.update = Some(Update { id: 7, kind: UpdateKind::Rack, installing: false, left_s: 288 });
        let b = s.encode();
        assert_eq!(b.len(), plain.len() + UPDATE_BYTES);
        assert_eq!(Status::decode(&b), Ok(s.clone()));
        s.update = Some(Update { id: 7, kind: UpdateKind::Rack, installing: true, left_s: 0 });
        assert_eq!(Status::decode(&s.encode()), Ok(s.clone()));
        // the schema-7 panel's check (flags under 64, nothing after the texts) refuses it, which
        // is why the rack sends it only to a schema-8 panel
        assert!(b[1] >= 64);
        // damaged update fields are refused
        let mut bad = b.clone();
        let k = bad.len() - 4;
        bad[k] = 3;
        assert_eq!(Status::decode(&bad), Err(Error::Format));
        let mut bad = b.clone();
        let k = bad.len() - 3;
        bad[k] = 2;
        assert_eq!(Status::decode(&bad), Err(Error::Format));
        assert_eq!(Status::decode(&b[..b.len() - 1]), Err(Error::Format));
        assert!(crate::state::SCHEMA >= UPDATE_SCHEMA && UPDATE_SCHEMA > SCHEMA);
    }

    #[test]
    fn an_update_in_progress_rides_the_status_for_schema_9_panels() {
        let mut s = sample();
        let without = s.encode();
        s.progress = Some(Progress { component: component::MAIN, stage: stage::INSTALLING, step: step::WRITE, reason: 0, index: 7, count: 9, done: 65_536, total: 696_816 });
        let b = s.encode();
        assert_eq!(b.len(), without.len() + PROGRESS_BYTES);
        assert_eq!(b[1] & 128, 128);
        assert_eq!(Status::decode(&b), Ok(s.clone()));
        // with the staged update's record too, and a component this panel does not know yet
        s.update = Some(Update { id: 2, kind: UpdateKind::Rack, installing: true, left_s: 0 });
        s.progress = Some(Progress { component: 9, stage: stage::FAILED, step: 40, reason: 0x2a, index: 0, count: 0, done: 0, total: 0 });
        assert_eq!(Status::decode(&s.encode()), Ok(s.clone()));
        assert_eq!(Status::decode(&b[..b.len() - 1]), Err(Error::Format));
        // the schema-8 panel's check (flags under 128) refuses it: sent only to schema 9
        assert!(crate::state::SCHEMA >= PROGRESS_SCHEMA && PROGRESS_SCHEMA > UPDATE_SCHEMA);
    }

    #[test]
    fn each_step_has_its_place_in_the_update() {
        use step::*;
        assert_eq!(place(component::MAIN, false, RECEIVE), (1, 9));
        assert_eq!(place(component::MAIN, false, CHECK), (2, 9));
        assert_eq!(place(component::MAIN, false, WAIT_CONFIRM), (3, 9));
        // the check before the write is the later one
        assert_eq!(place(component::MAIN, true, STOP_AUDIO), (4, 9));
        assert_eq!(place(component::MAIN, true, CHECK), (5, 9));
        assert_eq!(place(component::MAIN, true, WRITE), (7, 9));
        assert_eq!(place(component::MAIN, true, RESTART), (9, 9));
        assert_eq!(place(component::UI, true, SEND), (5, 6));
        assert_eq!(place(component::UI, true, ERASE), (0, 0));
        // parts not updatable yet, and steps not known: no place
        assert_eq!(place(component::RADIO, true, WRITE), (0, 0));
        assert_eq!(place(component::MAIN, true, 40), (0, 0));
    }

    #[test]
    fn update_requests_cross_the_wire_with_their_payload_and_id() {
        for r in [Request::UpdateConfirm(0xDEAD_BEEF), Request::UpdateCancel(5)] {
            let b = r.encode(9);
            assert_eq!(Request::decode(&b), Ok((9, r.clone())));
            // the kind without the payload is not an update request
            let mut bad = b;
            bad[4] ^= 1;
            let crc = crc16(&bad[..22]).to_le_bytes();
            bad[22..].copy_from_slice(&crc);
            assert_eq!(Request::decode(&bad), Err(Error::Format));
        }
        let mut bus = Bus { target: Target::new(), selected: 0, writes: 0 };
        let mut host = Host::new();
        let mut st = sample();
        st.update = Some(Update { id: 3, kind: UpdateKind::Panel, installing: false, left_s: 100 });
        let s = st.encode();
        assert_eq!(run(host.service(&mut bus, &s, None, false)), Ok(None));
        assert_eq!(bus.target.status(), Some(&st));
        let seq = bus.target.queue(Request::UpdateConfirm(3), 0).unwrap();
        assert_eq!(run(host.service(&mut bus, &s, None, true)), Ok(Some((seq, Request::UpdateConfirm(3)))));
        assert_eq!(run(host.service(&mut bus, &s, Some((seq, NO_UPDATE)), false)), Ok(None));
        assert_eq!(bus.target.ack(), Some(Ack { sequence: seq, result: NO_UPDATE }));
    }

    #[test]
    fn the_panel_checks_addresses_as_the_rack_does() {
        let mut n = Net { mode: Mode::Static, ip: [192, 168, 0, 200], prefix: 24, gateway: [192, 168, 0, 2], dns: [1, 1, 1, 1] };
        assert_eq!(n.problem(), None);
        n.gateway = [10, 0, 0, 1];
        assert!(n.problem().is_some());
        n.gateway = [0; 4];
        n.ip = [192, 168, 0, 255];
        assert!(n.problem().is_some());
        n.ip = [192, 168, 0, 0];
        assert!(n.problem().is_some());
        n.ip = [192, 168, 0, 9];
        n.prefix = 31;
        assert!(n.problem().is_some());
        n.prefix = 24;
        n.dns = [224, 0, 0, 1];
        assert!(n.problem().is_some());
        assert_eq!(Net::DHCP.problem(), None);
        assert!(name_valid("OSRF Rack"));
        assert!(!name_valid(" x"));
        assert!(!name_valid(""));
        assert!(!name_valid("ABCDEFGHIJKLMNOPQ"));
    }

    #[test]
    fn status_and_requests_cross_the_wire_once() {
        let mut bus = Bus { target: Target::new(), selected: 0, writes: 0 };
        let mut host = Host::new();
        let s = sample().encode();
        // nothing to show yet: nothing sent
        assert_eq!(run(host.service(&mut bus, &[], None, false)), Ok(None));
        assert_eq!(bus.writes, 0);
        // the panel cannot queue before it has a status
        assert_eq!(bus.target.queue(Request::Confirm, 0), Err(Error::Sequence));
        assert_eq!(run(host.service(&mut bus, &s, None, false)), Ok(None));
        assert_eq!(bus.target.status(), Some(&sample()));
        let writes = bus.writes;
        // unchanged: not sent again
        assert_eq!(run(host.service(&mut bus, &s, None, true)), Ok(None));
        assert_eq!(bus.writes, writes + 1); // the INFO poll
        // a request goes to the platform once, and its answer back
        let seq = bus.target.queue(Request::Name(text("Stage Left")), 10).unwrap();
        assert_eq!(bus.target.queue(Request::Confirm, 10), Err(Error::Sequence));
        assert_eq!(run(host.service(&mut bus, &s, None, true)), Ok(Some((seq, Request::Name(text("Stage Left"))))));
        assert_eq!(run(host.service(&mut bus, &s, None, true)), Ok(None));
        assert_eq!(host.waiting(), Some(seq));
        assert_eq!(run(host.service(&mut bus, &s, Some((seq, LOCKED)), true)), Ok(None));
        assert_eq!(bus.target.ack(), Some(Ack { sequence: seq, result: LOCKED }));
        assert!(!bus.target.has_request());
        // a later request with a network setting
        let n = Net { mode: Mode::Static, ip: [10, 1, 2, 3], prefix: 16, gateway: [10, 1, 0, 1], dns: [0; 4] };
        let seq2 = bus.target.queue(Request::Net(n), 20).unwrap();
        assert_ne!(seq2, seq);
        assert_eq!(run(host.service(&mut bus, &s, None, true)), Ok(Some((seq2, Request::Net(n)))));
        // a changed status follows
        let mut t = sample();
        t.trial = Some(Trial { want: n, applied: false, revert_in_s: 61 });
        assert_eq!(run(host.service(&mut bus, &t.encode(), Some((seq2, ACCEPTED)), false)), Ok(None));
        assert_eq!(bus.target.status(), Some(&t));
        assert_eq!(bus.target.ack(), Some(Ack { sequence: seq2, result: ACCEPTED }));
        // a panel that lost its status (new session) gets it again
        bus.target.disconnect();
        assert_eq!(run(host.service(&mut bus, &t.encode(), None, true)), Ok(None));
        assert_eq!(bus.target.status(), None);
        assert_eq!(run(host.service(&mut bus, &t.encode(), None, false)), Ok(None));
        assert_eq!(bus.target.status(), Some(&t));
    }

    #[test]
    fn panel_ident_round_trip() {
        let i = Ident { major: 0, minor: 1, patch: 2, build: 77, board: 2, sha: [1, 2, 3, 4, 5] };
        let b = i.encode();
        assert_eq!(Ident::decode(&b), Some(i));
        assert_eq!(i.version_text().as_str(), "0.1.2+77");
        // an older panel's zeros: no identity
        assert_eq!(Ident::decode(&[0; 14]), None);
    }

    #[test]
    fn bad_packets_and_stale_requests() {
        let mut t = Target::new();
        assert_eq!(t.write(&[0x30]), None);
        assert_eq!(t.write(&[DATA, 0, 1, 2, 3]), Some(Err(Error::Checksum)));
        let b = sample().encode();
        let (l, c) = ((b.len() as u16).to_le_bytes(), crc16(&b).to_le_bytes());
        for (i, chunk) in b.chunks(CHUNK).enumerate() {
            let mut p = std::vec![DATA, i as u8, l[0], l[1], c[0], c[1]];
            p.extend_from_slice(chunk);
            let k = crc16(&p).to_le_bytes();
            p.extend_from_slice(&k);
            assert!(t.write(&p).unwrap().is_ok());
        }
        assert!(t.status().is_some());
        let seq = t.queue(Request::Revert, 0).unwrap();
        // an answer to another sequence is ignored
        let mut p = [RESULT, 99, 0, ACCEPTED, 0, 0];
        let k = crc16(&p[..4]).to_le_bytes();
        p[4..].copy_from_slice(&k);
        assert_eq!(t.write(&p), Some(Ok(false)));
        assert!(t.has_request());
        t.expire(3000);
        assert!(!t.has_request());
        assert!(t.queue(Request::Name(text(" bad")), 3000).is_err());
        assert_ne!(t.queue(Request::Confirm, 3000), Ok(seq));
    }

    #[test]
    fn a_reset_crosses_the_wire_only_with_its_payload() {
        let mut bus = Bus { target: Target::new(), selected: 0, writes: 0 };
        let mut host = Host::new();
        let s = sample().encode();
        assert_eq!(run(host.service(&mut bus, &s, None, false)), Ok(None));
        let seq = bus.target.queue(Request::Reset, 0).unwrap();
        assert_eq!(run(host.service(&mut bus, &s, None, true)), Ok(Some((seq, Request::Reset))));
        // kind 5 without the payload (a good checksum) is not a reset
        let mut b = Request::Reset.encode(7);
        assert_eq!(Request::decode(&b), Ok((7, Request::Reset)));
        b[5] ^= 1;
        let crc = crc16(&b[..22]).to_le_bytes();
        b[22..].copy_from_slice(&crc);
        assert_eq!(Request::decode(&b), Err(Error::Format));
    }
}
