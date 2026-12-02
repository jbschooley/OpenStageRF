// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! How much of the CPU one mix costs (plan step C measurement, the
//! number that sizes the rack): every shipping preset, in its float and
//! fixed-point builds, encodes and decodes [`BLOCKS`] blocks of a
//! pre-generated two-tone signal with a slow sweep; the DWT cycle counter
//! times the codec alone and the result is cycles per stereo sample and
//! percent of one core at the given clock.  The encoder figure is the
//! rack's cost per mix, the decoder figure the pack's; the rack also runs
//! the transport and AES-CTR, which are small next to the codec.
//! Results 2026-09-13 in `hardware/estimates.md` (`git show c3cd433:hardware/estimates.md`; the
//! hardware moved to the OpenStageRF-Hardware repo).

use osrf_audio::GROUPS_PER_BLOCK;
use osrf_codec::fullband::{presets as fb, FullbandAdpcm};
use osrf_codec::fx::SubbandAdpcmFx;
use osrf_codec::sbadpcm::{presets as sb, SubbandAdpcm};
use osrf_codec::{Decoder, Encoder, Group, FULL_SCALE, GROUP};

/// Blocks per preset: one second of audio.
pub const BLOCKS: u32 = 3000;
/// Air time of one block.
pub const BLOCK_US: u32 = 333;

/// A deterministic test signal: two tones and a slow sweep, ±0.5 FS.
fn signal(n: u32, left: &mut Group, right: &mut Group) {
    for i in 0..GROUP {
        let t = (n as usize * GROUP + i) as f32 / 48_000.0;
        let a = sinf(t * 440.0 * core::f32::consts::TAU);
        let b = sinf(t * 3_100.0 * core::f32::consts::TAU);
        let s = sinf(t * (200.0 + 50.0 * t) * core::f32::consts::TAU);
        left[i] = ((0.3 * a + 0.15 * b + 0.05 * s) * FULL_SCALE as f32) as i32;
        right[i] = ((0.3 * a - 0.15 * b + 0.05 * s) * FULL_SCALE as f32) as i32;
    }
}

fn sinf(x: f32) -> f32 {
    let mut x = x % core::f32::consts::TAU;
    if x > core::f32::consts::PI {
        x -= core::f32::consts::TAU;
    }
    let x2 = x * x;
    x * (1.0
        - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0)))))
}

/// Signal buffer: this many blocks, generated once and cycled through.
const SIG_BLOCKS: usize = 64;

struct Signal {
    l: [[Group; GROUPS_PER_BLOCK]; SIG_BLOCKS],
    r: [[Group; GROUPS_PER_BLOCK]; SIG_BLOCKS],
}

static mut SIGNAL: Signal = Signal {
    l: [[[0; GROUP]; GROUPS_PER_BLOCK]; SIG_BLOCKS],
    r: [[[0; GROUP]; GROUPS_PER_BLOCK]; SIG_BLOCKS],
};

fn fill_signal() -> &'static Signal {
    // SAFETY: filled once before any reader exists, single core, single task.
    let sig = unsafe { &mut *core::ptr::addr_of_mut!(SIGNAL) };
    let mut n = 0u32;
    for b in 0..SIG_BLOCKS {
        for g in 0..GROUPS_PER_BLOCK {
            signal(n, &mut sig.l[b][g], &mut sig.r[b][g]);
            n += 1;
        }
    }
    sig
}

/// Cycle counter (DWT CYCCNT), wrapping at 2^32.
#[inline]
fn cycles() -> u32 {
    cortex_m::peripheral::DWT::cycle_count()
}

/// Encode then decode `BLOCKS` blocks of the pre-generated signal; returns
/// (encode cycles per block, decode cycles per block), measured with the
/// core's cycle counter so nothing but the codec is inside the interval.
#[inline(never)]
fn bench_float(sig: &Signal, cfg: osrf_codec::sbadpcm::Config) -> (u32, u32) {
    let mut enc = SubbandAdpcm::new(cfg);
    let mut dec = SubbandAdpcm::new(cfg);
    measure(sig, &mut enc, &mut dec)
}
#[inline(never)]
fn bench_fx(sig: &Signal, cfg: osrf_codec::sbadpcm::Config) -> (u32, u32) {
    let mut enc = SubbandAdpcmFx::new(cfg);
    let mut dec = SubbandAdpcmFx::new(cfg);
    measure(sig, &mut enc, &mut dec)
}
#[inline(never)]
fn bench_fb(sig: &Signal, cfg: osrf_codec::fullband::Config) -> (u32, u32) {
    let mut enc = FullbandAdpcm::new(cfg);
    let mut dec = FullbandAdpcm::new(cfg);
    measure(sig, &mut enc, &mut dec)
}
#[inline(never)]
fn measure(sig: &Signal, enc: &mut dyn Encoder, dec: &mut dyn Decoder) -> (u32, u32) {
    let mut l = [0i32; GROUP];
    let mut r = [0i32; GROUP];
    let mut bits = [osrf_codec::GroupBits::EMPTY; GROUPS_PER_BLOCK];
    let mut enc_cyc = 0u64;
    let mut dec_cyc = 0u64;
    for b in 0..BLOCKS as usize {
        let sb = b % SIG_BLOCKS;
        let t0 = cycles();
        for g in 0..GROUPS_PER_BLOCK {
            bits[g] = enc.encode(&sig.l[sb][g], &sig.r[sb][g]);
        }
        let t1 = cycles();
        for bb in bits.iter() {
            dec.decode(*bb, &mut l, &mut r);
        }
        let t2 = cycles();
        enc_cyc += t1.wrapping_sub(t0) as u64;
        dec_cyc += t2.wrapping_sub(t1) as u64;
    }
    (
        (enc_cyc / BLOCKS as u64) as u32,
        (dec_cyc / BLOCKS as u64) as u32,
    )
}

/// `fx::profile` keeps two codec states on its stack; its own frame so they are gone
/// before the presets and the pipeline run (an inlined copy sat in `main`'s frame for the
/// whole program -- 41.7 KB -- and pushed the pipeline's initialisation past the stack).
#[inline(never)]
fn dsp_profile() -> [u32; 7] {
    osrf_codec::fx::profile(cycles)
}

/// Run every shipping preset and log the results.
/// `clk_sys_hz`: the core clock, for the percent-of-a-core figures.
pub fn run(clk_sys_hz: u32) {
    run_with(clk_sys_hz, &mut || {});
}

/// `run`, calling `between` after every logged result -- a host whose log
/// transport must be polled (the Teensy's USB CDC logger) flushes there.
#[inline(never)]
pub fn run_with(clk_sys_hz: u32, between: &mut dyn FnMut()) {
    {
        // SAFETY: bench-only, single core; enables the DWT cycle counter.
        let mut cp = unsafe { cortex_m::Peripherals::steal() };
        cp.DCB.enable_trace();
        cp.DWT.enable_cycle_counter();
    }
    match osrf_codec::fx::dsp_self_test() {
        Some(true) => defmt::info!("DSP primitives: assembly matches the portable definitions"),
        Some(false) => defmt::error!("DSP primitives: MISMATCH between assembly and portable definitions"),
        None => defmt::info!("DSP primitives: portable build (no DSP extension)"),
    }
    between();
    let pr = dsp_profile();
    defmt::info!(
        "fx pieces (cycles): band encode o26 {}, band decode o26 {}, band encode o14 {}, QMF analysis/group {}, synthesis/group {}, exp2 step {}, quantise 8-bit {}",
        pr[0], pr[1], pr[2], pr[3], pr[4], pr[5], pr[6]
    );
    between();
    let sig = fill_signal();
    defmt::info!(
        "codec bench: {} blocks per preset, {} us per block on air, clk_sys {} Hz",
        BLOCKS,
        BLOCK_US,
        clk_sys_hz
    );
    between();
    for (name, cfg) in sb::ALL {
        let (e, d) = bench_float(sig, cfg);
        report(name, e, d, clk_sys_hz);
        between();
    }
    // the fixed-point build of the same presets, and the half-length-predictor variant in both builds
    for (name, cfg) in [
        ("sb384as_fx", sb::SB384AS),
        ("sb324as_fx", sb::SB324AS),
        ("sb192m_fx", sb::SB192M),
        ("sb168m_fx", sb::SB168M),
        ("sb384as_o14_fx", sb::SB384AS_O14),
        ("sb384ms_fx (fixed M/S)", sb::SB384MS),
        ("sb384_fx (L/R)", sb::SB384),
    ] {
        let (e, d) = bench_fx(sig, cfg);
        report(name, e, d, clk_sys_hz);
        between();
    }
    {
        // the adaptive stereo decision must not be switching on this signal (a switch clones both channels)
        let mut enc = SubbandAdpcmFx::new(sb::SB384AS);
        let mut dec = SubbandAdpcmFx::new(sb::SB384AS);
        let _ = measure(sig, &mut enc, &mut dec);
        defmt::info!(
            "sb384as_fx: {} encoder / {} decoder stereo-domain switches in {} blocks",
            enc.stereo_switches(),
            dec.stereo_switches(),
            BLOCKS
        );
        between();
    }
    {
        let (e, d) = bench_float(sig, sb::SB384AS_O14);
        report("sb384as_o14", e, d, clk_sys_hz);
        between();
    }
    for (name, cfg) in fb::ALL {
        let (e, d) = bench_fb(sig, cfg);
        report(name, e, d, clk_sys_hz);
        between();
    }
    pipeline(sig, clk_sys_hz, "2-stereo, 1 carrier (DUAL_STEREO)", &osrf_link_mode::DUAL_STEREO, 1, || SubbandAdpcmFx::new(sb::SB384AS), osrf_link_mode::Listen::Stereo, between);
    between();
    pipeline(sig, clk_sys_hz, "4-stereo, 2 carriers (2 x DUAL_STEREO)", &osrf_link_mode::DUAL_STEREO, 2, || SubbandAdpcmFx::new(sb::SB384AS), osrf_link_mode::Listen::Stereo, between);
    between();
    pipeline(sig, clk_sys_hz, "4-mono, 1 carrier (QUAD_MONO)", &osrf_link_mode::QUAD_MONO, 1, || SubbandAdpcmFx::new(sb::SB192M), osrf_link_mode::Listen::Mono, between);
    between();
    pipeline(sig, clk_sys_hz, "8-mono, 2 carriers (2 x QUAD_MONO)", &osrf_link_mode::QUAD_MONO, 2, || SubbandAdpcmFx::new(sb::SB192M), osrf_link_mode::Listen::Mono, between);
    between();
}

/// The whole per-block pipeline for a product mode, radio removed, measured hot:
/// the rack side is EVERY mix's encoder on every carrier plus each carrier's
/// framing, tag, BCH and keystream (`Transmitter`), all on this one core; the
/// pack side is one mix's decode plus its unpack, FEC, tag and keystream
/// (`Receiver`).  `DUAL_STEREO` x 2 carriers is the four-stereo product,
/// `QUAD_MONO` x 2 the eight-mono one.  The codec and receiver states live in
/// statics (DTCM), not on the stack: eight `SubbandAdpcmFx` are 150 KB.
const MAX_CARRIERS: usize = 2;
/// Static storage aligned like a stack array would be (the DSP assembly may use 64-bit loads).
#[repr(C, align(32))]
struct Aligned<T>(core::mem::MaybeUninit<T>);
static mut PIPE_CODECS: Aligned<[SubbandAdpcmFx; osrf_audio::MAX_MIXES * MAX_CARRIERS]> = Aligned(core::mem::MaybeUninit::uninit());
static mut PIPE_DEC: Aligned<SubbandAdpcmFx> = Aligned(core::mem::MaybeUninit::uninit());
static mut PIPE_RX: Aligned<osrf_audio::Receiver> = Aligned(core::mem::MaybeUninit::uninit());

/// Writes the codec / decoder / receiver statics.  Its own frame so the by-value
/// temporaries (18.8 KB per codec, 17.8 KB for the receiver) are popped before the
/// block loop runs on top of them.
#[inline(never)]
fn init_pipeline_statics(n: usize, mk: fn() -> SubbandAdpcmFx, plan: osrf_audio::BlockPlan, listen: osrf_link_mode::Listen)
    -> (&'static mut [SubbandAdpcmFx], &'static mut SubbandAdpcmFx, &'static mut osrf_audio::Receiver) {
    use osrf_audio::{open_key, Receiver};
    // SAFETY: single-threaded bench; written before use, and only pipeline() uses them
    unsafe {
        let cp = core::ptr::addr_of_mut!(PIPE_CODECS).cast::<SubbandAdpcmFx>();
        for i in 0..n {
            core::ptr::write(cp.add(i), mk());
        }
        core::ptr::write(core::ptr::addr_of_mut!(PIPE_DEC).cast::<SubbandAdpcmFx>(), mk());
        core::ptr::write(core::ptr::addr_of_mut!(PIPE_RX).cast::<Receiver>(), Receiver::new(plan, open_key(), 0, listen));
        (core::slice::from_raw_parts_mut(cp, n),
         &mut *core::ptr::addr_of_mut!(PIPE_DEC).cast::<SubbandAdpcmFx>(),
         &mut *core::ptr::addr_of_mut!(PIPE_RX).cast::<Receiver>())
    }
}

#[inline(never)]
fn pipeline(sig: &Signal, hz: u32, name: &str, layout: &'static [osrf_link_mode::Width], carriers: usize,
            mk: fn() -> SubbandAdpcmFx, listen: osrf_link_mode::Listen, between: &mut dyn FnMut()) {
    defmt::info!("pipeline {}: start", name);
    between();
    use osrf_audio::{open_key, BlockPlan, EncodedBlock, MixBlock, Transmitter, DecodeJob, MAX_BLOCK_BYTES, MAX_MIXES};
    use osrf_link_mode::STANDARD;
    let n_mix = layout.len();
    let plan = match BlockPlan::new(&STANDARD, layout) {
        Ok(p) => p,
        Err(_) => {
            defmt::error!("pipeline {}: plan failed", name);
            return;
        }
    };
    defmt::info!("pipeline {}: plan ok", name);
    between();
    let mut tx: [Transmitter; MAX_CARRIERS] = core::array::from_fn(|_| Transmitter::new(plan, open_key()));
    let (codecs, dec, rx) = init_pipeline_statics(n_mix * carriers, mk, plan, listen);
    defmt::info!("pipeline {}: states ready", name);
    between();
    let mut audio = [MixBlock::SILENCE; MAX_MIXES];
    let mut block = [[0u8; MAX_BLOCK_BYTES]; MAX_CARRIERS];
    let mut out = MixBlock::SILENCE;
    let (mut enc_c, mut rackrest_c, mut pack_c) = (0u64, 0u64, 0u64);
    let mut decoded = 0u32;
    for b in 0..BLOCKS {
        let sb_ = b as usize % SIG_BLOCKS;
        for m in 0..n_mix {
            audio[m].left = sig.l[sb_];
            // a mono mix carries one channel to both ears (Route::mono); stereo carries both
            audio[m].right = if matches!(layout[m], osrf_link_mode::Width::Mono) { sig.l[sb_] } else { sig.r[sb_] };
        }
        let mut lens = [0usize; MAX_CARRIERS];
        let t0 = cycles();
        // rack, core 1: every mix's encoder, every carrier
        let mut encs = [EncodedBlock::EMPTY; MAX_CARRIERS];
        for c in 0..carriers {
            for m in 0..n_mix {
                let codec = &mut codecs[c * n_mix + m];
                encs[c].resync[m] = codec.resync_field(b as u32);
                encs[c].side[m] = codec.side_info();
                for (g, slot) in encs[c].groups[m].iter_mut().enumerate() {
                    *slot = codec.encode(&audio[m].left[g], &audio[m].right[g]);
                }
            }
        }
        let t1 = cycles();
        if b == 0 { defmt::info!("pipeline {}: block 0 encoded", name); between(); }
        // rack, other core: framing, tag, BCH, keystream per carrier
        for c in 0..carriers {
            lens[c] = tx[c].pack_block(b, &encs[c], &mut block[c]);
        }
        let t2 = cycles();
        if b == 0 { defmt::info!("pipeline {}: block 0 packed ({} bytes)", name, lens[0]); between(); }
        // pack: one mix's decode + unpack + FEC + tag + keystream (carrier 0)
        rx.offer(b, &block[0][..lens[0]]);
        let mut job = DecodeJob::new(listen);
        let taken = matches!(rx.take(b, &mut job, &mut out), osrf_audio::Outcome::Decoded { .. });
        if taken {
            decoded += 1;
        }
        if b == 0 { defmt::info!("pipeline {}: block 0 taken (decoded {})", name, taken); between(); }
        job.replay(dec, &mut out);
        if b == 0 { defmt::info!("pipeline {}: block 0 replayed", name); between(); }
        let t3 = cycles();
        enc_c += t1.wrapping_sub(t0) as u64;
        rackrest_c += t2.wrapping_sub(t1) as u64;
        pack_c += t3.wrapping_sub(t2) as u64;
        if b % 1000 == 999 {
            defmt::info!("pipeline {}: {} blocks", name, b + 1);
            between();
        }
    }
    let bc = (hz as u64 * BLOCK_US as u64 / 1_000_000) as u64; // cycles per block period on one core
    let enc = (enc_c / BLOCKS as u64) as u32;
    let rackrest = (rackrest_c / BLOCKS as u64) as u32;
    let pack = (pack_c / BLOCKS as u64) as u32;
    defmt::info!(
        "{} pipeline per block (of {} cyc = one core-block): rack codecs {} ({}%), rack framing+FEC+tag+keystream {} ({}%), pack decode+FEC+tag {} ({}%); {}/{} decoded",
        name, bc as u32, enc, (enc as u64 * 100 / bc) as u32, rackrest, (rackrest as u64 * 100 / bc) as u32,
        pack, (pack as u64 * 100 / bc) as u32, decoded, BLOCKS
    );
}

fn report(name: &str, enc_cyc: u32, dec_cyc: u32, hz: u32) {
    let samples = (GROUPS_PER_BLOCK * GROUP) as u32; // stereo samples per block
    let block_cycles = (hz as u64 * BLOCK_US as u64 / 1_000_000) as u32;
    defmt::info!(
        "{}: encode {} cycles/stereo sample ({}% of a core), decode {} ({}%)",
        name,
        enc_cyc / samples,
        enc_cyc * 100 / block_cycles,
        dec_cyc / samples,
        dec_cyc * 100 / block_cycles
    );
}
