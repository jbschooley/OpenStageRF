#[path = "../../../common/rack_control_wire.rs"]
mod wire;
use osrf_mix_layout::{Layout, Mix, Width as MixWidth};
use osrf_panel::rack::{Radio, View, Width};
#[test]
fn observed_state_roundtrip_and_invalid_version_rejected() {
    let mut view = View::empty();
    view.mixes.push(Width::Stereo).unwrap();
    view.mix_ids[0] = 1;
    view.routes[0] = (0, 1);
    view.master_supported = true;
    view.name_supported = true;
    let mut name = Default::default();
    let _ = core::fmt::write(&mut name, format_args!("ADC"));
    view.slots
        .push(osrf_panel::rack::Slot {
            name,
            first: 0,
            channels: 2,
            lock: Some(true),
        })
        .unwrap();
    let mut radio = Radio::new(0, 1, 471552);
    radio.min_khz = 470650;
    radio.max_khz = 607350;
    radio.step_khz = 25;
    view.radios.push(radio).unwrap();
    let mut entries = osrf_mix_layout::Entries::new();
    entries
        .push(Mix {
            id: 0,
            width: MixWidth::Stereo,
            active: true,
        })
        .unwrap();
    let state = wire::State {
        view,
        khz: 471552,
        layout: osrf_app_audio_link::layout::Snapshot {
            revision: 7,
            layout: Layout { mode: 0, entries },
        },
        definitions: [None; 16],
        result: None,
        meters: [0; 32],
        replies: heapless::Vec::new(),
        pick: None,
        mix_peaks: None,
        rf: wire::RfState::ON,
    };
    let mut bytes = wire::encode_state(&state).unwrap();
    let read = wire::decode_state(&bytes[..wire::STATE_BYTES]).unwrap();
    assert_eq!(read.khz, state.khz);
    assert_eq!(read.layout, state.layout);
    assert_eq!(read.view, state.view);
    bytes[0] ^= 1;
    assert!(wire::decode_state(&bytes[..wire::STATE_BYTES]).is_none());
    assert!(wire::decode_state(&bytes[..wire::STATE_BYTES - 1]).is_none());
}
#[test]
fn commands_keep_exact_operator_values_and_reject_bad_lengths() {
    use osrf_app_audio_link::RackCommand;
    let (b, n) = wire::encode_command(&RackCommand::MixSettings {
        mix: 2,
        left: 0,
        right: 1,
        gain: -120,
        mute: true,
    });
    assert!(matches!(
        wire::decode_command(&b[..n]),
        Some(RackCommand::MixSettings {
            mix: 2,
            left: 0,
            right: 1,
            gain: -120,
            mute: true
        })
    ));
    assert!(wire::decode_command(&b[..n - 1]).is_none());
    let (b, n) = wire::encode_command(&RackCommand::Retune { khz: 471552 });
    assert!(matches!(
        wire::decode_command(&b[..n]),
        Some(RackCommand::Retune { khz: 471552 })
    ));
}

#[test]
fn layout_request_roundtrip_and_corruption_rejected() {
    let mut entries = osrf_mix_layout::Entries::new();
    entries
        .push(Mix {
            id: 7,
            width: MixWidth::Mono,
            active: true,
        })
        .unwrap();
    let request = osrf_mix_layout::Request {
        radio: 0,
        revision: 42,
        layout: Layout { mode: 0, entries },
        confirm_deactivation: true,
        definitions: Default::default(),
    };
    let (mut bytes, n) = wire::encode_layout(request.clone()).unwrap();
    assert_eq!(wire::decode_layout(&bytes[..n]), Some(request));
    assert!(wire::decode_layout(&bytes[..n - 1]).is_none());
    bytes[n - 3] ^= 1;
    assert!(wire::decode_layout(&bytes[..n]).is_none());
}
