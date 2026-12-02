#!/usr/bin/env python3
"""Tests for tools/rt1176_update.py's image checks (the host side of boards/rt1176/src/image.rs,
whose own tests run with `rustc --edition 2021 --test boards/rt1176/src/image.rs`).

    python3 tools/test_rt1176_update.py
    RT1176_BIN=audio_rt1176.bin TEENSY_HEX=boards/teensy41/blink_usb_log.hex python3 tools/test_rt1176_update.py

With RT1176_BIN (built images, `rust-objcopy -O binary`, ':'-separated) and TEENSY_HEX (any Teensy 4.x .hex) the
real files are checked too; without them those tests are skipped.
"""
import json
import os
import struct
import sys
import unittest
import zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rt1176_update as u  # noqa: E402


def put(img, at, v):
    img[at:at + 4] = struct.pack("<I", v)


def good(length=0x8000):
    """A minimal image laid out as imxrt-rt lays ours out (as image.rs's tests)."""
    img = bytearray(b"\xff" * length)
    f = u.FCB_OFFSET
    img[f:f + 4] = b"FCFB"
    put(img, f + 4, 0x5601_0000)
    img[f + 0x44] = 1
    put(img, f + 0x50, u.FLASH_BYTES)
    for o in (0x54, 0x58, 0x5C):
        put(img, f + o, 0)
    put(img, f + 0x1C0, 256)
    put(img, f + 0x1C4, 4096)
    img[u.TAG_OFFSET:u.TAG_OFFSET + 32] = u.make_tag(u.BOARD, length)
    for k, w in enumerate([0x4020_00D1, 0x3000_2000, 0, 0, 0x3000_1020, 0x3000_1000, 0, 0]):
        put(img, u.IVT_OFFSET + 4 * k, w)
    put(img, 0x1020, u.FLASH_BASE)
    put(img, 0x1024, length - 0x30)
    put(img, 0x1028, 0)
    put(img, 0x2000, 0x2000_8000)
    put(img, 0x2004, 0x3000_1031)
    return img


def ihex_to_bin(path):
    """A flat binary from the lowest address of an Intel hex file (types 00, 01, 04)."""
    data, base = {}, 0
    for line in open(path):
        line = line.strip()
        if not line.startswith(":"):
            continue
        rec = bytes.fromhex(line[1:])
        n, addr, typ = rec[0], (rec[1] << 8) | rec[2], rec[3]
        if typ == 0:
            for i, b in enumerate(rec[4:4 + n]):
                data[base + addr + i] = b
        elif typ == 4:
            base = ((rec[4] << 8) | rec[5]) << 16
        elif typ == 1:
            break
    lo, hi = min(data), max(data)
    out = bytearray(b"\xff" * (hi - lo + 1))
    for a, b in data.items():
        out[a - lo] = b
    return bytes(out)


class Pack(unittest.TestCase):
    def test_small_plain_by_default(self):
        img = bytes(good())
        header, payload, compressed = u.pack(img)
        self.assertFalse(compressed)
        self.assertEqual(header, u.MAGIC + struct.pack("<II", len(img), zlib.crc32(img)))
        self.assertIs(payload, img)

    def test_compressed_header_and_stream(self):
        img = bytes(good(0x9000))
        header, z, compressed = u.pack(img, "always")
        self.assertTrue(compressed)
        self.assertEqual(len(header), 24)
        magic, zlen, zcrc, length, crc = struct.unpack("<8sIIII", header)
        self.assertEqual((magic, zlen, zcrc, length, crc), (u.MAGIC2, len(z), zlib.crc32(z), len(img), zlib.crc32(img)))
        # a raw deflate stream (no zlib header), as the firmware's inflater takes it
        self.assertEqual(zlib.decompress(z, -15), img)
        with self.assertRaises(zlib.error):
            zlib.decompress(z)

    def test_auto_is_plain(self):
        # plain first at any size (an SDRAM-staging rack takes it); send_image falls back to
        # compressed on TOOBIG (Confirm.test_ocram_only_rack_gets_it_compressed)
        at = bytes(good(u.STAGE_BYTES))
        self.assertFalse(u.pack(at)[2])
        over = bytes(good(u.STAGE_BYTES + 4096))
        self.assertFalse(u.pack(over)[2])
        self.assertFalse(u.pack(over, "never")[2])
        self.assertTrue(u.pack(over, "always")[2])

    def test_describe_compressed_refusal(self):
        self.assertIn("CRC-32", u.describe_refusal("REFUSED 000a0004"))
        self.assertIn("cut short", u.describe_refusal("REFUSED 000a0001"))

    @unittest.skipUnless(os.environ.get("RT1176_BIN"), "RT1176_BIN not set")
    def test_real_images_compress(self):
        for path in os.environ["RT1176_BIN"].split(":"):
            img = open(path, "rb").read()
            header, z, _ = u.pack(img, "always")
            self.assertLessEqual(len(z), u.STAGE_Z_BYTES, path)
            self.assertEqual(zlib.decompress(z, -15), img)


class Checks(unittest.TestCase):
    def rejects(self, img, code):
        with self.assertRaises(u.Rejected) as c:
            u.check_image(bytes(img))
        self.assertEqual(c.exception.code, code)

    def test_good(self):
        u.check_image(bytes(good()))

    def test_teensy_layout(self):
        img = bytearray(b"\xd4" * 0x8000)
        img[0:4] = b"FCFB"
        for k, w in enumerate([0x4020_00D1, 0x6000_2000, 0, 0, 0x6000_1020, 0x6000_1000, 0, 0]):
            put(img, u.IVT_OFFSET + 4 * k, w)
        self.rejects(img, 2)
        # with a good FCB at 0x400 too (the case the old FCFB/0xD1 check let through)
        img[0x400:0x600] = good()[0x400:0x600]
        self.rejects(img, 11)

    def test_truncated(self):
        img = good()
        self.rejects(img[:0x1800], 1)
        self.rejects(img[:0x4000], 21)
        self.rejects(img[:-0x10], 31)

    def test_fcb_fields(self):
        for off, v, code in [(0x1C4, 0x1_0000, 7), (0x1C0, 512, 6), (0x50, 8 << 20, 5), (0x58, 16 << 20, 5),
                             (4, 0x5602_0000, 3)]:
            img = good()
            put(img, u.FCB_OFFSET + off, v)
            self.rejects(img, code)
        img = good()
        img[u.FCB_OFFSET + 0x44] = 2
        self.rejects(img, 4)

    def test_ivt(self):
        for off, v, code in [(0x1000, 0x4120_00D2, 10), (0x1000, 0x5020_00D1, 10), (0x1014, 0x3000_1004, 11),
                             (0x1004, 0x6000_2000, 12), (0x1004, 0x3000_8000, 12), (0x1010, 0x2000_0000, 13),
                             (0x100C, 0x6000_1030, 14), (0x1018, 0x40, 15), (0x2004, 0x6000_1031, 16),
                             (0x2000, 0x6000_0000, 16), (0x1020, 0x6000_0000, 20), (0x1024, 0x1000, 21),
                             (0x1024, 0x9000, 21), (0x1028, 1, 22)]:
            img = good()
            put(img, off, v)
            self.rejects(img, code)

    def test_tag(self):
        img = good()
        img[u.TAG_OFFSET] = ord("X")
        self.rejects(img, 30)
        img = good()
        img[u.TAG_OFFSET + 28] ^= 1
        self.rejects(img, 30)
        with self.assertRaises(u.Rejected) as c:
            u.check_image(bytes(good()), board=b"rt1176-mainboard")
        self.assertEqual(c.exception.code, 32)

    def test_factory_fcb(self):
        fcb = bytearray(good()[0x400:0x600])
        put(fcb, 4, 0x5601_0400)
        put(fcb, 0x1C4, 0x1_0000)
        with self.assertRaises(u.Rejected) as c:
            u.check_fcb(bytes(fcb))
        self.assertEqual(c.exception.code, 7)

    def test_describe_refusal(self):
        self.assertIn("image tag length", u.describe_refusal("REFUSED 0002001f"))
        self.assertIn("booted with", u.describe_refusal("REFUSED 00090007"))

    @unittest.skipUnless(os.environ.get("RT1176_BIN"), "RT1176_BIN not set")
    def test_real_rt1176_image(self):
        for path in os.environ["RT1176_BIN"].split(":"):
            img = open(path, "rb").read()
            u.check_image(img)
            self.rejects(img[:len(img) // 2], 21)
            self.rejects(img[:-4], 31)

    @unittest.skipUnless(os.environ.get("TEENSY_HEX"), "TEENSY_HEX not set")
    def test_real_teensy_image(self):
        img = ihex_to_bin(os.environ["TEENSY_HEX"])
        with self.assertRaises(u.Rejected):
            u.check_image(img)


def frame(text):
    return b"\x00OSRF:" + text.encode() + b"\x00"


class FakeRack:
    """The rack's log port: READY to the header, RECEIVED once the image is in, then (a default
    VisionCB rack build, FU16) WAITING until `confirm()`, or FLASH OK at once (`waits=False`:
    unattended-update, the bring-up app, older firmware)."""

    def __init__(self, waits=True, end=None, plain_max=None):
        self.out = bytearray(b"\x02defmt")
        self.got = bytearray()
        self.need = None
        self.waits, self.end = waits, end
        # a rack staging in OCRAM2 only (u.STAGE_BYTES): TOOBIG to a bigger plain header
        self.plain_max = plain_max

    def reset_input_buffer(self):
        pass

    def flush(self):
        pass

    def close(self):
        pass

    def write(self, b):
        self.got += b
        if self.need is None and len(self.got) >= 16:
            magic = bytes(self.got[:8])
            n = struct.unpack_from("<I", self.got, 8)[0]
            if magic == u.MAGIC and self.plain_max is not None and n > self.plain_max:
                del self.got[:16]
                self.out += frame("TOOBIG")
                return
            self.need = (24 if magic == u.MAGIC2 else 16) + n
            self.out += frame("READY")
        if self.need is not None and len(self.got) == self.need:
            self.crc = zlib.crc32(bytes(self.got[24 if self.got[:8] == u.MAGIC2 else 16:]))
            self.out += frame("RECEIVED")
            if not self.waits:
                self.flash()
            elif self.end == "NOCONFIRM":
                self.out += frame("NOCONFIRM")
            else:
                self.out += frame("WAITING 0000012c")
                if self.end:
                    self.out += frame(self.end)

    def confirm(self):
        self.out += frame("CONFIRMED")
        self.flash()

    def flash(self):
        self.out += frame(f"FLASH OK {self.image_crc:08x}")

    def read(self, n):
        b, self.out = bytes(self.out[:n]), self.out[n:]
        return b


class Confirm(unittest.TestCase):
    """The rack waiting for a confirmation (FU16), through a simulated port and API."""

    def setUp(self):
        self.open_port = u.open_port
        self.api_confirm = u.api_confirm

    def tearDown(self):
        u.open_port = self.open_port
        u.api_confirm = self.api_confirm

    def run_send(self, rack, img, api=None, password=None):
        rack.image_crc = zlib.crc32(img)
        u.open_port = lambda port: rack
        return u.send_image("/dev/fake", img, api=api, password=password)

    def test_waits_and_goes_on_once_confirmed_through_the_api(self):
        img = good()
        rack = FakeRack()
        calls = []

        def api_confirm(host, crc, password=None):
            calls.append((host, crc, password))
            rack.confirm()
        u.api_confirm = api_confirm
        self.assertTrue(self.run_send(rack, img, api="rack.local", password="pw"))
        self.assertEqual(calls, [("rack.local", zlib.crc32(img), "pw")])

    def test_sdram_rack_takes_a_big_image_plain(self):
        img = good(u.STAGE_BYTES + 4096)
        rack = FakeRack(waits=False)
        self.assertTrue(self.run_send(rack, img))
        self.assertEqual(bytes(rack.got[:8]), u.MAGIC)
        self.assertEqual(len(rack.got), 16 + len(img))

    def test_ocram_only_rack_gets_it_compressed(self):
        img = good(u.STAGE_BYTES + 4096)
        rack = FakeRack(plain_max=u.STAGE_BYTES)
        crcs = []

        def api_confirm(host, crc, password=None):
            crcs.append(crc)
            rack.confirm()
        u.api_confirm = api_confirm
        self.assertTrue(self.run_send(rack, img, api="rack.local"))
        self.assertEqual(bytes(rack.got[:8]), u.MAGIC2)
        # the API confirm names the compressed stream it staged
        self.assertEqual(crcs, [zlib.crc32(bytes(rack.got[24:]))])

    def test_ocram_only_rack_and_too_big_even_compressed(self):
        img = bytearray(good(u.STAGE_Z_BYTES + 64 * 1024))
        # incompressible filler past the boot header, the tag's length kept
        import random
        rnd = random.Random(1)
        img[u.HEADER_BYTES:] = bytes(rnd.getrandbits(8) for _ in range(len(img) - u.HEADER_BYTES))
        rack = FakeRack(plain_max=u.STAGE_BYTES)
        with self.assertRaises(SystemExit) as e:
            self.run_send(rack, bytes(img))
        self.assertIn("OCRAM2 only", str(e.exception))
        self.assertEqual(len(rack.got), 0)

    def test_old_and_unattended_racks_write_at_once(self):
        u.api_confirm = lambda *a, **k: self.fail("no confirmation asked for")
        self.assertTrue(self.run_send(FakeRack(waits=False), good()))

    def test_each_way_a_waiting_update_ends_unwritten(self):
        for end, why in [("CANCELLED", "cancelled"), ("EXPIRED", "nobody confirmed"),
                         ("REPLACED", "newer transfer"), ("NOCONFIRM", "cannot confirm")]:
            with self.assertRaisesRegex(SystemExit, why):
                self.run_send(FakeRack(end=end), good())

    def test_api_confirm_names_the_update_it_sent(self):
        import io
        import urllib.error
        sent = []

        def urlopen(staged, code=None):
            def call(req, timeout):
                sent.append((req.get_method(), req.full_url, req.get_header("Authorization")))
                if req.get_method() == "GET":
                    return io.BytesIO(json.dumps({"staged": staged}).encode())
                if code:
                    raise urllib.error.HTTPError(req.full_url, code, "no", {}, io.BytesIO(
                        json.dumps({"error": {"code": "unauthorized", "message": "wrong password"}}).encode()))
                return io.BytesIO(b"{}")
            return call
        staged = {"id": 7, "component": "main", "state": "waiting", "crc": "0000abcd", "bytes": 1, "expires_in_s": 200}
        self.assertEqual(u.api_confirm("10.0.0.5", 0xABCD, "pw", urlopen(staged), show=lambda _: None), 7)
        self.assertEqual(sent[-1], ("POST", "http://10.0.0.5/api/v1/update/confirm?confirm=1&id=7", "Bearer pw"))
        # the read carries it too (a set password locks reads, C10)
        self.assertEqual(sent[0], ("GET", "http://10.0.0.5/api/v1/update", "Bearer pw"))
        # another update waiting there: not confirmed
        sent.clear()
        with self.assertRaisesRegex(SystemExit, "not this one"):
            u.api_confirm("10.0.0.5", 0x1234, None, urlopen(staged))
        self.assertEqual([m for m, _, _ in sent], ["GET"])
        with self.assertRaisesRegex(SystemExit, "no update waiting"):
            u.api_confirm("10.0.0.5", 0xABCD, None, urlopen(None))
        with self.assertRaisesRegex(SystemExit, "401 wrong password.*--confirm-password"):
            u.api_confirm("10.0.0.5", 0xABCD, None, urlopen(staged, 401))

    def test_api_confirm_without_the_password_on_a_locked_api(self):
        import io
        import urllib.error

        def urlopen(req, timeout):
            raise urllib.error.HTTPError(req.full_url, 401, "no", {}, io.BytesIO(
                json.dumps({"error": {"code": "unauthorized", "message": "this rack's API needs its password"}}).encode()))
        with self.assertRaisesRegex(SystemExit, "refused GET /api/v1/update: 401.*OSRF_API_PASSWORD"):
            u.api_confirm("10.0.0.5", 0xABCD, None, urlopen)


if __name__ == "__main__":
    unittest.main()
