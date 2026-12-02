---
title: "Radio-agnostic modular radio architecture for wireless audio equipment: the modem on a pluggable, self-identifying radio module fed framed, already-encrypted blocks, one radio interface with a capability descriptor, software FEC only where the radio lacks it, capacity scaled to the modules counted at boot, and a second radio used by role"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Digital wireless audio equipment, in particular wireless in-ear monitor (IEM) transmitters and
receivers, wireless microphone and instrument receivers, and their firmware: how the radio is
separated from the rest of the unit, both electrically (a pluggable radio module with its own
modem) and in software (one radio interface described by a capability descriptor), so that radios
of very different kinds (a narrowband single-carrier transceiver, a wideband OFDM/TDMA modem, a
packet radio) can be used, mixed, counted and replaced without changing the host hardware or any
software above the radio interface.

## Background and problem

A wireless audio product family usually starts with one radio and later wants another: a
narrowband transceiver first, a wideband multi-channel modem later, or a different chip when a
band or a part's availability changes. If the host board carries the modem (for example an FPGA
on the main board fed with I/Q samples from an RF front end), every unit, including the cheapest
narrowband one, pays for a wideband-capable FPGA and a high-speed I/Q connector, and the host
processor's choice is tied to the modem's needs. If the firmware is written against one radio's
behaviour (packets or a stream, a fixed slot size, a fixed frame period, error correction present
or absent), changing the radio means rewriting the transport and the audio pipeline.

Products also come in sizes: a transmitter with one radio serves a few mixes; with two radios it
serves twice as many. Building and testing one firmware per size, or gating the second radio's
capacity behind a licence, adds cost and is not wanted. Finally a second radio means different
things in different roles: a transmitter has nothing to gain from transmitting the same mixes on
two antennas, but a receiver gains from a second antenna.

## Summary

- The **modem lives on the radio module**, not on the host. The host-to-module interface carries
  framed, already-encrypted audio blocks (and, for a module without error correction, already
  error-protected ones). A **narrowband module** is a transceiver run in synchronous direct mode:
  the host streams the framed bits to its data and clock pins. A **wideband module** is an I/Q
  transceiver front end plus an FPGA running an OFDM/TDMA modem, entirely self-contained: the host
  streams the same framed blocks and the module's FPGA places them on the air. The host never
  sees I/Q, OFDM symbols or modem timing beyond a block period.
- In firmware **every radio is one implementation of one radio interface** with a **capability
  descriptor** read once at start-up: how the radio presents air time (on-demand packets, a
  continuous stream, a superframe of sub-slots), the slot period, the sub-slots per period with
  their sizes and directions, whether the radio corrects errors itself, whether it checks frame
  integrity itself, whether it delivers an air-frame tick, which measurements come with a frame,
  which periods it keeps for its own signalling, and its frequency and power ranges. No code above
  the interface may name a concrete radio or assume any of these properties.
- **Software error correction is inserted only when the descriptor says the radio has none**; a
  radio with internal FEC (for example LDPC in a wideband modem) skips the software step.
- **Radio modules are self-identifying** (an ID EEPROM on each module) and **counted at boot**:
  firmware is built for the maximum number of radio sockets and scales mixes and receivers to the
  number present, so one firmware serves one- and two-radio units, a second radio added in the
  field works with no reflash, and capacity is never gated by a licence.
- **The second radio is used by role**: in a transmitter it is a second carrier with its own
  mixes; in a receiver it is a second, complete diversity receiver on the same carrier.

## General form of the method

1. Partition the wireless audio unit into a host (codec, framing, encryption, control, user
   interface) and one or more removable radio modules. Put the modem, whatever its kind, on the
   module.
2. Define one host-to-module interface that carries, per block period, a block of bits that is
   already framed for the transport and already encrypted by the host (and already protected by
   the host's error-correcting code if the module has none), plus a control bus for configuration,
   an interrupt, a reset/shutdown line, a boot-select line, a frame or slot timing reference, a
   reference clock, power and an identification memory; reserve spare high-speed lanes on the
   connector so a later module can use a faster block link.
3. On a narrowband module, the host clocks the framed block stream directly into the transceiver's
   synchronous direct (raw-bit) mode with the transceiver's own bit clock; on a wideband module,
   the host hands the same blocks to the module's processor or FPGA, which schedules them into its
   own air frame (sub-slots, sub-carriers, coding) and returns received blocks the same way.
4. In host firmware, model every radio as an implementation of one radio interface whose
   capability descriptor states: its kind (packet, continuous stream, superframe); its slot period;
   a list of sub-slots per period with size and direction; error correction (none, or internal
   with a rate); integrity check (none, or internal); whether it delivers an air-frame tick; which
   per-frame measurements it reports (RSSI, SNR, antenna branch); periods it reserves for its own
   signalling; frequency range and step; transmit power range.
5. At start-up, read the descriptor once and configure everything above the interface from it:
   map transport blocks onto slots (one block per slot for stream and superframe radios; blocks
   packed into frames of at most the maximum frame length for packet radios); leave reserved
   periods out of the audio timeline at both ends; insert the software error-correcting code only
   when the descriptor says the radio has none; verify integrity in software (with the transport's
   keyed tag and code checks) when the radio does not.
6. Forbid, and check mechanically where possible, any code above the interface naming a concrete
   radio type, importing a radio driver, or assuming packet versus stream, slot size, frame period,
   error-correction presence or the number of sub-slots.
7. Give every radio module an identification memory that the host reads at boot; count the
   modules present; size all static resources for the maximum number of sockets and scale the
   number of carriers, mixes or receive channels served to the number present. Select each
   module's driver from its identification memory.
8. Use the radios by role: in a transmitting unit each radio is a separate carrier carrying
   separate mixes; in a receiving unit the radios are complete receivers on the same carrier, each
   drained by its own task with no shared bus, and their copies are combined by a per-block
   decision in common receiver code; a module with internal diversity presents itself as one radio
   and reports the branch per frame.

**Each of the following is also disclosed on its own and in any combination:**

- A wireless audio host whose radio interface carries framed, encrypted audio blocks rather than
  I/Q samples, so that a narrowband transceiver module and a wideband FPGA-modem module plug into
  the same socket.
- Putting the FPGA of a wideband audio modem on the radio module rather than the host board, so
  narrowband units carry no FPGA and no I/Q connector.
- A radio capability descriptor for audio transport with the fields listed in step 4, read once at
  start-up, with sub-slot lists and internal-FEC flags present from the first version so a
  multi-slot wideband radio needs no change above the interface.
- Inserting software FEC between the transport and the radio only when the radio's descriptor
  says it has none, and selecting among software FEC profiles by a latency/robustness setting.
- A per-radio schedule of periods the radio keeps for its own signalling, which both transmitter
  and receiver leave out of the audio timeline instead of concealing.
- A simulator radio implementing the same interface with configurable capabilities and per-branch
  loss, burst, bit-error, delay and reorder models, so that every capability combination has a
  test.
- Counting self-identifying radio modules at boot and scaling capacity to the count, with one
  firmware built for the maximum, so a unit is upgraded by plugging in another module, and with no
  licence gating of capacity.
- Using a second radio as a second carrier when transmitting and as a diversity receiver when
  receiving, in the same product family and with the same module.
- One host contract presented by modules with different radio chips, the host choosing the driver
  from the module's identification memory.
- A radio slot connector specified for the most demanding future module (spare high-speed
  differential pairs, a TDM audio port, a reference clock input, a frame sync) while the first
  host leaves the unused lines open.

## Detailed description (one embodiment)

The embodiment is a rack-mounted IEM transmitter (the "rack") and body-worn receivers ("packs"),
with a narrowband radio module built and a wideband module designed against the same interface.
Every number below is one example of the general form.

### 1. The layers

```
application / profile   board, role, features (build-time configuration)
  runtime               task wiring, statistics, live reconfiguration, diversity merge
    payload             audio: blocks, block pump, playout, concealment, clock trim
      codec             sub-band or full-band ADPCM (audio), PCM for bench
      transport         block header, period, keyed tag, keystream (encryption)
        slot mapper     blocks -> air slots; software FEC and checks per radio capability
        == boundary: one radio interface + its capability descriptor ==
        radio adapters  packet radio | transceiver direct mode | transceiver packet mode |
                        simulator | wideband FPGA modem
        physical        SPI + IRQ | SPI + bit port + DMA | SPI + IRQ | none | QSPI/parallel + IRQ + SYNC
```

The rule that makes a new radio "a different radio layer and nothing else": no software above the
boundary names a concrete radio type, imports a radio driver, or assumes packet versus stream, the
slot size, the frame period, the presence of FEC or the number of sub-slots. All of these are read
from the descriptor at start-up. A build-time audit enforces the import half of the rule; review
enforces the rest.

### 2. The radio interface and its capability descriptor

The interface is written as an asynchronous trait. Its shape (field and method names are those of
the embodiment's interface):

```rust
pub enum PhyKind { PacketRadio, ContinuousStream, Superframe }
pub enum Dir { Down, Up }                       // transmitter-to-receiver, or back
pub struct SlotDesc { id: u8, bytes: u16, dir: Dir }   // payload bytes after the radio's own framing/FEC
pub enum FecCaps { None, Internal { rate: (u8, u8) } } // None: software adds FEC if the mode wants it
pub enum CrcCaps { None, Internal }             // None: software checks; crc_ok is always true
pub struct MetaCaps { rssi: bool, snr: bool, antenna: bool }
pub struct DropSchedule { interval: u32, phase: u32, blocks: u32 } // periods the radio keeps

pub struct PhyCaps {
    kind: PhyKind,
    drops: DropSchedule,
    slot_period_us: u32,               // 0 = on demand (packet radios)
    tx_slots: &'static [SlotDesc],
    rx_slots: &'static [SlotDesc],
    fec: FecCaps,
    crc: CrcCaps,
    sync_tick: bool,                   // delivers an air-frame tick with a frame
    meta: MetaCaps,
    freq_min_khz: u32, freq_max_khz: u32, freq_step_khz: u32,
    tx_power_min_dbm: i8, tx_power_max_dbm: i8,
}

pub trait Phy {
    type Config;                                        // modem parameters, or modem id + MCS, or superframe layout
    fn caps(&self) -> &PhyCaps;
    async fn configure(&mut self, cfg: &Self::Config) -> Result<(), PhyError>;
    async fn set_frequency_khz(&mut self, khz: u32) -> Result<(), PhyError>;
    async fn set_tx_power_dbm(&mut self, dbm: i8) -> Result<(), PhyError>;
    async fn next_tx_slot(&mut self) -> TxSlot;         // packet radios return at once; others when the slot opens
    async fn tx(&mut self, slot: u8, bytes: &[u8]) -> Result<(), PhyError>;
    async fn tx_begin(&mut self, slot: u8) -> Result<(), PhyError>;  // a block handed over in parts
    async fn tx_part(&mut self, bytes: &[u8]) -> Result<(), PhyError>;
    async fn tx_end(&mut self) -> Result<(), PhyError>;
    async fn rx(&mut self, buf: &mut [u8]) -> Result<RxMeta, PhyError>;
    async fn rssi_inst(&mut self) -> Result<i16, PhyError>;
    fn max_frame_len(&self, slot: u8) -> usize;
    fn drops(&self, period: u32) -> bool;               // from caps().drops
}
```

- `TxSlot` = {sub-slot id, period counter}. Stream and superframe radios open every sub-slot of a
  period in ascending id before the counter advances.
- `RxMeta` = {sub-slot, length, period, RSSI, SNR, antenna branch, integrity-ok flag, sync tick,
  partial bits}. The integrity flag is false when the radio's internal check failed or when a
  stream radio's own framing check (its sync word) failed; the bytes are still delivered so that
  software decides. "Partial bits" non-zero marks a block still arriving: the first bits of its
  payload are handed up early for streaming decode, and the whole block follows as its own frame.
- Errors: configuration, I/O, time-out (the slot closed before the block was handed over, or no
  frame arrived), frame (too long or unknown slot), unsupported (for example `tx_begin` on a
  packet radio, which only a stream radio accepts).
- `DropSchedule`: `blocks` consecutive periods ending at `phase` in every `interval` are kept by
  the radio (for example a packet-handler header and its settle period on a stream radio). Both
  ends leave them out of the audio timeline: the transmitter reads no input for them and the
  receiver plays nothing for them, so audio runs that fraction slower than the period clock and
  the rate matching at each end absorbs it. Concealing those periods instead put an audible tick on
  every one. For example interval 750, phase 375, 2 blocks drops periods 374 and 375 of every 750.

How the four radios of the embodiment fill the descriptor:

| | Packet radio (control link) | Transceiver, synchronous direct mode (audio) | Transceiver, packet mode (fallback) | Wideband FPGA modem (designed) |
|---|---|---|---|---|
| kind | PacketRadio | ContinuousStream | PacketRadio | Superframe |
| slot period | on demand (0) | 333 µs (3000 blocks/s) | 500-1000 µs | about 1 ms |
| tx slots | 1 x up to 64 B | 1 x 38 B (stereo pair carrier) or 24 B (single-mix carrier) | 1 x up to 64 B | 8 down x N B + uplink slots |
| FEC | none: software adds | none: software adds | none: software adds | internal (LDPC): software skipped |
| integrity | internal (chip CRC) | none: software checks | internal | internal |
| sync tick | no | yes: block boundary from the bit port | no | yes: superframe tick |
| diversity | two instances merged above | two instances merged above | same | one instance, internal; branch in `antenna` |
| physical | SPI + IRQ | SPI control + bit port (data, clock) + DMA | SPI + IRQ | QSPI or parallel + IRQ + SYNC |

The direct-mode adapter owns its in-band framing: it inserts a sync word and a short period header
into the continuous bit stream on transmit and hunts for the sync word on receive. Above it, the
transport sees "a 38-byte slot every 333 µs", the same thing it would see from any other radio.

### 3. What is configured from the descriptor

- **Block-to-slot mapping (built).** For `ContinuousStream` and `Superframe` radios one bare
  transport block goes in each slot: the radio's period is the block period. For `PacketRadio`
  the transport's blocks are packed into frames no longer than `max_frame_len(0)`.
- **Reserved periods (built).** The transmitter's block pump skips input for `drops(period)`;
  the receiver's playout never schedules them.
- **Software FEC (designed rule; the error-correcting code and link modes are built).** With
  `FecCaps::None` the transport adds its own protection inside each block, chosen by the operator's
  link mode: detection-only parity (two parity bits per group per mix) in the lowest-latency mode;
  a shortened binary BCH code over the most important bits (rate about 4/5, for example BCH(127,113)
  shortened to (70,56), two errors corrected) in the default mode; BCH over every bit in the range
  mode; a one-error BCH over every bit in the full-band direct mode. The plan's two named profiles
  are "lowest latency" (detection only, about 1.5 ms end to end, estimated) and "robust" (rate-4/5
  block code over 333 µs blocks, about 1.9 ms, estimated). With `FecCaps::Internal` the software
  code is skipped and the block carries audio in its place. The order inside the host is fixed:
  keyed tag over the descriptor and protected bits, then the error-correcting parity over
  descriptor, tag and protected bits, then a keystream over all of it; the module receives the
  result, so it is "already encrypted" whichever radio it is.
- **Integrity.** With `CrcCaps::None` the integrity flag is always true and the common receiver
  code decides from the code's checks and the keyed tag. No per-block CRC is added in software.
- **Measurements.** RSSI, SNR and antenna branch are shown and logged only where `meta` says they
  exist.

### 4. The simulator radio

A host-only simulator implements the same interface. An "air" is shared by one transmitter and any
number of receivers; time is the transmitter's period counter. Per receiver branch it models: loss
(a probability that a loss event starts at a period, then `burst` periods dropped), independent
bit errors (with `CrcCaps::Internal` a flipped frame is delivered with the flag false; with `None`
it is delivered as is), delay in periods and random jitter (which reorders). Three shapes are
defined:

| Shape | Kind | Period | Slots | FEC | Integrity | Tick | Meta |
|---|---|---|---|---|---|---|---|
| stream | ContinuousStream | 333 µs | 1 x 38 B down | none | none | yes | RSSI |
| packet | PacketRadio | on demand | 1 x 64 B | none | internal | no | RSSI, SNR |
| superframe | Superframe | 1000 µs | 8 x 48 B down + 1 x 16 B up | internal, rate 2/3 | internal | yes (on slot 0) | RSSI, SNR, antenna |

Tests that keep the wideband case from rotting: the superframe shape delivers 8 x 48 x 1000 bytes
a second downlink; 50 periods yield 450 frames, each tagged with its sub-slot and period, the tick
only on slot 0; a second receiver branch reports antenna 1. A bit-error test checks that the
packet shape flags corrupted frames while the stream shape passes them through for software.

### 5. The radio module and its host interface

The radio is a pluggable module on its own socket, like the unit's audio input modules. The
narrowband module carries a transceiver with its own modem, its RF front end, its own antenna
connector, its own regulator, buffers on every host line and an ID EEPROM; RF never crosses the
host interface. Its host signals (host's view):

| Group | Signals |
|---|---|
| Block stream | DATA (bidirectional), DIR (host selects who drives DATA), DCLK (bit clock from the radio) |
| Control | SPI (SCK, MOSI, MISO, chip select), nIRQ from the radio |
| Reset and boot | SDN (shutdown/reset, held asserted until the host speaks), nBOOT (boot select, read only at reset) |
| Identity | I2C to the ID EEPROM |
| Power | 3.3 V in; the module regulates its own supply |

In transmit the host shifts each 330-bit block (16-bit sync word, 8-bit period header, 304-bit
payload, 2 guard bits) into the transceiver's synchronous direct mode at the radio's bit clock,
3000 blocks a second at 495 ksym/s 4-GFSK. The host's bit port counts the radio's clock edges, so
the radio paces the host. In receive the transceiver's demodulated bits and recovered clock come
back on the same lines. The block payload (38 bytes) is exactly what the transport produced:
encrypted, tagged and, for this module, FEC-protected by the host.

The radio-socket contract is specified for the most demanding module foreseen, while the first
host leaves the unused lines open:

- the framed-block link above, SPI configuration, a frame/slot sync, an interrupt, a reset and the
  ID memory;
- a **reference clock input** so a module can lock to the host's clock;
- a **TDM audio port** (bit clock, frame sync, data down, data up) for a module with its own
  processor;
- **six high-speed differential pairs** for a faster block link (or, if ever wanted, I/Q);
- four 3.3 V pins rated 0.5 A each (about 6.6 W).

Compatibility rules are those of the input-module slot: the host drives nothing on a pin it does
not implement, a module leaves unimplemented pins open, the module's ID EEPROM names the contract
revision it was built to, and later revisions only give meaning to reserved pins.

**Wideband module (designed, not built).** An I/Q RF transceiver plus an FPGA running an OFDM/TDMA
modem with a superframe of about 1 ms carrying 8-16 downlink stream slots and uplink slots, with
internal LDPC and integrity checks. Its host adapter implements the same interface with
`kind = Superframe`, `fec = Internal`, `sync_tick = true` and one slot descriptor per stream, and
talks to the FPGA over QSPI or a parallel bus plus an interrupt and a SYNC pin. That link is a
"modem host protocol" documented and versioned from v1 when the FPGA work starts. The module's
air format is outside this document. Everything above the interface (codec, transport, encryption,
key handling, playout, user interface, configuration) is reused unchanged; the receiver runtime
already handles "N blocks arrive per period, keep mine", because the narrowband case is N = 1 of
the same code. The FPGA is therefore a decision made when the wideband module is built, never a
host-board cost, and the host processor is chosen only for the codec, framing, encryption and
control load.

**Alternative not used:** wiring the radio's I/Q lines to an FPGA on the host board. It forces a
large wideband-capable FPGA and a high-speed I/Q connector onto every narrowband unit.

**Two radio chips behind one contract.** A module with a sub-GHz system-on-chip (running its own
firmware: radio set-up, direct mode, channel, power and RSSI commands received over the control
SPI) and a module with a plain transceiver (configured by the host over SPI with the chip's own
command set) present the same pins. The host is arranged to read the module's ID EEPROM and
select the matching radio driver; the direct-mode block stream, bit ports and deframer above the
driver are identical.

### 6. Counting radio modules and scaling capacity

The rack has two radio sockets. At boot it reads each socket's ID EEPROM (I2C address 0x50 on the
module); a module that acknowledges is present: the acknowledge is the presence signal the firmware uses. Each socket's EEPROM must be distinguishable by the host:
by a bus per socket, an I2C multiplexer, or a socket-specific address. (The carrier ties the
socket's standard presence finger to ground; the module itself has no presence pin.)

| Radios present | Carriers | Stereo mixes (packs) served |
|---:|---:|---:|
| 1 | 1 | 2 |
| 2 | 2 | 4 |

Rules:

- **Build to the maximum, run what is present.** Static resources (task slots, buffers, bit
  ports, per-carrier state) are sized for two radios and four mixes; the runtime uses the detected
  count. One firmware image serves both sizes of unit, so there is one build, one test, one
  signature and one update.
- **Field upgrade.** A one-radio unit becomes a two-radio, four-mix unit by plugging in a second
  radio module: no reflash and no service call.
- **No capacity licensing.** All hardware present is used; there is no key that enables the
  second radio.
- The count is a hardware-population fact read at run time; radio parameters (band, modulation,
  codec, role) remain build-time configuration.
- Each radio has its own control SPI on the host (a shared bus would work, but separate buses cost
  nothing and keep the radio tasks independent), and its own bit port.

### 7. Radio count by role

- **A transmitter uses one radio per carrier.** There is no transmit diversity: the unit transmits
  from one antenna per carrier. In a two-radio IEM transmitter the second radio is a second
  carrier on its own frequency carrying its own two mixes, with its own control blocks that
  describe only that carrier's layout. The same content is not sent on both carriers, and mixes
  are not moved between carriers on a schedule.
- **A receiver uses two radios for antenna diversity.** The IEM pack has two radios; a microphone
  and instrument receiver rack uses its two radios as diversity branches. So the same two-radio
  rack hardware is either four IEM mixes (transmitting) or up to two microphone/instrument
  channels with diversity (receiving): the second radio buys a carrier when transmitting and an
  antenna when receiving.
  Body-worn microphone and instrument transmitters use one radio.
- **Diversity merge.** Two instances of the radio interface, one per radio, both tuned to the
  same carrier, are each drained by their own task and merged through a channel into one
  receiver. (Racing both radios' interrupt waits in one select had left the losing radio's
  interrupt pending and caused heavy loss on an earlier receiver; one task per radio removed it.)
  The receiver labels every copy with its branch and, for each period, makes one decision in the
  common receiver code: when both copies are present and differ, both are error-corrected and both
  are tag-checked, every time, and one whole copy is played, chosen by fixed rules; no bit is moved
  from one copy into the other (that pairing method is described in its own disclosure). The
  receiver's playout time is fixed and does not move with which radio delivered first. A radio
  module with internal diversity presents one instance and reports the branch in `RxMeta.antenna`.

## Variants and alternative embodiments

- **Module contents.** In other embodiments the narrowband module carries any transceiver or
  system-on-chip with a synchronous direct, transparent or raw-bit mode, or a packet mode used as a
  stream (Si446x, EFR32 Series 2 FG23/FG28/FG25, Semtech SX126x/LR11xx, TI CC1xxx/CC13xx, Analog
  Devices ADF70xx, Nordic, NXP); the wideband module carries an RF transceiver with I/Q (AD936x,
  LMS7002, AT86RF215 and others) and an FPGA, an ASIC modem, a DSP or an SDR processor; or a
  module carries a complete Wi-Fi, UWB, DECT, Bluetooth LE Audio or proprietary modem behind the
  same block interface. A module may hold one, two or more radios, each presented as its own
  interface instance or as one instance with internal diversity.
- **Host-module link.** In other embodiments the framed blocks travel over a synchronous bit
  stream (one bidirectional line with a direction line, or separate lines), SPI, QSPI, SDIO, a
  parallel bus, I2S/TDM, a UART, USB, Ethernet, or SerDes/LVDS lanes; the module supplies or takes
  the bit clock; a frame-sync line, a tick message or the block boundaries themselves mark periods;
  the control bus is SPI, I2C, UART or a message channel on the same link. In other embodiments a
  module with its own processor returns decoded audio on a TDM port instead of blocks (the module
  then also runs the codec and decryption), or takes audio and does all of codec, framing and
  encryption itself.
- **Encryption and FEC split.** In other embodiments the host adds no FEC and a module without
  a hardware code adds one in software on its own processor; the host adds an outer code and the module an
  inner code; encryption is any stream cipher, block cipher mode or none; the keyed tag is any
  MAC of 8 to 128 bits.
- **Descriptor contents.** In other embodiments the descriptor also carries a latency figure, a
  list of supported modulations or MCS values, supported bandwidths, the number of carriers a
  module can run, antenna count, a maximum duty cycle, a regulatory region, a firmware version,
  per-slot priorities or a capability bitmap; it is read from the module's ID memory, queried from
  the module's firmware, compiled into the driver, or any combination. The kinds may include a
  frequency-hopping radio, a TDD radio with uplink and downlink sub-slots, or a full-duplex radio.
- **Software FEC.** In other embodiments the software code is a BCH, Reed-Solomon, Hamming,
  Golay, convolutional, LDPC, polar or turbo code, at rates 1/2 to 15/16, over the whole block or
  over the most important bits, with or without interleaving; the selection may also depend on the
  descriptor's internal code rate (adding an outer code only above a rate), on the link mode, or on
  the number of mixes.
- **Counting.** In other embodiments presence is detected by a presence pin, a resistor or strap
  code, a module's response on the control bus, an RF self-test, or USB/PCIe enumeration; units
  have one to sixteen radio sockets; capacity scales by carriers, by mixes per carrier, by
  receive channels or by uplink slots; modules of different kinds may be mixed in one unit (one
  narrowband and one wideband), each driven by its own driver.
- **Roles.** In other embodiments a second radio is a spare carrier, a scanner that measures the
  band while the first carries audio, a backup transmitter on standby, a receiver for a return
  channel, a third or fourth diversity branch, or switches role at run time between an extra
  carrier and a diversity receiver; a two-radio receiver may receive two different carriers
  (twice the channels, no diversity) as an operator choice.
- **Products.** In other embodiments the host is an IEM transmitter, a bodypack or handheld
  transmitter, an IEM or microphone receiver, a bidirectional base station, an intercom base or
  beltpack, a wireless instrument system, a stage box, or a mixing console with a wireless option;
  the module may be soldered down in a space-limited product and socketed in a serviceable one.
- **Software structure.** In other embodiments the interface is a C function table, a C++
  abstract class, a Rust trait object or generic, a message protocol to a separate radio
  processor, or an operating-system driver interface; the audit is a linter rule, a dependency
  graph check or a code-review checklist.

## Keywords

radio abstraction; capability descriptor; PHY trait; radio-agnostic transport; modular radio;
pluggable radio module; modem on module; framed encrypted blocks; narrowband and wideband
interchangeable; synchronous direct mode; FPGA modem; OFDM; TDMA; superframe; sub-slots; software
FEC; internal FEC; BCH; LDPC; simulator PHY; ID EEPROM; self-identifying module; autodetect radio
count; capacity scaling; field upgrade; no licence gating; diversity by role; second carrier;
wireless in-ear monitor; wireless microphone receiver
