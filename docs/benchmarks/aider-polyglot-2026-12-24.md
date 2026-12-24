# Aider Polyglot (mini-run) — freeloop (2026-12-24)

## Setup (pinned)

| Pin | Value |
|---|---|
| Tasks | first 4 `exercises/practice` entries (alphabetical) × python / rust / go = 12, from `Aider-AI/polyglot-benchmark` @ depth-1 main |
| Harness | custom runner `~/bench-aider/polyglot_exercise.sh` (aider protocol: instructions.md + solution stubs; test files restored pristine before scoring) |
| freeloop | `46e4b1d`, debug binary, `freeloop exec -p <instructions> --approve-shell --jsonl`, one turn per exercise |
| Model | `glm-5.3-flash` via glm (z.ai coding plan), config-default temperature |
| Scoring | language test command exit code: `pytest` / `cargo test -- --include-ignored` / `go test ./...` |
| Note | this is the aider-polyglot task set but a **custom runner** (aider's own harness drives aider itself). Not comparable to aider leaderboard numbers; comparable across freeloop runs. |

## Results — 9/12 (75%)

| Lang | Exercise | Result | Time |
|---|---|---|---|
| python | affine-cipher | PASS | 29s |
| python | beer-song | PASS | 21s |
| python | book-store | PASS | 25s |
| python | bottle-song | PASS | 25s |
| rust | accumulate | PASS | 39s |
| rust | acronym | PASS | 61s |
| rust | alphametics | **FAIL** (0/10 tests) | 375s |
| rust | book-store | PASS | 72s |
| go | alphametics | PASS | 150s |
| go | beer-song | PASS | 39s |
| go | book-store | **FAIL** (panic) | 267s |
| go | bottle-song | **FAIL** (output mismatch) | 32s |

**4/4 python · 3/4 rust · 2/4 go**

## Failure analysis

1. **rust/alphametics (hard algorithm)** — cryptarithm constraint solver: 0/10 tests passed after 375 s (longest run; likely step-cap churn). Consistent with SWE-bench 2148 finding: exhaustive-search/algorithmic tasks are the weak spot, not tool use.
2. **go/book-store (panic)** — compiled but panicked on an input class (index/nil). The agent didn't test its own code against empty/edge baskets before finishing. Ties into the TODO item: self-verify against edge cases.
3. **go/bottle-song (output mismatch)** — verse wording/number-off-by-one; the agent didn't run the tests it had locally available to diff its output.

## What did NOT fail

Instruction reading, file editing, multi-language toolchains (cargo/go/pytest), single-turn headless execution. Median run ~30–60 s per exercise.

## Comparison hooks

- Full 225-exercise polyglot runs on aider leaderboard use docker + their harness — do not compare directly.
- Next run: 20 exercises × 4 languages for a real number; add `--jsonl` token accounting.
