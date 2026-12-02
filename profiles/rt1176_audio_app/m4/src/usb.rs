// SPDX-License-Identifier: AGPL-3.0-or-later
//! USB1 as a CDC ACM port on the M4, polled, no interrupts: the same device the M7's logger
//! (imxrt-log's usbd backend, `vendor/imxrt-log/src/usbd.rs`) presents, with its settings
//! (high speed, 512-byte bulk packets, 64-byte EP0, hardware zero-length packets on every
//! endpoint, VID/PID 0x5824/0x27DD, no serial number so the host names the port by its
//! location, as before).  Only the product string differs, so the host shows which core serves
//! the port.
//!
//! What goes out: one raw reply packet from the update path first (`\0OSRF:<text>\0`, as the
//! M7's), else the next run of the M7's defmt bytes from the shared ring (at most one packet a
//! poll).  What comes in goes to `update::on_host_bytes`.  A host that sets 134 baud asks for
//! the boot ROM's serial downloader: the M4 passes that to the M7 (`req::SERIAL_DOWNLOADER`).

use core::mem::MaybeUninit;
use core::sync::atomic::Ordering::*;

use imxrt_ral as ral;
use osrf_rt1176_ipc as ipc;
use usb_device::bus::UsbBusAllocator;
use usb_device::device::{StringDescriptors, UsbDevice, UsbDeviceBuilder, UsbDeviceState, UsbVidPid};
use usbd_serial::CdcAcmClass;

type Bus = imxrt_usbd::BusAdapter;

const VID_PID: UsbVidPid = UsbVidPid(0x5824, 0x27dd);
const PRODUCT: &str = "OpenStageRF RT1176 (M4)";
/// High-speed bulk packets.
const MAX_PACKET_SIZE: usize = 512;
const EP0_CONTROL_PACKET_SIZE: usize = 64;
const ENDPOINT_BYTES: usize = MAX_PACKET_SIZE * 2 + EP0_CONTROL_PACKET_SIZE * 2 + 128;
/// The controller's DMA reads and writes these: OCRAM, not this core's TCM (memory.x).
#[link_section = ".ocram.usb_endpoint_memory"]
static ENDPOINT_MEMORY: imxrt_usbd::EndpointMemory<ENDPOINT_BYTES> = imxrt_usbd::EndpointMemory::new();
#[link_section = ".ocram.usb_endpoint_state"]
static ENDPOINT_STATE: imxrt_usbd::EndpointState<6> = imxrt_usbd::EndpointState::new();

static mut BUS: MaybeUninit<UsbBusAllocator<Bus>> = MaybeUninit::uninit();

/// One raw reply for the host (0 length = none).
static mut REPLY: [u8; 64] = [0; 64];
static mut REPLY_LEN: usize = 0;

/// Queue a raw packet for the host (at most 64 bytes); `false` if one is still queued.
pub fn send_raw(bytes: &[u8]) -> bool {
    // SAFETY: this core's single thread (no interrupts)
    unsafe {
        if bytes.is_empty() || bytes.len() > 64 || REPLY_LEN != 0 {
            return false;
        }
        (&mut *core::ptr::addr_of_mut!(REPLY))[..bytes.len()].copy_from_slice(bytes);
        REPLY_LEN = bytes.len();
    }
    true
}

/// The USB PHY's PLL restarted: imxrt-hal 0.6's `usbphy::restart_pll` (its 1170 driver),
/// written out here because imxrt-hal is the M7's build.
fn restart_pll(phy: &ral::usbphy::USBPHY1) {
    ral::write_reg!(ral::usbphy, phy, PLL_SIC_CLR, PLL_POWER: 1, PLL_REG_ENABLE: 1, PLL_ENABLE: 1, PLL_EN_USB_CLKS: 1);
    ral::write_reg!(ral::usbphy, phy, PLL_SIC_SET, PLL_BYPASS: 1);
    loop {
        if ral::read_reg!(ral::usbphy, phy, PLL_SIC, PLL_REG_ENABLE == 0) {
            ral::write_reg!(ral::usbphy, phy, PLL_SIC_SET, PLL_REG_ENABLE: 1);
            continue;
        }
        if ral::read_reg!(ral::usbphy, phy, PLL_SIC, PLL_POWER == 0) {
            ral::write_reg!(ral::usbphy, phy, PLL_SIC_SET, PLL_POWER: 1);
            continue;
        }
        if ral::read_reg!(ral::usbphy, phy, PLL_SIC, PLL_BYPASS == 1) {
            ral::write_reg!(ral::usbphy, phy, PLL_SIC_CLR, PLL_BYPASS: 1);
            continue;
        }
        if ral::read_reg!(ral::usbphy, phy, PLL_SIC, PLL_ENABLE == 0) {
            ral::write_reg!(ral::usbphy, phy, PLL_SIC_SET, PLL_ENABLE: 1);
            continue;
        }
        if ral::read_reg!(ral::usbphy, phy, PLL_SIC, PLL_EN_USB_CLKS == 0) {
            ral::write_reg!(ral::usbphy, phy, PLL_SIC_SET, PLL_EN_USB_CLKS: 1);
            continue;
        }
        break;
    }
    while ral::read_reg!(ral::usbphy, phy, PLL_SIC, PLL_LOCK == 0) {}
}

pub struct Usb {
    class: CdcAcmClass<'static, Bus>,
    device: UsbDevice<'static, Bus>,
    configured: bool,
}

impl Usb {
    /// USB1 from scratch (the PHY and the controller are reset by imxrt-usbd's initialize).
    /// The M7 has turned USB1's clock gate on and detached; it no longer touches USB1.  Called
    /// once.
    pub fn start() -> Usb {
        // SAFETY: USB1, its non-core registers and its PHY: the M7 handed them over (cmd::USB)
        let (usb, usbnc, usbphy) = unsafe {
            (ral::usb::USB1::instance(), ral::usbnc::USBNC1::instance(), ral::usbphy::USBPHY1::instance())
        };
        restart_pll(&usbphy);
        // SAFETY: the bus and class are used only from `poll`, in this core's one thread
        let bus = unsafe {
            imxrt_usbd::BusAdapter::without_critical_sections(
                imxrt_usbd::Instances { usb, usbnc, usbphy },
                &ENDPOINT_MEMORY,
                &ENDPOINT_STATE,
                imxrt_usbd::Speed::High,
            )
        };
        bus.set_interrupts(false);
        // SAFETY: called once (main starts USB once); BUS lives for the program
        let alloc: &'static UsbBusAllocator<Bus> = unsafe {
            let p = &mut *core::ptr::addr_of_mut!(BUS);
            p.write(UsbBusAllocator::new(bus))
        };
        let class = CdcAcmClass::new(alloc, MAX_PACKET_SIZE as u16);
        let device = UsbDeviceBuilder::new(alloc, VID_PID)
            .strings(&[StringDescriptors::default().product(PRODUCT)])
            .unwrap()
            .device_class(usbd_serial::USB_CLASS_CDC)
            .max_packet_size_0(EP0_CONTROL_PACKET_SIZE as u8)
            .unwrap()
            .build();
        for idx in 1..8 {
            for dir in [usb_device::UsbDirection::In, usb_device::UsbDirection::Out] {
                device.bus().enable_zlt(usb_device::endpoint::EndpointAddress::from_parts(idx, dir));
            }
        }
        Usb { class, device, configured: false }
    }

    pub fn poll(&mut self) {
        let sh = ipc::shared();
        self.device.poll(&mut [&mut self.class]);
        if self.device.state() != UsbDeviceState::Configured {
            if self.configured {
                sh.m4_usb_configured.store(0, Relaxed);
            }
            self.configured = false;
            return;
        }
        if !self.configured {
            self.device.bus().configure();
            self.configured = true;
            sh.m4_usb_configured.store(1, Relaxed);
        }
        let rate = self.class.line_coding().data_rate();
        sh.m4_host_rate.store(rate, Relaxed);
        if rate == 134 && sh.m4_req.load(Relaxed) == ipc::req::NONE {
            sh.m4_req.store(ipc::req::SERIAL_DOWNLOADER, Release);
        }
        let mut rx = [0u8; MAX_PACKET_SIZE];
        if let Ok(n) = self.class.read_packet(&mut rx) {
            if n > 0 {
                crate::update::on_host_bytes(&rx[..n]);
            }
        }
        // SAFETY: this core's single thread
        let reply = unsafe { REPLY_LEN };
        if reply != 0 {
            // SAFETY: as above
            let bytes = unsafe { &(&*core::ptr::addr_of!(REPLY))[..reply] };
            if self.class.write_packet(bytes).is_ok() {
                // SAFETY: as above
                unsafe { REPLY_LEN = 0 };
            }
            return;
        }
        let data = sh.ring_peek();
        if !data.is_empty() {
            if let Ok(n) = self.class.write_packet(&data[..data.len().min(MAX_PACKET_SIZE)]) {
                sh.ring_release(n);
                sh.m4_tx_bytes.store(sh.m4_tx_bytes.load(Relaxed).wrapping_add(n as u32), Relaxed);
            }
        }
    }
}
