// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reply pacing for the RP I2C target's 16-byte FIFO.
//! embassy-rp's responder advances to the next buffer chunk on each poll, even
//! when an early wake occurs before the preceding chunk drains. Pass one FIFO
//! at a time and wait for NeedMoreBytes before giving it another chunk.
pub const FIFO_BYTES: usize = 16;

pub trait Responder {
    type Error;
    /// True only after the controller has drained this chunk and requested more.
    async fn chunk(&mut self, bytes: &[u8]) -> Result<bool, Self::Error>;
    async fn fill(&mut self, byte: u8) -> Result<(), Self::Error>;
}

pub async fn serve<B: Responder>(bus: &mut B, bytes: &[u8]) -> Result<(), B::Error> {
    for chunk in bytes.chunks(FIFO_BYTES) {
        if !bus.chunk(chunk).await? {
            return Ok(());
        }
    }
    bus.fill(0).await
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{
        boxed::Box,
        task::{Context, Poll, Waker},
        vec::Vec,
    };
    struct Reader {
        remaining: usize,
        received: Vec<u8>,
        fail: bool,
        fills: usize,
    }
    impl Responder for Reader {
        type Error = ();
        async fn chunk(&mut self, bytes: &[u8]) -> Result<bool, ()> {
            assert!(
                bytes.len() <= FIFO_BYTES,
                "a second FIFO chunk must not share a responder future"
            );
            if self.fail {
                return Err(());
            }
            // Re-poll the future repeatedly before making space, as an unrelated or
            // already-pending wake can do. No next chunk may be submitted meanwhile.
            let mut polls = 0;
            core::future::poll_fn(|cx| {
                polls += 1;
                if polls < 4 {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            })
            .await;
            let n = self.remaining.min(bytes.len());
            self.received.extend_from_slice(&bytes[..n]);
            self.remaining -= n;
            Ok(self.remaining != 0)
        }
        async fn fill(&mut self, byte: u8) -> Result<(), ()> {
            self.fills += 1;
            self.received
                .extend(core::iter::repeat_n(byte, self.remaining));
            self.remaining = 0;
            Ok(())
        }
    }
    fn run<F: core::future::Future>(f: F) -> F::Output {
        let mut f = Box::pin(f);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }
    #[test]
    fn early_polls_preserve_short_long_and_partially_read_frames() {
        let bytes: Vec<u8> = (1..=32).collect();
        for frame_len in [4, 16, 24, 32] {
            for requested in [1, 4, 16, 23, 24, 25, 32, 40] {
                let mut r = Reader {
                    remaining: requested,
                    received: Vec::new(),
                    fail: false,
                    fills: 0,
                };
                run(serve(&mut r, &bytes[..frame_len])).unwrap();
                let n = requested.min(frame_len);
                assert_eq!(&r.received[..n], &bytes[..n]);
                assert!(r.received[n..].iter().all(|b| *b == 0));
                assert_eq!(r.received.len(), requested);
                assert_eq!(r.fills, usize::from(requested > frame_len));
            }
        }
    }
    #[test]
    fn response_error_does_not_queue_a_tail_or_fill() {
        let mut r = Reader {
            remaining: 32,
            received: Vec::new(),
            fail: true,
            fills: 0,
        };
        assert_eq!(run(serve(&mut r, &[1; 24])), Err(()));
        assert!(r.received.is_empty());
        assert_eq!(r.fills, 0);
    }
}
