# Architecture

```
lib.rs, main.rs         Library + binary; `run()` in lib
cli.rs                  Commands: tui (default), acp, import, migrate (alias `doctor`), exec — types + help text
cli/parse.rs            In-tree argument parser (no `clap`): global-flag pass + per-subcommand parsers
config/                 Provider, env/file/CLI load, validate_work_path
chat.rs                 ApiMessage, UiMessage, ToolCallUi, FileDiffUi
session/                Per-workdir JSON save/load; `export.rs` Markdown/JSON/CSV export, `undo.rs` file-restore
paths.rs                ~/.config/freeloop paths (no directories crate)
provider.rs             `ModelClient` trait + `LlmClient` HTTP impl (SSE→non-stream fallback inside `send`)
provider/http.rs        reqwest client builder, retry/backoff, response-body bounds
provider/stream.rs      SSE reassembly for streaming + tool_calls + reasoning deltas
provider/dialect.rs     `ModelDialect` — per-model response policy (lenient parse + inline `<think>` split)
agent/                  mod, turn, approval, prompt, helpers, workdir_context — tool loop (max 16)
agent/context/          context budget: wire (request window), compact (stored history), tokens (est/usage) — see docs/context.md
skills/                 SKILL.md discovery + rules; `$id` attach + system catalog
commands.rs             `.claude/commands/*.md` → `/name` project slash commands
audit.rs                `.freeloop/audit.log` JSONL of shell-command decisions
memory.rs               `/memory` project/global JSON stores + prompt injection
mentions.rs             @file attach for API user messages (workdir-scoped)
tools/                  schemas, fs/shell/grep, calc (safe arithmetic), diff (similar), ToolOutcome, todo.rs (task list),
                        web.rs (fetch + Brave web_search), background.rs (process-local background_task),
                        redact (secrets), injection (prompt-injection scan on tool output)
mcp/                    stdio MCP client — newline JSON-RPC, lazy spawn, `mcp_call` tool
lsp/                    stdio LSP client — Content-Length framed, didOpen/didChange sync, `lsp` tool
tools/sandbox.rs        `[sandbox]` — seatbelt/bwrap wrap around every spawned child (workspace-write)
opencode/, migrate/    Import + auto-migrate scanners
acp/                    Optional ACP v1/v2 server (feature `acp`)
tui/
  run/ (mod, events, input, observe), app.rs, composer.rs, mentions.rs, slash/, info.rs, theme/, clipboard.rs
  editor.rs             `/editor` — suspend TUI, compose prompt in `$EDITOR`
  highlight/            markdown, syntect, mermaid, `highlight/diff`, `sys.rs`, wrap
  ui/                   chrome (header/input/status), transcript (tools + diff + markdown)
```

## Module graph

Component view (UML `flowchart` — also renders inside the freeloop transcript's ASCII mermaid layout):

```mermaid
flowchart TD
    TUI[tui/]
    ACP[acp/]
    EXEC[exec/]
    AGENT[agent/ — turn loop]
    MODEL[ModelClient]
    LLM[provider/ — LlmClient]
    TOOLS[tools/ mcp/ lsp/ — spawn]
    SAND[sandbox — seatbelt bwrap]
    SUP[config session skills audit]
    API[(provider APIs)]
    PROC[(child processes)]

    TUI --> AGENT
    ACP --> AGENT
    EXEC --> AGENT
    AGENT --> MODEL
    LLM -.->|implements| MODEL
    AGENT --> TOOLS
    AGENT --> SUP
    LLM --> API
    TOOLS --> SAND
    SAND --> PROC
```

## Provider layer

All backends use the same JSON schema (`ChatRequest` / `ChatResponse`). Defaults:

| Provider | Base URL |
|----------|----------|
| glm | `https://api.z.ai/api/paas/v4` |
| kimi | `https://api.moonshot.ai/v1` |
| minimax | `https://api.minimax.io/v1` |
| vercel | `https://ai-gateway.vercel.sh/v1` (Vercel AI Gateway; model ids are `creator/model` slugs like `zai/glm-4.6`) |

URLs omit trailing slashes; paths are joined as `{base}/chat/completions`. Streaming uses SSE; non-stream fallback if the request fails.

## Concurrency

- UI thread: `crossterm::event::read` + `ratatui::draw` (+ mouse scroll / tool click)
- `mpsc` carries `AgentEvent` (`Done`, `Failed`, `Interrupted`, `Refresh`, `Progress`, `CommandApproval`) from `tokio::spawn` agent runs
- Observe callbacks map through `tui/run/observe.rs`; busy status updates use reducers in `tui/run/events.rs` (`apply_stream_refresh`, `apply_stream_progress`)
- One in-flight agent turn (`Busy`); interrupt via `watch` cancel during SSE; user lines typed while busy queue in `App.queued` and dispatch via `tui/run::pump_queued` when the turn ends
- Optional `fallback_client` on `Agent` retries a failed model fetch once (`--fallback-model` / `fallback_model`)
- `[shell].test_command` heal check runs after successful write/edit tools (`agent/turn.rs::heal_plan`/`heal_record`, capped by `heal_steps`)
- Agent `tokio::Mutex` is **not** held across SSE reads; UI transcript is `Arc<Mutex<Vec<UiMessage>>>` for live streaming redraws
- **Lock discipline** (`run_user_turn_shared`): the agent mutex is only held for short record/mutate sections. The model fetch, the batched approval oneshot, tool execution, and heal subprocesses all run with the mutex free — `execute_one_tool_shared` uses `spawn_blocking` for sync tool work and re-locks per call. Holding it across the approval wait deadlocks the TUI (it needs `blocking_lock` to draw the prompt); `tests/approval_turn.rs` guards this.
- One turn loop for all frontends: TUI calls `run_user_turn_shared` with a `ui_tx` channel; ACP can add a separate negotiated `ask_tx` for `ask_user` elicitation without enabling shell approval UI. Exec and unsupported ACP clients keep `ui_tx: None`/`ask_tx: None` and fail closed. ACP sessions hold `Arc<Mutex<Agent>>` and clone it under the sessions lock — the map is free during turns.
- Sub-agents (`spawn_agent`) are in-process child `Agent`s sharing the client's `Arc` — own history/ui buffers, depth-capped at 1, headless approvals, plan mode inherited from the parent. Writable children run in a `codebox` git-worktree sandbox when the binary is available (`agent/codebox.rs`) and auto-merge on a clean finish; `mcp`/`lsp` managers live behind their own `Arc<Mutex>` so the agent lock is never held across a server RPC (same anti-deadlock rule as approvals).
- `ui_history` is capped at 500 messages (`helpers::trim_ui_history`, applied at turn end and session restore) — bounds session JSON and per-frame render cost
- Two context layers: `context::messages_for_api` bounds the **wire** payload (turn backstop 12/200, ≤48k est or window−16k) without touching `api_history`; `auto_compact_context` bounds the **stored** history (stub/drop thresholds, raw estimate) — `/rewind` and session save keep the full record. Dropped turns fold into a **rolling digest** (`context/compact.rs`) injected wire-only into the system prompt; `[context].auto_summary` or `/compact <focus>` upgrades it to a structured LLM summary; a context-overflow error triggers one compact-and-retry (`recover_overflow`). **Nested rules** (`workdir_context::nested_rules_for`): file tools touching a subdirectory load its `AGENTS.md`/`CLAUDE.md` into the tool result's API copy (once per session, dedup persisted); root rule files ride the system prompt at launch

One turn's message flow (UML sequence):

```mermaid
sequenceDiagram
    TUI->>Agent: kick_tx prompt
    Agent->>Model: send SSE stream
    Model-->>Agent: deltas + tool_calls
    Agent->>TUI: CommandApproval / AskUser (ui_tx)
    TUI-->>Agent: oneshot answer
    Agent->>Tools: execute_one_tool (spawn_blocking)
    Tools-->>Agent: ToolOutcome
    Agent->>Model: tool results next step
    Model-->>Agent: final text
    Agent->>TUI: Done + bell
```

## TUI (Codex-aligned patterns)

Reference: [Codex `codex-rs/tui`](https://github.com/openai/codex/tree/main/codex-rs/tui). freeloop uses **ratatui + crossterm** only.

| Area | Implementation |
|------|----------------|
| Transcript | Markdown, syntect, Mermaid, **unified diff** for `write_file` / `patch_file`; **`[sys]`** via `tui/highlight/sys.rs` (not persisted) |
| Tool calls | One `UiMessage` per call; collapse/expand via **`Ctrl+O`** or **click**; `FileDiffUi` on writes |
| Theme | Shared palette `tui/theme/` (roles, diff +/-, code blocks) |
| Composer | Multi-line input, **Ctrl+P/N** history (`tui/composer.rs`) |
| Lifecycle | Busy spinner; **Esc / Ctrl+C** interrupt |
| Slash | Local only (`tui/slash/`): `/help`, `/branch`, `/btw`, `/clear`, `/compact`, `/context`, `/copy`, `/cwd`, `/cd`, `/diff`, `/doctor`, `/editor`, `/export`, `/fork`, `/init`, `/memory`, `/model`, `/plan`, `/quiet`, `/quit`, `/reload`, `/resume`, `/rewind`, `/review`, `/skills`, `/status`, `/theme`, `/todo`, `/trust`, `/undo`, `/yolo` |

Not in v0.1: Codex bottom-pane modals, side-by-side diff pane. Shell exec uses input-pane **y/n** approval when configured (`[shell].require_approval` or allowlist block); one prompt covers all `run_command` calls in a model step (`approval::resolve_shell_approvals`).

## Key dependencies (TUI)

`ratatui`, `crossterm`, `pulldown-cmark` (no default features), `syntect` (optional, `regex-fancy`), `similar`, `reqwest` (`rustls-no-provider` + stream; the process-wide **ring** provider is installed by `provider::http::ensure_tls_provider` — no aws-lc-sys/C toolchain, ~450 KB smaller than reqwest's default aws-lc-rs chain; the IDNA backend is pinned to `idna_adapter = "=1.1.0"` — the unicode-rs stream instead of the default 1.2.x ICU4X stack, −17 lockfile packages for a client that only ever resolves a handful of ASCII API hosts), `tokio` (2 worker threads via `agent_runtime` — one turn in flight, blocking tools use `spawn_blocking`'s pool). ACP adds optional `agent-client-protocol`. `glob_file_search` uses in-tree `glob_pattern` (no `glob` crate).

Build profiles: default is the editor-compatible binary — TUI + ACP v1/v2 + syntect (~5.1 MB release, 5,064,272 B measured 2026-12-30; the IDNA backend swap — `idna_adapter` unicode-rs stream instead of ICU4X — cost +146 KB of runtime tables in exchange for −17 lockfile packages and no ICU4X data-table compile time). `[profile.release]` uses `opt-level = "z"` + `panic = "abort"` + `lto` + `codegen-units = 1` + `strip` — size-for-speed is free here (network-bound agent, no `catch_unwind`, TUI panic hook still runs before abort), and fat LTO beats thin on both axes for this dep set (deps stay bitcode-only; one whole-program codegen pass strips cross-crate dead code that thin LTO + multiple CGUs leaves in — measured 4.85 MB fat vs 7.49 MB thin; `opt-level = "s"` costs +1.2 MB). `--no-default-features --features syntect` is the TUI-only build (~4.0 MB, 4,048,544 B measured 2026-12-20, pre-idna-swap); `--no-default-features` is the smallest TUI (~2.7 MB, 2,739,216 B measured 2026-12-20, pre-idna-swap, plain code fences). ACP is optional only for custom minimal builds because a default TUI-only install silently breaks lightdesktop.

Tests: `tests/docs_sync.rs` (doc drift — tools, slash lists in SPEC+ARCH, context budget constants vs source, tests/ inventory in AGENTS); `tests/provider_fixtures.rs` + `tests/fixtures/` (chat JSON + SSE, including Kimi/GLM/MiniMax tool streams); `tests/support/` (shared mock that records request bodies) backs `tests/approval_turn.rs` (mutex/approval regression), `tests/context_budget.rs` (wire-window + compaction on real requests), `tests/weak_model.rs` (weak→primary escalation), `tests/tui_busy_spec.rs`, `tests/cli.rs` (spawned-binary e2e — isolated HOME, `exec`/`doctor`/`migrate`/`import` vs the support mock). Formal invariants: `src/verify/` — `formalmethods` bounded proofs + proptest (`cargo test verify::`; see `docs/verify.md`). Run locally: `cargo test`, `cargo test --no-default-features --lib`, `cargo build --release`.

## Security notes

- Shell tool runs with user privileges; optional `[shell].allowlist` and interactive approval in TUI (`config.toml`)
- Paths resolved under `workdir`; traversal rejected after canonicalization (`validate_work_path`)