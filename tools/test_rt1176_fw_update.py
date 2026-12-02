#!/usr/bin/env python3
"""Tests for tools/rt1176_fw_update.py: the bundle format and the order jobs are applied in.

    python3 tools/test_rt1176_fw_update.py

No hardware: the transfers are replaced by recorders (each transfer tool has its own tests).
"""
import io
import json
import os
import sys
import unittest
import zipfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import package_pico_panel as pkg  # noqa: E402
import rt1176_fw_update as fw  # noqa: E402
import test_rt1176_panel_update as tp  # noqa: E402
import test_rt1176_update as tu  # noqa: E402

MAIN = bytes(tu.good())
PANEL = pkg.package(tp.app(), 2)


def bundle(main=MAIN, panel=PANEL):
    parts = []
    if panel is not None:
        parts.append(("panel", "pico2", "panel.osp", panel))
    if main is not None:
        parts.append(("main", fw.RACK_BOARD, "rack.bin", main))
    return fw.make_bundle(parts, "test-1", created="2026-10-23T00:00:00+00:00")


def rezip(raw, edit):
    """`raw` with its entries passed through `edit(name, data) -> [(name, data)]`."""
    z = zipfile.ZipFile(io.BytesIO(raw))
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_STORED) as w:
        for n in z.namelist():
            for name, data in edit(n, z.read(n)):
                w.writestr(name, data)
    return out.getvalue()


def manifest_edit(change):
    def edit(n, data):
        if n == fw.MANIFEST:
            m = json.loads(data)
            change(m)
            data = json.dumps(m).encode()
        return [(n, data)]
    return edit


class Recorder:
    def __init__(self, fail=None):
        self.calls, self.fail = [], fail

    def main(self, port, data):
        self.calls.append(("main", len(data)))
        return self.fail != "main"

    def panel(self, port, data):
        self.calls.append(("panel", len(data)))
        if self.fail == "panel-bad":
            raise fw.panel.Bad("PANEL ERR 5")
        return self.fail != "panel"

    def reboot(self, port):
        self.calls.append(("reboot",))

    def run(self, jobs):
        fw.apply("/dev/null", jobs, self.main, self.panel, self.reboot, show=lambda _: None)


class Bundle(unittest.TestCase):
    def test_roundtrip_and_order(self):
        m, jobs, signer = fw.read_bundle(bundle())
        self.assertIsNone(signer)
        self.assertEqual(m["bundle_version"], "test-1")
        # parts first, the main image last, whatever order they were given in
        self.assertEqual([j[0] for j in jobs], ["panel", "main"])
        self.assertEqual(jobs[0][2], PANEL)
        self.assertEqual(jobs[1][2], MAIN)
        raw = fw.make_bundle([("main", fw.RACK_BOARD, "rack.bin", MAIN),
                              ("panel", "pico2", "panel.osp", PANEL)], "x")
        self.assertEqual([j[0] for j in fw.read_bundle(raw)[1]], ["panel", "main"])

    def test_single_component_bundles(self):
        self.assertEqual([j[0] for j in fw.read_bundle(bundle(panel=None))[1]], ["main"])
        self.assertEqual([j[0] for j in fw.read_bundle(bundle(main=None))[1]], ["panel"])

    def test_make_refuses(self):
        with self.assertRaisesRegex(fw.Bad, "empty"):
            fw.make_bundle([], "x")
        with self.assertRaisesRegex(fw.Bad, "two main"):
            fw.make_bundle([("main", fw.RACK_BOARD, "a.bin", MAIN), ("main", fw.RACK_BOARD, "b.bin", MAIN)], "x")
        with self.assertRaisesRegex(fw.Bad, "unknown component"):
            fw.make_bundle([("radio", "fg23", "r.gbl", b"x" * 300)], "x")
        with self.assertRaisesRegex(fw.Bad, "main image"):
            fw.make_bundle([("main", fw.RACK_BOARD, "a.bin", b"\xff" * 0x8000)], "x")
        with self.assertRaisesRegex(fw.Bad, "panel package"):
            fw.make_bundle([("panel", "pico", "p.osp", PANEL)], "x")    # a Pico 2 package as a Pico's
        with self.assertRaisesRegex(fw.Bad, "file name"):
            fw.make_bundle([("panel", "pico2", fw.MANIFEST, PANEL)], "x")

    def test_read_refuses_damage(self):
        raw = bundle()
        flipped = rezip(raw, lambda n, d: [(n, d[:100] + bytes([d[100] ^ 1]) + d[101:] if n == "rack.bin" else d)])
        with self.assertRaisesRegex(fw.Bad, "SHA-256"):
            fw.read_bundle(flipped)
        extra = rezip(raw, lambda n, d: [(n, d)] + ([("extra.bin", b"x")] if n == fw.MANIFEST else []))
        with self.assertRaisesRegex(fw.Bad, "does not name"):
            fw.read_bundle(extra)
        missing = rezip(raw, lambda n, d: [] if n == "panel.osp" else [(n, d)])
        with self.assertRaisesRegex(fw.Bad, "not in the bundle"):
            fw.read_bundle(missing)
        with self.assertRaisesRegex(fw.Bad, "format"):
            fw.read_bundle(rezip(raw, manifest_edit(lambda m: m.update(format_version=3))))
        with self.assertRaisesRegex(fw.Bad, "rack"):
            fw.read_bundle(rezip(raw, manifest_edit(lambda m: m.update(rack_board="teensy41"))))
        with self.assertRaisesRegex(fw.Bad, "two main"):
            fw.read_bundle(rezip(raw, manifest_edit(
                lambda m: m["components"].append(dict(m["components"][1])))))
        with self.assertRaisesRegex(fw.Bad, "not a firmware bundle"):
            fw.read_bundle(b"PK not really")
        with self.assertRaisesRegex(fw.Bad, "not a firmware bundle"):
            fw.read_bundle(rezip(raw, lambda n, d: [] if n == fw.MANIFEST else [(n, d)]))


SEED = bytes(range(32))
OTHER = bytes(range(1, 33))


def signed(seed=SEED, **kw):
    parts = [("panel", "pico2", "panel.osp", PANEL), ("main", fw.RACK_BOARD, "rack.bin", MAIN)]
    return fw.make_bundle(parts, "test-2", created="2026-10-23T00:00:00+00:00", sign_with=seed)


def public(seed):
    import nacl.signing
    return bytes(nacl.signing.SigningKey(seed).verify_key)


class Signing(unittest.TestCase):
    def test_signed_bundle_names_its_signer(self):
        m, jobs, signer = fw.read_bundle(signed())
        self.assertEqual(signer, public(SEED))
        self.assertEqual([j[0] for j in jobs], ["panel", "main"])
        self.assertRegex(fw.fingerprint(signer), r"^[0-9A-F]{4}(-[0-9A-F]{4}){3}$")
        self.assertNotEqual(fw.fingerprint(public(SEED)), fw.fingerprint(public(OTHER)))

    def test_any_manifest_change_breaks_the_signature(self):
        raw = signed()
        with self.assertRaisesRegex(fw.Bad, "does not verify"):
            fw.read_bundle(rezip(raw, manifest_edit(lambda m: m.update(bundle_version="test-3"))))
        # a component swapped together with its manifest entry is a manifest change too
        def swap(m):
            m["components"][1]["sha256"] = "0" * 64
        with self.assertRaisesRegex(fw.Bad, "does not verify"):
            fw.read_bundle(rezip(raw, manifest_edit(swap)))
        # a component changed under an unchanged manifest fails its hash
        with self.assertRaisesRegex(fw.Bad, "SHA-256"):
            fw.read_bundle(rezip(raw, lambda n, d: [(n, d[:-1] + bytes([d[-1] ^ 1]) if n == "rack.bin" else d)]))

    def test_signature_file_checks(self):
        raw = signed()
        def resign(edit):
            def f(n, d):
                if n == fw.SIGNATURE:
                    sig = json.loads(d)
                    edit(sig)
                    d = json.dumps(sig).encode()
                return [(n, d)]
            return f
        with self.assertRaisesRegex(fw.Bad, "key id"):
            fw.read_bundle(rezip(raw, resign(lambda s: s.update(key_id="00" * 8))))
        with self.assertRaisesRegex(fw.Bad, "does not verify"):
            fw.read_bundle(rezip(raw, resign(lambda s: s.update(
                public_key=public(OTHER).hex(), key_id=fw.key_id(public(OTHER)).hex()))))
        with self.assertRaisesRegex(fw.Bad, "malformed"):
            fw.read_bundle(rezip(raw, resign(lambda s: s.update(signature="zz"))))
        # a version 1 manifest may not carry a signature
        v1 = rezip(signed(), manifest_edit(lambda m: m.update(format_version=1)))
        with self.assertRaisesRegex(fw.Bad, "version 1"):
            fw.read_bundle(v1)

    def test_unsigned_version_1_bundles_still_read(self):
        old = rezip(bundle(), manifest_edit(lambda m: m.update(format_version=1)))
        self.assertIsNone(fw.read_bundle(old)[2])


class Apply(unittest.TestCase):
    def test_parts_first_each_followed_by_the_reboot(self):
        r = Recorder()
        r.run(fw.read_bundle(bundle())[1])
        self.assertEqual(r.calls, [("panel", len(PANEL)), ("reboot",), ("main", len(MAIN)), ("reboot",)])

    def test_a_failed_part_stops_before_the_main_image(self):
        for fail in ("panel", "panel-bad"):
            r = Recorder(fail=fail)
            with self.assertRaisesRegex(SystemExit, "not sent: main"):
                r.run(fw.read_bundle(bundle())[1])
            self.assertEqual(r.calls, [("panel", len(PANEL))], fail)

    def test_a_failed_main_image(self):
        r = Recorder(fail="main")
        with self.assertRaisesRegex(SystemExit, "not sent: nothing"):
            r.run(fw.read_bundle(bundle(panel=None))[1])
        self.assertEqual(r.calls, [("main", len(MAIN))])


if __name__ == "__main__":
    unittest.main()
