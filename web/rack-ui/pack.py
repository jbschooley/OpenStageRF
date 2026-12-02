#!/usr/bin/env python3
"""Pack the rack UI the way the rack stores it: each file made compact (whole-line comments,
indentation and blank lines out of app.js; comments and runs of white space out of app.css),
then gzipped (level 9, mtime 0, so the bytes are reproducible), into target/rack-ui/; prints the
size table.

    python3 web/rack-ui/pack.py            # writes target/rack-ui/
    python3 web/rack-ui/pack.py --out DIR  # writes DIR instead (the rack build: core/web_ui)

The compact form keeps every statement and string: app.js has no multi-line string or template
literal, so dropping a line's leading white space or a line that is only a comment changes no
behaviour (core/web_ui's tests check the packed app.js parses, with node when it is installed).
The control mock serves the sources (--ui web/rack-ui) or this output (--ui target/rack-ui).
"""
import gzip
import pathlib
import re
import sys

SRC = pathlib.Path(__file__).resolve().parent
OUT = SRC.parent.parent / "target" / "rack-ui"
FILES = ["index.html", "app.css", "app.js"]


def compact(name: str, text: str) -> str:
    if name.endswith(".js"):
        lines = (l.strip() for l in text.split("\n"))
        return "\n".join(l for l in lines if l and not l.startswith("//")) + "\n"
    if name.endswith(".css"):
        text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
        text = re.sub(r"\s+", " ", text)
        return re.sub(r" ?([{};]) ?", r"\1", text).strip() + "\n"
    return text


def main() -> int:
    out = OUT
    if "--out" in sys.argv:
        out = pathlib.Path(sys.argv[sys.argv.index("--out") + 1])
    out.mkdir(parents=True, exist_ok=True)
    total_raw = total_gz = 0
    print(f"{'file':<12} {'raw':>8} {'packed':>8} {'gzip':>8}")
    for name in FILES:
        raw = (SRC / name).read_text()
        packed = compact(name, raw).encode()
        gz = gzip.compress(packed, compresslevel=9, mtime=0)
        (out / name).write_bytes(packed)
        (out / (name + ".gz")).write_bytes(gz)
        total_raw += len(raw.encode())
        total_gz += len(gz)
        print(f"{name:<12} {len(raw.encode()):>8} {len(packed):>8} {len(gz):>8}")
    print(f"{'total':<12} {total_raw:>8} {'':>8} {total_gz:>8}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
