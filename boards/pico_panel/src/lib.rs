// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
//! Waveshare Pico-LCD-1.3; the I2C panel contract is independent of the local LCD SPI.
#[cfg(any(
    all(feature = "rp2040", feature = "rp2350"),
    not(any(feature = "rp2040", feature = "rp2350"))
))]
compile_error!("Select exactly one of rp2040 or rp2350");

pub use embassy_rp::i2c_slave::{Command as BusCommand, ReadStatus};
pub use embassy_rp::watchdog::Watchdog;
use embassy_rp::{
    bind_interrupts,
    gpio::{Flex, Input, Level, Output, Pull},
    i2c, interrupt,
    peripherals::{I2C0, SPI1},
    spi::{Async, Config, Spi},
};
use embassy_time::Delay;
use osrf_driver_display_st7789::{Geometry, NoPin, St7789};
pub type Bus = embassy_rp::i2c_slave::I2cSlave<'static, I2C0>;

/// Do not let the upstream multi-FIFO responder enqueue a tail on an early poll.
/// Keep each call within the hardware FIFO, waiting for the next RD_REQ between chunks.
pub async fn respond(bus: &mut Bus, bytes: &[u8]) -> Result<(), embassy_rp::i2c_slave::Error> {
    struct Reply<'a>(&'a mut Bus);
    impl osrf_panel::reply::Responder for Reply<'_> {
        type Error = embassy_rp::i2c_slave::Error;
        async fn chunk(&mut self, bytes: &[u8]) -> Result<bool, Self::Error> {
            Ok(matches!(self.0.respond_to_read(bytes).await?, ReadStatus::NeedMoreBytes))
        }
        async fn fill(&mut self, byte: u8) -> Result<(), Self::Error> {
            self.0.respond_till_stop(byte).await
        }
    }
    osrf_panel::reply::serve(&mut Reply(bus), bytes).await
}
pub struct Backlight {
    pwm: embassy_rp::pwm::Pwm<'static>,
    config: embassy_rp::pwm::Config,
}
impl Backlight {
    pub fn turn_on(&mut self) {
        self.config.enable = true;
        self.pwm.set_config(&self.config);
    }
}
pub type Interrupt = Flex<'static>;
pub type Keys = [Input<'static>; 9];
pub type Display = St7789<
    embedded_hal_bus::spi::ExclusiveDevice<Spi<'static, SPI1, Async>, Output<'static>, Delay>,
    Output<'static>,
    Output<'static>,
    NoPin,
    Delay,
>;
bind_interrupts!(struct Irqs { I2C0_IRQ => i2c::InterruptHandler<I2C0>; });

static BUS_EXECUTOR: embassy_executor::InterruptExecutor = embassy_executor::InterruptExecutor::new();

#[embassy_rp::interrupt]
unsafe fn SWI_IRQ_0() {
    // SAFETY: this handler belongs exclusively to BUS_EXECUTOR, started below.
    unsafe { BUS_EXECUTOR.on_interrupt() }
}

/// Service the slave FIFO ahead of synchronous framebuffer drawing. The hardware
/// interrupt wakes this executor; both must be able to preempt the UI thread.
pub fn bus_spawner() -> embassy_executor::SendSpawner {
    use embassy_rp::interrupt::{InterruptExt, Priority};
    embassy_rp::interrupt::I2C0_IRQ.set_priority(Priority::P0);
    embassy_rp::interrupt::SWI_IRQ_0.set_priority(Priority::P1);
    BUS_EXECUTOR.start(embassy_rp::interrupt::SWI_IRQ_0)
}

pub struct PanelBoard {
    pub flash: PanelFlash,
    pub watchdog: embassy_rp::watchdog::Watchdog,
    pub bus: Bus,
    pub display: Display,
    pub backlight: Backlight,
    /// GP6: drive low or release; never drive high against a host.
    pub interrupt: Flex<'static>,
    /// GP7 is reserved for a resident updater. It is NOT the Pico's BOOTSEL pin.
    pub boot_request: Input<'static>,
    pub keys: [Input<'static>; 9],
}

pub fn resources() -> PanelBoard {
    let p = embassy_rp::init(Default::default());
    let mut cfg = Config::default();
    cfg.frequency = 16_000_000;
    let spi = Spi::new_txonly(p.SPI1, p.PIN_10, p.PIN_11, p.DMA_CH0, cfg);
    let spi =
        embedded_hal_bus::spi::ExclusiveDevice::new(spi, Output::new(p.PIN_9, Level::High), Delay)
            .unwrap();
    let geometry = Geometry {
        width: 240,
        height: 240,
        // Rotate the vendor's 0x70 orientation by 180 degrees. With MV set,
        // the reversed 240-pixel window starts at column 80 of the 320 RAM columns.
        x_offset: 80,
        y_offset: 0,
        madctl: 0xb0,
    };
    let display = St7789::new(
        spi,
        Output::new(p.PIN_8, Level::High),
        Output::new(p.PIN_12, Level::High),
        NoPin,
        Delay,
        geometry,
    );
    let mut bus_cfg = embassy_rp::i2c_slave::Config::default();
    bus_cfg.addr = 0x42;
    bus_cfg.general_call = false;
    bus_cfg.scl_pullup = false;
    bus_cfg.sda_pullup = false;
    let bus = Bus::new(p.I2C0, p.PIN_5, p.PIN_4, Irqs, bus_cfg);
    let mut interrupt = Flex::new(p.PIN_6);
    interrupt.set_low();
    interrupt.set_as_input();
    // Waveshare's Pico-LCD-1.3 example uses half-duty backlight. Full drive makes
    // the TFT's black floor more visible; keep the same duty at25kHz.
    let mut light = embassy_rp::pwm::Config::default();
    light.top = (embassy_rp::clocks::clk_sys_freq() / 25_000 - 1) as u16;
    light.compare_b = (light.top + 1) / 2;
    light.enable = false; // render turns it on only after the first complete frame
    let backlight = Backlight {
        pwm: embassy_rp::pwm::Pwm::new_output_b(p.PWM_SLICE6, p.PIN_13, light.clone()),
        config: light,
    };
    PanelBoard {
        flash: PanelFlash(embassy_rp::flash::Flash::new_blocking(p.FLASH)),
        watchdog: embassy_rp::watchdog::Watchdog::new(p.WATCHDOG),
        bus,
        display,
        interrupt,
        backlight,
        boot_request: Input::new(p.PIN_7, Pull::Down),
        // Screen-relative Up, Down, Left, Right for the 180-degree LCD rotation,
        // then Center and the printed A/B/X/Y keys. All active low.
        keys: [
            Input::new(p.PIN_18, Pull::Up),
            Input::new(p.PIN_2, Pull::Up),
            Input::new(p.PIN_20, Pull::Up),
            Input::new(p.PIN_16, Pull::Up),
            Input::new(p.PIN_3, Pull::Up),
            Input::new(p.PIN_15, Pull::Up),
            Input::new(p.PIN_17, Pull::Up),
            Input::new(p.PIN_19, Pull::Up),
            Input::new(p.PIN_21, Pull::Up),
        ],
    }
}

/// Same first-2MiB partition map on both Pico families. No app-side flash writes.
pub struct PanelFlash(
    pub  embassy_rp::flash::Flash<
        'static,
        embassy_rp::peripherals::FLASH,
        embassy_rp::flash::Blocking,
        { osrf_panel::update::FLASH_BYTES },
    >,
);
impl osrf_panel::update::Flash for PanelFlash {
    fn read(&mut self, o: u32, b: &mut [u8]) -> Result<(), osrf_panel::update::Error> {
        self.0
            .blocking_read(o, b)
            .map_err(|_| osrf_panel::update::Error::Flash)
    }
    fn erase(&mut self, o: u32) -> Result<(), osrf_panel::update::Error> {
        if o % 4096 != 0 || !osrf_panel::update::writable(o, 4096) {
            return Err(osrf_panel::update::Error::Bounds);
        }
        self.0
            .blocking_erase(o, o + 4096)
            .map_err(|_| osrf_panel::update::Error::Flash)
    }
    fn write(&mut self, o: u32, b: &[u8]) -> Result<(), osrf_panel::update::Error> {
        if o % 256 != 0 || b.len() != 256 || !osrf_panel::update::writable(o, b.len()) {
            return Err(osrf_panel::update::Error::Bounds);
        }
        self.0
            .blocking_write(o, b)
            .map_err(|_| osrf_panel::update::Error::Flash)
    }
}
#[cfg(feature = "rp2040")]
pub const BOARD: u8 = osrf_panel::update::BOARD_2040;
#[cfg(feature = "rp2350")]
pub const BOARD: u8 = osrf_panel::update::BOARD_2350;

pub fn loader_resources() -> (
    Bus,
    PanelFlash,
    embassy_rp::watchdog::Watchdog,
    Input<'static>,
) {
    let p = embassy_rp::init(Default::default());
    let force = Input::new(p.PIN_21, Pull::Up);
    let mut cfg = embassy_rp::i2c_slave::Config::default();
    cfg.addr = 0x42;
    cfg.general_call = false;
    cfg.scl_pullup = false;
    cfg.sda_pullup = false;
    (
        Bus::new(p.I2C0, p.PIN_5, p.PIN_4, Irqs, cfg),
        PanelFlash(embassy_rp::flash::Flash::new_blocking(p.FLASH)),
        embassy_rp::watchdog::Watchdog::new(p.WATCHDOG),
        force,
    )
}
/// Called only after flash SHA-256/vector checks, with core1 unused and no DMA.
/// Interrupts stay masked until the app explicitly enables them at main entry.
pub unsafe fn boot_app() -> ! {
    cortex_m::interrupt::disable();
    let mut cp = cortex_m::Peripherals::steal();
    cp.SYST.disable_counter();
    cp.SYST.disable_interrupt();
    cortex_m::peripheral::SCB::clear_pendst();
    cortex_m::peripheral::SCB::clear_pendsv();
    for r in &cp.NVIC.icer {
        r.write(u32::MAX);
    }
    for r in &cp.NVIC.icpr {
        r.write(u32::MAX);
    }
    cp.SCB
        .vtor
        .write(osrf_panel::update::BASE + osrf_panel::update::APP);
    #[cfg(feature = "rp2350")]
    core::arch::asm!("msr MSPLIM, {0}","msr PSPLIM, {0}",in(reg) 0u32, options(nostack));
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
    cortex_m::asm::bootload((osrf_panel::update::BASE + osrf_panel::update::APP) as *const u32)
}

/// Reset through the chip-specific path. Scratch0 is application-owned; ROM/SDK
/// boot markers use scratch4..7. The current HAL watchdog uses an RP2040 WDSEL
/// mask that omits RP2350 PROC0/PROC1 (bits23/24), so use RP2350's ROM reboot API.
/// https://www.raspberrypi.com/documentation/pico-sdk/runtime.html#rom_reboot
pub fn reboot(_watchdog: &mut embassy_rp::watchdog::Watchdog) -> ! {
    #[cfg(feature = "rp2040")]
    _watchdog.trigger_reset();
    #[cfg(feature = "rp2350")]
    embassy_rp::rom_data::reboot(0x100, 10, 0, 0); // normal boot + NO_RETURN_ON_SUCCESS
    loop {
        cortex_m::asm::wfi();
    }
}
