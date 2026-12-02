#!/usr/bin/env python3
"""Update a running RT1176 image over its own USB log port (no debugger), or send it to the boot
ROM's serial downloader.

The firmware (profiles/rt1176_audio_app, `log = "usb"`, src/update.rs and m4/src/update.rs)
takes a 16-byte header (b"OSRFUPD1", length, CRC-32), answers READY, stages the image in RAM,
checks its CRC and the image (as `check_image` here: boards/rt1176/src/image.rs) and the FCB the
board booted with, answers RECEIVED (or REFUSED, nothing written), writes the NOR through the
boot ROM's FlexSPI NOR API, verifies it and resets.  A failed write does not reset: the firmware
stays up and takes the update again.  A transfer that stops for 3 s is dropped (TIMEOUT).  Its
answers are raw packets b"\\0OSRF:<text>\\0" among the defmt log frames on the same port.

The VisionCB rack (profiles/rt1176_rack_app, default build) does not write a checked image at
once: it answers WAITING <seconds, hex> and keeps its audio running until someone confirms the
update on the front panel or through the control API (POST /api/v1/update/confirm), then
CONFIRMED and the write as above; CANCELLED, EXPIRED (nobody confirmed within 5 minutes) or
REPLACED (a newer transfer) drop it, NOCONFIRM means the image cannot be confirmed at all (built
without http-api).  This tool then prints "waiting for confirm on the panel or the API" and
waits; with --api HOST (and --confirm-password, or OSRF_API_PASSWORD in the environment, when the
rack has a password: it locks the whole API, reads included) it confirms through the API itself,
for scripted use.  Racks built with unattended-update, and the bring-up app,
write at once as before.  docs/VISIONCB_FIRMWARE_UPDATER.md FU16.

Where the image is staged: a VisionCB rack whose SDRAM passed its boot test stages it in the
SDRAM, up to 4 MiB plain (docs/VISIONCB_FIRMWARE_UPDATER.md §9); otherwise (the SDRAM failed, the
bring-up app, firmware before the SDRAM staging) in OCRAM2, 512 KiB plain.  With --compress auto
(the default) the image goes plain; if it is over 512 KiB and the firmware answers TOOBIG (OCRAM2
staging only), it is sent again compressed (boards/rt1176/src/zimage.rs): a 24-byte header
(b"OSRFUPD2", compressed length and CRC-32, image length and CRC-32) and the image as a raw deflate
stream (level 9), at most 460 KiB in OCRAM2; the firmware stages the compressed bytes, inflates
them once to check the image (length, CRC, the same image checks) before RECEIVED, and again to
write it.  --compress always / never forces either format.  Firmware older than the compressed
path does not answer its header.

    tools/rt1176_update.py /dev/cu.usbmodemXXXX image.bin            write image.bin, wait for the reboot
    tools/rt1176_update.py /dev/cu.usbmodemXXXX image.bin --log image.elf   ... then show 5 s of log
    tools/rt1176_update.py /dev/cu.usbmodemXXXX image.bin --api rack.local --confirm-password PW
                                                                    ... and confirm it through the API
    tools/rt1176_update.py /dev/cu.usbmodemXXXX --sdp                open at 134 baud: ROM serial downloader
                                                                    (recovery; stops the audio at once)

image.bin is a flat binary from 0x3000_0000 (`rust-objcopy -O binary`), FCB at 0x400, our image
tag at 0x600, IVT at 0x1000; it is checked here before anything is sent (--no-host-check skips
that, to test the firmware's own checks).
The chip boots the new image only if no debugger holds its debug port powered (the boot ROM then
waits; see the README).
"""
import argparse
import glob
import json
import os
import struct
import subprocess
import sys
import time
import zlib

import serial

MAGIC = b"OSRFUPD1"
MAGIC2 = b"OSRFUPD2"
# profiles/rt1176_audio_app/src/update.rs: STAGE_BYTES (OCRAM2 staging's largest plain image),
# STAGE_Z_BYTES (its largest compressed stream: OCRAM2 less the inflater's 52 KiB) and
# MAX_IMAGE_BYTES (SDRAM staging's largest image or stream, plain or compressed)
STAGE_BYTES = 512 * 1024
STAGE_Z_BYTES = 460 * 1024
MAX_IMAGE_BYTES = 4 * 1024 * 1024
# boards/rt1176/src/zimage.rs MAX_IMAGE_BYTES
MAX_Z_IMAGE_BYTES = 1024 * 1024

# boards/rt1176/src/image.rs: the same checks, the same reason codes
FLASH_BASE = 0x3000_0000
# an A/B rack's images are linked for slot A (boards/rt1176/src/slots.rs LINK_BASE)
SLOT_LINK_BASE = 0x3002_0000
FLASH_BYTES = 16 * 1024 * 1024
FCB_OFFSET, TAG_OFFSET, IVT_OFFSET, HEADER_BYTES = 0x400, 0x600, 0x1000, 0x2000
TAG_MAGIC = b"OSRFIMG1"
BOARD = b"rt1176-visioncb"
REASONS = {
    1: "shorter than the 8 KiB boot header", 2: "no FCB tag (FCFB) at 0x400", 3: "FCB version not V1.x",
    4: "FCB deviceType not serial NOR", 5: "FCB flash size not 16 MiB on A1 alone", 6: "FCB pageSize not 256",
    7: "FCB sectorSize not 4 KiB", 10: "bad IVT header at 0x1000", 11: "IVT self pointer not 0x3000_1000 (or 0x3002_1000, an A/B slot image)",
    12: "IVT entry outside the image", 13: "IVT boot data pointer outside the image", 14: "IVT DCD outside the image",
    15: "IVT CSF outside the image", 16: "vector table: SP or reset vector not this chip's/image's",
    20: "boot data start not 0x3000_0000", 21: "boot data size not 8 KiB..image length", 22: "boot data plugin flag set",
    30: "no OSRF image tag at 0x600", 31: "image tag length is not the file's (truncated or padded?)",
    32: "image tag names another board", 33: "the running image has no valid tag",
}


class Rejected(Exception):
    def __init__(self, code):
        super().__init__(f"{REASONS.get(code, '?')} (reason {code})")
        self.code = code


def u32(b, at):
    return struct.unpack_from("<I", b, at)[0]


def check_fcb(fcb):
    """A FlexSPI NOR configuration block the updater may erase and program through."""
    if len(fcb) < 512:
        raise Rejected(1)
    if fcb[0:4] != b"FCFB":
        raise Rejected(2)
    if u32(fcb, 4) >> 16 != 0x5601:
        raise Rejected(3)
    if fcb[0x44] != 1:
        raise Rejected(4)
    if (u32(fcb, 0x50), u32(fcb, 0x54), u32(fcb, 0x58), u32(fcb, 0x5C)) != (FLASH_BYTES, 0, 0, 0):
        raise Rejected(5)
    if u32(fcb, 0x1C0) != 256:
        raise Rejected(6)
    if u32(fcb, 0x1C4) != 4096:
        raise Rejected(7)


def parse_tag(tag):
    """(board, length) from an image tag, or None."""
    if len(tag) < 32 or tag[:8] != TAG_MAGIC:
        return None
    length = u32(tag, 24)
    if u32(tag, 28) != (~length & 0xFFFF_FFFF):
        return None
    return tag[8:24], length


def make_tag(board, length):
    return TAG_MAGIC + board.ljust(16, b"\0")[:16] + struct.pack("<II", length, ~length & 0xFFFF_FFFF)


def check_image(img, board=BOARD):
    """Raise Rejected unless `img` (a flat image from its link address: 0x3000_0000, or an A/B
    rack's slot A, 0x3002_0000, `SLOT_LINK_BASE`) may go to this board's NOR."""
    if len(img) < HEADER_BYTES:
        raise Rejected(1)
    check_fcb(img[FCB_OFFSET:FCB_OFFSET + 512])
    ivt = img[IVT_OFFSET:IVT_OFFSET + 32]
    if ivt[0] != 0xD1 or ivt[1] != 0 or ivt[2] != 0x20 or ivt[3] & 0xF0 != 0x40:
        raise Rejected(10)
    entry, dcd, boot_data, self_ptr, csf = (u32(ivt, o) for o in (4, 12, 16, 20, 24))
    if self_ptr - IVT_OFFSET not in (FLASH_BASE, SLOT_LINK_BASE):
        raise Rejected(11)
    base = self_ptr - IVT_OFFSET
    end = base + len(img)

    def inside(addr, size):
        return base <= addr and addr + size <= end

    if not inside(entry, 8) or entry & 3:
        raise Rejected(12)
    if not inside(boot_data, 12) or boot_data & 3:
        raise Rejected(13)
    if dcd and not inside(dcd, 4):
        raise Rejected(14)
    if csf and not inside(csf, 4):
        raise Rejected(15)
    vt = entry - base
    sp, reset = u32(img, vt), u32(img, vt + 4)
    if not 0x2000_0000 <= sp <= 0x2034_0000 or sp & 3 or not reset & 1 or not inside(reset & ~1, 2):
        raise Rejected(16)
    bd = boot_data - base
    start, size, plugin = u32(img, bd), u32(img, bd + 4), u32(img, bd + 8)
    if start != base:
        raise Rejected(20)
    if not HEADER_BYTES <= size <= len(img):
        raise Rejected(21)
    if plugin:
        raise Rejected(22)
    tag = parse_tag(img[TAG_OFFSET:TAG_OFFSET + 32])
    if tag is None:
        raise Rejected(30)
    if tag[1] != len(img):
        raise Rejected(31)
    if tag[0] != board.ljust(16, b"\0"):
        raise Rejected(32)


# zimage::Bad (step 10: the compressed stream)
Z_REASONS = {
    1: "not a deflate stream, or one cut short", 2: "it inflates past the image length in the header",
    3: "it ends before the image length in the header", 4: "the inflated image's CRC-32 is not the header's",
    5: "bytes after the end of the deflate stream",
}


def describe_refusal(text):
    """'REFUSED 0002001f' -> words."""
    code = int(text.split()[-1], 16)
    step, why = code >> 16, code & 0xFFFF
    if step == 10:
        return f"the compressed stream: {Z_REASONS.get(why, '?')} (reason {why})"
    what = {2: "the image", 9: "the FCB the board booted with"}.get(step, f"step {step}")
    return f"{what}: {REASONS.get(why, '?')} (reason {why})"


def pack(img, compress="auto"):
    """(header, payload, compressed?) for `img`: the plain format (b"OSRFUPD1", the image as it
    is) or the compressed one (b"OSRFUPD2", a raw deflate stream); "auto" is plain (send_image
    falls back to compressed when the rack cannot stage it plain)."""
    crc = zlib.crc32(img)
    if compress in ("never", "auto"):
        return MAGIC + struct.pack("<II", len(img), crc), img, False
    c = zlib.compressobj(9, zlib.DEFLATED, -15)
    z = c.compress(img) + c.flush()
    return MAGIC2 + struct.pack("<IIII", len(z), zlib.crc32(z), len(img), crc), z, True


# the firmware drops a header or image the host stops sending for this long (update.rs RX_TIMEOUT_US)
RX_TIMEOUT_S = 3
TRANSFER_TRIES = 3


def open_port(port, timeout=20):
    """The log port, open and readable.  After a fresh USB connection (a boot, an update's reset)
    the rack enumerates at full speed first, where its 512-byte bulk endpoints do not work: the
    open or the first read fails ("Device not configured"), the host resets the port and it comes
    back at high speed.  So: open, read for a moment, and on a failure wait and open again."""
    end = time.time() + timeout
    tries = quiet = 0
    while True:
        try:
            s = serial.Serial(port, 115200, timeout=0.05)
            # good once log bytes come (the firmware logs every second); at full speed the open
            # can succeed and the reads fail or stay empty
            got = 0
            settle = time.time() + 3
            while time.time() < settle and not got:
                got = len(s.read(4096))
            if not got:
                quiet += 1
                if quiet < 2:
                    # quiet and open: once more (an open can be what makes the host reset it); a
                    # firmware that logs nothing (a failed write's loop) is taken after that
                    s.close()
                    raise serial.SerialException("no log bytes in 3 s")
            if tries:
                print(f"  (the port came back after {tries} failed open{'s' if tries > 1 else ''})")
            return s
        except (serial.SerialException, OSError) as e:
            tries += 1
            if time.time() > end:
                raise SystemExit(f"{port} does not stay open: {e}") from None
            time.sleep(0.5)


class NoReply(SystemExit):
    """None of the replies waited for came in time."""


def wait_reply(s, want, timeout, seen):
    """Read until one of the `want` replies (bytes after b"OSRF:") arrives; return its text."""
    end = time.time() + timeout
    while time.time() < end:
        chunk = s.read(4096)
        if chunk:
            seen += chunk
        while True:
            i = seen.find(b"\x00OSRF:")
            if i < 0:
                break
            j = seen.find(b"\x00", i + 6)
            if j < 0:
                break
            text = bytes(seen[i + 6:j]).decode("ascii", "replace")
            del seen[:j + 1]
            print(f"  firmware: {text}")
            if any(text.startswith(w) for w in want):
                return text
    raise NoReply(f"no {'/'.join(want)} from the firmware within {timeout:.0f} s")


# the rack drops a staged update nobody confirms after this long (osrf-rt1176-ipc confirm::TIMEOUT_US)
CONFIRM_TIMEOUT_S = 300
WAITING_TEXT = "waiting for confirm on the panel or the API"


def api_confirm(host, staged_crc, password=None, urlopen=None, show=print):
    """Confirm, through the rack's control API at `host`, the staged update whose CRC-32 (of the
    bytes staged: the image, or the compressed stream) is `staged_crc`: GET /api/v1/update, then
    POST /api/v1/update/confirm?confirm=1&id=<its id>, both with the password when given (a set
    password locks reads too, C10).  Returns the
    update's id; raises SystemExit with the API's answer when it is not there or refused."""
    import urllib.error
    import urllib.request
    urlopen = urlopen or urllib.request.urlopen
    base = host if "://" in host else f"http://{host}"
    auth = {"Authorization": f"Bearer {password}"} if password is not None else {}
    try:
        with urlopen(urllib.request.Request(f"{base}/api/v1/update", headers=auth), timeout=10) as r:
            staged = json.loads(r.read().decode()).get("staged")
    except urllib.error.HTTPError as e:
        hint = " (give --confirm-password or OSRF_API_PASSWORD)" if e.code == 401 and password is None else ""
        raise SystemExit(f"the rack's API refused GET /api/v1/update: {e.code}{hint}; confirm on the front "
                         "panel instead (the update keeps waiting)") from None
    except (urllib.error.URLError, OSError, ValueError) as e:
        raise SystemExit(f"the control API at {host} did not answer GET /api/v1/update: {e}; confirm on "
                         "the front panel instead (the update keeps waiting)") from None
    if not staged or staged.get("state") != "waiting":
        raise SystemExit(f"the rack's API shows no update waiting ({staged}); confirm on the front panel")
    if staged.get("crc") != f"{staged_crc:08x}":
        raise SystemExit(f"the update waiting on the rack is not this one (CRC {staged.get('crc')}, "
                         f"sent {staged_crc:08x}); not confirmed")
    req = urllib.request.Request(f"{base}/api/v1/update/confirm?confirm=1&id={staged['id']}", data=b"", method="POST",
                                 headers=auth)
    try:
        with urlopen(req, timeout=10) as r:
            r.read()
    except urllib.error.HTTPError as e:
        try:
            why = json.loads(e.read().decode())["error"]["message"]
        except (ValueError, KeyError, TypeError, OSError):
            why = str(e)
        hint = " (give --confirm-password or OSRF_API_PASSWORD)" if e.code == 401 and password is None else ""
        raise SystemExit(f"the rack's API refused the confirm: {e.code} {why}{hint}") from None
    except (urllib.error.URLError, OSError) as e:
        raise SystemExit(f"the control API at {host} did not take the confirm: {e}") from None
    show(f"  confirmed through the API at {host} (update {staged['id']})")
    return staged["id"]


def describe_end(text):
    """The rack's answer when a waiting update did not go ahead, in words."""
    word = text.split()[-1]
    return {"CANCELLED": "cancelled on the panel or through the API",
            "EXPIRED": f"nobody confirmed it within {CONFIRM_TIMEOUT_S // 60} minutes",
            "REPLACED": "a newer transfer replaced it on the rack"}.get(word, text)


NOCONFIRM_TEXT = ("the rack checked the update and dropped it: this rack image cannot confirm updates "
                  "(built without http-api, so no panel prompt and no API). Build the rack with http-api, "
                  "or with unattended-update on a development bench; nothing was written")


class Lost(Exception):
    """The port failed, or the firmware did not answer, before it had the whole image."""

    def __init__(self, why, before_ready):
        super().__init__(why)
        self.before_ready = before_ready


def transfer(s, header, payload, stop_after, seen, fallback=None):
    """Header, READY, the image, RECEIVED, on the open port `s`; (the time the image started, the
    payload sent).  None after a `stop_after` partial send.  `fallback`, (header, payload) or a
    SystemExit message, is what to do when the firmware answers TOOBIG (a rack staging in OCRAM2
    only).  Raises Lost on a port failure or no answer, SystemExit on a refusal."""
    ready = False
    try:
        s.reset_input_buffer()
        s.write(header)
        r = wait_reply(s, ["READY", "TOOBIG", "TIMEOUT"], 5, seen)
        if r == "TIMEOUT":
            # a transfer an earlier run left unfinished took our header as image bytes, then timed out
            print("  (an earlier unfinished transfer was dropped by the firmware; sending the header again)")
            s.write(header)
            r = wait_reply(s, ["READY", "TOOBIG"], 5, seen)
        if r == "TOOBIG" and isinstance(fallback, str):
            raise SystemExit(fallback)
        if r == "TOOBIG" and fallback:
            header, payload = fallback
            print(f"  the rack stages in OCRAM2 only (no SDRAM staging); sending it compressed "
                  f"(OSRFUPD2): {len(payload)} bytes, CRC-32 {zlib.crc32(payload):#010x}")
            s.write(header)
            r = wait_reply(s, ["READY", "TOOBIG"], 5, seen)
        if r != "READY":
            raise SystemExit("the firmware refused the image (TOOBIG: too big for its staging buffer)")
        ready = True
        t0 = time.time()
        if stop_after is not None:
            s.write(payload[:stop_after])
            s.flush()
            print(f"sent the header and {stop_after} bytes only (--stop-after); quitting mid-transfer")
            return None, payload
        for off in range(0, len(payload), 4096):
            s.write(payload[off:off + 4096])
        s.flush()
        r = wait_reply(s, ["RECEIVED", "CRCFAIL", "REFUSED"], 30, seen)
    except NoReply as e:
        raise Lost(str(e), not ready) from None
    except (serial.SerialException, OSError) as e:
        raise Lost(f"the port failed: {e}", not ready) from None
    if r.startswith("REFUSED"):
        raise SystemExit(f"the firmware refused it, nothing written: {describe_refusal(r)}")
    if r != "RECEIVED":
        raise SystemExit("the image arrived damaged; nothing was written")
    return t0, payload


def send_image(port, img, stop_after=None, compress="auto", host_check=True, api=None, password=None):
    """Send `img` (already checked) on the rack's log port `port` (a path) and wait for the
    firmware's verdict; True once it has written and verified it and is resetting.  `compress`
    as for `pack`; with `host_check`, an image too big for the path it would take is refused
    here.  With `stop_after`, only the header and that many bytes go (the firmware's timeout
    test); False.  A rack that waits for a confirmation (WAITING) is confirmed through its API
    at `api` (with `password`) when given, else waited for.  Raises SystemExit with the reason
    on any refusal or failure."""
    crc = zlib.crc32(img)
    header, payload, compressed = pack(img, compress)
    fallback = None
    if compressed:
        print(f"  compressed (OSRFUPD2): {len(payload)} bytes, CRC-32 {zlib.crc32(payload):#010x}")
        if host_check and (len(payload) > MAX_IMAGE_BYTES or len(img) > MAX_Z_IMAGE_BYTES):
            raise SystemExit(f"too big for the compressed path ({len(payload)} of {MAX_IMAGE_BYTES} "
                             f"compressed bytes, {len(img)} of {MAX_Z_IMAGE_BYTES} image bytes); nothing sent")
    elif host_check and len(img) > MAX_IMAGE_BYTES:
        raise SystemExit(f"{len(img)} bytes is over the updater's {MAX_IMAGE_BYTES}; nothing sent")
    elif compress == "auto" and len(img) > STAGE_BYTES:
        # a rack staging in OCRAM2 only answers TOOBIG to the plain header: compressed then
        zh, z, _ = pack(img, "always")
        if len(z) <= STAGE_Z_BYTES and len(img) <= MAX_Z_IMAGE_BYTES:
            fallback = (zh, z)
        else:
            fallback = (f"the rack stages in OCRAM2 only (its SDRAM failed its boot test, or firmware "
                        f"before the SDRAM staging), and this image does not fit there even compressed "
                        f"({len(z)} of {STAGE_Z_BYTES} bytes); nothing sent. Install it through the debug "
                        "port, or first an image that fits")
    seen = bytearray()
    for attempt in range(TRANSFER_TRIES):
        s = open_port(port)
        try:
            t0, payload = transfer(s, header, payload, stop_after, seen, fallback)
            compressed = payload is not img
            break
        except Lost as e:
            s.close()
            if attempt + 1 == TRANSFER_TRIES:
                if (compressed or fallback) and e.before_ready:
                    raise SystemExit(f"{e}; firmware without the compressed path ignores its header: update "
                                     "it first with an image under 512 KiB (plain), then send this one") from None
                raise SystemExit(f"{e}; nothing was written") from None
            # the port re-enumerates after a fresh connection (open_port): nothing is written before
            # RECEIVED, so the whole transfer goes again, past the firmware's receive timeout (a
            # header or image it half took is dropped by then)
            print(f"  ({e}; nothing written, sending again)")
            seen.clear()
            time.sleep(RX_TIMEOUT_S + 0.5)
    if t0 is None:
        return False
    print(f"sent and checked in {time.time() - t0:.1f} s")
    r = wait_reply(s, ["FLASH OK", "FLASH ERR", "WAITING", "NOCONFIRM"], 60 + len(img) / 20000, seen)
    if r == "NOCONFIRM":
        raise SystemExit(NOCONFIRM_TEXT)
    if r.startswith("WAITING"):
        left = int(r.split()[-1], 16)
        print(f"staged on the rack; {WAITING_TEXT} (audio keeps running; dropped in {left} s unless confirmed)")
        if api:
            api_confirm(api, zlib.crc32(payload), password)
        r = wait_reply(s, ["CONFIRMED", "CANCELLED", "EXPIRED", "REPLACED"], left + 15, seen)
        if r != "CONFIRMED":
            raise SystemExit(f"not written: {describe_end(r)}; the rack keeps its image and its audio ran on")
        print("confirmed; the rack stops its audio and writes the NOR")
        r = wait_reply(s, ["FLASH OK", "FLASH ERR"], 60 + len(img) / 20000, seen)
    if not r.startswith("FLASH OK"):
        step = int(r.split()[2]) if len(r.split()) > 2 and r.split()[2].isdigit() else 0
        if step in (5, 6, 7):
            raise SystemExit(f"write failed: {r}. The NOR holds no bootable image now. The firmware "
                             "stays up and takes the update again: run this command again, and do "
                             "not reset or power off the board until an update succeeds")
        raise SystemExit(f"write failed before the image was touched: {r}; the board keeps its "
                         "image and stays up (no reset); the update can be sent again")
    if int(r.split()[-1], 16) != crc:
        raise SystemExit(f"firmware reports CRC {r.split()[-1]}, expected {crc:08x}")
    print("written and verified by the firmware; it resets now")
    try:
        s.close()
    except OSError:
        pass
    return True


def wait_reboot(port):
    """After a job that resets the rack: wait for its port to go away and come back."""
    # the port goes away with the reset and comes back with the new image
    end = time.time() + 5
    while time.time() < end and os.path.exists(port):
        time.sleep(0.05)
    end = time.time() + 20
    while time.time() < end and not os.path.exists(port):
        time.sleep(0.2)
    if not os.path.exists(port):
        others = glob.glob("/dev/cu.usbmodem*")
        raise SystemExit(f"{port} did not come back within 20 s (ports now: {others}); "
                         "a debugger holding the debug port keeps the boot ROM waiting")
    # its first connection comes up at full speed, which the log port does not serve: open it
    # until it stays up (the host resets it to high speed)
    open_port(port).close()
    print(f"{port} is back: the rack rebooted")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("port")
    ap.add_argument("image", nargs="?")
    ap.add_argument("--sdp", action="store_true", help="reboot into the ROM serial downloader (134 baud)")
    ap.add_argument("--log", metavar="ELF", help="after the reboot, decode 5 s of log with defmt-print")
    ap.add_argument("--no-host-check", action="store_true",
                    help="send the image without the checks here (to test the firmware's own)")
    ap.add_argument("--compress", choices=["auto", "always", "never"], default="auto",
                    help="send the image compressed (OSRFUPD2) or plain (OSRFUPD1); auto: plain, and "
                         "compressed if the rack refuses it plain (TOOBIG: OCRAM2 staging only)")
    ap.add_argument("--stop-after", type=int, metavar="BYTES",
                    help="send only the header and this many bytes of the image, then quit (to test "
                         "the firmware's inactivity timeout)")
    ap.add_argument("--api", metavar="HOST",
                    help="confirm the staged update through the rack's control API at HOST (address or "
                         "name) instead of waiting for someone to confirm it")
    ap.add_argument("--confirm-password", metavar="PW",
                    help="the rack's API password, for --api (when one is set it locks the whole API, "
                         "reads included); default: OSRF_API_PASSWORD from the environment")
    a = ap.parse_args()
    if a.confirm_password is not None and not a.api:
        ap.error("--confirm-password needs --api HOST (the rack's address on the network)")
    if a.confirm_password is None and a.api:
        a.confirm_password = os.environ.get("OSRF_API_PASSWORD")

    if a.sdp:
        # no confirmation for this one: it is the recovery path, and it stops the audio at once
        s = serial.Serial(a.port, 134, timeout=0.2)
        time.sleep(0.5)
        s.close()
        print("asked for the serial downloader; it enumerates as USB 1fc9:013d (NXP SDP, HID); "
              "the rack's audio stopped")
        return
    if not a.image:
        ap.error("an image, or --sdp")

    img = open(a.image, "rb").read()
    if not a.no_host_check:
        try:
            check_image(img)
        except Rejected as e:
            raise SystemExit(f"{a.image}: not an RT1176 VisionCB image for this updater: {e}; nothing sent")
    print(f"{a.image}: {len(img)} bytes, CRC-32 {zlib.crc32(img):#010x}")
    if not send_image(a.port, img, a.stop_after, a.compress, host_check=not a.no_host_check,
                      api=a.api, password=a.confirm_password):
        return
    wait_reboot(a.port)
    if a.log:
        # seen 2026-10-15 on macOS: right after an update the first lines of the new image's log
        # (the boot lines) were missing here in each try
        s = serial.Serial(a.port, 115200, timeout=0.1)
        raw = bytearray()
        end = time.time() + 5
        while time.time() < end:
            raw += s.read(4096)
        s.close()
        p = subprocess.run(["defmt-print", "-e", a.log], input=bytes(raw), capture_output=True)
        sys.stdout.write(p.stdout.decode(errors="replace"))


if __name__ == "__main__":
    main()
