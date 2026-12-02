//! Bench: the walk trace.  Per second, the lowest RSSI the radio sampled, the periods the DAC
//! concealed and the deframer's lock losses, for the last 30 minutes, in RAM the firmware
//! does not clear at boot (`.uninit`).  A power-off loses it, and so do a probe reset and a
//! reflash (2026-10-02: both left the words random; probe-rs's reset appears to power the
//! RAM down, and the flash loader runs from RAM); a watchdog or software reset should keep
//! it (unverified).  An attach (`probe-rs attach`) leaves the pack running.  A walk away from the probe is read back
//! by attaching once (`probe-rs attach`, no reset) and waiting for the next dump: every
//! [`DUMP_EVERY_S`] the whole trace goes out as `W[...]` records, a few at a time so the
//! RTT writer never blocks the executor for long, decoded by `tools/walk_trace.py`.
//! Reading memory with `probe-rs read` instead attaches and detaches each time, and every
//! detach stalls the pack for a moment (heard as a drop, 2026-10-02).
//!
//! With `super::WALK_EXT` (the Teensy pack) each second also has a second word: the lowest RSSI
//! of radio A and of radio B apart, and the periods played from radio B's copy, dumped as `WX`
//! records after the `W` ones (the `W` entry's RSSI stays the lowest of either radio).  The
//! Teensy pack also saves the trace to its flash and prints the last boot's copy as `WS` / `WSX`
//! records (`walk_flash.rs`).  The Pico's format is unchanged (no `WX`).
//!
//! The Teensy pack also keeps 2.5 hours, not 30 minutes, and a third word a second (`ext2`,
//! dumped as `WY` / `WSY` records): the silent blocks (decoded, not lost, peak at most
//! `osrf_audio_runtime::QUIET_PEAK`: digital silence from the rack), the blocks the output
//! concealment filled, and the gated takes; its entry's bits 26..30 hold the receiver's reconfirm
//! mutes.  Decoded by `tools/walk_trace.py`.

use core::mem::MaybeUninit;
use core::sync::atomic::{compiler_fence, Ordering};

/// Seconds kept: 30 minutes; 2.5 hours with `super::WALK_EXT` (the Teensy pack, ~105 KB a copy
/// in OCRAM: the live log and the flash save's snapshot).
pub const SECONDS: usize = if super::WALK_EXT { 9000 } else { 1800 };
/// Seconds of per-radio words (and of `ext2`): all of them with `super::WALK_EXT`, none without.
pub const EXT: usize = if super::WALK_EXT { SECONDS } else { 0 };
/// "WALK"; "WALY" with the per-radio and `ext2` words (an image of the other kind starts a new
/// trace; "WALX" was the 30-minute layout without `ext2`).
pub const MAGIC: u32 = if EXT > 0 { 0x5741_4C59 } else { 0x5741_4C4B };
/// Entry bits: RSSI (dBm + 200, 0 = no sample) in 0..8, concealed periods in 8..20 (at most
/// 3000 a second, capped at 4095), lock losses in 20..26 (capped at 63), the pack's first
/// second after a boot at 30, a written entry at 31 (0 = no record that second).
/// Per-radio word bits (`EXT`): radio A's lowest RSSI (dBm + 200, 0 = no sample) in 0..8, radio
/// B's in 8..16, periods played from radio B's copy in 16..28 (capped at 4095), written at 31.
/// With `EXT` the entry's bits 26..30 are the receiver's reconfirm mutes (capped at 15), and
/// the `ext2` word: silent blocks in 0..12, output-concealed blocks in 12..24 (each capped at
/// 4095, of 3000 a second), gated takes in 24..32 (capped at 255); the entry's bit 31 says
/// whether it was written.
const WRITTEN: u32 = 1 << 31;
const BOOT: u32 = 1 << 30;

#[repr(C)]
pub struct Log {
    pub magic: u32,
    /// Boots seen with this log intact.
    pub boots: u32,
    /// The trace's second to write next; the entries kept are the `SECONDS` before it.
    pub next: u32,
    pub entries: [u32; SECONDS],
    pub ext: [u32; EXT],
    pub ext2: [u32; EXT],
}

#[unsafe(link_section = ".uninit.osrf_walk")]
static mut LOG: MaybeUninit<Log> = MaybeUninit::uninit();

/// The state the stats task keeps between records.
pub struct Walk {
    /// The trace's second of this boot's uptime 0.
    base: u32,
    /// The entry being gathered: its uptime second and its fields.
    sec: u32,
    rssi: u32,
    concealed: u32,
    unlocks: u32,
    last_unlocks: Option<u32>,
    first: bool,
    /// `EXT`: the second's lowest RSSI per radio, the periods from radio B, the counter's last.
    rssi_ab: [u32; 2],
    from_b: u32,
    last_from_b: Option<u32>,
    /// `EXT`: this second's silent groups, output-concealed blocks, gated takes, reconfirms;
    /// the counters' last values.
    more: [u32; 4],
    last_more: Option<[u32; 4]>,
}

fn log() -> *mut Log {
    // SAFETY: only the stats task (one task, one executor) touches LOG
    unsafe { (*core::ptr::addr_of_mut!(LOG)).as_mut_ptr() }
}

impl Walk {
    /// At boot: keep the trace a reset left, or start a new one.
    pub fn start() -> Self {
        let l = log();
        // SAFETY: plain words, any bit pattern is valid; see `log`
        let base = unsafe {
            if core::ptr::read_volatile(&(*l).magic) != MAGIC {
                for i in 0..SECONDS {
                    core::ptr::write_volatile(&mut (*l).entries[i], 0);
                }
                for i in 0..EXT {
                    core::ptr::write_volatile(&mut (*l).ext[i], 0);
                    core::ptr::write_volatile(&mut (*l).ext2[i], 0);
                }
                core::ptr::write_volatile(&mut (*l).boots, 0);
                core::ptr::write_volatile(&mut (*l).next, 0);
                compiler_fence(Ordering::SeqCst);
                core::ptr::write_volatile(&mut (*l).magic, MAGIC);
            }
            let boots = core::ptr::read_volatile(&(*l).boots) + 1;
            core::ptr::write_volatile(&mut (*l).boots, boots);
            core::ptr::read_volatile(&(*l).next)
        };
        defmt::info!("walk trace: {=u32} s kept, boot {=u32} on it", base.min(SECONDS as u32), unsafe { core::ptr::read_volatile(&(*l).boots) });
        Walk { base, sec: 0, rssi: 0, concealed: 0, unlocks: 0, last_unlocks: None, first: true, rssi_ab: [0; 2], from_b: 0, last_from_b: None, more: [0; 4], last_more: None }
    }

    /// One stats record's worth: the uptime second it was taken in, the periods concealed and
    /// the deframer's lock losses so far.  Merged into that second's entry; the entry is
    /// written once a later second comes, and the seconds no record fell in stay empty.
    pub fn note(&mut self, uptime_s: u32, concealed: u32, unlocks_total: u32) {
        if uptime_s != self.sec {
            self.flush();
            self.sec = uptime_s;
        }
        let rssi = osrf_phy_si446x_stream::RSSI_LOW.swap(0, Ordering::Relaxed);
        if rssi != 0 && (self.rssi == 0 || rssi < self.rssi) {
            self.rssi = rssi;
        }
        self.concealed += concealed;
        if let Some(last) = self.last_unlocks {
            self.unlocks += unlocks_total.wrapping_sub(last);
        }
        self.last_unlocks = Some(unlocks_total);
        if EXT > 0 {
            for (k, low) in self.rssi_ab.iter_mut().enumerate() {
                let r = osrf_phy_si446x_stream::RSSI_LOW_BRANCH[k].swap(0, Ordering::Relaxed);
                if r != 0 && (*low == 0 || r < *low) {
                    *low = r;
                }
            }
            let b = osrf_audio_runtime::PLAYED_FROM_B.load(Ordering::Relaxed);
            if let Some(last) = self.last_from_b {
                self.from_b += b.wrapping_sub(last);
            }
            self.last_from_b = Some(b);
            // cumulative counters the audio and sink sides keep anyway: no per-block work here
            let now = [
                osrf_audio_runtime::OUT_QUIET_GROUPS.load(Ordering::Relaxed),
                osrf_app_audio_link::DAC_PLC[1].load(Ordering::Relaxed),
                osrf_app_audio_link::PACK_COUNTS[2].load(Ordering::Relaxed),
                osrf_app_audio_link::PACK_RECONFIRMS.load(Ordering::Relaxed),
            ];
            if let Some(last) = self.last_more {
                for k in 0..4 {
                    self.more[k] += now[k].wrapping_sub(last[k]);
                }
            }
            self.last_more = Some(now);
        }
    }

    fn flush(&mut self) {
        let t = self.base.wrapping_add(self.sec);
        let e = WRITTEN
            | if self.first { BOOT } else { 0 }
            | self.rssi.min(255)
            | (self.concealed.min(4095) << 8)
            | (self.unlocks.min(63) << 20)
            | if EXT > 0 { self.more[3].min(15) << 26 } else { 0 };
        let l = log();
        // SAFETY: see `log`
        unsafe {
            let next = core::ptr::read_volatile(&(*l).next);
            // seconds no record fell in: empty entries (at most a whole trace's worth)
            let mut s = next;
            while s < t && t - s <= SECONDS as u32 {
                core::ptr::write_volatile(&mut (*l).entries[s as usize % SECONDS], 0);
                if EXT > 0 {
                    core::ptr::write_volatile(&mut (*l).ext[s as usize % EXT.max(1)], 0);
                    core::ptr::write_volatile(&mut (*l).ext2[s as usize % EXT.max(1)], 0);
                }
                s += 1;
            }
            core::ptr::write_volatile(&mut (*l).entries[t as usize % SECONDS], e);
            if EXT > 0 {
                let x = WRITTEN | self.rssi_ab[0].min(255) | (self.rssi_ab[1].min(255) << 8) | (self.from_b.min(4095) << 16);
                core::ptr::write_volatile(&mut (*l).ext[t as usize % EXT.max(1)], x);
                let [quiet, plc, gated, _] = self.more;
                let y = quiet.div_ceil(4).min(4095) | (plc.min(4095) << 12) | (gated.min(255) << 24);
                core::ptr::write_volatile(&mut (*l).ext2[t as usize % EXT.max(1)], y);
            }
            core::ptr::write_volatile(&mut (*l).next, t + 1);
        }
        self.first = false;
        self.rssi = 0;
        self.concealed = 0;
        self.unlocks = 0;
        self.rssi_ab = [0; 2];
        self.from_b = 0;
        self.more = [0; 4];
    }
}

/// A copy of the whole log as it stands (the Teensy pack's flash save).  Called from the stats
/// task's executor, so no entry is half written.
#[allow(dead_code)] // the Pico pack keeps no copy
pub fn snapshot(out: &mut Log) {
    let l = log();
    // SAFETY: see `log`; plain words
    unsafe {
        out.magic = core::ptr::read_volatile(&(*l).magic);
        out.boots = core::ptr::read_volatile(&(*l).boots);
        out.next = core::ptr::read_volatile(&(*l).next);
        for i in 0..SECONDS {
            out.entries[i] = core::ptr::read_volatile(&(*l).entries[i]);
        }
        for i in 0..EXT {
            out.ext[i] = core::ptr::read_volatile(&(*l).ext[i]);
            out.ext2[i] = core::ptr::read_volatile(&(*l).ext2[i]);
        }
    }
}

/// Seconds between dumps of the whole trace.
pub const DUMP_EVERY_S: u64 = 60;
/// Entries per `W` record.
const PER_RECORD: usize = 24;

/// The dump: every [`DUMP_EVERY_S`], the kept entries oldest first, one `W` record of
/// [`PER_RECORD`] entries every 50 ms (~4 s for the whole 30-minute trace, ~19 s for the
/// Teensy's 2.5 hours), each followed by its `WX` and `WY` records with `EXT`.
#[embassy_executor::task]
pub async fn dump_task() {
    loop {
        embassy_time::Timer::after_secs(DUMP_EVERY_S).await;
        dump(log(), false).await;
    }
}

/// One dump of the log at `l`: the live one (`W` / `WX` / `WY`), or a saved copy (`saved`:
/// `WS` / `WSX` / `WSY`).
pub async fn dump(l: *const Log, saved: bool) {
    // SAFETY: `l` is the live log (see `log`; reads only, a record torn by the stats task's
    // write is one entry) or a saved copy nothing writes while it is dumped; plain u32 words
    dump_from(|w| unsafe { core::ptr::read_volatile((l as *const u32).add(w)) }, saved, None).await
}

/// Word indexes in a `Log` (it is all u32 words) for [`dump_from`].
const W_BOOTS: usize = core::mem::offset_of!(Log, boots) / 4;
const W_NEXT: usize = core::mem::offset_of!(Log, next) / 4;
const W_ARRAYS: [usize; 3] = [core::mem::offset_of!(Log, entries) / 4, core::mem::offset_of!(Log, ext) / 4, core::mem::offset_of!(Log, ext2) / 4];

/// A dump of a log read a word at a time by `word` (its index in the `Log`): the live log, or
/// the Teensy pack's last boot's trace read straight from its flash, with `gate` held over each
/// record's reads (the flash save holds it while it erases and programs).  A record: the boots,
/// the trace's next second and the first entry's second (u32 LE each), then the entries.
pub async fn dump_from(mut word: impl FnMut(usize) -> u32, saved: bool, gate: Option<&'static embassy_sync::mutex::Mutex<embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex, ()>>) {
    let (boots, next) = {
        let _g = match gate { Some(m) => Some(m.lock().await), None => None };
        (word(W_BOOTS), word(W_NEXT))
    };
    let first = next.saturating_sub(SECONDS as u32);
    let mut s = first;
    while s < next {
        let mut rec = [0u8; 12 + PER_RECORD * 4];
        rec[0..4].copy_from_slice(&boots.to_le_bytes());
        rec[4..8].copy_from_slice(&next.to_le_bytes());
        rec[8..12].copy_from_slice(&s.to_le_bytes());
        let n = ((next - s) as usize).min(PER_RECORD);
        let _g = match gate { Some(m) => Some(m.lock().await), None => None };
        osrf_audio_runtime::bench_ev(22, 0);
        for (kind, base) in W_ARRAYS.iter().enumerate().take(if EXT > 0 { 3 } else { 1 }) {
            for k in 0..n {
                let e = word(base + (s as usize + k) % SECONDS);
                rec[12 + k * 4..16 + k * 4].copy_from_slice(&e.to_le_bytes());
            }
            let r = &rec[..12 + n * 4];
            match (kind, saved) {
                (0, false) => defmt::info!("W{=[u8]}", r),
                (0, true) => defmt::info!("WS{=[u8]}", r),
                (1, false) => defmt::info!("WX{=[u8]}", r),
                (1, true) => defmt::info!("WSX{=[u8]}", r),
                (_, false) => defmt::info!("WY{=[u8]}", r),
                (_, true) => defmt::info!("WSY{=[u8]}", r),
            }
        }
        osrf_audio_runtime::bench_ev(22, 1);
        drop(_g);
        s += n as u32;
        embassy_time::Timer::after_millis(50).await;
    }
}
