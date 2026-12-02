// SPDX-License-Identifier: AGPL-3.0-or-later
//! A 1 MHz free-running count on GPT1 (its clock root from the 24 MHz crystal, divided by 24):
//! the time base for delays, the heartbeat and the defmt timestamps.  No interrupts.

use crate::board::clocks::{self, lpcg, mux, root};
use crate::ral;

fn gpt1() -> ral::gpt::GPT1 {
    // SAFETY: GPT1's registers; after `init` this module only reads the counter
    unsafe { ral::gpt::GPT1::instance() }
}

/// GPT1 at 1 MHz, counting up from 0 and wrapping at 2^32 (71 minutes).
pub fn init(ccm: &ral::ccm::CCM) {
    clocks::set_gate(ccm, lpcg::GPT1, false);
    clocks::set_root(ccm, root::GPT1, mux::OSC_24M, 24);
    clocks::set_gate(ccm, lpcg::GPT1, true);
    let g = gpt1();
    ral::write_reg!(ral::gpt, g, CR, 0);
    ral::write_reg!(ral::gpt, g, CR, SWR: 1);
    while ral::read_reg!(ral::gpt, g, CR, SWR == 1) {}
    ral::write_reg!(ral::gpt, g, PR, 0);
    // CLKSRC 1: the peripheral clock (the GPT1 root); free-run; reset the counter on enable
    ral::write_reg!(ral::gpt, g, CR, CLKSRC: 1, FRR: 1, ENMOD: 1);
    ral::modify_reg!(ral::gpt, g, CR, EN: 1);
}

/// Microseconds since `init`, wrapping.
pub fn now_us() -> u32 {
    ral::read_reg!(ral::gpt, gpt1(), CNT)
}

/// Busy-wait at least `us` microseconds.
pub fn delay_us(us: u32) {
    let start = now_us();
    while now_us().wrapping_sub(start) <= us {}
}

/// The codec driver's delay.
pub struct Delay;

impl embedded_hal_async::delay::DelayNs for Delay {
    async fn delay_ns(&mut self, ns: u32) {
        delay_us(ns.div_ceil(1000));
    }
}

defmt::timestamp!("{=u32:us}", now_us());
