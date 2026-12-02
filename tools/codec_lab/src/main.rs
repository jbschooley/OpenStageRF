// SPDX-License-Identifier: AGPL-3.0-or-later
#![allow(
    clippy::needless_range_loop,
    clippy::excessive_precision,
    clippy::too_many_arguments
)]
//! codec-lab: run reference audio through the wireless-audio codecs.
//!
//! ```text
//! cargo codec-lab list
//! cargo codec-lab gen  test.wav --seconds 12
//! cargo codec-lab report in.wav [--loss 0.01] [--taps 16]
//! cargo codec-lab run   in.wav --codec sb384as --out out.wav [--diff diff.wav] [--loss 0.01]
//! cargo codec-lab blind in.wav --out-dir listen/          # shuffled A.wav, B.wav … + key.txt
//! ```
//!
//! Input must be 48 kHz WAV (16/24/32-bit integer or 32-bit float); mono is
//! duplicated to both channels.  Outputs are 24-bit WAV, time-aligned to
//! the input (the codec's algorithmic delay is trimmed off the front), so
//! any two files can be A/B'd sample-for-sample.

use clap::{Parser, Subcommand};
use osrf_audio::{
    BlockPlan, DecodeJob, MixBlock, Receiver, StreamKey, Transmitter, GROUPS_PER_BLOCK, MAX_BLOCK_BYTES,
    SAMPLES_PER_BLOCK,
};
use osrf_codec::adpcm::Leaks;
use osrf_codec::fullband::{presets as fb_presets, FullbandAdpcm};
use osrf_codec::fx::{FullbandAdpcmFx, SubbandAdpcmFx, SubbandAdpcmNsFx};
use osrf_codec::hq::fx::SubbandAdpcmFx as HqSubbandAdpcmFx;
use osrf_codec::ima::ImaAdpcm;
use osrf_codec::mulaw::MuLaw;
use osrf_codec::pcm::Pcm16;
use osrf_codec::qmf::{tree4_delay, Taps, Tree4Analysis, Tree4Synthesis};
use osrf_codec::sbadpcm::{presets, Config, SubbandAdpcm};
use osrf_codec::twoband::{presets as tb_presets, TwoBandAdpcm};
use osrf_codec::{kbps, Decoder, Encoder, Group, FULL_SCALE, GROUP, SAMPLE_RATE};
use osrf_link_mode::{self as link_mode, layouts, Codec as ModeCodec, Listen, Width};
use osrf_phy_api::sim::{shapes, Air, Impairments};
use osrf_phy_api::{block_on, Phy, PhyError};
use osrf_stream::{Deframer, DeframerStats, Format, Framer, DUAL_2M_PROVISIONAL, DUAL_994K, DUAL_994K_S8};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

mod pcm_fec;

#[derive(Parser)]
#[command(
    name = "codec-lab",
    about = "Listening-test and measurement tool for the wireless-audio codecs"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
    /// Do not deliver `Encoder::side_info` to the decoder: pure backward
    /// adaptation with no frame-header resynchronisation after loss.
    #[arg(long, global = true)]
    no_side_info: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// List codec names.
    List,
    /// Generate a synthetic reference signal (sweep, tones, noise bursts, decays, hard pans).
    Gen {
        out: PathBuf,
        #[arg(long, default_value_t = 12.0)]
        seconds: f32,
        /// Instead of the composite signal, a single tone at this frequency (−6 dBFS, both channels).
        #[arg(long)]
        tone: Option<f32>,
    },
    /// Run every codec and print bit rate, delay and SNR.
    Report {
        input: PathBuf,
        /// Probability that a loss event starts at a group (83 µs); decoder conceals.
        #[arg(long, default_value_t = 0.0)]
        loss: f64,
        /// Consecutive groups dropped per loss event (60 ≈ a 5 ms fade).
        #[arg(long, default_value_t = 1)]
        burst: usize,
        /// Also print SNR per chunk of this many seconds (0 = off).
        #[arg(long, default_value_t = 0.0)]
        chunk: f32,
        /// Sub-band presets only: bit errors at this rate on one mix's share of each block, under
        /// `standard`'s protection modelled at the codec (no transport, so any group width): a
        /// (7, 2) BCH over the descriptor, tag, resync field and both channels' lowest band, the
        /// other bands bare.  A block with more than 2 errors in the codeword is concealed, and
        /// so is the next one (the receiver's re-arm); otherwise the low band arrives corrected
        /// and the other bands' hits go to the decoder.  Replaces --loss.
        #[arg(long, default_value_t = 0.0)]
        ber: f64,
        /// With --ber: descriptor bits in the codeword (8 today; 16 in the PROVISIONAL 3- and
        /// 4-mix plans).
        #[arg(long, default_value_t = 8)]
        desc_bits: u32,
        /// With --ber, an alternative protection: the lowest this many bands of each channel in
        /// the codeword (standard: 1), under a BCH of field size `--bch-m` (7) correcting
        /// `--bch-t` errors (2 stereo, 1 mono).
        #[arg(long, default_value_t = 1)]
        prot_bands: usize,
        #[arg(long, default_value_t = 7)]
        bch_m: u32,
        #[arg(long)]
        bch_t: Option<u32>,
        /// External round-trip to include, as name=path.wav (repeatable); aligned by cross-correlation.
        #[arg(long = "extra")]
        extras: Vec<String>,
        /// Override the sub-band presets' QMF length (8, 16, 24, 32); default: each preset's own.
        #[arg(long)]
        taps: Option<usize>,
        #[arg(long, default_value_t = 1)]
        seed: u64,
    },
    /// Run one codec, write aligned output (and optionally the amplified difference).
    Run {
        input: PathBuf,
        #[arg(long)]
        codec: String,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        diff: Option<PathBuf>,
        /// Gain applied to the difference file, dB.
        #[arg(long, default_value_t = 20.0)]
        diff_gain_db: f32,
        #[arg(long, default_value_t = 0.0)]
        loss: f64,
        /// One deterministic outage, `start:length` in seconds: the decoder conceals every
        /// group in it (a stream dropout; the return is what matters).
        #[arg(long)]
        gap: Option<String>,
        /// With --gap, sub-band presets only: at the first group after the gap copy these parts
        /// of the encoder's state into the decoder (1 step, 2 poles, 4 zeros, 8 histories,
        /// 16 stereo mode) -- an oracle, to find which state a resync must restore.
        #[arg(long)]
        oracle: Option<u8>,
        /// With --oracle 0: a step-size resync as the bitstream could carry it, "Q:P": each
        /// block (4 groups) carries one band's log2 step rounded to Q, the band cycling over P
        /// slots (P = 8 per stereo mix; 16 = two mixes sharing the slots, the other half
        /// wasted here); the decoder applies them for 64 blocks after a loss.
        #[arg(long)]
        resync: Option<String>,
        /// Override the sub-band presets' QMF length; default: each preset's own.
        #[arg(long)]
        taps: Option<usize>,
        #[arg(long, default_value_t = 1)]
        seed: u64,
    },
    /// Score sub-band ADPCM variants. Every option is repeatable; the cartesian product is run.
    Sweep {
        input: PathBuf,
        /// Bit allocation "a,b,c,d" (L/R) or "a,b,c,d/e,f,g,h" (mid/side).
        #[arg(long = "alloc")]
        allocs: Vec<String>,
        /// QMF length: 8, 16, 24 or 32.
        #[arg(long = "taps", default_values_t = vec![16usize])]
        taps: Vec<usize>,
        /// Predictor orders per band "o0,o1,o2,o3" (2 = poles only; N = 2 poles + N−2 zeros), or a single number for all.
        #[arg(long = "orders", default_values_t = vec![String::from("8")])]
        orders: Vec<String>,
        /// Step-adaptation scale (1.0 = classic Jayant).
        #[arg(long = "adapt", default_values_t = vec![0.7f32])]
        adapts: Vec<f32>,
        /// Quantiser loading "shrink/grow".
        #[arg(long = "load", default_values_t = vec![String::from("0.5/0.5")])]
        loads: Vec<String>,
        /// Step floor, log2 of full scale.
        #[arg(long = "floor", allow_negative_numbers = true, default_values_t = vec![-14.0f32])]
        floors: Vec<f32>,
        /// Companding strength (0 = uniform).
        #[arg(long = "mu", default_values_t = vec![8.0f32])]
        mus: Vec<f32>,
        /// Transient attack escalation.
        #[arg(long = "attack", default_values_t = vec![0.0f32])]
        attacks: Vec<f32>,
        /// Dither 0/1.
        #[arg(long = "dither", default_values_t = vec![0u8])]
        dithers: Vec<u8>,
        /// Noise-feedback shaping γ (0 = off).
        #[arg(long = "nfc", default_values_t = vec![0.0f32])]
        nfcs: Vec<f32>,
        /// Pre-emphasis α (0 = off).
        #[arg(long = "preemph", default_values_t = vec![0.6f32])]
        preemphs: Vec<f32>,
        /// Leak set "pole/zero/zero_mu/step" (repeatable), e.g. 0.998/0.996/0.0035/0.0039.
        #[arg(long = "leaks", default_values_t = vec![String::from("0.998/0.996/0.0035/0.00390625")])]
        leak_specs: Vec<String>,
        /// Group-loss probability applied in a second pass; prints both clean and lossy segSNR.
        #[arg(long, default_value_t = 0.0)]
        loss: f64,
    },
    /// Host time per group of each codec's encoder and decoder on a WAV (best of `--reps`
    /// passes), and each relative to the first codec named: ratios to scale a board's
    /// measured cycles by.  Host timings are not a board's.
    Time {
        input: PathBuf,
        /// Comma-separated codec names; the first is the reference.
        #[arg(long)]
        codecs: String,
        #[arg(long, default_value_t = 5)]
        reps: usize,
    },
    /// Run only the 4-band QMF analysis + synthesis (no quantisation) and report its reconstruction SNR.
    Qmf {
        input: PathBuf,
        #[arg(long = "taps", default_values_t = vec![8usize, 16, 32])]
        taps: Vec<usize>,
        /// Zero these bands (0..4, 0-6 / 6-12 / 12-18 / 18-24 kHz) between analysis and
        /// synthesis: what a 0-bit band leaves of the filter tree (repeatable).
        #[arg(long = "zero")]
        zero: Vec<usize>,
        /// Write the (last) tree's output here, aligned to the input.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Run the whole link: transport blocks over the simulator PHY with fades, bit errors and diversity.
    Link {
        input: PathBuf,
        /// Link mode (standard, low_latency, direct, range, clear; pcm with --layout stereo, on
        /// the PROVISIONAL ~2 Mb/s carrier); default: every 1 Mb/s mode.
        #[arg(long)]
        mode: Option<String>,
        /// Carrier layout: comma-separated stereo/mono, e.g. stereo,stereo or mono,mono,mono,mono.
        #[arg(long, default_value = "stereo,stereo")]
        layout: String,
        /// Which mix the pack decodes.
        #[arg(long, default_value_t = 0)]
        mix: usize,
        /// stereo | left | right | sum
        #[arg(long, default_value = "stereo")]
        listen: String,
        /// Diversity branches at the pack (1 or 2), each with its own fades.
        #[arg(long, default_value_t = 1)]
        branches: usize,
        /// Probability a fade starts at a block (333 µs) on each branch.
        #[arg(long, default_value_t = 0.0)]
        loss: f64,
        /// Blocks per fade (15 ≈ 5 ms).
        #[arg(long, default_value_t = 15)]
        burst: u32,
        /// Bit error rate on delivered blocks.
        #[arg(long, default_value_t = 0.0)]
        ber: f64,
        /// The bit errors in Gilbert–Elliott bursts of this mean length (bits; half the bits in
        /// a burst flip), at the mean rate `--ber`, instead of independent (0).
        #[arg(long, default_value_t = 0)]
        ge: u32,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Write the pack's output here (single mode only).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Give the pack a different key from the rack (every block must be gated).
        #[arg(long)]
        wrong_key: bool,
        /// `sim` = frame-level simulator PHY; `stream` = the direct-mode framing
        /// (`core/stream`): blocks become bits, impairments hit bits (sync words and
        /// headers included), the deframer must hunt, lock and recover the period.
        #[arg(long, default_value = "sim")]
        phy: String,
        /// Stream PHY only: one-bit clock slips per second on each branch.
        #[arg(long, default_value_t = 0.0)]
        slips: f64,
        /// The pack's receive path: the fixed-point codecs (both ends), the block decoded
        /// through a recorded `DecodeJob` replayed on the decoder (the pipelined pack), and the
        /// output concealment (`osrf_audio::plc`) on what is played, a lost block (anything but
        /// `Outcome::Decoded`) filled by it.
        #[arg(long)]
        pack: bool,
        /// With --pack: the output concealment's style (`osrf_audio::plc::Style`): mute (slide
        /// to silence, ramp back in: what ships since 2026-10-11), repeat (pitch repetition; also
        /// accepted as `current`, its name before), xfade (repetition with a 4 ms cross-fade back).
        #[arg(long, default_value = "mute")]
        plc: String,
        /// Lab: the mode's stereo codec replaced by this sub-band preset (same block layout if
        /// its bits per group and resync field match; the plan is rebuilt for it either way).
        #[arg(long)]
        stereo: Option<String>,
        /// Lab: the mode's mono codec replaced by this sub-band preset, as `--stereo`.
        #[arg(long)]
        mono: Option<String>,
        /// Lab: the mode's protected bits replaced: `low` (the lowest band of each channel,
        /// `standard`'s), `low2` (the two lowest, `high_quality`'s), `all`.
        #[arg(long)]
        fec: Option<String>,
        /// Lab: the mode's one-codeword rule replaced: `same` (the per-mix codes' parity total),
        /// `fill` (every bit the block leaves, up to t 7) or `plusN` (the per-mix total and N
        /// more bits, no detection parity).
        #[arg(long)]
        cw: Option<String>,
        /// Also run the same mode clean (no fades, no bit errors) and compare the outputs block
        /// by block (`docs/link/detect_all.md`): print `clicks`, the played (not concealed)
        /// blocks more than `--click-hold` blocks after any concealed one whose peak difference
        /// from the clean run is over `--click-db`, a minute, and `peak`, the largest such
        /// difference (dBFS); and
        /// whether the clean output is bit-identical to `standard`'s clean output.
        #[arg(long)]
        clicks: bool,
        /// `--clicks`: the level (dBFS) a played block's peak difference must pass.
        #[arg(long, default_value_t = -30.0)]
        click_db: f64,
        /// `--clicks`: blocks after a concealed one that are not counted (recovery, not a click).
        #[arg(long, default_value_t = 300)]
        click_hold: usize,
        /// Stream PHY: the 1 Mb/s block's sync word.  8 (0xC2, tolerance 1 once locked, 39
        /// payload bytes: `osrf_stream::DUAL_994K_S8`, what ships since 2026-10-25) or 16 (0x2DD4,
        /// 38 bytes: the format before, for plans of at most 38 bytes, e.g. `--cw budget29`).
        #[arg(long, default_value_t = 8)]
        sync_bits: u8,
        /// Stream PHY, lab (`docs/link/air_overhead.md` §2.3): hand the receiver a locked block
        /// whose sync word failed (its period predicted) instead of dropping it, so BCH and the
        /// tag judge it.
        #[arg(long)]
        keep_failed_sync: bool,
    },
    /// The `pcm` link mode's protection study (`docs/link/pcm_mode.md`): 16-bit stereo PCM on
    /// the provisional 2 Mb/s block, candidate BCH schemes over the top bits, random and burst
    /// errors, whole-block vs per-sample concealment.  Without `--schemes`, every scheme on the
    /// first input; with it, the named schemes on every input.
    PcmFec {
        inputs: Vec<PathBuf>,
        /// Bit error rates (comma-separated).
        #[arg(long, default_value = "1e-5,1e-4,1e-3,3e-3,1e-2")]
        bers: String,
        /// Channels: random, burst<L> (Gilbert-Elliott, mean L bits), comma-separated.
        #[arg(long, default_value = "random,burst8,burst32")]
        channels: String,
        /// Scheme names to run (see `--list`); default: all of them.
        #[arg(long)]
        schemes: Option<String>,
        #[arg(long)]
        list: bool,
        /// Whole-block concealment: mute (the shipping PLC) or silence (as `report --ber`).
        #[arg(long, default_value = "mute")]
        conceal: String,
        /// Time each code's decode by error count instead.
        #[arg(long)]
        timing: bool,
        #[arg(long, default_value_t = 1)]
        seed: u64,
    },
    /// Write every codec's output under shuffled letter names plus key.txt for a blind rating.
    Blind {
        input: PathBuf,
        #[arg(long)]
        out_dir: PathBuf,
        #[arg(long, default_value_t = 0.0)]
        loss: f64,
        /// Override the sub-band presets' QMF length; default: each preset's own.
        #[arg(long)]
        taps: Option<usize>,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Also include the untouched input as one of the lettered files.
        #[arg(long, default_value_t = true)]
        include_reference: bool,
        /// External round-trip to include, as name=path.wav (repeatable); aligned by cross-correlation.
        #[arg(long = "extra")]
        extras: Vec<String>,
        /// Only these codecs (comma-separated names); default all.
        #[arg(long)]
        only: Option<String>,
    },
}

fn taps_of(n: usize) -> Taps {
    match n {
        8 => Taps::T8,
        16 => Taps::T16,
        24 => Taps::T24,
        32 => Taps::T32,
        // the low-delay 32-tap prototypes, by system delay: 32 taps, delay 9 / 7 / 5
        329 => Taps::L32D9,
        327 => Taps::L32D7,
        325 => Taps::L32D5,
        // mixed trees: 16-tap first split, 8-tap / D=9 second splits
        168 => Taps::M16x8,
        169 => Taps::M16xD9,
        _ => {
            eprintln!("--taps must be 8, 16, 24, 32, or 329 / 327 / 325 (low-delay 32-tap, system delay 9 / 7 / 5)");
            std::process::exit(2)
        }
    }
}

/// Every codec, by name: shipping presets first, then references and lab presets.
/// The fixed-point build of every shipping sub-band preset, `<name>_fx`
/// (`make` also accepts `_fx` on any lab preset).
fn fx_names() -> Vec<String> {
    let sub = presets::ALL.iter().map(|(n, _)| format!("{n}_fx"));
    let full = fb_presets::ALL.iter().chain(fb_presets::LAB.iter()).map(|(n, _)| format!("{n}_fx"));
    sub.chain(full).collect()
}

fn codec_names() -> Vec<&'static str> {
    let mut v: Vec<&str> = presets::ALL.iter().map(|(n, _)| *n).collect();
    v.extend(fx_names().into_iter().map(|n| &*Box::leak(n.into_boxed_str())));
    v.extend(fb_presets::ALL.iter().map(|(n, _)| *n));
    v.extend(["pcm16", "mulaw", "ima", "ima_leaky"]);
    v.extend(fb_presets::LAB.iter().map(|(n, _)| *n));
    v.extend(presets::LAB.iter().map(|(n, _)| *n));
    // the high-rate lab presets and their fixed-point builds (`osrf_codec::hq::fx`)
    v.extend(presets::HQ.iter().map(|(n, _)| *n));
    v.extend(presets::HQ.iter().map(|(n, _)| &*Box::leak(format!("{n}_fx").into_boxed_str())));
    v.extend(tb_presets::LAB.iter().map(|(n, _)| *n));
    v
}

fn is_shipping(name: &str) -> bool {
    presets::ALL.iter().any(|(n, _)| *n == name)
        || fx_names().iter().any(|n| n == name)
        || fb_presets::ALL.iter().any(|(n, _)| *n == name)
}

trait Codec: Encoder + Decoder {}
impl<T: Encoder + Decoder> Codec for T {}

fn preset_with_overrides(name: &str) -> Option<Config> {
    // `<preset>~f<floor>~l<leak>~a<adapt>~s<shrink>~g<grow>~p<pole leak>~z<zero leak>~h<upper bands' pole leak>~A8.4.2.3~B6.4.2.2_fx`:
    // the preset with its step adaptation, predictor leaks or allocation overridden (floor:
    // log2 step; leak: the step leak's denominator, a power of two; adapt: the Jayant
    // multiplier scale; shrink/grow: the code thresholds; p/z: per-sample coefficient leaks,
    // float codec only: the fixed-point one has them as fixed shifts)
    let mut parts = name.split('~');
    let base = parts.next()?;
    let mut cfg = presets::ALL
        .iter()
        .chain(presets::LAB.iter())
        .chain(presets::HQ.iter())
        .find(|(n, _)| *n == base)
        .map(|(_, c)| *c)?;
    for p in parts {
        let (k, v) = p.split_at(1);
        // allocations: `A8.5.2.3` / `B6.4.2.2`
        if k == "A" || k == "B" {
            let mut a = [0u8; 4];
            for (i, x) in v.split('.').enumerate() {
                *a.get_mut(i)? = x.parse().ok()?;
            }
            if k == "A" { cfg.alloc_a = a } else { cfg.alloc_b = a }
            continue;
        }
        // in-band noise feedback (fixed point, encoder only): `N0.9` every band, or
        // by band (`N0.5:0.9:0.9:0`); `O8` its LPC order (default 8)
        if k == "N" {
            let g: Vec<f32> = v.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
            cfg.ns_gamma = match g.len() {
                1 => [g[0]; 4],
                4 => [g[0], g[1], g[2], g[3]],
                _ => return None,
            };
            if cfg.ns_order == 0 {
                cfg.ns_order = 8;
            }
            continue;
        }
        if k == "O" {
            cfg.ns_order = v.parse().ok()?;
            continue;
        }
        // that feedback's fixed tilt β by band (`T0.6:0:0:0`, or one value for every band)
        if k == "T" {
            let g: Vec<f32> = v.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
            cfg.ns_tilt = match g.len() {
                1 => [g[0]; 4],
                4 => [g[0], g[1], g[2], g[3]],
                _ => return None,
            };
            continue;
        }
        // the shaping's refit hop in band samples (`U32`), autocorrelation batches (`C1`, `C2`:
        // every 16 band samples, every / every 2nd sample's lag products; `C0` the per-sample
        // running sum), channel A only (`Y`), integer per-sample feedback (`I`)
        if k == "U" {
            cfg.ns_hop = v.parse().ok()?;
            continue;
        }
        if k == "C" {
            cfg.ns_dec = v.parse().ok()?;
            continue;
        }
        if k == "Y" {
            cfg.ns_a_only = true;
            continue;
        }
        if k == "I" {
            cfg.ns_int = true;
            continue;
        }
        // backward LPC predictor order by band (float codec only, ≤ 16): `L16`, or `L16:16:8:0`
        if k == "L" {
            let g: Vec<u8> = v.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
            cfg.blpc = match g.len() {
                1 => [g[0]; 4],
                4 => [g[0], g[1], g[2], g[3]],
                _ => return None,
            };
            continue;
        }
        let v: f32 = v.parse().ok()?;
        match k {
            "p" => cfg.leaks.pole = v,
            // a pole leak of their own for the upper bands: h bands 1-3, H bands 1-2
            "h" => cfg.pole_leaks = [0.0, v, v, v],
            "H" => cfg.pole_leaks = [0.0, v, v, 0.0],
            "z" => cfg.leaks.zero = v,
            "f" => cfg.floor = v,
            "l" => cfg.leaks.step = 1.0 / v,
            "a" => cfg.adapt = v,
            "s" => cfg.shrink = v,
            "g" => cfg.grow = v,
            // pre-emphasis coefficient (both codecs); noise-feedback shaping γ (float codec only)
            "e" => cfg.preemph = v,
            // residual companding µ (both codecs; 0 = uniform quantiser)
            "m" => cfg.mu = v,
            "n" => cfg.nfc = v,
            // backward LPC: forgetting 1 - 2^-shift, bandwidth expansion (float codec only)
            "F" => cfg.blpc_shift = v as u8,
            "W" => cfg.blpc_bw = v,
            // delayed-decision encoding (float codec, not with adaptive stereo): paths, delay
            "K" => cfg.trellis_k = v as u8,
            "D" => cfg.trellis_d = v as u8,
            // band 0's limit on |a2| (both codecs)
            "r" => cfg.pole_a2_max = [v, 0.0, 0.0, 0.0],
            // band 0's own pole leak (the fixed-point codec takes it as 1 - 2^-s)
            "P" => cfg.pole_leaks[0] = v,
            // band 0's fixed emphasis β (both codecs)
            "b" => cfg.band0_emph = v,
            // the step-size resync field's width (0 = none; the mono presets have none)
            "R" => cfg.resync_bits = v as u8,
            _ => return None,
        }
    }
    Some(cfg)
}

/// A full-band preset with overrides (lab, 2026-10-16): `fb384~e0.3~b5_fx`, `e` the pre-emphasis
/// coefficient (both ends; 0 = none), `b` the bits per sample of both channels.
fn fullband_with_overrides(name: &str) -> Option<osrf_codec::fullband::Config> {
    let mut parts = name.split('~');
    let base = parts.next()?;
    let mut cfg = fb_presets::ALL.iter().chain(fb_presets::LAB.iter()).find(|(n, _)| *n == base).map(|(_, c)| *c)?;
    for p in parts {
        let (k, v) = p.split_at(1);
        match k {
            "e" => cfg.preemph = v.parse().ok()?,
            "b" => {
                let b: u8 = v.parse().ok()?;
                cfg.bits_a = b;
                cfg.bits_b = if cfg.mono { 0 } else { b };
            }
            _ => return None,
        }
    }
    Some(cfg)
}

fn make(name: &str, taps: Option<Taps>) -> Option<Box<dyn Codec>> {
    if let Some(base) = name.strip_suffix("_fx") {
        if let Some(c) = fullband_with_overrides(base) {
            return Some(Box::new(FullbandAdpcmFx::new(c)) as Box<dyn Codec>);
        }
        let cfg = preset_with_overrides(base)?;
        let cfg = match taps {
            Some(t) => Config { taps: t, ..cfg },
            None => cfg,
        };
        // a band over 8 bits needs the 10-bit build (the same arithmetic, bigger tables)
        if cfg.alloc_a.iter().chain(cfg.alloc_b.iter()).any(|&b| b > 8) {
            return Some(Box::new(HqSubbandAdpcmFx::new(cfg)) as Box<dyn Codec>);
        }
        if ns_active(&cfg) {
            return Some(Box::new(SubbandAdpcmNsFx::new(cfg)) as Box<dyn Codec>);
        }
        return Some(Box::new(SubbandAdpcmFx::new(cfg)) as Box<dyn Codec>);
    }
    if let Some((_, c)) = tb_presets::LAB.iter().find(|(n, _)| *n == name) {
        return Some(Box::new(TwoBandAdpcm::new(*c)) as Box<dyn Codec>);
    }
    match name {
        "pcm16" => Some(Box::new(Pcm16::new())),
        "mulaw" => Some(Box::new(MuLaw::new())),
        "ima" => Some(Box::new(ImaAdpcm::new())),
        "ima_leaky" => Some(Box::new(ImaAdpcm::leaky())),
        n if fb_presets::ALL
            .iter()
            .chain(fb_presets::LAB.iter())
            .any(|(m, _)| *m == n) =>
        {
            let cfg = fb_presets::ALL
                .iter()
                .chain(fb_presets::LAB.iter())
                .find(|(m, _)| *m == n)
                .unwrap()
                .1;
            Some(Box::new(FullbandAdpcm::new(cfg)) as Box<dyn Codec>)
        }
        _ => preset_with_overrides(name)
            .as_ref()
            .map(|cfg| {
                let cfg = match taps {
                    Some(t) => Config { taps: t, ..*cfg },
                    None => *cfg,
                };
                Box::new(SubbandAdpcm::new(cfg)) as Box<dyn Codec>
            }),
    }
}

/// The filter tree of a sub-band codec name (`<preset>[~overrides][_fx]`), `taps` overriding.
fn sub_band_taps(name: &str, taps: Option<Taps>) -> Option<Taps> {
    let cfg = preset_with_overrides(name.strip_suffix("_fx").unwrap_or(name))?;
    Some(taps.unwrap_or(cfg.taps))
}

/// `a` through a four-band analysis and synthesis tree with nothing quantised, aligned to `a`.
fn tree_passthrough(a: &Audio, taps: Taps) -> Audio {
    let n = a.l.len();
    let delay = tree4_delay(taps) as usize;
    let mut out = Audio { l: Vec::with_capacity(n), r: Vec::with_capacity(n) };
    for ch in 0..2 {
        let src = if ch == 0 { &a.l } else { &a.r };
        let (mut an, mut sy) = (Tree4Analysis::new(taps), Tree4Synthesis::new(taps));
        let mut raw = Vec::with_capacity(n + delay + 8);
        for g in 0..(n + delay).div_ceil(GROUP) + 1 {
            let x: [f32; 4] = core::array::from_fn(|i| src.get(g * GROUP + i).map_or(0.0, |&v| v as f32 / FULL_SCALE as f32));
            raw.extend(sy.process(&an.process(&x)).map(|v| (v * FULL_SCALE as f32) as i32));
        }
        let dst = if ch == 0 { &mut out.l } else { &mut out.r };
        dst.extend_from_slice(&raw[delay..delay + n]);
    }
    out
}

// ---------------------------------------------------------------- WAV I/O

struct Audio {
    l: Vec<i32>, // 24-bit domain
    r: Vec<i32>,
}

fn read_wav(path: &Path) -> Audio {
    let mut reader =
        hound::WavReader::open(path).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
    let spec = reader.spec();
    if spec.sample_rate != SAMPLE_RATE {
        die(&format!(
            "{}: sample rate is {} Hz, need 48000 (resample it first)",
            path.display(),
            spec.sample_rate
        ));
    }
    let ch = spec.channels as usize;
    if ch == 0 || ch > 2 {
        die("need mono or stereo");
    }
    let samples: Vec<i32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .map(|s| ((s.unwrap() * FULL_SCALE as f32) as i32).clamp(-FULL_SCALE, FULL_SCALE - 1))
            .collect(),
        hound::SampleFormat::Int => {
            let shift = 24i32 - spec.bits_per_sample as i32;
            reader
                .samples::<i32>()
                .map(|s| {
                    let v = s.unwrap();
                    if shift >= 0 {
                        v << shift
                    } else {
                        v >> (-shift)
                    }
                })
                .collect()
        }
    };
    let frames = samples.len() / ch;
    let mut l = Vec::with_capacity(frames);
    let mut r = Vec::with_capacity(frames);
    for f in 0..frames {
        l.push(samples[f * ch]);
        r.push(samples[f * ch + ch - 1]);
    }
    Audio { l, r }
}

fn write_wav(path: &Path, a: &Audio) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec)
        .unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
    for i in 0..a.l.len() {
        w.write_sample(a.l[i].clamp(-FULL_SCALE, FULL_SCALE - 1))
            .unwrap();
        w.write_sample(a.r[i].clamp(-FULL_SCALE, FULL_SCALE - 1))
            .unwrap();
    }
    w.finalize().unwrap();
}

fn die(msg: &str) -> ! {
    eprintln!("error: {msg}");
    std::process::exit(1)
}

// ---------------------------------------------------------------- processing

struct Lcg(u64);
impl Lcg {
    fn next_f64(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 11) as f64) / ((1u64 << 53) as f64)
    }
}

struct RunResult {
    out: Audio, // aligned to input (delay trimmed), same length as input
    /// What the codec was asked to carry: the input, or its mono sum for a mono codec.
    reference: Audio,
    bits_per_group: u32,
    delay: u32,
    groups: usize,
    lost: usize,
}

/// Whether the simulated transport delivers `Encoder::side_info` (see `--no-side-info`).
static SIDE_INFO: AtomicBool = AtomicBool::new(true);
/// `link --sync-bits` (lab, `docs/link/air_overhead.md`).
static SYNC_BITS_LAB: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(8);
static KEEP_FAILED_SYNC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Blocks whose sync word failed handed to the receiver anyway (`--keep-failed-sync`).
static FAILED_SYNC_KEPT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// `run --gap`: groups [start, end) the decoder conceals.
static GAP_GROUPS: std::sync::Mutex<Option<(usize, usize)>> = std::sync::Mutex::new(None);

fn run_codec(
    enc: &mut dyn Codec,
    dec: &mut dyn Codec,
    input: &Audio,
    loss: f64,
    seed: u64,
) -> RunResult {
    run_codec_burst(enc, dec, input, loss, 1, seed)
}

/// `loss` is the probability that a loss *event* starts at a group; each
/// event drops `burst` consecutive groups (83 µs each).
fn run_codec_burst(
    enc: &mut dyn Codec,
    dec: &mut dyn Codec,
    input: &Audio,
    loss: f64,
    burst: usize,
    seed: u64,
) -> RunResult {
    // A mono codec gets the mono sum on both inputs, so the metrics compare
    // its output against the signal it was actually asked to carry.
    let reference = if enc.channels() == 1 {
        let m: Vec<i32> = input
            .l
            .iter()
            .zip(&input.r)
            .map(|(&l, &r)| ((l as i64 + r as i64) / 2) as i32)
            .collect();
        Audio { l: m.clone(), r: m }
    } else {
        Audio {
            l: input.l.clone(),
            r: input.r.clone(),
        }
    };
    let input = &reference;
    let n = input.l.len();
    let groups = n.div_ceil(GROUP);
    let delay = enc.algorithmic_delay() as usize;
    let mut raw_l = Vec::with_capacity(groups * GROUP + delay + GROUP);
    let mut raw_r = Vec::with_capacity(groups * GROUP + delay + GROUP);
    let mut rng = Lcg(seed.wrapping_mul(0x9E3779B97F4A7C15).wrapping_add(1));
    let mut lost = 0usize;
    let mut burst_left = 0usize;
    // Feed the input plus enough trailing zero groups to flush the delay.
    let total_groups = groups + delay.div_ceil(GROUP);
    for g in 0..total_groups {
        let mut l: Group = [0; GROUP];
        let mut r: Group = [0; GROUP];
        for i in 0..GROUP {
            let idx = g * GROUP + i;
            if idx < n {
                l[i] = input.l[idx];
                r[i] = input.r[idx];
            }
        }
        let info = enc.side_info();
        // the per-block resync field, as the transport carries it: taken before the block's
        // first group is encoded, applied before it is decoded (when that group arrives)
        let resync = if g % GROUPS_PER_BLOCK == 0 { Some(enc.resync_field((g / GROUPS_PER_BLOCK) as u32)) } else { None };
        let bits = enc.encode(&l, &r);
        let (mut dl, mut dr) = ([0i32; GROUP], [0i32; GROUP]);
        if burst_left == 0 && loss > 0.0 && rng.next_f64() < loss {
            burst_left = burst.max(1);
        }
        let in_gap = matches!(*GAP_GROUPS.lock().unwrap(), Some((s, e)) if g >= s && g < e);
        if burst_left > 0 || in_gap {
            burst_left = burst_left.saturating_sub(1);
            dec.conceal(&mut dl, &mut dr);
            lost += 1;
        } else {
            // The frame header carries the encoder's side info with every
            // received group; `--no-side-info` models a transport that does not.
            if SIDE_INFO.load(Ordering::Relaxed) {
                dec.apply_side_info(info);
            }
            if let Some(f) = resync {
                dec.apply_resync((g / GROUPS_PER_BLOCK) as u32, f);
            }
            dec.decode(bits, &mut dl, &mut dr);
        }
        raw_l.extend_from_slice(&dl);
        raw_r.extend_from_slice(&dr);
    }
    let out = Audio {
        l: raw_l[delay..delay + n].to_vec(),
        r: raw_r[delay..delay + n].to_vec(),
    };
    RunResult {
        out,
        reference,
        bits_per_group: enc.bits_per_group(),
        delay: delay as u32,
        groups,
        lost,
    }
}

/// `report --ber`: bit errors on one mix's share of each 4-group block under `standard`'s
/// protection, modelled at the codec so any group width runs (the transport packs at most 64
/// bits a group).  The codeword is a (7, t) BCH (t = 2 stereo, 1 mono, as `LinkMode::bch`) over
/// the descriptor, the tag, the resync field and both channels' lowest band (`fec` can widen
/// it); its parity bits take errors too.  Checked against `link --mode standard --ber` on two
/// reference tracks (2026-10-14): segSNR within 0.4 dB at 1e-4 and 1e-3; at 3e-3 the model
/// conceals fewer blocks than the transport and reads 3-5 dB high.  More than t errors in it: the block is concealed, and so is the next one
/// (the receiver re-arms after a failure).  Otherwise the low band arrives corrected and every
/// hit in the other bands reaches the decoder.  Side info rides in the descriptor, applied as
/// each block starts.
/// `report --ber`'s protection: descriptor bits in the codeword, bands protected per channel,
/// the BCH's field size and correctable errors (None: 2 stereo, 1 mono).
#[derive(Clone, Copy)]
struct BerFec {
    desc_bits: u32,
    prot_bands: usize,
    m: u32,
    t: Option<u32>,
}

fn run_codec_ber(enc: &mut dyn Codec, dec: &mut dyn Codec, input: &Audio, cfg: &Config, ber: f64, fec: BerFec, seed: u64) -> RunResult {
    let mono = enc.channels() == 1;
    let reference = if mono {
        let m: Vec<i32> = input.l.iter().zip(&input.r).map(|(&l, &r)| ((l as i64 + r as i64) / 2) as i32).collect();
        Audio { l: m.clone(), r: m }
    } else {
        Audio { l: input.l.clone(), r: input.r.clone() }
    };
    let input = &reference;
    let n = input.l.len();
    let groups = n.div_ceil(GROUP);
    let delay = enc.algorithmic_delay() as usize;
    let la: u32 = cfg.alloc_a.iter().map(|&b| b as u32).sum();
    // protected (offset, len) within a group, MSB-first: channel A's lowest bands, channel B's
    let pa: u32 = cfg.alloc_a[..fec.prot_bands].iter().map(|&b| b as u32).sum();
    let pb: u32 = if mono { 0 } else { cfg.alloc_b[..fec.prot_bands].iter().map(|&b| b as u32).sum() };
    let prot = [(0u32, pa), (la, pb)];
    let t = fec.t.unwrap_or(if mono { 1 } else { 2 });
    let overhead = fec.desc_bits + osrf_link_mode::BLOCK_TAG_BITS + cfg.resync_bits as u32 + fec.m * t;
    let data = overhead - fec.m * t + GROUPS_PER_BLOCK as u32 * (pa + pb);
    if data + fec.m * t > (1 << fec.m) - 1 {
        die(&format!("a {}-bit codeword does not fit a BCH of m = {}", data + fec.m * t, fec.m));
    }
    let mut rng = Lcg(seed.wrapping_mul(0x9E3779B97F4A7C15).wrapping_add(7));
    let (mut raw_l, mut raw_r) = (Vec::new(), Vec::new());
    let (mut lost, mut rearm) = (0usize, false);
    let total_groups = (groups + delay.div_ceil(GROUP)).div_ceil(GROUPS_PER_BLOCK) * GROUPS_PER_BLOCK;
    for blk in 0..total_groups / GROUPS_PER_BLOCK {
        let info = enc.side_info();
        let resync = enc.resync_field(blk as u32);
        let mut errs = (0..overhead).filter(|_| rng.next_f64() < ber).count() as u32;
        let mut coded = [osrf_codec::GroupBits::EMPTY; GROUPS_PER_BLOCK];
        for (k, c) in coded.iter_mut().enumerate() {
            let g = blk * GROUPS_PER_BLOCK + k;
            let (mut l, mut r): (Group, Group) = ([0; GROUP], [0; GROUP]);
            for i in 0..GROUP {
                if let (Some(&x), Some(&y)) = (input.l.get(g * GROUP + i), input.r.get(g * GROUP + i)) {
                    (l[i], r[i]) = (x, y);
                }
            }
            *c = enc.encode(&l, &r);
            for i in 0..c.len as u32 {
                if rng.next_f64() >= ber {
                    continue;
                }
                if prot.iter().any(|&(o, len)| i >= o && i < o + len) {
                    errs += 1; // in the codeword: corrected, or the block is lost
                } else {
                    c.bits ^= 1u128 << (c.len as u32 - 1 - i);
                }
            }
        }
        let play = errs <= t && !rearm;
        rearm = errs > t;
        if play && SIDE_INFO.load(Ordering::Relaxed) {
            dec.apply_side_info(info);
        }
        if play {
            dec.apply_resync(blk as u32, resync);
        }
        for c in coded {
            let (mut dl, mut dr) = ([0i32; GROUP], [0i32; GROUP]);
            if play {
                dec.decode(c, &mut dl, &mut dr);
            } else {
                dec.conceal(&mut dl, &mut dr);
                lost += 1;
            }
            raw_l.extend_from_slice(&dl);
            raw_r.extend_from_slice(&dr);
        }
    }
    let out = Audio { l: raw_l[delay..delay + n].to_vec(), r: raw_r[delay..delay + n].to_vec() };
    RunResult { out, reference, bits_per_group: enc.bits_per_group(), delay: delay as u32, groups, lost }
}

struct Metrics {
    snr_db: f64,
    seg_snr_db: f64,
    /// Segmental SNR over the quietest fifth of the active 20 ms segments.
    quiet_snr_db: f64,
    peak_err_dbfs: f64,
    /// Worst band's noise-to-signal per 20 ms segment (the three 6 kHz bands below 18 kHz from the 16-tap QMF
    /// tree, signal floored at -90 dBFS so inaudible noise does not count), dB, averaged over
    /// the active segments and over the quietest fifth: noise the music does not cover, such
    /// as a full-band coder's high-frequency hiss under a quiet low note (2026-09-30).
    band_nmr_db: f64,
    quiet_band_nmr_db: f64,
}

thread_local! {
    /// Bench: (segment power, band, NMR dB) of the last `metrics` call, for per-band diagnosis.
    static BAND_DIAG: std::cell::RefCell<Vec<(f64, usize, f64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Per-band NMR over the quietest fifth of the active segments of the last `metrics` call.
fn band_diag_quiet() -> [f64; 4] {
    BAND_DIAG.with(|d| {
        let v = d.borrow();
        let mut ps: Vec<f64> = v.iter().filter(|x| x.1 == 0).map(|x| x.0).collect();
        ps.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let cut = ps.get(ps.len() / 5).copied().unwrap_or(0.0);
        let mut out = [0f64; 4];
        for b in 0..4 {
            let xs: Vec<f64> = v.iter().filter(|x| x.1 == b && x.0 <= cut).map(|x| x.2).collect();
            out[b] = if xs.is_empty() { 0.0 } else { xs.iter().sum::<f64>() / xs.len() as f64 };
        }
        out
    })
}

/// Per-20 ms-segment band energies (4 bands) of a stereo signal, both channels summed.
fn band_energies(a: &Audio, seg: usize) -> Vec<[f64; 4]> {
    let mut out = Vec::new();
    for ch in [&a.l, &a.r] {
        let mut an = Tree4Analysis::new(Taps::T16);
        let n = ch.len() / 4 * 4;
        let mut k = 0;
        let mut i = 0;
        while i < n {
            let x = [0, 1, 2, 3].map(|j| ch[i + j] as f32 / FULL_SCALE as f32);
            let b = an.process(&x);
            let s = (i / seg) as usize;
            while out.len() <= s {
                out.push([0f64; 4]);
            }
            for (e, v) in out[s].iter_mut().zip(b) {
                *e += (v as f64) * (v as f64);
            }
            i += 4;
            k += 1;
        }
        let _ = k;
    }
    out
}

fn metrics(input: &Audio, out: &Audio) -> Metrics {
    let n = input.l.len();
    let mut sig = 0f64;
    let mut err = 0f64;
    let mut peak = 0f64;
    let seg = 960usize; // 20 ms
    let mut seg_sum = 0f64;
    let mut seg_count = 0usize;
    let mut segs: Vec<(f64, f64)> = Vec::new(); // (signal power, seg snr)
    let mut i = 0;
    while i < n {
        let end = (i + seg).min(n);
        let (mut s, mut e) = (0f64, 0f64);
        for j in i..end {
            for (x, y) in [(input.l[j], out.l[j]), (input.r[j], out.r[j])] {
                let x = x as f64 / FULL_SCALE as f64;
                let y = y as f64 / FULL_SCALE as f64;
                s += x * x;
                let d = x - y;
                e += d * d;
                peak = peak.max(d.abs());
            }
        }
        sig += s;
        err += e;
        let seg_len = ((end - i) * 2) as f64;
        if s / seg_len > 1e-6 {
            // segment above −60 dBFS
            let snr = 10.0 * ((s / e.max(1e-30)).log10()).clamp(-20.0, 80.0);
            seg_sum += snr;
            seg_count += 1;
            segs.push((s / seg_len, snr));
        }
        i = end;
    }
    // banded noise-to-signal: the error signal through the same filter bank
    let err_audio = Audio {
        l: input.l.iter().zip(&out.l).map(|(x, y)| x - y).collect(),
        r: input.r.iter().zip(&out.r).map(|(x, y)| x - y).collect(),
    };
    let (sb, nb) = (band_energies(input, seg), band_energies(&err_audio, seg));
    BAND_DIAG.with(|d| d.borrow_mut().clear());
    let floor = 1e-9 * (seg as f64 / 4.0) * 2.0; // -90 dBFS per band sample, both channels
    let mut bands: Vec<(f64, f64)> = Vec::new(); // (segment power, worst-band NMR dB)
    for (k, (s4, n4)) in sb.iter().zip(&nb).enumerate() {
        let p: f64 = s4.iter().sum::<f64>() / (seg as f64 / 4.0 * 2.0);
        if p <= 1e-6 || k == 0 {
            continue; // below -60 dBFS, or the first segment (filter warm-up)
        }
        // 0-18 kHz: the top band (18-24 kHz) is above most hearing
        let worst = (0..3).map(|b| 10.0 * ((n4[b] + 1e-30) / (s4[b] + floor)).log10()).fold(f64::MIN, f64::max);
        for b in 0..4 {
            BAND_DIAG.with(|d| d.borrow_mut().push((p, b, 10.0 * ((n4[b] + 1e-30) / (s4[b] + floor)).log10())));
        }
        bands.push((p, worst));
    }
    bands.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let qb = (bands.len() / 5).max(1).min(bands.len().max(1));
    let band_nmr_db = if bands.is_empty() { 0.0 } else { bands.iter().map(|x| x.1).sum::<f64>() / bands.len() as f64 };
    let quiet_band_nmr_db = if bands.is_empty() { 0.0 } else { bands[..qb].iter().map(|x| x.1).sum::<f64>() / qb as f64 };
    segs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let q = (segs.len() / 5).max(1).min(segs.len().max(1));
    let quiet = if segs.is_empty() {
        0.0
    } else {
        segs[..q].iter().map(|x| x.1).sum::<f64>() / q as f64
    };
    Metrics {
        snr_db: 10.0 * (sig / err.max(1e-30)).log10(),
        seg_snr_db: if seg_count > 0 {
            seg_sum / seg_count as f64
        } else {
            0.0
        },
        quiet_snr_db: quiet,
        peak_err_dbfs: 20.0 * peak.max(1e-12).log10(),
        band_nmr_db,
        quiet_band_nmr_db,
    }
}

// ---------------------------------------------------------------- external round-trips

/// Find the lag (candidate delayed relative to reference, may be negative)
/// by cross-correlation of the mono mixes, coarse (stride 8) then fine.
fn find_lag(reference: &Audio, cand: &Audio, max_lag: i64) -> i64 {
    let n = reference
        .l
        .len()
        .min(cand.l.len())
        .min(SAMPLE_RATE as usize * 15);
    let rm: Vec<f64> = (0..n)
        .map(|i| reference.l[i] as f64 + reference.r[i] as f64)
        .collect();
    let cm: Vec<f64> = (0..n)
        .map(|i| cand.l[i] as f64 + cand.r[i] as f64)
        .collect();
    let corr = |lag: i64, stride: usize| -> f64 {
        let mut acc = 0f64;
        let mut i = 0usize;
        while i < n {
            let j = i as i64 + lag; // candidate index
            if j >= 0 && (j as usize) < n {
                acc += rm[i] * cm[j as usize];
            }
            i += stride;
        }
        acc
    };
    let mut best = 0i64;
    let mut best_v = f64::MIN;
    let mut lag = -max_lag;
    while lag <= max_lag {
        let v = corr(lag, 8);
        if v > best_v {
            best_v = v;
            best = lag;
        }
        lag += 1;
    }
    let coarse = best;
    for lag in coarse - 12..=coarse + 12 {
        let v = corr(lag, 1);
        if v > best_v {
            best_v = v;
            best = lag;
        }
    }
    best
}

/// Shift `cand` by `lag` so it lines up with `reference`, pad/trim to the reference length.
fn align(reference: &Audio, cand: &Audio, lag: i64) -> Audio {
    let n = reference.l.len();
    let mut l = vec![0i32; n];
    let mut r = vec![0i32; n];
    for i in 0..n {
        let j = i as i64 + lag;
        if j >= 0 && (j as usize) < cand.l.len() {
            l[i] = cand.l[j as usize];
            r[i] = cand.r[j as usize];
        }
    }
    Audio { l, r }
}

struct Extra {
    name: String,
    audio: Audio,
    lag: i64,
}

fn load_extras(reference: &Audio, specs: &[String]) -> Vec<Extra> {
    specs
        .iter()
        .map(|spec| {
            let (name, path) = spec
                .split_once('=')
                .unwrap_or_else(|| die(&format!("--extra wants name=path, got {spec}")));
            let raw = read_wav(Path::new(path));
            let lag = find_lag(reference, &raw, 9600);
            let audio = align(reference, &raw, lag);
            Extra {
                name: name.to_string(),
                audio,
                lag,
            }
        })
        .collect()
}

// ---------------------------------------------------------------- synthetic reference

fn gen(seconds: f32) -> Audio {
    let n = (seconds * SAMPLE_RATE as f32) as usize;
    let mut l = vec![0i32; n];
    let mut r = vec![0i32; n];
    let fs = SAMPLE_RATE as f32;
    let mut rng = Lcg(7);
    let seg = n as f32 / 6.0;
    let mut ph = 0f32;
    let mut pink = [0f32; 7];
    for i in 0..n {
        let t = i as f32 / fs;
        let which = ((i as f32) / seg) as usize;
        let local = (i as f32 - which as f32 * seg) / seg; // 0..1 within segment
        let (mut a, mut b) = (0f32, 0f32);
        match which {
            0 => {
                // log sweep 20 Hz → 20 kHz at −6 dBFS, right channel 90° shifted
                let f = 20.0 * (1000.0f32).powf(local);
                ph += std::f32::consts::TAU * f / fs;
                a = 0.5 * ph.sin();
                b = 0.5 * ph.cos();
            }
            1 => {
                // piano-ish struck chord, retriggered every 0.5 s, long decay
                let tt = (t % 0.5) + 0.02;
                for (k, f) in [(1.0, 220.0), (0.6, 277.2), (0.5, 329.6), (0.3, 440.0)] {
                    for h in 1..=6 {
                        let amp = k * 0.25 / (h as f32 * h as f32) * (-tt * (1.5 + h as f32)).exp();
                        a += amp * (std::f32::consts::TAU * f * h as f32 * t).sin();
                        b +=
                            amp * (std::f32::consts::TAU * f * h as f32 * t + 0.3 * h as f32).sin();
                    }
                }
            }
            2 => {
                // pink-ish noise bursts at −12 dBFS, 100 ms on / 100 ms off
                let white = rng.next_f64() as f32 * 2.0 - 1.0;
                // Paul Kellet's pink filter
                pink[0] = 0.99886 * pink[0] + white * 0.0555179;
                pink[1] = 0.99332 * pink[1] + white * 0.0750759;
                pink[2] = 0.96900 * pink[2] + white * 0.1538520;
                pink[3] = 0.86650 * pink[3] + white * 0.3104856;
                pink[4] = 0.55000 * pink[4] + white * 0.5329522;
                pink[5] = -0.7616 * pink[5] - white * 0.0168980;
                let p = (pink[0]
                    + pink[1]
                    + pink[2]
                    + pink[3]
                    + pink[4]
                    + pink[5]
                    + pink[6]
                    + white * 0.5362)
                    * 0.11;
                pink[6] = white * 0.115926;
                let gate = if (t % 0.2) < 0.1 { 1.0 } else { 0.0 };
                a = 0.25 * p * gate;
                b = 0.25 * p * gate;
            }
            3 => {
                // quiet material: 1 kHz at −30 dBFS with a slow tremolo, tests noise floor
                let env = 0.5 + 0.5 * (std::f32::consts::TAU * 0.7 * t).sin();
                a = 0.0316 * env * (std::f32::consts::TAU * 1000.0 * t).sin();
                b = a;
            }
            4 => {
                // hard-panned: 440 Hz left, 660 Hz right, −12 dBFS, stresses mid/side
                a = 0.25 * (std::f32::consts::TAU * 440.0 * t).sin();
                b = 0.25 * (std::f32::consts::TAU * 660.0 * t).sin();
            }
            _ => {
                // transients: 2 ms clicks every 250 ms over a soft pad
                let pad = 0.05
                    * ((std::f32::consts::TAU * 110.0 * t).sin()
                        + 0.5 * (std::f32::consts::TAU * 165.0 * t).sin());
                let tt = t % 0.25;
                let click = if tt < 0.002 {
                    0.6 * (1.0 - tt / 0.002) * (std::f32::consts::TAU * 3000.0 * tt).sin()
                } else {
                    0.0
                };
                a = pad + click;
                b = pad - click;
            }
        }
        l[i] = ((a.clamp(-0.999, 0.999)) * FULL_SCALE as f32) as i32;
        r[i] = ((b.clamp(-0.999, 0.999)) * FULL_SCALE as f32) as i32;
    }
    Audio { l, r }
}

// ---------------------------------------------------------------- commands

const fn osrf_codec_key_len() -> usize {
    32
}

struct LinkResult {
    out: Audio,
    reference: Audio,
    stats: osrf_audio::RxStats,
    /// Per-branch deframer statistics on the stream PHY.
    framing: Vec<DeframerStats>,
    /// Blocks the deframers delivered, and how many the transport refused
    /// (duplicates from the other branch, stale, or out of sequence).
    offers: (u32, u32),
    /// Copies whose check passed (every codeword decoded, the tag verified) with a descriptor,
    /// resync field or protected bit not the one sent: a miscorrection the tag let through
    /// (1 in 256 of them), played as good audio unless the re-arm conceals it.  Checked on
    /// every copy offered (the sim PHY), whether or not it is the one played.
    wrong_accepted: u32,
    /// Blocks the pack **played** (not concealed) with any bit of the descriptor, the decoded
    /// mix's resync field or any of its codec bits (protected or bare) not the one sent: the
    /// tick proxy (`docs/link/detect_all.md`).  Exact on one branch; on two, a period counts if
    /// any copy that passed its check was wrong.
    wrong_played: u32,
    /// Blocks the pack played, and of those the ones within 30 blocks (10 ms) of a concealed one.
    played: u32,
    /// Per played block: the period index in the output (0-based, input blocks) and whether it
    /// was concealed, for `--clicks`.
    lost_blocks: Vec<bool>,
}

/// Whether a checked block's descriptor, mix `mix`'s resync field and **every** one of its codec
/// bits (protected and bare) equal `sent`'s (both unmasked).
fn mix_equal(plan: &BlockPlan, mix: usize, a: &[u8], sent: &[u8]) -> bool {
    let get = |b: &[u8], i: u32| b[(i / 8) as usize] >> (7 - i % 8) & 1;
    let eq = |o: u32, n: u32| (o..o + n).all(|i| get(a, i) == get(sent, i));
    let mp = &plan.mixes[mix];
    eq(0, osrf_link_mode::BLOCK_DESC_BITS)
        && eq(mp.resync_start, mp.resync_bits)
        && (0..GROUPS_PER_BLOCK).all(|g| eq(mp.group_start[g], mp.bits_per_group))
}

/// Whether a checked block's descriptor, resync fields and protected bits all equal `sent`'s
/// (both unmasked).
fn protected_equal(plan: &BlockPlan, a: &[u8], sent: &[u8]) -> bool {
    let get = |b: &[u8], i: u32| b[(i / 8) as usize] >> (7 - i % 8) & 1;
    let eq = |o: u32, n: u32| (o..o + n).all(|i| get(a, i) == get(sent, i));
    if !eq(0, osrf_link_mode::BLOCK_DESC_BITS) {
        return false;
    }
    (0..plan.n_mixes).all(|m| {
        let mp = &plan.mixes[m];
        eq(mp.resync_start, mp.resync_bits) && (0..GROUPS_PER_BLOCK).all(|g| eq(mp.prot_at(g), mp.prot_bits))
    })
}

/// Deterministic xorshift for the bit-level impairments.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn chance(&mut self, p: f64) -> bool {
        (self.next() % 1_000_000_007) as f64 / 1_000_000_007.0 < p
    }
}

/// `link --ge L`: a Gilbert–Elliott bit channel (as `pcm-fec`'s burst channel): bursts of mean
/// length `L` bits in which half the bits flip, starting at the rate that makes the mean bit
/// error rate `ber`.  Its state runs on across blocks (a burst can straddle two).
struct Ge {
    rng: Rng,
    q: f64,
    leave: f64,
    bad: bool,
}
impl Ge {
    fn new(seed: u64, ber: f64, l: u32) -> Ge {
        let l = l.max(1) as f64;
        Ge { rng: Rng(seed | 1), q: (ber / (0.5 * l - ber * l)).max(0.0), leave: 1.0 / l, bad: false }
    }
    /// Whether the next bit flips.
    fn flip(&mut self) -> bool {
        if self.bad {
            if self.rng.chance(self.leave) {
                self.bad = false;
            }
        } else if self.rng.chance(self.q) {
            self.bad = true;
        }
        self.bad && self.rng.next() & 1 == 1
    }
    fn apply(&mut self, bytes: &mut [u8]) {
        for b in bytes.iter_mut() {
            for i in (0..8).rev() {
                if self.flip() {
                    *b ^= 1 << i;
                }
            }
        }
    }
}

/// One diversity branch of the stream PHY: the air between the framer and
/// its own deframer, with fades, bit errors and clock slips at bit level.
struct StreamBranch {
    rng: Rng,
    deframer: Deframer,
    /// Bits waiting to be packed into words for the deframer.
    bits: Vec<bool>,
    fade_left: u32,
    /// `--ge`: bit errors in bursts instead of independent ones.
    ge: Option<Ge>,
}

impl StreamBranch {
    fn new(seed: u64, format: Format) -> Self {
        StreamBranch {
            rng: Rng(seed | 1),
            deframer: Deframer::new(format),
            bits: Vec::new(),
            fade_left: 0,
            ge: None,
        }
    }
    /// Pass one block's worth of words through the air and the deframer;
    /// hand recovered blocks (period, payload) to `deliver`.
    fn air(
        &mut self,
        words: &[u32],
        loss: f64,
        burst: u32,
        ber: f64,
        slips_per_block: f64,
        deliver: &mut impl FnMut(u32, &[u8]),
    ) {
        if self.fade_left == 0 && self.rng.chance(loss) {
            self.fade_left = burst;
        }
        let fading = self.fade_left > 0;
        if fading {
            self.fade_left -= 1;
        }
        for w in words {
            for i in (0..32).rev() {
                let mut b = (w >> i) & 1 == 1;
                if fading {
                    b = self.rng.next() & 1 == 1;
                } else if let Some(ge) = self.ge.as_mut() {
                    b ^= ge.flip();
                } else if ber > 0.0 && self.rng.chance(ber) {
                    b = !b;
                }
                self.bits.push(b);
            }
        }
        if slips_per_block > 0.0 && self.rng.chance(slips_per_block) {
            // A slip: the receiver's clock gained or lost one bit.
            let at = (self.rng.next() as usize) % self.bits.len().max(1);
            if self.rng.next() & 1 == 0 {
                self.bits.remove(at.min(self.bits.len().saturating_sub(1)));
            } else {
                self.bits.insert(at, true);
            }
        }
        let whole = self.bits.len() / 32 * 32;
        for chunk in self.bits[..whole].chunks(32) {
            let mut w = 0u32;
            for (i, b) in chunk.iter().enumerate() {
                if *b {
                    w |= 1 << (31 - i);
                }
            }
            self.deframer.push_word(w, &mut |blk| {
                let keep = KEEP_FAILED_SYNC.load(Ordering::Relaxed);
                if let (Some(p), true) = (blk.period, blk.sync_ok || keep) {
                    if !blk.sync_ok {
                        FAILED_SYNC_KEPT.fetch_add(1, Ordering::Relaxed);
                    }
                    deliver(p, blk.payload());
                }
            });
        }
        self.bits.drain(..whole);
    }
}

fn make_mode_codec(c: ModeCodec, fx: bool) -> Box<dyn Codec> {
    match (c, fx) {
        (ModeCodec::Subband(cfg), false) => Box::new(SubbandAdpcm::new(*cfg)),
        (ModeCodec::Fullband(cfg), false) => Box::new(FullbandAdpcm::new(*cfg)),
        // Presets with bands above eight bits require the ten-bit engine.
        (ModeCodec::Subband(cfg), true) if cfg.alloc_a.iter().chain(cfg.alloc_b.iter()).any(|&b| b > 8) => Box::new(HqSubbandAdpcmFx::new(*cfg)),
        (ModeCodec::Subband(cfg), true) if ns_active(cfg) => Box::new(SubbandAdpcmNsFx::new(*cfg)),
        (ModeCodec::Subband(cfg), true) => Box::new(SubbandAdpcmFx::new(*cfg)),
        (ModeCodec::Fullband(cfg), true) => Box::new(FullbandAdpcmFx::new(*cfg)),
        (ModeCodec::Pcm(cfg), _) => Box::new(osrf_codec::pcm::PcmLink::new(*cfg)),
    }
}

/// The preset asks for the lab's in-band noise feedback (`SubbandAdpcmNsFx`'s encoder).
fn ns_active(cfg: &Config) -> bool {
    (cfg.ns_gamma.iter().any(|&g| g > 0.0) && cfg.ns_order > 0) || cfg.ns_tilt.iter().any(|&t| t != 0.0)
}

/// The whole chain: every mix's encoder → Transmitter → simulator PHY
/// (one transmitter, `branches` receivers with independent fades) →
/// Receiver (dedup, FEC, concealment) → the pack's decoder for `mix`.
/// Every mix carries the same input so the block is realistically full.
#[allow(clippy::too_many_arguments)]
fn run_link(
    mode: &'static link_mode::LinkMode,
    layout: &'static [Width],
    mix: usize,
    listen: Listen,
    input: &Audio,
    branches: usize,
    loss: f64,
    burst: u32,
    ber: f64,
    seed: u64,
    wrong_key: bool,
    stream: bool,
    slips: f64,
    pack: bool,
    plc_style: osrf_audio::plc::Style,
    ge: u32,
) -> LinkResult {
    let mix = mix.min(layout.len() - 1);
    let plan = BlockPlan::new(mode, layout).unwrap_or_else(|e| die(&format!("{e:?}")));
    // the 1 Mb/s carrier, or the PROVISIONAL ~2 Mb/s one for a block that needs it (`pcm`)
    let (format, shape) = match SYNC_BITS_LAB.load(Ordering::Relaxed) {
        // lab: the 1 Mb/s block with a shorter sync word and the freed bytes in the payload (the
        // 2 Mb/s shape only for its larger sim slot; the stream format is what the bits see)
        8 if plan.bytes() > DUAL_994K_S8.payload_bytes as usize => (DUAL_2M_PROVISIONAL, shapes::STREAM_2M),
        8 => (DUAL_994K_S8, shapes::STREAM_1),
        16 if plan.bytes() > DUAL_994K.payload_bytes as usize => (DUAL_2M_PROVISIONAL, shapes::STREAM_2M),
        16 => (DUAL_994K, shapes::STREAM_1),
        n => die(&format!("--sync-bits {n}: 8 or 16")),
    };
    let air = Air::new(shape);
    if plan.bytes() > format.payload_bytes as usize {
        die(&format!(
            "{} {:?} needs {} bytes, the stream block carries {}",
            mode.name,
            layout,
            plan.bytes(),
            format.payload_bytes
        ));
    }
    if plan.bytes() > air.caps().tx_slots[0].bytes as usize {
        die(&format!(
            "{} {:?} needs {} bytes, slot carries {}",
            mode.name,
            layout,
            plan.bytes(),
            air.caps().tx_slots[0].bytes
        ));
    }
    let mut phy_tx = air.transmitter();
    // `--ge`: the bit errors come from each branch's burst channel, not the PHY's
    let imp = Impairments {
        loss,
        burst,
        ber: if ge > 0 { 0.0 } else { ber },
        ..Impairments::CLEAN
    };
    let mut ges: Vec<Ge> = (0..branches.max(1)).map(|i| Ge::new(seed.wrapping_mul(0x2545_F491).wrapping_add(i as u64 * 7919), ber, ge)).collect();
    let mut phys_rx: Vec<_> = (0..branches.max(1))
        .map(|i| air.receiver(imp, seed.wrapping_mul(31).wrapping_add(i as u64)))
        .collect();
    // The stream PHY: one framer, one deframer per branch.  Blocks arrive a
    // little late (the deframer reads a block once its last word is in)
    // and the first blocks after lock have no period yet, so the pack plays
    // LEAD blocks behind and the stream starts with WARMUP blocks of
    // silence.  Both PHYs get the same warm-up so the encodings are
    // identical and the outputs compare sample for sample.
    let (warmup, lead) = (32usize, if stream { 2usize } else { 0 });
    let mut framer = Framer::new(format);
    let mut sbranches: Vec<StreamBranch> = (0..branches.max(1))
        .map(|i| {
            let mut b = StreamBranch::new(seed.wrapping_mul(0x9E37_79B9).wrapping_add(i as u64), format);
            if ge > 0 {
                b.ge = Some(Ge::new(seed.wrapping_mul(0x2545_F491).wrapping_add(i as u64 * 7919), ber, ge));
            }
            b
        })
        .collect();
    let slips_per_block = slips / 3000.0;
    let mut offers = (0u32, 0u32);
    let mut encs: Vec<Box<dyn Codec>> = layout
        .iter()
        .map(|&w| make_mode_codec(mode.codec(w), pack))
        .collect();
    let mut dec = make_mode_codec(mode.codec(layout[mix]), pack);
    let mut plc = osrf_audio::plc::Plc::new();
    plc.set_style(plc_style);
    // the pack: the take recorded as a job, replayed on the decoder, then the output concealment
    let mut take = |rx: &mut Receiver, period: u32, dec: &mut Box<dyn Codec>, out: &mut MixBlock| -> bool {
        if !pack {
            return !matches!(rx.take(period, dec.as_mut() as &mut dyn Decoder, out), osrf_audio::Outcome::Decoded { concealed: 0, .. });
        }
        let mut job = DecodeJob::new(listen);
        let mut scratch = MixBlock::SILENCE;
        // as the pack's runtime: a block with a group the codec concealed counts as lost too
        let lost = !matches!(rx.take(period, &mut job, &mut scratch), osrf_audio::Outcome::Decoded { concealed: 0, .. });
        job.replay(dec.as_mut() as &mut dyn Decoder, out);
        if lost {
            plc.conceal(out);
        } else {
            plc.play(out);
        }
        lost
    };
    let delay = encs[mix].algorithmic_delay() as usize;
    let mut key = [0x5au8; osrf_codec_key_len()];
    for (i, b) in key.iter_mut().enumerate() {
        *b ^= i as u8;
    }
    let rack_key = StreamKey::new(&key, 0x0BEE);
    let pack_key = if wrong_key {
        key[0] ^= 1;
        StreamKey::new(&key, 0x0BEE)
    } else {
        rack_key.clone()
    };
    let check_key = pack_key.clone();
    let mut sent_plain: std::collections::HashMap<u32, Vec<u8>> = std::collections::HashMap::new();
    let mut wrong_accepted = 0u32;
    let mut wrong_periods: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut copies: std::collections::HashMap<u32, Vec<osrf_audio::CheckIn>> = std::collections::HashMap::new();
    let (mut wrong_played, mut played) = (0u32, 0u32);
    let mut lost_blocks: Vec<bool> = Vec::new();
    let mut tx = Transmitter::new(plan, rack_key);
    let mut rx = Receiver::new(plan, pack_key, mix, listen);
    // What the pack should ideally hear: the input through `listen`, mono-summed for a mono mix.
    let n = input.l.len();
    let reference = {
        let mono = layout[mix] == Width::Mono;
        let (mut l, mut r) = (Vec::with_capacity(n), Vec::with_capacity(n));
        for i in 0..n {
            let (x, y) = (input.l[i], input.r[i]);
            let sum = ((x as i64 + y as i64) / 2) as i32;
            let (a, b) = if mono {
                (sum, sum)
            } else {
                match listen {
                    Listen::Stereo | Listen::Mono => (x, y),
                    Listen::Left => (x, x),
                    Listen::Right => (y, y),
                    Listen::Sum => (sum, sum),
                }
            };
            l.push(a);
            r.push(b);
        }
        Audio { l, r }
    };
    let blocks = n.div_ceil(SAMPLES_PER_BLOCK) + delay.div_ceil(SAMPLES_PER_BLOCK);
    let (mut raw_l, mut raw_r) = (
        Vec::with_capacity(blocks * SAMPLES_PER_BLOCK),
        Vec::with_capacity(blocks * SAMPLES_PER_BLOCK),
    );
    let mut buf = [0u8; MAX_BLOCK_BYTES];
    let mut rbuf = [0u8; MAX_BLOCK_BYTES];
    let mono_in = |i: usize| ((input.l[i] as i64 + input.r[i] as i64) / 2) as i32;
    let mut words: Vec<u32> = Vec::new();
    for k in 0..blocks + warmup + lead {
        // Period k carries input block k − warmup (silence outside the input).
        let kb = k as isize - warmup as isize;
        let mut audio = vec![MixBlock::SILENCE; layout.len()];
        for (mi, w) in layout.iter().enumerate() {
            for g in 0..GROUPS_PER_BLOCK {
                for i in 0..GROUP {
                    let idx = kb * SAMPLES_PER_BLOCK as isize + (g * GROUP + i) as isize;
                    if idx >= 0 && (idx as usize) < n {
                        let idx = idx as usize;
                        if *w == Width::Mono {
                            audio[mi].left[g][i] = mono_in(idx);
                        } else {
                            audio[mi].left[g][i] = input.l[idx];
                            audio[mi].right[g][i] = input.r[idx];
                        }
                    }
                }
            }
        }
        let mut er: Vec<&mut dyn Encoder> = encs
            .iter_mut()
            .map(|e| e.as_mut() as &mut dyn Encoder)
            .collect();
        let slot = block_on(phy_tx.next_tx_slot());
        let len = tx.encode_block(slot.period, &mut er, &audio, &mut buf);
        {
            let mut p = buf[..len].to_vec();
            check_key.xor_keystream(slot.period, &mut p);
            sent_plain.insert(slot.period, p);
            sent_plain.remove(&slot.period.wrapping_sub(64));
        }
        if stream {
            words.clear();
            framer.push_block(slot.period, &buf[..len], &mut |w| words.push(w));
            let pb = plan.bytes();
            for br in sbranches.iter_mut() {
                br.air(
                    &words,
                    loss,
                    burst,
                    ber,
                    slips_per_block,
                    &mut |p, payload| {
                        offers.0 += 1;
                        // the `wrong` count on the stream PHY too (`docs/link/air_overhead.md`)
                        if let Some(sent) = sent_plain.get(&p) {
                            let mut input = osrf_audio::CheckIn { period: p, len: pb as u16, block: [0; MAX_BLOCK_BYTES] };
                            input.block[..pb].copy_from_slice(&payload[..pb]);
                            check_key.xor_keystream(p, &mut input.block[..pb]);
                            let c = osrf_audio::check_block(&plan, mix, &check_key, &input);
                            if c.uncorrectable.is_none() && c.tag_ok && !protected_equal(&plan, &c.block, sent) {
                                wrong_accepted += 1;
                            }
                            if c.uncorrectable.is_none() && c.tag_ok && !mix_equal(&plan, mix, &c.block, sent) {
                                wrong_periods.insert(p);
                            }
                        }
                        if !rx.offer(p, &payload[..pb]) {
                            offers.1 += 1;
                        }
                    },
                );
            }
        } else {
            block_on(phy_tx.tx(slot.slot, &buf[..len])).unwrap();
            for (bi, br) in phys_rx.iter_mut().enumerate() {
                loop {
                    match block_on(br.rx(&mut rbuf)) {
                        Ok(m) => {
                            if ge > 0 {
                                ges[bi].apply(&mut rbuf[..m.len]);
                            }
                            if let Some(sent) = sent_plain.get(&m.period) {
                                let mut input = osrf_audio::CheckIn { period: m.period, len: m.len as u16, block: [0; MAX_BLOCK_BYTES] };
                                input.block[..m.len].copy_from_slice(&rbuf[..m.len]);
                                check_key.xor_keystream(m.period, &mut input.block[..m.len]);
                                let c = osrf_audio::check_block(&plan, mix, &check_key, &input);
                                if c.uncorrectable.is_none() && c.tag_ok && !protected_equal(&plan, &c.block, sent) {
                                    wrong_accepted += 1;
                                }
                                // the played-wrong count: the copies of a period are scored as the
                                // receiver pairs them (below, after every branch), not one by one
                                copies.entry(m.period).or_default().push(input);
                            }
                            rx.offer(m.period, &rbuf[..m.len]);
                        }
                        Err(PhyError::Timeout) => break,
                        Err(e) => die(&format!("sim: {e:?}")),
                    }
                }
                br.tick();
            }
            // every branch's copy of a period is in: one copy is checked alone, two as the
            // receiver's pairing checks them (`check_pair_tie`, branch 0 first and preferred), so
            // with two branches a period counts wrong only if the copy pairing plays is wrong
            for (period, v) in copies.drain() {
                let Some(sent) = sent_plain.get(&period) else { continue };
                let c = if v.len() >= 2 {
                    osrf_audio::check_pair_tie(&plan, mix, &check_key, &v[0], None, &v[1], false).out
                } else {
                    osrf_audio::check_block(&plan, mix, &check_key, &v[0])
                };
                if c.uncorrectable.is_none() && c.tag_ok && !mix_equal(&plan, mix, &c.block, sent) {
                    wrong_periods.insert(period);
                }
            }
        }
        // Play period k − lead; its output belongs to input block k − lead − warmup.
        if k < lead + warmup {
            if k >= lead {
                let mut out = MixBlock::SILENCE;
                take(&mut rx, (k - lead) as u32, &mut dec, &mut out);
            }
            continue;
        }
        let mut out = MixBlock::SILENCE;
        let p = (k - lead) as u32;
        let lost = take(&mut rx, p, &mut dec, &mut out);
        if !lost {
            played += 1;
            if wrong_periods.contains(&p) {
                wrong_played += 1;
            }
        }
        wrong_periods.remove(&p);
        lost_blocks.push(lost);
        for g in 0..GROUPS_PER_BLOCK {
            raw_l.extend_from_slice(&out.left[g]);
            raw_r.extend_from_slice(&out.right[g]);
        }
    }
    let out = Audio {
        l: raw_l[delay..delay + n].to_vec(),
        r: raw_r[delay..delay + n].to_vec(),
    };
    LinkResult {
        out,
        reference,
        stats: rx.stats,
        framing: if stream {
            sbranches.iter().map(|b| b.deframer.stats).collect()
        } else {
            Vec::new()
        },
        offers,
        wrong_accepted,
        wrong_played,
        played,
        lost_blocks,
    }
}

fn main() {
    let cli = Cli::parse();
    SIDE_INFO.store(!cli.no_side_info, Ordering::Relaxed);
    match cli.cmd {
        Cmd::List => {
            for n in codec_names() {
                let c = make(n, None).unwrap();
                let tag = if is_shipping(n) { "ship" } else { "lab " };
                let ch = if c.channels() == 1 {
                    "mono  "
                } else {
                    "stereo"
                };
                println!(
                    "{tag} {n:12} {ch} {:7.0} kb/s  delay {:3} samples ({:.2} ms)",
                    kbps(c.bits_per_group()),
                    c.algorithmic_delay(),
                    c.algorithmic_delay() as f32 / 48.0
                );
            }
        }
        Cmd::Gen { out, seconds, tone } => {
            let a = match tone {
                Some(f) => {
                    let n = (seconds * SAMPLE_RATE as f32) as usize;
                    let v: Vec<i32> = (0..n)
                        .map(|i| {
                            (0.5 * (std::f32::consts::TAU * f * i as f32 / SAMPLE_RATE as f32)
                                .sin()
                                * FULL_SCALE as f32) as i32
                        })
                        .collect();
                    Audio { l: v.clone(), r: v }
                }
                None => gen(seconds),
            };
            write_wav(&out, &a);
            match tone {
                Some(f) => println!("wrote {} ({seconds} s, {f} Hz tone at -6 dBFS)", out.display()),
                None => println!("wrote {} ({seconds} s: sweep | piano-ish decays | pink bursts | quiet 1 kHz | hard pans | clicks)", out.display()),
            }
        }
        Cmd::Report {
            input,
            loss,
            burst,
            chunk,
            ber,
            desc_bits,
            prot_bands,
            bch_m,
            bch_t,
            taps,
            seed,
            extras,
        } => {
            let taps = taps.map(taps_of);
            let a = read_wav(&input);
            let extras = load_extras(&a, &extras);
            let chunk_len = if chunk > 0.0 {
                (chunk * SAMPLE_RATE as f32) as usize
            } else {
                0
            };
            let nchunks = if chunk_len > 0 {
                a.l.len().div_ceil(chunk_len)
            } else {
                0
            };
            print!(
                "{:<10} {:>8} {:>10} {:>9} {:>9} {:>9} {:>9} {:>8} {:>9} {:>7}",
                "codec", "kb/s", "delay(ms)", "SNR dB", "segSNR", "quietSNR", "peakErr", "bandNMR", "qBandNMR", "lost"
            );
            for k in 0..nchunks {
                print!(" {:>6}", format!("c{k}"));
            }
            println!();
            // LAB_ONLY=a,b,c: score only these codecs, in this order (the full list takes
            // minutes); any name `make` takes, overrides (`sb372rs_m168~A9.6.4.4_fx`) included
            let only: Option<Vec<String>> = std::env::var("LAB_ONLY").ok().map(|v| v.split(',').map(|x| x.to_string()).collect());
            let names: Vec<String> = match &only {
                Some(o) => o.clone(),
                None => codec_names().into_iter().map(String::from).collect(),
            };
            for n in names.iter().map(String::as_str) {
                let (mut e, mut d) = match (make(n, taps), make(n, taps)) {
                    (Some(e), Some(d)) => (e, d),
                    _ => die(&format!("unknown codec {n}")),
                };
                let res = if ber > 0.0 {
                    let cfg = preset_with_overrides(n.strip_suffix("_fx").unwrap_or(n))
                        .unwrap_or_else(|| die(&format!("--ber takes sub-band presets; {n} is not one")));
                    let fec = BerFec { desc_bits, prot_bands, m: bch_m, t: bch_t };
                    run_codec_ber(e.as_mut(), d.as_mut(), &a, &cfg, ber, fec, seed)
                } else {
                    run_codec_burst(e.as_mut(), d.as_mut(), &a, loss, burst, seed)
                };
                // LAB_VS_TREE=1: score a sub-band codec against its own filter tree's output with
                // nothing quantised, not against the input: the trees are not perfect
                // reconstruction (a linear ripple of a few hundredths of a dB caps the 16+8 tree
                // at ~45 dB SNR against the input), which hides what extra bits buy (2026-10-14)
                let tree_ref = match std::env::var("LAB_VS_TREE").is_ok() {
                    true => sub_band_taps(n, taps).map(|t| tree_passthrough(&res.reference, t)),
                    false => None,
                };
                let m = metrics(tree_ref.as_ref().unwrap_or(&res.reference), &res.out);
                print!(
                    "{:<10} {:>8.0} {:>10.2} {:>9.1} {:>9.1} {:>9.1} {:>9.1} {:>8.1} {:>9.1} {:>7}",
                    n,
                    kbps(res.bits_per_group),
                    res.delay as f32 / 48.0,
                    m.snr_db,
                    m.seg_snr_db,
                    m.quiet_snr_db,
                    m.peak_err_dbfs,
                    m.band_nmr_db,
                    m.quiet_band_nmr_db,
                    format!("{}/{}", res.lost, res.groups)
                );
                if std::env::var("LAB_BANDS").is_ok() {
                    let q = band_diag_quiet();
                    print!("  quiet per band {:.1} {:.1} {:.1} {:.1}", q[0], q[1], q[2], q[3]);
                }
                for k in 0..nchunks {
                    let s0 = k * chunk_len;
                    let s1 = ((k + 1) * chunk_len).min(a.l.len());
                    let sub_in = Audio {
                        l: res.reference.l[s0..s1].to_vec(),
                        r: res.reference.r[s0..s1].to_vec(),
                    };
                    let sub_out = Audio {
                        l: res.out.l[s0..s1].to_vec(),
                        r: res.out.r[s0..s1].to_vec(),
                    };
                    print!(" {:>6.1}", metrics(&sub_in, &sub_out).snr_db);
                }
                println!();
            }
            for x in &extras {
                let m = metrics(&a, &x.audio);
                print!(
                    "{:<10} {:>8} {:>10.2} {:>9.1} {:>9.1} {:>9.1} {:>9.1} {:>7}",
                    x.name,
                    "ext",
                    x.lag as f32 / 48.0,
                    m.snr_db,
                    m.seg_snr_db,
                    m.quiet_snr_db,
                    m.peak_err_dbfs,
                    "-"
                );
                for k in 0..nchunks {
                    let s0 = k * chunk_len;
                    let s1 = ((k + 1) * chunk_len).min(a.l.len());
                    let sub_in = Audio {
                        l: a.l[s0..s1].to_vec(),
                        r: a.r[s0..s1].to_vec(),
                    };
                    let sub_out = Audio {
                        l: x.audio.l[s0..s1].to_vec(),
                        r: x.audio.r[s0..s1].to_vec(),
                    };
                    print!(" {:>6.1}", metrics(&sub_in, &sub_out).snr_db);
                }
                println!();
            }
            println!("delay = codec algorithmic delay only (QMF analysis + synthesis); no radio, converters or buffering.");
            if !extras.is_empty() {
                println!("ext rows: delay = measured round-trip lag of the external file (encoder + decoder), aligned before scoring.");
            }
            if nchunks > 0 {
                println!("quietSNR = segmental SNR over the quietest fifth of active 20 ms segments (noise-floor audibility).");
                if nchunks > 0 {
                    println!("c0..cN = SNR per {chunk} s chunk.");
                }
            }
        }
        Cmd::Run {
            input,
            codec,
            out,
            diff,
            diff_gain_db,
            loss,
            gap,
            oracle,
            resync,
            taps,
            seed,
        } => {
            let taps = taps.map(taps_of);
            if let Some(g) = gap {
                let (s, l) = g.split_once(':').unwrap_or_else(|| die("--gap wants start:length in seconds"));
                let s: f32 = s.parse().unwrap_or_else(|_| die("--gap start"));
                let l: f32 = l.parse().unwrap_or_else(|_| die("--gap length"));
                let to_groups = |t: f32| (t * SAMPLE_RATE as f32 / GROUP as f32) as usize;
                *GAP_GROUPS.lock().unwrap() = Some((to_groups(s), to_groups(s + l)));
            }
            let a = read_wav(&input);
            if let Some(parts) = oracle {
                let cfg = presets::ALL
                    .iter()
                    .chain(presets::LAB.iter())
                    .find(|(n, _)| *n == codec)
                    .map(|(_, c)| *c)
                    .unwrap_or_else(|| die("--oracle takes a sub-band preset"));
                let cfg = match taps {
                    Some(t) => Config { taps: t, ..cfg },
                    None => cfg,
                };
                let (s, e) = GAP_GROUPS.lock().unwrap().unwrap_or_else(|| die("--oracle needs --gap"));
                let mut enc = SubbandAdpcm::new(cfg);
                let mut dec = SubbandAdpcm::new(cfg);
                let n = a.l.len();
                let delay = Encoder::algorithmic_delay(&enc) as usize;
                let (mut ol, mut or) = (Vec::new(), Vec::new());
                for g in 0..n.div_ceil(GROUP) + delay.div_ceil(GROUP) {
                    let (mut l, mut r): (Group, Group) = ([0; GROUP], [0; GROUP]);
                    for i in 0..GROUP {
                        let k = g * GROUP + i;
                        if k < n {
                            l[i] = a.l[k];
                            r[i] = a.r[k];
                        }
                    }
                    if g == e {
                        dec.sync_from(&enc, parts);
                    }
                    if let Some((q, p)) = resync.as_deref().map(|r| {
                        let (q, p) = r.split_once(':').unwrap_or_else(|| die("--resync wants Q:P"));
                        (q.parse::<f32>().unwrap(), p.parse::<usize>().unwrap())
                    }) {
                        // the block starting at this group carries slot (block % P)
                        if g % 4 == 0 && g >= e && g < e + 64 * 4 {
                            let slot = (g / 4) % p;
                            // RESYNC_ONCE=1: each band only at its first refresh after the loss
                            let once = std::env::var("RESYNC_ONCE").map_or(false, |v| v == "1");
                            let first = (g - e) / 4 < p;
                            if slot < 8 && (!once || first) {
                                let v = (enc.band_log_step(slot) / q).round() * q;
                                dec.set_band_log_step(slot, v);
                            }
                        }
                    }
                    let info = Encoder::side_info(&enc);
                    let bits = Encoder::encode(&mut enc, &l, &r);
                    let (mut dl, mut dr) = ([0i32; GROUP], [0i32; GROUP]);
                    if g >= s && g < e {
                        Decoder::conceal(&mut dec, &mut dl, &mut dr);
                    } else {
                        Decoder::apply_side_info(&mut dec, info);
                        Decoder::decode(&mut dec, bits, &mut dl, &mut dr);
                    }
                    ol.extend_from_slice(&dl);
                    or.extend_from_slice(&dr);
                }
                let o = Audio { l: ol[delay..delay + n].to_vec(), r: or[delay..delay + n].to_vec() };
                write_wav(&out, &o);
                println!("{codec}: oracle parts {parts} at group {e} → {}", out.display());
                return;
            }
            let mut e = make(&codec, taps)
                .unwrap_or_else(|| die(&format!("unknown codec {codec}; try `list`")));
            let mut d = make(&codec, taps).unwrap();
            let res = run_codec(e.as_mut(), d.as_mut(), &a, loss, seed);
            let m = metrics(&res.reference, &res.out);
            write_wav(&out, &res.out);
            if let Some(d) = diff {
                let g = 10f32.powf(diff_gain_db / 20.0);
                let mut dd = Audio {
                    l: Vec::with_capacity(a.l.len()),
                    r: Vec::with_capacity(a.l.len()),
                };
                for i in 0..a.l.len() {
                    dd.l.push((((a.l[i] - res.out.l[i]) as f32) * g) as i32);
                    dd.r.push((((a.r[i] - res.out.r[i]) as f32) * g) as i32);
                }
                write_wav(&d, &dd);
            }
            println!(
                "{codec}: {:.0} kb/s, delay {} samples ({:.2} ms), SNR {:.1} dB, segSNR {:.1} dB, lost {}/{} groups → {}",
                kbps(res.bits_per_group),
                res.delay,
                res.delay as f32 / 48.0,
                m.snr_db,
                m.seg_snr_db,
                res.lost,
                res.groups,
                out.display()
            );
        }
        Cmd::Sweep {
            input,
            allocs,
            taps,
            orders,
            adapts,
            loads,
            floors,
            mus,
            attacks,
            dithers,
            nfcs,
            preemphs,
            leak_specs,
            loss,
        } => {
            let a = read_wav(&input);
            let leak_sets: Vec<Leaks> = leak_specs
                .iter()
                .map(|l| {
                    let v: Vec<f32> = l
                        .split('/')
                        .map(|x| {
                            x.parse()
                                .unwrap_or_else(|_| die(&format!("bad --leaks {l}")))
                        })
                        .collect();
                    if v.len() != 4 {
                        die("--leaks wants pole/zero/zero_mu/step");
                    }
                    Leaks {
                        pole: v[0],
                        zero: v[1],
                        zero_mu: v[2],
                        step: v[3],
                    }
                })
                .collect();
            let parse4 = |t: &str, what: &str| -> [u8; 4] {
                let v: Vec<u8> = t
                    .split(',')
                    .map(|x| {
                        x.trim()
                            .parse()
                            .unwrap_or_else(|_| die(&format!("bad {what}: {t}")))
                    })
                    .collect();
                match v.len() {
                    1 => [v[0]; 4],
                    4 => [v[0], v[1], v[2], v[3]],
                    _ => die(&format!("{what} needs 1 or 4 numbers: {t}")),
                }
            };
            let loads: Vec<(f32, f32)> = loads
                .iter()
                .map(|l| {
                    let (x, y) = l
                        .split_once('/')
                        .unwrap_or_else(|| die(&format!("--load wants shrink/grow, got {l}")));
                    (
                        x.parse().unwrap_or_else(|_| die("bad load")),
                        y.parse().unwrap_or_else(|_| die("bad load")),
                    )
                })
                .collect();
            println!(
                "{:<12} {:>3} {:>11} {:>5} {:>8} {:>5} {:>4} {:>4} {:>3} {:>4} {:>4} {:>30} {:>5} {:>7} {:>8} {:>7} {:>8}",
                "alloc", "tap", "orders", "adapt", "load", "floor", "mu", "attk", "dth", "nfc", "pre", "leaks p/z/zmu/s", "kb/s", "segSNR", "quietSNR", "peakErr", "lossSNR"
            );
            for spec in &allocs {
                let (mid_side, alloc_a, alloc_b) = match spec.split_once('/') {
                    Some((x, y)) => (true, parse4(x, "alloc"), parse4(y, "alloc")),
                    None => (false, parse4(spec, "alloc"), parse4(spec, "alloc")),
                };
                for &t in &taps {
                    for ord in &orders {
                        let pred_orders = parse4(ord, "orders");
                        for &ad in &adapts {
                            for &(sh, gr) in &loads {
                                for &fl in &floors {
                                    for &mu in &mus {
                                        for &at in &attacks {
                                            for &dth in &dithers {
                                                for &nf in &nfcs {
                                                    for &pe in &preemphs {
                                                        for &lk in &leak_sets {
                                                            let cfg = Config {
                                                                taps: taps_of(t),
                                                                mono: false,
                                                                mid_side,
                                                                adaptive_stereo: false,
                                                                alloc_a,
                                                                alloc_b,
                                                                pred_orders,
                                                                adapt: ad,
                                                                shrink: sh,
                                                                grow: gr,
                                                                floor: fl,
                                                                mu,
                                                                attack: at,
                                                                dither: dth != 0,
                                                                nfc: nf,
                                                                preemph: pe,
                                                                leaks: lk,
                                                                pole_leaks: [0.0; 4],
                                                                pole_a2_max: [0.0; 4],
                                                                band0_emph: 0.0,
                                                                resync_bits: 0,
                                                                trellis_k: 0,
                                                                trellis_d: 0,
                                                                ns_gamma: [0.0; 4],
                                                                ns_order: 0,
                                                                ns_tilt: [0.0; 4],
                                                                ns_hop: 0,
                                                                ns_dec: 0,
                                                                ns_a_only: false,
                                                                ns_int: false,
                                                                blpc: [0; 4],
                                                                blpc_shift: 0,
                                                                blpc_bw: 0.0,
                                                            };
                                                            let mut e = SubbandAdpcm::new(cfg);
                                                            let mut d = SubbandAdpcm::new(cfg);
                                                            let res = run_codec(
                                                                &mut e, &mut d, &a, 0.0, 1,
                                                            );
                                                            let m =
                                                                metrics(&res.reference, &res.out);
                                                            let lossy = if loss > 0.0 {
                                                                let mut e2 = SubbandAdpcm::new(cfg);
                                                                let mut d2 = SubbandAdpcm::new(cfg);
                                                                let r2 = run_codec(
                                                                    &mut e2, &mut d2, &a, loss, 1,
                                                                );
                                                                metrics(&r2.reference, &r2.out)
                                                                    .seg_snr_db
                                                            } else {
                                                                f64::NAN
                                                            };
                                                            println!(
                                                                "{:<12} {:>3} {:>11} {:>5.2} {:>8} {:>5.0} {:>4.0} {:>4.1} {:>3} {:>4.2} {:>4.2} {:>30} {:>5.0} {:>7.1} {:>8.1} {:>7.1} {:>8.1}",
                                                                spec,
                                                                t,
                                                                ord,
                                                                ad,
                                                                format!("{sh}/{gr}"),
                                                                fl,
                                                                mu,
                                                                at,
                                                                dth,
                                                                nf,
                                                                pe,
                                                                format!("{}/{}/{}/{:.5}", lk.pole, lk.zero, lk.zero_mu, lk.step),
                                                                kbps(res.bits_per_group),
                                                                m.seg_snr_db,
                                                                m.quiet_snr_db,
                                                                m.peak_err_dbfs,
                                                                lossy
                                                            );
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Cmd::Time { input, codecs, reps } => {
            let a = read_wav(&input);
            let groups = a.l.len() / GROUP;
            let pcm: Vec<(Group, Group)> = (0..groups)
                .map(|g| (core::array::from_fn(|i| a.l[g * GROUP + i]), core::array::from_fn(|i| a.r[g * GROUP + i])))
                .collect();
            let mut base: Option<(f64, f64)> = None;
            println!("{:<34} {:>12} {:>12} {:>9} {:>9} {:>9}", "codec", "enc ns/grp", "dec ns/grp", "enc x", "dec x", "bytes");
            for n in codecs.split(',') {
                let (mut te, mut td) = (f64::MAX, f64::MAX);
                // one codec's state (an encoder or a decoder), tables included
                let bytes = make(n, None).map_or(0, |c| std::mem::size_of_val(&*c));
                for _ in 0..reps {
                    let (mut e, mut d) = match (make(n, None), make(n, None)) {
                        (Some(e), Some(d)) => (e, d),
                        _ => die(&format!("unknown codec {n}")),
                    };
                    let mut bits = Vec::with_capacity(groups);
                    let t0 = std::time::Instant::now();
                    for (g, (l, r)) in pcm.iter().enumerate() {
                        let f = if g % GROUPS_PER_BLOCK == 0 { Some(e.resync_field((g / GROUPS_PER_BLOCK) as u32)) } else { None };
                        bits.push((e.side_info(), f, e.encode(l, r)));
                    }
                    te = te.min(t0.elapsed().as_secs_f64());
                    let mut sink = 0i64;
                    let t1 = std::time::Instant::now();
                    for (g, &(info, f, b)) in bits.iter().enumerate() {
                        let (mut l, mut r) = ([0i32; GROUP], [0i32; GROUP]);
                        d.apply_side_info(info);
                        if let Some(f) = f {
                            d.apply_resync((g / GROUPS_PER_BLOCK) as u32, f);
                        }
                        d.decode(b, &mut l, &mut r);
                        sink = sink.wrapping_add(l[0] as i64 ^ r[3] as i64);
                    }
                    td = td.min(t1.elapsed().as_secs_f64());
                    std::hint::black_box(sink);
                }
                let (e_ns, d_ns) = (te * 1e9 / groups as f64, td * 1e9 / groups as f64);
                let (be, bd) = *base.get_or_insert((e_ns, d_ns));
                println!("{n:<34} {e_ns:>12.1} {d_ns:>12.1} {:>9.3} {:>9.3} {bytes:>9}", e_ns / be, d_ns / bd);
            }
            println!("host timing (this machine, best of {reps}); ratios are what to scale a board's measured cycles by, an estimate");
        }
        Cmd::Qmf { input, taps, zero, out: out_path } => {
            let a = read_wav(&input);
            let n = a.l.len();
            for &t in &taps {
                let tp = taps_of(t);
                let delay = tree4_delay(tp) as usize;
                let mut out = Audio {
                    l: Vec::with_capacity(n),
                    r: Vec::with_capacity(n),
                };
                for ch in 0..2 {
                    let src = if ch == 0 { &a.l } else { &a.r };
                    let mut an = Tree4Analysis::new(tp);
                    let mut sy = Tree4Synthesis::new(tp);
                    let mut raw = Vec::with_capacity(n + delay + 8);
                    let groups = (n + delay).div_ceil(GROUP) + 1;
                    for g in 0..groups {
                        let mut x = [0f32; 4];
                        for i in 0..4 {
                            let idx = g * GROUP + i;
                            if idx < n {
                                x[i] = src[idx] as f32 / FULL_SCALE as f32;
                            }
                        }
                        let mut b = an.process(&x);
                        for &k in &zero {
                            b[k] = 0.0;
                        }
                        let y = sy.process(&b);
                        for v in y {
                            raw.push((v * FULL_SCALE as f32) as i32);
                        }
                    }
                    let dst = if ch == 0 { &mut out.l } else { &mut out.r };
                    dst.extend_from_slice(&raw[delay..delay + n]);
                }
                let m = metrics(&a, &out);
                println!("taps {t:>2}: delay {:.2} ms, reconstruction SNR {:.1} dB, segSNR {:.1} dB, quietSNR {:.1} dB", delay as f32 / 48.0, m.snr_db, m.seg_snr_db, m.quiet_snr_db);
                if let Some(p) = &out_path {
                    write_wav(p, &out);
                }
            }
        }
        Cmd::Link {
            input,
            mode,
            layout,
            mix,
            listen,
            branches,
            loss,
            burst,
            ber,
            ge,
            seed,
            out,
            wrong_key,
            phy,
            slips,
            pack,
            plc,
            stereo,
            mono,
            fec,
            cw,
            clicks,
            click_db,
            click_hold,
            sync_bits,
            keep_failed_sync,
        } => {
            SYNC_BITS_LAB.store(sync_bits, Ordering::Relaxed);
            KEEP_FAILED_SYNC.store(keep_failed_sync, Ordering::Relaxed);
            let plc_style = match plc.as_str() {
                "repeat" | "current" => osrf_audio::plc::Style::Repeat,
                "mute" => osrf_audio::plc::Style::Mute,
                "xfade" => osrf_audio::plc::Style::RepeatLong,
                other => die(&format!("unknown --plc {other}; mute, repeat or xfade")),
            };
            let a = read_wav(&input);
            let stream = match phy.as_str() {
                "sim" => false,
                "stream" => true,
                other => die(&format!("unknown phy {other}; sim or stream")),
            };
            let widths: Vec<Width> = layout
                .split(',')
                .map(|w| match w.trim() {
                    "stereo" => Width::Stereo,
                    "mono" => Width::Mono,
                    other => die(&format!("unknown width {other}")),
                })
                .collect();
            let layout: &'static [Width] = layouts::row(&widths).map(|r| r.widths()).unwrap_or_else(|| die("layout is not a row of the layout table (docs/link/layouts_any.md), e.g. stereo,stereo | mono,mono,stereo | stereo"));
            let listen = match listen.as_str() {
                "stereo" => Listen::Stereo,
                "left" => Listen::Left,
                "right" => Listen::Right,
                "sum" => Listen::Sum,
                other => die(&format!("unknown listen {other}")),
            };
            let modes: Vec<&'static link_mode::LinkMode> = match mode {
                Some(m) => vec![link_mode::by_name_any(&m)
                    .unwrap_or_else(|| die(&format!("unknown link mode {m}")))],
                None => link_mode::ALL.to_vec(),
            };
            let modes: Vec<&'static link_mode::LinkMode> = match &stereo {
                None => modes,
                Some(name) => {
                    let cfg: &'static Config = Box::leak(Box::new(preset_with_overrides(name).unwrap_or_else(|| die(&format!("unknown sub-band preset {name}")))));
                    let name: &'static str = Box::leak(name.clone().into_boxed_str());
                    modes
                        .into_iter()
                        .map(|m| &*Box::leak(Box::new(link_mode::LinkMode { stereo_name: name, stereo: ModeCodec::Subband(cfg), ..*m })))
                        .collect()
                }
            };
            let modes: Vec<&'static link_mode::LinkMode> = match &mono {
                None => modes,
                Some(name) => {
                    let cfg: &'static Config = Box::leak(Box::new(preset_with_overrides(name).unwrap_or_else(|| die(&format!("unknown sub-band preset {name}")))));
                    let name: &'static str = Box::leak(name.clone().into_boxed_str());
                    modes
                        .into_iter()
                        .map(|m| &*Box::leak(Box::new(link_mode::LinkMode { mono_name: name, mono: ModeCodec::Subband(cfg), ..*m })))
                        .collect()
                }
            };
            let modes: Vec<&'static link_mode::LinkMode> = match fec.as_deref() {
                None => modes,
                Some(f) => {
                    let fec = match f {
                        "low" => link_mode::Fec::Block45LowBand,
                        "low2" => link_mode::Fec::LowBands2,
                        "all" => link_mode::Fec::Block45All,
                        other => die(&format!("unknown --fec {other}; low, low2 or all")),
                    };
                    modes.into_iter().map(|m| &*Box::leak(Box::new(link_mode::LinkMode { fec, ..*m }))).collect()
                }
            };
            let modes: Vec<&'static link_mode::LinkMode> = match cw.as_deref() {
                None => modes,
                Some(c) => {
                    let rule = match c {
                        "same" => link_mode::OneCodeword::Same,
                        "fill" => link_mode::OneCodeword::Fill,
                        "fillall" => link_mode::OneCodeword::FillAll,
                        // `budgetN` / `budgetN_tK`: exactly N parity bits, at most K errors
                        p if p.starts_with("budget") => {
                            let mut it = p[6..].split("_t");
                            let n = it.next().and_then(|x| x.parse().ok()).unwrap_or_else(|| die("--cw budgetN[_tK]"));
                            let t = it.next().map_or(0, |x| x.parse().unwrap_or_else(|_| die("--cw budgetN_tK")));
                            link_mode::OneCodeword::Budget(n, t)
                        }
                        p if p.starts_with("plus") => link_mode::OneCodeword::Plus(p[4..].parse().unwrap_or_else(|_| die("--cw plusN: N bits"))),
                        other => die(&format!("unknown --cw {other}; same, fill, fillall, plusN or budgetN[_tK]")),
                    };
                    modes.into_iter().map(|m| &*Box::leak(Box::new(link_mode::LinkMode { one_codeword: Some(rule), ..*m }))).collect()
                }
            };
            if modes.len() > 1 && out.is_some() {
                die("--out needs --mode");
            }
            println!(
                "link: phy {phy}, layout {:?}, mix {mix}, listen {listen:?}, branches {branches}, fades {loss}/block × {burst} blocks, BER {ber}{}{}{}",
                layout,
                if ge > 0 { format!(" in bursts of ~{ge} bits") } else { String::new() },
                if stream { format!(", slips {slips}/s") } else { String::new() },
                if pack { ", pack path (fixed point, decode job, output PLC)" } else { "" }
            );
            println!(
                "{:<12} {:>7} {:>8} {:>8} {:>8} {:>6} {:>6} {:>6} {:>7} {:>7} {:>6} {:>6} {:>6}",
                "mode",
                "kb/s",
                "codec",
                "SNR",
                "segSNR",
                "quiet",
                "lost",
                "uncorr",
                "fixed",
                "conceal",
                "badtag",
                "rearm",
                "wrong"
            );
            println!("             (+ per mode: played/min with a wrong bit, conceal/s, and with --clicks clicks/min, peak dBFS)");
            for m in modes {
                let r = run_link(
                    m, layout, mix, listen, &a, branches, loss, burst, ber, seed, wrong_key,
                    stream, slips, pack, plc_style, ge,
                );
                let met = metrics(&r.reference, &r.out);
                println!(
                    "{:<12} {:>7} {:>8} {:>8.1} {:>8.1} {:>8.1} {:>6} {:>6} {:>6} {:>7} {:>6} {:>6} {:>6}",
                    m.name,
                    m.air_bits_per_second(layout) / 1000,
                    m.codec_name(layout[mix.min(layout.len() - 1)]),
                    met.snr_db,
                    met.seg_snr_db,
                    met.quiet_snr_db,
                    r.stats.lost,
                    r.stats.uncorrectable,
                    r.stats.corrected_bits,
                    r.stats.concealed_groups,
                    r.stats.bad_tag,
                    r.stats.rearmed,
                    r.wrong_accepted
                );
                if let Some((cm, ct, cd)) = m.one_code(layout) {
                    println!("             one codeword: BCH(m {cm}, t {ct}) + {cd} detection bits over {} data bits, {} bits a block", m.one_codeword_data_bits(layout), m.bits_per_block(layout));
                }
                let secs = a.l.len() as f64 / 48_000.0;
                let concealed = r.lost_blocks.iter().filter(|&&x| x).count();
                print!(
                    "             played {} blocks, {:.2} a minute with a wrong bit ({}), {:.2} concealed a second",
                    r.played,
                    r.wrong_played as f64 * 60.0 / secs,
                    r.wrong_played,
                    concealed as f64 / secs
                );
                if clicks {
                    let c = run_link(m, layout, mix, listen, &a, branches, 0.0, burst, 0.0, seed, wrong_key, stream, slips, pack, plc_style, 0);
                    let delay = r.lost_blocks.len() * SAMPLES_PER_BLOCK - r.out.l.len();
                    let nb = r.lost_blocks.len();
                    // concealed-or-near: within 30 blocks after a concealed one
                    let mut near = vec![false; nb];
                    let mut since = usize::MAX;
                    for b in 0..nb {
                        if r.lost_blocks[b] {
                            since = 0;
                        } else if since != usize::MAX {
                            since += 1;
                        }
                        near[b] = since <= click_hold;
                    }
                    let mut peak_b = vec![0f64; nb];
                    for i in 0..r.out.l.len() {
                        let b = (i + delay) / SAMPLES_PER_BLOCK;
                        for (x, y) in [(r.out.l[i], c.out.l[i]), (r.out.r[i], c.out.r[i])] {
                            let d = (x as f64 - y as f64).abs() / FULL_SCALE as f64;
                            if d > peak_b[b] {
                                peak_b[b] = d;
                            }
                        }
                    }
                    let thr = 10f64.powf(click_db / 20.0);
                    let (mut n_click, mut worst) = (0usize, 0f64);
                    for b in 0..nb {
                        if !near[b] {
                            worst = worst.max(peak_b[b]);
                            if peak_b[b] > thr {
                                if std::env::var_os("LAB_CLICK_DEBUG").is_some() {
                                    let last = (0..b).rev().find(|&k| r.lost_blocks[k]);
                                    eprintln!("click at block {b}: {:.1} dBFS, last lost block {last:?}", 20.0 * peak_b[b].log10());
                                }
                                n_click += 1;
                            }
                        }
                    }
                    let base = link_mode::by_name_any("standard").unwrap();
                    let same = if m.stereo_name == base.stereo_name && m.mono_name == base.mono_name {
                        let sc = run_link(base, layout, mix, listen, &a, branches, 0.0, burst, 0.0, seed, wrong_key, stream, slips, pack, plc_style, 0);
                        if sc.out.l == c.out.l && sc.out.r == c.out.r { "clean = standard's, bit for bit" } else { "clean DIFFERS from standard's" }
                    } else {
                        "other codec"
                    };
                    print!(
                        ", clicks {:.2}/min ({n_click}), peak {:.1} dBFS, {same}",
                        n_click as f64 * 60.0 / secs,
                        20.0 * worst.max(1e-9).log10()
                    );
                }
                println!();
                for (i, f) in r.framing.iter().enumerate() {
                    println!(
                        "             branch {i}: {} locks, {} re-locks on grid, {} unlocks, {} sync misses, {} blocks without period, {} slips",
                        f.locks, f.relocks, f.unlocks, f.misses, f.unassigned, f.slips
                    );
                }
                if stream {
                    println!(
                        "             offered {} blocks, transport refused {}, {} with a failed sync kept",
                        r.offers.0, r.offers.1, FAILED_SYNC_KEPT.swap(0, Ordering::Relaxed)
                    );
                }
                if let Some(o) = &out {
                    write_wav(o, &r.out);
                    println!("→ {}", o.display());
                }
            }
        }
        Cmd::PcmFec { inputs, bers, channels, schemes, list, conceal, timing, seed } => {
            pcm_fec::cmd(inputs, &bers, &channels, schemes, list, &conceal, timing, seed)
        }
        Cmd::Blind {
            input,
            out_dir,
            loss,
            taps,
            seed,
            include_reference,
            extras,
            only,
        } => {
            let taps = taps.map(taps_of);
            let a = read_wav(&input);
            let extras = load_extras(&a, &extras);
            let only: Option<Vec<String>> =
                only.map(|o| o.split(',').map(|x| x.trim().to_string()).collect());
            std::fs::create_dir_all(&out_dir)
                .unwrap_or_else(|e| die(&format!("{}: {e}", out_dir.display())));
            let mut entries: Vec<(String, Audio, String)> = Vec::new();
            if include_reference {
                entries.push((
                    "reference".into(),
                    Audio {
                        l: a.l.clone(),
                        r: a.r.clone(),
                    },
                    "untouched input".into(),
                ));
            }
            // --only may name any codec `make` knows, including `<lab preset>_fx`
            let names: Vec<String> = match &only {
                Some(o) => o.clone(),
                None => codec_names().into_iter().map(String::from).collect(),
            };
            for n in names.iter().map(String::as_str) {
                let (mut e, mut d) = match (make(n, taps), make(n, taps)) {
                    (Some(e), Some(d)) => (e, d),
                    _ => die(&format!("unknown codec {n}")),
                };
                let res = run_codec(e.as_mut(), d.as_mut(), &a, loss, seed);
                let m = metrics(&res.reference, &res.out);
                let note = format!(
                    "{:.0} kb/s, SNR {:.1} dB, segSNR {:.1} dB, quietSNR {:.1} dB",
                    kbps(res.bits_per_group),
                    m.snr_db,
                    m.seg_snr_db,
                    m.quiet_snr_db
                );
                entries.push((n.to_string(), res.out, note));
            }
            for x in extras {
                let m = metrics(&a, &x.audio);
                let note = format!(
                    "external, lag {:.2} ms, SNR {:.1} dB, segSNR {:.1} dB, quietSNR {:.1} dB",
                    x.lag as f32 / 48.0,
                    m.snr_db,
                    m.seg_snr_db,
                    m.quiet_snr_db
                );
                entries.push((x.name, x.audio, note));
            }
            // Fisher–Yates with the seed so the key is reproducible.
            let mut order: Vec<usize> = (0..entries.len()).collect();
            let mut rng = Lcg(seed.wrapping_add(12345));
            for i in (1..order.len()).rev() {
                let j = (rng.next_f64() * (i + 1) as f64) as usize;
                order.swap(i, j);
            }
            let stem = input
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "in".into());
            let mut key = String::new();
            key.push_str(&format!(
                "# blind key for {} (seed {seed}, loss {loss}, taps {})\n",
                input.display(),
                taps.map(|t| t.len().to_string())
                    .unwrap_or_else(|| "preset".into())
            ));
            key.push_str("# letter  codec      notes\n");
            for (slot, &idx) in order.iter().enumerate() {
                let letter = (b'A' + slot as u8) as char;
                let (name, audio, note) = &entries[idx];
                let path = out_dir.join(format!("{stem}_{letter}.wav"));
                write_wav(&path, audio);
                key.push_str(&format!("{letter:<8}  {name:<10} {note}\n"));
                println!("wrote {}", path.display());
            }
            let key_path = out_dir.join(format!("{stem}_key.txt"));
            std::fs::write(&key_path, key).unwrap();
            let sheet = out_dir.join(format!("{stem}_ratings.txt"));
            let mut s = String::from(
                "# rate 1 (broken) .. 5 (indistinguishable from reference); add notes\n",
            );
            for slot in 0..order.len() {
                s.push_str(&format!("{}:  \n", (b'A' + slot as u8) as char));
            }
            std::fs::write(&sheet, s).unwrap();
            println!(
                "key: {} (don't open until you've filled {})",
                key_path.display(),
                sheet.display()
            );
        }
    }
}
