---
title: "Uplink of a two-way OFDM time-division-duplex wireless audio system: a shorter uplink numerology than the downlink, microphone bursts every Nth frame, pilots only in the first symbol of each uplink burst, open-loop uplink power, and the operating modes that follow"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Wireless audio for live performance: a base station (a rack unit) sends in-ear monitor (IEM) mixes
to bodypacks and, on the same radio channel, receives microphone or instrument audio from them. The
link is one wideband orthogonal frequency-division multiplexing (OFDM) carrier, about 6 MHz wide, in
the UHF television band (470-608 MHz as the first target), shared in time between a downlink and an
uplink (time-division duplex, TDD). A base station may run one or two such carriers.

This document extends a companion disclosure of the same date, "Two-way OFDM time-division-duplex
link for wireless in-ear monitor and microphone bodypacks with in-symbol pilot synchronisation, a
single broadcast downlink burst and pack-selected uplink slots". That document describes the
downlink (one broadcast burst per frame, no preamble or beacon, pilots inside every data symbol, one
constellation, a burst-wide interleaver, blind mode detection) and the uplink timing (each pack
transmits at a fixed offset after the end of the downlink burst it received, with no timing advance
and no slot assignment over the air). Everything below keeps those properties. This document covers
the uplink side: the uplink's own numerology, how often a microphone pack transmits, how its burst
is built and received, how it sets its power, and the operating modes that result.

## Background and problem

On a TDD carrier where each uplink burst spans the whole band and has at least two OFDM symbols, the
number of microphones per carrier is limited by burst granularity, not by total bit rate. A mono
microphone at 192 kb/s needs only about 240 bits per 1 ms of audio, but with the downlink's symbol
length (45 µs for a 256-point FFT at 6.4 MS/s with a 5 µs cyclic prefix) the shortest possible burst
is 90 µs and carries about 520 bits at QPSK rate 3/4, so more than half of each microphone burst is
wasted. If each burst also begins with a dedicated known training symbol, a two-symbol burst carries
data in only one of its two symbols.

Common practice in cellular OFDM systems handles this with numerology indications, grants and
resource assignments signalled by the network, reference signals repeated through the burst,
DFT-spread uplinks, and closed-loop power commands. The method below uses none of those. Every
parameter is a constant of the operating mode, held in the base station and in every pack, and
nothing about the uplink's numerology, schedule, pilots or power is sent over the air.

## Summary

- The uplink uses a shorter OFDM numerology than the downlink: in the embodiment a 128-point FFT
  with 25 µs symbols on the uplink against a 256-point FFT with 45 µs symbols on the downlink, at
  one sample rate and on one RF channel. Each numerology is used in one direction only. The cyclic
  prefix (CP) has the same length in both directions (5 µs, 32 samples; 10 µs in the Range mode).
  The numerology is fixed by the operating mode and is never signalled.
- A microphone pack transmits one burst every Nth frame (N = 1, 2 or 4 in the modes below), so its
  fixed per-burst overhead is spread over N frames of audio. Packs that use the same slot position
  in the frame share it by frame phase: with U slots per frame and a cycle of N frames there are U x N
  positions per carrier.
- Each uplink burst has K >= 2 OFDM symbols. Symbol 0 carries a comb of pilots on every 3rd used
  sub-carrier and data on the rest. Symbols 1 to K-1 carry data only, with no pilots of any kind.
  The pilot values are points of the burst's data constellation, complex-valued, and no symbol of
  the burst is the complex conjugate of another.
- The base station estimates each burst's channel once, from symbol 0's pilots alone, interpolates it
  in frequency, denoises it to the CP length, and tracks the residual phase on the data symbols by
  decision-directed estimation. A 2-symbol burst then carries 180 data sub-carriers instead of 104
  for a training symbol plus a data symbol.
- Uplink power is open-loop: each pack sets its transmit power from its own measurement of the
  downlink it receives. Nothing about power is sent in either direction.
- A set of operating modes (Performance, Density, Density-robust, Single-carrier density, Range)
  trades links per carrier against latency and range. Every mode meets the requirement of at least
  3 audio channels per MHz for a wireless multichannel audio system (WMAS). Two carriers are placed
  at least one TV channel apart.

**Status.** Every number in this document is a calculated estimate or a design value from a capacity
study. None is measured. Link counts, latencies and ranges depend on overhead and SNR assumptions
stated in the text and move with them.

## General form of the method

A base station and one or more portable devices ("packs") share one radio channel in time. The base
station transmits a downlink burst in each frame; packs transmit uplink bursts after it. The method
is:

1. **Two numerologies, one per direction.** The downlink burst uses a first multicarrier numerology
   (FFT size N_DL, sub-carrier spacing fs/N_DL). The uplink bursts use a second numerology with a
   smaller FFT size N_UL and a wider sub-carrier spacing fs/N_UL, at the same sample rate fs and on
   the same carrier. The downlink part of the frame contains only downlink symbols of the first
   numerology; the uplink part contains only uplink symbols of the second. The cyclic prefix has the
   same length in samples in both directions. Both numerologies are constants of the operating mode,
   held in the base station and in every pack; no numerology, FFT size or switch between them is
   transmitted.
2. **Uplink slots and burst period.** The uplink part of each frame holds U slots, each of K >= 2
   uplink symbols, starting a fixed time after the end of the received downlink burst. A pack
   transmits in its slot in one frame out of every N_cyc frames (N_cyc = 1, 2, 4, ...), at a fixed
   frame phase p in 0..N_cyc-1. The pair (slot, phase) is the pack's position; there are U x N_cyc
   positions. Each burst carries N_cyc frames of the pack's audio. U, K and N_cyc are constants of
   the mode; the position is held on the pack and never transmitted.
3. **Burst structure.** The first symbol of every uplink burst carries known pilot values on a comb
   of used sub-carriers (every Mth used sub-carrier) and coded data on the rest. The following
   symbols carry coded data only, with no pilots of any kind. All data and all pilots in the burst
   use one constellation, and every pilot value is a point of it. The pilot values are complex and
   are chosen so that no symbol, and no repeated segment of the pilot waveform, is the complex
   conjugate of another.
4. **Reception.** For each burst, the base station takes its channel estimate only from the pilots
   of that burst's first symbol: it interpolates the pilot estimates across frequency, limits the
   channel impulse response to the CP length, and equalises every symbol of the burst with that one
   estimate. It removes the remaining common phase drift on the later symbols by decision-directed
   tracking on their data. It does not combine the pilots of two symbols, and it does not feed the
   per-burst timing or phase into any oscillator or clock loop.
5. **Uplink power.** Each pack estimates its path loss from the level of the downlink burst it
   receives and sets its own transmit power from that estimate, within its maximum. The base station
   sends no power command, target or offset, and the pack sends no power report.
6. **Operating modes.** The frame length, the numbers of downlink symbols and uplink slots, K,
   N_cyc, the CP and the downlink and uplink constellations and code rates form a set of predefined
   modes held in both ends. The operator chooses the mode at the base station; packs find it by
   blind detection, as in the companion disclosure.

Each of the following is also disclosed on its own and in any combination:

- A TDD multicarrier link in which the uplink uses a smaller FFT and wider sub-carrier spacing than
  the downlink at the same sample rate, each numerology used in one direction only, with equal
  cyclic-prefix lengths in samples, fixed per operating mode and never signalled.
- Choosing the uplink FFT size so that the shortest uplink burst (two symbols) carries roughly one
  burst's worth of one microphone's audio, instead of the downlink's FFT size.
- Uplink and downlink numerologies whose used sub-carriers span the same occupied band, so that
  both directions meet the same emission mask with the same guard band.
- A microphone pack that transmits one whole-band burst every Nth TDD frame carrying N frames of
  audio, with several packs sharing one slot by frame phase, N a constant of the mode.
- An uplink burst whose first symbol mixes a pilot comb with data and whose later symbols carry data
  only, with no training symbol, no preamble and no pilots after the first symbol.
- Pilot values that are complex points of the burst's own data constellation, with no symbol and no
  pilot-waveform segment the complex conjugate of another.
- A base-station receiver that estimates each uplink burst's channel once from its first symbol
  alone, interpolates in frequency, denoises to the CP length and tracks residual phase
  decision-directed over the rest of the burst.
- Open-loop uplink power set by each pack from its own downlink measurement, with no power
  information on the air.
- Per-slot receive-gain presets at the base station, taken from that slot's previous burst.
- A set of predefined operating modes trading links per carrier against latency and range, every one
  of which carries at least 3 audio channels per MHz.
- A continuous-transmit test mode (at least 98 % duty) at both ends of a TDD link for emission
  testing.

## Detailed description (one embodiment)

The embodiment below is one example of the general form. All values are design values from a
capacity study; none has been measured.

### Numerology

The complex sample rate is 6.4 MS/s in both directions. A 1 ms frame is then exactly 6 400 samples.

| Parameter | Downlink | Uplink |
|---|---|---|
| FFT size | 256 | 128 |
| Sub-carrier spacing | 25 kHz | 50 kHz |
| Useful symbol time Tu | 40 µs | 20 µs |
| Cyclic prefix | 5 µs = 32 samples (1/8 of Tu) | 5 µs = 32 samples (1/4 of Tu) |
| Symbol period Ts | 45 µs (288 samples) | 25 µs (160 samples) |
| Used sub-carriers | 216 (indices -108..+108, DC null) | 108 (indices -54..+54, DC null) |
| Occupied band | 5.425 MHz | about 5.4 MHz (same edges) |
| Range mode CP | 10 µs = 64 samples | 10 µs = 64 samples |
| Range mode Ts | 50 µs | 30 µs |

The CP is the same length in samples in both directions in every mode: 32 samples, or 64 in the
Range mode. Only the useful symbol time differs. The CP fraction is therefore 1/8 on the downlink and
1/4 on the uplink.

The highest used sub-carrier is at 108 x 25 kHz = 2.7 MHz on the downlink and 54 x 50 kHz = 2.7 MHz
on the uplink, so both directions occupy the same band and keep the same guard to the channel edges.

**Why the numerologies differ.** The downlink carries most of the bits, so it wants a low CP
overhead: 11.1 % at N = 256 and CP 5 µs. The uplink is made of short bursts, so it wants a short
symbol. With K >= 2 symbols per burst the shortest burst is 2 Ts: 50 µs at N = 128, 90 µs at
N = 256, 170 µs at N = 512 [calc]. Using N = 128 in both directions would cost about 10 % of downlink
capacity (80 % against 89 % symbol efficiency); using N = 256 in both would cost about 45 % of uplink
capacity [calc].

**Why the CP is 5 µs.** The uplink CP must hold the channel's excess delay plus the round-trip spread,
since there is no timing advance. Budget at CP = 5 µs: 1.5 µs excess delay + 2 µs round trip
(300 m) + 0.5 µs pack timing error + 0.5 µs filter transients = 4.5 µs [calc from estimates]. A 5 µs
CP therefore covers a site of up to about 300 m and a 10 µs CP about 1 km (round trip 6.7 µs at
1 km). The downlink CP needs no round-trip allowance, because each pack times its own FFT window, but
it is kept equal to the uplink CP.

**Rules held by the numerology.**

- Downlink symbols occur only in the N = 256 part of the frame, uplink symbols only in the N = 128
  part. No short downlink symbol (for example an acknowledgement or control symbol from the base
  station) is placed in the uplink part, and no uplink symbol in the downlink part.
- The CP lengths are equal in samples.
- The numerology is not signalled. It follows from the mode, which packs find by blind detection.
- The uplink is plain OFDM, with no DFT spreading.

### Frame

```
|<-------------------------------- one frame Tf --------------------------------->|
| DL | DL | ... | DL | G1 | UL slot 0 | UL slot 1 | ... | UL slot U-1 | G2 |
|<-- one broadcast -->|    | K x 25 us | K x 25 us |     |             |    |
     burst, N=256,           N=128, CP 5 us, K >= 2 symbols per burst
     45 us symbols           pack in slot u starts at  end_of_DL + G1 + u*K*25 us
```

- **Guards.** G1 (downlink to uplink) and G2 (uplink to downlink) are about 25 µs each [est]. Each
  covers a transceiver's receive/transmit turnaround and PA ramp (about 10-15 µs, est), the round
  trip (2 µs at 300 m) and the transmit and receive filter group delays (about 5 µs). Time left over
  after the layout is added to the guards. The real turnaround of the chosen transceiver is an open
  design input.
- **No gaps between uplink slots.** A far pack's late tail falls in the CP of the next burst, which
  the CP budget above allows for.
- **Burst period N_cyc.** A pack's slot recurs every N_cyc frames (N_cyc = 1, 2 or 4 in the modes
  below). Each burst carries N_cyc x Tf of audio. N_cyc sets the uplink latency, not the downlink's.
- **Positions.** With U slots per frame there are U x N_cyc positions per carrier. A pack holds one
  position (slot u, frame phase p) and transmits in slot u of every frame whose index within the
  N_cyc-frame cycle equals p. In the embodiment the frame index is counted from a frame sequence
  number among the downlink burst's fixed control fields, which every pack decodes. How a pack comes
  to hold a position (set on the pack, loaded by a dock, or chosen by listening for a free one) is
  outside this document and is the same as in the companion disclosures; no position, slot or phase
  is ever sent over the air.
- **Two carriers.** When a base station runs two carriers, their frames are aligned in time with the
  same downlink/uplink boundary, so the base station never transmits on one carrier while it
  receives on the other. The two carriers' modes must therefore share their TDD timing.

### Burst sizing for a microphone

A mono microphone at 192 kb/s, plus about 48 bits of per-burst overhead (a 16-bit CRC, a 16-bit
keyed tag and a 16-bit slice of status and pack identifier) [est], needs [calc]:

| Audio per burst | Bits per burst |
|---|---|
| 0.5 ms | 144 |
| 1 ms | 240 |
| 2 ms | 432 |
| 4 ms | 816 |

Airtime per burst at 2 ms of audio (432 bits) [calc]:

| | N = 256, K = 2 (90 µs) | N = 128, K = 2 (50 µs) |
|---|---|---|
| Capacity at 16-QAM 3/4 | about 1 040 bits, 41 % used | about 530 bits, 82 % used |
| Uplink airtime per microphone | 45 µs per ms | 25 µs per ms |

At 1 ms of audio per burst, the N = 256 burst at QPSK 3/4 is under half used, while the N = 128 burst
at QPSK 3/4 is about 90 % used. Sending every 2nd frame (N_cyc = 2) with N = 128 gives each
microphone about 1.8 times less airtime than N = 256 bursts. In the 1 ms layouts below, N = 256 on
the uplink would leave room for 10 stereo mixes plus 16 microphones per carrier, against 24 plus 16
with N = 128 [calc].

### Uplink burst

Each burst spans all 108 used sub-carriers. It uses the one uplink constellation and code rate of the
mode, which are the same for every pack.

| Symbol | Content |
|---|---|
| 0 | Pilots on every 3rd used sub-carrier: 36 pilots. Data on the other 72. |
| 1 .. K-1 | Data on all 108 used sub-carriers. No pilots of any kind (no continual, scattered or phase pilots). |

There is no training symbol, no preamble and no symbol before symbol 0. The pilot-rich first symbol
is sent only by packs, on the uplink; the base station's downlink has no such symbol.

**Pilot positions.** Used sub-carriers are numbered 0..107 from the lowest frequency (DC excluded).
Pilots are on numbers 0, 3, 6, ..., 105. The pilot spacing is 3 x 50 kHz = 150 kHz, which resolves
channel delays up to Tu/3 = 6.7 µs, more than the 5 µs CP [calc].

**Pilot values.** Each pilot value is a fixed, known point of the burst's data constellation. With
QPSK the pilots are the QPSK points; with 16-QAM they are the corner points (+-3 +- 3j) or the inner
points (+-1 +- j) of the 16-QAM grid, not points on the real axis. The pilot sequence is a fixed
pseudo-random choice among those complex points, the same for every pack and every burst in a mode.
Because the comb is every 3rd sub-carrier, the pilot part of the time waveform repeats three times
within Tu. The sequence is checked numerically at design time so that the time waveform is
complex-valued and no repeat is the complex conjugate of another, and no symbol of a burst is the
conjugate of any other. The base station correlates against the pilot reference itself, never
against its conjugate.

**Data.** The pack's coded audio and its status fields (battery, mute, levels, pack identifier) form
one codeword (or a few codewords) with a CRC, bit-interleaved over every data sub-carrier of every
symbol of the burst, including the 72 data sub-carriers of symbol 0. Status bits are inside the coded
and interleaved codeword, never on dedicated sub-carriers.

**Data sub-carriers in a 2-symbol burst at N = 128** [calc]:

| Burst design | Data sub-carriers in 2 symbols |
|---|---|
| Training symbol + data symbol with 4 phase pilots | 104 |
| Pilot comb in symbol 0 + data-only symbol 1 (this method) | 72 + 108 = 180 |

That is 73 % more payload per burst than a training symbol. For K symbols the burst carries
72 + 108 (K - 1) data sub-carriers.

**Net bits per burst** [calc: data sub-carriers x bits per sub-carrier x code rate x 0.98, the 2 %
being an estimate for CRC and padding]:

| K | Data sub-carriers | QPSK 1/2 | QPSK 3/4 | 16-QAM 1/2 | 16-QAM 3/4 |
|---|---|---|---|---|---|
| 2 | 180 | 176 | 264 | 352 | 529 |
| 3 | 288 | 282 | 423 | 564 | 846 |
| 4 | 396 | 388 | 582 | 776 | 1 164 |

These meet the requirement of each mode below: 144 bits (QPSK 1/2, K = 2, 0.5 ms), 240 bits (16-QAM
1/2, K = 2, 1 ms), 432 bits (16-QAM 3/4, K = 2, 2 ms), 816 bits (16-QAM 3/4, K = 3, 4 ms) and 432 bits
(QPSK 3/4, K = 4, 2 ms).

### Uplink reception at the base station

The channel is static over a burst of 50-120 µs: at 600 MHz and walking speed (2 m/s) the Doppler
shift is about 4 Hz [calc]. The pack has already pre-corrected its transmit samples digitally by the
inverse of the carrier offset it measured on the downlink (companion disclosure). The base station,
for each burst and each receive antenna:

```
receive_burst(slot u, antennas a = 0..A-1):
    place FFT windows at the nominal symbol boundaries of slot u
        (CP absorbs round-trip spread and delay spread; no timing advance)
    for each antenna a:
        Y0 = FFT(symbol 0)
        H_p[k] = Y0[k] / P[k]           for the 36 pilot positions k (P = known pilot value)
        H     = interpolate H_p across frequency onto all 108 used sub-carriers
        h     = IFFT(H); zero taps beyond the CP length; H = FFT(h)     # denoise to CP length
                (taps limited to min(CP, Tu/3) with an every-3rd comb)
        optional: timing-offset estimate from the phase slope of H_p (used for this burst only)
    for each symbol s = 0..K-1:
        Ys = FFT(symbol s) per antenna
        combine antennas by maximum-ratio combining per sub-carrier with H
        if s >= 1:
            phi_s = angle( sum_k Zs[k] * conj(decision(Zs[k])) )   # decision-directed common phase
            Zs = Zs * exp(-j*phi_s)
        soft-demap the data sub-carriers of symbol s
    de-interleave, decode, check CRC and tag
```

- The channel estimate comes from symbol 0's pilots alone. The pilots of two symbols are never
  combined into a denser estimate (and only symbol 0 has pilots).
- Residual phase drift after the pack's pre-correction is small: at 50 Hz residual offset the phase
  turns about 0.45 degrees per 25 µs symbol [calc: 50 Hz x 25 µs x 360]. Decision-directed tracking
  removes it. Whether decision-directed tracking alone suffices for K = 3 and K = 4 bursts is to be
  confirmed in simulation (design, not verified).
- Per-burst timing and phase are used only to demodulate that burst. They are not fed into any loop
  that tunes an oscillator or steers the base station's converter or audio clocks.
- **Per-slot gain presets.** The base station knows every slot's timing, so it presets its receive
  gain for each slot from the level of that slot's previous burst (N_cyc frames earlier). This is a
  receiver setting; nothing is transmitted.

### Open-loop uplink power

Packs at different distances arrive at very different levels: on a stage, a pack at 2 m and one at
100 m differ by about 42 dB in path loss at a path-loss exponent of 2.5 [calc]. Within one carrier
the bursts are separated in time and the per-slot gain presets handle this. Between two carriers, a
near pack on one carrier transmits while a far pack on the other does, and the near pack's
out-of-band emissions fall into the other carrier's band (see the two-carrier figures below).
Open-loop power control reduces the spread at the source.

The pack is arranged to do this:

1. It measures the received power of each downlink burst (mean over the burst, or from the pilots),
   averaged over several frames.
2. Because the link is TDD on one frequency, the path loss is the same in both directions. The base
   station transmits at a constant power, known to the pack (a constant of the mode, or a value set
   on the pack), so the pack estimates path loss = base transmit power - received downlink power (with the
   antenna gains assumed).
3. It sets its transmit power to the value that would deliver a target level at the base station:
   P_tx = target received level + estimated path loss, limited to the range between its minimum and
   its maximum (for example 50 mW), and quantised to its power steps.
4. It changes P_tx slowly (averaged estimate, limited step per frame) so that body fading does not
   make the power jump between bursts.

Nothing about power is transmitted: the base station sends no target power, power command, offset,
noise or interference level, and the pack sends no power report. There is no closed loop and no
switching between closed-loop and open-loop operation. The design keeps this optional; with it off,
every pack transmits at its fixed power.

### Pack transmitter duty

One 50 µs burst every 1 to 2 ms is a transmit duty of 2.5-5 %. With a PA at 17 dBm mean and about
10-15 % efficiency the uplink transmitter averages under 0.05 W [est]. The pack's receive front end
is gated off outside the downlink burst (45-55 % of the frame) [est].

### Downlink, for the capacity figures

The downlink is that of the companion disclosure, sized for this numerology: 216 used sub-carriers;
scattered pilots on every 12th sub-carrier shifted by 3 each symbol (18 per symbol); 6 continual
pilots; 192 data sub-carriers per symbol; one constellation and code rate per burst with pilots as
points of it; a burst-wide bit interleaver; LDPC codewords with a CRC; a fixed multiplex. Assumed
overhead [est]: 2 % for CRC and padding, 18 bytes of control and sequence fields per burst, and
24 bits per stream per burst (8-bit descriptor + 16-bit keyed tag). A stereo mix uses a 384 kb/s
codec, a microphone a 192 kb/s mono codec.

### Operating modes

Each mode is a constant set held in base station and packs. The operator chooses one at the base
station; packs find it by blind detection (the burst length differs per mode). Downlink and uplink
each use one MCS for every pack.

**Frame layouts** [calc]:

| Mode | Tf | CP | Downlink | Uplink | N_cyc | Guards | Positions per carrier |
|---|---|---|---|---|---|---|---|
| Performance | 0.5 ms | 5 µs | 5 x 45 µs = 225 µs, 64-QAM 3/4 | 4 slots x 50 µs (K = 2), 16-QAM 1/2 | 2 | 75 µs | 8 |
| Density | 1 ms | 5 µs | 12 x 45 µs = 540 µs, 64-QAM 3/4 | 8 slots x 50 µs (K = 2), 16-QAM 3/4 | 2 | 60 µs | 16 |
| Density-robust | 1 ms | 5 µs | 12 x 45 µs, 16-QAM 3/4 | as Density | 2 | 60 µs | 16 |
| Single-carrier density | 1 ms | 5 µs | 7 x 45 µs = 315 µs, 64-QAM 3/4 | 8 slots x 75 µs (K = 3), 16-QAM 3/4 | 4 | 85 µs | 32 |
| Range | 1 ms | 10 µs | 9 x 50 µs = 450 µs, 16-QAM 1/2 | 4 slots x 120 µs (K = 4, Ts 30 µs), QPSK 3/4 | 2 | 70 µs | 8 |

**Links, latency, range and channel density** [calc; latency components and range inputs partly
estimated]:

| Mode | Per carrier | Two carriers | Latency DL / UL, sub-band codec | Latency DL / UL, zero-delay codec | Range, n = 2.5 / n = 3 | Audio channels per MHz |
|---|---|---|---|---|---|---|
| Performance | 18 stereo + 8 mics | 36 + 16 | 1.75 / 2.02 ms | 1.21 / 1.48 ms | DL 420 / 150 m; UL 550 / 190 m | 7.3 |
| Density | 24 stereo + 16 mics | 48 + 32 | 2.56 / 3.02 ms | 2.02 / 2.48 ms | DL 420 / 150 m; UL 400 / 150 m | 10.7 |
| Density-robust | 16 stereo + 16 mics | 32 + 32 | 2.56 / 3.02 ms | 2.02 / 2.48 ms | DL 700 / 230 m; UL 400 / 150 m | 8.0 |
| Single-carrier density | 14 stereo + 32 mics | not applicable (28 + 64 if doubled) | 2.33 / 5.04 ms | 1.79 / 4.50 ms | as Density | 10.0 |
| Range | 7 stereo + 8 mics | 14 + 16 | 2.47 / 3.09 ms | 1.93 / 2.55 ms | DL 960 / 300 m; UL 730 / 240 m | 3.7 |

Notes on the table:

- **Downlink net rates** per carrier: Performance 8.47 Mb/s, Density 10.16 Mb/s, Density-robust
  6.77 Mb/s, Single-carrier density 5.93 Mb/s, Range 3.39 Mb/s [calc]. Mono IEM mixes cost about half
  a stereo mix (for example 46 mono mixes per carrier in Density).
- **Ranges** assume 250 mW conducted at the base station, a 50 mW pack, two-branch receive diversity
  at both ends, a 10 dB fade margin and design SNRs of a rule-of-thumb kind (BICM capacity + about
  1.5 dB for a short LDPC codeword + 1-2.5 dB implementation loss: QPSK 1/2 3.0 dB, QPSK 3/4 6.0,
  16-QAM 1/2 9.0, 16-QAM 3/4 12.5, 64-QAM 3/4 18.0 dB). With more conservative SNRs derived from
  IEEE 802.11 receiver-sensitivity requirements the distances roughly halve. Above about 300 m the
  5 µs CP runs out before the link budget does; the Range mode's 10 µs CP is good to about 1 km.
  These distances compare modes; they are not promises.
- **Link balance.** The uplink runs about two MCS steps below the downlink because the pack
  transmits about 7 dB less than the base station and is body-worn. A 50 mW pack at 16-QAM 3/4
  reaches about as far as a 250 mW base station at 64-QAM 3/4.
- **Latency model.** Downlink = Tf (one frame of audio accumulated) + 30 µs (encode and IFFT start)
  + the downlink burst length (the burst-wide interleaver means the pack needs the whole burst) +
  100 µs (last FFT, de-interleave, decode) + 50 µs playout margin. Uplink = N_cyc x Tf + 30 µs + the
  uplink burst (K x Ts) + 50 µs decode at the base station + 50 µs margin. A sub-band codec with
  0.54 ms algorithmic delay, or a zero-delay codec, plus about 0.3 ms for the converters, gives the
  analog-to-analog figures. The uplink latency does not depend on the slot position: each pack aligns
  its audio capture block with its own slot, so every microphone has the same delay.
- **Channel density.** Counting a stereo mix as 2 audio channels, every mode carries at least 3.7
  audio channels per MHz in a 6 MHz channel, which meets the WMAS requirement of a mode with at least
  3 audio channels per MHz. The Range mode is the closest to the limit.
- **Use.** Performance meets about 2 ms in both directions and suits performers' own monitors and
  microphones. Density meets 32 IEM outputs plus 32 microphones on two carriers. Density-robust
  trades downlink capacity for downlink range. Single-carrier density serves 32 microphones where
  only one channel is available, at about 5 ms uplink latency. Range serves large outdoor sites.

**Two carriers.** Each carrier occupies its own 6 MHz TV channel. With aligned frames there is no
self-desensitisation at the base station; the remaining problem is uplink near-far between
carriers. The emissions of a pack on one carrier that fall inside the other carrier's occupied band
are [calc, emission model]:

| Channel spacing | At the mask limit | With the modelled PA (Rapp p = 3, 10 dB back-off, 7 dB crest-factor reduction) |
|---|---|---|
| Adjacent channels | -43.6 dBc | -53.7 dBc |
| One channel between | -52.6 dBc | -73.4 dBc |

At an uplink requirement of about 15.5 dB C/I (16-QAM 3/4), the tolerable level difference between a
near pack on one carrier and a far pack on the other is about 28 dB (adjacent, at the mask) to 38 dB
(adjacent, modelled PA), and about 37 dB to 58 dB with one channel between. A 2 m against 100 m
difference is about 42 dB. The two carriers are therefore placed at least one TV channel apart, with
per-slot gain presets at the base station and, optionally, open-loop uplink power at the packs. The
base station uses one PA per carrier, each into its own antenna or through a low-loss combiner, not
one PA carrying both carriers.

### Emission mask practice

- **Rules.** Under 47 CFR 74.861(e) a WMAS may use up to 6 MHz entirely within one TV channel, must
  have a mode of at least 3 audio channels per MHz, and inside +-2.5 B must meet the WMAS mask of
  ETSI EN 300 422-1 V2.2.1 Figure 3 (0 dB inside +-B/2; -40 dB at +-B/2 falling linearly to -60 dB at
  +-B; -60 dB to +-2.5 B; 100 kHz resolution bandwidth for 5 <= B <= 20 MHz). 47 CFR 15.236 applies
  the same 6 MHz, 3-per-MHz and mask rules to unlicensed WMAS. In ETSI EN 300 422-1 V2.2.1 the mask
  levels are relative to the transmitter's output power measured with a resolution bandwidth of at
  least 2.5 B and an RMS detector, so **the reference is the total output power**, not the in-band
  density. Emissions are measured with a peak detector and max hold for at least 60 s. The 99 %
  occupied bandwidth must be 70-100 % of B (4.2-6 MHz here).
- **Guard sub-carriers.** 216 used sub-carriers at 25 kHz (5.425 MHz) leave 287.5 kHz, 11.5 bins,
  from the last used sub-carrier to each channel edge; 39 of the 256 bins are null, counting DC. The
  uplink's 108 sub-carriers at 50 kHz end at the same frequencies. With 232 used sub-carriers
  (5.825 MHz) the filter transition is too narrow and the channel edge fails (-34 dB against -40 dB)
  [calc, model].
- **Edge taper.** Bare OFDM symbols fail the mask by about 17 dB. A weighted overlap-and-add (WOLA)
  taper of 1.25 µs at the symbol edges plus a transmit FIR of about 60-100 taps at 12.8 MS/s passes
  with about 40 dB to spare with a linear PA [calc, model].
- **PA back-off and crest-factor reduction bind.** The limit is the -60 dB floor at +-6 to +-15 MHz,
  where third- and fifth-order regrowth lands, not the band edge. With a Rapp-model PA the mask needs
  about 10-12 dB of output back-off plus clip-and-filter crest-factor reduction to 7-8 dB
  peak-to-average ratio (margin +1.8 dB at 7 dB PAPR, p = 3, 10 dB back-off), or about 8 dB back-off
  with a well-linearised PA [calc, model; real PA AM/PM and memory effects not modelled]. The shaped
  signal's PAPR is 8.4 dB at 10^-3 and 9.7 dB at 10^-4. A 250 mW base-station output then needs a PA
  of about 32-34 dBm saturated; a 50 mW pack needs about 27 dBm saturated. The mask model was run for
  the downlink numerology; the uplink is arranged to use the same shaping and back-off.
- **Test mode.** ETSI tests non-continuous (TDD) transmitters in a mode of at least 98 % duty cycle
  occupying every resource. Both the base station and the pack therefore have a continuous-transmit
  test mode, and the pack's PA is arranged to survive it thermally at full power.

## Variants and alternative embodiments

In every variant below, the downlink has no preamble or beacon, no numerology, slot, position,
schedule or power value is transmitted, each numerology is used in one direction only with equal CP
lengths in samples, every uplink burst has at least two symbols, and pilots occur only in the first
symbol of an uplink burst.

### FFT sizes and ratios

In other embodiments the uplink and downlink FFT sizes (N_UL, N_DL) are 64/128, 64/256, 128/256,
128/512, 256/512, 256/1024 or 512/2048, giving ratios of 2, 4 or 8 between the downlink and uplink
sub-carrier spacings. At 6.4 MS/s, N = 64, 128, 256, 512 and 1024 give spacings of 100, 50, 25, 12.5
and 6.25 kHz and useful symbol times of 10, 20, 40, 80 and 160 µs. The CP is 2.5, 5, 10 or 20 µs
(16 to 128 samples at 6.4 MS/s), the same in both directions, chosen to exceed the expected delay
spread plus the largest round-trip time. The sample rate is 1.6 to 40 MHz, scaled with channel
widths of 1.5 to 40 MHz, with sub-carrier spacing = sample rate / N. The used sub-carriers are about
80-90 % of the bins, chosen in each direction so that both directions end at the same band edge. In
another embodiment some modes use the same FFT size in both directions and other modes a smaller
uplink FFT.

### Burst period and positions

In other embodiments N_cyc is 1, 2, 3, 4, 6 or 8; the number of uplink slots per frame U is 1 to 32;
the frame length is 0.5, 0.667, 1, 1.333, 1.5, 2, 3 or 4 ms; different modes use different N_cyc. A
mode may mix packs at several burst periods, for example microphones at N_cyc = 2 and talkback packs
(a 64 kb/s voice codec of the 7 kHz class) at N_cyc = 4, two talkback packs taking the airtime of one
microphone: a 4 ms talkback burst of about 304 bits fits one 50 µs burst at 16-QAM 1/2. A layout may
carry spare positions for slot-choosing headroom, for example a Density variant with U = 10 (20
positions per carrier) and 20 stereo mixes. The frame phase is derived from a frame sequence field in
the downlink control bytes, or from any other frame count that every pack derives identically from
the received downlink.

### Burst length K

In other embodiments K is 2 to 8 symbols. A burst carries 1 to 8 frames of audio, or several
microphones' audio for a pack with several inputs. The guard between uplink slots is 0 (as in the
embodiment) or a fraction of a symbol.

### Pilot density and values

In other embodiments the comb in symbol 0 is on every 2nd, 3rd, 4th, 6th or 8th used sub-carrier, at
a fixed or per-mode offset, with the band-edge sub-carriers included as pilots for interpolation; the
denser combs (every 2nd sub-carrier: delay span Tu/2) are used where delay spread plus round-trip
spread exceeds Tu/3, for example in long-CP modes. Pilots are boosted by 0-4 dB by choosing outer
constellation points. Pilot values are drawn from the QPSK points, the corner points of a 16-QAM or
64-QAM grid, or any set of complex constellation points of the burst's modulation, by a fixed
pseudo-random sequence, a sequence that differs per mode, or a sequence chosen for a low
peak-to-average ratio of symbol 0. Channel interpolation across frequency is linear, cubic, by
DFT-based interpolation, or by a minimum-mean-square-error (Wiener) filter; denoising keeps the
first L taps for L from the CP length to the comb's delay span. Residual phase on the later symbols
is tracked by decision-directed estimation of a common phase per symbol, of a common phase and a
linear phase slope across frequency, or by a first-order loop across the symbols of the burst.

### Modulation and coding

In other embodiments the uplink constellation is BPSK, QPSK, 8-PSK, 16-QAM, 32-QAM or 64-QAM, uniform
or geometrically shaped, one per mode for every pack, with code rates from 1/3 to 7/8. The uplink
code is a short quasi-cyclic LDPC code (about 150 to 2 000 bits), a polar code, a tail-biting
convolutional code or a turbo code, with an 8- to 32-bit CRC and an 8- to 64-bit keyed tag. The
downlink uses QPSK to 256-QAM at rates 1/2 to 5/6, as in the companion disclosure.

### Power control

In other embodiments the pack's power is set in steps of 0.5, 1, 2 or 3 dB, or continuously; the
downlink level is averaged over 2 to 100 frames; the change per frame is limited to 0.5 to 3 dB; the
target received level is a constant of the mode, a value set on the pack, or a function of the
uplink MCS; the downlink level is measured as wideband burst power, as pilot power, or as the
signal-to-noise ratio estimated from the pilots; the maximum power is 10 to 250 mW according to the
band rules; on a pack with two receive antennas the measurement uses the antenna it transmits from,
or the combined level. In another embodiment the pack uses open-loop power only above a downlink
level threshold (close to the base station) and full power below it.

### Modes

In other embodiments the mode set includes: a Performance-1 mode (0.5 ms, uplink QPSK 1/2 every
frame, 18 stereo + 4 microphones per carrier, uplink about 1.5 ms with the sub-band codec); Density
at 64-QAM 2/3 (21 stereo + 16 microphones) or 256-QAM 3/4 (32 stereo + 16) on the downlink; 0.5 ms
layouts with 2, 3 or 4 uplink slots (26, 22 or 18 stereo mixes with 4, 6 or 8 microphones); a 1 ms
layout with 14 downlink symbols and 6 uplink slots (28 stereo + 12 microphones); a Range mode at QPSK
3/4 on the downlink (5 stereo + 8 microphones). Any mode may serve mono mixes instead of stereo. A
base station runs one to eight carriers, each one mode, all with the same TDD timing.

### Bands and channels

In other embodiments the carrier is in 470-608 MHz, 470-698 MHz, 470-790 MHz, a mobile-band duplex
gap, the 1.4 GHz band, the 1.8 GHz band, or the 2.4 or 5 GHz bands, with channel widths of 1.5 to
40 MHz as the band permits, under licensed (for example 250 mW conducted) or unlicensed (for example
100 mW EIRP) rules. Two or more carriers are separated by at least one channel width, or by more
where the measured or modelled leakage requires it.

### Emission control

In other embodiments the edge taper is 0.5 to 2.5 µs, the transmit filter has 30 to 200 taps, the
crest factor is reduced to 6 to 9 dB by clip-and-filter, tone reservation or peak cancellation, and
the PA is linearised by digital predistortion adapted on a processor. The test mode transmits
continuously at 98 to 100 % duty with every used sub-carrier occupied.

### Alternatives not used

The following are not part of the method:

- pilots of any kind (continual, scattered or phase-tracking pilots, or a second reference symbol) in
  any symbol of an uplink burst after the first;
- combining the pilots of two or more symbols into a denser channel estimate;
- a separate uplink training symbol before or instead of the pilot comb;
- a preamble, or a beacon or synchronisation symbol from the base station, or a pilot-rich symbol
  sent by the base station;
- signalling the numerology, FFT size, burst period, slot, position, or a change of any of them;
- downlink symbols in the uplink numerology or uplink symbols in the downlink numerology;
- DFT-spread (single-carrier FDMA) uplink transmission;
- closed-loop power control, power commands, target-power or interference values sent by the base
  station, power reports sent by the pack, or switching between closed- and open-loop power control;
- per-device sub-carrier allocations, resource blocks, or different modulations on different
  sub-carriers;
- an uplink burst of a single OFDM symbol;
- feeding per-burst timing or phase estimates into a loop that tunes an oscillator or a clock.

## Keywords

OFDM; time-division duplex; TDMA; wireless in-ear monitor; wireless microphone; bodypack; two-way
pack; wireless multichannel audio system; WMAS; UHF television band; mixed numerology; uplink FFT
size; sub-carrier spacing per direction; cyclic prefix; uplink burst; pilot comb; front-loaded pilots;
data-only symbols; channel estimation; frequency interpolation; DFT denoising; decision-directed
phase tracking; burst period; every Nth frame; frame phase; slot position; open-loop power control;
TDD reciprocity; per-slot AGC; operating modes; latency; range; link budget; emission mask; ETSI EN
300 422-1; 47 CFR 74.861; 47 CFR 15.236; guard sub-carriers; WOLA; crest-factor reduction; PA
back-off; digital predistortion; continuous-transmit test mode; LDPC; 470-608 MHz.
