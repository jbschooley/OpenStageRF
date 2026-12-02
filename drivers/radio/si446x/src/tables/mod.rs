// SPDX-License-Identifier: AGPL-3.0-or-later
//! WDS-generated modem tables and the C2 ROM patch (see `tables/README.md`
//! for how they are made and `tables/wds2rs.py` for the conversion).  Each
//! table module exports `TABLE` for [`crate::Si446x::load_table_with`],
//! `XO_HZ`, and `FOR_PATCH` (whether WDS assumed the patch).  The tables
//! are register settings under the project licenses; the patch module is
//! Silicon Labs firmware under its own (`tables/wds/LICENSE-NOTICE.md`).

/// Silicon Labs' ROM patch for the Si446x C2 silicon (ROM id 3, patch 27),
/// which WDS assumes for every table below.
pub mod patch_c2;

/// 2-GFSK, 100 kb/s, 50 kHz deviation, 470 MHz, 30 MHz crystal, AFC on;
/// the bring-up link.
pub mod gfsk2_100k_50k_30m;
/// 2-GFSK, 500 kb/s, 125 kHz deviation (index 0.5), 470 MHz: the
/// `single_narrow` carrier.
pub mod gfsk2_500k_125k_30m;
/// 4-GFSK, 330 ksym/s = 660 kb/s, inner deviation 41.25 kHz (outer
/// 123.75 kHz, index 0.25): the `narrow` carrier, one stereo mix at a
/// declared ~0.9 MHz (`core/stream::NARROW_660K`).
pub mod gfsk4_330k_124k_30m;
/// 4-GFSK 496.672 ksym/s (run at 496.506), inner deviation 62.5 kHz (outer 187.5 kHz), the dual
/// carrier's rate for exact 48 kHz audio with one settle block before each header (101
/// no-audio periods in 30 000, 2026-09-30; generated for a miscounted 101).
pub mod gfsk4_496k_187k_30m;
/// 4-GFSK 495.182 ksym/s, inner deviation 62.5 kHz (outer 187.5 kHz): the dual carrier
/// without packet-handler headers (`osrf_stream::phy::DUAL_RAW`, 2026-09-30), whose only
/// audio-less periods are the 11 control ones in 30 000.
pub mod gfsk4_495k_187k_30m;
/// 4-GFSK 495.000 ksym/s, inner deviation 62.5 kHz (outer 187.5 kHz): the gapless dual
/// carrier, exactly 3000 periods a second with control in band (2026-10-01).
pub mod gfsk4_495k0_187k_30m;
/// 4-GFSK 497.171 ksym/s, inner deviation 62.5 kHz (outer 187.5 kHz, index 0.25): the
/// dual carrier at the rate that makes the stream's audio exactly 48 kHz
/// (`osrf_stream::DUAL_994K`, 2026-09-30).
pub mod gfsk4_497k_187k_30m;
/// 4-GFSK, 498 ksym/s, inner deviation 50 kHz (outer 150 kHz, index
/// 0.20): the tighter alternative for the mask, to be measured against
/// the link's error rate.
pub mod gfsk4_498k_150k_30m;
/// 4-GFSK, 498 ksym/s = 996 kb/s (the stream framing's rate until 2026-09-30),
/// inner deviation 62.5 kHz (outer 187.5 kHz, index 0.25): the `dual`
/// carrier at a declared 1.3 MHz per the WMAS mask simulation.
pub mod gfsk4_498k_187k_30m;
/// 4-GFSK, 500 ksym/s = 1 Mb/s, inner deviation 83.3 kHz (outer 250 kHz),
/// 470 MHz: the `dual` carrier.
pub mod gfsk4_500k_250k_30m;
