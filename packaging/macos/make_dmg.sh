#!/usr/bin/env bash
# Wrap an .app bundle in a compressed disk image with an /Applications link.
#
#   packaging/macos/make_dmg.sh <path/to/MD Hearts.app> <out.dmg>
#
# macOS only (uses hdiutil).
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "usage: $0 <app-bundle> <out.dmg>" >&2
  exit 2
fi

app=$1
dmg=$2
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
rm -f "$dmg"
hdiutil create -volname "MD Hearts" -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$dmg"
echo "$dmg"
