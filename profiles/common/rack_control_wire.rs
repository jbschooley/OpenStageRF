// SPDX-License-Identifier: AGPL-3.0-or-later
//! Paired M7/M4 wire format. Explicit bytes only; never share Rust pointers, queues or locks.
//!
//! Version 2 (`RCS2`, `docs/control/VISIONCB_HTTP_API.md` Q8/Q10, 2026-10-23): the state packet
//! also carries the M7's input meters as API level codes ([`State::meters`]) and its answers
//! to sequenced requests ([`State::replies`]); a sequenced request ([`encode_sequenced`],
//! type 3) wraps a v1 command, or a network setting ([`NetSetting`]), with a sequence number
//! the answer names, so the API learns the M7's exact reason for a refusal instead of waiting
//! for its deadline.  The panel's commands (type 1) and layout requests (type 2) are unchanged.
//!
//! Channel picks (2026-10-24): a tune ([`Tune`], type 5, also inside a sequenced request) moves
//! the radio to a frequency and either keeps a channel-plan pick with it or is a typed
//! frequency; the state packet carries the pick the M7 holds for the frequency it is on
//! ([`State::pick`]).
//!
//! Version 3 (`RCS3`, 2026-10-24): the state packet also carries each mix strip's peak after
//! its master gain ([`State::mix_peaks`]), for mix meters that show what the gain does
//! (clipping included).
//!
//! System settings (2026-10-25): a network setting also names a name server and can turn
//! networking off ([`NetSetting`], 15 bytes); a sequenced request can carry the system settings
//! record ([`Sequenced::System`], type 7, `osrf_control::settings`), opaque to the M7.
//!
//! Version 4 (`RCS4`, 2026-10-26): the RF switch.  A request ([`Rf`], type 8, also inside a
//! sequenced request) turns one radio's carrier, or the system switch over every radio, on or
//! off; the state packet carries both switches and what each radio holds ([`State::rf`]).
// shared by the M7, the M4 and host tests; each uses part of it
#![allow(dead_code)]
use osrf_app_audio_link::{
    layout::{Error, Request, Snapshot},
    RackCommand,
};
use osrf_mix_layout::{Definition, Layout, Mix, Settings, Width};
pub const BYTES: usize = osrf_rt1176_ipc::control::BYTES;
const BASE: usize = 4 + osrf_panel::state::CONFIG_BYTES;
const LAYOUT: usize = BASE + 32;
const DEFS: usize = LAYOUT + 54;
const RESULT: usize = DEFS + 16 * 14;
const METERS: usize = RESULT + 5;
const REPLIES: usize = METERS + 32;
/// Answers a state packet carries: the newest ones (the M7 takes one request per 20 ms pass
/// and publishes ~10 times a second, so each answer is in several packets).
pub const MAX_REPLIES: usize = 8;
const PICK: usize = REPLIES + 1 + MAX_REPLIES * 3;
/// Mix strips whose peaks the state packet carries.
pub const MIX_STRIPS: usize = 8;
const MIX_PEAKS: usize = PICK + 9;
const RF: usize = MIX_PEAKS + 1 + MIX_STRIPS * 6;
pub const STATE_BYTES: usize = RF + 1;
const _: () = assert!(STATE_BYTES <= BYTES);

/// The M7's answer to sequenced request `seq`: [`refusal::ACCEPTED`] or why not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    pub seq: u16,
    pub code: u8,
}

/// [`Reply::code`] values.
pub mod refusal {
    /// Taken into the rack's queue (for a setting: the published state then shows it).
    pub const ACCEPTED: u8 = 0;
    pub const LAYOUT_BUSY: u8 = 1;
    pub const QUEUE_FULL: u8 = 2;
    pub const FREQUENCY_RANGE: u8 = 3;
    pub const NAME_EMPTY: u8 = 4;
    pub const NAME_TOO_LONG: u8 = 5;
    pub const NAME_BAD_CHAR: u8 = 6;
    pub const NOT_ON_AIR: u8 = 7;
    pub const GAIN_RANGE: u8 = 8;
    pub const NO_SUCH_INPUT: u8 = 9;
    pub const MALFORMED: u8 = 10;
    pub const NET_INVALID: u8 = 11;
    /// The settings store cannot be written (it is read-only this boot).
    pub const STORE_READ_ONLY: u8 = 12;
    /// A pick that is not a channel of this rack's channel plan, or not at its frequency.
    pub const NOT_A_CHANNEL: u8 = 13;
    /// No such preset slot, or another preset is still being stored.
    pub const PRESET_REFUSED: u8 = 14;
    /// An RF switch request for a radio this rack does not have.
    pub const NO_SUCH_RADIO: u8 = 15;
    /// What the rack's code says for each refusal, and whether retrying can help.
    pub fn text(code: u8) -> (&'static str, bool) {
        match code {
            ACCEPTED => ("accepted", false),
            LAYOUT_BUSY => ("the rack is applying a mix layout change; retry", true),
            QUEUE_FULL => ("the rack's command queue is full; retry", true),
            FREQUENCY_RANGE => ("outside this rack's tuning range (the carrier wholly inside 470-608 MHz)", false),
            NAME_EMPTY => ("a mix name needs 1 to 8 characters", false),
            NAME_TOO_LONG => ("a mix name has at most 8 characters", false),
            NAME_BAD_CHAR => ("a mix name takes only letters A-Z and a-z, digits 0-9, space and -", false),
            NOT_ON_AIR => ("that mix is not on air on this rack's carrier", false),
            GAIN_RANGE => ("a level is -90 to +10 dB", false),
            NO_SUCH_INPUT => ("the route names an input this rack does not have", false),
            NET_INVALID => ("not a usable network setting", false),
            STORE_READ_ONLY => ("the rack's settings store is read-only this boot", false),
            NOT_A_CHANNEL => ("not a channel of this rack's channel plan", false),
            PRESET_REFUSED => ("no such preset slot, or another preset is still being stored", true),
            NO_SUCH_RADIO => ("this rack has no such radio", false),
            _ => ("the rack could not read the request", false),
        }
    }
}

/// A network setting (`/config/network`, kept in the M7's store).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetSetting {
    pub dhcp: bool,
    pub ip: [u8; 4],
    pub prefix: u8,
    pub gateway: [u8; 4],
    /// A static address's name server (0.0.0.0 = none).
    pub dns: [u8; 4],
    /// Networking off (with `dhcp`, so a firmware that reads only the first 10 bytes uses DHCP).
    pub off: bool,
}

/// [`NetSetting::encode`]'s length: the 10 bytes of `net/ipv4` and the 5 of `net/extra`.
pub const NET_BYTES: usize = 15;

impl NetSetting {
    pub const DHCP: NetSetting = NetSetting { dhcp: true, ip: [0; 4], prefix: 0, gateway: [0; 4], dns: [0; 4], off: false };
    /// Usable: DHCP (or off), or a unicast host address with a prefix of 1..=30 and, if any, a
    /// gateway inside its subnet and a unicast name server (the API's `NetConfig::valid`,
    /// checked again here).
    pub fn valid(&self) -> bool {
        if self.dhcp {
            return self.ip == [0; 4] && self.prefix == 0 && self.gateway == [0; 4] && self.dns == [0; 4];
        }
        if self.off || !(1..=30).contains(&self.prefix) || self.ip[0] >= 224 || self.ip[0] == 127 || self.ip[0] == 0 {
            return false;
        }
        let d = self.dns;
        if d != [0; 4] && (d[0] == 0 || d[0] == 127 || d[0] >= 224) {
            return false;
        }
        let ip = u32::from_be_bytes(self.ip);
        let mask = u32::MAX << (32 - self.prefix as u32);
        let gw = u32::from_be_bytes(self.gateway);
        ip & !mask != 0 && ip & !mask != !mask && (gw == 0 || (gw & mask == ip & mask && gw != ip))
    }
    /// `[dhcp, a.b.c.d, prefix, gateway (4), flags (bit 0 off), dns (4)]`.
    pub fn encode(&self) -> [u8; NET_BYTES] {
        let mut b = [0; NET_BYTES];
        b[0] = self.dhcp as u8;
        b[1..5].copy_from_slice(&self.ip);
        b[5] = self.prefix;
        b[6..10].copy_from_slice(&self.gateway);
        b[10] = self.off as u8;
        b[11..15].copy_from_slice(&self.dns);
        b
    }
    /// 15 bytes, or the 10 of a setting stored before name servers (no name server, on).
    pub fn decode(b: &[u8]) -> Option<NetSetting> {
        if (b.len() != NET_BYTES && b.len() != 10) || b[0] > 1 || b.get(10).is_some_and(|f| *f > 1) {
            return None;
        }
        let n = NetSetting {
            dhcp: b[0] == 1,
            ip: b[1..5].try_into().ok()?,
            prefix: b[5],
            gateway: b[6..10].try_into().ok()?,
            off: b.get(10) == Some(&1),
            dns: b.get(11..15).map_or(Some([0; 4]), |d| d.try_into().ok())?,
        };
        n.valid().then_some(n)
    }
}

/// The system settings record (`osrf_control::settings::RECORD_BYTES`), kept by the M7 as is.
pub const SYSTEM_BYTES: usize = 64;

/// The radio to `khz`: with `pick` (`Selection::to_words`, its second word `khz`), the
/// operator's channel-plan pick, which the M7 keeps; without, a typed frequency, after which the
/// M7 keeps its pick only if `khz` is that pick's channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tune {
    pub khz: u32,
    pub pick: Option<[u32; 2]>,
}

/// Type 5: `[5, khz (LE u32), 1 + hash (LE u32) + channel kHz (LE u32) | 0]`, 14 bytes.
pub fn encode_tune(t: &Tune) -> ([u8; BYTES], usize) {
    let mut b = [0; BYTES];
    b[0] = 5;
    b[1..5].copy_from_slice(&t.khz.to_le_bytes());
    if let Some(w) = t.pick {
        b[5] = 1;
        b[6..10].copy_from_slice(&w[0].to_le_bytes());
        b[10..14].copy_from_slice(&w[1].to_le_bytes());
    }
    (b, 14)
}
pub fn decode_tune(b: &[u8]) -> Option<Tune> {
    if b.len() != 14 || b[0] != 5 || b[5] > 1 {
        return None;
    }
    let word = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    if b[5] == 0 && word(6) | word(10) != 0 {
        return None;
    }
    Some(Tune {
        khz: word(1),
        pick: (b[5] == 1).then(|| [word(6), word(10)]),
    })
}

/// The RF switch: one radio's carrier ([`Rf::target`] its radio index) or the system switch
/// over every radio ([`RF_SYSTEM`]) on or off.  A radio transmits only while both its own switch
/// and the system switch are on; turning the system switch off keeps each radio's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rf {
    pub target: u8,
    pub on: bool,
}
/// [`Rf::target`] of the system switch.
pub const RF_SYSTEM: u8 = 0xFF;

/// Type 8: `[8, target, on]`.
pub fn encode_rf(r: &Rf) -> ([u8; BYTES], usize) {
    let mut b = [0; BYTES];
    b[0] = 8;
    b[1] = r.target;
    b[2] = r.on as u8;
    (b, 3)
}
pub fn decode_rf(b: &[u8]) -> Option<Rf> {
    if b.len() != 3 || b[0] != 8 || b[2] > 1 {
        return None;
    }
    Some(Rf { target: b[1], on: b[2] == 1 })
}

/// The RF switches as the M7 holds them ([`State::rf`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RfState {
    /// The system switch.
    pub system: bool,
    /// Each radio's own switch.
    pub radios: [bool; 2],
    /// Each radio's carrier as its transmitter last switched it (true: on air).
    pub transmitting: [bool; 2],
}
impl RfState {
    pub const ON: RfState = RfState { system: true, radios: [true; 2], transmitting: [true; 2] };
    /// bit 0 system, 1..2 the radios' switches, 3..4 transmitting.
    pub fn encode(&self) -> u8 {
        self.system as u8
            | (self.radios[0] as u8) << 1
            | (self.radios[1] as u8) << 2
            | (self.transmitting[0] as u8) << 3
            | (self.transmitting[1] as u8) << 4
    }
    pub fn decode(b: u8) -> Option<RfState> {
        (b < 1 << 5).then(|| RfState {
            system: b & 1 != 0,
            radios: [b & 2 != 0, b & 4 != 0],
            transmitting: [b & 8 != 0, b & 16 != 0],
        })
    }
}

/// Largest preset record ([`PresetOp`]): the shared block's slot (`osrf_rt1176_ipc::presets`).
pub const PRESET_BYTES: usize = osrf_rt1176_ipc::presets::RECORD_BYTES;

/// Keep `record[..len]` as preset `slot` in the settings store, or (`len` 0) delete it.  Opaque
/// to the M7 (`osrf_control::preset::Preset::encode`): the M4 interprets and recalls it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresetOp {
    pub slot: u8,
    pub len: u16,
    pub record: [u8; PRESET_BYTES],
}

/// A sequenced request's content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sequenced {
    Command(RackCommand),
    Net(NetSetting),
    Tune(Tune),
    /// Type 6: `[6, slot, len (LE u16), record...]`.
    Preset(PresetOp),
    /// Type 7: `[7, record (64)]`, the system settings to keep.
    System([u8; SYSTEM_BYTES]),
    /// Type 8: an RF switch ([`encode_rf`]).
    Rf(Rf),
}

/// Type 3: `[3, seq (LE u16), inner...]`, inner a v1 command packet (type 1) or a network
/// setting (`[4, NetSetting::encode]`).
pub fn encode_sequenced(seq: u16, r: &Sequenced) -> ([u8; BYTES], usize) {
    let mut b = [0; BYTES];
    b[0] = 3;
    b[1..3].copy_from_slice(&seq.to_le_bytes());
    let n = match r {
        Sequenced::Command(c) => {
            let (inner, n) = encode_command(c);
            b[3..3 + n].copy_from_slice(&inner[..n]);
            n
        }
        Sequenced::Net(s) => {
            b[3] = 4;
            b[4..4 + NET_BYTES].copy_from_slice(&s.encode());
            1 + NET_BYTES
        }
        Sequenced::System(r) => {
            b[3] = 7;
            b[4..4 + SYSTEM_BYTES].copy_from_slice(r);
            1 + SYSTEM_BYTES
        }
        Sequenced::Tune(t) => {
            let (inner, n) = encode_tune(t);
            b[3..3 + n].copy_from_slice(&inner[..n]);
            n
        }
        Sequenced::Rf(r) => {
            let (inner, n) = encode_rf(r);
            b[3..3 + n].copy_from_slice(&inner[..n]);
            n
        }
        Sequenced::Preset(p) => {
            let len = (p.len as usize).min(PRESET_BYTES);
            b[3] = 6;
            b[4] = p.slot;
            b[5..7].copy_from_slice(&(len as u16).to_le_bytes());
            b[7..7 + len].copy_from_slice(&p.record[..len]);
            4 + len
        }
    };
    (b, 3 + n)
}

/// A type 3 packet: its sequence number and content (`None` content: malformed, still
/// answerable by its sequence number).
pub fn decode_sequenced(b: &[u8]) -> Option<(u16, Option<Sequenced>)> {
    if b.len() < 4 || b[0] != 3 {
        return None;
    }
    let seq = u16::from_le_bytes([b[1], b[2]]);
    let inner = &b[3..];
    let r = match inner[0] {
        1 => decode_command(inner).map(Sequenced::Command),
        4 => NetSetting::decode(&inner[1..]).map(Sequenced::Net),
        5 => decode_tune(inner).map(Sequenced::Tune),
        8 => decode_rf(inner).map(Sequenced::Rf),
        7 if inner.len() == 1 + SYSTEM_BYTES => inner[1..].try_into().ok().map(Sequenced::System),
        6 if inner.len() >= 4 => {
            let len = u16::from_le_bytes([inner[2], inner[3]]) as usize;
            (len <= PRESET_BYTES && inner.len() >= 4 + len).then(|| {
                let mut record = [0; PRESET_BYTES];
                record[..len].copy_from_slice(&inner[4..4 + len]);
                Sequenced::Preset(PresetOp { slot: inner[1], len: len as u16, record })
            })
        }
        _ => None,
    };
    Some((seq, r))
}

/// What the M7 checks a sequenced command against before it queues it (the checks its audio
/// task and `control_line` make, done first so the answer names the reason).
#[derive(Clone, Copy, Debug)]
pub struct Context {
    /// A layout change is pending (`RackLink::layouts.busy()`).
    pub busy: bool,
    /// Mixes on air (positions on the carrier).
    pub positions: usize,
    /// Input channels (`None` until the audio task first reports them).
    pub channels: Option<u8>,
    /// Mix ids on air.
    pub on_air: u16,
}

/// [`refusal::ACCEPTED`] if `c` passes the M7's checks in `ctx`, else why not.
pub fn check(c: &RackCommand, ctx: &Context) -> u8 {
    use refusal::*;
    let fits = |ch: u8| ch == osrf_panel::rack::NO_INPUT || ctx.channels.is_none_or(|n| ch < n);
    match *c {
        _ if ctx.busy => LAYOUT_BUSY,
        RackCommand::MixSettings { mix, left, right, gain, .. } => {
            if mix as usize >= ctx.positions {
                NOT_ON_AIR
            } else if !(-900..=100).contains(&gain) {
                GAIN_RANGE
            } else if !fits(left) || !fits(right) {
                NO_SUCH_INPUT
            } else {
                ACCEPTED
            }
        }
        RackCommand::MixName { id, name } => {
            let Ok(text) = core::str::from_utf8(&name) else { return NAME_BAD_CHAR };
            match osrf_link_mode::label::check(text) {
                Err(osrf_link_mode::label::LabelError::Empty) => NAME_EMPTY,
                Err(osrf_link_mode::label::LabelError::TooLong) => NAME_TOO_LONG,
                Err(_) => NAME_BAD_CHAR,
                Ok(_) if id >= 16 || ctx.on_air & (1 << id) == 0 => NOT_ON_AIR,
                Ok(_) => ACCEPTED,
            }
        }
        RackCommand::Retune { khz } => {
            let half = osrf_link_mode::CARRIER_KHZ.div_ceil(2);
            if khz >= 470_000 + half && khz <= 608_000 - half {
                ACCEPTED
            } else {
                FREQUENCY_RANGE
            }
        }
        _ => ACCEPTED,
    }
}

/// A 24-bit peak magnitude as the API's level code (`round(2 x (dBFS + 127.5))`, 0..255, 0 =
/// silence; API.md §4).  log2 from the exponent and a quadratic fit of the mantissa (within
/// 0.01 octave, 0.06 dB), single precision: a few dozen cycles on the M7's FPU.
pub fn level_code(peak: u32) -> u8 {
    if peak == 0 {
        return 0;
    }
    let p = peak.min(0x7F_FFFF);
    let e = 31 - p.leading_zeros();
    // the mantissa in [0, 1)
    let x = (p as f32) / ((1u32 << e) as f32) - 1.0;
    let log2 = e as f32 + x + 0.346_607 * x * (1.0 - x);
    // dBFS of full scale 2^23: 20 log10(2) (log2 - 23)
    let dbfs = 6.020_6 * (log2 - 23.0);
    let v = 2.0 * (dbfs + 127.5) + 0.5;
    if v <= 0.0 {
        0
    } else if v >= 255.0 {
        255
    } else {
        v as u8
    }
}

pub struct State {
    pub view: osrf_panel::rack::View,
    pub khz: u32,
    pub layout: Snapshot,
    pub definitions: [Option<Definition>; 16],
    pub result: Option<(u32, Error)>,
    /// Per rack input channel: the peak level as an API level code ([`level_code`]).
    pub meters: [u8; 32],
    /// The newest answers to sequenced requests, oldest first.
    pub replies: heapless::Vec<Reply, MAX_REPLIES>,
    /// The channel-plan pick the M7 holds for the frequency the radio is on (`None`: Custom).
    pub pick: Option<[u32; 2]>,
    /// Per mix strip: (left, right) peak magnitude after the master gain (24-bit full scale,
    /// a clipped sample 0x7F_FFFF), held since the last packet; `None` when the M7's feed does
    /// not measure mixes.
    pub mix_peaks: Option<[(u32, u32); MIX_STRIPS]>,
    /// The RF switches (v4).
    pub rf: RfState,
}
fn error_code(e: Error) -> u8 {
    match e {
        Error::Invalid => 1,
        Error::NoCapacity => 2,
        Error::NoProfile => 3,
        Error::LastMix => 4,
        Error::Unavailable => 5,
        Error::Stale => 6,
        Error::Unverified => 7,
        Error::Confirm(n) => 8 + n.min(16),
    }
}
fn error_from(n: u8) -> Option<Error> {
    Some(match n {
        1 => Error::Invalid,
        2 => Error::NoCapacity,
        3 => Error::NoProfile,
        4 => Error::LastMix,
        5 => Error::Unavailable,
        6 => Error::Stale,
        7 => Error::Unverified,
        8..=24 => Error::Confirm(n - 8),
        _ => return None,
    })
}
pub fn encode_state(state: &State) -> Option<[u8; BYTES]> {
    let mut out = [0; BYTES];
    out[..4].copy_from_slice(b"RCS4");
    out[4..BASE].copy_from_slice(&osrf_panel::state::encode(&state.view, state.khz).ok()?);
    out[BASE..LAYOUT].copy_from_slice(&state.view.levels);
    out[LAYOUT..LAYOUT + 4].copy_from_slice(&state.layout.revision.to_le_bytes());
    out[LAYOUT + 4] = state.layout.layout.mode;
    out[LAYOUT + 5] = state.layout.layout.entries.len() as u8;
    for (i, e) in state.layout.layout.entries.iter().enumerate() {
        let at = LAYOUT + 6 + i * 3;
        out[at] = e.id;
        out[at + 1] = if e.width == Width::Mono { 1 } else { 2 };
        out[at + 2] = e.active as u8;
    }
    for (i, d) in state.definitions.iter().enumerate() {
        let at = DEFS + i * 14;
        if let Some(d) = d {
            out[at] = 1;
            out[at + 1..at + 9].copy_from_slice(&d.name);
            out[at + 9] = d.settings.left;
            out[at + 10] = d.settings.right;
            out[at + 11..at + 13].copy_from_slice(&d.settings.gain.to_le_bytes());
            out[at + 13] = d.settings.mute as u8;
        }
    }
    if let Some((revision, error)) = state.result {
        out[RESULT..RESULT + 4].copy_from_slice(&revision.to_le_bytes());
        out[RESULT + 4] = error_code(error);
    }
    out[METERS..REPLIES].copy_from_slice(&state.meters);
    out[REPLIES] = state.replies.len() as u8;
    for (k, r) in state.replies.iter().enumerate() {
        let at = REPLIES + 1 + k * 3;
        out[at..at + 2].copy_from_slice(&r.seq.to_le_bytes());
        out[at + 2] = r.code;
    }
    if let Some(w) = state.pick {
        out[PICK] = 1;
        out[PICK + 1..PICK + 5].copy_from_slice(&w[0].to_le_bytes());
        out[PICK + 5..PICK + 9].copy_from_slice(&w[1].to_le_bytes());
    }
    if let Some(p) = state.mix_peaks {
        out[MIX_PEAKS] = 1;
        for (k, (l, r)) in p.iter().enumerate() {
            let at = MIX_PEAKS + 1 + k * 6;
            out[at..at + 3].copy_from_slice(&(*l).min(0xFF_FFFF).to_le_bytes()[..3]);
            out[at + 3..at + 6].copy_from_slice(&(*r).min(0xFF_FFFF).to_le_bytes()[..3]);
        }
    }
    out[RF] = state.rf.encode();
    Some(out)
}
pub fn decode_state(bytes: &[u8]) -> Option<State> {
    if bytes.len() != STATE_BYTES || &bytes[..4] != b"RCS4" {
        return None;
    }
    let (mut view, khz) = osrf_panel::state::decode(&bytes[4..BASE]).ok()?;
    view.levels.copy_from_slice(&bytes[BASE..LAYOUT]);
    if view.levels.iter().any(|x| *x > 100) {
        return None;
    }
    let revision = u32::from_le_bytes(bytes[LAYOUT..LAYOUT + 4].try_into().ok()?);
    let mode = bytes[LAYOUT + 4];
    osrf_link_mode::MENU.get(mode as usize)?;
    let count = bytes[LAYOUT + 5] as usize;
    if count > 16 {
        return None;
    }
    let mut entries = osrf_mix_layout::Entries::new();
    for i in 0..count {
        let at = LAYOUT + 6 + i * 3;
        let width = match bytes[at + 1] {
            1 => Width::Mono,
            2 => Width::Stereo,
            _ => return None,
        };
        if bytes[at + 2] > 1 {
            return None;
        }
        entries
            .push(Mix {
                id: bytes[at],
                width,
                active: bytes[at + 2] != 0,
            })
            .ok()?;
    }
    let layout = Layout { mode, entries };
    layout.validate().ok()?;
    let mut definitions = [None; 16];
    for (i, d) in definitions.iter_mut().enumerate() {
        let at = DEFS + i * 14;
        match bytes[at] {
            0 => (),
            1 => {
                if bytes[at + 13] > 1 {
                    return None;
                }
                let gain = i16::from_le_bytes(bytes[at + 11..at + 13].try_into().ok()?);
                if !(-900..=100).contains(&gain) {
                    return None;
                }
                *d = Some(Definition {
                    name: bytes[at + 1..at + 9].try_into().ok()?,
                    settings: Settings {
                        left: bytes[at + 9],
                        right: bytes[at + 10],
                        gain,
                        mute: bytes[at + 13] != 0,
                    },
                });
            }
            _ => return None,
        }
    }
    let result = if bytes[RESULT + 4] == 0 {
        None
    } else {
        Some((
            u32::from_le_bytes(bytes[RESULT..RESULT + 4].try_into().ok()?),
            error_from(bytes[RESULT + 4])?,
        ))
    };
    let n = bytes[REPLIES] as usize;
    if n > MAX_REPLIES {
        return None;
    }
    let mut replies = heapless::Vec::new();
    for k in 0..n {
        let at = REPLIES + 1 + k * 3;
        let _ = replies.push(Reply {
            seq: u16::from_le_bytes([bytes[at], bytes[at + 1]]),
            code: bytes[at + 2],
        });
    }
    let pick = match bytes[PICK] {
        0 => None,
        1 => Some([
            u32::from_le_bytes(bytes[PICK + 1..PICK + 5].try_into().ok()?),
            u32::from_le_bytes(bytes[PICK + 5..PICK + 9].try_into().ok()?),
        ]),
        _ => return None,
    };
    let u24 = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], 0]);
    let mix_peaks = match bytes[MIX_PEAKS] {
        0 => None,
        1 => Some(core::array::from_fn(|k| {
            let at = MIX_PEAKS + 1 + k * 6;
            (u24(at), u24(at + 3))
        })),
        _ => return None,
    };
    Some(State {
        view,
        khz,
        layout: Snapshot { revision, layout },
        definitions,
        result,
        meters: bytes[METERS..REPLIES].try_into().ok()?,
        replies,
        pick,
        mix_peaks,
        rf: RfState::decode(bytes[RF])?,
    })
}
pub fn encode_command(command: &RackCommand) -> ([u8; BYTES], usize) {
    let mut b = [0; BYTES];
    b[0] = 1;
    let n = match *command {
        RackCommand::Route { mix, left, right } => {
            b[1] = 1;
            b[2..5].copy_from_slice(&[mix, left, right]);
            5
        }
        RackCommand::MixSettings {
            mix,
            left,
            right,
            gain,
            mute,
        } => {
            b[1] = 2;
            b[2..5].copy_from_slice(&[mix, left, right]);
            b[5..7].copy_from_slice(&gain.to_le_bytes());
            b[7] = mute as u8;
            8
        }
        RackCommand::MixName { id, name } => {
            b[1] = 3;
            b[2] = id;
            b[3..11].copy_from_slice(&name);
            11
        }
        RackCommand::Retune { khz } => {
            b[1] = 4;
            b[2..6].copy_from_slice(&khz.to_le_bytes());
            6
        }
        RackCommand::LinkMode(m) => {
            b[1] = 5;
            b[2] = m;
            3
        }
        RackCommand::Label { mix, name } => {
            b[1] = 6;
            b[2] = mix;
            b[3..11].copy_from_slice(&name);
            11
        }
        RackCommand::MixId { mix, id } => {
            b[1] = 7;
            b[2] = mix;
            b[3] = id;
            4
        }
    };
    (b, n)
}
pub fn decode_command(b: &[u8]) -> Option<RackCommand> {
    if b.len() < 2 || b[0] != 1 {
        return None;
    }
    Some(match (b[1], b.len()) {
        (1, 5) => RackCommand::Route {
            mix: b[2],
            left: b[3],
            right: b[4],
        },
        (2, 8) if b[7] <= 1 => RackCommand::MixSettings {
            mix: b[2],
            left: b[3],
            right: b[4],
            gain: i16::from_le_bytes(b[5..7].try_into().ok()?),
            mute: b[7] != 0,
        },
        (3, 11) => RackCommand::MixName {
            id: b[2],
            name: b[3..11].try_into().ok()?,
        },
        (4, 6) => RackCommand::Retune {
            khz: u32::from_le_bytes(b[2..6].try_into().ok()?),
        },
        (5, 3) => RackCommand::LinkMode(b[2]),
        (6, 11) => RackCommand::Label {
            mix: b[2],
            name: b[3..11].try_into().ok()?,
        },
        (7, 4) => RackCommand::MixId {
            mix: b[2],
            id: b[3],
        },
        _ => return None,
    })
}
pub fn encode_layout(request: Request) -> Option<([u8; BYTES], usize)> {
    let packet = osrf_panel::layouts::Packet {
        session: 1,
        generation: 1,
        sequence: 1,
        request,
    };
    let encoded = packet.encode().ok()?;
    let mut out = [0; BYTES];
    out[0] = 2;
    out[1..1 + encoded.len()].copy_from_slice(&encoded);
    Some((out, 1 + encoded.len()))
}
pub fn decode_layout(bytes: &[u8]) -> Option<Request> {
    if bytes.len() != 1 + osrf_panel::layouts::REQUEST_BYTES || bytes[0] != 2 {
        return None;
    }
    let packet = bytes[1..].try_into().ok()?;
    Some(osrf_panel::layouts::Packet::decode(packet).ok()?.request)
}
