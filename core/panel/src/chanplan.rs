// SPDX-License-Identifier: AGPL-3.0-or-later
//! Optional channel-plan extension to semantic protocol v2 (configuration schema 5): the rack
//! sends one radio's groups and channels, as names and kHz, so the panel can offer the
//! Group / Ch picker.  The panel carries no tables of its own: the rack's build chose them
//! (`osrf-chanplan-tables`), and a panel works with any rack.
//!
//! Display and choice data only.  The operator picks a group and a channel; the panel sends
//! that pick as a request (`state::Target::queue_pick`) and the rack checks it against its own
//! table, tunes through the path a frequency edit takes and reports the pick back in the radio's
//! `group` / `channel`.  Nothing here chooses a channel, and the
//! panel never derives a group or channel from a frequency.
//!
//! Wire: a plan is at most [`MAX_BYTES`] bytes, sent in 16-byte chunks ([`DATA`]: `[DATA,
//! index, len lo, len hi, crc lo, crc hi, payload..]` plus the packet CRC); the panel keeps it
//! once every chunk of one `(len, crc)` arrived and it decodes.  [`INFO`] reads back
//! `[VERSION, present, len, crc]` so the host knows the plan arrived whole.  A new host session
//! clears it.  A panel that reports configuration schema 5 or later in its INFO reply
//! (`state::INFO` byte 19) understands these registers; the host sends nothing to an older one.
use crate::{crc16, host::HostError, Error};
use embedded_hal_async::i2c::I2c;
use heapless::{String, Vec};

pub const DATA: u8 = 0x3d;
pub const INFO: u8 = 0x3e;
pub const VERSION: u8 = 1;
/// The configuration schema a panel reports (INFO byte 19) when it has this extension.
pub const SCHEMA: u8 = 5;
pub const MAX_GROUPS: usize = 16;
/// Channels over all groups (a channel in two groups counts twice).
pub const MAX_CHANNELS: usize = 96;
pub const NAME_LEN: usize = 4;
const HEAD: usize = 4;
const GROUP_BYTES: usize = 2 + NAME_LEN;
pub const MAX_BYTES: usize = HEAD + MAX_GROUPS * GROUP_BYTES + MAX_CHANNELS * 4;
const CHUNK: usize = 16;
const _: () = assert!(MAX_BYTES.div_ceil(CHUNK) <= 32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub name: String<NAME_LEN>,
    first: u8,
    count: u8,
}

/// One radio's groups, each a list of channel centres in kHz, in the rack table's order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub radio: u8,
    groups: Vec<Group, MAX_GROUPS>,
    khz: Vec<u32, MAX_CHANNELS>,
}

impl Plan {
    pub const fn new(radio: u8) -> Self {
        Self {
            radio,
            groups: Vec::new(),
            khz: Vec::new(),
        }
    }
    /// Adds a group: a 1..=4 character printable name, unique, and 1..=255 ascending channels.
    pub fn push(&mut self, name: &str, channels: &[u32]) -> Result<(), Error> {
        if name.is_empty()
            || name.len() > NAME_LEN
            || !name.bytes().all(|b| b.is_ascii_graphic())
            || self.groups.iter().any(|g| g.name == name)
            || channels.is_empty()
            || channels.len() > u8::MAX as usize
            || channels[0] == 0
            || !channels.windows(2).all(|w| w[0] < w[1])
            || self.khz.len() + channels.len() > MAX_CHANNELS
        {
            return Err(Error::Format);
        }
        let first = self.khz.len() as u8;
        self.khz.extend_from_slice(channels).map_err(|_| Error::Format)?;
        self.groups
            .push(Group {
                name: name.try_into().map_err(|_| Error::Format)?,
                first,
                count: channels.len() as u8,
            })
            .map_err(|_| Error::Format)
    }
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }
    /// Channel centres of group `g`, kHz, ascending.
    pub fn channels(&self, g: usize) -> &[u32] {
        self.groups.get(g).map_or(&[], |g| {
            &self.khz[g.first as usize..g.first as usize + g.count as usize]
        })
    }
    pub fn group_index(&self, name: &str) -> Option<usize> {
        self.groups.iter().position(|g| g.name == name)
    }
    /// 0-based index of `khz` in group `g`.
    pub fn channel_index(&self, g: usize, khz: u32) -> Option<usize> {
        self.channels(g).iter().position(|&c| c == khz)
    }

    pub fn encode(&self) -> Result<Vec<u8, MAX_BYTES>, Error> {
        if self.groups.is_empty() || self.radio >= 2 {
            return Err(Error::Format);
        }
        let mut out = Vec::new();
        out.extend_from_slice(&[VERSION, self.radio, self.groups.len() as u8, self.khz.len() as u8])
            .map_err(|_| Error::Format)?;
        for g in &self.groups {
            let mut entry = [0u8; GROUP_BYTES];
            entry[0] = g.name.len() as u8;
            entry[1..1 + g.name.len()].copy_from_slice(g.name.as_bytes());
            entry[1 + NAME_LEN] = g.count;
            out.extend_from_slice(&entry).map_err(|_| Error::Format)?;
        }
        for k in &self.khz {
            out.extend_from_slice(&k.to_le_bytes()).map_err(|_| Error::Format)?;
        }
        Ok(out)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < HEAD || bytes[0] != VERSION || bytes[1] >= 2 {
            return Err(Error::Format);
        }
        let (groups, total) = (bytes[2] as usize, bytes[3] as usize);
        if groups == 0
            || groups > MAX_GROUPS
            || total > MAX_CHANNELS
            || bytes.len() != HEAD + groups * GROUP_BYTES + total * 4
        {
            return Err(Error::Format);
        }
        let mut out = Self::new(bytes[1]);
        let mut khz = HEAD + groups * GROUP_BYTES;
        for i in 0..groups {
            let at = HEAD + i * GROUP_BYTES;
            let len = bytes[at] as usize;
            let count = bytes[at + 1 + NAME_LEN] as usize;
            if len == 0 || len > NAME_LEN || bytes[at + 1 + len..at + 1 + NAME_LEN].iter().any(|b| *b != 0) {
                return Err(Error::Format);
            }
            let name = core::str::from_utf8(&bytes[at + 1..at + 1 + len]).map_err(|_| Error::Format)?;
            if khz + count * 4 > bytes.len() {
                return Err(Error::Format);
            }
            let mut channels = Vec::<u32, MAX_CHANNELS>::new();
            for c in bytes[khz..khz + count * 4].chunks_exact(4) {
                let _ = channels.push(u32::from_le_bytes(c.try_into().unwrap()));
            }
            out.push(name, &channels)?;
            khz += count * 4;
        }
        if khz != bytes.len() {
            return Err(Error::Format);
        }
        Ok(out)
    }
}

struct Stage {
    bytes: [u8; MAX_BYTES],
    len: usize,
    crc: u16,
    seen: u32,
}

/// The panel's side: the plan as received, and its readback.
pub struct Target {
    plan: Option<Plan>,
    stage: Option<Stage>,
    len: u16,
    crc: u16,
}
impl Target {
    pub const fn new() -> Self {
        Self {
            plan: None,
            stage: None,
            len: 0,
            crc: 0,
        }
    }
    pub fn plan(&self) -> Option<&Plan> {
        self.plan.as_ref()
    }
    pub fn disconnect(&mut self) {
        self.plan = None;
        self.stage = None;
        self.len = 0;
        self.crc = 0;
    }
    /// `None` when `bytes` is not for this extension; `Ok(true)` when a whole plan was kept.
    pub fn write(&mut self, bytes: &[u8]) -> Option<Result<bool, Error>> {
        match bytes.first()? {
            &INFO if bytes.len() == 1 => return Some(Ok(false)),
            &DATA => {}
            _ => return None,
        }
        Some((|| {
            if bytes.len() < 9
                || crc16(&bytes[..bytes.len() - 2])
                    != u16::from_le_bytes(bytes[bytes.len() - 2..].try_into().unwrap())
            {
                return Err(Error::Checksum);
            }
            let b = &bytes[..bytes.len() - 2];
            let i = b[1] as usize;
            let len = u16::from_le_bytes([b[2], b[3]]) as usize;
            let crc = u16::from_le_bytes([b[4], b[5]]);
            let at = i * CHUNK;
            if len < HEAD || len > MAX_BYTES || at >= len || b.len() - 6 != (len - at).min(CHUNK) {
                return Err(Error::Format);
            }
            if !self.stage.as_ref().is_some_and(|s| s.len == len && s.crc == crc) {
                self.stage = Some(Stage {
                    bytes: [0; MAX_BYTES],
                    len,
                    crc,
                    seen: 0,
                });
            }
            let s = self.stage.as_mut().unwrap();
            s.bytes[at..at + b.len() - 6].copy_from_slice(&b[6..]);
            s.seen |= 1 << i;
            if s.seen != (1u32 << len.div_ceil(CHUNK)) - 1 {
                return Ok(false);
            }
            let s = self.stage.take().unwrap();
            if crc16(&s.bytes[..len]) != crc {
                return Err(Error::Checksum);
            }
            self.plan = Some(Plan::decode(&s.bytes[..len])?);
            self.len = len as u16;
            self.crc = crc;
            Ok(true)
        })())
    }
    /// The [`INFO`] reply (24 bytes, CRC over the first 22).
    pub fn info(&self) -> [u8; 24] {
        let mut out = [0; 24];
        out[0] = VERSION;
        if self.plan.is_some() {
            out[1] = 1;
            out[2..4].copy_from_slice(&self.len.to_le_bytes());
            out[4..6].copy_from_slice(&self.crc.to_le_bytes());
        }
        let crc = crc16(&out[..22]);
        out[22..].copy_from_slice(&crc.to_le_bytes());
        out
    }
}

/// The host's side: sends `plan` and reads it back.
pub async fn publish<I: I2c>(bus: &mut I, plan: &Plan) -> Result<(), HostError<I::Error>> {
    let bytes = plan.encode().map_err(|_| HostError::Protocol)?;
    let len = (bytes.len() as u16).to_le_bytes();
    let crc = crc16(&bytes).to_le_bytes();
    for (i, chunk) in bytes.chunks(CHUNK).enumerate() {
        let mut p = Vec::<u8, 24>::new();
        let e = |_| HostError::Protocol;
        p.extend_from_slice(&[DATA, i as u8, len[0], len[1], crc[0], crc[1]]).map_err(e)?;
        p.extend_from_slice(chunk).map_err(e)?;
        let c = crc16(&p).to_le_bytes();
        p.extend_from_slice(&c).map_err(e)?;
        bus.write(crate::ADDRESS, &p).await.map_err(HostError::Bus)?;
    }
    let mut reply = [0; 24];
    bus.write_read(crate::ADDRESS, &[INFO], &mut reply)
        .await
        .map_err(HostError::Bus)?;
    if crc16(&reply[..22]) != u16::from_le_bytes([reply[22], reply[23]]) {
        return Err(HostError::Protocol);
    }
    if reply[0] != VERSION || reply[1] != 1 || reply[2..4] != len || reply[4..6] != crc {
        return Err(HostError::Readback);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) fn sample() -> Plan {
        let mut p = Plan::new(0);
        p.push("G1", &[471_750, 481_350, 483_900, 514_650, 520_900]).unwrap();
        p.push("C1", &[477_750, 487_350, 490_050]).unwrap();
        p
    }
    #[test]
    fn plan_roundtrip_and_bounds() {
        let p = sample();
        let b = p.encode().unwrap();
        assert_eq!(b.len(), 4 + 2 * 6 + 8 * 4);
        assert_eq!(Plan::decode(&b).unwrap(), p);
        assert_eq!(p.channels(1), &[477_750, 487_350, 490_050]);
        assert_eq!(p.group_index("C1"), Some(1));
        assert_eq!(p.channel_index(0, 483_900), Some(2));
        assert_eq!(p.channel_index(0, 477_750), None);
        assert!(p.channels(9).is_empty());
        let mut bad = b.clone();
        bad[0] = 2;
        assert!(Plan::decode(&bad).is_err());
        assert!(Plan::decode(&b[..b.len() - 1]).is_err());
        let mut q = sample();
        assert!(q.push("G1", &[500_000]).is_err()); // duplicate name
        assert!(q.push("G12345", &[500_000]).is_err());
        assert!(q.push("G2", &[]).is_err());
        assert!(q.push("G2", &[500_000, 499_000]).is_err()); // not ascending
        assert!(Plan::new(0).encode().is_err()); // no groups
    }
    #[test]
    fn chunks_assemble_only_when_whole() {
        let p = sample();
        let bytes = p.encode().unwrap();
        let len = (bytes.len() as u16).to_le_bytes();
        let crc = crc16(&bytes).to_le_bytes();
        let packets: std::vec::Vec<std::vec::Vec<u8>> = bytes
            .chunks(CHUNK)
            .enumerate()
            .map(|(i, c)| {
                let mut v = std::vec![DATA, i as u8, len[0], len[1], crc[0], crc[1]];
                v.extend_from_slice(c);
                let k = crc16(&v).to_le_bytes();
                v.extend_from_slice(&k);
                v
            })
            .collect();
        let mut t = Target::new();
        assert_eq!(t.info()[1], 0);
        for p in &packets[1..] {
            assert_eq!(t.write(p), Some(Ok(false)));
        }
        assert!(t.plan().is_none());
        let mut corrupt = packets[0].clone();
        corrupt[7] ^= 1;
        assert_eq!(t.write(&corrupt), Some(Err(Error::Checksum)));
        assert_eq!(t.write(&packets[0]), Some(Ok(true)));
        assert_eq!(t.plan(), Some(&p));
        let info = t.info();
        assert_eq!((info[1], &info[2..4], &info[4..6]), (1, &len[..], &crc[..]));
        assert_eq!(t.write(&[0x30]), None);
        t.disconnect();
        assert!(t.plan().is_none());
    }
    extern crate std;
}
