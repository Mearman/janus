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
  tag=$JANUS_VERSION
else
  latest_url=$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest")
  tag=${latest_url%%\?*}
  tag=${tag%/}
  tag=${tag##*/}
  if [ -z "$tag" ] || [ "$tag" = "latest" ] || [ "$tag" = "releases" ]; then
    echo "janus: could not resolve latest release tag from $latest_url" >&2
    exit 1
  fi
fi
ver=${tag#v}
base="https://github.com/$repo/releases/download/$tag"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
stem="janus-$ver-$target"
archive="$stem.tar.gz"
if ! curl -fsSL "$base/$archive" -o "$tmp/$archive" 2>/dev/null; then
  # Releases prior to 0.6.0 published unversioned archive filenames and directory names.
  stem="janus-$target"
  archive="$stem.tar.gz"
  curl -fsSL "$base/$archive" -o "$tmp/$archive"
fi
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
  [ -f "$tmp/$stem/$bin" ] && install -m 755 "$tmp/$stem/$bin" "$dir/$bin"
done
echo "janus installed to $dir"
case ":$PATH:" in *":$dir:"*) ;; *) echo "add $dir to PATH to run it" ;; esac
