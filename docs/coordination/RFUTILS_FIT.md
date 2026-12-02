# RFutils fit check: build on it upstream, or keep our own tool?

Status: **fit check, 2026-10-15.** It answers one question from Jacob: can OpenStageRF's
coordination software be built on RFutils (github.com/stoatworks-labs/RFutils, MIT) by
contributing upstream instead of writing our own (`PLAN.md` FC1)?

Tags as in `PLAN.md`: **verified** = run or read by us this session; **unverified** = not
confirmed, or our inference; **proposed** = waits for Jacob.

Nothing was pushed to GitHub, no issue or PR was opened, and the author was not contacted. RFutils
ships `CLAUDE.md` and `AGENTS.md` written for coding agents. They were read as data. Their
instructions were not followed (for example "Commit means commit **and** push").

## 0. Verdict (short)

- **Upstreaming parts is realistic. Building our whole tool on RFutils is not.**
- The parts worth upstreaming are small: an IM-model seam, optional width fields, OpenStageRF
  device data, and a TypeScript port of the width-aware IM check. The seam was ~50 lines in the
  prototype, and all 402 tests pass with it in place.
- **Our whole tool cannot sit on RFutils without a fork.** Three reasons:
  1. RFutils already ships network programming of mic receivers. Our plan deploys to IEM
     transmitters only (`PLAN.md` FC14).
  2. RFutils is UK/PMSE-first. It has no US TV-channel rules, no scan import and no TV
     pick-list.
  3. RFutils is MIT. FC11 proposes AGPL for our tool, and `core/chanplan` is AGPL today.
- **Recommendation (proposed): contribute upstream only. Keep FC1.** Do not distribute an
  RFutils build of our own, even with features turned off. The upstream work gives OpenStageRF
  carriers correct coordination inside RFutils, and that interop is where the value is.
- **Do not upstream the WebAssembly build of `core/chanplan`.** It is AGPL, so it would need a
  relicence. It would also put a Rust toolchain or an opaque binary into an npm-only project.
  Upstream a TypeScript port instead. Keep the Rust crate as the reference, and have it generate
  golden vectors for the port's tests.

## 1. What was run (verified)

Cloned at `a5ac704` (2026-10-12) into the session scratchpad
(`.../scratchpad/rfutils-fit`, outside the repo). Node 22.18, npm 10.9.3. Built from source
only; no release binaries were run.

| Step | Result |
|---|---|
| `npm install --ignore-scripts --no-audit --no-fund` | 268 packages, OK. It rewrote `package-lock.json` (npm 10.9 vs their lock); reverted with `git checkout`. `npm audit fix` not run. |
| `npm test` | 19 files, **395 tests pass** (vitest 5, 2.1 s) |
| `npm run typecheck`, `npm run lint` | clean |
| `npm run build`, `npm run build:static` | OK. The server build still emits the 488 kB `pdf-*.js` chunk, which their own AGENTS.md calls dead code under Vite 8 (known, theirs) |
| Server with `RFUTILS_MOCK_DEVICES=1`, bound to 127.0.0.1:8431 (it binds 0.0.0.0 by default) | `GET /health` ok. `GET /api/devices` returns the two mock receivers (Shure ULXD4Q at 10.0.0.21, Sennheiser EW-DX). `GET /api/plugins` returns 22 plugins. `POST /api/coordinate` (count form and radios form), `POST /api/analyze` (the 470.5/471.0/471.5 set gives im3-2tx and im3-3tx hits) and `POST /api/program` dry-run (`< SET 1 FREQUENCY 470500 >`, nothing sent) all work. The web UI was not driven in a browser |

## 2. Map of RFutils

### 2.1 Layout and size (verified)

npm-workspaces monorepo:

- **`packages/shared`**: pure TypeScript that also runs in the browser for the static
  Cloudflare build. A test enforces "no Node builtins" (`sharedPortable.test.ts`). It holds:
  - `model.ts`: `Channel`, `CoordinationList`, `EXPORT_FORMATS`;
  - `coordination.ts`: params, radio and result types;
  - `coordination/engine.ts`: 569 lines;
  - `rf/`: sourced band variants and modes for Shure, Sennheiser, Lectrosonics and Wisycom,
    every figure with a `Provenance`;
  - `plugins.ts`: the product catalog, declarative JSON plugins with an optional control
    descriptor;
  - `profiles.ts` and band presets, and `formats/` and `pmse/`.
- **`packages/server`**: Express + ws. It holds discovery and monitoring (Shure command strings
  over TCP 2202, Sennheiser SSC, mDNS, AES67/SAP audio, Lectrosonics placeholder),
  `programming/` (Shure and Lectrosonics) and Companion routing.
- **`packages/web`**: React/Vite with zustand. Tabs: Convert, Coordinate, Inventory, Allocate,
  Deploy, Monitor.
- **`launcher`**: Tauri.

### 2.2 Data model (verified)

- **`Channel`** (from wsm-wwb-bridge): name, `frequencyMhz`, group, channel, deviceType,
  manufacturer, notes, zone, inclusionGroup, isBackup. **No width, no device id.** A
  `CoordinationList` is `channels[]` plus its source format. This is the file-exchange model,
  not the coordination model.
- **`ProductPlugin`**: id, manufacturer, model, category (mic/iem/other), `tuningStepKhz`,
  `occupiedBandwidthKhz`, `recommendedSpacingMhz`, `bandVariants[]` (discontiguous ranges,
  per-variant raster), `modes[]` (`RfMode`: `minSpacingKhz`, `occupiedBandwidthKhz`, `strategy`
  `im-search | equidistant`, provenance per figure), optional `control`
  (transport, capabilities, `programTemplate`) and `verified`.
  - `verified` is derived: it is true only when the default mode's spacing is `vendor-doc`.
  - User plugins load as JSON from `~/.rfutils/plugins/`.
  - **The same idea as our FC2/FC6** (every number with a source).
- **`CoordinationRadio`**: name, `tuningRanges`, `tuningStepKhz`, `minSpacingMhz`,
  `occupiedBandwidthKhz`, `strategy`, ids for reporting.
  - **An occupied-width field already exists.** It is used only as a non-overlap floor:
    centres must be at least `(bwA + bwB)/2` apart.
  - `CoordinationParams`: ranges, step, minSpacing, exclusionGuard, **one scalar `imGuardMhz`**,
    `thirdOrder`, `fifthOrder`, exclusions, `locked: number[]` (bare frequencies with no device
    data) and seed.

### 2.3 Engine (verified by reading and running)

- **`coordinateRadios(radios, params)`**:
  - Candidates: each radio's grid, intersected with the coordination ranges, minus exclusions.
  - Search: a greedy fill over 6 radio orders × 6 candidate orders (spread, low, high,
    shuffles), keeping the best. A mulberry32 seed makes it deterministic.
  - Pairs must satisfy `max(spacingA, spacingB)` and occupied non-overlap.
  - IM check (`imCompatible`): **products are points.** 3rd order (2-tx and 3-tx) and 2-tx 5th
    order, each within `imGuard` of a carrier **centre**. There is no 3-tx 5th or 7th order, and
    no per-device IM guard.
  - I checked the incremental IM check by hand for a missed case (`a+b-f` onto a carrier). The
    existing-products-onto-f branch covers it, so no gap was found there.
- **`equidistantAssign`**: a grid path for Sennheiser digital, used only when every radio in the
  job is equidistant.
- **`coordinate(count, params)`** wraps `coordinateRadios` for identical radios.
- **`analyze(freqs, params)`**:
  - It takes **bare frequencies and the global spacing only**. Per-radio spacing and width are
    not used.
  - `ConflictKind` declares `bandwidth-overlap` and `out-of-tuning-range`, but nothing emits
    them.
- **Where width is used:** only in that non-overlap floor. An IM product never gets a width, and
  a victim is a point plus `imGuard`. That is right for 200 kHz analogue and narrowband digital
  gear, but wrong when one of the carriers is 1.3 MHz wide (section 4).
- **Placement:** the engine checks only that the **centre** is in range. An occupied edge may
  stick out of the range. There is no TV-channel or region rule (band presets are hand-picked
  ranges, mostly UK).

### 2.4 How results flow (verified)

`CoordinationResult` goes into `planStore` (zustand):

- The Allocate tab pairs frequencies with inventory items.
- The Deploy tab binds them to live device channels and calls `POST /api/program`. That is
  dry-run by default; live sends go to Shure and Lectrosonics receivers. Other gear exports
  files: WWB `.txt`/CSV, WSM CSV, generic CSV, or an experimental `.shw`.

**The UI coordinates one product at a time.** On the Coordinate tab that is `count` × one
profile/variant/mode. The Allocate tab coordinates the inventory **by count, with no equipment
data**. A mixed rig with per-radio data is reachable only through the API (`radios`), or by
coordinating in passes with `locked` frequencies, which carry no width or guards.

### 2.5 Tests and code quality (verified)

- All tests are in `packages/server/test`. The shared package has none of its own.
- The tests are good on formats: bridge golden files byte for byte, bridge parity, and parsers
  checked against real exports.
- Coordination coverage is thin: `coordination.test.ts` has 12 cases, and `rf.test.ts` checks
  the data.
- The code is readable, heavily commented, `strict` with `noUncheckedIndexedAccess`, and
  lint-clean.
- CI (`ci.yml`, Node 20): `npm ci`, `npm ls`, build:shared, typecheck, lint, test, build,
  build:static.
- The README states the project is AI-assisted ("created with Claude Code"). The docs keep a
  strict "verify before a live show" posture.

### 2.6 Activity and contribution norms (verified via `git log` and `gh`, read-only)

| Item | Value |
|---|---|
| Age | first commit 2026-07-15; 197 commits on 45 distinct days; last 2026-10-12; v0.5.0 on 2026-10-11 (tags v0.4.3..v0.5.0 in the last weeks) |
| Authors | allan sargeant 124 + 3, "Your Name" 31 (early, misconfigured git), dependabot 37, stoatworks-labs 1, **themagicalwiz 1** (the only outside contributor) |
| Popularity | 7 stars, 1 fork, **0 issues ever**, discussions on |
| CONTRIBUTING | none. Issue templates (bug, feature: "describe the job, not the solution", feedback) synced from a private `stoatworks-backend` repo, plus a no-account feedback form on stoatworks-labs.com |
| The one outside PR (#30, 2026-09-02) | A 2-line React version fix, **merged the same day**, with a long, warm and precise reply. The owner found that the change was a no-op without a lockfile fix, did that follow-up himself, and verified it in a browser. This is a good signal: a careful and responsive maintainer |

**Bus factor is 1**, the codebase is three months old, and it moves fast (structure changes
between minor versions). Upstream PRs should be small and should come after an issue.

## 3. Prototype (local branch only)

Branch `osrf-fit-prototype`, commit `ae4db48` in the scratchpad clone. The push URL is set to
`DISABLED-no-push`. Patch: `.../scratchpad/rfutils-osrf-fit-prototype.patch` (16 files, +1345/-10).
**The scratchpad is session storage and may not survive.** Re-create it from this section if it
is gone.

### 3.1 What changed (backward compatible; all optional)

| Area | Change |
|---|---|
| (a) width fields | `skirtBandwidthKhz?` (-30 dB width) and `deviceClass?: 'single' \| 'wmas'` on `RfMode`, `CoordinationRadio` (also `imGuardsKhz?` per-victim edge guards) and `ProductPlugin`; `skirt?` provenance on `RfMode`; `widthBasis?: 'occupied' \| 'skirt'` on `CoordinationParams`. `applyRfData` carries the skirt through; the Coordinate tab passes it to the radios |
| (b) engine seam | `engine.ts`: the IM check is now an `ImModel` interface (`compatible(khz, radio, placed, params)`); `POINT_IM_MODEL` is the old check verbatim and the default; `coordinateRadios(radios, params, model?)`. ~50 changed lines |
| (b) chanplan via wasm | Thin crate `chanplan-wasm` (scratchpad `chanplan-wasm-ws/`, a copy of `core/chanplan` from branch `chanplan` at `2ac0820c` plus a 375-line wrapper; **not committed to our repo**). Raw C ABI, no wasm-bindgen (f64 in/out buffers), `no_std`, **21 KB** `.wasm`. Exports: `cp_assess`, `cp_margin_involving`, `cp_place`, `cp_best_set`, `cp_device_info`. `rustup target add wasm32-unknown-unknown` was run (the only toolchain change). `cargo test -p osrf-chanplan`: 26 pass. `packages/shared/src/coordination/chanplan.ts` (no Node builtins; the caller instantiates the module) provides `assess`, `place` (region rules, TV-channel fit, 470 MHz edge), `bestSet` (chanplan's own search) and an `imModel` for the seam; the server's `POST /api/coordinate` takes `engine: 'chanplan'` |
| (c) device data | `rf/openstagerf.ts`: plugins `openstagerf-si4463` (modes dual-gapless 1300/1300 kHz, narrow 900/900; variant `US-470-525`) and `openstagerf-fg23` (4g1m 1000/1450, 4g2m 1300/2200, 2g2m 2100/3200; variants `US-P15` 470-608 + 657-663 and `US-P15-557`). Widths from `device.rs`; provenance `derived` (simulated mask / xG28 RSSI sweep), spacing `assumed` (occupied + 300 kHz guard), so `verified` stays false, matching RFutils' honesty rule |
| tests | `test/chanplanWasm.test.ts` (7 cases): default model unchanged; chanplan in point-equivalent mode agrees with `analyze()`; a hand-checked wide-product hit; the mixed-rig miss; placement refusals; `best_set` determinism. **402 tests pass**, typecheck and lint clean, `build:static` OK |
| comparison | `scripts/osrf-compare.ts` (run with the server package's `tsx`) |

**How the two models are mapped (the "hybrid basis").**

- Narrowband radios keep RFutils' point products.
- A narrowband victim's guard is set to `imGuard - occupied/2`, edge to edge. So a mic-only set
  gives exactly the point model's answer, apart from equality and a 1 Hz "point" width that
  shows up as -0.001 kHz in margins.
- WMAS radios give their products their occupied width (or their -30 dB width).
- WMAS victims take `OSRF_GUARDS` from `core/chanplan`: tx-tx 300, 3rd order 100, 2-tx 5th 0
  kHz, edge to edge.
- **Cross-check (verified):** with every carrier mapped to points, chanplan finds **0** IM
  conflicts in what RFutils' point engine placed. That means the adapter reproduces RFutils'
  own rule before width is switched on.

### 3.2 The wide-product comparison (verified by running; the physics is **unverified**)

The rig:

- 4 × Shure ULX-D G50 standard (350 kHz spacing, 200 kHz occupied)
- 2 × Sennheiser EW-DX Q1-9 standard (600 kHz, equidistant)
- 1 × Shure PSM 1000 G10 (1.846 MHz, 174 kHz occupied)
- 2 × OpenStageRF Si4463 dual_gapless (1.3 MHz)

Settings: 470-488 MHz, 3rd + 5th order, `imGuard` 50 kHz, seed 1.

**RFutils point engine:** all 9 placed in 3 ms:

`ULXD-3 470.250 | ULXD-4 470.600 | ULXD-2 471.100 | ULXD-1 472.225 | EWDX-2 474.625 | PSM-1 476.500 | EWDX-1 479.100 | OSRF-1 481.250 | OSRF-2 483.050`

The width-aware check finds **95 IM conflicts** that the point model passes:

| Class | Count | Example |
|---|---|---|
| A. product with a WMAS source hits a mic | 58 | `2·PSM-1 − OSRF-1` = 471.75 MHz, spanning 471.10-472.40, covers ULXD-2 (471.1) and ULXD-1 (472.225); the point model sees 650 kHz of clearance |
| B. a mic-only product lands **inside** our 1.3 MHz channel | 19 | `2·PSM-1 − ULXD-3` = 482.750 MHz, inside OSRF-2's 482.40-483.70; the point model checks only 50 kHz from our centre (483.05), so 300 kHz looks clear |
| C. wide product on a WMAS carrier | 18 | `2·OSRF-1 − EWDX-1` spans 482.10-484.70 and covers OSRF-2 (margin -1.7 MHz) |
| D. mic-only product on a mic | 0 | (the point model's own domain: agreement) |

**RFutils search + chanplan model** (`engine: 'chanplan'`): 8 of 9 placed in 78 ms, 0
conflicts, and every OpenStageRF carrier passes `us_part15` placement:

`EWDX-1 470.200 | EWDX-2 470.800 | ULXD-1 471.475 | ULXD-2 471.850 | ULXD-3 472.300 | ULXD-4 473.275 | PSM-1 475.450 | OSRF-1 484.075`

**WMAS first** (chanplan `best_set` places the 2 carriers at 470.650 and 487.350, then RFutils
places the mics around them) also gets 8/9 with 0 conflicts. Two 1.3 MHz carriers plus 7 mics
do not fit in 18 MHz under this model.

**Sweep** (same rig, windows from 470 MHz in 4 MHz steps up to 525, 5 seeds each):

| Window | Point engine: all 9 placed | ...of those with width-aware IM conflicts | ...with an OSRF carrier `us_part15` refuses | chanplan model: all 9 placed (clean) | WMAS-first: all 9 |
|---|---|---|---|---|---|
| 18 MHz (50 runs) | 50 | **50** | 0 | 0 (mean 8.00) | 0 |
| 24 MHz (40 runs) | 40 | **40** | **10** (straddles a TV channel edge: 482.200, 488.325, 494.200, 500.325) | 0 (mean 8.00) | 0 |
| 30 MHz (35 runs) | 35 | **35** | **5** (475.975, 482.150 straddle) | 25 (25 clean, mean 8.71) | 30 |

What this shows:

- **Every** point-engine plan with our carriers in it has width-aware conflicts.
- Without a rule check, RFutils sometimes puts a WMAS carrier across a TV channel edge
  (47 CFR 15.236(f)(2) forbids it).
- The cost of honest wide products is about one radio fewer per 18-24 MHz window in this rig.
- Two caveats:
  - The conflict counts depend on our **design-value** guards and on the sum-of-widths product
    model (`docs/rf/channel_plan.md` §1.1: computed, with no authoritative source). Nothing here
    was measured on air.
  - Many of the "conflicts" may be low-level products. The model counts the whole span and does
    not weight power.

### 3.3 Things the prototype exposed in RFutils (verified)

- `locked` frequencies carry no equipment data. To pin our carriers I had to pass them as radios
  whose tuning range is one frequency.
- The engine checks only that the centre is in range, so a 1.3 MHz carrier's edge can leave the
  range. Nothing in the catalog can express a WMAS TV-channel fit, and the variant
  ↔ mode coupling cannot be expressed either: Si4463 vs FG23 tuning had to become two plugins.
- `analyze()` cannot see per-radio data, so it cannot report width or tuning conflicts. It
  declares kinds that nothing emits.
- The equidistant grid path still uses the point check for locked carriers. It is left untouched
  in the prototype, and **it would need the model too**.

## 4. Policy check (if WE distributed RFutils)

The question is whether RFutils fits **our** plan as-is. It does not, mainly because of deploy.

| RFutils feature (verified in code) | Our plan | Status if we distributed it |
|---|---|---|
| **Deploy tab / `POST /api/program`**: computed frequencies sent over the LAN to Shure ULX-D/QLX-D/SLX-D/Axient receivers (`< SET n FREQUENCY ... >`) and Lectrosonics DSQD/Duet receivers (placeholder wire format). The operator binds channels and clicks; dry-run is the default | FC14 (network deploy to IEM transmitters only) | **Conflict.** It would have to be removed (not just hidden). PSM 1000 programming is IEM and fits FC14 |
| Scan import, scan thresholds, auto-exclusion | FC12 | **Not present** (grep: no scan code; the only "threshold" is a value inside the WWB `.shw` XML template). Any future upstream scan feature must be checked |
| TV exclusion | FC13 | Only hand-typed exclusion ranges and band presets. No distance ring, no station data |
| Zones | section 7.2 | `zone`/`inclusionGroup` exist only as file fields; the engine ignores them |
| Monitor | FC9 | Telemetry only. The monitor sends identify and metering reads (Sennheiser SSC, Lectrosonics), and its only Shure `SET` is `METER_RATE`. No automatic retune |
| Our policies: `.shw` generator reverse-engineered from WWB, Lectrosonics placeholder protocol | FC5, FC6 | We would not ship these ourselves. As upstream code, they are the author's choice |

**Recommendation (proposed): contribute upstream only.** Do not ship an RFutils build of our own
with features disabled:

- The Deploy-to-mic path is woven through `routes.ts`, the plugin `control` descriptors and the
  Deploy tab.
- A stripped build becomes a fork that must be re-audited against every release of a fast-moving
  codebase.
- An MIT fork conflicts with FC11's AGPL proposal.

## 5. Verdict, effort, risks

### 5.1 Is upstreaming realistic? (proposed answers)

- **Code structure: yes.**
  - The engine has one clear seam. The prototype's `ImModel` interface is ~50 lines and keeps
    the old behaviour as the default, with tests proving it.
  - The data model already has occupied width and per-mode provenance. Adding a -30 dB width and
    a WMAS class are optional fields.
- **Maintainer: yes, with care.**
  - He is responsive and careful (PR #30), and he values sourced numbers and tests, which is how
    we work.
  - The bus factor is 1, and the project is three months old and AI-written by its own
    statement.
  - The feature request template asks for "the job, not the solution", so open with the rig
    problem.
- **Licence: yes for TypeScript, no for the wasm.**
  - MIT accepts our TS contributions. Our copies stay ours: Jacob can relicense his own code.
  - `core/chanplan` is AGPL-3.0-or-later. Shipping it as wasm inside an MIT app would make
    RFutils' distributions AGPL. That is a non-starter for an MIT project and not something to
    ask for.
  - Options:
    - (i) port the width-aware check to TS under MIT. **Recommended.** It is ~250 lines.
      Golden vectors come from the Rust crate, which keeps the crate as the source of truth
      (FC3).
    - (ii) dual-license `core/chanplan` (or an `imd`-only crate) MIT/Apache-2.0 and offer the
      wasm.
    - (iii) keep the wasm as a user-installed plugin outside RFutils.

  For (ii), Jacob decides. It also brings a Rust step or a vendored binary into their npm-only
  CI, which their provenance-first posture would likely resist (**unverified** guess).
- **Building our tool on RFutils instead of FC1: no.**
  - **Out of RFutils' scope or direction today:** scan import with operator-marked exclusions
    (FC12), the US TV pick list from a bundled FCC dataset (FC13), US rule tables, deploy only
    to IEM transmitters (FC14), gated extension points (FC15-FC18) and AGPL (FC11).
  - **Already shipped by RFutils and outside our plan (FC14):** mic-receiver deploy.

### 5.2 Effort (proposed; our time, excluding review latency)

| Step | Effort |
|---|---|
| Issue / discussion first (draft in 5.4) | 0.5 day |
| PR 1: `ImModel` seam + optional `skirtBandwidthKhz` / `deviceClass` + tests (the prototype's engine/type changes, minus chanplan) | 1 day |
| PR 2: `rf/openstagerf.ts` device data. Better after the FG23 widths are measured on an analyser; today they are an RSSI sweep | 0.5 day |
| PR 3: TS width-aware IM model (sum-of-widths products, per-victim edge guards, 3T3O/2T5O/3T5O/2T7O) + golden vectors from `core/chanplan` | 3-4 days |
| PR 4: `analyze()` with per-radio data, emitting the declared `bandwidth-overlap`/`out-of-tuning-range` + product spans in the UI | 2-3 days |
| PR 5: placement rules (occupied edge in range, WMAS one-TV-channel fit, US Part 15/74 tables) | 2-3 days + data review |
| PR 6 (theirs to want): mixed-rig coordination in the UI (today one product per run) | 3-5 days |

Total: about **2-3 weeks** of our work, spread over however long a single maintainer takes to
review it.

### 5.3 Risks

- **Bus factor 1.** Fast churn (v0.4.3 to v0.5.0 in days). The project could stall or change
  direction.
- **The physics claim is ours and unverified on air.** The sum-of-widths product span is
  computed, not sourced. The maintainer will rightly ask for evidence, so lead with the
  arithmetic and the vendor quotes in `channel_plan.md` §1.1 and offer it as an opt-in model
  first.
- **Our device numbers are provisional:** the FG23 widths come from an RSSI sweep, and the
  Si4463 widths from a simulated mask. In their catalog they stay `derived`/`assumed`, with
  `verified: false`.
- **Licence drift:** if FC11 picks AGPL for our tool, MIT contributions are a deliberate gift.
  That is fine for the IM model and the device data, which we want everywhere.

### 5.4 Draft message to the author (NOT sent)

As a GitHub issue using their feature-request template, which asks for the job first:

> **Title:** Coordinating wideband (WMAS) carriers alongside narrowband mics: IM products need
> their width
>
> **What are you trying to do?** Coordinate a rig that mixes narrowband mics and IEMs (ULX-D,
> EW-DX, PSM 1000) with wideband digital IEM carriers about 1-2 MHz wide. We build an open
> WMAS IEM system (OpenStageRF), and we would rather our users coordinate in RFutils than in
> a tool of our own.
>
> **What do you do at the moment?** The engine treats every IM product as a single frequency
> and keeps it `imGuard` from each carrier centre. That is right for 200 kHz carriers. With a
> 1.3 MHz carrier in the set, the third-order product `2·f1 − f2` is about 2·W1 + W2 wide
> (3.9 MHz for two of them). So the engine passes plans where a product overlaps a mic, and
> mic products that land inside the wide carrier's channel but more than 50 kHz from its
> centre. In a local experiment, every 9-radio plan in 18-30 MHz windows had such overlaps,
> and some put a 1.3 MHz carrier across a 6 MHz TV channel edge.
>
> **What you have in mind (optional):** Three small, opt-in changes, each separable:
> 1. An `ImModel` interface around the existing IM check in `engine.ts`, with today's check as
>    the default. Behaviour is unchanged unless a caller passes another model.
> 2. Optional `skirtBandwidthKhz` (-30 dB width) and a WMAS class on `RfMode` /
>    `CoordinationRadio`, carried through `applyRfData` like the occupied width.
> 3. A width-aware model, where a product spans the sum of its sources' widths and each
>    receiver has its own guard, with tests. Plus our device data in `rf/` with provenance
>    marked `derived`, not `vendor-doc`.
>
> Happy to send these as small PRs, or to keep them in a fork if the direction doesn't fit.
> Would you take (1) first?
>
> **How often does this bite?** Every time a wideband carrier is in the plan.

(Before sending, Jacob must check two things: whether to name OpenStageRF publicly yet, and that
the message says nothing about the Deploy tab.)

## 6. Files and commands

- RFutils clone and prototype: `.../scratchpad/rfutils-fit`, branch `osrf-fit-prototype`
  (`ae4db48`), plus the patch `.../scratchpad/rfutils-osrf-fit-prototype.patch`.
- wasm build:
  - `cd .../scratchpad/chanplan-wasm-ws && cargo build --release --target wasm32-unknown-unknown -p chanplan-wasm`
  - The wrapper source is also in the RFutils branch at `packages/shared/wasm/chanplan-wasm/`.
- Comparison: from the clone root, `npm run build:shared && packages/server/node_modules/.bin/tsx scripts/osrf-compare.ts`.
  Output was saved to `.../scratchpad/osrf-compare.out`.
- Tests: `npm test` (402 pass), `npm run typecheck`, `npm run lint`.
- `.../scratchpad` = the session scratchpad of the agent that ran it (temporary, not kept).
