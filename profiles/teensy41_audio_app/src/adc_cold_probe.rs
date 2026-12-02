// SPDX-License-Identifier: AGPL-3.0-or-later
//! Passive boot diagnostic. No LPI2C START/STOP, bus recovery, or addressed ADC commands.
//! A USB warm reset does not power-cycle the ADC; the run must be labelled accordingly.
use crate::{boot_step, bsp, hal, ral};
use embassy_time::{Instant, Timer};

pub async fn run(
    controller: ral::lpi2c::LPI2C1,
    _scl: bsp::pins::t41::P19,
    _sda: bsp::pins::t41::P18,
) -> ! {
    const MASK: u32 = (1 << 16) | (1 << 17);
    const _: () = assert!(<bsp::pins::t41::P19 as hal::iomuxc::gpio::Pin<1>>::OFFSET == 16);
    const _: () = assert!(<bsp::pins::t41::P18 as hal::iomuxc::gpio::Pin<1>>::OFFSET == 17);
    let gpio = unsafe { ral::gpio::GPIO1::instance() };
    let iomux = unsafe { ral::iomuxc::IOMUXC::instance() };
    let gpr = unsafe { ral::iomuxc_gpr::IOMUXC_GPR::instance() };
    let before_mcr = ral::read_reg!(ral::lpi2c, controller, MCR);
    let before_mux_scl = ral::read_reg!(ral::iomuxc, iomux, SW_MUX_CTL_PAD_GPIO_AD_B1_00);
    let before_mux_sda = ral::read_reg!(ral::iomuxc, iomux, SW_MUX_CTL_PAD_GPIO_AD_B1_01);
    // The BSP enables the peripheral clock but no LPI2C driver has been constructed.
    // Disable its controller explicitly, without calling the HAL constructor or touching
    // its FIFO. Consume these pins here so no other task can initialize them.
    ral::modify_reg!(ral::lpi2c, controller, MCR, MEN: 0);
    unsafe {
        let mut ccm = ral::ccm::CCM::instance();
        hal::ccm::clock_gate::gpio::<1>().set(&mut ccm, hal::ccm::clock_gate::ON);
    }
    ral::modify_reg!(ral::gpio, gpio, GDIR, |r| r & !MASK);
    ral::modify_reg!(ral::iomuxc_gpr, gpr, GPR26, |r| r & !MASK);
    // GPIO inputs with the same internal 22k pulls as normal ADC operation. There is no
    // output-enable or output-data write, and no attempt to clock or reset the target.
    ral::modify_reg!(ral::iomuxc, iomux, SW_PAD_CTL_PAD_GPIO_AD_B1_00, PKE: 1, PUE: 1, PUS: 3);
    ral::modify_reg!(ral::iomuxc, iomux, SW_PAD_CTL_PAD_GPIO_AD_B1_01, PKE: 1, PUE: 1, PUS: 3);
    ral::write_reg!(ral::iomuxc, iomux, SW_MUX_CTL_PAD_GPIO_AD_B1_00, 0x15);
    ral::write_reg!(ral::iomuxc, iomux, SW_MUX_CTL_PAD_GPIO_AD_B1_01, 0x15);
    defmt::info!("ADC COLD PROBE: inputs only, before any ADC setup/recovery or SAI/panel/radio initialization; power-cycle classification supplied by operator");
    defmt::info!("ADC COLD PROBE: entry_us={} prior_MCR={=u32:#x} prior_mux_scl={=u32:#x} prior_mux_sda={=u32:#x}", Instant::now().as_micros(), before_mcr, before_mux_scl, before_mux_sda);
    let mut previous = 4u32;
    let mut samples = 0u32;
    let mut high_sda = 0u32;
    loop {
        let levels = (ral::read_reg!(ral::gpio, gpio, PSR) >> 16) & 3;
        samples += 1;
        if levels & 2 != 0 {
            high_sda += 1;
        }
        if levels != previous || samples % 100 == 0 {
            defmt::info!("ADC COLD PROBE: t_us={} sample={} SCL={} SDA={} SDA_high_samples={} GDIR16/17={} MCR={=u32:#x}; no bus commands", Instant::now().as_micros(), samples, levels&1, (levels>>1)&1, high_sda, (ral::read_reg!(ral::gpio,gpio,GDIR)>>16)&3, ral::read_reg!(ral::lpi2c,controller,MCR));
            previous = levels;
        }
        boot_step();
        // Keep serving USB and its 134-baud restore path. The first 100 samples cover
        // roughly 100ms, then retain 100ms sampling with a report every ten seconds.
        Timer::after_millis(if samples < 100 { 1 } else { 100 }).await;
    }
}
