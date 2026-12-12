#!/bin/sh
# Install janus from the latest GitHub release (Linux and macOS):
#   curl -fsSL https://github.com/Mearman/janus/releases/latest/download/install.sh | sh
# JANUS_VERSION=v0.1.0 picks a release; JANUS_INSTALL_DIR sets the destination (default ~/.local/bin).
set -eu

repo=Mearman/janus
dir=${JANUS_INSTALL_DIR:-$HOME/.local/bin}

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
  Linux-aarch64 | Linux-arm64) target=aarch64-unknown-linux-gnu ;;
  Darwin-x86_64) target=x86_64-apple-darwin ;;
  Darwin-arm64) target=aarch64-apple-darwin ;;
  *) echo "janus: no release for $(uname -s) $(uname -m)" >&2; exit 1 ;;
esac

if [ -n "${JANUS_VERSION:-}" ]; then
  base="https://github.com/$repo/releases/download/$JANUS_VERSION"
else
  base="https://github.com/$repo/releases/latest/download"
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
archive="janus-$target.tar.gz"
curl -fsSL "$base/$archive" -o "$tmp/$archive"
curl -fsSL "$base/$archive.sha256" -o "$tmp/$archive.sha256"

expected=$(cut -d' ' -f1 "$tmp/$archive.sha256")
if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$tmp/$archive" | cut -d' ' -f1)
else
  actual=$(shasum -a 256 "$tmp/$archive" | cut -d' ' -f1)
fi
if [ "$expected" != "$actual" ]; then
  echo "janus: checksum mismatch for $archive" >&2
  exit 1
fi

mkdir -p "$dir"
tar -xzf "$tmp/$archive" -C "$tmp"
for bin in janus janus-helper janus-gui; do
  [ -f "$tmp/janus-$target/$bin" ] && install -m 755 "$tmp/janus-$target/$bin" "$dir/$bin"
done
echo "janus installed to $dir"
case ":$PATH:" in *":$dir:"*) ;; *) echo "add $dir to PATH to run it" ;; esac
