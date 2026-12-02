// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]

//! Channel-plan tables for the firmware (`docs/rf/channel_plan.md` §5.1).
//!
//! Groups and channels are calculated on the host computer and passed into the firmware as
//! hard-coded tables; the firmware never runs the coordination engine (Jacob, 2026-10-15).
//! `cargo chanplan generate` (tools/chanplan, on the engine in `core/chanplan`) writes
//! `channel_plans/<set>/<region>/<profile>.toml`, and `build.rs` turns those files into [`TABLES`].
//!
//! **Hardware sets** (`docs/rf/channel_plan.md` §6): the tables avoid the spurs of a rig's own
//! hardware, so they are made per rig.  A build carries one rig's tables, picked by a feature:
//! `hw-teensy-bench` (Teensy 4.1 rack and pack, Si4463 modules; the default when no `hw-*`
//! feature is on), `hw-pico2-bench` (Pico 2 rack and pack, Si4463 modules), `hw-visioncb-bench`
//! (the VisionSOM-RT1176 rack on SoMLabs' VisionCB carrier with one Si4463 module, Teensy 4.x
//! packs) or `hw-product` (RT1176 VisionSOM rack, FG23 radio cards, RT1062 pack).  Two `hw-*` features in one build is
//! a build error.  [`HW_SET`] and [`HW_PLATFORMS`] name what the tables were made for; the
//! `all-sets` feature adds [`all::SETS`] for the host tool.
//!
//! Per radio profile a [`ProfileTable`] holds:
//!
//! * the groups, each a list of channel centres in kHz that can all run at once (a channel is
//!   one radio's carrier frequency; every pair inside a group is compatible): `G1`, `G2`, ...
//!   spread over the whole band, as Shure and Sennheiser groups are, and `C1`, `C2`, ... packed
//!   into a few TV channels;
//! * every channel the groups use, ascending, and the pairs of them two radios of one rack should
//!   not run together ([`Conflict`]), so [`ProfileTable::pair`] answers "may radio A on `a` and
//!   radio B on `b` run together?" with a binary search and no intermodulation math.
//!
//! [`select`] holds the operator's pick of one radio's group and channel, how it is stored, the
//! 470 MHz floor and the display name of a frequency.
//!
//! **Scope**: this is operator-facing data.  The operator picks the
//! group and channel; [`PairAdvice`] is a warning to show, never a reason for the rack to
//! retune or refuse; the pack may show a group/channel name for display, not use the
//! tables as a recovery list.

pub mod select;
pub use select::{label_of, Label, Selection, FLOOR_KHZ};

/// What window a group's channels are spread over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    /// `G<n>`: spread over the whole planning span of the region (470-608 MHz and the duplex
    /// gap), as a Shure or Sennheiser group spans its band.  Numbered by size, largest first.
    Band,
    /// `C<n>`: packed as close together as the guards allow inside one window of a few TV
    /// channels (or one segment without TV channels), for a venue where only part of the band is
    /// clear.  Numbered in frequency order.
    Compact,
}

impl GroupKind {
    /// The name the TOML uses.
    pub const fn label(self) -> &'static str {
        match self {
            GroupKind::Band => "band",
            GroupKind::Compact => "compact",
        }
    }
}

/// One group: channels that can all run at once (any number of racks), so every pair inside it
/// is compatible.  Groups of one kind share no channel; a channel can be in a `G` and a `C` group.
#[derive(Debug, Clone, Copy)]
pub struct Group {
    /// `G1`, `G2`, ... (spread), then `C1`, `C2`, ... (compact).
    pub name: &'static str,
    pub kind: GroupKind,
    /// TV channels the group's carriers sit in (empty for a non-channelised segment).
    pub tv_channels: &'static [u8],
    /// Channel centres, ascending, kHz.
    pub channels_khz: &'static [u32],
}

/// Two channels of a profile that two radios of one rack should not run together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conflict {
    /// Indices into [`ProfileTable::channels_khz`], `a < b`.
    pub a: u8,
    pub b: u8,
    /// The pair's worst margin in kHz (negative): how far the two are from compatible.
    pub margin_khz: i16,
}

/// Advice for two radios of one rack on two channels of the same profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairAdvice {
    /// Both radios on the same channel: allowed, with a warning.
    SameChannel,
    /// Compatible under the table's model.
    Compatible,
    /// Not compatible: warn, with the worst margin in kHz (negative).
    Incompatible { margin_khz: i16 },
    /// At least one frequency is not a channel of this table (entered by hand): not checked.
    NotInTable,
}

/// One radio profile's tables in one region.
#[derive(Debug, Clone, Copy)]
pub struct ProfileTable {
    pub region: &'static str,
    /// The channel-plan profile (`core/chanplan` device name).
    pub profile: &'static str,
    /// The matching `osrf_link_mode::radio` profile, or "" when it has none.
    pub radio_profile: &'static str,
    pub occupied_khz: u32,
    /// The lowest centre the 470 MHz floor allows for this profile, kHz: its widest known edge
    /// (occupied, -30 or -40 dB) at least the edge margin (100 kHz for every built-in) above
    /// 470.000 MHz.  [`ProfileTable::above_floor`] is the check a typed frequency must pass.
    pub lowest_khz: u32,
    /// The spectrum numbers behind the table are not measured on the product radio.
    pub provisional: bool,
    /// Every channel the groups use, ascending, kHz.
    pub channels_khz: &'static [u32],
    pub groups: &'static [Group],
    /// Sorted by `(a, b)`.
    pub incompatible: &'static [Conflict],
}

impl ProfileTable {
    /// Whether a carrier of this profile centred on `khz` keeps its widest known edge, with the
    /// margin, at or above 470.000 MHz (the -40 dB skirt rule, Jacob 2026-10-16).
    pub const fn above_floor(&self, khz: u32) -> bool {
        khz >= self.lowest_khz
    }

    /// Index of a channel in [`Self::channels_khz`].
    pub fn channel_index(&self, khz: u32) -> Option<usize> {
        self.channels_khz.binary_search(&khz).ok()
    }

    /// The group named `name`.
    pub fn group(&self, name: &str) -> Option<&'static Group> {
        self.groups.iter().find(|g| g.name == name)
    }

    /// Advice for one radio on `a_khz` and the other on `b_khz` (order does not matter).
    pub fn pair(&self, a_khz: u32, b_khz: u32) -> PairAdvice {
        if a_khz == b_khz {
            return PairAdvice::SameChannel;
        }
        let (Some(a), Some(b)) = (self.channel_index(a_khz), self.channel_index(b_khz)) else {
            return PairAdvice::NotInTable;
        };
        let key = (a.min(b) as u8, a.max(b) as u8);
        match self.incompatible.binary_search_by(|c| (c.a, c.b).cmp(&key)) {
            Ok(i) => PairAdvice::Incompatible {
                margin_khz: self.incompatible[i].margin_khz,
            },
            Err(_) => PairAdvice::Compatible,
        }
    }
}

// Generated by build.rs from channel_plans/<set>/<region>/<profile>.toml, for the hardware set
// this build carries (the `hw-<set>` feature, `teensy_bench` when none is on):
//   HW_SET: &str, the set's name.
//   HW_PLATFORMS: &[&str], the platforms whose spurs the set's tables avoid.
//   TABLES: &[ProfileTable], sorted by (region, profile).
//   REGIONS: &[&str], the region directories, sorted.
include!(concat!(env!("OUT_DIR"), "/tables_generated.rs"));

/// One hardware set's tables (the `all-sets` feature, for the host tool and the tests).
#[derive(Debug, Clone, Copy)]
pub struct HwTables {
    pub name: &'static str,
    pub platforms: &'static [&'static str],
    pub regions: &'static [&'static str],
    pub tables: &'static [ProfileTable],
}

impl HwTables {
    /// The table for `profile` in `region`.
    pub fn table(&self, region: &str, profile: &str) -> Option<&'static ProfileTable> {
        self.tables
            .iter()
            .find(|t| t.region == region && t.profile == profile)
    }
}

/// Every hardware set's tables, sorted by set name: `SETS`.  Not in firmware builds (one set
/// each, [`TABLES`]).
#[cfg(any(test, feature = "all-sets"))]
pub mod all {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/all_sets_generated.rs"));

    /// The set named `name`.
    pub fn set(name: &str) -> Option<&'static HwTables> {
        SETS.iter().find(|s| s.name == name)
    }
}

/// The table for `profile` in `region`.
pub fn table(region: &str, profile: &str) -> Option<&'static ProfileTable> {
    TABLES
        .iter()
        .find(|t| t.region == region && t.profile == profile)
}

// The flash estimate `cargo chanplan` prints (tools/chanplan `render::firmware_bytes`) assumes
// these sizes on a 32-bit target.
#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(core::mem::size_of::<ProfileTable>() == 60);
    assert!(core::mem::size_of::<Group>() == 28);
    assert!(core::mem::size_of::<Conflict>() == 4);
};

#[cfg(test)]
mod tests;
