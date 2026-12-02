// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![allow(async_fn_in_trait)]

//! The audio link, board-agnostic (`PLATFORM_PLAN.md` step B2).
//!
//! [`run_rack`]: audio source → one mix's encoder → transport blocks →
//! frames → `Phy`.  [`run_pack`]: `Phy` → frames → blocks → the mix's
//! decoder → audio sink, with the radio drain and the audio playout as
//! two futures joined in one task.  Both log link statistics every
//! second over `defmt`.
//!
//! Link mode, layout, labels, listen preference and the key store come
//! from the deployment profile (`configs/*.toml`, plan §8): the profile
//! crate's `build.rs` bakes them into a [`LinkConfig`] and a [`KeyStore`]
//! and `main` hands both to [`run_rack`] or [`run_pack`].

#[cfg(test)]
extern crate std;
#[cfg(test)]
static TEST_AUDIO_STATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub mod layout;
pub mod pack_watch;
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicU32, Ordering};
use embassy_futures::join::join;
use embassy_futures::select::{select, Either, Either3};
use embassy_sync::blocking_mutex::raw::{CriticalSectionRawMutex, RawMutex};
use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Ticker, Timer};
use osrf_audio::control::LABEL_LEN;
pub use osrf_crypto::StreamKind;
use osrf_audio::frame::FrameLayout;
use osrf_audio::io::{AudioSink, AudioSource, MixFeed};
use osrf_audio::MixBlock;
use osrf_audio::BlockPlan;
use osrf_audio::MAX_MIXES;
use osrf_audio_runtime::{
    frame_layout, BlockChannel, ControlEvent, DecodeStage, EncodeStage, KeyLookup, RxAudio, RxRadio,
    TxPump,
};
use osrf_codec::fx::{FullbandAdpcmFx, DecoderSnapshot as _};
#[cfg(not(feature = "hq"))]
use osrf_codec::fx::{SubbandAdpcmFx, SubbandDecState};
#[cfg(feature = "hq")]
use osrf_codec::hq::fx::{SubbandAdpcmFx, SubbandDecState, DecoderSnapshot as _};
#[cfg(all(feature = "shaped-encoder", not(feature = "hq")))]
use osrf_codec::fx::SubbandAdpcmNsFx;
#[cfg(all(feature = "shaped-encoder", feature = "hq"))]
use osrf_codec::hq::fx::SubbandAdpcmNsFx;
use osrf_codec::{Decoder, Encoder};
use osrf_link_mode::{Codec, LinkMode, Listen, Width};
use osrf_phy_api::{DropSchedule, Phy, PhyKind};

/// What a unit is, from the profile's `role` key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, defmt::Format)]
pub enum Role {
    /// `iem_tx`: the rack, audio in → air.
    IemTx,
    /// `iem_rx`: the pack, air → headphones.
    IemRx,
}

/// The link a profile describes; baked by the profile crate's `build.rs`
/// from `link_modes` and `[audio]` (see `configs/README.md`).
#[derive(Clone, Copy, Debug)]
pub struct LinkConfig {
    /// Operator-set unit label (`name`), empty for none.
    pub name: &'static str,
    /// Link modes the rack offers, in menu order; `modes[0]` is the boot
    /// default.  A pack uses `modes[0]` until the rack's beacon says
    /// otherwise.
    pub modes: &'static [&'static LinkMode],
    /// The carrier layout: one entry per mix (`[audio] mixes`).
    pub layout: &'static [Width],
    /// Mix names the rack sends in its labels block, one per mix.
    pub labels: &'static [&'static str],
    /// Pack: which mix to decode (`[audio] mix`).
    pub mix: usize,
    /// Pack: how to hear it (`[audio] listen`).
    pub listen: Listen,
    /// Follow the other end's clock in software (`rate_match`): the
    /// pack resamples decoded audio to its DAC clock, the rack's profile
    /// wraps its capture in a matcher.  Off on a unit whose converter
    /// and radio share one clock.
    pub rate_match: bool,
    /// Rack: the stream's keystream and tag construction (`stream_crypto`);
    /// the beacon carries it and a pack follows.
    pub stream_crypto: StreamKind,
    /// Control rides in band, one bit in every block, and no period is given to it (the
    /// `dual_gapless` carrier, 2026-10-01): the audio has no holes, so neither end buffers
    /// a block to cover them.
    pub in_band_control: bool,
}

impl LinkConfig {
    /// The boot-default link mode.
    pub const fn mode(&self) -> &'static LinkMode {
        self.modes[0]
    }
}

/// The keys a unit holds, baked from `osrf-keys.toml` (`keys` in the
/// profile).  The rack encrypts with `keys[active]` and salts with its
/// `device_id`; the pack accepts any key in the store, so several racks
/// (one key each) can share a set of packs.
#[derive(Clone, Copy, Debug)]
pub struct KeyStore {
    /// (display name, key), in key-file order.
    pub keys: &'static [(&'static str, [u8; osrf_crypto::KEY_LEN])],
    /// Index into `keys` of the key a rack transmits with.
    pub active: usize,
    /// This unit's id; the rack's keystream salt.
    pub device_id: u32,
}

impl KeyStore {
    pub const fn active_key(&self) -> &[u8; osrf_crypto::KEY_LEN] {
        &self.keys[self.active].1
    }
    pub const fn active_name(&self) -> &'static str {
        self.keys[self.active].0
    }
}

impl KeyLookup for KeyStore {
    fn key_for(&self, fingerprint: u32) -> Option<[u8; osrf_crypto::KEY_LEN]> {
        self.keys
            .iter()
            .find(|(_, k)| osrf_crypto::stream::key_fingerprint(k) == fingerprint)
            .map(|(_, k)| *k)
    }
}

/// One codec instance for the mix.  Both codecs are the fixed-point ones: the
/// float `SubbandAdpcm` is the reference and costs ~950 µs per 333 µs block on
/// the RP2350 (measured on the rack, 2026-09-14), the fixed-point one ~125 µs for
/// a mono mix; the float `FullbandAdpcm` cost the pack's decoder core 315 µs a
/// block for `fb384` and `direct` mode's blocks went stale (2026-09-30).
///
/// `repr(C, u8)`: a defined layout (a tag, then a union of the variants), so [`Self::write_at`]
/// can build a codec in place through [`MixCodecRepr`].
#[allow(clippy::large_enum_variant)] // no alloc: both live inline
#[derive(Clone)]
#[repr(C, u8)]
pub enum MixCodec {
    Subband(SubbandAdpcmFx),
    Fullband(FullbandAdpcmFx),
    /// The `pcm` link mode's codec (no state).  Built only for a plan that names it, which no
    /// radio these apps drive can carry yet (the Si4463's 38-byte block: `pcm` needs 79).
    Pcm(osrf_codec::pcm::PcmLink),
    /// A sub-band preset with encoder-side noise shaping (`Config::shaped`): the rack's encoder
    /// for `standard` / `clear` stereo mixes ([`rack_codec`]).  Its stream and its decoder are
    /// the plain preset's; a pack never builds one.  Only with the `shaped-encoder` feature: its
    /// shapers make every `MixCodec` 4,424 bytes larger (24,080 against the plain codec's 19,656 on
    /// thumbv7em), pack images too.
    #[cfg(feature = "shaped-encoder")]
    SubbandNs(SubbandAdpcmNsFx),
}

/// [`MixCodec`]'s layout as the reference defines it for `repr(C, u8)`: the tag, then a
/// `repr(C)` union of the variants' fields.
#[repr(C)]
struct MixCodecRepr {
    tag: MixCodecTag,
    body: MixCodecBody,
}
#[repr(u8)]
#[allow(dead_code)] // only ever written
#[derive(Clone, Copy)]
enum MixCodecTag {
    Subband,
    Fullband,
    Pcm,
    #[cfg(feature = "shaped-encoder")]
    SubbandNs,
}
#[repr(C)]
union MixCodecBody {
    subband: core::mem::ManuallyDrop<SubbandAdpcmFx>,
    fullband: core::mem::ManuallyDrop<FullbandAdpcmFx>,
    pcm: core::mem::ManuallyDrop<osrf_codec::pcm::PcmLink>,
    #[cfg(feature = "shaped-encoder")]
    subband_ns: core::mem::ManuallyDrop<SubbandAdpcmNsFx>,
}
const _: () = assert!(
    core::mem::size_of::<MixCodec>() == core::mem::size_of::<MixCodecRepr>()
        && core::mem::align_of::<MixCodec>() == core::mem::align_of::<MixCodecRepr>()
);

impl MixCodec {
    pub fn new(c: Codec) -> Self {
        match c {
            #[cfg(feature = "shaped-encoder")]
            Codec::Subband(cfg) if cfg.shaped() => MixCodec::SubbandNs(SubbandAdpcmNsFx::new(*cfg)),
            Codec::Subband(cfg) => MixCodec::Subband(SubbandAdpcmFx::new(*cfg)),
            Codec::Fullband(cfg) => MixCodec::Fullband(FullbandAdpcmFx::new(*cfg)),
            Codec::Pcm(cfg) => MixCodec::Pcm(osrf_codec::pcm::PcmLink::new(*cfg)),
        }
    }
    /// [`Self::new`] built straight into `slot`: no codec-sized temporary on the stack (see
    /// [`SubbandAdpcmFx::new_in`]).
    pub fn new_in(slot: &mut core::mem::MaybeUninit<MixCodec>, c: Codec) -> &mut Self {
        // SAFETY: a MaybeUninit's pointer is valid and aligned; write_at writes the tag and the variant
        unsafe {
            Self::write_at(slot.as_mut_ptr(), c);
            slot.assume_init_mut()
        }
    }
    /// [`Self::new`] over this codec, in place (a mode change), even to the other variant.
    pub fn rebuild(&mut self, c: Codec) {
        // SAFETY: from a &mut; the old value needs no drop (neither codec has a field with one)
        unsafe { Self::write_at(self, c) }
    }
    /// # Safety
    /// `p` is valid for writes and aligned; what was there is overwritten, not dropped.
    #[inline(never)]
    unsafe fn write_at(p: *mut Self, c: Codec) {
        let r = p as *mut MixCodecRepr;
        let body = core::ptr::addr_of_mut!((*r).body);
        match c {
            #[cfg(feature = "shaped-encoder")]
            Codec::Subband(cfg) if cfg.shaped() => {
                SubbandAdpcmNsFx::write_at(body as *mut SubbandAdpcmNsFx, *cfg);
                core::ptr::addr_of_mut!((*r).tag).write(MixCodecTag::SubbandNs);
            }
            Codec::Subband(cfg) => {
                SubbandAdpcmFx::write_at(body as *mut SubbandAdpcmFx, *cfg);
                core::ptr::addr_of_mut!((*r).tag).write(MixCodecTag::Subband);
            }
            Codec::Fullband(cfg) => {
                FullbandAdpcmFx::write_at(body as *mut FullbandAdpcmFx, *cfg);
                core::ptr::addr_of_mut!((*r).tag).write(MixCodecTag::Fullband);
            }
            Codec::Pcm(cfg) => {
                (body as *mut osrf_codec::pcm::PcmLink).write(osrf_codec::pcm::PcmLink::new(*cfg));
                core::ptr::addr_of_mut!((*r).tag).write(MixCodecTag::Pcm);
            }
        }
    }
    pub fn encoder(&mut self) -> &mut dyn Encoder {
        match self {
            MixCodec::Subband(c) => c,
            #[cfg(feature = "shaped-encoder")]
            MixCodec::SubbandNs(c) => c,
            MixCodec::Fullband(c) => c,
            MixCodec::Pcm(c) => c,
        }
    }
    pub fn decoder(&mut self) -> &mut dyn Decoder {
        match self {
            MixCodec::Subband(c) => c,
            #[cfg(feature = "shaped-encoder")]
            MixCodec::SubbandNs(c) => c,
            MixCodec::Fullband(c) => c,
            MixCodec::Pcm(c) => c,
        }
    }
}

/// Build a codec straight into `slot` ([`MixCodec::new_in`]).  A codec is ~18.8 KB, and built by
/// value inside an async task the temporary sat in that task's poll frame, which every poll then
/// reserved on the stack: the Teensy pack's start-up task's frame was 20.5 KB that way, 2.5 KB
/// without (2026-10-08).
pub fn codec_into(slot: &mut core::mem::MaybeUninit<MixCodec>, c: Codec) -> &mut MixCodec {
    MixCodec::new_in(slot, c)
}

/// One codec per mix of the layout, in the mode's preset for that width.
/// How far behind the newest period the playout sits.  On a packet PHY a
/// block waits for its frame to fill (a frame), the previous frame's air
/// time (a frame, the transmitter pipelines) and its own air time, so
/// four frames; two frames left most blocks stale on the SX1262 bench
/// (2026-09-14).  A stream PHY delivers blocks as they go, but the pack reads them through a
/// ring behind a pump task and a block with errors costs it up to ~1 ms in the FEC, so the lead
/// is twelve blocks (4 ms): with two, any late read made the block stale and the pack fell into
/// a loop of failed decodes (2026-09-25 Si4463 bench).
/// Blocks of playout lead on a stream PHY: the deframer holds a block per
/// missed sync (the two header periods), the decoder core adds one, and a
/// header's re-lock lands a burst; at 2 the pack skipped every 4 s and
/// dropped ~1 % of blocks as stale (2026-09-25).
const STREAM_PLAYOUT_BLOCKS: u32 = match option_env!("OSRF_PACK_LEAD3") {
    Some(v) if v.len() == 1 && v.as_bytes()[0] == b'1' => 3,
    _ => 2,
};

fn playout_depth<P: Phy>(layout: &FrameLayout, phy: &P) -> u32 {
    if phy.caps().kind == PhyKind::PacketRadio {
        4 * layout.blocks_per_frame as u32
    } else {
        STREAM_PLAYOUT_BLOCKS * layout.blocks_per_frame as u32
    }
}

fn width_of(cfg: &LinkConfig, mix: usize) -> Width {
    cfg.layout.get(mix).copied().unwrap_or(Width::Mono)
}

/// Whether the rack's encoders shape their noise where the mode has a shaped encoder
/// ([`osrf_link_mode::LinkMode::stereo_shaped`]: `standard` and `clear` stereo mixes,
/// 2026-10-17).  On in a build with the `shaped-encoder` feature (the Teensy profile); there
/// `OSRF_RACK_NS=0` at build time encodes with the plain presets (an A/B on the bench).
/// Encoder only: the air and the packs are the same either way.
pub const RACK_NS: bool = cfg!(feature = "shaped-encoder")
    && match option_env!("OSRF_RACK_NS") {
        Some(v) if v.len() == 1 && v.as_bytes()[0] == b'0' => false,
        _ => true,
    };

/// The codec the rack encodes a mix of `width` with in `mode` ([`RACK_NS`]).
pub const fn rack_codec(mode: &LinkMode, width: Width) -> Codec {
    mode.encoder_codec(width, RACK_NS)
}

/// One codec per mix of the layout, in the mode's preset for that width.
pub fn codecs_for(mode: &LinkMode, layout: &[Width]) -> [MixCodec; MAX_MIXES] {
    codecs(mode, layout)
}

fn codecs(mode: &LinkMode, layout: &[Width]) -> [MixCodec; MAX_MIXES] {
    core::array::from_fn(|i| {
        MixCodec::new(rack_codec(mode, layout.get(i).copied().unwrap_or(Width::Mono)))
    })
}

/// The rack's codec set, built in place one mix at a time to avoid large stack
/// copies. The profile owns storage and any linker section attribute must be on
/// that static, not on this type alias. Four ten-bit codecs need about 240 KB;
/// the Teensy HQ build places them in cached OCRAM instead of DTCM.
pub type RackCodecs = core::mem::MaybeUninit<[MixCodec; MAX_MIXES]>;
pub const RACK_CODECS_UNINIT: RackCodecs = core::mem::MaybeUninit::uninit();

/// Write each mix's codec into `out` (first build: every element is written before use).
#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
#[inline(never)]
fn codecs_into(out: &mut core::mem::MaybeUninit<[MixCodec; MAX_MIXES]>, mode: &LinkMode, layout: &[Width]) {
    let base = out.as_mut_ptr() as *mut MixCodec;
    for i in 0..MAX_MIXES {
        // SAFETY: `base` spans MAX_MIXES elements; each slot is written exactly once here
        unsafe { MixCodec::write_at(base.add(i), rack_codec(mode, layout.get(i).copied().unwrap_or(Width::Mono))) };
    }
}

/// Rebuild an initialised codec set for a new mode, one mix at a time.
#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
#[inline(never)]
fn rebuild_codecs(codecs: &mut [MixCodec; MAX_MIXES], mode: &LinkMode, layout: &[Width]) {
    for (i, c) in codecs.iter_mut().enumerate() {
        c.rebuild(rack_codec(mode, layout.get(i).copied().unwrap_or(Width::Mono)));
    }
}

/// Bench test of plan D61 (the rack following a console clock by trimming the radio's symbol
/// rate): built with `OSRF_RACK_RATE_TRIM_TEST=ramp:N`, the rack moves its symbol rate one
/// data-rate count a second up to +N, holds 5 s, ramps down to -N, holds 5 s, back to 0, and
/// repeats; with `step:N` it jumps 0 -> +N -> 0 -> -N every 10 s.  Off when unset.
struct RateTrimTest {
    ramp: bool,
    max: i32,
    at: i32,
    up: bool,
    hold: u8,
    next: Instant,
}

impl RateTrimTest {
    fn from_env(now: Instant) -> Self {
        let (ramp, max) = match option_env!("OSRF_RACK_RATE_TRIM_TEST") {
            Some(s) => {
                let (kind, n) = s.split_once(':').unwrap_or((s, "0"));
                (kind == "ramp", n.parse::<i32>().unwrap_or(0).clamp(0, 1000))
            }
            None => (true, 0),
        };
        if max > 0 {
            defmt::info!("rack: symbol rate trim test, {} to +-{} counts", if ramp { "ramp" } else { "step" }, max);
        }
        RateTrimTest { ramp, max, at: 0, up: true, hold: 0, next: now + Duration::from_secs(10) }
    }
    /// The steps to apply now, if any.
    fn due(&mut self, now: Instant) -> Option<i32> {
        if self.max == 0 || now < self.next {
            return None;
        }
        if !self.ramp {
            self.next = now + Duration::from_secs(10);
            let target = match self.at {
                0 if self.up => self.max,
                0 => -self.max,
                _ => 0,
            };
            if self.at != 0 {
                self.up = self.at < 0;
            }
            let d = target - self.at;
            self.at = target;
            return Some(d);
        }
        self.next = now + Duration::from_secs(1);
        if self.hold > 0 {
            self.hold -= 1;
            return None;
        }
        let d = if self.up { 1 } else { -1 };
        self.at += d;
        if self.at.abs() >= self.max {
            self.up = !self.up;
            self.hold = 5;
        }
        Some(d)
    }
}

/// Bench hook for the master gain stage (`osrf_audio::gain`), through the same setters the
/// control API will call.  `OSRF_RACK_GAIN=<spec>` at build sets each mix's master gain and
/// mute at start-up (`osrf_audio::gain::parse_spec`: `-6,,m` = mix 0 at -6 dB, mix 1 at 0 dB,
/// mix 2 muted); `OSRF_RACK_GAIN_TOGGLE=<ms>` alternates between that spec and 0 dB unmuted
/// every `ms` milliseconds, so every switch is a ramp to listen to.
struct GainBench {
    spec: [(osrf_audio::gain::Db10, bool); MAX_MIXES],
    period: Option<Duration>,
    on: bool,
    next: Instant,
}

impl GainBench {
    fn from_env(now: Instant) -> Self {
        use osrf_audio::gain::{parse_spec, MASTER};
        let spec = match option_env!("OSRF_RACK_GAIN").map(parse_spec) {
            Some(Ok(s)) => s,
            Some(Err(_)) => {
                defmt::warn!("rack: OSRF_RACK_GAIN not understood, every mix at 0 dB");
                [(0, false); MAX_MIXES]
            }
            None => [(0, false); MAX_MIXES],
        };
        let period = match option_env!("OSRF_RACK_GAIN_TOGGLE").map(|s| s.parse::<u64>()) {
            Some(Ok(ms)) if ms > 0 => Some(Duration::from_millis(ms)),
            _ => None,
        };
        if spec != [(0, false); MAX_MIXES] || period.is_some() {
            for (m, (db10, mute)) in spec.iter().enumerate() {
                MASTER.set(m, *db10, *mute);
                defmt::info!("rack: mix {} master {} dB/10{}", m, db10, if *mute { ", muted" } else { "" });
            }
            if let Some(p) = period {
                defmt::info!("rack: master gain toggles with 0 dB every {} ms", p.as_millis());
            }
        }
        GainBench { spec, period, on: true, next: now + period.unwrap_or(Duration::from_secs(0)) }
    }
    fn due(&mut self, now: Instant) {
        let Some(p) = self.period else { return };
        if now < self.next {
            return;
        }
        self.next = now + p;
        self.on = !self.on;
        for (m, (db10, mute)) in self.spec.iter().enumerate() {
            let (db10, mute) = if self.on { (*db10, *mute) } else { (0, false) };
            osrf_audio::gain::MASTER.set(m, db10, mute);
        }
    }
}

/// Bench hook for link-mode switches on a rack with no menu (the Teensy rack):
/// `OSRF_RACK_MODE_TOGGLE=<ms>` at build alternates the first two entries of the config's
/// `link_modes` every `ms` milliseconds, through the same [`RackCommand::LinkMode`] the Pico
/// rack's menu sends (announce, hold, switch: `docs/link/mode_profile_id.md` MP5).  A bench
/// timer, never a shipping behaviour: in a product the operator picks the mode.
struct ModeBench {
    modes: [u8; 2],
    period: Option<Duration>,
    second: bool,
    next: Instant,
}

impl ModeBench {
    fn from_env(now: Instant, cfg: &LinkConfig) -> Self {
        let index = |m: &LinkMode| osrf_link_mode::menu_index(m).unwrap_or(0);
        let period = match option_env!("OSRF_RACK_MODE_TOGGLE").map(|s| s.parse::<u64>()) {
            Some(Ok(ms)) if ms > 0 && cfg.modes.len() >= 2 => Some(Duration::from_millis(ms)),
            Some(_) => {
                defmt::warn!("rack: OSRF_RACK_MODE_TOGGLE needs a period in ms and two link_modes; off");
                None
            }
            None => None,
        };
        let modes = [index(cfg.modes[0]), index(cfg.modes[cfg.modes.len().min(2) - 1])];
        if let Some(p) = period {
            defmt::info!("rack: link mode toggles {} <-> {} every {} ms", cfg.modes[0].name, cfg.modes[1].name, p.as_millis());
        }
        ModeBench { modes, period, second: false, next: now + period.unwrap_or(Duration::from_secs(0)) }
    }
    fn due(&mut self, now: Instant, link: &RackLink) {
        let Some(p) = self.period else { return };
        if now < self.next {
            return;
        }
        self.next = now + p;
        self.second = !self.second;
        let _ = link.commands.try_send(RackCommand::LinkMode(self.modes[self.second as usize]));
    }
}

/// Channels a scan sweeps at most (the UI's table size).
pub const SCAN_MAX: usize = osrf_ui::MAX_SCAN_CHANNELS;

/// What a unit's UI asks its radio to do, on either role.
#[derive(Clone, Copy, Debug, PartialEq, Eq, defmt::Format)]
pub enum RadioCommand {
    /// Retune; the stream restarts on the new carrier.
    Frequency(u32),
    /// Start (`true`) sweeping the frequencies in [`ScanShared`] with
    /// the receiver, publishing RSSI per pass, until `false` — then
    /// return to the channel.  A rack stops transmitting meanwhile.
    Scan(bool),
}

struct ScanInner {
    freqs: [u32; SCAN_MAX],
    n: u8,
    results: [i16; SCAN_MAX],
    passes: u32,
}

/// The scan's frequency list (UI → radio) and results (radio → UI).
pub struct ScanShared {
    inner: BlockingMutex<CriticalSectionRawMutex, RefCell<ScanInner>>,
}

impl ScanShared {
    pub const fn new() -> Self {
        ScanShared {
            inner: BlockingMutex::new(RefCell::new(ScanInner {
                freqs: [0; SCAN_MAX],
                n: 0,
                results: [osrf_ui::SCAN_NO_DATA; SCAN_MAX],
                passes: 0,
            })),
        }
    }
    pub fn set_frequencies(&self, khz: &[u32]) {
        self.inner.lock(|c| {
            let mut c = c.borrow_mut();
            let n = khz.len().min(SCAN_MAX);
            c.freqs[..n].copy_from_slice(&khz[..n]);
            c.n = n as u8;
            c.results = [osrf_ui::SCAN_NO_DATA; SCAN_MAX];
        });
    }
    pub fn frequencies(&self, out: &mut [u32; SCAN_MAX]) -> usize {
        self.inner.lock(|c| {
            let c = c.borrow();
            let n = c.n as usize;
            out[..n].copy_from_slice(&c.freqs[..n]);
            n
        })
    }
    pub fn publish(&self, results: &[i16]) {
        self.inner.lock(|c| {
            let mut c = c.borrow_mut();
            let n = results.len().min(SCAN_MAX);
            c.results[..n].copy_from_slice(&results[..n]);
            c.passes = c.passes.wrapping_add(1);
        });
    }
    pub fn read_results(&self, out: &mut [i16]) -> usize {
        self.inner.lock(|c| {
            let c = c.borrow();
            let n = (c.n as usize).min(out.len());
            out[..n].copy_from_slice(&c.results[..n]);
            n
        })
    }
    pub fn passes(&self) -> u32 {
        self.inner.lock(|c| c.borrow().passes)
    }
}

impl Default for ScanShared {
    fn default() -> Self {
        Self::new()
    }
}

/// Carry out one [`RadioCommand`] on a PHY.  A scan loops until a
/// `Scan(false)` arrives on `cmds`, reading each channel's RSSI after a
/// short settle, then returns the radio to `channel_khz`.
async fn radio_command<P: Phy>(
    phy: &mut P,
    cmd: RadioCommand,
    scan: &ScanShared,
    channel_khz: &AtomicU32,
    cmds: &Channel<CriticalSectionRawMutex, RadioCommand, 2>,
) {
    match cmd {
        RadioCommand::Frequency(khz) => {
            if let Err(e) = phy.set_frequency_khz(khz).await {
                defmt::warn!(
                    "radio: retune to {} kHz failed: {}",
                    khz,
                    defmt::Debug2Format(&e)
                );
            } else { channel_khz.store(khz, Ordering::Relaxed); }
        }
        RadioCommand::Scan(false) => {}
        RadioCommand::Scan(true) => {
            let mut freqs = [0u32; SCAN_MAX];
            let mut results = [osrf_ui::SCAN_NO_DATA; SCAN_MAX];
            'sweep: loop {
                let n = scan.frequencies(&mut freqs);
                for i in 0..n {
                    if let Ok(RadioCommand::Scan(false)) = cmds.try_receive() {
                        break 'sweep;
                    }
                    if phy.set_frequency_khz(freqs[i]).await.is_err() {
                        continue;
                    }
                    // First read enters receive; let the AGC settle, then
                    // keep the strongest of three quick reads.
                    let _ = phy.rssi_inst().await;
                    Timer::after_micros(400).await;
                    let mut best = i16::MIN;
                    for _ in 0..3 {
                        if let Ok(r) = phy.rssi_inst().await {
                            best = best.max(r);
                        }
                        Timer::after_micros(100).await;
                    }
                    results[i] = if best == i16::MIN {
                        osrf_ui::SCAN_NO_DATA
                    } else {
                        best
                    };
                }
                scan.publish(&results[..n]);
                if n == 0 {
                    break;
                }
            }
            let home = channel_khz.load(Ordering::Relaxed);
            if home != 0 {
                let _ = phy.set_frequency_khz(home).await;
            }
        }
    }
}

/// What a pack's UI asks the audio task to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, defmt::Format)]
pub enum PackCommand {
    /// Decode another mix of the carrier (the user's pick: the pack follows the mix id there).
    Mix(u8),
    /// Follow the mix this reference names (`osrf_ui::audio::mix_ref`: the rack's key fingerprint
    /// and mix id, labels format 4), as kept in flash: sent after `Mix` at boot.
    MixRef(u32),
    Listen(Listen),
    /// 0–100 (`osrf_audio_runtime::volume_gain`).
    Volume(u8),
}

/// The pack's audio task and its UI meet here: commands one way, a
/// status snapshot the other, once a second and on every control event.
/// A profile without a display still passes one; nothing reads it.
pub struct PackLink {
    pub commands: Channel<CriticalSectionRawMutex, PackCommand, 4>,
    pub status: Signal<CriticalSectionRawMutex, osrf_ui::audio::AudioStatus>,
    /// One command queue per receiver branch (a single-radio pack drains
    /// only the first).
    pub radio: [Channel<CriticalSectionRawMutex, RadioCommand, 2>; 2],
    pub scan: ScanShared,
    /// The channel to return to after a scan, kHz (0 = unknown).
    pub channel_khz: AtomicU32,
    /// Frequency follow (2026-10-16, `osrf_audio::follow`): the audio task hands the radio task
    /// the frequency a verified announcement stored (0: nothing new) and asks it to follow the
    /// picked mix now (its id gone from the old carrier's labels); the radio task, which keeps
    /// the pack's [`Tuner`](osrf_audio::follow::Tuner), hands back the frequency it put both
    /// radios on.  The beacons the audio task verified, for the tuner's "my rack is here".
    pub follow_khz: AtomicU32,
    pub follow_now: core::sync::atomic::AtomicBool,
    pub retuned_khz: AtomicU32,
    pub beacons: AtomicU32,
    /// The frequency radio A's task moved to, for radio B's task to follow (0: none).
    pub follow_b: AtomicU32,
    /// The user (or a scan's pick) set another channel: the receiver may key to another
    /// transmitter there (`RxAudio::release_transmitter`).
    pub release_tx: core::sync::atomic::AtomicBool,
}

impl PackLink {
    pub const fn new() -> Self {
        PackLink {
            commands: Channel::new(),
            status: Signal::new(),
            radio: [Channel::new(), Channel::new()],
            scan: ScanShared::new(),
            channel_khz: AtomicU32::new(0),
            follow_khz: AtomicU32::new(0),
            follow_now: core::sync::atomic::AtomicBool::new(false),
            retuned_khz: AtomicU32::new(0),
            beacons: AtomicU32::new(0),
            follow_b: AtomicU32::new(0),
            release_tx: core::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl Default for PackLink {
    fn default() -> Self {
        Self::new()
    }
}

/// A successfully applied mix configuration, suitable for board persistence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppliedMix {
    pub left: u8,
    pub right: u8,
    pub gain: i16,
    pub mute: bool,
}

/// What a rack's UI asks the audio task to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, defmt::Format)]
pub enum RackCommand {
    /// Mix `mix` now hears input channels `left` / `right`.
    Route { mix: u8, left: u8, right: u8 },
    /// One explicitly applied panel patch; publish success only from observed state.
    MixSettings { mix: u8, left: u8, right: u8, gain: i16, mute: bool },
    /// Switch to `osrf_link_mode::MENU[index]`: announced in the beacon as the next link
    /// profile, made `osrf_audio_runtime::SWITCH_HOLD` periods later
    /// (`docs/link/mode_profile_id.md` MP5).
    LinkMode(u8),
    /// Mix `mix` (its position on the carrier) is now called `name`, from the next labels
    /// window on: the hook for the control API's `/mixes/{m}/name` (`osrf_control::State::
    /// air_labels` gives a carrier's names by position).  `name` is space padded and follows the
    /// mix-name rule (`osrf_link_mode::label::pad`); all spaces is no name.  Not kept in flash:
    /// a reboot starts from `[audio] labels`.
    Label { mix: u8, name: [u8; LABEL_LEN] },
    /// The control API's `PUT /mixes/{id}/name` (`osrf_control::line`, on a rack without the
    /// API's state): the position of this carrier carrying mix `id` (the API's mix id, on air
    /// `id + 1`) is now called `name`, as [`Self::Label`] for that position.  A mix this carrier
    /// does not carry is refused with a warning. Successful changes are published in
    /// `RackLink::mix_names`; board storage determines durability.
    MixName { id: u8, name: [u8; LABEL_LEN] },
    /// Position `mix` carries the mix whose rack-wide id is `id` (0: no mix), from the next
    /// labels window on (labels format 4): the hook for the control API's placement
    /// (`osrf_control::State::air_ids` gives a carrier's ids by position).  Packs follow their
    /// mix's id to its new position.  Not kept in flash: a reboot numbers the positions 1, 2, ...
    MixId { mix: u8, id: u8 },
    /// The operator moves this carrier to `khz` (frequency follow): the
    /// rack keeps transmitting here for `osrf_audio_runtime::FOLLOW_HOLD` (rack-local, never
    /// sent), announcing `{khz, key fingerprint}` in band, then retunes its radio; nothing more
    /// goes out on the old frequency.  Packs that heard it follow once the old carrier is gone.
    Retune { khz: u32 },
}

/// The rack's audio task and its UI meet here: commands one way, the
/// [`osrf_ui::rack::RackView`] snapshot (slots, input levels, routes)
/// the other, ten times a second.
pub struct RackLink {
    pub layouts: layout::Shared,
    pub commands: Channel<CriticalSectionRawMutex, RackCommand, 4>,
    /// Successfully applied API name overrides by stable API mix id. A board may restore
    /// these before starting the rack, and persist the snapshot in a background task.
    /// None means use this image's configured label; Some(all spaces) is an explicit blank.
    pub mix_names: BlockingMutex<CriticalSectionRawMutex, RefCell<[Option<[u8; LABEL_LEN]>; osrf_link_mode::MAX_RACK_MIXES]>>,
    /// Applied controls by stable API ID. Restored by board storage before startup;
    /// only successful commands update this, never UI drafts or bench gain toggles.
    pub mix_settings: BlockingMutex<CriticalSectionRawMutex, RefCell<[Option<AppliedMix>; osrf_link_mode::MAX_RACK_MIXES]>>,
    pub status: Signal<CriticalSectionRawMutex, osrf_ui::rack::RackView>,
    pub radio: Channel<CriticalSectionRawMutex, RadioCommand, 2>,
    pub scan: ScanShared,
    /// The channel to return to after a scan, kHz (0 = unknown).
    pub channel_khz: AtomicU32,
}

impl RackLink {
    pub const fn new() -> Self {
        RackLink {
            layouts: layout::Shared::new(),
            commands: Channel::new(),
            mix_names: BlockingMutex::new(RefCell::new([None; osrf_link_mode::MAX_RACK_MIXES])),
            mix_settings: BlockingMutex::new(RefCell::new([None; osrf_link_mode::MAX_RACK_MIXES])),
            status: Signal::new(),
            radio: Channel::new(),
            scan: ScanShared::new(),
            channel_khz: AtomicU32::new(0),
        }
    }
}

impl Default for RackLink {
    fn default() -> Self {
        Self::new()
    }
}

/// Common execution boundary for route-only and full mix patches. Failed commands
/// cannot become the next boot's settings. Storage observes only this published snapshot.
#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.mix_apply")]
#[inline(never)]
fn apply_mix<F: MixFeed>(feed: &mut F, link: &RackLink, labels: &osrf_audio::control::Labels,
    count: usize, mix: u8, route: osrf_audio::input::Route, master: Option<(i16, bool)>) -> bool {
    let p = mix as usize;
    if p >= count || master.is_some_and(|(g, _)| !(-900..=100).contains(&g)) { return false; }
    if feed.set_route(p, route).is_err() { return false; }
    if let Some((gain, mute)) = master { osrf_audio::gain::MASTER.set(p, gain, mute); }
    let (gain, mute) = osrf_audio::gain::MASTER.get(p).unwrap_or((0, false));
    if let Some(id) = labels.id(p).checked_sub(1) {
        link.mix_settings.lock(|c| {
            if let Some(dst) = c.borrow_mut().get_mut(id as usize) {
                *dst = Some(AppliedMix { left: route.left, right: route.right, gain, mute });
            }
        });
    }
    true
}

#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.mix_restore")]
#[inline(never)]
fn restore_mixes<F: MixFeed>(feed: &mut F, link: &RackLink, labels: &osrf_audio::control::Labels, count: usize) {
    let saved = link.mix_settings.lock(|c| *c.borrow());
    for (id, settings) in saved.iter().enumerate() {
        if let (Some(s), Some(p)) = (settings, labels.position_of(id as u8+1, count)) {
            let ok = apply_mix(feed, link, labels, count, p as u8,
                osrf_audio::input::Route::stereo(s.left, s.right), Some((s.gain, s.mute)));
            if ok { defmt::info!("rack: restored mix {} inputs {}/{} level {} dB/10 mute {}", id, s.left, s.right, s.gain, s.mute); }
            else { defmt::warn!("rack: stored mix {} settings do not fit this input/layout; defaults retained", id); }
        }
    }
    for p in 0..count {
        defmt::info!("rack: active mix {} name '{=str}'", labels.id(p).wrapping_sub(1), labels.label(p));
    }
}

#[cfg(test)]
mod mix_storage_tests {
    use super::*;
    use osrf_audio::input::{ChannelBlock, ChannelSource, Route, Router};
    struct Source;
    impl ChannelSource for Source {
        type Error = ();
        fn channels(&self) -> usize { 2 }
        async fn read_channels(&mut self, _: &mut [ChannelBlock]) -> Result<(), ()> { Ok(()) }
    }
    #[test]
    fn only_applied_settings_are_published_and_restore_by_stable_id() {
        let _guard=TEST_AUDIO_STATE.lock().unwrap();
        osrf_audio::gain::MASTER.reset();
        let link = RackLink::new();
        let mut labels = osrf_audio::control::Labels::new(&["A", "B"]);
        labels.set_id(0, 2); labels.set_id(1, 1);
        let defaults = [Route::stereo(0,1); MAX_MIXES];
        let mut feed = Router::new(Source, defaults);
        assert!(apply_mix(&mut feed, &link, &labels, 2, 0, Route::mono(1), Some((-120,true))));
        let saved = link.mix_settings.lock(|c| *c.borrow());
        assert_eq!(saved[0], None);
        assert_eq!(saved[1], Some(AppliedMix {left:1,right:1,gain:-120,mute:true}));
        // Invalid routes/gain/mix positions change neither running nor saved state.
        assert!(!apply_mix(&mut feed, &link, &labels, 2, 0, Route::mono(2), Some((0,false))));
        assert!(!apply_mix(&mut feed, &link, &labels, 2, 0, Route::mono(0), Some((101,false))));
        assert!(!apply_mix(&mut feed, &link, &labels, 2, 2, Route::mono(0), None));
        assert_eq!(feed.route(0), Route::mono(1));
        assert_eq!(osrf_audio::gain::MASTER.get(0), Some((-120,true)));
        assert_eq!(link.mix_settings.lock(|c| *c.borrow()), saved);
        // A fresh feed with rearranged carrier positions restores the stable mix.
        osrf_audio::gain::MASTER.reset();
        let labels = osrf_audio::control::Labels::new(&["A", "B"]);
        let mut fresh = Router::new(Source, defaults);
        restore_mixes(&mut fresh, &link, &labels, 2);
        assert_eq!(fresh.route(0), defaults[0]);
        assert_eq!(fresh.route(1), Route::mono(1));
        assert_eq!(osrf_audio::gain::MASTER.get(1), Some((-120,true)));
        // Route-only commands retain master controls in the durable snapshot.
        assert!(apply_mix(&mut fresh, &link, &labels, 2, 1, Route::mono(0), None));
        assert_eq!(link.mix_settings.lock(|c| c.borrow()[1]), Some(AppliedMix {left:0,right:0,gain:-120,mute:true}));
        // Saved channels absent on the current hardware cannot override defaults.
        link.mix_settings.lock(|c| c.borrow_mut()[0] = Some(AppliedMix {left:31,right:31,gain:50,mute:true}));
        restore_mixes(&mut fresh, &link, &labels, 2);
        assert_eq!(fresh.route(0), defaults[0]);
        assert_eq!(osrf_audio::gain::MASTER.get(0), Some((0,false)));
        // Rack-wide ID16 is independent of the current carrier's small layout.
        let mut high_id = labels; high_id.set_id(0,16);
        assert!(apply_mix(&mut fresh,&link,&high_id,2,0,Route::mono(1),Some((-50,false))));
        assert_eq!(link.mix_settings.lock(|c| c.borrow()[15]),Some(AppliedMix {left:1,right:1,gain:-50,mute:false}));
        osrf_audio::gain::MASTER.reset();
    }
}

/// A 24-bit peak magnitude as a meter level: 0 at −60 dBFS or below,
/// 100 at full scale, ~0.3 dB steps from an integer log2.
pub fn meter_level(peak: i32) -> u8 {
    if peak <= 0 {
        return 0;
    }
    let p = peak as u32;
    let lz = p.leading_zeros();
    let log2_int = 31 - lz as i32;
    // Four fraction bits from the bits after the leading one.
    let frac = ((p << (lz + 1)) >> 28) as i32; // 0..15
                                               // log2 in 1/16: (log2_int·16 + frac) − 23·16, times 6.02 dB / 16.
    let db_x100 = (log2_int * 16 + frac - 23 * 16) * 602 / 16; // dB × 100
    if db_x100 <= -6000 {
        0
    } else {
        ((db_x100 + 6000) * 100 / 6000).clamp(0, 100) as u8
    }
}

/// Rack: read audio, encode, transmit.  Never returns.
///
/// `feed` delivers every mix's block per period — normally an
/// `osrf_audio::input::Router` over the box's captures, whose routes say
/// which input channels each mix hears.  `slots` names the captures for
/// the UI; `link` carries its commands and the status snapshot (a
/// profile without a display passes one nobody reads).
pub async fn run_rack<P: Phy, F: MixFeed>(
    phy: &mut P,
    feed: &mut F,
    cfg: &LinkConfig,
    keys: &KeyStore,
    slots: &[osrf_audio::input::Slot],
    link: &RackLink,
    codecs: &'static mut RackCodecs,
) -> ! {
    run_rack_with::<_, _, CoreEncoder>(phy, feed, cfg, keys, slots, link, None, codecs).await
}

// ---- the encoders on another core ------------------------------------------
//
// A ring of jobs in RAM with two sequence counters, no executor on the
// encoder core: it spins on the counter, runs the codecs (RAM) and
// spins again.  An executor there woke on every SEV from this core and
// ran channel and executor code from flash, and the two cores sharing
// the XIP cache made this core's own step three times slower (2026-09-14).

const RING: usize = 4;

/// One period's audio in, the codecs' output back.
pub struct EncodeSlot {
    pub period: u32,
    pub n_mixes: u8,
    pub audio: [MixBlock; MAX_MIXES],
    pub out: osrf_audio::EncodedBlock,
}

pub struct EncodeRing {
    /// Jobs written (by the rack core); slot `seq % RING`.
    submitted: AtomicU32,
    /// Jobs finished (by the encoder core).
    done: AtomicU32,
    /// A link-mode change for the encoder core: `ALL` index + 1, 0 = none.
    mode_req: AtomicU32,
    slots: core::cell::UnsafeCell<[EncodeSlot; RING]>,
}

// SAFETY: each slot is written by one core and read by the other in
// turn, ordered by the acquire/release counters.
unsafe impl Sync for EncodeRing {}

impl EncodeRing {
    const fn new() -> Self {
        const SLOT: EncodeSlot = EncodeSlot {
            period: 0,
            n_mixes: 0,
            audio: [MixBlock::SILENCE; MAX_MIXES],
            out: osrf_audio::EncodedBlock::EMPTY,
        };
        EncodeRing {
            submitted: AtomicU32::new(0),
            done: AtomicU32::new(0),
            mode_req: AtomicU32::new(0),
            slots: core::cell::UnsafeCell::new([SLOT; RING]),
        }
    }
}

pub static ENCODE_RING: EncodeRing = EncodeRing::new();

/// The rack sends each audio block a group at a time as its frames come in (D49 S3,
/// `TxPump::step_streamed`); a bench switch the profile sets.
pub static RACK_STREAM: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Symbol-rate trim requests (D61): counts the pump adds to the radio's data rate between
/// steps (`Phy::trim_symbol_rate`), for a profile whose input clock the air follows.
pub static RATE_TRIM_REQUEST: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
/// The trim the PHY holds after the last request (counts).
pub static RATE_TRIM_NOW: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
/// No periodic stats prints from the audio loop (a bench switch; see the profile).
pub static STATS_QUIET: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// No stats lines from the audio task (the profile's OSRF_PACK_STATS): its counters go to
/// `PACK_COUNTS` every 64 steps and the profile sends them as a fixed binary record.  The
/// full set is ~10 long lines the audio task prints itself, ~100-190 us each, and the blocks
/// arriving meanwhile waited (2026-10-02).
pub static STATS_BRIEF: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// The audio task's counters for the profile's stats record (`STATS_BRIEF`): decoded,
/// concealed, gated, lost, bad tag, corrected bits, playout skips, playout resyncs.
pub static PACK_COUNTS: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];
/// With `PACK_COUNTS`: the receiver's reconfirm mutes (`AudioStats::reconfirms`, MP7).
pub static PACK_RECONFIRMS: AtomicU32 = AtomicU32::new(0);
/// With `PACK_COUNTS`, the receiver's two-copy figures: takes that checked a second copy
/// (paired), takes that played it (alternates), second copies kept (duplicates), stale.
pub static PACK_PAIR_COUNTS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// Labels windows the pack accepted (one per window, whichever radio's verified it), for the
/// profile's periodic stats line; with [`PACK_LABELS`], the set it took last.
pub static PACK_LABELS_ACCEPTED: AtomicU32 = AtomicU32::new(0);
/// The labels block the pack accepted last (names and mix ids by position), and how many
/// positions the carrier's layout has.
pub static PACK_LABELS: BlockingMutex<CriticalSectionRawMutex, Cell<Option<(osrf_audio::control::Labels, u8)>>> =
    BlockingMutex::new(Cell::new(None));

/// The first `n` names of `l` as `Mix A|Vocals` (a position without a name shows as nothing
/// between the bars), for a log line.
pub fn labels_text(l: &osrf_audio::control::Labels, n: usize) -> heapless::String<80> {
    let mut s = heapless::String::new();
    for p in 0..n.min(osrf_audio::control::MAX_LABELS) {
        if p > 0 {
            let _ = s.push('|');
        }
        let _ = s.push_str(l.label(p));
    }
    s
}

/// A labels window accepted (`ControlEvent::Labels`, `MixMoved` or `MixLeft`): counted, kept for
/// the stats line, and logged when the set differs from the one taken before (`last`).
fn note_labels(l: Option<&osrf_audio::control::Labels>, n: usize, last: &mut Option<osrf_audio::control::Labels>) {
    let count = PACK_LABELS_ACCEPTED.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let Some(l) = l else { return };
    PACK_LABELS.lock(|c| c.set(Some((*l, n as u8))));
    if last.as_ref() != Some(l) {
        defmt::info!("pack: labels now '{=str}' (labels window {} accepted)", labels_text(l, n).as_str(), count);
        *last = Some(*l);
    }
}
/// Bench: how long the pack's last 20 s stats burst held the audio task (us).
pub static STATS_BURST_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Bench: when (ms) the last stats burst started.
pub static STATS_BURST_AT_MS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The pack's playout lead minus its depth, in blocks, updated every step: what a DAC clock
/// A line of the pack's 20 s stats: logged, then a yield, so the burst never holds the thread
/// executor longer than one line (eight lines back to back held it 0.6-0.8 ms, over the
/// 0.67 ms playout lead: a few concealed periods every 20 s on the bench, 2026-09-30).
macro_rules! stat_line {
    ($($t:tt)*) => {{
        defmt::info!($($t)*);
        embassy_futures::yield_now().await;
    }};
}

/// trim loop (the profile's) holds at zero.  `i32::MIN` until the playout has started.
pub static PACK_LEAD_ERROR: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(i32::MIN);
/// The playout lead minus its depth, sampled only just after the period due has crossed the
/// stream's packet-handler header (periods 376-385 of each 750): the low point of the lead.
/// The header's three periods carry no audio while the DAC plays on, so the lead is a
/// sawtooth three blocks deep; the misses all sat at its low point (periods 376-380) while
/// the trim loop, sampling at random phase, held the average (2026-09-30).  Controlling the
/// low point holds exactly the margin those blocks need.  `i32::MIN` until sampled.
pub static PACK_LEAD_MIN_ERROR: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(i32::MIN);
/// Bench: the lead (periods) summed and counted at every audio step, for its average.
pub static PACK_LEAD_SUM: AtomicU32 = AtomicU32::new(0);
pub static PACK_LEAD_N: AtomicU32 = AtomicU32::new(0);
/// The playout's resyncs + restarts so far: a step in the lead, not a rate, so the trim
/// loop drops its integral when it changes.
pub static PACK_PLAYOUT_RESYNCS: AtomicU32 = AtomicU32::new(0);
/// The playout's returns to the same stream after a gap so far (`Playout::REJOIN_LEAD`): the
/// timeline did not move, so no output hold and no steps, but the trim leaves the return's
/// misses out of its slack (`DacTrim::set_rejoins`).
pub static PACK_PLAYOUT_REJOINS: AtomicU32 = AtomicU32::new(0);

/// Bench: concealed or gated blocks per wall-clock second, a five-minute ring the pack's stats
/// print in full (read back after a walk away from the probe with `probe-rs attach`).
pub const TRACE_SECONDS: usize = 300;
pub static CONCEALED_RING: [core::sync::atomic::AtomicU16; TRACE_SECONDS] =
    [const { core::sync::atomic::AtomicU16::new(0) }; TRACE_SECONDS];
static CONCEALED_SECOND: AtomicU32 = AtomicU32::new(u32::MAX);
fn note_concealed(n: u32) {
    let sec = Instant::now().as_secs() as u32;
    let slot = sec as usize % TRACE_SECONDS;
    if CONCEALED_SECOND.swap(sec, Ordering::Relaxed) != sec {
        CONCEALED_RING[slot].store(n as u16, Ordering::Relaxed);
    } else {
        CONCEALED_RING[slot].fetch_add(n as u16, Ordering::Relaxed);
    }
}

/// Cycles the encoder core spent in the last `encode_groups`, and a job
/// count: the rack reads these to report the codecs' real cost on core 1.
pub static ENCODE_CYCLES: AtomicU32 = AtomicU32::new(0);
pub static ENCODE_JOBS_DONE: AtomicU32 = AtomicU32::new(0);

/// The pump's view of the encoder core: an [`EncodeStage`] over the ring.
/// Jobs are collected in the order they were submitted.
pub struct CoreEncoder {
    next: u32,
}

impl CoreEncoder {
    pub const fn new() -> Self {
        CoreEncoder { next: 0 }
    }
}

impl Default for CoreEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl EncodeStage for CoreEncoder {
    async fn submit(&mut self, period: u32, audio: &[MixBlock]) {
        let r = &ENCODE_RING;
        let seq = r.submitted.load(Ordering::Relaxed);
        // never more than RING - 1 ahead of the encoder
        while seq.wrapping_sub(r.done.load(Ordering::Acquire)) >= RING as u32 - 1 {
            embassy_futures::yield_now().await;
        }
        // SAFETY: slot seq % RING is ours until `submitted` moves past it
        let slot = unsafe { &mut (*r.slots.get())[seq as usize % RING] };
        slot.period = period;
        slot.n_mixes = audio.len() as u8;
        slot.audio[..audio.len()].copy_from_slice(audio);
        r.submitted.store(seq.wrapping_add(1), Ordering::Release);
        sev();
    }
    async fn collect(&mut self, period: u32) -> osrf_audio::EncodedBlock {
        let r = &ENCODE_RING;
        let seq = self.next;
        while r.done.load(Ordering::Acquire).wrapping_sub(seq) == 0 {
            embassy_futures::yield_now().await;
        }
        // SAFETY: the encoder core released slot `seq` through `done`, and
        // the next write to it needs `done` two further on
        let slot = unsafe { &(*r.slots.get())[seq as usize % RING] };
        if slot.period != period {
            defmt::warn!("encoder core: job {} is period {}, wanted {}", seq, slot.period, period);
        }
        self.next = seq.wrapping_add(1);
        slot.out
    }
}

#[inline(always)]
fn dwt_cyc() -> u32 {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::ptr::read_volatile(0xE000_1004 as *const u32)
    }
    #[cfg(not(target_arch = "arm"))]
    {
        0
    }
}

#[inline(always)]
fn sev() {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("sev", options(nomem, nostack));
    }
}
#[inline(always)]
fn wfe() {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("wfe", options(nomem, nostack));
    }
}

/// A single-core pack's decoder trigger, as a `fn()` (as usize, 0 = none): called with every
/// job, check or mode change handed to the decoder, so a decoder run from an interrupt (the
/// Teensy pack, [`DecoderLoop`]) is pended for it.  The two-core Pico's decoder core waits in
/// a WFE that the SEV beside it wakes, and sets none.
pub static DECODER_KICK: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
#[inline(always)]
fn kick_decoder() {
    sev();
    let f = DECODER_KICK.load(Ordering::Relaxed);
    if f != 0 {
        // SAFETY: only ever set to a `fn()` (`DECODER_KICK`)
        let f: fn() = unsafe { core::mem::transmute::<usize, fn()>(f) };
        f();
    }
}

/// Tell the encoder core to rebuild its codecs for `MENU[i]`.
pub fn encoder_core_set_mode(i: u8) {
    ENCODE_RING.mode_req.store(i as u32 + 1, Ordering::Release);
}

/// The encoder core's loop, run directly on the second core (no
/// executor).  The codecs come from a static: four of them are ~76 KB.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
pub fn encoder_core(codecs: &'static mut [MixCodec; MAX_MIXES], layout: &'static [Width]) -> ! {
    // DWT cycle counter on this core (per-core on the M33) for ENCODE_CYCLES
    #[cfg(target_arch = "arm")]
    unsafe {
        let demcr = 0xE000_EDFC as *mut u32;
        core::ptr::write_volatile(demcr, core::ptr::read_volatile(demcr) | (1 << 24));
        let ctrl = 0xE000_1000 as *mut u32;
        core::ptr::write_volatile(ctrl, core::ptr::read_volatile(ctrl) | 1);
    }
    let r = &ENCODE_RING;
    let mut next = 0u32;
    loop {
        let req = r.mode_req.swap(0, Ordering::AcqRel);
        if req != 0 {
            if let Some(m) = osrf_link_mode::MENU.get(req as usize - 1) {
                // one mix at a time: a whole set is ~76 KB of stack
                for (k, c) in codecs.iter_mut().enumerate() {
                    c.rebuild(rack_codec(m, layout.get(k).copied().unwrap_or(Width::Mono)));
                }
            }
        }
        if r.submitted.load(Ordering::Acquire) == next {
            // idle: sleep until the rack core's SEV rather than hammer the
            // bus the other core is using
            wfe();
            continue;
        }
        // SAFETY: slot `next` was released to us by `submitted`
        let slot = unsafe { &mut (*r.slots.get())[next as usize % RING] };
        let [c0, c1, c2, c3] = &mut *codecs;
        let mut encs: [&mut dyn Encoder; MAX_MIXES] =
            [c0.encoder(), c1.encoder(), c2.encoder(), c3.encoder()];
        let n = slot.n_mixes as usize;
        let c0 = dwt_cyc();
        slot.out = osrf_audio::encode_groups(&mut encs[..n], &slot.audio[..n], n, slot.period);
        ENCODE_CYCLES.store(dwt_cyc().wrapping_sub(c0), Ordering::Relaxed);
        ENCODE_JOBS_DONE.fetch_add(1, Ordering::Relaxed);
        next = next.wrapping_add(1);
        r.done.store(next, Ordering::Release);
        sev();
    }
}

// ---- the decoder on another core -------------------------------------------

/// One period's decode job in, the decoded block back.
pub struct DecodeSlot {
    pub seq: u32,
    pub job: osrf_audio::DecodeJob,
    pub out: MixBlock,
    /// Bench: when the job was submitted and when it was done (timer ticks, us).
    pub submitted_at: u64,
    pub done_at: u64,
    /// The decoder could not do the job as asked (a redo whose saved state was gone or of
    /// the other kind, [`DECODER_REDO_MISSES`]): `out` is silence, to be concealed.
    pub failed: bool,
}
/// Bench: per job, us from submit to the decoder core picking it up, us from pick-up to done,
/// and us from done to the collect on this core.
pub static DECODE_WAKE_US: AtomicU32 = AtomicU32::new(0);
pub static DECODE_WALL_US: AtomicU32 = AtomicU32::new(0);
pub static DECODE_COLLECT_LAG_US: AtomicU32 = AtomicU32::new(0);

/// Decode slots: an arrival-driven pack decodes a few blocks ahead of the DAC and holds the
/// results here until they are due, so more than the encode ring's four.
const DECODE_SLOTS: usize = 8;

pub struct DecodeRing {
    submitted: AtomicU32,
    done: AtomicU32,
    /// Jobs whose result this core has taken back (a slot is free again after that, not
    /// after `done`: an arrival-driven pack collects a result blocks after it was done).
    collected: AtomicU32,
    /// Decoder change: low 16 bits are mode index + 1 (0 = none); high 16 bits
    /// select width (0 = retain, 1 = mono, 2 = stereo), published atomically.
    mode_req: AtomicU32,
    slots: core::cell::UnsafeCell<[DecodeSlot; DECODE_SLOTS]>,
}

// SAFETY: as for EncodeRing: each slot is written by one core and read by
// the other in turn, ordered by the acquire/release counters.
unsafe impl Sync for DecodeRing {}

impl DecodeRing {
    const fn new() -> Self {
        const SLOT: DecodeSlot = DecodeSlot {
            seq: 0,
            job: osrf_audio::DecodeJob::new(osrf_link_mode::Listen::Stereo),
            submitted_at: 0,
            done_at: 0,
            out: MixBlock::SILENCE,
            failed: false,
        };
        DecodeRing {
            submitted: AtomicU32::new(0),
            done: AtomicU32::new(0),
            collected: AtomicU32::new(0),
            mode_req: AtomicU32::new(0),
            slots: core::cell::UnsafeCell::new([SLOT; DECODE_SLOTS]),
        }
    }
}

pub static DECODE_RING: DecodeRing = DecodeRing::new();

/// D49 streaming follows the link mode (`LinkMode::streams_play`: `direct` only), set at start
/// and at every mode switch the pack follows (`ControlEvent::PlanChanged`).  Off: streaming
/// stays as the profile set it, for every mode.  Set by the profile (the Teensy pack, unless
/// `OSRF_PACK_STREAM` fixes it).
pub static STREAM_BY_MODE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Streaming for `mode` under [`STREAM_BY_MODE`]: changed only when the mode wants the other
/// way (`osrf_audio_runtime::set_streaming`, between steps; at a switch, after the receiver's
/// replan).
pub fn stream_follow_mode(mode: &LinkMode) {
    let on = mode.streams_play();
    if STREAM_BY_MODE.load(Ordering::Relaxed) && osrf_audio_runtime::STREAM_ON.load(Ordering::Relaxed) != on {
        defmt::info!("pack: mode {}: {}", mode.name, if on { "streamed (decoded and played a group at a time)" } else { "whole checked blocks" });
        osrf_audio_runtime::set_streaming(on);
    }
}

/// Takes' checks for the decoder core (`osrf_audio::check_block`, D49): the costly part of a
/// take, run there when it has room the audio task's core has not.  On when the profile sets
/// `DECODER_CHECKS` (the streaming pack).
pub static DECODER_CHECKS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
const CHECK_SLOTS: usize = 4;
pub struct CheckSlot {
    input: osrf_audio::CheckIn,
    out: osrf_audio::CheckOut,
}
pub struct CheckRing {
    submitted: AtomicU32,
    done: AtomicU32,
    slots: core::cell::UnsafeCell<[CheckSlot; CHECK_SLOTS]>,
    /// The key, plan and mix the checks are under: written by this core only while no check
    /// is out (`done == submitted`), read by the decoder core only while it runs one.
    ctx: core::cell::UnsafeCell<Option<(osrf_audio::BlockPlan, usize, osrf_crypto::stream::StreamKey)>>,
}
// SAFETY: as for DecodeRing; `ctx` as its doc says.
unsafe impl Sync for CheckRing {}
impl CheckRing {
    const fn new() -> Self {
        const EMPTY: [u8; osrf_audio::MAX_BLOCK_BYTES] = [0; osrf_audio::MAX_BLOCK_BYTES];
        const SLOT: CheckSlot = CheckSlot {
            input: osrf_audio::CheckIn { period: 0, len: 0, block: EMPTY },
            out: osrf_audio::CheckOut { block: EMPTY, corrected_mine: 0, corrected_all: 0, uncorrectable: None, erased: 0, tag_ok: false, tag_prefix: None },
        };
        CheckRing {
            submitted: AtomicU32::new(0),
            done: AtomicU32::new(0),
            slots: core::cell::UnsafeCell::new([SLOT; CHECK_SLOTS]),
            ctx: core::cell::UnsafeCell::new(None),
        }
    }
}
pub static CHECK_RING: CheckRing = CheckRing::new();
/// Bench: checks run on the decoder core, and their cycles.
pub static DECODER_CHECK_N: AtomicU32 = AtomicU32::new(0);
pub static DECODER_CHECK_CYCLES: AtomicU32 = AtomicU32::new(0);
/// Bench: the most cycles one decoder-core check took (a profile prints and resets it).
pub static DECODER_CHECK_WORST: AtomicU32 = AtomicU32::new(0);

/// The pack's view of the decoder core: a [`DecodeStage`] over the ring.
pub struct CoreDecoder {
    next: u32,
    /// The next check to collect, and the context generation the check ring holds.
    check_next: u32,
    ctx_gen: Option<u32>,
}

impl CoreDecoder {
    pub const fn new() -> Self {
        CoreDecoder { next: 0, check_next: 0, ctx_gen: None }
    }
}

impl Default for CoreDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl DecodeStage for CoreDecoder {
    fn can_submit(&self) -> bool {
        let r = &DECODE_RING;
        r.submitted.load(Ordering::Relaxed).wrapping_sub(r.collected.load(Ordering::Relaxed)) < DECODE_SLOTS as u32 - 1
    }
    fn collect_ready(&self) -> bool {
        DECODE_RING.done.load(Ordering::Acquire).wrapping_sub(self.next) != 0
    }
    async fn wait_collect_ready(&mut self) {
        core::future::poll_fn(|cx| {
            if self.collect_ready() {
                return core::task::Poll::Ready(());
            }
            DECODE_DONE_WAKER.register(cx.waker());
            if self.collect_ready() {
                return core::task::Poll::Ready(());
            }
            core::task::Poll::Pending
        })
        .await
    }
    fn checks(&self) -> bool {
        DECODER_CHECKS.load(Ordering::Relaxed)
    }
    fn can_submit_check(&self) -> bool {
        CHECK_RING.submitted.load(Ordering::Relaxed).wrapping_sub(self.check_next) < CHECK_SLOTS as u32
    }
    async fn submit_check(&mut self, ctx: (u32, &osrf_audio::BlockPlan, usize, &osrf_crypto::stream::StreamKey), input: &osrf_audio::CheckIn) {
        let r = &CHECK_RING;
        let n = r.submitted.load(Ordering::Relaxed);
        if self.ctx_gen != Some(ctx.0) {
            // a new key or plan: written once no check is out (rare: a key or a plan change)
            core::future::poll_fn(|cx| {
                if r.done.load(Ordering::Acquire) == n {
                    return core::task::Poll::Ready(());
                }
                DECODE_DONE_WAKER.register(cx.waker());
                if r.done.load(Ordering::Acquire) == n {
                    return core::task::Poll::Ready(());
                }
                core::task::Poll::Pending
            })
            .await;
            // SAFETY: no check is out, so the decoder core does not read it
            unsafe { *r.ctx.get() = Some((*ctx.1, ctx.2, ctx.3.clone())) };
            self.ctx_gen = Some(ctx.0);
        }
        // SAFETY: slot n is free (`can_submit_check`: its last result was collected) and ours
        // until `submitted` moves past it
        let slot = unsafe { &mut (*r.slots.get())[n as usize % CHECK_SLOTS] };
        slot.input = *input;
        r.submitted.store(n.wrapping_add(1), Ordering::Release);
        kick_decoder();
    }
    fn check_ready(&self) -> bool {
        CHECK_RING.done.load(Ordering::Acquire).wrapping_sub(self.check_next) != 0
    }
    async fn wait_check_ready(&mut self) {
        core::future::poll_fn(|cx| {
            if self.check_ready() {
                return core::task::Poll::Ready(());
            }
            DECODE_DONE_WAKER.register(cx.waker());
            if self.check_ready() {
                return core::task::Poll::Ready(());
            }
            core::task::Poll::Pending
        })
        .await
    }
    async fn collect_check(&mut self) -> osrf_audio::CheckOut {
        self.wait_check_ready().await;
        // SAFETY: released to us through `done`; not written again before we move past it
        let out = unsafe { (*CHECK_RING.slots.get())[self.check_next as usize % CHECK_SLOTS].out };
        self.check_next = self.check_next.wrapping_add(1);
        out
    }
    async fn submit(&mut self, seq: u32, job: &osrf_audio::DecodeJob) {
        let r = &DECODE_RING;
        let n = r.submitted.load(Ordering::Relaxed);
        // a full ring: sleep until a result is collected (see `collect`; the decoder core's
        // wake covers the case where that is what the collect was waiting for)
        core::future::poll_fn(|cx| {
            let full = || n.wrapping_sub(r.collected.load(Ordering::Acquire)) >= DECODE_SLOTS as u32 - 1;
            if !full() {
                return core::task::Poll::Ready(());
            }
            DECODE_DONE_WAKER.register(cx.waker());
            if !full() {
                return core::task::Poll::Ready(());
            }
            DECODE_WAITS.fetch_add(1, Ordering::Relaxed);
            core::task::Poll::Pending
        })
        .await;
        // SAFETY: slot n % DECODE_SLOTS is ours until `submitted` moves past it
        let slot = unsafe { &mut (*r.slots.get())[n as usize % DECODE_SLOTS] };
        slot.seq = seq;
        slot.job = *job;
        slot.submitted_at = embassy_time::Instant::now().as_micros();
        r.submitted.store(n.wrapping_add(1), Ordering::Release);
        kick_decoder();
    }
    async fn collect(&mut self, seq: u32) -> MixBlock {
        self.collect_marked(seq).await.0
    }
    async fn collect_marked(&mut self, seq: u32) -> (MixBlock, bool) {
        let r = &DECODE_RING;
        let n = self.next;
        // Normally the job (submitted a step ago) is done.  Otherwise wait for the decoder
        // core's wake: a yield_now loop here spun the thread executor through both tasks
        // (~21 us a step of "busy" that was nothing, and no idle for the executor to sleep in;
        // a WFE would have held the radio task off), 2026-09-28.
        core::future::poll_fn(|cx| {
            if r.done.load(Ordering::Acquire).wrapping_sub(n) != 0 {
                return core::task::Poll::Ready(());
            }
            DECODE_DONE_WAKER.register(cx.waker());
            if r.done.load(Ordering::Acquire).wrapping_sub(n) != 0 {
                return core::task::Poll::Ready(());
            }
            DECODE_WAITS.fetch_add(1, Ordering::Relaxed);
            core::task::Poll::Pending
        })
        .await;
        // SAFETY: released to us through `done`; the next write to it needs
        // `collected` to move past it
        let slot = unsafe { &(*r.slots.get())[n as usize % DECODE_SLOTS] };
        DECODE_COLLECT_LAG_US.fetch_add(embassy_time::Instant::now().as_micros().wrapping_sub(slot.done_at) as u32, Ordering::Relaxed);
        if slot.seq != seq {
            defmt::warn!("decoder core: job {} is seq {}, wanted {}", n, slot.seq, seq);
        }
        let out = (slot.out, slot.failed);
        self.next = n.wrapping_add(1);
        r.collected.store(self.next, Ordering::Release);
        out
    }
}

/// Woken by the decoder core after every job (from core 1: the waker's critical section
/// is the multicore one and the thread executor's pender is a SEV, which reaches both cores).
static DECODE_DONE_WAKER: embassy_sync::waitqueue::AtomicWaker = embassy_sync::waitqueue::AtomicWaker::new();
/// Bench: times the audio task actually had to wait for the decoder core.
pub static DECODE_WAITS: AtomicU32 = AtomicU32::new(0);

/// Bench: the decode ring's counters (submitted, done, collected) and the pending mode request.
pub fn decode_ring_counters() -> [u32; 4] {
    let r = &DECODE_RING;
    [r.submitted.load(Ordering::Relaxed), r.done.load(Ordering::Relaxed), r.collected.load(Ordering::Relaxed), r.mode_req.load(Ordering::Relaxed)]
}

/// Change only the mode, retaining the decoder's current width. Use
/// `decoder_core_set_profile` when a layout or user selection can change width.
pub fn decoder_core_set_mode(i: u8) {
    DECODE_RING.mode_req.store(i as u32 + 1, Ordering::Release);
    kick_decoder();
}

/// Atomically publish both the mode and destination width. A layout edit or mix move may
/// change width even when its link mode stays the same. The decoder consumes this before
/// the next job; sending separate requests could rebuild only half the new configuration.
pub fn decoder_core_set_profile(i: u8, width: Width) {
    let width = match width { Width::Mono => 1u32, Width::Stereo => 2 };
    DECODE_RING.mode_req.store((i as u32 + 1) | (width << 16), Ordering::Release);
    kick_decoder();
}
fn decoder_request(req: u32, current: Width) -> Option<(&'static LinkMode, Width)> {
    let index = (req & 0xffff).checked_sub(1)? as usize;
    let width = match req >> 16 {
        0 => current, // compatibility for callers changing mode only
        1 => Width::Mono,
        2 => Width::Stereo,
        _ => return None,
    };
    Some((*osrf_link_mode::MENU.get(index)?, width))
}

/// Bench: DWT cycles spent in the codec on the decoder core, and jobs done (the core must have
/// its cycle counter enabled, as `decoder_stage` on the Pico does).
pub static DECODER_CORE_CYCLES: AtomicU32 = AtomicU32::new(0);
pub static DECODER_CORE_JOBS: AtomicU32 = AtomicU32::new(0);
#[inline(always)]
fn dwt_cycles() -> u32 {
    #[cfg(target_os = "none")]
    unsafe {
        core::ptr::read_volatile(0xE000_1004 as *const u32)
    }
    #[cfg(not(target_os = "none"))]
    {
        0
    }
}

/// A [`MixCodec`]'s decoder state ([`osrf_codec::fx::DecoderSnapshot`]).
#[derive(Clone, Copy)]
pub enum DecSnap {
    Subband(SubbandDecState),
    Fullband(osrf_codec::fx::FullbandDecState),
    /// PCM keeps no state.
    Pcm,
}

impl MixCodec {
    pub fn save_decoder(&self) -> DecSnap {
        match self {
            MixCodec::Subband(c) => DecSnap::Subband(c.save_decoder()),
            #[cfg(feature = "shaped-encoder")]
            MixCodec::SubbandNs(c) => DecSnap::Subband(c.inner().save_decoder()),
            MixCodec::Fullband(c) => DecSnap::Fullband(c.save_decoder()),
            MixCodec::Pcm(_) => DecSnap::Pcm,
        }
    }
    /// [`Self::save_decoder`] into an existing state, in place (a move of the whole enum per
    /// block cost ~11 500 cycles on the decoder core, 2026-10-01).
    pub fn save_decoder_into(&self, out: &mut DecSnap) {
        match (self, &mut *out) {
            (MixCodec::Subband(c), DecSnap::Subband(st)) => c.save_decoder_into(st),
            #[cfg(feature = "shaped-encoder")]
            (MixCodec::SubbandNs(c), DecSnap::Subband(st)) => c.inner().save_decoder_into(st),
            (MixCodec::Fullband(c), DecSnap::Fullband(st)) => c.save_decoder_into(st),
            (MixCodec::Pcm(_), DecSnap::Pcm) => {}
            _ => *out = self.save_decoder(),
        }
    }
    /// Put a saved state back; a state of the other kind (a mode change between) is ignored.
    pub fn restore_decoder(&mut self, s: &DecSnap) -> bool {
        match (self, s) {
            (MixCodec::Subband(c), DecSnap::Subband(st)) => c.restore_decoder(st),
            #[cfg(feature = "shaped-encoder")]
            (MixCodec::SubbandNs(c), DecSnap::Subband(st)) => c.inner_mut().restore_decoder(st),
            (MixCodec::Fullband(c), DecSnap::Fullband(st)) => c.restore_decoder(st),
            (MixCodec::Pcm(_), DecSnap::Pcm) => {}
            _ => return false,
        }
        true
    }
}

/// The decoder's state at the start of the blocks being streamed (D49 S2b), for a redo, by
/// `DecodeJob::slot` (period % STATE_SLOTS: the block taken next and the ones after it); only the
/// decoder core touches it.  A static: core 1's stack holds ~37 KB of its 64 already.  The
/// decoder's own state only: a copy of the whole codec cost ~90 us a block (2026-10-01).
static mut DECODER_SAVED: [Option<DecSnap>; osrf_audio::STATE_SLOTS] = [const { None }; osrf_audio::STATE_SLOTS];
/// Bench: streamed blocks' state copies and redos on the decoder core, and the copy's cycles.
pub static DECODER_SNAPSHOTS: AtomicU32 = AtomicU32::new(0);
pub static DECODER_REDOS: AtomicU32 = AtomicU32::new(0);
/// Redos whose saved state was not there (`rebuild_codec` cleared it: a mode change with the
/// redo in flight) or was of the other codec: not decoded (from the state the decoder had
/// moved on to, it would play wrong audio and say nothing), the block concealed instead.
pub static DECODER_REDO_MISSES: AtomicU32 = AtomicU32::new(0);
pub static DECODER_SNAPSHOT_CYCLES: AtomicU32 = AtomicU32::new(0);

/// The decoder core's loop, run directly on the second core (no
/// executor); `codec` from a static.
#[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
pub fn decoder_core(codec: &'static mut MixCodec, width: Width) -> ! {
    let mut dl = DecoderLoop::new(codec, width);
    loop {
        if !dl.poll() {
            wfe();
        }
    }
}

/// A link-mode change on the decoder: a new codec.  Out of line, as is the first snapshot of
/// a slot: each builds a whole codec state (18.8 KB) as a temporary, and inlined into
/// [`DecoderLoop::poll`] that frame was taken by every job (2026-10-06, the Teensy pack's
/// decoder interrupt).
#[inline(never)]
fn rebuild_codec(codec: &mut MixCodec, saved: &mut [Option<DecSnap>; osrf_audio::STATE_SLOTS], req: u32, width: &mut Width) {
    if let Some((m, next_width)) = decoder_request(req, *width) {
        *width = next_width;
        codec.rebuild(m.codec(next_width));
        *saved = [const { None }; osrf_audio::STATE_SLOTS];
    }
}
#[inline(never)]
fn first_snapshot(codec: &MixCodec, slot: &mut Option<DecSnap>) {
    *slot = Some(codec.save_decoder());
}

/// The decoder's side of the decode and check rings: [`decoder_core`] polls it on the second
/// core; a single-core pack polls it from an interrupt under the audio task's, pended by
/// [`DECODER_KICK`], until it has nothing left.
pub struct DecoderLoop {
    codec: &'static mut MixCodec,
    width: Width,
    next: u32,
    check_next: u32,
}

impl DecoderLoop {
    pub fn new(codec: &'static mut MixCodec, width: Width) -> Self {
        DecoderLoop { codec, width, next: 0, check_next: 0 }
    }

    /// One job, if one is waiting: a decode first, else a take's check.  Whether there was one.
    #[cfg_attr(feature = "ram-code", link_section = ".data.osrf_audio_hot")]
    pub fn poll(&mut self) -> bool {
        let r = &DECODE_RING;
        let codec = &mut *self.codec;
        // SAFETY: only the decoder (one loop, one context) ever touches it
        let saved = unsafe { &mut *core::ptr::addr_of_mut!(DECODER_SAVED) };
        let req = r.mode_req.swap(0, Ordering::AcqRel);
        if req != 0 {
            rebuild_codec(codec, saved, req, &mut self.width);
        }
        if r.submitted.load(Ordering::Acquire) == self.next {
            // no decode job: a take's check, if one is waiting (decode jobs go first: a check
            // is ~60 us that a block's first groups would otherwise wait behind)
            let k = &CHECK_RING;
            if k.submitted.load(Ordering::Acquire) != self.check_next {
                let c0 = dwt_cycles();
                // SAFETY: released to us through `submitted`; `ctx` is not written while a
                // check is out
                let slot = unsafe { &mut (*k.slots.get())[self.check_next as usize % CHECK_SLOTS] };
                if let Some((plan, mix, key)) = unsafe { (*k.ctx.get()).as_ref() } {
                    slot.out = osrf_audio::check_block(plan, *mix, key, &slot.input);
                }
                let dc = dwt_cycles().wrapping_sub(c0);
                DECODER_CHECK_CYCLES.fetch_add(dc, Ordering::Relaxed);
                DECODER_CHECK_WORST.fetch_max(dc, Ordering::Relaxed);
                DECODER_CHECK_N.fetch_add(1, Ordering::Relaxed);
                self.check_next = self.check_next.wrapping_add(1);
                k.done.store(self.check_next, Ordering::Release);
                sev();
                DECODE_DONE_WAKER.wake();
                return true;
            }
            return false;
        }
        // SAFETY: slot `next` was released to us by `submitted`
        let slot = unsafe { &mut (*r.slots.get())[self.next as usize % DECODE_SLOTS] };
        let woke = embassy_time::Instant::now().as_micros();
        DECODE_WAKE_US.fetch_add(woke.wrapping_sub(slot.submitted_at) as u32, Ordering::Relaxed);
        slot.out = MixBlock::SILENCE;
        let c0 = dwt_cycles();
        let k = slot.job.slot as usize % osrf_audio::STATE_SLOTS;
        slot.failed = false;
        if slot.job.restore {
            if saved[k].as_ref().is_some_and(|s| codec.restore_decoder(s)) {
                DECODER_REDOS.fetch_add(1, Ordering::Relaxed);
            } else {
                // no state to redo from: the job is not decoded, its block concealed
                DECODER_REDO_MISSES.fetch_add(1, Ordering::Relaxed);
                slot.failed = true;
            }
        }
        if slot.job.snapshot && !slot.failed {
            match saved[k].as_mut() {
                Some(s) => codec.save_decoder_into(s),
                None => first_snapshot(codec, &mut saved[k]),
            }
            DECODER_SNAPSHOTS.fetch_add(1, Ordering::Relaxed);
            DECODER_SNAPSHOT_CYCLES.fetch_add(dwt_cycles().wrapping_sub(c0), Ordering::Relaxed);
        }
        if !slot.failed {
            slot.job.replay(codec.decoder(), &mut slot.out);
        }
        DECODER_CORE_CYCLES.fetch_add(dwt_cycles().wrapping_sub(c0), Ordering::Relaxed);
        slot.done_at = embassy_time::Instant::now().as_micros();
        DECODE_WALL_US.fetch_add(slot.done_at.wrapping_sub(woke) as u32, Ordering::Relaxed);
        DECODER_CORE_JOBS.fetch_add(1, Ordering::Relaxed);
        self.next = self.next.wrapping_add(1);
        r.done.store(self.next, Ordering::Release);
        sev();
        DECODE_DONE_WAKER.wake();
        true
    }
}

/// [`run_rack`] with the codecs behind `stage` when one is given (the
/// encoder core); the local codecs then only serve the start-up
/// measurement.
#[allow(clippy::too_many_arguments)]
pub async fn run_rack_with<P: Phy, F: MixFeed, E: EncodeStage>(
    phy: &mut P,
    feed: &mut F,
    cfg: &LinkConfig,
    keys: &KeyStore,
    slots: &[osrf_audio::input::Slot],
    link: &RackLink,
    mut stage: Option<&mut E>,
    codecs: &'static mut RackCodecs,
) -> ! {
    let caps = layout::Caps {modes:cfg.modes,payload_bytes:phy.max_frame_len(0).min(osrf_audio::MAX_BLOCK_BYTES),in_band:cfg.in_band_control,
        fixed:stage.is_some().then_some(cfg.layout),mixed_width:false};
    let boot = link.layouts.initialize(caps,cfg,cfg!(feature="native-layout")&&feed.supports_route_batch());
    let boot_profile = caps.profile(&boot.layout).unwrap_or_else(|_|osrf_link_mode::profiles::find(cfg.mode(),cfg.layout).expect("configured profile"));
    let mut active_layout = boot_profile.layout;
    let mut mode = boot_profile.mode;
    let mut plan = BlockPlan::new(mode, active_layout).unwrap();
    let mut n = plan.n_mixes;
    let mut pending_layout: Option<layout::Request> = None;
    let mut layout = frame_layout(&plan, phy);
    defmt::info!(
        "rack '{}': mode {} layout {} ({} mixes), {} bytes/block, {} blocks/frame ({} bytes), key '{}' id {=u32:#010x}",
        cfg.name,
        mode.name,
        osrf_link_mode::layouts::id(active_layout).unwrap_or(0),
        n,
        plan.bytes(),
        layout.blocks_per_frame,
        layout.frame_bytes(),
        keys.active_name(),
        keys.device_id
    );
    defmt::info!(
        "rack: noise-shaped encoders (standard, clear stereo) {}",
        if RACK_NS { "on" } else if cfg!(feature = "shaped-encoder") { "off (OSRF_RACK_NS=0)" } else { "off (not in this build)" }
    );
    // SAFETY: the caller's storage, initialised here and borrowed once (the rack's main loop
    // never returns)
    let codecs: &mut [MixCodec; MAX_MIXES] = {
        codecs_into(codecs, mode, active_layout);
        unsafe { codecs.assume_init_mut() }
    };
    // DWT cycle counter for the pack_block stage probe (osrf_audio::ENCODE_PROBE); the M7
    // wants the DWT unlocked (LAR) before its control register takes a write
    #[cfg(target_arch = "arm")]
    unsafe {
        let demcr = 0xE000_EDFC as *mut u32;
        core::ptr::write_volatile(demcr, core::ptr::read_volatile(demcr) | (1 << 24));
        core::ptr::write_volatile(0xE000_1FB0 as *mut u32, 0xC5AC_CE55);
        let ctrl = 0xE000_1000 as *mut u32;
        core::ptr::write_volatile(ctrl, core::ptr::read_volatile(ctrl) | 1);
    }
    let mut pump = TxPump::new(plan, keys.active_key(), keys.device_id, layout, cfg.labels, cfg.stream_crypto);
    pump.set_gapless(cfg.rate_match);
    if cfg.in_band_control && !pump.set_in_band_control(phy.max_frame_len(0)) {
        defmt::warn!("rack: in-band control refused: the plan fills the block");
    }
    {
        // bench aid: what a block costs here, codec alone and with the block's tag/FEC/packing
        let mut audio = [osrf_audio::MixBlock::SILENCE; MAX_MIXES];
        for (k, m) in audio.iter_mut().enumerate() {
            for g in 0..osrf_audio::GROUPS_PER_BLOCK {
                for i in 0..m.left[g].len() {
                    let v = (((g * 4 + i) as i32 * 9973 + k as i32 * 31) % 20000 - 10000) << 8;
                    m.left[g][i] = v;
                    m.right[g][i] = -v;
                }
            }
        }
        let [c0, c1, c2, c3] = &mut *codecs;
        let mut encs: [&mut dyn Encoder; MAX_MIXES] =
            [c0.encoder(), c1.encoder(), c2.encoder(), c3.encoder()];
        let t0 = Instant::now();
        for _ in 0..300 {
            for g in 0..osrf_audio::GROUPS_PER_BLOCK {
                let _ = encs[0].encode(&audio[0].left[g], &audio[0].right[g]);
            }
        }
        let codec_us = t0.elapsed().as_micros() / 300;
        let mut block = [0u8; osrf_audio::MAX_BLOCK_BYTES];
        let t0 = Instant::now();
        for p in 0..300u32 {
            let _ = pump.tx_mut().encode_block(p, &mut encs[..n], &audio[..n], &mut block);
        }
        let block_us = t0.elapsed().as_micros() / 300;
        defmt::info!("rack: one block costs {} us in the codec, {} us with tag/FEC/packing", codec_us, block_us);
        {
            let key = osrf_crypto::stream::StreamKey::with_kind(cfg.stream_crypto, keys.active_key(), 1);
            let t0 = Instant::now();
            let mut acc = 0u32;
            for p in 0..300u32 {
                acc = acc.wrapping_add(key.tag8(p, &block[..11]) as u32);
            }
            let tag_us = t0.elapsed().as_micros() / 300;
            let t0 = Instant::now();
            for p in 0..300u32 {
                key.xor_keystream(p, &mut block[..11]);
            }
            let ks_us = t0.elapsed().as_micros() / 300;
            let bch_us = match pump.plan().mixes[0].code {
                Some(code) => {
                    let mut scratch = [0u8; 32];
                    let t0 = Instant::now();
                    for _ in 0..300 {
                        code.encode(&mut scratch, 0);
                    }
                    t0.elapsed().as_micros() / 300
                }
                None => 0,
            };
            defmt::info!("rack: per block: tag {} us, keystream {} us, BCH encode {} us (acc {})", tag_us, ks_us, bch_us, acc);
        }
        pump = TxPump::new(plan, keys.active_key(), keys.device_id, layout, cfg.labels, cfg.stream_crypto);
        link.mix_names.lock(|c| {
            for (id, name) in c.borrow().iter().enumerate() {
                if let (Some(name), Some(p)) = (name, pump.labels().position_of(id as u8 + 1, active_layout.len())) {
                    let _ = pump.set_label(p, core::str::from_utf8(name).unwrap_or(""));
                }
            }
        });
        pump.set_gapless(cfg.rate_match);
        if cfg.in_band_control && !pump.set_in_band_control(phy.max_frame_len(0)) {
            defmt::warn!("rack: in-band control refused: the plan fills the block");
        }
        rebuild_codecs(codecs, mode, active_layout);
    }
    let mut next_meter = Instant::now() + Duration::from_millis(100);
    let mut ticks: u32 = 0;
    let (mut step_us, mut step_max) = (0u32, 0u32);
    let mut last_split = (0u32, 0u32, 0u32, 0u32, 0u32);
    let mut rate_trim_test = RateTrimTest::from_env(Instant::now());
    let mut gain_bench = GainBench::from_env(Instant::now());
    // Defaults belong to the image's original IDs, never a new occupant of that position.
    if cfg!(feature="native-layout") || link.layouts.has_record() {
        layout::seed(feed,link,pump.labels(),cfg.layout.len());
    }
    // Saved settings are indexed by ID, so install the boot placement before restoring them.
    for (p,m) in boot.layout.entries.iter().filter(|m|m.active).enumerate() {pump.set_mix_id(p,m.id+1);}
    restore_mixes(feed, link, pump.labels(), active_layout.len());
    if feed.supports_route_batch() && (cfg!(feature="native-layout") || link.layouts.has_record()) {
        match layout::routes(feed,link,&boot.layout) {
            Ok(settings)=>layout::place(link,&mut pump,cfg,&boot.layout,&settings),
            Err(_)=>{
                let _=feed.set_routes(&[osrf_audio::input::Route::SILENT;MAX_MIXES][..n]);
                defmt::warn!("rack: stored layout inputs unavailable; output held silent");
            },
        }
    }
    let mut mode_bench = ModeBench::from_env(Instant::now(), cfg);
    loop {
        if let Some(sw) = layout::service(feed,link,cfg,&caps,&mut pump,&mut pending_layout) {
                if let Some(p) = sw.plan {
                    mode = p.mode;
                    plan = p;
                    active_layout = p.layout;
                    n = p.n_mixes;
                    // fresh encoders for the new codec, from their power-on state
                    rebuild_codecs(codecs, mode, active_layout);
                    if stage.is_some() {
                        encoder_core_set_mode(osrf_link_mode::menu_index(mode).unwrap_or(0));
                    }
                    if !cfg.in_band_control {
                        layout = frame_layout(&plan, phy);
                        pump.set_frame_layout(layout);
                    }
                    defmt::info!("rack: link mode {} from period {} (generation {})", mode.name, sw.at, plan.generation);
                }
                if let Some(r) = sw.radio {
                    // the Si4463 stream PHYs run one profile and refuse (the FG23 PHY is to implement it)
                    if let Err(e) = phy.set_radio_profile(r).await {
                        defmt::warn!("rack: radio profile {} refused: {}", r, defmt::Debug2Format(&e));
                    }
                }
        }
        // a held follow falls due: the announcement stops and the radio moves before the step
        // that sends its period (a one-carrier rack only ever holds a whole-carrier retune)
        if pump.follow_due() {
            if let Some(f) = pump.apply_follow() {
                let khz = f.announcement.khz();
                defmt::info!("rack: follow hold over at period {}: retuning to {} kHz", f.at, khz);
                radio_command(phy, RadioCommand::Frequency(khz), &link.scan, &link.channel_khz, &link.radio).await;
            }
        }
        let [c0, c1, c2, c3] = &mut *codecs;
        let mut encs: [&mut dyn Encoder; MAX_MIXES] =
            [c0.encoder(), c1.encoder(), c2.encoder(), c3.encoder()];
        // A step runs to completion: dropping it mid-frame (as a select
        // against the meter tick did) abandons a transmission on a packet
        // PHY, which wedged the SX1262 within seconds on the bench.
        // Commands and the meters are looked at between frames.
        let t0 = Instant::now();
        let clock = || Instant::now().as_micros() as u32;
        let r = match stage.as_deref_mut() {
            Some(st) => pump.step_pipelined(phy, feed, st, Some(&clock)).await,
            None if RACK_STREAM.load(Ordering::Relaxed) => pump.step_streamed(phy, feed, &mut encs[..n], Some(&clock)).await,
            None => pump.step_timed(phy, feed, &mut encs[..n], Some(&clock)).await,
        };
        if let Err(e) = r {
            defmt::warn!("rack: tx error {}", defmt::Debug2Format(&e));
        }
        let dt = t0.elapsed().as_micros() as u32;
        step_us += dt;
        step_max = step_max.max(dt);
        while let Ok(cmd) = link.radio.try_receive() {
            defmt::info!("rack: radio {:?}", cmd);
            radio_command(phy, cmd, &link.scan, &link.channel_khz, &link.radio).await;
        }
        gain_bench.due(Instant::now());
        mode_bench.due(Instant::now(), link);
        // the bench test's steps and the profile's requests (D61) through one call
        let tested = rate_trim_test.due(Instant::now());
        let steps = tested.unwrap_or(0) + RATE_TRIM_REQUEST.swap(0, Ordering::Relaxed);
        if steps != 0 {
            match phy.trim_symbol_rate(steps).await {
                Ok(total) => {
                    RATE_TRIM_NOW.store(total, Ordering::Relaxed);
                    if tested.is_some() {
                        defmt::info!("rack: symbol rate trim {} counts (total {})", steps, total);
                    }
                }
                Err(_) => defmt::warn!("rack: symbol rate trim {} refused", steps),
            }
        }
        let meter_due = Instant::now() >= next_meter;
        let command = link.commands.try_receive().ok();
        let command = if link.layouts.busy() {
            if command.is_some() {defmt::warn!("rack: command refused during layout transition");}
            None
        } else {command};
        match (command, meter_due) {
            (None, false) => {}
            (Some(cmd), _) => {
                defmt::info!("rack: command {:?}", cmd);
                match cmd {
                    RackCommand::Route { mix, left, right } => {
                        let r = osrf_audio::input::Route::stereo(left, right);
                        if !apply_mix(feed, link, pump.labels(), active_layout.len(), mix, r, None) {
                            defmt::warn!("rack: route refused");
                        }
                    }
                    RackCommand::MixSettings { mix, left, right, gain, mute } => {
                        if !apply_mix(feed, link, pump.labels(), active_layout.len(), mix,
                            osrf_audio::input::Route::stereo(left, right), Some((gain, mute))) {
                            defmt::warn!("rack: mix settings refused");
                        }
                    }
                    RackCommand::LinkMode(i) => match osrf_link_mode::MENU.get(i as usize) {
                        Some(m) if cfg.modes.iter().any(|allowed|allowed.id==m.id) && m.fits(active_layout) => {
                            // announced now, made SWITCH_HOLD periods on (rack-local, never sent)
                            let at = pump.period().wrapping_add(osrf_audio_runtime::SWITCH_HOLD);
                            match pump.schedule_switch(Some((m, active_layout)), None, at) {
                                Ok(()) => defmt::info!("rack: link mode {} announced, switching at period {}", m.name, at),
                                Err(e) => defmt::warn!("rack: mode {} refused: {}", m.name, defmt::Debug2Format(&e)),
                            }
                        }
                        Some(m) => {
                            defmt::warn!("rack: mode {} does not fit this layout", m.name)
                        }
                        None => defmt::warn!("rack: no link mode {}", i),
                    },
                    RackCommand::Label { mix, name } => {
                        let text = core::str::from_utf8(&name).unwrap_or("\u{0}");
                        if let Err(e) = pump.set_label(mix as usize, text) {
                            defmt::warn!("rack: mix {} name refused: {}", mix, e.message());
                        }
                    }
                    RackCommand::MixName { id, name } => {
                        let text = core::str::from_utf8(&name).unwrap_or("\u{0}");
                        let air = id.wrapping_add(1);
                        match pump.labels().position_of(air, active_layout.len()) {
                            Some(p) => match pump.set_label(p, text) {
                                Ok(()) => {
                                    link.mix_names.lock(|c| {
                                        if let Some(dst) = c.borrow_mut().get_mut(id as usize) {
                                            *dst = Some(name);
                                        }
                                    });
                                    defmt::info!(
                                        "rack: mix {} named '{}' at position {}, from the labels window after period {}",
                                        id,
                                        pump.labels().label(p),
                                        p,
                                        pump.period()
                                    );
                                },
                                Err(e) => defmt::warn!("rack: mix {} name refused: {}", id, e.message()),
                            },
                            None => defmt::warn!("rack: mix {} is not on this carrier: name not set", id),
                        }
                    }
                    RackCommand::MixId { mix, id } => {
                        if !pump.set_mix_id(mix as usize, id) {
                            defmt::warn!("rack: mix id {} refused for position {} (1..=63, 0 for none)", id, mix);
                        }
                    }
                    RackCommand::Retune { khz } => {
                        let at = pump.period().wrapping_add(osrf_audio_runtime::FOLLOW_HOLD);
                        match pump.schedule_retune(khz, at) {
                            Ok(()) => defmt::info!("rack: retune to {} kHz announced, moving at period {}", khz, at),
                            Err(e) => defmt::warn!("rack: retune to {} kHz refused: {}", khz, defmt::Debug2Format(&e)),
                        }
                    }
                }
                publish_rack(feed, slots, active_layout, pump.labels(), link);
            }
            (None, true) => {
                next_meter += Duration::from_millis(100);
                publish_rack(feed, slots, active_layout, pump.labels(), link);
                ticks = ticks.wrapping_add(1);
                if !ticks.is_multiple_of(10) {
                    continue;
                }
                let s = pump.stats;
                defmt::info!(
                    "rack: {} blocks, {} frames, {} skipped (largest jump {} at {:?}), {} tx errors, {} source errors; input peaks L {} R {} of 0x7fffff; samples {:?}; steps {} us busy, max {} us; feed {} encode {} (submit {} collect {}) tx {} us",
                    s.blocks,
                    s.frames,
                    s.skipped,
                    s.largest_jump,
                    s.last_jump,
                    s.tx_errors,
                    s.source_errors,
                    feed.input_peak(0),
                    feed.input_peak(1),
                    s.last_samples,
                    step_us,
                    step_max,
                    s.feed_us.wrapping_sub(last_split.0),
                    s.encode_us.wrapping_sub(last_split.1),
                    s.submit_us.wrapping_sub(last_split.3),
                    s.collect_us.wrapping_sub(last_split.4),
                    s.tx_us.wrapping_sub(last_split.2)
                );
                {
                    let se = |k: usize, i: usize| osrf_audio_runtime::STEP_LAST[k][i].load(Ordering::Relaxed);
                    let ms = |i: usize| osrf_audio::input::MATCH_STATS[i].load(Ordering::Relaxed);
                    defmt::info!(
                        "rack: sample steps in the captured audio: {} events, largest d2/prev-block-max x100 this interval {}; last (period, d2, ch<<8|index): ({}, {}, {=u32:#x}) ({}, {}, {=u32:#x}) ({}, {}, {=u32:#x}) ({}, {}, {=u32:#x}); matcher starved {} overflowed {} ratio {} ppm fill {} samples",
                        osrf_audio_runtime::STEP_EVENTS.load(Ordering::Relaxed),
                        osrf_audio_runtime::STEP_RATIO_MAX.swap(0, Ordering::Relaxed),
                        se(0,0), se(0,1), se(0,2), se(1,0), se(1,1), se(1,2), se(2,0), se(2,1), se(2,2), se(3,0), se(3,1), se(3,2),
                        ms(0), ms(1), ms(2) as i32, ms(3)
                    );
                }
                let jobs = ENCODE_JOBS_DONE.swap(0, Ordering::Relaxed).max(1);
                let npk = osrf_audio::ENCODE_PROBE[4].swap(0, Ordering::Relaxed).max(1);
                let eprobe = |i: usize| osrf_audio::ENCODE_PROBE[i].swap(0, Ordering::Relaxed) / npk;
                defmt::info!(
                    "rack: pack cycles/block: bits+parity {} tag {} bch {} keystream {} ({} blocks)",
                    eprobe(0),
                    eprobe(1),
                    eprobe(2),
                    eprobe(3),
                    npk
                );
                defmt::info!(
                    "rack: encoder core {} cyc/block last ({} % of a core at {} MHz; {} jobs/s)",
                    ENCODE_CYCLES.load(Ordering::Relaxed),
                    ENCODE_CYCLES.load(Ordering::Relaxed) * 100 / 50000,
                    150,
                    jobs / 4
                );
                last_split = (s.feed_us, s.encode_us, s.tx_us, s.submit_us, s.collect_us);
                step_us = 0;
                step_max = 0;
            }
        }
    }
}

/// Pack: receive, decode, play.  Never returns.
///
/// Decodes mix `cfg.mix` of `cfg.layout` in `cfg.mode()` until the rack's
/// beacon says otherwise.
pub async fn run_pack<P: Phy, K: AudioSink>(
    phy: &mut P,
    sink: &mut K,
    cfg: &LinkConfig,
    keys: &KeyStore,
    link: &PackLink,
) -> ! {
    run_pack_with::<_, _, CoreDecoder>(phy, sink, cfg, keys, link, None).await
}

/// [`run_pack`] with the codec behind `stage` when one is given (the
/// decoder core); the local codec then only serves the start-up
/// measurement.
pub async fn run_pack_with<P: Phy, K: AudioSink, E: DecodeStage>(
    phy: &mut P,
    sink: &mut K,
    cfg: &LinkConfig,
    keys: &KeyStore,
    link: &PackLink,
    stage: Option<&mut E>,
) -> ! {
    let shared = PackShared::new();
    join(
        Timed { f: pack_radio(phy, cfg, link, &shared), cycles: &RADIO_POLL_CYCLES, polls: &RADIO_POLLS },
        Timed { f: pack_audio_with(sink, cfg, keys, link, &shared, stage), cycles: &AUDIO_POLL_CYCLES, polls: &AUDIO_POLLS },
    )
    .await;
    unreachable!()
}

/// Bench: cycles spent polling the pack's radio and audio futures on the thread executor (the
/// tasks' real CPU, including every nested interrupt), and the poll counts.
pub static RADIO_POLL_CYCLES: AtomicU32 = AtomicU32::new(0);
/// Bench: cycles the pack's audio loop spends outside its step (stats, events, lead).
pub static LOOP_CYCLES: AtomicU32 = AtomicU32::new(0);
/// The pack decodes each block as it arrives and the sink side only collects
/// (`RxAudio::step_arrival`); off, the older step decodes the period due when
/// the sink has room (the profile clears it with OSRF_PACK_ARRIVAL=0).
pub static ARRIVAL_DRIVEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
/// Run the pack's start-up take bench (see `pack_audio`); off unless the profile asks.
pub static BOOT_BENCH: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Bench: cycles in the radio loop's bookkeeping after each frame.
pub static RADIO_LOOP_CYCLES: AtomicU32 = AtomicU32::new(0);
/// Bench: the radio step's CPU (its polls) by what it handed up: a partial block, a frame, an
/// error or timeout; and how many of each.
pub static RADIO_STEP_KIND_CYCLES: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
pub static RADIO_STEP_KIND_N: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
static RADIO_STEP_CYCLES: AtomicU32 = AtomicU32::new(0);
static RADIO_STEP_POLLS: AtomicU32 = AtomicU32::new(0);
pub static RADIO_POLLS: AtomicU32 = AtomicU32::new(0);
pub static AUDIO_POLL_CYCLES: AtomicU32 = AtomicU32::new(0);
pub static AUDIO_POLLS: AtomicU32 = AtomicU32::new(0);
struct Timed<F> {
    f: F,
    cycles: &'static AtomicU32,
    polls: &'static AtomicU32,
}
impl<F: core::future::Future> core::future::Future for Timed<F> {
    type Output = F::Output;
    fn poll(self: core::pin::Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> core::task::Poll<F::Output> {
        // SAFETY: `f` is never moved out of the pinned wrapper
        let this = unsafe { self.get_unchecked_mut() };
        let c0 = dwt_cyc();
        let r = unsafe { core::pin::Pin::new_unchecked(&mut this.f) }.poll(cx);
        this.cycles.fetch_add(dwt_cyc().wrapping_sub(c0), Ordering::Relaxed);
        this.polls.fetch_add(1, Ordering::Relaxed);
        r
    }
}

/// What the pack's radio task and audio task share: the received blocks,
/// the frame layout in force, and the radio's readings for the UI.  A
/// static one lets the two run on different executors (the radio task at
/// interrupt priority, so a packet is read out of the SX1262 before the
/// next one lands on it).
pub struct PackShared {
    pub blocks: BlockChannel<CriticalSectionRawMutex>,
    layout: BlockingMutex<CriticalSectionRawMutex, Cell<Option<FrameLayout>>>,
    layout_changed: core::sync::atomic::AtomicBool,
    /// Layouts set so far: a second radio follows the layout by this (the changed flag is the
    /// first radio's to consume).
    layout_gen: AtomicU32,
    /// Set by the radio task from its PHY's capabilities.
    caps: BlockingMutex<CriticalSectionRawMutex, Cell<Option<(usize, bool, DropSchedule)>>>,
    rssi: BlockingMutex<CriticalSectionRawMutex, Cell<[Option<i16>; 2]>>,
    radio_stats: BlockingMutex<CriticalSectionRawMutex, Cell<osrf_audio_runtime::RadioStats>>,
    /// A diversity pack's radio B's, beside radio A's (`radio_stats`).
    radio_stats_b: BlockingMutex<CriticalSectionRawMutex, Cell<osrf_audio_runtime::RadioStats>>,
    /// A diversity pack's radio B's frame count (the follow's "a block came").
    frames_b: AtomicU32,
}

impl PackShared {
    pub const fn new() -> Self {
        PackShared {
            blocks: BlockChannel::new(),
            layout: BlockingMutex::new(Cell::new(None)),
            layout_changed: core::sync::atomic::AtomicBool::new(false),
            layout_gen: AtomicU32::new(0),
            caps: BlockingMutex::new(Cell::new(None)),
            rssi: BlockingMutex::new(Cell::new([None, None])),
            radio_stats: BlockingMutex::new(Cell::new(osrf_audio_runtime::RadioStats::new())),
            radio_stats_b: BlockingMutex::new(Cell::new(osrf_audio_runtime::RadioStats::new())),
            frames_b: AtomicU32::new(0),
        }
    }
    pub fn layout(&self) -> Option<FrameLayout> {
        self.layout.lock(|c| c.get())
    }
    /// The layout if it changed since the last call (the radio loop asks every block:
    /// a lock per block just to find nothing new was ~500 cycles, 2026-09-28).
    pub fn layout_if_changed(&self) -> Option<FrameLayout> {
        if self.layout_changed.swap(false, Ordering::AcqRel) {
            self.layout()
        } else {
            None
        }
    }
    pub fn set_layout(&self, l: FrameLayout) {
        self.layout.lock(|c| c.set(Some(l)));
        self.layout_gen.fetch_add(1, Ordering::Release);
        self.layout_changed.store(true, Ordering::Release);
    }
    pub fn rssi(&self) -> [Option<i16>; 2] {
        self.rssi.lock(|c| c.get())
    }
    pub fn set_rssi(&self, r: [Option<i16>; 2]) {
        self.rssi.lock(|c| c.set(r))
    }
    pub fn radio_stats(&self) -> osrf_audio_runtime::RadioStats {
        self.radio_stats.lock(|c| c.get())
    }
    pub fn set_radio_stats(&self, r: osrf_audio_runtime::RadioStats) {
        self.radio_stats.lock(|c| c.set(r))
    }
    pub fn radio_stats_b(&self) -> osrf_audio_runtime::RadioStats {
        self.radio_stats_b.lock(|c| c.get())
    }
    pub fn set_radio_stats_b(&self, r: osrf_audio_runtime::RadioStats) {
        self.radio_stats_b.lock(|c| c.set(r))
    }
}

impl Default for PackShared {
    fn default() -> Self {
        Self::new()
    }
}

/// The pack's radio side: receive frames, split them into blocks for the
/// audio task, run radio commands.  Publishes the PHY's frame layout and
/// capabilities first; [`pack_audio_with`] waits for them.
pub async fn pack_radio<P: Phy>(phy: &mut P, cfg: &LinkConfig, link: &PackLink, shared: &PackShared) -> ! {
    let mode = cfg.mode();
    let plan = BlockPlan::new(mode, cfg.layout).unwrap();
    // in band, every block is the whole payload whatever the plan's length: its last bit is
    // the control bit (direct's plan is 36 bytes of 38)
    let layout = if cfg.in_band_control && phy.caps().kind != PhyKind::PacketRadio {
        FrameLayout::bare(phy.max_frame_len(0))
    } else {
        frame_layout(&plan, phy)
    };
    shared.caps.lock(|c| c.set(Some((phy.max_frame_len(0), phy.caps().kind != PhyKind::PacketRadio, phy.caps().drops))));
    shared.set_layout(layout);
    let mut radio = RxRadio::new(layout, 0, shared.blocks.sender());
    // frequency follow: the pack's tuner, counted in block periods from the clock (read every
    // 16th frame or on a timeout: a clock read costs on some boards)
    let mut tuner: Option<osrf_audio::follow::gig::PackTuner> = None;
    let mut fol_at = Instant::now();
    let mut fol_seen = (0u32, 0u32, 0u32);
    loop {
        if let Some(l) = shared.layout_if_changed() {
            radio.set_layout(l);
        }
        // one frame (or a timeout) at a time; a radio command is looked at between frames (a
        // `select` against the command channel built and polled a second future per wake,
        // ~1.5 kcycles a block, 2026-09-28)
        let s0 = RADIO_STEP_CYCLES.load(Ordering::Relaxed);
        let r = osrf_phy_api::timed(radio.step(phy), &RADIO_STEP_CYCLES, &RADIO_STEP_POLLS).await;
        let kind = if r.is_err() { 2 } else if radio.last_partial { 0 } else { 1 };
        RADIO_STEP_KIND_CYCLES[kind].fetch_add(RADIO_STEP_CYCLES.load(Ordering::Relaxed).wrapping_sub(s0), Ordering::Relaxed);
        RADIO_STEP_KIND_N[kind].fetch_add(1, Ordering::Relaxed);
        let c1 = dwt_cyc();
        // the UI's readings: once per 32 frames is plenty (two locks and a copy a block
        // otherwise)
        if radio.stats.frames % 32 == 0 {
            // radio B's (a diversity pack) kept
            let r = shared.rssi();
            shared.set_rssi([radio.stats.last_rssi_dbm, r[1]]);
            shared.set_radio_stats(radio.stats);
        }
        // a command, or the frequency follow moving both radios (this one here, radio B by
        // `PackLink::follow_b`)
        let cmd = match link.radio[0].try_receive() {
            Ok(cmd) => Some(cmd),
            Err(_) if r.is_err() || radio.stats.frames % 16 == 0 => {
                follow_poll(&mut tuner, &mut fol_at, &mut fol_seen, radio.stats.frames, link, shared).map(RadioCommand::Frequency)
            }
            Err(_) => None,
        };
        if let Some(cmd) = cmd {
            defmt::info!("pack: radio {:?}", cmd);
            radio_command(phy, cmd, &link.scan, &link.channel_khz, &link.radio[0]).await;
        }
        RADIO_LOOP_CYCLES.fetch_add(dwt_cyc().wrapping_sub(c1), Ordering::Relaxed);
    }
}

/// The gig image (`osrf_audio::follow::gig`, `OSRF_PACK_GIG=1`; a private bench/gig-only
/// exception, Jacob 2026-10-18, never a product build): what the tuner starts from, set by the
/// profile from its flash record before the radio task starts, taken by [`follow_poll`] once.
pub static GIG_RESUME: BlockingMutex<CriticalSectionRawMutex, Cell<Option<osrf_audio::follow::Memory>>> =
    BlockingMutex::new(Cell::new(None));
/// The gig image: what the tuner has learned now, for the profile's flash record.
pub static GIG_MEMORY: BlockingMutex<CriticalSectionRawMutex, Cell<Option<osrf_audio::follow::Memory>>> =
    BlockingMutex::new(Cell::new(None));

/// One look at the pack's frequency follow from radio A's task: the stored announcement and a
/// "follow now" from the audio task into the tuner, the block periods since the last look (a
/// block from either radio: the carrier is there; a verified beacon: the rack is), and, when the
/// tuner moves, the frequency for this radio (returned) and the same for radio B and the audio
/// task (each radio task retunes within a frame of the other).  The tuner
/// starts once the channel is known (the UI's, or the profile's); the user or a scan setting
/// another channel starts it afresh.
/// No raster is swept here: the pack's selectable channels are the UI's band plan, not known to
/// this task, so a pack that missed a retune tries the stored frequency, the last one and its own
/// history and the user's Scan does the rest.  (Except the Teensy gig image,
/// a private exception: it sweeps `osrf_audio::follow::gig::PACK_RASTER`.)
#[inline(never)]
#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
fn follow_poll(
    tuner: &mut Option<osrf_audio::follow::gig::PackTuner>,
    at: &mut Instant,
    seen: &mut (u32, u32, u32),
    frames_a: u32,
    link: &PackLink,
    shared: &PackShared,
) -> Option<u32> {
    let ch = link.channel_khz.load(Ordering::Relaxed);
    if ch == 0 {
        return None;
    }
    let t = match tuner {
        Some(t) if t.khz() == ch => t,
        _ => {
            // a channel the user chose (not the first one): a deliberate pick, so the receiver
            // may key to whichever transmitter is there
            if tuner.is_some() {
                link.release_tx.store(true, Ordering::Relaxed);
            }
            *at = Instant::now();
            // the gig image (`osrf_audio::follow::gig`): what the pack learned before the power
            // cycle, once, when it is for this channel
            let resumed = if osrf_audio::follow::gig::ON {
                GIG_RESUME.lock(|c| c.take()).filter(|m| m.last == ch)
            } else {
                None
            };
            tuner.insert(match resumed {
                Some(m) => osrf_audio::follow::gig::PackTuner::resume(m),
                None => osrf_audio::follow::gig::PackTuner::with_waits(ch),
            })
        }
    };
    let khz = link.follow_khz.swap(0, Ordering::Relaxed);
    if khz != 0 {
        t.announce(khz);
    }
    let mut to = None;
    if link.follow_now.swap(false, Ordering::Relaxed) {
        to = t.follow_now();
    }
    let to = follow_ticks(t, at, seen, frames_a, link, shared, to);
    if osrf_audio::follow::gig::ON {
        let m = t.memory();
        GIG_MEMORY.lock(|c| c.set(Some(m)));
    }
    let to = to?;
    defmt::info!("pack: follow: both radios to {} kHz", to);
    // the tuner's frequency is the channel from here on (not a change by the user or a scan)
    link.channel_khz.store(to, Ordering::Relaxed);
    link.follow_b.store(to, Ordering::Relaxed);
    link.retuned_khz.store(to, Ordering::Relaxed);
    Some(to)
}

#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
fn follow_ticks(
    t: &mut osrf_audio::follow::gig::PackTuner,
    at: &mut Instant,
    seen: &mut (u32, u32, u32),
    frames_a: u32,
    link: &PackLink,
    shared: &PackShared,
    mut to: Option<u32>,
) -> Option<u32> {
    let now = Instant::now();
    let n = (now.as_micros().saturating_sub(at.as_micros()) / 333) as u32;
    if n > 0 {
        *at += Duration::from_micros(n as u64 * 333);
        let cur = (frames_a, shared.frames_b.load(Ordering::Relaxed), link.beacons.load(Ordering::Relaxed));
        let heard = (cur.0, cur.1) != (seen.0, seen.1);
        let beacon = cur.2 != seen.2;
        *seen = cur;
        if to.is_none() {
            to = t.periods(n.min(10 * osrf_audio::follow::GONE_PERIODS), heard, beacon, osrf_audio::follow::gig::PACK_RASTER);
        }
    }
    to
}

/// A follow event from the audio task's receiver, for the radio task's tuner.
#[inline(never)]
#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
fn follow_event(ev: ControlEvent, link: &PackLink) {
    match ev {
        ControlEvent::Retune { khz } => {
            defmt::info!("pack: the rack announces a retune to {} kHz: playing on until the carrier is gone", khz);
            link.follow_khz.store(khz, Ordering::Relaxed);
        }
        ControlEvent::MixLeaving { id, khz } => {
            defmt::info!("pack: mix id {} is moving to the carrier on {} kHz: playing on until it leaves", id, khz);
            link.follow_khz.store(khz, Ordering::Relaxed);
        }
        ControlEvent::MixLeft { id, khz } => {
            defmt::info!("pack: mix id {} left this carrier: following it to {} kHz", id, khz);
            link.follow_now.store(true, Ordering::Relaxed);
        }
        _ => {}
    }
}

/// The radio task put both radios on `khz`: the receiver hears of it, and the codec starts the new
/// carrier's stream from its power-on state.
#[inline(never)]
#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.follow")]
fn follow_retuned<M: RawMutex>(audio: &mut RxAudio<'_, M>, codec: &mut MixCodec, mode: &'static LinkMode, layout: &[Width], staged: bool, khz: u32) {
    defmt::info!("pack: both radios on {} kHz", khz);
    audio.on_retune(khz);
    codec.rebuild(mode.codec(layout[audio.mix()]));
    if staged {
        decoder_core_set_profile(osrf_link_mode::menu_index(mode).unwrap_or(0), layout[audio.mix()]);
    }
}

/// A diversity pack's second radio (branch 1) beside [`pack_radio`]: its blocks, partial and
/// whole, into the same channel, where the receiver keeps the first copy of each period and
/// streams a period from the branch whose partial came first (`RxAudio::partial_wanted`; host
/// simulation `sim_pack::pack_runtime_two_branches`).  It takes the frame layout [`pack_radio`]
/// publishes, and radio commands from `link.radio[1]`.
pub async fn pack_radio_b<P: Phy>(phy: &mut P, link: &PackLink, shared: &PackShared) -> ! {
    let (mut layout, mut gen) = loop {
        let gen = shared.layout_gen.load(Ordering::Acquire);
        if let Some(l) = shared.layout() {
            break (l, gen);
        }
        Timer::after_millis(1).await;
    };
    let mut radio = RxRadio::new(layout, 1, shared.blocks.sender());
    loop {
        let g = shared.layout_gen.load(Ordering::Acquire);
        if g != gen {
            gen = g;
            if let Some(l) = shared.layout() {
                layout = l;
                radio.set_layout(layout);
            }
        }
        let _ = radio.step(phy).await;
        shared.frames_b.store(radio.stats.frames, Ordering::Relaxed);
        if radio.stats.frames % 32 == 0 {
            let r = shared.rssi();
            shared.set_rssi([r[0], radio.stats.last_rssi_dbm]);
            shared.set_radio_stats_b(radio.stats);
        }
        let cmd = match link.radio[1].try_receive() {
            Ok(cmd) => Some(cmd),
            // the frequency follow moved radio A: the same frequency here
            Err(_) => match link.follow_b.swap(0, Ordering::Relaxed) {
                0 => None,
                f => Some(RadioCommand::Frequency(f)),
            },
        };
        if let Some(cmd) = cmd {
            defmt::info!("pack: radio B {:?}", cmd);
            radio_command(phy, cmd, &link.scan, &link.channel_khz, &link.radio[1]).await;
        }
    }
}

/// The pack's audio side: blocks from `shared` to the sink through the
/// receiver, the playout and the codec (or `stage`, the decoder core).
pub async fn pack_audio_with<K: AudioSink, E: DecodeStage>(
    sink: &mut K,
    cfg: &LinkConfig,
    keys: &KeyStore,
    link: &PackLink,
    shared: &PackShared,
    stage: Option<&mut E>,
) -> ! {
    let mut storage = core::mem::MaybeUninit::<MixCodec>::uninit();
    pack_audio_with_storage(sink, cfg, keys, link, shared, stage, &mut storage).await
}

/// Audio task with caller-owned fallback codec storage. This keeps a ten-bit
/// codec out of the executor future on boards with split/cached memory banks.
/// The caller exclusively lends uninitialised storage until this task stops.
pub async fn pack_audio_with_storage<K: AudioSink, E: DecodeStage>(
    sink: &mut K,
    cfg: &LinkConfig,
    keys: &KeyStore,
    link: &PackLink,
    shared: &PackShared,
    stage: Option<&mut E>,
    storage: &mut core::mem::MaybeUninit<MixCodec>,
) -> ! {
    let mode = cfg.mode();
    let plan = BlockPlan::new(mode, cfg.layout).unwrap();
    let mix = cfg.mix.min(plan.n_mixes - 1);
    let width = cfg.layout[mix];
    // the radio task publishes the layout and capabilities as it starts
    let (layout, (max_frame_len, stream_phy, drops)) = loop {
        if let (Some(l), Some(c)) = (shared.layout(), shared.caps.lock(|c| c.get())) {
            break (l, c);
        }
        Timer::after_millis(1).await;
    };
    defmt::info!(
        "pack '{}': mode {} layout {}, mix {} ({}), listen {}, {} blocks/frame, {} keys",
        cfg.name,
        mode.name,
        osrf_link_mode::layouts::id(cfg.layout).unwrap_or(0),
        mix,
        width,
        cfg.listen.resolve(width),
        layout.blocks_per_frame,
        keys.keys.len()
    );
    // Built in caller-owned storage, with no full-size return/stack copy.
    let codec = codec_into(storage, mode.codec(width));
    let depth = if stream_phy { STREAM_PLAYOUT_BLOCKS } else { 4 } * layout.blocks_per_frame as u32;
    let mut audio = RxAudio::new(plan, mix, cfg.listen, depth, shared.blocks.receiver());
    if osrf_audio::follow::gig::ON {
        // the gig image plays the mix with stable id 1 (the build's pick) on any rack it
        // keys to; a carrier without ids leaves it on the profile's position
        audio.set_mix_ref(osrf_audio_runtime::MixRef { id: osrf_audio::follow::gig::MIX_ID, fingerprint: None, salt: None });
    }
    if cfg.rate_match {
        audio = audio.with_rate_matching();
    }
    audio.set_drops(drops);
    if stream_phy {
        audio.set_gapless(true);
        audio.hold_until_keyed();
    }
    if cfg.in_band_control {
        audio.set_in_band_control(max_frame_len);
    }
    if DAC_SPLIT.load(Ordering::Relaxed) && stage.is_some() && !cfg.rate_match {
        audio.attach_dac(&PACK_DAC);
    }
    pack_audio(&mut audio, sink, codec, keys, cfg, shared, max_frame_len, stream_phy, link, stage).await
}

/// The split pack's sink side (see [`osrf_audio_runtime::DacLink`]): the
/// profile runs this as a task on an interrupt executor above the audio
/// task, with the real sink; the audio task gets a
/// [`osrf_audio_runtime::NullSink`].  Off with `DAC_SPLIT` false (the
/// profile clears it with OSRF_PACK_DACSPLIT=0).
pub static PACK_DAC: osrf_audio_runtime::DacLink = osrf_audio_runtime::DacLink::new();
pub static DAC_SPLIT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// The sink side's concealment stats (losses, lost blocks, last pitch lag), for the pack's stats line.
pub static DAC_PLC: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

pub async fn pack_dac_side<S: AudioSink>(sink: &mut S) -> ! {
    // in a static, built at compile time: by value the side (its concealment's ~8 KB of history)
    // went through two stack temporaries into the task, and the task's poll frame reserved 16.5 KB
    // of the Teensy pack's stack on every poll (2026-10-08)
    static mut SIDE: osrf_audio_runtime::DacSide = osrf_audio_runtime::DacSide::new();
    static TAKEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    assert!(!TAKEN.swap(true, Ordering::AcqRel), "pack_dac_side runs once");
    // SAFETY: the swap above lets only the first call through, so this is the only reference
    let side = unsafe { &mut *core::ptr::addr_of_mut!(SIDE) };
    loop {
        let _ = side.step(sink, &PACK_DAC).await;
        let st = side.plc_stats();
        DAC_PLC[0].store(st.losses, Ordering::Relaxed);
        DAC_PLC[1].store(st.lost_blocks, Ordering::Relaxed);
        DAC_PLC[2].store(st.last_lag as u32, Ordering::Relaxed);
    }
}

/// Snapshot the feed's slots, levels and routes for the rack UI.
#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.layout")]
#[inline(never)]
fn publish_rack<F: MixFeed>(
    feed: &F,
    slots: &[osrf_audio::input::Slot],
    mixes: &[Width],
    labels: &osrf_audio::control::Labels,
    link: &RackLink,
) {
    use osrf_ui::rack::{RackView, SlotView, MAX_INPUTS, NO_INPUT};
    let mut view = RackView::empty();
    // the mixes it runs and their names as the labels block carries them: one strip each
    for (m, &w) in mixes.iter().enumerate() {
        if view.mixes.push(w).is_err() {
            break;
        }
        if let Some(l) = labels.labels.get(m) {
            view.labels[m] = *l;
            view.mix_ids[m] = labels.ids[m];
        }
    }
    let mut first: u8 = 0;
    for s in slots {
        let mut name = heapless::String::new();
        for c in s.name.chars().take(12) {
            let _ = name.push(c);
        }
        let _ = view.slots.push(SlotView {
            name,
            channels: s.channels,
            first,
            lock: None,
        });
        first = first.saturating_add(s.channels);
    }
    for ch in 0..feed.input_channels().min(MAX_INPUTS) {
        let peak = feed.input_peak(ch);
        view.levels[ch] = meter_level(peak);
        // kept as measured: the control API's dBFS meter is computed from it by the control
        // task, not here
        view.peaks[ch] = peak.max(0) as u32;
    }
    for (m, r) in view.routes.iter_mut().enumerate() {
        *r = feed
            .route(m)
            .map(|x| (x.left, x.right))
            .unwrap_or((NO_INPUT, NO_INPUT));
    }
    // after the master gain, as the encoders get them: what a mix meter shows (clipping included)
    for (m, p) in view.mix_peaks.iter_mut().enumerate() {
        if let Some(x) = feed.take_mix_peak(m) {
            *p = x;
            view.mix_metered = true;
        }
    }
    link.status.signal(view);
}

/// Bench (`OSRF_CHECK_BENCH=1` at build, called by the profile at boot): this core's cycles for
/// a pack's block check, a paired take's extra work and one tag with the period's prefix
/// reused, on two-stereo blocks in link mode `mode_index` (0-3: standard, range, low_latency,
/// direct; others none) with deterministic bit errors (3 in 1000, each
/// copy its own), for the pack simulator's costs (`osrf_audio_runtime::sim_pack`).
#[inline(never)]
/// `codecs`, the rack's codec storage before the rack starts: the bench's two encoders are
/// built in it (~19 KB each, too big for the stack or the task's future).
/// Returns the mean cycles: check clean, check with errors, a paired take's extra work, the
/// paired takes, tags per paired take x100, one tag with the prefix reused (0s for no mode).
pub async fn check_bench(kind: osrf_crypto::stream::StreamKind, mode_index: usize, codecs: &mut RackCodecs) -> [u32; 6] {
    let mut res = [0u32; 6];
    use osrf_audio::{check_block, check_pair_reusing, CheckIn, CheckOut, DUAL_STEREO, MAX_BLOCK_BYTES};
    use osrf_link_mode::{DIRECT, LOW_LATENCY, RANGE, STANDARD};
    const N: u32 = 400;
    let key = osrf_crypto::stream::StreamKey::with_kind(kind, &[5u8; osrf_crypto::KEY_LEN], 77);
    let modes = [(&STANDARD, "standard"), (&RANGE, "range"), (&LOW_LATENCY, "low_latency"), (&DIRECT, "direct")];
    for &(mode, name) in modes.get(mode_index..mode_index + 1).unwrap_or(&[]) {
        defmt::info!("check bench {} {}: starting", name, defmt::Debug2Format(&kind));
        let plan = BlockPlan::new(mode, &DUAL_STEREO).unwrap();
        let mut tx = osrf_audio::Transmitter::new(plan, key.clone());
        // SAFETY: MaybeUninit<[T; N]> and [MaybeUninit<T>; N] have the same layout
        let slots = unsafe { &mut *(codecs as *mut RackCodecs as *mut [core::mem::MaybeUninit<MixCodec>; MAX_MIXES]) };
        let (s0, rest) = slots.split_at_mut(1);
        let (c0, c1) = (MixCodec::new_in(&mut s0[0], mode.codec(Width::Stereo)), MixCodec::new_in(&mut rest[0], mode.codec(Width::Stereo)));
        let mut a = [MixBlock::SILENCE; 2];
        let mut rng = 12345u32;
        let mut next = || {
            rng = rng.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (rng >> 8) % 1000
        };
        // sums of cycles: one check (clean), one check (with errors), a paired take's extra
        // work and the tags it made, one tag with the prefix reused
        let (mut clean, mut one, mut pair, mut tags, mut paired, mut tag, mut tag_n) = (0u64, 0u64, 0u64, 0u32, 0u32, 0u64, 0u64);
        for k in 1..=N {
            if k % 100 == 1 {
                defmt::info!("check bench {}: block {}", name, k);
            }
            embassy_futures::yield_now().await; // the USB logger runs between blocks
            for (m, mix) in a.iter_mut().enumerate() {
                for g in 0..osrf_audio::GROUPS_PER_BLOCK {
                    for i in 0..mix.left[g].len() {
                        let n = (k as usize * 64 + g * 4 + i) as i32;
                        mix.left[g][i] = (n.wrapping_mul(7919).wrapping_add(m as i32 * 333).rem_euclid(20000) - 10000) << 8;
                        mix.right[g][i] = (n.wrapping_mul(104_729).wrapping_add(m as i32 * 777).rem_euclid(20000) - 10000) << 8;
                    }
                }
            }
            let mut buf = [0u8; MAX_BLOCK_BYTES];
            let mut encs: [&mut dyn Encoder; 2] = [c0.encoder(), c1.encoder()];
            let n = tx.encode_block(k, &mut encs, &a, &mut buf);
            key.xor_keystream(k, &mut buf[..n]);
            let sent = CheckIn { period: k, len: n as u16, block: buf };
            let (mut ca, mut cb) = (sent, sent);
            for c in [&mut ca, &mut cb] {
                for i in 0..n * 8 {
                    if next() < 3 {
                        c.block[i / 8] ^= 0x80 >> (i % 8);
                    }
                }
            }
            let t = dwt_cyc();
            let _ = core::hint::black_box(check_block(&plan, 0, &key, core::hint::black_box(&sent)));
            clean += dwt_cyc().wrapping_sub(t) as u64;
            let t = dwt_cyc();
            let chk: CheckOut = check_block(&plan, 0, &key, core::hint::black_box(&ca));
            one += dwt_cyc().wrapping_sub(t) as u64;
            if ca.block[..n] != cb.block[..n] {
                let t = dwt_cyc();
                let p = check_pair_reusing(&plan, 0, &key, &ca, Some(&chk), core::hint::black_box(&cb));
                pair += dwt_cyc().wrapping_sub(t) as u64;
                tags += p.tags as u32;
                paired += 1;
            }
            if chk.uncorrectable.is_none() {
                let t = dwt_cyc();
                let _ = core::hint::black_box(osrf_audio::bench_tag_check(&plan, &key, k, &chk.block, chk.tag_prefix));
                tag += dwt_cyc().wrapping_sub(t) as u64;
                tag_n += 1;
            }
        }
        let paired_n = paired.max(1) as u64;
        res = [(clean / N as u64) as u32, (one / N as u64) as u32, (pair / paired_n) as u32, paired, tags * 100 / paired.max(1), (tag / tag_n.max(1)) as u32];
        defmt::info!(
            "check bench {} {}: cycles: check {} clean, {} with errors; paired take extra {} ({} takes, {}/100 tags each); tag with prefix {}",
            name,
            defmt::Debug2Format(&kind),
            clean / N as u64,
            one / N as u64,
            pair / paired_n,
            paired,
            tags * 100 / paired.max(1),
            tag / tag_n.max(1)
        );
    }
    res
}

/// The pack's boot bench of a real block's take (OSRF_PACK_BENCH=1): encode one with a matching
/// transmitter, offer it, take it into a recording decoder.  Out of line: its transmitter,
/// receiver and encoder codec are big locals (a 27 KB frame in the Teensy pack's debug image,
/// 2026-10-08), on the stack only while the bench runs instead of in the audio task's poll
/// frame.  (The Teensy profile never sets `BOOT_BENCH`, so its release image drops the bench.)
#[inline(never)]
fn boot_take_bench(mode: &'static LinkMode, cfg: &LinkConfig, mix: usize) {
    // a one-mix plan of this mix's width: the check drives one encoder over one block
    // (the pack's real plan may carry several mixes; indexing them here was a panic)
    static MONO: [Width; 1] = [Width::Mono];
    static STEREO: [Width; 1] = [Width::Stereo];
    let test_layout: &'static [Width] = match width_of(cfg, mix) {
        Width::Mono => &MONO,
        Width::Stereo => &STEREO,
    };
    let plan = BlockPlan::new(mode, test_layout).unwrap();
    let mut tx = osrf_audio::Transmitter::new(plan, osrf_audio::open_key());
    let mut rx = osrf_audio::Receiver::new(plan, osrf_audio::open_key(), 0, cfg.listen);
    let mut enc_codec = MixCodec::new(mode.codec(width_of(cfg, mix)));
    let mut encs: [&mut dyn Encoder; 1] = [enc_codec.encoder()];
    let mut a = [MixBlock::SILENCE; 1];
    for g in 0..osrf_audio::GROUPS_PER_BLOCK {
        for i in 0..a[0].left[g].len() {
            a[0].left[g][i] = ((g * 4 + i) as i32 * 7919 % 20000 - 10000) << 8;
        }
    }
    let mut block = [0u8; osrf_audio::MAX_BLOCK_BYTES];
    let mut out = MixBlock::SILENCE;
    let mut ok = 0u32;
    let t0 = Instant::now();
    for p in 1..301u32 {
        let n = tx.encode_block(p, &mut encs, &a, &mut block);
        rx.offer(p, &block[..n]);
        let mut job = osrf_audio::DecodeJob::new(cfg.listen);
        if matches!(rx.take(p, &mut job, &mut out), osrf_audio::Outcome::Decoded { .. }) {
            ok += 1;
        }
    }
    let take_us = t0.elapsed().as_micros() / 300;
    defmt::info!("pack: encode + offer + take of a real block: {} us together, {} of 300 decoded", take_us, ok);
}

/// The pack's audio task: play, take the UI's commands, publish status.
#[allow(clippy::too_many_arguments)] // the pack's whole context; called from two places
#[allow(clippy::too_many_arguments)]
async fn pack_audio<K: AudioSink, M: RawMutex, E: DecodeStage>(
    audio: &mut RxAudio<'_, M>,
    sink: &mut K,
    codec: &mut MixCodec,
    keys: &KeyStore,
    cfg: &LinkConfig,
    shared: &PackShared,
    max_frame_len: usize,
    stream_phy: bool,
    link: &PackLink,
    mut stage: Option<&mut E>,
) -> ! {
    let mut mode = cfg.mode();
    stream_follow_mode(mode);
    let mut layout = cfg.layout;
    let mut stats = Ticker::every(Duration::from_secs(1));
    let mut last = audio.stats;
    let mut unknown_key = false;
    // the label last logged: the rack repeats its labels every ~10 s, and logging each one put
    // a formatted line on a timer in the soak's otherwise fixed binary log (2026-10-05)
    let mut logged_label = [0u8; 32];
    let mut logged_label_len = usize::MAX;
    let mut logged_labels: Option<osrf_audio::control::Labels> = None;
    // the last foreign beacon version reported, so it is said once, not ten times a second
    let mut foreign_beacon: Option<u8> = None;
    let (mut step_us, mut steps, mut step_max) = (0u32, 0u32, 0u32);
    let mut last_split = (0u32, 0u32, 0u32, 0u32, 0u32, 0u32);
    {
        // bench aid: what the pieces of a block's decode cost here
        let plan = audio.plan();
        let bch_us = match plan.mixes[0].code {
            Some(code) => {
                let mut scratch = [0u8; 32];
                let t0 = Instant::now();
                for k in 0..300u32 {
                    scratch[0] = k as u8; // a fresh (mostly wrong) word each time: the decoder's error path
                    let _ = code.decode(&mut scratch, 0);
                }
                t0.elapsed().as_micros() / 300
            }
            None => 0,
        };
        let bch_clean_us = match plan.mixes[0].code {
            Some(code) => {
                let mut scratch = [0u8; 32];
                code.encode(&mut scratch, 0);
                let t0 = Instant::now();
                for _ in 0..300 {
                    let _ = code.decode(&mut scratch, 0);
                }
                t0.elapsed().as_micros() / 300
            }
            None => 0,
        };
        let bits = plan.mixes[0].bits_per_group;
        let mut l = [0i32; osrf_codec::GROUP];
        let mut r = [0i32; osrf_codec::GROUP];
        let t0 = Instant::now();
        for k in 0..300u32 {
            for g in 0..osrf_audio::GROUPS_PER_BLOCK as u32 {
                codec.decoder().decode(
                    osrf_codec::GroupBits {
                        bits: ((k * 4 + g) as u128).wrapping_mul(0x9e37_79b9_7f4a_7c15),
                        len: bits as u8,
                    },
                    &mut l,
                    &mut r,
                );
            }
        }
        let codec_us = t0.elapsed().as_micros() / 300;
        defmt::info!(
            "pack: one block costs {} us in the codec decoder, BCH decode {} us clean / {} us with errors",
            codec_us,
            bch_clean_us,
            bch_us
        );
        // and the receiver's whole take on a real block: encode one with a
        // matching transmitter, offer it, take it into a recording decoder.
        // Only on request (OSRF_PACK_BENCH=1): its transmitter, receiver and
        // encoder codec are ~30 KB of stack locals, which ran the main stack
        // into the statics above it and left the decoded audio distorted for
        // good (2026-09-28).
        if BOOT_BENCH.load(Ordering::Relaxed) {
            boot_take_bench(mode, cfg, audio.mix());
        }
    }
    // once every four seconds: a log line holds interrupts off while it
    // goes to the debugger, and the DAC's DMA has 83 µs of slack
    let mut next_stats = Instant::now() + Duration::from_secs(20);
    let mut step_max_at = (0u32, 0u32);
    let _ = &mut stats;
    let mut last_lost = 0u32;
    let mut last_skips = 0u32;
    let mut loop_mark = 0u32;
    loop {
        let mut publish = false;
        if loop_mark != 0 {
            LOOP_CYCLES.fetch_add(dwt_cyc().wrapping_sub(loop_mark), Ordering::Relaxed);
        }
        // A step runs to completion (its sink write is a DMA transfer that
        // a dropped future would abort); the stats tick and commands are
        // looked at between steps.  Timed in cycles: the step's own
        // microsecond splits read the timer eight times a block (2026-09-28).
        let c0 = dwt_cyc();
        let r = match stage.as_deref_mut() {
            Some(st) if audio.dac_attached() => Ok(audio.step_arrivals(st, keys).await),
            Some(st) if ARRIVAL_DRIVEN.load(Ordering::Relaxed) && audio.matcher().is_none() => audio.step_arrival(sink, st, keys).await,
            Some(st) => audio.step_pipelined(sink, st, keys, None).await,
            None => audio.step_timed(sink, codec.decoder(), keys, None).await,
        };
        loop_mark = dwt_cyc();
        pack_watch::PACK_AUDIO_STEPS.fetch_add(1, Ordering::Relaxed);
        let dt = loop_mark.wrapping_sub(c0) / 1000;
        step_us += dt;
        steps += 1;
        if dt > step_max {
            step_max = dt;
            // bench: the period's place in the header cycle, and when
            step_max_at = (audio.receiver().period() % 750, Instant::now().as_millis() as u32);
        }
        {
            let lost = audio.stats.concealed.wrapping_add(audio.stats.gated).wrapping_add(PACK_DAC.concealed_total.load(Ordering::Relaxed));
            if lost != last_lost {
                note_concealed(lost.wrapping_sub(last_lost));
                last_lost = lost;
            }
            let depth = audio.playout().depth() as i32;
            PACK_LEAD_ERROR.store(audio.playout().lead().map_or(i32::MIN, |l| l - depth), Ordering::Relaxed);
            {
                let po = audio.playout();
                if let (Some(n), Some(l)) = (po.newest(), po.lead()) {
                    if (0..64).contains(&l) {
                        PACK_LEAD_SUM.fetch_add(l as u32, Ordering::Relaxed);
                        PACK_LEAD_N.fetch_add(1, Ordering::Relaxed);
                    }
                    // the stream's header: interval 750, phase 375 (`osrf_stream::phy::DUAL`)
                    let due = n.wrapping_sub(l as u32) % 750;
                    if (376..=385).contains(&due) {
                        PACK_LEAD_MIN_ERROR.store(l - depth, Ordering::Relaxed);
                    }
                }
            }
            {
                let po = audio.playout();
                PACK_PLAYOUT_RESYNCS.store(po.resyncs.wrapping_add(po.restarts), Ordering::Relaxed);
                PACK_PLAYOUT_REJOINS.store(po.rejoins, Ordering::Relaxed);
            }
            // bench: every playout skip, when and how far, with the port reader's lag then
            let sk = audio.playout().skips;
            if sk != last_skips {
                last_skips = sk;
                defmt::info!(
                    "pack: playout skip {} at {} ms: lead was {} (over for {} periods), reader lag max since the last line {} words",
                    sk,
                    Instant::now().as_millis() as u32,
                    audio.playout().last_skip.0,
                    audio.playout().last_skip.1,
                    osrf_audio_runtime::PORT_LAG_MAX_WORDS.swap(0, Ordering::Relaxed)
                );
            }
        }
        if steps % 64 == 0 && STATS_BRIEF.load(Ordering::Relaxed) {
            let (a, r, po) = (audio.stats, audio.receiver().stats, audio.playout());
            for (c, v) in PACK_COUNTS.iter().zip([a.decoded, a.concealed, a.gated, r.lost, r.bad_tag, r.corrected_bits, po.skips, po.resyncs]) {
                c.store(v, Ordering::Relaxed);
            }
            for (c, v) in PACK_PAIR_COUNTS.iter().zip([r.paired, r.alternates, r.duplicates, r.stale]) {
                c.store(v, Ordering::Relaxed);
            }
            PACK_RECONFIRMS.store(a.reconfirms, Ordering::Relaxed);
        }
        // frequency follow: what the radio task did, and the beacons it counts on
        link.beacons.store(audio.stats.beacons, Ordering::Relaxed);
        if link.release_tx.swap(false, Ordering::Relaxed) {
            audio.release_transmitter();
        }
        let rt = link.retuned_khz.swap(0, Ordering::Relaxed);
        if rt != 0 {
            follow_retuned(audio, codec, mode, layout, stage.is_some(), rt);
            publish = true;
        }
        // (the clock is read once per 64 steps: ~21 ms)
        let ev = if let Ok(cmd) = link.commands.try_receive() {
            Either3::Third(cmd)
        } else if steps % 64 == 0 && Instant::now() >= next_stats {
            next_stats += Duration::from_secs(20);
            Either3::Second(())
        } else {
            Either3::First(r)
        };
        if let Either3::First(Ok(Some(ControlEvent::Labels | ControlEvent::MixMoved { .. } | ControlEvent::MixLeft { .. }))) = &ev {
            note_labels(audio.labels(), layout.len(), &mut logged_labels);
        }
        match ev {
            Either3::First(Ok(Some(ControlEvent::Keyed { fingerprint, salt, kind }))) => {
                defmt::info!(
                    "pack: keyed to rack fp {=u32:#08x} salt {=u32:#010x} ({} stream), mix '{}'",
                    fingerprint,
                    salt,
                    kind.name(),
                    audio.label()
                );
                unknown_key = false;
                publish = true;
            }
            Either3::First(Ok(Some(ControlEvent::Labels))) => {
                let label = audio.label().as_bytes();
                let n = label.len().min(logged_label.len());
                if n != logged_label_len || logged_label[..n] != label[..n] {
                    defmt::info!("pack: mix label '{}'", audio.label());
                    logged_label[..n].copy_from_slice(&label[..n]);
                    logged_label_len = n;
                }
                publish = true;
            }
            Either3::First(Ok(Some(ControlEvent::MixMoved { from, to, id }))) => {
                // the operator moved the mix this pack's user picked: decode it at its new
                // position (as a pick from the menu does)
                defmt::info!("pack: mix id {} moved from position {} to {}: following, '{}'", id, from, to, audio.label());
                codec.rebuild(mode.codec(layout[to]));
                if stage.is_some() {
                    decoder_core_set_profile(osrf_link_mode::menu_index(mode).unwrap_or(0), layout[audio.mix()]);
                }
                audio.mix_decoder_ready();
                publish = true;
            }
            Either3::First(Ok(Some(ev @ (ControlEvent::Retune { .. } | ControlEvent::MixLeaving { .. } | ControlEvent::MixLeft { .. })))) => {
                follow_event(ev, link)
            }
            Either3::First(Ok(Some(ControlEvent::UnknownKey { fingerprint }))) => {
                if !unknown_key {
                    defmt::warn!(
                        "pack: rack uses key fp {=u32:#08x}, not in store",
                        fingerprint
                    );
                }
                unknown_key = true;
                publish = true;
            }
            Either3::First(Ok(Some(ControlEvent::ForeignBeacon { version }))) => {
                if foreign_beacon != Some(version) {
                    defmt::warn!(
                        "pack: the rack's beacon is format {}, this firmware's is {}: update one of them",
                        version,
                        osrf_audio::control::BEACON_VERSION
                    );
                    foreign_beacon = Some(version);
                }
            }
            Either3::First(Ok(Some(ControlEvent::PlanChanged { profile, generation }))) => {
                // the runtime only names a profile this build has and can fit; it stays muted
                // until the rebuild (`docs/link/mode_profile_id.md` MP5)
                match osrf_audio_runtime::plan_for(profile, generation) {
                    Some(plan) => {
                        defmt::info!(
                            "pack: rack now runs mode {} layout {} (profile {=u16:#06x}, generation {}); rebuilding",
                            plan.mode.name,
                            osrf_link_mode::layouts::id(plan.layout).unwrap_or(0),
                            profile,
                            generation
                        );
                        mode = plan.mode;
                        layout = plan.layout;
                        audio.replan(plan);
                        stream_follow_mode(mode);
                        codec.rebuild(mode.codec(layout[audio.mix()]));
                        if stage.is_some() {
                            decoder_core_set_profile(osrf_link_mode::menu_index(mode).unwrap_or(0), layout[audio.mix()]);
                        }
                        if !stream_phy {
                            shared.set_layout(FrameLayout::fit(plan.bytes(), max_frame_len));
                        }
                        publish = true;
                    }
                    None => defmt::warn!("pack: rack's profile {=u16:#06x} is not one this build can decode", profile),
                }
            }
            Either3::First(Ok(Some(ControlEvent::Unsupported { profile }))) => {
                defmt::warn!(
                    "pack: the rack runs link profile {=u16:#06x}, which this firmware does not have: muted (update the pack)",
                    profile
                );
                publish = true;
            }
            Either3::First(_) => {}
            // Only the full stats line reports (and clears) the step counters,
            // so clear them here too: step_us counts kcycles and overflowed
            // after ~6.5 h of brief stats (2026-10-10 soak panic).
            Either3::Second(()) if STATS_QUIET.load(Ordering::Relaxed) || STATS_BRIEF.load(Ordering::Relaxed) => {
                steps = 0;
                step_us = 0;
                step_max = 0;
            }
            Either3::Second(()) => {
                let burst_t0 = Instant::now();
                STATS_BURST_AT_MS.store(burst_t0.as_millis() as u32, Ordering::Relaxed);
                let a = audio.stats;
                let r = audio.receiver().stats;
                let output_peak = audio.take_output_peak();
                {
                    stat_line!(
                        "pack: longest step {} kcycles, at period {} of 750, uptime {} ms",
                        step_max, step_max_at.0, step_max_at.1
                    );
                    let po = audio.playout();
                    stat_line!(
                        "pack: playout resyncs: {} arrivals behind, {} dry, {} far restarts; longest dry run {} calls; lead now {:?}",
                        po.resync_behind, po.resync_dry, po.restarts, po.max_dry, po.lead()
                    );
                    let se = |k: usize, i: usize| osrf_audio_runtime::STEP_LAST[k][i].load(Ordering::Relaxed);
                    stat_line!(
                        "pack: sample steps in the played audio: {} events, largest d2/prev-block-max x100 this interval {}; uptime {} s; last (period, d2, ch<<8|index, lost): ({}, {}, {=u32:#x}, {}) ({}, {}, {=u32:#x}, {}) ({}, {}, {=u32:#x}, {}) ({}, {}, {=u32:#x}, {})",
                        osrf_audio_runtime::STEP_EVENTS.load(Ordering::Relaxed),
                        osrf_audio_runtime::STEP_RATIO_MAX.swap(0, Ordering::Relaxed),
                        Instant::now().as_secs(),
                        se(0,0), se(0,1), se(0,2), se(0,3), se(1,0), se(1,1), se(1,2), se(1,3), se(2,0), se(2,1), se(2,2), se(2,3), se(3,0), se(3,1), se(3,2), se(3,3)
                    );
                    let pl = audio.plc_stats();
                    stat_line!(
                        "pack: output concealment mode {}: {} losses, {} blocks filled, last pitch lag {} samples",
                        osrf_audio_runtime::PLC_MODE.load(Ordering::Relaxed), pl.losses, pl.lost_blocks, pl.last_lag
                    );
                }
                if let Some(m) = audio.matcher() {
                    let (rate, integ, ratio) = m.parts_ppm();
                    stat_line!(
                        "pack: matcher rate {} integ {} ratio {} ppm, fill {} samples, pushed {} pulled {} starved {} overflowed {}, playout lead {:?}; pull {} us ctl {} us total",
                        rate, integ, ratio, m.fill() as i32, m.stats.pushed, m.stats.pulled, m.stats.starved, m.stats.overflowed, audio.playout().lead(), a.pull_us, a.ctl_us
                    );
                }
                let nblk = osrf_audio::DECODE_PROBE[4].swap(0, Ordering::Relaxed).max(1);
                let probe = |i: usize| osrf_audio::DECODE_PROBE[i].swap(0, Ordering::Relaxed) / nblk;
                stat_line!(
                    "pack: {} blocks, {} decoded, {} concealed, {} gated, lost {}, bad tag {}, fixed {} bits, pending {}, stale {}, playout {} newest {:?}, duplicates {}, clock {} ppm ({} starved); playout skips {} resyncs {} (max lead {}, last skip at lead {} after {}); radio {} frames, {} crc fail, {} far dropped, {} channel dropped, {} resyncs, last far {:?}; {} steps {} kcycles busy, max {} kcycles (drain {} produce {} [take {} submit {} collect {}] write {} us: unmeasured now); output peak {} of 0x7fffff; samples {:?}; decode cycles/block: keystream {} fec {} tag {} (gathering {} of it) unpack {}; uncorrectable {} corrected bits {} control {}, concealed groups {}",
                    a.blocks,
                    a.decoded,
                    a.concealed,
                    a.gated,
                    r.lost,
                    r.bad_tag,
                    r.corrected_bits,
                    audio.receiver().pending(),
                    r.stale,
                    audio.receiver().period(),
                    audio.playout().newest(),
                    r.duplicates,
                    audio.matcher().map(|m| m.ratio_ppm()).unwrap_or(0),
                    audio.matcher().map(|m| m.stats.starved).unwrap_or(0),
                    audio.playout().skips,
                    audio.playout().resyncs,
                    audio.playout().max_ahead,
                    audio.playout().last_skip.0,
                    audio.playout().last_skip.1,
                    shared.radio_stats().frames,
                    shared.radio_stats().crc_fail,
                    shared.radio_stats().dropped_far,
                    shared.radio_stats().dropped,
                    shared.radio_stats().resynced,
                    shared.radio_stats().last_far,
                    steps,
                    step_us,
                    step_max,
                    a.drain_us.wrapping_sub(last_split.0),
                    a.produce_us.wrapping_sub(last_split.1),
                    a.take_us.wrapping_sub(last_split.3),
                    a.submit_us.wrapping_sub(last_split.4),
                    a.collect_us.wrapping_sub(last_split.5),
                    a.write_us.wrapping_sub(last_split.2),
                    output_peak,
                    [audio.last_out.left[0][0], audio.last_out.left[0][1], audio.last_out.left[0][2], audio.last_out.left[0][3], audio.last_out.left[1][0], audio.last_out.left[1][1], audio.last_out.left[1][2], audio.last_out.left[1][3]],
                    probe(0),
                    probe(1),
                    probe(2),
                    probe(5),
                    probe(3),
                    r.uncorrectable,
                    r.corrected_bits,
                    r.control,
                    r.concealed_groups,
                );
                stat_line!(
                    "pack: last uncorrectable (period mod 750, bytes, mix; mix 255 = truncated): {:?}",
                    r.last_uncorrectable
                );
                last_split = (a.drain_us, a.produce_us, a.write_us, a.take_us, a.submit_us, a.collect_us);
                steps = 0;
                step_us = 0;
                step_max = 0;
                publish = true;
                STATS_BURST_US.store(burst_t0.elapsed().as_micros() as u32, Ordering::Relaxed);
            }
            Either3::Third(cmd) => {
                defmt::info!("pack: command {:?}", cmd);
                match cmd {
                    PackCommand::Mix(m) => {
                        let m = (m as usize).min(audio.plan().n_mixes - 1);
                        codec.rebuild(mode.codec(layout[m]));
                        if stage.is_some() {
                            decoder_core_set_profile(osrf_link_mode::menu_index(mode).unwrap_or(0), layout[m]);
                        }
                        audio.set_mix(m);
                    }
                    PackCommand::MixRef(r) => {
                        let (id, fingerprint) = osrf_ui::audio::mix_ref_parts(r);
                        audio.set_mix_ref(osrf_audio_runtime::MixRef { id, fingerprint: Some(fingerprint), salt: None });
                    }
                    PackCommand::Listen(l) => audio.set_listen(l),
                    PackCommand::Volume(v) => audio.set_volume(v),
                }
                publish = true;
            }
        }
        if publish {
            let a = audio.stats;
            let mut labels = [[b' '; LABEL_LEN]; osrf_ui::audio::MAX_MIXES];
            if let Some(l) = audio.labels() {
                for (dst, src) in labels.iter_mut().zip(l.labels.iter()) {
                    dst.copy_from_slice(&src[..LABEL_LEN]);
                }
            }
            let r = shared.rssi();
            let clamp = |v: Option<i16>| v.map(|v| v.clamp(-128, 127) as i8);
            link.status.signal(osrf_ui::audio::AudioStatus {
                keyed: audio.keyed().is_some(),
                rack_fp: audio.beacon().map(|b| b.fingerprint),
                unknown_key,
                unsupported_profile: audio.unsupported(),
                mode: osrf_link_mode::id(mode),
                layout: osrf_link_mode::layouts::id(layout).unwrap_or(0),
                labels,
                rssi_dbm: [clamp(r[0]), clamp(r[1])],
                concealed_per_s: a
                    .concealed
                    .wrapping_sub(last.concealed)
                    .min(u16::MAX as u32) as u16,
                gated_per_s: a.gated.wrapping_sub(last.gated).min(u16::MAX as u32) as u16,
                latency_us: mode.latency_us(),
                mix: Some(audio.mix() as u8),
                mix_ref: {
                    let r = audio.mix_ref();
                    r.fingerprint.map_or(0, |fp| osrf_ui::audio::mix_ref(r.id, fp))
                },
                mix_gone: audio.mix_gone(),
                mix_follows: a.mix_follows as u8,
            });
            last = a;
        }
    }
}

/// Pack with two receivers: each PHY drains into the same block channel
/// with its own branch id and the transport keeps whichever copy of a
/// period arrives first.  Never returns.
pub async fn run_pack_diversity<A: Phy, B: Phy, K: AudioSink>(
    phy_a: &mut A,
    phy_b: &mut B,
    sink: &mut K,
    cfg: &LinkConfig,
    keys: &KeyStore,
    link: &PackLink,
) -> ! {
    let mode = cfg.mode();
    let plan = BlockPlan::new(mode, cfg.layout).unwrap();
    let mix = cfg.mix.min(plan.n_mixes - 1);
    let width = cfg.layout[mix];
    let layout = frame_layout(&plan, phy_a);
    defmt::info!(
        "pack '{}' (diversity): mode {} layout {}, mix {} ({}), listen {}, {} keys",
        cfg.name,
        mode.name,
        osrf_link_mode::layouts::id(cfg.layout).unwrap_or(0),
        mix,
        width,
        cfg.listen.resolve(width),
        keys.keys.len()
    );
    let mut codec = MixCodec::new(mode.codec(width));
    let chan: BlockChannel<CriticalSectionRawMutex> = BlockChannel::new();
    let mut radio_a = RxRadio::new(layout, 0, chan.sender());
    let mut radio_b = RxRadio::new(layout, 1, chan.sender());
    let mut audio = RxAudio::new(
        plan,
        mix,
        cfg.listen,
        playout_depth(&layout, phy_a),
        chan.receiver(),
    );
    if cfg.rate_match {
        audio = audio.with_rate_matching();
    }
    audio.set_drops(phy_a.caps().drops);
    let shared = PackShared::new();
    shared.set_layout(layout);
    let max_frame_len = phy_a.max_frame_len(0);
    let stream_phy = phy_a.caps().kind != PhyKind::PacketRadio;
    shared.caps.lock(|c| c.set(Some((max_frame_len, stream_phy, phy_a.caps().drops))));
    let drain_a = async {
        loop {
            radio_a.set_layout(shared.layout().unwrap_or(layout));
            match select(radio_a.step(phy_a), link.radio[0].receive()).await {
                Either::First(_) => {
                    let mut r = shared.rssi();
                    r[0] = radio_a.stats.last_rssi_dbm;
                    shared.set_rssi(r);
                    shared.set_radio_stats(radio_a.stats);
                }
                Either::Second(cmd) => {
                    defmt::info!("pack: radio A {:?}", cmd);
                    radio_command(phy_a, cmd, &link.scan, &link.channel_khz, &link.radio[0]).await;
                }
            }
        }
    };
    let drain_b = async {
        loop {
            radio_b.set_layout(shared.layout().unwrap_or(layout));
            match select(radio_b.step(phy_b), link.radio[1].receive()).await {
                Either::First(_) => {
                    let mut r = shared.rssi();
                    r[1] = radio_b.stats.last_rssi_dbm;
                    shared.set_rssi(r);
                }
                Either::Second(cmd) => {
                    defmt::info!("pack: radio B {:?}", cmd);
                    radio_command(phy_b, cmd, &link.scan, &link.channel_khz, &link.radio[1]).await;
                }
            }
        }
    };
    join(
        join(drain_a, drain_b),
        pack_audio(
            &mut audio,
            sink,
            &mut codec,
            keys,
            cfg,
            &shared,
            max_frame_len,
            stream_phy,
            link,
            None::<&mut CoreDecoder>,
        ),
    )
    .await;
    unreachable!()
}

/// Software-only I2S timing check, run with the codec's I2S_IN → I2S_OUT
/// loopback enabled: play a sine at `amplitude` (fraction of full scale)
/// while recording, and report the received-to-sent peak ratio and the
/// number of sample-to-sample jumps larger than a third of full scale.
///
/// Reading the numbers (each PIO program is either right or off by one
/// bit clock, and a shift doubles or halves the value and breaks the
/// sign):
///
/// | ratio | wraps at 0.9 FS | meaning |
/// |------:|----------------:|---------|
/// | 1.0 | 0 | both programs right |
/// | 2.0 | many | input late by one bit, or output early |
/// | 0.5 | 0 | input early by one bit, or output late |
/// | 1.0 | many | one early and one late: they cancel at 0.3 FS and wrap at 0.9 FS |
pub async fn i2s_loopback_test<S: AudioSource, K: AudioSink>(
    input: &mut S,
    output: &mut K,
    amplitude: f32,
    blocks: usize,
) -> (f32, u32) {
    use osrf_audio::{MixBlock, GROUPS_PER_BLOCK};
    use osrf_codec::{FULL_SCALE, GROUP};
    let mut phase = 0f32;
    let mut peak_sent = 0i32;
    let mut peak_got = 0i32;
    let mut wraps = 0u32;
    let mut last: Option<i32> = None;
    for k in 0..blocks {
        let mut out = MixBlock::SILENCE;
        for g in 0..GROUPS_PER_BLOCK {
            for i in 0..GROUP {
                // 375 Hz at 48 kHz: 128 samples per cycle, easy to see.
                phase += core::f32::consts::TAU / 128.0;
                let v = (sinf(phase) * amplitude * (FULL_SCALE - 1) as f32) as i32;
                out.left[g][i] = v;
                out.right[g][i] = -v;
                peak_sent = peak_sent.max(v.abs());
            }
        }
        let mut got = MixBlock::SILENCE;
        let _ = join(output.write_block(&out), input.read_block(&mut got)).await;
        // Skip the first blocks: the loop has a few frames of pipeline delay.
        if k < 8 {
            continue;
        }
        for g in 0..GROUPS_PER_BLOCK {
            for i in 0..GROUP {
                let v = got.left[g][i];
                peak_got = peak_got.max(v.abs());
                if let Some(p) = last {
                    if (v - p).abs() > FULL_SCALE / 3 {
                        wraps += 1;
                    }
                }
                last = Some(v);
            }
        }
    }
    (peak_got as f32 / peak_sent.max(1) as f32, wraps)
}

fn sinf(x: f32) -> f32 {
    // Range-reduce and use a short polynomial; a test tone does not need libm.
    let mut x = x % core::f32::consts::TAU;
    if x > core::f32::consts::PI {
        x -= core::f32::consts::TAU;
    }
    let x2 = x * x;
    x * (1.0
        - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0)))))
}

#[cfg(test)]
mod stream_follow_tests {
    use super::*;
    /// Streaming by mode: only `direct` of the menu streams, a switch standard <-> direct turns
    /// it off and on (partials paused at each), and with `STREAM_BY_MODE` off nothing changes.
    #[test]
    fn streaming_follows_the_mode_to_whole_blocks() {
        use osrf_audio_runtime::STREAM_ON;
        let streamed: std::vec::Vec<&str> = osrf_link_mode::MENU.iter().filter(|m| m.streams_play()).map(|m| m.name).collect();
        assert!(streamed.is_empty(), "{streamed:?}");
        osrf_audio_runtime::set_streaming(true);
        STREAM_BY_MODE.store(true, Ordering::Relaxed);
        // no mode streams (2026-10-25): from streaming, any mode turns it off and pauses partials
        for mode in osrf_link_mode::MENU.iter() {
            let on = false;
            osrf_audio_runtime::set_streaming(true);
            osrf_phy_api::PARTIALS_PAUSED.store(false, Ordering::Relaxed);
            stream_follow_mode(mode);
            assert_eq!(STREAM_ON.load(Ordering::Relaxed), on, "{}", mode.name);
            assert_eq!(osrf_audio_runtime::STREAM_TRIM_EARLY.load(Ordering::Relaxed), on, "{}", mode.name);
            assert!(osrf_phy_api::PARTIALS_PAUSED.load(Ordering::Relaxed), "{}: partials not paused at the switch", mode.name);
        }
        STREAM_BY_MODE.store(false, Ordering::Relaxed);
        osrf_audio_runtime::set_streaming(true);
        stream_follow_mode(&osrf_link_mode::STANDARD);
        assert!(STREAM_ON.load(Ordering::Relaxed), "fixed by the profile: unchanged");
        osrf_audio_runtime::set_streaming(false);
    }
}

/// The decoder ring's statics are shared: tests that use them take this.
#[cfg(test)]
static DECODE_RING_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod decoder_redo_tests {
    use super::*;

    /// A redo (`restore`) whose saved state is gone -- `rebuild_codec` cleared it, a mode
    /// change with the redo in flight -- is not decoded from the state the decoder moved on
    /// to: it is counted and comes back marked, for the block to be concealed.  A redo whose
    /// state is there decodes as before.
    #[test]
    fn a_redo_without_its_saved_state_is_marked_not_decoded() {
        let _g = DECODE_RING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let codec: &'static mut MixCodec = std::boxed::Box::leak(std::boxed::Box::new(MixCodec::new(osrf_link_mode::STANDARD.codec(Width::Stereo))));
        let mut dl = DecoderLoop::new(codec, Width::Stereo);
        let mut stage = CoreDecoder::new();
        // catch up with whatever an earlier test left in the ring
        let base = DECODE_RING.submitted.load(Ordering::Relaxed);
        DECODE_RING.done.store(base, Ordering::Relaxed);
        DECODE_RING.collected.store(base, Ordering::Relaxed);
        dl.next = base;
        stage.next = base;
        // SAFETY: the test lock above; no decoder loop runs elsewhere
        unsafe { *core::ptr::addr_of_mut!(DECODER_SAVED) = [const { None }; osrf_audio::STATE_SLOTS] };
        let mut job = osrf_audio::DecodeJob::new(osrf_link_mode::Listen::Stereo);
        job.slot = 1;
        job.restore = true;
        let misses = DECODER_REDO_MISSES.load(Ordering::Relaxed);
        embassy_futures::block_on(stage.submit(7, &job));
        assert!(dl.poll());
        let (out, failed) = embassy_futures::block_on(stage.collect_marked(7));
        assert!(failed, "a redo with no saved state must come back marked");
        assert_eq!(DECODER_REDO_MISSES.load(Ordering::Relaxed), misses + 1);
        assert!(out.left.iter().chain(out.right.iter()).flatten().all(|&v| v == 0));
        // with the state saved first (a streamed block's snapshot), the redo restores it
        let mut first = osrf_audio::DecodeJob::new(osrf_link_mode::Listen::Stereo);
        first.slot = 1;
        first.snapshot = true;
        embassy_futures::block_on(stage.submit(8, &first));
        assert!(dl.poll());
        assert!(!embassy_futures::block_on(stage.collect_marked(8)).1);
        let redos = DECODER_REDOS.load(Ordering::Relaxed);
        embassy_futures::block_on(stage.submit(9, &job));
        assert!(dl.poll());
        assert!(!embassy_futures::block_on(stage.collect_marked(9)).1);
        assert_eq!(DECODER_REDOS.load(Ordering::Relaxed), redos + 1);
        assert_eq!(DECODER_REDO_MISSES.load(Ordering::Relaxed), misses + 1);
    }
}

#[cfg(test)]
mod decoder_request_tests {
    use super::*;
    #[cfg(feature = "hq")]
    #[test]
    fn ten_bit_variants_and_snapshots_match_the_selected_codecs() {
        for mode in [&osrf_link_mode::HIGH_QUALITY, &osrf_link_mode::MAX_QUALITY] {
            for width in [Width::Mono, Width::Stereo] {
                let Codec::Subband(cfg) = mode.codec(width) else { panic!() };
                let (mut encoder, mut decoder) = (MixCodec::new(mode.codec(width)), MixCodec::new(mode.codec(width)));
                let mut reference = osrf_codec::hq::fx::SubbandAdpcmFx::new(*cfg);
                for group in 0..256u32 {
                    if group % 4 == 0 {
                        let f = encoder.encoder().resync_field(group / 4);
                        assert_eq!(f, reference.resync_field(group / 4));
                        decoder.decoder().apply_resync(group / 4, f);
                        decoder.decoder().apply_side_info(encoder.encoder().side_info());
                    }
                    let left = core::array::from_fn(|i| ((group as i32 * 4 + i as i32) % 97 - 48) * 50_000);
                    let right = left.map(|v| -v / 3);
                    let bits = encoder.encoder().encode(&left, &right);
                    assert_eq!(bits, reference.encode(&left, &right), "{} {width:?}", mode.name);
                    let snapshot = decoder.save_decoder();
                    let (mut a, mut b) = ([0; osrf_codec::GROUP], [0; osrf_codec::GROUP]);
                    decoder.decoder().decode(bits, &mut a, &mut b);
                    assert!(decoder.restore_decoder(&snapshot));
                    let (mut c, mut d) = ([0; osrf_codec::GROUP], [0; osrf_codec::GROUP]);
                    decoder.decoder().decode(bits, &mut c, &mut d);
                    assert_eq!((a, b), (c, d), "snapshot redo {} {width:?}", mode.name);
                }
            }
        }
    }

    #[test]
    fn decoder_profile_requests_rebuild_width_and_discard_old_snapshots() {
        let _g = DECODE_RING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut codec = MixCodec::new(osrf_link_mode::STANDARD.codec(Width::Stereo));
        let mut width = Width::Stereo;
        let mut saved = [const { None }; osrf_audio::STATE_SLOTS];
        let standard = osrf_link_mode::menu_index(&osrf_link_mode::STANDARD).unwrap();
        for (wanted, mode_only) in [(Width::Mono, false), (Width::Mono, true), (Width::Stereo, false)] {
            saved[0] = Some(codec.save_decoder());
            if mode_only { decoder_core_set_mode(standard); }
            else { decoder_core_set_profile(standard, wanted); }
            let req = DECODE_RING.mode_req.swap(0, Ordering::AcqRel);
            rebuild_codec(&mut codec, &mut saved, req, &mut width);
            assert_eq!(width, wanted);
            assert!(saved.iter().all(Option::is_none));
            assert_eq!(decode_ring_counters()[3], 0);
        }
    }
    #[test]
    fn mode_and_width_are_one_request_and_old_mode_only_calls_keep_width() {
        for (i, mode) in osrf_link_mode::MENU.iter().enumerate() {
            for width in [Width::Mono, Width::Stereo] {
                for (bits, wanted) in [(0, width), (1, Width::Mono), (2, Width::Stereo)] {
                    let req = (i as u32 + 1) | (bits << 16);
                    let (got, w) = decoder_request(req, width).unwrap();
                    assert_eq!(got.id, mode.id);
                    assert_eq!(w, wanted);
                }
            }
        }
        assert!(decoder_request(0, Width::Mono).is_none());
        assert!(decoder_request(0x30001, Width::Mono).is_none());
        assert!(decoder_request(0xffff, Width::Stereo).is_none());
    }
}
