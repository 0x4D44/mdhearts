#!/usr/bin/env bash
set -euo pipefail
shopt -s nullglob

SRC_DIR=${1:-designs/tuning/stage1/compare_release}
OUT="$SRC_DIR/INDEX.md"

if [ ! -d "$SRC_DIR" ]; then
  echo "Source dir not found: $SRC_DIR" >&2
  exit 1
fi

count_rows() {
  local f=$1
  local n
  n=$(wc -l < "$f" | tr -d '[:space:]')
  if [ "$n" -gt 1 ]; then echo $((n - 1)); else echo 0; fi
}

total=0
table_rows=()
for f in "$SRC_DIR"/compare_*.csv; do
  rows=$(count_rows "$f")
  total=$(( total + rows ))
  table_rows+=("| $(basename "$f") | ${rows} |")
done

{
  echo "# Stage1/2 Compare Artifacts (disagreements only)"
  echo
  echo "| File | Rows |"
  echo "|------|------|"
  if [ "${#table_rows[@]}" -gt 0 ]; then
    printf '%s\n' "${table_rows[@]}" | sort
  fi
  echo
  echo "Total disagreement rows: ${total}"
} > "$OUT"

echo "WROTE $OUT"

