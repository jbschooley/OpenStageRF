// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded SPSC ownership transfer, uncached on the M7; on the rack M4 (its LMEM cache on) each
//! read of the other side's index, lengths and bytes is preceded by an invalidate of their lines
//! (`crate::invalidate`). Each ring has exactly one producer and one consumer. Full queues
//! return immediately; never overwrite unread data.
use core::{
    cell::UnsafeCell,
    sync::atomic::{
        AtomicU32,
        Ordering::{Acquire, Relaxed, Release},
    },
};
pub const VERSION: u32 = 0x4354_0007;
pub const BYTES: usize = 1024;
#[repr(C)]
pub struct Ring<const N: usize> {
    head: AtomicU32,
    tail: AtomicU32,
    lengths: [AtomicU32; N],
    bytes: UnsafeCell<[[u8; BYTES]; N]>,
}
unsafe impl<const N: usize> Sync for Ring<N> {}
impl<const N: usize> Ring<N> {
    pub const fn new() -> Self {
        assert!(N.is_power_of_two());
        Self {
            head: AtomicU32::new(0),
            tail: AtomicU32::new(0),
            lengths: [const { AtomicU32::new(0) }; N],
            bytes: UnsafeCell::new([[0; BYTES]; N]),
        }
    }
    /// Single producer only. Data becomes the consumer's property at the release store.
    pub unsafe fn push(&self, bytes: &[u8]) -> bool {
        if bytes.len() > BYTES {
            return false;
        }
        let head = self.head.load(Relaxed);
        crate::invalidate_of(&self.tail);
        let tail = self.tail.load(Acquire);
        if head.wrapping_sub(tail) >= N as u32 {
            return false;
        }
        let i = head as usize % N;
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                self.bytes.get().cast::<u8>().add(i * BYTES),
                bytes.len(),
            );
        }
        self.lengths[i].store(bytes.len() as u32, Relaxed);
        self.head.store(head.wrapping_add(1), Release);
        true
    }
    /// Single consumer only. The producer may reuse a slot only after the copy ends.
    pub unsafe fn pop(&self, out: &mut [u8; BYTES]) -> Option<usize> {
        let tail = self.tail.load(Relaxed);
        // the producer's index first; the slot's length and bytes only after it moved (their
        // lines may hold what the slot carried last time round)
        crate::invalidate_of(&self.head);
        if tail == self.head.load(Acquire) {
            return None;
        }
        let i = tail as usize % N;
        crate::invalidate_of(&self.lengths[i]);
        let n = self.lengths[i].load(Relaxed) as usize;
        if n > BYTES {
            return None;
        }
        crate::invalidate(self.bytes.get() as usize + i * BYTES, n);
        unsafe {
            core::ptr::copy_nonoverlapping(
                self.bytes.get().cast::<u8>().add(i * BYTES),
                out.as_mut_ptr(),
                n,
            );
        }
        self.tail.store(tail.wrapping_add(1), Release);
        Some(n)
    }
}
#[repr(C)]
pub struct Control {
    pub version: AtomicU32,
    pub ready: AtomicU32,
    pub beat: AtomicU32,
    pub connected: AtomicU32,
    pub configs: AtomicU32,
    pub meters: AtomicU32,
    pub errors: AtomicU32,
    /// M4: ADC 1 (LPI2C4, DOUT J801-2: inputs 0/1): 0 not yet, then one of [`adc`].
    pub adc1: AtomicU32,
    /// M4: ADC 2 (LPI2C1 with the panel, DOUT J801-3: inputs 2/3): 0 not yet, then one of [`adc`].
    pub adc2: AtomicU32,
    pub command_rejects: AtomicU32,
    /// M4: the ADC health check's set-ups after boot (a late, reset or silent ADC set up
    /// again), ADC 1's in the low half, ADC 2's in the high half.
    pub adc_reinits: AtomicU32,
    /// M4: the health check's gates of a running ADC (flag RUNNING -> NOT_RUNNING), ADC 1's in
    /// the low half, ADC 2's in the high half.
    pub adc_gates: AtomicU32,
    /// M4 -> M7: the health check's events for the rack's event log.
    pub adc_log: AdcLog,
    pub states: Ring<2>,
    pub commands: Ring<4>,
}
/// [`Control::adc1`] and [`Control::adc2`] values once the M4 has looked.
pub mod adc {
    /// Configured and running: its channels are live.
    pub const RUNNING: u32 = 1;
    /// It took the set-up but did not report running within the M4's wait.
    pub const NOT_RUNNING: u32 = 2;
    /// Its address was not acknowledged: no ADC there (or no pull-ups on its bus).
    pub const NO_ACK: u32 = 3;
    /// Another bus error (a line held low, a transaction past its deadline).
    pub const BUS_ERROR: u32 = 4;
}
/// [`AdcLog`]'s slots.
pub const ADC_EVENTS: usize = 16;
/// One ADC health event: GPT1 us, `kind | adc << 8 | flag before << 16 | flag after << 24`, the
/// status snapshot, the detail (rack M4 `adc_health`, M7 `rack_log`).
pub type AdcEvent = [u32; 4];
/// [`AdcEvent`] kinds.  The status snapshot: DEVICE_STATUS (0x72) | DIV_STATUS (0x74) << 8 |
/// CLK_STATUS (0x75) << 16, bit 24 + k set where register k read (0: none read).
pub mod adc_ev {
    /// A look found written registers off or the chip silent (the first, before the confirming
    /// look).  Detail: registers off | silent << 8 | the off registers' `writes()` mask << 16.
    pub const REGS_OFF: u32 = 1;
    /// A look found a flagged-running ADC not running (the first).  Detail 0.
    pub const STOPPED: u32 = 2;
    /// Flagged NOT_RUNNING from RUNNING: inputs gated.  Detail 0: a confirmed stop, 1: before a
    /// set-up.
    pub const GATE: u32 = 3;
    /// Flagged RUNNING again: inputs ungated.  Detail 0.
    pub const CLEAR: u32 = 4;
    /// A set-up after boot; flag after = its outcome.  Detail: the back-off it used (ms).
    pub const SETUP: u32 = 5;
    /// The bus recovered before a set-up.  Detail: scl_low | sda_low << 1 | released << 2 |
    /// pulses << 8.
    pub const RECOVER: u32 = 6;
}
/// M4 -> M7 ADC health events: one producer (the M4's health check), one consumer (the M7's
/// event log); a full ring drops the new event and counts it, never overwrites.
#[repr(C)]
pub struct AdcLog {
    head: AtomicU32,
    tail: AtomicU32,
    /// M4: events dropped on a full ring.
    pub dropped: AtomicU32,
    ev: [[AtomicU32; 4]; ADC_EVENTS],
}
impl AdcLog {
    pub const fn new() -> Self {
        Self {
            head: AtomicU32::new(0),
            tail: AtomicU32::new(0),
            dropped: AtomicU32::new(0),
            ev: [const { [const { AtomicU32::new(0) }; 4] }; ADC_EVENTS],
        }
    }
    /// The producer only.  Inlined into the caller (the rack M4's code TCM is full; its caller
    /// runs from OCRAM).
    #[inline(always)]
    pub fn push(&self, ev: AdcEvent) -> bool {
        let head = self.head.load(Relaxed);
        crate::invalidate_of(&self.tail);
        if head.wrapping_sub(self.tail.load(Acquire)) >= ADC_EVENTS as u32 {
            self.dropped.store(self.dropped.load(Relaxed).wrapping_add(1), Relaxed);
            return false;
        }
        for (d, w) in self.ev[head as usize % ADC_EVENTS].iter().zip(ev) {
            d.store(w, Relaxed);
        }
        self.head.store(head.wrapping_add(1), Release);
        true
    }
    /// The consumer only.
    pub fn pop(&self) -> Option<AdcEvent> {
        let tail = self.tail.load(Relaxed);
        crate::invalidate_of(&self.head);
        if tail == self.head.load(Acquire) {
            return None;
        }
        let slot = &self.ev[tail as usize % ADC_EVENTS];
        crate::invalidate_of(slot);
        let ev = core::array::from_fn(|i| slot[i].load(Relaxed));
        self.tail.store(tail.wrapping_add(1), Release);
        Some(ev)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adc_log_drops_when_full_and_keeps_order() {
        let l = AdcLog::new();
        for i in 0..ADC_EVENTS as u32 {
            assert!(l.push([i, 0, 0, 0]));
        }
        assert!(!l.push([99, 0, 0, 0]));
        assert_eq!(l.dropped.load(Relaxed), 1);
        assert_eq!(l.pop(), Some([0, 0, 0, 0]));
        assert!(l.push([16, 1, 2, 3]));
        for i in 1..=ADC_EVENTS as u32 {
            assert_eq!(l.pop().unwrap()[0], i);
        }
        assert_eq!(l.pop(), None);
    }
    #[test]
    fn full_queue_never_overwrites_and_pop_releases_ownership() {
        unsafe {
            let ring = Ring::<2>::new();
            let mut out = [0; BYTES];
            assert!(ring.push(b"first"));
            assert!(ring.push(b"second"));
            assert!(!ring.push(b"third"));
            assert_eq!(ring.pop(&mut out), Some(5));
            assert_eq!(&out[..5], b"first");
            assert!(ring.push(b"third"));
            assert_eq!(ring.pop(&mut out), Some(6));
            assert_eq!(&out[..6], b"second");
            assert_eq!(ring.pop(&mut out), Some(5));
            assert_eq!(&out[..5], b"third");
            assert_eq!(ring.pop(&mut out), None);
        }
    }
    #[test]
    fn rejects_oversize_and_handles_counter_wrap() {
        unsafe {
            let ring = Ring::<2>::new();
            ring.head.store(u32::MAX, Relaxed);
            ring.tail.store(u32::MAX, Relaxed);
            assert!(!ring.push(&[0; BYTES + 1]));
            assert!(ring.push(b"wrap"));
            let mut out = [0; BYTES];
            assert_eq!(ring.pop(&mut out), Some(4));
            assert_eq!(&out[..4], b"wrap");
            assert_eq!(ring.pop(&mut out), None);
        }
    }
    #[test]
    fn pop_invalidates_the_index_before_the_slot() {
        extern crate std;
        use std::{cell::RefCell, vec::Vec};
        std::thread_local!(static SEEN: RefCell<Option<Vec<(usize, usize)>>> = const { RefCell::new(None) });
        fn record(addr: usize, len: usize) {
            SEEN.with(|s| {
                if let Some(v) = s.borrow_mut().as_mut() {
                    v.push((addr, len));
                }
            });
        }
        // the hook is process-wide; only this thread records (the other tests' calls fall through)
        crate::set_invalidate(record);
        unsafe {
            let ring = Ring::<2>::new();
            let mut out = [0; BYTES];
            assert!(ring.push(b"one"));
            assert_eq!(ring.pop(&mut out), Some(3));
            assert!(ring.push(b"seven"));
            SEEN.with(|s| *s.borrow_mut() = Some(Vec::new()));
            assert_eq!(ring.pop(&mut out), Some(5));
            let seen = SEEN.with(|s| s.borrow_mut().take().unwrap());
            let at = |r: &AtomicU32| r as *const AtomicU32 as usize;
            let slot = ring.bytes.get() as usize + BYTES;
            assert_eq!(seen, [(at(&ring.head), 4), (at(&ring.lengths[1]), 4), (slot, 5)]);
            // the producer side: the consumer's index before the free-slot check
            SEEN.with(|s| *s.borrow_mut() = Some(Vec::new()));
            assert!(ring.push(b"x"));
            let seen = SEEN.with(|s| s.borrow_mut().take().unwrap());
            assert_eq!(seen, [(at(&ring.tail), 4)]);
        }
    }
    #[test]
    fn threaded_transfer_preserves_payloads() {
        unsafe {
            extern crate std;
            let ring = std::sync::Arc::new(Ring::<4>::new());
            let writer = ring.clone();
            let t = std::thread::spawn(move || {
                for n in 0u32..10000 {
                    while !writer.push(&n.to_le_bytes()) {
                        std::thread::yield_now();
                    }
                }
            });
            let mut out = [0; BYTES];
            for n in 0u32..10000 {
                while ring.pop(&mut out).is_none() {
                    std::thread::yield_now();
                }
                assert_eq!(u32::from_le_bytes(out[..4].try_into().unwrap()), n);
            }
            t.join().unwrap();
        }
    }
}
