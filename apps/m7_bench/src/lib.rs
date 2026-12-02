// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! How many mixes one Cortex-M7 can carry on the rack: the measurements, shared by the board
//! (the Teensy 4.1 profile's `m7-bench` image, DWT cycle counter) and the host tests
//! (no clock; the same runs, so the same checksums).
//!
//! * [`run_codecs`]: every mix's encoder over a long [`Program`], called as the rack's
//!   streamed step calls it (each mix's side info and resync field as the block starts, then
//!   group by group, every mix in turn), each call timed: cycles per group, per mix-block and
//!   per period for all the mixes, mean, worst and where the worst fell (a stereo-domain
//!   switch, a section of the programme).
//! * [`run_link`]: carriers on the real transmit path, `TxPump::step_streamed` into the real
//!   `StreamPhy` (framing into port words) over a port that only counts and checksums the
//!   words; in-band control and gapless as the `dual_gapless` rack.  The encoders sit behind
//!   a timing wrapper, so the link work (descriptor, bit packing, keystream, tag, BCH,
//!   control bit, framing) is the step's cycles less the encoders' and the feed's.
//!
//! Every run folds its output (the codec bits, or the air words) into an FNV-1a checksum the
//! host tests compute too: equal checksums mean the board ran the same code on the same input.

pub mod program;

use core::mem::{ManuallyDrop, MaybeUninit};
use osrf_audio::frame::FrameLayout;
use osrf_audio::io::MixFeed;
use osrf_audio::{BlockPlan, MixBlock, GROUPS_PER_BLOCK, MAX_MIXES};
use osrf_codec::fx::{FullbandAdpcmFx, SubbandAdpcmFx};
use osrf_codec::{Encoder, Group, GroupBits};
use osrf_link_mode::{LinkMode, Width};
use osrf_stream::phy::{BitPort, StreamPhy};
pub use program::Program;

/// The cycle counter and what reading it twice costs.
#[derive(Clone, Copy)]
pub struct Clock {
    pub cyc: fn() -> u32,
    /// Cycles between two back-to-back reads (subtracted from every interval).
    pub overhead: u32,
}

impl Clock {
    /// No clock (the host): every interval is 0.
    pub const NONE: Clock = Clock { cyc: zero, overhead: 0 };
    /// `cyc` with its overhead measured.
    pub fn calibrated(cyc: fn() -> u32) -> Clock {
        let mut best = u32::MAX;
        for _ in 0..64 {
            let a = cyc();
            let b = cyc();
            best = best.min(b.wrapping_sub(a));
        }
        Clock { cyc, overhead: best }
    }
    #[inline(always)]
    pub fn now(&self) -> u32 {
        (self.cyc)()
    }
    #[inline(always)]
    pub fn since(&self, t0: u32) -> u32 {
        (self.cyc)().wrapping_sub(t0).saturating_sub(self.overhead)
    }
}

fn zero() -> u32 {
    0
}

/// Buckets of a [`Stat`]'s histogram (plus one for everything above).
pub const HIST: usize = 1024;

/// Count, mean, least, most (and where), and a histogram for the quantiles.
#[derive(Clone)]
pub struct Stat {
    pub n: u64,
    pub sum: u64,
    pub min: u32,
    pub max: u32,
    /// The caller's tag for the largest value (see the run that fills it).
    pub max_at: u32,
    /// Bucket width in cycles.
    pub width: u32,
    pub hist: [u32; HIST + 1],
}

impl Stat {
    pub const fn new(width: u32) -> Stat {
        Stat { n: 0, sum: 0, min: u32::MAX, max: 0, max_at: 0, width, hist: [0; HIST + 1] }
    }
    pub fn add(&mut self, v: u32, at: u32) {
        self.n += 1;
        self.sum += v as u64;
        self.min = self.min.min(v);
        if v > self.max || self.n == 1 {
            self.max = v;
            self.max_at = at;
        }
        self.hist[((v / self.width) as usize).min(HIST)] += 1;
    }
    pub fn mean(&self) -> u32 {
        if self.n == 0 { 0 } else { (self.sum / self.n) as u32 }
    }
    /// The value (bucket's upper edge) at or below which `num / den` of the samples lie.
    pub fn quantile(&self, num: u64, den: u64) -> u32 {
        let want = (self.n * num).div_ceil(den);
        let mut acc = 0u64;
        for (i, &c) in self.hist.iter().enumerate() {
            acc += c as u64;
            if acc >= want {
                return if i == HIST { self.max } else { ((i as u32 + 1) * self.width).min(self.max) };
            }
        }
        self.max
    }
}

/// FNV-1a, 32-bit.
#[derive(Clone, Copy)]
pub struct Fnv(pub u32);

impl Fnv {
    pub const NEW: Fnv = Fnv(0x811C_9DC5);
    pub fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 = (self.0 ^ x as u32).wrapping_mul(0x0100_0193);
        }
    }
    pub fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }
    pub fn bits(&mut self, g: GroupBits) {
        self.bytes(&g.bits.to_le_bytes());
        self.bytes(&[g.len]);
    }
}

// ---- codecs ----------------------------------------------------------------------------------

/// Which codec a slot holds.
#[derive(Clone, Copy)]
pub enum Cfg {
    Subband(osrf_codec::sbadpcm::Config),
    Fullband(osrf_codec::fullband::Config),
}

impl Cfg {
    /// A link mode's codec for a mix of `width`.
    pub fn of(mode: &LinkMode, width: Width) -> Cfg {
        match mode.codec(width) {
            osrf_link_mode::Codec::Subband(c) => Cfg::Subband(*c),
            osrf_link_mode::Codec::Fullband(c) => Cfg::Fullband(*c),
            // the bench's runs are the 1 Mb/s modes; `pcm` (2 Mb/s, no codec state) is not one
            osrf_link_mode::Codec::Pcm(_) => panic!("the M7 bench has no pcm runs ({} is a 2 Mb/s mode)", mode.name),
        }
    }
}

/// Room for either fixed-point codec (the rack's `MixCodec` holds the same two), aligned as a
/// stack array would be (the DSP assembly may use 64-bit loads).
#[repr(C, align(32))]
pub union Slot {
    sb: ManuallyDrop<SubbandAdpcmFx>,
    fb: ManuallyDrop<FullbandAdpcmFx>,
}

/// A codec built in a [`Slot`]: the encoder the rack calls (as `&mut dyn Encoder`, as
/// `MixCodec::encoder` hands it out) and its stereo-switch count.
pub enum Codec<'a> {
    Sb(&'a mut SubbandAdpcmFx),
    Fb(&'a mut FullbandAdpcmFx),
}

impl<'a> Codec<'a> {
    /// Build `cfg` in place in `slot` (no codec-sized temporary on the stack).
    #[inline(never)]
    pub fn build(slot: &'a mut MaybeUninit<Slot>, cfg: Cfg) -> Codec<'a> {
        // SAFETY: the slot is valid and aligned for either codec; write_at writes every field
        unsafe {
            match cfg {
                Cfg::Subband(c) => {
                    let p = slot.as_mut_ptr() as *mut SubbandAdpcmFx;
                    SubbandAdpcmFx::write_at(p, c);
                    Codec::Sb(&mut *p)
                }
                Cfg::Fullband(c) => {
                    let p = slot.as_mut_ptr() as *mut FullbandAdpcmFx;
                    FullbandAdpcmFx::write_at(p, c);
                    Codec::Fb(&mut *p)
                }
            }
        }
    }
    pub fn enc(&mut self) -> &mut dyn Encoder {
        match self {
            Codec::Sb(c) => *c,
            Codec::Fb(c) => *c,
        }
    }
    pub fn switches(&self) -> u32 {
        match self {
            Codec::Sb(c) => c.stereo_switches(),
            Codec::Fb(_) => 0,
        }
    }
}

/// Where a group's cost was the run's worst.
#[derive(Clone, Copy, Default, Debug)]
pub struct Where {
    pub period: u32,
    pub group: u8,
    pub mix: u8,
    /// The stereo domain switched inside this call.
    pub switched: bool,
    /// The programme section (synthetic programme) the group was in.
    pub section: u8,
}

pub struct CodecReport {
    /// One `encode` call (one group of one mix).
    pub group: Stat,
    /// `encode` calls in which the stereo domain switched.
    pub switch_group: Stat,
    /// `side_info` + `resync_field` as a mix's block starts.
    pub head: Stat,
    /// One mix's block: head + four groups.
    pub mix_block: Stat,
    /// Mix blocks in which the stereo domain did not switch.
    pub plain_block: Stat,
    /// Every mix's block: what one period costs for this set of mixes.
    pub period: Stat,
    pub worst_group: Where,
    /// Per synthetic section, the most one group cost.
    pub section_max: [u32; program::SECTIONS as usize],
    pub switches: u32,
    pub checksum: u32,
}

/// Every codec in `codecs` over `periods` blocks of `prog`, in the rack's order; `between` is
/// called every 1000 periods outside the timed calls (the board polls its USB logger there).
#[inline(never)]
pub fn run_codecs(codecs: &mut [Codec], prog: &Program, periods: u32, clock: &Clock, between: &mut dyn FnMut(u32)) -> CodecReport {
    let mut r = CodecReport {
        group: Stat::new(32),
        switch_group: Stat::new(32),
        head: Stat::new(4),
        mix_block: Stat::new(64),
        plain_block: Stat::new(64),
        period: Stat::new(256),
        worst_group: Where::default(),
        section_max: [0; program::SECTIONS as usize],
        switches: 0,
        checksum: 0,
    };
    let n = codecs.len();
    assert!(n <= 8, "at most 8 mixes a run");
    let mut sum = Fnv::NEW;
    let mut audio = [MixBlock::SILENCE; 8];
    let mut mix_cyc = [0u32; 8];
    let mut mix_switched = [false; 8];
    let mut worst = 0u32;
    for p in 0..periods {
        let mut period_cyc = 0u32;
        // the block's start: side info, then the resync field, for every mix (step_streamed)
        for (m, c) in codecs.iter_mut().enumerate() {
            let t = clock.now();
            let side = c.enc().side_info();
            let rs = c.enc().resync_field(p);
            let d = clock.since(t);
            r.head.add(d, p);
            mix_cyc[m] = d;
            mix_switched[m] = false;
            sum.u32(side as u32);
            sum.u32(rs);
        }
        for g in 0..GROUPS_PER_BLOCK {
            let gi = p * GROUPS_PER_BLOCK as u32 + g as u32;
            for (m, a) in audio.iter_mut().enumerate().take(n) {
                let mb: &mut MixBlock = a;
                let (l, rr): (&mut Group, &mut Group) = (&mut mb.left[g], &mut mb.right[g]);
                prog.group(m as u32, gi, l, rr);
            }
            for (m, c) in codecs.iter_mut().enumerate() {
                let sw0 = c.switches();
                let t = clock.now();
                let bits = c.enc().encode(&audio[m].left[g], &audio[m].right[g]);
                let d = clock.since(t);
                let switched = c.switches() != sw0;
                sum.bits(bits);
                r.group.add(d, p);
                if switched {
                    r.switch_group.add(d, p);
                }
                let sec = prog.section(m as u32, gi);
                let sm = &mut r.section_max[sec as usize];
                *sm = (*sm).max(d);
                if d > worst || (p == 0 && g == 0 && m == 0) {
                    worst = d;
                    r.worst_group = Where { period: p, group: g as u8, mix: m as u8, switched, section: sec as u8 };
                }
                mix_cyc[m] += d;
                mix_switched[m] |= switched;
            }
        }
        for (m, &c) in mix_cyc.iter().enumerate().take(n) {
            r.mix_block.add(c, p * 8 + m as u32);
            if !mix_switched[m] {
                r.plain_block.add(c, p * 8 + m as u32);
            }
            period_cyc += c;
        }
        r.period.add(period_cyc, p);
        if p % 1000 == 999 {
            between(p + 1);
        }
    }
    r.switches = codecs.iter().map(|c| c.switches()).sum();
    r.checksum = sum.0;
    r
}

// ---- the transmit path ----------------------------------------------------------------------

/// An encoder behind a timer: the rack's encoder, called through `&mut dyn Encoder` as the
/// pump calls it, its cycles added up.
pub struct Timed<'a> {
    inner: Option<&'a mut dyn Encoder>,
    clock: Clock,
    pub cycles: u32,
}

impl Encoder for Timed<'_> {
    fn bits_per_group(&self) -> u32 {
        self.inner.as_ref().map_or(0, |e| e.bits_per_group())
    }
    fn algorithmic_delay(&self) -> u32 {
        self.inner.as_ref().map_or(0, |e| e.algorithmic_delay())
    }
    fn encode(&mut self, left: &Group, right: &Group) -> GroupBits {
        let Some(e) = self.inner.as_mut() else { return GroupBits::EMPTY };
        let t = self.clock.now();
        let b = e.encode(left, right);
        self.cycles += self.clock.since(t);
        b
    }
    fn reset(&mut self) {
        if let Some(e) = self.inner.as_mut() {
            e.reset();
        }
    }
    fn channels(&self) -> u8 {
        self.inner.as_ref().map_or(2, |e| e.channels())
    }
    fn side_info(&self) -> u8 {
        self.inner.as_ref().map_or(0, |e| e.side_info())
    }
    fn resync_bits(&self) -> u8 {
        self.inner.as_ref().map_or(0, |e| e.resync_bits())
    }
    fn resync_field(&mut self, period: u32) -> u32 {
        let Some(e) = self.inner.as_mut() else { return 0 };
        let t = self.clock.now();
        let f = e.resync_field(period);
        self.cycles += self.clock.since(t);
        f
    }
}

/// The capture side: every mix's group from the programme, timed.
pub struct Feed<'p> {
    prog: Program<'p>,
    /// The programme mix each of this carrier's mixes plays.
    first_mix: u32,
    n: usize,
    mono: [bool; MAX_MIXES],
    groups: u32,
    clock: Clock,
    pub cycles: u32,
}

impl MixFeed for Feed<'_> {
    type Error = core::convert::Infallible;
    async fn read_mixes(&mut self, out: &mut [MixBlock]) -> Result<(), Self::Error> {
        for g in 0..GROUPS_PER_BLOCK {
            self.read_mixes_group(g, out).await?;
        }
        Ok(())
    }
    async fn read_mixes_group(&mut self, g: usize, out: &mut [MixBlock]) -> Result<(), Self::Error> {
        let t = self.clock.now();
        for (m, mb) in out.iter_mut().enumerate().take(self.n) {
            let (l, r) = (&mut mb.left[g], &mut mb.right[g]);
            self.prog.group(self.first_mix + m as u32, self.groups, l, r);
            if self.mono[m] {
                // a mono mix is one channel to both ears (`Route::mono`)
                *r = *l;
            }
        }
        self.groups += 1;
        self.cycles += self.clock.since(t);
        Ok(())
    }
}

/// The FlexIO port's stand-in: takes every word at once, counts and checksums them.
pub struct Port {
    pub words: u32,
    pub sum: Fnv,
}

impl BitPort for Port {
    type Error = core::convert::Infallible;
    async fn write(&mut self, words: &[u32]) -> Result<(), Self::Error> {
        for &w in words {
            self.sum.u32(w);
        }
        self.words += words.len() as u32;
        Ok(())
    }
    async fn read(&mut self, _words: &mut [u32]) -> Result<usize, Self::Error> {
        Ok(0)
    }
}

/// Drive a future that never waits (the bench's port and feed never do).
pub fn block_on<F: core::future::Future>(f: F) -> F::Output {
    use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
    fn noop(_: *const ()) {}
    fn clone(p: *const ()) -> RawWaker {
        RawWaker::new(p, &VTABLE)
    }
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
    // SAFETY: the vtable's functions do nothing with the (null) data pointer
    let waker = unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VTABLE)) };
    let mut cx = Context::from_waker(&waker);
    let mut f = core::pin::pin!(f);
    match f.as_mut().poll(&mut cx) {
        Poll::Ready(v) => v,
        Poll::Pending => panic!("bench future pended"),
    }
}

/// The bench's system key, device id (salt) and mix labels.
pub const KEY: [u8; osrf_crypto::KEY_LEN] = [0x5A; osrf_crypto::KEY_LEN];
pub const SALT: u32 = 0x0B5E_C0DE;
const LABELS: [&str; 4] = ["Mix A", "Mix B", "Mix C", "Mix D"];

/// One carrier as the rack runs it: its pump (`TxPump`), the stream PHY over the counting
/// port, the feed and the mixes' codecs.
pub struct Carrier<'a, 's, 'p> {
    pub pump: osrf_audio_runtime::TxPump,
    pub phy: StreamPhy<'static, Port>,
    pub feed: Feed<'p>,
    pub codecs: &'a mut [Codec<'s>],
}

impl<'a, 's, 'p> Carrier<'a, 's, 'p> {
    /// Carrier `index` of `mode` / `layout`, its mixes playing programme mixes from
    /// `index * layout.len()` on; `codecs` built for the layout (see [`Cfg::of`]).
    pub fn new(index: u32, mode: &'static LinkMode, layout: &'static [Width], codecs: &'a mut [Codec<'s>], prog: Program<'p>, clock: Clock) -> Self {
        let plan = BlockPlan::new(mode, layout).expect("the layout fits the mode");
        let shape = &osrf_stream::phy::DUAL_RAW;
        let mut pump = osrf_audio_runtime::TxPump::new(
            plan,
            &KEY,
            SALT.wrapping_add(index),
            FrameLayout::bare(plan.bytes()),
            &LABELS[..layout.len()],
            osrf_crypto::stream::StreamKind::ChaCha20Poly1305,
        );
        // the dual_gapless rack: rate-matched, control in band (run_rack_with)
        pump.set_gapless(true);
        let in_band = pump.set_in_band_control(shape.format.payload_bytes as usize);
        assert!(in_band, "in-band control fits");
        let mut mono = [false; MAX_MIXES];
        for (m, w) in layout.iter().enumerate() {
            mono[m] = matches!(w, Width::Mono);
        }
        Carrier {
            pump,
            phy: StreamPhy::new(Port { words: 0, sum: Fnv::NEW }, shape),
            feed: Feed { prog, first_mix: index * layout.len() as u32, n: layout.len(), mono, groups: 0, clock, cycles: 0 },
            codecs,
        }
    }

    /// One period: `TxPump::step_streamed`, the encoders timed.  Returns (step, encoders,
    /// feed) cycles.
    pub fn step(&mut self, clock: &Clock) -> (u32, u32, u32) {
        let n = self.codecs.len();
        let mut it = self.codecs.iter_mut();
        let mut timed: [Timed; MAX_MIXES] = core::array::from_fn(|_| Timed { inner: it.next().map(|c| c.enc()), clock: *clock, cycles: 0 });
        let mut tr = timed.iter_mut();
        let mut encs: [&mut dyn Encoder; MAX_MIXES] = core::array::from_fn(|_| tr.next().unwrap() as &mut dyn Encoder);
        let f0 = self.feed.cycles;
        let t = clock.now();
        let r = block_on(self.pump.step_streamed(&mut self.phy, &mut self.feed, &mut encs[..n], None));
        let total = clock.since(t);
        assert!(r.is_ok(), "the bench port never fails");
        let enc: u32 = timed.iter().map(|t| t.cycles).sum();
        (total, enc, self.feed.cycles - f0)
    }
}

pub struct LinkReport {
    /// The whole step (every carrier's), per period.
    pub step: Stat,
    /// Its encoders.
    pub encode: Stat,
    /// Its feed (the programme's samples into the blocks: the bench's, not the rack's).
    pub feed: Stat,
    /// The rest, per carrier-step: the link work.  `max_at` is the period.
    pub link: Stat,
    /// `osrf_audio::ENCODE_PROBE` over the run: put_group, tag, BCH, keystream cycles, blocks.
    pub probe: [u32; 5],
    /// Port words written (all carriers) and the air checksum (all carriers' words in turn).
    pub words: u32,
    pub checksum: u32,
    pub block_bytes: usize,
}

/// `periods` periods of every carrier in `carriers`, one step each in turn.
#[inline(never)]
pub fn run_link(carriers: &mut [Carrier], periods: u32, clock: &Clock, between: &mut dyn FnMut(u32)) -> LinkReport {
    use core::sync::atomic::Ordering::Relaxed;
    let probe0: [u32; 5] = core::array::from_fn(|i| osrf_audio::ENCODE_PROBE[i].load(Relaxed));
    let mut r = LinkReport {
        step: Stat::new(256),
        encode: Stat::new(256),
        feed: Stat::new(16),
        link: Stat::new(32),
        probe: [0; 5],
        words: 0,
        checksum: 0,
        block_bytes: carriers.first().map_or(0, |c| c.pump.plan().bytes()),
    };
    for p in 0..periods {
        let (mut st, mut en, mut fe) = (0, 0, 0);
        for c in carriers.iter_mut() {
            let (s, e, f) = c.step(clock);
            r.link.add(s.saturating_sub(e + f), p);
            st += s;
            en += e;
            fe += f;
        }
        r.step.add(st, p);
        r.encode.add(en, p);
        r.feed.add(fe, p);
        if p % 1000 == 999 {
            between(p + 1);
        }
    }
    r.probe = core::array::from_fn(|i| osrf_audio::ENCODE_PROBE[i].load(Relaxed).wrapping_sub(probe0[i]));
    let mut sum = Fnv::NEW;
    for c in carriers.iter_mut() {
        let port = c.phy.port();
        r.words += port.words;
        sum.u32(port.sum.0);
    }
    r.checksum = sum.0;
    r
}

// ---- the runs the board makes (the host tests make them too) ---------------------------------

/// One codec run: `mixes` mixes of `mode`'s codec for `width` over `periods` blocks.
#[derive(Clone, Copy)]
pub struct CodecRun {
    pub name: &'static str,
    pub mode: &'static LinkMode,
    pub width: Width,
    pub mixes: usize,
    pub periods: u32,
}

/// Codec runs with one carrier's mixes (30 s for the three that size the rack).
pub const CODEC_RUNS: [CodecRun; 5] = [
    CodecRun { name: "standard sb372rs_m168 stereo", mode: &osrf_link_mode::STANDARD, width: Width::Stereo, mixes: 2, periods: 90_000 },
    CodecRun { name: "direct fb384 stereo", mode: &osrf_link_mode::DIRECT, width: Width::Stereo, mixes: 2, periods: 90_000 },
    CodecRun { name: "standard sb192m_m168 mono", mode: &osrf_link_mode::STANDARD, width: Width::Mono, mixes: 4, periods: 90_000 },
    CodecRun { name: "low_latency sb384as_t8 stereo", mode: &osrf_link_mode::LOW_LATENCY, width: Width::Stereo, mixes: 2, periods: 30_000 },
    CodecRun { name: "range sb324as stereo", mode: &osrf_link_mode::RANGE, width: Width::Stereo, mixes: 2, periods: 30_000 },
];
/// Eight mixes at once (four carriers' worth): the data-cache case when the states are not
/// in tightly coupled memory.
pub const CODEC_RUNS_8: [CodecRun; 3] = [
    CodecRun { name: "standard sb372rs_m168 stereo x8", mode: &osrf_link_mode::STANDARD, width: Width::Stereo, mixes: 8, periods: 30_000 },
    CodecRun { name: "direct fb384 stereo x8", mode: &osrf_link_mode::DIRECT, width: Width::Stereo, mixes: 8, periods: 30_000 },
    CodecRun { name: "standard sb192m_m168 mono x8", mode: &osrf_link_mode::STANDARD, width: Width::Mono, mixes: 8, periods: 30_000 },
];

/// The runs over a PCM excerpt of `frames` frames: the standard and direct stereo codecs, two
/// mixes, the excerpt once through (each mix from its own offset in it).
pub fn pcm_runs(frames: u32) -> [CodecRun; 2] {
    [CODEC_RUNS[0], CODEC_RUNS[1]].map(|r| CodecRun { periods: frames / 16, ..r })
}

/// One link run: `carriers` carriers of `mode` / `layout`, `periods` periods.
#[derive(Clone, Copy)]
pub struct LinkRun {
    pub name: &'static str,
    pub mode: &'static LinkMode,
    pub layout: &'static [Width],
    pub carriers: usize,
    pub periods: u32,
}

pub const LINK_RUNS: [LinkRun; 4] = [
    LinkRun { name: "standard 2 stereo", mode: &osrf_link_mode::STANDARD, layout: &osrf_link_mode::DUAL_STEREO, carriers: 1, periods: 30_000 },
    LinkRun { name: "direct 2 stereo", mode: &osrf_link_mode::DIRECT, layout: &osrf_link_mode::DUAL_STEREO, carriers: 1, periods: 30_000 },
    LinkRun { name: "standard 4 mono", mode: &osrf_link_mode::STANDARD, layout: &osrf_link_mode::QUAD_MONO, carriers: 1, periods: 30_000 },
    LinkRun { name: "standard 4 carriers x 2 stereo", mode: &osrf_link_mode::STANDARD, layout: &osrf_link_mode::DUAL_STEREO, carriers: 4, periods: 15_000 },
];

/// Build `codecs.len()` codecs of `cfg` into the first slots; `f` gets them as a slice.
pub fn with_codecs<R>(cfg: Cfg, mixes: usize, slots: &mut [MaybeUninit<Slot>], f: impl FnOnce(&mut [Codec]) -> R) -> R {
    assert!(mixes <= 8 && mixes <= slots.len(), "a slot per mix, at most 8");
    let mut arr: [MaybeUninit<Codec>; 8] = [const { MaybeUninit::uninit() }; 8];
    for (a, s) in arr.iter_mut().zip(slots.iter_mut()).take(mixes) {
        a.write(Codec::build(s, cfg));
    }
    // SAFETY: the first `mixes` elements were written just above; Codec needs no drop
    let codecs = unsafe { core::slice::from_raw_parts_mut(arr.as_mut_ptr() as *mut Codec, mixes) };
    f(codecs)
}

/// Build `run`'s codecs into `slots` and run them.
#[inline(never)]
pub fn codec_run(run: &CodecRun, slots: &mut [MaybeUninit<Slot>], prog: &Program, clock: &Clock, between: &mut dyn FnMut(u32)) -> CodecReport {
    with_codecs(Cfg::of(run.mode, run.width), run.mixes, slots, |c| run_codecs(c, prog, run.periods, clock, between))
}

/// Build `run`'s carriers (their codecs into `slots`, a mix a slot) and run them.
#[inline(never)]
pub fn link_run(run: &LinkRun, slots: &mut [MaybeUninit<Slot>], prog: &Program, clock: &Clock, between: &mut dyn FnMut(u32)) -> LinkReport {
    const MAX_CARRIERS: usize = 4;
    assert!(run.carriers <= MAX_CARRIERS);
    let per = run.layout.len();
    let mixes = per * run.carriers;
    // every mix of a carrier has the same width in these layouts
    let cfg = Cfg::of(run.mode, run.layout[0]);
    with_codecs(cfg, mixes, slots, |codecs| {
        let mut rest = codecs;
        let mut arr: [MaybeUninit<Carrier>; MAX_CARRIERS] = [const { MaybeUninit::uninit() }; MAX_CARRIERS];
        for (i, a) in arr.iter_mut().enumerate().take(run.carriers) {
            let (mine, more) = rest.split_at_mut(per);
            rest = more;
            a.write(Carrier::new(i as u32, run.mode, run.layout, mine, *prog, *clock));
        }
        // SAFETY: the first `carriers` elements were written above; dropped below
        let carriers = unsafe { core::slice::from_raw_parts_mut(arr.as_mut_ptr() as *mut Carrier, run.carriers) };
        let r = run_link(carriers, run.periods, clock, between);
        for c in carriers.iter_mut() {
            // SAFETY: each written once, dropped once
            unsafe { core::ptr::drop_in_place(c) };
        }
        r
    })
}

#[cfg(test)]
mod tests;
