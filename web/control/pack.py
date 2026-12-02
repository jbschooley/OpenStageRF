#!/usr/bin/env python3
"""Pack the control UI the way the rack will store it: each file gzipped
(level 9), into target/control-ui/, and print the size table.

    python3 web/control/pack.py            # writes target/control-ui/
    python3 web/control/pack.py --check    # also fails if over the budget
    python3 web/control/pack.py --out DIR  # writes DIR instead (the M4 build: core/web_ui)

The mock serves `<file>.gz` when present (--ui target/control-ui), which is
what the rack firmware will do from flash: no compression on the device.
"""
import gzip
import pathlib
import shutil
import sys

BUDGET = 150 * 1024  # docs/control/API.md §5
SRC = pathlib.Path(__file__).resolve().parent
OUT = SRC.parent.parent / "target" / "control-ui"
FILES = ["index.html", "app.css", "app.js"]


def main() -> int:
    out = OUT
    if "--out" in sys.argv:
        out = pathlib.Path(sys.argv[sys.argv.index("--out") + 1])
    out.mkdir(parents=True, exist_ok=True)
    total_raw = total_gz = 0
    print(f"{'file':<12} {'raw':>8} {'gzip':>8}")
    for name in FILES:
        data = (SRC / name).read_bytes()
        gz = gzip.compress(data, compresslevel=9, mtime=0)
        shutil.copyfile(SRC / name, out / name)
        (out / (name + ".gz")).write_bytes(gz)
        total_raw += len(data)
        total_gz += len(gz)
        print(f"{name:<12} {len(data):>8} {len(gz):>8}")
    print(f"{'total':<12} {total_raw:>8} {total_gz:>8}  (budget {BUDGET} gzipped)")
    if "--check" in sys.argv and total_gz > BUDGET:
        print("over budget", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
