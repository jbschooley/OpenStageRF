// SPDX-License-Identifier: AGPL-3.0-or-later
//! The M7 capacity bench (`--features m7-bench`, with a rack config): instead of the rack,
//! this image measures what one rack mix and one carrier cost on this Cortex-M7, so the rack's
//! capacity on an i.MX RT1176 can be sized before its board is here (`osrf-app-m7-bench` has
//! the runs; its host tests print the checksums this prints).
//!
//! 1. Every codec run of `CODEC_RUNS` with the codec states in DTCM, the eight-mix runs again
//!    with the states in OCRAM behind the data cache (where the rack keeps them today).
//! 2. Every link run of `LINK_RUNS` (TxPump's streamed step into the stream PHY, ChaCha20 +
//!    Poly1305 + BCH), DTCM states; the four-carrier run again in OCRAM.
//! 3. Interrupt load: one fixed workload (the standard codec, two mixes, 2 s of audio) with no
//!    interrupt, with the rack's FlexIO transmit interrupt (one per 32-bit word; FlexIO1 clocked
//!    from its own timer at ~1 Mb/s, its pins not muxed), with the rack's SAI1 receive
//!    interrupt (as I2S master with `OSRF_RACK_I2S_MASTER=1`: one per two words), and both.
//!
//! `OSRF_M7_BENCH_RODATA=dtcm` builds .rodata (every codec table) into DTCM; by default it is
//! in OCRAM, as in the rack, with the data cache on.  Code is in ITCM either way.
//! `OSRF_M7_BENCH_PCM=<file>` (s16le stereo 48 kHz, up to ~1.6 MB: it sits in flash) adds the
//! standard and direct codecs over that excerpt.  The whole set repeats (~135 s a pass), so a
//! reader that attaches late sees a full pass.
//!
//! ```text
//! OSRF_RACK_I2S_MASTER=1 OSRF_PROFILE=$PWD/configs/teensy41_rack_si4463_i2s.toml \
//!   cargo build --release --target thumbv7em-none-eabihf -p osrf-profile-teensy41-audio-app --features m7-bench
//! cargo test --release --target aarch64-apple-darwin -p osrf-app-m7-bench -- --nocapture   # the checksums
//! ```

use crate::{bsp, hal, interrupt, ral};
use core::mem::MaybeUninit;
use core::sync::atomic::Ordering;
use embassy_time::Timer;
use osrf_app_m7_bench as mb;

/// Codec states in DTCM (.bss) and in OCRAM (.uninit, as the rack's `RACK_CODECS`).
static mut DTCM_SLOTS: [MaybeUninit<mb::Slot>; 8] = [const { MaybeUninit::uninit() }; 8];
#[link_section = ".uninit.osrf_m7_slots"]
static mut OCRAM_SLOTS: [MaybeUninit<mb::Slot>; 8] = [const { MaybeUninit::uninit() }; 8];

/// The optional PCM excerpt (`OSRF_M7_BENCH_PCM`), left in flash (`.xip`).
const PCM_LEN: usize = include_bytes!(concat!(env!("OUT_DIR"), "/m7_bench_input.pcm")).len();
#[link_section = ".xip.osrf_m7_pcm"]
static PCM: [u8; PCM_LEN] = *include_bytes!(concat!(env!("OUT_DIR"), "/m7_bench_input.pcm"));

fn cyc() -> u32 {
    cortex_m::peripheral::DWT::cycle_count()
}

/// The USB logger and the 134-baud reboot, as the `usb_poll` task does them; called between
/// timed stretches (the task itself runs only when this awaits).
fn service_usb() {
    for _ in 0..64 {
        crate::poll_log();
    }
    if imxrt_log::HOST_DATA_RATE.load(Ordering::Relaxed) == 134 {
        defmt::info!("host asked for the bootloader (134 baud): rebooting into it");
        for _ in 0..2000 {
            crate::poll_log();
        }
        // SAFETY: the Teensy's bootloader chip catches this breakpoint and takes over
        unsafe { core::arch::asm!("bkpt #251") };
    }
}

async fn flush() {
    Timer::after_millis(150).await;
}

fn region(addr: usize) -> &'static str {
    match addr {
        0x0000_0000..=0x0007_FFFF => "ITCM",
        0x2000_0000..=0x2007_FFFF => "DTCM",
        0x2020_0000..=0x202F_FFFF => "OCRAM",
        0x6000_0000..=0x6FFF_FFFF => "flash",
        _ => "?",
    }
}

fn us_x10(cycles: u32) -> u32 {
    (cycles as u64 * 10_000_000 / board_hz() as u64) as u32
}

fn board_hz() -> u32 {
    bsp::board::ARM_FREQUENCY
}

fn report_codec(name: &str, place: &str, mixes: usize, r: &mb::CodecReport) {
    let w = r.worst_group;
    defmt::info!(
        "m7 codec {} [{}] x{}: group mean {} p99.9 {} max {} cyc; switch groups {} mean {} max {}; head mean {} max {}",
        name, place, mixes as u32, r.group.mean(), r.group.quantile(999, 1000), r.group.max,
        r.switch_group.n as u32, r.switch_group.mean(), r.switch_group.max, r.head.mean(), r.head.max
    );
    defmt::info!(
        "m7 codec {} [{}]: mix-block mean {} p99.9 {} max {} cyc ({}.{} us mean, {}.{} us max); period (all {} mixes) mean {} max {} at {}",
        name, place, r.mix_block.mean(), r.mix_block.quantile(999, 1000), r.mix_block.max,
        us_x10(r.mix_block.mean()) / 10, us_x10(r.mix_block.mean()) % 10, us_x10(r.mix_block.max) / 10, us_x10(r.mix_block.max) % 10,
        mixes as u32, r.period.mean(), r.period.max, r.period.max_at
    );
    defmt::info!(
        "m7 codec {} [{}]: worst group at period {} group {} mix {} section {} switched {}; section max {}; mix-blocks without a switch mean {} max {}; {} switches, checksum {=u32:#010x}",
        name, place, w.period, w.group, w.mix, w.section, w.switched, r.section_max, r.plain_block.mean(), r.plain_block.max, r.switches, r.checksum
    );
}

fn report_link(name: &str, place: &str, r: &mb::LinkReport) {
    let blocks = r.probe[4].max(1);
    defmt::info!(
        "m7 link {} [{}]: per carrier-block link mean {} p99.9 {} max {} cyc (at period {}); probe per block: put_group {} tag {} BCH {} keystream {} ({} blocks)",
        name, place, r.link.mean(), r.link.quantile(999, 1000), r.link.max, r.link.max_at,
        r.probe[0] / blocks, r.probe[1] / blocks, r.probe[2] / blocks, r.probe[3] / blocks, r.probe[4]
    );
    defmt::info!(
        "m7 link {} [{}]: per period step mean {} max {} (at {}), encoders mean {} max {}, feed mean {} max {}; {} words, {} B/block, checksum {=u32:#010x}",
        name, place, r.step.mean(), r.step.max, r.step.max_at, r.encode.mean(), r.encode.max, r.feed.mean(), r.feed.max,
        r.words, r.block_bytes as u32, r.checksum
    );
}

/// FlexIO1's transmit shifter clocked by its own timer (dual 8-bit baud mode, ~1 Mb/s, a word
/// every 32 bit times), pins not muxed: the rack's `FLEXIO1` handler runs at the air's word rate.
fn flexio_start(ccm: &mut ral::ccm::CCM, ccm_analog: &mut ral::ccm_analog::CCM_ANALOG) {
    use crate::regs;
    {
        use hal::ccm::{clock_gate, flexio1_clk};
        hal::ccm::analog::pll3::restart(ccm_analog);
        clock_gate::flexio::<1>().set(ccm, clock_gate::OFF);
        flexio1_clk::set_selection(ccm, flexio1_clk::Selection::Pll3SwClk);
        flexio1_clk::set_predivider(ccm, crate::FLEXIO_PRED);
        flexio1_clk::set_divider(ccm, crate::FLEXIO_PODF);
        clock_gate::flexio::<1>().set(ccm, clock_gate::ON);
    }
    // PLL3 480 MHz / 2 / 4 = 60 MHz; baud divider 30 clocks a half bit -> 1 Mb/s
    const HALF_BIT_CLOCKS: u32 = 30;
    let f = crate::flexio1();
    ral::write_reg!(ral::flexio, f, CTRL, SWRST: 1);
    ral::write_reg!(ral::flexio, f, CTRL, 0);
    ral::write_reg!(ral::flexio, f, CTRL, FLEXEN: 1);
    ral::write_reg!(ral::flexio, f, SHIFTCFG[crate::TX_SHIFTER], 0);
    // transmit, output disabled (PINCFG 0)
    ral::write_reg!(ral::flexio, f, SHIFTCTL[crate::TX_SHIFTER], regs::shiftctl(crate::TX_TIMER as u32, 1, 0, 0, 0, 2));
    ral::write_reg!(ral::flexio, f, SHIFTBUFBIS[crate::TX_SHIFTER], 0);
    ral::write_reg!(ral::flexio, f, TIMCMP[crate::TX_TIMER], (regs::EDGES_PER_WORD_M1 << 8) | (HALF_BIT_CLOCKS - 1));
    ral::write_reg!(ral::flexio, f, TIMCFG[crate::TX_TIMER], regs::timcfg(0, 0, 0, regs::TIMDIS_NEVER, regs::TIMENA_ALWAYS, 0, 0));
    // dual 8-bit baud counter (TIMOD 1), output disabled
    ral::write_reg!(ral::flexio, f, TIMCTL[crate::TX_TIMER], regs::timctl(0, 0, 0, 0, 0, 0, 1));
    ral::write_reg!(ral::flexio, f, SHIFTERR, 0xF);
    crate::PRIMED.store(true, Ordering::Relaxed);
    ral::write_reg!(ral::flexio, f, SHIFTSIEN, 1 << crate::TX_SHIFTER);
    // SAFETY: the rack's FLEXIO1 handler is the interrupt's consumer
    unsafe { cortex_m::peripheral::NVIC::unmask(interrupt::FLEXIO1) };
}

fn flexio_stop() {
    cortex_m::peripheral::NVIC::mask(interrupt::FLEXIO1);
    let f = crate::flexio1();
    ral::write_reg!(ral::flexio, f, SHIFTSIEN, 0);
    ral::write_reg!(ral::flexio, f, CTRL, 0);
}

fn flexio_words() -> u32 {
    crate::FlexIoTx::stats().0
}

fn sai_stop() {
    cortex_m::peripheral::NVIC::mask(interrupt::SAI1);
    // SAFETY: SAI1, which only the bench uses in this image
    let s = unsafe { ral::sai::SAI1::instance() };
    ral::write_reg!(ral::sai, s, RCSR, 0);
}

/// The interrupt-load workload: the standard codec, two mixes, 2 s of the programme, DTCM.
/// Returns its cycles.
fn workload(clock: &mb::Clock) -> u32 {
    let run = mb::CodecRun { periods: 6_000, ..mb::CODEC_RUNS[0] };
    // SAFETY: single thread; the slots are only used by one run at a time
    let slots = unsafe { &mut *core::ptr::addr_of_mut!(DTCM_SLOTS) };
    let t = cyc();
    let _ = mb::codec_run(&run, slots, &mb::Program::SYNTH, clock, &mut |_| {});
    cyc().wrapping_sub(t)
}

/// Runs the bench forever.  `pins`, `ccm`, `ccm_analog` for the interrupt sources.
pub async fn run(pins: &mut bsp::pins::t41::Pins, ccm: &mut ral::ccm::CCM, ccm_analog: &mut ral::ccm_analog::CCM_ANALOG) -> ! {
    // DWT cycle counter (the M7 wants the DWT unlocked through LAR first), as run_rack_with
    // SAFETY: debug registers, this image's only user
    unsafe {
        let demcr = 0xE000_EDFC as *mut u32;
        core::ptr::write_volatile(demcr, core::ptr::read_volatile(demcr) | (1 << 24));
        core::ptr::write_volatile(0xE000_1FB0 as *mut u32, 0xC5AC_CE55);
        let ctrl = 0xE000_1000 as *mut u32;
        core::ptr::write_volatile(ctrl, core::ptr::read_volatile(ctrl) | 1);
    }
    let clock = mb::Clock::calibrated(cyc);
    // SAFETY: single thread; each run takes the slots for its own duration
    let dtcm = unsafe { &mut *core::ptr::addr_of_mut!(DTCM_SLOTS) };
    let ocram = unsafe { &mut *core::ptr::addr_of_mut!(OCRAM_SLOTS) };
    let scb = 0xE000_ED14 as *const u32; // CCR: IC bit 17, DC bit 16
    // SAFETY: a read of the SCB's configuration register
    let ccr = unsafe { core::ptr::read_volatile(scb) };
    let mut sai = crate::sai_in::SaiIn::new(&mut pins.p23, &mut pins.p21, &mut pins.p20, &mut pins.p8);
    sai.clocks(ccm, ccm_analog);
    let code = workload as fn(&mb::Clock) -> u32 as usize;
    let mut pass = 0u32;
    loop {
        pass += 1;
        defmt::info!(
            "m7 bench pass {}: ARM {} Hz, I-cache {} D-cache {}, DWT read overhead {} cyc; code {} ({=usize:#010x}), rodata {} ({=usize:#010x}), states DTCM {=usize:#010x} / OCRAM {=usize:#010x}; PCM excerpt {} frames; SAI master {}",
            pass, board_hz(), ccr >> 17 & 1, ccr >> 16 & 1, clock.overhead,
            region(code), code, region(mb::program::rodata_probe()), mb::program::rodata_probe(),
            dtcm.as_ptr() as usize, ocram.as_ptr() as usize, (PCM_LEN / 4) as u32, crate::sai_in::MASTER
        );
        flush().await;

        // 1. the codecs
        for run in mb::CODEC_RUNS.iter() {
            let r = mb::codec_run(run, dtcm, &mb::Program::SYNTH, &clock, &mut |_| service_usb());
            report_codec(run.name, "dtcm", run.mixes, &r);
            flush().await;
        }
        for run in mb::CODEC_RUNS_8.iter() {
            let r = mb::codec_run(run, dtcm, &mb::Program::SYNTH, &clock, &mut |_| service_usb());
            report_codec(run.name, "dtcm", run.mixes, &r);
            flush().await;
            let r = mb::codec_run(run, ocram, &mb::Program::SYNTH, &clock, &mut |_| service_usb());
            report_codec(run.name, "ocram", run.mixes, &r);
            flush().await;
        }
        if PCM_LEN >= 4 {
            let prog = mb::Program { pcm: &PCM };
            for run in mb::pcm_runs(prog.pcm_frames()) {
                let r = mb::codec_run(&run, dtcm, &prog, &clock, &mut |_| service_usb());
                report_codec(run.name, "dtcm, pcm", run.mixes, &r);
                flush().await;
            }
        }

        // 2. the carriers' link work on the real transmit path
        for run in mb::LINK_RUNS.iter() {
            let r = mb::link_run(run, dtcm, &mb::Program::SYNTH, &clock, &mut |_| service_usb());
            report_link(run.name, "dtcm", &r);
            flush().await;
        }
        {
            let run = &mb::LINK_RUNS[3];
            let r = mb::link_run(run, ocram, &mb::Program::SYNTH, &clock, &mut |_| service_usb());
            report_link(run.name, "ocram", &r);
            flush().await;
        }

        // 3. interrupt load
        let base = workload(&clock);
        flush().await;
        let w0 = flexio_words();
        flexio_start(ccm, ccm_analog);
        let t = cyc();
        let with_fx = workload(&clock);
        let fx_irqs = flexio_words().wrapping_sub(w0);
        let fx_wall = cyc().wrapping_sub(t);
        flexio_stop();
        flush().await;
        let i0 = crate::sai_in::IRQS.load(Ordering::Relaxed);
        sai.start();
        let t = cyc();
        let with_sai = workload(&clock);
        let sai_irqs = crate::sai_in::IRQS.load(Ordering::Relaxed).wrapping_sub(i0);
        let sai_wall = cyc().wrapping_sub(t);
        sai_stop();
        flush().await;
        let (w0, i0) = (flexio_words(), crate::sai_in::IRQS.load(Ordering::Relaxed));
        flexio_start(ccm, ccm_analog);
        sai.start();
        let with_both = workload(&clock);
        let (both_fx, both_sai) = (flexio_words().wrapping_sub(w0), crate::sai_in::IRQS.load(Ordering::Relaxed).wrapping_sub(i0));
        sai_stop();
        flexio_stop();
        let per = |with: u32, irqs: u32| if irqs == 0 { 0 } else { with.saturating_sub(base) / irqs };
        defmt::info!(
            "m7 irq: workload {} cyc alone; FlexIO TX {} cyc ({} irqs, {} per s, {} cyc each); SAI RX {} cyc ({} irqs, {} per s, {} cyc each); both {} cyc ({} + {} irqs)",
            base,
            with_fx, fx_irqs, (fx_irqs as u64 * board_hz() as u64 / fx_wall.max(1) as u64) as u32, per(with_fx, fx_irqs),
            with_sai, sai_irqs, (sai_irqs as u64 * board_hz() as u64 / sai_wall.max(1) as u64) as u32, per(with_sai, sai_irqs),
            with_both, both_fx, both_sai
        );
        flush().await;
        {
            // the USB logger's poll when there is nothing to send
            let t = cyc();
            for _ in 0..1000 {
                crate::poll_log();
            }
            let d = cyc().wrapping_sub(t);
            defmt::info!("m7 usb: idle logger poll {} cyc", d / 1000);
        }
        defmt::info!("m7 bench pass {} done", pass);
        flush().await;
        Timer::after_secs(3).await;
    }
}
