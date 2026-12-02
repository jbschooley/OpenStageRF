---
title: "Hot-swappable audio input/output modules for audio equipment: a module slot carrying TDM lanes, a selectable clock source from any module, a versioned slot contract in module ID memory and a hot-insertion reset rule, with a wireless monitor transmitter as the embodiment"
author: "Anonymous"
date: "2026-10-11"
---

**Defensive publication.** This document is published to place the methods it describes in the
public domain as prior art. License: CC BY 4.0.

## Field

Audio equipment that accepts removable, interchangeable audio input and output modules (analog,
digital console links, audio-over-network, word clock and others), and the slot interface,
identification, clocking, reset and routing by which such equipment uses them. This includes
wireless in-ear monitor (IEM) transmitters, wireless microphone receivers, bidirectional wireless
audio base stations, intercom base stations, mixing consoles, stage boxes, digital snakes,
amplifiers, audio interfaces and recorders. The embodiment described in detail is a rack-mounted
wireless monitor transmitter.

## Background and problem

Many audio products take audio from, or deliver it to, equipment that speaks one of many formats.
In the embodiment's case, a wireless monitor transmitter takes a few audio channels from a mixing console and sends them
over the air to body-worn receivers. The console feed can arrive in many forms: analog line
level, a console's proprietary digital personal-monitor link, a networked audio protocol, or an
AES-standard digital link. Building one transmitter variant per input type multiplies hardware
variants, and fixing the input type at manufacture means a user who changes consoles needs a new
transmitter. A bidirectional unit (one that also receives microphones from the body-worn devices)
must in addition send audio out to the console.

Digital inputs also bring a clocking problem. Every digital source runs on its own sample clock.
If the transmitter samples or transmits on a different clock, it must either rate-convert every
channel or drop and repeat samples. The radio's own symbol rate is a third clock that has to be
reconciled with the audio clock.

Finally, plug-in modules must be safe to insert into a running unit, must identify themselves
so firmware can configure them, must be field-updatable when they contain a processor, and must
not disturb the host processor's own boot when the module drives a line the host samples at
reset.

## Summary

The transmitter (the "rack") has one or more rear module slots, all identical. Each slot is a
60-position, 1.00 mm pitch edge-card socket (58 contacts after a polarising key) mounted at the
host board's edge; the module is a 60 x 72 mm card whose front edge carries plain gold fingers,
so the module needs no connector part. Two slots fit a half-rack unit and four fit a 1U unit.

Each slot carries:

- four TDM audio lanes into the host and four out of the host, each lane running TDM-8 or TDM-16
  framing as the module declares, sharing one bit clock, frame clock and master clock;
- bit-clock and frame-clock lines whose direction is set by whether the module or the host is
  the clock master, a separate recovered-master-clock line from a clock-recovering module to the
  host's clock generator, and a LOCK line;
- an I2C bus with an ID/presence EEPROM on the module holding a versioned interface contract, a
  PRESENT pin that the module grounds, an active-low nRST that the host pulls low, an active-low
  nIRQ, an SPI port, four GPIO and two reserved pins;
- +12 V, +5 V and +3.3 V with a fixed per-slot power budget, and a ground opposite every signal.

A reset rule makes hot insertion and host reset safe: the host pulls each slot's nRST low through
10 kohm, so a freshly inserted module is held in reset, and while in reset a module keeps every
line it can drive in high impedance; the host's master clock to a slot is gated off until
firmware enables it.

The rack has one operator-selectable `clock_source`: an internal temperature-compensated crystal
oscillator (TCXO), or the recovered clock of any digital input module. One clock generator locked
to that source produces the converters' master clock and the radio's reference clock, so when the
rack follows a console's clock the over-the-air data rate follows the console as well.

The firmware numbers all channels of all slots in one flat channel space, slot by slot, and an
input router chooses which channels feed each transmitted mix; a mirror output router maps
received microphone streams onto slot output channels. Modules with more channels than the host
receives keep per-channel peak meters in an I2C register block refreshed about 20 times a second.

## General form of the arrangement

In general form, the arrangement is:

1. A host unit has one or more slots, each a connector at which a removable module card mates;
   in the embodiment an edge-card slot whose socket is on the host and whose mating contacts are
   plain fingers on the module card, so the module needs no connector part of its own.
2. Each slot carries one or more serial audio data lanes from module to host and one or more from
   host to module, all sharing one bit clock and one frame clock, plus a master clock line from
   the host, a recovered-clock line from the module to the host's clock generator and a lock line
   from the module.
3. Each slot carries a control bus, a presence signal set by the module, a reset line held
   asserted by a passive pull on the host, an interrupt line, spare lines reserved for later
   revisions of the interface, and supply rails with a fixed per-slot power budget.
4. Each module carries an identification memory readable over the control bus, holding the
   module type, its capabilities (lane counts and framing per direction) and the version of the
   slot interface contract it implements and the oldest version it still supports. The host reads
   it on insertion or at boot and runs the module at the highest version both understand, or
   refuses it.
5. A newly inserted module is held in reset by the host's passive pull, and while in reset it
   keeps every line it can drive in high impedance; the host's master clock to that slot is gated
   off until firmware enables it. The host releases reset and enables the clock only after it has
   seen presence, read the identification memory and configured the module.
6. The host has one selectable clock source: an internal reference or the recovered clock of any
   module. One clock generator locked to it clocks every clock-slave module and, in a wireless
   unit, the radio, so no sample-rate conversion is needed from a source that is the clock master.
7. Host firmware numbers the channels of all modules in one flat channel space, slot by slot, and
   routers select channels from that space for each output feed and place returned streams onto
   module output channels.

Each of the following is also disclosed on its own and in any combination with any other, in any
audio equipment with removable modules:

- Holding a hot-inserted module in reset by a passive pull on the host, with the module keeping
  its outputs in high impedance during reset and the host's master clock to that slot gated off
  until firmware releases it, so that neither a hot insertion nor a host reset lets a module drive
  host lines (including host boot-strap pins) or receive a clock before it is configured.
- An identification memory on each module holding a versioned interface contract (implemented
  version and minimum supported version), with the host negotiating the highest common version,
  running a newer module in a negotiated-down mode, updating an older one, or refusing it with a
  message.
- A single operator-selectable clock source chosen from an internal reference or the recovered
  clock of any inserted module, from which one clock generator derives all converter clocks and a
  radio's reference clock, so the over-the-air rate follows the selected source.
- A lock signal per digital input module (a pin and/or a status register), with unlocked inputs
  treated as silence by the router and shown as unlocked in the user interface.
- Per-channel level meters kept by the module in a register block readable over the slot's
  control bus, for channels the host does not receive as audio, read faster while a channel
  picker is open and slower otherwise.
- A register map by which the host tells a module which of its many source channels to place in
  which lane and time slot.
- Audio lanes in both directions in the same slot, so one module is full duplex (sources in,
  returns out).
- A firmware programming path through every slot (a bootloader over the slot's control bus, an
  FPGA configuration flash written over the slot's SPI, or a lane repurposed during update), plus
  an on-board programming or debug port on every module carrying a processor or FPGA.
- Numbering the channels of all inserted modules slot by slot in one flat channel space, with
  default routes that walk that space in order.
- Compatibility rules: unimplemented pins left open on both sides, later contract revisions only
  giving meaning to reserved pins, and modules populating lanes lowest-first so a host wiring
  fewer lanes still receives the first channels.
- A ground contact opposite every signal contact on a two-face slot, with whole ground columns
  between signal groups.
- A multi-width module spanning adjacent bays, one tab carrying signals and power and the others
  power and ground only, with the extra bays' presence left open so the host sees one module.
- A fixed per-slot power budget with only raw rails on the slot, every analog, phantom or higher
  rail made on the module.

The rest of this document describes one embodiment in detail; every number in it is one choice
among those listed under "Variants and alternative embodiments".

## Detailed description

The embodiment is a rack-mounted wireless monitor transmitter (the "rack").

### 1. Mechanical slot

| Item | Value |
|---|---|
| Socket | 60-position, 1.00 mm pitch, two-face edge-card socket, edge-mount (straddles the host board edge; card coplanar with the host board) |
| Contacts | 30 columns x 2 faces; column 11 is the polarising key (positions 21, 22 absent); 58 contacts |
| Numbering | odd positions on the card's top face, even on its bottom face; column k holds positions 2k-1 (top) and 2k (bottom) |
| Module card | 60 mm wide x 72 mm deep; the finger tab (31.77 mm wide, 8.89 mm deep) is centred on the card's front edge |
| Seating | the card slides straight into the socket; a seated card's tip stops 0.76 mm short of the host board edge |
| Bay pitch | 66.5 mm centre to centre; two bays in a half-rack (19 in / 2) chassis, four across a 1U chassis |
| Panel | each module carries its own faceplate; ~55-66 mm of rear panel per module, enough for two combo jacks, two RJ45, two XLR or a BNC |
| Double-width card | a card spanning two adjacent bays carries a finger tab at each bay's centre; tab A carries all signals and power, tab B power and ground only, and bay B's PRESENT is left open so the host sees one module, declared by tab A's EEPROM |

### 2. Contact assignment

The top face carries the signals; the bottom face is mostly ground, so each top-face signal has a
return directly opposite it. Whole ground columns separate the input lanes from the output
lanes, the lanes from the clocks, and the clocks from control.

| Col | Top (odd) | Bottom (even) |
|---:|---|---|
| 1 | 1 +12V | 2 GND |
| 2 | 3 +5V | 4 GND |
| 3 | 5 +5V | 6 GND |
| 4 | 7 +3V3 | 8 GND |
| 5 | 9 +3V3 | 10 GND |
| 6 | 11 SDA | 12 SCL |
| 7 | 13 nRST | 14 PRESENT |
| 8 | 15 IN0 | 16 GND |
| 9 | 17 IN1 | 18 GND |
| 10 | 19 IN2 | 20 GND |
| 11 | key | key |
| 12 | 23 IN3 | 24 GND |
| 13 | 25 GND | 26 +12V |
| 14 | 27 OUT0 | 28 GND |
| 15 | 29 OUT1 | 30 GND |
| 16 | 31 OUT2 | 32 GND |
| 17 | 33 OUT3 | 34 GND |
| 18 | 35 GND | 36 RSVD |
| 19 | 37 BCLK | 38 GND |
| 20 | 39 FCLK | 40 GND |
| 21 | 41 MCLK | 42 GND |
| 22 | 43 CLK_REC | 44 GND |
| 23 | 45 GND | 46 RSVD |
| 24 | 47 LOCK | 48 nIRQ |
| 25 | 49 SPI_SCK | 50 GND |
| 26 | 51 SPI_MOSI | 52 GND |
| 27 | 53 SPI_MISO | 54 GND |
| 28 | 55 SPI_CS | 56 GND |
| 29 | 57 GPIO_A | 58 GPIO_B |
| 30 | 59 GPIO_C | 60 GPIO_D |

Directions are from the host's view: IN0-3 are module-to-host audio (console audio going to the
air), OUT0-3 host-to-module audio (audio received from body-worn transmitters going to the
console). Twenty-four contacts are ground.

**Power budget per slot:** +12 V 0.25 A, +5 V 0.5 A, +3.3 V 0.4 A, 4 W total. The +12 V rail is
a raw rail from which a module post-regulates its own analog supply; analog supplies, phantom
power and any higher rails are made on the module, never carried by the slot. A double-width card
receives both bays' budget. A module needing more is a contract change.

**Compatibility rules.** A host drives nothing on a pin it does not implement and leaves it open;
a module leaves pins it does not implement open; the module's EEPROM states the contract
revision it was built to; later revisions may only give meaning to the reserved pins (SPI, GPIO,
RSVD). A host that implements fewer lanes simply leaves the others open. Modules populate lanes
lowest-first, so a module built for a four-lane host still delivers its first channels to a
host that wires one or two lanes.

### 3. Audio lanes and framing

Each lane is a unidirectional single-ended CMOS TDM data line. All lanes of a slot share BCLK
and FCLK. The module's EEPROM declares, per direction, how many lanes it drives or consumes and
the framing:

| Framing | Bit clock | Channels per lane at 48 kHz |
|---|---|---|
| TDM-8 | 12.288 MHz | 8 |
| TDM-16 | 24.576 MHz | 16 |
| Host configuration verified on the bench | 12.288 MHz | 16 slots x 16-bit words |

The verified host lane format is: 16 slots of 16-bit words per frame at 48 kHz, BCLK
12.288 MHz, MCLK 24.576 MHz from the host's audio PLL, a frame-sync pulse one BCLK wide before
slot 0, MSB first, data changed on the falling edge and sampled on the rising edge. It was run as
a transmit-to-receive loopback on a serial audio interface of the host processor family:
48 000 frames per second bit-exact with zero errors.

With all four lanes wired at TDM-16 a slot carries 64 channels each way; with two lanes wired at
TDM-8, 16 each way. The half-rack host wires IN0, IN1, OUT0 and OUT1 on both slots; a 1U host
with an FPGA wires all eight lanes. Lane signals are single-ended (no differential signalling):
modules are mezzanines on the host board, not cabled. The slot interface is specified for a bit
clock of about 50 MHz (32 slots x 32 bits at 48 kHz, 49.152 MHz) so later framings fit the same
contacts.

**The module chooses what it streams.** The host only routes a few channels, while a network or
console-link module can hold 48-64. The module's I2C register map therefore lets the host write
"source channel X into lane L, slot S". Small modules stream everything with an identity map
(a 16-channel console personal-monitor stream fills two TDM-8 lanes; an analog module is two
channels). A network audio module's TDM output is whatever the operator subscribed to on the
network.

### 4. Clock lines and the clock source

| Line | Driven by | Meaning |
|---|---|---|
| BCLK, FCLK | the host when the host is clock master; the module when the module is the clock source | bit and frame clock shared by all lanes |
| MCLK | host | master clock to modules whose converters need one (24.576 MHz) |
| CLK_REC | module | a clock-recovering module's recovered master clock, into the host's clock generator |
| LOCK | module | high when the module's receiver is locked to its incoming stream |

The rack has a single `clock_source` setting, persisted with a boot default:
`internal | <slot n input a> | <slot n input b> | ...`, in the embodiment `internal`, two
console personal-monitor link inputs, an AES50 input, a second console-link input, a network-audio
input and a word-clock input. `internal` is the TCXO. Any other value selects a digital input module that recovers a clock and presents it on
CLK_REC. The host's clock generator locks to the selected source and derives from it:

1. the master clock and bit/frame clocks for every module that is a clock slave (an analog
   module's converter, a DAC output module);
2. the radio's reference clock.

Because the radio's reference and therefore its symbol rate derive from the selected source, when
the rack slaves to a console the over-the-air audio rate follows the console clock, and the
body-worn receivers, which recover their playback clock from the air, follow the air. No sample
rate conversion is needed anywhere on the path from a console that is the clock source to the
listener's ear.

Rules for inputs not locked to the selected source:

- Each digital input reports lock: the LOCK pin, and for modules with a control processor, a
  status register over I2C. The user interface shows the lock state beside the input in the
  channel picker and the status bar.
- The router treats an unlocked input as silence.
- Two inputs from the same console are synchronous by construction. Inputs from a second console
  are silent unless the operator makes that console the clock source or a rate converter is in
  the path. On the half-rack host the converter is software on the routed channels only (at most
  four); on a 1U host it is a per-slot block in the FPGA. Network and AES50-class modules can be
  made clock followers of the rack, leaving only always-master console links as sources that
  must be the clock source or be converted.
- The rate converter's tracked frequency offset (ppm) forms the "sync" half of the lock
  indication.

Module clock roles in the embodiment: an analog input module is a clock slave (its converter's
PLL runs from BCLK, its LOCK tied high); a console-link receiver module recovers the clock from
the incoming stream, drives BCLK/FCLK and CLK_REC, and drives LOCK from its receiver's error
output; an AES50/AES67 card can be master or follower.

### 5. Identification, presence and the versioned contract

- **PRESENT** is grounded by the module; the host pulls it up and reads it as a GPIO, so the host
  sees an insertion or removal without bus traffic.
- **ID EEPROM** on the module's I2C at a fixed address (the convention of single-board-computer
  add-on boards). Fields: module type, hardware revision, firmware version, capabilities
  (in the embodiment: channel counts and lanes per direction and the lane framing, TDM-8 or
  TDM-16), the **interface (contract) version** it implements, and the **minimum interface
  version** it still supports.
- On insertion (or at boot) the host reads the EEPROM and negotiates the highest interface version
  both sides understand. A module on a compatible version runs as it is. A module whose firmware
  is older than a signed image the host holds is offered an update or updated by policy. A module
  newer than the host runs in the negotiated-down mode if one exists, or is refused with a clear
  message instead of misbehaving.
- Boot discovery builds the list of present modules and their channel counts; firmware holds one
  channel-source object per module type.

### 6. Reset rule and hot insertion

```
host side, per slot:
  nRST     : pulled LOW through 10 kohm on the host; driven HIGH only by firmware
  MCLK out : passes a gate whose enable defaults OFF (pulled to the off state)
module side:
  while nRST is low:
    every line the module can drive (IN0-3, and BCLK/FCLK/CLK_REC on a
    clock-recovering module) is high-impedance
```

Consequences:

1. A module inserted into a running unit comes up held in reset and silent. Nothing reaches the
   router until firmware has seen PRESENT, read the EEPROM, negotiated the contract, configured
   the module and released nRST.
2. The rule holds while the host processor itself is in reset, because the pull-down, not
   firmware, holds nRST low. This matters because one lane on the embodiment's host shares a
   processor pin that the boot ROM samples as a boot-configuration strap, and the slot clock
   lines may also land on strap pins: a module driving them at power-up could change how the
   host boots.
3. The master clock toward the slot is gated off until firmware enables it after boot, because
   the clock generator keeps running through a warm reset of the processor; a running clock into
   a strap pin, or into an unconfigured module, is avoided.

The host is arranged to release a slot as follows (a design; the discovery and release code is
not yet written):

```
on PRESENT asserted (or at boot, for each slot with PRESENT low):
    read ID EEPROM; negotiate contract version; refuse if none
    configure clock role: host-master or module-master
    if host-master: enable MCLK gate; start BCLK/FCLK
    release nRST (drive high)
    configure the module over I2C (lane map, gains, metering)
    if module is a clock source and is selected: wait for LOCK
    add the module's channels to the channel space
on PRESENT de-asserted:
    drive nRST low; disable MCLK gate; mark channels silent
```

### 7. Control, interrupt, SPI, GPIO and programming

- **I2C**: control of the module (gain, lane map, metering, status) and the EEPROM.
- **nIRQ**: active-low interrupt request from the module to the host, pulled up on the host.
- **SPI** (SCK, MOSI, MISO, CS): configuration of a module with its own processor or FPGA,
  including writing an FPGA's configuration flash.
- **GPIO_A-D**: four spare lines whose meaning a later contract revision may assign.
- **Programming path**: every slot carries a firmware path. A module with a microcontroller
  exposes a bootloader over its existing control bus (I2C or SPI): the host reads the ID and
  version, holds reset, streams the image (over I2C, or over an audio lane repurposed during the
  update), and the module confirms from its own A/B image store. An FPGA module's
  configuration flash is written over the slot SPI. In addition, any module carrying a CPU or
  FPGA carries its own on-board programming/debug port (JTAG for an FPGA, SWD for an ARM MCU)
  for first programming and recovery. Modules without firmware (analog, AES3-based receivers)
  carry only the EEPROM. A network-audio module whose vendor supplies its own update mechanism is
  updated through that mechanism.

### 8. Module-side meters

A module with more channels than the host's wired lanes receive (a 64-channel network module, an
AES50 card, or a 16-channel console link on a one-lane host) keeps a peak level per channel in an
I2C register block, refreshed about 20 times a second by whatever runs the module (its processor
or FPGA). One byte per channel: 64 channels x 1 byte x 20 Hz is about 1.3 kB/s, a few percent of
a 400 kHz I2C bus. The host reads all of them while the channel picker is open and at a lower
rate at all other times, for meters in the remote control interface. Modules whose channels all
reach the host have no metering block; the host meters those channels itself from the captured
audio, after the per-input trim.

### 9. Channel space and routers

The firmware treats every capture as a source delivering blocks of N mono channels. Sources from
all slots are combined in slot order into one flat channel space: a rack with a two-channel analog
module in slot A and a 16-channel console-link module in slot B sees channels 0-1 and 2-17. (The
embodiment's router supports up to 32 input channels and up to four combined captures; the
combination is generic over the count.) All captures in the space share one sample clock;
a capture on a foreign clock joins only through the rate matcher.

The **input router** holds one route per transmitted mix: a left and right channel number (the
same number twice for a mono feed; a reserved value for silence). Routes are plain values that
change at run time; the channel picker in the user interface sets a route. A route naming a
channel the present modules do not have is refused at run time and, if it came from a stored
profile, plays silence. The default routes, when none are configured, walk the channel space in
order, a stereo mix taking two channels and a mono mix one, wrapping round when channels run out.

Per input channel there is a digital trim (+/-12 dB, default 0) in the router, on top of any gain
the module applies itself (analog modules carry programmable preamplifier gain set over I2C,
default 0 dB with +4 dBu nominal about 18 dB below full scale). Gain and trim persist per input
channel. Meters read after trim.

The **output router** is the mirror image: it maps each audio stream received over the air (a
microphone or instrument from a body-worn transmitter) to an output channel number in the same
slot-by-slot numbering, and the host places it on the corresponding OUT lane and time slot.

### 10. Bidirectional slots

Because each slot has four lanes in each direction with fixed directions, one module can be full
duplex: a network or AES50 module takes the monitor mixes' source channels from the console on IN
lanes and returns received microphones to the console on OUT lanes, in the same slot. Fixed
direction per lane suits network-audio and console-link chips, which expose fixed transmit and
receive TDM ports. A console link that is output-only from the console is complemented by an
analog output module for returning microphones.

### 11. Module types in the embodiment

| Module | In / out channels | Clock role | Lanes used |
|---|---|---|---|
| Analog stereo input (2 combo jacks, stereo ADC with programmable gain) | 2 / 0 | slave; LOCK tied high | IN0 |
| Analog stereo output (2 balanced XLR, DAC) | 0 / 2 | slave; uses MCLK, BCLK, FCLK | OUT0 |
| Console 16-channel personal-monitor link in + buffered thru | 16 / 0 | recovers clock: drives BCLK/FCLK, CLK_REC, LOCK | IN0, IN1 (8 channels each); one AES3-type receiver per stream pair, the two receivers sharing one frame |
| AES50 or AES67 FPGA card (two RJ45: console and passthrough/redundant) | up to 48 / 48 (AES50) | master or follower | all 4 in, all 4 out; protocol chosen by loaded gateware; on-board JTAG; metering block |
| Network-audio module | up to 64 / 64 | master or follower | all lanes, operator-subscribed channels; metering block |
| A2B-based console link | 32 / 32 | recovers clock | lanes as declared |
| Word clock in (BNC) | 0 / 0 | clock source only, into the host's clock generator | none |

The half-rack therefore takes four analog inputs (two analog modules), or a console feed plus a
local stereo input (click, talkback, playback), and the same slot takes any later format without
a host board change.

## Variants and alternative embodiments

**Connector and form factor.** In other embodiments the slot is a different edge-card socket
(other pitches such as 0.8 mm, 1.27 mm or 2.54 mm; 20 to 200 positions; vertical, right-angle or
edge-mount; single- or dual-face), a two-piece board-to-board mezzanine connector, a DIN 41612
two- or three-row connector, a pin header pair, a PCI Express, M.2, mini-PCIe, SO-DIMM or
other card-edge format reused with its own pinout, or a cabled connector. Card standards and
sizes include Eurocard 3U and 6U (100 x 160 mm, 233 x 160 mm) in a card cage with a backplane,
CompactPCI, VPX, PC/104, PCI Express full-, half- and low-profile, M.2 of any size and key,
mini-PCIe, SO-DIMM, SMARC, Qseven, COM Express and MXM edges, and proprietary option-card sizes;
connector families include card-edge sockets of any pitch, two-piece mezzanine and
board-to-board connectors (stacking heights of 3 to 30 mm), backplane connectors (DIN 41612,
hard-metric 2 mm, high-speed backplane families), pin-and-socket headers, pogo-pin and
spring-contact interfaces, and cabled connectors (ribbon, FFC/FPC, D-sub, RJ45, coaxial). The key may be at any
column or the card may be keyed mechanically by the chassis. Card sizes from about 40 x 40 mm to
120 x 160 mm; one to sixteen slots per unit; modules of single, double or greater width spanning
several bays with one tab carrying signals and the others power, or each tab carrying its own
signal set. The contact assignment may place grounds by alternating contacts instead of a whole
face, or use any order of the signal groups.

**Lanes and framing.** In other embodiments a slot carries one to sixteen lanes per direction, or
bidirectional lanes whose direction is set by the EEPROM declaration; framings of 2 (I2S), 4, 8,
16 or 32 slots per lane; 16-, 24- or 32-bit slot words; sample rates of 8, 16, 32, 44.1, 48, 88.2, 96,
176.4, 192, 352.8 or 384 kHz, or a mix of rates on different lanes; bit clocks from about 1 MHz to 100 MHz; frame sync one bit wide or one slot
wide, either polarity; MSB- or LSB-first; either clock edge; lanes on separate bit clocks per
direction; differential (LVDS, M-LVDS) lanes for cabled modules; a serialised link (one
high-speed serial lane carrying all channels) in place of parallel TDM; or a packet bus (USB
Audio Class, Ethernet AVB/AES67 on a backplane) in place of TDM. The module may declare its
lanes and framing by EEPROM, by I2C register, by strap pins or by resistor-coded ID pins.

**Control and signalling.** In other embodiments the control bus is I2C, SMBus, I3C, SPI, UART,
CAN, 1-Wire or USB; the interrupt is shared open-drain among slots, one per slot, or replaced by
polling; the slot carries any number of spare and reserved lines; and supply rails are any set
from 1.8 V to 48 V, with or without a standby rail, with per-slot budgets from about 0.5 W to
100 W.

**Clocking.** In other embodiments the selectable sources include any digital input, word clock,
a video reference (black burst, tri-level), a PTP grandmaster over a network port, GNSS
time, or the clock recovered from another radio unit; the clock generator may be a PLL, a
fractional-N synthesiser, a voltage-controlled crystal oscillator in a loop, or a programmable
clock chip; the radio reference may be locked to the audio clock, or the radio may run free with
the audio crossing to the air rate through a rate converter. Lock may be signalled by a dedicated
pin per input stream, by I2C status only, by nIRQ, or by the host measuring the recovered clock.
Foreign-clocked inputs may be muted, rate-converted on routed channels only, rate-converted in
hardware per pair, or rate-converted on all channels.

**Reset and hot insertion.** In other embodiments nRST is pulled low by any resistance from about
1 kohm to 1 Mohm or held by a reset supervisor; the module's high-impedance rule extends to every
module output including I2C and nIRQ; the host gates BCLK, FCLK and MCLK (and any other clock) to
each slot independently, by a buffer enable, a clock-generator output enable or a processor pin
mode; presence is detected by a dedicated PRESENT pin, by a short (late-mating) contact, by the
EEPROM acknowledging, or by a pin pair shorted on the card; power to the slot is switched or
current-limited until presence and identity are confirmed; the gating applies to every slot or
only to slots whose lines share processor boot-strap pins.

**Identification and contract.** In other embodiments the capability fields state whether the
module can be clock source, can follow the host's clock, has a metering block, and which update
path it offers. The ID memory is an EEPROM, a one-time
programmable memory, an SPI flash or its reserved sector, a register file inside a module
processor or FPGA, a 1-Wire device, an NFC or RFID tag read by the host, or a resistor-coded or
strap-coded ID read by the host's ADC or GPIO (with the contract version then implied by the ID); the
contract fields may additionally carry a serial number, a vendor ID, a calibration block, a
signature over the record, a list of supported lane framings, the power the module draws, the
module's channel names, or a URL of a description file; negotiation may pick the highest common
version, a version chosen by the host's policy, or a capability bitmap instead of a version
number.

**Metering and channel selection.** In other embodiments the meter block holds peak, RMS, both,
or peak with hold; 1, 2 or 4 bytes per channel; refreshed at 5 to 100 Hz; read over I2C, SPI, a
dedicated TDM time slot, or pushed by the module with nIRQ; the channel selection map is set by
register, by a list sent over SPI, or by the module's own network subscription.

**Routers.** In other embodiments the input router mixes several channels into each feed (a
small matrix mixer with per-channel gain and pan) rather than selecting channels; the channel
space is numbered by module type, by a stored name, or by a user order rather than by slot; the
output router can duplicate one received stream onto several outputs.

**Module types.** In other embodiments modules include: analog input with one to eight channels,
microphone preamplifiers and phantom power, instrument (Hi-Z) inputs; analog output; AES3 /
AES/EBU, S/PDIF, ADAT, MADI (coaxial or optical) input or output; console personal-monitor and
stage-box links of any manufacturer; A2B; AES50; AES67, RAVENNA, Dante, AVB/Milan or other audio
networks; USB audio; Bluetooth or other wireless sources; word clock, video reference and time
code inputs; a DSP or effects card; a recording card; and a second radio or antenna-combiner
card.

**Products.** In other embodiments the host is not a wireless monitor transmitter but any audio
equipment taking removable I/O modules: a wireless microphone receiver, a bidirectional wireless
base station, an intercom base station or beltpack hub, a mixing console (option-card slots), a
stage box or digital snake, a personal-monitor mixer or distributor, a power amplifier or
loudspeaker processor, an audio interface, a format converter, a matrix router, a recorder, or a
broadcast codec. The slot interface, identification, reset rule, clock-source selection,
metering and channel numbering apply unchanged; a unit without a radio has no radio reference
clock to derive, and the rest of the clocking applies as described.

**Programming.** In other embodiments the update path for a module uses I2C, SPI, UART, USB, SWD
or JTAG forwarded by the host, or the network port of a network module; the host may stream an
FPGA bitstream directly into the FPGA's configuration port rather than its flash.

## Keywords

hot-swappable audio module; removable I/O module; wireless in-ear monitor; IEM transmitter;
wireless microphone receiver; mixing console option card; stage box; intercom; option card slot; expansion module; edge card
connector; TDM audio bus; TDM-8; TDM-16; I2S; audio clock source; word clock; recovered clock;
clock lock indicator; sample rate follows console; radio reference clock; ID EEPROM; versioned
interface contract; hot plug; hot insertion; reset held low; high impedance during reset; clock
gating; boot strap protection; module metering; channel routing; bidirectional audio module;
AES50; AES67; Dante; Ultranet; A2B; analog input module
