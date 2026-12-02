// SPDX-License-Identifier: AGPL-3.0-or-later
//! The simulated rack: a starting state, moving input levels, mix levels
//! computed from the actual sends, and drifting pack telemetry.  None of it
//! is measured; it exists so the UI has something realistic to draw.

use osrf_control::*;

/// xorshift32: deterministic, no dependency.
pub struct Rng(u32);
impl Rng {
    pub fn new(seed: u32) -> Self {
        Rng(seed.max(1))
    }
    pub fn next(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }
    /// Uniform in 0..1.
    pub fn f(&mut self) -> f32 {
        (self.next() >> 8) as f32 / (1u32 << 24) as f32
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Preset {
    /// The launch unit: two analog modules, two radios.
    Launch,
    /// Analog in slot A, a 16-channel Ultranet module in slot B (clock-capable).
    Big,
}

pub fn ultranet_module(serial: &str) -> Module {
    Module {
        type_id: 2,
        kind: short("ultranet_16"),
        name: heapless::String::try_from("Ultranet In").unwrap(),
        vendor: short("OpenStageRF"),
        hw_rev: heapless::String::try_from("A").unwrap(),
        fw_version: None,
        contract: 1,
        min_contract: 1,
        serial: short(serial),
        channels_in: 16,
        channels_out: 0,
        lanes_in: 2,
        lanes_out: 0,
        clock_master: true,
        has_clk_rec: true,
        gain_range: None,
    }
}

fn set_name(st: &mut State, i: usize, n: &str) {
    st.inputs[i].name = name(n);
}

pub fn initial(preset: Preset) -> State {
    let mut st = State::new();
    // what the mock runs for the rack UI: everything of the model but the pairing exchange per
    // radio, the scan and the cue (not built here yet)
    st.features = Features { pairing: false, scan: false, cue: false, ..Features::ALL };
    st.system.name = name("IEM Rack (mock)");
    st.system.serial = short("MOCK0001");
    st.system.fw_version = short("0.1.0-mock");
    st.system.fw_build = heapless::String::try_from("web-ui mock").unwrap();
    st.system.ip_now = [127, 0, 0, 1];
    st.system.mac = [0x02, 0, 0, 0, 0, 0x01];
    st.system.link = LinkSpeed::Full100;
    st.slots[0] = Slot {
        state: SlotState::Ok,
        module: Some(analog_module("AN-0001")),
        lock: None,
    };
    set_name(&mut st, 0, "Vocal");
    set_name(&mut st, 1, "Guitar");
    match preset {
        Preset::Launch => {
            st.slots[1] = Slot {
                state: SlotState::Ok,
                module: Some(analog_module("AN-0002")),
                lock: None,
            };
            set_name(&mut st, 32, "Keys L");
            set_name(&mut st, 33, "Keys R");
            st.inputs[32].stereo = true;
        }
        Preset::Big => {
            st.slots[1] = Slot {
                state: SlotState::Ok,
                module: Some(ultranet_module("UN-0001")),
                lock: Some(true),
            };
            st.clock.slot_hz[1] = Some(12_288_000);
            let names = [
                "Kick", "Snare", "Hat", "Tom 1", "Tom 2", "Bass", "OH L", "OH R", "Gtr 2",
                "Talkback", "Keys L", "Keys R", "Tracks L", "Tracks R", "Click", "Ambient",
            ];
            for (k, n) in names.iter().enumerate() {
                set_name(&mut st, 32 + k, n);
            }
            for k in [38, 42, 44] {
                st.inputs[k].stereo = true; // OH, Keys and Tracks pairs
            }
        }
    }
    for c in 0..MAX_CARRIERS {
        st.carriers[c].radio = Some(si4463_radio());
    }
    // one key for the rack (both carriers)
    st.system.key_fp = short("7c41a9e2");
    for (m, n) in ["Vocals", "Guitar", "Keys", "Drums"].iter().enumerate() {
        st.mixes[m].name = name(n);
    }
    // Every mix hears everything a little, and its owner a lot.
    let present: Vec<usize> = st.present_inputs().collect();
    for m in 0..4 {
        for (k, &i) in present.iter().enumerate() {
            let s = &mut st.mixes[m].sends[i];
            s.gain = if k % 4 == m {
                0
            } else {
                -150 - 30 * ((k + m) % 4) as i16
            };
            s.pan = [0, -30, 30, 0][(k + m) % 4];
        }
    }
    let packs = [
        (0x3fa21c, "Jacob", 0),
        (0x51b0e4, "Sam", 1),
        (0x8c2d77, "Alex", 2),
        (0xa4419f, "Riley", 3),
    ];
    for (k, (id, n, mix)) in packs.iter().enumerate() {
        let _ = st.packs.push(Pack {
            id: *id,
            name: name(n),
            mix: Some(*mix),
            listen: Listen::Stereo,
            online: k != 3,
            rssi: [Some(-62), Some(-70)],
            quality: Some(100),
            battery: Some(90 - 15 * k as u8),
            fw_version: Some(short("0.1.0")),
        });
    }
    st
}

/// Per-channel envelope state for the meters.
pub struct Meters {
    rng: Rng,
    /// Smoothed level per input id, dBFS.
    level: [f32; MAX_INPUTS],
    /// Phrase gate: an input is "playing" or resting.
    playing: [bool; MAX_INPUTS],
    pub seq: u16,
}

fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}
fn lin_to_db(x: f32) -> f32 {
    if x <= 1e-7 {
        -140.0
    } else {
        20.0 * x.log10()
    }
}

impl Meters {
    pub fn new() -> Self {
        Meters {
            rng: Rng::new(0x5eed),
            level: [-60.0; MAX_INPUTS],
            playing: [true; MAX_INPUTS],
            seq: 0,
        }
    }

    /// One meter period: returns (peak, rms) codes for present inputs and on-air mix channels.
    pub fn step(&mut self, st: &State) -> (Vec<[u8; 2]>, Vec<[u8; 2]>) {
        self.seq = self.seq.wrapping_add(1);
        let mut ins = Vec::new();
        let mut rms_lin = [0f32; MAX_INPUTS];
        for i in st.present_inputs() {
            if self.rng.f() < 0.01 {
                self.playing[i] = !self.playing[i];
            }
            let base = -20.0 - (i % 7) as f32 * 2.5;
            let target = if !st.input_active(i) {
                -140.0
            } else if self.playing[i] {
                base + (self.rng.f() - 0.5) * 14.0
            } else {
                -70.0
            };
            // Fast attack, slower release, like a real meter's ballistics.
            let k = if target > self.level[i] { 0.6 } else { 0.15 };
            self.level[i] += (target - self.level[i]) * k;
            let trim = st.inputs[i].trim as f32 / 10.0;
            let rms = self.level[i] + trim;
            let peak = rms + 4.0 + self.rng.f() * 5.0;
            rms_lin[i] = db_to_lin(rms);
            ins.push([meters::code(peak), meters::code(rms)]);
        }
        let mut mixes = Vec::new();
        for (m, nch) in meters::mix_channels(st) {
            let mx = &st.mixes[m];
            let (mut l, mut r) = (0f32, 0f32);
            for i in st.present_inputs() {
                // A stereo-linked odd input follows its even partner's send.
                let partner = if i % 2 == 1 && st.inputs[i - 1].stereo {
                    i - 1
                } else {
                    i
                };
                let s = &mx.sends[partner];
                if s.mute || s.gain <= DB_OFF {
                    continue;
                }
                let g = db_to_lin(s.gain as f32 / 10.0);
                let mut pan = s.pan as f32 / 100.0;
                if st.inputs[partner].stereo {
                    pan = if i == partner { -1.0 } else { 1.0 }; // L/R of the pair; balance ignored here
                }
                let a = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
                let p = (rms_lin[i] * g).powi(2);
                l += p * a.cos().powi(2);
                r += p * a.sin().powi(2);
            }
            let master = if mx.master_mute {
                0.0
            } else {
                db_to_lin(mx.master_gain as f32 / 10.0)
            };
            let chans: Vec<f32> = if nch == 2 { vec![l, r] } else { vec![l + r] };
            for p in chans {
                let rms = lin_to_db(p.sqrt() * master);
                let peak = rms + 6.0 + self.rng.f() * 4.0;
                mixes.push([meters::code(peak.min(0.0)), meters::code(rms)]);
            }
        }
        (ins, mixes)
    }
}

/// Slow status drift: uptime, CPU, temperature, pack RSSI and battery.
pub fn drift(st: &mut State, rng: &mut Rng, uptime_s: u32) {
    st.system.uptime_s = uptime_s;
    st.system.cpu_pct = 41 + (rng.next() % 8) as u8;
    st.system.temp_c = 51.0 + (rng.next() % 20) as f32 / 10.0;
    // With a console as the clock source the radio's symbol rate follows it (D61): wander a few ppm.
    st.clock.trim_ppm = match st.clock.source {
        ClockSource::Internal => 0.0,
        ClockSource::Slot(_) => {
            (st.clock.trim_ppm + (rng.f() - 0.5) * 0.2).clamp(-20.0, 20.0) + 0.01
        }
    };
    for p in st.packs.iter_mut() {
        if !p.online {
            p.rssi = [None, None];
            p.quality = None;
            continue;
        }
        for b in p.rssi.iter_mut() {
            let v = b.unwrap_or(-65) + (rng.next() % 5) as i16 - 2;
            *b = Some(v.clamp(-92, -45));
        }
        p.quality = Some(
            if p.rssi[0].unwrap_or(-90).max(p.rssi[1].unwrap_or(-90)) < -85 {
                92
            } else {
                100
            },
        );
        if uptime_s % 60 == 0 {
            p.battery = p.battery.map(|b| b.saturating_sub(1).max(5));
        }
    }
}
