# Link profiles, radio profiles and switching between them (air format 3)

Branch `mode-profile-id`, 2026-10-14.  Decisions MP1-MP9; PLATFORM_PLAN D62 points here.
MP10 (2026-10-15, branch `codec-hf-ship`, D63): `standard`'s new codec under a new family, and
the `clear` link mode.  MP11 (PROPOSED, branch `one-codeword-ship`, not merged): one BCH
codeword per block for `standard` and `clear`, families 7 and 8 (and in a separate commit
`range` and `direct`, families 9 and 10).
MP12 (2026-10-17, branch `ship-nsc`): the rack's noise-shaped encoder keeps the families.
MP14 (PROPOSED, branch `standard-detect-all`, not merged): every bit under the one codeword,
families 14-17.
Tags: **[verified: host sim]** = a host test in this branch shows it; **[computed]** = arithmetic
from the format; **[unverified]** = nothing on hardware yet; **[design value]** = a chosen number,
not a measurement.  Nothing in this document has run on a radio.

## 0. What changed, in one paragraph

Air format 2 put a 2-bit link-mode id and a 2-bit layout id in every block descriptor and the
same in the beacon: four modes, four layouts, no room.  Format 3 gives every combination of link
mode (codec preset pair plus FEC) and carrier layout a **16-bit link-profile id** from a table that
both ends hold in firmware.  The **beacon** names the profile in force and, while a switch is
announced, the next one.  Each **block** carries only a **2-bit generation**: which of the
beacon's profiles the block is encoded with.  The rack announces a switch, waits a rack-local
hold, and switches at a period of its own choosing.  No switch time goes on air.  A pack switches
on the first two authenticated blocks of the new generation, 3 blocks (1.0 ms) after the rack in
the host sim.  **Radio profiles** (modulation, rate, block framing) are never named on air.  A
pack that loses the rack scans its own configured list of radio profiles and stays on one only
when a beacon verifies there.  A profile id the pack does not have mutes it and is reported as
"unsupported", with no crash and no guessing.  Rack and pack must be updated together:
`BEACON_VERSION` is now 3, and a format-2 pack reports the format-3 beacon as foreign and never
keys.

## 1. The options compared (the question asked)

Per block: 3000 blocks/s, so 1 bit per block is 3 kb/s, 0.3 % of a 1 Mb/s carrier **[computed]**.

| | (a) wide id in every block | (b) small per-block index, full descriptors in the beacon | (c) chosen hybrid |
|---|---|---|---|
| Per-block bits for "which profile" | 8 (profile id) or 16 | 2-4 | **2** (generation) |
| vs format 2's 4 bits | +4 / +12 bits = +12 / +36 kb/s (+1.2 / +3.6 %) | 0 / -2 bits | **-2 bits** (2 left reserved, zero) |
| Fits `standard` on two stereo mixes? | **No**: it uses 302 of the 304 payload bits, and bit 303 is the in-band control bit, which leaves 1 spare | yes | yes |
| Beacon size | unchanged (112 bits) | grows with the descriptor size (codec id, FEC, layout, version: ~2x 4 bytes, an estimate) | **144 bits** (two 16-bit ids) |
| Unknown future profile | the pack sees an id it lacks in every block | the pack may *decode* a descriptor it half understands | the pack sees an id it lacks: mute and report |
| Switch instant | the block | the block (index), or a schedule field | **the block**: no schedule field on air |
| Joining pack | knows the profile from any block, but still needs the beacon for key and salt | needs the beacon | needs the beacon (it does anyway) |

**Why not (a):** it does not fit the default mode, and it repeats 3000 times a second what the
beacon says ten times a second.  The only thing that changes per block is *when* a switch
happens, and that takes 1-2 bits.  **Why not full descriptors in the beacon (pure b):** a
descriptor is codec, FEC and layout fields a pack would have to interpret.  A table id keeps the
pack's decoder choices to combinations someone tested (Jacob, 2026-10-14: "a small id, the table
in firmware").  **Hybrid (c)** is (b) with the descriptor replaced by a table id: a small
per-block field plus a short beacon.

## 2. Decisions

### MP1. The registry is data with stable ids **[verified: host sim, `core/link_mode` tests]**

`osrf_link_mode::profiles::REGISTRY`: `LinkProfile { id: u16, mode: &LinkMode, layout: &[Width] }`.
The id's high byte is the **family** (the link mode) and the low byte is the **variant** (the
layout).  The sixteen 2026 profiles are `mode.id << 8 | layout id`, using the numbers the 2-bit
fields had: `standard` dual stereo = `0x0000`, `direct` dual stereo = `0x0200`, `range` single mono
= `0x0303`.  Link modes keep a local `LinkMode::id: u8` (0-3, the former `ALL` index, so stored
settings in `core/persist` keep their meaning).  **[Refined by MP10: the family is
`LinkMode::family`, which equals the id except for `standard` (id 0, family 5 since
2026-10-15) and `pcm` (id 5, family 6).]**  Layouts have stable ids in `layouts::REGISTRY`.
`0xFFFF` is never a profile.  **Growth:** a PCM or high-quality preset is a new `LinkMode`
(new family number) plus its `profiles::REGISTRY` rows; a 2 Mb/s layout is a new layout id plus
rows.  Neither needs a format change or a version bump.  An older pack sees an id it lacks and
mutes (MP6).  First of these: `pcm` (local id 5, family 6, profile 0x0602 on
`SINGLE_STEREO`, the PROVISIONAL ~2 Mb/s carrier; `docs/link/pcm_mode.md`).  Branch `pcm-link`
gave it id 4 / family 4 / 0x0402; `clear` took id and family 4 and `standard` family 5 the same
day (MP10), so `pcm` moved to the next free of each when both were merged (branch `next`,
2026-10-15).  Families in use: 0 retired, 1 `low_latency`, 2 `direct`, 3 `range`, 4 `clear`,
5 `standard`, 6 `pcm`.  The FEC is part of the link mode, not a separate field, so a pack never builds an
untested codec/FEC pairing.

### MP2. The beacon names profiles by 16-bit id (format 3) **[verified: host sim]**

```text
format 2: magic(1) version(1) fingerprint(3) salt(4) [crypto:2 layout:2 mode:4](1) tag(4)  = 14 B = 112 bits
format 3: magic(1) version(1) fingerprint(3) salt(4) [crypto:2 next:1 0:1 gen:2 0:2](1)
          profile(2) next profile(2) tag(4)                                                  = 18 B = 144 bits
```

`next` says whether the next-profile field is meaningful.  Its two bytes are sent anyway (zero),
because the in-band beacon has a fixed length (`BeaconBits` merges windows bit by bit).  With
8-bit ids the beacon would be 128 bits.  Jacob first asked for one byte; main relayed 16 bits
"unless Jacob says otherwise".  The costs are in §3.

### MP3. Each block carries a 2-bit generation, nothing else about its profile **[verified: host sim]**

Descriptor byte, format 3: `generation:2 | 0:2 | side info mix 0:2 | side info mix 1:2`.  It was
`mode:2 | layout:2 | side:2 | side:2`.  The generation counts the rack's profile switches mod 4
(boot = 0).  The beacon says which profile is generation `g` (current) and, while announced, `g+1`
(next).  A block whose generation is not the pack's own is re-checked under the plan of the
generation the beacon described.  Two such blocks in a row passing their tag (`MISMATCH_RUN`)
are `Outcome::PlanMismatch`, which the runtime now turns into `ControlEvent::PlanChanged`.
Before this branch the runtime ignored that outcome; only the beacon triggered a rebuild.  A
generation the pack cannot resolve is just a failed block, never decoded.  The two reserved bits
must be zero (a block with them set is never believed as another generation).  They could be
given back to the codecs later (+6 kb/s), but every bit offset in every plan would move, so this
branch leaves them.

**Why per-block bits are needed at all.**
1. Block-accurate switching: with no per-block mark, a pack could only find the switch by trying
   each failing block under the next plan, at extra CPU cost.  It could not tell two profiles of
   the same bit geometry apart at all: both tags pass, so it would decode with the wrong codec.
2. A pack that missed the announcement must not decode the new codec's bits with the old codec.
   The generation tells it the blocks are not its own.

A joining pack cannot decode before its first beacon in any case (the key and salt come from
it), so "decode before the beacon" is not a reason for more bits.

**Why 2 bits and not 1.** A generation number repeats after 4 switches (2 bits) or after 2
(1 bit).  The guard is MP7: a pack that heard nothing for `RECONFIRM_GAP` (3000 periods, 1 s)
waits for a beacon before trusting the generation.  The rack holds each switch `SWITCH_HOLD`
(1500 periods, 0.5 s).  Four switches take at least three holds (1.5 s) > 1 s, a compile-time
assert in `runtime/audio`.  With 1 bit, two switches take one hold (0.5 s) < 1 s, so a 1-bit
generation would need a much shorter `RECONFIRM_GAP`.  That would force a beacon wait after every
fade longer than ~0.3 s.

### MP4. Radio profiles are never named on air; packs scan their own list **[verified: host sim]**

`osrf_link_mode::radio::RadioProfile { id: u8, name, modulation, air_bits_per_second,
block_payload_bytes, provisional }`.  Two today:
- `si4463_dual_1m` (id 1): the `dual_gapless` carrier, 38-byte blocks.
- `fg23_4gfsk_2m` (id 2): **PROVISIONAL**, 80-byte blocks, numbers from the plan only, used by the
  tests and for the 2 Mb/s layouts to come.

The ids are local configuration keys.  No beacon field tells packs which modulation to switch
to.  So:

- **Rack:** the operator picks the radio profile (one profile per carrier, operator
  chosen).  `TxPump::schedule_switch(None, Some(radio), at)` announces *nothing* on air.  At
  period `at` the caller retunes with `Phy::set_radio_profile`.
- **Pack:** `osrf_audio_runtime::ProfileScan`.  Locked while good blocks come.  After
  `lock_timeout_us` (250 ms) with none, it tries the profile it was on (no retune), then each
  other profile of **its own configured list** in order (what the pack learned
  itself, never a list from the rack).  A candidate with no block within `sync_dwell_us` (10 ms)
  is dropped.  A candidate with blocks but no verified beacon within `verify_dwell_us` (250 ms)
  is dropped.  A candidate is kept **only on a verified beacon**.  Every retune goes
  to all of a pack's radios together, and the pack never transmits.
- **`Phy` trait:** new `radio_profile()` and `async set_radio_profile(id)`, both defaulted
  (`None` / `Err(Unsupported)`).  The simulator's PHY implements them: a frame is heard only on
  the radio profile it went out on.  **The Si4463 stream PHYs do not implement them** (the stub):
  they run one profile, and the rack logs the refusal.

**Rejected: "announce the radio profile, retune at period N".**  Radio profiles are never named
on air (above), and no switch time, delay or countdown goes on air.

### MP5. Link-profile (codec, preset, layout) switches: announce, hold, switch on the block **[verified: host sim]**

1. Rack: `TxPump::schedule_switch(Some((mode, layout)), radio, at)` validates that the profile is
   in the table and fits the block with the in-band bit.  The beacon's `next` becomes its id from
   the next beacon window (in-band windows are encoded whole, at their first period).
2. Rack: at `at` (the app uses `period + SWITCH_HOLD`, rack-local and never sent),
   `apply_switch()` swaps in the next generation's plan and the beacon names it as current.  The
   caller rebuilds the encoders from power-on and
   retunes if the switch has a radio profile.  The beacon goes on once per 100 ms: not sped up,
   and not timed to the audio.
3. Pack: the beacon's `next` goes into `Receiver::set_entries`.  At the switch, two blocks of the
   new generation pass their tag under its plan, giving `PlanChanged { profile, generation }`.
   The app rebuilds (`plan_for`, `RxAudio::replan`, a decoder for the new codec).  The receiver
   is muted from that event until the rebuild, because a block that verifies under the old plan
   proves nothing about its meaning.
4. Pack that missed the announcement: new-generation blocks are unknown, so they fail and it
   conceals.  The next verified beacon names the new profile as current, giving `PlanChanged`.

Historical measurements before MP13's stable-ID selection guard (plain `step`
path, clean air, `sim_switch.rs`). See MP13 for current mode-switch behavior:

| case | audio gap |
|---|---|
| `standard -> direct`, `direct -> range`, `range -> low_latency`, `low_latency -> standard`, announced | **3 blocks, 1.0 ms**, no garbage |
| announcement missed (every beacon bit lost from the announcement to 200 ms after the switch) | muted 248 ms: the 200 ms with no beacon, plus ~48 ms to the next whole window |

The arrival-driven (streaming, D49) pack path goes through the same `note_outcome_stats`, so it
gets the same event.  Its timing with a switch mid-stream is **[unverified]**: `sim_pack.rs`
carries no beacons and was not extended.

### MP6. An unknown profile mutes and is reported, once **[verified: host sim]**

A verified beacon whose current profile is missing from the table, or cannot be built or does
not fit (in-band bit, `MAX_BLOCK_BYTES`), mutes the receiver (`Receiver::set_blocked`,
`Outcome::Muted`, silence) and reports `ControlEvent::Unsupported { profile }` once per id.
`RxAudio::unsupported()` holds it; the app logs it and the pack UI shows "Unsupported 7f01" in
place of the rack line (`AudioStatus::unsupported_profile`).  When the rack moves to a profile the
pack has, it plays again.  Test: a rack announces and switches to id `0x7F01`; the pack decodes
nothing for 3 s, no sample above the bound, one event; back to `standard`, it plays again.  An
unknown *next* profile is simply not learned.  Muting is block-by-block on our own check;
nothing is counted or timed.

### MP7. Re-confirm after a long silence **[verified: host sim]**

Once the pack has had a beacon, a whole block arriving more than `RECONFIRM_GAP` (3000 periods)
after the previous one, or a period count that jumps back (a rack restart), mutes it until the
next verified beacon names the current generation.  This bounds the generation's wrap (MP3).
Packs that never had a beacon (the timing sim `sim_pack.rs`, which keys directly) are unaffected.
Cost: after an outage of more than 1 s, audio waits for a beacon, ~50-100 ms (48 ms in the test
below).  This is a mute, not a reset.

### MP8. In-band beacon bit order turns per window (format 3) **[verified: host sim]**

Growing the beacon's body to 112 bits put offset 100 inside the body.  The bench's loss injector
`OSRF_PACK_DROP_EVERY=100` (which keyed in 2.37 s on format 2, f41a04f6) would then lose the same
body bit in every window and never key.  Format 3 sends the magic and version (bits 0-15) in order
and the rest turned by 37 bits per window: `bit = 16 + (o - 16 + 37 w) mod 128` (`control::beacon_bit`).
A loss locked to the rack's clock now takes other bits each window.  Drop every 100th and drop
every 10th (which never keyed on format 2 either) both key in tests.  Keeping the magic and
version unturned keeps format 2's head start for a pack switched on in a window's first 16
periods: turning them too cost ~5 ms of mean keying in the sim.  Zero air cost.

### MP9. Versioning and compatibility

- **Air format = beacon version = 3.**  Any change to the beacon's length or field meaning, the
  descriptor's meaning or the in-band schedule bumps it.  A pack ignores a beacon of another
  version and reports `ForeignBeacon` (existing): "the rack's beacon is format 3, this
  firmware's is 2: update one of them".  Rack and packs are updated together.
- **No bump** for new profiles, link modes or layouts (data, MP1): forward-compatible by muting
  (MP6).
- Radio profiles are local config, so no format question arises.  A pack whose list lacks the
  rack's profile never finds it; this is the pack's configuration, and its UI shows "No rack".

### MP10. A codec change takes a new family: `standard` on `sb372hf_a`, and `clear` (2026-10-15)

Branch `codec-hf-ship`.  Jacob, after a blind listen (`docs/codec/hf_realloc.md`): `standard`'s
stereo codec becomes `sb372hf_a`, and `sb372hf_c` becomes a link mode of its own for where the
signal is good.

- **`standard` keeps local id 0 and gets family 5**: profiles `0x0500`-`0x0503`.  Family 0
  (`0x0000`-`0x0003`, `standard` on `sb372rs_m168`) is retired
  (`profiles::RETIRED_FAMILIES`) and never reused.  **Why a new id:** both codecs build the
  same block plan (31 bits a group, 5-bit resync field, A 8 + B 6 protected bits), so a pack
  of the other image passes every block (BCH and tag) and decodes it with the wrong codec:
  garbage, not silence (2 dB SNR, `osrf_audio` test
  `old_and_new_standard_share_the_plan_but_not_the_codec` **[verified: host test]**).  The
  profile id is the only field that can tell them apart, and MP1 says an id is never reused.
  With a new id an old pack sees `0x0500`, which it lacks, mutes and shows "Unsupported 0500"
  (MP6); a new pack meets an old rack's `0x0000` the same way **[computed from the two
  tables; MP6's mute is host-verified, an old/new image pair has not run on boards]**.
  Neither plays the other's audio; rack and packs are updated together, as for any format
  change.  No `BEACON_VERSION` bump: the beacon's format did not change (MP9).
- **The local id stays 0** so a stored setting (`core/persist`) and the rack menu's index keep
  meaning "standard", whatever its codec.  `LinkMode` now has `family` beside `id`: the id is
  the operator's choice, the family is what is on air.  A test asserts every profile's high
  byte is its mode's family, no two modes share a family, and no mode uses a retired one.
- **`clear`**: local id 4, family 4, profiles `0x0400`-`0x0403`; last in `ALL` (menu index 4),
  so the existing menu indices and stored settings keep their meaning.  `sb372hf_c` A
  [8,5,4,0] B [7,4,3,0], the same 978 kb/s on two stereo mixes, `Block45LowBand` with the
  same (7, 2) BCH: 15 protected bits a group instead of 14 (codeword data 77 -> 81 bits, same
  14 parity bits).  The longer codeword fails slightly more often: ~12 % more concealed groups
  at BER 3e-3 in the lab (5504 vs 4916, codec-lab `link`).  Its mono codec is `standard`'s
  (`sb192m_m168`), so its mono layouts carry the same bits as `standard`'s under another id.
- **Selected by the operator only.**  `clear` is a rack menu / control API / config
  (`link_modes = [...]`) choice like the other modes, switched by MP5 (announce, hold, switch
  on the block).  There is no pack-to-rack link, so the rack cannot know a pack's signal, and
  nothing switches between `standard` and `clear` automatically.
- **Historical switch gap, before MP13** `standard` <-> `clear`: 3 blocks (1.0 ms) each way, no garbage, like the
  other pairs (`codec_switch_waits_for_verified_mix_mapping`, which now runs both directions)
  **[verified: host sim]**.  `clear` and `standard` differ in their plans (15 against 14
  protected bits), but this is still the case the 2-bit generation exists for: a pack must not
  try one codec's blocks under the other's plan (MP3).
- **Garbage, measured:** old `standard` blocks decoded by the new `standard` and the reverse:
  all 600 blocks pass, 2.1 / 2.3 dB SNR on a tone, against 28.0 dB matched (the test above)
  **[verified: host test]**.

### MP11 (PROPOSED, not merged). One codeword per block: `standard` family 7, `clear` family 8

Branch `one-codeword-ship` (on `one-codeword` with `bch-fast` merged), 2026-10-15; the study and
its numbers are `docs/link/one_codeword.md`.  Not a decision until Jacob takes it.

- `standard` and `clear` put the descriptor, the tag and every mix's protected bits and resync
  field under **one** BCH(m 8, t 3) with 4 detection bits (28 parity bits a block, as the two
  (7, 2) or four (7, 1) codes they replace): the same 978 / 972 kb/s, the same 38-byte block,
  the same codecs, tag, resync fields and descriptor.  Only the parity bits change.
- **New families, as MP10:** the codeword grouping changes what a pack must do with the bits, so
  the profile id changes: `standard` keeps local id 0 and takes family 7 (`0x0700`-`0x0703`),
  `clear` keeps local id 4 and takes family 8 (`0x0800`-`0x0803`).  Families 5 and 4 are
  retired (`profiles::RETIRED_FAMILIES` = [0, 4, 5]) and never reused.  An old pack meets
  `0x0700` / `0x0800`, lacks them, mutes and shows "Unsupported" (MP6); a new pack meets an old
  rack's `0x0500` / `0x0400` the same way **[computed from the tables; MP6's mute is
  host-verified, an old/new image pair has not run on boards]**.  Rack and packs update
  together.  No `BEACON_VERSION` bump (MP9): the beacon's format is unchanged.
- The one-mix layouts (`0x0702`, `0x0703`, `0x0802`, `0x0803`) put the same bits on air as
  before (one codeword either way; `air_golden` digests equal to `0x0502`, `0x0503`, `0x0402`,
  `0x0403` **[verified: host test]**), but take the new ids with their mode.
- **Separate commit on the same branch (take it or leave it): `range` family 9, `direct`
  family 10**, one codeword in the bits the 1 Mb/s block leaves free (`OneCodeword::Fill`; the
  slot is sent whole, so they cost no air time): `range` one BCH(m 9, t 7) (and 8 detection bits
  on two stereo), `direct` one BCH(m 9, t 3) and 4 detection bits.  More parity than the per-mix
  codes (71 / 63 and 31 bits against 48 / 56 and 16 / 28), not only regrouped; families 3 and 2
  retired.  The one-mix layouts keep their codes and bits (golden digests equal to
  `0x0302`/`0x0303`, `0x0202`/`0x0203`).

### MP12 (ship-nsc's MP11). An encoder-only change keeps the family: the shaped encoder (2026-10-17)

Branch `ship-nsc`.  Jacob, after the `ns_cheap` blind listen: the rack encodes `standard`'s and
`clear`'s stereo mixes with band 0's noise shaped (`sb372hf_a_nsc` / `sb372hf_c_nsc`,
`docs/codec/ns_cheap.md`).  Unlike MP10 nothing on air changes: the shaper only chooses which
codes the encoder sends; the stream format, the block plan, the decoder and its state updates
are `sb372hf_a`'s / `sb372hf_c`'s.  So **no new id or family**: `standard` stays family 5 and
`clear` family 4, `stereo_name` stays `sb372hf_a` / `sb372hf_c`, and the shaped preset is a
separate field, `LinkMode::stereo_shaped`, read only by the rack (`LinkMode::encoder_codec`).
A pack of any image plays a shaped rack and a shaped rack's packs play a plain one; there is
nothing to pair or announce.  A test asserts each shaped preset equals its mode's stereo preset
but for the encoder-only `ns_*` fields (`osrf_link_mode` `shaped_encoders_code_the_stereo_codecs_stream`),
and the air golden (`air_golden.rs`, the plain encoder) is unchanged; the shaped encoder's blocks
pass a plain receiver and decode in the pack's fixed-point decoder (`osrf_audio`
`shaped_encoders_decode_on_a_plain_pack`) **[verified: host test]**.  Mono mixes, `low_latency`,
`range` and `direct` keep their plain encoders (not listened to shaped).  A later change that
touches the decoder (as `_nsl`'s step table would) is MP10's case: a new family.

### MP13. Stable mix identity across layout edits (2026-10-22)

**Source/software tests only; not installed or streaming-bench verified.** This
refines MP5's receiver selection and supersedes its historical 3-block audio-gap
figures when a pack has learned or restored a stable mix ID. The wire format,
profile IDs, generation bits and beacon/labels rates are unchanged.

A reorder formerly changed the feed/IDs immediately, leaving a pack on its old
position until verified labels arrived. The old test checked eventual recovery
and explicitly allowed another mix in that interval. The new path is:

1. An operator layout edit calls `TxPump::schedule_layout_switch(mode, layout, at)`.
   This uses MP5, but forces a generation advance even for an unchanged profile.
   At `apply_switch`, the caller changes feed/IDs together and rebuilds codecs.
   The switch period stays rack-local; no new on-air fields or faster control rate.
2. A pack with a kept ID blocks selection on replan until verified labels from a
   window begun after the local transition observation resolve that ID. Previously
   verified windows cannot release it. The accepted-window floor advances, including
   across period wrapping. Beacons alone cannot resolve mix identity.
3. If that ID is absent/inactive, the pack waits for its return or the user's next
   pick. It neither plays the replacement at the old position nor searches another
   carrier. Verified operator move/follow remains the existing separate mechanism.
4. A move to a position of another width reports `MixMoved` and stays blocked until
   `mix_decoder_ready()` acknowledges the destination decoder. The app also sends
   mode and width atomically to its decoder core; the core rebuilds before its next
   job and discards old decoder snapshots. Informational events or repeated labels
   cannot lose that pending handoff or release it early.

This is a validity check on the user's selection, not a new
error-rate mute algorithm: per-block checks, loss envelope, diversity decision,
reset policy and carrier choice remain unchanged. It does not
clear additional mixed-width RF/profile deployments or automatic placement.

Tradeoff: a mode switch also waits for labels because a verified profile does not
prove position identity. In `codec_switch_waits_for_verified_mix_mapping`, all six
clean-air transitions at the test's fixed switch offset resume after588blocks
(196ms), versus the old3-block result. The assertion bounds the wait by a labels
window's wait plus span and normal re-arm; corrupted/missing labels can extend it.
Level/mute changes do not use this path. Seamless format changes are not claimed.

`sim_labels::mix_ids` checks each step's decoded ID, same-profile reorder,
repeated generation wrap, changed layouts, absence/reactivation, stale windows,
beacons without current labels, both mixed-width directions and delayed decoder
acknowledgement. It also asserts that the streaming receiver cannot speculate
while selection is unresolved. These are whole-block/control simulations, not an
end-to-end streamed-transition timing qualification. Native executor/transport/
storage wiring remains pending. Both rack and packs must be updated and tested
before enabling live layout edits; old pack firmware lacks this guard.

## 3. Numbers

**Beacon** **[computed]** (one window per 300 periods = 100 ms, in band: no air time of its own).

| | bits | labels bits per cycle (of 300) | labels refresh |
|---|---:|---:|---|
| format 2 | 112 | 188 | 224 bits in 2 cycles, every 10 s |
| format 3, 8-bit ids | 128 | 172 | unchanged |
| format 3, 16-bit ids (built) | 144 | 156 | unchanged |

The beacon's repeat time is unchanged (100 ms in band).  The ids add 32 bits per window (8-bit
ids would add 16).

**Keying time** **[verified: host sim]**: a pack switched on at 60 offsets into the rack's stream,
time to the first verified beacon.  Same harness on both trees: the base run used a copy of
db2d39ea, and the 128- and 144-bit rows pad that copy's beacon.

| beacon | mean | max |
|---|---:|---:|
| format 2, 112 bits (db2d39ea) | 81.8 ms | 130.0 ms |
| 128 bits (8-bit ids; padded base) | 87.2 ms | 135.3 ms |
| 144 bits (16-bit ids; padded base, no turned order) | 92.5 ms | 140.7 ms |
| **format 3 as built** (144 bits, turned order) | **92.3 ms** | **140.7 ms** |

So 16-bit ids cost ~+10.5 ms mean and +10.7 ms max against format 2; 8-bit ids would cost about
half that.  The bench's 2.2 s from boot to keyed is mostly not the beacon **[unverified which
part]**.

**Radio-profile switch** **[verified: host sim, with a modelled radio]**: the rack switches 1 ->
`n`, where `n` comes last in the pack's order.  The sim's radio needs a modelled 2 ms to retune
**[design value]** and finds sync instantly, so these are the protocol's share only.

| list size | per wrong profile | switch -> audio back | last good block -> beacon verified | right profile: retune -> beacon verified (mean / max) |
|---:|---:|---:|---:|---:|
| 2 | 12 ms | 262.7 ms | 312.0 ms mean, 361.0 max | 51.3 / 100.3 ms |
| 4 | 12 ms | 283.3 ms | 331.4 ms mean, 380.3 max | 50.1 / 99.0 ms |
| 8 | 12 ms | 324.7 ms | 370.2 ms mean, 428.7 max | 47.6 / 106.0 ms |

The 250 ms lock timeout dominates.  Audio comes back before the beacon locks the scan, because a
radio-only switch keeps the generation and the key.  A pack that was out for the whole of a
combined codec and radio switch (out 1.4 s past it, so MP7 applies) played 48.3 ms after the fade
ended.

## 4. Implemented vs stubbed

| | state |
|---|---|
| Profile/layout/radio-profile registries, 16-bit profile ids | done (`core/link_mode`) |
| Beacon format 3, turned in-band order | done (`core/audio::control`) |
| 2-bit generation in the descriptor, receiver entries, mute | done (`core/audio`) |
| Rack scheduled switch (`schedule_switch` / `switch_due` / `apply_switch`), `SWITCH_HOLD` | done (`runtime/audio`); the rack app's `LinkMode` command now uses it |
| Pack follow (`PlanChanged` from beacon or blocks), `Unsupported`, re-confirm | done (`runtime/audio`, `apps/audio_link`, pack UI line) |
| `ProfileScan` state machine | done, host-tested; **not wired into the apps** (one radio profile on the Si4463 today) |
| `Phy::set_radio_profile` | trait default + simulator; **stub (refuses) on the Si4463 stream PHYs** |
| Rack command for a radio-profile switch | **not added** (nothing to switch to on the Si4463 build) |

**What the FG23 PHY will need:**
1. Implement `set_radio_profile(id)`: load that profile's modem configuration and block framing
   (payload bytes, symbol rate) and restart RX/TX with nothing on air from the old profile after
   the call.
2. Implement `radio_profile()`.
3. Report how long a retune takes, so `ScanConfig::sync_dwell_us` can be set from a measurement.
4. On the pack, take the retune on both radios together.
5. Hand up a block as soon as sync is found, which feeds `ProfileScan::on_block`.

The pack app then runs `ProfileScan` beside the audio task and gets a radio-profile list in the
profile TOML.  `MAX_BLOCK_BYTES` (64) and `MAX_MIXES` (4) bound the 2 Mb/s layouts until they are
raised.

## 5. Design constraints checked

- Radio profiles never on air (MP4).  Profile ids name codec and layout, never a modulation.
- One link profile per carrier, operator chosen.
- The profile id says what format 2's mode and layout fields said, for one carrier only.
- The two-way packs, TDD uplinks and the OFDM 1U find the mode by blind detection; those
  products **cannot reuse this field**.  It is for this one-way narrowband downlink.
- No switch time on air; the rack's hold is local and never
  sent.  Packs switch on the blocks (MP5) or on losing the carrier (MP4).
- Beacon rate unchanged; switches are not timed to the audio.
- The pack never transmits, retunes both radios together, scans its own list,
  and accepts only a verified beacon.
- The keystream does not depend on the profile (key, salt and period only).
- Control stays in band.
- The decoder is rebuilt from power-on on a profile change.
- Nothing is substituted in the receive path.  The beacon merge's fill of the magic and
  version from the format (f41a04f6, kept here) covers bits that were not received, not
  received bits that were replaced, and the tag is checked after it.
- **No uplink of any kind** (Jacob, 2026-10-14).

## 6. Bench plan (radio profiles on the Si4463 bench radios; Jacob flashes, agents cannot)

The Si4463 has a second usable profile already in the repo: the `narrow` carrier (4-GFSK 330
ksym/s, index 0.25, `tables::gfsk4_330k_124k_30m`, 24-byte blocks, one stereo mix).  It differs
from `dual_gapless` (4-GFSK 495.0 ksym/s, `gfsk4_495k0_187k_30m`, 38-byte blocks) in rate and
framing.  Two configs added on this branch build (**[verified: compile only]**):
`teensy41_rack_si4463_narrow` and `teensy41_pack_si4463_narrow_proto`.  `narrow` still sends its
beacon in place of audio blocks (no in-band control), which is fine for a bench and is not a
shipping carrier.  Note: both ends must run format-3 firmware from this branch.

**B1. Rejection and baseline (no new firmware).**  Images:

```
cargo xtask build teensy41_rack_si4463_studioadc      # profile A rack (dual_gapless)
cargo xtask build teensy41_rack_si4463_narrow         # profile B rack
cargo xtask build teensy41_pack_si4463_div_tlv_proto  # profile A pack (perfboard)
cargo xtask build teensy41_pack_si4463_narrow_proto   # profile B pack (perfboard)
# each: the ELF is target/thumbv7em-none-eabihf/debug/audio_teensy; make the .hex as for the
#   bench_20261014 images (e.g. objcopy -O ihex; not checked here)
# rack: tools/teensy_flash.sh <rack>.hex ; pack: tools/teensy_reboot.py <pack port> <pack>.hex
# (copy the real osrf-keys.toml into the worktree first; the branch built against the example)
```

Run the four pairings, 5 min each, logging the pack's 20 s lines:
- A/A and B/B are the baselines: keyed time from boot, decoded, bad tags.  If B/B does not play,
  `narrow` on the Teensy is itself new, and that is a finding before any switching.
- A-rack/B-pack and B-rack/A-pack must never key.  Record the deframer's sync locks, frames, bad
  tags and `ForeignBeacon` lines per minute.  This is the false-sync rate a scanning pack meets
  on a wrong profile, and it sets `sync_dwell_us`.

**B2. Retune cost and sync time (needs a small bench hook, not on this branch).**  A pack knob,
e.g. `OSRF_PACK_RETUNE_EVERY=<ms>`, that reloads the radio's modem table and re-arms RX on the
same profile.  Log the SPI time for the table load (288 bytes, 28 records on `narrow`) and the
times from START_RX to the first deframer sync, the first whole block and the first block that
passes its tag.  These are the numbers the sim models as 2 ms + 10 ms.

**B3. A switch end to end (needs firmware).**  `set_radio_profile` on the Si4463 stream PHY
(table load plus switching between `DUAL_470_GAPLESS` and `NARROW_470` framing), `ProfileScan`
wired into the pack app with a list in the profile TOML, a rack command for the radio profile,
and the matching link-profile switch: dual stereo cannot ride on `narrow`, so the switch is
codec plus radio, `standard` dual stereo -> `standard` single stereo.  Measure the rack switch to
audio back on the pack for lists of 2 (and longer lists padded with unreachable profiles), and
compare with §3.

## 7. Tests (host)

`runtime/audio/src/sim_switch.rs`:
- `codec_switch_waits_for_verified_mix_mapping`
- `codec_switch_with_the_announcement_missed_mutes_until_the_beacon`
- `radio_profile_switch_the_pack_follows_by_scanning`
- `a_pack_out_during_a_profile_switch_reacquires_by_scanning`
- `an_unknown_profile_mutes_and_is_reported`
- `keying_time_with_the_format_3_beacon`
- `scan_time_by_list_size`

`runtime/audio/src/profile_scan.rs`: three unit tests.  `core/audio`: beacon format 3, turned
order, generation mismatch (known vs unknown), muted receiver.  `core/link_mode`: registry ids.
`core/ui`: the unsupported line.

### MP14 (PROPOSED, not merged). Every bit under the one codeword: families 14-17 (2026-10-24)

Branch `standard-detect-all`; the study is `docs/link/detect_all.md`.  Not a decision until
Jacob takes it on the bench.

- `standard`, `clear`, `high_quality` and `max_quality` put **every** codec bit under the
  block's one codeword (`OneCodeword::FillAll`), where families 7, 8, 11 and 12 covered only the
  low band(s) and sent the rest bare.  The codecs and codec bits do not change; the parity takes
  the bits the block leaves (two stereo `standard`: one BCH(m 9, t 3) + 2 detection bits, 29 of
  the 38-byte slot's bits, where family 7 had (8, 3) + 4 over 138 bits).  A row whose per-mix plan
  fits the `narrow` block (one stereo mix, one or two mono) fills that block instead.  Every row
  fits the radio profiles and `narrow` as before, and `[M; 2k]` fits wherever `[S; k]` does.
- **New families, as MP10/MP11:** `standard` 14 (`0x0E00`-), `clear` 15, `high_quality` 16,
  `max_quality` 17; families 7, 8, 11, 12 retired (`profiles::RETIRED_FAMILIES`).  Rack and every
  pack update together: an old pack mutes on `0x0Exx` (MP6) and a new pack on `0x07xx`
  **[computed from the tables; not run on boards]**.  No `BEACON_VERSION` bump.
- `standard` and `clear` now share a block layout (same bits a group, all protected), so a
  block of the other generation's profile verifies under the old plan's tag.  The receiver now
  conceals any block whose tag passes with another generation's descriptor (it used to decode
  it, skipping the side info, as a 1-in-256 collision) and checks it under its own plan
  (`Receiver::take_end`; `sim_switch::codec_switch_waits_for_verified_mix_mapping`'s `standard ->
  clear` case caught it) **[verified: host test]**.

### MP15 (PROPOSED, branch `bench-candidate`, not merged). `max_quality` family 18: the 360 kb/s mono (2026-10-25)

Jacob approved taking two codec bits a group off `max_quality`'s mono (`docs/link/detect_all.md`
§5, "Codec bits or mutes on the full rows"; declined for `standard`, `clear` and
`high_quality`).  The mono is `sb360maxm` ([10,8,7,5], 30 bits a group; the lab's
`sb384maxm_b2`), the stereo `sb768rs_m168` unchanged.  A codec change is a new family (MP10):
`max_quality` keeps local id 7 and takes family 18 (`0x1200`-`0x120a`); family 17 is retired
(`profiles::RETIRED_FAMILIES`).  `[M, M]` BCH(m 9, t 4) + 1 over 266 data bits (17: (9, 2) + 3
over 282); `[M]` (8, 6) + 3 (17: (8, 5) + 3); `[S]` and the ~2 Mb/s rows keep their codes.
Every row fits the radio profiles it fitted before **[verified: host test]**.  Rack and every pack
update together: a family-17 pack mutes on `0x12xx` (MP6) **[computed; not run on boards]**.

### MP16 (PROPOSED, branch `bench-candidate`, not merged). The 8-bit sync word: families 19-23 (2026-10-25)

Jacob approved the air-overhead study's 8-bit sync word (`docs/link/air_overhead.md` §2.3 on
branch `air-overhead`).  The `dual_gapless` carrier's block is now sync 0xC2 (8 bits, 1 error
tolerated once locked) + header 8 + 39 payload bytes + guard 2 (`osrf_stream::DUAL_994K_S8`,
still 330 bits a block); `radio::SI4463_DUAL_1M` carries 39 bytes.  `FillAll` / `Fill` give the
8 bits to every 1 Mb/s block's codeword, so every mode whose 1 Mb/s plans grew takes a new family:
`standard` 14 -> 19, `clear` 15 -> 20, `max_quality` 18 -> 21, `range` 9 -> 22, `direct` 10 -> 23
(the old ones retired).  `high_quality` (16), `low_latency` (13) and `pcm` (6) keep their
families: their plans did not change.  No `BEACON_VERSION` bump: the framing itself separates the
generations (a 16-bit-sync pack never locks to the new carrier, nor a new pack to the old one), and
the families keep a pack from decoding another generation's plan **[verified: host test for the
plans and fits; the cross-generation lock-out computed, not run]**.

## Low latency mono revision (D74, 2026-10-22)

Current Low latency has local id1 and air family13. The mono member changes
from `sb192m_t8` (192 kb/s) to `sb180m_t8` (180 kb/s): the highest 18–24 kHz
subband changes from three to two bits, with the other bands, filter, predictor,
detection and stereo codec unchanged. Four mono fit with in-band control.
Family1 is retired and never reassigned. Historical family1 golden vectors are
retained; family13 has new vectors. Unsupported profiles mute, requiring
compatible updates at both ends. Existing opaque stored profiles are preserved,
not silently migrated.

Presentation uses mono1/stereo2 capacity units; exact wire validation remains.
Old Range nine-unit rows retain their air ids/decodability but new offered rows
are limited to eight units on the provisional 2 Mb/s carrier.
