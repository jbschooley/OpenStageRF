// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_std]
#![no_main]
include!(concat!(env!("OUT_DIR"), "/config.rs"));
use core::{
    cell::Cell,
    future::Future,
    sync::atomic::Ordering::{Acquire, Relaxed, Release},
};
use imxrt_ral as ral;
use osrf_rt1176_ipc as ipc;
use ipc::control::adc;
mod board {
    pub use imxrt_hal as hal;
    pub use imxrt_iomuxc as iomuxc;
    pub mod pads {
        pub mod ctl {
            pub const DSE_HIGH: u32 = 1 << 1;
            pub const PUE: u32 = 1 << 2;
            pub const PUS_UP: u32 = 1 << 3;
        }
    }
}
#[path = "../../rt1176_rack_app/src/control_line.rs"]
mod control_line;
#[path = "../../rt1176_audio_app/src/i2c_guard.rs"]
mod i2c_guard;
#[path = "../../teensy41_audio_app/src/panel_layouts.rs"]
mod panel_layouts;
#[path = "../../common/rack_control_wire.rs"]
mod wire;
#[path = "../../common/rack_adc_config.rs"]
mod adc_config;
#[path = "../../rt1176_rack_app/src/chanplan.rs"]
mod chanplan;
mod adc_health;
/// The radio's channel pick as the M7's newest state packet reports it (for the frequency the
/// radio is on): (kHz, group name, 1-based channel), for the panel's view.
static SELECTION: critical_section::Mutex<core::cell::RefCell<Option<(u32, heapless::String<8>, u16)>>> =
    critical_section::Mutex::new(core::cell::RefCell::new(None));
#[cfg(feature = "fw-update")]
mod pico_update;
static RACK_LINK: osrf_app_audio_link::RackLink = osrf_app_audio_link::RackLink::new();
mod time {
    pub fn now_us() -> u32 {
        unsafe { core::ptr::read_volatile(0x400e_c024 as *const u32) }
    }
    pub fn delay_us(us: u32) {
        let start = now_us();
        while now_us().wrapping_sub(start) < us {
            core::hint::spin_loop();
        }
    }
}
struct Clock {
    last: critical_section::Mutex<Cell<u32>>,
    high: critical_section::Mutex<Cell<u32>>,
}
embassy_time_driver::time_driver_impl!(static DRIVER:Clock=Clock{last:critical_section::Mutex::new(Cell::new(0)),high:critical_section::Mutex::new(Cell::new(0))});
impl embassy_time_driver::Driver for Clock {
    fn now(&self) -> u64 {
        critical_section::with(|cs| {
            let n = time::now_us();
            let last = self.last.borrow(cs);
            let high = self.high.borrow(cs);
            if n < last.get() {
                high.set(high.get().wrapping_add(1));
            }
            last.set(n);
            ((high.get() as u64) << 32) | n as u64
        })
    }
    // The M4 cooperatively polls its one control future, so timers need no hardware IRQ.
    fn schedule_wake(&self, _: u64, _: &core::task::Waker) {}
}
#[defmt::global_logger]
struct Silent;
unsafe impl defmt::Logger for Silent {
    fn acquire() {}
    unsafe fn release() {}
    unsafe fn write(_: &[u8]) {}
    unsafe fn flush() {}
}
/// A panic recorded in the shared block (`ipc::Shared::set_panic`), then `ready = 3`: the M7
/// logs the text and restarts this core (`profiles/rt1176_rack_app/src/m4_restart.rs`).  Not
/// the message nor the place: any use of the `PanicInfo` keeps every panic site's location and
/// message in the image, 28 KB over the code TCM (measured 2026-10-26).  Instead the words on
/// the stack that look like return addresses into this image's code (odd, inside the code TCM
/// or the OCRAM code), innermost first: `llvm-addr2line -e rack_m4 <addr>` (or llvm-nm) names
/// the panic site among them.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    let mut t = PanicText { buf: [0; 128], n: 0 };
    t.put(b"panic; return addresses on the stack:");
    let mut p = cortex_m::register::msp::read() as usize & !3;
    // the stack is the top of the system TCM (memory.x RAM)
    while p < 0x2002_0000 && t.n + 9 <= t.buf.len() {
        // SAFETY: a word of this core's stack, below its top
        let w = unsafe { core::ptr::read_volatile(p as *const u32) };
        if w & 1 == 1 && ((0x1FFE_0000..0x2000_0000).contains(&w) || (0x2027_D000..0x202B_0000).contains(&w)) {
            t.put(b" ");
            t.hex(w & !1);
        }
        p += 4;
    }
    stopped(&t.buf[..t.n])
}
/// A HardFault (the default handler spins, which the M7 would only see as a stall): its PC and
/// LR recorded as the panic text.
#[cortex_m_rt::exception]
unsafe fn HardFault(ef: &cortex_m_rt::ExceptionFrame) -> ! {
    let mut t = PanicText { buf: [0; 128], n: 0 };
    t.put(b"HardFault at pc ");
    t.hex(ef.pc());
    t.put(b" lr ");
    t.hex(ef.lr());
    stopped(&t.buf[..t.n])
}
fn stopped(text: &[u8]) -> ! {
    let sh = ipc::shared();
    sh.set_panic(text);
    sh.control.ready.store(3, Release);
    loop {
        cortex_m::asm::wfi();
    }
}
struct PanicText {
    buf: [u8; 128],
    n: usize,
}
impl PanicText {
    /// As much of `b` as fits.
    fn put(&mut self, b: &[u8]) {
        let take = b.len().min(self.buf.len() - self.n);
        self.buf[self.n..self.n + take].copy_from_slice(&b[..take]);
        self.n += take;
    }
    /// `v` as eight hex digits.
    fn hex(&mut self, v: u32) {
        let mut d = [0u8; 8];
        for (i, c) in d.iter_mut().enumerate() {
            *c = b"0123456789abcdef"[(v >> (28 - 4 * i)) as usize & 0xF];
        }
        self.put(&d);
    }
}
mod studio_adc {
    use osrf_rt1176_ipc::control::adc;
    /// The panel's one ADC flag (0 not yet, 1 controls online, 2 offline): ADC 1's.
    pub fn panel_control() -> u8 {
        match osrf_rt1176_ipc::shared()
            .control
            .adc1
            .load(core::sync::atomic::Ordering::Acquire)
        {
            0 => 0,
            adc::RUNNING => 1,
            _ => 2,
        }
    }
}
struct PanelBus {
    bus: i2c_guard::TimedLpi2c,
    longest: embassy_time::Duration,
}
impl embedded_hal_async::i2c::ErrorType for PanelBus {
    type Error = i2c_guard::Error;
}
impl embedded_hal_async::i2c::I2c for PanelBus {
    async fn transaction(
        &mut self,
        address: u8,
        operations: &mut [embedded_hal::i2c::Operation<'_>],
    ) -> Result<(), Self::Error> {
        let start = time::now_us();
        let result = embedded_hal::i2c::I2c::transaction(&mut self.bus, address, operations);
        self.longest = self.longest.max(embassy_time::Duration::from_micros(
            time::now_us().wrapping_sub(start) as u64,
        ));
        // the transaction itself blocks: give the loop back between transactions, or a panel
        // configuration (a 512-byte page in 16-byte writes between two identify reads, over
        // 100 ms at 100 kHz) holds off the network for all of it (ping 40-170 ms at every
        // settings change, 2026-10-23)
        YieldOnce(false).await;
        result
    }
}
/// Set when the panel bus yields mid-sequence: the loop skips its quiet interval for that pass.
static PANEL_YIELDED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Pending once, then ready: one pass of the M4 loop between panel transactions.
struct YieldOnce(bool);
impl core::future::Future for YieldOnce {
    type Output = ();
    fn poll(mut self: core::pin::Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> core::task::Poll<()> {
        if self.0 {
            core::task::Poll::Ready(())
        } else {
            self.0 = true;
            PANEL_YIELDED.store(true, core::sync::atomic::Ordering::Relaxed);
            cx.waker().wake_by_ref();
            core::task::Poll::Pending
        }
    }
}
impl PanelBus {
    async fn recover(&mut self) -> i2c_guard::Recovery {
        if self.bus.wait_idle(50).is_ok() {
            i2c_guard::Recovery {
                scl_low: false,
                sda_low: false,
                pulses: 0,
                released: true,
            }
        } else {
            self.bus.recover()
        }
    }
    fn take_longest(&mut self) -> embassy_time::Duration {
        core::mem::replace(&mut self.longest, embassy_time::Duration::from_ticks(0))
    }
}
fn make_bus() -> PanelBus {
    // M7 has already configured the dedicated pins/root and relinquished LPI2C1.
    let scl = unsafe { imxrt_iomuxc::imxrt1170::gpio_ad::GPIO_AD_32::new() };
    let sda = unsafe { imxrt_iomuxc::imxrt1170::gpio_ad::GPIO_AD_33::new() };
    let pins = i2c_guard::Bus::on_ports::<9, 10, _, _, _, _>(&scl, &sda);
    let timing = imxrt_hal::lpi2c::Timing::ideal(24_000_000, imxrt_hal::lpi2c::ClockSpeed::KHz100);
    let peripheral =
        imxrt_hal::lpi2c::Lpi2c::without_pins(unsafe { ral::lpi2c::LPI2C1::instance() }, &timing);
    PanelBus {
        bus: i2c_guard::TimedLpi2c::new(peripheral, pins),
        longest: embassy_time::Duration::from_ticks(0),
    }
}
/// ADC 1's bus: LPI2C4 on GPIO_DISP_B2_12 SCL / _13 SDA, its pads and root set by the M7 as
/// LPI2C1's; recovered on GPIO5 (`osrf_board_rt1176::pinmap::visioncb`).
fn make_adc1_bus() -> PanelBus {
    let scl = unsafe { imxrt_iomuxc::imxrt1170::gpio_disp_b2::GPIO_DISP_B2_12::new() };
    let sda = unsafe { imxrt_iomuxc::imxrt1170::gpio_disp_b2::GPIO_DISP_B2_13::new() };
    let pins = i2c_guard::Bus::on_ports::<5, 5, _, _, _, _>(&scl, &sda);
    let timing = imxrt_hal::lpi2c::Timing::ideal(24_000_000, imxrt_hal::lpi2c::ClockSpeed::KHz100);
    let peripheral =
        imxrt_hal::lpi2c::Lpi2c::without_pins(unsafe { ral::lpi2c::LPI2C4::instance() }, &timing);
    PanelBus {
        bus: i2c_guard::TimedLpi2c::new(peripheral, pins),
        longest: embassy_time::Duration::from_ticks(0),
    }
}
/// One ADC's set-up (three tries, 50 ms apart): [`adc::NOT_RUNNING`] once it took it, else why
/// not.  (Over `&mut PanelBus`, as the health check's: one copy of the driver's code.)
async fn set_up(a: &mut osrf_driver_audio_pcm186x::Pcm186x<&mut PanelBus>) -> u32 {
    use osrf_driver_audio_pcm186x::Error;
    match a.init_retry(&adc_config::CONFIG, &mut embassy_time::Delay, 3, 50).await {
        Ok(()) => adc::NOT_RUNNING,
        Err(Error::I2c(e)) => match embedded_hal::i2c::Error::kind(&e) {
            embedded_hal::i2c::ErrorKind::NoAcknowledge(_) => adc::NO_ACK,
            _ => adc::BUS_ERROR,
        },
    }
}
/// Both ADCs set up with the same configuration, ADC 1 (LPI2C4) then ADC 2 (LPI2C1, the
/// panel's bus), then the wait for those that took it to report running (3 s for both
/// together); `control.adc1` and `control.adc2` (`ipc::control::adc`).  The buses are handed
/// back, the panel's and ADC 1's (kept for the health check, `adc_health`: an ADC still not
/// running here is ungated when it comes up later).
async fn initialize(mut panel_bus: PanelBus, mut adc1_bus: PanelBus) -> (PanelBus, PanelBus) {
    use osrf_driver_audio_pcm186x::Pcm186x;
    let mut state = [adc::NOT_RUNNING; 2];
    for (i, st) in state.iter_mut().enumerate() {
        let bus = if i == 0 { &mut adc1_bus } else { &mut panel_bus };
        *st = set_up(&mut Pcm186x::new(bus)).await;
    }
    let start = time::now_us();
    while state.contains(&adc::NOT_RUNNING) && time::now_us().wrapping_sub(start) < 3_000_000 {
        for (i, st) in state.iter_mut().enumerate() {
            let bus = if i == 0 { &mut adc1_bus } else { &mut panel_bus };
            if *st == adc::NOT_RUNNING && Pcm186x::new(bus).status().await.is_ok_and(|s| s.running()) {
                *st = adc::RUNNING;
            }
        }
        if state.contains(&adc::NOT_RUNNING) {
            embassy_time::Timer::after_millis(100).await;
        }
    }
    let control = &ipc::shared().control;
    control.adc1.store(state[0], Release);
    control.adc2.store(state[1], Release);
    (panel_bus, adc1_bus)
}
mod panel_host {
    use crate::{i2c_guard, PanelBus, RACK_LINK};
    #[cfg(feature = "http-api")]
    use crate::http::panel::SystemHost;
    #[cfg(not(feature = "http-api"))]
    use crate::no_panel_system::SystemHost;
    fn carrier_khz() -> u32 {
        osrf_link_mode::CARRIER_KHZ
    }
    fn port_underruns() -> u32 {
        0
    }
    /// ADC 2 shares the panel's bus: its health check between exchanges.
    async fn between_exchanges(bus: &mut PanelBus) {
        crate::adc_health::service(bus).await
    }
    /// This rack's channel plan for the panel's Group / Ch picker.
    fn channel_plan() -> Option<osrf_panel::chanplan::Plan> {
        crate::chanplan::panel_plan()
    }
    fn radio_selection(khz: u32) -> Option<(heapless::String<8>, u16)> {
        critical_section::with(|cs| {
            crate::SELECTION.borrow(cs).borrow().as_ref().filter(|(k, _, _)| *k == khz).map(|(_, g, c)| (g.clone(), *c))
        })
    }
    fn report_panel(connected: bool, configs: u32, meters: u32, errors: u32) {
        let c = &osrf_rt1176_ipc::shared().control;
        use core::sync::atomic::Ordering::Release;
        c.connected.store(connected as u32, Release);
        c.configs.store(configs, Release);
        c.meters.store(meters, Release);
        c.errors.store(errors, Release);
    }
    include!("../../common/rack_panel_host.rs");
}
/// Without the control API there is no settings path: the panel gets no System screens.
#[cfg(not(feature = "http-api"))]
mod no_panel_system {
    pub struct SystemHost;
    impl SystemHost {
        pub fn new() -> Self {
            SystemHost
        }
        pub fn connect(&mut self, _schema: u8) {}
        pub async fn service(&mut self, _bus: &mut crate::PanelBus) -> Result<(), osrf_panel::host::HostError<crate::i2c_guard::Error>> {
            Ok(())
        }
    }
}
/// The control API's M4 side (`docs/control/VISIONCB_HTTP_API.md` §7 stage C): the HTTP /
/// WebSocket server (`osrf_control::rack_server`) on the Ethernet beside it (`net`), fed by the
/// M7's state packets; its requests go to the M7 as wire v2 sequenced requests (layouts through
/// the panel's own layout queue and checks), and the M7's answers settle them.  Built only with
/// `http-api`, which the M7's build.rs passes when the M7 has it.
#[cfg(feature = "http-api")]
#[path = "../../common/rack_control_api.rs"]
mod api;
#[cfg(feature = "http-api")]
mod net;
#[cfg(feature = "http-api")]
mod http {
    use super::{api, net, wire, RACK_LINK};
    use core::sync::atomic::Ordering::Relaxed;
    use osrf_control::apply::{Code, Error};
    use osrf_control::rack_server::{self, Bufs, NetConfig, NetInfo, Part, Server};
    use osrf_control::settings::{Hostname, Settings};
    use osrf_control::Name;

    /// The server's receive and transmit scratch (`rack_server::Bufs`).
    static mut RX: [u8; 1536] = [0; 1536];
    static mut TX: [u8; 3072] = [0; 3072];
    /// Output the server writes per pass, at most (beside what one unit of a document adds).
    const PASS_BYTES: usize = 6 * 1024;

    /// The rack UI (`osrf-web-ui`: web/rack-ui packed and gzipped at build time), stored in
    /// the M7's image in the NOR (memory.x `.m4_nor`, at `osrf_rt1176_ipc::RACK_M4_NOR_ADDR`)
    /// and read here from the SDRAM copy the M7 made and checked before releasing this core
    /// (`RACK_M4_UI_SDRAM_ADDR`, read-only and cached: [`super::cache`]).  No NOR gate: serving a file
    /// does not wait for the M7's settings saves or firmware writes.
    #[link_section = ".m4_nor.index_html"]
    static INDEX_HTML: [u8; osrf_web_ui::INDEX_HTML.len()] = *osrf_web_ui::INDEX_HTML;
    #[link_section = ".m4_nor.app_css"]
    static APP_CSS: [u8; osrf_web_ui::APP_CSS.len()] = *osrf_web_ui::APP_CSS;
    #[link_section = ".m4_nor.app_js"]
    static APP_JS: [u8; osrf_web_ui::APP_JS.len()] = *osrf_web_ui::APP_JS;
    static UI: [rack_server::Asset; 3] = [
        rack_server::Asset { path: osrf_web_ui::INDEX_HTML_PATH, content_type: osrf_web_ui::INDEX_HTML_TYPE, gz: &INDEX_HTML },
        rack_server::Asset { path: osrf_web_ui::APP_CSS_PATH, content_type: osrf_web_ui::APP_CSS_TYPE, gz: &APP_CSS },
        rack_server::Asset { path: osrf_web_ui::APP_JS_PATH, content_type: osrf_web_ui::APP_JS_TYPE, gz: &APP_JS },
    ];

    /// The rack's parts after its own image (`GET /api/v1/firmware`,
    /// docs/VISIONCB_FIRMWARE_UPDATER.md §0).  The panel's version is what it reports
    /// (`Server::set_part_version`, index 0); the others report none.
    static PARTS: [Part; 3] = [
        Part {
            id: "panel",
            name: "Front panel (Pico 2)",
            version: None,
            update: if cfg!(feature = "fw-update") { Some("usb") } else { None },
            note: if cfg!(feature = "fw-update") {
                "a signed package over the rack's USB port (tools/osrf_pkg.py)"
            } else {
                "this rack image has no panel updater (the fw-update feature)"
            },
        },
        Part { id: "radio0", name: "Radio 1 (Si4463)", version: None, update: None, note: "no firmware on the chip: the rack configures it at start" },
        Part { id: "slot0", name: "I/O module (Studio ADC, PCM1863)", version: None, update: None, note: "no firmware on this module" },
    ];

    /// A preset as the M7 keeps it (the shared block; the M4 never reads the NOR).
    fn read_preset(slot: u8, out: &mut [u8; osrf_control::preset::RECORD_BYTES]) -> bool {
        let mut b = [0u8; osrf_rt1176_ipc::presets::RECORD_BYTES];
        match osrf_rt1176_ipc::shared().presets.read(slot as usize, &mut b) {
            Some(n) if n == out.len() => {
                out.copy_from_slice(&b[..n]);
                true
            }
            _ => false,
        }
    }

    /// No sockets (the network did not come up): the server still follows the M7's state.
    struct NoSockets;
    impl rack_server::Pool for NoSockets {
        fn socket(&mut self, _: usize) -> Option<&mut dyn rack_server::Socket> {
            None
        }
    }

    pub struct Net {
        server: Server,
        sent: api::Outstanding,
        /// A packet for the M7 waiting for the command ring (main pushes it).
        packet: Option<([u8; wire::BYTES], usize)>,
        /// The M7's newest state packet's answers, to settle on the next pass.
        replies: heapless::Vec<wire::Reply, { wire::MAX_REPLIES }>,
        stored_seq: u32,
        stored: Option<NetConfig>,
        /// The system record's sequence last passed to the server (`osrf_rt1176_ipc::net::System`).
        system_seq: u32,
        /// A new rack name and its host name, for the DHCP client and the mDNS responder.
        hostname: Option<(Hostname, Name)>,
        /// The network as `poll` found it, for the next serve pass.
        info: Option<NetInfo>,
        next_publish: u64,
        next_stack: u64,
        /// The presets table's generation last passed to the server (`osrf_rt1176_ipc::presets`).
        presets_seen: Option<u32>,
        /// When the panel's System status is made again ([`Net::panel_system`]).
        next_panel_status: u64,
        api_sent: u32,
        api_answers: u32,
        api_refused: u32,
    }

    fn bufs() -> Bufs<'static> {
        // SAFETY: the one Net, used from main's loop only
        unsafe { Bufs { rx: &mut *core::ptr::addr_of_mut!(RX), tx: &mut *core::ptr::addr_of_mut!(TX) } }
    }

    impl Net {
        // not inlined into the loop: it runs from OCRAM with the network (memory.x)
        #[inline(never)]
        pub fn new() -> Self {
            Net {
                server: Server::new(osrf_control::rack_sync::rack_state(0)),
                sent: api::Outstanding::new(),
                packet: None,
                replies: heapless::Vec::new(),
                stored_seq: 0,
                stored: None,
                system_seq: 0,
                hostname: None,
                info: None,
                next_publish: 0,
                next_stack: 0,
                presets_seen: None,
                next_panel_status: 0,
                api_sent: 0,
                api_answers: 0,
                api_refused: 0,
            }
        }

        /// Serves the web UI too (after [`Net::new`], in place: a server moved through the
        /// stack costs its size in the frame).
        pub fn serve_ui(&mut self) {
            self.server.set_ui(&UI, osrf_web_ui::ETAG);
            self.server.set_preset_reader(read_preset);
            self.server.set_parts(&PARTS);
            let sy = &mut self.server.sync.st.system;
            // the rack image's version and build (the M7 crate's, stamped by its build.rs), as
            // a package names them
            sy.fw_version = osrf_control::short(option_env!("OSRF_FW_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")));
            // "<build> <commit>" (no formatting machinery: the code TCM is nearly full)
            sy.fw_build = heapless::String::new();
            let _ = sy.fw_build.push_str(option_env!("OSRF_FW_BUILD_NUM").unwrap_or("0"));
            let _ = sy.fw_build.push(' ');
            let _ = sy.fw_build.push_str(option_env!("OSRF_FW_BUILD_ID").unwrap_or(""));
            // the chip's unique ID (as the MAC is made from it)
            let n = &osrf_rt1176_ipc::shared().net;
            let mut serial: heapless::String<16> = heapless::String::new();
            let _ = core::fmt::Write::write_fmt(&mut serial, format_args!("{:08x}{:08x}", n.uid1.load(Relaxed), n.uid0.load(Relaxed)));
            sy.serial = serial;
        }

        /// The server's network requests to the stack (after its pass): a setting to use now,
        /// a new rack name (the DHCP host name, the mDNS names).
        fn apply(&mut self, eth: &mut net::Net) {
            if let Some(c) = self.server.take_net_apply() {
                eth.apply(net::Mode::of(c.off, c.dhcp, c.ip, c.prefix, c.gateway, c.dns));
            }
            if let Some((h, name)) = self.hostname.take() {
                eth.set_hostname(&h, &name);
            }
        }

        /// A fresh M7 packet: before the panel's mirror, from the same bytes.
        #[inline(never)]
        pub fn observe(&mut self, s: &wire::State, eth: Option<&mut net::Net>) {
            let snap = api::snapshot(s, 0);
            let mut b = bufs();
            const _: () = assert!(wire::MIX_STRIPS == osrf_control::rack_server::MIX_STRIPS);
            self.server.observe_mix_meters(s.mix_peaks.map(|p| {
                p.map(|(l, r)| (wire::level_code(l), wire::level_code(r)))
            }));
            match eth {
                Some(e) => e.with_pool(&mut |pool| self.server.observe(snap.clone(), Some(&s.meters), pool, &mut b)),
                None => self.server.observe(snap, Some(&s.meters), &mut NoSockets, &mut b),
            }
            self.replies = s.replies.clone();
        }

        /// The packet for the M7's command ring, if one is waiting.
        pub fn take_packet(&mut self) -> Option<([u8; wire::BYTES], usize)> {
            self.packet.take()
        }

        /// Without a network: deadlines and forwarding only.
        #[inline(never)]
        pub fn poll_offline(&mut self, now_ms: u64) {
            let mut b = bufs();
            self.work(now_ms, &mut NoSockets, &mut b);
        }

        /// The M7's answers, deadlines, the stored network setting, and the next request
        /// towards the M7.
        fn work(&mut self, now_ms: u64, pool: &mut dyn rack_server::Pool, b: &mut Bufs<'_>) {
            // answers (each state packet repeats the newest; `answers` takes each once)
            let replies = core::mem::take(&mut self.replies);
            let server = &mut self.server;
            let (mut answers, mut refused) = (0u32, 0u32);
            self.sent.answers(&replies, &mut |sent, code| {
                answers += 1;
                match sent {
                    api::Sent::Request(r) => {
                        if let Some(e) = api::refusal_error(code, &r) {
                            refused += 1;
                            server.refused(&r, &e, pool, b);
                        }
                    }
                    api::Sent::Net(_) => {
                        if code != wire::refusal::ACCEPTED {
                            refused += 1;
                            let (m, _) = wire::refusal::text(code);
                            server.net_refused(&Error::new(Code::NotApplied, None, m));
                        }
                    }
                    api::Sent::System(_) => {
                        if code != wire::refusal::ACCEPTED {
                            refused += 1;
                            let (m, _) = wire::refusal::text(code);
                            server.settings_refused(&Error::new(Code::NotApplied, None, m));
                        }
                    }
                    api::Sent::Preset(..) => {
                        if code != wire::refusal::ACCEPTED {
                            refused += 1;
                            let (m, _) = wire::refusal::text(code);
                            server.preset_refused(&Error::new(Code::NotApplied, None, m), pool, b);
                        }
                    }
                }
            });
            self.api_answers = self.api_answers.wrapping_add(answers);
            self.api_refused = self.api_refused.wrapping_add(refused);
            self.server.tick(now_ms, pool, b);
            // the stored network setting (the M7 publishes it in the shared block)
            if let Some((seq, st)) = osrf_rt1176_ipc::shared().net_stored.read() {
                if seq != self.stored_seq {
                    self.stored_seq = seq;
                    self.stored = Some(NetConfig {
                        dhcp: st.dhcp,
                        ip: st.ip.to_be_bytes(),
                        prefix: st.prefix as u8,
                        gateway: st.gateway.to_be_bytes(),
                        dns: st.dns.to_be_bytes(),
                        off: st.off,
                    });
                }
            }
            // the system settings the M7 keeps (an all-zero record of version 0: none kept, the
            // defaults); one this firmware cannot read keeps writes refused, not "no password"
            if let Some((seq, r)) = osrf_rt1176_ipc::shared().system.read() {
                if seq != self.system_seq {
                    self.system_seq = seq;
                    match Settings::decode_stored(&r) {
                        Some(s) => {
                            // the name, not only its host name: the mDNS service instance is the name
                            if self.server.settings().map(|o| &o.name) != Some(&s.name) {
                                self.hostname = Some((s.hostname(), s.name.clone()));
                            }
                            self.server.set_settings(s, pool, b);
                        }
                        None => self.server.set_settings_unreadable(),
                    }
                }
            }
            self.server.sync.st.system.uptime_s = (now_ms / 1000) as u32;
            self.staged_update();
            self.panel_system(now_ms);
            // the presets the M7 keeps: into /presets when the table moved
            let presets = &osrf_rt1176_ipc::shared().presets;
            if let Some(g) = presets.generation().filter(|g| Some(*g) != self.presets_seen) {
                let mut all = true;
                for slot in 0..osrf_control::preset::MAX_PRESETS as u8 {
                    let mut rec = [0u8; osrf_rt1176_ipc::presets::RECORD_BYTES];
                    match presets.read(slot as usize, &mut rec) {
                        Some(n) => {
                            let p = (n == osrf_control::preset::RECORD_BYTES).then(|| osrf_control::preset::Preset::decode(&rec[..n])).flatten();
                            self.server.set_preset(slot, p.as_ref(), pool, b);
                        }
                        // the M7 is writing it: the next pass
                        None => all = false,
                    }
                }
                if all {
                    self.presets_seen = Some(g);
                }
            }
            if self.packet.is_some() {
                return;
            }
            if let Some((slot, rec)) = self.server.take_preset_request() {
                self.packet = self.sent.preset_packet(slot, rec.as_ref().map(|r| &r[..]), now_ms);
                if self.packet.is_none() {
                    self.server.preset_refused(&Error::new(Code::Busy, None, "too many requests waiting for the rack; retry"), pool, b);
                } else {
                    self.api_sent = self.api_sent.wrapping_add(1);
                }
                return;
            }
            if let Some(r) = self.server.take_settings_request() {
                self.packet = self.sent.packet(api::Sent::System(r), now_ms);
                if self.packet.is_none() {
                    self.server.settings_refused(&Error::new(Code::Busy, None, "too many requests waiting for the rack; retry"));
                } else {
                    self.api_sent = self.api_sent.wrapping_add(1);
                }
                return;
            }
            if let Some(c) = self.server.take_net_request() {
                let n = wire::NetSetting { dhcp: c.dhcp, ip: c.ip, prefix: c.prefix, gateway: c.gateway, dns: c.dns, off: c.off };
                self.packet = self.sent.packet(api::Sent::Net(n), now_ms);
                if self.packet.is_none() {
                    self.server.net_refused(&Error::new(Code::Busy, None, "too many requests waiting for the rack; retry"));
                } else {
                    self.api_sent = self.api_sent.wrapping_add(1);
                }
                return;
            }
            let Some(r) = self.server.sync.next_request() else { return };
            // the panel's rule (O5): nothing but a layout while a layout change is pending
            let busy = RACK_LINK.layouts.busy();
            match api::forward(&r) {
                api::Forward::Layout(q) => {
                    if let Err(e) = RACK_LINK.layouts.queue(q) {
                        let e = osrf_control::rack_sync::layout_error(e);
                        self.server.refused(&r, &e, pool, b);
                    }
                }
                api::Forward::Command(_) | api::Forward::Tune(_) if busy => {
                    let (m, _) = wire::refusal::text(wire::refusal::LAYOUT_BUSY);
                    self.server.refused(&r, &Error::new(Code::Busy, None, m), pool, b);
                }
                api::Forward::Command(_) | api::Forward::Tune(_) | api::Forward::Rf(_) => match self.sent.packet(api::Sent::Request(r.clone()), now_ms) {
                    Some(p) => {
                        self.packet = Some(p);
                        self.api_sent = self.api_sent.wrapping_add(1);
                    }
                    // the M7 has not answered the earlier ones yet: next pass
                    None => self.server.sync.retry(r),
                },
            }
        }

        /// The front panel's System screens (`osrf_panel::system`, `panel`): its request decided
        /// through the server's own settings path (the rack name in the settings record, the
        /// network under the web page's trial rule), so the change reaches every client; and the
        /// status it shows, from what the server holds, made again every 100 ms and after a
        /// request.  Nothing until the rack reported its settings (readable or not: an unreadable
        /// record is what the panel's reset is for).
        #[inline(never)]
        fn panel_system(&mut self, now_ms: u64) {
            if self.server.settings().is_none() && !self.server.settings_unreadable() {
                return;
            }
            let request = panel::with(|l| l.request.take());
            if let Some((seq, r)) = request {
                let code = self.panel_decide(r, now_ms);
                panel::with(|l| l.decided = Some((seq, code)));
            } else if now_ms < self.next_panel_status {
                return;
            }
            self.next_panel_status = now_ms + 100;
            let b = self.panel_status(now_ms).encode();
            panel::with(|l| l.set_status(&b));
        }

        /// The control API's view of a staged package's summary (`osrf_rt1176_ipc::package`).
        fn package_view(p: osrf_rt1176_ipc::package::Info) -> rack_server::PackageView {
            use osrf_rt1176_ipc::package::action;
            let mut components = [None; 6];
            for (k, c) in p.components.iter().take(p.count as usize).enumerate() {
                components[k] = Some(rack_server::PackageComponent {
                    kind: match c.kind {
                        1 => "main",
                        2 => "panel",
                        3 => "radio",
                        4 => "io_module",
                        _ => "pack",
                    },
                    action: match c.action {
                        action::UPDATE => "update",
                        action::SAME => "same",
                        _ => "skip",
                    },
                    to: c.to,
                    from: c.from,
                });
            }
            rack_server::PackageView { version: p.version, signer: p.signer, components }
        }

        /// A firmware update the M7 staged and checked, waiting for a person
        /// (`osrf_rt1176_ipc::confirm`): to the API's `/api/v1/update` (and the panel's status),
        /// and a client's confirm or cancel back to the M7.
        fn staged_update(&mut self) {
            use osrf_rt1176_ipc::confirm::{kind, phase};
            use rack_server::{StagedUpdate, UpdateComponent};
            let board = &osrf_rt1176_ipc::shared().confirm;
            // an offer and its install only (uploading and checking are no decision's business)
            let shown = |p: u32| matches!(p, phase::WAITING | phase::INSTALLING | phase::DONE | phase::FAILED);
            let u = board.read().filter(|w| shown(w.phase)).map(|w| {
                // a signed package is offered as the rack's image; its summary names it
                let package = (w.kind == kind::RACK).then(|| osrf_rt1176_ipc::shared().package.read()).flatten().filter(|p| p.crc == w.crc);
                StagedUpdate {
                    id: w.id,
                    component: if package.is_some() {
                        UpdateComponent::Package
                    } else if w.kind == kind::PANEL {
                        UpdateComponent::Panel
                    } else {
                        UpdateComponent::Rack
                    },
                    installing: w.phase != phase::WAITING,
                    bytes: w.len,
                    crc: w.crc,
                    expires_in_s: w.left_s,
                    package: package.map(Self::package_view),
                }
            });
            self.server.set_staged_update(u);
            // the panel's own firmware, as its INFO reply reports it (`GET /api/v1/firmware`)
            let ident = panel::with(|l| l.ident);
            let mut v: heapless::String<16> = heapless::String::new();
            let mut b: heapless::String<12> = heapless::String::new();
            if let Some(i) = ident {
                let _ = core::fmt::Write::write_fmt(&mut v, format_args!("{}.{}.{}", i.major, i.minor, i.patch));
                let _ = core::fmt::Write::write_fmt(&mut b, format_args!("{}", i.build));
            }
            self.server.set_part_version(0, ident.map(|_| (v.as_str(), b.as_str())));
            if let Some((id, confirm)) = self.server.take_update_decision() {
                board.decide(id, confirm);
            }
        }

        fn panel_decide(&mut self, r: osrf_panel::system::Request, now_ms: u64) -> u8 {
            use osrf_panel::system::{self as sys, Mode, Request};
            // physical access: not refused by the web page's panel lock, and the way out of an
            // unreadable record (only the system record and the network setting change)
            if r == Request::Reset {
                return if self.server.panel_reset_system() { sys::ACCEPTED } else { sys::BUSY };
            }
            // a staged update (FU16): the one waiting, by its id; the web page's panel lock does
            // not apply (the panel refuses Install itself while its own show lock is engaged)
            if let Request::UpdateConfirm(id) | Request::UpdateCancel(id) = r {
                let confirm = matches!(r, Request::UpdateConfirm(_));
                if !self.server.staged_update().is_some_and(|u| u.id == id && !u.installing) {
                    return sys::NO_UPDATE;
                }
                osrf_rt1176_ipc::shared().confirm.decide(id, confirm);
                return sys::ACCEPTED;
            }
            // the system RF switch (X held 5 s): physical access, like Install: the panel refuses
            // it itself while its own show lock is engaged; neither the web page's panel lock nor
            // the API's show lock (/air/lock) applies.  Straight to the M7; its state packet then
            // tells every client (and the panel) the switch turned.
            if let Request::RfSystem(on) = r {
                if self.packet.is_some() {
                    return sys::BUSY;
                }
                self.packet = Some(wire::encode_rf(&wire::Rf { target: wire::RF_SYSTEM, on }));
                return sys::ACCEPTED;
            }
            let Some(cur) = self.server.settings() else { return sys::BUSY };
            let locked = cur.panel.lock;
            match r {
                Request::Name(_) | Request::Net(_) if locked => sys::LOCKED,
                Request::Name(n) => {
                    if osrf_control::settings::name_valid(&n).is_err() {
                        return sys::INVALID;
                    }
                    let mut s = cur.clone();
                    s.name = osrf_control::name(&n);
                    self.server.request_settings(&s);
                    sys::ACCEPTED
                }
                Request::Net(n) => {
                    let c = match n.mode {
                        Mode::Dhcp => NetConfig::DHCP,
                        Mode::Off => NetConfig::OFF,
                        Mode::Static => NetConfig { dhcp: false, ip: n.ip, prefix: n.prefix, gateway: n.gateway, dns: n.dns, off: false },
                    };
                    match self.server.panel_net(c, now_ms) {
                        Ok(_) => sys::ACCEPTED,
                        Err(e) if e.code == Code::Conflict => sys::CONFLICT,
                        Err(_) => sys::INVALID,
                    }
                }
                Request::Confirm | Request::Revert => match self.server.net_trial() {
                    None => sys::NO_TRIAL,
                    // confirmed once it is in use (within a second)
                    Some(t) if t.applied.is_none() && matches!(r, Request::Confirm) => sys::BUSY,
                    Some(_) if matches!(r, Request::Confirm) => {
                        self.server.confirm_net_trial();
                        sys::ACCEPTED
                    }
                    Some(_) => {
                        self.server.revert_net_trial();
                        sys::ACCEPTED
                    }
                },
                // answered above
                Request::Reset | Request::UpdateConfirm(_) | Request::UpdateCancel(_) | Request::RfSystem(_) => sys::BUSY,
            }
        }

        fn panel_status(&self, now_ms: u64) -> osrf_panel::system::Status {
            use osrf_panel::system::{self as sys, Mode, Status};
            let to = |c: NetConfig| sys::Net {
                mode: if c.off {
                    Mode::Off
                } else if c.dhcp {
                    Mode::Dhcp
                } else {
                    Mode::Static
                },
                ip: c.ip,
                prefix: c.prefix,
                gateway: c.gateway,
                dns: c.dns,
            };
            let (sy, n) = (&self.server.sync.st.system, &self.server.net);
            let mut st = Status::empty();
            st.name = sys::text(&sy.name);
            st.hostname = sys::text(&sy.hostname);
            st.firmware = sys::text(&sy.fw_version);
            st.build = sys::text(&sy.fw_build);
            st.lock = sy.panel.lock;
            st.auth = sy.auth;
            st.stored = n.stored.map(to);
            st.in_use = to(NetConfig { dhcp: n.dhcp_now, ip: n.ip_now, prefix: n.prefix_now, gateway: n.gateway_now, dns: n.dns_now, off: n.off_now });
            st.link_mbps = n.mbps;
            st.full_duplex = n.full_duplex;
            st.mac = n.mac;
            st.trial = self.server.net_trial().map(|t| {
                let left = match t.applied {
                    Some(_) => t.deadline.saturating_sub(now_ms),
                    None => rack_server::TRIAL_MS + t.apply_at.saturating_sub(now_ms),
                };
                sys::Trial { want: to(t.want), applied: t.applied.is_some(), revert_in_s: left.div_ceil(1000).min(u16::MAX as u64) as u16 }
            });
            // only to a panel that shows it (schema 8 the prompt, 9 the Updating screen: an older
            // one refuses a status carrying them)
            let schema = panel::with(|l| l.schema);
            if schema >= sys::RF_SCHEMA {
                let a = &self.server.sync.st;
                // the rack's one radio is the panel's first column (API carrier 0)
                st.rf = Some(sys::Rf { system: a.system.rf_on, radios: [a.carriers[0].rf_on, a.carriers[1].rf_on] });
            }
            if schema >= sys::PROGRESS_SCHEMA {
                use osrf_rt1176_ipc::confirm::{kind, phase};
                st.progress = osrf_rt1176_ipc::shared().confirm.read().and_then(|w| {
                    let stage = match w.phase {
                        phase::UPLOADING => sys::stage::UPLOADING,
                        phase::CHECKING => sys::stage::CHECKING,
                        phase::INSTALLING => sys::stage::INSTALLING,
                        phase::DONE => sys::stage::DONE,
                        phase::FAILED => sys::stage::FAILED,
                        _ => return None,
                    };
                    let component = match w.kind {
                        kind::RACK => sys::component::MAIN,
                        kind::PANEL => sys::component::UI,
                        kind::RADIO => sys::component::RADIO,
                        kind::IO => sys::component::IO,
                        k => k.min(255) as u8,
                    };
                    // what happens now: from the phase, or the M7's step while installing
                    let step = match w.phase {
                        phase::UPLOADING => sys::step::RECEIVE,
                        phase::CHECKING => sys::step::CHECK,
                        phase::DONE => sys::step::RESTART,
                        phase::INSTALLING if w.step == 0 => sys::step::STOP_AUDIO,
                        _ => w.step.min(255) as u8,
                    };
                    let (done, total) = if step == sys::step::STOP_AUDIO { (0, 0) } else { (w.done, w.total) };
                    let installing = !matches!(w.phase, phase::UPLOADING | phase::CHECKING);
                    let (index, count) = sys::place(component, installing, step);
                    Some(sys::Progress { component, stage, step, reason: w.reason as u8, index, count, done, total })
                });
            }
            if schema >= sys::UPDATE_SCHEMA {
                st.update = self.server.staged_update().map(|u| sys::Update {
                    id: u.id,
                    kind: match u.component {
                        rack_server::UpdateComponent::Panel => sys::UpdateKind::Panel,
                        rack_server::UpdateComponent::Rack | rack_server::UpdateComponent::Package => sys::UpdateKind::Rack,
                    },
                    installing: u.installing,
                    left_s: u.expires_in_s.min(u16::MAX as u32) as u16,
                });
            }
            st
        }

        fn note(&mut self, eth: &net::Net) {
            let (dhcp_now, ip_now, prefix_now, gateway_now) = eth.address();
            let (mac, mbps, full_duplex) = eth.link();
            let (dns_now, off_now) = (eth.dns(), eth.off());
            self.info = Some(NetInfo { stored: self.stored, dhcp_now, ip_now, prefix_now, gateway_now, dns_now, off_now, mac, mbps, full_duplex });
        }

        /// The counters into the shared block for the M7's log, ten times a second.
        fn publish(&mut self) {
            let now = embassy_time::Instant::now().as_millis();
            if now < self.next_publish {
                return;
            }
            self.next_publish = now + 100;
            let st = &osrf_rt1176_ipc::shared().net;
            let s = self.server.stats;
            st.http_requests.store(s.requests, Relaxed);
            st.ws_clients.store(self.server.ws_clients() as u32, Relaxed);
            st.ws_opened.store(s.ws_opened, Relaxed);
            st.ws_messages.store(s.ws_messages, Relaxed);
            st.changed_sent.store(s.changed_sent, Relaxed);
            st.meter_frames.store(s.meter_frames, Relaxed);
            st.refused_503.store(s.refused_503, Relaxed);
            st.dropped_clients.store(s.dropped_clients, Relaxed);
            st.api_sent.store(self.api_sent, Relaxed);
            st.api_answers.store(self.api_answers, Relaxed);
            st.api_refused.store(self.api_refused, Relaxed);
            st.api_pending.store(self.server.sync.pending() as u32, Relaxed);
            if now >= self.next_stack {
                // a scan of the untouched stack (~20 k reads): once a second
                self.next_stack = now + 1000;
                st.stack_free.store(super::stack::free(), Relaxed);
            }
        }
    }

    impl net::Service for Net {
        fn opened(&mut self, i: usize, now_ms: u64) {
            self.server.opened(i, now_ms);
        }
        fn closed(&mut self, i: usize) {
            self.server.closed(i);
        }
        fn in_use(&self, i: usize) -> bool {
            self.server.in_use(i)
        }
        #[inline(never)]
        fn serve(&mut self, pool: &mut net::tcp::Pool<'_>, now_ms: u64) {
            let mut b = bufs();
            if let Some(info) = self.info.take() {
                if info != self.server.net {
                    self.server.set_net(info, pool, &mut b);
                }
            }
            self.work(now_ms, pool, &mut b);
            self.server.poll(now_ms, pool, &mut b, PASS_BYTES);
        }
    }

    /// One pass with the network: the stack, the server between its halves, the status.
    #[inline(never)]
    pub fn poll(api: &mut Net, eth: &mut net::Net) {
        api.note(eth);
        eth.poll(api);
        api.apply(eth);
        api.publish();
    }

    /// The front panel's system-settings registers (`osrf_panel::system`): the panel host's
    /// side.  Its future runs from OCRAM with this module ([`Cold`], memory.x), not in the code
    /// TCM beside the rest of the panel host.
    pub mod panel {
        use crate::{i2c_guard, PanelBus};
        use core::future::Future;
        use osrf_panel::{host::HostError, system};

        /// Between the panel host and the API server, both on the M4's one loop: the status the
        /// panel shows (the server makes it), the panel's request, the server's answer.
        pub struct Link {
            status: [u8; system::MAX_BYTES],
            len: usize,
            pub request: Option<(u16, system::Request)>,
            pub decided: Option<(u16, u8)>,
            /// The panel's configuration schema (8 shows a staged update's prompt, 9 the Updating
            /// screen: `system::UPDATE_SCHEMA`, `PROGRESS_SCHEMA`).
            pub schema: u8,
            /// The panel's own firmware identity (`system::IDENT_SCHEMA`), when it reports one.
            pub ident: Option<system::Ident>,
        }
        impl Link {
            pub fn set_status(&mut self, b: &[u8]) {
                if b.len() <= self.status.len() && b != &self.status[..self.len] {
                    self.status[..b.len()].copy_from_slice(b);
                    self.len = b.len();
                }
            }
        }
        // not .data (an Option's None need not be zeros: it would be copied from the code TCM's
        // image); made by `init`, before the loop
        #[link_section = ".uninit.osrf_panel_system"]
        static mut LINK: core::mem::MaybeUninit<Link> = core::mem::MaybeUninit::uninit();
        #[inline(never)]
        pub fn init() {
            // SAFETY: once, from main, before the loop
            unsafe {
                (*core::ptr::addr_of_mut!(LINK)).write(Link { status: [0; system::MAX_BYTES], len: 0, request: None, decided: None, schema: 0, ident: None });
            }
        }
        pub fn with<R>(f: impl FnOnce(&mut Link) -> R) -> R {
            // SAFETY: made by `init`; one borrow at a time, inside the critical section
            critical_section::with(|_| f(unsafe { (*core::ptr::addr_of_mut!(LINK)).assume_init_mut() }))
        }

        pub struct SystemHost {
            host: system::Host,
            supported: bool,
            next_poll: u64,
        }
        impl SystemHost {
            pub fn new() -> Self {
                SystemHost { host: system::Host::new(), supported: false, next_poll: 0 }
            }
            /// A new panel session: the schema its INFO reported.
            pub fn connect(&mut self, schema: u8) {
                self.supported = schema >= system::SCHEMA;
                self.host.disconnect();
                with(|l| {
                    l.request = None;
                    l.decided = None;
                    l.schema = schema;
                });
            }
            pub fn service<'a>(&'a mut self, bus: &'a mut PanelBus) -> Cold<impl Future<Output = Result<(), HostError<i2c_guard::Error>>> + 'a> {
                Cold(self.run(bus))
            }
            async fn run(&mut self, bus: &mut PanelBus) -> Result<(), HostError<i2c_guard::Error>> {
                if !self.supported {
                    publish_ident(None);
                    return Ok(());
                }
                // the panel's INFO (its pending request) ten times a second
                let now = embassy_time::Instant::now().as_millis();
                let poll = now >= self.next_poll;
                if poll {
                    self.next_poll = now + 100;
                }
                let mut status = [0u8; system::MAX_BYTES];
                let (len, decided) = with(|l| {
                    status[..l.len].copy_from_slice(&l.status[..l.len]);
                    (l.len, l.decided.take())
                });
                let r = self.host.service(bus, &status[..len], decided, poll).await;
                publish_ident(self.host.ident());
                if let Some(r) = r? {
                    with(|l| l.request = Some(r));
                }
                Ok(())
            }
        }

        /// The panel's identity to the API (`Link::ident`) and the M7 (`ipc::package::PanelIdent`:
        /// a package's panel image the panel already runs is skipped).
        fn publish_ident(i: Option<system::Ident>) {
            with(|l| l.ident = i);
            osrf_rt1176_ipc::shared().panel_ident.publish(i.map(|i| osrf_rt1176_ipc::package::Ident {
                major: i.major,
                minor: i.minor,
                patch: i.patch,
                build: i.build,
                board: i.board,
                sha: i.sha,
            }));
        }

        /// A future polled out of line (from this module's OCRAM code).
        pub struct Cold<F>(F);
        impl<F: Future> Future for Cold<F> {
            type Output = F::Output;
            #[inline(never)]
            fn poll(self: core::pin::Pin<&mut Self>, cx: &mut core::task::Context<'_>) -> core::task::Poll<F::Output> {
                // SAFETY: projecting the pinned future does not move it
                unsafe { self.map_unchecked_mut(|s| &mut s.0) }.poll(cx)
            }
        }
    }
}

fn mirror(s: wire::State) {
    use osrf_ui::rack::{RackView, SlotView};
    RACK_LINK.channel_khz.store(s.khz, Relaxed);
    let selection = s
        .pick
        .and_then(chanplan::resolve)
        .filter(|p| p.khz() == s.khz)
        .map(|p| {
            let (g, c) = chanplan::label(p);
            (s.khz, g, c)
        });
    critical_section::with(|cs| *SELECTION.borrow(cs).borrow_mut() = selection);
    for (i, (gain, mute)) in s.view.masters.iter().copied().enumerate() {
        osrf_audio::gain::MASTER.set(i, gain, mute);
    }
    RACK_LINK.mix_names.lock(|v| {
        let mut v = v.borrow_mut();
        for (i, d) in s.definitions.iter().enumerate() {
            v[i] = d.map(|d| d.name);
        }
    });
    RACK_LINK.mix_settings.lock(|v| {
        let mut v = v.borrow_mut();
        for (i, d) in s.definitions.iter().enumerate() {
            v[i] = d.map(|d| osrf_app_audio_link::AppliedMix {
                left: d.settings.left,
                right: d.settings.right,
                gain: d.settings.gain,
                mute: d.settings.mute,
            });
        }
    });
    let caps = osrf_app_audio_link::layout::Caps {
        modes: LINK.modes,
        // as the M7's run_rack_with: the stream's block, the in-band control from the config
        payload_bytes: (STREAM_CONFIG.shape.format.payload_bytes as usize).min(osrf_audio::MAX_BLOCK_BYTES),
        in_band: LINK.in_band_control,
        fixed: None,
        mixed_width: false,
    };
    RACK_LINK.layouts.observe_remote(caps, s.layout, s.result);
    let mut view = RackView::empty();
    view.levels = s.view.levels;
    view.routes[..s.view.mixes.len()].copy_from_slice(&s.view.routes[..s.view.mixes.len()]);
    view.labels[..s.view.mixes.len()].copy_from_slice(&s.view.labels[..s.view.mixes.len()]);
    view.mix_ids[..s.view.mixes.len()].copy_from_slice(&s.view.mix_ids[..s.view.mixes.len()]);
    if let Some(p) = s.mix_peaks {
        for (d, x) in view.mix_peaks.iter_mut().zip(p.iter()) {
            *d = *x;
        }
        view.mix_metered = true;
    }
    for width in s.view.mixes {
        let _ = view.mixes.push(if width == osrf_panel::rack::Width::Mono {
            osrf_link_mode::Width::Mono
        } else {
            osrf_link_mode::Width::Stereo
        });
    }
    for slot in s.view.slots {
        let mut name = heapless::String::new();
        let _ = name.push_str(&slot.name);
        let _ = view.slots.push(SlotView {
            name,
            first: slot.first,
            channels: slot.channels,
            lock: slot.lock,
        });
    }
    RACK_LINK.status.signal(view);
}
// not .data (an Option's None is not all zeros: it would be copied from the image) nor .bss
#[cfg(feature = "http-api")]
#[link_section = ".uninit.osrf_api"]
static mut API: core::mem::MaybeUninit<http::Net> = core::mem::MaybeUninit::uninit();
#[cfg(feature = "http-api")]
#[link_section = ".uninit.osrf_eth"]
static mut ETH: core::mem::MaybeUninit<Option<net::Net>> = core::mem::MaybeUninit::uninit();

#[cfg(feature = "http-api")]
#[inline(never)]
fn start_api(cycles_per_us: u32) {
    // SAFETY: once, from main, before the loop takes references to them
    unsafe {
        http::panel::init();
        (*core::ptr::addr_of_mut!(API)).write(http::Net::new()).serve_ui();
        (*core::ptr::addr_of_mut!(ETH)).write(net::Net::new(cycles_per_us));
    }
}

/// The stack's high-water mark: what lies between the end of `.uninit` (the last section in the
/// data TCM, after `.bss`) and the stack is painted at start and scanned later (`stack_free`).
mod stack {
    const PAINT: u32 = 0x5EED_5EED;
    extern "C" {
        static mut __euninit: u32;
    }
    fn bottom() -> usize {
        // SAFETY: only the symbol's address is taken
        unsafe { core::ptr::addr_of!(__euninit) as usize }
    }
    #[inline(never)]
    pub fn paint() {
        let sp = cortex_m::register::msp::read() as usize;
        let mut p = (bottom() + 3) & !3;
        while p + 512 < sp {
            // SAFETY: the unused stack below this frame, word aligned
            unsafe { core::ptr::write_volatile(p as *mut u32, PAINT) };
            p += 4;
        }
    }
    /// Bytes above `.bss` the stack has never reached.
    #[allow(dead_code)]
    pub fn free() -> u32 {
        let mut p = (bottom() + 3) & !3;
        let start = p;
        // SAFETY: reads of the painted region, stopping at the first word the stack wrote
        while unsafe { core::ptr::read_volatile(p as *const u32) } == PAINT {
            p += 4;
        }
        (p - start) as u32
    }
}

/// Feature `http-api`: the MPU map and the LMEM system bus cache, first thing in main.
///
/// The MPU: the SDRAM read-only (the web UI's files at `RACK_M4_UI_SDRAM_ADDR`, memory.x
/// `.m4_nor`, which the M7 has brought up, tested and loaded before releasing this core; it does
/// not release it otherwise), and 0x2000_0000-0x3FFF_FFFF Normal non-cacheable.
///
/// The cache (`net::lmem`): on, forced write-through.  Measured on the bench 2026-10-26: the
/// RT1176 M4's LMEM system bus cache caches OCRAM even where this MPU map says non-cacheable
/// (with it on and nothing else done, the ENET's receive descriptors at 0x202A_C840 read stale
/// for good: the MAC's rx_ok counted, the stack saw no frame, no DHCP lease), and its LMEM has
/// no region-mode registers to keep a range out; peripheral space (0x4xxx_xxxx) worked normally
/// with it on, and the M4's TCMs are not behind it.  With the OCRAM code (memory.x
/// `.ocram_text`, the network and JSON code) cached the API got 2.5x and the network pass 50x
/// faster.  So the MPU's non-cacheable map is not what keeps shared memory coherent here; this
/// rule is:
///
/// * Every M4 store reaches the memory at once (forced write-through, PSCR2; write buffer off):
///   the M7 and the DMA always see the M4's writes, and nothing needs a clean.
/// * Every M4 read of memory another master (the M7, the ENET's DMA) writes while the M4 runs is
///   preceded by an invalidate of exactly the lines read (`net::lmem::invalidate`; for the shared
///   block through `osrf_rt1176_ipc::invalidate`, the hook set here).  For an index and the data
///   it publishes: the index's lines, the index read, then the data's lines (a data line may
///   have been cached with older bytes earlier); for a sequence lock, the sequence again before
///   its re-read.  The sites: the ENET's descriptors and received frames (`net::enet`), the
///   shared block's rings, sequence locks, panel job mailbox and NOR gate (`osrf_rt1176_ipc`), the
///   Pico panel package in OCRAM2 (`pico_update`).
/// * What the M7 writes only before releasing this core (the shared block's set-up, the OCRAM
///   code, the SDRAM's UI copy) is covered by the whole-cache invalidate at enable.  Fields only
///   the M4 writes (its status words and counters, `beat`'s fetch_add) need nothing: through a
///   write-through cache its own last store is what the memory holds.
#[cfg(feature = "http-api")]
mod cache {
    const AP_RW: u32 = 0b011 << 24;
    const AP_RO: u32 = 0b110 << 24;
    const TEX1: u32 = 0b001 << 19;
    const S: u32 = 1 << 18;
    const C: u32 = 1 << 17;
    /// RASR's SIZE field for `bytes` (a power of two), plus ENABLE.
    const fn size(bytes: u32) -> u32 {
        ((bytes.trailing_zeros() - 1) << 1) | 1
    }
    #[inline(never)]
    pub fn enable() {
        // SAFETY: this core's MPU, once, first in main, before anything reads the SDRAM; the
        // default map stays behind the two regions (PRIVDEFENA)
        unsafe {
            let mpu = &*cortex_m::peripheral::MPU::PTR;
            mpu.ctrl.write(0);
            cortex_m::asm::dsb();
            cortex_m::asm::isb();
            // 0x2000_0000-0x3FFF_FFFF (system TCM, OCRAM, the shared block, the NOR's AHB
            // window): Normal, not cacheable, shareable (the default map's SRAM region is
            // write-back cacheable: with the cache on it would cache the shared block)
            mpu.rnr.write(0);
            mpu.rbar.write(0x2000_0000);
            mpu.rasr.write(AP_RW | TEX1 | S | size(512 << 20));
            // the SDRAM: Normal, write-through, not shareable, read-only, executable
            mpu.rnr.write(1);
            mpu.rbar.write(0x8000_0000);
            mpu.rasr.write(AP_RO | C | size(64 << 20));
            mpu.ctrl.write(0b101); // PRIVDEFENA | ENABLE
            cortex_m::asm::dsb();
            cortex_m::asm::isb();
        }
        crate::net::lmem::enable();
    }
}

#[cortex_m_rt::entry]
fn main() -> ! {
    #[cfg(feature = "http-api")]
    cache::enable();
    stack::paint();
    let sh = ipc::shared();
    sh.m4_layout.store(ipc::LAYOUT, Release);
    let control = &sh.control;
    if control.version.load(Acquire) != ipc::control::VERSION {
        control.ready.store(4, Release);
        loop {
            cortex_m::asm::wfi();
        }
    }
    let mut cp = unsafe { cortex_m::Peripherals::steal() };
    cp.DCB.enable_trace();
    cp.DWT.enable_cycle_counter();
    // Establish the actual M4 cycle rate without changing either core's clocks.
    let t = time::now_us();
    let c = cortex_m::peripheral::DWT::cycle_count();
    while time::now_us().wrapping_sub(t) < 10_000 {}
    let hz = cortex_m::peripheral::DWT::cycle_count().wrapping_sub(c) * 100;
    sh.m4_hz.store(hz, Release);
    // a restart by the M7 (`ipc::Restart::warm`): the ADCs were set up by this boot's first
    // start and run on (the M7 captures them); `control.adc1` / `adc2` stand as that start left
    // them, and neither ADC is set up again here (the health check may, if one is broken)
    let (bus, adc1_bus) = if sh.restart.m4_warm() { (make_bus(), make_adc1_bus()) } else { init_bus() };
    adc_health::install(adc1_bus);
    control.ready.store(1, Release);
    // the API and the Ethernet (stage B/C): in statics, made once out of line; from this small
    // frame, before the loop's (the futures' and the step's ~28 KB), so the two never stack up
    // (`start_api`'s construction is the deepest chain at boot)
    #[cfg(feature = "http-api")]
    start_api(hz / 1_000_000);
    run(bus, hz)
}

/// The ADC and panel buses brought up (the beat kept while it waits): the panel's and ADC 1's.
#[inline(never)]
fn init_bus() -> (PanelBus, PanelBus) {
    let control = &ipc::shared().control;
    let waker = core::task::Waker::noop();
    let mut cx = core::task::Context::from_waker(waker);
    let init = initialize(make_bus(), make_adc1_bus());
    let mut init = core::pin::pin!(init);
    loop {
        control.beat.fetch_add(1, Release);
        if let core::task::Poll::Ready(bus) = init.as_mut().poll(&mut cx) {
            break bus;
        }
    }
}

/// The main loop: the panel (and a panel update job) with the step around each poll.
#[inline(never)]
fn run(bus: PanelBus, hz: u32) -> ! {
    let sh = ipc::shared();
    #[allow(unused_variables)]
    let control = &sh.control;
    let waker = core::task::Waker::noop();
    let mut cx = core::task::Context::from_waker(waker);
    // in the loop: the M7 watches the beat from here (`ipc::restart`)
    sh.restart.running.store(1, Release);
    let mut step = Step {
        bytes: [0; wire::BYTES],
        pending: None,
        last_beat: time::now_us(),
        hz,
        // SAFETY: made by start_api above; only this loop (through `step`) uses them from here on
        #[cfg(feature = "http-api")]
        net: unsafe { (*core::ptr::addr_of_mut!(API)).assume_init_mut() },
        #[cfg(feature = "http-api")]
        eth: unsafe { (*core::ptr::addr_of_mut!(ETH)).assume_init_mut().as_mut() },
    };
    #[cfg(not(feature = "fw-update"))]
    {
        let future = panel_host::serve(bus);
        let mut future = core::pin::pin!(future);
        loop {
            step.before();
            let _ = future.as_mut().poll(&mut cx);
            step.after();
        }
    }
    // The panel is served until the M7 posts a panel update job (audio already stopped); the job
    // then runs alone on the bus (pico_update).  The M7 resets the rack after the verdict; until
    // then a fresh session is served.
    #[cfg(feature = "fw-update")]
    {
        let mut bus = Some(bus);
        loop {
            let job = serve_panel(bus.take().unwrap_or_else(make_bus), &mut step);
            control.connected.store(0, Release);
            let mut updating = make_bus();
            let outcome = update_panel(&mut updating, job, &mut step);
            sh.panel.finish(job.seq, outcome);
            bus = Some(updating);
        }
    }
}

/// The panel served until the M7 posts an update job.  Its own frame: the panel future and the
/// update's are never on the stack together.
#[cfg(feature = "fw-update")]
#[inline(never)]
fn serve_panel(bus: PanelBus, step: &mut Step) -> ipc::panel::Job {
    let waker = core::task::Waker::noop();
    let mut cx = core::task::Context::from_waker(waker);
    let future = panel_host::serve(bus);
    let mut future = core::pin::pin!(future);
    loop {
        step.before();
        let _ = future.as_mut().poll(&mut cx);
        step.after();
        if let Some(job) = ipc::shared().panel.take() {
            hold_for_the_updating_screen(&mut future, &mut cx, step);
            return job;
        }
    }
}

/// A panel job taken: the panel session served a little longer so the panel gets the status
/// saying it is being updated ("Updating UI", schema 9) and paints it before the bus is the
/// job's (the M7 published it before posting the job; the status is made every 100 ms).
#[cfg(feature = "fw-update")]
#[inline(never)]
fn hold_for_the_updating_screen<F: core::future::Future>(future: &mut core::pin::Pin<&mut F>, cx: &mut core::task::Context<'_>, step: &mut Step) {
    const HOLD_US: u32 = 800_000;
    let start = time::now_us();
    while time::now_us().wrapping_sub(start) < HOLD_US {
        step.before();
        let _ = future.as_mut().poll(cx);
        step.after();
    }
}

/// A panel update job, alone on the bus (`pico_update`).
#[cfg(feature = "fw-update")]
#[inline(never)]
fn update_panel(bus: &mut PanelBus, job: ipc::panel::Job, step: &mut Step) -> ipc::panel::Outcome {
    let waker = core::task::Waker::noop();
    let mut cx = core::task::Context::from_waker(waker);
    let future = pico_update::run(bus, job);
    let mut future = core::pin::pin!(future);
    loop {
        step.before();
        if let core::task::Poll::Ready(outcome) = future.as_mut().poll(&mut cx) {
            return outcome;
        }
        step.after();
    }
}
/// The main loop's work around each poll of the panel future: the beat, the M7's observations
/// in, the network (`http-api`), the panel's and the API's requests out, and the quiet interval.
struct Step {
    bytes: [u8; wire::BYTES],
    pending: Option<([u8; wire::BYTES], usize)>,
    last_beat: u32,
    hz: u32,
    #[cfg(feature = "http-api")]
    net: &'static mut http::Net,
    #[cfg(feature = "http-api")]
    eth: Option<&'static mut net::Net>,
}
impl Step {
    fn before(&mut self) {
        let control = &ipc::shared().control;
        let now = time::now_us();
        if now.wrapping_sub(self.last_beat) >= 10_000 {
            control.beat.fetch_add(1, Release);
            self.last_beat = now;
            // the bench's fault on request (`m4-fault-test`; `profiles/rt1176_rack_app/src/
            // m4_restart.rs`), looked at with the beat
            #[cfg(feature = "m4-fault-test")]
            match ipc::shared().restart.m4_fault() {
                ipc::fault::PANIC => panic!("bench: M4 panic on request (m4-fault-test)"),
                ipc::fault::HANG => loop {
                    core::hint::spin_loop();
                },
                _ => {}
            }
        }
        if let Some(n) = unsafe { control.states.pop(&mut self.bytes) } {
            if let Some(s) = wire::decode_state(&self.bytes[..n]) {
                #[cfg(feature = "http-api")]
                self.net.observe(&s, self.eth.as_deref_mut());
                mirror(s);
            }
        }
    }
    fn after(&mut self) {
        let control = &ipc::shared().control;
        #[cfg(feature = "http-api")]
        match self.eth.as_deref_mut() {
            Some(eth) => http::poll(self.net, eth),
            None => self.net.poll_offline(embassy_time::Instant::now().as_millis()),
        }
        if self.pending.is_none() {
            if let Ok(command) = RACK_LINK.commands.try_receive() {
                self.pending = Some(wire::encode_command(&command));
            } else if let Some((khz, words)) = control_line::take_pick() {
                self.pending = Some(wire::encode_tune(&wire::Tune { khz, pick: Some(words) }));
            } else if let Some(request) = RACK_LINK.layouts.take_for_transport() {
                self.pending = wire::encode_layout(request);
            }
        }
        #[cfg(feature = "http-api")]
        if self.pending.is_none() {
            self.pending = self.net.take_packet();
        }
        if let Some((bytes, n)) = self.pending.as_ref() {
            if unsafe { control.commands.push(&bytes[..*n]) } {
                self.pending = None;
            }
        }
        // No shared-bus polling during this quiet interval (skipped while the panel bus is
        // part way through a sequence, so its next transaction follows straight on).
        if !PANEL_YIELDED.swap(false, core::sync::atomic::Ordering::Relaxed) {
            let start = cortex_m::peripheral::DWT::cycle_count();
            while cortex_m::peripheral::DWT::cycle_count().wrapping_sub(start) < self.hz / 1_000 {
                core::hint::spin_loop();
            }
        }
    }
}
