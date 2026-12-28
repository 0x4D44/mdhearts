#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
OUT="${1:-$ROOT/web/dist}"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"

mkdir -p "$OUT"
OUT_REAL="$(cd "$OUT" && pwd -P)"
ROOT_REAL="$(cd "$ROOT" && pwd -P)"
WEB_REAL="$(cd "$ROOT/web" && pwd -P)"
if [ "$OUT_REAL" = "$WEB_REAL" ] || [ "$OUT_REAL" = "$ROOT_REAL" ] || [ -e "$OUT_REAL/.git" ]; then
  echo "[mdhearts] Error: output directory must not resolve to $ROOT_REAL, $WEB_REAL, or a git repository (use a staging dir like $ROOT/web/dist)." >&2
  exit 1
fi
OUT="$OUT_REAL"

cd "$ROOT"

if ! command -v rustup >/dev/null 2>&1; then
  echo "[mdhearts] Error: rustup not found. Install Rust via https://rustup.rs" >&2
  exit 1
fi

if ! rustup target list --installed | grep -qx "wasm32-unknown-unknown"; then
  echo "[mdhearts] Error: Rust target wasm32-unknown-unknown is not installed." >&2
  echo "  Install it with: rustup target add wasm32-unknown-unknown" >&2
  exit 1
fi

EXPECTED_WBG_VER="$(awk '/^name = "wasm-bindgen"$/{getline; if (match($0, /"[^"]+"/)) { print substr($0, RSTART+1, RLENGTH-2); exit }}' "$ROOT/Cargo.lock")"
if [ -z "$EXPECTED_WBG_VER" ]; then
  echo "[mdhearts] Error: could not determine wasm-bindgen version from Cargo.lock" >&2
  exit 1
fi

if ! command -v wasm-bindgen >/dev/null 2>&1; then
  echo "[mdhearts] Error: wasm-bindgen CLI not found." >&2
  echo "  Install matching version with: cargo install --locked wasm-bindgen-cli --version $EXPECTED_WBG_VER" >&2
  exit 1
fi

INSTALLED_WBG_VER="$(wasm-bindgen --version | awk '{print $2}')"
if [ "$INSTALLED_WBG_VER" != "$EXPECTED_WBG_VER" ]; then
  echo "[mdhearts] Error: wasm-bindgen CLI version mismatch (installed: $INSTALLED_WBG_VER, Cargo.lock: $EXPECTED_WBG_VER)." >&2
  echo "  Install matching version with: cargo install --locked wasm-bindgen-cli --version $EXPECTED_WBG_VER" >&2
  exit 1
fi

echo "[mdhearts] Building hearts-wasm (wasm32-unknown-unknown --release, simd128)..."
RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C target-feature=+simd128" \
  cargo build --target wasm32-unknown-unknown --release -p hearts-wasm

echo "[mdhearts] Running wasm-bindgen..."
rm -rf "$ROOT/web/pkg"
wasm-bindgen --target web --no-typescript --out-dir "$ROOT/web/pkg" \
  "$TARGET_DIR/wasm32-unknown-unknown/release/hearts_wasm.wasm"

echo "[mdhearts] Staging site into $OUT..."
rm -rf "$OUT/pkg" "$OUT/assets"
mkdir -p "$OUT/pkg" "$OUT/assets"

cp "$ROOT/web/index.html" "$ROOT/web/style.css" "$ROOT/web/app.js" "$ROOT/web/worker.js" "$OUT/"
cp "$ROOT/web/pkg/hearts_wasm.js" "$ROOT/web/pkg/hearts_wasm_bg.wasm" "$OUT/pkg/"

cp "$ROOT/assets/cards.png" "$ROOT/assets/cards.json" "$ROOT/assets/card_back_license.txt" "$OUT/assets/"
for back in \
  card_back_blue.png \
  card_back_red.png \
  card_back_grey.png \
  card_back_retro_01.png \
  card_back_retro_02.png \
  card_back_retro_03.png \
  card_back_retro_04.png \
  card_back_AI_01.png \
  card_back_AI_02.png; do
  cp "$ROOT/assets/$back" "$OUT/assets/"
done

SHA="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
BRANCH="$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo unknown)"
cat > "$OUT/SOURCE.txt" <<EOF
Source: github.com/0x4D44/mdhearts
Branch: $BRANCH
Commit: $SHA
Built:  $(date -u +"%Y-%m-%dT%H:%M:%SZ")
Note:   Built output from crates/hearts-wasm + web/. Edit in mdhearts and run tools/build-web.sh.
EOF

echo "[mdhearts] Done -> $OUT"
ls -lh "$OUT/pkg/"
