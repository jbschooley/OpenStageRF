// SPDX-License-Identifier: AGPL-3.0-or-later
//! Host tests on a RAM flash: what is saved loads back, through sequential-storage.

use super::*;
use core::future::Future;
use core::pin::pin;
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
use embedded_storage_async::nor_flash::{
    ErrorType, MultiwriteNorFlash, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash,
};
use osrf_chanplan_tables::Selection;

// defmt needs a logger to link; the tests do not read the log.
#[defmt::global_logger]
struct NoLog;
unsafe impl defmt::Logger for NoLog {
    fn acquire() {}
    unsafe fn flush() {}
    unsafe fn release() {}
    unsafe fn write(_: &[u8]) {}
}
defmt::timestamp!("{=u32}", 0);

const PAGE: usize = 4096;
const PAGES: usize = 2;

/// NOR flash in RAM: erase sets 0xFF, writes may only clear bits (what MultiwriteNorFlash
/// promises).
struct RamFlash([u8; PAGE * PAGES]);

#[derive(Debug)]
struct Oops;
impl NorFlashError for Oops {
    fn kind(&self) -> NorFlashErrorKind {
        NorFlashErrorKind::Other
    }
}
impl ErrorType for RamFlash {
    type Error = Oops;
}
impl ReadNorFlash for RamFlash {
    const READ_SIZE: usize = 1;
    async fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Oops> {
        let o = offset as usize;
        bytes.copy_from_slice(self.0.get(o..o + bytes.len()).ok_or(Oops)?);
        Ok(())
    }
    fn capacity(&self) -> usize {
        self.0.len()
    }
}
impl NorFlash for RamFlash {
    const WRITE_SIZE: usize = 4;
    const ERASE_SIZE: usize = PAGE;
    async fn erase(&mut self, from: u32, to: u32) -> Result<(), Oops> {
        self.0
            .get_mut(from as usize..to as usize)
            .ok_or(Oops)?
            .fill(0xFF);
        Ok(())
    }
    async fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Oops> {
        let o = offset as usize;
        for (d, s) in self
            .0
            .get_mut(o..o + bytes.len())
            .ok_or(Oops)?
            .iter_mut()
            .zip(bytes)
        {
            *d &= *s;
        }
        Ok(())
    }
}
impl MultiwriteNorFlash for RamFlash {}

/// The RAM flash never pends, so one poll finishes every future here.
fn run<T>(f: impl Future<Output = T>) -> T {
    fn noop(_: *const ()) {}
    fn clone(p: *const ()) -> RawWaker {
        RawWaker::new(p, &VTABLE)
    }
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
    let waker = unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VTABLE)) };
    let mut cx = Context::from_waker(&waker);
    let mut f = pin!(f);
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

fn fresh() -> RamFlash {
    RamFlash([0xFF; PAGE * PAGES])
}
const RANGE: Range<u32> = 0..(PAGE * PAGES) as u32;

#[test]
fn a_channel_pick_survives_a_reboot_per_radio() {
    let mut f = fresh();
    assert_eq!(run(load_chan_pick(&mut f, RANGE, 0)), None);
    let a = Selection::by_name("us_part15", "si4463_dual_gapless", "G4", 1).unwrap();
    let b = Selection::by_name("us_part15", "si4463_dual_gapless", "G2", 2).unwrap();
    run(save_chan_pick(&mut f, RANGE, 0, Some(a)));
    run(save_chan_pick(&mut f, RANGE, 1, Some(b)));
    assert_eq!(run(load_chan_pick(&mut f, RANGE, 0)), Some(a));
    assert_eq!(run(load_chan_pick(&mut f, RANGE, 1)), Some(b));
    // A new pick replaces the old; none clears it.
    run(save_chan_pick(&mut f, RANGE, 0, Some(b)));
    assert_eq!(run(load_chan_pick(&mut f, RANGE, 0)), Some(b));
    run(save_chan_pick(&mut f, RANGE, 0, None));
    assert_eq!(run(load_chan_pick(&mut f, RANGE, 0)), None);
    assert_eq!(run(load_chan_pick(&mut f, RANGE, 1)), Some(b));
}

#[test]
fn a_stored_pick_the_tables_lost_loads_as_none() {
    let mut f = fresh();
    let a = Selection::by_name("us_part15", "si4463_dual_gapless", "G1", 0).unwrap();
    let [key, khz] = a.to_words();
    // As if a regenerated table moved G1's first channel by 25 kHz.
    run(save_u32(&mut f, RANGE, KEY_CHAN_PICK, key, "t"));
    run(save_u32(&mut f, RANGE, KEY_CHAN_PICK + 1, khz + 25, "t"));
    assert_eq!(run(load_chan_pick(&mut f, RANGE, 0)), None);
}

#[test]
fn chan_pick_keys_do_not_collide_with_the_others() {
    let others = [
        KEY_CHANNEL,
        KEY_BAND_PLAN,
        KEY_TX_POWER,
        KEY_ACTIVE_KEY_FP,
        KEY_SOFT_OFF_INTENT,
        KEY_MIX,
        KEY_LISTEN,
        KEY_VOLUME,
        KEY_LINK_MODE,
        KEY_ROUTES_A,
        KEY_ROUTES_B,
        KEY_MIX_REF,
    ];
    for k in KEY_CHAN_PICK..KEY_CHAN_PICK + 2 * CHAN_PICK_RADIOS {
        assert!(!others.contains(&k), "{k}");
    }
}
