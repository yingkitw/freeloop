# TODO

Open work only. Completed items and session narratives live in `docs/CHANGELOG.md` (updated there, never here).

## Backlog (unprioritized ideas — not commitments)

- **Background sub-agents** — opencode v2.3 style: `spawn_agent` returns immediately, children report when idle, parent keeps working. Real machinery (job table, report channel, turn interleave) — v2, not lean-now.
- **Timeout→background** — a command hitting `timeout_secs` keeps running and reports later instead of pgkill. Needs the same job table; our kill contract is deliberate and safer as default — flag-gated at most.
- **Sandbox escalation** — codex "Elevated Sandbox": a denied command re-runnable once outside confinement with approval. Needs a second approval lane + audit trail; sandbox denial is currently terminal by design.
- **Ghost snapshots** — codex 0.73 git-backed invisible checkpoints per turn. `/undo` backups + `/fork` cover recovery without shadowing the user's git state; revisit only if branches prove too shallow.
- **Session tree** — full parent-linked entry tree (pointer-rewind, fork-on-continue) if `/rewind` TurnBranches prove too shallow.

## Deliberately not adopted

- In-process TS extensions (pi-style) — no JS runtime; MCP is the tool-extension answer.
- Model-based compaction summarization — freeloop compaction is mechanical (zero model calls) on purpose; a `compact_prompt` config key would be dead weight.
- Provider matrix beyond OpenAI-compatible; OAuth login flows.
- CI release-size badge — no hosted CI (owner decision); verification stays local (`cargo test`, `clippy`, `cargo build --release`).
