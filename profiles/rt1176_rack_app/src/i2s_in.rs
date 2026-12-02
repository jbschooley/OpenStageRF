// SPDX-License-Identifier: AGPL-3.0-or-later
//! The two PCM1863s' samples out of the FlexIO2 I2S ring (`flexio2`), one 16-frame block (or
//! one 4-frame group) at a time, as four input channels: ADC 1 (LPI2C4, DOUT J801-2 = D30) left
//! and right are 0 and 1, ADC 2 (LPI2C1, DOUT J801-3 = D29, the rack's first single-ADC wiring)
//! 2 and 3.  The Teensy rack's `sai_in::SaiIn` reader over a DMA ring instead of an
//! interrupt-filled one.
//!
//! The write index is the DMA channel's destination address, followed by [`I2sIn::poll_wr`]
//! (`board::flexio::ring::Follow`): the capture task looks far more often than once a ring
//! lap (21.3 ms), and when it did not (a stall), the core's cycle counter tells how many whole
//! laps the address cannot show; a group the DMA overwrote before it was taken is concealed
//! ([`LAPPED`]) and the next block starts over near the write side ([`RESTARTS`]).  A wait for samples yields to the executor and looks again: no interrupt on
//! the audio input at all (DUAL_CORE_PLAN DC2), at the cost of a busy executor, which the USB
//! task's own yield loop makes it anyway.
//!
//! Each DMA request stores ADC 2's word (shifter 2) and then ADC 1's (shifter 3) for one slot,
//! and slots alternate left, right from the first one the DMA stored (LRCK starts low, the left
//! slot; `board::flexio::plan`), so a frame is four words (ADC2 L, ADC1 L, ADC2 R, ADC1 R)
//! starting on a multiple of four at the start.  A receive overrun (a request the DMA missed,
//! counted in [`OVERRUNS`]) loses a slot from the ring, and from there frames start two words
//! later: left and right would swap on both ADCs for good.  The reader resynchronises instead
//! (`board::flexio::capture`): at the first group after an overrun shows (the shifters' error
//! flags, read after each wait) it reads the frame phase off the LRCK line
//! (`flexio2::i2s_phase`), moves onto it, and conceals (zeros on every channel) each group not
//! yet taken up to the write side, which may hold words from either side of the lost slot.  The
//! phase is also checked every [`CHECK_BLOCKS`] blocks without an overrun ([`MISALIGNED`]).
//! Each resynchronisation counts in [`DISCONTINUITIES`], which the one-clock trim (main.rs)
//! takes as a known step, not a clock error.
//!
//! Both ADCs run from the same BCK and LRCK (slave mode), so a frame's four words were sampled
//! in the same LRCK period; that each ADC's output is in the same sample period as the other's
//! after its PLL locks is assumed, not measured.  Each ADC's channels are silence unless the M4
//! found it running (`control.adc1` / `control.adc2`, [`adc_on`]): an ADC that is absent or did
//! not answer gives zeros on its two inputs, the other is unaffected.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use osrf_audio::input::{ChannelBlock, ChannelSource};

use crate::board::flexio::{capture, i2s, ring::Follow};
use crate::flexio2::{self, RING_WORDS};

/// Input channels: two ADCs, two each.
pub const CHANNELS: usize = 4;
/// Words a frame: one per channel.
const FRAME_WORDS: usize = CHANNELS;
/// One block: 16 frames.
const BLOCK_WORDS: usize = osrf_audio::GROUPS_PER_BLOCK * osrf_codec::GROUP * FRAME_WORDS;
const GROUP_WORDS: usize = osrf_codec::GROUP * FRAME_WORDS;
const _: () = assert!(
    FRAME_WORDS == 2 * crate::board::flexio::plan::I2S_WORDS_PER_REQUEST
        && FRAME_WORDS.is_power_of_two()
);
// the DMA's window starts at ADC 2's shifter (RING_TO_CHANNEL's order)
const _: () = assert!(
    crate::board::flexio::plan::I2S_DMA_SHIFTER == crate::board::flexio::plan::I2S_ADC2_SHIFTER
);
/// A reader further behind than this starts over: half the ring, 10.6 ms, as far back as the
/// one-ADC reader allowed (a quarter of its ring twice as long in frames).
const RESTART_WORDS: usize = RING_WORDS / 2;

/// Ring word `k` of a frame -> input channel: ADC2 L, ADC1 L, ADC2 R, ADC1 R (module doc).
const RING_TO_CHANNEL: [usize; FRAME_WORDS] = [2, 0, 3, 1];

/// Whether the M4 found ADC `n` (1 or 2) running (`control.adc1` / `control.adc2`); its channels
/// are zeros otherwise.
pub fn adc_on(n: usize) -> bool {
    let c = &osrf_rt1176_ipc::shared().control;
    let v = if n == 1 { &c.adc1 } else { &c.adc2 };
    v.load(Ordering::Relaxed) == osrf_rt1176_ipc::control::adc::RUNNING
}

/// The left shift that puts a stored word's slot back in place (`board::flexio::i2s`): 1 for the
/// I2S one-bit delay; `OSRF_RACK_I2S_SHIFT=<n>` (bench) if the board shows another alignment.
const SHIFT: u32 = match option_env!("OSRF_RACK_I2S_SHIFT") {
    Some(v) => crate::flexio2::parse_u32(v.as_bytes()),
    None => 1,
};
const _: () = assert!(SHIFT <= 8);

/// Words the DMA has written since `flexio2::start`, followed by [`track`] from the USB task's
/// loop, independent of the reader: the stats line's frame rate and the one-clock acquisition,
/// from the boot on (the capture only starts once the radio is configured).
pub static DMA_WORDS: AtomicUsize = AtomicUsize::new(0);
static TRACK: critical_section::Mutex<core::cell::Cell<Option<Follow>>> =
    critical_section::Mutex::new(core::cell::Cell::new(None));

/// M7 cycles (DWT CYCCNT) a ring word, for counting the laps a late look missed ([`Follow`]);
/// 0 (no lap counting) until [`set_core_hz`].
static CYCLES_PER_WORD: AtomicU32 = AtomicU32::new(0);

/// The M7's clock (counted at boot): the cycles a ring word at the FlexIO2 source's rate.
pub fn set_core_hz(hz: u32) {
    let words_per_s_milli = flexio2::source().fs_millihz() * FRAME_WORDS as u64;
    let c = (hz as u64 * 1000).checked_div(words_per_s_milli).unwrap_or(0);
    CYCLES_PER_WORD.store(c as u32, Ordering::Relaxed);
}

/// The DMA's running word count from a follower, laps included.
fn follow(f: &mut Follow) -> usize {
    f.update(
        flexio2::i2s_dma_pos(),
        RING_WORDS,
        cortex_m::peripheral::DWT::cycle_count(),
        CYCLES_PER_WORD.load(Ordering::Relaxed),
    )
}

/// Follow the DMA ([`DMA_WORDS`], whole laps included: the boot's busy waits of up to 200 ms
/// stall this loop) and collect its and the receive shifter's errors.  Thread mode only (the
/// USB task's loop).
pub fn track() {
    if !flexio2::STARTED.load(Ordering::Relaxed) {
        return;
    }
    critical_section::with(|cs| {
        let t = TRACK.borrow(cs);
        // from the start's word 0, the first look within the first lap (as before the laps)
        let mut f = t
            .get()
            .unwrap_or_else(|| Follow::new(0, cortex_m::peripheral::DWT::cycle_count()));
        let w = follow(&mut f);
        t.set(Some(f));
        DMA_WORDS.store(w, Ordering::Relaxed);
    });
    collect_errors();
}

/// The shifters' and the eDMA's error flags into the counters, and into [`MISSED`] for the
/// reader (the USB task's [`track`] and the reader both look; whoever sees a flag first).
fn collect_errors() {
    let (es, err) = flexio2::errors();
    if es != 0 {
        DMA_ERRORS.fetch_add(1, Ordering::Relaxed);
        LAST_ES.store(es, Ordering::Relaxed);
    }
    if err != 0 {
        OVERRUNS.fetch_add(1, Ordering::Relaxed);
        MISSED.store(true, Ordering::Relaxed);
    }
}

/// A receive overrun seen ([`collect_errors`]) that the reader has not handled yet.  An eDMA
/// error is only counted: the eDMA halts on any error (`flexio2::start`, CR HOE), the radio's
/// channel with it, and the run-phase watchdog resets the chip.
static MISSED: AtomicBool = AtomicBool::new(false);

/// Bench counters, read by the stats task.
pub static BLOCKS: AtomicU32 = AtomicU32::new(0);
pub static WAITED: AtomicU32 = AtomicU32::new(0);
pub static READY: AtomicU32 = AtomicU32::new(0);
/// Reads that found the reader more than a quarter ring behind and started over near the write
/// side.
pub static RESTARTS: AtomicU32 = AtomicU32::new(0);
/// Samples whose bits under the 24-bit value were not zero ([`i2s::pad_bits`]): the word
/// alignment is off (or the ADC sends 32-bit words).  Zero on a good link.  ADC 1's and ADC 2's,
/// each while it is on.
pub static PAD_NONZERO: AtomicU32 = AtomicU32::new(0);
pub static PAD_NONZERO2: AtomicU32 = AtomicU32::new(0);
/// Resynchronisations after an overrun that moved the frame phase; phase checks without an
/// overrun that found it moved; looks at the phase that gave no reading (`flexio2::i2s_phase`);
/// groups concealed (zeros) for a lost slot.
pub static RESYNCS: AtomicU32 = AtomicU32::new(0);
pub static MISALIGNED: AtomicU32 = AtomicU32::new(0);
pub static PHASE_FAILS: AtomicU32 = AtomicU32::new(0);
pub static CONCEALED: AtomicU32 = AtomicU32::new(0);
/// Groups the DMA overwrote (a lap later) before the reader took them: concealed.
pub static LAPPED: AtomicU32 = AtomicU32::new(0);
/// Every step in the reader's position that is not the clocks: a resynchronisation, a restart.
/// The one-clock trim drops a look (or its acquisition) that one fell in.
pub static DISCONTINUITIES: AtomicU32 = AtomicU32::new(0);
/// Blocks between phase checks without an overrun (~85 ms; each check holds interrupts off for
/// two LRCK edges, at most ~32 us).
pub const CHECK_BLOCKS: u32 = 256;
/// Block starts a failed phase reading is retried at, before waiting for the next overrun.
const RECHECKS: u8 = 8;
/// Receive overruns and eDMA errors seen ([`track`], `flexio2::errors`), and the last DMA ES.
pub static OVERRUNS: AtomicU32 = AtomicU32::new(0);
pub static DMA_ERRORS: AtomicU32 = AtomicU32::new(0);
pub static LAST_ES: AtomicU32 = AtomicU32::new(0);
/// The largest |sample| per channel since the last read (24-bit full scale 8388607).
pub static PEAK: [AtomicU32; CHANNELS] = [const { AtomicU32::new(0) }; CHANNELS];
/// The first frame's raw words of the last block by input channel (ADC1 L0, ADC1 R0, ADC2 L0,
/// ADC2 R0), for the log: the raw lines, even while an ADC's channels are silenced.
pub static LAST_WORDS: [AtomicU32; CHANNELS] = [const { AtomicU32::new(0) }; CHANNELS];

/// The least backlog (words) the ring held right after a block was taken, since the last swap:
/// what the one-clock trim (`OSRF_RACK_ONE_CLOCK`, main.rs) holds at a fixed margin.
pub static BACKLOG_MIN: AtomicUsize = AtomicUsize::new(usize::MAX);
/// One clock: a backlog (words left after the next take) the reader skips ahead to once, right
/// after the next take, when it holds more (`usize::MAX`: none asked); the words it dropped go to
/// [`SKIPPED`].  The boot backlog, so that the trim loop starts near its target.
pub static SKIP_TO: AtomicUsize = AtomicUsize::new(usize::MAX);
pub static SKIPPED: AtomicUsize = AtomicUsize::new(0);

pub struct I2sIn {
    /// Words the DMA has written in all (followed lazily, laps counted).
    wr: Follow,
    /// The reader's position and frame phase.
    r: capture::Reader,
    group_waited: bool,
    /// [`adc_on`] for ADC 1 and ADC 2 at the block's start.
    on: [bool; 2],
    /// Blocks since the last phase check, and phase readings still to retry.
    since_check: u32,
    recheck: u8,
    /// A group of this block was overwritten before it was taken.
    lapped: bool,
}

const _: () = assert!(FRAME_WORDS == capture::FRAME_WORDS);

impl I2sIn {
    /// After `flexio2::start`: the reader starts where the DMA is now, on the frame phase the
    /// LRCK line shows (overruns before this moved it).
    pub fn new() -> Self {
        collect_errors();
        MISSED.store(false, Ordering::Relaxed);
        let phase = flexio2::i2s_phase().unwrap_or_else(|| {
            PHASE_FAILS.fetch_add(1, Ordering::Relaxed);
            0
        });
        let wr = flexio2::i2s_dma_pos();
        I2sIn {
            wr: Follow::new(wr, cortex_m::peripheral::DWT::cycle_count()),
            r: capture::Reader::new(wr, phase),
            group_waited: false,
            on: [false; 2],
            since_check: 0,
            recheck: 0,
            lapped: false,
        }
    }

    /// After a wait, before the words are taken: an overrun since the last look means a slot
    /// was lost before the write side: read the phase, move onto it, conceal up to there.
    fn check_lost(&mut self) {
        collect_errors();
        if !MISSED.swap(false, Ordering::Relaxed) {
            return;
        }
        DISCONTINUITIES.fetch_add(1, Ordering::Relaxed);
        let phase = match flexio2::i2s_phase() {
            Some(p) => p,
            None => {
                PHASE_FAILS.fetch_add(1, Ordering::Relaxed);
                self.recheck = RECHECKS;
                self.r.phase
            }
        };
        let wr = self.poll_wr();
        if self.r.slot_lost(wr, phase) {
            RESYNCS.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// At a block's start, every [`CHECK_BLOCKS`] (or while a reading is owed): the phase
    /// without an overrun.
    fn check_phase(&mut self) {
        self.since_check += 1;
        if self.since_check < CHECK_BLOCKS && self.recheck == 0 {
            return;
        }
        self.since_check = 0;
        match flexio2::i2s_phase() {
            Some(p) => {
                self.recheck = 0;
                if p != self.r.phase {
                    MISALIGNED.fetch_add(1, Ordering::Relaxed);
                    DISCONTINUITIES.fetch_add(1, Ordering::Relaxed);
                    let wr = self.poll_wr();
                    self.r.slot_lost(wr, p);
                }
            }
            None => {
                PHASE_FAILS.fetch_add(1, Ordering::Relaxed);
                self.recheck = self.recheck.saturating_sub(1);
            }
        }
    }

    /// The DMA's write count now.
    fn poll_wr(&mut self) -> usize {
        follow(&mut self.wr)
    }

    /// A block's start: a reader that fell more than [`RESTART_WORDS`] behind starts over two
    /// blocks behind the write side (frame alignment kept).
    fn block_start(&mut self) {
        let wr = self.poll_wr();
        if self.r.restart_if_behind(wr, RESTART_WORDS, 2 * BLOCK_WORDS) {
            RESTARTS.fetch_add(1, Ordering::Relaxed);
            DISCONTINUITIES.fetch_add(1, Ordering::Relaxed);
        }
        self.check_phase();
        self.lapped = false;
        self.on = [adc_on(1), adc_on(2)];
    }

    /// Until the ring holds `words` from the block's start; whether it had to wait.
    async fn wait_for(&mut self, words: usize) -> bool {
        let mut waited = false;
        while self.poll_wr().wrapping_sub(self.r.rd) < words {
            waited = true;
            // Cooperative M7 audio executor: control transactions run on M4.
            embassy_futures::yield_now().await;
        }
        waited
    }

    /// Groups `from..to` of the block into `out` (the four channels; an ADC's zeros while it
    /// is off; every channel's zeros in a group concealed for a lost slot).
    /// A group whose words the DMA overwrote before or while it was taken (the write count
    /// read after the copy) is concealed too.
    fn copy_groups(&mut self, out: &mut [ChannelBlock], from: usize, to: usize) {
        for g in from..to {
            let at = self.r.rd.wrapping_add(g * GROUP_WORDS);
            let mut usable = self.r.usable(at);
            if usable {
                self.copy_frames(out, g * osrf_codec::GROUP, (g + 1) * osrf_codec::GROUP);
                if !capture::Reader::intact(at, self.poll_wr(), RING_WORDS) {
                    usable = false;
                    LAPPED.fetch_add(1, Ordering::Relaxed);
                    if !core::mem::replace(&mut self.lapped, true) {
                        DISCONTINUITIES.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            if !usable {
                CONCEALED.fetch_add(1, Ordering::Relaxed);
                for ch in out.iter_mut().take(CHANNELS) {
                    ch[g] = [0; osrf_codec::GROUP];
                }
            }
        }
    }

    /// Frames `from..to` of the block into `out` (the four channels; an ADC's zeros while it is
    /// off).
    fn copy_frames(&self, out: &mut [ChannelBlock], from: usize, to: usize) {
        let mut peak = [0u32; CHANNELS];
        let (mut bad, mut bad2) = (0u32, 0u32);
        for f in from..to {
            let (g, i) = (f / osrf_codec::GROUP, f % osrf_codec::GROUP);
            let at = self.r.rd.wrapping_add(FRAME_WORDS * f);
            for (k, ch) in RING_TO_CHANNEL.into_iter().enumerate() {
                let adc2 = ch >= 2;
                if !self.on[adc2 as usize] {
                    out[ch][g][i] = 0;
                    continue;
                }
                let w = flexio2::i2s_word(at + k);
                let s = i2s::sample(w, SHIFT);
                let pad = (i2s::pad_bits(w, SHIFT) != 0) as u32;
                if adc2 {
                    bad2 += pad;
                } else {
                    bad += pad;
                }
                peak[ch] = peak[ch].max(s.unsigned_abs());
                out[ch][g][i] = s;
            }
        }
        for (p, v) in PEAK.iter().zip(peak) {
            p.fetch_max(v, Ordering::Relaxed);
        }
        if bad != 0 {
            PAD_NONZERO.fetch_add(bad, Ordering::Relaxed);
        }
        if bad2 != 0 {
            PAD_NONZERO2.fetch_add(bad2, Ordering::Relaxed);
        }
    }

    fn block_end(&mut self, waited: bool) {
        if waited {
            WAITED.fetch_add(1, Ordering::Relaxed);
        } else {
            READY.fetch_add(1, Ordering::Relaxed);
        }
        for (k, ch) in RING_TO_CHANNEL.into_iter().enumerate() {
            LAST_WORDS[ch].store(flexio2::i2s_word(self.r.rd.wrapping_add(k)), Ordering::Relaxed);
        }
        BLOCKS.fetch_add(1, Ordering::Relaxed);
        self.r.advance(BLOCK_WORDS);
        let mut after = self.poll_wr().wrapping_sub(self.r.rd);
        // measured where the trim loop measures (after a take), so the skip lands on its target
        let to = SKIP_TO.swap(usize::MAX, Ordering::Relaxed);
        if to != usize::MAX {
            let drop = after.saturating_sub(to) & !(FRAME_WORDS - 1);
            self.r.advance(drop);
            after -= drop;
            SKIPPED.fetch_add(drop, Ordering::Relaxed);
        }
        BACKLOG_MIN.fetch_min(after, Ordering::Relaxed);
    }
}

impl ChannelSource for I2sIn {
    type Error = core::convert::Infallible;
    fn channels(&self) -> usize {
        CHANNELS
    }
    async fn read_channels(&mut self, out: &mut [ChannelBlock]) -> Result<(), Self::Error> {
        self.block_start();
        let waited = self.wait_for(BLOCK_WORDS).await;
        self.check_lost();
        self.copy_groups(out, 0, osrf_audio::GROUPS_PER_BLOCK);
        self.block_end(waited);
        Ok(())
    }
    /// D49 S3: a group as soon as its 4 frames are in the ring.
    async fn read_channels_group(
        &mut self,
        g: usize,
        out: &mut [ChannelBlock],
    ) -> Result<(), Self::Error> {
        if g == 0 {
            self.block_start();
            self.group_waited = false;
        }
        self.group_waited |= self.wait_for((g + 1) * GROUP_WORDS).await;
        self.check_lost();
        self.copy_groups(out, g, g + 1);
        if g + 1 == osrf_audio::GROUPS_PER_BLOCK {
            self.block_end(self.group_waited);
        }
        Ok(())
    }
}
