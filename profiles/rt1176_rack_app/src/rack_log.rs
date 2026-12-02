// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rack's event log in the NOR, kept over power cycles (the walk trace's pattern,
//! `teensy41_audio_app/src/walk_flash.rs`): every ADC health event the M4 reports
//! (`osrf_rt1176_ipc::control::adc_ev`: a look that found an ADC off, a gate, a clear, a set-up
//! and its outcome, a bus recovery, each with the status registers read at that look) and a
//! counters row every [`SUMMARY_S`].  Read back on the USB log at the next boot ("rack log
//! (saved)" lines, [`replay_task`]); live events are logged as they are written.
//!
//! Where: `osrf_persist::rack_log` (records, ring, host tests), 0x7A_0000..0x7C_0000 (32
//! sectors, 2048 records of 64 B): in the NOR layout's reserved range
//! (docs/FIRMWARE_UPDATE_PACKAGES.md §5), above slot B and the planned factory slot, below the
//! settings; the asserts below.  At one row per 10 s plus events the ring holds ~5.5 h (31 of 32
//! sectors are older than this boot's head).  Wear: each sector is erased once per 2048 records
//! (once per ~5.6 h at rows only) plus one sector per boot; at most [`MAX_EVENTS`] events per
//! 10 s are written (the rest counted in the row), so even an ADC flapping without end erases a
//! sector at most every ~38 s: the W25Q128FW's 100k cycles last ~3.8 years of that.
//!
//! Audio: as the settings store, from the cooperative executor, code in OCRAM (build.rs
//! `OCRAM_CODE` `rack_log`), the NOR driver's commands with interrupts on, BUSY waited on
//! timers, one sector erased at a time and only under `nor_flash::lock`, reads in 32-byte
//! pieces with a yield between.
//!
//! Wrapping arithmetic throughout: each overflow check's panic location is a constant in the
//! DTCM, which has no room left.
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use embassy_time::{Instant, Timer};
use osrf_persist::rack_log::{self as rl, kind, Record, Scan, BYTES, WORDS};
use osrf_rt1176_ipc::control::adc_ev;

use crate::nor_flash as flash;

/// Docs §5's factory slot (planned) ends here; nothing else of the image paths reaches above.
const FACTORY_END: u32 = 0x62_0000;
const _: () = {
    use osrf_board_rt1176::slots;
    assert!(slots::slot_offset(1) + slots::SLOT_BYTES <= FACTORY_END);
    assert!(rl::REGION >= FACTORY_END && rl::REGION as usize >= crate::update::MAX_IMAGE_BYTES);
    assert!(rl::END <= osrf_persist::mix_names::REGION);
};

pub const SUMMARY_S: u64 = 10;
/// Event records written per summary window at most.
const MAX_EVENTS: u8 = 16;

/// Records written and writes failed this boot (the "rack health" line).
pub static WRITTEN: AtomicU32 = AtomicU32::new(0);
pub static FAILED: AtomicU32 = AtomicU32::new(0);
/// This boot's first record index and seq, once the scan is done (seq 0: not yet).
static START: AtomicU32 = AtomicU32::new(0);
static FIRST_SEQ: AtomicU32 = AtomicU32::new(0);

/// Record `i` into `out`, 32 bytes at a time with a yield between.  Buffers are the caller's:
/// the tasks' futures live in the full DTCM.
async fn read(i: u32, out: &mut [u8; BYTES]) -> Result<(), flash::FErr> {
    for (k, c) in out.chunks_mut(32).enumerate() {
        {
            let _g = flash::lock().await;
            flash::read(rl::addr(i).wrapping_add((k as u32).wrapping_mul(32)), c)?;
        }
        Timer::after_micros(10).await;
    }
    Ok(())
}

/// Record `i` written (its sector erased first if it is the sector's first) and read back.
async fn append(i: u32, r: &Record, back: &mut [u8; BYTES]) -> Result<(), flash::FErr> {
    let b = r.encode();
    {
        let _g = flash::lock().await;
        if rl::needs_erase(i % rl::RECORDS) {
            flash::erase_sector(rl::addr(i)).await?;
        }
        flash::program_page(rl::addr(i), &b).await?;
    }
    read(i, back).await?;
    if *back != b {
        return Err(flash::FErr::Verify);
    }
    Ok(())
}

fn summary(seq: u32, boot: u32, skipped: u8) -> Record {
    use crate::{flexio2, i2s_in, m4_restart};
    let c = &osrf_rt1176_ipc::shared().control;
    let health = osrf_phy_si446x_stream::HEALTH[0].load();
    let words = [
        c.adc1.load(Relaxed) & 0xFF | (c.adc2.load(Relaxed) & 0xFF) << 8 | (c.connected.load(Relaxed) & 0xFF) << 16,
        c.adc_gates.load(Relaxed),
        c.adc_reinits.load(Relaxed),
        i2s_in::RESTARTS.load(Relaxed),
        i2s_in::RESYNCS.load(Relaxed),
        i2s_in::CONCEALED.load(Relaxed),
        flexio2::FlexIoTx::stats().1,
        flexio2::TX_STALLS.load(Relaxed),
        health[2],
        m4_restart::count(),
        c.errors.load(Relaxed),
    ];
    Record { seq, boot, uptime_ms: Instant::now().as_millis() as u32, kind: kind::SUMMARY, aux: skipped, words }
}

/// `adc_ev` kinds by number, in OCRAM (no constants in the full DTCM).
#[link_section = ".osrf_cold.rack_log_names"]
static NAMES: [[u8; 8]; 7] = [*b"?       ", *b"REGS_OFF", *b"STOPPED ", *b"GATE    ", *b"CLEAR   ", *b"SETUP   ", *b"RECOVER "];
const _: () = assert!(adc_ev::REGS_OFF == 1 && adc_ev::STOPPED == 2 && adc_ev::GATE == 3 && adc_ev::CLEAR == 4 && adc_ev::SETUP == 5 && adc_ev::RECOVER == 6);

fn show(saved: bool, r: &Record) {
    let tag = if saved { " (saved)" } else { "" };
    let w = &r.words;
    match r.kind {
        kind::SUMMARY => defmt::info!(
            "rack log{=str}: boot {} #{} {} ms: adc1={} adc2={} panel={} gates={}/{} setups={}/{} i2s restarts={} resyncs={} concealed={} port underruns={} stalls={} radio recoveries={} m4_restarts={} panel_errors={} events_not_logged={}",
            tag, r.boot, r.seq, r.uptime_ms, w[0] & 0xFF, (w[0] >> 8) & 0xFF, (w[0] >> 16) & 0xFF,
            w[1] & 0xFFFF, w[1] >> 16, w[2] & 0xFFFF, w[2] >> 16, w[3], w[4], w[5], w[6], w[7], w[8], w[9], w[10], r.aux
        ),
        kind::ADC => {
            let what: &[u8] = NAMES.get((w[1] & 0xFF) as usize).unwrap_or(&NAMES[0]);
            defmt::warn!(
                "rack log{=str}: boot {} #{} {} ms: ADC{} {=[u8]:a} flag {}->{} DEVICE_STATUS {=u32:#04x} DIV_STATUS {=u32:#04x} CLK_STATUS {=u32:#04x} (read mask {=u32:#x}) detail {=u32:#x}; gpt {} us, M4 events dropped {}",
                tag, r.boot, r.seq, r.uptime_ms, ((w[1] >> 8) & 0xFF).wrapping_add(1), what, (w[1] >> 16) & 0xFF, w[1] >> 24,
                w[2] & 0xFF, (w[2] >> 8) & 0xFF, (w[2] >> 16) & 0xFF, (w[2] >> 24) & 7, w[3], w[0], w[4]
            );
        }
        k => defmt::info!("rack log{=str}: boot {} #{} {} ms: kind {}", tag, r.boot, r.seq, r.uptime_ms, k),
    }
}

/// A future polled from this module's code (OCRAM), not inlined into the executor's (ITCM).
struct Cold<F>(F);
impl<F: core::future::Future> core::future::Future for Cold<F> {
    type Output = F::Output;
    #[inline(never)]
    fn poll(self: core::pin::Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> core::task::Poll<F::Output> {
        // SAFETY: projecting the pinned future never moves it
        unsafe { self.map_unchecked_mut(|s| &mut s.0) }.poll(cx)
    }
}

/// After `rack_names::boot` (the NOR's LUT set): the boot scan, then the M4's events as they
/// come and a row every [`SUMMARY_S`].
#[embassy_executor::task]
pub async fn task() {
    Cold(run()).await
}

async fn run() {
    // off the boot's way to air
    Timer::after_secs(2).await;
    let t0 = Instant::now();
    let mut buf = [0u8; BYTES];
    let mut scan = Scan::default();
    let mut bad_reads = 0u32;
    for i in 0..rl::RECORDS {
        match read(i, &mut buf).await {
            Ok(()) => scan.see(i, Record::decode(&buf).as_ref()),
            Err(_) => bad_reads = bad_reads.wrapping_add(1),
        }
    }
    let (start, boot, mut seq) = (scan.start(), scan.boot(), scan.next_seq());
    START.store(start, Relaxed);
    FIRST_SEQ.store(seq, Relaxed);
    defmt::info!(
        "rack log: NOR {=u32:#x}..{=u32:#x}, {} records of {} B; scan {} ms ({} reads failed); this is boot {}, writing from record {} (seq {})",
        rl::REGION, rl::END, rl::RECORDS, BYTES, t0.elapsed().as_millis(), bad_reads, boot, start, seq
    );
    let log = &osrf_rt1176_ipc::shared().control.adc_log;
    let mut at = start;
    let mut next_row_s = Instant::now().as_secs().wrapping_add(SUMMARY_S);
    let (mut events, mut skipped) = (0u8, 0u8);
    loop {
        Timer::after_millis(100).await;
        let r = if let Some(ev) = log.pop() {
            if events < MAX_EVENTS {
                events = events.wrapping_add(1);
                let now_ms = Instant::now().as_millis() as u32;
                let age_ms = crate::time::now_us().wrapping_sub(ev[0]) / 1000;
                let mut words = [0u32; WORDS];
                words.iter_mut().zip(ev).for_each(|(d, v)| *d = v);
                words[4] = log.dropped.load(Relaxed);
                let r = Record { seq, boot, uptime_ms: now_ms.wrapping_sub(age_ms), kind: kind::ADC, aux: 0, words };
                show(false, &r);
                Some(r)
            } else {
                skipped = skipped.saturating_add(1);
                None
            }
        } else if Instant::now().as_secs() >= next_row_s {
            // (a row waits while events are queued: at most 1.6 s, MAX_EVENTS)
            next_row_s = next_row_s.wrapping_add(SUMMARY_S);
            let r = summary(seq, boot, skipped);
            (events, skipped) = (0, 0);
            Some(r)
        } else {
            None
        };
        let Some(r) = r else { continue };
        match append(at, &r, &mut buf).await {
            Ok(()) => {
                WRITTEN.fetch_add(1, Relaxed);
            }
            Err(e) => {
                FAILED.fetch_add(1, Relaxed);
                defmt::warn!("rack log: record {} (seq {}) not written: {}", at % rl::RECORDS, seq, e);
                flash::software_reset();
            }
        }
        // a failed slot is passed over, never programmed twice
        at = at.wrapping_add(1);
        seq = seq.wrapping_add(1);
    }
}

/// The records saved before this boot on the log, oldest first, at 30 s and every 3 minutes
/// to 10 minutes (the Mac's capture can start late); paced for the USB log.
#[embassy_executor::task]
pub async fn replay_task() {
    Cold(replay()).await
}

async fn replay() {
    Timer::after_secs(30).await;
    let mut round = 0u32;
    while FIRST_SEQ.load(Relaxed) == 0 {
        Timer::after_millis(100).await;
    }
    let (start, first) = (START.load(Relaxed), FIRST_SEQ.load(Relaxed));
    let mut buf = [0u8; BYTES];
    while Instant::now().as_secs() < 600 {
        round = round.wrapping_add(1);
        defmt::info!("rack log (saved): the records from before this boot follow, oldest first (round {})", round);
        let mut n = 0u32;
        for i in rl::older(start) {
            if read(i, &mut buf).await.is_err() {
                continue;
            }
            if let Some(r) = Record::decode(&buf).filter(|r| r.seq < first) {
                show(true, &r);
                n = n.wrapping_add(1);
                Timer::after_millis(5).await;
            }
        }
        defmt::info!("rack log (saved): {} records (round {})", n, round);
        Timer::after_secs(180).await;
    }
}
