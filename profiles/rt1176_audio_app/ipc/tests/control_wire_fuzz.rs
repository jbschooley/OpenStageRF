// SPDX-License-Identifier: AGPL-3.0-or-later
//! The M7<->M4 wire's decoders on random and mutated packets (a deterministic fuzzer): no input
//! panics either core.  `decode_state` runs on the M4 for every state packet from the M7;
//! `decode_sequenced` / `decode_command` / `decode_tune` / `decode_layout` on the M7 for what
//! the M4 sends.
#[path = "../../../common/rack_control_wire.rs"]
mod wire;

use osrf_app_audio_link::RackCommand;
use osrf_mix_layout::{Layout, Mix, Width as MixWidth};
use osrf_panel::rack::{View, Width};

/// xorshift64*: the same sequence every run.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() % n as u64) as usize }
    }
}

fn state() -> wire::State {
    let mut view = View::empty();
    view.mixes.push(Width::Stereo).unwrap();
    view.mix_ids[0] = 1;
    let mut entries = osrf_mix_layout::Entries::new();
    entries.push(Mix { id: 0, width: MixWidth::Stereo, active: true }).unwrap();
    let mut replies = heapless::Vec::new();
    replies.push(wire::Reply { seq: 3, code: wire::refusal::ACCEPTED }).unwrap();
    wire::State {
        view,
        khz: 471_552,
        layout: osrf_app_audio_link::layout::Snapshot { revision: 9, layout: Layout { mode: 0, entries } },
        definitions: [None; 16],
        result: None,
        meters: [7; 32],
        replies,
        pick: Some([0x1234_5678, 471_750]),
        mix_peaks: Some(core::array::from_fn(|k| (k as u32, 0xFF_FFFF))),
        rf: wire::RfState { system: false, radios: [true, false], transmitting: [false, false] },
    }
}

/// Flip, overwrite with an extreme byte, truncate or extend.
fn mutate(r: &mut Rng, b: &mut Vec<u8>, keep_len: bool) {
    let n = b.len();
    match r.below(if keep_len { 3 } else { 5 }) {
        0 if n > 0 => {
            let k = r.below(n);
            b[k] ^= 1 << r.below(8);
        }
        1 if n > 0 => {
            let k = r.below(n);
            b[k] = [0x00, 0x01, 0x02, 0x10, 0x7F, 0x80, 0xFE, 0xFF][r.below(8)];
        }
        2 if n > 0 => {
            let k = r.below(n);
            b[k] = r.next() as u8;
        }
        3 => b.truncate(r.below(n + 1)),
        _ => b.push(r.next() as u8),
    }
}

#[test]
fn state_packets_from_the_m7_never_panic_the_m4() {
    let good = wire::encode_state(&state()).unwrap()[..wire::STATE_BYTES].to_vec();
    assert!(wire::decode_state(&good).is_some());
    let mut r = Rng(0x5EED_0001);
    let mut decoded = 0;
    for _ in 0..50_000 {
        let mut b = good.clone();
        for _ in 0..1 + r.below(8) {
            // mostly the right length, so the decoder gets past its length check
            let keep = r.below(8) != 0;
            mutate(&mut r, &mut b, keep);
        }
        decoded += wire::decode_state(&b).is_some() as usize;
    }
    for len in [0, 1, 4, wire::STATE_BYTES - 1, wire::STATE_BYTES, wire::STATE_BYTES + 1] {
        let mut b = vec![0xFF; len];
        let _ = wire::decode_state(&b);
        if len >= 4 {
            b[..4].copy_from_slice(b"RCS4");
        }
        let _ = wire::decode_state(&b);
    }
    assert!(decoded > 100, "{decoded}");
}

#[test]
fn requests_from_the_m4_never_panic_the_m7() {
    let mut seeds: Vec<Vec<u8>> = Vec::new();
    for c in [
        RackCommand::Route { mix: 0, left: 1, right: 2 },
        RackCommand::MixSettings { mix: 0, left: 1, right: 2, gain: -60, mute: true },
        RackCommand::Retune { khz: u32::MAX },
        RackCommand::LinkMode(0xFF),
    ] {
        let (b, n) = wire::encode_command(&c);
        seeds.push(b[..n].to_vec());
        let (b, n) = wire::encode_sequenced(0xFFFF, &wire::Sequenced::Command(c));
        seeds.push(b[..n].to_vec());
    }
    let (b, n) = wire::encode_sequenced(1, &wire::Sequenced::Net(wire::NetSetting::DHCP));
    seeds.push(b[..n].to_vec());
    let (b, n) = wire::encode_sequenced(2, &wire::Sequenced::System([0x11; wire::SYSTEM_BYTES]));
    seeds.push(b[..n].to_vec());
    let (b, n) = wire::encode_tune(&wire::Tune { khz: 471_552, pick: Some([u32::MAX, 0]) });
    seeds.push(b[..n].to_vec());
    // a preset op whose length field claims more than the packet holds, and u16::MAX
    for len in [u16::MAX, wire::PRESET_BYTES as u16, wire::PRESET_BYTES as u16 + 1] {
        let mut p = vec![3, 0, 0, 6, 1];
        p.extend_from_slice(&len.to_le_bytes());
        p.extend_from_slice(&[0xAA; 16]);
        seeds.push(p);
    }
    let mut r = Rng(0x5EED_0002);
    for _ in 0..100_000 {
        let mut b = seeds[r.below(seeds.len())].clone();
        for _ in 0..1 + r.below(6) {
            mutate(&mut r, &mut b, false);
        }
        let _ = wire::decode_sequenced(&b);
        let _ = wire::decode_command(&b);
        let _ = wire::decode_tune(&b);
        let _ = wire::decode_layout(&b);
        let _ = wire::NetSetting::decode(&b);
    }
    for len in 0..=wire::BYTES {
        let b = vec![0xFF; len];
        let _ = wire::decode_sequenced(&b);
        let mut z = vec![0u8; len];
        if let Some(x) = z.first_mut() {
            *x = 3;
        }
        let _ = wire::decode_sequenced(&z);
    }
}
