// SPDX-License-Identifier: AGPL-3.0-or-later
//! Antenna-sweep receiver: the Teensy's `si4463_tx` steps through FREQS_KHZ sending 8 frames at
//! +10 dBm then 8 at -20 dBm per carrier; this end sits on one carrier until it has the low-power
//! block (or 30 s pass), prints n / mean / min / max RSSI per power, and hops.  Every full pass it
//! switches its own `rf_switch` setting (none, GPIO2 rx / GPIO3 tx, the reverse) so the log shows
//! whether the AS10-M4463D has a switch on those pins and which way round.

#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_futures::select::{select, Either};
use embassy_time::{Duration, Instant, Timer};
use osrf_board_pico2 as board;
use osrf_phy_api::Phy;
use osrf_phy_si446x_packet::{Si446xConfig, Si446xPhy};
use osrf_radio_si446x::{RfSwitch, Setup};

use defmt_rtt as _;
use panic_probe as _;

const FREQS_KHZ: [u32; 5] = [430_000, 450_000, 470_000, 490_000, 510_000];
const POWERS_DBM: [i8; 2] = [0, -12];
const FRAMES: u32 = 8;
const DWELL_TIMEOUT: Duration = Duration::from_secs(30);
const RF_MODES: [Option<RfSwitch>; 3] = [None, Some(RfSwitch { tx: 3, rx: 2 }), Some(RfSwitch { tx: 2, rx: 3 })];

#[derive(Clone, Copy, Default)]
struct Bin {
    n: u32,
    sum: i32,
    min: i16,
    max: i16,
}
impl Bin {
    fn add(&mut self, r: i16) {
        if self.n == 0 {
            self.min = r;
            self.max = r;
        }
        self.n += 1;
        self.sum += r as i32;
        self.min = self.min.min(r);
        self.max = self.max.max(r);
    }
    fn mean_x10(&self) -> i32 {
        if self.n == 0 { 0 } else { self.sum * 10 / self.n as i32 }
    }
}

fn rf_name(m: Option<RfSwitch>) -> &'static str {
    match m {
        None => "none",
        Some(RfSwitch { tx: 3, rx: 2 }) => "rx=GPIO2 tx=GPIO3",
        Some(RfSwitch { tx: 2, rx: 3 }) => "rx=GPIO3 tx=GPIO2",
        Some(_) => "other",
    }
}

#[embassy_executor::main]
async fn main(_spawner: Spawner) {
    let mut r = board::resources();
    defmt::info!("OpenStageRF si4463_sweep_rx -- Pico 2, follows si4463_tx over {} carriers", FREQS_KHZ.len());
    let mut phy = Si446xPhy::new(&mut r.si4463);
    let mut mode = 0usize;
    let mut fi = 0usize;
    let mut buf = [0u8; 255];
    loop {
        // (re)configure for this pass's RF-switch setting, on the current carrier
        let cfg = Si446xConfig {
            setup: Setup { frequency_hz: FREQS_KHZ[fi] * 1000, rf_switch: RF_MODES[mode], ..Setup::BENCH_470 },
            ..Si446xConfig::BENCH_470
        };
        if let Err(e) = phy.configure(&cfg).await {
            defmt::error!("configure: {}", defmt::Debug2Format(&e));
            Timer::after_secs(1).await;
            continue;
        }
        defmt::info!("pass: rf_switch {}", rf_name(RF_MODES[mode]));
        loop {
            if let Err(e) = phy.set_frequency_khz(FREQS_KHZ[fi]).await {
                defmt::error!("set_frequency: {}", defmt::Debug2Format(&e));
            }
            let mut bins = [Bin::default(); 2];
            let mut jump: Option<usize> = None;
            // The transmitter sends BLOCK frames per carrier at 1/s with a global sequence number, so
            // seq % BLOCK is the position inside the carrier's block: one received frame fixes the
            // moment the transmitter leaves this carrier, and this end hops then, whatever it heard.
            let mut deadline: Option<Instant> = None;
            let block = FRAMES * POWERS_DBM.len() as u32;
            loop {
                let until = deadline.unwrap_or(Instant::now() + DWELL_TIMEOUT);
                match select(phy.rx(&mut buf), Timer::at(until)).await {
                    Either::First(Ok(m)) if m.crc_ok && m.len == 8 && buf[..4] == [0xDE, 0xAD, 0xBE, 0xEF] => {
                        let (pfi, dbm) = (buf[4] as usize, buf[5] as i8);
                        let seq = u16::from_be_bytes([buf[6], buf[7]]) as u32;
                        let rssi = m.rssi_dbm.unwrap_or(0);
                        if pfi != fi {
                            jump = Some(pfi);          // the transmitter is elsewhere: report and follow it
                            break;
                        }
                        if deadline.is_none() {
                            let left = block - seq % block;   // frames still to come on this carrier
                            deadline = Some(Instant::now() + Duration::from_millis(left as u64 * 1000 + 400));
                        }
                        if let Some(p) = POWERS_DBM.iter().position(|&d| d == dbm) {
                            bins[p].add(rssi);
                            let _ = r.status_led.toggle();
                        } else {
                            defmt::warn!("frame seq {} carries power {} dBm, not in the list", seq, dbm);
                        }
                    }
                    Either::First(Ok(_)) => defmt::warn!("RX: CRC mismatch or foreign frame"),
                    Either::First(Err(e)) => defmt::warn!("RX: {}", defmt::Debug2Format(&e)),
                    Either::Second(()) => {
                        if deadline.is_none() {
                            defmt::warn!("{} kHz: nothing for 30 s", FREQS_KHZ[fi]);
                        }
                        break;
                    }
                }
            }
            defmt::info!(
                "SWEEP {} kHz rf={}: {} dBm n={} mean={}.{} min={} max={} | {} dBm n={} mean={}.{} min={} max={}",
                FREQS_KHZ[fi], rf_name(RF_MODES[mode]),
                POWERS_DBM[0], bins[0].n, bins[0].mean_x10() / 10, (bins[0].mean_x10() % 10).abs(), bins[0].min, bins[0].max,
                POWERS_DBM[1], bins[1].n, bins[1].mean_x10() / 10, (bins[1].mean_x10() % 10).abs(), bins[1].min, bins[1].max
            );
            let next = jump.unwrap_or((fi + 1) % FREQS_KHZ.len());
            let wrapped = next <= fi && jump.is_none() || (jump.is_some() && next < fi);
            fi = next;
            if wrapped {
                mode = (mode + 1) % RF_MODES.len();
                break;                                   // outer loop reconfigures with the next RF mode
            }
        }
    }
}
