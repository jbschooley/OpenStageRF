// SPDX-License-Identifier: AGPL-3.0-or-later
//! The shared rack: state, clients and the 30 Hz tick.  Everything that
//! touches the state goes through one `Mutex<Hub>`.

use crate::sim::{self, Meters, Preset, Rng};
use osrf_control::actions::{self, Action, Outcome, SceneData, SceneStore};
use osrf_control::apply::{Applied, Code, Error};
use osrf_control::meta::desc;
use osrf_control::rack_sync::{self, sim::SimRack, Clients, RackRequest, Settled, Submitted};
use osrf_control::tree::{for_each_leaf, write_leaf, Leaf, Node};
use osrf_control::*;
use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::{Duration, Instant};

pub enum Out {
    Text(String),
    Bin(Vec<u8>),
    Pong(Vec<u8>),
}

pub struct Client {
    pub id: u32,
    pub tx: SyncSender<Out>,
    pub meter_hz: u32,
    next_meter: Instant,
    pub dead: bool,
    /// May hear and send anything (C10: no password, or logged in); until then only `hello`
    /// went out ([`Hub::ws_login`]).
    pub authed: bool,
    /// Its connection, to close when a new password ends its login.
    sock: Option<std::net::TcpStream>,
}

#[derive(Default)]
pub struct MemScenes(HashMap<u8, SceneData>, HashMap<u8, osrf_control::preset::Preset>);
impl SceneStore for MemScenes {
    fn load(&self, id: u8) -> Option<SceneData> {
        self.0.get(&id).cloned()
    }
    fn store(&mut self, id: u8, d: SceneData) {
        self.0.insert(id, d);
    }
    fn delete(&mut self, id: u8) {
        self.0.remove(&id);
    }
    fn load_preset(&self, id: u8) -> Option<osrf_control::preset::Preset> {
        // through the record a rack keeps, so the mock checks the encoding too
        self.1.get(&id).and_then(|p| osrf_control::preset::Preset::decode(&p.encode()))
    }
    fn store_preset(&mut self, id: u8, p: osrf_control::preset::Preset) {
        self.1.insert(id, p);
    }
    fn delete_preset(&mut self, id: u8) {
        self.1.remove(&id);
    }
}

struct OscSub {
    until: Instant,
    meters_hz: u32,
    meters_until: Instant,
    next_meter: Instant,
}

enum Timer {
    PairDone { mix: u8 },
    UpdateDone,
}

/// REST requests get client ids from here up (WebSocket clients count from 1).
pub const REST_BASE: u32 = 0x8000_0000;

/// `--rack-sim`: the VisionCB rack's control path (`docs/control/VISIONCB_HTTP_API.md`).  The
/// state is what a simulated M7 applied (`rack_sync`), every write is a request to it, and
/// `/mock/panel` stands for the front panel's commands, which reach the M7 directly.
pub struct RackSim {
    pub sync: rack_sync::Sync,
    pub m7: SimRack,
    ticks: u32,
    start: Instant,
    /// Settled REST requests: client id -> (HTTP status, body).
    rest: HashMap<u32, (u16, String)>,
    next_rest: u32,
}

/// Delivers `rack_sync`'s messages to the WebSocket clients and the waiting REST handlers.
struct Fan<'a> {
    clients: &'a mut Vec<Client>,
    rest: &'a mut HashMap<u32, (u16, String)>,
}

impl Clients for Fan<'_> {
    fn changed(&mut self, st: &State, applied: &Applied, by: u32) {
        let msg = json_of(|w| proto::write_changed(st, applied, by, w));
        for c in self.clients.iter_mut() {
            Hub::send_text(c, &msg);
        }
    }
    fn settled(&mut self, st: &State, client: u32, id: Option<u32>, outcome: Settled<'_>) {
        if client >= REST_BASE {
            let r = match outcome {
                Settled::Failed(e) => (e.code.http(), json_of(|w| proto::write_error_body(e, w))),
                o => (200, json_of(|w| rack_sync::write_settled(st, None, o, w))),
            };
            self.rest.insert(client, r);
        } else if let Some(c) = self.clients.iter_mut().find(|c| c.id == client) {
            Hub::send_text(c, &json_of(|w| rack_sync::write_settled(st, id, outcome, w)));
        }
    }
}

pub struct Hub {
    pub st: State,
    /// `--rack-sim` only.
    pub rack: Option<RackSim>,
    pub preset: Preset,
    scenes: MemScenes,
    clients: Vec<Client>,
    next_id: u32,
    status_prev: HashMap<String, String>,
    last_topo: u16,
    pub osc: Option<UdpSocket>,
    osc_subs: HashMap<SocketAddr, OscSub>,
    meters: Meters,
    rng: Rng,
    start: Instant,
    last_drift: Instant,
    timers: Vec<(Instant, Timer)>,
    /// Meter codes from the last tick, for `GET /api/v1/meters`.
    pub last_meters: (Vec<[u8; 2]>, Vec<[u8; 2]>),
    /// The API password (`crate::auth`).
    pub auth: crate::auth::Auth,
}

pub fn json_of(f: impl FnOnce(&mut String) -> std::fmt::Result) -> String {
    let mut s = String::new();
    f(&mut s).expect("formatting into a String");
    s
}

impl Hub {
    pub fn new(preset: Preset) -> Self {
        let st = sim::initial(preset);
        let mut h = Hub {
            last_topo: st.topo,
            st,
            rack: None,
            preset,
            scenes: MemScenes::default(),
            clients: Vec::new(),
            next_id: 1,
            status_prev: HashMap::new(),
            osc: None,
            osc_subs: HashMap::new(),
            meters: Meters::new(),
            rng: Rng::new(0xC0FFEE),
            start: Instant::now(),
            last_drift: Instant::now(),
            timers: Vec::new(),
            last_meters: (Vec::new(), Vec::new()),
            auth: crate::auth::Auth::default(),
        };
        h.diff_status(); // prime
        h
    }

    /// Switches to `--rack-sim`: the simulated M7 publishes once, and that is the state.
    pub fn rack_sim(&mut self) {
        let mut r = RackSim {
            sync: rack_sync::Sync::new(rack_sync::rack_state(0)),
            m7: SimRack::launch(),
            ticks: 0,
            start: Instant::now(),
            rest: HashMap::new(),
            next_rest: REST_BASE,
        };
        let snap = r.m7.snapshot();
        let mut fan = Fan {
            clients: &mut self.clients,
            rest: &mut r.rest,
        };
        r.sync.observe(snap, &mut fan);
        // presets as the rack's API server keeps them (its store being the M7's)
        r.sync.st.features.presets = true;
        self.st = r.sync.st.clone();
        self.last_topo = self.st.topo;
        self.status_prev.clear();
        self.rack = Some(r);
        self.diff_status();
    }

    /// `--rack-sim`: a write from a client (`client` 0 = a new REST request), sent to the
    /// simulated M7.  `Ok((client, Submitted::Pending))` settles later: on the client's
    /// WebSocket, or for REST through [`Hub::rest_result`].
    pub fn rack_submit(
        &mut self,
        client: u32,
        id: Option<u32>,
        changes: Option<&str>,
        one: Option<(&str, &str)>,
        confirm: bool,
        if_rev: Option<u32>,
    ) -> Result<(u32, Submitted), Error> {
        let Some(r) = self.rack.as_mut() else {
            return Err(Error::new(Code::Busy, None, "not in --rack-sim"));
        };
        let client = if client == 0 {
            r.next_rest = r.next_rest.wrapping_add(1).max(REST_BASE);
            r.next_rest
        } else {
            client
        };
        let now = r.start.elapsed().as_millis() as u64;
        let mut fan = Fan {
            clients: &mut self.clients,
            rest: &mut r.rest,
        };
        let res = match (changes, one) {
            (Some(c), _) => r.sync.request(client, id, c, confirm, if_rev, now, &mut fan),
            (None, Some((path, value))) => r.sync.request_one(client, id, path, value, confirm, now, &mut fan),
            (None, None) => Ok(Submitted::Done(Applied::default())),
        };
        // what the API server holds itself (/air, ...) is committed at once: reads see it now
        self.st = r.sync.st.clone();
        self.clients.retain(|c| !c.dead);
        res.map(|s| (client, s))
    }

    /// `--rack-sim`: an action, run as the rack's API server runs it (`Sync::action`).
    pub fn rack_action(&mut self, client: u32, id: Option<u32>, name: &str, confirm: bool) -> Result<(u32, Submitted), Error> {
        let Some(r) = self.rack.as_mut() else {
            return Err(Error::new(Code::Busy, None, "not in --rack-sim"));
        };
        let client = if client == 0 {
            r.next_rest = r.next_rest.wrapping_add(1).max(REST_BASE);
            r.next_rest
        } else {
            client
        };
        let now = r.start.elapsed().as_millis() as u64;
        let mut fan = Fan {
            clients: &mut self.clients,
            rest: &mut r.rest,
        };
        let res = r.sync.action(client, id, name, confirm, now, &mut fan);
        self.st = r.sync.st.clone();
        self.clients.retain(|c| !c.dead);
        res.map(|s| (client, s))
    }

    /// A settled REST request's (status, body), once.
    pub fn rest_result(&mut self, client: u32) -> Option<(u16, String)> {
        self.rack.as_mut()?.rest.remove(&client)
    }

    /// `--rack-sim`: the front panel's command, applied by the M7 (the panel host forwards it
    /// over the IPC ring; no network request is involved).
    pub fn panel_command(&mut self, r: &RackRequest) -> bool {
        self.rack.as_mut().is_some_and(|x| x.m7.apply(r))
    }

    fn rack_tick(&mut self) {
        let Some(r) = self.rack.as_mut() else { return };
        r.ticks += 1;
        // the M7 takes one command per 20 ms pass: about two per 33 ms tick here
        for _ in 0..2 {
            if let Some(q) = r.sync.next_request() {
                r.m7.apply(&q);
            }
        }
        let now = r.start.elapsed().as_millis() as u64;
        let mut fan = Fan {
            clients: &mut self.clients,
            rest: &mut r.rest,
        };
        // it publishes about ten times a second
        if r.ticks % 3 == 0 {
            let snap = r.m7.snapshot();
            r.sync.observe(snap, &mut fan);
        }
        r.sync.tick(now, &mut fan);
        if r.sync.st.rev != self.st.rev || r.sync.st.topo != self.st.topo {
            self.st = r.sync.st.clone();
        }
        self.clients.retain(|c| !c.dead);
    }

    pub fn add_client(&mut self, tx: SyncSender<Out>) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        let hello = json_of(|w| proto::write_hello(&self.st, id, w));
        let _ = tx.try_send(Out::Text(hello));
        self.clients.push(Client {
            id,
            tx,
            meter_hz: 0,
            next_meter: Instant::now(),
            dead: false,
            authed: false,
            sock: None,
        });
        id
    }

    /// A WebSocket's login state (at its upgrade, after `auth`) and its connection.
    pub fn ws_login(&mut self, id: u32, authed: bool, sock: Option<std::net::TcpStream>) {
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == id) {
            c.authed = authed;
            if sock.is_some() {
                c.sock = sock;
            }
        }
    }

    pub fn ws_authed(&self, id: u32) -> bool {
        self.clients.iter().any(|c| c.id == id && c.authed)
    }

    /// The password set or cleared (`PUT /api/v1/config/auth`): `/system/auth/enabled` to the
    /// clients logged in, then a new one ends every WebSocket login (closed: they reconnect and
    /// log in again), none logs them all in.
    pub fn set_password(&mut self, secret: Option<osrf_control::settings::Secret>) {
        self.auth.secret = secret;
        let on = secret.is_some();
        if let Some(r) = self.rack.as_mut() {
            r.sync.st.system.auth = on;
        }
        self.st.system.auth = on;
        self.bump(0, &[Leaf { node: Node::Auth, field: osrf_control::tree::Field::Enabled }], false);
        for c in self.clients.iter_mut() {
            c.authed = !on;
            if on {
                if let Some(s) = c.sock.take() {
                    let _ = s.shutdown(std::net::Shutdown::Both);
                }
                c.dead = true;
            }
        }
        self.clients.retain(|c| !c.dead);
    }

    pub fn remove_client(&mut self, id: u32) {
        self.clients.retain(|c| c.id != id);
        if let Some(r) = self.rack.as_mut() {
            r.sync.forget_client(id);
        }
    }

    fn send_text(c: &mut Client, s: &str) {
        // nothing to a client that has not logged in (C10)
        if !c.authed {
            return;
        }
        // A full queue on a text message means the client stopped reading: drop it.
        if let Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) =
            c.tx.try_send(Out::Text(s.to_string()))
        {
            c.dead = true;
        }
    }

    fn broadcast_text(&mut self, s: &str) {
        for c in self.clients.iter_mut() {
            Self::send_text(c, s);
        }
        self.clients.retain(|c| !c.dead);
    }

    /// After any commit: `changed` to every WebSocket client and every OSC subscriber.
    pub fn broadcast_changed(&mut self, applied: &Applied, by: u32) {
        let msg = json_of(|w| proto::write_changed(&self.st, applied, by, w));
        self.broadcast_text(&msg);
        let leaves: Vec<Leaf> = applied.leaves.iter().copied().collect();
        self.osc_send_leaves(&leaves);
    }

    fn osc_send_leaves(&mut self, leaves: &[Leaf]) {
        let Some(sock) = &self.osc else { return };
        let now = Instant::now();
        self.osc_subs
            .retain(|_, s| s.until > now || s.meters_until > now);
        let mut buf = [0u8; 256];
        for (addr, sub) in self.osc_subs.iter() {
            if sub.until <= now {
                continue;
            }
            for l in leaves {
                if let Some(n) = osc::encode_leaf(&self.st, *l, false, &mut buf) {
                    let _ = sock.send_to(&buf[..n], addr);
                }
            }
        }
    }

    pub fn apply_changes(
        &mut self,
        changes: &str,
        confirm: bool,
        if_rev: Option<u32>,
        by: u32,
    ) -> Result<Applied, Error> {
        let a = proto::apply_changes(&mut self.st, changes, confirm, if_rev)?;
        if !a.is_empty() {
            self.broadcast_changed(&a, by);
        }
        Ok(a)
    }

    pub fn apply_one(
        &mut self,
        path: &str,
        value: &str,
        confirm: bool,
        by: u32,
    ) -> Result<Applied, Error> {
        let a = proto::apply_one(&mut self.st, path, value, confirm)?;
        if !a.is_empty() {
            self.broadcast_changed(&a, by);
        }
        Ok(a)
    }

    /// Runs an action; platform actions are simulated here.
    /// A preset action (`osrf_control::preset`), kept in memory: on the full model, or on the
    /// `--rack-sim` API server's state (as the rack's M4 runs it, its store being the M7's).
    /// `None` for another action.
    pub fn preset_action(&mut self, name: &str, args: &str, by: u32) -> Option<Result<Applied, Error>> {
        use osrf_control::preset::{self, Op};
        if name == "preset_recall" && self.rack.as_ref().is_some_and(|r| r.sync.applying()) {
            return Some(Err(Error::new(Code::Busy, None, "an apply is under way")));
        }
        let (st, scenes) = match self.rack.as_mut() {
            Some(r) => (&mut r.sync.st, &mut self.scenes),
            None => (&mut self.st, &mut self.scenes),
        };
        let res = preset::action(st, name, args, &mut |slot| scenes.load_preset(slot))?;
        let a = match res {
            Err(e) => return Some(Err(e)),
            Ok(Op::Staged(a)) => a,
            Ok(Op::Store { slot, preset: p }) => {
                let a = preset::set_info(st, slot, Some(&p));
                scenes.store_preset(slot, p);
                a
            }
            Ok(Op::Delete { slot }) => {
                scenes.delete_preset(slot);
                preset::set_info(st, slot, None)
            }
        };
        if let Some(r) = self.rack.as_ref() {
            self.st = r.sync.st.clone();
        }
        self.broadcast_changed(&a, by);
        Some(Ok(a))
    }

    pub fn action(
        &mut self,
        name: &str,
        args: &str,
        confirm: bool,
        by: u32,
    ) -> Result<String, Error> {
        if let Some(r) = self.preset_action(name, args, by) {
            return r.map(|_| r#"{"ok":true}"#.into());
        }
        let action = actions::parse(name, args)?;
        match actions::run(&mut self.st, action, confirm, &mut self.scenes)? {
            Outcome::Changed(a) => {
                if !a.is_empty() { self.broadcast_changed(&a, by); }
                Ok(r#"{"ok":true}"#.into())
            }
            Outcome::Platform(p) => self.platform(p, by),
            // the mock has no radio: it reports what the rack would announce (on the carrier the
            // mix leaves, for the rack's own hold time) and makes the move at once
            Outcome::Moved { applied, follow } => {
                self.broadcast_changed(&applied, by);
                Ok(match follow {
                    Some(f) => format!(
                        r#"{{"ok":true,"follow":{{"mix_air_id":{},"from":{},"to":{},"freq_khz":{}}}}}"#,
                        f.air_id, f.from, f.to, f.khz
                    ),
                    None => r#"{"ok":true,"follow":null}"#.into(),
                })
            }
        }
    }

    fn bump(&mut self, by: u32, leaves: &[Leaf], reload: bool) {
        self.st.rev = self.st.rev.wrapping_add(1);
        let mut a = Applied::default();
        for l in leaves {
            a.push(*l);
        }
        a.reload |= reload;
        self.broadcast_changed(&a, by);
    }

    fn platform(&mut self, p: Action, by: u32) -> Result<String, Error> {
        match p {
            Action::Pair { mix, seconds } => {
                // The mock "finds" a pack three seconds into the window.
                let _ = seconds;
                self.timers.push((
                    Instant::now() + Duration::from_secs(3),
                    Timer::PairDone { mix },
                ));
                Ok(format!(
                    r#"{{"ok":true,"pairing":{{"mix":{mix},"seconds":{seconds}}}}}"#
                ))
            }
            Action::IdentifyPack { id } => {
                if self.st.pack_index(id).is_none() {
                    return Err(Error::new(Code::BadPath, None, "no such pack"));
                }
                Ok(r#"{"ok":true}"#.into())
            }
            Action::IdentifySlot { .. } => Ok(r#"{"ok":true}"#.into()),
            Action::Rekey => {
                let fp = format!("{:08x}", self.rng.next());
                self.st.system.key_fp = short(&fp);
                self.bump(
                    by,
                    &[Leaf {
                        node: Node::System,
                        field: tree::Field::KeyFp,
                    }],
                    false,
                );
                Ok(format!(r#"{{"ok":true,"key_fp":"{fp}"}}"#))
            }
            Action::FirmwareApply => {
                if self.st.system.update != UpdateState::Staged {
                    return Err(Error::new(Code::Conflict, None, "no staged firmware"));
                }
                self.st.system.update = UpdateState::Applying;
                for c in self.st.carriers.iter_mut() {
                    c.rf_on = false;
                }
                self.bump(by, &[], true);
                self.timers
                    .push((Instant::now() + Duration::from_secs(5), Timer::UpdateDone));
                Ok(r#"{"ok":true,"note":"audio stops while the update runs"}"#.into())
            }
            Action::Reboot => Ok(r#"{"ok":true,"note":"mock: nothing to reboot"}"#.into()),
            Action::FactoryReset => {
                self.st = sim::initial(self.preset);
                self.st.topo = self.last_topo.wrapping_add(1);
                self.scenes = MemScenes::default();
                Ok(r#"{"ok":true}"#.into())
            }
            _ => Err(Error::new(Code::BadPath, None, "not a platform action")),
        }
    }

    pub fn stage_firmware(&mut self, len: usize) -> String {
        self.st.system.update = UpdateState::Staged;
        self.st.system.staged_version = Some(short("0.2.0-mock"));
        self.bump(0, &[], true);
        format!(
            r#"{{"ok":true,"bytes":{len},"staged_version":"0.2.0-mock","note":"mock: image not checked"}}"#
        )
    }

    /// Mock-only: plug or unplug a module.
    pub fn set_module(&mut self, slot: usize, module: Option<Module>) {
        let lock = module
            .as_ref()
            .and_then(|m| if m.clock_master { Some(true) } else { None });
        self.st.clock.slot_hz[slot] = module
            .as_ref()
            .filter(|m| m.has_clk_rec)
            .map(|_| 12_288_000);
        self.st.slots[slot] = Slot {
            state: if module.is_some() {
                SlotState::Ok
            } else {
                SlotState::Empty
            },
            module,
            lock,
        };
        if self.st.clock.source == ClockSource::Slot(slot as u8)
            && self.st.slots[slot].module.is_none()
        {
            self.st.clock.source = ClockSource::Internal;
        }
        self.st.topo = self.st.topo.wrapping_add(1);
    }

    pub fn ws_client_meters(&mut self, id: u32, hz: u32) {
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == id) {
            c.meter_hz = hz.min(30);
        }
    }

    // --- OSC -----------------------------------------------------------

    pub fn osc_subscribe(&mut self, from: SocketAddr, seconds: u32) {
        let now = Instant::now();
        let s = self.osc_subs.entry(from).or_insert(OscSub {
            until: now,
            meters_hz: 0,
            meters_until: now,
            next_meter: now,
        });
        s.until = now + Duration::from_secs(seconds as u64);
    }

    pub fn osc_meters(&mut self, from: SocketAddr, hz: u32) {
        let now = Instant::now();
        let s = self.osc_subs.entry(from).or_insert(OscSub {
            until: now,
            meters_hz: 0,
            meters_until: now,
            next_meter: now,
        });
        s.meters_hz = hz;
        s.meters_until = now + Duration::from_secs(10);
    }

    // --- the tick --------------------------------------------------------

    /// Status leaves that moved since the last call, as a `changes` map body.
    fn diff_status(&mut self) -> Vec<Leaf> {
        let mut moved = Vec::new();
        let st = &self.st;
        let prev = &mut self.status_prev;
        for_each_leaf(st, Node::Root, &mut |l| {
            if matches!(l.node, Node::Limits | Node::Processing | Node::Root) || desc(l).rw {
                return;
            }
            let mut p = String::new();
            let _ = l.write_path(&mut p);
            let v = json_of(|w| write_leaf(st, l, w));
            if prev.get(&p) != Some(&v) {
                prev.insert(p, v);
                moved.push(l);
            }
        });
        moved
    }

    pub fn tick(&mut self) {
        self.rack_tick();
        let now = Instant::now();
        // Timers.
        let due: Vec<Timer> = {
            let (d, keep): (Vec<_>, Vec<_>) = self.timers.drain(..).partition(|(t, _)| *t <= now);
            self.timers = keep;
            d.into_iter().map(|(_, t)| t).collect()
        };
        for t in due {
            match t {
                Timer::PairDone { mix } => {
                    let id = 0x100000 | (self.rng.next() & 0x0FFFFF);
                    let _ = self.st.packs.push(Pack {
                        id,
                        name: name("New pack"),
                        mix: Some(mix),
                        listen: Listen::Stereo,
                        online: true,
                        rssi: [Some(-58), Some(-66)],
                        quality: Some(100),
                        battery: Some(100),
                        fw_version: Some(short("0.1.0")),
                    });
                    self.bump(0, &[], true);
                }
                Timer::UpdateDone => {
                    self.st.system.update = UpdateState::Idle;
                    if let Some(v) = self.st.system.staged_version.take() {
                        self.st.system.fw_version = v;
                    }
                    for c in self.st.carriers.iter_mut() {
                        c.rf_on = true;
                    }
                    self.bump(0, &[], true);
                }
            }
        }
        // Topology.
        if self.st.topo != self.last_topo {
            self.last_topo = self.st.topo;
            self.status_prev.clear();
            self.diff_status();
            let msg = format!(r#"{{"op":"topology","topo":{}}}"#, self.st.topo);
            self.broadcast_text(&msg);
        }
        // Meters: one simulation step per tick, sent to whoever is due.
        let (ins, mixes) = self.meters.step(&self.st);
        let mut frame = [0u8; meters::MAX_FRAME];
        let n =
            meters::encode(self.meters.seq, self.st.topo, &ins, &mixes, &mut frame).unwrap_or(0);
        self.last_meters = (ins, mixes);
        for c in self.clients.iter_mut() {
            if c.authed && c.meter_hz > 0 && now >= c.next_meter {
                c.next_meter = now + Duration::from_millis(1000 / c.meter_hz as u64)
                    - Duration::from_millis(2);
                // Meter frames are droppable: a slow client just skips some.
                if let Err(TrySendError::Disconnected(_)) =
                    c.tx.try_send(Out::Bin(frame[..n].to_vec()))
                {
                    c.dead = true;
                }
            }
        }
        self.clients.retain(|c| !c.dead);
        if let Some(sock) = &self.osc {
            let mut buf = [0u8; 256];
            for (addr, s) in self.osc_subs.iter_mut() {
                if s.meters_hz > 0 && s.meters_until > now && now >= s.next_meter {
                    s.next_meter = now + Duration::from_millis(1000 / s.meters_hz as u64);
                    if let Some(len) =
                        osc::encode("/osrf/meters", &[osc::Arg::Blob(&frame[..n])], &mut buf)
                    {
                        let _ = sock.send_to(&buf[..len], addr);
                    }
                }
            }
        }
        // Status at 2 Hz.
        if self.rack.is_none() && now.duration_since(self.last_drift) >= Duration::from_millis(500) {
            self.last_drift = now;
            let up = self.start.elapsed().as_secs() as u32;
            sim::drift(&mut self.st, &mut self.rng, up);
            let moved = self.diff_status();
            if !moved.is_empty() {
                let st = &self.st;
                let msg = json_of(|w| {
                    use std::fmt::Write;
                    w.write_str(r#"{"op":"status","changes":{"#)?;
                    for (k, l) in moved.iter().enumerate() {
                        if k > 0 {
                            w.write_char(',')?;
                        }
                        proto::write_leaf_entry(st, *l, w)?;
                    }
                    w.write_str("}}")
                });
                self.broadcast_text(&msg);
                self.osc_send_leaves(&moved);
            }
        }
    }
}
