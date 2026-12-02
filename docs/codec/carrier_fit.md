# Codec profiles and how many mixes fit each carrier

Updated 2026-10-17. Sources: `core/link_mode` (link modes and per-block bits), branches `codec-hf-ship`
(new `standard`/`clear`), `codec-hq-presets` (HQ presets), `pcm-link` (PCM), `codec-quality` (`_ns`/`_nsl`),
the RT1176 capacity bench (`profiles/rt1176_audio_app/CAPACITY.md` §5, §6, branch `rt1176-cap-ns`),
the FPGA port (`docs/fpga/PLAN.md` §9, branch `fpga-port`), the cheaper `direct` codec (`docs/codec/direct_fast.md`,
branch `direct-fast`; emulated only), the cheaper sub-band codecs (`docs/codec/standard_fast.md`, branch
`standard-fast`; emulated, then measured on the bench 2026-10-17 and merged into `next`), the HQ link mode (`docs/codec/hq_modes.md`, branch `hq-modes`; emulated / estimated), listening decisions of 2026-10-17.

**Carrier space per 333 µs block** (3000 blocks/s): about **287 bits** for mixes on a ~1 Mb/s carrier
(Si4463 `dual_gapless`, FG23 4-GFSK 1 Mb/s); about **615 bits** on a ~2 Mb/s carrier (the
**provisional** 79-byte block less the 8-bit descriptor, the tag and the control bit: PCM's budget, 512 PCM bits + 103
spare; a stereo mix after the second also sends a 2-bit side-info field).  **2 Mb/s layouts built in sim** for
`standard` (`air-2m-quad`, `docs/link/air_2m_quad.md`): 4 x sb372hf_a stereo (592 plan bits) or 8 x sb192m_m168
mono (584), not run on a radio; the other 2 Mb/s counts are arithmetic.
"Bits/block" = codec bits + step-size resync + error correction for one mix. Mixes = floor(space / bits).

**Mixes per processor** (rack encoders on one M7 core; mono rows count mono mixes): the most mixes whose
worst block stays under 100 % of the 333 µs block, with that worst-block load in brackets. **M** =
measured on the VisionSOM; everything else is **estimated** (see Notes). Above ~90 % there is no room
for anything else on that core: fine on the RT1176, where control runs on the M4, but tight on a
single-core RT1062.

## Current

Sorted stereo first, then mono; each by codec rate.

| Codec (link mode) | Type | Codec rate | Bits/block per mix | Mixes on 1 Mb/s | Mixes on 2 Mb/s | RT1176 @798 MHz encode/decode cycles per block (mean) | Encode / decode time per block, RT1176 @798 MHz (block = 333 µs) | RT1062 / RT1176 @600 MHz | RT1176 @798 MHz | ECP5 LFE5U-25F (FPGA) | Status |
|---|---|---|---|---|---|---|---|---|---|---|---|
| sb324as (`range`) | stereo | 324 kb/s | 132 | 2 | 4 | 20,390 / 18,855; **`standard-fast`: ~14.5k / ~13.8k (emulated)** | ~18 / ~17 µs (fast code, emulated) | 4 (93 %); `standard-fast`: 5 (95 %) (emulated encoder) | 5 (86 %); `standard-fast`: 7 (98 %) (emulated encoder) | 8 (simulated, codec only) | Shipping (`next`); `standard-fast` merged 2026-10-17 (same bits) |
| **sb372hf_a** (`standard`) | stereo | 372 kb/s | 143 | 2 | 4 | 17,389 / 15,727; **`standard-fast`: ~12.2k / ~11.4k (emulated)** | ~15 / ~14 µs (fast code, emulated) | 4 (88 %); `standard-fast`: 5 (89 %) (emulated encoder) | **6 (96 %) M**; 5 = 86 % M (after the inline fix: 6 = 95 %, 5 = 85 %); `standard-fast`: 7 (91 %) (emulated encoder) | not built | Shipping (`next`). `standard-fast` merged 2026-10-17, on hardware: rack encode -17 %, Teensy pack decoder 127 -> 109 ‰, Pico decoder -25 %. `_nsc` noise shaper chosen to ship 2026-10-17 (encoder only; branch `ship-nsc`, not merged) |
| **sb372hf_c** (`clear`) | stereo | 372 kb/s | 143 | 2 | 4 | 17,386 / 15,728; **`standard-fast`: ~12.2k / ~11.4k (emulated)** | ~15 / ~14 µs (fast code, emulated) | 4 (88 %); `standard-fast`: 5 (89 %) (emulated encoder) | 6 (96 %); `standard-fast`: 7 (91 %) (emulated encoder) | not built | Shipping (`next`) for good-signal use; ~12 % more concealment at high BER. `standard-fast` merged 2026-10-17 (same bits). `_nsc` applies here too (`ship-nsc`) |
| sb384as_t8 (`low_latency`) | stereo | 384 kb/s | 136 | 2 | 4 | 19,764 / 17,995; **`standard-fast`: ~13.9k / ~13.0k (emulated)** | ~17 / ~16 µs (fast code, emulated) | 4 (93 %); `standard-fast`: 5 (94 %) (emulated encoder) | 5 (86 %); `standard-fast`: 7 (97 %) (emulated encoder) | 8 (simulated, codec only) | Shipping (`next`); `standard-fast` merged 2026-10-17 (same bits) |
| fb384 (`direct`) | stereo | 384 kb/s | 136 | 2 | 4 | 20,037 / 16,504; **`direct-fast`: ~12.4k / ~10.7k (emulated)** | ~16 / ~13 µs (fast code, emulated) | 4 (85 %); `direct-fast`: 6 (98 %) (emulated encoder) | 6 (93 %); `direct-fast`: 8 (96 %) (emulated encoder) | 8 (simulated, whole rack) | Shipping (`next`; fade issue open). `direct-fast` merged 2026-10-17, on hardware: rack encode -32 %, Teensy pack decoder 126 -> 95 ‰, Pico decoder -37 %. The 36 kHz band-drop variant was rejected by ear 2026-10-17 (crusty high-end resonance) |
| **sb528hq** (`high_quality`) | stereo | 528 kb/s | 181 | 1 | 3 | 20,908 / 18,564 model cycles (emulated; `standard` 19,580 / 17,857 on the same model) | ~16 / ~15 µs (estimate: model cycles scaled by `standard`'s fast-code ratio) | ~3 (~73 %) (estimate) | ~5 (~88 %) (estimate); the 3 HQ + 2 `standard` band rack ~85 % | not built | **High quality, chosen 2026-10-17** by ear (as good as 804 on every excerpt heard). Branch `hq-modes`, not merged; needs the ~2 Mb/s carrier for 3 mixes and the 10-bit codec at both ends; an RP2350 pack cannot run its carrier |
| sb768rs_m168 (HQ) | stereo | 768 kb/s | 285 | 1 | 2 | 21,953 / 18,772; **`standard-fast`: ~15.6k / ~13.7k (emulated)** | ~20 / ~17 µs (fast code, emulated) | 3 (77 %); `standard-fast`: 4 (83 %) (emulated encoder) | 5 (93 %); `standard-fast`: 6 (91 %) (emulated encoder) | not built | **Max quality, chosen 2026-10-17** (one mix a 1 Mb/s carrier; branch `hq-modes`, not merged) |
| **pcm** (16-bit, 48 kHz) | stereo | 1,536 kb/s | 512 + 96 BCH parity + 7 detection | 0 | 1 | (decode: est. ~20 % of a block worst case on RT1062; too slow for RP2350) | not measured | not measured | not measured | not built | Built, simulation only (`pcm-link`, behind the `pcm` feature) |
| sb168m (`range`, mono) | mono | 168 kb/s | 70 | 4 | 8 | 9,943 / 9,032; **`standard-fast`: ~7.3k / ~6.8k (emulated)** | ~9 / ~9 µs (fast code, emulated) | 8 (90 %); `standard-fast`: 10 (94 %) (emulated encoder) | 12 (99 %); `standard-fast`: 14 (97 %) (emulated encoder) | not built | Shipping (`next`); `standard-fast` merged 2026-10-17 (same bits) |
| sb192m_m168 (`standard`, mono) | mono | 192 kb/s | 71 | 4 | 8 | 9,838 / 8,838; **`standard-fast`: ~7.2k / ~6.6k (emulated)** | ~9 / ~8 µs (fast code, emulated) | 9 (99 %); `standard-fast`: 10 (93 %) (emulated encoder) | 12 (98 %); `standard-fast`: 14 (96 %) (emulated encoder) | 8 (simulated, codec only) | Shipping (`next`); `standard-fast` merged 2026-10-17 (same bits) |
| sb192m_t8 (`low_latency`, mono) | mono | 192 kb/s | 72 | 4 | 8 | 9,656 / 8,639; **`standard-fast`: ~7.0k / ~6.4k (emulated)** | ~9 / ~8 µs (fast code, emulated) | 9 (99 %); `standard-fast`: 10 (92 %) (emulated encoder) | 12 (97 %); `standard-fast`: 14 (95 %) (emulated encoder) | not built | Shipping (`next`); `standard-fast` merged 2026-10-17 (same bits) |
| fb192m (`direct`, mono) | mono | 192 kb/s | 71 | 4 | 8 | 9,982 / 8,502; **`direct-fast`: ~6.5k / ~5.8k (emulated)** | ~8 / ~7 µs (fast code, emulated) | 8 (90 %); `direct-fast`: 11 (97 %) (emulated encoder) | 12 (99 %); `direct-fast`: 15 (97 %) (emulated encoder) | 8 (simulated, codec only) | Shipping (`next`); `direct-fast` merged 2026-10-17 (same bits) |
| **sb264hqm** (`high_quality`, mono) | mono | 264 kb/s | 93 | 2 | 6 | 10,133 / 8,815 model cycles (emulated; `standard` mono 11,102 / 9,928) | ~8 / ~7 µs (estimate: scaled like `standard` mono's fast code) | ~as sb192m_m168 (estimate) | ~as sb192m_m168 (estimate) | not built | **HQ mono, chosen 2026-10-17** (less noisy than `standard`'s mono by ear; -24.0 vs -12.6 dB masked NMR). Branch `hq-modes`, not merged |

## Lab variants (encoder/decoder experiments)

| Codec | Same air as | What changes | Effect (masked NMR, lower is better) | RT1062 / RT1176 @600 MHz | RT1176 @798 MHz | ECP5 LFE5U-25F | Status |
|---|---|---|---|---|---|---|---|
| sb372hf_a_nsc | `standard` | cheaper `_ns` (order 4, γ 0.75, batched autocorrelation, refit every 64, integer feedback); decoder unchanged | within 0.06 dB of `_ns` | not measured; `standard-fast`: 4 (84 %) (emulated encoder) | **5 (93 %) M**, 0 misses; **6 at 102 % worst block, 3 misses of 20 000 halves M** (worst half 97.6 %; bench input feed still counted); encode +1.83k cycles on the board after the `update` inline fix (`codec-update-inline`; was +2.36k); `standard-fast`: 6 (92 %) (emulated encoder; 7 = 99 % from the 6-mix point, no margin) | integer twin `_nscx` wired into the FPGA codec (`fpga-hf-nscx`), bit-exact: 8 mixes fit the 25F at 98.5 % of logic cells, 80.8 MHz (need 73.7); 4 mixes 92 %; 45F 55 % | **Chosen to ship 2026-10-17** (the `ns` files sounded a little better than plain `standard`; `_ns`/`_nsc`/`_nsc2` sounded the same). Branch `ship-nsc` (from `codec-ns-cheap` / `codec-nsc-fx`), not merged. Keeps the noise-feedback structure of `ns_cheap.md`. CAPACITY.md §7 |
| sb372hf_c_ns / _nsl | `clear` | same as above for `clear` | similar | as `_ns` | as `_ns` (encode cost measured the same) | not built | `clear` gets `_nsc` with `standard` (`ship-nsc`) |

## Previous / outdated

| Codec | Codec rate | Approx. mixes, 1 Mb/s / 2 Mb/s | Notes |
|---|---|---|---|
| sb516rs_m168 | 516 kb/s | 1 / 3 | Superseded by `sb528hq` 2026-10-17 (lab HQ preset) |
| sb540rs_m168 | 540 kb/s | 1 / 3 | Superseded by `sb528hq` 2026-10-17 (lab 3-mix preset, rated good; -20.0 dB masked NMR vs 528hq -24.2) |
| sb804rs_m168 | 804 kb/s | 1 / 2 | Not used (2026-10-17): 67-bit groups do not fit the 64-bit group packing, no spare bit for detection; same as `sb768rs_m168` to 0.04 dB, which is Max quality |
| sb372hf_a_ns | 372 kb/s | 2 / 4 | Noise shaper (encoder only); not shipping 2026-10-17: `_nsc` sounds the same and is cheaper |
| sb372hf_a_nsc2 | 372 kb/s | 2 / 4 | `_nsc` at order 2; not shipping 2026-10-17: sounds the same as `_nsc`, costs about the same |
| sb372hf_a_nsl | 372 kb/s | 2 / 4 | `_ns` + step-size loading (decoder change, new profile family); not shipping 2026-10-17 |
| sb372rs_m168 | 372 kb/s | 2 / 4 | `standard` until 2026-10-15 (RT1176: 20,191 / 18,491 cycles). Mixes per processor: 4 (94 %) @600, 5 (87 %) @798; ECP5-25: 8 stereo, whole rack placed and simulated |
| sb372hf_b, sb372hf_1b | 372 kb/s | 2 / 4 | HF-study candidates |
| sb372rs, sb384as, sb372ms(_tr)(_m168), sb384ms(_t24/_nfc), sb384as_o14, sb372rs_m168_e07/_v1 | 372–384 kb/s | 2 / 4 | Earlier tuning steps |
| sb324ms | 324 kb/s | 2 / 4 | Replaced by sb324as |
| sb252ms | 252 kb/s | ~3 / ~6 | Lab low-rate stereo |
| sb576, sb480, sb384(_nfc) | 576 / 480 / 384 kb/s | 1 / 3, ~1–2 / ~4, 2 / 4 | Early fixed (non-M/S) allocations |
| sb192m, sb192m_m168_v1, sb168m, sb144m, sb132m, sb120m, sb96m | 96–192 kb/s | 4 / 8 (lower rates fit more) | Mono lab presets |

## Notes

- **2 Mb/s layouts (experimental, `air-2m-quad`).** `standard` on `[Stereo; 4]` (profile 0x0504) and `[Mono; 8]`
  (0x0505), behind `osrf-audio`'s `air-2m` feature: plays bit-exact through the runtime on a simulated 79-byte
  block, every mix.  More mixes in a block means more block failures at a high BER (one failed codeword loses the
  block for every pack): at 3e-3 four stereo mixes lose ~1.6x the blocks two do, eight mono ~1.7x what four mono lose
  (host sim, one seed; `docs/link/air_2m_quad.md` §4).  Not a product decision: launch is 2 stereo a carrier.
- **Encode / decode time column** = the cycles column (the fast code's where it is merged) divided by
  798 MHz; a block is 333 µs. Measured on the packs 2026-10-17 for `standard`: the Pico 2's decoder core
  takes 7,057 cycles a block (35 µs at 200 MHz); the Teensy pack's decoder runs at ~109 ‰ of its core.

- The 2 Mb/s column depends on a 2 Mb/s radio mode: FG23 2-GFSK 2 Mb/s (~2.1 MHz wide, ~3-5 dB less
  sensitive than 2-GFSK 1 Mb/s) or tuned 4-GFSK 2 Mb/s (~1.3 MHz, ~12 dB less sensitive). Direct-mode support
  at 2 Mb/s is still being worked out on the xG28 bench (2-GFSK works as async + host clock recovery).
- Outdated rows are estimated from codec rate, not measured.
- Rack capacity (RT1176 M7 @798 MHz, `standard`, measured): 4 stereo mixes 67 % worst, 6 stereo 96 % worst,
  8 do not fit (CAPACITY.md §5). With `_ns` (measured, §6): 4 stereo 76 % worst, 5 stereo 97.9 % worst (no misses;
  5 = two dual-stereo carriers + one single-stereo, as a rack would run it), 6 stereo does not fit. These include the
  bench's synthetic input feed (~15 % of a block at 3 carriers) and no control load; a real rack's input path cost
  is unverified.
- **How the per-processor counts are estimated.** Measured rack load with `standard` at 798 MHz (CAPACITY.md §5:
  2/4/6 stereo = 35.8 / 66.9 / 95.9 % worst) gives ~5.8 % fixed plus 15.0 % per stereo mix, of which 9.1 % is
  the encoder's worst block and ~6.0 % the rest (link, the bench's synthetic input feed, interrupts). Another
  codec's per-mix cost swaps in its own worst encode block from the same bench (CAPACITY.md §5); a mono mix
  takes half the non-codec share (4 mono mixes share a carrier). `_ns` uses its own measured 2/4/6 load
  (§6). The worst encode block of sb192m_t8, sb168m, fb192m, sb540 and sb516 was not logged and is taken
  from their mean scaled like their siblings'. A carrier holding fewer mixes than it can is counted as if
  its link cost were split per mix.
- **600 MHz** = the same cycles on a block of 200 k cycles instead of 266 k (all hot code and state in TCM,
  so the cycle counts do not depend on the clock). For the RT1062 (Teensy 4.x, single core) this is in line with
  its own budget built from cycles measured on the Teensy (4 stereo sb372rs_m168 at 84 % worst, CAPACITY.md §3;
  this table's estimate for the same case is 94 %, so the 600 MHz column leans conservative).
  An RT1176 run at 600 MHz was not measured.
- **Why 798 MHz, not 800.** The RT1176's ARM PLL makes 24 MHz × loop divider / 4 with an integer loop
  divider (`boards/rt1176/src/core_clock.rs`, NXP's `BOARD_BootClockRUN_800M` uses 133), so it moves in 6 MHz
  steps: 798 or 804. 804 is over the part's 800 MHz rating, so NXP's 800 MHz setting is 798.
- **ECP5 LFE5U-25F**: the FPGA port (`fpga-port`) runs one shared codec engine for 8 stereo mixes on 4 carriers
  (`rack_tx`): placed and routed on the LFE5U-25F at 85-87 MHz using 81 % of the LUTs, and real time with
  margin in simulation at 73.7 MHz, bit-exact at the radio pins in `standard` (sb372rs_m168) and `direct`
  (fb384). The other "simulated, codec only" presets were checked bit-exact for 8 mixes in the codec engine
  alone. Nothing has run on an FPGA board. The new sb372hf presets, the HQ presets, PCM and the noise shaper
  are not in the FPGA port; whether sb372hf is only a constants change there is unverified. 8 is the size the
  port was built for, not a measured ceiling.
