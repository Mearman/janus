#!/usr/bin/env python3
"""Work out the next semantic version from conventional commits.

    semver.py next [--notes FILE]   print `released=`, `version=` and `tag=` lines

Rules, applied to the commits since the latest `v*` tag:
  * `!` after the type or a `BREAKING CHANGE:` footer is a breaking change;
  * `feat` is a feature; `fix` and `perf` are fixes; every other type is not released.
Below 1.0.0 a breaking change or a feature bumps the minor version and a fix bumps the patch,
which is how Cargo reads 0.x versions. From 1.0.0 a breaking change bumps the major version,
a feature the minor and a fix the patch. With no tag yet, the first release is the workspace
version in Cargo.toml.
"""
import argparse
import re
import subprocess
import sys
from pathlib import Path

HEADER = re.compile(r"^(?P<type>[a-z]+)(?:\((?P<scope>[^)]*)\))?(?P<bang>!)?: (?P<desc>.+)$")
SECTIONS = [("breaking", "Breaking changes"), ("feat", "Features"), ("fix", "Fixes"), ("perf", "Performance")]


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout


def latest_tag():
    out = subprocess.run(
        ["git", "describe", "--tags", "--abbrev=0", "--match", "v[0-9]*"],
        capture_output=True,
        text=True,
    )
    return out.stdout.strip() or None


def parse(subject, body):
    """Return (kind, scope, description) for a releasable commit, else None."""
    m = HEADER.match(subject)
    if not m:
        return None
    breaking = bool(m["bang"]) or re.search(r"^BREAKING[ -]CHANGE:", body, re.M) is not None
    kind = "breaking" if breaking else m["type"]
    if kind not in {"breaking", "feat", "fix", "perf"}:
        return None
    return kind, m["scope"], m["desc"]


def commits_since(tag):
    rng = f"{tag}..HEAD" if tag else "HEAD"
    raw = git("log", rng, "--format=%h%x1f%s%x1f%b%x1e")
    out = []
    for rec in raw.split("\x1e"):
        rec = rec.strip("\n")
        if not rec:
            continue
        sha, subject, body = (rec.split("\x1f") + ["", ""])[:3]
        hit = parse(subject.strip(), body)
        if hit:
            out.append((sha.strip(), *hit))
    return out


def bump(current, kinds):
    major, minor, patch = (int(x) for x in current.split("."))
    if "breaking" in kinds:
        return f"{major + 1}.0.0" if major >= 1 else f"0.{minor + 1}.0"
    if "feat" in kinds:
        return f"{major}.{minor + 1}.0"
    return f"{major}.{minor}.{patch + 1}"


def cargo_version():
    text = Path("Cargo.toml").read_text()
    return re.search(r'^version = "(\d+\.\d+\.\d+)"', text, re.M).group(1)


def notes(version, commits):
    lines = [f"## {version}", ""]
    for kind, title in SECTIONS:
        group = [c for c in commits if c[1] == kind]
        if not group:
            continue
        lines += [f"### {title}", ""]
        for sha, _, scope, desc in group:
            lines.append(f"- {f'**{scope}:** ' if scope else ''}{desc} ({sha})")
        lines.append("")
    lines += [
        "### Prebuilt ISOs",
        "",
        "Unofficial multi-architecture live ISOs built by Janus (not affiliated with or endorsed by the upstream projects), with SHA-256 checksums in `SHA256SUMS`:",
        "",
        "- `janus-alpine.iso` — Alpine Linux (`amd64`, `arm64`, `armhf`, `i386`, `riscv64`, `loongarch64`)",
        "- `janus-debian.iso` — Debian (`amd64`, `arm64`, `armhf`, `i386`)",
        "- `janus-ubuntu.iso` — Ubuntu (`amd64`, `arm64`, `armhf`, `riscv64`)",
        "- `janus-fedora.iso` — Fedora (`amd64`, `arm64`)",
        "",
    ]
    return "\n".join(lines).rstrip() + "\n"


def next_release():
    tag = latest_tag()
    commits = commits_since(tag)
    if not commits:
        return None
    if tag is None:
        version = cargo_version()
    else:
        version = bump(tag.lstrip("v"), {c[1] for c in commits})
    return version, commits


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("command", choices=["next"])
    ap.add_argument("--notes", type=Path)
    args = ap.parse_args()
    found = next_release()
    if found is None:
        print("released=false")
        return 0
    version, commits = found
    if args.notes:
        args.notes.write_text(notes(version, commits))
    print("released=true")
    print(f"version={version}")
    print(f"tag=v{version}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
