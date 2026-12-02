// SPDX-License-Identifier: AGPL-3.0-or-later
use std::vec;
use std::vec::Vec;

use crate::device::*;
use crate::imd::*;
use crate::region::*;
use crate::search::*;
use crate::{Hz, Span, KHZ, MHZ};

const MIC_GUARDS: Guards = Guards {
    tx_tx: 150 * KHZ,
    im3_2tx: Some(50 * KHZ),
    im3_3tx: Some(25 * KHZ),
    im5_2tx: Some(0),
    im5_3tx: None,
    im7_2tx: None,
    forbidden: 0,
};
/// A 200 kHz single-channel microphone that tunes 470-700 MHz.
const MIC: Device<'static> = Device {
    name: "test_mic",
    radio_profile: "",
    summary: "",
    class: Class::WirelessMic,
    spectrum: Spectrum {
        occupied: 200 * KHZ,
        skirt: 0,
        mask40: 0,
    },
    tuning: &[Span::new(470 * MHZ, 700 * MHZ)],
    min_edge: 0,
    edge_margin: 0,
    raster: 25 * KHZ,
    guards: MIC_GUARDS,
    provisional: true,
    source: "test",
};

fn mhz(x: f64) -> Hz {
    (x * 1e6).round() as Hz
}

fn worst(chosen: &[Hz], dev: &Device) -> Worst {
    let set: Vec<Carrier> = chosen.iter().map(|&f| Carrier::new(f, dev)).collect();
    assess(&View::new(&set, &[]), None, &Options::DEFAULT)
}

// ---- spans ------------------------------------------------------------------------------------

#[test]
fn span_gap_is_signed() {
    let a = Span::new(10, 20);
    assert_eq!(a.gap(Span::new(25, 30)), 5);
    assert_eq!(a.gap(Span::new(20, 30)), 0);
    assert_eq!(a.gap(Span::new(15, 30)), -5);
    assert_eq!(Span::new(25, 30).gap(a), 5);
    assert_eq!(Span::centred(100, 31), Span::new(85, 116));
}

// ---- intermodulation --------------------------------------------------------------------------

#[test]
fn equal_spacing_fails_on_the_third_order_product() {
    // 2*f2 - f1 lands exactly on f3.
    let w = worst(&[mhz(500.0), mhz(501.0), mhz(502.0)], &MIC);
    let t = w.imd.unwrap();
    assert_eq!(t.kind, Kind::Im3x2);
    assert!(t.margin < 0, "{t:?}");
    assert_eq!(t.product.centre(), mhz(502.0));
}

#[test]
fn unequal_spacing_passes() {
    // Spacings 1.0 and 3.5 MHz: 3rd-order products at 502, 499, 508, 497.5, 509, 495.5 and 5th
    // order at 503, 498, 511.5, 495.5, 513.5, 491 (1 MHz wide for 200 kHz carriers): none
    // within guard of a carrier.
    let w = worst(&[mhz(500.0), mhz(501.0), mhz(504.5)], &MIC);
    assert!(w.margin() >= 0, "{:?}", w.any);
}

#[test]
fn three_transmitter_product_is_found() {
    // f1 + f2 - f3 = 500 + 503.1 - 501.4 = 501.7: put the fourth carrier there.
    let w = worst(&[mhz(500.0), mhz(501.4), mhz(501.7), mhz(503.1)], &MIC);
    let mut hit = false;
    let set: Vec<Carrier> = [500.0, 501.4, 501.7, 503.1]
        .iter()
        .map(|&f| Carrier::new(mhz(f), &MIC))
        .collect();
    walk(&View::new(&set, &[]), None, &Options::DEFAULT, |t| {
        if t.kind == Kind::Im3x3 && t.product.centre() == mhz(501.7) && t.margin < 0 {
            hit = true;
        }
        true
    });
    assert!(hit);
    assert!(w.margin() < 0);
}

#[test]
fn product_span_is_the_sum_of_weighted_widths() {
    let set = [
        Carrier::new(mhz(500.0), &SI4463_DUAL_GAPLESS),
        Carrier::new(mhz(505.0), &FG23_4G2M),
        Carrier::new(mhz(512.0), &FG23_4G1N),
        // A 3-transmitter product needs a fourth carrier to land on.
        Carrier::new(mhz(530.0), &FG23_4G1N),
    ];
    let (b1, b2, b3) = (1_300 * KHZ, 2_450 * KHZ, 1_300 * KHZ);
    let mut seen = [false; 3];
    walk(&View::new(&set, &[]), None, &Options::DEFAULT, |t| {
        let s = t.sources;
        if t.kind == Kind::Im3x2 && s[0] == 0 && s[1] == 1 {
            assert_eq!(t.product.width(), 2 * b1 + b2);
            assert_eq!(t.product.centre(), mhz(495.0));
            seen[0] = true;
        }
        if t.kind == Kind::Im3x3 && s[..3] == [0, 2, 1] {
            assert_eq!(t.product.width(), b1 + b3 + b2);
            assert_eq!(t.product.centre(), mhz(507.0));
            seen[1] = true;
        }
        if t.kind == Kind::Im5x2 && s[0] == 1 && s[1] == 0 {
            assert_eq!(t.product.width(), 3 * b2 + 2 * b1);
            seen[2] = true;
        }
        true
    });
    assert_eq!(seen, [true; 3]);
    // The -30 dB basis widens the products with the skirt widths.
    let opts = Options {
        basis: WidthBasis::Skirt,
    };
    walk(&View::new(&set, &[]), None, &opts, |t| {
        if t.kind == Kind::Im3x2 && t.sources[0] == 1 && t.sources[1] == 2 {
            assert_eq!(t.product.width(), 2 * 2_150 * KHZ + 1_075 * KHZ);
        }
        true
    });
}

#[test]
fn wide_products_hit_where_narrow_centres_miss() {
    // Product 2*f2 - f1 = 506.0; a third carrier at 508.0 is 2 MHz from the product's centre,
    // well clear for 200 kHz carriers, but inside the 3.9 MHz span of 1.3 MHz carriers.
    let narrow = worst(&[mhz(500.0), mhz(503.0), mhz(508.0)], &MIC);
    assert!(narrow.margin() >= 0, "{:?}", narrow.any);
    let set: Vec<Carrier> = [500.0, 503.0, 508.0]
        .iter()
        .map(|&f| Carrier::new(mhz(f), &SI4463_DUAL_GAPLESS))
        .collect();
    let mut hit = None;
    walk(&View::new(&set, &[]), None, &Options::DEFAULT, |t| {
        if t.kind == Kind::Im3x2 && t.sources[..2] == [1, 0] && t.victim == 2 {
            hit = Some(*t);
        }
        true
    });
    let t = hit.unwrap();
    assert_eq!(t.product, Span::centred(mhz(506.0), 3_900 * KHZ));
    // 507.95 against 507.35: overlapping by 0.6 MHz, less the 100 kHz guard.
    assert_eq!(t.margin, -700 * KHZ);
}

#[test]
fn point_products_take_a_centre_margin_as_guard() {
    // Narrowband practice: 250 kHz from a 3rd-order product to a carrier's centre, i.e. a guard
    // of 250 - 100 = 150 kHz from a 200 kHz carrier's edge.
    let mut d = MIC;
    d.guards.im3_2tx = Some(150 * KHZ);
    d.guards.im5_2tx = None;
    let opts = Options {
        basis: WidthBasis::Point,
    };
    let m = |third: f64| {
        let set: Vec<Carrier> = [500.0, 501.0, third]
            .iter()
            .map(|&f| Carrier::new(mhz(f), &d))
            .collect();
        assess(&View::new(&set, &[]), None, &opts)
            .imd
            .unwrap()
            .margin
    };
    // 2*501 - 500 = 502.0.
    assert_eq!(m(502.25), 0);
    assert_eq!(m(502.2), -50 * KHZ);
    assert_eq!(m(502.3), 50 * KHZ);
}

#[test]
fn tx_tx_guard_applies_edge_to_edge() {
    let d = &SI4463_DUAL_GAPLESS;
    let min = d.min_spacing();
    assert!(worst(&[mhz(500.0), mhz(500.0) + min], d).margin() == 0);
    let w = worst(&[mhz(500.0), mhz(500.0) + min - 25 * KHZ], d);
    assert_eq!(w.any.unwrap().kind, Kind::TxTx);
    assert_eq!(w.margin(), -25 * KHZ);
}

#[test]
fn a_source_is_never_its_own_victim() {
    // Two carriers alone have products but no third carrier to hit.
    let w = worst(&[mhz(500.0), mhz(501.7)], &SI4463_DUAL_GAPLESS);
    assert!(w.imd.is_none());
}

#[test]
fn incremental_margin_matches_the_full_assessment() {
    let d = &MIC;
    let fs = [500.0, 500.6, 501.5, 503.1, 504.0, 506.3];
    let set: Vec<Carrier> = fs.iter().map(|&f| Carrier::new(mhz(f), d)).collect();
    for n in 2..=set.len() {
        let full = assess(&View::new(&set[..n], &[]), None, &Options::DEFAULT).margin();
        let mut inc = Hz::MAX;
        for k in 1..n {
            inc = inc.min(margin_floor(
                &View::new(&set[..k + 1], &[]),
                Some(k),
                &Options::DEFAULT,
                Hz::MIN,
            ));
        }
        assert_eq!(full, inc, "n = {n}");
    }
}

// ---- placement rules --------------------------------------------------------------------------

#[test]
fn channel_37_is_outside_every_us_band() {
    let env = Env::new(&US_PART15);
    assert_eq!(
        place(&FG23_4G1N, &env, mhz(611.0)),
        Err(Refusal::OutsideBand)
    );
    let env74 = Env::new(&US_PART74);
    assert_eq!(
        place(&FG23_4G1N, &env74, mhz(611.0)),
        Err(Refusal::OutsideBand)
    );
    // The top of channel 36 is fine.
    assert!(place(&FG23_4G1N, &env, mhz(607.35)).is_ok());
    assert_eq!(
        place(&FG23_4G1N, &env, mhz(607.375)),
        Err(Refusal::OutsideBand)
    );
}

#[test]
fn guard_band_614_616_takes_microphones_but_not_wmas() {
    let env = Env::new(&US_PART15);
    assert_eq!(
        place(&FG23_4G1N, &env, mhz(615.0)),
        Err(Refusal::ClassNotAllowed)
    );
    let p = place(&MIC, &env, mhz(615.0)).unwrap();
    assert_eq!(p.power_mw, 20);
    // Microphones keep to the 25 kHz offset from the band limits (15.236(f)(1)(i)).
    let mut off = MIC;
    off.raster = 5 * KHZ;
    assert_eq!(place(&off, &env, mhz(615.005)), Err(Refusal::OffRaster));
}

#[test]
fn duplex_gap_wmas_at_20_mw_part15_and_653_657_only_licensed() {
    let env = Env::new(&US_PART15);
    let p = place(&FG23_4G2M, &env, mhz(660.0)).unwrap();
    assert_eq!((p.power_mw, p.power_ref), (20, PowerRef::Eirp));
    assert_eq!(
        place(&FG23_4G2M, &env, mhz(655.0)),
        Err(Refusal::OutsideBand)
    );
    let env74 = Env::new(&US_PART74);
    assert_eq!(place(&FG23_4G2M, &env74, mhz(655.0)).unwrap().power_mw, 20);
    assert_eq!(
        place(&FG23_4G2M, &env74, mhz(660.0)),
        Err(Refusal::OutsideBand)
    );
}

#[test]
fn wmas_power_steps_at_1_mhz() {
    let env = Env::new(&US_PART15);
    assert_eq!(
        place(&SI4463_NARROW, &env, mhz(480.0)).unwrap().power_mw,
        50
    );
    assert_eq!(
        place(&SI4463_DUAL_GAPLESS, &env, mhz(480.0))
            .unwrap()
            .power_mw,
        100
    );
    let env74 = Env::new(&US_PART74);
    let p = place(&SI4463_DUAL_GAPLESS, &env74, mhz(480.0)).unwrap();
    assert_eq!((p.power_mw, p.power_ref), (250, PowerRef::Conducted));
}

#[test]
fn si4463_band_gap_and_band_bottom() {
    let env = Env::new(&US_PART15);
    let d = &SI4463_DUAL_GAPLESS;
    assert_eq!(place(d, &env, mhz(530.0)), Err(Refusal::NotTunable));
    assert_eq!(place(d, &env, mhz(525.025)), Err(Refusal::NotTunable));
    // 525.0 fits the bottom of channel 23 (524.35-525.65).
    assert_eq!(place(d, &env, mhz(525.0)).unwrap().channel, Some(23));
    // 470.000 (the bench configs' centre) would put 650 kHz below 470.  The floor holds at the
    // -40 dB edge (1.3 MHz) plus the 100 kHz margin: 470.750 is the lowest centre.
    assert_eq!(place(d, &env, mhz(470.0)), Err(Refusal::BelowMinEdge));
    assert_eq!(place(d, &env, mhz(470.725)), Err(Refusal::BelowMinEdge));
    assert_eq!(place(d, &env, mhz(470.75)).unwrap().channel, Some(14));
    assert_eq!(d.lowest_centre(), mhz(470.75));
    // Without the product floor the band edge still refuses it.
    let mut nofloor = *d;
    nofloor.min_edge = 0;
    assert_eq!(place(&nofloor, &env, mhz(470.0)), Err(Refusal::OutsideBand));
    // The FG23 has no gap.
    assert!(place(&FG23_4G1N, &env, mhz(563.0)).is_ok());
    // 2G2M keeps above 557 MHz.
    assert_eq!(
        place(&FG23_2G2M, &env, mhz(545.0)),
        Err(Refusal::NotTunable)
    );
}

#[test]
fn wmas_stays_inside_one_tv_channel() {
    let env = Env::new(&US_PART15);
    let d = &SI4463_DUAL_GAPLESS;
    assert_eq!(place(d, &env, mhz(476.0)), Err(Refusal::StraddlesTvChannel));
    assert_eq!(place(d, &env, mhz(475.4)), Err(Refusal::StraddlesTvChannel));
    assert_eq!(place(d, &env, mhz(475.35)).unwrap().channel, Some(14));
    assert_eq!(place(d, &env, mhz(476.65)).unwrap().channel, Some(15));
    // A microphone may sit across the edge.
    assert!(place(&MIC, &env, mhz(476.0)).is_ok());
}

#[test]
fn excluded_tv_channels_and_forbidden_spans() {
    let excluded = [15u8];
    let forbidden = [Span::centred(mhz(480.0), 0)];
    let env = Env {
        region: &US_PART15,
        excluded_tv: &excluded,
        forbidden: &forbidden,
        spurs: &[],
    };
    let d = &SI4463_DUAL_GAPLESS;
    assert_eq!(
        place(d, &env, mhz(479.0)),
        Err(Refusal::ExcludedTvChannel(15))
    );
    // Channel 16 (482-488): 482.75 is 0.1 + 0.65 clear of 481.9-... no: the forbidden spot is at
    // 480, inside channel 15 anyway.  Use a spot in channel 14 instead.
    let forbidden = [Span::centred(mhz(473.0), 0)];
    let env = Env {
        region: &US_PART15,
        excluded_tv: &[],
        forbidden: &forbidden,
        spurs: &[],
    };
    assert_eq!(place(d, &env, mhz(473.5)), Err(Refusal::Forbidden(0)));
    // 473.0 + 0.65 + 0.1 guard = 473.75 is the closest centre above.
    assert!(place(d, &env, mhz(473.75)).is_ok());
    assert_eq!(place(d, &env, mhz(473.725)), Err(Refusal::Forbidden(0)));
}

#[test]
fn nothing_of_ours_below_470_even_where_the_rules_allow_it() {
    // VHF TV channel 10 (192-198 MHz) is open to WMAS under 15.236(c)(1) and the FG23 tunes
    // there, but OpenStageRF's floor is 470.000 MHz, edges included.
    let env = Env::new(&US_PART15);
    for d in BUILTIN {
        assert_eq!(d.min_edge, OSRF_MIN_EDGE, "{}", d.name);
        let lowest = OSRF_MIN_EDGE + d.spectrum.occupied / 2;
        let below = lowest - d.raster;
        assert!(matches!(
            place(d, &env, below),
            Err(Refusal::BelowMinEdge | Refusal::NotTunable)
        ));
    }
    assert_eq!(
        place(&FG23_4G1N, &env, mhz(195.0)),
        Err(Refusal::BelowMinEdge)
    );
    let mut nofloor = FG23_4G1N;
    nofloor.min_edge = 0;
    assert_eq!(place(&nofloor, &env, mhz(195.0)).unwrap().channel, Some(10));
    // And no candidate the search can see puts an edge below it.
    let p = problem(&FG23_4G2M, &env);
    let mut out = [0; 20_000];
    let n = candidates(&p, US_PART15.span().unwrap(), 25 * KHZ, &mut out);
    assert!(out[..n]
        .iter()
        .all(|&c| c - FG23_4G2M.spectrum.mask40 / 2 - FG23_4G2M.edge_margin >= 470 * MHZ));
    // The -40 dB width (2.525 MHz) and the margin, rounded up to the raster.
    assert_eq!(out[0], mhz(471.375));
}

#[test]
fn the_floor_holds_at_the_widest_known_edge() {
    let env = Env::new(&US_PART15);
    // fg23_2g1m: occupied 2.3, -30 dB 2.025, -40 dB 2.4 MHz: the -40 dB width sets the floor.
    let d = &FG23_2G1M;
    assert_eq!(d.spectrum.widest(), 2_400 * KHZ);
    assert_eq!(place(d, &env, mhz(471.275)), Err(Refusal::BelowMinEdge));
    assert!(place(d, &env, mhz(471.3)).is_ok());
    // Without a -40 dB width the -30 dB one sets it; without a margin the edge may touch 470.
    let mut m = *d;
    m.spectrum.mask40 = 0;
    m.edge_margin = 0;
    assert_eq!(m.spectrum.widest(), 2_300 * KHZ);
    assert!(place(&m, &env, mhz(471.15)).is_ok());
    assert_eq!(place(&m, &env, mhz(471.125)), Err(Refusal::BelowMinEdge));
    m.spectrum.skirt = 2_500 * KHZ;
    assert_eq!(place(&m, &env, mhz(471.225)), Err(Refusal::BelowMinEdge));
    assert!(place(&m, &env, mhz(471.25)).is_ok());
    // Every built-in keeps the 100 kHz margin.
    for b in BUILTIN {
        assert_eq!(b.edge_margin, OSRF_EDGE_MARGIN, "{}", b.name);
    }
}

#[test]
fn part74_licensee_has_653_657_under_part74_and_657_663_under_part15() {
    let env = Env::new(&US_PART74_PART15);
    let p = place(&FG23_4G1N, &env, mhz(655.0)).unwrap();
    assert_eq!((p.power_mw, p.power_ref), (20, PowerRef::Eirp));
    assert_eq!(place(&FG23_4G1N, &env, mhz(660.0)).unwrap().power_mw, 20);
    // Not across 657: the two halves are different rule parts.
    assert_eq!(
        place(&FG23_4G1N, &env, mhz(657.0)),
        Err(Refusal::OutsideBand)
    );
    // Part 74 power in the TV band, mics only in 614-616, nothing in channel 37.
    let p = place(&FG23_4G1N, &env, mhz(480.0)).unwrap();
    assert_eq!((p.power_mw, p.power_ref), (250, PowerRef::Conducted));
    assert_eq!(
        place(&FG23_4G1N, &env, mhz(615.0)),
        Err(Refusal::ClassNotAllowed)
    );
    assert_eq!(
        place(&FG23_4G1N, &env, mhz(611.0)),
        Err(Refusal::OutsideBand)
    );
}

#[test]
fn hawaii_has_no_channel_17() {
    let env = Env::new(&US_PART15_HAWAII);
    assert_eq!(
        place(&SI4463_DUAL_GAPLESS, &env, mhz(491.0)),
        Err(Refusal::OutsideBand)
    );
    assert_eq!(
        place(&SI4463_DUAL_GAPLESS, &env, mhz(497.0))
            .unwrap()
            .channel,
        Some(18)
    );
}

#[test]
fn off_raster_centres_are_refused() {
    let env = Env::new(&US_PART15);
    assert_eq!(
        place(&SI4463_DUAL_GAPLESS, &env, mhz(480.01)),
        Err(Refusal::OffRaster)
    );
}

// ---- search -----------------------------------------------------------------------------------

fn problem<'a>(dev: &'a Device<'a>, env: &'a Env<'a>) -> Problem<'a> {
    Problem {
        dev,
        env,
        fixed: &[],
        opts: Options::DEFAULT,
    }
}

#[test]
fn candidates_respect_window_channels_and_raster() {
    let env = Env::new(&US_PART15);
    let p = problem(&SI4463_DUAL_GAPLESS, &env);
    let mut out = [0; 4096];
    let n = candidates(&p, Span::new(470 * MHZ, 482 * MHZ), 500 * KHZ, &mut out);
    let c = &out[..n];
    assert_eq!(c[0], mhz(470.75));
    assert_eq!(*c.last().unwrap(), mhz(481.35));
    assert!(c.windows(2).all(|w| w[0] < w[1]));
    assert!(c.iter().all(|&f| place(p.dev, &env, f).is_ok()));
    // The top of channel 14 is a candidate even off the 500 kHz step.
    assert!(c.contains(&mhz(475.35)));
    // Whole band: nothing above 525 MHz for the Si4463.
    let n = candidates(&p, US_PART15.span().unwrap(), 500 * KHZ, &mut out);
    assert_eq!(out[n - 1], mhz(525.0));
}

#[test]
fn spacing_bound_matches_brute_force() {
    let cands: Vec<Hz> = [0, 3, 4, 7, 8, 9, 15, 16, 20, 31].to_vec();
    let mut ub = [0u16; 11];
    spacing_bound(&cands, 5, &mut ub);
    for i in 0..cands.len() {
        let rest = &cands[i..];
        let mut best = 0;
        for mask in 0u32..(1 << rest.len()) {
            let pick: Vec<Hz> = (0..rest.len())
                .filter(|b| mask >> b & 1 == 1)
                .map(|b| rest[b])
                .collect();
            if pick.windows(2).all(|w| w[1] - w[0] >= 5) {
                best = best.max(pick.len());
            }
        }
        assert_eq!(ub[i] as usize, best, "i = {i}");
    }
}

#[test]
fn search_is_optimal_against_brute_force() {
    let env = Env::new(&US_PART15);
    let p = problem(&MIC, &env);
    let mut out = [0; 64];
    let n = candidates(&p, Span::new(mhz(500.0), mhz(503.3)), 225 * KHZ, &mut out);
    let c = &out[..n];
    assert!((12..=18).contains(&n), "{n}");
    let (mut ub, mut idx, mut mg) = ([0u16; 65], [0u16; 64 * 17], [0 as Hz; 64 * 17]);
    let mut scratch = Scratch {
        ub: &mut ub,
        idx: &mut idx,
        margin: &mut mg,
    };
    let f = best_set(
        &p,
        c,
        &mut scratch,
        Limits {
            max_n: 16,
            budget: 10_000_000,
        },
    );
    assert!(f.exhaustive);
    let mut best = (0usize, Hz::MIN);
    for mask in 1u32..(1 << n) {
        let pick: Vec<Hz> = (0..n)
            .filter(|b| mask >> b & 1 == 1)
            .map(|b| c[b])
            .collect();
        let m = worst(&pick, &MIC).margin();
        if m >= 0 && (pick.len(), m) > best {
            best = (pick.len(), m);
        }
    }
    assert_eq!((f.n, f.margin), best);
    assert_eq!(worst(f.centres(), &MIC).margin(), f.margin);
}

#[test]
fn search_is_deterministic() {
    let env = Env::new(&US_PART15);
    let p = problem(&SI4463_DUAL_GAPLESS, &env);
    let mut out = [0; 4096];
    let n = candidates(&p, US_PART15.span().unwrap(), 250 * KHZ, &mut out);
    let lim = Limits {
        max_n: 16,
        budget: 50_000,
    };
    let run = || {
        let (mut ub, mut idx, mut mg) =
            (vec![0u16; n + 1], vec![0u16; n * 8], vec![0 as Hz; n * 8]);
        best_set(
            &p,
            &out[..n],
            &mut Scratch {
                ub: &mut ub,
                idx: &mut idx,
                margin: &mut mg,
            },
            lim,
        )
    };
    let a = run();
    let b = run();
    assert_eq!(a, b);
    assert!(a.n >= 4);
    assert!(assess_set(&p, a.centres()).margin() >= 0);
}

#[test]
fn a_fixed_carrier_is_kept_clear() {
    let env = Env::new(&US_PART15);
    let other = MIC;
    let fixed = [Carrier::new(mhz(473.0), &other)];
    let p = Problem {
        dev: &SI4463_DUAL_GAPLESS,
        env: &env,
        fixed: &fixed,
        opts: Options::DEFAULT,
    };
    let mut out = [0; 256];
    let n = candidates(&p, Span::new(470 * MHZ, 476 * MHZ), 25 * KHZ, &mut out);
    // tx-tx: 0.65 + 0.1 + max(0.3, 0.15) = 1.05 MHz from 473.0.
    assert!(out[..n]
        .iter()
        .all(|&f| (f - mhz(473.0)).abs() >= mhz(1.05)));
    assert!(out[..n].contains(&mhz(474.05)));
    let (mut ub, mut idx, mut mg) = ([0u16; 257], [0u16; 256 * 9], [0 as Hz; 256 * 9]);
    let mut scratch = Scratch {
        ub: &mut ub,
        idx: &mut idx,
        margin: &mut mg,
    };
    let f = best_set(
        &p,
        &out[..n],
        &mut scratch,
        Limits {
            max_n: 8,
            budget: 100_000,
        },
    );
    assert!(f.n >= 1);
    assert!(assess_set(&p, f.centres()).margin() >= 0);
}

#[test]
fn tv_windows_tile_the_tunable_channels() {
    let env = Env::new(&US_PART15);
    let p = problem(&SI4463_DUAL_GAPLESS, &env);
    let mut probe = [0; 512];
    let mut w = [Window {
        span: Span::new(0, 0),
        first_channel: 0,
        last_channel: 0,
    }; 64];
    let n = tv_windows(&p, 2, &mut probe, &mut w);
    let chans: Vec<(u8, u8)> = w[..n]
        .iter()
        .map(|w| (w.first_channel, w.last_channel))
        .collect();
    assert_eq!(chans, [(14, 15), (16, 17), (18, 19), (20, 21), (22, 23)]);
    let p = problem(&FG23_4G2M, &env);
    let n = tv_windows(&p, 4, &mut probe, &mut w);
    // VHF segments (the FG23 tunes from 110 MHz), UHF 14-36 in fours, and 657-663.
    assert!(w[..n]
        .iter()
        .any(|w| w.first_channel == 14 && w.last_channel == 17));
    assert!(w[..n]
        .iter()
        .any(|w| w.first_channel == 34 && w.last_channel == 36));
    assert!(w[..n]
        .iter()
        .any(|w| w.span == Span::new(657 * MHZ, 663 * MHZ)));
    assert!(!w[..n].iter().any(|w| w.span.lo == 614 * MHZ));
}

// ---------------------------------------------------------------------------------------------
// Our own hardware's spurs (spur.rs, hardware.rs).
// ---------------------------------------------------------------------------------------------

use crate::hardware;
use crate::spur::{self, Basis, Clock, Policy, Spur};

fn spur_list(platforms: &[&crate::spur::Platform], w: Span) -> Vec<Spur> {
    let mut out = vec![
        Spur {
            span: Span::new(0, 0),
            policy: Policy::Off,
            basis: Basis::Computed,
            platform: 0,
            source: 0,
            n: 0,
        };
        4096
    ];
    let n = spur::spurs(platforms, w, &mut out);
    out.truncate(n);
    out
}

#[test]
fn harmonics_spread_by_n_times_the_tolerance() {
    // as osrf-clock-plan: BCLK x153 = 470.016 MHz +- 47.001 kHz at 100 ppm
    let bclk = hardware::TEENSY41_CLOCKS[0];
    assert_eq!(bclk.hz, 3_072_000);
    let h = bclk.harmonic(153);
    assert_eq!((h.lo, h.hi), (470_016_000 - 47_001, 470_016_000 + 47_001));
    assert_eq!(
        bclk.harmonics_in(Span::new(470 * MHZ, 473 * MHZ)),
        Some((153, 153))
    );
    // a window that only the spread reaches
    assert_eq!(
        bclk.harmonics_in(Span::new(470_063_001, 470_063_001)),
        Some((153, 153))
    );
    assert_eq!(bclk.harmonics_in(Span::new(470_063_002, 470_063_002)), None);
    let off = Clock { hz: 0, ..bclk };
    assert_eq!(off.harmonics_in(Span::new(0, 1_000 * MHZ)), None);
}

#[test]
fn off_clocks_are_not_listed_and_lines_keep_their_order() {
    let tb = hardware::TEENSY_BENCH;
    let v = spur_list(tb.platforms, Span::new(470 * MHZ, 480 * MHZ));
    // platform order, clock order, rising harmonics; LRCLK, DCLK and the bursty buses are off
    assert!(v.iter().all(|s| s.policy != Policy::Off));
    assert!(v
        .windows(2)
        .all(|w| (w[0].platform, w[0].source, w[0].n) < (w[1].platform, w[1].source, w[1].n)));
    let p0 = &tb.platforms[0];
    let bclk: Vec<u32> = v
        .iter()
        .filter(|s| s.platform == 0 && p0.clocks[s.source as usize].hz == 3_072_000)
        .map(|s| s.n)
        .collect();
    assert_eq!(bclk, vec![153, 154, 155, 156]);
    // a full buffer stops the list
    let mut short = [v[0]; 3];
    assert_eq!(
        spur::spurs(tb.platforms, Span::new(470 * MHZ, 480 * MHZ), &mut short),
        3
    );
}

/// The rule: the widest known span (here the -40 dB width, wider than the occupied one) plus
/// `Guards::forbidden` must not hold an `exclude` line; a `flag` line does not refuse.
#[test]
fn a_line_inside_the_widest_span_plus_guard_refuses() {
    let dev = Device {
        spectrum: Spectrum {
            occupied: 1_300 * KHZ,
            skirt: 0,
            mask40: 1_500 * KHZ,
        },
        raster: 0,
        min_edge: 0,
        edge_margin: 0,
        ..SI4463_DUAL_GAPLESS
    };
    let line = |policy| Spur {
        span: Span::new(480 * MHZ, 480 * MHZ),
        policy,
        basis: Basis::Measured,
        platform: 0,
        source: 0,
        n: 0,
    };
    let ex = [line(Policy::Exclude)];
    let env = Env {
        spurs: &ex,
        ..Env::new(&US_PART15)
    };
    // the -40 dB edge 750 kHz from the centre, plus 100 kHz: refused up to 850 kHz away
    let edge = 480 * MHZ - 850 * KHZ;
    assert_eq!(place(&dev, &env, edge + 1), Err(Refusal::Spur(0)));
    assert!(place(&dev, &env, edge).is_ok());
    assert_eq!(spur::margin(&dev, edge, &ex[0]), 0);
    assert_eq!(spur::margin(&dev, edge + 1, &ex[0]), -1);
    // with the occupied width alone the line would be 100 kHz further in
    assert!(Span::centred(edge + 1, dev.spectrum.occupied).gap(ex[0].span) >= 100 * KHZ);
    // a flag line keeps the channel and is reported
    let fl = [line(Policy::Flag)];
    let env = Env {
        spurs: &fl,
        ..Env::new(&US_PART15)
    };
    assert!(place(&dev, &env, edge + 1).is_ok());
    assert_eq!(
        spur::flagged(&dev, &fl, edge + 1).collect::<Vec<_>>(),
        vec![0]
    );
    assert_eq!(spur::flagged(&dev, &fl, edge).count(), 0);
}

/// Jacob's finding (2026-10-18): on the bench Teensy, BCLK harmonics sit inside the old G1's
/// carriers at 472.500, 482.900 and 518.650 MHz, and x153 is 84 kHz under 470.750's edge.
#[test]
fn the_old_g1_against_the_teensy_bench() {
    let v = spur_list(
        hardware::TEENSY_BENCH.platforms,
        Span::new(460 * MHZ, 673 * MHZ),
    );
    let env = Env {
        spurs: &v,
        ..Env::new(&US_PART15)
    };
    for c in [470_750, 472_500, 482_900, 518_650] {
        assert!(
            matches!(
                place(&SI4463_DUAL_GAPLESS, &env, c * KHZ),
                Err(Refusal::Spur(_))
            ),
            "{c}"
        );
    }
    for c in [499_350, 523_350] {
        assert!(place(&SI4463_DUAL_GAPLESS, &env, c * KHZ).is_ok(), "{c}");
    }
    // 470.750: the -40 dB edge 470.100, BCLK x153 470.016 (+47 kHz drift): 37 kHz from the edge,
    // 63 kHz inside the 100 kHz guard
    let x153 = v
        .iter()
        .find(|s| s.n == 153 && s.span.contains_point(470_016_000))
        .unwrap();
    assert_eq!(
        spur::margin(&SI4463_DUAL_GAPLESS, 470_750 * KHZ, x153),
        -63_001
    );
}

#[test]
fn sets_name_known_platforms_and_profiles() {
    for s in hardware::SETS {
        assert_eq!(hardware::set_by_name(s.name), Some(s));
        for p in s.platforms {
            assert_eq!(
                hardware::platform_by_name(p.name).map(|x| x.name),
                Some(p.name)
            );
        }
        for d in s.profiles {
            assert!(builtin_by_name(d).is_some(), "{d}");
        }
    }
    assert!(hardware::SETS.windows(2).all(|w| w[0].name < w[1].name));
    // every clock says where it comes from
    for p in hardware::PLATFORMS {
        for c in p.clocks {
            assert!(
                !c.source.is_empty() && c.basis == Basis::Computed,
                "{} {}",
                p.name,
                c.name
            );
        }
    }
}
