// SPDX-License-Identifier: AGPL-3.0-or-later
//! Direct-mode receive bench against a PN9 transmitter: the DUAL_470 modem setup, RX_DATA on GPIO0
//! and RX_DATA_CLK on GPIO1 into the PIO port, the carrier stepped through +/-30 kHz; 64 received
//! words and the RSSI per step on the RTT log, scored on the host against x^9 + x^5 + 1.

#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_time::{Duration, Timer};
use osrf_board_pico2 as board;
use osrf_radio_si446x::{Setup, State};
use osrf_stream::phy::BitPort;

use defmt_rtt as _;
use panic_probe as _;

const CENTRE_HZ: u32 = 470_000_000;
const STEP_HZ: i32 = 3_000;
const STEPS: i32 = 10;   // -10..=10 -> +/-30 kHz

#[embassy_executor::main]
async fn main(_spawner: Spawner) {
    let r = board::resources();
    let mut radio = r.si4463;
    // OSRF_PN9_SWEEP=osamp: no bit port; both pins oversampled at 16 MHz and dumped for the host
    const SWEEP_MODE: &str = match option_env!("OSRF_PN9_SWEEP") { Some(t) => t, None => "carrier" };
    let mut osamp = None;
    let mut port_opt = None;
    if SWEEP_MODE == "osamp" { osamp = Some(r.direct.into_oversample()); } else { port_opt = Some(r.direct.into_rx()); }
    defmt::info!("OpenStageRF si4463_pn9_rx -- Pico 2, DUAL_470 setup, direct RX, carrier sweep +/-30 kHz");
    const TABLE: &str = match option_env!("OSRF_PN9_TABLE") { Some(t) => t, None => "h25" };
    let setup: &Setup = if TABLE == "h33" { &Setup::DUAL_470_H33 } else { &Setup::DUAL_470 };
    defmt::info!("table {} (h25 = DUAL_470 inner dev 50 kHz, h33 = DUAL_470_H33)", TABLE);
    match radio.apply(setup).await {
        Ok(p) => defmt::info!("apply: part {=u16:#06x}", p.part),
        Err(e) => defmt::error!("apply: {}", defmt::Debug2Format(&e)),
    }
    const MOD: &str = match option_env!("OSRF_PN9_MOD") { Some(m) => m, None => "gfsk4" };
    if MOD == "gfsk2" {
        use osrf_radio_si446x::{ModSource, ModType};
        let r = radio.set_modulation(ModType::Gfsk2, ModSource::Direct { gpio: 0, asynchronous: false }).await;
        defmt::info!("modulation 2-GFSK on the DUAL table: {}", defmt::Debug2Format(&r));
    }
    if let Err(e) = radio.configure_direct_rx(0, 1).await {
        defmt::error!("configure_direct_rx: {}", defmt::Debug2Format(&e));
    }
    // OSRF_PN9_AFCFIX=1: AFC_GAIN 0x0FFF (no AFC feedback to the PLL), which made raw 4-GFSK
    // direct RX bit-exact in the BER sweep (2026-09-30)
    if matches!(option_env!("OSRF_PN9_AFCFIX"), Some("1")) {
        let r = radio.set_property(0x202E, &[0x0F, 0xFF]).await;
        defmt::info!("AFC_GAIN 0x0FFF: {}", defmt::Debug2Format(&r));
    }
    if let Some(mut os) = osamp {
        let _ = radio.change_state(State::Ready).await;
        let _ = radio.set_frequency(CENTRE_HZ).await;
        let _ = radio.start_direct_rx().await;
        Timer::after_millis(300).await;
        static mut BUF: [u32; 2048] = [0; 2048];
        for cap in 0..3u32 {
            let buf = unsafe { &mut *core::ptr::addr_of_mut!(BUF) };
            os.capture(buf).await;
            let rssi = radio.rssi_inst().await.unwrap_or(0);
            defmt::info!("OSAMP capture {} rssi {} dBm: 2048 words = 32768 samples at 16 MHz", cap, rssi);
            for chunk in buf.chunks(8) {
                defmt::info!("OS {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}", chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7]);
            }
            Timer::after_secs(1).await;
        }
        defmt::info!("OSAMP done");
        loop { Timer::after_secs(1).await; }
    }
    let mut port = port_opt.unwrap();
    if SWEEP_MODE == "inf11" {
        // As inf10 but after a WARM re-arm: cold arm, sync on header A, then 1.7 ms before header
        // B issue a bare START_RX (as the pack does), wait for B's sync, then capture at the
        // chosen delay after B.  Does a warm-armed span go bad late?
        use osrf_radio_si446x::modem;
        radio.configure_ph_stream_rx(0, 1, true, 5 * 8191).await.unwrap();
        radio.set_interrupts(0, modem::SYNC_DETECT, 0).await.unwrap();
        static mut W: [u32; 2048] = [0; 2048];
        for &delay_ms in [120u64, 150, 180, 120, 150, 180, 120, 150, 180, 60, 60].iter() {
            let _ = radio.change_state(State::Ready).await;
            let _ = radio.get_int_status(true).await;
            radio.start_ph_stream_rx().await.unwrap();
            let t0 = embassy_time::Instant::now();
            let mut synced = None;
            while t0.elapsed() < Duration::from_secs(2) {
                let Ok(st) = radio.get_int_status(true).await else { continue };
                if st.modem_pend & modem::SYNC_DETECT != 0 { synced = Some(embassy_time::Instant::now()); break; }
            }
            let Some(ta) = synced else { defmt::info!("INF11 delay {} ms: no sync A", delay_ms); continue };
            Timer::at(ta + Duration::from_micros(249_800 - 1_700)).await;
            let _ = radio.get_int_status(true).await;
            radio.start_ph_stream_rx().await.unwrap();   // warm re-arm, as the pack does
            let t1 = embassy_time::Instant::now();
            let mut synced = None;
            while t1.elapsed() < Duration::from_millis(20) {
                let Ok(st) = radio.get_int_status(true).await else { continue };
                if st.modem_pend & modem::SYNC_DETECT != 0 { synced = Some(embassy_time::Instant::now()); break; }
            }
            let Some(tb) = synced else { defmt::info!("INF11 delay {} ms: header B missed after the warm re-arm", delay_ms); continue };
            Timer::at(tb + Duration::from_millis(delay_ms)).await;
            let w = unsafe { &mut *core::ptr::addr_of_mut!(W) };
            port.restart();
            port.read_all(w).await;
            defmt::info!("INF11 delay {} ms: 2048 words (B synced {} us after the re-arm)", delay_ms, (tb - t1).as_micros());
            for c in w.chunks(8) { defmt::info!("INF11 D{} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}", delay_ms, c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]); }
            Timer::after_millis(100).await;
        }
        defmt::info!("INF11 done");
        loop { Timer::after_secs(1).await; }
    }
    if SWEEP_MODE == "inf10" {
        // Does the packet handler's bit stream go bad late in a span?  Per header: arm from Ready,
        // sync, wait a chosen delay, capture 2048 pin words (66 ms) and let the host check the
        // stream's sync grid in them.  Delays 0, 60, 120, 150, 180 ms, three headers each.
        // OSRF_INF10_KNOB: "crslow" = bit-clock slow gear as fast as the fast gear (MODEM_BCR_GEAR).
        use osrf_radio_si446x::modem;
        radio.configure_ph_stream_rx(0, 1, true, 5 * 8191).await.unwrap();
        radio.set_interrupts(0, modem::SYNC_DETECT, 0).await.unwrap();
        const KNOB: &str = match option_env!("OSRF_INF10_KNOB") { Some(k) => k, None => "none" };
        let mut g = [0u8; 3];
        radio.get_property(0x2029, &mut g).await.unwrap();
        defmt::info!("INF10 knob {}: BCR_GEAR/MISC1/MISC0 as loaded {=[u8]:#04x}", KNOB, g);
        if KNOB == "crslow" { radio.set_property(0x2029, &[(g[0] & 0xF8) | ((g[0] >> 3) & 7)]).await.unwrap(); }
        if KNOB == "afcoff" { radio.set_property(0x2032, &[0x00]).await.unwrap(); }
        static mut W: [u32; 2048] = [0; 2048];
        for &delay_ms in [0u64, 60, 120, 150, 180, 0, 60, 120, 150, 180, 0, 60, 120, 150, 180].iter() {
            let _ = radio.change_state(State::Ready).await;
            let _ = radio.get_int_status(true).await;
            radio.start_ph_stream_rx().await.unwrap();
            let t0 = embassy_time::Instant::now();
            let mut synced = None;
            while t0.elapsed() < Duration::from_secs(2) {
                let Ok(st) = radio.get_int_status(true).await else { continue };
                if st.modem_pend & modem::SYNC_DETECT != 0 { synced = Some(embassy_time::Instant::now()); break; }
            }
            let Some(ts) = synced else { defmt::info!("INF10 delay {} ms: no sync", delay_ms); continue };
            Timer::at(ts + Duration::from_millis(delay_ms)).await;
            let w = unsafe { &mut *core::ptr::addr_of_mut!(W) };
            port.restart();
            port.read_all(w).await;
            defmt::info!("INF10 delay {} ms: 2048 words", delay_ms);
            for c in w.chunks(8) { defmt::info!("INF10 D{} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}", delay_ms, c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]); }
            Timer::after_millis(100).await;
        }
        defmt::info!("INF10 done");
        loop { Timer::after_secs(1).await; }
    }
    if SWEEP_MODE == "inf9" {
        // The pack's life, on the bench: arm, sync on a header, then re-arm with START_RX 1.33 ms
        // before every following header (interval 249.8 ms) for 12 cycles while sampling the RX
        // FIFO fill every millisecond.  Any millisecond with < 40 new bytes while a span should be
        // running is logged with its offset from the last header.
        use osrf_radio_si446x::modem;
        radio.configure_ph_stream_rx(0, 1, true, 5 * 8191).await.unwrap();
        radio.set_interrupts(0, modem::SYNC_DETECT, 0).await.unwrap();
        let _ = radio.change_state(State::Ready).await;
        let _ = radio.get_int_status(true).await;
        radio.start_ph_stream_rx().await.unwrap();
        let t0 = embassy_time::Instant::now();
        let mut synced = None;
        while t0.elapsed() < Duration::from_secs(2) {
            let Ok(st) = radio.get_int_status(true).await else { continue };
            if st.modem_pend & modem::SYNC_DETECT != 0 { synced = Some(embassy_time::Instant::now()); break; }
        }
        let Some(ts) = synced else { defmt::info!("INF9: no sync"); loop { Timer::after_secs(1).await; } };
        let _ = radio.fifo_info(true, false).await;
        // the header's sync block ends ~0.33 ms after SYNC_DETECT; the next header's preamble block
        // starts 249.8 ms - 0.67 ms after that sync
        let header_us: u64 = 249_800;
        let mut empty_run = 0u32;
        let mut dropouts = 0u32;
        for ms in 1..(12 * 250) as u64 {
            let t = ts + Duration::from_millis(ms);
            Timer::at(t).await;
            let since = (ms * 1000) % header_us;   // us since the last header sync (approx)
            // re-arm 1.33 ms + 0.67 ms (preamble block) before the next sync block
            if since >= header_us - 2_000 && since < header_us - 1_000 {
                let _ = radio.start_ph_stream_rx().await;
                let _ = radio.get_int_status(true).await;
            }
            let (count, _) = radio.fifo_info(false, false).await.unwrap_or((0, 0));
            let _ = radio.fifo_info(true, false).await;
            let in_span = since > 3_000 && since < header_us - 2_500;
            if in_span {
                if count < 40 { empty_run += 1; if empty_run == 3 { dropouts += 1; defmt::info!("INF9 dropout: {} us after the header sync (cycle {})", since, ms / 250); } } else { empty_run = 0; }
            } else {
                empty_run = 0;
            }
        }
        defmt::info!("INF9 done: {} dropouts in 12 cycles", dropouts);
        loop { Timer::after_secs(1).await; }
    }
    if SWEEP_MODE == "inf8" {
        // Does the packet handler drop out of its span before the next header?  After each sync,
        // read and reset the RX FIFO every millisecond for 240 ms: while the handler streams, ~124
        // bytes land per millisecond; a run of near-empty reads is a dropout.  Twenty headers.
        use osrf_radio_si446x::modem;
        radio.configure_ph_stream_rx(0, 1, true, 5 * 8191).await.unwrap();
        radio.set_interrupts(0, modem::SYNC_DETECT, 0).await.unwrap();
        let mut hist = [0u32; 26];   // dropout start in 10 ms bins, 25 = none
        for n in 0..20u32 {
            let _ = radio.change_state(State::Ready).await;
            let _ = radio.get_int_status(true).await;
            radio.start_ph_stream_rx().await.unwrap();
            let t0 = embassy_time::Instant::now();
            let mut synced = None;
            while t0.elapsed() < Duration::from_secs(2) {
                let Ok(st) = radio.get_int_status(true).await else { continue };
                if st.modem_pend & modem::SYNC_DETECT != 0 { synced = Some(embassy_time::Instant::now()); break; }
            }
            let Some(ts) = synced else { defmt::info!("INF8 {}: no sync", n); continue };
            let _ = radio.fifo_info(true, false).await;
            let mut empty_run = 0u32;
            let mut dropout: Option<u32> = None;
            let mut last_count = 0u8;
            for ms in 0..240u32 {
                Timer::at(ts + Duration::from_millis(ms as u64 + 1)).await;
                let (count, _) = radio.fifo_info(false, false).await.unwrap_or((0, 0));
                let _ = radio.fifo_info(true, false).await;
                last_count = count;
                if count < 40 { empty_run += 1; if empty_run == 3 && dropout.is_none() { dropout = Some(ms - 2); } } else { empty_run = 0; }
            }
            let bin = dropout.map(|d| (d / 10) as usize).unwrap_or(25);
            hist[bin] += 1;
            defmt::info!("INF8 header {}: dropout at {:?} ms (last fifo count {})", n, dropout, last_count);
        }
        defmt::info!("INF8 dropout histogram (10 ms bins, last = none): {:?}", hist);
        loop { Timer::after_secs(1).await; }
    }
    if SWEEP_MODE == "inf7" {
        // Does the pin bit count slip across a re-arm?  Capture from 6 ms before the next header,
        // issue START_RX 1.7 ms before it (during the capture), and let the host put every sync
        // word on one 332-bit grid -- or not.
        use osrf_radio_si446x::modem;
        use embassy_futures::join::join;
        radio.configure_ph_stream_rx(0, 1, true, 5 * 8191).await.unwrap();
        radio.set_interrupts(0, modem::SYNC_DETECT, 0).await.unwrap();
        static mut W: [u32; 2048] = [0; 2048];
        for pass in 0..3u32 {
            let _ = radio.change_state(State::Ready).await;
            let _ = radio.get_int_status(true).await;
            radio.start_ph_stream_rx().await.unwrap();
            let t0 = embassy_time::Instant::now();
            let mut synced = None;
            while t0.elapsed() < Duration::from_secs(2) {
                let Ok(st) = radio.get_int_status(true).await else { continue };
                if st.modem_pend & modem::SYNC_DETECT != 0 { synced = Some(embassy_time::Instant::now()); break; }
            }
            let Some(ts) = synced else { defmt::info!("INF7 pass {}: no sync", pass); continue };
            Timer::at(ts + Duration::from_micros(249_800 - 6_000)).await;
            let w = unsafe { &mut *core::ptr::addr_of_mut!(W) };
            port.restart();
            join(port.read_all(w), async {
                Timer::after_micros(4_300).await;
                radio.start_ph_stream_rx().await.unwrap();
            }).await;
            defmt::info!("INF7 pass {}: 2048 words from 6 ms before the header, START_RX at 4.3 ms in", pass);
            for c in w.chunks(8) { defmt::info!("INF7 P{} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}", pass, c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]); }
            Timer::after_millis(200).await;
        }
        defmt::info!("INF7 done");
        loop { Timer::after_secs(1).await; }
    }
    if SWEEP_MODE == "inf6" {
        // The pack's re-arm, on the bench: arm, wait for the header sync (t0), then 248 ms later
        // (five blocks before the next header) issue START_RX as the pack does and capture 2048 pin
        // words from that moment; a control pass captures the same window without the START_RX.
        // The host measures where the stream's sync words stop and resume around the header.
        use osrf_radio_si446x::{modem};
        radio.configure_ph_stream_rx(0, 1, true, 5 * 8191).await.unwrap();
        radio.set_interrupts(0, modem::SYNC_DETECT, 0).await.unwrap();
        static mut W: [u32; 2048] = [0; 2048];
        for pass in 0..4u32 {
            let rearm = pass % 2 == 0;
            let _ = radio.change_state(State::Ready).await;
            let _ = radio.get_int_status(true).await;
            radio.start_ph_stream_rx().await.unwrap();
            let t0 = embassy_time::Instant::now();
            let mut synced = None;
            while t0.elapsed() < Duration::from_secs(2) {
                let Ok(st) = radio.get_int_status(true).await else { continue };
                if st.modem_pend & modem::SYNC_DETECT != 0 { synced = Some(embassy_time::Instant::now()); break; }
            }
            let Some(ts) = synced else { defmt::info!("INF6 pass {}: no sync", pass); continue };
            // the next header is 750 blocks = 249.8 ms after this one's sync
            Timer::at(ts + Duration::from_micros(249_800 - 1_700)).await;
            let w = unsafe { &mut *core::ptr::addr_of_mut!(W) };
            port.restart();
            if rearm { radio.start_ph_stream_rx().await.unwrap(); }
            port.read_all(w).await;
            defmt::info!("INF6 pass {} ({}): 2048 words from 1.7 ms before the next header", pass, if rearm { "START_RX re-arm" } else { "no re-arm" });
            for c in w.chunks(8) { defmt::info!("INF6 P{} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}", pass, c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]); }
            Timer::after_millis(200).await;
        }
        defmt::info!("INF6 done");
        loop { Timer::after_secs(1).await; }
    }
    if SWEEP_MODE == "inf5" {
        // Against the rack's real stream (headers every 750 periods): arm the packet handler the
        // way the stream phy does, count preamble / sync / invalid-sync per second, and on the
        // first sync capture 2048 pin words for the host (are the stream's sync words in there?).
        use osrf_radio_si446x::modem;
        radio.configure_ph_stream_rx(0, 1, true, 5 * 8191).await.unwrap();
        radio.set_interrupts(0, modem::PREAMBLE_DETECT | modem::SYNC_DETECT | modem::INVALID_SYNC, 0).await.unwrap();
        // OSRF_INF5_KNOB: which receiver property to change (the stream is continuous, so a
        // detector that waits for a signal arrival / RSSI jump never restarts its search)
        const KNOB: &str = match option_env!("OSRF_INF5_KNOB") { Some(k) => k, None => "none" };
        match KNOB {
            "rssijmp0" => { radio.set_property(0x204D, &[0x00]).await.unwrap(); }
            "dsa0" => { radio.set_property(0x204D, &[0x00]).await.unwrap(); radio.set_property(0x205B, &[0x00, 0x00]).await.unwrap(); }
            "thresh32" => { radio.set_property(0x1001, &[32]).await.unwrap(); }
            "thresh8" => { radio.set_property(0x1001, &[8]).await.unwrap(); }
            _ => {}
        }
        defmt::info!("INF5 knob {}", KNOB);
        let _ = radio.get_int_status(true).await;
        radio.start_ph_stream_rx().await.unwrap();
        static mut W: [u32; 2048] = [0; 2048];
        let mut captured = false;
        let t0 = embassy_time::Instant::now();
        let mut sec = 0u64;
        let (mut pre, mut sync, mut isync) = (0u32, 0u32, 0u32);
        while t0.elapsed() < Duration::from_secs(8) {
            let Ok(st) = radio.get_int_status(true).await else { continue };
            if st.modem_pend & modem::PREAMBLE_DETECT != 0 { pre += 1; }
            if st.modem_pend & modem::INVALID_SYNC != 0 { isync += 1; }
            if st.modem_pend & modem::SYNC_DETECT != 0 {
                sync += 1;
                if !captured {
                    captured = true;
                    // 6 x 2048 words back to back = 393 ms: the next header period (250 ms) is inside
                    let w = unsafe { &mut *core::ptr::addr_of_mut!(W) };
                    port.restart();
                    defmt::info!("INF5 first sync at {} ms; 6 x 2048 pin words from just after it:", t0.elapsed().as_millis());
                    for seg in 0..6u32 {
                        port.read_all(w).await;
                        for c in w.chunks(8) { defmt::info!("INF5 W{} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}", seg, c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]); }
                    }
                }
            }
            let now = t0.elapsed().as_secs();
            if now > sec {
                sec = now;
                defmt::info!("INF5 t={}s: preamble {} sync {} invalid_sync {}", sec, pre, sync, isync);
                pre = 0; sync = 0; isync = 0;
            }
        }
        defmt::info!("INF5 done");
        loop { Timer::after_secs(1).await; }
    }
    if SWEEP_MODE == "inf4" {
        // Which configuration keeps the packet handler streaming for ever after one sync?  For
        // each: arm, wait for SYNC_DETECT, then drain the RX FIFO for 400 ms and count the bytes
        // (8191 = the RX_LEN limit, ~50 000 = infinite) and the FIFO-overflow / state at the end.
        use osrf_radio_si446x::{cmd, modem, ph};
        let _ = radio.change_state(State::Ready).await;
        let _ = radio.set_frequency(CENTRE_HZ).await;
        radio.set_property(0x1210, &[0x00]).await.unwrap();
        radio.set_property(0x120F, &[0x10]).await.unwrap();
        radio.set_interrupts(ph::PACKET_RX, modem::SYNC_DETECT, 0).await.unwrap();
        let mut pl = [0u8; 1];
        radio.get_property(0x1208, &mut pl).await.unwrap();
        defmt::info!("INF4 PKT_LEN as loaded: {=u8:#04x}", pl[0]);
        // (name, PKT_CONFIG1, shared field lengths 1..5, split RX field lengths 1..5, RX_LEN)
        let trials: [(&str, u8, bool, bool, u16); 3] = [
            ("baseline: RX_LEN 8191", 0x22, false, false, 0x1FFF),
            ("5 shared fields x 8191, RX_LEN 0", 0x22, true, false, 0),
            ("PH_FIELD_SPLIT, 5 RX fields x 8191, RX_LEN 0", 0xA2, false, true, 0),
        ];
        for (name, cfg1, shared, split, rxlen) in trials {
            radio.set_property(0x1206, &[cfg1]).await.unwrap();
            if shared {
                // fields 1..5: length 0x1FFF, config 0x10 (4FSK, no whitening), no CRC
                radio.set_property(0x120D, &[0x1F, 0xFF, 0x10, 0x00, 0x1F, 0xFF, 0x10, 0x00, 0x1F, 0xFF, 0x10, 0x00]).await.unwrap();
                radio.set_property(0x1219, &[0x1F, 0xFF, 0x10, 0x00, 0x1F, 0xFF, 0x10, 0x00]).await.unwrap();
            }
            if split {
                radio.set_property(0x1221, &[0x1F, 0xFF, 0x10, 0x00, 0x1F, 0xFF, 0x10, 0x00, 0x1F, 0xFF, 0x10, 0x00]).await.unwrap();
                radio.set_property(0x122D, &[0x1F, 0xFF, 0x10, 0x00, 0x1F, 0xFF, 0x10, 0x00]).await.unwrap();
            }
            let _ = radio.change_state(State::Ready).await;
            let _ = radio.fifo_info(true, false).await;
            let _ = radio.get_int_status(true).await;
            let l = rxlen.to_be_bytes();
            radio.command(&[cmd::START_RX, 0, 0, l[0], l[1], 0, 8, 8]).await.unwrap();
            let t0 = embassy_time::Instant::now();
            let mut synced = false;
            while t0.elapsed() < Duration::from_secs(3) {
                let Ok(st) = radio.get_int_status(true).await else { continue };
                if st.modem_pend & modem::SYNC_DETECT != 0 { synced = true; break; }
            }
            if !synced { defmt::info!("INF4 {}: no sync", name); continue; }
            let t1 = embassy_time::Instant::now();
            let (mut total, mut overflow, mut reads, mut syncs) = (0u32, 0u32, 0u32, 0u32);
            let mut buf = [0u8; 64];
            while t1.elapsed() < Duration::from_millis(600) {
                let (count, _) = radio.fifo_info(false, false).await.unwrap_or((0, 0));
                let n = (count as usize).min(64);
                if n > 0 { let _ = radio.read_rx_fifo(&mut buf[..n]).await; total += n as u32; reads += 1; }
                if let Ok(st) = radio.get_int_status(true).await { if st.chip_pend & 0x20 != 0 { overflow += 1; } if st.modem_pend & modem::SYNC_DETECT != 0 { syncs += 1; } }
            }
            let (state, _) = radio.device_state().await.unwrap_or((State::NoChange, 0));
            defmt::info!("INF4 {}: {} bytes drained in 600 ms ({} reads), {} more syncs, {} overflow flags, state {} at the end", name, total, reads, syncs, overflow, state as u8);
            Timer::after_millis(100).await;
        }
        defmt::info!("INF4 done");
        loop { Timer::after_secs(1).await; }
    }
    if SWEEP_MODE == "inf3" {
        // As inf2, but the pin capture (2048 words = 66 ms at 996 kb/s) starts right after START_RX
        // with the port freshly restarted, so the packet's bits are inside it whenever the sync came
        // within the window; the RX FIFO (raw, no de-whitening) is read 700 us after sync.  The host
        // correlates the 60 FIFO bytes with the pin bits around the sync time.
        use osrf_radio_si446x::{cmd, modem, ph};
        use embassy_futures::join::join;
        use embassy_futures::select::{select, Either};
        let _ = radio.change_state(State::Ready).await;
        let _ = radio.set_frequency(CENTRE_HZ).await;
        radio.set_property(0x1210, &[0x00]).await.unwrap();
        radio.set_property(0x120F, &[0x10]).await.unwrap();              // raw: 4FSK, no whitening
        radio.set_interrupts(ph::PACKET_RX, modem::SYNC_DETECT, 0).await.unwrap();
        static mut W: [u32; 2048] = [0; 2048];
        let mut hits = 0u32;
        for attempt in 0..40u32 {
            let w = unsafe { &mut *core::ptr::addr_of_mut!(W) };
            let _ = radio.change_state(State::Ready).await;
            let _ = radio.fifo_info(true, false).await;
            let _ = radio.get_int_status(true).await;
            port.restart();
            let t0 = embassy_time::Instant::now();
            radio.command(&[cmd::START_RX, 0, 0, 0x1F, 0xFF, 0, 8, 8]).await.unwrap();
            let t_start = t0.elapsed().as_micros();
            let mut fifo = [0u8; 128];
            let mut count = 0u8;
            let mut t_sync: u64 = 0;
            let (cap, _) = join(
                select(port.read_all(w), Timer::after_millis(200)),
                async {
                    loop {
                        if t0.elapsed() > Duration::from_millis(150) { break; }
                        let Ok(st) = radio.get_int_status(true).await else { continue };
                        if st.modem_pend & modem::SYNC_DETECT != 0 {
                            t_sync = t0.elapsed().as_micros();
                            Timer::after_micros(700).await;
                            count = radio.fifo_info(false, false).await.map(|(c, _)| c).unwrap_or(0);
                            let n = (count as usize).min(128);
                            if n > 0 { let _ = radio.read_rx_fifo(&mut fifo[..n]).await; }
                            break;
                        }
                    }
                },
            ).await;
            let complete = matches!(cap, Either::First(_));
            let t_cap = t0.elapsed().as_micros();
            defmt::info!("INF3 attempt {}: START_RX at {} us, sync at {} us, fifo {} bytes, capture {} ({} us)", attempt, t_start, t_sync, count, if complete { "complete" } else { "timed out" }, t_cap);
            if t_sync == 0 || !complete || count == 0 { continue; }
            hits += 1;
            let n = (count as usize).min(128);
            defmt::info!("INF3 fifo {=[u8]:02x}", fifo[..n]);
            // words around the sync: index = bits / 32, bits = (t_sync - t_start) us * 0.996
            let idx = (((t_sync - t_start) * 996) / 1000 / 32) as usize;
            let lo = idx.saturating_sub(12).min(2048 - 64);
            defmt::info!("INF3 words from index {} (sync expected near {}):", lo, idx);
            for c in w[lo..lo + 64].chunks(8) { defmt::info!("INF3 W {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}", c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]); }
            if hits >= 3 { break; }
            Timer::after_millis(50).await;
        }
        defmt::info!("INF3 done");
        loop { Timer::after_secs(1).await; }
    }
    if SWEEP_MODE == "inf2" {
        // Against si4463_tx dual_sweep (60-byte packets, 8-byte preamble, sync B42B, whitened field):
        // the packet handler syncs, RX_LEN 8191 keeps it streaming, and we grab 256 words from the
        // RX_DATA / RX_DATA_CLK pins from the moment of sync while the RX FIFO is read 700 us later.
        // Pass A: field whitening off in the receiver -> the FIFO holds the raw on-air bytes, to be
        // found inside the pin stream on the host.  Pass B: whitening on -> the FIFO must read
        // 3c de ad be ef ... (the packet handler's own decode).
        use osrf_radio_si446x::{cmd, modem, ph};
        use embassy_futures::join::join;
        let _ = radio.change_state(State::Ready).await;
        let _ = radio.set_frequency(CENTRE_HZ).await;
        radio.set_property(0x1210, &[0x00]).await.unwrap();              // no CRC check (RX_LEN runs past the packet)
        radio.set_interrupts(ph::PACKET_RX, modem::SYNC_DETECT, 0).await.unwrap();
        for (pass, fc) in [("A raw", 0x10u8), ("B dewhitened", 0x16u8), ("A raw", 0x10u8), ("B dewhitened", 0x16u8)] {
            radio.set_property(0x120F, &[fc]).await.unwrap();
            let _ = radio.change_state(State::Ready).await;
            let _ = radio.fifo_info(true, false).await;
            let _ = radio.get_int_status(true).await;
            radio.command(&[cmd::START_RX, 0, 0, 0x1F, 0xFF, 0, 8, 8]).await.unwrap();
            // drain the pin port so the capture starts fresh
            let mut w = [0u32; 256];
            let t0 = embassy_time::Instant::now();
            let mut synced = false;
            while t0.elapsed() < Duration::from_secs(2) {
                let Ok(st) = radio.get_int_status(true).await else { continue };
                if st.modem_pend & modem::SYNC_DETECT != 0 { synced = true; break; }
            }
            if !synced { defmt::info!("INF2 pass {}: no sync in 2 s", pass); continue; }
            let mut fifo = [0u8; 128];
            let mut count = 0u8;
            let (_, _) = join(
                async {
                    let mut k = 0;
                    while k < 256 { match port.read(&mut w[k..]).await { Ok(m) if m > 0 => k += m, _ => break } }
                },
                async {
                    Timer::after_micros(700).await;
                    count = radio.fifo_info(false, false).await.map(|(c, _)| c).unwrap_or(0);
                    let n = (count as usize).min(128);
                    if n > 0 { let _ = radio.read_rx_fifo(&mut fifo[..n]).await; }
                },
            ).await;
            let n = (count as usize).min(128);
            defmt::info!("INF2 pass {} (field cfg {=u8:#04x}): sync at {} ms, fifo {} bytes", pass, fc, t0.elapsed().as_millis(), count);
            defmt::info!("INF2 fifo {=[u8]:02x}", fifo[..n]);
            for c in w.chunks(8) { defmt::info!("INF2 W {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}", c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]); }
            Timer::after_millis(300).await;
        }
        defmt::info!("INF2 done");
        loop { Timer::after_secs(1).await; }
    }
    if SWEEP_MODE == "inf" {
        // "FIFO direct mode (infinite receive)": the packet handler finds preamble + sync in the
        // continuous PN9 stream (sync word = a verified 32-bit window of the sequence, from the
        // oversample capture), then streams the bits after it into the RX FIFO *and* onto the
        // RX_DATA / RX_DATA_CLK pins.  Both are scored on the host: is this the clean 4-level
        // decision the packet handler makes?
        use osrf_radio_si446x::{cmd, modem, ph};
        let _ = radio.change_state(State::Ready).await;
        let _ = radio.set_frequency(CENTRE_HZ).await;
        radio.set_property(0x120F, &[0x10]).await.unwrap();              // FIELD_1_CONFIG: 4FSK, no whitening
        radio.set_property(0x1210, &[0x00]).await.unwrap();              // FIELD_1_CRC_CONFIG: none
        radio.set_property(0x1100, &[0x03, 0x49, 0xbf, 0x2d, 0x42]).await.unwrap();   // 4-byte sync from the PN9
        radio.set_interrupts(ph::PACKET_RX | ph::RX_FIFO_ALMOST_FULL, modem::PREAMBLE_DETECT | modem::SYNC_DETECT | modem::INVALID_SYNC, 0).await.unwrap();
        let mut fifo = [0u8; 64];
        for &thresh in [16u8, 8, 4, 2, 0].iter() {
            radio.set_property(0x1001, &[thresh]).await.unwrap();       // PREAMBLE_CONFIG_STD_1.RX_THRESH bits
            let _ = radio.change_state(State::Ready).await;
            let _ = radio.fifo_info(true, false).await;
            let _ = radio.get_int_status(true).await;
            radio.command(&[cmd::START_RX, 0, 0, 0x1F, 0xFF, 0, 8, 8]).await.unwrap();   // RX_LEN 8191, stay in RX
            let (mut pre, mut sync, mut isync) = (0u32, 0u32, 0u32);
            let mut got = false;
            let t0 = embassy_time::Instant::now();
            while t0.elapsed() < Duration::from_secs(3) {
                let Ok(st) = radio.get_int_status(true).await else { continue };
                if st.modem_pend & modem::PREAMBLE_DETECT != 0 { pre += 1; }
                if st.modem_pend & modem::INVALID_SYNC != 0 { isync += 1; }
                if st.modem_pend & modem::SYNC_DETECT != 0 {
                    sync += 1;
                    if !got {
                        got = true;
                        // let the FIFO fill, then take 64 bytes of it and 64 words from the pins
                        Timer::after_micros(700).await;
                        let (count, _) = radio.fifo_info(false, false).await.unwrap_or((0, 0));
                        let n = (count as usize).min(64);
                        if n > 0 { let _ = radio.read_rx_fifo(&mut fifo[..n]).await; }
                        let mut w = [0u32; 64];
                        let mut k = 0;
                        while k < 64 { match port.read(&mut w[k..]).await { Ok(m) if m > 0 => k += m, _ => break } }
                        let rssi = radio.rssi_inst().await.unwrap_or(0);
                        defmt::info!("INF thresh {}: sync at {} ms, fifo {} bytes, rssi {} dBm", thresh, t0.elapsed().as_millis(), count, rssi);
                        defmt::info!("INF fifo {=[u8]:02x}", fifo[..n]);
                        for c in w.chunks(8) { defmt::info!("INF W {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}", c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]); }
                    }
                }
                Timer::after_millis(1).await;
            }
            defmt::info!("INF thresh {}: preamble {} sync {} invalid_sync {} in 3 s", thresh, pre, sync, isync);
        }
        defmt::info!("INF done");
        loop { Timer::after_secs(1).await; }
    }
    let mut words = [0u32; 64];
    // slicer sweep (OSRF_PN9_SWEEP=slicer): at the nominal carrier, try 4-FSK threshold / gain /
    // map settings one by one, 64 words each
    const SWEEP: &str = match option_env!("OSRF_PN9_SWEEP") { Some(t) => t, None => "carrier" };
    // BER-mode sweep (OSRF_PN9_SWEEP=ber, 2026-09-30): the properties WDS's "Enable BER mode"
    // sets for a preamble-less 2-GFSK direct stream that the 4-GFSK table does not already have,
    // one by one and together, each from the table's values; 64 words each, scored on the host
    if SWEEP == "ber" {
        let trials: [(&str, &[(u16, &[u8])]); 7] = [
            ("table", &[]),
            ("BCR_MISC1 0xC0", &[(0x202A, &[0xC0])]),
            ("AFC_GAIN 0x0FFF (no PLL feedback)", &[(0x202E, &[0x0F, 0xFF])]),
            ("AFC_MISC 0xA0", &[(0x2032, &[0xA0])]),
            ("RSSI_CONTROL2 0x10", &[(0x204D, &[0x10])]),
            ("PREAMBLE_CONFIG_STD_1 0x88", &[(0x1001, &[0x88])]),
            ("all five", &[(0x202A, &[0xC0]), (0x202E, &[0x0F, 0xFF]), (0x2032, &[0xA0]), (0x204D, &[0x10]), (0x1001, &[0x88])]),
        ];
        let mut pass = 0u32;
        loop {
            for (i, (name, props)) in trials.iter().enumerate() {
                let _ = radio.change_state(State::Ready).await;
                let _ = radio.apply(setup).await;
                let _ = radio.configure_direct_rx(0, 1).await;
                let mut ok = true;
                for (prop, val) in props.iter() {
                    ok &= radio.set_property(*prop, val).await.is_ok();
                }
                let _ = radio.set_frequency(CENTRE_HZ).await;
                let st = radio.start_direct_rx().await.is_ok();
                Timer::after(Duration::from_millis(80)).await;
                let mut drained = 0;
                while drained < 256 {
                    let mut tmp = [0u32; 16];
                    drained += port.read(&mut tmp).await.unwrap_or(0);
                }
                let mut n = 0;
                while n < 64 {
                    let mut tmp = [0u32; 16];
                    let got = port.read(&mut tmp).await.unwrap_or(0);
                    for w in tmp.iter().take(got) {
                        if n < 64 { words[n] = *w; n += 1; }
                    }
                }
                let rssi = radio.rssi_inst().await.unwrap_or(0);
                defmt::info!("BER pass {} trial {} (set {} start {}) rssi {} dBm: {}", pass, i, ok, st, rssi, name);
                for row in 0..8 {
                    let w = |k: usize| words[row * 8 + k];
                    defmt::info!("W {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}",
                        w(0), w(1), w(2), w(3), w(4), w(5), w(6), w(7));
                }
            }
            pass += 1;
            Timer::after_secs(1).await;
        }
    }
    if SWEEP == "slicer" {
        // (name, property, bytes)
        let trials: [(&str, u16, &[u8]); 16] = [
            ("table (TH 0x0022 GAIN1 0xe2 MAP 7)", 0x2037, &[0x00, 0x22]),
            ("TH 0x0010", 0x2037, &[0x00, 0x10]),
            ("TH 0x0040", 0x2037, &[0x00, 0x40]),
            ("TH 0x0080", 0x2037, &[0x00, 0x80]),
            ("TH 0x0100", 0x2037, &[0x01, 0x00]),
            ("TH 0x0200", 0x2037, &[0x02, 0x00]),
            ("TH 0x0400", 0x2037, &[0x04, 0x00]),
            ("TH 0x0800", 0x2037, &[0x08, 0x00]),
            ("TH back 0x0022, GAIN1 0x80", 0x2035, &[0x80]),
            ("GAIN1 0x40", 0x2035, &[0x40]),
            ("GAIN1 0xff", 0x2035, &[0xff]),
            ("GAIN1 0xe2, GAIN0 0x10", 0x2036, &[0x10]),
            ("GAIN0 0x80", 0x2036, &[0x80]),
            ("GAIN0 0xff", 0x2036, &[0xff]),
            ("MAP 0", 0x2039, &[0x00]),
            ("MAP 1", 0x2039, &[0x01]),
        ];
        let mut pass = 0u32;
        loop {
            for (i, (name, prop, val)) in trials.iter().enumerate() {
                let _ = radio.change_state(State::Ready).await;
                if i == 8 { let _ = radio.set_property(0x2037, &[0x00, 0x22]).await; }
                if i == 11 { let _ = radio.set_property(0x2035, &[0xe2]).await; }
                if i == 14 { let _ = radio.set_property(0x2036, &[0x00]).await; }
                let ok = radio.set_property(*prop, val).await.is_ok();
                let _ = radio.set_frequency(CENTRE_HZ).await;
                let s = radio.start_direct_rx().await.is_ok();
                Timer::after(Duration::from_millis(80)).await;
                let mut drained = 0;
                while drained < 256 {
                    let mut tmp = [0u32; 16];
                    drained += port.read(&mut tmp).await.unwrap_or(0);
                }
                let mut n = 0;
                while n < 64 {
                    let mut tmp = [0u32; 16];
                    let got = port.read(&mut tmp).await.unwrap_or(0);
                    for w in tmp.iter().take(got) {
                        if n < 64 { words[n] = *w; n += 1; }
                    }
                }
                let rssi = radio.rssi_inst().await.unwrap_or(0);
                defmt::info!("STEP pass {} offset {} kHz (set {} start {}) rssi {} dBm", pass, i as i32 * 3, ok, s, rssi);
                defmt::info!("TRIAL {}: {}", i, name);
                for row in 0..8 {
                    let w = |k: usize| words[row * 8 + k];
                    defmt::info!("W {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}",
                        w(0), w(1), w(2), w(3), w(4), w(5), w(6), w(7));
                }
            }
            pass += 1;
            let _ = radio.apply(setup).await;    // back to the table's values for the next pass
            let _ = radio.configure_direct_rx(0, 1).await;
            Timer::after_secs(1).await;
        }
    }
    let mut pass = 0u32;
    loop {
        for k in -STEPS..=STEPS {
            let hz = (CENTRE_HZ as i64 + (k * STEP_HZ) as i64) as u32;
            let _ = radio.change_state(State::Ready).await;
            let f = radio.set_frequency(hz).await.is_ok();
            let s = radio.start_direct_rx().await.is_ok();
            Timer::after(Duration::from_millis(80)).await;
            // let the port's stale words go, then take 64 fresh ones
            let mut n = 0;
            let mut drained = 0;
            while drained < 256 {
                let mut tmp = [0u32; 16];
                drained += port.read(&mut tmp).await.unwrap_or(0);
            }
            while n < 64 {
                let mut tmp = [0u32; 16];
                let got = port.read(&mut tmp).await.unwrap_or(0);
                for w in tmp.iter().take(got) {
                    if n < 64 {
                        words[n] = *w;
                        n += 1;
                    }
                }
            }
            let rssi = radio.rssi_inst().await.unwrap_or(0);
            defmt::info!("STEP pass {} offset {} kHz (set {} start {}) rssi {} dBm", pass, k * STEP_HZ / 1000, f, s, rssi);
            for row in 0..8 {
                let w = |i: usize| words[row * 8 + i];
                defmt::info!("W {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x} {=u32:08x}",
                    w(0), w(1), w(2), w(3), w(4), w(5), w(6), w(7));
            }
        }
        pass += 1;
        Timer::after_secs(2).await;
    }
}
