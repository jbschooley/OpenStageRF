// SPDX-License-Identifier: AGPL-3.0-or-later
//! FlexIO2 on the VisionCB's expansion headers, as the rack on the headers uses it
//! (`profiles/rt1176_rack_app`, `profiles/rt1176_audio_app/RACK_HEADERS.md`): one FlexIO
//! instance carries two jobs, so every shifter, timer and pin is allocated here, once.
//!
//! * The Si4463's direct-mode transmit bit port: shifter [`plan::RADIO_SHIFTER`] sends 32-bit
//!   words MSB first on D00 (the radio's GPIO0 = TX data), timer [`plan::RADIO_TIMER`] counts
//!   both edges of the radio's data clock on D01 (its GPIO1 = TX_DATA_CLK) and reloads the
//!   shifter every 32 bits.  The Teensy rack's FlexIO1 transmitter (`profiles/teensy41_audio_app`
//!   main.rs), moved to FlexIO2 lines 0/1.
//! * The two PCM1863s' I2S, the RT1176 the master and receive only: timer [`plan::I2S_BCK_TIMER`]
//!   makes BCK on D19 from the FlexIO clock (dual 8-bit baud mode, 32 bits per expiry), timer
//!   [`plan::I2S_LRCK_TIMER`] toggles LRCK on D18 every 32 BCK periods from the same clock, and
//!   receive shifter [`plan::I2S_ADC1_SHIFTER`] samples ADC 1's DOUT on D30 on BCK's rising
//!   edges and stores a 32-bit word at each BCK-timer expiry, which is also where LRCK toggles;
//!   receive shifter [`plan::I2S_ADC2_SHIFTER`] does the same for ADC 2's DOUT on D29 (the
//!   rack's first, single-ADC wiring): the same timer, so both store in the same FlexIO clock.
//!   Only [`plan::I2S_DMA_SHIFTER`] (ADC 2's, the lower of the pair) raises the DMA request;
//!   each request moves both shifters' words ([`plan::I2S_DMA_SOURCE_MOD`]), so the ring holds
//!   `ADC2 L, ADC1 L, ADC2 R, ADC1 R` per frame.
//!
//! Allocation (FlexIO2 has 8 shifters, 8 timers, 32 lines; `imxrt-ral` 1176 `flexio`):
//!
//! | Resource | Job | Why this one |
//! |---|---|---|
//! | shifter 0, timer 0 | radio TX (interrupt-fed, as the Teensy's) | the Teensy port's indices |
//! | shifter 1 | unused | its DMA request shares DMAMUX source 4 with shifter 0 |
//! | shifter 2 | ADC 2's I2S receive (D29), its request runs the eDMA | DMAMUX source 5 (FlexIO2 Request2/Request3) |
//! | shifter 3 | ADC 1's I2S receive (D30), read by shifter 2's request | its request (DMAMUX source 5, shared with shifter 2) stays off |
//! | timer 1 | BCK | the receive shifter's shift clock |
//! | timer 2 | LRCK | free-running from the FlexIO clock, in step with timer 1 |
//! | shifters 4-7, timers 3-7 | free | |
//!
//! The FlexIO2 clock root has no audio-PLL input (NXP SDK `fsl_clock.h`, the
//! `kCLOCK_FLEXIO2_ClockRoot_Mux*` list: RC 48 MHz / 2, the 24 MHz crystal, RC 400 MHz, RC
//! 16 MHz, SYS_PLL3 / 2, SYS_PLL1 / 5, SYS_PLL2, SYS_PLL2 PFD3), so BCK cannot be the audio
//! PLL's and cannot be trimmed to the radio as the Teensy rack trims PLL4.  Of those inputs only
//! SYS_PLL2 PFD3 is adjustable (528 MHz x 18 / 13..35), and [`clock::PFD3`] takes it at 18 / 17
//! (559.06 MHz) / 7 = 79.866 MHz, divided by 26: BCK 3.07175 MHz, fs 47.996 kHz, -81 ppm from
//! 48 kHz, so the rack's BCK harmonics sit within ~40 kHz of a 3.072 MHz pack's in the band.
//! [`clock::PLL3_DIV2`] (SYS_PLL3 / 2 / 3 = 80 MHz / 26: BCK 3.0769 MHz, +1602 ppm) is the
//! fallback when another root is on PFD3.  The rack's rate matcher (`osrf_audio::rate`, +-2 %)
//! takes the rest either way.  The fixed inputs get no closer than SYS_PLL2 / 172 (-727 ppm),
//! and only with a 12.3 MHz FlexIO clock, too slow for the radio's pin-clocked shifter and
//! DOUT's sampling.
//!
//! Pure values and arithmetic only (host-tested); the registers are written by the profile.
//! Nothing here has run on the board.

use crate::ral;

/// FlexIO register words from their fields (offsets from imxrt-ral's 1176 `flexio`).
pub mod reg {
    use super::ral::flexio::{SHIFTCFG, SHIFTCTL, TIMCFG, TIMCTL};

    pub const fn shiftctl(
        timsel: u32,
        timpol: u32,
        pincfg: u32,
        pinsel: u32,
        pinpol: u32,
        smod: u32,
    ) -> u32 {
        timsel << SHIFTCTL::TIMSEL::offset
            | timpol << SHIFTCTL::TIMPOL::offset
            | pincfg << SHIFTCTL::PINCFG::offset
            | pinsel << SHIFTCTL::PINSEL::offset
            | pinpol << SHIFTCTL::PINPOL::offset
            | smod << SHIFTCTL::SMOD::offset
    }
    pub const fn shiftcfg(pwidth: u32, insrc: u32, sstop: u32, sstart: u32) -> u32 {
        pwidth << SHIFTCFG::PWIDTH::offset
            | insrc << SHIFTCFG::INSRC::offset
            | sstop << SHIFTCFG::SSTOP::offset
            | sstart << SHIFTCFG::SSTART::offset
    }
    pub const fn timctl(
        trgsel: u32,
        trgpol: u32,
        trgsrc: u32,
        pincfg: u32,
        pinsel: u32,
        pinpol: u32,
        timod: u32,
    ) -> u32 {
        trgsel << TIMCTL::TRGSEL::offset
            | trgpol << TIMCTL::TRGPOL::offset
            | trgsrc << TIMCTL::TRGSRC::offset
            | pincfg << TIMCTL::PINCFG::offset
            | pinsel << TIMCTL::PINSEL::offset
            | pinpol << TIMCTL::PINPOL::offset
            | timod << TIMCTL::TIMOD::offset
    }
    pub const fn timcfg(
        timout: u32,
        timdec: u32,
        timrst: u32,
        timdis: u32,
        timena: u32,
        tstop: u32,
        tstart: u32,
    ) -> u32 {
        timout << TIMCFG::TIMOUT::offset
            | timdec << TIMCFG::TIMDEC::offset
            | timrst << TIMCFG::TIMRST::offset
            | timdis << TIMCFG::TIMDIS::offset
            | timena << TIMCFG::TIMENA::offset
            | tstop << TIMCFG::TSTOP::offset
            | tstart << TIMCFG::TSTART::offset
    }

    // field values (the RAL's documented encodings)
    pub const SMOD_RECEIVE: u32 = 1;
    pub const SMOD_TRANSMIT: u32 = 2;
    pub const PIN_OUTPUT_DISABLED: u32 = 0;
    pub const PIN_OUTPUT: u32 = 3;
    pub const TIMOD_BAUD8: u32 = 1;
    pub const TIMOD_COUNTER16: u32 = 3;
    /// TIMDEC 0: decrement on the FlexIO clock, shift clock = the timer's output.
    pub const TIMDEC_FLEXIO_CLK: u32 = 0;
    /// TIMDEC 2: decrement on both edges of the pin input, shift clock = the pin input.
    pub const TIMDEC_PIN_BOTH: u32 = 2;
    pub const TIMENA_ALWAYS: u32 = 0;
    pub const TIMDIS_NEVER: u32 = 0;
    /// TIMOUT 1: the output is logic zero when the timer is enabled, not affected by its reset.
    pub const TIMOUT_ZERO: u32 = 1;
}

/// Lines, shifters, timers and register words (module table).
pub mod plan {
    use super::reg::*;

    /// FlexIO2 lines (= GPIO_AD_nn for these pads: FLEXIO2_Dnn is GPIO_AD_nn's ALT8).
    pub const RADIO_DATA_LINE: u32 = 0;
    pub const RADIO_DCLK_LINE: u32 = 1;
    pub const I2S_LRCK_LINE: u32 = 18;
    pub const I2S_BCK_LINE: u32 = 19;
    pub const I2S_ADC2_LINE: u32 = 29;
    pub const I2S_ADC1_LINE: u32 = 30;

    pub const RADIO_SHIFTER: usize = 0;
    pub const RADIO_TIMER: usize = 0;
    pub const I2S_ADC2_SHIFTER: usize = 2;
    pub const I2S_ADC1_SHIFTER: usize = 3;
    /// The shifter whose request the I2S DMA answers, the first of its 8-byte window.
    pub const I2S_DMA_SHIFTER: usize = I2S_ADC2_SHIFTER;
    pub const I2S_BCK_TIMER: usize = 1;
    pub const I2S_LRCK_TIMER: usize = 2;

    /// DMAMUX request source of [`I2S_DMA_SHIFTER`] (NXP SDK `MIMXRT1176_cm7.h`,
    /// `kDmaRequestMuxFlexIO2Request2Request3 = 5`: shifters 2 and 3 share it).
    pub const I2S_DMAMUX_SOURCE: u32 = 4 + (I2S_DMA_SHIFTER as u32) / 2;
    const _: () = assert!(I2S_DMAMUX_SOURCE == 5);

    /// Shifter words one DMA request moves: [`I2S_DMA_SHIFTER`]'s (ADC 2) and the next one's
    /// (ADC 1), adjacent SHIFTBUFBIS registers read as an 8-byte window the source address
    /// wraps in (eDMA TCD ATTR SMOD = log2 of the window; the window must be aligned to its
    /// size: the RAL's offsets are checked in the tests).  Shifter 2's request alone triggers
    /// the read: both shifters store at the same BCK-timer expiry.
    pub const I2S_WORDS_PER_REQUEST: usize = 2;
    pub const I2S_DMA_SOURCE_MOD: u32 = 3;
    const _: () = assert!(1 << I2S_DMA_SOURCE_MOD == 4 * I2S_WORDS_PER_REQUEST);
    const _: () = assert!(I2S_ADC1_SHIFTER == I2S_DMA_SHIFTER + 1 && I2S_DMA_SHIFTER % 2 == 0);

    /// Bits per I2S slot and per frame.
    pub const SLOT_BITS: u32 = 32;
    pub const FRAME_BITS: u32 = 2 * SLOT_BITS;

    // --- the radio's transmit bit port (the Teensy's, line numbers changed) -------------------
    pub const BITS_PER_WORD: u32 = 32;
    /// The timer counts both edges of the data clock: 64 per 32-bit word.
    pub const RADIO_EDGES_PER_WORD_M1: u32 = 2 * BITS_PER_WORD - 1;
    pub const RADIO_SHIFTCTL: u32 = shiftctl(
        RADIO_TIMER as u32,
        1,
        PIN_OUTPUT,
        RADIO_DATA_LINE,
        0,
        SMOD_TRANSMIT,
    );
    pub const RADIO_SHIFTCFG: u32 = 0;
    pub const RADIO_TIMCTL: u32 = timctl(
        0,
        0,
        0,
        PIN_OUTPUT_DISABLED,
        RADIO_DCLK_LINE,
        0,
        TIMOD_COUNTER16,
    );
    pub const RADIO_TIMCFG: u32 = timcfg(
        TIMOUT_ZERO,
        TIMDEC_PIN_BOTH,
        0,
        TIMDIS_NEVER,
        TIMENA_ALWAYS,
        0,
        0,
    );
    pub const RADIO_TIMCMP: u32 = RADIO_EDGES_PER_WORD_M1;

    // --- I2S master receive --------------------------------------------------------------------
    /// BCK timer: dual 8-bit baud mode, the low byte the half period in FlexIO clocks less one,
    /// the high byte the edges per word less one (64 edges = 32 bits per expiry, as NXP's
    /// `fsl_flexio_i2s.c` / `fsl_flexio_spi.c` set the bit count).  Always enabled, never
    /// disabled: BCK runs from FLEXEN on.  Output low at the enable, so the 64th toggle (each
    /// expiry, where LRCK toggles and the shifter stores) is a falling edge.
    pub const fn i2s_bck_timcmp(half_period_clocks: u32) -> u32 {
        ((2 * SLOT_BITS - 1) << 8) | (half_period_clocks - 1)
    }
    pub const I2S_BCK_TIMCTL: u32 = timctl(0, 0, 0, PIN_OUTPUT, I2S_BCK_LINE, 0, TIMOD_BAUD8);
    pub const I2S_BCK_TIMCFG: u32 = timcfg(
        TIMOUT_ZERO,
        TIMDEC_FLEXIO_CLK,
        0,
        TIMDIS_NEVER,
        TIMENA_ALWAYS,
        0,
        0,
    );
    /// LRCK timer: a 16-bit counter on the FlexIO clock whose output toggles every slot (32
    /// BCK periods), started in the same FlexIO clock as the BCK timer (both always enabled,
    /// FLEXEN written last), so its toggles fall on the BCK timer's expiries.  Low at the
    /// enable: the first slot is the left one (I2S: LRCK low = left).
    pub const fn i2s_lrck_timcmp(half_period_clocks: u32) -> u32 {
        2 * half_period_clocks * SLOT_BITS - 1
    }
    pub const I2S_LRCK_TIMCTL: u32 = timctl(0, 0, 0, PIN_OUTPUT, I2S_LRCK_LINE, 0, TIMOD_COUNTER16);
    pub const I2S_LRCK_TIMCFG: u32 = timcfg(
        TIMOUT_ZERO,
        TIMDEC_FLEXIO_CLK,
        0,
        TIMDIS_NEVER,
        TIMENA_ALWAYS,
        0,
        0,
    );
    /// Receive shifter on the BCK timer, shifting on its output's rising edge (the PCM1863
    /// moves DOUT on BCK's falling edge, TI SLAS831D 7.11), input on DIN, no start or stop bit:
    /// it stores SHIFTBUF at each BCK-timer expiry, one 32-bit word a slot.  ADC 1's, on D30.
    pub const fn i2s_adc1_shiftctl(shift_on_falling: bool) -> u32 {
        rx_shiftctl(I2S_ADC1_LINE, shift_on_falling)
    }
    /// [`I2S_ADC2_SHIFTER`]: the same on ADC 2's DOUT (D29).
    pub const fn i2s_adc2_shiftctl(shift_on_falling: bool) -> u32 {
        rx_shiftctl(I2S_ADC2_LINE, shift_on_falling)
    }
    const fn rx_shiftctl(line: u32, shift_on_falling: bool) -> u32 {
        shiftctl(
            I2S_BCK_TIMER as u32,
            shift_on_falling as u32,
            PIN_OUTPUT_DISABLED,
            line,
            0,
            SMOD_RECEIVE,
        )
    }
    pub const I2S_RX_SHIFTCFG: u32 = shiftcfg(0, 0, 0, 0);

    // every resource once
    const _: () =
        assert!(RADIO_SHIFTER != I2S_ADC2_SHIFTER && RADIO_SHIFTER / 2 != I2S_ADC2_SHIFTER / 2);
    const _: () = assert!(RADIO_SHIFTER / 2 != I2S_ADC1_SHIFTER / 2);
    const _: () = assert!(
        RADIO_TIMER != I2S_BCK_TIMER
            && RADIO_TIMER != I2S_LRCK_TIMER
            && I2S_BCK_TIMER != I2S_LRCK_TIMER
    );
    const _: () = assert!(I2S_ADC1_SHIFTER < 8 && I2S_LRCK_TIMER < 8);
    const LINES: [u32; 6] = [
        RADIO_DATA_LINE,
        RADIO_DCLK_LINE,
        I2S_LRCK_LINE,
        I2S_BCK_LINE,
        I2S_ADC2_LINE,
        I2S_ADC1_LINE,
    ];
    const _: () = {
        let mut i = 0;
        while i < LINES.len() {
            assert!(LINES[i] < 32);
            let mut j = i + 1;
            while j < LINES.len() {
                assert!(LINES[i] != LINES[j]);
                j += 1;
            }
            i += 1;
        }
    };
}

/// The FlexIO2 clock and what it makes of BCK and fs (module doc).
pub mod clock {
    /// A FlexIO2 root setting: mux input, divider, and the clock it makes in millihertz.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Source {
        pub mux: u32,
        pub div: u32,
        pub flexio_millihz: u64,
    }

    impl Source {
        /// The FlexIO2 clock, rounded down to the hertz.
        pub const fn flexio_hz(&self) -> u32 {
            (self.flexio_millihz / 1000) as u32
        }
        /// BCK, rounded down to the hertz.
        pub const fn bck_hz(&self) -> u32 {
            (self.flexio_millihz / (2 * BCK_HALF as u64 * 1000)) as u32
        }
        /// The frame rate in millihertz: BCK / 64.
        pub const fn fs_millihz(&self) -> u64 {
            self.flexio_millihz / (2 * BCK_HALF as u64 * super::plan::FRAME_BITS as u64)
        }
        /// fs against 48 kHz, ppm (rounded toward zero).
        pub const fn fs_ppm(&self) -> i64 {
            (self.fs_millihz() as i64 - 48_000_000) * 1_000_000 / 48_000_000
        }
    }

    /// SYS_PLL2 PFD3 at 528 MHz x 18 / 17 = 559.06 MHz, / 7 = 79.866 MHz, FlexIO2 root mux input 7
    /// (`kCLOCK_FLEXIO2_ClockRoot_MuxSysPll2Pfd3`): BCK 3.07175 MHz, fs 47.9961 kHz, -81 ppm.
    /// The PFD's fraction is the only free knob among the root's inputs; 18 / 17 / 7 / 26 is the
    /// closest any fraction, root divider and BCK divider get to 3.072 MHz with a FlexIO clock
    /// over 30 MHz.  The rack takes it when nothing else is on PFD3 (`clocks::pll2_pfd3_free`).
    pub const PFD3_FRAC: u32 = 17;
    pub const PFD3: Source = Source {
        mux: 7,
        div: 7,
        flexio_millihz: crate::clocks::pfd3_millihz(PFD3_FRAC) / 7,
    };
    /// SYS_PLL3 (480 MHz) / 2 / 3 = 80 MHz, FlexIO2 root mux input 4
    /// (`kCLOCK_FLEXIO2_ClockRoot_MuxSysPll3Div2`): BCK 3.0769 MHz, fs 48.077 kHz, +1602 ppm.
    /// The fallback when PFD3 is taken (and the rack's clock before 2026-10-24).
    pub const PLL3_DIV2: Source = Source {
        mux: 4,
        div: 3,
        flexio_millihz: 240_000_000_000 / 3,
    };
    /// FlexIO clocks per BCK half period (both sources).
    pub const BCK_HALF: u32 = 13;

    // within the rate matcher's +-2 % (osrf_audio::rate MAX_DEV) with room
    const _: () = assert!(PFD3.fs_ppm().abs() < 5_000 && PLL3_DIV2.fs_ppm().abs() < 5_000);
    // BCK is 64 fs (a frame is 64 BCK periods), one of the PCM1863's BCK-PLL ratios (SLAS831D
    // table 11)
    const _: () = assert!(super::plan::FRAME_BITS == 64);
}

/// The I2S words the receive shifter stores (read through SHIFTBUFBIS: the first bit in at
/// bit 31).
///
/// A word covers the 32 BCK rising edges after an LRCK toggle.  I2S puts a slot's MSB one BCK
/// after the toggle, so the word is the previous slot's last bit followed by this slot's bits
/// 31..1: `word << 1` is the slot with its last bit lost, which for a 24-bit sample in a
/// 32-bit slot (the PCM1863's `W24`, the rest zero) loses nothing.  `shift` is that 1, a
/// build knob (`OSRF_RACK_I2S_SHIFT`) in case the board shows another alignment; [`pad_bits`]
/// is the check: the slot's bits below the sample are zero when the alignment is right.
pub mod i2s {
    /// The 24-bit sample (sign-extended) in a stored word.
    pub const fn sample(word: u32, shift: u32) -> i32 {
        ((word << shift) as i32) >> 8
    }
    /// The slot's eight bits under the 24-bit sample as this alignment reads them: zero for a
    /// W24 word when the alignment is right.
    pub const fn pad_bits(word: u32, shift: u32) -> u32 {
        (word << shift) & 0xFF
    }
}

/// The eDMA ring the I2S words land in: the channel loops over it forever, and the reader
/// follows the channel's destination address.
pub mod ring {
    /// The words written in all after the destination address moved to word `pos` of a ring of
    /// `len` words, given `wr` before: the reader looks at least once a lap, so the address
    /// moved forward by less than `len`.
    pub const fn advance(wr: usize, pos: usize, len: usize) -> usize {
        let last = wr % len;
        wr.wrapping_add((pos + len - last) % len)
    }

    /// [`advance`] for a reader that may not have looked for a lap or more: `elapsed_words` is
    /// how many words the DMA would have written since `wr` by an independent clock (within
    /// half a lap), which tells how many whole laps the address alone cannot show.
    pub const fn advance_timed(wr: usize, pos: usize, len: usize, elapsed_words: usize) -> usize {
        let moved = (pos + len - wr % len) % len;
        let laps = if elapsed_words > moved {
            (elapsed_words - moved + len / 2) / len
        } else {
            0
        };
        wr.wrapping_add(moved).wrapping_add(laps * len)
    }

    /// A ring follower that sees whole laps ([`advance_timed`]): the word count, and the
    /// independent clock's reading (ticks, wrapping) at the last look.
    #[derive(Clone, Copy, Debug)]
    pub struct Follow {
        pub wr: usize,
        at: u32,
    }

    impl Follow {
        pub const fn new(wr: usize, now: u32) -> Self {
            Follow { wr, at: now }
        }

        /// The word count with the address at `pos` and the clock at `now`; `ticks_per_word`
        /// the clock's ticks a DMA word (0: unknown, no lap counting, as [`advance`]).
        pub fn update(&mut self, pos: usize, len: usize, now: u32, ticks_per_word: u32) -> usize {
            let elapsed = match ticks_per_word {
                0 => 0,
                t => (now.wrapping_sub(self.at) / t) as usize,
            };
            self.wr = advance_timed(self.wr, pos, len, elapsed);
            self.at = now;
            self.wr
        }
    }
}

/// The I2S capture ring's reader (`profiles/rt1176_rack_app` i2s_in): where its frames start,
/// and which words it must not take as samples.
///
/// The ring holds two words a slot (ADC 2's, ADC 1's) and two slots a frame, left first.  A
/// receive overrun (a DMA request missed) loses one slot from the ring, so every frame after it
/// starts two words later than the reader's count says: left and right swapped on both ADCs.
/// The *frame phase* is the index of a frame's first word modulo [`FRAME_WORDS`]; it is 0 from
/// the start and moves by [`SLOT_WORDS`] at each lost slot.  The hardware shows the phase in the
/// LRCK line ([`hw_phase`]); the reader keeps its own ([`Reader::phase`]) and moves onto the
/// hardware's when told a slot was lost ([`Reader::slot_lost`]), concealing what it had not
/// yet taken up to the write side then: those words may be either side of the lost slot.
pub mod capture {
    /// Words a frame (ADC2 L, ADC1 L, ADC2 R, ADC1 R) and a slot (ADC 2's, ADC 1's).
    pub const FRAME_WORDS: usize = 4;
    pub const SLOT_WORDS: usize = 2;
    const _: () = assert!(FRAME_WORDS == 2 * SLOT_WORDS && FRAME_WORDS.is_power_of_two());

    /// The frame phase the hardware shows: `pos` the DMA's next word, read just after an LRCK
    /// edge once the DMA has stored the slot that edge ended, and `lrck_high` the line then.
    /// LRCK low is the left slot (the first after the start, `plan::I2S_LRCK_TIMCTL`): while it
    /// is being shifted in, the next word the DMA writes is a frame's first.  `None` for an odd
    /// `pos` (the DMA between its two words).  Relative to the value at the capture's start,
    /// which the caller subtracts (it is 0 if the line reads as assumed).
    pub const fn hw_phase(pos: usize, lrck_high: bool) -> Option<usize> {
        if pos % SLOT_WORDS != 0 {
            return None;
        }
        Some((pos + if lrck_high { SLOT_WORDS } else { 0 }) % FRAME_WORDS)
    }

    /// The last index at or before `i` with frame phase `phase`.
    pub const fn align_down(i: usize, phase: usize) -> usize {
        i.wrapping_sub(i.wrapping_sub(phase) % FRAME_WORDS)
    }

    /// `a` comes before `b` in the running word count (which wraps).
    const fn before(a: usize, b: usize) -> bool {
        (b.wrapping_sub(a) as isize) > 0
    }

    /// The reader's position and frame phase.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Reader {
        /// The block's first word (running count, frame phase [`Self::phase`]).
        pub rd: usize,
        /// Frame phase of the reader (0 or [`SLOT_WORDS`]).
        pub phase: usize,
        /// Words before this are not taken: they may be either side of a lost slot.  `None`
        /// once the reader has passed it ([`Self::advance`]): kept, a stale end compared on the
        /// wrapping count reads as ahead again once the reader is half the count past it
        /// (2^31 words, 3.1 h at 4 words a frame and 48 kHz), and every group from there on
        /// was concealed for the next 3.1 h (the rack sent silence; 6 h soak, 2026-10-27).
        conceal_until: Option<usize>,
    }

    impl Reader {
        /// A reader starting at the write side `wr` with frame phase `phase`.
        pub const fn new(wr: usize, phase: usize) -> Self {
            let phase = phase % FRAME_WORDS;
            let rd = align_down(wr, phase);
            Reader { rd, phase, conceal_until: None }
        }

        /// A slot (or several) was lost somewhere before the write side `wr`; `phase` is the
        /// hardware's frame phase now.  The reader moves back onto that phase (at most two
        /// words: the backlog stays as it was, the lost slot's words made up), and nothing it
        /// has not taken up to `wr` is taken.  Whether the phase moved.
        pub fn slot_lost(&mut self, wr: usize, phase: usize) -> bool {
            let phase = phase % FRAME_WORDS;
            let moved = phase != self.phase;
            if moved {
                self.rd = align_down(self.rd, phase);
                self.phase = phase;
            }
            self.conceal_until = match self.conceal_until {
                Some(c) if !before(c, wr) => Some(c),
                _ => Some(wr),
            };
            moved
        }

        /// Whether the words from `from` on (a group's first word) can be taken as samples:
        /// none of them before a lost slot's concealment end.
        pub const fn usable(&self, from: usize) -> bool {
            match self.conceal_until {
                Some(c) => !before(from, c),
                None => true,
            }
        }

        /// Whether the words from `from` on were still intact when the DMA's count was `wr` (read
        /// after they were taken): none overwritten by the next lap (ring of `len` words).
        pub const fn intact(from: usize, wr: usize, len: usize) -> bool {
            wr.wrapping_sub(from) <= len
        }

        /// A reader more than `restart` words behind the write side `wr` starts over `back`
        /// words behind it, its frame phase kept; whether it did.
        pub fn restart_if_behind(&mut self, wr: usize, restart: usize, back: usize) -> bool {
            if wr.wrapping_sub(self.rd) <= restart {
                return false;
            }
            self.rd = align_down(wr.wrapping_sub(back), self.phase);
            true
        }

        /// Past `words` (a whole number of frames).
        pub fn advance(&mut self, words: usize) {
            self.rd = self.rd.wrapping_add(words & !(FRAME_WORDS - 1));
            if self.conceal_until.is_some_and(|c| !before(self.rd, c)) {
                self.conceal_until = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::vec;
    use std::vec::Vec;

    #[test]
    fn field_encodings_match_the_ral() {
        use crate::ral::flexio::{SHIFTCTL, TIMCFG, TIMCTL};
        let s = plan::i2s_adc2_shiftctl(false);
        assert_eq!((s & SHIFTCTL::SMOD::mask) >> SHIFTCTL::SMOD::offset, 1);
        assert_eq!((s & SHIFTCTL::PINSEL::mask) >> SHIFTCTL::PINSEL::offset, 29);
        assert_eq!((s & SHIFTCTL::TIMSEL::mask) >> SHIFTCTL::TIMSEL::offset, 1);
        assert_eq!(s & SHIFTCTL::TIMPOL::mask, 0);
        assert_ne!(plan::i2s_adc2_shiftctl(true) & SHIFTCTL::TIMPOL::mask, 0);
        // the other receive shifter differs only in its pin
        let s2 = plan::i2s_adc1_shiftctl(false);
        assert_eq!((s2 & SHIFTCTL::PINSEL::mask) >> SHIFTCTL::PINSEL::offset, 30);
        assert_eq!(s2 & !SHIFTCTL::PINSEL::mask, s & !SHIFTCTL::PINSEL::mask);
        assert_eq!(
            plan::i2s_adc1_shiftctl(true) & !SHIFTCTL::PINSEL::mask,
            plan::i2s_adc2_shiftctl(true) & !SHIFTCTL::PINSEL::mask
        );
        let t = plan::I2S_BCK_TIMCTL;
        assert_eq!((t & TIMCTL::TIMOD::mask) >> TIMCTL::TIMOD::offset, 1);
        assert_eq!((t & TIMCTL::PINSEL::mask) >> TIMCTL::PINSEL::offset, 19);
        assert_eq!((t & TIMCTL::PINCFG::mask) >> TIMCTL::PINCFG::offset, 3);
        let l = plan::I2S_LRCK_TIMCTL;
        assert_eq!((l & TIMCTL::TIMOD::mask) >> TIMCTL::TIMOD::offset, 3);
        assert_eq!((l & TIMCTL::PINSEL::mask) >> TIMCTL::PINSEL::offset, 18);
        let c = plan::I2S_LRCK_TIMCFG;
        assert_eq!((c & TIMCFG::TIMOUT::mask) >> TIMCFG::TIMOUT::offset, 1);
        assert_eq!((c & TIMCFG::TIMDEC::mask) >> TIMCFG::TIMDEC::offset, 0);
        let r = plan::RADIO_TIMCFG;
        assert_eq!((r & TIMCFG::TIMDEC::mask) >> TIMCFG::TIMDEC::offset, 2);
        assert_eq!(
            (plan::RADIO_TIMCTL & TIMCTL::PINSEL::mask) >> TIMCTL::PINSEL::offset,
            1
        );
        assert_eq!(
            (plan::RADIO_SHIFTCTL & SHIFTCTL::PINSEL::mask) >> SHIFTCTL::PINSEL::offset,
            0
        );
    }

    #[test]
    fn both_receive_buffers_in_one_aligned_window() {
        // the DMA reads SHIFTBUFBIS[2] and [3] as one 8-byte window (plan::I2S_DMA_SOURCE_MOD):
        // adjacent, and the first aligned to the window (FlexIO2's base is 4 KB aligned)
        let bis = core::mem::offset_of!(crate::ral::flexio::RegisterBlock, SHIFTBUFBIS);
        assert_eq!(bis, 0x280);
        let first = bis + 4 * plan::I2S_DMA_SHIFTER;
        let second = bis + 4 * plan::I2S_ADC1_SHIFTER;
        assert_eq!(second, first + 4);
        assert_eq!(first % (1 << plan::I2S_DMA_SOURCE_MOD), 0);
        assert_eq!(4 * plan::I2S_WORDS_PER_REQUEST, 1 << plan::I2S_DMA_SOURCE_MOD);
    }

    #[test]
    fn lrck_toggles_on_bck_expiries() {
        // BCK expires every 64 toggles of `BCK_HALF` clocks; LRCK toggles every CMP + 1 clocks
        let bck = plan::i2s_bck_timcmp(clock::BCK_HALF);
        assert_eq!(bck >> 8, 63);
        assert_eq!(bck & 0xFF, clock::BCK_HALF - 1);
        let toggles_per_expiry = (bck >> 8) + 1;
        let expiry_clocks = toggles_per_expiry * ((bck & 0xFF) + 1);
        assert_eq!(plan::i2s_lrck_timcmp(clock::BCK_HALF) + 1, expiry_clocks);
        assert!(plan::i2s_lrck_timcmp(clock::BCK_HALF) <= 0xFFFF);
    }

    #[test]
    fn clock_numbers() {
        let p = clock::PLL3_DIV2;
        assert_eq!(p.flexio_hz(), 80_000_000);
        assert_eq!(p.bck_hz(), 3_076_923);
        assert_eq!(p.fs_millihz(), 48_076_923);
        assert_eq!(p.fs_ppm(), 1602);
        let q = clock::PFD3;
        assert_eq!(q.flexio_hz(), 79_865_546);
        assert_eq!(q.bck_hz(), 3_071_751);
        assert_eq!(q.fs_millihz(), 47_996_121);
        assert_eq!(q.fs_ppm(), -80);
    }

    #[test]
    fn pfd3_is_the_closest_to_3072_khz() {
        // every PFD fraction, root divider and BCK half period with a FlexIO clock of 30 MHz or
        // more: none is closer to 3.072 MHz than PFD3's
        let best = clock::PFD3.bck_hz() as i64 - 3_072_000;
        for frac in 13..=35u64 {
            for div in 1..=256u64 {
                let f = 528_000_000_000 * 18 / frac / div;
                if f < 30_000_000_000 {
                    continue;
                }
                for half in 2..200u64 {
                    let bck = (f / (2 * half * 1000)) as i64;
                    assert!((bck - 3_072_000).abs() >= best.abs());
                }
            }
        }
    }

    #[test]
    fn word_decoding() {
        // a slot s = 0x123456 << 8 (24 bits MSB first, the rest zero), previous slot's LSB 1
        let slot: u32 = 0x0012_3456 << 8;
        let word = (1 << 31) | (slot >> 1);
        assert_eq!(i2s::sample(word, 1), 0x12_3456);
        assert_eq!(i2s::pad_bits(word, 1), 0);
        // a negative sample
        let slot: u32 = ((-5i32 as u32) & 0xFF_FFFF) << 8;
        let word = slot >> 1;
        assert_eq!(i2s::sample(word, 1), -5);
        assert_eq!(i2s::pad_bits(word, 1), 0);
        // read with the wrong alignment, a sample's low bit shows in the pad bits
        let slot: u32 = 0x0000_0001 << 8;
        let word = slot >> 1;
        assert_ne!(i2s::pad_bits(word, 0), 0);
    }

    #[test]
    fn ring_follows_the_address() {
        assert_eq!(ring::advance(0, 0, 16), 0);
        assert_eq!(ring::advance(0, 5, 16), 5);
        assert_eq!(ring::advance(14, 3, 16), 19);
        assert_eq!(ring::advance(16 * 1000 + 7, 7, 16), 16 * 1000 + 7);
        assert_eq!(ring::advance(usize::MAX, 0, 16), 0); // wraps with the word count
    }

    /// The DMA side of the capture, simulated: frame `f`'s word `k` (ADC2 L, ADC1 L, ADC2 R,
    /// ADC1 R) is `f << 2 | k`; `lose` running word counts at which one slot (two words) is not
    /// stored, as a receive overrun does.
    struct Dma {
        ring: Vec<u32>,
        wr: usize,
        next: u32,
        lost_slots: usize,
        pending: bool,
    }

    impl Dma {
        fn new(len: usize) -> Self {
            Dma { ring: vec![0; len], wr: 0, next: 0, lost_slots: 0, pending: false }
        }
        /// One slot (two words) shifted in; stored unless `lose`.
        fn slot(&mut self, lose: bool) {
            for _ in 0..capture::SLOT_WORDS {
                if !lose {
                    let n = self.ring.len();
                    self.ring[self.wr % n] = self.next;
                    self.wr += 1;
                }
                self.next += 1;
            }
            if lose {
                self.lost_slots += 1;
                self.pending = true;
            }
        }
        fn word(&self, i: usize) -> u32 {
            self.ring[i % self.ring.len()]
        }
        /// The hardware's frame phase: the running count of a frame's first word.
        fn phase(&self) -> usize {
            (self.lost_slots * capture::SLOT_WORDS) % capture::FRAME_WORDS
        }
    }

    /// Runs `slots` slots through a reader taking 16-word groups as they come in (backlog
    /// `lag` words), losing the slots at `lose`; the groups it took and concealed.  Every taken
    /// frame is checked: its four words in channel order, frames in sequence between losses.
    fn run_capture(slots: usize, lose: &[usize], lag: usize) -> (usize, usize) {
        const GROUP_WORDS: usize = 16;
        let mut dma = Dma::new(4096);
        let mut r = capture::Reader::new(0, 0);
        let (mut taken, mut concealed) = (0, 0);
        for s in 0..slots {
            dma.slot(lose.contains(&s));
            while dma.wr >= r.rd.wrapping_add(GROUP_WORDS + lag) {
                if core::mem::take(&mut dma.pending) {
                    r.slot_lost(dma.wr, dma.phase());
                }
                if r.usable(r.rd) {
                    for f in 0..GROUP_WORDS / 4 {
                        for k in 0..4 {
                            let w = dma.word(r.rd + 4 * f + k);
                            assert_eq!(w & 3, k as u32, "slot {s}: frame word {k} is channel word {}", w & 3);
                        }
                        let first = dma.word(r.rd + 4 * f);
                        let last = dma.word(r.rd + 4 * f + 3);
                        assert_eq!(last, first + 3, "slot {s}: a frame across a lost slot");
                    }
                    taken += 1;
                } else {
                    concealed += 1;
                }
                r.advance(GROUP_WORDS);
            }
        }
        (taken, concealed)
    }

    #[test]
    fn capture_without_losses_takes_every_group() {
        let (taken, concealed) = run_capture(4000, &[], 0);
        assert_eq!(concealed, 0);
        assert_eq!(taken, 4000 * 2 / 16);
    }

    #[test]
    fn a_lost_slot_never_swaps_left_and_right() {
        // one lost slot (L/R would swap for good), then a second (back), then three in a row
        for lag in [0, 16, 200] {
            let (taken, concealed) = run_capture(20_000, &[1001, 5003, 9000, 9001, 9002], lag);
            // the groups up to the write side at each loss are concealed, no more
            assert!(concealed >= 3 && concealed <= 3 * (1 + (lag + 15) / 16 + 1), "lag {lag}: {concealed} concealed");
            assert!(taken + concealed >= (20_000 * 2 - 10 - lag) / 16 - 1, "lag {lag}: {taken} + {concealed}");
        }
    }

    #[test]
    fn reader_phase_arithmetic() {
        use capture::*;
        assert_eq!(hw_phase(0, false), Some(0));
        assert_eq!(hw_phase(2, true), Some(0));
        assert_eq!(hw_phase(4, true), Some(2));
        assert_eq!(hw_phase(3, true), None);
        assert_eq!(align_down(13, 0), 12);
        assert_eq!(align_down(13, 2), 10);
        assert_eq!(align_down(10, 2), 10);
        assert_eq!(align_down(1, 2), usize::MAX - 1);
        let mut r = Reader::new(100, 0);
        assert_eq!(r.rd, 100);
        assert!(r.slot_lost(130, 2));
        assert_eq!((r.rd, r.phase), (98, 2));
        assert!(!r.usable(114) && r.usable(130));
        assert!(!r.slot_lost(140, 2));
        assert!(Reader::intact(100, 100 + 4096, 4096) && !Reader::intact(100, 100 + 4097, 4096));
        assert!(Reader::intact(usize::MAX - 3, 4000, 4096));
        assert!(r.restart_if_behind(98 + 3000, 2048, 128));
        assert_eq!(r.rd % 4, 2);
        assert!(r.rd <= 98 + 3000 - 128 && r.rd > 98 + 3000 - 128 - 4);
    }

    /// A lost slot's concealment ends once the reader has passed it, however far the running
    /// count goes on: kept, its end read as ahead again half the count later (2^31 words on the
    /// M7, 3.1 h) and the rack concealed every group for the next half (6 h soak, 2026-10-27).
    /// Half of a 64-bit count here; the same arithmetic.
    #[test]
    fn reader_concealment_does_not_come_back_half_a_count_later() {
        use capture::*;
        let half = usize::MAX / 2 + 1;
        // never a lost slot: usable ever after
        let mut r = Reader::new(100, 0);
        assert!(r.usable(100));
        r.advance(half);
        assert!(r.usable(r.rd) && r.usable(r.rd.wrapping_add(64)));
        r.advance(half);
        assert!(r.usable(r.rd));
        // a lost slot at 130: concealed up to it, then never again
        let mut r = Reader::new(100, 0);
        r.slot_lost(130, 0);
        assert!(!r.usable(100) && !r.usable(128) && r.usable(130));
        r.advance(32);
        assert!(r.usable(r.rd));
        r.advance(half);
        assert!(r.usable(r.rd) && r.usable(r.rd.wrapping_add(64)), "concealed again half a count later");
        // two lost slots before the reader reaches the first: the later end holds
        let mut r = Reader::new(100, 0);
        r.slot_lost(130, 0);
        r.slot_lost(200, 0);
        r.slot_lost(150, 0);
        assert!(!r.usable(180) && r.usable(200));
    }

    #[test]
    fn ring_counts_whole_laps_by_the_clock() {
        // address 10 words on, the clock says a lap and 10 words (or a little off): a lap more
        assert_eq!(ring::advance_timed(100, 110, 4096, 4106), 100 + 4096 + 10);
        assert_eq!(ring::advance_timed(100, 110, 4096, 4106 - 900), 100 + 4096 + 10);
        assert_eq!(ring::advance_timed(100, 110, 4096, 4106 + 900), 100 + 4096 + 10);
        // the clock close to the address: no lap
        assert_eq!(ring::advance_timed(100, 110, 4096, 12), 110);
        assert_eq!(ring::advance_timed(100, 110, 4096, 0), 110);
        assert_eq!(ring::advance_timed(100, 4000, 4096, 3700), 4000);
        // three laps and a half
        assert_eq!(ring::advance_timed(0, 2048, 4096, 3 * 4096 + 2048), 3 * 4096 + 2048);
        let mut f = ring::Follow::new(0, u32::MAX - 5);
        // the clock wraps: 10 ticks a word, 4096 + 7 words
        assert_eq!(f.update(7, 4096, (4103 * 10 - 6) as u32, 10), 4103);
        // no clock: as advance
        assert_eq!(f.update(20, 4096, 0, 0), 4096 + 20);
    }

    /// A reader that stops for `stall` slots: it must never take a word the DMA has since
    /// overwritten (the word at running count `i` is `i`, the simulated DMA has no losses).
    fn run_stall(stall: usize) -> (usize, usize, usize) {
        const LEN: usize = 4096;
        const GROUP_WORDS: usize = 16;
        const TICKS: u32 = 10;
        let mut dma = Dma::new(LEN);
        let mut now = 0u32;
        let mut follow = ring::Follow::new(0, now);
        let mut r = capture::Reader::new(0, 0);
        let (mut taken, mut concealed, mut restarts) = (0, 0, 0);
        let mut s = 0;
        while s < 6 * LEN {
            dma.slot(false);
            now = now.wrapping_add(2 * TICKS);
            s += 1;
            if s == 2 * LEN {
                for _ in 0..stall {
                    dma.slot(false);
                    now = now.wrapping_add(2 * TICKS);
                }
            }
            let wr = follow.update(dma.wr % LEN, LEN, now, TICKS);
            assert_eq!(wr, dma.wr);
            if r.restart_if_behind(wr, LEN / 2, 128) {
                restarts += 1;
            }
            while wr >= r.rd.wrapping_add(GROUP_WORDS) {
                let from = r.rd;
                let ok = (0..GROUP_WORDS).all(|k| dma.word(from + k) == (from + k) as u32);
                if capture::Reader::intact(from, wr, LEN) {
                    assert!(ok, "slot {s}: took overwritten words at {from} (DMA at {wr})");
                    taken += 1;
                } else {
                    concealed += 1;
                }
                r.advance(GROUP_WORDS);
            }
        }
        (taken, concealed, restarts)
    }

    #[test]
    fn a_reader_stalled_over_a_lap_takes_no_overwritten_words() {
        for stall in [0, 100, 1000, 2047, 2048, 3000, 4096, 5000, 6144, 9000] {
            let (taken, concealed, restarts) = run_stall(stall);
            assert!(taken > 0);
            if stall < 1024 {
                assert_eq!((concealed, restarts), (0, 0), "stall {stall}");
            } else {
                assert_eq!(restarts, 1, "stall {stall}");
            }
        }
    }
}
