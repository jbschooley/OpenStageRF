#!/usr/bin/env python3
"""Reboot a running Teensy pack into its bootloader over its own USB port, then flash it.

The pack image reboots into HalfKay when the host sets its CDC port to 134 baud (as Teensyduino's
soft reboot; `imxrt_log::HOST_DATA_RATE`, vendor/imxrt-log), so no PROGRAM wire or button press
is needed.  Images from before that hook ignore it: press the button once.

    tools/teensy_reboot.py /dev/cu.usbmodemXXXX                 reboot into the bootloader only
    tools/teensy_reboot.py /dev/cu.usbmodemXXXX image.hex       reboot, then flash image.hex
"""
import subprocess
import sys
import time

import serial


def main():
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__)
    port = sys.argv[1]
    try:
        s = serial.Serial(port, 134, timeout=0.2)
        time.sleep(0.5)
        s.close()
    except (serial.SerialException, OSError) as e:
        print(f"{port}: {e} (already in the bootloader?)", file=sys.stderr)
    if len(sys.argv) == 3:
        sys.exit(subprocess.call(["teensy_loader_cli", "--mcu=TEENSY41", "-w", "-v", sys.argv[2]]))


if __name__ == "__main__":
    main()
