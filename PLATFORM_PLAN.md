# Platform plan: one codebase for wireless MIDI and wireless audio

Status: revision 2, 2026-09-08; progress notes through 2026-09-10. The desktop half
of step B is built and tested (codec, link modes, FEC, transport, keystream and tag,
simulator PHY; see §7). The SX1262 `Phy` adapter is on branch `phy-sx126x` off `main`
awaiting a hardware test. Bench hardware was ordered 2026-09-10 (§7, step C).
Revision 1 was built around the EFR32FG25; it was replaced after finding that the
FG25 has no I2S and that its OFDM mode cannot get under 3 ms (§3.6). This
document is meant to be read by the maintainer and by any coding agent (Claude,
GPT, Opus, whatever) that picks the project up later. Every decision has an ID, every
hardware claim is tagged **verified** (checked, source in §11) or **unverified**
(from earlier research or memory), and every component has a "done when" test.

Related documents:

- `README.md`, `AGENTS.md`, `PLAN.md` describe the MIDI system as it exists today.
- `ROADMAP.md` Stage 5 / "Audio capability tiers" and `docs/audio.md` describe the
  earlier audio plan (nRF5340 + Si4463/CC1200). This file supersedes their hardware
  and architecture sections. The codec design in `ROADMAP.md` "Codec engineering —
  sub-band ADPCM" remains valid and is referenced from §5.3.

---

## 0. Summary

| ID | Decision | Short reason |
|----|----------|--------------|
| D1 | One repository, one Cargo workspace, for MIDI and audio | Shared crates (crypto, UI, key store, band plans, config pipeline, panic log) are the point of compartmentalising; two repos would force publishing them |
| D2 | Audio radio is the **Si4463** (Silicon Labs, standalone SPI transceiver), 4-GFSK at 1 Mb/s, **two stereo mixes multiplexed on every carrier**, **direct-mode continuous streaming (decided 2026-09-08; long-packet streaming is the fallback)** | Cheapest part that covers 142–1050 MHz at up to 1 Mb/s, has documented properties, has 470 MHz modules today, and needs no vendor firmware |
| D3 | Audio host MCU is the **RP2350** **[Refined: the RP2350 is the PACK host; the RACK CPU is the i.MX RT crossover MCU -- see D40.]** | PIO does both I2S/TDM audio and the Si4463 direct-mode bit clocking with DMA and no CPU in the loop; Cortex-M33 with FPU for the codec; embassy-rp supports it; ~$1 |
| D4 | Every radio, including the future FPGA/SDR wideband PHY, is one implementation of a single Rust **`Phy` trait** with a capability descriptor (§4.2). Everything above the trait is radio-agnostic | This is what "different radio layer, no refactor" means concretely |
| D5 | The **stream frame** (stream id, sequence, timestamp, codec id, payload, auth tag) is the interoperability contract, independent of PHY. Packing frames into air slots is the PHY adapter's job | A pack built on the wideband PHY decodes the same stream frames as a pack on Si4463 |
| D6 | FEC and CRC are pluggable steps between transport and PHY, selected by the PHY's capability descriptor. Two shipping profiles: `lowest_latency` (detection-only parity, ~1.5 ms) and `robust` (rate-4/5 block code over 333 µs blocks, ~1.9 ms) | Si4463 direct mode has neither, so software supplies them; the FPGA PHY has LDPC and skips the software step. Latency and FEC trade directly, so it is a config key, not a decision |
| D7 | The **codec is on the critical path and it is frameless**: fixed per-band bit allocation, a constant number of bits every 4-sample group (83 µs), no frame-level adaptation. Bring-up uses IMA ADPCM stereo (itself frameless), the product uses the sub-band ADPCM from `ROADMAP.md` with adaptive allocation removed | PCM16 stereo (1.536 Mb/s) does not fit a 1 Mb/s radio; a frameless codec lets direct mode put bits on air as they are produced, which is what makes ~1.5 ms end to end possible (§4.6) |
| D9 | Radio, payload, codec, diversity mode, PHY parameters and role are **build-time config** in `configs/*.toml`, translated to Cargo features by xtask | Extends the mechanism the MIDI build already uses |
| D11 | **Every shipping build has a mode with at least three audio channels per MHz of declared bandwidth, and that mode is `dual`: two stereo (or four mono) mixes on a ~1.3 MHz carrier at 996 kb/s (4-GFSK, 498 ksym/s, inner deviation 62.5 kHz, BT 0.5; or 1.2 MHz at BT 0.4, decided in step C). This is a regulatory requirement, not an optimisation.** `narrow` = one stereo mix on a ~0.9 MHz carrier at 660 kb/s (330 ksym/s) is a second shipping mode that rides on that capability: 2 audio channels ÷ 0.9 MHz is 2.2 per MHz, legal only because the FCC test is that a qualifying mode *exists* (R14; the KDB inquiry must confirm the per-device reading before `narrow` ships). A 996 kb/s carrier with one mix on it is a bench configuration only and must never ship. (Revised 2026-09-10 after the mask simulation, `docs/regulatory/wmas_mask_check.md`: the old `single_narrow` at 0.6 MHz and 500 kb/s cannot meet the mask with any GFSK setting, and a 24-bit header plus a stereo block does not fit 166 bits anyway) | In 470–608 MHz a single-channel device is capped at 200 kHz; the only way a wider 4-GFSK carrier is legal is as a WMAS, which must have a mode carrying ≥ 3 audio channels per MHz (§3.7). A stereo mix is two audio channels (ETSI definition), so the rule is really "≤ 0.67 MHz per stereo mix" for the qualifying mode. Bandwidth scales with symbol rate at constant modulation index. `xtask` refuses any shipping profile whose mode set lacks `dual`. The FCC only requires that a qualifying mode exist, not that it run at all times (FCC 24-22 ¶58) |
| D12 | **The rack has one clock, chosen by the operator, and every digital input is a module behind one slot contract** **[Refined by D61 (2026-10-11): the radio keeps its own reference; the air rate follows the console by trimming the radio's symbol rate, not by feeding it the console-locked reference.]** (§3.9, decided 2026-09-11). A `clock_source` setting picks Internal (TCXO) or one digital input; a clock generator locked to it produces the ADC master clock and the Si4463 reference, so the radio follows the console when the rack slaves. Digital inputs that are not locked to the selected source show unlocked and are silent unless routed through a per-channel rate converter. Ultranet is received with AES3 receiver chips per pair and passed on through a buffered thru port; StageConnect is A²B (AD2428); Dante is an Audinate module; all present themselves to firmware as `ChannelSource`s behind the router | consoles work exactly this way; it keeps every later input format out of the runtime and the codec |
| D13 | **Remote configuration is IP over Ethernet and USB, one control API, no Bluetooth** (§3.10, decided 2026-09-11). The rack carries a W5500 Ethernet controller on SPI (hardware TCP/IP, `embassy-net-wiznet`) and exposes the same API over USB as a network device; packs are configured through the rack over the air (beacons down, the step H return slot up). Bluetooth is deferred: a phone app, if ever, talks to the rack over IP | this is how WWB and LinkDesk work; the RP2350 has no MAC or radio for anything else, and a $3 controller beats a second MCU |
| D15 | **The bodypack's antenna connector is the one the removable Shure and Audio-Technica bodypack antennas screw onto** (Jacob, 2026-09-13, proposed): the pack carries that jack on its top edge, fed from the radio card's u.FL by a pigtail, so the stock replacement whips fit — Shure's UA700 series is band-coded (UA700 470–530, UA702 470–588, UA710 518–578, UA720 578–698 MHz, from Shure's accessory page 2026-09-13) and is what the grant would list. Jacob confirms it is **SMA** (2026-09-13). The **rack uses BNC**, the connector rack receivers and the PSM transmitters use, so the rear panel carries two 3/8-32 BNC bulkhead jacks (u.FL-to-BNC pigtails from the cards; `hardware/chassis/half_rack.py`). Both are standard connectors, which is R17's 15.203 question for the KDB inquiry | the user keeps the antenna ecosystem they already own; one antenna type across rack and pack simplifies the grant |
| D16 | **Audio grounding and supplies on the products** (2026-09-13, from the Pico 2 + Teensy shield bench): every external audio connection is balanced or isolated and the analog section has its own regulated rail. Rack inputs: the combo jacks feed the ADC differentially (already in `hardware/modules/analog_in`), XLR pin 1 and the TRS sleeve go to **chassis** at the jack, not to signal ground (the AES48 pin-1 rule), so a console on another mains outlet cannot push current through the audio ground; the module's AVDD comes from its own **LDO** off the slot's 5 V (rev A has only a ferrite bead from the digital 3.3 V, which passes the buck's switching noise; change for rev B), with the ferrite kept after it. Pack: the headphone amp and DAC get their own LDO and a star ground at the jack; the pack is battery-run so no external ground meets it, and the USB-C port is charge-only while playing or its ground is isolated. Layout on every board: one unbroken ground plane, analog parts in one corner with no digital return path under them (the radio card's SPI/direct lines and the display SPI routed on the far side), the buck and its inductor away from the ADC/DAC. Acceptance (H3/H2 rows): inputs terminated, idle noise **≤ −95 dBFS A-weighted** and no change when a mains-powered console's ground is connected; on the pack, no audible artefact when the display redraws or the radio transmits **[Implementing 2026-09-16: `analog_out` is the first board built to this rule -- clean analog +5V from an ultra-low-noise LDO (TPS7A4901) off the slot's **+12V** (better headroom/PSRR than the "off 5V" this decision first named, now that the slot carries +12V), the -5V op-amp rail LC-filtered, and XLR pin 1 -> a CHASSIS net bonded to signal GND only through 1MΩ‖1nF (AES48). `analog_in` is now compliant too (rev B: AVDD from an LP5907 low-noise LDO off +5V -- 5->3.3 has headroom, unlike a 5V-analog part which needs +12V; jack pin 1 / TRS sleeve / shell -> a CHASSIS net, 1MΩ‖1nF to GND). **Full-device D16 audit (2026-09-16):** the input/output analog modules are the only boards with analog audio, so only they need the LDO + pin-1-to-chassis treatment (both now done); `ultranet_in`, `aes50` and `dante_ultimo` are all-digital + transformer-isolated (magjacks) with no analog rail -- D16's analog rules do not apply, they satisfy the general parts (unbroken GND pour, isolated I/O); the **mainboard** is compliant (two GND planes F/B + In1, bucks tucked by the DC jack away from the slots, and it carries no on-board analog audio -- that lives on the modules); the **radio card** is its own RF domain (its own low-noise TPS7A2030 regulator + shield can, D22), not D16 audio scope. Remaining: the **pack** (headphone amp/mic-preamp rail + star ground at the jack) at its D16 pass. **Slot rev H (2026-09-16): +12V bumped to 2 pins** (24 GND fingers, 2x each of +12V/+5V/+3V3, 6 spare) so the rails are generously provisioned; low-current modules use one +12V finger, high-current ones both.]** | the bench unit put audible digital noise into a mixer through the shared ground of a single-ended line input: most of it from a USB charger brick, the rest the Pico's own ground noise. Balanced inputs reject it as common mode; a separate analog rail keeps it off the converters; pin 1 to chassis keeps it out of other gear |
| D17 | **The modem lives on the radio module, not the mainboard; the mainboard↔radio-module interface is framed, already-encrypted audio blocks** (2026-09-14, from the RP2350 codec-cost measurements). The radio is a pluggable module like the input modules (§3.9), on its own slot (the M.2 2230 radio card of the rev-B work is step one). A **narrowband module** is the Si4463, which contains its own modem: the mainboard streams framed bits to its direct-mode clock/data. A **wideband module** is an I/Q transceiver front end plus an FPGA running the OFDM/TDMA modem, entirely self-contained: the mainboard streams the *same* framed bits and the module's FPGA schedules them into the air. So the mainboard never sees I/Q or OFDM, stays simple and fixed across both products, and the expensive wideband FPGA is paid for only on the wideband module. Same mainboard + swap the module + load the matching `Phy` driver (D4) turns a narrowband box into a wideband box. **Rejected:** wiring the radio's I/Q lines to a mainboard FPGA (the FPGA-on-mainboard route) — it forces a big wideband-capable FPGA and a high-speed I/Q connector onto every narrowband unit, paying for the wideband modem hardware on the product shipped first. **Consequences:** (a) the mainboard processor is chosen purely for the codec + framing + crypto + control load (the H7 / i.MX RT / RP2350 question, R20), decoupled from the modem; (b) the FPGA is a wideband-**module** decision, made when that product is built, never a mainboard cost; (c) the radio-module connector must be specced now for the most demanding future module — the framed-bit link, SPI config, frame/slot sync, reference clock, power, an ID/presence EEPROM (as the radio card and input modules already carry), **plus spare high-speed differential pairs** (M.2 2230 has PCIe-grade pairs) so a future module can run a faster framed-bit link or, if ever wanted, I/Q; (d) the whole box becomes mainboard + input-module slots + radio-module slot(s), every module pluggable and self-identifying | one mainboard, radios evolve as modules, wideband is a module + a `Phy` driver, and the two hard part-choices (mainboard CPU for codecs vs radio-module processor for the modem) are made independently |
| D18 | **Modules carry a versioned interface contract for safe hot-swap, and every module slot carries a firmware-programming path** (2026-09-14, extends D14/D17). Each module (radio, input) holds in its ID/presence EEPROM: type, hardware rev, firmware version, and — the key field — an **interface (contract) version** plus the **minimum interface version it still supports**. On insertion the mainboard reads the EEPROM and negotiates the highest interface version both understand. **A swap for an older or newer module is safe whenever a common interface version exists, independent of its firmware version:** the framed-bit radio interface (D17) and the input-slot audio bus (§3.9) are stable, so the interface version bumps only on a breaking change and most swaps and updates are transparent. Cases: a module on a compatible interface version runs as-is; a module whose firmware is older than a signed image the mainboard holds is offered/auto-updated per D14 policy; a module **newer** than the mainboard understands runs in the negotiated-down mode both support, or, if none exists, is refused with a clear message rather than misbehaving. **Wiring the update path (D14 pushes images to every component):** every module connector must carry a programming path — a bootloader over the existing config bus (SPI/I2C/UART, no extra pins) for MCU modules, and an SPI config-flash write path for FPGA modules (the wideband radio module). The mainboard chip that runs updates and the UI/web/admin also needs an inter-chip programming link to any second mainboard processor (e.g. H7↔RP2350 over SWD or a UART bootloader) and uses the radio link itself to push pack images over the air. So that chip's I/O budget must include: each module slot's programming bus, the inter-processor link, and the radio. | swapping a module is a non-event as long as the contract version matches; firmware currency is a separate, self-healing concern (D14); the admin chip is specced with the reach to update everything |
| D20 | **Every processor-bearing board — mainboard, radio module, input module — carries one standard debug/program connector** (2026-09-14). One connector and one probe for any chip: ARM MCUs debug over **SWD**, FPGAs over **JTAG**, and SWD rides the JTAG pins (SWCLK = TCK, SWDIO = TMS on ARM's SWJ-DP), so a connector carrying the **JTAG superset** serves both. Signals: TCK/SWCLK, TMS/SWDIO, TDI, TDO, nRST, GND, and VTref (target-voltage sense) — a **6–7-pin JST-SH** (1 mm). The 3-wire Pico SWD JST is too few for FPGA JTAG, so the wider JST is the standard. This is the bring-up and factory path; field firmware updates go over the module's config bus (D18), no probe. **Probe:** a plain SWD-only probe (the RPi Debug Probe) will not do the FPGA's JTAG, so keep a JTAG+SWD probe on hand (an FT2232-based one or a J-Link) for the FPGA modules, or program the FPGA through its config-flash over SPI and use SWD for the MCUs. | one probe brings up and reflashes every processor and FPGA in the system, MCU or fabric, over the same little connector |
| D21 | **The half rack is Si4463-only, up to four stereo mixes; all wideband work moves to the full-width 1U** (2026-09-14, re-scopes D19). The half rack is space- and I/O-constrained: the two-slot spanning card is a tight ~54 x 44 mm, its two input slots can't cleanly carry 32 channels, and one M.2 TDM lane strains near ~49 MHz at that count. Making it wideband-ready would add audio-to-slot routing, the HS pairs, the spanning mechanicals and larger slot power to the **first** product for a capability the 1U serves properly (four input slots, room, a bigger radio module). So the half rack ships Si-only at 2-4 stereo (still beyond any existing half rack), and the wideband module + its mainboard support are the 1U's job. **Kept for free:** the M.2 radio-slot pinout stays reserved (audio port, HS pairs, REF_CLK defined but **NC** on the half rack), so a later half-rack revision could still go wideband without recommitting the contract; only the routing/power/mechanical work is deferred. Reversible if the half rack's constraints turn out looser than expected. **[Refined by D45c: the i.MX rack wires all four slot lanes on both slots (SAI1 x2 each way on A; SAI3 + SAI2-slaved on B); the ~49 MHz single-lane concern applies to the radio slot's TDM port, which stays NC on the half rack.]** | de-risk and cheapen the first board; wideband lives where it fits |
| D22 | **The Si4463 radio is a small castellated module, reused on an M.2 carrier (rack) or soldered directly (pack)** (2026-09-14, supersedes the rev-B solder-or-slot dual-purpose card). The M.2 slot carries the superset of radio lines (D17); the Si module uses only the subset it needs (SPI, direct-mode data/clock, control). One Si4463 design: on an M.2 carrier it is field-swappable in the rack; soldered straight onto the bodypack it saves the space of a connector. Estimated ~15 x 20 mm (Si4463 4x4 QFN + match + TCXO/xtal + u.FL + decoupling), in line with commercial Si4463 modules trimmed to need. | one radio design for rack and pack; a compact pack |
| D23 | **1U wideband audio routing and FPGA class** (2026-09-14, guides the 1U; deferred with the rest of wideband per D21). The 1U's four 4-in/4-out slots make 32 in + 32 out, all of which feed the FPGA that does the codec.  **One FPGA does codec and modem** (the codec is nearly free in fabric; two FPGAs is the thing to avoid).  **On the 1U it goes on the mainboard, not the radio card** (revised 2026-09-14): the 32 figure is **channels** (16 in + 16 out), not wires. Each slot has its own connector carrying data lanes (`slot.py` row a: IN0-IN3, OUT0-OUT1) plus shared BCLK/FCLK/MCLK; a lane is TDM and carries several channels. So on a 1U each slot reaches the mainboard FPGA on ~1 in + 1 out TDM lane (≈8 data lanes for 4 slots) + the three clocks, over short per-slot point-to-point traces — not a 32-wire harness. (The half-rack rev-A host currently wires only IN0/IN1 per slot, `HALF_RACK_WIRED`. [Refined by D45: the i.MX rack wires all four lanes on both slots.])  A mainboard FPGA sits inches from the slots and gathers those on short, clean traces, does the 32-ch codec and the modem, and only **I/Q** (a few LVDS pairs) crosses to a **transceiver-only radio module**.  Putting the FPGA on the radio card instead would force either all ~16 audio lanes across the card connector or a separate aggregator — the very middleman to avoid — or a shared multi-drop TDM bus (2 lanes each way ≈ 7 signals, but a 5-connector multi-drop net at 25–49 MHz is a signal-integrity problem).  The shared-TDM-bus "~7 signals" is only clean on a single board, not across removable module connectors.  This makes the 1U mainboard wideband-dedicated, which is fine (the 1U *is* the wideband product); it does not change the half rack (D21) or D17 for the half rack's dual-purpose slots.  **Rejected:** routing audio through the main CPU to remux to the radio (the CPU does no work on those samples — pure added latency; the CPU is the TDM clock master and controller, not in the audio data path). **FPGA class:** the modem (FFT + FEC + sync), not the codec, sizes it — roughly 50–100K LC and 50–150 DSP.  Candidates: Lattice ECP5-45/-85 (open toolchain, cheap), Xilinx Artix-7 A50T/A100T, or a **Zynq-7020** (ARM + fabric, one chip for the module's control + codec + modem, a scaled-up ADALM-Pluto).  The Tang Primer's GW2A-18 is a prototyping part, likely too small for the full 32-ch codec + OFDM + FEC.  Exact size is set by the modem design (FFT length, FEC, carriers), decided when the wideband product is built. | one FPGA on the 1U mainboard aggregates the per-slot audio locally and only I/Q crosses to a transceiver-only module; size for the modem, not the codec |
| D24 | **Temperature grades and thermal design** (2026-09-14). A rack interior runs 50-60 C and sun pushes ambient higher; a chip burning ~1 W in a sealed box adds 10-20 C of junction rise. So: the pack's **RP2350** (~0.1-0.3 W) is a non-issue to +85 C. The rack CPU candidates need their **industrial temperature grade** (STM32H755 to +105 C grade 7; i.MX RT1062 industrial to +105 C Tj) plus copper pour and possibly a small heatsink at their ~0.5-1 W. The **wideband FPGA + I/Q transceiver (1-2 W)** need real thermal design (heatsink/airflow) — another reason wideband lives in the 1U, not the first products. Spec industrial-grade parts for anything shipping into a hot rack or outdoor use. | don't get caught by a chip's commercial temp grade in a hot venue |
| D25 | **The wideband bodypack is power-limited, not size-limited** (2026-09-14). A wideband pack must demodulate the whole ~6 MHz OFDM carrier to extract its 1-2 mixes, so it carries nearly the rack's modem FPGA plus a transceiver: ~0.5-1 W FPGA + ~0.5-1 W transceiver = **1-2 W**, versus **under 0.5 W** for the narrowband pack (Si4463 RX + RP2350).  So a wideband pack has ~3-4x the draw and proportionally shorter runtime (the known cost of this system class).  The FPGAs fit a pack physically (8-17 mm packages); pick the **lowest-power** option for a pack (Efinix Titanium, Lattice Nexus CrossLink/Certus-NX, or a small ECP5) and avoid the Zynq's ARM cores in a receiver.  Codec load is not the constraint: 32 sub-band channels are ~8-16 DSP blocks (TDM), ~10-15%% of any mid-size FPGA; the modem sizes the part. | wideband packs trade battery life for channel count; narrowband packs stay far more efficient |
| D27 | **The radio module reuses the radio card's proven RF layout as a castellated part on a cellular-size M.2 carrier; the mainboard takes two** (2026-09-15, Jacob; supersedes the 16x20 WiFi-size target of D22/R22/R23). A DRC-clean, RF-correct 16x20 both-side layout could not be produced headless (blind placement of ~50 parts on that density overlaps badly, and the impedance/length-sensitive front end must not be blindly autorouted). So the module **reuses `hardware/radio_card`'s proven placement + routing** (same Si4463 circuit, RF **design** correct per AN648/AN643 + elliptic LPF; layout autorouted, nothing built/measured -- **RF review + bench measurement still owed**, plan H5/R21), re-terminated from M.2 fingers to **castellations** (robust direct-solder, D22). Body **~22 x 26 mm**. **Rack:** the castellated module reflows onto a **cellular-size M.2 carrier -- 3042 (30 x 42 mm)** (the module is 22 wide, so it needs a 30-wide carrier; 4 mm side / 8 mm end margins hold the u.FL + stand-off); the **mainboard is modified to take two** 3042 slots (from 2x 2230) -- ample room on the 210 x 120 board, a slot/stand-off relayout. **Pack:** **two** modules soldered directly for **diversity RX** ([[diversity-rx-no-select-race]]) -- 44 x 26 mm side-by-side fits a ~45 x 70 mm bodypack PCB (tight but feasible). **Trade accepted:** larger than WiFi-size, but RF-correct and buildable now instead of a risky blind shrink; the 16x20 shrink stays a later GUI option. | reuse the proven radio layout instead of re-deriving it tiny and blind; carrier + mainboard + pack all grow to fit two ~22x26 castellated modules |
| D27a | **The castellated module routes fully DRC-clean headless once the host-row order matches the buffer fan-out; the earlier host-order reversal is removed** (2026-09-15, from Jacob's "fix this, i'm not comfortable routing this stuff"). The module (`hardware/radio_module/si_module_pcb.py`) reuses the radio card's placement (D27) but stalled at 21-34 DRC because the host castellation *order* had been **reversed** in `tools/si_module.py` to give the *carrier* a crossing-free castellation->M.2-finger fan. That reversal turned the module's own **buffer -> castellation** fan into a **full crossbar** (nearly every host net crossing the board), which neither the grid router nor the tscircuit capacity-autorouter could close on 2 signal layers. **Fix:** restore the host row to the buffers' fan-out order (= M.2 finger order; drop the `reversed()`). The internal fan is then monotonic and the **deterministic grid router routes every net -- RF, chip, planes, all 11 host digital lines -- at 0 DRC, 0 unconnected, 0 schematic-parity** (only 10 cosmetic silk warnings); tscircuit is no longer used on the module. A geometry-driven straggler-connector closes the short final hop into the edge PTH castellations. **Consequence:** the crossing burden moves to the carrier, which is fine -- the carrier is a spacious pure adapter, and once rebuilt on 3042 (R22/D27) with the module at 0/180 deg the carrier fan is *also* straight. Nothing is fabricated or granted yet, so this sets the **permanent connector pin order**. **Still owed on the module:** RF ground-via fence (`rf/impedance.py`) + silk tidy (both cosmetic); RF review + bench measurement (H5/R21). | the module's routing block was one reversed pin order, not a router deficiency; fix the order and a deterministic grid router closes the whole board, and the carrier (spacious) absorbs the crossbar |
| D27b | **The module gets a real soldered metal shield can + GND via-fence (KDB 996369 item 1); the reused placement had no room, so the module grew 22x28 -> 22x31 and the support row moved below the wall** (2026-09-15, from Jacob: "is there anything on this module that might cause it to be rejected by the FCC" -> "add the shield can and via fence"). The single-modular-grant strategy (H3) needs the module to contain its own RF emissions; the design had only a *sprayed conductive conformal coat* (the weaker KDB argument), no metallic can -- the one clearly rejectable thing on the board. A can needs its walls to land on a ~1 mm bare-board channel, which the reused radio-card placement (D27) did not have (parts packed continuously to the castellation row). **Fix:** a `SiModule_Shield` footprint (four GND wall solder pads the can reflows onto, lid cut-corner over the u.FL for the cable exit -- Jacob) over the whole radio; a **GND via fence** (F.Cu/In1/B.Cu stitching, dense on three walls, gapped on the host-I/O wall) forming the Faraday cage; and an F.Cu keepout under the walls so the buffered host lines cross under the bottom wall on B.Cu.  It did not fit at 22x28 (option 2: the support row -- ID EEPROM, control-line pulls, +3V0/+3V3 decaps -- jammed the host fan against the wall, 5 nets unroutable), so per Jacob's "try 2, then 1" the module **grew to 22x31** (option 1) and that support row was relocated into the widened area below the wall, clear of the fan.  Result: the grid router closes the whole board -- RF, chip, planes, all host lines, the can ring and the fence -- at **0 DRC / 0 unconnected / 0 parity** (18 cosmetic silk warnings).  **Owed at RF review (H5/R21):** which +3V0 decaps ought to sit *inside* the can (a few are just outside now), the harmonic/GPS-L1 3rd-harmonic and mask measurements, and the can part number/height. The 22x31 module still fits the 3042 carrier (R22/D27) and two side-by-side in the pack. | the conformal-only shield was the one likely FCC rejection; a proper can needs bare-board wall channels, which cost 3 mm of module length and a support-row move -- now a full metal cage, routed clean |
| D27c | **The carrier is M.2 2242 key-B, not 3042; the mainboard takes two of them in the rear-centre; a custom key-B socket footprint was built** (2026-09-15, doing the mainboard relayout Jacob asked for, and correcting D27). The module is **22 mm wide**, so a **22-wide 2242 (22 x 42)** key-B card fits it exactly -- the **30-wide 3042** D27 first named was based on the outdated assumption that the *carrier* held the u.FL (it does not; the module keeps its own), so 30 mm was wasted width that also made the mainboard fit worse.  The 42 mm *length* is unavoidable (31 mm module + fingers + stand-off).  **Socket footprint:** KiCad ships only the M.2 card-*edge*; the *socket* is custom (`lib/make_footprints.py` `m2_socket_b_2242`, `OSRF:M.2_Socket_B_2242_H4.2`) -- the standard 22 mm-class 67-tail M.2 connector (same body the 2230 key-E socket uses) with the key moved to B (no tails at 12-19) and the stand-off at 42 mm.  **Mainboard (`half_rack_main`):** the two radio sockets moved from their old spot (front, behind the input slots -- where the 42 mm cards collided with the slots) to the **rear-centre clear area** (x 25..140, y 0..52), 2.45 mm up on their stand-offs, close to the rear-panel BNC bulkheads for short u.FL pigtails.  Schematic re-wired to `tools/carrier_2242.py` (ERC clean, SKiDL/KiCad netlists identical, 86 parts); placement 0 courtyard overlaps; the board then **routes complete with Freerouting -- 1812 tracks, 345 vias, 0 DRC errors / 0 unconnected** (6 cosmetic silk-clipped-at-edge warnings on the rear connectors J1/J3/J8).  The carrier board itself re-lays out and routes DRC-clean at 22 x 42 (0 DRC, all 11 signals + power, one cosmetic mounting-hole GND sliver, as before). | the module is 22 wide, so the carrier is 2242 not 3042 (D27's 30-width came from a carrier-holds-u.FL assumption that no longer holds); the M.2 socket is a custom key-B footprint; the 42 mm cards move to the rear-centre by the BNCs |
| D27d | **The shield can is a plain RECTANGLE with the u.FL OUTSIDE the ring (superseding the notch)** (2026-09-15, from Jacob: "the ground script that the shield solders on to is going around the ufl port. need to fix that" -> "nudge the u.FL so the can is a rectangle"). D27b's ring ran nearly the full board width (right wall x21.3) with the u.FL meant to sit under a lid cut-corner; an interim rev (e938de0) notched the top-right corner out around the u.FL -- an L-shaped can. Both still had the solder ring wrapping the connector. **Fix:** pull the ring's right wall in to x17.05 -- between the harmonic LPF (last cap C8, inside) and the u.FL (outside, in the open corner) -- so the can is a plain ~17.0 x 23.9 mm rectangle and the ring never touches the u.FL; the RF feed crosses the right wall through a 1.4 mm `SHIELD_APERTURE`. The u.FL nudged +1 mm right; the three buffer +3V3 decaps (C24/C32/C25) and the MOSI/SCK buffer (U4) that the pulled-in wall would have grazed moved clear into the open corner; the host-net route order was retuned so the greedy grid router still closes every line. **0 DRC / 0 unconnected**; the module/carrier/assembly renders redone. The TCXO (Y1) and its decap stay inside the can with the rest of the RF. | a plain rectangular can is orderable and cheaper than an L-shape, and the antenna pigtail mates freely outside it; the RF that matters -- chip, front end, TCXO -- is still fully caged |
| D28 | **The radio module is the Silicon Labs Si446x reference design re-tuned for 470-608; reuse Silicon Labs' reference LAYOUT, not our autorouted one** (2026-09-15, from Jacob's "reuse an existing design + part change" question). A Si4463 module's band is set entirely by its discrete matching network (PA match, RX match/balun, harmonic filter, ~10-15 L/C), not the chip (119-1050 MHz). **[Corrected 2026-10-08, R26: wrong for 525-850 MHz. The Si4463's synthesizer covers only 142-175, 283-350, 350-525 and 850-1050 MHz; 119-960 continuous is the Si4464.]** Ebyte E30-400M / HopeRF RFM26 are ~410-525; **no stock module covers 470-608**; the band change is purely those passive values. The canonical reusable design is **Silicon Labs' own**: **AN648** (PA class-E match) + **AN643** (RX match) give topology + per-band values, and the **Si4460/61/63/64 RF Layout Design Guide** + their reference/eval-board gerbers give a *validated* placement/routing. `radio_card`'s `rf/design.py` already implements AN648/AN643 for 470-608 -- so the schematic IS the reference re-tuned. **Action:** for the module PCB, **adopt the Silicon Labs Si446x reference layout and drop in our 470-608 matching parts**, rather than hand-routing/autorouting `radio_card` (which was the RF-review risk, D27) -- a manufacturer-validated RF layout with a part change, then castellate the host edge + add the u.FL/pigtail. Ebyte E30-400M (owned) is bench-only at the 470-510 overlap, too small to rework. | don't hand-route RF from scratch: the band is just the matching parts, and Silicon Labs publishes a validated layout to reuse with our values |
| D29 | **Antenna requirements** (2026-09-15, Jacob). **Requirements (all 50 ohm, all band-tuned for 470-608 -- the impedance design gives a clean 50 ohm port, `impedance.py`):** *Rack TX* via the BNC bulkhead (D15): quarter-wave whip (stock, ~13 cm, ~0 dBi), half-wave aftermarket (~26 cm, ~2 dBi), or external Yagi/log-periodic (concert, ~7-10 dBi) -- **any 470-608 50 ohm antenna**; a non-470-608 antenna (e.g. a 900 MHz/2.4 GHz unit) will NOT work. *Pack RX*: short antenna(s) with a **matching network** at each port; the **headphone cable as antenna** is the standard IEM trick (PSM300), and with 2-module diversity use e.g. the cable + a short internal whip. **To do:** design the pack antenna **matching network** (cable/whip to 50 ohm at 470-608) and the diversity antenna arrangement. | antennas are any band-correct 50 ohm type, and the pack uses the headphone cable + a short whip with a match |
| D30 | **Real-world RF hardening is designed in with math/DSP, not just bench refinement** (2026-09-15). The incumbents' "field-hardened" edge is largely refined signal processing we can design from first principles: **diversity combining** (maximal-ratio combining across the pack's 2 modules, ~10 dB against Rayleigh fading; selection/equal-gain fallbacks), **FEC coding gain** (the Block/BCH FEC already in the stack, several dB of margin), a designed **fade margin** in the link budget, **frequency-coordination algorithms** (intermod-product-free channel plans, spectrum scan -- what Wireless Workbench does, pure math), and **interleaving + PLC** to spread/conceal errors. Being software-defined, these can adapt live (rate/power/channel). The non-math part -- front-end filtering/shielding/antenna quality -- follows the Silicon Labs reference (D28) + bench measurement (H5/R21). So real-world robustness is an engineering target, not an impenetrable moat. **To do:** write the link budget + fade-margin calc, the diversity-combining DSP, and the frequency-coordination solver. | most of the "you can't match their real-world RF" gap is diversity + FEC + coordination + margin, which is math we design in |
| D31 | **Management ecosystem: build our own AND interoperate with the incumbents'** **[Refined by D77 (2026-10-18): the multi-brand tool is FOSS, not sold, in its own repository, and may configure third-party gear over Bluetooth/BLE; our box's control path stays Ethernet/USB.]** **[Refined by D66 (2026-10-18): the own coordination software's channel-plan engine is the TypeScript/Python ports under the Rust crate's golden vectors now, the Rust engine as WebAssembly once the app is built; D64/D65: its plans avoid our own hardware's lines, per hardware set.]** (2026-09-15, Jacob). The coordination/monitoring/control software is a real part of the product (D29). Two tracks: (a) **our own** -- web/app control over the box's Ethernet/USB (already planned, no Bluetooth): channel coordination, spectrum view, per-pack levels/battery/RF telemetry, firmware push (D14), multi-unit management; (b) **interop** -- import/export standard **frequency-coordination data** (compatible channel-plan formats) so a shop already running Shure Wireless Workbench / Professional Wireless / RF coordination tools can plan our channels alongside their gear, and present standard telemetry where practical. This lowers the switching cost for pros and is a recurring-revenue/stickiness layer (D-business). **To do:** spec the control API + the coordination data format; decide which incumbent formats to import/export. | own software for our users, plus speak the coordinators' language so we drop into existing workflows -- both a feature and a moat |
| D32 | **Removable standard antennas are legal on a Part 15 wireless mic; unlicensed power limits** (2026-09-15, from Jacob's "can I use removable antennas" question; sourced FCC research). **Key findings (primary sources -- CFR text):** (1) **Removable standard antennas (BNC/SMA/whips) are legal on a Part 15 wireless mic**: **47 CFR 15.203 explicitly EXEMPTS 15.236 devices** from the unique-connector rule ("...shall not apply to ... devices operated under 15.236"). So D15's BNC/SMA plan needs no professional-installation route or proprietary connector -- this **resolves R17's connector question**. Power is bounded by the **50 mW EIRP** limit (15.236, <=1 MHz; 100 mW for the >1 MHz WMAS mode) regardless of connector. (2) **Part 74 alone does NOT grant Part 15 rights** -- a device must explicitly list Part 15C to be operable unlicensed. (3) **Unlicensed use is legal** within 15.236 limits (<=50 mW EIRP, <=200 kHz single-channel, on a vacant permitted TV channel, OUT of the 600 MHz band 617-652/663-698, ch 37 614-616, and >=4 km outside a co-channel station contour). **Power plan consequence:** the +20 dBm (100 mW) PA is fine for Part 74 and for the >1 MHz WMAS unlicensed mode (100 mW EIRP), but a <=1 MHz unlicensed narrowband channel must back off to **50 mW EIRP** (accounting for antenna gain) -- fold into D11/D29 and the pack/rack antenna gain budget. | 15.236's own 15.203 exemption means the removable-antenna ecosystem (D15) is already legal -- R17's connector worry was unfounded |
| D33 | **The input-module slot is a Samtec MEC1-130 60-position edge card (58 contacts), not the DIN 41612 of D26/rev F** (2026-09-15, from Jacob: "enough pins for the full spec plus disconnected extras for future use and backwards compatibility", reliability worth the cost). D26 planned a 3-row 48-way DIN (row b populated) to carry the full spec on the same body as the 2-row; but a real 3-row DIN 41612 that carries 48+ contacts is **76-81 mm wide** (48-way @5.08 mm column pitch, or 96-way @2.54 mm -- the only stocked LCSC options) and does **not** fit the 60 mm card, and the exact 2-row Harting is stock-0 on LCSC. An **edge card** solves it: the module's front edge is plain gold fingers (no card-side connector part), a **Samtec MEC1-130-02-L-D-EM2** edge-mount socket on the mainboard receives it. **58 contacts** (30 columns, key at col 8) carry the full spec -- top face = signals, bottom = grounds + power -- with reserved SPI/GPIO/RSVD headroom; extra fingers cost nothing on the card, so a future module populates more and an older one leaves them bare (both compatible). Reliability = premium gold edge-rate; cost ~$6-11 (one socket, card side free) vs ~$1.80 for a DIN pair; LCSC stock ~19-99 (fine for proto/small runs, Digikey for volume). Pin count checked sufficient even for the **wideband product** -- its high-speed complexity is on the M.2 *radio* slot (D19), not this input slot, whose needs (audio lanes, clocks, control, power) fit 58 with grounds and reserve. `tools/slot.py` rev G, `lib/make_footprints.py` MEC1-130, `ModuleSlot_MEC1_130` symbol; analog_in + ultranet_in route with the fingers, the mainboard with the edge-mount sockets. The rev-F board-to-board gap is gone (the card edge inserts into the socket; seating depth UNVERIFIED, measure on the first pair). | the DIN that fits the card cannot carry the full spec and the DIN that carries it does not fit; an edge card carries 58, puts only free fingers on the module, and reserves future headroom |
| D34 | **The AES50 / console-network input module is a gateware-agnostic ECP5 FPGA card (AES50 or AES67), single-slot; Dante stays a separate Audinate module** (2026-09-15, Jacob). AES50 has no third-party SuperMAC chip to buy (Music Tribe owns the IP: Sony -> Klark Teknik -> Behringer), but AES50-2011 is a **royalty-free open AES standard** -- so the data link is implemented from the spec on our own FPGA, and the gateware can be **open-sourced** (the standard licenses reading + implementing it). The **same board runs AES50 or AES67** (RTP/PTP over Ethernet, Dante-in-AES67-mode interop) by loading different firmware -- both share the Cat5 + magjack + 100 Mbit line, differing only in gateware; the magjack pairs go straight to the FPGA LVDS (software-defined line). **Dante is NOT this board** -- it needs Audinate silicon (Brooklyn/Ultimo) and is its own module. Parts: **Lattice ECP5-25 LFE5U-25F-6TG144C** (TQFP-144, routable, LCSC C19979187), 2x RJ45 magjack (A = console, **B = passthrough/redundant**), SPI config PROM, **on-board JTAG programming port** (the CPU/FPGA-module rule [[module-cpu-fpga-programming-port]]), 24AA02 ID EEPROM, 2.5 V + ~1.1 V rails from slot power. **Single slot suffices** -- 48+48 AES50 channels fit the rev-G 4-in/4-out lanes (64+64), and the FPGA + 2 magjacks + support fit 60x60; **all 4 in + 4 out lanes wired** so the card is full-duplex (monitor downlink + mic-receiver/wideband uplink). `hardware/modules/aes50` holds the schematic scaffold (builds, consistent netlist, KiCad ERC 0 errors); PCB + the AES50/AES67 gateware are the follow-on. Nothing built or measured. | one FPGA card, firmware picks the protocol; AES50 is an open royalty-free standard so we can implement + open-source the gateware; Dante needs its own silicon and stays separate |
| D35 | **POTENTIAL / not set in stone -- a modular stagebox as a second product from the same platform** (2026-09-16, Jacob, "future potential"). A stagebox = analog I/O on the box + a network uplink to a console -- i.e. the OpenStageRF platform minus the radio: the module ecosystem + a host that aggregates the module TDM and cross-connects it to a network module, plus a screen/web routing UI. Architecture (Jacob): front-panel XLR/combo analog I/O + **one double-slot in the back for the network card of choice** (AES50 / Dante / Ultranet / StageConnect-A2B), so ONE box speaks any protocol by swapping the back card -- which no incumbent sells (Behringer S-series is AES50-only, the Midas DN StageConnect boxes are A2B-only). **Cost reality (checked against real 2026 street prices):** Behringer/Midas price BELOW our achievable low-volume modular cost -- S16 (16 Midas pre + AES50) ~GBP355, S32 (32 pre) ~GBP639, Midas DN4888 (8x8 line + StageConnect) ~GBP261, DN4816-O (16 line out + StageConnect) ~GBP289. Our equivalent modular builds land ~1.5-1.8x those prices (their scale + vertical Midas-pre/AES50 integration is uncatchable). **So NOT a cheaper-stagebox play** -- the wedge is protocol-flexibility (swappable network back) + per-input quality choice (value ADC5120 vs a premium discrete-pre module), not price. Reuses everything already built (modules, slot, mainboard-as-TDM-aggregator). Deferred; revisit if the flexible-box angle is worth a product. | a stagebox is the platform minus the radio, but incumbents win on price via scale -- pursue only for the swap-any-protocol flexibility, not to undercut them |
| D36 | **Signal integrity is a required, not-yet-done pass on every board with fast signals; spec the TDM for TDM32** (2026-09-16, Jacob). The mainboard + module cards were auto-routed by Freerouting to one generic net class -- **connectivity-complete, not SI-complete**. Fast nets needing controlled impedance + coupled/length-matched routing + separation: the **audio TDM lanes** (BCLK/FCLK/MCLK + data on the module slots -- 50 ohm single-ended, length-matched within a lane), **USB-C** (90 ohm diff), **Ethernet** (100 ohm diff: W5500<->magjack, and the AES50/Dante/Ultimo cards), and the **radio sockets** (SPI/clock + reserved HS pairs).  **Spec the TDM for TDM32 even though rev A is TDM16**: TDM32 @48k/32-bit -> BCLK ~49.152 MHz (TDM16/16-bit is 12.288; 96 kHz doubles it), so design the TDM traces good to ~50 MHz -- the MEC1-130 slot bottom-face GND interleave (rev G) already gives a return beside each top-face signal.  Only the radio card/Si module has impedance done (rf/impedance.py, 50 ohm + GND fence).  **Headless vs GUI:** a defined stackup + impedance-target net-class WIDTHS + diff-pair net definitions + rules can be set headless and re-routed to width; the actual COUPLED diff-pair routing + length matching + deliberate separation are a KiCad-GUI/interactive step (Freerouting does not understand impedance).  Do before any board is fab-ready. [[mainboard-signal-integrity-todo]] **STATUS (2026-09-16, mostly done):** implemented in `tools/si.py` (shared ruleset) + `tools/si_route.py` (`apply_netclasses`), wired into `mainboard/half_rack_main_pcb.py` + `tools/module_board.py`. Chose a **thin-outer JLCPCB 4-layer stackup** (~0.12 mm outer prepreg, 3313-ish Er 4.1) so **50 ohm = a routable 0.20 mm** (the default 0.21 mm outer forces 0.34 mm, which broke routing -- Freerouting left 15+ nets). Widths (computed with rf/impedance.py's solver): **50 ohm SE 0.20 mm; USB 90 ohm 0.18/0.15; Ethernet 100 ohm 0.15/0.16** -- MUST be re-confirmed on the fab's impedance calculator for the exact stackup ordered (JLCPCB or PCBWay; the thin-outer stackup is a non-default selection at both). Classes ride KiCad's Specctra DSN into Freerouting (verified), so every fast net routes at its impedance width; the analog ADC inputs are guarded out and port-numbered Ethernet (ETH0_/ETHA_) is caught, so the network cards get 100 ohm. **Headless FR does not couple diff pairs** (`couple_diffs=False`): the 3 mainboard pairs (USB, ETH x2) get their exact coupling/gap in KiCad's interactive diff-pair router (a few min, reads the classes) -- normal pro practice. Mainboard auto-routes to impedance width with only **N$1 (a magjack status-LED trace) left for the GUI**, plus the 3 known radio-carrier courtyard grazes. Modules (analog_in/ultranet_in/dante_ultimo) route clean (0 unconnected, silk-only DRC); **aes50's 216 violations are its dense single-slot 6-layer fanout, which the settled double-slot rebuild fixes** (D34), not an impedance issue. TDM specced at 0.20 mm 50 ohm, good past TDM32's ~49 MHz. **[Refined 2026-09-17 (i.MX rev B): the mainboard is SIX layers -- `si.py` STACKUP_6L (F/In2/In3/B signal, In1 GND, In4 power), outer prepreg 0.10 mm Er 4.05 -> 50 ohm 0.17 mm, USB 90 ohm 0.15/0.13, GbE MDI 100 ohm 0.12/0.13, solved by the same microstrip solver as the 4-layer set (diff figures still the gap~2x-width approximation; confirm at the fab). New classes RGMII (50 ohm SE, length window in the .kicad_dru) and MEM (microSD + FlexSPI). The impedance classes are held to the outer layers by a DRC rule; the inner layers are BGA-escape / slow-signal layers.]** **[Route attempt 2026-09-17 (rev B, 6 layers, Freerouting headless, 8 threads, 22 passes): plateaued at 71 open connections from pass 15 on; final DRC 60 unconnected, 555 violations -- 164 impedance-class tracks (USB/RGMII/MDI) pushed onto inner layers (the outer-layers-only rule caught every one), 199 hole-clearance and 18 drill/via-size hits in the BGA via field, 24 diff-pair gap. Conclusion: the 289-ball escape is not an autorouter job. Next: a deterministic fan-out script (dogbone via per used ball, escapes pre-routed on In2/In3 by ring, impedance nets pre-placed on F/B at class width), then Freerouting for the remainder. The partial board is committed as half_rack_main_imx.kicad_pcb, NOT for fabrication.]** **[2026-09-19: deterministic fan-out written -- `hardware/tools/bga_fanout.py` (dogbone via at each used ball's outward diagonal, outer two rings straight out on F, rings 3-6 escaping on integer row/column lines on In2/In3/B with a crossing check, impedance nets on B first, 0.10 mm inside the body, everything locked as fixed wires). On rev B: 66 vias, 58 + 69 + 8 escapes, one ball (RGMII_RXD3) left to the router; the bare fan-out passes DRC with 0 shorts and 0 hole-clearance hits. In4 is a plain +3V3 plane; +1V0 is routed from the core balls' vias (an island would thread between +3V3 balls one ring out). Freerouting then runs on top with keep_locked.]** | 0-unconnected + DRC-clean is only the connectivity bar; every fast net (TDM to TDM32, USB, Ethernet, radio HS) needs impedance + pairs + length matching before fab -- now done as impedance-width net classes (thin-outer stackup, re-confirm at the fab); diff-pair coupling is a short KiCad GUI finish |
| D37 | **Bodypack = the IEM receiver the performer wears; a second product on the same platform** (2026-09-16, Jacob). Resembles a Shure P10R / Sennheiser EK-class pack: small mono OLED (SPI), clean front face, **nav buttons under a clip-shut battery door**, **volume knob (rotary encoder, digital) + 3.5 mm headphone jack + main antenna on top**. Reuses the platform: the **Si4463 radio module solders straight in** (the `radio_card_m2` bottom-fingers-as-pads plan [[radio-card-m2]]) and **RP2350** runs the codec/UI. **Two radio modules for diversity** (per-radio-in-its-own-task, the [[diversity-rx-no-select-race]] rule) with **two decorrelated antennas**: A on the **top whip/SMA**, B fed from the **headphone-cable ground** via a **bias-tee** (RF choke keeps RF out of the audio amp, coupling cap pulls RF off the jack sleeve to radio B) -- real spatial diversity, and at the 470 band the ~1 m cable is a long-wire branch (lambda/4 ~16 cm). Audio: I2S **DAC + headphone amp**, stereo, jack detect + an IEM-safety limiter. **Power: 2x AA (alkaline OR NiMH)** -> boost to 3V3, **+ dock pogo contacts** for run-from-dock DC + config/UART, **+ a NiMH charge-IC footprint DNP** (reserved, chemistry-safe-gated, populate later -- no rev-A charging risk, no respin). **Chassis:** no off-the-shelf pro bodypack shell exists (all incumbents mold custom), so a **3D-printable prototype I design** (production-minded walls/snap-fit door) -> **custom injection-molded** for production, sized ~P10R class (~63x82x20 mm). Spec only; nothing built yet. | the pack is the platform's radio side in a worn receiver: 2 Si modules for antenna diversity (top whip + headphone-ground), AA + dock, custom enclosure; reuses the Si module + RP2350 |
| D38 | **Bidirectional packs (IEM + mic/instrument at once, like Sennheiser Spectera) are a WMAS/wideband-tier feature -- deferred to the FPGA PHY** (2026-09-16, Jacob). Spectera's bidirectionality is **TDD**: one channel time-sliced into downlink (IEM) + uplink (mic/instrument) slots, so a single pack does both "simultaneously" (sub-ms TDD frame). This maps cleanly onto our design -- the **Si4463 is already a transceiver**, the stream PHY has `into_tx`/`into_rx`, **TDD is already a named concept** (one frequency, alternating slots), and the RF section already has an antenna **TX/RX switch** -- so bidirectionality is **slot allocation, not new radio**. Two tiers: the **narrowband Si4463** could do a FEW bidirectional channels by budgeting the 500 us slots, but the real **Spectera-class bidirectional WMAS is the ECP5/FPGA wideband PHY** (a wide channel with many TDD subchannels), which the platform already reserves as "the wideband version" [[us-wireless-audio-rules]]. **What the PACK needs to become bidirectional:** a mic/instrument/line **input jack + ADC + uplink codec path** (it is IEM-receive-only today; the RP2350 codec already runs both directions and the Si module is a transceiver, so it is add-the-input, plus one more enclosure port). **The rack already fits the base-station/DAD role** -- multiple radios RX the uplinks while TX'ing downlinks, and the network back-card (AES50/Dante/AES67) routes recovered uplink audio to the console. **DECISION: keep the current pack IEM-only for the narrowband product; add the bidirectional input + TDD uplink when the wideband/WMAS FPGA system is built** -- don't complicate the narrowband pack for it. | bidirectional = TDD slot allocation on a transceiver we already use + a pack mic input; a few channels possible on narrowband, but the real Spectera-class bidirectional WMAS is the FPGA wideband PHY -- defer the pack input to that tier |
| D39 | **Rack firmware storage + update architecture, built for an open module ecosystem** (2026-09-16, Jacob). **Storage tiers:** (1) **64 MB QSPI NOR** on the i.MX rack -- code (XIP), the rack app **A/B** (safe-rollback OTA), the official module images, a recovery image, config; always-present, fast, tested. 64 MB covers the essentials with headroom; >64 MB NOR (up to 128 MB/1 Gbit, same SOIC-8 footprint, +$3-6) **[Corrected 2026-10-08: the W25Q512JV (64 MB) has no SOIC-8 package -- WSON-8 8x6, SOIC-16 300 mil or TFBGA-24 only (DigiKey listing); the mainboard takes the WSON-8 8x6 W25Q512JVEIQ, and 64 MB needs 4-byte addressing in the FlexSPI config block.]** is only justified by a strict **no-removable-media touring build**. (2) **[Refined by D45: an INTERNAL microSD socket on uSDHC1 replaces the soldered eMMC -- eMMC priced at $33-40 on 2026-09-17, and nothing required lives on this tier.]** **soldered eMMC (8-32 GB)** on the i.MX **USDHC** -- the open-ended bulk: every firmware version, logs, web-UI assets, and **community/third-party module firmware**; no panel cutout, touring-reliable, effectively unlimited headroom, ~$2-4 (beats a bigger NOR or a removable card for a pro rack). (3) firmware can also arrive over **one USB-C OTG/dual-role port** -- **device** mode for config-from-a-laptop + the i.MX boot-ROM **serial-download (SDP)** bootloader/recovery, **host** mode for a **flash-drive** update -- and optionally a **rear microSD**, so field updates work with **no network**. The OTG port is a USB-C connector + a small **DRP/CC controller (TUSB320, ~$0.50)** for orientation/role detection + a **VBUS load switch** to source 5 V only when hosting; one connector, one cutout, all three jobs. (Host mode adds a USB-MSC host + FAT-reader to the firmware -- modest.) **Update model:** the release unit is ONE **signed bundle** (rack image + every official module firmware + a **manifest**: versions + a compatibility matrix, e.g. "rack X needs AES50 gateware >= Y"); the **web interface** shows the rack + each connected module's current-vs-available version and applies **per-component but only within the manifest's compatibility check** (default = bring-everything-to-this-release atomic update; advanced = targeted, e.g. new gateware without touching the rack). A/B on the rack; the ECP5 keeps a **golden + primary** bitstream; the pack RP2350 is A/B, updated **OTA over the radio** in a maintenance window; the rack orchestrates pushing each module's firmware over its own interface (ECP5 via SPI/JTAG, Dante via its path). **Open / third-party modules:** modules **self-boot from their OWN on-module storage** (the AES50 card's SPI config PROM already does this), so the rack does NOT need a module's firmware to *run* it -- **the ecosystem is not bounded by rack flash**. Anyone implementing the open **MEC1-130 slot contract + the 24AA02 ID-EEPROM format** has a working module; a **module-type-ID registry** (an official range + a community/experimental range, maintained in the repo, USB-VID/PID-style) prevents collisions; third-party firmware updates via **web-UI upload / USB drive / SD / the module's own JTAG-SWD-DFU port**, with compatibility keyed on the **module type ID** so a module that did not exist when the rack shipped needs **no rack-firmware change**. | 64 MB NOR (always-present/fast: code+A/B+official+recovery) + soldered eMMC (bulk: versions/logs/assets/community fw) + USB-drive/SD field path; one signed bundle+manifest applied per-component via the web UI with compatibility guardrails; modules self-boot from their own storage so the open ecosystem is not bounded by rack flash, gated by an ID registry |
| D40 | **The rack CPU is an i.MX RT crossover MCU; the pack stays RP2350** **[Pack half withdrawn by D50 (2026-10-06): the pack moves to an i.MX RT1062; the rack half stands]** (2026-09-16, Jacob -- resolves the H7 / i.MX RT / RP2350 question left open in D14/D17/D24/R20). The rack must run **4 stereo / 8 mono** codec streams + 2-4 Si4463 radios in direct mode + the network/HTTP management UI; the RP2350 does ~2 streams/chip, so the rack is compute-bound. **i.MX RT** wins over the STM32H7 because **FlexIO** is the only non-PIO peripheral that clocks multiple Si4463 direct-mode bitstreams cleanly (the H7 has no PIO/FlexIO equivalent), plus the M7 compute + dual-core split (M7 = hard-real-time audio+radio, M4 = network/HTTP/UI) + hardware GbE. **Prototype on a Teensy 4.1 (i.MX RT1062, 600 MHz M7); target the RT1170 (dual M7@1GHz + M4) for the product** -- the day-1 Teensy codec benchmark (`boards/teensy41`) measures streams-per-M7-core to settle RT1062-vs-RT1170. The whole radio+codec+link stack is verified to compile for the M7 target; only the board HAL + the FlexIO direct port are MCU-specific (`docs/build_guides/teensy_imxrt_bringup.md`). The **pack** keeps the RP2350 (one stream, PIO is ideal). **[Refined 2026-09-17: the LOCKED, verified pin map is `hardware/tools/imxrt1176_pins.py` (every pad checked against the RM mux table + datasheet ball map; JTAG and SAI1 DATA1-3 and FlexSPI1 port A rows read from the register pages the parser dropped). SDRAM OFF (SEMC unpopulated; frees GPIO_EMC_B1 for the FlexIO radio ports + ENET MDC/MDIO). Boot NOR on FlexSPI1 port A CS0 (the fuse default). Bring-up checklist in the file's docstring: BOOT_MODE straps, BOOT_CFG pull-downs, ALT-mode programming, the SAI2/SAI3 frame-offset alignment on slot B. Power per D45a.]** **[Measured 2026-09-17 on a Teensy 4.1 (i.MX RT1062 M7 @ 600 MHz, DWT-timed, 3000 blocks/preset, `arm-dsp` assembly on, self-test matching): per 333 us block on ONE core -- 2 stereo/1 carrier: rack codecs 21 % + framing/FEC/tag/keystream 12 % = 33 %; **4 stereo / 2 carriers: 42 % + 21 % = 63 %**; 4 mono/1 carrier: 21 % + 15 % = 36 %; **8 mono / 2 carriers: 42 % + 27 % = 69 %**; every block decoded. Per stereo sample sb384as_fx encode 1306 / decode 1173 cycles (10 % / 9 %), mono sb192m_fx 655 / 553. So the RT1176 at the DCDC's 600 MHz (D45a) carries either top configuration on one M7 core with a third of it spare, the M4 untouched. `boards/teensy41` codec_bench; repeats cycle-exact across passes.]** **[Verified 2026-09-17: the direct-mode bit port runs on i.MX FlexIO -- Teensy 4.1 loopback (FlexIO1 TX pair -> jumpers -> RX pair) 16,000,576 bits bit-exact at 1.000 Mb/s, 0 errors, no lock loss, one IRQ per 32-bit word, with the transmitter clocked from the DCLK pin as the Si4463 will clock it; a free-running FlexIO transmitter slipped ~1.4 % of bits and is not to be used. `boards/teensy41/src/bin/flexio_loopback.rs`.]**  **[Refined 2026-10-01: part MIMXRT1176DVMAA -> MIMXRT1176AVM8B.** The A silicon is NRND (NXP CIN 202502019I, 2025-03-13: the "RT1170B" revision fixes ERR052351; "no impact on form, fit, function", so the same 289 MAPBGA and ball map; one software-visible change, the boot ROM's HAB API vector table, see NXP AN14716 -- **unverified, read before relying on HAB**). Automotive grade (-40..125 C) rather than commercial (0..95 C), per D24's hot-rack rule: DigiKey had 552 AVM8B at $25.31 on 2026-10-01 against 0 DVMAB (39-week lead time). Automotive and industrial parts run the M7 to 800 MHz, not 1 GHz; the firmware plan runs it at the DCDC's 600 MHz anyway (D45a). The generated board outputs in hardware/mainboard/out/ still name the old part until regenerated.]** | the rack needs FlexIO (multi-radio bitstream) + dual-core compute the H7/RP2350 can't give; prototype on the RT1062 Teensy, ship the RT1170; pack stays RP2350 |
| D41 | **The rack ships in 1-radio/2-pack and 2-radio/4-pack configs; the radio count is AUTODETECTED, never license-gated** (2026-09-16, Jacob). The Si4463 radio modules are pluggable + self-identifying (presence/ID EEPROM, D17/D18/D20), so the rack reads how many radio slots are populated at boot and scales pack/mix capacity to match: 1 radio = 1 carrier = 2 packs/mixes, 2 radios = 4. **Build the firmware to the MAX (2 radios / 4 packs) and scale to what's present** -- static resources sized for max, runtime uses the detected count -- so **one firmware serves both SKUs** (simpler build/QA/sign/stock/update). **Field-upgradeable:** buy the 1-radio unit, later plug in a 2nd radio module and it just works -- 4 packs, no reflash, no service call. **No capacity licensing, ever:** you buy the hardware, you use ALL of it -- artificial gating contradicts the open-source ethos (the whole design is open, so a paywall on capacity is both pointless and against the point). Does NOT conflict with D9: radio PARAMETERS (band/modulation/codec/role) stay build-time constants; the radio COUNT is a hardware-population fact, naturally runtime. | pluggable self-identifying radios -> autodetect the count, one firmware for both SKUs, plug a 2nd radio to double capacity with no reflash; never license-gate -- you own the hardware, you get all of it |
| D42 | **The second-radio upgrade path** (2026-09-16, Jacob, building on D40/D41). The **second-radio field upgrade kit** is the radio card + antenna; both radio sockets are already on every board per D41, so it is plug-in; the IEM 4 rack (2 radios, 4 mixes/4 packs) ships with the second radio factory-fitted. **Antenna mechanics:** **both BNC bulkhead holes are present on every chassis** (supersedes R5's "single-radio build leaves the second hole out"); the unused one ships with a **removable blanking plug/cap**, so a 1-radio unit has no open hole and the upgrade is: pull the plug, fit the kit's bulkhead + radio card. **Antennas are rear by default.** **Separately-sold accessory: a front-panel faceplate with antenna holes** for anyone who wants to relocate the antennas to the front instead of using the rear bulkheads -- this needs **u.FL pigtails long enough to reach either the rear bulkheads or the front faceplate** (route/length the pigtails for the longer front run, or make the faceplate kit include longer pigtails), an open mechanical item for the next chassis rev. | a second-radio field kit or a factory-fitted second radio; both BNC holes on every chassis with a removable plug on the unused one (antennas rear by default); a front-antenna faceplate sold separately, needs long-enough u.FL pigtails (open chassis item) |
| D43 | **Radio count is by ROLE (diversity lives at the receive end)** (2026-09-16, Jacob). **Radio-count rule:** a **transmitter** (mic/instrument bodypack, handheld, plug-on XLR) uses **1 radio** -- you transmit from one antenna, there is no TX diversity. A **receiver** uses **2 radios for antenna diversity**: the **IEM pack** (2 radios, D29) and the **mic/instrument RX rack**. So a 2-radio rack does **4 IEM mixes** (TX downlink, no diversity needed -- the packs do their own RX diversity) **OR 2 mic/instrument channels with diversity** (RX uplink) -- the second radio buys a carrier when transmitting and an antenna when receiving. The half-rack's two radio sockets thus cap it at 2 diversity uplink channels; more channels are the 1U/wideband product. **Add-on modules** work in any host, with no gating (D41): analog input (2x combo -> ADC5120), Ultranet input (2x CS8416 + thru), AES50/AES67 network (ECP5, double-width, D34), Dante network (Ultimo, double-width). The MEC1-130 edge card (D33) puts no connector part on the module side, so the analog/Ultranet BOMs drop ~$2 from the old DIN estimates. | receivers need 2 radios (diversity), transmitters need 1; a 2-radio rack = 4 IEM mixes or 2 diversity mic channels; no capacity gating |
| D44 | **The half-rack chassis dimensions are FROZEN at 200 (W) x 190 (D) x 43 (H) mm** (2026-09-16, Jacob). **Width 200 mm** -- slightly under a full half-rack body (~216 mm = half of 19" less the ears) so a **front antenna bracket** fits beside it within the 9.5" (241 mm) faceplate (~41 mm free), for buyers who don't take the front-antenna faceplate board (D42). **Depth 190 mm** -- market-benchmarked against half-rack IEM/mic gear (Shure PSM900 ~167, Audio-Technica ATW-3000 ~188, Sennheiser G4 ~212; verify the exact spec sheets), landing mid-range and giving the internal depth for longer modules + the radio relocation. **Height 43 mm** (1U less a hair). **Resulting mainboard envelope ~194 (W) x ~170 (D) mm** (after ~2 mm walls, a 3 mm front panel and ~13 mm display/control clearance behind it) -- **+22 mm depth over today's 148 mm** (room for ~72-75 mm modules and spread radios) at **-16 mm width** (from 210). **Consequence:** the current mainboard (210 x 148, `half_rack_main_pcb.py`) must be **re-fit to <=194 wide x ~170 deep at the rack respin** -- this bundles with the module-depth and radio-placement decisions (all deferred to the respin, which waits on the Teensy/i.MX test). `hardware/chassis/half_rack.py` set to the frozen dims; panel-cutout positions re-derive from width and get re-checked at the respin. | freeze the box at 200 x 190 x 43 -- narrow enough for a front antenna bracket, deep enough (market-mid) for longer modules + radio relocation; mainboard re-fits to a ~194 x 170 envelope at the respin |
| D45 | **i.MX rack mainboard implementation choices: on-chip DCDC, internal microSD instead of eMMC, all four TDM lanes wired on both slots, one control SPI per radio** (2026-09-17, Jacob). **(a) Core power = the RT1176's on-chip DCDC** (what the EVK runs on) **[Refined 2026-09-17 from the data sheet (IMXRT1170BAEC 4.2.1): the on-chip DCDC is rated for the M7 up to 600 MHz (VDD_SOC_IN 0.975-1.025 V); the 800 MHz overdrive point needs the DCDC bypassed and an external regulator (NXP's PF5020). 600 MHz is ~4x the codec budget the fixed-point work showed on a 150 MHz RP2350, so the choice stands; a PMIC is the route to 800 MHz if ever needed. **[Corrected 2026-10-09 (D57) from Table 11 of the automotive data sheet IMXRT1170BAEC Rev. 1RC: the 0.975-1.025 V row is the 105-125 C junction range only; with the DCDC enabled the M7 may run overdrive at 800 MHz on VDD_SOC_IN 1.1-1.15 V for Tj <= 105 C (FBB per the FBB_DISABLE fuse), and the DCDC-enabled VDD_SOC_IN limit is 850 mA against the 800 MHz set point's 679 mA maximum (Table 15). So 800 MHz needs no external regulator, only Tj <= 105 C; the lifetime cost of overdrive is in NXP's 'i.MX RT1170 Product Lifetime Usage Estimates', a Secure document (needs an NXP access request), not yet read. Proxy, the public RT1180 note AN13984 Rev. 2.0 (same M7, same 800 MHz overdrive, same voltages; not our chip's official figures): industrial, Tj held at 105 C continuously, 800 MHz at 1.125 V = 26,267 power-on hours, 600 MHz at 1.025 V = 116,486 h (extended industrial at 125 C: 21,278 / 94,360 h); lifetime rises steeply below 105 C. A gigging rack is powered ~1,000-2,000 h a year and its die runs ~60-80 C indoors (~95 C estimated in direct sun, theta-JA 31.6 C/W, 0.4-0.8 W at 800 MHz), so firmware should run 600 MHz up to 4 stereo, switch to 800 MHz only for more mixes, and fall back on the on-die temperature sensor; no lid contact is possible (the SO-DIMM card sits near the bottom of the 1U case, the lid ~a rack unit above), so the heat path is the board's copper plus, if needed, a small stick-on heatsink on the BGA.]** Also from the data sheet: NVCC_SNVS is a 1.8 V-only bank, fed from the SNVS LDO output (VDD_SNVS_ANA); POR_B's pull-up goes to VDD_SNVS_ANA and the reset IC must hold it past the PSWITCH delay + DCDC start; unused ADC/MIPI supply pins take 10k to ground; PSWITCH RC 5-40 ms total.]**: the mainboard carries no analog audio (D16 audit -- converters live on the modules behind their own LDOs) and a mains-fed rack has no deep-sleep case, so an external PMIC's real benefits (switching node away from the BGA, cut-the-SoC-rail standby) buy nothing here while costing $2-4, area and taking over the datasheet's rail sequencing. **(b) Storage = 64 MB QSPI NOR + an INTERNAL push-push microSD socket on uSDHC1 (4-bit), no eMMC.** eMMC quotes on 2026-09-17 were ~$33 (8 GB) to ~$40 (32 GB) vs the $2-4 D39 assumed; nothing *required* lives on the bulk tier (the NOR already holds the rack A/B + official module images + recovery + config, D39), so bulk becomes optional, user-supplied and open-ended: the rack ships with an empty socket, fully functional without a card. Same six pads (GPIO_SD_B1_00-05), one 153-ball BGA fewer to route, and RM Table 10-1 lists uSDHC1 as a primary ROM boot device, so a card doubles as an unbrick path. Internal (behind the lid) keeps the touring build free of an exposed card. **[Refines D39: tier 2 is the microSD, not soldered eMMC; the rest of D39 stands.]** **(c) All four slot lanes (IN0/IN1/OUT0/OUT1, slot.py rev H) are wired on both slots.** **[Layout note 2026-09-19: slot A (west socket J6) takes SAI3+SAI2, slot B (east socket J7) takes SAI1 -- swapped from the first pin map because the SAI3/SAI2 balls sit on the BGA's south-west and SAI1's centrally; connectors and chassis bays unchanged.]** Verified in the RM (p.404, SW_MUX_CTL_PAD_GPIO_DISP_B2_00-02): SAI1 exposes DATA0 plus three shared TX/RX DATA1-3 pads on this package, so slot A gets two lanes each way from SAI1; SAI2/3/4 are single-lane, so slot B is SAI3 (lane 0) + SAI2 (lane 1) with SAI2's RX_BCLK/RX_SYNC pads tied to the same SLOT_B_BCLK/FCLK nets (always a clock slave; TX synchronous with RX on every SAI, so no TX clock pads). Nil BOM; the half rack needs only one lane each way (16 ch/lane at 12.288 MHz, D26, vs <=8 ch, D21), the extra lanes are headroom and a superset of the RP2350 rev A's IN0/IN1 (`HALF_RACK_WIRED`). Firmware caveat: the SAI2 stream has a fixed frame offset to SAI3's that bring-up must align (unverified). **[Refines D21/D23/D26 where they say the half rack wires 1-2 lanes each way.]** **(d) Each radio gets its own control SPI** (LPSPI1 = A on GPIO_AD_28-31, LPSPI2 = B on GPIO_AD_24-27): SPI is only the Si4463 command path (the audio rides the per-radio FlexIO DATA/DCLK), so a shared bus would work, but separate buses cost nothing and keep the two radio tasks fully independent -- the lesson of the pack's diversity receiver (no shared resource between the two radio drivers). Pin map: `hardware/tools/imxrt1176_pins.py`. | on-chip DCDC; NOR + internal microSD (no eMMC, refines D39); all 4 lanes on both slots (refines D21/D23/D26); one LPSPI per radio |
| D46 | **Input modules are 60 x 72 mm (depth 72, was 60)** (2026-09-17, Jacob). The frozen 190 mm box (D44) has the depth, the rev-B mainboard bay is drawn 72 deep, and module depth is an ecosystem-wide constant shared with the 1U (D26/D33 forward/backward compatibility), so it is set now, before any module is manufactured -- the last cheap moment. +20% card area for the FPGA / Dante-class modules; the mainboard's own area shrinks by the 12 mm strip. `slot.py`: CARD_D = 72, NOTCH_D and CARD_FINGERS_Y follow, NOTCH_X0 = 32 (centred in the 194 mm board). **Re-fit status 2026-09-17 evening:** analog_in (0 open, 34 DRC: the 8 pre-existing ADC pad artifacts + silk), analog_out (0 open, 10 silk), ultranet_in (0 open, 10 silk) re-routed on the 72 mm outline; aes50 re-routed with 1 open (+5V) and 7 clearance violations at the 0.5 mm FPGA -- needs another pass; dante_ultimo placeholder not re-run; chassis card guides (70 mm) and the module faceplate tab; the rev-A chassis render still shows 60 mm cards. **[Refines D33 (card size) and the module READMEs' 60 x 60 figures.]** | modules 60 x 72; slot.py updated; four module boards + chassis guides re-fit pending |
| D47 | **Rev B Ethernet stays gigabit (KSZ9031 RGMII on ENET_1G); the Rust MAC driver gets ENET_1G added rather than the board dropping to 10/100** (2026-09-17, Jacob). The question arose because `imxrt-enet` 0.1.0 supports only the 10/100 ENET instance. Read from its source and the RAL (agent report, 2026-09-17): the block is a strict register superset of ENET (same DMA descriptors; adds RCR.RGMII_EN, ECR.SPEED, ECR.TXC_DLY, extra queues), the RAL types it as a separate `enet_1g` module so the driver's `ral::enet` handle can't take it, and the maintainer's own open issue #2 asks for exactly this support. Cost: ~150-250 lines in the crate (generic register access + three config methods, 1-2 days, upstreamable) plus ~200-300 lines of board bring-up (LPCG 113, GPR5 RGMII bits, the 125 MHz root, pads, PHY 1000BASE-T init; 2-4 days on rev B silicon -- the RT1062 has no ENET_1G). The maintainer's only RT1170 example (imxrt-hal PR #146, the EVK's 10/100 port) has unresolved 100 Mbit RX CRC errors, so the ENET PLL/clock work on the 1176 is owed on either path; RMII would only have saved the RGMII part and been Teensy-testable. The control-plane port has no bandwidth need for gigabit; it is kept for headroom and the spec sheet, at that known cost. Competitor-box Ethernet specs were not researched (Jacob: don't bother). | GbE stays; ENET_1G goes on the firmware roadmap as a crate contribution; no bandwidth reason, known cost | **Layout refinement (2026-09-19):** the KSZ9031 sits in the strip beside the RJ45 with its MDI edge facing the jack (four coupled 100-ohm pairs, ~35 mm straight); RGMII runs BGA -> notch corner -> PHY at ~100-145 mm, so the length window is 60-130 mm (verified: the pre-route puts 9 of 12 lines at 96-108 mm; TXD0/TXD3 at ~145 mm are the open item). MDI, USB and RGMII are pre-routed on the outer layers by script before Freerouting (hardware/mainboard/half_rack_main_imx_pcb.py).
| D48 | **The radio-card and module-edge pinouts are the frozen product interfaces; the CPU pin assignment is free per board revision and is chosen by connector side** (2026-09-20, Jacob). Once units ship, tools/radio_slot.py and tools/slot.py (the M.2 radio card contract and the 60 x 72 module edge) never change, so a later FPGA phy or a CPU swap must fit those contracts, never the other way round. On the CPU side the pad for every signal is picked so its BGA ball faces the part it wires to (tools/imxrt1176_pins.py, 2026-09-20 rewrite: radio A on the west/south-west pads incl. LPSPI1's EMC_B2 option and FlexIO1 D23/D31, radio B on the east AD pads with FlexIO2 D30/D31, slot control GPIOs on the pads nearest each socket, ENET MDC/MDIO on AD_16/17, front-panel SPI/I2C on the east options, USB-C control on the north-west corner). Verified: every pad/ALT pair checked against lib/data/rt1170_mux.json by script; the first-cut function-only map had every connector's bundle leaving the BGA from two or three sides, which is what defeated the rev-B route. Firmware impact: pin-mux tables only; radio B uses the FlexIO2 instance. |
| D50 | **The pack CPU moves to an i.MX RT1062, prototyped on a Teensy; D40's "the pack stays RP2350" is withdrawn** (2026-10-06, Jacob). On the bench the RP2350 pack, already run at 200 MHz against its 150 MHz rating, concealed 28 blocks per 10 min under injected bursts of 40 back-to-back corrected-error blocks; at 250 MHz it concealed none. Jacob ruled out an overclocked release ("if pushing past its limits, plan an upgrade"), so the pack gets the rack's CPU family (FlexIO bit port and SAI already proven on the rack Teensy). **Status:** the pack port is written (587a09f: decoder in an interrupt, FlexIO RX, SAI out with the PLL4 trim), with eDMA RX (6bc3937) and a second radio on FlexIO2 (2fe0af0, configs/teensy41_pack_si4463_div.toml). **Verified** on a board only as far as a boot noise test (tag `bench-tested`, 0928186): interrupt-driven RX overran about once every 40 s, which the eDMA RX is meant to fix (**unverified**). The 2xAA battery-life estimates (~9.5-17 h by clock) are **unmeasured**. The bodypack PCB (`hardware/bodypack`) is still the RP2350 first cut and needs redoing for the RT1062. | the RP2350 has no headroom for corrected-error bursts without overclocking; the RT1062 is the rack's family, already proven there |
| D51 | **A diversity pack plays the first good copy of each block, at the same playback time as a single-radio pack plus a fixed 0.1 ms** (2026-10-07, Jacob: diversity should help, not move the timing; the extra 0.1 ms gives both radios a chance to deliver). The receiver keeps the second radio's copy and plays the first copy that passes (992e503); one radio is preferred: its copies are offered first, and only its partial blocks stream (fc3b2ba). Playback holds the fixed air-to-take setpoint plus `DIVERSITY_MARGIN_US` = 100 on a diversity pack (0b426ec). **Verified in the simulator** (after its fixes, cf7068f): every asserted two-radio case (clean, fades, damaged copies) plays at 551-571 us (1st-99th percentile) and conceals 59-77 blocks/min, against one radio's 59 (that 59 is the end of the run, not losses). The case where only the preferred radio loses one period in seven is printed, not asserted: 823 us and 3,508 concealed, against one radio's 6,765. **Bench: unverified.** **[Refined 2026-10-10: "first good copy" became pairing.** When two copies differ the receiver now decodes and tag-checks both, every time, and plays the one whose decoding sits closest to both received copies, whole (`osrf_audio::check_pair`). True combining (erasure-decoding the bits the copies disagree on: 1 block lost in 4,000 against selection's 24 at a bit error rate of 1 %, standard mode) is parked on branch `combining-d1`. Pairing loses the same blocks as selection in the BCH modes and conceals fewer groups in the detect-only ones. Its cost: a tag per copy whose tagged bits differ (the period's one-time tag key is made once and reused, 2026-10-11) and comparisons; a copy whose codewords match the other's is not decoded again; the scores are counted only where the copies differ (a test holds the shortcuts to the full decision on >2 000 differing pairs per mode). Host simulation, 2026-10-11, the pairing's costs **estimated** from the Pico 2 cycle counts: a 300-period burst on one radio costs the RP2350 101 DAC concealments against one radio's 59, the RT1062 (the RP2350's costs scaled by clock, **unmeasured**) 59 at 600 MHz, with its timing (`sim_pack::pack_runtime_two_branches_paired_cost`). Measure the RT1062's costs on a Teensy.] **[Refined 2026-10-18 by D67: "plays one whole copy" now covers the audio heard. A block the DAC has started from one radio's streamed groups is never finished from the other radio's copy.]** | diversity must not cost latency or move the timing |
| D52 | **One radio card covers 470-608 MHz with switched receive sub-bands behind an LNA** (2026-10-07, Jacob). **[Blocked above 525 MHz by R26: the Si4463 cannot tune band B (538-608).]** Jacob wants one card for the whole range, as the A-T ATW-R3250 DF2 (470-608), Shure ADXR A (470-636) and Sennheiser Spectera (470-608) offer. A single SAW filter cannot cover 470-608, and a tracking filter is more work, so he chose switched sub-bands. The filters' loss then made him add an LNA ahead of them. Receive chain: GRF2243 LNA (bypass when LNA_EN is low, for strong signals; 3.9 k bias resistor = the datasheet's 10 mA point at 3.3 V) -> AS179-92LF -> band A (470-540) or band B (538-608) 3-pole coupled-resonator bandpass -> AS179-92LF -> DC block -> the AN643 balun, replacing the fixed high-pass. A PCA9536 I2C expander (0x41, beside the ID EEPROM) drives SEL_A, SEL_B and LNA_EN, so the castellation pinout is unchanged; power-up default is band A with the LNA bypassed (`hardware/rf/rx_subband.py`, `hardware/radio_module`, fc89887/471d5d2). **Simulated** with inductor Q 50: in-band loss 2.3-2.9 dB (A) and 2.5-3.6 dB (B); A rejects 15-16 dB at 608-617 MHz, B 29-36 dB at 450-470 MHz; front-end noise figure ~1 dB from **assumed** LNA figures (Guerrilla publishes nothing for this band). **Unverified/open:** the LNA's 470-608 MHz match (not published; the positions are fitted as DC blocks with the shunt parts not fitted, to tune on a VNA or from Guerrilla's custom tune); its bias at the module's 3.0 V; the LNA and filter outputs run on B.Cu over the +3V0 plane; no firmware sets the band or the bypass yet. | one card for the full range; the filter loss would cost 2-3 dB of sensitivity without the LNA |
| D53 | **The Si module grows to 22 x 34 mm, with its ground castellations in the corners, six bottom ground pads, and the host's ground pour allowed under it** (2026-10-07/08, Jacob). The receive front end (D52) needed ~29 parts the 22 x 31 board had no room for; Jacob chose growing the board 3 mm over 0201 parts and 2-pole filters. Every part moved 3 mm down, and the host castellation row is unchanged. On the 2242 carrier the module's ground edge faces the stand-off notch, so the seven ground castellations moved from the middle of that edge to the corners (4 + 3). The module sits 0.9 mm above the fingers (top edge y 3.1, 0.1 mm clear of the 3 mm screw-head zone KiCad's M.2 footprint reserves). Six 1 mm exposed ground pads on the module's bottom (LGA style; hidden joints, paste and reflow) hold it across the middle and ground it to the host. The landing keeps the host's signal traces out from under the module but allows its ground pour and vias (the module's vias are tented); the carrier drops a via in each bottom pad (to be filled and capped at the fab). **Verified (KiCad DRC):** the module routes at 0 errors / 0 unconnected; the carrier has 0 errors, and its 5 unconnected items are the known ground-pour sliver at the notch. **Unverified:** a real screw head against the module edge. | room for D52 without fine-pitch parts; the 2242 carrier still fits |
| D54 | **Pack layout: the two radios at the top, one in each corner, antennas pointing up, with the headphone stage and the volume control between them** (2026-10-08, Jacob). It applies to the bodypack PCB and to the perfboard prototype. The bodypack (still the RP2350 first cut, D50) is re-placed so: radios on the bottom side in the top corners, jack, DAC/headphone stage, bias-tee and UI link between them, MCU below, power and USB along the bottom; **KiCad DRC is clean at every severity** (9b2d98a). | diversity wants the antennas apart at the top; the controls sit between them, as on commercial packs |
| D55 | **Bench prototypes are perfboards planned in KiCad** (2026-10-08, Jacob). `hardware/proto` draws the pack (Teensy, two radios, headphone amp board, jack, right-angle pot, 2xAA board) and the rack (Teensy, radio, HiFiBerry ADC) from plug-in modules, places them on a 9 x 15 cm perfboard (pack per D54), and plans the wiring: bare solder-side wire hole to hole where it fits, insulated top-side jumpers for the rest. The bench radios are **Ashining AS10-M4463D-SMA** Si4463 modules: 6 pins down each long side, an SMA jack on the top end, and a 30 MHz crystal (not a TCXO). The proto part follows the datasheet's pin table; its two rows are 13.5 mm apart, off the 0.1 in grid, and are modelled 12.7 mm apart. The proto's headphone stage is the **Adafruit TLV320DAC3100** board (2026-10-08, Jacob; 33.7 x 25.4 mm with its own jack; I2C 0x18): it needs a firmware codec driver (the firmware drives the SGTL5000 today). For the bodypack itself the PCM5102A on the RP2350 first cut is a line-level DAC, not a headphone amp; a chip-down headphone stage (e.g. TI TPA6130A2: 9 uVrms output noise A-weighted, I2C analog volume, 2 x 2 mm) is a candidate for the RT1062 redo, undecided. Power (2026-10-08, Jacob): a Pololu U1V11F5 5 V boost from 2xAA into the Teensy's VIN (the Teensy 4.1 is not meant to take power on its 3.3 V pin, PJRC), and the volume knob is the power switch: a pot whose switch opens when it clicks off at the bottom, wired to the boost's SHDN (switch to the battery, 10k to ground), so off is the boost's <100 uA shutdown; the custom RT1062 pack uses a 3.3 V boost with an enable pin the same way. **Open:** the pot input in firmware, and the HiFiBerry's I2S clock direction (it makes its own clocks, while the rack firmware drives SAI1 as master). | plan the wiring before soldering; KiCad moves and re-plans in seconds |
| D56 | **PROVISIONAL: the product radio moves from the Si4463 to the Silicon Labs EFR32FG23; the Si4463 stays for the first prototype** (2026-10-08, Jacob: "a temporary decision", pending the bench test below). Reason: R26, the Si4463 cannot tune 525-850 MHz. **Verified from documents:** the FG23's synthesizer covers 110-970 MHz except 727-742 (datasheet Rev 1.4, Table 4.30), so all of 470-608. RAIL, Silicon Labs' C radio library, offers synchronous direct mode (data in, data out and data clock on pins, TX and RX) only on Series 2 configs 3 and 8, which are the FG23 and FG28 (`rail_features.h`, device headers, gecko_sdk 4.4). RX current is 3.7-5.1 mA against the Si4463's 10-13 mA, and TX at +20 dBm is 85.5 mA against 85 mA. Blocking is 82.6/89.0/94.9 dB at +-1/2/10 MHz (470 MHz band table), against the Si4463's 79 dB at 1 MHz. Price: $5.17 each in trays of ~2,500 for EFR32FG23B020F512IM48 (rev C), none in stock at DigiKey on 2026-10-08 (rev B: 2,446 on DigiKey's marketplace at $4.26). The FG28 adds a 2.4 GHz BLE radio for ~$12 a chip, but one radio path is active at a time and RAIL warns direct mode is not multiprotocol-safe, so it is not the BLE pairing answer. No pre-certified module covers our band: Silicon Labs' FGM230S is 868/915 MHz and uncertified, and a TV-band device is certified whole anyway (D32), so we keep our own module. No Rust exists for FG23/FG28 (`silabs-metapac` stops at FG25): the module carries a small C firmware on RAIL (radio setup, direct mode, channel/power/RSSI commands over SPI), and the host's Rust driver speaks that protocol. In direct mode the demodulator drives the pins without the M33 in the path, so the CPU adds no buffering; the demodulator's own delay (a few symbols, maybe more with the Viterbi demodulator) is **unmeasured**. **Link modes, run through Silicon Labs' radio calculator headless** (gecko_sdk 4.4 `efr32_multiphy_configurator`, xG23 "ocelot", 39 MHz crystal, at 500 and 600 MHz): 4-GFSK 1 Mb/s (h 0.25-0.33) calculates clean, Carson bandwidth 0.875-1.0 MHz; 2-GFSK 1 Mb/s at +-250 kHz calculates clean, Carson 1.5 MHz, required RX bandwidth 1.1 MHz; 4-GFSK 2 Mb/s (inner +-100-125 kHz) calculates clean, Carson 1.6-1.75 MHz; 2-GFSK 2 Mb/s is refused below +-400 kHz deviation ("Modulation indices less than 0.4 not supported for 2FSK on this part") and calculates at +-450-500 kHz (2.9-3.0 MHz Carson, 2.2 MHz RX bandwidth, an ADC-bandwidth warning that Silicon Labs' own stock 2 Mbps PHY also carries). **Open conflict:** the datasheet caps deviation at 308 kHz below 557 MHz and 463 kHz from 557 to 727, while the calculator reports 508.6 kHz actual deviation at 500 MHz without a warning; until a board settles it, 2-GFSK 2 Mb/s counts as possible only above 557 MHz. **Ranking (estimates):** sensitivity scaled by data rate from the FG23's two datasheet points (-98.6 dBm at 400 kb/s 4-GFSK, -96.9 dBm at 2 Mb/s 2-GFSK) against the Si4463 datasheet's -88/-89 dBm at 1 Mb/s 4-GFSK; WMAS fit judged by Carson against 3 audio channels per MHz, stereo counted as two: (1) **4-GFSK 1 Mb/s, the default:** 2 stereo or 4 mono; fits (0.875-1.0 of 1.33 MHz); ~-94.6 dBm, ~6 dB over the Si4463, ~2x open-air range. (2) **2-GFSK 1 Mb/s, the range option:** 2 stereo or 4 mono; borderline (Carson 1.5, RX 1.1 of 1.33 MHz); ~-100 dBm, ~11 dB, ~3.5x. (3) **4-GFSK 2 Mb/s, the 4-stereo carrier:** 4 stereo or 8 mono; fits (1.6-1.75 of 2.67 MHz); ~-91.6 dBm, ~3 dB, ~1.4x. (4) **2-GFSK 2 Mb/s, only above 557 MHz unless the conflict resolves:** 4 stereo or 8 mono; borderline (Carson 2.9-3.0, RX 2.2 of 2.67 MHz); -96.9 dBm (datasheet, 915 MHz), ~8 dB, ~2.5x. Our Si4463 bench knees came out 10-13 dB under its datasheet; expect the FG23 to lose some on the bench too, so these are for comparison. 8 stereo from a two-radio rack also needs a CPU decision: the RT1176 here runs at 600 MHz (D45), where 4 stereo cost 63 % of the M7 for the codec alone (Teensy bench 2026-09-17), so 8 would be ~126 %. The pack decodes only its own mix (`core/audio`), so a 4-stereo carrier doubles only its radio-side work (2 Mb/s per radio; FlexIO is verified to 1 Mb/s only). **Host contract unchanged:** the FG23 module keeps the 13 host nets of `si_module.py`/`radio_slot.py`: the control SPI and nCS0 carry our command protocol, nIRQ is an FG23 GPIO, SDN holds the FG23 in reset (active high, pulled up on the module, so it stays off until the host speaks), RD_DATA/RD_DIR/RD_DCLK run through the existing direction buffer to the FG23's direct-mode DIN, DOUT and DCLK, and the ID EEPROM tells the host which radio it is. Programming: SWD on two castellations for the factory (D59), field updates through a bootloader over the same SPI, forced by the nBOOT line (D58). The band select and LNA bypass of D52 can move from the PCA9536 to FG23 GPIOs. The pin notes that name Si4463 GPIOs need rewording. **Over the air with the Si4463:** only in 4-GFSK 1 Mb/s below 525 MHz, and only if every setting matches (symbol rate from a 30 vs a 39 MHz crystal, deviation, Gaussian BT, the 4-FSK symbol map, preamble and sync); **unverified**. **Test:** two xG28 Explorer Kits (xG28-EK2705A, EFR32ZG28, 868/915 MHz plus 2.4 GHz, $34 each, on-board J-Link, 20-pin 0.1 in header; chip antenna, no SMA, so over-the-air only). Their user guide (UG559) quotes current for proprietary sub-GHz at 915 MHz, 2 Mbit/s 2-GFSK. Measure all four modes: whether Silicon Labs' tool builds them, synchronous direct mode streaming bit-exact into the Teensy's FlexIO at 1 and 2 Mb/s, packet errors against distance, and occupied bandwidth on an SDR at <= +-308 kHz deviation as well as the datasheet's +-500 kHz. In-band follow-up: FG23-RB4265B (433 MHz +10 dBm radio board, $56) on a Pro Kit mainboard ($152.98), two of each. | the Si4463 cannot reach the top of the band (R26); the FG23 covers all of it with better sensitivity and lower RX current, keeps the direct-mode architecture and the host contract |
| D57 | **The rack CPU stays the i.MX RT1176 (industrial MIMXRT1176AVM8B); the product is sold as 4-stereo capable, firmware may allow up to 6 stereo on two radios** (2026-10-09, Jacob). Measured: 4 stereo encode = ~63 % of the M7 at 600 MHz (Teensy bench 2026-09-17), so 8 stereo (~126 % at 600, ~95 % at the 800 MHz industrial ceiling) does not fit on the M7 alone; 6 stereo (~95 % at 600) is a firmware stretch goal, not a promise. At 800 MHz (on-chip DCDC, Tj <= 105 C, see the D45 correction) 8 stereo is ~95 % of the M7, so 8 needs the M4 to take one or two encodes; running one or two stereo encodes on the 400 MHz Cortex-M4 is to be tested, not required. Alternatives surveyed the same day and set aside: i.MX 93 (2x A55 1.7 GHz, FlexIO, SAI, 2x GbE; LPDDR4 so a SoM; thin Rust), RT1180 (same 800 MHz M7, easiest port: `imxrt-ral` covers it), STM32N6 (best Rust, no FlexIO/PIO), TI AM243x (no audio serial, no Rust), i.MX 8M Plus (no FlexIO), ESP32-P4 (slower, 100 Mbit), CPU + FPGA (no cost saving at DigiKey prices: iCE40UP5K $11, ECP5-25 $22; codec in HDL is a project). | the RT1176 covers the 4-stereo product with headroom; 8 stereo would need a different CPU or an FPGA and is not a product requirement |
| D58 | **The radio module edge gains nBOOT, a boot-select line, so a host can always reflash the FG23** (2026-10-10, Jacob). The FG23 runs its own firmware (D56): SWD for the factory (on castellations since D59), Silicon Labs' Gecko Bootloader over the control SPI in the field. Without a boot-select line a host could not force the bootloader once the firmware itself is broken. nBOOT is castellation 9 (after SDN; the host edge is now 16 pads, the ground edge 17-23), active low, 100k pull-up on the module, buffered (74LVC1G34, 3.0 V) to FG23 PC05, the bootloader's GPIO activation pin: the host holds it low while SDN releases the radio. Because only the module leaving reset reads it, one host line serves several modules: the rack uses GPIO_LPSR_04 (RADIO_nBOOT, SO-DIMM pin 141, a VisionSOM pin whose pad was unused, 3.3 V LPSR bank, not a boot strap) for both slots; the M.2 carrier puts it on finger 37 (a standard key-B card's PETp1, between SDN 38 and RD_DIR 35); the bodypack uses RP2350 GPIO15; the radio bench board brings it to header pin 23 with a BOOT button. The Si4463 module leaves it unconnected. **Checked in the Gecko SDK source (gsdk 4.4, 2026-10-10):** Silicon Labs' production "Bootloader - NCP EZSP SPI" (`bootloader-spi-ezsp`, Series 2) uses exactly this: 4-wire SPI on USART0 routed through the Series 2 pin router (so PC00-PC03 work), plus nHOST_INT out (our nIRQ, PC04) and nWAKE in (our nBOOT, PC05), and its activation check (`bootloader_ezsp_gpio_activation`) reads nWAKE at reset, active low, internal pull-up. The image goes as GBL in XMODEM blocks inside EZSP-SPI frames (AN711). **Open:** nothing built or run yet: the bootloader build, the radio firmware, and the host side (EZSP-SPI + XMODEM + GBL in Rust on the RT1176 and the pack). A shared nBOOT also toggles the other radio's PC05 during a handshake, so the radio firmware must ignore that pin. (OpenStageRF-Hardware 09ad5c5.) | a broken radio firmware must not need a debug probe to recover, in the rack or the bodypack |
| D59 | **The radio module has no programming connector: SWD is on two ground-edge castellations** (2026-10-10, Jacob: the Tag-Connect TC2030 footprint, 7.05 x 4.05 mm with three alignment holes, was too big for the module). A blank FG23 needs SWD once (there is no ROM serial bootloader; the SPI bootloader of D58 is itself loaded over SWD), so SWCLK/SWDIO (PA01/PA02, 100R in series at the chip) take castellations 19/20, the inner pair of the left corner group on the RF-side edge; 5 grounds remain there. The host edge had no room (18 pads need 22.5 mm). Hosts: the M.2 carrier on fingers 68/66 (a standard key-B host's SUSCLK and SIM-detect lines; the resistors limit what a standard host could drive in), so the radio bench board (header pins 22/24, +3V3 on pin 3 as VTref) is the programming fixture; the bodypack wires each module's SWD to its CPU (Jacob: soldered pack radios must not be a pain to first-flash), so the pack flashes blank radios itself by bit-banging SWD (GPIO23/24 radio A, GPIO25/26 radio B on the draft's RP2350; the pack is moving to the RT1062, which does the same on four GPIOs or FlexIO), with test pads TP10-TP15 as the fallback; the rack mainboard leaves them unconnected (only two spare 3.3 V CPU pads; rack radios sit on carriers and are first-flashed on the radio bench board; field updates go over SPI). Reset is SDN; SWO is not brought out. **Layout note in the design package:** the SWD traces leave the module on its RF edge: short, inner layer or edge, away from the matches, the harmonic filter and the u.FL, guarded by ground; the radio firmware must keep PA01/PA02 as the debug port. **Open:** a 3.3 V probe on 3.0 V pins is at the FG23's absolute maximum (IOVDD + 0.3 V); the designer to confirm the resistors are enough or add a level shifter / 3.0 V reference. (OpenStageRF-Hardware.) | no connector on the module, and the bench board doubles as the programming fixture |
| D60 | **Two-way packs (the OFDM 1U) set themselves up: "listen, claim, keep" uplink slots, nothing slot-like ever sent by the base, configuration split by what may go over the air** (2026-10-11, Jacob: intuitive, configurable from the rack's web interface or our software, must work without a dock). **Slots:** a pack locks to the downlink, listens ~0.5 s, takes its remembered or preferred slot if free (else a random free one) after a random wait, keeps it by transmitting every cycle (muted or not) and releases it by going silent; it finds a collision by skipping its own slot now and then early on, and exactly one of two colliding packs leaves. The base never transmits an assignment, a slot roster, a per-slot receipt or a busy/free map; collisions show on the rack's screen. Estimates (arithmetic, not simulated): 64 packs powered on together seated in ~2-3 s with 96 slots, ~1 s on later starts. **Configuration:** over the air, by pack ID: name, gain, limiter, EQ, headphone limit, the mix number (while every mix is spread over the whole burst), and "uplink off"; on the pack (Talk-enable button/menu) or a wired dock: "uplink on" and the slot preference; mic routing is drag-and-drop in the rack (by the pack ID in each uplink), never sent to the pack. **Pairing:** the base opens a pairing window from software, the operator holds the pack's pair button, the exchange runs over the main radio and carries only the key and channel (or a one-way IR blast, or a wired dock). The main-radio exchange is in-band (same carrier, frames, modulation and codeword as the audio). New packs start listen-only. **Control:** the rack's web interface and a desktop app on the one control API (D13/D31). **Not done:** no BLE or other 2.4 GHz control radio in the packs; a dock is optional, wired, a separate box, writing what the bay or operator chose. **Capacity, not slots, limits 64 packs:** the first OFDM sketch (16-QAM r1/2, a training symbol per 2-symbol burst) gave only ~6-12 mic-grade uplinks per 6 MHz carrier, but that sketch is conservative: a 6 MHz carrier carries ~8 Mb/s at 16-QAM r1/2 and ~18 Mb/s at 64-QAM r3/4, both directions shared, and 32 in + 32 out at ~192/384 kb/s needs ~18 Mb/s -- one carrier at the edge, two comfortably (as Spectera runs two; Spectera trades codec (PCM, SeDAC, Opus) against latency per link mode). Worked through in `docs/research/ofdm_1u_capacity.md` (2026-10-11, calculated, not measured): one carrier cannot carry 32 stereo + 32 mono at the target rates, two can ("Density": 48 stereo + 32 mics on two carriers, ~2.6/3.0 ms; "Performance": 36 + 16 at ~1.75/2.0 ms); mic count is limited by uplink burst size, not total Mb/s; the binding emission limit is the PA (~10 dB backoff, ~2-2.5 W saturated rack PA for 250 mW mean), not the guard sub-carriers; two carriers need at least one TV channel between them. Two new uplink ideas there: N=128 uplink symbols, pilots inside the first uplink symbol. **Unverified:** packs that cannot hear each other, whether the early skip-listen is audible, the energy threshold. | packs choosing their own slots is an old scheme (reservation ALOHA 1973, DECT 1992) and needs no assignment traffic from the base |
| D61 | **The radio keeps its own reference; the rack follows a console clock by trimming the radio's symbol rate, never its carrier** (2026-10-11, Jacob asked; refines D12 and §3.9). The radio's reference also sets the carrier, and the carrier must stay within 0.005 % (47 CFR 74.861(e)(4); 15.236, over -20..+50 C: 50 ppm, read from the eCFR) and within the pack's ~±15 kHz error-free acquisition (~25 ppm at 600 MHz, disclosure 03) -- a console clock tens of ppm off would break both, and a PLL-synthesised reference adds phase noise. So: **internal clock** as now (the rack's audio PLL steered to the radio's bit clock); **console clock**: the audio runs on the console and the rack steers the radio's symbol rate instead -- Si4463 `MODEM_DATA_RATE` = symbol rate x TXOSR, ~0.2 ppm a count at 495 ksym/s x 10; the FG23's fractional TX rate through RAIL -- with a slow loop on the TX backlog; the packs follow as before; **fallback** if a radio cannot change its rate smoothly while transmitting: a rate converter on the rack's mix outputs only (8 channels; `rate.rs` already exists). **Hardware:** no reference-clock pin on the module or carrier; **the FG23 module uses a 39 MHz TCXO** (decided 2026-10-11, Jacob: ECS-TXO-20CSMV4-390-CN-TR, +-1.5 ppm over -40..+85 C, 2.0 mA, into HFXTAL_I through a DC block, HFXO in external-clock mode; hardware 52f45d5; cost ~2 mA per radio, ~4 mA on a two-radio pack; the FG23's HFXTAL_I spec for that mode and the ECS land pattern are left to the designer to confirm, the datasheet being unreadable to us). **Si4463 measured 2026-10-11** (Teensy rack, `OSRF_RACK_RATE_TRIM_TEST`, `Phy::trim_symbol_rate`; Pico 2 pack 536fc5f, antennas ~1 ft apart): the chip takes `MODEM_DATA_RATE` writes during continuous direct TX. A ramp of one count a second to +-50 counts (~+-10 ppm), two cycles over 6.5 min: 1 missed block (one stats interval, cause not found), no concealment or resync, the pack's trim following over ~21 ppm and air-to-take swinging 442-507 us (mean per second) as its loop lagged. Steps of 25 counts (~5 ppm) every 10 s, ~200 s: no misses, no late blocks, no concealment or resync, air-to-take 426-543 us (extremes). Open-loop only: the closed loop on a console clock is not built. **Unverified, bench owed:** the same on the FG23 (xG28 kit, R28 (4)). Sources: `docs/research/radio_reference_clock.md` | D12's goal (no sample-rate conversion in the normal path) holds without letting the console move the carrier |
| D62 | **Air format 3: link profiles by 16-bit id in the beacon, a 2-bit generation in every block, radio profiles never on air** (2026-10-14, Jacob: "lots of room for codec and radio profiles"; a small beacon id with the table in firmware; gaps at a switch are acceptable; no pack uplink). A link profile (link mode on a layout) has a stable 16-bit id (family = mode, variant = layout) in a table both ends hold; the beacon names the profile in force and, while a switch is announced, the next; each block descriptor carries only the profile's 2-bit generation (format 2's 2-bit mode + 2-bit layout fields: 2 bits fewer). The rack announces, holds 0.5 s locally (nothing about when goes on air) and switches at a period; packs switch on the first authenticated blocks of the new generation (1.0 ms in the host sim). An id a pack lacks mutes it and is reported as unsupported. Radio profiles (modulation, rate, framing) are operator-chosen at the rack and never named on air; a pack that loses the rack scans its own list and stays on a profile only on a verified beacon. Beacon 112 -> 144 bits, keying mean 81.8 -> 92.3 ms in the sim. Rack and packs update together (`BEACON_VERSION` 3). Refines §4.3a and §4.6's descriptor and beacon fields; details, numbers and the bench plan in `docs/link/mode_profile_id.md` (MP1-MP9). | A wider id in every block does not fit `standard` (1 spare bit per block); the beacon already carries the key and salt a pack needs before it can decode, so it carries the profile too |
| D63 | **`standard` runs `sb372hf_a`; `clear` (`sb372hf_c`) is a new link mode for good signal; a codec change takes a new link-profile family** (2026-10-15, Jacob, after a blind listen: all four candidates good, `sb372hf_c` slightly better, `_a`/`_b` hard to tell apart; `_a` the default for robustness). Both drop the 18-24 kHz bands (0 bits; the filter tree is the low-pass, -3 dB near 17.2 kHz) and move those 4 bits a group below 18 kHz, at the same 31 bits, resync field and 978 kb/s. `clear` protects 15 bits a group under the same BCH (7, 2) instead of 14: ~12 % more concealed groups at BER 3e-3 (lab). `standard` keeps local id 0 and takes family 5 (profiles `0x0500`-`0x0503`); family 0 (`sb372rs_m168`) is retired; `clear` is id 4, family 4 (`0x0400`-`0x0403`). Old and new images mute on each other's beacon (unsupported profile) instead of decoding the other codec. `clear` is operator-chosen only (no uplink). Mono unchanged. Details: `docs/codec/hf_realloc.md`, `docs/link/mode_profile_id.md` MP10. | Keeping `standard`'s id with the new codec: old and new `standard` build the same block plan, so a mixed rack/pack pair would pass every block and play garbage; `sb372hf_c` as the default: its longer protected codeword conceals more under errors |
| D64 | **A channel whose span plus guard holds a line of our own hardware marked `exclude` is left out of the channel-plan groups by default; `flag` keeps it and marks it in the documentation tables, `off` ignores the line, as configured per clock and per measured line** (2026-10-18, Jacob approved; `docs/rf/channel_plan.md` §6.2). The span is the carrier's widest known span (-40 dB width where known), the guard `Guards::forbidden` (100 kHz); the check is `region::place`'s last rule, so the groups, the per-N table and the compact windows never offer such a centre. `exclude` is every clock that reaches a pin or trace and runs in the rig's images (audio BCLK/MCLK, crystals, USB, QSPI); `flag` is clocks with no evidence that they radiate; `off` is lines no plan can avoid or that only burst. Measured lines are bench-marked rows in `channel_plans/spurs/<platform>.csv`, never thresholded from a scan by the tool. The firmware tables carry no flags. | A group is a promise that its channels can be used; a channel with our own BCLK line inside the receiver bandwidth is bad at every venue and the operator cannot see why. The cost is moderate: the bench Teensy set keeps 4 `G` groups of 5 for the 1.3 MHz carrier, and the old G1 lost 4 of 6 channels to its own BCLK (§6.7) |
| D65 | **One hardware set per firmware image: `teensy_bench`, `pico2_bench` or `product`; mixed rigs are planned by the coordinator, not baked into any image** (2026-10-18, Jacob approved; `docs/rf/channel_plan.md` §6.3). A set is one rig's platforms (rack, packs, radio module) and the carrier profiles its radios run; `channel_plans/<set>/<region>/` holds its tables, and `osrf-chanplan-tables` compiles one set by a `hw-<set>` feature (two in one build is a build error; `all-sets` is host only). `profiles/teensy41_audio_app` carries `teensy_bench`, `profiles/pico2_audio_app` `pico2_bench`; `product` has no image yet. A Teensy rack with a Pico 2 pack, or the product rack with a bench pack, is planned from a platform list (`cargo chanplan spurs <platforms>`, a venue file's `hardware = ...`). Consistent with D9 (the set follows the build, not the operator). | Each image's tables avoid the lines of the hardware it actually runs with and stay small (about 3-6 kB, against about 23 kB for every table in every image); covering every mixed rig in every image would multiply the tables for rigs few people build |
| D66 | **Coordination software: the TypeScript and Python ports of `core/chanplan` (`ports/`), held to the Rust crate by its generated golden vectors, now; the coordination app moves to the Rust engine compiled to WebAssembly when it is built** (2026-10-18, Jacob approved; `docs/rf/channel_plan.md` §6.9, `ports/README.md`). The Rust crate is the reference: a port that disagrees with a vector is wrong, and every engine change regenerates the vectors (`cargo chanplan vectors`) and passes `ports/check.sh`. The ports cover the spur model, the built-in platforms and sets and the measured-line parser (D64, D65). Refines the 2026-10-15 "the coordination engine may be any language" (`docs/rf/channel_plan.md` §0, `docs/coordination/PLAN.md` FC3/FC8) and D31's own-software track. | The model is integer arithmetic the vectors cover to the hertz at every edge, so the ports give the firmware tables' answers today with no build toolchain in the scripts and notebooks; WebAssembly makes the app identical by construction and removes the porting work once there is an app to carry it |
| D67 | **Play-before-verify streaming never switches radios inside a block (PBV option R1).** Once any group of a block streamed before its take (D49) has been written to the DAC, the rest of that block is never written from the other radio's copy. If the take plays the other copy and the redo (or cascade) differs from what streamed, that copy is still decoded, for the decoder's state only, and the rest of the block gets the output concealment (`conceal_rest`). A block the DAC has not reached still plays whole from the chosen copy; same-copy redos are unchanged. The streamed groups of one block also all come from one radio: a block keeps streaming from the copies of the radio it began with, and goes on from the other radio's copy only where that copy's decode calls for the groups already streamed are the same (then the block heard is that copy's whole decode); otherwise its stream stops and the take finishes it. **Cost, host simulation only (2026-10-18):** over a two-radio burst sweep (A damaging 300 periods a second, damage phases 0-9, B 0 or 40 us behind, 20 runs of 60 s) 297 failed takes and 1,353 concealed periods against 217 and 1,279 before R1; `sim_pack::pack_runtime_two_branches` now fails its bound on "A damages 300 periods once a second, B level" (19 failed takes against the bound of 10; 7 before R1; DAC concealments 76 against 65). Streaming such a block again from the new radio's first group was tried and cost more (443 failed takes, 1,472 concealed, same sweep). **Traced (same sweep):** every take whose outcome differs from before R1 is in the first second (periods under 3000), all from the stream stopping at a radio switch (1-13 stops a run, none after 1 s; the part-written conceal never fired). The pack's output is held (silent) until 4.0 s in every run, and the DAC concealments after the output comes on are 58 a run before and with R1 alike: the cost is inside the start-up hold, inaudible in the simulation. Not streaming at all while the output is held, on a two-radio pack, broke the start-up (58,089 failed takes over the sweep). No fix within R1 found. **Jacob, 2026-10-18: "R1 do option 1 for now. Document option 2 as a possible future option."** Option 1 (done): `sim_pack::pack_runtime_two_branches` counts failed takes and DAC concealments from the output coming on (bounds unchanged: 10 failed takes, one radio's concealments + 25), with a start-up check apart (output on by 4.5 s; at most 60 failed takes in the hold, the sweep's most of 45 plus a third); `pack_runtime_two_branches_burst_sweep` (ignored by default) reprints the sweep. Option 2 (possible future option, not built): while the output is still held silent, a block's stream may go on from the other radio's copy mid-block (nothing spliced is heard: the held output writes zeros), which would remove the start-up difference (sim, inferred). Built on branch `pbv-r1` (`DacLink::push_groups_from`, `RxAudio::after_take`, `stream_bits` in `runtime/audio/src/lib.rs`); counted as `STREAM_OTHER_COPY_HELD` and `STREAM_OTHER_COPY_STOPPED`, in the Teensy pack's 20 s diversity line. Host tests `sim_pack::pbv_r1_part_written_redo_not_spliced` and `pbv_r1_other_copy_in_simulation`. The old splice (R2) is removed and is not to be built. **Refines D51 and D49 (§4.6b); supersedes nothing.** **Bench: unverified.** | the pack plays one whole copy of each block and never splices two radios' copies into the audio heard (D51) |

| D68 | **Bench UI panels use the existing smart-panel I2C contract, with local SPI between the Pico and its display** (2026-10-21). **Refined by Jacob: the Pico owns UI/navigation/drafts/rendering; the host sends typed observed state/changed readings and validates explicit commands.** Semantic protocol v2 caches bounded configuration and sends meter deltas; **physical commit gestures refined by the D72 live adapter**; typed requests retain host validation/readback, with session/generation/sequence/freshness checks and observed readback. The original v1 text-page/input transport remains for bench migration. **Bench updater refinement:** initial USB installs a resident loader; later explicit rack maintenance images relay UI-only packages over the same four wires, with SHA-256/staging/interrupted-copy recovery. RP2350 bench transfers have passed; broader recovery/reliability remains unqualified. This unsigned single-active-slot bench path does not supersede D39 signed-bundle/A/B rollback requirements; loader replacement remains USB/SWD. Panel0x42, host sole controller, up to400kHz contract; current internal-pull-up bench uses25kHz. No production pin changes; D37 OLED choice remains. The240x240 rack now follows `ui-demo-panel` mix tiles/meters and the writeup in `docs/ui/RADIO_CODEC_UI.md`; **D72 now applies completed source selection and mix level/mute edits without a separate Apply step, retaining observed readback**. The legacy controller keeps explicit Apply for compatibility. Configuration schema v3 advertised master-control capability while retaining v2 configuration decoding; **refined by D71: v4 adds16-mix/two-radio metadata and per-radio settings, retaining v2/v3 decoding**; mono/stereo remains observed-only on the fixed-layout bench. Rack auto-sleep is deferred per Jacob; this panel remains awake. Full radio/mix controls remain specified on `ui-demo-panel` and require host support. **Show Lock default refined by D69.** Guide: `docs/hardware_guides/pico_panel.md`. | Implements smart-panel requirements and Jacob's explicit Pico-owned UI direction. Refines the initial host-formatted text prototype; no air-format/codec/radio-control changes. Prior PBV decision remains D67; no conflicting active ID. |

| D69 | **Rack-panel Show Lock stays available but is disabled by default** (2026-10-21, Jacob). The default Pico build starts editable, stays editable after reconnect, and hides the lock badge/navigation/shortcut. The optional `show-lock` feature restores the previous lock behavior. Freshness checks and host validation remain; **D72 refines physical commit gestures in the live adapter**, with the old explicit Apply/Undo controller retained for compatibility. | Refines D68; temporarily overrides the default-on rack policy in `RADIO_CODEC_UI.md` §4.4 and the initial panel implementation. No earlier active decision separately sets that default. |
| D70 | **Applied device settings survive normal reboots and firmware updates** (2026-10-21, Jacob). Unapplied panel drafts stay local. Storage uses versioned records, CRC/readback and a journal retaining the previous valid snapshot through interrupted saves; compatible older schemas migrate, unsupported newer schemas are preserved without default writes. On the Teensy4.1 rack, **refined by D71**, a keyed store holds 1–16 stable mix IDs independently of active mono/stereo layout, with inactive/unknown entries retained. The shared API/storage limit is16; this does not expand the current bench radio layout or D41 hardware capacity. Historical schema3 at0x7C2000..0x7C4000 and schema1/2 at0x7C0000..0x7C2000 now remain read-only migration sources for D71; the recovery sector at0x7FF000 is untouched. Saves coalesce at one-second checks. Future platform/updater implementations must preserve settings too; a firmware update is not a factory reset. | Refines D39 journaling/update storage and D68 applied mix controls; supersedes the rack bench's reflash-erases-names / volatile mix-control limitation. Does not change signed-bundle/A/B requirements or persist diagnostic RF commands; D71 adds explicit, validated panel frequency settings after observed retune success. |
| D71 | **Rack storage shape is keyed and extensible; the panel overview fills the screen** (2026-10-22, Jacob). Storage has sorted stable keys, variable-length opaque values and per-value versions, rather than another enlarged fixed settings struct. Two32KiB banks at0x7C4000..0x7D4000 retain the previous committed transaction while writing its replacement; CRC/readback, a final commit footer and multi-key atomic patches protect interrupted saves. Unknown values stream through unchanged; unsupported known/store versions are preserved read-only. Legacy schema1–3 sources stay untouched. Current applied mix controls and explicit panel frequency changes persist; diagnostic RF commands do not. Panel home shows all1–16 mixes without paging: one radio uses a screen-filling grid (two side-by-side; three with a full-width bottom tile; four2×2; larger counts use compact rows), two radios have separate left/right columns. Frequency is large/centered above each column; an explicit group/channel appears below when supplied. Up from a top mix selects that radio header; Center opens that radio's settings. Frequency edits stage locally and success requires host validation/observed readback; **D72 refines physical commit gestures in the live adapter and proposes additional editors**. Fixed/unsupported radio modes remain observed-only. Current hardware is single-radio/two-mix; two-radio/sixteen-entry UI behavior is simulated. | Refines D70's fixed512-byte schema/128-byte unknown budget and D68's four-mix paging/global frequency header. Refines `RADIO_CODEC_UI.md` terminology restriction to allow group/channel as secondary header text. D69 Show Lock remains disabled by default; no automatic profile/channel selection, no extra physical radio or air capacity is introduced. |
| D72 | **The rack UI has modular presentation components and fewer physical commit steps** (2026-10-22, Jacob). Shared typography, semantic colors/spacing, wrapping/scrolling lists, tiles, meters and capacity bars compose screens; use a cleaner proportional font and review generated previews before flashing. Physical editor Back commits frequency, mode, group/channel, name/input and the complete mix list; X cancels. Level/mute submit immediately. Mix-list hold-Center starts reorder, Center places, and capacity comes from the actual host budget/registered layout. Confirm only when an operator-selected mode would deactivate mixes; keep overflow inactive with settings, never silently delete. Manual frequency uses directional grid steps; group/channel/API retain exact precision. **Refined by Jacob:** group/channel uses left/right columns; hide Add Mix when full and disable mono-to-stereo expansion without capacity, using host-validated admission. **Mono/stereo input refinement (Jacob):** preserve both source IDs across format changes; mono uses the level-safe sum `(L + R) / 2`, stereo restores those sources as separate L/R. A single source duplicated on both sides keeps its level. Preserve gain/mute and show `1+2` versus `1-2`. **Source-picker refinement:** retain the previous module-grouped four-column input-pair and separate left/right split grids with meters and Off/Split-or-Pairs/Back, using the shared font/theme. Show one product, with no chip-boundary or “Matches rack” text. Panel and HTTP clients must share authoritative commands/readback and change notifications; the web Apply workflow remains. **Status: live Pico adapter installed on the existing Teensy rack after preview acceptance; 51 host tests, original-Pico compile check and Pico2 image build pass.** Names/manual frequency Back-save, completed source selection and immediate/coalesced master edits use existing semantic requests/readback. The `pico-mix-editor` software slice adds a shared bounded draft, exact host catalogs, Mixes controller and revisioned API action, with generated controller previews. [Refined source status 2026-10-22: native one-radio layout transport/executor/keyed record and live Mixes binding are connected behind `native-layout`; source gallery/host tests and builds are separate from installation. Add uses an explicit Mono/Stereo choice. Native mode/group pickers, two-radio execution, native network service and streamed hardware acceptance remain pending. The first native candidate and guarded MP13 pack are now installed after preview approval. Installed4aafbe65 admits registered shared-codeword mixed rows under the explicit1.48 exception, retaining the gate for other modes, and implements paired-input sum/split behavior after preview approval.] Unsupported installed controls stay disabled. Guide: `docs/ui/PANEL_DESIGN_SYSTEM.md`. | Partially refines D68/D69/D71 physical Apply policy and row/font/grid presentation; preserves D69 lock-off default, D70/D71 durable keyed storage, host validation/readback and all RF/capacity constraints. The initial install replaced only the Pico UI application after review. A subsequent rack storage scheduling repair yields during keyed reads/copies to prevent level-change TX underruns; the on-flash format and RF configuration are unchanged. Jacob confirmed clean audio after that repair; a finite capture recorded57setting changes/19saves with zero TX underruns. Remaining live Mixes/mode/group/network work is tracked in `docs/ui/PICO_RACK_IMPLEMENTATION.md`. No automatic mode/channel selection, new RF row, mixed-width shipping clearance, or hardware-capacity claim is introduced. |
| D73 | [Refined by D74: unit-based capacity presentation; HQ codec choices unchanged.] **High and Max quality both have stereo and mono codecs** (2026-10-22, Jacob). Preserve the October17 listening selection: High quality `sb528hq` stereo528kb/s / `sb264hqm` mono264kb/s, local id6/family11. Max quality keeps `sb768rs_m168` stereo768kb/s and gains candidate `sb384maxm` mono384kb/s, fixed allocation `[10,8,8,6]`, local id7/family12. Max admits one stereo or two mono per1Mb/s; provisional2Mb/s admits two stereo or four mono. Existing High quality rows retain three stereo/six mono on provisional2Mb/s. Capacity includes resync, shared block codeword, detection and control overhead. Requires ten-bit engine at both ends; menus remain gated pending memory/timing, previews and listening qualification. **Source integration:** explicit Teensy `hq` feature and experimental seven-mode config now use ten-bit engines/snapshots with rack/pack codec slots in cached OCRAM; default profiles stay unchanged. Compile/map and host checks pass; new native previews await approval and hardware timing/listening remain unqualified. | Extends the October17 choice recorded in `RADIO_CODEC_UI.md` §10 item4; supersedes its older §1 “no mono high-rate codec” and preliminary High quality=Standard naming/capacity proposals. Refines D72 mode contents without changing commit gestures, D62 profile compatibility or D63 Standard/Clear codecs. No automatic allocation/profile selection or measured hardware-capacity claim. |
| D74 | **Keep Low latency and Direct; consistent mono/stereo capacity units** (2026-10-22, Jacob). Every offered mode admits twice as many mono mixes as stereo mixes. Mono costs one unit, stereo two, inactive mixes zero; render a segmented unit bar instead of wire percentage, retaining exact host wire-budget validation. Low latency mono becomes `sb180m_t8` (180 kb/s, `[7,4,2,2]`), keeping the 8-tap filters, detection, stereo codec and delay unchanged. Four mono now fit the 1 Mb/s block with in-band control. Local mode id1 stays; new air family13 retires family1 rather than reusing its codec meaning. Legacy Range nine-unit rows remain registered for decoding but are excluded from new edits (eight-unit limit at provisional2Mb/s). **Source only:** host tests and previews are separate from hardware qualification. | Refines D72 capacity presentation and D62 compatibility; preserves D63 Standard/Clear and D73 HQ codecs/capacity. No automatic profile selection or measured hardware/listening claim. |
| D75 | **Brief pauses during explicit codec or mix-layout transitions are acceptable** (2026-10-22, Jacob). Qualify successful apply/readback, retained inactive definitions, bounded recovery and steady playback after settling; do not require a seamless transition. Record transition-related transmitter gaps separately from subsequent steady-state faults. | Refines D72/D74 hardware acceptance, without relaxing continuous timing for ordinary level edits, host validation, or startup/resync ordering. No new RF/profile behavior. |
| D76 | **Shared mix settings and explicit mono input sums** (2026-10-22, Jacob). The Mixes editor exposes Name/Input/Level/Mute as well as Format. Already-active definitions use immediate commands with readback; new/inactive definitions stage settings with the layout. Stereo opens adjacent L/R pairs with Split; mono opens single sources with Sum for adjacent pairs. | Reuse shared widgets/controllers. Compare staged definitions against their original values on the host; preserve inactive settings by stable ID. New previews require approval before installing. |
| D77 | **The multi-brand configuration tool is free software and is not sold** (2026-10-18, Jacob: "for this config software i am not going to sell it, it will be foss"). For that tool only, its scope includes configuring third-party wireless mic receivers (frequencies and settings, automated or manual), configuring devices over Bluetooth/BLE, TV exclusion computed with a protection radius, elevation/terrain data or FCC contour defaults, and a venue-tied plan from a Pi, laptop or phone running the tool (a phone may take it from such a hub and write devices over BLE). OpenStageRF hardware never computes or serves plans for other devices (Jacob, 2026-10-18: "Our rack is never the host that plans for other devices"). The default design stays "configure the receiver; the receiver syncs its transmitter". Not planned: transmitters sending test transmissions on candidate frequencies, and a QR/NFC "join venue coordination" flow. **Scope:** the FOSS tool only. OpenStageRF hardware and firmware are unchanged. The tool moves to its own new repository (name not chosen). **Refines D31** (the multi-brand tool is not a revenue layer and is separate from our hardware's own control path, which stays Ethernet/USB with no Bluetooth). Conflicts checked: D31 refined (tagged); D51/D60/D61 are firmware rules and are unchanged. | FOSS, not sold; firmware and hardware stay conservative |
| D78 | **The rear-slot contract drops the LOCK line (slot contract rev I, OpenStageRF-Hardware `tools/slot.py`)** (2026-10-23, Jacob). A module whose clock or input can lose lock reports it in its I2C status and raises nIRQ on every change; position 47 becomes RSVD. LOCK was a module-driven status input with a mainboard pull-up to a CPU GPIO (slot A GPIO_AD_07, SO-DIMM 76; slot B GPIO_DISP_B2_11, SO-DIMM 16) that nothing in hardware acted on, and the ZL30252 MCLK generator goes to holdover by itself when its reference is lost. Firmware learns of a lock change a few milliseconds later (nIRQ, then an I2C read) instead of from a pin. The two freed 3.3 V pads are proposed as the source of a switched SWD pair for module recovery (OpenStageRF-Hardware docs/module_recovery_swd_switch.md; a proposal, not decided). Draft modules (analog_in, ultranet_in, aes50, dante_brooklyn3, dante_ultimo) change with it; a rev-H module that drives pin 47 meets an unconnected RSVD contact on a rev-I host. Refines the slot description in §3.9. | one fewer pin per slot, two 3.3 V CPU pads back; lock status is already readable over each module's control bus |
| D79 | **Every module with firmware is recoverable by our own rack: slot contract rev J and a switched SWD pair; no debug locks; radios keep their own compliance** (2026-10-23, Jacob; OpenStageRF-Hardware 79650dd / 54074c5, docs/module_recovery_swd_switch.md). (1) **Recovery:** two 3.3 V CPU pads freed by D78 (GPIO_AD_07 / SO-DIMM 76 = RECOV_SWCLK, GPIO_DISP_B2_11 / SO-DIMM 16 = RECOV_SWDIO) drive 2x TMUX1208 to radio A/B (carrier fingers 68/66), slot A/B (slot pins 58/59) and the front panel (J8 pins 4/5; J8 drops the display SPI: the panel is smart); a TCA6408A at 0x21 selects and enables them and drives each slot's nBOOT (pin 36: active low, module pull-up, host drives low only; PROGRAMN on an FPGA module). Only 0x21 is reserved on module and radio I2C. FPGA modules are recovered (and normally updated) by writing their config PROM over the slot SPI with PROGRAMN held low, golden + primary images kept. Our own CPU module must recover every module; the VisionSOM edition only updates modules through their normal paths (manual recovery otherwise). (2) **Slot contract rev J:** SWD on 58/59 (were GPIO_B/C), nBOOT on 36 (was RSVD), GPIO_A/D spare, RSVD 46/47; ID EEPROM descriptor v2 with `recovery` (path: none / SWD / config PROM over the slot SPI; nBOOT present) and `recovery_target`; the rack drives SWD or nBOOT only into a module that declares them. (3) **Locks and secrets:** no debug lock of any kind on any module; module flash holds no secrets (link keys and keystream stay on the rack and pack CPUs). (4) **Open firmware and FCC:** the rack and pack firmware is open source; the updater accepts bundles signed by approved keys, an owner adds their own key with one USB step confirmed by a front-panel press, or flashes their own build over the debug port. So the rack is not the RF compliance boundary: each radio module enforces band/power/mask limits from its own signed tables and runs only our firmware (Secure Boot with our key; mechanics to confirm), with its debug port unlocked; open TCB question 10. (5) **Radio SWD level:** FG23 IOVDD from the host's +3V3 (designer question Q23). Refines D18, D58 and D59 (rack radio SWD no longer NC). | no module in a sold rack can be bricked; owners keep full control of the open firmware; the radio card stays within its grant whatever firmware the rack runs |


### Superseded decisions (no longer active)

These were overridden by a later decision; kept for the record.

| ID | Overridden by | Why it was replaced | Original decision |
|----|---------------|---------------------|-------------------|
| D8 | D21 | D21 (and D40) set the max at up to 4 stereo / 8 mono mixes, not 2; the half rack ships Si4463-only at 2-4 stereo. The still-current first-product definition (half rack, analog inputs, receive-diversity pack, 470-608 MHz WMAS) lives in D21 + D37 (pack) + D40 (rack CPU / 4-stereo max). | First production product: **2 stereo mixes, half rack**, analog inputs, plus a receive-only bodypack with two-receiver diversity, **in 470–608 MHz as an unlicensed WMAS** (two mixes on one ~1 MHz carrier, route A in §3.7); the 200 kHz own-modem route B is the following phase |
| D14 | D39 | D39 keeps the same principle (one signed bundle, A/B, rollback on every part) but updates every specific: the rack CPU is the i.MX RT (D40), not the STM32H7 assumed here; storage is 64 MB QSPI NOR + soldered eMMC, not 16 MB; and the update model gains a per-component web apply gated by a compatibility manifest + the open-module upload paths. | **Firmware updates are one signed bundle applied by the rack, with A/B images and rollback on every part that has firmware** (§3.11, proposed 2026-09-13, not yet decided). The rack is the only thing the user updates: it takes the bundle over USB or Ethernet from the configurator, checks the signature and every component version, writes its own new image to the inactive slot and boots it with a watchdog-confirmed commit, then pushes the radio cards' (if they carry an RP2350), the packs' and any module's images the same way over the lane, the air and the slot bus, each with its own A/B and fallback. Modules without firmware (analog, Ultranet) carry only their EEPROM ID; Dante uses Audinate's updater. **Flash sizing (2026-09-14):** the updater chip needs room for A/B of its own image (~1 MB for the rack app) **plus** a staging area for the signed bundle it pushes out — module MCU images (~0.1–0.5 MB each) and, for a wideband module, an **FPGA bitstream (1–4 MB)**. So 2 MB internal (the STM32H7's) is enough for the H7's own A/B but **not** for staging the bundle; the rack carries an **external QSPI flash** (16 MB, ~$1) for A/B + bundle staging. The RP2350 and i.MX RT boot from external QSPI anyway, so their flash is whatever is fitted; only the H7 needs the external part added deliberately. Each module holds only its own A/B, which is small. A rack that streams and applies one module image at a time (rather than staging the whole bundle) needs less flash but gives up verify-the-whole-bundle-before-applying; staging with adequate flash is preferred. |
| D19 | D21 | D21 re-scoped it: the half rack is space- and I/O-constrained (the two-slot spanning card is a tight ~54x44 mm and its slots can't cleanly carry 32 channels), so the half rack ships Si4463-only (2-4 stereo) and ALL wideband work -- the spanning card, HS routing, larger slot power -- moves to the full-width 1U. | **A wideband radio module may span both M.2 radio slots, and the half-rack is laid out to accept it** (2026-09-14, extends D17). Each radio slot's connector is already wideband-ready (`hardware/tools/radio_slot.py`): a **TDM audio port** (AUD_BCLK/FSYNC/DN/UP), **six high-speed differential pairs** (HS0–HS5), a **reference clock** (REF_CLK), and four 0.5 A 3.3 V pins (~6.6 W). A card spanning both slots (centres 32 mm apart) therefore gets two TDM ports, twelve HS pairs, ~13 W and two connectors of mechanical support. Physical envelope on the current mainboard: **~54 × 44 mm** on solid board (rearward from the sockets at y = 108 to the input-module notch at y = 64), 3.6× a single M.2 2230, and the region is clear of other parts. That fits a **modest** wideband module (an AD9363-class transceiver + a compact FPGA + minimal RF), tight; the full 32/32, 6 MHz version is the full-width **1U's** job (four input slots, more room). The half-rack's wideband ceiling is set by the **spanning module's board area and the modem/RF design, not by the input-slot count** — a Dante, AES50 or Ultranet input module carries 32+ channels over one or two slots (§3.9: two lanes × TDM-16 = 32 per slot). **Caveat, current board:** the radio slot *reserves* the audio port (AUD_BCLK/FSYNC/DN/UP), the HS pairs and the debug pins, but the half-rack rev A wires them **NC** (`half_rack_main.py`, `radio_cards()`); making a mainboard wideband-ready means **routing the audio bus, the HS pairs and the debug to the radio slots** — a layout change, ~nil BOM, not yet done. **Cost to keep the half-rack wideband-ready is ~nil:** the connector already carries the interface, the power is already ample, and reserving the spanning area plus defining the two-slot contract are layout/pinout, not BOM. The mainboard processor sized for four stereo (R20) also covers the wideband product's control-only role, because the wideband module's FPGA does both the many-channel codec and the modem (D17). |
| D26 | D33 **[Verified 2026-09-17: the host side of this lane -- 16 slots x 16-bit words at 48 kHz, BCLK 12.288 MHz, MCLK 24.576 MHz from the audio PLL, one-BCLK frame-sync before slot 0, MSB-first, data on the falling edge / sampled on the rising -- runs on i.MX SAI: Teensy 4.1 SAI1 TX->RX loopback, 48,000 frames/s bit-exact, 0 errors (`boards/teensy41/src/bin/sai_loopback.rs`, the register configuration is the reference).]** | D33 replaced it: a real 3-row DIN 41612 carrying 48+ contacts is 76-81 mm wide and does not fit the 60 mm card, and the 2-row Harting is stock-0 on LCSC. A Samtec MEC1-130 60-position edge card (58 contacts) solves it -- plain gold fingers on the module's front edge, an edge-mount socket on the host. | **One connector for both boxes: the 3-row (48-way) DIN 41612 carrying a symmetric fixed 4-in/4-out lane field; each host wires the subset it can process** (2026-09-14, revised 2026-09-15 per Jacob: one connector, modules forward/backward compatible). **One connector, same body:** the current 32-way half-size DIN 41612 is (per `modules/README`) the same 54 mm body as the 48-way with the middle row omitted, so populating row b gives a 3-row/48-contact connector at the **identical mechanical footprint** (same card guides/chassis) -- the one connector both the half rack and the 1U use. On it: **row a** = IN0-3 + OUT0-3 (8 fixed-direction TDM lanes) + BCLK/FCLK/MCLK; **row b** = a ground beside every lane (the grounding 8 TDM lanes want) + control (LOCK, nIRQ, nRST, CLK_REC, spare); **row c** = power (12V/5V/3V3) + I2C + grounds. Directions (host view): **in** = mixer audio in -> air -> IEM packs (monitor **downlink**); **out** = pack-mic audio from air -> outputs (wireless-mic **uplink**). **Fixed 4-in/4-out, not 6-bidirectional:** (a) AES50/Dante modules are bidirectional by nature but their chips (Brooklyn, SuperMAC) expose **fixed TX/RX** TDM ports, so fixed lanes are the natural fit and switchable lanes would fight a fixed-function Dante chip; (b) the 1U FPGA clocks 8 lanes any direction with ample I/O (no issue), and the half rack's RP2350 PIO drives its 1-2 lanes either way -- neither strains; (c) with the 3-row connector there is room for 8 fixed lanes, and 8 lanes = ~64 ch each way (16 ch/lane @ 12.288 MHz BCLK), past any need, so the pool's only edge (more one-direction capacity) is capacity never reached. **Who wires what:** 1U wideband mainboard wires all 8; half rack (<=8 ch, D21) wires 1-2 each way. **Fwd/back compat:** modules pack channels **lowest-lane-first**, hosts wire/service the lanes they can -- a half-rack module runs in the 1U, and a 1U module's low channels are read by a half rack (same superset/subset rule as the radio slot). **SI:** grow channel count by adding lanes at 12.288 MHz, not by clocking a lane to 32 ch/24.576 MHz (DIN's edge). ~nil BOM beyond the 2-row->3-row connector; a `slot.py` re-pin + mainboard/module footprint change at the next revision. |

Latency target: first link under 4 ms analog-in to analog-out; first product **~1.5 ms**
in the `lowest_latency` profile and ~1.9 ms in `robust` (§4.6). Goals, not measurements.

---

## 1. Questions this plan answers

1. Components that can be built one at a time and fit together, radios and protocols
   interchangeable through config. → §4, §5, §7.
2. What to reuse from OpenStageRF, what to rewrite, how to compartmentalise. → §6.
3. Same repo or new one. → D1, §9.
4. A new name. → §2.
5. Why not the EFR32FG25 / FG23. → §3.6.
6. Which band the first product can legally ship in, and what "sell it as a dev kit" actually permits. → §3.7.

---

## 2. Naming

If the project is renamed: rename `osrf-*` crates, the `OSRF_*` env vars, `osrf-keys.toml`
and the `[package.metadata.osrf]` tables in one commit, with a compatibility note in
`AGENTS.md`. Do this as part of §7 step A, before any audio code lands, so the
audio crates never carry the old prefix.

---

## 3. Products and hardware

### 3.1 Product ladder

| Product | Mixes | Radio layer | Host | Audio in | Status |
|---------|------:|-------------|------|----------|--------|
| OpenStageRF MIDI (exists) | n/a | SX1262 packet GFSK | nRF52840 (T114) | DIN MIDI | shipping firmware |
| **IEM 2 (first production goal, half-rack)** | 2 stereo | 1× Si4463 transmitter with both mixes on one ~1.3 MHz carrier (`dual`), or 2× transmitters each on a ~0.9 MHz carrier (`narrow`, one stereo each, WMAS by capability: D11 / R14) | RP2350B | **two half-width input slots** (§3.9): each takes a stereo analog module (2 combo jacks → ADC) or a digital module (Ultranet in + thru first), so four analog in, or console feed plus a local stereo input; Ethernet + USB for remote configuration (§3.10) | this plan, steps A–H |
| IEM 4 | 4 stereo | two IEM 2 half-racks in a rack-joining kit: two carriers, two antennas, Ultranet chained through the thru port | 2× RP2350B | four half slots: any mix of stereo analog modules and Ultranet, one console feed chained through both units | **no new board** (decided 2026-09-11: the two-radio 1U was dropped; the first true 1U is the wideband product) |
| Mic / instrument | 1 per pack | Si4463, pack transmits | RP2350 | pack ADC | same crates, roles swapped |
| Wideband (later, the 1U) | 8–16 stereo on one 6 MHz carrier | FPGA + I/Q transceiver, own OFDM/TDMA | RP2350 or Linux SoC | four half slots on the full-width panel (Ultranet, AES50, StageConnect, Dante, stereo analog): 16–32 mono channels needed, one Ultranet or StageConnect module covers it, four give 64 | new `Phy` implementation, same everything else |

### 3.2 Bodypack (IEM receiver)

```
SMA whip ────────► Si4463 #0 ──┐ SPI (control)
                               ├──────────────────┐
phones-cable RF ─► Si4463 #1 ──┘ PIO (RX bitstream)│
                                                   ▼
                          ┌──────────────────────────────┐
                          │ RP2350                       │
                          │  PIO: 2× direct-mode RX, I2S │
                          │  codec decode, PLC, crypto   │
                          │  UI, key store, battery      │
                          └──────────────┬───────────────┘
                                         │ I2S (PIO)
                              DAC (low-latency filter mode) ─► headphone amp
```

Two complete receivers, not an antenna switch: the Si4463 is cheap enough, and it
is exactly the two-radio diversity topology the T114 already runs with two SX1262s
(`ROADMAP.md` Stage 2). Selection is by stream sequence number in the transport
layer, same as MIDI today. Branch B is the headphone cable, as on the ATW-R3250 and
EK IEM G4.

**Power estimate, receive-only pack (2026-09-08, not measured):**

| Load | Current at 3.3 V | Source |
|------|-----------------:|--------|
| 2× Si4463 receiving at 1 Mb/s, high-performance mode | 26–33 mA | datasheet 13 mA each; Ebyte quotes 16.5 mA per module |
| RP2350 at 150 MHz running decoder, PIO and DMA | 30–40 mA | estimate; least certain line, depends on the final codec; underclocking helps |
| DAC + headphone amp at IEM levels | 15–25 mA | typical parts |
| Small OLED, dimmed with timeout | 5–10 mA | typical |
| Regulator losses | ~10 % | |
| **Total** | **~90–120 mA, ~0.35 W** | |

Battery life: 8–10 h on a 1000 mAh Li-ion cell, ~12 h on two AA NiMH through a boost
converter. Comparable to EK IEM G4 (~8 h on two AA) and P10R+ (~6 h). One receiver
instead of two saves ~15 mA; the later telemetry uplink at a few percent duty adds a
few mA (Si4463 TX at +20 dBm is ~85 mA while keyed). Measure in step E on the H2 board.

### 3.3 Half-rack transmitter (IEM 2)

```
4× balanced line in ─► 4-ch ADC, TDM ─► RP2350 ─► mix 1 + mix 2 multiplexed ─► Si4463 ─► PA ─► SMA
                                                                                      ▲
OLED + encoder, USB-C (config, firmware)                          one TCXO clocks ADC and radio
```

The 4-ch ADC is two stereo analog modules in the unit's two half-width input slots; a
digital module (Ultranet first) takes either slot instead, all behind the clock-source
model of §3.9.

One transmitter, one antenna, one carrier: both mixes ride the same ~1.3 MHz 4-GFSK
WMAS carrier (D11), so the half-rack has no combiner and no intermodulation problem.
Every pack receives the whole carrier and picks its mix by stream id; any number of
packs can listen to either mix. The 4-mix 1U adds a second transmitter on a second
carrier with its own antenna output.

### 3.4 Why Si4463

| Requirement | Si4463 | EFR32FG23 | EFR32FG25 | CC1200 |
|-------------|--------|-----------|-----------|--------|
| 470–608 MHz at silicon level | 142–1050 MHz (**verified**, datasheet) | yes (**unverified** range) | yes | **no**: 410–475 and 820–950 (**unverified**, from memory) |
| Data rate | 2(G)FSK 0.1–500 kb/s, **4(G)FSK 0.2–1000 kb/s** (**verified**, datasheet table). Anything above 500 kb/s is 4-GFSK by definition | 2 Mb/s GFSK (**verified**) | 3.6 Mb/s OFDM, FSK rate unknown | 1.25 Mb/s |
| RX channel bandwidth | 1.1–850 kHz (**verified**) | | | |
| Blocking / selectivity | 79 dB typ at 1 MHz offset, 86 dB at 8 MHz (**verified**) | | | |
| Continuous / direct mode | **verified**, datasheet §4.2.2.4: TX data on any GPIO, TX clock output required for GFSK (synchronous type); RX data and RX clock output on GPIOs. Also §4.2.2.2 "FIFO direct mode (infinite receive)": packet handler finds preamble + sync, then streams bits to FIFO and GPIO forever until host re-issues START_RX | RAIL "infinite" packets (**unverified**) | same | yes |
| 4-GFSK in direct mode | **half verified 2026-09-20** (Teensy 4.1 rack + Pico 2 pack, AS10-M4463D, 470 MHz): the chip clocks 4-GFSK in synchronous direct mode at 2 bits/symbol -- TX_DATA_CLK measured 996 kb/s on the DUAL table (498 ksym/s), and the receiver recovers RX_DATA_CLK at the same rate. But the received bits carry ~20-25 % errors: the chip's own PN9 source matches its recurrence only 67-78 % (50 % = noise), flat across +/-30 kHz of carrier offset, at -20 and at -54 dBm, on either sampling edge, under every 4-level symbol mapping; the same test in 2-GFSK on the same table scores 93-98 %. So the fault is the four-level symbol decision, most likely the 4-FSK slicer thresholds the WDS tables leave to the packet preamble, which continuous direct mode never sends. Tried the same night: the h = 0.33 table (DUAL_470_H33) scores the same 69-78 %, and sweeping MODEM_FSK4_TH 0x10..0x800, FSK4_GAIN1/GAIN0 0x10..0xff and FSK4_MAP 0/1 on the receiver moves nothing (65-76 %). Next: 4-GFSK in PACKET mode on the DUAL table (does the preamble-calibrated slicer decode cleanly? then the long-packet fallback below is the path), and a 2-GFSK direct stream at 498 kb/s (one stereo mix per carrier) as the other way out; the residual 2-3 % on 2-GFSK was measured at the RSSI ceiling and needs an attenuated re-run. Bench: profiles/pico2_si4463_pn9_rx + teensy41_audio_app OSRF_RACK_STAGE=pn9 [OSRF_PN9_MOD=gfsk2]. **4-GFSK PACKET mode verified 2026-09-21** (same boards, ~6 ft, RSSI -17 dBm): **500 of 500 60-byte frames, 0 CRC errors** at 498 ksym/s = 996 kb/s on the DUAL table, with the chip's default 8-byte preamble (16, 32, 64 and 128 bytes: also 500/500). It only worked after a transmitter fix: WDS writes MODEM_TX_RAMP_DELAY 0x05 into the 4-GFSK tables (0x01 into the 2-GFSK ones) and with 0x05 the packet handler sends the first packet after boot whole, then cuts every later one after 8 bytes while still raising PACKET_SENT (measured on the Pico: START_TX..PACKET_SENT time and the FIFO fill; modulation, preamble length, whitening and the 4FSK flags make no difference; a SLEEP before each START_TX or 0x01 fixes it). The driver's `apply` now writes 0x01 after every table. Consequence for the direct-mode finding above: the chip's four-level decision is clean in packet mode, so the 20-25 % direct-mode error is something in the direct-mode bit interface (unexplained; not re-tested after the fix). The long-packet fallback (packet handler at 996 kb/s) is therefore the proven path; direct mode stays open. **Sensitivity curve 2026-09-24** (Teensy PA level 127..1, 60-byte frames, ~6 ft, RX = the Pico's chip RSSI of the burst; both modules 433-matched at 470): with both antennas on, -19..-53 dBm -> 0/100 lost at every level (the PA saturates at level 32; 127 and 63 add ~1 dB and lose 1-4 frames of 100 at -12 dBm peaks, overload). With the receiver's antenna off (its floor reads -113 dBm): -70 -> 0 lost, -72 -> 2, **-77 -> 30 lost (raw BER ~0.1 %)**, -83 -> 91 lost (BER ~2 %), -88 -> 100 lost (BER 6 %, frames still sync), below that no sync. With the receiver's antenna on the ambient floor in this room is -90..-92 dBm with bursts to -77 at 480-490 MHz (US TV ch 14-17; -97 at 460), and a -74 dBm signal already ran 3 % BER, so the antenna-on knee is nearer -65 than -75. So this config's 0.1 % BER point is about **-77 dBm**, which is 10+ dB worse than the class of number the Si4463 data sheet quotes for 1 Mb/s 4-GFSK (exact spec figure not checked offline); suspects: the WDS project's RXBW input was left at 150 kHz for every table (WDS still chose the 915 kHz filter), IF/decimation for a 1.2 MHz-wide signal, the AFC/BCR at this rate -- regenerate the 4-GFSK config in WDS with the right RX bandwidth and compare WDS's predicted sensitivity, and try the 330 ksym/s and 2-GFSK 500 kb/s tables for reference. Free-space arithmetic from the 6 ft point (-19 dBm): the -72 dBm knee is 53 dB more path loss, i.e. ~800 m free space, far less indoors and with the TV-band floor. **Per-table sweep the same night** (Teensy `OSRF_TX_MODE=table_power`: four tables x PA level 32..2, 50 frames each; receiver antenna off; RSSI on the driver's raw/2-134 scale -- the raw/2-130 reading some Silicon Labs material uses would put every number 4 dB higher, unverified without a signal generator): **2-GFSK 500 kb/s (125 kHz dev)**: 0/50 lost down to -82 dBm, 2 at -84, 38 at -87 (BER inside the failed frames 0.3 %), 49 at -89 (1 %). **4-GFSK h = 0.33, 500 ksym/s (the data-sheet point)**: 0 lost at -71, 14 at -78, 15 at -81, 44 at -85 (BER 0.6 %), 50 at -87 (1.3 %). **4-GFSK h = 0.25 DUAL**: 0 at -73, 36 at -79, 47 at -82 (2.3 %), 50 at -84 (4 %). **narrow 4-GFSK 330 ksym/s**: 1 at -70, 3 at -75, 7 at -78, 33 at -82, 48 at -84 (1.7 %). Reading: the failed frames carry a few bit errors each (BER-limited, not acquisition-limited), 2-GFSK is ~5 dB better than the h = 0.33 4-GFSK and that is ~4 dB better than h = 0.25; every table sits 10-13 dB below the data-sheet typicals (-97 for 500 kb/s GFSK at 250 kHz deviation, -88 at 1 % PER for 1 Mb/s 4-GFSK), cause not isolated (candidates: RSSI scale, the module's 433 match / noise figure at 470, TX modulation quality, the WDS RX settings; needs a signal generator or a Silicon Labs reference board). With the stream's FEC the usable point is the ~1 % raw-BER level: about -87 dBm for h = 0.33 4-GFSK, -89 for 2-GFSK. **Direct mode re-tested after the ramp-delay fix (2026-09-24): unchanged** -- the chip's PN9 in 4-GFSK on the DUAL table, received in synchronous direct mode by the Pico's PIO capture at -38 dBm, still matches the recurrence only 63-80 % (mean 73 %) across +/-30 kHz, exactly last night's 67-78 %; the same modulation through the packet handler is error-free at that level. So the four-level loss is in the direct-mode bit interface (the chip's RX_DATA / RX_DATA_CLK output or the Pico's PIO sampling of it), not in the demodulator. Done the same night: RX_DATA and RX_DATA_CLK oversampled at 16 MHz (`pico2_si4463_pn9_rx OSRF_PN9_SWEEP=osamp`, host script). The recovered clock runs at 997 kHz with DPLL jitter (periods of 17,17,17,13 samples), the data changes 60-120 ns before each rising edge and is stable for the rest of the period, and the bit sampled at every phase of either edge scores the same 69-73 % -- so it is not a sampling-phase problem. No 4-FSK symbol-to-bit mapping (all 24, both pair alignments), Gray decoding, pair swap or differential decoding scores above 70 %; the recurrence holds in runs (longest 48 bits) between error bursts, i.e. a ~10-15 % raw error rate in the bits the chip puts on the pin, while the packet handler decodes the same signal error-free. **Conclusion: in 4(G)FSK the Si4463's synchronous direct-mode RX_DATA output is not the packet handler's four-level decision** (it behaves like a two-level slice of a four-level signal; 2-GFSK direct scored 93-98 % last night, the packet path is the only clean four-level path). The stream's air interface therefore has to move to the packet handler -- long packets fed and drained through the 129-byte FIFO with the almost-empty / almost-full interrupts (~0.5 ms of bits per FIFO at 996 kb/s) -- or stay in direct mode on 2-GFSK at 498 kb/s (not the WMAS carrier). **Resolved the same night in favour of direct mode, via the chip's "FIFO direct mode (infinite receive)"** (data sheet 4.2.2.2): the packet handler finds the two-level preamble + sync, then streams every following bit into the RX FIFO *and* onto RX_DATA / RX_DATA_CLK. Measured (`pico2_si4463_pn9_rx OSRF_PN9_SWEEP=inf3` against si4463_tx dual_sweep packets): the pin stream captured from START_RX (2048 words) contains the 60-byte packet **bit-exact, 0 of 480 bits differing** from the FIFO bytes read after SYNC_DETECT, in every packet inside the window; the clock runs continuously at 996 kHz before and after. On the pins the two-level preamble shows as symbol pairs (`10` = +3, `00` = -3, i.e. `1000 1000 ...`), which is what a direct-mode transmitter must emit for the header. So the stream keeps its direct-mode transmit (host-clocked bits, continuous PA, host TDMA timing) and the pack's PIO bit port; the pack arms the packet handler once (START_RX, RX_LEN 8191 or infinite, no CRC) and re-arms on loss of lock, and the rack's framer prefixes the stream with the packet handler's standard header. Raw sync-direct RX (no packet handler) stays a two-level path and is not used. **Built and run end to end the same night (2026-09-25, one stereo tone mix, Teensy rack -> Pico pack, ~5 ft): audio out of the pack's headphones over the 4-GFSK direct-mode stream.** The framer sends the header (two copies, one-bit pad, filler = one block) at period 375 mod 750 -- not 0: the control schedule's beacon sits at 0 mod 3000 and a header there ate every beacon, so the pack never got its key (found by decoding 1152 captured on-air blocks on the host: all decode with the file's first key and salt 1, `core/audio decode_air_capture` with OSRF_AIR_BLOCKS/OSRF_AIR_KEYS). The pack arms the packet handler (five chained 8191-byte fields, no CRC, no whitening: 329 ms per sync; no infinite-length bit exists on this chip, every PKT_LEN bit and RX_LEN 0xFFFF tried) and re-arms it ten blocks before each header, measured from its lag behind the air; two blocks of margin caught only 1.5 of 4 headers a second. Three pack-side fixes were needed to get there: a high-priority pump task drains the PIO into a 4096-word ring (the audio task left the 8-word PIO FIFO unread for up to 6.6 ms and lost bits), the ring sheds to ~30 blocks when the reader falls >130 blocks behind, and the stream playout lead is 12 blocks (4 ms) instead of 2. Rack side: the tone source is paced at 320 us so the port's back-pressure sets the rate (a source slower than the air let the FlexIO ring run dry and the port sent a zero word inside one block in eight). **State at the end of the night:** tags and FEC clean (bad tag ~0.1 %, uncorrectable ~0.5 %), 87 % of the pack's sink blocks decoded, the rest concealed -- audible as a harsh, skipping tone -- because the Pico pack spends ~500 us per 333 us block (tag + keystream + FEC ~190 us on core 0, then waits ~205 us for the codec on core 1 instead of overlapping; R20) and drops a third of the blocks as stale, and because ~1 in 4 headers is still missed (250 ms holes). Two mixes need the R20 packing work on both ends (the Teensy rack was CPU-bound at 336 us per block with two: codec 124 us + tag/FEC/packing ~156 us). **Later the same night (to 03:30): 96 % of blocks decoded, 3 % concealed** after: the whole fixed-point codec placed in RAM (`.data.osrf_codec_fx` on every fn + table: core 1 had been spending 58k cycles per stereo block from flash against 25k from RAM), the Pico at 200 MHz (`boards/pico2 SYS_HZ`, MCLK divider follows), the pump executor above the playback one, the re-arm timed from the reader's true lag (port + deframer + pending), a **two-block header** (a preamble block, then the two sync copies) with START_RX four blocks ahead of it, and a deframer that rides a bit slip of up to 8 bits (two perfect sync words at the offset move the grid; a re-arm shifted the pin stream by 4 bits) and up to 20 misses without unlocking. Per header the pins are lost for 6-7 blocks (2 garbage-to-lock + 2 header + margin): ~1 %. **Left:** a ~100 ms hole in about one cycle in ten to twenty, always ending ~15 blocks after a header (delivery resumes when the packet handler re-locks on that header), i.e. the handler left its span ~455 blocks (150 ms) after the previous sync; on the bench profile it held every span for 240 ms (`OSRF_PN9_SWEEP=inf8`), so the cause is still open (a longer margin made it worse, not better). Big RTT log bursts stall the pack 100-240 ms (probe-rs drains slowly): logs are down to one line per 20 s and DEFMT_RTT_BUFFER_SIZE=16384 at build. **Both stereo mixes now stream (06:10): header interval 375 (125 ms) took the hole cycles from 14 % to <1 % (the hole then sits at 0 mod 375 and is rare), Mix A and Mix B each decode 96.5 % on the pack (rest: ~1.6 % header cost at 8 headers/s, ~1 % stale/gated), and the two-mix Teensy rack keeps 3000 blocks/s with the ring full once osrf-audio / osrf-fec / osrf-crypto build at opt-level 3 without overflow checks (encode 273 us per block; the packer had been 156 us at opt-level "s").** Audible: a tick per header (8/s, ~2 ms of concealment each). Next: shrink the re-arm margin, or find the span-loss cause and go back to 750 or beyond; the R20 word-wise packer is still worth doing for the 4-mix 1U rack. (A first PN9 retest read -84 dBm at both antennas on: the Teensy image had been built without OSRF_PROFILE and sat on the profile's default 915 MHz -- check the start-up line's carrier before trusting a bench run.) Bench: boards/teensy41 si4463_tx OSRF_TX_MODE=dual_sweep (or dual_packets) + profiles/pico2_radio_rx OSRF_RX_CONFIG=dual (PER) / seg (per-second preamble, sync, packet counts) / dtxr, dtxi (transmit timing and FIFO fill per table). **Fourth pass (2026-09-25, to 06:40): 99.7 % decoded on both mixes, 0 stale, 0 skips; the 0.3 % is the header.** (1) The Teensy rack's codec had been running 3.6x its benchmarked cycles: the bsp runtime puts .rodata and .uninit (the codec tables and the rack's codec set) in OCRAM, which the M7 reaches uncached over AXI; with the I/D caches on (`SCB.enable_dcache`) a stereo block's encode is 29 us instead of 123 and the two-mix rack's encode 83 us per block instead of 275 -- so four stereo mixes fit one 600 MHz M7 core with room (4 x 29 + ~25 us of tag/BCH/keystream/packing per 333 us), no R20 packing work needed (pack_block measured 22 us for two mixes: bits+parity 1.5k, tag 3.3k, BCH 5.4k, keystream 2.3k cycles). (2) The stream is self-arming: the packet handler's span (`PhHeader::span`) ends exactly one block before the next header, so its packet ends there and it re-enters RX in hardware, catching every header with no command from the pack; the header block is filler + long preamble + sync (copy A), a one-bit pad, short preamble + sync (copy B) ending at the block's end; the period before it is a sync-free settle block (sync complement + LFSR). A packet ending at the header block itself (no settle block) locked on the header but kept the lock only ~21 blocks in one cycle of seven, and a real data block cut off by the span's end passed the sync check half the time and fed the playout garbage periods. START_RX is now only a fallback after 40 idle periods (the stream phy returns Timeout). Cost: 2 blocks per header, interval back to 750 (0.27 %); the mid-span holes are gone at 375 and 750 (the old scheme's re-arm 5 blocks ahead cost 6-8 blocks per header and the START_RX itself was what kept the lock alive). (3) The single-radio pack's playout lead had been 2 blocks (the 12 was the two-radio path), and the playback task's 4 s stats busy-waited 2 ms counting LRCLK edges on the interrupt executor, stalling the audio and radio tasks: the pack skipped every 4 s and dropped ~1 % of blocks as stale. Lead 6 (2 ms), the skip rule requires the lead to stay above 2x depth for depth periods (a stall's burst is played from the backlog), and the probe is gone. Residual: per 20 s and 60 000 blocks, 160 concealed (the two header periods per 750), 0-2 gated, 0-2 stale, 0 skips. Latency not yet measured end to end (rack encode ~0.1 ms + air + pack lead 2 ms + decode pipeline ~1 block + DAC queue). RAM placement of the hot codec/FEC/block paths is now a `ram-code` cargo feature the RP2350 profiles enable (the Teensy runs from ITCM). **Fifth pass (2026-09-25 midday): the ticks are gone -- a gapless audio timeline.** The 4 per second ticks that survived the fourth pass were the two concealed header periods per 750 (and a beacon tick once a second): the codec's concealment cannot hide even 0.67 ms in a held tone, and mirroring the concealment on the encoder (tried and removed) did not help. Now control blocks and the stream's header periods are simply not audio: `PhyCaps::drops` (a `DropSchedule` derived from the stream header) tells the rack which periods the PHY takes; the rack's `TxPump` reads no input for control or dropped periods when the link rate-matches (`set_gapless`), and a pack on a PHY with drops passes them in its playout instead of concealing them (`Receiver::drop_period`). The audio therefore runs 0.3 % below the period clock (91 of 30 000 periods: 80 header, 10 beacon, 1 labels), and the Pico pack's SGTL5000 PLL is trimmed to exactly that rate (`Config::fs_trim_ppm`, -3034 ppm computed from the schedules; LRCLK measured 47.85 kHz) with the software resampler off -- the product pack trims its DAC the same way (§4.6); a pack without a trimmable DAC can use the rate matcher, whose pipelined path was fixed for this (audio-period progress, starved pulls counted, masks not 64-bit modulo, hot paths in RAM, decode jobs collected after the DAC write) but which costs ~25 us per block. The rack's tone source needs nothing; a rack with a real 48 kHz input must resample it (its capture matcher) -- open. Also fixed on the way: the deframer reports no period until two consecutive cycles agree on the base (a first-cycle nibble error had put the pack a quarter-billion periods off), the playout ignores a single far-off arrival and restarts only on a run of three, and the rack's per-second stats wrapped a microsecond counter after 112 min and panicked (the Teensy's SOS overnight). Two mistakes cost hours: `rate_match` is a root key of the profile TOML, not an `[audio]` key (the resampler stayed on and fought the trimmed DAC, pinned at +2 %), and spinning on the decoder core's `done` flag from core 0 halves that core's SRAM bandwidth. **Result: pack 100 % decoded, 0 concealed, 0 stale, 0 skips, 0 resyncs over 80 s; Jacob: "clean now, no ticks", with one or two drops heard in a few minutes (one 20 s window showed 38 concealed blocks; the radio-to-audio channel also reports a few dropped blocks a second with no audible effect) -- next.** **Sixth pass (2026-09-25 afternoon): hallway walk, traced.** The pack keeps a five-minute per-second trace (lowest RSSI, deframer unlocks, concealed blocks) that is read back after a walk with `probe-rs attach`; the RSSI is read in the settle period before each header (the chip reports zero RSSI mid-packet, latching at sync or preamble too). Findings from the walk: (1) cuts at −66..−70 dBm are the weak-signal knee of a 433-matched module at 470 MHz (the bench's −75 dBm packet knee); (2) the 14 ms cuts at full signal (−11 dBm) were the deframer unlocking on a bit slip larger than its 8-bit search at a header re-entry -- the slip search is now 32 bits and the pack logs one absorbed slip per header, none lost in five minutes; (3) setting the pack down killed the audio for good: the radio's data clock stops without a signal, the pump's port read waited for it forever and the fallback START_RX behind it never ran -- the port read now gives up after 20 ms, a silent port re-arms the chip every 100 ms, and a rack power-cycle under a running pack recovers in about a second on the new period numbering (playout far-run restart); (4) the receive path must never wait on the chip: an RSSI read took 26 ms on CTS while the chip re-entered RX, the per-header interrupt-status probe cost 1.2 ms of CTS, and the RTT log blocked with interrupts off while the host drained -- bounded RSSI read, probe removed, RTT non-blocking. Open: the pack's start-up loses 0.5-2 s of blocks before its first stable lock; the two 433-matched bench modules give the 470 MHz link ~15 dB less than band-matched parts would; a live RSSI meter for the product has only the settle window to read in. **DAC clock recovery (2026-09-25, late):** the fixed −3034 ppm trim left the two crystals' ~25 ppm apart, the lead walked up a block per 15 s and the playout skipped 12 blocks every couple of minutes (the last audible tick); a pack task now re-trims the codec PLL every 2 s from the lead error (PI, sigma-delta over the 31 ppm fraction steps): lead error 0–3 blocks, no skips. This is §4.6's DAC trim, done. Mix B re-verified clean on the final build. **Concealment (2026-09-25, evening):** `osrf_audio::plc` on the played audio -- pitch-period repetition (autocorrelation at loss onset), 32 ms fade to silence, one-block cross-fade back after a short loss, 2 ms ramp-in after a dropout; `PLC_MODE` switch (`OSRF_PACK_PLC=0` = codec-only) for A/B by ear. The remaining "occasional tick" with all counters at zero is suspected to be a bit error in the standard mode's unprotected high bands (2 parity bits per group detect odd hits only): the bench rack now boots in `range` (every bit protected, t = 3; fixed-bits and concealed-groups counters went flat) for a listening test; if that is it, the product wants every bit protected or the parity replaced. **Seventh pass (2026-09-27/28): the tick every ~20 s, measured to its cause -- the pack's DAC feed starving, not the audio data.** A curvature step detector on the played samples (a second difference more than 8x the previous block's largest) finds no discontinuity in the data across minutes on either mix; the tick is downstream, in the DAC feed. Measured on the pack: the DAC's real slack is the four queued blocks plus the chained DMA's two, ~2 ms (the queue sits full, mean 3.9 of 4); the 20 s port-stats burst held the thread executor 1.5 ms (ten of its 26 lines are the five-minute trace rows), and with the radio loop's and the audio loop's own work on that same executor the audio loop's sink write waited 2.1-2.5 ms at every 20 s mark and the PIO TX-stall count stepped each time -- Astra's hypothesis (docs/research/audio_tick_investigation.md), confirmed with the stall counter and time stamps on one clock. Also found on the way: the trim task's bit-banged PLL write (0.8 ms of spin delays) produced 1.9 ms sink waits (no stall counted, but no margin), the six async RSSI reads with CTS timer polls stalled the receive path ~10 ms per header, and the PLC's full pitch search (95k multiply-adds) starved the core once losses began. Fixes: two chained output DMA channels (a whole block of hardware slack instead of the FIFO's 83 us; PIO TX stalls counted per block), the trace rows behind OSRF_PACK_TRACE=1 (burst 0.7 ms), the I2C yielding between bytes, a blocking 60 us RSSI probe, the pitch search decimated. **Result: 160 s on Mix A and 80 s on Mix B at 100 % decoded, PIO TX stalls flat through eight bursts and 44 trim writes, DAC queue full; margin ~0.7 ms -- not yet listened to by Jacob.** The core is near saturation: per 333 us block the audio loop takes ~190 us, the radio loop ~100 us (deframer ~25 us + ~60 us of async machinery per port read), the DAC feed ~30 us. **Tried and reverted, worth knowing:** moving the audio loop to its own interrupt executor (P2/P3) so logging could never hold it -- with the radio loop on the thread executor the audio executor never returns to thread mode once the audio falls behind the DAC (it is always runnable), the radio loop starves, the input turns to garbage (2 ms BCH decodes) and it never recovers; with the radio loop on P1 above it, the radio loop's per-wake cost (~140 us per executor run) took 27 % of the core and the audio loop fell behind anyway (1940 blocks/s). Preemption itself works (interrupt priorities 0/64/128/192, PRIGROUP 0; a long P2 run had dozens of P1 runs nested). So the layered design needs the radio loop cheaper first (a wake per block instead of per 8 words, less per-return bookkeeping, a word-wise deframer when locked) and a thread executor that gets a guaranteed share; until then everything cooperative on the thread executor with bounded bursts is the working configuration. Next: listen; cut the radio loop's cost and re-try the layering; the rack boots `standard` again (2026-09-28: 100 % decoded, stalls flat; but no CPU headroom from it -- the pack's FEC decode was ~12.6k cycles per block in either mode). **CPU account, measured (2026-09-28, poll-timing wrappers on the pack's two thread-executor futures, nested interrupts included), per 333 us block: audio task ~250 us, radio task ~80 us, idle ~2 %.** Inside the audio task's `take`: keystream 3.7k cycles (AES-128 CTR over the *whole carrier block*, all mixes), FEC 12.6k -> 6.3k after the byte-table syndromes (S_i read off the remainder mod g), tag 6.7k (CBC-MAC over all mixes' bits), unpack 1.6k; the DAC feed and pump interrupts ~40 us. Inside the radio task: deframer 7k cycles per port read (~1.5 blocks), block delivery 2k per block (two 64-byte copies), the rest the async machinery of one wake per port read (with_timeout, select, the ring's critical section). **Consequence for the product: the pack's crypto work scales with the number of mixes on the carrier, not with its own mix** -- it decrypts and authenticates every mix's bytes to check the one tag; a 4-mix carrier would cost a pack ~20k cycles (100 us) of AES per block. Proposed (not decided): per-mix keystream segments and a per-mix tag byte, so a pack touches only its mix (~5 AES blocks whatever the carrier carries); the rack pays 3 more tag bytes per 4-mix block. Until then the pack has no room for a UI, a display or a second radio's deframer. **Stream crypto made selectable (2026-09-28, later): `StreamKind` sha256 / aes128 / chacha20poly1305, announced in the beacon's two spare bits, `stream_crypto` in the rack profile (default sha256).** Measured on the pack (cycles, keystream over 38 bytes + tag over 40): aes128 2.7k + 3.6k; sha256 on the RP2350's hash block 1.8k + 2.2k (the block itself: 680 cycles for a one-block message, 810 for two, ~550 of that fixed setup and readout); chacha20poly1305 (ChaCha20 + Poly1305 under a one-time key, the `chacha20`/`poly1305` crates) 2.3k + 3.9k; the MIDI AEAD crate's ChaCha20-Poly1305 on the same 40 bytes 6.5k, AES-CCM 38.8k. In the running receiver the sha256 kind costs about what AES did (four short digests a block, each paying the fixed setup), so hardware SHA is not the large win; and per-mix tags do not fit the standard block (300 of its 304 bits are used), so the tag stays one byte over all mixes and the pack's crypto scales with the carrier's mixes in every kind (~8k cycles for two mixes, ~2x for four). The measured hog inside "tag" is the bit-gathering (3.7k of 8.1k cycles), and the FEC probe carries gather/scatter too: `copy_bits` word-wise is the next cut (~30 us a block). **Default switched to chacha20poly1305 (2026-09-28, Jacob): constant-time, the MIDI family, one ChaCha20 call covers 64 bytes.** The crates ran from flash and cost 3-4x in situ (pack fell to 86 %); ChaCha20 + Poly1305 are now the crypto crate's own RAM-placed functions (checked against the crates and RFC 8439). In situ on the pack every kind costs more than its boot bench and unevenly: aes128 ~3.7k + 3.0k cycles, sha256 ~4.0k + 4.4k, chacha20poly1305 ~3.0k + 6.9k -- the ChaCha tag ~15 us a block dearer than AES's; suspect SRAM contention with core 1's codec (the RP2350's striped banks), not established. Both ends on chacha: 100 % decoded, stalls flat, queue mean 3.5. **The two cuts (2026-09-28, later):** (1) block layout with each mix's protected bits contiguous (packer splits a group into protected/rest, receiver joins in 64-bit arithmetic): take 141 -> 130 us; the FEC's tables became per-(m, t) statics in RAM (a `Bch` back to 16 bytes -- inline they made a plan 5 KB). (2) radio task 1 016 M -> ~810 M cycles per 20 s (25 % -> 20 % of the core) from a timing tree: no timeout future per port read (a 20 ms stall-watch task), a sync re-entry check, layout/UI locks gated. Recovery: a rack halted mid-stream leaves the pack's chip clocking noise, and a pack without a known period never re-armed -- now START_RX every 100 ms while no period is known; tested with the rack held in its bootloader 12 s (running pack relocks; a pack started in the outage locks on return). The rack's "intermittent boot failure" was `tools/teensy_flash.sh` closing the probe's UART, whose TX then rests low and holds PROGRAM (red LED): the port now stays open through the reboot. CPU now per 333 us block: audio ~250 us (poll-cycle measure, ISRs nested), radio ~65 us, idle small; then the deframer's payload word-wise (7.1k -> 5.7k cycles per read; radio task ~635 M cycles per 20 s, 16 % of the core; Jacob listened after the layout change: clean). Remaining on the radio side: the block delivery copies (2k per block), the per-word `push_word`/`process` overhead, the async layers' future construction; on the audio side the tag's MAC (~7k in situ) and the decode's group joins. **Latency step 1 tried and reverted (2026-09-28):** the receiver split into a queue on core 0 and a decoder on core 1 with the whole decode (keystream, FEC, tag, unpacking, codec) as one job per block (`docs/research/step1_decode_on_core1.patch`). Measured: core 1 275 us per block (55k cycles; the crypto ran ~1.6x slower there than on core 0 -- the MAC 11.3k against 6.9k cycles -- with the codec unchanged at 25k), and the audio task on core 0 still ~260 us of CPU a step, so the pack managed 2 540 of 3 000 blocks a second and the DAC starved. The premise "core 1 has 63 % free" does not hold: the two cores share the striped SRAM and the bus, so work moved across them slows on both sides, and the audio task's own machinery (drain, copies, the send path with the DAC feed nested in it, PLC and probes: ~120 us a step with the take gone) is at least as large as the decode it hands off. The next step is therefore that machinery and the radio loop's async layers on core 0, measured with the timing tree, before any cross-core move; the second-core option stays for the codec alone. **The machinery was the flash (2026-09-28, afternoon).** Four steps, each measured on the running pack (standard mode, per 20 s of 59 820 blocks): (1) the DAC feed is the output DMA's completion interrupt arming the next of six converted-block ring slots, no playback task or executor (block k to channel k % 2, completions counted from INTS1 -- the RP2350's TRANS_COUNT reads the live count, so an armed-but-unstarted channel looks finished; and the HAL's DMA_IRQ_0 handler, priority 0 over every channel, was clearing the flags first); (2) the radio loop as its own thread-executor task (the join polled it on every DAC wake, ~8 kcycles each), no select against the command channel, no timing wrappers, the phy's bench traces behind `RX_TRACE`: 3.92 M -> 3.81 M kcycles, i.e. the async layers were not it; (3) the XIP cache counters (`XIP_CTRL.CTR_HIT/ACC`) showed **580 flash misses a block**: the per-block code does not fit the 16 KB cache, and the boot ROM leaves the QMI at clk_sys/3 (66.7 MHz), ~90 cycles a line, so ~50 kcycles of the ~64 k a block were fetch stalls. Flash at clk_sys/2 (100 MHz, RXDELAY 3, verified by re-reading the image against a checksum): 3.81 M -> 2.86 M (72 % of the core); (4) `.ramtext`: the executor, audio link, audio runtime, block packer, deframer and the board's audio/direct code linked into RAM by mangled name (67 KB) and copied first thing in main: misses 580 -> 0 a block, **audio task 17 kcycles a block, radio 4.7 k, DAC interrupt 0.35 k: core 0 at ~33 %** (from ~95 % in the morning), all blocks decoded, DAC stalls flat. Lessons: measure the cache before the code (the boot-bench numbers were 1.5-2.3x under in-situ for the same reason: the bench ran warm); the RP2350 keeps 150 KB of rack-only codec statics in the pack image (`ENCODER_CODECS`, `RACK_CODECS`) that a role `cfg` would free for more RAM code; core 1's decoder loop is still in flash. With the headroom, the latency knobs of §4.6 are next: the playout lead 12 -> 4-6 blocks and the DAC ring 6 -> 3 slots, then the group-granular pipeline. |
| On-chip antenna diversity | **verified** but preamble-based per packet (§8.5), so unusable on a continuous stream; hence two receivers in the pack | | | |
| Radio configuration | documented property set, generated by WDS, usable as a byte table from Rust | RAIL binary, C only | RAIL binary, C only | documented registers |
| MCU inside | no (host needed) | yes, with I2S | yes, **no I2S** | no |
| Rust path | full: SPI driver in `embedded-hal` like the SX1262 today | none (no PAC, no HAL) | none | full |
| 470 MHz dev hardware | Ebyte E30-400M20S(4463), 425–525 MHz, IPEX, all four GPIOs exposed, $4.67 at LCSC (**verified**); NiceRF RF4463PRO-470 (GPIO0/1 only); Silicon Labs 4463CPCE20C460 460 MHz pico board with SMA, $66.75, 2 in stock at DigiKey, needs the WMB930 motherboard (**verified**) | 433 and 868–915 boards only | RB4272A 470–510 board | few |
| Longevity | Silicon Labs states full production until at least September 2033 (**verified**, product page) | | | |
| Price class | $2–3 | $3–5 | $5–8 | $4–5 |

### 3.4a RF performance versus pro packs, and expected range (estimates, 2026-09-08)

| Parameter | Si4463 (datasheet, **verified**) | Sennheiser EK IEM G4 (**verified**) | Shure P10R+ (**verified**) |
|-----------|------------------|------------------|----------------|
| Sensitivity | −89 dBm at 1 Mb/s 4-GFSK (1 % PER); −98 dBm at 500 kb/s 2-GFSK; ~−92 dBm at 500 kb/s 4-GFSK (interpolated, unverified) | 1.6 µV typ (≈ −103 dBm) for 52 dB S/N, analog FM | 2.2 µV (≈ −100 dBm) |
| Blocking | 79 dB typ at 1 MHz, 86 dB at 8 MHz, measured narrowband (1.2 kb/s, 12.5 kHz spacing) | ≥ 80 dB | > 80 dB |
| Adjacent channel | −69 dB C/I at one 12.5 kHz channel offset; no figure at 850 kHz bandwidth | ≥ 65 dB | > 70 dB |
| Intermodulation | not specified (LNA/PGA AGC "optimised for IM3") | ≥ 70 dB | > 70 dB |
| Image rejection | 40–55 dB at 460 MHz with calibration (fixed-IF, IF = 468.75 kHz); zero-IF mode has no image at a sensitivity cost | not specified | > 90 dB |
| Front end | none on the chip or the E30 module; AGC on LNA + PGA | tuned front end | "precision front-end filtering" + 31 dB active RF gain control |

Reading: on paper the Si4463 matches the pro packs on blocking, is ~10 dB behind on
sensitivity for the same "usable audio" point (digital at 1 Mb/s versus wideband FM at
52 dB S/N), and is 35–50 dB behind on image rejection with no preselector. The wide
channel also has a failure mode narrowband systems do not: any wireless mic that lands
inside our 1.2 MHz carrier is an in-band interferer nothing in the receiver can reject;
only FEC, diversity and channel planning cope with it. Mitigations, all already in the
plan: H4 preselector or switched filters, the coordinator keeping the image frequency
(±2 × IF from the carrier) clear, zero-IF or scaled-IF as a config option, two-receiver
diversity, and the `single_narrow` mode for ~3 dB and a smaller footprint in the band.

Range, link budget at 500 MHz, indoor path-loss exponent 3 (free-space 26 dB at 1 m):

| | `dual` 996 kb/s, ~1.3 MHz | `narrow` 660 kb/s, ~0.9 MHz |
|---|---:|---:|
| TX EIRP (15.236 WMAS) | +20 dBm (100 mW, > 1 MHz) | +17 dBm (50 mW, ≤ 1 MHz) |
| Pack antenna on body, average | −5 dBi | −5 dBi |
| Operating point (sensitivity + 2 dB for clean audio); data-sheet figures are at modulation index 0.33, the mask forces 0.25, so expect 2–3 dB worse until measured | −87 dBm | −89 dBm |
| Gross budget | 102 dB | 102 dB |
| Fade margin with diversity + FEC | 15 dB | 15 dB |
| Body shadowing allowance | 10 dB | 10 dB |
| Allowed path loss | 77 dB | 77 dB |
| **Distance, n = 3 (cluttered club)** | **~50 m** | **~50 m** |
| Distance, n = 2.5 (open hall) | ~110 m | ~110 m |
| Line of sight outdoors, n = 2 | >300 m | >300 m |

The two modes land at the same range because the 3 dB of power the narrow mode loses
under the ≤ 1 MHz rule is what its narrower filter gains back. A G4 or PSM1000 has
roughly 10 dB more budget from sensitivity, which is about twice the distance at n = 3,
though analog FM spends part of that margin sounding noisy before it drops out where a
digital link is still clean. Expect: an entire club or church sanctuary without
dropouts, marginal at the back of a large hall behind a crowd, and the real limit set by
interference and intermodulation rather than distance. These are estimates; step C and
step D measure them.

### 3.5 Why RP2350 as host

- PIO state machines: I2S or TDM to the converters, and external-clocked bitstreams
  for the Si4463's direct mode (TX_DATA_CLK in, TX_DATA out; RX_DATA_CLK and RX_DATA
  in), all on DMA. No other cheap MCU does the second one cleanly.
- Cortex-M33 at 150 MHz with FPU and DSP instructions for the sub-band codec.
- `embassy-rp` supports RP2350 including PIO and has PIO I2S examples (**unverified**
  in this session, known from the ecosystem).
- USB device for config and firmware; no BLE (Pico 2 W adds it via CYW43 if wanted).
- The nRF52840's I2S block is stereo-only and it has no external-clocked bitstream
  peripheral, which is why the T114 stays the MIDI host and does not become the
  audio host. The MIDI product is unaffected.

### 3.6 Why not the EFR32FG25 (revision 1's choice)

- No I2S: the FG25 has 5× EUSART (UART, RS-485, SPI, MicroWire, 3-wire, ISO7816,
  IrDA) and no USART; the I2S mode lives only in the USART block on other Series 2
  parts (**verified**, §11).
- Its OFDM is the Wi-SUN SUN-OFDM PHY in firmware on an internal RISC-V soft modem
  (**verified**). Each packet starts with 4 + 2 training symbols at 120 µs (0.72 ms,
  **verified**) plus a PHY header (~0.36 ms, estimate). A packet cannot be sent more
  often than it lasts, so with a payload fraction `p` the shortest frame period is
  `1.1 ms / (1 − p)`: 1.3 ms for one codec mix, 3.0 ms for four at MCS6. At about
  three periods of latency that is 4–9 ms. Multiplexing more mixes into one packet
  spreads the preamble cost but does not shorten the period.
- In (G)FSK mode it becomes an FG23 without I2S at a higher price.
- The FG23 has I2S and 2 Mb/s GFSK but only through the RAIL C binary, with no Rust
  PAC, and no 470 MHz board; its only advantage over the Si4463 is headroom for a
  third or fourth mix per carrier, which the 2-mix product does not need.

### 3.7 Regulatory reality in the US (verified 2026-09-08 from the CFR text)

This section exists because it changes the band for the first product.

| Rule | What it says | Consequence for us |
|------|--------------|--------------------|
| 47 CFR 74.861(e), licensed wireless audio in 470–608 MHz | 250 mW conducted; **operating bandwidth ≤ 200 kHz**, except a wireless multichannel audio system (WMAS) may use ≤ 6 MHz if it has a mode carrying **≥ 3 audio channels per MHz**; digital emissions per the ETSI EN 300 422-1 mask | A 650 kb/s 4-GFSK carrier is ~500 kHz wide: **not allowed** as a single-channel device. It is why every pro system (EW-D/EW-DX: 200 kHz occupied, verified) runs narrow |
| 47 CFR 15.236, unlicensed wireless audio in the TV bands | 50 mW EIRP; channels built from 25 kHz segments, **max 200 kHz**; WMAS with bandwidth > 1 MHz: 100 mW EIRP; same ETSI mask; only certified devices may be operated | Same 200 kHz wall for unlicensed use. The definition ("converts sound to radio to a receiver to a sound system") does not exclude IEMs |
| 47 CFR 15.247, 902–928 MHz digital modulation | **6 dB bandwidth ≥ 500 kHz**, up to 1 W conducted, PSD ≤ 8 dBm per 3 kHz | Our carrier as designed (~500–700 kHz, 100 mW) fits directly. Certification via a TCB, typically $5–15k per intentional radiator |
| 47 CFR 2.803, evaluation kits | May be sold **only to product developers, software developers and system integrators**, labeled "For evaluation only; not FCC approved for resale", and the transmitter must still meet the technical rules of the band | "Sell it as a dev kit to musicians until we can afford certification" is not a legal path. A TV-band 500 kHz carrier cannot be sold as an eval kit either |
| Kickstarter hardware rules | Working prototype required; no renderings or simulated function | Campaign after H2/H3, not at the dev-bench stage |

**Decision 2026-09-08: the product must live in 470–608 MHz.** 902–928 is rejected by
the maintainer for audio. That leaves two TV-band routes, and the choice between them
is the next hardware decision (R14).

Analog and digital devices get the same 200 kHz operating-bandwidth limit; only the
emission mask differs (Figure 1 analog, Figure 2 digital, Figure 3 WMAS in ETSI EN 300
422-1 V2.2.1). The ATW-3255 is legal because it is an analog FM stereo IEM at ±34 kHz
nominal / ±45 kHz peak deviation with a 53 kHz MPX subcarrier, which lands right at
~200 kHz; 200 kHz *is* the historical wideband-FM channel. Lectrosonics' Duet is the
existence proof that a digital stereo IEM fits the same channel: 8PSK with FEC, emission
designator 200KG7E, 24-bit stereo, 1.4 ms latency, 470–614 MHz (**verified** from
retailer spec sheets). 8PSK at ~150 ksym/s is ~450 kb/s raw in 200 kHz, which after FEC
leaves room for a ~350 kb/s codec. Sennheiser Digital 9000 goes further (uncompressed
24/48 mono in 200 kHz, i.e. 64-QAM class, **unverified**). This is what "pro" means at
the RF level: a high-order linear modem, not FSK.

| Route | Radio | Bandwidth per carrier | Mixes per carrier | Legal basis | Latency (est.) | Cost / effort |
|-------|-------|----------------------:|------------------:|-------------|---------------:|---------------|
| **A. WMAS on the Si4463, `dual` mode** | Si4463 4-GFSK at 996 kb/s (498 ksym/s), inner deviation 62.5 kHz | ~1.3 MHz declared (1.2 MHz at BT 0.4) | 2 stereo (4 audio channels, 3.08/MHz; 3.33 at 1.2) | 15.236 unlicensed WMAS: 100 mW EIRP above 1 MHz, must have a mode with ≥ 3 audio channels per MHz; Figure 3 mask | ~1.5 ms (`lowest_latency`) / ~1.9 ms (`robust`) | cheapest; everything in this plan as written |
| **A2. `narrow` mode on the same WMAS** | same chip, 4-GFSK at 660 kb/s (330 ksym/s), inner deviation 41.25 kHz | ~0.9 MHz declared | 1 stereo (2 audio channels, 2.2/MHz: not a qualifying mode, rides on `dual` existing, R14) | same rule, 50 mW EIRP at ≤ 1 MHz; Figure 3 mask (simulated pass at 0.9 MHz, BT 0.5) | same as `dual` (one stereo block of 24 bytes per 333 µs) | same hardware and firmware; a second radio config table and stream format (220 bits per block); ~2 dB better sensitivity from the slower symbols; six carriers per TV channel instead of three; one transmitter per mix if wanted |
| **B. 200 kHz narrowband, own modem** | I/Q transceiver + DSP (8PSK or 16-QAM at ~150 ksym/s, RRC filtered, FEC) | 200 kHz | 1 | 15.236 at 50 mW, or Part 74 at 250 mW for licensed users; Figure 2 mask | ~2–3 ms (Duet does 1.4) | the pro route: a real modem on the RP2350 or a small FPGA plus an I/Q front end; the same skills the 6 MHz OFDM PHY needs, at 1/30th the sample rate |
| C. 200 kHz on the Si4463 | 4-GFSK at ~100 ksym/s | 200 kHz | 1 | as B | ~3 ms | ~200 kb/s raw → ~150 kb/s audio: Bluetooth-grade stereo. Not the goal |

**What the Lectrosonics Duet is built from (FCC ID DBZM2T internal photos, 2026-09-09).**
There is no "radio chip" to buy. The M2T's RF board has two identical shielded
transmitter chains (one per stereo carrier), each a small synthesiser/modulator IC with
its matching network and filter into an SMA. The audio/logic board has a large QFP
(Lectrosonics' firmware notes reference an FPGA), a codec and the analog front end, and
a Dante module sits on a daughterboard. So the Duet is: FPGA generates 8PSK baseband
I/Q → quadrature modulator with PLL → PA → filter; the pack is the mirror image with an
I/Q demodulator and ADC in front of the DSP. Photos are too low-resolution to read part
numbers. Catalog parts that fill that architecture today:

| Block | Candidate | Notes |
|-------|-----------|-------|
| TX modulator + LO | TI TRF3722 (400 MHz–4.2 GHz IQ modulator with integrated PLL/VCO, ~$10 at volume) or ADI ADRF6720-27 (LO 356–2855 MHz with PLL) | both cover 470–608; constant-envelope no longer applies, so the PA must be linear for 8PSK |
| RX front end | CML CMX994A (100 MHz–1 GHz direct-conversion receiver: LNA with gain control, very-high-IIP2 I/Q demodulator, configurable baseband filters, **98–102 dB blocking** per CML) + an external PLL such as MAX2871/ADF4351 | this is pro-pack selectivity; compare 79 dB on the Si4463 |
| RX front end, alternative | ADL5380 (400 MHz–6 GHz I/Q demodulator, no PLL) | eval board ~$145 |
| Whole I/Q transceiver, 470–510 only | Microchip AT86RF215IQ: 13-bit I/Q at up to 4 MS/s over LVDS, 389–510 MHz and 779–1020 MHz | needs an FPGA for LVDS; stops at 510 MHz |
| Baseband ADC | the TLV320ADC5140 already chosen for audio: 4 channels at 768 kS/s digitise two I/Q pairs (two diversity branches) for a 200 kHz channel (±150 kHz baseband fits under the 384 kHz Nyquist) | one part for both audio and RF baseband on the pack |
| Baseband DAC | any dual audio DAC at ≥ 384 kS/s | rack only |
| Modem DSP | RP2350 (8PSK at ~150 ksym/s, RRC matched filter, timing and carrier recovery, slicer, FEC: order of 50–100 MIPS, one core) or an iCE40/ECP5-class FPGA for the front half | the same software modem, widened, is the 6 MHz WMAS PHY |

This is route B. It is the pro-grade path because the selectivity lives in the CMX994A-class
front end and the spectral efficiency in the linear modem, not because of any single chip.
It is also why those systems cost what they cost.

**Narrow single-mix carriers (added 2026-09-08).** The WMAS efficiency rule is per MHz of
declared bandwidth, so it is really "no more than 0.67 MHz per stereo mix". 4-GFSK
occupied bandwidth is roughly symbol rate plus twice the outer deviation, and with a
constant modulation index both scale together, so halving the air rate to 500 kb/s
halves the carrier to ~0.5–0.6 MHz. One stereo mix at ~324 kb/s with rate-4/5 FEC and
framing is ~440 kb/s, which fits 500 kb/s. This gives a legal **one-mix-per-carrier
mode** with the same latency, ~3 dB more sensitivity (half the noise bandwidth), and
the option of one transmitter per mix that the original design wanted for robustness.
It does not rescue route B: 200 kHz for one stereo mix at this modulation would be
~170 kb/s, which is not decent quality. Two open points go into the R14 inquiry: that a
single stereo link is accepted as a "multichannel" system at all (ETSI defines WMAS as
multichannel PMSE "e.g." three or more channels per MHz; a stereo link is two mono
channels), and that the ~0.6 MHz declared bandwidth is measured the way the mask
expects. The pack must know which mode a carrier uses: the rack sets it, and the pack
scans both symbol rates when it looks for carriers (`PhyCaps` exposes both as configs).

**What an "audio channel" is (R14, now mostly answered).** FCC 24-22 never defines it,
but it says its 3-per-MHz rule "is consistent with ETSI's requirement", and 47 CFR 15.236
and 74.861 incorporate ETSI EN 300 422-1 V2.2.1 by reference. That standard's clause 3
defines **"audio channel: monaural (mono) audio signal"** and defines WMAS as having "the
ability to support three or more audio channels per MHz" (**verified**, ETSI text). Under
that definition a stereo mix is two audio channels, so two stereo mixes in ≤ 1.33 MHz pass.
Shure's marketing counts the same way. This is as far as documents go; a free FCC KDB
inquiry to the OET Laboratory (or the TCB that will do the grant) turns it into a written
answer before H3 is laid out.

**Declared bandwidth is a design knob.** 15.236 gives a WMAS ≤ 1 MHz 50 mW EIRP and > 1 MHz
100 mW EIRP (**verified**). Declaring B ≈ 1.3 MHz for a two-mix carrier keeps 4/1.3 = 3.08
audio channels per MHz, doubles the allowed power, and widens the mask edges. In a 6 MHz TV
channel that is three `dual` carriers at 1.5 MHz spacing (the mask is −60 dB at ±1.3 MHz
from each centre) or six `narrow` ones at 1 MHz spacing, estimates until measured. The WMAS mask
(ETSI Figure 3, **verified** from the rendered figure): 0 dB inside ±B/2, −40 dB at ±B/2
falling linearly to −60 dB at ±B, −60 dB out to ±2.5B, measured in 100 kHz RBW with a peak
detector, relative to total TX power (for B < 2 MHz measure in 10 kHz RBW with a −10 dB
correction). Whether 4-GFSK at 500 ksym/s with BT = 0.5 meets −40 dB at ±B/2 is a step C
spectrum measurement (R15); constant-envelope GFSK means the PA does not spread the
spectrum, which is the one RF advantage route A has over route B. **Simulated 2026-09-10
(`docs/regulatory/wmas_mask_check.md`): at inner deviation 83.3 kHz it does not; the
working assumption is now 1.3 MHz declared with inner deviation 62.5 kHz (3.08 audio
channels per MHz), and `single_narrow` as a WMAS is off the table (see R15).**

**Direct mode, verified from the Si446x API description (AN625):** GPIO functions 16 = TX
data CLK output, 17 = RX data CLK output, 19 = TX data input, 20 = RX data output, 21 = RX
raw data; `MODEM_MOD_TYPE` has independent fields for `MOD_TYPE` (2FSK, 2GFSK, 4FSK, 4GFSK),
`MOD_SOURCE` (FIFO / direct-mode pin / PN generator) and `TX_DIRECT_MODE_TYPE` (synchronous,
required for GFSK). Nothing found states how 4-level symbols are clocked in on one data pin.
**Fallback if 4-GFSK direct mode does not work: "long packet" streaming.** Packet mode with
4-GFSK (the packet handler's `4FSK_EN` does the bit-pair mapping), packets of ~4 ms fed
through the TX FIFO threshold refill, and the receiver in FIFO-direct "infinite receive"
mode with RX data and clock on GPIO. Overhead is one preamble + sync per packet (~1.5 % at
4 ms) and re-acquisition after a fade is bounded by the packet length. Same PIO code on the
host; only the Si4463 setup differs.

**Route B in WMAS-sized channels (noted 2026-09-09).** The 3-channels-per-MHz rule is
modulation-agnostic. A linear modem (8PSK / 16-QAM, 2–3 bit/s/Hz) in the 0.67 MHz a
stereo mix is allowed carries 1.3–2 Mb/s: enough for **16-bit PCM stereo with FEC and
no codec**, which also removes the filter-bank delay. So route B is not only "match
the Duet in 200 kHz"; it is the uncompressed-stereo path. The Si4463 caps at 1 Mb/s
per carrier, so on route A the chip, not the rule, sets the codec budget (384 kb/s
per mix with headers and partial FEC; the rule would allow ~650 kb/s raw per mix).

Route B is not a detour: it is the narrowband version of the wideband PHY (§4.4). The
`Phy` trait does not care; the I/Q front end and modem become one more adapter. The
plan's order is A first because it ships on hardware that exists, B as the phase that
turns the product into a Duet-class one, then the 6 MHz WMAS with 9+ mixes.

A **receive-only pack** is an unintentional radiator under SDoC. "Sell it as a dev kit" is limited
by 2.803 to product developers and does not cover musicians.

### 3.7a UHF bands by country, 600 MHz cellular, one-SKU certification (2026-10-16)

Full note: `OpenStageRF-Hardware/docs/uhf_regions.md`. It was checked against
the regulators' own texts; each item there is tagged verified or inferred.

- **Bands.** 470-608 MHz is the common core:
  - Open in the US, Canada, Brazil, Mexico (case by case) and the CEPT countries checked, and licensed in Japan.
  - Exceptions: Australia (520-694 MHz), NZ (502-606 / 622-698 MHz) and China (470-510 / 630-698 MHz, 200 kHz).
  - Licence-exempt mics are at 806-810 MHz in Japan and 925-937.5 MHz in Korea. No Korean UHF TV-band mic rule was found. India is unknown.
  - 614-698 MHz is mobile in North America (band 71) and still mics elsewhere: EU to 694/703 MHz, Germany 614-698 MHz, Brazil narrowband only.
  - Hardware that tunes 470-698 MHz covers every TV-band mic allocation found except Japan's 698-714 MHz and the EU's 733-758 MHz.
- **WMAS (wideband) is explicitly allowed** in the US (≤6 MHz), Canada (470-608 MHz at 250 mW EIRP, and 657-663 MHz), Brazil (470-608 MHz only, Ato 14158/2025), NZ (510-606 MHz), and under EN 300 422-1 (≤20 MHz, national rules).
  - Not allowed in Japan (288 kHz) or China (200 kHz).
- **600 MHz cellular (inferred from ECC Report 221 and the FG23 datasheet):**
  - Harmless to 470-608 MHz behind a band-split preselector.
  - The 657-663 MHz gap is unreliable when phones are near: a band 71 phone's out-of-band emission lands on the channel itself, and no bodypack filter can separate it.
  - Treat 614-616 / 657-663 MHz as secondary channels that must pass a scan.
  - Pick the low-IF image side per channel.
  - Do not put an always-on high-gain LNA in front of the FG23.
- **One hardware, firmware-locked per region, is certifiable** (§2.944, §74.851(i), KDB 594280, RSS-Gen §4.8, RSP-100 §9.3/§10.3). The region must be set by the factory or a signed key, never by a user menu.
  - Precedent: Spectera tunes 470-698 MHz in hardware. Its US grants (2024-2026) are 15C 473-605 + 660 MHz and Part 74 473-605 MHz, with the region set by licence key.
  - Neither Sennheiser nor Shure documents any band 71 filtering or warning: both say "scan first".

### 3.8 Controllable OFDM

No integrated radio exposes a user-defined OFDM waveform; every one runs a standard
PHY in vendor firmware. Owning the modem means an I/Q front end plus an FPGA:
AT86RF215IQ (LVDS I/Q, 389–510 and 779–1020 MHz, **unverified**), AD9363/AD9361,
LMS7002M, or a TV-tuner IC plus ADC for a receive-only pack. That is the wideband
product, and in this plan it is one more `Phy` implementation (§4.4).

---

### 3.9 Rack inputs: clock source, lock, input slots (decided 2026-09-11)

**One clock per rack, like a console.** Every digital console has a clock-source
setting (internal, AES50 A/B, word clock, …) and derives everything it sends,
Ultranet included, from that one clock; inputs not locked to it are refused, flagged,
or sample-rate converted. The rack does the same:

- `clock_source` (a rack setting with a boot default in the profile, §8): **Internal**,
  the TCXO, or any digital input module that recovers a clock (Ultranet A/B, AES50,
  StageConnect, Dante, word clock in). The analog ADC and the Si4463 reference both come
  from one clock generator (CS2100 / Si5351 class, or the ADC's own PLL plus a
  30 MHz output) locked to the selected source, so **when the rack slaves to a console
  the air rate follows the console** and the pack follows the air (§4.6). Internal is
  the TCXO through the same generator.
- **Lock indicator per digital input**: each receiver reports lock (the AES3 receiver
  chips have an error/lock pin; A²B and Dante modules report over their control bus);
  the UI shows it next to the input in the channel picker and in the status bar, and the
  router treats an unlocked input as silence. Two inputs from the same console
  (P16 port and a P16-D, Ultranet and AES50) are synchronous by construction; inputs from
  a second console are not, and the rule is that they are silent until either the
  operator chooses them as the clock source or a rate converter is in the path.
- **Rate conversion only where it is cheap**: the router uses at most four channels, so
  a software asynchronous rate converter on the routed channels of a foreign-clocked
  input is a small per-channel cost; converting all 16 channels of an Ultranet stream
  is not offered. The converter exists (`core/audio::rate`, §4.6): today it wraps a
  whole capture (`Matched`), so the routed-channels-only form is a later refinement,
  and the tracked ppm it reports is the "sync" half of the lock indicator. A hardware SRC (SRC4392 / AK4137 per pair) is the fallback if the
  RP2350 budget says no once the codec is measured.

**Input slots.** Every input, analog included, is a pluggable module behind one
contract, the way a console's expansion card slot works (the X32's card is a TDM bus
plus control). **One module size, and the half-rack has two slots** (decided
2026-09-11, replacing the one-full-slot version of the same day): a slot is ~55 mm of
rear panel, enough for two combo jacks (a stereo analog module), two RJ45 (Ultranet in
+ thru; Dante) or two XLR (StageConnect in + chain), so every known digital format fits
and the only thing a half slot cannot hold is four analog jacks — which is simply two
analog modules. The half-rack is therefore four analog in, or a console feed plus a
local stereo input (click, talkback, laptop), with one analog module SKU to launch; the
IEM 4 pair has four slots and the wideband 1U has four across its full-width panel.
Two 55 mm cutouts are the same ~110 mm the four combo jacks were, so the rear panel
still holds them plus one antenna (two for the `narrow` twin-transmitter build),
Ethernet, USB-C and DC in a half-rack width — the Lectrosonics Duet's rear panel (four
combo jacks, two Dante RJ45, Ethernet, two antennas, DC) shows that width works,
tightly. The mechanical work the single slot avoided is a fixed cutout, one
board-to-board connector and a captive mounting, once. One slot carries: up to two TDM/I2S data lines in, bit and frame clock (direction set by
whether the module is the clock source), a recovered master clock out from the module
to the clock generator, a lock line **[Withdrawn by D78 (2026-10-23): no lock line; a module reports lock over I2C and raises nIRQ]**, I2C for control and an ID EEPROM at a fixed
address (HAT-style) so firmware discovers the module and its channel count at boot,
reset, 3.3 V and 5 V. The analog front end is a module like any other (2× combo jack +
stereo ADC), which keeps the ±15 V and phantom rails off the main board; two of them
are clock slaves of the same generator, the ordinary case. Firmware side each module
type is one `ChannelSource` (`core/audio::input`); the boot discovery builds the tuple,
the channel space is numbered slot by slot, and the router is unchanged.

**Bidirectional slots and capacity (2026-09-11, lanes revised the same day).** The
wideband unit carries mics and instruments back from the packs as well as mixes out to
them (Spectera does the same: one bidirectional carrier, one 1U), so audio has to leave
the box too. The connector therefore carries **four TDM lanes in and four out**, each
TDM-8 (12.288 MHz bit clock) or TDM-16 (24.576 MHz) as the module declares, so one slot
reaches 64 channels each way; the module EEPROM declares its channel counts and lanes,
modules populate the lanes they can drive, and **hosts wire the lanes they can
consume**: the RP2350B half-rack takes two in and two out per slot (PIO samples several
lanes in one state machine since they share a clock), the wideband unit's FPGA takes all
eight. A mirror-image output router maps received mic streams onto slot channels.

**The module chooses what it streams.** The router on the host only ever uses a few
channels, while Dante and AES50 sources hold 48–64, so the module's I2C register map
lets the host say "source channel X into lane L slot S"; small modules stream
everything with an identity map (Ultranet's 16 fit two TDM-8 lanes, analog is two
channels), and Dante already works this way (the module's TDM output is what the
operator subscribed in Dante Controller). The cost is live meters in the picker only
for selected channels on a big module; names and numbers for the rest.

**Input gain.** Analog modules carry a per-channel programmable gain in the ADC (the
ADC5120/5140 family: 0 to +42 dB analog plus a digital volume), set over I2C, default
0 dB with +4 dBu nominal sitting ~18 dB under full scale; digital inputs arrive at the
console's level and are passed as they come. On top of both sits a per-input **digital
trim** in the router (±12 dB, default 0), so a quiet analog source next to a hot Dante
feed can be levelled without touching the console — the same model as the input level
menus on the Audio-Technica and Lectrosonics transmitters. Gain and trim persist per
input channel (a small blob key beside the routes); the picker's meters read after
trim so what is shown is what the mix hears.

**Meters for channels the host does not receive.** A module with more channels than
its wired lanes (Dante, AES50 on any host; Ultranet on a one-lane host) keeps a peak
per channel in an I2C register block, refreshed ~20 times a second by whatever runs
the module (the Dante module's host CPU, the AES50 FPGA). 64 channels × 1 byte × 20 Hz
is ~1.3 kB/s, a few percent of a 400 kHz bus, so the host reads all of them while the
picker is open and at a lower rate always, for the control API's meters (§3.10).
Ultranet and analog modules have nothing to compute: the host receives every channel
and meters them itself.

**Half-rack lanes.** The IEM half-rack transmits at most four channels and receives
none, so it wires **two lanes in and none out** per slot: two lanes so an Ultranet
module's 16 channels are all visible with meters without module-side metering, none
out because there is nothing to send back. Five GPIO per slot (two lanes, bit clock,
frame clock, lock).

**No LVDS.** 24.576 MHz single-ended CMOS over a board-to-board connector and a few
centimetres of trace is routine; LVDS costs two pins and a transceiver per signal at
both ends. Rule: modules are mezzanines stacked on the main board, not cabled. Slot
connector: 4 + 4 data, bit clock, frame clock, master clock out, lock, I2C, reset, 3.3 V
and 5 V — a 2 × 10 header. Capacities:

| Slot format | In | Out | Enough for |
|---|---:|---:|---|
| 2 lanes wired × TDM-8 (half-rack host) | 16 | 16 | one Ultranet port; a 4-mix half-rack many times over |
| 2 lanes × TDM-16 | 32 | 32 | **one WMAS carrier**: ~16–32 mono mixes down plus up to 32 mono mic links up (the planning figure, from Spectera's published 32 + 32 per 6 MHz — our own carrier's count is set by the wideband PHY design, R12) |
| 4 lanes × TDM-16 (all wired, the wideband host) | 64 | 64 | AES50 (48 × 48), a Dante Brooklyn 3 (64 × 64), two carriers |

TDM-16 is ordinary for the converter and bus chips (ADC5140, CS42448, AD2428) but
tight for the RP2350's PIO: 24.576 MHz is ~6 system-clock cycles per bit at 150 MHz
against the four instructions the edge-driven I2S program spends per bit, so it is a
capability a module declares, exercised by the wideband unit's FPGA host, and on an
RP2350 host only after a logic-analyzer check (or at a 200–250 MHz system clock).
Half-rack modules are designed for TDM-8; more lines, not a faster clock, is how a
card grows on those. Slot connector layout rule: matched lengths, series termination
and a ground pin between the clock and each data line.

So every card fits a single slot once all four lanes are wired: Ultranet, StageConnect
(32 × 32 on the AD2428), any Dante module and AES50 alike; on a half-rack host with two
lanes wired, a big card simply exposes 16 of its channels at a time through the
selection map. Ultranet is output-only from the console and cannot carry mics back; a stereo
analog **output** module (2 XLR + DAC) covers the X32 owner there. Modules in
view:

| Module | Channels | Receiver | Status |
|---|---|---|---|
| Analog stereo | 2 | TLV320ADC5120 (the 2-channel member of the ADC5140 family; same low-latency decimation filter expected, **unverified** against its own datasheet) or a TLV320AIC3104, TDM | H0/H3, the launch module |
| Ultranet in + thru | 16 | one AES3 receiver chip per pair (WM8805 / AK4118 / DIX9211: each pair is AES3 at 192 kHz carrying eight 48 kHz channels, block-start marks channel 1 — **verified** from Nöding's published analysis and the HyperNet build); thru = buffered repeat of both pairs, no software; a PIO decoder (pico_spdif_rx does 192 kHz on RP2040) is the later cost-down | H6 |
| StageConnect | 32 (bidirectional) | **A²B**, Analog Devices AD2428 transceiver with TDM out and I2C control; the OpenMixerProject/StageConnect Arduino library (GPL-3, published with Music Tribe's permission) documents the discovery and configuration sequence — **verified 2026-09-11** from the repository description, the register-level detail is not yet read | later; Jacob's X32 has no StageConnect port |
| AES50 | 48 | 100BASE-TX physical layer with its own framing and clock pairs: FPGA territory, not an RP2350 PIO job; every AES50 console in the target range also offers Ultranet (X32/M32 P16 port, S16/S32 Ultranet out) | wideband product only |
| Dante | up to 64 | Audinate Ultimo / Brooklyn module (I2S/TDM out, licensing agreement required — unverified terms) or AES67 on a Linux SoC | later |
| Analog stereo out | 0 in / 2 out | DAC + balanced drivers, 2 XLR; mic returns for a console without a bidirectional digital input | with the wideband 1U |
| Word clock in | 0 | BNC to the clock generator | with the 1U |

**Pin budget (2026-09-11).** Per slot the half-rack MCU sees five GPIO — two TDM lanes
in, bit clock, frame clock, lock; no lanes out on a transmit-only unit — and uses one
PIO state machine; the recovered master
clock goes to the clock generator, and the ID EEPROM and reset ride the shared I2C. The
half-rack with display (6), joystick (5), two Si4463 (9 plus 4 direct-mode, for the
`narrow` twin build), two slots (10), Ethernet (3, §3.10), I2C (2) and one clock output
is ~40 GPIO: more than the RP2350A's 30, inside the **RP2350B's 48** (same silicon and
firmware, 10×10 mm package — the Waveshare RP2350-PiZero on the bench is an RP2350B).
Slack if needed: an encoder instead of the joystick, chip selects on the expander, nIRQ
unused in direct mode. PIO: two direct-mode transmitters plus one capture per slot is
four of twelve state machines. The wideband 1U's four slots are 20 lines, which its
FPGA takes directly, or an RP2350B host still has room.

**Clocking with many slots.** The rule does not change with the count: one clock
source, every module locked to the generator or to the same console, and a foreign
clock through a rate converter. On the half-racks the converter is software on the
routed channels only (at most four). On the wideband 1U up to 32 routed channels could
be foreign-clocked, so there the converter is per slot in the FPGA, where it is a small
fixed block per channel and the channel count stops mattering; Dante and AES50 modules
can also be made clock followers of the rack, which leaves only Ultranet and
StageConnect as always-master sources, and those come from one console.

The first product ships with two analog modules; the slot contract is what lets the
same board take the Ultranet module without a respin, and the `clock_source` setting
exists in the firmware from day one. Firmware supports any number of slots (the router
takes a tuple of captures), so the four-slot units need nothing new.

### 3.10 Remote configuration: Ethernet and USB, no Bluetooth (decided 2026-09-11)

What Shure Wireless Workbench, Sennheiser WSM and Spectera LinkDesk are: a desktop
application on the venue network that discovers every rack unit, shows RF health and
audio levels per link, sets frequencies and names, coordinates the band and updates
firmware. The packs are never on the network; the rack relays their state.

- **Transport.** The RP2350 has no Ethernet MAC. The rack gets a **WIZnet W5500** on
  the display's SPI bus with its own chip select, interrupt and reset (3 GPIO, counted
  in the §3.9 budget): hardware TCP/IP offload, 10/100, ~$3, the part on
  WIZnet's own W5500-EVB-Pico2, and supported by `embassy-net-wiznet` on the
  `embassy-net` stack we already build against. Throughput of a few Mb/s over SPI
  is ample for control, monitoring and firmware images. The USB-C port carries the
  same IP stack as a USB network device (CDC-NCM/ECM through `embassy-usb`), so a
  laptop on a cable and a laptop on the venue switch talk to the same service; USB
  also stays the no-network fallback for firmware (BOOTSEL UF2). PoE (an 802.3af
  module) is a later option for installs. **Verified compiling 2026-09-11**
  (`profiles/pico2_net_spike`): `embassy-net` 0.9.1 with `embassy-net-wiznet` 0.3
  (W5500 on SPI0 with its own CS/INT/RST, DHCP) and `embassy-usb` 0.6's CDC-NCM class
  (static 192.168.7.1/24) as two stacks on the RP2350 against `embassy-rp` 0.9, each
  with a TCP responder; the only friction was matching `embedded-io-async` 0.7 for the
  socket traits. Footprint of the whole spike: 118 KB of flash and 39 KB of RAM, of
  which the two stacks' packet queues (four frames each way per device at 1514 bytes)
  are ~24 KB; the audio profile is 524 KB / 40 KB for comparison, so both fit the
  RP2350's 4 MB / 520 KB with room. Not yet run: no W5500 on the bench.
- **Service.** One control API on the rack: discovery by mDNS, a documented
  request/response and event protocol (JSON over WebSocket or a small binary
  framing — decided when the first client is written), and the rack's own web page
  served from flash for the no-app case. Everything the front-panel UI can do is a
  call on this API, and the front panel is one more client of it, so there is one
  settings model (`apps/ui_runtime` persistence) and no second path. Per-pack state
  (RSSI per branch, battery, mix, lock, concealment counts) arrives over the step H
  return slot and is republished as events. The rack can scan the band with the
  Si4463's RSSI (`scan via RSSI` in step E) and report a spectrum plot the way WWB's
  scan does. Bulk firmware update of packs over the air is a later item on the same
  return slot.
- **No Bluetooth for now.** R7 stands: the RP2350 has no radio for it, the Pico 2 W's
  CYW43 or a sidecar would add cost and a second stack for a phone app that can equally
  talk to the rack over IP. Revisit when a phone app is actually wanted.
  **Re-checked 2026-10-09 (Jacob): still no Bluetooth, and no Wi-Fi access point.** Pros put the
  rack on the same wired network as the mixer, which Ethernet already covers. Bluetooth would
  add a product qualification fee of $12,000 per product (Bluetooth SIG fee schedule effective
  1 March 2026; $8,000 for the first one a year as a $3,500/yr Contributing Adopter), due even
  with a pre-certified module, and turn the receive-only pack into a transmitter for certification.
- **Packs.** No network hardware. Pairing, mode, mix and labels flow over the air
  (beacons and the pairing design S1); telemetry back over the return slot.

### 3.11 Products (2026-09-12)

| Product | What it is |
|---|---|
| **IEM 2 rack** (half-rack) | 2 stereo mixes on one carrier, **ships with 2 analog input modules**, display, Ethernet + USB |
| **Pack** (diversity) | two receivers, display, headphone amp, battery |
| Rack + 2 packs | the entry system (1 radio) in one box |
| **IEM 4 rack** (half-rack) | one rack, second radio fitted: 2 radios → 4 stereo mixes / 4 packs (D40/D41) |
| Rack (2 radios) + 4 packs | the full 4-pack system in one box |
| Second-radio upgrade kit | adds the 2nd radio card (+antenna) to an IEM 2 rack in the field, 2 → 4 packs; both sockets are already on the board |
| **Mic / instrument RX rack** (half-rack) | 2 radios = antenna **diversity** on up to **2 uplink channels** (D43), display, Ethernet + USB, output-module slots |
| Bodypack transmitter (lav / instrument) | the pack with a mic preamp instead of a headphone amp; **1 radio** (TX) |
| Handheld transmitter | machined body, standard capsule thread so users fit their own; **1 radio** |
| Plug-on XLR transmitter | for a wired mic or a stage box return; **1 radio** |
| _Input / network modules (add-ons, any host):_ | |
| Analog input module | 2× combo jack → ADC5120 (~120 dB), on a plate; **2 ship included in every IEM rack** |
| Analog output module | 2× balanced XLR out from a PCM1794A DAC (127 dB) + OPA1612 I/V; the mic RX rack's outputs |
| Ultranet input module | 2× CS8416 from an RJ45 + buffered thru |
| AES50 / AES67 network module | ECP5 FPGA, dual RJ45, gateware-defined line; **double-width** card |
| Dante network module | Audinate Ultimo, dual RJ45; **double-width** card |
| **Wideband 1U** (the WMAS system) | 8–16 stereo mixes on one carrier, mics back, four slots, FPGA |

Radio count is a build option, not a licence (D41). Both radio sockets are on every rack; the entry
SKU ships one radio (2 packs), the IEM 4 ships two (4 packs).

**Frequency follow and IR sync (added 2026-09-12).** Changing the rack's channel
retunes its own radio only today (packs are manual). Two additions, both before
the first product: (1) **follow**: on a channel change the rack keeps transmitting
its beacon on the old carrier for a few seconds with a *retune* field (new
frequency, key fingerprint) so every keyed pack moves with it, then switches; a pack
that misses it falls back to the last-known channel and the operator's Scan; (2) an
**IR port** on rack and pack for the first contact — channel, key fingerprint and
the pairing salt (S1) over a one-second infrared blast, the way PSM and Axient do
it — so pairing needs no network and no menu on the pack.

**Keyed auto-scan (added 2026-10-09, Jacob).** Follow only reaches packs that are on. A pack that
powers on and hears nothing on its stored channel sweeps the band by itself instead of waiting
for the operator's Scan: the rack's last few channels first, then the whole tuning range
(470-663 MHz in carrier-width steps, ~150 positions, an estimated 1-2 s for RSSI plus sync per
position, untimed), accepting only a beacon whose authenticated key fingerprint is its own rack's,
so neighbouring racks are skipped. No rack change: its beacon already identifies it. IR sync
stays for first contact (pairing a new pack, moving a pack to another rack); the rack's IR LED
pin is reserved (GPIO_AD_12, `tools/imxrt1176_pins.py`), the pack needs an IR receiver and a
case window.

**Design rules for follow, auto-scan and IR (2026-10-10).**
The retune field carries no switch time, delay, countdown or channel list; the hold time is the
rack's own. The pack acts only on a verified beacon with its own fingerprint, plays on until the old
carrier is gone, then moves both radios together, and never transmits. "The rack's last few channels"
is the pack's own history (cleared on re-pair), not a list the rack sends. IR pairing runs above
9600 baud and the pack keeps one pairing (no rack menu, no lock). Not planned: the two pack radios on
different frequencies, automatic channel choice, automatic interference-triggered switching.

**Follow built, host simulation only (2026-10-16, branch `mix-move`).** Both follows ride in band in
a window of their own (`osrf_audio::control::FOLLOW_BITS`: 104 control-bit periods every 1.2 s, in a
beacon cycle no labels layout uses, so beacon and labels keep their rates), as a tagged payload
(`control::Announcement`): a whole-carrier retune `{new frequency, key fingerprint}` and, with the
operator's "packs follow", one mix moving to the rack's other carrier `{mix id, new frequency, key
fingerprint}`. Rack: `TxPump::schedule_retune` /
`schedule_mix_move`, a rack-local hold (`FOLLOW_HOLD`, 4 s, never sent), then `apply_follow` (the
announcement stops, the mix leaves this carrier's labels in the same period it starts on the other
one). Pack: `osrf_audio::follow::Tuner` (store, play on, move both radios once the carrier is gone or
the mix is gone from the verified labels) and `RxAudio`'s `Retune` /
`MixLeaving` / `MixLeft` events; `apps/audio_link` runs the tuner in radio A's task and the rack image
takes `RackCommand::Retune`. The control API has `move_mix` with `follow`. Simulated (`runtime/audio`
`sim_follow`): audio back ~0.07 s after a whole-carrier switch, ~0.29 s after a mix move (two stereo
mixes; the new carrier's labels interval dominates). Not on a radio yet; no two-carrier rack image;
the pack's sweep raster and keeping the stored frequency in flash are not wired on the boards.
Jacob, 2026-10-16: the stream key is the rack's (both carriers, a salt each; `/system/key_fp`); the
announcement stays its own in-band payload, not a beacon field; a pack is held to the
transmitter (key and salt) it keyed to, so a search after a loss never takes the rack's other carrier
by itself (released only by a verified mix-move announcement or the user's own pick; simulated:
`sim_follow::a_missed_retune_finds_its_own_carrier_never_the_other`). On the Teensy images the
follow's cold code and the USB logger's crates run from OCRAM (`.osrf_cold.*`, `build.rs`
`cold_code_to_ocram`), never from flash, which the walk trace programs while audio runs.

**IR pairing hardware (2026-10-16, Jacob: "definitely pairing/key button, i assume clicking it will
activate the ir blaster and then you put a pack next to it").** Requirements now in the hardware repo
(`design_review_package/REQUIREMENTS.md` "IR pairing", `CONTRACTS.md` section 5, `MECHANICAL.md`):
- *Rack:* a dedicated momentary pairing (key) button beside the IR LED on the smart front panel, read
  by the panel MCU and sent to the SoM as an input event; a visible "pairing" indicator. A press opens
  a pairing window (length TBD, for example 30 s) in which the rack repeats the ~1 s blast; a second
  press or the timeout closes it, and the rack never blasts outside a window. The web interface's and
  the app's Pair button do the same. The rack shows "pairing", never "paired": the pack sends nothing
  back, so only the pack's display confirms.
- *Rack LED:* IrDA SIR at 115.2 kbaud (19.2 k / 38.4 k fallbacks), no carrier, so a 5 mm
  high-speed IrDA-band LED (850-900 nm, candidate Vishay TSHF5410, 890 nm, 10 ns), not a 940 nm remote
  LED, on the panel board on J8 pins 14/15 (anode from 3.3 V through the mainboard's 47R: about 35-40 mA
  per pulse, estimate).
- *Rack drive (updated 2026-10-16, Jacob: the smart panel's CPU, likely an RP2350, could drive it):*
  preferred, the panel MCU owns the LED: its own FET sinks the cathode (pin 15) and a PIO state machine
  makes the SIR pulses (the RP2350's UARTs have no IrDA mode, its datasheet section 12.1). The SoM asks
  for each blast over the panel I2C with the rate, the blast length (at most ~1.2 s) and the frame (at
  most 64 bytes, built by the SoM, opaque to the panel); the panel starts within 10 ms, holds the bit time
  to +-1 % and the 3/16 pulse to +-10 % (targets), reports "blast done", stops at the end of each command,
  never blasts on its own (a button press is only reported), and keeps the key material in RAM for the
  blast only. The SoM keeps the pairing window and repeats the command about once a second. A panel
  declares this IR capability at start-up; then the SoM holds IR_LED low. For a panel without an MCU the
  mainboard's drive stays: 2N7002 on IR_LED = GPIO_AD_12, SO-DIMM 79, on the same cathode; that pad has
  no LPUART (ALT11 FLEXPWM2_PWM2_X, ALT8 FLEXIO2_D12), so there the pulses come from the PWM, FlexIO2
  or a timed GPIO (not written; FlexIO2 also carries the radio data ports). Panel I2C protocol not
  written yet.
- *Range:* pack held 10-30 cm in front of the LED (target); not meant to reach across a room.
- *Payload (2026-10-16, Jacob: "ok add that to the ir spec, i think we're clear enough on it"):*
  `{channel/frequency, key fingerprint, salt, mix id}`, the mix id being the stable 6-bit id of labels
  format 4 (1-63, 0 = none; `mix-ids`, merged into next), never a position, name, profile or list. About 12 bytes (24-bit
  fingerprint, 32-bit salt, at most 4 bytes of channel, 1 byte of mix id), so the frame stays within the
  64-byte blast command; the IR frame format is not written yet. The mix selected on the rack's idle
  screen when Pair is pressed decides the mix id and which radio's channel is sent (the radio carrying
  that mix); a mix's Pair in the web interface or app does the same for the mix picked there. A per-radio
  Pair in the web interface blasts that radio's channel with mix id 0, not the selected mix (which may be
  on the other radio); the pack then opens its mix picker on that carrier. The pack stores `{channel, key,
  mix id}` as its one pairing, replacing the previous one completely (also one from the same rack's other
  radio), applies the mix once at pairing as its user's pick made at the rack and its own
  picker overrides it later; if the carrier's verified labels do not list the mix it shows so and waits
  for its user, never searching the other carrier.
- *Pack:* a receive-only IrDA SIR receiver behind an IR-transparent window, no IR transmitter; one pairing, each replaces the previous. Part not chosen. The pack CPU stays
  the i.MX RT1062 (2026-10-16, Jacob: "pack cpu we are sticking with 1062"; D50), and its LPUART decodes
  SIR in hardware (2.4-115.2 kb/s, MODIR[IREN], STAT[RXINV] for the receiver's polarity; RT1060 RM rev. 3,
  49.3.7, read 2026-10-16), so the receiver goes to an LPUART RX pad and no timer-capture decoder is
  needed.
- *Bench:* LED current and range, the panel's pulse timing and the RT1062's SIR decoding wait until Jacob
  has IR parts.
- *Open:* the button hole is not yet in the chassis model. (Which carrier's channel a two-carrier rack
  blasts is settled by the payload bullet above: the one carrying the selected mix.)

### 3.11 Firmware updates (proposed 2026-09-13, D14)

**What the user sees.** The configurator (§3.10) shows one version per rack unit and
offers one update. It uploads one bundle; the rack does the rest and reports progress
per component (rack, radio card A/B, packs as they come into range, modules with
firmware). Nothing needs a bootloader button, a drive letter or a specific order.

**The bundle.** One file: a manifest (bundle version, per-component image versions,
hardware revisions each image accepts, the slot contract revision) plus the images,
signed as a whole. The rack refuses a bundle whose signature or hardware list does
not fit. Downgrades are allowed (a bundle is just a version), so a bad release is
recoverable by the same path.

**The rack.** The W25Q128 holds two application slots plus the bootloader and the
persist store. The bootloader picks the slot marked active, starts it, and the image
must confirm itself within a timeout (after the radio and audio path are up) or the
bootloader reverts to the other slot on the next reset, which the watchdog forces.
The active image is never overwritten: the new one goes to the inactive slot, so a
power cut mid-write costs nothing. Settings live in the persist store with a schema
version; an image migrates forward and never touches fields it does not know.

**Radio cards.** Today they carry no firmware (the Si4463 is configured by the
host). If a card gets its own RP2350 (§4, per-carrier codec), it runs the same
bootloader with two slots in its own flash, takes images from the host over the
card's lane, and reports its version on the same lane; the host treats it as a
component of the bundle. The RF configuration stays a fixed table in the host's
signed image, which is what the modular grant is about.

**Packs.** Over the air from the rack, block by block into the inactive slot while
audio keeps running (an update transfer uses spare block capacity or a maintenance
mode), with the same confirm-or-revert; or over USB-C from the configurator for a
pack that is not in range. A pack on an older firmware still receives audio: the
stream format is versioned in its header and a rack keeps the previous format for one
release.

**Modules.** The slot contract (rev G, a Samtec MEC1-130 edge card; was rev F DIN 41612) carries I2C, reset, a presence pin and two
GPIO. A module with firmware (an AES50 FPGA card, a future DSP card) exposes a small
I2C bootloader protocol behind its ID EEPROM: the host reads the ID and version,
holds reset, streams the image over I2C (slow, minutes for a large bitstream, which
is acceptable for something done once per release) or over one audio lane repurposed
during the update, and the module confirms from its own A/B store. Modules without
firmware (analog, Ultranet) only carry the ID EEPROM. Dante is updated through
Audinate's own mechanism, which the configurator links to rather than wraps.

**Open source and custom firmware.** Everything above is in the repository; the
signing key is not. Signing exists so a unit only installs what its owner chose, not
to keep owners out: a user who builds their own firmware signs their own bundle with
their own key and tells the rack to trust that key once, over USB (the same step
first provisions a rack that has never seen a bundle), after which their bundles
install exactly like stock ones. Reverting is the same path in reverse: a stock
bundle installs over a custom one, and a third, read-only **factory slot** in flash
holds the last stock image the unit shipped or was updated with; holding the power
switch at boot restores it, so no custom build, however broken, needs a debug probe
to undo. Packs, cards and modules with firmware get the same two slots plus the
factory copy where their flash allows it (the RP2350's own ROM USB bootloader is the
last resort on any of them).

### 3.12 Board changes before the next revision (consolidated 2026-09-14)

Every hardware change decided this session, by board; each item names the
decision that drives it.  This is the checklist for the next PCB spin.

**Mainboard (half-rack):**
- **Radio slots -> 2x cellular-size M.2 (3042, 30x42) (D27):** replace the two
  M.2 2230 sockets with two 3042 sockets (move the stand-offs out, widen the
  card area) to take the castellated-radio-card module on its 3042 carrier.
  **[Superseded by D27c: the carrier is M.2 2242 key-B (22x42), not 3042 --
  the module keeps its own u.FL, so 30 mm was wasted width; done on the
  mainboard relayout.]**
- **Slot connector + audio lanes (D26):** move the slot to the **3-row (48-way)
  DIN 41612** -- same 54 mm body as today's 32-way (middle row populated), one
  connector for both the half rack and the 1U -- carrying a symmetric fixed
  **4-in/4-out** lane field (IN0-3/OUT0-3) with a ground beside every lane on row b.
  Each host wires the subset it processes (half rack 1-2 each way, 1U all 8);
  modules pack channels lowest-lane-first for forward/backward compatibility.
  **[Superseded by D33: the slot is a Samtec MEC1-130 60-position edge card
  (58 contacts), not a DIN 41612 -- a 3-row DIN carrying 48+ contacts is
  76-81 mm wide and does not fit the 60 mm card. The lane field/compat rules
  above still hold, carried on the edge fingers.]**
- **Half rack is Si-only now (D21):** the radio-slot **audio port, HS pairs and
  REF_CLK stay reserved but NC** — do *not* route them, do not reserve the
  spanning-card area, do not upsize the radio-slot power.  Wire only what the
  Si radio needs (SPI, direct-mode data/clock, control) plus the debug pins.
  All the wideband-only routing/power/mechanical work (audio-to-slots, the 12
  HS pairs, the two-slot spanning contract, ~13 W slot power) is on the **1U**
  mainboard, not here (D19 → D21).
- Add **external QSPI flash (16 MB)** for A/B of the mainboard image plus
  signed-bundle staging; 2 MB internal is not enough with an FPGA bitstream in
  the bundle (D14). **[Superseded by D39: 64 MB QSPI NOR (code XIP + A/B +
  official modules + recovery + config) + bulk storage, not 16 MB; D45
  makes the bulk tier an internal microSD socket, not eMMC.]**
- Add the **universal JTAG/SWD debug connector** (6-7-pin JST-SH: TCK/SWCLK,
  TMS/SWDIO, TDI, TDO, nRST, GND, VTref) (D20).
- Bring a **firmware-programming path to every module slot** (bootloader over
  the slot's config bus for MCU modules; SPI config-flash write for an FPGA
  module) and an **inter-processor programming link** if the board has more
  than one processor (D18).
- **Audio grounding/supplies:** one unbroken ground plane, the analog front
  end in a corner with no digital return path under it, the buck and its
  inductor away from the converters (D16).
- **Still to decide (Teensy/Nucleo eval):** processor — H7 + RP2350, one
  i.MX RT, or 2x RP2350; if the chosen chip's built-in Ethernet is used,
  drop the W5500 (D17 consequence, R20). **[Resolved by D40: the rack CPU is
  the i.MX RT crossover MCU (prototype RT1062/Teensy 4.1, target RT1170); the
  pack stays RP2350. FlexIO clocks the multi-radio direct-mode bitstreams; the
  chip's GbE lets the W5500 be dropped on the rack.]**

**Radio card (M.2 2230; rev B otherwise done):**
- Add the **debug connector** (D20).
- Extend the **ID EEPROM** to carry the interface (contract) version and the
  minimum interface version it supports, not just type/id (D18).
- (AUD_*/HS/REF_CLK are already reserved in the pinout, D17/D19 — no card
  change, only the mainboard routing above.)

**Analog input module (rev B):**
- **XLR pin 1 / TRS sleeve to chassis**, not signal ground (AES48), so a
  mains-powered console cannot push current through the audio ground (D16).
- Give the ADC its **own AVDD from a dedicated LDO off the slot's 5 V**,
  ferrite after it; rev A fed AVDD through only a ferrite from the digital
  3.3 V, which passes the buck's switching noise (D16).
- Extend the **ID EEPROM** with the interface-version fields (D18); add the
  **debug connector** only if the module gains an MCU or FPGA (D20).

**Pack:**
- **Headphone amp:** set the codec's short-detect threshold for the IEM
  impedance it drives, or use a dedicated amp with its own limiter; the
  driver's 75 mA default muted a channel with hot in-ears (bench, D16).
- **Audio grounding/supplies:** a separate LDO for the DAC and headphone amp,
  star ground at the jack, USB-C charge-only or ground-isolated while playing
  (D16).
- Ensure a **solid codec MCLK and supply**: the bench needed a bit-banged
  I2C because the RP2350's hardware I2C hangs when the codec NACKs on a
  marginal clock/supply (bench finding).
- Add the **debug connector** (D20); size its **QSPI for its own A/B** (D14).

### 3.13 Board / module order-readiness (2026-09-15)

Where every board stands and what's between it and a PCB order.  **Nothing is
order-ready today:** the D26 slot-connector change alone (2-row 32-way ->
3-row 48-way, 4-in/4-out) forces a re-place-and-route of the mainboard and
both input modules, and the mainboard also carries the D14/D16/D18/D20 changes
and the still-open processor choice (R20).

| Board | Layout now | Blocking changes | Re-P&R | Order-ready |
|---|---|---|---|---|
| Half-rack mainboard | rev A, placed + routed | processor (R20); QSPI flash (D14); debug connector (D20); module programming paths + inter-processor link (D18); audio grounding (D16); 3-row slot connector + 4-in/4-out (D26); radio slot Si-only, wideband lines NC (D21) | yes, major | **no** |
| M.2 radio card (Si4463) | rev B, placed + routed, DRC-clean | **superseded** by the castellated Si module (D22); kept as reference/fallback | n/a | no (not the part to order) |
| Si castellated module (board) | **PCB routed DRC-clean with the RF shield can + GND via fence** (0 errors / 0 unconnected / 0 parity; 22x31 mm, grid-routed; D27a/D27b; **since 2026-10-07 22 x 34 mm with the D52 receive front end and D53's corner ground castellations and bottom ground pads, still 0 / 0**) | silk tidy (cosmetic, 18 warnings); +3V0 decap-in-can review, can P/N; **RF review + bench measurement** (H5/R21) | after RF review | **not yet** |
| M.2 carrier | schematic verified; PCB near-complete | 2 signals (SPI_SCK/SPI_MOSI) need a GUI hand-route around the M.2 key notch; depends on the Si module existing | finish 2 nets | no -- **closest** |
| Analog input module | placed + routed | XLR pin1/TRS sleeve to chassis + ADC AVDD LDO (D16); EEPROM interface-version (D18); debug connector if it gains a processor (D20); 3-row slot connector + lane field (D26) | yes | no |
| Ultranet input module | placed + routed | EEPROM interface-version (D18); 3-row slot connector + lane field (D26); grounding review (D16) | yes | no |
| Chassis (half rack) | mechanical model | tracks the slot connector (same 54 mm body, now 3-row) and panel changes | minor | follows the boards |

**Suggested order sequence:** prototype the **Si module + carrier first** -- they
don't depend on the mainboard re-spin (the carrier just needs its 2 nets closed
and the module laid out), and the module is the unit the FCC modular submission
needs anyway.  The **mainboard and input modules re-spin together** around the
D26 connector and the mainboard processor decision (R20, pending the
Teensy/Nucleo bench).  The M.2 radio card is not ordered (superseded by D22).

## 4. Architecture

### 4.1 Layers

```
app / profile        which board, role, features                      configs/*.toml
  runtime            async task wiring, stats, live reconfig, diversity merge
    payload          MIDI queue + dedup        |  audio: stream frames, frame pump,
                                               |  jitter buffer, PLC, clock recovery
      codec          ima_adpcm | sbadpcm | mulaw | pcm (bench)          (audio only)
      transport      stream frame header, seq, replay window, AEAD tag
        slot mapper  frames → air slots, optional software FEC + CRC   (per PHY capability)
        ── boundary: `Phy` trait + `PhyCaps` descriptor ──
        phy adapters SX1262 packet | Si4463 direct | Si4463 packet | sim | wideband FPGA
        physical     SPI + DIO1     | SPI + PIO      | SPI           | none | QSPI / parallel
```

Rule that makes the FPGA a "different radio layer" and nothing else: **no crate
above the boundary may name a concrete PHY type, import a radio driver crate, or
assume packet-versus-stream, slot size, frame period, FEC presence, or number of
sub-slots.** Those are all read from `PhyCaps` at init. `xtask audit` enforces the
import half (§6.4); code review enforces the rest.

### 4.2 The `Phy` trait and its capability descriptor

Sketch. Names will change when written; the shape is the commitment.

```rust
/// What a PHY can do. Read once at init by the slot mapper and runtime.
pub struct PhyCaps {
    pub kind: PhyKind,               // PacketRadio | ContinuousStream | Superframe
    pub slot_period_us: u32,         // how often a TX slot opens (0 = on demand, packet radios)
    pub tx_slots: &'static [SlotDesc], // sub-slots per period: Si4463 = 1, FPGA = 8 downlink + N uplink
    pub rx_slots: &'static [SlotDesc],
    pub fec: FecCaps,                // None (software must add) | Internal { code, rate }
    pub crc: CrcCaps,                // None | Internal
    pub sync_tick: bool,             // can deliver an air-frame tick for clock recovery
    pub meta: MetaCaps,              // rssi, snr, antenna id, per-slot quality
    pub freq_step_khz: u32, pub freq_min_khz: u32, pub freq_max_khz: u32,
    pub tx_power_min_dbm: i8, pub tx_power_max_dbm: i8,
}

pub struct SlotDesc { pub id: u8, pub bytes: u16, pub direction: Dir }

pub trait Phy {
    type Config;                                   // GFSK params, or PHY id + MCS, or superframe layout
    fn caps(&self) -> &PhyCaps;
    async fn configure(&mut self, cfg: &Self::Config) -> Result<(), PhyError>;
    async fn set_frequency_khz(&mut self, khz: u32) -> Result<(), PhyError>;
    async fn set_tx_power_dbm(&mut self, dbm: i8) -> Result<(), PhyError>;
    /// Wait for the next TX opportunity. Packet radios return immediately;
    /// stream and superframe PHYs return when the slot opens.
    async fn next_tx_slot(&mut self) -> TxSlot;            // which sub-slot ids, deadline
    async fn tx(&mut self, slot: u8, bytes: &[u8]) -> Result<(), PhyError>;
    async fn rx(&mut self, buf: &mut [u8]) -> Result<RxMeta, PhyError>; // slot id, len, rssi, snr, antenna, crc_ok, sync_tick
    async fn rssi_inst(&mut self) -> Result<i16, PhyError>;
    fn max_frame_len(&self, slot: u8) -> usize;
}
```

How each radio maps onto it:

| | SX1262 (MIDI) | Si4463 direct mode (audio v1) | Si4463 packet mode (fallback) | Wideband FPGA (later) |
|---|---|---|---|---|
| `kind` | PacketRadio | ContinuousStream | PacketRadio | Superframe |
| slot period | on demand | 500 µs (config) | 500–1000 µs (config) | superframe, e.g. 1 ms |
| tx_slots | 1 × ≤64 B | 1 × ~40 B | 1 × ≤64 B | 8 downlink × N B + telemetry uplink slots |
| FEC | none → software | none → software | none → software | Internal LDPC → software skipped |
| CRC | internal (chip) | none → software | internal | internal |
| sync tick | no | yes: PIO frame boundary | no | yes: superframe tick |
| diversity | 2 PHY instances merged in runtime | 2 PHY instances merged in runtime | same | 1 instance, internal MRC; `RxMeta.antenna` reports |
| physical | SPI + DIO1 IRQ | SPI control + PIO bitstream + DMA | SPI + IRQ | QSPI or parallel + IRQ + SYNC pin |

The Si4463 direct-mode adapter owns the in-band framing: it inserts a sync word
and a slot header into the continuous bitstream on TX and hunts for the sync word
on RX. Above it, the transport sees "a slot of ~40 bytes every 500 µs", the same
thing it would see from any other PHY.

### 4.3 What is PHY-independent: the stream frame

```
stream_id(1) │ seq(2) │ ts(2) │ codec_id(1) │ flags(1) │ payload(N) │ tag(8)
```

- `stream_id` selects the mix on the pack. On Si4463 one carrier carries one
  stream; on the wideband PHY one carrier carries 8–16. Packs filter by id in
  both cases.
- `seq` drives the jitter buffer, reorder, dedup across diversity branches, and the
  AEAD nonce, reusing the nonce scheme in `crypto` (`derive_nonce`).
- `ts` is the sender's audio sample clock modulo 2^16, used with the PHY sync tick
  for clock recovery.
- `tag` is an 8-byte truncated AES-CCM tag (a 16-byte tag on a 500 µs frame is
  256 kb/s of overhead; 8 bytes is 128 kb/s and still far beyond what a stage
  attacker can forge in real time). `crypto` gains an 8-byte-tag CCM mode;
  `SPEC.md` already reserves `MAC_ONLY` at 8 bytes.
- The MIDI packet keeps its existing 11-byte header. Both formats share
  `core/frame`'s replay windows and the AEAD-with-header-as-AAD pattern.

### 4.3a Keys, salts and the control block (decided 2026-09-10)

One **system key** per rack-and-packs (or per band on a festival stage), from
the same 32-byte key store, fingerprint and UI the MIDI product already has (S1,
S6). Every transmitter in a system uses the system key; the receivers hold it.
Every transmitter picks its own **salt** (its device id) so no two transmitters
ever share a keystream even with the same key; the receiver learns the salt from
the control block, not from configuration.

**Control blocks.** Two, both sent in place of audio; receivers conceal those
periods and do not count them as loss. **Built 2026-09-10** (`core/audio::control`,
`runtime/audio`):

- A **beacon** once per second (block period ≡ 0 mod 3000): magic, the 24-bit key
  fingerprint, the salt, link mode and layout, and a two-byte tag under the
  system key. **[Refined by D62 (2026-10-14): format 3 names the link profile in force and
  the next one by 16-bit ids; `docs/link/mode_profile_id.md`.]** Eleven bytes, so it fits the smallest block (a mono mix) whole and
  costs one 333 µs gap per second in every layout.
- A **labels** block every ten seconds: up to four 6-character mix names with a
  tag, 28 bytes, chunked where the block is smaller and spread over the ten
  seconds (three single-block gaps at mono). Cosmetic, verified under the key the
  beacon established. **[2026-10-15, labels format 2: one name per mix of the layout,
  `4 + 6 N` bytes for up to eight mixes; in band it repeats every 0.2 s (one or two
  mixes), 0.4 s (three to five) or 0.6 s (six to eight), taking at most half of the
  control bit's free periods (`core/audio/src/control.rs` `labels_bits`).  The legacy
  block-replacing schedule keeps the four-name block every ten seconds.]** **[2026-10-16: the
  `dual` / `dual_raw` carrier modes that used the block-replacing schedule are retired; it remains only on the bench-only `narrow` carrier and the SX1262 packet bench.]** **[2026-10-15,
  labels format 3: each name is 8 characters of 6 bits (A-Z, a-z, 0-9, space, `-`;
  `core/link_mode/src/label.rs`) in the same 6 bytes, so sizes and timing are unchanged.]**
  **[2026-10-16, labels format 4 (branch `mix-ids`): each position also carries its mix's
  6-bit id (1-63, unique in the rack, 0 = no mix), `4 + 6 N + ⌈6 N / 8⌉` bytes; the ids fit
  the windows' spare periods, so every layout keeps its 0.2 / 0.4 / 0.6 s interval.  A pack
  keeps the id of the mix its user picked (and the rack's fingerprint, in flash) and plays the
  position carrying it after a reorder or a layout change; a mix on none of the carrier's
  positions leaves it on its position with "Mix moved or removed" on the idle screen, never
  retuning.  Until the next labels window the pack hears whatever the
  rack put at its old position (95-378 ms in the host simulation, at most two labels
  intervals).  Formats 3 and 4 do not read each other: rack and packs update together.]**

The pack starts on the open key, looks the beacon's fingerprint up in its
`KeyLookup` (a key store, or one key in manual mode), verifies the tag under
(key, salt), adopts them and reports `ControlEvent::Keyed`; a beacon naming a mode
or layout the pack was not built for reports `PlanChanged` for the runtime to
rebuild; an unknown fingerprint reports `UnknownKey`; an assembled labels block
reports `Labels`. Simulator test: a pack holding three keys keys itself to the
rack's from the first beacon and decodes everything after it; the earlier draft
that chunked a single 37-byte block over four consecutive periods cost 3 dB on a
clean link and was dropped.
This is how a pack finds a rack within a second of power-up, shows mix names, and
knows which key to use:

- **auto**: the fingerprint names a key the pack holds → use it. A pack holding
  several keys (rehearsal room, church, festival) needs no menu.
- **manual**: the operator picks the key on the pack; the pack ignores control
  blocks whose fingerprint is another key's.

**Multiple transmitters into one receiver** is the microphone case (step H):
each mic pack is a transmitter on its own ~200 kHz carrier and the rack runs one
receiver per mic, exactly as every mic rack does. They all use the system key;
their salts differ by device id, so the nonces never collide. Nothing needs the
transmitters to coordinate beyond sharing the key, and a rack can decode mics from
two systems if it holds both keys.

### 4.4 The wideband PHY, described now so the boundary is right

Not scheduled; described so nothing in steps A–H paints it out.

- `modem/wideband/`: FPGA HDL (borrowing from openwifi / ADI OFDM reference for
  sync, FFT, equaliser, mapper) plus a small control firmware. Superframe of ~1 ms:
  8–16 downlink stream slots, pilots, a control slot, uplink telemetry or mic slots.
- `drivers/phy/wideband/`: Rust adapter implementing `Phy` with `kind = Superframe`,
  `fec = Internal`, `sync_tick = true`, and one `SlotDesc` per stream. Talks to the
  FPGA over QSPI or a parallel bus; this is the "modem host protocol", documented in
  `docs/modem_protocol.md` when the FPGA starts, versioned from v1.
- Everything above it (`core/audio`, `core/codec`, `core/transport`, `runtime/audio`,
  UI, crypto, key store, config) is reused as is. The pack runtime already handles
  "N stream frames arrive per slot period, keep mine" because the Si4463 case is
  N = 1 of the same code.
- The one thing the runtime has to already support for this to be true: **multiple
  sub-slots per period** and **PHY-internal FEC**. Both are in `PhyCaps` from day one
  and both have a test in the simulator PHY (§5.1 S4) so they cannot rot.

### 4.5 Diversity

Two PHY instances, each drained in its own task, merged through a channel into one
receiver, dedup by `seq`: the topology `core/link_runtime` uses today for two
SX1262s (see `ROADMAP.md` Stage 2 and the memory note on the GPIOTE storm). It is
PHY-agnostic and moves into `runtime/` as a generic `DiversityMerge<P: Phy>`. A PHY
with internal diversity presents one instance and reports the branch in `RxMeta`.

### 4.6 Latency budget, first product (direct mode, frameless pipeline)

Decided 2026-09-08. The unit of the air stream is a **group**: 4 samples per channel,
83.3 µs at 48 kHz. Each mix's codec emits a fixed number of bits per group (27 bits at
324 kb/s; 32 bits at 384 kb/s). Four groups form a **block** (333 µs) that carries the
in-band sync word, a sequence byte and, in the `robust` profile, the FEC parity. The
transmitter sends the block header first and then each group's bits as the codec produces
them; the receiver hands each group to the decoder as it arrives. No frame is ever
accumulated on either side.

The codec preset and the link profile are separate keys (`[audio] codec`, `fec`).
The preset fixes the bits per group; the profile decides what wraps them. Two mixes
on one 1 Mb/s carrier (3000 blocks/s, 24-bit PHY header, 8-bit block descriptor;
implemented 2026-09-10 in `core/audio`, numbers from `osrf-link-mode`'s tests):

| Link mode | Codec | FEC | On air, 2 stereo | 4 mono | Latency goal (§4.6 stages; measured 2026-09-28 below) | Use |
|-----------|-------|-----|-----------------:|-------:|----------------------:|-----|
| `standard` (default) | `sb372hf_a` / `sb192m_m168` **[D63, 2026-10-15; `sb372rs_m168` from 2026-10-01, `sb384as` before]** | BCH t=2 over GF(2^7) over descriptor + tag + both channels' low-band codes (mono: t=1) | 978 kb/s | 972 | ~1.6 ms | any stage; a hit costs a brief high-band hiss, never a thud |
| `low_latency` | `sb384as` / `sb192m` | 2 parity bits per group, detect only | 936 kb/s | 984 | ~1.6 ms | small stage, clean RF |
| `direct` | `fb384` / `fb192m` | same | 936 kb/s | 984 | ~0.7 ms | drummers and anyone who can hear 1 ms; flat noise floor instead of per-band; clean RF |
| `range` | `sb324as` / `sb168m` | BCH t=3 over GF(2^8) over everything (mono: t=2 over GF(2^7)) | 912 kb/s | 960 | ~1.9 ms | back of the room, dense RF |
| `clear` (D63) | `sb372hf_c` / `sb192m_m168` | as `standard`, 15 protected bits a group instead of 14 | 978 kb/s | 972 | ~1.6 ms | good signal, operator-chosen: slightly better sound, ~12 % more concealment at a high bit error rate |

Every mode fits two stereo, four mono, one stereo + two mono, or one stereo mix in
the 38-byte stream slot (on air = 24-bit PHY header + 8-bit descriptor + 8-bit keyed
tag + codec bits + parity). A shortened BCH code keeps the parent code's parity
count, which is why the mono codes correct one error fewer. The block descriptor
(mode id, layout id, each mix's codec side info; **[Refined by D62: since air format 3, the
link profile's 2-bit generation, two zero bits and the side info]**) and the tag ride inside every
mix's codeword in the BCH modes. A block naming another plan is re-verified under
that plan's tag layout; two authenticated foreign blocks in a row make the pack
rebuild, anything else is a bad tag (R16).

**Measured end-to-end latency, 2026-09-28 (bench: Teensy 4.1 rack with the tone source,
Pico 2 pack with the SGTL5000, two stereo mixes on one 996 kb/s carrier, 16-sample blocks
of 333 µs ≈ 10.4 words on the air).** The pipeline as built is block-granular, not the
group-granular one the goals above assumed, and it carries fixed buffers on the pack.
Each stage below is the buffer occupancy or pipeline depth read from the running units'
own stats, converted at the air rate; nothing here was measured with a signal through the
whole chain (a loopback measurement is still owed):

| Stage | standard / low_latency / range | direct | Where it comes from |
|-------|------------------------------:|-------:|---------------------|
| Rack: input capture | (bench tone: 0) | (0) | product: one block 0.33 ms + ADC filter (goal 0.2) |
| Rack: encode pipeline | 0.33 ms | 0.33 | the block encodes on core 1 while the next is captured, packed the step after |
| Rack: transmit ring | 1.0 ms | 1.0 | `TX_FILL_WORDS` = 32 words, measured 31–32; **was 1 022 words = 32.8 ms** until today (the pump ran to the ring's brim; back-pressure ruled) |
| Air: block serialisation | 0.33 ms | 0.33 | a block decodes only after its last bit lands |
| Pack: pump ring (reader lag) | ~2 ms | ~2 | 64–72 words at the stats snapshot, taken right after a log burst so biased high; typical ≤ 1 ms unverified |
| Pack: playout lead | 4.0–5.7 ms | 4.0–5.7 | `STREAM_PLAYOUT_BLOCKS` = 12, held there by the DAC trim loop; measured 12–17 blocks |
| Pack: decode pipeline | 0.33 ms | 0.33 | the previous period's job is collected each step |
| Pack: playback queue | 1.33 ms | 1.33 | `PLAYBACK_DEPTH` = 4, mean occupancy 3.96 |
| Pack: output DMA | 0.67 ms | 0.67 | two chained blocks |
| Pack: DAC filter | not measured | | goal 0.2 ms |
| Codec algorithmic delay | 0.875 ms | 0 | sub-band QMF tree, 16 taps: 42 samples; full-band: none |
| FEC | 0 | 0 | block codes inside the block |
| **Total, bench** | **≈ 11–13 ms** | **≈ 10–12 ms** | before today's ring change ≈ 43–45 ms |
| Total, product estimate | ≈ 12–14 ms | ≈ 11–13 ms | + input block and ADC/DAC filters |

The modes differ only by the codec's 0.9 ms; the FEC costs no time. What sets the number
is the pack's fixed buffering: the 12-block playout lead, the 4 + 2 blocks of DAC-side
queueing (the DAC-feed slack that stopped the ticks), and the reader's lag on a saturated
core. Knobs, in order: `STREAM_PLAYOUT_BLOCKS` 12 → 4–6 (−2 to −2.7 ms; needs the walk
test for header and jitter margin), the pump-ring lag with a core that has headroom
(−1 to −2 ms), the DAC ring 6 → 3 slots (−1 ms; it replaced `PLAYBACK_DEPTH` + the
playback task the same day). The headroom exists since the afternoon of 2026-09-28: core 0
went from ~95 % to ~33 % once the flash ran at clk_sys/2 and the per-block code ran from RAM
(the pack was fetch-stalled, 580 XIP misses a block; see the direct-mode row in §3.4). The floor of
this block-granular design is about 4.5 ms (a block each for capture, encode, ring, air,
decode, DMA, two of lead and queue, plus the codec); the 0.7–1.9 ms goals need the
group-granular pipeline of the paragraph above, which is not built.

**Evening of 2026-09-28, after the CPU work (same bench, same accounting):** the pack's
buffers came down once core 0 had headroom and the DAC trim loop held the lead within a
block (KP 80 / KI 2 every 500 ms; it took 80 s per block before). Stages now: rack encode
0.33 + transmit ring 1.0 + air 0.33 | pack reader lag ~0.4 (12 words at the snapshot) +
playout lead 1.33 (`STREAM_PLAYOUT_BLOCKS` = 4) + decode pipeline 0.33 + DAC ring 1.33
(4 slots, the playback queue and task are gone) + PIO FIFO 0.08 | codec 0.875 (sub-band)
or 0 (direct): **≈ 6.0 ms standard / low_latency / range, ≈ 5.1 ms direct** (from 11–13).
Verified for 3 min at each setting: 100 % of blocks decoded, 0 stale, 0 skips, no late or
empty DAC interrupts. Later the same evening: the DAC ring 4 → 3 slots (1.0 ms) once the
bit-banged codec I2C yielded per bit (the PLL trim write's byte-long spins were what left
the interrupt finding the ring empty at every trim tick, not the stats bursts, which now
yield per line anyway) and the rack's transmit ring 32 → 16 words (0.5 ms; 0 underruns in
4 min): **≈ 5.2 ms standard, ≈ 4.3 ms direct**, both ends clean. **Arrival-driven decode,
later that night (commits 6ad7d4f..):** the audio task waits on either a block arriving or the
DAC ring having room; a block is taken and handed to the decoder core the moment it arrives
(period-ordered decode cursor, 8-slot ring freed on collect), the sink side only collects the
period due. The decode's pipeline block is gone and the playout lead is 2 blocks (0.67 ms):
rack encode 0.33 + transmit ring 0.5 + air 0.33 | reader lag ~0.4 + lead 0.67 + DAC ring 1.0 +
FIFO 0.08 | codec 0.875 or 0: **≈ 4.2 ms standard, ≈ 3.3 ms direct**. 3 min at lead 2: 100 %
decoded, 0 concealed, 0 late handovers in every interval but one with a 12 ms arrival gap
(35 blocks, an outage any short lead shows). Second trap, heard by Jacob as continuous distortion with every counter clean: the ring widening left the decoder core indexing `% 4` while core 0 used `% 8` (fixed in 8fee924; the sample-step probe, OSRF_PACK_STEPS=1, is the check that sees wrong-but-valid blocks: ~1 event a minute clean, ~13 000 per 20 s broken). **Rack side and the reader, later the same night:** the Teensy rack encodes inline (no
encode stage: ~80 µs a block, not the 0.33 ms pipeline block the table above assumed for it),
its transmit ring runs 8 words ahead (0.26 ms, 0 underruns in 3 min), and the pack's reader
is woken every 4 words (0.13 ms of granularity, backlog 0–4 words at the snapshots). The
DAC ring at 2 slots did not hold (stalls +5 per 20 s, the interrupt finding both channels
idle: the sink-side refill's worst case is ~310 µs from a completion, an arrival's take in
front of it): 3 slots stay until the refill is preempt-safe (a group-granular ring or the
collect-and-write on an interrupt executor). Stages now: rack encode 0.08 + ring 0.26 + air
0.33 | reader 0.13 + lead 0.67 + DAC ring 1.0 + FIFO 0.08 | codec 0.875 or 0: **≈ 3.4 ms
standard, ≈ 2.5 ms direct** by stage accounting. Direct mode is under the 3 ms line; the
sub-band modes need the codec's delay addressed (8-tap tree, −0.4 ms) or the DAC ring in
groups (−0.5) to get there. Trap found on the way: periods the gapless
timeline leaves out (the header's two air periods, the beacon chunks) are not in the decode
queue, and a sink side that looked for them took them for a playout fall-back. **Sink side as its own task, 2026-09-29 (commits 1fcc2d0..):** the audio task takes,
submits, collects one job behind and pushes PCM into a `DacLink`; a `DacSide` task on an
interrupt executor (P2) only waits for DAC room and writes the period due, so the refill's
latency after a completion is 1–2 µs (was up to 310), and the DAC ring holds 2 slots
(0.67 ms). The rack's 150 KB of codec statics left the pack image (`osrf_rack` cfg), core 1
keeps its 64 KB stack (37.5 KB used; 32 did not hold), the receiver's pending depth is 64.
At a 2-block lead the trim loop's integer error dithers the lead between 1 and 2 and the
sink side missed periods at 1; half a block of bias holds it between 2 and 3. The stack
scans in the port stats held the executor 4 ms every 20 s and were the "once a second"
misses' cause; they are off by default. Stages now: rack encode 0.08 + ring 0.26 + air
0.33 | reader 0.13 + lead ~0.83 (2.5 blocks mean) + DAC ring 0.67 + FIFO 0.08 | codec:
**≈ 3.3 ms standard (16-tap), ≈ 2.8 ms low_latency (8-tap), ≈ 2.4 ms direct.** Acceptance:
3 min, 100 % decoded, 0 sink-side misses, 0 stalls, executor holds ≤ 0.55 ms. Still on the table inside
this design: the DAC ring in groups instead of blocks (−0.5), collecting the decode in the
step it was submitted (−0.33; core 1 answers in ~130 µs, but that eats the ring's slack, so
it wants the arrival-driven decode below), lead 4 → 3 (−0.33): ≈ 4.0 ms standard, ≈ 3.1
direct. **Under 3 ms from here (≈ 4.2 standard / 3.3 direct after the arrival-driven
decode):** the rack's side the same way -- collect the encode in the step that submitted it
(the Teensy answers in well under a block: −0.33) and the transmit ring 16 → 8 words
(−0.25); the DAC ring 3 → 2 slots or in groups (−0.33, wants the sink-side step to refill
within a block every time; the interrupt still finds the ring empty a few times a minute);
the reader's 8-word wake granularity (−0.1); and the codec's 0.875 ms: direct mode, or the
8-tap tree. That lands ≈ 3.2 ms standard / 2.4 ms direct. To
listen for first: the trim loop now rewrites the PLL fraction ~1.2 times a second
(OSRF_PACK_DACTRIM=0 holds it off) — if that clicks, the trim moves to the software rate
matcher or to fewer, larger steps, and the lead margins are re-measured.

**Real input, 2026-09-29 (Teensy rack with the Audio Shield's SGTL5000 on SAI1, music on
the line-in; commits 41d980c..3f1cefd):** the capture itself was clean from the first
minute (0 overruns, smooth 24-bit samples) but three things the tone never showed came out.
(1) Standard mode dropped 4 blocks a second, always the block at period 373 of 750: the
packet-handler span was sized for a lock on sync copy B, the i2s image's port priming put
the rack on the other symbol phase, the pack locked on copy A and its packet ended 129 bits
early, cutting the last 16 bytes (the BCH parity) off that block every cycle. Low-latency
and direct lost the same bytes silently (unprotected high-band bits). Fixed in 24a7ebe:
span sized for a copy-A lock, two settle blocks (one more no-audio period per 750; the DAC
trim took the rate change, −38 ppm demanded). Verified standard: 100 % decoded, 0
uncorrectable / concealed / lost per 20 s. (2) `low_latency` (8-tap tree) sounded
treble-heavy on music; standard did not: the product default stays standard. (3) `direct`
(fb384) delivered 1/3 of the blocks with 2/3 stale on this rack -- open, not the span.
Also open: the pack's codec sometimes stops answering I2C after a probe reset (power cycle
clears it), and the hallway retest with the fix (per-second RSSI/loss line and
`tx_power_level` are in for it). Analog side: an open line-in on jumper wires picked up
−13 dBFS of hum; with the source connected the floor was −50 dBFS and a whine that tracked
activity, both wiring (ground/MCLK proximity), not firmware.

**The pops, 2026-09-30 (commits 2165dc6..d4fa0d0):** on a second breadboard pack the pops
and an occasional screech were the pack itself: the bit-banged codec I2C spun waiting for
SCL to rise (long jumper, pad pull-up only), ~1.4 ms per DAC-trim write, longer than the
0.67 ms playout lead, so every write was 250-340 concealed periods per 20 s; with the trim
loop off the same board lost nothing. The SCL wait now yields (bounded at 2 ms) and the PLL
is written at most once a second: 0 concealed with the loop on. One trim write earlier
stopped the codec's I2S clock and hung both audio tasks in `ready()`: the sink now times out
at 20 ms, restarts the output and re-initialises the codec, and every PLL write is read back.
The pack's resets were power-on resets (its USB supply), now logged at boot; a codec that
NACKs after one is asked every second with the bus freed. On the rack, the buzz and crackle
were the shield's grounds: the aux cord's ground even held the codec's I2C busy. The Si4463
PA is at its maximum by level 0x20 (0x7F reads the same at the pack), so range comes from the
receive side. Still open: direct mode on the Teensy rack (1/3 of the blocks), the hallway
retest with all of this in, and one breadboard module reading 20 dB weak with flicker.

**Bench glitches and the codec resync, 2026-09-30 (commits 21476b2..6b40ba2):** with USB audio
into the rack (a teslaux RP2040 bridge, no analog input), the remaining bench glitches were
(1) the pack's playout lead is a sawtooth three blocks deep every 750 periods, because the
header's three periods carry no audio while the DAC plays on; the trim loop held the average
and the low point just after each header ran dry (84-151 concealed periods per 20 s). The
trim now holds the post-header low point at the depth: 0 misses, mean lead 3.1-3.3 blocks
(+0.25 ms: standard ≈ 3.55 ms, low_latency ≈ 3.05, direct ≈ 2.65 by stage accounting).
(2) The rack's PA at 117 overloaded the pack at a metre; level 16 on the bench. (3) After a
lost block the sub-band decoder is wrong for ~40 ms; a lab oracle showed the step sizes are
the state that matters (restoring them alone: 11-16 dB less error in the first 11 ms).
Standard mode now runs `sb372rs`: one band's log2 step (half-step, 5 bits) per block per
mix, band = period mod 8, applied once per band after a concealment; paid for with one bit per
group of channel B's 18-24 kHz band (0.0 dB segSNR). Fixed-point, 1/4/20-block losses: first
11 ms −24.8/−19.3/−22.4 → −28.1/−25.3/−27.8 dBFS. A longer post-loss cross-fade in the pack's
PLC measured worse (a build switch, `OSRF_PLC_RECOVER`, for a listening A/B), and an output
high shelf (−2 dB above 12 kHz) takes back the codec's top-octave noise. Next, per the
commercial pattern: more link margin (antenna ground planes, the receiver's ~10 dB), diversity,
then interleaving only if losses remain.

**Clocking and exact 48 kHz, 2026-09-30 (commits 7bc50e7..2028696):** the bench now clocks as
the product will: the rack owns the audio clock (`OSRF_RACK_I2S_MASTER=1`: SAI1 master, PLL4
steered to the radio, no rate matcher; the USB bridge follows as an I2S slave with USB
feedback), each pack runs its own clock steered to the rack. And the stream's audio is now
exactly 48 kHz: the dual carrier's blocks are 330 bits (2 guard bits, was 4) at 497.171 ksym/s
(994.342 kb/s, 0.17 % under the old rate), so of its 3013.16 periods a second the 3000 that
are not headers or control carry audio. Before, the period was 1/3000 s and the audio ran
4367 ppm slow. Owed: a WDS table at 497.171 ksym/s, and a re-acquisition check with two guard
bits (R1). Separately, the header's three no-audio periods cost ~1 ms end to end whatever the
rate (audio around them waits, at the rack or the pack by phase): the next latency lever
after the measurement.

**Measured end to end, 2026-09-30 (tools/latency_measure.py):** a Mac plays chirps into a
teslaux USB bridge, through rack -> radio -> pack (as I2S master) into a teslaux car board
recorded by the Mac; a second, identically flashed teslaux pair wired directly is the
reference. 13 chain runs 80.59 ms (sd 0.95), 10 direct runs 76.36 ms (sd 1.02): **the
rack-to-pack chain is 4.2 ± 0.4 ms** (1 se), no converters, standard mode, rack still
following the bridge through its rate matcher. The stage accounting with the real I2S input
said 4.5-5 ms; the tone-era 3.55 ms figure did not hold. Converter delay comes on top. Next:
the same with the rack as I2S master (no matcher), then the listed reductions.

**Measured end to end again, 2026-10-03 (d49-stream 7b0de2d):** the same chirp method, now
with the rack as I2S master (no matcher), standard mode (floor -18, band-0 emphasis 0.7), the
pack's DAC trim on its fixed air-to-take setpoint (315 us), and the two TeslaMic recorders
side by side: TeslaMic#2 wired directly to the input bridge (reference), TeslaMic#1 recording
the pack. With both recorders on the same USB hub, 5 interleaved runs each (15 chirps a run):
chain 74.19 ms (median 74.34, sd 0.54), direct 72.33 ms (median 71.96, sd 1.29): **the
rack-to-pack chain is ~2 ms** (1.87 by the means, 2.38 by the medians, ± 0.6 ms 1 se), down
from 4.2 ms. Every run's 15 chirps agree within 1 us; the spread is each USB stream's start.
Two earlier runs with an extra USB hub on the pack's recorder only read 5.6 and 3.1 ms: the
recorders must share the same USB path. Then 10 paired runs (2026-10-05, same build plus
the RSSI read between blocks): **1.89 ± 0.11 ms** (paired differences, sd 0.35, range 1.42-2.58).

**A debugger's disconnect and the trim, on the bench 2026-10-16 (trim-trap-fix dacb7ac1):**
probe-rs writes 0 to DEMCR when a session ends. That stops the DWT cycle counter, which every
pack time is taken on. With the counter stopped, the trim pinned the Pico 2 pack at ~-97 ppm,
with a playout skip every ~33 s, until a reset. `keep_cycle_counter()` now restarts the
counter at each trim look and skips that look.

Tested on the Pico 2 pack (Mix B), set-A rack, 471.552 MHz:
- **Without the fix (645e99e1):** one `probe-rs attach` end on a settled pack trapped it
  within 10 s: air to take 225-230 us, trim -98 ppm, up to ~3 000 late starts a second.
- **With the fix:** 7 of 7 detaches recovered with no trap. They were at uptimes 6.5 s to
  607 s, two of them 21 s apart, and one with a 5 s gap before the re-attach. Each logged
  "the cycle counter had stopped" once. After each one the pack was clean: air 467-520 us,
  trim -7..-1 ppm, nothing concealed, no late starts. The last was followed by 10 min at
  air 467 us, trim -7 ppm.
- **The fixed Teensy pack** (no SWD, so no detach) matched set A: trim -11/-12 ppm, 0
  concealed, the same core per mille, stack 28.2 vs 28.5 KB.

What a probe still costs (open, bench-only):
- Each session end and each attach stalls the pack: 28-48 blocks concealed and 1-6 playout
  skips per event.
- The re-attach also pushes air to take up by ~2.5 ms, to 2.9-3.3 ms. The trim drains it at
  its +173 ppm limit, so air is back under 550 us 24-26 s after the attach (once, a playout
  resync did it in 3.6 s).
- `pack_runtime_probe_detach` models the halt as a DAC running dry, so in the simulation air
  dips and is back in 12 s. On the board it rises.
- Results: `~/osrf_soak/bench_20261017_soak/TRIMTRAP.md`.

Measured on the reference tracks through the transport and the simulator PHY
(`codec-lab link`, 2026-09-10; segmental SNR, Creation of Earth unless noted):

| Condition | `standard` | `low_latency` | `direct` | `range` |
|-----------|-----------:|--------------:|---------:|--------:|
| clean (Winter Circle) | 47.9 | 47.9 | 46.4 | 44.3 |
| BER 10⁻⁴ | 40.4 | 22.5 | 24.0 | 36.6 |
| BER 10⁻³ | 38.2 | 8.1 | 7.2 | 36.6 |
| BER 3·10⁻³ (edge of coverage) | 27.9 | 3.4 | 2.9 | 32.0 |
| 5 ms fades every ~1 s, one branch | 38.9 | 38.9 | 40.1 | 35.2 |
| same fades on two independent branches (WC) | 47.9, 0 lost | | | |
| 4 mono mixes, fades + BER 3·10⁻⁴, two branches | 40.3 | 14.3 | 15.8 | 38.2 |
| pack with the wrong key (WC) | digital silence | silence | silence | silence |

So the detect-only modes are for clean RF; at any measurable bit error rate the
BCH modes are 15–30 dB ahead, and two-branch diversity removes independent fades
entirely at this fade rate. Listening files: `~/Documents/codec_listen/link_listen/`.

**Mono floor (blind listening 2026-09-10).** `sb192m` "sounds good"; every narrower
mono preset (168 down to 120 kb/s) shows compression artifacts in quiet passages. So
192 kb/s is the mono floor of the fixed-allocation codec, and the 200 kHz
mic/instrument link (~130–150 kb/s payload) needs codec work, not a smaller
allocation: dynamic band allocation with side info (a 1 ms frame is affordable at
EW-D's 1.9 ms) and a better quiet-passage strategy. Tracked as step H's codec item.

| Stage | `lowest_latency` | `robust` | Note |
|-------|-----------------:|---------:|------|
| ADC + TDM, low-latency filter | 0.20 | 0.20 | converter choice matters; standard filters are 0.5–0.8 ms per side |
| QMF analysis (4-band, 16-tap) | 0.30 | 0.30 | 8-tap gets ~0.15 at some stop-band cost |
| Group assembly | 0.08 | 0.08 | 4 samples |
| Serialisation + air | 0.15 | 0.15 | one group of both mixes at ~800 kb/s, PIO DMA both ends |
| FEC codeword wait | 0 | 0.33 | decoder needs the whole block |
| Jitter / diversity merge | 0.10 | 0.10 | one group; pack DAC clock locked to the air stream |
| QMF synthesis | 0.30 | 0.30 | |
| DAC, low-latency filter | 0.20 | 0.20 | |
| **Total** | **~1.3–1.5 ms** | **~1.7–1.9 ms** | |

What has to be true for this table:

- **One clock domain on the rack.** In synchronous direct mode the Si4463 generates the
  bit clock from its own crystal, so the audio sample clock must come from the same
  oscillator or the two drift apart. Feed the Si4463's reference input from the same
  TCXO that clocks the ADC master clock. **Verified** (datasheet crystal section): "A TCXO
  or external signal source can easily be used in place of a conventional XTAL and should
  be connected to the XIN pin", 25–32 MHz, 0.6–1.4 Vpp AC-coupled, XO capacitor bank set to
  0, `POWER_UP` issued with the TCXO option. So the rack runs audio MCLK and the radio
  reference from one 24.576 MHz-family TCXO (or 30 MHz with the audio PLL from it).
- **The pack follows the air clock.** The recovered RX data clock is the rack's clock.
  The pack measures it against its own oscillator in PIO and trims the DAC master clock
  (fractional divider) with a slow software PLL, or runs a small ASRC. Without this the
  jitter buffer grows to absorb drift and the 0.1 ms row becomes 0.5+. **ASRC built
  2026-09-11** (`core/audio::rate`, `RateMatcher`): a per-channel reservoir read
  through a cubic interpolator, the rate from counting source against output over a
  growing window (frozen at 15 ppm after 22 s) plus a slow integrator, the fill held by
  a loop too weak to follow the 16-sample block sawtooth (< 100 ppm wobble); +250 µs
  latency (fill target 20 samples, 48 during the first 5 s), four multiply-adds per
  sample per channel. Pack side it sits between the playout and the DAC, holding the
  playout lead at `depth` (`RxAudio::with_rate_matching`); rack side it wraps a capture
  drained by its own task (`Matched` over a `CaptureQueue`). Host-tested at ±100 ppm,
  ±1000 ppm and the PCM1808's +1.7 %: no skips, no starvation, tracked offset within
  10 ppm. Enabled by the `rate_match` profile key, on for every bench build; the
  product turns it off where §3.9 gives the converter and the radio one clock, and the
  DAC-trim PLL replaces it on the pack when the 250 µs matter.
- **Diversity merge at group granularity.** Both receivers decode the same air stream;
  merge picks, per group, the branch whose sync is locked and whose parity checks, with
  hysteresis so it does not flap. In `robust` the merge happens per block after FEC.
- **Codec has no frame-level state.** Fixed allocation; predictor and step-size state
  are per band and reset on a detected loss so one bad group cannot poison the next.

The zero-delay full-band coder `fb384` (2026-09-10) replaces the two QMF rows with
~0 and lands near 0.75 ms in `lowest_latency`, at equal SNR to `sb384as` but with a
flat rather than band-confined noise floor; listening decides whether it ships as the
lowest-latency mode. IMA is no longer a candidate: it cannot recover from lost groups. If direct-mode 4-GFSK fails (R2),
the long-packet fallback keeps the same pipeline; its only cost is a preamble per ~4 ms
packet and a longer re-acquisition after a fade.

**Codec bit rate versus FEC (revised 2026-09-09).** The 324 kb/s figure existed only
to make room for a rate-4/5 code over every bit. Listening tests rate 384 kb/s
clearly above 324, so the target is now **384 kb/s in every shipping profile**, with
**unequal error protection**: FEC only on the bits that matter most (the low band of
the mid channel carries most of the perceived quality; a hit on a 2-bit high band is
a brief hiss, a hit on the 8-bit low band is a thud). Protecting the low-band codes
of both channels at rate 4/5 costs ~1.75 bits per channel per group; two mixes then
occupy ~92 % of 1 Mb/s including block headers, versus ~84 % unprotected. 324 kb/s
stays as the `triple` (3-mix) insurance mode for R14 and, if listening tests accept
it after tuning, as the full-FEC option for the back of the room. The exact split is a
step C/D measurement: which bands' errors are audible through the concealer.

**FEC in the 1 Mb/s budget (original analysis).** Two mixes at 384 kb/s plus framing is ~85 % of 1 Mb/s and
leaves no room for FEC; two mixes at ~324 kb/s with a rate-4/5 code and framing is ~86 %.
So FEC costs about 15 % of codec bit rate plus 0.33 ms. What it buys: at a raw BER of
10⁻³ (the edge of coverage for FSK), an unprotected 333 µs block is hit ~25 % of the time;
a code correcting two or three errors per codeword cuts that to ~1 %, which moves the
"clean audio" radius out by roughly 2–4 dB. FEC does not fix deep fades or bursts;
diversity and concealment do. Ship both profiles; default to `robust` for the rack
menu and let the performer pick.

### 4.6b Group streaming (D49, decided 2026-10-01; S1 and S2a built)

**[Refined 2026-10-18 by D67: on a two-radio pack, a block the DAC has started from one radio's streamed groups is never finished from the other radio's copy; the rest is concealed.]**

**Why.** This is the group-granular pipeline the start of §4.6 decided on and the build never
reached. Where the block-granular link stands on 2026-10-01, measured on the bench (Teensy
4.1 rack as I2S master, Pico 2 pack, gapless carrier `dual_gapless`, direct mode), from the
units' own stats unless marked:

| Stage | Now | Source |
|-------|----:|--------|
| Rack: a block's last sample → its first bit into the radio | 0.36 ms | `capture to air` line (e8d3749): SAI ring ~0.11 + route/encode/frame 0.09 + port queue 0.16 |
| Rack: waiting for the block's 16 frames | ≤ 0.31 ms per sample | the block is encoded only once its last sample is in |
| Air: the block on air before its last bit lands | 0.33 ms | 330 bits at 990 kb/s |
| Pack: last bit off the radio → audio task | 0.07 ms | `air to audio task` (65d3360) |
| Pack: audio task → first sample at the DAC | 0.73 ms | `arrival to DAC`: take age ~0.57 (decode + trim slack + arrival jitter) + 8-frame early take 0.17 |
| Codec | 0 direct / 0.54 standard (mixed tree) | |
| **Total, Mac chain over a straight-wire reference** | **2.25 ms direct** | 40 runs, 2026-10-01; the board figures sum to ~1.8, the rest is the modem and the bench path |

The two block-sized stages (collecting 16 frames, then 330 bits on air before anything can be
decoded) cost about 0.65 ms per sample, and the pack's DAC side works in blocks too.

**Design.**
1. *Group-major block layout.* desc | group 0 (every mix) | group 1 | group 2 | group 3 |
   resync | BCH parity | tag | control bit (since 2026-10-11 the resync fields sit right after
   desc, before group 0, so a streamed block has its field with group 0). Today the protected bits of all four groups come
   first and the rest after, so no group is complete until most of the block has landed. The
   tag moves to the end because it is computed last. Keystream per block as now (known at the
   block's period). BCH parity is a systematic LFSR encoder, so the rack can feed it group by
   group.
2. *Rack: encode and send per group.* The pump takes 4 frames from the SAI, encodes one group
   (~25 µs), XORs its keystream slice and writes its bits to the port at once; parity and tag
   follow the last group. The port queue stays the only buffer (≥ 2 words).
3. *Pack: decode per group, verify per block (play before verify).* The deframer hands each
   group's bits up as they land; the decoder core decodes it and the DAC ring takes groups
   (4 frames). The decoder's state is copied at each block start. At the block's end the BCH
   and tag run as now: clean (almost always), nothing to do; a corrected bit, restore the
   copy and re-decode the corrected groups so the next block starts in step (the samples
   already played stay as played, at most one block slightly wrong, against the ~6 ms swell
   an uncorrected low bit made before 123e6f2); uncorrectable or a bad tag, restore the copy
   and conceal for state. **Security trade-off (Jacob to confirm):** a forged or foreign block
   now plays up to 333 µs before its tag fails. Gating early play on the previous block having
   passed its tag bounds an outsider to one block of noise; the existing re-arm (two passes
   before play resumes) still holds after any failure.

**Estimated saving (unverified):** 0.4–0.9 ms per sample. The block collection and most of
the block's air time go; whether the pack's DAC margin shrinks with them depends on arrival
jitter at group size. Direct on the bench would land near 1.3–1.8 ms on the Mac chain.

**Build order, each step measured on its own:**
- S1: group-major layout and tag at the end, encode/decode unchanged (blocks still whole).
  Check: the `core/audio` sim and FEC tests, a bit-exact bench run, no latency change.
- S2: pack per-group delivery, play-before-verify, groups into the DAC ring; the rack still
  writes whole blocks. Group 0 already lands ~0.25 ms before the block's end, so this half
  alone should show about −0.25 ms on `arrival to DAC` plus the air stage.
- S3: rack per-group encode and write (−0.2 to −0.3 ms on `capture to air`).
- S4: re-tune the pack slack and DAC tail and the rack port fill at group size.

**Status 2026-10-01.** Jacob accepted the play-before-verify trade-off. **S1 done**
(d4fa6fc): group-major layout, tag last, keystream over the tag; direct and standard decode
clean on the bench, the rack's packing ~2 µs a block more. **S2a done** (52fa2a5): the stream
PHY hands up a block still arriving (`RxMeta::partial_bits`, `PARTIAL_BLOCKS`, pack build
`OSRF_PACK_PARTIAL=1`); the pack only times it so far. Measured: our mix's group 0 is whole
**187–258 µs** before its block's arrival, group 3 53–75 µs, with the reader woken every
4 words (~130 µs), so S2's pack-side gain is about 0.2–0.26 ms (verified ceiling, not yet
realised).

**Later 2026-10-01: S2b built and tested, S2c integrated but not working.** 4d5f1b5: the
receiver's `speculate`, per-group decode jobs with snapshot/restore flags, the codecs' decoder
state alone (`DecoderSnapshot`, ~500-700 cycles on the pack against ~90 us for a whole-codec
copy), the concealment's `play` split per group. A host test shows streamed decoding (with
corrections redone from the snapshot) ends every block bit-exact with whole-block decoding,
direct and standard. The pack integration (audio task, decoder core, link, sink side, I2S
sink) is on branch `d49-stream-wip` behind `OSRF_PACK_STREAM=1`: blocks stream, but the
pipeline destabilises (partials ahead of the decode cursor, playout lead jumping to ~22,
"arrivals behind" resyncs, lost blocks, thousands of redos per 20 s), even with the DAC trim
held on whole blocks. Learned on the way: every block must stream, because the pack has one
DAC timeline and a block that arrives whole is then late, which cascades through the
concealment; so the gates are "not re-arming", not "the previous block decoded", and the
concealment cross-fades per group. **Next:** the runtime's host tests do not link (no
critical-section implementation for the host); fix that and simulate the pack runtime
(partials, audio task, a fake decoder core, link, sink side) to find the instability, before
more bench runs.

**Host simulation, 2026-10-01 (branch `d49-stream`, 55a56c2).** `runtime/audio/src/sim_pack.rs`
runs the pack runtime on a simulated clock and compares what the ring played with whole-block
decoding. It reproduced the bench instability and found four bugs (an unbounded streaming drain
that held an arrival step for up to 2 s; a playout resync moving the decode cursor back onto a
taken period; partials crowding whole blocks out of the radio channel; partials skipped when
their own whole block followed). Fixed: bit-exact in simulation through ~150 us of decoder cost
a block; on the bench 720k blocks with streaming, 0 concealed, 0 stalls, 99.9 % streamed.
**Not yet a latency gain:** the Mac chain reads 2.57 ms with and without streaming. The DAC
trim holds the worst slack over 10 s, and the ~70 blocks per 20 s that still arrive whole set
it, so the DAC never takes a block in part. Next options: (a) get the last 0.1 % streaming
(trace which blocks and why in the simulation with the bench's reader jitter), (b) let the trim
hold a slack percentile on streamed blocks and give the rare whole-only block a group-level
fallback instead of a miss, (c) both. Also found: the runtime's host tests had not linked for a
while (fixed feea886) and four had broken behind that; the 14-byte beacon broke cross-plan
discovery on control-period carriers (fixed fd3fd7d).

**S2b/S2c, as planned.**
- *Receiver:* `speculate(period, prefix, bits)` decrypts the prefix (the block's keystream is
  known at its period), returns our mix's groups whose bits are all in and not yet handed out,
  with the descriptor's side info first; detect-only modes check each group's parity at once.
  `take` at the block's end runs the BCH and the tag as now and also reports whether any of
  our mix's group bits changed.
- *Decoder core:* a per-group job; a copy of the decoder's state at each block start (sizes to
  measure: small for `fb384`, the QMF delay lines and band predictors for sub-band). At the
  block's end: clean, drop the copy; corrected, restore and re-decode the corrected groups for
  state only; uncorrectable or bad tag, restore and conceal for state; a pending resync
  (after a loss) restores and re-decodes with the field applied, since the field now arrives
  after the groups it describes. (Not built that way: the field moved in front of group 0 on
  2026-10-11 and goes with group 0's job.)
- *DAC side:* take the period's DMA slot at the early-take point with group 0 written and
  write groups 1-3 into the same buffer as they come, each before the DMA reaches its frames
  (groups land every ~73 µs on air, the DAC plays one every 83 µs); then retune the trim's
  slack target at group size. A group not there in time is concealed in place.
- *Measure:* `arrival to DAC` and the Mac chain against today's 2.25 ms, plus a sine test for
  glitches from the speculation path.

**Risks.** Per-group work runs four times as often on both ends (call and lock overhead; the
pack's core 0 was saturated until 2026-09-28); the decoder-state copy per block (small for
`fb384`, the QMF delay lines for sub-band); the deframer and the stream PHY assume whole
blocks today; standard's BCH and resync span the block, so standard gets the same
play-before-verify treatment.

---

## 5. Components

Each row is one crate or directory, built and tested independently. "Reuse" refers
to §6.

### 5.1 Shared (both MIDI and audio)

| # | Component | Path (new) | What it is | Reuse | Done when |
|---|-----------|------------|------------|-------|-----------|
| S1 | crypto | `crypto/` | AEAD, nonce derivation, key fingerprint; `stream` module (CTR keystream + 1-byte tag, done 2026-09-10) | keep; the stream module replaces the 8-byte-tag CCM idea for audio (R16); add the control block's tag | existing host tests pass; stream tests pass |
| S2 | frame | `core/frame/` | Generic header helpers + `PacketReplayWindow32`, extracted from `protocols/midi_packet_v1` | extract | `midi_packet_v1` re-exports it, tests pass |
| S3 | transport | `core/transport/` (from the generic ~700 lines of `core/link`) | `Sender`/`Receiver` generic over body, AEAD with header as AAD, watchdog, heartbeat | keep, generalise | MIDI profiles build and the AGENTS.md test recipe shows 0 missed notes |
| S4 | phy-api | `core/phy_api/` | `Phy`, `PhyCaps`, `SlotDesc`, `RxMeta`, `PhyError`; **simulator PHY** with loss/jitter/reorder models and configurable caps (1 or 8 sub-slots, internal or external FEC). **Done 2026-09-10** (`osrf-phy-api`, no_std trait; `sim` feature = host simulator with shapes `STREAM_1` / `PACKET` / `SUPERFRAME_8`, per-branch loss+burst, BER, delay+jitter; 6 host tests) | new | simulator round-trips frames at a configurable PER in both 1-slot and 8-slot shapes |
| S5 | fec | `core/fec/` | Software FEC + CRC applied by the slot mapper when `PhyCaps.fec == None`. **Done 2026-09-10**: `osrf-fec`, even parity + shortened binary BCH over GF(2^7)/GF(2^8) (t ≤ 4, const-built generators, Berlekamp–Massey + Chien, no alloc); the link modes' parity budgets are exactly these codes | new | host tests: random bit errors at 1e-3 corrected; overhead measured |
| S6 | ui | `core/ui/` | Menus, renderer, key store, band plans, battery | keep; add audio `Settings` and screens | existing ~30 host tests pass |
| S7 | panic_log, persistence | `core/panic_log/`, `apps/ui_runtime` persistence half | crash ring, settings/key store on flash | keep | unchanged |
| S8 | config pipeline | `xtask/`, `configs/`, `band_plans/` | TOML → cargo invocation + baked constants | extend schema (§8). **Audio profiles done 2026-09-10:** `profiles/pico2_audio_app` (`app = "pico2_audio"`), `build.rs` validates `role` / `link_modes` / `[audio]` against `core/link_mode` and `core/audio` and bakes `ROLE` / `FREQUENCY_HZ` / `LINK` / `KEYS`; xtask unchanged | `cargo xtask build <every config>` succeeds (`pico2_rack`, `pico2_pack` in CI) |
| S9 | display, joystick drivers | `drivers/display/st7789`, `drivers/input/joystick5way` | as today | keep; add an SSD1306/encoder pair for the rack later | unchanged |
| S10 | boards / ports | `boards/t114`, `boards/dx_lr30`, new `boards/pico2`, `boards/<pack>`, `boards/<rack2>`; `ports/embassy_rp` | pin maps, HAL setup, flash layout, PIO programs for I2S/TDM/direct-mode | keep; add RP2350 | resources compile for every profile |

### 5.2 MIDI-only

| # | Component | Path | What | Reuse | Done when |
|---|-----------|------|------|-------|-----------|
| M1 | midi payload | `core/midi/` (from `core/link/{midi_tx,state,sysex}` + MIDI parsers of `midi_packet_v1`) | queue, priorities, retransmit credits, stuck-note state, SysEx reassembly | move | host tests move and pass |
| M2 | midi runtime | `runtime/midi/` (from `core/link_runtime`) | TX/RX loops, diversity merge, scan, live reconfig | make generic over `Phy` | T114 UI profiles behave identically; diversity log shows the same loss figures as before |
| M3 | SX1262 phy adapter | `drivers/phy/sx126x/` (wraps `drivers/radio/sx126x`) | `Phy` with `kind = PacketRadio` | wrap | radio_bench passes through the adapter |
| M4 | DIN driver, MIDI apps | unchanged | | keep | unchanged |

### 5.3 Audio-only

| # | Component | Path | What | Done when |
|---|-----------|------|------|-----------|
| A0 | codec plug-in contract | `core/codec/` | Every codec implements `Encoder`/`Decoder` at group granularity with a fixed `bits_per_group()` and an `algorithmic_delay()`; the transport reads both and never inspects codec bits. Three additions needed before FEC and multi-codec products: a `codec_id` registry carried in the stream frame, a per-frame **codec side-info** field (2 bits today: the adaptive stereo domain from `Encoder::side_info`, applied via `Decoder::apply_side_info` so a pack that concealed groups re-synchronises), and a per-codec **protection map** (which bit positions in a group are "important", e.g. the mid channel's low-band codes) so unequal error protection can be applied generically | a profile can name any preset and both ends agree; the simulator runs every preset through the same transport |
| A1 | codec | `core/codec/` | `Codec` trait at **group** granularity: 4 samples per channel in, a fixed number of bits out, state resettable on loss, no frame-level adaptation. `ima_adpcm` (bring-up), `mulaw`, `pcm` (bench, mono only fits), then `sbadpcm` per `ROADMAP.md` "Codec engineering" with fixed per-band allocation (27 or 32 bits per group per mix) | host round-trip tests; SNR and PEAQ-style figures per codec; ABX against the reference on real IEMs for `sbadpcm` |
| A1a | link modes | `core/link_mode/` | `LinkMode` = codec preset + `Fec` (`DetectOnly`, `Block45LowBand`, `Block45All`); derives parity bits per block, on-air rate per mix count, `fits()` against the 1 Mb/s carrier and the §4.6 latency estimate. Shipping set `standard` (default), `low_latency`, `direct`, `range`. **Done 2026-09-10** (5 host tests pin the §4.6 table) | transport and UI consume `LinkMode` instead of separate codec/FEC keys; xtask refuses a `link_modes` list containing a mode that does not fit the profile's `carrier_mode` |
| A2 | audio transport | `core/audio/` | Block/group layout (§4.6), **byte-granular pump** that hands the PHY each group's bits as the codec emits them, group-level jitter buffer and diversity merge, PLC, mute-on-loss policy, clock recovery from the recovered bit clock, stream filter; **multiplexes 2–3 mixes per block on one carrier from day one** (route A needs it, and it is the same code the wideband PHY needs). The stream frame of §4.3 remains the format for PHYs that carry whole frames per slot. **Core done 2026-09-10** (`osrf-audio`: `BlockPlan`, `Transmitter`, `Receiver` with per-mix FEC, per-group concealment, diversity dedup by period, listen mapping, plan-mismatch detection; 9 unit tests + 4 simulator tests; `codec-lab link` runs real audio through it). Not yet: the async pump for embassy, clock recovery, AEAD (see R16) | simulator: WAV through S4's loss model produces the expected concealment; one dropped frame makes no click; 8-sub-slot simulator shape delivers only the selected stream |
| A3 | audio I/O | `drivers/audio/` | `AudioSource`/`AudioSink` traits over DMA double buffers; RP2350 PIO I2S and TDM implementations live in `ports/embassy_rp` | Pico 2 + I2S DAC plays a sine; 4-ch TDM ADC loops back to it |
| A4 | Si4463 driver | `drivers/radio/si446x/` | Property/command API over SPI (`embedded-hal`), WDS-generated property tables as data, packet mode, direct mode setup, RSSI, diversity GPIO control, CW test. **Written 2026-09-10, not yet run on hardware** (`osrf-radio-si446x`: CTS-polled command / property layer, `POWER_UP` + `PART_INFO`, WDS table loader that checks the crystal, `set_frequency` from the Si4463 band table (470 MHz = outdiv 8, band 2), deviation and TX data-rate math, PA level, GPIO functions, interrupt masks, packet TX / RX through the FIFO with `START_TX.TX_LEN` / `START_RX.RX_LEN`, RSSI, direct-mode pin routing and PN9 / CW test carrier; 10 host tests on a mock SPI pin the byte sequences). Command ids, property addresses, GPIO functions, states and the band table were cross-checked against RadioHead `RH_RF24` and Zak Kemble's `Si446x`. Direct-mode start, the test carrier and the `TX_LEN` / `RX_LEN` override semantics are readings of the API text marked *unverified* in the code. WDS tables generated 2026-09-10 for all three carriers (`tables::gfsk2_100k_50k_30m` bring-up, `gfsk2_500k_125k_30m` = `single_narrow`, `gfsk4_500k_250k_30m` = `dual` at 1 Mb/s), each with WDS's C2 ROM patch for ROM id 3; `tables/wds2rs.py` converts headers and the WDS sources are kept under `tables/wds/`. Their `FREQ_CONTROL`, `DATA_RATE` and `FREQ_DEV` bytes equal the driver's own math (4-FSK: symbol rate, outer deviation), pinned by host tests | radio_bench-style TX/RX between two modules in packet mode |
| A5 | Si4463 direct-mode phy adapter | `drivers/phy/si446x_stream/` | `Phy` with `kind = ContinuousStream`: PIO bitstream TX/RX clocked by the Si4463 data clocks with DMA rings, in-band sync word + block header every 333 µs, sync hunt and re-acquisition (short 0xAA run per block), recovered-clock measurement for the pack PLL, sync tick; **primary path as of 2026-09-08**. Long-packet variant (packet handler sync, infinite-receive RX) behind a feature flag as the fallback. **Framing half done 2026-09-10, board-independent** (`core/stream`, `osrf-stream`): block = 16-bit sync + 8-bit header + 38-byte payload + 4 guard bits = 332 bits, 996 kb/s = 498 ksym/s 4-GFSK (`DUAL_996K`); the header carries the absolute period without spending 32 bits on it (phase nibble + one nibble of the 8-block base per block, known 8 blocks after lock, then predicted and re-verified every cycle, two agreeing disagreeing cycles replace a wrongly read base); the deframer hunts bit by bit, confirms a candidate one block later, tolerates 2 bit errors per sync word and 3 consecutive misses (1 ms) before re-hunting; `StreamPhy<BitPort>` is the `Phy` over any word pipe. Host tests: clean, BER 1e-3 (no unlock, all periods consecutive), 10 ms fade (re-locked on the remembered grid the first clean block after it), one-bit clock slips both ways (no wrong period delivered, re-lock one bit off the grid), 2 Mbit of noise (no lock), wrong base at lock (corrected once three cycles agree). **Audio through it (`codec-lab link --phy stream`, same day):** every link mode through the framer, bit-level fades / bit errors / clock slips and the deframer equals the frame-level simulator within 0.3 dB in every condition; a 5 ms fade costs 18 blocks (15 faded + 2 missed sync words + 1), a clock slip ~3 blocks. Transport now sends bare blocks on stream PHYs (`FrameLayout::bare`; the PHY's period replaces the 4-byte frame header). **Adapter and port written 2026-09-10, untested on hardware:** `drivers/phy/si446x_stream` (`Si446xStreamPhy`: brings the chip up with the driver's `Setup`, configures the two direct-mode GPIOs for the role the first `tx` / `rx` reveals, starts the chip, RSSI from the chip; wraps `StreamPhy` over a board `BitPort`), `boards/pico2::direct` (PIO1 SM0 on Pico GPIO 0 = data, 1 = clock; TX program changes the data pin after the falling clock edge, RX samples on the rising edge, both edges assumed), and `phy = "si446x_stream"` / `carrier_mode` in the audio profile so `configs/pico2_rack_si4463.toml` / `pico2_pack_si4463.toml` run the same audio app on it. Still hardware-bound: the clock edges, recovered-clock measurement for the pack PLL, the 4-GFSK direct-mode question (R2), fade re-acquisition on the real modem (R1) | two Pico 2 + module pairs stream 500 µs slots for an hour; slot loss and re-acquisition time logged |
| A6 | Si4463 packet phy adapter | `drivers/phy/si446x_packet/` | fallback `Phy` with `kind = PacketRadio`. **Written 2026-09-10, not yet run on hardware** (`osrf-phy-si446x-packet`: fixed-length packets of `payload_max` bytes = length byte + frame + padding through the merged 129-byte FIFO, `START_TX.TX_LEN` / `START_RX.RX_LEN` so the table's field layout does not matter, CRC failures reported as `crc_ok = false`, `Si446xConfig::BENCH_470` = 2-GFSK 100 kb/s 50 kHz on 470 MHz with `NO_TABLE`; the dBm-to-`PA_PWR_LVL` map is a placeholder). `boards/pico2` wires the module on SPI1 (see the board table) and `pico2_radio_tx` / `pico2_radio_rx` run `radio_bench` through it | same bench, 1 ms slots |
| A7 | audio runtime | `runtime/audio/` | Wires A1 + A2 + A3 + `Phy` + FEC + AEAD + stats + UI signals; roles `iem_tx`, `iem_rx`, later `mic_tx`, `mic_rx`; N radios on the rack side, 2-branch diversity on the pack side. **Rack inputs routed 2026-09-11:** the pump reads a `MixFeed` (one block per mix) instead of one source per mix; `core/audio::input` supplies it from any set of captures through a per-mix route table (§8 `[audio] input` / `routes`); **clock rate matching 2026-09-11** on both ends (`rate_match`, §4.6) | first stereo link end to end |
| A8 | audio UI | additions to `core/ui` | link quality per branch, mix select, mute state, codec, latency readout, rack: per-channel level and RF. **Pack and rack screens done 2026-09-10** (`core/ui::audio`): roles `Pack` / `Rack` with their own menus; `AudioStatus` snapshot on `UiState` (keyed / rack fingerprint / unknown key, mode, layout, labels, RSSI per branch, concealed and gated per second, latency); pack idle (rack, mix + listen, mode + latency, RSSI A/B, loss + volume), Mix select by label, Listen (hidden on a mono mix), Volume in 5 % steps, Audio Stats; rack idle (mode, power, layout, labels) and Link mode select; commands `ApplyMix` / `ApplyListen` / `ApplyVolume` / `ApplyLinkMode`; settings fields `mix`, `listen`, `volume`, `link_mode` (persistence keys still to add in `apps/ui_runtime`). **Display ordered 2026-09-10**: AITRIP 2.0″ 240×320 ST7789V SPI module (no touch). The ST7789 driver now takes a `Geometry` (size, RAM offsets, MADCTL) and a framebuffer of any size (`FramebufferN`; 320×240 is 150 KB, fine on the RP2350), and `boards/pico2::resources_pack` wires the panel on SPI0 (SCK 18, MOSI 19, CS 17, DC 20, RES 26, backlight 22) and the joystick on 16 / 27 / 2 / 3 / 28, the SX1262's GPIOs, so a unit is a bench board or a pack. `pico2_pack_ui` draws the pack screens with a made-up status and walks the menus from the joystick (compile-only). Not yet: the live `AudioStatus` feed and the commands into the audio runtime (`ui = "pack"` in the profile), per-channel levels on the rack | screens render in host UI tests (6 added, 70 total). **Live on the Pico 2 pack 2026-09-11** (`ui = "pack"`): the audio task publishes an `AudioStatus` snapshot (key state, labels, RSSI per branch, concealed and gated per second, latency) once a second and on every control event through `osrf_app_audio_link::PackLink`, and the UI's mix / listen / volume commands go back the same way — mix swaps the decoder for the mix's width and re-arms the receiver, listen and volume apply in the audio task (`volume_gain`, square law). Settings are not yet persisted on the Pico 2 (no flash driver wired); the `pico2_pack_ui` profile stays as the no-link panel test. **Rack UI live the same day** (`ui = "rack"`, `core/ui::rack`): the Idle screen shows one strip per mix (label, source in words, horizontal meter, left on top), the **Sources** picker is a grid of input channels grouped under slot headings with a live pixel meter under every cell — pairs for a stereo mix, single channels for a mono one, a two-step left/right pick for a split stereo route — laid out in cells from the panel size so other panels get more or fewer per row and anything taller scrolls; the link mode menu rebuilds the running pump and the beacon carries the mode to the packs. `RackLink` carries the commands and a ten-per-second `RackView` (slots, levels, routes); routes persist as flat channel numbers in `Settings` (slot-relative once slot discovery exists). `tools/ui_preview` renders every screen to PNG for layout checks. **Persistence on the Pico 2 2026-09-11:** the settings load/save code moved from `apps/ui_runtime` into `core/persist` (shared with the T114), routes gained two keys, and the Pico 2 keeps its settings in the top 8 KB of flash (`boards/pico2::storage`); both UIs load at boot and save on every change. **Channel and Scan 2026-09-11:** the audio profiles take `band_plans`, the Channel / Band Plan menus retune the unit's own Si4463 (`RadioCommand::Frequency`, the stream adapter re-enters its role on the next block), and the Scan screen from the MIDI UI sweeps the plan on the unit's receiver (`RadioCommand::Scan`, three RSSI reads per channel after a 400 µs settle, ~1 ms per channel; a rack stops transmitting meanwhile). Packs do not follow a rack's channel yet — manual on both ends until pairing (S1) carries it |
| A9 | host tools | `tools/audio_sim/` | desktop: run A1 + A2 + S4 + S5 on WAV files, loss vs quality, latency accounting | used in CI |
| A10 | control API and network | `apps/control_api/`, `drivers/net/w5500` (or `embassy-net-wiznet` as a dependency), `ports/embassy_rp` USB network class | One settings/status service on the rack over `embassy-net`: mDNS discovery, request/response and events, per-pack telemetry from the step H return slot, band scan; served identically over the W5500 and over USB-NCM; the front-panel UI becomes a client of it (§3.10, D13) | a laptop on the venue switch and one on USB both see the rack, set a frequency, and watch a pack's RSSI move |

### 5.4 Hardware milestones

| # | Item | Done when |
|---|------|-----------|
| H0 | Converters (chosen 2026-09-08; **revised 2026-09-11: the analog input is a stereo module per §3.9, so the part becomes the 2-channel TLV320ADC5120 of the same family, its low-latency filter figure still to be confirmed on its own datasheet**): **TLV320ADC5140** for input, 4 channels in one chip with TDM out, differential line inputs at 2 Vrms full scale, and an ultra-low-latency decimation filter of **4.1 samples at 48 kHz (85 µs)** versus 17 samples (0.35 ms) in linear-phase mode (**verified**, datasheet Tables 22 and 40). For the bench: the **ADC5140EVM-PDK** ($199, includes the AC-MB motherboard, terminal-block inputs, TDM/I2S header) or a bare ADC5140 breakout if one turns up. Combo jacks: Neutrik NCJ6FA-V (XLR/TRS, panel or PCB) into a balanced receiver (THAT1206 breakouts, SparkFun BOB-14002, retired but ~$5 at distributors) or a resistive pad into the ADC's differential inputs; +4 dBu nominal with +22 dBu peaks needs ~14 dB of pad before a 2 Vrms converter. No off-the-shelf board with combo jacks and I2S/TDM out exists; the nearest is the **Teensy 8x8 Audio board** (Tindie, $22 main board + $3 "XLR Combo Wing" with four combo jacks, four TLV320AIC3104 codecs, TDM, mic-to-line balanced inputs −54 to +10 dBm; TDM on Teensy 4.x pins, I2C through a PCA9546; the author has a Pico library for the same codec, so an RP2350 host is plausible but unproven, and the AIC3104's decimation filter is ~17 samples, no low-latency mode) **Cheapest bench input (chosen 2026-09-08): two ES8388 codec modules** (PCB Artists on Tindie, $20 each with all codec pins on 0.1" headers; generic AliExpress boards $5–8). ES8388: stereo ADC, 95 dB SNR, full scale 1.0 Vrms at 3.3 V, input PGA 0–24 dB in 3 dB steps plus digital volume, single-ended / pseudo- / fully-differential input modes, MCLK must come from the host (**verified**, datasheet). Not the Waveshare WM8960 board: it has onboard MEMS mics and no line input on its header. Mixer feed needs a ~20 dB pad (10 kΩ series, 1 kΩ shunt per leg) so +22 dBu peaks land under 1 Vrms, or use the console's phones output with its level knob for the first tests. Both modules run as clock slaves from one RP2350-generated MCLK/BCLK/LRCLK; one PIO state machine reads both data pins | parts on the bench; ADC-to-TDM loopback measured with a scope |
| H1 | Bench kit (list finalised 2026-09-08; **superseded 2026-09-10 by the no-solder order in §7 step C**: AS10-M4463D-SMA radios, Pico 2 with headers, Teensy Audio Shield Rev D). Original list kept for the parts still relevant (measurement, WDS3). **Radio:** 4× Ebyte E30-400M20S(4463) (LCSC C2965516, ~$4.67), 4× IPEX/u.FL-to-SMA bulkhead pigtails, 4× 470–530 MHz SMA whips (Shure UA700-class or generic) plus the ATW-R3250 antenna for comparison, stamp-hole-to-2.54 mm adapter boards or direct wires (Ebyte's E30-400MBL-01 test board is not a usable host). **Host:** 3× Raspberry Pi Pico 2 (RP2350), 1× Raspberry Pi Debug Probe (SWD + UART for probe-rs / defmt-rtt), breadboards, jumper wire, 1–2× 3.3 V regulator breakouts (two E30s transmitting draw ~200 mA, more than the Pico's regulator should carry with a codec on it). **Audio in (rack):** 2× ES8388 codec modules (PCB Artists $20 or generic $5–8), resistor pads (10 kΩ series / 1 kΩ shunt per leg) or the console phones output for level, XLR/TRS-to-bare-wire leads. **Audio out (pack):** 1–2× UDA1334A I2S DAC boards (Adafruit or CJMCU-1334 clone, 3.5 mm jack, no MCLK needed) or PCM5102A boards; IEMs. **Measurement:** NanoVNA (antenna S11), TinySA Ultra (occupied bandwidth and the WMAS mask, §3.7), a 2-channel oscilloscope for analog-in-to-analog-out latency (or a USB scope if none on hand); an RTL-SDR dongle is an acceptable stand-in for the TinySA for spectrum shape only. **Software:** Silicon Labs WDS3 (Windows, free) to generate the Si4463 property tables; a Windows VM if needed. Total well under $400 excluding test instruments | on the bench |
| H2 | Pack rev 1: RP2350, 2× Si4463, SMA + headphone-cable pickup with diplexer, DAC + headphone amp, battery, small display, USB-C. Copy the Si4463 reference match and layout; leave a full tunable matching footprint. **Bench layout fixed 2026-09-10 on a Pico 2 with every header GPIO used** (`boards/pico2::resources_diversity_pack`, `configs/pico2_pack_div.toml`): both radios and the 2.0″ ST7789 on one SPI bus (chip selects 13 / 16 / 17), one shutdown line, no nIRQ, direct-mode data / clock on 0 / 1 and 2 / 3, joystick on 7 / 18 / 19 / 27 / 28; the audio app drains both branches into one transport with dedup by period (`run_pack_diversity`). The custom PCB (RP2350A's 30 or RP2350B's 48 GPIOs) will not need the sharing | VNA S11 < −10 dB on the assembled pack across 470–510; walk test PER logged per branch |
| H3 | Rack rev 1 (half rack): **RP2350B** (48 GPIO; ~40 used, §3.9), **two half-width input slots** each carrying a stereo analog module (2 combo jacks → ADC5120) or the Ultranet module, W5500 Ethernet (§3.10), 2× Si4463 + PA + SMA so it can run one or two `dual` carriers (four stereo mixes) or two `narrow` carriers (D11), shared TCXO for ADC and radios, OLED + encoder, USB-C, external supply | two mixes on one carrier to two packs through a rehearsal; the TinySA capture shows one ~1.3 MHz carrier inside the WMAS mask. **Radio as a certifiable module (decided 2026-09-12):** the Si4463 with its 470–608 front end (broadband match, harmonic low-pass, receive preselector, antenna switch) is a separate card with its own shield can and regulator, buffered inputs and a fixed antenna connector, so it takes one FCC modular grant (published US lab pricing 2026-09-12: Compliance Testing, Tempe AZ, lists unlicensed transmitters at $9–12k all-in; MarkReady's breakdown of a $10k custom single-band job is ~45 % chamber time, ~20 % TCB review, the rest documentation) that every host reuses — or at a recognised offshore lab (JJR Lab Shenzhen, A2LA since 2025-05, publishes ~$3k for a single-channel transmitter-plus-receiver job, $600 Part 15B; BACL quotes by email and is also a TCB) $3–6k for the module plus $1–2k TCB; hosts then need only Part 15B ($3–5k at a US lab, $0.6–1k offshore). Verify any lab in the FCC Test Firm Search and check its A2LA scope lists Part 15 Subpart C / ANSI C63.10 before paying, receive-only packs likewise, body-worn transmitters add RF exposure (SAR, or power under the KDB 447498 exclusion). A radio that is just a region of the main board cannot be approved this way. **Rev A design on paper 2026-09-12** in `hardware/` (README there): class-E match designed at 535 MHz with a deliberately low-Q tank (C0 15 pF, ≤ 0.5 dB calculated mismatch across 470–608), a 5th-order elliptic harmonic low-pass on the antenna port (≥ 43 dB from 940 MHz calculated, ≥ 35 dB worst case over part tolerances), PE4259 switch driven by the chip's TX_STATE pin, 3rd-order high-pass plus the AN643 4-element balun on receive, 74LVC buffers on every host line, TPS7A2033 regulator, u.FL antenna pad, SKiDL netlist that ERCs clean; nothing built or measured. One consequence for §3.9: a self-contained module carries **its own 30 MHz TCXO**, so the host clock generator does not set the air rate; the rate matchers already in the firmware cover the console-vs-card difference. **Later the same day:** the card is a KiCad project (schematic from SKiDL on KiCad's libraries, KiCad ERC clean) with a placed, unrouted 26 × 30 mm four-layer board; the half-rack mainboard rev A is a schematic too (`hardware/mainboard`: RP2350B with its pin map, two card landings, two 2 × 12 module slots wired for two lanes in, Si5351A MCLK in internal-clock mode, W5500 + magjack, USB-C, display and joystick headers, 12 V in with 5 V and 3.3 V bucks; KiCad ERC clean, 79 parts) and the enclosure is a CadQuery model (`hardware/chassis`: 200 × 43 × 190 mm folded shell (W×H×D; frozen at these dims per D44), lid, both panels, ears). **Module mechanics decided while laying them out (2026-09-12):** an input module is a 60 × 32 mm card standing vertically behind the rear panel, connectors facing the panel through the slot cutout, a right-angle 2 × 12 socket on its bottom edge dropping onto a vertical header on the mainboard 24 mm behind the panel, and a 66 × 38 mm faceplate that the connectors screw to and the panel's two captive screws hold; the analog card uses NCJ6FA-V combo jacks and the TLV320ADC5120 (with a 5:1 input pad so +4 dBu sits ~18 dB under full scale), the Ultranet card two vertical RJ45s, two CS8416s in software mode (U1 recovers the clock and drives the slot's BCLK/FCLK/CLK_REC, U2 slaved), and a buffered thru from the CS8416 passthrough outputs; the Ultranet pair assignment (1-2 and 3-6) is an assumption to measure on a P16. The radio card is routed (own grid router, DRC clean); the mainboard and module cards are placed by script and routed with Freerouting (after `freeroute.py` learned to drop every plane pin its own via first, both modules route completely; mainboard numbers in `hardware/README.md`), and `hardware/chassis/render_assembly.py` renders the whole unit with the lid off. **Module mechanics revised the same evening:** a module is a 60 × 50 mm card lying coplanar with the mainboard in a 128 × 52 mm notch at its rear-left, horizontal connectors on its rear edge through a per-module 66 × 38 mm faceplate that sits outside the rear panel on two thumbscrews, the card sliding in from the rear on card guides until the **DIN 41612 half-size angled socket (type 2R, 32 contacts, rows a and c) on its front edge lands on the angled type 2C plug** pointing rearward off the notch edge (rev F: the Eurocard connector, shrouded both sides, keyed, a few dollars a half; rev E's 48-way had a reserved SPI and spares nothing used; the X32's slot is the same idea with a JAE TX24/TX25 1.27 mm pair at about the Samtec's price; rev D the same day was a bare 2.54 mm pin-header pair, dropped as bendable, rev C a Samtec MEC1-120 edge-mount card-edge socket at ~$7, dropped on cost, rev B a Samtec MECF-20 whose KiCad "Socket_Horizontal" footprint is a vertical socket; the notch is 130 × 64 mm with a 13 mm strip left at the far left under the left antenna; the 3 mm rear panel has one window over both bays with tapped thumbscrew holes above and below each bay, so single 66 mm plates sit side by side and a **double-width module** (126.5 mm, both sockets, 132.5 mm plate on all four screws) takes a Dante Brooklyn or an AES50 card with eight input lanes; outer grooved rails plus a fixed low ledge between the bays guide either width; **unverified**: the 4.1 mm edge-to-edge gap when seated, to measure on the first pair) (`hardware/tools/slot.py`, rev F: 32 pins, nine grounds, 5 V, 3.3 V, reserved 12 V, four lanes each way, clocks, recovered clock, lock, presence, interrupt, I2C, reset, reserved SPI, two spare GPIO; hosts drive nothing they do not implement, modules leave unimplemented pins open, the module EEPROM names its revision). Panels (2026-09-12 evening): the two antenna bulkheads sit high on the rear panel at its far left and above the DC jack, as far apart as the box allows (R5: one antenna per radio; the single-radio build leaves the second hole out), Ethernet, USB-C and DC sit low at the heights the connector models give; the front carries the 2.0" IPS display in landscape (the largest standard glass, 34.6 mm tall, that fits the 40 mm inside height: a 2.2" is 38.5, a 2.4" 42.7), the 5-way joystick, a 5 mm IR sync LED (GPIO47, low-side switched) and a 12 mm latching power switch in the 12 V line (header J12). Connector 3D models for the Neutrik combo jack and the HanRun magjack come from LCSC (C368458, C12074) via easyeda2kicad, which also makes them JLCPCB-assemblable parts; the Ultranet card uses the magjacks' own transformers. **Radio card rev B (2026-09-13, `hardware/tools/radio_slot.py`):** the card is an **M.2 2230 key-E module** (22 × 30 mm, KiCad's card-edge footprint, hard rule: 3.3 V and ground exactly where key E puts them, so a WiFi card in our socket or our card in a laptop sees only 3.3 V and ground on its power pins) and the rack carries a standard top-mount key-E socket (TE 2199230-4 class, ~$1, generated footprint with the spec's flat SMT stand-off pad 28.25 mm behind the socket centreline on the ground net; module seating plane 1.75 mm from the socket centreline per spec figure 51, a reference dimension) — a plug-in, replaceable radio. The same card is **soldered flat in the pack**: everything a host uses is on the even (bottom-side) fingers, so the soldered host's landing is 33 pads at 0.5 mm under those fingers plus one 5 × 5 mm bare ground pad on the card's underside (Jacob's suggestion; it replaced the first cut, castellations on the card's sides, which had cost most of a day of routing); the odd (top) side carries only grounds, six reserved differential pairs for a future wideband card and spares. Pins keep key-E meanings where they fit (PCM = a TDM audio port for a card with its own processor, UART = debug, I2C = the card's 24AA02E48 ID EEPROM at 0x50, ALERT# = nIRQ, PERST# = nRST, SUSCLK = an optional reference clock in). The card takes 3.3 V only and makes its own 3.0 V (TPS7A2030) for the radio, TCXO, switch and chip-side buffers, which keeps the module's own regulation for KDB 996369; the PA loses up to ~0.8 dB at the top of the band against the 3.3 V design point (unverified). Buffers: the octal SN74LVC8T245 from estimates 3e did not survive the pin count (SDO's tri-state and DATA's direction each need their own gate), so it is three 74LVC2G34 in SC-70, a 74LVC1G125 and a 74LVC1T45 — a third of the octal's area. The half-rack host has no GPIO left for nPRESENT or nRST; it detects a card by the EEPROM's acknowledge and leaves nRST open, as the contract allows. ENIG fingers for a card that will be soldered (hard gold does not solder well; ENIG survives the few insertions a rack card sees). The mainboard with the sockets routes completely at 50 Freerouting passes (1672 tracks, 304 vias; fewer passes leave a connection or two open). Rear panel: two BNC bulkheads for the antennas (D15). Nothing made or measured |
| H4 | Front-end filtering pass on both boards (preselector or switched 470–540 / 540–608) | blocker test with a wireless mic transmitter at 1 m |
| H5 | 470–608 matching | TX power and RX sensitivity flat within 3 dB across the range |
| H6 | Ultranet input module: two AES3 receiver chips (one per pair, 192 kHz stereo I2S out each), balanced line receivers from the RJ45, a buffered thru port, lock lines to the host, ID EEPROM (§3.9). The PIO decoder is the later cost-down, no longer the plan of record (revised 2026-09-11) | 16 channels arrive from an X32 Rack P16 port, the router picks any two into a mix, the thru port feeds a P16-M, `clock_source = ultranet_a` locks the rack and the packs to the console |

---

## 6. What to reuse from OpenStageRF, what to rewrite, how to compartmentalise

Based on a crate-by-crate survey done 2026-09-08 (line numbers refer to commit `c1dba8f`).

### 6.1 Reuse unchanged

| Crate | Lines | Why it is clean |
|-------|------:|-----------------|
| `crypto` | 440 | No MIDI, no radio, no vendor code. Only change: 8-byte tags for AES-CCM |
| `core/ui` | 4 827 | Zero MIDI references; `Settings` has four fields; menus are static data; renderer is `DrawTarget`-generic |
| `core/panic_log` | 153 | Generic over `sequential-storage` |
| `apps/ui_runtime` persistence (`lib.rs:789` to end) | ~330 | Generic over `MultiwriteNorFlash` |
| `drivers/display/st7789`, `drivers/input/joystick5way` | 555 + 580 | Generic |
| `xtask`, `configs/`, `band_plans/` | 473 + TOML | Generic; the audit rule already forbids vendor HALs outside `boards/` and `ports/` |
| `boards/t114` | 2 416 | Stays the MIDI host board |
| `drivers/radio/sx126x` | 978 | Stays MIDI's radio; gets a thin `Phy` adapter |

### 6.2 Split along an existing seam

| Crate | Generic part (keep in shared crate) | MIDI part (move to `core/midi`) |
|-------|-------------------------------------|---------------------------------|
| `protocols/midi_packet_v1` (898 lines) | 11-byte header, `encode`/`decode`, `PacketReplayWindow32`, `EventReplayWindow16` (~450 lines); `event_type 0x10–0x1F` is already reserved for audio | `ChannelVoiceIter`, `midi_message_length`, SysEx fragment encode/parse (~450 lines) |
| `core/link` (3 296 lines) | `LinkSender`, `LinkReceiver`, AEAD in place with header as AAD, `WatchdogTimer`, `HeartbeatTimer` (~700 lines) | `midi_tx.rs`, `state.rs`, `sysex.rs` (1 950 lines); `RxEvent` becomes a generic body with a MIDI newtype |

Two things in the generic part change for audio: `MAX_BODY_LEN = 53` and
`HEADER_LEN = 11` are SX1262 sizes and become PHY-provided (`max_frame_len`); and
`core/link/src/lib.rs:305-338` documents in-order delivery as an assumption, which
audio's jitter buffer removes by reordering on `seq`.

### 6.3 Rewrite

| Crate | Lines | Why |
|-------|------:|-----|
| `core/link_runtime` | 2 710 | `Sx1262Radio<...>` is in every signature (`configure_radio :726`, `run_tx :900`, `run_rx :2605`, `run_rx_diversity :2670`); `LinkConfig` embeds GFSK enums; the loop shape is the opposite of a fixed-cadence pump. Becomes `runtime/midi` generic over `Phy`; `runtime/audio` is new. Carry over by hand: the two-task diversity topology, `LinkStatsCell`, `ScanController`, the `*Signal` plumbing, and the radio self-heal probes |
| `docs/audio.md` | 1 035 | Its retransmit-versus-FEC reasoning and "what carries over" table (lines 66–128) stay correct and should be folded into this plan; its hardware chapters are superseded |

### 6.4 Compartmentalisation rules (add to `AGENTS.md` and `xtask audit`)

1. `core/*` crates may depend on `core/frame`, `core/transport`, `core/phy_api`,
   `core/fec`, `crypto` and framework crates only. Nothing in `core/` names a
   concrete PHY, radio, or host chip.
2. `runtime/*` sees a concrete `Phy` only as a generic parameter, never by import.
3. `drivers/phy/*` are the only crates that import a radio driver, and the only
   crates allowed to know packet-versus-stream.
4. Vendor HALs (`embassy-nrf`, `embassy-stm32`, `embassy-rp`) only in `boards/` and
   `ports/`. PIO programs live in `ports/embassy_rp` behind the `drivers/audio` and
   `drivers/phy/si446x_stream` traits.
5. `modem/*` (future FPGA) is not a Cargo workspace member; its contract with Rust is
   `docs/modem_protocol.md`.
6. A crate that mentions MIDI lives under `core/midi`, `drivers/midi` or `apps/midi_*`.
   A crate that mentions I2S, DAC, codec or PLC lives under `core/audio`, `core/codec`
   or `drivers/audio`. Shared crates mention neither.

---

## 7. Build order

Each step ends with a test on real hardware where hardware is involved, and every
step leaves the MIDI product working.

### Step A: rename and refactor (no new behaviour)

1. Choose the name, rename crates, env vars, key file, metadata.
2. Extract `core/frame`; move MIDI parsers and `midi_tx`/`state`/`sysex` to `core/midi`;
   generalise the rest of `core/link` into `core/transport`.
3. Add `core/phy_api` with `Phy`, `PhyCaps`, and the simulator PHY (1-slot and 8-slot
   shapes, internal/external FEC flags).
4. `drivers/phy/sx126x` adapter; make `core/link_runtime` generic over `Phy` and
   rename it `runtime/midi`.
5. Extend `xtask audit` with §6.4.

Done when: every profile in the AGENTS.md build loop compiles, and the standard
`ui_bench_tx` / `ui_rx` recipe on two T114s reports 0 missed notes with loss and
error columns consistent with the last good `link_rxNN.log`.

**Status 2026-09-10.** A.3 and the adapter half of A.4 are done on branch
`phy-sx126x` (cut from `main`, one commit): `core/phy_api` and `drivers/phy/sx126x`,
with `apps/radio_bench` driving the radio only through `Phy` so the `*_radio_tx` /
`*_radio_rx` profiles are the adapter's hardware test. The MIDI runtime still drives
the driver directly. Sequence agreed with the maintainer: run the radio bench on two
T114s, merge, run the zero-missed-notes recipe, release the MIDI system; then rebase
`audio-refactor` onto `main` (the `core/phy_api` files are identical on both sides).
The runtime conversion (rest of A.4) and the rename (A.1) come after the release,
on their own branches, because the conversion touches ~40 radio call sites
including the cancel-safe `wait_irq` / `read_packet` split that the trait must first
grow a `wait_rx` for.

### Step B: audio on the desktop (no hardware)

**Status 2026-09-10 (end of day): steps B.1–B.4 done on branch `audio-refactor`.**
Crates, all no_std/no alloc, all host-tested, thumbv7m-clean, `xtask audit` clean:

| crate | what | tests |
|-------|------|------:|
| `core/codec` | `Encoder`/`Decoder` at group granularity; sub-band ADPCM with adaptive stereo (`sb384as` default, `sb324as`), full-band `fb384`, mono twins `sb192m`/`sb168m`/`fb192m`; lab presets incl. narrow mono 120–144 kb/s | 19 |
| `core/link_mode` | the four link modes, carrier layouts (2 stereo / 4 mono / 1+2 / 1), widths, `Listen`, BCH parameters per mode and width, budgets and latency derived and pinned | 9 |
| `core/fec` | even parity; shortened binary BCH over GF(2^7)/GF(2^8), t ≤ 4, const generators | 5 |
| `core/phy_api` | `Phy`, `PhyCaps`; simulator PHY (`sim`): per-branch fades, BER, delay/jitter; stream, packet and 8-slot superframe shapes | 6 |
| `core/audio` | the 333 µs block: descriptor, per-mix groups and parity, AES-CTR keystream, 1-byte tag inside the codewords, receiver with per-mix FEC, per-group concealment, diversity dedup, re-arm, listen, authenticated plan change | 10 + 4 over the simulator |
| `crypto` `stream` | keystream + tag | 3 |
| `tools/codec_lab` | `report`, `run`, `blind`, `sweep`, and `link` (WAV through the whole chain over the simulator) | — |

Results are in §4.6 and `tools/codec_lab/README.md`. Not done from the original
list: CI golden files (B "done when"); `tools/audio_sim` was folded into
`codec-lab link`. Open items carried forward: the control block (§4.3a), the
embassy pump (`runtime/audio`), the mic-link codec (mono floor is 192 kb/s; §4.6).

**Earlier status 2026-09-10 (morning): codec tuned, transport not started.** Default codec `sb384as`
(adaptive stereo: mid/side normally, L/R or R/L on hard-panned material, decided
from the decoded signal at both ends; 16-tap QMF, 0.875 ms) sits ~3–4 dB behind
aptX at 384 kb/s on three reference tracks and is not distinguishable from its
24-tap and noise-shaped variants in blind listening; fixed M/S was audibly leaking
noise into the silent ear of a hard pan, which the adaptive mode fixes without bits
or delay. A zero-delay full-band variant `fb384` matches it on SNR and is the
lowest-latency mode; `sb324as` is rated clean and is the extra-FEC / third-mix
mode; IMA is out (no loss recovery). The codec exposes 2 bits of side info (the
stereo domain) that the stream frame header must carry so a pack resynchronises
after a fade (A0). Leak rates and concealment were set for loss recovery; the tool
models fades (`--burst`). Details: `tools/codec_lab/README.md`.

**Status 2026-09-09: started.** `core/codec` (`osrf-codec`, no_std, 14 host tests)
has the group-granular `Encoder`/`Decoder` traits, `pcm16`, `mulaw`, `ima`, the
4-band QMF tree (8/16/32-tap prototypes, delay 3·(N−2) samples) and the sub-band
ADPCM with leaky log-domain step adaptation and six fixed-allocation presets
(252–576 kb/s, L/R and M/S). `tools/codec_lab` (`cargo codec-lab`) runs WAVs
through every codec, writes aligned outputs, difference files, blind-rating sets
(optionally including ffmpeg's aptX, aptX HD, SBC and Opus as references via
`tools/codec_lab/extern.sh`), sweeps codec parameters, and reports SNR with
optional random group loss. After one tuning evening the sub-band codec at 384 kb/s
sits ~4 dB behind aptX on dense material and ~6 dB on piano, ahead of SBC's
sub-millisecond configuration; numbers and what changed are in
`tools/codec_lab/README.md`. Not yet done: `core/audio` transport, `core/fec`,
the simulator PHY, CI golden files, noise shaping and any codec tuning.


1. `core/codec` trait plus `ima_adpcm`, `mulaw`, `pcm`.
2. `core/audio`: stream frame, frame pump, jitter buffer with reorder, PLC, mute.
3. `core/fec`: software FEC + CRC for slot payloads.
4. `tools/audio_sim`: WAV in → codec → transport → FEC → simulator PHY (loss, jitter,
   reorder, bit errors; 1-slot and 8-slot shapes) → WAV out, latency per stage printed.

Done when: CI runs the simulator on a reference WAV at 0 %, 1 % and 10 % loss and
1e-3 bit-error rate, outputs match golden files, a single dropped frame produces no
discontinuity above a stated threshold, and the 8-slot run delivers only the
selected stream.

### Step B2: audio on the T114 pair (no Si4463 needed)

Added 2026-09-10. The radios take ~3 weeks to ship; the audio shields and Pico 2s
arrive first, and the SX1262 adapter plus the transport already exist. So the first
real audio link runs on the two T114s the maintainer owns:

1. `drivers/audio/sgtl5000`: I2C register setup for the Teensy Audio Shield
   (SGTL5000): line in, headphone out, 48 kHz, 24-bit. **Done 2026-09-10, blind
   from the datasheet** (`osrf-driver-audio-sgtl5000`): the datasheet's
   initialization sequence with the register values derived from the supply
   voltages, direct or PLL clocking, master or slave I2S, unmute with the
   headphone ramp; host tests pin the values against the datasheet's own examples.
   **Clocking, verified against both datasheets:** the SGTL5000 needs SYS_MCLK
   from outside, 256/384/512 × Fs directly or 8–27 MHz into its PLL. The nRF52840
   cannot supply either: its I2S MCK output stops at 4 MHz and cannot make an exact
   48 kHz, and its PWM's minimum COUNTERTOP of 3 caps a square wave at 5.33 MHz.
   So the T114 bench needs a **12.288 MHz oscillator can** (DIP, 3.3 V, ~$2; to be
   ordered) on the shield's MCLK pin, the codec runs as I2S **master** at 48 kHz
   and the nRF's I2S runs as **slave** (embassy-nrf has `I2S::new_slave`). The
   RP2350 drives MCLK itself. First hardware test: a sine to headphones.
2. `runtime/audio`: the pump. **Done 2026-09-10** (`osrf-audio-runtime`): `TxPump`
   (source → encoders → block → frame → `Phy`), `RxRadio` per diversity branch
   (`Phy` → frame → blocks → channel) and `RxAudio` (channel → jitter buffer →
   playout → decode/conceal → sink), each a `step` plus a `run` loop so host tests
   drive them against the simulator PHY; `core/audio` gained the `AudioSource` /
   `AudioSink` traits, the frame format for packet PHYs (4-byte period header +
   N blocks), a 32-block jitter buffer in `Receiver`, and the `Playout` lead/skip/
   resync policy. Tests: mono over the packet shape clean (SNR > 30 dB) and with
   independent 1 ms fades on two branches, and mono over the stream shape. On the
   SX1262 at 300 kb/s one mono mix (`sb192m`, 11 bytes per block) needs ~12 blocks
   per 4 ms packet (282 kb/s incl. packet overhead; the adapter's payload cap is now
   255 bytes); latency ~6–7 ms, a bring-up figure, not a product one. The
   descriptor's fourth layout is now `[Mono]` (the mic link and this bring-up)
   instead of stereo + 2 mono.
3. **Host changed to the Pico 2 (decided 2026-09-10):** the shields and the Pico 2s
   arrive together, the maintainer has spare SX1262 SPI modules (DX-LR30-900M22S:
   no TCXO, RF switch on DIO2), and the RP2350 is the product host, so the T114
   port and the oscillator can are dropped. **Done, builds for the RP2350,
   untested on hardware:** `boards/pico2` (`osrf-board-pico2`: embassy-rp 0.9,
   SPI0 to the SX1262 with a GPIO chip select, I2C0 to the codec, GPOUT0 on GPIO21
   giving the codec a clean PLL_SYS ÷ 12 = 12.5 MHz master clock, PIO0 running two
   **I2S slave** state machines on the codec's BCLK/LRCLK with DMA a block at a
   time, `AudioSource`/`AudioSink` implemented on them), `apps/audio_link`
   (`run_rack` / `run_pack` driven by a `LinkConfig` and a `KeyStore`, stats over
   defmt every second), the profile `pico2_blink` and the deployment profiles
   `configs/pico2_rack.toml` / `configs/pico2_pack.toml` (`cargo xtask run
   pico2_rack`, built through `profiles/pico2_audio_app`, see §8). The codec runs as I2S master from its
   PLL (`Mclk::Pll { hz: 12_500_000 }`), since the RP2350's PLL ratios cannot reach
   an exact 12.288 MHz from its 12 MHz crystal. Wiring table in
   `boards/pico2/src/lib.rs`. **First things to check on the bench, in order:**
   blink + RTT; `mclk.get_freq()` reads 12 500 000; the codec's CHIP_ID reads
   0xA0xx over I2C; BCLK/LRCLK appear on GPIO 9/10 once the codec is up (3.072
   MHz / 48 kHz); a logic analyzer on the PIO data-in/out timing against BCLK;
   then the two-board link.

Done when: a mixer feed plays in IEMs through two T114s for an hour with logged
block loss, and pulling the transmitter's antenna produces decaying silence, never
noise. Everything but the Si4463 path is then proven on hardware before the modules
arrive.

### Step C: Si4463 bring-up and direct-mode streaming

**Hardware ordered 2026-09-10** (revised no-solder kit, replaces the H1 radio and
audio lines): 4× **AS10-M4463D-SMA** (Si4463, 425–525 MHz, 100 mW, 2×6 header at
2.54 mm, SMA, 30 MHz 10 ppm crystal, 1 Mb/s listed; GPIO0–3 on the header to be
confirmed on arrival), 2× **Raspberry Pi Pico 2 with headers**, 2× **Teensy 4 Audio
Shield Rev D** (SGTL5000; line in on pads, headphone jack) plus headers; display to
follow as a 240×320 ST7789 SPI panel (driver needs width/height/offset parameters;
the renderer is resolution-agnostic). Antennas on hand. Still to add: one SMA cable
and a 30–40 dB attenuator for wired tests. Debug: genuine ST-Link V2-1/V3 works via
probe-rs (SWD multi-drop); V2 clones do not; the Raspberry Pi Debug Probe if neither.

1. ~~Order H1. Solder coax from each module's ANT pad to an SMA pigtail.~~ Done; no soldering: the AS10 has an SMA.
2. `boards/pico2` + `ports/embassy_rp` skeleton, RTT logging, PIO I2S sine to the DAC.
3. `drivers/radio/si446x`: ~~property API~~ (written 2026-09-10, see A4),
   ~~a `drivers/phy/si446x_packet` adapter and a `boards/pico2` resource for the
   module~~ (written 2026-09-10, see A6; profiles `pico2_radio_tx` /
   `pico2_radio_rx`), ~~a WDS-generated table for 2-GFSK 100 kb/s~~ (done
   2026-09-10, with the C2 ROM patch from the WDS install), ~~then 2-GFSK
   500 kb/s (125 kHz deviation) and 4-GFSK 1 Mb/s tables~~ (done 2026-09-10,
   `Si446xConfig::NARROW_470` / `DUAL_470`), then the packet-mode TX/RX bench
   (A4). First checks on arrival: `PART_INFO` logs
   `Si4463`, a CW carrier shows on a spectrum view at 470 MHz, whether the AS10
   needs `rf_switch` GPIOs, then the two-board packet test with the table.
4. ~~`drivers/phy/si446x_stream`: PIO programs for TX_DATA_CLK/TX_DATA and
   RX_DATA_CLK/RX_DATA, DMA rings (a `BitPort`); in-band sync word, slot
   header, sync hunt~~ (all written 2026-09-10: `core/stream` host-tested,
   the adapter and `boards/pico2::direct` compile-only). Bench order: first,
   **before any radio arrives**, `pico2_stream_loop` on one Pico 2 with three
   jumpers (27 → 1, 27 → 3, 0 → 2): the PIO transmit and receive programs and
   the deframer at 996 kb/s, clocked by a third state machine; expect ~3000
   blocks/s with correct payloads, one lock, no misses. Then scope the chip's
   TX_DATA_CLK on Pico GPIO 1 and confirm which edge samples GPIO 0
   (`direct.rs` documents the assumption), then `pico2_rack_si4463` against
   `pico2_pack_si4463` with the pack logging lock / re-lock counts.
   Note the air rate: the framing is 332 bits per block = 996 kb/s, so the
   4-GFSK table should be regenerated at 498 ksym/s (the committed one is
   500 ksps, 0.4 % off, within WDS's 0–1 % data-rate-error setting).
5. **Measure**: slot loss per hour, re-acquisition time after a forced fade
   (antenna off for 100 ms), RSSI vs distance indoors, actual on-air occupied
   bandwidth and the Figure 3 mask levels at ±B/2, ±0.75 B and ±B on a
   spectrum view (100 kHz RBW, peak detector; compare with
   `docs/regulatory/wmas_mask_check.md`), **packet error rate versus inner
   deviation (83.3 / 62.5 / 50 kHz) and TX filter BT (0.5 / 0.4)** at fixed
   attenuation, which decides between 1.3 MHz at BT 0.5 and 1.2 MHz at BT 0.4
   and gives the real sensitivity at index 0.25, current per module. Record in
   `docs/si4463_measurements.md`.

Done when: two Pico 2 + module pairs stream 333 µs blocks **carrying two multiplexed
streams** in 4-GFSK direct mode for an hour with logged loss, the re-acquisition figure exists, and the occupied bandwidth and
WMAS mask (§3.7) are measured at 1 Mb/s. If direct mode cannot re-acquire reliably,
step D proceeds on `si446x_packet` at 1 ms slots and the direct-mode work continues
in parallel (risk R1).

### Step D: first stereo link

1. `drivers/audio` traits, PIO I2S out and TDM in.
2. `runtime/audio` with roles `iem_tx` and `iem_rx`, IMA ADPCM stereo, software FEC,
   no AEAD, no UI. One radio each side. **Two mixes on the carrier from the first
   link** (the second can be a test tone until the second ADC pair is wired); the pack
   selects its mix by stream id. There is no single-mix build (D11).
3. Profiles `configs/iem_tx_470.toml`, `configs/iem_rx_470.toml`.
4. Scope measurement ADC-in to DAC-out.

Done when: music plays through the link, latency is measured and written down, and
a walk-around test at a rehearsal is logged with per-second slot loss stats.

### Step E: product-shaped link

AEAD with 8-byte tags, key store and key menu reuse, watchdog-to-mute, 470–510 band
plans (`band470.toml` exists), scan via RSSI, audio screens, persistence, battery and
soft-off reuse, the control API over USB-NCM (A10; Ethernet joins with the H3 board). Second radio on the pack with `DiversityMerge`.

Done when: a pack-sized Pico 2 + 2 modules + DAC assembly survives a full gig; the RX
log shows the counts of concealed and muted frames and the performer reports none
heard.

### Step F: the real codec

Evaluate low-delay SBC at ~384 kb/s on the desktop first. If ABX passes on real IEMs,
ship it as `sbc_ld`. Otherwise implement `sbadpcm` per `ROADMAP.md`, in the effort
tiers listed there. Either way the codec swaps under the same trait and config key.

Done when: ABX against the uncompressed reference on the hard material listed in
`ROADMAP.md` (piano with reverb, close vocal, dense mix, strings); latency re-measured.

**F2: fixed-point port (added 2026-09-11).** `sb384as` and its siblings run in f32.
The port to integer arithmetic is a **codec version, not an optimisation**: the
band coders are backward-adaptive, so an encoder and every decoder must reconstruct
bit-for-bit or their predictors drift apart, and the fixed-point encoder therefore
ships together with the fixed-point decoder under a new codec id in the stream frame.
It is done once, in Rust, in `core/codec`, with the bit widths chosen so the
listening-test quality holds (ABX against the f32 version on the same material), and
the Rust implementation becomes the golden model: test vectors from it verify every
other implementation — the RP2350 (where integer math also lowers the per-mix cost
that caps the half-rack at four mixes, §3.5) and the wideband unit's FPGA encoder
(§4.4), which time-multiplexes one sequential engine per band over 32–64 channels with
a handful of DSP multipliers. Trigger: the on-target benchmark (`pico2_codec_bench`)
saying the f32 cost is too high for the mix count, or the start of the FPGA modem,
whichever comes first.

### Step G: custom hardware for the first product

H2 pack, H3 half-rack, H4 filtering, H5 470–608 matching. Two mixes on one carrier
(D11), analog in.

### Step H: uplink, microphones, Ultranet

TDD: the direct-mode adapter learns a short reverse slot every N periods
(`PhyCaps.rx_slots` on the rack, `tx_slots` on the pack); telemetry first, then
`mic_tx`/`mic_rx` roles which are the audio runtime with roles swapped. H6 Ultranet
input module (receiver chips, thru port) on the rack, with the `clock_source` setting,
lock indicators and the input-slot contract of §3.9.

### Step I: 4-mix 1U, then the wideband PHY

IEM 4 is H3 with four radios. The wideband PHY starts as `modem/wideband` +
`drivers/phy/wideband` per §4.4; the acceptance test for "no refactor" is that
`runtime/audio`, `core/audio`, `core/codec`, `core/transport`, `core/ui` and the
config pipeline are untouched except for new config values.

---

## 8. Config schema additions (D9)

Existing keys in `configs/README.md` stay. New keys:

| Key | Values | Applies to |
|-----|--------|-----------|
| `payload` | `midi` \| `audio` | selects `runtime/midi` or `runtime/audio` |
| `phy` | `sx126x` \| `si446x_stream` \| `si446x_packet` \| `wideband` \| `sim` | selects the `Phy` implementation |
| `role` | existing `tx` \| `rx`, plus `iem_tx` \| `iem_rx` \| `mic_tx` \| `mic_rx` | |
| `radios` | integer | number of PHY instances (rack: mixes; pack: diversity branches) |
| `diversity` | `none` \| `dual_radio` \| `phones_cable` | today's `true/false` maps to `dual_radio` |
| `[audio] codec` | one of the three shipping presets from `core/codec`: `sb384as` (default, 0.875 ms), `fb384` (zero codec delay), `sb324as` (extra FEC / third mix); lab presets (`sb384ms`, `sb384ms_t24`, `sb480`, `sb576`, `fb480`, `pcm16`, `mulaw`, …) build but are not product modes | per profile; xtask checks `bits_per_group × mixes` against the carrier budget. The stream frame carries a codec id so a pack decodes whatever the rack sends |
| `[audio] sample_rate`, `channels`, `slot_us`, `jitter_slots` | integers | |
| `[audio] input` | `i2s` now; `tdm4` \| `ultranet` \| combinations later | rack only. **Routing implemented 2026-09-11** (`core/audio::input`): every capture the box has is a `ChannelSource` of N mono channels, several combine as a tuple into one channel space (an eight-input board plus an Ultranet port is channels 0–7 and 8–23), and a `Router` holds one `Route` per mix (left and right channel, the same one twice for mono, `NO_INPUT` for silence) and hands the transmit pump one block per mix (`MixFeed`). Routes are run-time values, so the rack's channel picker is a `set_route` call; `[audio] routes` is the boot value and `build.rs` refuses a channel the named input lacks. The captures themselves (TDM, Ultranet) are board-crate work and are what `input` will grow to name |
| `[phy.si446x] symbol_rate`, `modulation` (`gfsk2` \| `gfsk4`), `deviation_hz`, `table` | | WDS table name under `drivers/radio/si446x/tables/` |
| `[audio] carrier_mode` | `dual` \| `narrow` | `dual` = the 996 kb/s carrier (two stereo or four mono mixes, ~1.3 MHz, `core/stream::DUAL_996K`), `narrow` = one stereo mix at 660 kb/s (~0.9 MHz, `NARROW_660K`). A shipping build must offer `dual`; `narrow` alone is not a WMAS (D11, R14). **[2026-10-16: the config values are now `dual_gapless` \| `narrow`; the `dual` and `dual_raw` values, the dual carrier with control blocks in place of audio blocks, were retired and are refused by name, `osrf_link_mode::carrier`.]** (`triple` retired 2026-09-10: four mono mixes on `dual` is the R14 insurance; `single_narrow` at 500 kb/s / 0.6 MHz retired the same day after the mask simulation) |
| `[phy.si446x] tdd` | `{ uplink_every: N, uplink_us: M }` | step H |
| `link_modes` | list of mode names from `core/link_mode` (`standard`, `low_latency`, `direct`, `range`, `clear`) | Modes this build offers in the rack menu, like `band_plans`; first entry is the boot default (a pack assumes it until the beacon arrives). Each mode fixes the stereo and mono codec presets and the FEC, so `[audio] codec` and `fec` below are overrides for bench builds only. **Implemented 2026-09-10** (`profiles/pico2_audio_app/build.rs`) |
| `[audio] mixes` | list of `"stereo"` \| `"mono"`, e.g. `["stereo", "stereo"]` (default) or `["mono", "mono", "mono", "mono"]` | Rack only: the **carrier layout**, the boot default of a run-time setting on the rack. Each entry is one mix; a mono mix takes half a stereo slot and uses the link mode's mono codec (`sb192m` / `sb168m` / `fb192m`). xtask refuses a layout that does not fit the carrier in every listed link mode (`LinkMode::fits`). Four mono mixes is also the WMAS floor under the strictest reading (R14). **Implemented 2026-09-10**, with `[audio] labels` (one name per mix for the labels block) |
| `[audio] listen` | `stereo` \| `left` \| `right` \| `sum` | Pack only: boot default of the pack's per-mix listen setting. Pack-side only, nothing on air changes. `left`/`right` is how one stereo mix serves two packs as two mono mixes (the analog "dual mono" trick); `sum` is for a stereo mix heard on one ear. **Either end can go mono**: the rack by sending a mono mix, the pack by picking a side. The pack never guesses the width: the mix's codec id in the stream frame says mono or stereo, the pack instantiates that decoder, and on a mono mix the listen preference collapses to mono and the UI hides the choice (`Listen::resolve` in `core/link_mode`). **Implemented 2026-09-10**, with `[audio] mix` (which mix the pack decodes) |
| `fec` | `auto` \| `none` \| `block45_low` \| `block45` | bench override of the link mode's FEC: `auto` = follow `PhyCaps`; `none` = detection only, `block45_low` = rate 4/5 on the low-band codes, `block45` = rate 4/5 on every bit |
| `[audio] pipeline` | `stream` \| `frame` | `stream` = group-granular frameless pump (Si4463 direct mode); `frame` = whole stream frames per slot (packet PHYs, wideband) |
| `[audio] clock_source` | `internal` \| `ultranet_a` \| `ultranet_b` \| `aes50` \| `stageconnect` \| `dante` \| `wordclock` | Rack only: boot default of the rack's clock-source setting (§3.9, D12). Not implemented yet: the bench board has one clock (the RP2350's, into the codec's PLL) and no digital input; the key lands with the first input module and the clock generator |

xtask maps these to `--features` on the app crate and to baked constants via
`build.rs`, as `role`/`diversity` are handled now. Features are crate-wide, so each
`payload` gets its own app crate (`profiles/<board>_midi_app`, `profiles/<board>_audio_app`).

Where validation lives (decided 2026-09-10): in the app crate's `build.rs`, which
takes `core/link_mode` and `core/audio` as build-dependencies and checks the
profile against the same tables the firmware links (`by_name`, `layouts::id`,
`LinkMode::fits`, `LABEL_LEN`). xtask stays a generic TOML → cargo launcher and
needs no audio knowledge; the WMAS floor check joins when `carrier_mode` does, with
the Si4463 carrier configuration. Keys: the audio app bakes the whole key file into
the pack's store (`KeyStore: KeyLookup`) and transmits with the `active` key salted
by `device_id`, the §4.3a model. `frequency_khz` is a bench key for the SX1262 and
gives way to `band_plans` on the Si4463.

---

## 9. Repository decision (D1)

One repo, one workspace. Keep this repository, rename it to the umbrella name.
Audio and MIDI share every crate in §6.1 plus `core/frame`, `core/transport`,
`core/phy_api`, `core/fec`. The future FPGA lives in `modem/wideband/` outside the
Cargo workspace with its own CI job; reconsider a split only if that toolchain makes
CI impractical. `ROADMAP.md` said the wideband tier would be a separate repository;
this plan changes that to "separate directory, same rules", decided when it starts.

---

## 10. Risks and open questions

| # | Risk / question | Status | Mitigation |
|---|-----------------|--------|------------|
| R1 | Si4463 direct-mode RX may not re-acquire bit clock and AFC after a fade without a preamble | partly verified: datasheet says BCR locks within four 10/01 transitions and AFC needs ~1 extra preamble byte; the "infinite receive" FIFO-direct mode re-hunts preamble + sync on START_RX | step C measures; a 2-byte 0xAA run plus sync word at every 500 µs slot boundary (~5 % overhead) gives the loops something to lock to; `si446x_packet` adapter at 1 ms slots is the fallback (+~1 ms latency) |
| R2 | 4-GFSK in direct mode on Si4463 | unverified (API doc lists the fields but not the 4-level clocking) | test first in step C; fallback is 4-GFSK long-packet streaming (§3.7): packet handler maps bit pairs, ~4 ms packets refilled through the TX FIFO, receiver in infinite-receive mode with data + clock on GPIO |
| R3 | Si4463 selectivity: image rejection 40–55 dB against > 90 dB in pro packs, no preselector, no adjacent-channel figure at 850 kHz bandwidth; in-band interferers inside the wide carrier cannot be rejected | verified figures in §3.4a | H4 front-end filtering (**designed 2026-10-07, D52: switched 470-540 / 538-608 bandpasses behind an LNA; simulated only**); channel plan keeps the image frequency clear; zero-IF/scaled-IF as config; diversity; measure blocking and adjacent-channel C/I at the real bandwidth in step C |
| R4 | Converter filter latency: standard oversampling filters are 0.5–0.8 ms per side | known | pick DAC/ADC with low-latency or minimum-phase modes; count them in every measurement |
| R5 | Two transmitters in one box: intermodulation and desense | known | separate PAs and antennas in v1; measure with a spectrum view before adding a combiner |
| R6 | RF4463PRO module match is 470–510 only; 470–608 needs the custom match (H5) | known | fine for the first product; H5 is its own milestone with VNA |
| R7 | RP2350 has no BLE | decided 2026-09-11: no Bluetooth (D13) | remote configuration is IP over Ethernet (W5500) and USB (§3.10); a phone app, if ever, talks to the rack over IP; Pico 2 W / CYW43 or a sidecar only if that changes |
| R8 | Sub-band codec effort (months, per `ROADMAP.md`) | known | IMA ADPCM ships the link; SBC-LD may be good enough; codec is a config key |
| R9 | Ultranet decode on PIO | no longer on the path: Ultranet is received with AES3 receiver chips per pair (§3.9, H6); PIO decoding is a cost-down to try once a chip-based module works | none needed for the product; keep as a bench experiment |
| R10 | **470–608 MHz single-channel devices are capped at 200 kHz bandwidth in the US** (74.861, 15.236, verified); a ~500 kHz one-mix carrier is not sellable or legally operable there | verified | ship as a WMAS: ≥ 2 mixes on one ≤ 1 MHz carrier (§3.7 route A); one-mix-per-carrier stays a bench configuration only; "sell as dev kit" is limited by 2.803 to product developers |
| R16 | AEAD on the stream pipeline: the §4.3 8-byte tag per frame does not fit the 1 Mb/s block budget | **Decided and built 2026-09-10** (`osrf_crypto::stream`, `core/audio`): AES-128-CTR keystream indexed by the block period over everything but the tag byte (confidentiality, zero bits), plus a one-byte keyed MAC per block (24 kb/s). In the BCH modes the tag covers the descriptor and every mix's protected bits and the tag byte itself rides inside every mix's codeword, so the receiver corrects first and verifies second; in the detect-only modes it covers the descriptor and the parity bits so a data hit still costs only its group. After any failure the receiver re-arms: the next passing block is concealed too, so garbage must pass twice in a row (1 in 65 536) to reach the decoder, at the cost of one extra concealed block (333 µs) after a genuine fade. Measured: a pack with the wrong key outputs digital silence over 45 s of 135 000 garbage-decrypting blocks; BCH-mode quality under bit errors is unchanged from the untagged transport | Jacob's requirement is "no loud noises": what fails the gate is concealed (decaying silence). Residual: the 1-in-65 536 double pass under a continuous jammer is ~one click per 20 s, and a rack-side pairing/salt scheme is still to be designed (S1) |
| R14 | Whether a stereo mix counts as two "audio channels" for the WMAS 3-per-MHz test, and whether a non-qualifying mode (`narrow`: one stereo mix on ~0.9 MHz, 2.2 per MHz) may ship on a device whose `dual` mode qualifies | **Checked 2026-09-10 against FCC 24-22 itself:** the order never uses the word "stereo" and never defines "audio channel"; it adopts the WMAS definition from ETSI EN 300 422-1 v2.2.1 (¶12) whose §3.1 defines an audio channel as a monaural signal, and uses "audio channels" and "audio links" interchangeably (¶26). The test is a *capability*: "an operational mode capable of providing at least three audio channels per megahertz", explicitly not at all times (¶28, ¶58). Shure (28 channels per 6 MHz) and Sennheiser (32 mics + 32 mono IEMs = 16 stereo mixes per 6 MHz) sit at 5–10 per MHz either way, so no certified product has exercised the stereo question | file a KDB inquiry before H3 layout covering both questions; `narrow` ships only if the second is answered yes. **Cheaper insurance than the 252 kb/s `triple` codec: a `quad_mono` link mode** (4 mono mixes on the 1.2 MHz carrier, ~192 kb/s each) is 3.3 audio channels per MHz under the strictest reading, needs only a mono variant of the shipping codec, and the FCC only requires that the mode exist. **The mode exists 2026-09-11:** `configs/pico2_rack_quad.toml` builds the Si4463 rack as four mono mixes (`mixes = ["mono"] × 4`, one input channel each through the router), the mono codecs `sb192m` / `sb168m` / `fb192m` ship with every link mode, and a pack rebuilds itself for whatever plan the rack's beacon names (`RxAudio::replan`, host-tested: a pack built for one mono mix keys and decodes mix 1 of a quad-mono rack). Through the link (`tools/codec_lab/README.md`): clean and under 5 ms fades the mono mixes match the stereo ones (47.8 vs 48.2 dB segmental SNR); at BER 1e-3 `standard` is weaker for mono (35.8 vs 45.1 dB) because its low-band BCH is t = 1 for a mono mix, all the carrier budget allows for four of them, while `range` gives t = 2 and 42.4 dB — a quad-mono rack in a noisy room runs `range` |
| R15 | Route A carrier must pass the ETSI EN 300 422-1 Figure 3 WMAS mask and sit entirely inside one TV channel | **Simulated 2026-09-10** (`docs/regulatory/wmas_mask_check.md`, `tools/wmas_mask/mask.py`): an ideal 4-GFSK modulator at 498 ksym/s, BT 0.5, inner deviation 83.3 kHz is **10 dB short** of −40 dB at ±600 kHz, i.e. does not fit a declared 1.2 MHz; it needs 1.5 MHz, which fails the 3-per-MHz density rule. Inner deviation 62.5 kHz (h 0.25) passes at 1.3 MHz declared (3.08 channels/MHz) with ~0 dB margin; 50 kHz (h 0.20) passes 1.2 MHz with 2 dB. `single_narrow` cannot fit 0.6 MHz with any GFSK setting (4-GFSK h 0.25 needs 0.75 MHz), so a single stereo carrier is not a WMAS with this modulation family. The chip's TX filter turned out programmable (Silicon Labs KB: `MODEM_TX_FILTER_COEFF_8..0` rows for BT 0.25–1.0, now `TxBt` in the driver; BT 0.5 reproduces the ideal model to 0.1 dB): BT alone does not rescue h 0.33 (BT 0.25 still needs 1.25 MHz) and Silicon Labs advises lowering h before BT; **h 0.25 + BT 0.4 passes 1.2 MHz**, h 0.25 + BT 0.5 passes 1.3 MHz. Still unmeasured: the PA and the sensitivity cost of h 0.25 and of BT 0.4 | measure occupied bandwidth and mask in step C with a spectrum view; the plan's `dual` numbers move to **inner deviation 62.5 kHz** with either 1.3 MHz declared at BT 0.5 (`DUAL_470_H25`, the default) or 1.2 MHz at BT 0.4 (`DUAL_470_H25_BT04`), decided by the PER measurement; sweep deviation and BT against PER |
| R13 | 902–928 MHz is not available in Europe; EU wireless audio lives in 823–832 and 863–865 MHz under EN 300 422 with its own limits | unverified detail | EU is a later SKU; the Si4463 covers the bands, the rules need their own read |
| R12 | Wideband PHY needs QSPI/parallel host bandwidth (5+ Mb/s) | known | `Phy` trait does not care; the physical link is the adapter's business |
| R17 | Radio card harmonic budget and antenna connector (**connector part RESOLVED 2026-09-15, D32: 15.236 is exempt from 15.203, so removable BNC/SMA/whips are legal; harmonic budget still owed at H5**): the second harmonic of 480–608 MHz lands in the 960–1240 MHz restricted band (15.205), so it must sit ~61 dB below a +20 dBm carrier; and 15.203 wants a non-standard or permanently attached antenna on a Part 15 device, while the rack wants a bulkhead BNC and the pack an SMA (D15) | open (2026-09-12) | the card's filter is calculated for ≥ 40 dB and the chip's raw harmonic level is unmeasured: measure at H5 with a spectrum view before the layout is frozen, 7th-order Chebyshev or an LTCC part is the fallback; put the connector question in the KDB inquiry with R14 (professional-installation exception, RP-SMA, or a fixed antenna) |
| R19 | Selling an Ultranet-compatible input module: the protocol is Behringer's (Music Tribe) and undocumented; there is no public licence or API, "ULTRANET" is their mark; it is AES3-style framing at 192 kHz on Cat5, reverse-engineered publicly in 2024 | open | before selling: a trademark check; ship it as "P16-compatible 16-channel monitor bus input" with no use of the mark beyond nominative reference, or as an open-source kit first; ask Music Tribe whether they license it (Klark Teknik's DN4816U shows they interconnect it with third-party formats themselves) |
| R18 | Higher-order modulation (8PSK-class, as some pro digital systems are believed to use; not verified which) would carry the same 1 Mb/s in roughly half the width of 4-GFSK (3 bits/symbol vs 2), which means more mixes per MHz or more carriers per TV channel, not a way under the 200 kHz single-channel cap (that needs ~5 b/s/Hz plus coding) | assessed 2026-09-12, not pursued for rev A | the Si4463 is FSK/OOK only; PSK needs a linear PA, coherent demodulation and about 4 dB more SNR per bit, so range drops for the same power and multipath tolerance worsens; no sub-GHz single-chip PSK streamer with a direct-mode interface exists at Si4463 cost, so this is the wideband PHY's territory (step I: FPGA or I/Q transceiver, any modulation) behind the same `Phy` boundary and the same radio-card slot. Rev A stays 4-GFSK: the WMAS density test is already met by `dual`/`quad_mono` |
| R20 | **The per-block work around the codec costs more than the codec** (measured on the Pico 2 rack, 2026-09-14, opt-level 3 on the codec, "s" elsewhere made no difference): per 333 µs block a mono mix spends 81 µs in `sb192m_fx`, 56 µs in the block tag (CBC-MAC, two software AES-128), 28 µs in the keystream (one AES), 12 µs in the BCH encoder, ~150 µs packing bits one at a time and gathering the FEC/tag inputs, ~90 µs reading the capture through the router, ~45 µs per frame in the SX1262 driver: **~460 µs of work per 333 µs block on one core**, so the bench rack makes 1450 of 3000 blocks a second and the pack conceals the rest. For the product (two stereo mixes: 2 × 163 µs of codec) this is worse: the fixed cost alone is a core. Work items: pack and gather by words (the block is 11–38 bytes; bit loops with bounds checks are the biggest single item); one AES per block (keystream from one AES-CTR block per 16 bytes, shared; the tag from a cheap keyed function such as a truncated SipHash-2-4 or a second CTR block, decided with the crypto notes in §4.3a); the feed copying one block, not a stereo mix per mix; the codecs on the RP2350's second core (embassy-rp multicore), which the two-mix rack needs regardless. Acceptance: a step under 250 µs for one mono mix on the bench rack, and the two-stereo rack at ≤ 70 % of each core | found on the SX1262 bench link: the RF path, framing, keys and CRC all pass, the CPU is what starves the air |
| R21 | **The SX1262 bench link is at its air-time ceiling** (measured on the two-Pico bench, 2026-09-14): one mono `sb192m` mix is a 246-byte frame every 22 blocks (7.33 ms of audio), and the SX1262 at its top GFSK rate (300 kb/s, `BENCH_915`) takes **7.31 ms from SetTx to TX_DONE** for that frame including preamble, sync and PA ramp. Air time equals audio time with no margin, so the rack sends ~126 of the 136 frames a second the stream needs and drops the rest; the pack conceals them, heard as a scratch a few times a second under otherwise-continuous music. The per-packet overhead (preamble + sync + ramp, ~0.7 ms) is the fixed loss; a bigger frame would amortise it but the payload cap is 255 bytes and the frame is already 246. **Not fixable on this radio.** The Si4463 (D6) does 500 kb/s 2-GFSK and higher with 4-GFSK, which carries the same stream with room; this bench proved the whole software chain (capture, codec on core 1 both ends, FEC, keying, framing, the packet PHY, playout, DAC) end to end, audio in to audio out, with the radio as the only shortfall **Follow-up (2026-09-14): a lower-bitrate codec does not rescue the SX1262.** A 96 kb/s mono sub-band preset (`sb96m`, [2,2,2,2]) makes a 7-byte block that fits the link and decodes when synced, but to save the bytes it drops FEC to detect-only, and sub-band ADPCM without correction desyncs the encoder/decoder predictors on any loss and snowballs into distortion ("crustier until you can't hear it" on the bench, even with a low predictor order and a hard leak, which only delay it). The fix that mattered went in anyway: the beacon now carries a 4-bit mode id (the descriptor keeps a 2-bit hint), so codec modes cost no per-block airtime. Clean, stable audio needs the air headroom for the full codec **with** FEC, i.e. the Si4463 (500 kb/s+), not a coarser codec on the SX1262. | first audio over the air on the bench: the CPU keeps up on both cores, the link does not, exactly as the SX1262 was expected to at 300 kb/s; and dropping the codec rate to fit it trades the drops for codec desync, so the radio, not the codec, is the thing to change |
| R22 | **The full-containment Si module (~20 x 26 mm) does not fit a standard M.2 2230 carrier** (found while laying out the module + carrier, 2026-09-14). D22's ~15 x 20 mm was for a *bare* radio; keeping the module independently certifiable (buffers + LDO + EEPROM + can, KDB 996369) makes it ~20 x 26 mm, the size of the M.2 radio card it supersedes. A 2230 carrier's usable body is only ~22 mm long after the stand-off screw clearance (~3.4 mm) and the tab, so a 26 mm module needs a **~22 x 34 mm (2242-class) card**, not 2230. The schematics for both boards are done and verified (ERC clean, SKiDL/KiCad netlists identical); the **PCB layout is gated on this form-factor choice** because module and carrier dimensions are coupled and the mainboard's M.2 stand-off position follows. **Options:** (A) *2242-class carrier* + move the mainboard M.2 stand-off to the 2242 position — keeps the full module, one SKU, one grant, standard 2230 socket, small mainboard change (**recommended**, matches D22's one-radio-design intent); (B) *pack-only castellated module, rack keeps the M.2 radio card* — no carrier, but two radio designs and two grants; (C) *shrink the module to ~20 x 22 mm* to fit a 2230 — tight for the full part set, risks the proven RF/part layout. **Resolved 2026-09-14 (Jacob): shrink to WiFi size, one module, one grant.** Jacob rejected option B outright ("definitely don't want a 2nd module. only want to do 1 fcc grant"), so there is one castellated module used both ways. Rather than a 2242 carrier (option A) the module is shrunk to the ~16 x 20 mm "WiFi size" (option C, but at WiFi size, not the tight 20 x 22): keep the full self-containment parts and the proven discrete RF, and hit the size with the assembly a small WiFi/BT module uses -- **both-side placement, 0201/01005 passives, a sprayed conformal shield instead of a folded can**. That fits a **standard 2230 carrier** with margin and solders compactly on the pack, with **no mainboard stand-off change**. The further lever if 16 x 20 does not close at layout is an integrated sub-GHz front-end module (PA+LNA+switch in one part), which re-does the RF design. `tools/si_module.py` is set to 16 x 20; the schematics are unchanged (they are form-factor-independent); the dense both-side RF layout is the remaining work. | the module's real win is robust pack solder AND, shrunk WiFi-small, one radio SKU on a standard 2230 carrier with one grant |
| R23 | **Front-end integration to shrink the Si module RF -- investigated 2026-09-15: no integrated FEM covers our band.** Searched the sub-GHz front-end-module market (Skyworks, TI, via the shell since the web-search tool budget was spent). The parts that exist cluster **below ~510 MHz** or in **860-960 ISM**, not our 470-608: e.g. **Skyworks SKY66115-11 (400-510 MHz** range-extension FEM: PA+LNA+T/R switch+filter, small QFN), **SKY65338-21 (450-470 MHz** T/R FEM), **TI CC1190 (470-510 MHz** range extender). All top out ~510 MHz, so they cover only the **bottom ~40 MHz** of our band; the **510-608 MHz** upper half (US TV ch ~24-36, the point of a US wireless-mic system) is **unserved by any integrated FEM**. **Conclusion: a single FEM cannot do 470-608** -- the module keeps its **discrete** RF (designed/simulated, `hardware/rf/out/values.json`). Fallbacks: (a) a combined **LTCC filter** (just harmonic LPF + RX preselector in one part) is a separate, lower-risk space saver still worth a custom-band search; (b) a **470-510 regional variant** could use SKY66115 if that narrower band is ever a product. So the WiFi-size target rests on **both-side assembly + 0201 + conformal shield with discrete RF**, not on an FEM. | the integrated-front-end shortcut isn't available at 470-608; the size win comes from assembly, and the RF stays discrete |
| R24 | **The D52 receive front end is designed but unmeasured**: the GRF2243's 470-608 MHz match is not published; its bias at 3.0 V is not characterised; the strong-signal level for switching the LNA to bypass is not set; the LNA and filter outputs ride B.Cu over +3V0 rather than ground; no firmware drives the band select or bypass yet | open (2026-10-07) | ask Guerrilla RF for their low-band tune (or tune on a VNA); write the band and bypass control (I2C 0x41) with host tests; measure sensitivity, blocking and the bypass threshold at H5; keep the 2-pole / no-LNA variants in `rx_subband.py` as fallbacks |
| R25 | **The 22 x 34 module is tight on the 2242 carrier**: its top edge is 0.1 mm clear of the 3 mm screw-head zone KiCad's M.2 footprint reserves, and its host landing pads end 0.15 mm above the finger courtyard | open (2026-10-08) | check a real M.2 screw head (and the stand-off) against the module edge before ordering; a 2260 carrier is the fallback (the mainboard's stand-off then moves) |
| R26 | **The Si4463 cannot tune 525-850 MHz, so it covers only 470-525 of the 470-608 MHz product band** (found 2026-10-08). The Si4463/61/60-C datasheet (Rev 1.0) gives the synthesizer bands as 142-175, 283-350, 350-525 and 850-1050 MHz (§5.3; Table 14 has output dividers only for those). Silicon Labs' product page says "142 and 1050 MHz", the outer span of those bands, which is likely where D28's "119-1050, the band is only the matching network" came from. The driver's `band()` table matches the datasheet and refuses anything from 525 to 850 MHz. So D52's band B (538-608) and the 510-608 upper half R23 calls the point of a US system have no chip behind them. The bench module (AS10-M4463D-SMA) is rated 425-525 MHz, so the bench never ran into it. Silicon Labs' product page for the **Si4464** gives 119-960 MHz and -20 to +20 dBm in QFN20; it is in the same datasheet family (Si4464/63/61/60). **Unverified:** that the Si4464 is pin- and API-compatible with the Si4463, that our WDS tables, direct-mode setup and 4-GFSK work on it unchanged, and its sensitivity and phase noise between 525 and 608 MHz. | open (2026-10-08); provisional answer D56 (EFR32FG23) | read the Si4464/63/61/60 datasheet for its divider table and pin/API differences; regenerate the WDS tables for the Si4464; extend `band()` per part; keep the Si4463 for a 470-525 variant (R23's 470-510 FEMs fit it); bench a Si4464 board above 525 MHz before the radio module is ordered |
| R27 | **Coexistence and band-edge tests, not yet run** (2026-10-08, Jacob: at shows the system has to coordinate with other wireless systems). (1) **Top of the bench module's range:** the AS10-M4463D-SMA is rated 425-525 MHz and matched for 433, so a run near 525 shows the module's roll-off, not the product radio's. Run the sensitivity sweep and a long link run at 470, 490, 510 and 525 MHz, and compare concealed blocks/min and RSSI at a fixed distance. (2) **With Jacob's Audio-Technica ATW and a guitarist's Sennheiser EW-D on** (needs their band variants to overlap the module's range): their transmitter on our channel and at ±0.5, 1, 2 and 4 MHz, near our pack and far from it. Read our concealed blocks, corrected-error blocks and RSSI from the pack's stats line and walk trace. (3) **Our effect on them:** their dropouts and their own RF and audio meters at the same offsets, plus our occupied bandwidth on an SDR or spectrum analyser. (4) **Intermodulation:** two of their transmitters placed so that 2*f1 - f2 lands on our channel. The bench module has no front-end filter, so this measures the Si4463's own channel filter: the product's protection against signals inside its sub-band, which is what coordination with other systems depends on. | open (2026-10-08) | run on the Teensy rack and diversity pack at H5; repeat (2)-(4) on the radio module once D52's sub-band filters exist |
| R28 | **Bench tests owed on the FG23 (the two xG28 kits on order, Series 2 config 8, the same direct-mode family)** (2026-10-11, Jacob: "set that measuring as one of the things we need to test once we get those radios"). (1) **Frequency tracking in direct mode:** sweep the transmitter's carrier offset (kHz steps, both signs) and record the error-free range of raw synchronous direct-mode receive, with the FG23's AFC/frequency-offset compensation on and off (on the Si4463, AFC feedback to the PLL broke raw receive, `si4463_header_gap`); this sets the offset budget that D61's TCXO choice protects. (2) **Direct mode bit-exact** into a host port at 1 and 2 Mb/s 4-GFSK (PN9 or a known block stream). (3) **Demodulator delay** in direct mode (D56: unmeasured). (4) **Glitch-free symbol-rate change while transmitting** (D61): nudge the TX rate setting a count at a time during continuous direct TX, and watch the receiver's clock recovery, block errors and the TX backlog. (5) **Sensitivity knees** per link mode against the Si4463's (`si4463_sensitivity_bench`). (6) **Current** in RX, and TX at the planned powers, with the TCXO fitted. Results go to D56 and D61. | the FG23 is the provisional product radio (D56); these decide whether it stays and how the link uses it |

---

## 11. Facts verified in this session

- Public Simplicity SDK repository: `librail_efr32xg25_gcc_release.a` and `rail.h` present; `License.txt` says files under `librail_release` are Zlib. No `.svd` for any EFR32. `platform/Device/SiliconLabs/EFR32FG25/Include/` has `eusart`, `usb`, `iadc`, `vdac`, `ldma`, `i2c`, timers, and no `usart`, `i2s` or `pdm`. (github.com/SiliconLabs/simplicity_sdk)
- EFR32FG25 product page: 5 × EUSART (SPI, IrDA), 2 × I2C, USB 2.0 FS device, 12/16-bit ADC, 2-channel DAC, Wi-SUN OFDM MCS0–6 up to 2.4 Mb/s, "up to 3.6 Mbps"; no I2S. (silabs.com)
- EFR32xG25 EUSART emlib docs: modes are UART, RS-485, SPI, MicroWire, 3-wire, ISO7816, IrDA; SPI frames 10–16 bits; 4-frame FIFO. No I2S. (docs.silabs.com)
- EFR32FG23 and FG28 product pages: 1 × USART (UART/SPI/SmartCard/IrDA/I2S) + 3 × EUSART; 2 Mb/s GFSK; 78 MHz M33; FG23 radio boards for 433 and 868–915 MHz only. (silabs.com)
- RAIL migration guide: EFR32xG25 OFDM is a software-defined modem on RISC-V; xG21 is the only EFR32 with an integrated antenna switch. (docs.silabs.com)
- SUN MR-OFDM: STF 4 symbols, LTF 2 symbols, 120 µs per symbol. (Keysight and published papers)
- RAIL API has an "infinite" packet-length mode (`rail.h` reference). Details unverified.
- Crate survey line references (§6): tree at `c1dba8f`.

- Si4463-C datasheet (Rev 1.0, text-extracted): 142–1050 MHz; 2(G)FSK 0.1–500 kb/s; 4(G)FSK 0.2–1000 kb/s; RX channel bandwidth 1.1–850 kHz; blocking 79 dB at 1 MHz and 86 dB at 8 MHz typ; 64-byte TX/RX FIFOs (129 for dedicated TX or RX); §4.2.2.4 direct mode (TX data in, TX clock out, synchronous required for GFSK; RX data + RX clock out); §4.2.2.2 FIFO direct mode "infinite receive"; §8.5 antenna diversity evaluated during the preamble; Table 13: 4(G)FSK standard preamble 40–48 symbols, non-standard not supported.
- Silicon Labs Si4463 product page: full production until at least September 2033. Si4463-C2A-GM listed at DigiKey and Mouser.
- Ebyte E30-400M20S user manual v1.1: Si4463, 425–525 MHz, 20 dBm, 1.8–3.6 V, RX 16.5 mA, TX 100 mA typ, 20 × 14 mm, IPEX/stamp antenna, pins GPIO_0–3, IRQ, SDN, MISO/MOSI/SCK/nSEL, ANT. LCSC C2965516 in stock at $4.674 (search snippet, page itself returned 404). Ebyte quotes 1–25 kb/s for its own demo configs; the chip limits above apply.
- NiceRF RF4463PRO pinout: GPIO0 and GPIO1 exposed; GPIO2/3 drive the module's RF switch. 470 MHz variant sold on nicerf.com.
- Silicon Labs EZRadioPRO DK user guide: RF pico boards carry the radio, match and SMA and plug into the WMB930 wireless motherboard; 4463CPCE20C460 (460 MHz, +20 dBm) is active at DigiKey, $66.75, 2 in stock, 9-week lead; the older 4463-TCE20C460-EK is obsolete.
- embassy-rp supports RP2350; community PIO I2S drivers exist for RP2350 (lichen-community-systems/pio-i2s); Pico 2 embassy examples published 2026-06.

Carried over from earlier research and **not** re-verified: 4-GFSK in direct mode (see R2); CC1200 band plan; AT86RF215 bands; ATW-R3250 / EK IEM G4 headphone-cable diversity; Shure/AT antenna part numbers.

---

## 12. Glossary

- **AEAD**: authenticated encryption with associated data; encrypts the body and authenticates header plus body with a tag.
- **Direct mode**: Si4463 mode where the MCU clocks raw bits to and from the radio on GPIO pins in real time instead of using the packet FIFO; the radio still does modulation, AGC, AFC and bit-clock recovery.
- **Diversity**: receiving with two antennas (or two radios) and using whichever is better.
- **FEC**: forward error correction; redundancy that lets the receiver fix bit errors without a retransmit.
- **Foldback**: the mix sent back to performers so they can hear themselves.
- **Host**: the MCU that runs the Rust application, UI, audio I/O and crypto. RP2350 for audio, nRF52840 (T114) for MIDI.
- **IEM**: in-ear monitor.
- **Jitter buffer**: a short queue on the receiver that turns irregular arrival into a steady stream, at the cost of its depth in latency.
- **PHY / `Phy`**: the radio layer; in this codebase, the trait every radio implements.
- **PIO**: the RP2040/RP2350 programmable I/O state machines, used here for I2S/TDM and for the Si4463 bitstream.
- **PLC**: packet-loss concealment; what the decoder plays when a frame is missing.
- **Slot**: one transmit or receive opportunity per period, as advertised by a PHY; a stream frame or several of them go in a slot.
- **Stream frame**: the PHY-independent unit of audio (§4.3).
- **Superframe**: the wideband PHY's fixed period containing many slots.
- **TDD**: time-division duplex; one frequency, transmit and receive in alternating time slots.
- **TDM**: time-division multiplexed audio bus; I2S framing extended to 4–16 channels on one data line.
- **WDS**: Silicon Labs Wireless Development Suite, the tool that generates the Si4463 property table for a given modulation. **Impedance design (`hardware/rf/impedance.py`, 2026-09-15):** stack-up JLCPCB 4-layer 0.8 mm, RF on L1 over the L2 GND plane (H1=0.15 mm, Er=4.3); **50 ohm = 0.25 mm microstrip** (0.29 mm GCPW, gap 0.2) -- which is exactly the 0.25 mm the radio card already routes RF at, so its RF geometry is ~50 ohm; the improvements are to *pin* the stack-up, run the **antenna feed** (harmonic-filter -> DC block -> u.FL) as the 50 ohm line, keep every match/filter/balun interconnect < lambda/20 = 15 mm (all are, so they stay lumped), and add a **ground pour + via fence** around the RF section (the conformal-shield outline).
