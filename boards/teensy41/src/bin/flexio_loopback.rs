// SPDX-License-Identifier: AGPL-3.0-or-later
//! L3 of `BRINGUP_PLAN.md`: the pack link's direct-mode bit port on **FlexIO1**,
//! looped back through jumpers, no radio -- the `pico2_stream_loop` equivalent.
//!
//! A transmit shifter drives DATA on a DCLK, a receive shifter samples DATA on
//! DCLK, exactly the two halves `boards/pico2/src/direct.rs` builds from PIO
//! (32-bit words, MSB first; DATA changes after the falling edge of DCLK and
//! is sampled on the rising edge).  A 31-bit maximal LFSR streams continuously;
//! the receiver locks onto it from any bit alignment and compares bit-exact.
//! Every second the USB log gets bits sent / received / in error, the bit rate
//! measured against the DWT cycle counter, the diagnostics below, and a
//! PASS/FAIL line.
//!
//! # Jumper these four Teensy 4.1 pins
//!
//! | signal  | Teensy pin | pad         | FlexIO1 line |
//! |---------|------------|-------------|--------------|
//! | TX_DATA | **2**      | GPIO_EMC_04 | FXIO1_D04    |
//! | TX_DCLK | **3**      | GPIO_EMC_05 | FXIO1_D05    |
//! | RX_DATA | **4**      | GPIO_EMC_06 | FXIO1_D06    |
//! | RX_DCLK | **5**      | GPIO_EMC_08 | FXIO1_D08    |
//!
//! **pin 2 -> pin 4** (data) and **pin 3 -> pin 5** (clock).  The mapping is
//! `imxrt-iomuxc`'s FlexIO1 table (ALT4 on GPIO_EMC_00..11 = D00..D11) and
//! `teensy4-pins`' pad-per-pin table; the `const` assertions below tie the
//! `PINSEL` values to those crate tables.  Pin 33 (GPIO_EMC_07 = D07) is the
//! only other FlexIO1 line on a Teensy 4.1 header (D12..D15 are on the bottom
//! QSPI pads 49/50/52/54).
//!
//! # First run (2026-09-17, owner's bench, the free-running transmitter)
//!
//! Bit count and rate exact (sent == received to a word, 999,985-1,000,017 b/s),
//! no under/overruns, but ~1.4 % of bits wrong in bursts: lock lost ~950 times
//! a second, ~4 mismatching words per loss with ~4 wrong bits each, then ~27
//! clean words.  Two hypotheses, and the diagnostics that separate them:
//!
//! 1. **A slipped bit at the free-running transmitter's word reload**
//!    (the "load on first shift after compare" alignment).  Would show as:
//!    relock offsets of +/-1 bit (`relock offset` histogram, not the `0` bucket),
//!    error positions piling up at the word boundary (`errpos` bins 0/31), and
//!    0->1 vs 1->0 errors about equal.  Against it: a slip changes the number
//!    of DCLK edges per word, and the counts say there are exactly 32.
//! 2. **RX sampling on a marginal edge / crosstalk from the DCLK jumper onto
//!    the DATA jumper** (fast-slew, strong-drive pads on a breadboard; the
//!    sample is taken on the very edge that couples).  Would show as: relock
//!    offset always `0` (a burst, no phase change), error positions spread
//!    over all 32 bins, and errors mostly in one direction (0->1 if the rising
//!    DCLK edge couples in).
//!
//! What changed for the second run: the transmitter is now **pin-clocked**
//! (see below) and cannot slip; the RX sampling edge and the TX clocking are
//! compile-time consts to flip; output pads use slow slew / lower drive.
//!
//! # How the FlexIO is programmed (`TX_CLOCKING = PinClocked`, the default)
//!
//! Register values follow the RT1170 RM's FlexIO chapter (same IP as the
//! RT1060).  Timer 2 generates DCLK on pin 3 as a free-running 1 MHz square
//! wave (16-bit counter on the FlexIO clock, output on the pin, idle low).
//! The **transmit** shifter 0 is the RM's SPI-slave transmitter: timer 0 is a
//! 16-bit counter that decrements on *both edges of the DCLK pin* (D05, read
//! back through the pad, SION) and reloads every 64 edges; the shifter loads on
//! that compare and shifts on the falling edge.  This is also how the product
//! will run: in Si4463 direct-TX the *chip* supplies TX_DATA_CLK, so the port
//! is a slave to a pin clock in both directions.  The **receive** shifter 1 is
//! the RM's SPI-slave receiver: timer 1 counts both edges of RX_DCLK (D08, via
//! the jumper), stores every 64 edges, and the shifter samples on the rising
//! edge.  Both counters see the first rising edge of DCLK as edge 1, so both
//! reload on edge 64 (a falling edge): the transmitter puts the next word's
//! MSB out on the same falling edge it would otherwise have shifted on, and
//! the receiver stores on an edge it does not sample on -- words are 32 DCLK
//! periods by construction and TX/RX word boundaries coincide.  Words go in
//! through `SHIFTBUFBIS` (bit-swapped alias) and come out of it, which makes
//! the shifters MSB-first.  The FlexIO1 root clock is pll3_sw_clk / 8 =
//! 60 MHz (the BSP leaves it unset); the loopback runs at 1.000 Mb/s, the
//! nearest even divisor to the link's 996 kb/s.
//!
//! `TX_CLOCKING = FreeRunning` keeps the first run's transmitter (I2S-master
//! table: dual 8-bit baud timer never disabled, shifter loads on the first
//! shift after each compare, inverted DCLK pin) for A/B comparison.
//!
//! Both shifters are serviced from the `FLEXIO1` interrupt (refill / drain one
//! word every 32 us); the handler waits for the serviced flags to drop before
//! returning so the level interrupt cannot re-enter on a stale flag.  The main
//! loop only polls the USB logger and prints.
//!
//! LED (pin 13): toggles once a second while the last second PASSED; stays
//! off while it FAILED (or before lock).
//!
//! Status: builds for `thumbv7em-none-eabihf`; the second configuration has
//! NOT run on hardware.

#![no_std]
#![no_main]

use core::cell::RefCell;

use teensy4_bsp as bsp;
use teensy4_panic as _;

use bsp::board;
use bsp::hal;
use bsp::hal::iomuxc::{self, flexio as fxio_pin};
use bsp::hal::pit::Channel;
use bsp::interrupt;
use bsp::ral;

use critical_section::Mutex;

// --- knobs to flip on the bench ---------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum TxClocking {
    /// Timer 2 generates DCLK; the transmit shifter is clocked *from the pin*
    /// by an edge-counting timer (cannot slip; the product's shape).
    PinClocked,
    /// The first run's transmitter: a free-running baud timer that also drives
    /// DCLK, shifter reloaded at the timer compare.
    FreeRunning,
}
const TX_CLOCKING: TxClocking = TxClocking::PinClocked;

/// Receive shifter samples DATA on the rising (true) or falling (false) edge of RX_DCLK.
const RX_SAMPLE_ON_RISING: bool = true;
/// Slow-slew, lower-drive output pads (true) or the first run's fast/strong ones (false).
const OUTPUT_PADS_SLOW: bool = true;

// --- pins ----------------------------------------------------------------------------------

/// FXIO1_D04 = GPIO_EMC_04 = Teensy pin 2.
const TX_DATA_LINE: u32 = 4;
/// FXIO1_D05 = GPIO_EMC_05 = Teensy pin 3.
const TX_DCLK_LINE: u32 = 5;
/// FXIO1_D06 = GPIO_EMC_06 = Teensy pin 4.
const RX_DATA_LINE: u32 = 6;
/// FXIO1_D08 = GPIO_EMC_08 = Teensy pin 5.
const RX_DCLK_LINE: u32 = 8;

const _: () = assert!(<bsp::pins::t41::P2 as fxio_pin::Pin<1>>::OFFSET as u32 == TX_DATA_LINE);
const _: () = assert!(<bsp::pins::t41::P3 as fxio_pin::Pin<1>>::OFFSET as u32 == TX_DCLK_LINE);
const _: () = assert!(<bsp::pins::t41::P4 as fxio_pin::Pin<1>>::OFFSET as u32 == RX_DATA_LINE);
const _: () = assert!(<bsp::pins::t41::P5 as fxio_pin::Pin<1>>::OFFSET as u32 == RX_DCLK_LINE);

const TX_SHIFTER: usize = 0;
const TX_TIMER: usize = 0;
const RX_SHIFTER: usize = 1;
const RX_TIMER: usize = 1;
/// DCLK generator (`PinClocked` only).
const CLK_TIMER: usize = 2;

// --- clocks and rate -------------------------------------------------------------------------

/// FlexIO1 root: pll3_sw_clk (480 MHz) / PRED / PODF.
const FLEXIO_PRED: u32 = 2;
const FLEXIO_PODF: u32 = 4;
const FLEXIO_CLK_HZ: u32 = hal::ccm::analog::pll3::FREQUENCY / FLEXIO_PRED / FLEXIO_PODF;
/// The link's on-air rate: what the loopback aims for.
const LINK_BIT_RATE: u32 = osrf_stream::DUAL_994K.air_bits_per_second();
/// Baud divider is `2 * (CMP + 1)`: pick the nearest even divisor.
const BAUD_DIV_HALF: u32 = (FLEXIO_CLK_HZ / LINK_BIT_RATE + 1) / 2;
/// The rate the DCLK generator actually runs at.
const TX_BIT_RATE: u32 = FLEXIO_CLK_HZ / (2 * BAUD_DIV_HALF);
const _: () = assert!(BAUD_DIV_HALF >= 1 && BAUD_DIV_HALF <= 256);
/// The pin-input synchronisers need the FlexIO clock well above DCLK (the
/// RM's SPI-slave note: at most FlexIO clock / 6).
const _: () = assert!(FLEXIO_CLK_HZ >= 6 * TX_BIT_RATE);

const BITS_PER_WORD: u32 = 32;

// --- FlexIO register values (RT1170 RM ch. 67 field layout; same as imxrt-ral's) --------------

mod regs {
    use super::*;
    use ral::flexio::{SHIFTCFG, SHIFTCTL, TIMCFG, TIMCMP, TIMCTL};

    const fn shiftctl(timsel: u32, timpol: u32, pincfg: u32, pinsel: u32, pinpol: u32, smod: u32) -> u32 {
        timsel << SHIFTCTL::TIMSEL::offset
            | timpol << SHIFTCTL::TIMPOL::offset
            | pincfg << SHIFTCTL::PINCFG::offset
            | pinsel << SHIFTCTL::PINSEL::offset
            | pinpol << SHIFTCTL::PINPOL::offset
            | smod << SHIFTCTL::SMOD::offset
    }
    const fn timctl(trgsel: u32, trgpol: u32, trgsrc: u32, pincfg: u32, pinsel: u32, pinpol: u32, timod: u32) -> u32 {
        trgsel << TIMCTL::TRGSEL::offset
            | trgpol << TIMCTL::TRGPOL::offset
            | trgsrc << TIMCTL::TRGSRC::offset
            | pincfg << TIMCTL::PINCFG::offset
            | pinsel << TIMCTL::PINSEL::offset
            | pinpol << TIMCTL::PINPOL::offset
            | timod << TIMCTL::TIMOD::offset
    }
    const fn timcfg(timout: u32, timdec: u32, timrst: u32, timdis: u32, timena: u32, tstop: u32, tstart: u32) -> u32 {
        timout << TIMCFG::TIMOUT::offset
            | timdec << TIMCFG::TIMDEC::offset
            | timrst << TIMCFG::TIMRST::offset
            | timdis << TIMCFG::TIMDIS::offset
            | timena << TIMCFG::TIMENA::offset
            | tstop << TIMCFG::TSTOP::offset
            | tstart << TIMCFG::TSTART::offset
    }

    // Shifter modes / pin configs / timer modes (RM 67.6.1.15, .21).
    const SMOD_RECEIVE: u32 = 1;
    const SMOD_TRANSMIT: u32 = 2;
    const PIN_INPUT: u32 = 0;
    const PIN_OUTPUT: u32 = 3;
    const TIMOD_BAUD8: u32 = 1;
    const TIMOD_COUNTER16: u32 = 3;
    // TIMDEC: 0 = FlexIO clock, 2 = pin input both edges (shift clock = pin).
    const TIMDEC_CLOCK: u32 = 0;
    const TIMDEC_PIN_BOTH: u32 = 2;
    // TIMENA: 0 = always, 2 = trigger high.  TIMDIS: 0 = never.
    const TIMENA_ALWAYS: u32 = 0;
    const TIMENA_TRIGGER_HIGH: u32 = 2;
    const TIMDIS_NEVER: u32 = 0;
    // TIMOUT: 0 = output one when enabled, 1 = output zero when enabled.
    const TIMOUT_ONE: u32 = 0;
    const TIMOUT_ZERO: u32 = 1;
    /// Two edges per bit.
    const EDGES_PER_WORD_M1: u32 = 2 * BITS_PER_WORD - 1;

    // ----- PinClocked -----

    /// DCLK generator: 16-bit counter on the FlexIO clock toggling its output
    /// every BAUD_DIV_HALF clocks, output on TX_DCLK, low until enabled and
    /// starting low, always enabled, never reset/disabled.
    pub const CLK_TIMCTL: u32 = timctl(0, 0, 0, PIN_OUTPUT, TX_DCLK_LINE, 0, TIMOD_COUNTER16);
    pub const CLK_TIMCFG: u32 = timcfg(TIMOUT_ZERO, TIMDEC_CLOCK, 0, TIMDIS_NEVER, TIMENA_ALWAYS, 0, 0);
    pub const CLK_TIMCMP: u32 = (BAUD_DIV_HALF - 1) << TIMCMP::CMP::offset;

    /// Transmit (SPI-slave table): shifter 0 on timer 0, shift on the falling
    /// edge of the shift clock (= the DCLK pin), output on TX_DATA; no start/stop
    /// bit, load on timer enable and on every compare.
    pub const PC_TX_SHIFTCTL: u32 =
        shiftctl(TX_TIMER as u32, 1, PIN_OUTPUT, TX_DATA_LINE, 0, SMOD_TRANSMIT);
    pub const PC_TX_SHIFTCFG: u32 = 0;
    /// Timer 0: 16-bit counter decrementing on both edges of the TX_DCLK pin
    /// (read back through the pad), reload every 64 edges, always enabled.
    pub const PC_TX_TIMCTL: u32 = timctl(0, 0, 0, PIN_INPUT, TX_DCLK_LINE, 0, TIMOD_COUNTER16);
    pub const PC_TX_TIMCFG: u32 = timcfg(TIMOUT_ZERO, TIMDEC_PIN_BOTH, 0, TIMDIS_NEVER, TIMENA_ALWAYS, 0, 0);
    pub const PC_TX_TIMCMP: u32 = EDGES_PER_WORD_M1 << TIMCMP::CMP::offset;

    // ----- FreeRunning (the first run's transmitter, I2S-master table) -----

    /// Shifter 0 on timer 0, shift on the timer output's rising edge (= the
    /// inverted DCLK pin's falling edge), output on TX_DATA, load on first shift.
    pub const FR_TX_SHIFTCTL: u32 =
        shiftctl(TX_TIMER as u32, 0, PIN_OUTPUT, TX_DATA_LINE, 0, SMOD_TRANSMIT);
    pub const FR_TX_SHIFTCFG: u32 = 1 << SHIFTCFG::SSTART::offset;
    /// Dual 8-bit baud timer: trigger = shifter 0 flag inverted (starts on the
    /// first SHIFTBUF write), DCLK output inverted on TX_DCLK, never disabled,
    /// timer start bit.
    pub const FR_TX_TIMCTL: u32 = timctl(
        4 * TX_SHIFTER as u32 + 1,
        1,
        1,
        PIN_OUTPUT,
        TX_DCLK_LINE,
        1,
        TIMOD_BAUD8,
    );
    pub const FR_TX_TIMCFG: u32 =
        timcfg(TIMOUT_ONE, TIMDEC_CLOCK, 0, TIMDIS_NEVER, TIMENA_TRIGGER_HIGH, 0, 1);
    pub const FR_TX_TIMCMP: u32 = (EDGES_PER_WORD_M1 << 8 | (BAUD_DIV_HALF - 1)) << TIMCMP::CMP::offset;

    // ----- Receive (SPI-slave table), both modes -----

    /// Shifter 1 on timer 1, sample on the rising (TIMPOL=0) or falling
    /// (TIMPOL=1) edge of the shift clock (= the RX_DCLK pin), input on RX_DATA.
    pub const RX_SHIFTCTL: u32 = shiftctl(
        RX_TIMER as u32,
        if RX_SAMPLE_ON_RISING { 0 } else { 1 },
        PIN_INPUT,
        RX_DATA_LINE,
        0,
        SMOD_RECEIVE,
    );
    pub const RX_SHIFTCFG: u32 = 0;
    /// Timer 1: 16-bit counter on both edges of RX_DCLK, store every 64 edges,
    /// always enabled.
    pub const RX_TIMCTL: u32 = timctl(0, 0, 0, PIN_INPUT, RX_DCLK_LINE, 0, TIMOD_COUNTER16);
    pub const RX_TIMCFG: u32 = timcfg(TIMOUT_ZERO, TIMDEC_PIN_BOTH, 0, TIMDIS_NEVER, TIMENA_ALWAYS, 0, 0);
    pub const RX_TIMCMP: u32 = EDGES_PER_WORD_M1 << TIMCMP::CMP::offset;
}

// --- the pattern ------------------------------------------------------------------------------

/// 31-bit maximal-length Fibonacci LFSR (x^31 + x^28 + 1; period 2^31 - 1,
/// checked on the host), kept as a 32-bit history of the bits emitted with the
/// newest in bit 0.  Every 32-bit window of the stream equals the history at
/// that point, so the receiver seeds itself from any received word and
/// predicts the next one regardless of word alignment.
#[derive(Clone, Copy)]
struct Lfsr {
    h: u32,
}

impl Lfsr {
    const STATE_MASK: u32 = 0x7FFF_FFFF;
    const SEED: u32 = 0xACE1_2357;

    fn step(&mut self) {
        let nb = ((self.h >> 30) ^ (self.h >> 27)) & 1;
        self.h = (self.h << 1) | nb;
    }

    /// One bit back: the previous 31-bit state is the newest 31 bits shifted down.
    fn step_back(&mut self) {
        self.h >>= 1;
    }

    fn next_word(&mut self) -> u32 {
        for _ in 0..BITS_PER_WORD {
            self.step();
        }
        self.h
    }

    fn state(&self) -> u32 {
        self.h & Self::STATE_MASK
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sync {
    /// Waiting for a usable word to seed from.
    Hunting,
    /// Seeded; the next word confirms or reseeds.
    Candidate,
    Locked,
}

/// A first-mismatch capture: what was expected, what arrived, how many words
/// into the lock it happened.
#[derive(Clone, Copy)]
struct FirstError {
    expected: u32,
    received: u32,
    words_in_lock: u32,
}

/// Words-in-lock buckets at each unlock: <4, <8, <16, <32, <64, <128, <256, >=256.
const RUN_BUCKETS: usize = 8;
/// Relock phase offset buckets: 0, +1, -1, +32, -32, other positive, other negative, not found within +/-64.
const OFFSET_BUCKETS: usize = 8;
const OFFSET_SEARCH_BITS: i32 = 64;
const FIRST_ERROR_SLOTS: usize = 4;

/// Everything the interrupt handler touches; snapshotted by the main loop.
#[derive(Clone, Copy)]
struct State {
    tx: Lfsr,
    rx: Lfsr,
    /// The generator as of the last lock, stepped one word per received word
    /// through any loss of lock: on relock, its phase vs the new seed says
    /// whether bits slipped (offset != 0) or a burst of errors passed (0).
    pred: Lfsr,
    pred_valid: bool,
    sync: Sync,
    /// Consecutive mismatching words while locked.
    bad_run: u32,
    /// Words compared since the current lock began.
    words_in_lock: u32,
    tx_words: u32,
    rx_words: u32,
    /// Words compared while locked.
    cmp_words: u32,
    bad_words: u32,
    bit_errors: u32,
    /// Bit errors by direction (expected 0 received 1, and the reverse).
    err_0to1: u32,
    err_1to0: u32,
    /// Bit errors by position in the received word, 0 = first bit on the wire (MSB).
    err_pos: [u32; 32],
    run_hist: [u32; RUN_BUCKETS],
    offset_hist: [u32; OFFSET_BUCKETS],
    first_errors: [Option<FirstError>; FIRST_ERROR_SLOTS],
    /// The first mismatch of the current lock has been captured (or the slots were full).
    first_error_seen: bool,
    locks: u32,
    unlocks: u32,
    underruns: u32,
    overruns: u32,
    irqs: u32,
    /// Handler entries with neither status flag set.
    idle_irqs: u32,
    /// Times a serviced flag did not drop within the wait after servicing.
    flag_stuck: u32,
}

impl State {
    const fn new() -> Self {
        State {
            tx: Lfsr { h: Lfsr::SEED },
            rx: Lfsr { h: 0 },
            pred: Lfsr { h: 0 },
            pred_valid: false,
            sync: Sync::Hunting,
            bad_run: 0,
            words_in_lock: 0,
            tx_words: 0,
            rx_words: 0,
            cmp_words: 0,
            bad_words: 0,
            bit_errors: 0,
            err_0to1: 0,
            err_1to0: 0,
            err_pos: [0; 32],
            run_hist: [0; RUN_BUCKETS],
            offset_hist: [0; OFFSET_BUCKETS],
            first_errors: [None; FIRST_ERROR_SLOTS],
            first_error_seen: false,
            locks: 0,
            unlocks: 0,
            underruns: 0,
            overruns: 0,
            irqs: 0,
            idle_irqs: 0,
            flag_stuck: 0,
        }
    }

    /// Mismatching words in a row before the lock is declared lost.
    const UNLOCK_AFTER: u32 = 4;

    fn on_rx_word(&mut self, w: u32) {
        self.rx_words = self.rx_words.wrapping_add(1);
        if self.pred_valid && self.sync != Sync::Locked {
            // Keep the old phase running through the outage.
            self.pred.next_word();
        }
        match self.sync {
            Sync::Hunting => {
                if w & Lfsr::STATE_MASK != 0 {
                    self.rx.h = w;
                    self.sync = Sync::Candidate;
                }
            }
            Sync::Candidate => {
                if self.rx.next_word() == w {
                    self.on_lock();
                } else if w & Lfsr::STATE_MASK != 0 {
                    self.rx.h = w;
                } else {
                    self.sync = Sync::Hunting;
                }
            }
            Sync::Locked => {
                let expected = self.rx.next_word();
                let diff = expected ^ w;
                self.cmp_words = self.cmp_words.wrapping_add(1);
                self.words_in_lock = self.words_in_lock.wrapping_add(1);
                if diff == 0 {
                    self.bad_run = 0;
                } else {
                    self.on_bad_word(expected, w, diff);
                }
            }
        }
    }

    fn on_lock(&mut self) {
        self.sync = Sync::Locked;
        self.bad_run = 0;
        self.words_in_lock = 0;
        self.first_error_seen = false;
        self.locks = self.locks.wrapping_add(1);
        if self.pred_valid {
            let bucket = match self.phase_offset() {
                Some(0) => 0,
                Some(1) => 1,
                Some(-1) => 2,
                Some(32) => 3,
                Some(-32) => 4,
                Some(k) if k > 0 => 5,
                Some(_) => 6,
                None => 7,
            };
            self.offset_hist[bucket] = self.offset_hist[bucket].wrapping_add(1);
        }
        self.pred = self.rx;
        self.pred_valid = true;
    }

    /// Bits the new lock's phase is ahead (+) or behind (-) of the old one,
    /// searched over +/-`OFFSET_SEARCH_BITS`.
    fn phase_offset(&self) -> Option<i32> {
        let target = self.rx.state();
        let mut fwd = self.pred;
        let mut back = self.pred;
        for k in 0..=OFFSET_SEARCH_BITS {
            if fwd.state() == target {
                return Some(k);
            }
            if k > 0 && back.state() == target {
                return Some(-k);
            }
            fwd.step();
            back.step_back();
        }
        None
    }

    fn on_bad_word(&mut self, expected: u32, received: u32, diff: u32) {
        self.bit_errors = self.bit_errors.wrapping_add(diff.count_ones());
        self.bad_words = self.bad_words.wrapping_add(1);
        self.err_0to1 = self.err_0to1.wrapping_add((diff & received).count_ones());
        self.err_1to0 = self.err_1to0.wrapping_add((diff & expected).count_ones());
        let mut d = diff;
        while d != 0 {
            let bit = d.trailing_zeros();
            // bit 31 is the first bit on the wire.
            let pos = (31 - bit) as usize;
            self.err_pos[pos] = self.err_pos[pos].wrapping_add(1);
            d &= d - 1;
        }
        if !self.first_error_seen {
            self.first_error_seen = true;
            if let Some(slot) = self.first_errors.iter_mut().find(|s| s.is_none()) {
                *slot = Some(FirstError {
                    expected,
                    received,
                    words_in_lock: self.words_in_lock,
                });
            }
        }
        self.bad_run += 1;
        if self.bad_run >= Self::UNLOCK_AFTER {
            self.sync = Sync::Hunting;
            self.unlocks = self.unlocks.wrapping_add(1);
            let n = self.words_in_lock;
            let bucket = if n < 4 {
                0
            } else if n < 8 {
                1
            } else if n < 16 {
                2
            } else if n < 32 {
                3
            } else if n < 64 {
                4
            } else if n < 128 {
                5
            } else if n < 256 {
                6
            } else {
                7
            };
            self.run_hist[bucket] = self.run_hist[bucket].wrapping_add(1);
        }
    }
}

static STATE: Mutex<RefCell<State>> = Mutex::new(RefCell::new(State::new()));

/// FlexIO1's register block for the handler.  `main` consumed the BSP's
/// instance to configure the block; after that only this handler touches it.
fn flexio1() -> ral::flexio::FLEXIO1 {
    // SAFETY: a pointer to FlexIO1's registers, used only from the ISR after set-up.
    unsafe { ral::flexio::FLEXIO1::instance() }
}

#[bsp::rt::interrupt]
fn FLEXIO1() {
    let f = flexio1();
    critical_section::with(|cs| {
        let mut s = STATE.borrow(cs).borrow_mut();
        s.irqs = s.irqs.wrapping_add(1);
        let err = ral::read_reg!(ral::flexio, f, SHIFTERR);
        if err != 0 {
            ral::write_reg!(ral::flexio, f, SHIFTERR, err);
            if err & (1 << TX_SHIFTER) != 0 {
                s.underruns = s.underruns.wrapping_add(1);
            }
            if err & (1 << RX_SHIFTER) != 0 {
                s.overruns = s.overruns.wrapping_add(1);
            }
        }
        let stat = ral::read_reg!(ral::flexio, f, SHIFTSTAT);
        let mut serviced: u32 = 0;
        if stat & (1 << RX_SHIFTER) != 0 {
            // Bit-swapped alias: first bit on the wire lands in bit 31.  The read clears the flag.
            let w = ral::read_reg!(ral::flexio, f, SHIFTBUFBIS[RX_SHIFTER]);
            s.on_rx_word(w);
            serviced |= 1 << RX_SHIFTER;
        }
        if stat & (1 << TX_SHIFTER) != 0 {
            // The shifter took the previous word; queue the next.  Bit 31 goes first.  The write clears the flag.
            let w = s.tx.next_word();
            ral::write_reg!(ral::flexio, f, SHIFTBUFBIS[TX_SHIFTER], w);
            s.tx_words = s.tx_words.wrapping_add(1);
            serviced |= 1 << TX_SHIFTER;
        }
        if serviced == 0 {
            s.idle_irqs = s.idle_irqs.wrapping_add(1);
        } else {
            // The flag clears a few FlexIO clocks after the access; wait for it so
            // the level-sensitive interrupt is not re-entered on the stale flag
            // (which would double-service a shifter).
            let mut spins = 0;
            while ral::read_reg!(ral::flexio, f, SHIFTSTAT) & serviced != 0 {
                spins += 1;
                if spins > 256 {
                    s.flag_stuck = s.flag_stuck.wrapping_add(1);
                    break;
                }
            }
        }
    });
}

// --- set-up ----------------------------------------------------------------------------------

fn setup_pins(
    tx_data: &mut bsp::pins::t41::P2,
    tx_dclk: &mut bsp::pins::t41::P3,
    rx_data: &mut bsp::pins::t41::P4,
    rx_dclk: &mut bsp::pins::t41::P5,
) {
    // 1 MHz over breadboard jumpers: slow edges couple less into the neighbouring wire.
    const OUT_SLOW: iomuxc::Config = iomuxc::Config::zero()
        .set_drive_strength(iomuxc::DriveStrength::R0_4)
        .set_speed(iomuxc::Speed::Low)
        .set_slew_rate(iomuxc::SlewRate::Slow);
    const OUT_FAST: iomuxc::Config = iomuxc::Config::zero()
        .set_drive_strength(iomuxc::DriveStrength::R0_6)
        .set_speed(iomuxc::Speed::Fast)
        .set_slew_rate(iomuxc::SlewRate::Fast);
    const IN: iomuxc::Config = iomuxc::Config::zero()
        .set_pull_keeper(Some(iomuxc::PullKeeper::Pulldown100k))
        .set_hysteresis(iomuxc::Hysteresis::Enabled);
    let out = if OUTPUT_PADS_SLOW { OUT_SLOW } else { OUT_FAST };
    iomuxc::configure(tx_data, out);
    iomuxc::configure(tx_dclk, out);
    iomuxc::configure(rx_data, IN);
    iomuxc::configure(rx_dclk, IN);
    // ALT4 + SION for FlexIO1 (from imxrt-iomuxc's table).  SION on TX_DCLK is
    // what lets the transmit timer read the clock back from its own pad.
    fxio_pin::prepare::<1, _>(tx_data);
    fxio_pin::prepare::<1, _>(tx_dclk);
    fxio_pin::prepare::<1, _>(rx_data);
    fxio_pin::prepare::<1, _>(rx_dclk);
}

fn setup_clock(ccm: &mut ral::ccm::CCM, ccm_analog: &mut ral::ccm_analog::CCM_ANALOG) {
    use hal::ccm::{clock_gate, flexio1_clk};
    // pll3_sw_clk is PLL3 (480 MHz) once the USB1 PLL is up; `restart` is a no-op if it already is.
    hal::ccm::analog::pll3::restart(ccm_analog);
    clock_gate::flexio::<1>().set(ccm, clock_gate::OFF);
    flexio1_clk::set_selection(ccm, flexio1_clk::Selection::Pll3SwClk);
    flexio1_clk::set_predivider(ccm, FLEXIO_PRED);
    flexio1_clk::set_divider(ccm, FLEXIO_PODF);
    clock_gate::flexio::<1>().set(ccm, clock_gate::ON);
}

/// Everything up to (not including) the interrupt unmask.  Returns the
/// first word the transmit shifter holds, for the log.
fn setup_flexio(f: &ral::flexio::FLEXIO1) -> u32 {
    ral::write_reg!(ral::flexio, f, CTRL, SWRST: 1);
    ral::write_reg!(ral::flexio, f, CTRL, 0);
    ral::write_reg!(ral::flexio, f, CTRL, FLEXEN: 1);
    // Receiver first: it is counting edges before the first one arrives.
    ral::write_reg!(ral::flexio, f, SHIFTCFG[RX_SHIFTER], regs::RX_SHIFTCFG);
    ral::write_reg!(ral::flexio, f, SHIFTCTL[RX_SHIFTER], regs::RX_SHIFTCTL);
    ral::write_reg!(ral::flexio, f, TIMCMP[RX_TIMER], regs::RX_TIMCMP);
    ral::write_reg!(ral::flexio, f, TIMCFG[RX_TIMER], regs::RX_TIMCFG);
    ral::write_reg!(ral::flexio, f, TIMCTL[RX_TIMER], regs::RX_TIMCTL);
    let first = match TX_CLOCKING {
        TxClocking::PinClocked => {
            // Transmit shifter: configuring it sets its flag; word 0 clears it.
            ral::write_reg!(ral::flexio, f, SHIFTCFG[TX_SHIFTER], regs::PC_TX_SHIFTCFG);
            ral::write_reg!(ral::flexio, f, SHIFTCTL[TX_SHIFTER], regs::PC_TX_SHIFTCTL);
            let w = critical_section::with(|cs| STATE.borrow(cs).borrow_mut().tx.next_word());
            ral::write_reg!(ral::flexio, f, SHIFTBUFBIS[TX_SHIFTER], w);
            // Timer 0 enables as soon as its mode is written (always enabled):
            // the shifter loads word 0 on that enable and its flag sets again;
            // the handler queues word 1 once the interrupt is unmasked.  No
            // DCLK edges exist yet, so nothing shifts until the generator runs.
            ral::write_reg!(ral::flexio, f, TIMCMP[TX_TIMER], regs::PC_TX_TIMCMP);
            ral::write_reg!(ral::flexio, f, TIMCFG[TX_TIMER], regs::PC_TX_TIMCFG);
            ral::write_reg!(ral::flexio, f, TIMCTL[TX_TIMER], regs::PC_TX_TIMCTL);
            w
        }
        TxClocking::FreeRunning => {
            ral::write_reg!(ral::flexio, f, SHIFTCFG[TX_SHIFTER], regs::FR_TX_SHIFTCFG);
            ral::write_reg!(ral::flexio, f, SHIFTCTL[TX_SHIFTER], regs::FR_TX_SHIFTCTL);
            ral::write_reg!(ral::flexio, f, TIMCMP[TX_TIMER], regs::FR_TX_TIMCMP);
            ral::write_reg!(ral::flexio, f, TIMCFG[TX_TIMER], regs::FR_TX_TIMCFG);
            ral::write_reg!(ral::flexio, f, TIMCTL[TX_TIMER], regs::FR_TX_TIMCTL);
            // The timer waits for the handler's first SHIFTBUF write (its trigger).
            0
        }
    };
    // Clear stale flags, then interrupts on both status flags and both error flags.
    ral::write_reg!(ral::flexio, f, SHIFTERR, 0xF);
    ral::write_reg!(ral::flexio, f, SHIFTSIEN, (1 << TX_SHIFTER) | (1 << RX_SHIFTER));
    ral::write_reg!(ral::flexio, f, SHIFTEIEN, (1 << TX_SHIFTER) | (1 << RX_SHIFTER));
    first
}

/// `PinClocked` only: start the DCLK generator.  Last, after the handler is
/// live, so word 1 is queued before the first compare.
fn start_dclk(f: &ral::flexio::FLEXIO1) {
    ral::write_reg!(ral::flexio, f, TIMCMP[CLK_TIMER], regs::CLK_TIMCMP);
    ral::write_reg!(ral::flexio, f, TIMCFG[CLK_TIMER], regs::CLK_TIMCFG);
    ral::write_reg!(ral::flexio, f, TIMCTL[CLK_TIMER], regs::CLK_TIMCTL);
}

#[bsp::rt::entry]
fn main() -> ! {
    let board::Resources {
        mut pins,
        mut gpio2,
        mut pit,
        usb,
        flexio1,
        mut ccm,
        mut ccm_analog,
        ..
    } = board::t41(board::instances());
    let led = board::led(&mut gpio2, pins.p13);

    let mut poller = imxrt_log::defmt::usbd(usb, imxrt_log::Interrupts::Disabled)
        .ok()
        .expect("USB logger initialised once");

    {
        // SAFETY: single core; only the DWT cycle counter is touched.
        let mut cp = unsafe { cortex_m::Peripherals::steal() };
        cp.DCB.enable_trace();
        cp.DWT.enable_cycle_counter();
    }

    // Give the host 2 s to enumerate the CDC port and open it before the first lines.
    const ONE_S: u32 = board::PERCLK_FREQUENCY;
    pit.set_load_timer_value(Channel::Chan0, 2 * ONE_S);
    pit.set_interrupt_enable(Channel::Chan0, false);
    pit.enable(Channel::Chan0);
    while !pit.is_elapsed(Channel::Chan0) {
        poller.poll();
    }
    pit.clear_elapsed(Channel::Chan0);
    // Frames queued faster than the host drains them are dropped by the 1 KB
    // ring: give each banner line time to go out.
    let flush = |poller: &mut imxrt_log::Poller| {
        for _ in 0..40_000u32 {
            poller.poll();
        }
    };

    let pin_clocked = TX_CLOCKING == TxClocking::PinClocked;
    defmt::info!(
        "OpenStageRF flexio_loopback -- Teensy 4.1 / i.MX RT1062, FlexIO1 clock {=u32} Hz, DCLK {=u32} b/s (link {=u32} b/s), TX pin-clocked={=bool}, RX samples on rising={=bool}, slow pads={=bool}",
        FLEXIO_CLK_HZ,
        TX_BIT_RATE,
        LINK_BIT_RATE,
        pin_clocked,
        RX_SAMPLE_ON_RISING,
        OUTPUT_PADS_SLOW
    );
    flush(&mut poller);
    defmt::info!(
        "jumper pin 2 (TX_DATA, D{=u32}) -> pin 4 (RX_DATA, D{=u32}) and pin 3 (TX_DCLK, D{=u32}) -> pin 5 (RX_DCLK, D{=u32})",
        TX_DATA_LINE,
        RX_DATA_LINE,
        TX_DCLK_LINE,
        RX_DCLK_LINE
    );
    flush(&mut poller);
    if pin_clocked {
        defmt::info!(
            "TX: SHIFTCTL={=u32:#010x} SHIFTCFG={=u32:#010x} TIMCTL={=u32:#010x} TIMCFG={=u32:#010x} TIMCMP={=u32:#06x} | DCLK gen TIMCTL={=u32:#010x} TIMCFG={=u32:#010x} TIMCMP={=u32:#06x}",
            regs::PC_TX_SHIFTCTL,
            regs::PC_TX_SHIFTCFG,
            regs::PC_TX_TIMCTL,
            regs::PC_TX_TIMCFG,
            regs::PC_TX_TIMCMP,
            regs::CLK_TIMCTL,
            regs::CLK_TIMCFG,
            regs::CLK_TIMCMP
        );
        flush(&mut poller);
    } else {
        defmt::info!(
            "TX: SHIFTCTL={=u32:#010x} SHIFTCFG={=u32:#010x} TIMCTL={=u32:#010x} TIMCFG={=u32:#010x} TIMCMP={=u32:#06x}",
            regs::FR_TX_SHIFTCTL,
            regs::FR_TX_SHIFTCFG,
            regs::FR_TX_TIMCTL,
            regs::FR_TX_TIMCFG,
            regs::FR_TX_TIMCMP
        );
        flush(&mut poller);
    }
    defmt::info!(
        "RX: SHIFTCTL={=u32:#010x} SHIFTCFG={=u32:#010x} TIMCTL={=u32:#010x} TIMCFG={=u32:#010x} TIMCMP={=u32:#06x}",
        regs::RX_SHIFTCTL,
        regs::RX_SHIFTCFG,
        regs::RX_TIMCTL,
        regs::RX_TIMCFG,
        regs::RX_TIMCMP
    );
    flush(&mut poller);

    setup_pins(&mut pins.p2, &mut pins.p3, &mut pins.p4, &mut pins.p5);
    setup_clock(&mut ccm, &mut ccm_analog);
    let first = setup_flexio(&flexio1);
    let param = ral::read_reg!(ral::flexio, flexio1, PARAM);
    defmt::info!(
        "FlexIO1 PARAM: {=u32} shifters, {=u32} timers, {=u32} pins; TX word 0 = {=u32:#010x}",
        param & 0xFF,
        (param >> 8) & 0xFF,
        (param >> 16) & 0xFF,
        first
    );
    flush(&mut poller);
    // The transmit shifter's status flag is set: the handler queues the next word.
    // SAFETY: the handler above is the only consumer of FlexIO1's interrupt.
    unsafe { cortex_m::peripheral::NVIC::unmask(interrupt::FLEXIO1) };
    if pin_clocked {
        start_dclk(&flexio1);
    }

    let mut prev = critical_section::with(|cs| *STATE.borrow(cs).borrow());
    let mut prev_cycles = cortex_m::peripheral::DWT::cycle_count();
    let mut second: u32 = 0;
    let (mut total_tx_bits, mut total_rx_bits, mut total_errors) = (0u64, 0u64, 0u64);
    let mut ever_locked = false;
    loop {
        pit.set_load_timer_value(Channel::Chan0, ONE_S);
        pit.enable(Channel::Chan0);
        while !pit.is_elapsed(Channel::Chan0) {
            poller.poll();
        }
        pit.clear_elapsed(Channel::Chan0);
        pit.disable(Channel::Chan0);

        let cycles = cortex_m::peripheral::DWT::cycle_count();
        // Snapshot, and hand the first-error slots back to the handler.
        let s = critical_section::with(|cs| {
            let mut st = STATE.borrow(cs).borrow_mut();
            let copy = *st;
            st.first_errors = [None; FIRST_ERROR_SLOTS];
            copy
        });
        let d_cycles = cycles.wrapping_sub(prev_cycles) as u64;
        prev_cycles = cycles;
        second += 1;

        let d_tx_bits = s.tx_words.wrapping_sub(prev.tx_words) as u64 * BITS_PER_WORD as u64;
        let d_rx_bits = s.rx_words.wrapping_sub(prev.rx_words) as u64 * BITS_PER_WORD as u64;
        let d_cmp_bits = s.cmp_words.wrapping_sub(prev.cmp_words) as u64 * BITS_PER_WORD as u64;
        let d_errors = s.bit_errors.wrapping_sub(prev.bit_errors) as u64;
        let d_0to1 = s.err_0to1.wrapping_sub(prev.err_0to1);
        let d_1to0 = s.err_1to0.wrapping_sub(prev.err_1to0);
        let d_unlocks = s.unlocks.wrapping_sub(prev.unlocks);
        let d_underruns = s.underruns.wrapping_sub(prev.underruns);
        let d_overruns = s.overruns.wrapping_sub(prev.overruns);
        let d_irqs = s.irqs.wrapping_sub(prev.irqs);
        let d_idle = s.idle_irqs.wrapping_sub(prev.idle_irqs);
        let d_stuck = s.flag_stuck.wrapping_sub(prev.flag_stuck);
        let mut d_run = [0u32; RUN_BUCKETS];
        for (i, d) in d_run.iter_mut().enumerate() {
            *d = s.run_hist[i].wrapping_sub(prev.run_hist[i]);
        }
        let mut d_offset = [0u32; OFFSET_BUCKETS];
        for (i, d) in d_offset.iter_mut().enumerate() {
            *d = s.offset_hist[i].wrapping_sub(prev.offset_hist[i]);
        }
        let mut d_pos = [0u32; 32];
        for (i, d) in d_pos.iter_mut().enumerate() {
            *d = s.err_pos[i].wrapping_sub(prev.err_pos[i]);
        }
        prev = s;
        total_tx_bits += d_tx_bits;
        total_rx_bits += d_rx_bits;
        total_errors += d_errors;
        let locked = s.sync == Sync::Locked;
        ever_locked |= locked;

        // Received bits per second, timed by the DWT (600 MHz).
        let rx_rate = d_rx_bits * board::ARM_FREQUENCY as u64 / d_cycles.max(1);
        let pass = locked
            && d_cmp_bits > 0
            && d_errors == 0
            && d_unlocks == 0
            && d_underruns == 0
            && d_overruns == 0
            && d_tx_bits > 0;

        defmt::info!(
            "loopback 1s #{=u32}: sent={=u64} rcvd={=u64} compared={=u64} errors={=u64} rate={=u64} b/s | locked={=bool} unlocks={=u32} underrun={=u32} overrun={=u32} irqs={=u32} idle_irqs={=u32} flag_stuck={=u32}",
            second,
            d_tx_bits,
            d_rx_bits,
            d_cmp_bits,
            d_errors,
            rx_rate,
            locked,
            d_unlocks,
            d_underruns,
            d_overruns,
            d_irqs,
            d_idle,
            d_stuck
        );
        defmt::info!(
            "loopback total: sent={=u64} rcvd={=u64} errors={=u64} locks={=u32} unlocks={=u32} underruns={=u32} overruns={=u32}",
            total_tx_bits,
            total_rx_bits,
            total_errors,
            s.locks,
            s.unlocks,
            s.underruns,
            s.overruns
        );
        if d_errors != 0 || d_unlocks != 0 {
            defmt::info!(
                "diag errdir: 0->1={=u32} 1->0={=u32} | relock offset [0,+1,-1,+32,-32,+n,-n,none]={=[?; 8]} | words-in-lock at unlock [<4,<8,<16,<32,<64,<128,<256,>=256]={=[?; 8]}",
                d_0to1,
                d_1to0,
                d_offset,
                d_run
            );
            defmt::info!("diag errpos (0 = first bit on the wire): {=[?; 32]}", d_pos);
            for fe in s.first_errors.iter().flatten() {
                defmt::info!(
                    "diag first error after lock: {=u32} words in, expected {=u32:#010x} received {=u32:#010x} xor {=u32:#010x}",
                    fe.words_in_lock,
                    fe.expected,
                    fe.received,
                    fe.expected ^ fe.received
                );
            }
        }
        if pass {
            defmt::info!("PASS: {=u64} bits bit-exact this second", d_cmp_bits);
            led.toggle();
        } else if !ever_locked {
            defmt::warn!(
                "FAIL: no lock yet (rcvd={=u64} bits) -- are pins 2->4 and 3->5 jumpered?",
                d_rx_bits
            );
            led.clear();
        } else {
            defmt::warn!(
                "FAIL: errors={=u64} unlocks={=u32} underruns={=u32} overruns={=u32} locked={=bool}",
                d_errors,
                d_unlocks,
                d_underruns,
                d_overruns,
                locked
            );
            led.clear();
        }
    }
}
