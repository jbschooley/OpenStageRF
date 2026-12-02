use super::*;
use core::future::Future;
extern crate std;
use std::{
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    vec,
    vec::Vec,
};
#[derive(Clone)]
struct Ram {
    bytes: Vec<u8>,
    cut: Option<(usize, usize)>,
    operations: usize,
}
impl Ram {
    fn new() -> Self {
        Self {
            bytes: vec![255; 2 * BANK_BYTES as usize],
            cut: None,
            operations: 0,
        }
    }
}
impl Flash for Ram {
    type Error = ();
    async fn read(&mut self, at: u32, out: &mut [u8]) -> Result<(), ()> {
        out.copy_from_slice(
            &self.bytes[(at - REGION) as usize..(at - REGION) as usize + out.len()],
        );
        Ok(())
    }
    async fn erase(&mut self, at: u32) -> Result<(), ()> {
        let start = (at - REGION) as usize;
        self.operations += 1;
        let n = if self.cut.is_some_and(|(op, _)| op == self.operations) {
            self.cut.unwrap().1.min(SECTOR as usize)
        } else {
            SECTOR as usize
        };
        self.bytes[start..start + n].fill(255);
        if n < SECTOR as usize {
            Err(())
        } else {
            Ok(())
        }
    }
    async fn program(&mut self, at: u32, page: &[u8; PAGE]) -> Result<(), ()> {
        let start = (at - REGION) as usize;
        self.operations += 1;
        let n = if self.cut.is_some_and(|(op, _)| op == self.operations) {
            self.cut.unwrap().1.min(PAGE)
        } else {
            PAGE
        };
        for i in 0..n {
            assert_eq!(self.bytes[start + i] & page[i], page[i]);
            self.bytes[start + i] &= page[i];
        }
        if n < PAGE {
            Err(())
        } else {
            Ok(())
        }
    }
}
fn run<F: core::future::Future>(future: F) -> F::Output {
    struct Noop;
    impl Wake for Noop {
        fn wake(self: Arc<Self>) {}
    }
    let w = Waker::from(Arc::new(Noop));
    let mut cx = Context::from_waker(&w);
    let mut f = std::boxed::Box::pin(future);
    match f.as_mut().poll(&mut cx) {
        Poll::Ready(v) => v,
        Poll::Pending => panic!("RAM operations never suspend"),
    }
}
fn put<'a>(key: &'a str, bytes: &'a [u8]) -> Change<'a> {
    Change {
        key,
        value: Value::Put { version: 1, bytes },
    }
}
fn value(s: &Store, f: &mut Ram, key: &str) -> Option<Vec<u8>> {
    run(s.get(f, key)).unwrap().map(|e| {
        let mut v = vec![0; e.len as usize];
        run(f.read(e.address, &mut v)).unwrap();
        v
    })
}
#[test]
fn variable_shape_large_unknown_values_atomic_patch_and_delete() {
    let mut f = Ram::new();
    let mut s = run(Store::open(&mut f)).unwrap();
    let large = vec![42; 12000];
    run(s.commit(
        &mut f,
        &[
            put("future/unknown", &large),
            put("mix/00/configuration", b"old"),
            put("radio/1/settings", b"rf"),
        ],
    ))
    .unwrap();
    run(s.commit(
        &mut f,
        &[
            put("mix/00/configuration", b"new"),
            put("mix/15/name", b"Sixteen"),
            Change {
                key: "radio/1/settings",
                value: Value::Delete,
            },
        ],
    ))
    .unwrap();
    let s = run(Store::open(&mut f)).unwrap();
    assert_eq!(value(&s, &mut f, "future/unknown"), Some(large));
    assert_eq!(
        value(&s, &mut f, "mix/00/configuration"),
        Some(b"new".to_vec())
    );
    assert_eq!(value(&s, &mut f, "radio/1/settings"), None);
    assert_eq!(s.generation(), 2);
}
#[test]
fn every_operation_and_partial_page_power_cut_keeps_whole_old_or_new_transaction() {
    let mut original = Ram::new();
    let mut initial = Store::empty();
    run(initial.commit(&mut original, &[put("a", b"old a"), put("b", b"old b")])).unwrap();
    // Exercise reusing an occupied inactive bank as well as virgin flash.
    run(initial.commit(
        &mut original,
        &[put("a", b"middle a"), put("b", b"middle b")],
    ))
    .unwrap();
    let mut success = original.clone();
    let mut s = initial;
    let start = success.operations;
    run(s.commit(&mut success, &[put("a", b"new a"), put("b", b"new b")])).unwrap();
    for op in start + 1..=success.operations {
        for cut in 0..=PAGE {
            let mut f = original.clone();
            f.cut = Some((op, cut));
            let mut s = initial;
            let _ = run(s.commit(&mut f, &[put("a", b"new a"), put("b", b"new b")]));
            let reopened = run(Store::open(&mut f)).unwrap();
            let a = value(&reopened, &mut f, "a").unwrap();
            let b = value(&reopened, &mut f, "b").unwrap();
            assert!(
                (a == b"middle a" && b == b"middle b") || (a == b"new a" && b == b"new b"),
                "operation {op} cut {cut}"
            );
            f.cut = None;
            let mut recovered = reopened;
            run(recovered.commit(&mut f, &[put("c", b"retry")])).unwrap();
        }
    }
}
#[test]
fn corrupted_new_bank_falls_back_and_unknown_format_blocks_writes() {
    let mut f = Ram::new();
    let mut s = Store::empty();
    run(s.commit(&mut f, &[put("a", b"old")])).unwrap();
    run(s.commit(&mut f, &[put("a", b"new")])).unwrap();
    let pristine = f.clone();
    for bit in (0..16 * 8).chain(PAGE * 8..(PAGE + 12) * 8) {
        let mut f = pristine.clone();
        let at = BANK_BYTES as usize + bit / 8;
        f.bytes[at] ^= 1 << (bit % 8);
        let s = run(Store::open(&mut f)).unwrap();
        assert_eq!(value(&s, &mut f, "a"), Some(b"old".to_vec()));
    }
    let start = BANK_BYTES as usize;
    f.bytes[start + 4..start + 8].copy_from_slice(&2u32.to_le_bytes());
    let c = !crc(!0, &f.bytes[start..start + 12]);
    f.bytes[start + 12..start + 16].copy_from_slice(&c.to_le_bytes());
    let mut s = run(Store::open(&mut f)).unwrap();
    assert!(!s.writable());
    assert_eq!(
        run(s.commit(&mut f, &[put("a", b"oops")])),
        Err(Error::ReadOnly)
    );
}
#[test]
fn rejects_bad_patches_and_capacity_before_erasing() {
    let mut f = Ram::new();
    let mut s = Store::empty();
    run(s.commit(&mut f, &[put("a", b"safe")])).unwrap();
    let before = f.bytes.clone();
    assert_eq!(
        run(s.commit(&mut f, &[put("z", b""), put("a", b"")])),
        Err(Error::Invalid)
    );
    assert_eq!(
        run(s.commit(&mut f, &[put("a", b""), put("a", b"")])),
        Err(Error::Invalid)
    );
    assert_eq!(
        run(s.commit(&mut f, &[put("bad key", b"")])),
        Err(Error::Invalid)
    );
    assert_eq!(
        run(s.commit(&mut f, &[put("huge", &vec![0; BANK_BYTES as usize])])),
        Err(Error::NoSpace)
    );
    assert_eq!(f.bytes, before);
}
#[test]
fn schema_is_per_value_and_arbitrary_keys_do_not_need_a_mix_limit() {
    let mut f = Ram::new();
    let mut s = Store::empty();
    let changes = [
        put("input/new-kind/config", &[0; 1025]),
        put("mix/999/name", b"Future"),
        Change {
            key: "system/network",
            value: Value::Put {
                version: 42,
                bytes: b"{}",
            },
        },
    ];
    run(s.commit(&mut f, &changes)).unwrap();
    assert_eq!(
        run(s.get(&mut f, "system/network"))
            .unwrap()
            .unwrap()
            .version,
        42
    );
    run(s.commit(&mut f, &[put("mix/00/name", b"First")])).unwrap();
    assert_eq!(
        run(s.get(&mut f, "system/network"))
            .unwrap()
            .unwrap()
            .version,
        42
    );
    assert_eq!(
        run(s.get(&mut f, "input/new-kind/config"))
            .unwrap()
            .unwrap()
            .len,
        1025
    );
}

// A real adapter can yield on reads as well as erase/program. Exercise every
// traversal across suspension, including copying an opaque future value.
#[test]
fn bank_scans_and_unknown_value_copy_allow_other_tasks_between_reads() {
    struct Cooperative {
        ram: Ram,
        reads: usize,
    }
    async fn pause() {
        let mut yielded = false;
        core::future::poll_fn(|cx| {
            if yielded {
                Poll::Ready(())
            } else {
                yielded = true;
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await
    }
    impl Flash for Cooperative {
        type Error = ();
        async fn read(&mut self, at: u32, out: &mut [u8]) -> Result<(), ()> {
            self.reads += 1;
            let result = self.ram.read(at, out).await;
            pause().await;
            result
        }
        async fn erase(&mut self, at: u32) -> Result<(), ()> {
            let result = self.ram.erase(at).await;
            pause().await;
            result
        }
        async fn program(&mut self, at: u32, page: &[u8; PAGE]) -> Result<(), ()> {
            let result = self.ram.program(at, page).await;
            pause().await;
            result
        }
    }
    let mut ram = Ram::new();
    let mut store = Store::empty();
    let opaque = vec![0x5a; 4096];
    run(store.commit(
        &mut ram,
        &[put("future/blob", &opaque), put("mix/00/gain", b"0")],
    ))
    .unwrap();
    let mut flash = Cooperative { ram, reads: 0 };
    struct Noop;
    impl Wake for Noop {
        fn wake(self: Arc<Self>) {}
    }
    let w = Waker::from(Arc::new(Noop));
    let mut cx = Context::from_waker(&w);
    let changes = [put("mix/00/gain", b"-10")];
    let mut future = std::boxed::Box::pin(store.commit(&mut flash, &changes));
    let mut suspensions = 0;
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(result) => {
                result.unwrap();
                break;
            }
            Poll::Pending => {
                suspensions += 1;
                assert!(suspensions < 10000);
            }
        }
    }
    drop(future);
    assert!(flash.reads > 32);
    assert!(suspensions >= flash.reads);
    let reopened = run(Store::open(&mut flash.ram)).unwrap();
    assert_eq!(
        value(&reopened, &mut flash.ram, "future/blob"),
        Some(opaque)
    );
    assert_eq!(
        value(&reopened, &mut flash.ram, "mix/00/gain"),
        Some(b"-10".to_vec())
    );
}
