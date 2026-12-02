// SPDX-License-Identifier: AGPL-3.0-or-later
//! The HiFiBerry Studio ADC (XLR / 1/4" combo inputs) as the rack's stereo input
//! (`[audio] input = "pcm1863"`): a TI PCM1863 at I2C 0x4A with no clock of its own, so the rack is
//! the I2S master (`sai_in::MASTER`) and the ADC's PLL locks to BCLK (64 x fs, 3.072 MHz).  The
//! audio comes in through `sai_in` exactly as from any other slave; this module is the control
//! side: LPI2C1 (or LPI2C4 with `adc-i2c4`), the chip's set-up, its status.
//!
//! Wiring (Pi header pin -> Teensy 4.1): 12 BCLK -> 21, 35 LRCLK -> 20, 38 ADC data -> 8,
//! 3 SDA -> 18, 5 SCL -> 19, 2/4 5 V -> VIN, 1 3.3 V -> 3.3V, a GND -> GND.  Teensy 23 (MCLK)
//! stays unconnected.  The Pi pulls SDA/SCL up (1.8 k on the Pi itself); the board is not known to
//! have its own pull-ups, so the pads get the i.MX's 22 k pull-ups here, enough at 100 kHz on short
//! wires; external 2.2-4.7 k to 3.3 V are the sure thing.
//! With `adc-i2c4`, move only control: Pi3 SDA -> Teensy25, Pi5 SCL -> Teensy24.
//! Audio, power and the independent panel bus stay unchanged; pins18/19 are unused.
//!
//! The I2C runs on the executor that runs the rack's pump, and a register access is ~0.3 ms at
//! 100 kHz while as I2S master the port runs only 4 words (0.13 ms) ahead of the air.  So the
//! bus yields to the executor at every wait (`i2c_guard::YieldingLpi2c`): the pump runs while
//! the bytes move.  Until 2026-10-18 it was blocking, and a board found late by the retry was
//! configured with the pump held ~6.5 ms (overnight soak: rack step max 6561 us, 208 port
//! underruns, the pack lost 23 blocks and resynced, ~3 s muted).  The SAI and its clocks run
//! from before this bring-up to the end either way; nothing here touches them, so the board
//! appearing late changes only what pin 8 carries (zeros before, the chip's output after, which
//! the chip itself fades in: its state goes fade in -> run).
//!
//! Build knobs (`OSRF_RACK_ADC_*`): `INPUT` = `balanced` (default: the combo jack's XLR or TRS;
//! a TS plug grounds the cold side, which the differential input takes too) | `unbalanced`
//! (VINL1 / VINR1 single-ended) | `unbalanced2`; `GAIN_DB` = PGA gain in dB, -12..40, default 0;
//! `LED=0` turns the board's LED off; `FIR=1` the classic FIR decimation filter (30 samples of
//! group delay) instead of the low-latency IIR (10); `STATUS_SECS=<n>` reads and logs the status
//! once a second for the first n seconds of streaming (default 0).

use crate::i2c_guard::YieldingLpi2c;
#[cfg(feature = "pico-panel")]
static PANEL_CONTROL: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
#[cfg(feature = "pico-panel")]
pub fn panel_control() -> u8 {
    PANEL_CONTROL.load(core::sync::atomic::Ordering::Relaxed)
}
use crate::{bsp, ral};
use bsp::board;
use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use osrf_driver_audio_pcm186x as pcm186x;
use pcm186x::{Config, Gain, Input, Pcm186x, Status};

type Adc = Pcm186x<YieldingLpi2c>;

#[cfg(not(feature = "adc-i2c4"))]
type Controller = ral::lpi2c::LPI2C1;
#[cfg(feature = "adc-i2c4")]
type Controller = ral::lpi2c::LPI2C4;
#[cfg(not(feature = "adc-i2c4"))]
type Scl = bsp::pins::t41::P19;
#[cfg(feature = "adc-i2c4")]
type Scl = bsp::pins::t41::P24;
#[cfg(not(feature = "adc-i2c4"))]
type Sda = bsp::pins::t41::P18;
#[cfg(feature = "adc-i2c4")]
type Sda = bsp::pins::t41::P25;
const BUS_NAME: &str = if cfg!(feature = "adc-i2c4") { "LPI2C4 (24 SCL, 25 SDA)" } else { "LPI2C1 (19 SCL, 18 SDA)" };
const SCL_BIT: u32 = if cfg!(feature = "adc-i2c4") { 12 } else { 16 };
const SDA_BIT: u32 = if cfg!(feature = "adc-i2c4") { 13 } else { 17 };

const fn eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// A signed build-time number.
const fn parse_i32(s: &str) -> i32 {
    let b = s.as_bytes();
    let neg = !b.is_empty() && b[0] == b'-';
    let n = crate::parse_u32(if neg { b.split_at(1).1 } else { b }) as i32;
    if neg {
        -n
    } else {
        n
    }
}

const fn flag(v: Option<&str>) -> Option<bool> {
    match v {
        Some(v) => Some(eq(v, "1")),
        None => None,
    }
}

const INPUT: Input = match option_env!("OSRF_RACK_ADC_INPUT") {
    None => Input::Balanced,
    Some(v) if eq(v, "balanced") => Input::Balanced,
    Some(v) if eq(v, "unbalanced") => Input::Unbalanced1,
    Some(v) if eq(v, "unbalanced2") => Input::Unbalanced2,
    Some(_) => panic!("OSRF_RACK_ADC_INPUT is balanced, unbalanced or unbalanced2"),
};
const GAIN_DB: i32 = match option_env!("OSRF_RACK_ADC_GAIN_DB") {
    Some(v) => parse_i32(v),
    None => 0,
};
const _: () = assert!(GAIN_DB >= -12 && GAIN_DB <= 40, "OSRF_RACK_ADC_GAIN_DB is -12..40");
const STATUS_SECS: u32 = match option_env!("OSRF_RACK_ADC_STATUS_SECS") {
    Some(v) => crate::parse_u32(v.as_bytes()),
    None => 0,
};

const CONFIG: Config = Config {
    input: INPUT,
    gain: Gain::from_db(GAIN_DB),
    led: match flag(option_env!("OSRF_RACK_ADC_LED")) {
        Some(on) => on,
        None => true,
    },
    low_latency_filter: match flag(option_env!("OSRF_RACK_ADC_FIR")) {
        Some(fir) => !fir,
        None => true,
    },
    ..Config::STUDIO_ADC
};

fn log_status(what: &str, s: &Status) {
    defmt::info!(
        "studio adc {}: state {} ({=u8:#x}), fs {} ({=u8}), BCK/LRCK {} (div status {=u8:#04x}), PLL {} ({=u8:#04x}), clock errors {=u8:#04x} (SCK halt 0x10 expected: no MCLK), supplies {=u8:#x} ({})",
        what,
        s.state_name(),
        s.state,
        s.fs_band(),
        s.fs_info,
        s.bck_ratio(),
        s.ratios,
        if s.pll_locked() { "locked" } else { "unlocked" },
        s.pll_ctrl,
        s.clk_err,
        s.supply,
        if s.supplies_good() { "good" } else { "BAD" }
    );
}

/// Selected I2C bus with pull-ups, the chip set up, and its status until it runs (up to 3 s, logged once
/// a second and on every change).  Then a task: it keeps looking for a board that did not
/// answer, and logs the status while streaming if asked.  The rack streams either way: with no
/// ADC its input is whatever pin 8 reads.
pub async fn bring_up(spawner: Spawner, instance: Controller, scl: Scl, sda: Sda) {
    #[cfg(any(feature="adc-release-probe", feature="adc-bus-probe"))]
    {
        // Owned pins/controller; explicitly release the Teensy side without touching wires
        // or sending an ADC reset/configuration write. Keep normal audio clocks/data running.
        let mut controller=board::lpi2c(instance,scl,sda,board::Lpi2cClockSpeed::KHz100);
        controller.set_controller_enable(false);
        unsafe {
            use crate::hal::ccm::clock_gate;
            let mut ccm=ral::ccm::CCM::instance();clock_gate::gpio::<1>().set(&mut ccm,clock_gate::ON);
            let gpio=ral::gpio::GPIO1::instance();
            let gpr=ral::iomuxc_gpr::IOMUXC_GPR::instance();
            let iomux=ral::iomuxc::IOMUXC::instance();
            let mask=(1<<16)|(1<<17);
            ral::modify_reg!(ral::iomuxc_gpr,gpr,GPR26,|r|r&!mask);
            ral::modify_reg!(ral::gpio,gpio,GDIR,|r|r&!mask);
            ral::modify_reg!(ral::iomuxc,iomux,SW_PAD_CTL_PAD_GPIO_AD_B1_00,PKE:1,PUE:1,PUS:3,ODE:1);
            ral::modify_reg!(ral::iomuxc,iomux,SW_PAD_CTL_PAD_GPIO_AD_B1_01,PKE:1,PUE:1,PUS:3,ODE:1);
            ral::write_reg!(ral::iomuxc,iomux,SW_MUX_CTL_PAD_GPIO_AD_B1_00,0x15);
            ral::write_reg!(ral::iomuxc,iomux,SW_MUX_CTL_PAD_GPIO_AD_B1_01,0x15);
        }
        #[cfg(feature="adc-bus-probe")]
        spawner.spawn(bus_probe().unwrap());
        #[cfg(all(feature="adc-release-probe", not(feature="adc-bus-probe")))]
        spawner.spawn(released_probe().unwrap());
        crate::boot_step();
        return;
    }
    defmt::info!(
        "studio adc: PCM1863 at {=u8:#04x} on {=str}, {} kHz; {} input, PGA {} dB, LED {}, {} filter",
        pcm186x::I2C_ADDR,
        BUS_NAME,
        if cfg!(feature="adc-slow-control") {25} else {100},
        defmt::Debug2Format(&CONFIG.input),
        GAIN_DB,
        CONFIG.led,
        if CONFIG.low_latency_filter { "low-latency IIR" } else { "FIR" }
    );
    Timer::after_millis(10).await;
    // the bus freed first (a reset in the middle of a transfer can leave the ADC holding SDA),
    // then the controller with a deadline on every transaction (`i2c_guard`)
    #[allow(unused_mut)]
    let mut i2c = crate::i2c_guard::timed(instance, scl, sda, board::Lpi2cClockSpeed::KHz100);
    #[cfg(feature="adc-slow-control")]
    i2c.panel_internal_pullups_25khz();
    {
        // 22 k pull-ups on both pads (PKE 1, PUE pull, PUS 22 k up; the LPI2C set-up leaves them
        // open drain with the keeper), and the levels the pads see (SION puts them on GPIO1:
        // Default AD_B1_00/01 = GPIO1[16/17]; alternate AD_B0_12/13 = GPIO1[12/13].)
        // SAFETY: IOMUXC pad-control fields of the two I2C pads and a GPIO1 status read
        let iomuxc = unsafe { ral::iomuxc::IOMUXC::instance() };
        #[cfg(not(feature = "adc-i2c4"))]
        {
            ral::modify_reg!(ral::iomuxc, iomuxc, SW_PAD_CTL_PAD_GPIO_AD_B1_00, PKE: 1, PUE: 1, PUS: 3);
            ral::modify_reg!(ral::iomuxc, iomuxc, SW_PAD_CTL_PAD_GPIO_AD_B1_01, PKE: 1, PUE: 1, PUS: 3);
            ral::modify_reg!(ral::iomuxc, iomuxc, SW_MUX_CTL_PAD_GPIO_AD_B1_00, SION: 1);
            ral::modify_reg!(ral::iomuxc, iomuxc, SW_MUX_CTL_PAD_GPIO_AD_B1_01, SION: 1);
        }
        #[cfg(feature = "adc-i2c4")]
        {
            ral::modify_reg!(ral::iomuxc, iomuxc, SW_PAD_CTL_PAD_GPIO_AD_B0_12, PKE: 1, PUE: 1, PUS: 3);
            ral::modify_reg!(ral::iomuxc, iomuxc, SW_PAD_CTL_PAD_GPIO_AD_B0_13, PKE: 1, PUE: 1, PUS: 3);
            ral::modify_reg!(ral::iomuxc, iomuxc, SW_MUX_CTL_PAD_GPIO_AD_B0_12, SION: 1);
            ral::modify_reg!(ral::iomuxc, iomuxc, SW_MUX_CTL_PAD_GPIO_AD_B0_13, SION: 1);
        }
        cortex_m::asm::delay(board::ARM_FREQUENCY / 100_000); // 10 us for the lines to rise
        let gpio1 = unsafe { ral::gpio::GPIO1::instance() };
        let psr = ral::read_reg!(ral::gpio, gpio1, PSR);
        defmt::info!(
            "studio adc: i2c pads SCL {} SDA {} (1 = high; 0 = held low or no pull-up)",
            (psr >> SCL_BIT) & 1,
            (psr >> SDA_BIT) & 1
        );
    }
    // the controller's bus-busy window after its enable waited out (`i2c_guard` module doc): the
    // first try fell into it on every boot until 2026-10-18 (a failed try, a recovery WARN,
    // and ~55 ms to the next try), so of three tries only two reached the chip
    match i2c.wait_idle(Duration::from_millis(1)) {
        Ok(t) => defmt::info!("studio adc: i2c bus idle {} us after the controller's enable", t.as_micros()),
        Err(s) => defmt::warn!("studio adc: i2c bus still busy 1 ms after the enable ({}); trying anyway", defmt::Debug2Format(&s)),
    }
    let mut adc: Adc = Pcm186x::new(YieldingLpi2c::new(i2c));
    let start = Instant::now();
    let mut tries = 0u32;
    let found = loop {
        tries += 1;
        match adc.init(&CONFIG, &mut embassy_time::Delay).await {
            Ok(()) => {
                defmt::info!(
                    "studio adc: PCM1863 answered at {=u8:#04x} on try {} ({} ms); reset and configured",
                    pcm186x::I2C_ADDR,
                    tries,
                    start.elapsed().as_millis()
                );
                break true;
            }
            Err(e) if tries >= BOOT_TRIES => {
                defmt::error!(
                    "studio adc: control unavailable at {=u8:#04x} after {} tries over {} ms (last: {}); continuing I2S capture without verified ADC settings, retrying every {} s",
                    pcm186x::I2C_ADDR,
                    tries,
                    start.elapsed().as_millis(),
                    defmt::Debug2Format(&e),
                    ABSENT_RETRY_SECS
                );
                break false;
            }
            Err(_) => {
                // a STOP and up to 9 clocks for a chip whose I2C state is out of step, then
                // the next try (the radio is still off: waiting here is safe)
                recover_quietly(&mut adc).await;
                crate::boot_step();
                Timer::after_millis(BOOT_RETRY_MS).await;
            }
        }
    };
    crate::boot_step();
    #[cfg(feature = "pico-panel")]
    PANEL_CONTROL.store(if found { 1 } else { 2 }, core::sync::atomic::Ordering::Relaxed);
    if found {
        wait_running(&mut adc).await;
    }
    spawner.spawn(adc_task(adc, found).unwrap());
}

#[cfg(feature="adc-release-probe")]
#[embassy_executor::task]
async fn released_probe() {
    loop {
        Timer::after_secs(1).await;
        // Read-only snapshots after both pads have been inputs for a full second.
        unsafe {
            let g=ral::gpio::GPIO1::instance();let p=ral::read_reg!(ral::gpio,g,PSR);
            let d=ral::read_reg!(ral::gpio,g,GDIR);
            let i=ral::iomuxc::IOMUXC::instance();let m=ral::lpi2c::LPI2C1::instance();
            defmt::info!("ADC RELEASE PROBE: SCL={} SDA={} GDIR16/17={} muxSCL={=u32:#x} muxSDA={=u32:#x} MCR={=u32:#x}; no ADC transactions",
                (p>>16)&1,(p>>17)&1,(d>>16)&3,
                ral::read_reg!(ral::iomuxc,i,SW_MUX_CTL_PAD_GPIO_AD_B1_00),
                ral::read_reg!(ral::iomuxc,i,SW_MUX_CTL_PAD_GPIO_AD_B1_01),ral::read_reg!(ral::lpi2c,m,MCR));
        }
    }
}

/// Diagnostic only: observe SCL at both levels of nine open-drain recovery clocks, then
/// attempt a STOP. This sends no device address or register configuration. Readback is at
/// the Teensy pad, not a substitute for a scope measurement at the ADC. No pin is driven high.
#[cfg(feature="adc-bus-probe")]
#[embassy_executor::task]
async fn bus_probe() {
    let gpio = unsafe { ral::gpio::GPIO1::instance() };
    let scl = 1 << 16;
    let sda = 1 << 17;
    let levels = || (ral::read_reg!(ral::gpio, gpio, PSR) >> 16) & 3;
    let drive_low = |mask: u32| {
        ral::write_reg!(ral::gpio, gpio, DR_CLEAR, mask);
        ral::modify_reg!(ral::gpio, gpio, GDIR, |r| r | mask);
    };
    let release = |mask: u32| ral::modify_reg!(ral::gpio, gpio, GDIR, |r| r & !mask);
    Timer::after_secs(2).await;
    let before = levels();
    defmt::info!("ADC BUS PROBE: before levels(SDA:SCL)={=u32:#x}; controller disabled, both pins inputs; one nine-clock clear only", before);
    if before != 1 {
        // Only clock the precise fault being investigated: SCL high, SDA low.
        defmt::info!("ADC BUS PROBE: skipped clear; fault absent or SCL held low; pins remain inputs");
        return;
    }
    let mut low_seen = 0u16;
    let mut high_seen = 0u16;
    let mut sda_high = 0u16;
    for pulse in 0..9 {
        // 100 us minimum at each level, on the timer rather than a CPU-cycle estimate.
        drive_low(scl);
        Timer::after_micros(100).await;
        let low = levels();
        if low & 1 == 0 { low_seen |= 1 << pulse; }
        release(scl);
        let start = Instant::now();
        // Bounded allowance for rise/clock stretching. Abort rather than clock into a
        // line that cannot be released; keep SDA an input throughout the nine clocks.
        while levels() & 1 == 0 && start.elapsed() < Duration::from_millis(2) {
            Timer::after_micros(10).await;
        }
        let rise_us = start.elapsed().as_micros();
        Timer::after_micros(100).await;
        let high = levels();
        if high & 1 != 0 { high_seen |= 1 << pulse; }
        if high & 2 != 0 { sda_high |= 1 << pulse; }
        defmt::info!("ADC BUS PROBE: pulse {} low={} high={} rise_wait_us={}", pulse+1, low, high, rise_us);
        if high & 1 == 0 { break; }
    }
    // STOP sequence, same low-only drive discipline as the normal recovery.
    drive_low(scl);
    Timer::after_micros(100).await;
    drive_low(sda);
    Timer::after_micros(100).await;
    release(scl);
    Timer::after_micros(100).await;
    release(sda);
    Timer::after_millis(2).await;
    defmt::info!("ADC BUS PROBE: done low_seen={=u16:#x} high_seen={=u16:#x} sda_high={=u16:#x} final={} GDIR16/17={}; no addressed ADC transactions", low_seen, high_seen, sda_high, levels(), (ral::read_reg!(ral::gpio,gpio,GDIR)>>16)&3);
    // Remain passive after this one attempt. The capture can distinguish temporary from
    // persistent release, without continuously perturbing the target's state machine.
    loop {
        Timer::after_secs(2).await;
        defmt::info!("ADC BUS PROBE: passive levels={} GDIR16/17={}", levels(), (ral::read_reg!(ral::gpio,gpio,GDIR)>>16)&3);
    }
}

/// Tries at boot before the rack streams without the board, [`BOOT_RETRY_MS`] apart: ~0.5 s in
/// all.  Only a missing or late board pays it (the stream starts that much later); one that
/// answers is found on the first try.  It was 3 tries 50 ms apart, the first of them lost in
/// the controller's bus-busy window, until 2026-10-18, when one boot's two real tries NACKed
/// and the board then answered the retry 60 s later (why it did not answer at boot is not
/// known).
const BOOT_TRIES: u32 = 10;
const BOOT_RETRY_MS: u64 = 50;

/// [`YieldingLpi2c::recover`], logged only when it found a line held or could not free it.
async fn recover_quietly(adc: &mut Adc) {
    let r = adc.bus_mut().recover().await;
    if r.scl_low || r.sda_low || !r.released {
        crate::i2c_guard::log_recovery("before a retry", &r);
    }
}

/// Status every 100 ms until the chip runs or 3 s pass: logged on each change and once a second.
async fn wait_running(adc: &mut Adc) {
    let start = Instant::now();
    let mut last: Option<Status> = None;
    let mut next_log = 0u64;
    loop {
        let ms = start.elapsed().as_millis();
        match adc.status().await {
            Ok(s) => {
                if last != Some(s) || ms >= next_log {
                    log_status("start", &s);
                    next_log = ms / 1000 * 1000 + 1000;
                }
                last = Some(s);
                if s.running() {
                    defmt::info!("studio adc: running after {} ms", ms);
                    return;
                }
            }
            Err(e) => defmt::warn!("studio adc: status read failed: {}", defmt::Debug2Format(&e)),
        }
        if ms >= 3000 {
            defmt::warn!(
                "studio adc: not running after 3 s (state above): is BCLK on 21 -> Pi pin 12 and LRCLK on 20 -> Pi pin 35? Streaming anyway"
            );
            return;
        }
        crate::boot_step();
        Timer::after_millis(100).await;
    }
}

/// Seconds between tries for an ADC that did not answer at boot.  A try runs on the pump's
/// executor, but the bus yields at every wait (`YieldingLpi2c`), so a try (the address NACK,
/// the clean-up's STOP, a recovery) no longer holds the pump.  It was 60 s while the bus was
/// blocking (a review estimated a missing board's try at 10-20 ms of held pump, unmeasured),
/// and 60 s was then also the silence on air after a board that came up late.
const ABSENT_RETRY_SECS: u64 = 5;

#[embassy_executor::task]
async fn adc_task(mut adc: Adc, found: bool) {
    if !found {
        let mut tries = 0u32;
        loop {
            Timer::after_secs(ABSENT_RETRY_SECS).await;
            tries += 1;
            let (_, underruns_before, _) = crate::FlexIoTx::stats();
            adc.bus_mut().take_longest();
            let t0 = Instant::now();
            if adc.init(&CONFIG, &mut embassy_time::Delay).await.is_err() {
                // the next try starts from a freed bus; nothing logged unless a line was held
                recover_quietly(&mut adc).await;
                continue;
            }
            let configured_us = t0.elapsed().as_micros();
            #[cfg(feature = "pico-panel")]
            PANEL_CONTROL.store(1, core::sync::atomic::Ordering::Relaxed);
            defmt::warn!(
                "studio adc: control reconnected at {=u8:#04x} on retry {} ({} s after boot), reset and configured in {} us; earlier I2S capture settings were unverified",
                pcm186x::I2C_ADDR,
                tries,
                Instant::now().as_secs(),
                configured_us
            );
            // the chip's state until it runs (status every 100 ms, up to 3 s), as at boot
            wait_running(&mut adc).await;
            let (_, underruns_after, _) = crate::FlexIoTx::stats();
            let longest = adc.bus_mut().take_longest();
            let underruns = underruns_after.wrapping_sub(underruns_before);
            if underruns == 0 {
                defmt::info!(
                    "studio adc: late switch to the ADC took {} ms (configure {} us, then until it ran); I2C held the executor at most {} us at once; 0 port underruns",
                    t0.elapsed().as_millis(),
                    configured_us,
                    longest.as_micros()
                );
            } else {
                defmt::warn!(
                    "studio adc: late switch to the ADC took {} ms (configure {} us, then until it ran); I2C held the executor at most {} us at once; {} port underruns meanwhile",
                    t0.elapsed().as_millis(),
                    configured_us,
                    longest.as_micros(),
                    underruns
                );
            }
            break;
        }
    }
    for _ in 0..STATUS_SECS {
        Timer::after_secs(1).await;
        match adc.status().await {
            Ok(s) => log_status("streaming", &s),
            Err(e) => defmt::warn!("studio adc: status read failed: {}", defmt::Debug2Format(&e)),
        }
    }
}
