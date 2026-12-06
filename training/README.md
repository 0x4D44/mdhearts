# training/

Reproducible training pipeline for the `hearts-nn` networks. Training is pure Rust
(`crates/hearts-train`). There is no Python step. See `docs/nn.md` for why and for results.

Everything is deterministic given the seeds and thread counts below. Each command uses at
most `--threads` cores (default 2).

```bash
cargo build --release -p hearts-train
T=./target/release/hearts-train

# 1. Teacher self-play data (PIMC, 100 sampled worlds per move; ~2.2M records, ~1.1 GB).
#    Thread t writes training/data/pimc100.t.hnd
$T gen --actor pimc:100 --games 4000 --seed 1 --threads 2 --out training/data/pimc100

# 2. Supervised imitation + value head (policy, pass and value heads share one trunk).
$T train --data training/data/pimc100.0.hnd training/data/pimc100.1.hnd \
   --hidden 256,256 --epochs 12 --batch 512 --lr 1e-3 --soft-mix 0.5 --seed 1 \
   --out training/runs/imit_256.hnn

# 3. Duplicate-format benchmark (test bot rotated through all four seats, full games).
$T bench --test nn:training/runs/imit_256.hnn --field heuristic --seeds 400
$T bench --test nn:training/runs/imit_256.hnn --field pimc:20 --seeds 200

# 4. Value head as a leaf evaluator inside determinized search (experiment b).
$T bench --test value:training/runs/imit_256.hnn:20:0 --field heuristic --seeds 200

# 5. Policy-gradient fine-tuning against a league (experiment c).
$T rl --init training/runs/imit_256.hnn --iters 60 --games 200 --lr 3e-5 \
   --league heuristic,pimc:10 --sup-data training/data/pimc100.0.hnd --sup-ratio 0.5 \
   --out training/runs/rl_256.hnn

# 6. Ship: copy the chosen model (f16 halves the size) into the crate.
$T train ... --dtype f16 --out crates/hearts-nn/weights/shipped.hnn
```

Other commands: `metrics` (validation metrics of a model on a dataset), `speed`
(inference ms/move and size), `init` (random model). `hearts-train <cmd> --help` lists
all flags.

## Bot specs

`random`, `first`, `heuristic`, `pimc[:WORLDS]`, `nn:PATH[:TEMP]`, `nn:shipped`,
`value:PATH[:WORLDS[:DEPTH]]`, `ai:easy|normal|hard|expert` (the `hearts-ai` bots).

## Files

* `data/` and `runs/` are git-ignored (datasets are ~500 bytes per record).
* Dataset format: `crates/hearts-train/src/data.rs`. Weight format:
  `crates/hearts-nn/src/format.rs`.
* `pipeline.sh` runs the full pipeline used for `docs/nn.md`.
