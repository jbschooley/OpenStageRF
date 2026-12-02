// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! The rack's control model (`docs/control/API.md`).
//!
//! One [`State`] holds everything a client can read; every value in it has
//! a path (`/mixes/0/sends/3/gain_db`), and the same path is used by REST,
//! the WebSocket and OSC (decision C1).  This crate owns:
//!
//! - the model and its bounds ([`State`], the `MAX_*` capacities),
//! - the path space ([`tree::Leaf`], [`tree::Node`]): parse, print, walk,
//! - validation and atomic application of changes ([`apply::Txn`]),
//! - JSON in and out without allocation ([`json`]),
//! - the WebSocket / REST envelope ([`proto`]), actions and scenes
//!   ([`actions`]), the parameter table ([`meta`]),
//! - the binary meter frame ([`meters`]), the fader law ([`fader`]) and
//!   the OSC codec ([`osc`]),
//! - applied-state synchronisation for a rack that applies settings itself
//!   ([`rack_sync`], C14): the fan-out to every client, the panel included,
//! - the channel-plan view of the carriers ([`chanplan`]): groups and
//!   channels from the host-generated tables, and the warnings.
//!
//! It knows nothing about sockets: the transport (the host mock in
//! `tools/control_mock`, later embassy-net on the rack) feeds it bytes and
//! sends what it writes.  Capacities are compile-time bounds; how many
//! carriers, mixes per carrier, inputs and packs are actually present is
//! data (decision C2).

pub mod mix_editor;
pub mod actions;
pub mod air;
pub mod apply;
pub mod chanplan;
pub mod fader;
pub mod http;
pub mod json;
pub mod line;
pub mod mdns;
pub mod meta;
pub mod meters;
pub mod openapi;
pub mod osc;
pub mod preset;
pub mod proto;
pub mod rack_server;
pub mod rack_sync;
pub mod settings;
pub mod stream;
pub mod tree;
#[cfg(test)]
mod fuzz_tests;

use heapless::{String, Vec};
pub use osrf_link_mode::{Listen, Width};

/// Rear module slots (CONTRACTS.md §4.1).
pub const MAX_SLOTS: usize = 2;
/// The link modes the API offers, in its index order (`limits.link_modes`,
/// `/carriers/{c}/link_mode`): the rack's menu (`osrf_link_mode::MENU`), so a rack built with
/// the High / Max quality modes (`hq-menu`) offers them too (Jacob 2026-10-23, Q6).  Without
/// `hq-menu` it is the legacy `osrf_link_mode::ALL`, in the same order.
pub const LINK_MODES: &[&osrf_link_mode::LinkMode] = osrf_link_mode::MENU;
/// Input id space per slot: 2 lanes x TDM-16 (C5).
pub const INPUTS_PER_SLOT: usize = 32;
/// Input id space.
pub const MAX_INPUTS: usize = MAX_SLOTS * INPUTS_PER_SLOT;
/// Radio carriers (radio slots, D41).
pub const MAX_CARRIERS: usize = 2;
/// Mix definitions.
pub const MAX_MIXES: usize = osrf_link_mode::MAX_RACK_MIXES;
/// Longest carrier layout: the most mixes any layout of the link-mode table has
/// (`osrf_link_mode::layouts::MAX_MIXES`; experimental denser carriers included).  Which
/// layouts a carrier may take is then the link profiles' and the radio's business
/// ([`apply::check`]).
pub const MAX_MIXES_PER_CARRIER: usize = osrf_link_mode::layouts::MAX_MIXES;
/// Packs remembered.
pub const MAX_PACKS: usize = 16;
/// Scene store slots.
pub const MAX_SCENES: usize = 16;
/// Bytes of UTF-8 in any name.
pub const NAME_LEN: usize = 16;
/// Characters in a mix's name: the mix-name rule the packs show (`osrf_link_mode::label`: 1 to 8
/// characters of `A`-`Z`, `a`-`z`, `0`-`9`, space and `-`, spaces around them trimmed), the same
/// as `[audio] labels` and the labels block on air.
pub const MIX_NAME_LEN: usize = osrf_link_mode::label::LABEL_LEN;

/// Gains are stored in tenths of a dB.
pub type Db10 = i16;
/// -90 dB: "off" (-inf) for sends and masters.
pub const DB_OFF: Db10 = -900;
pub const GAIN_MAX: Db10 = 100;
pub const TRIM_MIN: Db10 = -120;
pub const TRIM_MAX: Db10 = 120;
/// RF power choices in mW (unverified: the list will come from certification).
pub const TX_POWER_OPTIONS: [u16; 5] = [1, 10, 25, 50, 100];
/// Default band when no radio reports its own (470-608 MHz, D52).
pub const DEFAULT_BAND_KHZ: (u32, u32) = (470_000, 608_000);

pub type Name = String<NAME_LEN>;
pub type Short = String<16>;

pub fn name(s: &str) -> Name {
    let mut n = Name::new();
    for c in s.chars() {
        if n.push(c).is_err() {
            break;
        }
    }
    n
}
/// Whether a JSON number is a whole number (`f32::fract` is std-only).
pub(crate) fn whole(n: f32) -> bool {
    n.is_finite() && n == (n as i64) as f32
}

pub fn short(s: &str) -> Short {
    name(s)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateState {
    Idle,
    Staged,
    Applying,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkSpeed {
    Down,
    Half10,
    Full10,
    Half100,
    Full100,
}

#[derive(Clone, Debug, PartialEq)]
pub struct System {
    pub name: Name,
    pub model: Short,
    pub serial: Short,
    pub fw_version: Short,
    pub fw_build: String<24>,
    pub update: UpdateState,
    pub staged_version: Option<Short>,
    pub dhcp: bool,
    pub ip: [u8; 4],
    pub netmask: [u8; 4],
    pub gateway: [u8; 4],
    /// Name server (0.0.0.0 = none); with DHCP the lease's.
    pub dns: [u8; 4],
    /// Networking off: the rack answers nothing on its Ethernet port (front panel only).
    pub net_enabled: bool,
    /// The host name the rack goes by (DHCP option 12, mDNS): from `name` (`settings::hostname`).
    pub hostname: Short,
    pub ip_now: [u8; 4],
    pub mac: [u8; 6],
    pub link: LinkSpeed,
    pub osc_enabled: bool,
    pub osc_port: u16,
    pub osc_write: bool,
    /// An admin password is set (C10): writes need it (`settings`).
    pub auth: bool,
    /// The front panel's display (`/system/panel`).
    pub panel: settings::Panel,
    pub uptime_s: u32,
    pub cpu_pct: u8,
    pub temp_c: f32,
    /// Fingerprint of the rack's stream key (§4.3a): one key for every carrier of the rack, each
    /// carrier salting it with its own transmitter id (2026-10-16, Jacob: "key rack wide"), so a
    /// pack keyed on one carrier can follow a mix to the other.  Rotated by the `rekey` action.
    pub key_fp: Short,
    /// The system RF switch (`/system/rf_on`): off, no radio transmits, whatever its own
    /// `rf_on`; each carrier keeps its own switch, so turning this back on restores exactly
    /// what was on.  Takes effect at once (not staged), like a transmitter's front-panel hold.
    pub rf_on: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockSource {
    Internal,
    Slot(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockRef {
    Auto,
    ClkRec,
    Fclk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockState {
    Locked,
    Acquiring,
    Unlocked,
    Holdover,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Clock {
    pub source: ClockSource,
    pub reference: ClockRef,
    pub state: ClockState,
    pub trim_ppm: f32,
    pub slot_hz: [Option<u32>; MAX_SLOTS],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotState {
    Ok,
    Empty,
    Incompatible,
    Resetting,
    Error,
}

/// What a module's ID EEPROM yields (D18/D39; the byte layout is not fixed yet).
#[derive(Clone, Debug, PartialEq)]
pub struct Module {
    pub type_id: u16,
    pub kind: Short,
    pub name: String<24>,
    pub vendor: Short,
    pub hw_rev: String<4>,
    pub fw_version: Option<Short>,
    pub contract: u8,
    pub min_contract: u8,
    pub serial: Short,
    pub channels_in: u8,
    pub channels_out: u8,
    pub lanes_in: u8,
    pub lanes_out: u8,
    pub clock_master: bool,
    pub has_clk_rec: bool,
    /// Analog gain range in dB x10, `None` when the module has none.
    pub gain_range: Option<(Db10, Db10)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    pub state: SlotState,
    pub module: Option<Module>,
    /// `None`: no lock concept (analog).
    pub lock: Option<bool>,
}

/// Per input id, kept for the whole id space so names and trims survive
/// a module swap.
#[derive(Clone, Debug, PartialEq)]
pub struct InputCfg {
    pub name: Name,
    pub trim: Db10,
    pub gain: Db10,
    /// Only meaningful on even ids: pairs i with i+1.
    pub stereo: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioKind {
    Si4463,
    Efr32fg23,
}

impl RadioKind {
    /// The radio profile this radio runs: its block decides which layouts fit.
    pub const fn radio_profile(self) -> &'static osrf_link_mode::radio::RadioProfile {
        match self {
            RadioKind::Si4463 => &osrf_link_mode::radio::SI4463_DUAL_1M,
            RadioKind::Efr32fg23 => &osrf_link_mode::radio::FG23_4GFSK_2M,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Radio {
    pub kind: RadioKind,
    pub fw_version: Option<Short>,
    pub band_khz: (u32, u32),
    /// Stereo mixes this radio carries in `standard` (mono counts half): reported, not a check
    /// since the layout table (`docs/link/layouts_any.md`): a layout is checked against the
    /// radio's block ([`RadioKind::radio_profile`]) in the carrier's link mode.
    pub max_stereo: u8,
    pub experimental: bool,
    /// The channel-plan profile its carrier uses (`channel_plans/<set>/<region>/<profile>.toml`),
    /// "" when there is none.
    pub plan_profile: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Carrier {
    pub radio: Option<Radio>,
    pub rf_on: bool,
    /// The carrier frequency.  With a channel picked it is that channel's; otherwise the
    /// operator entered it by hand (or it is the configured default).
    pub freq_khz: u32,
    pub tx_power_mw: u16,
    /// Index into [`LINK_MODES`] (the rack's menu).
    pub link_mode: u8,
    /// Overflow kept by the operator for later reactivation; definitions stay in State::mixes.
    pub inactive: osrf_mix_layout::Entries,
    pub layout: Vec<Width, MAX_MIXES_PER_CARRIER>,
    pub mixes: Vec<Option<u8>, MAX_MIXES_PER_CARRIER>,
    pub fault: bool,
    /// Index into `osrf_chanplan_tables::REGIONS`.
    pub region: u8,
    /// The operator's pick in the carrier's channel-plan table: a group index, and a channel
    /// index in it.  Both `None` = no pick (a hand-entered frequency).  A group without a
    /// channel exists only inside a patch; [`apply::check`] refuses to commit it.
    pub group: Option<u8>,
    pub channel: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarrierState {
    Off,
    OnAir,
    NoRadio,
    Fault,
}

impl Carrier {
    pub fn state(&self) -> CarrierState {
        match (&self.radio, self.fault, self.rf_on) {
            (None, _, _) => CarrierState::NoRadio,
            (_, true, _) => CarrierState::Fault,
            (_, _, false) => CarrierState::Off,
            _ => CarrierState::OnAir,
        }
    }
    pub fn mode(&self) -> &'static osrf_link_mode::LinkMode {
        LINK_MODES
            .get(self.link_mode as usize)
            .copied()
            .unwrap_or(osrf_link_mode::DEFAULT)
    }
    pub fn band(&self) -> (u32, u32) {
        self.radio
            .as_ref()
            .map(|r| r.band_khz)
            .unwrap_or(DEFAULT_BAND_KHZ)
    }
    /// Stereo slots the layout takes, x2 (a mono mix takes 1).
    pub fn half_slots(layout: &[Width]) -> u32 {
        layout
            .iter()
            .map(|w| match w {
                Width::Stereo => 2,
                Width::Mono => 1,
            })
            .sum()
    }
    /// The radio profile the carrier's radio runs (`osrf_link_mode::radio`): the Si4463's
    /// ~1 Mb/s carrier, or the EFR32FG23's PROVISIONAL ~2 Mb/s one; the launch radio's when no
    /// radio is fitted.  Which layouts a carrier may take is decided against its block
    /// ([`osrf_link_mode::layouts::valid`]).
    pub fn radio_profile(&self) -> &'static osrf_link_mode::radio::RadioProfile {
        self.radio.as_ref().map_or(RadioKind::Si4463, |r| r.kind).radio_profile()
    }
    pub fn wmas_ok(&self) -> bool {
        osrf_link_mode::LinkMode::meets_wmas_floor(&self.layout, false)
    }
    pub fn region_name(&self) -> &'static str {
        osrf_chanplan_tables::REGIONS
            .get(self.region as usize)
            .copied()
            .unwrap_or("")
    }
    /// The channel-plan profile of the radio in this slot, if it has one.
    pub fn plan_profile(&self) -> Option<&'static str> {
        self.radio
            .as_ref()
            .map(|r| r.plan_profile)
            .filter(|p| !p.is_empty())
    }
    /// Index into `osrf_chanplan_tables::TABLES` of this carrier's table: its region and its
    /// radio's profile.
    pub fn table_index(&self) -> Option<u8> {
        osrf_chanplan_tables::select::table_index(self.region_name(), self.plan_profile()?)
    }
    pub fn table(&self) -> Option<&'static osrf_chanplan_tables::ProfileTable> {
        self.table_index()
            .map(|i| &osrf_chanplan_tables::TABLES[i as usize])
    }
    /// Whether this carrier centred on `khz` stays above the 470 MHz floor: with a table, the
    /// table's rule (the profile's widest known edge, -40 dB skirt included, 100 kHz above
    /// 470.000); without one, the `dual` carrier's 1.3 MHz occupied edge.
    pub fn above_floor(&self, khz: u32) -> bool {
        match self.table() {
            Some(t) => t.above_floor(khz),
            None => osrf_chanplan_tables::select::above_floor(khz, osrf_link_mode::CARRIER_KHZ),
        }
    }
    /// The operator's pick, when there is a complete one.
    pub fn selection(&self) -> Option<osrf_chanplan_tables::Selection> {
        osrf_chanplan_tables::Selection::new(self.table_index()?, self.group?, self.channel?)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Send {
    pub gain: Db10,
    pub pan: i8,
    pub mute: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mix {
    pub name: Name,
    pub color: u8,
    /// A stereo mix's input picking: linked, a pick for one side takes its pair partner for the
    /// other; unlinked, each side is picked on its own (`/mixes/{m}/linked`; how a client picks,
    /// not what the rack plays).
    pub linked: bool,
    pub master_gain: Db10,
    pub master_mute: bool,
    pub sends: [Send; MAX_INPUTS],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pack {
    pub id: u32,
    pub name: Name,
    pub mix: Option<u8>,
    pub listen: Listen,
    pub online: bool,
    pub rssi: [Option<i16>; 2],
    pub quality: Option<u8>,
    pub battery: Option<u8>,
    pub fw_version: Option<Short>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SceneInfo {
    pub id: u8,
    pub name: Name,
}

/// What this rack offers (`/features`, API.md §1.11): clients show or hide from this, never
/// from the product name.  Set by the platform; the radio count is the radios detected
/// ([`State::radios`]), so a second radio turns its carrier on in every client when it appears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features {
    /// IR pairing (`pair`).
    pub pairing: bool,
    /// Pack status (`/packs`): the mic receiver and WMAS products; not the IEM rack.
    pub packs: bool,
    /// The RF scan (`GET /api/v1/scan`).
    pub scan: bool,
    /// Presets (`preset_*` actions, `/presets`).
    pub presets: bool,
    /// The headphone cue (`/system/cue`).
    pub cue: bool,
    /// RF power (`/carriers/{c}/tx_power_mw`) applied.
    pub tx_power: bool,
    /// A radio's carrier on and off (`/air/carriers/{c}/rf_on`) applied.
    pub rf_switch: bool,
    /// Mix meters in the meter stream (otherwise inputs only).
    pub mix_meters: bool,
}

impl Features {
    /// Everything the model has (the host mock's full model).
    pub const ALL: Features = Features {
        pairing: true,
        packs: true,
        scan: true,
        presets: true,
        cue: true,
        tx_power: true,
        rf_switch: true,
        mix_meters: true,
    };
}

/// The staged air settings (API.md §1.12, `docs/ui/RADIO_CODEC_UI.md` §4.1): the carriers'
/// mode, mixes on radios, widths, Deactivated lists, frequencies and on/off, edited here and
/// put on air together by `apply`.  Held by the API server for every client (one shared
/// draft); never stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Air {
    /// The show lock: staged edits and `apply` / `undo` are refused while it is on.  On at
    /// every boot.
    pub lock: bool,
    /// Whether [`Air::carriers`] holds edits; without, the staged settings are the applied ones
    /// (and [`State::staged`] reads the applied carriers).
    pub dirty: bool,
    pub carriers: [Carrier; MAX_CARRIERS],
    /// The applied carriers before the last `apply` (`undo` stages them).
    pub undo: Option<[Carrier; MAX_CARRIERS]>,
    /// A recalled preset (`preset_recall`): its id and the live part of its mixes, which `apply`
    /// puts on air after the air settings (`crate::preset`).
    pub preset: Option<(u8, [crate::preset::PresetMix; MAX_MIXES])>,
}

/// The whole document of API.md §1.
#[derive(Clone, Debug, PartialEq)]
pub struct State {
    /// Config revision (C6).
    pub rev: u32,
    /// Topology revision: modules and radios.
    pub topo: u16,
    pub system: System,
    pub clock: Clock,
    pub slots: [Slot; MAX_SLOTS],
    pub inputs: [InputCfg; MAX_INPUTS],
    pub carriers: [Carrier; MAX_CARRIERS],
    pub mixes: [Mix; MAX_MIXES],
    pub packs: Vec<Pack, MAX_PACKS>,
    pub scenes: Vec<SceneInfo, MAX_SCENES>,
    pub features: Features,
    pub air: Air,
    /// The presets the rack keeps, in id order (`/presets`, `crate::preset`).
    pub presets: Vec<crate::preset::PresetInfo, { crate::preset::MAX_PRESETS }>,
    /// End-to-end latencies measured on this rack's hardware, by link mode
    /// (`GET /api/v1/link_modes`); empty when none were measured (the host model).
    pub measured: &'static [MeasuredLatency],
}

/// One bench measurement of a link mode's end-to-end latency (analog in on the rack to analog
/// out on a pack), as the rack's profile records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeasuredLatency {
    /// [`osrf_link_mode::LinkMode::name`].
    pub mode: &'static str,
    pub us: u32,
    /// When and on what: date, setup and the firmware detail the figure depends on.
    pub note: &'static str,
}

pub const SLOT_LABELS: [&str; 4] = ["A", "B", "C", "D"];

impl State {
    /// Carrier `c`'s state with the system RF switch: a carrier that would be on air is off
    /// while the system switch is off (`/carriers/{c}/state`).
    pub fn carrier_state(&self, c: usize) -> CarrierState {
        match self.carriers[c].state() {
            CarrierState::OnAir if !self.system.rf_on => CarrierState::Off,
            s => s,
        }
    }
    /// Factory defaults with nothing detected: no modules, no radios.
    pub fn new() -> Self {
        let send = Send {
            gain: DB_OFF,
            pan: 0,
            mute: false,
        };
        let slot = Slot {
            state: SlotState::Empty,
            module: None,
            lock: None,
        };
        let mut st = State {
            rev: 0,
            topo: 0,
            system: System {
                name: name("OpenStageRF Rack"),
                model: short("IEM 4"),
                serial: short("000000"),
                fw_version: short("0.0.0"),
                fw_build: String::new(),
                update: UpdateState::Idle,
                staged_version: None,
                dhcp: true,
                ip: [192, 168, 1, 50],
                netmask: [255, 255, 255, 0],
                gateway: [192, 168, 1, 1],
                dns: [0; 4],
                net_enabled: true,
                hostname: short(settings::DEFAULT_HOSTNAME),
                ip_now: [0; 4],
                mac: [0; 6],
                link: LinkSpeed::Down,
                osc_enabled: true,
                osc_port: 10030,
                // OSC is read-only until enabled (C10, Jacob 2026-10-13).
                osc_write: false,
                auth: false,
                panel: settings::Panel::DEFAULT,
                uptime_s: 0,
                cpu_pct: 0,
                temp_c: 0.0,
                key_fp: short("--------"),
                rf_on: true,
            },
            clock: Clock {
                source: ClockSource::Internal,
                reference: ClockRef::Auto,
                state: ClockState::Locked,
                trim_ppm: 0.0,
                slot_hz: [None; MAX_SLOTS],
            },
            slots: core::array::from_fn(|_| slot.clone()),
            inputs: core::array::from_fn(|i| {
                let mut n = Name::new();
                let _ = core::fmt::Write::write_fmt(
                    &mut n,
                    format_args!(
                        "{}{}",
                        SLOT_LABELS[i / INPUTS_PER_SLOT],
                        i % INPUTS_PER_SLOT + 1
                    ),
                );
                InputCfg {
                    name: n,
                    trim: 0,
                    gain: 0,
                    stereo: false,
                }
            }),
            carriers: core::array::from_fn(|c| Carrier {
                radio: None,
                rf_on: true,
                freq_khz: 518_000 + 2_000 * c as u32,
                tx_power_mw: 50,
                link_mode: 0,
                inactive: osrf_mix_layout::Entries::new(),
                layout: Vec::from_slice(&[Width::Stereo, Width::Stereo]).unwrap(),
                mixes: Vec::from_slice(&[Some(2 * c as u8), Some(2 * c as u8 + 1)]).unwrap(),
                fault: false,
                region: 0,
                group: None,
                channel: None,
            }),
            mixes: core::array::from_fn(|m| {
                let mut n = Name::new();
                let _ = core::fmt::Write::write_fmt(&mut n, format_args!("Mix {}", m + 1));
                Mix {
                    name: n,
                    color: (m % 8) as u8,
                    linked: true,
                    master_gain: 0,
                    master_mute: false,
                    sends: [send; MAX_INPUTS],
                }
            }),
            packs: Vec::new(),
            scenes: Vec::new(),
            features: Features::ALL,
            air: Air {
                lock: true,
                dirty: false,
                carriers: core::array::from_fn(|_| Carrier {
                    radio: None,
                    rf_on: false,
                    freq_khz: 0,
                    tx_power_mw: 0,
                    link_mode: 0,
                    inactive: osrf_mix_layout::Entries::new(),
                    layout: Vec::new(),
                    mixes: Vec::new(),
                    fault: false,
                    region: 0,
                    group: None,
                    channel: None,
                }),
                undo: None,
                preset: None,
            },
            presets: Vec::new(),
            measured: &[],
        };
        st.air.carriers = st.carriers.clone();
        st
    }

    /// Carrier `c`'s staged air settings: the edits, or the applied carrier without any.
    pub fn staged(&self, c: usize) -> &Carrier {
        if self.air.dirty {
            &self.air.carriers[c]
        } else {
            &self.carriers[c]
        }
    }

    /// Radios detected: carriers with a radio card.
    pub fn radios(&self) -> usize {
        self.carriers.iter().filter(|c| c.radio.is_some()).count()
    }

    /// Whether input id `i` is a channel of a present module.
    pub fn input_present(&self, i: usize) -> bool {
        if i >= MAX_INPUTS {
            return false;
        }
        let (s, ch) = (i / INPUTS_PER_SLOT, i % INPUTS_PER_SLOT);
        matches!(&self.slots[s].module, Some(m) if (ch as u8) < m.channels_in)
    }
    pub fn present_inputs(&self) -> impl Iterator<Item = usize> + '_ {
        (0..MAX_INPUTS).filter(move |&i| self.input_present(i))
    }
    pub fn input_module(&self, i: usize) -> Option<&Module> {
        if !self.input_present(i) {
            return None;
        }
        self.slots[i / INPUTS_PER_SLOT].module.as_ref()
    }
    /// An input is silent when its slot reports no lock.
    pub fn input_active(&self, i: usize) -> bool {
        self.input_present(i) && self.slots[i / INPUTS_PER_SLOT].lock != Some(false)
    }
    /// (carrier, position, width) of a mix on air.
    pub fn mix_placement(&self, m: usize) -> Option<(usize, usize, Width)> {
        for (c, car) in self.carriers.iter().enumerate() {
            for (p, slot) in car.mixes.iter().enumerate() {
                if *slot == Some(m as u8) {
                    return Some((c, p, car.layout[p]));
                }
            }
        }
        None
    }
    /// The names carrier `c`'s labels block carries, one per position of its layout (labels
    /// format 2): the name of the mix placed there, or `""` where the position holds no mix (no
    /// name: a pack shows `Mix N`, N the position + 1).  Mix names follow the mix-name rule
    /// (`osrf_link_mode::label`, [`MIX_NAME_LEN`]), so every name here reaches the air whole.
    /// With two carriers and up to [`MAX_MIXES_PER_CARRIER`] positions each, the
    /// [`MAX_MIXES`] mix definitions are placed at most once each ([`apply::check`]): a name
    /// belongs to its mix wherever the mix is placed, and a position past the eight placed
    /// mixes goes out with no name.
    pub fn air_labels(&self, c: usize) -> Vec<&str, MAX_MIXES_PER_CARRIER> {
        let mut out = Vec::new();
        let Some(car) = self.carriers.get(c) else { return out };
        for p in 0..car.layout.len() {
            let name = match car.mixes.get(p).copied().flatten() {
                Some(m) => self.mixes.get(m as usize).map_or("", |x| x.name.as_str()),
                None => "",
            };
            let _ = out.push(name);
        }
        out
    }
    /// The mix ids carrier `c`'s labels block carries, one per position of its layout (labels
    /// format 4, `osrf_audio::control::MIX_ID_BITS` each): [`air_mix_id`] of the mix placed
    /// there, or 0 where the position holds no mix.  A pack keeps the id of the mix its user
    /// picked and follows it to whatever position carries it, so moving mixes between positions
    /// or changing the layout keeps every pack on its mix.  A mix moved to the other carrier is
    /// on none of this carrier's positions: its packs play on where they are and show "mix moved
    /// or removed" (they never retune on their own).
    pub fn air_ids(&self, c: usize) -> Vec<u8, MAX_MIXES_PER_CARRIER> {
        let mut out = Vec::new();
        let Some(car) = self.carriers.get(c) else { return out };
        for p in 0..car.layout.len() {
            let id = match car.mixes.get(p).copied().flatten() {
                Some(m) if (m as usize) < MAX_MIXES => air_mix_id(m as usize),
                _ => 0,
            };
            let _ = out.push(id);
        }
        out
    }
    pub fn pack_index(&self, id: u32) -> Option<usize> {
        self.packs.iter().position(|p| p.id == id)
    }
}

/// Mix `m`'s id on air (labels format 4): its definition's id (`/mixes/{m}/id`) + 1, 0 being
/// "no mix".  The definition id is the mix's identity in this model: it does not change when the
/// mix moves to another position or carrier, renames, or changes width, and it is the key the
/// configuration, the scenes and `/carriers/{c}/mixes` already use for the mix, so it is kept
/// wherever the configuration is.  Unique within the rack (the [`MAX_MIXES`] definitions),
/// which is all a pack needs: an id means something only with the rack's key fingerprint and
/// salt.
pub const fn air_mix_id(m: usize) -> u8 {
    m as u8 + 1
}
/// Every mix's air id fits the labels block's 6 bits (`osrf_audio::control::MAX_MIX_ID` = 63).
const _: () = assert!(MAX_MIXES < 64);

impl Default for State {
    fn default() -> Self {
        State::new()
    }
}

/// A stereo analog input module as the launch hardware has it (TLV320ADC5120, 0..+42 dB).
pub fn analog_module(serial: &str) -> Module {
    Module {
        type_id: 1,
        kind: short("analog_in_2"),
        name: String::try_from("Analog In 2").unwrap(),
        vendor: short("OpenStageRF"),
        hw_rev: String::try_from("B").unwrap(),
        fw_version: None,
        contract: 1,
        min_contract: 1,
        serial: short(serial),
        channels_in: 2,
        channels_out: 0,
        lanes_in: 1,
        lanes_out: 0,
        clock_master: false,
        has_clk_rec: false,
        gain_range: Some((0, 420)),
    }
}

/// The launch radio (Si4463 on the M.2 carrier, D2/D22).
pub fn si4463_radio() -> Radio {
    Radio {
        kind: RadioKind::Si4463,
        fw_version: None,
        band_khz: (425_000, 525_000),
        max_stereo: 2,
        experimental: false,
        // The dual carrier received raw (`dual_gapless`, the bench default since 2026-10-01).
        plan_profile: "si4463_dual_gapless",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keep the sixteen-mix state and patch copy bounded (API.md §5).
    #[test]
    fn state_stays_small() {
        let n = core::mem::size_of::<State>();
        assert!(n < 12 * 1024, "State is {n} bytes");
        let s = core::mem::size_of::<actions::SceneData>();
        // Names carry a usize length: 4 bytes on the M7, 8 on a 64-bit host.
        assert!(s < 8 * 1024, "SceneData is {s} bytes");
    }
}
