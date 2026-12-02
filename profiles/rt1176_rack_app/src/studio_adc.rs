// SPDX-License-Identifier: AGPL-3.0-or-later
//! Boot clock/pad preparation. Runtime ADC and panel transactions belong exclusively to M4,
//! except when the M4 is not started this boot ([`bring_up_without_m4`]).
use crate::board::clocks::{self, lpcg, mux, root};
use crate::board::pads::{self, ctl, sig::{I2cScl, I2cSda}, PadFn};
use crate::{map, ral};
/// Open drain with the pad's own pull-up (ADC 1's pads have none on the carrier).
const I2C: u32 = ctl::ODE | ctl::PUE | ctl::PUS_UP;
/// ADC 2's bus, LPI2C1 on J802-5/6, the panel's too.
pub fn prepare_adc2_pins(
    ccm: &ral::ccm::CCM,
    scl: &mut map::RackAdc2Scl,
    sda: &mut map::RackAdc2Sda,
) {
    bus::<{ map::RACK_ADC2_LPI2C }, _, _>(ccm, root::LPI2C1, lpcg::LPI2C1, scl, sda);
}
/// ADC 1's bus, LPI2C4 on J802-1/3 (`map` module doc).
pub fn prepare_adc1_pins(
    ccm: &ral::ccm::CCM,
    scl: &mut map::RackAdc1Scl,
    sda: &mut map::RackAdc1Sda,
) {
    bus::<{ map::RACK_ADC1_LPI2C }, _, _>(ccm, root::LPI2C4, lpcg::LPI2C4, scl, sda);
}
fn bus<const N: u8, C: PadFn<I2cScl<N>>, D: PadFn<I2cSda<N>>>(
    ccm: &ral::ccm::CCM,
    clock_root: usize,
    gate: usize,
    scl: &mut C,
    sda: &mut D,
) {
    clocks::set_gate(ccm, gate, false);
    clocks::set_root(ccm, clock_root, mux::OSC_24M, 1);
    clocks::set_gate(ccm, gate, true);
    pads::set_ctl(scl, I2C);
    pads::set_ctl(sda, I2C);
    pads::mux::<I2cScl<N>, _>(scl);
    pads::mux::<I2cSda<N>, _>(sda);
}

/// The ADCs set up by this core when the M4, which owns them, is not started (the SDRAM test
/// failed, or the web UI's copy there did not match its CRC): without this the rack would
/// transmit silence on every mix.  The M4's set-up exactly (its configuration, three tries
/// 50 ms apart, up to 3 s for both to report running) on the same buses, once, at boot and
/// before the radio streams, so the blocking I2C here holds up no audio; `control.adc1` /
/// `adc2` set as the M4 sets them.  No later health check in this mode: a blocking I2C read on
/// this core while the radio streams would run its 0.4 ms transmit ring dry, and the M4's
/// check needs the M4.  The panel (also the M4's) stays dark.
pub async fn bring_up_without_m4(
    ccm: &ral::ccm::CCM,
    adc1: (&mut map::RackAdc1Scl, &mut map::RackAdc1Sda),
    adc2: (&mut map::RackAdc2Scl, &mut map::RackAdc2Sda),
) {
    use crate::board::hal::lpi2c::{ClockSpeed, Lpi2c, Timing};
    use crate::i2c_guard::{Bus, TimedLpi2c};
    use osrf_driver_audio_pcm186x::{Error, Pcm186x};
    use osrf_rt1176_ipc::control::adc;
    prepare_adc1_pins(ccm, adc1.0, adc1.1);
    prepare_adc2_pins(ccm, adc2.0, adc2.1);
    let timing = Timing::ideal(clocks::OSC_HZ, ClockSpeed::KHz100);
    // SAFETY: LPI2C4 and LPI2C1, the M4's, which is held in reset this boot
    let i2c1 = Lpi2c::without_pins(unsafe { ral::lpi2c::LPI2C4::instance() }, &timing);
    let i2c2 = Lpi2c::without_pins(unsafe { ral::lpi2c::LPI2C1::instance() }, &timing);
    let bus1 = Bus::on_ports::<{ map::RACK_ADC1_I2C_PORT }, { map::RACK_ADC1_I2C_PORT }, _, _, _, _>(adc1.0, adc1.1);
    let bus2 = Bus::on_ports::<{ map::RACK_ADC2_SCL_PORT }, { map::RACK_ADC2_SDA_PORT }, _, _, _, _>(adc2.0, adc2.1);
    let mut adcs = [Pcm186x::new(Blocking(TimedLpi2c::new(i2c1, bus1))), Pcm186x::new(Blocking(TimedLpi2c::new(i2c2, bus2)))];
    let mut state = [adc::NOT_RUNNING; 2];
    for (a, st) in adcs.iter_mut().zip(state.iter_mut()) {
        *st = match a.init_retry(&crate::adc_config::CONFIG, &mut embassy_time::Delay, 3, 50).await {
            Ok(()) => adc::NOT_RUNNING,
            Err(Error::I2c(e)) => match embedded_hal::i2c::Error::kind(&e) {
                embedded_hal::i2c::ErrorKind::NoAcknowledge(_) => adc::NO_ACK,
                _ => adc::BUS_ERROR,
            },
        };
        crate::radio_off::boot_step();
    }
    let start = embassy_time::Instant::now();
    while state.contains(&adc::NOT_RUNNING) && start.elapsed().as_millis() < 3_000 {
        for (a, st) in adcs.iter_mut().zip(state.iter_mut()) {
            if *st == adc::NOT_RUNNING && a.status().await.is_ok_and(|s| s.running()) {
                *st = adc::RUNNING;
            }
        }
        crate::radio_off::boot_step();
        if state.contains(&adc::NOT_RUNNING) {
            embassy_time::Timer::after_millis(100).await;
        }
    }
    let c = &osrf_rt1176_ipc::shared().control;
    c.adc1.store(state[0], core::sync::atomic::Ordering::Release);
    c.adc2.store(state[1], core::sync::atomic::Ordering::Release);
}

/// The guarded blocking LPI2C as the driver's async bus (boot only: nothing else runs yet).
struct Blocking(crate::i2c_guard::TimedLpi2c);
impl embedded_hal_async::i2c::ErrorType for Blocking {
    type Error = crate::i2c_guard::Error;
}
impl embedded_hal_async::i2c::I2c for Blocking {
    async fn transaction(&mut self, address: u8, operations: &mut [embedded_hal::i2c::Operation<'_>]) -> Result<(), Self::Error> {
        embedded_hal::i2c::I2c::transaction(&mut self.0, address, operations)
    }
}
