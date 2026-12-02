#!/bin/sh
# Flash a Teensy 4.1 hands-free: the Pico debug probe's UART TX (GP4) is wired to the Teensy's
# PROGRAM pad, so a serial break pulls it low and the board enters HalfKay; the loader then
# programs and reboots it.  Usage: tools/teensy_flash.sh image.hex [probe-uart-port]
# (the probe's UART is the usbmodem port that is not the Teensy's own; default: autodetect).
#
# The port stays open until the loader has rebooted the board: closed, the probe's TX rests
# low, which holds PROGRAM low and leaves the board in its bootloader (red LED on) -- what
# looked like an intermittent boot failure of the rack image, 2026-09-28.
set -e
HEX="$1"
PORT="${2:-}"
[ -f "$HEX" ] || { echo "usage: $0 image.hex [port]" >&2; exit 2; }
if [ -z "$PORT" ]; then
  for p in /dev/cu.usbmodem*; do
    case "$p" in *1101) ;; *) PORT="$p"; break ;; esac
  done
fi
[ -n "$PORT" ] || { echo "no probe UART port found" >&2; exit 1; }
python3 - "$HEX" "$PORT" <<'PY'
import serial, subprocess, sys, time
hex_path, port = sys.argv[1], sys.argv[2]
s = serial.Serial(port, 115200, timeout=0.1)  # TX idles high while open
loader = subprocess.Popen(["teensy_loader_cli", "--mcu=TEENSY41", "-w", "-v", hex_path])
time.sleep(1)
s.send_break(0.3)
rc = loader.wait()
time.sleep(3)  # the board is booting; keep PROGRAM released meanwhile
s.close()
sys.exit(rc)
PY
