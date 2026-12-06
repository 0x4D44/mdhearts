#!/usr/bin/env bash
# Assemble "MD Hearts.app" from a built `mdhearts` binary.
#
#   packaging/macos/make_app.sh <mdhearts-binary> <version> <out-dir>
#
# <version> may carry a pre-release suffix (2.0.0-rc.1); the plist gets the
# numeric part, as macOS requires. The bundle is ad-hoc signed when `codesign`
# is available so it launches on Apple Silicon (it is not notarized).
# Prints only the bundle path on stdout, so callers can capture it.
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 <mdhearts-binary> <version> <out-dir>" >&2
  exit 2
fi

bin=$1
version=$2
out=$3
here=$(cd "$(dirname "$0")" && pwd)
icons="$here/../icons"
numeric=${version%%-*}
numeric=${numeric%%+*}

app="$out/MD Hearts.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

install -m 755 "$bin" "$app/Contents/MacOS/mdhearts"
cp "$icons/mdhearts.icns" "$app/Contents/Resources/mdhearts.icns"
sed -e "s/@VERSION@/$numeric/g" -e "s/@BUILD@/$numeric/g" \
  "$here/Info.plist" > "$app/Contents/Info.plist"
printf 'APPL????' > "$app/Contents/PkgInfo"

if command -v plutil > /dev/null; then
  plutil -lint "$app/Contents/Info.plist" >&2
fi
if command -v codesign > /dev/null; then
  codesign --force --deep --sign - --timestamp=none "$app" >&2
fi

echo "$app"
