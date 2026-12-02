// SPDX-License-Identifier: AGPL-3.0-or-later
//! Several blocks per PHY frame, for packet radios (`pipeline = frame`).
//!
//! A stream PHY carries one block per slot and recovers the block period
//! itself (its in-band header; `RxMeta::period`), so the frame is the
//! bare block.  A packet PHY carries what fits: the frame is a 4-byte
//! little-endian period of its first block followed by `n` blocks of the
//! plan's fixed size, so the receiver recovers every block's period from
//! the header and its position.

use crate::MAX_BLOCK_BYTES;

pub const HEADER_BYTES: usize = 4;

#[derive(Clone, Copy, Debug)]
pub struct FrameLayout {
    pub block_bytes: usize,
    pub blocks_per_frame: usize,
    /// The frame starts with the first block's period.  Off for stream
    /// PHYs, whose `RxMeta::period` carries it.
    pub period_header: bool,
}

impl FrameLayout {
    /// As many whole blocks as fit the PHY's frame, with the period header.
    pub const fn fit(block_bytes: usize, max_frame_bytes: usize) -> FrameLayout {
        let mut n = if max_frame_bytes > HEADER_BYTES {
            (max_frame_bytes - HEADER_BYTES) / block_bytes
        } else {
            0
        };
        // The frame builder's buffer holds MAX_BLOCKS; a low-rate codec's
        // small block can otherwise fit more per PHY frame than that (a
        // 7-byte sb96m block fits 35 in a 255-byte frame, > 32), which
        // tripped the FrameBuilder assertion.  Cap at the buffer size.
        if n > FrameBuilder::MAX_BLOCKS {
            n = FrameBuilder::MAX_BLOCKS;
        }
        FrameLayout {
            block_bytes,
            blocks_per_frame: n,
            period_header: true,
        }
    }
    /// Exactly `n` blocks per frame with the period header (must fit the PHY).
    pub const fn with_blocks(block_bytes: usize, n: usize) -> FrameLayout {
        FrameLayout {
            block_bytes,
            blocks_per_frame: n,
            period_header: true,
        }
    }
    /// One bare block per frame: for PHYs that carry the period themselves.
    pub const fn bare(block_bytes: usize) -> FrameLayout {
        FrameLayout {
            block_bytes,
            blocks_per_frame: 1,
            period_header: false,
        }
    }
    pub const fn header_bytes(&self) -> usize {
        if self.period_header {
            HEADER_BYTES
        } else {
            0
        }
    }
    pub const fn frame_bytes(&self) -> usize {
        self.header_bytes() + self.block_bytes * self.blocks_per_frame
    }
}

/// Accumulates blocks into a frame.
pub struct FrameBuilder {
    layout: FrameLayout,
    buf: [u8; HEADER_BYTES + MAX_BLOCK_BYTES * 32],
    count: usize,
}

impl FrameBuilder {
    pub const MAX_BLOCKS: usize = 32;

    pub fn new(layout: FrameLayout) -> Self {
        assert!(
            layout.blocks_per_frame >= 1
                && layout.blocks_per_frame <= Self::MAX_BLOCKS
                && layout.block_bytes <= MAX_BLOCK_BYTES
        );
        FrameBuilder {
            layout,
            buf: [0; HEADER_BYTES + MAX_BLOCK_BYTES * 32],
            count: 0,
        }
    }
    pub fn layout(&self) -> FrameLayout {
        self.layout
    }
    /// Add the block for `period`.  The first block's period becomes the
    /// frame's; the rest must follow consecutively.  Returns the finished
    /// frame when it is full.
    pub fn push(&mut self, period: u32, block: &[u8]) -> Option<&[u8]> {
        debug_assert!(block.len() >= self.layout.block_bytes);
        let h = self.layout.header_bytes();
        if h > 0 {
            if self.count == 0 {
                self.buf[..HEADER_BYTES].copy_from_slice(&period.to_le_bytes());
            } else {
                debug_assert_eq!(period, self.first_period().wrapping_add(self.count as u32));
            }
        }
        let o = h + self.count * self.layout.block_bytes;
        self.buf[o..o + self.layout.block_bytes].copy_from_slice(&block[..self.layout.block_bytes]);
        self.count += 1;
        if self.count == self.layout.blocks_per_frame {
            self.count = 0;
            Some(&self.buf[..self.layout.frame_bytes()])
        } else {
            None
        }
    }
    /// Blocks in the frame being built.
    pub fn count(&self) -> usize {
        self.count
    }
    pub fn blocks_per_frame(&self) -> usize {
        self.layout.blocks_per_frame
    }
    fn first_period(&self) -> u32 {
        u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]])
    }
}

/// Split a received frame into `(period, block)` pairs.  `meta_period`
/// is the PHY's own period for the frame, used when the layout has no
/// period header.
pub fn blocks<'a>(
    layout: &'a FrameLayout,
    frame: &'a [u8],
    meta_period: u32,
) -> impl Iterator<Item = (u32, &'a [u8])> + 'a {
    let h = layout.header_bytes();
    // A bare frame is one block, however long: the receiver, not the
    // layout it was built with, decides what the bytes mean (a rack on a
    // bigger plan must still be recognised, `ControlEvent::PlanChanged`).
    let bb = if layout.period_header {
        layout.block_bytes
    } else {
        frame.len().max(1)
    };
    let n = if frame.len() >= h {
        (frame.len() - h) / bb
    } else {
        0
    };
    let first = if n > 0 && h > 0 {
        u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]])
    } else {
        meta_period
    };
    (0..n.min(layout.blocks_per_frame)).map(move |i| {
        (
            first.wrapping_add(i as u32),
            &frame[h + i * bb..h + (i + 1) * bb],
        )
    })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    #[test]
    fn bare_layout_carries_no_header() {
        let l = FrameLayout::bare(38);
        assert_eq!(l.frame_bytes(), 38);
        let mut fb = FrameBuilder::new(l);
        let block = [7u8; 38];
        let frame = fb.push(123_456, &block).unwrap().to_vec();
        assert_eq!(frame, block);
        let got: Vec<(u32, u8)> = blocks(&l, &frame, 123_456)
            .map(|(p, b)| (p, b[0]))
            .collect();
        assert_eq!(got, std::vec![(123_456, 7)]);
    }

    #[test]
    fn round_trip_and_fit() {
        let l = FrameLayout::fit(11, 255);
        assert_eq!(l.blocks_per_frame, 22);
        assert_eq!(FrameLayout::fit(38, 64).blocks_per_frame, 1);
        assert_eq!(FrameLayout::fit(38, 40).blocks_per_frame, 0);
        let l = FrameLayout::with_blocks(11, 12);
        assert_eq!(l.frame_bytes(), 136);
        let mut fb = FrameBuilder::new(l);
        let mut frame = None;
        for p in 100..112u32 {
            let block = [p as u8; 11];
            let r = fb.push(p, &block).map(|f| f.to_vec());
            if r.is_some() {
                frame = r;
            }
        }
        let frame = frame.expect("frame after 12 blocks");
        let got: Vec<(u32, u8)> = blocks(&l, &frame, 0).map(|(p, b)| (p, b[0])).collect();
        assert_eq!(got.len(), 12);
        assert_eq!(got[0], (100, 100));
        assert_eq!(got[11], (111, 111));
        // A truncated frame yields only whole blocks.
        assert_eq!(
            blocks(&l, &frame[..HEADER_BYTES + 11 * 3 + 5], 0).count(),
            3
        );
    }
}
