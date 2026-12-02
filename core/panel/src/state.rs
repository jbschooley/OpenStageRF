// SPDX-License-Identifier: AGPL-3.0-or-later
//! Semantic rack state. Metadata uses the existing atomic chunk/commit transport;
//! telemetry is small CRC-protected deltas. Navigation and drafts never cross I2C.
use crate::rack::{
    Radio, Slot as SlotView, View as RackView, Width, MAX_INPUTS, MAX_MIXES, MAX_SLOTS, NO_INPUT,
};
use crate::{
    crc16,
    host::{Host, HostError},
    rack::Route,
    Error, Panel,
};
use embedded_hal_async::i2c::I2c;

pub const INFO: u8 = 0x30;
pub const REQUEST: u8 = 0x31;
pub const METERS: u8 = 0x32;
/// A [`METERS`] message at this offset carries the mix strips' levels after their master gain,
/// (left, right) per strip in strip order, instead of input levels (configuration schema 6).
pub const MIX_LEVELS_OFFSET: usize = 0x80;
/// The configuration schema of mix level meters ([`MIX_LEVELS_OFFSET`]): 5 (the channel-plan
/// registers, [`crate::chanplan::SCHEMA`]) plus those meters.
pub const MIX_METERS_SCHEMA: u8 = 6;
/// The configuration schema this panel reports (INFO byte 19): mix level meters
/// ([`MIX_METERS_SCHEMA`]) plus the system-settings registers ([`crate::system::SCHEMA`]) with
/// the staged-update prompt ([`crate::system::UPDATE_SCHEMA`]) and the Updating screen
/// ([`crate::system::PROGRESS_SCHEMA`]) and the RF switches ([`crate::system::RF_SCHEMA`]) and its
/// own firmware identity in the system INFO reply ([`crate::system::IDENT_SCHEMA`]).
pub const SCHEMA: u8 = crate::system::IDENT_SCHEMA;
const _: () = assert!(MIX_METERS_SCHEMA > crate::chanplan::SCHEMA && crate::system::SCHEMA > MIX_METERS_SCHEMA && SCHEMA > crate::system::RF_SCHEMA);
pub const RESULT: u8 = 0x33;
pub const POLL: u8 = 0x34;
pub const CONFIG_BYTES: usize = 496;
pub const REPLY_BYTES: usize = 24;
pub const ACCEPTED: u8 = 0;
pub const BUSY: u8 = 1;
pub const STALE: u8 = 2;
pub const INVALID: u8 = 3;

#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.panel_encode")]
#[inline(never)]
pub fn encode(view: &RackView, khz: u32) -> Result<[u8; CONFIG_BYTES], Error> {
    let mut out = [0; CONFIG_BYTES];
    out[0] = 4;
    out[8] = view.master_supported as u8;
    out[9] = view.name_supported as u8;
    out[1] = view.mixes.len() as u8;
    out[2] = view.slots.len() as u8;
    out[3] = view.channels();
    out[4..8].copy_from_slice(&khz.to_le_bytes());
    for (i, width) in view.mixes.iter().enumerate() {
        let at = 16 + i * 16;
        out[at] = if *width == Width::Mono { 1 } else { 2 };
        out[at + 1] = view.routes[i].0;
        out[at + 2] = view.routes[i].1;
        out[at + 3] = view.mix_ids[i];
        out[at + 4..at + 12].copy_from_slice(&view.labels[i]);
    }
    for (i, slot) in view.slots.iter().enumerate() {
        let at = 272 + i * 16;
        out[at] = slot.first;
        out[at + 1] = slot.channels;
        out[at + 2] = match slot.lock {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
        for (n, ch) in slot.name.chars().take(12).enumerate() {
            out[at + 4 + n] = if ch.is_ascii_graphic() || ch == ' ' {
                ch as u8
            } else {
                b'?'
            };
            out[at + 3] = n as u8 + 1;
        }
    }
    for (i, &(gain, mute)) in view.masters.iter().enumerate() {
        out[16 + i * 16 + 12..16 + i * 16 + 14].copy_from_slice(&gain.to_le_bytes());
        out[16 + i * 16 + 14] = mute as u8;
    }
    out[10] = view.radios.len() as u8;
    for (i, r) in view.radios.iter().enumerate() {
        let at = 400 + i * 48;
        out[at] = r.first;
        out[at + 1] = r.count;
        out[at + 2] = r.frequency_editable as u8;
        out[at + 4..at + 8].copy_from_slice(&r.khz.to_le_bytes());
        out[at + 8..at + 12].copy_from_slice(&r.min_khz.to_le_bytes());
        out[at + 12..at + 16].copy_from_slice(&r.max_khz.to_le_bytes());
        out[at + 16..at + 18].copy_from_slice(&r.step_khz.to_le_bytes());
        out[at + 18..at + 20].copy_from_slice(&r.channel.unwrap_or(0).to_le_bytes());
        out[at + 20..at + 20 + r.group.len()].copy_from_slice(r.group.as_bytes());
        out[at + 28..at + 28 + r.profile.len()].copy_from_slice(r.profile.as_bytes());
    }
    decode(&out)?;
    Ok(out)
}

#[cfg_attr(feature = "cold-ocram", link_section = ".osrf_cold.panel_decode")]
#[inline(never)]
pub fn decode(bytes: &[u8]) -> Result<(RackView, u32), Error> {
    if bytes.len() < 240
        || !matches!(bytes[0], 2 | 3 | 4)
        || (bytes[0] >= 3
            && (bytes.len() < if bytes[0] == 4 { CONFIG_BYTES } else { 272 }
                || bytes[8] > 1
                || bytes[9] > 1))
        || (bytes[0] < 4 && bytes[1] > 8)
        || bytes[1] as usize > MAX_MIXES
        || bytes[2] as usize > MAX_SLOTS
        || bytes[3] as usize > MAX_INPUTS
    {
        return Err(Error::Format);
    }
    let mut view = RackView::empty();
    let modern = bytes[0] == 4;
    if bytes[0] >= 3 {
        view.master_supported = bytes[8] == 1;
        view.name_supported = bytes[9] == 1;
        for i in 0..if modern { MAX_MIXES } else { 8 } {
            let at = if modern {
                16 + i * 16 + 12
            } else {
                240 + i * 3
            };
            let gain = i16::from_le_bytes(bytes[at..at + 2].try_into().unwrap());
            if !(-900..=100).contains(&gain) || bytes[at + 2] > 1 {
                return Err(Error::Format);
            }
            view.masters[i] = (gain, bytes[at + 2] == 1);
        }
    }
    let mut channels = 0u8;
    for i in 0..bytes[2] as usize {
        let at = if modern { 272 } else { 112 } + i * 16;
        let count = bytes[at + 1];
        let len = bytes[at + 3] as usize;
        if bytes[at] != channels
            || count == 0
            || channels as usize + count as usize > MAX_INPUTS
            || len > 12
            || bytes[at + 2] > 2
        {
            return Err(Error::Format);
        }
        let mut name = heapless::String::new();
        for &b in &bytes[at + 4..at + 4 + len] {
            if !(32..=126).contains(&b) {
                return Err(Error::Format);
            }
            name.push(b as char).map_err(|_| Error::Format)?;
        }
        view.slots
            .push(SlotView {
                first: channels,
                channels: count,
                name,
                lock: match bytes[at + 2] {
                    1 => Some(false),
                    2 => Some(true),
                    _ => None,
                },
            })
            .map_err(|_| Error::Format)?;
        channels += count;
    }
    if channels != bytes[3] {
        return Err(Error::Format);
    }
    for i in 0..bytes[1] as usize {
        let at = 16 + i * if modern { 16 } else { 12 };
        let width = match bytes[at] {
            1 => Width::Mono,
            2 => Width::Stereo,
            _ => return Err(Error::Format),
        };
        view.mixes.push(width).map_err(|_| Error::Format)?;
        let (l, r) = (bytes[at + 1], bytes[at + 2]);
        if [l, r].iter().any(|&ch| ch != NO_INPUT && ch >= channels) {
            return Err(Error::Format);
        }
        if !bytes[at + 4..at + 12]
            .iter()
            .all(|b| (32..=126).contains(b))
        {
            return Err(Error::Format);
        }
        view.routes[i] = (l, r);
        view.mix_ids[i] = bytes[at + 3];
        if view.name_supported
            && (view.mix_ids[i] == 0
                || view.mix_ids[i] > 63
                || view.mix_ids[..i].contains(&view.mix_ids[i]))
        {
            return Err(Error::Format);
        }
        view.labels[i].copy_from_slice(&bytes[at + 4..at + 12]);
    }
    if modern {
        if bytes[10] > 2 {
            return Err(Error::Format);
        }
        let mut first = 0;
        for i in 0..bytes[10] as usize {
            let at = 400 + i * 48;
            let mut r = Radio::new(
                bytes[at],
                bytes[at + 1],
                u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()),
            );
            if r.first != first
                || r.count == 0
                || r.first as usize + r.count as usize > view.mixes.len()
                || bytes[at + 2] > 1
            {
                return Err(Error::Format);
            }
            first += r.count;
            r.frequency_editable = bytes[at + 2] == 1;
            r.min_khz = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap());
            r.max_khz = u32::from_le_bytes(bytes[at + 12..at + 16].try_into().unwrap());
            r.step_khz = u16::from_le_bytes(bytes[at + 16..at + 18].try_into().unwrap());
            if r.frequency_editable
                && (r.min_khz > r.max_khz
                    || r.khz < r.min_khz
                    || r.khz > r.max_khz
                    || r.step_khz == 0)
            {
                return Err(Error::Format);
            }
            let channel = u16::from_le_bytes(bytes[at + 18..at + 20].try_into().unwrap());
            r.channel = (channel != 0).then_some(channel);
            for (src, dst) in [(&bytes[at + 20..at + 28], 0), (&bytes[at + 28..at + 48], 1)] {
                let n = src.iter().position(|&b| b == 0).unwrap_or(src.len());
                if src[..n].iter().any(|b| !(32..=126).contains(b))
                    || src[n..].iter().any(|&b| b != 0)
                {
                    return Err(Error::Format);
                }
                let text = core::str::from_utf8(&src[..n]).map_err(|_| Error::Format)?;
                if dst == 0 {
                    r.group.push_str(text).map_err(|_| Error::Format)?;
                } else {
                    r.profile.push_str(text).map_err(|_| Error::Format)?;
                }
            }
            if r.group.is_empty() != r.channel.is_none() {
                return Err(Error::Format);
            }
            view.radios.push(r).map_err(|_| Error::Format)?;
        }
        if bytes[10] != 0 && first as usize != view.mixes.len() {
            return Err(Error::Format);
        }
    }
    Ok((view, u32::from_le_bytes(bytes[4..8].try_into().unwrap())))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub sequence: u16,
    pub session: u32,
    pub generation: u32,
    pub route: Route,
    pub age_ms: u16,
    pub master: Option<(i16, bool)>,
    pub name: Option<[u8; 8]>,
    pub radio: Option<(u8, u32)>,
    /// With `radio`: the operator picked channel `radio.1` of group `group` (an index into the
    /// rack's [`crate::chanplan::Plan`]) rather than typing a frequency (request type 4).
    pub group: Option<u8>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ack {
    pub sequence: u16,
    pub result: u8,
}
pub struct Snapshot {
    pub view: RackView,
    pub khz: u32,
    pub adc: u8,
    pub fresh: bool,
    pub session: u32,
    pub generation: u32,
    pub revision: u32,
    pub ack: Option<Ack>,
    pub layout: Option<crate::layouts::Metadata>,
    pub layout_ack: Option<Ack>,
    /// The rack's channel plan (configuration schema 5), when it sent one this session.
    pub plan: Option<crate::chanplan::Plan>,
    /// The rack's system settings (configuration schema 7), when it sent them this session, and
    /// its answer to the last settings request.
    pub system: Option<crate::system::Status>,
    pub system_ack: Option<crate::system::Ack>,
}

/// Resident panel model, including compatibility with the original bench host.
pub struct Target {
    pub layouts: crate::layouts::Target,
    pub chanplan: crate::chanplan::Target,
    pub system: crate::system::Target,
    pub wire: Panel,
    view: Option<RackView>,
    khz: u32,
    adc: u8,
    selected: u8,
    revision: u32,
    last_data: Option<u32>,
    meter_sequence: u16,
    meter_mask: u8,
    pending: Option<(Request, u32)>,
    next_request: u16,
    ack: Option<Ack>,
    rejected: u16,
}
impl Target {
    pub fn has_request(&self) -> bool {
        self.pending.is_some() || self.layouts.has_request() || self.system.has_request()
    }
    pub const fn new() -> Self {
        Self {
            layouts: crate::layouts::Target::new(),
            chanplan: crate::chanplan::Target::new(),
            system: crate::system::Target::new(),
            wire: Panel::new(),
            view: None,
            khz: 0,
            adc: 0,
            selected: 0,
            revision: 0,
            last_data: None,
            meter_sequence: 0,
            meter_mask: 0,
            pending: None,
            next_request: 1,
            ack: None,
            rejected: 0,
        }
    }
    pub fn semantic(&self) -> bool {
        self.wire.page.bytes[0] == 2
    }
    pub fn fresh(&self, now: u32) -> bool {
        self.last_data.is_some_and(|t| now.wrapping_sub(t) < 1000)
    }
    pub fn expire(&mut self, now: u32) {
        self.layouts.expire(now);
        self.system.expire(now);
        self.wire.expire(now);
        if self
            .pending
            .is_some_and(|(_, t)| now.wrapping_sub(t) >= 2000)
        {
            self.pending = None;
        }
    }
    pub fn snapshot(&self, now: u32) -> Option<Snapshot> {
        self.view.as_ref().map(|view| Snapshot {
            view: view.clone(),
            khz: self.khz,
            adc: self.adc,
            fresh: self.fresh(now),
            session: self.wire.page.session(),
            generation: self.wire.page.sequence(),
            revision: self.revision,
            ack: self.ack,
            layout: self.layouts.metadata.as_ref().filter(|m|m.session==self.wire.page.session()&&m.generation==self.wire.page.sequence()).cloned(),
            layout_ack:self.layouts.ack,
            plan: self.chanplan.plan().cloned(),
            system: self.system.status().cloned(),
            system_ack: self.system.ack(),
        })
    }
    pub fn queue_layout(&mut self,request:osrf_mix_layout::Request,session:u32,generation:u32,now:u32)->Result<u16,Error>{
        if !self.fresh(now)||session!=self.wire.page.session()||generation!=self.wire.page.sequence()||self.pending.is_some(){return Err(Error::Sequence);}
        self.layouts.queue(request,session,generation,now)
    }
    pub fn queue(
        &mut self,
        route: Route,
        session: u32,
        generation: u32,
        now: u32,
    ) -> Result<u16, Error> {
        self.queue_patch(route, None, session, generation, now)
    }
    pub fn queue_patch(
        &mut self,
        route: Route,
        master: Option<(i16, bool)>,
        session: u32,
        generation: u32,
        now: u32,
    ) -> Result<u16, Error> {
        self.queue_edit(route, master, None, session, generation, now)
    }
    pub fn queue_name(
        &mut self,
        mix: u8,
        name: [u8; 8],
        session: u32,
        generation: u32,
        now: u32,
    ) -> Result<u16, Error> {
        self.queue_edit(
            Route {
                mix,
                left: NO_INPUT,
                right: NO_INPUT,
            },
            None,
            Some(name),
            session,
            generation,
            now,
        )
    }
    fn queue_edit(
        &mut self,
        route: Route,
        master: Option<(i16, bool)>,
        name: Option<[u8; 8]>,
        session: u32,
        generation: u32,
        now: u32,
    ) -> Result<u16, Error> {
        self.expire(now);
        if !self.semantic()
            || !self.fresh(now)
            || self.pending.is_some() || self.layouts.has_request()
            || session != self.wire.page.session()
            || generation != self.wire.page.sequence()
        {
            return Err(Error::Sequence);
        }
        let view = self.view.as_ref().ok_or(Error::Incomplete)?;
        if route.mix as usize >= view.mixes.len()
            || name.is_some_and(|n| !view.name_supported || !valid_name(&n) || master.is_some())
            || master
                .is_some_and(|(gain, _)| !view.master_supported || !(-900..=100).contains(&gain))
            || [route.left, route.right]
                .iter()
                .any(|&ch| ch != NO_INPUT && ch >= view.channels())
        {
            return Err(Error::Format);
        }
        let seq = self.next_request;
        self.next_request = seq.wrapping_add(1).max(1);
        self.pending = Some((
            Request {
                sequence: seq,
                session,
                generation,
                route,
                age_ms: 0,
                master,
                name,
                radio: None,
                group: None,
            },
            now,
        ));
        Ok(seq)
    }
    pub fn queue_frequency(
        &mut self,
        radio: u8,
        khz: u32,
        session: u32,
        generation: u32,
        now: u32,
    ) -> Result<u16, Error> {
        self.queue_tune(radio, khz, None, session, generation, now)
    }
    /// The operator's pick of channel `khz` in group `group` of the rack's plan: checked against
    /// the plan and the radio's tuning range here, and again by the rack.
    pub fn queue_pick(
        &mut self,
        radio: u8,
        group: u8,
        khz: u32,
        session: u32,
        generation: u32,
        now: u32,
    ) -> Result<u16, Error> {
        if !self.chanplan.plan().is_some_and(|p| {
            p.radio == radio && p.channel_index(group as usize, khz).is_some()
        }) {
            return Err(Error::Format);
        }
        self.queue_tune(radio, khz, Some(group), session, generation, now)
    }
    fn queue_tune(
        &mut self,
        radio: u8,
        khz: u32,
        group: Option<u8>,
        session: u32,
        generation: u32,
        now: u32,
    ) -> Result<u16, Error> {
        self.expire(now);
        if !self.semantic()
            || !self.fresh(now)
            || self.pending.is_some() || self.layouts.has_request()
            || session != self.wire.page.session()
            || generation != self.wire.page.sequence()
        {
            return Err(Error::Sequence);
        }
        if !self
            .view
            .as_ref()
            .is_some_and(|v| valid_radio(v, (radio, khz)))
        {
            return Err(Error::Format);
        }
        let sequence = self.next_request;
        self.next_request = sequence.wrapping_add(1).max(1);
        self.pending = Some((
            Request {
                sequence,
                session,
                generation,
                route: Route {
                    mix: 0,
                    left: NO_INPUT,
                    right: NO_INPUT,
                },
                age_ms: 0,
                master: None,
                name: None,
                radio: Some((radio, khz)),
                group,
            },
            now,
        ));
        Ok(sequence)
    }
    pub fn write(&mut self, bytes: &[u8], now: u32) -> Result<bool, Error> {
        let result = self.write_inner(bytes, now);
        if result.is_err() {
            self.rejected = self.rejected.wrapping_add(1);
        }
        result
    }
    fn write_inner(&mut self, bytes: &[u8], now: u32) -> Result<bool, Error> {
        self.expire(now);
        if let Some(result)=self.layouts.write(bytes,self.wire.page.session(),self.wire.page.sequence(),now){
            self.selected=bytes[0];
            if result.as_ref().is_ok_and(|changed|*changed){self.revision=self.revision.wrapping_add(1);}
            return result;
        }
        if let Some(result) = self.chanplan.write(bytes) {
            if !self.semantic() {
                return Err(Error::Sequence);
            }
            self.selected = bytes[0];
            if result.as_ref().is_ok_and(|kept| *kept) {
                self.revision = self.revision.wrapping_add(1);
            }
            return result;
        }
        if let Some(result) = self.system.write(bytes) {
            if !self.semantic() {
                return Err(Error::Sequence);
            }
            self.selected = bytes[0];
            if result.as_ref().is_ok_and(|changed| *changed) {
                self.revision = self.revision.wrapping_add(1);
            }
            return result;
        }
        if matches!(bytes, [INFO] | [REQUEST] | [POLL]) {
            self.selected = bytes[0];
            return Ok(false);
        }
        self.selected = 0;
        if matches!(bytes.first(), Some(&METERS) | Some(&RESULT)) {
            let data = checked(bytes)?;
            if !self.semantic()
                || data.len() < 5
                || u32::from_le_bytes(data[1..5].try_into().unwrap()) != self.wire.page.session()
            {
                return Err(Error::Sequence);
            }
            if data[0] == RESULT {
                if data.len() != 8 || data[7] > INVALID {
                    return Err(Error::Format);
                }
                let seq = u16::from_le_bytes(data[5..7].try_into().unwrap());
                if self.pending.is_some_and(|(r, _)| r.sequence == seq) {
                    self.pending = None;
                    self.ack = Some(Ack {
                        sequence: seq,
                        result: data[7],
                    });
                    self.revision = self.revision.wrapping_add(1);
                }
                return Ok(true);
            }
            if data.len() < 14 {
                return Err(Error::Format);
            }
            let generation = u32::from_le_bytes(data[5..9].try_into().unwrap());
            let seq = u16::from_le_bytes(data[9..11].try_into().unwrap());
            let (offset, count, adc) = (data[11] as usize, data[12] as usize, data[13]);
            let view = self.view.as_mut().ok_or(Error::Incomplete)?;
            if generation != self.wire.page.sequence() || seq == 0 {
                return Err(Error::Sequence);
            }
            let mixes = offset == MIX_LEVELS_OFFSET;
            if mixes {
                if count != 2 * view.mixes.len()
                    || count == 0
                    || count > 16
                    || data.len() != 14 + count
                    || adc > 2
                    || data[14..].iter().any(|x| *x > 100)
                {
                    return Err(Error::Format);
                }
            } else if !matches!(offset, 0 | 16)
                || (count == 0 && (offset != 0 || view.channels() != 0))
                || count > 16
                || offset + count > view.channels() as usize
                || data.len() != 14 + count
                || adc > 2
                || data[14..].iter().any(|x| *x > 100)
            {
                return Err(Error::Format);
            }
            let delta = seq.wrapping_sub(self.meter_sequence);
            if delta >= 0x8000 {
                return Err(Error::Sequence);
            }
            if delta != 0 {
                self.meter_mask = 0;
                self.meter_sequence = seq;
            }
            let mask = if mixes { 0x80 } else { 1 << (offset / 16) };
            if self.meter_mask & mask != 0 {
                return Ok(false);
            }
            self.meter_mask |= mask;
            if mixes {
                for (l, pair) in view.mix_levels.iter_mut().zip(data[14..].chunks_exact(2)) {
                    *l = (pair[0], pair[1]);
                }
                view.mix_metered = true;
            } else {
                view.levels[offset..offset + count].copy_from_slice(&data[14..]);
            }
            self.adc = adc;
            self.last_data = Some(now);
            self.revision = self.revision.wrapping_add(1);
            return Ok(true);
        }
        let old_session = self.wire.page.session();
        let committed = self.wire.write(bytes, now)?;
        if committed {
            if self.semantic() {
                let (mut view, khz) = decode(&self.wire.page.bytes[16..])?;
                if old_session == self.wire.page.session() {
                    if let Some(old) = &self.view {
                        view.levels = old.levels;
                        view.mix_levels = old.mix_levels;
                        view.mix_metered = old.mix_metered;
                    }
                } else {
                    self.layouts.disconnect();
                    self.chanplan.disconnect();
                    self.system.disconnect();
                    self.pending = None;
                    self.ack = None;
                }
                self.view = Some(view);
                self.khz = khz;
                self.last_data = Some(now);
                self.meter_sequence = 0;
                self.meter_mask = 0;
            } else {
                self.view = None;
                self.chanplan.disconnect();
                self.system.disconnect();
                self.pending = None;
                self.ack = None;
            }
            self.revision = self.revision.wrapping_add(1);
        }
        Ok(committed)
    }
    /// Returns a fixed buffer plus the selected protocol's actual reply length.
    pub fn read(&mut self, now: u32) -> ([u8; REPLY_BYTES], usize) {
        self.expire(now);
        if let Some(reply)=self.layouts.read(self.selected,now){return reply;}
        if self.selected == crate::chanplan::INFO {
            return (self.chanplan.info(), 24);
        }
        if let Some(reply) = self.system.read(self.selected) {
            return (reply, 24);
        }
        let mut out = [0; REPLY_BYTES];
        if self.selected == POLL {
            let seq = self.pending.map_or(0, |(r, _)| r.sequence);
            out[..2].copy_from_slice(&seq.to_le_bytes());
            let crc = crc16(&out[..2]);
            out[2..4].copy_from_slice(&crc.to_le_bytes());
            return (out, 4);
        } else if self.selected == INFO {
            out[..4].copy_from_slice(b"OSPS");
            out[4] = 2;
            out[5] = self.semantic() as u8;
            out[6..10].copy_from_slice(&self.wire.page.session().to_le_bytes());
            out[10..14].copy_from_slice(&self.wire.page.sequence().to_le_bytes());
            out[14..16].copy_from_slice(&self.meter_sequence.to_le_bytes());
            out[16..18].copy_from_slice(&self.rejected.to_le_bytes());
            out[18] = self.fresh(now) as u8;
            // maximum configuration schema; legacy v2 hosts ignore this byte.  5: schema 4 plus
            // the channel-plan registers (`chanplan`); 6: plus mix level meters
            // (`MIX_LEVELS_OFFSET`); hosts that need 4 accept 4 or more.
            out[19] = SCHEMA;
            out[20] = crate::layouts::VERSION; // optional independent layout extension
            out[21] = crate::mode_catalog::VERSION; // optional alternative-mode catalogs
        } else if self.selected == REQUEST {
            if let Some((r, at)) = self.pending {
                out[..2].copy_from_slice(&r.sequence.to_le_bytes());
                out[2..6].copy_from_slice(&r.session.to_le_bytes());
                out[6..10].copy_from_slice(&r.generation.to_le_bytes());
                out[10] = r.route.mix;
                out[11] = r.route.left;
                out[12] = r.route.right;
                out[13..15].copy_from_slice(&(now.wrapping_sub(at) as u16).to_le_bytes());
                if let Some((radio, khz)) = r.radio {
                    out[15] = if r.group.is_some() { 4 } else { 3 };
                    out[16] = radio;
                    out[17..21].copy_from_slice(&khz.to_le_bytes());
                    out[21] = r.group.unwrap_or(0);
                } else if let Some(name) = r.name {
                    out[15] = 2;
                    out[16..22].copy_from_slice(&osrf_mix_label::to_air(&name));
                } else if let Some((gain, mute)) = r.master {
                    out[15] = 1;
                    out[16..18].copy_from_slice(&gain.to_le_bytes());
                    out[18] = mute as u8;
                }
            }
        } else {
            out[..16].copy_from_slice(&self.wire.read(now));
            return (out, 16);
        }
        let crc = crc16(&out[..22]);
        out[22..].copy_from_slice(&crc.to_le_bytes());
        (out, 24)
    }
}

fn valid_radio(v: &RackView, (radio, khz): (u8, u32)) -> bool {
    v.radios
        .get(radio as usize)
        .is_some_and(|r| r.frequency_editable && (r.min_khz..=r.max_khz).contains(&khz))
}
fn valid_name(name: &[u8; 8]) -> bool {
    core::str::from_utf8(name)
        .ok()
        .is_some_and(|s| osrf_mix_label::check(s).is_ok())
}
fn checked(bytes: &[u8]) -> Result<&[u8], Error> {
    if bytes.len() < 3 {
        return Err(Error::Format);
    }
    let n = bytes.len() - 2;
    if crc16(&bytes[..n]) != u16::from_le_bytes(bytes[n..].try_into().unwrap()) {
        return Err(Error::Checksum);
    }
    Ok(&bytes[..n])
}
fn packet(op: u8, payload: &[u8]) -> ([u8; 32], usize) {
    assert!(payload.len() <= 29);
    let mut out = [0; 32];
    out[0] = op;
    out[1..1 + payload.len()].copy_from_slice(payload);
    let n = 1 + payload.len();
    let crc = crc16(&out[..n]);
    out[n..n + 2].copy_from_slice(&crc.to_le_bytes());
    (out, n + 2)
}

pub struct Peer {
    pub host: Host,
    pub session: u32,
}
impl Peer {
    pub fn new(session: u32) -> Self {
        Self {
            host: Host::new(session),
            session,
        }
    }
    async fn read<I: I2c>(bus: &mut I, reg: u8) -> Result<[u8; 24], HostError<I::Error>> {
        let mut out = [0; 24];
        bus.write_read(crate::ADDRESS, &[reg], &mut out)
            .await
            .map_err(HostError::Bus)?;
        checked(&out).map_err(|_| HostError::Protocol)?;
        Ok(out)
    }
    pub async fn info<I: I2c>(bus: &mut I) -> Result<(u32, u32, u16), HostError<I::Error>> {
        Self::info_with_frame(bus, &mut [0; 24]).await
    }
    /// Same INFO transaction and validation, retaining the received bytes for diagnostics.
    /// A failed frame is never accepted as peer state.
    pub async fn info_with_frame<I: I2c>(
        bus: &mut I,
        out: &mut [u8; 24],
    ) -> Result<(u32, u32, u16), HostError<I::Error>> {
        bus.write_read(crate::ADDRESS, &[INFO], out)
            .await
            .map_err(HostError::Bus)?;
        checked(out).map_err(|_| HostError::Protocol)?;
        if &out[..4] != b"OSPS" || out[4] != 2 {
            return Err(HostError::Protocol);
        }
        Ok((
            u32::from_le_bytes(out[6..10].try_into().unwrap()),
            u32::from_le_bytes(out[10..14].try_into().unwrap()),
            u16::from_le_bytes(out[16..18].try_into().unwrap()),
        ))
    }
    pub async fn config<I: I2c>(
        &self,
        bus: &mut I,
        bytes: &[u8; CONFIG_BYTES],
        generation: u32,
    ) -> Result<(), HostError<I::Error>> {
        let mut info = [0; 24];
        Self::info_with_frame(bus, &mut info).await?;
        if bytes[0] >= 4 && info[19] < 4 {
            return Err(HostError::Protocol);
        }
        let mut page = self.host.page(generation);
        page.bytes[0] = 2;
        page.bytes[1] = 0;
        page.bytes[16..16 + CONFIG_BYTES].copy_from_slice(bytes);
        self.host.publish(bus, &page).await
    }
    pub async fn meters<I: I2c>(
        &self,
        bus: &mut I,
        generation: u32,
        sequence: u16,
        adc: u8,
        levels: &[u8],
    ) -> Result<(), HostError<I::Error>> {
        if levels.len() > MAX_INPUTS || sequence == 0 || adc > 2 || levels.iter().any(|x| *x > 100)
        {
            return Err(HostError::Protocol);
        }
        for offset in (0..levels.len().max(1)).step_by(16) {
            let values = &levels[offset..(offset + 16).min(levels.len())];
            let mut data = [0; 29];
            data[..4].copy_from_slice(&self.session.to_le_bytes());
            data[4..8].copy_from_slice(&generation.to_le_bytes());
            data[8..10].copy_from_slice(&sequence.to_le_bytes());
            data[10] = offset as u8;
            data[11] = values.len() as u8;
            data[12] = adc;
            data[13..13 + values.len()].copy_from_slice(values);
            let (p, n) = packet(METERS, &data[..13 + values.len()]);
            bus.write(crate::ADDRESS, &p[..n])
                .await
                .map_err(HostError::Bus)?;
        }
        Ok(())
    }
    /// The mix strips' levels after their master gain, (left, right) per strip (a panel that
    /// reports [`SCHEMA`] 6 or more), with the sequence of the input levels sent with them.
    pub async fn mix_meters<I: I2c>(
        &self,
        bus: &mut I,
        generation: u32,
        sequence: u16,
        adc: u8,
        levels: &[(u8, u8)],
    ) -> Result<(), HostError<I::Error>> {
        if levels.is_empty()
            || levels.len() > 8
            || sequence == 0
            || adc > 2
            || levels.iter().any(|(l, r)| *l > 100 || *r > 100)
        {
            return Err(HostError::Protocol);
        }
        let mut data = [0; 29];
        data[..4].copy_from_slice(&self.session.to_le_bytes());
        data[4..8].copy_from_slice(&generation.to_le_bytes());
        data[8..10].copy_from_slice(&sequence.to_le_bytes());
        data[10] = MIX_LEVELS_OFFSET as u8;
        data[11] = 2 * levels.len() as u8;
        data[12] = adc;
        for (k, (l, r)) in levels.iter().enumerate() {
            data[13 + 2 * k] = *l;
            data[14 + 2 * k] = *r;
        }
        let (p, n) = packet(METERS, &data[..13 + 2 * levels.len()]);
        bus.write(crate::ADDRESS, &p[..n])
            .await
            .map_err(HostError::Bus)?;
        Ok(())
    }
    pub async fn request<I: I2c>(
        &self,
        bus: &mut I,
    ) -> Result<Option<Request>, HostError<I::Error>> {
        // Poll only a sequence+CRC while idle. Navigation is entirely local, so
        // the full command is read only when Apply has queued one.
        let mut pending = [0; 4];
        bus.write_read(crate::ADDRESS, &[POLL], &mut pending)
            .await
            .map_err(HostError::Bus)?;
        checked(&pending).map_err(|_| HostError::Protocol)?;
        if pending[..2] == [0, 0] {
            return Ok(None);
        }
        let out = Self::read(bus, REQUEST).await?;
        let seq = u16::from_le_bytes(out[..2].try_into().unwrap());
        if seq == 0 {
            return Ok(None);
        }
        let r = Request {
            sequence: seq,
            session: u32::from_le_bytes(out[2..6].try_into().unwrap()),
            generation: u32::from_le_bytes(out[6..10].try_into().unwrap()),
            route: Route {
                mix: out[10],
                left: out[11],
                right: out[12],
            },
            age_ms: u16::from_le_bytes(out[13..15].try_into().unwrap()),
            master: match (out[15], out[18]) {
                (0, 0) | (2, _) | (3, _) | (4, _) => None,
                (1, mute @ 0..=1) => Some((
                    i16::from_le_bytes(out[16..18].try_into().unwrap()),
                    mute == 1,
                )),
                _ => return Err(HostError::Protocol),
            },
            radio: matches!(out[15], 3 | 4)
                .then(|| (out[16], u32::from_le_bytes(out[17..21].try_into().unwrap()))),
            group: (out[15] == 4).then_some(out[21]),
            name: (out[15] == 2).then(|| osrf_mix_label::from_air(out[16..22].try_into().unwrap())),
        };
        if r.session != self.session || r.age_ms >= 2000 {
            return Err(HostError::Protocol);
        }
        Ok(Some(r))
    }
    pub async fn ack<I: I2c>(
        &self,
        bus: &mut I,
        sequence: u16,
        result: u8,
    ) -> Result<(), HostError<I::Error>> {
        if result > INVALID {
            return Err(HostError::Protocol);
        }
        let mut data = [0; 7];
        data[..4].copy_from_slice(&self.session.to_le_bytes());
        data[4..6].copy_from_slice(&sequence.to_le_bytes());
        data[6] = result;
        let (p, n) = packet(RESULT, &data);
        bus.write(crate::ADDRESS, &p[..n])
            .await
            .map_err(HostError::Bus)
    }
}

/// Record a decision before ACK, so a lost ACK cannot execute an Apply twice.
pub struct Ledger {
    last: Option<(u16, u8)>,
}
impl Ledger {
    pub const fn new() -> Self {
        Self { last: None }
    }
    pub fn decide(
        &mut self,
        r: Request,
        generation: u32,
        fresh: bool,
        view: &RackView,
        apply: impl FnOnce(Route) -> bool,
    ) -> u8 {
        self.decide_patch(r, generation, fresh, view, |route, master| {
            master.is_none() && apply(route)
        })
    }
    pub fn decide_patch(
        &mut self,
        r: Request,
        generation: u32,
        fresh: bool,
        view: &RackView,
        apply: impl FnOnce(Route, Option<(i16, bool)>) -> bool,
    ) -> u8 {
        self.decide_edit(r, generation, fresh, view, |route, master, name| {
            name.is_none() && apply(route, master)
        })
    }
    pub fn decide_edit(
        &mut self,
        r: Request,
        generation: u32,
        fresh: bool,
        view: &RackView,
        apply: impl FnOnce(Route, Option<(i16, bool)>, Option<[u8; 8]>) -> bool,
    ) -> u8 {
        self.decide_all(r, generation, fresh, view, |route, master, name, radio| {
            radio.is_none() && apply(route, master, name)
        })
    }
    pub fn decide_all(
        &mut self,
        r: Request,
        generation: u32,
        fresh: bool,
        view: &RackView,
        apply: impl FnOnce(Route, Option<(i16, bool)>, Option<[u8; 8]>, Option<(u8, u32)>) -> bool,
    ) -> u8 {
        self.decide_any(r, generation, fresh, view, |route, master, name, radio, group| {
            group.is_none() && apply(route, master, name, radio)
        })
    }
    /// As [`Self::decide_all`], with a channel pick's group (an index into the plan the host
    /// sent) beside its radio and frequency; `apply` checks the group against the host's table.
    pub fn decide_any(
        &mut self,
        r: Request,
        generation: u32,
        fresh: bool,
        view: &RackView,
        apply: impl FnOnce(
            Route,
            Option<(i16, bool)>,
            Option<[u8; 8]>,
            Option<(u8, u32)>,
            Option<u8>,
        ) -> bool,
    ) -> u8 {
        if let Some((seq, result)) = self.last {
            let delta = r.sequence.wrapping_sub(seq);
            if delta == 0 {
                return result;
            }
            if delta >= 0x8000 {
                return INVALID;
            }
        }
        let result = if !fresh || r.generation != generation || r.age_ms >= 2000 {
            STALE
        } else if (r.group.is_some() && r.radio.is_none())
            || r
            .radio
            .is_some_and(|p| !valid_radio(view, p) || r.master.is_some() || r.name.is_some())
            || r.route.mix as usize >= view.mixes.len()
            || r.name
                .is_some_and(|n| !view.name_supported || !valid_name(&n) || r.master.is_some())
            || r.master
                .is_some_and(|(gain, _)| !view.master_supported || !(-900..=100).contains(&gain))
            || [r.route.left, r.route.right]
                .iter()
                .any(|&ch| ch != NO_INPUT && ch >= view.channels())
        {
            INVALID
        } else if apply(r.route, r.master, r.name, r.radio, r.group) {
            ACCEPTED
        } else {
            BUSY
        };
        self.last = Some((r.sequence, result));
        result
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    #[test]
    fn sixteen_mix_two_radio_metadata_roundtrip_and_frequency_commands() {
        let mut v = view();
        v.mixes.clear();
        v.name_supported = true;
        for i in 0..16 {
            v.mixes
                .push(if i % 2 == 0 {
                    Width::Mono
                } else {
                    Width::Stereo
                })
                .unwrap();
            v.labels[i] = *b"Mix name";
            v.mix_ids[i] = i as u8 + 1;
            v.routes[i] = (0, 1);
            v.masters[i] = (-(i as i16) * 10, i % 3 == 0);
        }
        for (first, khz) in [(0, 471552), (8, 486912)] {
            let mut r = Radio::new(first, 8, khz);
            r.frequency_editable = true;
            r.min_khz = 471000;
            r.max_khz = 607000;
            r.step_khz = 25;
            r.group.push_str("G1").unwrap();
            r.channel = Some(2);
            r.profile.push_str("Standard").unwrap();
            v.radios.push(r).unwrap();
        }
        let data = encode(&v, 471552).unwrap();
        assert_eq!(decode(&data).unwrap().0, v);
        let mut b = bus();
        let peer = Peer::new(7);
        run(peer.config(&mut b, &data, 1)).unwrap();
        assert!(b.target.queue_frequency(2, 490000, 7, 1, 100).is_err());
        assert!(b.target.queue_frequency(1, 469000, 7, 1, 100).is_err());
        b.target.queue_frequency(1, 490000, 7, 1, 100).unwrap();
        let request = run(peer.request(&mut b)).unwrap().unwrap();
        assert_eq!(request.radio, Some((1, 490000)));
        let mut ledger = Ledger::new();
        let mut calls = 0;
        assert_eq!(
            ledger.decide_all(request, 1, true, &v, |_, m, n, r| {
                calls += 1;
                assert!(m.is_none() && n.is_none());
                assert_eq!(r, Some((1, 490000)));
                true
            }),
            ACCEPTED
        );
        assert_eq!(
            ledger.decide_all(request, 1, true, &v, |_, _, _, _| panic!(
                "duplicate retune"
            )),
            ACCEPTED
        );
        assert_eq!(calls, 1);
        run(peer.ack(&mut b, request.sequence, ACCEPTED)).unwrap();
        assert_eq!(b.target.snapshot(100).unwrap().view.radios[1].khz, 486912); // ACK != observed
        let mut bad = data;
        bad[448] = 7;
        assert!(decode(&bad).is_err()); // overlapping radio ranges
    }
    #[test]
    fn real_legacy_352_byte_v3_metadata_is_still_accepted() {
        let mut page = crate::Page::new(7, 1);
        page.bytes[0] = 2;
        page.bytes[1] = 0;
        let bytes = &mut page.bytes[16..];
        bytes[0] = 3;
        bytes[1] = 1;
        bytes[2] = 1;
        bytes[3] = 2;
        bytes[4..8].copy_from_slice(&471552u32.to_le_bytes());
        bytes[8] = 1;
        bytes[9] = 1;
        bytes[16..28]
            .copy_from_slice(&[2, 0, 1, 1, b'M', b'i', b'x', b' ', b'6', b'9', b' ', b' ']);
        bytes[112..120].copy_from_slice(&[0, 2, 0, 4, b'A', b'D', b'C', b' ']);
        bytes[240..242].copy_from_slice(&(-120i16).to_le_bytes());
        let mut target = Target::new();
        target.write(&[crate::BEGIN], 100).unwrap();
        for (i, chunk) in page.bytes[..352].chunks(16).enumerate() {
            let mut msg = [0; 18];
            msg[0] = crate::DATA;
            msg[1] = i as u8;
            msg[2..].copy_from_slice(chunk);
            target.write(&msg, 100).unwrap();
        }
        let crc = crate::crc16(&page.bytes[..352]).to_le_bytes();
        target.write(&[crate::COMMIT, crc[0], crc[1]], 100).unwrap();
        let snapshot = target.snapshot(100).unwrap();
        assert_eq!(snapshot.view.masters[0], (-120, false));
        assert_eq!(snapshot.view.labels[0], *b"Mix 69  ");
        assert_eq!(snapshot.khz, 471552);
    }
    #[test]
    fn rename_wire_roundtrip_capability_validation_and_lost_ack() {
        let mut b = bus();
        let peer = Peer::new(7);
        let mut v = view();
        run(peer.config(&mut b, &encode(&v, 471552).unwrap(), 1)).unwrap();
        assert!(b.target.queue_name(0, *b"Vocals  ", 7, 1, 100).is_err());
        v.name_supported = true;
        v.mix_ids[0] = 7; // position zero need not carry API mix id zero
        run(peer.config(&mut b, &encode(&v, 471552).unwrap(), 2)).unwrap();
        for name in [*b"        ", *b"bad_name"] {
            assert!(b.target.queue_name(0, name, 7, 2, 100).is_err());
        }
        b.target.queue_name(0, *b"Keys-L  ", 7, 2, 100).unwrap();
        let r = run(peer.request(&mut b)).unwrap().unwrap();
        assert_eq!(r.name, Some(*b"Keys-L  "));
        assert_eq!(r.master, None);
        let mut ledger = Ledger::new();
        let mut calls = 0;
        assert_eq!(
            ledger.decide_edit(r, 2, true, &v, |route, master, name| {
                assert_eq!(route.mix, 0);
                assert_eq!(v.mix_ids[route.mix as usize] - 1, 6);
                assert_eq!(master, None);
                assert_eq!(name, Some(*b"Keys-L  "));
                calls += 1;
                true
            }),
            ACCEPTED
        );
        assert_eq!(
            ledger.decide_edit(r, 2, true, &v, |_, _, _| panic!("replayed rename")),
            ACCEPTED
        );
        assert_eq!(calls, 1);
        run(peer.ack(&mut b, r.sequence, ACCEPTED)).unwrap();
        assert_eq!(b.target.snapshot(100).unwrap().view.labels[0], [b' '; 8]);
        // A host incapable of renaming never treats a rename as a route command.
        let mut old = v.clone();
        old.name_supported = false;
        assert_eq!(
            Ledger::new().decide_edit(r, 2, true, &old, |_, _, _| panic!("unsupported")),
            INVALID
        );
        assert_eq!(
            Ledger::new().decide_patch(r, 2, true, &v, |_, _| panic!("legacy route executor")),
            BUSY
        );
    }
    use std::{
        boxed::Box,
        task::{Context, Poll, Waker},
    };
    fn run<F: core::future::Future>(future: F) -> F::Output {
        let mut f = Box::pin(future);
        let mut cx = Context::from_waker(Waker::noop());
        match f.as_mut().poll(&mut cx) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("mock blocks"),
        }
    }
    struct Bus {
        target: Target,
        now: u32,
        max_write: usize,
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
                    embedded_hal_async::i2c::Operation::Write(bytes) => {
                        self.max_write = self.max_write.max(bytes.len());
                        self.target.write(bytes, self.now).unwrap();
                    }
                    embedded_hal_async::i2c::Operation::Read(out) => {
                        let (data, n) = self.target.read(self.now);
                        assert_eq!(out.len(), n);
                        out.copy_from_slice(&data[..n]);
                    }
                }
            }
            Ok(())
        }
    }
    fn view() -> RackView {
        let mut view = RackView::empty();
        view.mixes.push(Width::Stereo).unwrap();
        view.slots
            .push(SlotView {
                first: 0,
                channels: 2,
                name: "Analog".try_into().unwrap(),
                lock: None,
            })
            .unwrap();
        view.routes[0] = (0, 1);
        view
    }
    fn bus() -> Bus {
        Bus {
            target: Target::new(),
            now: 100,
            max_write: 0,
        }
    }
    #[test]
    fn master_patch_roundtrip_validation_dedup_and_legacy_capability() {
        let mut b = bus();
        let p = Peer::new(7);
        let mut v = view();
        v.master_supported = true;
        v.masters[0] = (-60, false);
        run(p.config(&mut b, &encode(&v, 471552).unwrap(), 1)).unwrap();
        assert_eq!(
            b.target.snapshot(100).unwrap().view.masters[0],
            (-60, false)
        );
        let r = Route {
            mix: 0,
            left: 0,
            right: 1,
        };
        assert!(b
            .target
            .queue_patch(r, Some((101, false)), 7, 1, 100)
            .is_err());
        b.target
            .queue_patch(r, Some((-65, true)), 7, 1, 100)
            .unwrap();
        let request = run(p.request(&mut b)).unwrap().unwrap();
        assert_eq!(request.master, Some((-65, true)));
        let mut calls = 0;
        let mut ledger = Ledger::new();
        assert_eq!(
            ledger.decide_patch(request, 1, true, &v, |_, m| {
                calls += 1;
                assert_eq!(m, Some((-65, true)));
                true
            }),
            ACCEPTED
        );
        assert_eq!(
            ledger.decide_patch(request, 1, true, &v, |_, _| panic!(
                "duplicate master write"
            )),
            ACCEPTED
        );
        assert_eq!(calls, 1);
        run(p.ack(&mut b, request.sequence, ACCEPTED)).unwrap();
        assert_eq!(
            b.target.snapshot(100).unwrap().view.masters[0],
            (-60, false)
        ); // ACK is not readback
        let mut legacy = encode(&v, 471552).unwrap();
        legacy[0] = 2;
        for i in 0..v.slots.len() {
            let at = 112 + i * 16;
            let from = 272 + i * 16;
            legacy.copy_within(from..from + 16, at);
        }
        run(p.config(&mut b, &legacy, 2)).unwrap();
        assert!(!b.target.snapshot(100).unwrap().view.master_supported);
        assert!(b
            .target
            .queue_patch(r, Some((0, false)), 7, 2, 100)
            .is_err());
    }
    #[test]
    fn mix_meters_after_the_gain_replace_the_input_meters_on_a_strip() {
        let mut bus = bus();
        let peer = Peer::new(7);
        let cfg = encode(&view(), 471552).unwrap();
        run(Peer::info(&mut bus)).unwrap();
        run(peer.config(&mut bus, &cfg, 1)).unwrap();
        run(peer.meters(&mut bus, 1, 1, 0, &[73, 91])).unwrap();
        let v = bus.target.snapshot(100).unwrap().view;
        assert!(!v.mix_metered);
        assert_eq!(v.mix_level(0), (73, 91), "no mix meters yet: the routed inputs");
        let strips = v.mixes.len();
        let levels: heapless::Vec<(u8, u8), 8> = (0..strips).map(|i| (100, 80 + i as u8)).collect();
        run(peer.mix_meters(&mut bus, 1, 1, 0, &levels)).unwrap();
        let v = bus.target.snapshot(100).unwrap().view;
        assert!(v.mix_metered);
        assert_eq!(v.mix_level(0), (100, 80), "after the gain: clipped left");
        assert_eq!(&v.levels[..2], &[73, 91], "the input meters stay");
    }
    #[test]
    fn semantic_state_meters_and_explicit_command_roundtrip() {
        let mut bus = bus();
        let peer = Peer::new(7);
        let cfg = encode(&view(), 471552).unwrap();
        assert_eq!(run(Peer::info(&mut bus)).unwrap(), (0, 0, 0));
        run(peer.config(&mut bus, &cfg, 1)).unwrap();
        run(peer.meters(&mut bus, 1, 1, 2, &[73, 91])).unwrap();
        let state = bus.target.snapshot(100).unwrap();
        assert_eq!(state.view.routes[0], (0, 1));
        assert_eq!(&state.view.levels[..2], &[73, 91]);
        let seq = bus
            .target
            .queue(
                Route {
                    mix: 0,
                    left: 1,
                    right: 1,
                },
                7,
                1,
                100,
            )
            .unwrap();
        let request = run(peer.request(&mut bus)).unwrap().unwrap();
        assert_eq!(request.sequence, seq);
        let mut calls = 0;
        let mut ledger = Ledger::new();
        let result = ledger.decide(request, 1, true, &state.view, |_| {
            calls += 1;
            true
        });
        assert_eq!(result, ACCEPTED);
        // Lost ACK: exactly the same decision, no second action.
        assert_eq!(
            ledger.decide(request, 1, true, &state.view, |_| {
                calls += 1;
                true
            }),
            ACCEPTED
        );
        assert_eq!(calls, 1);
        run(peer.ack(&mut bus, seq, result)).unwrap();
        assert_eq!(run(peer.request(&mut bus)).unwrap(), None);
        assert_eq!(bus.target.snapshot(100).unwrap().view.routes[0], (0, 1)); // ACK is not readback.
        let mut observed = view();
        observed.routes[0] = (1, 1);
        run(peer.config(&mut bus, &encode(&observed, 471552).unwrap(), 2)).unwrap();
        assert_eq!(bus.target.snapshot(100).unwrap().view.routes[0], (1, 1));
        assert!(bus.max_write <= 32);
    }
    #[test]
    fn crc_partial_commit_and_replay_cannot_change_live_state() {
        let mut bus = bus();
        let peer = Peer::new(7);
        let cfg = encode(&view(), 471552).unwrap();
        run(peer.config(&mut bus, &cfg, 1)).unwrap();
        run(peer.meters(&mut bus, 1, 1, 0, &[20, 30])).unwrap();
        bus.now = 1200;
        run(peer.meters(&mut bus, 1, 1, 0, &[99, 99])).unwrap();
        assert!(!bus.target.fresh(1200));
        assert_eq!(
            &bus.target.snapshot(1200).unwrap().view.levels[..2],
            &[20, 30]
        );
        let before = bus.target.snapshot(1200).unwrap().view;
        assert_eq!(
            bus.target.write(&[METERS, 0, 0], 1200),
            Err(Error::Checksum)
        );
        bus.target.write(&[crate::BEGIN], 1200).unwrap();
        assert_eq!(
            bus.target.write(&[crate::COMMIT, 0, 0], 1200),
            Err(Error::Incomplete)
        );
        assert_eq!(bus.target.snapshot(1200).unwrap().view, before);
        assert!(bus
            .target
            .queue(
                Route {
                    mix: 0,
                    left: 0,
                    right: 1
                },
                7,
                1,
                1200
            )
            .is_err());
    }
    #[test]
    fn stale_busy_invalid_and_new_session_never_auto_apply() {
        let view = view();
        let mut ledger = Ledger::new();
        let mut r = Request {
            sequence: 1,
            session: 7,
            generation: 1,
            route: Route {
                mix: 0,
                left: 0,
                right: 1,
            },
            age_ms: 0,
            master: None,
            name: None,
            radio: None,
            group: None,
        };
        assert_eq!(ledger.decide(r, 2, true, &view, |_| panic!("stale")), STALE);
        r.sequence = 2;
        r.generation = 2;
        assert_eq!(ledger.decide(r, 2, true, &view, |_| false), BUSY);
        assert_eq!(
            ledger.decide(r, 2, true, &view, |_| panic!("busy retry")),
            BUSY
        );
        r.sequence = 3;
        r.route.left = 32;
        assert_eq!(
            ledger.decide(r, 2, true, &view, |_| panic!("invalid")),
            INVALID
        );
        let mut bus = bus();
        let peer = Peer::new(7);
        let cfg = encode(&view, 471552).unwrap();
        run(peer.config(&mut bus, &cfg, 1)).unwrap();
        bus.target
            .queue(
                Route {
                    mix: 0,
                    left: 0,
                    right: 1,
                },
                7,
                1,
                100,
            )
            .unwrap();
        run(Peer::new(8).config(&mut bus, &cfg, 1)).unwrap();
        assert!(bus.target.pending.is_none());
        assert!(bus
            .target
            .queue(
                Route {
                    mix: 0,
                    left: 0,
                    right: 1
                },
                7,
                1,
                100
            )
            .is_err());
    }
    #[test]
    fn maximum_channel_telemetry_and_metadata_fit_bounds() {
        let mut view = view();
        view.slots[0].channels = 32;
        let mut bus = bus();
        let peer = Peer::new(7);
        run(peer.config(&mut bus, &encode(&view, 471552).unwrap(), 1)).unwrap();
        run(peer.meters(&mut bus, 1, 1, 1, &[100; 32])).unwrap();
        assert_eq!(bus.target.snapshot(100).unwrap().view.levels, [100; 32]);
        assert_eq!(bus.max_write, 32);
        view.slots[0].channels = 33;
        assert!(encode(&view, 471552).is_err());
    }
    #[test]
    fn local_ui_stages_without_host_traffic_and_waits_for_observed_apply() {
        let mut bus = bus();
        let peer = Peer::new(7);
        let mut observed = view();
        run(peer.config(&mut bus, &encode(&observed, 471552).unwrap(), 1)).unwrap();
        let mut ui = crate::rack::Ui::new();
        ui.observe(bus.target.snapshot(100).unwrap().view);
        ui.input(5, true);
        ui.input(0x89, true);
        ui.input(2, true); // Input field below Name
        ui.input(5, true);
        ui.input(2, true);
        assert_eq!(ui.input(5, true), None); // Off selected locally, no host command.
        assert!(!bus.target.has_request());
        let crate::rack::Command::Settings { route, .. } = ui.input(6, true).unwrap() else {
            panic!("expected settings");
        };
        bus.target.queue(route, 7, 1, 100).unwrap();
        ui.submitted(true);
        let request = run(peer.request(&mut bus)).unwrap().unwrap();
        let before = observed.clone();
        let result = Ledger::new().decide(request, 1, true, &before, |r| {
            observed.routes[r.mix as usize] = (r.left, r.right);
            true
        });
        run(peer.ack(&mut bus, request.sequence, result)).unwrap();
        ui.observe(bus.target.snapshot(100).unwrap().view);
        assert!(ui.awaiting()); // Queued/ACK is not successful device readback.
        run(peer.config(&mut bus, &encode(&observed, 471552).unwrap(), 2)).unwrap();
        ui.observe(bus.target.snapshot(100).unwrap().view);
        assert!(!ui.awaiting());
        assert_eq!(ui.view.routes[0], (NO_INPUT, NO_INPUT));
    }
    #[test]
    fn original_bench_host_remains_compatible() {
        let mut bus = bus();
        let mut host = Host::new(9);
        let mut page = host.page(1);
        page.set_row(0, 0xffff, "Legacy rack").unwrap();
        run(host.publish(&mut bus, &page)).unwrap();
        assert!(!bus.target.semantic());
        assert!(bus.target.snapshot(100).is_none());
        bus.target.wire.input(5, 100);
        let event = run(host.poll(&mut bus)).unwrap().unwrap();
        assert_eq!(event.code, 5);
        run(host.ack(&mut bus, event.sequence)).unwrap();
        assert_eq!(run(host.poll(&mut bus)).unwrap(), None);
    }
    #[test]
    fn telemetry_sequence_and_request_expiry_survive_clock_wrap() {
        let mut bus = bus();
        let peer = Peer::new(7);
        bus.now = u32::MAX - 50;
        run(peer.config(&mut bus, &encode(&view(), 471552).unwrap(), 1)).unwrap();
        bus.target.meter_sequence = u16::MAX - 1;
        run(peer.meters(&mut bus, 1, u16::MAX, 0, &[10, 20])).unwrap();
        bus.target
            .queue(
                Route {
                    mix: 0,
                    left: 0,
                    right: 1,
                },
                7,
                1,
                bus.now,
            )
            .unwrap();
        bus.now = 25;
        run(peer.meters(&mut bus, 1, 1, 0, &[30, 40])).unwrap();
        assert_eq!(bus.target.meter_sequence, 1);
        assert!(bus.target.fresh(bus.now));
        assert_eq!(run(peer.request(&mut bus)).unwrap().unwrap().age_ms, 76);
        bus.now = 1949;
        assert_eq!(run(peer.request(&mut bus)).unwrap(), None);
    }
    #[test]
    fn channel_plan_transfer_pick_request_and_decision() {
        let mut v = view();
        let mut r = Radio::new(0, 1, 471552);
        r.frequency_editable = true;
        r.min_khz = 470650;
        r.max_khz = 607350;
        r.step_khz = 25;
        v.radios.push(r).unwrap();
        let mut b = bus();
        let peer = Peer::new(7);
        let mut info = [0; 24];
        run(Peer::info_with_frame(&mut b, &mut info)).unwrap();
        assert!(info[19] >= crate::chanplan::SCHEMA);
        // a plan before the semantic page is refused
        let plan = crate::chanplan::tests::sample();
        let bytes = plan.encode().unwrap();
        let mut first = std::vec![crate::chanplan::DATA, 0, bytes.len() as u8, 0];
        first.extend_from_slice(&crc16(&bytes).to_le_bytes());
        first.extend_from_slice(&bytes[..16]);
        let k = crc16(&first).to_le_bytes();
        first.extend_from_slice(&k);
        assert_eq!(b.target.write(&first, 100), Err(Error::Sequence));
        run(peer.config(&mut b, &encode(&v, 471552).unwrap(), 1)).unwrap();
        // no plan: a pick cannot be queued
        assert_eq!(b.target.queue_pick(0, 0, 471750, 7, 1, 100), Err(Error::Format));
        run(crate::chanplan::publish(&mut b, &plan)).unwrap();
        assert_eq!(b.target.snapshot(100).unwrap().plan, Some(plan.clone()));
        assert!(b.max_write <= 32);
        // not a channel of the group, another radio, a group past the end
        assert_eq!(b.target.queue_pick(0, 0, 477750, 7, 1, 100), Err(Error::Format));
        assert_eq!(b.target.queue_pick(1, 0, 471750, 7, 1, 100), Err(Error::Format));
        assert_eq!(b.target.queue_pick(0, 2, 471750, 7, 1, 100), Err(Error::Format));
        let seq = b.target.queue_pick(0, 1, 487350, 7, 1, 100).unwrap();
        let request = run(peer.request(&mut b)).unwrap().unwrap();
        assert_eq!(request.sequence, seq);
        assert_eq!((request.radio, request.group), (Some((0, 487350)), Some(1)));
        // decide_all (a host without picks) refuses a pick without acting
        assert_eq!(
            Ledger::new().decide_all(request, 1, true, &v, |_, _, _, _| panic!("no pick support")),
            BUSY
        );
        let mut ledger = Ledger::new();
        let mut calls = 0;
        assert_eq!(
            ledger.decide_any(request, 1, true, &v, |_, m, n, radio, group| {
                calls += 1;
                assert!(m.is_none() && n.is_none());
                assert_eq!((radio, group), (Some((0, 487350)), Some(1)));
                true
            }),
            ACCEPTED
        );
        assert_eq!(ledger.decide_any(request, 1, true, &v, |_, _, _, _, _| panic!("twice")), ACCEPTED);
        assert_eq!(calls, 1);
        // a pick outside the radio's tuning range is invalid before the host's table is asked
        let mut low = request;
        low.sequence += 1;
        low.radio = Some((0, 470_000));
        assert_eq!(ledger.decide_any(low, 1, true, &v, |_, _, _, _, _| panic!("range")), INVALID);
        // a typed frequency still decodes as type 3, without a group
        run(peer.ack(&mut b, seq, ACCEPTED)).unwrap();
        b.target.queue_frequency(0, 471775, 7, 1, 100).unwrap();
        let typed = run(peer.request(&mut b)).unwrap().unwrap();
        assert_eq!((typed.radio, typed.group), (Some((0, 471775)), None));
        // a new host session drops the plan
        let peer2 = Peer::new(8);
        run(peer2.config(&mut b, &encode(&v, 471552).unwrap(), 1)).unwrap();
        assert_eq!(b.target.snapshot(100).unwrap().plan, None);
    }
}