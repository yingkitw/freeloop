# TODO

Open work only. Completed items and session narratives live in `docs/CHANGELOG.md` (updated there, never here).

## Backlog (unprioritized ideas — not commitments)

- **`/effort` slash command + exec `--thinking` flag (intel round 14, 2026-12-30 — CC `/effort` + Shift+Up/Down, Codex `--effort` on exec/review 0.180)**: reasoning effort is currently config-file-only (`thinking` → `reasoning_effort` sent verbatim); both major peers now ship mid-session overrides. Lean shape: `/effort high|medium|low|off` mutates the agent's effective effort for subsequent requests (session-scoped, `/model`-adjacent), `freeloop exec --thinking <v>` flags it for headless runs. README/SPEC slash tables + docs_sync in the same commit.

- **Background sub-agents** — opencode v2.3 style: `spawn_agent` returns immediately, children report when idle, parent keeps working. Real machinery (job table, report channel, turn interleave) — v2, not lean-now.
- **Timeout→background** — a command hitting `timeout_secs` keeps running and reports later instead of pgkill. Needs the same job table; our kill contract is deliberate and safer as default — flag-gated at most.
- **Sandbox escalation** — codex "Elevated Sandbox": a denied command re-runnable once outside confinement with approval. Needs a second approval lane + audit trail; sandbox denial is currently terminal by design.
- **Ghost snapshots** — codex 0.73 git-backed invisible checkpoints per turn. `/undo` backups + `/fork` cover recovery without shadowing the user's git state; revisit only if branches prove too shallow.
- **Session tree** — full parent-linked entry tree (pointer-rewind, fork-on-continue) if `/rewind` TurnBranches prove too shallow.

- **SWE-bench gap fixes (2026-12-24, first benchmark run — docs/benchmarks/swebench-lite-2026-12-24.md)**: two items came out of the run's failure analysis. **PARKED 2026-12-30 (owner decision) — revisit at the next scheduled benchmark run.**
    - **Issue-scope checklist for multi-part issues** — on 2148-style issues (two assertion-bearing halves) the agent fixed the first recognisable half (exception wrapping) and stopped, missing the auth-on-redirect tests (F2P 8/10, gold control scored 9/10 on the same env). **Prompt mechanism shipped (2026-12-24)**: the system prompt now requires full-task coverage ("address every one and re-check your changes against the full task text before finishing"). Validate on the next benchmark run; escalate to a weak-model self-review pass (diffing patch vs issue sentences) only if the gap persists.
    - **Benchmark env noise floor** — locally-built arm64 SWE-bench envs flake 1–2 network/SSL P2P tests per run (pyopenssl_redirect / stream_timeout / unicode_get rotate); gold patches don't resolve under the same noise. For future runs: one retry for unresolved instances (flaky if it passes on retry) or score on official x86_64 images under x86 hardware.

## Deliberately not adopted

- In-process TS extensions (pi-style) — no JS runtime; MCP is the tool-extension answer.
- Model-based compaction summarization — freeloop compaction is mechanical (zero model calls) on purpose; a `compact_prompt` config key would be dead weight.
- Provider matrix beyond OpenAI-compatible; OAuth login flows.
- CI release-size badge — no hosted CI (owner decision); verification stays local (`cargo test`, `clippy`, `cargo build --release`).
