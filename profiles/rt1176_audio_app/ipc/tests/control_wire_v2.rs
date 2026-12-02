// SPDX-License-Identifier: AGPL-3.0-or-later
//! Wire v2 between the M7 and the M4 (`docs/control/VISIONCB_HTTP_API.md` Q8, Q10): sequenced
//! requests, the M7's per-request answers, its checks, the meters, and an answer reaching the
//! API client that asked (through `rack_control_api.rs` and `rack_sync`).
#[path = "../../../common/rack_control_wire.rs"]
mod wire;
#[path = "../../../common/rack_control_api.rs"]
mod api;

use osrf_app_audio_link::RackCommand;
use osrf_control::apply::{Applied, Code};
use osrf_control::rack_sync::{self, sim::SimRack, Clients, Settled, Submitted, Sync};
use osrf_control::State;
use osrf_mix_layout::{Layout, Mix, Width as MixWidth};
use osrf_panel::rack::{View, Width};
use wire::refusal;

fn state() -> wire::State {
    let mut view = View::empty();
    view.mixes.push(Width::Stereo).unwrap();
    view.mix_ids[0] = 1;
    let mut entries = osrf_mix_layout::Entries::new();
    entries.push(Mix { id: 0, width: MixWidth::Stereo, active: true }).unwrap();
    let mut meters = [0u8; 32];
    meters[0] = 201;
    meters[1] = 7;
    let mut replies = heapless::Vec::new();
    replies.push(wire::Reply { seq: 0xBEEF, code: refusal::QUEUE_FULL }).unwrap();
    replies.push(wire::Reply { seq: 3, code: refusal::ACCEPTED }).unwrap();
    wire::State {
        view,
        khz: 471_552,
        layout: osrf_app_audio_link::layout::Snapshot { revision: 9, layout: Layout { mode: 0, entries } },
        definitions: [None; 16],
        result: None,
        meters,
        replies,
        pick: Some([0x1234_5678, 471_750]),
        mix_peaks: Some(core::array::from_fn(|k| (0x7F_FFFF - k as u32, 0x12_3456 + k as u32))),
        rf: wire::RfState::ON,
    }
}

#[test]
fn state_v2_carries_meters_and_answers() {
    let s = state();
    let mut b = wire::encode_state(&s).unwrap();
    assert_eq!(&b[..4], b"RCS4");
    let r = wire::decode_state(&b[..wire::STATE_BYTES]).unwrap();
    assert_eq!(r.meters, s.meters);
    assert_eq!(r.replies, s.replies);
    assert_eq!(r.pick, s.pick);
    assert_eq!(r.mix_peaks, s.mix_peaks);
    let mut none = state();
    none.pick = None;
    none.mix_peaks = None;
    let nb = wire::encode_state(&none).unwrap();
    let nr = wire::decode_state(&nb[..wire::STATE_BYTES]).unwrap();
    assert_eq!((nr.pick, nr.mix_peaks), (None, None));
    // a v3 packet (or anything else) is not read as v4
    b[3] = b'3';
    assert!(wire::decode_state(&b[..wire::STATE_BYTES]).is_none());
    b[3] = b'4';
    assert!(wire::decode_state(&b[..wire::STATE_BYTES]).is_some());
    let mix_at = wire::STATE_BYTES - 2 - wire::MIX_STRIPS * 6;
    let pick_at = mix_at - 9;
    // more answers than the packet holds
    let at = pick_at - 1 - wire::MAX_REPLIES * 3;
    b[at] = wire::MAX_REPLIES as u8 + 1;
    assert!(wire::decode_state(&b[..wire::STATE_BYTES]).is_none());
    b[at] = s.replies.len() as u8;
    // a pick flag other than 0 or 1
    b[pick_at] = 2;
    assert!(wire::decode_state(&b[..wire::STATE_BYTES]).is_none());
    b[pick_at] = 1;
    // a mix-peak flag other than 0 or 1
    b[mix_at] = 2;
    assert!(wire::decode_state(&b[..wire::STATE_BYTES]).is_none());
    b[mix_at] = 1;
    assert!(wire::decode_state(&b[..wire::STATE_BYTES]).is_some());
    assert!(wire::STATE_BYTES <= wire::BYTES);
}

#[test]
fn sequenced_requests_round_trip() {
    let c = RackCommand::MixSettings { mix: 1, left: 0, right: 1, gain: -60, mute: true };
    let (b, n) = wire::encode_sequenced(513, &wire::Sequenced::Command(c));
    assert_eq!(wire::decode_sequenced(&b[..n]), Some((513, Some(wire::Sequenced::Command(c)))));
    // v1 readers do not take it for a command
    assert!(wire::decode_command(&b[..n]).is_none());
    let net = wire::NetSetting { dhcp: false, ip: [192, 168, 0, 155], prefix: 24, gateway: [192, 168, 0, 2], dns: [192, 168, 0, 2], off: false };
    let (b, n) = wire::encode_sequenced(7, &wire::Sequenced::Net(net));
    assert_eq!(wire::decode_sequenced(&b[..n]), Some((7, Some(wire::Sequenced::Net(net)))));
    let (b, n) = wire::encode_sequenced(8, &wire::Sequenced::Net(wire::NetSetting::DHCP));
    assert_eq!(wire::decode_sequenced(&b[..n]), Some((8, Some(wire::Sequenced::Net(wire::NetSetting::DHCP)))));
    // unusable settings and garbage still answer by their number
    let bad = wire::NetSetting { dhcp: false, ip: [192, 168, 0, 255], prefix: 24, gateway: [0; 4], dns: [0; 4], off: false };
    let (b, n) = wire::encode_sequenced(9, &wire::Sequenced::Net(bad));
    assert_eq!(wire::decode_sequenced(&b[..n]), Some((9, None)));
    assert_eq!(wire::decode_sequenced(&[3, 10, 0, 99]), Some((10, None)));
    // networking off, a name server, a setting stored before either (10 bytes), the system record
    let off = wire::NetSetting { off: true, ..wire::NetSetting::DHCP };
    let (b, n) = wire::encode_sequenced(12, &wire::Sequenced::Net(off));
    assert_eq!(wire::decode_sequenced(&b[..n]), Some((12, Some(wire::Sequenced::Net(off)))));
    assert_eq!(wire::NetSetting::decode(&net.encode()[..10]), Some(wire::NetSetting { dns: [0; 4], ..net }));
    assert_eq!(wire::NetSetting::decode(&wire::NetSetting { off: true, ..net }.encode()), None);
    let rec = [0x5A; wire::SYSTEM_BYTES];
    let (b, n) = wire::encode_sequenced(13, &wire::Sequenced::System(rec));
    assert_eq!(wire::decode_sequenced(&b[..n]), Some((13, Some(wire::Sequenced::System(rec)))));
    assert_eq!(wire::decode_sequenced(&b[..n - 1]), Some((13, None)));
    // a channel pick and a typed tune
    for t in [
        wire::Tune { khz: 471_750, pick: Some([0xDEAD_BEEF, 471_750]) },
        wire::Tune { khz: 500_001, pick: None },
    ] {
        let (b, n) = wire::encode_tune(&t);
        assert_eq!(n, 14);
        assert_eq!(wire::decode_tune(&b[..n]), Some(t));
        assert!(wire::decode_command(&b[..n]).is_none());
        let (b, n) = wire::encode_sequenced(11, &wire::Sequenced::Tune(t));
        assert_eq!(wire::decode_sequenced(&b[..n]), Some((11, Some(wire::Sequenced::Tune(t)))));
    }
    let (mut b, n) = wire::encode_tune(&wire::Tune { khz: 471_750, pick: None });
    b[7] = 1; // pick words without the flag
    assert_eq!(wire::decode_tune(&b[..n]), None);
    assert_eq!(wire::decode_tune(&b[..13]), None);
    assert_eq!(wire::decode_sequenced(&[1, 2, 3, 4]), None);
}

#[test]
fn the_m7_checks_name_their_reason() {
    use refusal::*;
    let ctx = wire::Context { busy: false, positions: 2, channels: Some(2), on_air: 0b11 };
    let settings = |mix, left, gain| RackCommand::MixSettings { mix, left, right: left, gain, mute: false };
    assert_eq!(wire::check(&settings(1, 1, 0), &ctx), ACCEPTED);
    assert_eq!(wire::check(&settings(1, 255, 0), &ctx), ACCEPTED);
    assert_eq!(wire::check(&settings(2, 1, 0), &ctx), NOT_ON_AIR);
    assert_eq!(wire::check(&settings(0, 2, 0), &ctx), NO_SUCH_INPUT);
    assert_eq!(wire::check(&settings(0, 0, 101), &ctx), GAIN_RANGE);
    assert_eq!(wire::check(&settings(0, 0, 0), &wire::Context { busy: true, ..ctx }), LAYOUT_BUSY);
    let name = |id, s: &[u8; 8]| RackCommand::MixName { id, name: *s };
    assert_eq!(wire::check(&name(1, b"Vox     "), &ctx), ACCEPTED);
    assert_eq!(wire::check(&name(2, b"Vox     "), &ctx), NOT_ON_AIR);
    assert_eq!(wire::check(&name(0, b"        "), &ctx), NAME_EMPTY);
    assert_eq!(wire::check(&name(0, b"Keys_L  "), &ctx), NAME_BAD_CHAR);
    assert_eq!(wire::check(&RackCommand::Retune { khz: 471_552 }, &ctx), ACCEPTED);
    assert_eq!(wire::check(&RackCommand::Retune { khz: 470_000 }, &ctx), FREQUENCY_RANGE);
    assert_eq!(wire::check(&RackCommand::Retune { khz: 607_999 }, &ctx), FREQUENCY_RANGE);
}

#[test]
fn level_codes_match_the_api_formula() {
    // code = round(2 (dBFS + 127.5)), dBFS of a 24-bit peak
    for peak in (1..0x7F_FFFFu32).step_by(997).chain([1, 2, 3, 0x40_0000, 0x7F_FFFF, 0xFF_FFFF]) {
        let dbfs = 20.0 * ((peak.min(0x7F_FFFF) as f64) / 8_388_608.0).log10();
        let want = (2.0 * (dbfs + 127.5)).round().clamp(0.0, 255.0) as i32;
        let got = wire::level_code(peak) as i32;
        assert!((got - want).abs() <= 1, "peak {peak}: {got} vs {want}");
    }
    assert_eq!(wire::level_code(0), 0);
    assert_eq!(wire::level_code(0x7F_FFFF), 255);
}

#[derive(Default)]
struct Results(Vec<(u32, String)>);
impl Clients for Results {
    fn changed(&mut self, _: &State, _: &Applied, _: u32) {}
    fn settled(&mut self, st: &State, client: u32, id: Option<u32>, outcome: Settled<'_>) {
        let mut s = String::new();
        rack_sync::write_settled(st, id, outcome, &mut s).unwrap();
        self.0.push((client, s));
    }
}

/// An API request refused by the M7 reaches its client with the M7's reason, at once, not as
/// `not_applied` at its deadline.
#[test]
fn a_refusal_reaches_the_client_with_the_m7s_reason() {
    let rack = SimRack::launch();
    let mut sync = Sync::new(rack_sync::rack_state(0));
    let mut out = Results::default();
    sync.observe(rack.snapshot(), &mut out);
    let mut sent = api::Outstanding::new();
    let r = sync.request(5, Some(1), r#"{"/mixes/0/name":"Vox"}"#, false, None, 0, &mut out).unwrap();
    assert_eq!(r, Submitted::Pending);
    let req = sync.next_request().unwrap();
    let (b, n) = sent.packet(api::Sent::Request(req), 0).unwrap();
    // the M7: a layout change is pending there
    let (seq, body) = wire::decode_sequenced(&b[..n]).unwrap();
    let Some(wire::Sequenced::Command(c)) = body else { panic!() };
    let ctx = wire::Context { busy: true, positions: 2, channels: Some(2), on_air: 0b11 };
    let replies = [wire::Reply { seq, code: wire::check(&c, &ctx) }];
    // the M4: the answer settles the request
    sent.answers(&replies, &mut |s, code| {
        let api::Sent::Request(r) = s else { panic!() };
        let e = api::refusal_error(code, &r).unwrap();
        assert_eq!(e.code, Code::Busy);
        sync.refused(&r, &e, &mut out);
    });
    assert_eq!(sent.len(), 0);
    assert_eq!(out.0.len(), 1);
    assert_eq!(out.0[0].0, 5);
    assert!(out.0[0].1.contains("\"ok\":false") && out.0[0].1.contains("applying a mix layout change"), "{}", out.0[0].1);
    // an answer seen again (the next state packet repeats it) settles nothing more
    sent.answers(&replies, &mut |_, _| panic!("answered twice"));
}

#[test]
fn a_preset_request_round_trips() {
    let mut op = wire::PresetOp { slot: 3, len: 321, record: [0; wire::PRESET_BYTES] };
    for (i, b) in op.record[..321].iter_mut().enumerate() {
        *b = i as u8;
    }
    let (b, n) = wire::encode_sequenced(42, &wire::Sequenced::Preset(op));
    assert_eq!(n, 3 + 4 + 321);
    assert_eq!(wire::decode_sequenced(&b[..n]), Some((42, Some(wire::Sequenced::Preset(op)))));
    let del = wire::PresetOp { slot: 5, len: 0, record: [0; wire::PRESET_BYTES] };
    let (b, n) = wire::encode_sequenced(43, &wire::Sequenced::Preset(del));
    assert_eq!(wire::decode_sequenced(&b[..n]), Some((43, Some(wire::Sequenced::Preset(del)))));
    // a length past what was sent: answered by its number, not taken
    let (mut b, n) = wire::encode_sequenced(44, &wire::Sequenced::Preset(op));
    b[5..7].copy_from_slice(&400u16.to_le_bytes());
    assert_eq!(wire::decode_sequenced(&b[..n]), Some((44, None)));
    // the largest record fits a mailbox packet
    assert!(3 + 4 + wire::PRESET_BYTES <= wire::BYTES);
}

#[test]
fn rf_switch_requests_and_state_round_trip() {
    for r in [wire::Rf { target: 0, on: false }, wire::Rf { target: 1, on: true }, wire::Rf { target: wire::RF_SYSTEM, on: false }] {
        let (b, n) = wire::encode_rf(&r);
        assert_eq!(n, 3);
        assert_eq!(wire::decode_rf(&b[..n]), Some(r));
        let (b, n) = wire::encode_sequenced(9, &wire::Sequenced::Rf(r));
        assert_eq!(wire::decode_sequenced(&b[..n]), Some((9, Some(wire::Sequenced::Rf(r)))));
    }
    // an on/off byte other than 0 or 1, a wrong length
    assert_eq!(wire::decode_rf(&[8, 0, 2]), None);
    assert_eq!(wire::decode_rf(&[8, 0]), None);
    // every combination of the switches survives the state packet; a stray bit is refused
    for bits in 0u8..32 {
        let rf = wire::RfState::decode(bits).unwrap();
        assert_eq!(rf.encode(), bits);
        let mut s = state();
        s.rf = rf;
        let b = wire::encode_state(&s).unwrap();
        assert_eq!(wire::decode_state(&b[..wire::STATE_BYTES]).unwrap().rf, rf);
    }
    let mut b = wire::encode_state(&state()).unwrap();
    b[wire::STATE_BYTES - 1] = 0x20;
    assert!(wire::decode_state(&b[..wire::STATE_BYTES]).is_none());
}
