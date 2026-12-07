---
name: AI Tuning Proposal
about: Propose a change to AI weights, heuristics or search and how to validate it
title: "AI Tuning: <short description>"
labels: enhancement, ai
assignees: ''
---

## Summary
Which level changes (Easy / Normal / Hard / Expert) and what the change is meant to improve.

## Evidence
Paste the `mdhearts-cli bench` results (duplicate format, same `--seed` and `--deals` for
before and after). Config overrides can be given inline, for example
`--test "hard,worlds=300,policy.overtake=0.5"`.

- Before (current preset vs baseline):
- After (proposed config vs baseline):
- Head-to-head (proposed vs current):
- Time per move (ms):

Example decisions, if useful: `mdhearts-cli explain --bot hard --seed <n> --after <k>`.

## Tests
- Unit tests added or updated:
- Determinism: same seed gives the same decisions.

## Rollout
Change the preset in `crates/hearts-ai/src/config.rs` only if the benchmark improves
outside the confidence interval, and update the table in `docs/ai.md`.
