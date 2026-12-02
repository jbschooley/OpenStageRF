# VisionCB v1.2 peripheral power and second-ADC review

2026-10-22. Documentation and schematic review only: no hardware, firmware,
ports, or RF settings changed. **One external power adapter is enough. Use an
additional peripheral regulator rather than loading the carrier's 3.3 V rail
with the radio and ADCs.** Combined operation remains unverified on hardware.

## What the different current figures mean

| Published figure | Scope | What it permits us to conclude |
| --- | --- | --- |
| 80 mA VDD-3V3 output | Carrier electrical specification | Use this as the external-load ceiling for the assembled carrier. |
| 200 mA external 3.3 V load | VisionSOM specification | A module-level allowance; carrier circuitry also uses that output. It is not an additional header allowance. |
| 500 mA at 3.3 V | Carrier schematic power-tree annotation | Not a documented spare-current allowance. It conflicts with using the module's published 200 mA as an external budget. |

Sources: [carrier electrical table](https://wiki.somlabs.com/index.php/VisionCB-RT1176-STD_v.1.2_Datasheet_and_Pinout),
[module operating ranges/electrical table](https://wiki.somlabs.com/index.php?title=VisionSOM-RT117x_Datasheet_and_Pinout),
[carrier schematic, sheet 2](https://somlabs.com/wp-content/uploads/VisionCB-RT1176-STD-v12.pdf).
No source located grants permission to exceed 80 mA on this carrier. This is an
operating specification, not evidence that a current limiter trips at exactly
80 mA. The difference between 200 and 80 mA could include reserved carrier
consumption, but a verified worst-case allocation was not published; do not
invent a guaranteed 120 mA carrier-load calculation.

The bare Si4463 already has a specified 88 mA typical / 108 mA maximum TX
example at +20 dBm, 915 MHz, 3.3 V. That is not a measurement of our Ashining
module at 471.552 MHz, but demonstrates why 80 mA is not an adequate general
TX design budget. Actual module peak current at our settings is unmeasured.
[Silicon Labs datasheet, table 1](https://www.silabs.com/documents/public/data-sheets/Si4463-61-60-C.pdf)

HiFiBerry specifies under 0.3 W for one Studio ADC, hence under 0.6 W for two
if both match that specification. It does not specify the split between its
5 V and 3.3 V pins, so converting that total into a guaranteed 3.3 V current
would be unjustified. Board revisions may change components.
[HiFiBerry datasheet](https://www.hifiberry.com/docs/data-sheets/datasheet-studio-adc/)

## Recommended one-input arrangement

Use a regulated, center-positive 12 V adapter in carrier jack J200. The carrier
generates 5 V with U200, an ST1S10PHR; TP200 accesses that rail. Its 3 A rating
is shared with the module and all carrier loads, including USB. TP201 accesses
the raw jack input, not regulated 5 V. These are solder test points, not a
protected peripheral connector. [Schematic, sheet 5](https://somlabs.com/wp-content/uploads/VisionCB-RT1176-STD-v12.pdf),
[ST regulator specification](https://www.st.com/en/power-management/st1s10.html)

Proposed harness, subject to measuring the assembled load and checking the
actual regulator module's data sheet:

```text
one 12 V adapter → J200 → carrier 5 V / TP200
                          ├─ ADC1 and ADC2 5 V header supply
                          ├─ Schottky diode → UI Pico VSYS (physical 39)
                          └─ external 3.3 V regulator
                               ├─ Si4463 VCC
                               └─ ADC1 and ADC2 3.3 V header supply
all grounds common; external 3.3 V NOT connected to carrier 3.3 V output
```

A 3.3 V regulator rated for at least 500 mA, preferably 1 A with adequate
transient response, is a conservative proposed capacity, not a measured load.
Choose an assembled regulator with its required capacitors and protect/strain
relieve the soldered power branch. Keep supply leads short and decouple near
the radio. For a linear regulator, heat is `(Vin − 3.3) × current`: at 200 mA,
5 V input dissipates 0.34 W; 12 V dissipates 1.74 W. Use a buck from 12 V.

Alternatively, split the same 12 V input to the carrier and a separate 12→5 V
buck, then generate peripheral 3.3 V from that 5 V. This retains one adapter
while avoiding the carrier converter's shared-current budget. A secured
external DC splitter is preferable to assuming TP201 is a high-current
connector. Never feed 12 V into the ADC, radio, or Pico VSYS.

The Pico branch diode has its anode toward the 5 V source and cathode/stripe
toward VSYS. The onboard USB diode plus this diode prevents supply-to-supply
backfeed if USB is connected. Do not join Pico's 3V3 output to either external
3.3 V rail. [Pico 2 datasheet, §5.5](https://datasheets.raspberrypi.com/pico/pico-2-datasheet.pdf)

Power sequencing still matters: peripheral rails can remain powered while the
SoM is off/reset. Design peripheral enable/load switching and power-off bus
isolation so ADC DOUT or I2C pull-ups cannot back-power an unpowered host.
Using carrier 3.3 V as a high-impedance enable/reference is possible, but does
not mean connecting regulator outputs together. Pico USB power can bypass
that sequencing; either disconnect it during such states or provide proper
bus isolation. This harness has not yet been built or qualified.

## A second ADC: enough pins, with additional hardware/software

The revised second input data line is **J801-2, GPIO_AD_30, ALT8
FLEXIO2_D30**, superseding the earlier J802-9 proposal. J802-9/10 now carry
radio data/clock on FLEXIO2_D00/D01, with all radio signals on J802.
ADC1 stays on J801-3 / AD_29. These are pin-mux assignments, not a completed
dual-ADC firmware or hardware test. See the current
[combined wiring table](visioncb_rack_wiring.md).
[Carrier header table](https://wiki.somlabs.com/index.php/VisionCB-RT1176-STD_v.1.2_Datasheet_and_Pinout),
[NXP SDK pin-mux definitions](https://raw.githubusercontent.com/nxp-mcuxpresso/mcux-sdk/main/devices/MIMXRT1176/drivers/fsl_iomuxc.h)

Both ADCs can receive the same host BCK on J802-7 and LRCK on J802-8 in slave
PLL mode. Keep each ADC's DOUT separate: ADC1 physical 38 → J801-3; ADC2
physical 38 → J801-2. **Never tie their two output data wires together.**
Sharing clocks is a proposed synchronous capture arrangement, not proof of
sample alignment after reset; verify channel/frame alignment at bring-up.
[TI PCM1863 clocking, §9.3.9.4.4](https://www.ti.com/lit/ds/symlink/pcm1863.pdf)

Two stock boards normally collide at I2C 0x4A. The chip can use 0x4B by
changing its AD strap, but no supported accessible address jumper was verified
on this HiFiBerry revision. Do not prescribe cutting or soldering a chip pin.
[TI address selection, §9.5.1.4.1](https://www.ti.com/lit/ds/symlink/pcm1863.pdf)

**No I2C mux is necessary: use a second hardware I2C bus.** This supersedes
the initial mux recommendation following Jacob's preference to avoid that
extra component. These spare SPI4 header pads have an alternate LPI2C4 mux:

| ADC2 control signal | ADC physical pin | Carrier pin | RT1176 function |
| --- | --- | --- | --- |
| SCL | 5 | J802-1 | GPIO_DISP_B2_12 ALT6, LPI2C4_SCL |
| SDA | 3 | J802-3 | GPIO_DISP_B2_13 ALT6, LPI2C4_SDA |

Both inputs use daisy selection 1. The pins are 3.3 V and do not overlap the
radio on SPI2. They do not connect to the onboard CAN1 driver, which uses
AD_06/07; the fact that these pads also have CAN mux alternatives does not
connect those alternatives electrically. ADC1 and the UI stay on I2C1,
J802-5/6. Both ADCs can therefore retain address 0x4A on separate buses.
[NXP mux definitions](https://raw.githubusercontent.com/nxp-mcuxpresso/mcux-sdk/main/devices/MIMXRT1176/drivers/fsl_iomuxc.h),
[module pin routing](https://wiki.somlabs.com/index.php?title=VisionSOM-RT117x_Datasheet_and_Pinout)

Evidence cross-check: the NXP header's definitions at lines 1382 and 1392
(reviewed 2026-10-22) give these tuples, ordered as mux register, ALT,
input-select register, daisy, pad-control register:

```text
GPIO_DISP_B2_12 LPI2C4_SCL: 400E8244, 6, 400E85C4, 1, 400E8488
GPIO_DISP_B2_13 LPI2C4_SDA: 400E8248, 6, 400E85C8, 1, 400E848C
```

The locally cached SVD-derived `imxrt-ral 0.6.2` register definitions
(`src/blocks/imxrt1176_cm4/iomuxc.rs`, pad-mux blocks at lines 6758–6858)
independently identify ALT6 as SCL on DISP_B2_12 and SDA on DISP_B2_13.
No local copy of the primary SDK header was located; its online contents were
read without downloading a new file.

Use open-drain I2C and suitable pull-ups to 3.3 V on the new bus: the carrier
does not supply I2C pull-ups on those SPI4-labelled pads. Whether this ADC
revision already supplies sufficient pull-ups was not verified. A starting
value for short bench wiring is 4.7 kΩ on each line, subject to checking the
combined resistance and rise time. Do not pull either bus to 5 V. This is a
verified pin-mux option, not a tested dual-ADC firmware implementation.

This needs a second FlexIO RX shifter/data path, DMA/buffers, four-channel
input mapping, both ADC control instances, and LPI2C4 setup. Firmware for it
exists (the LPI2C4 board is ADC 1 there): see "Two-ADC firmware" in the
[wiring guide](visioncb_rack_wiring.md). Extra inputs do not increase a
radio's mix/airtime capacity.

## What about GPIO-SVNS on J800?

The carrier silk/documentation spells this SVNS; the processor domain is
**SNVS**. J800-1 through J800-10 expose GPIO_SNVS_09 down to GPIO_SNVS_00.
They can serve as ordinary low-speed GPIO, for example buttons to ground with
appropriate low-voltage pulls, wake/tamper-related inputs, or control signals
through a suitable level translator. They are **not 3.3 V tolerant**: the
module supplies this domain at 1.75 V and lists 1.85 V maximum input. Do not
connect them directly to an ADC bus pulled to 3.3 V. J800-11 through -14 are
power-management/reset/wake functions, not four additional interchangeable
GPIOs. [Carrier J800 table](https://wiki.somlabs.com/index.php/VisionCB-RT1176-STD_v.1.2_Datasheet_and_Pinout),
[module electrical limits](https://wiki.somlabs.com/index.php?title=VisionSOM-RT117x_Datasheet_and_Pinout)

The SNVS mux registers expose tamper/GPIO functions, not LPI2C. Software I2C
with a proper bidirectional open-drain level translator is possible in
principle, but adds circuitry and timing work. The spare 3.3 V LPI2C4 pair
above is the simpler option and leaves J800 available.
