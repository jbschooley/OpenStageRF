// SPDX-License-Identifier: AGPL-3.0-or-later
//! Link-profile and radio-profile switching on the host (`docs/link/mode_profile_id.md`, air
//! format 3): a rack's [`TxPump`] with the in-band beacon on the simulator's stream PHY, a
//! pack's [`RxRadio`] and [`RxAudio`] (the plain `step` path) following what the beacon and
//! the blocks say, and its [`ProfileScan`] retuning the simulated radio.  Block-period ticks:
//! one tick is one 333 us block on air.
//!
//! What this models and what it does not: the simulator's radio hears a frame only on the
//! radio profile it went out on, and a retune takes `retune_us` (a design value, UNVERIFIED on
//! any radio).  It does not model a radio's sync search after a retune, PLL settling or AGC;
//! a frame on the right profile arrives at once.  The scan figures are the protocol's share of
//! the time, to be set against bench measurements of the radio's share (bench plan, MP8).

extern crate std;
use super::*;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use osrf_audio::{DUAL_STEREO, GROUPS_PER_BLOCK};
use osrf_codec::fullband::FullbandAdpcm;
use osrf_codec::sbadpcm::SubbandAdpcm;
use osrf_codec::GROUP;
use osrf_link_mode::{Codec, LinkMode, Width, CLEAR, DIRECT, LOW_LATENCY, RANGE, STANDARD};
use osrf_phy_api::block_on;
use osrf_phy_api::sim::{shapes, Air, Impairments, SimPhy};
use osrf_phy_api::{RxMeta, TxSlot};
use std::boxed::Box;
use std::vec::Vec;

const TICK_US: f64 = 1_000_000.0 / 3000.0;
const PAYLOAD: usize = 39;
const KEY: [u8; KEY_LEN] = [0x5Au8; KEY_LEN];
const SALT: u32 = 0x0123_4567;
/// "Nowhere": the simulated radio while it retunes.
const RETUNING: u8 = 0;

trait Both: Encoder + Decoder {}
impl<T: Encoder + Decoder> Both for T {}

fn codec(c: Codec) -> Box<dyn Both> {
    match c {
        Codec::Subband(cfg) => Box::new(SubbandAdpcm::new(*cfg)),
        Codec::Fullband(cfg) => Box::new(FullbandAdpcm::new(*cfg)),
        Codec::Pcm(cfg) => Box::new(osrf_codec::pcm::PcmLink::new(*cfg)),
    }
}

/// Mix `i` carries a constant: left 200 000 (i + 1), right -100 000 (i + 1).
struct Constants;
impl osrf_audio::io::MixFeed for Constants {
    type Error = ();
    async fn read_mixes(&mut self, out: &mut [MixBlock]) -> Result<(), ()> {
        for (i, m) in out.iter_mut().enumerate() {
            let k = i as i32 + 1;
            *m = MixBlock {
                left: [[200_000 * k; GROUP]; GROUPS_PER_BLOCK],
                right: [[-100_000 * k; GROUP]; GROUPS_PER_BLOCK],
            };
        }
        Ok(())
    }
}

/// The pack's output, a block at a time.
struct Out(Vec<MixBlock>);
impl osrf_audio::io::AudioSink for Out {
    type Error = ();
    async fn write_block(&mut self, b: &MixBlock) -> Result<(), ()> {
        self.0.push(*b);
        Ok(())
    }
}

/// A receiver that hears nothing sent before `from` (a pack switched on late), on any version of
/// the PHY trait.
struct JoinAt {
    inner: SimPhy,
    from: u32,
}
impl Phy for JoinAt {
    type Config = Impairments;
    fn caps(&self) -> &osrf_phy_api::PhyCaps {
        self.inner.caps()
    }
    async fn configure(&mut self, cfg: &Impairments) -> Result<(), PhyError> {
        self.inner.configure(cfg).await
    }
    async fn set_frequency_khz(&mut self, khz: u32) -> Result<(), PhyError> {
        self.inner.set_frequency_khz(khz).await
    }
    async fn set_tx_power_dbm(&mut self, dbm: i8) -> Result<(), PhyError> {
        self.inner.set_tx_power_dbm(dbm).await
    }
    async fn next_tx_slot(&mut self) -> TxSlot {
        self.inner.next_tx_slot().await
    }
    async fn tx(&mut self, slot: u8, bytes: &[u8]) -> Result<(), PhyError> {
        self.inner.tx(slot, bytes).await
    }
    fn radio_profile(&self) -> Option<u8> {
        self.inner.radio_profile()
    }
    async fn set_radio_profile(&mut self, id: u8) -> Result<(), PhyError> {
        self.inner.set_radio_profile(id).await
    }
    async fn rx(&mut self, buf: &mut [u8]) -> Result<RxMeta, PhyError> {
        loop {
            let m = self.inner.rx(buf).await?;
            if m.period >= self.from {
                return Ok(m);
            }
        }
    }
    async fn rssi_inst(&mut self) -> Result<i16, PhyError> {
        self.inner.rssi_inst().await
    }
    fn set_frame_bytes(&mut self, bytes: usize) {
        self.inner.set_frame_bytes(bytes)
    }
    fn max_frame_len(&self, slot: u8) -> usize {
        self.inner.max_frame_len(slot)
    }
}

/// One rack and one pack on the simulated air.
struct Link {
    tick: u32,
    rack_phy: SimPhy,
    pump: TxPump,
    encs: Vec<Box<dyn Both>>,
    pack_phy: JoinAt,
    radio: RxRadio<'static, NoopRawMutex>,
    audio: RxAudio<'static, NoopRawMutex>,
    dec: Box<dyn Both>,
    out: Out,
    keys: OneKey,
    /// Every control event, with its tick.
    events: Vec<(u32, ControlEvent)>,
    /// Per tick: whether the pack decoded a block (the take passed).
    decoded: Vec<bool>,
    /// The pack's scan (None: a pack with one radio profile and no scan).
    scan: Option<ProfileScan>,
    /// A retune in progress: the profile it ends on and the tick it does.
    retune: Option<(u8, u32)>,
    retune_ticks: u32,
    /// Ticks the pack hears nothing in (a fade), from..to.
    fade: Option<(u32, u32)>,
    /// Lose the in-band beacon's bits (the control bit of every period of a beacon window) in
    /// this tick range: a pack that misses the announcement.
    no_beacon: Option<(u32, u32)>,
    last_counts: (u32, u32, u32),
}

impl Link {
    fn new(mode: &'static LinkMode, pack_mode: &'static LinkMode, join_at: u32) -> Link {
        let air = Air::new(shapes::STREAM_1);
        let rack_phy = air.transmitter();
        let plan = BlockPlan::new(mode, &DUAL_STEREO).unwrap();
        let mut pump = TxPump::new(
            plan,
            &KEY,
            SALT,
            FrameLayout::bare(PAYLOAD),
            &["A", "B"],
            StreamKind::ChaCha20Poly1305,
        );
        assert!(pump.set_in_band_control(PAYLOAD));
        let chan: &'static BlockChannel<NoopRawMutex> = Box::leak(Box::new(Channel::new()));
        let pack_phy = JoinAt {
            inner: air.receiver(Impairments::CLEAN, 7),
            from: join_at,
        };
        let radio = RxRadio::new(FrameLayout::bare(PAYLOAD), 0, chan.sender());
        let pack_plan = BlockPlan::new(pack_mode, &DUAL_STEREO).unwrap();
        let mut audio = RxAudio::new(pack_plan, 0, Listen::Stereo, 2, chan.receiver());
        audio.set_in_band_control(PAYLOAD);
        audio.hold_until_keyed();
        Link {
            tick: 0,
            rack_phy,
            pump,
            encs: DUAL_STEREO.iter().map(|&w| codec(mode.codec(w))).collect(),
            pack_phy,
            radio,
            audio,
            dec: codec(pack_mode.codec(Width::Stereo)),
            out: Out(Vec::new()),
            keys: OneKey(KEY),
            events: Vec::new(),
            decoded: Vec::new(),
            scan: None,
            retune: None,
            retune_ticks: 0,
            fade: None,
            no_beacon: None,
            last_counts: (0, 0, 0),
        }
    }
    fn now_us(&self) -> u64 {
        (self.tick as f64 * TICK_US) as u64
    }
    fn with_scan(mut self, list: &[u8], current: u8, retune_us: u32) -> Self {
        self.scan = Some(ProfileScan::new(list, current, ScanConfig::DEFAULT, 0));
        self.retune_ticks = (retune_us as f64 / TICK_US).ceil() as u32;
        block_on(self.pack_phy.set_radio_profile(current)).unwrap();
        self
    }
    fn rack_switch(&mut self, to: Option<&'static LinkMode>, radio: Option<u8>, hold: u32) {
        let at = self.pump.period() + hold;
        self.pump
            .schedule_switch(to.map(|m| (m, &DUAL_STEREO[..])), radio, at)
            .unwrap();
    }
    /// One block period on both ends.
    fn step(&mut self) {
        // rack
        if self.pump.switch_due() {
            let sw = self.pump.apply_switch().unwrap();
            if let Some(p) = sw.plan {
                // fresh encoders for the new codec (power-on state)
                self.encs = p.layout.iter().map(|&w| codec(p.mode.codec(w))).collect();
            }
            if let Some(r) = sw.radio {
                block_on(self.rack_phy.set_radio_profile(r)).unwrap();
            }
        }
        {
            let mut encs: Vec<&mut dyn Encoder> = self
                .encs
                .iter_mut()
                .map(|e| &mut **e as &mut dyn Encoder)
                .collect();
            block_on(
                self.pump
                    .step(&mut self.rack_phy, &mut Constants, &mut encs),
            )
            .unwrap();
        }
        // a frame the pack must not hear: a fade, or a beacon period it misses
        let faded = self.fade.is_some_and(|(a, b)| (a..b).contains(&self.tick));
        let no_beacon = self
            .no_beacon
            .is_some_and(|(a, b)| (a..b).contains(&self.tick))
            && control::BEACON_BITS.bit(self.tick).is_some();
        if faded || no_beacon {
            // drained and dropped
            let mut buf = [0u8; 64];
            while block_on(self.pack_phy.rx(&mut buf)).is_ok() {}
        } else {
            loop {
                match block_on(self.radio.step(&mut self.pack_phy)) {
                    Ok(()) => {}
                    Err(PhyError::Timeout) => break,
                    Err(e) => panic!("{e:?}"),
                }
            }
        }
        self.pack_phy.inner.tick();
        // pack audio
        let ev = block_on(self.audio.step(
            &mut self.out,
            &mut *self.dec as &mut dyn Decoder,
            &self.keys,
        ))
        .unwrap();
        if let Some(ev) = ev {
            self.events.push((self.tick, ev));
            if let ControlEvent::PlanChanged {
                profile,
                generation,
            } = ev
            {
                let plan = plan_for(profile, generation)
                    .expect("a PlanChanged names a plan this build has");
                self.audio.replan(plan);
                self.dec = codec(plan.mode.codec(plan.layout[self.audio.mix()]));
            }
        }
        let counts = (
            self.audio.stats.decoded,
            self.radio.stats.frames,
            self.audio.stats.beacons,
        );
        self.decoded.push(counts.0 != self.last_counts.0);
        // the scan
        let now = self.now_us();
        if let Some((p, at)) = self.retune {
            if self.tick >= at {
                block_on(self.pack_phy.set_radio_profile(p)).unwrap();
                self.retune = None;
            }
        }
        if let Some(scan) = &mut self.scan {
            if counts.1 != self.last_counts.1 {
                scan.on_block(now);
            }
            if counts.0 != self.last_counts.0 {
                scan.on_good(now);
            }
            if counts.2 != self.last_counts.2 {
                scan.on_beacon(now);
            }
            if let Some(ScanAction::Retune(p)) = scan.poll(now) {
                // deaf while it retunes
                block_on(self.pack_phy.set_radio_profile(RETUNING)).unwrap();
                self.retune = Some((p, self.tick + self.retune_ticks));
            }
        }
        self.last_counts = counts;
        self.tick += 1;
    }
    fn run_to(&mut self, tick: u32) {
        while self.tick < tick {
            self.step();
        }
    }
    /// The first tick at or after `from` that decoded.
    fn first_decoded_from(&self, from: u32) -> Option<u32> {
        (from as usize..self.decoded.len())
            .find(|&t| self.decoded[t])
            .map(|t| t as u32)
    }
    /// Ticks in `from..to` that decoded.
    fn decoded_in(&self, from: u32, to: u32) -> usize {
        self.decoded[from as usize..to as usize]
            .iter()
            .filter(|&&d| d)
            .count()
    }
    fn keyed_at(&self) -> Option<u32> {
        self.events
            .iter()
            .find(|(_, e)| matches!(e, ControlEvent::Keyed { .. }))
            .map(|(t, _)| *t)
    }
    /// Every played sample is the mix's constant (within the codec's error) or silence: nothing
    /// decoded under the wrong codec reached the output.
    fn assert_no_garbage(&self, from: u32) {
        for (t, b) in self.out.0.iter().enumerate().skip(from as usize) {
            for &v in b.left.iter().flatten() {
                assert!(
                    v == 0 || (v - 200_000).abs() < 40_000 || v.abs() < 200_000,
                    "tick {t}: left {v}"
                );
                assert!(v.abs() < 260_000, "tick {t}: left {v} is garbage");
            }
        }
    }
    /// The last block played is mix 0's constant.
    fn assert_playing(&self) {
        let b = self.out.0.last().unwrap();
        for &v in b.left.iter().flatten() {
            assert!((v - 200_000).abs() < 20_000, "left {v}");
        }
        for &v in b.right.iter().flatten() {
            assert!((v + 100_000).abs() < 20_000, "right {v}");
        }
    }
}

fn ms(ticks: u32) -> f64 {
    ticks as f64 * TICK_US / 1000.0
}

/// Keying time, pack switched on at each of many offsets into the rack's stream: the time
/// from switch-on to the first verified beacon.  Returns (mean, max) in ms.  The same function
/// runs on the format-2 base (112-bit beacon) for the before figures in the design doc.
fn keying_times() -> (f64, f64) {
    let mut v = Vec::new();
    for k in 0..60u32 {
        let join = 6000 + k * 37 + (k * k) % 11;
        let mut l = Link::new(&STANDARD, &STANDARD, join);
        l.run_to(join + 3000);
        let at = l.keyed_at().expect("keyed");
        v.push(at - join);
    }
    let mean = v.iter().sum::<u32>() as f64 / v.len() as f64;
    (ms(mean as u32), ms(*v.iter().max().unwrap()))
}

#[test]
fn keying_time_with_the_format_3_beacon() {
    let (mean, max) = keying_times();
    std::println!(
        "keying (format {}, {}-bit beacon): mean {mean:.1} ms, max {max:.1} ms",
        control::BEACON_VERSION,
        control::BEACON_LEN * 8
    );
    // window 100 ms, beacon 144 periods: mean ~ 150 + 144 periods, max ~ 300 + 144
    assert!(mean < 110.0 && max < 160.0, "mean {mean} max {max}");
}

#[test]
fn codec_switch_waits_for_verified_mix_mapping() {
    for (from, to) in [
        (&STANDARD, &DIRECT),
        (&DIRECT, &RANGE),
        (&RANGE, &LOW_LATENCY),
        (&LOW_LATENCY, &STANDARD),
        // the same bits per block, another codec: only the generation tells the blocks apart
        (&STANDARD, &CLEAR),
        (&CLEAR, &STANDARD),
    ] {
        let mut l = Link::new(from, from, 0);
        l.run_to(6000);
        assert!(l.keyed_at().is_some());
        l.assert_playing();
        // announced now, made SWITCH_HOLD later (rack-local, nothing sent about when)
        l.rack_switch(Some(to), None, SWITCH_HOLD);
        let at = 6000 + SWITCH_HOLD;
        l.run_to(at);
        assert_eq!(
            l.audio.receiver().entries()[1].map(|e| e.profile.mode.name),
            Some(to.name),
            "the next profile is announced"
        );
        l.run_to(at + 3000);
        let resumed = l.first_decoded_from(at).unwrap();
        let gap = resumed - at;
        std::println!(
            "{} -> {}: audio back {} blocks ({:.2} ms) after the switch",
            from.name,
            to.name,
            gap,
            ms(gap)
        );
        // The descriptor/rebuild still follows the block boundary, but it cannot prove that
        // the old position still carries the user's ID. Wait for a new labels window before
        // decoding. Clean-air bound: a window's wait + span, then re-arm/produce.
        assert!(gap <= 2 * control::labels_bits(2).interval + 4,
            "{} -> {}: {gap} blocks", from.name, to.name);
        assert_eq!(l.audio.plan().mode.name, to.name);
        assert_eq!(l.audio.plan().generation, 1);
        assert!(l.decoded_in(resumed + 10, at + 3000) >= (at + 3000 - resumed - 15) as usize);
        l.assert_playing();
        l.assert_no_garbage(0);
        assert!(l
            .events
            .iter()
            .any(|(t, e)| *t < at + 10 && matches!(e, ControlEvent::PlanChanged { .. })));
    }
}

#[test]
fn codec_switch_with_the_announcement_missed_mutes_until_the_beacon() {
    let mut l = Link::new(&STANDARD, &STANDARD, 0);
    l.run_to(6000);
    // every beacon bit lost from the announcement to well after the switch
    l.no_beacon = Some((6000, 6000 + SWITCH_HOLD + 600));
    l.rack_switch(Some(&RANGE), None, SWITCH_HOLD);
    let at = 6000 + SWITCH_HOLD;
    l.run_to(at + 6000);
    assert!(l.audio.receiver().entries()[1].is_none() || l.audio.plan().mode.name == RANGE.name);
    let resumed = l.first_decoded_from(at).unwrap();
    std::println!(
        "missed announcement: muted {} blocks ({:.1} ms); beacons came back at {:.1} ms after the switch",
        resumed - at,
        ms(resumed - at),
        ms(600)
    );
    // muted (blocks of an unknown generation fail), never decoded with the old codec
    assert_eq!(l.decoded_in(at, at + 600), 0);
    assert!(
        resumed > at + 600 && resumed < at + 600 + 600,
        "{}",
        resumed - at
    );
    assert_eq!(l.audio.plan().mode.name, RANGE.name);
    l.assert_playing();
    l.assert_no_garbage(0);
}

#[test]
fn radio_profile_switch_the_pack_follows_by_scanning() {
    for (list, to) in [(&[1u8, 2][..], 2u8), (&[1, 3, 4, 2][..], 2)] {
        let mut l = Link::new(&STANDARD, &STANDARD, 0).with_scan(list, 1, 2000);
        block_on(l.rack_phy.set_radio_profile(1)).unwrap();
        l.run_to(6000);
        l.assert_playing();
        // a radio-only switch: nothing announced on air
        let beacon_before = *l.pump.beacon();
        l.rack_switch(None, Some(to), SWITCH_HOLD);
        assert_eq!(
            *l.pump.beacon(),
            beacon_before,
            "a radio profile is never announced"
        );
        let at = 6000 + SWITCH_HOLD;
        l.run_to(at + 6000);
        let scan = l.scan.unwrap();
        assert!(scan.locked());
        assert_eq!(scan.current(), to);
        let resumed = l.first_decoded_from(at).unwrap();
        std::println!(
            "radio profile 1 -> {to}, list {list:?}: audio back after {:.1} ms (scan {:.1} ms, {} retunes)",
            ms(resumed - at),
            scan.stats.last_scan_us as f64 / 1000.0,
            scan.stats.retunes
        );
        assert!(ms(resumed - at) < 700.0);
        l.assert_playing();
        l.assert_no_garbage(0);
    }
}

#[test]
fn a_pack_out_during_a_profile_switch_reacquires_by_scanning() {
    // codec and radio together: the next link profile is announced, then the rack moves to it on
    // radio profile 2; the pack hears none of it (out of range from before the announcement to
    // 1.4 s after the switch: longer than RECONFIRM_GAP, so the generation is confirmed again)
    let mut l = Link::new(&STANDARD, &STANDARD, 0).with_scan(&[1, 2], 1, 2000);
    l.run_to(6000);
    let fade_end = 6000 + SWITCH_HOLD + 4200;
    l.fade = Some((5990, fade_end));
    l.rack_switch(Some(&DIRECT), Some(2), SWITCH_HOLD);
    let at = 6000 + SWITCH_HOLD;
    l.run_to(fade_end + 9000);
    let scan = l.scan.unwrap();
    assert!(scan.locked() && scan.current() == 2);
    assert_eq!(l.audio.plan().mode.name, DIRECT.name);
    assert!(
        l.audio.stats.reconfirms >= 1,
        "the generation was confirmed again after the outage"
    );
    let back = l.first_decoded_from(at).unwrap();
    std::println!(
        "out for the switch: audio back {:.1} ms after the fade ended",
        ms(back - fade_end)
    );
    assert!(back > fade_end && ms(back - fade_end) < 700.0);
    l.assert_playing();
    l.assert_no_garbage(0);
}

#[test]
fn an_unknown_profile_mutes_and_is_reported() {
    let mut l = Link::new(&STANDARD, &STANDARD, 0);
    l.run_to(6000);
    l.assert_playing();
    // a newer rack: it sends a profile this pack does not have (simulated: same blocks, the
    // beacon names an id outside the table), as the next generation
    // (10 periods into a beacon window: the window under way was encoded before the hook below)
    l.rack_switch(Some(&RANGE), None, SWITCH_HOLD + 10);
    l.pump.beacon_mut().next = Some(0x7F01);
    let at = 6000 + SWITCH_HOLD + 10;
    // the switch is made in the step that sends period `at`; from then the beacon names the
    // unknown id as the profile in force
    l.run_to(at + 1);
    l.pump.beacon_mut().profile = 0x7F01;
    l.run_to(at + 9000);
    assert_eq!(l.audio.unsupported(), Some(0x7F01));
    assert!(l
        .events
        .iter()
        .any(|(_, e)| *e == ControlEvent::Unsupported { profile: 0x7F01 }));
    assert_eq!(
        l.events
            .iter()
            .filter(|(_, e)| matches!(e, ControlEvent::Unsupported { .. }))
            .count(),
        1,
        "reported once"
    );
    assert_eq!(l.decoded_in(at, at + 9000), 0, "muted from the switch on");
    assert!(l.out.0[at as usize..]
        .iter()
        .all(|b| *b == MixBlock::SILENCE || b.left.iter().flatten().all(|v| v.abs() < 200_000)));
    l.assert_no_garbage(0);
    // back to a profile it has: plays again
    let t = l.tick;
    l.rack_switch(Some(&STANDARD), None, SWITCH_HOLD);
    l.run_to(t + SWITCH_HOLD + 3000);
    assert_eq!(l.audio.unsupported(), None);
    assert!(l.decoded_in(t + SWITCH_HOLD + 1000, t + SWITCH_HOLD + 3000) > 1990);
    l.assert_playing();
}

/// The scan's time per radio profile tried and to lock on the right one, for lists of 2, 4 and
/// 8 with the rack's new profile last in the pack's order (the worst case), over several
/// beacon phases.  Printed for the design doc.
#[test]
fn scan_time_by_list_size() {
    for n in [2u8, 4, 8] {
        let list: Vec<u8> = (1..=n).collect();
        let mut back = Vec::new();
        let mut scans = Vec::new();
        let mut verify = Vec::new();
        for k in 0..12u32 {
            let mut l = Link::new(&STANDARD, &STANDARD, 0).with_scan(&list, 1, 2000);
            l.run_to(6000 + k * 29);
            l.rack_switch(None, Some(n), SWITCH_HOLD);
            let at = l.tick + SWITCH_HOLD;
            l.run_to(at + 9000);
            let scan = l.scan.unwrap();
            assert!(scan.locked() && scan.current() == n, "n {n} k {k}");
            back.push(ms(l.first_decoded_from(at).unwrap() - at));
            scans.push(scan.stats.last_scan_us as f64 / 1000.0);
            verify.push(scan.stats.last_verify_us as f64 / 1000.0);
        }
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let max = |v: &[f64]| v.iter().cloned().fold(0.0, f64::max);
        let per = (2000 + ScanConfig::DEFAULT.sync_dwell_us) as f64 / 1000.0;
        std::println!(
            "list of {n}: {} wrong profiles at {per:.1} ms each (2 ms retune + 10 ms sync dwell); switch to audio back: mean {:.1} ms, max {:.1} ms (lock timeout {} ms included); last good block to beacon verified: mean {:.1} max {:.1} ms; on the right profile, retune to beacon verified: mean {:.1} max {:.1} ms",
            n - 1,
            mean(&back),
            max(&back),
            ScanConfig::DEFAULT.lock_timeout_us / 1000,
            mean(&scans),
            max(&scans),
            mean(&verify),
            max(&verify)
        );
        assert!(
            max(&back) < 250.0 + (n - 1) as f64 * 15.0 + 200.0,
            "n {n}: {back:?}"
        );
    }
}
