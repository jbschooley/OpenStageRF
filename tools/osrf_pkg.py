#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The rack's signed one-file firmware package, `OSRFPKG1` (docs/FIRMWARE_UPDATE_PACKAGES.md §3,
§4, §9): build one, show one, check one, send one to a VisionCB rack over its USB log port.

The rack-side parser and check are `core/fw_package` (Rust); this tool writes the same layout
(the Rust tests read a package this tool made, `core/fw_package/src/fixture.osrfpkg`).  A package
carries a main image (the rack's flat image, as `rust-objcopy -O binary` writes it), a panel
`.osp`, and optionally radio, I/O module and pack images; the rack applies main and panel (phase
A) and checks and reports the others.  The manifest is signed with an Ed25519 key (PyNaCl): the
key files are `tools/rt1176_fw_update.py keygen`'s (64 hex digits: the seed in PREFIX.key, the
public key in PREFIX.pub).  The development key lives outside the repository, in
~/.osrf/signing/dev-ed25519.key (mode 600); its public half is compiled into the rack
(`core/fw_package/src/keys.rs`).

    tools/osrf_pkg.py make out.osrfpkg --main rack.bin --panel panel.osp --sign ~/.osrf/signing/dev-ed25519.key
    tools/osrf_pkg.py make out.osrfpkg --main rack.bin --panel panel.osp:pico2 \\
        --radio 0x0001:0-3:fg23.gbl:1.2.0 --pack teensy40-pack:pack.hex --sign KEY

The main and panel versions come from the images' own version records (build.rs stamps the
build: the git commit count, or OSRF_FW_BUILD / OSRF_PANEL_BUILD); --main-version and
--panel-version, if given, must equal them.
    tools/osrf_pkg.py inspect out.osrfpkg
    tools/osrf_pkg.py verify out.osrfpkg [--trusted KEY.pub ...]
    tools/osrf_pkg.py send /dev/cu.usbmodem1101 out.osrfpkg [--api HOST --confirm-password PW]
"""
import argparse
import hashlib
import os
import re
import struct
import sys
import time
import zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

MAGIC = b"OSRFPKG1"
FORMAT = 1
HEADER_BYTES = 64
PACKAGE_BYTES = 64
ENTRY_BYTES = 128
REQUIRE_BYTES = 32
SIG_BYTES = 72
ALIGN = 4096
BOARD_BYTES = 16
MAX_ENTRIES = 16
MAX_REQUIRES = 16
# the rack stages a package in its SDRAM (osrf-rt1176-ipc RACK_UPDATE_SDRAM_BYTES) less the NOR
# staging area's journal sector (docs §5: 8 MiB of staging)
MAX_TOTAL = 8 * 1024 * 1024 - 4096
RACK_BOARD = "rt1176-visioncb"
KINDS = {1: "main", 2: "panel", 3: "radio", 4: "io_module", 5: "pack"}
KIND_IDS = {v: k for k, v in KINDS.items()}
FLAG_DEFLATE = 1
FLAG_PROJECT_KEY_ONLY = 2
DEV_KEY = os.path.expanduser("~/.osrf/signing/dev-ed25519")
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


class Bad(Exception):
    pass


def crc32(b):
    return zlib.crc32(b) & 0xFFFFFFFF


def parse_version(text):
    """`1.2.3` or `1.2.3+45` (the build): (major, minor, patch, build)."""
    m = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)(?:\+(\d+))?", text or "")
    if not m:
        raise Bad(f"version {text!r}: expected MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH+BUILD")
    v = tuple(int(x or 0) for x in m.groups())
    if any(x > 0xFFFF for x in v[:3]) or v[3] > 0xFFFF_FFFF:
        raise Bad(f"version {text!r} out of range")
    return v


def show_version(v):
    return f"{v[0]}.{v[1]}.{v[2]}+{v[3]}"


def enc_version(v):
    return struct.pack("<HHHI", *v)


def dec_version(b):
    return struct.unpack_from("<HHHI", b)


VERSION_MAGIC = b"OSRFVER1"


def image_version(data, what):
    """The version an image carries (the rack's `pkg.rs` / the panel's `main.rs` VERSION_RECORD:
    `OSRFVER1`, major, minor, patch u16, 0 u16, build u32), or None if it carries none.  More
    than one is refused: the record must name the image's own version unambiguously."""
    at = [m.start() for m in re.finditer(re.escape(VERSION_MAGIC), data)]
    if len(at) > 1:
        raise Bad(f"{what}: {len(at)} version records, expected one")
    if not at:
        return None
    major, minor, patch, zero, build = struct.unpack_from("<HHHHI", data, at[0] + 8)
    if zero != 0:
        raise Bad(f"{what}: malformed version record")
    return (major, minor, patch, build)


def pick_version(data, given, what, no_host_check):
    """The entry's version: the image's own; a `given` one must equal it.  An image without a
    record (built before them) takes a given version only with --no-host-check."""
    own = image_version(data, what)
    if own is None:
        if given and no_host_check:
            return parse_version(given)
        raise Bad(f"{what}: carries no version record (rebuild it, or pass its version and --no-host-check)")
    if given and parse_version(given) != own:
        raise Bad(f"{what}: carries {show_version(own)}, not {given}")
    return own


def enc_board(name):
    b = name.encode("ascii")
    if not 0 < len(b) <= BOARD_BYTES or not all(0x21 <= c < 0x7F for c in b):
        raise Bad(f"board name {name!r}: 1..16 printable ASCII characters")
    return b.ljust(BOARD_BYTES, b"\0")


def enc_module(type_id, lo, hi):
    if not (0 <= type_id <= 0xFFFF and 0 <= lo <= hi <= 255):
        raise Bad(f"module target {type_id:#x} {lo}-{hi} out of range")
    return struct.pack("<HBB", type_id, lo, hi).ljust(BOARD_BYTES, b"\0")


def read_key(path, private):
    with open(path) as f:
        text = f.read().strip()
    if not re.fullmatch(r"[0-9a-fA-F]{64}", text):
        raise Bad(f"{path}: not a {'private' if private else 'public'} key file (64 hex digits)")
    return bytes.fromhex(text)


def key_id(public):
    return hashlib.sha256(public).digest()[:8]


def fingerprint(kid):
    h = kid.hex().upper()
    return "-".join(h[i:i + 4] for i in range(0, 16, 4))


def osp_board(osp):
    """The `.osp` header's board (`pico` / `pico2`), or Bad if it is not one."""
    import rt1176_panel_update as panel
    try:
        b, _ = panel.check_package(osp)
    except panel.Bad as e:
        raise Bad(f"panel package: {e}") from None
    return {1: "pico", 2: "pico2"}[b]


def check_main(img):
    import rt1176_update as rack
    try:
        rack.check_image(img)
    except rack.Rejected as e:
        raise Bad(f"main image: {e}") from None


def make(parts, version, rack_board=RACK_BOARD, min_running=(0, 0, 0, 0), requires=(), sign_seed=None,
         created=None):
    """The package bytes.  `parts`: dicts with kind, target (16 bytes), data, version, optional
    flags, iface (min, max).  `sign_seed`: the 32-byte Ed25519 seed (None: an unsigned package,
    signature bytes zero, which no rack accepts; for tests only)."""
    if not 0 < len(parts) <= MAX_ENTRIES or len(requires) > MAX_REQUIRES:
        raise Bad("a package carries 1..16 entries and at most 16 requires")
    m = PACKAGE_BYTES + len(parts) * ENTRY_BYTES + len(requires) * REQUIRE_BYTES
    off = -(-(HEADER_BYTES + m + SIG_BYTES) // ALIGN) * ALIGN
    entries = []
    for p in parts:
        data = p["data"]
        sha = hashlib.sha256(data).digest()
        flags = p.get("flags", 0)
        if flags & FLAG_DEFLATE:
            raise Bad("compressed entries are not made by this tool yet (phase A: stored only)")
        lo, hi = p.get("iface", (0, 0))
        e = struct.pack("<BBH", KIND_IDS[p["kind"]], flags, 0) + p["target"] + enc_version(p["version"])
        e += struct.pack("<HHII", lo, hi, off, len(data)) + sha + struct.pack("<I", len(data)) + sha
        entries.append((e.ljust(ENTRY_BYTES, b"\0"), off, data))
        off = -(-(off + len(data)) // ALIGN) * ALIGN
    total = entries[-1][1] + len(entries[-1][2])
    if total > MAX_TOTAL:
        raise Bad(f"package of {total} bytes is over the rack's {MAX_TOTAL}")
    created = int(time.time()) if created is None else created
    man = enc_version(version) + struct.pack("<Q", created) + enc_board(rack_board) + enc_version(min_running)
    man += struct.pack("<HH", len(parts), len(requires))
    man = man.ljust(PACKAGE_BYTES, b"\0") + b"".join(e for e, _, _ in entries)
    for kind, target, minv in requires:
        man += (struct.pack("<BBH", KIND_IDS[kind], 0, 0) + target + enc_version(minv)).ljust(REQUIRE_BYTES, b"\0")
    assert len(man) == m
    if sign_seed is not None:
        import nacl.signing
        sk = nacl.signing.SigningKey(sign_seed)
        sig = key_id(bytes(sk.verify_key)) + sk.sign(man).signature
    else:
        sig = bytes(SIG_BYTES)
    hdr = MAGIC + struct.pack("<HHIII", FORMAT, HEADER_BYTES, m, SIG_BYTES, total)
    hdr = hdr.ljust(60, b"\0")
    out = bytearray(b"\xff" * total)
    out[:64] = hdr + struct.pack("<I", crc32(hdr))
    out[64:64 + m] = man
    out[64 + m:64 + m + SIG_BYTES] = sig
    for _, o, data in entries:
        out[o:o + len(data)] = data
    return bytes(out)


def parse(b):
    """The package's head as a dict, checked as the rack's parser checks it (fail closed)."""
    if len(b) < HEADER_BYTES or b[:8] != MAGIC:
        raise Bad("not an OSRFPKG1 package")
    if crc32(b[:60]) != struct.unpack_from("<I", b, 60)[0]:
        raise Bad("header CRC")
    fmt, hlen, m, s, total = struct.unpack_from("<HHIII", b, 8)
    if fmt != FORMAT or hlen != HEADER_BYTES or s != SIG_BYTES or any(b[24:60]):
        raise Bad(f"header: format {fmt}, header_len {hlen}, sig_len {s}")
    if total > MAX_TOTAL or len(b) != total:
        raise Bad(f"total_len {total}, file {len(b)} bytes (most {MAX_TOTAL})")
    man = b[64:64 + m]
    ne, nr = struct.unpack_from("<HH", man, 44)
    if not 0 < ne <= MAX_ENTRIES or nr > MAX_REQUIRES or m != PACKAGE_BYTES + ne * ENTRY_BYTES + nr * REQUIRE_BYTES:
        raise Bad("manifest length and counts disagree")
    if any(man[48:64]):
        raise Bad("manifest reserved bytes")
    head_end = 64 + m + SIG_BYTES
    entries, spans, end = [], [], 0
    for i in range(ne):
        e = man[PACKAGE_BYTES + i * ENTRY_BYTES:PACKAGE_BYTES + (i + 1) * ENTRY_BYTES]
        kind, flags = e[0], e[1]
        if kind not in KINDS or flags & ~3 or any(e[2:4]) or any(e[110:]):
            raise Bad(f"entry {i}: kind {kind}, flags {flags:#x} or reserved bytes")
        lo, hi, off, slen = struct.unpack_from("<HHII", e, 30)
        ilen = struct.unpack_from("<I", e, 74)[0]
        if lo > hi or not slen or not ilen or off % ALIGN or off < head_end or off + slen > total:
            raise Bad(f"entry {i}: interface range, length or placement")
        if not flags & FLAG_DEFLATE and (ilen != slen or e[42:74] != e[78:110]):
            raise Bad(f"entry {i}: stored and image lengths or hashes disagree")
        for a, z in spans:
            if off < z and a < off + slen:
                raise Bad(f"entry {i}: overlaps another payload")
        spans.append((off, off + slen))
        end = max(end, off + slen)
        if KINDS[kind] in ("radio", "io_module"):
            tid, rlo, rhi = struct.unpack_from("<HBB", e, 4)
            target = f"type {tid:#06x} hw {rlo}-{rhi}"
        else:
            target = e[4:20].rstrip(b"\0").decode("ascii", "replace")
        entries.append(dict(kind=KINDS[kind], flags=flags, target=target, version=dec_version(e[20:30]),
                            iface=(lo, hi), offset=off, stored_len=slen, sha256=e[42:74], image_len=ilen))
    if end != total:
        raise Bad("total_len is not the end of the last payload")
    sig = b[64 + m:head_end]
    return dict(version=dec_version(man[0:10]), created=struct.unpack_from("<Q", man, 10)[0],
                rack_board=man[18:34].rstrip(b"\0").decode("ascii", "replace"),
                min_running_main=dec_version(man[34:44]), entries=entries, manifest=bytes(man),
                key_id=sig[:8], signature=sig[8:], requires=nr)


def verify(b, trusted):
    """Parse `b`, check every payload's SHA-256 and the signature against `trusted` (public keys);
    the head and the trusted key's index (None when no key matched)."""
    h = parse(b)
    for i, e in enumerate(h["entries"]):
        if hashlib.sha256(b[e["offset"]:e["offset"] + e["stored_len"]]).digest() != e["sha256"]:
            raise Bad(f"entry {i} ({e['kind']}): payload SHA-256 does not match")
    for n, pub in enumerate(trusted):
        if key_id(pub) == h["key_id"]:
            import nacl.exceptions
            import nacl.signing
            try:
                nacl.signing.VerifyKey(pub).verify(h["manifest"], h["signature"])
            except nacl.exceptions.BadSignatureError:
                raise Bad("bad signature") from None
            return h, n
    return h, None


def describe(h):
    lines = [f"package {show_version(h['version'])} for {h['rack_board']}, created "
             f"{time.strftime('%Y-%m-%d %H:%M:%S UTC', time.gmtime(h['created']))}, needs a running main "
             f">= {show_version(h['min_running_main'])}; signer {fingerprint(h['key_id'])}"]
    for i, e in enumerate(h["entries"]):
        lines.append(f"  [{i}] {e['kind']:<9} {e['target']:<18} {show_version(e['version']):<12} "
                     f"{e['stored_len']:>8} B at {e['offset']:#09x}  sha256 {e['sha256'].hex()[:16]}..")
    if h["requires"]:
        lines.append(f"  {h['requires']} require(s)")
    return "\n".join(lines)


# --- sending ---------------------------------------------------------------------------------

def usb_header(pkg):
    """The FU1 header form (docs §9): magic, length, CRC-32 of the container."""
    return MAGIC + struct.pack("<II", len(pkg), crc32(pkg))


PKG_REFUSALS = {
    0x200: "signed by a key this rack does not trust (untrusted_key)",
    0x300: "the signature does not verify (bad_signature)",
}


def describe_pkg_refusal(text):
    try:
        code = int(text.split()[-1], 16)
    except ValueError:
        return text
    cls = code & 0xFF00
    if code in PKG_REFUSALS:
        return PKG_REFUSALS[code]
    return {0x100: f"the container is malformed (bad_package, parser error {code & 0xFF})",
            0x400: f"entry {code & 0xFF} needs a project key",
            0x500: f"entry {code & 0xFF}'s payload does not match its SHA-256 (bad_package)",
            0x600: "the package is for another rack board (wrong_board)",
            0x700: f"incompatible with what this rack runs (incompatible, detail {code & 0xFF})",
            0x800: f"this rack image cannot apply it (unsupported, detail {code & 0xFF})",
            0x900: f"the main image fails the rack's image check (bad_package, reason {code & 0xFF})",
            0xA00: f"the panel package fails its header check (bad_package, reason {code & 0xFF})"}.get(cls, text)


def send(port, pkg, api=None, password=None, stop_after=None):
    import rt1176_update as rack
    h = parse(pkg)
    print(describe(h))
    seen = bytearray()
    s = rack.open_port(port)
    s.reset_input_buffer()
    s.write(usb_header(pkg))
    r = rack.wait_reply(s, ["READY", "TOOBIG", "TIMEOUT", "REFUSED"], 5, seen)
    if r != "READY":
        raise SystemExit(f"the rack did not take the package header: {r} (an image without the package "
                         "path ignores it; one with it refuses legacy formats only)")
    t0 = time.time()
    if stop_after is not None:
        s.write(pkg[:stop_after])
        s.flush()
        print(f"sent {stop_after} bytes only (--stop-after); quitting mid-transfer")
        return False
    for off in range(0, len(pkg), 4096):
        s.write(pkg[off:off + 4096])
    s.flush()
    r = rack.wait_reply(s, ["PKG STAGED", "PKG REFUSED", "CRCFAIL", "TIMEOUT"], 60, seen)
    if r.startswith("PKG REFUSED"):
        raise SystemExit(f"refused, nothing written: {describe_pkg_refusal(r)}")
    if not r.startswith("PKG STAGED"):
        raise SystemExit(f"the package arrived damaged or late ({r}); nothing written")
    print(f"staged and checked in {time.time() - t0:.1f} s (audio running)")
    r = rack.wait_reply(s, ["PKG APPLY", "PKG SAME", "WAITING", "NOCONFIRM"], 30, seen)
    if r == "PKG SAME":
        print("every part is already at the package's version: nothing to install; audio untouched")
        return True
    if r == "NOCONFIRM":
        raise SystemExit(rack.NOCONFIRM_TEXT)
    if r.startswith("WAITING"):
        left = int(r.split()[-1], 16)
        print(f"staged on the rack; {rack.WAITING_TEXT} (audio keeps running; dropped in {left} s unless confirmed)")
        if api:
            rack.api_confirm(api, crc32(pkg), password)
        r = rack.wait_reply(s, ["CONFIRMED", "CANCELLED", "EXPIRED", "REPLACED"], left + 15, seen)
        if r != "CONFIRMED":
            raise SystemExit(f"not applied: {rack.describe_end(r)}; the rack keeps its firmware and its audio ran on")
        r = rack.wait_reply(s, ["PKG APPLY"], 30, seen)
    r = rack.wait_reply(s, ["PKG RESET", "PKG ERR"], 120, seen)
    if r.startswith("PKG ERR"):
        raise SystemExit(f"apply failed: {r} (step 5-7 of the main image: the NOR holds no bootable image; "
                         "the rack stays up and takes a package again: send it again, do not power off)")
    try:
        s.close()
    except OSError:
        pass
    print("main stage done; the rack resets into the new main, which applies the parts and resets again")
    rack.wait_reboot(port)
    return True


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    mk = sub.add_parser("make", help="build and sign a package")
    mk.add_argument("out")
    mk.add_argument("--version", help="package version (default: the main's)")
    mk.add_argument("--main", help="the rack image (flat .bin)")
    mk.add_argument("--main-version", help="read from the image's version record; if given, must equal it")
    mk.add_argument("--panel", help="the panel's .osp, optionally :BOARD (default: the .osp's own board)")
    mk.add_argument("--panel-version", help="read from the app's version record; if given, must equal it")
    mk.add_argument("--radio", action="append", default=[], metavar="TYPE:LO-HI:FILE:VERSION")
    mk.add_argument("--module", action="append", default=[], metavar="TYPE:LO-HI:FILE:VERSION")
    mk.add_argument("--pack", action="append", default=[], metavar="BOARD:FILE[:VERSION]")
    mk.add_argument("--rack-board", default=RACK_BOARD)
    mk.add_argument("--min-running-main", default="0.0.0")
    mk.add_argument("--sign", default=DEV_KEY + ".key", metavar="KEY.key",
                    help="private key to sign with (default: the development key, %(default)s)")
    mk.add_argument("--no-host-check", action="store_true", help="skip the main/panel content checks")
    ins = sub.add_parser("inspect", help="show a package's head")
    ins.add_argument("pkg")
    ver = sub.add_parser("verify", help="check a package: layout, hashes, signature")
    ver.add_argument("pkg")
    ver.add_argument("--trusted", action="append", metavar="KEY.pub",
                     help="trusted public key(s) (default: the development key's .pub)")
    sd = sub.add_parser("send", help="send a package to a rack over its USB log port")
    sd.add_argument("port")
    sd.add_argument("pkg")
    sd.add_argument("--api", help="confirm through the rack's control API at this host")
    sd.add_argument("--confirm-password")
    sd.add_argument("--stop-after", type=int, help="send only this many container bytes (timeout test)")
    a = ap.parse_args()
    try:
        if a.cmd == "make":
            parts = []
            if a.main:
                img = open(a.main, "rb").read()
                if not a.no_host_check:
                    check_main(img)
                mv = pick_version(img, a.main_version, "--main", a.no_host_check)
                parts.append(dict(kind="main", target=enc_board(a.rack_board), data=img, version=mv))
            if a.panel:
                path, _, board = a.panel.partition(":")
                osp = open(path, "rb").read()
                own = osp_board(osp) if not a.no_host_check else None
                board = board or own or "pico2"
                if own and board != own:
                    raise Bad(f"--panel says {board}, the .osp says {own}")
                pv = pick_version(osp, a.panel_version, "--panel", a.no_host_check)
                parts.append(dict(kind="panel", target=enc_board(board), data=osp, version=pv))
            for kind, specs in (("radio", a.radio), ("io_module", a.module)):
                for spec in specs:
                    t, rng, path, v = spec.split(":")
                    lo, hi = (int(x) for x in rng.split("-"))
                    parts.append(dict(kind=kind, target=enc_module(int(t, 0), lo, hi), data=open(path, "rb").read(),
                                      version=parse_version(v)))
            for spec in a.pack:
                board, path, *v = spec.split(":")
                parts.append(dict(kind="pack", target=enc_board(board), data=open(path, "rb").read(),
                                  version=parse_version(v[0]) if v else (0, 0, 0, 0)))
            if not parts:
                raise Bad("nothing to package")
            version = parse_version(a.version) if a.version else parts[0]["version"]
            seed = read_key(a.sign, True)
            pkg = make(parts, version, a.rack_board, parse_version(a.min_running_main), sign_seed=seed)
            with open(a.out, "wb") as f:
                f.write(pkg)
            print(describe(parse(pkg)))
            print(f"{a.out}: {len(pkg)} bytes, CRC-32 {crc32(pkg):#010x}")
        elif a.cmd == "inspect":
            print(describe(parse(open(a.pkg, "rb").read())))
        elif a.cmd == "verify":
            keys = a.trusted or [DEV_KEY + ".pub"]
            h, n = verify(open(a.pkg, "rb").read(), [read_key(k, False) for k in keys])
            print(describe(h))
            if n is None:
                raise Bad(f"signer {fingerprint(h['key_id'])} is not one of the trusted keys")
            print(f"OK: layout, every payload's SHA-256 and the signature ({keys[n]})")
        elif a.cmd == "send":
            send(a.port, open(a.pkg, "rb").read(), a.api, a.confirm_password, a.stop_after)
    except Bad as e:
        raise SystemExit(f"error: {e}") from None


if __name__ == "__main__":
    main()
