// SPDX-License-Identifier: AGPL-3.0-or-later
//! C14 across the real M7/M4 wire (`docs/control/VISIONCB_HTTP_API.md` §8, host part of the
//! fan-out acceptance test).  The M7 is `osrf_control::rack_sync::sim::SimRack` behind the
//! actual byte codec (`rack_control_wire.rs`): commands arrive as the M4 encodes them, its
//! state leaves as the M4 decodes it.  The panel's view is the decoded state packet's
//! `osrf_panel` view, the bytes the M4 mirrors and hands to the Pico; network clients are
//! `rack_sync::Sync` fed through `rack_control_api.rs`.
#[path = "../../../common/rack_control_wire.rs"]
mod wire;
#[path = "../../../common/rack_control_api.rs"]
mod api;

use osrf_app_audio_link::RackCommand;
use osrf_control::apply::Applied;
use osrf_control::rack_sync::{self, sim::SimRack, Clients, RackRequest, Settled, Sync};
use osrf_control::State;
use osrf_mix_layout::{Definition, Layout, Settings};
use osrf_panel::rack::{Radio, Slot, View, Width};

/// The M7: applies what arrives on the command ring, publishes its state packet.
struct M7 {
    rack: SimRack,
}

impl M7 {
    fn receive(&mut self, bytes: &[u8]) -> bool {
        let request = if bytes.first() == Some(&8) {
            // the M7's radio 0 is the API's carrier 0 here
            let r = wire::decode_rf(bytes).expect("rf bytes");
            RackRequest::Rf { radio: (r.target != wire::RF_SYSTEM).then_some(r.target), on: r.on }
        } else if bytes.first() == Some(&5) {
            let t = wire::decode_tune(bytes).expect("tune bytes");
            RackRequest::Retune { radio: 0, khz: t.khz, pick: t.pick }
        } else if bytes.first() == Some(&2) {
            RackRequest::Layout(rack_sync::LayoutRequest::from_request(&wire::decode_layout(bytes).expect("layout bytes")))
        } else {
            match wire::decode_command(bytes).expect("command bytes") {
                RackCommand::MixSettings {
                    mix,
                    left,
                    right,
                    gain,
                    mute,
                } => RackRequest::MixSettings {
                    position: mix,
                    left,
                    right,
                    gain,
                    mute,
                },
                RackCommand::MixName { id, name } => RackRequest::MixName { id, name },
                RackCommand::Retune { khz } => RackRequest::Retune { radio: 0, khz, pick: None },
                other => panic!("not used here: {other:?}"),
            }
        };
        self.rack.apply(&request)
    }

    /// The state packet, built the way `control_core` builds it from the M7's statics.
    fn publish(&self) -> Vec<u8> {
        let s = &self.rack.snap;
        let mut view = View::empty();
        for (p, m) in s.entries.iter().filter(|m| m.active).enumerate() {
            view.mixes
                .push(if m.width == osrf_mix_layout::Width::Mono {
                    Width::Mono
                } else {
                    Width::Stereo
                })
                .unwrap();
            view.mix_ids[p] = m.id + 1;
            let d = s.definitions[m.id as usize].unwrap();
            view.labels[p] = d.name;
            view.routes[p] = (d.left, d.right);
            view.masters[p] = (d.gain, d.mute);
        }
        view.master_supported = true;
        view.name_supported = true;
        for sl in &s.slots {
            let mut name = heapless::String::new();
            name.push_str(sl.name.as_str()).unwrap();
            view.slots
                .push(Slot {
                    name,
                    first: sl.first,
                    channels: sl.channels,
                    lock: sl.lock,
                })
                .unwrap();
        }
        let mut radio = Radio::new(0, view.mixes.len() as u8, s.khz);
        radio.frequency_editable = true;
        radio.step_khz = 25;
        radio.min_khz = 470_650;
        radio.max_khz = 607_350;
        view.radios.push(radio).unwrap();
        let state = wire::State {
            view,
            khz: s.khz,
            layout: osrf_app_audio_link::layout::Snapshot {
                revision: s.revision,
                layout: Layout {
                    mode: s.mode,
                    entries: s.entries.clone(),
                },
            },
            definitions: core::array::from_fn(|i| {
                s.definitions[i].map(|d| Definition {
                    name: d.name,
                    settings: Settings {
                        left: d.left,
                        right: d.right,
                        gain: d.gain,
                        mute: d.mute,
                    },
                })
            }),
            result: s.layout_result,
            meters: [0; 32],
            replies: heapless::Vec::new(),
            pick: s.pick,
            mix_peaks: None,
            rf: wire::RfState { system: s.system_rf_on, radios: [s.rf_on, true], transmitting: [s.rf_on && s.system_rf_on, false] },
        };
        wire::encode_state(&state).expect("state encodes")[..wire::STATE_BYTES].to_vec()
    }
}

/// Every network client's messages, as JSON text the way they go out on a WebSocket.
#[derive(Default)]
struct Net {
    changed: Vec<(u32, String)>,
    results: Vec<(u32, String)>,
}
impl Clients for Net {
    fn changed(&mut self, st: &State, applied: &Applied, by: u32) {
        let mut s = String::new();
        osrf_control::proto::write_changed(st, applied, by, &mut s).unwrap();
        self.changed.push((by, s));
    }
    fn settled(&mut self, st: &State, client: u32, id: Option<u32>, outcome: Settled<'_>) {
        let mut s = String::new();
        rack_sync::write_settled(st, id, outcome, &mut s).unwrap();
        self.results.push((client, s));
    }
}

/// The M4: forwards the panel's and the network's requests, decodes the M7's packets for the
/// panel (`mirror`) and the network (`api::snapshot`).
struct Bench {
    m7: M7,
    sync: Sync,
    net: Net,
    panel: View,
    now: u64,
}

impl Bench {
    fn new() -> Self {
        let mut b = Bench {
            m7: M7 {
                rack: SimRack::launch(),
            },
            sync: Sync::new(rack_sync::rack_state(0)),
            net: Net::default(),
            panel: View::empty(),
            now: 0,
        };
        b.publish();
        b.net = Net::default();
        b
    }
    fn publish(&mut self) {
        self.now += 100;
        let bytes = self.m7.publish();
        let state = wire::decode_state(&bytes).expect("M4 decodes the packet");
        self.panel = state.view.clone();
        self.sync.observe(api::snapshot(&state, 0), &mut self.net);
        self.sync.tick(self.now, &mut self.net);
    }
    /// The panel host's command, as `decide_request` queues it.
    fn panel_command(&mut self, c: RackCommand) -> bool {
        let (bytes, n) = wire::encode_command(&c);
        self.m7.receive(&bytes[..n])
    }
    /// The M4 forwards the network's queued requests over the same ring.
    fn forward(&mut self) {
        while let Some(r) = self.sync.next_request() {
            match api::forward(&r) {
                api::Forward::Command(c) => {
                    let (bytes, n) = wire::encode_command(&c);
                    self.m7.receive(&bytes[..n]);
                }
                api::Forward::Layout(q) => {
                    let (bytes, n) = wire::encode_layout(q).expect("layout encodes");
                    self.m7.receive(&bytes[..n]);
                }
                api::Forward::Tune(t) => {
                    let (bytes, n) = wire::encode_tune(&t);
                    self.m7.receive(&bytes[..n]);
                }
                api::Forward::Rf(r) => {
                    let (bytes, n) = wire::encode_rf(&r);
                    self.m7.receive(&bytes[..n]);
                }
            }
        }
    }
}

#[test]
fn panel_edit_reaches_every_network_client() {
    let mut b = Bench::new();
    assert!(b.panel_command(RackCommand::MixSettings {
        mix: 1,
        left: 1,
        right: 1,
        gain: -60,
        mute: false,
    }));
    b.publish();
    assert_eq!(b.panel.masters[1], (-60, false));
    assert_eq!(b.panel.routes[1], (1, 1));
    assert_eq!(b.net.changed.len(), 1, "one broadcast, to every network client");
    let (by, msg) = &b.net.changed[0];
    assert_eq!(*by, rack_sync::RACK);
    assert!(msg.contains(r#""/mixes/1/master/gain_db":-6.0"#), "{msg}");
    // the route is now one centred send: input 1 at 0 dB, input 0 off
    assert!(msg.contains(r#""/mixes/1/sends/1/pan":0"#), "{msg}");
    assert!(msg.contains(r#""/mixes/1/sends/0/gain_db":-90.0"#), "{msg}");
    assert!(b.net.results.is_empty());
}

#[test]
fn network_edit_reaches_the_panel_and_every_network_client() {
    let mut b = Bench::new();
    b.sync
        .request(
            5,
            Some(9),
            r#"{"/mixes/0/name":"Drums","/mixes/0/master/mute":true}"#,
            false,
            None,
            b.now,
            &mut b.net,
        )
        .unwrap();
    // queued, not applied: neither the panel nor any client sees it yet
    b.publish();
    assert!(b.net.changed.is_empty());
    assert_eq!(b.panel.masters[0], (0, false));
    b.forward();
    b.publish();
    assert_eq!(&b.panel.labels[0], b"Drums   ");
    assert_eq!(b.panel.masters[0], (0, true));
    assert_eq!(b.net.changed.len(), 1);
    let (by, msg) = &b.net.changed[0];
    assert_eq!(*by, 5);
    assert!(msg.contains(r#""/mixes/0/name":"Drums""#), "{msg}");
    assert!(msg.contains(r#""/mixes/0/master/mute":true"#), "{msg}");
    assert_eq!(b.net.results.len(), 1);
    assert_eq!(b.net.results[0].0, 5);
    assert!(b.net.results[0].1.starts_with(r#"{"op":"result","id":9,"ok":true"#), "{}", b.net.results[0].1);
}

#[test]
fn network_retune_and_layout_cross_the_wire() {
    let mut b = Bench::new();
    b.sync
        .request(1, Some(1), r#"{"/carriers/0/freq_khz":486912}"#, true, None, b.now, &mut b.net)
        .unwrap();
    b.forward();
    b.publish();
    assert_eq!(b.panel.radios[0].khz, 486_912);
    assert_eq!(b.sync.st.carriers[0].freq_khz, 486_912);
    b.sync
        .request(
            1,
            Some(2),
            r#"{"/carriers/0/layout":["stereo","mono"],"/carriers/0/mixes":[1,2]}"#,
            true,
            None,
            b.now,
            &mut b.net,
        )
        .unwrap();
    b.forward();
    b.publish();
    assert_eq!(b.panel.mixes.as_slice(), &[Width::Stereo, Width::Mono]);
    assert_eq!(&b.panel.mix_ids[..2], &[2, 3]);
    assert_eq!(b.sync.st.carriers[0].mixes.as_slice(), &[Some(1), Some(2)]);
    let ok: Vec<_> = b.net.results.iter().filter(|(_, r)| r.contains(r#""ok":true"#)).collect();
    assert_eq!(ok.len(), 2, "{:?}", b.net.results);
}

#[test]
fn network_channel_pick_crosses_the_wire_as_a_tune() {
    // this host build's tables (no hw feature: teensy_bench): G1 ch 2 is 475.250
    let mut b = Bench::new();
    b.sync
        .request(1, Some(1), r#"{"/carriers/0/group":"G1","/carriers/0/channel":1}"#, true, None, b.now, &mut b.net)
        .unwrap();
    b.forward();
    b.publish();
    assert_eq!(b.panel.radios[0].khz, 475_250);
    let car = &b.sync.st.carriers[0];
    assert_eq!((car.freq_khz, car.group, car.channel), (475_250, Some(0), Some(1)));
    // a typed frequency afterwards: Custom on the API too
    b.sync
        .request(1, Some(2), r#"{"/carriers/0/freq_khz":486912}"#, true, None, b.now, &mut b.net)
        .unwrap();
    b.forward();
    b.publish();
    let car = &b.sync.st.carriers[0];
    assert_eq!((car.freq_khz, car.group, car.channel), (486_912, None, None));
    let ok: Vec<_> = b.net.results.iter().filter(|(_, r)| r.contains(r#""ok":true"#)).collect();
    assert_eq!(ok.len(), 2, "{:?}", b.net.results);
}

#[test]
fn rf_switches_cross_the_wire_and_reach_every_client() {
    let mut b = Bench::new();
    // the system switch is refused under the show lock (on at boot)
    let e = b.sync.request(1, Some(9), r#"{"/system/rf_on":false}"#, true, None, b.now, &mut b.net).unwrap_err();
    assert_eq!(e.code, osrf_control::apply::Code::Locked);
    b.sync.st.air.lock = false;
    // the radio's own switch, as `apply`'s on/off step writes it
    b.sync.request(1, Some(1), r#"{"/carriers/0/rf_on":false}"#, true, None, b.now, &mut b.net).unwrap();
    b.forward();
    b.publish();
    assert!(!b.sync.st.carriers[0].rf_on && b.sync.st.system.rf_on);
    assert!(b.net.changed.iter().any(|(_, m)| m.contains(r#""/carriers/0/rf_on":false"#)), "{:?}", b.net.changed);
    // the system switch: needs confirm, then crosses as type 8 with the system target
    let e = b.sync.request(1, Some(2), r#"{"/system/rf_on":false}"#, false, None, b.now, &mut b.net).unwrap_err();
    assert_eq!(e.code, osrf_control::apply::Code::NeedsConfirm);
    b.sync.request(1, Some(3), r#"{"/system/rf_on":false}"#, true, None, b.now, &mut b.net).unwrap();
    b.forward();
    b.publish();
    assert!(!b.sync.st.system.rf_on && !b.sync.st.carriers[0].rf_on, "the radio keeps its own");
    // back on: the radio back on first, then the system: exactly what was on
    b.sync.request(1, Some(4), r#"{"/carriers/0/rf_on":true}"#, true, None, b.now, &mut b.net).unwrap();
    b.sync.request(1, Some(5), r#"{"/system/rf_on":true}"#, true, None, b.now, &mut b.net).unwrap();
    b.forward();
    b.publish();
    assert!(b.sync.st.system.rf_on && b.sync.st.carriers[0].rf_on);
    let ok: Vec<_> = b.net.results.iter().filter(|(_, r)| r.contains(r#""ok":true"#)).collect();
    assert_eq!(ok.len(), 4, "{:?}", b.net.results);
    // the panel's hold (the M4 sends the plain type 8 packet): every client hears it
    let (bytes, n) = wire::encode_rf(&wire::Rf { target: wire::RF_SYSTEM, on: false });
    assert!(b.m7.receive(&bytes[..n]));
    b.publish();
    assert!(!b.sync.st.system.rf_on);
    assert!(b.net.changed.iter().any(|(_, m)| m.contains(r#""/system/rf_on":false"#)));
}
