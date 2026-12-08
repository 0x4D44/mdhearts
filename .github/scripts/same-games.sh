#!/usr/bin/env bash
# Native and WebAssembly builds must play identical games (determinism across targets).
set -euo pipefail
native=target/release/mdhearts-cli
wasm=target/wasm32-wasip1/release/mdhearts-cli.wasm
for bots in easy,normal,medium,hard hard,hard,medium,medium; do
  for seed in 1 2; do
    a=$("$native" play --bots "$bots" --seed "$seed")
    b=$(node --no-warnings .github/scripts/wasi-run.mjs "$wasm" play --bots "$bots" --seed "$seed")
    if [ "$a" != "$b" ]; then
      echo "native and wasm differ: bots=$bots seed=$seed"; diff <(echo "$a") <(echo "$b") || true; exit 1
    fi
    echo "same: bots=$bots seed=$seed"
  done
done
