#!/bin/sh
# Round-trip a 48 kHz WAV through ffmpeg's aptX, aptX HD, SBC and Opus encoders
# so they can be compared with our codecs via `codec-lab ... --extra`.
#   tools/codec_lab/extern.sh in.wav outdir
# Prints the --extra arguments to pass to codec-lab.
set -e
in="$1"; out="$2"; mkdir -p "$out"
ff="ffmpeg -hide_banner -loglevel error -y"
# aptX: fixed 4:1 of 16-bit → 384 kb/s at 48 kHz.  aptX HD: 576 kb/s.
$ff -i "$in" -c:a aptx -f aptx "$out/aptx.aptx";      $ff -f aptx -ar 48000 -i "$out/aptx.aptx"       -c:a pcm_s24le "$out/aptx.wav"
$ff -i "$in" -c:a aptx_hd -f aptx_hd "$out/aptxhd.aptx_hd"; $ff -f aptx_hd -ar 48000 -i "$out/aptxhd.aptx_hd" -c:a pcm_s24le "$out/aptxhd.wav"
# SBC at ~384 kb/s, lowest-latency configuration ffmpeg allows (1 ms budget → 4 subbands / 4 blocks).
$ff -i "$in" -c:a sbc -b:a 384k -sbc_delay 0.001 -f sbc "$out/sbc384.sbc"; $ff -f sbc -i "$out/sbc384.sbc" -c:a pcm_s24le "$out/sbc384.wav"
# SBC at its usual ~10 ms latency for comparison (same bit rate).
$ff -i "$in" -c:a sbc -b:a 384k -sbc_delay 0.010 -f sbc "$out/sbc384_10ms.sbc"; $ff -f sbc -i "$out/sbc384_10ms.sbc" -c:a pcm_s24le "$out/sbc384_10ms.wav"
# Opus CELT, 2.5 ms frames, low-delay application, 384 kb/s CBR: the perceptual-codec reference (latency outside our budget).
$ff -i "$in" -c:a libopus -b:a 384k -vbr off -frame_duration 2.5 -application lowdelay "$out/opus384.opus"; $ff -i "$out/opus384.opus" -ar 48000 -c:a pcm_s24le "$out/opus384.wav"
echo "--extra aptx=$out/aptx.wav --extra aptxhd=$out/aptxhd.wav --extra sbc384=$out/sbc384.wav --extra sbc384_10ms=$out/sbc384_10ms.wav --extra opus384=$out/opus384.wav"
