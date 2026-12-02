// SPDX-License-Identifier: AGPL-3.0-or-later
//! M7 side: bounded state publication and commands; no panel/I2C work on this core.
//!
//! Wire v2 (`rack_control_wire.rs`): the panel's commands and layout requests as before; the
//! control API's sequenced requests are checked here first (`wire::check`, the checks the
//! audio task and `control_line` make) and answered in the next state packets with the exact
//! reason; the packet carries the input meters as API level codes, computed here from the
//! peaks the audio task already publishes (nothing added on the audio path but keeping them).
use crate::RACK_LINK;
use core::sync::atomic::AtomicBool;
use core::sync::atomic::Ordering::{Acquire, Relaxed};
use embassy_time::Timer;
#[path = "../../common/rack_control_wire.rs"]
mod wire;
#[embassy_executor::task]
pub async fn task() {
    let ipc = &osrf_rt1176_ipc::shared().control;
    let mut pending = None;
    let mut received = [0; wire::BYTES];
    let mut ticks = 0u32;
    // the newest answers to sequenced requests, carried by every state packet until pushed out
    let mut replies: heapless::Deque<wire::Reply, { wire::MAX_REPLIES }> = heapless::Deque::new();
    // input channels, from the audio task's status (unknown until its first)
    let mut channels: Option<u8> = None;
    // DWT cycles of the meter conversion and the state packet's encoding, worst per 2 s
    let mut pack_max = 0u32;
    let mut pack_max_ever = 0u32;
    #[cfg(feature = "http-api")]
    let mut net_published: Option<Option<[u8; wire::NET_BYTES]>> = None;
    #[cfg(feature = "http-api")]
    let mut system_published: Option<[u8; wire::SYSTEM_BYTES]> = None;
    #[cfg(feature = "http-api")]
    let mut presets_published: Option<u32> = None;
    loop {
        if ipc.ready.load(Acquire) == 1 {
            // At most one command and one state packet per pass; no waits on the M4.
            if let Some(n) = unsafe { ipc.commands.pop(&mut received) } {
                let accepted = if received.first() == Some(&2) {
                    if let Some(request) = wire::decode_layout(&received[..n]) {
                        let revision = request.revision;
                        match RACK_LINK.layouts.queue(request) {
                            Ok(()) => true,
                            Err(error) => {
                                RACK_LINK.layouts.remote_failed(revision, error);
                                false
                            }
                        }
                    } else {
                        false
                    }
                } else if received.first() == Some(&8) {
                    // the panel's system RF hold (the M4 forwards it; the panel's own show lock
                    // is the only gate there)
                    match wire::decode_rf(&received[..n]) {
                        Some(r) => rf(r) == wire::refusal::ACCEPTED,
                        None => false,
                    }
                } else if received.first() == Some(&5) {
                    // the panel's channel pick (the M4 checked it against the same table)
                    match wire::decode_tune(&received[..n]) {
                        Some(t) => tune(t) == wire::refusal::ACCEPTED,
                        None => false,
                    }
                } else if received.first() == Some(&3) {
                    if let Some((seq, body)) = wire::decode_sequenced(&received[..n]) {
                        let code = sequenced(body, channels);
                        if replies.is_full() {
                            replies.pop_front();
                        }
                        let _ = replies.push_back(wire::Reply { seq, code });
                        code == wire::refusal::ACCEPTED
                    } else {
                        false
                    }
                } else if let Some(command) = wire::decode_command(&received[..n]) {
                    match command {
                        osrf_app_audio_link::RackCommand::Retune { khz } => {
                            tune(wire::Tune { khz, pick: None }) == wire::refusal::ACCEPTED
                        }
                        osrf_app_audio_link::RackCommand::MixName { id, name } => {
                            crate::control_line::rename(id, name)
                        }
                        command => RACK_LINK.commands.try_send(command).is_ok(),
                    }
                } else {
                    false
                };
                if !accepted {
                    ipc.command_rejects.fetch_add(1, Relaxed);
                }
            }
            // Publish only genuinely new audio observations: repeating an old view
            // would both waste M7 time and falsely refresh the panel after audio stalls.
            let status=RACK_LINK.status.try_take();
            embassy_futures::yield_now().await;
            if let Some(status)=status {
                let layout=RACK_LINK.layouts.snapshot();
                embassy_futures::yield_now().await;
                if let Some(layout)=layout {
                    channels = Some(status.slots.iter().map(|s| s.channels).sum());
                    let peaks = status.peaks;
                    let mix_peaks = status.mix_metered.then(|| {
                        let mut p = [(0, 0); wire::MIX_STRIPS];
                        for (d, s) in p.iter_mut().zip(status.mix_peaks.iter()) {
                            *d = *s;
                        }
                        p
                    });
                    let view=crate::panel_host::from_status(status);
                    embassy_futures::yield_now().await;
                    let mut definitions=[None;16];
                    for (id,definition) in definitions.iter_mut().enumerate() {
                        *definition=osrf_app_audio_link::layout::definition(&RACK_LINK,&crate::LINK,id as u8);
                        // Give pending radio IRQs and the pump a service opportunity
                        // between the metadata accessors' short critical sections.
                        embassy_futures::yield_now().await;
                    }
                    let start = cortex_m::peripheral::DWT::cycle_count();
                    let mut meters = [0u8; 32];
                    for (m, p) in meters.iter_mut().zip(peaks.iter()) {
                        *m = wire::level_code(*p);
                    }
                    let mut answers = heapless::Vec::new();
                    for r in replies.iter() {
                        let _ = answers.push(*r);
                    }
                    let khz = RACK_LINK.channel_khz.load(Relaxed);
                    // the pick the rack holds, for the frequency the radio is on (else Custom)
                    let pick = crate::rack_names::current_pick()
                        .filter(|w| crate::chanplan::resolve(*w).is_some_and(|s| s.khz() == khz));
                    let state=wire::State{view,khz,layout,definitions,result:RACK_LINK.layouts.result(),meters,replies:answers,pick,mix_peaks,rf:rf_state()};
                    if let Some(bytes)=wire::encode_state(&state){pending=Some(bytes);}
                    let took = cortex_m::peripheral::DWT::cycle_count().wrapping_sub(start);
                    pack_max = pack_max.max(took);
                    pack_max_ever = pack_max_ever.max(took);
                }
            }
            if let Some(bytes) = pending.as_ref() {
                if unsafe { ipc.states.push(&bytes[..wire::STATE_BYTES]) } {
                    pending = None;
                }
            }
        }
        #[cfg(feature = "http-api")]
        {
            // the system record first: the M4 reads it with the network setting at start (the
            // host name, the password)
            let system = crate::rack_names::published_system();
            if system_published != Some(system) {
                osrf_rt1176_ipc::shared().system.publish(&system);
                system_published = Some(system);
            }
            let saved = crate::rack_names::saved_network();
            if net_published != Some(saved) {
                publish_network(saved);
                net_published = Some(saved);
            }
            // the presets kept in the settings store, for the M4's API: after the boot load and
            // after each save
            let generation = crate::rack_names::presets_generation();
            if presets_published != Some(generation) {
                publish_presets();
                presets_published = Some(generation);
            }
        }
        ticks = ticks.wrapping_add(1);
        if ticks % 100 == 0 {
            defmt::info!("M4 control: ready={} beat={} panel={} configs={} meters={} errors={} adc1={} adc2={} rejects={} state pack max {} cycles (2 s) {} (boot)",ipc.ready.load(Acquire),ipc.beat.load(Acquire),ipc.connected.load(Acquire),ipc.configs.load(Acquire),ipc.meters.load(Acquire),ipc.errors.load(Acquire),ipc.adc1.load(Acquire),ipc.adc2.load(Acquire),ipc.command_rejects.load(Relaxed),pack_max,pack_max_ever);
            pack_max = 0;
        }
        #[cfg(feature = "http-api")]
        if ticks % 250 == 0 {
            log_net();
        }
        Timer::after_millis(20).await;
    }
}

/// A sequenced request (wire v2): checked as the audio task would, then queued; the answer.
fn sequenced(body: Option<wire::Sequenced>, channels: Option<u8>) -> u8 {
    use osrf_app_audio_link::RackCommand;
    use wire::refusal::*;
    let Some(body) = body else { return MALFORMED };
    let command = match body {
        wire::Sequenced::Command(c) => c,
        #[cfg(feature = "http-api")]
        wire::Sequenced::Net(n) => {
            if !crate::rack_names::writable() {
                return STORE_READ_ONLY;
            }
            crate::rack_names::request_network(n.encode());
            return ACCEPTED;
        }
        #[cfg(not(feature = "http-api"))]
        wire::Sequenced::Net(_) => return MALFORMED,
        wire::Sequenced::Tune(t) => return tune(t),
        wire::Sequenced::Rf(r) => return rf(r),
        #[cfg(feature = "http-api")]
        wire::Sequenced::Preset(p) => {
            if !crate::rack_names::writable() {
                return STORE_READ_ONLY;
            }
            let record = (p.len > 0).then(|| &p.record[..p.len as usize]);
            return if crate::rack_names::request_preset(p.slot, record) { ACCEPTED } else { PRESET_REFUSED };
        }
        #[cfg(not(feature = "http-api"))]
        wire::Sequenced::Preset(_) => return MALFORMED,
        #[cfg(feature = "http-api")]
        wire::Sequenced::System(r) => {
            if !crate::rack_names::writable() {
                return STORE_READ_ONLY;
            }
            crate::rack_names::request_system(r);
            return ACCEPTED;
        }
        #[cfg(not(feature = "http-api"))]
        wire::Sequenced::System(_) => return MALFORMED,
    };
    let (positions, on_air) = match RACK_LINK.layouts.snapshot() {
        Some(s) => s.layout.entries.iter().filter(|m| m.active).fold((0usize, 0u16), |(n, mask), m| {
            (n + 1, if m.id < 16 { mask | 1 << m.id } else { mask })
        }),
        None => (0, 0),
    };
    let ctx = wire::Context { busy: RACK_LINK.layouts.busy(), positions, channels, on_air };
    let code = wire::check(&command, &ctx);
    if code != ACCEPTED {
        return code;
    }
    let queued = match command {
        RackCommand::Retune { khz } => return tune(wire::Tune { khz, pick: None }),
        RackCommand::MixName { id, name } => crate::control_line::rename(id, name),
        c => RACK_LINK.commands.try_send(c).is_ok(),
    };
    if queued {
        ACCEPTED
    } else if RACK_LINK.layouts.busy() {
        LAYOUT_BUSY
    } else {
        QUEUE_FULL
    }
}

/// The RF switches (not stored: both on at every boot, as the radio's own `rf_on` was before
/// the rack applied it; `docs/control/API.md` §1.7, §1.3).  Written only by this task.
static SYSTEM_RF: AtomicBool = AtomicBool::new(true);
static RADIO_RF: [AtomicBool; 2] = [const { AtomicBool::new(true) }; 2];

/// An RF switch request (the API's, the panel's hold): the radio's own switch or the system's,
/// and what the transmitter may hold, `system && radio`, for the audio task's radio adapter to
/// follow between two blocks (`osrf_phy_si446x_stream::RF_ON`; it never waits on the chip, the
/// stream and its counters run on).  Nothing else changes: frequency, keys and layout stay.
fn rf(r: wire::Rf) -> u8 {
    match r.target {
        wire::RF_SYSTEM => SYSTEM_RF.store(r.on, Relaxed),
        0 => RADIO_RF[0].store(r.on, Relaxed),
        _ => return wire::refusal::NO_SUCH_RADIO,
    }
    let (system, radio) = (SYSTEM_RF.load(Relaxed), RADIO_RF[0].load(Relaxed));
    osrf_phy_si446x_stream::RF_ON[0].store(system && radio, Relaxed);
    defmt::warn!(
        "RF switch: {=str} {=str} (system {=bool}, radio 0 {=bool}): radio 0's carrier to be {=str}",
        if r.target == wire::RF_SYSTEM { "system" } else { "radio 0" },
        if r.on { "on" } else { "off" },
        system,
        radio,
        if system && radio { "ON" } else { "OFF" }
    );
    wire::refusal::ACCEPTED
}

fn rf_state() -> wire::RfState {
    wire::RfState {
        system: SYSTEM_RF.load(Relaxed),
        radios: [RADIO_RF[0].load(Relaxed), RADIO_RF[1].load(Relaxed)],
        transmitting: [
            osrf_phy_si446x_stream::RF_HELD_ON[0].load(Relaxed),
            osrf_phy_si446x_stream::RF_HELD_ON[1].load(Relaxed),
        ],
    }
}

/// Every retune's one path (the panel's typed frequency and pick, the API's): checked, the
/// radio moved through `control_line::retune` (frequency follow: hold, announce, retune) when
/// the frequency differs, the frequency saved once the rack is on it, and the pick kept or
/// dropped.  A pick must be a channel of this rack's table at `khz`; a typed frequency keeps the
/// held pick only when it is that pick's channel ("Custom" otherwise).  Nothing here picks a
/// channel or retunes on its own.
fn tune(t: wire::Tune) -> u8 {
    use wire::refusal::*;
    if !crate::control_line::frequency_valid(0, t.khz) {
        return FREQUENCY_RANGE;
    }
    if let Some(w) = t.pick {
        if !crate::chanplan::resolve(w).is_some_and(|s| s.khz() == t.khz) {
            return NOT_A_CHANNEL;
        }
    }
    if RACK_LINK.layouts.busy() {
        return LAYOUT_BUSY;
    }
    if t.khz != RACK_LINK.channel_khz.load(Relaxed) {
        if !crate::control_line::retune(0, t.khz) {
            return if RACK_LINK.layouts.busy() { LAYOUT_BUSY } else { QUEUE_FULL };
        }
        // saved once the rack is on it (rack_names)
        crate::rack_names::request_frequency(t.khz);
    }
    match t.pick {
        Some(w) => crate::rack_names::request_pick(Some(w)),
        None if crate::rack_names::current_pick().is_some_and(|w| w[1] == t.khz) => {}
        None => crate::rack_names::request_pick(None),
    }
    ACCEPTED
}

/// The saved network setting into the shared block, for the M4 (DHCP when none is saved, or
/// what is saved cannot be used).
#[cfg(feature = "http-api")]
pub fn publish_network(saved: Option<[u8; wire::NET_BYTES]>) {
    let n = saved.and_then(|b| wire::NetSetting::decode(&b)).unwrap_or(wire::NetSetting::DHCP);
    osrf_rt1176_ipc::shared().net_stored.publish(osrf_rt1176_ipc::net::StoredSetting {
        dhcp: n.dhcp,
        ip: u32::from_be_bytes(n.ip),
        prefix: n.prefix as u32,
        gateway: u32::from_be_bytes(n.gateway),
        dns: u32::from_be_bytes(n.dns),
        off: n.off,
    });
}

/// The presets in the settings store into the shared block (`osrf_rt1176_ipc::presets`).
#[cfg(feature = "http-api")]
fn publish_presets() {
    let table = &osrf_rt1176_ipc::shared().presets;
    for slot in 0..osrf_rt1176_ipc::presets::SLOTS {
        crate::rack_names::preset(slot as u8, &mut |r| {
            table.publish(slot, r);
        });
    }
    table.ready();
}

/// The M4's Ethernet status (`osrf_rt1176_ipc::net`), every 5 s (read only: the M4 writes
/// every field).
#[cfg(feature = "http-api")]
fn log_net() {
    let n = &osrf_rt1176_ipc::shared().net;
    let ip = n.ipv4.load(Acquire).to_be_bytes();
    let gw = n.gateway.load(Acquire).to_be_bytes();
    let mac_hi = n.mac_hi.load(Relaxed).to_be_bytes();
    let mac_lo = n.mac_lo.load(Relaxed).to_be_bytes();
    defmt::info!(
        "api: requests={} ws={} (opened {}) ws_msgs={} changed={} meter_frames={} refused_503={} dropped={} m7 sent={} answered={} refused={} pending={} m4 stack free {} bytes",
        n.http_requests.load(Relaxed),
        n.ws_clients.load(Relaxed),
        n.ws_opened.load(Relaxed),
        n.ws_messages.load(Relaxed),
        n.changed_sent.load(Relaxed),
        n.meter_frames.load(Relaxed),
        n.refused_503.load(Relaxed),
        n.dropped_clients.load(Relaxed),
        n.api_sent.load(Relaxed),
        n.api_answers.load(Relaxed),
        n.api_refused.load(Relaxed),
        n.api_pending.load(Relaxed),
        n.stack_free.load(Relaxed)
    );
    defmt::info!(
        "net: state={} link={}M fd={} ups={} mac_restarts={} dhcp={} leases={} ip={}.{}.{}.{}/{} gw={}.{}.{}.{} mac={=[u8]:02x} phy@{} id={=u32:#010x} bmsr={=u32:#06x} ctrl={=u32:#06x} rx={} tx={} rxerr={} txerr={} mib rx_ok={} crc={} drop={} tx_ok={} polls={} poll_max={}us (5 s) {}us (boot) mdio_max={}us",
        n.state.load(Acquire),
        n.speed.load(Relaxed),
        n.full_duplex.load(Relaxed),
        n.link_ups.load(Relaxed),
        n.mac_restarts.load(Relaxed),
        n.dhcp.load(Relaxed),
        n.leases.load(Relaxed),
        ip[0], ip[1], ip[2], ip[3],
        n.prefix.load(Relaxed),
        gw[0], gw[1], gw[2], gw[3],
        [mac_hi[0], mac_hi[1], mac_hi[2], mac_hi[3], mac_lo[0], mac_lo[1]][..],
        n.phy_addr.load(Relaxed),
        n.phy_id.load(Relaxed),
        n.phy_bmsr.load(Relaxed),
        n.phy_ctrl.load(Relaxed),
        n.rx_frames.load(Relaxed),
        n.tx_frames.load(Relaxed),
        n.rx_errors.load(Relaxed),
        n.tx_errors.load(Relaxed),
        n.mib_rx_ok.load(Relaxed),
        n.mib_rx_crc.load(Relaxed),
        n.mib_rx_drop.load(Relaxed),
        n.mib_tx_ok.load(Relaxed),
        n.polls.load(Relaxed),
        n.poll_max_us.load(Relaxed),
        n.poll_max_ever_us.load(Relaxed),
        n.mdio_max_us.load(Relaxed)
    );
}
