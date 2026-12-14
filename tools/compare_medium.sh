#!/usr/bin/env bash
set -euo pipefail

# Medium-size Normal vs Hard compare with fast Hard limits.
# Usage: tools/compare_medium.sh [seed_start] [count]

SEED_START=${1:-500}
COUNT=${2:-10}

TARGET_DIR="${CARGO_TARGET_DIR:-target}"
BIN="$TARGET_DIR/release/mdhearts"
if [ ! -x "$BIN" ]; then
  echo "Building release mdhearts…" >&2
  cargo build -p hearts-app --bin mdhearts --release >/dev/null
fi

OUT_DIR="designs/tuning/stage1/compare_release"
mkdir -p "$OUT_DIR"

FAST=(--hard-branch-limit 150 --hard-next-branch-limit 80 --hard-time-cap-ms 5)

run() {
  local seat=$1
  local out="${OUT_DIR}/compare_hard_${seat}_s${SEED_START}_n${COUNT}.csv"
  echo "compare hard ${seat} -> ${out}" >&2
  MDH_HARD_DETERMINISTIC=1 \
    "$BIN" --compare-batch "$seat" "$SEED_START" "$COUNT" --only-disagree --out "$out" "${FAST[@]}"
}

for seat in west east south north; do
  run "$seat"
done

echo "Done. Compare CSVs in $OUT_DIR" >&2
