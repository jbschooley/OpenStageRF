// SPDX-License-Identifier: AGPL-3.0-or-later
//! System screens: the rack's name, its network (DHCP, a static address or off, with the rack's
//! trial: a change that moves the rack's address is put back unless kept) and its firmware.
//! Everything shown is what the rack reports (`crate::system::Status`); a change is a request
//! and an editor closes only when the rack reports the new value back.  A firmware update staged
//! on the rack and waiting for its confirmation opens its own prompt ([`System::update_prompt`]):
//! two steps, Cancel focused at each, as the settings reset's.
use super::{
    components::{self as c, ListState, Row},
    font, theme as t,
};
use crate::system::{self as sys, Mode, Net, Request, Status};
use core::fmt::Write;
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};
use heapless::{String, Vec};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Address,
    Gateway,
    Dns,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    List,
    Name,
    Network,
    Address(Field),
    Trial,
    /// Reset the rack's system settings: step 1 asks, step 2 asks again (Cancel focused each
    /// time, so neither a stray press nor a double press sends it).
    Reset(u8),
    /// A staged firmware update ([`Status::update`]): step 1 asks, step 2 asks again, Cancel
    /// focused each time; Cancel drops the update, Back leaves it waiting.
    Update(u8),
    /// The update was confirmed: the rack stops its audio and installs it.
    Installing,
}
/// What a sent request waits for in the rack's report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wait {
    Name(sys::Text),
    Net(Net),
    Confirm,
    Revert,
    Reset,
    /// The update with this id confirmed: waiting for the rack to show it installing.
    Update(u32),
    /// The update with this id cancelled: waiting for the rack to drop it.
    UpdateCancel(u32),
}
pub enum Out {
    None,
    Close,
    Send(Request),
}
/// The rack-name keyboard: 16 positions over the mix-name alphabet (`osrf_mix_label`).
/// Focus 0..16 positions, 16..80 keys, 80 Cancel, 81 Save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NameDraft {
    pub text: [u8; sys::TEXT_LEN],
    pub position: usize,
    pub focus: usize,
}
const SLOTS: usize = sys::TEXT_LEN;
const KEYS: &[u8] = osrf_mix_label::ALPHABET;
const KEY0: usize = SLOTS;
const CANCEL: usize = KEY0 + 64;
const SAVE: usize = CANCEL + 1;
const _: () = assert!(KEYS.len() == 64);
impl NameDraft {
    pub fn new(name: &str) -> Self {
        let mut text = [b' '; SLOTS];
        for (d, s) in text.iter_mut().zip(name.bytes()) {
            *d = s;
        }
        Self { text, position: 0, focus: 0 }
    }
    pub fn value(&self) -> &str {
        core::str::from_utf8(&self.text).unwrap_or("").trim()
    }
    fn key_of(c: u8) -> usize {
        KEY0 + KEYS.iter().position(|k| *k == c).unwrap_or(0)
    }
    /// `Some(true)` save, `Some(false)` cancel.
    fn input(&mut self, key: u8) -> Option<bool> {
        let f = self.focus;
        match key {
            7 => return Some(true),
            8 => return Some(false),
            9 => {
                self.text[self.position] = b' ';
                self.position = self.position.saturating_sub(1);
                if self.focus < SLOTS {
                    self.focus = self.position;
                }
            }
            1 if f < SLOTS => self.focus = CANCEL + (self.position >= SLOTS / 2) as usize,
            1 if f < KEY0 + 8 => self.focus = ((f - KEY0) * 2).min(SLOTS - 1),
            1 if f < CANCEL => self.focus = f - 8,
            1 => self.focus = KEY0 + 56 + (f - CANCEL) * 4,
            2 if f < SLOTS => self.focus = KEY0 + f / 2,
            2 if f < KEY0 + 56 => self.focus = f + 8,
            2 if f < CANCEL => self.focus = CANCEL + (f - KEY0 - 56 >= 4) as usize,
            2 => self.focus = self.position,
            3 if f < SLOTS => self.focus = f.saturating_sub(1),
            4 if f < SLOTS => self.focus = (f + 1).min(SLOTS - 1),
            3 if f < CANCEL && (f - KEY0) % 8 != 0 => self.focus = f - 1,
            4 if f < CANCEL && (f - KEY0) % 8 != 7 => self.focus = f + 1,
            3 | 4 if f >= CANCEL => self.focus = if f == CANCEL { SAVE } else { CANCEL },
            5 | 6 if f < SLOTS => {
                self.position = f;
                self.focus = Self::key_of(self.text[f]);
            }
            5 | 6 if f < CANCEL => {
                self.text[self.position] = KEYS[f - KEY0];
                self.position = (self.position + 1).min(SLOTS - 1);
            }
            5 if f == CANCEL => return Some(false),
            5 => return Some(true),
            _ => {}
        }
        if self.focus < SLOTS {
            self.position = self.focus;
        }
        None
    }
}
/// An address as 12 digits (`192.168.000.010`), one changed at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpDraft {
    pub digits: [u8; 12],
    pub position: usize,
}
impl IpDraft {
    pub fn new(ip: [u8; 4]) -> Self {
        let mut digits = [0; 12];
        for (i, o) in ip.iter().enumerate() {
            digits[i * 3] = o / 100;
            digits[i * 3 + 1] = o / 10 % 10;
            digits[i * 3 + 2] = o % 10;
        }
        Self { digits, position: 0 }
    }
    pub fn value(&self) -> Option<[u8; 4]> {
        let mut out = [0; 4];
        for (i, o) in out.iter_mut().enumerate() {
            let v = self.digits[i * 3] as u16 * 100 + self.digits[i * 3 + 1] as u16 * 10 + self.digits[i * 3 + 2] as u16;
            *o = u8::try_from(v).ok()?;
        }
        Some(out)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct System {
    pub page: Page,
    pub field: usize,
    list_field: usize,
    pub name: NameDraft,
    pub net: Net,
    pub ip: IpDraft,
    pub sent: Option<Wait>,
    pub message: &'static str,
    /// The staged update the prompt is about.
    update_id: u32,
    /// The panel's own show lock is engaged (`rack::Ui::locked`, the `show-lock` feature): the
    /// update prompt's Install is refused; set by the caller before each input.
    pub show_locked: bool,
}

/// The System list's rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Update,
    Trial,
    Name,
    Network,
    Address,
    Link,
    Host,
    Firmware,
    Build,
    /// The panel's own firmware (`system::own_ident`).
    Panel,
    Lock,
    Reset,
    Back,
}
fn items(st: &Status) -> Vec<Item, 13> {
    let mut v = Vec::new();
    if st.update.is_some() {
        let _ = v.push(Item::Update);
    }
    if st.trial.is_some() {
        let _ = v.push(Item::Trial);
    }
    for i in [Item::Name, Item::Network, Item::Address, Item::Link, Item::Host, Item::Firmware] {
        let _ = v.push(i);
    }
    if !st.build.is_empty() {
        let _ = v.push(Item::Build);
    }
    if sys::own_ident().is_some() {
        let _ = v.push(Item::Panel);
    }
    let _ = v.push(Item::Lock);
    let _ = v.push(Item::Reset);
    let _ = v.push(Item::Back);
    v
}
const NET_ROWS: usize = 7;
const LOCKED: &str = "Locked on the web page";

impl System {
    pub fn new(st: &Status) -> Self {
        Self {
            page: Page::List,
            field: 0,
            list_field: 0,
            name: NameDraft::new(&st.name),
            net: Net::DHCP,
            ip: IpDraft::new([0; 4]),
            sent: None,
            message: "",
            update_id: 0,
            show_locked: false,
        }
    }
    /// The System screens opened on the staged update's prompt (or its installing page).
    pub fn update_prompt(st: &Status) -> Self {
        let mut s = Self::new(st);
        s.show_update(st);
        s
    }
    /// To the staged update's prompt now (not while a request waits for the rack).
    pub fn show_update(&mut self, st: &Status) {
        let Some(u) = st.update else { return };
        if self.sent.is_some() {
            return;
        }
        self.update_id = u.id;
        self.page = if u.installing { Page::Installing } else { Page::Update(1) };
        self.field = 0;
        self.message = "";
    }
    pub fn waiting(&self) -> bool {
        self.sent.is_some()
    }
    fn to_list(&mut self, message: &'static str) {
        self.page = Page::List;
        self.field = self.list_field;
        self.message = message;
    }
    /// The draft a Network page starts from: the stored setting, or what is in use.
    fn draft(st: &Status) -> Net {
        match st.stored {
            Some(n) if n.mode == Mode::Static => n,
            Some(n) => Net { mode: n.mode, ..Self::fill(st) },
            None => Self::fill(st),
        }
    }
    /// A static address to start from: what is in use (a DHCP lease's too).
    fn fill(st: &Status) -> Net {
        let u = st.in_use;
        if u.ip != [0; 4] && (1..=30).contains(&u.prefix) {
            Net { mode: u.mode, ..u }
        } else {
            Net { mode: Mode::Dhcp, ip: [192, 168, 1, 10], prefix: 24, gateway: [0; 4], dns: [0; 4] }
        }
    }
    pub fn input(&mut self, key: u8, st: &Status) -> Out {
        if self.sent.is_some() {
            return Out::None;
        }
        if key & 0x80 != 0 {
            return Out::None;
        }
        match self.page {
            Page::List => {
                let rows = items(st);
                self.field = self.field.min(rows.len() - 1);
                match key {
                    1 => self.field = (self.field + rows.len() - 1) % rows.len(),
                    2 => self.field = (self.field + 1) % rows.len(),
                    7 | 8 => return Out::Close,
                    5 => {
                        self.message = "";
                        self.list_field = self.field;
                        match rows[self.field] {
                            Item::Back => return Out::Close,
                            Item::Update => self.show_update(st),
                            Item::Trial => {
                                self.page = Page::Trial;
                                self.field = 1;
                            }
                            Item::Name if st.lock => self.message = LOCKED,
                            Item::Name => {
                                self.name = NameDraft::new(&st.name);
                                self.page = Page::Name;
                            }
                            Item::Network if st.lock => self.message = LOCKED,
                            Item::Network if st.trial.is_some() => self.message = "A network change is on trial",
                            Item::Network => {
                                self.net = Self::draft(st);
                                self.page = Page::Network;
                                self.field = 0;
                            }
                            // physical access is trusted: not refused by the web page's lock
                            // (the way out when the password is lost or the stored settings
                            // cannot be read)
                            Item::Reset => {
                                self.page = Page::Reset(1);
                                self.field = 0;
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            Page::Name => match self.name.input(if key == 6 { 5 } else { key }) {
                Some(false) => self.to_list(""),
                Some(true) => {
                    let v = self.name.value();
                    if v == st.name.as_str() {
                        self.to_list("");
                    } else if !sys::name_valid(v) {
                        self.message = "Name cannot be empty";
                    } else {
                        let n = sys::text(v);
                        self.sent = Some(Wait::Name(n.clone()));
                        self.message = "";
                        return Out::Send(Request::Name(n));
                    }
                }
                None => self.message = "",
            },
            Page::Network => {
                let fixed = self.net.mode != Mode::Static;
                match key {
                    1 => {
                        self.field = (self.field + NET_ROWS - 1) % NET_ROWS;
                        if fixed && (1..=4).contains(&self.field) {
                            self.field = 0;
                        }
                    }
                    2 => {
                        self.field = (self.field + 1) % NET_ROWS;
                        if fixed && (1..=4).contains(&self.field) {
                            self.field = 5;
                        }
                    }
                    7 | 8 => self.to_list(""),
                    3 | 4 | 5 if self.field == 0 => {
                        let order = [Mode::Dhcp, Mode::Static, Mode::Off];
                        let i = order.iter().position(|m| *m == self.net.mode).unwrap_or(0);
                        let i = if key == 3 { (i + 2) % 3 } else { (i + 1) % 3 };
                        if order[i] == Mode::Static && self.net.ip == [0; 4] {
                            self.net = Self::fill(st);
                        }
                        self.net.mode = order[i];
                        self.message = "";
                    }
                    3 | 4 if self.field == 2 => {
                        self.net.prefix = if key == 3 { self.net.prefix.saturating_sub(1).max(1) } else { (self.net.prefix + 1).min(30) };
                    }
                    5 if matches!(self.field, 1 | 3 | 4) => {
                        let (f, ip) = match self.field {
                            1 => (Field::Address, self.net.ip),
                            3 => (Field::Gateway, self.net.gateway),
                            _ => (Field::Dns, self.net.dns),
                        };
                        self.ip = IpDraft::new(ip);
                        self.page = Page::Address(f);
                        self.message = "";
                    }
                    5 if self.field == 5 => {
                        let want = self.want();
                        if let Some(p) = want.problem() {
                            self.message = p;
                        } else if st.stored == Some(want) {
                            self.to_list("No change");
                        } else {
                            self.sent = Some(Wait::Net(want));
                            self.message = "";
                            return Out::Send(Request::Net(want));
                        }
                    }
                    5 if self.field == 6 => self.to_list(""),
                    _ => {}
                }
            }
            Page::Address(f) => match key {
                3 => self.ip.position = self.ip.position.saturating_sub(1),
                4 => self.ip.position = (self.ip.position + 1).min(11),
                1 | 2 => {
                    let d = &mut self.ip.digits[self.ip.position];
                    *d = if key == 1 { (*d + 1) % 10 } else { (*d + 9) % 10 };
                    self.message = "";
                }
                8 => {
                    self.page = Page::Network;
                    self.message = "";
                }
                5 | 7 => match self.ip.value() {
                    None => self.message = "Each part is 0 to 255",
                    Some(v) => {
                        match f {
                            Field::Address => self.net.ip = v,
                            Field::Gateway => self.net.gateway = v,
                            Field::Dns => self.net.dns = v,
                        }
                        self.page = Page::Network;
                        self.message = "";
                    }
                },
                _ => {}
            },
            Page::Trial => match key {
                3 | 4 => self.field ^= 1,
                7 | 8 => self.to_list(""),
                5 if st.trial.is_none() => self.to_list("No change on trial"),
                5 => {
                    let (w, r) = if self.field == 1 { (Wait::Confirm, Request::Confirm) } else { (Wait::Revert, Request::Revert) };
                    self.sent = Some(w);
                    self.message = "";
                    return Out::Send(r);
                }
                _ => {}
            },
            Page::Reset(step) => match key {
                3 | 4 => self.field ^= 1,
                7 | 8 => self.to_list(""),
                5 if self.field == 0 => self.to_list(""),
                5 if step == 1 => {
                    self.page = Page::Reset(2);
                    self.field = 0;
                }
                5 => {
                    self.sent = Some(Wait::Reset);
                    self.message = "";
                    return Out::Send(Request::Reset);
                }
                _ => {}
            },
            Page::Update(step) => {
                let id = self.update_id;
                if st.update.is_none_or(|u| u.id != id || u.installing) {
                    self.to_list("Update gone");
                    return Out::None;
                }
                match key {
                    3 | 4 => self.field ^= 1,
                    // Back: the prompt closes, the update keeps waiting (the list's first row)
                    7 | 8 => self.to_list(""),
                    5 if self.field == 0 => {
                        self.sent = Some(Wait::UpdateCancel(id));
                        self.message = "";
                        return Out::Send(Request::UpdateCancel(id));
                    }
                    // only the panel's own show lock refuses Install (Cancel still works); the
                    // web page's panel lock does not apply to a staged update (owner 2026-10-26)
                    5 if self.show_locked => self.message = "Show lock is on",
                    5 if step == 1 => {
                        self.page = Page::Update(2);
                        self.field = 0;
                    }
                    5 => {
                        self.sent = Some(Wait::Update(id));
                        self.message = "";
                        return Out::Send(Request::UpdateConfirm(id));
                    }
                    _ => {}
                }
            }
            Page::Installing => {
                if matches!(key, 7 | 8) {
                    return Out::Close;
                }
            }
        }
        Out::None
    }
    /// The draft as it would be sent: DHCP and off carry no address.
    fn want(&self) -> Net {
        match self.net.mode {
            Mode::Static => self.net,
            Mode::Dhcp => Net::DHCP,
            Mode::Off => Net::OFF,
        }
    }
    /// A new report from the rack: a request waiting for it is done once it shows the change.
    pub fn observe(&mut self, st: &Status) {
        match &self.sent {
            Some(Wait::Name(n)) if st.name == *n => {
                self.sent = None;
                self.to_list("Saved");
            }
            Some(Wait::Net(n)) if st.trial.is_some_and(|t| t.want == *n) => {
                self.sent = None;
                self.list_field = 0;
                self.page = Page::Trial;
                self.field = 1;
                self.message = "";
            }
            Some(Wait::Net(n)) if st.trial.is_none() && st.stored == Some(*n) => {
                self.sent = None;
                self.to_list("Saved");
            }
            Some(Wait::Confirm) if st.trial.is_none() => {
                self.sent = None;
                self.to_list("Kept");
            }
            Some(Wait::Revert) if st.trial.is_none() => {
                self.sent = None;
                self.to_list("Put back");
            }
            // the rack reports the defaults: no password, DHCP stored, nothing on trial
            Some(Wait::Reset) if !st.auth && st.stored == Some(Net::DHCP) && st.trial.is_none() => {
                self.sent = None;
                self.to_list("Settings reset");
            }
            Some(Wait::Update(id)) if st.update.is_some_and(|u| u.id == *id && u.installing) => {
                self.sent = None;
                self.page = Page::Installing;
                self.field = 0;
                self.message = "";
            }
            Some(Wait::Update(id)) if st.update.is_none_or(|u| u.id != *id) => {
                self.sent = None;
                self.to_list("Update gone");
            }
            Some(Wait::UpdateCancel(id)) if st.update.is_none_or(|u| u.id != *id) => {
                self.sent = None;
                self.to_list("Update dropped");
            }
            None if self.page == Page::Trial && st.trial.is_none() => self.to_list("Trial ended"),
            None if matches!(self.page, Page::Update(_)) && st.update.is_none_or(|u| u.id != self.update_id || u.installing) => {
                if st.update.is_some() {
                    // another update replaced it (or it is installing): its prompt from the start
                    self.show_update(st);
                } else {
                    self.to_list("Update gone");
                }
            }
            _ => {}
        }
    }
    /// The rack's answer to the request: refused ones end the wait.
    pub fn result(&mut self, code: u8) {
        if code == sys::ACCEPTED || self.sent.is_none() {
            return;
        }
        self.sent = None;
        self.message = match code {
            sys::BUSY => "Rack busy; try again",
            sys::LOCKED => LOCKED,
            sys::CONFLICT => "A network change is on trial",
            sys::NO_TRIAL => "No change on trial",
            sys::UNAVAILABLE => "Not on this rack",
            sys::NO_UPDATE => "No update waiting",
            _ => "Rack refused the change",
        };
    }
    pub fn timed_out(&mut self) {
        if self.sent.take().is_some() {
            self.message = "Not verified";
        }
    }
}

fn ip(s: &mut String<24>, a: [u8; 4]) {
    let _ = write!(s, "{}.{}.{}.{}", a[0], a[1], a[2], a[3]);
}
fn ip_or_none(a: [u8; 4]) -> String<24> {
    let mut s = String::new();
    if a == [0; 4] {
        let _ = s.push_str("None");
    } else {
        ip(&mut s, a);
    }
    s
}
fn mask(prefix: u8) -> String<24> {
    let m = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix.min(32) as u32) };
    let mut s = String::new();
    ip(&mut s, m.to_be_bytes());
    s
}
fn mode(m: Mode) -> &'static str {
    match m {
        Mode::Dhcp => "DHCP",
        Mode::Static => "Static",
        Mode::Off => "Off",
    }
}
fn context(s: &System) -> &'static str {
    if s.sent.is_some() {
        "Saving..."
    } else {
        s.message
    }
}
/// The home screen's System entry: the trial's countdown when one waits, else a staged update.
pub fn entry(st: &Status) -> String<24> {
    let mut s = String::new();
    match st.trial {
        Some(t) if t.applied => {
            let _ = write!(s, "Keep net? {}s", t.revert_in_s);
        }
        _ if st.update.is_some_and(|u| !u.installing) => {
            let _ = s.push_str("Update waiting");
        }
        _ => {
            let _ = s.push_str("System");
        }
    }
    s
}

pub fn paint<D: DrawTarget<Color = Rgb565>>(d: &mut D, s: &System, st: &Status) -> Result<(), D::Error> {
    d.clear(t::BACKGROUND)?;
    match s.page {
        Page::List => {
            let rows = items(st);
            let (mut address, mut link, mut trial) = (String::<24>::new(), String::<24>::new(), String::<24>::new());
            if st.in_use.mode == Mode::Off {
                let _ = address.push_str("Off");
            } else if st.in_use.ip == [0; 4] {
                let _ = address.push_str("None yet");
            } else {
                ip(&mut address, st.in_use.ip);
            }
            if st.link_mbps == 0 {
                let _ = link.push_str("Down");
            } else {
                let _ = write!(link, "{} Mb/s {}", st.link_mbps, if st.full_duplex { "full" } else { "half" });
            }
            if let Some(tr) = st.trial {
                if tr.applied {
                    let _ = write!(trial, "Keep? {} s", tr.revert_in_s);
                } else {
                    let _ = trial.push_str("Starting");
                }
            }
            let network = mode(st.stored.unwrap_or(st.in_use).mode);
            let mut update = String::<24>::new();
            if let Some(u) = st.update {
                if u.installing {
                    let _ = update.push_str("Installing");
                } else {
                    let _ = write!(update, "{} s left", u.left_s);
                }
            }
            let panel = sys::own_ident().map(|i| i.version_text()).unwrap_or_default();
            let list: Vec<Row<'_>, 13> = rows
                .iter()
                .map(|i| match i {
                    Item::Update => Row { label: "Update waiting", value: &update, changed: true, enabled: true },
                    Item::Trial => Row { label: "Network trial", value: &trial, changed: true, enabled: true },
                    Item::Name => Row { label: "Rack name", value: &st.name, changed: false, enabled: !st.lock },
                    Item::Network => Row { label: "Network", value: network, changed: false, enabled: !st.lock },
                    Item::Address => Row { label: "IP", value: &address, changed: false, enabled: false },
                    Item::Link => Row { label: "Link", value: &link, changed: false, enabled: false },
                    Item::Host => Row { label: "Host name", value: &st.hostname, changed: false, enabled: false },
                    Item::Firmware => Row { label: "Firmware", value: &st.firmware, changed: false, enabled: false },
                    Item::Build => Row { label: "Build", value: &st.build, changed: false, enabled: false },
                    Item::Panel => Row { label: "Panel firmware", value: &panel, changed: false, enabled: false },
                    Item::Lock => Row { label: "Panel lock", value: if st.lock { "On (web)" } else { "Off" }, changed: false, enabled: false },
                    Item::Reset => Row::new("Reset settings", ""),
                    Item::Back => Row::new("Back", ""),
                })
                .collect();
            c::header(d, "System", context(s))?;
            c::list(d, &list, ListState::new(s.field.min(list.len() - 1), list.len(), t::LIST_ROWS), list_area(), t::ROW_HEIGHT)?;
            c::footer(d, "B: Back", "Select")
        }
        Page::Network => {
            let fixed = s.net.mode != Mode::Static;
            let shown = if fixed { st.in_use } else { s.net };
            let (address, m, gateway, dns) = (ip_or_none(shown.ip), mask(shown.prefix), ip_or_none(shown.gateway), ip_or_none(shown.dns));
            let stored = st.stored.unwrap_or(st.in_use);
            let changed = |a: bool| !fixed && a;
            let rows = [
                Row { label: "Mode", value: mode(s.net.mode), changed: s.net.mode != stored.mode, enabled: true },
                Row { label: "Address", value: &address, changed: changed(s.net.ip != stored.ip), enabled: !fixed },
                Row { label: "Mask", value: &m, changed: changed(s.net.prefix != stored.prefix), enabled: !fixed },
                Row { label: "Gateway", value: &gateway, changed: changed(s.net.gateway != stored.gateway), enabled: !fixed },
                Row { label: "DNS", value: &dns, changed: changed(s.net.dns != stored.dns), enabled: !fixed },
                Row::new(if s.sent.is_some() { "Applying..." } else { "Apply" }, ""),
                Row::new("Back", ""),
            ];
            c::header(d, "Network", if context(s).is_empty() { "Changes need Apply" } else { context(s) })?;
            c::list(d, &rows, ListState::new(s.field, rows.len(), t::LIST_ROWS), list_area(), t::ROW_HEIGHT)?;
            c::footer(d, "B: Back", if matches!(s.field, 0 | 2) { "L/R: Change" } else { "Select" })
        }
        Page::Address(f) => {
            c::header(d, match f { Field::Address => "Address", Field::Gateway => "Gateway", Field::Dns => "DNS" }, if s.message.is_empty() { "Network" } else { s.message })?;
            let mut text = String::<16>::new();
            for (i, dg) in s.ip.digits.iter().enumerate() {
                if i > 0 && i % 3 == 0 {
                    let _ = text.push('.');
                }
                let _ = text.push((b'0' + dg) as char);
            }
            let width = font::LARGE.width(&text) as i32;
            let x0 = 120 - width / 2;
            let at = s.ip.position + s.ip.position / 3;
            let before = font::LARGE.width(&text[..at]) as i32;
            let digit = font::LARGE.width(&text[at..at + 1]);
            font::LARGE.draw(d, &text, Point::new(x0, 86), if s.ip.value().is_some() { t::TEXT } else { t::CHANGED }, t::BACKGROUND)?;
            c::fill(d, c::rect(x0 + before, 114, digit, 2), t::ACCENT)?;
            c::centered(d, "Up/Down: digit", c::rect(8, 145, 224, 18), font::BODY, t::SECONDARY, t::BACKGROUND)?;
            c::centered(d, "Left/Right: move", c::rect(8, 165, 224, 18), font::BODY, t::SECONDARY, t::BACKGROUND)?;
            c::footer(d, "X: Cancel", "B: Done")
        }
        Page::Trial => {
            c::header(d, "Network trial", context(s))?;
            let mut now = String::<32>::new();
            let mut left = String::<24>::new();
            if let Some(tr) = st.trial {
                let _ = write!(now, "{}", mode(tr.want.mode));
                if tr.want.mode == Mode::Static {
                    let mut a = String::<24>::new();
                    ip(&mut a, tr.want.ip);
                    let _ = write!(now, " {}/{}", a, tr.want.prefix);
                }
                if tr.applied {
                    let _ = write!(left, "Put back in {} s", tr.revert_in_s);
                } else {
                    let _ = left.push_str("Starting...");
                }
            }
            c::text(d, "In use until kept:", c::rect(6, 49, 228, 18), font::BODY, t::SECONDARY, t::BACKGROUND)?;
            c::text(d, &now, c::rect(6, 74, 228, 22), font::TITLE, t::CHANGED, t::BACKGROUND)?;
            c::centered(d, &left, c::rect(6, 115, 228, 25), font::LARGE, t::TEXT, t::BACKGROUND)?;
            c::text(d, "Web clients may need the new address.", c::rect(6, 160, 228, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
            for (i, label) in ["Put back", "Keep"].iter().enumerate() {
                c::button(d, c::rect(2 + i as i32 * 119, 211, 117, 27), label, font::BODY, s.field == i, t::SURFACE)?;
            }
            Ok(())
        }
        Page::Reset(step) => {
            c::header(d, "Reset settings", context(s))?;
            let (ask, go) = if step == 1 { ("Reset system settings?", "Reset") } else { ("Are you sure?", "Reset now") };
            c::text(d, ask, c::rect(6, 49, 228, 22), font::TITLE, t::CHANGED, t::BACKGROUND)?;
            c::text(d, "Clears the password and the rack name;", c::rect(6, 90, 228, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
            c::text(d, "network back to DHCP.", c::rect(6, 106, 228, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
            c::text(d, "Mixes, routes and frequency stay.", c::rect(6, 130, 228, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
            for (i, label) in ["Cancel", go].iter().enumerate() {
                c::button(d, c::rect(2 + i as i32 * 119, 211, 117, 27), label, font::BODY, s.field == i, t::SURFACE)?;
            }
            Ok(())
        }
        Page::Update(step) => {
            // where this is among the update's steps, unless a message is up
            let mut place = String::<40>::new();
            let comp = match st.update.map(|u| u.kind) {
                Some(sys::UpdateKind::Panel) => sys::component::UI,
                _ => sys::component::MAIN,
            };
            let (i, n) = sys::place(comp, false, sys::step::WAIT_CONFIRM);
            let _ = write!(place, "Step {i} of {n}: waiting for confirm");
            c::header(d, "Firmware update", if context(s).is_empty() { &place } else { context(s) })?;
            let what = match st.update.map(|u| u.kind) {
                Some(sys::UpdateKind::Panel) => "Front panel app",
                _ => "Rack firmware",
            };
            let (ask, go) = if step == 1 { ("Install update?", "Install") } else { ("Stop audio now?", "Install now") };
            c::text(d, ask, c::rect(6, 49, 228, 22), font::TITLE, t::CHANGED, t::BACKGROUND)?;
            let mut line = String::<40>::new();
            let _ = write!(line, "{what}, staged over USB.");
            c::text(d, &line, c::rect(6, 90, 228, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
            c::text(d, "Audio stops while it installs;", c::rect(6, 106, 228, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
            c::text(d, "the rack restarts after.", c::rect(6, 122, 228, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
            let mut left = String::<40>::new();
            let _ = write!(left, "Cancel drops it; dropped in {} s.", st.update.map_or(0, |u| u.left_s));
            c::text(d, &left, c::rect(6, 146, 228, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
            for (i, label) in ["Cancel", go].iter().enumerate() {
                c::button(d, c::rect(2 + i as i32 * 119, 211, 117, 27), label, font::BODY, s.field == i, t::SURFACE)?;
            }
            Ok(())
        }
        Page::Installing => {
            c::header(d, "Firmware update", "")?;
            c::text(d, "Installing", c::rect(6, 49, 228, 22), font::TITLE, t::CHANGED, t::BACKGROUND)?;
            c::text(d, "Audio is stopped. The rack", c::rect(6, 90, 228, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
            c::text(d, "restarts when it is done.", c::rect(6, 106, 228, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
            Ok(())
        }
        Page::Name => {
            c::header(d, "Rack name", if context(s).is_empty() { "Rename" } else { context(s) })?;
            let n = &s.name;
            let changed = n.value() != st.name.as_str();
            for (i, &ch) in n.text.iter().enumerate() {
                let b = [ch];
                let x = 8 + i as i32 * 14;
                c::button(d, c::rect(x, 47, 14, 24), core::str::from_utf8(&b).unwrap_or("?"), font::BODY, n.focus == i, t::BACKGROUND)?;
                if n.position == i {
                    c::fill(d, c::rect(x + 2, 72, 10, 1), if changed { t::CHANGED } else { t::ACCENT })?;
                }
            }
            for (i, &k) in KEYS.iter().enumerate() {
                let b = [if k == b' ' { b'_' } else { k }];
                c::button(
                    d,
                    c::rect(6 + (i % 8) as i32 * 29, 78 + (i / 8) as i32 * 15, 25, 15),
                    core::str::from_utf8(&b).unwrap_or("?"),
                    font::BODY,
                    n.focus == KEY0 + i,
                    t::BACKGROUND,
                )?;
            }
            c::text(d, "A: Add   Y: Delete   X: Cancel", c::rect(6, 201, 228, 14), font::SMALL, t::SECONDARY, t::BACKGROUND)?;
            c::fill(d, c::rect(0, t::FOOTER, 240, 22), t::BACKGROUND)?;
            c::button(d, c::rect(2, 220, 116, 19), "Cancel", font::BODY, n.focus == CANCEL, t::BACKGROUND)?;
            c::button(d, c::rect(122, 220, 116, 19), if s.sent.is_some() { "Saving..." } else { "Save" }, font::BODY, n.focus == SAVE, t::BACKGROUND)
        }
    }
}
fn list_area() -> embedded_graphics::primitives::Rectangle {
    c::rect(2, t::LIST_TOP, 236, t::ROW_HEIGHT as u32 * t::LIST_ROWS as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::{text, Trial};
    fn status() -> Status {
        let mut s = Status::empty();
        s.name = text("OSRF Rack");
        s.hostname = text("osrf-rack");
        s.firmware = text("0.1.0");
        s.in_use = Net { mode: Mode::Dhcp, ip: [192, 168, 0, 155], prefix: 24, gateway: [192, 168, 0, 2], dns: [192, 168, 0, 2] };
        s.stored = Some(Net::DHCP);
        s.link_mbps = 100;
        s
    }
    fn send(o: Out) -> Request {
        match o {
            Out::Send(r) => r,
            _ => panic!("no request"),
        }
    }

    #[test]
    fn rename_sends_once_and_closes_on_readback() {
        let mut st = status();
        let mut s = System::new(&st);
        assert!(matches!(s.input(5, &st), Out::None));
        assert_eq!(s.page, Page::Name);
        // clear the last characters, type "2" after "OSRF Rack"
        s.name.focus = 9;
        s.name.position = 9;
        s.input(5, &st); // position 9 -> its key
        let two = KEY0 + KEYS.iter().position(|k| *k == b'2').unwrap();
        s.name.focus = two;
        s.input(5, &st);
        assert_eq!(s.name.value(), "OSRF Rack2");
        let r = send(s.input(7, &st));
        assert_eq!(r, Request::Name(text("OSRF Rack2")));
        assert!(s.waiting());
        assert!(matches!(s.input(7, &st), Out::None));
        st.name = text("OSRF Rack2");
        s.observe(&st);
        assert_eq!((s.page, s.message, s.waiting()), (Page::List, "Saved", false));
        // an empty name is refused here
        s.input(5, &st);
        s.name = NameDraft::new("");
        assert!(matches!(s.input(7, &st), Out::None));
        assert_eq!(s.message, "Name cannot be empty");
    }

    #[test]
    fn locked_panel_and_refusals() {
        let mut st = status();
        st.lock = true;
        let mut s = System::new(&st);
        s.input(5, &st);
        assert_eq!((s.page, s.message), (Page::List, LOCKED));
        s.field = 1;
        s.input(5, &st);
        assert_eq!(s.page, Page::List);
        st.lock = false;
        s.input(5, &st);
        assert_eq!(s.page, Page::Network);
        s.field = 5;
        let n = s.net;
        assert_eq!(n.mode, Mode::Dhcp);
        // DHCP already stored: nothing to send
        assert!(matches!(s.input(5, &st), Out::None));
        assert_eq!((s.page, s.message), (Page::List, "No change"));
        s.input(5, &st);
        s.field = 0;
        s.input(4, &st); // Static, filled from the lease
        assert_eq!(s.net.ip, [192, 168, 0, 155]);
        s.field = 5;
        let r = send(s.input(5, &st));
        assert!(matches!(r, Request::Net(Net { mode: Mode::Static, prefix: 24, .. })));
        s.result(sys::LOCKED);
        assert_eq!((s.waiting(), s.message), (false, LOCKED));
    }

    #[test]
    fn a_static_address_becomes_a_trial_kept_from_the_panel() {
        let mut st = status();
        let mut s = System::new(&st);
        s.field = 1;
        s.input(5, &st);
        s.input(4, &st); // Static
        s.field = 1;
        s.input(5, &st);
        assert_eq!(s.page, Page::Address(Field::Address));
        // 192.168.000.155 -> 192.168.000.200: digits 9..12
        s.ip.digits[9..12].copy_from_slice(&[2, 0, 0]);
        s.ip.position = 11;
        s.input(1, &st);
        assert_eq!(s.ip.value(), Some([192, 168, 0, 201]));
        s.ip.digits[9] = 9;
        s.input(7, &st);
        assert_eq!(s.message, "Each part is 0 to 255");
        s.ip.digits[9] = 2;
        s.input(7, &st);
        assert_eq!((s.page, s.net.ip), (Page::Network, [192, 168, 0, 201]));
        s.field = 3;
        s.input(5, &st);
        s.ip = IpDraft::new([10, 0, 0, 1]);
        s.input(5, &st);
        s.field = 5;
        s.input(5, &st);
        assert_eq!(s.message, "Gateway must be in the subnet");
        s.net.gateway = [192, 168, 0, 2];
        let want = match send(s.input(5, &st)) {
            Request::Net(n) => n,
            _ => unreachable!(),
        };
        st.trial = Some(Trial { want, applied: true, revert_in_s: 59 });
        s.observe(&st);
        assert_eq!((s.page, s.field), (Page::Trial, 1));
        assert_eq!(send(s.input(5, &st)), Request::Confirm);
        st.trial = None;
        st.stored = Some(want);
        s.observe(&st);
        assert_eq!((s.page, s.message), (Page::List, "Kept"));
        // the trial row leads a web-started trial
        st.trial = Some(Trial { want: Net::OFF, applied: true, revert_in_s: 20 });
        assert_eq!(items(&st)[0], Item::Trial);
        assert_eq!(entry(&st).as_str(), "Keep net? 20s");
        s.field = 0;
        s.input(5, &st);
        s.input(3, &st);
        assert_eq!(send(s.input(5, &st)), Request::Revert);
        s.timed_out();
        assert_eq!(s.message, "Not verified");
    }

    #[test]
    fn a_reset_needs_two_confirmations_and_ends_on_the_defaults() {
        let mut st = status();
        st.lock = true;
        st.auth = true;
        st.stored = Some(Net { mode: Mode::Static, ip: [10, 0, 0, 5], prefix: 24, gateway: [0; 4], dns: [0; 4] });
        let mut s = System::new(&st);
        s.field = items(&st).iter().position(|i| *i == Item::Reset).unwrap();
        s.input(5, &st);
        assert_eq!((s.page, s.field), (Page::Reset(1), 0));
        // Select on Cancel: back to the list, nothing sent
        assert!(matches!(s.input(5, &st), Out::None));
        assert_eq!(s.page, Page::List);
        s.input(5, &st);
        s.input(4, &st);
        assert!(matches!(s.input(5, &st), Out::None));
        // the second step starts on Cancel again: a double press does nothing
        assert_eq!((s.page, s.field), (Page::Reset(2), 0));
        assert!(matches!(s.input(5, &st), Out::None));
        assert_eq!(s.page, Page::List);
        s.input(5, &st);
        s.input(4, &st);
        s.input(5, &st);
        s.input(8, &st);
        assert_eq!(s.page, Page::List);
        s.input(5, &st);
        s.input(4, &st);
        s.input(5, &st);
        s.input(4, &st);
        assert_eq!(send(s.input(5, &st)), Request::Reset);
        assert!(s.waiting());
        // not done until the rack reports the defaults
        s.observe(&st);
        assert!(s.waiting());
        st.auth = false;
        st.lock = false;
        st.stored = Some(Net::DHCP);
        s.observe(&st);
        assert_eq!((s.page, s.message, s.waiting()), (Page::List, "Settings reset", false));
    }

    #[test]
    fn name_keyboard_wraps_without_typing() {
        let mut n = NameDraft::new("Rack");
        n.input(1);
        assert_eq!(n.focus, CANCEL);
        n.input(2);
        assert_eq!(n.focus, 0);
        n.focus = 15;
        n.position = 15;
        n.input(1);
        assert_eq!(n.focus, SAVE);
        n.input(1);
        assert_eq!(n.focus, KEY0 + 60);
        n.input(2);
        assert_eq!(n.focus, SAVE);
        assert_eq!(n.value(), "Rack");
        n.position = 3;
        n.focus = 3;
        n.input(9);
        assert_eq!(n.value(), "Rac");
    }
}
