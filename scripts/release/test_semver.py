import unittest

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

    def test_includes_prebuilt_isos(self):
        text = semver.notes("0.5.0", [("a1", "feat", None, "add multi-iso releases")])
        self.assertIn("### Prebuilt ISOs", text)
        for iso in ("janus-alpine.iso", "janus-debian.iso", "janus-ubuntu.iso", "janus-fedora.iso"):
            self.assertIn(iso, text)


if __name__ == "__main__":
    unittest.main()
