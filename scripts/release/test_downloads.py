import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import downloads

SCRIPTS_DIR = Path(__file__).resolve().parent


def _sample_manifests(version: str):
    return [
        {
            "janus_version": version,
            "distro": "ubuntu",
            "suite": "noble",
            "variants": ["server", "desktop"],
            "archs": ["amd64", "arm64"],
            "persistence": "none",
            "output": f"/tmp/janus-{version}-ubuntu-24.04-server-desktop.iso",
            "asset_filename": f"janus-{version}-ubuntu-24.04-server-desktop.iso",
            "output_size_bytes": 1_250_000_000,
            "build_date": "2026-12-17",
            "os_version": {
                "distro_id": "ubuntu",
                "name": "Ubuntu",
                "pretty_name": "Ubuntu 24.04 LTS",
                "version_id": "24.04",
                "filename_version": "24.04",
                "display_version": "Ubuntu 24.04 LTS (Noble Numbat)",
                "rolling": False,
            },
            "systems": [
                {"variant": "server", "variant_label": "Server", "arch": "amd64"},
                {"variant": "server", "variant_label": "Server", "arch": "arm64"},
                {"variant": "desktop", "variant_label": "Desktop", "arch": "amd64"},
                {"variant": "desktop", "variant_label": "Desktop", "arch": "arm64"},
            ],
        },
        {
            "janus_version": version,
            "distro": "ubuntu",
            "suite": "noble",
            "variants": ["desktop"],
            "archs": ["amd64", "arm64"],
            "persistence": "none",
            "output": f"/tmp/janus-{version}-ubuntu-24.04-desktop.iso",
            "asset_filename": f"janus-{version}-ubuntu-24.04-desktop.iso",
            "output_size_bytes": 900_000_000,
            "build_date": "2026-12-17",
            "os_version": {
                "distro_id": "ubuntu",
                "name": "Ubuntu",
                "pretty_name": "Ubuntu 24.04 LTS",
                "version_id": "24.04",
                "filename_version": "24.04",
                "display_version": "Ubuntu 24.04 LTS (Noble Numbat)",
                "rolling": False,
            },
            "systems": [
                {"variant": "desktop", "variant_label": "Desktop", "arch": "amd64"},
                {"variant": "desktop", "variant_label": "Desktop", "arch": "arm64"},
            ],
        },
        {
            "janus_version": version,
            "distro": "arch",
            "suite": "rolling",
            "variants": ["server"],
            "archs": ["amd64", "arm64"],
            "persistence": "none",
            "output": f"/tmp/janus-{version}-arch-2026.12.17-server.iso",
            "asset_filename": f"janus-{version}-arch-2026.12.17-server.iso",
            "output_size_bytes": 820_000_000,
            "build_date": "2026-12-17",
            "os_version": {
                "distro_id": "arch",
                "name": "Arch Linux",
                "pretty_name": "Arch Linux",
                "version_id": None,
                "filename_version": "2026.12.17",
                "display_version": "Arch Linux (rolling, 2026-12-17)",
                "rolling": True,
            },
            "systems": [
                {"variant": "server", "variant_label": "Server", "arch": "amd64"},
                {"variant": "server", "variant_label": "Server", "arch": "arm64"},
            ],
        },
        {
            "janus_version": version,
            "distro": "ubuntu",
            "suite": "noble",
            "variants": ["server"],
            "archs": ["amd64", "arm64", "armhf", "riscv64"],
            "persistence": "none",
            "output": f"/tmp/janus-{version}-ubuntu-24.04-server.iso",
            "asset_filename": f"janus-{version}-ubuntu-24.04-server.iso",
            "output_size_bytes": 917_946_368,
            "build_date": "2026-12-17",
            "os_version": {
                "distro_id": "ubuntu",
                "name": "Ubuntu",
                "pretty_name": "Ubuntu 24.04 LTS",
                "version_id": "24.04",
                "filename_version": "24.04",
                "display_version": "Ubuntu 24.04 LTS (Noble Numbat)",
                "rolling": False,
            },
            "systems": [
                {"variant": "server", "variant_label": "Server", "arch": "amd64"},
                {"variant": "server", "variant_label": "Server", "arch": "arm64"},
            ],
        },
    ]


class Notes(unittest.TestCase):
    def test_the_changes_come_first(self):
        text = downloads.notes("0.2.0", "## Features\n\n- add bios\n\n")
        self.assertTrue(text.startswith("## Features\n\n- add bios\n\n### Downloads\n"), text)

    def test_includes_organized_direct_links_for_every_asset(self):
        version = "0.6.0"
        text = downloads.notes(version, "- a change\n")
        for heading in (
            "### Downloads",
            "#### Install Scripts & Checksums",
            "#### Linux",
            "#### macOS",
            "#### Windows",
            "#### Prebuilt Multi-Architecture Live ISOs",
        ):
            self.assertIn(heading, text)

        assets = downloads.release_assets(version)
        for asset in assets:
            self.assertIn(downloads.download_url(version, asset), text)

    def test_render_notes_orders_manifests_and_verify_notes_validates(self):
        version = "0.7.0"
        manifests = _sample_manifests(version)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            changes_file = root / "changes.md"
            changes_file.write_text("- a change\n")

            meta_dir = root / "artefacts"
            (meta_dir / "meta").mkdir(parents=True)
            for idx, m in enumerate(manifests):
                (meta_dir / "meta" / f"m{idx}.manifest.json").write_text(json.dumps(m))

            notes_path = root / "notes.md"
            proc = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPTS_DIR / "downloads.py"),
                    "render",
                    version,
                    str(changes_file),
                    str(meta_dir),
                    str(notes_path),
                ],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(proc.returncode, 0)
            notes_text = notes_path.read_text()

            self.assertIn("| Distribution | OS Version | Variants | Architectures | Size | Download |", notes_text)
            self.assertIn("Arch Linux (rolling, 2026-12-17)", notes_text)
            self.assertIn("Ubuntu 24.04 LTS (Noble Numbat)", notes_text)
            self.assertIn("Server + Desktop", notes_text)
            self.assertIn("1.16 GiB", notes_text)
            self.assertIn("875 MiB", notes_text)

            # Deterministic ordering within Ubuntu: server -> desktop -> server+desktop.
            srv_pos = notes_text.index(f"janus-{version}-ubuntu-24.04-server.iso")
            dsk_pos = notes_text.index(f"janus-{version}-ubuntu-24.04-desktop.iso")
            both_pos = notes_text.index(f"janus-{version}-ubuntu-24.04-server-desktop.iso")
            self.assertLess(srv_pos, dsk_pos)
            self.assertLess(dsk_pos, both_pos)

            dist = root / "dist"
            dist.mkdir()
            iso_names = [downloads.manifest_asset_name(m) for m in manifests]
            for asset in downloads.release_assets(version, iso_assets=iso_names):
                (dist / asset).write_text("stub\n")

            self.assertEqual(downloads.verify_notes(notes_path, version, dist, meta_dir), [])

            # Unbacked ISO in dist fails when --manifests is provided.
            (dist / f"janus-{version}-extra.iso").write_text("x\n")
            errs = downloads.verify_notes(notes_path, version, dist, meta_dir)
            self.assertTrue(any("no matching manifest" in e for e in errs), errs)
            (dist / f"janus-{version}-extra.iso").unlink()

            # Manifest pointing to asset missing OS version slug fails.
            bad_meta = root / "bad_meta"
            bad_meta.mkdir()
            bad_m = dict(manifests[0])
            bad_m["asset_filename"] = f"janus-{version}-ubuntu-server-desktop.iso"
            (bad_meta / "bad.manifest.json").write_text(json.dumps(bad_m))
            errs = downloads.verify_notes(notes_path, version, dist, bad_meta)
            self.assertTrue(any("OS version slug" in e for e in errs), errs)

    def test_verify_notes_accepts_complete_dist_and_rejects_mismatches(self):
        version = "0.6.0"
        notes_text = downloads.notes(version, "- a change\n")

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            notes_path = root / "notes.md"
            dist = root / "dist"
            dist.mkdir()
            notes_path.write_text(notes_text)
            for asset in downloads.release_assets(version):
                (dist / asset).write_text("stub\n")

            self.assertEqual(downloads.verify_notes(notes_path, version, dist), [])

            # Extra dist asset missing from notes fails
            (dist / f"janus-{version}-extra.txt").write_text("x\n")
            errs = downloads.verify_notes(notes_path, version, dist)
            self.assertTrue(any("missing direct download link" in e for e in errs), errs)
            (dist / f"janus-{version}-extra.txt").unlink()

            # Missing dist file referenced in notes fails
            (dist / f"janus-{version}-arch.iso").unlink()
            errs = downloads.verify_notes(notes_path, version, dist)
            self.assertTrue(any("does not exist" in e for e in errs), errs)
            (dist / f"janus-{version}-arch.iso").write_text("stub\n")

            # Unversioned asset outside exemption fails
            (dist / "janus-linux.iso").write_text("stub\n")
            errs = downloads.verify_notes(notes_path, version, dist)
            self.assertTrue(any("does not include version" in e for e in errs), errs)
            (dist / "janus-linux.iso").unlink()

            # Link pointing to wrong tag fails
            bad_notes = root / "bad-notes.md"
            bad_notes.write_text(
                notes_text.replace(f"/download/v{version}/SHA256SUMS", "/download/v0.5.0/SHA256SUMS")
            )
            errs = downloads.verify_notes(bad_notes, version, dist)
            self.assertTrue(any("wrong tag" in e or "tag 'v0.5.0'" in e for e in errs), errs)


if __name__ == "__main__":
    unittest.main()
