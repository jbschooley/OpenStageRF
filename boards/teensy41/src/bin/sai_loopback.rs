// SPDX-License-Identifier: AGPL-3.0-or-later
//! L4 of `BRINGUP_PLAN.md`: SAI1 TDM loopback -- the host side of the module
//! slot bus (PLATFORM_PLAN.md D26 / D45c) on the Teensy 4.1, jumpered
//! TX_DATA -> RX_DATA, no codec.
//!
//! # Jumper
//!
//! **pin 7 -> pin 8.**  Nothing else: the receiver is the clock master and the
//! transmitter runs synchronously from it *inside* the block (RM "Synchronous
//! modes": TX configured synchronous, RX asynchronous), so BCLK and FCLK never
//! leave the chip for this test.  They are still driven on the header for a
//! scope: BCLK on **pin 21**, FCLK on **pin 20**, MCLK on **pin 23**.  Pads
//! (from `imxrt-iomuxc`'s SAI1 table, all ALT3): pin 7 = GPIO_B1_01
//! SAI1_TX_DATA00, pin 8 = GPIO_B1_00 SAI1_RX_DATA00, pin 20 = GPIO_AD_B1_10
//! SAI1_RX_SYNC, pin 21 = GPIO_AD_B1_11 SAI1_RX_BCLK, pin 23 = GPIO_AD_B1_09
//! SAI1_MCLK.  The TX_BCLK/TX_SYNC pads (pins 36/37) are not touched.  This is
//! the Teensy Audio Library's SAI1 arrangement (RX master, TX synchronous),
//! which is why the clocks sit on the RX pins.
//!
//! # The frame (the slot contract's host side)
//!
//! D26 fixes the lane at **16 channels at 12.288 MHz BCLK** and forbids
//! clocking a lane to 24.576 MHz, so a frame is 16 slots x 16-bit words at
//! 48 kHz = 256 bits = 12.288 Mb/s (the request's "16 x 32-bit at 12.288 MHz"
//! is 24.576 Mb/s and does not fit; `SLOT_BITS` below is the knob -- 32 gives
//! 16 x 32 at 24.576 MHz BCLK / 49.152 MHz MCLK).  Timing as programmed:
//!
//! - MCLK = 24.576 MHz (512 x fs) from PLL4 = 786.432 MHz / 32; BCLK = MCLK/2.
//! - Frame sync: **active high, one BCLK wide, asserted one BCLK before the
//!   first bit of slot 0** (TCR4/RCR4: FSP=0, FSE=1, SYWD=0, FRSZ=15) -- the
//!   DSP/TDM "mode A" pulse, not I2S's half-frame-wide word clock.
//! - Data MSB first (MF=1), each word left-aligned in the slot (FBT = W0W =
//!   WNW = 15), 16 words per frame.
//! - BCLK polarity: active low (BCP=1): **data changes on the falling edge and
//!   is sampled on the rising edge.**
//! - RX: bit-clock and frame-sync master (RCR2 BCD=1, MSEL=1 = MCLK1, DIV=0
//!   -> MCLK/2; RCR4 FSD=1).  TX: synchronous with RX (TCR2 SYNC=01).
//!
//! # Data
//!
//! Every frame carries, in each slot, `slot << 12 | L` where `L` is a 12-bit
//! Galois LFSR state that advances once per frame (with 32-bit words: `slot <<
//! 24 | L24`).  The receiver reads 16-word frames from the FIFO, finds the slot
//! alignment from the slot field, seeds its own LFSR from slot 0, then compares
//! every following word bit-exact and keeps bit-error counts per slot.
//!
//! Every second it logs frames sent/received, alignment, bit errors per slot,
//! the measured frame rate (RX frames per DWT second; BCLK = 256 x that), FIFO
//! underruns/overruns/sync errors, and PASS/FAIL; the LED toggles on a PASS
//! second.  Everything is polled from the main loop (SAI FIFOs are 32 words:
//! two frames of slack each way), USB logger included.
//!
//! # Verified vs assumed
//!
//! Verified: pad/signal map (imxrt-iomuxc), `imxrt-hal` 0.6 `sai` programs an
//! arbitrary word/frame size (`split(word_size, frame_size, ..)`, TCR4/TCR5 from
//! the config), PLL4 range and `reconfigure` (imxrt-hal `pll4`), the RM SAI
//! chapter's synchronous-mode enable order (TX first, then the RX master) and
//! frame-sync options.  Assumed / unverified until it runs: that the hal's
//! `Mode::Master` + `SyncMode::TxFollowRx` (both BCD/FSD set, TX SYNC=01) is
//! accepted by the RT1060 SAI in synchronous mode as the SDK does it; that the
//! hal's TX `MSEL: 0x11` (masked to 01) is harmless; that the polled loop keeps
//! up (an underrun shows as a TX FIFO error and fails the second); the
//! LFSR tap masks (period only needs to be long).
//!
//! # First run (2026-09-17): SOS blink, nothing logged
//!
//! The board panicked before anything reached the host.  Cause found in the
//! hal: `imxrt_hal::ccm::analog::pll4::frequency()` reads `PLL_AUDIO_DENOM`
//! into its `post_div_select` and then `panic!`s on any denominator that is
//! not 0/1/2 -- this binary called it right after `reconfigure(.., 768, 1000, ..)`.
//! Rev 2 computes PLL4 from the registers itself, carries its own panic
//! handler (logs the panic and the last setup step over USB for 3 s, then
//! the SOS blink) and logs a flushed marker before every setup step.
//!
//! Status: rev 2 builds for `thumbv7em-none-eabihf`; NOT yet run on hardware.

#![no_std]
#![no_main]

use teensy4_bsp as bsp;

use bsp::board;
use bsp::hal;
use bsp::hal::ccm;
use bsp::hal::iomuxc::{consts, sai as sai_pin};
use bsp::hal::pit::Channel;
use bsp::hal::sai::{self, Status};
use bsp::ral;

use core::cell::RefCell;
use core::sync::atomic::{AtomicU8, Ordering};
use critical_section::Mutex;

// --- the frame ---------------------------------------------------------------------------------

/// Bits per slot: 16 = D26's lane (12.288 MHz BCLK); 32 = the 24.576 MHz variant.
const SLOT_BITS: u8 = 16;
const SLOTS: usize = 16;
const SAMPLE_RATE_HZ: u32 = 48_000;
const BCLK_HZ: u32 = SLOTS as u32 * SLOT_BITS as u32 * SAMPLE_RATE_HZ;
/// The SAI's smallest bit-clock divider is 2, so MCLK is twice BCLK.
const BCLK_DIV: u32 = 2;
const MCLK_HZ: u32 = BCLK_HZ * BCLK_DIV;
/// PLL4 = 24 MHz x (32 + 768/1000) = 786.432 MHz: an integer multiple of both MCLKs.
const PLL4_DIV_SELECT: u32 = 32;
const PLL4_NUM: u32 = 768;
const PLL4_DENOM: u32 = 1000;
const PLL4_HZ: u32 = ccm::XTAL_OSCILLATOR_HZ * PLL4_DIV_SELECT + ccm::XTAL_OSCILLATOR_HZ / PLL4_DENOM * PLL4_NUM;
const SAI_ROOT_DIV: u32 = PLL4_HZ / MCLK_HZ;
const SAI_PODF: u32 = 8;
const SAI_PRED: u32 = SAI_ROOT_DIV / SAI_PODF;
const _: () = assert!(SLOT_BITS == 16 || SLOT_BITS == 32);
const _: () = assert!(PLL4_HZ == 786_432_000);
const _: () = assert!(SAI_PRED * SAI_PODF == SAI_ROOT_DIV && SAI_PRED >= 1 && SAI_PRED <= 8);
const _: () = assert!(PLL4_HZ / SAI_PRED / SAI_PODF == MCLK_HZ);

/// Slot index field width and the LFSR that fills the rest of the word.
const SLOT_FIELD_BITS: u8 = if SLOT_BITS == 16 { 4 } else { 8 };
const LFSR_BITS: u8 = SLOT_BITS - SLOT_FIELD_BITS;
const LFSR_MASK: u32 = (1u32 << LFSR_BITS) - 1;
/// Galois taps: x^12+x^11+x^10+x^4+1 (12-bit) / x^24+x^23+x^22+x^17+1 (24-bit).
const LFSR_TAPS: u32 = if LFSR_BITS == 12 { 0xE08 } else { 0xE1_0000 };
const LFSR_SEED: u32 = 0xACE & LFSR_MASK | 1;
const WORD_MASK: u32 = if SLOT_BITS == 32 { u32::MAX } else { (1u32 << SLOT_BITS) - 1 };

fn lfsr_step(l: u32) -> u32 {
    let lsb = l & 1;
    let mut n = l >> 1;
    if lsb != 0 {
        n ^= LFSR_TAPS;
    }
    n & LFSR_MASK
}

fn slot_word(slot: usize, l: u32) -> u32 {
    ((slot as u32) << LFSR_BITS | (l & LFSR_MASK)) & WORD_MASK
}

fn slot_of(word: u32) -> usize {
    ((word & WORD_MASK) >> LFSR_BITS) as usize
}

// --- logging, step markers, panic handler ---------------------------------------------------------

/// The USB logger lives in a static so the panic handler can drain it.
static LOG: Mutex<RefCell<Option<imxrt_log::Poller>>> = Mutex::new(RefCell::new(None));
/// Last setup step reached (index into `STEPS`); the panic handler reports it.
static STEP: AtomicU8 = AtomicU8::new(0);
const STEPS: [&str; 14] = [
    "start",
    "clock gate SAI1 off",
    "PLL4 reconfigure",
    "SAI1 root select/dividers",
    "clock gate SAI1 on",
    "GPR1 SAI1_MCLK_DIR",
    "PLL4 readback",
    "pad mux",
    "hal SAI split/config",
    "SYWD patch",
    "register dump",
    "first FIFO fill",
    "enable TX",
    "enable RX + streaming",
];

fn poll_log() {
    critical_section::with(|cs| {
        if let Ok(mut p) = LOG.borrow(cs).try_borrow_mut() {
            if let Some(p) = p.as_mut() {
                p.poll();
            }
        }
    });
}

/// Poll the USB logger for a while so the frames just logged go out before
/// the next lines are queued (imxrt-log's ring is 1 KB).
fn log_flush() {
    for _ in 0..40_000u32 {
        poll_log();
    }
}

/// Mark and announce a setup step (flushed, so the last marker names the
/// step even if the panic handler cannot deliver its own line).
fn step(n: u8) {
    STEP.store(n, Ordering::Relaxed);
    defmt::info!("step {=u8}: {=str}", n, STEPS[n as usize]);
    log_flush();
}

fn wait_for_host_ms(pit: &mut hal::pit::Pit, ms: u32) {
    pit.set_load_timer_value(Channel::Chan1, board::PERCLK_FREQUENCY / 1_000 * ms);
    pit.enable(Channel::Chan1);
    while !pit.is_elapsed(Channel::Chan1) {
        poll_log();
    }
    pit.clear_elapsed(Channel::Chan1);
    pit.disable(Channel::Chan1);
}

/// Log the panic and the last step over USB, keep polling for ~3 s so it
/// reaches the host, then blink SOS on pin 13 (GPIO2 bit 3) forever, the way
/// teensy4-panic does.  (teensy4-panic is not linked into this binary: two
/// `#[panic_handler]`s cannot coexist.)
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let n = STEP.load(Ordering::Relaxed);
    defmt::error!("PANIC after step {=u8} ({=str}): {}", n, STEPS[(n as usize).min(STEPS.len() - 1)], defmt::Display2Format(info));
    let start = cortex_m::peripheral::DWT::cycle_count();
    // The DWT wraps every 7.16 s at 600 MHz; 3 s fits.
    while cortex_m::peripheral::DWT::cycle_count().wrapping_sub(start) < 3 * board::ARM_FREQUENCY {
        poll_log();
    }
    sos()
}

fn sos() -> ! {
    // SAFETY: the panic path owns the machine; GPIO2 bit 3 is the LED (GPIO_B0_03).
    let gpio2 = unsafe { ral::gpio::GPIO2::instance() };
    ral::modify_reg!(ral::gpio, gpio2, GDIR, |g| g | (1 << 3));
    let unit = board::ARM_FREQUENCY / 8; // ~125 ms
    let blink = |on: u32| {
        ral::write_reg!(ral::gpio, gpio2, DR_SET, 1 << 3);
        cortex_m::asm::delay(on);
        ral::write_reg!(ral::gpio, gpio2, DR_CLEAR, 1 << 3);
        cortex_m::asm::delay(unit);
    };
    loop {
        for _ in 0..3 {
            blink(unit);
        }
        cortex_m::asm::delay(2 * unit);
        for _ in 0..3 {
            blink(3 * unit);
        }
        cortex_m::asm::delay(2 * unit);
        for _ in 0..3 {
            blink(unit);
        }
        cortex_m::asm::delay(6 * unit);
    }
}

/// PLL4 output from its registers (imxrt-hal's `pll4::frequency()` panics on
/// any denominator other than 0..2 because it reads DENOM as the post divider).
fn pll4_hz_from_regs(ccm_analog: &ral::ccm_analog::CCM_ANALOG) -> (u32, u32, u32, u32, u32) {
    let (div_select, post_div_select) = ral::read_reg!(ral::ccm_analog, ccm_analog, PLL_AUDIO, DIV_SELECT, POST_DIV_SELECT);
    let num = ral::read_reg!(ral::ccm_analog, ccm_analog, PLL_AUDIO_NUM);
    let denom = ral::read_reg!(ral::ccm_analog, ccm_analog, PLL_AUDIO_DENOM);
    let base = (ccm::XTAL_OSCILLATOR_HZ as u64 * div_select as u64
        + ccm::XTAL_OSCILLATOR_HZ as u64 * num as u64 / denom.max(1) as u64) as u32;
    // POST_DIV_SELECT: 2 = /1, 1 = /2, 0 = /4 (MISC2 audio dividers assumed 0, as `PostDivider::U1` sets).
    let post = match post_div_select {
        2 => 1,
        1 => 2,
        _ => 4,
    };
    (base / post, div_select, num, denom, post_div_select)
}

// --- receiver state ----------------------------------------------------------------------------

struct RxCheck {
    aligned: bool,
    rotation: usize,
    lfsr: u32,
    frames_compared: u32,
    frames_bad: u32,
    bit_errors: [u32; SLOTS],
    bit_errors_total: u32,
    realigns: u32,
}

impl RxCheck {
    const fn new() -> Self {
        RxCheck {
            aligned: false,
            rotation: 0,
            lfsr: 0,
            frames_compared: 0,
            frames_bad: 0,
            bit_errors: [0; SLOTS],
            bit_errors_total: 0,
            realigns: 0,
        }
    }

    /// Slot rotation if every word's slot field is consistent with one, else None.
    fn rotation(frame: &[u32; SLOTS]) -> Option<usize> {
        let r = slot_of(frame[0]);
        (1..SLOTS).all(|i| slot_of(frame[i]) == (i + r) % SLOTS).then_some(r)
    }

    /// Returns how many extra single words the caller must read to realign
    /// the frame boundary (0 when aligned or undecidable).
    fn on_frame(&mut self, frame: &[u32; SLOTS]) -> usize {
        if !self.aligned {
            match Self::rotation(frame) {
                Some(0) => {
                    self.aligned = true;
                    self.rotation = 0;
                    self.lfsr = frame[0] & LFSR_MASK;
                    0
                }
                Some(r) => {
                    self.rotation = r;
                    // Words are rotated by r: skip (SLOTS - r) words so the next read starts at slot 0.
                    SLOTS - r
                }
                None => 0,
            }
        } else {
            self.lfsr = lfsr_step(self.lfsr);
            let mut bad_slots = 0;
            for (i, w) in frame.iter().enumerate() {
                let diff = (w ^ slot_word(i, self.lfsr)) & WORD_MASK;
                if diff != 0 {
                    bad_slots += 1;
                    let n = diff.count_ones();
                    self.bit_errors[i] = self.bit_errors[i].wrapping_add(n);
                    self.bit_errors_total = self.bit_errors_total.wrapping_add(n);
                }
            }
            self.frames_compared = self.frames_compared.wrapping_add(1);
            if bad_slots != 0 {
                self.frames_bad = self.frames_bad.wrapping_add(1);
            }
            if bad_slots >= SLOTS / 2 {
                // Lost the frame: hunt again.
                self.aligned = false;
                self.realigns = self.realigns.wrapping_add(1);
            }
            0
        }
    }
}

#[bsp::rt::entry]
fn main() -> ! {
    let board::Resources {
        mut pins,
        mut gpio2,
        mut pit,
        usb,
        sai1,
        mut ccm,
        mut ccm_analog,
        iomuxc_gpr,
        ..
    } = board::t41(board::instances());
    let led = board::led(&mut gpio2, pins.p13);
    {
        // SAFETY: single core; only the DWT cycle counter is touched.  First,
        // so the panic handler can time its 3 s of polling.
        let mut cp = unsafe { cortex_m::Peripherals::steal() };
        cp.DCB.enable_trace();
        cp.DWT.enable_cycle_counter();
    }
    let poller = imxrt_log::defmt::usbd(usb, imxrt_log::Interrupts::Disabled)
        .ok()
        .expect("USB logger initialised once");
    critical_section::with(|cs| *LOG.borrow(cs).borrow_mut() = Some(poller));
    pit.set_interrupt_enable(Channel::Chan1, false);
    wait_for_host_ms(&mut pit, 2000);

    defmt::info!(
        "OpenStageRF sai_loopback rev 2 -- Teensy 4.1 SAI1 TDM: {=usize} slots x {=u8} bits @ {=u32} Hz = BCLK {=u32} Hz, MCLK {=u32} Hz; jumper pin 7 (TX_DATA0) -> pin 8 (RX_DATA0); BCLK pin 21, FCLK pin 20, MCLK pin 23",
        SLOTS,
        SLOT_BITS,
        SAMPLE_RATE_HZ,
        BCLK_HZ,
        MCLK_HZ
    );
    log_flush();

    // Clocks: PLL4 -> SAI1 root = MCLK, MCLK driven out of the pad.
    step(1);
    ccm::clock_gate::sai::<1>().set(&mut ccm, ccm::clock_gate::OFF);
    step(2);
    ccm::analog::pll4::reconfigure(&mut ccm_analog, PLL4_DIV_SELECT, PLL4_NUM, PLL4_DENOM, ccm::analog::pll4::PostDivider::U1);
    step(3);
    ccm::sai_clk::set_selection::<1>(&mut ccm, ccm::sai_clk::Selection::Pll4);
    ccm::sai_clk::set_predivider::<1>(&mut ccm, SAI_PRED);
    ccm::sai_clk::set_divider::<1>(&mut ccm, SAI_PODF);
    step(4);
    ccm::clock_gate::sai::<1>().set(&mut ccm, ccm::clock_gate::ON);
    step(5);
    ral::modify_reg!(ral::iomuxc_gpr, iomuxc_gpr, GPR1, SAI1_MCLK_DIR: 1);
    step(6);
    let (pll4_hz, div_select, num, denom, post) = pll4_hz_from_regs(&ccm_analog);
    defmt::info!(
        "clocks: PLL4 {=u32} Hz (expected {=u32}; DIV_SELECT {=u32} NUM {=u32} DENOM {=u32} POST_DIV_SELECT {=u32}), SAI1 root = PLL4 / {=u32} / {=u32} = {=u32} Hz = MCLK, BCLK = MCLK / {=u32} = {=u32} Hz; GPR1 SAI1_MCLK_DIR=1",
        pll4_hz,
        PLL4_HZ,
        div_select,
        num,
        denom,
        post,
        SAI_PRED,
        SAI_PODF,
        pll4_hz / SAI_PRED / SAI_PODF,
        BCLK_DIV,
        pll4_hz / SAI_PRED / SAI_PODF / BCLK_DIV
    );
    log_flush();

    // Pads: ALT3 + daisy, from the iomuxc SAI1 table.
    step(7);
    sai_pin::prepare::<consts::U1, _>(&mut pins.p7); // SAI1_TX_DATA00
    sai_pin::prepare::<consts::U1, _>(&mut pins.p8); // SAI1_RX_DATA00
    sai_pin::prepare::<consts::U1, _>(&mut pins.p20); // SAI1_RX_SYNC
    sai_pin::prepare::<consts::U1, _>(&mut pins.p21); // SAI1_RX_BCLK
    sai_pin::prepare::<consts::U1, _>(&mut pins.p23); // SAI1_MCLK

    // SAI: RX master (generates BCLK/FS from MCLK), TX synchronous; TDM frame.
    step(8);
    let mut cfg = sai::SaiConfig::i2s(sai::bclk_div(BCLK_DIV));
    cfg.mode = sai::Mode::Master;
    cfg.sync_mode = sai::SyncMode::TxFollowRx;
    cfg.mclk_source = sai::MclkSource::Select1; // RCR2 MSEL=1: MCLK1 = the SAI1 root clock
    cfg.byte_order = sai::ByteOrder::MSB;
    cfg.sync_early = true; // FSE=1: frame sync one BCLK before slot 0
    cfg.sync_polarity = sai::ClockPolarity::ActiveHigh; // FSP=0
    cfg.bclk_polarity = sai::ClockPolarity::SampleOnRising; // BCP=1: change on falling, sample on rising
    cfg.tx_fifo_wm = SLOTS as u32; // request when <= 16 words queued: room for a frame
    cfg.rx_fifo_wm = SLOTS as u32 - 1; // request when > 15 words available: a whole frame
    let sai = sai::Sai::without_pins(sai1, 1, 1);
    let (Some(mut tx), Some(mut rx)) = sai.split(SLOT_BITS, SLOTS, sai::Packing::None, &cfg).expect("packing None is always valid") else {
        panic!("SAI split did not return both directions");
    };
    // The hal only offers a word-wide frame sync; the slot contract's pulse is one BCLK.
    step(9);
    // SAFETY: the same register block the driver owns; only SYWD is changed, before enable.
    {
        let regs = unsafe { ral::sai::SAI1::instance() };
        ral::modify_reg!(ral::sai, regs, TCR4, SYWD: 0);
        ral::modify_reg!(ral::sai, regs, RCR4, SYWD: 0);
    }
    step(10);
    let t = tx.reg_dump();
    let r = rx.reg_dump();
    defmt::info!(
        "TX regs: TCSR={=u32:#010x} TCR1={=u32:#010x} TCR2={=u32:#010x} TCR3={=u32:#010x} TCR4={=u32:#010x} TCR5={=u32:#010x}",
        t[0], t[1], t[2], t[3], t[4], t[5]
    );
    log_flush();
    defmt::info!(
        "RX regs: RCSR={=u32:#010x} RCR1={=u32:#010x} RCR2={=u32:#010x} RCR3={=u32:#010x} RCR4={=u32:#010x} RCR5={=u32:#010x}",
        r[0], r[1], r[2], r[3], r[4], r[5]
    );
    log_flush();
    defmt::info!("frame: FS active high, 1 BCLK wide, 1 BCLK early (FSE=1 FSP=0 SYWD=0), FRSZ=15, MSB first, FBT={=u8}, BCP=1 (change on falling / sample on rising), RX BCD=1 FSD=1, TX SYNC=01", SLOT_BITS - 1);
    log_flush();

    // Prime two frames, then enable: TX (synchronous) first, RX (the master) last.
    step(11);
    let mut tx_lfsr = LFSR_SEED;
    let mut frame = [0u32; SLOTS];
    let mut frames_tx: u32 = 0;
    for _ in 0..2 {
        for (i, w) in frame.iter_mut().enumerate() {
            *w = slot_word(i, tx_lfsr);
        }
        tx.write_frame_u32(0, &frame);
        tx_lfsr = lfsr_step(tx_lfsr);
        frames_tx += 1;
    }
    step(12);
    tx.set_enable(true);
    step(13);
    rx.set_enable(true);
    defmt::info!("SAI1 enabled (TX then RX); streaming");
    log_flush();

    let mut check = RxCheck::new();
    let mut rx_frame = [0u32; SLOTS];
    let mut frames_rx: u32 = 0;
    let (mut tx_fifo_errors, mut rx_fifo_errors, mut tx_sync_errors, mut rx_sync_errors) = (0u32, 0u32, 0u32, 0u32);
    let mut prev = (0u32, 0u32, 0u32, 0u32, 0u32, [0u32; SLOTS], 0u32, 0u32, 0u32, 0u32);
    let mut last_cycles = cortex_m::peripheral::DWT::cycle_count();
    let mut second: u32 = 0;
    let mut skip_words = 0usize;
    loop {
        poll_log();

        // Transmit: top the FIFO up a frame at a time while it asks.
        while tx.status().contains(Status::FIFO_REQUEST) {
            for (i, w) in frame.iter_mut().enumerate() {
                *w = slot_word(i, tx_lfsr);
            }
            tx.write_frame_u32(0, &frame);
            tx_lfsr = lfsr_step(tx_lfsr);
            frames_tx = frames_tx.wrapping_add(1);
        }
        // Receive: a whole frame at a time.
        while rx.status().contains(Status::FIFO_REQUEST) {
            if skip_words > 0 {
                let n = skip_words.min(SLOTS);
                rx.read_frame_u32(0, &mut rx_frame[..n]);
                skip_words -= n;
                continue;
            }
            rx.read_frame_u32(0, &mut rx_frame);
            frames_rx = frames_rx.wrapping_add(1);
            skip_words = check.on_frame(&rx_frame);
        }
        // Errors.
        let ts = tx.status();
        if ts.intersects(Status::FIFO_ERROR | Status::SYNC_ERROR) {
            if ts.contains(Status::FIFO_ERROR) {
                tx_fifo_errors = tx_fifo_errors.wrapping_add(1);
            }
            if ts.contains(Status::SYNC_ERROR) {
                tx_sync_errors = tx_sync_errors.wrapping_add(1);
            }
            tx.clear_status(Status::FIFO_ERROR | Status::SYNC_ERROR);
        }
        let rs = rx.status();
        if rs.intersects(Status::FIFO_ERROR | Status::SYNC_ERROR) {
            if rs.contains(Status::FIFO_ERROR) {
                rx_fifo_errors = rx_fifo_errors.wrapping_add(1);
            }
            if rs.contains(Status::SYNC_ERROR) {
                rx_sync_errors = rx_sync_errors.wrapping_add(1);
            }
            rx.clear_status(Status::FIFO_ERROR | Status::SYNC_ERROR);
        }

        // Once a second (by the DWT).
        let cycles = cortex_m::peripheral::DWT::cycle_count();
        let d_cycles = cycles.wrapping_sub(last_cycles);
        if d_cycles < board::ARM_FREQUENCY {
            continue;
        }
        last_cycles = cycles;
        second += 1;
        let d_tx = frames_tx.wrapping_sub(prev.0);
        let d_rx = frames_rx.wrapping_sub(prev.1);
        let d_cmp = check.frames_compared.wrapping_sub(prev.2);
        let d_bad = check.frames_bad.wrapping_sub(prev.3);
        let d_err = check.bit_errors_total.wrapping_sub(prev.4);
        let mut d_slot = [0u32; SLOTS];
        for (i, d) in d_slot.iter_mut().enumerate() {
            *d = check.bit_errors[i].wrapping_sub(prev.5[i]);
        }
        let d_txf = tx_fifo_errors.wrapping_sub(prev.6);
        let d_rxf = rx_fifo_errors.wrapping_sub(prev.7);
        let d_sync = tx_sync_errors.wrapping_add(rx_sync_errors).wrapping_sub(prev.8);
        let d_realign = check.realigns.wrapping_sub(prev.9);
        prev = (frames_tx, frames_rx, check.frames_compared, check.frames_bad, check.bit_errors_total, check.bit_errors, tx_fifo_errors, rx_fifo_errors, tx_sync_errors.wrapping_add(rx_sync_errors), check.realigns);
        // Frames per second by the DWT; BCLK follows from the frame length.
        let rate = (d_rx as u64 * board::ARM_FREQUENCY as u64 / d_cycles as u64) as u32;
        let bclk = rate * SLOTS as u32 * SLOT_BITS as u32;
        let rate_ok = rate.abs_diff(SAMPLE_RATE_HZ) * 100 <= SAMPLE_RATE_HZ;
        let pass = check.aligned && d_cmp > 0 && d_err == 0 && d_txf == 0 && d_rxf == 0 && d_sync == 0 && d_realign == 0 && rate_ok;
        defmt::info!(
            "sai 1s #{=u32}: sent={=u32} rcvd={=u32} compared={=u32} bad_frames={=u32} bit_errors={=u32} | aligned={=bool} rot={=usize} realigns={=u32} | rate={=u32} frames/s -> BCLK {=u32} Hz | tx_fifo_err={=u32} rx_fifo_err={=u32} sync_err={=u32}",
            second, d_tx, d_rx, d_cmp, d_bad, d_err, check.aligned, check.rotation, d_realign, rate, bclk, d_txf, d_rxf, d_sync
        );
        if d_err != 0 {
            defmt::info!("sai bit errors per slot: {=[?; 16]}", d_slot);
        }
        if pass {
            defmt::info!("PASS: {=u32} frames bit-exact at {=u32} frames/s", d_cmp, rate);
            led.toggle();
        } else if !check.aligned {
            defmt::warn!("FAIL: not slot-aligned (rcvd={=u32} frames, rot={=usize}) -- is pin 7 jumpered to pin 8?", d_rx, check.rotation);
            led.clear();
        } else {
            defmt::warn!("FAIL: errors={=u32} realigns={=u32} tx_fifo_err={=u32} rx_fifo_err={=u32} sync_err={=u32} rate_ok={=bool}", d_err, d_realign, d_txf, d_rxf, d_sync, rate_ok);
            led.clear();
        }
    }
}
