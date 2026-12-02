// SPDX-License-Identifier: AGPL-3.0-or-later
//! State/command bridge. The Pico owns navigation, edits and rendering; the audio task
//! remains the sole route executor. No screen layout or raw button events on this link.
use crate::{board, bsp, i2c_guard, ral, RACK_LINK};
type PanelBus = i2c_guard::YieldingLpi2c;
fn carrier_khz() -> u32 { crate::CARRIER_KHZ }
fn port_underruns() -> u32 { crate::FlexIoTx::stats().1 }
/// No channel plan goes to this rack's panel, and its radio reports no pick.
fn channel_plan() -> Option<osrf_panel::chanplan::Plan> { None }
fn radio_selection(_khz: u32) -> Option<(heapless::String<8>, u16)> { None }
/// Nothing else on this rack's panel bus.
async fn between_exchanges(_bus: &mut PanelBus) {}
/// No system-settings registers on this rack (it has no settings path for them).
struct SystemHost;
impl SystemHost {
    fn new() -> Self { SystemHost }
    fn connect(&mut self, _schema: u8) {}
    async fn service(&mut self, _bus: &mut PanelBus) -> Result<(), osrf_panel::host::HostError<i2c_guard::Error>> { Ok(()) }
}

#[embassy_executor::task]
pub async fn task(instance: ral::lpi2c::LPI2C3, scl: bsp::pins::t41::P16, sda: bsp::pins::t41::P17) {
    let mut timed = i2c_guard::timed(instance, scl, sda, board::Lpi2cClockSpeed::KHz100);
    timed.panel_internal_pullups_25khz();
    let _ = timed.wait_idle(embassy_time::Duration::from_millis(5));
    ControlPoll(serve(i2c_guard::YieldingLpi2c::new(timed))).await;
}
include!("../../common/rack_panel_host.rs");

fn report_panel(_: bool, _: u32, _: u32, _: u32) {}
