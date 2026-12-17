#!/usr/bin/env python3
"""Write the Homebrew formula and Scoop manifest for a release.

    render-packaging.py VERSION CHECKSUM_DIR

CHECKSUM_DIR holds the `janus-<version>-<target>.tar.gz.sha256` and `janus-<version>-<target>.zip.sha256` files of the release.
The repository is itself the tap (Formula/janus.rb) and the bucket (bucket/janus.json).
"""
import json
import sys
from pathlib import Path

REPO = "Mearman/janus"


def digest(directory, name):
    return (directory / f"{name}.sha256").read_text().split()[0]


def formula(version, d):
    base = f"https://github.com/{REPO}/releases/download/v{version}"

    def block(os_name, arch, target):
        name = f"janus-{version}-{target}.tar.gz"
        return (
            f"    on_{arch} do\n"
            f'      url "{base}/{name}"\n'
            f'      sha256 "{digest(d, name)}"\n'
            f"    end\n"
        )

    return (
        "class Janus < Formula\n"
        '  desc "Build one bootable medium that boots machines of several CPU architectures"\n'
        f'  homepage "https://github.com/{REPO}"\n'
        f'  version "{version}"\n'
        '  license any_of: ["MIT", "Apache-2.0"]\n\n'
        "  on_macos do\n"
        + block("macos", "intel", "x86_64-apple-darwin")
        + block("macos", "arm", "aarch64-apple-darwin")
        + "  end\n\n  on_linux do\n"
        + block("linux", "intel", "x86_64-unknown-linux-gnu")
        + block("linux", "arm", "aarch64-unknown-linux-gnu")
        + "  end\n\n"
        "  def install\n"
        '    bin.install "janus"\n'
        '    bin.install "janus-helper" if File.exist?("janus-helper")\n'
        '    bin.install "janus-gui" if File.exist?("janus-gui")\n'
        "  end\n\n"
        "  test do\n"
        '    assert_match "janus", shell_output("#{bin}/janus --version")\n'
        "  end\n"
        "end\n"
    )


def scoop(version, d):
    base = f"https://github.com/{REPO}/releases/download/v{version}"

    def arch(target):
        name = f"janus-{version}-{target}.zip"
        return {"url": f"{base}/{name}", "hash": digest(d, name), "extract_dir": f"janus-{version}-{target}"}

    return {
        "version": version,
        "description": "Build one bootable medium that boots machines of several CPU architectures",
        "homepage": f"https://github.com/{REPO}",
        "license": "MIT OR Apache-2.0",
        "architecture": {
            "64bit": arch("x86_64-pc-windows-msvc"),
            "arm64": arch("aarch64-pc-windows-msvc"),
        },
        "bin": "janus.exe",
        "checkver": {"github": f"https://github.com/{REPO}"},
        "autoupdate": {
            "architecture": {
                "64bit": {
                    "url": f"https://github.com/{REPO}/releases/download/v$version/janus-$version-x86_64-pc-windows-msvc.zip",
                    "extract_dir": "janus-$version-x86_64-pc-windows-msvc",
                },
                "arm64": {
                    "url": f"https://github.com/{REPO}/releases/download/v$version/janus-$version-aarch64-pc-windows-msvc.zip",
                    "extract_dir": "janus-$version-aarch64-pc-windows-msvc",
                },
            }
        },
    }


def main():
    version, d = sys.argv[1], Path(sys.argv[2])
    Path("Formula").mkdir(exist_ok=True)
    Path("Formula/janus.rb").write_text(formula(version, d))
    Path("bucket").mkdir(exist_ok=True)
    Path("bucket/janus.json").write_text(json.dumps(scoop(version, d), indent=2) + "\n")


if __name__ == "__main__":
    main()
