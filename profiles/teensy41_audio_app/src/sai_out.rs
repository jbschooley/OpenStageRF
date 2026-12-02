// SPDX-License-Identifier: AGPL-3.0-or-later
//! The pack's DAC feed: SAI1 transmits I2S to the Teensy Audio Shield's SGTL5000 on pin 7
//! (32-bit slots, 24-bit samples MSB first), the Teensy the bus master: MCLK (23) from PLL4
//! through the SAI1 root (`sai_in::sai1_clocks`), BCLK (21) and LRCLK (20) driven out of the
//! receiver's pins with the receiver synchronous to the transmitter -- the Teensy Audio
//! Library's `AudioOutputI2S` set-up.  The DAC clock is then PLL4's, and the DAC trim steers
//! PLL4's fraction (`sai_in::set_rate_ppm`): no codec writes after boot.
//!
//! The transmit FIFO's request interrupt feeds it a frame at a time from an
//! `osrf_audio_runtime::dac_ring::DacRing` (the Pico pack's `I2sOut` ring protocol, host
//! tested there), keeping it [`FIFO_FILL_WORDS`] deep, so where the output is in a block is
//! known exactly in software.  Untested on hardware as of 2026-10-07.

use crate::{hal, ral};
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering::*};
use embassy_sync::waitqueue::AtomicWaker;
use hal::iomuxc;
use osrf_audio::io::AudioSink;
use osrf_audio::MixBlock;
use osrf_audio_runtime::dac_ring::{DacRing, Part};

use osrf_audio_runtime::dac_ring::TAIL_FRAMES;
/// How long (frames) a taken block waits before its first sample goes out.
pub const TAKE_TO_START_FRAMES: usize = TAIL_FRAMES;
/// Words the interrupt keeps in the 32-word transmit FIFO: 6 frames, ~125 us ahead of the
/// output (the Pico's PIO FIFO held 4 frames), refilled when it drops to [`FIFO_WATERMARK`].
const FIFO_FILL_WORDS: u32 = 12;
const FIFO_WATERMARK: u32 = 6;
/// Frames still to leave out of the next blocks' heads (the DAC trim's start step).
pub static OUT_DROP_FRAMES: AtomicU32 = AtomicU32::new(0);
/// The ring the interrupt feeds from.
pub static RING: DacRing = DacRing::new();
static OUT_WAKER: AtomicWaker = AtomicWaker::new();
/// Bench: FIFO underruns (an output gap), interrupts, and the times `ready` gave up waiting
/// (the feed stopped).  Blocks fed and silent frames are the ring's (`RING`).
pub static OUT_STALLS: AtomicU32 = AtomicU32::new(0);
pub static OUT_IRQS: AtomicU32 = AtomicU32::new(0);
pub static OUT_READY_TIMEOUTS: AtomicU32 = AtomicU32::new(0);
/// The least time (us) a streamed group was written before the feed reached it since the
/// last swap (negative: late); `i32::MAX` for none.  What the DAC trim holds besides the
/// take's slack (the Pico's `GROUP_MARGIN_MIN_US`).
pub static GROUP_MARGIN_MIN_US: AtomicI32 = AtomicI32::new(i32::MAX);
/// Bench: a `fn(i32)` (as usize, 0 = none) called with a streamed group's margin under
/// [`LOW_MARGIN_US`] (the streaming trace's freeze, `OSRF_PACK_TRACE_AT=slack`).
pub static ON_LOW_MARGIN: AtomicUsize = AtomicUsize::new(0);
pub const LOW_MARGIN_US: i32 = 60;

fn sai1() -> ral::sai::SAI1 {
    // SAFETY: SAI1's registers; on the pack this module and its interrupt are the only users
    unsafe { ral::sai::SAI1::instance() }
}

fn fifo_words(s: &ral::sai::SAI1) -> u32 {
    let tfr = ral::read_reg!(ral::sai, s, TFR[0]);
    let rfp = (tfr & ral::sai::TFR::RFP::mask) >> ral::sai::TFR::RFP::offset;
    let wfp = (tfr & ral::sai::TFR::WFP::mask) >> ral::sai::TFR::WFP::offset;
    // 5-bit pointers and a wrap bit: 0..=32 words
    wfp.wrapping_sub(rfp) & 0x3F
}

/// SAI1's interrupt on the pack (the profile's handler calls this for `iem_rx`): top the FIFO
/// up a frame (two words) at a time from the ring.
#[inline(always)]
pub fn on_irq() {
    let s = sai1();
    crate::pack::watchdog::sai_fault_check();
    OUT_IRQS.fetch_add(1, Relaxed);
    let csr = ral::read_reg!(ral::sai, s, TCSR);
    if csr & ral::sai::TCSR::FEF::mask != 0 {
        // the FIFO ran empty: an output gap (not counted before the first blocks)
        ral::write_reg!(ral::sai, s, TCSR, TE: 1, BCE: 1, FRIE: 1, FEIE: 1, FEF: 1);
        if RING.done() > 4 {
            OUT_STALLS.fetch_add(1, Relaxed);
        }
    }
    let now = embassy_time::Instant::now().as_micros() as u32;
    let mut woke = false;
    while fifo_words(&s) + 2 <= FIFO_FILL_WORDS {
        let ((l, r), done) = RING.next_frame(now);
        #[cfg(osrf_gig)]
        let (l, r) = beep_mix(l, r);
        ral::write_reg!(ral::sai, s, TDR[0], l);
        ral::write_reg!(ral::sai, s, TDR[0], r);
        woke |= done;
    }
    if woke {
        OUT_WAKER.wake();
    }
}

// --- the gig image's lock beep (`gig.rs`; OSRF_PACK_GIG=1 only) ---------------------------------

/// The beep: 1 kHz, [`BEEP_FRAMES`] long with [`BEEP_FADE_FRAMES`] smoothstep fades at both ends
/// (no step in the level or its slope, so no click), [`BEEP_LEVEL`] of full scale (-34 dBFS) on
/// both channels, added to whatever plays and then through the DAC's volume (the pot) like the
/// audio.
#[cfg(osrf_gig)]
const BEEP_FRAMES: u32 = 7200; // 150 ms at 48 kHz
#[cfg(osrf_gig)]
const BEEP_FADE_FRAMES: u32 = 720; // 15 ms
#[cfg(osrf_gig)]
const BEEP_LEVEL: f32 = 0.02;
/// 2 cos(w), sin(w), sin(2w) for w = 2 pi 1000 / 48000.
#[cfg(osrf_gig)]
const BEEP_K: f32 = 1.982_889_7;
#[cfg(osrf_gig)]
const BEEP_SIN_W: f32 = 0.130_526_19;
#[cfg(osrf_gig)]
const BEEP_SIN_2W: f32 = 0.258_819_05;
#[cfg(osrf_gig)]
static BEEP_REQ: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// The oscillator: frames played (`BEEP_FRAMES` = idle) and its last two values.  SAI1's
/// interrupt is its only user (one context; the request is the atomic above).
#[cfg(osrf_gig)]
struct BeepOsc {
    n: u32,
    y1: f32,
    y2: f32,
}
#[cfg(osrf_gig)]
static mut BEEP_OSC: BeepOsc = BeepOsc { n: BEEP_FRAMES, y1: 0.0, y2: 0.0 };

/// Start the beep (from the gig task).
#[cfg(osrf_gig)]
pub fn beep() {
    BEEP_REQ.store(true, Release);
}

/// One frame of the beep added to `(l, r)` (24-bit samples in the top of 32-bit words).
#[cfg(osrf_gig)]
#[inline(always)]
fn beep_mix(l: u32, r: u32) -> (u32, u32) {
    // SAFETY: only SAI1's interrupt reaches here (see `BeepOsc`)
    let o = unsafe { &mut *core::ptr::addr_of_mut!(BEEP_OSC) };
    if o.n >= BEEP_FRAMES {
        if !BEEP_REQ.swap(false, Acquire) {
            return (l, r);
        }
        // sin(-w), sin(-2w): the next value is sin(0)
        *o = BeepOsc { n: 0, y1: -BEEP_SIN_W, y2: -BEEP_SIN_2W };
    }
    let y = BEEP_K * o.y1 - o.y2;
    o.y2 = o.y1;
    o.y1 = y;
    let k = o.n.min(BEEP_FRAMES - 1 - o.n);
    let e = if k < BEEP_FADE_FRAMES {
        let x = k as f32 / BEEP_FADE_FRAMES as f32;
        x * x * (3.0 - 2.0 * x)
    } else {
        1.0
    };
    o.n += 1;
    let s = (y * e * BEEP_LEVEL * 8_388_607.0) as i32;
    let add = |w: u32| ((w as i32).saturating_add(s << 8) as u32) & 0xFFFF_FF00;
    (add(l), add(r))
}

/// Pins (the pin map's MCLK, BCLK, LRCLK and data out; `breadboard`: 23, 21, 20, 7) and the
/// transmitter, fed silence until the first block.  The clocks (`sai_in::sai1_clocks`) first.
pub struct SaiOut {
    /// A block written in part (D49), so its later groups go into the same buffer.
    part: Option<Part>,
}

impl SaiOut {
    /// `drive_data` false leaves the data pin alone (a bench board with no codec, whose data pin
    /// may be wired to something else): the transmitter then runs, and is timed, with no data
    /// pin.  BCLK and LRCLK are SAI1's receiver pins ([`SaiOut::start`] drives the clocks out of
    /// them).
    pub fn new(
        mclk: &mut crate::pinmap::Mclk,
        bclk: &mut crate::pinmap::Bclk,
        lrclk: &mut crate::pinmap::Lrclk,
        data: &mut crate::pinmap::TxData,
        drive_data: bool,
    ) -> Self {
        use iomuxc::sai::{Mclk, Pin, RxBclk, RxSync, TxData};
        fn signal<P: Pin<iomuxc::consts::U1, Signal = S>, S>(_: &P) {}
        signal::<_, Mclk>(mclk);
        signal::<_, RxBclk>(bclk);
        signal::<_, RxSync>(lrclk);
        signal::<_, TxData>(data);
        // the pads' drive and slew per receiver: `clk_pad` (OSRF_CLK_PAD)
        use crate::clk_pad::{out, Load};
        const TLV: bool = crate::OUTPUT_TLV320DAC3100;
        const MCLK_OUT: iomuxc::Config = out(if TLV { Load::Tlv320 } else { Load::SgtlMclk });
        const OUT: iomuxc::Config = out(if TLV { Load::Tlv320 } else { Load::SgtlI2s });
        iomuxc::configure(mclk, MCLK_OUT);
        iomuxc::configure(bclk, OUT);
        iomuxc::configure(lrclk, OUT);
        iomuxc::sai::prepare::<iomuxc::consts::U1, _>(mclk);
        iomuxc::sai::prepare::<iomuxc::consts::U1, _>(bclk);
        iomuxc::sai::prepare::<iomuxc::consts::U1, _>(lrclk);
        if drive_data {
            iomuxc::configure(data, OUT);
            iomuxc::sai::prepare::<iomuxc::consts::U1, _>(data);
        }
        SaiOut { part: None }
    }

    /// Transmitter (master: BCLK = MCLK / 4 = 64 fs, frame sync out) and the receiver
    /// synchronous to it with its clock pins as outputs, as `AudioOutputI2S` does; the FIFO
    /// primed with silence, then the interrupt.
    pub fn start(&mut self) {
        let s = sai1();
        ral::write_reg!(ral::sai, s, TCSR, SR: 1);
        ral::write_reg!(ral::sai, s, TCSR, 0);
        ral::write_reg!(ral::sai, s, RCSR, SR: 1);
        ral::write_reg!(ral::sai, s, RCSR, 0);
        ral::write_reg!(ral::sai, s, TMR, 0);
        ral::write_reg!(ral::sai, s, TCR1, TFW: FIFO_WATERMARK);
        ral::write_reg!(ral::sai, s, TCR2, SYNC: 0, BCP: 1, MSEL: 1, BCD: 1, DIV: 1);
        ral::write_reg!(ral::sai, s, TCR3, TCE: 1);
        ral::write_reg!(ral::sai, s, TCR4, FRSZ: 1, SYWD: 31, MF: 1, FSE: 1, FSP: 1, FSD: 1);
        ral::write_reg!(ral::sai, s, TCR5, WNW: 31, W0W: 31, FBT: 31);
        ral::write_reg!(ral::sai, s, RMR, 0);
        ral::write_reg!(ral::sai, s, RCR1, RFW: 1);
        ral::write_reg!(ral::sai, s, RCR2, SYNC: 1, BCP: 1, MSEL: 1, BCD: 1, DIV: 1);
        ral::write_reg!(ral::sai, s, RCR3, RCE: 1);
        ral::write_reg!(ral::sai, s, RCR4, FRSZ: 1, SYWD: 31, MF: 1, FSE: 1, FSP: 1, FSD: 1);
        ral::write_reg!(ral::sai, s, RCR5, WNW: 31, W0W: 31, FBT: 31);
        for _ in 0..FIFO_FILL_WORDS {
            ral::write_reg!(ral::sai, s, TDR[0], 0);
        }
        ral::write_reg!(ral::sai, s, RCSR, RE: 1, BCE: 1);
        ral::write_reg!(ral::sai, s, TCSR, TE: 1, BCE: 1, FRIE: 1, FEIE: 1);
        // under the bit port, above the timer and every executor
        // SAFETY: priority of an interrupt only this module's handler serves; then unmasked
        unsafe {
            let mut cp = cortex_m::Peripherals::steal();
            cp.NVIC.set_priority(crate::interrupt::SAI1, crate::pack::PRIO_SAI);
            cortex_m::peripheral::NVIC::unmask(crate::interrupt::SAI1);
        }
    }
}

impl AudioSink for SaiOut {
    type Error = core::convert::Infallible;
    /// Until no more than the playing block's tail is left; the interrupt wakes it.  The
    /// transmitter is master, so the feed cannot lose its clock the way the Pico's codec could;
    /// 20 ms without room is counted and given up on all the same.
    async fn ready(&mut self) {
        let wait = core::future::poll_fn(|cx| {
            if !RING.full() {
                return core::task::Poll::Ready(());
            }
            OUT_WAKER.register(cx.waker());
            if !RING.full() {
                return core::task::Poll::Ready(());
            }
            core::task::Poll::Pending
        });
        if embassy_time::with_timeout(embassy_time::Duration::from_millis(20), wait).await.is_err() {
            OUT_READY_TIMEOUTS.fetch_add(1, Relaxed);
        }
    }
    async fn write_block(&mut self, block: &MixBlock) -> Result<(), Self::Error> {
        self.ready().await;
        RING.write_block(block, &OUT_DROP_FRAMES);
        self.part = None;
        Ok(())
    }
    /// Groups `0..ready` now, the last of them repeated where the rest go until they come.
    async fn write_block_part(&mut self, block: &MixBlock, ready: usize) -> Result<(), Self::Error> {
        self.ready().await;
        self.part = Some(RING.write_block_part(block, ready, &OUT_DROP_FRAMES, embassy_time::Instant::now().as_micros()));
        Ok(())
    }
    fn write_groups(&mut self, block: &MixBlock, from: usize, to: usize) -> bool {
        let Some(part) = self.part else { return false };
        let Some((on_time, margin)) = RING.write_groups(part, block, from, to, FIFO_FILL_WORDS / 2, embassy_time::Instant::now().as_micros()) else {
            return false;
        };
        GROUP_MARGIN_MIN_US.fetch_min(margin, Relaxed);
        if margin < LOW_MARGIN_US {
            let f = ON_LOW_MARGIN.load(Relaxed);
            if f != 0 {
                // SAFETY: only ever set to a `fn(i32)` (`ON_LOW_MARGIN`)
                let f: fn(i32) = unsafe { core::mem::transmute::<usize, fn(i32)>(f) };
                f(margin);
            }
        }
        on_time
    }
}
