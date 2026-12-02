# VisionCB rack: HTTP / WebSocket control API (design, bring-up prep)

Status: **design + host code, 2026-10-23; stage B (Ethernet on the M4, §7.1) run on the bench
the same day; stage C (the HTTP/WebSocket server, wire v2, §7.2) built and run on the bench the
same evening: reads, renames and the WebSocket fan-out work; a level change through it reset the
rack (§7.2, not root-caused), so stage B's image stays installed.** The host parts named in §9 were
built and tested on the Mac; every hardware statement is tagged.
Tags: **[measured]** on the bench or by a build, **[host]** host test or simulation,
**[inferred]** read from code, schematic or datasheet but not run, **[proposed]** awaiting
Jacob.

Scope: the VisionCB RT1176 rack (`profiles/rt1176_rack_app` on the M7,
`profiles/rt1176_rack_m4` on the M4, a Pico panel on LPI2C1). The contract is `API.md` in
this folder; this file says how the VisionCB rack serves it, what it can serve first, and how
to prove it on the bench.

## 0. Requirements this design is held to

| ID | Requirement | Source |
|---|---|---|
| R-1 | **Any change, from the Pico panel or any HTTP/WebSocket client, reaches every other client, the panel included.** The M7's applied state (`RackLink`, `apps/audio_link`) is the one source of truth: clients send requests, the M7 validates and applies, and only applied state is published, to the panel (M4 state queue) and to network clients (GET + WebSocket push), the client that asked included | Jacob, 2026-10-23 (decision C14 below) |
| R-2 | Audio capture, codec and radio timing stay deterministic and independent of control and network work: network work off the M7's audio path, everything bounded, no long critical sections | Jacob; 2026-10-22 finding (control-core peripheral polling, GPT1 reads on a slow clock, delayed the eDMA) |
| R-3 | Auth off by default, optional admin password / per-mix PIN later; OSC read-only by default; no console (X32) emulation; the send matrix is the v1 model | `API.md` C4, C9, C10 |
| R-4 | Apps control the rack over the network; packs only receive (in-band control fields) | `PLATFORM_PLAN.md` §3.10, D13 |
| R-5 | Remote settings reach packs only through the main link's fixed control fields; no 2.4 GHz / second wireless control link; retune information only in band; the operator picks frequencies and moves mixes, software never picks, suggests or ranks | `API.md` C13, `PLATFORM_PLAN.md` D13 (§10 below) |

### C14 (new control decision, recorded in `API.md` §0)

**On a rack whose audio core applies settings itself, the API's state is the applied state.**
A write is a request: it is validated against the published state with the API's own rules
(C7, C12, C13), mapped to the rack's commands and sent through the same queues and checks as
the panel's commands; nothing a client can read changes until the rack publishes. Every
published change goes to every client as `changed` (the sender included, `by` = the client
the change satisfied first, 0 for the panel or the rack) and to the panel through the state
packet it already mirrors. Each request settles once: `ok` with the stored values when the
published state shows them, an error when the rack refuses it or its deadline passes
(`not_applied`), or `superseded` when the same client asked for the same leaves again first.
Refines C6 (rev now bumps only on applied changes) and §3.10's "front panel is one more
client" (both enter through one queue).

## 1. What the VisionCB has (Ethernet)

| Fact | Source | Tag |
|---|---|---|
| J400 is a gigabit RJ45 (two LEDs) behind a **Microchip KSZ9031RN** PHY (U401) over **RGMII**, 25 MHz crystal; the strap notes on the sheet also list the KSZ9131 | VisionCB-RT1176-STD v1.2 schematic, `~/Downloads/osrf_research_tmp/somlabs/sch.txt` ("Gigabit Ethernet", "KSZ9031RN", J400) | [inferred] |
| RGMII on GPIO_DISP_B1_00..11 (1.8 V domain), MDC GPIO_EMC_B2_19, MDIO GPIO_EMC_B2_20, INT GPIO_EMC_B1_40, RESET GPIO_EMC_B1_41; SoMLabs names them `ENET-QOS.*` | VisionCB datasheet p. 26 "Ethernet socket"; VisionSOM datasheet SO-DIMM 95-129 (`ds.txt`, `som.txt`) | [inferred] |
| Those pads also carry **ENET_1G** (RGMII ALT, and ENET_1G_MDC/MDIO on EMC_B2_19/20), so either the ENET_1G MAC or the ENET_QOS MAC can drive J400 | NXP `fsl_iomuxc.h` for the RT1176 (`~/Downloads/osrf_research_tmp/nxp_rt1176_iomux/`) | [inferred] |
| Offline Rust drivers: `imxrt-enet` 0.1.0 (10/100 `ENET` only: it takes `ral::enet::Instance`; the RAL types ENET_1G as a separate `enet_1g` block, a register superset with RCR.RGMII_EN, ECR.SPEED, extra queues), `smoltcp` 0.12/0.13, `embassy-net` 0.9.1 (smoltcp 0.13), `mdio` 0.1.2, `usbd-ethernet` 0.4.0 (CDC-NCM for `usb-device`, smoltcp 0.12), `imxrt-usbd` 0.4.2 (`usb-device` bus), `embassy-usb` 0.6 (has CDC-NCM, but no i.MX RT driver for it offline). **No ENET_QOS driver, no KSZ9031 driver** (PHY init is a few MDIO writes) | `~/.cargo/registry/src` (nothing downloaded) | [inferred] |
| D47 already chose this path for the mainboard: KSZ9031 RGMII on ENET_1G, `imxrt-enet` extended for ENET_1G (~150-250 lines in the crate, plus ~200-300 lines of board bring-up: LPCG, GPR RGMII bits, the 125 MHz root, pads, PHY init) | `PLATFORM_PLAN.md` D47 | [inferred] |

## 2. Where the API runs: the M4

| Option | Determinism (R-2) | Work | Verdict |
|---|---|---|---|
| **M4: Ethernet MAC + smoltcp + HTTP/WS/OSC + the API state, beside the panel host** | Network work never runs on the M7. The M7's only added cost is the existing control pass (one command per 20 ms, one state packet per fresh status), which the panel already uses. Residual risk: ENET DMA traffic on the shared interconnect next to the M7's eDMA (§6) | Driver (ENET_1G + PHY), stack, server port, memory layout (§5) | **Recommended** [proposed] |
| M7: the same on the audio core | Every packet, socket and JSON byte on the core that runs capture, codec and radio refill: what the 2026-10-22 finding warns against | Least plumbing | Rejected |
| Split: MAC on the M7, stack on the M4 | Interrupt and descriptor work on the M7 for every frame | More plumbing than either | Rejected |

The M4 already owns everything the API's requests touch on the control side: the panel
host, the M7's mirrored state (`mirror` in `rt1176_rack_m4/src/main.rs`), the command and
layout queues the panel writes, and `control_line`'s checks. The API becomes a second
writer into the same queues, so the M7 still sees one ordered stream of requests (§4).

Constraints on the M4 [inferred from its source]: one cooperative loop, no interrupts
(`schedule_wake` is a no-op), a 1 ms quiet spin per pass, LMEM caches off, logger silent.
The network has to be polled the same way: smoltcp `Interface::poll` plus socket state
machines, each pass bounded (at most N frames received and M bytes written per pass, §6).

## 3. Transport: Ethernet first, USB-NCM later

| | Ethernet on J400 (M4) | USB CDC-NCM on USB1 (today the M7's) |
|---|---|---|
| Who touches the bytes | M4 only | The M7 (its USB stack: `imxrt-log` `usbd` backend, the logger and the firmware updater live there) |
| Determinism | Fits R-2 (DMA contention to be measured, §6) | Puts USB interrupt work and frame handling for the network on the audio core, unless (a) frames are copied M7 → M4 over a new IPC ring (bounded copies on the M7 per frame) or (b) USB1 moves to the M4 (`ipc::cmd::USB` and an M4 USB path existed for the old M4 updater, whose stall is unresolved) |
| Drivers offline | `imxrt-enet` needs the ENET_1G extension (D47); `smoltcp` 0.13 matches it | `usbd-ethernet` + `imxrt-usbd` (usb-device), smoltcp 0.12 (a second smoltcp, or a fork); `imxrt-log` owns the USB device, so a composite (logger + updater + NCM) means replacing its USB layer |
| Product relevance | The mainboard has Ethernet (D13, D47); the server, API and memory layout carry over. The MAC/PHY layer carries over only if the mainboard keeps KSZ9031/RGMII (open question Q3) | D13 wants the API on USB too ("a laptop on a cable") |
| Risk to recovery | None: USB untouched | Touches the only field-update and log path |
| **Recommendation** | **First** [proposed] | **Later**, once USB moves to the M4 or a frame ring is measured harmless; not in the first bring-up |

A cable-free first step is possible before any driver work (stage A in §7): JSON lines over
the M7's existing USB CDC port, forwarded to the M4 through a small new byte ring, answered
through the log ring. It exercises the whole request/apply/fan-out path with the Pico on the
bench, at the price of a few bytes per line on the M7 (the Teensy rack's one-line API,
`osrf_control::line`, works this way today).

## 4. How state and requests flow (C14)

```
 browser / app / OSC          Pico panel (I2C, D68)
        |  HTTP, WS, UDP              |
        v                             v
  M4: rack_sync::Sync  -------->  M4: RackLink.commands / .layouts (one FIFO per kind)
      (validates, maps,  requests      ^        |  one request per M4 pass
       coalesces)                      |        v
        ^                       panel host   IPC ring M4->M7 (4 x 1 KiB)
        |                              ^        |
        |   M4: decode_state ----------+        v
        |   (mirror for the panel,     M7: control_core (one per 20 ms pass)
        |    snapshot for the API)       -> control_line / RackLink -> audio, radio, store
        |                                        |
        +------------- IPC ring M7->M4 (2 x 1 KiB, 815-byte state packet, ~10/s) <-+
```

1. **Read.** `GET /api/v1/state` and every WebSocket client read `Sync::st`, which only
   `Sync::observe` writes, from the M7's state packet (`rack_control_wire::decode_state` ->
   `rack_control_api::snapshot` -> `rack_sync::project`). The panel's mirror decodes the
   same packet. Both views move on the same packet [host: `control_api_fanout.rs`].
2. **Write.** `rack_sync::plan` runs the API's full validation on a copy (`Txn`, C7 confirm,
   C12 clamping, C13 floor), refuses paths this rack does not apply (`unsupported`, §8),
   adds this rack's own rules (frequency wholly inside 470-608 MHz as `control_line`;
   names and levels only for mixes on air; sends must be route-shaped), and produces
   `RackRequest`s. Nothing is published.
3. **Queue.** Requests wait in a coalescing outbox (latest wins per key: settings per
   position, name per mix, retune, layout), then enter the panel's own path on the M4:
   `control_line::retune` / `rename` and `RackLink.commands` for commands,
   `RackLink.layouts.queue` (revision and busy checks against the mirror) for layouts
   [inferred: `rt1176_rack_m4` `http-api` scaffold builds; untested on hardware].
4. **Apply.** The M7 takes one request per pass, validates again (its `control_line`,
   `apply_mix`, `layout::validate` with the revision), applies, saves applied settings
   (`rack_names`), and publishes on its next status (~10/s).
5. **Fan out.** `observe` diffs the packet into the state, bumps `rev` (C6) and sends one
   `changed` to every network client; the panel gets the same packet. `by` is the first
   pending request the change satisfies, else 0 (panel or rack). Attribution is
   informational; values are what count.
6. **Settle.** A pending request settles once: `ok` + applied values when the state shows
   every leaf it asked for (checked on each packet), the mapped error when the M7's layout
   result names its revision, `not_applied` at its deadline (1.5 s; 6 s for a retune or a
   layout, which the rack holds for its follow hold), `busy` when the M4-side checks refuse
   it, or `superseded` (`ok: true, superseded: true`) when the same client sent the same
   leaves again first. REST answers when its request settles; WebSocket gets a `result`.

### 4.1 Ordering and conflict rules

| # | Rule |
|---|---|
| O1 | One serialization point: the M4's `RackLink` queues, written by the panel host and the API alike, forwarded in FIFO order, applied by the M7 in arrival order. **Last applied wins**; nobody's view is ahead of the M7 |
| O2 | Validation twice: on the M4 against the mirror (API rules + the panel's checks), authoritatively on the M7. A request valid on the M4 can still be refused by the M7 (e.g. the layout changed meanwhile): it settles `not_applied` or with the layout error |
| O3 | `if_rev` compares with the applied `rev`; a layout request names the M7's layout revision (`rev_mismatch` when stale) |
| O4 | A layout / link-mode change goes alone in a request (`conflict` otherwise): positions move under it |
| O5 | While a layout change is pending on the M4 (`layouts.busy()`), names, levels and retunes are refused `busy`, exactly as for the panel |
| O6 | A client that sends the same leaves again before the first settled supersedes it (a dragged fader is one command per transport slot, not thirty, and no error toasts) |
| O7 | Disruptive changes need `confirm` (C7): frequency, layout, link mode. Nothing transmits below 470.000 MHz (C13 floor and the rack's own 470-608 MHz rule) |
| O8 | Panel drafts stay on the Pico (D68); the Pico's freshness checks see network-originated changes as any other observed change. **Unverified** for network changes: hardware test F6 |

### 4.2 Throughput and latency budget (arithmetic, unverified on hardware)

- M7 intake: one request per 20 ms pass = **50 requests/s for panel and network together**
  [inferred: `control_core.rs`]. The outbox coalesces per key, so a dragged fader costs one
  slot per pass, whatever the client's rate (API.md asks clients for ≤ 33 sets/s per path).
- Publication: on fresh audio status, ~10/s [inferred: `RackLink` doc]; the M4 decodes each
  packet within one loop pass (~1 ms + panel I2C work).
- Apply-to-visible: queue wait (0-20 ms per request ahead) + the M7's pass + the next
  publication (≤ ~100 ms) ≈ **20-150 ms** typical; a retune completes after the rack's 4 s
  follow hold.
- IPC: unchanged rings (states 2 x 1 KiB, commands 4 x 1 KiB); the state packet is 815 bytes
  (4 + 496 panel config + 32 levels + 54 layout + 224 definitions + 5 result).

## 5. M4 memory budget

| Item | Size | Tag |
|---|---|---|
| M4 code TCM (image: vectors + .text + .rodata) | 128 KiB | [inferred: `memory.x`] |
| Today's M4 image | 76,188 B text (48,852 .text + 26,400 .rodata + 936 vectors) | [measured: build 2026-10-23] |
| + `http-api` scaffold (sync, projection, forwarding; no request path, no network) | 111,012 B | [measured: build] |
| + the request path, JSON reader, state document writer and `/meta` (pulled in for measurement, not committed) | **does not link: 39.5 KB over the 128 KiB** | [measured: link error] |
| Stage B (`http-api`: scaffold + ENET_1G driver + KSZ9031 init + smoltcp IPv4/ARP/DHCP/ICMP), code TCM | 100,080 B image (63,856 .text + 32,792 .rodata + 2,496 .data + 936 vectors) of 128 KiB | [measured: build 2026-10-23] |
| Stage B, M4 OCRAM slice | 27,752 B `.ocram_text` (smoltcp, osrf-control, the `net`/`http`/`api` modules) + 12,544 B `.ocram_bss` (4 RX + 4 TX descriptors and 1536-byte buffers) of 128 KiB | [measured: build] |
| + TCP/UDP sockets, HTTP/WS server, OSC | not measured | |
| M4 data TCM | 128 KiB; today .data 2.3 KB + stack | [measured] |
| `State` | 9.3 KB (64-bit host figure, API.md §5; smaller on the M4) + a 9 KB `Txn` copy on the stack per request | [host] |
| Pending requests | 16 x ~250 B | [inferred] |
| ENET rings | 4 RX + 4 TX x 1.5 KB ≈ 12 KB, **must be in OCRAM** (bus masters do not see the M4's TCMs at their local addresses) | [inferred] |
| Sockets | e.g. 2 HTTP + 4 WebSocket + 1 UDP, 2 KB RX + 2-4 KB TX each ≈ 25-35 KB | [proposed] |
| Stage C (`http-api`: + TCP, the server, wire v2), code TCM | 104,724 B of 128 KiB (58,872 .text + 39,796 .rodata + 5,120 .data + 936 vectors), 4.6 KB more than stage B: core's float parsing (and its 10 KB of tables) replaced, its float formatting moved to OCRAM | [measured: build 2026-10-23] |
| Stage C, OCRAM | 117,656 B `.ocram_text` + 51,968 B `.ocram_bss` (rings, and 7 TCP sockets x (1,536 RX + 4,096 TX)) of the slice, grown to 192 KiB at 0x2028_0000 (`osrf_rt1176_ipc::RACK_M4_OCRAM_ADDR`; the M7's OCRAM ends at 0x2027_C800) | [measured: build] |
| Rack UI (2026-10-24, branch visioncb-rack-ui, `http-api,fw-update`) | the slice grown to 204 KiB at 0x2027_D000 (the 4 KiB boundary above the M7's 0x2027_C800): 151,328 B `.ocram_text` (the API, web/rack-ui's 20,974 B gzipped files) + 51,968 B `.ocram_bss`, ~5.5 KB left; code TCM image 118,604 B of 128 KiB | [measured: build; not run on the rack] |
| Stage C, data TCM | .data 5,120 + .bss 4,632 + .uninit 23,024 (the API's state 22,496, the Ethernet's 528); the rest is the stack. Deepest frames: main 22.5 KB, `rack_sync::plan` 17.5 KB, `Sync::request` 3 KB | [measured: disassembly] |
| Web UI (gzip) | ~15 KB, copied to RAM at boot (the M4 must not read NOR while the M7 writes settings to it) | [inferred] |
| Web UI in the NOR (2026-10-26, branch m4-space, `http-api,fw-update`): the gzipped files (26,616 B) left in the M7 image at 0x3000_3000 (`osrf_rt1176_ipc::RACK_M4_NOR_ADDR`, first in its `.xip`) and read by the M4 over FlexSPI1's AHB window a socket's room at a time, only inside `NorGate` (the M7 holds it across every settings erase, program and read, and for good before an update's write) | `.ocram_text` 154,896 -> 128,600 B (-26,296), `.ocram_bss` 48,384: 31,912 B of the 204 KiB slice left (was 5,616). Code TCM image 129,988 -> 130,104 B (+116 `.text`) | [measured: build; not run on the rack] |
| Web UI as built (`osrf-web-ui`, 2026-10-24): 16,540 B gzipped (615 + 2,691 + 13,234) in `.ocram_text`, copied by the M7 with the network code | OCRAM 117,656 -> 135,176 B `.ocram_text` (+17,520: the files and ~1 KB of server code), `.ocram_bss` 51,968 unchanged: 9,408 B of the 192 KiB slice left. Code TCM image 104,980 -> 105,376 B (+360 `.rodata`, +36 `.text`); `.uninit` +16; `start_api`'s frame +16 B | [measured: build] |

**Conclusion:** the API and network code cannot live in the M4's code TCM next to the panel
host. They have to run from OCRAM: the M4's 128 KiB slice at 0x2029_0000 is unused today
(`.ocram` is empty), and code there is slower without the LMEM code cache (now off), which
matters little for control work. A linker split (panel host + forwarding in TCM, API +
network in OCRAM) and possibly more OCRAM for the M4 (the M7's linker ends below
0x2029_0000) are the first bring-up tasks, with Q9. Trimming the M4's copy of
`osrf-control` (serve `/meta` and the channel-plan tables as static files) helps but does
not remove the need.

## 6. Determinism (R-2)

- The M7 does no network work. Its control pass is unchanged: one command, one state packet,
  `yield_now` between definition reads, no waits on the M4 [inferred: `control_core.rs`].
- The M4 bounds each pass: at most a few received frames and a few KB written per pass,
  socket buffers fixed, no allocation, no unbounded parse (the JSON reader is bounded; a
  request body over the buffer is refused).
- **Open risk: ENET DMA.** On 2026-10-22 a second DMA channel caused ADC overruns
  (handover `2026-10-22-visioncb-m4-deterministic-audio.md`). The ENET MAC's DMA writes
  frames into OCRAM on the same interconnect. Mitigations: run the link at **100 Mb/s** for
  bring-up (the KSZ9031 can advertise 10/100 only), small rings, the MAC's receive filter
  (unicast + broadcast for ARP, multicast only for mDNS), and the test in §8 T3 before
  anything else. If it fails: lower the ENET's bus priority (NIC-301 QoS), or move audio
  buffers away from the OCRAM bank the ENET uses.
- No flash reads by the M4 while the M7 saves settings (assets in RAM).

## 7. First hardware bring-up: what is in scope

| Stage | Content | Exit test |
|---|---|---|
| A (optional, no Ethernet) | JSON lines from the M7's USB CDC to the M4 through a new byte ring; `rack_sync` on the M4 answers through the log ring | §8 F1-F7 with the line client and the Pico |
| B | ENET_1G + KSZ9031 at 100 Mb/s on the M4 (D47's driver work), DHCP (static address as a build option), ARP/ICMP | §8 T2, then T3 (determinism). **Done 2026-10-23** (§7.1) |
| C | HTTP/1.1 + WebSocket server on smoltcp (port of the mock's `net.rs`), the API routes below (web UI from RAM moved later: TCM) | §8 F1-F8, T4. Built and partly run 2026-10-23 (§7.2) |
| Later | OSC (read-only), mDNS, DHCP, auth (C10), USB-NCM, actions beyond `edit_mixes` | |

### 7.1 Stage B as built and measured (2026-10-23)

Feature `http-api` on the M7 crate (off by default; its build.rs passes it to the M4 build).

- **M7** (`profiles/rt1176_rack_app/src/enet_prep.rs`), before it releases the M4: SYS_PLL1 to
  1 GHz with its /2 output, the ENET2 root at SYS_PLL1/2 / 4 = 125 MHz (observed 125,009,408 Hz),
  LPCG `Enet_1g` (113), IOMUXC_GPR5 ENET1G_RGMII_EN, the RGMII pads (GPIO_DISP_B1_00..11, ALT1,
  with their input selects), MDC/MDIO (GPIO_EMC_B2_19/20, ALT2) and a 10 ms reset pulse on
  GPIO_EMC_B1_41 (GPIO8_IO09). Pad controls stay at reset values (logged: 8, 12, 8). The M7 logs
  a `net:` line every 5 s from the shared block's new `net` fields (IPC `LAYOUT` 0x4F53_0002).
- **M4** (`profiles/rt1176_rack_m4/src/net`): an in-repo ENET_1G driver (polled, enhanced
  descriptors as `imxrt-enet` 0.1.0, RCR.RGMII_EN, ECR.SPEED clear, software checksums), the
  KSZ9031 found by its ID on MDIO (it answered at address 0), advertising 100BASE-TX only, link
  checked every 500 ms; smoltcp 0.13 with a DHCPv4 client (host name `osrf-rack`) or the static
  address in `OSRF_RACK_NET_STATIC` (`a.b.c.d/len[,gw]`, build time), ICMP echo by the interface.
  MAC = 0x02 + 5 bytes of a hash of OCOTP fuse words 16/17 (the SDK's unique-ID words).
- **Bounded work per M4 pass**: at most 4 received frames, one egress pass, an MDIO link check
  every 500 ms (3 reads, ~32 us each, waited on the DWT, EIR read every 4 us). The 1 ms quiet
  interval is unchanged. Network code and DMA rings run from the M4's OCRAM slice
  (memory.x `.ocram_text` / `.ocram_bss`; the M7 copies the OCRAM part with the TCM image).
- **T2** [measured]: PHY ID 0x0022_1622, link 100 Mb/s full duplex to Jacob's LAN, DHCP lease
  192.168.0.155/24 (gateway 192.168.0.2) within ~15 s of boot; the Mac's ARP table shows
  2:c3:7f:27:1d:aa; `ping -c 20`: 0 % loss, RTT 0.49/1.18/1.99 ms (min/avg/max).
- **T3** [measured, 679 s of continuous log]: `ping -i 0.2` (3,250 sent, 0 lost, avg 1.24 ms,
  max 6.1 ms) plus five bursts of `ping -s 1400 -c 200 -i 0.01` (1,000 sent, 0 lost, avg
  2.1-2.3 ms). Rack: 136 of 136 five-second windows with 0 ADC overruns, 0 DMA errors, 0 radio
  underruns, 0 shifter errors, 0 empty words, 0 tx/source errors, no reboot; MAC rxerr/txerr 0,
  CRC 0, drop 0. Pack over the same 647 s: 1,941,123 blocks decoded, 0 new lost or concealed
  blocks, 0 bad tags, 0 new resyncs, 0 DAC stalls, 0 misses. M4 loop beat 96.3-96.9/s with the
  network (99.3-99.8/s without, 60 s check of the default build). Longest network pass 132-137
  us in a 5 s window (a link check), 1,044 us in the windows with 1400-byte bursts (four large
  frames, software checksums, code fetched from OCRAM without a cache).
- Not run: T2's direct-cable 1,000-ping run, T3's (b)-(e) loads (flood, HTTP, WebSockets, a
  broadcast flood), T4 (unplug/replug), a 30-minute run, a cold power cycle.
- Two boots of the image (each after a USB update): the same MAC 02:c3:7f:27:1d:aa and the same
  lease 192.168.0.155 both times; the second boot's 35 s check: 7 clean windows, `ping -c 10`
  0 % loss.

### 7.2 Stage C as built and measured (2026-10-23)

**Built** (feature `http-api`; host-tested parts tagged [host]):

- `osrf-control`: `http` (request heads read from the bytes waiting in a socket, chunked
  framing, the WebSocket accept key and frames), `stream` (a large document written a unit at a
  time, byte for byte as `tree::write_node` / `proto::write_config`: the 44 KB state and the
  96 KB config through 4 KB socket buffers), `rack_server` (the server over a small socket
  trait: the routes below, REST writes answered when they settle, WebSocket `hello` / `changed`
  / `result` / `topology` / meters, at most 4 WebSockets and 6 connections with the next one
  answered `503`, idle connections closed after 10 s, `/config/network`), JSON numbers without
  core's float tables (`json::parse_f32`), link modes from the rack's menu (Q6:
  `osrf_control::LINK_MODES` = `osrf_link_mode::MENU`), `rack_sync::LayoutRequest` (a layout
  request without definition edits, ~70 B instead of ~560: the M4's stack holds a plan of them)
  [host: 92 tests, 17 of them new].
- **Wire v2** (`rack_control_wire.rs`, control `VERSION` 0x4354_0002): the state packet `RCS2`
  carries 32 input meter codes and the M7's newest 8 answers (sequence number, code); a type-3
  request wraps a command, or a network setting, with a sequence number. The M7 checks it as
  its audio task and `control_line` would (`wire::check`: layout pending, not on air, level
  range, input, name rule, tuning range), then queues it, and answers; the M4 settles the API
  request with that reason at once (`rack_control_api::refusal_error`). The panel's commands
  (type 1) and layout requests (type 2) are unchanged [host: 5 tests in `control_wire_v2.rs`].
- **dBFS meters** (Q10): the audio task keeps the peak it already measured for the panel in
  `RackView::peaks` (a store per channel, no new computation); the M7's control task turns
  them into level codes when it builds a state packet. Measured cost of the codes plus the
  packet's encoding on the control task: at most 11,433 DWT cycles (≈14.3 µs at 798 MHz) per
  packet, ~10 packets a second [measured, M7 log]. The audio-path side (one store per channel,
  a 128-byte larger view copy every 100 ms) was not measured on its own [U]. RMS not measured
  (frame flag bit 0, rms bytes 0).
- **Mix meters** (2026-10-24, wire v3 `RCS3`, control `VERSION` 0x4354_0006): the rack's
  router keeps each mix's (left, right) peak **after its master gain**, as the encoder gets it
  (a clipped sample reads full scale), held between the 100 ms status publishes
  (`osrf_audio::io::MixFeed::take_mix_peak`); the state packet carries them per carrier
  position (`State::mix_peaks`, 8 strips, 24 bits each). The M4 turns them into level codes for
  the meter frames' `n_mix` channels and `GET /api/v1/meters`' `mixes` (API.md §4: mixes on
  air in id order, L, R or mono; all or none), and into the panel's 0-100 levels: a panel
  reporting configuration schema 6 or later (`osrf_panel::state::MIX_METERS_SCHEMA`) gets them in a `METERS`
  message at offset `MIX_LEVELS_OFFSET` and shows them on the mix strips; an older panel keeps
  the routed inputs' levels. The rack UI marks a mix bar at -0.5 dBFS or more for 2 s.
  Host-tested; not yet run on the board.
- **Front panel System screens** (branch `panel-settings`, 2026-10-26): a panel reporting
  configuration schema 7 (`osrf_panel::system::SCHEMA`) gets the rack's name, host name,
  firmware version and build, the panel lock, the stored network setting, the one in use (address,
  link) and any network trial (`osrf_panel::system::Status`, registers 0x28-0x2b, re-sent when it
  changes, so once a second while a trial counts down); its requests (rack name, network setting,
  keep / put back a trial) go through the same server calls as the web page's (`Server::
  request_settings`, `panel_net`, `confirm_net_trial`, `revert_net_trial`), so the change is
  stored by the M7 and published to every client. A panel network change follows the web page's
  rule: one that keeps the clients' address is stored at once, one that moves it is a trial put
  back after 60 s unless kept on the panel (or confirmed from the new address). `/system/panel/lock`
  refuses the panel's name and network changes (not keep / put back). Only in `http-api` images
  (the M4's `http::panel`, from OCRAM; a stub otherwise). Host-tested; not run on the rack.
- **RF switch** (branch `rf-switch`, 2026-10-26, wire v4 `RCS4`): an RF request (type 8,
  `[8, target, on]`, also inside a sequenced request; target the M7's radio index or 0xFF for the
  system switch) sets the M7's switches (`control_core::rf`); the radio adapter
  (`osrf_phy_si446x_stream::RF_ON`, `system && radio`) follows between two blocks without
  waiting on the chip: `CHANGE_STATE` READY off (no carrier, the port drops the words, the stream
  and its counters run on, the read-back then expects READY), `START_TX` on. The state packet's
  last byte carries both switches and what the radio holds (`State::rf`); the API's
  `/carriers/{c}/rf_on` and `/system/rf_on` project from it, so a panel change reaches every
  client. The API's RF requests are not held back by a pending layout change. Not stored. Bench
  2026-10-26 (VisionSOM rack + Teensy pack): off and on through the API, the read-back held
  (0 bad rounds, 0 recoveries).
- **Network setting** (Q4/Q11): `PUT /api/v1/config/network` (DHCP or a static address, with
  confirm) goes to the M7 as a sequenced request; the M7's store keeps it under `net/ipv4`
  (version 1, 10 bytes, `rack_names.rs`) and publishes the saved one in the shared block
  (`net_stored`, IPC `LAYOUT` 0x4F53_0003); the M4 uses it at its next start (waits up to
  500 ms for it, else DHCP); the build-time `OSRF_RACK_NET_STATIC` still overrides. The answer
  says it applies at the next boot. Not run on the rack.
- M4: 7 TCP sockets on port 80; each pass the server runs between the stack's receive and
  transmit halves, with a 6 KB output budget; the API's state in `.uninit` statics; the stack's
  high-water mark reported to the M7's `api:` log line (that line printed 0 on the bench image:
  it scanned from `__ebss`, below `.uninit`; fixed to `__euninit` afterwards, not run).

**On the bench** (image `http-c-dev2.bin`, SHA-256 d338741f..., [measured]):

- The first image did not get a DHCP lease (no frame sent). Its M4 stack could not hold its
  frames (main's was 61 KB, the write path 38 + 32 KB more, ~79 KB of stack) [inferred: the
  overflow itself was not observed]. With the statics, `LayoutRequest`, a plan of 18 requests
  (a name and settings per mix on the carrier, a retune, a layout) and the TCP buffers in
  OCRAM, the lease (192.168.0.155) came as in stage B.
- Reads: `GET /api/v1/info` 18 ms; `/state` 44,304 B in 274 ms; `/meta` 7,918 B, 104 ms;
  `/config` 96,552 B, 393 ms; `/chanplan` 7,951 B, 49 ms; `/meters`; `/config/network`
  (`in_use` DHCP 192.168.0.155/24, gateway 192.168.0.2). `limits.link_modes` lists all seven
  modes, HQ / Max included.
- Fan-out (scratchpad `func_test.py`, 33 of 34 checks): two WebSocket clients; a REST rename
  answered once applied (46 ms) and reached both as `changed`; a WebSocket `set` got its
  `result` in 35 ms and the other client the `changed` (`by` = the sender), no `result`;
  refusals with their reasons (mix-name rule, below 470 MHz, retune / layout without confirm,
  a layout that does not fit, a stale `if_rev`, a send matrix (Q5), unsupported settings,
  actions, config import, network without confirm or with a broadcast address, a bad path);
  JSON meters asked at 30 Hz came at the capped 10 Hz (51 in 5 s), binary frames 51 in 5 s; a
  fifth WebSocket got `503`. The one miss: `PUT /state/system/network/dhcp` without confirm
  answers `needs_confirm` (409), not `unsupported`: the API's own checks run first. All these
  refusals came from the M4's checks; no M7 refusal was provoked on the rack (the M7's
  reasons are host-tested only).
- During that run the rack's 5 s windows showed 0 ADC overruns, 0 DMA errors, 0 port
  underruns, 0 shifter errors; the M4's network pass was at most 209 µs per window, but 26,263
  µs once since boot (a streamed document; which one was not isolated) [U: bounded per pass].
- **A level change reset the rack**: 2 of 2 through the API on `http-c-dev2` (PATCH -3 dB,
  PUT -1 dB), and 2 of 2 from a temporary hook queueing the same command on the M7 itself (no
  network traffic; `http-c-e2`, not committed). RTWDOG3 reset about 1 s after the command; the
  watchdog notes put the M7 in the rack loop (`run_rack_with`, LR in `layout::service`) or the
  codec, with the radio port starved (the producer stopped). A level equal to the applied one
  did not reset, nor did two renames (saved to the NOR as records 13 and 14), so the save is
  not the trigger. A default build (no `http-api`) of this tree with that hook compiled in
  (and not yet fired) boot-looped the same way, the watchdog notes repeatedly at one load in
  `osrf_codec::hq::fx` code; the same tree without the hook, and bisect builds adding each
  M7-side change to stage B, booted. That is the code-layout-sensitive M7 stall commit
  09a296d4 describes ("whether a given layout hung moved between builds"): this stage hits it,
  it is not root-caused here [U].
- Not run: T3 under load, persistence of a level across a reboot, the `/config/network`
  round trip on the rack, the panel with network clients (Pico unpowered).
- Left installed: stage B's `http-b-3dfc41cf.bin` (SHA-256 fb0d0289...), audio counters clean
  after it. Settings as before but mix 1's name is now a saved override "Mix B" (record 14;
  it was the boot label), both levels 0 dB, unmuted, inputs 0/1, 471.552 MHz.

**Endpoints and paths in scope for stage C** (the rest answer `unsupported`, 501):

| API | On the VisionCB rack |
|---|---|
| `GET /api/v1/info`, `/state`, `/state/<path>`, `/meta`, `/chanplan`, `/config` | Served from the M4's applied-state copy |
| `GET /` (`/index.html`), `/app.css`, `/app.js` | The web UI (`web/control`), gzipped at build time by `web/control/pack.py` (`core/web_ui`), from the M4's OCRAM: `Content-Encoding: gzip`, `Cache-Control: no-cache` with an ETag (a hash of the gzipped files; `304` to `If-None-Match`), sent a socket's room at a time (at most the server's 3 KB scratch per pass) [host: `rack_server::tests`; not run on the rack] |
| `PATCH /api/v1/state`, `PUT /api/v1/state/<path>`, WS `set` / `patch` / `get` | Through `rack_sync`, for the paths in the next table |
| `GET /api/v1/ws` | `hello`, `changed`, `result`, `topology`; `status` once status paths have a source |
| `GET /api/v1/meters`, binary meter frames | Input meters from the packet's 32 level bytes (scale to the §4 level code: open, Q10); mix meters (post-master) from the packet's `mix_peaks` (wire v3) |
| `POST /api/v1/actions/edit_mixes` | Candidate: maps to a layout request with definition edits, as the panel's mix editor does |
| Other actions, `PUT /config`, `POST /firmware`, scenes, pairing, rekey, reboot | `unsupported` (no owner on the rack yet; firmware stays on the USB updater) |

**Path mapping** (`rack_sync::owned`, `rack_control_api::forward`):

| API path | Rack request | M7 command / check |
|---|---|---|
| `/mixes/{m}/name` (mix on air) | `MixName { id: m, name }` | `RackCommand::MixName` via `control_line::rename` (mix-name rule, not while a layout is pending) |
| `/mixes/{m}/master/gain_db`, `/master/mute`, `/sends/{i}/gain_db`, `/pan`, `/mute` (mix on air) | `MixSettings { position, left, right, gain, mute }`; the sends must be a route: one send at 0 dB centred = `(i, i)`, two at 0 dB hard left/right = `(l, r)` (on a mono mix pan is ignored: two sends = the rack's sum), none = no input | `RackCommand::MixSettings` -> `apply_mix` |
| `/carriers/0/freq_khz` (confirm) | `Retune { khz, pick: None }` | `RackCommand::Retune` via `control_line::retune` (wholly inside 470-608 MHz, any kHz), then the in-band follow announcement; the M7 drops its channel pick unless `khz` is the pick's channel |
| `/carriers/0/group`, `/channel` (confirm; 2026-10-24) | `Retune { khz, pick: Some(words) }`, `words` = `Selection::to_words` of the pick in the `visioncb_bench` tables | wire type 5 (a tune, also inside a sequenced request) -> `control_core::tune`: a channel of the rack's table at `khz` (else `not a channel`), retuned the same way when the frequency differs, the pick kept in `rack_names` (`radio/00/pick`); the state packet's pick feeds `/carriers/0/group`, `/channel`, `/channel_label` |
| `/carriers/0/link_mode`, `/layout`, `/mixes`, `/inactive_layout`, `/inactive_mixes` (confirm) | `Layout(osrf_mix_layout::Request)` with the M7's layout revision | wire type 2 -> `RackLink.layouts` -> `layout::validate` |
| Read-only: `/slots`, `/inputs/*` presence, `/carriers/0/*` derived, `/mixes/{m}/carrier|position|width` | from the state packet | — |
| Not applied by this rack yet: colours, input names/trims/stereo, system name, network, OSC settings, clock, RF power/on, region, packs, scenes, carrier 1 | `unsupported` | Q4, Q5 |

`RackCommand::Route`, `LinkMode` and `Label`/`MixId` are not used by the API here: `MixSettings`
carries the route, the layout request carries the mode and the ids.

### 7.3 The rack UI and its RF scan (2026-10-24)

The M4 serves `web/rack-ui` at `/` on the one API (`API.md` §9): staged air settings under
`/air` (held by the M4, committed at once and sent to every client, never stored), the
`apply` / `discard` / `undo` actions (`rack_sync::Sync::apply`: the layout first, then the
retune once the layout shows applied), `/features`, `/mixes/{m}/route`, `GET /api/v1/link_modes`.
Host-tested (`the_rack_uis_requests_on_this_rack`, `tools/control_mock/ui_check.js` against
`--rack-sim`); **not run on the rack**.

Bench, 2026-10-24 (image 6ce83bf4, the main session): the page renders, live meters, lock and
features right, an API write reaches the open page at once; a linked stereo mix took only one
side from a click in the matrix (the input pairs were unlinked by default: they are linked now,
`rack_sync::rack_state`), and the first load took ~5 s (the page read the whole 45.5 KB state
document and then the link modes and channel plan one after another: it now reads
`/api/v1/state?sends=0`, 5.4 KB, with the other two at once; unmeasured on the rack). A rack
with no stored frequency (a fresh store) starts on the VisionCB default, 471.750 MHz (G1 ch1,
visioncb-group-ch), not where an older image left the radio: packs on another frequency lose it
until the frequency is set again (the bench's 471.552 was restored through the API).

**The scan is not on this rack yet** (`/features/scan` false, `GET /api/v1/scan` answers
`unsupported`): a real one stops the carrier, and nothing of it has run on the VisionCB bench.
What exists and the plan:

- The M7's rack loop already carries a scan (`osrf_app_audio_link::radio_command`,
  `RadioCommand::Scan(true)` on `RackLink::radio`): between frames it stops transmitting, puts
  the Si4463 in receive on each frequency of `RackLink::scan` (up to
  `osrf_ui::MAX_SCAN_CHANNELS` = 144), reads `GET_MODEM_STATUS.CURR_RSSI` three times after a
  400 us settle (`Si446xStreamPhy::rssi_inst`), publishes one pass, and on `Scan(false)` returns
  to `RackLink::channel_khz`. The pack and Teensy rack builds use it; the VisionCB M7 has no
  sender for it.
- To add: a wire request `Scan { carrier, lo_khz, step_khz, n }` (sequenced, so the M4 gets the
  M7's answer), the M7's control core setting the frequencies and sending `Scan(true)`, then
  `Scan(false)` after one published pass or a 2 s timeout, the results back in the state
  packet (144 x i16 = 288 B; the packet has room: `STATE_BYTES` < 1024), and the M4 answering
  `GET /api/v1/scan?carrier=c` with `{lo_khz, step_khz, dbm: [...]}` once the pass is in.
  Operator-started only, display only (no ranking or pick).
- To check on the bench before `/features/scan` turns on: audio stops for the sweep (139
  frequencies at 1 MHz steps, each a retune, a 400 us settle and three reads: an estimate of
  0.2 s a pass, unmeasured) and resumes on the exact prior frequency and mode, including when the
  sweep is cut short; a pack on the carrier recovers without a reset; the TX path after
  `rssi_inst` (the PHY re-enters TX on the next step) keeps the stream's timing.

## 8. Hardware test plan

**Before any of it:** the bench is Jacob's (an overnight soak is running on the rack and
pack USB ports as this is written): take it only through the Agent status file. Record the
images (SHA256, CRC32) and a baseline of the audio counters without the change: ADC
overruns, FlexIO SHIFTERR / TX underruns, eDMA errors, pack lost and concealed blocks, over
at least 30 minutes. Nothing transmits below 470 MHz; the bench frequency stays 471.552 MHz
unless a test retunes on purpose to another planned channel.

**Transport and determinism**

| ID | Test | Pass |
|---|---|---|
| T1 | Boot the image with the M4 network build: M4 `ready=1`, panel connected, audio counters | Same as baseline; panel unchanged |
| T2 | MDIO: KSZ9031 PHY ID; link at 100 Mb/s full duplex to a laptop on a direct cable; 1,000 pings | ID matches the data sheet; 0 loss |
| T3 | Network load while streaming, 30 min each: (a) link up, idle; (b) `ping -f`; (c) a GET `/api/v1/state` loop; (d) 4 WebSocket clients with meters at 30 Hz; (e) a UDP / broadcast flood at line rate | Every audio counter equals the baseline (zero ADC overruns, zero SHIFTERR, pack lost blocks within baseline); the M4 loop's longest pass bounded and logged; the panel stays responsive |
| T4 | Unplug / replug Ethernet, reboot the laptop, change IP | Audio unaffected; the API returns |

**Function and the fan-out acceptance test (R-1, C14).** Clients: two browsers on the web
UI (A, B), one scripted WebSocket client (W, logging every message with a timestamp), the
Pico panel (P), and the pack's screen and audio.

| ID | Action | Pass |
|---|---|---|
| F1 | P: change mix 1's level and mute | A, B, W each get one `changed` (`by` 0) with the new values; GET shows them; the pack hears it |
| F2 | A: change mix 2's level | A gets its own `changed` and an `ok` result; B and W get the `changed` (`by` = A); P shows the new level; the pack hears it |
| F3 | B: rename mix 1 | P and the pack's screen show the name (next labels window); A, W get `changed` |
| F4 | A: retune with confirm to another planned channel ≥ 470 MHz | P shows the frequency; the pack follows; A, B, W get `freq_khz`; A's result arrives after the hold |
| F5 | A: drag a fader while P turns the same level | A, B, W, P and GET all end on the same value, and it is what the pack plays; A gets no error toasts (`superseded` / `ok`) |
| F6 | P: open the level editor (draft), then B changes that mix | The Pico shows B's applied value after its draft is cancelled or committed per D68/D72; nothing diverges |
| F7 | A: write a refused value (frequency below the floor; a send at -6 dB) | A gets the error; nothing changes on B, W or P |
| F8 | A: change the layout (confirm) while P shows the mixes list | P's list and every client match the M7's layout; a stale second request from B is refused `rev_mismatch` |
| F9 | Unplug the Pico, make changes from A, replug | P shows the current applied state |
| F10 | Power-cycle the rack after F1-F4 | The applied settings come back (the M7's store) and every client shows them after reconnecting |
| F11 | 6 h soak: W subscribed with meters at 30 Hz, A idle, periodic sets from a script | Audio counters equal the baseline; no stuck requests (every request answered) |

The host versions of F1, F2, F5, F7 and F8 run today (§9); on the rack F1-F11 are owed.

## 9. What exists now (host only)

| Piece | Where | Verified by |
|---|---|---|
| Applied-state sync: snapshot, projection, plan, coalescing outbox, pending/settle, fan-out to clients; `SimRack`, a host stand-in for the M7's checks (approximated) | `core/control/src/rack_sync.rs` | `cargo test -p osrf-control` (14 tests in `rack_sync`) [host] |
| Error codes `unsupported` (501), `not_applied` (409) | `core/control/src/apply.rs` | same |
| Wire adapter: state packet -> snapshot, request -> panel command / layout request | `profiles/common/rack_control_api.rs` | `profiles/rt1176_audio_app/ipc/tests/control_api_fanout.rs` (3 tests through the real byte codec) [host] |
| M4 scaffold behind the non-default `http-api` feature: sync fed by the M7 packets, forwarding into the panel's queues; no transport | `profiles/rt1176_rack_m4` | builds for thumbv7em [measured]; never run |
| Mock `--rack-sim` and the fan-out check | `tools/control_mock`, `check_fanout.py` | 28 checks [host] |
| Ethernet on the M4 (stage B): ENET_1G driver, KSZ9031 init, smoltcp DHCP/ICMP, status to the M7 | `profiles/rt1176_rack_m4/src/net`, `profiles/rt1176_rack_app/src/enet_prep.rs`, `osrf-rt1176-ipc` `net` | T2, T3 on the bench, §7.1 [measured] |
| The server (stage C): HTTP heads, WebSocket frames, streamed documents, routes, fan-out, caps, `/config/network` | `core/control/src/{http,stream,rack_server}.rs`, `profiles/rt1176_rack_m4/src/net/tcp.rs`, `main.rs` `http` | `cargo test -p osrf-control` (`rack_server::tests`, `stream`, `http`) [host]; §7.2 [measured, partly] |
| Wire v2: sequenced requests, the M7's answers and checks, meter codes | `profiles/common/rack_control_wire.rs`, `rack_control_api.rs`, `rt1176_rack_app/src/control_core.rs` | `ipc/tests/control_wire_v2.rs` [host] |

## 10. Radio and control boundaries

- Rack control over wired Ethernet (and later USB) only: no Wi-Fi access point, no Bluetooth,
  no 2.4 GHz control link anywhere (D13).
- Packs stay off the network. What reaches them goes only through the existing in-band
  fields: names and mix ids in the labels block, a retune as the keyed in-band announcement.
  This API adds no new over-the-air field.
- Frequencies, layouts and link modes are the operator's picks; the API validates and
  refuses, never picks, suggests, ranks or filters (C13). The
  channel-plan advice stays in the API for clients, not on the rack's panel (as today).
- A phone using the web UI talks to the rack over IP, not to a pack; nothing here touches packs.

## 11. Decisions (Jacob, 2026-10-23)

| # | Question | Decision |
|---|---|---|
| Q1 | Ethernet on J400 driven by the M4 first, USB-NCM later? | Yes |
| Q2 | MAC and bring-up speed | ENET_1G at 100 Mb/s |
| Q3 | Mainboard PHY | DP83825I over RMII, 10/100 (OpenStageRF-Hardware 6f3953d); D47's KSZ9031/RGMII is the VisionCB bench only. The MAC driver, stack and server carry over; the PHY init and the RMII/RGMII mode do not |
| Q4 | Owner of settings the rack does not apply yet | The M7's keyed store, published in the state packet |
| Q5 | Non-route send matrices until summing exists | Refuse (as built) |
| Q6 | Link modes | The API uses the rack's menu (HQ / Max included) |
| Q7 | Request semantics | As built |
| Q8 | Wire v2 with a request sequence number and per-request results | Yes |
| Q9 | M4 runs the API and network from its OCRAM slice; code cache after T3 | Yes |
| Q10 | Meters | A dBFS meter field in wire v2 from the M7 (the M7 already measures the peaks it sends the panel), as long as it stays deterministic |
| Q11 | Addressing | **DHCP by default** (the bench rack appears on Jacob's 192.168.0.x LAN); a static address is a network setting (owned by the M7's store, Q4); auth off (C10) |
| - | Payload format | JSON for every request, response and WebSocket message; the spec's compact binary meter frames on the WebSocket as an option for the 30 Hz meter stream |

## 12. Not verified

Stage B (§7.1) ran on hardware: pin mux, clocks, PHY address/ID, link, DHCP, ICMP and the
audio counters under ping load. Still not verified: that OCOTP words 16/17 are the unique ID
(taken from memory of NXP's SDK, not checked against the fuse map; the MAC was the same on
both boots, which says nothing about uniqueness between boards), the static-address path (`OSRF_RACK_NET_STATIC`, never built for
the bench), link loss and recovery, TCP socket memory, DMA contention under heavier traffic,
the Pico's handling of network-originated changes, end-to-end latency, persistence of
API-originated changes. `SimRack` approximates the M7's checks; it is not the M7's code, and
it applies a retune at once where the rack holds the old frequency first.
