#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests for tools/rt1176_panel_update.py (no port opened: the rack is simulated).

    python3 tools/test_rt1176_panel_update.py
    PANEL_OSP=target/pico-panel/pico2/panel.osp python3 tools/test_rt1176_panel_update.py

With PANEL_OSP a built package is checked too; without it that test is skipped.
"""
import itertools
import os
import struct
import sys
import unittest
import zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import package_pico_panel as pkg  # noqa: E402
import rt1176_panel_update as u  # noqa: E402


def app(n=4352, board=2, seed=5):
    b = bytearray([seed]) * n
    b[0:4] = struct.pack("<I", 0x2004_0000)
    b[4:8] = struct.pack("<I", u.BASE + u.APP + 129)
    return bytes(b)


def frame(text):
    return b"\x00OSRF:" + text.encode() + b"\x00"


class FakeRack:
    """The M7's framing (osrf-rt1176-ipc panel::Receiver) and a scripted M4 outcome."""

    def __init__(self, outcome="PANEL OK", first=None):
        self.out = bytearray(b"\x01\x02defmt noise")
        self.header = bytearray()
        self.data = None
        self.len = 0
        self.outcome = outcome
        self.first = first

    def write(self, b):
        if self.data is None:
            self.header += b
            assert self.header[:8] == u.MAGIC
            if len(self.header) >= 16:
                self.len, self.crc = struct.unpack_from("<II", self.header, 8)
                self.header = bytearray()
                if self.first:
                    self.out += frame(self.first)
                    self.first = None
                    return
                self.data = bytearray()
                self.out += frame("PANEL READY")
        else:
            self.data += b
            if len(self.data) == self.len:
                crc = zlib.crc32(self.data)
                self.out += frame(f"PANEL RECEIVED {crc:08x}") + frame("PANEL PAUSED")
                self.out += b"\x00\x05log" + frame("PANEL CHECK 00000400 %08x" % self.len)
                self.out += frame("PANEL SEND 00004000 00010000") + frame(self.outcome)
                self.out += frame("PANEL RESET")

    def flush(self):
        pass

    def read(self, n):
        b, self.out = bytes(self.out[:n]), self.out[n:]
        return b


class ConfirmingRack(FakeRack):
    """A default-build rack (FU16): the package checked, then PANEL WAITING until it is confirmed
    (`confirm`), or `end` (CANCELLED, EXPIRED, REPLACED, or NOCONFIRM instead of WAITING)."""

    def __init__(self, end=None, **kw):
        super().__init__(**kw)
        self.end = end
        self.confirmed = []

    def write(self, b):
        complete = self.data is not None and len(self.data) + len(b) == self.len
        if not complete:
            return super().write(b)
        self.data += b
        self.out += frame(f"PANEL RECEIVED {zlib.crc32(self.data):08x}")
        if self.end == "PANEL NOCONFIRM":
            self.out += frame(self.end)
            return
        self.out += frame("PANEL WAITING 0000012c")
        if self.end:
            self.out += b"\x00\x07log" + frame(self.end)

    def confirm(self, crc):
        self.confirmed.append(crc)
        self.out += frame("PANEL CONFIRMED") + frame("PANEL PAUSED") + frame(self.outcome) + frame("PANEL RESET")


def clock():
    c = itertools.count()
    return lambda: next(c) * 0.01


class Tests(unittest.TestCase):
    def test_packages_from_the_packager_pass_and_damage_is_refused(self):
        for name, board in u.BOARDS.items():
            osp = pkg.package(app(board=board), board)
            self.assertEqual(u.check_package(osp, name), (board, 4352))
        osp = bytearray(pkg.package(app(), 2))
        with self.assertRaisesRegex(u.Bad, "not pico"):
            u.check_package(bytes(osp), "pico")
        for at, why in [(0, "header"), (20, "CRC-32"), (64 + 100, "CRC-32"), (64 + 4, "CRC-32")]:
            bad = bytearray(osp)
            bad[at] ^= 1
            with self.assertRaisesRegex(u.Bad, why):
                u.check_package(bytes(bad))
        with self.assertRaisesRegex(u.Bad, "file has"):
            u.check_package(bytes(osp[:-1]))
        with self.assertRaisesRegex(u.Bad, "shorter"):
            u.check_package(bytes(osp[:u.MIN_PACKAGE - 1]))
        big = pkg.package(app(n=u.MAX_PACKAGE), 2)
        with self.assertRaisesRegex(u.Bad, "512 KiB"):
            u.check_package(big)

    def test_wrong_vectors_are_refused_even_with_good_hashes(self):
        a = bytearray(app())
        a[4:8] = struct.pack("<I", u.BASE + 1)
        h = bytearray(pkg.package(app(), 2)[:64])
        h[16:20] = struct.pack("<I", len(a))
        import hashlib
        h[20:52] = hashlib.sha256(a).digest()
        h[52:56] = struct.pack("<I", zlib.crc32(a))
        h[60:64] = struct.pack("<I", zlib.crc32(h[:60]))
        with self.assertRaisesRegex(u.Bad, "vector"):
            u.check_package(bytes(h) + bytes(a))

    def test_send_against_a_simulated_rack(self):
        osp = pkg.package(app(n=70_000), 2)
        rack = FakeRack()
        shown = []
        self.assertTrue(u.send(rack, osp, 60, clock(), shown.append))
        self.assertEqual(bytes(rack.data), osp)
        self.assertIn("  rack: PANEL SEND 00004000 00010000", shown)

    def test_send_reports_failures_and_refusals(self):
        osp = pkg.package(app(), 2)
        with self.assertRaisesRegex(u.Bad, r"Bounds \(3\)"):
            u.send(FakeRack("PANEL ERR 00000007 00000003"), osp, 60, clock(), lambda _: None)
        with self.assertRaisesRegex(u.Bad, "M4 stopped"):
            u.send(FakeRack("PANEL ERR M4"), osp, 60, clock(), lambda _: None)
        with self.assertRaisesRegex(u.Bad, "rack image update"):
            u.send(FakeRack(first="PANEL REFUSED 00000002"), osp, 60, clock(), lambda _: None)
        silent = FakeRack(first="nothing")
        silent.out = bytearray()
        silent.first = None
        silent.write = lambda b: None
        with self.assertRaisesRegex(u.Bad, "fw-update"):
            u.send(silent, osp, 60, clock(), lambda _: None)

    def test_a_rack_that_waits_for_its_confirmation(self):
        osp = pkg.package(app(n=9_000), 2)
        crc = zlib.crc32(osp)
        # confirmed (here through the callback the API confirm uses): goes on to PANEL OK
        rack = ConfirmingRack()
        shown = []
        self.assertTrue(u.send(rack, osp, 600, clock(), shown.append, confirm=rack.confirm))
        self.assertEqual(rack.confirmed, [crc])
        self.assertTrue(any(u.WAITING_TEXT in line for line in shown), shown)
        # nobody confirms: each way it ends is reported, nothing installed
        for end, why in [("PANEL EXPIRED", "nobody confirmed"), ("PANEL CANCELLED", "cancelled"),
                         ("PANEL REPLACED", "newer transfer")]:
            with self.assertRaisesRegex(u.Bad, why):
                u.send(ConfirmingRack(end), osp, 600, clock(), lambda _: None)
        with self.assertRaisesRegex(u.Bad, "cannot confirm"):
            u.send(ConfirmingRack("PANEL NOCONFIRM"), osp, 600, clock(), lambda _: None)
        # a refusal by the rack's own check comes in place of RECEIVED
        r = FakeRack()

        def refuse(b):
            if r.data is not None and len(r.data) + len(b) == r.len:
                r.data += b
                r.out += frame("PANEL REFUSED 00000005")
                return
            FakeRack.write(r, b)
        r.write = refuse
        with self.assertRaisesRegex(u.Bad, "rack's checks"):
            u.send(r, osp, 600, clock(), lambda _: None)

    def test_stop_after_sends_only_part(self):
        osp = pkg.package(app(), 2)
        rack = FakeRack()
        self.assertFalse(u.send(rack, osp, 60, clock(), lambda _: None, stop_after=100))
        self.assertEqual(bytes(rack.data), osp[:100])

    @unittest.skipUnless(os.environ.get("PANEL_OSP"), "PANEL_OSP not set")
    def test_built_package(self):
        osp = open(os.environ["PANEL_OSP"], "rb").read()
        board, length = u.check_package(osp)
        self.assertEqual(length + 64, len(osp))


if __name__ == "__main__":
    unittest.main()
