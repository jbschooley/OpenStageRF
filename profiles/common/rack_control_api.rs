// SPDX-License-Identifier: AGPL-3.0-or-later
//! The control API's side of the paired M7/M4 wire (`docs/control/VISIONCB_HTTP_API.md`): the
//! M7's state packet as an API snapshot (`osrf_control::rack_sync`), and an API request as the
//! command or layout request the panel host already sends, so both enter the M7 through the
//! same queues and the same checks.  Needs `wire` (`rack_control_wire.rs`) beside it.
//! Host-tested (`profiles/rt1176_audio_app/ipc/tests/control_api_fanout.rs`); not run on the
//! rack: no image builds it by default.
// shared by the M7, the M4 and host tests; each uses part of it
#![allow(dead_code)]
use super::wire;
use osrf_app_audio_link::RackCommand;
use osrf_control::rack_sync::{InputSlot, MixDef, RackRequest, Snapshot};

/// What the M7 published, as the API reads it.  `radio` is the API carrier the rack's one
/// radio is (0 on the VisionCB bench rack).
pub fn snapshot(state: &wire::State, radio: u8) -> Snapshot {
    let mut slots = heapless::Vec::new();
    for s in state.view.slots.iter() {
        let _ = slots.push(InputSlot {
            name: osrf_control::short(s.name.as_str()),
            first: s.first,
            channels: s.channels,
            lock: s.lock,
        });
    }
    Snapshot {
        radio,
        khz: state.khz,
        mode: state.layout.layout.mode,
        revision: state.layout.revision,
        entries: state.layout.layout.entries.clone(),
        definitions: core::array::from_fn(|i| {
            state.definitions.get(i).copied().flatten().map(|d| MixDef {
                name: d.name,
                left: d.settings.left,
                right: d.settings.right,
                gain: d.settings.gain,
                mute: d.settings.mute,
            })
        }),
        slots,
        layout_result: state.result,
        pick: state.pick,
        // the rack's one radio is the M7's radio 0
        rf_on: state.rf.radios[0],
        system_rf_on: state.rf.system,
    }
}

/// An API request in the form the panel host sends it.
#[derive(Clone, Debug, PartialEq)]
pub enum Forward {
    /// Into `RackLink::commands` (or, for names and retunes, through `control_line`'s checks,
    /// as `decide_request` does).
    Command(RackCommand),
    /// Into `RackLink::layouts.queue` (the mirror's revision and busy checks).
    Layout(osrf_mix_layout::Request),
    /// A channel pick: to the M7 as a tune ([`wire::Tune`]), checked against its table there.
    Tune(wire::Tune),
    /// The RF switch ([`wire::Rf`]): not held back by a pending layout change.
    Rf(wire::Rf),
}

pub fn forward(r: &RackRequest) -> Forward {
    match r {
        RackRequest::MixSettings {
            position,
            left,
            right,
            gain,
            mute,
        } => Forward::Command(RackCommand::MixSettings {
            mix: *position,
            left: *left,
            right: *right,
            gain: *gain,
            mute: *mute,
        }),
        RackRequest::MixName { id, name } => Forward::Command(RackCommand::MixName {
            id: *id,
            name: *name,
        }),
        RackRequest::Retune { khz, pick: Some(w), .. } => Forward::Tune(wire::Tune { khz: *khz, pick: Some(*w) }),
        RackRequest::Retune { khz, pick: None, .. } => Forward::Command(RackCommand::Retune { khz: *khz }),
        RackRequest::Layout(q) => Forward::Layout(q.request()),
        // the M7's radio 0 is the rack's one radio
        RackRequest::Rf { radio, on } => Forward::Rf(wire::Rf { target: radio.map_or(wire::RF_SYSTEM, |_| 0), on: *on }),
    }
}

/// The M7's answer code ([`wire::refusal`]) as the API's error for request `r`; `None` for
/// [`wire::refusal::ACCEPTED`].
pub fn refusal_error(code: u8, r: &RackRequest) -> Option<osrf_control::apply::Error> {
    use osrf_control::apply::{Code, Error};
    use osrf_control::tree::{Field, Leaf, Node};
    use wire::refusal::*;
    if code == ACCEPTED {
        return None;
    }
    let (message, _) = text(code);
    let c = match code {
        LAYOUT_BUSY | QUEUE_FULL => Code::Busy,
        NOT_ON_AIR => Code::Conflict,
        FREQUENCY_RANGE | NAME_EMPTY | NAME_TOO_LONG | NAME_BAD_CHAR | GAIN_RANGE | NO_SUCH_INPUT | NET_INVALID | NOT_A_CHANNEL | NO_SUCH_RADIO => Code::Range,
        _ => Code::NotApplied,
    };
    let leaf = match r {
        RackRequest::MixName { id, .. } => Some(Leaf { node: Node::Mix(*id), field: Field::Name }),
        RackRequest::Retune { radio, pick: None, .. } => Some(Leaf { node: Node::Carrier(*radio), field: Field::FreqKhz }),
        RackRequest::Retune { radio, pick: Some(_), .. } => Some(Leaf { node: Node::Carrier(*radio), field: Field::Channel }),
        RackRequest::Rf { radio: Some(r), .. } => Some(Leaf { node: Node::Carrier(*r), field: Field::RfOn }),
        RackRequest::Rf { radio: None, .. } => Some(Leaf { node: Node::System, field: Field::RfOn }),
        _ => None,
    };
    Some(Error::new(c, leaf, message))
}

/// What a sequenced request carried, for its answer.
#[derive(Clone, Debug, PartialEq)]
pub enum Sent {
    Request(RackRequest),
    Net(wire::NetSetting),
    /// A preset kept (`true`) or deleted in this slot.
    Preset(u8, bool),
    /// The system settings record to keep.
    System([u8; wire::SYSTEM_BYTES]),
}

/// Sequenced requests sent to the M7 and not answered yet (wire v2).
pub struct Outstanding {
    next: u16,
    sent: heapless::Vec<(u16, Sent, u64), 16>,
}

impl Default for Outstanding {
    fn default() -> Self {
        Self::new()
    }
}

impl Outstanding {
    /// How long an answer is waited for (the longest request deadline, a retune's 6 s, plus
    /// margin); a request then counts as answered by its own deadline.
    pub const FORGET_MS: u64 = 8_000;

    pub const fn new() -> Self {
        Outstanding { next: 1, sent: heapless::Vec::new() }
    }

    /// The packet for `s`, numbered and remembered.  `None` when [`Outstanding`] is full (the
    /// caller retries on a later pass).
    pub fn packet(&mut self, s: Sent, now_ms: u64) -> Option<([u8; wire::BYTES], usize)> {
        self.sent.retain(|(_, _, t)| now_ms.saturating_sub(*t) < Self::FORGET_MS);
        if self.sent.is_full() {
            return None;
        }
        let seq = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        let body = match &s {
            Sent::Request(r) => match forward(r) {
                Forward::Command(c) => wire::Sequenced::Command(c),
                Forward::Tune(t) => wire::Sequenced::Tune(t),
                Forward::Rf(r) => wire::Sequenced::Rf(r),
                Forward::Layout(_) => return None,
            },
            Sent::Net(n) => wire::Sequenced::Net(*n),
            Sent::System(r) => wire::Sequenced::System(*r),
            Sent::Preset(..) => return None,
        };
        let _ = self.sent.push((seq, s, now_ms));
        Some(wire::encode_sequenced(seq, &body))
    }

    /// The packet that keeps `record` as preset `slot` (`None`: deletes it), numbered and
    /// remembered as [`Sent::Preset`].  `None` when full, or for a record too long.
    pub fn preset_packet(&mut self, slot: u8, record: Option<&[u8]>, now_ms: u64) -> Option<([u8; wire::BYTES], usize)> {
        self.sent.retain(|(_, _, t)| now_ms.saturating_sub(*t) < Self::FORGET_MS);
        if self.sent.is_full() || record.is_some_and(|r| r.len() > wire::PRESET_BYTES) {
            return None;
        }
        let mut op = wire::PresetOp { slot, len: 0, record: [0; wire::PRESET_BYTES] };
        if let Some(r) = record {
            op.len = r.len() as u16;
            op.record[..r.len()].copy_from_slice(r);
        }
        let seq = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        let _ = self.sent.push((seq, Sent::Preset(slot, record.is_some()), now_ms));
        Some(wire::encode_sequenced(seq, &wire::Sequenced::Preset(op)))
    }

    /// The answers in a state packet: each one to a request still remembered, once.
    pub fn answers(&mut self, replies: &[wire::Reply], out: &mut dyn FnMut(Sent, u8)) {
        for r in replies {
            if let Some(k) = self.sent.iter().position(|(s, _, _)| *s == r.seq) {
                let (_, sent, _) = self.sent.swap_remove(k);
                out(sent, r.code);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.sent.len()
    }
}
