// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded operator-visible mode names and exact alternative-mode admission rows.
//! The current mode's rows stay in the legacy layout catalog.
use crate::Error;
use heapless::{String, Vec};
use osrf_mix_layout::{Admission, Layout, Mix, Row, Usage, Width};
pub const VERSION: u8 = 2;
pub const MAX_MODES: usize = 7;
pub const MAX_ROWS: usize = 64;
pub const MAX_BYTES: usize = 3 + MAX_MODES * 18 + MAX_ROWS * 8;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: u8,
    pub label: String<16>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeRow {
    pub mode: u8,
    pub row: Row,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Catalog {
    total: u32,
    choices: Vec<Choice, MAX_MODES>,
    rows: Vec<ModeRow, MAX_ROWS>,
}
impl Catalog {
    pub fn new(total: u32) -> Result<Self, Error> {
        if total == 0 {
            return Err(Error::Format);
        }
        Ok(Self {
            total,
            choices: Vec::new(),
            rows: Vec::new(),
        })
    }
    pub fn choices(&self) -> &[Choice] {
        &self.choices
    }
    pub fn total(&self) -> u32 {
        self.total
    }
    pub fn rows(&self) -> &[ModeRow] {
        &self.rows
    }
    pub fn add_choice(&mut self, id: u8, label: &str) -> Result<(), Error> {
        if label.is_empty()
            || !label.bytes().all(|b| (32..=126).contains(&b))
            || self.choices.iter().any(|c| c.id == id)
        {
            return Err(Error::Format);
        }
        self.choices
            .push(Choice {
                id,
                label: label.try_into().map_err(|_| Error::Format)?,
            })
            .map_err(|_| Error::Format)
    }
    pub fn insert(&mut self, mode: u8, row: Row) -> Result<(), Error> {
        if !self.choices.iter().any(|c| c.id == mode)
            || row.count == 0
            || row.count > 16
            || (row.stereo_mask as u32 >> row.count) != 0
            || row.used > self.total
            || self.rows.iter().any(|r| {
                r.mode == mode && r.row.count == row.count && r.row.stereo_mask == row.stereo_mask
            })
        {
            return Err(Error::Format);
        }
        self.rows
            .push(ModeRow { mode, row })
            .map_err(|_| Error::Format)
    }
    pub fn encode(&self, out: &mut Vec<u8, { crate::layouts::MAX_BYTES }>) -> Result<(), Error> {
        out.extend_from_slice(&[VERSION, self.choices.len() as u8, self.rows.len() as u8])
            .map_err(|_| Error::Format)?;
        for c in &self.choices {
            let mut bytes = [0u8; 18];
            bytes[0] = c.id;
            bytes[1] = c.label.len() as u8;
            bytes[2..2 + c.label.len()].copy_from_slice(c.label.as_bytes());
            out.extend_from_slice(&bytes).map_err(|_| Error::Format)?;
        }
        for r in &self.rows {
            out.extend_from_slice(&[r.mode, r.row.count])
                .map_err(|_| Error::Format)?;
            out.extend_from_slice(&r.row.stereo_mask.to_le_bytes())
                .map_err(|_| Error::Format)?;
            out.extend_from_slice(&r.row.used.to_le_bytes())
                .map_err(|_| Error::Format)?;
        }
        Ok(())
    }
    pub fn decode(bytes: &[u8], total: u32) -> Result<Self, Error> {
        if bytes.len() < 3
            || bytes[0] != VERSION
            || bytes[1] == 0
            || bytes[1] as usize > MAX_MODES
            || bytes[2] as usize > MAX_ROWS
            || bytes.len() != 3 + bytes[1] as usize * 18 + bytes[2] as usize * 8
        {
            return Err(Error::Format);
        }
        let mut out = Self::new(total)?;
        let mut at = 3;
        for _ in 0..bytes[1] {
            let len = bytes[at + 1] as usize;
            if len == 0 || len > 16 || bytes[at + 2 + len..at + 18].iter().any(|b| *b != 0) {
                return Err(Error::Format);
            }
            out.add_choice(
                bytes[at],
                core::str::from_utf8(&bytes[at + 2..at + 2 + len]).map_err(|_| Error::Format)?,
            )?;
            at += 18;
        }
        for _ in 0..bytes[2] {
            out.insert(
                bytes[at],
                Row {
                    count: bytes[at + 1],
                    stereo_mask: u16::from_le_bytes(bytes[at + 2..at + 4].try_into().unwrap()),
                    used: u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()),
                },
            )?;
            at += 8;
        }
        Ok(out)
    }
}
impl Admission for Catalog {
    fn unit_capacity(&self, mode: u8) -> u16 {
        self.rows.iter().filter(|r| r.mode == mode)
            .map(|r| r.row.count as u16 + r.row.stereo_mask.count_ones() as u16).max().unwrap_or(0)
    }
    fn usage(&self, mode: u8, entries: &[Mix]) -> Result<Usage, osrf_mix_layout::Error> {
        use osrf_mix_layout::Error as E;
        if !self.choices.iter().any(|c| c.id == mode) {
            return Err(E::Unavailable);
        }
        Layout {
            mode,
            entries: entries.try_into().map_err(|_| E::Invalid)?,
        }
        .validate()?;
        let mut count = 0;
        let mut mask = 0;
        for m in entries.iter().filter(|m| m.active) {
            if m.width == Width::Stereo {
                mask |= 1 << count;
            }
            count += 1;
        }
        self.rows
            .iter()
            .find(|r| r.mode == mode && r.row.count == count && r.row.stereo_mask == mask)
            .map(|r| Usage {
                used: r.row.used,
                total: self.total,
            })
            .ok_or(E::NoProfile)
    }
}
