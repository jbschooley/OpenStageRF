// SPDX-License-Identifier: AGPL-3.0-or-later
//! Band segments per region, and whether one carrier may sit at a frequency.
//!
//! A region is a list of [`Segment`]s.  Each segment says which device classes may use it, the
//! widest carrier, the power limit, whether it is cut into TV channels (and whether a wideband
//! carrier must fit inside one of them), and which rule says so.  Adding a region is adding data.
//!
//! The US tables below were checked against the eCFR text of 47 CFR 15.236, 74.802, 74.861 and
//! 73.603 on 2026-10-14 (`docs/rf/channel_plan.md` §3 quotes the paragraphs).

use crate::device::{Class, Device};
use crate::spur::{self, Policy, Spur};
use crate::{Hz, Span, KHZ, MHZ};

/// What a power limit is measured as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerRef {
    Eirp,
    Conducted,
}

impl PowerRef {
    pub const fn label(self) -> &'static str {
        match self {
            PowerRef::Eirp => "EIRP",
            PowerRef::Conducted => "conducted",
        }
    }
}

/// Rules for wireless multichannel audio systems (WMAS) in a segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WmasRule {
    /// Widest operating bandwidth.
    pub max_bw: Hz,
    /// In a channelised segment, the carrier must lie inside one channel.
    pub single_channel: bool,
    /// Power limit for a bandwidth up to 1 MHz, and above 1 MHz, in mW.
    pub power_le_1mhz_mw: u16,
    pub power_gt_1mhz_mw: u16,
}

/// Rules for single-channel wireless microphones (and IEMs) in a segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MicRule {
    pub max_bw: Hz,
    /// The centre must be offset from the segment's band limits by a multiple of this.
    pub offset_step: Hz,
    pub power_mw: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment<'a> {
    pub span: Span,
    pub label: &'a str,
    /// Width of the TV channels the segment is cut into, from `span.lo`; 0 when it is not.
    pub channel_width: Hz,
    /// Number of the channel that starts at `span.lo` (when channelised).
    pub first_channel: u8,
    pub wmas: Option<WmasRule>,
    pub mic: Option<MicRule>,
    pub power_ref: PowerRef,
    /// The rule text this row comes from.
    pub cite: &'a str,
}

impl Segment<'_> {
    pub const fn channelised(&self) -> bool {
        self.channel_width > 0
    }
    /// The channel number containing `f` (a frequency on a channel's upper edge belongs to that
    /// channel, so pass `hi - 1` for the top of a span).
    pub fn channel_of(&self, f: Hz) -> Option<u8> {
        if !self.channelised() || !self.span.contains_point(f) {
            return None;
        }
        let idx = ((f - self.span.lo) / self.channel_width) as u8;
        let last = ((self.span.width() - 1) / self.channel_width) as u8;
        Some(self.first_channel + idx.min(last))
    }
    pub fn channel_span(&self, ch: u8) -> Option<Span> {
        if !self.channelised() || ch < self.first_channel {
            return None;
        }
        let lo = self.span.lo + (ch - self.first_channel) as Hz * self.channel_width;
        let s = Span::new(lo, lo + self.channel_width);
        if self.span.contains(s) {
            Some(s)
        } else {
            None
        }
    }
    pub fn last_channel(&self) -> Option<u8> {
        if !self.channelised() {
            return None;
        }
        Some(self.first_channel + (self.span.width() / self.channel_width) as u8 - 1)
    }
    pub const fn allows(&self, class: Class) -> bool {
        match class {
            Class::Wmas => self.wmas.is_some(),
            Class::WirelessMic => self.mic.is_some(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region<'a> {
    pub name: &'a str,
    pub summary: &'a str,
    /// Sorted by frequency, not overlapping.
    pub segments: &'a [Segment<'a>],
}

impl Region<'_> {
    pub fn span(&self) -> Option<Span> {
        let first = self.segments.first()?;
        let last = self.segments.last()?;
        Some(Span::new(first.span.lo, last.span.hi))
    }
}

/// The local environment a plan is made for.
#[derive(Clone, Copy, Debug)]
pub struct Env<'a> {
    pub region: &'a Region<'a>,
    /// TV channels in use where the system will run (from a scan or a list): no carrier may
    /// overlap them (47 CFR 15.236(e), 74.802(b)).
    pub excluded_tv: &'a [u8],
    /// Frequencies to keep clear: clock harmonics, known interferers.  A carrier's occupied span
    /// must stay `Guards::forbidden` away from each.
    pub forbidden: &'a [Span],
    /// Lines of our own hardware (`spur::spurs` over the rig's `spur::HwSet`).  A carrier's
    /// widest known span (`Spectrum::widest`, the -40 dB width where known) must stay
    /// `Guards::forbidden` away from each line whose policy is `spur::Policy::Exclude`; `Flag`
    /// lines are reported by `spur::flagged`, not refused.
    pub spurs: &'a [Spur],
}

impl<'a> Env<'a> {
    pub const fn new(region: &'a Region<'a>) -> Self {
        Env {
            region,
            excluded_tv: &[],
            forbidden: &[],
            spurs: &[],
        }
    }
}

/// Where a carrier sits and what it may radiate there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub segment: usize,
    /// The TV channel it lies in (WMAS in a channelised segment), or the lowest it overlaps.
    pub channel: Option<u8>,
    pub power_mw: u16,
    pub power_ref: PowerRef,
}

/// Why a carrier may not sit at a frequency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The device's synthesizer cannot reach the centre.
    NotTunable,
    /// The carrier's widest edge (`Spectrum::widest`, the -40 dB skirt where known) would reach
    /// below the device's `min_edge` plus its `edge_margin`.
    BelowMinEdge,
    /// The centre is not on the device's raster, or (wireless microphones) not offset from the
    /// band limits by a multiple of the rule's step.
    OffRaster,
    /// The occupied span is not inside one segment of the region.
    OutsideBand,
    /// The segment does not allow this class of device (WMAS in the 614-616 MHz guard band).
    ClassNotAllowed,
    TooWide,
    /// A WMAS carrier that would cross a TV channel edge.
    StraddlesTvChannel,
    ExcludedTvChannel(u8),
    /// Too close to the forbidden span with this index.
    Forbidden(usize),
    /// The widest known span plus `Guards::forbidden` holds the hardware line (`Env::spurs`)
    /// with this index, whose policy is `spur::Policy::Exclude`.
    Spur(usize),
}

/// Can `dev` transmit a carrier centred on `centre` in `env`?  Checks, in order: tuning range,
/// the device's lowest edge, raster, segment, class, width, TV channel fit, excluded channels,
/// forbidden spans, our own hardware's lines.
pub fn place(dev: &Device, env: &Env, centre: Hz) -> Result<Placement, Refusal> {
    if !dev.tuning.iter().any(|t| t.contains_point(centre)) {
        return Err(Refusal::NotTunable);
    }
    if Span::centred(centre, dev.spectrum.widest()).lo - dev.edge_margin < dev.min_edge {
        return Err(Refusal::BelowMinEdge);
    }
    if dev.raster > 0 && centre.rem_euclid(dev.raster) != 0 {
        return Err(Refusal::OffRaster);
    }
    let b = dev.spectrum.occupied;
    let occ = Span::centred(centre, b);
    let (si, seg) = env
        .region
        .segments
        .iter()
        .enumerate()
        .find(|(_, s)| s.span.contains(occ))
        .ok_or(Refusal::OutsideBand)?;
    let mut channel = None;
    let power_mw = match dev.class {
        Class::Wmas => {
            let w = seg.wmas.ok_or(Refusal::ClassNotAllowed)?;
            if b > w.max_bw {
                return Err(Refusal::TooWide);
            }
            if seg.channelised() && w.single_channel {
                let lo = seg.channel_of(occ.lo);
                let hi = seg.channel_of(occ.hi - 1);
                if lo != hi {
                    return Err(Refusal::StraddlesTvChannel);
                }
                channel = lo;
            }
            if b > MHZ {
                w.power_gt_1mhz_mw
            } else {
                w.power_le_1mhz_mw
            }
        }
        Class::WirelessMic => {
            let m = seg.mic.ok_or(Refusal::ClassNotAllowed)?;
            if b > m.max_bw {
                return Err(Refusal::TooWide);
            }
            if m.offset_step > 0 && (centre - seg.span.lo).rem_euclid(m.offset_step) != 0 {
                return Err(Refusal::OffRaster);
            }
            m.power_mw
        }
    };
    if seg.channelised() {
        let lo = seg.channel_of(occ.lo).unwrap_or(0);
        let hi = seg.channel_of(occ.hi - 1).unwrap_or(0);
        if channel.is_none() {
            channel = Some(lo);
        }
        for ch in lo..=hi {
            if env.excluded_tv.contains(&ch) {
                return Err(Refusal::ExcludedTvChannel(ch));
            }
        }
    }
    for (i, f) in env.forbidden.iter().enumerate() {
        if occ.gap(*f) < dev.guards.forbidden {
            return Err(Refusal::Forbidden(i));
        }
    }
    for (i, s) in env.spurs.iter().enumerate() {
        if s.policy == Policy::Exclude && spur::margin(dev, centre, s) < 0 {
            return Err(Refusal::Spur(i));
        }
    }
    Ok(Placement {
        segment: si,
        channel,
        power_mw,
        power_ref: seg.power_ref,
    })
}

// ---------------------------------------------------------------------------------------------
// United States
// ---------------------------------------------------------------------------------------------

/// Part 15 (unlicensed) TV band WMAS: 15.236(c)(1), (d)(1)(ii)-(iii), (f)(2).
const US15_TV_WMAS: WmasRule = WmasRule {
    max_bw: 6 * MHZ,
    single_channel: true,
    power_le_1mhz_mw: 50,
    power_gt_1mhz_mw: 100,
};
/// Part 15 TV band wireless microphones: 15.236(d)(1)(i), (f)(1)(i)-(ii).
const US15_TV_MIC: MicRule = MicRule {
    max_bw: 200 * KHZ,
    offset_step: 25 * KHZ,
    power_mw: 50,
};
/// Part 15 600 MHz guard band and duplex gap: 15.236(d)(2) 20 mW EIRP.
const US15_GAP_MIC: MicRule = MicRule {
    max_bw: 200 * KHZ,
    offset_step: 25 * KHZ,
    power_mw: 20,
};
const US15_GAP_WMAS: WmasRule = WmasRule {
    max_bw: 6 * MHZ,
    single_channel: true,
    power_le_1mhz_mw: 20,
    power_gt_1mhz_mw: 20,
};

const CITE_15_TV: &str = "47 CFR 15.236(c)(1), (d)(1), (e), (f); channel numbers 73.603(a)";

const fn us15_tv(lo: Hz, hi: Hz, first: u8, label: &'static str) -> Segment<'static> {
    Segment {
        span: Span::new(lo, hi),
        label,
        channel_width: 6 * MHZ,
        first_channel: first,
        wmas: Some(US15_TV_WMAS),
        mic: Some(US15_TV_MIC),
        power_ref: PowerRef::Eirp,
        cite: CITE_15_TV,
    }
}

const US15_GUARD_BAND: Segment<'static> = Segment {
    span: Span::new(614 * MHZ, 616 * MHZ),
    label: "600 MHz guard band (mics only)",
    channel_width: 0,
    first_channel: 0,
    wmas: None,
    mic: Some(US15_GAP_MIC),
    power_ref: PowerRef::Eirp,
    cite: "47 CFR 15.236(c)(3) (WMAS only in (c)(1)-(2)), (d)(2)",
};

const US15_DUPLEX_GAP: Segment<'static> = Segment {
    span: Span::new(657 * MHZ, 663 * MHZ),
    label: "600 MHz duplex gap 657-663",
    channel_width: 0,
    first_channel: 0,
    wmas: Some(US15_GAP_WMAS),
    mic: Some(US15_GAP_MIC),
    power_ref: PowerRef::Eirp,
    cite: "47 CFR 15.236(c)(2), (d)(2), (f)(2)",
};

/// US, Part 15 unlicensed (47 CFR 15.236).  TV channels 2-36; 608-614 (channel 37, radio
/// astronomy, 73.603(c)) is absent, so nothing can be placed there.
pub const US_PART15_SEGMENTS: [Segment<'static>; 6] = [
    us15_tv(54 * MHZ, 72 * MHZ, 2, "TV 2-4"),
    us15_tv(76 * MHZ, 88 * MHZ, 5, "TV 5-6"),
    us15_tv(174 * MHZ, 216 * MHZ, 7, "TV 7-13"),
    us15_tv(470 * MHZ, 608 * MHZ, 14, "TV 14-36"),
    US15_GUARD_BAND,
    US15_DUPLEX_GAP,
];
pub const US_PART15: Region<'static> = Region {
    name: "us_part15",
    summary: "US, Part 15 unlicensed: TV channels 2-36 (WMAS inside one channel, 50 mW EIRP up to \
              1 MHz, 100 mW above), 614-616 mics only and 657-663 at 20 mW EIRP",
    segments: &US_PART15_SEGMENTS,
};

/// Hawaii: channel 17 (488-494 MHz) is not a broadcast TV channel there (73.603(d)), so it is
/// not a 15.236(c)(1) channel.
pub const US_PART15_HAWAII_SEGMENTS: [Segment<'static>; 7] = [
    us15_tv(54 * MHZ, 72 * MHZ, 2, "TV 2-4"),
    us15_tv(76 * MHZ, 88 * MHZ, 5, "TV 5-6"),
    us15_tv(174 * MHZ, 216 * MHZ, 7, "TV 7-13"),
    us15_tv(470 * MHZ, 488 * MHZ, 14, "TV 14-16"),
    us15_tv(494 * MHZ, 608 * MHZ, 18, "TV 18-36"),
    US15_GUARD_BAND,
    US15_DUPLEX_GAP,
];
pub const US_PART15_HAWAII: Region<'static> = Region {
    name: "us_part15_hawaii",
    summary: "US Part 15 as us_part15, without channel 17 (488-494 MHz, 73.603(d))",
    segments: &US_PART15_HAWAII_SEGMENTS,
};

const CITE_74_TV: &str = "47 CFR 74.802(a)-(c), 74.861(e)(1), (e)(5); channel numbers 73.603(a)";
/// Part 74 (licensed LPAS) VHF TV: 50 mW EIRP (74.861(e)(1)(i)).
const US74_VHF_WMAS: WmasRule = WmasRule {
    max_bw: 6 * MHZ,
    single_channel: true,
    power_le_1mhz_mw: 50,
    power_gt_1mhz_mw: 50,
};
const US74_VHF_MIC: MicRule = MicRule {
    max_bw: 200 * KHZ,
    offset_step: 25 * KHZ,
    power_mw: 50,
};
/// Part 74 470-608: 250 mW conducted (74.861(e)(1)(ii)).
const US74_UHF_WMAS: WmasRule = WmasRule {
    max_bw: 6 * MHZ,
    single_channel: true,
    power_le_1mhz_mw: 250,
    power_gt_1mhz_mw: 250,
};
const US74_UHF_MIC: MicRule = MicRule {
    max_bw: 200 * KHZ,
    offset_step: 25 * KHZ,
    power_mw: 250,
};

const fn us74(
    lo: Hz,
    hi: Hz,
    first: u8,
    label: &'static str,
    wmas: WmasRule,
    mic: MicRule,
    power_ref: PowerRef,
) -> Segment<'static> {
    Segment {
        span: Span::new(lo, hi),
        label,
        channel_width: 6 * MHZ,
        first_channel: first,
        wmas: Some(wmas),
        mic: Some(mic),
        power_ref,
        cite: CITE_74_TV,
    }
}

const US74_653: Segment<'static> = Segment {
    span: Span::new(653 * MHZ, 657 * MHZ),
    label: "600 MHz duplex gap 653-657 (licensed)",
    channel_width: 0,
    first_channel: 0,
    wmas: Some(WmasRule {
        max_bw: 4 * MHZ,
        single_channel: true,
        power_le_1mhz_mw: 20,
        power_gt_1mhz_mw: 20,
    }),
    mic: Some(MicRule {
        max_bw: 200 * KHZ,
        offset_step: 25 * KHZ,
        power_mw: 20,
    }),
    power_ref: PowerRef::Eirp,
    cite: "47 CFR 74.802(a), (c); 74.861(e)(1)(iii), (e)(5)",
};

/// US, Part 74 licensed low-power auxiliary (74.802, 74.861).  488-494 is listed "except
/// Hawaii"; 608-614 is absent.  The Part 15 guard band and 657-663 are not Part 74 bands.
pub const US_PART74_SEGMENTS: [Segment<'static>; 7] = [
    us74(
        54 * MHZ,
        72 * MHZ,
        2,
        "TV 2-4",
        US74_VHF_WMAS,
        US74_VHF_MIC,
        PowerRef::Eirp,
    ),
    us74(
        76 * MHZ,
        88 * MHZ,
        5,
        "TV 5-6",
        US74_VHF_WMAS,
        US74_VHF_MIC,
        PowerRef::Eirp,
    ),
    us74(
        174 * MHZ,
        216 * MHZ,
        7,
        "TV 7-13",
        US74_VHF_WMAS,
        US74_VHF_MIC,
        PowerRef::Eirp,
    ),
    us74(
        470 * MHZ,
        488 * MHZ,
        14,
        "TV 14-16",
        US74_UHF_WMAS,
        US74_UHF_MIC,
        PowerRef::Conducted,
    ),
    us74(
        488 * MHZ,
        494 * MHZ,
        17,
        "TV 17",
        US74_UHF_WMAS,
        US74_UHF_MIC,
        PowerRef::Conducted,
    ),
    us74(
        494 * MHZ,
        608 * MHZ,
        18,
        "TV 18-36",
        US74_UHF_WMAS,
        US74_UHF_MIC,
        PowerRef::Conducted,
    ),
    US74_653,
];
pub const US_PART74: Region<'static> = Region {
    name: "us_part74",
    summary: "US, Part 74 licensed LPAS: TV channels 2-36 (250 mW conducted in 470-608, WMAS \
              inside one channel) and 653-657 (20 mW EIRP, WMAS up to 4 MHz)",
    segments: &US_PART74_SEGMENTS,
};

/// US, a Part 74 licensee: the Part 74 bands above, plus the Part 15 bands outside them that need
/// no licence (614-616 MHz mics only, 657-663 MHz).  So the 600 MHz duplex gap is 653-657 under
/// Part 74 and 657-663 under Part 15; a WMAS carrier lies inside one of the two.
pub const US_PART74_PART15_SEGMENTS: [Segment<'static>; 9] = [
    US_PART74_SEGMENTS[0],
    US_PART74_SEGMENTS[1],
    US_PART74_SEGMENTS[2],
    US_PART74_SEGMENTS[3],
    US_PART74_SEGMENTS[4],
    US_PART74_SEGMENTS[5],
    US15_GUARD_BAND,
    US74_653,
    US15_DUPLEX_GAP,
];
pub const US_PART74_PART15: Region<'static> = Region {
    name: "us_part74_part15",
    summary: "US, a Part 74 licensee: us_part74 (TV channels 2-36, 653-657 MHz) plus the Part 15 \
              614-616 (mics only) and 657-663 MHz bands",
    segments: &US_PART74_PART15_SEGMENTS,
};

pub const REGIONS: [&Region<'static>; 4] =
    [&US_PART15, &US_PART15_HAWAII, &US_PART74, &US_PART74_PART15];

pub fn region_by_name(name: &str) -> Option<&'static Region<'static>> {
    REGIONS.iter().copied().find(|r| r.name == name)
}
