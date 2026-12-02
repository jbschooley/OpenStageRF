// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reads the compiled tables back.  These checks use no planning code; the full comparison
//! against the engine is `compiled_firmware_tables_match_the_engine` in tools/chanplan.

use super::*;

/// Built-in OpenStageRF guard between two carriers' occupied edges (`core/chanplan`
/// `OSRF_GUARDS.tx_tx`).  Two carriers make no product that lands on a third of ours, so for a
/// pair the engine's only term is this spacing.
const TX_TX_KHZ: u32 = 300;

/// Every table of every hardware set (`all::SETS`), with its set's name.
fn every() -> impl Iterator<Item = (&'static str, &'static ProfileTable)> {
    all::SETS
        .iter()
        .flat_map(|h| h.tables.iter().map(move |t| (h.name, t)))
}

/// The table of `profile` in `region` in the set that runs it.
fn lookup(set: &str, region: &str, profile: &str) -> &'static ProfileTable {
    all::set(set)
        .and_then(|h| h.table(region, profile))
        .unwrap_or_else(|| panic!("{set} {region} {profile}"))
}

/// Each set carries the profiles its radios run, once per region; the bench sets the Si4463
/// ones, the product set the FG23 ones (`fg23_2g2m` has no table there: no channel of its 3.2 MHz
/// skirt fits between the 3.072 MHz BCLK lines).  A build without a `hw-*` feature carries the
/// bench Teensy set.
#[test]
fn every_profile_is_present_once() {
    let names = ["pico2_bench", "product", "teensy_bench", "visioncb_bench"];
    assert_eq!(all::SETS.len(), names.len());
    for (h, n) in all::SETS.iter().zip(names) {
        assert_eq!(h.name, n);
    }
    for (set, profiles) in [
        (
            "teensy_bench",
            &["si4463_dual_gapless", "si4463_narrow"][..],
        ),
        ("pico2_bench", &["si4463_dual_gapless", "si4463_narrow"][..]),
        (
            "visioncb_bench",
            &["si4463_dual_gapless", "si4463_narrow"][..],
        ),
        (
            "product",
            &["fg23_2g1m", "fg23_4g1m", "fg23_4g1n", "fg23_4g2m"][..],
        ),
    ] {
        let h = all::set(set).unwrap();
        assert_eq!(h.regions, &["us_part15", "us_part74_part15"]);
        assert_eq!(h.tables.len(), 2 * profiles.len(), "{set}");
        for region in h.regions {
            for name in profiles {
                assert_eq!(
                    h.tables
                        .iter()
                        .filter(|t| t.region == *region && t.profile == *name)
                        .count(),
                    1,
                    "{set} {region} {name}"
                );
            }
        }
    }
    assert!(all::set("product")
        .unwrap()
        .table("us_part15", "fg23_2g2m")
        .is_none());
    assert_eq!(HW_SET, "teensy_bench");
    assert_eq!(
        HW_PLATFORMS,
        &["teensy41_rack", "teensy41_pack", "si4463_module"]
    );
    assert_eq!(all::set(HW_SET).unwrap().tables.len(), TABLES.len());
    assert_eq!(REGIONS, &["us_part15", "us_part74_part15"]);
}

/// Jacob, 2026-10-16: the 470 MHz floor holds at the -40 dB skirt plus a 100 kHz margin, so no
/// channel's widest edge is within 100 kHz of 470.000 MHz.  The first channel is then the first
/// candidate clear of the set's hardware lines (2026-10-18): on the bench Teensy, BCLK x153 at
/// 470.016 MHz pushes the 1.3 MHz carrier from 470.750 to 470.850.
#[test]
fn first_channels_keep_the_40db_skirt_above_470() {
    for region in REGIONS {
        for (set, profile, mask40_khz, first) in [
            ("teensy_bench", "si4463_dual_gapless", 1300, 470_850),
            ("teensy_bench", "si4463_narrow", 900, 470_650),
            ("pico2_bench", "si4463_dual_gapless", 1300, 471_000),
            ("visioncb_bench", "si4463_dual_gapless", 1300, 471_000),
            ("visioncb_bench", "si4463_narrow", 900, 470_800),
            ("product", "fg23_4g1m", 2050, 471_375),
            ("product", "fg23_4g1n", 1350, 471_025),
            ("product", "fg23_4g2m", 2525, 471_625),
            ("product", "fg23_2g1m", 2400, 471_550),
        ] {
            let t = lookup(set, region, profile);
            // us_part15 (the searches in the other region may start a little higher)
            if *region == "us_part15" {
                assert_eq!(t.channels_khz[0], first, "{set} {region} {profile}");
            }
            assert!(t.channels_khz[0] >= first, "{set} {region} {profile}");
            for &c in t.channels_khz {
                assert!(c - mask40_khz / 2 - 100 >= 470_000, "{profile} {c}");
            }
        }
    }
    assert_eq!(
        table("us_part15", "si4463_dual_gapless").map(|t| t.radio_profile),
        Some("si4463_dual_1m")
    );
    assert!(table("us_part15", "nonesuch").is_none());
}

#[test]
fn a_known_group_reads_back() {
    // the bench Teensy's G1 (the build's own set)
    let t = table("us_part15", "si4463_dual_gapless").unwrap();
    let g = t.group("G1").unwrap();
    assert_eq!(g.kind, GroupKind::Band);
    assert_eq!(g.tv_channels, &[14, 18, 20, 22]);
    assert_eq!(
        g.channels_khz,
        &[472_000, 475_250, 495_400, 511_350, 523_150]
    );
    assert_eq!(t.occupied_khz, 1300);
}

/// The declared widths of the radio modes (`docs/ui/RADIO_CODEC_UI.md` §1.1 on ui-demo,
/// OpenStageRF-Hardware radio_modes_ship_plan.md, zg28_bench.md §18): 4-level 1 Mb/s 1.3 MHz
/// (narrow PHY) or 2.05 MHz (High quality PHY), 4-level 2 Mb/s 2.45 MHz, 2-level 1 Mb/s 2.3 MHz.
#[test]
fn tables_use_the_declared_widths() {
    for region in REGIONS {
        for (set, profile, khz) in [
            ("teensy_bench", "si4463_dual_gapless", 1300),
            ("pico2_bench", "si4463_dual_gapless", 1300),
            ("visioncb_bench", "si4463_dual_gapless", 1300),
            ("product", "fg23_4g1m", 2050),
            ("product", "fg23_4g1n", 1300),
            ("product", "fg23_4g2m", 2450),
            ("product", "fg23_2g1m", 2300),
        ] {
            assert_eq!(lookup(set, region, profile).occupied_khz, khz);
        }
    }
}

#[test]
fn groups_are_numbered_and_spread_over_the_band() {
    for (_, t) in every() {
        // Spread groups G1.. first, then compact groups C1.., each kind numbered from 1.
        let spread = t
            .groups
            .iter()
            .filter(|g| g.kind == GroupKind::Band)
            .count();
        assert!(spread > 0 && spread < t.groups.len(), "{}", t.profile);
        for (k, g) in t.groups.iter().enumerate() {
            let (kind, letter, n, min) = if k < spread {
                (GroupKind::Band, 'G', k + 1, 4)
            } else {
                (GroupKind::Compact, 'C', k + 1 - spread, 2)
            };
            let mut b = [0u8; 8];
            let mut w = Buf(&mut b, 0);
            core::fmt::Write::write_fmt(&mut w, format_args!("{letter}{n}")).unwrap();
            assert_eq!(g.name, w.as_str());
            assert_eq!(g.kind, kind);
            assert!(g.channels_khz.len() >= min, "{} {}", t.profile, g.name);
        }
        // Within a kind no channel is in two groups.
        for kind in [GroupKind::Band, GroupKind::Compact] {
            let mut seen = [0u32; 256];
            let mut n = 0;
            for g in t.groups.iter().filter(|g| g.kind == kind) {
                for &c in g.channels_khz {
                    assert!(!seen[..n].contains(&c), "{} {} {c}", t.profile, g.name);
                    seen[n] = c;
                    n += 1;
                }
            }
        }
        // A compact group sits inside four TV channels (24 MHz).
        for g in t.groups.iter().filter(|g| g.kind == GroupKind::Compact) {
            let (lo, hi) = (g.channels_khz[0], g.channels_khz[g.channels_khz.len() - 1]);
            assert!(hi - lo < 24_000, "{} {}", t.profile, g.name);
        }
        // The largest group reaches near both ends of what the radio can tune in the band.
        let g1 = t.groups[0].channels_khz;
        let (lo, hi) = (g1[0], g1[g1.len() - 1]);
        let (bottom, top) = if t.profile.starts_with("si4463") {
            (470_000, 525_000)
        } else if t.profile == "fg23_2g2m" {
            (557_000, 663_000)
        } else {
            (470_000, 663_000)
        };
        let slack = (top - bottom) / 10;
        assert!(lo - bottom <= slack && top - hi <= slack, "{}", t.profile);
    }
}

#[test]
fn group_channels_are_table_channels_and_ascending() {
    for (_, t) in every() {
        assert!(t.channels_khz.windows(2).all(|w| w[0] < w[1]));
        for g in t.groups {
            assert!(!g.channels_khz.is_empty(), "{} {}", t.profile, g.name);
            assert!(g.channels_khz.windows(2).all(|w| w[0] < w[1]));
            for &c in g.channels_khz {
                assert!(t.channel_index(c).is_some(), "{} {} {c}", t.profile, g.name);
            }
        }
        for c in t.incompatible {
            assert!(c.a < c.b && (c.b as usize) < t.channels_khz.len());
            assert!(c.margin_khz < 0);
        }
    }
}

#[test]
fn no_edge_below_470_mhz_and_inside_the_band() {
    for (_, t) in every() {
        for &c in t.channels_khz {
            let lo = c - t.occupied_khz.div_ceil(2);
            let hi = c + t.occupied_khz.div_ceil(2);
            assert!(lo >= 470_000, "{} {c}", t.profile);
            let tv = hi <= 608_000;
            let licensed = lo >= 653_000 && hi <= 657_000 && t.region == "us_part74_part15";
            let gap = lo >= 657_000 && hi <= 663_000;
            assert!(tv || licensed || gap, "{} {} {c}", t.region, t.profile);
        }
    }
}

#[test]
fn every_pair_inside_a_group_is_compatible() {
    for (_, t) in every() {
        for g in t.groups {
            for &a in g.channels_khz {
                for &b in g.channels_khz {
                    let want = if a == b {
                        PairAdvice::SameChannel
                    } else {
                        PairAdvice::Compatible
                    };
                    assert_eq!(t.pair(a, b), want, "{} {} {a} {b}", t.profile, g.name);
                }
            }
        }
    }
}

#[test]
fn pair_advice_is_symmetric_and_matches_the_spacing() {
    for (_, t) in every() {
        let min = t.occupied_khz + TX_TX_KHZ;
        for &a in t.channels_khz {
            for &b in t.channels_khz {
                let p = t.pair(a, b);
                assert_eq!(p, t.pair(b, a));
                let d = a.abs_diff(b);
                match p {
                    PairAdvice::SameChannel => assert_eq!(a, b),
                    PairAdvice::Compatible => assert!(d >= min, "{} {a} {b}", t.profile),
                    PairAdvice::Incompatible { margin_khz } => {
                        assert!(d < min, "{} {a} {b}", t.profile);
                        assert_eq!(margin_khz as i64, d as i64 - min as i64);
                    }
                    PairAdvice::NotInTable => panic!("{} {a} {b}", t.profile),
                }
            }
        }
    }
}

#[test]
fn same_channel_and_hand_entered_frequencies() {
    let t = table("us_part15", "si4463_dual_gapless").unwrap();
    assert_eq!(t.pair(500_000, 500_000), PairAdvice::SameChannel);
    assert_eq!(t.pair(470_750, 470_775), PairAdvice::NotInTable);
}

#[test]
fn a_selection_resolves_and_round_trips_through_its_stored_words() {
    let s = Selection::by_name("us_part15", "si4463_dual_gapless", "G1", 1).unwrap();
    assert_eq!(s.khz(), 475_250);
    assert_eq!(s.group().name, "G1");
    let mut b = [0u8; 16];
    let mut w = Buf(&mut b, 0);
    core::fmt::Write::write_fmt(&mut w, format_args!("{}", s.label())).unwrap();
    assert_eq!(w.as_str(), "G1 ch2");
    assert_eq!(Selection::from_words(s.to_words()), Some(s));
    // Every pick of every table survives the round trip.
    for (ti, t) in TABLES.iter().enumerate() {
        for (gi, g) in t.groups.iter().enumerate() {
            for ci in 0..g.channels_khz.len() {
                let s = Selection::new(ti as u8, gi as u8, ci as u8).unwrap();
                assert_eq!(Selection::from_words(s.to_words()), Some(s));
            }
        }
    }
    // Out of range and unknown names do not resolve.
    assert!(Selection::by_name("us_part15", "si4463_dual_gapless", "G1", 5).is_none());
    assert!(Selection::by_name("us_part15", "si4463_dual_gapless", "G99", 0).is_none());
    assert!(Selection::by_name("us_part15", "si4463_dual_gapless", "T14", 0).is_none());
    assert!(Selection::new(TABLES.len() as u8, 0, 0).is_none());
}

#[test]
fn a_stored_pick_the_tables_no_longer_have_is_dropped_not_moved() {
    let s = Selection::by_name("us_part15", "si4463_dual_gapless", "G1", 0).unwrap();
    let [key, khz] = s.to_words();
    // The same group with a frequency it does not have (a regenerated table moved the channel).
    assert_eq!(Selection::from_words([key, khz + 25]), None);
    // A group name no table has.
    assert_eq!(Selection::from_words([key ^ 1, khz]), None);
}

#[test]
fn group_keys_are_unique() {
    let mut keys: [u32; 256] = [0; 256];
    let mut n = 0;
    for (ti, t) in TABLES.iter().enumerate() {
        for (gi, _) in t.groups.iter().enumerate() {
            let k = Selection::new(ti as u8, gi as u8, 0).unwrap().to_words()[0];
            assert!(!keys[..n].contains(&k), "{} group {gi}", t.profile);
            keys[n] = k;
            n += 1;
        }
    }
}

#[test]
fn labels_name_frequencies_for_display() {
    let t = table("us_part15", "si4463_dual_gapless").unwrap();
    assert_eq!(
        label_of(t, 472_000),
        Some(Label {
            group: "G1",
            number: 1
        })
    );
    assert_eq!(label_of(t, 471_552), None);
    // the old G1's first channel is no channel of the bench Teensy set any more (BCLK x153)
    assert_eq!(label_of(t, 470_750), None);
}

#[test]
fn the_floor_counts_the_carrier_edges() {
    assert!(select::above_floor(470_650, 1300));
    assert!(!select::above_floor(470_649, 1300));
    assert!(!select::above_floor(470_000, 1300));
    assert!(select::above_floor(471_552, 1300));
    assert_eq!(select::low_edge_khz(470_450, 900), 470_000);
    // Odd widths round the half-width up, so the edge is never flattered.
    assert_eq!(select::low_edge_khz(470_500, 1001), 469_999);
    for (_, t) in every() {
        for &c in t.channels_khz {
            assert!(select::above_floor(c, t.occupied_khz), "{} {c}", t.profile);
            assert!(t.above_floor(c), "{} {c} is under the table's own floor", t.profile);
        }
    }
}

/// The table's floor is the -40 dB skirt rule (Jacob 2026-10-16): the widest known edge at least
/// 100 kHz above 470.000 MHz, so the lowest centre is 470 000 + 100 + widest / 2.
#[test]
fn the_floor_is_the_widest_edge_plus_the_margin() {
    for region in REGIONS {
        for (set, profile, lowest) in [
            ("teensy_bench", "si4463_dual_gapless", 470_750), // 1.3 MHz everywhere
            ("teensy_bench", "si4463_narrow", 470_550),       // 0.9 MHz
            ("product", "fg23_4g1n", 470_775),                // -40 dB 1.35 MHz
            ("product", "fg23_4g1m", 471_125),                // declared 2.05 MHz
            ("product", "fg23_4g2m", 471_363), // -40 dB 2.525 MHz, rounded up to a kHz
            ("product", "fg23_2g1m", 471_300), // -40 dB 2.40 MHz
        ] {
            let t = lookup(set, region, profile);
            assert_eq!(t.lowest_khz, lowest, "{region} {profile}");
            assert!(t.above_floor(lowest) && !t.above_floor(lowest - 1));
            assert!(t.channels_khz[0] >= lowest);
        }
    }
    // A typed frequency the occupied edge alone would allow is refused by the skirt rule.
    let n = lookup("product", "us_part15", "fg23_4g1n");
    assert!(select::above_floor(470_650, n.occupied_khz) && !n.above_floor(470_650));
}

struct Buf<'a>(&'a mut [u8], usize);
impl Buf<'_> {
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.0[..self.1]).unwrap()
    }
}
impl core::fmt::Write for Buf<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let b = s.as_bytes();
        self.0[self.1..self.1 + b.len()].copy_from_slice(b);
        self.1 += b.len();
        Ok(())
    }
}
