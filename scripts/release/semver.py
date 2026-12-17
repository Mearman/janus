#!/usr/bin/env python3
"""Work out the next semantic version from conventional commits and verify release notes.

    semver.py next [--notes FILE]                    print `released=`, `version=` and `tag=` lines
    semver.py verify-notes NOTES_FILE VERSION DIST   verify release notes link every asset in DIST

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

REPO = "Mearman/janus"
UNVERSIONED_ASSETS = {"install.sh", "install.ps1", "SHA256SUMS"}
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


def download_url(version, asset):
    return f"https://github.com/{REPO}/releases/download/v{version}/{asset}"


def release_assets(version):
    """Return all exact filenames uploaded to GitHub Releases for `version`."""
    return [
        "install.sh",
        "install.ps1",
        "SHA256SUMS",
        f"janus_{version}_amd64.deb",
        f"janus-{version}.x86_64.rpm",
        f"janus-{version}-x86_64-unknown-linux-gnu.tar.gz",
        f"janus-{version}-x86_64-unknown-linux-gnu.tar.gz.sha256",
        f"janus_{version}_arm64.deb",
        f"janus-{version}.aarch64.rpm",
        f"janus-{version}-aarch64-unknown-linux-gnu.tar.gz",
        f"janus-{version}-aarch64-unknown-linux-gnu.tar.gz.sha256",
        f"janus-{version}-aarch64-apple-darwin.pkg",
        f"janus-{version}-aarch64-apple-darwin.tar.gz",
        f"janus-{version}-aarch64-apple-darwin.tar.gz.sha256",
        f"janus-{version}-x86_64-apple-darwin.pkg",
        f"janus-{version}-x86_64-apple-darwin.tar.gz",
        f"janus-{version}-x86_64-apple-darwin.tar.gz.sha256",
        f"janus-{version}-x86_64-pc-windows-msvc.msi",
        f"janus-{version}-x86_64-pc-windows-msvc.zip",
        f"janus-{version}-x86_64-pc-windows-msvc.zip.sha256",
        f"janus-{version}-aarch64-pc-windows-msvc.msi",
        f"janus-{version}-aarch64-pc-windows-msvc.zip",
        f"janus-{version}-aarch64-pc-windows-msvc.zip.sha256",
        f"janus-{version}-alpine.iso",
        f"janus-{version}-arch.iso",
        f"janus-{version}-debian.iso",
        f"janus-{version}-fedora.iso",
        f"janus-{version}-ubuntu.iso",
    ]


def _link(version, asset):
    return f"[`{asset}`]({download_url(version, asset)})"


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
        "### Downloads",
        "",
        "#### Install Scripts & Checksums",
        "",
        f"- {_link(version, 'install.sh')} — Linux and macOS installer script",
        f"- {_link(version, 'install.ps1')} — Windows installer script",
        f"- {_link(version, 'SHA256SUMS')} — SHA-256 checksums for every asset in this release",
        "",
        "#### Linux",
        "",
        "| Architecture | Debian / Ubuntu (`.deb`) | Fedora / RHEL (`.rpm`) | Standalone Archive | Checksum |",
        "|---|---|---|---|---|",
        (
            "| x86_64 (`amd64`) | "
            + _link(version, f"janus_{version}_amd64.deb")
            + " | "
            + _link(version, f"janus-{version}.x86_64.rpm")
            + " | "
            + _link(version, f"janus-{version}-x86_64-unknown-linux-gnu.tar.gz")
            + " | "
            + _link(version, f"janus-{version}-x86_64-unknown-linux-gnu.tar.gz.sha256")
            + " |"
        ),
        (
            "| aarch64 (`arm64`) | "
            + _link(version, f"janus_{version}_arm64.deb")
            + " | "
            + _link(version, f"janus-{version}.aarch64.rpm")
            + " | "
            + _link(version, f"janus-{version}-aarch64-unknown-linux-gnu.tar.gz")
            + " | "
            + _link(version, f"janus-{version}-aarch64-unknown-linux-gnu.tar.gz.sha256")
            + " |"
        ),
        "",
        "#### macOS",
        "",
        "| Architecture | Installer (`.pkg`) | Standalone Archive | Checksum |",
        "|---|---|---|---|",
        (
            "| Apple Silicon (`arm64`) | "
            + _link(version, f"janus-{version}-aarch64-apple-darwin.pkg")
            + " | "
            + _link(version, f"janus-{version}-aarch64-apple-darwin.tar.gz")
            + " | "
            + _link(version, f"janus-{version}-aarch64-apple-darwin.tar.gz.sha256")
            + " |"
        ),
        (
            "| Intel (`x86_64`) | "
            + _link(version, f"janus-{version}-x86_64-apple-darwin.pkg")
            + " | "
            + _link(version, f"janus-{version}-x86_64-apple-darwin.tar.gz")
            + " | "
            + _link(version, f"janus-{version}-x86_64-apple-darwin.tar.gz.sha256")
            + " |"
        ),
        "",
        "#### Windows",
        "",
        "| Architecture | Installer (`.msi`) | Standalone Archive | Checksum |",
        "|---|---|---|---|",
        (
            "| x64 (`x86_64`) | "
            + _link(version, f"janus-{version}-x86_64-pc-windows-msvc.msi")
            + " | "
            + _link(version, f"janus-{version}-x86_64-pc-windows-msvc.zip")
            + " | "
            + _link(version, f"janus-{version}-x86_64-pc-windows-msvc.zip.sha256")
            + " |"
        ),
        (
            "| ARM64 (`aarch64`) | "
            + _link(version, f"janus-{version}-aarch64-pc-windows-msvc.msi")
            + " | "
            + _link(version, f"janus-{version}-aarch64-pc-windows-msvc.zip")
            + " | "
            + _link(version, f"janus-{version}-aarch64-pc-windows-msvc.zip.sha256")
            + " |"
        ),
        "",
        "#### Prebuilt Multi-Architecture Live ISOs",
        "",
        "Unofficial multi-architecture live ISOs built by Janus (not affiliated with or endorsed by the upstream projects), with SHA-256 checksums in `SHA256SUMS`. "
        "Bazzite (`--distro bazzite`) images exceed GitHub Releases' 2 GiB per-asset limit and are built locally with `janus build --distro bazzite`.",
        "",
        "| Distribution | Architectures | Download |",
        "|---|---|---|",
        f"| Alpine Linux | `amd64`, `arm64`, `armhf`, `i386`, `riscv64`, `loongarch64` | {_link(version, f'janus-{version}-alpine.iso')} |",
        f"| Arch Linux | `amd64`, `arm64` | {_link(version, f'janus-{version}-arch.iso')} |",
        f"| Debian | `amd64`, `arm64`, `armhf`, `i386` | {_link(version, f'janus-{version}-debian.iso')} |",
        f"| Fedora | `amd64`, `arm64` | {_link(version, f'janus-{version}-fedora.iso')} |",
        f"| Ubuntu | `amd64`, `arm64`, `armhf`, `riscv64` | {_link(version, f'janus-{version}-ubuntu.iso')} |",
        "",
    ]
    return "\n".join(lines).rstrip() + "\n"


def verify_notes(notes_path: Path, version: str, dist_dir: Path) -> list[str]:
    errors = []
    if not notes_path.is_file():
        return [f"notes file does not exist: {notes_path}"]
    if not dist_dir.is_dir():
        return [f"dist directory does not exist: {dist_dir}"]

    notes_text = notes_path.read_text()
    dist_files = sorted(p.name for p in dist_dir.iterdir() if p.is_file())
    if not dist_files:
        return [f"dist directory is empty: {dist_dir}"]

    dist_set = set(dist_files)
    for name in dist_files:
        if name not in UNVERSIONED_ASSETS and version not in name:
            errors.append(f"release asset '{name}' does not include version '{version}'")
        expected_url = download_url(version, name)
        if expected_url not in notes_text:
            errors.append(f"missing direct download link for dist asset '{name}': {expected_url}")

    url_pattern = re.compile(
        r"https://github\.com/" + re.escape(REPO) + r"/releases/([^\s)\]>\"'`]+)"
    )
    for match in url_pattern.finditer(notes_text):
        tail = match.group(1)
        if tail.startswith("latest/download/"):
            errors.append(f"unpinned /releases/latest/download/ link in release notes: {match.group(0)}")
            continue
        m = re.match(r"download/(v[^/]+)/(.+)$", tail)
        if not m:
            errors.append(f"unexpected release link format in release notes: {match.group(0)}")
            continue
        tag, asset = m.group(1), m.group(2)
        if tag != f"v{version}":
            errors.append(f"release link targets tag '{tag}' instead of 'v{version}': {match.group(0)}")
        if asset not in dist_set:
            errors.append(f"notes link asset '{asset}' does not exist in {dist_dir}")

    return errors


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
    sub = ap.add_subparsers(dest="command", required=True)

    p_next = sub.add_parser("next")
    p_next.add_argument("--notes", type=Path)

    p_verify = sub.add_parser("verify-notes")
    p_verify.add_argument("notes_file", type=Path)
    p_verify.add_argument("version")
    p_verify.add_argument("dist_dir", type=Path)

    args = ap.parse_args()
    if args.command == "next":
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

    errors = verify_notes(args.notes_file, args.version, args.dist_dir)
    if errors:
        for err in errors:
            print(f"verify-notes error: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
