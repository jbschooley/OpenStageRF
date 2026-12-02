// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![allow(async_fn_in_trait)]

//! Direct-mode bitstream bench (plan step C): [`run`] frames one block per
//! period on `tx` with a payload derived from the period, and reads `rx`
//! through a [`Deframer`], logging every second how many blocks arrived,
//! how many carried the payload their period predicts, and the deframer's
//! locks, re-locks, misses and blocks without a period.  On the Pico 2
//! loopback it proves the PIO programs and the deframer's speed at
//! 996 kb/s; between two radios it is the first stream link test.
//!
//! The transmitter is paced by the port's back-pressure; the receiver
//! reads four words at a time.

use embassy_futures::join::join;
use embassy_time::{Duration, Instant, Ticker};
use osrf_stream::phy::BitPort;
use osrf_stream::{Deframer, Format, Framer, RxBlock};

/// What block `period` carries.
pub fn payload_for(period: u32, out: &mut [u8]) {
    for (i, b) in out.iter_mut().enumerate() {
        *b = (period.wrapping_mul(31).wrapping_add(i as u32 * 7)) as u8;
    }
}

#[derive(Clone, Copy, Debug, Default, defmt::Format)]
pub struct Counts {
    pub delivered: u32,
    pub payload_ok: u32,
    pub sync_bad: u32,
    pub gaps: u32,
}

/// Run forever: transmit on `tx`, receive on `rx`, log once a second.
pub async fn run<T: BitPort, R: BitPort>(format: Format, tx: &mut T, rx: &mut R) -> ! {
    let tx_task = async {
        let mut framer = Framer::new(format);
        let mut period = 0u32;
        let mut payload = [0u8; osrf_stream::MAX_PAYLOAD];
        let n = format.payload_bytes as usize;
        loop {
            payload_for(period, &mut payload[..n]);
            let mut words = [0u32; 16];
            let mut k = 0;
            framer.push_block(period, &payload[..n], &mut |w| {
                words[k] = w;
                k += 1;
            });
            if tx.write(&words[..k]).await.is_err() {
                defmt::error!("stream bench: tx port error");
                embassy_time::Timer::after_secs(1).await;
            }
            period = period.wrapping_add(1);
        }
    };
    let rx_task = async {
        let mut deframer = Deframer::new(format);
        let mut counts = Counts::default();
        let mut last_period: Option<u32> = None;
        let mut stats = Ticker::every(Duration::from_secs(1));
        let mut next_log = Instant::now() + Duration::from_secs(1);
        let n = format.payload_bytes as usize;
        loop {
            let mut words = [0u32; 4];
            let got = match rx.read(&mut words).await {
                Ok(g) => g,
                Err(_) => {
                    defmt::error!("stream bench: rx port error");
                    stats.next().await;
                    continue;
                }
            };
            for w in &words[..got] {
                deframer.push_word(*w, &mut |b: &RxBlock| {
                    let Some(p) = b.period else { return };
                    counts.delivered += 1;
                    if !b.sync_ok {
                        counts.sync_bad += 1;
                    }
                    if let Some(lp) = last_period {
                        if p != lp.wrapping_add(1) {
                            counts.gaps += 1;
                        }
                    }
                    last_period = Some(p);
                    let mut expect = [0u8; osrf_stream::MAX_PAYLOAD];
                    payload_for(p, &mut expect[..n]);
                    if b.payload() == &expect[..n] {
                        counts.payload_ok += 1;
                    }
                });
            }
            if Instant::now() >= next_log {
                next_log += Duration::from_secs(1);
                let s = deframer.stats;
                defmt::info!(
                    "stream: {} blocks, {} payload ok, {} bad sync, {} gaps, period {:?}; locks {} relocks {} unlocks {} misses {} unassigned {} overruns {}",
                    counts.delivered,
                    counts.payload_ok,
                    counts.sync_bad,
                    counts.gaps,
                    last_period,
                    s.locks,
                    s.relocks,
                    s.unlocks,
                    s.misses,
                    s.unassigned,
                    s.overruns
                );
                counts = Counts::default();
            }
        }
    };
    join(tx_task, rx_task).await;
    unreachable!()
}
