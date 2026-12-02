// SPDX-License-Identifier: AGPL-3.0-or-later
//! Rack inputs: every capture the box has, concatenated into one channel
//! space, and a [`Router`] that picks which channels feed each mix.
//!
//! A capture is anything that delivers a block of N mono channels: a
//! stereo codec (2), a quad-input ADC (4), an Ultranet receiver (16).
//! Several captures combine as a tuple, `(a, b)` or `(a, b, c)`, whose
//! channels are numbered in tuple order — a rack with an eight-input
//! board and an Ultranet port sees channels 0–7 and 8–23.  The
//! [`Router`] holds one [`Route`] per mix (left and right channel
//! numbers, the same one twice for a single-channel feed, [`NO_INPUT`] for
//! silence) and turns one capture block into one [`MixBlock`] per mix,
//! which is all the transmit pump ever sees ([`MixFeed`]).  Routes are
//! plain values that change at run time, so a channel picker on the
//! rack UI is a `set_route` call.
//! The pair stays intact across format changes: the encoding boundary averages
//! both inputs for mono and sends them independently for stereo.
//!
//! Captures in a tuple are read one after another; that is fine when
//! they share a sample clock (one master clock, DMA double buffers on
//! each), which every rack layout does — a capture on its own clock
//! joins through [`Matched`], the rate matcher, not a different router.

use core::cell::Cell;

use crate::gain::{GainRamp, MasterGains, MASTER};
use crate::io::{AudioSource, MixFeed};
use crate::{MixBlock, GROUPS_PER_BLOCK, MAX_MIXES};
use osrf_codec::Group;
use osrf_link_mode::Width;

/// Input channels a rack can have across all its captures.
pub const MAX_INPUTS: usize = 32;
/// Route entry that plays silence.
pub const NO_INPUT: u8 = 0xFF;

/// One block of one mono channel.
pub type ChannelBlock = [Group; GROUPS_PER_BLOCK];
pub const SILENT_CHANNEL: ChannelBlock = [[0; osrf_codec::GROUP]; GROUPS_PER_BLOCK];

/// A capture of `channels()` mono channels, one block at a time.
pub trait ChannelSource {
    type Error: core::fmt::Debug;
    /// Channels this capture delivers; fixed for its life.
    fn channels(&self) -> usize;
    /// Fill `out` (exactly `channels()` long) with the next block.
    async fn read_channels(&mut self, out: &mut [ChannelBlock]) -> Result<(), Self::Error>;
    /// Group `g` of the next block into `out` (see [`AudioSource::read_group`]); by default
    /// the whole block at group 0.
    async fn read_channels_group(&mut self, g: usize, out: &mut [ChannelBlock]) -> Result<(), Self::Error> {
        if g == 0 {
            self.read_channels(out).await
        } else {
            Ok(())
        }
    }
    /// The capture's own number for the block last read, if it counts
    /// them (every block the DMA delivered, dropped or not).
    fn sequence(&self) -> Option<u32> {
        None
    }
}

/// A capture that can also be asked, without waiting, whether a block
/// is ready: what a [`Matched`] source needs, so the consumer's clock —
/// not the source's — paces the loop.  A DMA capture drained by its own
/// task into a queue is the usual implementation (the runtime's
/// `CaptureQueue`).
pub trait PolledSource: ChannelSource {
    /// Fill `out` with the next block if one is ready; `Ok(false)` when
    /// none is.
    fn try_read_channels(&mut self, out: &mut [ChannelBlock]) -> Result<bool, Self::Error>;
}

/// A capture on its own sample clock, rate-matched to the consumer's
/// ([`crate::rate`]).  Reads whatever the source has ready into the
/// matcher, waits for the source only when the matcher cannot produce a
/// block yet, and hands out one block per call at the consumer's rate.
/// Bench: the last [`Matched`] read's matcher state (starved, overflowed, ratio ppm as u32,
/// reservoir fill in samples), for a stats line that cannot reach the feed's type.
pub static MATCH_STATS: [core::sync::atomic::AtomicU32; 4] = [const { core::sync::atomic::AtomicU32::new(0) }; 4];

pub struct Matched<S: PolledSource, const N: usize> {
    source: S,
    matcher: crate::rate::RateMatcher<N>,
    buf: [ChannelBlock; N],
}

impl<S: PolledSource, const N: usize> Matched<S, N> {
    pub fn new(source: S) -> Self {
        let n = source.channels();
        debug_assert!(n <= N);
        Matched {
            matcher: crate::rate::RateMatcher::new(n.min(N)),
            source,
            buf: [SILENT_CHANNEL; N],
        }
    }
    /// Board-known source/output sample-clock ratio, independent of software stalls.
    pub fn with_clock_ratio(mut self, ratio: f32) -> Self {
        self.matcher.set_clock_ratio(ratio);
        self
    }
    pub fn matcher(&self) -> &crate::rate::RateMatcher<N> {
        &self.matcher
    }
    pub fn source(&mut self) -> &mut S {
        &mut self.source
    }
}

impl<S: PolledSource, const N: usize> ChannelSource for Matched<S, N> {
    type Error = S::Error;
    fn channels(&self) -> usize {
        self.source.channels().min(N)
    }
    async fn read_channels(&mut self, out: &mut [ChannelBlock]) -> Result<(), S::Error> {
        let n = self.channels();
        loop {
            while self.source.try_read_channels(&mut self.buf[..n])? {
                self.matcher.push(&self.buf[..n]);
            }
            if self.matcher.ready() {
                break;
            }
            self.source.read_channels(&mut self.buf[..n]).await?;
            self.matcher.push(&self.buf[..n]);
        }
        let m = n.min(out.len());
        self.matcher.pull(&mut out[..m]);
        self.matcher.control_on_fill();
        MATCH_STATS[0].store(self.matcher.stats.starved, core::sync::atomic::Ordering::Relaxed);
        MATCH_STATS[1].store(self.matcher.stats.overflowed, core::sync::atomic::Ordering::Relaxed);
        MATCH_STATS[2].store(self.matcher.ratio_ppm() as u32, core::sync::atomic::Ordering::Relaxed);
        MATCH_STATS[3].store(self.matcher.fill() as u32, core::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

/// A stereo [`AudioSource`] seen as a two-channel capture.
pub struct Stereo<S>(pub S);

impl<S: AudioSource> ChannelSource for Stereo<S> {
    type Error = S::Error;
    fn channels(&self) -> usize {
        2
    }
    async fn read_channels(&mut self, out: &mut [ChannelBlock]) -> Result<(), S::Error> {
        let mut b = MixBlock::SILENCE;
        self.0.read_block(&mut b).await?;
        out[0] = b.left;
        out[1] = b.right;
        Ok(())
    }
    async fn read_channels_group(&mut self, g: usize, out: &mut [ChannelBlock]) -> Result<(), S::Error> {
        let mut b = MixBlock { left: out[0], right: out[1] };
        let r = self.0.read_group(g, &mut b).await;
        out[0] = b.left;
        out[1] = b.right;
        r
    }
}

/// Which capture of a tuple failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureFailed(pub u8);

macro_rules! tuple_source {
    ($($name:ident $idx:tt),+) => {
        impl<$($name: ChannelSource),+> ChannelSource for ($($name,)+) {
            type Error = CaptureFailed;
            fn channels(&self) -> usize {
                0 $(+ self.$idx.channels())+
            }
            async fn read_channels(&mut self, out: &mut [ChannelBlock]) -> Result<(), CaptureFailed> {
                let mut at = 0;
                $(
                    let n = self.$idx.channels();
                    self.$idx
                        .read_channels(&mut out[at..at + n])
                        .await
                        .map_err(|_| CaptureFailed($idx))?;
                    at += n;
                )+
                let _ = at;
                Ok(())
            }
        }
    };
}
tuple_source!(A 0, B 1);
tuple_source!(A 0, B 1, C 2);
tuple_source!(A 0, B 1, C 2, D 3);

/// Which input channels one mix hears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub left: u8,
    pub right: u8,
}

impl Route {
    pub const SILENT: Route = Route {
        left: NO_INPUT,
        right: NO_INPUT,
    };
    pub const fn stereo(left: u8, right: u8) -> Route {
        Route { left, right }
    }
    /// One channel on both sides: a mono mix, or a mono feed to a stereo
    /// mix.
    pub const fn mono(ch: u8) -> Route {
        Route {
            left: ch,
            right: ch,
        }
    }
    /// Every channel this route names is below `channels`, or silence.
    pub const fn fits(&self, channels: usize) -> bool {
        (self.left == NO_INPUT || (self.left as usize) < channels)
            && (self.right == NO_INPUT || (self.right as usize) < channels)
    }
}

/// One route per mix slot.
pub type Routes = [Route; MAX_MIXES];

/// The routes a profile gets when it names none: walk the input channels
/// in order, a stereo mix taking two and a mono mix one, wrapping round
/// when they run out.  One stereo input feeds every mix; a four-input
/// board feeds two stereo mixes as two pairs or four mono mixes one each.
pub const fn default_routes(layout: &[Width], channels: usize) -> Routes {
    let mut routes = [Route::SILENT; MAX_MIXES];
    if channels == 0 {
        return routes;
    }
    let mut next = 0usize;
    let mut i = 0;
    while i < layout.len() && i < MAX_MIXES {
        match layout[i] {
            Width::Stereo => {
                if next + 1 >= channels {
                    next = 0;
                }
                let l = next as u8;
                let r = if channels > 1 { (next + 1) as u8 } else { l };
                routes[i] = Route::stereo(l, r);
                next = if channels > 1 { next + 2 } else { 0 };
            }
            Width::Mono => {
                if next >= channels {
                    next = 0;
                }
                routes[i] = Route::mono(next as u8);
                next += 1;
            }
        }
        i += 1;
    }
    routes
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteError {
    /// Mix slot beyond [`MAX_MIXES`].
    NoSuchMix,
    /// A channel number the capture does not have.
    NoSuchChannel,
}

/// Capture block → one [`MixBlock`] per mix, each through its master gain
/// ([`crate::gain`]; at 0 dB unmuted, the default, the samples pass untouched).
pub struct Router<S: ChannelSource> {
    source: S,
    routes: Routes,
    block: [ChannelBlock; MAX_INPUTS],
    gains: &'static MasterGains,
    ramps: [GainRamp; MAX_MIXES],
    /// Per mix, (left, right) peak magnitude after the master gain since the meter last read
    /// it ([`MixFeed::take_mix_peak`]).
    mix_peaks: [Cell<(u32, u32)>; MAX_MIXES],
    /// Capture errors so far (the mixes got silence).
    pub errors: u32,
}

/// Largest magnitude in a group.
#[inline]
fn group_peak(g: &Group) -> u32 {
    g.iter().fold(0, |m, s| m.max(s.unsigned_abs()))
}

impl<S: ChannelSource> Router<S> {
    /// Routes naming channels the capture lacks are kept and play silence
    /// (the profile may describe a bigger box than is plugged in);
    /// [`Router::set_route`] refuses them at run time.
    pub fn new(source: S, routes: Routes) -> Self {
        debug_assert!(source.channels() <= MAX_INPUTS);
        Router {
            source,
            routes,
            block: [SILENT_CHANNEL; MAX_INPUTS],
            gains: &MASTER,
            ramps: core::array::from_fn(|m| GainRamp::settled(MASTER.word(m))),
            mix_peaks: core::array::from_fn(|_| Cell::new((0, 0))),
            errors: 0,
        }
    }
    /// Master gains from `gains` instead of [`MASTER`] (tests, a second feed), settled at
    /// what they hold now.
    pub fn with_gains(mut self, gains: &'static MasterGains) -> Self {
        self.gains = gains;
        self.ramps = core::array::from_fn(|m| GainRamp::settled(gains.word(m)));
        self
    }
    pub fn channels(&self) -> usize {
        self.source.channels()
    }
    pub fn routes(&self) -> &Routes {
        &self.routes
    }
    pub fn route(&self, mix: usize) -> Route {
        self.routes[mix.min(MAX_MIXES - 1)]
    }
    pub fn set_route(&mut self, mix: usize, route: Route) -> Result<(), RouteError> {
        if mix >= MAX_MIXES {
            return Err(RouteError::NoSuchMix);
        }
        if !route.fits(self.source.channels()) {
            return Err(RouteError::NoSuchChannel);
        }
        self.routes[mix] = route;
        Ok(())
    }
    pub fn source(&mut self) -> &mut S {
        &mut self.source
    }
    pub fn release(self) -> S {
        self.source
    }
    /// The last captured block of one channel (a level meter reads this).
    pub fn channel(&self, ch: usize) -> &ChannelBlock {
        &self.block[ch.min(MAX_INPUTS - 1)]
    }
    fn pick(&self, ch: u8) -> &ChannelBlock {
        let ch = ch as usize;
        if ch < self.source.channels().min(MAX_INPUTS) {
            &self.block[ch]
        } else {
            &SILENT_CHANNEL
        }
    }
}

/// One input module as a profile declares it: what the rack UI shows as
/// a slot heading, with its channel count.  The flat channel space
/// numbers slots in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub name: &'static str,
    pub channels: u8,
}

impl<S: ChannelSource> MixFeed for Router<S> {
    type Error = S::Error;
    fn input_channels(&self) -> usize {
        self.channels()
    }
    fn route(&self, mix: usize) -> Option<Route> {
        (mix < MAX_MIXES).then(|| self.routes[mix])
    }
    fn set_route(&mut self, mix: usize, route: Route) -> Result<(), RouteError> {
        Router::set_route(self, mix, route)
    }
    fn supports_route_batch(&self) -> bool { true }
    fn set_routes(&mut self, routes: &[Route]) -> Result<(), RouteError> {
        if routes.is_empty() || routes.len() > MAX_MIXES {return Err(RouteError::NoSuchMix);}
        if routes.iter().any(|r| !r.fits(self.channels())) {return Err(RouteError::NoSuchChannel);}
        self.routes.fill(Route::SILENT);
        self.routes[..routes.len()].copy_from_slice(routes);
        Ok(())
    }
    fn sequence(&self) -> Option<u32> {
        self.source.sequence()
    }
    fn take_mix_peak(&self, mix: usize) -> Option<(u32, u32)> {
        self.mix_peaks.get(mix).map(|p| p.replace((0, 0)))
    }
    fn input_peak(&self, ch: usize) -> i32 {
        if ch >= self.channels() {
            return 0;
        }
        self.channel(ch)
            .iter()
            .flat_map(|g| g.iter())
            .map(|s| s.unsigned_abs() as i32)
            .max()
            .unwrap_or(0)
    }
    async fn read_mixes(&mut self, out: &mut [MixBlock]) -> Result<(), S::Error> {
        let n = self.source.channels().min(MAX_INPUTS);
        let r = self.source.read_channels(&mut self.block[..n]).await;
        if r.is_err() {
            self.errors += 1;
            for i in 0..n {
                self.block[i] = SILENT_CHANNEL;
            }
        }
        for (i, m) in out.iter_mut().enumerate().take(MAX_MIXES) {
            let route = self.routes[i];
            m.left = *self.pick(route.left);
            m.right = *self.pick(route.right);
            let ramp = &mut self.ramps[i];
            ramp.follow(self.gains.word(i));
            let (mut pl, mut pr) = self.mix_peaks[i].get();
            for g in 0..GROUPS_PER_BLOCK {
                ramp.apply(&mut m.left[g], &mut m.right[g]);
                pl = pl.max(group_peak(&m.left[g]));
                pr = pr.max(group_peak(&m.right[g]));
            }
            self.mix_peaks[i].set((pl, pr));
        }
        r
    }
    async fn read_mixes_group(&mut self, g: usize, out: &mut [MixBlock]) -> Result<(), S::Error> {
        let n = self.source.channels().min(MAX_INPUTS);
        let r = self.source.read_channels_group(g, &mut self.block[..n]).await;
        if r.is_err() {
            self.errors += 1;
            for i in 0..n {
                self.block[i][g] = [0; osrf_codec::GROUP];
            }
        }
        for (i, m) in out.iter_mut().enumerate().take(MAX_MIXES) {
            let route = self.routes[i];
            m.left[g] = self.pick(route.left)[g];
            m.right[g] = self.pick(route.right)[g];
            let ramp = &mut self.ramps[i];
            ramp.follow(self.gains.word(i));
            ramp.apply(&mut m.left[g], &mut m.right[g]);
            let (pl, pr) = self.mix_peaks[i].get();
            self.mix_peaks[i].set((pl.max(group_peak(&m.left[g])), pr.max(group_peak(&m.right[g]))));
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osrf_codec::GROUP;
    use osrf_link_mode::{DUAL_STEREO, QUAD_MONO, SINGLE_MONO, SINGLE_STEREO};
    use osrf_phy_api::block_on;

    /// `n` channels, channel `c` holds the constant `base + c`.
    struct Const {
        n: usize,
        base: i32,
        fail: bool,
    }
    impl ChannelSource for Const {
        type Error = ();
        fn channels(&self) -> usize {
            self.n
        }
        async fn read_channels(&mut self, out: &mut [ChannelBlock]) -> Result<(), ()> {
            assert_eq!(out.len(), self.n);
            if self.fail {
                return Err(());
            }
            for (c, ch) in out.iter_mut().enumerate() {
                *ch = [[self.base + c as i32; GROUP]; GROUPS_PER_BLOCK];
            }
            Ok(())
        }
    }
    fn value(b: &ChannelBlock) -> i32 {
        assert!(b.iter().all(|g| g.iter().all(|s| *s == b[0][0])));
        b[0][0]
    }

    #[test]
    fn tuples_concatenate_channels_in_order() {
        let mut caps = (
            Const {
                n: 2,
                base: 100,
                fail: false,
            },
            Const {
                n: 16,
                base: 200,
                fail: false,
            },
        );
        assert_eq!(caps.channels(), 18);
        let mut out = [SILENT_CHANNEL; 18];
        block_on(caps.read_channels(&mut out)).unwrap();
        assert_eq!(value(&out[0]), 100);
        assert_eq!(value(&out[1]), 101);
        assert_eq!(value(&out[2]), 200);
        assert_eq!(value(&out[17]), 215);
        caps.1.fail = true;
        assert_eq!(
            block_on(caps.read_channels(&mut out)),
            Err(CaptureFailed(1))
        );
    }

    #[test]
    fn routes_pick_channels_mono_and_silence() {
        let caps = (
            Const {
                n: 8,
                base: 0,
                fail: false,
            },
            Const {
                n: 16,
                base: 100,
                fail: false,
            },
        );
        let mut r = Router::new(caps, default_routes(&DUAL_STEREO, 24));
        assert_eq!(r.channels(), 24);
        // Mix 0: XLR 3+4; mix 1: Ultranet 7 on both ears; mix 2 silent.
        r.set_route(0, Route::stereo(2, 3)).unwrap();
        r.set_route(1, Route::mono(8 + 6)).unwrap();
        r.set_route(2, Route::SILENT).unwrap();
        assert_eq!(
            r.set_route(3, Route::stereo(0, 24)),
            Err(RouteError::NoSuchChannel)
        );
        // (mix slots: 4, or 8 with the `air-2m` layouts)
        assert_eq!(r.set_route(MAX_MIXES, Route::mono(0)), Err(RouteError::NoSuchMix));
        let mut mixes = [MixBlock::SILENCE; 3];
        block_on(r.read_mixes(&mut mixes)).unwrap();
        assert_eq!(value(&mixes[0].left), 2);
        assert_eq!(value(&mixes[0].right), 3);
        assert_eq!(value(&mixes[1].left), 106);
        assert_eq!(value(&mixes[1].right), 106);
        assert_eq!(mixes[2], MixBlock::SILENCE);
        assert_eq!(value(r.channel(23)), 115);
    }

    /// The master gain per mix: only the mix it is set on moves, it ramps, mute ends at
    /// silence, and the group-at-a-time read gives the same samples as the whole-block one.
    /// The mix meters read after the master gain: unity passes the input's level, +10 dB on a
    /// hot input clips to full scale, and a read resets the hold.
    #[test]
    fn mix_peaks_follow_the_master_gain_and_show_clipping() {
        use crate::gain::MasterGains;
        static G: MasterGains = MasterGains::new();
        let mut r = Router::new(
            Const {
                n: 3,
                base: 4_000_000,
                fail: false,
            },
            default_routes(&DUAL_STEREO, 3),
        )
        .with_gains(&G);
        G.set(1, 100, false);
        // the ramp to +10 dB takes 10 ms; read past it
        for _ in 0..40 {
            let mut out = [MixBlock::SILENCE; 2];
            block_on(r.read_mixes(&mut out)).unwrap();
        }
        let (l0, r0) = r.take_mix_peak(0).unwrap();
        assert_eq!((l0, r0), (4_000_000, 4_000_001), "unity: the input's peak");
        let (l1, r1) = r.take_mix_peak(1).unwrap();
        assert_eq!((l1, r1), (0x7F_FFFF, 0x7F_FFFF), "+10 dB on -6 dBFS clips");
        assert_eq!(r.take_mix_peak(1), Some((0, 0)), "a read resets the hold");
        assert_eq!(r.take_mix_peak(MAX_MIXES), None);
    }

    #[test]
    fn master_gain_applies_per_mix_on_both_read_paths() {
        use crate::gain::{db10_to_q28, MasterGains, RAMP_SAMPLES};
        static G_WHOLE: MasterGains = MasterGains::new();
        static G_GROUPS: MasterGains = MasterGains::new();
        let mk = |g: &'static MasterGains| {
            let mut r = Router::new(
                Const {
                    n: 3,
                    base: 1_000_000,
                    fail: false,
                },
                default_routes(&DUAL_STEREO, 3),
            )
            .with_gains(g);
            r.set_route(1, Route::stereo(2, 1)).unwrap();
            r
        };
        let (mut whole, mut groups) = (mk(&G_WHOLE), mk(&G_GROUPS));
        const RAMP: usize = RAMP_SAMPLES as usize / (GROUPS_PER_BLOCK * GROUP);
        // the last sample of mix 1's left side, per block
        let mut seen = [0i32; 4 * RAMP];
        for k in 0..4 * RAMP {
            if k == 2 {
                G_WHOLE.set(1, -60, false);
                G_GROUPS.set(1, -60, false);
            }
            if k == 2 * RAMP {
                G_WHOLE.set_mute(1, true);
                G_GROUPS.set_mute(1, true);
            }
            let (mut a, mut b) = ([MixBlock::SILENCE; 2], [MixBlock::SILENCE; 2]);
            block_on(whole.read_mixes(&mut a)).unwrap();
            for g in 0..GROUPS_PER_BLOCK {
                block_on(groups.read_mixes_group(g, &mut b)).unwrap();
            }
            assert_eq!(a, b, "block {k}");
            // mix 0 untouched
            assert_eq!(
                (value(&a[0].left), value(&a[0].right)),
                (1_000_000, 1_000_001)
            );
            seen[k] = a[1].left[GROUPS_PER_BLOCK - 1][GROUP - 1];
        }
        assert_eq!(seen[1], 1_000_002);
        let minus6 = ((1_000_002i64 * db10_to_q28(-60) as i64 + (1 << 27)) >> 28) as i32;
        assert!(seen[2] < 1_000_002 && seen[2] > minus6, "ramping");
        assert_eq!(seen[2 + RAMP], minus6, "settled at -6 dB after 10 ms");
        assert_eq!(seen[3 * RAMP], 0, "muted");
        assert!(seen.windows(2).all(|w| w[1] <= w[0]));
    }

    #[test]
    fn capture_error_gives_silence_and_counts() {
        let mut r = Router::new(
            Stereo(crate::io::Silence),
            default_routes(&SINGLE_STEREO, 2),
        );
        let mut mixes = [MixBlock::SILENCE; 1];
        block_on(r.read_mixes(&mut mixes)).unwrap();
        assert_eq!(r.errors, 0);
        let mut r = Router::new(
            Const {
                n: 2,
                base: 5,
                fail: true,
            },
            default_routes(&SINGLE_STEREO, 2),
        );
        assert_eq!(block_on(r.read_mixes(&mut mixes)), Err(()));
        assert_eq!(r.errors, 1);
        assert_eq!(mixes[0], MixBlock::SILENCE);
    }

    /// A capture on its own clock: `ratio` input blocks arrive per
    /// consumer block, whole blocks only.
    struct Clocked {
        ratio: f64,
        due: f64,
        delivered: u64,
        n: u64,
    }
    impl Clocked {
        fn tick(&mut self) {
            self.due += self.ratio;
        }
        fn block(&mut self, out: &mut [ChannelBlock]) {
            for g in 0..GROUPS_PER_BLOCK {
                for i in 0..GROUP {
                    out[0][g][i] = (self.n * GROUP as u64 * GROUPS_PER_BLOCK as u64
                        + (g * GROUP + i) as u64) as i32;
                }
            }
            self.n += 1;
            self.delivered += 1;
        }
    }
    impl ChannelSource for Clocked {
        type Error = ();
        fn channels(&self) -> usize {
            1
        }
        async fn read_channels(&mut self, out: &mut [ChannelBlock]) -> Result<(), ()> {
            // Waiting for the source: it delivers when its clock says so.
            self.due = self.due.max(self.delivered as f64 + 1.0);
            self.block(out);
            Ok(())
        }
    }
    impl PolledSource for Clocked {
        fn try_read_channels(&mut self, out: &mut [ChannelBlock]) -> Result<bool, ()> {
            if (self.delivered as f64) < self.due {
                self.block(out);
                Ok(true)
            } else {
                Ok(false)
            }
        }
    }

    #[test]
    fn matched_source_follows_the_consumer_clock() {
        for ratio in [1.0, 1.0002, 0.9998] {
            let mut m: Matched<Clocked, 1> = Matched::new(Clocked {
                ratio,
                due: 2.0,
                delivered: 0,
                n: 0,
            });
            let mut out = [SILENT_CHANNEL; 1];
            let mut last = None;
            for b in 0..60_000u64 {
                m.source().tick();
                block_on(m.read_channels(&mut out)).unwrap();
                // Monotonic sample counter through the interpolator.
                let first = out[0][0][0];
                if let Some(l) = last {
                    if b > 100 {
                        assert!(first > l, "ratio {ratio}: not monotonic at {b}");
                    }
                }
                last = Some(first);
            }
            let st = m.matcher().stats;
            assert_eq!(st.starved, 0, "ratio {ratio}");
            assert_eq!(st.overflowed, 0, "ratio {ratio}");
            let want = ((ratio - 1.0) * 1e6) as i32;
            assert!(
                (m.matcher().ratio_ppm() - want).abs() < 60,
                "ratio {ratio}: {} ppm",
                m.matcher().ratio_ppm()
            );
        }
    }

    #[test]
    fn default_routes_walk_and_wrap() {
        // The bench board: one stereo input feeds every mix.
        let d = default_routes(&DUAL_STEREO, 2);
        assert_eq!(d[0], Route::stereo(0, 1));
        assert_eq!(d[1], Route::stereo(0, 1));
        assert_eq!(d[2], Route::SILENT);
        // A four-input board: two pairs, or one channel per mono mix.
        let d = default_routes(&DUAL_STEREO, 4);
        assert_eq!((d[0], d[1]), (Route::stereo(0, 1), Route::stereo(2, 3)));
        let d = default_routes(&QUAD_MONO, 4);
        assert_eq!(
            &d[..4],
            &[
                Route::mono(0),
                Route::mono(1),
                Route::mono(2),
                Route::mono(3)
            ]
        );
        // Four mono mixes on a stereo input alternate sides.
        let d = default_routes(&QUAD_MONO, 2);
        assert_eq!(
            &d[..4],
            &[
                Route::mono(0),
                Route::mono(1),
                Route::mono(0),
                Route::mono(1)
            ]
        );
        // A mono input feeds a stereo mix on both ears.
        assert_eq!(default_routes(&SINGLE_STEREO, 1)[0], Route::mono(0));
        assert_eq!(default_routes(&SINGLE_MONO, 0)[0], Route::SILENT);
        assert!(Route::stereo(0, 1).fits(2));
        assert!(!Route::stereo(0, 2).fits(2));
        assert!(Route::SILENT.fits(0));
    }
}
