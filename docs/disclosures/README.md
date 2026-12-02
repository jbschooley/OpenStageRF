# Technical disclosures

Descriptions of methods and interfaces used in OpenStageRF IEM, written so the techniques are on
the public record. They describe methods and interfaces only (no schematics, part values or
layouts), and were checked against the code when written; methods the project does not use appear
at most as "alternatives not used". A `_v2` file is a later version of the same disclosure; both
stand.

The Markdown is the source; `pdf_anon/` holds the PDFs built from it (`ANON=1 ./build_pdfs.sh`,
needs pandoc and xelatex). Licence: CC BY 4.0, as stated in each document.

| # | Document |
|---|---|
| 01 | [`ofdm_two_way_packs_without_beacon`](01_ofdm_two_way_packs_without_beacon.md) |
| 02 | [`multiple_audio_mixes_time_multiplexed_on_one_shared_carrier`](02_multiple_audio_mixes_time_multiplexed_on_one_shared_carrier.md) |
| 03 | [`continuous_low_latency_audio_stream_on_a_transceiver_direct_mode`](03_continuous_low_latency_audio_stream_on_a_transceiver_direct_mode.md) |
| 03 | [`continuous_low_latency_audio_stream_on_a_transceiver_direct_mode_v2`](03_continuous_low_latency_audio_stream_on_a_transceiver_direct_mode_v2.md) |
| 04 | [`block_format_unequal_protection_and_tag_gating`](04_block_format_unequal_protection_and_tag_gating.md) |
| 04 | [`block_format_unequal_protection_and_tag_gating_v2`](04_block_format_unequal_protection_and_tag_gating_v2.md) |
| 05 | [`frequency_follow_and_keyed_reacquisition`](05_frequency_follow_and_keyed_reacquisition.md) |
| 06 | [`two_receiver_pairing_at_fixed_latency`](06_two_receiver_pairing_at_fixed_latency.md) |
| 07 | [`play_before_verify_streaming_decode`](07_play_before_verify_streaming_decode.md) |
| 07 | [`play_before_verify_streaming_decode_v2`](07_play_before_verify_streaming_decode_v2.md) |
| 08 | [`receive_clock_trim_by_air_to_take_setpoint`](08_receive_clock_trim_by_air_to_take_setpoint.md) |
| 08 | [`receive_clock_trim_by_air_to_take_setpoint_v2`](08_receive_clock_trim_by_air_to_take_setpoint_v2.md) |
| 09 | [`link_specific_codec_structure`](09_link_specific_codec_structure.md) |
| 09 | [`link_specific_codec_structure_v2`](09_link_specific_codec_structure_v2.md) |
| 10 | [`hot_swappable_audio_io_modules_with_versioned_slot_contract`](10_hot_swappable_audio_io_modules_with_versioned_slot_contract.md) |
| 11 | [`radio_module_castellated_or_on_a_carrier`](11_radio_module_castellated_or_on_a_carrier.md) |
| 12 | [`self_organising_uplink_slots_and_pack_configuration_for_two_way_bodypacks`](12_self_organising_uplink_slots_and_pack_configuration_for_two_way_bodypacks.md) |
| 13 | [`radio_agnostic_modular_radio_architecture_for_wireless_audio`](13_radio_agnostic_modular_radio_architecture_for_wireless_audio.md) |
| 14 | [`wireless_audio_air_rate_following_an_external_clock_by_symbol_rate_trim`](14_wireless_audio_air_rate_following_an_external_clock_by_symbol_rate_trim.md) |
| 15 | [`signed_bundle_firmware_update_across_host_io_and_radio_modules`](15_signed_bundle_firmware_update_across_host_io_and_radio_modules.md) |
| 16 | [`ofdm_tdd_uplink_bursts_for_wireless_audio_bodypacks`](16_ofdm_tdd_uplink_bursts_for_wireless_audio_bodypacks.md) |
| 17 | [`receiver_loss_handling_mute_with_frozen_decoder`](17_receiver_loss_handling_mute_with_frozen_decoder.md) |
| 18 | [`control_data_as_one_bit_per_audio_block_in_a_continuous_stream`](18_control_data_as_one_bit_per_audio_block_in_a_continuous_stream.md) |
| 19 | [`pcm_link_with_unequal_protection_and_in_block_fill`](19_pcm_link_with_unequal_protection_and_in_block_fill.md) |
| 20 | [`mix_names_and_stable_mix_identities_in_band_on_a_continuous_audio_stream`](20_mix_names_and_stable_mix_identities_in_band_on_a_continuous_audio_stream.md) |
| 21 | [`moving_a_mix_or_a_whole_carrier_with_receive_only_receivers_following`](21_moving_a_mix_or_a_whole_carrier_with_receive_only_receivers_following.md) |
| 22 | [`one_way_infrared_pairing_with_a_mix_selected_at_the_transmitter`](22_one_way_infrared_pairing_with_a_mix_selected_at_the_transmitter.md) |
| 23 | [`host_generated_channel_plans_with_spread_and_compact_groups_and_an_edge_margin_floor`](23_host_generated_channel_plans_with_spread_and_compact_groups_and_an_edge_margin_floor.md) |
| 24 | [`four_level_direct_transmit_by_per_symbol_level_map_writes_and_a_gated_clock_fifo_bridge`](24_four_level_direct_transmit_by_per_symbol_level_map_writes_and_a_gated_clock_fifo_bridge.md) |
