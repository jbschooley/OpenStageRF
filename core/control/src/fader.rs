// SPDX-License-Identifier: AGPL-3.0-or-later
//! The fader law (API.md §2.3): 0..1 to -90..+10 dB in four linear
//! segments, 0 dB at 0.75.  The web UI's faders and OSC's `/osrf/n/...`
//! addresses both use it; the UI carries a copy in `web/control/app.js`.

/// (norm, dB) breakpoints.
pub const POINTS: [(f32, f32); 5] = [
    (0.0, -90.0),
    (0.0625, -60.0),
    (0.25, -30.0),
    (0.5, -10.0),
    (1.0, 10.0),
];

pub fn norm_to_db(n: f32) -> f32 {
    let n = if n.is_nan() { 0.0 } else { n.clamp(0.0, 1.0) };
    for w in POINTS.windows(2) {
        let ((n0, d0), (n1, d1)) = (w[0], w[1]);
        if n <= n1 {
            return d0 + (n - n0) * (d1 - d0) / (n1 - n0);
        }
    }
    10.0
}

pub fn db_to_norm(db: f32) -> f32 {
    let db = if db.is_nan() {
        -90.0
    } else {
        db.clamp(-90.0, 10.0)
    };
    for w in POINTS.windows(2) {
        let ((n0, d0), (n1, d1)) = (w[0], w[1]);
        if db <= d1 {
            return n0 + (db - d0) * (n1 - n0) / (d1 - d0);
        }
    }
    1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoints_and_inverse() {
        assert_eq!(norm_to_db(0.75), 0.0);
        assert_eq!(norm_to_db(0.0), -90.0);
        assert_eq!(norm_to_db(1.0), 10.0);
        assert_eq!(norm_to_db(0.25), -30.0);
        for k in 0..=100 {
            let n = k as f32 / 100.0;
            assert!((db_to_norm(norm_to_db(n)) - n).abs() < 1e-4, "{n}");
        }
        assert_eq!(db_to_norm(-200.0), 0.0);
        assert_eq!(db_to_norm(40.0), 1.0);
    }
}
