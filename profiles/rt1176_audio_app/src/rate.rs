// SPDX-License-Identifier: AGPL-3.0-or-later
//! On-chip checks of the audio clock chain, for the log:
//!
//! * [`observe_hz`]: a clock's frequency from the CCM's clock observers (CCM_OBS), as NXP's
//!   SDK `CLOCK_GetFreqFromObs` does it (MIMXRT1176 DFP 26.09.00, `fsl_clock.c`): the slice
//!   off and reset, the signal selected with the divider at 4 (`CCM_OBS_DIV` 3), the slice
//!   on, then FREQUENCY_CURRENT x 4 once it reads non-zero.  Signal numbers and slices from
//!   its `fsl_clock.h`.
//! * [`FrameRate`]: SAI1's frame rate from the RX DMA's half buffers ([`audio::HALVES`],
//!   [`audio::FRAMES`] frames each) against GPT1, since the audio started; and GPT1 itself
//!   against the USB host's frame counter (USB1 FRINDEX, 125 us units), an independent clock.
//!
//! [`audio::HALVES`]: crate::audio::HALVES
//! [`audio::FRAMES`]: crate::audio::FRAMES

use core::sync::atomic::Ordering::Relaxed;

use crate::audio;
use crate::ral;
use crate::time;

/// (signal, slice) pairs from the SDK's `CCM_OBS_*` defines.
pub mod sig {
    pub const M7_CLK_ROOT: (u32, usize) = (128, 4);
    pub const GPT1_CLK_ROOT: (u32, usize) = (142, 2);
    pub const SAI1_CLK_ROOT: (u32, usize) = (192, 2);
    pub const PLL_AUDIO_OUT: (u32, usize) = (250, 2);
}

/// The SDK's observe divider field value (divide by 4).
const OBS_DIV: u32 = 3;

/// A clock's frequency in Hz by the CCM's observer, or 0 if it read nothing within 200 ms;
/// `idle` runs while it waits (the logger's poll).
/// Bench 2026-10-15: nothing within 20 ms of the slice's start, a reading by 1 s; readings move
/// in steps of 64 (x 4 = 256 Hz, 21 ppm of MCLK).
pub fn observe_hz((signal, slice): (u32, usize), mut idle: impl FnMut()) -> u32 {
    // SAFETY: the CCM_OBS slice's registers; only this function uses the observers
    let obs = unsafe { ral::ccm_obs::CCM_OBS::instance() };
    let o = &obs.OBSERVE[slice];
    const RAW: u32 = 1 << 12;
    const RESET: u32 = 1 << 15;
    const OFF: u32 = 1 << 24;
    o.OBSERVE_CONTROL.write(OFF);
    o.OBSERVE_CONTROL_SET.write(RESET);
    o.OBSERVE_CONTROL_CLR.write(RAW);
    o.OBSERVE_CONTROL
        .write((o.OBSERVE_CONTROL.read() & !0x1FF) | signal | (OBS_DIV << 16));
    o.OBSERVE_CONTROL_CLR.write(RESET | OFF);
    let start = time::now_us();
    while time::now_us().wrapping_sub(start) < 200_000 {
        let f = o.OBSERVE_FREQUENCY_CURRENT.read();
        if f != 0 {
            return f * (OBS_DIV + 1);
        }
        idle();
    }
    0
}

/// The USB host's frame counter (USB1 FRINDEX, 14 bits of 125 us microframes; at full speed
/// the frame number sits in bits 13:3, so the count still moves 8 a millisecond), and whether
/// the port is attached and not suspended.
fn usb_frindex() -> Option<u32> {
    // USB1 is the M4's after the hand-over: this core does not touch it at all then
    if crate::USB_HANDED.load(core::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    // SAFETY: two read-only status reads of USB1, which the logger runs
    let usb = unsafe { ral::usb::USB1::instance() };
    let portsc = ral::read_reg!(ral::usb, usb, PORTSC1);
    let attached = portsc & 1 != 0 && portsc & (1 << 7) == 0; // CCS, not SUSP
    attached.then(|| ral::read_reg!(ral::usb, usb, FRINDEX) & 0x3FFF)
}

/// Running measurements (see the module doc), updated by [`FrameRate::tick`] about once a
/// second (FRINDEX wraps every 2.048 s).
pub struct FrameRate {
    start_us: u32,
    start_halves: u32,
    last_us: u32,
    last_frindex: Option<u32>,
    usb_units: u64,
    usb_gpt_us: u64,
}

impl FrameRate {
    /// From now: call right after the audio starts.
    pub fn start() -> Self {
        let now = time::now_us();
        Self {
            start_us: now,
            start_halves: audio::HALVES.load(Relaxed),
            last_us: now,
            last_frindex: usb_frindex(),
            usb_units: 0,
            usb_gpt_us: 0,
        }
    }

    /// Update the USB comparison (call about once a second: FRINDEX wraps every 2.048 s) and,
    /// with `log`, log SAI1's frame rate since the start (in mHz: frames x 10^9 / GPT1 us; +-1
    /// half buffer of the count, 1 ms, so +-1000 ppm after 1 s and +-17 ppm after a minute) and
    /// GPT1 against the USB host's frames.
    pub fn tick(&mut self, log: bool) {
        let now = time::now_us();
        let halves = audio::HALVES.load(Relaxed).wrapping_sub(self.start_halves) as u64;
        let elapsed = now.wrapping_sub(self.start_us) as u64;
        let frames = halves * audio::FRAMES as u64;
        let mhz = if elapsed > 0 {
            frames * 1_000_000_000 / elapsed
        } else {
            0
        };
        let f = usb_frindex();
        match (self.last_frindex, f) {
            (Some(a), Some(b)) => {
                self.usb_units += (b.wrapping_sub(a) & 0x3FFF) as u64;
                self.usb_gpt_us += now.wrapping_sub(self.last_us) as u64;
            }
            _ => {
                // detached or suspended: start the comparison over
                self.usb_units = 0;
                self.usb_gpt_us = 0;
            }
        }
        self.last_frindex = f;
        self.last_us = now;
        if !log {
            return;
        }
        let usb_us = self.usb_units * 125;
        let ppm = if self.usb_gpt_us > 0 {
            (usb_us as i64 - self.usb_gpt_us as i64) * 1_000_000 / self.usb_gpt_us as i64
        } else {
            0
        };
        defmt::info!(
            "SAI1 frame rate {=u64}.{=u64:03} Hz ({=u64} halves of {=usize} frames in {=u64} us of GPT1); GPT1 vs USB host frames {=i64} ppm over {=u64} ms",
            mhz / 1000,
            mhz % 1000,
            halves,
            audio::FRAMES,
            elapsed,
            ppm,
            self.usb_gpt_us / 1000
        );
    }
}
