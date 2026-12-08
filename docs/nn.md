# Neural networks for MDHearts

Question from the project owner: should we train our own neural network, small or large, to
play Hearts? This document reports what we built and measured.

**Short answer:** yes to a *small* network and not yet to a large one. A 204k-parameter
MLP trained by imitating our Hard search bot, fine-tuned by reinforcement learning, then
corrected with DAgger labels from the current Hard (section 3d) beats our hand-written
Normal bot by 3.74 points per round (64% wins where 25% is parity) and the previous
network by 2.21 (48% wins). It outscores the 100-world search bot it was first distilled
from, at about 1/60 of the cost (0.011 ms per move), from an 815 KB file that runs
anywhere, including the browser. It does not beat Hard search, and using a network inside
search (as a value function or a policy prior) did not help in our tests. Today the
network is a fast, strong player and a cheap teacher. Search stays the top level.

## 1. What was built

| Piece | Where | Notes |
|---|---|---|
| Feature encoding | `crates/hearts-nn/src/features.rs` | 429 features from a `PlayerView`, all in [0, 1], mostly binary (40–80 non-zeros). Seats relative to the viewer. Versioned (`FEATURE_VERSION`). |
| MLP inference | `crates/hearts-nn/src/net.rs` | ReLU trunk plus three linear heads: play policy (52), pass (52), value (4 relative seats). Plain Rust loops, input-major weights, zero inputs skipped. No BLAS, threads or I/O. Builds for `wasm32-unknown-unknown`. |
| Weight format | `crates/hearts-nn/src/format.rs` | `.hnn`: header, provenance text, layers in f32 or f16, FNV-1a checksum. Rejects feature-version mismatches. The shipped model is embedded with `include_bytes!`. |
| Model API | `crates/hearts-nn/src/lib.rs` | `Model::shipped()`, `policy`, `value`, `values`, `evaluate`, `best_play`, `pass_scores`, `choose_pass`. |
| Teacher bots | `crates/hearts-train/src/{heuristic,pimc}.rs` | A rule-based bot, and PIMC (sample consistent worlds, roll out with the rule bot). Used until the `hearts-ai` search bots land. |
| Data generation | `hearts-train gen` | The actor plays full games and the teacher labels each decision (DAgger when they differ). ~500 bytes per record. |
| Trainer | `hearts-train train` | Hand-written backprop with `ndarray` matmuls (pure-Rust `matrixmultiply`), AdamW, warm-up plus cosine schedule, 2-thread data parallel, deterministic. The gradient is checked against finite differences in a unit test. |
| Evaluation | `hearts-train bench` | Duplicate format: each deal seed is played as 4 full games to 100, with the test bot rotated through every seat. Reports points per round relative to the field (negative is better) and win rate, with 95% CIs over seeds, plus ms/move. |
| Value-leaf search | `hearts-train bench --test value:...` | PIMC whose rollouts are cut after *d* tricks and scored by the value head. |
| RL fine-tuning | `hearts-train rl` | REINFORCE with a learned baseline (the value head) against a league, optionally anchored with imitation rows. |

### Why train in Rust rather than PyTorch

`download.pytorch.org` is blocked here, and the PyPI `torch` wheel for Linux pulls several
GB of CUDA libraries that this CPU-only machine cannot use. The networks are small (≤ 1M
parameters), and a hand-written MLP with batched `matrixmultiply` products trains at about
100k records/s per core, so one epoch over 2M records takes about 20 s on 1–2 cores. Rust
also gives one language end to end. Training, self-play, RL and inference share the same
feature code and forward pass, so there is no export or parity step. The RL loop also needs
the Rust simulator in the inner loop. `training/` therefore holds shell scripts and docs
rather than Python.

## 2. Features

Relative seats: 0 = me, 1 = left (plays after me), 2 = across, 3 = right.

| Block | Size |
|---|---|
| my hand, legal plays, unseen cards | 3 × 52 |
| current-trick cards by relative seat 1..3 | 3 × 52 |
| cards I passed still held by the receiver, plus the receiver's relative seat | 52 + 3 |
| known voids (seats 1..3 × suits) | 12 |
| per seat: points taken / 26, has points, has Q♠ | 12 |
| phase, pass direction, trick position, lead suit, hearts broken, first trick, tricks played | 16 |
| game scores / 128 per seat | 4 |
| suit counts (mine, unseen), unseen penalty, trick penalty, current trick winner | 14 |
| rule flags | 4 |

Datasets store the features quantised to bytes (`x * 255`). The binary features survive
this exactly.

## 3. Results

Every number below comes from a duplicate-format benchmark: each deal is played as four
full games to 100 points, with the test bot rotated through every seat, against three
copies of the field bot. "Δ pts/round" is the test bot's points per round minus the
field's (negative is better), with a 95% confidence interval over deals. Raw output is in
`training/results/`.

### Baselines (field: 3× `hearts-ai` Normal, 1,000 deals = 4,000 games)

| Test bot | Δ pts/round | Win % | ms/move |
|---|---|---|---|
| Random legal card | +11.67 ± 0.14 | 0.4 | 0 |
| First legal card | +8.93 ± 0.14 | 1.1 | 0 |
| `hearts-train` rule-based teacher | +0.70 ± 0.08 | 18.8 | 0 |
| PIMC, 100 worlds (the first imitation teacher) | −1.19 ± 0.08 | 36.7 | 0.64 |

The search levels are measured in `docs/ai.md` (Hard: −8.21 against Normal). An earlier
draft of this document measured against the Normal bot before it was tuned. Those numbers
are not comparable and are replaced here.

### (a) Imitation: policy distillation from search

Each teacher played 4,000 self-play games on 2 cores (2.35M decisions in 28 min for
PIMC-100; 2.14M in 23 min for `hearts-ai` Hard, at its earlier 60-world preset). A
256×256 MLP trained on the teacher-labelled moves, mixing hard and soft targets, for 12
epochs (8–10 min on 1–2 cores).

| Teacher | Agrees with teacher | Pass overlap | Δ pts/round vs Normal | Win % | ms/move |
|---|---|---|---|---|---|
| PIMC, 100 worlds | 79.7% top-1 | 99.4% | −0.86 ± 0.08 | 32.9 | 0.010 |
| `hearts-ai` Hard | 74.8% top-1 | 97.7% | **−1.17 ± 0.09** | 36.7 | 0.012 |

The Hard-taught network agrees less often with its teacher, because Hard is harder to
imitate, but plays better. Head to head against three copies of the PIMC-taught network
it scores −0.11 ± 0.10 with 27.9 ± 1.3% wins. An imitation network can approach its
teacher but not exceed it, which is what reinforcement learning is for.

### (b) Value head as a leaf evaluator

PIMC with 20 worlds whose rollouts stop after *d* tricks and are scored by the value head
(R² 0.45 on held-out positions), against plain 20-world PIMC with full rollouts (field:
3× Normal before it was tuned, 100 deals; the rows are comparable with each other only).

| Leaf evaluation | Δ pts/round | Win % | ms/move |
|---|---|---|---|
| Value head at the root (d = 0) | +1.38 ± 0.36 | 18.1 | 0.62 |
| Value head after 2 tricks | −0.38 ± 0.28 | 29.8 | 0.60 |
| Full policy rollouts (no network) | **−1.88 ± 0.31** | 45.0 | 0.32 |

Rollouts win clearly. Round points are dominated by a few late, high-variance events
(who eats the queen; moon shots), which a 7-point-RMSE value estimate blurs. Rollouts in a
sampled world resolve them exactly, and they are also cheaper here.

### (c) Policy prior inside search

`hearts-ai` Hard (pre-tuning preset) with the shipped network blended into its root
scores (`prior_weight = 2.0`) against the same bot without it (field: 3× Normal, 100
deals): −2.23 ± 0.32 vs −2.27 ± 0.29. **No measurable gain.** With dozens of sampled
worlds per move, the search already finds what the prior suggests.

### (d) Reinforcement learning

`hearts-train rl`: REINFORCE with the value head as baseline, 200 games per iteration,
against a league of the rule-based bot plus frozen snapshots of the learner (one every
25 iterations), anchored with Hard-labelled imitation rows (0.5 per RL row) so it does not
forget. Starting point: the Hard-taught network above.

| Run | Δ pts/round vs Normal | Win % | Head to head against the previous row |
|---|---|---|---|
| Start: Hard imitation | −1.17 ± 0.09 | 36.7 | |
| 60 iterations, lr 3e-5 (2 min) | not measured | | −0.04 ± 0.09, 25.9% wins: no change |
| 500 iterations, lr 1e-4 (14 min, 2 cores) | −1.31 ± 0.09 | 39.4 | **−0.55 ± 0.09, 30.6% wins** (against the start) |
| +500 iterations, Normal added to the league (12 min) (shipped until step 4 below) | −1.47 ± 0.09 | 40.9 | −0.02 ± 0.09, 24.9% wins |

Against the previously shipped PIMC-taught network, the new one scores −0.46 ± 0.10 with
31.4 ± 1.3% wins. The first 500 iterations bring a clear, general gain: the start network
was never in the league, yet the RL network beats it by more than half a point per round.
The second 500 iterations improve the result against Normal (which had joined the league)
but not head to head, so they partly specialize to Normal. Logs are in
`training/results/rl_500.txt` and `rl_1000.txt`; all benchmark lines are in
`training/results/benchmarks_v2.txt`.

#### Step 4: DAgger with the current Hard, then RL (now `shipped.hnn`)

More RL with the old anchor did nothing: 312 further iterations from the shipped network
(league: rule bot, Normal, Easy, snapshots; anchor: the 60-world Hard data) stayed level
with it head to head (+0.02 to +0.08 ± 0.17 at iterations 100–300, 300 deals). The anchor
was the limit, so it was replaced with fresh labels from the **current** Hard preset on the
network's own positions (DAgger: `gen --actor nn:...:1.0 --teacher ai:hard`, 600 games,
~310k decisions, 18–29 min on 2 cores per round). On those positions the old network
agreed with today's Hard on 72% of plays but only **48% of passed cards**: the current
Hard passes very differently (it plans moon shots).

| Model (all 256×256, f32, 815 KB, 0.011 ms/move) | vs 3× Normal | Win % | vs 3× previous shipped | Win % | vs 3× Easy | Win % |
|---|---|---|---|---|---|---|
| Previous shipped (RL, 1000 iterations) | −1.47 ± 0.09 | 40.9 | 0 | 25 | −3.95 ± 0.08 | 70.8 |
| B: RL 400 it. from it, anchor = DAgger round 1 | −1.81 ± 0.10 | 45.0 | −0.44 ± 0.11 | 30.2 | −4.02 ± 0.08 | 70.8 |
| C: RL 500 it. from B, anchor = DAgger rounds 1+2 | −1.90 ± 0.10 | 46.1 | −0.45 ± 0.11 | 30.8 | −4.06 ± 0.08 | 71.9 |
| C + 12 supervised epochs on DAgger 1+2 (lr 1e-4) | **−4.97 ± 0.14** | **73.5** | −1.92 ± 0.16 | 47.1 | −5.69 ± 0.12 | 81.6 |
| **E: RL 300 it. from that (now `shipped.hnn`)** | −3.74 ± 0.12 | 64.4 | **−2.21 ± 0.14** | **48.1** | −5.50 ± 0.11 | 80.9 |

1,000 deals each. The DAgger anchor alone gave RL a signal again (B: −0.44 head to head),
a second DAgger round (C) was level with B (+0.04 ± 0.10). The big step came from
supervised fine-tuning on the DAgger data, which RL cannot do: `hearts-train rl` trains
the play head only, so the pass head had kept the old passes. Two epochs lifted the
pass overlap with Hard from 48% to 58% and scored −0.63 ± 0.14 against C; six epochs
(64%) another −0.23 ± 0.12; twelve (66%) were level with six head to head and better
against Normal. Its games have many moon shots (15–19 per 100 rounds, all players), which
exploits Normal's weak moon defence. A final 300 RL iterations (league adds the previous
shipped network and C) gave up some of that Normal-specific gain but beat it head to head
by −0.71 ± 0.12, and against the previous shipped network it scores **−2.21 ± 0.14 with
48.1 ± 1.5% wins**. That RL network is now `shipped.hnn`, i.e. the Medium level. Against three Hard bots (100 deals) it scores
−0.88 ± 0.33 with 28.9 ± 4.6% wins (the previous network, 200 deals: −0.81 ± 0.22, 23.6 ±
2.8%): it takes fewer points per round than Hard, as before, but its win rate is not
clearly above parity, so it does not yet beat Hard. A wider
network was not tried in this step: the gain came from better labels for passing and
moon play, not from capacity, and the CPU budget went to Hard labelling.
Logs: `training/results/rl_v3_*.txt`, `train_v3_sup12.txt`, `gen_v3_dagger.txt`; benchmarks:
`training/results/benchmarks_v3.txt`.

## 4. Recommendation

1. **Small network: yes, as a fast player and a distillation target.** At 0.011 ms per
   move, 815 KB, plain Rust and wasm-safe, it is a strong opponent that costs nothing to
   run, and distillation from Hard plus RL fine-tuning made it stronger than a 100-world
   search. It is now the **Medium** level. Other candidate uses are instant hints and
   a rollout policy to strengthen search (the limit identified for Expert in `docs/ai.md`).
   DAgger labels from the current Hard were the step-4 win, mostly through passing and
   moon play. Next: more DAgger rounds sized for passing (pass records are only ~6% of
   the data, and pass overlap with Hard is still 66%), and RL that also trains the pass head.
2. **Larger network: not yet.** Imitation is capped by the teacher, so extra capacity only
   pays off with RL, which now works. In step 4 better labels paid off far more than
   longer RL on the old labels did; a 512-wide network is still untried and is a CPU-budget
   question rather than a design one.
3. **LLMs: no.** Hearts has a tiny, fully specified action space, needs strict legality,
   hidden-information reasoning and sub-millisecond decisions on a phone or browser, and
   has an exact simulator for generating unlimited labelled data. A general language
   model would be orders of magnitude slower and larger, and weaker than a 200k-parameter
   specialist trained on this simulator.
4. **Shipping:** keep search as Hard and Expert. Nets as a search prior or value function
   showed no gain at these budgets (the prior was re-tested with the current Expert: +0.01 ±
   0.33 against Hard). `shipped.hnn` is now the step-4 network (DAgger + RL). It is wired into `hearts-ai`
   through `Evaluator`/`NnEvaluator` (enabled by `SearchConfig::prior_weight > 0`) and is
   ready for the experiments above.

## 5. Related work

* **Perfect-information Monte Carlo (PIMC)**, which samples hidden hands and searches each
  world, was popularised by Ginsberg's bridge program GIB (2001). Long et al. (2010)
  analyse why it works well despite its known flaws (strategy fusion, non-locality).
* **Information-set MCTS** (Cowling, Powley and Whitehouse, 2012) searches information
  sets directly instead of independent worlds.
* **Policy distillation** (Rusu et al., 2016) trains a small network to imitate a stronger
  policy, which is what section 3(a) does with a search teacher.
* **Learning for Hearts specifically:** Sturtevant and White (2006) learned Hearts
  evaluation features with reinforcement learning.

## 6. Reproducing

`bash training/pipeline.sh` runs the full pipeline (data generation, training,
evaluation) on at most 2 cores. `hearts-train <command> --help` documents each step.
