// SPDX-License-Identifier: AGPL-3.0-or-later
//! Frequency follow and mix moves on the host (2026-10-16):
//! a rack of two carriers (two [`TxPump`]s, one key, a salt each, on two frequencies) and packs of
//! two radios each ([`RxRadio`] x 2 into one [`RxAudio`], both radios always on one frequency,
//! driven by an [`osrf_audio::follow::Tuner`] the way `apps/audio_link` drives it).
//!
//! The simulated band: every rack radio is one [`Air`] and sits on a frequency that can change;
//! a pack radio hears an air only while both are on the same frequency, and is deaf for
//! [`RETUNE_TICKS`] after it retunes (a design value, UNVERIFIED on any radio: the Si4463 needs
//! a PLL settle and the pack a sync search, neither modelled).  The rack's mixes tell themselves
//! apart by level (the mix with id `k` is a constant `LEVEL x k`, as in `sim_labels::mix_ids`),
//! so a pack's output says which mix it plays.  One tick is one 333 us block period.
//!
//! What is measured: the audio gap a pack has when it follows (from the period the rack moves to
//! the first period the pack plays the mix again), and that the other packs carry on.  Nothing
//! here has run on a radio.

extern crate std;
use super::*;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use osrf_audio::follow::{Tuner, GONE_PERIODS};
use osrf_codec::fx::SubbandAdpcmFx;
use osrf_link_mode::{Codec, Width, DUAL_STEREO, STANDARD};
use osrf_phy_api::sim::{shapes, Air, Impairments, SimPhy};
use osrf_phy_api::{block_on, PhyCaps, RxMeta, TxSlot};
use std::boxed::Box;
use std::cell::Cell;
use std::rc::Rc;
use std::vec::Vec;

const KEY: [u8; KEY_LEN] = [0x6Du8; KEY_LEN];
/// The two rack radios' salts (their device ids): one rack key, two transmitters.
const SALT_A: u32 = 0x0A0A_0001;
const SALT_B: u32 = 0x0B0B_0002;
const FA: u32 = 518_000;
const FB: u32 = 520_000;
/// The frequency the operator retunes carrier A to.
const FC: u32 = 514_000;
const LEVEL: i32 = 150_000;
/// A pack radio is deaf this long after a retune (2 ms, the design value `sim_switch` uses).
const RETUNE_TICKS: u32 = 6;
/// Carrier B's period count is this far ahead of A's: two transmitters never count alike.
const B_AHEAD: u32 = 7_777;
/// The pack's sweep raster (the selectable channels a missed pack walks).
const RASTER: [u32; 9] = [510_000, 512_000, 514_000, 516_000, 518_000, 520_000, 522_000, 524_000, 526_000];
/// A frequency above carrier B's: a pack sweeping up from the bottom reaches B first.
const FD: u32 = 524_000;

fn codec(w: Width) -> SubbandAdpcmFx {
    let Codec::Subband(c) = STANDARD.codec(w) else { unreachable!("standard is sub-band") };
    SubbandAdpcmFx::new(*c)
}

/// The rack's mixes by position: position `p` carries the mix with id `ids[p]` (0: silence).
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

/// One pack radio in the simulated band: a receiver on every rack radio's air, hearing the one
/// on its frequency.
struct Tuned {
    rx: Vec<(Rc<Cell<u32>>, SimPhy)>,
    caps: PhyCaps,
    khz: u32,
    tick: u32,
    deaf_until: u32,
}

impl Tuned {
    /// A radio switched on `now` ticks into the run (each air's clock is `ahead` + `now`): what
    /// went out before is gone.
    fn new(airs: &[(Rc<Cell<u32>>, Air, u32)], khz: u32, seed: u64, imp: Impairments, now: u32) -> Tuned {
        let mut scratch = [0u8; 128];
        let rx = airs
            .iter()
            .enumerate()
            .map(|(k, (f, air, ahead))| {
                let mut phy = air.receiver(imp, seed + 97 * k as u64);
                for _ in 0..*ahead + now {
                    phy.tick();
                }
                while block_on(phy.rx(&mut scratch)).is_ok() {}
                (f.clone(), phy)
            })
            .collect();
        Tuned { rx, caps: shapes::STREAM_1, khz, tick: 0, deaf_until: 0 }
    }
    fn tick(&mut self) {
        self.tick += 1;
        for (_, p) in self.rx.iter_mut() {
            p.tick();
        }
    }
}

impl Phy for Tuned {
    type Config = Impairments;
    fn caps(&self) -> &PhyCaps {
        &self.caps
    }
    async fn configure(&mut self, _: &Impairments) -> Result<(), PhyError> {
        Ok(())
    }
    async fn set_frequency_khz(&mut self, khz: u32) -> Result<(), PhyError> {
        self.khz = khz;
        self.deaf_until = self.tick + RETUNE_TICKS;
        Ok(())
    }
    async fn set_tx_power_dbm(&mut self, _: i8) -> Result<(), PhyError> {
        Ok(())
    }
    async fn next_tx_slot(&mut self) -> TxSlot {
        TxSlot { slot: 0, period: 0 }
    }
    async fn tx(&mut self, _: u8, _: &[u8]) -> Result<(), PhyError> {
        Err(PhyError::Unsupported)
    }
    async fn rx(&mut self, buf: &mut [u8]) -> Result<RxMeta, PhyError> {
        let mut scratch = [0u8; 128];
        let (khz, live) = (self.khz, self.tick >= self.deaf_until);
        for (f, p) in self.rx.iter_mut() {
            if live && f.get() == khz {
                if let Ok(m) = p.rx(buf).await {
                    return Ok(m);
                }
            } else {
                while p.rx(&mut scratch).await.is_ok() {}
            }
        }
        Err(PhyError::Timeout)
    }
    async fn rssi_inst(&mut self) -> Result<i16, PhyError> {
        Ok(-60)
    }
    fn max_frame_len(&self, slot: u8) -> usize {
        self.caps.tx_slot(slot).map_or(0, |s| s.bytes as usize)
    }
}

/// One rack radio: its pump, encoders, feed and frequency.
struct Carrier {
    pump: TxPump,
    phy: SimPhy,
    encs: Vec<SubbandAdpcmFx>,
    feed: ById,
    khz: Rc<Cell<u32>>,
}

impl Carrier {
    fn new(air: &Air, khz: u32, salt: u32, names: &[&str], ids: &[u8]) -> Carrier {
        let plan = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
        let mut pump = TxPump::new(plan, &KEY, salt, FrameLayout::bare(39), names, StreamKind::ChaCha20Poly1305);
        assert!(pump.set_in_band_control(39));
        for (p, &id) in ids.iter().enumerate() {
            assert!(pump.set_mix_id(p, id));
        }
        Carrier {
            pump,
            phy: air.transmitter(),
            encs: DUAL_STEREO.iter().map(|&w| codec(w)).collect(),
            feed: ById(ids.to_vec()),
            khz: Rc::new(Cell::new(khz)),
        }
    }
    fn step(&mut self) {
        let mut er: Vec<&mut dyn Encoder> = self.encs.iter_mut().map(|e| e as &mut dyn Encoder).collect();
        block_on(self.pump.step(&mut self.phy, &mut self.feed, &mut er)).unwrap();
    }
    /// Position `p` now carries mix `id` (0: none), named `name`: labels and audio together.
    fn place(&mut self, p: usize, id: u8, name: &str) {
        assert!(self.pump.set_mix_id(p, id));
        self.pump.set_label(p, name).unwrap();
        self.feed.0[p] = id;
    }
}

/// A pack of two radios.
struct Pack {
    name: &'static str,
    radios: [Tuned; 2],
    rr: [RxRadio<'static, NoopRawMutex>; 2],
    audio: RxAudio<'static, NoopRawMutex>,
    dec: SubbandAdpcmFx,
    out: Level,
    tuner: Tuner,
    beacons: u32,
    /// Switched off (hears nothing, keeps nothing but what it would keep in flash).
    off: bool,
    /// Periods this pack loses (deaf to them).
    lose: fn(u32) -> bool,
    /// (tick, frequency) of every retune of both radios; (tick, event) of every control event.
    retunes: Vec<(u32, u32)>,
    events: Vec<(u32, ControlEvent)>,
    /// The mix id heard each tick (0: silence).
    heard: Vec<i32>,
}

impl Pack {
    fn new(name: &'static str, airs: &[(Rc<Cell<u32>>, Air, u32)], khz: u32, pick: usize, seed: u64, now: u32) -> Pack {
        let plan = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
        let chan: &'static BlockChannel<NoopRawMutex> = Box::leak(Box::new(Channel::new()));
        let mut audio = RxAudio::new(plan, pick, Listen::Stereo, 2, chan.receiver());
        audio.set_in_band_control(39);
        audio.hold_until_keyed();
        Pack {
            name,
            radios: [Tuned::new(airs, khz, seed, Impairments::CLEAN, now), Tuned::new(airs, khz, seed + 1, Impairments::CLEAN, now)],
            rr: [RxRadio::new(FrameLayout::bare(39), 0, chan.sender()), RxRadio::new(FrameLayout::bare(39), 1, chan.sender())],
            audio,
            dec: codec(DUAL_STEREO[pick]),
            out: Level(0),
            tuner: Tuner::new(khz),
            beacons: 0,
            off: false,
            lose: |_| false,
            retunes: Vec::new(),
            events: Vec::new(),
            heard: Vec::new(),
        }
    }
    /// Both radios to `khz` together, and the receiver told.
    fn tune(&mut self, tick: u32, khz: u32) {
        for r in self.radios.iter_mut() {
            block_on(r.set_frequency_khz(khz)).unwrap();
        }
        self.audio.on_retune(khz);
        // a fresh decoder for what the new carrier sends (as `apps/audio_link` rebuilds its codec)
        self.dec = codec(self.audio.plan().layout[self.audio.mix()]);
        self.retunes.push((tick, khz));
    }
    fn step(&mut self, tick: u32) {
        let mut buf = [0u8; 128];
        if self.off || (self.lose)(tick) {
            for r in self.radios.iter_mut() {
                for (_, p) in r.rx.iter_mut() {
                    while block_on(p.rx(&mut buf)).is_ok() {}
                }
                r.tick();
            }
            if self.off {
                self.heard.push(0);
                return;
            }
        } else {
            let before: u32 = self.rr.iter().map(|r| r.stats.frames).sum();
            for (rr, phy) in self.rr.iter_mut().zip(self.radios.iter_mut()) {
                loop {
                    match block_on(rr.step(phy)) {
                        Ok(()) => {}
                        Err(PhyError::Timeout) => break,
                        Err(e) => panic!("{e:?}"),
                    }
                }
            }
            let heard = self.rr.iter().map(|r| r.stats.frames).sum::<u32>() != before;
            for r in self.radios.iter_mut() {
                r.tick();
            }
            self.after_rx(tick, heard);
            return;
        }
        self.after_rx(tick, false);
    }
    fn after_rx(&mut self, tick: u32, heard: bool) {
        let ev = block_on(self.audio.step(&mut self.out, &mut self.dec as &mut dyn Decoder, &OneKey(KEY))).unwrap();
        if let Some(ev) = ev {
            self.events.push((tick, ev));
            match ev {
                ControlEvent::PlanChanged { profile, generation } => {
                    let plan = plan_for(profile, generation).unwrap();
                    self.audio.replan(plan);
                    self.dec = codec(plan.layout[self.audio.mix()]);
                }
                ControlEvent::MixMoved { to, .. } => {
                    self.dec = codec(self.audio.plan().layout[to]);
                    self.audio.mix_decoder_ready();
                }
                ControlEvent::Retune { khz } | ControlEvent::MixLeaving { khz, .. } => self.tuner.announce(khz),
                ControlEvent::MixLeft { .. } => {
                    if let Some(f) = self.tuner.follow_now() {
                        self.tune(tick, f);
                    }
                }
                _ => {}
            }
        }
        // a beacon of the pack's own rack verified this period
        let b = self.audio.stats.beacons;
        let beacon = b != self.beacons && self.audio.keyed().is_some_and(|(fp, _)| fp == osrf_crypto::stream::key_fingerprint(&KEY));
        self.beacons = b;
        if let Some(f) = self.tuner.period(heard, beacon, &RASTER) {
            self.tune(tick, f);
        }
        assert_eq!(self.radios[0].khz, self.radios[1].khz, "{}: both radios on one frequency", self.name);
        self.heard.push((self.out.0 + LEVEL / 2).div_euclid(LEVEL));
    }
    fn hears(&self) -> i32 {
        *self.heard.last().unwrap()
    }
    fn khz(&self) -> u32 {
        self.radios[0].khz
    }
    /// The ticks from `from` until the pack plays mix `id` again, and the ticks in between it
    /// played anything else (silence or another mix).
    fn back_on(&self, id: i32, from: u32) -> Option<u32> {
        (from as usize..self.heard.len()).find(|&t| self.heard[t] == id && self.heard[t..(t + 30).min(self.heard.len())].iter().all(|&h| h == id)).map(|t| t as u32 - from)
    }
    fn last_on(&self, id: i32, before: u32) -> Option<u32> {
        (0..before as usize).rev().find(|&t| self.heard[t] == id).map(|t| t as u32)
    }
}

/// Every verified follow window a listener on carrier A's frequency hears: (period, payload).
struct Monitor {
    phy: Tuned,
    asm: control::BitAssembler,
    key: StreamKey,
    got: Vec<(u32, Announcement)>,
    frames_after: Vec<u32>,
}

impl Monitor {
    fn step(&mut self) {
        let mut buf = [0u8; 128];
        while let Ok(m) = block_on(self.phy.rx(&mut buf)) {
            self.frames_after.push(m.period);
            let bit = buf[38] & 1 != 0;
            if let Some((base, full)) = self.asm.push(m.period, bit) {
                if let Some(a) = Announcement::decode(&full, &self.key, base) {
                    self.got.push((m.period, a));
                }
            }
        }
        self.phy.tick();
    }
}

/// The rack (carriers A on FA and B on FB) and its packs.
struct World {
    tick: u32,
    a: Carrier,
    b: Carrier,
    airs: Vec<(Rc<Cell<u32>>, Air, u32)>,
    packs: Vec<Pack>,
    monitor: Monitor,
    /// The move the rack is holding: (mix id, name, position on B).
    moving: Option<(u8, &'static str, usize)>,
    /// The period (A's count) and tick the rack made its follow.
    switched: Option<(u32, u32)>,
}

impl World {
    /// A carries Vox (id 1) and Keys (id 2); B carries Bass (id 3) and has a free position.
    fn new() -> World {
        let (air_a, air_b) = (Air::new(shapes::STREAM_1), Air::new(shapes::STREAM_1));
        let a = Carrier::new(&air_a, FA, SALT_A, &["Vox", "Keys"], &[1, 2]);
        let mut b = Carrier::new(&air_b, FB, SALT_B, &["Bass", ""], &[3, 0]);
        // B has been on air longer: its periods are not A's
        for _ in 0..B_AHEAD {
            b.step();
        }
        let airs = std::vec![(a.khz.clone(), air_a, 0), (b.khz.clone(), air_b, B_AHEAD)];
        let mon = Tuned::new(&airs, FA, 9_999, Impairments::CLEAN, 0);
        World {
            tick: 0,
            a,
            b,
            monitor: Monitor {
                phy: mon,
                asm: control::BitAssembler::new(control::FOLLOW_BITS),
                key: StreamKey::with_kind(StreamKind::ChaCha20Poly1305, &KEY, SALT_A),
                got: Vec::new(),
                frames_after: Vec::new(),
            },
            airs,
            packs: Vec::new(),
            moving: None,
            switched: None,
        }
    }
    fn pack(&mut self, name: &'static str, khz: u32, pick: usize) -> usize {
        let seed = 31 + 1000 * self.packs.len() as u64;
        let p = Pack::new(name, &self.airs, khz, pick, seed, self.tick);
        self.packs.push(p);
        self.packs.len() - 1
    }
    /// A pack whose two radios each lose `loss` of the periods at random (independently).
    fn lossy_pack(&mut self, name: &'static str, khz: u32, pick: usize, loss: f64) -> usize {
        let seed = 5 + 1000 * self.packs.len() as u64;
        self.lossy_pack_seeded(name, khz, pick, loss, seed)
    }
    fn lossy_pack_seeded(&mut self, name: &'static str, khz: u32, pick: usize, loss: f64, seed: u64) -> usize {
        let k = self.pack(name, khz, pick);
        let imp = Impairments { loss, ..Impairments::CLEAN };
        let now = self.tick;
        self.packs[k].radios = [Tuned::new(&self.airs, khz, seed, imp, now), Tuned::new(&self.airs, khz, seed + 1, imp, now)];
        k
    }
    fn step(&mut self) {
        // the held follow falls due: made before the step that sends its period
        if self.a.pump.follow_due() {
            let f = self.a.pump.apply_follow().unwrap();
            self.switched = Some((f.at, self.tick));
            match f.announcement {
                Announcement::Retune { khz, .. } => self.a.khz.set(khz),
                Announcement::MixMove { id, .. } => {
                    // break before make in one block period: off A, onto B
                    let (mid, name, to) = self.moving.take().unwrap();
                    assert_eq!(mid, id);
                    let from = self.a.feed.0.iter().position(|&x| x == id).unwrap();
                    self.a.feed.0[from] = 0;
                    self.b.place(to, id, name);
                }
            }
        }
        // never on both carriers at once
        for id in 1..=3u8 {
            let on_a = self.a.feed.0.contains(&id) || self.a.pump.labels().position_of(id, 2).is_some();
            let on_b = self.b.feed.0.contains(&id) || self.b.pump.labels().position_of(id, 2).is_some();
            assert!(!(on_a && on_b), "mix {id} on both carriers at tick {}", self.tick);
        }
        self.a.step();
        self.b.step();
        self.monitor.step();
        for p in self.packs.iter_mut() {
            p.step(self.tick);
        }
        self.tick += 1;
    }
    fn run_to(&mut self, t: u32) {
        while self.tick < t {
            self.step();
        }
    }
    /// The operator moves Keys (id 2) to B's free position, with "packs follow" or without.
    fn move_keys(&mut self, follow: bool) {
        if follow {
            let at = self.a.pump.period() + FOLLOW_HOLD;
            let at = self.a.pump.schedule_mix_move(2, FB, at).unwrap();
            assert!(at >= self.a.pump.period() + FOLLOW_HOLD);
            self.moving = Some((2, "Keys", 1));
        } else {
            // the plain placement change: at once, no announcement
            let from = self.a.feed.0.iter().position(|&x| x == 2).unwrap();
            self.a.place(from, 0, "");
            self.b.place(1, 2, "Keys");
            self.switched = Some((self.a.pump.period(), self.tick));
        }
    }
}

/// A pack that hears nothing of the announcement: it loses every follow window of the hold (the
/// tests start the hold at tick 6000 for `FOLLOW_HOLD`), and hears normally afterwards.
fn lose_the_hold(t: u32) -> bool {
    t < 6000 + FOLLOW_HOLD && control::FOLLOW_BITS.bit(t).is_some()
}

fn ms(ticks: u32) -> f64 {
    ticks as f64 / 3.0
}

#[test]
fn packs_follow_a_mix_moved_to_the_other_carrier() {
    let mut w = World::new();
    let vox = w.pack("vox", FA, 0);
    let keys = w.pack("keys", FA, 1);
    // two radios each losing 1 % of the periods at random: each radio merges its own copies of
    // the announcement (`control::FollowBits`, 2026-10-18; before, a copy counted only when one
    // radio brought every one of its 104 periods)
    let keys2 = w.lossy_pack("keys2", FA, 1, 0.01);
    let bass = w.pack("bass", FB, 0);
    // a pack on Keys that loses every period of the follow window: it never hears the move
    let missed = w.pack("missed", FA, 1);
    w.packs[missed].lose = lose_the_hold;
    w.run_to(6000);
    for (p, id) in [(vox, 1), (keys, 2), (keys2, 2), (bass, 3), (missed, 2)] {
        assert_eq!(w.packs[p].hears(), id, "{}", w.packs[p].name);
        assert_eq!(w.packs[p].audio.mix_ref().id, id as u8);
    }
    w.move_keys(true);
    let at = w.a.pump.pending_follow().unwrap().at;
    w.run_to(at + 9000);
    let (_, sw) = w.switched.unwrap();
    // the announcements: only on A, only during the hold, three or four of them, the last one
    // before the switch; nothing about Keys on A afterwards
    let ann: Vec<u32> = w.monitor.got.iter().map(|g| g.0).collect();
    assert!(ann.len() >= 3 && ann.iter().all(|&p| p < at), "{ann:?} (switch at {at})");
    assert!(w.monitor.got.iter().all(|g| g.1 == Announcement::MixMove { id: 2, khz: FB, fingerprint: osrf_crypto::stream::key_fingerprint(&KEY) }));
    assert_eq!(w.a.pump.labels().position_of(2, 2), None);
    assert_eq!(w.a.pump.labels().label(1), "", "Keys' name gone from A too");
    // the Keys packs that heard it: stored FB, played Keys on A to the switch, then both radios
    // to FB and Keys there by its id
    for p in [keys, keys2] {
        let k = &w.packs[p];
        assert!(k.events.iter().any(|e| e.1 == ControlEvent::MixLeaving { id: 2, khz: FB }), "{}", k.name);
        assert_eq!(k.retunes.len(), 1, "{}: {:?}", k.name, k.retunes);
        assert_eq!((k.khz(), k.hears(), k.audio.mix()), (FB, 2, 1));
        assert_eq!(k.audio.label(), "Keys");
        assert!(!k.audio.mix_gone() && !k.audio.awaiting_mix());
        assert_eq!(k.audio.keyed().map(|x| x.1), Some(SALT_B), "keyed to B's transmitter");
        assert_eq!(k.last_on(2, sw).map(|t| sw - t <= 3), Some(true), "{}: Keys on A until the switch", k.name);
        let back = k.back_on(2, sw).expect("Keys again");
        let (rt, _) = k.retunes[0];
        std::eprintln!(
            "{}: switch at tick {sw}, labels without Keys -> both radios to FB {:.1} ms later, Keys playing again {:.1} ms after the switch",
            k.name,
            ms(rt - sw),
            ms(back)
        );
        // keys2 needs B's labels from one of its radios: each radio's windows hold only its own
        // bits (per-radio assembly, 2026-10-18), and each merges its own windows' bits
        // (`control::LabelsBits`, 2026-10-18; without the merge it took 887 ms, the bound was
        // 3000 ticks for it)
        assert!(back < 2000, "{}: gap {:.0} ms", k.name, ms(back));
    }
    // the others: never retuned, never told
    for p in [vox, bass] {
        let k = &w.packs[p];
        assert!(k.retunes.is_empty() && k.tuner.pending().is_none(), "{}", k.name);
        assert!(!k.events.iter().any(|e| matches!(e.1, ControlEvent::MixLeaving { .. } | ControlEvent::MixLeft { .. })));
        assert_eq!(k.hears(), if p == vox { 1 } else { 3 });
        // and their audio never stopped
        assert!(k.heard[6000..].iter().all(|&h| h == k.hears()), "{}", k.name);
    }
    // the pack that missed it: stays on A, plays what is at its position (nothing now), says
    // "mix moved or removed", does not search (9.45 (b))
    let m = &w.packs[missed];
    assert!(m.retunes.is_empty() && m.tuner.pending().is_none());
    assert_eq!((m.khz(), m.hears()), (FA, 0));
    assert!(m.audio.mix_gone());
}

#[test]
fn without_packs_follow_the_packs_stay_and_say_so() {
    let mut w = World::new();
    let keys = w.pack("keys", FA, 1);
    let vox = w.pack("vox", FA, 0);
    w.run_to(6000);
    w.move_keys(false);
    w.run_to(6000 + FOLLOW_HOLD + 6000);
    assert!(w.monitor.got.is_empty(), "no announcement without the operator's tick");
    let k = &w.packs[keys];
    assert!(k.retunes.is_empty());
    assert_eq!((k.khz(), k.hears()), (FA, 0));
    assert!(k.audio.mix_gone());
    assert_eq!(w.packs[vox].hears(), 1);
}

#[test]
fn a_pack_switched_off_during_the_move() {
    // (switched off at, on at, kept the stored frequency in flash, follows)
    for (off_at, flash, follows) in [
        // heard the announcement, kept it in flash: back on after the switch, follows on A's labels
        (FOLLOW_HOLD / 2, true, true),
        // heard it, kept it in RAM only: back on, it is a pack that missed the move
        (FOLLOW_HOLD / 2, false, false),
        // off before any announcement: missed
        (0, true, false),
    ] {
        let mut w = World::new();
        let p = w.pack("off", FA, 1);
        w.run_to(6000);
        w.move_keys(true);
        let at = w.a.pump.pending_follow().unwrap().at;
        let t_off = w.tick + off_at;
        w.run_to(t_off);
        let kept = w.packs[p].audio.pending_follow();
        if off_at > 0 {
            assert_eq!(kept, Some(PendingFollow { khz: FB, id: 2 }), "heard before it was switched off");
        }
        w.packs[p].off = true;
        w.run_to(at + 3000);
        // power on: a new pack with what flash keeps: the channel, the position, the mix reference
        // (fingerprint and id) and, with `flash`, the stored follow
        let mut np = Pack::new("on", &w.airs, FA, 1, 777, w.tick);
        np.audio.set_mix_ref(MixRef { id: 2, fingerprint: Some(osrf_crypto::stream::key_fingerprint(&KEY)), salt: None });
        if flash {
            np.audio.set_pending_follow(kept);
            if let Some(k) = kept {
                np.tuner.announce(k.khz);
            }
        }
        w.packs[p] = np;
        let on = w.tick;
        w.run_to(on + 6000);
        let k = &w.packs[p];
        if follows {
            assert_eq!((k.khz(), k.hears(), k.retunes.len()), (FB, 2, 1));
            std::eprintln!("switched off during the hold, on {:.0} ms after the switch with the follow kept in flash: Keys after {:.0} ms", ms(on - at), ms(k.back_on(2, 0).unwrap()));
        } else {
            assert!(k.retunes.is_empty());
            assert_eq!((k.khz(), k.hears()), (FA, 0));
            assert!(k.audio.mix_gone());
        }
    }
}

#[test]
fn the_whole_carrier_follows_a_retune() {
    let mut w = World::new();
    let vox = w.pack("vox", FA, 0);
    let keys = w.pack("keys", FA, 1);
    let bass = w.pack("bass", FB, 0);
    // missed it: loses every follow window; finds the rack again by the recovery order
    let missed = w.pack("missed", FA, 0);
    w.packs[missed].lose = lose_the_hold;
    w.run_to(6000);
    let at = w.a.pump.period() + FOLLOW_HOLD;
    w.a.pump.schedule_retune(FC, at).unwrap();
    assert_eq!(w.a.pump.schedule_retune(FC, at), Err(FollowError::Busy));
    assert_eq!(w.a.pump.schedule_mix_move(1, FB, at), Err(FollowError::Busy));
    w.run_to(at + 9000);
    let (_, sw) = w.switched.unwrap();
    // the announcements: during the hold only; nothing on FA after the switch
    assert!(w.monitor.got.len() >= 3 && w.monitor.got.iter().all(|g| g.0 < at && matches!(g.1, Announcement::Retune { khz: FC, .. })));
    assert!(w.monitor.frames_after.iter().all(|&p| p < at), "a frame on the old frequency after the switch");
    for (p, id) in [(vox, 1), (keys, 2)] {
        let k = &w.packs[p];
        assert!(k.events.iter().any(|e| e.1 == ControlEvent::Retune { khz: FC }));
        assert_eq!(k.retunes, [(sw + GONE_PERIODS - 1, FC)], "{}: moved once the old carrier was gone", k.name);
        assert_eq!((k.khz(), k.hears()), (FC, id));
        assert_eq!(k.tuner.history()[0], FC);
        assert_eq!(k.last_on(id, sw).map(|t| sw - t <= 3), Some(true));
        let back = k.back_on(id, sw).unwrap();
        std::eprintln!("{}: whole carrier retuned at tick {sw}: both radios moved {:.1} ms later, audio back {:.1} ms after the switch", k.name, ms(GONE_PERIODS), ms(back));
        assert!(back < 600, "{}: gap {:.0} ms", k.name, ms(back));
    }
    let b = &w.packs[bass];
    assert!(b.retunes.is_empty() && b.heard[6000..].iter().all(|&h| h == 3));
    // the pack that missed it: the old carrier gone, it tries the last channel, its own history
    // (only FA here) and the raster from the bottom (510, 512, then 514 = FC)
    let m = &w.packs[missed];
    let f: Vec<u32> = m.retunes.iter().map(|r| r.1).collect();
    assert_eq!(f, [510_000, 512_000, 514_000], "{:?}", m.retunes);
    assert_eq!((m.khz(), m.hears()), (FC, 1));
    let back = m.back_on(1, sw).unwrap();
    std::eprintln!("missed the announcement: audio back {:.0} ms after the switch (last channel, then the raster)", ms(back));
}

/// The control API's `move_mix` (`osrf_control::actions`) drives the rack: with the operator's
/// "packs follow" the rack announces the move on the carrier the mix leaves and the packs follow;
/// without it the rack sends nothing and the packs stay, saying "mix moved or removed".
#[test]
fn the_api_move_announces_only_when_packs_follow_is_ticked() {
    use osrf_control::actions::{parse, run, Outcome, SceneData, SceneStore};
    struct NoScenes;
    impl SceneStore for NoScenes {
        fn load(&self, _: u8) -> Option<SceneData> {
            None
        }
        fn store(&mut self, _: u8, _: SceneData) {}
        fn delete(&mut self, _: u8) {}
    }
    for tick in [true, false] {
        // the API's rack as the World's: carrier 0 on FA with mixes 0, 1 (air ids 1, 2), carrier 1
        // on FB with mix 2 (air id 3) and a free position
        let mut st = osrf_control::State::new();
        for (c, f) in [(0, FA), (1, FB)] {
            st.carriers[c].radio = Some(osrf_control::si4463_radio());
            st.carriers[c].freq_khz = f;
        }
        st.carriers[1].mixes[1] = None;
        for (m, n) in ["Vox", "Keys", "Bass"].iter().enumerate() {
            st.mixes[m].name = osrf_control::name(n);
        }
        let mut w = World::new();
        assert_eq!(st.air_ids(0).as_slice(), &w.a.feed.0[..]);
        assert_eq!(st.air_ids(1).as_slice(), &w.b.feed.0[..]);
        let keys = w.pack("keys", FA, 1);
        w.run_to(6000);
        let args = std::format!(r#"{{"mix":1,"carrier":1,"position":1,"follow":{tick}}}"#);
        match run(&mut st, parse("move_mix", &args).unwrap(), true, &mut NoScenes).unwrap() {
            Outcome::Moved { follow: Some(f), .. } => {
                assert!(tick);
                assert_eq!((f.air_id, f.from, f.to, f.khz), (2, 0, 1, FB));
                // the rack (its API task): hold and announce on the carrier the mix leaves
                let at = w.a.pump.period() + FOLLOW_HOLD;
                w.a.pump.schedule_mix_move(f.air_id, f.khz, at).unwrap();
                w.moving = Some((f.air_id, "Keys", 1));
            }
            Outcome::Moved { follow: None, .. } => {
                assert!(!tick);
                // the placement at once, from the API's lists (as `RackCommand::MixId` / `Label`)
                for (car, c) in [(&mut w.a, 0), (&mut w.b, 1)] {
                    for (p, (&id, name)) in st.air_ids(c).iter().zip(st.air_labels(c).iter()).enumerate() {
                        car.place(p, id, name);
                    }
                }
            }
            o => panic!("{o:?}"),
        }
        w.run_to(6000 + FOLLOW_HOLD + 6000);
        let k = &w.packs[keys];
        if tick {
            assert!(!w.monitor.got.is_empty());
            assert_eq!((k.khz(), k.hears(), k.audio.label()), (FB, 2, "Keys"));
        } else {
            assert!(w.monitor.got.is_empty() && k.retunes.is_empty());
            assert_eq!((k.khz(), k.hears()), (FA, 0));
            assert!(k.audio.mix_gone());
        }
        // what the API says and what is on air agree
        assert_eq!(w.a.pump.labels().ids[..2], st.air_ids(0)[..]);
        assert_eq!(w.b.pump.labels().ids[..2], st.air_ids(1)[..]);
    }
}

/// A pack that missed a retune, with both of the rack's carriers in reach (2026-10-16, Jacob): it
/// sweeps up from the bottom, meets carrier B first (the same rack key, B's own salt) and turns it
/// away, because it is held to its own transmitter; it ends on its own carrier, moved.  The pack
/// on B never notices.
#[test]
fn a_missed_retune_finds_its_own_carrier_never_the_other() {
    let mut w = World::new();
    let missed = w.pack("missed", FA, 0);
    w.packs[missed].lose = lose_the_hold;
    let bass = w.pack("bass", FB, 0);
    w.run_to(6000);
    let at = w.a.pump.period() + FOLLOW_HOLD;
    w.a.pump.schedule_retune(FD, at).unwrap();
    w.run_to(at + 15_000);
    let (_, sw) = w.switched.unwrap();
    let m = &w.packs[missed];
    let f: Vec<u32> = m.retunes.iter().map(|r| r.1).collect();
    assert_eq!(f, [510_000, 512_000, 514_000, 516_000, 518_000, FB, 522_000, FD], "{:?}", m.retunes);
    assert_eq!((m.khz(), m.hears()), (FD, 1));
    assert_eq!(m.audio.held_transmitter().map(|t| t.1), Some(SALT_A), "its own transmitter");
    assert!(m.audio.stats.other_transmitter > 0, "B's beacons were heard and turned away");
    assert!(
        !m.events.iter().any(|e| matches!(e.1, ControlEvent::Keyed { salt: SALT_B, .. })),
        "never keyed to carrier B"
    );
    let back = m.back_on(1, sw).unwrap();
    std::eprintln!(
        "missed retune, both carriers in reach: B turned away ({} beacons), own carrier found, audio back {:.0} ms after the switch",
        m.audio.stats.other_transmitter,
        ms(back)
    );
    let b = &w.packs[bass];
    assert!(b.retunes.is_empty() && b.heard[6000..].iter().all(|&h| h == 3));
    // the user's deliberate choice is still theirs: released, the same pack keys to B when put there
    let mut w2 = World::new();
    let p = w2.pack("picks B", FA, 0);
    w2.run_to(3000);
    assert_eq!(w2.packs[p].audio.held_transmitter().map(|t| t.1), Some(SALT_A));
    w2.packs[p].tune(3000, FB);
    w2.run_to(6000);
    assert_eq!(w2.packs[p].audio.held_transmitter().map(|t| t.1), Some(SALT_A), "not by itself");
    w2.packs[p].audio.release_transmitter();
    w2.run_to(9000);
    assert_eq!(w2.packs[p].audio.held_transmitter().map(|t| t.1), Some(SALT_B), "the user's pick");
    assert_eq!(w2.packs[p].hears(), 3);
}

/// A pack that heard the move but did not key to carrier B before its tuner gave up there (1 %
/// loss per radio, the sweep's seed 1, 2026-10-18).  Before the fix the beacon window cut short
/// on B stood at the first bit heard back on A: the pack keyed to B's transmitter while tuned
/// to A, was held to it, refused every beacon of A from then on and never played Keys again.
/// Now the old frequency's windows go at the retune and the stored move stays until B's labels
/// list Keys: back on A, A's labels without Keys send it to B again.
#[test]
fn a_pack_that_does_not_key_on_the_new_carrier_follows_again() {
    let mut w = World::new();
    let k = w.lossy_pack_seeded("keys2", FA, 1, 0.01, 7 + 7919);
    w.run_to(6000);
    w.move_keys(true);
    let at = w.a.pump.pending_follow().unwrap().at;
    w.run_to(at + 9000);
    let (_, sw) = w.switched.unwrap();
    let p = &w.packs[k];
    let f: Vec<u32> = p.retunes.iter().map(|r| r.1).collect();
    assert_eq!(f, [FB, FA, FB], "B, back to A (the tuner's last channel), B again: {:?}", p.retunes);
    // keyed to B only while on B
    for &(t, ev) in p.events.iter() {
        if let ControlEvent::Keyed { salt, .. } = ev {
            let on = p.retunes.iter().rev().find(|r| r.0 < t).map_or(FA, |r| r.1);
            assert_eq!(on, if salt == SALT_B { FB } else { FA }, "keyed to {salt:x} at tick {t} on {on}");
        }
    }
    assert_eq!(p.audio.stats.other_transmitter, 0);
    assert_eq!((p.khz(), p.hears(), p.audio.label()), (FB, 2, "Keys"));
    assert_eq!(p.audio.held_transmitter().map(|t| t.1), Some(SALT_B));
    assert_eq!(p.audio.pending_follow(), None, "the move is done with once B's labels list Keys");
    assert!(!p.audio.awaiting_mix() && !p.audio.mix_gone());
    let back = p.back_on(2, sw).unwrap();
    std::eprintln!("did not key on B the first time: back to A, then B again; Keys playing {:.0} ms after the switch", ms(back));
    assert!(back < 3000, "gap {:.0} ms", ms(back));
}

/// A pack whose two radios each lost one to three periods of every copy of the move (1 % loss per
/// radio, the sweep's seed 2, three copies in the hold, 2026-10-18): with whole windows only it
/// never heard the move and stayed on A; each radio's copies merged (`control::FollowBits`), it
/// follows.
#[test]
fn a_pack_that_lost_a_bit_of_every_copy_still_follows() {
    let mut w = World::new();
    let k = w.lossy_pack_seeded("keys2", FA, 1, 0.01, 7 + 7919 * 2);
    w.run_to(6000);
    w.move_keys(true);
    let at = w.a.pump.pending_follow().unwrap().at;
    w.run_to(at + 9000);
    let (_, sw) = w.switched.unwrap();
    let p = &w.packs[k];
    assert!(p.events.iter().any(|e| e.1 == ControlEvent::MixLeaving { id: 2, khz: FB }));
    assert_eq!(p.retunes.iter().map(|r| r.1).collect::<Vec<_>>(), [FB]);
    assert_eq!((p.khz(), p.hears(), p.audio.label()), (FB, 2, "Keys"));
    let back = p.back_on(2, sw).unwrap();
    std::eprintln!("lost a bit of every copy of the move on both radios: merged, followed; Keys playing {:.0} ms after the switch", ms(back));
    assert!(back < 2000, "gap {:.0} ms", ms(back));
}

/// The keys2 pack of [`packs_follow_a_mix_moved_to_the_other_carrier`] over many loss seeds: Keys
/// playing again after the switch, in ms (a table for the labels merge, 2026-10-18).  A pack that
/// missed every copy of the announcement stays on A and never plays Keys again (`None`).
#[test]
#[ignore]
fn keys_after_a_move_over_loss_seeds() {
    for loss in [0.01, 0.03] {
        let (mut backs, mut heard) = (Vec::new(), Vec::new());
        for seed in 0..20u64 {
            let mut w = World::new();
            let k = w.lossy_pack_seeded("keys2", FA, 1, loss, 7 + 7919 * seed);
            w.run_to(6000);
            w.move_keys(true);
            let at = w.a.pump.pending_follow().unwrap().at;
            w.run_to(at + 9000);
            let (_, sw) = w.switched.unwrap();
            backs.push(w.packs[k].back_on(2, sw).map(ms));
            heard.push(!w.packs[k].retunes.is_empty());
        }
        let got: Vec<f64> = backs.iter().flatten().copied().collect();
        let mut sorted = got.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        std::eprintln!(
            "keys over seeds, loss {loss}: {} of {} back ({} heard the move and retuned); mean {:.0} ms, median {:.0}, max {:.0}; {:?}",
            got.len(),
            backs.len(),
            heard.iter().filter(|&&h| h).count(),
            got.iter().sum::<f64>() / got.len().max(1) as f64,
            sorted.get(sorted.len() / 2).copied().unwrap_or(f64::NAN),
            sorted.last().copied().unwrap_or(f64::NAN),
            backs.iter().map(|b| b.map(|x| x.round() as i64)).collect::<Vec<_>>()
        );
    }
}
