// SPDX-License-Identifier: AGPL-3.0-or-later
//! The `pcm` link mode through the runtime on the host (`docs/link/pcm_mode.md`): a rack's
//! [`TxPump`] with the in-band beacon on the simulator's PROVISIONAL ~2 Mb/s stream PHY
//! (79-byte blocks, the control bit the last of them), a pack's [`RxRadio`] and [`RxAudio`]
//! (the plain `step` path), keyed by the beacon, decoding [`osrf_codec::pcm::PcmLink`].  Both
//! ends start on PCM: no radio-profile switch (the runtime's frame layout does not follow a
//! retune yet, `docs/link/mode_profile_id.md` §4).  Nothing here has run on a radio.

extern crate std;
use super::*;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use osrf_audio::{GROUPS_PER_BLOCK, SAMPLES_PER_BLOCK, SINGLE_STEREO};
use osrf_codec::pcm::PcmLink;
use osrf_codec::GROUP;
use osrf_link_mode::PCM;
use osrf_phy_api::block_on;
use osrf_phy_api::sim::{shapes, Air, Impairments, SimPhy};
use std::boxed::Box;
use std::vec::Vec;

const PAYLOAD: usize = 79;
const KEY: [u8; KEY_LEN] = [0x5Au8; KEY_LEN];
const SALT: u32 = 0x0123_4567;

/// 16-bit-exact audio, a different block every call (the block's index in its first sample's
/// low bits, so the pack's output can be lined up with what was sent).
struct Feed(u32);
impl Feed {
    fn block(k: u32) -> MixBlock {
        let mut b = MixBlock::SILENCE;
        for s in 0..SAMPLES_PER_BLOCK {
            let n = (k as usize * SAMPLES_PER_BLOCK + s) as f32;
            let l = ((n * 0.031).sin() * 25_000.0) as i32;
            let r = ((n * 0.0071).cos() * 30_000.0) as i32;
            b.left[s / GROUP][s % GROUP] = if s == 0 { (k & 0x3FFF) as i32 } else { l } << 8;
            b.right[s / GROUP][s % GROUP] = r << 8;
        }
        b
    }
}
impl osrf_audio::io::MixFeed for Feed {
    type Error = ();
    async fn read_mixes(&mut self, out: &mut [MixBlock]) -> Result<(), ()> {
        out[0] = Feed::block(self.0);
        self.0 += 1;
        Ok(())
    }
}

struct Out(Vec<MixBlock>);
impl osrf_audio::io::AudioSink for Out {
    type Error = ();
    async fn write_block(&mut self, b: &MixBlock) -> Result<(), ()> {
        self.0.push(*b);
        Ok(())
    }
}

struct Run {
    out: Vec<MixBlock>,
    stats: osrf_audio::RxStats,
    keyed: bool,
}

fn run(ticks: u32, ber: f64) -> Run {
    let air = Air::new(shapes::STREAM_2M);
    let mut rack_phy: SimPhy = air.transmitter();
    let plan = BlockPlan::new(&PCM, &SINGLE_STEREO).expect("the pcm plan (feature `pcm`)");
    assert_eq!(plan.bytes(), PAYLOAD);
    let mut pump = TxPump::new(
        plan,
        &KEY,
        SALT,
        FrameLayout::bare(PAYLOAD),
        &["PCM"],
        StreamKind::ChaCha20Poly1305,
    );
    assert!(
        pump.set_in_band_control(PAYLOAD),
        "631 plan bits and the control bit fill the 79 bytes"
    );
    let chan: &'static BlockChannel<NoopRawMutex> = Box::leak(Box::new(Channel::new()));
    let mut pack_phy = air.receiver(
        Impairments {
            ber,
            ..Impairments::CLEAN
        },
        7,
    );
    let mut radio = RxRadio::new(FrameLayout::bare(PAYLOAD), 0, chan.sender());
    let mut audio = RxAudio::new(plan, 0, Listen::Stereo, 2, chan.receiver());
    audio.set_in_band_control(PAYLOAD);
    audio.hold_until_keyed();
    let mut enc = PcmLink::new(osrf_codec::pcm::presets::PCM16);
    let mut dec = PcmLink::new(osrf_codec::pcm::presets::PCM16);
    let (mut feed, mut out) = (Feed(0), Out(Vec::new()));
    let keys = OneKey(KEY);
    let mut keyed = false;
    for _ in 0..ticks {
        block_on(pump.step(
            &mut rack_phy,
            &mut feed,
            &mut [&mut enc as &mut dyn Encoder],
        ))
        .unwrap();
        loop {
            match block_on(radio.step(&mut pack_phy)) {
                Ok(()) => {}
                Err(PhyError::Timeout) => break,
                Err(e) => panic!("{e:?}"),
            }
        }
        pack_phy.tick();
        if let Some(ControlEvent::Keyed { .. }) =
            block_on(audio.step(&mut out, &mut dec as &mut dyn Decoder, &keys)).unwrap()
        {
            keyed = true;
        }
    }
    Run {
        out: out.0,
        stats: audio.receiver().stats,
        keyed,
    }
}

/// The block the rack sent that `b` is (its first left sample carries the index), if `b` is
/// exactly it.
fn sent_as(b: &MixBlock) -> Option<u32> {
    let k = (b.left[0][0] >> 8) as u32;
    (*b == Feed::block(k) && k > 0).then_some(k)
}

#[test]
fn pcm_plays_bit_exact_through_the_runtime() {
    let r = run(3000, 0.0);
    assert!(r.keyed, "keyed by the in-band beacon");
    // after keying every block plays, exactly as sent, in order
    let first = r
        .out
        .iter()
        .position(|b| sent_as(b).is_some())
        .expect("something played");
    let played = &r.out[first..];
    let k0 = sent_as(&played[0]).unwrap();
    for (i, b) in played.iter().enumerate() {
        assert_eq!(
            sent_as(b),
            Some(k0 + i as u32),
            "output block {}",
            first + i
        );
    }
    std::println!(
        "pcm runtime: keyed, {} blocks bit-exact from output block {first} (sent block {k0})",
        played.len()
    );
}

#[test]
fn pcm_at_a_bit_error_rate_corrects_or_fills_samples() {
    // the same run clean and at 3e-3: the pack's playout lines blocks up the same way once it
    // plays (output block i is sent block i + `shift` in both), but keys later at 3e-3 (the
    // beacon's bits take errors too), so the comparison starts at its first sound
    let clean = run(9000, 0.0);
    let first = clean.out.iter().position(|b| sent_as(b).is_some()).unwrap();
    let shift = sent_as(&clean.out[first]).unwrap() as i64 - first as i64;
    let r = run(9000, 3e-3);
    assert!(r.keyed);
    let start = r
        .out
        .iter()
        .position(|b| *b != MixBlock::SILENCE)
        .expect("played");
    let s = r.stats;
    let (mut sig, mut err, mut exact) = (0f64, 0f64, 0usize);
    // skip the playout's fade-in after keying (the output concealment's ramp)
    for (i, b) in r.out.iter().enumerate().skip(start + 30) {
        let want = Feed::block((i as i64 + shift) as u32);
        exact += (*b == want) as usize;
        for g in 0..GROUPS_PER_BLOCK {
            for j in 0..GROUP {
                for (x, y) in [
                    (want.left[g][j], b.left[g][j]),
                    (want.right[g][j], b.right[g][j]),
                ] {
                    let (x, y) = (x as f64 / 8_388_608.0, y as f64 / 8_388_608.0);
                    sig += x * x;
                    err += (x - y) * (x - y);
                }
            }
        }
    }
    let n = r.out.len() - start - 30;
    let snr = 10.0 * (sig / err.max(1e-30)).log10();
    std::println!(
        "pcm runtime at 3e-3: keyed {:.0} ms after the clean run, {n} blocks compared, {exact} exact; SNR {snr:.1} dB; corrected bits {}, erased samples {}, uncorrectable {}, bad tags {}, rearmed {}",
        (start as f64 - first as f64) / 3.0,
        s.corrected_bits,
        s.erased_samples,
        s.uncorrectable,
        s.bad_tag,
        s.rearmed
    );
    // ~1.9 bit errors a block: those on protected bits corrected (a codeword fails about once
    // in 5 000 at 3e-3, calc), those on the 6 low bits passed (~0.6 a block)
    assert!(s.corrected_bits > 5_000, "{s:?}");
    assert!(s.uncorrectable + s.bad_tag < 10, "{s:?}");
    assert!(exact * 3 > n, "{exact} of {n} blocks exact");
    assert!(snr > 60.0, "SNR {snr:.1} dB");
}
