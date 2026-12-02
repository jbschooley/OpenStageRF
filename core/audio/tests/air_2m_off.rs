// SPDX-License-Identifier: AGPL-3.0-or-later
//! A build without the `air-2m` feature (every board image) keeps its buffers and refuses the
//! EXPERIMENTAL ~2 Mb/s layouts' plans, so a pack that hears their profile ids mutes on them
//! as on any profile it cannot build (MP6).  Compiled out when the feature is on (a test run
//! together with `osrf-audio-runtime`, whose tests turn it on).

#[cfg(not(feature = "air-2m"))]
#[test]
fn wide_plans_are_refused_without_the_feature() {
    use osrf_audio::{BlockPlan, PlanError, MAX_BLOCK_BYTES, MAX_MIXES, OCT_MONO, QUAD_STEREO};
    use osrf_link_mode::{layouts, ALL, STANDARD};
    assert_eq!((MAX_MIXES, MAX_BLOCK_BYTES), (4, 64));
    assert!(matches!(BlockPlan::new(&STANDARD, &QUAD_STEREO), Err(PlanError::Layout)));
    assert!(matches!(BlockPlan::new(&STANDARD, &OCT_MONO), Err(PlanError::Layout)));
    // and every 1 Mb/s plan still builds
    for m in ALL {
        for l in layouts::ALL {
            assert!(BlockPlan::new(m, l).is_ok(), "{} {l:?}", m.name);
        }
    }
}
