# The radio's reference clock and the console clock (2026-10-11)

**Question:** D12 says that when the rack runs on a console's clock, the radio's reference comes
from the same clock, so the air rate follows the console with no sample-rate conversion anywhere.
The radio module drawn for the designer carries its own reference (Si4463: a 30 MHz TCXO; FG23: a
39 MHz crystal), and neither the module edge nor the M.2 carrier has a reference-clock pin. Which is
right?

**Answer: keep the radio on its own reference. Follow the console by trimming the radio's symbol
rate, not its carrier.** No reference pin is needed. One hardware change follows: the FG23 module
should use a TCXO, not a crystal.

## Why the carrier must not follow the console

The radio's reference sets the carrier frequency too, so a console clock that is off by x ppm
moves the carrier by x ppm.

- **The rules.** 47 CFR 74.861(e)(4): "The frequency tolerance of the transmitter shall be 0.005
  percent." 47 CFR 15.236: "The frequency tolerance of the carrier signal shall be maintained within
  ±0.005% of the operating frequency over a temperature variation of −20 degrees to +50 degrees C
  ..." (both read from the eCFR, 2026-10-11). 0.005 % is 50 ppm. A rack whose carrier followed
  whatever clock was plugged in could not guarantee that, since it depends on the console:
  - AES11 grade 2 references are ±10 ppm (from memory);
  - ordinary interface and network clocks can be tens of ppm.
- **Acquisition.** Raw 4-GFSK receive measured error-free over about ±15 kHz of offset (disclosure
  03, from the bench), about ±25 ppm at 600 MHz. That budget is shared by the rack's and the pack's
  references. A console tens of ppm off would eat it.
- **Phase noise.** A reference synthesised from a console-locked PLL is noisier than a TCXO, and
  that noise multiplies up to the carrier. This is unmeasured, but it is the usual reason radios
  keep their own TCXO.

## The method: carrier on the radio's TCXO, symbol rate trimmed to the console

In synchronous direct mode the radio makes the bit clock from its reference through a
numerically controlled divider:
- **Si4463:** `MODEM_DATA_RATE` holds symbol rate × TXOSR as an integer, with the NCO clocked from
  the reference. At 495 ksym/s × 10, one count is about 0.2 ppm.
- **FG23:** the modem has its own fractional transmit-rate setting, used through RAIL.

So the rack can keep the carrier crystal-accurate and move only the symbol rate.

1. **Internal clock** (as on the bench today): nothing changes. The rack's audio PLL is steered to
   the radio's bit clock (the TX buffer backlog held at its target), and the packs follow the air
   rate with their DAC trim (disclosure 08).
2. **Console clock:** the audio side runs on the console's clock, and the rack instead steers the
   radio's symbol rate. It measures the TX buffer backlog, or counts radio bit-clock edges against
   the console-locked audio clock, and nudges the data-rate setting a count at a time with a slow
   loop. That is the same kind of loop as the pack's DAC trim, pointed the other way. The packs
   follow exactly as before. The carrier never moves.
3. **Fallback if a radio cannot change its symbol rate smoothly while transmitting:** an
   asynchronous rate converter on the rack, on the mix outputs only. There are 4 stereo mixes, so
   8 channels, not every input, which is cheap. The rack already has a rate matcher
   (`core/audio/src/rate.rs`, a cubic interpolator) for foreign inputs. It costs a little latency
   (a fraction of a millisecond, to be measured). Keep its structure simple:
   no up-then-down-sampling chain, and a target buffer level that does not move with reception
   quality.

The air rate then equals the console's rate, so there is no sample-rate conversion in the normal
path, which was D12's goal. The only part that changes is the radio's reference.

## Verified, unverified, and what to test

- **Verified:**
  - the two regulation quotes above;
  - the Si4463 data-rate register format (the driver: `MODEM_DATA_RATE` = symbol rate × TXOSR);
  - the bench's current clocking (PLATFORM_PLAN.md, "Clocking and exact 48 kHz").
- **Measured 2026-10-11 (Si4463, open loop):** the Si4463 takes `MODEM_DATA_RATE` writes during
  continuous direct-mode transmit and the pack follows (Teensy rack with
  `OSRF_RACK_RATE_TRIM_TEST`, Pico 2 pack). A ramp of one count a second to +-50 counts
  (~+-10 ppm), two cycles: 1 missed block, no concealment or resync, air-to-take 442-507 us
  (per-second means) as the pack's trim lagged. 25-count steps (~5 ppm) every 10 s for ~200 s:
  no misses, no concealment or resync, air-to-take 426-543 us. Details in PLATFORM_PLAN.md D61.
- **Unverified, bench test owed:**
  - the same for the FG23 through RAIL. The xG28 kits on order (Series 2 config 8, the same
    direct-mode family) can test that;
  - the closed loop: rack audio on a fixed external clock, the symbol rate steered from the TX
    backlog, watching the pack's clock recovery, its concealment and the backlog.

## Hardware consequences (for the designer)

- **No reference-clock pin** on the module edge or the carrier. Each radio module keeps its own
  reference.
- **The FG23 module uses a 39 MHz TCXO (decided 2026-10-11; ECS-TXO-20CSMV4-390-CN-TR, hardware 52f45d5).**
  - **Why:** a crystal's tolerance plus temperature drift plus ageing, at both ends of the link
    (rack and pack), can exceed the ±15 kHz offset budget at 600 MHz, and it leaves less margin on
    the 50 ppm rule. How much the FG23's own frequency tracking (AFC) recovers in direct mode is
    unmeasured (on the Si4463, AFC feedback broke raw receive).
  - **Support:** the FG23's HFXO has an external-clock mode (`HFXO_CFG_MODE_EXTCLK` and
    `EXTCLKPKDET` in Silicon Labs' `efr32fg23_hfxo.h`; `cmuHfxoOscMode_ExternalSine` in emlib,
    gecko_sdk 4.4), so a TCXO on HFXTAL_I is supported. The datasheet's input-level spec was not
    read: Silicon Labs blocks our download.
  - **Cost:** a TCXO draws about 1-2 mA (typical, from memory). A two-radio pack pays 2-4 mA
    against 3.7-5.1 mA receive current per FG23 (D56). That is battery life on the pack.
  - **Alternative:** a tight crystal (about ±10 ppm, low drift), with the FG23's AFC measured in
    direct mode on the xG28 kits first.
  - The Si4463 module already has a TCXO.
- **Rack:** nothing changes on the mainboard. The clock generator locks the audio clocks to the
  chosen source; nothing goes to the radio slots.
