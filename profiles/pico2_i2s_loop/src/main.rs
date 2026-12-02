// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![no_main]

//! Pico 2 I2S bring-up without a logic analyzer.
//!
//! 1. Brings the SGTL5000 up in PLL mode from the board's 12.5 MHz.
//! 2. Digital loopback (I2S_IN → I2S_OUT inside the codec): plays a sine at
//!    0.3 and 0.9 of full scale while recording, logs the peak ratio and the
//!    wrap count.  Both ratios 1.0 and zero wraps means both PIO programs
//!    are bit-exact; see `osrf_app_audio_link::i2s_loopback_test` for what
//!    the other outcomes mean.
//! 3. Then routes the ADC to I2S_OUT and copies input to output forever:
//!    line in should come out of the headphones.

use embassy_executor::Spawner;
use embassy_time::Timer;
use osrf_audio::io::{AudioSink, AudioSource};
use osrf_audio::MixBlock;
use osrf_board_pico2 as board;
use osrf_driver_audio_sgtl5000::{Config, Mclk, Sgtl5000};

use defmt_rtt as _;
use panic_probe as _;

#[embassy_executor::main]
async fn main(_spawner: Spawner) {
    let r = board::resources();
    defmt::info!(
        "I2S loop test — Pico 2; codec MCLK {} Hz (expect 12500000)",
        r.mclk.get_freq()
    );
    let board::Resources { codec_i2c, i2s, .. } = r;
    let board::audio::I2sSlave {
        mut input,
        mut output,
    } = i2s;

    let mut codec = Sgtl5000::new(codec_i2c);
    // bench aid: a bit-banged address scan on the I2C pins, independent of
    // the HAL (which hangs on this board instead of reporting the abort):
    // which addresses ACK, if any.  Runs the pins as plain open-drain SIO
    // for the scan and hands them back to the I2C function after.
    {
        const IO_BANK0: u32 = 0x4002_8000; // GPIOn_CTRL at 8n + 4; funcsel bits 4:0 (3 = I2C, 5 = SIO)
        const SIO: u32 = 0xd000_0000; // GPIO_IN 0x04, GPIO_OUT_CLR 0x20, GPIO_OE_SET 0x38, GPIO_OE_CLR 0x40
        let rd = |a: u32| unsafe { core::ptr::read_volatile(a as *const u32) };
        let wr = |a: u32, v: u32| unsafe { core::ptr::write_volatile(a as *mut u32, v) };
        let (sda, scl) = (4u32, 5u32);
        let old = (rd(IO_BANK0 + 8 * sda + 4), rd(IO_BANK0 + 8 * scl + 4));
        wr(SIO + 0x20, (1 << sda) | (1 << scl)); // outputs low when enabled
        wr(SIO + 0x40, (1 << sda) | (1 << scl)); // released
        wr(IO_BANK0 + 8 * sda + 4, 5);
        wr(IO_BANK0 + 8 * scl + 4, 5);
        let wait = || {
            for _ in 0..1500 {
                core::hint::spin_loop();
            }
        };
        let drive = |pin: u32, low: bool| wr(SIO + if low { 0x38 } else { 0x40 }, 1 << pin);
        let level = |pin: u32| (rd(SIO + 0x04) >> pin) & 1;
        let mut found = [0u8; 8];
        let mut n = 0usize;
        for addr in 0x08u8..0x78 {
            // START
            drive(sda, false);
            drive(scl, false);
            wait();
            drive(sda, true);
            wait();
            drive(scl, true);
            wait();
            let byte = addr << 1;
            for bit in (0..8).rev() {
                drive(sda, (byte >> bit) & 1 == 0);
                wait();
                drive(scl, false);
                wait();
                drive(scl, true);
                wait();
            }
            // ACK bit: release SDA, clock, sample
            drive(sda, false);
            wait();
            drive(scl, false);
            wait();
            let ack = level(sda) == 0;
            drive(scl, true);
            wait();
            // STOP
            drive(sda, true);
            wait();
            drive(scl, false);
            wait();
            drive(sda, false);
            wait();
            if ack && n < found.len() {
                found[n] = addr;
                n += 1;
            }
        }
        defmt::info!("I2C scan (bit-banged): {} device(s) ACKed: {=[u8]:#x} (the SGTL5000 is 0x0a)", n, found[..n]);
        // pull-up strength: the shield's 4.7 k resistors pull a released line
        // high within a few hundred ns; the Pico's own ~60 k pull-ups take
        // several µs.  Count spins from release to high.
        for (name, pin) in [("SDA", sda), ("SCL", scl)] {
            drive(pin, true);
            wait();
            drive(pin, false);
            let mut spins = 0u32;
            while level(pin) == 0 && spins < 100_000 {
                spins += 1;
            }
            defmt::info!("  {} rise after release: {} spins (a few = shield pull-up on the line; hundreds+ = only the Pico's)", name, spins);
        }
        wr(IO_BANK0 + 8 * sda + 4, old.0);
        wr(IO_BANK0 + 8 * scl + 4, old.1);
    }
    // the bus's idle levels first: both lines should read high through the shield's pull-ups
    {
        const SIO_GPIO_IN: *const u32 = 0xd000_0004 as *const u32;
        let v = unsafe { core::ptr::read_volatile(SIO_GPIO_IN) };
        defmt::info!("I2C idle levels: SDA (GPIO4) {}, SCL (GPIO5) {} (both should be 1)", (v >> 4) & 1, (v >> 5) & 1);
    }
    // an I2C bus with SCL held low hangs the HAL forever: bound the first read
    match embassy_time::with_timeout(embassy_time::Duration::from_secs(1), codec.chip_id()).await {
        Ok(Ok(id)) => defmt::info!("codec CHIP_ID {=u16:#06x} (expect 0xA0xx)", id),
        Ok(Err(e)) => defmt::error!("codec I2C read failed: {}", defmt::Debug2Format(&e)),
        Err(_) => {
            defmt::error!("codec I2C read hung for 1 s: SCL or SDA stuck (wires, pull-ups, or the codec needs a power cycle)");
            // what the controller sees (RP2350 I2C0 at 0x40090000, datasheet 12.2.13):
            // IC_STATUS 0x70, IC_RAW_INTR_STAT 0x34, IC_TX_ABRT_SOURCE 0x80, IC_TXFLR 0x74, IC_RXFLR 0x78
            let rd = |off: u32| unsafe { core::ptr::read_volatile((0x4009_0000u32 + off) as *const u32) };
            defmt::error!(
                "  I2C0: STATUS {=u32:#x} RAW_INTR {=u32:#x} TX_ABRT_SOURCE {=u32:#x} TXFLR {} RXFLR {}",
                rd(0x70), rd(0x34), rd(0x80), rd(0x74), rd(0x78)
            );
            let v = unsafe { core::ptr::read_volatile(0xd000_0004 as *const u32) };
            defmt::error!("  lines now: SDA {} SCL {}", (v >> 4) & 1, (v >> 5) & 1);
            // is the master clock leaving this Pico? (undersampled, but 0 means no clock)
            let e = board::audio::pin_edges(10, &[21]);
            defmt::error!("  MCLK (GPIO21) edges seen in 10 ms: {} (0 = the Pico is not driving it)", e[0]);
        }
    }
    let cfg = Config {
        mclk: Mclk::Pll { hz: board::MCLK_HZ },
        ..Config::TEENSY_SHIELD
    };
    if let Err(e) = codec.init_retry(&cfg, &mut embassy_time::Delay, 30, 100).await {
        defmt::error!("codec init failed: {}", defmt::Debug2Format(&e));
        loop {
            Timer::after_millis(1000).await;
        }
    }
    defmt::info!("codec up; BCLK/LRCLK should now run on GPIO 9/10");
    Timer::after_millis(100).await;
    // what the codec accepted, and whether its clocks actually run
    for (name, reg) in [
        ("CHIP_ANA_POWER", osrf_driver_audio_sgtl5000::reg::CHIP_ANA_POWER),
        ("CHIP_PLL_CTRL", osrf_driver_audio_sgtl5000::reg::CHIP_PLL_CTRL),
        ("CHIP_CLK_TOP_CTRL", osrf_driver_audio_sgtl5000::reg::CHIP_CLK_TOP_CTRL),
        ("CHIP_CLK_CTRL", osrf_driver_audio_sgtl5000::reg::CHIP_CLK_CTRL),
        ("CHIP_I2S_CTRL", osrf_driver_audio_sgtl5000::reg::CHIP_I2S_CTRL),
        ("CHIP_DIG_POWER", osrf_driver_audio_sgtl5000::reg::CHIP_DIG_POWER),
    ] {
        match codec.read(reg).await {
            Ok(v) => defmt::info!("  {} = {=u16:#06x}", name, v),
            Err(_) => defmt::warn!("  {} read failed", name),
        }
    }
    // the codec's PLL takes a moment to lock; watch the clocks settle
    for i in 0..6 {
        let (bclk, lrclk) = board::audio::clock_activity(10);
        defmt::info!("clock edges in 10 ms at +{} ms: BCLK {} (expect thousands), LRCLK {} (expect ~960)", i * 500, bclk, lrclk);
        Timer::after_millis(500).await;
    }
    // ---- receive side alone: the ADC with nothing on line in reads near zero ----
    {
        let mut got = MixBlock::SILENCE;
        for _ in 0..12 {
            let _ = embassy_futures::join::join(output.write_block(&MixBlock::SILENCE), input.read_block(&mut got)).await;
        }
        defmt::info!(
            "raw ADC words (expect small, |v| < 0x1000): L {=i32:#x} {=i32:#x} {=i32:#x} {=i32:#x}  R {=i32:#x} {=i32:#x} {=i32:#x} {=i32:#x}",
            got.left[0][0], got.left[0][1], got.left[0][2], got.left[0][3],
            got.right[0][0], got.right[0][1], got.right[0][2], got.right[0][3]
        );
    }

    // ---- digital loopback ----
    if codec.set_i2s_loopback(true).await.is_err() {
        defmt::warn!("set_i2s_loopback write failed");
    }
    Timer::after_millis(20).await;
    match codec.read(osrf_driver_audio_sgtl5000::reg::CHIP_SSS_CTRL).await {
        Ok(v) => defmt::info!("  CHIP_SSS_CTRL = {=u16:#06x} (expect I2S_SELECT bits 1:0 = 1)", v),
        Err(_) => defmt::warn!("  CHIP_SSS_CTRL read failed"),
    }
    for amp in [0.3f32, 0.9] {
        let (ratio, wraps) =
            osrf_app_audio_link::i2s_loopback_test(&mut input, &mut output, amp, 200).await;
        defmt::info!(
            "loopback at {} FS: peak ratio {} , wraps {}",
            amp,
            ratio,
            wraps
        );
    }
    defmt::info!("verdict: ratio 1.0 and 0 wraps at both levels = PIO I2S timing correct");
    // raw view of the alignment: a constant on each side, the words back as hex
    {
        let mut out = MixBlock::SILENCE;
        for g in 0..osrf_audio::GROUPS_PER_BLOCK {
            for i in 0..out.left[g].len() {
                out.left[g][i] = 0x123456;
                out.right[g][i] = -0x123456;
            }
        }
        let mut got = MixBlock::SILENCE;
        for _ in 0..12 {
            let _ = embassy_futures::join::join(output.write_block(&out), input.read_block(&mut got)).await;
        }
        // is our data line moving, and is the codec's?
        let (_, e) = embassy_futures::join::join(output.write_block(&out), async {
            board::audio::pin_edges(10, &[11, 8, 9, 10])
        })
        .await;
        defmt::info!("edges in 10 ms during a write: GPIO11 (Pico DOUT) {}, GPIO8 (codec DOUT) {}, BCLK {}, LRCLK {}", e[0], e[1], e[2], e[3]);
        defmt::info!(
            "raw loopback of L 0x123456 / R -0x123456 (0xedcba<<...): L {=i32:#x} {=i32:#x} {=i32:#x} {=i32:#x}  R {=i32:#x} {=i32:#x} {=i32:#x} {=i32:#x}",
            got.left[0][0], got.left[0][1], got.left[0][2], got.left[0][3],
            got.right[0][0], got.right[0][1], got.right[0][2], got.right[0][3]
        );
    }
    let _ = codec.set_i2s_loopback(false).await;

    // ---- transmit side alone: a 750 Hz tone on the headphones for 5 s ----
    let _ = codec.unmute(cfg.hp_volume, cfg.line_out).await;
    defmt::info!("tone: 750 Hz at 0.3 FS on the headphones for 5 s (clean tone = TX side right)");
    {
        let mut phase = 0u32;
        let end = embassy_time::Instant::now() + embassy_time::Duration::from_secs(5);
        while embassy_time::Instant::now() < end {
            let mut b = MixBlock::SILENCE;
            for g in 0..osrf_audio::GROUPS_PER_BLOCK {
                for i in 0..b.left[g].len() {
                    // 64 samples per cycle: a quarter-wave table would do, a triangle is enough to hear
                    let t = (phase % 64) as i32;
                    let v = if t < 32 { t * 2 - 32 } else { 96 - t * 2 } * (0x3fffff / 32);
                    b.left[g][i] = v;
                    b.right[g][i] = v;
                    phase += 1;
                }
            }
            let _ = output.write_block(&b).await;
        }
    }

    // ---- analog pass-through: line in → headphones ----
    defmt::info!("pass-through: line in → headphones; input peak logged once a second");
    let (mut peak_l, mut peak_r) = (0i32, 0i32);
    let mut next_log = embassy_time::Instant::now() + embassy_time::Duration::from_secs(1);
    // The read and the write must overlap: the receive FIFO holds 83 µs and
    // a write's DMA takes longer than that, so one after the other clicks.
    let mut prev = MixBlock::SILENCE;
    loop {
        let mut b = MixBlock::SILENCE;
        let _ = embassy_futures::join::join(output.write_block(&prev), input.read_block(&mut b)).await;
        for g in 0..osrf_audio::GROUPS_PER_BLOCK {
            for i in 0..b.left[g].len() {
                peak_l = peak_l.max(b.left[g][i].abs());
                peak_r = peak_r.max(b.right[g][i].abs());
            }
        }
        if embassy_time::Instant::now() >= next_log {
            next_log += embassy_time::Duration::from_secs(1);
            // full scale is 0x7fffff; silence on the bench sits around 0x1000
            defmt::info!("line in peak: L {=i32:#x} R {=i32:#x} (of 0x7fffff)", peak_l, peak_r);
            peak_l = 0;
            peak_r = 0;
        }
        prev = b;
    }
}
