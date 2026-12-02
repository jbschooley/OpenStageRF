// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! Raspberry Pi Pico 2 (RP2350A) — the audio bench host.
//!
//! Wiring (all on the Pico 2 header; see `PLATFORM_PLAN.md` step B2):
//!
//! | function | GPIO | note |
//! |----------|-----:|------|
//! | status LED | 25 | on-board |
//! | SX1262 SPI0 | 16 MISO, 18 SCK, 19 MOSI | |
//! | SX1262 NSS | 17 | GPIO chip select |
//! | SX1262 BUSY | 20 | input |
//! | SX1262 DIO1 | 22 | input, packet IRQ |
//! | SX1262 NRESET | 26 | output |
//! | SX1262 module TXEN / RXEN | none | the DX-LR30-433M22S has switch pins the Pico has no spare GPIO for: tie **TXEN to 3V3 and RXEN to GND on a rack, RXEN to 3V3 and TXEN to GND on a pack** (both floating = no RF either way, found 2026-09-14) |
//! | codec I2C (bit-banged) | 4 SDA, 5 SCL | SGTL5000 at 0x0A; the I2C0 block hung on a marginal codec (2026-09-14) |
//! | codec MCLK | 21 | GPOUT0, 12.5 MHz (PLL_SYS / 12) into the codec's PLL |
//! | I2S data in (codec DOUT → Pico) | 8 | PIO0 SM0, slave |
//! | I2S BCLK (from codec) | 9 | input to both state machines |
//! | I2S LRCLK (from codec) | 10 | input to both state machines |
//! | I2S data out (Pico → codec DIN) | 11 | PIO0 SM1, slave |
//! | Si4463 SPI1 | 12 MISO (SDO), 14 SCK, 15 MOSI (SDI) | AS10-M4463D-SMA module |
//! | Si4463 nSEL | 13 | GPIO chip select |
//! | Si4463 SDN | 6 | output, shutdown (active high) |
//! | Si4463 nIRQ | 7 | input with pull-up, active low |
//! | Si4463 GPIO0 (direct-mode data) | 0 | PIO1 SM0, out on a rack, in on a pack |
//! | Si4463 GPIO1 (direct-mode clock) | 1 | PIO1 SM0 input, the chip's TX or RX data clock |
//! | Si4463 GPIO2–3 | 2, 3 | free: RF switch lines if the module has them; the loopback bench receives on them |
//! | loopback bit clock | 27 | PIO1 SM2 output for `pico2_stream_loop` (jumper to 1 and 3, and 0 to 2) |
//!
//! Both radios are wired at once so the SX1262 audio profiles and the
//! Si4463 bench share one board; unused radios sit in reset / shutdown.
//!
//! The DX-LR30-900M22S SX1262 module has no TCXO and drives its RF switch
//! from DIO2, hence `.without_tcxo()` and [`osrf_radio_sx126x::Dio2RfSwitch`]
//! (see the T114 board crate's radio1 for the same module).
//!
//! The SGTL5000 is the I2S **master**: the RP2350 cannot make an exact
//! 12.288 MHz from its 12 MHz crystal, so it gives the codec a clean
//! integer-divided 12.5 MHz and the codec's PLL makes a true 48 kHz
//! (`osrf_driver_audio_sgtl5000::Mclk::Pll`).  PIO shifts audio in and out
//! on the codec's clocks ([`audio`]).

pub mod audio;
pub mod bitbang_i2c;
pub mod sha256;
pub mod direct;
pub mod display;
pub mod storage;

use embassy_rp::gpio::{Flex, Input, Level, Output, Pull};
use embassy_rp::peripherals::{I2C0, PIN_21, PIO0, PIO1};
use embassy_rp::{bind_interrupts, i2c, pio, spi, Peri};
use osrf_driver_display_st7789::{NoPin, St7789};
use osrf_driver_input_joystick5way::Joystick5Way;
use static_cell::StaticCell;

bind_interrupts!(pub struct Irqs {
    PIO0_IRQ_0 => pio::InterruptHandler<PIO0>;
    PIO1_IRQ_0 => pio::InterruptHandler<PIO1>;
    I2C0_IRQ => i2c::InterruptHandler<I2C0>;
});

/// SX1262 on SPI0 with a GPIO chip select.
pub type Radio0 = osrf_radio_sx126x::Sx1262Radio<
    embedded_hal_bus::spi::ExclusiveDevice<
        spi::Spi<'static, embassy_rp::peripherals::SPI0, spi::Async>,
        Output<'static>,
        embassy_time::Delay,
    >,
    Input<'static>, // BUSY
    Input<'static>, // DIO1
    Output<'static>,
    osrf_radio_sx126x::Dio2RfSwitch,
>;

/// Si4463 module on SPI1 with a GPIO chip select.
pub type Si4463Spi = embedded_hal_bus::spi::ExclusiveDevice<
    spi::Spi<'static, embassy_rp::peripherals::SPI1, spi::Async>,
    Output<'static>,
    embassy_time::Delay,
>;
pub type Si4463Sdn = Output<'static>;
pub type Si4463Irq = Input<'static>;
pub type Si4463 = osrf_radio_si446x::Si446x<Si4463Spi, Si4463Sdn, Si4463Irq, embassy_time::Delay>;

/// Crystal on the AS10-M4463D-SMA and the Ebyte E30-400M20S.
pub const SI4463_XO_HZ: u32 = 30_000_000;

/// Codec control bus.
/// The codec's bus: bit-banged on GPIO 4/5 (see `bitbang_i2c`); the I2C0 block is left idle.
pub type CodecI2c = bitbang_i2c::BitBangI2c;

pub struct Resources {
    /// On-board LED, active high.
    pub status_led: Output<'static>,
    /// SX1262 module, reset pulsed; call `radio0.init().await` next.
    pub radio0: Radio0,
    /// Si4463 module, held in shutdown (SDN high); `configure` through
    /// the packet Phy or `reset().await` + `power_up` resets it.
    pub si4463: Si4463,
    /// I2C for the SGTL5000.
    pub codec_i2c: CodecI2c,
    /// 12.5 MHz master clock for the codec, already running.
    pub mclk: embassy_rp::clocks::Gpout<'static, PIN_21>,
    /// I2S in slave mode on PIO0: SM0 receives, SM1 transmits.
    pub i2s: audio::I2sSlave,
    /// Settings and panic-ring flash (`storage::SETTINGS_RANGE`).
    pub flash: storage::Flash,
    /// PIO1 state machine and pins for the Si4463's direct mode; turn
    /// into a transmit or receive port.
    pub direct: direct::DirectParts,
    /// The rest of PIO1 and GPIO 2, 3, 27 for `direct.into_loopback`.
    pub direct_loop: direct::LoopParts,
    /// The second core, for `embassy_rp::multicore::spawn_core1`.
    pub core1: Peri<'static, embassy_rp::peripherals::CORE1>,
}

/// The pack build: the Si4463, the codec, the direct-mode port, and the
/// display and joystick on the SX1262's GPIOs (`display.rs`).
pub struct PackResources {
    pub status_led: Output<'static>,
    pub si4463: Si4463,
    pub codec_i2c: CodecI2c,
    pub mclk: embassy_rp::clocks::Gpout<'static, PIN_21>,
    pub i2s: audio::I2sSlave,
    /// Settings and panic-ring flash (`storage::SETTINGS_RANGE`).
    pub flash: storage::Flash,
    pub direct: direct::DirectParts,
    /// Constructed, not initialised: call `display.init().await`.
    pub display: display::Display,
    /// Backlight, high = on; turn on after the first frame is flushed.
    pub backlight: Output<'static>,
    pub joystick: display::Joystick,
}

/// Bring the pack up: everything but the SX1262, plus display and
/// joystick.  Call once, first thing in `main`.
pub fn resources_pack() -> PackResources {
    let p = init_chip();
    let status_led = Output::new(p.PIN_25, Level::High);

    // ---- display on SPI0 (transmit only) ----
    let mut cfg = spi::Config::default();
    cfg.frequency = 32_000_000;
    let spi = spi::Spi::new_txonly(p.SPI0, p.PIN_18, p.PIN_19, p.DMA_CH0, cfg);
    let spi_dev = match embedded_hal_bus::spi::ExclusiveDevice::new(
        spi,
        Output::new(p.PIN_17, Level::High),
        embassy_time::Delay,
    ) {
        Ok(d) => d,
        Err(_) => unreachable!(),
    };
    let display = St7789::new(
        spi_dev,
        Output::new(p.PIN_20, Level::Low),
        Output::new(p.PIN_26, Level::High),
        NoPin,
        embassy_time::Delay,
        display::GEOMETRY,
    );
    let backlight = Output::new(p.PIN_22, Level::Low);
    let joystick = Joystick5Way::new(
        Input::new(p.PIN_16, Pull::Up),
        Input::new(p.PIN_27, Pull::Up),
        Input::new(p.PIN_2, Pull::Up),
        Input::new(p.PIN_3, Pull::Up),
        Input::new(p.PIN_28, Pull::Up),
    );

    let si4463 = si4463(
        p.SPI1, p.PIN_14, p.PIN_15, p.PIN_12, p.DMA_CH4, p.DMA_CH5, p.PIN_13, p.PIN_6, p.PIN_7,
    );
    let codec_i2c = bitbang_i2c::BitBangI2c::new(Flex::new(p.PIN_4), Flex::new(p.PIN_5));
    let mclk = mclk(p.PIN_21);
    let pio::Pio {
        mut common,
        sm0,
        sm1,
        ..
    } = pio::Pio::new(p.PIO0, Irqs);
    let i2s = audio::I2sSlave::new(
        &mut common,
        sm0,
        sm1,
        p.DMA_CH2,
        p.DMA_CH3,
        p.DMA_CH9,
        p.PIN_8,
        p.PIN_9,
        p.PIN_10,
        p.PIN_11,
    );
    let pio::Pio {
        common: common1,
        sm0: sm1_0,
        ..
    } = pio::Pio::new(p.PIO1, Irqs);
    let flash = storage::Flash::new(p.FLASH, p.DMA_CH8);
    let direct = direct::DirectParts::new(common1, sm1_0, p.DMA_CH6, p.PIN_0, p.PIN_1);

    PackResources {
        status_led,
        si4463,
        codec_i2c,
        mclk,
        i2s,
        flash,
        direct,
        display,
        backlight,
        joystick,
    }
}

#[allow(clippy::too_many_arguments)]
fn si4463(
    spi1: Peri<'static, embassy_rp::peripherals::SPI1>,
    sck: Peri<'static, embassy_rp::peripherals::PIN_14>,
    mosi: Peri<'static, embassy_rp::peripherals::PIN_15>,
    miso: Peri<'static, embassy_rp::peripherals::PIN_12>,
    dma_tx: Peri<'static, embassy_rp::peripherals::DMA_CH4>,
    dma_rx: Peri<'static, embassy_rp::peripherals::DMA_CH5>,
    cs: Peri<'static, embassy_rp::peripherals::PIN_13>,
    sdn: Peri<'static, embassy_rp::peripherals::PIN_6>,
    nirq: Peri<'static, embassy_rp::peripherals::PIN_7>,
) -> Si4463 {
    // The Si446x SPI runs at up to 10 MHz; nIRQ is open-drain-ish on the
    // modules, so give it the pull-up.  SDN starts high: the chip stays
    // off until a driver resets it.
    let mut cfg1 = spi::Config::default();
    cfg1.frequency = 8_000_000;
    let bus1 = spi::Spi::new(spi1, sck, mosi, miso, dma_tx, dma_rx, cfg1);
    let cs1 = Output::new(cs, Level::High);
    let spi_dev1 = match embedded_hal_bus::spi::ExclusiveDevice::new(bus1, cs1, embassy_time::Delay)
    {
        Ok(d) => d,
        Err(_) => unreachable!(),
    };
    let sdn = Output::new(sdn, Level::High);
    let nirq = Input::new(nirq, Pull::Up);
    osrf_radio_si446x::Si446x::new(spi_dev1, sdn, nirq, embassy_time::Delay, SI4463_XO_HZ)
}

/// The Si4463 off from wherever the firmware stops driving it (a rack's fault handler): SDN
/// (GPIO 6, active high) high as a SIO output with its pad out of isolation, then the direct
/// port's state machine (PIO1 SM0) stopped.  Register writes only (no lock, no allocation),
/// safe from a fault on either core and before the HAL's set-up (a block still held in reset
/// is left alone: an access to it faults); the radio needs a reset and a fresh `configure`
/// after.
pub fn si4463_off() {
    const SDN: usize = 6;
    rp_pac::SIO.gpio_out(0).value_set().write_value(1 << SDN);
    rp_pac::SIO.gpio_oe(0).value_set().write_value(1 << SDN);
    let held = rp_pac::RESETS.reset().read();
    if !held.io_bank0() {
        rp_pac::IO_BANK0.gpio(SDN).ctrl().modify(|w| w.set_funcsel(5)); // SIO
    }
    if !held.pads_bank0() {
        rp_pac::PADS_BANK0.gpio(SDN).modify(|w| {
            w.set_od(false);
            w.set_iso(false);
        });
    }
    if !held.pio1() {
        rp_pac::PIO1.ctrl().modify(|w| w.set_sm_enable(w.sm_enable() & !1));
    }
}

/// Codec master clock: PLL_SYS / 12.
/// Slow slew and 2 mA on a pad that drives a jumper wire beside the radio: the 12.5 MHz
/// MCLK and the I2S data on the bench boards took a flat −30 dBm link to one with dips
/// and lost periods once the shield was wired (2026-09-29); it is the edges that reach
/// 470 MHz, and the codec needs neither fast edges nor current.
pub fn quiet_pad(gpio: usize) {
    rp_pac::PADS_BANK0.gpio(gpio).modify(|w| {
        w.set_slewfast(false);
        w.set_drive(rp_pac::pads::vals::Drive::_2M_A);
    });
}

fn mclk(pin: Peri<'static, PIN_21>) -> embassy_rp::clocks::Gpout<'static, PIN_21> {
    let mclk = embassy_rp::clocks::Gpout::new(pin);
    mclk.set_src(embassy_rp::clocks::GpoutSrc::PllSys);
    mclk.set_div(MCLK_DIV, 0);
    mclk.enable();
    quiet_pad(21);
    // the clock output this is (found by its divider, not assumed), for `set_mclk_trim_ppm`
    for k in 0..4usize {
        if rp_pac::CLOCKS.clk_gpout_div(k).read().int() == MCLK_DIV {
            MCLK_GPOUT.store(k as u8, core::sync::atomic::Ordering::Relaxed);
            break;
        }
    }
    mclk
}

static MCLK_GPOUT: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0xFF);

/// Trim the codec's master clock by `ppm` (positive: faster, so a faster audio clock) through
/// the clock output's fractional divider: MCLK_DIV · 65536 counts, one count ≈ 0.95 ppm at ÷16.
/// An on-chip register write, in place of a codec PLL write over I2C (31 ppm steps, ~5 ms of
/// bus each, dithered every few seconds).  The fractional divider stretches one MCLK cycle by
/// one system clock now and then; the bench found no trace of it in the audio (tones' THD+N,
/// noise floor and spurs unchanged, 2026-10-06).
pub fn set_mclk_trim_ppm(ppm: f32) {
    let k = MCLK_GPOUT.load(core::sync::atomic::Ordering::Relaxed);
    if k as usize >= 4 {
        return;
    }
    // div = MCLK_DIV / (1 + ppm·1e-6) ≈ MCLK_DIV·(1 − ppm·1e-6): in counts of 1/65536, integer
    // arithmetic (an f32 cannot hold 1e-6 of 16)
    let base = (MCLK_DIV as i64) << 16;
    let delta = (-(ppm as f64) * MCLK_DIV as f64 * 65536.0 * 1e-6) as i64;
    let total = (base + delta).clamp(1 << 16, (u16::MAX as i64) << 16) as u32;
    rp_pac::CLOCKS.clk_gpout_div(k as usize).write(|w| {
        w.set_int((total >> 16) as u16);
        w.set_frac(total as u16);
    });
}

/// A radio on the shared SPI1 bus: radio A owns the shutdown line, radio
/// B's is [`osrf_radio_si446x::NoPin`] (the line is common); no nIRQ.
pub type Si4463SharedA = osrf_radio_si446x::Si446x<
    display::SharedDevice,
    Output<'static>,
    osrf_radio_si446x::NoIrq,
    embassy_time::Delay,
>;
pub type Si4463SharedB = osrf_radio_si446x::Si446x<
    display::SharedDevice,
    osrf_radio_si446x::NoPin,
    osrf_radio_si446x::NoIrq,
    embassy_time::Delay,
>;

/// The diversity pack (`display.rs` has the pin table): two Si4463s and
/// the display on one SPI bus, two direct-mode receive ports, the codec,
/// the joystick.
pub struct DiversityPackResources {
    pub status_led: Output<'static>,
    /// Bring `radio_a` up first: its shutdown pulse resets both chips.
    pub radio_a: Si4463SharedA,
    pub radio_b: Si4463SharedB,
    pub rx_a: direct::DirectRx<0>,
    pub rx_b: direct::DirectRx<1>,
    pub codec_i2c: CodecI2c,
    pub mclk: embassy_rp::clocks::Gpout<'static, PIN_21>,
    pub i2s: audio::I2sSlave,
    /// Settings and panic-ring flash (`storage::SETTINGS_RANGE`).
    pub flash: storage::Flash,
    pub display: display::SharedDisplay,
    pub backlight: Output<'static>,
    pub joystick: display::Joystick,
}

static SPI1_BUS: StaticCell<display::SharedBus> = StaticCell::new();

/// Bring the diversity pack up.  Call once, first thing in `main`.
pub fn resources_diversity_pack() -> DiversityPackResources {
    let p = init_chip();
    let status_led = Output::new(p.PIN_25, Level::High);

    // ---- shared SPI1: radios at 8 MHz, display at 32 MHz ----
    let mut radio_cfg = spi::Config::default();
    radio_cfg.frequency = 8_000_000;
    let mut display_cfg = spi::Config::default();
    display_cfg.frequency = 32_000_000;
    let bus = spi::Spi::new(
        p.SPI1,
        p.PIN_14,
        p.PIN_15,
        p.PIN_12,
        p.DMA_CH4,
        p.DMA_CH5,
        radio_cfg.clone(),
    );
    let bus: &'static display::SharedBus = SPI1_BUS.init(embassy_sync::mutex::Mutex::new(bus));
    let dev_a =
        display::SharedDevice::new(bus, Output::new(p.PIN_13, Level::High), radio_cfg.clone());
    let dev_b = display::SharedDevice::new(bus, Output::new(p.PIN_16, Level::High), radio_cfg);
    let dev_disp = display::SharedDevice::new(bus, Output::new(p.PIN_17, Level::High), display_cfg);
    let radio_a = osrf_radio_si446x::Si446x::new(
        dev_a,
        Output::new(p.PIN_6, Level::High),
        osrf_radio_si446x::NoIrq,
        embassy_time::Delay,
        SI4463_XO_HZ,
    );
    let radio_b = osrf_radio_si446x::Si446x::new(
        dev_b,
        osrf_radio_si446x::NoPin,
        osrf_radio_si446x::NoIrq,
        embassy_time::Delay,
        SI4463_XO_HZ,
    );
    let display = St7789::new(
        dev_disp,
        Output::new(p.PIN_20, Level::Low),
        Output::new(p.PIN_26, Level::High),
        NoPin,
        embassy_time::Delay,
        display::GEOMETRY,
    );
    let backlight = Output::new(p.PIN_22, Level::Low);
    let joystick = Joystick5Way::new(
        Input::new(p.PIN_7, Pull::Up),
        Input::new(p.PIN_18, Pull::Up),
        Input::new(p.PIN_19, Pull::Up),
        Input::new(p.PIN_27, Pull::Up),
        Input::new(p.PIN_28, Pull::Up),
    );

    let codec_i2c = bitbang_i2c::BitBangI2c::new(Flex::new(p.PIN_4), Flex::new(p.PIN_5));
    let mclk = mclk(p.PIN_21);
    let pio::Pio {
        mut common,
        sm0,
        sm1,
        ..
    } = pio::Pio::new(p.PIO0, Irqs);
    let i2s = audio::I2sSlave::new(
        &mut common,
        sm0,
        sm1,
        p.DMA_CH2,
        p.DMA_CH3,
        p.DMA_CH9,
        p.PIN_8,
        p.PIN_9,
        p.PIN_10,
        p.PIN_11,
    );
    let pio::Pio {
        common: common1,
        sm0: sm1_0,
        sm1: sm1_1,
        ..
    } = pio::Pio::new(p.PIO1, Irqs);
    let flash = storage::Flash::new(p.FLASH, p.DMA_CH8);
    let direct = direct::DirectParts::new(common1, sm1_0, p.DMA_CH6, p.PIN_0, p.PIN_1);
    let (rx_a, rx_b) = direct.into_rx_pair(direct::DiversityParts {
        rx_sm: sm1_1,
        dma: p.DMA_CH7.into(),
        rx_data: p.PIN_2,
        rx_clk: p.PIN_3,
    });

    DiversityPackResources {
        status_led,
        radio_a,
        radio_b,
        rx_a,
        rx_b,
        codec_i2c,
        mclk,
        i2s,
        flash,
        display,
        backlight,
        joystick,
    }
}

/// Bring the bench board up: SX1262 and Si4463, no display.  Call once,
/// first thing in `main`.
pub fn resources() -> Resources {
    let p = init_chip();
    let status_led = Output::new(p.PIN_25, Level::High);

    // ---- SX1262 on SPI0 ----
    let mut cfg = spi::Config::default();
    cfg.frequency = 16_000_000; // the SX1262's maximum; a 246-byte packet read must fit the gap between packets
    let bus = spi::Spi::new(
        p.SPI0, p.PIN_18, p.PIN_19, p.PIN_16, p.DMA_CH0, p.DMA_CH1, cfg,
    );
    let cs = Output::new(p.PIN_17, Level::High);
    let spi_dev = match embedded_hal_bus::spi::ExclusiveDevice::new(bus, cs, embassy_time::Delay) {
        Ok(d) => d,
        Err(_) => unreachable!(),
    };
    let busy = Input::new(p.PIN_20, Pull::None);
    let dio1 = Input::new(p.PIN_22, Pull::Down);
    let reset = Output::new(p.PIN_26, Level::High);
    let radio0 = osrf_radio_sx126x::Sx1262Radio::new(
        spi_dev,
        busy,
        dio1,
        reset,
        osrf_radio_sx126x::Dio2RfSwitch,
    )
    .without_tcxo();

    // ---- Si4463 on SPI1 ----
    let si4463 = si4463(
        p.SPI1, p.PIN_14, p.PIN_15, p.PIN_12, p.DMA_CH4, p.DMA_CH5, p.PIN_13, p.PIN_6, p.PIN_7,
    );

    // ---- codec control ----
    let codec_i2c = bitbang_i2c::BitBangI2c::new(Flex::new(p.PIN_4), Flex::new(p.PIN_5));

    // ---- codec master clock: PLL_SYS / 12 ----
    let mclk = mclk(p.PIN_21);

    // ---- I2S slave on PIO0 ----
    let pio::Pio {
        mut common,
        sm0,
        sm1,
        ..
    } = pio::Pio::new(p.PIO0, Irqs);
    let i2s = audio::I2sSlave::new(
        &mut common,
        sm0,
        sm1,
        p.DMA_CH2,
        p.DMA_CH3,
        p.DMA_CH9,
        p.PIN_8,
        p.PIN_9,
        p.PIN_10,
        p.PIN_11,
    );

    // ---- Si4463 direct-mode bit port on PIO1 ----
    let pio::Pio {
        common: common1,
        sm0: sm1_0,
        sm1: sm1_1,
        sm2: sm1_2,
        ..
    } = pio::Pio::new(p.PIO1, Irqs);
    let flash = storage::Flash::new(p.FLASH, p.DMA_CH8);
    let direct = direct::DirectParts::new(common1, sm1_0, p.DMA_CH6, p.PIN_0, p.PIN_1);
    let direct_loop = direct::LoopParts {
        rx_sm: sm1_1,
        clk_sm: sm1_2,
        dma: p.DMA_CH7.into(),
        rx_data: p.PIN_2,
        rx_clk: p.PIN_3,
        clk_out: p.PIN_27,
    };

    Resources {
        status_led,
        radio0,
        si4463,
        codec_i2c,
        mclk,
        i2s,
        flash,
        direct,
        direct_loop,
        core1: p.CORE1,
    }
}

/// PLL_SYS (150 MHz) ÷ 12 = 12.5 MHz.  Check `mclk.get_freq()` at boot.
/// System clock: 200 MHz instead of the stock 150 (embassy's overclock path, core at 1.15 V).
/// The pack decodes one stereo block on core 1 and does the tag, keystream and FEC on core 0,
/// and at 150 MHz the pair needed ~500 us per 333 us block (2026-09-25); everything below that
/// derives its dividers from this so the codec MCLK stays 12.5 MHz.
/// `OSRF_PICO2_SYS_MHZ=<MHz>` at build: another clock, for a headroom experiment only (the
/// RP2350 is rated for 150 MHz; above 200 the core runs at 1.30 V).
pub const SYS_HZ: u32 = match option_env!("OSRF_PICO2_SYS_MHZ") {
    Some(v) => parse_mhz(v.as_bytes()) * 1_000_000,
    None => 200_000_000,
};
const fn parse_mhz(b: &[u8]) -> u32 {
    let mut i = 0;
    let mut n = 0u32;
    while i < b.len() {
        assert!(b[i] >= b'0' && b[i] <= b'9', "OSRF_PICO2_SYS_MHZ must be a number of MHz");
        n = n * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    n
}
/// The QMI's flash clock divider: the W25Q32's quad read is good to 133 MHz.
pub const FLASH_CLKDIV: u8 = if SYS_HZ / 2 <= 133_000_000 { 2 } else { 3 };
/// MCLK = PLL_SYS / MCLK_DIV = 12.5 MHz.
pub const MCLK_DIV: u16 = (SYS_HZ / 12_500_000) as u16;
const _: () = assert!(SYS_HZ % 12_500_000 == 0);

/// `embassy_rp::init` with the clock above.
fn init_chip() -> embassy_rp::Peripherals {
    let mut cfg = embassy_rp::config::Config::default();
    cfg.clocks = embassy_rp::clocks::ClockConfig::system_freq(SYS_HZ).expect("system clock");
    cfg.clocks.core_voltage = if SYS_HZ > 200_000_000 {
        embassy_rp::clocks::CoreVoltage::V1_30
    } else {
        embassy_rp::clocks::CoreVoltage::V1_15
    };
    embassy_rp::init(cfg)
}
/// What the codec driver should be told the MCLK is.
pub const MCLK_HZ: u32 = 12_500_000;

/// POWMAN CHIP_RESET as the chip left it: the reason for the last reset (bit 16 power-on,
/// 17 brown-out, 18 RUN pin, 19 debugger, 21 rescue, 22-24 and 28 watchdogs, 25 switched core,
/// 26 glitch detector, 27 hazard / SYSRESETREQ); the bits are cleared by writing them.
pub fn last_reset_reason() -> u32 {
    let v = rp_pac::POWMAN.chip_reset().read().0;
    // SAFETY: a plain register write; the bits are write-1-to-clear
    unsafe { rp_pac::POWMAN.chip_reset().write_value(rp_pac::powman::regs::ChipReset(v & 0x1fff_0000)) };
    v
}

/// Hand `Peri` around by value (re-export for profiles that split resources).
pub type PeriOf<'d, T> = Peri<'d, T>;

/// Bench: the XIP cache's access and hit counters, cleared after the read (they saturate).
pub fn xip_cache_counters_and_clear() -> (u32, u32) {
    let hit = rp_pac::XIP_CTRL.ctr_hit().read();
    let acc = rp_pac::XIP_CTRL.ctr_acc().read();
    rp_pac::XIP_CTRL.ctr_hit().write_value(0);
    rp_pac::XIP_CTRL.ctr_acc().write_value(0);
    (acc, hit)
}

/// Bench: the QMI's flash read set-up as the boot ROM left it (TIMING, RFMT, RCMD raw
/// words): the clock divider and read width decide what an XIP cache miss costs.
pub fn qmi_flash_setup() -> (u32, u32, u32) {
    let m = rp_pac::QMI.mem(0);
    (m.timing().read().0, m.rfmt().read().0, m.rcmd().read().0)
}

/// A checksum of the whole image in flash (text and rodata), read through XIP: the
/// flash-timing change below is verified by reading the image back unchanged.
pub fn flash_image_checksum() -> u32 {
    unsafe extern "C" {
        static __stext: u32;
        static __erodata: u32;
    }
    let (mut p, end) = (core::ptr::addr_of!(__stext), core::ptr::addr_of!(__erodata));
    let mut sum = 0x811c_9dc5u32;
    while p < end {
        sum = (sum ^ unsafe { core::ptr::read_volatile(p) }).wrapping_mul(0x0100_0193);
        p = unsafe { p.add(1) };
    }
    sum
}

/// Run the QSPI flash faster: the boot ROM leaves the QMI at clk_sys / 3 (66.7 MHz at
/// 200 MHz) and a read of one XIP cache line then costs ~90 cycles; at clk_sys / 2 (100 MHz,
/// the W25Q32's quad read is good to 133 MHz) ~60.  The pack takes ~560 misses a block
/// (2026-09-28), so the miss cost is most of its "machinery".  `rxdelay` moves the data
/// sample point in half SCK cycles; the ROM's 2 at 66 MHz is 15 ns, 3 at 100 MHz is 15 ns.
/// Runs from RAM so no fetch is in flight while the timing changes.
#[link_section = ".data.osrf_pico2_flashclk"]
#[inline(never)]
pub fn set_flash_clkdiv(clkdiv: u8, rxdelay: u8) -> u32 {
    let m = rp_pac::QMI.mem(0);
    let mut t = m.timing().read();
    t.set_clkdiv(clkdiv);
    t.set_rxdelay(rxdelay);
    cortex_m::asm::dsb();
    m.timing().write_value(t);
    cortex_m::asm::dsb();
    for _ in 0..64 {
        cortex_m::asm::nop();
    }
    t.0
}
