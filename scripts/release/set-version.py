#!/usr/bin/env python3
"""Set the workspace version and the exact internal dependency versions in the manifests.

    set-version.py X.Y.Z

Run from the repository root.
"""
import re
import sys
from pathlib import Path


def main():
    version = sys.argv[1]
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        sys.exit(f"not a plain semantic version: {version}")
    root = Path("Cargo.toml")
    text, n = re.subn(r'(?m)^version = "\d+\.\d+\.\d+"', f'version = "{version}"', root.read_text(), count=1)
    if n != 1:
        sys.exit("no workspace version in Cargo.toml")
    root.write_text(text)
    for manifest in Path("crates").glob("*/Cargo.toml"):
        body = manifest.read_text()
        new = re.sub(r'(package = "janusboot-core"[^}]*version = ")=\d+\.\d+\.\d+(")', rf"\g<1>={version}\g<2>", body)
        if new != body:
            manifest.write_text(new)


if __name__ == "__main__":
    main()
