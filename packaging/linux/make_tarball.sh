#!/usr/bin/env bash
# Package release binaries into mdhearts-<version>-linux-x86_64.tar.gz.
#
#   packaging/linux/make_tarball.sh <release-dir> <version> <out-dir>
#
# <release-dir> holds the built `mdhearts` and `mdhearts-cli` binaries
# (normally target/release). Prints the path of the tarball.
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 <release-dir> <version> <out-dir>" >&2
  exit 2
fi

release=$1
version=$2
out=$3
here=$(cd "$(dirname "$0")" && pwd)
root="$here/../.."
name="mdhearts-$version-linux-x86_64"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

dir="$stage/$name"
mkdir -p "$dir/share/applications" "$dir/share/icons/hicolor"
install -m 755 "$release/mdhearts" "$release/mdhearts-cli" "$dir/"
install -m 755 "$here/install.sh" "$dir/install.sh"
install -m 644 "$here/mdhearts.desktop" "$dir/share/applications/"
for size in 32 48 64 128 256 512; do
  mkdir -p "$dir/share/icons/hicolor/${size}x${size}/apps"
  install -m 644 "$here/../icons/png/mdhearts-$size.png" \
    "$dir/share/icons/hicolor/${size}x${size}/apps/mdhearts.png"
done
for doc in README.md LICENSE LICENSE.md CHANGELOG.md; do
  if [[ -f "$root/$doc" ]]; then install -m 644 "$root/$doc" "$dir/"; fi
done

mkdir -p "$out"
tarball="$(cd "$out" && pwd)/$name.tar.gz"
tar -C "$stage" -czf "$tarball" "$name"
echo "$tarball"
