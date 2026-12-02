// SPDX-License-Identifier: AGPL-3.0-or-later
//! The M4's Ethernet (feature `http-api`, docs/control/VISIONCB_HTTP_API.md §7 stage B): the
//! ENET_1G MAC ([`enet`]) and the VisionCB's KSZ9031RN ([`phy`]) at 100 Mb/s, a smoltcp
//! interface with a DHCPv4 client (or the static address `OSRF_RACK_NET_STATIC` names at build
//! time), and ICMP echo answered by the interface.  Status to the M7 through the shared block
//! (`osrf_rt1176_ipc::net`); the M4 has no logger.
//!
//! The M7 has turned the MAC's clock on, set the pads and released the PHY's reset before the M4
//! starts (`rt1176_rack_app/src/enet_prep.rs`).  Polled from the M4's loop once per pass:
//! at most [`RX_PER_PASS`] received frames, one egress pass (the DHCP socket and any queued
//! reply), and an MDIO link check every [`LINK_CHECK_MS`].  Nothing here waits on the bus: MDIO
//! waits are spent on the core's cycle counter (`enet::Enet::mdio`).
//!
//! Stage C: [`SOCKETS_TCP`] TCP sockets listening on port 80 for the control API's server
//! (`osrf_control::rack_server`, driven by `crate::http` through [`Service`]); each pass hands
//! the server the sockets between the receive and the transmit half of the stack's poll.
//! Socket buffers live in the M4's data TCM (only the ENET's DMA needs OCRAM).  The address
//! comes from the M7's settings store (`/config/network`, `osrf_rt1176_ipc::net::Stored`): DHCP
//! unless a static address is stored, or nothing when networking is off; the build-time
//! `OSRF_RACK_NET_STATIC` overrides all three.  [`Net::apply`] changes it while running (the
//! API's trial settings and their revert, the front panel); the DHCP host name follows the rack
//! name ([`Net::set_hostname`]).
//!
//! mDNS (`osrf_control::mdns`): a UDP socket on port 5353 in the group 224.0.0.251 (joined with
//! IGMP; the MAC's group hash filter passes it, `enet`) answers for `<host name>.local` and
//! advertises the API's HTTP server by DNS-SD under the rack name; it probes and announces at
//! every new address and rename.
//!
//! The code runs from the M4's OCRAM slice (memory.x `.ocram_text`); the entry points are not
//! inlined into the loop so that they stay there.

mod enet;
pub mod lmem;
mod phy;
pub mod tcp;

use core::sync::atomic::Ordering::{Relaxed, Release};

use osrf_rt1176_ipc::net as ipc_net;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet, SocketStorage};
use osrf_control::mdns;
use smoltcp::socket::{dhcpv4, udp};
use smoltcp::wire::{DhcpOption, EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint, Ipv4Address, Ipv4Cidr};

/// Received frames handed to smoltcp per pass of the M4's loop.
const RX_PER_PASS: u32 = 4;
const LINK_CHECK_MS: u64 = 500;
/// A transmit ring still full after this long (with the link up) counts as stalled: the MAC is
/// started again ([`Net::watch_mac`]).  Four frames take well under 1 ms at 100 Mb/s.
const TX_STALL_MS: u64 = 1000;
/// The status block is refreshed this often (plus at every event).
const PUBLISH_MS: u64 = 100;
/// The ENET's IPG clock (the BUS root, ~198 MHz measured 2026-10-22) rounded up: the MDC divider
/// from it keeps MDC under 2.5 MHz (~2.06 MHz at 198 MHz).
const BUS_HZ: u32 = 240_000_000;
/// The DHCP client's host name (option 12), so the router's lease list names the rack: the rack
/// name's host name.  Two buffers: a new name goes into the one the DHCP socket does not hold.
static mut HOSTNAMES: [[u8; 16]; 2] = [[0; 16]; 2];
static mut DHCP_OPTIONS: [[DhcpOption<'static>; 1]; 2] = [[DhcpOption { kind: 12, data: &[] }]; 2];

/// TCP sockets for the API (4 WebSocket + 2 HTTP clients, and one to answer `503`:
/// `rack_server::MAX_WS`, `MAX_ACTIVE`).
pub const SOCKETS_TCP: usize = 7;
const TCP_RX: usize = 1536;
/// 3.5 KiB (4 KiB until 2026-10-24: the OCRAM slice needed the room back when the receive
/// buffers returned to it); a pass writes at most the server's 3 KiB scratch per connection
const TCP_TX: usize = 3584;
/// The DHCP client, the mDNS socket, the API's.  In `.uninit`, written in [`Net::new`]: as an
/// initialised static it sat in `.data`, whose copy in the image costs the code TCM its size
/// (~3 KB; SocketStorage::EMPTY is not all zeros).
#[link_section = ".uninit.net_sockets"]
static mut SOCKETS: core::mem::MaybeUninit<[SocketStorage<'static>; 2 + SOCKETS_TCP]> = core::mem::MaybeUninit::uninit();
// in the OCRAM slice (not zeroed, nor need they be): the data TCM is the stack's (2026-10-24:
// with the receive buffers in it the stack reached the bottom of the data TCM at boot, the M4's
// `stack_free` 0; its deepest chains are ~60-80 KB, start_api's construction and a write's
// copies of the state)
#[link_section = ".ocram_bss.tcp_rx"]
static mut TCP_RX_BUFS: [[u8; TCP_RX]; SOCKETS_TCP] = [[0; TCP_RX]; SOCKETS_TCP];
#[link_section = ".ocram_bss.tcp_tx"]
static mut TCP_TX_BUFS: [[u8; TCP_TX]; SOCKETS_TCP] = [[0; TCP_TX]; SOCKETS_TCP];
/// The mDNS socket's buffers and the responder's message, in the OCRAM slice (not zeroed: the
/// metadata is written in [`Net::new`] before use).  1536 received: a querier's known-answer
/// list can fill a frame (a larger datagram is dropped by the socket).
const MDNS_RX: usize = 1536;
const MDNS_TX: usize = 1024;
#[link_section = ".ocram_bss.mdns"]
static mut MDNS_RX_META: [udp::PacketMetadata; 2] = [udp::PacketMetadata::EMPTY; 2];
#[link_section = ".ocram_bss.mdns"]
static mut MDNS_TX_META: [udp::PacketMetadata; 2] = [udp::PacketMetadata::EMPTY; 2];
#[link_section = ".ocram_bss.mdns"]
static mut MDNS_RX_BUF: [u8; MDNS_RX] = [0; MDNS_RX];
#[link_section = ".ocram_bss.mdns"]
static mut MDNS_TX_BUF: [u8; MDNS_TX] = [0; MDNS_TX];
#[link_section = ".ocram_bss.mdns"]
static mut MDNS_OUT: [u8; 512] = [0; 512];
/// How long the M4 waits at start for the M7 to publish the stored network setting.
const STORED_WAIT_US: u32 = 500_000;

/// What the API server does with the sockets each pass ([`Net::poll`]).
pub trait Service {
    /// Socket `i` has a new connection.
    fn opened(&mut self, i: usize, now_ms: u64);
    /// Socket `i`'s connection is gone.
    fn closed(&mut self, i: usize);
    fn in_use(&self, i: usize) -> bool;
    /// The server's pass over the sockets.
    fn serve(&mut self, pool: &mut tcp::Pool<'_>, now_ms: u64);
}

/// The static address (`a.b.c.d/len` or `a.b.c.d/len,gw`), if the build named one.
fn static_config() -> Option<(Ipv4Cidr, Option<Ipv4Address>)> {
    let text = option_env!("OSRF_RACK_NET_STATIC")?;
    let (cidr, gw) = match text.split_once(',') {
        Some((c, g)) => (c, Some(g)),
        None => (text, None),
    };
    let (ip, len) = cidr.split_once('/')?;
    let ip = parse_ipv4(ip)?;
    let len: u8 = len.trim().parse().ok().filter(|l| *l <= 32)?;
    let gw = match gw {
        Some(g) => Some(parse_ipv4(g)?),
        None => None,
    };
    Some((Ipv4Cidr::new(ip, len), gw))
}

fn parse_ipv4(s: &str) -> Option<Ipv4Address> {
    let mut b = [0u8; 4];
    let mut parts = s.trim().split('.');
    for x in b.iter_mut() {
        *x = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then(|| Ipv4Address::from_octets(b))
}

/// The two OCOTP words NXP's SDK reads as the RT1170's unique ID (`SILICONID_ReadUniqueID`:
/// fuse words 16 and 17, the shadow registers at OCOTP + 0x800 + 0x10 x index).
fn unique_id() -> (u32, u32) {
    const FUSE: u32 = 0x40CA_C000 + 0x800;
    // SAFETY: read-only shadow registers of the OCOTP (fuses), read once at start-up
    unsafe {
        (
            core::ptr::read_volatile((FUSE + 16 * 0x10) as *const u32),
            core::ptr::read_volatile((FUSE + 17 * 0x10) as *const u32),
        )
    }
}

/// A locally administered unicast MAC (first byte 0x02) from the unique ID: stable across boots,
/// distinct between chips as far as their IDs are.
fn mac_from(uid: (u32, u32)) -> [u8; 6] {
    // splitmix64 of the 64-bit ID: every bit of the ID reaches every byte used
    let mut z = (uid.0 as u64 | (uid.1 as u64) << 32).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let b = z.to_be_bytes();
    [0x02, b[0], b[1], b[2], b[3], b[4]]
}

fn ip_word(a: Ipv4Address) -> u32 {
    u32::from_be_bytes(a.octets())
}

/// How the interface gets its address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Networking off: no address, no frames taken.
    Off,
    Dhcp,
    /// The address, the gateway, the name server.
    Static(Ipv4Cidr, Option<Ipv4Address>, Option<Ipv4Address>),
}

impl Mode {
    /// From the shared block's (or the API's) words: off, DHCP, or a.b.c.d/prefix with a
    /// gateway and a name server (0 = none).
    pub fn of(off: bool, dhcp: bool, ip: [u8; 4], prefix: u8, gateway: [u8; 4], dns: [u8; 4]) -> Mode {
        let some = |a: [u8; 4]| (a != [0; 4]).then(|| Ipv4Address::from_octets(a));
        if off {
            Mode::Off
        } else if dhcp || prefix == 0 || prefix > 32 {
            Mode::Dhcp
        } else {
            Mode::Static(Ipv4Cidr::new(Ipv4Address::from_octets(ip), prefix), some(gateway), some(dns))
        }
    }
}

/// The address this boot uses: the build's static override, else the M7's stored setting
/// (waited for briefly), else DHCP.
fn boot_address() -> (Mode, bool) {
    if let Some((c, gw)) = static_config() {
        return (Mode::Static(c, gw, None), true);
    }
    let shared = &osrf_rt1176_ipc::shared().net_stored;
    let start = crate::time::now_us();
    loop {
        if let Some((_, s)) = shared.read() {
            let m = Mode::of(s.off, s.dhcp, s.ip.to_be_bytes(), s.prefix as u8, s.gateway.to_be_bytes(), s.dns.to_be_bytes());
            return (m, true);
        }
        if crate::time::now_us().wrapping_sub(start) > STORED_WAIT_US {
            return (Mode::Dhcp, false);
        }
    }
}

/// The host name for the rack name the M7 keeps (published with the network setting, which
/// [`boot_address`] waited for); the default one without.
/// And the rack name.
fn boot_hostname() -> (osrf_control::settings::Hostname, osrf_control::Name) {
    use osrf_control::settings::{self, Settings};
    let s = osrf_rt1176_ipc::shared().system.read().and_then(|(_, r)| Settings::decode(&r)).unwrap_or_default();
    (settings::hostname(&s.name), s.name)
}

fn mdns_group() -> IpEndpoint {
    IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::from_octets(mdns::GROUP)), mdns::PORT)
}

fn mdns_out() -> &'static mut [u8; 512] {
    // SAFETY: the one Net (made once, used from main's loop) is MDNS_OUT's only user, and holds
    // no other reference to it when this is called
    unsafe { &mut *core::ptr::addr_of_mut!(MDNS_OUT) }
}

pub struct Net {
    enet: enet::Enet,
    phy: Option<phy::Phy>,
    link: Option<phy::Link>,
    iface: Interface,
    sockets: SocketSet<'static>,
    dhcp: Option<SocketHandle>,
    tcp: [SocketHandle; SOCKETS_TCP],
    mdns: SocketHandle,
    responder: mdns::Responder,
    fixed: Option<(Ipv4Cidr, Option<Ipv4Address>)>,
    /// Networking off ([`Mode::Off`]).
    off: bool,
    /// The name server in use: the static setting's, or the DHCP lease's first.
    dns: Option<Ipv4Address>,
    /// Which of [`HOSTNAMES`] the DHCP socket holds.
    host_buf: usize,
    /// Whether the M7 published its stored setting in time (else DHCP was used).
    pub stored_known: bool,
    next_link_ms: u64,
    next_publish_ms: u64,
    window_start_ms: u64,
    window_max_us: u32,
    ever_max_us: u32,
    polls: u32,
    /// Counted here and stored (no read-modify-write on the shared block).
    link_ups: u32,
    leases: u32,
    /// Since when the transmit ring has been full (link up), for [`Net::watch_mac`].
    tx_full_since_ms: Option<u64>,
    mac_restarts: u32,
}

fn status() -> &'static ipc_net::Net {
    &osrf_rt1176_ipc::shared().net
}

fn now() -> (u64, u32) {
    let us = embassy_time::Instant::now().as_micros();
    (us, us as u32)
}

impl Net {
    /// The MAC, the PHY (found and configured), the interface.  `cycles_per_us` is the M4's
    /// clock in MHz.  None if the MAC did not come out of reset (status MAC_FAIL).
    #[inline(never)]
    pub fn new(cycles_per_us: u32) -> Option<Net> {
        let st = status();
        st.state.store(ipc_net::state::INIT, Release);
        let uid = unique_id();
        let mac = mac_from(uid);
        st.uid0.store(uid.0, Relaxed);
        st.uid1.store(uid.1, Relaxed);
        st.mac_hi.store(u32::from_be_bytes([mac[0], mac[1], mac[2], mac[3]]), Relaxed);
        st.mac_lo.store(u32::from_be_bytes([mac[4], mac[5], 0, 0]), Relaxed);
        let Some(mut enet) = enet::Enet::new(&mac, BUS_HZ, cycles_per_us) else {
            st.state.store(ipc_net::state::MAC_FAIL, Release);
            return None;
        };
        let phy = phy::find(&mut enet);
        match &phy {
            Some(p) => {
                st.phy_addr.store(p.addr as u32, Relaxed);
                st.phy_id.store(p.id, Relaxed);
                let _ = phy::configure(&mut enet, p);
                st.state.store(ipc_net::state::LINK_DOWN, Release);
            }
            None => {
                st.phy_addr.store(0xFF, Relaxed);
                st.state.store(ipc_net::state::NO_PHY, Release);
            }
        }
        let (us, _) = now();
        let mut config = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
        config.random_seed = (uid.0 as u64) << 32 | uid.1 as u64 ^ us;
        let mut iface = Interface::new(config, &mut enet, smoltcp::time::Instant::from_micros(us as i64));
        // SAFETY: the one Net, made once by main
        let storage: &'static mut [SocketStorage<'static>; 2 + SOCKETS_TCP] = unsafe {
            let p = core::ptr::addr_of_mut!(SOCKETS).cast::<SocketStorage<'static>>();
            for i in 0..2 + SOCKETS_TCP {
                p.add(i).write(SocketStorage::EMPTY);
            }
            (*core::ptr::addr_of_mut!(SOCKETS)).assume_init_mut()
        };
        let mut sockets = SocketSet::new(&mut storage[..]);
        // SAFETY: as SOCKETS: the buffers are handed to the sockets once, here
        let (rx, tx) = unsafe { (&mut *core::ptr::addr_of_mut!(TCP_RX_BUFS), &mut *core::ptr::addr_of_mut!(TCP_TX_BUFS)) };
        let mut rxs = rx.iter_mut();
        let mut txs = tx.iter_mut();
        let tcp = core::array::from_fn(|_| {
            let mut t = smoltcp::socket::tcp::Socket::new(
                smoltcp::socket::tcp::SocketBuffer::new(&mut rxs.next().unwrap()[..]),
                smoltcp::socket::tcp::SocketBuffer::new(&mut txs.next().unwrap()[..]),
            );
            tcp::configure(&mut t);
            sockets.add(t)
        });
        // SAFETY: as SOCKETS; the metadata is written here first (the OCRAM slice's bss is not
        // zeroed)
        let mdns = unsafe {
            core::ptr::addr_of_mut!(MDNS_RX_META).write([udp::PacketMetadata::EMPTY; 2]);
            core::ptr::addr_of_mut!(MDNS_TX_META).write([udp::PacketMetadata::EMPTY; 2]);
            let (rx_meta, rx) = (&mut *core::ptr::addr_of_mut!(MDNS_RX_META), &mut *core::ptr::addr_of_mut!(MDNS_RX_BUF));
            let (tx_meta, tx) = (&mut *core::ptr::addr_of_mut!(MDNS_TX_META), &mut *core::ptr::addr_of_mut!(MDNS_TX_BUF));
            let mut u = udp::Socket::new(
                udp::PacketBuffer::new(&mut rx_meta[..], &mut rx[..]),
                udp::PacketBuffer::new(&mut tx_meta[..], &mut tx[..]),
            );
            let _ = u.bind(mdns::PORT);
            // RFC 6762 §11: sent with IP TTL 255
            u.set_hop_limit(Some(255));
            sockets.add(u)
        };
        let _ = iface.join_multicast_group(Ipv4Address::from_octets(mdns::GROUP));
        let (host, name) = boot_hostname();
        let responder = mdns::Responder::new(&host, &name, uid.0 ^ uid.1.rotate_left(16));
        let (mode, stored_known) = boot_address();
        let mut net = Net {
            enet,
            phy,
            link: None,
            iface,
            sockets,
            dhcp: None,
            tcp,
            mdns,
            responder,
            fixed: None,
            off: false,
            dns: None,
            host_buf: 0,
            stored_known,
            next_link_ms: 0,
            next_publish_ms: 0,
            window_start_ms: us / 1000,
            window_max_us: 0,
            ever_max_us: 0,
            polls: 0,
            link_ups: 0,
            leases: 0,
            tx_full_since_ms: None,
            mac_restarts: 0,
        };
        net.set_hostname(&host, &name);
        net.apply(mode);
        Some(net)
    }

    /// The DHCP host name (option 12) from now on: at the next DHCP request (a lease renewal or
    /// a new lease; the one held is kept).  The mDNS names (host name and rack name `rack`) now:
    /// a goodbye for the old service, then probing and announcing again.
    pub fn set_hostname(&mut self, name: &str, rack: &str) {
        let (us, _) = now();
        let out = mdns_out();
        if let Some(n) = self.responder.set_names(name, rack, us / 1000, out) {
            let _ = self.sockets.get_mut::<udp::Socket>(self.mdns).send_slice(&out[..n], mdns_group());
        }
        let k = 1 - self.host_buf;
        let n = name.len().min(16);
        // SAFETY: buffer `k` is not the one the DHCP socket holds (it holds `host_buf`); only
        // this Net (made once, used from main's loop) touches them
        let opts: &'static [DhcpOption<'static>] = unsafe {
            let b = &mut (*core::ptr::addr_of_mut!(HOSTNAMES))[k];
            b[..n].copy_from_slice(&name.as_bytes()[..n]);
            let names: &'static [[u8; 16]; 2] = &*core::ptr::addr_of!(HOSTNAMES);
            let data: &'static [u8] = &names[k][..n];
            let o = &mut (*core::ptr::addr_of_mut!(DHCP_OPTIONS))[k];
            o[0] = DhcpOption { kind: 12, data };
            let all: &'static [[DhcpOption<'static>; 1]; 2] = &*core::ptr::addr_of!(DHCP_OPTIONS);
            &all[k][..]
        };
        if let Some(h) = self.dhcp {
            self.sockets.get_mut::<dhcpv4::Socket>(h).set_outgoing_options(opts);
        }
        self.host_buf = k;
    }

    fn host_options(&self) -> &'static [DhcpOption<'static>] {
        // SAFETY: as set_hostname: read only, the buffer the socket is given
        let all: &'static [[DhcpOption<'static>; 1]; 2] = unsafe { &*core::ptr::addr_of!(DHCP_OPTIONS) };
        &all[self.host_buf][..]
    }

    /// Changes how the interface gets its address, now.  A change that keeps the address in use
    /// keeps the connections (a static setting's gateway or name server, DHCP to the leased
    /// address as static); any other drops them (they were to the old address) and the stack
    /// starts over: DHCP from discovery, a static address once the link is up, or nothing (off).
    #[inline(never)]
    pub fn apply(&mut self, mode: Mode) {
        let st = status();
        let now = (st.ipv4.load(Relaxed), st.prefix.load(Relaxed));
        let up = self.link.is_some_and(|l| l.up);
        match mode {
            Mode::Static(c, gw, dns) if !self.off && up && now == (ip_word(c.address()), c.prefix_len() as u32) => {
                if let Some(h) = self.dhcp.take() {
                    self.sockets.remove(h);
                }
                self.fixed = Some((c, gw));
                self.dns = dns;
                self.set_address(Some((c, gw)));
                st.dhcp.store(ipc_net::dhcp::STATIC, Relaxed);
                return;
            }
            Mode::Dhcp if !self.off && self.dhcp.is_some() => return,
            _ => {}
        }
        for h in self.tcp {
            self.sockets.get_mut::<smoltcp::socket::tcp::Socket<'static>>(h).abort();
        }
        if let Some(h) = self.dhcp.take() {
            self.sockets.remove(h);
        }
        self.set_address(None);
        self.fixed = None;
        self.dns = None;
        self.off = mode == Mode::Off;
        match mode {
            Mode::Off => {
                st.dhcp.store(ipc_net::dhcp::STATIC, Relaxed);
                if up {
                    st.state.store(ipc_net::state::LINK_UP, Release);
                }
            }
            Mode::Dhcp => {
                let mut socket = dhcpv4::Socket::new();
                socket.set_outgoing_options(self.host_options());
                self.dhcp = Some(self.sockets.add(socket));
                st.dhcp.store(ipc_net::dhcp::SEARCHING, Relaxed);
                if up {
                    st.state.store(ipc_net::state::LINK_UP, Release);
                }
            }
            Mode::Static(c, gw, dns) => {
                self.fixed = Some((c, gw));
                self.dns = dns;
                st.dhcp.store(ipc_net::dhcp::STATIC, Relaxed);
                if up {
                    self.set_address(Some((c, gw)));
                    st.state.store(ipc_net::state::BOUND, Release);
                }
            }
        }
        self.next_publish_ms = 0;
    }

    /// Networking is off ([`Mode::Off`]).
    pub fn off(&self) -> bool {
        self.off
    }

    /// The name server in use (0.0.0.0: none).
    pub fn dns(&self) -> [u8; 4] {
        self.dns.map_or([0; 4], |a| a.octets())
    }

    fn set_address(&mut self, cidr: Option<(Ipv4Cidr, Option<Ipv4Address>)>) {
        let st = status();
        let (us, _) = now();
        self.responder.set_ip(cidr.map(|(c, _)| c.address().octets()), us / 1000);
        self.iface.update_ip_addrs(|addrs| {
            addrs.clear();
            if let Some((c, _)) = cidr {
                let _ = addrs.push(IpCidr::Ipv4(c));
            }
        });
        self.iface.routes_mut().remove_default_ipv4_route();
        match cidr {
            Some((c, gw)) => {
                if let Some(gw) = gw {
                    let _ = self.iface.routes_mut().add_default_ipv4_route(gw);
                }
                st.ipv4.store(ip_word(c.address()), Relaxed);
                st.prefix.store(c.prefix_len() as u32, Relaxed);
                st.gateway.store(gw.map(ip_word).unwrap_or(0), Relaxed);
            }
            None => {
                st.ipv4.store(0, Relaxed);
                st.prefix.store(0, Relaxed);
                st.gateway.store(0, Relaxed);
            }
        }
    }

    fn check_link(&mut self) {
        let Some(p) = &self.phy else { return };
        let Some(l) = phy::link(&mut self.enet, p) else { return };
        let st = status();
        st.phy_bmsr.store(l.bmsr as u32, Relaxed);
        st.phy_ctrl.store(l.ctrl as u32, Relaxed);
        let was_up = self.link.is_some_and(|o| o.up);
        if l.up && !was_up {
            self.enet.start(l.mbps, l.full_duplex);
            self.tx_full_since_ms = None;
            st.speed.store(l.mbps, Relaxed);
            st.full_duplex.store(l.full_duplex as u32, Relaxed);
            self.link_ups = self.link_ups.wrapping_add(1);
            st.link_ups.store(self.link_ups, Relaxed);
            st.state.store(ipc_net::state::LINK_UP, Release);
            if let Some(f) = self.fixed {
                self.set_address(Some(f));
                st.state.store(ipc_net::state::BOUND, Release);
            }
        } else if !l.up && was_up {
            self.enet.stop();
            st.speed.store(0, Relaxed);
            st.state.store(ipc_net::state::LINK_DOWN, Release);
            self.set_address(None);
            if let Some(h) = self.dhcp {
                self.sockets.get_mut::<dhcpv4::Socket>(h).reset();
                st.dhcp.store(ipc_net::dhcp::SEARCHING, Relaxed);
            }
        }
        self.link = Some(l);
        let mib = self.enet.mib();
        st.mib_rx_ok.store(mib.0, Relaxed);
        st.mib_rx_crc.store(mib.1, Relaxed);
        st.mib_rx_drop.store(mib.2, Relaxed);
        st.mib_tx_ok.store(mib.3, Relaxed);
        st.mdio_max_us.store(self.enet.mdio_max_us, Relaxed);
    }

    /// With the link up: the MAC started again (rings reset, as at a link-up) when it disabled
    /// itself (a DMA bus error clears ETHEREN) or its transmit ring has been full for
    /// [`TX_STALL_MS`].  Either would otherwise last until the next link change: the receive
    /// side waits on a free transmit descriptor (`enet::Enet::receive`).  Counted in the status
    /// block (`mac_restarts`).
    fn watch_mac(&mut self, l: phy::Link, ms: u64) {
        let stalled = if !self.enet.enabled() {
            true
        } else if self.enet.tx_full() {
            let since = *self.tx_full_since_ms.get_or_insert(ms);
            ms.saturating_sub(since) >= TX_STALL_MS
        } else {
            self.tx_full_since_ms = None;
            false
        };
        if stalled {
            self.enet.start(l.mbps, l.full_duplex);
            self.tx_full_since_ms = None;
            self.mac_restarts = self.mac_restarts.wrapping_add(1);
            status().mac_restarts.store(self.mac_restarts, Relaxed);
        }
    }

    /// The API's sockets, outside [`Net::poll`] (a state packet's fan-out).
    #[inline(never)]
    pub fn with_pool(&mut self, f: &mut dyn FnMut(&mut tcp::Pool<'_>)) {
        let mut pool = tcp::Pool { sockets: &mut self.sockets, handles: &self.tcp };
        f(&mut pool);
    }

    /// The address in use now: (DHCP or static, a.b.c.d, prefix, gateway), from the status the
    /// M4 publishes.
    pub fn address(&self) -> (bool, [u8; 4], u8, [u8; 4]) {
        let st = status();
        (
            self.dhcp.is_some(),
            st.ipv4.load(Relaxed).to_be_bytes(),
            st.prefix.load(Relaxed) as u8,
            st.gateway.load(Relaxed).to_be_bytes(),
        )
    }

    /// The MAC and the link (Mb/s, full duplex).
    pub fn link(&self) -> ([u8; 6], u16, bool) {
        let st = status();
        let hi = st.mac_hi.load(Relaxed).to_be_bytes();
        let lo = st.mac_lo.load(Relaxed).to_be_bytes();
        let up = self.link.filter(|l| l.up);
        ([hi[0], hi[1], hi[2], hi[3], lo[0], lo[1]], up.map_or(0, |l| l.mbps as u16), up.is_some_and(|l| l.full_duplex))
    }

    /// The mDNS datagrams received (answered when the responder has a reply), then a due probe
    /// or announcement.
    fn mdns(&mut self, ms: u64) {
        let out = mdns_out();
        let sock = self.sockets.get_mut::<udp::Socket>(self.mdns);
        while let Ok((data, meta)) = sock.recv() {
            let from = meta.endpoint;
            if let Some((n, to)) = self.responder.receive(data, from.port == mdns::PORT, ms, out) {
                let _ = sock.send_slice(&out[..n], if to == mdns::To::Group { mdns_group() } else { from });
            }
        }
        if let Some(n) = self.responder.poll(ms, out) {
            let _ = sock.send_slice(&out[..n], mdns_group());
        }
    }

    /// One bounded pass (module comment), the API's `svc` between the stack's receive and
    /// transmit halves.
    #[inline(never)]
    pub fn poll(&mut self, svc: &mut dyn Service) {
        let (us, start) = now();
        let ms = us / 1000;
        if ms >= self.next_link_ms {
            self.next_link_ms = ms + LINK_CHECK_MS;
            self.check_link();
        }
        if !self.link.is_some_and(|l| l.up) || self.off {
            // no frames, but the server keeps its deadlines (a trial setting's revert among them)
            let mut pool = tcp::Pool { sockets: &mut self.sockets, handles: &self.tcp };
            svc.serve(&mut pool, ms);
        } else if let Some(l) = self.link.filter(|l| l.up) {
            self.watch_mac(l, ms);
            let t = smoltcp::time::Instant::from_micros(us as i64);
            self.enet.set_budget(RX_PER_PASS);
            for _ in 0..RX_PER_PASS {
                use smoltcp::iface::PollIngressSingleResult::None as Idle;
                if let Idle = self.iface.poll_ingress_single(t, &mut self.enet, &mut self.sockets) {
                    break;
                }
            }
            self.enet.set_budget(0);
            tcp::lifecycle(&mut self.sockets, &self.tcp, svc, ms);
            {
                let mut pool = tcp::Pool { sockets: &mut self.sockets, handles: &self.tcp };
                svc.serve(&mut pool, ms);
            }
            self.mdns(ms);
            let _ = self.iface.poll_egress(t, &mut self.enet, &mut self.sockets);
            if let Some(h) = self.dhcp {
                let event = match self.sockets.get_mut::<dhcpv4::Socket>(h).poll() {
                    Some(dhcpv4::Event::Configured(c)) => {
                        self.dns = c.dns_servers.first().copied();
                        Some(Some((c.address, c.router)))
                    }
                    Some(dhcpv4::Event::Deconfigured) => {
                        self.dns = None;
                        Some(None)
                    }
                    None => None,
                };
                if let Some(cfg) = event {
                    let st = status();
                    let bound = cfg.is_some();
                    self.set_address(cfg);
                    if bound {
                        self.leases = self.leases.wrapping_add(1);
                        st.leases.store(self.leases, Relaxed);
                        st.dhcp.store(ipc_net::dhcp::BOUND, Relaxed);
                        st.state.store(ipc_net::state::BOUND, Release);
                    } else {
                        st.dhcp.store(ipc_net::dhcp::SEARCHING, Relaxed);
                        st.state.store(ipc_net::state::LINK_UP, Release);
                    }
                    self.next_publish_ms = 0;
                }
            }
        }
        self.polls = self.polls.wrapping_add(1);
        let (_, end) = now();
        let took = end.wrapping_sub(start);
        self.window_max_us = self.window_max_us.max(took);
        self.ever_max_us = self.ever_max_us.max(took);
        let st = status();
        if ms >= self.window_start_ms + 5000 {
            st.poll_max_us.store(self.window_max_us, Relaxed);
            self.window_max_us = 0;
            self.window_start_ms = ms;
        }
        if ms >= self.next_publish_ms {
            self.next_publish_ms = ms + PUBLISH_MS;
            st.rx_frames.store(self.enet.rx.frames, Relaxed);
            st.tx_frames.store(self.enet.tx.frames, Relaxed);
            st.rx_errors.store(self.enet.rx.errors, Relaxed);
            st.tx_errors.store(self.enet.tx.errors, Relaxed);
            st.polls.store(self.polls, Relaxed);
            st.poll_max_ever_us.store(self.ever_max_us, Relaxed);
        }
    }
}
