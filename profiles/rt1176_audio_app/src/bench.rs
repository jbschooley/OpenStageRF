// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rack's capacity on this M7 (cargo feature `capacity-bench`): instead of the idle main
//! loop, after an 8 s window for a USB update, this image measures, again and again:
//!
//! 1. **Codecs**: every link mode's codec and the lab/HQ presets, one encoder and one decoder
//!    over [`CODEC_PERIODS`] blocks of `osrf-app-m7-bench`'s programme (it makes the adaptive
//!    stereo codecs switch domain at every 250 ms section, so the worst block includes a
//!    switch), timed per block with the DWT: encode and decode mean / p99.9 / max.  States in
//!    DTCM.
//! 2. **Link**: `osrf-app-m7-bench`'s link runs (TxPump's streamed step into the stream PHY:
//!    bit packing, ChaCha20 keystream, Poly1305 tag, BCH, framing) per carrier-block, and the
//!    encode probe's split (put_group, tag, BCH, keystream).
//! 3. **Rack load against the SAI clock**: N stereo `standard` mixes on N/2 carriers (the real
//!    transmit path, as 2) run in step with SAI1's DMA: every 1 ms half buffer the main loop does
//!    three blocks' work (3 x 333 us) for every carrier, timed per half; a half whose work is
//!    still running when the next half completes is a miss.  The audio interrupt keeps playing
//!    the tone meanwhile.
//!
//! Codecs, link and the rack load are the same code the Teensy's m7-bench image runs
//! (branch m7-capacity-bench), so the numbers compare cycle for cycle.

use core::mem::MaybeUninit;
use core::sync::atomic::Ordering::Relaxed;

use osrf_app_m7_bench as mb;
use osrf_codec::fx::{FullbandAdpcmFx, SubbandAdpcmFx};
use osrf_codec::{Decoder, Encoder, GroupBits, GROUP};
use osrf_link_mode::Width;

use crate::{audio, time};

/// Blocks per codec run: 10 s of audio, 40 sections of the programme.
pub const CODEC_PERIODS: u32 = 30_000;
/// Seconds of each rack-load run.
pub const LOAD_SECONDS: u32 = 20;
/// Groups per block.
const GPB: usize = osrf_audio::GROUPS_PER_BLOCK;

/// Codec states in DTCM (.bss): eight sub-band states, or two of the HQ build's.
static mut DTCM_SLOTS: [MaybeUninit<mb::Slot>; 8] = [const { MaybeUninit::uninit() }; 8];
const _: () = assert!(
    2 * core::mem::size_of::<osrf_codec::hq::fx::SubbandAdpcmFx>() <= core::mem::size_of::<[mb::Slot; 8]>()
);
const _: () = assert!(core::mem::align_of::<osrf_codec::hq::fx::SubbandAdpcmFx>() <= core::mem::align_of::<mb::Slot>());

fn cyc() -> u32 {
    cortex_m::peripheral::DWT::cycle_count()
}

/// Which codec: the shipping fixed-point builds, or the HQ (10-bit) build.
#[derive(Clone, Copy)]
enum Kind {
    Sb(osrf_codec::sbadpcm::Config),
    Fb(osrf_codec::fullband::Config),
    Hq(osrf_codec::sbadpcm::Config),
}

struct CodecCase {
    name: &'static str,
    kind: Kind,
    mono: bool,
}

const fn sb(name: &'static str, cfg: osrf_codec::sbadpcm::Config, mono: bool) -> CodecCase {
    CodecCase { name, kind: Kind::Sb(cfg), mono }
}

const CASES: &[CodecCase] = {
    use osrf_codec::fullband::presets as fbp;
    use osrf_codec::sbadpcm::presets as p;
    &[
        sb("standard sb372hf_a stereo", p::SB372HF_A, false),
        sb("clear sb372hf_c stereo", p::SB372HF_C, false),
        sb("old standard sb372rs_m168 stereo", p::SB372RS_M168, false),
        sb("standard/clear mono sb192m_m168", p::SB192M_M168, true),
        sb("low_latency sb384as_t8 stereo", p::SB384AS_T8, false),
        sb("low_latency mono sb192m_t8", p::SB192M_T8, true),
        sb("range sb324as stereo", p::SB324AS, false),
        sb("range mono sb168m", p::SB168M, true),
        CodecCase { name: "direct fb384 stereo", kind: Kind::Fb(fbp::FB384), mono: false },
        CodecCase { name: "direct mono fb192m", kind: Kind::Fb(fbp::FB192M), mono: true },
        CodecCase { name: "HQ sb540rs_m168 stereo", kind: Kind::Hq(p::SB540RS_M168), mono: false },
        CodecCase { name: "HQ sb516rs_m168 stereo", kind: Kind::Hq(p::SB516RS_M168), mono: false },
        CodecCase { name: "HQ sb768rs_m168 stereo", kind: Kind::Hq(p::SB768RS_M168), mono: false },
        CodecCase { name: "HQ sb804rs_m168 stereo", kind: Kind::Hq(p::SB804RS_M168), mono: false },
    ]
};

/// The reports live in statics, not on the stack: the bench image's 48 KB stack shares DTCM
/// with eight codec states, and a report is ~8-12 KB.
/// In OCRAM (`.uninit`, cached): they are written only outside the timed intervals.
#[link_section = ".uninit.osrf_bench_pair"]
static mut PAIR: MaybeUninit<PairReport> = MaybeUninit::uninit();
#[link_section = ".uninit.osrf_bench_load"]
static mut LOAD_STATS: MaybeUninit<[mb::Stat; 4]> = MaybeUninit::uninit();

struct PairReport {
    enc: mb::Stat,
    dec: mb::Stat,
    bits_per_group: u32,
    switches: u32,
    checksum: u32,
}

/// One encoder and one decoder over `periods` blocks of the programme's mix 0, in the rack's
/// order (side info and resync field as the block starts, four groups), the decoder taking
/// the encoder's output as the pack does (resync field, side info, four groups).
#[inline(never)]
fn run_pair(r: &mut PairReport, enc: &mut dyn Encoder, dec: &mut dyn Decoder, mono: bool, periods: u32, clock: &mb::Clock, between: &mut dyn FnMut()) {
    *r = PairReport { enc: mb::Stat::new(64), dec: mb::Stat::new(64), bits_per_group: enc.bits_per_group(), switches: 0, checksum: 0 };
    let prog = mb::Program::SYNTH;
    let mut sum = mb::Fnv::NEW;
    let mut l = [[0i32; GROUP]; GPB];
    let mut rr = [[0i32; GROUP]; GPB];
    let mut bits = [GroupBits::EMPTY; GPB];
    let (mut ol, mut or) = ([0i32; GROUP], [0i32; GROUP]);
    for p in 0..periods {
        for g in 0..GPB {
            prog.group(0, p * GPB as u32 + g as u32, &mut l[g], &mut rr[g]);
            if mono {
                rr[g] = l[g];
            }
        }
        let t = clock.now();
        let side = enc.side_info();
        let field = enc.resync_field(p);
        for g in 0..GPB {
            bits[g] = enc.encode(&l[g], &rr[g]);
        }
        let te = clock.since(t);
        let t = clock.now();
        dec.apply_resync(p, field);
        dec.apply_side_info(side);
        for b in bits.iter() {
            dec.decode(*b, &mut ol, &mut or);
            sum.u32(ol[0] as u32 ^ or[GROUP - 1] as u32);
        }
        let td = clock.since(t);
        r.enc.add(te, p);
        r.dec.add(td, p);
        for b in bits.iter() {
            sum.bits(*b);
        }
        if p % 1000 == 999 {
            between();
        }
    }
    r.checksum = sum.0;
}

fn us_x10(cycles: u32, hz: u32) -> u32 {
    (cycles as u64 * 10_000_000 / hz as u64) as u32
}

/// Per mille of a 333 us block at `hz`.
fn permille(cycles: u32, hz: u32) -> u32 {
    let block = hz as u64 / 3000;
    (cycles as u64 * 1000 / block) as u32
}

#[inline(never)]
fn codec_case(c: &CodecCase, hz: u32, clock: &mb::Clock, between: &mut dyn FnMut()) {
    // SAFETY: single thread; one case at a time owns the slots
    let slots = unsafe { &mut *core::ptr::addr_of_mut!(DTCM_SLOTS) };
    // SAFETY: single thread; one case at a time owns the report; written whole before it is read
    let r = unsafe {
        let p = core::ptr::addr_of_mut!(PAIR).cast::<PairReport>();
        p.write(PairReport { enc: mb::Stat::new(64), dec: mb::Stat::new(64), bits_per_group: 0, switches: 0, checksum: 0 });
        &mut *p
    };
    match c.kind {
        Kind::Sb(cfg) => {
            let (a, b) = slots.split_at_mut(1);
            // SAFETY: a Slot holds a SubbandAdpcmFx (mb::Slot is their union), aligned
            let (sa, sb_) = unsafe {
                (&mut *(a[0].as_mut_ptr() as *mut MaybeUninit<SubbandAdpcmFx>), &mut *(b[0].as_mut_ptr() as *mut MaybeUninit<SubbandAdpcmFx>))
            };
            let e = SubbandAdpcmFx::new_in(sa, cfg);
            let d = SubbandAdpcmFx::new_in(sb_, cfg);
            run_pair(r, e, d, c.mono, CODEC_PERIODS, clock, between);
            r.switches = e.stereo_switches();
        }
        Kind::Fb(cfg) => {
            let (a, b) = slots.split_at_mut(1);
            // SAFETY: as above, the fullband state
            let (sa, sb_) = unsafe {
                (&mut *(a[0].as_mut_ptr() as *mut MaybeUninit<FullbandAdpcmFx>), &mut *(b[0].as_mut_ptr() as *mut MaybeUninit<FullbandAdpcmFx>))
            };
            let e = FullbandAdpcmFx::new_in(sa, cfg);
            let d = FullbandAdpcmFx::new_in(sb_, cfg);
            run_pair(r, e, d, c.mono, CODEC_PERIODS, clock, between);
        }
        Kind::Hq(cfg) => {
            use osrf_codec::hq::fx::SubbandAdpcmFx as Hq;
            let base = slots.as_mut_ptr() as *mut MaybeUninit<Hq>;
            // SAFETY: two HQ states fit the slots' storage (the const assert above), aligned
            let (sa, sb_) = unsafe { (&mut *base, &mut *base.add(1)) };
            let e = Hq::new_in(sa, cfg);
            let d = Hq::new_in(sb_, cfg);
            run_pair(r, e, d, c.mono, CODEC_PERIODS, clock, between);
            r.switches = e.stereo_switches();
        }
    }
    let (enc, dec) = (&r.enc, &r.dec);
    defmt::info!(
        "cap codec {=str} ({=u32} bits/group): per block encode mean {=u32} p99.9 {=u32} max {=u32} cyc ({=u32}.{=u32} us max, {=u32} permille of a block), decode mean {=u32} p99.9 {=u32} max {=u32} cyc ({=u32} permille max); {=u32} switches; checksum {=u32:#010x}",
        c.name, r.bits_per_group,
        enc.mean(), enc.quantile(999, 1000), enc.max, us_x10(enc.max, hz) / 10, us_x10(enc.max, hz) % 10, permille(enc.max, hz),
        dec.mean(), dec.quantile(999, 1000), dec.max, permille(dec.max, hz),
        r.switches, r.checksum
    );
    between();
}

/// A carriers run: `carriers` carriers of `mode` / `layout` on the real transmit path
/// (`mb::Carrier`: TxPump's streamed step into the stream PHY, as the Teensy's link runs).
/// `paced`: in step with SAI1 (three blocks' work for every carrier each 1 ms half buffer, for
/// [`LOAD_SECONDS`]; a half still working when the next one completes is a miss); otherwise
/// [`LINK_PERIODS`] periods back to back.  The carriers sit on the stack (~5 KB each), the
/// statistics in OCRAM: `mb::link_run` keeps its 16 KB report on the stack, too deep a chain
/// for this image's 48 KB stack beside eight DTCM codec states.
#[inline(never)]
fn carriers_run(name: &str, mode: &'static osrf_link_mode::LinkMode, layout: &'static [Width], carriers: usize, paced: bool, hz: u32, clock: &mb::Clock, between: &mut dyn FnMut()) {
    const MAX_CARRIERS: usize = 4;
    assert!(carriers <= MAX_CARRIERS);
    let per = layout.len();
    // SAFETY: single thread; this run owns the slots
    let slots = unsafe { &mut *core::ptr::addr_of_mut!(DTCM_SLOTS) };
    let prog = mb::Program::SYNTH;
    let probe0: [u32; 5] = core::array::from_fn(|i| osrf_audio::ENCODE_PROBE[i].load(Relaxed));
    mb::with_codecs(mb::Cfg::of(mode, layout[0]), per * carriers, slots, |codecs| {
        let mut rest = codecs;
        let mut arr: [MaybeUninit<mb::Carrier>; MAX_CARRIERS] = [const { MaybeUninit::uninit() }; MAX_CARRIERS];
        for (i, a) in arr.iter_mut().enumerate().take(carriers) {
            let (mine, more) = rest.split_at_mut(per);
            rest = more;
            a.write(mb::Carrier::new(i as u32, mode, layout, mine, prog, *clock));
        }
        // SAFETY: the first `carriers` written above; dropped below
        let cs = unsafe { core::slice::from_raw_parts_mut(arr.as_mut_ptr() as *mut mb::Carrier, carriers) };
        let half_cycles = hz / 1000;
        // per 1 ms half (three blocks of every carrier), per block (every carrier), the link
        // work per carrier-block (step less encoders and feed), and the bench's feed per block
        // SAFETY: single thread; this run owns the statics; written whole before use
        let [half, block, link, feed] = unsafe {
            let p = core::ptr::addr_of_mut!(LOAD_STATS).cast::<[mb::Stat; 4]>();
            p.write([mb::Stat::new(half_cycles / 512 + 1), mb::Stat::new(half_cycles / 1536 + 1), mb::Stat::new(32), mb::Stat::new(16)]);
            &mut *p
        };
        let (mut misses, mut halves, mut periods) = (0u32, 0u32, 0u32);
        let start = time::now_us();
        let mut seen = audio::HALVES.load(Relaxed);
        loop {
            if paced {
                if time::now_us().wrapping_sub(start) >= LOAD_SECONDS * 1_000_000 {
                    break;
                }
                // the next half buffer, then its three blocks
                while audio::HALVES.load(Relaxed) == seen {}
                seen = audio::HALVES.load(Relaxed);
            } else if periods >= LINK_PERIODS {
                break;
            }
            let t = clock.now();
            for _ in 0..3 {
                let tb = clock.now();
                let mut fed = 0;
                for c in cs.iter_mut() {
                    let (st, en, fe) = c.step(clock);
                    link.add(st.saturating_sub(en + fe), periods);
                    fed += fe;
                }
                block.add(clock.since(tb), periods);
                feed.add(fed, periods);
                periods += 1;
            }
            let d = clock.since(t);
            if paced && audio::HALVES.load(Relaxed) != seen {
                misses += 1;
            }
            half.add(d, halves);
            halves += 1;
            // the logger and the USB requests in what is left of the half (not timed)
            if halves % 50 == 0 {
                between();
            }
        }
        let probe: [u32; 5] = core::array::from_fn(|i| osrf_audio::ENCODE_PROBE[i].load(Relaxed).wrapping_sub(probe0[i]));
        let mut sum = mb::Fnv::NEW;
        let mut words = 0u32;
        let bytes = cs[0].pump.plan().bytes() as u32;
        for c in cs.iter_mut() {
            let port = c.phy.port();
            words += port.words;
            sum.u32(port.sum.0);
            // SAFETY: each written once, dropped once
            unsafe { core::ptr::drop_in_place(c) };
        }
        let pm = |c: u32| (c as u64 * 1000 / half_cycles as u64) as u32;
        let nb = probe[4].max(1);
        defmt::info!(
            "cap link {=str}: per carrier-block link mean {=u32} p99.9 {=u32} max {=u32} cyc; probe per block: put_group {=u32} tag {=u32} BCH {=u32} keystream {=u32} ({=u32} blocks); bench feed per block mean {=u32}; {=u32} words, {=u32} B/block, checksum {=u32:#010x}",
            name, link.mean(), link.quantile(999, 1000), link.max,
            probe[0] / nb, probe[1] / nb, probe[2] / nb, probe[3] / nb, probe[4], feed.mean(), words, bytes, sum.0
        );
        defmt::info!(
            "cap load {=str} ({=u32} mixes, {=u32} carriers, {=str}): per block (all carriers) mean {=u32} p99.9 {=u32} max {=u32} cyc = {=u32} / {=u32} / {=u32} permille of a block; per 1 ms half mean {=u32} p99 {=u32} p99.9 {=u32} max {=u32} permille; {=u32} halves, {=u32} misses",
            name, (per * carriers) as u32, carriers as u32, if paced { "paced by SAI1" } else { "back to back" },
            block.mean(), block.quantile(999, 1000), block.max, permille(block.mean(), hz), permille(block.quantile(999, 1000), hz), permille(block.max, hz),
            pm(half.mean()), pm(half.quantile(99, 100)), pm(half.quantile(999, 1000)), pm(half.max), halves, misses
        );
        between();
        if paced {
            // the per-half histogram in 1 % steps of the half (non-empty steps only)
            let mut hist = [0u32; 101];
            for (i, &n) in half.hist.iter().enumerate() {
                if n != 0 {
                    let c = if i == mb::HIST { half.max } else { i as u32 * half.width };
                    hist[(pm(c) / 10).min(100) as usize] += n;
                }
            }
            for (i, &n) in hist.iter().enumerate() {
                if n != 0 {
                    defmt::info!("cap load {=str} histogram: {=u32}-{=u32} % of the half: {=u32} halves", name, i as u32, i as u32 + 1, n);
                }
            }
            between();
        }
    });
}

/// Periods of a back-to-back link run (10 s of blocks).
pub const LINK_PERIODS: u32 = 30_000;

/// Run the bench forever; `hz` the M7's clock as measured; `between` services the logger and
/// the USB requests (a firmware update can still arrive) outside the timed intervals;
/// `pass_start` runs as each pass starts, with its number (the dual-core image switches the M4's
/// NOR writes there).
pub fn run(hz: u32, between: &mut dyn FnMut(), pass_start: &mut dyn FnMut(u32)) -> ! {
    use osrf_link_mode::{DIRECT, DUAL_STEREO, QUAD_MONO, STANDARD};
    let clock = mb::Clock::calibrated(cyc);
    let mut pass = 0u32;
    loop {
        pass += 1;
        pass_start(pass);
        // SAFETY: a read of the SCB's CCR (IC bit 17, DC bit 16)
        let ccr = unsafe { core::ptr::read_volatile(0xE000_ED14 as *const u32) };
        defmt::info!(
            "cap bench pass {=u32}: M7 {=u32} Hz, I-cache {=u32} D-cache {=u32}, DWT read overhead {=u32} cyc; DTCM slots {=usize:#010x}, rodata probe {=usize:#010x}",
            pass, hz, ccr >> 17 & 1, ccr >> 16 & 1, clock.overhead,
            core::ptr::addr_of!(DTCM_SLOTS) as usize, mb::program::rodata_probe()
        );
        between();
        match osrf_codec::fx::dsp_self_test() {
            Some(true) => defmt::info!("DSP primitives: assembly matches the portable definitions"),
            Some(false) => defmt::error!("DSP primitives: MISMATCH between assembly and portable definitions"),
            None => defmt::warn!("DSP primitives: portable build (no DSP extension)"),
        }
        between();
        for c in CASES {
            codec_case(c, hz, &clock, between);
        }
        // the link per carrier, back to back (the Teensy's link runs)
        carriers_run("standard 2 stereo", &STANDARD, &DUAL_STEREO, 1, false, hz, &clock, between);
        carriers_run("direct 2 stereo", &DIRECT, &DUAL_STEREO, 1, false, hz, &clock, between);
        carriers_run("standard 4 mono", &STANDARD, &QUAD_MONO, 1, false, hz, &clock, between);
        // the rack load against SAI1: 2, 4, 6, 8 stereo standard mixes
        for (carriers, name) in [(1, "standard 2 stereo"), (2, "standard 4 stereo"), (3, "standard 6 stereo"), (4, "standard 8 stereo")] {
            carriers_run(name, &STANDARD, &DUAL_STEREO, carriers, true, hz, &clock, between);
        }
        defmt::info!("cap bench pass {=u32} done", pass);
        let t = time::now_us();
        while time::now_us().wrapping_sub(t) < 3_000_000 {
            between();
        }
    }
}
