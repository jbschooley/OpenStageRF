---
title: "Two-way OFDM time-division-duplex link for wireless in-ear monitor and microphone bodypacks with in-symbol pilot synchronisation, a single broadcast downlink burst and pack-selected uplink slots"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Wireless audio for live performance: a base station (a rack unit) sends several in-ear monitor
(IEM) mixes to bodypacks worn by performers and, in the same radio channel, receives microphone or
instrument audio from those bodypacks. The link is a wideband orthogonal frequency-division
multiplexing (OFDM) carrier, about 6 MHz wide, in the UHF television band (470-698 MHz, with
470-608 MHz as the first target), shared in time between downlink and uplink (time-division duplex,
TDD).

## Background and problem

A performer often needs both an IEM receiver and a microphone or instrument transmitter. A
bodypack that does both on one wide channel saves spectrum, batteries and a second pack. The
problem is to build such a two-way OFDM link with these properties:

- end-to-end latency of about 2 to 4 ms in each direction;
- one wide carrier serving 8 to 16 stereo mixes downstream and several mono uplinks upstream;
- simple, robust packs that need no per-device configuration messages from the base;
- a pack radio that runs from an inexpensive free-running reference oscillator.

Common practice for burst OFDM systems puts a dedicated synchronisation symbol or preamble at the
start of every frame, sends a signalling field announcing the modulation and the layout, and has the
central station assign each terminal its slot or sub-carriers over the air. The method below does
none of these. It builds every function from in-band structure that is already present in the data
symbols and from settings held on the pack.

## Summary

- The base station transmits no beacon, preamble or dedicated synchronisation symbol. Packs
  acquire and track timing and frequency from continual and scattered pilots that are embedded in
  every downlink data symbol, together with cyclic-prefix (CP) correlation.
- The downlink in each TDD frame is one broadcast burst. Every pack decodes the whole burst. All
  mixes sit at fixed byte offsets of one multiplex, and control bytes are fixed fields inside the
  same codewords. No message assigns any resource to any device.
- The whole downlink burst uses one constellation; the pilots are points of that same
  constellation. One bit interleaver spans the whole burst, so every mix is spread over every symbol
  and every data sub-carrier. The operating mode (frame layout and modulation-and-coding scheme,
  MCS) is not transmitted; packs find it by blind detection.
- The uplink consists of TDMA bursts, one per pack, each made of a complex-valued training symbol
  followed by one or more data symbols. Each pack's slot number is set on the pack (by the user, by
  a wired dock, or by optical pairing) or chosen by the pack itself by sensing which slot is free. The
  slot number is never sent over the air.
- The pack transmits a fixed delay after the end of the downlink burst it received. There is no
  timing advance; the cyclic prefix and the guard period absorb the round-trip spread.
- The pack's radio sampling clock comes from a free-running temperature-compensated crystal
  oscillator (TCXO). Carrier-frequency offset (CFO) and sampling-clock offset (SCO) are corrected
  digitally. The pack's audio clock is trimmed locally from its own decoded-audio buffer.
- There is one transmit antenna per carrier at each end. Any spectrum scan is used for display to
  the operator only.

All numbers in the concrete embodiment are first-cut design values. They have not been checked
against a link budget, an emission mask or an FPGA resource estimate, and the throughput and latency
figures are estimates, not measurements.

## General form of the method

A base station and one or more portable devices ("packs") share one radio channel in time. The
method is:

1. The base station transmits, once per frame of fixed duration, one downlink burst of a wideband
   multicarrier signal (for example OFDM with a cyclic prefix). Every symbol of the burst is a
   data symbol, and every data symbol carries known pilot values at known sub-carrier positions.
   The burst begins with no preamble, beacon or dedicated synchronisation symbol.
2. All data sub-carriers of the burst use one constellation and one code rate, and the pilots are
   points of that same constellation. The payload of the whole burst is coded and interleaved as
   one unit, so the bits of every audio stream are spread across every symbol and sub-carrier of
   the burst.
3. The decoded payload is a fixed multiplex: each audio stream (for example each in-ear monitor
   mix) and each control field sits at a fixed position that is a constant of the operating mode.
   Neither the layout, nor the mode, nor any allocation is transmitted.
4. Each pack finds the start of the burst, the symbol timing and the carrier and sampling offsets
   from the cyclic-prefix correlation and from the pilots inside the data symbols, and keeps
   tracking them from those pilots while it decodes. It finds the operating mode by trying the
   candidate modes until the integrity check of the decoded payload passes.
5. Each pack decodes the whole burst and reads its own audio stream at the fixed position given by
   a stream number held on the pack.
6. Each pack that has an uplink transmits one uplink burst per frame (or per group of frames) in
   its own time slot. The slot begins a fixed time after the end of the downlink burst that the
   pack received: slot n begins at T0 + n·Tslot, where T0 and Tslot are constants of the mode.
   There is no timing advance; the cyclic prefix and the guard time absorb the spread of
   propagation delays. Each uplink burst carries its own known training symbol followed by data
   symbols.
7. The slot number comes from the pack itself (set by the user, by a dock, by a pairing step or
   chosen by sensing which slot is free). No slot number, grant or busy indication is ever sent
   over the air.
8. The pack's radio clock runs free; carrier and sampling offsets are corrected digitally. The
   pack's audio output clock is trimmed locally from a measurement on its own decoded audio.

Each of the following is also disclosed on its own and in any combination:

- A multicarrier downlink with no preamble, beacon or dedicated synchronisation symbol, in which
  receivers acquire and track timing and frequency only from cyclic-prefix correlation and pilots
  embedded in the data symbols.
- Using the downlink audio burst itself, which every pack must receive anyway, as the only timing
  reference for the packs' uplink transmissions.
- Uplink slots at fixed offsets T0 + n·Tslot after the end of the received downlink burst, without
  timing advance, with the cyclic prefix and guard time sized to cover delay spread plus round-trip
  spread.
- An uplink slot that is never assigned over the air: set on the pack, loaded by a dock or a
  pairing step, or chosen by the pack after listening for energy in each slot and taking a free one.
- Identifying which pack sent an uplink burst from the burst's slot position, from an identifier
  inside the uplink codeword, or from both.
- A pack that has lost downlink lock stays silent and transmits nothing until it has re-acquired
  downlink timing.
- A single broadcast downlink burst in which all streams share one constellation, one code rate
  and one burst-wide interleaver, and pilots are points of that constellation.
- A fixed multiplex in which each stream and control field sits at a mode-constant position, with
  no per-burst header, allocation table or transmitted layout.
- Blind detection of the operating mode (frame layout, constellation, code rate) from the burst
  length and trial decoding against an integrity check.
- Control fields (key fingerprint, salt, labels, retune, pack commands) carried as fixed fields in
  the same codewords, constellation and interleaver as the audio.
- An uplink burst made of a complex-valued training symbol followed by one or more data symbols,
  with the pack's status fields inside its own data codeword.
- A free-running pack reference oscillator with all carrier and sampling offsets corrected
  digitally, and the uplink pre-corrected digitally by the inverse of the measured carrier offset.
- Trimming the pack's audio clock from the fill of its decoded-audio buffer or from the time
  between a block's arrival and its playback, with no clock information sent over the air.
- Per-sub-carrier de-weighting or erasure of soft bits on sub-carriers whose pilot-derived noise
  estimate is high.

## How the packs coordinate without a beacon

A natural question is: if the base station sends no beacon, how does a two-way pack know when to
transmit? The answer is that the packs already have to receive the downlink burst to get their
audio, and that burst is a timing reference good enough for everything else. No separate signal is
needed.

**Finding the downlink burst.** The downlink burst is made only of data symbols, but every data
symbol has a cyclic prefix and carries continual pilots at fixed sub-carrier positions (and
scattered pilots). The pack finds the burst like this:

1. The received power has a periodic on/off envelope whose period is the frame length; the
   downlink burst is the longest continuous "on" region. Its rising edge gives a coarse burst
   start and the frame period.
2. Correlating each received sample block with the block one useful-symbol length later (the
   cyclic prefix repeats the end of each symbol) gives a peak at every symbol boundary. This gives
   symbol timing and the fractional carrier offset.
3. After a first FFT, correlating the received sub-carriers against the known continual-pilot
   pattern at each candidate integer shift gives the integer carrier offset.
4. The scattered-pilot pattern shifts by a known step from one symbol to the next, so which of its
   offsets is present tells the pack each symbol's index within the burst. Together with the
   energy edge, this fixes exactly which symbol is the first one of the burst and therefore where
   the burst starts and ends.

No symbol in the burst has a special role. The pilots that do this are inside every data symbol,
not in a separate slot and not in a dedicated known symbol.

**Staying synchronised.** Once locked, the pack keeps estimating frame timing and the carrier and
sampling offsets from the same in-symbol pilots, continuously, while it decodes: the
continual-pilot phase gives the residual carrier offset; the phase slope of the scattered pilots
across frequency gives the timing error and the sampling-clock drift. The corrections are applied
digitally. The pack therefore always knows, to a small fraction of the cyclic prefix, when the
downlink burst it just received ended.

**When to transmit.** Each pack with an uplink transmits its burst in its own slot n, starting at
a fixed offset after the end of the downlink burst it received:

```
t_tx(n) = t_end_of_received_downlink_burst + T0 + n * Tslot
          T0    = guard after the downlink (one symbol period in mode A)
          Tslot = length of one uplink slot (two symbol periods in mode A)
```

There is no timing advance. A pack far from the base station hears the downlink late and its
uplink arrives late by the same amount again, so its burst arrives up to one round trip after
nominal. The base station opens each slot's receive window at the nominal time, and the cyclic
prefix (10 µs in the embodiment) plus the guard time absorb the round-trip spread (2 µs at 300 m)
and the delay spread. The training symbol at the start of each uplink burst gives the base station
that pack's own channel, timing and frequency estimates.

```
|<--------------------------------------- one frame ----------------------------------------->|
| DL sym | DL sym | ... | DL sym |  guard  | slot 0      | slot 1      | ... | slot U-1    | guard |
|  (pilots inside every symbol)  |   T0    |<-- Tslot -->|<-- Tslot -->|     |             |       |
|<----- downlink burst --------->|         | train  data | train  data |     | train  data |       |
                                 ^
                                 end of downlink burst = timing reference for every pack
pack in slot n starts transmitting at  end + T0 + n*Tslot
```

**Where the slot number comes from.** The base station never sends a slot number, a slot grant or
a "slot busy" indication. The pack's slot comes from one of:

- configuration on the pack (the user sets a link number on the pack, as a channel is set on a
  conventional bodypack, or the slot follows from the pack's link number by a fixed rule);
- a dock (a wired connection, such as USB, loads it while the pack is docked);
- pairing (a pairing step between base station and pack may supply the slot; in the concrete
  embodiment the infrared pairing exchange carries only the channel and key, and the slot comes
  from one of the other sources);
- the pack itself: it listens to the uplink phase over a number of frames without transmitting,
  measures the energy in each slot, and claims a slot whose energy stays below a threshold.

**Which pack is which.** The base station knows which pack sent an uplink burst from the slot the
burst arrived in. In an embodiment, the uplink codeword also carries an identifier of the pack
among its status fields, so the base station can confirm the sender and detect two packs set to the
same slot. Collisions are shown to the operator on the base station's own display; nothing about
them is transmitted.

**Start-up and recovery.** A pack that is switched on, or that has lost downlink lock (for
example because the downlink fails its integrity check or its pilots are lost for longer than a
set time), stops transmitting. It stays silent until it has re-acquired downlink timing by the
steps above and has decoded a downlink burst, and only then resumes its uplink in its slot. A pack
that is choosing its slot by sensing also waits for lock first, because it measures slot energy at
the slot positions defined by the downlink timing. A pack without lock therefore never transmits
at a wrong time into another pack's slot.

## Detailed description of one embodiment

### System overview

```
                     one ~6 MHz OFDM carrier, TDD
  +-----------+   downlink: one broadcast burst    +-----------+
  |  base     | ---------------------------------> |  pack 0   |  IEM mix m0, mic uplink slot k0
  |  station  |                                    +-----------+
  |  (rack)   |   uplink: TDMA bursts, one/pack    +-----------+
  |  1 TX ant | <--------------------------------- |  pack 1   |  IEM mix m1, mic uplink slot k1
  |  >=2 RX   |                                    +-----------+
  +-----------+                                         ...
```

The base station contains an OFDM modem (FFT, forward error correction and synchronisation) in a
programmable logic device together with the audio codec, and a transceiver that exchanges complex
baseband samples (I/Q) with the modem. Each pack contains the same class of modem, a transceiver, a
stereo audio output for the IEM mix and an audio input (microphone, instrument or line) for the
uplink. The modem, not the codec, sets the size of the logic device; the pack demodulates the whole
carrier to extract its mix, so its modem is nearly as large as the base station's.

### Numerology (concrete embodiment)

| Parameter | Value |
|---|---|
| Complex sample rate | 6.4 MHz |
| FFT size N | 256 |
| Sub-carrier spacing | 25 kHz |
| Useful symbol time Tu | 40 µs |
| Cyclic prefix | 64 samples = 10 µs (1/4 of Tu) |
| Symbol period | 50 µs (320 samples) |
| Symbol periods per ms | exactly 20 |
| Used sub-carriers | 220 (indices -110..+110, DC null) |
| Occupied bandwidth | about 5.5 MHz inside a 6 MHz channel |
| Data sub-carriers per symbol | about 200 (after pilots) |

The 10 µs cyclic prefix is sized to cover two things at once: the multipath delay spread in a venue,
and the spread of uplink arrival times caused by the distance between each pack and the base station
(the round trip at 300 m is 2 µs). This is what allows the uplink to work without timing advance.
The CP limits the range to roughly 1 km.

### TDD frame layouts

The frame is static for a given mode. Its layout is never signalled. A frame contains only a
downlink phase and an uplink phase, separated by guard periods. There is no beacon slot, no
dedicated synchronisation slot, no control slot, no answer slot and no broadcast-channel slot.

**Mode A (1 ms frame, 20 symbol periods):**

| Symbol periods | Content |
|---|---|
| 0-9 | Downlink broadcast burst, 10 OFDM symbols |
| 10 | Guard (one symbol period, nobody transmits) |
| 11-12 | Uplink slot 0: training symbol + data symbol |
| 13-14 | Uplink slot 1: training symbol + data symbol |
| 15-16 | Uplink slot 2: training symbol + data symbol |
| 17-18 | Uplink slot 3: training symbol + data symbol |
| 19 | Guard (one symbol period) |

```
|<------------------------------- 1 ms ------------------------------->|
| D D D D D D D D D D | G | T d | T d | T d | T d | G |
|  downlink burst     |   | UL0 | UL1 | UL2 | UL3 |   |
  D = downlink data symbol (pilots inside), T = uplink training, d = uplink data, G = guard
```

**Mode C (2 ms frame, 40 symbol periods):**

| Symbol periods | Content |
|---|---|
| 0-19 | Downlink broadcast burst, 20 OFDM symbols |
| 20 | Guard |
| 21-38 | Uplink slots 0-8, each training symbol + data symbol (9 slots × 2 symbols) |
| 39 | Guard |

Mode C serves more microphones per carrier at about 1 ms more latency in each direction.

Every uplink burst has at least two OFDM symbols (training + data), so no slot consists of a single
OFDM symbol. The downlink burst is one coded unit with one interleaver across all of its symbols, so
its symbols are not separate slots.

### Downlink burst

**Pilots.** Every downlink symbol carries the same kinds of pilots, so no symbol has a special role:

- *Continual pilots* at a fixed set of sub-carrier positions in every symbol.
- *Scattered pilots* on every 12th sub-carrier, with the pattern shifted by 3 sub-carriers from one
  symbol to the next (so the pattern repeats every 4 symbols). The receiver interpolates the
  scattered-pilot channel estimates in time across the burst and then in frequency, as in DVB-T
  receivers.

Pilot values are fixed, known values, and every pilot value is a point of the same constellation
that the data sub-carriers in that burst use. With 16-QAM, for example, the pilots use the outer
corner points ±3±3j (a boosted point of the constellation) or the inner points ±1±j. Data and
pilots therefore share one modulation scheme.

**Single constellation.** All data sub-carriers in the burst use one constellation and one code
rate, fixed by the mode (QPSK, 16-QAM or 64-QAM in the concrete modes).

**Coding and interleaving.** The payload is coded with either an outer Reed-Solomon code plus an
inner rate-1/2, constraint-length 7 convolutional code (punctured to higher rates as needed), or a
Gallager-type low-density parity-check (LDPC) code. One bit interleaver spans the whole burst (all
symbols × all data sub-carriers). In mode A with 16-QAM that is about 10 × 200 × 4 = 8 000 coded
bits per burst; in mode C, about 16 000. Every mix's bits are spread across every symbol and every
data sub-carrier, so no mix occupies its own time-frequency region.

**Multiplex.** The decoded payload is a fixed multiplex, in the style of a DAB ensemble or an MPEG-2
transport stream but without any per-burst header or allocation table:

| Byte offset in burst payload | Content |
|---|---|
| 0 .. C-1 | Control fields (fixed layout, see below) |
| C + m·L .. C + (m+1)·L - 1 | Mix m, coded audio for one frame, m = 0 .. M-1 |
| remainder | CRC and padding as required by the code |

L (bytes per mix per frame) and M (number of mixes) are constants of the mode. The pack selects its
mix by the mix number the user set on the pack, and reads the bytes at offset C + m·L. The layout
itself is never transmitted.

**Control fields** are fixed fields inside the same codewords as the audio. They share the audio's
constellation, code rate and interleaver. In the concrete embodiment they carry: an encryption-key
fingerprint, a per-stream salt, mix labels, a retune field and mic-pack commands. There is no separate control
channel or pilot-tone channel.

**Capacity (mode A, estimate).** 16-QAM rate 1/2 on about 200 data sub-carriers gives 400 bits per
symbol; 10 symbols per 1 ms frame give about 4 Mb/s. That carries 8 stereo mixes at about 384 kb/s
each plus control overhead. Sixteen mixes need 64-QAM at rate 2/3 (about 8 Mb/s) or a codec at about
200 kb/s per stereo mix.

### Pack acquisition with no preamble

A pack powering up, or losing lock, acquires as follows. Expected acquisition time is tens of
milliseconds at power-on.

```
acquire():
    # 1. coarse burst position from the TDD energy envelope
    find the periodic on/off envelope of received power; its period is the frame length
    candidate burst_start = rising edge of the longest "on" region

    # 2. symbol timing and fractional CFO from the cyclic prefix
    for each sample offset t in one symbol period:
        r(t) = sum_{i=0}^{Ncp-1} x[t+i] * conj(x[t+i+N])        # van de Beek CP correlation
    t_sym  = argmax |r(t)| (averaged over several symbols of the burst)
    eps_fr = angle(r(t_sym)) / (2*pi)                          # fractional CFO in sub-carriers

    # 3. integer CFO from the continual pilots
    derotate by eps_fr, FFT one symbol
    for each integer shift q in the search range:
        c(q) = |sum over continual-pilot positions p of Y[p+q] * conj(P[p])|
    eps_int = argmax c(q)

    # 4. symbol index within the burst from the scattered-pilot phase
    test the 4 scattered-pilot offsets (0,3,6,9); the matching one gives symbol index mod 4;
    combined with the envelope edge this gives the index of every symbol in the burst

    # 5. mode and MCS by blind detection
    burst length (symbols) from the envelope narrows the candidate modes
    for each candidate (frame layout, constellation, code rate):
        demodulate, de-interleave, decode; if CRC passes -> lock to this mode
```

After lock the pack tracks timing and frequency continuously from the pilots of every downlink
symbol (continual-pilot phase for residual CFO, scattered-pilot phase slope across frequency for
timing and sampling-clock drift). AGC is held from burst to burst, since there is one transmitter at
constant power.

### Uplink burst

Each pack transmits in its uplink slot k, across the whole occupied band, using one MCS that is
fixed by the mode and is the same for every pack. In mode A each burst is:

| Symbol | Content |
|---|---|
| 0 | Training symbol: a known symbol with a fixed BPSK value on each used sub-carrier (802.11a long-training-field style). Its time-domain waveform is complex-valued. |
| 1 | Data symbol: the pack's coded microphone/instrument audio and its status fields (battery, mute, levels) in one codeword |

The training waveform is complex-valued, and a burst never contains a training sequence followed
by its own complex conjugate. A real-valued training waveform is not used, because sending it twice
would be the same as sending it followed by its conjugate. The base station correlates against the
training reference itself (not its conjugate).

Capacity (mode A, estimate): one data symbol of about 400 bits per 1 ms frame gives about 400 kb/s
per microphone. In mode C the same burst comes once per 2 ms, giving about 200 kb/s per microphone
(arithmetic from the mode C layout).

Microphone status and control replies ride inside the pack's own uplink codeword. There is no
random-access slot and no control-channel pair.

### How a pack gets its uplink slot

The base station never sends a slot number, a slot grant or a "slot busy" indication on any
carrier. A pack obtains its slot in one of these ways:

1. **Set on the pack.** The user sets the pack's link number on the pack's own controls, as a
   channel is set on a conventional bodypack.
2. **Set by a wired dock.** The slot number is loaded over a wired connection (for example USB) while
   the pack is docked.
3. **Pairing beam.** An infrared pairing exchange carries the channel and the key. In the concrete
   embodiment it does not carry the slot; the slot comes from 1, 2 or 4.
4. **Self-selected by sensing.** The pack listens to the uplink phase of frames in which it does not
   transmit, measures the energy in each uplink slot and takes a slot that stays free, in the manner
   of the portable-side dynamic channel selection of DECT:

```
choose_slot(n_slots, listen_frames=F, threshold=E_free):
    for each slot k: E[k] = mean uplink-slot energy over F frames (pack not transmitting)
    free = [k for k in 0..n_slots-1 if E[k] < E_free]
    if free is empty: report "no free slot" on the pack UI; retry later
    k = lowest-numbered (or random) entry of free
    begin transmitting in slot k
```

The base station shows uplink collisions to the operator on its own user interface. It does not
transmit anything about them.

### Timing of the uplink

The pack transmits its uplink burst at a fixed delay after the end of the downlink burst it
received, in the manner of the 802.11 short inter-frame space or the DECT guard space:

```
t_tx(k) = t_end_of_received_DL_burst + T_guard + k * T_slot
          T_guard = 1 symbol period (50 µs), T_slot = 2 symbol periods (100 µs) in mode A
```

There is no timing advance and no two-way time exchange. A pack far from the base station both
hears the downlink late and arrives late at the base station, so its burst arrives up to one round
trip (2 µs at 300 m) after nominal. The base station places its FFT window for each uplink slot at
the nominal time; the 10 µs cyclic prefix holds the round-trip offset plus the delay spread. The
training symbol of each burst gives the base station that pack's channel, timing and frequency
estimates.

### Clocks and frequency

**Pack radio clock.** The pack's ADC/DAC sampling clock and local oscillator are derived from a
free-running TCXO that is never tuned. The pack corrects:

- CFO digitally, with a numerically controlled oscillator (NCO) de-rotator before the FFT plus a
  per-sub-carrier phase correction after it;
- SCO digitally, with a fractional interpolator and FFT-window slips ("non-synchronised sampling");
- its own uplink: it pre-corrects its transmit samples digitally by the inverse of the measured CFO
  (and, in an embodiment, of the measured SCO), so that its uplink burst arrives close to the base
  station's frequency.

No oscillator in the pack is tuned or steered from pilot-derived timing or frequency.

**Pack audio clock.** The audio master clock that drives the pack's audio converters is trimmed
locally from a measurement on the decoded audio: the fill level of the decoded-audio buffer, or the
interval between a block's arrival over the air and its being taken by the output (air-to-take).
No clock phase or time value is sent over the air for this purpose.

**Base station clocks.** The base station runs from one TCXO or from an external word-clock input,
with its sample and audio clocks generated by a clock synthesizer.

### Antennas, interference and spectrum scan

- One transmit antenna per carrier at the base station and one at each pack. No space-time block
  code and no cyclic-delay diversity are applied.
- Receive diversity is used where it is cheap: at the base station, two or more antennas receiving
  the uplink, and at a pack with two receive chains, two antennas receiving the downlink; the
  branches are combined by maximum-ratio combining per sub-carrier or by selection on pilot-derived
  signal-to-noise ratio.
- Narrowband interferers are handled per sub-carrier: the receiver estimates the noise on each
  sub-carrier from the pilots and de-weights or erases the soft bits of noisy sub-carriers before
  decoding.
- A spectrum scan, if fitted, only draws the spectrum for the operator, who chooses the channel. The
  scan result does not configure the antennas.

### Latency (estimate)

| Path | Contributions | Total |
|---|---|---|
| Downlink, mode A | 1 ms audio accumulated + 0.5 ms burst + ~0.2 ms decode + ~0.3-0.5 ms codec filters | ≈ 2-2.2 ms |
| Uplink, mode A | 1 ms audio accumulated + 0.1 ms burst + ~0.1 ms decode + output | ≈ 1.5-2 ms |
| Mode C | about 1 ms more each way | ≈ 3-3.5 ms down |

## Variants and alternative embodiments

In every variant below, the base station still sends no beacon or preamble symbol, the downlink
remains one broadcast burst in one constellation with burst-wide interleaving, and the uplink slot
is still not transmitted over the air.

### FFT size, sample rate and cyclic prefix

In other embodiments the FFT size is 64, 128, 256, 512, 1024 or 2048, with roughly 85 % of the bins
used. At a 6.4 MHz sample rate this gives:

| N | Sub-carrier spacing | Tu | CP at 1/4 | Symbol period |
|---|---|---|---|---|
| 64 | 100 kHz | 10 µs | 2.5 µs | 12.5 µs |
| 128 | 50 kHz | 20 µs | 5 µs | 25 µs |
| 256 | 25 kHz | 40 µs | 10 µs | 50 µs |
| 512 | 12.5 kHz | 80 µs | 20 µs | 100 µs |
| 1024 | 6.25 kHz | 160 µs | 40 µs | 200 µs |
| 2048 | 3.125 kHz | 320 µs | 80 µs | 400 µs |

In other embodiments the complex sample rate is 1.6, 3.2, 4.8, 5.12, 6.4, 6.912, 7.68, 8, 9.14,
10.24, 12.8, 15.36, 20, 30.72 or 40 MHz, scaled with the channel width (for example 1.5, 5, 6, 7, 8,
10, 20 or 40 MHz channels); sub-carrier spacing scales as sample rate / N. In other embodiments the
cyclic prefix is 1/32, 1/16, 1/8, 1/4 or 1/2 of Tu, chosen so that the CP exceeds the venue delay
spread plus the largest round-trip time expected (for example 2 µs to 40 µs); the downlink and uplink
may use different CP fractions. A shorter CP allows a shorter symbol and lower latency at shorter
range. The guard period may be a fraction of a symbol period, one period or several.

### Frame length and frame split

In other embodiments the TDD frame is 0.5, 0.667, 1, 1.333, 1.5, 2, 2.5, 3 or 4 ms. In general a
frame of F symbol periods is laid out as D downlink symbols, a guard of G1 periods, U uplink slots of
S symbols each, and a guard of G2 periods, with F = D + G1 + U·S + G2, S ≥ 2. Examples at N = 256,
6.4 MHz:

| Frame | F | D | U × S | Guards | Notes |
|---|---|---|---|---|---|
| 0.5 ms | 10 | 4 | 2 × 2 | 1 + 1 | lowest latency, 2 mics |
| 1 ms (mode A) | 20 | 10 | 4 × 2 | 1 + 1 | 8 stereo mixes, 4 mics |
| 1 ms | 20 | 12 | 3 × 2 | 1 + 1 | more downlink |
| 1 ms | 20 | 6 | 6 × 2 | 1 + 1 | more mics |
| 1 ms | 20 | 9 | 3 × 3 | 1 + 1 | 2 data symbols per mic |
| 2 ms (mode C) | 40 | 20 | 9 × 2 | 1 + 1 | 9 mics |
| 2 ms | 40 | 14 | 12 × 2 | 1 + 1 | 12 mics |
| 4 ms | 80 | 40 | 19 × 2 | 1 + 1 | 19 mics |
| 4 ms | 80 | 30 | 24 × 2 | 1 + 1 | 24 mics |

In other embodiments an uplink burst carries 1 training symbol plus 1 to 8 data symbols; the number of
uplink slots per frame is 1 to 32; the number of downlink symbols per frame is 2 to 80; the frame
contains two or more downlink/uplink alternations; or a pack's slot recurs only in every second or
fourth frame, giving lower-rate uplinks (for talkback-grade or control-only packs) and more packs per
carrier. A set of predefined modes (A, B, C, ...) is held in both base station and packs; the
operator chooses one at the base station, and packs find it by blind detection.

### Modulation and coding

In other embodiments the single burst constellation is BPSK, QPSK, 8-PSK, 16-QAM, 32-QAM, 64-QAM,
128-QAM or 256-QAM, with Gray mapping, and uniform or non-uniform (geometrically shaped) points;
pilots remain points of that constellation. Code rates range from 1/3 to 7/8. The code is:

- a convolutional code (K = 7, generators 133/171 octal, or K = 5 to 9), punctured, with Viterbi
  decoding, with or without an outer Reed-Solomon code (for example RS(204,188) or a shortened
  RS(255,k));
- an LDPC code (quasi-cyclic or Gallager-type, block lengths from 576 to 16 200 bits, one or several
  codewords per burst, all interleaved together);
- a polar code with successive-cancellation-list decoding;
- a BCH outer code with an LDPC or convolutional inner code;
- a turbo or repeat-accumulate code.

The interleaver is a bit interleaver, a symbol interleaver or both, spanning the whole burst; in
another embodiment a frequency interleaver within each symbol is combined with a burst-wide bit
interleaver. Codeword CRCs are 8, 16, 24 or 32 bits. The uplink uses its own single MCS per mode,
which may differ from the downlink's (for example QPSK rate 1/2 uplink with 64-QAM downlink), but is
the same for every pack in that mode.

Uplink training in other embodiments uses a fixed QPSK value per sub-carrier, a constant-amplitude
known sequence chosen so that its time waveform is complex-valued, or known values that are points
of the uplink data constellation; uplink data symbols may carry continual pilots that are points of
the uplink data constellation. Two training symbols may be used where they are different
complex-valued symbols, neither the conjugate of the other.

### Synchronisation and uplink timing

In other embodiments the coarse burst start is taken from the energy envelope, from the
cyclic-prefix correlation alone (the correlation peaks exist only while the downlink is on), or
from the continual-pilot correlation alone; symbol timing is refined by maximum-likelihood
cyclic-prefix correlation averaged over 1 to all symbols of the burst; tracking uses a first- or
second-order loop on the pilot phase, or a per-burst least-squares fit of pilot phase against
sub-carrier index and symbol index. The timing reference may be the end of the received downlink
burst, its start, or any fixed symbol boundary in it, with T0 counted from that point. In other
embodiments T0 is from a fraction of one symbol period to several symbol periods (for example 5 µs
to 1 ms), Tslot is the length of a 2- to 9-symbol uplink burst plus an optional inter-slot guard of
0 to 1 symbol period, and the guard after the last uplink slot is chosen to cover the round trip at
the largest supported range plus the base station's receive-to-transmit turnaround. The pack's
transmit time is set by a counter clocked from its digitally corrected sample clock, or by
inserting or dropping samples so that its transmit samples stay aligned to the received symbol
grid.

### Lock loss and uplink silence

In other embodiments a pack declares lock lost when 1 to 100 consecutive downlink bursts fail their
integrity check, when the pilot correlation falls below a threshold, or when the estimated timing
error exceeds a fraction (for example 1/4 to 1/2) of the cyclic prefix; it resumes transmitting
after 1 to 100 consecutive correctly decoded bursts. A pack that resumes after lock loss may
re-sense its slot before transmitting.

### Uplink identification

In other embodiments the base station identifies the sender of an uplink burst by its slot
position only, by a pack identifier of 8 to 64 bits inside the uplink codeword, by a keyed tag over
the uplink payload under a pack-specific key, or by a combination of these. An identifier that
does not match the one expected in that slot is shown to the operator as a collision.

### Pilot patterns

In other embodiments scattered pilots are spaced every 6, 8, 12, 16 or 24 sub-carriers with a
per-symbol shift of 1, 2, 3 or 4 sub-carriers; continual pilots number from 4 to 45 per symbol at
fixed pseudo-random or evenly spaced positions; pilot boost is 0 to 4 dB, achieved by choosing an
outer constellation point. Acquisition may also use the scattered pilots alone (no continual
pilots), or the CP correlation alone with integer CFO found by trial decoding.

### Number of mixes, packs and audio formats

In other embodiments a carrier carries 1 to 32 downlink mixes, each mono or stereo (one or two audio
channels), and 1 to 32 uplinks, each mono or stereo; a pack may be downlink-only, uplink-only or
both. Codec rates range from about 64 kb/s to 1 Mb/s per mix (for example sub-band ADPCM at about
200 or 384 kb/s per stereo mix, or uncompressed 16- or 24-bit PCM at 48 kHz where capacity allows).
Several packs may select the same mix. A pack may extract two mixes (for example a personal mix and
an ambience mix) from the same burst.

### Multiple carriers

In other embodiments a base station operates 2 to 8 such carriers on different channels, each an
independent instance of the method (its own broadcast burst, its own uplink slots), with the frames
of all carriers aligned in time so that no carrier transmits downlink while another receives uplink
at the same base station. A pack is set to one carrier.

### Bands

In other embodiments the carrier is placed in the UHF television band (470-608 MHz, 470-698 MHz,
or 470-790 MHz), in duplex gaps and guard bands of mobile bands, in the 1.4 GHz band (for example
1350-1525 MHz), in the 1.8 GHz band (for example 1785-1805 MHz), in the 2.4 GHz ISM band or in the
5 GHz bands, with channel widths of 1.5 to 40 MHz as the band permits.

### Pack receive diversity

In other embodiments the pack has two antennas and two receive chains and combines them per
sub-carrier by maximum-ratio combining before demapping, or selects per burst by pilot-derived
signal-to-noise ratio, or combines soft bits. The pack still transmits from one antenna.

### Uplink slot selection

In other embodiments the slot is: entered by the user from the pack's buttons or menu; derived from
the pack's mix number or link number by a fixed rule (for example slot = link number mod U); stored
in the pack at manufacture or at docking over USB, a serial wire or a near-field contact; supplied by a
pairing step; or chosen by
sensing as described, with the free-slot threshold set relative to the measured noise floor (for
example 6 to 10 dB above it), F = 4 to 100 listening frames, and random back-off of 1 to 50 frames
before re-sensing. In another embodiment the pack keeps sensing in frames where it skips its own
slot, and moves to another free slot if it detects a second transmitter in its slot. In another
embodiment the pack senses, picks a slot and shows it on its display so the user can note it.

### Clocks

In other embodiments the pack's reference is a free-running crystal oscillator rather than a TCXO,
with the digital CFO/SCO correction range widened to match (for example ±20 to ±50 ppm). The pack's
audio clock may be generated by a fractional divider in the processor, by a codec PLL, or by an
external clock synthesizer, trimmed from the buffer fill or air-to-take measurement. The base
station may run from a free-running TCXO, from a word-clock input or from an AES/EBU or network
audio clock.

### Processors

In other embodiments the modem runs on an FPGA (for example a 25K- to 100K-logic-cell part with 50 to
150 DSP blocks), an FPGA with an embedded processor, an ASIC, a DSP or an applications processor with
vector extensions; the base station and pack may use different device classes; the pack's device is
chosen for low power, since it decodes the full burst.

### Alternatives not used

The following are not part of the method: a beacon, preamble or synchronisation symbol sent by the
base station; a signalling or rate/length field in each burst; any allocation, slot, MCS or mode
indication sent over the air; per-device sub-carrier allocations or different modulations on
different sub-carriers; a control channel in a different modulation from the audio; timing advance or
two-way time transfer; tuning an oscillator from pilot-derived estimates; more than one transmit
antenna with space-time coding; and spectrum-scan results driving antenna configuration.

## Keywords

OFDM; time-division duplex; TDMA; wireless in-ear monitor; wireless microphone; bodypack; two-way
pack; wireless multichannel audio system; WMAS; UHF television band; preamble-less synchronisation;
continual pilots; scattered pilots; cyclic-prefix correlation; blind mode detection; broadcast
multiplex; fixed multiplex offset; burst-wide interleaver; single constellation; uplink training
symbol; pack-selected slot; dynamic channel selection; no timing advance; free-running TCXO;
non-synchronised sampling; sampling-clock offset correction; carrier-frequency offset correction;
audio clock recovery; buffer-fill servo; receive diversity; maximum-ratio combining; LDPC;
convolutional code; Reed-Solomon; polar code; BCH; 470-698 MHz; 1.4 GHz; 1.8 GHz; 2.4 GHz; 5 GHz.
