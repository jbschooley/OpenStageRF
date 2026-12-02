# Rack control API (v1, draft)

The rack (half-rack IEM transmitter, i.MX RT1176 class CPU, D40/D57) is controlled over
Ethernet (10/100, a DP83825I PHY over RMII on the mainboard; D13) by one API. Its own web page, a phone used for a personal mix, a
desktop app and third-party controllers are all clients of it; the front panel is one
more (§3.10 of `PLATFORM_PLAN.md`). This document is the contract: what the state looks
like, how a client reads and changes it, and how live meters reach it.

Status: **draft, 2026-10-13.** Implemented by the core crate (`core/control`, no_std, also
builds for `thumbv7em-none-eabihf`) and the host mock (`tools/control_mock`); checked on the
host by the crate's unit tests and `tools/control_mock/check.py` (see
`docs/control/README.md`). Nothing of it runs on rack hardware yet. Tags used below:
**verified** = checked against a source or a test named next to it; **unverified** = a
design figure or assumption not yet tested; **proposed** = a choice awaiting Jacob.

Decision IDs in this file are `C1`, `C2`, ... (control), so they do not collide with the
`D`/`R` numbers of `PLATFORM_PLAN.md`.

## 0. Summary of decisions

| ID | Decision | Why |
|----|----------|-----|
| C1 | **One address space for every value.** Each setting and status value has a path, e.g. `/mixes/0/master/gain_db`. REST URLs, WebSocket messages and OSC addresses all use the same paths | One table to implement, document and test; a third-party controller and the web page cannot drift apart |
| C2 | **Counts are data, not code.** The state carries `limits`; carriers, mixes per carrier, input channels and packs are arrays whose length the client reads. Launch = 2 carriers x 2 stereo mixes; more mixes per carrier is the same model with a longer `layout` | Launch config plus the experimental denser carriers (memory: mixes per carrier, D41, D57) without a schema change |
| C3 | **Radio settings live on the carrier, not the mix.** Frequency, RF power, link mode, layout and key are per carrier because the mixes on a carrier share them (D2/D11). A mix is placed on a carrier position; the mix page shows its carrier's settings | It is what the air format does; per-mix frequency would be a lie the firmware cannot honour |
| C4 | **Personal mixes are a send matrix** (back in v1, Jacob 2026-10-13). Per mix: per input `gain_db`/`pan`/`mute`, then a `master`. Inputs carry `trim_db` (router trim, ±12 dB, §3.9) and, when the module has one, analog `gain_db`. Picking one source for a mix is a UI shortcut over the matrix (that send to 0 dB, the rest off), not a separate model | Matches §3.9's trim model and what band members expect from a personal monitor mixer. The rack firmware's summing engine is not built yet (§1.8) |
| C5 | **Fixed input addressing per slot.** Input id = `slot * limits.inputs_per_slot + channel` (32 per slot), so swapping the module in slot A never renumbers slot B, and an OSC controller's addresses stay put | §3.9 numbers channels slot by slot; fixed bases keep that order and make ids stable |
| C6 | **Config vs status.** Config paths are read-write, persisted, and every accepted change bumps a revision `rev` and is broadcast as `changed`. Status paths (lock, RSSI, battery, CPU) are read-only, never bump `rev`, and travel in `status` messages at ~2 Hz | Clients can detect a missed config change by a gap in `rev`; fast-moving status does not churn it |
| C7 | **Disruptive changes need `confirm`.** Changing a carrier's frequency, layout, mix assignment or link mode, the clock source, the network settings, or starting a firmware update interrupts audio; the request must carry `confirm: true` or it is refused with `needs_confirm` | A phone fader must never take a band off air by accident |
| C8 | **Meters are a compact binary WebSocket frame** at up to 30 Hz: 2 bytes per channel (peak, RMS in 0.5 dB steps) for every input and mix channel. 138 bytes at the maximum of 64 meter channels | ~6 KB/s per client including TCP/IP, negligible on 10/100 (§5) |
| C9 | **OSC on UDP** mirrors the path space under `/osrf`, with a normalized variant `/osrf/n/...` for 0..1 faders, and `/osrf/subscribe` renewals like the X32's `/xremote` | Lets TouchOSC, Open Stage Control, Companion, QLab drive the rack; see §7 for Mixing Station |
| C10 | **No auth by default on the venue network; optional admin password; optional per-mix PIN; OSC read-only by default** (`/system/osc/write` = false until enabled) (Jacob 2026-10-13, verified). **A set password locks the whole API, reads included** (Jacob 2026-10-26): only `GET /api/v1/info` (with `auth`), `POST /api/v1/login`/`logout` and the web UI's files stay open; the web UI stays logged in with a session cookie, apps keep the password in their device config | Same default as consoles' own remote apps and Mixing Station's API; a per-mix PIN covers "the drummer can only touch his mix" |
| C11 | **Scenes store mix content only** (sends, masters, mix and input names, trims). RF, clock and network are "system" settings and live in the full config export, never in a scene | Recalling a scene between songs must not retune a carrier |
| C12 | **Values are clamped and quantized, types are not coerced.** A gain of +40 dB is stored as the maximum and the notification says what was stored; a string where a number belongs is an error | Faders overshoot; type errors are bugs |
| C13 | **Channels come from host-generated tables; the operator picks per carrier; warnings never refuse.** A channel is one centre frequency for one radio's carrier; each carrier picks its own group and channel (`/carriers/{c}/group`, `/channel`) or takes a hand-entered `freq_khz`. The same channel on both radios, and two channels from different groups that fail the precomputed compatibility check, are allowed with a warning (`/carriers/{c}/warnings`); a hand-entered frequency warns `not_in_table`. Nothing transmits below 470.000 MHz, edges included (refused). No automatic choice (Jacob 2026-10-14/15, verified) | The rack runs no coordination maths (`docs/rf/channel_plan.md` §0, §7) |
| C15 | **Air settings are staged, then applied** (2026-10-24, `docs/ui/RADIO_CODEC_UI.md` §4.1, Jacob's flow): a carrier's link mode, its mixes in slot order with their widths, its Deactivated list, its frequency or Group/Ch pick and its on/off are edited under `/air/carriers/{c}/...` (one draft for every client, held by the API server) and put on air together by the `apply` action (`discard`, `undo`); the show lock `/air/lock` (on at boot) refuses edits and `apply`. Names, routes, levels and mutes stay live. An edit is checked as an applied value is (fit, 470 MHz floor, a pick with its group) and refused if it does not fit, never re-packed | One Apply summary for every change that interrupts audio; nothing moves or retunes by itself, Apply is explicit |
| C16 | **What a rack offers is data** (`/features`, 2026-10-24): radios detected, pairing, pack status, scan, presets, cue, RF power, carrier on/off, mix meters. Clients show and hide from it, never from a product name; a second radio appears in every client when the rack detects it | The IEM rack, the mic receiver and the WMAS product share one API with different hardware |
| C14 | **On a rack whose audio core applies settings itself, the API's state is the applied state** (Jacob 2026-10-23: any change from the Pico panel or any HTTP client reaches every other client, the panel included). A write is a request, validated with the rules above, sent through the same queues and checks as the panel's commands; nothing a client reads changes until the rack publishes; every published change goes to every client as `changed` (sender included) and to the panel; each request settles once (`ok`, an error, `not_applied` at its deadline, or `superseded` by the same client's later request for the same paths). Paths the rack does not apply answer `unsupported` (501). Refines C6: `rev` bumps only on applied changes | One source of truth (the M7's `RackLink`), no view ahead of what plays; `osrf_control::rack_sync`, `VISIONCB_HTTP_API.md` |

### Decision log

| Date | Who | What |
|---|---|---|
| 2026-10-13 | Jacob (verified, relayed by the main session) | C10 decided: auth off by default, optional admin password, optional per-mix PIN, OSC read-only by default |
| 2026-10-13 | Jacob | Mixing Station: X32/XAir emulation rejected; contact the developer for native support once there is a working product; our own OSC + templates in the meantime (§7.1) |
| 2026-10-13 | Jacob | Mix engine not in scope now: C4 v1 briefly became a source selection per mix (commit 257d6910) |
| 2026-10-13 | Jacob | Send matrix back in v1 ("the matrix seems like a good idea, put it back"): C4 is the matrix again; a quick "source" pick in the UI sets one send to 0 dB and the others off. The firmware summing engine is the next firmware step (§1.8) |
| 2026-10-13 | Jacob | Ethernet: the mainboard has a 10/100 DP83825I PHY over RMII; D47's gigabit KSZ9031 note in `PLATFORM_PLAN.md` is stale |
| 2026-10-15 | Jacob (relayed by the main session) | C13: host-generated channel tables, a pick per carrier, same channel and incompatible pairs allowed with warnings, nothing under 470.000 MHz including edges, the operator picks. The old `conflict` for carriers closer than `bandwidth_khz` is gone (spacing is advice) |
| 2026-10-16 | Jacob ("yes key rack wide") | One stream key for the rack, not one per carrier: `/carriers/{c}/key_fp` became `/system/key_fp`, `rekey` takes no carrier (an older client's `carrier` is ignored). Each carrier keeps its own salt (its transmitter id), so packs tell the carriers apart (§1.8.2) |
| 2026-10-23 | Jacob (relayed by the main session) | C14: any change from the Pico panel or any HTTP client is sent to all other clients, the panel included; the M7's applied state is the single source of truth. Design and host code: `VISIONCB_HTTP_API.md` |
| 2026-10-24 | Jacob (relayed by the main session) | One API for the rack UI, not the mock's separate `/api/v1/air`; where the rack UI demo's structure (ui-demo-follow, `tools/control_mock/src/air.rs`) is better, use it (§9 says what was taken from each). C15, C16; presets and the scan for real; pairing off; the second radio from detection; pack status kept as a capability that is off on the IEM rack |
| 2026-10-26 | Jacob | Per-radio and system RF switch, RF OFF indication: each radio keeps its own `/carriers/{c}/rf_on` (staged, then `apply`, C15) and the rack acts on it; a system switch `/system/rf_on` over every installed radio takes effect at once (needs `confirm`, the password when one is set, refused under `/air/lock`); a radio transmits only while both are on, and the system switch off keeps each radio's own. The front panel turns the system switch by holding X for 5 s (gated only by the panel's own show lock); RF OFF is shown big and red (the panel: over a radio's column, or a banner over the screen; the web UI: the radio card and a banner) |
| 2026-10-26 | Jacob | A set password locks the whole API, reads included; info stays open for discovery; apps store the password in their device config; the web UI stays logged in with a cookie, no HTTPS yet |

## 1. Data model

The whole state is one JSON document (`GET /api/v1/state`). Below, each field is
`name: type` with its unit and range; **rw** marks config, **ro** status. Arrays are
0-indexed in the API (the UI shows 1-based numbers).

### 1.1 Document shape

```jsonc
{
  "rev": 42,                       // config revision, ro (C6)
  "topo": 3,                       // topology revision: bumps when a module/radio appears or leaves, ro
  "limits":   { ... },             // §1.2, ro
  "system":   { ... },             // §1.3
  "clock":    { ... },             // §1.4
  "slots":    [ { ... }, ... ],    // §1.5, length = limits.slots
  "inputs":   [ { ... }, ... ],    // §1.6, present channels only, ascending id
  "carriers": [ { ... }, ... ],    // §1.7, length = limits.carriers
  "mixes":    [ { ... }, ... ],    // §1.8, length = limits.mixes
  "packs":    [ { ... }, ... ],    // §1.9, known packs
  "scenes":   [ { "id": 0, "name": "Opener" }, ... ],  // §1.10
  "features": { ... },             // §1.11, ro
  "air":      { ... },             // §1.12: the staged air settings and the show lock
  "presets":  [ { ... }, ... ]     // §1.13
}
```

### 1.2 `limits` (ro)

| Field | Launch value | Meaning |
|---|---|---|
| `slots` | 2 | Rear module slots (CONTRACTS.md §4.1) |
| `inputs_per_slot` | 32 | Address space per slot: 2 lanes x TDM-16 (§3.9). Fixed base, C5 |
| `inputs` | 64 | Input id space = `slots * inputs_per_slot` |
| `carriers` | 2 | Radio slots; actual radios are `carriers[i].radio.present` (D41 autodetect) |
| `mixes` | 16 | Mix definitions; a mix is on air when a carrier position holds it |
| `mixes_per_carrier` | 8 | Upper bound of a `layout`'s length: the longest row of the layout table (`osrf_link_mode::layouts::MAX_MIXES`, `docs/link/layouts_any.md`; eight mono on the ~2 Mb/s carrier). Which rows a carrier may take is its link mode's and its radio's business (§1.7 `layout`) |
| `packs` | 16 | Known packs remembered |
| `scenes` | 16 | Scene store slots |
| `name_len` | 16 | Max bytes (UTF-8) in any name but a mix's |
| `mix_name_len` | 8 | Max characters in a mix's name: the mix-name rule (§2.2), what the packs show |
| `link_modes` | `["standard","low_latency","direct","range","clear"]` (+ `"high_quality","max_quality"` on a rack built with `hq-menu`) | The rack's menu, `osrf_control::LINK_MODES` = `osrf_link_mode::MENU` (Jacob 2026-10-23, `VISIONCB_HTTP_API.md` Q6; `ALL` before); first = default |
| `processing` | `{"eq":false,"comp":false,"limiter":false,"reverb":false}` | Per-mix processing the firmware implements. All false in v1; the paths in §1.8 are reserved |

### 1.3 `system`

| Path | Type | rw | Notes |
|---|---|---|---|
| `/system/name` | string | rw | Unit name shown in discovery, e.g. "IEM Rack L". On the VisionCB rack: 1 to 16 printable ASCII characters, set with `PUT /api/v1/config/system`; it gives `/system/network/hostname` |
| `/system/model` | string | ro | e.g. "IEM 4" (product naming D10 open) |
| `/system/serial` | string | ro | |
| `/system/rf_on` | bool | rw, disruptive | The system RF switch (2026-10-26): false = no radio transmits, whatever its own `/carriers/{c}/rf_on`; each radio keeps its own switch, so turning this back on restores exactly what was on (`/carriers/{c}/state` reads `off` meanwhile). At once, not staged (like a transmitter's front-panel RF hold); needs `confirm` (C7) and is refused `locked` while `/air/lock` is on; the front panel turns it by holding X for 5 s. Not stored (on at every boot, as the radios' own switches); not in a show file (`GET /api/v1/config`) |
| `/system/key_fp` | string | ro | Fingerprint of the rack's stream key (§4.3a): one key for every carrier, each carrier salting it with its own transmitter id. Rotated by the `rekey` action. (Until 2026-10-16 each carrier had a `key_fp`.) |
| `/system/firmware/version` | string | ro | Semver of the rack image |
| `/system/firmware/build` | string | ro | Git describe |
| `/system/firmware/update` | enum `idle`/`staged`/`applying`/`failed` | ro | D39 update flow; `staged` = an image is uploaded and verified, not applied |
| `/system/firmware/staged_version` | string or null | ro | |
| `/system/network/dhcp` | bool | rw, disruptive | |
| `/system/network/ip` | string `a.b.c.d` | rw, disruptive | Static address (used when `dhcp` false); status copy in `ip_now` |
| `/system/network/netmask` | string | rw, disruptive | |
| `/system/network/gateway` | string | rw, disruptive | |
| `/system/network/dns` | string `a.b.c.d` | rw, disruptive | A static address's name server (`0.0.0.0` none); with DHCP the lease's is in `/config/network` |
| `/system/network/enabled` | bool | rw, disruptive | false = networking off (the front panel turns it back on) |
| `/system/network/hostname` | string | ro | From `/system/name`: lower case letters, digits and `-` (`osrf_control::settings::hostname`); the DHCP host name (option 12) and, later, the mDNS name |
| `/system/network/ip_now` | string | ro | Address in use |
| `/system/network/mac` | string | ro | |
| `/system/network/link` | enum `down`/`10h`/`10f`/`100h`/`100f` | ro | 10/100 DP83825I PHY (RMII) on the mainboard |
| `/system/osc/enabled` | bool | rw | C9 |
| `/system/osc/port` | int 1024..65535 | rw | Default 10030 (**proposed**, unregistered) |
| `/system/osc/write` | bool | rw | false (the default, C10) = OSC is read/subscribe only |
| `/system/auth/enabled` | bool | ro | C10: an admin password is set; every request needs it, reads included, except `GET /api/v1/info`, `POST /api/v1/login`/`logout` and the web UI's files. REST: `Authorization: Bearer <password>` or Basic, or the web UI's session cookie (`POST /api/v1/login`; its writes only from the rack's own page: an `Origin` that is not the rack's `Host` is refused). WebSocket: `{"op":"auth","value":"<password>"}` before anything else, or the cookie or the password on its upgrade; until then nothing but `hello` goes out, other messages are refused, and the socket is closed after 5 s. A wrong password holds that address off for 1 s; a new password ends every session and WebSocket login. Set or cleared with `PUT /api/v1/config/auth` (the current password needed when one is set; the front panel needs none). A per-mix PIN (`/mixes/{m}/pin`) is still planned |
| `/system/panel/brightness` | int 5..100 | rw | Front panel backlight, percent |
| `/system/panel/timeout_s` | int 0..3600 | rw | Seconds without a touch before the panel dims; 0 never |
| `/system/panel/lock` | bool | rw | Settings changes on the front panel refused while true |
| `/system/uptime_s` | int | ro | |
| `/system/cpu_pct` | int 0..100 | ro | Load of the M7 (D57 budget) |
| `/system/temp_c` | number | ro | Die temperature |

### 1.4 `clock` (§3.9, D12, D61)

| Path | Type | rw | Notes |
|---|---|---|---|
| `/clock/source` | enum `internal`, `slot0`, `slot1` | rw, disruptive | `internal` = the rack's audio PLL steered to the radio bit clock (D61). `slotN` = the module in slot N is the master |
| `/clock/reference` | enum `auto`, `clk_rec`, `fclk` | rw, disruptive | What the MCLK generator locks to when a slot is the source (CONTRACTS.md §4: CLK_REC, or FCLK for a module without CLK_REC). `auto` = CLK_REC if the module declares it |
| `/clock/sample_rate` | int | ro | 48000 (only rate in v1) |
| `/clock/state` | enum `locked`, `acquiring`, `unlocked`, `holdover` | ro | Generator lock (MCLK_LOCK pin / DPLL status over I2C) |
| `/clock/trim_ppm` | number | ro | With a slot as source: the radio symbol-rate trim following it (D61); internal: 0 |
| `/clock/slot_hz` | [number or null] per slot | ro | CLK_REC frequency each slot measures (QTimer2, CONTRACTS.md §4.1); null = no clock |

### 1.5 `slots[s]` (ro, CONTRACTS.md §4, D18, D39)

```jsonc
{ "id": 0, "label": "A", "present": true, "state": "ok",   // ok | empty | incompatible | resetting | error
  "module": { "type_id": 1, "type": "analog_in_2", "name": "Analog In 2", "vendor": "OpenStageRF",
              "hw_rev": "B", "fw_version": null,           // null: no processor on the module
              "contract": 1, "min_contract": 1,            // D18 interface versions
              "serial": "A1B2C3", "channels_in": 2, "channels_out": 0,
              "lanes_in": 1, "lanes_out": 0, "clock_master": false, "has_clk_rec": false },
  "lock": null }                                           // null: no lock concept (analog); true/false: LOCK line
```

The ID EEPROM layout (24AA02 at 0x50, D39) is not fixed yet; these fields are what it must
yield. **unverified**: field set to be reconciled with the EEPROM format when it is written.

### 1.6 `inputs[]`

One entry per channel of a present module, id = `slot * inputs_per_slot + channel` (C5).

| Path | Type | rw | Notes |
|---|---|---|---|
| `/inputs/{i}/slot`, `/channel` | int | ro | |
| `/inputs/{i}/name` | string | rw | Defaults "A1", "A2", ... |
| `/inputs/{i}/trim_db` | number -12..+12, step 0.1 | rw | Digital trim in the router (§3.9) |
| `/inputs/{i}/gain_db` | number or null | rw | Analog gain in the module's ADC (ADC5120: 0..+42 dB); null when the module has none; range in `gain_range` |
| `/inputs/{i}/gain_range` | [min, max] or null | ro | |
| `/inputs/{i}/stereo` | bool | rw | Only on even ids: pairs input i with i+1. One send then drives both; pan becomes balance. The odd partner's sends are ignored while linked |
| `/inputs/{i}/active` | bool | ro | false when its slot is unlocked or off-clock (router treats it as silence, §3.9) |

### 1.7 `carriers[c]` (C3)

| Path | Type | rw | Notes |
|---|---|---|---|
| `/carriers/{c}/radio` | object | ro | `{present, type: "si4463"\|"efr32fg23", fw_version, band_khz: [min,max], max_stereo: 2, experimental: false}`; `max_stereo` = stereo mixes this radio carries in `standard` (mono counts half), reported only: the layout check uses the radio's block (`type` names the radio profile: `si4463` the ~1 Mb/s 38-byte block, `efr32fg23` the PROVISIONAL ~2 Mb/s 79-byte block) |
| `/carriers/{c}/rf_on` | bool | rw | Transmitter on. Off = carrier silent (an "RF mute"), not disruptive. Edited as `/air/carriers/{c}/rf_on` and put on air by `apply` (C15). On the VisionCB rack (2026-10-26) the Si4463 holds READY (no carrier) while it or `/system/rf_on` is off; the stream and its counters run on, so turning back on needs no re-key. Not stored (on at every boot) |
| `/carriers/{c}/freq_khz` | int | rw, disruptive | Within `radio.band_khz`, and the whole carrier (centre − `bandwidth_khz`/2) at or above 470.000 MHz (`range` otherwise, C13). Written by hand it clears the channel pick, unless it is the picked channel's frequency. Two carriers close together are **not** refused: see `warnings` |
| `/carriers/{c}/bandwidth_khz` | int | ro | Declared bandwidth, 1300 for the `dual_gapless` carrier (`core/link_mode::CARRIER_KHZ`) |
| `/carriers/{c}/region` | enum of the regions with tables (`us_part15`) | rw | Which tables apply; `range` when the radio has no table there. Changing it clears the pick |
| `/carriers/{c}/profile` | string or null | ro | The radio's channel-plan profile (`si4463_dual_gapless` for the Si4463 dual carrier); null = no table |
| `/carriers/{c}/group` | string or null | rw, disruptive | The picked group (`G1`, `G2`, ... spread over the band, `C1`, `C2`, ... compact; §2.5). Set it together with `channel` in one patch; a group alone is accepted only when the current frequency is one of its channels (else the commit fails `conflict`). null clears the pick and keeps the frequency |
| `/carriers/{c}/channel` | int or null | rw, disruptive | 0-based channel in `group` (the UI shows `ch1`, `ch2`); sets `freq_khz` from the table. `conflict` without a group, `range` past the group's end. null clears the pick |
| `/carriers/{c}/channel_label` | string or null | ro | `"G1 ch1"`; null for a hand-entered frequency |
| `/carriers/{c}/warnings` | array | ro | Advice from the precomputed tables, C13: `{"code":"same_channel","carrier":1}`, `{"code":"incompatible","carrier":1,"margin_khz":-300}`, `{"code":"not_in_table"}` (entered by hand), `{"code":"unchecked","carrier":1}` (one of the pair is not a table channel), `{"code":"other_table","carrier":1}`, `{"code":"no_table"}`. Every change of any carrier's frequency or pick re-sends every carrier's `warnings` |
| `/carriers/{c}/tx_power_mw` | enum 1, 10, 25, 50, 100 | rw | **unverified** limits: 50 mW EIRP up to 1 MHz WMAS / 100 mW above (15.236), 250 mW licensed (74.861); the offered list will come from the certification, not from here |
| `/carriers/{c}/link_mode` | enum of `limits.link_modes` | rw, disruptive | Per carrier (D6, `core/link_mode`); `latency_us` follows |
| `/carriers/{c}/latency_us` | int | ro | `LinkMode::latency_us()` — a design figure, **unverified** end to end |
| `/carriers/{c}/layout` | array of `"stereo"`/`"mono"` | rw, disruptive | Positions on the carrier, in order: position *p* is the packs' mix *p*, so `["stereo","mono"]` and `["mono","stereo"]` are different layouts. Launch default `["stereo","stereo"]`. Must be a row of the layout table (`docs/link/layouts_any.md`) that the carrier's link mode has a link profile for (`osrf_link_mode::profiles::find`; the beacon names it, a pack mutes on anything else; else `conflict` "no link profile for this layout in this link mode"), and its plan and the in-band control bit must fit the block of the carrier's radio (`LinkMode::fits_profile` for `radio.type`'s radio profile, `osrf_link_mode::layouts::valid`; else `conflict` "layout does not fit this radio in this link mode"). At 1 Mb/s: any order of up to four mono mixes, of one stereo and up to two mono mixes, or two stereo (not `low_latency`'s four mono); at ~2 Mb/s up to 8 slot units (a stereo mix 2, a mono 1), 9 in `range`. The API never picks or suggests a layout; it only refuses one that cannot go on air |
| `/carriers/{c}/mixes` | array of mix id or null | rw, disruptive | Same length as `layout`; which mix rides each position. A mix appears on at most one position of one carrier |
| `/carriers/{c}/state` | enum `off`, `on_air`, `no_radio`, `fault` | ro | `off` while its `rf_on` or `/system/rf_on` is off |
| `/carriers/{c}/wmas_ok` | bool | ro | `meets_wmas_floor(layout)` (D11) |

### 1.8 `mixes[m]` (C4)

| Path | Type | rw | Notes |
|---|---|---|---|
| `/mixes/{m}/id` | int | ro | The mix's id, `m`: the key `/carriers/{c}/mixes` and scenes use. It never changes when the mix moves, renames or changes width; on air it is `m + 1` (§1.8.1) |
| `/mixes/{m}/name` | string | rw | "Vocals", "Drums". The name the packs show: the mix-name rule (§2.2), sent in the carrier's labels block (§1.8.1). Default "Mix 1".."Mix 16" |
| `/mixes/{m}/color` | int 0..7 | rw | UI palette index |
| `/mixes/{m}/carrier` | int or null | ro | Derived from `carriers[*].mixes` |
| `/mixes/{m}/position` | int or null | ro | Position on that carrier |
| `/mixes/{m}/width` | `"stereo"`/`"mono"` or null | ro | From the carrier's layout |
| `/mixes/{m}/route` | `[left, right]` input ids (null for none), or null | rw | The routing matrix's view of the sends (Jacob 2026-10-16: the matrix routes, levels are on the mix): `[a, a]` one input (centred, both sides), `[a, b]` two at 0 dB hard left and right (a mono mix plays them summed), `[null, null]` none; `null` when the sends are a matrix no route describes. Writing it sets the sends; a route with one side null plays its input on both sides. This is what a rack applies (its route is two input channels) |
| `/mixes/{m}/linked` | bool | rw | How a client picks a stereo mix's inputs: linked, a pick of one input of a linked input pair (`/inputs/{i}/stereo`) takes the pair the right way round; unlinked, each side its own. Default true. Held by a rack's API server (not stored) |
| `/mixes/{m}/master/gain_db` | number -90..+10, step 0.1 | rw | -90 = off (-inf) |
| `/mixes/{m}/master/mute` | bool | rw | |
| `/mixes/{m}/sends/{i}/gain_db` | number -90..+10, step 0.1 | rw | Input i into this mix; -90 = off. Default -90 |
| `/mixes/{m}/sends/{i}/pan` | int -100..+100 | rw | L..R; ignored on a mono mix |
| `/mixes/{m}/sends/{i}/mute` | bool | rw | |
| `/mixes/{m}/eq/...`, `/comp/...`, `/limiter/...`, `/reverb_send_db` | — | reserved | Not in v1 (`limits.processing`); paths kept free |

#### 1.8.1 Mix names on air (2026-10-15, verified on the host)

Each carrier's labels block (labels format 3, `osrf_audio::control::Labels`) carries one name
per position of its layout, in position order: the name of the mix placed there, or no name
where the position holds `null` (the pack shows `Mix N`, N = position + 1).
`osrf_control::State::air_labels(c)` is that list. A name belongs to its mix, not to a
position: moving a mix takes its name along. Two carriers of up to `mixes_per_carrier`
positions each (8 per carrier once the ~2 Mb/s `[Mono; 8]` layout is in the table, 16 positions
in all) share the `limits.mixes` = 16 definitions, and each is placed at most once (`conflict`
otherwise), so at most eight positions carry a name; any further position goes out with no
name. On the rack, `RackCommand::Label` (one per position) renames a mix in the running pump from
the next labels window on (in band a window comes every 0.2-0.6 s); it is the hook the rack's
API task will send. No rack serves the API over a network yet; the Teensy rack takes this one
route as a line on its USB log port, `PUT /api/v1/state/mixes/{m}/name "Vocals"` (method, path
and JSON body on one line, `osrf_control::line`, checked and refused as here; the answer is a
`rack: control ...` log line) and names the position carrying mix `m` (`RackCommand::MixName`).
The profile's
`[audio] labels` (`configs/README.md`) are the boot names until the API sets others. Like the
rest of this API's state, names set over the API are not yet kept anywhere: the host mock holds
them in memory and the rack does not run the API yet (C6's "persisted" is still to build); a
reboot starts from `[audio] labels`. Tests: `core/control` `mix_names_follow_the_mix_name_rule`,
`air_labels_follow_the_placement`; `runtime/audio` `sim_labels::api_names_reach_the_packs_screen`
(API patch -> labels block -> a simulated pack's screen).

**Mix ids on air (labels format 4, 2026-10-16, verified on the host).** The labels block also
carries, per position, the id of the mix placed there: `/mixes/{m}/id` + 1 (1..63, 6 bits; 0
where the position holds `null`). `osrf_control::State::air_ids(c)` is that list. A pack keeps
the id of the mix its user picked, with the rack's key fingerprint (in flash on the Pico 2 pack),
and after a labels change or a relock plays the position that carries it, so reordering
`/carriers/{c}/mixes` or changing the layout keeps every pack on its mix. A mix moved to the
other carrier or removed is on none of the positions: its packs keep their position and show
"Mix moved or removed" until the user picks a mix (they never retune on their own). Until the next labels window (0.2-0.6 s in band) a pack hears whatever is at its old
position. On the rack, `RackCommand::MixId` (one per position) is the hook beside
`RackCommand::Label`; a reboot numbers the positions 1, 2, ... as `[audio] labels` lists them.
Tests: `core/control` `air_ids_follow_the_mix_not_the_position`; `runtime/audio`
`sim_labels::mix_ids::*` (reorder, layout change, mix gone, kept reference, old format).

#### 1.8.2 Moving a mix to the other carrier, "packs follow" (2026-10-16, host simulation only)

A mix moved to the other carrier by a plain `/carriers/{c}/mixes` change goes at once and its
packs stay where they are ("mix moved or removed", above). The `move_mix` action (§2.4) makes the
same placement change and, with `"follow": true` (the operator ticks "packs follow" in the Apply
summary; it is never on by default), tells the rack to announce it: the carrier the mix leaves
keeps it, and only there, for a hold time the rack keeps to itself (`FOLLOW_HOLD`, 4 s), and sends
`{mix id, new frequency, key fingerprint}` in band under the key's tag (`osrf_audio::control::
Announcement`, a 104-bit window every 1.2 s; beacon and labels unchanged). Then, in one block
period, the mix leaves that carrier (its id and name gone from the labels) and starts on the other
one. Packs whose user picked that mix (by id) store the frequency, play on, and when the old
carrier's labels no longer list the mix they put both radios on the new frequency, key, and play
the mix by its id there (muted until those labels arrive). Packs on other mixes ignore it; a pack
that missed it stays and shows the hint, and does not search for the mix. Nothing about the mix is
sent on the old carrier after the move. The target carrier is the
operator's pick; nothing here suggests or ranks one. Refused (`conflict`): a taken position, the
mix already on that carrier, a mix on no carrier; with `follow`, a carrier off air. Both carriers
run the rack's one key (`/system/key_fp`), each with its own salt. A pack keys to one transmitter
(key and salt) and is then held to it: when it loses its carrier and searches, it accepts only that
transmitter again, never the rack's other carrier by itself. A following pack is released to the
other carrier's salt only by the verified announcement; the user's own pick (another channel from
the pack menu, a new pairing) releases it too. The announcement is its own in-band payload on the
control bit, not a beacon field (Jacob 2026-10-16).

Status: the API action, the rack pump (`TxPump::schedule_mix_move`), the pack (`RxAudio` events
`MixLeaving` / `MixLeft`, `osrf_audio::follow::Tuner`) and a host simulation of a two-carrier rack
with packs (`runtime/audio` `sim_follow`) exist. No two-carrier rack image runs it yet (the Teensy
rack is one carrier), and nothing has run on a radio. In the simulation a following pack plays the
mix again ~0.29 s after the rack moves it (two stereo mixes per carrier; the new carrier's labels
interval sets most of it: 0.2 s here; six to eight mixes have a 0.6 s interval, not simulated). A change of
`/carriers/{c}/freq_khz` is the whole-carrier follow of the same design (`RackCommand::Retune`
on the rack image: hold, announce `{new frequency, key fingerprint}`, retune; packs move once the
old carrier is gone, ~0.07 s of audio in the simulation); the rack's API task that would turn the
PATCH into that command is not built.

`sends` in the document is an array indexed by input id over the whole id space
(`limits.inputs` entries), so an entry exists even for an empty slot and survives a module
swap. Signal flow per mix: input -> trim -> send gain/pan/mute -> sum -> master -> codec.
Mix maths scales with active channels: 64 inputs x16mixes x2MAC x48kHz
is98M MAC/s as a conservative sixteen-stereo arithmetic bound; an admitted
radio layout can be smaller. CPU cost is **unverified** against the D57 M7 budget;
the storage/API limit does not establish audio processing capacity.

**Firmware status (2026-10-13):** the rack firmware's summing engine is not built yet. Today
each mix routes one channel or pair (`core/ui::rack::RackView.routes`); a per-mix master
gain stage is being added on a separate firmware branch; matrix summing in firmware is the
next firmware step. Until then only the mock implements the matrix.

A "quick source" in the UI is a shortcut, not part of the model: one PATCH that sets the
chosen input's (or linked pair's) send to 0 dB, centred and unmuted, and every other send of
that mix to -90.

### 1.9 `packs[]`

Packs are known by id (hex of the pack's unique id). Telemetry needs the return slot
(§3.10, step H), which the narrowband receive-only pack does not have yet: those fields
are null until it exists.

| Path | Type | rw | Notes |
|---|---|---|---|
| `/packs/{id}/name` | string | rw | Performer name |
| `/packs/{id}/mix` | int or null | rw | The mix this pack is paired to (sets what it is keyed for) |
| `/packs/{id}/listen` | enum `stereo`,`left`,`right`,`sum` | rw | Pack-side preference (`core/link_mode::Listen`); sent over the air when supported, **unverified** (no downlink pack config path exists yet) |
| `/packs/{id}/online` | bool | ro | |
| `/packs/{id}/rssi_dbm` | [number or null, number or null] | ro | Per diversity branch |
| `/packs/{id}/quality_pct` | int or null | ro | Blocks received clean, last second |
| `/packs/{id}/battery_pct` | int or null | ro | |
| `/packs/{id}/fw_version` | string or null | ro | |

### 1.10 Scenes (C11)

`scenes` lists stored scenes `{id, name}`. A scene holds every `/mixes/*` rw path except
carrier placement, plus `/inputs/*/name`, `trim_db`, `stereo`. Store, recall, rename and
delete are actions (§2.4). Recall is one atomic change with one `rev`.

### 1.11 `features` (ro, C16)

| Path | Type | Notes |
|---|---|---|
| `/features/radios` | int | Radios detected (carriers with a `radio`): a client shows one radio box per detected radio |
| `/features/pairing` | bool | IR pairing (`pair`). Off on the VisionCB rack |
| `/features/packs` | bool | Pack status (`/packs`): the mic receiver and WMAS products; off on the IEM rack (no fake data) |
| `/features/scan` | bool | The RF scan (`GET /api/v1/scan`) |
| `/features/presets` | bool | Presets (`preset_*` actions, `/presets`) |
| `/features/cue` | bool | The headphone cue |
| `/features/tx_power` | bool | `/carriers/{c}/tx_power_mw` applied |
| `/features/rf_switch` | bool | `/air/carriers/{c}/rf_on` applied, and `/system/rf_on` (on the VisionCB rack since 2026-10-26) |
| `/features/mix_meters` | bool | Mix channels in the meter frame; without, clients show a mix's route inputs through its level |

### 1.12 `air`: staged air settings (C15)

| Path | Type | rw | Notes |
|---|---|---|---|
| `/air/lock` | bool | rw | The show lock, on at every boot: staged writes, `apply` and `undo` answer `locked` (409) |
| `/air/dirty` | bool | ro | Something is staged. Without, `/air/carriers` reads the applied carriers |
| `/air/undo` | bool | ro | `undo` has something to stage (what was on air before the last `apply`) |
| `/air/preset` | int or null | ro | A recalled preset waiting for `apply` (§1.13) |
| `/air/carriers/{c}/rf_on`, `freq_khz`, `group`, `channel`, `link_mode`, `layout`, `mixes`, `inactive_mixes`, `inactive_layout` | as `/carriers/{c}/...` | rw | The staged values, checked as the applied ones are (`apply::check_carriers`: a layout the mode and radio take, each mix once, the 470 MHz floor, a pick with its group); not disruptive themselves (`apply` is). `channel_label` ro |

One draft for every client: a staged edit reaches every client as `changed` (the first edit
lists every staged value, so a client holding the applied ones has them all). `apply` (needs
`confirm`) puts the differences on air in steps, because a rack takes nothing else while a
layout change is pending: every carrier's layout (mode, mixes, Deactivated), then the
frequencies (a pick as its group and channel), then on/off; the action answers once all are
applied, or with the first refusal (what is left stays staged). `discard` drops the draft;
`undo` stages the carriers as they were before the last `apply`. Not stored: the draft and the
lock are gone at reboot. On a rack these leaves (and `/mixes/{m}/linked`, `/inputs/{i}/stereo`)
are held by the API server (`rack_sync::local`): committed at once, a request mixing them with
rack settings is refused (`conflict`).

### 1.13 `presets` (ro) and the preset actions

`/presets/{k}`: `{id, name, link_mode, freq_khz: [per carrier]}`, the presets the rack keeps (8 at
most). A preset is the whole setup by stable ids (`core/control/src/preset.rs`): each carrier's
link mode id, its mixes with widths, Deactivated list, on/off, frequency and channel pick (the
channel plan's words, so a regenerated table keeps the channel or drops the pick), and every
mix's name, route, level and mute. `preset_store {name}` keeps the applied setup in the first
free slot; `preset_recall {id, frequencies}` stages its air settings under `/air` (frequencies and
picks only with `frequencies: true`) and holds its live part in `/air/preset` (the id), which
`apply` puts on air after the air settings (the mixes then on air); `discard` drops all of it;
`preset_delete {id}`. On the VisionCB rack the M7 keeps them in its settings store (`preset/NN`,
a 321-byte record) and the action answers once the M7's table shows the change.

## 2. REST (HTTP/1.1, JSON)

Base `/api/v1`. Requests and responses are `application/json`, UTF-8. Errors:

```json
{ "error": { "code": "range", "path": "/carriers/0/freq_khz", "message": "outside 470000..608000" } }
```

Codes: `bad_path` (404), `bad_type` (400), `range` (400, only for enums and ints that cannot
be clamped, C12), `read_only` (403), `needs_confirm` (409), `conflict` (409, e.g. a mix on two
positions, a channel-plan group without a channel), `rev_mismatch` (412), `busy` (503, update running),
`bad_json` (400), `locked` (409, the show lock is on: C15), and on a rack that applies settings
itself (C14) `unsupported` (501, a path that rack does not apply yet) and `not_applied` (409,
refused by the rack or overtaken before its deadline).

The whole API as OpenAPI 3.0, generated from the core crate's tables (so it cannot drift):
`docs/control/openapi.json` (a test fails when it is stale), with what a rack does with each
operation (`x-rack`); Swagger UI over it: `docs/control/swagger.html`, or the control mock's
`/docs` (the mock also serves `GET /api/v1/openapi.json`; the rack carries neither).

### 2.1 Endpoints

| Method + path | Body | Returns |
|---|---|---|
| `GET /api/v1/info` | — | `{api: 1, model, name, firmware, auth}`; small, for discovery, open with a password set (C10): `auth` tells an app to ask for it. The serial is `/system/serial` |
| `GET /api/v1/state` | — | The whole document (§1). `ETag: "<rev>"`. `?sends=0`: without the mixes' send matrices (`/mixes/{m}/route` stands for a route): 5.4 KB instead of 45.5 KB on the VisionCB rack's state (2026-10-24, measured on the mock's `--rack-sim`); `changed` still names send leaves, which such a client ignores |
| `GET /api/v1/state/<path>` | — | The subtree or value at a path, e.g. `/api/v1/state/mixes/2` |
| `PATCH /api/v1/state` | `{"changes": {path: value, ...}, "confirm": false, "if_rev": 42}` | `{"op":"result","ok":true,"rev":43,"applied":{path: stored value}}` (the WebSocket `result` shape) |
| `PUT /api/v1/state/<path>` | a JSON value | same as PATCH with one change; `?confirm=1` for C7 |
| `GET /api/v1/meta` | — | Parameter table: `[{path, type, rw, unit, min, max, step, options, disruptive}]` with `{m}`, `{i}`, `{c}`, `{id}` placeholders. Generated from the core crate so it cannot drift |
| `GET /api/v1/chanplan` | — | Every channel-plan table the rack carries (§2.5) |
| `GET /api/v1/chanplan?carrier=c` | — | Carrier `c`'s table, its pick, and per channel the advice against the other carriers now (§2.5) |
| `GET /api/v1/link_modes?carrier=c` | — | The link modes in their fixed order, each with the layouts carrier `c`'s radio takes in it: `{"carrier", "radio_profile", "modes": [{"id", "name", "label", "latency_us", "measured_us", "measured", "layouts": ["S", "SM", ...]}]}` (`S` stereo, `M` mono, slot order). `latency_us` is the design model; `measured_us` the end-to-end figure measured on this rack's hardware and `measured` when and on what (date, setup), both `null` for a mode not measured. What a client shows as a radio's slots and fit; `apply::check` decides the same |
| `GET /api/v1/scan?carrier=c` | — | RF scan, display only (`/features/scan`); `unsupported` on the VisionCB rack today (§9) |
| `GET /api/v1/meters` | — | One meter snapshot as JSON (debugging and polling clients): `{"topo", "inputs": [[peak, rms], ...], "input_ids": [...], "mixes": [[peak, rms], ...]}` in the level code of §4 |
| `POST /api/v1/actions/<name>` | the args object | `{"ok": true, ...}`; `?confirm=1` for the actions marked "needs `confirm`" |
| `GET /api/v1/config` | — | Every rw path and value as a `changes` map (a "show file") |
| `GET /api/v1/config/network` | — | VisionCB rack (`VISIONCB_HTTP_API.md` §7.2): `{"stored": {"mode": "dhcp"\|"static"\|"off", "address", "gateway", "dns"}, "hostname", "trial": null\|{"setting", "applied", "revert_in_s"}, "in_use": {"mode", "address", "gateway", "dns", "mac", "link_mbps", "full_duplex"}}` |
| `PUT /api/v1/config/network` | `{"mode": "dhcp"\|"off"}` or `{"mode": "static", "address": "a.b.c.d/len", "gateway": "a.b.c.d", "dns": "a.b.c.d"}`, with `"confirm": true` or `?confirm=1` (C7) | A setting that keeps the client's address is stored and used at once (`200`, `"trial": null`). One that moves it (another address, DHCP from static, off) is a **trial** (`202`): used 1 s after the answer, put back after 60 s unless `POST /api/v1/config/network/confirm` arrives on a connection opened since (the new address) or the front panel confirms; only then stored. A change made on the front panel follows the same rule (kept or put back on the panel). `conflict` while a trial waits; `range` for an unusable address, `needs_confirm` without confirm |
| `POST /api/v1/config/network/confirm` | — | Stores the trial setting in use; `conflict` from a connection opened before it (the old address) or with no trial |
| `GET`/`PUT /api/v1/config/system` | `{"name": "..", "panel": {"brightness", "timeout_s", "lock"}}` (any part) | The rack name, host name, `auth`, panel settings; kept in the rack's settings store |
| `PUT /api/v1/config/auth` | `{"password": ".." \| null, "current": ".."}` | Sets (4 to 64 printable ASCII characters) or clears the password; `unauthorized` without the right current one. The rack keeps a salted SHA-256, not the password; it crosses the network in the clear (no TLS) |
| `POST /api/v1/login` | `{"password": ".."}` | The web UI's login (C10): `{"ok": true, "auth": true}` and `Set-Cookie: osrf_session=<token>; Path=/api; Max-Age=2592000; HttpOnly; SameSite=Strict`, the cookie standing for the password. The token is a hash of the stored salted hash, never the password: nothing more is stored, it outlives a reboot, and a changed or cleared password ends it. `unauthorized` for a wrong password (it counts toward the hold); with no password set `{"ok": true, "auth": false}` and no session |
| `POST /api/v1/logout` | — | Clears the cookie (`Max-Age=0`); `{"ok": true, "auth": false}` |
| `GET /api/v1/firmware` | — | `{"parts": [{"id", "name", "version", "build", "update", "note"}]}`: the rack image (M7 + M4, one image, `"update": "usb"`) first, then the panel, radios and I/O modules; `"update": null` = no update path yet |
| `GET /api/v1/update` | — | VisionCB rack (`VISIONCB_FIRMWARE_UPDATER.md` §8): a firmware update staged over the rack's USB port and checked, waiting for its confirmation while audio runs: `{"staged": null}` or `{"staged": {"id", "component": "main"\|"panel", "state": "waiting"\|"installing", "bytes", "crc", "expires_in_s"}, "note"}`. The password when one is set (C10) |
| `POST /api/v1/update/confirm?confirm=1[&id=N]` | — | Confirms the staged update (`202`, `{"ok": true, "id", "decision": "confirm"}`): the rack stops its audio, runs the update and restarts. A write: the password when one is set, refused while the settings are unknown or unreadable. `needs_confirm` without `confirm` (C7); `conflict` with nothing waiting, another `id`, or one already installing. The front panel can confirm too |
| `POST /api/v1/update/cancel[?id=N]` | — | Drops the staged update (`200`); audio untouched. A write, as above |
| `PUT /api/v1/config` | a `changes` map | Applies it atomically; disruptive, needs `?confirm=1` |
| `POST /api/v1/firmware` | the signed bundle (octet-stream) | Stages it (D39); `{"staged_version"}` |
| `GET /api/v1/ws` | WebSocket upgrade | §3 |

A PATCH is atomic: every change is validated against the state with all the others applied;
if any fails nothing is applied and the error names the first failing path. `if_rev`
(optional) refuses the patch when the state moved on (`rev_mismatch`).

### 2.2 Value encoding

- dB values: JSON numbers, stored at 0.1 dB; -90 means off.
- Booleans: JSON `true`/`false`.
- Enums: lowercase strings as listed.
- Frequencies: integer kHz.
- Names: strings, at most `limits.name_len` bytes of UTF-8, control characters rejected.
- Mix names (`/mixes/{m}/name`) follow the **mix-name rule**, the one rule for the API, the
  profile's `[audio] labels` and the labels block on air (`osrf_link_mode::label`): spaces
  around the name are trimmed off and the rest stored; it must then be 1 to
  `limits.mix_name_len` (8) characters, each one of 64: the letters `A`-`Z` and `a`-`z` (upper
  and lower case both allowed and kept as given), the digits `0`-`9`, space and `-`. Nothing
  else: no `_` (write `Keys-L` or `Keys L`), no `.`, `/` or other punctuation, no accented
  letters. On air each character is 6 bits (8 characters in the 6 bytes a name has there,
  labels format 3). Anything else is refused with `range` and, as the message, one of "a mix
  name needs 1 to 8 characters", "a mix name has at most 8 characters" or "a mix name takes
  only letters A-Z and a-z, digits 0-9, space and -"; nothing is truncated or substituted.

### 2.3 Fader law (for 0..1 controls)

`norm` in 0..1 maps to dB piecewise linearly (the same four segments the X32 documents
for its faders, so a controller template behaves the way engineers expect):

| norm | dB |
|---|---|
| 0 .. 0.0625 | -90 .. -60 |
| 0.0625 .. 0.25 | -60 .. -30 |
| 0.25 .. 0.5 | -30 .. -10 |
| 0.5 .. 1.0 | -10 .. +10 |

0 dB sits at 0.75. Used by OSC `/osrf/n/...` and the web UI's faders
(`core/control::fader`).

### 2.4 Actions

| Name | Args | Effect |
|---|---|---|
| `apply` | `{follow: [mix ids]}`, needs `confirm` | The staged air settings on air (§1.12). `follow`: the mixes moved to another radio whose packs follow (the operator's ticks, off unless sent) |
| `discard` | — | Drops the staged air settings (and a recalled preset) |
| `preset_store` | `{name}` | Keeps the applied setup as a new preset (§1.13) |
| `preset_recall` | `{id, frequencies}` | Stages preset `id` (§1.13) |
| `preset_delete` | `{id}` | |
| `undo` | — | Stages what was on air before the last `apply` |
| `pair` | `{mix, seconds}` | Opens a pairing window for that mix (D60 style: the operator holds the pack's pair button); a pack that pairs appears in `packs`. **unverified**: the narrowband pairing exchange is not designed yet; the mock simulates a pack appearing |
| `forget_pack` | `{id}` | Removes a pack |
| `identify` | `{pack}` or `{slot}` | Flashes the pack's display / module LED |
| `rekey` | needs `confirm` | New rack key (both carriers, `/system/key_fp`); paired packs must be re-keyed (disruptive). A `carrier` argument is ignored |
| `scene_store` | `{id, name}` | Stores the current mix content (C11) |
| `scene_recall` | `{id}` | Applies it atomically |
| `scene_rename` | `{id, name}` | |
| `scene_delete` | `{id}` | |
| `mix_copy` | `{from, to}` | Copies sends and master |
| `mix_reset` | `{mix}` | All sends off, master 0 dB |
| `move_mix` | `{mix, carrier, position, follow}`, needs `confirm` | Moves a placed mix to a free `position` of the other `carrier` (§1.8.2). `follow` (bool, default false) is the operator's "packs follow": the rack announces the move on the carrier the mix leaves and its packs retune with it. The answer says what the rack announces: `{"ok":true,"follow":{"mix_air_id","from","to","freq_khz"}}` or `"follow":null` |
| `firmware_apply` | needs `confirm` | Applies the staged bundle; **audio stops** for the update and reboot (D39) |
| `reboot` | needs `confirm` | |
| `factory_reset` | needs `confirm` | |

### 2.5 Channel plans (C13)

The tables are generated on the host by `cargo chanplan generate` (`docs/rf/channel_plan.md`
§5.1) and compiled into the firmware (`core/chanplan_tables`); the rack only looks them up
(`core/control/src/chanplan.rs`). Static data, so not part of the state document.

```jsonc
// GET /api/v1/chanplan
{"floor_khz":470000,"regions":["us_part15","us_part74_part15"],"tables":[
  {"region":"us_part15","profile":"si4463_dual_gapless","radio_profile":"si4463_dual_1m",
   "occupied_khz":1300,"provisional":false,
   "groups":[{"name":"G1","kind":"band","tv_channels":[14,16,18,22],
              "channels_khz":[470750,472500,482900,499350,518650,523350]}, ...],
   "incompatible":[[472500,473500,-600], ...]}, ...]}     // [a_khz, b_khz, margin_khz]

// GET /api/v1/chanplan?carrier=1
{"carrier":1,"freq_khz":473500,"group":"G2","channel":1,"floor_khz":470000,
 "region":"us_part15","profile":"si4463_dual_gapless",...,      // "profile":null and "groups":[] without a table
 "groups":[{"name":"G1","kind":"band","tv_channels":[14,16,18,22],
            "channels":[{"khz":470750,"notes":[]},
                        {"khz":472500,"notes":[{"code":"same_channel","carrier":0}]}, ...]}, ...]}
```

Pair advice (`ProfileTable::pair`): two different channels of one table are compatible unless the
table lists the pair as incompatible (within a group every pair is compatible by construction);
the same frequency is `same_channel`; a frequency not in the table is `unchecked`. Carriers on
different tables (profile or region) are `other_table`: no table covers the pair.

To pick: `PATCH {"changes":{"/carriers/0/group":"G1","/carriers/0/channel":1},"confirm":true}`.
The rack applies a pick with warnings exactly as without; it never retunes, refuses or chooses on
the advice. The
Pico rack panel shows groups and channels but not the pair warnings; this API serves them to
clients.

## 3. WebSocket (`/api/v1/ws`)

Text frames are JSON objects with an `op`; binary frames are meter frames (§4). One socket
carries everything for a client.

### 3.1 Client to rack

```jsonc
{"op":"set",   "path":"/mixes/0/master/gain_db", "value":-6.0, "id":17}
{"op":"patch", "changes":{"/mixes/0/master/mute":true, ...}, "confirm":false, "id":18}
{"op":"get",   "path":"/mixes/0", "id":19}
{"op":"action","name":"scene_recall", "args":{"id":2}, "id":20}   // "confirm":true for the disruptive ones
{"op":"meters","rate_hz":30,"format":"binary"}   // 0 = off (the default); the rack may lower it; "json" or "binary" (§4)
```

`id` is optional; when present the rack answers with a `result` carrying it.

### 3.2 Rack to client

```jsonc
{"op":"hello",  "api":1, "rev":42, "topo":3, "client":5}       // first message
{"op":"result", "id":17, "ok":true, "rev":43, "applied":{"/mixes/0/master/gain_db":-6.0}}
{"op":"result", "id":18, "ok":false, "error":{"code":"needs_confirm","path":"/carriers/0/freq_khz","message":"..."}}
{"op":"result", "id":19, "ok":true, "rev":43, "value":{"id":0,"name":"Vocals",...}}       // get, and action results
{"op":"changed","rev":43, "by":5, "changes":{"/mixes/0/master/gain_db":-6.0}}   // to every client, sender included
{"op":"status", "changes":{"/packs/3fa21c/rssi_dbm":[-61,-70], "/clock/state":"locked"}}  // ~2 Hz, only what moved
{"op":"topology","topo":4}           // a module or radio came or went: refetch /api/v1/state
```

A `changed` may carry `"reload": true` (a layout change moves many derived values, a scene
recall or config import touches hundreds, a pack was added or forgotten): the client then
refetches instead of applying. A client keeps its copy in sync by applying `changed` in `rev` order; if it sees a gap
(`rev` jumped by more than one), or a `topology`, it refetches `GET /api/v1/state`. The
sender gets its own `changed` too, so it learns the stored (clamped) value (C12).

Outgoing fader moves: clients send at most one `set` per path per 30 ms and always send
the last value (the web UI does this), so a dragged fader is ~33 messages/s.

## 4. Meter frame (binary, C8)

Little-endian. Sent at the client's `rate_hz` (max 30), only to clients that asked.

| Offset | Size | Field |
|---|---|---|
| 0 | 1 | `0x4D` ('M'), frame type |
| 1 | 1 | version, 1 |
| 2 | 2 | sequence, wraps |
| 4 | 2 | `topo` low 16 bits: which input list the frame follows; on a mismatch the client refetches |
| 6 | 1 | `n_in`: input meters, in the order of `inputs[]` |
| 7 | 1 | `n_mix`: mix channel meters: for each mix on air, in mix id order, 2 (L, R) for stereo or 1 for mono |
| 8 | 1 | `n_aux`: extra 1-byte meters (reserved: per-mix limiter gain reduction), 0 in v1 |
| 9 | 1 | flags: bit 0 = RMS not measured (its bytes are 0; the VisionCB rack sends peaks only); 0 otherwise |
| 10 | 2 x n_in | per input: peak, RMS |
| .. | 2 x n_mix | per mix channel: peak, RMS |
| .. | n_aux | aux |

Level code: `code = round(2 x (dBFS + 127.5))`, clamped 0..255; 255 = 0 dBFS, 0 = -127.5 dBFS
or silence, 0.5 dB per step. Peak is the maximum |sample| since the previous frame for this
client (peak hold and decay are the client's job); RMS is over the same window. Input meters
are post-trim, pre-send (what every mix hears, §3.9); mix meters are post-master.

Sizes:

| Configuration | n_in | n_mix | Frame | + WS header | + TCP/IP/Ethernet (54 B) | At 30 Hz |
|---|---:|---:|---:|---:|---:|---:|
| Launch: 2 analog modules, 4 stereo mixes | 4 | 8 | 34 B | 36 B | 90 B | 2.7 KB/s |
| 32 inputs, 4 stereo | 32 | 8 | 90 B | 92 B | 146 B | 4.4 KB/s |
| 48 inputs, 8 stereo | 48 | 16 | 138 B | 140 B | 194 B | 5.8 KB/s |
| Buffer bound: all16 definitions stereo | 64 | 32 | 202 B | 206 B | 260 B | 7.8 KB/s |

This is a buffer bound; the admitted radio layout can be smaller.
Ten clients at that bound: 78 KB/s ≈ 0.62 Mb/s, about 0.6 % of 100 Mb/s (and 6 % of
10 Mb/s). Arithmetic, **unverified** on the rack.

## 5. Firmware cost (estimates, unverified)

- **State in RAM:** sends 64 x 16 x 4 B = 4 KB, inputs 64 x ~24 B = 1.5 KB, mixes/carriers/
  packs/system add overhead. The sixteen-mix State measures9312bytes on a64-bit host;
  tests bound State below12KiB and scene data below8KiB. A PATCH validates on a copy.
- **JSON out:** written streaming into the socket (chunked transfer), never built whole.
  The full document scales with sixteen mix definitions (the send matrix dominates);
  serialization is streaming. Host JSON tests allow64KiB for the state and128KiB
  for flat configuration exports.
- **Web UI:** gzipped static files in flash, served with `Content-Encoding: gzip` as stored
  (no compression on the device). Budget 150 KB; actual size in `docs/control/README.md`.
- **Sockets:** HTTP (2-4 concurrent), WebSocket (up to 8 clients, 2 KB TX buffer each holds
  ~10 meter frames), OSC UDP (1). With smoltcp/embassy-net buffers ~40-60 KB total, well
  inside the ~1 MB set aside.
- **Meter computation:** peak and sum of squares per sample per channel: 64 channels x 48 kHz
  = ~3 M sample-ops/s, ~1-2 % of an M7 at 600 MHz.
- **Push cost:** serializing a meter frame is a copy of 2 bytes per channel; per client per
  frame one WS header + one TCP segment.

## 6. Discovery

mDNS: `_osrf._tcp` (the API, TXT `api=1 model=... serial=...`) and `_http._tcp` (the web
page). `GET /api/v1/info` answers without auth. **proposed**, not implemented in the mock.

## 7. OSC (UDP, C9)

Port `system/osc/port`, default 10030 (**proposed**). Every path of §1 is available under
`/osrf`:

| Message | Meaning |
|---|---|
| `/osrf/mixes/0/master/gain_db ,f -6.0` | Set (dB). Ints accepted for numbers; bools as `T`/`F` or int 0/1 |
| `/osrf/mixes/0/master/gain_db` (no args) | Get: the rack replies to the sender with the value |
| `/osrf/n/mixes/0/master/gain_db ,f 0.75` | Set normalized: dB paths use the fader law (§2.3), others their min..max linearly |
| `/osrf/subscribe` (optional `,i seconds`, default 10) | For that long, every `changed` and `status` path is sent to the sender as plain `/osrf/<path>` messages. Renew before it lapses (like the X32's `/xremote`) |
| `/osrf/meters ,i rate_hz` | Meter frames to the sender as `/osrf/meters ,b <frame>` for 10 s; renew |
| `/osrf/action/<name> ,s <json args>` | Run an action (not the disruptive ones) |

Disruptive paths (C7) are refused over OSC (there is no confirm), and all writes are
refused when `system/osc/write` is false. Bundles are not supported in v1.

### 7.1 Mixing Station (research 2026-10-13, from mixingstation.app/ms-docs)

What it is: a one-developer app (Android/iOS/desktop) that remote-controls specific
consoles over each console's own protocol. **Verified** from its docs:

- **Supported devices are a fixed list of consoles**: Allen & Heath dLive/SQ/Qu, Behringer
  Wing/XAir/X32-M32, DiGiCo SD/Quantum, Mackie DL, PreSonus SL3, QSC TouchMix, Soundcraft
  Si/Vi/HiQNet, TASCAM Sonicview, Yamaha DM3/7/TF. There is **no generic or custom-device
  mode** for mixers. Its FAQ: adding a mixer "is a cost and time-consuming process ... either
  a good emulator or access to the actual hardware is required."
- **RF integration exists, for named receivers only**: Shure AD4D/AD4Q/ULXD4/QLXD4/SLXD4/
  UR4D and Sennheiser EM6000/EM 300-500 G3-G4/EM 2000/EW-DX, over IP with discovery or a
  manual IP; it shows battery, RF level and audio level and warns on low battery. No
  generic protocol is mentioned.
- **Its APIs point the other way**: the desktop version exposes REST/WebSocket and OSC
  (`/con/v/{dataPath}`, `/con/n/...`, `/hi/v` subscribe) so *other* software can drive
  Mixing Station, which drives the console. It cannot be told to control a new device.
- **MIDI** is for control surfaces driving Mixing Station (generic MIDI, MCU, X-Touch).
- It has a "Personal Monitoring" mode that limits a client to its own mix, the same job as
  our per-mix page.

Decision (Jacob 2026-10-13, verified): option 2 (console emulation) is **rejected**; the
plan is option 1 once there is a working product, with option 3 as the interim path.

1. **Plan: ask for native support once there is a working product** (contact: the address on the docs index page). Two fits: as an
   *RF device* next to the Shure/Sennheiser receivers (pack battery, RSSI, audio level —
   our `packs` and meters map directly), or as a *personal-monitor mixer* (our send matrix).
   His stated blocker is access to a device or a good emulator: the host mock
   (`tools/control_mock`) is that emulator, and this document plus `/api/v1/meta` is the
   protocol documentation he says most vendors lack. Cost to us: none beyond support. Risk:
   timing is his.
2. **Rejected (Jacob 2026-10-13): emulate a supported console's protocol** (e.g. answer the
   X32/XAir OSC on UDP 10023/10024 with `/xinfo`, `/xremote`, `/ch/01/mix/fader`...). Reasons: (a) **trademark/passing-off** — the emulation must answer `/info`/`/xinfo`
   with a console model string, which presents our product as a Behringer device; (b)
   **compatibility** — Mixing Station would draw an X32 (32 channels, 16 buses, FX, DCAs) and
   only a sliver would map onto 4 mixes, the rest dead controls; (c) **fragility** — it may
   probe parameters we do not answer, and an update can break it with no one to call;
   (d) it is still a reverse-engineered third-party protocol (the X32 OSC set is documented
   by a community author, not by Behringer).
3. **Interim: our own OSC + generic controllers** (TouchOSC, Open Stage Control, Bitfocus
   Companion) with published templates, and our own web UI for phones. Works today, no
   dependency.
4. **Bridge via Mixing Station's API** is not an option for controlling the rack (the API
   controls Mixing Station, not devices), but a Companion module could sit between.

## 8. What is placeholder in v1

- Auth (C10, decided): not implemented yet; only the OSC read-only default is.
- Send matrix in firmware: not built; the mock implements it (§1.8).
- Per-mix processing (EQ/comp/limiter/reverb): reserved paths only.
- Pack telemetry: null until the return slot exists; the mock fakes it.
- Pairing exchange: the action exists; the over-the-air procedure is not designed for
  narrowband packs.
- Channel picks (C13): the mock and the core crate only; no rack firmware serves this API yet,
  and the control `State` is not persisted (the Pico rack's front panel persists its own pick
  through `core/persist`).
- RF scan / spectrum: not in v1 (Si4463 RSSI scan, step E, would add `GET /api/v1/scan`).
- Firmware upload: the mock accepts and discards; no bundle format check.
- mDNS: not in the mock.

### Revisioned mix editor (`edit_mixes`, software integration)

`POST /api/v1/actions/edit_mixes` and the equivalent WebSocket action use the
same `osrf_control::mix_editor::commit` validation. This service is implemented
in the host control model/mock. The currently installed Teensy/panel transport
and audio executor do **not** implement this action yet; keep their capability
disabled until runtime switching and persistence are connected.

```json
{
  "carrier": 0,
  "revision": "42",
  "mode": 0,
  "layout": ["mono", "mono", "mono"],
  "mixes": [0, 1, 4],
  "inactive_layout": ["mono"],
  "inactive_mixes": [5]
}
```

- IDs are rack-wide, zero-based stable IDs. `mode` indexes the host's current
  link-mode list. `revision` is the snapshot revision as a decimal **string**,
  preserving all32bits through the bounded JSON reader. Stale requests return
  HTTP412/`rev_mismatch`, without modifying the state.
- The active/inactive lists each pair IDs with widths at the same index. The
  whole request is validated and committed atomically. The active layout must
  be a registered profile fitting this radio's real budget. There must be at
  least one active mix. IDs cannot be duplicated or owned by another radio.
  This operation does not implicitly move mixes between radios.
- A mode change that removes previously active mixes from the active list
  returns HTTP409/`needs_confirm` unless `?confirm=1` (WebSocket `confirm:true`)
  is supplied. The shared draft retains overflow inactive in original order;
  a more capacious mode never silently reactivates it. Explicit deletion only
  removes a radio-list entry; global names/sends/master settings are retained.
- Success increments the revision once and broadcasts changed carrier fields
  with `reload:true` so clients reload all derived mix placement/width fields.
  A no-op leaves the revision unchanged and sends no change notification.
  Successful state application is not proof of hardware execution or durability.
- `/carriers/{c}/inactive_mixes` and `/carriers/{c}/inactive_layout` are paired
  array leaves included in state and config export/import. When changing their
  length using low-level PATCH, update both in the same transaction. Their
  duplicates/ownership are checked at the atomic commit boundary.

The codec-free `osrf-mix-layout` draft/controller can consume an exact `Catalog`
of admitted `{count, stereo_mask, used}` rows and the radio's payload budget.
The host builds these from the same profile registry used for commit validation;
clients must not substitute guessed mono/stereo slot costs. The metadata transfer
for these catalogs on the embedded panel bus remains to be implemented.

## 9. One API for the rack UI (2026-10-24)

The rack UI demo (`web/rack-ui`, branch ui-demo-follow) ran on a separate mock-only `/api/v1/air`
(ops such as `set_freq`, `move_mix`, `apply`, and a computed view document). It now runs on this
API, served by the VisionCB rack (`profiles/rt1176_rack_m4`, `docs/control/VISIONCB_HTTP_API.md`).
Choices per area, on merit (Jacob 2026-10-24):

| Area | Taken from | Why |
|---|---|---|
| Paths, envelope, errors, WebSocket, fan-out | this API (C1, C6, C14) | One address space and one `changed` stream cover the rack UI's needs; the demo's view document was derived data a client can compute |
| Staging, Apply, Undo, Discard, show lock | the demo (§1.12, C15) | Its model (one shared draft of the air settings, explicit Apply with a summary, one Undo that stages, a lock on at boot) is the designed flow; here as paths and actions |
| What a rack offers | the demo's ship flags and card checks, generalised (§1.11, C16) | Clients hide what is not there from data |
| Routing | the demo's routes (`/mixes/{m}/route`), over the send matrix | The matrix routes; the sends stay the model for summing later (C4) |
| Link modes and fit | this API's link modes (the rack's menu) with the layout catalog (`GET /api/v1/link_modes`) | The demo's modulation x codec catalog is the FG23 plan; the rack runs one radio profile, and the fit must be the rack's own (`apply::check`) |
| Mix ids, Deactivated | this API's mix ids and `inactive_*` per carrier | Stable ids already go on air (labels format 4) |
| Group / Ch | this API (C13, `visioncb-group-ch`: the rack's `visioncb_bench` tables and the M7's pick) | `/air/carriers/{c}/group` + `channel` stage a pick; `apply` sends it as a tune with the pick |
| Meters | this API's binary frame (C8) | The demo polled JSON at 10 Hz; the rack sends input peaks, a client derives a mix's meter from its route without mix meters |

| Presets | the demo's model (whole setup, recall staged, frequencies optional), stored by stable ids | §9 of the demo's proposal; a rack's records survive a regenerated channel table or a new link mode list |

What the VisionCB rack refuses today (`unsupported`, 501, and off in `/features`): pairing, the
scan (a real one stops the carrier; its plan: `VISIONCB_HTTP_API.md` §7.3), the cue, RF power,
carrier on/off, the actions but `apply` / `discard` / `undo` / `preset_*`, and the paths
`rack_sync::owned` / `local` do not list.

