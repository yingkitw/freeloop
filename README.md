# freeloop

A minimal terminal coding agent inspired by pi / opencode. Single Rust binary, OpenAI-compatible chat + tools against **GLM (Z.AI)**, **Kimi (Moonshot)**, **MiniMax**, and the **Vercel AI Gateway**.

## Install

```bash
# From crates.io — full binary (default: TUI + ACP v1/v2 + syntect) — ~4.8 MB
cargo install freeloop

# Or from source:
cargo install --path .

# TUI + syntect without ACP — ~4.0 MB
cargo install --path . --no-default-features --features syntect

# Smallest TUI (~2.7 MB, plain code fences)
cargo install --path . --no-default-features
```

## API keys

Set one key for your provider (or use flags / config file):

| Provider | Environment variable |
|----------|----------------------|
| GLM      | `ZAI_API_KEY` or `GLM_API_KEY` |
| Kimi     | `MOONSHOT_API_KEY` |
| MiniMax  | `MINIMAX_API_KEY` |
| Vercel AI Gateway | `AI_GATEWAY_API_KEY` or `VERCEL_AI_GATEWAY_API_KEY` |

Optional config: `~/.config/freeloop/config.toml` (see `config.example.toml`). Optional `[shell].allowlist` prefixes restrict `run_command`; `require_approval = true` or an allowlist block triggers a **y/n** prompt in the TUI before the shell runs. Web search is optional too: set `BRAVE_SEARCH_API_KEY` (or `[web].brave_api_key`) to enable the `web_search` tool.

## Usage

```bash
# First run: auto-imports from OpenCode / Claude Code / Codex / Aider / pi / Cursor on this machine
export MOONSHOT_API_KEY=...   # if not already in imported config
freeloop --model kimi-k2-0905-preview

# See what would migrate
freeloop migrate --dry-run

# Setup health (keys, workdir, rg)
freeloop doctor --check

# One-shot prompt (no TUI); add --approve-shell for scripts with shell tools
freeloop exec -p "summarize this repo in one paragraph"
freeloop exec -p "run cargo test" --approve-shell --json
freeloop exec -p "summarize src" --jsonl   # streaming turn/item JSONL events

# Install skills/commands from a repo or local dir (~/.config/freeloop/skills, ~/.claude/commands)
freeloop add https://github.com/user/agent-resources
freeloop add ./my-skills

# Trust this repo's .freeloop/config.toml for one run (or /trust inside the TUI to persist)
freeloop --trust

# same as: freeloop tui --provider kimi

# GLM
# Pay-as-you-go keys: default host https://api.z.ai/api/paas/v4
export ZAI_API_KEY=...
freeloop --provider glm --model glm-4.6

# GLM Coding Plan keys live on a different host. freeloop retries there
# automatically when the pay-as-you-go host answers "insufficient balance",
# but pin it to skip the wasted request every session:
#   [endpoints]
#   glm = "https://api.z.ai/api/coding/paas/v4"

# MiniMax
export MINIMAX_API_KEY=...
freeloop --provider minimax --model MiniMax-M2.1

# Vercel AI Gateway — one key for hundreds of models; ids are creator/model
# slugs (browse https://vercel.com/ai-gateway/models or run /model in the TUI)
export AI_GATEWAY_API_KEY=...
freeloop --provider vercel --model zai/glm-4.6

# Custom base URL (proxy / China endpoint)
freeloop --provider kimi --base-url https://api.moonshot.cn/v1
```

### Keys in TUI

- `Enter` — send message (supports multi-line input; **paste** multi-line with Cmd/Ctrl+V)
- `Shift+Enter` or `Ctrl+J` — newline in the composer
- `/copy` — copy the latest assistant reply to the clipboard (`/copy code` = last ``` fence only)
- `/diff` — see everything the agent changed this session: one collapsed diff row per write, expand with `Ctrl+O`/click
- `/theme` — list or set color theme (`mocha`, `hc`; saved as `[tui]` in `config.toml`)
- `Ctrl+P` / `Ctrl+N` — recall older / newer submitted prompts (Codex-style history)
- `@path` — attach workdir files to the API message (`Tab` completes); `$skill-id` — attach a **skill** (`Tab` on `$` prefix); paths skip `.git` / `target` / `node_modules`
- `Esc` — clear input; while busy, **interrupt** the current turn
- `Esc` / `Ctrl+C` / `Ctrl+Q` while busy — stop streaming (does not quit), **including while an approval or model question is on screen** (Esc stops the whole run; `y`/`n`-style answers still decide just that batch); typing `stop` (or `wait`/`halt`) also interrupts
- **Keep typing while busy** — `Enter` queues the message (`queued N` in the status bar); it sends automatically when the turn finishes **and is injected mid-run at each tool-step boundary** (steering — course-correct a long tool loop without aborting). **`+ <message>` pipelines instead**: the line waits for the current task to complete and sends only then — no steering. Interrupting restores queued lines to the composer instead of sending them
- While a turn runs: spinner + live phase/progress in the status bar (`thinking` phases, streamed char count, queued count) — the transcript itself stays quiet (no duplicate progress row)
- `↑` / `↓` — scroll transcript when input is empty
- `Ctrl+O` or **click** a tool block or `[think]` row — expand/collapse detail (tool: name + short args when collapsed, full args/result when expanded; thinking: head excerpt + `+N chars` hint when collapsed, full reasoning when expanded)
- `Ctrl+U` — clear input line
- `PgUp` / `PgDn` — scroll by screen
- `Home` / `End` — oldest / newest messages
- `Ctrl+C` / `q` — quit (when idle); while busy these interrupt instead
- `/` — slash commands (not sent to the model); `Tab` completes
- `!cmd` — run a shell command locally (no model turn); output shows as a `[sys]` row. Allowlist bypassed (you typed it), deny list + `[sandbox]` still apply
- `/help` — list commands (`/clear`, `/compact`, `/effort`, `/rewind`, `/branch`, `/undo`, `/diff`, `/export`, `/status`, `/model`, `/context`, `/reload`, `/trust`, `/quiet`, `/skills`, `/cd`, `/cwd`, `/todo`, `/memory`, `/editor`, `/doctor`, `/init`, `/btw`, `/quit`, …)
- `/cd <path>` — switch working directory mid-session (keeps the conversation); `/editor` — draft the prompt in `$EDITOR`; `/todo` — show the agent's task list
- `/model` then **type part of a name** — the list filters live in the status bar; Enter picks the first match, a bare number picks exactly, non-matching text sends as a normal message
- `.claude/commands/*.md` — project slash commands (`/name` sends the file body to the model, args appended)
- Session header shows **version, provider, model, path:git-branch, context size (+ % of the model's window), API host**; `/status` prints full details and `/context` shows where the tokens sit (per-role breakdown, heaviest messages, current-turn real usage). A `turn · N calls · X in + Y out · Ns` line closes each turn (`/quiet` silences routine token lines)
- The model never gets the full history: requests are windowed to the **last 12 user turns** and **~48k est tokens** (stored history stays intact for `/rewind`; `/context` shows `wire: X of Y turns`)
- Transcript: **Markdown** (tables, bold/links/blockquotes), **syntect** code, **Mermaid** (real ASCII layout: boxed nodes + `▼`/`►` connectors for `flowchart TD`/`LR`), collapsible **tool** and **thinking** rows (mouse or `Ctrl+O`) that appear live (`◌ … running`; `[think]` shows a rolling tail while reasoning streams, then a collapsed excerpt), unified diff on **write/patch**; `[sys]` status lines use ▏ bars (live only — not saved in session JSON)
- **Mouse wheel**, **↑/↓**, **PgUp/PgDn**, **Home/End** — scroll transcript (when the input line is empty)
- **Drag-select + Cmd/Ctrl+C** — copy any transcript text (drags are left to the terminal, so selection always works)
- **Terminal title** — window/tab shows `freeloop · dir[:branch]` and a `●` while the agent is working
- **Click** a tool/thinking row or **`Ctrl+O`** — expand/collapse detail; **`/copy`** for clean clipboard text

The agent can **read/write/patch files** (patch tolerates minor whitespace drift), **`grep`** (literal search in tree), **list directories**, **run shell commands** (64 KiB output cap per stream), **calculate arithmetic** without shell execution, and maintain a **`todo_write`** task list (`.freeloop/todos.json`) under the configured working directory (same privilege as your user). Reads may extend to extra directories via `--add-dir <path>` (repeatable) or `extra_read_dirs` in the global `config.toml` — **read-only**; writes stay confined to the workdir.

**Optional reliability helpers:** `fallback_model` (top of `config.toml`, or `--fallback-model`) retries a failed model call once on a secondary model. `weak_model` (`--weak-model`) serves read-only steps on a cheaper model and escalates to `model` the moment a write/exec tool appears. `thinking = "high"` sends `reasoning_effort` verbatim (providers without support ignore or reject the field — opt-in); `/effort [level|off]` overrides it for the session and `--thinking <v>` flags it for `exec` on each request (providers without support may ignore/reject it — opt-in). `[shell].test_command` (e.g. `cargo test`) runs after every successful file edit — failures are handed back to the model to fix (`[shell].heal_steps`, default 3 per turn).

**Project trust:** `<workdir>/.freeloop/config.toml` (shell policy, MCP/LSP servers, model) only applies to **trusted** workdirs — `/trust` in the TUI persists it (`[trust].dirs` in global config), `--trust` grants one run. Untrusted projects are skipped with a startup notice.

**Rules & instruction files:** at launch freeloop reads the project's `AGENTS.md` (plus `CLAUDE.md` / `GEMINI.md` / `AIDER.md` / `.cursorrules` / `.windsurfrules` / `.github/copilot-instructions.md` / `.freeloop/AGENTS.md`, and every `*.md`/`*.mdc` under `.cursor/rules/` / `.windsurf/rules/` / `.claude/rules/`) and appends your global `~/.claude/CLAUDE.md`, `~/.claude/rules/*.md`, and `~/.config/freeloop/AGENTS.md`. **Monorepo support:** when the agent reads, writes, or edits a file in a subdirectory, that subtree's `AGENTS.md`/`CLAUDE.md` files load on demand — nearest first, once per session — appended to the tool result the model sees (your transcript stays clean). Put repo-wide rules at the root and package-specific rules next to the code they cover.

**Long tasks don't stop dead:** a turn that exhausts the tool-step cap (16) mid-task auto-continues with a bounded continuation turn (up to 3) instead of dying with `[err] Stopped after 16 tool steps` — cancel-aware, off via `auto_continue = false` in global `config.toml`. An empty model reply (no text, no tool calls) gets one bounded nudge-and-retry before the turn ends.

**Context stays bounded:** budgets scale with the model's known window (wire ≈ window − 16k; unknown models keep the lean 12-turn/~48k fallback). Past the stub threshold, old tool results and `tool_calls` argument bodies are stubbed automatically; past the drop threshold, the oldest user turns are dropped (current turn never touched) — each folding into a **rolling digest** of asked/did/files that rides the wire so earlier tasks stay known. `/compact` stubs on demand; `/compact <focus>` queues a focused structured summary; `[context].auto_summary = true` summarizes automatically. A full context window recovers: one compact-and-retry instead of a dead turn. Full policy: [`docs/context.md`](docs/context.md).

**Per-project config:** `<workdir>/.freeloop/config.toml` can set `model`, `fallback_model`, `weak_model`, and `[shell]` for just that repo (e.g. its own `test_command` for the heal loop). Provider, base URL, and keys are ignored there — see `config.example.toml`.

### ACP (Agent Client Protocol)

Run as an ACP **agent** on stdio for editors (Zed, JetBrains, etc.):

```bash
# included in the default install; minimal builds need `--features acp,acp-v2`
freeloop acp --provider kimi
freeloop acp --protocol v2   # draft ACP v2 session lifecycle
```

When an ACP client advertises form elicitation, `ask_user` asks one free-text
question through `elicitation/create`; clients without that capability keep
the existing fail-closed behavior. URL and arbitrary multi-field forms are not
advertised or rendered.

Wire the binary in your client’s agent settings (command + same env vars as the TUI). Logs go to **stderr**; **stdout** is JSON-RPC only. Clients get the same `/` surface as the TUI minus terminal-only commands: the agent advertises its built-ins (`/clear /compact /context /cwd /diff /doctor /fork /init /memory /model /review /skills /status /todo /undo`) plus `.claude/commands` files in an `available_commands_update` right after `session/new` — handled ones run agent-side with no model turn, `/init` and `/review` expand into a turn (`/review` is one-shot plan mode with session diffs inlined), and built-ins shadow same-name project files.

### Import from OpenCode

Copy model connection settings, MCP config, skills paths, instructions/rules, and hook metadata:

```bash
freeloop import opencode
freeloop import opencode --config ~/.config/opencode/opencode.json --project ./opencode.json
```

Writes under `~/.config/freeloop/` (`config.toml` or `opencode-import.toml`, `mcp.json`, `skills/`, `rules/`, `hooks/`). API keys are copied into TOML locally — keep that directory private.

**MCP:** `mcp.json` is saved for your reference (same shape as OpenCode/Cursor). To actually run servers, add them under `[mcp.<name>]` in `config.toml` — freeloop spawns them on demand for the `mcp_call` tool.

At runtime, freeloop **discovers skills** from that tree plus `~/.cursor/skills`, `~/.claude/skills`, `~/.agents/skills`, `~/.pi/agent/skills`, and `~/.codex/skills`, puts a compact catalog in the system prompt, and loads full skill text when you use `$skill-name` in a message (same idea as OpenCode/pi/Codex-style skills).

## Design

- One OpenAI-compatible HTTP client for all backends (optional streaming SSE)
- Fixed tool set (17): fs read/write/patch/multi-edit, `grep`, `list_dir`, `glob_file_search`, `run_command`, `background_task`, `calculate`, `todo_write`, `web_fetch`, `web_search`, `ask_user`, `spawn_agent` (sub-agents — writable children run in a `codebox` git-worktree sandbox that auto-merges on success when the `codebox` binary is installed; `FREELOOP_SUBAGENT_SANDBOX=0` opts out), `mcp_call` + `lsp` (stdio servers, config-declared)
- Tokio agent worker + sync TUI thread; per-project session JSON under `~/.config/freeloop/sessions/` (user/agent/tool turns; ephemeral `[sys]` omitted)
- Main crates: `ratatui`, `reqwest`, `pulldown-cmark`, `syntect`, `similar` (write diffs)

### Formal verification

Security-critical pure helpers (truncation, terminal sanitizers, metadata SSRF deny-list, secret redaction shape) are checked with **`formalmethods`** bounded proofs and **proptest** — `cargo test verify::`. Invariants and commands: [`docs/verify.md`](docs/verify.md).

### Pre-commit guardrails

The `.githooks/pre-commit` hook mirrors the AGENTS.md verification gates in fast-fail order (`cargo fmt --check` → `cargo clippy --all-targets -- -D warnings`). Opt in per clone (git cannot ship auto-enabled hooks):

```sh
git config core.hooksPath .githooks
```

Bypass with `--no-verify` — the backstop is the loop discipline itself: full `cargo test` + `cargo clippy` clean before declaring done. `unsafe_code = "deny"` is enforced compile-time in `Cargo.toml`, on every build, independently of the hook.

See `ARCHITECTURE.md`, `SPEC.md`, and `TODO.md`.

## Competitive landscape

Compared against Claude Code, Codex CLI, OpenCode, and pi (rounds 1–9, latest 2026-12-18 — full history in TODO.md) — ✅ shipped · ◐ partial · — absent · ⛔ deliberate non-goal (SPEC.md).

| Area | freeloop | CC | Codex | OpenCode | pi |
|---|---|---|---|---|---|
| Stack / footprint | Rust, ~5.1M bin, 14 deps | Node/TS | Rust | TS/Bun + Go TUI | TS |
| Providers | GLM/Kimi/MiniMax + any OpenAI-compat | Anthropic | OpenAI | 75+ | multi |
| Tools | 17, all bounded | ~15 | shell+patch | ~12 + LSP | 8 + ext |
| Web fetch | ✅ | ✅ | ✅ | ✅ | ext |
| MCP / sub-agents / LSP | ✅ (stdio, lean) | ✅ | ◐/—/— | ✅ | ext |
| Plan/read-only mode | ✅ `/plan` `--read-only` | ✅ | ✅ | ✅ | ext |
| OS sandbox | ✅ (seatbelt/bwrap) | ✅ | ✅ | — | — |
| Fork/branch session | ✅ `/fork` `/resume` | ✅ | — | ✅ | ✅ |
| Context mgmt | wire window + compact + ctx % | compact | compact | ✅ | ext |
| Fallback + weak-model routing | ✅ unique | — | — | ◐ | ext |
| Audit + redact + injection scan | ✅ unique combo | ◐ | ◐ | ◐ | — |
| Bounded reads everywhere | ✅ | ◐ | ◐ | ◐ | — |
| ACP v1+v2 | ✅ | SDK | cloud/IDE | ✅/serve | RPC/SDK |

**Gaps worth adopting** (ranked in TODO brainstorm): all shipped — `web_fetch`, plan mode, `/fork` + `/resume`, `[shell].format_command`, turn-end bell, `--output-schema`, `ask_user`. Latest intel round (14, 2026-12-30): mid-session reasoning-effort override queued (`/effort`, CC + Codex parity); Codex's compaction correctness fixes verified already correct here — steering drains at step boundaries into per-request wire rebuilds (no mid-compaction drop window), and oversized incoming context hits `context_overflow_compacts_and_retries_once`; CC resume-elsewhere notice at parity via the lifetime lease (round 13); OpenCode subagent/compaction-checkpoint work folds into the deferred background-sub-agents item. Previous round (10, 2026-12-20): `/review` gained CC-parity runtime-bug focus; queued-after-interrupt semantics verified already correct.

**Deliberate non-goals**: hooks, keyring, own worktree management (sub-agent isolation delegates to the sibling `codebox` tool when installed), semantic index, tree-sitter, plugins, vim mode, image input/OCR, PDF extraction, browser OAuth flows, realtime websocket steering, Watsonx-specific backend support, provider-cost tables, share links. (MCP/sub-agents/LSP/OS-sandbox graduated from this list — see the lean implementations above.)
