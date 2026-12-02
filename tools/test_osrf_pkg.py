#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Host tests for tools/osrf_pkg.py (no hardware).  `--write-fixture PATH` writes the package
the Rust parser's test reads (core/fw_package/src/fixture.osrfpkg): a fixed test seed and time,
so the file only changes when the layout does."""
import os
import struct
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import osrf_pkg as p  # noqa: E402

SEED = bytes([0x42] * 32)


def fixture():
    parts = [
        dict(kind="main", target=p.enc_board("rt1176-visioncb"), data=bytes(range(256)) * 40, version=(0, 1, 0, 9)),
        dict(kind="panel", target=p.enc_board("pico2"), data=b"panel" * 999, version=(0, 1, 0, 3), iface=(10, 11)),
        dict(kind="radio", target=p.enc_module(1, 0, 2), data=b"\x5a" * 300, version=(1, 2, 0, 0)),
    ]
    return p.make(parts, (0, 1, 0, 9), sign_seed=SEED, created=1_793_000_000)


def public(seed):
    import nacl.signing
    return bytes(nacl.signing.SigningKey(seed).verify_key)


class Package(unittest.TestCase):
    def test_round_trip_and_alignment(self):
        b = fixture()
        h, n = p.verify(b, [public(SEED)])
        self.assertEqual(n, 0)
        self.assertEqual([e["kind"] for e in h["entries"]], ["main", "panel", "radio"])
        self.assertTrue(all(e["offset"] % 4096 == 0 for e in h["entries"]))
        self.assertEqual(h["entries"][1]["version"], (0, 1, 0, 3))
        self.assertEqual(h["entries"][2]["target"], "type 0x0001 hw 0-2")
        self.assertEqual(len(b), h["entries"][-1]["offset"] + h["entries"][-1]["stored_len"])

    def test_untrusted_and_tampered(self):
        b = fixture()
        _, n = p.verify(b, [public(bytes(32))])
        self.assertIsNone(n)
        t = bytearray(b)
        t[64 + 2] ^= 1  # the package version, inside the signed manifest
        with self.assertRaises(p.Bad):
            p.verify(bytes(t), [public(SEED)])
        t = bytearray(b)
        t[-1] ^= 1  # the last payload's last byte
        with self.assertRaises(p.Bad):
            p.verify(bytes(t), [public(SEED)])
        with self.assertRaises(p.Bad):
            p.parse(b[:-1])

    def test_header_and_usb_framing(self):
        b = fixture()
        self.assertEqual(b[:8], b"OSRFPKG1")
        self.assertEqual(struct.unpack_from("<I", b, 60)[0], p.crc32(b[:60]))
        u = p.usb_header(b)
        self.assertEqual(len(u), 16)
        self.assertEqual(struct.unpack_from("<II", u, 8), (len(b), p.crc32(b)))

    def test_versions(self):
        self.assertEqual(p.parse_version("1.2.3"), (1, 2, 3, 0))
        self.assertEqual(p.parse_version("1.2.3+45"), (1, 2, 3, 45))
        with self.assertRaises(p.Bad):
            p.parse_version("1.2")

    def test_version_from_image(self):
        rec = p.VERSION_MAGIC + struct.pack("<HHHHI", 0, 1, 0, 0, 1234)
        img = b"\0" * 100 + rec + b"\xff" * 50
        self.assertEqual(p.image_version(img, "x"), (0, 1, 0, 1234))
        self.assertEqual(p.pick_version(img, None, "x", False), (0, 1, 0, 1234))
        self.assertEqual(p.pick_version(img, "0.1.0+1234", "x", False), (0, 1, 0, 1234))
        # a given version must be the image's own
        with self.assertRaises(p.Bad):
            p.pick_version(img, "0.1.0+3", "x", False)
        # none: refused, unless the version is given with --no-host-check (images from before)
        self.assertIsNone(p.image_version(b"\0" * 64, "x"))
        with self.assertRaises(p.Bad):
            p.pick_version(b"\0" * 64, None, "x", False)
        with self.assertRaises(p.Bad):
            p.pick_version(b"\0" * 64, "0.1.0+3", "x", False)
        self.assertEqual(p.pick_version(b"\0" * 64, "0.1.0+3", "x", True), (0, 1, 0, 3))
        # two records: ambiguous
        with self.assertRaises(p.Bad):
            p.image_version(img + rec, "x")

    def test_refusal_text(self):
        self.assertIn("untrusted_key", p.describe_pkg_refusal("PKG REFUSED 00000200"))
        self.assertIn("entry 1", p.describe_pkg_refusal("PKG REFUSED 00000501"))
        self.assertIn("wrong_board", p.describe_pkg_refusal("PKG REFUSED 00000600"))


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--write-fixture":
        with open(sys.argv[2], "wb") as f:
            f.write(fixture())
        print(f"{sys.argv[2]}: {len(fixture())} bytes")
    else:
        unittest.main()
