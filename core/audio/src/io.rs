// SPDX-License-Identifier: AGPL-3.0-or-later
//! Audio in and out, one block at a time.
//!
//! A port implements these over its I2S/TDM peripheral's DMA double
//! buffers; the runtime never sees samples at any other granularity than
//! a [`MixBlock`] (16 samples per channel, 333 µs).  A mono source fills
//! `left`; a mono sink reads `left`.

use crate::MixBlock;

/// Where blocks come from (an ADC, a file on the host, a test tone).
pub trait AudioSource {
    type Error: core::fmt::Debug;
    /// Fill `out` with the next block.  Blocks until the samples exist.
    async fn read_block(&mut self, out: &mut MixBlock) -> Result<(), Self::Error>;
    /// Group `g` of the next block into `out` (D49 S3: a rack encodes and sends each group as
    /// soon as its samples exist), called for groups 0, 1, 2, 3 in turn with the same `out`.
    /// Waits only for that group's samples where the source can; by default the whole block
    /// is read at group 0.
    async fn read_group(&mut self, g: usize, out: &mut MixBlock) -> Result<(), Self::Error> {
        if g == 0 {
            self.read_block(out).await
        } else {
            Ok(())
        }
    }
}

/// Where blocks go (a DAC, a file, a null sink).  The sink sets the pace:
/// `write_block` returns when there is room for the next block, which is
/// what clocks the receive side.
pub trait AudioSink {
    type Error: core::fmt::Debug;
    async fn write_block(&mut self, block: &MixBlock) -> Result<(), Self::Error>;
    /// Wait until the next `write_block` would not wait (a sink with room to
    /// spare answers at once).  An arrival-driven pack races this against the
    /// radio.
    async fn ready(&mut self) {}
    /// Write a block of which only groups `0..ready` are decoded yet (D49 streaming); the
    /// others follow with [`AudioSink::write_groups`] before they play.  A sink that cannot
    /// take a block in parts writes it whole (the missing groups as they are).
    async fn write_block_part(&mut self, block: &MixBlock, _ready: usize) -> Result<(), Self::Error> {
        self.write_block(block).await
    }
    /// Groups `from..to` of the block last written with `write_block_part`; whether they
    /// were in before the output reached them.
    fn write_groups(&mut self, _block: &MixBlock, _from: usize, _to: usize) -> bool {
        false
    }
}

/// What the rack's transmit pump reads: one block per mix, all at once,
/// already routed from whatever inputs the box has ([`crate::input`]).
pub trait MixFeed {
    type Error: core::fmt::Debug;
    /// Fill `out[i]` with mix `i`'s next block.  On an error the feed has
    /// still written something playable (silence) into every entry.
    async fn read_mixes(&mut self, out: &mut [MixBlock]) -> Result<(), Self::Error>;
    /// Group `g` of every mix's next block into `out` (see [`AudioSource::read_group`]),
    /// for groups 0..4 in turn with the same `out`; by default the whole block at group 0.
    async fn read_mixes_group(&mut self, g: usize, out: &mut [MixBlock]) -> Result<(), Self::Error> {
        if g == 0 {
            self.read_mixes(out).await
        } else {
            Ok(())
        }
    }
    /// Input channels behind this feed (0 when it has no notion of them).
    fn input_channels(&self) -> usize {
        0
    }
    /// Which input channels feed mix `mix`, if the feed routes.
    fn route(&self, _mix: usize) -> Option<crate::input::Route> {
        None
    }
    /// The capture's number for the block last read, when the feed sits
    /// on a counting capture (see `ChannelSource::sequence`).
    fn sequence(&self) -> Option<u32> {
        None
    }
    /// Change mix `mix`'s source (the rack UI's picker).
    fn set_route(
        &mut self,
        _mix: usize,
        _route: crate::input::Route,
    ) -> Result<(), crate::input::RouteError> {
        Err(crate::input::RouteError::NoSuchMix)
    }
    /// Atomically replace the active position routes for a layout transaction. A feed
    /// must explicitly implement this; no default sequence of partially applied writes.
    fn supports_route_batch(&self) -> bool { false }
    fn set_routes(&mut self, _routes: &[crate::input::Route]) -> Result<(), crate::input::RouteError> {
        Err(crate::input::RouteError::NoSuchMix)
    }
    /// Peak magnitude of input channel `ch` in its last block (24-bit
    /// full scale), for level meters; 0 when unknown.
    fn input_peak(&self, _ch: usize) -> i32 {
        0
    }
    /// Mix `mix`'s (left, right) peak magnitude after its master gain (24-bit full scale, a
    /// clipped sample reads full scale), held since the last call and reset by it: what the
    /// encoder was given, for mix level meters.  `None` when the feed does not measure mixes.
    fn take_mix_peak(&self, _mix: usize) -> Option<(u32, u32)> {
        None
    }
}

/// A source of silence (a mix with nothing plugged in; tests).
pub struct Silence;

impl AudioSource for Silence {
    type Error = core::convert::Infallible;
    async fn read_block(&mut self, out: &mut MixBlock) -> Result<(), Self::Error> {
        *out = MixBlock::SILENCE;
        Ok(())
    }
}
