#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The VisionCB (RT1176) rack's firmware updater, host side: one tool for every component the
rack updates (docs/VISIONCB_FIRMWARE_UPDATER.md), and the bundle that carries several of them.

Components today: `main` (the rack image, `tools/rt1176_update.py`'s transfer) and `panel` (the
Pico panel's `.osp` package, `tools/rt1176_panel_update.py`'s transfer; the rack must be built
with `fw-update`).  Every job stops the rack's audio and ends with the rack resetting.  A
default VisionCB rack build waits for each job to be confirmed on its front panel or through
its control API first (audio running meanwhile; FU16): `send --api HOST [--confirm-password PW]`
confirms each one through the API, without it the tool waits for a person.

A bundle is a zip (stored, not compressed) holding `manifest.json` and the component files:

    {"format": "osrf-fw-bundle", "format_version": 1, "bundle_version": "...", "created": "...",
     "rack_board": "rt1176-visioncb",
     "components": [{"component": "panel", "board": "pico2", "file": "panel.osp",
                     "bytes": 70420, "sha256": "..."},
                    {"component": "main", "board": "rt1176-visioncb", "file": "rack.bin",
                     "bytes": 368764, "sha256": "..."}]}

A bundle may be signed (format version 2, updater doc section 7): `manifest.sig` holds an
Ed25519 signature over the exact bytes of `manifest.json` (which lists every file's length and
SHA-256), the signer's public key and its key id; the fingerprint is the key id as
XXXX-XXXX-XXXX-XXXX.  The rack does not verify signatures yet (the manifest job, FU11, is not built);
this tool checks them, and with --trusted whether the signer is one of the given keys.  Signing and
verifying need PyNaCl.  A bundle is checked whole before anything is sent: format, every file's length and SHA-256, no file the manifest does
not name, at most one component of each kind, and each component's own checks.  It is applied
parts first and the main image last (FU7); a part that fails stops the update before the main
image is written.

    tools/rt1176_fw_update.py keygen mykey                  writes mykey.key (private) and mykey.pub
    tools/rt1176_fw_update.py make-bundle out.osfw --version 2026.10.23 --main rack.bin --panel panel.osp:pico2 --sign mykey.key
    tools/rt1176_fw_update.py check out.osfw --trusted mykey.pub   (or a single rack.bin / panel.osp)
    tools/rt1176_fw_update.py fingerprint mykey.pub
    tools/rt1176_fw_update.py send /dev/cu.usbmodemXXXX out.osfw
    tools/rt1176_fw_update.py send /dev/cu.usbmodemXXXX --main rack.bin
    tools/rt1176_fw_update.py send /dev/cu.usbmodemXXXX --panel panel.osp:pico2
"""
import argparse
import datetime
import hashlib
import io
import json
import os
import sys
import zipfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rt1176_panel_update as panel  # noqa: E402
import rt1176_update as rack  # noqa: E402

FORMAT = "osrf-fw-bundle"
FORMAT_VERSION = 2                 # 2: may carry manifest.sig; version 1 bundles still read
READ_VERSIONS = (1, 2)
MANIFEST = "manifest.json"
SIGNATURE = "manifest.sig"
RACK_BOARD = rack.BOARD.decode()
KINDS = ("panel", "main")          # the order a bundle is applied in: parts first, main last


class Bad(Exception):
    pass


def key_id(public):
    """The first 8 bytes of SHA-256 of a 32-byte Ed25519 public key."""
    return hashlib.sha256(public).digest()[:8]


def fingerprint(public):
    """XXXX-XXXX-XXXX-XXXX: what the rack's panel shows when the key is enrolled (FU13)."""
    h = key_id(public).hex().upper()
    return "-".join(h[i:i + 4] for i in range(0, 16, 4))


def read_key(path, private):
    """A key file: 64 hex digits (the 32-byte seed for a .key, the public key for a .pub)."""
    try:
        raw = bytes.fromhex(open(path).read().strip())
    except ValueError:
        raw = b""
    if len(raw) != 32:
        raise Bad(f"{path}: not a {'private' if private else 'public'} key file (64 hex digits)")
    return raw


def keygen(prefix):
    """Write prefix.key (the private seed, mode 600) and prefix.pub; the public key's bytes."""
    import nacl.signing
    sk = nacl.signing.SigningKey.generate()
    fd = os.open(prefix + ".key", os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write(bytes(sk).hex() + "\n")
    public = bytes(sk.verify_key)
    with open(prefix + ".pub", "x") as f:
        f.write(public.hex() + "\n")
    return public


def sign(manifest_bytes, seed):
    import nacl.signing
    sk = nacl.signing.SigningKey(seed)
    public = bytes(sk.verify_key)
    return json.dumps({"key_id": key_id(public).hex(), "public_key": public.hex(),
                       "signature": sk.sign(manifest_bytes).signature.hex()}, indent=1) + "\n"


def verify(manifest_bytes, sig_bytes):
    """The signer's public key if `sig_bytes` is a valid signature over `manifest_bytes`."""
    import nacl.exceptions
    import nacl.signing
    try:
        sig = json.loads(sig_bytes)
        public = bytes.fromhex(sig["public_key"])
        if len(public) != 32 or bytes.fromhex(sig["key_id"]) != key_id(public):
            raise Bad(f"{SIGNATURE}: the key id does not match the public key")
        nacl.signing.VerifyKey(public).verify(manifest_bytes, bytes.fromhex(sig["signature"]))
    except (ValueError, KeyError, TypeError):
        raise Bad(f"{SIGNATURE}: malformed")
    except nacl.exceptions.BadSignatureError:
        raise Bad(f"{SIGNATURE}: the signature does not verify (manifest changed, or a wrong key)")
    return public


def check_component(kind, board, data):
    """A component's own checks (as its transfer tool does them); raises Bad."""
    if kind == "main":
        if board != RACK_BOARD:
            raise Bad(f"main image for board {board!r}, this rack is {RACK_BOARD!r}")
        try:
            rack.check_image(data)
        except rack.Rejected as e:
            raise Bad(f"main image: {e}")
    elif kind == "panel":
        if board not in panel.BOARDS:
            raise Bad(f"panel board {board!r}, expected one of {sorted(panel.BOARDS)}")
        try:
            panel.check_package(data, board)
        except panel.Bad as e:
            raise Bad(f"panel package: {e}")
    else:
        raise Bad(f"unknown component {kind!r} (this tool updates {', '.join(KINDS)})")


def make_bundle(parts, version, created=None, sign_with=None):
    """`parts`: [(kind, board, file name, bytes)].  The bundle's bytes; every part checked first.
    `sign_with`: a 32-byte Ed25519 seed to sign the manifest with (FU10)."""
    seen = set()
    components = []
    for kind, board, name, data in parts:
        if kind in seen:
            raise Bad(f"two {kind} components")
        seen.add(kind)
        if name in (MANIFEST, SIGNATURE) or "/" in name or not name:
            raise Bad(f"bad file name {name!r}")
        check_component(kind, board, data)
        components.append({"component": kind, "board": board, "file": name, "bytes": len(data),
                           "sha256": hashlib.sha256(data).hexdigest()})
    if not components:
        raise Bad("an empty bundle")
    if len({c["file"] for c in components}) != len(components):
        raise Bad("two components with the same file name")
    manifest = {"format": FORMAT, "format_version": FORMAT_VERSION, "bundle_version": version,
                "created": created or datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
                "rack_board": RACK_BOARD, "components": components}
    manifest_bytes = (json.dumps(manifest, indent=1) + "\n").encode()
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_STORED) as z:
        z.writestr(MANIFEST, manifest_bytes)
        if sign_with is not None:
            z.writestr(SIGNATURE, sign(manifest_bytes, sign_with))
        for (_, _, name, data) in parts:
            z.writestr(name, data)
    return out.getvalue()


def read_bundle(raw):
    """A bundle's manifest, [(kind, board, data)] in the order to apply them, and the signer's
    public key (None if unsigned); raises Bad, also on a signature that does not verify."""
    try:
        z = zipfile.ZipFile(io.BytesIO(raw))
        names = z.namelist()
        manifest_bytes = z.read(MANIFEST)
        manifest = json.loads(manifest_bytes)
    except (zipfile.BadZipFile, KeyError, ValueError) as e:
        raise Bad(f"not a firmware bundle: {e}")
    if manifest.get("format") != FORMAT or manifest.get("format_version") not in READ_VERSIONS:
        raise Bad(f"format {manifest.get('format')!r} version {manifest.get('format_version')!r}, "
                  f"this tool reads {FORMAT!r} versions {', '.join(map(str, READ_VERSIONS))}")
    signer = None
    if SIGNATURE in names:
        if manifest.get("format_version") < 2:
            raise Bad(f"a version 1 bundle cannot carry {SIGNATURE}")
        signer = verify(manifest_bytes, z.read(SIGNATURE))
    if manifest.get("rack_board") != RACK_BOARD:
        raise Bad(f"bundle for rack {manifest.get('rack_board')!r}, this rack is {RACK_BOARD!r}")
    components = manifest.get("components") or []
    if not components:
        raise Bad("an empty bundle")
    named = {c.get("file") for c in components}
    extra = set(names) - named - {MANIFEST, SIGNATURE}
    if extra:
        raise Bad(f"files the manifest does not name: {sorted(extra)}")
    if len(names) != len(set(names)):
        raise Bad("a file name appears twice in the zip")
    jobs = {}
    for c in components:
        kind, board, name = c.get("component"), c.get("board"), c.get("file")
        if kind in jobs:
            raise Bad(f"two {kind} components")
        if name not in names:
            raise Bad(f"{name!r} is in the manifest but not in the bundle")
        data = z.read(name)
        if len(data) != c.get("bytes") or hashlib.sha256(data).hexdigest() != c.get("sha256"):
            raise Bad(f"{name!r} does not match its length or SHA-256 in the manifest")
        check_component(kind, board, data)
        jobs[kind] = (kind, board, data)
    return manifest, [jobs[k] for k in KINDS if k in jobs], signer


def apply(port, jobs, send_main=None, send_panel=None, wait_reboot=None, show=print, api=None, password=None):
    """Send `jobs` [(kind, board, data)] in order, each followed by the rack's reboot.  Stops at
    the first failure (raises SystemExit or panel.Bad), so a failed part never lets the main
    image be written.  With `api` each job the rack holds for a confirmation is confirmed through
    its control API there (`password` when it has one).  The transfer functions are parameters
    for the tests."""
    if send_main is None:
        def send_main(port, data):
            return rack.send_image(port, data, api=api, password=password)
    wait_reboot = wait_reboot or rack.wait_reboot
    if send_panel is None:
        def send_panel(port, data):
            import serial
            confirm = (lambda crc: rack.api_confirm(api, crc, password)) if api else None
            with serial.Serial(port, 115200, timeout=0.05) as s:
                s.reset_input_buffer()
                return panel.send(s, data, confirm=confirm)
    for i, (kind, board, data) in enumerate(jobs, 1):
        show(f"[{i}/{len(jobs)}] {kind} ({board}, {len(data)} bytes)")
        try:
            ok = send_main(port, data) if kind == "main" else send_panel(port, data)
        except panel.Bad as e:
            later = ", ".join(k for k, _, _ in jobs[i:]) or "nothing"
            raise SystemExit(f"{kind}: {e}; stopped, not sent: {later}")
        if not ok:
            later = ", ".join(k for k, _, _ in jobs[i:]) or "nothing"
            raise SystemExit(f"{kind}: the rack did not confirm the job; stopped, not sent: {later}")
        wait_reboot(port)
    show("all components written; the rack runs the new firmware")


def parse_panel(arg):
    path, _, board = arg.partition(":")
    if board not in panel.BOARDS:
        raise SystemExit(f"--panel {arg}: give the board as FILE:{'|'.join(sorted(panel.BOARDS))}")
    return path, board


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    mk = sub.add_parser("make-bundle", help="pack components into a bundle")
    mk.add_argument("out")
    mk.add_argument("--version", required=True, help="the bundle's version string")
    mk.add_argument("--main", metavar="RACK.BIN")
    mk.add_argument("--panel", metavar="PANEL.OSP:BOARD")
    mk.add_argument("--sign", metavar="KEY.key", help="sign the manifest with this private key")
    kg = sub.add_parser("keygen", help="make a signing key pair: PREFIX.key (private) and PREFIX.pub")
    kg.add_argument("prefix")
    fp = sub.add_parser("fingerprint", help="a public key's fingerprint, as the rack's panel shows it")
    fp.add_argument("pub")
    ck = sub.add_parser("check", help="check a bundle, a rack image (.bin) or a panel package (.osp)")
    ck.add_argument("file")
    ck.add_argument("--board", choices=sorted(panel.BOARDS), help="for a single .osp")
    ck.add_argument("--trusted", nargs="*", default=[], metavar="KEY.pub",
                    help="public keys to accept as the bundle's signer")
    sd = sub.add_parser("send", help="update the rack")
    sd.add_argument("port")
    sd.add_argument("bundle", nargs="?")
    sd.add_argument("--main", metavar="RACK.BIN")
    sd.add_argument("--panel", metavar="PANEL.OSP:BOARD")
    sd.add_argument("--api", metavar="HOST",
                    help="confirm each job through the rack's control API at HOST instead of waiting for "
                         "someone to confirm it on the panel")
    sd.add_argument("--confirm-password", metavar="PW",
                    help="the rack's API password, for --api (reads need it too); default: OSRF_API_PASSWORD")
    a = ap.parse_args()
    if a.cmd == "send" and a.confirm_password is not None and not a.api:
        ap.error("--confirm-password needs --api HOST")
    if a.cmd == "send" and a.confirm_password is None and a.api:
        a.confirm_password = os.environ.get("OSRF_API_PASSWORD")

    try:
        if a.cmd == "make-bundle":
            parts = []
            if a.panel:
                path, board = parse_panel(a.panel)
                parts.append(("panel", board, os.path.basename(path), open(path, "rb").read()))
            if a.main:
                parts.append(("main", RACK_BOARD, os.path.basename(a.main), open(a.main, "rb").read()))
            seed = read_key(a.sign, True) if a.sign else None
            raw = make_bundle(parts, a.version, sign_with=seed)
            open(a.out, "wb").write(raw)
            signer = read_bundle(raw)[2]
            print(f"{a.out}: {len(raw)} bytes, {len(parts)} components, "
                  f"SHA-256 {hashlib.sha256(raw).hexdigest()}, "
                  + (f"signed by {fingerprint(signer)}" if signer else "unsigned"))
        elif a.cmd == "keygen":
            public = keygen(a.prefix)
            print(f"{a.prefix}.key (private: keep it safe) and {a.prefix}.pub, fingerprint {fingerprint(public)}")
        elif a.cmd == "fingerprint":
            print(fingerprint(read_key(a.pub, False)))
        elif a.cmd == "check":
            raw = open(a.file, "rb").read()
            if zipfile.is_zipfile(io.BytesIO(raw)):
                m, jobs, signer = read_bundle(raw)
                print(f"{a.file}: bundle {m['bundle_version']} ({m['created']}), applied in this order:")
                for kind, board, data in jobs:
                    print(f"  {kind} ({board}): {len(data)} bytes, OK")
                if signer is None:
                    print("  unsigned")
                else:
                    trusted = [read_key(k, False) for k in a.trusted]
                    print(f"  signed by {fingerprint(signer)}"
                          + ("" if not a.trusted else (", trusted" if signer in trusted else ", NOT one of the --trusted keys")))
                    if a.trusted and signer not in trusted:
                        raise SystemExit(1)
            elif a.file.endswith(".osp"):
                check_component("panel", a.board or "pico2", raw)
                print(f"{a.file}: panel package OK")
            else:
                check_component("main", RACK_BOARD, raw)
                print(f"{a.file}: rack image OK")
        else:
            if bool(a.bundle) == bool(a.main or a.panel):
                ap.error("send: a bundle, or --main and/or --panel")
            if a.bundle:
                _, jobs, _ = read_bundle(open(a.bundle, "rb").read())
            else:
                parts = []
                if a.panel:
                    path, board = parse_panel(a.panel)
                    parts.append(("panel", board, os.path.basename(path), open(path, "rb").read()))
                if a.main:
                    parts.append(("main", RACK_BOARD, os.path.basename(a.main), open(a.main, "rb").read()))
                _, jobs, _ = read_bundle(make_bundle(parts, "single"))
            apply(a.port, jobs, api=a.api, password=a.confirm_password)
    except (Bad, panel.Bad) as e:
        raise SystemExit(f"{e}; nothing sent" if a.cmd == "send" else str(e))


if __name__ == "__main__":
    main()
