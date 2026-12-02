// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded flash, extensible shape: sorted UTF-8 keys and opaque versioned values.
//! Two banks hold complete snapshots. The footer is programmed last; a torn
//! transaction never replaces the previous committed bank. Unknown keys and
//! values are copied directly from flash, not decoded or held in a RAM document.
#![allow(async_fn_in_trait)]
pub const PAGE: usize = 256;
pub const SECTOR: u32 = 4096;
pub const BANK_BYTES: u32 = 32768;
pub const REGION: u32 = 0x007c_4000;
pub const END: u32 = REGION + 2 * BANK_BYTES;
pub const MAX_KEY: usize = 63;
const FORMAT: u32 = 1;
const CAPACITY: u32 = BANK_BYTES - 2 * PAGE as u32;

pub trait Flash {
    type Error;
    /// Adapters must bound each transfer and yield during long reads so scans
    /// and opaque-value copies can coexist with real-time tasks.
    async fn read(&mut self, at: u32, out: &mut [u8]) -> Result<(), Self::Error>;
    async fn erase(&mut self, at: u32) -> Result<(), Self::Error>;
    async fn program(&mut self, at: u32, page: &[u8; PAGE]) -> Result<(), Self::Error>;
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    Flash(E),
    ReadOnly,
    Invalid,
    NoSpace,
    Verify,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub version: u16,
    pub len: u32,
    pub address: u32,
}
#[derive(Clone, Copy)]
pub enum Value<'a> {
    Put { version: u16, bytes: &'a [u8] },
    Delete,
}
#[derive(Clone, Copy)]
pub struct Change<'a> {
    pub key: &'a str,
    pub value: Value<'a>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bank {
    index: u8,
    generation: u32,
    used: u32,
    count: u32,
}
#[derive(Clone, Copy, Debug)]
pub struct Store {
    bank: Option<Bank>,
    writable: bool,
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn crc(mut c: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        c ^= b as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1));
        }
    }
    c
}
fn base(index: u8) -> u32 {
    REGION + index as u32 * BANK_BYTES
}
fn valid_key(key: &[u8]) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY && key.iter().all(|b| b.is_ascii_graphic())
}
async fn read<F: Flash>(f: &mut F, at: u32, b: &mut [u8]) -> Result<(), Error<F::Error>> {
    f.read(at, b).await.map_err(Error::Flash)
}
struct Record {
    key: [u8; MAX_KEY],
    key_len: usize,
    entry: Entry,
    next: u32,
}
async fn record<F: Flash>(f: &mut F, bank: Bank, offset: u32) -> Result<Record, Error<F::Error>> {
    if offset.checked_add(8).is_none_or(|v| v > bank.used) {
        return Err(Error::Invalid);
    }
    let at = base(bank.index) + PAGE as u32 + offset;
    let mut h = [0; 8];
    read(f, at, &mut h).await?;
    let key_len = h[0] as usize;
    let len = u32_at(&h, 4);
    let next = offset
        .checked_add(8 + key_len as u32)
        .and_then(|n| n.checked_add(len))
        .ok_or(Error::Invalid)?;
    if key_len == 0 || key_len > MAX_KEY || h[1] != 0 || next > bank.used {
        return Err(Error::Invalid);
    }
    let mut key = [0; MAX_KEY];
    read(f, at + 8, &mut key[..key_len]).await?;
    if !valid_key(&key[..key_len]) {
        return Err(Error::Invalid);
    }
    Ok(Record {
        key,
        key_len,
        entry: Entry {
            version: u16::from_le_bytes([h[2], h[3]]),
            len,
            address: at + 8 + key_len as u32,
        },
        next,
    })
}
impl Store {
    pub const fn empty() -> Self {
        Self {
            bank: None,
            writable: true,
        }
    }
    pub fn writable(&self) -> bool {
        self.writable
    }
    pub fn is_empty(&self) -> bool {
        self.bank.is_none()
    }
    pub fn generation(&self) -> u32 {
        self.bank.map_or(0, |b| b.generation)
    }
    pub fn disable_writes(&mut self) {
        self.writable = false;
    }
    pub fn open<F: Flash>(
        f: &mut F,
    ) -> impl core::future::Future<Output = Result<Self, Error<F::Error>>> + '_ {
        Cold(async move {
            let mut store = Self::empty();
            for index in 0..2 {
                let mut h = [0; PAGE];
                let mut footer = [0; PAGE];
                read(f, base(index), &mut h).await?;
                read(f, base(index) + BANK_BYTES - PAGE as u32, &mut footer).await?;
                // Unknown formats are never erased by an older firmware, even when
                // another older bank is readable. Recognizable partial headers are ours.
                let recognizable = h[..4]
                    .iter()
                    .zip(b"OSKV")
                    .all(|(&a, &b)| a == b || a == 255);
                if !recognizable {
                    store.writable = false;
                    continue;
                }
                if h[..4] != *b"OSKV" {
                    continue;
                }
                if u32_at(&h, 12) != !crc(!0, &h[..12]) {
                    continue;
                }
                if u32_at(&h, 4) != FORMAT {
                    store.writable = false;
                    continue;
                }
                if footer[..4] != *b"OSKC" {
                    continue;
                }
                if u32_at(&footer, 28) != !crc(!0, &footer[..28])
                    || u32_at(&footer, 8) != u32_at(&h, 8)
                {
                    continue;
                }
                if u32_at(&footer, 4) != FORMAT {
                    store.writable = false;
                    continue;
                }
                let bank = Bank {
                    index,
                    generation: u32_at(&h, 8),
                    used: u32_at(&footer, 12),
                    count: u32_at(&footer, 16),
                };
                if bank.used > CAPACITY || bank.count > bank.used / 9 {
                    continue;
                }
                let mut c = !0;
                let mut offset = 0;
                let mut chunk = [0; PAGE];
                while offset < bank.used {
                    let n = (bank.used - offset).min(PAGE as u32) as usize;
                    read(f, base(index) + PAGE as u32 + offset, &mut chunk[..n]).await?;
                    c = crc(c, &chunk[..n]);
                    offset += n as u32;
                }
                if !c != u32_at(&footer, 20) {
                    continue;
                }
                let mut previous = [0; MAX_KEY];
                let mut previous_len = 0;
                let mut count = 0;
                offset = 0;
                let mut valid = true;
                while offset < bank.used {
                    let r = match record(f, bank, offset).await {
                        Ok(r) => r,
                        Err(Error::Invalid) => {
                            valid = false;
                            break;
                        }
                        Err(e) => return Err(e),
                    };
                    if count > 0 && previous[..previous_len] >= r.key[..r.key_len] {
                        valid = false;
                        break;
                    }
                    previous = r.key;
                    previous_len = r.key_len;
                    offset = r.next;
                    count += 1;
                }
                if valid
                    && count == bank.count
                    && store
                        .bank
                        .is_none_or(|old| bank.generation.wrapping_sub(old.generation) as i32 > 0)
                {
                    store.bank = Some(bank);
                }
            }
            Ok(store)
        })
    }
    pub fn get<'a, F: Flash>(
        &'a self,
        f: &'a mut F,
        key: &'a str,
    ) -> impl core::future::Future<Output = Result<Option<Entry>, Error<F::Error>>> + 'a {
        Cold(async move {
            let Some(bank) = self.bank else {
                return Ok(None);
            };
            let mut offset = 0;
            while offset < bank.used {
                let r = record(f, bank, offset).await?;
                match r.key[..r.key_len].cmp(key.as_bytes()) {
                    core::cmp::Ordering::Equal => return Ok(Some(r.entry)),
                    core::cmp::Ordering::Greater => break,
                    _ => offset = r.next,
                }
            }
            Ok(None)
        })
    }
    /// Changes must have unique keys in lexical order. The entire patch commits
    /// atomically; deleting one key never deletes unrelated/unknown entries.
    pub async fn commit<F: Flash>(
        &mut self,
        f: &mut F,
        changes: &[Change<'_>],
    ) -> Result<(), Error<F::Error>> {
        if !self.writable {
            return Err(Error::ReadOnly);
        }
        // Recheck the source CRC before copying opaque values. Never turn a
        // later flash bit error into a new, apparently valid transaction.
        let current = Self::open(f).await?;
        if !current.writable {
            return Err(Error::ReadOnly);
        }
        if let Some(expected) = self.bank {
            if current
                .bank
                .is_none_or(|b| (b.generation.wrapping_sub(expected.generation) as i32) < 0)
            {
                return Err(Error::Verify);
            }
        }
        // A prior footer may have completed before its readback failed. Adopt
        // that verified generation, then apply this explicit patch once more.
        self.bank = current.bank;
        for (i, c) in changes.iter().enumerate() {
            if matches!(c.value, Value::Put {bytes,..} if bytes.len()>u32::MAX as usize) {
                return Err(Error::NoSpace);
            }
            if !valid_key(c.key.as_bytes()) || (i > 0 && changes[i - 1].key >= c.key) {
                return Err(Error::Invalid);
            }
        }
        let mut used = 0u32;
        let mut count = 0u32;
        let mut merge = Merge::new(self.bank, changes);
        while let Some(item) = merge.next(f).await? {
            let len = item
                .len()
                .checked_add(8 + item.key().len() as u32)
                .ok_or(Error::NoSpace)?;
            used = used.checked_add(len).ok_or(Error::NoSpace)?;
            count += 1;
            if used > CAPACITY {
                return Err(Error::NoSpace);
            }
        }
        let bank = Bank {
            index: self.bank.map_or(0, |b| 1 - b.index),
            generation: self.generation().wrapping_add(1),
            used,
            count,
        };
        for sector in 0..BANK_BYTES / SECTOR {
            f.erase(base(bank.index) + sector * SECTOR)
                .await
                .map_err(Error::Flash)?;
        }
        let mut header = [255; PAGE];
        header[..4].copy_from_slice(b"OSKV");
        header[4..8].copy_from_slice(&FORMAT.to_le_bytes());
        header[8..12].copy_from_slice(&bank.generation.to_le_bytes());
        let c = !crc(!0, &header[..12]);
        header[12..16].copy_from_slice(&c.to_le_bytes());
        f.program(base(bank.index), &header)
            .await
            .map_err(Error::Flash)?;
        let mut writer = Writer {
            address: base(bank.index) + PAGE as u32,
            bytes: [255; PAGE],
            pos: 0,
            crc: !0,
        };
        let mut merge = Merge::new(self.bank, changes);
        let mut scratch = [0; PAGE];
        while let Some(item) = merge.next(f).await? {
            let mut h = [0; 8];
            h[0] = item.key().len() as u8;
            h[2..4].copy_from_slice(&item.version().to_le_bytes());
            h[4..8].copy_from_slice(&item.len().to_le_bytes());
            writer.push(f, &h).await?;
            writer.push(f, item.key()).await?;
            match item {
                Item::New(c) => {
                    if let Value::Put { bytes, .. } = c.value {
                        writer.push(f, bytes).await?;
                    }
                }
                Item::Old(r) => {
                    let mut offset = 0;
                    while offset < r.entry.len {
                        let n = (r.entry.len - offset).min(PAGE as u32) as usize;
                        read(f, r.entry.address + offset, &mut scratch[..n]).await?;
                        writer.push(f, &scratch[..n]).await?;
                        offset += n as u32;
                    }
                }
            }
        }
        if writer.pos != 0 {
            f.program(writer.address, &writer.bytes)
                .await
                .map_err(Error::Flash)?;
        }
        let mut footer = [255; PAGE];
        footer[..4].copy_from_slice(b"OSKC");
        footer[4..8].copy_from_slice(&FORMAT.to_le_bytes());
        for (at, n) in [
            (8, bank.generation),
            (12, used),
            (16, count),
            (20, !writer.crc),
        ] {
            footer[at..at + 4].copy_from_slice(&n.to_le_bytes());
        }
        let c = !crc(!0, &footer[..28]);
        footer[28..32].copy_from_slice(&c.to_le_bytes());
        f.program(base(bank.index) + BANK_BYTES - PAGE as u32, &footer)
            .await
            .map_err(Error::Flash)?;
        let verified = Self::open(f).await?;
        if verified.bank != Some(bank) || !verified.writable {
            return Err(Error::Verify);
        }
        *self = verified;
        Ok(())
    }
}
struct Writer {
    address: u32,
    bytes: [u8; PAGE],
    pos: usize,
    crc: u32,
}
impl Writer {
    async fn push<F: Flash>(&mut self, f: &mut F, mut bytes: &[u8]) -> Result<(), Error<F::Error>> {
        self.crc = crc(self.crc, bytes);
        while !bytes.is_empty() {
            let n = (PAGE - self.pos).min(bytes.len());
            self.bytes[self.pos..self.pos + n].copy_from_slice(&bytes[..n]);
            self.pos += n;
            bytes = &bytes[n..];
            if self.pos == PAGE {
                f.program(self.address, &self.bytes)
                    .await
                    .map_err(Error::Flash)?;
                self.address += PAGE as u32;
                self.bytes = [255; PAGE];
                self.pos = 0;
            }
        }
        Ok(())
    }
}
enum Item<'a> {
    Old(Record),
    New(&'a Change<'a>),
}
impl Item<'_> {
    fn key(&self) -> &[u8] {
        match self {
            Self::Old(r) => &r.key[..r.key_len],
            Self::New(c) => c.key.as_bytes(),
        }
    }
    fn len(&self) -> u32 {
        match self {
            Self::Old(r) => r.entry.len,
            Self::New(c) => match c.value {
                Value::Put { bytes, .. } => bytes.len() as u32,
                Value::Delete => 0,
            },
        }
    }
    fn version(&self) -> u16 {
        match self {
            Self::Old(r) => r.entry.version,
            Self::New(c) => match c.value {
                Value::Put { version, .. } => version,
                Value::Delete => 0,
            },
        }
    }
}
struct Merge<'a> {
    bank: Option<Bank>,
    offset: u32,
    changes: &'a [Change<'a>],
    index: usize,
}
impl<'a> Merge<'a> {
    fn new(bank: Option<Bank>, changes: &'a [Change<'a>]) -> Self {
        Self {
            bank,
            offset: 0,
            changes,
            index: 0,
        }
    }
    async fn next<F: Flash>(&mut self, f: &mut F) -> Result<Option<Item<'a>>, Error<F::Error>> {
        loop {
            let old = if let Some(b) = self.bank.filter(|b| self.offset < b.used) {
                Some(record(f, b, self.offset).await?)
            } else {
                None
            };
            let new = self.changes.get(self.index);
            let order = match (&old, new) {
                (Some(r), Some(c)) => r.key[..r.key_len].cmp(c.key.as_bytes()),
                (Some(_), None) => core::cmp::Ordering::Less,
                (None, Some(_)) => core::cmp::Ordering::Greater,
                (None, None) => return Ok(None),
            };
            if order == core::cmp::Ordering::Less {
                let r = old.unwrap();
                self.offset = r.next;
                return Ok(Some(Item::Old(r)));
            }
            if order == core::cmp::Ordering::Equal {
                self.offset = old.unwrap().next;
            }
            let c = new.unwrap();
            self.index += 1;
            if matches!(c.value, Value::Put { .. }) {
                return Ok(Some(Item::New(c)));
            }
        }
    }
}
#[cfg(test)]
mod tests;

// Place the actual future polling body in cached RAM; a link_section on an
// async fn would only place its future constructor, leaving the poll in ITCM.
struct Cold<F>(F);
impl<F: core::future::Future> core::future::Future for Cold<F> {
    type Output = F::Output;
    #[inline(never)]
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.kv_poll")]
    fn poll(
        self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<Self::Output> {
        // SAFETY: the pinned inner future is never moved.
        unsafe { self.map_unchecked_mut(|this| &mut this.0) }.poll(cx)
    }
}
