import tempfile
import unittest
from pathlib import Path

import semver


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


if __name__ == "__main__":
    unittest.main()
