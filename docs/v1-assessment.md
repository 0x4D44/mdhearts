# v1 Assessment and Bug Ledger

This review of the v1 codebase (commit `ae2dacd`, Feb 2026) motivated the v2 rewrite.
v1 is preserved in `legacy/` and in git history.

## How strong was the v1 AI?

Method: duplicate format. The test bot sits at one seat against three copies of v1
Normal. Each deal is replayed four times with the test bot rotated through every seat, as
full games to 100 (800 games per row). "Pts/round" is the test bot's points per round
minus the field average, so negative is better. 95% confidence intervals are shown.

| Test bot (vs 3× Normal) | Pts/round vs field | Win rate (25% = parity) | ms/move |
|---|---|---|---|
| Random legal card | +6.29 ± 0.21 | 0.8% | <0.01 |
| Easy (always the first legal card) | +1.47 ± 0.21 | 13.3% | <0.01 |
| **Hard** | **+0.76 ± 0.13** (worse than Normal) | 19.9% | 2.3 |
| Hard, denied the hidden hands | +0.84 ± 0.13 | 16.9% | 2.1 |
| Normal, denied the hidden hands | +0.05 ± 0.08 | 24.6% | 0.2 |
| Search | not measurable: 1.9 s/move, about 5 min per game | | 1,947 |

Findings:

* **Every level above Easy read opponents' real hands.** Normal's trick simulation and
  Hard's rollouts cloned the true round and asked each opponent for its real legal cards.
  The endgame solver *added* sampled cards to the real hands, so opponents held about 26
  cards and the solver almost never returned a move.
* **The peeking barely helped.** A fair Normal scored within noise of the peeking one,
  because the heuristics used the information poorly.
* **Hard was weaker than Normal**, and the "deep search" behind it was not a valid
  algorithm. It applied two-player alpha-beta to a four-player game, counted penalties only
  when the last player won a trick, and evaluated leaves with move-ordering scores.
* **The project's own evaluation tooling could not have detected any of this.**
  `--match-batch` put the *same* difficulty in all four seats, so it measured nothing about
  relative strength. `--match-mixed` made every opponent pass using the test seat's
  difficulty. Neither scored moon shots, and each played only one round per seed.
* **In the shipped Windows UI, Easy, Normal and Hard all ran the same Normal planner**;
  only "Search" was different. The controller had been fixed for this in November 2025,
  but the UI's worker thread kept its own copy of the mapping.

## Code quality (v1)

| Area | Grade | Summary |
|---|---|---|
| Rules engine (`hearts-core`) | C+ | Mostly correct rules and tidy types, but non-atomic mutations, panicking or data-dropping snapshot code, and no tie handling. |
| Win32 UI | C− | Good threading and DPI support; several real bugs, 212 undocumented `unsafe` uses, an 845-line `draw`, and the `hearts-ui` crate unused. |
| AI algorithms | F | Hidden-information use, unsound search, broken endgame solver, and about 130 environment variables. |
| AI code | D | 3,000-line modules, duplicated pipelines, and golden tests pinning code paths that never ran in play. |

Tests: 281 passed and 14 were ignored. Clippy failed on Rust 1.97 (12 new lints). CI
never ran clippy on the Windows-only code.

## Bug ledger: how v2 resolves each critical or high bug

| v1 bug | Severity | v2 resolution |
|---|---|---|
| Bots read opponents' hidden hands | Critical | Bots receive only `PlayerView`, which has no accessor for other hands. Search builds sampled worlds via `world_with_hands`, which validates them against public information (tests: `view_hides_other_hands_and_tracks_passes`, `samples_are_consistent`). |
| Endgame solver merged real and sampled hands, so it never returned a move | Critical | Deleted. v2 search runs on consistent determinized worlds. |
| Deep search: invalid 4-player alpha-beta, wrong penalty attribution, collisions in the position hash | Critical | Deleted. Replaced by determinized Monte Carlo search, benchmarked. |
| UI difficulty mapping ran Normal for Easy and Hard | High | One `make_bot(Difficulty)` used by the session layer; the UI has no planner code (tests: `each_difficulty_builds_its_own_bot`, `bot_jobs_use_the_selected_difficulty`). |
| A rejected pass removed cards from the hand | High | `Round::submit_pass` validates everything before mutating (test: `rejected_pass_changes_nothing`). |
| `play_card` mutated state before its final check | High | `Round::play` validates fully first (test: `must_follow_suit_and_rejected_play_is_atomic`). |
| Snapshot restore panicked on bad JSON or silently emptied hands | High | Saves are `GameRecord`s replayed through validated `apply`; errors are returned (test: `invalid_record_is_rejected_not_panicking`). |
| Restart Round wiped the match scores | High | Restart replays the round's prefix and keeps earlier scores (tests: `restart_round_keeps_earlier_scores_and_replays_the_same_deal`, `undo_returns_to_the_humans_previous_decision`). |
| Ties at game end went to the first seat in order | High | `GameOutcome.winners` lists every tied player (test: `ties_share_the_win`). |
| UI froze on bot timeout (fallback search ran on the UI thread) | High | Budget-based bots with no wall-clock fallback; bots run off the UI thread on native and in a web worker in the browser (tests: `every_level_is_deterministic_and_legal`, `fallback_reply_is_a_legal_move`; checked by playing the web build in headless Chromium). |
| New Game reset the difficulty to an environment default | High | Settings are typed and persisted by the session layer; no environment variables (tests: `new_game_takes_difficulty_and_rules_from_settings`, `round_trips_through_json`). |
| Direct2D device-loss handling incomplete; `?` skipped `EndDraw` | High | Win32 renderer removed; eframe manages the graphics context. |
| `SkipAndLog` timeout fallback looped forever | High | No timeout fallbacks exist in v2. |
| Double free and false `'static` lifetime in window state | High | No `unsafe` code (workspace lint `unsafe_code = "forbid"`). |
| Tracker never removed the bot's own cards from "unseen" and split unseen cards evenly, ignoring hand sizes | High | `PlayerView::unseen()` and `hand_sizes()` come from the engine; the samplers respect sizes, voids and passed cards (tests: `samples_are_consistent`, `sampling_is_uniform_on_a_small_case`). |
| Moon-likelihood logic inverted | Medium | Removed. Moon decisions are made inside search. |
| Queen of spades broke hearts (differs from Windows Hearts) | Medium | Now a rule option, `Rules::queen_breaks_hearts`, off by default. |
| About 134 `MDH_*` environment variables | High (maintainability) | None: no crate reads an environment variable. Typed config structs with serde defaults (test: `configs_round_trip_and_default_missing_fields`). |
