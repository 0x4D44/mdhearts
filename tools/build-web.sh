#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${1:-$ROOT/web/dist}"

cd "$ROOT"

echo "[mdhearts] Building hearts-wasm (wasm32-unknown-unknown --release)..."
cargo build --target wasm32-unknown-unknown --release -p hearts-wasm

echo "[mdhearts] Running wasm-bindgen..."
rm -rf "$ROOT/web/pkg"
wasm-bindgen --target web --no-typescript --out-dir "$ROOT/web/pkg" \
  "$ROOT/target/wasm32-unknown-unknown/release/hearts_wasm.wasm"

echo "[mdhearts] Staging site into $OUT..."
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

SHA="$(git rev-parse --short HEAD)"
BRANCH="$(git rev-parse --abbrev-ref HEAD)"
cat > "$OUT/SOURCE.txt" <<EOF
Source: github.com/0x4D44/mdhearts
Branch: $BRANCH
Commit: $SHA
Built:  $(date -u +"%Y-%m-%dT%H:%M:%SZ")
Note:   Built output from crates/hearts-wasm + web/. Edit in mdhearts and run tools/build-web.sh.
EOF

echo "[mdhearts] Done -> $OUT"
ls -lh "$OUT/pkg/"
