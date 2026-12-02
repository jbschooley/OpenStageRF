# Why the M7 sometimes kept USB after an update (2026-10-15)

**Symptom.** After some USB updates the new image's first boot left USB on the M7 (port
"imxrt_log"; the M7's status line said `M4: ... USB configured 0, host rate 0`). It looked tied to
updates served by `ns_app` (b89441e1). Bench logs: `~/osrf_soak/bench_20261016_rt1176_1k/`,
`~/osrf_soak/bench_20261016_rt1176_nsc/`.

## Cause

**Verified from the code and the logs:** the old image's M7 writes the fallback note just before
the update's reset. The M4 being slow to start, stale IPC state and USB state are not involved.

1. The M7 only keeps USB at boot when `m4::take_fallback()` finds `FALLBACK_MAGIC` at
   0x202B_FFFC, the last word of the shared OCRAM block. OCRAM keeps it through a warm reset.
   Only `supervise()` writes it, just before the M7 resets the chip.
2. On the update-safety branch at 1e1647ad, `m4::Supervisor::check` timed the M4's stall from
   its **last beat**. The stall check was skipped only while `m4_update == FLASHING`.
3. The M4 does not beat while it writes an update. `update::write_staged` posts `FLASHING`. It
   then makes one ROM erase call for the whole image, programs it page by page and verifies it,
   all outside the main loop. After that it posts `FLASH_OK`, polls USB for 0.5 s and resets the
   chip.
4. As soon as `FLASH_OK` replaces `FLASHING`, the beat counts as stale for the whole length of
   the write. If the write took more than 2 s (`STALL_US`), the M7's next `supervise()` decides
   "the M4's loop stopped for 2 s". It writes the fallback note and resets the chip after a
   0.3 s log flush, which is before the M4's own reset at 0.5 s.
5. The new image boots, finds the note and keeps USB on the M7 for that one boot. The bench
   image never logged the fallback line, which is why the reason was not visible.

**The reset's fingerprint.** SRC SRSR is 0x0800_0002 (M7_REQUEST bits 1 and 27) on every boot
that fell back. After an M4-written update where the M4's own reset ended it, SRSR is
0x0002_0800 (M4_REQUEST bits 11 and 17).

| image written | served by | bytes | next boot | SRSR at that boot |
|---|---|---|---|---|
| probe_a | ns_app's M4 | 134 036 | M4 USB | not captured |
| probe_b | probe_a's M4 | 137 196 | M4 USB | not captured |
| cap_f1 | probe_b's M4 | 215 972 | **M7 kept** | 0x0800_0002 |
| cap_b | cap_f1's M7 updater | 224 916 | M4 USB | not captured |
| cap_b2 | cap_b's M4, cap_b's M7 hung (no `supervise()`) | 225 756 | M4 USB | not captured |
| cap_b3 | cap_b2's M4, M7 in the bench loop | 227 236 | **M7 kept** | 0x0800_0002 |
| cap_b4 | cap_b3's M4 after a power cycle (cap_b3's M7 had hung before) | 227 724 | M4 USB | not captured |
| ns_app | cap_b4's M4 | 95 456 | M4 USB | **0x0002_0800** |
| cap_b5 | ns_app's M4 | 227 740 | **M7 kept** | 0x0800_0002 |
| ns_app | cap_b5's M7 updater | 95 456 | M4 USB | 0x0800_0002 (the M7 updater's reset) |
| nsc_cap | ns_app's M4 | 214 564 | **M7 kept** | 0x0800_0002 |

**Why it looked like "served by ns_app".** That was a coincidence of image sizes. The bench
images (≥ 214 KB) were the long writes, and most of them were written by ns_app's M4. ns_app
itself is 95 KB, a short write, so restoring it never fell back. The two bench-served updates
that gave the M4 USB had no live `supervise()`: cap_b's M7 was hung, and cap_b3's M7 had
probably hung too (inferred for cap_b3). M7-served updates never involve the supervisor.

**Inferred, not measured:** the 2 s line falls between 137 KB (fine) and 214 KB (fell back).
This matches typical W25Q128FW timings (about 45 ms per 4 KiB erase and 0.4 ms per page, so
roughly 80 KB/s, giving 1.7 s and 2.7 s). The datasheet figures are from memory and the write
was never timed on the board. The "~41 KB/2.7 s" in the old `FLASHING_US` comment does not fit
the restores that did not fall back.

**The same bug could have bricked the board.** A `FLASH ERR` at steps 5-7 after a write longer
than 2 s would have made the M7 reset a chip whose NOR has no bootable image. The same goes for
a write of over 60 s. Neither has happened on the board.

## State that survives the reset (checked, not the cause)

- **SRC SCR, the M4's reset and boot address.** Every fallback boot logged
  `scr_before: 0, copy_ok: true, alive_after_us: Some(192), m4_layout` = `LAYOUT`. The M4 was
  held through the reset, the M7 rewrote GPR0/1 and the image copy, and the M4 came up in
  192 µs (the M7 waits up to 100 ms). The M4 then ran at 198 MHz, beating. It only lacked
  `cmd::USB`.
- **Shared block.** `Shared::init` zeroes it before the release. Only the fallback note (and now
  its reason word) lives outside `Shared`, on purpose.
- **USB controller and PHY.** On the fallback boots the M7 set USB up from scratch and
  enumerated normally. The M4 never touched USB (`host rate 0`).
- **MU.** Not used: both cores poll.
- **Caches and TCM.** The copy is cleaned and read back (`copy_ok`). The M4 runs with its caches
  off.
- **Hand-over timing.** The M4 is alive 192 µs after its release, which is well inside the
  100 ms wait and the 10 s configure limit. Nothing in the M4 waits on anything the M7 does
  late.

## Fix (branch `rt1176-handoff-fix`, from `rt1176-update-safety`)

The supervisor's rules are now in `osrf_rt1176_ipc::supervise`, a pure state machine with host
tests (`cargo test -p osrf-rt1176-ipc --target aarch64-apple-darwin`, 12 tests). One of them
models the old rule and reproduces the bench result: a fallback after a write of more than 2 s,
none after a shorter one.

- The M4 counts as alive if its beat **or its update-event count** changed in the last 2 s.
- `FLASH_OK` is never a fallback. The M4 resets 0.5 s later. If it has not done so after 3 s,
  the M7 resets **without** the note, since the image is verified.
- From the first `FLASHING` until a `FLASH_OK`, nothing resets. A stall, a panic or a write of
  over 60 s is logged once as stuck. Resetting at that point could only brick the board.
- Otherwise the old rules stand: no host configuration within 10 s, an M4 panic or a 2 s stall
  means fall back.
- The fallback note now carries a reason code (0x202B_FFF8). Every boot that keeps USB logs
  `dual core: this boot keeps USB on the M7 (the last one reset because: <reason>)`. The bench
  image logs it as well, every pass.

Not changed: the M4 itself, the shared layout (`LAYOUT` is the same, so an old M4 image is
compatible), and the 10 s "no host" fallback. That last one still resets a board that boots
with no USB host attached, once, about 15 s after boot. A product build will need to decide
about it (DUAL_CORE_PLAN, next steps).

**Porting.** Cherry-pick the commit onto `rt1176-rack-hdr-safe` and `rt1176-cap-nsc2`. Both
contain update-safety and touch the same files only lightly. The **old (sending) image** is the
one that has to carry the fix: an update written by an unfixed image can still fall back once.

## Bench test

1. Bring a fixed normal image onto the board through the M7 path, so that whatever the current
   image's supervisor does cannot matter. Either write it inside the 5 s boot window (port
   "imxrt_log"), or write it, power-cycle once and confirm `M4 USB configured 1`.
2. From that fixed image, through the M4 (port "OpenStageRF RT1176 (M4)"), write a **large**
   image of about 214 KB or more: the fixed bench build (`--features capacity-bench`, 193 KB
   here) is close. A larger build such as the cap_b images rebased on this fix is better,
   because it is clearly over the 2 s line.
3. The new boot should show: the port coming back as the M4's (not "imxrt_log"), `M4: ... USB
   configured 1`, `boot: SRC SRSR 0x00020800` (the M4's reset, not the M7's 0x08000002), and no
   `this boot keeps USB on the M7` line.
4. Repeat 2-3 three times or more (the old code fell back every time, 5 of 5, for writes of
   214 KB or more), then restore ns_app or the fixed normal image through the M4 and check the
   same lines.
5. Optional check of the old bug: from an **unfixed** image, write a ≥ 214 KB image through the
   M4. The fixed image that boots should log `the last one reset because: the M4's loop stopped
   for 2 s` if the old image wrote a reason. An old image writes no reason word, so the line
   reads "no reason recorded" (or garbage) and SRSR is 0x08000002.

## Bench results (2026-10-15, VisionSOM-RT1176 on VisionCB)

**Measured.** Log and captures: `~/osrf_soak/bench_20261016_rt1176_handoff/` (`log.txt`,
`update_*.txt` with every updater line timestamped, `*_run.txt` decoded). The port was found by
its USB descriptor each time (vendor 0x5824, product 0x27dd, name "OpenStageRF RT1176 (M4)" or
"imxrt-log").

Images:

- `app_05f94204.bin`: the fixed normal image (this branch at 05f94204), 96 004 B, CRC fe150afc.
- `capfix2.bin`: the large image. It is `rt1176-cap-nsc2` (be48c3ee) with 05f94204
  cherry-picked, plus the next commit here, built with `--features capacity-bench` (branch
  `rt1176-cap-nsc2-handoff` at bd628f30). It is 228 444 B, CRC f177c4b3. That next commit makes
  the bench repeat the M4's status line, SRSR and the fallback line every 10 s. The pass-start
  lines go out right after the hand-over, before a host can open the M4's new port, so without
  it the first large boot (`capfix`, the same build without the repeat, 228 252 B) showed the
  M4's port but no SRSR.

"Write" is the time from the M4's `RECEIVED` to `FLASH OK` (erase, program, verify), taken from
the host's timestamps.

| step | written | by | bytes | write | next boot: port / M4 USB configured / SRSR / "keeps USB on the M7" | result |
|---|---|---|---|---|---|---|
| 2 | app | ns_app's M4 (unfixed) | 96 004 | 1.07 s | M4 / 1 / 0x00020800 / none | pass |
| 1a | capfix | app's M4 | 228 252 | 2.65 s | M4 / not captured / not captured / none | port only |
| 1b | capfix2 | capfix's M4 | 228 444 | 2.74 s | M4 / 1 / 0x00020800 / none | pass |
| 1c | app | capfix2's M4 | 96 004 | 1.14 s | M4 / 1 / 0x00020800 / none | pass |
| 2a | capfix2 | app's M4 | 228 444 | 2.64 s | M4 / 1 / 0x00020800 / none | pass |
| 2b | app | capfix2's M4 | 96 004 | 1.24 s | M4 / 1 / 0x00020800 / none | pass |
| 3a | capfix2 | app's M4 | 228 444 | 2.62 s | M4 / 1 / 0x00020800 / none | pass |
| 3b | ns_app | capfix2's M4 | 95 456 | 1.09 s | M4 / 1 / 0x00020800 / none | pass |
| old bug | capfix2 | ns_app's M4 (unfixed) | 228 444 | 2.59 s | **imxrt-log / 0 / 0x08000002 / "no reason recorded"** | fell back, as predicted |
| restore | app | capfix2's M7 updater | 96 004 | 1.07 s (sent in 2.4 s) | M4 / 1 / 0x08000002 (the M7 updater's own reset) / none | pass |
| 4a | capfix2 | app's M4 | 228 444 | 2.62 s | M4 / 1 / 0x00020800 / none | pass |
| 4b | app | capfix2's M4 | 96 004 | 1.12 s | M4 / 1 / 0x00020800 / none | pass |

- **Measured:** the large writes take 2.6-2.7 s and the 95-96 KB writes 1.07-1.24 s. Both sides of
  the old 2 s line are now measured, not inferred.
- **Measured:** five large writes from fixed images (1a, 1b, 2a, 3a, 4a) never fell back. Four
  of them showed the M4's reset (0x00020800); 1a showed the M4's port only. The same large
  image, written by the unfixed ns_app, fell back again (SRSR 0x08000002, M4 USB configured 0).
  The fixed image that booted logged `the last one reset because: no reason recorded`, which is
  expected because the old image writes no reason word.
- On every app boot: halves/s 1000 and codec up on attempt 1. One `halves/s 1001` second
  appeared on ns_app's boot at step 3b.
- The board was left running `app_05f94204` (step 4b), written by the M4.

## The rack image (M7 only) and the updater stress test (2026-10-15, later)

Logs: `~/osrf_soak/bench_20261016_rt1176_more/` (`log.txt`; `stress/summary.tsv` and one
`update_*.txt` / `boot_*.txt` per update).

**The rack-on-the-headers image** (`rt1176-rack-hdr-handoff`: `rt1176-rack-hdr-safe` + this
fix, README conflict only) does not start the M4 and does not use `osrf_rt1176_ipc`, so the fix
does not change it (same binary) and it has no supervisor that could reset during a write: its
M7 updater stops FlexIO2, disarms RTWDOG3 and writes with interrupts masked [code]. On the
board: written through the fixed app's M4 (1.8 s write), rewritten through its own M7 (184 KB,
1.8 s), and the fixed app written back through a rack build's M7 (1.1 s); each booted
[measured]. Its own findings (SDN's pad reads low, a diagnostic build that boot-looped) are in
RACK_HEADERS.md on that branch.

**Stress test** (`tools/rt1176_update_stress.py`, branch `rt1176-cap-nsc2-handoff` 3e32ddd4):
30 round trips between `app_05f94204` (96 004 B) and `norcyc2` (228 748 B, CRC 3a682128: the
audio app with `--features nor-cycle`, the M4's NOR test off for 90 s from the bench's start,
then 20 s on / 30 s off). Every update went through the M4 of the running image.

| | writes | FLASH OK | header to READY | transfer | write |
|---|---|---|---|---|---|
| app → norcyc2 (app's M4, no NOR test) | 30 | 30 | 2.3-37.8 s, median 17.8 | 0.15-0.20 s | 2.54-2.61 s |
| norcyc2 → app, odd rounds (test never on this boot) | 15 | 15 | 0.08-4.5 s | 0.07-0.08 s | 1.00-1.03 s |
| norcyc2 → app, even rounds (test on, then just off) | 15 (+30 BUSY) | 15 | (same range) | (same) | (same) |

- **No FLASH ERR in 60 writes** [measured]: every one FLASH OK with the image's CRC; every boot
  came back with the port as the M4's, `USB configured 1`, SRSR 0x00020800, no "keeps USB on the
  M7" line, no ERROR or panic line; every app boot 1000 halves/s and the codec up on attempt 1.
- **BUSY works** [measured]: in each even round the first two attempts during the on window got
  BUSY (30 in all, nothing staged or written) and the third was taken, about 0-3 s after the
  test switched off (estimated from the 10 s status lines; the M4's switch-off was not
  timestamped against the host). With the test on, the M4 ran at ~143 loops/s with steps of up
  to 85 ms (its status line).
- **FLASH ERR 7 not reproduced.** The incident's condition (an update arriving while the test
  was on) can no longer occur: BUSY refuses it. "Leftover state right after the test" was
  exercised 15 times without a failure, so that cause is unlikely but not excluded, and the
  original cause stays unknown [unverified].
- **Header to READY on the M4's port is slow and variable**: 2.3-37.8 s when the app's M4
  served it, 0.06 s on an M7's port. Opening the M4's port alone took 0.0 / 8.8 / 26.7 s in
  three tries (pyserial on macOS, nothing else holding it). Cause not looked into (inferred: the
  M4 answers the CDC open's control requests late, or the log backlog it sends first). Not a
  safety problem (the 5 s READY wait starts after the open), but a host tool should allow for
  it.
