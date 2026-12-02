// SPDX-License-Identifier: AGPL-3.0-or-later
//! A running chip's state read back and compared with what it was set to, for a stream that
//! must not stop: a module that browned out, took an ESD hit or a bad SPI write comes back on
//! its power-on defaults (or a wrong property) and would otherwise transmit or receive wrong,
//! or not at all, with nothing noticing.
//!
//! A round, once a [`PERIOD_MS`]: `REQUEST_DEVICE_STATE` and four `GET_PROPERTY` reads (the
//! modem group's first 13 bytes: modulation and source, data rate with any trim, NCO, deviation;
//! `PA_MODE` / `PA_PWR_LVL`; `FREQ_CONTROL_INTE` / `FRAC`; `MODEM_CLKGEN_BAND`).  Each read goes
//! out as two non-blocking steps on separate calls (the command after one CTS check, then its
//! reply once the chip has it), so a caller between two stream blocks never waits on the chip.
//! These are status and property reads; the API description lists no state change for either,
//! and the stream code already sends `GET_MODEM_STATUS` (pack) and `SET_PROPERTY PA_PWR_LVL` /
//! `MODEM_DATA_RATE` (rack, mid-transmit) the same way.  That a read mid-transmit leaves the
//! direct-mode stream untouched is *unverified* on the bench.
//!
//! Debounce: one bad round (any byte off the [`Snapshot`] taken when the stream started, a state
//! other than the stream's, or no answer) only makes the next round come at once; only
//! [`BAD_ROUNDS`] bad rounds in a row ask for a recovery ([`Verdict::Recover`]), and recoveries
//! that follow each other without a good round between them back off (1, 2, 4 .. 32 s).

/// Rounds a second, at most, while the chip reads back clean.
pub const PERIOD_MS: u32 = 1000;
/// After a bad round, the next one after this (a second, independent read).
pub const CONFIRM_MS: u32 = 5;
/// Bad rounds in a row before a recovery.
pub const BAD_ROUNDS: u8 = 3;
/// Calls a reply may take before the read counts as unanswered (the chip answers
/// `GET_PROPERTY` in tens of microseconds; a caller comes about every 0.3 ms).
pub const REPLY_TRIES: u16 = 64;
/// The longest hold-off between recoveries that follow each other with no good round.
pub const MAX_BACKOFF_MS: u32 = 32_000;

/// What a round reads, in order: (command, its length, the reply's length).
const STEPS: [([u8; 4], usize, usize); 5] = [
    ([crate::cmd::REQUEST_DEVICE_STATE, 0, 0, 0], 1, 2),
    ([crate::cmd::GET_PROPERTY, 0x20, 13, 0x00], 4, 13),
    ([crate::cmd::GET_PROPERTY, 0x22, 2, 0x00], 4, 2),
    ([crate::cmd::GET_PROPERTY, 0x40, 4, 0x00], 4, 4),
    ([crate::cmd::GET_PROPERTY, 0x20, 1, 0x51], 4, 1),
];

/// The properties a round compares, as the chip reported them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Snapshot {
    /// `MODEM_MOD_TYPE` .. `MODEM_FREQ_DEV` (0x2000..0x200C).
    pub modem: [u8; 13],
    /// `PA_MODE`, `PA_PWR_LVL` (0x2200, 0x2201).
    pub pa: [u8; 2],
    /// `FREQ_CONTROL_INTE`, `FREQ_CONTROL_FRAC` (0x4000..0x4003).
    pub freq: [u8; 4],
    /// `MODEM_CLKGEN_BAND` (0x2051).
    pub band: u8,
}

impl Snapshot {
    /// The `MODEM_DATA_RATE` bytes (a symbol rate trim moves them).
    pub fn set_data_rate(&mut self, rate: u32) {
        let r = rate.to_be_bytes();
        self.modem[3..6].copy_from_slice(&r[1..]);
    }
    pub fn set_pa_level(&mut self, level: u8) {
        self.pa[1] = level;
    }
    /// Which groups differ: bit 0 modem, 1 PA, 2 frequency, 3 band.
    pub fn diff(&self, other: &Snapshot) -> u8 {
        (self.modem != other.modem) as u8
            | ((self.pa != other.pa) as u8) << 1
            | ((self.freq != other.freq) as u8) << 2
            | ((self.band != other.band) as u8) << 3
    }
}

/// A finished round's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Verdict {
    Healthy,
    /// A bad round, not (yet) confirmed: [`Fault`] says what was off.
    Suspect(Fault),
    /// [`BAD_ROUNDS`] bad rounds in a row and the back-off has run out: re-apply the
    /// configuration and restart the stream, then [`Watch::recovered`].
    Recover(Fault),
}

/// What made a round bad.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Fault {
    /// The state byte read (0xFF: not read).
    pub state: u8,
    /// [`Snapshot::diff`]'s groups.
    pub diff: u8,
    /// A read went unanswered (no CTS within [`REPLY_TRIES`] calls) or the bus failed.
    pub no_answer: bool,
    /// The board's port saw no data clock (a stalled transmit ring: [`Watch::stalled`]).
    pub stalled: bool,
}

/// Counters for the log, cumulative since boot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Stats {
    pub rounds: u32,
    pub bad_rounds: u32,
    pub recoveries: u32,
    /// Rounds abandoned because another command used the chip mid-round.
    pub cancelled: u32,
    pub last_fault: Fault,
}

/// The read-back state machine; the caller owns the chip and the clock.
#[derive(Debug)]
pub struct Watch {
    golden: Option<Snapshot>,
    expect_state: u8,
    read: Snapshot,
    state: u8,
    step: u8,
    /// The step's command is out; its reply is due.
    pending: bool,
    tries: u16,
    fault: Fault,
    next_at: u32,
    bad: u8,
    /// Recoveries since the last good round, and when the last one was.
    streak: u8,
    recovered_at: u32,
    stats: Stats,
}

impl Default for Watch {
    fn default() -> Self {
        Self::new()
    }
}

/// `a` is at or after `b` on a wrapping millisecond clock.
fn reached(now: u32, at: u32) -> bool {
    (now.wrapping_sub(at) as i32) >= 0
}

impl Watch {
    pub const fn new() -> Self {
        Watch {
            golden: None,
            expect_state: 0,
            read: Snapshot { modem: [0; 13], pa: [0; 2], freq: [0; 4], band: 0 },
            state: 0xFF,
            step: 0,
            pending: false,
            tries: 0,
            fault: Fault { state: 0xFF, diff: 0, no_answer: false, stalled: false },
            next_at: 0,
            bad: 0,
            streak: 0,
            recovered_at: 0,
            stats: Stats {
                rounds: 0,
                bad_rounds: 0,
                recoveries: 0,
                cancelled: 0,
                last_fault: Fault { state: 0xFF, diff: 0, no_answer: false, stalled: false },
            },
        }
    }
    /// Start watching: `golden` is what the chip read right after the stream started, `state`
    /// the device state the stream holds it in (`State::Tx` / `State::Rx`).  The first round
    /// comes a [`PERIOD_MS`] from `now_ms`.  A bad-round count in progress is kept (a recovery
    /// re-arms here and must still be confirmed clean).
    pub fn arm(&mut self, golden: Snapshot, state: crate::State, now_ms: u32) {
        self.golden = Some(golden);
        self.expect_state = state as u8;
        self.restart_round();
        self.next_at = now_ms.wrapping_add(PERIOD_MS);
    }
    /// Stop watching (the chip leaves the stream: retune, scan, idle).
    pub fn disarm(&mut self) {
        self.golden = None;
        self.pending = false;
        self.bad = 0;
    }
    pub fn armed(&self) -> bool {
        self.golden.is_some()
    }
    pub fn golden(&self) -> Option<Snapshot> {
        self.golden
    }
    /// The intended state moved (a trim, a PA change): the golden copy follows.
    pub fn golden_mut(&mut self) -> Option<&mut Snapshot> {
        self.golden.as_mut()
    }
    /// A request is out and its reply not yet read: nobody else may use the chip's command
    /// buffer until [`Self::poll`] has read it (or [`Self::cancel`]).
    pub fn busy(&self) -> bool {
        self.pending
    }
    /// Another command went to the chip: a reply still due would be that command's, so the
    /// round starts over.
    pub fn cancel(&mut self) {
        if self.pending || self.step != 0 {
            self.stats.cancelled = self.stats.cancelled.wrapping_add(1);
        }
        self.restart_round();
    }
    pub fn stats(&self) -> Stats {
        self.stats
    }
    fn restart_round(&mut self) {
        self.step = 0;
        self.pending = false;
        self.tries = 0;
        self.state = 0xFF;
        self.fault = Fault { state: 0xFF, ..Fault::default() };
    }
    /// The board's port saw the data clock stop (a transmitter's ring that did not drain): a
    /// bad round by itself, no read needed (the chip is not streaming either way).
    pub fn stalled(&mut self, now_ms: u32) -> Option<Verdict> {
        self.golden?;
        self.restart_round();
        self.fault.stalled = true;
        Some(self.finish(now_ms))
    }
    /// One step of the round, if one is due: at most one SPI transaction through `io`.  `io(cmd,
    /// out)` with a command sends it after one CTS check (`Ok(false)`: the chip was busy, nothing
    /// sent); with an empty command it reads the reply into `out` (`Ok(false)`: not ready yet).
    /// `Some` when a round has finished.
    pub fn poll(
        &mut self,
        now_ms: u32,
        io: &mut dyn FnMut(&[u8], &mut [u8]) -> Result<bool, ()>,
    ) -> Option<Verdict> {
        self.golden?;
        if !self.pending && self.step == 0 && !reached(now_ms, self.next_at) {
            return None;
        }
        let (c, clen, rlen) = STEPS[self.step as usize];
        if !self.pending {
            match io(&c[..clen], &mut []) {
                Ok(true) => {
                    self.pending = true;
                    self.tries = 0;
                }
                Ok(false) => {
                    self.tries += 1;
                    if self.tries > REPLY_TRIES {
                        return self.unanswered(now_ms);
                    }
                }
                Err(()) => return self.unanswered(now_ms),
            }
            return None;
        }
        let mut out = [0u8; 13];
        match io(&[], &mut out[..rlen]) {
            Ok(true) => {}
            Ok(false) => {
                self.tries += 1;
                if self.tries > REPLY_TRIES {
                    return self.unanswered(now_ms);
                }
                return None;
            }
            Err(()) => return self.unanswered(now_ms),
        }
        self.pending = false;
        self.tries = 0;
        match self.step {
            0 => self.state = out[0] & 0x0F,
            1 => self.read.modem.copy_from_slice(&out[..13]),
            2 => self.read.pa.copy_from_slice(&out[..2]),
            3 => self.read.freq.copy_from_slice(&out[..4]),
            _ => self.read.band = out[0],
        }
        self.step += 1;
        if (self.step as usize) < STEPS.len() {
            return None;
        }
        let golden = self.golden?;
        self.fault.state = self.state;
        self.fault.diff = golden.diff(&self.read);
        Some(self.finish(now_ms))
    }
    fn unanswered(&mut self, now_ms: u32) -> Option<Verdict> {
        let state = self.state;
        self.restart_round();
        self.fault.state = state;
        self.fault.no_answer = true;
        Some(self.finish(now_ms))
    }
    fn finish(&mut self, now_ms: u32) -> Verdict {
        let f = self.fault;
        self.restart_round();
        self.stats.rounds = self.stats.rounds.wrapping_add(1);
        let bad = f.no_answer || f.stalled || f.diff != 0 || f.state != self.expect_state;
        if !bad {
            self.bad = 0;
            self.streak = 0;
            self.next_at = now_ms.wrapping_add(PERIOD_MS);
            return Verdict::Healthy;
        }
        self.stats.bad_rounds = self.stats.bad_rounds.wrapping_add(1);
        self.stats.last_fault = f;
        self.bad = self.bad.saturating_add(1);
        self.next_at = now_ms.wrapping_add(CONFIRM_MS);
        if self.bad < BAD_ROUNDS {
            return Verdict::Suspect(f);
        }
        if self.streak > 0 {
            let hold = (1000u32 << (self.streak - 1).min(5)).min(MAX_BACKOFF_MS);
            let until = self.recovered_at.wrapping_add(hold);
            if !reached(now_ms, until) {
                // the next round when the hold-off ends, not every CONFIRM_MS until then
                self.next_at = until;
                return Verdict::Suspect(f);
            }
        }
        Verdict::Recover(f)
    }
    /// The caller re-applied the configuration (whatever the outcome): counted, the next
    /// recovery held off if no good round comes first.  [`Self::arm`] follows on success.
    pub fn recovered(&mut self, now_ms: u32) {
        self.stats.recoveries = self.stats.recoveries.wrapping_add(1);
        self.streak = self.streak.saturating_add(1);
        self.recovered_at = now_ms;
        self.bad = 0;
        self.restart_round();
        self.next_at = now_ms.wrapping_add(PERIOD_MS);
    }
    /// The chip was put in `state` on purpose (the operator's RF switch: [`rf_switch_command`]):
    /// from now on that state is the healthy one, so an intentional off (`State::Ready`) is never
    /// a fault to recover.  The round in progress starts over (what it read was the chip before
    /// the change) and the bad-round count is cleared; the next round comes a [`PERIOD_MS`] from
    /// `now_ms`.  Nothing when not armed.
    pub fn hold(&mut self, state: crate::State, now_ms: u32) {
        if self.golden.is_none() {
            return;
        }
        self.expect_state = state as u8;
        self.bad = 0;
        self.restart_round();
        self.next_at = now_ms.wrapping_add(PERIOD_MS);
    }
    /// The device state a round expects (`State as u8`).
    pub fn expected_state(&self) -> u8 {
        self.expect_state
    }
}

/// The command that switches a direct-mode transmitter's carrier on (`START_TX`, the stream's
/// pins already set up) or off (`CHANGE_STATE` to `READY`: synthesizer and PA off, no carrier,
/// the configuration kept), and its length; the state the chip then holds.  For the operator's
/// RF switch, sent without waiting ([`Watch::hold`] follows).
pub fn rf_switch_command(on: bool) -> ([u8; 7], usize, crate::State) {
    if on {
        ([crate::cmd::START_TX, 0, 0, 0, 0, 0, 0], 7, crate::State::Tx)
    } else {
        ([crate::cmd::CHANGE_STATE, crate::State::Ready as u8, 0, 0, 0, 0, 0], 2, crate::State::Ready)
    }
}

/// One step of a [`Reapply`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Drive SDN (true: shut down).
    Sdn(bool),
    /// Let this long pass before the next step.
    WaitMs(u32),
    /// Send this command (after CTS; the caller retries while the chip is busy).
    Send([u8; 17], usize),
}

/// The whole configuration put back without waiting on the chip, one step per call, for a
/// transmitter whose stream must keep running around it (the rack's encoder and pump step on
/// while the radio is down): SDN pulsed as `Si446x::reset`, the ROM patch and the WDS table as
/// `load_table_with`, then -- instead of the setup's nominal values -- what the chip held when
/// its stream started ([`Snapshot`], with every symbol rate trim and PA change since), the setup's
/// TX filter, ramp delay and RF switch as `Si446x::apply` writes them, the direct-mode pins as
/// `configure_direct_tx`, and `START_TX` as `start_direct_tx`.  The chip ends with the same
/// property values it had before the fault.  A transmitter the operator switched off
/// ([`Self::set_transmit`] `false`) ends in `READY` instead of `START_TX`: a recovery never
/// puts a carrier on air that the RF switch holds off.
#[derive(Clone, Copy, Debug)]
pub struct Reapply {
    setup: crate::Setup,
    golden: Snapshot,
    xo_hz: u32,
    data_gpio: u8,
    clk_gpio: u8,
    phase: u8,
    off: usize,
    k: u8,
    /// The last step is `START_TX` (else `CHANGE_STATE` to `READY`).
    tx: bool,
}

/// A table record that does not parse (or a crystal other than the driver's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadTable;

fn send(b: &[u8]) -> Step {
    let mut c = [0u8; 17];
    c[..b.len()].copy_from_slice(b);
    Step::Send(c, b.len())
}
fn prop(p: u16, v: &[u8]) -> Step {
    let mut c = [0u8; 17];
    c[0] = crate::cmd::SET_PROPERTY;
    c[1] = (p >> 8) as u8;
    c[2] = v.len() as u8;
    c[3] = p as u8;
    c[4..4 + v.len()].copy_from_slice(v);
    Step::Send(c, 4 + v.len())
}

impl Reapply {
    pub fn new(setup: crate::Setup, golden: Snapshot, xo_hz: u32, data_gpio: u8, clk_gpio: u8) -> Self {
        Reapply { setup, golden, xo_hz, data_gpio, clk_gpio, phase: 0, off: 0, k: 0, tx: true }
    }
    /// Whether the re-apply ends transmitting (`START_TX`) or holding `READY` (the RF switch
    /// off).  May change while it runs: the last step is decided when it comes.
    pub fn set_transmit(&mut self, on: bool) {
        self.tx = on;
    }
    pub fn transmits(&self) -> bool {
        self.tx
    }
    pub fn golden(&self) -> &Snapshot {
        &self.golden
    }
    /// The step due now; `None` when the chip is set up and transmitting.
    pub fn current(&self) -> Result<Option<Step>, BadTable> {
        Ok(Some(match self.phase {
            0 => Step::Sdn(true),
            1 | 3 => Step::WaitMs(10),
            2 => Step::Sdn(false),
            4 | 5 => {
                let t = if self.phase == 4 { self.setup.patch.map_or(&[0u8][..], |p| p.cmds) } else { self.setup.table };
                let len = *t.get(self.off).ok_or(BadTable)? as usize;
                if len == 0 {
                    return Ok(Some(Step::WaitMs(0)));
                }
                let rec = t.get(self.off + 1..self.off + 1 + len).ok_or(BadTable)?;
                if rec.len() > 17 {
                    return Err(BadTable);
                }
                if rec[0] == crate::cmd::POWER_UP {
                    if rec.len() != 7 || u32::from_be_bytes([rec[3], rec[4], rec[5], rec[6]]) != self.xo_hz {
                        return Err(BadTable);
                    }
                    let mut pu = [0u8; 7];
                    pu.copy_from_slice(rec);
                    pu[1] = if self.setup.patch.is_some() { pu[1] | 0x80 } else { pu[1] & 0x7F };
                    send(&pu)
                } else {
                    send(rec)
                }
            }
            6 => {
                let g = &self.golden;
                let s = &self.setup;
                match self.k {
                    0 => {
                        let agc = crate::AGC_CONTROL_OVERRIDE.load(core::sync::atomic::Ordering::Relaxed);
                        if agc & 0x100 == 0 {
                            return Ok(Some(Step::WaitMs(0)));
                        }
                        prop(crate::prop::MODEM_AGC_CONTROL, &[agc as u8])
                    }
                    1 => prop(crate::prop::MODEM_CLKGEN_BAND, &[g.band]),
                    2 => prop(crate::prop::FREQ_CONTROL_INTE, &g.freq),
                    3 => prop(crate::prop::MODEM_MOD_TYPE, &g.modem[..12]),
                    4 => prop(crate::prop::MODEM_MOD_TYPE + 12, &g.modem[12..]),
                    5 => match s.tx_bt {
                        Some(bt) => prop(crate::prop::MODEM_TX_FILTER_COEFF_8, &bt.coefficients().0),
                        None => Step::WaitMs(0),
                    },
                    6 => prop(crate::prop::PA_MODE, &g.pa),
                    7 => prop(crate::prop::MODEM_TX_RAMP_DELAY, &[0x01]),
                    8 => match s.rf_switch {
                        Some(sw) if sw.tx <= 3 && sw.rx <= 3 && sw.tx != sw.rx => {
                            let mut c = [crate::cmd::GPIO_PIN_CFG, 0, 0, 0, 0, 0, 0, 0];
                            c[1 + sw.tx as usize] = crate::gpio::TX_STATE;
                            c[1 + sw.rx as usize] = crate::gpio::RX_STATE;
                            send(&c)
                        }
                        _ => Step::WaitMs(0),
                    },
                    9 => {
                        let mut c = [crate::cmd::GPIO_PIN_CFG, 0, 0, 0, 0, 0, 0, 0];
                        c[1 + (self.data_gpio & 3) as usize] = crate::gpio::TX_DATA;
                        c[1 + (self.clk_gpio & 3) as usize] = crate::gpio::TX_DATA_CLK;
                        send(&c)
                    }
                    _ => {
                        let (c, n, _) = rf_switch_command(self.tx);
                        send(&c[..n])
                    }
                }
            }
            _ => return Ok(None),
        }))
    }
    /// The current step is done.
    pub fn advance(&mut self) {
        match self.phase {
            0..=3 => self.phase += 1,
            4 | 5 => {
                let t = if self.phase == 4 { self.setup.patch.map_or(&[0u8][..], |p| p.cmds) } else { self.setup.table };
                let len = t.get(self.off).copied().unwrap_or(0) as usize;
                if len == 0 {
                    self.phase += 1;
                    self.off = 0;
                } else {
                    self.off += 1 + len;
                }
            }
            6 => {
                self.k += 1;
                if self.k > 10 {
                    self.phase = 7;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// A chip model for the two-step reads: a state and the property bytes; `busy` makes the
    /// next CTS checks fail.
    struct Chip {
        state: u8,
        snap: Snapshot,
        last: Vec<u8>,
        busy: u32,
        sent: u32,
    }
    impl Chip {
        fn io(&mut self, c: &[u8], out: &mut [u8]) -> Result<bool, ()> {
            if self.busy > 0 {
                self.busy -= 1;
                return Ok(false);
            }
            if !c.is_empty() {
                self.last = c.to_vec();
                self.sent += 1;
                return Ok(true);
            }
            let s = &self.snap;
            let v: Vec<u8> = match self.last.as_slice() {
                [0x33] => std::vec![self.state, 0],
                [0x12, 0x20, 13, 0x00] => s.modem.to_vec(),
                [0x12, 0x22, 2, 0x00] => s.pa.to_vec(),
                [0x12, 0x40, 4, 0x00] => s.freq.to_vec(),
                [0x12, 0x20, 1, 0x51] => std::vec![s.band],
                other => panic!("unexpected {other:?}"),
            };
            out.copy_from_slice(&v[..out.len()]);
            Ok(true)
        }
    }
    fn golden() -> Snapshot {
        Snapshot { modem: [0x0B; 13], pa: [0x08, 0x20], freq: [0x3E, 0x08, 0x00, 0x00], band: 0x0A }
    }
    fn chip() -> Chip {
        Chip { state: 7, snap: golden(), last: Vec::new(), busy: 0, sent: 0 }
    }
    /// Calls until a round ends (or `max` calls).
    fn round(w: &mut Watch, c: &mut Chip, now: u32, max: u32) -> Option<Verdict> {
        for _ in 0..max {
            if let Some(v) = w.poll(now, &mut |a, b| c.io(a, b)) {
                return Some(v);
            }
        }
        None
    }

    #[test]
    fn nothing_before_the_period_then_a_clean_round() {
        let mut w = Watch::new();
        let mut c = chip();
        assert_eq!(round(&mut w, &mut c, 0, 20), None, "unarmed: no reads");
        w.arm(golden(), crate::State::Tx, 0);
        assert_eq!(round(&mut w, &mut c, 999, 20), None);
        assert_eq!(c.sent, 0);
        assert_eq!(round(&mut w, &mut c, 1000, 20), Some(Verdict::Healthy));
        assert_eq!(c.sent, 5);
        // one transaction a call: 5 commands + 5 replies
        assert_eq!(round(&mut w, &mut c, 1001, 20), None, "next round a period later");
    }

    #[test]
    fn one_bad_round_is_only_suspect_three_recover() {
        let mut w = Watch::new();
        let mut c = chip();
        w.arm(golden(), crate::State::Tx, 0);
        c.snap.freq[3] ^= 1;
        let v = round(&mut w, &mut c, 1000, 20).unwrap();
        assert!(matches!(v, Verdict::Suspect(f) if f.diff == 0b100));
        // the confirmation comes CONFIRM_MS later, not a period
        assert_eq!(round(&mut w, &mut c, 1004, 20), None);
        assert!(matches!(round(&mut w, &mut c, 1005, 20), Some(Verdict::Suspect(_))));
        assert!(matches!(round(&mut w, &mut c, 1010, 20), Some(Verdict::Recover(f)) if f.diff == 0b100));
    }

    #[test]
    fn a_good_round_between_clears_the_count() {
        let mut w = Watch::new();
        let mut c = chip();
        w.arm(golden(), crate::State::Rx, 0);
        c.state = 8;
        c.snap.pa[1] = 0x7F;
        assert!(matches!(round(&mut w, &mut c, 1000, 20), Some(Verdict::Suspect(_))));
        assert!(matches!(round(&mut w, &mut c, 1005, 20), Some(Verdict::Suspect(_))));
        c.snap.pa[1] = 0x20;
        assert_eq!(round(&mut w, &mut c, 1010, 20), Some(Verdict::Healthy));
        c.snap.pa[1] = 0x7F;
        assert!(matches!(round(&mut w, &mut c, 2010, 20), Some(Verdict::Suspect(_))));
    }

    #[test]
    fn wrong_state_and_silence_are_bad() {
        let mut w = Watch::new();
        let mut c = chip();
        w.arm(golden(), crate::State::Tx, 0);
        c.state = 3; // READY: the transmitter stopped
        assert!(matches!(round(&mut w, &mut c, 1000, 20), Some(Verdict::Suspect(f)) if f.state == 3 && f.diff == 0));
        c.state = 7;
        c.busy = 1000; // no CTS at all
        assert!(matches!(round(&mut w, &mut c, 1005, 200), Some(Verdict::Suspect(f)) if f.no_answer));
    }

    #[test]
    fn a_trim_moves_the_golden_copy() {
        let mut w = Watch::new();
        let mut c = chip();
        w.arm(golden(), crate::State::Tx, 0);
        let rate = 0x4B_8E_70;
        w.golden_mut().unwrap().set_data_rate(rate);
        c.snap.set_data_rate(rate);
        assert_eq!(round(&mut w, &mut c, 1000, 20), Some(Verdict::Healthy));
    }

    #[test]
    fn cancel_restarts_the_round_and_busy_guards_the_buffer() {
        let mut w = Watch::new();
        let mut c = chip();
        w.arm(golden(), crate::State::Tx, 0);
        assert_eq!(w.poll(1000, &mut |a, b| c.io(a, b)), None);
        assert!(w.busy(), "a request is out");
        w.cancel();
        assert!(!w.busy());
        assert_eq!(w.stats().cancelled, 1);
        // the round starts over at once (step 0, already due)
        assert_eq!(round(&mut w, &mut c, 1000, 20), Some(Verdict::Healthy));
    }

    #[test]
    fn recoveries_back_off_without_a_good_round() {
        let mut w = Watch::new();
        let mut c = chip();
        w.arm(golden(), crate::State::Tx, 0);
        c.snap.band = 0;
        // the chip stays wrong: every recovery fails to fix it
        let mut at = Vec::new();
        for t in 0..20_000u32 {
            if let Some(Verdict::Recover(_)) = round(&mut w, &mut c, t, 20) {
                at.push(t);
                w.recovered(t);
                w.arm(golden(), crate::State::Tx, t);
            }
        }
        assert!(at.len() >= 4, "{at:?}");
        let gaps: Vec<u32> = at.windows(2).map(|p| p[1] - p[0]).collect();
        // a period plus the hold-off: 1, 2, 4 s ..
        assert!(gaps[0] >= 1000 && gaps[0] < 1100, "{gaps:?}");
        assert!(gaps[1] >= 2000 && gaps[1] < 2100, "{gaps:?}");
        assert!(gaps[2] >= 4000 && gaps[2] < 4100, "{gaps:?}");
        // and while held off it does not read every few ms
        assert!(c.sent < 5 * 20 * at.len() as u32, "{} commands", c.sent);
    }

    #[test]
    fn a_stall_counts_as_a_bad_round() {
        let mut w = Watch::new();
        assert_eq!(w.stalled(0), None, "unarmed");
        w.arm(golden(), crate::State::Tx, 0);
        assert!(matches!(w.stalled(10), Some(Verdict::Suspect(f)) if f.stalled));
        assert!(matches!(w.stalled(30), Some(Verdict::Suspect(_))));
        assert!(matches!(w.stalled(50), Some(Verdict::Recover(f)) if f.stalled));
    }

    #[test]
    fn an_intentional_rf_off_is_held_never_recovered() {
        let mut w = Watch::new();
        let mut c = chip();
        w.arm(golden(), crate::State::Tx, 0);
        assert_eq!(round(&mut w, &mut c, 1000, 20), Some(Verdict::Healthy));
        // the RF switch off: READY sent, the watch told
        let (cmd, n, st) = rf_switch_command(false);
        assert_eq!(&cmd[..n], &[crate::cmd::CHANGE_STATE, 3]);
        assert_eq!(st, crate::State::Ready);
        c.state = 3;
        w.hold(st, 1500);
        assert_eq!(w.expected_state(), 3);
        // a minute off: every round reads READY with the configuration intact, every one healthy
        for t in 1500..61_500u32 {
            match round(&mut w, &mut c, t, 20) {
                None | Some(Verdict::Healthy) => {}
                Some(v) => panic!("{v:?} at {t} ms while the RF switch holds the carrier off"),
            }
        }
        assert_eq!(w.stats().bad_rounds, 0);
        assert_eq!(w.stats().recoveries, 0);
        assert!(w.stats().rounds >= 60, "the read-back keeps checking while off: {:?}", w.stats());
        // back on: START_TX, the watch expects TX again
        let (cmd, n, st) = rf_switch_command(true);
        assert_eq!(&cmd[..n], &[crate::cmd::START_TX, 0, 0, 0, 0, 0, 0]);
        c.state = 7;
        w.hold(st, 61_500);
        assert_eq!(round(&mut w, &mut c, 62_500, 20), Some(Verdict::Healthy));
    }

    #[test]
    fn without_the_hold_a_silent_transmitter_is_recovered() {
        // what the hold prevents: a watch still expecting TX confirms READY as a fault
        let mut w = Watch::new();
        let mut c = chip();
        w.arm(golden(), crate::State::Tx, 0);
        c.state = 3;
        let mut v = Vec::new();
        for t in [1000u32, 1005, 1010] {
            v.push(round(&mut w, &mut c, t, 20).unwrap());
        }
        assert!(matches!(v[2], Verdict::Recover(f) if f.state == 3));
    }

    #[test]
    fn the_hold_clears_a_count_read_before_the_switch() {
        let mut w = Watch::new();
        let mut c = chip();
        w.arm(golden(), crate::State::Tx, 0);
        // a round that read READY just as the switch went off, before the hold
        c.state = 3;
        assert!(matches!(round(&mut w, &mut c, 1000, 20), Some(Verdict::Suspect(_))));
        assert!(matches!(round(&mut w, &mut c, 1005, 20), Some(Verdict::Suspect(_))));
        // a round in flight when the hold comes starts over
        assert_eq!(w.poll(1010, &mut |a, b| c.io(a, b)), None);
        w.hold(crate::State::Ready, 1010);
        assert!(!w.busy());
        assert_eq!(round(&mut w, &mut c, 1015, 20), None, "next round a period later");
        assert_eq!(round(&mut w, &mut c, 2010, 20), Some(Verdict::Healthy));
        // and a real fault while off is still found (here the band lost), confirmed as usual
        c.snap.band = 0;
        assert!(matches!(round(&mut w, &mut c, 3010, 20), Some(Verdict::Suspect(f)) if f.diff == 0b1000 && f.state == 3));
    }

    #[test]
    fn hold_does_nothing_unarmed() {
        let mut w = Watch::new();
        w.hold(crate::State::Ready, 0);
        assert!(!w.armed());
        let mut c = chip();
        assert_eq!(round(&mut w, &mut c, 5000, 20), None);
    }

    fn reapply_commands(r: &mut Reapply) -> Vec<Vec<u8>> {
        let mut sent = Vec::new();
        for _ in 0..1000 {
            match r.current().unwrap() {
                None => break,
                Some(Step::Send(c, n)) => sent.push(c[..n].to_vec()),
                Some(_) => {}
            }
            r.advance();
        }
        sent
    }

    #[test]
    fn a_recovery_while_rf_is_off_ends_ready_and_never_starts_tx() {
        let mut r = Reapply::new(crate::Setup::DUAL_470_GAPLESS, golden(), 30_000_000, 0, 1);
        r.set_transmit(false);
        assert!(!r.transmits());
        let sent = reapply_commands(&mut r);
        assert!(sent.iter().all(|c| c[0] != crate::cmd::START_TX), "no START_TX while the RF switch is off");
        assert_eq!(sent.last().unwrap(), &std::vec![crate::cmd::CHANGE_STATE, 3]);
        // the frequency put back is the snapshot's (never retuned by a recovery)
        assert!(sent.iter().any(|c| c[..4] == [0x11, 0x40, 4, 0x00] && c[4..] == golden().freq));
    }

    #[test]
    fn the_switch_may_turn_while_a_recovery_runs() {
        // off when the recovery started, on before its last step: it ends transmitting
        let mut r = Reapply::new(crate::Setup::DUAL_470_GAPLESS, golden(), 30_000_000, 0, 1);
        r.set_transmit(false);
        for _ in 0..20 {
            r.advance();
        }
        r.set_transmit(true);
        let sent = reapply_commands(&mut r);
        assert_eq!(sent.last().unwrap(), &std::vec![0x31, 0, 0, 0, 0, 0, 0]);
        assert_eq!(sent.iter().filter(|c| c[0] == crate::cmd::START_TX).count(), 1);
        // and on, then off before the end: READY, no START_TX
        let mut r = Reapply::new(crate::Setup::DUAL_470_GAPLESS, golden(), 30_000_000, 0, 1);
        for _ in 0..20 {
            r.advance();
        }
        r.set_transmit(false);
        let sent = reapply_commands(&mut r);
        assert!(sent.iter().all(|c| c[0] != crate::cmd::START_TX));
    }

    #[test]
    fn reapply_puts_back_the_snapshot_not_the_setup() {
        let setup = crate::Setup::DUAL_470_GAPLESS;
        let mut g = golden();
        g.modem[0] = 0x0B; // the direct-mode source
        g.set_data_rate(495_000 * 10 + 37); // a symbol rate trim of +37 counts
        g.pa = [0x08, 0x33];
        let mut r = Reapply::new(setup, g, 30_000_000, 0, 1);
        let mut sent: Vec<Vec<u8>> = Vec::new();
        let mut steps = Vec::new();
        for _ in 0..1000 {
            match r.current().unwrap() {
                None => break,
                Some(Step::Send(c, n)) => sent.push(c[..n].to_vec()),
                Some(s) => steps.push(s),
            }
            r.advance();
        }
        assert_eq!(&steps[..4], &[Step::Sdn(true), Step::WaitMs(10), Step::Sdn(false), Step::WaitMs(10)]);
        // POWER_UP with the patched boot bit, the table's records in order
        let pu = sent.iter().position(|c| c[0] == crate::cmd::POWER_UP).unwrap();
        assert_eq!(sent[pu][1] & 0x80, 0x80);
        let modem = sent.iter().rev().find(|c| c[..4] == [0x11, 0x20, 12, 0x00]).unwrap();
        assert_eq!(&modem[4..], &g.modem[..12], "the trimmed data rate, not the nominal");
        assert!(sent.iter().any(|c| c[..] == [0x11, 0x22, 2, 0x00, 0x08, 0x33]));
        assert!(sent.iter().any(|c| c[..4] == [0x11, 0x40, 4, 0x00] && c[4..] == g.freq));
        assert!(sent.iter().any(|c| c[..] == [0x11, 0x20, 1, 0x18, 0x01]), "ramp delay");
        // after the table: none of the table's own modem writes come after the snapshot's
        let snap_at = sent.iter().position(|c| c[..4] == [0x11, 0x20, 12, 0x00] && c[4..] == g.modem[..12]).unwrap();
        assert_eq!(sent[snap_at + 1], std::vec![0x11, 0x20, 1, 0x0C, g.modem[12]]);
        assert!(sent[snap_at + 2..].iter().all(|c| !(c[0] == 0x11 && c[1] == 0x20 && c[3] <= 0x0C)));
        assert_eq!(sent[sent.len() - 2], std::vec![0x13, 19, 16, 0, 0, 0, 0, 0], "TX_DATA on 0, TX_DATA_CLK on 1");
        assert_eq!(sent.last().unwrap(), &std::vec![0x31, 0, 0, 0, 0, 0, 0]);
    }
}
