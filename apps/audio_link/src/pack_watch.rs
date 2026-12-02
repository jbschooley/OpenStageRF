// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a pack's watchdog is fed on: proof that the audio pipeline advances, not only that its
//! interrupts and tasks are scheduled.
//!
//! The Teensy pack's first watchdog (the gig image's, 2026-10-18) was fed whenever the DAC
//! feed's interrupt and the radio task both moved.  Both keep moving while the audio task is
//! wedged: the sink side plays silence or concealment and the feed's interrupt keeps taking it,
//! so a stuck audio task (or a decoder that never finishes the job the audio task waits on)
//! meant silence with no reset.  [`Feeder::look`] wants, every look (the profile looks every
//! 100 ms): the DAC feed's interrupt, the sink side and the radio task all moved, and the audio
//! task finished a step since the last look -- unless no block has come from the radios since
//! its last step (nothing to process: a pack with no rack on the air is not stuck, and must not
//! reset over and over).
//!
//! An audio step (`pack_audio`'s loop, [`PACK_AUDIO_STEPS`]) ends only after what it took was
//! handled through: decoded, concealed or gated, its result collected from the decoder.  So a
//! decoder that stops, or an audio task that spins or waits on a wake that never comes, stops
//! the steps while blocks keep arriving.

use core::sync::atomic::{AtomicU32, Ordering};

/// Steps of the pack's audio loop finished (`pack_audio`).
pub static PACK_AUDIO_STEPS: AtomicU32 = AtomicU32::new(0);

/// The counters a look compares, each free-running (wrapping).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// The DAC feed's interrupt runs (the board's count).
    pub dac_irqs: u32,
    /// The sink side writes the DAC ring: a block, concealment or silence per step
    /// (`osrf_audio_runtime::DAC_SIDE_STEPS`).
    pub dac_steps: u32,
    /// The radio task is polled ([`crate::RADIO_POLLS`]).
    pub radio_polls: u32,
    /// Whole blocks the radios offered the audio task (`osrf_audio_runtime::RX_BLOCKS_OFFERED`).
    pub blocks_in: u32,
    /// The audio task's finished steps ([`PACK_AUDIO_STEPS`]).
    pub audio_steps: u32,
}

impl Progress {
    /// The counters now, with the board's DAC interrupt count.
    pub fn now(dac_irqs: u32) -> Self {
        Progress {
            dac_irqs,
            dac_steps: osrf_audio_runtime::DAC_SIDE_STEPS.load(Ordering::Relaxed),
            radio_polls: crate::RADIO_POLLS.load(Ordering::Relaxed),
            blocks_in: osrf_audio_runtime::RX_BLOCKS_OFFERED.load(Ordering::Relaxed),
            audio_steps: PACK_AUDIO_STEPS.load(Ordering::Relaxed),
        }
    }
}

/// A look's verdict: feed, or the part that did not move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, defmt::Format)]
pub enum Verdict {
    Feed,
    DacFeed,
    SinkSide,
    Radio,
    /// Blocks came from the radios and the audio task has not finished a step since.
    Audio,
}

/// The watchdog's feeder: one [`look`](Self::look) per period.
#[derive(Default)]
pub struct Feeder {
    last: Option<Progress>,
    /// `blocks_in` when the audio task last finished a step.
    in_at_step: u32,
}

impl Feeder {
    pub const fn new() -> Self {
        Feeder { last: None, in_at_step: 0 }
    }

    /// Compare `now` with the last look: [`Verdict::Feed`] when every part moved (the audio
    /// task: or had nothing to do).  The first look feeds.
    pub fn look(&mut self, now: Progress) -> Verdict {
        let Some(last) = self.last.replace(now) else {
            self.in_at_step = now.blocks_in;
            return Verdict::Feed;
        };
        if now.audio_steps != last.audio_steps {
            self.in_at_step = now.blocks_in;
        }
        if now.dac_irqs == last.dac_irqs {
            Verdict::DacFeed
        } else if now.dac_steps == last.dac_steps {
            Verdict::SinkSide
        } else if now.radio_polls == last.radio_polls {
            Verdict::Radio
        } else if now.audio_steps == last.audio_steps && now.blocks_in != self.in_at_step {
            Verdict::Audio
        } else {
            Verdict::Feed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A running pack: everything moves, a block a period.
    fn tick(p: &mut Progress, blocks: u32, steps: u32) {
        p.dac_irqs = p.dac_irqs.wrapping_add(300);
        p.dac_steps = p.dac_steps.wrapping_add(300);
        p.radio_polls = p.radio_polls.wrapping_add(500);
        p.blocks_in = p.blocks_in.wrapping_add(blocks);
        p.audio_steps = p.audio_steps.wrapping_add(steps);
    }

    #[test]
    fn a_running_pack_is_fed() {
        let mut f = Feeder::new();
        let mut p = Progress { dac_irqs: u32::MAX - 100, ..Progress::default() };
        for _ in 0..100 {
            assert_eq!(f.look(p), Verdict::Feed);
            tick(&mut p, 300, 300);
        }
    }

    /// The gig image's watchdog fed this: the DAC interrupt and the radio task moving, the
    /// audio task stuck with blocks arriving.  Not fed now, from the first look after.
    #[test]
    fn a_stuck_audio_task_is_not_fed_while_blocks_arrive() {
        let mut f = Feeder::new();
        let mut p = Progress::default();
        for _ in 0..10 {
            f.look(p);
            tick(&mut p, 300, 300);
        }
        assert_eq!(f.look(p), Verdict::Feed);
        // the audio task stops: the sink side plays concealment, the radio still delivers
        for _ in 0..30 {
            tick(&mut p, 300, 0);
            assert_eq!(f.look(p), Verdict::Audio);
        }
        // a block that came between the last step and the look counts too
        let mut f = Feeder::new();
        let mut p = Progress::default();
        f.look(p);
        tick(&mut p, 0, 5);
        assert_eq!(f.look(p), Verdict::Feed);
        tick(&mut p, 1, 0);
        assert_eq!(f.look(p), Verdict::Audio);
    }

    /// No rack on the air: no blocks, no audio steps, the rest running.  Fed (no reset loop),
    /// and fed again the moment the audio task handles blocks once they come.
    #[test]
    fn no_blocks_is_not_a_stuck_audio_task() {
        let mut f = Feeder::new();
        let mut p = Progress::default();
        for _ in 0..50 {
            assert_eq!(f.look(p), Verdict::Feed);
            tick(&mut p, 0, 0);
        }
        tick(&mut p, 40, 40);
        assert_eq!(f.look(p), Verdict::Feed);
        // blocks stop again after the audio task caught up: still fed
        tick(&mut p, 0, 0);
        assert_eq!(f.look(p), Verdict::Feed);
    }

    /// Each other part standing still is not fed either.
    #[test]
    fn a_stopped_dac_feed_sink_side_or_radio_is_not_fed() {
        for which in 0..3 {
            let mut f = Feeder::new();
            let mut p = Progress::default();
            f.look(p);
            let before = p;
            tick(&mut p, 300, 300);
            match which {
                0 => p.dac_irqs = before.dac_irqs,
                1 => p.dac_steps = before.dac_steps,
                _ => p.radio_polls = before.radio_polls,
            }
            let want = [Verdict::DacFeed, Verdict::SinkSide, Verdict::Radio][which];
            assert_eq!(f.look(p), want);
        }
    }
}
