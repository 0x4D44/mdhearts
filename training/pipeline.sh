#!/usr/bin/env bash
# Full, deterministic pipeline behind docs/nn.md. Uses at most 2 cores.
# Run from the repository root:  bash training/pipeline.sh
set -euo pipefail

cargo build --release -p hearts-train
T=./target/release/hearts-train
D=training/data
R=training/runs
mkdir -p "$D" "$R"

# --- Baselines (duplicate format vs a field of 3 rule-based bots) ---------------------
for b in random first pimc:20 pimc:100; do
  $T bench --test "$b" --field heuristic --seeds 200 | tee -a "$R/baselines.txt"
done

# --- (a) Imitation of the PIMC teacher -------------------------------------------------
$T gen --actor pimc:100 --games 4000 --seed 1 --threads 2 --out "$D/pimc100" 2> "$R/gen_pimc100.log"
DATA="$D/pimc100.0.hnd $D/pimc100.1.hnd"
for h in 128,128 256,256 512,512,512; do
  $T train --data $DATA --hidden "$h" --epochs 12 --soft-mix 0.5 --seed 1 \
     --out "$R/imit_${h//,/x}.hnn" 2> "$R/train_imit_${h//,/x}.log"
  $T speed --model "$R/imit_${h//,/x}.hnn" | tee -a "$R/speed.txt"
  $T bench --test "nn:$R/imit_${h//,/x}.hnn" --field heuristic --seeds 400 | tee -a "$R/imitation.txt"
done

# DAgger: the network plays, the teacher labels its positions; retrain on both sets.
$T gen --actor "nn:$R/imit_256x256.hnn:1.0" --teacher pimc:100 --games 1500 --seed 100001 \
   --threads 2 --out "$D/dagger1" 2> "$R/gen_dagger1.log"
$T train --data $DATA "$D/dagger1.0.hnd" "$D/dagger1.1.hnd" --hidden 256,256 --epochs 12 \
   --soft-mix 0.5 --seed 1 --out "$R/dagger_256x256.hnn" 2> "$R/train_dagger.log"
$T bench --test "nn:$R/dagger_256x256.hnn" --field heuristic --seeds 400 | tee -a "$R/imitation.txt"

# --- (b) Value head as a leaf evaluator -----------------------------------------------
for depth in 0 1 3; do
  $T bench --test "value:$R/dagger_256x256.hnn:20:$depth" --field heuristic --seeds 200 | tee -a "$R/value.txt"
done

# --- (c) Policy-gradient fine-tuning ---------------------------------------------------
$T rl --init "$R/dagger_256x256.hnn" --iters 60 --games 200 --lr 3e-5 --league heuristic \
   --sup-data "$D/pimc100.0.hnd" --sup-ratio 0.5 --out "$R/rl_256x256.hnn" 2> "$R/rl.log"
$T bench --test "nn:$R/rl_256x256.hnn" --field heuristic --seeds 400 | tee -a "$R/rl.txt"
