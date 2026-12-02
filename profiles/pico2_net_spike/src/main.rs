// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![no_main]

//! Control-API transport spike on the Pico 2 (plan §3.10, D13).
//!
//! Two network devices, two `embassy-net` stacks, one behaviour: a TCP
//! responder on port 80 that answers any connection with a status line.
//!
//! * **Ethernet**: a WIZnet W5500 module on SPI0 with its own chip
//!   select, interrupt and reset — on the bench the SX1262's pins (MISO
//!   16, CS 17, SCK 18, MOSI 19, INT 20, RST 26), which is where the
//!   H3 board puts it next to the display.  DHCP.
//! * **USB**: the RP2350's own USB as a CDC-NCM network device, static
//!   `192.168.7.1/24` so a laptop on the cable reaches it with no DHCP
//!   server on our side.
//!
//! Compile-only until a W5500 board is on the bench; what it proves
//! today is that `embassy-net` 0.9, `embassy-net-wiznet` 0.3 and
//! `embassy-usb` 0.6's CDC-NCM class build together against
//! `embassy-rp` 0.9 on this target, with the memory these stacks take
//! (`StackResources`, packet queues) visible in the map.
//!
//! What a laptop should see once the board runs: `nc <addr> 80` on
//! either interface prints `osrf pico2 net spike: <iface> up` and the
//! connection closes.

use embassy_executor::Spawner;
use embassy_net::tcp::TcpSocket;
use embassy_net::{Ipv4Address, Ipv4Cidr, Stack, StackResources};
use embassy_rp::clocks::RoscRng;
use embassy_rp::gpio::{Input, Level, Output, Pull};
use embassy_rp::peripherals::{SPI0, USB};
use embassy_rp::spi::{Async, Spi};
use embassy_rp::usb::Driver as UsbDriver;
use embassy_rp::{bind_interrupts, spi, usb};
use embassy_time::{Delay, Duration, Timer};
use embassy_usb::class::cdc_ncm::embassy_net::{
    Device as NcmDevice, Runner as NcmRunner, State as NcmNetState,
};
use embassy_usb::class::cdc_ncm::{CdcNcmClass, State as NcmState};
use embassy_usb::{Builder, UsbDevice};
use embedded_hal_bus::spi::ExclusiveDevice;
use embedded_io_async::Write;
use static_cell::StaticCell;

use defmt_rtt as _;
use panic_probe as _;

bind_interrupts!(struct Irqs {
    USBCTRL_IRQ => usb::InterruptHandler<USB>;
});

/// USB network MTU: Ethernet frames, as the NCM class expects.
const MTU: usize = 1514;

type W5500Spi = ExclusiveDevice<Spi<'static, SPI0, Async>, Output<'static>, Delay>;
type EthRunner = embassy_net_wiznet::Runner<
    'static,
    embassy_net_wiznet::chip::W5500,
    W5500Spi,
    Input<'static>,
    Output<'static>,
>;

#[embassy_executor::task]
async fn eth_chip_task(runner: EthRunner) -> ! {
    runner.run().await
}

#[embassy_executor::task]
async fn eth_net_task(
    mut runner: embassy_net::Runner<'static, embassy_net_wiznet::Device<'static>>,
) -> ! {
    runner.run().await
}

#[embassy_executor::task]
async fn usb_device_task(mut device: UsbDevice<'static, UsbDriver<'static, USB>>) -> ! {
    device.run().await
}

#[embassy_executor::task]
async fn usb_ncm_task(class: NcmRunner<'static, UsbDriver<'static, USB>, MTU>) -> ! {
    class.run().await
}

#[embassy_executor::task]
async fn usb_net_task(mut runner: embassy_net::Runner<'static, NcmDevice<'static, MTU>>) -> ! {
    runner.run().await
}

/// Answer every TCP connection on port 80 with one status line.
#[embassy_executor::task(pool_size = 2)]
async fn responder(stack: Stack<'static>, iface: &'static str) -> ! {
    let mut rx = [0u8; 1024];
    let mut tx = [0u8; 1024];
    loop {
        let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
        socket.set_timeout(Some(Duration::from_secs(10)));
        if let Err(e) = socket.accept(80).await {
            defmt::warn!("{}: accept: {:?}", iface, e);
            Timer::after_millis(100).await;
            continue;
        }
        defmt::info!("{}: connection from {:?}", iface, socket.remote_endpoint());
        let mut line = heapless::String::<64>::new();
        let _ = core::fmt::Write::write_fmt(
            &mut line,
            format_args!("osrf pico2 net spike: {} up\n", iface),
        );
        let _ = socket.write_all(line.as_bytes()).await;
        let _ = socket.flush().await;
        socket.close();
        Timer::after_millis(10).await;
        socket.abort();
    }
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let p = embassy_rp::init(Default::default());
    defmt::info!("OpenStageRF net spike — Pico 2");
    let mut rng = RoscRng;
    let seed = |r: &mut RoscRng| ((r.next_u32() as u64) << 32) | r.next_u32() as u64;

    // ── Ethernet: W5500 on SPI0 ──────────────────────────────────────
    let mut cfg = spi::Config::default();
    cfg.frequency = 25_000_000;
    let bus = Spi::new(
        p.SPI0, p.PIN_18, p.PIN_19, p.PIN_16, p.DMA_CH0, p.DMA_CH1, cfg,
    );
    let cs = Output::new(p.PIN_17, Level::High);
    let spi_dev = ExclusiveDevice::new(bus, cs, Delay).unwrap();
    let int = Input::new(p.PIN_20, Pull::Up);
    let rst = Output::new(p.PIN_26, Level::High);
    // A locally administered MAC; the product derives one from its id.
    let eth_mac = [0x02, 0x4F, 0x53, 0x52, 0x46, 0x01];
    static ETH_STATE: StaticCell<embassy_net_wiznet::State<4, 4>> = StaticCell::new();
    let eth_state = ETH_STATE.init(embassy_net_wiznet::State::new());
    match embassy_net_wiznet::new(eth_mac, eth_state, spi_dev, int, rst).await {
        Ok((device, runner)) => {
            spawner.spawn(eth_chip_task(runner).unwrap());
            static ETH_RES: StaticCell<StackResources<3>> = StaticCell::new();
            let (stack, net_runner) = embassy_net::new(
                device,
                embassy_net::Config::dhcpv4(Default::default()),
                ETH_RES.init(StackResources::new()),
                seed(&mut rng),
            );
            spawner.spawn(eth_net_task(net_runner).unwrap());
            spawner.spawn(responder(stack, "ethernet").unwrap());
            defmt::info!("ethernet: W5500 up, waiting for DHCP");
        }
        Err(e) => defmt::warn!("ethernet: no W5500 ({}); USB only", defmt::Debug2Format(&e)),
    }

    // ── USB: CDC-NCM network device ──────────────────────────────────
    let driver = UsbDriver::new(p.USB, Irqs);
    let mut usb_cfg = embassy_usb::Config::new(0x1209, 0x0001); // pid.codes test id for the spike
    usb_cfg.manufacturer = Some("OpenStageRF");
    usb_cfg.product = Some("Pico 2 net spike");
    usb_cfg.serial_number = Some("spike");
    usb_cfg.max_power = 100;
    usb_cfg.max_packet_size_0 = 64;
    static CONFIG_DESC: StaticCell<[u8; 256]> = StaticCell::new();
    static BOS_DESC: StaticCell<[u8; 256]> = StaticCell::new();
    static MSOS_DESC: StaticCell<[u8; 128]> = StaticCell::new();
    static CONTROL_BUF: StaticCell<[u8; 128]> = StaticCell::new();
    let mut builder = Builder::new(
        driver,
        usb_cfg,
        CONFIG_DESC.init([0; 256]),
        BOS_DESC.init([0; 256]),
        MSOS_DESC.init([0; 128]),
        CONTROL_BUF.init([0; 128]),
    );
    // The host sees `host_mac`; our side of the USB link is `our_mac`.
    let host_mac = [0x02, 0x4F, 0x53, 0x52, 0x46, 0x10];
    let our_mac = [0x02, 0x4F, 0x53, 0x52, 0x46, 0x11];
    static NCM_STATE: StaticCell<NcmState> = StaticCell::new();
    let class = CdcNcmClass::new(&mut builder, NCM_STATE.init(NcmState::new()), host_mac, 64);
    let usb_device = builder.build();
    spawner.spawn(usb_device_task(usb_device).unwrap());
    static NCM_NET_STATE: StaticCell<NcmNetState<MTU, 4, 4>> = StaticCell::new();
    let (ncm_runner, ncm_device) =
        class.into_embassy_net_device::<MTU, 4, 4>(NCM_NET_STATE.init(NcmNetState::new()), our_mac);
    spawner.spawn(usb_ncm_task(ncm_runner).unwrap());
    static USB_RES: StaticCell<StackResources<3>> = StaticCell::new();
    let usb_net_cfg = embassy_net::Config::ipv4_static(embassy_net::StaticConfigV4 {
        address: Ipv4Cidr::new(Ipv4Address::new(192, 168, 7, 1), 24),
        gateway: None,
        dns_servers: Default::default(),
    });
    let (usb_stack, usb_net_runner) = embassy_net::new(
        ncm_device,
        usb_net_cfg,
        USB_RES.init(StackResources::new()),
        seed(&mut rng),
    );
    spawner.spawn(usb_net_task(usb_net_runner).unwrap());
    spawner.spawn(responder(usb_stack, "usb").unwrap());
    defmt::info!("usb: CDC-NCM up at 192.168.7.1");

    loop {
        Timer::after_secs(5).await;
        if let Some(c) = usb_stack.config_v4() {
            defmt::info!("usb: {:?}", c.address);
        }
    }
}
