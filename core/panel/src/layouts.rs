// SPDX-License-Identifier: AGPL-3.0-or-later
//! Optional layout extension to semantic protocol v2. Separate atomic metadata frames
//! preserve compatibility with schema4 and its 24-byte replies. No codecs or radio logic.
use crate::{crc16, host::HostError, Error};
use embedded_hal_async::i2c::I2c;
use osrf_mix_layout::{Admission, Catalog, Entries, Layout, Mix, Request, Row, Width, MAX};
pub const BEGIN: u8 = 0x35;
pub const DATA: u8 = 0x36;
pub const COMMIT: u8 = 0x37;
pub const REQUEST: u8 = 0x38;
pub const RESULT: u8 = 0x39;
pub const POLL: u8 = 0x3a;
pub const INFO: u8 = 0x3b;
pub const BIND: u8 = 0x3c;
pub const VERSION: u8 = 2;
pub const MAX_BYTES: usize = 24 + MAX * 2 + MAX * 13 + 128 * 7 + crate::mode_catalog::MAX_BYTES;
pub const REQUEST_BYTES: usize = 56 + MAX * 27;
const CHUNK: usize = 16;
const _: () = assert!(MAX_BYTES.div_ceil(CHUNK) < 128);
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub session: u32,
    pub generation: u32,
    pub revision: u32,
    pub radio: u8,
    pub available: u16,
    pub layout: Layout,
    pub catalog: Catalog,
    pub modes: Option<crate::mode_catalog::Catalog>,
    pub names: [[u8; 8]; MAX],
    pub settings: [osrf_mix_layout::Settings; MAX],
}
impl Metadata {
    pub fn definition(&self,id:u8) -> Option<osrf_mix_layout::Definition> {
        Some(osrf_mix_layout::Definition{name:*self.names.get(id as usize)?,settings:*self.settings.get(id as usize)?})
    }

    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.panel_layout")]
    #[inline(never)]
    pub fn encode(&self) -> Result<heapless::Vec<u8, MAX_BYTES>, Error> {
        self.layout.validate().map_err(|_| Error::Format)?;
        if self.session == 0
            || self.generation == 0
            || self.radio >= 2
            || self.layout.clone().canonical() != self.layout
            || self
                .layout
                .entries
                .iter()
                .any(|m| self.available & (1 << m.id) == 0)
            || self
                .catalog
                .usage(self.layout.mode, &self.layout.entries)
                .is_err()
        {
            return Err(Error::Format);
        }
        if let Some(modes) = &self.modes {
            if modes.total() != self.catalog.total()
                || !modes.choices().iter().any(|c| c.id == self.layout.mode)
                || modes.rows().iter().any(|r| r.mode == self.layout.mode)
            {
                return Err(Error::Format);
            }
        }
        let mut out = heapless::Vec::new();
        out.extend_from_slice(&[
            VERSION,
            self.radio,
            self.layout.mode,
            self.layout.entries.len() as u8,
            self.catalog.rows().len() as u8,
            self.modes.is_some() as u8,
        ])
        .map_err(|_| Error::Format)?;
        for bytes in [
            self.available.to_le_bytes().as_slice(),
            self.session.to_le_bytes().as_slice(),
            self.generation.to_le_bytes().as_slice(),
            self.revision.to_le_bytes().as_slice(),
            self.catalog.total().to_le_bytes().as_slice(),
        ] {
            out.extend_from_slice(bytes).map_err(|_| Error::Format)?;
        }
        for m in &self.layout.entries {
            out.push(m.id).map_err(|_| Error::Format)?;
            out.push((m.width == Width::Stereo) as u8 | ((m.active as u8) << 1))
                .map_err(|_| Error::Format)?;
        }
        for name in &self.names {
            if osrf_mix_label::pad(core::str::from_utf8(name).map_err(|_| Error::Format)?)
                .map_err(|_| Error::Format)?
                != *name
            {
                return Err(Error::Format);
            }
            out.extend_from_slice(name).map_err(|_| Error::Format)?;
        }
        for v in self.settings {
            if !v.valid() {return Err(Error::Format);}
            out.extend_from_slice(&[v.left,v.right]).map_err(|_|Error::Format)?;
            out.extend_from_slice(&v.gain.to_le_bytes()).map_err(|_|Error::Format)?;
            out.push(v.mute as u8).map_err(|_|Error::Format)?;
        }
        for row in self.catalog.rows() {
            out.push(row.count).map_err(|_| Error::Format)?;
            out.extend_from_slice(&row.stereo_mask.to_le_bytes())
                .map_err(|_| Error::Format)?;
            out.extend_from_slice(&row.used.to_le_bytes())
                .map_err(|_| Error::Format)?;
        }
        if let Some(modes) = &self.modes {
            modes.encode(&mut out)?;
        }
        Ok(out)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.panel_layout")]
    #[inline(never)]
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < 24
            || bytes[0] != VERSION
            || bytes[3] as usize > MAX
            || bytes[4] > 128
            || bytes[5] > 1
            || bytes.len() < 24 + bytes[3] as usize * 2 + MAX * 13 + bytes[4] as usize * 7
        {
            return Err(Error::Format);
        }
        let mut entries = Entries::new();
        let mut at = 24;
        for _ in 0..bytes[3] {
            let id = bytes[at];
            let flags = bytes[at + 1];
            at += 2;
            if flags > 3 {
                return Err(Error::Format);
            }
            entries
                .push(Mix {
                    id,
                    width: if flags & 1 == 0 {
                        Width::Mono
                    } else {
                        Width::Stereo
                    },
                    active: flags & 2 != 0,
                })
                .map_err(|_| Error::Format)?;
        }
        let mut names = [[b' '; 8]; MAX];
        for name in &mut names {
            name.copy_from_slice(&bytes[at..at + 8]);
            at += 8;
        }
        let mut settings=[osrf_mix_layout::Settings::SILENT;MAX];
        for v in &mut settings {
            if bytes[at+4]>1 {return Err(Error::Format);}
            *v=osrf_mix_layout::Settings{left:bytes[at],right:bytes[at+1],gain:i16::from_le_bytes([bytes[at+2],bytes[at+3]]),mute:bytes[at+4]!=0};
            at+=5;
        }
        let mut catalog = Catalog::new(
            bytes[2],
            u32::from_le_bytes(bytes[20..24].try_into().unwrap()),
        )
        .map_err(|_| Error::Format)?;
        for _ in 0..bytes[4] {
            catalog
                .insert(Row {
                    count: bytes[at],
                    stereo_mask: u16::from_le_bytes(bytes[at + 1..at + 3].try_into().unwrap()),
                    used: u32::from_le_bytes(bytes[at + 3..at + 7].try_into().unwrap()),
                })
                .map_err(|_| Error::Format)?;
            at += 7;
        }
        let modes = if bytes[5] == 1 {
            Some(crate::mode_catalog::Catalog::decode(&bytes[at..], catalog.total())?)
        } else {
            if at != bytes.len() { return Err(Error::Format); }
            None
        };
        let out = Self {
            session: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            generation: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            revision: u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
            radio: bytes[1],
            available: u16::from_le_bytes(bytes[6..8].try_into().unwrap()),
            layout: Layout {
                mode: bytes[2],
                entries,
            },
            catalog,
            modes,
            names,
            settings,
        };
        out.encode()?;
        Ok(out)
    }
}
impl Admission for Metadata {
    fn unit_capacity(&self, mode: u8) -> u16 {
        if mode == self.layout.mode { self.catalog.unit_capacity(mode) }
        else { self.modes.as_ref().map_or(0, |m| m.unit_capacity(mode)) }
    }
    fn usage(&self, mode: u8, entries: &[Mix]) -> Result<osrf_mix_layout::Usage, osrf_mix_layout::Error> {
        if mode == self.layout.mode {
            self.catalog.usage(mode, entries)
        } else {
            self.modes.as_ref().ok_or(osrf_mix_layout::Error::Unavailable)?.usage(mode, entries)
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub sequence: u16,
    pub session: u32,
    pub generation: u32,
    pub request: Request,
}
impl Packet {
    pub fn wire_len(&self)->usize {56+self.request.definitions.len()*27}
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.panel_layout")]
    #[inline(never)]
    pub fn encode(&self) -> Result<[u8; REQUEST_BYTES], Error> {
        self.request.layout.validate().map_err(|_| Error::Format)?;
        osrf_mix_layout::validate_definitions(&self.request.definitions,&self.request.layout).map_err(|_|Error::Format)?;
        if self.sequence == 0
            || self.session == 0
            || self.generation == 0
            || self.request.radio >= 2
            || self.request.layout.clone().canonical() != self.request.layout
        {
            return Err(Error::Format);
        }
        let mut out = [0; REQUEST_BYTES];
        out[0] = VERSION;
        out[1] = self.request.radio;
        out[2] = self.request.layout.mode;
        out[3] = self.request.confirm_deactivation as u8;
        out[4] = self.request.layout.entries.len() as u8;
        out[5]=self.request.definitions.len() as u8;
        out[6..8].copy_from_slice(&self.sequence.to_le_bytes());
        out[8..12].copy_from_slice(&self.session.to_le_bytes());
        out[12..16].copy_from_slice(&self.generation.to_le_bytes());
        out[16..20].copy_from_slice(&self.request.revision.to_le_bytes());
        for (i, m) in self.request.layout.entries.iter().enumerate() {
            out[20 + 2 * i] = m.id;
            out[21 + 2 * i] = (m.width == Width::Stereo) as u8 | ((m.active as u8) << 1);
        }
        for (i,e) in self.request.definitions.iter().enumerate() {
            let at=54+i*27;out[at]=e.id;
            for (offset,v) in [(at+1,e.before),(at+14,e.after)] {
                out[offset..offset+8].copy_from_slice(&v.name);
                out[offset+8]=v.settings.left;out[offset+9]=v.settings.right;
                out[offset+10..offset+12].copy_from_slice(&v.settings.gain.to_le_bytes());out[offset+12]=v.settings.mute as u8;
            }
        }
        let len=self.wire_len();
        let crc = crc16(&out[..len-2]);
        out[len-2..len].copy_from_slice(&crc.to_le_bytes());
        Ok(out)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.panel_layout")]
    #[inline(never)]
    pub fn decode(bytes: &[u8; REQUEST_BYTES]) -> Result<Self, Error> {
        if bytes[5] as usize>MAX {return Err(Error::Format);}
        let len=56+bytes[5] as usize*27;
        if bytes[len..].iter().any(|b|*b!=0) || crc16(&bytes[..len-2]) != u16::from_le_bytes(bytes[len-2..len].try_into().unwrap()) {
            return Err(Error::Checksum);
        }
        if bytes[0] != VERSION
            || bytes[3] > 1
            || bytes[4] as usize > MAX
            || bytes[5] as usize > MAX
            || bytes[20 + bytes[4] as usize * 2..54]
                .iter()
                .any(|b| *b != 0)
        {
            return Err(Error::Format);
        }
        let mut entries = Entries::new();
        for v in bytes[20..20 + bytes[4] as usize * 2].chunks_exact(2) {
            if v[1] > 3 {
                return Err(Error::Format);
            }
            entries
                .push(Mix {
                    id: v[0],
                    width: if v[1] & 1 == 0 {
                        Width::Mono
                    } else {
                        Width::Stereo
                    },
                    active: v[1] & 2 != 0,
                })
                .map_err(|_| Error::Format)?;
        }
        let mut definitions=osrf_mix_layout::DefinitionEdits::new();
        for i in 0..bytes[5] as usize {
            let at=54+i*27;
            let read=|offset:usize|->Result<osrf_mix_layout::Definition,Error>{
                if bytes[offset+12]>1 {return Err(Error::Format);}
                Ok(osrf_mix_layout::Definition{name:bytes[offset..offset+8].try_into().unwrap(),settings:osrf_mix_layout::Settings{left:bytes[offset+8],right:bytes[offset+9],gain:i16::from_le_bytes([bytes[offset+10],bytes[offset+11]]),mute:bytes[offset+12]!=0}})
            };
            definitions.push(osrf_mix_layout::DefinitionEdit{id:bytes[at],before:read(at+1)?,after:read(at+14)?}).map_err(|_|Error::Format)?;
        }
        let out = Self {
            sequence: u16::from_le_bytes(bytes[6..8].try_into().unwrap()),
            session: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            generation: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            request: Request {
                definitions,
                radio: bytes[1],
                revision: u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
                layout: Layout {
                    mode: bytes[2],
                    entries,
                },
                confirm_deactivation: bytes[3] != 0,
            },
        };
        out.encode()?;
        Ok(out)
    }
}
/// Remember a decision before ACK. Older or altered sequence numbers cannot execute
/// again after a lost acknowledgement. A new negotiated session starts a new ledger.
pub struct Ledger {
    last: Option<(Packet, u8)>,
}
impl Ledger {
    pub const fn new() -> Self {
        Self { last: None }
    }
    pub fn lookup(&self, p: &Packet) -> Option<u8> {
        let (old, result) = self.last.as_ref()?;
        if old.session != p.session {
            return None;
        }
        let delta = p.sequence.wrapping_sub(old.sequence);
        if delta == 0 {
            Some(if old == p {
                *result
            } else {
                crate::state::INVALID
            })
        } else if delta >= 0x8000 {
            Some(crate::state::STALE)
        } else {
            None
        }
    }
    pub fn remember(&mut self, p: Packet, result: u8) {
        self.last = Some((p, result));
    }
}

struct Stage {
    bytes: [u8; MAX_BYTES],
    len: usize,
    crc: u16,
    seen: u128,
    session: u32,
    generation: u32,
}
pub struct Target {
    pub metadata: Option<Metadata>,
    stage: Option<Stage>,
    pending: Option<(Packet, u32)>,
    next: u16,
    chunk: u8,
    pub ack: Option<crate::state::Ack>,
    digest: u16,
}
impl Target {
    pub const fn new() -> Self {
        Self {
            metadata: None,
            stage: None,
            pending: None,
            next: 1,
            chunk: 0,
            ack: None,
            digest: 0,
        }
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.panel_layout")]
    #[inline(never)]
    pub fn has_request(&self) -> bool {
        self.pending.is_some()
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.panel_layout")]
    #[inline(never)]
    pub fn disconnect(&mut self) {
        self.metadata = None;
        self.stage = None;
        self.pending = None;
        self.ack = None;
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.panel_layout")]
    #[inline(never)]
    pub fn expire(&mut self, now: u32) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, t)| now.wrapping_sub(*t) >= 2000)
        {
            self.pending = None;
        }
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.panel_layout")]
    #[inline(never)]
    pub fn queue(
        &mut self,
        request: Request,
        session: u32,
        generation: u32,
        now: u32,
    ) -> Result<u16, Error> {
        let m = self.metadata.as_ref().ok_or(Error::Incomplete)?;
        if self.pending.is_some() {
            return Err(Error::Sequence);
        }
        if m.session != session
            || m.generation != generation
            || m.revision != request.revision
            || m.radio != request.radio
        {
            return Err(Error::Sequence);
        }
        if m
            .usage(request.layout.mode, &request.layout.entries)
            .is_err()
            || request
                .layout
                .entries
                .iter()
                .any(|e| e.id >= 16 || m.available & (1 << e.id) == 0)
        {
            return Err(Error::Format);
        }
        let sequence = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        let p = Packet {
            sequence,
            session,
            generation,
            request,
        };
        p.encode()?;
        self.pending = Some((p, now));
        self.ack = None;
        Ok(sequence)
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.panel_layout")]
    #[inline(never)]
    pub fn write(
        &mut self,
        bytes: &[u8],
        session: u32,
        generation: u32,
        now: u32,
    ) -> Option<Result<bool, Error>> {
        let op = *bytes.first()?;
        if !(BEGIN..=BIND).contains(&op) {
            return None;
        }
        self.expire(now);
        Some((|| {
            if bytes == [POLL] || bytes == [INFO] {
                return Ok(false);
            }
            if op == REQUEST && bytes.len() == 2 && (bytes[1] as usize) < REQUEST_BYTES.div_ceil(16) {
                self.chunk = bytes[1];
                return Ok(false);
            }
            if bytes.len() < 3
                || crc16(&bytes[..bytes.len() - 2])
                    != u16::from_le_bytes(bytes[bytes.len() - 2..].try_into().unwrap())
            {
                return Err(Error::Checksum);
            }
            let b = &bytes[..bytes.len() - 2];
            match op {
                BEGIN if b.len() == 13 => {
                    let len = u16::from_le_bytes([b[1], b[2]]) as usize;
                    if len < 24
                        || len > MAX_BYTES
                        || u32::from_le_bytes(b[5..9].try_into().unwrap()) != session
                        || u32::from_le_bytes(b[9..13].try_into().unwrap()) != generation
                    {
                        return Err(Error::Sequence);
                    }
                    self.stage = Some(Stage {
                        bytes: [0; MAX_BYTES],
                        len,
                        crc: u16::from_le_bytes([b[3], b[4]]),
                        seen: 0,
                        session,
                        generation,
                    });
                    Ok(false)
                }
                DATA if b.len() >= 3 && b.len() <= 18 => {
                    let s = self.stage.as_mut().ok_or(Error::Incomplete)?;
                    let i = b[1] as usize;
                    let at = i * CHUNK;
                    if s.session != session
                        || s.generation != generation
                        || at >= s.len
                        || b.len() - 2 != (s.len - at).min(CHUNK)
                    {
                        return Err(Error::Sequence);
                    }
                    if s.seen & (1u128 << i) != 0 && s.bytes[at..at + b.len() - 2] != b[2..] {
                        return Err(Error::Sequence);
                    }
                    s.bytes[at..at + b.len() - 2].copy_from_slice(&b[2..]);
                    s.seen |= 1u128 << i;
                    Ok(false)
                }
                COMMIT if b.len() == 9 => {
                    let s = self.stage.take().ok_or(Error::Incomplete)?;
                    if s.session != session
                        || s.generation != generation
                        || u32::from_le_bytes(b[1..5].try_into().unwrap()) != session
                        || u32::from_le_bytes(b[5..9].try_into().unwrap()) != generation
                    {
                        return Err(Error::Sequence);
                    }
                    if s.seen != (1u128 << s.len.div_ceil(CHUNK)) - 1 {
                        return Err(Error::Incomplete);
                    }
                    if crc16(&s.bytes[..s.len]) != s.crc {
                        return Err(Error::Checksum);
                    }
                    let m = Metadata::decode(&s.bytes[..s.len])?;
                    if m.session != session || m.generation != generation {
                        return Err(Error::Sequence);
                    }
                    if self.metadata.as_ref().is_some_and(|old| {
                        old.session == session
                            && old.generation == generation
                            && ((m.revision.wrapping_sub(old.revision) as i32) < 0
                                || (old.revision == m.revision && old != &m))
                    }) {
                        return Err(Error::Sequence);
                    }
                    self.digest = s.crc;
                    self.metadata = Some(m);
                    Ok(true)
                }
                BIND if b.len() == 15 => {
                    let m = self.metadata.as_ref().ok_or(Error::Incomplete)?;
                    if u32::from_le_bytes(b[1..5].try_into().unwrap()) != session
                        || u32::from_le_bytes(b[5..9].try_into().unwrap()) != generation
                        || u32::from_le_bytes(b[9..13].try_into().unwrap()) != m.revision
                        || (m.generation != generation
                            && u16::from_le_bytes(b[13..15].try_into().unwrap()) != self.digest)
                        || m.session != session
                    {
                        return Err(Error::Sequence);
                    }
                    let mut next = m.clone();
                    next.generation = generation;
                    self.digest = crc16(&next.encode()?);
                    self.metadata = Some(next);
                    Ok(true)
                }
                RESULT if b.len() == 8 && b[7] <= crate::state::INVALID => {
                    if u32::from_le_bytes(b[1..5].try_into().unwrap()) != session {
                        return Err(Error::Sequence);
                    }
                    let sequence = u16::from_le_bytes([b[5], b[6]]);
                    if self
                        .pending
                        .as_ref()
                        .is_some_and(|(p, _)| p.session == session && p.sequence == sequence)
                    {
                        self.pending = None;
                        self.ack = Some(crate::state::Ack {
                            sequence,
                            result: b[7],
                        });
                    }
                    Ok(true)
                }
                _ => Err(Error::Format),
            }
        })())
    }
    #[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.panel_layout")]
    #[inline(never)]
    pub fn read(&mut self, op: u8, now: u32) -> Option<([u8; 24], usize)> {
        self.expire(now);
        let mut out = [0; 24];
        if op == POLL {
            out[..2].copy_from_slice(
                &self
                    .pending
                    .as_ref()
                    .map_or(0, |(p, _)| p.sequence)
                    .to_le_bytes(),
            );
            let crc = crc16(&out[..2]);
            out[2..4].copy_from_slice(&crc.to_le_bytes());
            return Some((out, 4));
        }
        if op == INFO {
            if let Some(m) = self.metadata.as_ref() {
                out[0] = VERSION;
                out[1..5].copy_from_slice(&m.session.to_le_bytes());
                out[5..9].copy_from_slice(&m.generation.to_le_bytes());
                out[9..13].copy_from_slice(&m.revision.to_le_bytes());
                out[13..15].copy_from_slice(&self.digest.to_le_bytes());
            }
            let crc = crc16(&out[..22]);
            out[22..24].copy_from_slice(&crc.to_le_bytes());
            return Some((out, 24));
        }
        if op != REQUEST {
            return None;
        }
        out[0] = self.chunk;
        if let Some((p, at)) = &self.pending {
            let bytes = p.encode().ok()?;
            let start = self.chunk as usize * 16;
            if start>=p.wire_len(){return None;}
            let len = (p.wire_len() - start).min(16);
            out[1] = len as u8;
            out[2..4].copy_from_slice(&p.sequence.to_le_bytes());
            out[4..6].copy_from_slice(&(now.wrapping_sub(*at) as u16).to_le_bytes());
            out[6..6 + len].copy_from_slice(&bytes[start..start + len]);
        }
        let crc = crc16(&out[..22]);
        out[22..24].copy_from_slice(&crc.to_le_bytes());
        Some((out, 24))
    }
}
async fn write<I: I2c>(bus: &mut I, data: &[u8]) -> Result<(), HostError<I::Error>> {
    let mut out = heapless::Vec::<u8, 24>::new();
    out.extend_from_slice(data)
        .map_err(|_| HostError::Protocol)?;
    out.extend_from_slice(&crc16(data).to_le_bytes())
        .map_err(|_| HostError::Protocol)?;
    bus.write(crate::ADDRESS, &out)
        .await
        .map_err(HostError::Bus)
}
pub async fn publish<I: I2c>(bus: &mut I, m: &Metadata) -> Result<(), HostError<I::Error>> {
    let bytes = m.encode().map_err(|_| HostError::Protocol)?;
    let mut begin = [0; 13];
    begin[0] = BEGIN;
    begin[1..3].copy_from_slice(&(bytes.len() as u16).to_le_bytes());
    begin[3..5].copy_from_slice(&crc16(&bytes).to_le_bytes());
    begin[5..9].copy_from_slice(&m.session.to_le_bytes());
    begin[9..13].copy_from_slice(&m.generation.to_le_bytes());
    write(bus, &begin).await?;
    for (i, chunk) in bytes.chunks(CHUNK).enumerate() {
        let mut b = heapless::Vec::<u8, 18>::new();
        b.extend_from_slice(&[DATA, i as u8])
            .map_err(|_| HostError::Protocol)?;
        b.extend_from_slice(chunk)
            .map_err(|_| HostError::Protocol)?;
        write(bus, &b).await?;
    }
    let mut end = [0; 9];
    end[0] = COMMIT;
    end[1..5].copy_from_slice(&m.session.to_le_bytes());
    end[5..9].copy_from_slice(&m.generation.to_le_bytes());
    write(bus, &end).await?;
    let mut reply = [0; 24];
    bus.write_read(crate::ADDRESS, &[INFO], &mut reply)
        .await
        .map_err(HostError::Bus)?;
    if crc16(&reply[..22]) != u16::from_le_bytes([reply[22], reply[23]]) {
        return Err(HostError::Protocol);
    }
    if reply[0] != VERSION
        || reply[1..5] != m.session.to_le_bytes()
        || reply[5..9] != m.generation.to_le_bytes()
        || reply[9..13] != m.revision.to_le_bytes()
        || reply[13..15] != crc16(&bytes).to_le_bytes()
    {
        return Err(HostError::Readback);
    }
    Ok(())
}
/// Rebind unchanged layout metadata after a normal settings/config generation changes.
/// Avoid retransmitting names and catalogs for each level step or route change.
pub async fn rebind<I: I2c>(
    bus: &mut I,
    old: &Metadata,
    next: &Metadata,
) -> Result<(), HostError<I::Error>> {
    let mut same = next.clone();
    same.generation = old.generation;
    if &same != old {
        return Err(HostError::Protocol);
    }
    let mut packet = [0; 15];
    packet[0] = BIND;
    packet[1..5].copy_from_slice(&next.session.to_le_bytes());
    packet[5..9].copy_from_slice(&next.generation.to_le_bytes());
    packet[9..13].copy_from_slice(&next.revision.to_le_bytes());
    packet[13..15]
        .copy_from_slice(&crc16(&old.encode().map_err(|_| HostError::Protocol)?).to_le_bytes());
    write(bus, &packet).await?;
    let mut reply = [0; 24];
    bus.write_read(crate::ADDRESS, &[INFO], &mut reply)
        .await
        .map_err(HostError::Bus)?;
    if crc16(&reply[..22]) != u16::from_le_bytes([reply[22], reply[23]]) {
        return Err(HostError::Protocol);
    }
    if reply[0] != VERSION
        || reply[1..5] != next.session.to_le_bytes()
        || reply[5..9] != next.generation.to_le_bytes()
        || reply[9..13] != next.revision.to_le_bytes()
        || reply[13..15] != crc16(&next.encode().map_err(|_| HostError::Protocol)?).to_le_bytes()
    {
        return Err(HostError::Readback);
    }
    Ok(())
}
pub async fn request<I: I2c>(bus: &mut I) -> Result<Option<Packet>, HostError<I::Error>> {
    let mut poll = [0; 4];
    bus.write_read(crate::ADDRESS, &[POLL], &mut poll)
        .await
        .map_err(HostError::Bus)?;
    if crc16(&poll[..2]) != u16::from_le_bytes([poll[2], poll[3]]) {
        return Err(HostError::Protocol);
    }
    let sequence = u16::from_le_bytes([poll[0], poll[1]]);
    if sequence == 0 {
        return Ok(None);
    }
    let mut bytes = [0; REQUEST_BYTES];
    let mut len=56;
    for i in 0..REQUEST_BYTES.div_ceil(16) {
        if i*16>=len {break;}
        let mut reply = [0; 24];
        bus.write_read(crate::ADDRESS, &[REQUEST, i as u8], &mut reply)
            .await
            .map_err(HostError::Bus)?;
        let at = i * 16;
        if i==0 {
            if reply[6+5] as usize>MAX {return Err(HostError::Protocol);}
            len=56+reply[6+5] as usize*27;
        }
        let n = (len - at).min(16);
        if crc16(&reply[..22]) != u16::from_le_bytes([reply[22], reply[23]])
            || reply[0] != i as u8
            || reply[1] != n as u8
            || u16::from_le_bytes([reply[2], reply[3]]) != sequence
            || u16::from_le_bytes([reply[4], reply[5]]) >= 1500
        {
            return Err(HostError::Protocol);
        }
        bytes[at..at + n].copy_from_slice(&reply[6..6 + n]);
    }
    let p = Packet::decode(&bytes).map_err(|_| HostError::Protocol)?;
    if p.sequence != sequence {
        return Err(HostError::Protocol);
    }
    Ok(Some(p))
}
pub async fn result<I: I2c>(
    bus: &mut I,
    session: u32,
    sequence: u16,
    result: u8,
) -> Result<(), HostError<I::Error>> {
    let mut b = [0; 8];
    b[0] = RESULT;
    b[1..5].copy_from_slice(&session.to_le_bytes());
    b[5..7].copy_from_slice(&sequence.to_le_bytes());
    b[7] = result;
    write(bus, &b).await
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{
        boxed::Box,
        task::{Context, Poll, Waker},
    };
    fn run<F: core::future::Future>(future: F) -> F::Output {
        let mut f = Box::pin(future);
        match f.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("unexpected wait"),
        }
    }
    #[test]
    fn alternative_modes_roundtrip_and_admit_only_published_rows() {
        let mut m=metadata();
        let mut modes=crate::mode_catalog::Catalog::new(m.catalog.total()).unwrap();
        modes.add_choice(0,"Standard").unwrap();modes.add_choice(4,"Clear").unwrap();
        modes.insert(4,Row{count:1,stereo_mask:0,used:140}).unwrap();m.modes=Some(modes);
        let bytes=m.encode().unwrap();assert_eq!(Metadata::decode(&bytes),Ok(m.clone()));
        for end in 0..bytes.len(){assert!(Metadata::decode(&bytes[..end]).is_err());}
        let mut bus=bus();run(publish(&mut bus,&m)).unwrap();
        let mut r=Request{ definitions:Default::default(),radio:0,revision:m.revision,layout:m.layout.clone(),confirm_deactivation:false};
        r.layout.mode=4;assert!(bus.target.queue(r.clone(),7,4,5).is_ok());
        let mut target=Target::new();target.metadata=Some(m.clone());r.layout.mode=3;
        assert!(target.queue(r,7,4,5).is_err());
        let mut legacy=m.clone();legacy.modes=None;
        assert_eq!(Metadata::decode(&legacy.encode().unwrap()).unwrap().modes,None);
        let mut bad=bytes.clone();let ext=24+m.layout.entries.len()*2+MAX*13+m.catalog.rows().len()*7;
        bad[ext]=99;assert!(Metadata::decode(&bad).is_err());
        let mut bad=bytes;bad[ext+3+2+"Standard".len()]=1;
        assert!(Metadata::decode(&bad).is_err());
        m.modes.as_mut().unwrap().insert(0,Row{count:1,stereo_mask:0,used:140}).unwrap();
        assert!(m.encode().is_err());
    }
    #[test]
    fn full_definition_request_roundtrips_across_all_chunks_and_detects_corruption() {
        use osrf_mix_layout::{Definition,DefinitionEdit,Settings};
        let mut m=metadata();m.layout.entries.clear();
        for id in 0..16 {m.layout.entries.push(Mix{id,width:Width::Mono,active:id==0}).unwrap();}
        let mut request=Request{definitions:Default::default(),radio:0,revision:m.revision,layout:m.layout.clone(),confirm_deactivation:false};
        for id in 0..16 {
            request.definitions.push(DefinitionEdit{id,before:Definition{name:[b' ';8],settings:Settings::SILENT},after:Definition{name:*b"Vocals  ",settings:Settings{left:0,right:1,gain:-(id as i16)*5,mute:id%2==1}}}).unwrap();
        }
        let packet=Packet{sequence:1,session:m.session,generation:m.generation,request:request.clone()};
        assert_eq!(packet.wire_len(),REQUEST_BYTES);
        let bytes=packet.encode().unwrap();assert_eq!(Packet::decode(&bytes),Ok(packet));
        let mut corrupt=bytes;corrupt[REQUEST_BYTES-3]^=1;assert!(Packet::decode(&corrupt).is_err());
        let mut bus=bus();run(publish(&mut bus,&m)).unwrap();
        bus.target.queue(request.clone(),m.session,m.generation,5).unwrap();
        assert_eq!(run(super::request(&mut bus)).unwrap().unwrap().request,request);
    }
    #[test]
    fn maximum_mode_frame_still_fits_atomic_chunk_bitmap() {
        let mut m=metadata();
        m.layout.entries.clear();
        for id in 0..16 {m.layout.entries.push(Mix{id,width:Width::Mono,active:id==0}).unwrap();}
        let mut catalog=Catalog::new(0,400).unwrap();
        catalog.insert(Row{count:1,stereo_mask:0,used:140}).unwrap();
        for mask in 0..127 {catalog.insert(Row{count:8,stereo_mask:mask,used:300}).unwrap();}
        m.catalog=catalog;
        let mut modes=crate::mode_catalog::Catalog::new(400).unwrap();
        for id in 0..crate::mode_catalog::MAX_MODES as u8 {modes.add_choice(id,"Mode").unwrap();}
        for mask in 0..64 {modes.insert(1,Row{count:8,stereo_mask:mask,used:300}).unwrap();}
        assert!(modes.insert(1,Row{count:8,stereo_mask:64,used:300}).is_err());
        m.modes=Some(modes);
        assert_eq!(m.encode().unwrap().len(),MAX_BYTES);
        let mut bus=bus();run(publish(&mut bus,&m)).unwrap();
        assert_eq!(bus.target.metadata,Some(m));
    }
    fn metadata() -> Metadata {
        let entries = [
            Mix {
                id: 15,
                width: Width::Mono,
                active: true,
            },
            Mix {
                id: 7,
                width: Width::Mono,
                active: false,
            },
        ]
        .into_iter()
        .collect();
        let mut catalog = Catalog::new(0, 303).unwrap();
        catalog
            .insert(Row {
                count: 1,
                stereo_mask: 0,
                used: 140,
            })
            .unwrap();
        catalog
            .insert(Row {
                count: 2,
                stereo_mask: 0,
                used: 280,
            })
            .unwrap();
        Metadata {
            session: 7,
            generation: 4,
            revision: u32::MAX,
            radio: 0,
            available: u16::MAX,
            layout: Layout { mode: 0, entries },
            catalog,
            modes: None,
            names: [[b' '; 8]; 16],
            settings:[osrf_mix_layout::Settings::SILENT;16],
        }
    }
    struct Bus {
        target: Target,
        selected: u8,
        now: u32,
        generation: u32,
        lose_ack: bool,
        reads: usize,
    }
    impl embedded_hal_async::i2c::ErrorType for Bus {
        type Error = core::convert::Infallible;
    }
    impl I2c for Bus {
        async fn transaction(
            &mut self,
            address: u8,
            ops: &mut [embedded_hal_async::i2c::Operation<'_>],
        ) -> Result<(), Self::Error> {
            assert_eq!(address, crate::ADDRESS);
            for op in ops {
                match op {
                    embedded_hal_async::i2c::Operation::Write(b) => {
                        assert!(b.len() <= 24);
                        self.selected = b[0];
                        if !self.lose_ack || b[0] != RESULT {
                            let _ = self.target.write(b, 7, self.generation, self.now).unwrap();
                        }
                    }
                    embedded_hal_async::i2c::Operation::Read(out) => {
                        let (b, n) = self.target.read(self.selected, self.now).unwrap();
                        assert_eq!(n, out.len());
                        out.copy_from_slice(&b[..n]);
                        self.reads += 1;
                    }
                }
            }
            Ok(())
        }
    }
    fn bus() -> Bus {
        Bus {
            target: Target::new(),
            selected: 0,
            now: 5,
            generation: 4,
            lose_ack: false,
            reads: 0,
        }
    }
    fn packet(data: &[u8]) -> heapless::Vec<u8, 24> {
        let mut b = heapless::Vec::from_slice(data).unwrap();
        b.extend_from_slice(&crc16(data).to_le_bytes()).unwrap();
        b
    }
    #[test]
    fn generation_rebind_keeps_catalog_and_ids_and_rejects_changed_payload() {
        let mut bus = bus();
        let old = metadata();
        run(publish(&mut bus, &old)).unwrap();
        bus.generation = 5;
        let mut next = old.clone();
        next.generation = 5;
        run(rebind(&mut bus, &old, &next)).unwrap();
        assert_eq!(bus.target.metadata, Some(next.clone()));
        let mut wrong = next.clone();
        wrong.names[0] = *b"Changed ";
        wrong.generation = 6;
        assert!(run(rebind(&mut bus, &next, &wrong)).is_err());
        assert_eq!(bus.target.metadata, Some(next.clone()));
        run(rebind(&mut bus, &old, &next)).unwrap(); // uncertain ACK is idempotent at the same generation
        assert_eq!(bus.target.metadata, Some(next.clone()));
        let mut request = Request { definitions:Default::default(),
            radio: 0,
            revision: next.revision,
            layout: next.layout,
            confirm_deactivation: false,
        };
        assert!(bus.target.queue(request.clone(), 7, 4, 5).is_err());
        request.layout.entries[1].active = true;
        assert!(bus.target.queue(request, 7, 5, 5).is_ok());
    }
    #[test]
    fn decision_ledger_rejects_old_or_altered_replays_and_wraps_sequences() {
        let m = metadata();
        let p = Packet {
            sequence: 65535,
            session: 7,
            generation: 4,
            request: Request { definitions:Default::default(),
                radio: 0,
                revision: m.revision,
                layout: m.layout,
                confirm_deactivation: false,
            },
        };
        let mut ledger = Ledger::new();
        assert_eq!(ledger.lookup(&p), None);
        ledger.remember(p.clone(), crate::state::ACCEPTED);
        assert_eq!(ledger.lookup(&p), Some(crate::state::ACCEPTED));
        let mut altered = p.clone();
        altered.request.confirm_deactivation = true;
        assert_eq!(ledger.lookup(&altered), Some(crate::state::INVALID));
        let mut next = p.clone();
        next.sequence = 1;
        assert_eq!(ledger.lookup(&next), None);
        ledger.remember(next, crate::state::BUSY);
        assert_eq!(ledger.lookup(&p), Some(crate::state::STALE));
        let mut new_session = p;
        new_session.session = 8;
        assert_eq!(ledger.lookup(&new_session), None);
    }
    #[test]
    fn metadata_and_sixteen_entry_request_round_trip_and_validate_every_truncation() {
        let mut m = metadata();
        for id in (0..16).filter(|id| *id != 7 && *id != 15) {
            m.layout
                .entries
                .push(Mix {
                    id,
                    width: Width::Stereo,
                    active: false,
                })
                .unwrap();
        }
        let bytes = m.encode().unwrap();
        assert_eq!(Metadata::decode(&bytes), Ok(m.clone()));
        for end in 0..bytes.len() {
            assert!(Metadata::decode(&bytes[..end]).is_err());
        }
        let p = Packet {
            sequence: 65535,
            session: 7,
            generation: 4,
            request: Request { definitions:Default::default(),
                radio: 0,
                revision: u32::MAX,
                layout: m.layout.clone(),
                confirm_deactivation: true,
            },
        };
        let bytes = p.encode().unwrap();
        assert_eq!(Packet::decode(&bytes), Ok(p));
        for at in 0..REQUEST_BYTES {
            let mut bad = bytes;
            bad[at] ^= 1;
            assert!(Packet::decode(&bad).is_err());
        }
    }
    #[test]
    fn publishing_and_split_request_reads_are_atomic_and_session_bound() {
        let mut bus = bus();
        let m = metadata();
        run(publish(&mut bus, &m)).unwrap();
        assert_eq!(bus.target.metadata, Some(m.clone()));
        let mut changed = m.layout.clone();
        changed.entries[1].active = true;
        let request = Request { definitions:Default::default(),
            radio: 0,
            revision: m.revision,
            layout: changed,
            confirm_deactivation: false,
        };
        assert!(bus.target.queue(request.clone(), 8, 4, 5).is_err());
        assert!(bus.target.queue(request.clone(), 7, 5, 5).is_err());
        let seq = bus.target.queue(request.clone(), 7, 4, 5).unwrap();
        let p = run(super::request(&mut bus)).unwrap().unwrap();
        assert_eq!(p.sequence, seq);
        assert_eq!(p.request, request);
        assert_eq!(run(super::request(&mut bus)).unwrap(), Some(p)); // reading does not execute or remove it
        bus.lose_ack = true;
        run(result(&mut bus, 7, seq, 0)).unwrap();
        assert!(bus.target.has_request());
        bus.lose_ack = false;
        run(result(&mut bus, 7, seq, 0)).unwrap();
        assert!(!bus.target.has_request());
        assert_eq!(bus.target.ack.unwrap().sequence, seq);
    }
    #[test]
    fn partial_corrupt_or_stale_metadata_cannot_replace_verified_state() {
        let mut bus = bus();
        let m = metadata();
        run(publish(&mut bus, &m)).unwrap();
        let original = bus.target.metadata.clone();
        let b = m.encode().unwrap();
        let mut begin = [0; 13];
        begin[0] = BEGIN;
        begin[1..3].copy_from_slice(&(b.len() as u16).to_le_bytes());
        begin[3..5].copy_from_slice(&crc16(&b).to_le_bytes());
        begin[5..9].copy_from_slice(&7u32.to_le_bytes());
        begin[9..13].copy_from_slice(&4u32.to_le_bytes());
        bus.target.write(&packet(&begin), 7, 4, 5).unwrap().unwrap();
        let mut end = [0; 9];
        end[0] = COMMIT;
        end[1..5].copy_from_slice(&7u32.to_le_bytes());
        end[5..9].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(
            bus.target.write(&packet(&end), 7, 4, 5).unwrap(),
            Err(Error::Incomplete)
        );
        assert_eq!(bus.target.metadata, original);
        let mut stale = m.clone();
        stale.revision -= 1;
        assert!(run(publish(&mut bus, &stale)).is_err());
        assert_eq!(bus.target.metadata, original);
        let mut wrapped = m;
        wrapped.revision = 0;
        run(publish(&mut bus, &wrapped)).unwrap();
        assert_eq!(bus.target.metadata, Some(wrapped));
        bus.target.disconnect();
        assert!(bus.target.metadata.is_none());
    }
    #[test]
    fn unavailable_ids_expired_requests_and_old_reply_chunks_are_refused() {
        let mut bus = bus();
        let m = metadata();
        run(publish(&mut bus, &m)).unwrap();
        let mut request = Request { definitions:Default::default(),
            radio: 0,
            revision: m.revision,
            layout: m.layout.clone(),
            confirm_deactivation: false,
        };
        request.layout.entries[0].id = 16;
        assert!(bus.target.queue(request.clone(), 7, 4, 5).is_err());
        request.layout = m.layout;
        bus.target.queue(request, 7, 4, 5).unwrap();
        bus.now = 2005;
        assert_eq!(run(super::request(&mut bus)), Ok(None));
    }
}
