# High-rate codec presets (lab), 2026-10-14

Two questions: what one stereo mix sounds like with the whole ~1 Mb/s carrier (today two
`standard` mixes share it), and what a stereo mix gets if three share a ~2 Mb/s carrier.
Answer so far: four **lab presets** (not link modes), measured in codec-lab, plus a blind set
waiting for Jacob's ears.

Tags: **measured** = codec-lab on the host, this branch; **estimate** = derived, not run on a
board; **calc** = arithmetic only.

## Status

- **Follow-up (2026-10-16, `docs/codec/hq_modes.md`):** a link mode came of the 3-mix question,
  `high_quality` (family 11, `sb528hq` / `sb264hqm`, band 0 at 10 bits, one BCH(9, 7) over
  0-12 kHz on `[S, S, S]`), and 804 vs 768 is answered there (768).  The rest of this page is as
  measured on 2026-10-14.

- Presets live in `osrf_codec::sbadpcm::presets::HQ` and in codec-lab (`codec-lab list`, `_fx`
  names). They are **not** in `osrf_link_mode`: the block descriptor's mode id is 2 bits and
  full (another agent is designing a wider mode/profile id), there is no 3-mix layout, and
  `osrf_audio` packs a group into a u64 (the 804 kb/s preset's 67-bit groups don't fit;
  the others do).
- Bands over 8 bits need bigger quantiser tables in the fixed-point codec. That is
  `osrf_codec::hq::fx`: `fx.rs` compiled a second time with 512-level tables (`core/codec/src/hq.rs`),
  behind the `hq` cargo feature (on in codec-lab and in the crate's own tests). The shipping
  `osrf_codec::fx` compiles to the same code as before (see "Fixed point").
- The FEC each preset assumes is modelled in codec-lab (`report --ber`), not implemented in
  `osrf_link_mode` / `osrf_audio`.

## Carrier budgets and overhead assumed

### ~1 Mb/s carrier, one mix (the 2x preset)

From the existing code (`osrf_stream::DUAL_994K`, gapless `DUAL_RAW`, `osrf_audio::BlockPlan`,
in-band control bit = last payload bit, `runtime/audio` `set_in_band_control`):

| item | bits/block |
|---|---:|
| block on air: sync 16 + header 8 + payload 304 + guard 2 | 330 |
| payload: descriptor 8 + tag 8 + in-band control bit 1 | 17 |
| left for one mix | 287 |
| two `standard` mixes today: 2 x (resync 5 + codes 124 + BCH (7,2) 14) | 286 |
| **sb804rs_m168**: resync 5 + codes 268 (67 bits/group) + BCH (7,2) 14 | 287 (0 spare) |
| **sb768rs_m168**: resync 5 + codes 256 (64 bits/group) + BCH (8,3) 24 | 285 (2 spare) |

### ~2 Mb/s carrier, three mixes (the 3-per-2 Mb/s preset) — assumed, PROVISIONAL

Assumed block: 660 bits = sync 16 + header 8 + **632 payload (79 bytes)** + guard 4, 3000
blocks/s = 1.98 Mb/s (4-GFSK ~990 ksym/s; the Si4463 tops out at 1 Mb/s, so this is an FG23
or other radio). Descriptor 16 bits as `fr_plan_provisional` on `codec-c-port` (base byte +
2 bits side info per mix), tag 8, control bit 1:

| item | bits/block |
|---|---:|
| payload less descriptor 16, tag 8, control 1 | 607 |
| per mix (three) | 202 |
| **sb540rs_m168**: resync 5 + codes 180 (45 bits/group) + BCH (7,2) 14 | 199 (3 spare) |
| **sb516rs_m168**: resync 5 + codes 172 (43 bits/group) + BCH (8,3) 24 | 201 (1 spare) |

A real 79-byte payload also needs `osrf_stream::MAX_PAYLOAD` (48) and `osrf_audio::MAX_BLOCK_BYTES`
(64) raised and a 3-mix layout id (calc; nothing changed here).

BCH codeword sizes (data = descriptor + tag + resync + protected bits x 4 groups, then parity):
standard 77+14 = 91; 804: 101+14 = 115; 540: 97+14 = 111 (all <= 127, m = 7); 768: 169+24 = 193;
516: 141+24 = 165 (<= 255, m = 8). (calc)

## Preset definitions

All are `standard` (`sb372rs_m168`) with two changes: allocations, and the step adaptation's
loading thresholds (`shrink`/`grow`) at 0.375 of the levels instead of 0.5. Same 16+8 mixed tree
(0.54 ms), predictors [26,26,14,14], floor -18, pre-emphasis 0.6, no band-0 emphasis, adaptive
stereo (M/S, L/R, R/L), 5-bit resync field.

| preset | kb/s | A (0-6/6-12/12-18/18-24 kHz) | B | bits/group | FEC assumed | carrier |
|---|---:|---|---|---:|---|---|
| sb372rs_m168 (`standard`) | 372 | 8,5,2,2 | 6,4,2,2 | 31 | (7,2) over band 0 | 2 per 1 Mb/s |
| sb540rs_m168 | 540 | 9,6,5,4 | 8,5,5,3 | 45 | (7,2) over band 0 | 3 per 2 Mb/s |
| sb516rs_m168 | 516 | 9,6,5,3 | 8,5,4,3 | 43 | (8,3) over bands 0-1 | 3 per 2 Mb/s |
| sb804rs_m168 | 804 | 10,9,9,6 | 10,9,8,6 | 67 | (7,2) over band 0 | 1 per 1 Mb/s |
| sb768rs_m168 | 768 | 10,9,8,6 | 10,8,8,5 | 64 | (8,3) over bands 0-1 | 1 per 1 Mb/s |

540/804 are the brief taken literally (every spare bit to the codec, `standard`'s FEC).
516/768 move 2-3 bits a group into a stronger code over 0-12 kHz; **recommended** (see BER).

### How they were chosen (measured, float codec, vs tree, three tracks)

- **Allocation**: the bits go mostly above 6 kHz. `standard`'s 12-18 kHz band (2 bits) is its
  worst band in every segment (`LAB_BANDS` quiet per-band NMR: -5 to -8 dB there vs -45 to -54
  in 0-6 kHz). Equalising NMR across bands was not the goal (2026-09-30: it wrecked the low
  band by ear); band 0 still gets +1/+2 bits. Swept ~20 allocations per budget; the picks are
  the best mean of segSNR and bandNMR. 18-24 kHz at 3 vs 4 bits moves Winter Circle's quiet
  SNR ~3 dB (little HF content there) but not bandNMR (which stops at 18 kHz).
- **Loading thresholds**: at 0.5 the extra bits bought little on dense material because peak
  errors are attack overloads (backward adaptation). At 0.375 the step sits ~4 dB higher
  (calc: µ = 8 companding, expand(0.5)/expand(0.375) = 3.9 dB): 804-type allocation segSNR
  vs tree FF / WC / CoE: 0.5 -> 49.8 / 68.3 / 53.5, 0.4375 -> 55.5 / 68.1 / 58.8, **0.375 ->
  58.8 / 67.6 / 61.6**, 0.3 -> 60.1 / 66.6 / 62.2, 0.25 -> 60.0 / 65.8 / 61.8. 0.375 balances
  dense vs piano. (`standard` itself at 0.375: 37.7 -> 38.9 / 48.4 -> 47.9 / 41.1 -> 42.9; not
  changed, noted only.)
- **Tree**: kept 16+8 (same delay as `standard`). See the next section for what that costs on
  "vs input" numbers.

## The filter tree caps "vs input" SNR (measured)

QMF analysis + synthesis alone, nothing quantised (`codec-lab qmf`), reconstruction SNR WC / FF:
16+8 tree 45.2 / 44.3 dB, 16-tap 53.7 / 51.5, 24-tap 60.1 / 57.0, 8-tap 40.8 (WC). On tones
(a float codec at 16 bits per band, 2 s tones 1-13 kHz) the error sits at the tone frequency,
gain within +-0.03 dB, spurs -58 to -82 dBc: i.e. mostly a linear ripple, which should be
inaudible (estimate, not listened to in isolation). So at these rates SNR vs the input stops
at ~45 dB on the 16+8 tree no matter the bits. codec-lab now scores against the tree's own
output with `LAB_VS_TREE=1` (codec noise only); both are given below.

The same presets on longer trees, vs input, segSNR FF / WC / CoE (fx, measured):
sb540 16-tap 46.0 / 52.1 / 47.8, 24-tap 47.9 / 56.4 / 50.1; sb804 16-tap 49.5 / 53.4 / 50.6,
24-tap 53.4 / 59.4 / 54.5. Codec noise vs tree on 16-tap vs 16+8: bandNMR 1.5-3.3 dB better
(the 8-tap second stage leaks noise across bands), segSNR the same. Option, not taken: +0.34 ms.

## Measurements (fixed point `_fx`, measured, 45 s excerpts)

Tracks: FF = Final Frontier, WC = Winter Circle, CoE = Creation of Earth
(`~/Documents/codec_listen/{frontier,wintercircle,creation}_ref.wav`). bandNMR = worst of the
three 6 kHz bands below 18 kHz per 20 ms segment, averaged (lower is better); qBandNMR = over
the quietest fifth. Float vs fx: within 0.5 dB on every number (fx 0.0-0.5 dB lower on CoE SNR).

### Clean, vs input (aptX / aptX HD from ffmpeg for reference; their delay 1.88 ms)

| codec | segSNR FF / WC / CoE | quietSNR | bandNMR | qBandNMR | SNR |
|---|---|---|---|---|---|
| standard 372 | 35.8 / 43.2 / 37.6 | 40.4 / 40.1 / 39.0 | -7.1 / -6.1 / -7.9 | -7.0 / -5.4 / -8.3 | 32.6 / 44.1 / 34.3 |
| sb540 | 42.0 / 44.9 / 43.3 | 43.0 / 44.3 / 43.3 | -22.1 / -20.9 / -21.8 | -19.1 / -21.3 / -21.9 | 40.3 / 45.1 / 40.1 |
| sb516 | 41.9 / 44.7 / 43.3 | 43.0 / 43.6 / 43.3 | -19.8 / -18.0 / -19.4 | -17.6 / -18.0 / -19.5 | 40.1 / 45.0 / 40.0 |
| sb804 | 43.5 / 45.1 / 44.4 | 43.6 / 45.0 / 44.0 | -37.4 / -36.8 / -38.5 | -34.2 / -36.4 / -38.2 | 41.6 / 45.2 / 40.9 |
| sb768 | 43.4 / 45.1 / 44.4 | 43.5 / 45.0 / 44.0 | -35.3 / -35.0 / -36.3 | -31.0 / -34.8 / -36.1 | 41.6 / 45.2 / 40.9 |
| aptX 384 | 42.0 / 53.5 / 47.2 | 51.1 / 44.8 / 50.9 | - | - | 37.7 / 54.0 / 40.0 |
| aptX HD 576 | 54.0 / 64.4 / 58.5 | 62.7 / 54.7 / 61.5 | - | - | 48.0 / 58.0 / 43.0 |

Peak error: standard -7.4 / -34.0 / -6.1 dBFS, sb540 -10.7 / -35.4 / -6.4, sb804 -11.5 / -38.1 / -6.6
(CoE's 0 dBFS attacks stay inherent to backward adaptation).

### Clean, vs tree (`LAB_VS_TREE=1`: codec noise only)

| codec | segSNR FF / WC / CoE | quietSNR | bandNMR | quiet per-band NMR 0-6/6-12/12-18/18-24 kHz (FF) |
|---|---|---|---|---|
| standard | 37.9 / 49.0 / 41.4 | 46.6 / 42.0 / 44.7 | -7.1 / -6.1 / -7.9 | -48.5 / -24.8 / -7.0 / -19.2 |
| sb540 | 49.0 / 58.6 / 52.6 | 56.3 / 53.0 / 55.2 | -22.1 / -20.9 / -21.8 | -58.9 / -32.1 / -19.2 / -29.0 |
| sb516 | 48.5 / 56.8 / 52.3 | 56.0 / 49.6 / 55.0 | -19.8 / -18.0 / -19.4 | |
| sb804 | 59.2 / 68.6 / 62.0 | 64.6 / 65.3 / 64.4 | -37.7 / -36.9 / -38.7 | -67.1 / -43.9 / -34.7 / -42.0 |
| sb768 | 58.7 / 68.1 / 61.8 | 64.3 / 64.1 / 64.2 | -35.4 / -35.1 / -36.4 | |

Against `standard`: sb540 +11 / +10 / +11 dB segSNR and 14-15 dB bandNMR; sb804 +21 / +20 / +21
segSNR and ~31 dB bandNMR.

### Loss (report `--loss`, decoder conceals = silence + frozen state; no PLC)

| codec | 1 % random groups, segSNR | 5 ms fades ~2/s (`--loss 0.000167 --burst 60`), segSNR | fades, bandNMR |
|---|---|---|---|
| standard | 18.0 / 19.4 / 17.4 | 33.3 / 40.0 / 35.0 | -6.5 / -5.1 / -6.8 |
| sb540 | 18.4 / 19.5 / 17.7 | 38.8 / 41.4 / 39.9 | -20.6 / -19.0 / -19.7 |
| sb516 | 18.4 / 19.5 / 17.7 | 38.6 / 41.2 / 39.9 | -18.5 / -16.2 / -17.5 |
| sb804 | 18.4 / 19.6 / 17.7 | 40.0 / 41.6 / 40.9 | -33.8 / -33.0 / -34.2 |
| sb768 | 18.4 / 19.6 / 17.7 | 40.0 / 41.6 / 40.9 | -32.1 / -31.4 / -32.4 |

Losses dominate equally; between fades the high-rate presets keep their margin. Recovery after
a gap is the same codec machinery (resync field, leaks) as `standard`.

### Bit errors (codec-lab `report --ber`, a model of the FEC at the codec)

The transport cannot carry 67-bit groups, so the BER runs use a codec-level model: per block,
errors at rate p on the codes, the descriptor, tag, resync field and parity; more than t errors
in the codeword -> the block and the next one concealed (re-arm); else the protected bands
arrive corrected and every hit in the other bands reaches the decoder. Checked against
`codec-lab link --mode standard --ber` (sim PHY, float): segSNR CoE 37.6 / 36.5 / 27.0 (link)
vs 37.6 / 36.7 / 30.3 (model) at 1e-4 / 1e-3 / 3e-3, WC 43.0 / 42.0 / 29.1 vs 43.0 / 42.4 / 33.8.
So: trustworthy to ~1e-3, optimistic by 3-5 dB at 3e-3 (the link conceals more there).

segSNR FF / WC / CoE (concealed groups of 540 000):

| codec + FEC | 1e-4 | 1e-3 | 3e-3 |
|---|---|---|---|
| standard, (7,2) band 0 | 35.7 / 43.2 / 37.5 (0) | 34.8 / 42.5 / 36.7 (112) | 28.6 / 33.4 / 29.9 (2832) |
| sb540, (7,2) band 0, desc 16 | 41.6 / 44.8 / 43.0 (0) | 38.4 / 43.5 / 40.1 (168) | 26.7 / 28.9 / 27.4 (5208) |
| sb516, (8,3) bands 0-1, desc 16 | 41.8 / 44.7 / 43.3 (0) | 41.1 / 44.4 / 43.0 (16) | 35.1 / 37.3 / 36.8 (1816) |
| sb804, (7,2) band 0 | 42.9 / 45.0 / 44.0 (0) | 38.7 / 43.2 / 40.5 (240) | 25.8 / 27.4 / 26.5 (5768) |
| sb768, (8,3) bands 0-1 | 43.3 / 45.1 / 44.4 (0) | 42.2 / 44.6 / 43.9 (56) | 33.2 / 34.2 / 34.3 (2936) |

bandNMR at 1e-3: standard -6.2 / -4.9 / -6.3, sb540 -13.8 / -11.9 / -12.3, sb516 -15.6 / -13.9 /
-15.5, sb804 -14.5 / -11.5 / -12.7, sb768 -19.6 / -17.8 / -19.7.

**FEC choice.** With `standard`'s (7,2) over band 0 only, the high-rate presets leave 26-47
bits a group bare, and a hit in a 9-10-bit band is a large error that also moves the step: by
1e-3 half their margin is gone and at 3e-3 they are worse than `standard`. Moving 2-3 bits a
group into an (8,3) BCH over both channels' two lowest bands (0-12 kHz) costs ~2 dB bandNMR clean
and gains 1-3.5 dB segSNR at 1e-3 and 7-9 dB at 3e-3 (and 4-6 dB of bandNMR at 1e-3), ending at
or above `standard` everywhere in the model.
(Tried and worse: (8,2) over two bands at the same budget — a bigger codeword with t = 2 loses
many more blocks: sb804-66-bit 888 lost groups at 1e-3, 21 076 at 3e-3.) (8,3) is the code
`range` already decodes on the pack. Recommendation: **sb516rs_m168** for 3 per 2 Mb/s and
**sb768rs_m168** for the 1 Mb/s single mix, if the ear doesn't separate them from 540/804.

## Fixed point (measured)

- `osrf_codec::hq::fx` = `fx.rs` with `MAX_LEVELS` 512 (bands up to 10 bits: `levels x step`
  must stay < 2^31 at the step ceiling, so 10 is also the arithmetic's limit) and, as a
  compile-time constant, groups over 64 bits packed as two u64 runs (A, then B).
- Tests (`cargo test -p osrf-codec`, all pass, 52 + 2 ignored): every existing fx test runs
  in both builds; `hq::tests::same_codec_as_the_shipping_build` (every shipping preset: same
  bits and samples from both builds, 6000 groups); `hq::fx::tests::hq_presets_pair_is_bit_exact`
  (each HQ preset, 12 000 groups of panned / centred / wide programme with noise: decoder band
  states equal the encoder's every group through resync fields, side info and >= 2 domain
  switches; a second pair codes identical bits and samples; a > 64-bit group was coded).
  `osrf-audio` (incl. the rack-feed golden), `osrf-link-mode`, `osrf-audio-runtime` pass.
- Shipping code unchanged: the Teensy pack image (`cargo xtask build teensy41_pack_si4463`, dev
  profile) has the same 63 osrf_codec functions instruction for instruction (branch targets and
  literal addresses aside) as at db2d39ea; the RP2350 codec rlib (dev, `arm-dsp,ram-code`) disassembles
  identically. A first attempt with a const-generic table size changed the shipping codegen (per-
  codegen-unit copies, different inlining) and was dropped for this second build.
- Not done: the C port (`c/codec` on `codec-c-port`) would need the same table size and wide
  groups; `pico2` xtask images in this worktree fail to link on a duplicate `memory.x` (pre-existing).

## CPU and memory (estimate)

Host timing ratios (`codec-lab time`, Apple host, best of 7, three tracks):

| preset | encoder vs standard | decoder vs standard | codec state |
|---|---:|---:|---:|
| sb540 | 1.10-1.11 | 0.99-1.00 | 55.8 KB |
| sb516 | 1.07-1.11 | 0.98-1.01 | 55.8 KB |
| sb804 | 1.27-1.32 | 0.98-1.01 | 55.8 KB |
| sb768 | 1.27-1.31 | 0.99-1.02 | 55.8 KB |
| standard | 1 | 1 | 18.9 KB |

(The encoder's binary search over up to 512 levels and the bigger tables; the decoder is a
table lookup either way. Sizes are `size_of` on the 64-bit host.)

Scaled from the m7-bench measurement of `standard`'s encoder on the Teensy's M7 at 600 MHz
(19.2k cycles per mix-block mean, `c9afe5c3` on `switch-fast-bench`): sb540 ~21.2k (~35 µs),
sb516 ~20.9k, sb804 ~24.9k (~42 µs), sb768 ~24.8k cycles per block. Three sb540 encoders
~64k cycles = ~32 % of a 333 µs block (200k cycles) vs ~19 % for two `standard`. Decoder: about
`standard`'s (no M7 decoder number here to scale). Host ratios are not M7 timing (DTCM tables,
no data cache); `m7-bench` on `switch-fast-bench` can measure them with `osrf_codec::hq::fx`.
Memory: three HQ encoders ~167 KB of state; a pack decoder 55.8 KB (snapshots unchanged: no tables).

## PCM on the ~2 Mb/s carrier (calc)

Per block 16 samples a channel. Payload 632 bits less descriptor (8, one mix) + tag 8 + control 1
= **615 bits** (607 with a 16-bit descriptor). PCM has no codec state: no resync field.

| mode | codec bits/block | kb/s | left for FEC |
|---|---:|---:|---:|
| 16-bit stereo | 16 x 2 x 16 = 512 | 1536 | 103 (95) |
| 24-bit mono | 16 x 24 = 384 | 1152 | 231 (223) |
| 24-bit stereo | 768 | 2304 | does not fit (needs ~793 bits = ~2.4 Mb/s) |
| 18-bit stereo | 576 | 1728 | 39 (31) |

Example only: 16-bit stereo could put the top 4 bits of each sample (128 bits) plus descriptor
and tag under a (10, 9) BCH (90 parity bits; 144 + 90 = 234 <= 1023). One 16-bit stereo PCM mix
uses the carrier three sb540 mixes would. Zero codec delay (the 16+8 tree is 0.54 ms).

## Blind set

`~/Documents/codec_listen/hq_blind/`: frontier, wintercircle, creation (45 s) and synth (17 s,
from `emphasis_check`), each `<excerpt>_A..F.wav` shuffled per excerpt + `<excerpt>_REF.wav` +
`<excerpt>_ratings.txt`, README.txt. Lettered: `standard` (fx), sb540, sb804, sb768 (fx), aptX HD,
and the untouched excerpt as a hidden control. Keys in a separate folder:
`~/Documents/codec_listen/hq_blind_key/`. Clean link, codec only. Not yet rated.

## Open

- Jacob's ratings: does 540 audibly beat `standard`; does 804 beat 540; is 768 = 804 clean?
- Link modes / profiles for these (wider mode id, 3-mix layout, 79-byte payload, an `Fec` variant
  for (8,3) over bands 0-1, groups > 64 bits in `osrf_audio` if 804 is wanted).
- M7 cycles via m7-bench; BER through the real transport once a layout exists.
- 16-tap tree for the high-rate presets (+0.34 ms) if the ear finds the 16+8 tree's ripple.
- `standard` at loading 0.375 measured +1.2 / -0.5 / +1.8 dB segSNR (float): untested by ear.

## Reproduce

```
cargo codec-lab list | grep -E '540|516|804|768'
LAB_ONLY=sb372rs_m168_fx,sb540rs_m168_fx,sb804rs_m168_fx cargo codec-lab report in.wav
LAB_VS_TREE=1 LAB_BANDS=1 LAB_ONLY=... cargo codec-lab report in.wav
LAB_ONLY=sb768rs_m168_fx cargo codec-lab report in.wav --ber 0.001 --prot-bands 2 --bch-m 8 --bch-t 3
LAB_ONLY=sb540rs_m168_fx cargo codec-lab report in.wav --ber 0.001 --desc-bits 16
cargo codec-lab time in.wav --codecs sb372rs_m168_fx,sb540rs_m168_fx,sb804rs_m168_fx
```
