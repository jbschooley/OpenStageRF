// SPDX-License-Identifier: AGPL-3.0-or-later
//! PIO I2S in **slave** mode: the codec drives BCLK and LRCLK, two state
//! machines shift data in and out on those clocks, DMA moves 32-bit words
//! a block at a time.
//!
//! Format: I2S, 64 × Fs bit clock (32 bit slots), 24-bit data MSB-first
//! one BCLK after each LRCLK edge, LRCLK low = left.  Both programs wait
//! for the LRCLK edge that starts every slot and then move 31 bits: the
//! slot's bit 31 (the sample's MSB, on the second rising BCLK after the
//! edge) down to bit 1.  Re-synchronising on every edge means a spurious
//! BCLK edge costs one sample, not the alignment for good: on the bench
//! (breadboard jumpers, 2026-09-13) one frame in ~2000 carried 33 BCLK
//! rising edges instead of 32, and the earlier free-running programs went
//! out of step within milliseconds.  Received words carry the sample in
//! bits 31..8 and a left/right marker in bit 0; transmitted words are the
//! sample in bits 31..8, of which 31 bits go out.  [`osrf_audio::MixBlock`]
//! samples are 24-bit in an `i32`.
//!
//! Checked on hardware 2026-09-13 through the SGTL5000's digital loopback
//! (`pico2_i2s_loop`).

use embassy_rp::dma::{AnyChannel, Channel};
use embassy_rp::interrupt;
use embassy_rp::gpio::Pull;
use embassy_rp::peripherals::PIO0;
use embassy_rp::pio::{
    Common, Config, Direction, FifoJoin, PioPin, ShiftConfig, ShiftDirection, StateMachine,
};
use embassy_rp::Peri;
use osrf_audio::io::{AudioSink, AudioSource};
use osrf_audio::{MixBlock, GROUPS_PER_BLOCK};
use osrf_codec::GROUP;

/// Words per block: 16 stereo frames.
const WORDS: usize = GROUPS_PER_BLOCK * GROUP * 2;

pub struct I2sSlave {
    pub input: I2sIn,
    pub output: I2sOut,
}

pub struct I2sIn {
    sm: StateMachine<'static, PIO0, 0>,
    dma: Peri<'static, AnyChannel>,
}

pub struct I2sOut {
    _sm: StateMachine<'static, PIO0, 1>,
    /// Two DMA channels that chain to each other: while one feeds the FIFO
    /// the other is armed with the next block, so a late re-arm (interrupts
    /// masked by a logging critical section, a slow task) has a whole block
    /// of slack instead of the FIFO's 83 µs.  One channel with an 8-word
    /// FIFO left ~430 µs between playback receives before the output broke,
    /// and the 20 s statistics burst broke it every time (2026-09-27).
    /// The blocks wait in [`OUT_RING`]; the completion interrupt arms the
    /// next one itself, so no task sits between the audio task and the DAC
    /// (the playback task and its executor cost ~36 us a block, 2026-09-28).
    _ch: [Peri<'static, AnyChannel>; 2],
    /// A block written in part (D49): its slot, the part count it was filled at, and when
    /// (us) its first frame plays, so later groups go into the same buffer and are known in
    /// time or not.
    part: Option<(usize, u32, u64)>,
}

/// Converted blocks waiting for the DAC, oldest first: written by the
/// audio task, armed and retired by the DMA interrupt.  Six slots: two in
/// the DMA (playing, queued) and four waiting, the ~2 ms of slack that
/// stopped the ticks.
const SLOTS: usize = 2;
/// Each block goes to the DMA as two parts, a head and a tail of `TAIL_FRAMES` frames, and the
/// next block is taken when only the tail is left to play: it waits the tail before it
/// starts, not a whole block queued ahead of it.  The price is the refill deadline, the tail
/// plus the FIFO's 4 frames, not a block plus the FIFO.  `OSRF_PACK_DAC_TAIL` at build:
/// 8 frames (the default: 167 us of wait, a ~250 us deadline), 4, 12, or 16 for the old ring
/// (take at a block's completion).  With the DAC trim on microseconds of slack, 6-minute
/// runs (2026-09-30): 8 frames, first sample 1.21-1.41 ms after arrival and 0 DAC stalls in
/// two runs; 16, 1.42-1.54 ms and 0; 4, 1.16-1.34 ms but 4-5 stalls a run, each with the
/// refill ~115 us after its interrupt (35 us usually) against a ~165 us deadline.
const TAKE_TO_START_FRAMES_: usize = match option_env!("OSRF_PACK_DAC_TAIL") {
    Some(v) if v.len() == 1 && v.as_bytes()[0] == b'4' => 4,
    Some(v) if v.len() == 2 && v.as_bytes()[0] == b'1' && v.as_bytes()[1] == b'2' => 12,
    Some(v) if v.len() == 2 && v.as_bytes()[0] == b'1' && v.as_bytes()[1] == b'6' => 16,
    _ => 8,
};
const TAIL_FRAMES: usize = if TAKE_TO_START_FRAMES_ == 16 { 4 } else { TAKE_TO_START_FRAMES_ };
/// Parts written but not played at which the ring is full: the playing block's tail (or, the
/// old ring, a whole block).
const FULL_PARTS: u32 = if TAKE_TO_START_FRAMES_ == 16 { 3 } else { 2 };
const TAIL_WORDS: usize = TAIL_FRAMES * 2;
/// How long (frames) a block taken for the DAC waits before its first sample goes out: the
/// playing block's tail, or with the default the whole block queued ahead of it.
pub const TAKE_TO_START_FRAMES: usize = TAKE_TO_START_FRAMES_;
const HEAD_WORDS: usize = WORDS - TAIL_WORDS;
/// The most frames one block's head leaves out for [`OUT_DROP_FRAMES`]: two of its frames are
/// always played.
pub const MAX_DROP_FRAMES: u32 = (HEAD_WORDS / 2 - 2) as u32;
/// Frames still to leave out of the next blocks' heads (the DAC trim's start step): each such
/// block ends, and every later one starts, that much earlier, at most [`MAX_DROP_FRAMES`] a
/// block.  Taken at a write.
pub static OUT_DROP_FRAMES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// The frames each ring slot's head leaves out (set at its write, read when it is armed).
static SLOT_DROP: [core::sync::atomic::AtomicU32; SLOTS] = [const { core::sync::atomic::AtomicU32::new(0) }; SLOTS];
/// Take up to a block's worth of [`OUT_DROP_FRAMES`] for `slot`.
fn take_drop(slot: usize) -> u32 {
    use core::sync::atomic::Ordering::Relaxed;
    let d = OUT_DROP_FRAMES.load(Relaxed).min(MAX_DROP_FRAMES);
    if d > 0 {
        OUT_DROP_FRAMES.fetch_sub(d, Relaxed);
    }
    SLOT_DROP[slot].store(d, Relaxed);
    d
}
struct OutRing(core::cell::UnsafeCell<[[u32; WORDS]; SLOTS]>);
// SAFETY: slot `filled % SLOTS` is written by the audio task before `FILLED` advances, read
// by the DMA after `arm_next` programmed it, and free again once `DONE` passes it.
unsafe impl Sync for OutRing {}
static OUT_RING: OutRing = OutRing(core::cell::UnsafeCell::new([[0; WORDS]; SLOTS]));
/// Parts (two a block: head, tail) written into the ring, armed into a DMA channel, and
/// played out (the completion interrupt counts them from INTS1).  Part k always goes to
/// channel k % 2 -- heads to the first, tails to the second -- so at most two are armed
/// ahead of DONE.  The channel registers cannot tell "armed, not started" from "finished" on
/// the RP2350 (TRANS_COUNT reads the live count, loaded from the reload value only on
/// trigger), so the counters are the truth (2026-09-28: a register-based free test
/// overwrote queued blocks).
static FILLED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static ARMED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static DONE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Parts armed but not played out (0, 1 or 2).
fn in_flight() -> u32 {
    use core::sync::atomic::Ordering::Relaxed;
    ARMED.load(Relaxed).wrapping_sub(DONE.load(Relaxed))
}
/// The two channels' numbers, for the interrupt.
static OUT_CH: [core::sync::atomic::AtomicU8; 2] = [core::sync::atomic::AtomicU8::new(0), core::sync::atomic::AtomicU8::new(0)];
/// Blocks played (a bench counter to swap out), and PIO TX stalls so far (the FIFO ran
/// empty: an output gap).
pub static OUT_BLOCKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static OUT_STALLS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: when (ms) the completion interrupt last saw a stall.
pub static OUT_STALL_LAST_MS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: cycles in the completion interrupt.
pub static OUT_ISR_CYCLES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: interrupts that found both channels idle (the interrupt came more than a block
/// late, so the chain broke) and interrupts that found no block waiting (the ring ran empty).
pub static OUT_LATE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static OUT_EMPTY: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: when (ms) the interrupt last found the ring empty, and the longest time (us) from a
/// completion to the audio task's next block landing in the ring, with when (ms).
pub static OUT_EMPTY_LAST_MS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static OUT_WAKE_LAT_MAX_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static OUT_WAKE_LAT_MAX_AT_MS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: completion-to-`ready()`-return latency of a waiter: max, sum and count.
pub static OUT_READY_LAT_MAX_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static OUT_READY_LAT_SUM_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static OUT_READY_WAITS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Arm the oldest filled, unarmed part into a free channel, chaining the
/// busy one to it (or starting it when nothing plays).  Call with
/// interrupts off: the interrupt calls it too.
fn arm_next() {
    use core::sync::atomic::Ordering::*;
    loop {
        let filled = FILLED.load(Acquire);
        let armed = ARMED.load(Relaxed);
        let ahead = armed.wrapping_sub(DONE.load(Relaxed));
        if armed == filled || ahead >= 2 {
            return; // nothing waiting, or one playing and one queued
        }
        let chans = [OUT_CH[0].load(Relaxed) as usize, OUT_CH[1].load(Relaxed) as usize];
        let n = (armed % 2) as usize;
        let other = 1 - n;
        let me = chans[n] as u8;
        let slot = (armed / 2) as usize % SLOTS;
        let (offset, count) = if armed % 2 == 0 {
            let d = 2 * SLOT_DROP[slot].load(Relaxed) as usize;
            (d, HEAD_WORDS - d)
        } else {
            (HEAD_WORDS, TAIL_WORDS)
        };
        let r = rp_pac::DMA.ch(chans[n]);
        // SAFETY: the slot's words are complete (FILLED was advanced after them)
        let src = unsafe { (*OUT_RING.0.get())[slot].as_ptr().add(offset) };
        r.read_addr().write_value(src as u32);
        r.write_addr().write_value(rp_pac::PIO0.txf(1).as_ptr() as u32);
        r.trans_count().write(|w| {
            w.set_mode(0.into());
            w.set_count(count as u32);
        });
        core::sync::atomic::compiler_fence(SeqCst);
        let mut ctrl = rp_pac::dma::regs::CtrlTrig(0);
        ctrl.set_treq_sel(rp_pac::dma::vals::TreqSel::from(1)); // PIO0 SM1 TX
        ctrl.set_data_size(rp_pac::dma::vals::DataSize::SIZE_WORD);
        ctrl.set_incr_read(true);
        ctrl.set_incr_write(false);
        ctrl.set_chain_to(me); // no chain until the next block is armed
        ctrl.set_en(true);
        r.al1_ctrl().write_value(ctrl.0);
        core::sync::atomic::compiler_fence(SeqCst);
        ARMED.store(armed.wrapping_add(1), Relaxed);
        if ahead == 1 {
            // the other channel owns the block before this one: it chains to this one when
            // it completes.  If it has already completed (its interrupt not yet taken) the
            // chain never fires, so start this one here.
            let o = rp_pac::DMA.ch(chans[other]);
            let mut oc = o.ctrl_trig().read();
            oc.set_chain_to(me);
            o.al1_ctrl().write_value(oc.0);
            if !o.ctrl_trig().read().busy() && !r.ctrl_trig().read().busy() {
                rp_pac::DMA.multi_chan_trigger().write(|w| w.0 = 1 << me);
            }
        } else {
            // nothing plays (start-up, or the stream ran dry): start it now
            rp_pac::DMA.multi_chan_trigger().write(|w| w.0 = 1 << me);
        }
    }
}

impl I2sSlave {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        common: &mut Common<'static, PIO0>,
        mut sm_in: StateMachine<'static, PIO0, 0>,
        mut sm_out: StateMachine<'static, PIO0, 1>,
        dma_in: Peri<'static, impl Channel>,
        dma_out: Peri<'static, impl Channel>,
        dma_out2: Peri<'static, impl Channel>,
        sd_in: Peri<'static, impl PioPin>,
        bclk: Peri<'static, impl PioPin>,
        lrclk: Peri<'static, impl PioPin>,
        sd_out: Peri<'static, impl PioPin>,
    ) -> Self {
        let mut sd_in = common.make_pio_pin(sd_in);
        sd_in.set_pull(Pull::Down);
        let bclk = common.make_pio_pin(bclk);
        let lrclk = common.make_pio_pin(lrclk);
        let sd_out = common.make_pio_pin(sd_out);
        // the data line to the codec drives a jumper beside the radio: slow edges, low drive
        crate::quiet_pad(11);

        // Receiver.  IN base = SD (pin 0); BCLK is pin 1 and LRCLK pin 2
        // relative to it (GPIO 8, 9, 10).  All three go in the IN group:
        // the HAL sets the RP2350's IN_COUNT to the group's size and a pin
        // past it reads as 0, so `wait 1 pin 2` would never return.
        // Per slot: the LRCLK edge, skip the first rising BCLK (the previous
        // slot's last bit), then sample 31 rising edges.
        // Each word ends with a marker bit, 1 for a left slot and 0 for a
        // right one, so [`I2sIn::read_block`] can tell where a block starts
        // in the word stream (the FIFO has been filling since the state
        // machine started, and it may be a right word that comes out first).
        let in_prg = pio::pio_asm!(
            "    set y, 1",
            ".wrap_target",
            "    wait 1 pin 2",
            "    wait 0 pin 2", // LRCLK falling edge: left slot
            "    wait 1 pin 1", // first rising BCLK: not ours
            "    set x, 30",
            "lbit:",
            "    wait 0 pin 1",
            "    wait 1 pin 1", // rising BCLK: data valid
            "    in pins, 1",
            "    jmp x-- lbit",
            "    in y, 1", // left marker; the word is full, autopush
            "    wait 1 pin 2", // LRCLK rising edge: right slot
            "    wait 1 pin 1",
            "    set x, 30",
            "rbit:",
            "    wait 0 pin 1",
            "    wait 1 pin 1",
            "    in pins, 1",
            "    jmp x-- rbit",
            "    in null, 1", // right marker
            ".wrap",
        );
        let in_loaded = common.load_program(&in_prg.program);
        let mut cfg = Config::default();
        cfg.use_program(&in_loaded, &[]);
        cfg.set_in_pins(&[&sd_in, &bclk, &lrclk]);
        cfg.shift_in = ShiftConfig {
            threshold: 32,
            direction: ShiftDirection::Left,
            auto_fill: true,
        };
        cfg.fifo_join = FifoJoin::RxOnly;
        sm_in.set_config(&cfg);
        sm_in.set_pin_dirs(Direction::In, &[&sd_in, &bclk, &lrclk]);

        if I2S_MASTER {
            // Bench (OSRF_PACK_I2S_MASTER=1): the pack drives BCLK (GPIO 9) and LRCLK
            // (GPIO 10) itself, for an I2S slave with no clock of its own (a teslaux car
            // board recording the pack into the Mac for a latency measurement).  teslaux's
            // `master_tx`, which drives the rack's SAI from the USB bridge: 64 BCLK a frame,
            // two PIO cycles a bit, the word clock one bit early (I2S), LRCLK low = left.
            // Side-set bit 0 = BCLK, bit 1 = LRCLK.  The rate is set by the state machine's
            // clock divider ([`set_master_rate_ppm`]).
            let prg = pio::pio_asm!(
                ".side_set 2",
                "    set x, 30      side 0b01",
                "left_data:",
                "    out pins, 1    side 0b00",
                "    jmp x-- left_data side 0b01",
                "    out pins, 1    side 0b10",
                "    set x, 30      side 0b11",
                "right_data:",
                "    out pins, 1    side 0b10",
                "    jmp x-- right_data side 0b11",
                "    out pins, 1    side 0b00",
            );
            let loaded = common.load_program(&prg.program);
            let mut cfg = Config::default();
            cfg.use_program(&loaded, &[&bclk, &lrclk]);
            cfg.set_out_pins(&[&sd_out]);
            cfg.shift_out = ShiftConfig {
                threshold: 32,
                direction: ShiftDirection::Left,
                auto_fill: true,
            };
            cfg.fifo_join = FifoJoin::TxOnly;
            sm_out.set_config(&cfg);
            sm_out.set_pin_dirs(Direction::Out, &[&sd_out, &bclk, &lrclk]);
            crate::quiet_pad(9);
            crate::quiet_pad(10);
            set_master_rate_ppm(0);
            sm_in.set_enable(false);
            // not yet: an SGTL5000 still wired and still set up as master from an earlier
            // image drives 9 and 10 until it is told otherwise (it has no reset line); the
            // profile does that, then calls `start_master`
            sm_out.set_enable(false);
            return I2sSlave::finish(sm_in, sm_out, dma_in.into(), dma_out.into(), dma_out2.into());
        }

        // Transmitter.  IN base = BCLK (pin 0), LRCLK pin 1; OUT base = SD out.
        // Per slot: the LRCLK edge, then a bit after each of the next 31
        // falling BCLK edges (the receiver takes the MSB on the second
        // rising edge).  The loop ends right after the last bit goes out,
        // half a BCLK before the LRCLK edge that ends the slot, so the
        // waits for that edge cannot race it and miss a slot.
        let out_prg = pio::pio_asm!(
            ".wrap_target",
            "    wait 1 pin 1",
            "    wait 0 pin 1", // LRCLK falling edge: left slot
            "    set x, 30",
            "lbit:",
            "    wait 1 pin 0", // codec samples on the rising edge
            "    wait 0 pin 0", // change after the falling edge
            "    out pins, 1",
            "    jmp x-- lbit",
            "    wait 1 pin 1", // LRCLK rising edge: right slot
            "    set x, 30",
            "rbit:",
            "    wait 1 pin 0",
            "    wait 0 pin 0",
            "    out pins, 1",
            "    jmp x-- rbit",
            ".wrap",
        );
        let out_loaded = common.load_program(&out_prg.program);
        let mut cfg = Config::default();
        cfg.use_program(&out_loaded, &[]);
        cfg.set_in_pins(&[&bclk, &lrclk]);
        cfg.set_out_pins(&[&sd_out]);
        cfg.shift_out = ShiftConfig {
            threshold: 31,
            direction: ShiftDirection::Left,
            auto_fill: true,
        };
        cfg.fifo_join = FifoJoin::TxOnly;
        sm_out.set_config(&cfg);
        sm_out.set_pin_dirs(Direction::Out, &[&sd_out]);

        sm_in.set_enable(true);
        sm_out.set_enable(true);
        I2sSlave::finish(sm_in, sm_out, dma_in.into(), dma_out.into(), dma_out2.into())
    }
    fn finish(
        sm_in: StateMachine<'static, PIO0, 0>,
        sm_out: StateMachine<'static, PIO0, 1>,
        dma_in: Peri<'static, AnyChannel>,
        dma_out: Peri<'static, AnyChannel>,
        dma_out2: Peri<'static, AnyChannel>,
    ) -> Self {
        I2sSlave {
            input: I2sIn {
                sm: sm_in,
                dma: dma_in,
            },
            output: {
                let ch: [Peri<'static, AnyChannel>; 2] = [dma_out, dma_out2];
                // completions of these two channels raise DMA_IRQ_1 (the HAL owns DMA_IRQ_0),
                // and no longer DMA_IRQ_0: the HAL enables every channel there and its handler
                // clears the raw completion flags, so ours read as none (2026-09-28)
                let mask = (1u32 << ch[0].number()) | (1u32 << ch[1].number());
                rp_pac::DMA.inte(0).write_value(rp_pac::DMA.inte(0).read() & !mask);
                rp_pac::DMA.inte(1).write_value(rp_pac::DMA.inte(1).read() | mask);
                use embassy_rp::interrupt::InterruptExt;
                embassy_rp::interrupt::DMA_IRQ_1.set_priority(embassy_rp::interrupt::Priority::P1);
                unsafe { embassy_rp::interrupt::DMA_IRQ_1.enable() };
                OUT_CH[0].store(ch[0].number(), core::sync::atomic::Ordering::Relaxed);
                OUT_CH[1].store(ch[1].number(), core::sync::atomic::Ordering::Relaxed);
                I2sOut { _sm: sm_out, _ch: ch, part: None }
            },
        }
    }
}

impl AudioSource for I2sIn {
    type Error = core::convert::Infallible;
    /// A block must start on a left word (marker bit 0 set); if the stream
    /// is a word out of step, one word is dropped and the block read again.
    async fn read_block(&mut self, out: &mut MixBlock) -> Result<(), Self::Error> {
        let mut words = [0u32; WORDS];
        loop {
            self.sm
                .rx()
                .dma_pull(self.dma.reborrow(), &mut words, false)
                .await;
            if words[0] & 1 == 1 {
                break;
            }
            let _ = self.sm.rx().wait_pull().await;
        }
        for g in 0..GROUPS_PER_BLOCK {
            for i in 0..GROUP {
                let f = g * GROUP + i;
                out.left[g][i] = (words[2 * f] as i32) >> 8;
                out.right[g][i] = (words[2 * f + 1] as i32) >> 8;
            }
        }
        Ok(())
    }
}

/// Woken from `DMA_IRQ_1` when an output channel completes a block.
static OUT_WAKER: embassy_sync::waitqueue::AtomicWaker = embassy_sync::waitqueue::AtomicWaker::new();

#[interrupt]
unsafe fn DMA_IRQ_1() {
    use core::sync::atomic::Ordering::*;
    let c0 = unsafe { core::ptr::read_volatile(0xE000_1004 as *const u32) };
    let ints = rp_pac::DMA.ints(1).read();
    rp_pac::DMA.ints(1).write_value(ints);
    let mask = (1u32 << OUT_CH[0].load(Relaxed)) | (1u32 << OUT_CH[1].load(Relaxed));
    let done = (ints & mask).count_ones();
    DONE.fetch_add(done, Release);
    // a block is played when its tail is (the second channel's)
    OUT_BLOCKS.fetch_add((ints >> OUT_CH[1].load(Relaxed)) & 1, Relaxed);
    if in_flight() == 0 {
        OUT_LATE.fetch_add(1, Relaxed);
    }
    if ARMED.load(Relaxed) == FILLED.load(Relaxed) {
        OUT_EMPTY.fetch_add(1, Relaxed);
        OUT_EMPTY_LAST_MS.store((embassy_time::Instant::now().as_micros() / 1000) as u32, Relaxed);
    }
    // the FIFO ran empty since the last look: an output gap (FDEBUG TXSTALL, SM1)
    let fdebug = rp_pac::PIO0.fdebug().read();
    if fdebug.txstall() & (1 << 1) != 0 {
        rp_pac::PIO0.fdebug().write(|w| w.set_txstall(1 << 1));
        if DONE.load(Relaxed) > 4 {
            OUT_STALLS.fetch_add(1, Relaxed);
            OUT_STALL_LAST_MS.store((embassy_time::Instant::now().as_micros() / 1000) as u32, Relaxed);
        }
    }
    // bench: the gap between completions (the DAC clock makes them 333 us apart; more means
    // this interrupt was held off, or the chain broke) and the time of this one
    let now = embassy_time::Instant::now().as_micros() as u32;
    if ints & (1u32 << OUT_CH[0].load(Relaxed)) != 0 {
        HEAD_DONE_AT.store(now, Relaxed);
    }
    let last = OUT_IRQ_AT.swap(now, Relaxed);
    if last != 0 {
        OUT_IRQ_GAP_MAX.fetch_max(now.wrapping_sub(last), Relaxed);
    }
    arm_next();
    OUT_WAKER.wake();
    OUT_ISR_CYCLES.fetch_add(unsafe { core::ptr::read_volatile(0xE000_1004 as *const u32) }.wrapping_sub(c0), Relaxed);
}
/// Output stalls the sink recovered from (the codec's clock gone for 20 ms), and when the
/// last one was (ms); each sets [`CODEC_REINIT`] for whoever owns the codec.
pub static OUT_RECOVERIES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static OUT_RECOVERY_LAST_MS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Set by a stall recovery: the codec should be initialised again (its I2S clock stopped).
pub static CODEC_REINIT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

impl I2sOut {
    /// Abort both output DMA channels, clear the PIO's FIFO and restart its state machine,
    /// and forget the ring's contents, so the next write starts the output from nothing.
    fn recover(&mut self) {
        use core::sync::atomic::Ordering::*;
        cortex_m::interrupt::free(|_| {
            let mask = (1u32 << OUT_CH[0].load(Relaxed)) | (1u32 << OUT_CH[1].load(Relaxed));
            rp_pac::DMA.chan_abort().write(|w| w.0 = mask);
            while rp_pac::DMA.chan_abort().read().0 & mask != 0 {}
            for k in 0..2 {
                let r = rp_pac::DMA.ch(OUT_CH[k].load(Relaxed) as usize);
                let mut c = r.ctrl_trig().read();
                c.set_en(false);
                r.al1_ctrl().write_value(c.0);
            }
            rp_pac::DMA.ints(1).write_value(mask);
            self._sm.clear_fifos();
            self._sm.restart();
            FILLED.store(0, Relaxed);
            ARMED.store(0, Relaxed);
            DONE.store(0, Release);
            OUT_RECOVERIES.fetch_add(1, Relaxed);
            OUT_RECOVERY_LAST_MS.store((embassy_time::Instant::now().as_micros() / 1000) as u32, Relaxed);
            CODEC_REINIT.store(true, Relaxed);
        });
    }
}

/// Bench: the pack is the I2S master (`OSRF_PACK_I2S_MASTER=1` at build) instead of the
/// SGTL5000 -- see [`I2sSlave::new`].
pub const I2S_MASTER: bool = match option_env!("OSRF_PACK_I2S_MASTER") {
    Some(v) => v.len() == 1 && v.as_bytes()[0] == b'1',
    None => false,
};

/// As I2S master: run the frame clock at 48 kHz × (1 + ppm·10⁻⁶).  Two PIO cycles a bit,
/// 64 bits a frame; the divider's 8-bit fraction makes the steps ~120 ppm (the trim loop
/// dithers between them).
/// As I2S master: start driving BCLK/LRCLK/data (state machine 1 of PIO0), once nothing
/// else drives them.
pub fn start_master() {
    rp_pac::PIO0.ctrl().modify(|w| w.set_sm_enable(w.sm_enable() | (1 << 1)));
}

pub fn set_master_rate_ppm(ppm: i32) {
    let hz = 48_000.0f64 * (1.0 + ppm as f64 * 1e-6) * 128.0;
    let div = crate::SYS_HZ as f64 / hz;
    let int = div as u32;
    let frac = ((div - int as f64) * 256.0) as u32;
    rp_pac::PIO0.sm(1).clkdiv().write(|w| {
        w.set_int(int as u16);
        w.set_frac(frac as u8);
    });
}

/// Bench: when the last output-DMA completion interrupt ran (us), the longest gap between two
/// of them, and the longest time from that interrupt to the playback task resuming.
pub static OUT_IRQ_AT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// When (us) a block's head part last finished playing: the next block starts its tail's
/// `TAIL_FRAMES` later.
static HEAD_DONE_AT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// The least time (us) a streamed group was written into the ring before the DMA read it
/// since the last swap (negative: it was late, and the block's last earlier group played in
/// its place); `i32::MAX` for none.  What the DAC trim holds besides the take's slack.
pub static GROUP_MARGIN_MIN_US: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(i32::MAX);
/// Bench: a `fn(i32)` (as usize, 0 = none) called with a streamed group's margin when it is
/// under `LOW_MARGIN_US` (the profile freezes its streaming trace there, OSRF_PACK_TRACE_AT=slack).
pub static ON_LOW_MARGIN: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
pub const LOW_MARGIN_US: i32 = 60;
pub static OUT_IRQ_GAP_MAX: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Bench: the output DMA's state (ch0 ctrl, count, read; ch1 ctrl, count, read; INTE1, INTS1),
/// the ring counters (filled, armed, done) and the interrupts that came late / found the ring
/// empty since the last call, for the port stats.
pub fn out_debug() -> [u32; 13] {
    use core::sync::atomic::Ordering::Relaxed;
    let c = [OUT_CH[0].load(Relaxed) as usize, OUT_CH[1].load(Relaxed) as usize];
    let r = |n: usize| rp_pac::DMA.ch(c[n]);
    [
        r(0).ctrl_trig().read().0, r(0).trans_count().read().0, r(0).read_addr().read(),
        r(1).ctrl_trig().read().0, r(1).trans_count().read().0, r(1).read_addr().read(),
        rp_pac::DMA.inte(1).read(), rp_pac::DMA.ints(1).read(),
        FILLED.load(Relaxed), ARMED.load(Relaxed), DONE.load(Relaxed),
        OUT_LATE.swap(0, Relaxed), OUT_EMPTY.swap(0, Relaxed),
    ]
}

impl I2sOut {
    /// PIO TX stalls so far: times the FIFO ran empty, each an output gap.
    pub fn stalls(&self) -> u32 {
        OUT_STALLS.load(core::sync::atomic::Ordering::Relaxed)
    }
}

impl AudioSink for I2sOut {
    type Error = core::convert::Infallible;
    /// Convert the block into the next ring slot and let the DMA interrupt
    /// (or, when nothing plays, this call) arm it.  Waits until no more than the
    /// playing block's tail is left (see [`TAIL_FRAMES`]); the completion interrupt wakes it.
    async fn ready(&mut self) {
        use core::sync::atomic::Ordering::*;
        let mut waited = false;
        let wait = core::future::poll_fn(|cx| {
            let full = || FILLED.load(Relaxed).wrapping_sub(DONE.load(Acquire)) >= FULL_PARTS;
            if !full() {
                return core::task::Poll::Ready(());
            }
            OUT_WAKER.register(cx.waker());
            if !full() {
                return core::task::Poll::Ready(());
            }
            waited = true;
            core::task::Poll::Pending
        });
        // The ring is two blocks: a slot frees every 333 us while the codec clocks.  Nothing
        // for 20 ms means the codec's BCLK stopped (2026-09-29: a stall right after a PLL
        // trim write, DMA busy with 6 words, the FIFO full, and both audio tasks waited
        // forever).  Restart the output and ask for the codec back rather than hang.
        if embassy_time::with_timeout(embassy_time::Duration::from_millis(20), wait).await.is_err() {
            self.recover();
            return;
        }
        // bench: how long after the completion that made room the waiter is running again
        if waited {
            let lat = (embassy_time::Instant::now().as_micros() as u32).wrapping_sub(OUT_IRQ_AT.load(Relaxed));
            if lat < 100_000 {
                OUT_READY_LAT_MAX_US.fetch_max(lat, Relaxed);
                OUT_READY_LAT_SUM_US.fetch_add(lat, Relaxed);
                OUT_READY_WAITS.fetch_add(1, Relaxed);
            }
        }
    }
    async fn write_block(&mut self, block: &MixBlock) -> Result<(), Self::Error> {
        use core::sync::atomic::Ordering::*;
        self.ready().await;
        let filled = FILLED.load(Relaxed);
        {
            let irq = OUT_IRQ_AT.load(Relaxed);
            let now = embassy_time::Instant::now().as_micros();
            let lat = (now as u32).wrapping_sub(irq);
            if irq != 0 && lat < 100_000 && lat > OUT_WAKE_LAT_MAX_US.load(Relaxed) {
                OUT_WAKE_LAT_MAX_US.store(lat, Relaxed);
                OUT_WAKE_LAT_MAX_AT_MS.store((now / 1000) as u32, Relaxed);
            }
        }
        let slot = (filled / 2) as usize % SLOTS;
        // SAFETY: this slot is free (DONE passed it) and no one else writes the ring
        let buf = unsafe { &mut (*OUT_RING.0.get())[slot] };
        put_groups(buf, block, 0, GROUPS_PER_BLOCK);
        take_drop(slot);
        self.part = None;
        core::sync::atomic::compiler_fence(SeqCst);
        FILLED.store(filled.wrapping_add(2), Release);
        cortex_m::interrupt::free(|_| arm_next());
        Ok(())
    }
    /// Groups `0..ready` now, the last of them repeated where the rest go until they come
    /// (D49 streaming).  The DMA reads the buffer as it plays, 4 frames (the PIO FIFO) ahead
    /// of the output, so a group written before then is heard.
    async fn write_block_part(&mut self, block: &MixBlock, ready: usize) -> Result<(), Self::Error> {
        use core::sync::atomic::Ordering::*;
        self.ready().await;
        let filled = FILLED.load(Relaxed);
        let slot = (filled / 2) as usize % SLOTS;
        // SAFETY: as in `write_block`
        let buf = unsafe { &mut (*OUT_RING.0.get())[slot] };
        let ready = ready.clamp(1, GROUPS_PER_BLOCK);
        put_groups(buf, block, 0, ready);
        let mut fill = MixBlock::SILENCE;
        for g in ready..GROUPS_PER_BLOCK {
            fill.left[g] = block.left[ready - 1];
            fill.right[g] = block.right[ready - 1];
        }
        put_groups(buf, &fill, ready, GROUPS_PER_BLOCK);
        take_drop(slot);
        // the block plays from the tail's end of the block before it: TAIL_FRAMES after that
        // block's head finished (the completion that made room for this one), not after this
        // write.  Timed from the write, the groups' deadlines came 100-200 us too late (the
        // wake and the take come first), groups that missed counted as on time, and the
        // repeated group played in their place was heard as ticking (bench tone test,
        // 2026-10-02: glitches tracked part takes at r = 0.79).  A write with room to spare
        // (no head just finished within a block) is timed from the write as before.
        let now = embassy_time::Instant::now().as_micros();
        let since_head = (now as u32).wrapping_sub(HEAD_DONE_AT.load(Relaxed)) as u64;
        let since_head = if since_head <= 1_000_000 / 3000 { since_head } else { 0 };
        let start = now - since_head + (TAIL_FRAMES as u64 * 1_000_000 / 48_000);
        self.part = Some((slot, filled, start));
        core::sync::atomic::compiler_fence(SeqCst);
        FILLED.store(filled.wrapping_add(2), Release);
        cortex_m::interrupt::free(|_| arm_next());
        Ok(())
    }
    fn write_groups(&mut self, block: &MixBlock, from: usize, to: usize) -> bool {
        use core::sync::atomic::Ordering::*;
        let Some((slot, filled, start)) = self.part else { return false };
        // both of the block's parts played: its slot may hold the next block now
        if DONE.load(Acquire).wrapping_sub(filled) as i32 >= 2 {
            return false;
        }
        // SAFETY: the slot is this block's until DONE passes both its parts (checked above;
        // the DMA reading ahead of these words is the race checked below, not memory safety)
        let buf = unsafe { &mut (*OUT_RING.0.get())[slot] };
        put_groups(buf, block, from, to.min(GROUPS_PER_BLOCK));
        core::sync::atomic::compiler_fence(SeqCst);
        // Where the DMA is in this block now, read from the channel itself (READ_ADDR is live
        // on the RP2350), after the write: if it has not reached the group's first word, none
        // of the group was read before it was written.  Timed from the DMA's start instead,
        // the deadline still came out late: groups counted on time while a tone through the
        // pack glitched at every run of part takes (bench, 2026-10-02).
        let base = buf.as_ptr() as u32;
        let (done, armed) = (DONE.load(Acquire), ARMED.load(Acquire));
        let parts_done = done.wrapping_sub(filled) as i32;
        let read_words = if parts_done >= 2 {
            WORDS as u32
        } else if parts_done == 1 {
            if armed.wrapping_sub(filled) as i32 >= 2 {
                let a = rp_pac::DMA.ch(OUT_CH[1].load(Relaxed) as usize).read_addr().read();
                a.wrapping_sub(base) / 4
            } else {
                HEAD_WORDS as u32
            }
        } else if armed.wrapping_sub(filled) as i32 >= 1 {
            let a = rp_pac::DMA.ch(OUT_CH[0].load(Relaxed) as usize).read_addr().read();
            a.wrapping_sub(base) / 4
        } else {
            0
        };
        let from_word = (from * GROUP * 2) as u32;
        let on_time = read_words <= from_word;
        // the margin for the DAC trim: from the DMA's position once it is in the block, else
        // (it has not started the block) from the block's start as timed from the ring
        let started = parts_done >= 1 || (read_words > 2 * SLOT_DROP[slot].load(Relaxed) && armed.wrapping_sub(filled) as i32 >= 1);
        let margin = if started {
            (from_word as i64 - read_words as i64) / 2 * 1_000_000 / 48_000
        } else {
            let at_frames = ((from * GROUP) as i64 - SLOT_DROP[slot].load(Relaxed) as i64 - 4).max(0) as u64;
            (start + at_frames * 1_000_000 / 48_000) as i64 - embassy_time::Instant::now().as_micros() as i64
        };
        GROUP_MARGIN_MIN_US.fetch_min(margin.clamp(-100_000, 100_000) as i32, Relaxed);
        if margin < LOW_MARGIN_US as i64 {
            let f = ON_LOW_MARGIN.load(Relaxed);
            if f != 0 {
                // SAFETY: only ever set to a `fn(i32)` (`ON_LOW_MARGIN`)
                let f: fn(i32) = unsafe { core::mem::transmute::<usize, fn(i32)>(f) };
                f(margin.clamp(-100_000, 100_000) as i32);
            }
        }
        on_time
    }
}

/// Groups `from..to` of `block` into a ring slot as the PIO's 24-bit-in-32 words.
fn put_groups(buf: &mut [u32; WORDS], block: &MixBlock, from: usize, to: usize) {
    for g in from..to {
        for i in 0..GROUP {
            let f = g * GROUP + i;
            buf[2 * f] = (block.left[g][i].clamp(-(1 << 23), (1 << 23) - 1) as u32) << 8;
            buf[2 * f + 1] = (block.right[g][i].clamp(-(1 << 23), (1 << 23) - 1) as u32) << 8; // bit 0 is never shifted out
        }
    }
}

/// How many edges the codec's BCLK and LRCLK pins (GPIO 9 and 10) show in
/// `ms` milliseconds, read straight from SIO's input register while the PIO
/// owns the pins: a bring-up check that the codec is running as I2S master
/// (expect thousands on BCLK and about 96 per millisecond on LRCLK; zero on
/// both means the codec's PLL or I2S master mode is not up).
pub fn clock_activity(ms: u64) -> (u32, u32) {
    // SIO GPIO_IN (RP2350 datasheet 3.1.11): the HAL does not export its register file
    const SIO_GPIO_IN: *const u32 = 0xd000_0004 as *const u32;
    let read = || unsafe { core::ptr::read_volatile(SIO_GPIO_IN) };
    let end = embassy_time::Instant::now() + embassy_time::Duration::from_millis(ms);
    let mut last = read();
    let (mut bclk, mut lrclk) = (0u32, 0u32);
    while embassy_time::Instant::now() < end {
        let now = read();
        let changed = now ^ last;
        if changed & (1 << 9) != 0 {
            bclk += 1;
        }
        if changed & (1 << 10) != 0 {
            lrclk += 1;
        }
        last = now;
    }
    (bclk, lrclk)
}


/// Edge counts on up to eight GPIOs (0-31) over `ms` milliseconds, read from
/// SIO's input register whatever function owns the pins: the bring-up check
/// for any clock or data line (a 1 MHz clock shows a few thousand edges in
/// 10 ms, the polling loop being the limit; a dead line shows zero).
pub fn pin_edges(ms: u64, pins: &[u8]) -> [u32; 8] {
    const SIO_GPIO_IN: *const u32 = 0xd000_0004 as *const u32;
    const PADS_BANK0: usize = 0x4003_8000; // GPIOn pad control at 0x04 + 4n; bit 6 = input enable
    for &p in pins.iter().take(8) {
        // an output pin's input buffer may be off; turn it on so the pin can be watched
        let reg = (PADS_BANK0 + 0x04 + 4 * p as usize) as *mut u32;
        unsafe { core::ptr::write_volatile(reg, core::ptr::read_volatile(reg) | (1 << 6)) };
    }
    let read = || unsafe { core::ptr::read_volatile(SIO_GPIO_IN) };
    let end = embassy_time::Instant::now() + embassy_time::Duration::from_millis(ms);
    let mut last = read();
    let mut counts = [0u32; 8];
    while embassy_time::Instant::now() < end {
        let now = read();
        let changed = now ^ last;
        for (i, &p) in pins.iter().take(8).enumerate() {
            if changed & (1 << p) != 0 {
                counts[i] += 1;
            }
        }
        last = now;
    }
    counts
}


/// (IO_BANK0 GPIOn_CTRL, PADS_BANK0 GPIOn) for a pin: function select in
/// CTRL bits 4:0 (PIO0 = 6, PIO1 = 7, SIO = 5), pad bit 8 = isolation (must
/// be 0 for the pad to work on the RP2350), bit 7 = output disable, bit 6 =
/// input enable.
pub fn pin_regs(pin: u8) -> (u32, u32) {
    let ctrl = (0x4002_8000usize + 8 * pin as usize + 4) as *const u32;
    let pad = (0x4003_8000usize + 4 + 4 * pin as usize) as *const u32;
    unsafe { (core::ptr::read_volatile(ctrl), core::ptr::read_volatile(pad)) }
}

/// Bench (`OSRF_PACK_OUT_CHECK=1`): the pack's own I2S data line read back, to tell output
/// corruption from a recorder's.  PIO2 SM0 samples GPIO 11 (the data out, still owned by PIO0)
/// on the codec's BCLK (GPIO 9) and LRCLK (GPIO 10), by absolute GPIO number, as the codec
/// does; DMA channel 11 writes the words into a 4 KiB ring without end.  [`out_check_poll`]
/// walks the new words: a sample far off the line through its neighbours (a tone's second
/// difference is tiny) is a spike, a left word after a left word a framing slip.
pub mod out_check {
    use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

    #[repr(C, align(4096))]
    struct Ring(core::cell::UnsafeCell<[u32; 1024]>);
    // SAFETY: written by the DMA only, read by `out_check_poll` behind the DMA's write pointer
    unsafe impl Sync for Ring {}
    static RING: Ring = Ring(core::cell::UnsafeCell::new([0; 1024]));
    const DMA_CH: usize = 11;
    /// Spikes on the left and right channels, framing slips, and words checked.
    pub static SPIKES: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
    pub static SLIPS: AtomicU32 = AtomicU32::new(0);
    pub static WORDS: AtomicU32 = AtomicU32::new(0);

    pub fn start() {
        let prg = pio::pio_asm!(
            "    set y, 1",
            ".wrap_target",
            "    wait 1 gpio 10",
            "    wait 0 gpio 10", // LRCLK falling edge: left slot
            "    wait 1 gpio 9",  // first rising BCLK: the previous slot's last bit
            "    set x, 30",
            "lbit:",
            "    wait 0 gpio 9",
            "    wait 1 gpio 9", // rising BCLK: the codec takes the bit here
            "    in pins, 1",
            "    jmp x-- lbit",
            "    in y, 1", // left marker; autopush
            "    wait 1 gpio 10", // LRCLK rising edge: right slot
            "    wait 1 gpio 9",
            "    set x, 30",
            "rbit:",
            "    wait 0 gpio 9",
            "    wait 1 gpio 9",
            "    in pins, 1",
            "    jmp x-- rbit",
            "    in null, 1", // right marker
            ".wrap",
        );
        let pio = rp_pac::PIO2;
        pio.ctrl().modify(|w| w.set_sm_enable(w.sm_enable() & !1));
        for (i, ins) in prg.program.code.iter().enumerate() {
            pio.instr_mem(i).write(|w| w.set_instr_mem(*ins));
        }
        // GPIO 11's input buffer on (the pad reads the level PIO0 drives)
        let pad = (0x4003_8000usize + 4 + 4 * 11) as *mut u32;
        // SAFETY: the pad register of GPIO 11; input enable (bit 6) set, isolation (bit 8) clear
        unsafe { core::ptr::write_volatile(pad, (core::ptr::read_volatile(pad) | (1 << 6)) & !(1 << 8)) };
        let sm = pio.sm(0);
        sm.clkdiv().write(|w| {
            w.set_int(1);
            w.set_frac(0);
        });
        sm.execctrl().write(|w| {
            w.set_wrap_top(prg.program.wrap.source);
            w.set_wrap_bottom(prg.program.wrap.target);
        });
        sm.shiftctrl().write(|w| {
            w.set_autopush(true);
            w.set_push_thresh(0); // 32
            w.set_in_shiftdir(false); // left
            w.set_fjoin_rx(true);
            w.set_in_count(1);
        });
        sm.pinctrl().write(|w| w.set_in_base(11));
        // start at the program's first instruction
        sm.instr().write(|w| w.set_instr(pio::InstructionOperands::JMP { condition: pio::JmpCondition::Always, address: 0 }.encode()));
        let r = rp_pac::DMA.ch(DMA_CH);
        r.read_addr().write_value(pio.rxf(0).as_ptr() as u32);
        r.write_addr().write_value(RING.0.get() as u32);
        r.trans_count().write(|w| {
            w.set_mode(0x0f.into()); // endless
            w.set_count(1);
        });
        let mut ctrl = rp_pac::dma::regs::CtrlTrig(0);
        ctrl.set_treq_sel(rp_pac::dma::vals::TreqSel::from(20)); // PIO2 SM0 RX
        ctrl.set_data_size(rp_pac::dma::vals::DataSize::SIZE_WORD);
        ctrl.set_incr_read(false);
        ctrl.set_incr_write(true);
        ctrl.set_ring_sel(true); // the ring wraps the write address
        ctrl.set_ring_size(12); // 4096 bytes
        ctrl.set_chain_to(DMA_CH as u8);
        ctrl.set_en(true);
        r.ctrl_trig().write_value(ctrl);
        pio.ctrl().modify(|w| w.set_sm_enable(w.sm_enable() | 1));
    }

    struct State {
        rd: usize,
        last: [[i32; 2]; 2],
        seen: [u32; 2],
        peak: [i32; 2],
        peak_next: [i32; 2],
        peak_n: u32,
        last_left: Option<bool>,
    }
    static mut ST: State = State { rd: 0, last: [[0; 2]; 2], seen: [0; 2], peak: [0; 2], peak_next: [0; 2], peak_n: 0, last_left: None };

    /// The words the DMA has written since the last call (call more often than the ring
    /// fills: 1024 words, ~10 ms).
    pub fn out_check_poll() {
        // SAFETY: only this function touches ST, from one task
        let st = unsafe { &mut *core::ptr::addr_of_mut!(ST) };
        let base = RING.0.get() as u32;
        let wr = (rp_pac::DMA.ch(DMA_CH).write_addr().read().wrapping_sub(base) / 4) as usize % 1024;
        // SAFETY: words behind the DMA's write pointer
        let ring = unsafe { &*RING.0.get() };
        let mut n = 0;
        while st.rd != wr {
            let w = unsafe { core::ptr::read_volatile(&ring[st.rd]) };
            st.rd = (st.rd + 1) % 1024;
            n += 1;
            let left = w & 1 == 1;
            if st.last_left == Some(left) {
                SLIPS.fetch_add(1, Relaxed);
            }
            st.last_left = Some(left);
            let c = (!left) as usize;
            let v = (w as i32) >> 8;
            let [a, b] = st.last[c];
            if st.seen[c] >= 2 {
                let d2 = (v as i64 - 2 * a as i64 + b as i64).unsigned_abs();
                let lim = (st.peak[c] as i64 / 4).max(20_000) as u64;
                if d2 > lim {
                    SPIKES[c].fetch_add(1, Relaxed);
                }
            }
            st.seen[c] = st.seen[c].saturating_add(1);
            st.last[c] = [v, a];
            st.peak_next[c] = st.peak_next[c].max(v.abs());
        }
        st.peak_n += n;
        if st.peak_n >= 96_000 {
            st.peak = st.peak_next;
            st.peak_next = [0; 2];
            st.peak_n = 0;
        }
        WORDS.fetch_add(n, Relaxed);
    }
}
