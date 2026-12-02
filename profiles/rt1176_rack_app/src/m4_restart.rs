// SPDX-License-Identifier: AGPL-3.0-or-later
//! The M4 restarted when it dies (its panic or HardFault handler's `ready = 3`, its loop's beat
//! stopped, or a restarted M4 not reaching its loop), audio untouched.  The rules (when, and how
//! often) are `osrf_rt1176_ipc::restart`'s, host-tested; this task feeds them every 100 ms and
//! does the restart.  Its own task, its code in OCRAM ([`Cold`], build.rs `OCRAM_CODE`).
//!
//! **A restart** ([`restart`]), all of it in this cooperative executor between the audio's
//! turns: no slice of work longer than [`SLICE_US`] before a yield (the longest is logged), no
//! critical section, nothing of the audio's, the radio's, the I2S's or the ADCs' touched, and
//! nothing streamed through this core's data cache: the M4's memory is not cacheable here
//! (`m4::rack_m4_uncached`), and the M4's images are read from the NOR (cached: it evicts the
//! audio's lines) only when its memory no longer matches them.  The first version copied the
//! whole 271 KB from the NOR every time, through the cache, in 512-byte slices of up to 138 us:
//! 24 radio port underruns and 3 capture blocks lost at each restart (bench, 2026-10-26).
//! 1. The NOR's lock ([`crate::nor_flash::lock`]): the M4's images are read from it, and no
//!    settings write may run meanwhile (the M7 is the NOR's only writer; the M4 never writes it).
//! 2. The M4 stopped (`m4::again::park`): its reset asserted and its reset slice reset into a
//!    parking `wfi` loop in the shared block, so none of its code runs from here.
//! 3. Its Ethernet MAC reset (`http-api`): no receive DMA into its OCRAM slice while the code
//!    there is replaced (the M4's own start resets it again).
//! 4. What the M4 owns in the shared block or may have left half done: `ready`, the panel's
//!    `connected`, its layout tag, its panic text (logged first), the NOR gate's M4 flag (it
//!    may have died inside a NOR read), `running`, the bench fault, and its network status
//!    (`net`).  Kept: the ADC flags (the inputs' gate, `i2s_in`), the control rings (each index
//!    is stored after the bytes it publishes: a dead producer leaves nothing torn, and the M4
//!    reads its own index back from the block), the M7's settings records, the panel mailbox
//!    (idle: a running job excludes a restart), the log ring (the rack's USB is the M7's).
//! 5. Its code TCM image and OCRAM code hashed where they are and compared with their hashes
//!    taken when this task started (the M4 had just been started from verified copies, and
//!    never writes them); only a region that differs, or every region when the last restart
//!    did not reach the M4's loop, is copied again from the NOR and read back.  The web UI's
//!    SDRAM copy (read-only to the M4) CRC-checked and copied again only if it fails.
//! 6. `warm` set (the restarted M4 leaves the PCM1863s alone: they run on, set up by the first
//!    start) and the M4 released from its code TCM as at boot (`m4::again::release`).
//!
//! **Bench** (`m4-fault-test`, off by default): `OSRF_RACK_M4_FAULT=panic|hang` (default
//! panic) and `OSRF_RACK_M4_FAULT_AFTER_S` (default 30) at build: that long after each start
//! of the M4 reaches its loop, this task asks it for the fault (`ipc::Restart::fault`).
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};

use embassy_futures::yield_now;
use embassy_time::{Instant, Timer};
use osrf_rt1176_ipc::{self as ipc, restart::{Snapshot, Verdict, Watch, Why}};

use crate::{m4, time};

/// The longest piece of work between two turns of the executor (it ends at the first 64-byte
/// step past this).
const SLICE_US: u32 = 20;
/// The longest the M4's reset may take before the restart gives up (measured 4-16 us).
const PARK_WAIT_US: u32 = 5_000;
/// Bytes per step inside a slice.
const STEP: usize = 64;

/// Set at boot: the M4's memory is not cacheable for this core (`m4::rack_m4_uncached`).
pub static UNCACHED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The hashes of the M4's code TCM image and OCRAM code as they are in its memory
/// ([`m4::again::sum_more`]).
#[derive(Clone, Copy, PartialEq, Eq)]
struct Sums {
    code: u32,
    ocram: u32,
}

async fn sums(longest: &mut u32) -> Sums {
    let (code, at) = m4::again::code();
    let c = sum(at, code.len(), longest).await;
    let o = match m4::again::ocram() {
        Some((img, at)) => sum(at, img.len(), longest).await,
        None => 0,
    };
    Sums { code: c, ocram: o }
}

/// [`m4::again::sum_more`] over `len` bytes at `at`, in slices.
async fn sum(at: usize, len: usize, longest: &mut u32) -> u32 {
    let mut h = m4::again::SUM_START;
    let mut off = 0;
    while off < len {
        let t = time::now_us();
        while off < len && time::now_us().wrapping_sub(t) < SLICE_US {
            let n = STEP.min(len - off);
            h = m4::again::sum_more(h, (at + off) as *const u8, n);
            off += n;
        }
        *longest = (*longest).max(time::now_us().wrapping_sub(t));
        yield_now().await;
    }
    h
}

/// A panel job or an update owns the M4 or the host stream: no restart (`ipc::restart`).  An
/// update only waiting for its confirmation does not (the confirmation comes through the M4).
fn excluded() -> bool {
    #[cfg(feature = "fw-update")]
    let panel = crate::pico_update::busy();
    #[cfg(not(feature = "fw-update"))]
    let panel = false;
    panel || !ipc::shared().panel.idle() || crate::staged::confirmed().is_some() || crate::update::claimed()
}

fn snapshot() -> Snapshot {
    let sh = ipc::shared();
    Snapshot {
        ready: sh.control.ready.load(Acquire),
        beat: sh.control.beat.load(Acquire),
        running: sh.restart.running.load(Acquire) == 1,
        excluded: excluded(),
    }
}

#[embassy_executor::task]
pub async fn task() {
    Cold(run()).await
}

/// A future polled from OCRAM: the executor's generic task poll inlines the task's body into
/// ITCM otherwise (the settings store's `Cold`, `rack_names.rs`).
struct Cold<F>(F);
impl<F: core::future::Future> core::future::Future for Cold<F> {
    type Output = F::Output;
    #[inline(never)]
    #[link_section = ".osrf_cold.m4_restart"]
    fn poll(self: core::pin::Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> core::task::Poll<F::Output> {
        // SAFETY: projecting the pinned future never moves it
        unsafe { self.map_unchecked_mut(|this| &mut this.0) }.poll(cx)
    }
}

async fn run() {
    let mut watch = Watch::new();
    // the M4's code as it was started (module comment, step 5)
    let mut longest = 0;
    let t = time::now_us();
    let reference = sums(&mut longest).await;
    defmt::info!(
        "M4 restart watch: code hashes {=u32:#010x} {=u32:#010x} taken in {=u32} us (longest slice {=u32} us); the M4's memory {=str} for this core",
        reference.code,
        reference.ocram,
        time::now_us().wrapping_sub(t),
        longest,
        if UNCACHED.load(Relaxed) { "not cacheable" } else { "CACHEABLE (fewer than 16 MPU regions): restarts stream through the data cache" }
    );
    // a restart released at (ms), until the M4 is back in its loop
    let mut back: Option<u64> = None;
    // instrumentation: the audio counters at the last check, and after a release the counters
    // then and the checks still to log (the M4's own start: back in its loop, +1 s, +3 s)
    let mut prev = Audio::now();
    let mut after: Option<(u32, u64, Audio, u8)> = None;
    #[cfg(feature = "m4-fault-test")]
    let mut bench = Bench::new();
    loop {
        Timer::after_millis(100).await;
        let now = Instant::now().as_millis();
        let s = snapshot();
        let audio = Audio::now();
        if let Some((n, at, base, step)) = after {
            let due = match step {
                0 => back.is_none(),
                1 => now - at >= 1_000,
                _ => now - at >= 3_000,
            };
            if due {
                defmt::warn!(
                    "M4 restart #{=u32} after the release, {=str} ({=u64} ms): audio: underruns +{=u32}, i2s overruns +{=u32}, reader restarts +{=u32}, skipped +{=u32}",
                    n,
                    ["back in its loop", "+1 s", "+3 s"][step as usize],
                    now - at,
                    audio.underruns.wrapping_sub(base.underruns),
                    audio.overruns.wrapping_sub(base.overruns),
                    audio.i2s_restarts.wrapping_sub(base.i2s_restarts),
                    audio.skipped.wrapping_sub(base.skipped)
                );
                after = if step >= 2 { None } else { Some((n, at, base, step + 1)) };
            }
        }
        if let Some(at) = back {
            if s.ready == 1 && s.running {
                defmt::warn!("M4 restart #{=u32}: back in its loop {=u64} ms after the release", watch.count(), now - at);
                back = None;
            }
        }
        #[cfg(feature = "m4-fault-test")]
        bench.poll(now, &s);
        match watch.check(now, &s) {
            Verdict::Ok => {}
            Verdict::Recovered(why) => {
                defmt::warn!("M4 came back by itself before its held restart ({=str}); no restart", why.text());
            }
            Verdict::Held { why, at_ms } => {
                defmt::error!(
                    "M4 down: {=str}; restart #{=u32} held {=u64} ms by the rate limit (at most 3 a minute, backoff 1..64 s after restarts that did not hold for 1 min)",
                    why.text(),
                    watch.count() + 1,
                    at_ms - now
                );
                log_panic();
            }
            Verdict::Restart(why) => {
                let n = watch.count() + 1;
                defmt::warn!(
                    "M4 restart #{=u32} the 100 ms before it: audio: underruns +{=u32}, i2s overruns +{=u32}, reader restarts +{=u32}, skipped +{=u32}",
                    n,
                    audio.underruns.wrapping_sub(prev.underruns),
                    audio.overruns.wrapping_sub(prev.overruns),
                    audio.i2s_restarts.wrapping_sub(prev.i2s_restarts),
                    audio.skipped.wrapping_sub(prev.skipped)
                );
                // a restart that did not reach the loop: copy everything next time
                let force = back.is_some();
                restart(n, why, &s, &reference, force).await;
                watch.restarted(Instant::now().as_millis());
                back = Some(Instant::now().as_millis());
                after = Some((n, Instant::now().as_millis(), Audio::now(), 0));
                #[cfg(feature = "m4-fault-test")]
                bench.restarted();
            }
        }
        prev = audio;
    }
}

/// The audio's counters (the radio port's underrun words, the I2S receive overruns, its
/// reader's restarts and skipped words): what a restart phase cost the audio, if anything.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Audio {
    underruns: u32,
    overruns: u32,
    i2s_restarts: u32,
    skipped: u32,
}

impl Audio {
    fn now() -> Audio {
        use core::sync::atomic::Ordering::Relaxed as R;
        Audio {
            underruns: crate::flexio2::FlexIoTx::stats().1,
            overruns: crate::i2s_in::OVERRUNS.load(R),
            i2s_restarts: crate::i2s_in::RESTARTS.load(R),
            skipped: crate::i2s_in::SKIPPED.load(R) as u32,
        }
    }
}

/// One restart's phases (instrumentation): for each, its end time from the restart's start,
/// its longest slice between two yields, and the audio counters at its end; logged once per
/// restart, a line per phase, with the counters' change over the phase.
struct Probe {
    t0: u32,
    last: Audio,
    longest: u32,
    /// The longest slice of the whole restart.
    max: u32,
}

impl Probe {
    fn new() -> Probe {
        Probe { t0: time::now_us(), last: Audio::now(), longest: 0, max: 0 }
    }

    /// End of `phase`.
    fn mark(&mut self, n: u32, phase: &str) {
        let a = Audio::now();
        defmt::warn!(
            "M4 restart #{=u32} phase {=str}: ends at {=u32} us, longest slice {=u32} us; audio: underruns +{=u32}, i2s overruns +{=u32}, reader restarts +{=u32}, skipped +{=u32}",
            n,
            phase,
            time::now_us().wrapping_sub(self.t0),
            self.longest,
            a.underruns.wrapping_sub(self.last.underruns),
            a.overruns.wrapping_sub(self.last.overruns),
            a.i2s_restarts.wrapping_sub(self.last.i2s_restarts),
            a.skipped.wrapping_sub(self.last.skipped)
        );
        self.last = a;
        self.max = self.max.max(self.longest);
        self.longest = 0;
    }
}

fn log_panic() {
    let mut buf = [0u8; 128];
    if let Some(t) = ipc::shared().panic_text(&mut buf) {
        defmt::error!("M4 panic text: {=str}", t);
    }
}

/// The M4 restarted (module comment).
async fn restart(n: u32, why: Why, s: &Snapshot, reference: &Sums, force: bool) {
    let sh = ipc::shared();
    defmt::error!(
        "M4 restart #{=u32}: {=str} (ready {=u32}, beat {=u32}); panel and network down until it is back; audio carries on",
        n,
        why.text(),
        s.ready,
        s.beat
    );
    log_panic();
    let t0 = time::now_us();
    let mut probe = Probe::new();
    let _nor = crate::nor_flash::lock().await;
    // the M4's image is read from this image's link window: the slot B remap in place (slots.rs)
    crate::slots::reassert();
    probe.mark(n, "NOR lock");
    // parked, polled between turns (no wait inside one); nothing of the M4's memory or its
    // MAC is touched unless the park is confirmed: an access to a core still under reset could
    // hang this core's bus (and the watchdog reset the rack), worse than a dead M4
    let tp = time::now_us();
    m4::again::park();
    let parked = loop {
        if let Some(st) = m4::again::parked() {
            break Some(st);
        }
        if time::now_us().wrapping_sub(tp) > PARK_WAIT_US {
            break None;
        }
        yield_now().await;
    };
    let park_us = time::now_us().wrapping_sub(tp);
    probe.mark(n, "park");
    let Some((scr, stat)) = parked else {
        defmt::error!(
            "M4 restart #{=u32}: its reset did not end within {=u32} us; its memory and MAC left alone, the M4 stays stopped until the next try",
            n,
            PARK_WAIT_US
        );
        return;
    };
    #[cfg(feature = "http-api")]
    {
        // SAFETY: ENET_1G's control register; its clock is on (enet_prep), the M4 that uses it is
        // stopped
        let enet = unsafe { &*crate::ral::enet_1g::ENET_1G };
        enet.ECR.write(enet.ECR.read() | crate::ral::enet_1g::ECR::RESET::mask);
    }
    probe.mark(n, "MAC reset");
    // what the M4 owns or may have left half done (module comment)
    let c = &sh.control;
    c.ready.store(0, Release);
    c.connected.store(0, Release);
    sh.m4_layout.store(0, Release);
    sh.m4_panic_len.store(0, Release);
    sh.nor.m4.store(0, Release);
    sh.restart.running.store(0, Release);
    sh.restart.fault.store(ipc::fault::NONE, Release);
    // SAFETY: the M4's status words (it is stopped; the M7 only reads them for the log)
    unsafe { core::ptr::write_bytes(core::ptr::addr_of!(sh.net) as *mut u8, 0, core::mem::size_of::<ipc::net::Net>()) };
    yield_now().await;
    probe.mark(n, "shared block");

    let now = sums(&mut probe.longest).await;
    probe.mark(n, "code hashes");
    let (code, at) = m4::again::code();
    let mut ok = true;
    let mut copied = 0;
    if force || now.code != reference.code {
        ok &= copy(code, at, &mut probe.longest).await;
        copied += code.len();
    }
    probe.mark(n, "code TCM copy");
    if let Some((img, at)) = m4::again::ocram() {
        if force || now.ocram != reference.ocram {
            ok &= copy(img, at, &mut probe.longest).await;
            copied += img.len();
        }
    }
    probe.mark(n, "OCRAM code copy");
    // the web UI's files: read-only to the M4, so normally intact
    let mut ui = "none";
    if let Some((img, at, crc)) = m4::again::ui() {
        ui = "intact";
        if !crc_ok(at, img.len(), crc, &mut probe.longest).await {
            ui = "copied again";
            let _ = copy(img, at, &mut probe.longest).await;
            if !crc_ok(at, img.len(), crc, &mut probe.longest).await {
                ui = "BAD after a new copy";
                ok = false;
            }
        }
    }
    probe.mark(n, "web UI check");
    if ok {
        sh.restart.warm.store(n, Release);
        sh.restart.count.store(n, Release);
        cortex_m::asm::dsb();
        m4::again::release();
    }
    drop(_nor);
    probe.mark(n, "release");
    let took = time::now_us().wrapping_sub(t0);
    if ok {
        defmt::warn!(
            "M4 restart #{=u32}: released after {=u32} us (code hashes {=str}{=str}: {=usize} bytes copied from the NOR and read back; web UI {=str}; longest slice {=u32} us; park {=u32} us, SCR {=u32:#x} STAT_M4CORE {=u32:#x})",
            n,
            took,
            if now == *reference { "unchanged" } else { "CHANGED" },
            if force { ", the last restart did not reach the loop: all copied" } else { "" },
            copied,
            ui,
            probe.max,
            park_us,
            scr,
            stat
        );
    } else {
        defmt::error!(
            "M4 restart #{=u32}: a copy did not read back (web UI {=str}); the M4 stays stopped until the next try",
            n,
            ui
        );
    }
}

/// `src` (the NOR) to `dst` (the M4's memory) a slice at a time, each step cleaned to the
/// memory (a no-op where it is not cacheable) and read back; true if all of it read back.
async fn copy(src: &'static [u8], dst: usize, longest: &mut u32) -> bool {
    // SAFETY: this core's SCB, for cache maintenance of the ranges written here
    let mut cp = unsafe { cortex_m::Peripherals::steal() };
    let mut ok = true;
    let mut off = 0;
    while off < src.len() {
        let t = time::now_us();
        while off < src.len() && time::now_us().wrapping_sub(t) < SLICE_US {
            let chunk = &src[off..(off + STEP).min(src.len())];
            let d = (dst + off) as *mut u8;
            // SAFETY: the M4's memory (its code TCM, its OCRAM slice, the SDRAM UI copy: the
            // callers' ranges, `m4::again`), the M4 stopped
            unsafe { core::ptr::copy_nonoverlapping(chunk.as_ptr(), d, chunk.len()) };
            cp.SCB.clean_invalidate_dcache_by_address(d as usize, chunk.len());
            cortex_m::asm::dsb();
            // SAFETY: read back what was copied
            ok &= (0..chunk.len()).all(|j| unsafe { core::ptr::read_volatile(d.add(j)) } == chunk[j]);
            off += chunk.len();
        }
        *longest = (*longest).max(time::now_us().wrapping_sub(t));
        yield_now().await;
    }
    ok
}

/// The SDRAM copy at `at` against `crc`, a slice at a time.
async fn crc_ok(at: usize, len: usize, crc: u32, longest: &mut u32) -> bool {
    let mut c = !0u32;
    let mut off = 0;
    while off < len {
        let t = time::now_us();
        while off < len && time::now_us().wrapping_sub(t) < SLICE_US {
            let n = STEP.min(len - off);
            c = m4::again::crc32_more(c, (at + off) as *const u8, n);
            off += n;
        }
        *longest = (*longest).max(time::now_us().wrapping_sub(t));
        yield_now().await;
    }
    !c == crc
}

/// The bench's fault on request (module comment).
#[cfg(feature = "m4-fault-test")]
struct Bench {
    /// When the current start reached its loop (ms), and whether the fault went out for it.
    looping_at: Option<u64>,
    asked: bool,
}

#[cfg(feature = "m4-fault-test")]
impl Bench {
    const FAULT: u32 = match option_env!("OSRF_RACK_M4_FAULT") {
        Some(v) if v.len() == 4 && v.as_bytes()[0] == b'h' => ipc::fault::HANG,
        _ => ipc::fault::PANIC,
    };
    const AFTER_MS: u64 = match option_env!("OSRF_RACK_M4_FAULT_AFTER_S") {
        Some(v) => crate::flexio2::parse_u32(v.as_bytes()) as u64 * 1000,
        None => 30_000,
    };

    fn new() -> Bench {
        defmt::warn!(
            "m4-fault-test: the M4 is asked to {=str} {=u64} s after each start reaches its loop",
            if Self::FAULT == ipc::fault::HANG { "hang" } else { "panic" },
            Self::AFTER_MS / 1000
        );
        Bench { looping_at: None, asked: false }
    }

    fn poll(&mut self, now: u64, s: &Snapshot) {
        if self.asked || s.ready != 1 || !s.running {
            return;
        }
        let at = *self.looping_at.get_or_insert(now);
        if now - at >= Self::AFTER_MS {
            defmt::warn!("m4-fault-test: asking the M4 to {=str}", if Self::FAULT == ipc::fault::HANG { "hang" } else { "panic" });
            ipc::shared().restart.fault.store(Self::FAULT, Release);
            self.asked = true;
        }
    }

    fn restarted(&mut self) {
        self.looping_at = None;
        self.asked = false;
    }
}

/// Restarts this boot, for the stats line.
pub fn count() -> u32 {
    ipc::shared().restart.count.load(Relaxed)
}
