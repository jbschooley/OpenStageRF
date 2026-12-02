// SPDX-License-Identifier: AGPL-3.0-or-later
//! The board's runs on the host (no clock): the checksums the Teensy prints must match these.
extern crate std;
use super::*;
use std::println;
use std::vec::Vec;

fn slots(n: usize) -> Vec<MaybeUninit<Slot>> {
    (0..n).map(|_| MaybeUninit::uninit()).collect()
}

#[test]
fn sizes() {
    println!(
        "Slot {} B, SubbandAdpcmFx {} B, FullbandAdpcmFx {} B, TxPump {} B, StreamPhy {} B, Carrier {} B",
        core::mem::size_of::<Slot>(),
        core::mem::size_of::<SubbandAdpcmFx>(),
        core::mem::size_of::<FullbandAdpcmFx>(),
        core::mem::size_of::<osrf_audio_runtime::TxPump>(),
        core::mem::size_of::<StreamPhy<'static, Port>>(),
        core::mem::size_of::<Carrier>(),
    );
}

/// The programme switches the stereo codec's domain: what the bench's worst case needs.
#[test]
fn the_programme_switches_stereo_domains() {
    let mut s = slots(2);
    let r = codec_run(&CodecRun { periods: 6_000, ..CODEC_RUNS[0] }, &mut s, &Program::SYNTH, &Clock::NONE, &mut |_| {});
    println!("switches in 2 s, two mixes: {}", r.switches);
    assert!(r.switches >= 8, "{} switches", r.switches);
}

/// Every run's checksum, as the board prints them (`cargo test -p osrf-app-m7-bench --release
/// -- --nocapture checksums`).
#[test]
fn checksums() {
    let mut s = slots(8);
    for run in CODEC_RUNS.iter().chain(CODEC_RUNS_8.iter()) {
        let r = codec_run(run, &mut s, &Program::SYNTH, &Clock::NONE, &mut |_| {});
        println!("codec {}: {} periods, {} switches, checksum {:#010x}", run.name, run.periods, r.switches, r.checksum);
    }
    for run in LINK_RUNS.iter() {
        let r = link_run(run, &mut s, &Program::SYNTH, &Clock::NONE, &mut |_| {});
        println!("link {}: {} periods, {} words, {} bytes/block, checksum {:#010x}", run.name, run.periods, r.words, r.block_bytes, r.checksum);
    }
}

/// The PCM excerpt's runs, when `OSRF_M7_BENCH_PCM` names the file the board image was built
/// with.
#[test]
fn pcm_checksums() {
    let Ok(path) = std::env::var("OSRF_M7_BENCH_PCM") else { return };
    let pcm = std::fs::read(path).unwrap();
    let prog = Program { pcm: &pcm };
    let mut s = slots(8);
    for run in pcm_runs(prog.pcm_frames()) {
        let r = codec_run(&run, &mut s, &prog, &Clock::NONE, &mut |_| {});
        println!("codec {} (pcm, {} frames): {} periods, {} switches, checksum {:#010x}", run.name, prog.pcm_frames(), run.periods, r.switches, r.checksum);
    }
}
