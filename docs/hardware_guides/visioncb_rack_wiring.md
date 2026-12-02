# VisionCB v1.2: one Si4463 + HiFiBerry ADC2 XLR + UI Pico

2026-10-22. **Enough signal pins: yes.** This is for the SoMLabs
**VisionCB-RT1176-STD v1.2 development carrier**, not the custom OpenStageRF
mainboard. The VisionSOM must lack the optional 1DX wireless module: that option
owns the UART1-EXT pads used here for radio SPI.

Assignment sources: the carrier's [official header pinout](https://wiki.somlabs.com/index.php/VisionCB-RT1176-STD_v.1.2_Datasheet_and_Pinout),
[schematic](https://somlabs.com/wp-content/uploads/VisionCB-RT1176-STD-v12.pdf),
[NXP's RT1176 pin-mux definitions](https://raw.githubusercontent.com/nxp-mcuxpresso/mcux-sdk/main/devices/MIMXRT1176/drivers/fsl_iomuxc.h),
and the earlier header-rack implementation on branch `rt1176-rack-hdr-handoff`,
`profiles/rt1176_audio_app/RACK_HEADERS.md`. HiFiBerry's [GPIO usage](https://www.hifiberry.com/docs/hardware/gpio-usage-of-hifiberry-boards/)
identifies the ADC's control and audio header pins. Header numbers below are
**physical pin numbers**, not GPIO numbers. Locate pin1 by the carrier silkscreen;
do not infer its position from the way the board is sitting on the desk.

## Si4463 (direct-mode transmitter, all signals on J802)

**Revised wiring plan, 2026-10-22:** this supersedes the earlier radio
GPIO0/GPIO1/SDN assignment on J801. The current `rt1176_rack_app` profile
implements this map and was installed and streamed on2026-10-22. The older
`rt1176-rack-hdr-handoff` image uses the previous pins and must not be reused.

| Module signal | Carrier pin | RT1176 pad / use |
| --- | --- | --- |
| VCC | Regulated 3.3V peripheral supply | See power below |
| GPIO0 (TX data) | J802-9 | AD_00 / FlexIO2 D00, ALT8 |
| GPIO1 (TX data clock) | J802-10 | AD_01 / FlexIO2 D01, ALT8 |
| nIRQ | Unconnected in this TX assignment | Direct-mode TX does not use it |
| SCLK | J802-12 | AD_24 / LPSPI2 SCK |
| SDO (MISO) | J802-14 | AD_27 / LPSPI2 SDI |
| SDI (MOSI) | J802-13 | AD_26 / LPSPI2 SDO |
| nSEL | J802-11 | AD_25 / GPIO chip select |
| SDN | J802-2 | DISP_B2_14 / GPIO shutdown |
| GND | Common GND, J802-16 | Also join peripheral supply GND |

The CAN2-labelled J802-9/10 pads support hardware FlexIO2 D00/D01; the
carrier's onboard CAN transceiver uses CAN1 instead. J802-2 is remuxed from
SPI4 OUT to GPIO. Radio control retains **hardware LPSPI2** on J802-11..14;
no software SPI is needed. The two direct-mode pins retain hardware streaming.
ADC1 DOUT remains J801-3; optional ADC2 DOUT moves to J801-2 (see below).
Do not wire optional panel interrupt/reset to J802-9/10; they now belong to the radio.

J800 is not used: its SNVS GPIO domain is approximately1.8V, whereas these
radio/header signals use3.3V. Direct Si4463 connections there are unsuitable.
The J801-only alternative would require a different control implementation or
using button-loaded pads; the J802 arrangement avoids those compromises.

The silk labels on J802-11..14 say UART; firmware remuxes them to SPI2/GPIO.
This is the radio module's configured GPIO0/GPIO1 assignment, not an arbitrary
swap. SPI commands alone are insufficient: the two direct-mode pins carry the
continuous audio bitstream. These assignments do not provide a second radio.

## Radio wiring check — 2026-10-22

**Corrected wiring passes the non-RF checks.** Jacob found and corrected
incorrect signal connections after the initial failed ready-byte test. VCC/GND
were reported correctly wired already; AMS1117 output3.3V was user-measured.
The earlier interrupted diagnostic's temporary pin state was restored on
reconnection, and USB2.EN read back high before retesting.

Measured through DAP serial `0201800C`:

- Ready byte `FF`; `PART_INFO` gives chip revision `11`, part `4463`,
  build0, ID `000F`, customer0, ROM3. Both slow GPIO SPI and hardware
  LPSPI2 at nominal1MHz return the same identity.
- GPIO0 → J802-9 / AD_00 and GPIO1 → J802-10 / AD_01 independently
  match all four commanded output patterns: `00`, `10`, `01`, `11`.
  These tests catch swapped or shorted data/clock connections at DC.
- With both module outputs high, asserting SDN on J802-2 releases them;
  both carrier inputs then read low with weak pull-downs. Shutdown works.

Only `READ_CMD_BUFF`, `PART_INFO`, crystal30MHz `POWER_UP` and
`GPIO_PIN_CFG` were sent. No START_TX, frequency/RF configuration,
firmware/NOR writes or deliberate carrier resets were used. These checks do
**not** qualify RF performance, continuous-data timing or supply behavior
under transmit load. The subsequent firmware installation and finite streaming
acceptance are recorded below.

All captured pad/GPIO/clock register values were restored and compared equal;
USB power-enable remained high. No diagnostic process holds the probe.

Diagnostic scripts and raw before/after logs are local build output in
`target/visioncb-radio-wiring/`: `rewired-restore.log`, `rewired-check.log`,
`rewired-hardware-spi.log`, and `hardware-spi.py`.

## HiFiBerry ADC2 XLR / Studio ADC (PCM1863)

| ADC signal | ADC 40-pin header | Carrier connection |
| --- | --- | --- |
| BCK | 12 | J802-7 / AD_19 / FlexIO2 D19 |
| LRCK / FS | 35 | J802-8 / AD_18 / FlexIO2 D18 |
| DOUT (ADC → host) | 38 | J801-3 / AD_29 / FlexIO2 D29 |
| SDA | 3 | J802-5 / AD_33 / LPI2C1 SDA |
| SCL | 5 | J802-6 / AD_32 / LPI2C1 SCL |
| 3.3V | 1 | Regulated 3.3V peripheral supply |
| 5V | 2 or4 | Regulated 5V supply |
| GND | 6 | Common GND, J801-16 or J802-16 |

Pin40 (host audio output) and MCLK are unused in this receive-only ADC setup;
the PCM1863 uses its PLL from BCK. The header-rack implementation uses FlexIO
for the audio pins: it cannot use the carrier's onboard codec pin map unchanged.
Its planned input frame clock is approximately48.077kHz with rate matching,
not an independently verified exact48kHz measurement with this ADC attached.

### ADC1 control-wiring check — 2026-10-22

After connection, PCM1863 responds at `0x4A` over J802-5 SDA / J802-6 SCL.
Both lines idle high. Non-configuring page/status reads return page0,
PLL_CTRL `03`, DEVICE_STATUS `00`, FSAMPLE_STATUS `07`, DIV_STATUS `77`,
CLK_STATUS `57`, SUPPLY_STATUS `07`. All three supply-good flags are set.
The ADC is unconfigured/powered down, with PLL unlocked and clock-halt flags;
no ADC audio clocks were generated in this check.

USB2.EN had cleared during the user's power cycle and was re-enabled first.
The successful diagnostic queues the read phase and enables the host controller
in debug mode; its initial unqueued variant encountered a controller FIFO error.
No ADC register configuration, reset, RF commands or firmware writes were used.
Register-address pointer writes were used to read the existing status. All
captured carrier pad/GPIO/clock settings were restored and compared equal.
Evidence: local `target/visioncb-adc-wiring/check-queued.log` and script.

The subsequent installed firmware also exercises BCK (J802-7), LRCK
(J802-8) and DOUT (J801-3): the ADC PLL locks, reports BCK/LRCK64, enters Run,
and delivers aligned nonzero samples at approximately48.077kHz. The input was
only low level; audible music and receiver playback remain unverified.

## UI Pico (existing four-wire semantic link)

| UI Pico connection | Carrier / supply connection |
| --- | --- |
| GP4 / physical6 / SDA | J802-5, shared with ADC SDA |
| GP5 / physical7 / SCL | J802-6, shared with ADC SCL |
| GND / physical38 | J802-16, common ground |
| VSYS / physical39 | Regulated5V via Pico external-supply diode arrangement |

For initial development, USB can power the Pico instead of the VSYS supply
wire. Do not directly connect two independent power sources to VSYS. See
[Pico power design](https://datasheets.raspberrypi.com/pico/pico-datasheet.pdf).
The Pico's local SPI display wiring does not consume additional carrier pins.

Carrier J802-5/6 already have4.7kΩ pull-ups to3.3V. Expected addresses differ:
panel0x42 and PCM1863 normally0x4A; confirm the ADC's actual address at bring-up.
The current rack firmware serializes both clients through one bus mutex;
cooperative FIFO waits let audio run during control transfers.
**J802-7/8 are audio clocks here**, despite their I2C2 silk labels; do not put the
panel's I2C wires there. Polling and the resident four-wire updater require no
additional IRQ/reset/BOOT wire. Optional GPIO/reset additions are described in
[pico_panel.md](pico_panel.md), but are not needed for this connection list.

## Power budget and implementation status

The official v1.2 pinout specifies **80mA maximum external VDD-3V3 output**.
Do not use J801-15/J802-15 to power the combined radio/ADC/display load. Use a
suitable peripheral3.3V regulator, common ground, and a regulated5V source for
the ADC/Pico. Keep that regulator's output separate from the carrier's3.3V
output; all signal levels here are3.3V, never5V.

The carrier has no5V pin on J801/J802. **TP200 is its VDD-5V0 test point** on
schematic sheet5; that rail is generated when the carrier is powered through its
DC jack. It can be a source for a deliberately built power harness and3.3V
regulator, or use a separate suitable5V supply with common ground. Neither the
entire load nor this combined harness has been measured on the bench.

### Internal USB-A power takeoff

J301 (the full-size USB-A socket) pin1 is switched5V; pin4 is ground. A wire
soldered to its underside power joint can stay inside the enclosure; no external
USB/MIPI cable is required. Identify the actual pin, not a shell mounting lug,
and verify the voltage before connecting the regulator/radio. Use J802-16 for
common ground. This branch has the USB current limit (nominal500mA), not the full
3A converter budget. The switch must be enabled before radio initialization.

USB2.EN is **GPIO_AD_12 / GPIO9_IO11 ALT10**, SO-DIMM79, controlling U301 EN2.
The shared VisionCB `enable_usb_host_power` helper now drives it high with pad
readback enabled (SION); both `rt1176_audio_app` and the installed
`rt1176_rack_app` call it at startup, before radio/ADC initialization.
USB1/OTG device power policy is unchanged.

Jacob authorized a live debug enable through exact probe0201800C, with no
firmware flash/reset. The direct GPIO9 output/direction and enabled pad input
readback all show bit11 high. GPIO3/ALT5 without SION initially gave low pad
readback; do not interpret that as evidence of a short or failed power switch.
Jacob measured5V on the USB power point before powering off to solder. After
reconnection to the AMS1117, the same enable was restored and pad-high readback
verified. Jacob then measured3.3V at the AMS1117 output. These are DC voltage
checks, not ripple/transient or full-load qualification. The installed rack
firmware now enables this output itself; a physical cold-power-cycle test
remains pending.

**Power-point correction:** TP201 is raw DC input (12V with a12V adapter),
not ground. TP200 is5V in the schematic, but its physical location/hole type
has not been identified in the published top photo. Do not assume the four
empty debugger holes near DAP/CONS are power connections.
[Carrier schematic sheets5/6/12](https://somlabs.com/wp-content/uploads/VisionCB-RT1176-STD-v12.pdf),
[VisionSOM pin79](https://wiki.somlabs.com/index.php?title=VisionSOM-RT117x_Datasheet_and_Pinout),
[NXP RT1176 pad definitions](https://raw.githubusercontent.com/nxp-mcuxpresso/mcux-sdk/main/devices/MIMXRT1176/drivers/fsl_iomuxc.h).

The current `profiles/rt1176_rack_app` candidate implements the revised
radio FlexIO lines0/1, SDN on GPIO11/DISP_B2_14, ADC1's existing I2S/control
pins, and automatic USB2.EN startup. Release build and12 board host tests pass;
the real image passes the USB updater's image checks. The larger current codec
pool is in cached OCRAM so the full64KiB DTCM stack remains available. Firmware
updates stop audio before the ROM touches low OCRAM.

**Installed and streaming:** Standard, two stereo mixes (Mix A/B, ADC L/R
on both),471.552MHz. The single-core rack's USB updater verified final image
CRC `94de6f6f` and rebooted successfully; the later paired and panel-enabled
images supersede it (current CRC `7b213b68`, see the profile acceptance notes). ADC startup reports PLL locked,
supplies7, Run after409ms. The final finite capture spans23 fresh seconds:
989948–989954bit/s,48076.646–48077.223frames/s, zero TX underruns, source/TX
errors, stray interrupts, misaligned samples, input overruns or DMA errors.
One startup capture restart remained unchanged. After reconnecting the pack,
the initial fallback-key mismatch was corrected using the existing private bench
key file; Jacob confirmed music through the pack. Cold power-cycle acceptance
remains pending. The rack is left streaming.

The older M4 bring-up updater stalled after accepting the image, before
replacing it (the original image CRC still matched). Debugger recovery with
both cores halted installed the first rack image; the new single-core rack's
own USB update then passed. The old M4 updater's stall is unresolved. The RAM
flasher now uses32KiB transfers because64KiB ROM IP reads produced a bad last
word;32KiB reads matched the independent backup exactly.

Backups of the previous image and first1MiB of NOR, frozen installed images,
raw logs and manifest are in local `target/visioncb-rack-install/`.
[Profile instructions and acceptance](../../profiles/rt1176_rack_app/README.md)
record the installed hash and limits. The new panel-enabled image uses the same
Pico UI protocol and shared-bus pins above. It boots and streams. The Pico NACKed address0x42 at
first (a broken SDA joint, since repaired); later images see it connected (the rack README).
Panel edits are saved to the NOR (the rack README's settings section). Two-ADC
capture: see "Two-ADC firmware" below.

## Second ADC without an I2C mux

A second ADC can use a separate **hardware LPI2C4** control bus, keeping the
stock0x4A address on both boards. Verified pin-mux assignment:

| Second ADC signal | ADC physical pin | Carrier pin |
| --- | --- | --- |
| BCK | 12 | J802-7, shared with first ADC |
| LRCK | 35 | J802-8, shared with first ADC |
| DOUT | 38 | J801-2 / GPIO_AD_30 / FLEXIO2_D30 ALT8 |
| SCL | 5 | J802-1 / GPIO_DISP_B2_12 / LPI2C4 ALT6 |
| SDA | 3 | J802-3 / GPIO_DISP_B2_13 / LPI2C4 ALT6 |
| Power / GND | 1,2or4,6 | Same peripheral supplies/common ground as above |

The SPI4-labelled1/3 pins are3.3V and have no carrier I2C pull-ups; provide or
verify suitable pull-ups to3.3V. Do not tie the two ADC DOUT wires together.
**J802-9/10 are now reserved for radio data/clock**, superseding the optional
Pico nINT/reset proposal in the single-ADC panel guide. Keep the panel on its four-wire polled
link. J800 SNVS pins are low-voltage GPIO, not substitutes for these3.3V pins.

The full power-budget, single-adapter and SNVS analysis is in
[visioncb_power_review.md](visioncb_power_review.md), with primary references.

### Two-ADC firmware (branch `visioncb-dual-adc`)

The `rt1176_rack_app` image with `input = "pcm1863"` has four input channels.
Since 2026-10-24 the board added on LPI2C4 is **ADC 1**, and the first
single-ADC wiring (LPI2C1, shared with the panel) is **ADC 2**:

| Firmware name | Control | DOUT | Inputs | Panel / API slot |
| --- | --- | --- | --- | --- |
| ADC 1 | LPI2C4, J802-1/3 | J801-2 / D30 | 0/1 | "Studio ADC" |
| ADC 2 | LPI2C1, J802-5/6 (with the panel) | J801-3 / D29 | 2/3 | "Studio ADC 2" |

The default routes feed every mix from 0/1 (ADC 1). If only ADC 2 runs at boot,
the default routes move to 2/3 (log: `input: only ADC2 runs: the default routes
take inputs 2/3`), so a rack with the single-ADC wiring still hears its ADC.
Saved per-mix routes replace the defaults in either case; a saved 0/1 now means
ADC 1. A mix reaches the other ADC through the existing route settings (panel or
control API), e.g. `[2, 3]`.

* Capture: FlexIO2 receive shifters 3 (ADC 1, D30) and 2 (ADC 2, D29) share
  the BCK timer. Only shifter 2 raises the DMA request; eDMA channel 2 reads
  both shifters' buffers per request (SHIFTBUFBIS[2] and [3], an 8-byte window
  wrapped with the TCD's SMOD), so the ring holds ADC2 L, ADC1 L, ADC2 R,
  ADC1 R per frame. The ring stays 16 KB, so its lap is now 21.3 ms.
* Control: the M4 sets ADC 1 up and then ADC 2 at 100 kHz with the same
  configuration and waits up to 3 s for both to report running. The M7 turns on
  the pads' internal pull-ups (open drain); LPI2C4's bus recovery uses GPIO5.
* Health: `control.adc1` / `control.adc2` (1 running, 2 answered but not
  running, 3 no ACK, 4 bus error). An ADC not running gives zeros on its two
  inputs; the other ADC and the radio are unaffected. The panel's single ADC
  flag shows ADC 1. The boot log has one line per ADC after `M4 ready`, e.g.
  `ADC1 (LPI2C4 J802-1/3, 0x4A, DOUT J801-2): NO ACK (absent, or no pull-ups on
  its bus): inputs 0/1 silent`; the 5 s health line has `adc1= adc2=`, and the
  `i2s:` stats line has each ADC's on/off, peaks, misaligned-sample count and
  raw first words.

Bench, 2026-10-24 (the first numbering, before the swap): the LPI2C4 board
ACKed with only the pads' internal pull-ups, configured and ran; with the left
input moved to it, its left and the LPI2C1 board's right each peaked at
4.65-4.68 M (the idle channels ~120), 0 misaligned samples on both, 0 overruns,
and the link clean (0 skipped, 0 TX errors). Not yet checked:
that both ADCs' frames are aligned in time (feed one signal into both), the
swapped numbering and the single-ADC fallback on the board, and the M7's CPU
headroom with the rate matcher on four channels over a long run.
