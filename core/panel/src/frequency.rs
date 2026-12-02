// SPDX-License-Identifier: AGPL-3.0-or-later
//! Small reusable input rules. No I/O and no radio-mode inference.
/// Next manual frequency on a zero-origin kHz grid. An off-grid group/channel
/// frequency snaps to the next grid point in the requested direction; it does
/// not round and then skip another step. API/group selections remain precise.
pub fn frequency_step(khz: u32, direction: i8, min: u32, max: u32, step: u32) -> Option<u32> {
    if step == 0 || min > max || !matches!(direction, -1 | 1) {
        return None;
    }
    let first = min
        .checked_add(step - 1)?
        .checked_div(step)?
        .checked_mul(step)?;
    let last = (max / step) * step;
    if first > last {
        return None;
    }
    let next = if direction > 0 {
        (khz / step).checked_add(1)?.checked_mul(step)?
    } else {
        khz.saturating_sub(1) / step * step
    };
    Some(next.clamp(first, last))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn precise_group_frequency_snaps_directionally() {
        assert_eq!(frequency_step(471552, 1, 470000, 500000, 25), Some(471575));
        assert_eq!(frequency_step(471552, -1, 470000, 500000, 25), Some(471550));
        assert_eq!(frequency_step(471550, 1, 470000, 500000, 25), Some(471575));
        assert_eq!(frequency_step(471550, -1, 470000, 500000, 25), Some(471525));
    }
    #[test]
    fn respects_limits_and_handles_invalid_grid() {
        assert_eq!(frequency_step(470001, -1, 470001, 500001, 25), Some(470025));
        assert_eq!(frequency_step(500001, 1, 470001, 500001, 25), Some(500000));
        assert_eq!(frequency_step(471552, 1, 470001, 470002, 25), None);
        assert_eq!(frequency_step(471552, 1, 470000, 500000, 0), None);
        assert_eq!(frequency_step(471552, 0, 470000, 500000, 25), None);
    }
}
