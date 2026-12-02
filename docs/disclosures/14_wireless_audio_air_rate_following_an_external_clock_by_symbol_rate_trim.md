---
title: "Wireless audio air rate following an external clock by symbol-rate trim: a transmitter whose radio keeps its own clean reference for the carrier while a slow loop trims the radio's numerically controlled symbol rate to an operator-selected console clock, with per-input lock indication and receivers that follow the air rate by trimming their own DAC clock, so that no sample-rate conversion occurs in the normal path"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Digital wireless audio links, in particular wireless in-ear monitor (IEM) systems in which a
transmitter takes audio from a mixing console (analog, or over a digital console link, an audio
network or an AES-standard digital interface) and sends one or more mixes to body-worn receivers
with a latency of a few milliseconds. More specifically: the clocking of the whole chain, from the
console's sample clock through the transmitter's converters and radio to the receiver's DAC, when
the transmitter's radio carrier must stay on a precise reference of its own.

## Background and problem

A digital wireless audio chain has at least four clocks: the source's sample clock (the console's,
when the audio arrives digitally), the transmitter's converter and processing clock, the radio's
symbol clock, and the receiver's DAC clock. Wherever two adjacent clocks are independent, the
stream either runs into an overflow or underflow, or a sample-rate converter (SRC) must sit between
them. SRCs cost latency (their reservoir and filter), processing and, at a small level, audio
quality, and each one is a place where the timing of the chain can wander.

Digital consoles solve the same problem internally: each has a clock-source setting (internal,
a network or digital link, word clock), derives everything it sends from that one clock, and
refuses, flags or converts inputs not locked to it. A wireless transmitter fed by a console is in
the same position, with the extra clock of the radio.

The obvious way to put the radio into the console's clock domain is to derive the radio's reference
oscillator input from a clock generator locked to the console. That moves the carrier as well: a
transceiver synthesises its carrier from the same reference that sets its symbol rate, so a console
clock that is off nominal by x ppm moves the carrier by x ppm. This is not acceptable, for three
reasons:

- **Frequency tolerance.** Wireless microphone and in-ear transmitters in the United States must
  hold their carrier within 0.005 percent of the operating frequency (47 CFR 74.861(e)(4): "The
  frequency tolerance of the transmitter shall be 0.005 percent"; 47 CFR 15.236: within ±0.005 % of
  the operating frequency over -20 to +50 degrees C). 0.005 % is 50 ppm. A transmitter whose
  carrier followed whatever clock was plugged into it could not guarantee that, since the error
  would depend on the console and its interface: ordinary interface and network clocks can be tens
  of ppm from nominal.
- **The receiver's offset budget.** A receiver acquires and decodes only within a limited carrier
  offset. In the embodiment below, raw 4-GFSK receive was measured error-free over about ±15 kHz of
  carrier offset (with a pseudo-random test sequence in raw direct mode), which is about ±30 ppm at
  500 MHz and about ±25 ppm at 600 MHz. That budget is shared by the transmitter's and the
  receiver's reference errors. A console clock tens of ppm off would use it up.
- **Phase noise.** A reference synthesised by a PLL locked to a recovered console clock is in
  general noisier than a temperature-compensated crystal oscillator (TCXO), and the reference's
  phase noise is multiplied up to the carrier. (This reason is not measured in the embodiment; it is
  the usual reason radios keep their own TCXO.)

The opposite arrangement, a radio on its own crystal and a rate converter between the audio and the
air, keeps the carrier clean but puts an SRC in the path of every console-clocked signal.

## Summary

- The transmitter (a rack unit, "the rack") has one **clock-source setting**, chosen by the
  operator and persisted with a boot default: **internal**, or **any digital input module that
  recovers a clock** (a console's personal-monitor link, AES50, an A2B console link, an audio network
  module, word clock).
- **The radio keeps its own clean reference** (a TCXO on the radio module), which sets the carrier
  frequency. The carrier is never derived from the console's clock and never moves with it. No
  reference-clock line runs from the host to the radio.
- **With the internal clock selected**, the rack's own audio clock is steered to the radio's bit
  clock by holding the backlog of the buffer between audio capture and the radio at a target. Audio
  and air are one clock domain, set by the radio's TCXO.
- **With a console or other external clock selected**, the audio side runs on that clock, and the
  rack instead **trims the radio's symbol (data) rate** with a slow loop, using the transceiver's
  numerically controlled data-rate setting. The loop measures the transmit backlog, or counts the
  radio's bit-clock edges against the audio clock. On the example transceiver the data-rate register
  holds symbol rate times transmit oversampling ratio as an integer; at 495 ksym/s and an
  oversampling ratio of 10, one count is about 0.2 ppm of symbol rate. The air's symbol and block
  rate then equals the console's rate while the carrier stays on the TCXO.
- **Receivers follow the air rate by trimming their own DAC master clock** so that the locally
  measured time from a block's arrival on air to its take by the output holds a fixed setpoint. No
  timestamp or clock phase is sent, and nothing is sent back to the transmitter.
- **There is no sample-rate conversion in the normal path**: with a locked source, the console's
  clock sets the converter rate, the air's symbol and block rate and, by the receivers' trim, the
  listener's DAC rate.
- **Each digital input reports lock**, shown beside the input in the channel picker and the status
  bar. **An input not locked to the selected source is silent** in the router unless its routed
  channels pass through a per-channel rate converter.
- **Fallback**, for a radio that cannot change its symbol rate smoothly while transmitting: one
  asynchronous rate converter on the rack's **mix outputs only** (not on every input), a cubic or
  polyphase interpolator with a fixed target buffer level.

## General form of the method

1. Provide a transmitter with a clock-source setting whose values are an internal reference and
   each digital input that can recover a clock from its incoming stream; store the operator's choice
   with a boot default.
2. Provide the radio with its own reference oscillator, of a stability that keeps the carrier
   within the applicable frequency tolerance and within the receivers' acquisition offset budget.
   Synthesise the carrier from that reference only. Do not derive the radio's reference from the
   selected audio source.
3. Use a radio whose transmit symbol rate is set by a numerically controlled divider, accumulator
   or fractional rate setting clocked from its reference, writable by the host, with a resolution of
   a fraction of a ppm (or a few ppm at most) of the symbol rate.
4. Configure the radio so that, at the nominal symbol rate, audio-carrying blocks leave it at the
   audio sample rate divided by the samples per block. Pace the transmitter's block production by
   the radio's own bit or symbol clock (back-pressure on a short transmit buffer).
5. Measure the rate difference between the audio domain and the air: either the backlog of the
   buffer between audio capture and the radio (it drifts at the rate difference), or the count of
   the radio's bit or symbol clock edges over a known number of audio frames compared with the
   nominal count.
6. If the internal reference is selected: steer the transmitter's own audio clock (its audio PLL or
   clock generator) with a slow loop so that the measured difference is held at zero (the backlog at
   its target). Audio and air are then one domain on the radio's reference.
7. If an external (console) clock is selected: run the audio clock generator and every converter
   and clock-slave module on that clock, leave the carrier untouched, and steer the radio's symbol
   rate setting with a slow loop, in small steps (one count of the setting, or a few, per update),
   so that the measured difference is held at zero. The air's symbol and block rate then equals the
   console's sample rate times a fixed ratio.
8. For every digital input, obtain a lock state (from a lock line, a status register, or a rate
   measurement against the selected clock); show it per input; treat an input not locked to the
   selected source as silence in the router.
9. Optionally, route individual channels of a foreign-clocked input through a per-channel
   asynchronous rate converter into the selected clock domain, and report the converter's tracked
   frequency offset as a "sync" part of that input's lock indication. Never convert channels of the
   selected source.
10. At each receiver, measure on the receiver's own time base the time from each block's arrival
    from the radio to its take by the output stage, and trim the frequency of the receiver's own
    converter master clock so that this time holds a fixed setpoint; take any timeline steps only
    while the output is held silent. Use no timestamp or clock information from the transmitter,
    and send nothing back to it.
11. If the radio cannot change its symbol rate without disturbing the transmission, keep its
    symbol rate fixed instead, and place one asynchronous rate converter between the selected clock
    domain and the radio's rate on the transmitter's mix outputs only (after mixing, so its channel
    count is the number of transmitted channels, not the number of inputs), built as a fractional-
    position interpolator (cubic, or polyphase) read from a small reservoir whose fill is held at a
    fixed target.
12. Result: with a locked source, the console's sample clock sets the transmitter's converter rate,
    the radio's symbol and block rate and the receivers' DAC rate, with no sample-rate conversion in
    the normal path, while the carrier stays on the radio's own reference.

**Each of the following is also disclosed on its own and in any combination:**

- Keeping a wireless audio transmitter's carrier on the radio's own reference oscillator while the
  air's symbol rate follows an external audio clock, by trimming the radio's numerically controlled
  symbol-rate setting.
- Trimming a transceiver's transmit data-rate register (a value equal to symbol rate times transmit
  oversampling ratio, clocked from the reference) live, by single counts, as the actuator of a
  clock-following loop.
- Measuring the error of that loop from the backlog of the transmit or capture buffer that the
  radio's bit clock drains, or from counting the radio's bit-clock edges against the audio clock.
- Switching, with the clock-source setting, between two loops: steering the audio clock to the
  radio (internal source) and steering the radio's symbol rate to the audio clock (external source).
- Explaining and enforcing the choice not to derive the carrier from a console clock: the carrier
  tolerance (50 ppm) and the receivers' acquisition offset budget are guaranteed by the radio's own
  TCXO regardless of the console.
- A clock-source setting on a wireless audio transmitter whose choices are the internal reference
  and every clock-recovering input module present, discovered at boot from the modules' ID memories.
- A lock indicator per digital input, shown beside the input in the channel picker and the status
  bar, with unlocked inputs silent in the router.
- Allowing a foreign-clocked input only through a per-channel rate converter on the channels
  actually routed, never on all channels of a many-channel input, and using the converter's tracked
  offset as part of the lock indication.
- Choosing the radio's nominal symbol rate so that blocks carrying audio leave at exactly the audio
  block rate, so that holding the symbol rate locked to the audio clock makes the air an exact
  multiple of the audio clock.
- Pacing the transmitter's encoder by the radio's bit clock (back-pressure on a short transmit
  buffer) rather than by a separate timer.
- A receiver that follows the air rate by trimming its DAC clock to a fixed arrival-to-take
  setpoint, without an SRC and without any return channel, so that a symbol-rate trim at the
  transmitter reaches the listener's DAC.
- As a fallback only, one rate converter on the transmitter's mix outputs (not its inputs), with a
  fixed target fill, a fractional-position interpolator and no up-then-down-sampling chain.
- Making network and AES50-class input modules clock followers of the transmitter, so that only
  always-master console links ever need to be the clock source or be converted.
- A radio module with no reference-clock input on its host interface, because the host never needs
  to supply one.

## Detailed description (one embodiment)

The following is one example of the general form.

### 1. Clock domains in the embodiment

```
  EXTERNAL SOURCE SELECTED
  console --(digital link)--> input module --recovered clock--> clock generator --> MCLK, BCLK, FCLK
                                  |                                                   |
                                  +--LOCK--> host                                     v
                                  +--TDM audio--> capture ring <--------- converters, modules
                                                       |
                                                       v  (drained at the air's pace)
  radio module: TCXO --> carrier synthesiser (fixed)   encoder --> transmit buffer --> radio
                    \--> data-rate NCO --> bit clock ------------------------^
                               ^
                               | one count at a time
                         rate loop (backlog, or bit-clock edges vs audio clock)

  INTERNAL SOURCE SELECTED
  radio TCXO --> data-rate NCO (fixed) --> bit clock --> drains the capture ring
                                                          |
                                         backlog loop ----+--> audio PLL (transmitter's own)

  BOTH: receiver trims its DAC clock to hold air-to-take at a setpoint
```

| Item | Embodiment value |
|---|---|
| Audio sample rate | 48 kHz |
| Converter master clock | 24.576 MHz (512 x 48 kHz); module TDM bit clock 12.288 MHz |
| Radio reference | the radio module's own 30 MHz TCXO (sub-GHz transceiver of the Si4463 class) |
| Air | 330-bit blocks (16 sync + 8 header + 304 payload + 2 guard), 4-GFSK, 165 symbols per block |
| Symbol rate | 495.000 ksym/s nominal (990 kbit/s), so 3000 blocks a second |
| Audio per block | 16 samples per channel = 333.3 µs = 48 000 / 3000 |
| Data-rate setting | 24-bit register = symbol rate x TXOSR = 4 950 000 at TXOSR 10 |
| Data-rate resolution | 1 / 4 950 000 = about 0.2 ppm per count |
| Carrier | synthesised from the TCXO only; not touched by any clock loop |

### 2. The clock-source setting

The setting's values in the embodiment are `internal`, the two console personal-monitor link
inputs (A and B), `aes50`, the A2B console link, the audio-network module and `wordclock`. It is a
setting of the rack that the operator changes, with a boot default in the unit's build profile.
Boot discovery reads the input modules' ID memories (the slot contract is described in its own
disclosure), so the choices can be limited to the internal reference plus the clock-recovering
modules actually present. (This part is a design: the setting, the clock generator and the digital
input modules are specified but not yet built; the bench transmitter has one clock and no digital
input, see section 6.)

When a digital input is selected:

1. The module recovers its stream's clock and presents a recovered master clock to the host's clock
   generator, and drives its slot's bit and frame clocks.
2. The clock generator locks to the recovered clock; the host waits for the module's LOCK before
   declaring the source good.
3. Every clock-slave module (for example an analog input module's ADC, an analog output module's
   DAC) receives master, bit and frame clocks from the generator.
4. The radio is not given any clock. The host starts the symbol-rate loop of section 4.

When `internal` is selected the generator runs from the host's internal reference (or the
transmitter's audio PLL is the root) and the host runs the audio-clock loop of section 6 instead of
the symbol-rate loop. A unit with no digital input module behaves as `internal`.

The radio slot's host interface carries no reference-clock line: each radio module keeps its own
reference, and nothing goes from the host's clock generator to the radio slots.

### 3. Why the carrier stays on the radio's TCXO

The transceiver's carrier synthesiser and its modem are both clocked from the one reference. If the
reference followed the console, any fractional deviation of the console's clock would appear on the
carrier: at 500 MHz, 10 ppm is 5 kHz; 30 ppm is 15 kHz, the whole measured error-free offset range
of the receiver in raw 4-GFSK. The carrier tolerance (0.005 %, 50 ppm) and the offset budget are
shared between the transmitter's and the receivers' references, and neither can be guaranteed when
the console sets the carrier. The radio therefore keeps a TCXO, and only its symbol rate, a purely
digital quantity in the modem, is made to follow the console. A change of symbol rate by a few tens
of ppm changes the occupied bandwidth by the same tiny fraction and leaves the carrier where it is.

### 4. The symbol-rate trim (external source; design, bench test owed)

**The actuator.** In synchronous direct transmit the transceiver makes the bit clock that it
supplies to the host, and the symbol timing of its modulator, from its reference through a
numerically controlled oscillator. The modem's data-rate property holds the symbol rate times the
transmit oversampling ratio (TXOSR, 10, 20 or 40) as a 24-bit integer, and the NCO mode property
holds the TXOSR code and the reference frequency in hertz:

```
MODEM_DATA_RATE    = symbol_rate * TXOSR              (24 bits)
MODEM_TX_NCO_MODE  = (TXOSR_code << 26) | f_ref_hz      (TXOSR_code: 0 = x10, 2 = x20, 1 = x40)

nominal: 495 000 sym/s * 10 = 4 950 000  ->  1 count = 1 / 4 950 000 = 0.202 ppm
```

The host writes the data-rate property (the seven bytes of data rate and NCO mode in one property
write) with a value one count above or below the current one to move the symbol rate, and with it
the bit clock and the block rate, by about 0.2 ppm. A second radio family (an EFR32-series sub-GHz
system-on-chip used as the alternative radio) has a fractional transmit-rate setting in its modem
that is used the same way.

**The error measurement.** The audio side runs on the console's clock: blocks of 16 samples per
channel arrive in the capture ring at exactly 3000 per second of console time. The radio's bit
clock drains them through the encoder and a short transmit buffer at the air's pace. Either of two
measurements gives the rate difference:

- **Backlog.** The capture-ring (or transmit-buffer) backlog drifts at the difference between the
  console's block rate and the air's block rate. In the embodiment one ppm of difference moves the
  backlog by about 0.096 words a second. The loop reads the lowest backlog in each look interval,
  so that the burstiness of capture (several words per interrupt) does not bias it.
- **Edge count.** The host counts the radio's bit-clock edges over a window of N audio frames of
  the console-locked clock. The nominal count is N x 990 000 / 48 000 = N x 20.625 bits (330 bits
  per 16-sample block). The relative difference between the measured and nominal count, in ppm,
  divided by 0.202 is the correction in data-rate counts.

**The loop** is arranged as the same kind of slow loop as the internal-source loop of section 6 and
the receivers' DAC trim (section 7), pointed at the radio instead of an audio clock:

```
every look interval:
    e := measured error (backlog minus target, in words; or edge-count error, in ppm)
    integ := clamp(integ + KI * e * interval, -I_MAX, I_MAX)
    want  := base_counts + round((KP * e + integ) / 0.202)    # counts; audio ahead of air: speed the air up
    step  := clamp(want - current_counts, -1, +1)            # one count per update
    if step != 0: write MODEM_DATA_RATE = current_counts + step
```

The sign is the reverse of the internal loop: there a high backlog (audio ahead of the air) slows
the audio clock; here it speeds the radio up. Moving one count per update keeps each step at about
0.2 ppm, which is intended to be small enough for the receivers' clock recovery and DAC trim to
follow without a resync (unverified, see below).
The carrier frequency registers are never written by this loop. The gains, look interval and range
of the external-source loop have not yet been set on the bench; the internal loop's values
(section 6) are the starting point, and the range is bounded by what the receivers' DAC trim can
follow.

**Verification owed.** It is not yet verified whether the transceiver applies a change of its
data-rate property during continuous synchronous direct-mode transmit without a glitch (a property
write in the transmit state might only take effect at the next state change), nor whether the
second radio family does. It is also not yet measured how quickly the receivers' clock recovery
follows a step of a few tenths of a ppm (they already track the transmitter's crystal). The bench
test is: transmitter on a fixed external clock, the data rate nudged by plus or minus one count a
second, watching the receiver's clock recovery, its concealment and the transmit backlog. If the
radio cannot change its rate smoothly, the fallback of section 9 is used.

**Transmit pacing.** The transceiver runs in synchronous direct transmit and supplies the bit
clock; the host's bit port counts its edges and back-pressures the encoder through a transmit
buffer kept a few words long (8 words ahead of the air). With the symbol rate locked to the console,
one audio block of 16 samples per channel is captured in exactly the time the radio takes to send
one block, and the transmit path of a locked source contains no rate converter.

### 5. Lock indication and unlocked inputs

- **Lock source.** Each input slot has a LOCK line driven by the module (an AES3-type receiver's
  error/lock output on a console-link module; tied high on an analog module, which is always a
  clock slave). Modules with a control processor (A2B, network audio, AES50) also report lock in a
  status register over the slot's control bus.
- **Display.** The user interface shows each input's lock state beside the input in the channel
  picker and in the status bar.
- **Routing.** The router treats an unlocked input as silence.
- **Same console, different links.** Two inputs from the same console (for example its
  personal-monitor port and its stage-box link) are synchronous by construction. Inputs from a
  second console are not: the rule is that they are silent until the operator chooses one of them
  as the clock source, or a rate converter is placed in their path.
- **Followers.** Network-audio and AES50-class modules can be made clock followers of the rack
  (they take the rack's clock rather than impose their own), which leaves only always-master
  console links (a personal-monitor stream, an A2B console link) as sources that must be the clock
  source or be converted. Those come from one console in practice.

**Per-channel rate conversion for foreign inputs.** A software asynchronous rate converter on the
routed channels of a foreign-clocked input is a small cost (the router uses a few channels per mix);
converting all 16 channels of a console link is not offered. It is the same converter as in
section 9, and its tracked offset in ppm is the "sync" half of that input's lock indication. On a
larger unit the converter is arranged as a small fixed block per channel in the unit's FPGA, per
slot, or a hardware SRC per stereo pair where the processor's budget does not allow software
conversion. The converter is in the audio path of a foreign input only; the clock path (source,
generator, converters, symbol-rate loop) contains no rate converter.

### 6. Internal source: the audio clock steered to the radio (built and measured)

With the internal source, the radio's TCXO sets the air rate and the transmitter's audio clock is
steered to it, which makes audio and air one clock domain without a rate converter. This is the
arrangement of the bench transmitter.

- The transmitter's serial audio port is the I2S master, clocked from the processor's audio PLL
  (a fractional-N PLL whose numerator can be written live without relocking; one count is about
  0.035 ppm). The audio source (a USB audio bridge on the bench) follows as an I2S slave.
- The block pump takes one block from the capture ring per audio period, at the air's pace. The
  ring's backlog therefore drifts with the difference between the audio PLL and the radio's TCXO
  (one ppm moves it about 0.096 words a second).
- Every 0.5 s a loop reads the backlog's lowest point over the interval and steers the audio PLL:

```
every 0.5 s:
    m := lowest capture-ring backlog this interval (words)
    if no blocks were taken yet: skip
    e := m - TARGET                       # TARGET = 8 words
    integ := clamp(integ + 0.05 * e * 0.5, -300, 300)
    adj := clamp(-(2.6 * e + integ), -500, 500)   # ppm; backlog high = audio ahead of the air: slow it
    set audio PLL to base_ppm + adj
```

  The proportional gain (2.6 ppm per word) gives a time constant of about 4 s. A target of twelve
  was used first; 8 let the feed find the ring empty a few times a second when the capture
  interrupt delivered 16 words at a time, and was kept once the interrupt delivered 2 words.
- Measured: the whole link, transmitter capture to receiver output without converters, 1.89 plus
  or minus 0.11 ms over 10 paired runs with the transmitter as I2S clock master.

The external-source loop of section 4 is the same loop with the actuator moved from the audio PLL
to the radio's data-rate setting and the sign reversed.

### 7. The receivers follow the air rate

Each receiver (a body-worn pack) recovers nothing from the transmitter except the blocks
themselves. It is described in detail in its own disclosure; in short:

- It records on its own cycle counter the time each block's last bit came off its radio ("air"),
  and the time its output stage takes that block for the DAC ("take").
- A slow loop (one look every 0.5 s) trims the frequency of the receiver's own DAC master clock
  (a fractional divider on the master-clock output, or an audio PLL numerator, in the embodiment)
  so that the mean air-to-take time holds a fixed setpoint configured per build (315 µs on the
  bench pack), with a dead band, a feed-forward of the clock difference fitted from the drift
  (clamped to ±150 ppm in that embodiment), and a guard that slows the clock when the margin before
  a take nears zero.
- At start-up and after each resync it holds the output silent, steps the timeline by whole
  silent blocks or dropped frames to the setpoint, then fades in.
- It uses no timestamp and no clock phase from the transmitter, and sends nothing back.

Because the air's block rate is the selected source's sample rate divided by 16, whether set by the
TCXO (internal) or by the symbol-rate trim (external), the receiver's trimmed DAC clock ends up at
the source's sample rate: the console's clock reaches the listener's DAC through the air with no
sample-rate conversion, and the carrier the receiver tunes to never moves.

### 8. The radio's reference in the embodiment

The first radio module (Si4463 class) already carries a 30 MHz TCXO. For the alternative radio
family (a 39 MHz reference), a TCXO in place of a crystal is recommended in the design, because a
crystal's tolerance, temperature drift and ageing at both ends of the link (transmitter and
receiver) can exceed the ±15 kHz offset budget at 600 MHz and leave less margin to the 50 ppm rule.
That chip's high-frequency oscillator has an external-clock (sine) input mode, so a TCXO can drive
it. How much that chip's own frequency tracking recovers in direct mode is unmeasured. The choice
between a TCXO and a tight crystal (about ±10 ppm, low drift) on that module is not yet decided.

### 9. Fallback: one rate converter on the mix outputs

If a radio cannot change its symbol rate smoothly while transmitting, the symbol rate stays fixed
on the radio's TCXO and one asynchronous rate converter is placed on the rack's **mix outputs**,
between the console-clocked mixes and the radio's rate. Placing it after mixing means its channel
count is the number of transmitted channels (8 for four stereo mixes), not the number of inputs.
The converter in the embodiment (it already exists for foreign inputs):

| Item | Value |
|---|---|
| Structure | a per-channel reservoir of 256 samples, read at a fractional position through a cubic (Hermite) interpolator, four multiply-adds per output sample per channel; not an up-then-down-sampling chain |
| Ratio | from counting source samples against output samples: used after 256 blocks, frozen after 2^16 blocks (about 22 s, about 15 ppm resolution); afterwards a slow integrator follows the residual and crystal drift |
| Fill loop | holds the fill after each pull at a fixed 20 samples (48 during acquisition), with a low-passed fill error (1/64 per block) and small gains (1e-3, then 1e-4 during acquisition, then 1e-5), so the 16-sample input granularity does not modulate the ratio |
| Range | plus or minus 2 % of ratio |
| Target | fixed; it does not move with reception quality or any other link condition |

Its latency is a fraction of a millisecond (the fill target); the exact figure in this position is
not yet measured.

**Alternatives not used.** Deriving the radio's reference, and so the carrier, from the console
clock; a timestamp or clock phase carried in the stream to steer the receiver; any adjustment of the
transmitter's clock or symbol rate from receiver feedback; a return channel; an SRC or resampler
between the receiver's decoder and its DAC; a receiver setpoint or converter target that moves with
reception quality; a converter built as an up-sampling then down-sampling chain; a rate converter on
every input.

## Variants and alternative embodiments

- **Transceivers.** In other embodiments the radio is any transceiver or modem whose transmit symbol
  timing comes from a programmable divider, accumulator or rate register: other sub-GHz FSK/GFSK
  transceivers (Si446x, Si4460-4468, EFR32 Series 2 sub-GHz SoCs, CC1200/CC1310/CC1352-class, AX5043,
  ADF7030, S2-LP, SX1262-class in FSK mode), 2.4 GHz proprietary-mode radios, an OFDM, TDMA or
  single-carrier modem on an FPGA or DSP whose sample clock passes through an NCO, or a software
  radio whose DAC sample rate is fixed and whose symbol timing is produced by an interpolating
  resampler in the modem; 2-FSK, 4-FSK, GFSK, MSK, PSK, QAM or OFDM; symbol rates 50 ksym/s to
  20 Msym/s; block lengths 64-4000 bits; 16-192 kHz sample rates; 4-256 samples per block.
- **Trim actuators.** In other embodiments the symbol rate is trimmed through a data-rate register
  (any width, any oversampling ratio), a fractional-N or fractional divider on the modem clock, an
  NCO or phase accumulator increment, a direct digital synthesiser (DDS) producing the symbol or
  sample clock, an interpolator or Farrow resampler inside the modem whose ratio is set by the host,
  a programmable clock generator feeding only the modem's sample clock (not the synthesiser), or by
  inserting or deleting oversampling ticks; resolutions 0.001-5 ppm per step; steps of one count
  or several per update; the carrier stays on a TCXO, OCXO, MEMS oscillator, tight crystal or
  GNSS-disciplined reference in every case.
- **Loop types.** In other embodiments the loop is P, PI, PID, a second-order PLL, a frequency-
  locked loop, a Kalman or least-squares estimator of the rate difference, a bang-bang loop of one
  count per interval, or a counted-ratio estimate followed by a slow integrator; with feed-forward
  of a fitted drift; look intervals 0.01-10 s; slew limits of one count per update to many; ranges
  ±10 to ±2000 ppm; with a dead band; with a separate acquisition mode of higher gain.
- **Measurement methods.** In other embodiments the error is the capture-ring backlog, the transmit
  FIFO fill, the encoder's queue depth, the count of radio bit, symbol or block clock edges against
  the audio word clock or master clock over a window, a timer capture of the radio's bit clock
  against the audio frame clock, the phase of the radio's block strobe against the audio block
  strobe, or the recovered clock's frequency measured directly against the radio reference; the
  minimum, mean or median over the interval.
- **Mode switching.** In other embodiments both loops run at once with the selected source deciding
  which is the master; the transmitter switches loops with a hold-silent and re-centre of the data
  rate when the source changes; the symbol rate is reset to nominal when the internal source is
  selected; the transmitter falls back to the internal source (and the audio-clock loop) when the
  selected input loses lock.
- **Sources.** In other embodiments the selectable sources include any digital audio input
  (AES3/AES-EBU, S/PDIF, ADAT, MADI, AES50, A2B, AES67, RAVENNA, Dante, AVB/Milan, a console's
  proprietary personal-monitor or stage-box link, USB audio as a clock master), word clock, a video
  reference (black burst, tri-level), a PTP grandmaster over a network port, GNSS time, or the clock
  of another transmitter in a multi-unit system; the internal reference is a TCXO, an OCXO, a VCXO,
  a MEMS oscillator or a crystal; the setting may be automatic (first locked input in a priority
  list) as well as manual, with the manual choice overriding.
- **Clock generator.** In other embodiments the audio clock generator is a fractional-N or integer
  PLL, a programmable multi-output clock synthesiser, a jitter attenuator, a VCXO in a loop, a
  converter's internal PLL, a microcontroller's audio PLL, or an FPGA PLL; it feeds converters and
  modules only, never the radio's reference.
- **Fallback converter.** In other embodiments the fallback converter is a polyphase FIR with
  interpolated coefficients, a Farrow structure, a cubic, Lagrange or higher-order interpolator, or
  a hardware SRC per pair, placed on the mix outputs (one per transmitted channel) or on the encoded
  stream's sample domain just before the encoder; its fill target is fixed at 4-256 samples; it is
  engaged automatically when the radio reports or the transmitter detects that a live rate change is
  not supported.
- **Lock indication.** In other embodiments lock is a dedicated line per input or per stream, a
  status register, an interrupt, or the host measuring the recovered clock against the generator;
  it is shown as an icon, a colour, a text state, an LED per slot, or in a remote interface; an
  unlocked input is muted, faded, replaced by a test tone, or flagged and passed through a
  converter automatically.
- **Receiver clock following.** In other embodiments the receiver trims a fractional divider, an
  audio PLL numerator or denominator, a codec's PLL, a VCXO or a programmable clock generator; the
  measured quantity is any pair of local events bracketing the receiver's buffering, held at a fixed
  setpoint of 50-2000 µs.
- **Products.** In other embodiments the transmitter is an IEM transmitter, a wireless microphone
  receiver whose return path or outputs are on the console's clock, an intercom base station, a
  wireless loudspeaker or headphone transmitter, an assistive-listening transmitter, a broadcast
  talkback or programme-feed transmitter, a wireless audio bridge between two digital networks, or a
  two-way unit whose uplinks are trimmed the same way; the receivers are bodypacks, earpieces,
  headphones, loudspeakers or another rack; the frequency tolerance followed is the US 0.005 % rule
  or any other regional rule (for example ETSI or other national limits).

## Keywords

clock source selection; word clock; console clock; recovered clock; radio reference clock; TCXO;
carrier frequency tolerance; 0.005 percent; acquisition offset budget; symbol rate trim; data rate
register; numerically controlled oscillator; NCO; fractional data rate; air rate follows console;
block rate; transmit backlog loop; bit clock edge count; lock indicator; unlocked input muted;
per-channel asynchronous rate converter; mix-output rate converter; no sample-rate conversion; DAC
clock trim; air-to-take setpoint; audio PLL; wireless in-ear monitor; IEM transmitter; synchronous
direct mode; one clock domain
