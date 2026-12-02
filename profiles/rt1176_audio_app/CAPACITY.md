# RT1176 M7 capacity: core clock, codec cycles, mixes per core

**Status (2026-10-15): code and images built, NOT run on the board.** Every number below marked
[RT1176] is still to be measured; the [RT1062] numbers are the Teensy 4.1's (branches
`m7-capacity-bench` and `switch-fast`), and the RT1176 column is a projection from them
[unverified]. The board run was stopped before it started: opening the RT1176's USB CDC port
(`/dev/cu.usbmodem11401` on 2026-10-15) to read its log or update it was refused by this
session's permission checks, so nothing here has touched the chip.

Branch `rt1176-capacity` (from `rt1176-flasher` c92cc4ba). Merged in: `codec-hf-ship` (the new
`standard` sb372hf_a and `clear` sb372hf_c, 0-bit bands), `codec-hq-presets` (the HQ lab presets
and their 10-bit fixed-point build, `osrf_codec::hq::fx`; one semantic conflict fixed, see the
merge commit) and `m7-capacity-bench` (`osrf-app-m7-bench`, the Teensy's capacity bench).

## 1. The part and the core clock

| | Value | Source |
|---|---|---|
| Module | VisionSOM-RT1176, ordered only as "800C" (800 MHz) | SoMLabs' ordering table (VisionSOM-RT117x datasheet) |
| Chip, inferred | MIMXRT1176**CVM8A** (industrial, M7 800 MHz) | the 800 MHz option; the consumer DVMAA (1 GHz) is not offered [unverified: chip label not read] |
| Rated M7 clock | 800 MHz in overdrive: VDD_SOC_IN 1.1-1.15 V, FBB required above 600 MHz when the FBB_DISABLE fuse is 0 | IMXRT1170IEC rev. 5, Table 11 "Operating ranges"; ordering-code figure (speed letter 8 = 800 MHz, A = 1 GHz) |
| Clock set | ARM PLL 24 MHz x 133 / 4 = **798 MHz**, M7 root = ARM PLL / 1 | NXP DFP 26.09.00 `clock_config.c` `BOARD_BootClockRUN_800M` |
| Core supply | DCDC VDD1P0 target 1.125 V (index 21), DCM mode | same; `fsl_dcdc.h` `kDCDC_1P0BuckTarget1P125V`, `DCDC_BootIntoDCM` |
| FBB | on when fuse word 7 bit 4 (FBB_DISABLE) is 0 | same; `PMU_EnableBodyBias(kPMU_FBB_CM7)` |
| SPEED_GRADING fuse | word 19 (0x930), M7 in bits 1:0: logged, encoding not published | spsdk 3.12 `mimxrt1166/fuses.json` (the RT1170's map) |

Code: `boards/rt1176/src/core_clock.rs` (`raise_m7`): DCDC to 1.125 V and DC_OK, FBB and WB_OK,
the M7 parked on the 24 MHz crystal, the ARM PLL powered down, set, locked (hold-ring-off 30 us),
the M7 moved onto it. Every wait has a 50 ms deadline on GPT1; a timeout leaves the M7 on the root
the ROM left and is logged. It refuses if the DCDC is setpoint-controlled (CTRL0 bit 31). The
VisionSOM's VDD_SOC_IN is taken to be fed by the RT1176's own DCDC_DIG (the SoM brings the
DCDC's 1.8 V out as VOUT-1V8; the SoM schematic is not public) [unverified].

Evidence the image logs at boot (to be captured): the report (fuses 7/16/17/18/19, DCDC CTRL0/
CTRL1 before and after, REG0, PMU_BIAS_CTRL2, ARM_PLL_CTRL before/after, M7 root before/after),
the M7 root by the CCM clock observer (`rate.rs`, every 10 s), and the core clock counted as DWT
cycles over 200 ms of GPT1 (the 24 MHz crystal), independent of the observer.

Caches: I-cache and D-cache on at boot. Code is in ITCM, data/stack/rodata in DTCM (imxrt-rt
config in `build.rs`; nothing runs or is read from the NOR after boot, DUAL_CORE_PLAN DC3); the
caches serve OCRAM only. The audio DMA buffers (`audio::DMA_AREA`, 4 KiB at 0x2024_0000) are MPU
region 0, normal non-cacheable; the rest of the map is the default (PRIVDEFENA). The USB update
turns the D-cache off (clean + invalidate) before the ROM writes the NOR.

## 2. The bench (`--features capacity-bench`)

`src/bench.rs`, after an 8 s window in which a USB update still lands (a panic or HardFault in
the bench image resets back into that window: the on-board debugger may be unplugged):

1. Per codec, one encoder + one decoder, 30 000 blocks (10 s) of `osrf-app-m7-bench`'s
   programme (it switches the adaptive stereo codecs' domain every 250 ms), states in DTCM:
   encode and decode cycles per block, mean / p99.9 / max (the max includes a domain switch).
   Codecs: standard sb372hf_a, clear sb372hf_c, old sb372rs_m168, mono sb192m_m168,
   low_latency sb384as_t8 (+ mono sb192m_t8), range sb324as (+ mono sb168m), direct fb384
   (+ mono fb192m), HQ sb540/516/768/804rs_m168 (10-bit build).
2. Link per carrier-block on the real transmit path (`mb::Carrier`: TxPump streamed step,
   ChaCha20-Poly1305, BCH, framing) for standard 2 stereo, direct 2 stereo, standard 4 mono,
   with the encode probe's split (put_group, tag, BCH, keystream).
3. Rack load against SAI1: 2/4/6/8 stereo standard mixes on 1-4 carriers, each 1 ms DMA half
   doing three blocks of every carrier, 20 s each: per-half and per-block cycles (mean, p99,
   p99.9, max), a 1 %-step histogram of the half, misses (work still running when the next half
   completed). The tone keeps playing from the DMA interrupt.

Not called: `osrf_app_codec_bench::run_with`. Its pipeline keeps ~190 KB of codec statics in
`.bss`, which with this image's other DTCM users does not fit the default 256 KB DTCM (the
FlexRAM split was not changed: a wrong split would leave a board with no debugger unbootable),
and its preset list predates sb372hf. The m7-bench runs are the same code as the Teensy's.

Build: `~/osrf_soak/bench_20261015_rt1176cap/build.sh` (both images; the bench image's stack is
48 KB since next's standard-fast and handoff-fix merges (56 KB no longer fit DTCM); its deepest
frame chain is 36.7 KB by disassembly, under 39 KB with a dyn codec call and an interrupt on top).

## 3. Mixes per core

Method (as `m7-capacity-bench`): the worst block is every stereo mix switching domain in the same
block, plus each carrier's worst link work, plus the per-block interrupt cost. At 333 us a block,
600 MHz = 200 k cycles, 798 MHz = 266 k cycles.

[RT1062] Teensy 4.1 at 600 MHz (states in DTCM, code ITCM), sb372rs_m168: mix-block 19.2 k mean,
25.8 k worst with a switch (after `switch-fast`); link 18.9 k mean, 21.0 k worst per carrier;
FlexIO TX interrupt 1.3 % of the core per carrier, SAI RX 2.1 % per stereo I2S line.
Per carrier of two stereo mixes, worst: 2 x 25.8 + 21.0 + 2.6 + 2 x 4.2 = 83.6 k; mean: 68.3 k.

| Stereo mixes | RT1062 @600 worst (mean) | RT1176 @798 worst (mean), projected [unverified] | RT1176 measured |
|---|---|---|---|
| 2 (1 carrier) | 42 % (34 %) | 31 % (26 %) | to run |
| 4 (2 carriers) | 84 % (68 %) | 63 % (51 %) | to run |
| 6 (3 carriers) | 125 % | 94 % (77 %) | to run |
| 8 (4 carriers) | 167 % | 126 % (103 %) | to run |

The projection assumes the same cycles per block as on the RT1062 (the same Cortex-M7, all hot
code and state in TCM) and scales only the clock; sb372hf_a's cycles vs sb372rs_m168's on the M7
are not measured yet (the alloc changes, the tree and predictors do not). With headroom (a worst
block under ~85 %): 4 stereo mixes per M7 at 798 MHz, against 4 at 82-84 % on the RT1062 at 600;
6 only if the worst case (every mix switching in one block) is avoided or measured lower.

## 4. To finish (needs the board's USB port)

1. `tools/rt1176_update.py <RT1176 port> audio_rt1176_798.bin`, read the log: the raise report,
   CCM_OBS M7 root (~798 MHz), the DWT count, then tone and loopback by ear.
2. The same with `audio_rt1176_cap.bin`: one full pass (~6 min), saved to this bench directory.
3. Fill the [RT1176] columns above and the per-codec table.

## 5. Measured on the VisionSOM (2026-10-15)

Images `audio_rt1176_798.bin` and `audio_rt1176_cap.bin` (6377f6ef) flashed over USB1 with
`tools/rt1176_update.py`; log in `~/osrf_soak/bench_20261015_rt1176cap/cap_run.{bin,txt}` (4 passes, 460 s).

- **Clock [measured]:** M7 798.06 MHz by CCM_OBS, 797.97 MHz counted by DWT against GPT1; I-cache and D-cache on.
  Fuse 19 (speed grading) reads 0x89; its encoding is unpublished, so the part grade is still inferred (800 MHz "800C").
- **Audio with the 798 MHz image [measured]:** 1000 halves/s, SAI1 frame rate 47999.9 Hz, codec up on attempt 1,
  no SAI/DMA errors; tone and loopback heard by Jacob on the earlier image (not re-checked by ear on this one).

Per-block codec cost (cycles per 333 µs block, mean / max; max as ‰ of a block):

| codec | encode mean / max | decode mean / max |
|---|---|---|
| standard sb372hf_a | 17389 / 24094 (90 ‰) | 15727 / 24807 (93 ‰) |
| clear sb372hf_c | 17386 / 24032 (90 ‰) | 15728 / 23116 (86 ‰) |
| old standard sb372rs_m168 | 20191 / 27506 (103 ‰) | 18491 / 26738 (100 ‰) |
| mono sb192m_m168 | 9838 / 12478 | 8838 / 11450 |
| low_latency sb384as_t8 | 19764 / 26993 | 17995 / 27007 |
| range sb324as | 20390 / 26919 | 18855 / 27944 |
| direct fb384 | 20037 / 22683 | 16504 / 19135 |
| HQ sb540 / sb516 | 21113 / 21028 mean | 18778 / 18777 mean |
| HQ sb768 / sb804 | 21953 / 22076 mean (max 30493 = 114 ‰) | 18772 / 18774 mean |

The new `standard` encodes ~14 % cheaper than the old one (0-bit top band skipped).
Link cost per carrier-block (put_group, tag, BCH, keystream): ~18.9k cycles mean for `standard` 2 stereo.

Real rack load, `standard`, paced by the SAI DMA (per block, all carriers; includes the bench's synthetic input feed
of ~16k cycles per carrier-block, so a real rack's input path replaces that line):

| stereo mixes (carriers) | mean | p99.9 | max | misses |
|---|---|---|---|---|
| 2 (1) | 26.4 % | 33.6 % | 35.8 % | 0 |
| 4 (2) | 52.7 % | 64.7 % | 66.9 % | 0 |
| 6 (3) | 79.1 % | 94.4 % | 95.9 % | 0 |
| 8 (4) | 105.7 % | 119.8 % | 121.4 % | overrun (18738 of 20000 halves) |

So on one M7 at 798 MHz: **4 stereo mixes with ~33 % headroom; 6 fit with ~4 % headroom and no control load**
(USB, network, UI must then go to the M4, DUAL_CORE_PLAN); 8 do not fit. Matches the §3 projection (63 % / 94 % / 126 %).
