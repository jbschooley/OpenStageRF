// SPDX-License-Identifier: AGPL-3.0-or-later
//! Si4463 packet-mode bench TRANSMITTER on the Teensy 4.1 (the other end of the Pico 2's
//! `pico2_radio_rx`): the embassy runtime from `embassy_blink` (GPT1 time driver, polled USB
//! defmt log), LPSPI4 to the AS10-M4463D as in `radio_partinfo` (software CS p10, SDN p9),
//! nIRQ on p6 polled as an async `Wait`, `Si446xPhy` on `Si446xConfig::BENCH_470`, then
//! an antenna sweep: 430/450/470/490/510 MHz, 0 then -12 dBm (PA levels 63 / 25), 8 frames each at 1/s, the
//! frequency index and power in every frame (`pico2_si4463_sweep_rx` bins them).  No LED: pin 13 is SCK.
#![no_std]
#![no_main]

use core::cell::{Cell, RefCell};
use core::sync::atomic::{compiler_fence, AtomicU32, Ordering};
use core::task::Waker;

use teensy4_bsp as bsp;
use teensy4_panic as _;

use bsp::board;
use bsp::hal;
use bsp::interrupt;
use bsp::ral;

use critical_section::{CriticalSection, Mutex};
use embassy_executor::Spawner;
use embassy_futures::yield_now;
use embassy_time::{Instant, Timer};
use embassy_time_driver::Driver;
use embassy_time_queue_utils::Queue;

// (defmt timestamp: embassy-time's `defmt-timestamp-uptime`, pulled in by osrf-app-radio-bench)

// --- embassy-time driver on GPT1 ----------------------------------------------------------

/// GPT1 counts PERCLK ticks with a divider of 1: the embassy tick must be PERCLK.
const _: () = assert!(board::PERCLK_FREQUENCY as u64 == embassy_time_driver::TICK_HZ);

/// Half of the 32-bit counter range: OCR2 fires here so `period` advances twice per wrap.
const HALF_PERIOD: u32 = 0x8000_0000;

struct AlarmState {
    /// Tick the armed alarm is due at; `u64::MAX` when nothing is armed.
    timestamp: Cell<u64>,
}

struct GptDriver {
    /// Number of half-wraps seen: incremented at CNT == 0x8000_0000 (OCR2) and
    /// at rollover.  `now()` combines it with CNT without a lock; the arithmetic
    /// stays correct as long as each interrupt is serviced within 2^31 ticks.
    period: AtomicU32,
    alarm: Mutex<AlarmState>,
    queue: Mutex<RefCell<Queue>>,
}

embassy_time_driver::time_driver_impl!(static DRIVER: GptDriver = GptDriver {
    period: AtomicU32::new(0),
    alarm: Mutex::new(AlarmState { timestamp: Cell::new(u64::MAX) }),
    queue: Mutex::new(RefCell::new(Queue::new())),
});

/// The GPT1 register block.  The `Gpt` handle from the BSP is consumed by
/// [`init`]; afterwards the driver and its ISR are the block's only users.
fn gpt1() -> ral::gpt::GPT1 {
    // SAFETY: a pointer to GPT1's registers; the driver is the sole owner after `init`.
    unsafe { ral::gpt::GPT1::instance() }
}

/// 64-bit tick from the period counter and the 32-bit CNT.  `period` advances
/// at the half-way mark and at the wrap, so its parity says which half CNT is
/// in; XOR-ing that in makes a stale `period` (interrupt not yet serviced)
/// still produce the right value.
fn calc_now(period: u32, counter: u32) -> u64 {
    ((period as u64) << 31) + ((counter ^ ((period & 1) << 31)) as u64)
}

impl Driver for GptDriver {
    fn now(&self) -> u64 {
        let period = self.period.load(Ordering::Relaxed);
        compiler_fence(Ordering::Acquire);
        let counter = ral::read_reg!(ral::gpt, gpt1(), CNT);
        calc_now(period, counter)
    }

    fn schedule_wake(&self, at: u64, waker: &Waker) {
        critical_section::with(|cs| {
            let mut queue = self.queue.borrow(cs).borrow_mut();
            if queue.schedule_wake(at, waker) {
                let mut next = queue.next_expiration(self.now());
                while !self.set_alarm(cs, next) {
                    next = queue.next_expiration(self.now());
                }
            }
        })
    }
}

impl GptDriver {
    /// Arm OCR1 for `at`.  Returns `false` if `at` is already in the past (the
    /// compare may have been missed), in which case nothing stays armed.
    fn set_alarm(&self, cs: CriticalSection, at: u64) -> bool {
        let alarm = self.alarm.borrow(cs);
        alarm.timestamp.set(at);
        let gpt = gpt1();
        // Only the low 32 bits are compared: an alarm more than 2^32 ticks out
        // fires early and `on_interrupt` re-arms it (it leaves OCR1 as is).
        ral::write_reg!(ral::gpt, gpt, OCR[0], at as u32);
        ral::modify_reg!(ral::gpt, gpt, IR, OF1IE: 1);
        if at <= self.now() {
            ral::modify_reg!(ral::gpt, gpt, IR, OF1IE: 0);
            ral::write_reg!(ral::gpt, gpt, SR, OF1: 1);
            alarm.timestamp.set(u64::MAX);
            false
        } else {
            true
        }
    }

    fn trigger_alarm(&self, cs: CriticalSection) {
        let mut next = self.queue.borrow(cs).borrow_mut().next_expiration(self.now());
        while !self.set_alarm(cs, next) {
            next = self.queue.borrow(cs).borrow_mut().next_expiration(self.now());
        }
    }

    fn on_interrupt(&self) {
        let gpt = gpt1();
        let sr = ral::read_reg!(ral::gpt, gpt, SR);
        // Each flag is cleared with its own write-1 so a flag that sets between
        // the read and the write is not lost (the HAL's `clear_elapsed` would
        // write back every flag it read).
        if sr & ral::gpt::SR::OF2::mask != 0 {
            ral::write_reg!(ral::gpt, gpt, SR, OF2: 1);
            self.period.fetch_add(1, Ordering::Relaxed);
        }
        if sr & ral::gpt::SR::ROV::mask != 0 {
            ral::write_reg!(ral::gpt, gpt, SR, ROV: 1);
            self.period.fetch_add(1, Ordering::Relaxed);
        }
        if sr & ral::gpt::SR::OF1::mask != 0 {
            critical_section::with(|cs| {
                ral::write_reg!(ral::gpt, gpt, SR, OF1: 1);
                let due = self.alarm.borrow(cs).timestamp.get();
                if due <= self.now() {
                    self.trigger_alarm(cs);
                }
                // else: an early fire of a far-future alarm; OCR1 still holds
                // its low 32 bits and fires again on the next wrap.
            });
        }
    }

    /// Start GPT1 as the time base.  Called once, before the executor runs.
    fn init(gpt: hal::gpt::Gpt) {
        let mut gpt = gpt;
        // PERCLK (1 MHz on this board), no further division, free-running 32-bit count.
        gpt.set_clock_source(hal::gpt::ClockSource::PeripheralClock);
        gpt.set_divider(1);
        gpt.set_mode(hal::gpt::Mode::FreeRunning);
        gpt.set_reset_on_enable(true);
        gpt.set_wait_mode_enable(true);
        gpt.set_output_compare_count(hal::gpt::OutputCompareRegister::OCR2, HALF_PERIOD);
        gpt.set_output_interrupt_on_compare(hal::gpt::OutputCompareRegister::OCR2, true);
        gpt.set_rollover_interrupt_enable(true);
        gpt.enable();
        // The handle is just a pointer; keep it from ever running a destructor.
        core::mem::forget(gpt);
        // SAFETY: the handler below is the only consumer of GPT1's interrupt.
        unsafe { cortex_m::peripheral::NVIC::unmask(interrupt::GPT1) };
    }
}

#[bsp::rt::interrupt]
fn GPT1() {
    DRIVER.on_interrupt();
}

// --- radio glue -----------------------------------------------------------------------------

use embedded_hal::digital::{ErrorType, OutputPin, StatefulOutputPin};
use osrf_phy_api::Phy;
use osrf_phy_si446x_packet::{Si446xConfig, Si446xPhy};

const TX_MODE: &str = match option_env!("OSRF_TX_MODE") { Some(m) => m, None => "sweep" };
const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() { return false; }
    let mut i = 0;
    while i < a.len() { if a[i] != b[i] { return false; } i += 1; }
    true
}
/// "sweep" (the antenna sweep) runs the 2-GFSK 100 kb/s bench table; "dual_packets" and
/// "dual_sweep" the 4-GFSK DUAL table.
const CONFIG: Si446xConfig = if same(TX_MODE, "sweep") { Si446xConfig::BENCH_470 } else { Si446xConfig::DUAL_470 };
/// 30 MHz crystal on the AS10-M4463D.
const SI4463_XO_HZ: u32 = 30_000_000;
const SPI_HZ: u32 = 4_000_000;
/// The antenna sweep: carrier list, the two PA settings per carrier, frames per setting.
const FREQS_KHZ: [u32; 5] = [430_000, 450_000, 470_000, 490_000, 510_000];
const POWERS_DBM: [i8; 2] = [0, -12];    // the driver's linear dBm->level map: 0 -> level 63, -12 -> level 25 (-20 is level 0 = PA off,
                                          // and level 3 did not reach 2 m; +10 = level 95 pins the receiver at 430 MHz)
const FRAMES: u32 = 8;

/// A blocking `embedded-hal` SPI bus as an `embedded-hal-async` one (the transfer runs
/// synchronously; the executor gets a yield between frames from the phy's own timers).
struct BlockingAsyncSpi<S>(S);
impl<S: embedded_hal::spi::ErrorType> embedded_hal::spi::ErrorType for BlockingAsyncSpi<S> {
    type Error = S::Error;
}
impl<S: embedded_hal::spi::SpiBus> embedded_hal_async::spi::SpiBus for BlockingAsyncSpi<S> {
    async fn read(&mut self, words: &mut [u8]) -> Result<(), S::Error> {
        self.0.read(words)
    }
    async fn write(&mut self, words: &[u8]) -> Result<(), S::Error> {
        self.0.write(words)
    }
    async fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), S::Error> {
        self.0.transfer(read, write)
    }
    async fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), S::Error> {
        self.0.transfer_in_place(words)
    }
    async fn flush(&mut self) -> Result<(), S::Error> {
        self.0.flush()
    }
}

/// nIRQ as an async `Wait`: poll the pad, yield to the executor between looks.
struct PollIrq(hal::gpio::Input);
impl ErrorType for PollIrq {
    type Error = core::convert::Infallible;
}
impl embedded_hal_async::digital::Wait for PollIrq {
    async fn wait_for_high(&mut self) -> Result<(), Self::Error> {
        while !self.0.is_set() {
            yield_now().await;
        }
        Ok(())
    }
    async fn wait_for_low(&mut self) -> Result<(), Self::Error> {
        while self.0.is_set() {
            yield_now().await;
        }
        Ok(())
    }
    async fn wait_for_rising_edge(&mut self) -> Result<(), Self::Error> {
        self.wait_for_low().await?;
        self.wait_for_high().await
    }
    async fn wait_for_falling_edge(&mut self) -> Result<(), Self::Error> {
        self.wait_for_high().await?;
        self.wait_for_low().await
    }
    async fn wait_for_any_edge(&mut self) -> Result<(), Self::Error> {
        if self.0.is_set() {
            self.wait_for_low().await
        } else {
            self.wait_for_high().await
        }
    }
}

/// Pin 13 is SCK on this wiring: the bench loop's LED goes nowhere.
struct NoLed(bool);
impl ErrorType for NoLed {
    type Error = core::convert::Infallible;
}
impl OutputPin for NoLed {
    fn set_low(&mut self) -> Result<(), Self::Error> {
        self.0 = false;
        Ok(())
    }
    fn set_high(&mut self) -> Result<(), Self::Error> {
        self.0 = true;
        Ok(())
    }
}
impl StatefulOutputPin for NoLed {
    fn is_set_high(&mut self) -> Result<bool, Self::Error> {
        Ok(self.0)
    }
    fn is_set_low(&mut self) -> Result<bool, Self::Error> {
        Ok(!self.0)
    }
}

/// The USB CDC logger's engine: poll, yield, repeat.
#[embassy_executor::task]
async fn usb_poll(mut poller: imxrt_log::Poller) {
    loop {
        poller.poll();
        yield_now().await;
    }
}

#[embassy_executor::main(entry = "teensy4_bsp::rt::entry")]
async fn main(spawner: Spawner) {
    let board::Resources {
        mut pins,
        mut gpio2,
        gpt1,
        lpspi4,
        usb,
        ..
    } = board::t41(board::instances());
    let poller = imxrt_log::defmt::usbd(usb, imxrt_log::Interrupts::Disabled)
        .ok()
        .expect("USB logger initialised once");
    GptDriver::init(gpt1);
    spawner.spawn(usb_poll(poller).unwrap());
    Timer::after_secs(2).await; // let the host open the CDC port before the first line
    defmt::info!("OpenStageRF si4463_tx -- Teensy 4.1 LPSPI4 -> AS10-M4463D, Si446x packet phy, BENCH_470");

    hal::iomuxc::lpspi::prepare(&mut pins.p13);
    hal::iomuxc::lpspi::prepare(&mut pins.p11);
    hal::iomuxc::lpspi::prepare(&mut pins.p12);
    let mut spi = hal::lpspi::Lpspi::without_pins(lpspi4);
    spi.disabled(|spi| spi.set_clock_hz(board::LPSPI_FREQUENCY, SPI_HZ));
    let cs = gpio2.output(pins.p10).ok().expect("p10 is a GPIO2 pin");
    cs.set();
    let sdn = gpio2.output(pins.p9).ok().expect("p9 is a GPIO2 pin");
    sdn.set();
    let nirq = PollIrq(gpio2.input(pins.p6).ok().expect("p6 is a GPIO2 pin"));
    let dev = embedded_hal_bus::spi::ExclusiveDevice::new(BlockingAsyncSpi(spi), cs, embassy_time::Delay)
        .ok()
        .expect("CS idle high");
    let mut radio = osrf_radio_si446x::Si446x::new(dev, sdn, nirq, embassy_time::Delay, SI4463_XO_HZ);
    let mut phy = Si446xPhy::new(&mut radio);
    if let Err(e) = phy.configure(&CONFIG).await {
        defmt::error!("radio configure failed: {}", defmt::Debug2Format(&e));
        loop {
            Timer::after_millis(1000).await;
        }
    }
    let part = *phy.radio().part();
    defmt::info!(
        "Si{=u16:x} rev {=u8:#04x} rom {=u8:#04x}; {} Hz, {} sym/s, PA level {}, table {} bytes",
        part.part,
        part.chip_rev,
        part.rom_id,
        CONFIG.setup.frequency_hz,
        CONFIG.setup.symbol_rate,
        CONFIG.setup.tx_power_level,
        CONFIG.setup.table.len()
    );
    if TX_MODE == "table_power" {
        // Sensitivity per modem table: for each table, 5 s (50 frames) per PA level around the
        // knee.  Frame: DE AD BE EF, seq (4), table id, PA level, counter pattern.  The receiver is
        // rebuilt per table (pico2_radio_rx OSRF_RX_TABLE=...), one run of ~170 s per table.
        const TABLES: [(&str, u8, Si446xConfig); 4] = [
            ("dual h=0.25 4-GFSK 498 ksym/s", 1, Si446xConfig::DUAL_470),
            ("h=0.33 4-GFSK 500 ksym/s (data-sheet point)", 2, Si446xConfig { setup: osrf_radio_si446x::Setup::DUAL_470_H33, ..Si446xConfig::BENCH_470 }),
            ("2-GFSK 500 kb/s", 3, Si446xConfig::BENCH_470_500K),
            ("narrow 4-GFSK 330 ksym/s", 4, Si446xConfig::NARROW_470),
        ];
        const LEVELS: [u8; 8] = [32, 16, 12, 8, 6, 4, 3, 2];
        let mut seq: u32 = 0;
        loop {
            for &(name, id, ref cfg) in TABLES.iter() {
                if let Err(e) = phy.configure(cfg).await {
                    defmt::error!("configure {}: {}", name, defmt::Debug2Format(&e));
                    continue;
                }
                defmt::info!("TABLE {}: {}", id, name);
                for &lvl in LEVELS.iter() {
                    if let Err(e) = phy.radio().set_tx_power(lvl).await {
                        defmt::error!("set_tx_power: {}", defmt::Debug2Format(&e));
                    }
                    defmt::info!("SEGMENT: table {} PA level {}, seq from {}", id, lvl, seq);
                    for _ in 0..50 {
                        let slot = phy.next_tx_slot().await;
                        let mut payload = [0u8; 60];
                        payload[..4].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
                        payload[4..8].copy_from_slice(&seq.to_be_bytes());
                        payload[8] = id;
                        payload[9] = lvl;
                        for (i, b) in payload[10..].iter_mut().enumerate() {
                            *b = (i as u8).wrapping_mul(7).wrapping_add(seq as u8);
                        }
                        if let Err(e) = phy.tx(slot.slot, &payload).await {
                            defmt::error!("TX seq {}: {}", seq, defmt::Debug2Format(&e));
                        }
                        seq = seq.wrapping_add(1);
                        Timer::after_millis(100).await;
                    }
                }
            }
        }
    }
    if TX_MODE == "dual_power" {
        // Packet mode on the DUAL table cycling the PA level: 5 s (50 frames) per level, forever.
        // Frame: DE AD BE EF, seq (4), modulation (5), PA level, counter pattern.  With the
        // receiver logging the burst RSSI this gives frame loss / BER against level.
        const LEVELS: [u8; 8] = [127, 63, 32, 16, 8, 4, 2, 1];
        let mut seq: u32 = 0;
        loop {
            for &lvl in LEVELS.iter() {
                if let Err(e) = phy.radio().set_tx_power(lvl).await {
                    defmt::error!("set_tx_power: {}", defmt::Debug2Format(&e));
                }
                defmt::info!("SEGMENT: PA level {}, seq from {}", lvl, seq);
                for _ in 0..50 {
                    let slot = phy.next_tx_slot().await;
                    let mut payload = [0u8; 60];
                    payload[..4].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
                    payload[4..8].copy_from_slice(&seq.to_be_bytes());
                    payload[8] = 5;
                    payload[9] = lvl;
                    for (i, b) in payload[10..].iter_mut().enumerate() {
                        *b = (i as u8).wrapping_mul(7).wrapping_add(seq as u8);
                    }
                    if let Err(e) = phy.tx(slot.slot, &payload).await {
                        defmt::error!("TX seq {}: {}", seq, defmt::Debug2Format(&e));
                    }
                    seq = seq.wrapping_add(1);
                    Timer::after_millis(100).await;
                }
            }
        }
    }
    if TX_MODE == "dual_sweep" {
        // Packet mode on the DUAL table, cycling the TX preamble length and the modulation: 5 s
        // (50 frames) per segment, forever.  Frame: DE AD BE EF, seq (4), modulation (5 = 4-GFSK,
        // 3 = 2-GFSK), preamble bytes, then a counter pattern.  The receiver's diag mode counts
        // preamble / sync / packet events per segment.
        use osrf_radio_si446x::{prop, ModSource, ModType};
        const SEGMENTS: [(ModType, u8); 7] = [
            (ModType::Gfsk4, 8), (ModType::Gfsk4, 16), (ModType::Gfsk4, 32), (ModType::Gfsk4, 64), (ModType::Gfsk4, 128),
            (ModType::Gfsk2, 8), (ModType::Gfsk2, 32),
        ];
        let mut seq: u32 = 0;
        loop {
            for &(mt, pre) in SEGMENTS.iter() {
                let radio = phy.radio();
                if let Err(e) = radio.set_modulation(mt, ModSource::PacketHandler).await {
                    defmt::error!("set_modulation: {}", defmt::Debug2Format(&e));
                }
                if let Err(e) = radio.set_property(prop::PREAMBLE_TX_LENGTH, &[pre]).await {
                    defmt::error!("set preamble length: {}", defmt::Debug2Format(&e));
                }
                defmt::info!("SEGMENT: {} preamble bytes, modulation {} (5 = 4-GFSK, 3 = 2-GFSK), seq from {}", pre, mt as u8, seq);
                for _ in 0..50 {
                    let slot = phy.next_tx_slot().await;
                    let mut payload = [0u8; 60];
                    payload[..4].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
                    payload[4..8].copy_from_slice(&seq.to_be_bytes());
                    payload[8] = mt as u8;
                    payload[9] = pre;
                    for (i, b) in payload[10..].iter_mut().enumerate() {
                        *b = (i as u8).wrapping_mul(7).wrapping_add(seq as u8);
                    }
                    if let Err(e) = phy.tx(slot.slot, &payload).await {
                        defmt::error!("TX seq {}: {}", seq, defmt::Debug2Format(&e));
                    }
                    seq = seq.wrapping_add(1);
                    Timer::after_millis(100).await;
                }
            }
        }
    }
    if TX_MODE == "dual_packets" {
        // 4-GFSK packet mode on the DUAL table: 10 frames/s of 60 bytes (seq + a counter pattern), forever
        let mut seq: u32 = 0;
        loop {
            let slot = phy.next_tx_slot().await;
            let mut payload = [0u8; 60];
            payload[..4].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
            payload[4..8].copy_from_slice(&seq.to_be_bytes());
            for (i, b) in payload[8..].iter_mut().enumerate() {
                *b = (i as u8).wrapping_mul(7).wrapping_add(seq as u8);
            }
            match phy.tx(slot.slot, &payload).await {
                Ok(()) => {
                    if seq % 50 == 0 {
                        defmt::info!("TX seq {} (60 B, 4-GFSK DUAL_470 packet mode)", seq);
                    }
                }
                Err(e) => defmt::error!("TX seq {}: {}", seq, defmt::Debug2Format(&e)),
            }
            seq = seq.wrapping_add(1);
            Timer::after_millis(100).await;
        }
    }
    // Antenna sweep: every frequency in FREQS_KHZ, HI then LO power, FRAMES frames each, 1/s.
    // Frame: DE AD BE EF, frequency index, power (dBm as i8), seq hi, seq lo.
    let mut seq: u16 = 0;
    loop {
        for (fi, &khz) in FREQS_KHZ.iter().enumerate() {
            if let Err(e) = phy.set_frequency_khz(khz).await {
                defmt::error!("set_frequency {} kHz: {}", khz, defmt::Debug2Format(&e));
            }
            for &dbm in POWERS_DBM.iter() {
                if let Err(e) = phy.set_tx_power_dbm(dbm).await {
                    defmt::error!("set_tx_power {} dBm: {}", dbm, defmt::Debug2Format(&e));
                }
                for _ in 0..FRAMES {
                    let slot = phy.next_tx_slot().await;
                    let payload = [0xDE, 0xAD, 0xBE, 0xEF, fi as u8, dbm as u8, (seq >> 8) as u8, seq as u8];
                    match phy.tx(slot.slot, &payload).await {
                        Ok(()) => defmt::info!("TX seq {} @ {} kHz {} dBm", seq, khz, dbm),
                        Err(e) => defmt::error!("TX seq {}: {}", seq, defmt::Debug2Format(&e)),
                    }
                    seq = seq.wrapping_add(1);
                    Timer::after_millis(1000).await;
                }
            }
        }
    }
}
