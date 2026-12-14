#!/usr/bin/env bash
set -euo pipefail

# Ultra-fast deterministic smokes for Hard AI sanity.
# Usage: tools/smoke_fast.sh [seed_start]

SEED_START=${1:-100}
COUNT=${SMOKE_COUNT:-2}
OUT_DIR="designs/tuning/stage1/smoke_release"
mkdir -p "$OUT_DIR"

TARGET_DIR="${CARGO_TARGET_DIR:-target}"
BIN="$TARGET_DIR/release/mdhearts"
if [ ! -x "$BIN" ]; then
  echo "Building release mdhearts…" >&2
  cargo build -p hearts-app --bin mdhearts --release >/dev/null
fi

run_smoke() {
  local seat=$1 mix=$2
  local out="${OUT_DIR}/stage1_ci_${seat}_${mix}_smoke_fast1.csv"
  MDH_HARD_DETERMINISTIC=1 \
    "$BIN" --match-mixed "$seat" "$SEED_START" "$COUNT" "$mix" \
    --hard-branch-limit 150 --hard-next-branch-limit 80 --hard-time-cap-ms 5 \
    --stats --out "$out"
  echo "saved: $out"
}

for seat in west east south north; do
  run_smoke "$seat" nnhh
  run_smoke "$seat" hhnn
done

echo "Done. Outputs in $OUT_DIR" >&2
