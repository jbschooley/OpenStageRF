// SPDX-License-Identifier: AGPL-3.0-or-later
//! The transport over the simulator PHY: one rack transmitter, a pack
//! with two diversity branches, fades on each branch.

use osrf_audio::{
    open_key, BlockPlan, MixBlock, Outcome, Receiver, Transmitter, DUAL_STEREO, GROUPS_PER_BLOCK,
    MAX_BLOCK_BYTES,
};
use osrf_codec::sbadpcm::SubbandAdpcm;
use osrf_codec::{Decoder, Encoder, GROUP};
use osrf_link_mode::{Codec, Listen, Width, STANDARD};
use osrf_phy_api::sim::{shapes, Air, Impairments};
use osrf_phy_api::{block_on, Phy, PhyError};

fn subband(c: Codec) -> SubbandAdpcm {
    match c {
        Codec::Subband(cfg) => SubbandAdpcm::new(*cfg),
        _ => unreachable!(),
    }
}

fn tone(k: usize) -> MixBlock {
    let mut b = MixBlock::SILENCE;
    for g in 0..GROUPS_PER_BLOCK {
        for i in 0..GROUP {
            let n = (k * GROUPS_PER_BLOCK * GROUP + g * GROUP + i) as f32;
            let t = (n * 0.0577).sin() * 0.6 + (n * 0.211).sin() * 0.3;
            b.left[g][i] = (t * 4_000_000.0) as i32;
            b.right[g][i] = ((n * 0.0577 + 1.0).sin() * 2_000_000.0) as i32;
        }
    }
    b
}

/// Run `blocks` blocks with the given branch impairments; returns (SNR of
/// the pack's left output, blocks lost at the pack, blocks dropped per branch).
fn run(blocks: usize, imps: &[Impairments]) -> (f64, u32, Vec<u64>) {
    let air = Air::new(shapes::STREAM_1);
    let plan = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
    assert!(plan.bytes() <= air.caps().tx_slots[0].bytes as usize);
    let mut phy_tx = air.transmitter();
    let mut branches: Vec<_> = imps
        .iter()
        .enumerate()
        .map(|(i, imp)| air.receiver(*imp, 10 + i as u64))
        .collect();
    let mut encs: Vec<SubbandAdpcm> = DUAL_STEREO
        .iter()
        .map(|&w| subband(STANDARD.codec(w)))
        .collect();
    let mut dec = subband(STANDARD.codec(Width::Stereo));
    let delay = encs[0].algorithmic_delay() as usize;
    let mut tx = Transmitter::new(plan, open_key());
    let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
    let (mut refs, mut outs) = (Vec::new(), Vec::new());
    let mut buf = [0u8; MAX_BLOCK_BYTES];
    let mut rbuf = [0u8; 64];
    for k in 0..blocks {
        let audio = [tone(k), tone(k + 7)];
        let mut er: Vec<&mut dyn Encoder> =
            encs.iter_mut().map(|e| e as &mut dyn Encoder).collect();
        // Rack: one slot per period.
        let slot = block_on(phy_tx.next_tx_slot());
        assert_eq!(slot.period, k as u32);
        let n = tx.encode_block(slot.period, &mut er, &audio, &mut buf);
        block_on(phy_tx.tx(slot.slot, &buf[..n])).unwrap();
        // Pack: drain every branch for this period, then produce audio.
        for br in branches.iter_mut() {
            loop {
                match block_on(br.rx(&mut rbuf)) {
                    Ok(m) => {
                        rx.offer(m.period, &rbuf[..m.len]);
                    }
                    Err(PhyError::Timeout) => break,
                    Err(e) => panic!("{e:?}"),
                }
            }
            br.tick();
        }
        let mut out = MixBlock::SILENCE;
        let _ = rx.take(k as u32, &mut dec as &mut dyn Decoder, &mut out);
        for g in 0..GROUPS_PER_BLOCK {
            refs.extend_from_slice(&audio[0].left[g]);
            outs.extend_from_slice(&out.left[g]);
        }
    }
    let (mut s, mut e) = (0f64, 0f64);
    for i in 0..refs.len() - delay {
        let (x, y) = (refs[i] as f64, outs[i + delay] as f64);
        s += x * x;
        e += (x - y) * (x - y);
    }
    (
        10.0 * (s / e.max(1e-9)).log10(),
        rx.stats.lost,
        branches.iter().map(|b| b.dropped).collect(),
    )
}

#[test]
fn clean_link_over_the_simulator() {
    let (snr, lost, dropped) = run(3000, &[Impairments::CLEAN]);
    assert_eq!((lost, dropped[0]), (0, 0));
    assert!(snr > 25.0, "{snr:.1}");
}

#[test]
fn single_branch_fades_are_concealed() {
    // 5 ms fades (15 blocks) starting at 0.3 % of periods ≈ 4.5 % loss.
    let imp = Impairments {
        loss: 0.003,
        burst: 15,
        ..Impairments::CLEAN
    };
    let (snr, lost, dropped) = run(20_000, &[imp]);
    assert_eq!(lost as u64, dropped[0]);
    assert!(lost > 500 && lost < 1400, "lost {lost}");
    assert!(snr > 10.0, "{snr:.1}");
}

#[test]
fn diversity_fills_in_what_one_branch_lost() {
    let imp_a = Impairments {
        loss: 0.003,
        burst: 15,
        ..Impairments::CLEAN
    };
    let imp_b = Impairments {
        loss: 0.003,
        burst: 15,
        ..Impairments::CLEAN
    };
    let (snr2, lost2, dropped) = run(20_000, &[imp_a, imp_b]);
    let (snr1, lost1, _) = run(20_000, &[imp_a]);
    assert!(dropped[0] > 500 && dropped[1] > 500);
    // Independent fades overlap rarely: the pack loses far less than either branch.
    assert!(
        lost2 * 8 < lost1,
        "two branches lost {lost2}, one branch lost {lost1}"
    );
    assert!(snr2 > snr1 + 3.0, "{snr2:.1} vs {snr1:.1}");
}

#[test]
fn bit_errors_on_the_air_are_corrected_or_concealed() {
    // BER 3e-4 on a 37-byte block: ~9 % of blocks carry an error; of those
    // most have a single error, which the low-band code fixes when it lands
    // in a protected bit and which passes silently otherwise (unprotected
    // high-band bit).  The stream must stay listenable.
    let imp = Impairments {
        ber: 3e-4,
        ..Impairments::CLEAN
    };
    let air = Air::new(shapes::STREAM_1);
    let plan = BlockPlan::new(&STANDARD, &DUAL_STEREO).unwrap();
    let mut phy_tx = air.transmitter();
    let mut br = air.receiver(imp, 3);
    let mut encs: Vec<SubbandAdpcm> = DUAL_STEREO
        .iter()
        .map(|&w| subband(STANDARD.codec(w)))
        .collect();
    let mut dec = subband(STANDARD.codec(Width::Stereo));
    let mut tx = Transmitter::new(plan, open_key());
    let mut rx = Receiver::new(plan, open_key(), 0, Listen::Stereo);
    let mut buf = [0u8; MAX_BLOCK_BYTES];
    let mut rbuf = [0u8; 64];
    let mut corrected_blocks = 0;
    for k in 0..5000usize {
        let audio = [tone(k), tone(k + 7)];
        let mut er: Vec<&mut dyn Encoder> =
            encs.iter_mut().map(|e| e as &mut dyn Encoder).collect();
        let slot = block_on(phy_tx.next_tx_slot());
        let n = tx.encode_block(slot.period, &mut er, &audio, &mut buf);
        block_on(phy_tx.tx(slot.slot, &buf[..n])).unwrap();
        while let Ok(m) = block_on(br.rx(&mut rbuf)) {
            rx.offer(m.period, &rbuf[..m.len]);
        }
        br.tick();
        let mut out = MixBlock::SILENCE;
        if let Outcome::Decoded { corrected, .. } =
            rx.take(k as u32, &mut dec as &mut dyn Decoder, &mut out)
        {
            if corrected > 0 {
                corrected_blocks += 1;
            }
        }
    }
    assert!(corrected_blocks > 50, "corrected {corrected_blocks}");
    assert_eq!(rx.stats.lost, 0);
}
