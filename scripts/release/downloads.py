#!/usr/bin/env python3
"""Write the table of downloads in the release notes, and check it against the files.

    downloads.py render VERSION CHANGES_FILE MANIFESTS_DIR OUTPUT_FILE
        Write the release notes: the changes, then links to every file, with the ISOs described by their *.manifest.json.
    downloads.py verify NOTES_FILE VERSION DIST_DIR [--manifests MANIFESTS_DIR]
        Check that the notes link every file in DIST_DIR and nothing else, and match the manifests.
"""
import argparse
import json
import re
import sys
from pathlib import Path

REPO = "Mearman/janus"
UNVERSIONED_ASSETS = {"install.sh", "install.ps1", "SHA256SUMS"}
# Finalising the release makes this file, after the notes are checked.
MADE_LAST = {"SHA256SUMS"}
DISTRO_NAMES = {
    "alpine": "Alpine Linux",
    "arch": "Arch Linux",
    "bazzite": "Bazzite",
    "debian": "Debian",
    "fedora": "Fedora",
    "ubuntu": "Ubuntu",
}
VARIANT_ORDER = {"server": 0, "desktop": 1, "kde": 0, "gnome": 1, "deck": 2, "deck-gnome": 3}


def download_url(version, asset):
    return f"https://github.com/{REPO}/releases/download/v{version}/{asset}"


def base_release_assets(version):
    """Return all non-ISO release asset filenames for `version`."""
    return [
        "install.sh",
        "install.ps1",
        "SHA256SUMS",
        f"janus_{version}_amd64.deb",
        f"janus_{version}_amd64.deb.sha256",
        f"janus-{version}-1.x86_64.rpm.sha256",
        f"janus-{version}-1.x86_64.rpm",
        f"janus-{version}-x86_64-unknown-linux-gnu.tar.gz",
        f"janus-{version}-x86_64-unknown-linux-gnu.tar.gz.sha256",
        f"janus_{version}_arm64.deb",
        f"janus_{version}_arm64.deb.sha256",
        f"janus-{version}-1.aarch64.rpm.sha256",
        f"janus-{version}-1.aarch64.rpm",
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
    ]


def release_assets(version, iso_assets=None):
    """Return all exact filenames uploaded to GitHub Releases for `version`."""
    if iso_assets is None:
        iso_assets = [f"janus-{version}-{d}.iso" for d in ("alpine", "arch", "debian", "fedora", "ubuntu")]
    return base_release_assets(version) + list(iso_assets)


def _link(version, asset):
    return f"[`{asset}`]({download_url(version, asset)})"


def _sums(version, *assets):
    return ", ".join(_link(version, f"{asset}.sha256") for asset in assets)


def format_size(size_bytes: int) -> str:
    gib = 1024 ** 3
    mib = 1024 ** 2
    if size_bytes >= gib:
        return f"{size_bytes / gib:.2f} GiB"
    return f"{size_bytes / mib:.0f} MiB"


def load_manifests(manifests_dir: Path) -> list[dict]:
    if not manifests_dir.is_dir():
        return []
    manifests = []
    for p in sorted(manifests_dir.rglob("*.manifest.json")):
        if p.is_file():
            manifests.append(json.loads(p.read_text()))
    return manifests


def manifest_asset_name(manifest: dict) -> str:
    return manifest.get("asset_filename") or Path(manifest["output"]).name


def _manifest_sort_key(manifest: dict):
    variants = manifest.get("variants") or []
    ranks = tuple(VARIANT_ORDER.get(v, 99) for v in variants)
    return (
        manifest.get("distro", ""),
        len(variants),
        ranks,
        variants,
        manifest_asset_name(manifest),
    )


def _manifest_variants_label(manifest: dict) -> str:
    labels = []
    for sys_entry in manifest.get("systems") or []:
        lbl = sys_entry.get("variant_label") or sys_entry.get("variant", "")
        if lbl and lbl not in labels:
            labels.append(lbl)
    if not labels:
        labels = [v.replace("-", " ").title() for v in manifest.get("variants") or []]
    return " + ".join(labels)


def notes(version, changes, iso_manifests=None):
    lines = [changes.rstrip(), ""]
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
            + _link(version, f"janus-{version}-1.x86_64.rpm")
            + " | "
            + _link(version, f"janus-{version}-x86_64-unknown-linux-gnu.tar.gz")
            + " | "
            + _sums(version, f"janus_{version}_amd64.deb", f"janus-{version}-1.x86_64.rpm", f"janus-{version}-x86_64-unknown-linux-gnu.tar.gz")
            + " |"
        ),
        (
            "| aarch64 (`arm64`) | "
            + _link(version, f"janus_{version}_arm64.deb")
            + " | "
            + _link(version, f"janus-{version}-1.aarch64.rpm")
            + " | "
            + _link(version, f"janus-{version}-aarch64-unknown-linux-gnu.tar.gz")
            + " | "
            + _sums(version, f"janus_{version}_arm64.deb", f"janus-{version}-1.aarch64.rpm", f"janus-{version}-aarch64-unknown-linux-gnu.tar.gz")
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
        "Separate and combined variant ISOs are shipped where they fit under GitHub Releases' 2 GiB per-asset limit; "
        "larger combinations and Bazzite (`janus build --distro bazzite --variant kde|gnome|deck|deck-gnome`) can be built locally.",
        "",
    ]

    if iso_manifests is not None:
        lines += [
            "| Distribution | OS Version | Variants | Architectures | Size | Download |",
            "|---|---|---|---|---|---|",
        ]
        for m in sorted(iso_manifests, key=_manifest_sort_key):
            distro_id = m.get("distro", "")
            distro_label = DISTRO_NAMES.get(distro_id, distro_id)
            os_ver = (m.get("os_version") or {}).get("display_version", "")
            var_label = _manifest_variants_label(m)
            archs = ", ".join(f"`{a}`" for a in (m.get("archs") or []))
            size_str = format_size(int(m.get("output_size_bytes", 0)))
            asset = manifest_asset_name(m)
            lines.append(
                f"| {distro_label} | {os_ver} | {var_label} | {archs} | {size_str} | {_link(version, asset)} |"
            )
    else:
        lines += [
            "| Distribution | Architectures | Download |",
            "|---|---|---|",
            f"| Alpine Linux | `amd64`, `arm64`, `armhf`, `i386`, `riscv64`, `loongarch64` | {_link(version, f'janus-{version}-alpine.iso')} |",
            f"| Arch Linux | `amd64`, `arm64` | {_link(version, f'janus-{version}-arch.iso')} |",
            f"| Debian | `amd64`, `arm64`, `armhf`, `i386` | {_link(version, f'janus-{version}-debian.iso')} |",
            f"| Fedora | `amd64`, `arm64` | {_link(version, f'janus-{version}-fedora.iso')} |",
            f"| Ubuntu | `amd64`, `arm64`, `armhf`, `riscv64` | {_link(version, f'janus-{version}-ubuntu.iso')} |",
        ]
    lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def verify_notes(notes_path: Path, version: str, dist_dir: Path, manifests_dir: Path | None = None) -> list[str]:
    errors = []
    if not notes_path.is_file():
        return [f"notes file does not exist: {notes_path}"]
    if not dist_dir.is_dir():
        return [f"dist directory does not exist: {dist_dir}"]

    notes_text = notes_path.read_text()
    dist_files = sorted(p.name for p in dist_dir.iterdir() if p.is_file())
    if not dist_files:
        return [f"dist directory is empty: {dist_dir}"]

    dist_set = set(dist_files) | MADE_LAST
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

    if manifests_dir is not None:
        if not manifests_dir.is_dir():
            errors.append(f"manifests directory does not exist: {manifests_dir}")
        else:
            manifests = load_manifests(manifests_dir)
            if not manifests:
                errors.append(f"no *.manifest.json files found in {manifests_dir}")
            manifest_assets = set()
            for m in manifests:
                asset = manifest_asset_name(m)
                manifest_assets.add(asset)
                if asset not in dist_set:
                    errors.append(f"manifest asset '{asset}' does not exist in {dist_dir}")
                os_info = m.get("os_version") or {}
                fn_ver = os_info.get("filename_version", "")
                disp_ver = os_info.get("display_version", "")
                if not fn_ver or fn_ver not in asset:
                    errors.append(
                        f"ISO asset '{asset}' does not include OS version slug '{fn_ver}'"
                    )
                if not disp_ver or disp_ver not in notes_text:
                    errors.append(
                        f"release notes missing OS display version '{disp_ver}' for '{asset}'"
                    )
            for iso in sorted(f for f in dist_files if f.endswith(".iso")):
                if iso not in manifest_assets:
                    errors.append(f"ISO '{iso}' in {dist_dir} has no matching manifest in {manifests_dir}")

    return errors


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="command", required=True)

    p_render = sub.add_parser("render")
    p_render.add_argument("version")
    p_render.add_argument("changes_file", type=Path)
    p_render.add_argument("manifests_dir", type=Path)
    p_render.add_argument("output_file", type=Path)

    p_verify = sub.add_parser("verify")
    p_verify.add_argument("notes_file", type=Path)
    p_verify.add_argument("version")
    p_verify.add_argument("dist_dir", type=Path)
    p_verify.add_argument("--manifests", type=Path)

    args = ap.parse_args()
    if args.command == "render":
        manifests = load_manifests(args.manifests_dir)
        args.output_file.write_text(notes(args.version, args.changes_file.read_text(), iso_manifests=manifests))
        return 0

    errors = verify_notes(args.notes_file, args.version, args.dist_dir, args.manifests)
    if errors:
        for err in errors:
            print(f"downloads.py: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
