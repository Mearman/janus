import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import semver

SCRIPTS_DIR = Path(__file__).resolve().parent


class Parse(unittest.TestCase):
    def test_features_and_fixes_are_released(self):
        self.assertEqual(semver.parse("feat(iso): add bios", ""), ("feat", "iso", "add bios"))
        self.assertEqual(semver.parse("fix: stop crash", ""), ("fix", None, "stop crash"))
        self.assertEqual(semver.parse("perf: faster", "")[0], "perf")

    def test_other_types_are_not_released(self):
        for subject in ["docs: x", "chore: x", "ci: x", "test: x", "style: x", "refactor: x", "not conventional"]:
            self.assertIsNone(semver.parse(subject, ""), subject)

    def test_breaking_change_by_bang_or_footer(self):
        self.assertEqual(semver.parse("feat!: drop flag", "")[0], "breaking")
        self.assertEqual(semver.parse("fix: x", "BREAKING CHANGE: gone")[0], "breaking")
        self.assertEqual(semver.parse("chore!: drop old", "")[0], "breaking")


class Bump(unittest.TestCase):
    def test_zero_major_follows_cargo(self):
        self.assertEqual(semver.bump("0.1.0", {"breaking"}), "0.2.0")
        self.assertEqual(semver.bump("0.1.4", {"feat"}), "0.2.0")
        self.assertEqual(semver.bump("0.1.4", {"fix"}), "0.1.5")
        self.assertEqual(semver.bump("0.1.4", {"perf", "fix"}), "0.1.5")

    def test_from_one_point_zero(self):
        self.assertEqual(semver.bump("1.2.3", {"breaking", "feat"}), "2.0.0")
        self.assertEqual(semver.bump("1.2.3", {"feat", "fix"}), "1.3.0")
        self.assertEqual(semver.bump("1.2.3", {"fix"}), "1.2.4")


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
    def test_groups_by_kind_in_order(self):
        text = semver.notes("0.2.0", [("a1", "fix", None, "stop crash"), ("b2", "feat", "iso", "add bios")])
        self.assertLess(text.index("Features"), text.index("Fixes"))
        self.assertIn("- **iso:** add bios (b2)", text)
        self.assertIn("## 0.2.0", text)

    def test_includes_organized_direct_links_for_all_28_assets(self):
        version = "0.6.0"
        text = semver.notes(version, [("a1", "feat", None, "add arch, bazzite, and versioned releases")])
        for heading in (
            "### Downloads",
            "#### Install Scripts & Checksums",
            "#### Linux",
            "#### macOS",
            "#### Windows",
            "#### Prebuilt Multi-Architecture Live ISOs",
        ):
            self.assertIn(heading, text)

        assets = semver.release_assets(version)
        self.assertEqual(len(assets), 28)
        for asset in assets:
            self.assertIn(semver.download_url(version, asset), text)

    def test_render_notes_orders_manifests_and_verify_notes_validates(self):
        version = "0.7.0"
        commits = [("abc123", "feat", "cli", "add OS versions and variants")]
        manifests = _sample_manifests(version)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            commits_file = root / "commits.json"
            commits_file.write_text(json.dumps(commits))

            meta_dir = root / "artefacts"
            (meta_dir / "meta").mkdir(parents=True)
            for idx, m in enumerate(manifests):
                (meta_dir / "meta" / f"m{idx}.manifest.json").write_text(json.dumps(m))

            notes_path = root / "notes.md"
            proc = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPTS_DIR / "semver.py"),
                    "render-notes",
                    version,
                    str(commits_file),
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
            iso_names = [semver.manifest_asset_name(m) for m in manifests]
            for asset in semver.release_assets(version, iso_assets=iso_names):
                (dist / asset).write_text("stub\n")

            self.assertEqual(semver.verify_notes(notes_path, version, dist, meta_dir), [])

            # Unbacked ISO in dist fails when --manifests is provided.
            (dist / f"janus-{version}-extra.iso").write_text("x\n")
            errs = semver.verify_notes(notes_path, version, dist, meta_dir)
            self.assertTrue(any("no matching manifest" in e for e in errs), errs)
            (dist / f"janus-{version}-extra.iso").unlink()

            # Manifest pointing to asset missing OS version slug fails.
            bad_meta = root / "bad_meta"
            bad_meta.mkdir()
            bad_m = dict(manifests[0])
            bad_m["asset_filename"] = f"janus-{version}-ubuntu-server-desktop.iso"
            (bad_meta / "bad.manifest.json").write_text(json.dumps(bad_m))
            errs = semver.verify_notes(notes_path, version, dist, bad_meta)
            self.assertTrue(any("OS version slug" in e for e in errs), errs)

    def test_verify_notes_accepts_complete_dist_and_rejects_mismatches(self):
        version = "0.6.0"
        notes_text = semver.notes(version, [("a1", "feat", None, "release test")])

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            notes_path = root / "notes.md"
            dist = root / "dist"
            dist.mkdir()
            notes_path.write_text(notes_text)
            for asset in semver.release_assets(version):
                (dist / asset).write_text("stub\n")

            self.assertEqual(semver.verify_notes(notes_path, version, dist), [])

            # Extra dist asset missing from notes fails
            (dist / f"janus-{version}-extra.txt").write_text("x\n")
            errs = semver.verify_notes(notes_path, version, dist)
            self.assertTrue(any("missing direct download link" in e for e in errs), errs)
            (dist / f"janus-{version}-extra.txt").unlink()

            # Missing dist file referenced in notes fails
            (dist / f"janus-{version}-arch.iso").unlink()
            errs = semver.verify_notes(notes_path, version, dist)
            self.assertTrue(any("does not exist" in e for e in errs), errs)
            (dist / f"janus-{version}-arch.iso").write_text("stub\n")

            # Unversioned asset outside exemption fails
            (dist / "janus-linux.iso").write_text("stub\n")
            errs = semver.verify_notes(notes_path, version, dist)
            self.assertTrue(any("does not include version" in e for e in errs), errs)
            (dist / "janus-linux.iso").unlink()

            # Link pointing to wrong tag fails
            bad_notes = root / "bad-notes.md"
            bad_notes.write_text(
                notes_text.replace(f"/download/v{version}/SHA256SUMS", "/download/v0.5.0/SHA256SUMS")
            )
            errs = semver.verify_notes(bad_notes, version, dist)
            self.assertTrue(any("wrong tag" in e or "tag 'v0.5.0'" in e for e in errs), errs)

    def test_next_writes_commits_json(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            env = {
                "GIT_AUTHOR_NAME": "Test",
                "GIT_AUTHOR_EMAIL": "test@example.com",
                "GIT_COMMITTER_NAME": "Test",
                "GIT_COMMITTER_EMAIL": "test@example.com",
                "PATH": "/usr/bin:/bin:/usr/local/bin",
            }
            subprocess.run(["git", "init", "-q"], cwd=repo, env=env, check=True)
            (repo / "Cargo.toml").write_text('[workspace.package]\nversion = "0.6.0"\n')
            subprocess.run(["git", "add", "Cargo.toml"], cwd=repo, env=env, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "chore: init"], cwd=repo, env=env, check=True)
            subprocess.run(["git", "tag", "v0.6.0"], cwd=repo, env=env, check=True)
            (repo / "f.txt").write_text("hi\n")
            subprocess.run(["git", "add", "f.txt"], cwd=repo, env=env, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "feat(ui): add variant picker"], cwd=repo, env=env, check=True)

            commits_out = repo / "commits.json"
            proc = subprocess.run(
                [sys.executable, str(SCRIPTS_DIR / "semver.py"), "next", "--commits", str(commits_out)],
                cwd=repo,
                env=env,
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertIn("released=true", proc.stdout)
            self.assertIn("version=0.7.0", proc.stdout)
            data = json.loads(commits_out.read_text())
            self.assertEqual(len(data), 1)
            self.assertEqual(data[0][1:], ["feat", "ui", "add variant picker"])


if __name__ == "__main__":
    unittest.main()
