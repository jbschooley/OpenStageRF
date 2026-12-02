// SPDX-License-Identifier: AGPL-3.0-or-later
//! The operator's pick in the tables: one radio's group and channel, how it is stored, and the
//! lookups the rack and pack screens need (`docs/rf/channel_plan.md` §7).
//!
//! Lookups only.  Nothing here chooses a channel: a [`Selection`] exists because the operator
//! picked it, and a stored one that no longer resolves (the tables were regenerated without that
//! channel) is dropped, never replaced by a neighbour.  [`label_of`] names a
//! frequency for display; the pack uses it for that alone.

use crate::{Group, ProfileTable, TABLES};
use core::fmt;

/// Nothing transmits below 470.000 MHz, edges included (Jacob, 2026-10-14).
pub const FLOOR_KHZ: u32 = 470_000;

/// The lower edge of a carrier of `occupied_khz` centred on `center_khz`.
pub const fn low_edge_khz(center_khz: u32, occupied_khz: u32) -> u32 {
    center_khz.saturating_sub(occupied_khz.div_ceil(2))
}

/// Whether the whole carrier sits at or above [`FLOOR_KHZ`].
pub const fn above_floor(center_khz: u32, occupied_khz: u32) -> bool {
    low_edge_khz(center_khz, occupied_khz) >= FLOOR_KHZ
}

/// Index of the table for `profile` in `region` within [`TABLES`].
pub fn table_index(region: &str, profile: &str) -> Option<u8> {
    TABLES
        .iter()
        .position(|t| t.region == region && t.profile == profile)
        .map(|i| i as u8)
}

/// One radio's pick: a channel of a group of one profile table.  Indices, so it is `Copy` and
/// compares cheaply; [`Selection::new`] is the only way to build one and checks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    table: u8,
    group: u8,
    channel: u8,
}

impl Selection {
    /// Channel `channel` (0-based) of group `group` of table `table` (indices into [`TABLES`],
    /// [`ProfileTable::groups`], [`Group::channels_khz`]).
    pub fn new(table: u8, group: u8, channel: u8) -> Option<Self> {
        let t = TABLES.get(table as usize)?;
        let g = t.groups.get(group as usize)?;
        g.channels_khz.get(channel as usize)?;
        Some(Selection {
            table,
            group,
            channel,
        })
    }

    /// By names: `region`, `profile`, group `group`, channel `channel` (0-based).
    pub fn by_name(region: &str, profile: &str, group: &str, channel: u8) -> Option<Self> {
        let ti = table_index(region, profile)?;
        let gi = TABLES[ti as usize]
            .groups
            .iter()
            .position(|g| g.name == group)?;
        Self::new(ti, gi as u8, channel)
    }

    pub fn table_index(self) -> u8 {
        self.table
    }
    pub fn group_index(self) -> u8 {
        self.group
    }
    /// 0-based within the group; screens show it 1-based.
    pub fn channel_index(self) -> u8 {
        self.channel
    }
    pub fn table(self) -> &'static ProfileTable {
        &TABLES[self.table as usize]
    }
    pub fn group(self) -> &'static Group {
        &self.table().groups[self.group as usize]
    }
    /// The carrier frequency this pick tunes to.
    pub fn khz(self) -> u32 {
        self.group().channels_khz[self.channel as usize]
    }

    /// What to store: `[hash of "region/profile/group", channel kHz]`.  Names and the frequency
    /// rather than indices, so a regenerated table either still has the same channel or the
    /// stored pick no longer resolves; it never lands on a different frequency.
    pub fn to_words(self) -> [u32; 2] {
        let t = self.table();
        [key_hash(t.region, t.profile, self.group().name), self.khz()]
    }

    /// The pick stored by [`Self::to_words`], if this build's tables still have it.
    pub fn from_words(words: [u32; 2]) -> Option<Self> {
        for (ti, t) in TABLES.iter().enumerate() {
            for (gi, g) in t.groups.iter().enumerate() {
                if key_hash(t.region, t.profile, g.name) != words[0] {
                    continue;
                }
                let ci = g.channels_khz.iter().position(|&c| c == words[1])?;
                return Self::new(ti as u8, gi as u8, ci as u8);
            }
        }
        None
    }

    /// `G1 ch1`.
    pub fn label(self) -> Label {
        Label {
            group: self.group().name,
            number: self.channel + 1,
        }
    }
}

/// A channel's name on a screen: group and 1-based channel number, `G1 ch1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Label {
    pub group: &'static str,
    pub number: u8,
}

impl fmt::Display for Label {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.group)?;
        f.write_str(" ch")?;
        write!(f, "{}", self.number)
    }
}

/// The name of `khz` in `table`, for display only: the first group (table order, `G1` first) that
/// has the frequency.  `None` for a frequency the table does not have.
pub fn label_of(table: &ProfileTable, khz: u32) -> Option<Label> {
    table.groups.iter().find_map(|g| {
        g.channels_khz
            .iter()
            .position(|&c| c == khz)
            .map(|i| Label {
                group: g.name,
                number: i as u8 + 1,
            })
    })
}

/// FNV-1a over `region/profile/group`: the stored pick's first word (`Selection::to_words`).
pub fn key_hash(region: &str, profile: &str, group: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    let mut eat = |b: &[u8]| {
        for &x in b {
            h ^= x as u32;
            h = h.wrapping_mul(0x0100_0193);
        }
    };
    eat(region.as_bytes());
    eat(b"/");
    eat(profile.as_bytes());
    eat(b"/");
    eat(group.as_bytes());
    h
}
