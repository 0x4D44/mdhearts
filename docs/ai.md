# MDHearts AI (v2)

The bots live in `crates/hearts-ai`; the benchmark and inspection tools in
`crates/hearts-cli` (binary `mdhearts-cli`). Every bot implements `hearts_ai::Bot` and
receives only a `PlayerView`, so no bot can see another player's hand. Bots are
deterministic given their seed, use work budgets (samples, nodes) instead of wall-clock
time, and compile for `wasm32-unknown-unknown`.

```rust
let bot = hearts_ai::make_bot(Difficulty::Hard, seed);            // default config
let bot = hearts_ai::make_bot_with(&AiConfig::Search(SearchConfig::expert()), seed);
```

## Levels

| Level  | Bot            | Algorithm                                                        |
|--------|----------------|------------------------------------------------------------------|
| Easy   | `EasyBot`      | A few fixed rules, no card counting, 10% random cards            |
| Medium | `NetworkBot`   | The shipped `hearts-nn` network's best move, no search (distilled from Hard, RL fine-tuned, then DAgger-corrected with the current Hard; see `docs/nn.md`) |
| Hard   | `SearchBot`    | Determinized Monte Carlo search (PIMC, 60 worlds) with the Medium network playing out half the worlds and the heuristic the rest, opponent-model inference and simulation-scored passing |

Two more bots are kept for benchmarks and as building blocks, but are not offered as
levels: **Normal** (`HeuristicBot`: card-scoring policy with card counting, void
inference, moon attempts and blocking; it is the rollout policy inside search) and
**Expert** (`SearchConfig::expert()`: Hard with 400 worlds, which measured no stronger
than Hard). Saved games and settings that name them load as Medium and Hard.

### The three levels against each other

`hearts-train bench`, same format as below (deals = seeds):

| Test bot | Field (×3) | Deals | Δ pts/round | Win % |
|---|---|---|---|---|
| Medium | Easy | 1000 | −5.50 ± 0.11 | 80.9 ± 1.2 |
| Easy | Medium | 1000 | +4.12 ± 0.11 | 3.1 ± 0.5 |
| Hard | Medium | 200 | −1.92 ± 0.28 | **43.8 ± 3.0** |
| Hard | Normal | 200 | −4.56 ± 0.30 | 73.5 ± 3.0 |
| Hard | Hard (heuristic rollouts, 150 worlds) | 200 | −0.58 ± 0.28 | 27.9 ± 3.0 |
| Hard | Hard (heuristic rollouts, 150 worlds), seeds 2000000+ | 400 | −0.47 ± 0.19 | **30.1 ± 2.1** |
| Hard (network rollouts only, 40 worlds) | Medium | 200 | −2.32 ± 0.27 | 46.9 ± 3.4 |
| Hard (network rollouts only, 40 worlds) | Normal | 200 | −1.68 ± 0.27 | 50.6 ± 3.3 |
| Hard (network rollouts only, 40 worlds) | Hard (heuristic rollouts, 150 worlds) | 200 | +0.09 ± 0.27 | 27.8 ± 2.9 |
| Medium | Hard (network rollouts only, 40 worlds) | 100 | −0.37 ± 0.37 | 26.1 ± 4.2 |
| Hard (heuristic rollouts, 150 worlds) | Normal | 200 | −5.65 ± 0.27 | 81.6 ± 2.6 |
| Hard (heuristic rollouts) | Medium | 200 | −0.16 ± 0.27 | 26.2 ± 2.7 |
| Medium | Hard (heuristic rollouts) | 200 | −0.93 ± 0.26 | 27.3 ± 3.3 |
| Hard (heuristic rollouts, before the moon stopper) | Medium | 200 | +1.12 ± 0.33 | 23.8 ± 2.8 |
| Hard (previous preset) | Medium (previous network) | 200 | −2.36 | 54.0 |

Medium's network was replaced in step 4 of `docs/nn.md` (DAgger with the current Hard,
then RL); it beats the previous network by −2.21 ± 0.14 points per round with 48% wins.

**Hard mixes network and heuristic rollouts.** With heuristic rollouts only, Hard was
level with the new network (26% wins either way round). With the network playing out
every world it won 47% against three Mediums, but only 51% against Normal (the
heuristic-rollout Hard won 82%): its rollouts expected every opponent to play like the
network, so the gain was mostly modelling Medium exactly. The preset now splits the 60
sampled worlds evenly (`rollout.net_share = 0.5`): 44% wins against Medium, 74%
against Normal, and against the previous Hard −0.47 ± 0.19 points per round with 30.1 ± 2.1% wins
(400 fresh deals; 200 earlier deals gave −0.58, 27.9%), about 40–50 ms per move natively. On the web (WebAssembly with SIMD) a
Hard move takes about 1.5× its native time; bots think in a Web Worker, so the slower
moves do not block the UI.

## Measured strength

Duplicate format (`mdhearts-cli bench`): each deal is played as four full games to 100,
with the test bot rotated through every seat, against three copies of the baseline.
"Δ pts/round" is the test bot's points per round minus the field's (negative is better),
with a 95% confidence interval over deals. Win rate parity is 25%. Times are per decision,
native release build, one core.

| Test bot | Baseline (×3) | Deals | Δ pts/round | Win % | Moons /100 rounds | ms/move |
|---|---|---|---|---|---|---|
| Random | Normal | 200 | +11.32 ± 0.30 | 0.6 ± 0.5 | 3.4 | 0.000 |
| Easy | Normal | 200 | +3.29 ± 0.20 | 5.7 ± 1.5 | 0.7 | 0.000 |
| Normal | Easy | 200 | −3.47 ± 0.15 | 69.1 ± 3.1 | 1.1 | 0.001 |
| Hard (previous preset) | Normal | 100 | −2.27 ± 0.29 | 52.5 ± 4.6 | 6.3 | 0.9 |
| **Hard** | Normal | 100 | **−8.21 ± 0.47** | **91.4 ± 2.6** | 27.5 | 6.3 |
| **Hard** | Hard (previous preset) | 100 | −0.18 ± 0.46 | **35.6 ± 4.4** | 11.4 | 5.8 |
| Expert | Hard | 100 | −0.15 ± 0.41 | 28.4 ± 4.5 | 5.7 | 16.8 |
| NN policy (`hearts-nn` shipped = Medium, DAgger + RL) | Normal | 1000 | −3.74 ± 0.12 | 64.4 ± 1.4 | 12.6 | 0.011 |

Reading the table:

* **Each level beats the one below.** Easy loses heavily to Normal, and Hard dominates
  Normal, largely by shooting the moon against it (27.5% of rounds). Normal's moon
  blocking is its main weakness.
* **Against a stronger field the moon-heavy Hard is a variance strategy.** Its points per
  round are level with the previous Hard preset, but it wins clearly more games (35.6%),
  and winning games is what matters.
* **Expert is not yet measurably stronger than Hard** (−0.15 ± 0.41, win 28.4 ± 4.5) at 3×
  the time per move. More worlds alone does not help; see the next steps below.
* **For reference, the v1 bots (which could see hidden hands)** scored +0.76 (Hard) and
  +1.47 (Easy) against v1 Normal. v2 Random loses by +11.3 against v2 Normal, versus +6.3
  against v1 Normal, so the fair v2 Normal is itself much stronger than v1's.

### Expert experiments

Four variants of Expert against three Hard bots (100 deals, seed 1000, same deals for
each). None separates from Hard, so the presets are unchanged:

| Expert variant | Δ pts/round | Win % | ms/move |
|---|---|---|---|
| Sharper opponent inference (`inference_temperature=0.5`) | −0.28 ± 0.36 | 26.8 ± 3.7 | 25 |
| Game wins weighted higher (`eval.game_win_value=60`) | −0.21 ± 0.38 | 29.0 ± 4.2 | 25 |
| Two noisy rollouts per world (`worlds=200, rollouts_per_world=2, rollout_noise=0.1`) | +0.21 ± 0.35 | 26.0 ± 3.9 | 23 |
| Shipped network as a policy prior (`prior_weight=1.0`) | +0.01 ± 0.33 | 24.8 ± 4.0 | 25 |

More samples, sharper inference, a different objective and a learned prior all leave
Expert level with Hard. This points at the shared limit: every world is scored by
rollouts with the same rule-based policy, so extra budget averages the same bias more
precisely. Next steps: a stronger rollout policy (for example the RL network in
`docs/nn.md`, if it can be made fast enough inside search), ISMCTS to reduce strategy
fusion, and better moon blocking in Normal, which also strengthens rollouts.

### Moon-play experiments

`examples/moon_stats.rs` (`cargo run --release -p hearts-ai --example moon_stats -- hard
medium 50 2000`) counts, for a test bot against a field, the rounds in which it chose a
moon plan, how they ended, and the opponents' moon threats (one seat holding every point,
at least 10). Hard against three Medium bots, 50 deals (200 games, 1559 rounds):

* Hard chooses a moon plan at some point in 52% of rounds; 36% of those succeed (18.5
  moons per 100 rounds). A failed attempt costs it 13.0 points taken, +9.4 relative to the
  field, so attempts are still clearly profitable against Medium.
* Mediums shoot 8.5 times per 100 rounds against Hard (2.8 per seat), against 4.8 per
  seat among four Mediums, so Hard already blocks better than Medium.
* Typical blocking failure: with the shooter holding every point, Hard throws its high
  hearts onto the shooter's tricks. Its own rollout continuation never keeps a stopper,
  so the rollouts see the moon succeed either way.

With `hearts-train bench` against three Mediums, Hard won 51.5% (seeds 1000000–099) and
56.4% (1000100–199) on this version, not the 39.4% recorded earlier for that pairing. The knobs added for
moon play (all off by default) and what they measured, against three Mediums on the first
100 seeds (Hard: −2.21 ± 0.59, 51.5 ± 5.4%):

| Variant | Δ pts/round | Win % | Moons /100 rounds |
|---|---|---|---|
| `moon_consider_strength=7` (fewer moon plans) | −1.70 ± 0.44 | 45.2 ± 4.7 | 12.4 |
| `moon_threat_points=6` (a seat holding every point shoots in rollouts) | −1.81 ± 0.59 | 48.2 ± 5.6 | 17.9 |
| `moon_plan_margin=2` | −2.20 ± 0.59 | 51.2 ± 5.5 | 18.2 |
| `policy.moon_keep_stopper=3` | −2.09 ± 0.42 | 51.2 ± 5.1 | 11.7 |
| `policy.moon_keep_stopper=3, policy.moon_alarm_points=5` | −1.63 ± 0.41 | 43.1 ± 5.2 | 10.1 |
| `opponent_policy={moon_alarm_points:5, moon_keep_heart:2}` | −2.59 ± 0.48 | 54.3 ± 4.8 | 15.1 |

The alert opponent model (last row) cuts Hard's moon plans from 52% to 35% of rounds and
raises their success from 36% to 43%. Over 200 seeds against Medium it ties Hard (54.1%
against 54.0% wins, −2.55 against −2.36), it ties Hard head to head (100 deals:
−0.39 ± 0.39, 24.8 ± 4.5%), and it gives up much of the edge over Normal (−5.64 ± 0.43,
78.1 ± 3.5% against Hard's −8.21, 91.4%), because it no longer expects Normal's weak
blocking. Keeping the stopper (`policy.moon_keep_stopper=3`) scores better head to head
(100 deals against three Hards: −0.68 ± 0.33, but 26.4 ± 3.8% wins) and halves Hard's
moon rate. None of these variants won clearly more games than Hard against the previous network.

**Adopted: the stopper.** Against the new Medium network and head to head (200 deals each,
same seeds), keeping the stopper is the best variant, so `SearchConfig::hard()` now sets
`policy.moon_keep_stopper = 3`:

| Hard variant | vs 3× Medium | vs 3× old Hard | vs 3× Normal | Moons /100 rounds vs Normal |
|---|---|---|---|---|
| Previous preset | +1.12 ± 0.33, 23.8% | — | −8.35 ± 0.32, 91.4% | 28.8 |
| Stopper (own play and rollouts) — **new preset** | −0.16 ± 0.27, 26.2% | −1.00 ± 0.24, 28.8% | −5.65 ± 0.27, 81.6% | 15.8 |
| Stopper for its own seat only (`opponent_policy={}`) | +0.58 ± 0.30, 25.6% | — | −6.98 ± 0.30, 88.1% | 21.8 |

The cost is against Normal: the stopper also makes Hard's simulated opponents block, so
it stops exploiting Normal's weak blocking and shoots half as often. Normal is not a
level, and people and the network block better than it does, so the levels that are
offered were preferred.

### Next steps for Hard

- Hard and the network are now about equal. Searching with the network as a policy
  prior (`prior_weight`) or as the opponent model (`rollout.policy=network`) was level or
  only exploited Medium itself; a mixed or sampled opponent model is untried.
- An opponent model learned from what the other players actually do in the game,
  rather than one fixed policy for every opponent.

## Building blocks

### Knowledge and sampling (`knowledge.rs`, `sampler.rs`)
`Knowledge::from_view` derives, for each opponent, the set of cards it may hold:
* suits it failed to follow are removed;
* a seat that led a heart before hearts were broken holds only hearts;
* a penalty-card discard on the first trick (when that is otherwise illegal) means the
  seat holds only penalty cards;
* cards this seat passed (and that are still unplayed) are pinned to the receiver
  (`PlayerView::known_cards_of`).

`Sampler` draws hidden hands **uniformly** among all deals consistent with those
constraints and the hand sizes. Unseen cards are grouped by which opponents may hold
them (at most 7 groups); a dynamic programme over the opponents' remaining capacities
counts completions, and sampling walks that table. Sampling never fails or retries, and
a unit test checks exact uniformity on a small case. Every sample is turned into a
position with `PlayerView::world_with_hands`, which re-validates it.

### Simulator (`sim.rs`)
`Sim` is a copyable bitmask round state (no allocation) used for rollouts and the
endgame solver. A test plays thousands of random rounds in lock-step with
`hearts_core::Round` under all rule variants and checks legal moves, trick winners and
moon-adjusted scores agree exactly.

### Scoring policy (`policy.rs`) — Normal and the rollouts
For each legal card the policy estimates, from the seat's own information only:
* the probability of winning the trick (later players who are not known void may hold
  higher cards and overtake with probability `overtake` each);
* the points that would come with it (points on the table, hearts that must follow, and
  expected discards from players who are or are likely void, including the queen being
  dropped under a high spade);
* the long-term value of getting rid of the card (`queen_danger`, `high_spade_danger`,
  `heart_danger`, `high_card_danger`, scaled by how many lower cards are still out and
  how well the spades are guarded), plus a bonus for creating a void.
The score is `-(P(win) * (point_cost * points + win_cost)) + shed value` and leads get
a small low-card bias and a bonus for leading low spades to flush the queen.

**Moon blocking:** when one opponent holds every point taken so far (at least
`moon_alarm_points`), feeding them points is penalized, while taking a point yourself or
dumping one on a third player earns `moon_block_value`.

`moon_keep_heart` and `moon_keep_stopper` (both 0 by default) keep the highest heart back
against a threat; `moon_keep_stopper` only when the threat is winning the trick and lower
hearts are still out, so that heart can win a heart trick later.

**Moon attempts:** `moon_strength` rates a hand (cards that win by force, heart length,
control of the queen) and is zero once anyone else has a point. Above
`moon_attempt_strength` the bot switches to shooting rules: lead sure winners (long suits,
hearts once broken), win every trick it can, and discard low non-penalty cards.

### Passing (`pass.rs`, `search_pass.rs`)
The heuristic scores all 286 triples as a sum of per-card values (unguarded queen,
ace/king of spades, high hearts, high clubs and diamonds; low spades are kept as queen
guards; the two of clubs is kept) plus a bonus for each side suit emptied. A moon-strength
hand passes its weakest side cards instead.
With `pass_worlds > 0` the search bots re-score the heuristic's top `pass_candidates`
triples by simulation: deal the 39 unseen cards at random, let the other seats pass with
the heuristic, and play each candidate to the end with the rollout policy (same worlds
for all candidates). When the hand is moon-strong (`moon_consider_strength`), moon passes
(keep hearts and control, pass low side cards) are added to the candidates and each
candidate is also played out with a moon plan; a candidate scores its better plan.

### Search (`search.rs`, `endgame.rs`, `inference.rs`)
Perfect-information Monte Carlo:
1. sample `worlds` consistent deals;
2. optionally weight each by how well it explains the opponents' plays this round
   (`inference_temperature`): every past opponent decision is replayed in that world and
   scored with a softmax over the policy scores mixed with a uniform `inference_floor`;
3. for each candidate card, play it and roll the world out with the scoring policy
   (common random numbers across candidates); opponents whose sampled hand is moon-strong
   play the shooting rules, as the Normal bot would;
4. once this seat holds at most `endgame_cards` cards, replace the rollout with an exact
   **max-n** solve (each player maximizes its own utility; interchangeable cards are
   merged). Two-player alpha-beta would be unsound for four players, so it is not used.
   The presets set `endgame_cards = 0`: the solver assumes perfect opponents and measured
   worse than policy rollouts against this field, so it is available but off by default;
5. pick the card with the best weighted mean utility.

The utility of a finished round for a seat is `-(own points - relative_weight * mean of
the others' points)` with moon scoring applied, plus `game_win_value * (win share -
0.25)` when the round ends the game. When the hand is strong (`moon_consider_strength`)
each card is also evaluated with a *moon plan* (this seat keeps shooting in the rollout),
so moon attempts are chosen by simulation, not by a fixed rule. `moon_plan_margin` makes a
moon plan beat the best normal plan by a margin. `moon.rs` decides how the other seats play
in the rollouts: `moon_threat_points` makes a seat that publicly holds every point shoot,
and `opponent_policy` gives the other seats (in rollouts and inference) their own
`PolicyConfig`, for example a more alert blocker than Normal.

`Evaluator` is the plug-in point for a learned model: `SearchBot::with_evaluator`
attaches one, and its policy prior (probability of each legal card) is added to the root
scores with weight `prior_weight`. `NnEvaluator` adapts the `hearts-nn` model;
`make_bot_with` attaches the shipped network automatically when `prior_weight > 0`. The
default presets keep it at 0 (see the results below).

### Network rollouts (`net_rollout.rs`)

`rollout.policy = network` lets the shipped network (the Medium bot) play the rollouts
instead of the heuristic, for `net_tricks` tricks after the root position (then the
heuristic), for every seat or only the opponents (`net_seats`). The searching seat keeps
the heuristic shooting rules while it evaluates a moon plan. The network's features are
encoded straight from `Sim` plus the root's public information (scores, pass direction,
who took the queen, each seat's own pass knowledge), with reusable buffers; a unit test
checks they equal `hearts_nn::encode` of the real `PlayerView` on thousands of random
positions and that the chosen card equals `Model::best_play`. Each simulated seat uses
only its own sampled hand plus public information; the passes between the two seats not
involved in the searching seat's exchange are not part of a sampled world, so those
seats encode an empty pass block. The default (`heuristic`) leaves Hard unchanged.

One network decision costs about 10 µs, so network rollouts are 5–8× slower than
heuristic ones. Results (deals = seeds; vs Hard: `mdhearts-cli bench --seed 1000`; vs
Medium: `hearts-train bench --field ai:medium`, default seed start, `netroll:W:N` spec;
ms/move measured on a shared, loaded machine):

| Test bot | Field (×3) | Deals | Δ pts/round | Win % | ms/move |
|---|---|---|---|---|---|
| Hard, network for the current trick only (`net_tricks=1`) | Hard | 40 | −0.49 ± 0.69 | 28.7 ± 6.7 | 21 |
| Hard, `worlds=100, net_tricks=3` | Hard | 40 | −0.52 ± 0.70 | 25.9 ± 7.0 | 48 |
| Hard, `worlds=40`, network for the whole rollout | Hard | 40 | −0.25 ± 0.67 | 26.6 ± 6.5 | 53 |
| Hard (current preset) | Medium | 100 | −2.21 ± 0.59 | 51.5 ± 5.4 | 7.9 |
| Hard, `worlds=40`, network for the whole rollout | Medium | 100 | **−5.41 ± 0.60** | **75.8 ± 4.3** | 56 |

Against Hard the network rollouts are level with heuristic rollouts at every budget
tried. Against Medium they are much stronger, because the rollouts then model the
opponents exactly (the Medium bot *is* the network): the search finds and exploits its
weaknesses, mostly by shooting the moon (27 per 100 rounds). A better rollout policy is
therefore mainly a better *opponent model*; whether it helps against people is
untested, so the presets keep heuristic rollouts.

## Configuration

`AiConfig` (serde, `#[serde(tag = "kind")]`) is one of `random`, `easy(EasyConfig)`,
`heuristic(HeuristicConfig)` or `search(SearchConfig)`. Every struct has defaults for
missing fields, so a JSON file only needs the knobs it changes:

```json
{ "kind": "search", "worlds": 400, "inference_temperature": 1.0 }
```

| Struct | Knobs |
|---|---|
| `EasyConfig` | `mistake_rate` |
| `PolicyConfig` | `point_cost`, `win_cost`, `overtake`, `queen_danger`, `high_spade_danger`, `heart_danger`, `high_card_danger`, `void_bonus`, `flush_queen_bonus`, `lead_rank_cost`, `moon_alarm_points`, `moon_feed_cost`, `moon_block_value`, `moon_keep_heart`, `moon_keep_stopper`, `moon_attempt_strength` |
| `PassConfig` | `queen`, `high_spade`, `heart_rank`, `rank`, `void_bonus`, `queen_guard` |
| `HeuristicConfig` | `policy`, `pass`, `near_target_caution`, `attempt_moons` |
| `EvalConfig` | `relative_weight`, `game_win_value` |
| `SearchConfig` | `worlds`, `rollouts_per_world`, `endgame_cards`, `endgame_node_limit`, `consider_moon`, `moon_consider_strength`, `rollout_noise`, `inference_temperature`, `inference_floor`, `pass_worlds`, `pass_candidates`, `prior_weight`, `moon_threat_points`, `opponent_policy`, `moon_plan_margin`, `policy`, `pass`, `eval`, `rollout` (`policy` = `heuristic`\|`network`, `net_seats` = `all`\|`opponents`, `net_tricks`) |

`SearchConfig::hard()` and `SearchConfig::expert()` are the presets used by the levels.

## Benchmarking

```bash
cargo build --release -p hearts-cli
target/release/mdhearts-cli bench --test hard --baseline normal --deals 200 --seed 1000 --threads 2
# configs: level name, JSON file or inline JSON, plus dotted overrides
target/release/mdhearts-cli bench --test "hard,worlds=300,policy.overtake=0.5" --baseline normal --deals 100
target/release/mdhearts-cli explain --bot expert --seed 3 --after 20     # ranked decision
target/release/mdhearts-cli play --bots "expert;hard;normal;easy" --seed 1 --out game.json
target/release/mdhearts-cli replay game.json --tricks
```

`bench` uses the duplicate format (see `hearts_ai::arena`): each deal seed is played as
four full games to 100 with the test bot rotated through every seat against three
baseline bots. It reports the test bot's points per round minus the field average
(negative = better) and its win rate (25% = parity), each with a 95% confidence interval
over deals, plus moon rates and milliseconds per decision. The library functions
(`arena::play_game`, `play_duplicate`, `summarize`) are single-threaded and clock-free;
the CLI adds threads and timing.
