# Pack S telemetry compatibility

The Teensy pack emits **S version 7**, magic `0x53540007`: 21 little-endian u32 words,
84 bytes, wrapped in the existing defmt `S[...]` log. Version 6 Pico records remain unchanged.
No on-air packet, audio processing or counter increment/reset semantics change.

Words use zero-based indexes. Version 7 keeps every version 6 field in place except:

| Word | Version 7 Teensy | Version 5/6 Pico |
|---|---|---|
| 18 | Output PLC loss onsets, cumulative (`DAC_PLC[0]`) | I2S spikes L/R, packed u16 |
| 19 | Output PLC wholly/partly concealed blocks, cumulative (`DAC_PLC[1]`) | I2S framing slips / checked words, packed |

The Teensy formerly emitted zeros in words 18/19. New firmware changes its magic so older
decoders that validate supported magics reject version 7 instead of misreading PLC as I2S spikes.
`tools/pack_stats.py` accepts versions 1–7, gates the new interpretation on version 7, and reports
PLC as unavailable (`None` in parsed records) for older versions. Other external capture parsers
must add version 7 explicitly; matching record length alone is insufficient. V7 requires 84 bytes.
The command-line summary appends the **last cumulative values**, not a sum across records.

## F v1: framing counters (2026-10-25, `bench-candidate`)

Once a second after the S record the Teensy pack logs `F[...]`: 18 little-endian u32 words, 72
bytes, magic `0x46520001`, then the S record's uptime (ms), then radio A's and radio B's
`osrf_phy_si446x_stream::FRAMING` (each radio's deframer, cumulative since boot): fresh locks,
relocks on the remembered grid, unlocks, sync-failed blocks (sync word over its tolerance while
locked: dropped), slips, false locks (an unlock before the lock's period confirmed), blocks
without a period, ring overruns.  For the 8-bit sync word's bench tests
(`docs/link/air_overhead.md` §2.8): relocks against fresh locks after fades, the slip rate,
false locks.  `tools/pack_events.py` prints their changes.  S v7 is unchanged.

## Counter definitions

`Plc::conceal` and `Plc::conceal_rest` increment the existing `PlcStats` fields. `losses` counts
entry into a new concealment episode (`self.lost == 0`), not every concealed block. `lost_blocks`
counts each PLC-filled block, including a block whose beginning already played and only its
remaining groups are concealed. Mute-style output PLC increments the same counters; it need not
be literal zero/silent frames throughout. These are counts of PLC operations, not captured
waveform measurements or a tally of how many replacement groups reached the physical DAC.

`DacSide::step` exposes its `PlcStats`; `apps/audio_link::pack_dac_side` copies them to `DAC_PLC`
after each step. These atomics describe the split-DAC-side pipeline; with DAC_SPLIT disabled
they are not populated and zero does not establish absence of PLC in another path. The logging task loads those atomics without resetting them. They start at zero
on boot and retain the existing u32 counter behavior. Compute deltas within one boot; reboot
resets counters. Loads/stores are independent relaxed atomics, not a transactional pair: a record
can catch one field before the other updates. The 20-second human log also shows these totals
and the last pitch lag (samples; mute style does not compute a new pitch).

Keep these separate from existing fields:

- **S5 `misses`:** interval `PACK_DAC.concealed`, incremented when a due period is absent from
  the DAC queue. Output PLC may fill such a whole block, or fill the tail of a present block
  without this queue-miss counter increasing.
- **S7 `late_started`:** legacy decoder name for interval `WHOLE_ENTRY_N[0]+[1]`, full-block
  entries into the DAC queue. It is not a deadline-miss count. Checked whole-block playback
  naturally raises it about once per decoded block.
- **S10/S11:** existing audio/receiver concealed/lost counters from `PACK_COUNTS`, not output PLC.
- **S16/S17:** interval late groups and partial takes, unchanged.
- **SAI silent frames:** output-ring silence/prefill counter, not all faded/interpolated PLC samples.

The original R1 bench reported concealed block tails without increases in S5/S10/S11. This
instrumentation exposes the separate output PLC counts needed to investigate that observation;
it does **not** rerun that experiment or establish that the earlier events were audible.
