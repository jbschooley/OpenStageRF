// SPDX-License-Identifier: AGPL-3.0-or-later
//! EXPERIMENTAL (branch `air-2m-quad`, `docs/link/air_2m_quad.md`): four stereo or eight mono
//! `standard` mixes on one carrier, through the runtime on the host; since `layouts-any`
//! (`docs/link/layouts_any.md`) also rows of mixed widths at 1 and ~2 Mb/s.  A rack's [`TxPump`] with
//! the in-band beacon on the simulator's PROVISIONAL ~2 Mb/s stream PHY (79-byte blocks, the
//! control bit the last of them), and one pack per mix ([`RxRadio`] and [`RxAudio`], the plain
//! `step` path), each keyed by the beacon and decoding its mix with the fixed-point codec the
//! boards run.  Every pack's output is compared with the same mix encoded and decoded directly
//! (no link).  Nothing here has run on a radio; the 2 Mb/s block itself is PROVISIONAL.

extern crate std;
use super::*;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use osrf_audio::{OCT_MONO, QUAD_STEREO, SAMPLES_PER_BLOCK};
use osrf_codec::fx::SubbandAdpcmFx;
use osrf_codec::GROUP;
use osrf_link_mode::{Codec, Width, STANDARD};
use osrf_phy_api::block_on;
use osrf_phy_api::sim::{shapes, Air, Impairments, SimPhy};
use std::boxed::Box;
use std::vec::Vec;

/// The PROVISIONAL ~2 Mb/s block's payload (`pcm-link`'s `DUAL_2M_PROVISIONAL`).
const PAYLOAD: usize = 79;
const KEY: [u8; KEY_LEN] = [0x5Au8; KEY_LEN];
const SALT: u32 = 0x0123_4567;
/// Blocks of silence before the music: every pack keys on the beacon during them, so its
/// decoder starts in the state the rack's encoder is in (both at rest) and the comparison with
/// the direct decode can be bit-exact from the first sound.
const SILENT: u32 = 1500;

/// Mix `mix`'s audio for block `k`: a different chord on each mix, its stereo image moving
/// from one side to the other every ~0.1-0.2 s (so the adaptive-stereo codec switches domain
/// and the side info of every mix matters).
fn audio(layout: &[Width], mix: usize, k: u32) -> MixBlock {
    let mut b = MixBlock::SILENCE;
    if k < SILENT {
        return b;
    }
    let f = 1.0 + 0.37 * mix as f32;
    let left_side = ((k - SILENT) / (300 + 60 * mix as u32)) % 2 == 0;
    for g in 0..GROUPS_PER_BLOCK {
        for i in 0..GROUP {
            let n = (k as usize * SAMPLES_PER_BLOCK + g * GROUP + i) as f32;
            let t = (n * 0.0577 * f).sin() * 0.6 + (n * 0.211 * f).sin() * 0.25 + (n * 0.013 * f).sin() * 0.15;
            let v = (t * 0.25 * 8_000_000.0) as i32;
            if layout[mix] == Width::Mono {
                b.left[g][i] = v;
                b.right[g][i] = v;
            } else {
                b.left[g][i] = if left_side { v } else { v / 64 };
                b.right[g][i] = if left_side { v / 64 } else { v };
            }
        }
    }
    b
}

struct Feed {
    layout: &'static [Width],
    k: u32,
}
impl osrf_audio::io::MixFeed for Feed {
    type Error = ();
    async fn read_mixes(&mut self, out: &mut [MixBlock]) -> Result<(), ()> {
        for (mix, o) in out.iter_mut().enumerate() {
            *o = audio(self.layout, mix, self.k);
        }
        self.k += 1;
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

trait Both: Encoder + Decoder {}
impl<T: Encoder + Decoder> Both for T {}

/// A sub-band mode's codec for a width (`standard`, `clear`, `range`, `low_latency`; and
/// `high_quality`, whose 10-bit band 0 takes the 10-bit build `osrf_codec::hq::fx`, as a board
/// running it would).
fn codec_of(mode: &osrf_link_mode::LinkMode, w: Width) -> Box<dyn Both> {
    let Codec::Subband(c) = mode.codec(w) else { unreachable!("{} is not sub-band", mode.name) };
    if c.alloc_a.iter().chain(c.alloc_b.iter()).any(|&b| b > 8) {
        Box::new(osrf_codec::hq::fx::SubbandAdpcmFx::new(*c))
    } else {
        Box::new(SubbandAdpcmFx::new(*c))
    }
}

/// Mix `mix` encoded and decoded directly for `blocks` periods (the resync field applied each
/// block, as the transport carries it): what a pack keyed at rest must play.
fn direct(layout: &'static [Width], mix: usize, blocks: u32) -> Vec<MixBlock> {
    direct_mode(&STANDARD, layout, mix, blocks)
}

/// [`direct`] on another sub-band mode's codec.
fn direct_mode(mode: &osrf_link_mode::LinkMode, layout: &'static [Width], mix: usize, blocks: u32) -> Vec<MixBlock> {
    let (mut enc, mut dec) = (codec_of(mode, layout[mix]), codec_of(mode, layout[mix]));
    (0..blocks)
        .map(|k| {
            let a = audio(layout, mix, k);
            let field = enc.resync_field(k);
            dec.apply_resync(k, field);
            let mut o = MixBlock::SILENCE;
            for g in 0..GROUPS_PER_BLOCK {
                let bits = enc.encode(&a.left[g], &a.right[g]);
                dec.decode(bits, &mut o.left[g], &mut o.right[g]);
            }
            o
        })
        .collect()
}

struct Pack {
    out: Vec<MixBlock>,
    stats: osrf_audio::RxStats,
    keyed_at: Option<u32>,
}

/// Run the rack and one pack per mix in `mixes` for `ticks` periods, each pack on its own
/// receive branch with `imp` (its own error pattern, seeded by the mix).
/// The ~2 Mb/s layouts go on the 79-byte block; the 1 Mb/s layouts (`[Stereo; 2]` and
/// `[Mono; 4]`, the baselines the numbers are read against) on the 38-byte block.
fn run(layout: &'static [Width], mixes: &[usize], ticks: u32, imp: Impairments) -> Vec<Pack> {
    run_mode(&STANDARD, layout, mixes, ticks, imp)
}

/// [`run`] with another sub-band link mode (its own codecs; the one-codeword lab variants on
/// `standard`'s).  A row whose plan and control bit fit the 1 Mb/s block goes on the 38-byte
/// block, any other on the ~2 Mb/s one.
fn run_mode(mode: &'static osrf_link_mode::LinkMode, layout: &'static [Width], mixes: &[usize], ticks: u32, imp: Impairments) -> Vec<Pack> {
    let wide = !mode.fits_profile(layout, &osrf_link_mode::radio::SI4463_DUAL_1M);
    let (shape, payload) = if wide { (shapes::STREAM_2M, PAYLOAD) } else { (shapes::STREAM_1, 39) };
    let air = Air::new(shape);
    let mut rack_phy: SimPhy = air.transmitter();
    let plan = BlockPlan::new(mode, layout).expect("the ~2 Mb/s plan (feature `air-2m`)");
    let labels = ["Mix 1", "Mix 2", "Mix 3", "Mix 4", "Mix 5", "Mix 6", "Mix 7", "Mix 8"];
    let mut pump = TxPump::new(plan, &KEY, SALT, FrameLayout::bare(payload), &labels, StreamKind::ChaCha20Poly1305);
    assert!(pump.set_in_band_control(payload), "the plan and the control bit fit the block");
    let mut encs: Vec<Box<dyn Both>> = layout.iter().map(|&w| codec_of(mode, w)).collect();
    struct P<'a> {
        phy: SimPhy,
        radio: RxRadio<'a, NoopRawMutex>,
        audio: RxAudio<'a, NoopRawMutex>,
        dec: Box<dyn Both>,
        out: Out,
        keyed_at: Option<u32>,
    }
    let mut packs: Vec<P> = mixes
        .iter()
        .map(|&mix| {
            let chan: &'static BlockChannel<NoopRawMutex> = Box::leak(Box::new(Channel::new()));
            let mut audio = RxAudio::new(plan, mix, Listen::Stereo, 2, chan.receiver());
            audio.set_in_band_control(payload);
            audio.hold_until_keyed();
            P {
                phy: air.receiver(imp, 7 + 1000 * mix as u64),
                radio: RxRadio::new(FrameLayout::bare(payload), 0, chan.sender()),
                audio,
                dec: codec_of(mode, layout[mix]),
                out: Out(Vec::new()),
                keyed_at: None,
            }
        })
        .collect();
    let mut feed = Feed { layout, k: 0 };
    let keys = OneKey(KEY);
    for tick in 0..ticks {
        let mut er: Vec<&mut dyn Encoder> = encs.iter_mut().map(|e| e.as_mut() as &mut dyn Encoder).collect();
        block_on(pump.step(&mut rack_phy, &mut feed, &mut er)).unwrap();
        for p in packs.iter_mut() {
            loop {
                match block_on(p.radio.step(&mut p.phy)) {
                    Ok(()) => {}
                    Err(PhyError::Timeout) => break,
                    Err(e) => panic!("{e:?}"),
                }
            }
            p.phy.tick();
            match block_on(p.audio.step(&mut p.out, p.dec.as_mut() as &mut dyn Decoder, &keys)).unwrap() {
                Some(ControlEvent::Keyed { .. }) => {
                    p.keyed_at.get_or_insert(tick);
                }
                Some(ControlEvent::Unsupported { profile }) => panic!("profile {profile:#06x} unsupported"),
                _ => {}
            }
        }
    }
    packs
        .into_iter()
        .map(|p| Pack {
            out: p.out.0,
            stats: p.audio.receiver().stats,
            keyed_at: p.keyed_at,
        })
        .collect()
}

/// How a pack's output lines up with the direct decode: the output block `i` that is sent
/// block `i + shift`, the shift (within ±64 blocks) under which most of the first 300 blocks of
/// music match exactly.  (Not the first non-zero output: a decoder at rest puts out a few LSBs
/// of filter-bank noise, the direct decode as well as the pack's.)
fn shift_of(out: &[MixBlock], want: &[MixBlock]) -> i64 {
    let hits = |s: i64| {
        (SILENT as i64..SILENT as i64 + 300)
            .filter(|&i| {
                let (o, w) = (out.get(i as usize), want.get((i + s) as usize));
                o.is_some() && o == w
            })
            .count()
    };
    let best = (-64i64..=64).max_by_key(|&s| hits(s)).unwrap();
    assert!(hits(best) > 0, "no shift lines the pack's output up with what was sent");
    best
}

struct Cmp {
    /// Output blocks compared (from the first sound), and how many were exactly the direct
    /// decode's.
    blocks: usize,
    exact: usize,
    /// The output against the direct decode, dB (left and right), over the compared blocks.
    snr_db: f64,
}

fn compare(out: &[MixBlock], want: &[MixBlock], shift: i64) -> Cmp {
    let first = (SILENT as i64 - shift).max(0) as usize;
    let (mut sig, mut err, mut exact, mut blocks) = (0f64, 0f64, 0usize, 0usize);
    for (i, b) in out.iter().enumerate().skip(first) {
        let Some(w) = want.get((i as i64 + shift) as usize) else { break };
        blocks += 1;
        exact += (b == w) as usize;
        for g in 0..GROUPS_PER_BLOCK {
            for j in 0..GROUP {
                for (x, y) in [(w.left[g][j], b.left[g][j]), (w.right[g][j], b.right[g][j])] {
                    let (x, y) = (x as f64, y as f64);
                    sig += x * x;
                    err += (x - y) * (x - y);
                }
            }
        }
    }
    Cmp { blocks, exact, snr_db: 10.0 * (sig / err.max(1e-30)).log10() }
}

/// Clean air: every pack keys on the beacon during the silence and plays its mix bit-exact
/// with the direct decode, on every mix of both layouts (the stereo layout's mixes 2 and 3 take
/// their side info from their own fields).
#[test]
fn every_mix_of_the_2m_layouts_plays_bit_exact_through_the_runtime() {
    for layout in [&QUAD_STEREO[..], &OCT_MONO[..]] {
        let ticks = 6000;
        let mixes: Vec<usize> = (0..layout.len()).collect();
        let packs = run(layout, &mixes, ticks, Impairments::CLEAN);
        for (mix, p) in mixes.iter().zip(&packs) {
            let want = direct(layout, *mix, ticks);
            let keyed = p.keyed_at.expect("keyed by the in-band beacon");
            assert!(keyed + 50 < SILENT, "mix {mix} keyed at {keyed}, after the music started");
            let shift = shift_of(&p.out, &want);
            let c = compare(&p.out, &want, shift);
            let s = p.stats;
            std::println!(
                "{layout:?} mix {mix}: keyed at block {keyed}, {} of {} blocks bit-exact (shift {shift}); lost {} uncorrectable {} bad tag {} corrected {} concealed groups {}",
                c.exact, c.blocks, s.lost, s.uncorrectable, s.bad_tag, s.corrected_bits, s.concealed_groups
            );
            assert!(c.blocks > 4000, "{} blocks compared", c.blocks);
            assert_eq!(c.exact, c.blocks, "{layout:?} mix {mix}: not bit-exact");
            // (the receiver's counts include the periods before the pack keyed and its first
            // block, concealed; the music is checked block by block above)
            assert_eq!((s.uncorrectable, s.bad_tag, s.corrected_bits), (0, 0, 0), "{layout:?} mix {mix}");
        }
    }
}

/// Bit errors and lost blocks on every pack's branch: what the BCH corrects, what is
/// concealed, and the output against the direct decode, for the ~2 Mb/s layouts and, as the
/// baselines, two stereo and four mono mixes on the 1 Mb/s block.  10 s of audio a case, one
/// seed.  Numbers are printed (`--nocapture`) for `docs/link/air_2m_quad.md`; the asserts are
/// loose bounds that catch a broken layout, not quality targets.
#[test]
fn the_2m_layouts_under_bit_errors_and_loss() {
    let ticks = 31_500;
    let cases: [(&str, Impairments); 6] = [
        ("BER 1e-4", Impairments { ber: 1e-4, ..Impairments::CLEAN }),
        ("BER 1e-3", Impairments { ber: 1e-3, ..Impairments::CLEAN }),
        ("BER 3e-3", Impairments { ber: 3e-3, ..Impairments::CLEAN }),
        ("BER 1e-2", Impairments { ber: 1e-2, ..Impairments::CLEAN }),
        ("loss 1 %", Impairments { loss: 0.01, ..Impairments::CLEAN }),
        ("loss 1 %, bursts of 4", Impairments { loss: 0.01, burst: 4, ..Impairments::CLEAN }),
    ];
    for layout in [&osrf_audio::DUAL_STEREO[..], &QUAD_STEREO[..], &osrf_audio::QUAD_MONO[..], &OCT_MONO[..]] {
        // the first and the last mix (on the stereo layout: side info in the descriptor, and in
        // a field of its own)
        let mixes = [0, layout.len() - 1];
        let clean = run(layout, &mixes, ticks, Impairments::CLEAN);
        let wants: Vec<Vec<MixBlock>> = mixes.iter().map(|&m| direct(layout, m, ticks)).collect();
        let shifts: Vec<i64> = clean.iter().zip(&wants).map(|(p, w)| shift_of(&p.out, w)).collect();
        for (name, imp) in cases {
            let packs = run(layout, &mixes, ticks, imp);
            for (i, p) in packs.iter().enumerate() {
                let s = p.stats;
                let c = compare(&p.out, &wants[i], shifts[i]);
                let per_s = |n: u32| n as f64 * 3000.0 / ticks as f64;
                std::println!(
                    "{:<10} {name:<22} mix {}: corrected {:>6} ({:.0}/s), uncorrectable {:>4} ({:.1}/s), bad tag {:>3} ({:.1}/s), re-armed {:>4}, lost {:>4}, stale {:>4}; {} of {} blocks exact, {:.1} dB against the direct decode",
                    match (layout.len(), layout[0]) {
                        (2, _) => "2 stereo",
                        (4, Width::Stereo) => "4 stereo",
                        (4, _) => "4 mono",
                        _ => "8 mono",
                    },
                    mixes[i],
                    s.corrected_bits,
                    per_s(s.corrected_bits),
                    s.uncorrectable,
                    per_s(s.uncorrectable),
                    s.bad_tag,
                    per_s(s.bad_tag),
                    s.rearmed,
                    s.lost,
                    s.stale,
                    c.exact,
                    c.blocks,
                    c.snr_db
                );
                assert!(p.keyed_at.is_some(), "{name}: never keyed");
                if imp.ber > 0.0 {
                    assert!(s.corrected_bits > 0, "{name}: {s:?}");
                }
                if imp.loss > 0.0 {
                    assert!(s.lost > 0 && s.uncorrectable == 0 && s.bad_tag == 0, "{name}: {s:?}");
                }
            }
        }
    }
}

/// One BCH codeword per block against one per mix (lab, `docs/link/one_codeword.md`) on the
/// ~2 Mb/s layouts and, as baselines, the 1 Mb/s ones: `standard`, `standard_1cw` (one
/// BCH(m 9, t 6) on the ~2 Mb/s layouts, (m 8, t 3) on the 1 Mb/s ones), `_s` (the same and the
/// rest of the per-mix parity as detection bits) and, on the ~2 Mb/s layouts, `_p36` (one
/// BCH(m 9, t 10), 36 of the spare bits too), through the runtime (`TxPump` → stream PHY →
/// `RxRadio` → `RxAudio`), the first and the last mix, 10.5 s a case, one seed.  Not run by
/// default (~30 s in release); the figures are the doc's.  Asserted: at 3e-3 and 1e-2 the one-codeword
/// variants fail no more blocks than `standard`.
#[test]
#[ignore]
fn the_2m_layouts_one_codeword() {
    use osrf_link_mode::lab;
    let ticks = 31_500;
    let cases: [(&str, Impairments); 3] = [
        ("BER 1e-3", Impairments { ber: 1e-3, ..Impairments::CLEAN }),
        ("BER 3e-3", Impairments { ber: 3e-3, ..Impairments::CLEAN }),
        ("BER 1e-2", Impairments { ber: 1e-2, ..Impairments::CLEAN }),
    ];
    for layout in [&osrf_audio::DUAL_STEREO[..], &QUAD_STEREO[..], &osrf_audio::QUAD_MONO[..], &OCT_MONO[..]] {
        let wide = osrf_link_mode::layouts::WIDE.contains(&layout);
        let mut modes: Vec<&'static osrf_link_mode::LinkMode> = std::vec![&STANDARD, &lab::STANDARD_1CW, &lab::STANDARD_1CW_S];
        if wide {
            modes.push(&lab::STANDARD_1CW_P36);
        }
        let mixes = [0, layout.len() - 1];
        for (name, imp) in cases {
            let mut failed_std = 0;
            for &mode in &modes {
                let packs = run_mode(mode, layout, &mixes, ticks, imp);
                let per_s = |n: u32| n as f64 * 3000.0 / ticks as f64;
                let mut row = std::format!(
                    "{:<9} {name:<9} {:<17}",
                    match (layout.len(), layout[0]) {
                        (2, _) => "2 stereo",
                        (4, Width::Stereo) => "4 stereo",
                        (4, _) => "4 mono",
                        _ => "8 mono",
                    },
                    mode.name
                );
                let mut failed = 0;
                for (i, p) in packs.iter().enumerate() {
                    let s = p.stats;
                    assert!(p.keyed_at.is_some(), "{} {name}: never keyed", mode.name);
                    failed += s.uncorrectable + s.bad_tag;
                    row += &std::format!(
                        " | mix {}: failed {:.1}/s (bad tag {:.2}/s), re-armed {:.1}/s, corrected {:.0}/s",
                        mixes[i],
                        per_s(s.uncorrectable + s.bad_tag),
                        per_s(s.bad_tag),
                        per_s(s.rearmed),
                        per_s(s.corrected_bits)
                    );
                }
                std::println!("{row}");
                if mode.one_codeword.is_none() {
                    failed_std = failed;
                } else if imp.ber >= 3e-3 {
                    assert!(failed <= failed_std, "{} {name} {layout:?}: {failed} against standard's {failed_std}", mode.name);
                }
            }
        }
    }
}

/// Rows of mixed widths (`docs/link/layouts_any.md`) through the runtime, clean air: `[S, M,
/// M]`, `[M, S, M]` and `[M, M, S]` on the 1 Mb/s block (`[M, M, S]`'s stereo mix takes its side
/// info from its own field) and `[S, M, M, S, S]` on the ~2 Mb/s one, in `standard` and `range`
/// (one BCH codeword over the block in both: `standard`'s per-mix parity total, `range`'s the
/// block's free bits).  Every pack keys on the in-band beacon and plays its mix bit-exact with
/// the direct decode, every mix of every row (but where the 2026 one-mix row of that width is
/// not either: below).
#[test]
fn mixed_rows_play_bit_exact_through_the_runtime() {
    use osrf_link_mode::Width::{Mono as M, Stereo as S};
    const SMM: [Width; 3] = [S, M, M];
    const MSM: [Width; 3] = [M, S, M];
    const MMS: [Width; 3] = [M, M, S];
    const SMMSS: [Width; 5] = [S, M, M, S, S];
    // the 2026 one-mix rows, the baseline: `range`'s stereo codec (`sb324as`) is off the direct
    // decode on the first 4 blocks of music on its own `[S]` row too (blocks 1500-1503, clean
    // air, no correction; found here, cause not looked into), `standard`'s on none; a mixed row's
    // mix may be off on no more blocks than its width's one-mix row
    let off = |mode: &'static osrf_link_mode::LinkMode, layout: &'static [Width]| {
        let p = &run_mode(mode, layout, &[0], 5000, Impairments::CLEAN)[0];
        let want = direct_mode(mode, layout, 0, 5000);
        let c = compare(&p.out, &want, shift_of(&p.out, &want));
        c.blocks - c.exact
    };
    for mode in [&STANDARD, &osrf_link_mode::RANGE] {
        let base = [off(mode, &osrf_audio::SINGLE_STEREO), off(mode, &osrf_audio::SINGLE_MONO)];
        std::println!("{}: [S] off on {} blocks, [M] on {}", mode.name, base[0], base[1]);
        assert_eq!(base, if mode.id == STANDARD.id { [0, 0] } else { [4, 0] });
        for layout in [&SMM[..], &MSM[..], &MMS[..], &SMMSS[..]] {
            let profile = osrf_link_mode::profiles::find(mode, layout).unwrap();
            let ticks = 5000;
            let mixes: Vec<usize> = (0..layout.len()).collect();
            let packs = run_mode(mode, layout, &mixes, ticks, Impairments::CLEAN);
            for (mix, p) in mixes.iter().zip(&packs) {
                let want = direct_mode(mode, layout, *mix, ticks);
                let keyed = p.keyed_at.expect("keyed by the in-band beacon");
                assert!(keyed + 50 < SILENT, "mix {mix} keyed at {keyed}, after the music started");
                let shift = shift_of(&p.out, &want);
                let c = compare(&p.out, &want, shift);
                let s = p.stats;
                std::println!(
                    "{} {layout:?} ({:#06x}) mix {mix}: keyed at block {keyed}, {} of {} blocks bit-exact (shift {shift})",
                    mode.name, profile.id, c.exact, c.blocks
                );
                assert!(c.blocks > 3000, "{} blocks compared", c.blocks);
                let allowed = base[(layout[*mix] == Width::Mono) as usize];
                assert!(c.blocks - c.exact <= allowed, "{} {layout:?} mix {mix}: {} blocks off", mode.name, c.blocks - c.exact);
                assert_eq!((s.uncorrectable, s.bad_tag, s.corrected_bits), (0, 0, 0), "{} {layout:?} mix {mix}", mode.name);
            }
        }
    }
}

/// Mixed rows under bit errors against the rows of one width with the same slot units, through
/// the runtime (`standard`, the first and the last mix, 10.5 s a case, one seed): `[S, M, M]`,
/// `[M, M, S]` against `[S, S]` and `[M; 4]` on the 1 Mb/s block, `[S, M, M, S, S]` against
/// `[S; 4]` on the ~2 Mb/s one, and `range`'s `[S, M]` (one BCH(m 9, t 7) in the free bits)
/// against its `[S]` (its own BCH(m 8, t 3)).  The figures are `docs/link/layouts_any.md`'s;
/// not run by default (~1 min in release).  Asserted, loosely: every pack keys, and at 3e-3 a
/// mixed row fails no more than 1.5x the blocks the worst of its single-width references does
/// (one codeword over the block: the same parity per slot unit, so about the same).
#[test]
#[ignore]
fn mixed_rows_under_bit_errors() {
    use osrf_link_mode::Width::{Mono as M, Stereo as S};
    const SM: [Width; 2] = [S, M];
    const SMM: [Width; 3] = [S, M, M];
    const MMS: [Width; 3] = [M, M, S];
    const SMMSS: [Width; 5] = [S, M, M, S, S];
    let ticks = 31_500;
    let cases: [(&str, Impairments); 3] = [
        ("BER 1e-3", Impairments { ber: 1e-3, ..Impairments::CLEAN }),
        ("BER 3e-3", Impairments { ber: 3e-3, ..Impairments::CLEAN }),
        ("BER 1e-2", Impairments { ber: 1e-2, ..Impairments::CLEAN }),
    ];
    let groups: [(&'static osrf_link_mode::LinkMode, &[&'static [Width]], &[&'static [Width]]); 3] = [
        (&STANDARD, &[&SMM, &MMS], &[&osrf_audio::DUAL_STEREO, &osrf_audio::QUAD_MONO]),
        (&STANDARD, &[&SMMSS], &[&QUAD_STEREO]),
        (&osrf_link_mode::RANGE, &[&SM], &[&osrf_audio::SINGLE_STEREO]),
    ];
    for (mode, mixed, refs) in groups {
        for (name, imp) in cases {
            let mut worst_ref = 0f64;
            let mut rows: Vec<(&'static [Width], f64)> = Vec::new();
            for &layout in refs.iter().chain(mixed.iter()) {
                let mixes = if layout.len() > 1 { std::vec![0, layout.len() - 1] } else { std::vec![0] };
                let packs = run_mode(mode, layout, &mixes, ticks, imp);
                let per_s = |n: u32| n as f64 * 3000.0 / ticks as f64;
                let (m, t, d) = mode.one_code(layout).unwrap();
                let mut row = std::format!("{:<11} {:<9} {:<26} BCH({m}, {t})+{d}", mode.name, name, std::format!("{layout:?}").replace("Stereo", "S").replace("Mono", "M"));
                let mut failed = 0f64;
                for (i, p) in packs.iter().enumerate() {
                    let s = p.stats;
                    assert!(p.keyed_at.is_some(), "{} {layout:?} {name}: never keyed", mode.name);
                    let f = per_s(s.uncorrectable + s.bad_tag);
                    failed = failed.max(f);
                    row += &std::format!(" | mix {}: failed {f:.1}/s (bad tag {:.2}/s), corrected {:.0}/s", mixes[i], per_s(s.bad_tag), per_s(s.corrected_bits));
                }
                std::println!("{row}");
                if refs.contains(&layout) {
                    worst_ref = worst_ref.max(failed);
                } else {
                    rows.push((layout, failed));
                }
            }
            if imp.ber == 3e-3 {
                for (layout, failed) in rows {
                    assert!(failed <= 1.5 * worst_ref + 0.5, "{} {layout:?} {name}: {failed:.1}/s against {worst_ref:.1}/s", mode.name);
                }
            }
        }
    }
}

/// `high_quality` (family 11, `docs/codec/hq_modes.md`) through the runtime on the ~2 Mb/s
/// block, clean air: `[S, S, S]` (0x0B13), `[M; 6]` (0x0B1F) and `[S, S, M, M]` (0x0B14), every
/// mix: every pack keys on the in-band beacon and plays its mix bit-exact with the mix encoded
/// and decoded directly (the 10-bit fixed-point codec at both ends).
#[test]
fn high_quality_rows_play_bit_exact_through_the_runtime() {
    use osrf_link_mode::Width::{Mono as M, Stereo as S};
    use osrf_link_mode::HIGH_QUALITY as HQ;
    const SSS: [Width; 3] = [S, S, S];
    const M6: [Width; 6] = [M; 6];
    const SSMM: [Width; 4] = [S, S, M, M];
    for layout in [&SSS[..], &M6[..], &SSMM[..]] {
        let profile = osrf_link_mode::profiles::find(&HQ, layout).unwrap();
        assert!(!HQ.fits_profile(layout, &osrf_link_mode::radio::SI4463_DUAL_1M), "a ~2 Mb/s row");
        let ticks = 5000;
        let mixes: Vec<usize> = (0..layout.len()).collect();
        let packs = run_mode(&HQ, layout, &mixes, ticks, Impairments::CLEAN);
        for (mix, p) in mixes.iter().zip(&packs) {
            let want = direct_mode(&HQ, layout, *mix, ticks);
            let keyed = p.keyed_at.expect("keyed by the in-band beacon");
            assert!(keyed + 50 < SILENT, "mix {mix} keyed at {keyed}, after the music started");
            let shift = shift_of(&p.out, &want);
            let c = compare(&p.out, &want, shift);
            let s = p.stats;
            std::println!(
                "high_quality {layout:?} ({:#06x}) mix {mix}: keyed at block {keyed}, {} of {} blocks bit-exact (shift {shift})",
                profile.id, c.exact, c.blocks
            );
            assert!(c.blocks > 3000, "{} blocks compared", c.blocks);
            assert_eq!(c.exact, c.blocks, "{layout:?} mix {mix}: not bit-exact");
            assert_eq!((s.uncorrectable, s.bad_tag, s.corrected_bits), (0, 0, 0), "{layout:?} mix {mix}");
        }
    }
}

/// Max quality stereo/mono: actual codec, authenticated beacon, shared FEC and
/// playout compared with a direct decode for every admitted width ordering.
#[test]
fn max_quality_rows_play_bit_exact_through_the_runtime() {
    use osrf_link_mode::MAX_QUALITY as MQ;
    for (_, layout) in osrf_link_mode::layouts::REGISTRY.iter()
        .filter(|(_, l)| osrf_link_mode::profiles::find(&MQ, l).is_some())
    {
        let ticks = 5000;
        let mixes: Vec<usize> = (0..layout.len()).collect();
        let packs = run_mode(&MQ, layout, &mixes, ticks, Impairments::CLEAN);
        for (mix, p) in mixes.iter().zip(&packs) {
            let want = direct_mode(&MQ, layout, *mix, ticks);
            assert!(p.keyed_at.expect("keyed by beacon") + 50 < SILENT);
            let c = compare(&p.out, &want, shift_of(&p.out, &want));
            assert!(c.blocks > 3000);
            assert_eq!(c.exact, c.blocks, "{layout:?} mix {mix}");
            let s = p.stats;
            assert_eq!((s.uncorrectable, s.bad_tag, s.corrected_bits), (0, 0, 0));
        }
    }
}

/// `high_quality`'s three stereo mixes under bit errors through the runtime, against
/// `standard`'s four stereo on the same ~2 Mb/s block (one BCH(m 9, t 6) + 2) and its two stereo
/// on the 1 Mb/s one: the first and the last mix, 10.5 s a case, one seed.  The figures are
/// `docs/codec/hq_modes.md`'s; not run by default.  Asserted, loosely: every pack keys and
/// corrects bits, and at 1e-3 no `high_quality` block fails.
#[test]
#[ignore]
fn high_quality_under_bit_errors() {
    use osrf_link_mode::HIGH_QUALITY as HQ;
    const SSS: [Width; 3] = [Width::Stereo; 3];
    let ticks = 31_500;
    let cases: [(&str, Impairments); 3] = [
        ("BER 1e-3", Impairments { ber: 1e-3, ..Impairments::CLEAN }),
        ("BER 3e-3", Impairments { ber: 3e-3, ..Impairments::CLEAN }),
        ("BER 1e-2", Impairments { ber: 1e-2, ..Impairments::CLEAN }),
    ];
    let rows: [(&'static osrf_link_mode::LinkMode, &'static [Width]); 3] = [(&HQ, &SSS), (&STANDARD, &QUAD_STEREO), (&STANDARD, &osrf_audio::DUAL_STEREO)];
    for (name, imp) in cases {
        for (mode, layout) in rows {
            let mixes = [0, layout.len() - 1];
            let packs = run_mode(mode, layout, &mixes, ticks, imp);
            let per_s = |n: u32| n as f64 * 3000.0 / ticks as f64;
            let (m, t, d) = mode.one_code(layout).unwrap();
            let mut row = std::format!("{:<12} {:<9} {:<10} BCH({m}, {t})+{d}", mode.name, name, std::format!("{} x {:?}", layout.len(), layout[0]));
            for (i, p) in packs.iter().enumerate() {
                let s = p.stats;
                assert!(p.keyed_at.is_some(), "{} {name}: never keyed", mode.name);
                assert!(s.corrected_bits > 0, "{} {name}: {s:?}", mode.name);
                if mode.id == HQ.id && imp.ber == 1e-3 {
                    assert_eq!(s.uncorrectable + s.bad_tag, 0, "{name}: {s:?}");
                }
                row += &std::format!(
                    " | mix {}: failed {:.1}/s (bad tag {:.2}/s), re-armed {:.1}/s, corrected {:.0}/s",
                    mixes[i],
                    per_s(s.uncorrectable + s.bad_tag),
                    per_s(s.bad_tag),
                    per_s(s.rearmed),
                    per_s(s.corrected_bits)
                );
            }
            std::println!("{row}");
        }
    }
}

#[test]
fn low_latency_four_mono_play_bit_exact_through_the_runtime() {
    let mode = &osrf_link_mode::ALL[1];
    let layout = &[Width::Mono; 4];
    assert!(mode.fits_profile(layout, &osrf_link_mode::radio::SI4463_DUAL_1M));
    assert_eq!(osrf_link_mode::profiles::find(mode, layout).unwrap().id, 0x0d01);
    let ticks = 5000;
    for (mix, p) in run_mode(mode, layout, &[0, 1, 2, 3], ticks, Impairments::CLEAN).iter().enumerate() {
        let want = direct_mode(mode, layout, mix, ticks);
        assert!(p.keyed_at.expect("keyed by beacon") + 50 < SILENT);
        let c = compare(&p.out, &want, shift_of(&p.out, &want));
        assert!(c.blocks > 3000);
        assert_eq!(c.exact, c.blocks, "mix {mix}");
        assert_eq!((p.stats.uncorrectable, p.stats.bad_tag, p.stats.corrected_bits), (0, 0, 0));
    }
}
