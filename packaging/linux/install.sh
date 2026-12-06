#!/usr/bin/env bash
# Install MD Hearts for the current user (no root needed).
#
#   ./install.sh                    installs under ~/.local
#   sudo ./install.sh /usr/local    installs system-wide
#
# Uninstall by deleting the files listed at the end of the run.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
prefix=${1:-$HOME/.local}

install -Dm 755 "$here/mdhearts" "$prefix/bin/mdhearts"
install -Dm 755 "$here/mdhearts-cli" "$prefix/bin/mdhearts-cli"
install -Dm 644 "$here/share/applications/mdhearts.desktop" \
  "$prefix/share/applications/mdhearts.desktop"
for icon in "$here"/share/icons/hicolor/*/apps/mdhearts.png; do
  rel=${icon#"$here/"}
  install -Dm 644 "$icon" "$prefix/$rel"
done

if command -v update-desktop-database > /dev/null; then
  update-desktop-database "$prefix/share/applications" 2> /dev/null || true
fi
if command -v gtk-update-icon-cache > /dev/null; then
  gtk-update-icon-cache -q "$prefix/share/icons/hicolor" 2> /dev/null || true
fi

echo "Installed to $prefix:"
echo "  $prefix/bin/mdhearts"
echo "  $prefix/bin/mdhearts-cli"
echo "  $prefix/share/applications/mdhearts.desktop"
echo "  $prefix/share/icons/hicolor/*/apps/mdhearts.png"
case ":$PATH:" in
  *":$prefix/bin:"*) ;;
  *) echo "Note: $prefix/bin is not on your PATH." ;;
esac
