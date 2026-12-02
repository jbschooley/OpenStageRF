#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Update the Pico panel's UI app through a running VisionCB (RT1176) rack, over the rack's own
USB log port.  Audio and RF stop for the update (the rack's maintenance mode) and the rack resets
after it, so audio comes back from a clean boot.  The rack image must be built with the
`fw-update` feature (profiles/rt1176_rack_app; docs/VISIONCB_FIRMWARE_UPDATER.md).

The package is the same `.osp` the Teensy rack's maintenance image relays
(tools/build_pico_panel.sh -> tools/package_pico_panel.py): a 64-byte header and the panel app.
It is checked here first (header, CRC-32, SHA-256, vector table; the board when --board is
given); nothing is sent unless it passes.

On the wire (osrf-rt1176-ipc `panel`): a 16-byte header, b"OSRFPNL1", the package length and
its CRC-32 (both u32 LE); after `PANEL READY`, the package.  The M7 stages it, checks it with
audio running (CRC-32, header, SHA-256, vectors) and answers `PANEL RECEIVED <crc>` (or
`PANEL REFUSED 4|5`).  The default rack build then answers `PANEL WAITING <seconds>` and keeps its
audio running until someone confirms the update on the front panel or through the control API
(`PANEL CONFIRMED`; `PANEL CANCELLED`, `EXPIRED` after 5 minutes or `REPLACED` drop it;
`PANEL NOCONFIRM`: an image without http-api cannot confirm); this tool prints "waiting for
confirm on the panel or the API", or confirms through the API itself with --api HOST
(--confirm-password when the rack has one).  A rack built with unattended-update goes on at once.
Then it stops the radio and capture (`PANEL PAUSED`); the M4 checks the package, sends it
to the Pico's resident loader over I2C and the M7 relays `PANEL CHECK|SEND <done> <total>`, then
`PANEL OK` or `PANEL ERR <code> <arg>`, then `PANEL RESET` as the rack resets.
Answers are raw packets b"\\0OSRF:<text>\\0" among the defmt log frames on the same port.

    tools/rt1176_panel_update.py target/pico-panel/pico2/panel.osp                  check only
    tools/rt1176_panel_update.py target/pico-panel/pico2/panel.osp --board pico2 \\
        --port /dev/cu.usbmodemXXXX --send                                          check, send

Without --send no port is opened.  Identify the rack's port first: the pack and the DAP/CONS
debugger enumerate as CDC ports too.
"""
import argparse
import hashlib
import os
import struct
import sys
import time
import zlib

MAGIC = b"OSRFPNL1"
# core/panel/src/update.rs
HEADER = 64
APP = 0x10000
SLOT = 0xC0000
BASE = 0x1000_0000
BOARDS = {"pico": 1, "pico2": 2}
RAM_END = {1: 0x2004_2000, 2: 0x2008_0000}
# osrf-rt1176-ipc panel::MIN_PACKAGE / MAX_PACKAGE (OCRAM2)
MIN_PACKAGE = HEADER + 256
MAX_PACKAGE = 512 * 1024

REFUSED = {1: "the M4 is not running the panel host (no ADC build, or it stopped)",
           2: "a rack image update is in progress", 3: "a panel job is still running",
           4: "the staged package's CRC-32 did not match (USB transfer damaged)",
           5: "the package failed the rack's checks (header, length, CRC-32, SHA-256, vectors)"}
ERRORS = {2: "length out of bounds", 3: "the staged bytes' CRC-32 did not match (USB transfer damaged)",
          4: "the package failed the M4's checks (header, board, length, vectors, CRC, SHA-256)",
          5: "I2C error talking to the Pico", 6: "the Pico's status replies did not validate",
          7: "the Pico's loader refused a step", 8: "the Pico's progress or final identity did not read back"}
# core/panel/src/update.rs Error::code
LOADER = {1: "Header", 2: "Board", 3: "Bounds", 4: "Crc", 5: "Order", 6: "Flash", 7: "Image", 8: "State"}


class Bad(Exception):
    pass


def u32(b, at):
    return struct.unpack_from("<I", b, at)[0]


def check_package(osp, board=None):
    """The checks `Header::parse` + `Header::matches` make (core/panel/src/update.rs), and the
    rack's staging bound.  Returns (board, app length).  Raises Bad."""
    if len(osp) < MIN_PACKAGE:
        raise Bad(f"{len(osp)} bytes: shorter than a 64-byte header and a 256-byte app")
    if len(osp) > MAX_PACKAGE:
        raise Bad(f"{len(osp)} bytes: larger than the rack's 512 KiB staging buffer (OCRAM2)")
    h = osp[:HEADER]
    if h[:8] != b"OSPUI001" or h[9] != 1 or h[10:12] != b"\0\0" or h[56:60] != b"\0\0\0\0":
        raise Bad("not an OSPUI001 panel package header")
    if zlib.crc32(h[:60]) != u32(h, 60):
        raise Bad("header CRC-32 mismatch")
    b = h[8]
    if b not in RAM_END:
        raise Bad(f"unknown board {b}")
    if board is not None and b != BOARDS[board]:
        raise Bad(f"package is for board {b}, not {board} ({BOARDS[board]})")
    length = u32(h, 16)
    if u32(h, 12) != BASE + APP or not 256 <= length <= SLOT:
        raise Bad("destination is not 0x10010000 or the length is out of the slot")
    app = osp[HEADER:]
    if len(app) != length:
        raise Bad(f"header says {length} app bytes, file has {len(app)}")
    if zlib.crc32(app) != u32(h, 52):
        raise Bad("app CRC-32 mismatch")
    if hashlib.sha256(app).digest() != h[20:52]:
        raise Bad("app SHA-256 mismatch")
    sp, pc = u32(app, 0), u32(app, 4)
    if not (0x2000_0000 < sp <= RAM_END[b] and sp % 8 == 0 and pc & 1
            and BASE + APP <= pc and (pc & ~1) < BASE + APP + length):
        raise Bad("vector table is not this board's app at 0x10010000")
    return b, length


def replies(port, seen):
    """Read what is there; yield each b"\\0OSRF:<text>\\0" reply's text."""
    chunk = port.read(4096)
    if chunk:
        seen += chunk
    while True:
        i = seen.find(b"\x00OSRF:")
        if i < 0:
            return
        j = seen.find(b"\x00", i + 6)
        if j < 0:
            return
        text = bytes(seen[i + 6:j]).decode("ascii", "replace")
        del seen[:j + 1]
        yield text


def wait_for(port, want, timeout, seen, clock=time.monotonic, show=print):
    """The first reply starting with one of `want`, or None after `timeout` s.  Panel replies are
    shown as they come."""
    end = clock() + timeout
    while clock() < end:
        for text in replies(port, seen):
            if text.startswith("PANEL") or text.startswith("TIMEOUT"):
                show(f"  rack: {text}")
            if any(text.startswith(w) for w in want):
                return text
    return None


def describe(text):
    parts = text.split()
    if parts[:2] == ["PANEL", "REFUSED"]:
        code = int(parts[2], 16)
        return f"refused: {REFUSED.get(code, '?')} (code {code})"
    if parts[:3] == ["PANEL", "ERR", "M4"]:
        return "the rack's M4 stopped during the job (reset the rack; rerun the update)"
    if parts[:2] == ["PANEL", "ERR"] and len(parts) >= 4:
        code, arg = int(parts[2], 16), int(parts[3], 16)
        why = ERRORS.get(code, "?")
        if code == 7:
            why += f": {LOADER.get(arg, '?')} ({arg})"
        elif code == 3:
            why += f" (rack computed {arg:08x})"
        return f"{why} (code {code})"
    return text


# the rack drops a staged update nobody confirms after this long (osrf-rt1176-ipc confirm::TIMEOUT_US)
CONFIRM_TIMEOUT_S = 300
WAITING_TEXT = "waiting for confirm on the panel or the API"
ENDS = {"PANEL CANCELLED": "cancelled on the panel or through the API",
        "PANEL EXPIRED": f"nobody confirmed it within {CONFIRM_TIMEOUT_S // 60} minutes",
        "PANEL REPLACED": "a newer transfer replaced it on the rack"}


def send(port, osp, timeout=900, clock=time.monotonic, show=print, stop_after=None, confirm=None):
    """Send `osp` (already checked) on an open port; True when the rack answers PANEL OK.  With
    `stop_after`, only the header and that many package bytes go (the rack's timeout test);
    returns False.  When the rack waits for a confirmation, `confirm(crc)` is called (the API
    confirm, `rt1176_update.api_confirm`) if given; else this waits for a person."""
    crc = zlib.crc32(osp)
    seen = bytearray()
    header = MAGIC + struct.pack("<II", len(osp), crc)
    port.write(header)
    r = wait_for(port, ["PANEL READY", "PANEL TOOBIG", "PANEL REFUSED", "PANEL BUSY", "PANEL TIMEOUT"],
                 5, seen, clock, show)
    if r is None:
        raise Bad("no PANEL READY within 5 s: is this the rack's port, and was it built with "
                  "--features fw-update?")
    if r == "PANEL TIMEOUT":
        show("  (an earlier unfinished panel transfer was dropped; sending the header again)")
        port.write(header)
        r = wait_for(port, ["PANEL READY", "PANEL TOOBIG", "PANEL REFUSED", "PANEL BUSY"], 5, seen, clock, show)
    if r != "PANEL READY":
        raise Bad(describe(r or "no reply"))
    t0 = clock()
    if stop_after is not None:
        port.write(osp[:stop_after])
        port.flush()
        show(f"sent the header and {stop_after} bytes only (--stop-after); the rack should answer "
             "PANEL TIMEOUT after 3 s")
        wait_for(port, ["PANEL TIMEOUT"], 6, seen, clock, show)
        return False
    for off in range(0, len(osp), 4096):
        port.write(osp[off:off + 4096])
    port.flush()
    r = wait_for(port, ["PANEL RECEIVED", "PANEL TIMEOUT", "PANEL REFUSED"], 30, seen, clock, show)
    if r is not None and r.startswith("PANEL REFUSED"):
        raise Bad(describe(r) + "; nothing sent to the panel")
    if r is None or not r.startswith("PANEL RECEIVED"):
        raise Bad(f"the rack did not take the whole package ({r or 'no reply'})")
    if int(r.split()[-1], 16) != crc:
        raise Bad(f"rack staged CRC {r.split()[-1]}, sent {crc:08x}")
    show(f"staged and checked on the rack in {clock() - t0:.1f} s")
    r = wait_for(port, ["PANEL WAITING", "PANEL NOCONFIRM", "PANEL PAUSED", "PANEL OK", "PANEL ERR"],
                 timeout, seen, clock, show)
    if r == "PANEL NOCONFIRM":
        raise Bad("the rack checked the package and dropped it: this rack image cannot confirm updates "
                  "(built without http-api, so no panel prompt and no API); build it with http-api, or "
                  "with unattended-update on a development bench")
    if r is not None and r.startswith("PANEL WAITING"):
        left = int(r.split()[-1], 16)
        show(f"{WAITING_TEXT} (audio keeps running; dropped in {left} s unless confirmed)")
        if confirm is not None:
            confirm(crc)
        r = wait_for(port, ["PANEL CONFIRMED", *ENDS], left + 15, seen, clock, show)
        if r is None:
            raise Bad(f"no answer to the confirmation within {left + 15} s")
        if r != "PANEL CONFIRMED":
            raise Bad(f"not installed: {ENDS[r]}; the rack's audio ran on")
        show("confirmed; audio stops, the M4 checks the package and sends it to the Pico")
        r = wait_for(port, ["PANEL OK", "PANEL ERR"], timeout, seen, clock, show)
    elif r == "PANEL PAUSED":
        # a rack without the confirmation (unattended-update, or older firmware)
        show("audio stops, the M4 checks it and sends it to the Pico")
        r = wait_for(port, ["PANEL OK", "PANEL ERR"], timeout, seen, clock, show)
    if r is None:
        raise Bad(f"no PANEL OK/ERR within {timeout} s")
    if r != "PANEL OK":
        raise Bad(describe(r) + "; the rack resets, audio returns after its boot")
    return True


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("package", help="panel.osp")
    ap.add_argument("--board", choices=sorted(BOARDS), help="refuse a package for the other Pico")
    ap.add_argument("--port", help="the rack's USB log port (needed with --send)")
    ap.add_argument("--send", action="store_true", help="open the port and send; without it, check only")
    ap.add_argument("--timeout", type=int, default=900, help="seconds to wait for PANEL OK/ERR after staging")
    ap.add_argument("--no-host-check", action="store_true",
                    help="send even if the checks here fail (to test the rack's own checks)")
    ap.add_argument("--stop-after", type=int, metavar="BYTES",
                    help="send the header and this many package bytes, then stop (the rack's timeout)")
    ap.add_argument("--api", metavar="HOST",
                    help="confirm the staged update through the rack's control API at HOST instead of "
                         "waiting for someone to confirm it")
    ap.add_argument("--confirm-password", metavar="PW",
                    help="the rack's API password, for --api (reads need it too); default: OSRF_API_PASSWORD")
    a = ap.parse_args()
    if a.confirm_password is not None and not a.api:
        ap.error("--confirm-password needs --api HOST (the rack's address on the network)")
    if a.confirm_password is None and a.api:
        a.confirm_password = os.environ.get("OSRF_API_PASSWORD")
    osp = open(a.package, "rb").read()
    try:
        board, length = check_package(osp, a.board)
        print(f"{a.package}: board {board}, {length}-byte app, package CRC-32 {zlib.crc32(osp):08x}, "
              f"app SHA-256 {hashlib.sha256(osp[HEADER:]).hexdigest()}")
    except Bad as e:
        if not a.no_host_check:
            raise SystemExit(f"{a.package}: {e}; nothing sent")
        print(f"{a.package}: {e}; sending anyway (--no-host-check)")
        if not MIN_PACKAGE <= len(osp) <= MAX_PACKAGE:
            print("  (outside the rack's bounds: expect PANEL TOOBIG)")
    if not a.send:
        print("check only; no port opened (add --port and --send to update)")
        return
    if not a.port:
        ap.error("--send needs --port")
    import serial
    with serial.Serial(a.port, 115200, timeout=0.05) as s:
        s.reset_input_buffer()
        try:
            confirm = None
            if a.api:
                import rt1176_update

                def confirm(crc):
                    rt1176_update.api_confirm(a.api, crc, a.confirm_password)
            if not send(s, osp, a.timeout, stop_after=a.stop_after, confirm=confirm):
                return
        except Bad as e:
            raise SystemExit(f"panel update failed: {e}")
    print("PANEL OK: the Pico reports the new app running. The rack resets now; audio returns after "
          "its boot. Check the panel and the audio by hand.")


if __name__ == "__main__":
    main()
