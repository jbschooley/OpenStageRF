// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![no_main]

//! Pico 2 + Si4463 bench receiver (plan step C / A4): brings the module
//! up through the packet-mode Phy adapter, logs `PART_INFO`, then logs
//! every packet.  Pair with `pico2_radio_tx`.  `OSRF_RX_CONFIG` selects the bench modes: `dual`
//! (packet error rate against si4463_tx dual_packets / dual_sweep), `seg` (per-second preamble /
//! sync / packet counts), `trace`, `diag` (receiver-side probes), `dtx*` (transmit timing and
//! FIFO fill per table -- how the MODEM_TX_RAMP_DELAY cut was found, plan R2).

use embassy_executor::Spawner;
use embassy_time::Timer;
use osrf_board_pico2 as board;
use osrf_phy_api::Phy;
use osrf_phy_si446x_packet::{Si446xConfig, Si446xPhy};

use defmt_rtt as _;
use panic_probe as _;
use core::sync::atomic::{AtomicU32, Ordering};

static GOOD: AtomicU32 = AtomicU32::new(0);
static CRC_BAD: AtomicU32 = AtomicU32::new(0);
static ERRS: AtomicU32 = AtomicU32::new(0);
static LOST: AtomicU32 = AtomicU32::new(0);
static LAST_SEQ: AtomicU32 = AtomicU32::new(0);
static RSSI_SUM: AtomicU32 = AtomicU32::new(0);   // sum of -rssi (positive)

/// Every 4 s: the packet counts since boot.
#[embassy_executor::task]
async fn per_report() {
    loop {
        Timer::after_secs(4).await;
        let good = GOOD.load(Ordering::Relaxed);
        defmt::info!(
            "PER: {} good frames, {} crc bad, {} errors, {} lost by sequence, mean rssi -{} dBm (last seq {})",
            good,
            CRC_BAD.load(Ordering::Relaxed),
            ERRS.load(Ordering::Relaxed),
            LOST.load(Ordering::Relaxed),
            RSSI_SUM.load(Ordering::Relaxed) / good.max(1),
            LAST_SEQ.load(Ordering::Relaxed)
        );
    }
}

const RX_CONFIG: &str = match option_env!("OSRF_RX_CONFIG") { Some(m) => m, None => "bench" };
const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() { return false; }
    let mut i = 0;
    while i < a.len() { if a[i] != b[i] { return false; } i += 1; }
    true
}
/// "bench" / "dtx" run the 2-GFSK 100 kb/s bench table; every other mode the table
/// `OSRF_RX_TABLE` names (dual = the 4-GFSK DUAL table, the default; h33; b500k; narrow).
const RX_TABLE: &str = match option_env!("OSRF_RX_TABLE") { Some(t) => t, None => "dual" };
const CONFIG: Si446xConfig = if same(RX_CONFIG, "bench") || same(RX_CONFIG, "dtx") {
    Si446xConfig::BENCH_470
} else if same(RX_TABLE, "h33") {
    Si446xConfig { setup: osrf_radio_si446x::Setup::DUAL_470_H33, ..Si446xConfig::BENCH_470 }
} else if same(RX_TABLE, "b500k") {
    Si446xConfig::BENCH_470_500K
} else if same(RX_TABLE, "narrow") {
    Si446xConfig::NARROW_470
} else {
    Si446xConfig::DUAL_470
};

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let mut r = board::resources();
    defmt::info!("OpenStageRF Si4463 bench RX — Pico 2");
    let mut phy = Si446xPhy::new(&mut r.si4463);
    if let Err(e) = phy.configure(&CONFIG).await {
        defmt::error!("radio configure failed: {}", defmt::Debug2Format(&e));
        loop {
            Timer::after_millis(1000).await;
        }
    }
    let part = *phy.radio().part();
    defmt::info!(
        "Si{=u16:x} rev {=u8:#04x} rom {=u8:#04x}; {} Hz, {} sym/s, table {} bytes",
        part.part,
        part.chip_rev,
        part.rom_id,
        CONFIG.setup.frequency_hz,
        CONFIG.setup.symbol_rate,
        CONFIG.setup.table.len()
    );
    if CONFIG.setup.table.len() <= 1 {
        defmt::warn!("no WDS modem table: the receiver will not decode anything");
    }
    if RX_CONFIG == "dtxi" {
        // On the DUAL table the first packet after configure goes out whole (64 bytes leave the
        // FIFO); every later one is cut after 8 bytes and PACKET_SENT still fires.  What breaks
        // the run: a state, the ramp delay, the table?  Each experiment: 4 packets, the time to
        // PACKET_SENT and how many bytes left the FIFO.
        use osrf_radio_si446x::{cmd, prop, ModSource, ModType, State, TxOsr};
        let exps = ["baseline", "ramp_delay 1", "sleep before each", "complete to SPI_ACTIVE", "reconfigure each", "500K table + 4-GFSK 498k/187.5k", "500K table 2-GFSK as is", "DUAL, 2-GFSK", "DUAL, no whitening", "DUAL, 4FSK bits off"];
        for (ei, exp) in exps.iter().enumerate() {
            let cfg = if ei == 5 || ei == 6 { Si446xConfig::BENCH_470_500K } else { Si446xConfig::DUAL_470 };
            phy.configure(&cfg).await.unwrap();
            let radio = phy.radio();
            match ei {
                1 => radio.set_property(0x2018, &[0x01]).await.unwrap(),
                5 => {
                    radio.set_modulation(ModType::Gfsk4, ModSource::PacketHandler).await.unwrap();
                    radio.set_data_rate(498_000, TxOsr::X10).await.unwrap();
                    radio.set_deviation(187_500).await.unwrap();
                }
                7 => radio.set_modulation(ModType::Gfsk2, ModSource::PacketHandler).await.unwrap(),
                8 => radio.set_property(prop::PKT_FIELD_1_CONFIG, &[0x10]).await.unwrap(),
                9 => { radio.set_property(prop::PKT_CONFIG1, &[0x02]).await.unwrap(); radio.set_property(prop::PKT_FIELD_1_CONFIG, &[0x04]).await.unwrap(); }
                _ => {}
            }
            defmt::info!("--- {}", exp);
            for i in 0..4u32 {
                if ei == 4 && i > 0 { phy.configure(&cfg).await.unwrap(); }
                let radio = phy.radio();
                if ei == 2 { radio.change_state(State::Sleep).await.unwrap(); Timer::after_millis(2).await; }
                let mut fifo = [0u8; 65];
                fifo[0] = cmd::WRITE_TX_FIFO;
                for (k, b) in fifo[1..].iter_mut().enumerate() { *b = k as u8 ^ i as u8; }
                radio.fifo_info(true, true).await.unwrap();
                radio.get_int_status(true).await.unwrap();
                radio.command(&fifo).await.unwrap();
                let complete = if ei == 3 { (State::SpiActive as u8) << 4 } else { 0x30 };
                let t0 = embassy_time::Instant::now();
                radio.command(&[cmd::START_TX, 0, complete, 0, 64, 0, 0]).await.unwrap();
                radio.wait_irq().await.unwrap();
                let dt = t0.elapsed().as_micros();
                let s = radio.get_int_status(true).await.unwrap();
                let (_, space_after) = radio.fifo_info(false, false).await.unwrap();
                defmt::info!("pkt {}: {} us, ph_pend {=u8:#04x} chip_pend {=u8:#04x}, bytes sent {}", i, dt, s.ph_pend, s.chip_pend, space_after - 65);
                Timer::after_millis(30).await;
            }
        }
        loop { Timer::after_secs(1).await; }
    }
    if RX_CONFIG == "dtxr" {
        // START_TX..PACKET_SENT for a 64-byte packet on every table, then the DUAL table with the
        // data rate written down to 100 kb/s: is the instant "packet sent" a table thing or a rate thing?
        let cfgs: [(&str, Si446xConfig); 5] = [
            ("BENCH_470 2-GFSK 100k", Si446xConfig::BENCH_470),
            ("BENCH_470_500K 2-GFSK 500k", Si446xConfig::BENCH_470_500K),
            ("NARROW_470 4-GFSK 330k", Si446xConfig::NARROW_470),
            ("DUAL_470_H33 4-GFSK 500k", Si446xConfig { setup: osrf_radio_si446x::Setup::DUAL_470_H33, ..Si446xConfig::BENCH_470 }),
            ("DUAL_470 4-GFSK 498k", Si446xConfig::DUAL_470),
        ];
        let mut payload = [0u8; 64];
        for (i, b) in payload.iter_mut().enumerate() { *b = i as u8; }
        for (name, cfg) in cfgs.iter() {
            for rate in [0u32, 100_000, 249_000] {
                if let Err(e) = phy.configure(cfg).await { defmt::error!("configure {}: {}", name, defmt::Debug2Format(&e)); continue; }
                let radio = phy.radio();
                if rate != 0 { radio.set_data_rate(rate, osrf_radio_si446x::TxOsr::X10).await.unwrap(); }
                let (mut lo, mut hi, mut sum) = (u64::MAX, 0u64, 0u64);
                for _ in 0..10 {
                    let t0 = embassy_time::Instant::now();
                    let r = radio.tx(&payload).await;
                    let dt = t0.elapsed().as_micros();
                    if let Err(e) = r { defmt::error!("tx: {}", defmt::Debug2Format(&e)); }
                    sum += dt; lo = lo.min(dt); hi = hi.max(dt);
                    Timer::after_millis(20).await;
                }
                defmt::info!("TX timing {} (data rate override {}): 64 B packet min {} max {} mean {} us", name, rate, lo, hi, sum / 10);
            }
        }
        loop { Timer::after_secs(1).await; }
    }
    if RX_CONFIG == "dtx4" || RX_CONFIG == "dtx" {
        // Time START_TX -> PACKET_SENT for a full 64-byte packet: the on-air length of one
        // packet-handler frame on this table ("dtx4" = DUAL 4-GFSK, "dtx" = BENCH 2-GFSK 100 kb/s)
        use osrf_radio_si446x::{prop, ModSource, ModType};
        let radio = phy.radio();
        let mut payload = [0u8; 64];
        for (i, b) in payload.iter_mut().enumerate() { *b = i as u8; }
        // per (modulation, preamble bytes): the on-air time tells whether the preamble goes out and
        // at which bit rate (56 more preamble bytes = 450 us at 996 kb/s, 900 us at 498 kb/s)
        // (modulation, preamble bytes, PKT_CONFIG1, PKT_FIELD_1_CONFIG): the DUAL table's packet
        // handler finishes a 64-byte packet in ~0 us whatever the modulation or preamble; which of
        // its 4FSK bits (PKT_CONFIG1 0x20, FIELD_1_CONFIG 0x10) or the phy's 0x02 does that?
        const SEGS: [(ModType, u8, u8, u8); 8] = [
            (ModType::Gfsk4, 8, 0x22, 0x16), (ModType::Gfsk4, 8, 0x02, 0x16), (ModType::Gfsk4, 8, 0x22, 0x14),
            (ModType::Gfsk4, 8, 0x22, 0x06), (ModType::Gfsk4, 8, 0x02, 0x04), (ModType::Gfsk4, 8, 0x02, 0x06),
            (ModType::Gfsk2, 8, 0x02, 0x06), (ModType::Gfsk2, 8, 0x02, 0x04),
        ];
        loop {
            for &(mt, pre, c1, f1) in SEGS.iter() {
                radio.set_modulation(mt, ModSource::PacketHandler).await.unwrap();
                radio.set_property(prop::PREAMBLE_TX_LENGTH, &[pre]).await.unwrap();
                radio.set_property(prop::PKT_CONFIG1, &[c1]).await.unwrap();
                radio.set_property(prop::PKT_FIELD_1_CONFIG, &[f1]).await.unwrap();
                defmt::info!("PKT_CONFIG1 {=u8:#04x} FIELD_1_CONFIG {=u8:#04x}", c1, f1);
                let mut rb = [0u8; 2];
                radio.get_property(prop::MODEM_MOD_TYPE, &mut rb[..1]).await.unwrap();
                radio.get_property(prop::PREAMBLE_TX_LENGTH, &mut rb[1..]).await.unwrap();
                let st = radio.get_int_status(true).await.unwrap();
                defmt::info!("readback: MOD_TYPE {=u8:#04x} PREAMBLE_TX_LENGTH {} chip_pend {=u8:#04x} ph_pend {=u8:#04x}", rb[0], rb[1], st.chip_pend, st.ph_pend);
                let (mut lo, mut hi, mut sum) = (u64::MAX, 0u64, 0u64);
                for _ in 0..20 {
                    let t0 = embassy_time::Instant::now();
                    let r = radio.tx(&payload).await;
                    let dt = t0.elapsed().as_micros();
                    if let Err(e) = r { defmt::error!("tx: {}", defmt::Debug2Format(&e)); }
                    sum += dt; lo = lo.min(dt); hi = hi.max(dt);
                    Timer::after_millis(20).await;
                }
                defmt::info!("TX timing ({}): mod {} preamble {} B, 64 B field: START_TX..PACKET_SENT min {} max {} mean {} us", RX_CONFIG, mt as u8, pre, lo, hi, sum / 20);
            }
        }
    }
    if RX_CONFIG == "seg" {
        // Pair of si4463_tx's dual_sweep: count preamble / sync / packet / CRC events per second and
        // print every packet's (seq, modulation, preamble bytes).  OSRF_DIAG_MOD=gfsk2 puts the
        // receiver on 2-GFSK for the 2-GFSK segments (same table, 498 kb/s).
        use osrf_radio_si446x::{chip, modem, ph, ModSource, ModType};
        const MOD: &str = match option_env!("OSRF_DIAG_MOD") { Some(m) => m, None => "gfsk4" };
        // OSRF_DIAG_FREQ: receiver carrier in kHz (off-channel = the false-detection floor)
        const FREQ: &str = match option_env!("OSRF_DIAG_FREQ") { Some(f) => f, None => "470000" };
        let khz: u32 = FREQ.bytes().fold(0u32, |a, c| a * 10 + (c - b'0') as u32);
        if khz != 470_000 { phy.set_frequency_khz(khz).await.unwrap(); }
        defmt::info!("SEG receiver carrier {} kHz", khz);
        let radio = phy.radio();
        if MOD == "gfsk2" {
            radio.set_modulation(ModType::Gfsk2, ModSource::PacketHandler).await.unwrap();
        }
        defmt::info!("SEG receiver: modulation {} on the DUAL table", MOD);
        radio
            .set_interrupts(
                ph::PACKET_RX | ph::CRC_ERROR,
                modem::PREAMBLE_DETECT | modem::SYNC_DETECT | modem::INVALID_SYNC,
                chip::CMD_ERROR,
            )
            .await
            .unwrap();
        // RX_LEN must be the transmitter's TX_LEN (the phy's payload_max): the CRC is checked
        // after that many bytes, so 255 here made every good frame a "CRC error" with clean data
        radio.rx_start(CONFIG.payload_max as u16).await.unwrap();
        let (mut pre, mut sync, mut isync, mut pkt, mut crc) = (0u32, 0u32, 0u32, 0u32, 0u32);
        let mut ticks = 0u32;
        let mut burst_max: i16 = -130;   // strongest CURR_RSSI seen since the last poll: the burst level
        let mut sec_max: i16 = -130;
        let mut sec_min: i16 = 0;      // quietest read of the second: the noise / interference floor
        loop {
            // 20 ms of back-to-back RSSI reads instead of a sleep: a 0.7 ms frame is ~7 samples
            let t0 = embassy_time::Instant::now();
            burst_max = -130;
            while t0.elapsed() < embassy_time::Duration::from_millis(20) {
                // a read of raw 0 (-130) shows up right at a re-arm: not a floor value
                if let Ok(r) = radio.rssi_inst().await { if r > burst_max { burst_max = r; } if r < sec_min && r > -130 { sec_min = r; } }
            }
            if burst_max > sec_max { sec_max = burst_max; }
            ticks += 1;
            let Ok(s) = radio.get_int_status(true).await else { continue };
            if s.modem_pend & modem::PREAMBLE_DETECT != 0 { pre += 1; }
            if s.modem_pend & modem::SYNC_DETECT != 0 { sync += 1; }
            if s.modem_pend & modem::INVALID_SYNC != 0 { isync += 1; }
            let mut rearm = s.ph_pend & (ph::RX_FIFO_ALMOST_FULL | ph::CRC_ERROR) != 0;
            if s.ph_pend & ph::CRC_ERROR != 0 {
                crc += 1;
                // OSRF_DIAG_DUMP=1: read the failed packet out anyway (the FIFO keeps it until the
                // re-arm resets it) so the host can count bit errors against the known pattern
                if option_env!("OSRF_DIAG_DUMP").is_some() {
                    let (count, _) = radio.fifo_info(false, false).await.unwrap_or((0, 0));
                    let mut buf = [0u8; 128];
                    let n = (count as usize).min(buf.len());
                    if n > 0 { let _ = radio.read_rx_fifo(&mut buf[..n]).await; }
                    if crc == 1 { defmt::info!("first failed frame, whole FIFO: {=[u8]:#04x}", buf[..n]); }
                    let mut ms = [0u8; 8];
                    let _ = radio.command_response(&[0x22, 0xFF], &mut ms).await;
                    defmt::info!("BAD {} rssi {} burst {} afc {} {=[u8]:#04x}", count, (ms[2] as i16) / 2 - 130, burst_max, i16::from_be_bytes([ms[6], ms[7]]), buf[..n]);
                }
            }
            if s.ph_pend & ph::PACKET_RX != 0 {
                pkt += 1;
                rearm = true;
                let (count, _) = radio.fifo_info(false, false).await.unwrap_or((0, 0));
                let mut buf = [0u8; 128];
                let n = (count as usize).min(buf.len());
                if n > 0 { let _ = radio.read_rx_fifo(&mut buf[..n]).await; }
                if n >= 11 && buf[1..5] == [0xDE, 0xAD, 0xBE, 0xEF] {
                    let mut ms = [0u8; 8];
                    let _ = radio.command_response(&[0x22, 0xFF], &mut ms).await;
                    defmt::info!("PKT seq {} mod {} tag {} ({} bytes) rssi {} burst {}", u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]), buf[9], buf[10], count, (ms[2] as i16) / 2 - 130, burst_max);
                } else {
                    defmt::info!("PKT {} bytes, head {=[u8]:#04x}", count, buf[..n.min(12)]);
                }
            }
            if rearm { let _ = radio.rx_start(CONFIG.payload_max as u16).await; }
            if ticks % 50 == 0 {
                defmt::info!("SEG t={}s: preamble {} sync {} inv_sync {} pkt {} crc_err {} rssi max {} floor {} dBm", ticks / 50, pre, sync, isync, pkt, crc, sec_max, sec_min);
                pre = 0; sync = 0; isync = 0; pkt = 0; crc = 0; sec_max = -130; sec_min = 0;
            }
        }
    }
    if RX_CONFIG == "trace" {
        // RSSI / modem-status trace around the first few bursts: what does the receiver see across
        // one 613 us 4-GFSK packet?  GET_MODEM_STATUS (pend cleared per read) every ~90 us.
        let radio = phy.radio();
        let mut p = [0u8; 16];
        for (name, prop) in [("MODEM 0x2018", 0x2018u16), ("MODEM 0x2028", 0x2028), ("MODEM 0x2038", 0x2038), ("MODEM 0x2048", 0x2048), ("MODEM 0x2058", 0x2058)] {
            radio.get_property(prop, &mut p).await.unwrap();
            defmt::info!("{}: {=[u8]:#04x}", name, p);
        }
        radio.set_property(0x0102, &[0x3F]).await.unwrap();   // INT_CTL_MODEM_ENABLE: all modem flags pend
        radio.rx_start(255).await.unwrap();
        const N: usize = 48;
        let mut ring = [([0u8; 8], 0u64); N];
        let mut head = 0usize;
        let mut after: Option<usize> = None;
        let mut dumps = 0u32;
        let t0 = embassy_time::Instant::now();
        loop {
            let mut m = [0u8; 8];
            if radio.command_response(&[0x22, 0x00], &mut m).await.is_err() { continue; }
            ring[head] = (m, t0.elapsed().as_micros());
            head = (head + 1) % N;
            let rssi = (m[2] as i16) / 2 - 130;
            match after {
                None if rssi > -80 => after = Some(30),
                Some(0) => {
                    dumps += 1;
                    defmt::info!("--- trace {} (us, pend, status, curr_rssi, latch_rssi, afc)", dumps);
                    for k in 0..N {
                        let (b, t) = ring[(head + k) % N];
                        defmt::info!("{} {=u8:#04x} {=u8:#04x} {} {} {}", t, b[0], b[1], (b[2] as i16) / 2 - 130, (b[3] as i16) / 2 - 130, i16::from_be_bytes([b[6], b[7]]));
                    }
                    after = None;
                    let s = radio.get_int_status(true).await.unwrap();
                    defmt::info!("int: ph {=u8:#04x} modem {=u8:#04x} chip {=u8:#04x}", s.ph_pend, s.modem_pend, s.chip_pend);
                    let _ = radio.rx_start(255).await;
                    if dumps >= 3 { loop { Timer::after_secs(1).await; } }
                }
                Some(n) => after = Some(n - 1),
                None => {}
            }
        }
    }
    if RX_CONFIG == "diag" {
        // Where does the 4-GFSK packet chain stop?  Dump the packet-handler / modem properties the
        // table + phy left, then poll the interrupt flags (preamble, sync, packet, CRC) instead of
        // waiting on nIRQ, and re-arm after every packet-level event.
        use osrf_radio_si446x::{chip, modem, ph};
        let radio = phy.radio();
        let mut p = [0u8; 16];
        for (name, prop, n) in [
            ("INT_CTL 0x0100", 0x0100u16, 4usize),
            ("PREAMBLE 0x1000", 0x1000, 9),
            ("SYNC 0x1100", 0x1100, 6),
            ("PKT 0x1200", 0x1200, 16),
            ("PKT 0x1210", 0x1210, 16),
            ("PKT_RX 0x1221", 0x1221, 4),
            ("MODEM 0x2000", 0x2000, 12),
            ("FSK4 0x2035", 0x2035, 4),
            ("RSSI_THRESH 0x204A", 0x204A, 1), ("RSSI_JUMP_THRESH 0x204B", 0x204B, 1), ("RSSI_CONTROL 0x204C", 0x204C, 1), ("RSSI_CONTROL2 0x204D", 0x204D, 1), ("RSSI_COMP 0x204E", 0x204E, 1),
        ] {
            match radio.get_property(prop, &mut p[..n]).await {
                Ok(()) => defmt::info!("{}: {=[u8]:#04x}", name, p[..n]),
                Err(e) => defmt::error!("get_property {}: {}", name, defmt::Debug2Format(&e)),
            }
        }
        // the first diag run read the sync group back as all zeros: write it and read it again
        radio.set_property(0x1100, &[0x01, 0xB4, 0x2B, 0x00, 0x00]).await.unwrap();
        radio.get_property(0x1100, &mut p[..6]).await.unwrap();
        defmt::info!("SYNC after explicit write: {=[u8]:#04x}", p[..6]);
        // OSRF_DIAG_THRESH = preamble RX_THRESH in bits (table: 20)
        const THRESH: &str = match option_env!("OSRF_DIAG_THRESH") { Some(t) => t, None => "20" };
        let thresh: u8 = THRESH.bytes().fold(0u8, |a, c| a * 10 + (c - b'0'));
        radio.set_property(0x1001, &[thresh]).await.unwrap();
        radio.get_property(0x1000, &mut p[..9]).await.unwrap();
        defmt::info!("PREAMBLE after RX_THRESH {}: {=[u8]:#04x}", thresh, p[..9]);
        // OSRF_DIAG_KNOB: one receiver-side property to change before arming
        const KNOB: &str = match option_env!("OSRF_DIAG_KNOB") { Some(k) => k, None => "none" };
        let knob: Option<(u16, u8)> = match KNOB {
            "rssijmp0" => Some((0x204D, 0x00)),  // MODEM_RSSI_CONTROL2: no RSSI-jump detection / restart
            "dsa0" => Some((0x205B, 0x00)),      // MODEM_DSA_CTRL1: signal-arrival detector off
            "pkt4fsk0" => Some((0x1206, 0x02)),  // PKT_CONFIG1 without the 4FSK bit
            "map1" => Some((0x2039, 0x01)),      // MODEM_FSK4_MAP alternative
            _ => None,
        };
        if let Some((prop, v)) = knob {
            radio.get_property(prop, &mut p[..1]).await.unwrap();
            radio.set_property(prop, &[v]).await.unwrap();
            defmt::info!("KNOB {}: property {=u16:#06x} {=u8:#04x} -> {=u8:#04x}", KNOB, prop, p[0], v);
        }
        radio
            .set_interrupts(
                ph::PACKET_RX | ph::CRC_ERROR | ph::RX_FIFO_ALMOST_FULL,
                modem::PREAMBLE_DETECT | modem::SYNC_DETECT | modem::INVALID_SYNC | modem::INVALID_PREAMBLE,
                chip::CMD_ERROR,
            )
            .await
            .unwrap();
        radio.rx_start(255).await.unwrap();
        let (mut pre, mut sync, mut isync, mut ipre, mut pkt, mut crc, mut fifo, mut cmderr) = (0u32, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32);
        let mut ticks = 0u32;
        let (mut samples, mut hits, mut peak) = (0u32, 0u32, -130i16);
        loop {
            // 100 ms of back-to-back RSSI reads: is RF arriving at all, how strong, what airtime
            // fraction (a 60-byte 4-GFSK frame is ~0.6 ms, ~1.1 ms if Manchester coded)
            let t0 = embassy_time::Instant::now();
            let mut burst_start: Option<embassy_time::Instant> = None;
            let mut last_hit = t0;
            let mut burst_peak = -130i16;
            while t0.elapsed() < embassy_time::Duration::from_millis(100) {
                if let Ok(r) = radio.rssi_inst().await {
                    samples += 1;
                    let now = embassy_time::Instant::now();
                    if r > -80 {
                        hits += 1;
                        if burst_start.is_none() { burst_start = Some(now); burst_peak = r; }
                        if r > burst_peak { burst_peak = r; }
                        last_hit = now;
                    } else if let Some(b) = burst_start {
                        if (now - last_hit) > embassy_time::Duration::from_micros(300) {
                            // burst over: length from first to last hit (+ one sample period)
                            defmt::info!("BURST at {} ms: {} us long, peak {} dBm", b.as_millis(), (last_hit - b).as_micros(), burst_peak);
                            burst_start = None;
                        }
                    }
                    if r > peak { peak = r; }
                }
            }
            ticks += 1;
            let s = match radio.get_int_status(true).await {
                Ok(s) => s,
                Err(e) => {
                    defmt::error!("get_int_status: {}", defmt::Debug2Format(&e));
                    continue;
                }
            };
            if s.modem_pend & modem::PREAMBLE_DETECT != 0 { pre += 1; }
            if s.modem_pend & modem::SYNC_DETECT != 0 { sync += 1; }
            if s.modem_pend & modem::INVALID_SYNC != 0 { isync += 1; }
            if s.modem_pend & modem::INVALID_PREAMBLE != 0 { ipre += 1; }
            if s.chip_pend & chip::CMD_ERROR != 0 { cmderr += 1; }
            let mut rearm = false;
            if s.ph_pend & ph::RX_FIFO_ALMOST_FULL != 0 { fifo += 1; rearm = true; }
            if s.ph_pend & ph::CRC_ERROR != 0 { crc += 1; rearm = true; }
            if s.ph_pend & ph::PACKET_RX != 0 {
                pkt += 1;
                rearm = true;
                let (count, _) = radio.fifo_info(false, false).await.unwrap_or((0, 0));
                let mut buf = [0u8; 64];
                let n = (count as usize).min(buf.len());
                if n > 0 {
                    let _ = radio.read_rx_fifo(&mut buf[..n]).await;
                }
                defmt::info!("PACKET_RX: {} bytes in FIFO, head {=[u8]:#04x}", count, buf[..n.min(12)]);
            }
            if rearm {
                let _ = radio.rx_start(255).await;
            }
            if ticks % 20 == 0 {
                let (state, _) = radio.device_state().await.unwrap_or((osrf_radio_si446x::State::NoChange, 0));
                let rssi = radio.rssi_inst().await.unwrap_or(0);
                defmt::info!("RSSI poll: {} samples, {} above -80 dBm ({} per mille), peak {} dBm", samples, hits, hits * 1000 / samples.max(1), peak);
                samples = 0; hits = 0; peak = -130;
                defmt::info!(
                    "DIAG t={}s: preamble {} sync {} inv_sync {} inv_pre {} | pkt {} crc_err {} fifo_full {} cmd_err {} | ph_status {=u8:#04x} modem_status {=u8:#04x} state {} rssi {} dBm",
                    ticks / 10, pre, sync, isync, ipre, pkt, crc, fifo, cmderr, s.ph_status, s.modem_status, state as u8, rssi
                );
                if state != osrf_radio_si446x::State::Rx {
                    let _ = radio.rx_start(255).await;
                }
            }
        }
    }
    if RX_CONFIG == "dual" {
        // packet error rate against si4463_tx's dual_packets (sequence numbers in bytes 4..8); the
        // counters are logged by a task of their own -- a timer racing phy.rx() dropped the receive
        // future mid-packet and the phy never re-armed (first run: one frame, then silence)
        spawner.spawn(per_report().unwrap());
        let mut buf = [0u8; 255];
        let mut last_seq: Option<u32> = None;
        loop {
            match phy.rx(&mut buf).await {
                Ok(m) if m.crc_ok && m.len == 60 && buf[..4] == [0xDE, 0xAD, 0xBE, 0xEF] => {
                    GOOD.fetch_add(1, Ordering::Relaxed);
                    RSSI_SUM.fetch_add((m.rssi_dbm.unwrap_or(0) as i32).wrapping_neg() as u32, Ordering::Relaxed);
                    let seq = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
                    if let Some(p) = last_seq {
                        if seq > p + 1 {
                            LOST.fetch_add(seq - p - 1, Ordering::Relaxed);
                        }
                    }
                    last_seq = Some(seq);
                    LAST_SEQ.store(seq, Ordering::Relaxed);
                    // si4463_tx dual_sweep puts (modulation, preamble bytes) in bytes 8, 9
                    defmt::info!("GOOD seq {} mod {} pre {} rssi {}", seq, buf[8], buf[9], m.rssi_dbm.unwrap_or(0));
                    let _ = r.status_led.toggle();
                }
                Ok(_) => {
                    CRC_BAD.fetch_add(1, Ordering::Relaxed);
                }
                Err(_) => {
                    ERRS.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    osrf_app_radio_bench::run_rx_phy(&mut phy, &mut r.status_led).await
}
