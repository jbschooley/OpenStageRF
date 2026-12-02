#!/usr/bin/env python3
"""Build the public snapshot of this repo as one commit on top of the public branch.

The private repo is the source of truth. The public tree is the source ref's tree minus
`private/` and any extra paths listed in `private/publish_exclude.txt`. Before committing, every
exported text file is checked against the patterns below (plus `private/publish_patterns.txt`);
any hit outside `tools/publish_allow.txt` stops the export. Nothing is pushed: the script prints
the push command.

    tools/publish_public.py --public-ref origin/iem --branch public-iem [--source next]
    tools/publish_public.py --check-only            # run only the check on the source ref

The working tree and index are never touched (a temporary index is used).
"""
import argparse
import fnmatch
import os
import re
import subprocess
import sys
import tempfile

ROOT = subprocess.run(["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True,
                      check=True).stdout.strip()

# Generic patterns; the private file adds names and numbers that must not appear here.
PATTERNS = [
    r"patent", r"PATENT_RULES", r"counsel", r"infring", r"design[- ]around", r"wil+ful",
    r"\bUS ?(Pat\.? ?(No\.? ?)?)?[0-9]{1,2},[0-9]{3},[0-9]{3}\b",  # US patent number
    r"\b[0-9]{1,2},[0-9]{3},[0-9]{3} ?B[12]\b",
    r"\bUS ?20[0-9]{2}/[0-9]{7}\b",           # US publication number
    r"\b[0-9]{2}/[0-9]{3},[0-9]{3}\b",        # US application number
]
# Files that must never be exported, whatever the exclude list says.
FORBIDDEN = [r"(^|/)osrf-keys\.toml$", r"\.key$", r"-ed25519", r"\.pem$"]


def git(*args, env=None, inp=None):
    r = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, env=env,
                       input=inp, text=inp is not None or None)
    if r.returncode != 0:
        err = r.stderr if isinstance(r.stderr, str) else r.stderr.decode(errors="replace")
        sys.exit(f"git {' '.join(args)} failed:\n{err}")
    return r.stdout if isinstance(r.stdout, str) else r.stdout.decode(errors="replace")


def read_list(ref, path):
    """Non-empty, non-comment lines of a file at `ref`, or [] if it is not there."""
    r = subprocess.run(["git", "show", f"{ref}:{path}"], cwd=ROOT, capture_output=True)
    if r.returncode != 0:
        return []
    return [l.strip() for l in r.stdout.decode().splitlines()
            if l.strip() and not l.strip().startswith("#")]


def excluded(path, excludes):
    return any(path == e.rstrip("/") or path.startswith(e.rstrip("/") + "/") for e in excludes)


def allowed(path, line, allow):
    for entry in allow:
        glob, _, sub = (s.strip() for s in entry.partition("::"))
        if fnmatch.fnmatch(path, glob) and (not sub or sub in line):
            return True
    return False


def check(source, excludes):
    pats = re.compile("|".join(PATTERNS + read_list(source, "private/publish_patterns.txt")),
                      re.IGNORECASE)
    allow = read_list(source, "tools/publish_allow.txt")
    files = [p for p in git("ls-tree", "-r", "--name-only", source).splitlines()
             if not excluded(p, excludes)]
    problems = [f"forbidden file: {p}" for p in files
                if any(re.search(f, p) for f in FORBIDDEN)]
    for p in files:
        blob = subprocess.run(["git", "show", f"{source}:{p}"], cwd=ROOT,
                              capture_output=True).stdout
        if b"\0" in blob[:8000]:
            continue  # binary
        for n, line in enumerate(blob.decode(errors="replace").splitlines(), 1):
            if pats.search(line) and not allowed(p, line, allow):
                problems.append(f"{p}:{n}: {line.strip()[:160]}")
    return files, problems


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--source", default="next", help="private ref to export (default next)")
    ap.add_argument("--public-ref", help="current tip of the public branch (parent of the commit)")
    ap.add_argument("--branch", help="local branch to point at the new commit")
    ap.add_argument("--check-only", action="store_true")
    a = ap.parse_args()

    source = git("rev-parse", "--verify", a.source + "^{commit}").strip()
    excludes = ["private"] + read_list(source, "private/publish_exclude.txt")
    files, problems = check(source, excludes)
    if problems:
        print(f"{len(problems)} problem(s); nothing exported:", *problems, sep="\n  ")
        sys.exit(1)
    print(f"check passed: {len(files)} files, excluded {excludes}")
    if a.check_only:
        return
    if not (a.public_ref and a.branch):
        sys.exit("--public-ref and --branch are needed to export")

    parent = git("rev-parse", "--verify", a.public_ref + "^{commit}").strip()
    with tempfile.TemporaryDirectory() as tmp:
        env = dict(os.environ, GIT_INDEX_FILE=os.path.join(tmp, "index"))
        git("read-tree", source, env=env)
        for e in excludes:
            git("rm", "-r", "--cached", "--quiet", "--ignore-unmatch", "--", e, env=env)
        tree = git("write-tree", env=env).strip()
    if tree == git("rev-parse", parent + "^{tree}").strip():
        print("public branch already matches; nothing to commit")
        return
    msg = f"Sync from private {a.source} {source[:8]}\n"
    commit = git("commit-tree", tree, "-p", parent, inp=msg).strip()
    git("branch", "-f", a.branch, commit)
    print(f"{a.branch} -> {commit[:8]} (parent {parent[:8]})")
    print(f"review: git diff --stat {parent[:8]} {commit[:8]}")
    remote, _, rbranch = a.public_ref.partition("/")
    print(f"push:   git push {remote} {a.branch}:{rbranch}")


if __name__ == "__main__":
    main()
