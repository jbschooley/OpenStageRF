# Rack control: API, mock and web UI

The rack is controlled over Ethernet by one API (`API.md` in this folder: data model, REST,
WebSocket, meter frame, OSC, Mixing Station findings). This folder and the code below are
the first cut of it: the API's logic as a no_std crate, a host mock that serves it with a
simulated rack, and the web page the rack will serve itself.

Status (2026-10-13): **host only.** Everything here was run on a Mac against the mock; none
of it has run on rack hardware.

## Run it

```sh
cargo build --release --target aarch64-apple-darwin -p osrf-control-mock
python3 web/control/pack.py            # gzipped copies in target/control-ui/ + size table
cargo control-mock -- --ui target/control-ui            # http://127.0.0.1:8080/
cargo control-mock -- --ui web/control --preset big     # edit-reload the UI; Ultranet in slot B
cargo control-mock -- --rack-sim                        # the rack UI (web/rack-ui, the default --ui) on the VisionCB rack's path
```

The rack UI (`web/rack-ui`) is what the VisionCB rack serves; `python3 web/rack-ui/pack.py`
writes its packed and gzipped copies to `target/rack-ui/`. The API as OpenAPI 3:
`docs/control/openapi.json`, browsable at the mock's `/docs` (Swagger UI) or by opening
`docs/control/swagger.html`.

Options: `--port 8080`, `--osc-port 10030` (0 = off), `--bind 127.0.0.1` (use `0.0.0.0` to
reach it from a phone on the same network), `--ui <dir>`, `--preset launch|big`.
`launch` = two analog modules (4 inputs), two Si4463 carriers x two stereo mixes, four
packs; `big` = analog in slot A and a 16-channel Ultranet module (clock-capable, locked) in
slot B. Mock-only endpoints simulate hot-plug: `POST /mock/plug?slot=1&type=ultranet|analog`,
`POST /mock/unplug?slot=1`.

### Trying the channel plan (C13)

```sh
cargo control-mock -- --ui web/control      # then open http://127.0.0.1:8080/#/rf
```

Each carrier card on the **RF** page shows its frequency, its pick (`G1 ch1`, or "entered by
hand") and its warnings. Pick a **Group** (the Si4463 profile's band-wide groups G1..G4 from
`channel_plans/teensy_bench/us_part15/si4463_dual_gapless.toml`, the bench Teensy rig's table in
a host build), then click a channel: each channel button
already shows the advice it would get against the other carrier (same channel, an incompatible
pair with its margin, or unchecked against a hand-entered frequency), and the confirm dialog
repeats it. Warned picks are applied all the same. A frequency can still be typed by hand;
anything whose carrier edge would fall under 470.000 MHz is refused. The Overview page shows
a chip per carrier with warnings. From a terminal:

```sh
curl -s localhost:8080/api/v1/chanplan | head -c 400
curl -s 'localhost:8080/api/v1/chanplan?carrier=0' | head -c 400
curl -s -X PATCH localhost:8080/api/v1/state -d '{"changes":{"/carriers/0/group":"G1","/carriers/0/channel":0},"confirm":true}'
curl -s localhost:8080/api/v1/state/carriers/0/warnings
```

The personal-mix link for a band member is `http://<rack>/#/my/<mix id>`: one mix, no
navigation (the "personal view" chip on a mix page).

## Tests

| What | Command | Result 2026-10-13 |
|---|---|---|
| Core crate unit tests (paths round-trip, validation, atomic patches, clamping, carriers overlap, layouts vs radio and link mode, clock-source rules, meters, fader law, OSC codec, config export/import, scenes, state size) | `cargo test --target aarch64-apple-darwin -p osrf-control` | 30 passed |
| Core crate builds for the M7 target | `cargo build --release --target thumbv7em-none-eabihf -p osrf-control` | builds |
| Mock unit tests (SHA-1, base64, RFC 6455 accept key) | `cargo test --target aarch64-apple-darwin -p osrf-control-mock` | 2 passed |
| Black-box check: starts the mock on free ports; REST reads/writes and every error code, actions and scenes, config round trip, two WebSocket clients, meter frame size and rate, status telemetry, OSC read-only default then set/get/subscribe/meters, module hot-plug and topology | `python3 tools/control_mock/check.py` | 45 checks passed |
| UI in Chrome against the mock | manual, screenshots below | no console errors on any view; a send fader move reached the mock, and the quick-source shortcut left exactly one send on (both read back over REST); a REST change from another client updated the open page |

2026-10-15, channel plan (C13), on the Mac against the mock:

| What | Command | Result 2026-10-15 |
|---|---|---|
| Core crate unit tests, now with picks, warnings, the 470 floor, config round trip of a pick (the overlap `conflict` test replaced by "allowed with a warning") | `cargo test --target aarch64-apple-darwin -p osrf-control` | 39 passed |
| Black-box check incl. 11 channel-plan checks (in place of the old overlap check) (`/api/v1/chanplan`, picks, same-channel and incompatible warnings, group-without-channel refused, floor, hand frequency clears the pick) | `python3 tools/control_mock/check.py` | 55 checks passed |
| RF page in Chrome against the mock | manual | the group list and channel buttons render with their advice; picking ch1 of T14 on both carriers retuned both to 470.650 and showed "Same channel" on each; no console errors. Not re-measured: gzip sizes, phone width |

2026-10-23, the VisionCB rack's control path (C14, `VISIONCB_HTTP_API.md`), on the Mac:

| What | Command | Result 2026-10-23 |
|---|---|---|
| Core crate unit tests incl. `rack_sync` (14: projection, plan, unsupported paths, coalescing, supersede, panel-to-network and network-to-panel fan-out, refusals, stale layout) | `cargo test --offline --target aarch64-apple-darwin -p osrf-control` | 75 passed |
| Fan-out across the real M7/M4 byte codec with a simulated M7 | `cargo test --offline --target aarch64-apple-darwin -p osrf-rt1176-ipc` | 15 + 3 + 3 passed |
| Black-box fan-out check against `--rack-sim` (REST, two WebSocket clients, the mock panel) | `python3 tools/control_mock/check_fanout.py` | 28 checks passed |
| The default mock is unchanged | `python3 tools/control_mock/check.py` | 68 checks passed |

2026-10-24, the rack UI on the one API (branch visioncb-rack-ui):

| What | Command | Result |
|---|---|---|
| Core crate incl. the rack UI's request sequence against the simulated M7 with a second WebSocket client (`the_rack_uis_requests_on_this_rack`), presets through a stand-in store (`presets_go_through_the_rack_store_and_apply`), the OpenAPI tables against the rack server, `openapi.json` current | `cargo test --offline --target aarch64-apple-darwin -p osrf-control` | 102 passed |
| The rack UI in a headless Chromium against `--rack-sim` and the full model (fresh mock each) | `node tools/control_mock/ui_check.js http://127.0.0.1:8093` | 31 checks passed each |
| The mock's black-box checks, unchanged | `check.py`, `check_fanout.py` | 68, 28 passed |

Not tested: Safari/Firefox, a real phone (the phone screenshot is a 390 px iframe in desktop
Chrome), touch dragging, more than two simultaneous WebSocket clients, long runs.

## Sizes

Web UI, gzip -9 (`python3 web/control/pack.py`):

| File | Raw | Gzipped |
|---|---:|---:|
| index.html | 1,095 | 615 |
| app.css | 8,676 | 2,608 |
| app.js | 37,254 | 11,444 |
| **Total** | **47,025** | **14,667** (budget 150 KB) |

No framework, no build step, no CDN and no external assets (the favicon is an inline SVG). Full state document: streamed JSON scaling with sixteen mix definitions (the send matrix dominates). Meter frame: 34 bytes at launch,202 bytes at the conservative buffer bound
(API.md §4). `State` in RAM: under 8 KB (asserted by a test; 64-bit host figure, the M7's is
smaller).

## Screenshots

From the mock, `--preset big` except where noted, desktop Chrome at 1280 px:

- `screenshots/overview.jpg`: all mixes with live meters, master, carrier and pack status
- `screenshots/mix.jpg`: a personal mix (master, then sends with input meters, pan, mute; the quick-source menu)
- `screenshots/phone.jpg`: the personal view and the overview at 390 px wide
- `screenshots/inputs.jpg`: module slots and input channels (name, trim, analog gain, stereo link)
- `screenshots/rf.jpg`: carriers (frequency, link mode, power, layout and mix placement, key) and packs
- `screenshots/clock.jpg`: clock source set to the Ultranet module, radio trim
- `screenshots/system.jpg` (launch preset): name, network, OSC, scenes, firmware, config export/import (taken before OSC became read-only by default, so it shows writes allowed)

## Structure

```
docs/control/API.md          the contract (decisions C1-C12)
core/control/                osrf-control: no_std, no alloc, heapless
  lib.rs                     State and its bounds (MAX_* capacities), module/radio descriptors
  tree.rs                    the path space: one children() table drives JSON out, path parse, leaf walk
  apply.rs                   Txn: validate on a copy, whole-state checks, commit, rev
  meta.rs                    type/range/flags per leaf; GET /api/v1/meta
  proto.rs                   WebSocket/REST envelope, changed/result/hello writers, config export
  actions.rs                 actions, scenes (SceneStore trait: flash on the rack)
  meters.rs                  binary meter frame
  fader.rs                   fader law (the UI has a copy in app.js)
  osc.rs                     OSC 1.0 codec and the /osrf mapping
  json.rs                    allocation-free JSON writer/reader
  rack_sync.rs               C14: applied-state sync and fan-out for a rack that applies settings itself
tools/control_mock/          std::net HTTP/1.1 + WebSocket + OSC, simulated rack, check.py;
                             --rack-sim + check_fanout.py: the VisionCB control path
web/control/                 index.html, app.css, app.js, pack.py
```

The transport is deliberately thin: the mock's `net.rs` (HTTP parse, WebSocket frames) and
`main.rs` routes are what has to be rewritten on embassy-net; everything that decides what a
request means lives in `core/control`.

## What is placeholder

- **The simulation:** input levels, mix levels (computed from the actual sends, but on fake
  inputs), pack RSSI/battery, CPU and temperature are invented. Pairing "finds" a pack after
  3 s; firmware upload is discarded and "applying" just waits 5 s.
- **Pack telemetry and pairing:** need the uplink return slot and a pairing procedure for
  the narrowband pack, neither of which exists (API.md §1.9, §2.4).
- **Auth (C10, decided by Jacob 2026-10-13: off by default, optional admin password, optional
  per-mix PIN, OSC read-only by default):** only the OSC read-only default is implemented;
  the password and PIN are not.
- **Send matrix in firmware:** the matrix is the v1 model (C4; back in v1, Jacob 2026-10-13)
  and the mock implements it, but the rack firmware's summing engine is not built yet
  (API.md §1.8).
- **Per-mix EQ/compressor/limiter/reverb:** reserved paths only (`limits.processing`).
- **Module ID EEPROM fields:** the `module` object is what the EEPROM must yield; the byte
  layout is not written yet.
- **RF power options and band limits:** placeholders until certification; the Si4463
  radio reports the 425-525 MHz bench-module band.
- **mDNS discovery, RF scan/spectrum:** not in the mock.
- **Mixing Station:** no integration. Jacob 2026-10-13: console (X32/XAir) emulation is
  rejected; ask the developer for native support once there is a working product; our own
  OSC + controller templates in the meantime (API.md §7.1).

## Next steps (firmware integration on the RT1176 / RT1062)

1. **Network stack.** `boards/teensy41` already brings up ENET + the DP83825I over RMII with
   `imxrt-enet` 0.1 and smoltcp 0.13 (`enet_linkdown`, ARP/ICMP). Next: TCP via
   embassy-net (or smoltcp sockets directly), DHCP + static from `/system/network/*`, mDNS.
   The mainboard has the same 10/100 DP83825I over RMII (Jacob 2026-10-13; D47's gigabit
   KSZ9031 note is stale).
2. **HTTP/WS server task.** Port `tools/control_mock/src/net.rs` to `embedded-io-async`
   sockets: a fixed pool (e.g. 4 HTTP + 8 WebSocket sockets), each with ~2 KB TX/RX
   buffers, one task per socket. JSON is written straight into the socket with chunked
   transfer (`tree::write_node` takes any `fmt::Write`), so no document-sized buffer.
   SHA-1 for the handshake: the mock's 40 lines, or the `sha1` crate (no_std).
3. **Assets from flash.** Embed `target/control-ui/*.gz` with `include_bytes!` (or put them
   in the D39 NOR/microSD store so a UI update does not need a firmware build); serve with
   `Content-Encoding: gzip` and an `ETag` of the firmware build; ~15 KB today.
4. **State ownership.** One `State` behind a blocking mutex / channel, owned by a control
   task; the audio task reads a compact snapshot (send gains as linear Q15, pans, mutes, master)
   when `rev` changes, never the JSON-facing struct. Persist rw values with the existing
   `core/persist` / sequential-storage pattern, keyed by path hash; scenes as blobs.
5. **Meters.** The audio path keeps per-channel peak and sum of squares over each ~33 ms
   window (~3 M sample-ops/s at 64 channels, estimated 1-2 % of the M7, unverified); the
   control task builds one frame per tick and writes it to every subscribed socket. Cost per
   client: one 34-202 byte write per tick. Slow clients drop meter frames (droppable by
   design), never `changed` messages.
6. **Front panel** as one more client of the same `Txn`/`apply` path (§3.10's "no second
   path"): `core/ui::rack` reads the same `State`.
7. **Mix engine.** The send matrix (C4) needs summing in the audio path; today each mix
   routes one channel or pair (`core/ui::rack::RackView.routes`). A per-mix master gain stage
   is being added on a separate firmware branch; matrix summing is the next firmware step.
