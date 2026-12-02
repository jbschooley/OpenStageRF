// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mix names on the host (`osrf_audio::control`, labels format 3: 8 characters of 6 bits, 2026-10-15): a rack's
//! [`TxPump`] with in-band control on the simulator's stream PHY and packs ([`RxRadio`] and
//! [`RxAudio`], the plain `step` path) for every carrier layout of the shared table this build
//! can plan with `standard`.  Every pack must come to show every mix's name (the mix menu lists
//! them all), and the time from keying to the last name is measured for packs switched on at
//! many points of the labels interval, with and without a lost block in the labels window.
//! Block-period ticks: one tick is one 333 us block.

extern crate std;
use super::*;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use osrf_codec::fx::SubbandAdpcmFx;
use osrf_link_mode::{Codec, Width, STANDARD};
use osrf_phy_api::block_on;
use osrf_phy_api::sim::{shapes, Air, Impairments, SimPhy};
use std::boxed::Box;
use std::vec::Vec;

const KEY: [u8; KEY_LEN] = [0x3Cu8; KEY_LEN];
const SALT: u32 = 0x0BAD_CAFE;
/// Names of every length 1..=8 and every kind of character of the set (both cases, digits, `-`).
const NAMES: [&str; control::MAX_LABELS] = ["Vox", "G", "Keys-L", "keys R", "Drummer1", "Bass DI", "CLICK 2", "Talkback"];

struct Silence;
impl osrf_audio::io::MixFeed for Silence {
    type Error = ();
    async fn read_mixes(&mut self, out: &mut [MixBlock]) -> Result<(), ()> {
        out.fill(MixBlock::SILENCE);
        Ok(())
    }
}

struct Discard;
impl osrf_audio::io::AudioSink for Discard {
    type Error = ();
    async fn write_block(&mut self, _: &MixBlock) -> Result<(), ()> {
        Ok(())
    }
}

fn codec(w: Width) -> SubbandAdpcmFx {
    let Codec::Subband(c) = STANDARD.codec(w) else { unreachable!("standard is sub-band") };
    SubbandAdpcmFx::new(*c)
}

/// One pack to run: the mix it plays, the tick it is switched on (hears nothing before), and
/// whether it loses one block of the first labels window after it keys (a retry).
#[derive(Clone, Copy)]
struct PackSpec {
    mix: usize,
    join: u32,
    lose_one: bool,
}

/// What a pack did.
#[derive(Debug)]
struct PackRun {
    keyed_at: Option<u32>,
    /// The tick every mix's name was shown.
    named_at: Option<u32>,
    shown: Vec<std::string::String>,
}

/// Run the rack on `layout` with `standard` and the packs `specs` for `ticks`, each pack on its
/// own branch with `imp`.  `None` if this build cannot plan the layout (a ~2 Mb/s layout
/// without `osrf-audio`'s `air-2m`).
fn run(layout: &'static [Width], ticks: u32, imp: Impairments, specs: &[PackSpec]) -> Option<Vec<PackRun>> {
    let plan = BlockPlan::new(&STANDARD, layout).ok()?;
    let n = layout.len();
    // the 1 Mb/s carrier's 38-byte block, or the PROVISIONAL ~2 Mb/s carrier's 79
    let (shape, payload) = if plan.total_bits < 39 * 8 { (shapes::STREAM_1, 39) } else { (shapes::STREAM_2M, 79) };
    let air = Air::new(shape);
    let mut rack_phy: SimPhy = air.transmitter();
    let mut pump = TxPump::new(plan, &KEY, SALT, FrameLayout::bare(payload), &NAMES[..n], StreamKind::ChaCha20Poly1305);
    assert!(pump.set_in_band_control(payload));
    let mut encs: Vec<SubbandAdpcmFx> = layout.iter().map(|&w| codec(w)).collect();
    let sched = control::labels_bits(n);
    struct P<'a> {
        spec: PackSpec,
        phy: SimPhy,
        radio: RxRadio<'a, NoopRawMutex>,
        audio: RxAudio<'a, NoopRawMutex>,
        dec: SubbandAdpcmFx,
        keyed_at: Option<u32>,
        named_at: Option<u32>,
        lost: bool,
    }
    let mut packs: Vec<P> = specs
        .iter()
        .enumerate()
        .map(|(k, &spec)| {
            let chan: &'static BlockChannel<NoopRawMutex> = Box::leak(Box::new(Channel::new()));
            let mut audio = RxAudio::new(plan, spec.mix, Listen::Stereo, 2, chan.receiver());
            audio.set_in_band_control(payload);
            audio.hold_until_keyed();
            P {
                spec,
                phy: air.receiver(imp, 11 + 1000 * k as u64),
                radio: RxRadio::new(FrameLayout::bare(payload), 0, chan.sender()),
                audio,
                dec: codec(layout[spec.mix]),
                keyed_at: None,
                named_at: None,
                lost: false,
            }
        })
        .collect();
    let keys = OneKey(KEY);
    let mut buf = [0u8; 128];
    for tick in 0..ticks {
        let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| e as &mut dyn Encoder).collect();
        block_on(pump.step(&mut rack_phy, &mut Silence, &mut er)).unwrap();
        for p in packs.iter_mut() {
            let off = tick < p.spec.join;
            // one block of the first labels window after keying (its sixth bit) goes missing
            let lose = p.spec.lose_one && !p.lost && p.keyed_at.is_some() && sched.bit(tick) == Some(5);
            if off || lose {
                p.lost |= lose;
                while block_on(p.phy.rx(&mut buf)).is_ok() {}
            } else {
                loop {
                    match block_on(p.radio.step(&mut p.phy)) {
                        Ok(()) => {}
                        Err(PhyError::Timeout) => break,
                        Err(e) => panic!("{e:?}"),
                    }
                }
            }
            p.phy.tick();
            match block_on(p.audio.step(&mut Discard, &mut p.dec as &mut dyn Decoder, &keys)).unwrap() {
                Some(ControlEvent::Keyed { .. }) => {
                    p.keyed_at.get_or_insert(tick);
                }
                Some(ControlEvent::Unsupported { profile }) => panic!("profile {profile:#06x} unsupported"),
                _ => {}
            }
            if p.named_at.is_none() && p.audio.labels().is_some_and(|l| (0..n).all(|m| l.label(m) == NAMES[m])) {
                p.named_at = Some(tick);
            }
        }
    }
    Some(
        packs
            .iter()
            .map(|p| PackRun {
                keyed_at: p.keyed_at,
                named_at: p.named_at,
                shown: (0..control::MAX_LABELS)
                    .map(|m| p.audio.labels().map_or("", |l| l.label(m)).into())
                    .collect(),
            })
            .collect(),
    )
}

/// The last period of the first labels window that begins at or after `from`.
fn window_end_after(n: usize, from: u32) -> u32 {
    let s = control::labels_bits(n);
    let start = (from..).find(|&p| s.bit(p) == Some(0)).unwrap();
    (start..).find(|&p| s.bit(p) == Some(s.len_bits - 1)).unwrap()
}

/// One row of the layout table for each mix count, the first in id order: the labels block
/// depends on the count alone (`control::labels_bits`), not on the widths, so the 113 rows
/// (`docs/link/layouts_any.md`) need not each run.
fn a_row_per_mix_count() -> Vec<&'static [Width]> {
    let mut out: Vec<&'static [Width]> = Vec::new();
    for &(_, layout) in osrf_link_mode::layouts::REGISTRY.iter() {
        if !out.iter().any(|l| l.len() == layout.len()) {
            out.push(layout);
        }
    }
    out
}

#[test]
fn every_pack_shows_every_mixs_name_on_every_layout() {
    let mut runs = 0;
    for layout in a_row_per_mix_count() {
        let n = layout.len();
        let specs: Vec<PackSpec> = (0..n).map(|mix| PackSpec { mix, join: 0, lose_one: false }).collect();
        let Some(packs) = run(layout, 3000, Impairments::CLEAN, &specs) else { continue };
        runs += 1;
        for (mix, p) in packs.iter().enumerate() {
            for (m, s) in p.shown.iter().enumerate() {
                assert_eq!(s, if m < n { NAMES[m] } else { "" }, "{n} mixes: pack {mix} shows {s:?} for mix {m}");
            }
            // keyed at the first beacon window's end (period 143), every name at the end of the
            // labels window that starts right after it
            assert_eq!(p.keyed_at, Some(143));
            assert_eq!(p.named_at, Some(window_end_after(n, 143)), "{n} mixes, pack {mix}");
        }
        std::eprintln!("{n} mixes: keyed at 143, every name at {}", packs[0].named_at.unwrap());
    }
    assert!(runs >= 4, "every 1 Mb/s layout runs");
}

/// Keying to every name, in ms, for packs switched on all over two labels intervals: (mean,
/// max).
fn time_to_names(layout: &'static [Width], lose_one: bool, imp: Impairments) -> Option<(f64, f64, Vec<u32>)> {
    let n = layout.len();
    let interval = control::labels_bits(n).interval;
    // switched on every 47 periods over two intervals and a bit (47 is prime to 300)
    let specs: Vec<PackSpec> =
        (0..(2 * interval + 300) / 47).map(|k| PackSpec { mix: k as usize % n, join: 600 + 47 * k, lose_one }).collect();
    // (with random loss a window comes whole only so often: room for many more)
    let tail = if imp.loss > 0.0 { 30_000 } else { 3000 };
    let packs = run(layout, 600 + 3 * interval + tail, imp, &specs)?;
    let d: Vec<u32> = packs
        .iter()
        .map(|p| {
            let (Some(k), Some(t)) = (p.keyed_at, p.named_at) else { panic!("{n} mixes, lose_one {lose_one}: {p:?}") };
            assert!(t >= k);
            t - k
        })
        .collect();
    let ms = |x: f64| x / 3.0;
    let mean = ms(d.iter().sum::<u32>() as f64 / d.len() as f64);
    let max = ms(*d.iter().max().unwrap() as f64);
    Some((mean, max, d))
}

#[test]
fn names_follow_keying_within_a_labels_interval() {
    for layout in a_row_per_mix_count() {
        let n = layout.len();
        let s = control::labels_bits(n);
        // the window's own span: its first free period to its last bit
        let span = control::labels_cycles(n) * 300 - 300 + (s.len_bits - (control::labels_cycles(n) - 1) * control::FREE_BITS_PER_CYCLE);
        let Some((mean, max, d)) = time_to_names(layout, false, Impairments::CLEAN) else { continue };
        // keyed at a beacon window's end: the names come within the next labels window that
        // starts in the same cycle or later
        assert!(d.iter().all(|&x| x <= s.interval - 300 + span + 1), "{n} mixes: {d:?}");
        let Some((lmean, lmax, ld)) = time_to_names(layout, true, Impairments::CLEAN) else { continue };
        // one lost block: that copy is lost, the next window brings them
        assert!(ld.iter().all(|&x| x <= 2 * s.interval - 300 + span + 1), "{n} mixes, one loss: {ld:?}");
        let Some((rmean, rmax, _)) = time_to_names(layout, false, Impairments { loss: 0.002, ..Impairments::CLEAN }) else { continue };
        std::eprintln!(
            "{n} mixes ({} bytes, every {} ms): keying -> every name mean {mean:.0} ms, max {max:.0}; one lost block in the window: mean {lmean:.0}, max {lmax:.0}; 0.2 % random loss: mean {rmean:.0}, max {rmax:.0} ({} packs)",
            control::labels_len(n),
            s.interval / 3,
            d.len()
        );
    }
}


/// The control API's mix names on air (2026-10-15): names set over the API
/// (`/mixes/{m}/name`, through `osrf_control::proto::apply_changes` as REST and the WebSocket
/// do) reach a rack's pump by carrier position ([`osrf_control::State::air_labels`] ->
/// [`TxPump::set_label`], what `RackCommand::Label` does on the rack) and a pack shows them
/// (`osrf_ui::audio::AudioStatus::label`, filled as `apps/audio_link` fills it).  The pump
/// starts on the profile's names (`[audio] labels`), so the API's take over from the next labels
/// window.  A position without a mix goes out with no name and the pack shows `Mix N`.
#[test]
fn api_names_reach_the_packs_screen() {
    use osrf_control::proto::apply_changes;
    use osrf_link_mode::{DUAL_STEREO, QUAD_MONO};
    let mut st = osrf_control::State::new();
    st.carriers[0].radio = Some(osrf_control::si4463_radio());
    st.carriers[1].radio = Some(osrf_control::si4463_radio());
    // (layout, the placement change it needs, the names set, what the packs then show)
    let cases: [(&'static [Width], &str, &str, &[&str]); 2] = [
        (&DUAL_STEREO, "", r#"{"/mixes/0/name":"In-ear 2","/mixes/1/name":"  keys "}"#, &["In-ear 2", "keys"]),
        (
            &QUAD_MONO,
            r#"{"/carriers/0/layout":["mono","mono","mono","mono"],"/carriers/0/mixes":[5,null,0,4]}"#,
            r#"{"/mixes/5/name":"Bass-DI","/mixes/4/name":"Click","/mixes/0/name":"VOX lead"}"#,
            &["Bass-DI", "Mix 2", "VOX lead", "Click"],
        ),
    ];
    for (layout, placement, names, want) in cases {
        if !placement.is_empty() {
            apply_changes(&mut st, placement, true, None).unwrap();
        }
        apply_changes(&mut st, names, false, None).unwrap();
        // the rule refuses here what the air could not carry, and nothing changes
        let rev = st.rev;
        let e = apply_changes(&mut st, r#"{"/mixes/0/name":"Lead vocal"}"#, false, None).unwrap_err();
        assert_eq!((e.code, e.message), (osrf_control::apply::Code::Range, "a mix name has at most 8 characters"));
        let e = apply_changes(&mut st, r#"{"/mixes/0/name":"Keys_L"}"#, false, None).unwrap_err();
        assert_eq!(
            (e.code, e.message),
            (osrf_control::apply::Code::Range, "a mix name takes only letters A-Z and a-z, digits 0-9, space and -")
        );
        assert_eq!(st.rev, rev);
        let air = st.air_labels(0);
        assert_eq!(air.len(), layout.len());

        let n = layout.len();
        let plan = BlockPlan::new(&STANDARD, layout).unwrap();
        let payload = 39;
        let air_link = Air::new(shapes::STREAM_1);
        let mut rack_phy: SimPhy = air_link.transmitter();
        let boot: Vec<&str> = (0..n).map(|m| ["Mix A", "Mix B", "Mix C", "Mix D"][m]).collect();
        let mut pump = TxPump::new(plan, &KEY, SALT, FrameLayout::bare(payload), &boot, StreamKind::ChaCha20Poly1305);
        assert!(pump.set_in_band_control(payload));
        let mut encs: Vec<SubbandAdpcmFx> = layout.iter().map(|&w| codec(w)).collect();
        let chan: &'static BlockChannel<NoopRawMutex> = Box::leak(Box::new(Channel::new()));
        let mut audio = RxAudio::new(plan, 0, Listen::Stereo, 2, chan.receiver());
        audio.set_in_band_control(payload);
        audio.hold_until_keyed();
        let mut phy = air_link.receiver(Impairments::CLEAN, 5);
        let mut radio = RxRadio::new(FrameLayout::bare(payload), 0, chan.sender());
        let mut dec = codec(layout[0]);
        let keys = OneKey(KEY);
        let shown = |audio: &RxAudio<'_, NoopRawMutex>| -> Vec<std::string::String> {
            // as apps/audio_link fills the pack UI's snapshot from the labels block
            let mut a = osrf_ui::audio::AudioStatus { keyed: true, layout: osrf_link_mode::layouts::id(layout).unwrap(), ..Default::default() };
            if let Some(l) = audio.labels() {
                for (dst, src) in a.labels.iter_mut().zip(l.labels.iter()) {
                    *dst = *src;
                }
            }
            (0..n as u8)
                .map(|m| {
                    let mut s: heapless::String<16> = heapless::String::new();
                    a.label(m, &mut s);
                    s.as_str().into()
                })
                .collect()
        };
        let mut renamed_at = None;
        let mut named_at = None;
        for tick in 0..6000u32 {
            if tick == 3000 {
                // the API's names to the pump, by position
                assert_eq!(shown(&audio), boot, "{n} mixes: the profile's names before");
                for (p, name) in st.air_labels(0).iter().enumerate() {
                    pump.set_label(p, name).unwrap();
                }
                renamed_at = Some(tick);
            }
            let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| e as &mut dyn Encoder).collect();
            block_on(pump.step(&mut rack_phy, &mut Silence, &mut er)).unwrap();
            loop {
                match block_on(radio.step(&mut phy)) {
                    Ok(()) => {}
                    Err(PhyError::Timeout) => break,
                    Err(e) => panic!("{e:?}"),
                }
            }
            phy.tick();
            block_on(audio.step(&mut Discard, &mut dec as &mut dyn Decoder, &keys)).unwrap();
            if renamed_at.is_some() && named_at.is_none() && shown(&audio) == want {
                named_at = Some(tick);
            }
        }
        let (r, t) = (renamed_at.unwrap(), named_at.expect("the API's names shown"));
        // within the labels window after the rename: one labels interval and its span
        assert!(t - r <= 2 * control::labels_bits(n).interval, "{n} mixes: {} periods", t - r);
        assert_eq!(shown(&audio), want);
        std::eprintln!("{n} mixes: API names {want:?} on the pack's screen {} ms after the rename", (t - r) / 3);
    }
}

/// Mix ids on air (labels format 4, 2026-10-16): a pack follows the mix its user picked, by the
/// rack's mix id, when the operator reorders the mixes or changes the layout; a mix gone from the
/// carrier leaves it playing its position with a hint, never retuning.  The rack's feed tells the
/// mixes apart by level (the mix with id `k` is a constant `LEVEL × k`, as `sim_switch` tells
/// mixes apart), so the pack's output says which mix it plays.
mod mix_ids {
    use super::*;
    use osrf_link_mode::{DUAL_STEREO, QUAD_MONO};

    const LEVEL: i32 = 150_000;

    /// The rack's mixes by position: position `p` carries the mix with id `ids[p]`.
    struct ById(Vec<u8>);
    impl osrf_audio::io::MixFeed for ById {
        type Error = ();
        async fn read_mixes(&mut self, out: &mut [MixBlock]) -> Result<(), ()> {
            for (p, m) in out.iter_mut().enumerate() {
                let v = LEVEL * self.0.get(p).copied().unwrap_or(0) as i32;
                *m = MixBlock { left: [[v; osrf_codec::GROUP]; osrf_audio::GROUPS_PER_BLOCK], right: [[v; osrf_codec::GROUP]; osrf_audio::GROUPS_PER_BLOCK] };
            }
            Ok(())
        }
    }

    /// The pack's output level, a block at a time.
    struct Level(i32);
    impl osrf_audio::io::AudioSink for Level {
        type Error = ();
        async fn write_block(&mut self, b: &MixBlock) -> Result<(), ()> {
            self.0 = b.left[osrf_audio::GROUPS_PER_BLOCK - 1][osrf_codec::GROUP - 1];
            Ok(())
        }
    }

    struct Link {
        tick: u32,
        rack_phy: SimPhy,
        pump: TxPump,
        encs: Vec<SubbandAdpcmFx>,
        feed: ById,
        /// The rack's next placement, made with the announced layout switch.
        on_switch: Option<(Vec<&'static str>, Vec<u8>)>,
        phy: SimPhy,
        radio: RxRadio<'static, NoopRawMutex>,
        audio: RxAudio<'static, NoopRawMutex>,
        dec: SubbandAdpcmFx,
        out: Level,
        events: Vec<(u32, ControlEvent)>,
        ack_moves: bool,
    }

    impl Link {
        /// A rack on `layout` with mixes `names` / `ids` by position, and a pack that plays
        /// position `pick`.
        fn new(layout: &'static [Width], names: &[&str], ids: &[u8], pick: usize) -> Link {
            let plan = BlockPlan::new(&STANDARD, layout).unwrap();
            let air = Air::new(shapes::STREAM_1);
            let mut pump = TxPump::new(plan, &KEY, SALT, FrameLayout::bare(39), names, StreamKind::ChaCha20Poly1305);
            assert!(pump.set_in_band_control(39));
            for (p, &id) in ids.iter().enumerate() {
                assert!(pump.set_mix_id(p, id));
            }
            let chan: &'static BlockChannel<NoopRawMutex> = Box::leak(Box::new(Channel::new()));
            let mut audio = RxAudio::new(plan, pick, Listen::Stereo, 2, chan.receiver());
            audio.set_in_band_control(39);
            audio.hold_until_keyed();
            Link {
                tick: 0,
                rack_phy: air.transmitter(),
                pump,
                encs: layout.iter().map(|&w| codec(w)).collect(),
                feed: ById(ids.to_vec()),
                on_switch: None,
                phy: air.receiver(Impairments::CLEAN, 21),
                radio: RxRadio::new(FrameLayout::bare(39), 0, chan.sender()),
                audio,
                dec: codec(layout[pick]),
                out: Level(0),
                events: Vec::new(),
                ack_moves: true,
            }
        }
        /// The operator places mixes `names` / `ids` by position (the API's `air_labels` /
        /// `air_ids` to the pump, the feed moved with them in the same step).
        fn place(&mut self, names: &[&str], ids: &[u8]) {
            for p in 0..names.len() {
                self.pump.set_label(p, names[p]).unwrap();
                assert!(self.pump.set_mix_id(p, ids[p]));
            }
            self.feed.0 = ids.to_vec();
        }
        fn step(&mut self) {
            if self.pump.switch_due() {
                let sw = self.pump.apply_switch().unwrap();
                let p = sw.plan.unwrap();
                self.encs = p.layout.iter().map(|&w| codec(w)).collect();
                let (names, ids) = self.on_switch.take().unwrap();
                self.place(&names, &ids);
            }
            let mut er: Vec<&mut dyn Encoder> = self.encs.iter_mut().map(|e| e as &mut dyn Encoder).collect();
            block_on(self.pump.step(&mut self.rack_phy, &mut self.feed, &mut er)).unwrap();
            loop {
                match block_on(self.radio.step(&mut self.phy)) {
                    Ok(()) => {}
                    Err(PhyError::Timeout) => break,
                    Err(e) => panic!("{e:?}"),
                }
            }
            self.phy.tick();
            let decoded = self.audio.stats.decoded;
            let ev = block_on(self.audio.step(&mut self.out, &mut self.dec as &mut dyn Decoder, &OneKey(KEY))).unwrap();
            if let Some(ev) = ev {
                self.events.push((self.tick, ev));
                match ev {
                    ControlEvent::PlanChanged { profile, generation } => {
                        let plan = plan_for(profile, generation).unwrap();
                        self.audio.replan(plan);
                        self.dec = codec(plan.layout[self.audio.mix()]);
                    }
                    // as `apps/audio_link`: a decoder for the new position's width
                    ControlEvent::MixMoved { from, to, .. } => {
                        if self.audio.plan().layout[from] != self.audio.plan().layout[to] {
                            assert_eq!(self.audio.stats.decoded, decoded, "decoded with the old-width decoder");
                            assert!(self.audio.receiver().blocked());
                        }
                        if self.ack_moves {
                            self.dec = codec(self.audio.plan().layout[to]);
                            self.audio.mix_decoder_ready();
                        }
                    }
                    _ => {}
                }
            }
            self.tick += 1;
        }
        fn run_to(&mut self, t: u32) {
            while self.tick < t {
                self.step();
            }
        }
        /// Inspect every block, not just the eventual output. After a generation boundary,
        /// decoding must wait for a current verified mapping to the user's ID. The existing
        /// fixed output-loss envelope may still finish the previous (correct) mix.
        fn check_transition(&mut self, until: u32, id: u8) {
            while self.tick < until {
                let decoded = self.audio.stats.decoded;
                self.step();
                if self.audio.stats.decoded != decoded && self.pump.plan().generation == self.audio.plan().generation {
                    assert!(!self.audio.awaiting_mix(), "decoded while identity unresolved at {}", self.tick);
                    assert_eq!(self.pump.labels().id(self.audio.mix()), id, "decoded another mix at {}", self.tick);
                }
                if self.audio.awaiting_mix() {
                    assert!(self.audio.receiver().blocked());
                    assert!(!self.audio.receiver().can_speculate(), "streaming bypassed the identity guard");
                }
            }
        }
        /// The id of the mix the pack's output is (by level), 0 for silence.
        fn hears(&self) -> i32 {
            (self.out.0 + LEVEL / 2).div_euclid(LEVEL)
        }
        fn moves(&self) -> Vec<(u32, usize, usize, u8)> {
            self.events
                .iter()
                .filter_map(|&(t, e)| match e {
                    ControlEvent::MixMoved { from, to, id } => Some((t, from, to, id)),
                    _ => None,
                })
                .collect()
        }
    }

    /// The gig pack follows stable mix id 1 (`follow::gig::MIX_ID`) on any rack: on the rack's
    /// default layout (ids 1, 2 on air) and on the 39-byte block it keys, unblocks and plays.
    #[test]
    fn the_gig_reference_plays_on_a_default_rack() {
        for ids in [&[1u8, 2][..], &[2u8, 1][..]] {
            let mut l = Link::new(&DUAL_STEREO, &["Mix A", "Mix B"], ids, 0);
            l.audio.set_mix_ref(crate::MixRef { id: 1, fingerprint: None, salt: None });
            l.run_to(6000);
            assert!(!l.audio.receiver().blocked(), "ids {ids:?}: still muted");
            assert_eq!(l.audio.mix_ref().id, 1);
            assert!(l.audio.stats.decoded > 5000, "ids {ids:?}: {} decoded", l.audio.stats.decoded);
            assert_eq!(l.hears(), 1, "ids {ids:?}");
        }
    }
    #[test]
    fn a_reorder_keeps_every_pack_on_its_mix() {
        for (layout, names, ids) in [
            (&DUAL_STEREO[..], &["Vox", "Keys"][..], &[1u8, 2][..]),
            (&QUAD_MONO[..], &["Vox", "Keys", "Bass", "Click"][..], &[1u8, 2, 3, 4][..]),
        ] {
            let n = layout.len();
            let interval = control::labels_bits(n).interval;
            for pick in 0..n {
                let mut l = Link::new(layout, names, ids, pick);
                l.run_to(3000);
                assert_eq!(l.audio.mix_ref().id, ids[pick], "{n} mixes: the id at the pick is adopted");
                assert_eq!(l.hears(), ids[pick] as i32, "{n} mixes, pick {pick}");
                // the operator reverses the order
                let rn: Vec<&str> = names.iter().rev().copied().collect();
                let ri: Vec<u8> = ids.iter().rev().copied().collect();
                let at = l.pump.period() + SWITCH_HOLD;
                l.on_switch = Some((rn, ri));
                l.pump.schedule_layout_switch(&STANDARD, layout, at).unwrap();
                l.check_transition(at + 2 * interval + 300, ids[pick]);
                let to = n - 1 - pick;
                let mv = l.moves();
                if to == pick {
                    assert!(mv.is_empty(), "{mv:?}");
                } else {
                    assert_eq!(mv.len(), 1, "{mv:?}");
                    let (t, from, got, id) = mv[0];
                    assert_eq!((from, got, id), (pick, to, ids[pick]));
                    // within the next labels window: one interval and its span
                    assert!(t >= at && t - at <= 2 * interval, "{n} mixes: {} periods", t - at);
                    std::eprintln!(
                        "{n} mixes, pick {pick}: reordered at {at}, resolved at {t} ({} ms)",
                        (t - at) / 3
                    );
                }
                assert_eq!(l.audio.mix(), to);
                assert_eq!(l.hears(), ids[pick] as i32, "{n} mixes, pick {pick}: still its mix");
                assert_eq!(l.audio.label(), names[pick]);
                assert!(!l.audio.mix_gone());
                assert_eq!(l.audio.stats.mix_follows, (to != pick) as u32);
            }
        }
    }

    #[test]
    fn repeated_reorders_wrap_generation_and_do_not_decode_another_mix() {
        // Start both inside and outside a labels window. Reuse the same pack across a full
        // descriptor-generation wrap, including a picked mix whose position does not change.
        for offset in [0, 1, 100, 299, 500] {
            for pick in 0..3 {
                static THREE: [Width; 3] = [Width::Mono; 3];
                let mut l = Link::new(&THREE, &["Vox", "Keys", "Bass"], &[1, 2, 3], pick);
                l.run_to(3000 + offset);
                for edit in 0..5 {
                    let at = l.pump.period() + SWITCH_HOLD;
                    let (names, ids) = if edit % 2 == 0 {
                        (std::vec!["Bass", "Keys", "Vox"], std::vec![3, 2, 1])
                    } else {
                        (std::vec!["Vox", "Keys", "Bass"], std::vec![1, 2, 3])
                    };
                    l.on_switch = Some((names, ids));
                    l.pump.schedule_layout_switch(&STANDARD, &THREE, at).unwrap();
                    l.check_transition(at + 2 * control::labels_bits(3).interval + 300, pick as u8 + 1);
                    assert_eq!(l.audio.plan().generation, (edit + 1) % GENERATIONS);
                    assert!(!l.audio.awaiting_mix());
                    assert_eq!(l.hears(), pick as i32 + 1);
                }
            }
        }
    }

    #[test]
    fn reducing_and_restoring_the_active_count_keeps_identity_after_index_clamping(){
        static ONE:[Width;1]=[Width::Stereo];
        for pick in 0..2{
            let mut l=Link::new(&DUAL_STEREO,&["Vox","Keys"],&[1,2],pick);l.run_to(3000);
            let at=l.pump.period()+SWITCH_HOLD;
            l.on_switch=Some((std::vec!["Keys"],std::vec![2]));l.pump.schedule_layout_switch(&STANDARD,&ONE,at).unwrap();
            l.check_transition(at+2000,pick as u8+1);
            assert_eq!(l.audio.plan().n_mixes,1);assert_eq!(l.audio.mix(),0);
            if pick==0{assert!(l.audio.mix_gone());assert!(l.audio.awaiting_mix());assert_eq!(l.hears(),0);}
            else{assert!(!l.audio.awaiting_mix());assert_eq!(l.hears(),2);}
            let at=l.pump.period()+SWITCH_HOLD;
            l.on_switch=Some((std::vec!["Vox","Keys"],std::vec![1,2]));l.pump.schedule_layout_switch(&STANDARD,&DUAL_STEREO,at).unwrap();
            l.check_transition(at+2000,pick as u8+1);
            assert_eq!(l.audio.plan().n_mixes,2);assert!(!l.audio.awaiting_mix());assert_eq!(l.audio.mix(),pick);assert_eq!(l.hears(),pick as i32+1);
        }
    }

    #[test]
    fn deactivation_and_reactivation_preserve_the_picked_id() {
        let mut l = Link::new(&DUAL_STEREO, &["Vox", "Keys"], &[1, 2], 1);
        l.run_to(3000);
        let at = l.pump.period() + SWITCH_HOLD;
        l.on_switch = Some((std::vec!["Vox", "Talk"], std::vec![1, 5]));
        l.pump.schedule_layout_switch(&STANDARD, &DUAL_STEREO, at).unwrap();
        l.check_transition(at + 2000, 2);
        assert!(l.audio.mix_gone());
        assert!(l.audio.awaiting_mix());
        assert_eq!(l.hears(), 0);
        assert_eq!(l.audio.mix_ref().id, 2);
        let at = l.pump.period() + SWITCH_HOLD;
        l.on_switch = Some((std::vec!["Keys", "Vox"], std::vec![2, 1]));
        l.pump.schedule_layout_switch(&STANDARD, &DUAL_STEREO, at).unwrap();
        l.check_transition(at + 2000, 2);
        assert!(!l.audio.mix_gone());
        assert!(!l.audio.awaiting_mix());
        assert_eq!((l.audio.mix(), l.hears()), (0, 2));
    }

    #[test]
    fn mixed_width_reorder_waits_for_decoder_handoff_even_after_more_labels() {
        static MS: [Width; 2] = [Width::Mono, Width::Stereo];
        static SM: [Width; 2] = [Width::Stereo, Width::Mono];
        for pick in 0..2 {
            let mut l = Link::new(&MS, &["Vox", "Keys"], &[1, 2], pick);
            l.run_to(3000);
            l.ack_moves = false;
            let at = l.pump.period() + SWITCH_HOLD;
            l.on_switch = Some((std::vec!["Keys", "Vox"], std::vec![2, 1]));
            l.pump.schedule_layout_switch(&STANDARD, &SM, at).unwrap();
            l.check_transition(at + 2000, pick as u8 + 1);
            assert!(l.audio.awaiting_mix());
            assert_eq!(l.hears(), 0);
            assert_eq!(l.audio.mix(), 1 - pick);
            assert!(l.audio.decoder_move.is_some());
            // After several labels/beacons the event is still available; the guard ends only
            // after the destination decoder is installed.
            l.ack_moves = true;
            l.check_transition(l.tick + 1000, pick as u8 + 1);
            assert!(l.audio.decoder_move.is_none());
            assert!(!l.audio.awaiting_mix());
            assert_eq!(l.hears(), pick as i32 + 1);
        }
    }

    #[test]
    fn stale_labels_and_repeated_beacons_cannot_release_unresolved_identity() {
        let mut l = Link::new(&DUAL_STEREO, &["Vox", "Keys"], &[1, 2], 1);
        l.run_to(3000);
        let labels = *l.audio.labels.as_ref().unwrap();
        let next = l.audio.plan().with_generation(1);
        l.audio.replan(next);
        let after = l.audio.labels_after.unwrap();
        // A previously verified labels window remains authentic under the same key, but is
        // not evidence about a new layout. Missing/corrupted windows never reach this method.
        assert_eq!(l.audio.labels_window(0, after - 1, labels), None);
        assert!(l.audio.awaiting_mix());
        let mut b = *l.audio.beacon.as_ref().unwrap();
        b.generation = 1;
        let mut raw = [0; control::BEACON_LEN];
        for p in 3000..3005 {
            b.encode(l.audio.rx.key(), p, &mut raw);
            l.audio.on_beacon(&raw, p, &OneKey(KEY));
            assert!(l.audio.receiver().blocked());
            assert!(!l.audio.receiver().can_speculate());
            assert!(l.audio.awaiting_mix());
        }
        l.audio.labels_window(0, after + 1, labels).unwrap();
        assert!(!l.audio.awaiting_mix());
        assert!(!l.audio.receiver().blocked());
        // Label epoch comparisons must also survive period wrapping.
        l.audio.labels_after = Some(u32::MAX - 5);
        assert_eq!(l.audio.labels_window(0, u32::MAX - 6, labels), None);
        assert!(l.audio.labels_window(0, 1, labels).is_some());
    }

    #[test]
    fn a_layout_change_keeps_every_pack_on_its_mix() {
        // two stereo mixes (ids 1, 2) become four mono, both one position on
        for pick in 0..2usize {
            let mut l = Link::new(&DUAL_STEREO, &["Vox", "Keys"], &[1, 2], pick);
            l.run_to(3000);
            assert_eq!(l.hears(), pick as i32 + 1);
            let at = l.pump.period() + SWITCH_HOLD;
            l.on_switch = Some((std::vec!["Click", "Vox", "Keys", "Talk"], std::vec![4, 1, 2, 3]));
            l.pump.schedule_switch(Some((&STANDARD, &QUAD_MONO)), None, at).unwrap();
            l.check_transition(at + 2 * control::labels_bits(4).interval + 300, pick as u8 + 1);
            let want = [1usize, 2][pick];
            let mv = l.moves();
            assert_eq!(mv.len(), 1, "{mv:?}");
            assert_eq!((mv[0].1, mv[0].2, mv[0].3), (pick, want, pick as u8 + 1));
            assert!(mv[0].0 >= at && mv[0].0 - at <= 2 * control::labels_bits(4).interval, "{mv:?}");
            assert_eq!(l.audio.plan().n_mixes, 4);
            assert_eq!(l.audio.mix(), want);
            assert_eq!(l.hears(), pick as i32 + 1, "pick {pick}: still its mix, now mono");
            assert_eq!(l.audio.label(), ["Vox", "Keys"][pick]);
            std::eprintln!("layout change, mix id {}: switched at {at}, following at {} ({} ms)", pick + 1, mv[0].0, (mv[0].0 - at) / 3);
        }
    }

    #[test]
    fn a_mix_gone_waits_without_playing_the_replacement() {
        let mut l = Link::new(&DUAL_STEREO, &["Vox", "Keys"], &[1, 2], 1);
        l.run_to(3000);
        assert_eq!((l.audio.mix_ref().id, l.hears()), (2, 2));
        // the operator moves Keys (id 2) to the other carrier and puts Talk (id 5) here
        l.place(&["Vox", "Talk"], &[1, 5]);
        l.run_to(4500);
        assert!(l.audio.mix_gone(), "the hint");
        assert!(l.moves().is_empty(), "no move: nothing carries id 2 here");
        assert_eq!(l.audio.mix(), 1, "does not choose another mix");
        assert!(l.audio.awaiting_mix());
        assert_eq!(l.hears(), 0, "does not play the replacement");
        assert_eq!(l.audio.mix_ref().id, 2, "still looking for its mix");
        // Keys comes back, at position 0: the pack follows, the hint ends
        l.place(&["Keys", "Talk"], &[2, 5]);
        l.run_to(6000);
        assert!(!l.audio.mix_gone());
        assert_eq!((l.audio.mix(), l.hears()), (0, 2));
        // gone again, and the user picks the mix now at its position: that one is followed
        l.place(&["Vox", "Talk"], &[1, 5]);
        l.run_to(7500);
        assert!(l.audio.mix_gone());
        l.audio.set_mix(0);
        l.dec = codec(Width::Stereo);
        assert!(!l.audio.mix_gone());
        assert_eq!(l.audio.mix_ref().id, 1);
        l.place(&["Talk", "Vox"], &[5, 1]);
        l.run_to(9000);
        assert_eq!((l.audio.mix(), l.hears()), (1, 1));
    }

    #[test]
    fn a_kept_reference_finds_its_mix_and_another_racks_is_dropped() {
        let fp = osrf_crypto::stream::key_fingerprint(&KEY);
        // a pack switched on at position 0 that kept (flash) "mix id 2 of this rack": the
        // operator moved it while the pack was off
        let mut l = Link::new(&DUAL_STEREO, &["Keys", "Vox"], &[2, 1], 0);
        l.audio.set_mix_ref(MixRef { id: 2, fingerprint: Some(fp), salt: None });
        l.run_to(3000);
        assert!(l.moves().is_empty(), "already where id 2 is");
        let mut l = Link::new(&DUAL_STEREO, &["Vox", "Keys"], &[1, 2], 0);
        l.audio.set_mix_ref(MixRef { id: 2, fingerprint: Some(fp), salt: None });
        l.check_transition(3000, 2);
        assert_eq!(l.moves().iter().map(|m| (m.1, m.2, m.3)).collect::<Vec<_>>(), [(0, 1, 2)]);
        assert_eq!((l.audio.mix(), l.hears()), (1, 2));
        assert_eq!(l.audio.mix_ref(), MixRef { id: 2, fingerprint: Some(fp), salt: Some(SALT) }, "the salt learned");
        // a reference to another rack's mix 2: ids are the rack's own, so it is dropped and the
        // id at the pack's position adopted
        let mut l = Link::new(&DUAL_STEREO, &["Vox", "Keys"], &[1, 2], 0);
        l.audio.set_mix_ref(MixRef { id: 2, fingerprint: Some(fp ^ 1), salt: None });
        l.run_to(3000);
        assert!(l.moves().is_empty());
        assert_eq!((l.audio.mix(), l.audio.mix_ref().id, l.hears()), (0, 1, 1));
    }

    #[test]
    fn labels_of_another_format_leave_the_pack_on_its_position() {
        // rack and packs update together (format bump): a pack that cannot read the labels has
        // no names and no ids, plays its position and never moves (here: a labels block whose
        // version byte is format 3's, as an old rack sends, is not read)
        let k = osrf_audio::StreamKey::with_kind(StreamKind::ChaCha20Poly1305, &KEY, SALT);
        let mut buf = [0u8; control::MAX_LEN];
        let len = control::Labels::new(&["Vox", "Keys"]).encode(2, &k, 600, &mut buf);
        assert_eq!(buf[1], control::LABELS_VERSION);
        assert!(control::Labels::decode(2, &buf[..len], &k, 600).is_some());
        buf[1] = 3;
        assert!(control::Labels::decode(2, &buf[..len], &k, 600).is_none(), "format 3 not read");
        // and the other way: an old pack reads format 3 only (byte 1 == 3, `4 + 6 N` bytes)
        assert_ne!(control::LABELS_VERSION, 3);
        assert_ne!(control::labels_len(2), 4 + 6 * 2);
    }
}
