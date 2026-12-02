// SPDX-License-Identifier: AGPL-3.0-or-later
// Shared semantic host; platform modules supply PanelBus and hardware hooks (`SystemHost`: the
// system-settings registers, `osrf_panel::system`, or a stub where the rack has none).
use core::sync::atomic::Ordering;
use embassy_time::{Duration, Instant, Timer};
use osrf_app_audio_link::RackCommand;
use osrf_panel::rack::{Radio, Slot, View as RackView, Width, MAX_INPUTS};
use osrf_panel::{
    host::HostError,
    state::{self, Ledger, Peer, CONFIG_BYTES},
};

/// I2C failures in a row after which the panel counts as absent (unplugged or unpowered): it is
/// then tried every [`ABSENT_RETRY`] instead of [`RETRY`], and its I2C failures are not counted as
/// errors.  A protocol or readback failure means a panel answered, so it ends the run.
const ABSENT_AFTER: u32 = 3;
const RETRY: Duration = Duration::from_secs(2);
const ABSENT_RETRY: Duration = Duration::from_secs(5);

pub async fn serve(mut bus: PanelBus) {
    let mut state = State::new();
    let mut misses = 0u32;
    defmt::info!("panel state: Pico-owned UI; metadata, meter deltas and commands");
    loop {
        // the including module's own use of the bus between panel exchanges (the VisionCB
        // rack's ADC 2 shares it: `between_exchanges`)
        between_exchanges(&mut bus).await;
        if let Some(status) = RACK_LINK.status.try_take() {
            state.view = from_status(status);
            state.last_status = Some(Instant::now());
        }
        // Keep failures attributable: Protocol includes local validation and packet format
        // checks as well as CRC. It does not by itself identify incompatible Pico firmware.
        let mut stage = 0u8;
        let result = ControlPoll(state.exchange(&mut bus, &mut stage)).await;
        if let Err(error) = result {
            misses = if matches!(error, HostError::Bus(_)) {
                misses.saturating_add(1)
            } else {
                0
            };
            if misses == ABSENT_AFTER + 1 {
                defmt::warn!(
                    "panel state: no I2C answer {} times in a row; panel absent, trying every {} s",
                    misses,
                    ABSENT_RETRY.as_secs()
                );
            }
            let absent = misses > ABSENT_AFTER;
            if !absent {
                state.errors = state.errors.saturating_add(1);
            }
            match error {
                _ if absent => {}
                HostError::Bus(e) => defmt::warn!("panel state: I2C {}", defmt::Debug2Format(&e)),
                HostError::Protocol => {
                    defmt::warn!("panel state: protocol validation failed at stage {} (1=identify 2=encode 3=publish 4=meters 5=request 6=ack 7=verify 8=layouts 9=channel plan 10=system); not necessarily CRC", stage)
                }
                HostError::Readback => {
                    defmt::warn!("panel state: peer reset/rejected packet/readback mismatch")
                }
            }
            let recovery = bus.recover().await;
            i2c_guard::log_recovery("panel state", &recovery);
            state.peer = None;
            state.config = None;
            // in slices, the bus's other user served between them
            let until = Instant::now() + if absent { ABSENT_RETRY } else { RETRY };
            while Instant::now() < until {
                Timer::after(Duration::from_millis(250).min(until.saturating_duration_since(Instant::now()))).await;
                between_exchanges(&mut bus).await;
            }
        } else {
            if misses > ABSENT_AFTER {
                defmt::info!("panel state: panel answering again");
            }
            misses = 0;
            Timer::after_millis(5).await;
        }
        if Instant::now() >= state.next_log {
            report_panel(state.config.is_some(), state.configs, state.updates, state.errors);
            let underruns = port_underruns();
            defmt::info!("panel state: connected={} config_updates={} meter_updates={} errors={} max_meter_us={} I2C_timing_us={} port_underruns={}",
                state.config.is_some(),state.configs,state.updates,state.errors,core::mem::take(&mut state.max_meter_us),bus.take_longest().as_micros(),underruns);
            state.next_log = Instant::now() + Duration::from_secs(10);
        }
    }
}
struct State {
    #[cfg(feature = "native-layout")]
    layouts: crate::panel_layouts::Bridge,
    #[cfg(feature = "native-layout")]
    layouts_supported: bool,
    #[cfg(feature = "native-layout")]
    modes_supported: bool,
    /// The panel takes a channel plan (configuration schema 5 or later), and whether this
    /// session's plan went over; the plan is the rack's (`channel_plan`, the including module's).
    plan_supported: bool,
    plan_sent: bool,
    /// The panel takes mix level meters (configuration schema 6,
    /// `osrf_panel::state::MIX_METERS_SCHEMA`).
    mix_meters_supported: bool,
    system: SystemHost,
    plan: Option<osrf_panel::chanplan::Plan>,
    peer: Option<Peer>,
    view: RackView,
    last_status: Option<Instant>,
    config: Option<[u8; CONFIG_BYTES]>,
    generation: u32,
    meter_sequence: u16,
    levels_sent: [u8; MAX_INPUTS],
    mix_levels_sent: [(u8, u8); osrf_panel::rack::MAX_MIXES],
    adc_sent: u8,
    last_meters: Option<Instant>,
    next_poll: Instant,
    next_info: Instant,
    next_log: Instant,
    ledger: Ledger,
    rejected: u16,
    errors: u32,
    updates: u32,
    configs: u32,
    max_meter_us: u64,
}
impl State {
    fn new() -> Self {
        Self {
            #[cfg(feature = "native-layout")]
            layouts: crate::panel_layouts::Bridge::new(),
            #[cfg(feature = "native-layout")]
            layouts_supported: false,
            #[cfg(feature = "native-layout")]
            modes_supported: false,
            plan_supported: false,
            plan_sent: false,
            mix_meters_supported: false,
            system: SystemHost::new(),
            plan: channel_plan(),
            peer: None,
            view: RackView::empty(),
            last_status: None,
            config: None,
            generation: 0,
            meter_sequence: 0,
            levels_sent: [0; MAX_INPUTS],
            mix_levels_sent: [(0, 0); osrf_panel::rack::MAX_MIXES],
            adc_sent: 255,
            last_meters: None,
            next_poll: Instant::now(),
            next_info: Instant::now(),
            next_log: Instant::now(),
            ledger: Ledger::new(),
            rejected: 0,
            errors: 0,
            updates: 0,
            configs: 0,
            max_meter_us: 0,
        }
    }
    #[inline(always)]
    async fn exchange(
        &mut self,
        bus: &mut PanelBus,
        stage: &mut u8,
    ) -> Result<(), HostError<i2c_guard::Error>> {
        if self.peer.is_none() {
            *stage = 1;
            let mut frame = [0; 24];
            let (remote, _, count) = Peer::info_with_frame(bus, &mut frame).await?;
            #[cfg(feature = "native-layout")]
            {
                self.layouts_supported = frame[20] == osrf_panel::layouts::VERSION;
                self.modes_supported = frame[21] == osrf_panel::mode_catalog::VERSION;
                self.layouts.disconnect();
            }
            self.plan_supported = frame[19] >= osrf_panel::chanplan::SCHEMA;
            self.mix_meters_supported = frame[19] >= osrf_panel::state::MIX_METERS_SCHEMA;
            self.system.connect(frame[19]);
            self.plan_sent = false;
            // A distinct resident session prevents replay across deterministic host boots.
            self.peer = Some(Peer::new(remote.wrapping_add(1).max(1)));
            self.rejected = count;
            self.ledger = Ledger::new();
            self.config = None;
            self.generation = 0;
            self.meter_sequence = 0;
            self.last_meters = None;
            self.next_poll = Instant::now();
            defmt::info!("panel state: semantic protocol negotiated");
        }
        let remote_peer = self.peer.as_ref().unwrap();
        let fresh = self
            .last_status
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1));
        if fresh {
            *stage = 2;
            let desired = configuration(&self.view, RACK_LINK.channel_khz.load(Ordering::Relaxed))
                .map_err(|_| HostError::Protocol)?;
            if self.config.as_ref() != Some(&desired) {
                self.generation = self.generation.wrapping_add(1).max(1);
                *stage = 3;
                remote_peer.config(bus, &desired, self.generation).await?;
                self.config = Some(desired);
                self.configs = self.configs.saturating_add(1);
                self.meter_sequence = 0;
                self.last_meters = None;
                defmt::info!(
                    "panel state: configuration generation={} readback verified",
                    self.generation
                );
            }
            #[cfg(osrf_input_pcm1863)]
            let adc = crate::studio_adc::panel_control();
            #[cfg(not(osrf_input_pcm1863))]
            let adc = 0;
            let mix_metered = self.mix_meters_supported && self.view.mix_metered;
            if self.levels_sent != self.view.levels
                || (mix_metered && self.mix_levels_sent != self.view.mix_levels)
                || self.adc_sent != adc
                || self
                    .last_meters
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
            {
                self.meter_sequence = self.meter_sequence.wrapping_add(1).max(1);
                let started = Instant::now();
                *stage = 4;
                remote_peer
                    .meters(
                        bus,
                        self.generation,
                        self.meter_sequence,
                        adc,
                        &self.view.levels[..self.view.channels() as usize],
                    )
                    .await?;
                let strips = self.view.mixes.len().min(8);
                if mix_metered && strips > 0 {
                    remote_peer
                        .mix_meters(
                            bus,
                            self.generation,
                            self.meter_sequence,
                            adc,
                            &self.view.mix_levels[..strips],
                        )
                        .await?;
                    self.mix_levels_sent = self.view.mix_levels;
                }
                self.max_meter_us = self.max_meter_us.max(started.elapsed().as_micros());
                self.levels_sent = self.view.levels;
                self.adc_sent = adc;
                self.last_meters = Some(Instant::now());
                self.updates = self.updates.saturating_add(1);
            }
        }
        if self.plan_supported && !self.plan_sent && self.config.is_some() {
            if let Some(plan) = self.plan.as_ref() {
                *stage = 9;
                osrf_panel::chanplan::publish(bus, plan).await?;
                defmt::info!("panel state: channel plan sent ({} groups) and read back", plan.groups().len());
            }
            self.plan_sent = true;
        }
        if self.config.is_some() {
            *stage = 10;
            self.system.service(bus).await?;
        }
        #[cfg(feature = "native-layout")]
        if self.layouts_supported && self.config.is_some() {
            *stage = 8;
            self.layouts
                .service(bus, remote_peer.session, self.generation, fresh, &self.view, self.modes_supported)
                .await?;
        }
        if self.config.is_some() && Instant::now() >= self.next_poll {
            self.next_poll = Instant::now() + Duration::from_millis(25);
            *stage = 5;
            if let Some(request) = remote_peer.request(bus).await? {
                let fresh = self
                    .last_status
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(1));
                let result = decide_request(
                    &mut self.ledger,
                    request,
                    self.generation,
                    fresh,
                    &self.view,
                );
                *stage = 6;
                remote_peer.ack(bus, request.sequence, result).await?;
                defmt::info!("panel state: Apply seq={} generation={} mix={} left={} right={} result={} (0=queued, readback follows)",
                        request.sequence,request.generation,request.route.mix,request.route.left,request.route.right,result);
            }
        }
        if self.config.is_some() && Instant::now() >= self.next_info {
            *stage = 7;
            let mut frame = [0; 24];
            let info = Peer::info_with_frame(bus, &mut frame).await;
            if matches!(info, Err(HostError::Protocol)) {
                defmt::warn!(
                    "panel state: rejected INFO bytes={=[u8]:#x}",
                    frame.as_slice()
                );
            }
            let (session, remote_generation, count) = info?;
            if session != remote_peer.session
                || remote_generation != self.generation
                || count != self.rejected
            {
                defmt::warn!("panel state: INFO session={}/{} generation={}/{} rejected={}/{} (actual/expected)",
                        session,remote_peer.session,remote_generation,self.generation,count,self.rejected);
                return Err(HostError::Readback);
            }
            self.next_info = Instant::now() + Duration::from_millis(500);
        }
        Ok::<(), HostError<i2c_guard::Error>>(())
    }
}

// Command parsing/validation is background work, kept out of scarce audio ITCM.
#[inline(never)]
#[cfg_attr(feature = "panel-cold-ocram", link_section = ".osrf_cold")]
fn decide_request(
    ledger: &mut Ledger,
    request: state::Request,
    generation: u32,
    fresh: bool,
    view: &RackView,
) -> u8 {
    ledger.decide_any(
        request,
        generation,
        fresh,
        view,
        |route, master, name, radio, group| {
            if RACK_LINK.layouts.busy() {
                return false;
            }
            if let (Some((radio, khz)), Some(group)) = (radio, group) {
                return crate::control_line::pick(radio, group, khz);
            }
            if let Some((radio, khz)) = radio {
                return crate::control_line::retune(radio, khz);
            }
            if let Some(name) = name {
                return view.mix_ids[route.mix as usize]
                    .checked_sub(1)
                    .is_some_and(|id| crate::control_line::rename(id, name));
            }
            let command = match master {
                Some((gain, mute)) => RackCommand::MixSettings {
                    mix: route.mix,
                    left: route.left,
                    right: route.right,
                    gain,
                    mute,
                },
                None => RackCommand::Route {
                    mix: route.mix,
                    left: route.left,
                    right: route.right,
                },
            };
            RACK_LINK.commands.try_send(command).is_ok()
        },
    )
}

// Board adapter: share observed values, never UI widgets or rendering instructions.
#[inline(never)]
#[cfg_attr(feature = "panel-cold-ocram", link_section = ".osrf_cold")]
fn configuration(view: &RackView, khz: u32) -> Result<[u8; CONFIG_BYTES], osrf_panel::Error> {
    let mut view = view.clone();
    if let Some(r) = view.radios.first_mut() {
        r.khz = khz;
    }
    state::encode(&view, khz)
}

include!("rack_panel_view.rs");

// The panel is a background control task. Its future (including the optional layout
// catalog/transport) runs from cached RAM, leaving audio/radio hot code in ITCM.
struct ControlPoll<F>(F);
impl<F: core::future::Future> core::future::Future for ControlPoll<F> {
    type Output = F::Output;
    #[inline(never)]
    #[cfg_attr(feature = "panel-cold-ocram", link_section = ".osrf_cold.panel_poll")]
    fn poll(
        self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<Self::Output> {
        // SAFETY: projecting the pinned future does not move it.
        unsafe { self.map_unchecked_mut(|s| &mut s.0) }.poll(cx)
    }
}
