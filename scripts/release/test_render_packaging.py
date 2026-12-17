import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import importlib.util

SPEC = importlib.util.spec_from_file_location(
    "render_packaging",
    Path(__file__).resolve().with_name("render-packaging.py"),
)
render_packaging = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(render_packaging)


class RenderPackaging(unittest.TestCase):
    def test_formula_and_scoop_use_versioned_archives_and_extract_dirs(self):
        version = "0.6.0"
        targets = [
            ("x86_64-apple-darwin", "tar.gz", "1" * 64),
            ("aarch64-apple-darwin", "tar.gz", "2" * 64),
            ("x86_64-unknown-linux-gnu", "tar.gz", "3" * 64),
            ("aarch64-unknown-linux-gnu", "tar.gz", "4" * 64),
            ("x86_64-pc-windows-msvc", "zip", "5" * 64),
            ("aarch64-pc-windows-msvc", "zip", "6" * 64),
        ]
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            for target, ext, sha in targets:
                name = f"janus-{version}-{target}.{ext}"
                (d / f"{name}.sha256").write_text(f"{sha}  {name}\n")

            rb = render_packaging.formula(version, d)
            for target, ext, sha in targets[:4]:
                name = f"janus-{version}-{target}.{ext}"
                self.assertIn(f"https://github.com/Mearman/janus/releases/download/v{version}/{name}", rb)
                self.assertIn(f'sha256 "{sha}"', rb)

            manifest = render_packaging.scoop(version, d)
            self.assertEqual(manifest["version"], version)
            for arch_key, target, sha in [
                ("64bit", "x86_64-pc-windows-msvc", "5" * 64),
                ("arm64", "aarch64-pc-windows-msvc", "6" * 64),
            ]:
                entry = manifest["architecture"][arch_key]
                name = f"janus-{version}-{target}.zip"
                self.assertEqual(entry["url"], f"https://github.com/Mearman/janus/releases/download/v{version}/{name}")
                self.assertEqual(entry["hash"], sha)
                self.assertEqual(entry["extract_dir"], f"janus-{version}-{target}")

                auto = manifest["autoupdate"]["architecture"][arch_key]
                self.assertEqual(
                    auto["url"],
                    f"https://github.com/Mearman/janus/releases/download/v$version/janus-$version-{target}.zip",
                )
                self.assertEqual(auto["extract_dir"], f"janus-$version-{target}")


if __name__ == "__main__":
    unittest.main()
