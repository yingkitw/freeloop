# Specification

## Goals

- Terminal UI coding assistant with low footprint and fast startup
- Pluggable backends: GLM, Kimi, MiniMax via OpenAI Chat Completions + tools
- Safe-by-scope: tools only affect configured working directory

## Modes

- **TUI** — default (`freeloop` / `freeloop tui`)
- **ACP v1** — `freeloop acp` (initialize, authenticate, session/new, session/prompt, session/cancel); requires `acp` feature (default). Capability exposure: `AgentMessageChunk` streams assistant text, `AgentThoughtChunk` carries reasoning (`ObserveEvent::ThinkingDelta` — never mixed into message text), `ToolCall`/`ToolCallUpdate` reports `InProgress`→`Completed`/`Failed`, `usage_update` reports the post-turn context estimate plus known model window, `AvailableCommandsUpdate` advertises project + user `.claude/commands` **plus the carried built-ins** (`/clear /compact /context /cwd /diff /doctor /fork /init /memory /model /review /skills /status /todo /undo` — TUI-only commands like `/editor /theme /copy /export /resume /cd` stay local); carried ones except `/init` and `/review` run agent-side without a model turn and ship their reply as one `AgentMessageChunk` (also pushed to `ui_history` as a system row), `/init` and `/review` expand through `expand_slash_for_turn` into a normal turn (`/review` arms one-shot plan mode and inlines session write diffs), and `/model` mutates a session-local config (global config untouched), `session/cancel` trips a `watch` token armed per turn — the in-flight request/tool dies, the prompt responds `StopReason::Cancelled`, and the session survives for the next prompt. **Plans**: `todo_write` emits `SessionUpdate::Plan` (v1) / `PlanUpdate("freeloop-todo")` (v2) after the tool call — the whole list replaces each update. **Sessions**: a successful `session/prompt` persists the per-workdir `SessionFile`; `session/load` restores `api_history` (context) + replays `ui_history` as user/agent/thought chunks before responding, honoring the client-supplied `sessionId`. No saved file → JSON-RPC error, clients fall back to `session/new`. **Modes**: `session/new` advertises `build` + `plan` (`read_only` gate, same as TUI `/plan`); `session/set_mode` flips it and notifies `current_mode_update` (the response body stays empty per spec); unadvertised ids error. Turn failures answer the request with a JSON-RPC error (v1 has no `error` stop reason)
- **ACP v2** — `freeloop acp --protocol v2` — same exposure over the v2 update vocabulary (`AgentMessage`/`AgentThought` chunks keyed by message id, `ToolCallUpdate` status, `usage_update`, `AvailableCommandsUpdate`, `CancelSessionNotification`); `session/resume` restores the per-workdir saved session (like v1 `session/load`) with optional `replayFrom: {type:"start"}` → transcript chunks + `replay_complete`. The turn tail reports `Idle` with `EndTurn` / `Cancelled` / `Error(ErrorStopReason)` — errors also emit a message chunk with the failure text. Reply deltas are the single delivery channel: the non-stream fallback emits one post-hoc `ContentDelta` in `send()`'s `finish`, so observers never need a "final reply" side-channel (prevents the double-send duplication)
- **ACP elicitation** — when the client advertises `form` support, v1/v2 route `ask_user` through `elicitation/create` with one required string field (`answer`). Accept returns that string to the tool; decline/cancel returns the existing declined-answer sentinel. Clients that omit form support retain the headless error path. freeloop does not advertise or use URL elicitation.
- **Import** — `freeloop import opencode` merges OpenCode JSON into `~/.config/freeloop/`; provider `options.apiKey` values (all mapped providers, `{env:VAR}` resolved) plus `~/.local/share/opencode/auth.json` `type:"api"` keys are carried into `[keys]` — explicit config keys win over auth.json. A **project** `opencode.json` merges too (skills paths, instructions, mcp, endpoints land in *global* state) — run import only in repos you trust. Emitted `config.toml` values are debug-quoted so foreign strings can't inject TOML sections
- **Migrate** — `freeloop migrate` / `freeloop tui --auto-migrate` scans OpenCode, Claude Code, Codex, Aider, pi, Cursor

## Non-goals (v0.1)

- Full regex/ripgrep parity, multi-agent orchestration beyond depth-1 `spawn_agent`
- Side-by-side or inline patched diff editor (unified diff in transcript only)
- Windows sandbox backend, container/VM isolation, MCP transports beyond stdio, LSP features beyond navigation (no workspace edits, diagnostics pull, or rename)
- Heavy code-cli carries that conflict with the lean binary charter: OpenCV/image OCR, PDF extraction, browser OAuth flows, realtime websocket steering, Watsonx-specific backend support, vim keybindings, and provider-cost tables (token usage stays visible; volatile pricing is not hardcoded)

## User interface

### Transcript

- Roles: user, assistant, tool, system, error
- **`[sys]`**: ephemeral UI-only (`UiRole::System`); styled with `▏ sys` bars (`tui/highlight/sys.rs`); never sent to the API; **excluded** from `session.rs` save/restore
- **Markdown**: full pulldown pass on message bodies — headings, lists, **bold** / *italic* / ~~strike~~, links (styled), blockquotes (`▏`), pipe tables (`│`), rules; strikethrough/task lists enabled
- **Fenced code**: syntect highlight + wrap
- **Mermaid** (`mermaid` / `mmd`): laid-out ASCII diagram + source — `flowchart TD`/`graph` renders boxed nodes in topological layers with `▼`/`─`/`┬` connectors (labels on wide spans); `flowchart LR` renders column-major with `├─►`; `sequenceDiagram` renders per-message rows. Cycles, `BT`/`RL`, over-width or >48-node graphs fall back to a flat edge list. Laid-out diagrams render on a solid panel — `code_bg` layout area, `inline_code_bg` box fill, `muted` borders, `text` labels, `mermaid_edge` connectors (rows padded to a common block width)
- **Tool blocks**: `◌ name args … running` while the call executes, replaced in place by the result with an elapsed suffix (`· 1.2s`); header row keeps a one-line call summary (args or file +/−) in both states; collapsed shows truncated result, expanded shows full args/result — tool bodies render **preformatted** (literal lines, no markdown), and ANSI escape sequences are stripped at capture and render. Results beginning `error:` render in the error color; other results use the normal body color. `run_command` results with the `exit=N` / `--- stdout ---` shape get the **stream visualization**: the exit badge renders green on success / red on failure, stdout lines keep the body color, stderr lines render in the error color — the classic two-terminal distinction; section labels are muted-italic and truncation notes muted. Literal text is preserved (copy fidelity); the model-facing tool result is untouched (`render_shell_streams`, `highlight/mod.rs`). Terminal escapes are stripped from **all** untrusted render inputs — model message text, tool args/path header lines, and diff bodies — not just tool output. Single-line chrome surfaces (shell-approval command list, status bar incl. `model asks:` text, busy label, Δ changed-files, slash/`@`/`$` hints) render through `escape_controls` — control bytes show as visible `\xNN` escapes so nothing reaches the terminal or forges rows
- **Tokens**: muted `[sys]` lines per turn — `send · ~N ctx` after your message (estimate), `model · N in + M out` after each API step when the provider reports usage, and a `turn · N calls · X in + Y out · Ns` close line (real usage + wall-clock)
- **Auto-approval**: `auto_approve = true` in global `config.toml` (or the TUI `/yolo` toggle, session-scoped) answers would-be prompts automatically — shell `y/n` batches answer **yes**, write batches answer **Always**. Headless/exec stays fail-closed (unattended runs never auto-confirm; exec has `--approve-shell`). Deny lists and `[[policy]]` rules still win — first-match, deny beats everything. **Risk note**: enabling auto-approval lets the agent edit files and run non-allowlisted commands without confirmation — enable only in workdirs you can rebuild.
- **`write_file`** / **`patch_file`**: colorized unified diff (`+`/`-`/`@@`); `+N −M` in collapsed header; full diff when expanded; API tool body remains a one-line summary
- **Mouse**: wheel scroll; left-click toggles tool expand (with `Ctrl+O`); drag = native terminal selection (copy) — the app only requests `?1000` click/scroll reporting, never `?1002` drag tracking
- **Busy**: spinner + optional “waiting for model…” when streaming has not started
- **Terminal title**: OSC 2 set once per loop pass when it changes — `freeloop · dir[:branch]` with a `· ●` suffix while `Busy`; cleared on exit so the shell title takes over

### Chrome

- **Responsive layout** (`tui/ui/mod.rs`, `tui/text_width.rs`): adapts live to terminal resize (`Event::Resize` clears the width-keyed transcript cache + tool hit-spans). Vertical tiers by height: `<5` rows = transcript + bordered composer only; `5–7` = compact status; `8–21` = 1-line header + chat + composer + status; `≥22` = 2-line header. Composer grows with wrapped/multi-line input up to `height/3` while keeping ≥3 transcript rows; write/shell approvals expand within bounds. All prose, code, tables, headers, status hints, and cursor math measure **display cells** (grapheme + `unicode-width`, matching ratatui's non-CJK width); pipe tables cap column widths and stack below 16 columns; busy/input/status hints degrade progressively by width.
- Header: version, provider, model, state, `workdir:branch` (git branch from `.git/HEAD`, worktree-safe), context estimate + `%` of the model window when known (`config::model_context_window`), API host
- Multi-line composer (not single-line only); placeholder hints when empty
- Status bar: always leads with session indicators — `~N ctx (P%)` estimate, `Δ file1, file2 +n` for files written by write/edit tools this session (rebuilt from persisted diff rows on resume; `/diff` shows the patches), `$skill` ids attached to the latest turn, `· plan` in read-only mode — then slash hints, scroll/tool hints, or busy/error text; when scrolled up it shows `↑N scrolled · End latest`. A `[sys]` `skills attached: …` note also lands in the transcript when a `$id` resolves. A Ready-state `app.status` (failed turn, slash error) renders its text in the error color instead of the hint chain — previously style-only and invisible
- **Theme**: selectable palettes via `/theme` (`tui/theme/`; default `mocha`)

### Input

- `Enter` send; `Shift+Enter` / `Ctrl+J` newline
- `@relative/path` file mentions in the composer; `Tab` completes paths under **workdir** (status bar shows matches). On send, matching files attach to the **API** user message only (12 KiB per file, 36 KiB total); the transcript shows your composer text unchanged
- `$skill-id` invokes discovered skills (`Tab` on `$` prefix); skill bodies attach to the API message (see **Skills** below)
- `Ctrl+P` / `Ctrl+N` prompt history
- Scroll transcript when input empty (`↑`/`↓`, PgUp/PgDn, Home/End)
- Interrupt while busy: `Esc`, `Ctrl+C`, `Ctrl+Q`, or send a bare `stop` / `wait` / `halt` (does not quit). Interrupt reaches a running `run_command` within ~50ms and kills its process group — no waiting out `timeout_secs`. A turn cut mid-tool-batch leaves assistant `tool_calls` without results — `close_orphaned_tool_calls` inserts `[interrupted — no result recorded]` stubs before the next request (a dangling tool_call is a provider 400)
- **Queued input**: typing while busy edits the composer; `Enter` queues the line (`queued N` in the status bar) and it sends automatically when the turn ends. **`+ <message>` pipelines instead** — the line never steers; it waits for the current task to complete and only then sends. Interrupting the run instead **restores queued lines to the composer** (pipeline lines keep their `+` marker) — a stopped turn never auto-fires what was typed behind it. Slash commands queued the same way run when idle
- **Steering**: queued non-slash lines are also drained at each **tool-step boundary** mid-run (pi-style steering) — the turn loop injects them as user messages between tool steps, so a long tool loop can be course-corrected without aborting. Pipeline (`+`) and slash/`!` lines stay queued: the former by choice (wait for task completion), the latter because they're local commands

### Slash commands (not sent to model)

| Command | Action |
|---------|--------|
| `/help`, `/?` | List commands |
| `/clear` | Clear API + UI history, delete session file |
| `/cwd` | Print working directory |
| `/cd` [path] | Change working directory (`~`, `~/x`, absolute, or relative; keeps the conversation; session file follows the new workdir) |
| `/todo` | Show the task list written by `todo_write` (`.freeloop/todos.json`) |
| `/memory` | Persistent memories: `add [--global] <text>`, `list`, `search <query>`, `delete <id-or-prefix>`; project entries live in `.freeloop/memory.json`, global entries in `~/.config/freeloop/memory.json`, and both are injected into the system prompt |
| `/yolo` | Toggle auto-approval in this session — shell `y/n` batches answer yes, write batches answer Always; deny lists and `[[policy]]` still apply. Persist default via `auto_approve = true` in global config |
| `/editor` | Compose the prompt in `$EDITOR` (e.g. `vim`, `code --wait`); buffer loads into the composer on save |
| `/status` | Session / model details + token usage + files changed this session |
| `/model` | Bare `/model` fetches `GET /models` for every provider with a resolvable key in the background and renders a numbered list (`←` marks current; unkeyed/failed providers show an error row). Pick by typing a bare number as the next input (one-shot pending state), or `/model <n>`; **typed text filters the list live in the status bar** while the pick is pending (case-insensitive substring on model id or provider name) — Enter picks the first listed match, and non-matching text still sends as a normal message (the abort path); `/model <name>` switches model on the same provider (keeps base URL + key); `/model <provider> [name]` switches provider (default endpoint, provider default model when omitted; key re-resolved from config/env — fails fast when missing). Every successful switch persists `provider`/`model`/`base_url` to `config.toml` (the API key is never persisted — re-resolved from env/`[keys]` next launch) so the selection survives restarts. Header + context % update |
| `/context` | Context budgets (`limits:`), wire vs stored turn counts, per-role breakdown, heaviest messages, current-turn in/out — full policy in `docs/context.md` |
| `/reload` | Re-read `config.toml` `[shell]`; rescan skills; refresh agent system prompt |
| `/trust` | Persist the current workdir in global `[trust].dirs` — its `.freeloop/config.toml` applies on next launch and to `/reload` now |
| `/quiet` | Toggle `[sys]` token lines (`send · ~N ctx`, per-step in/out, turn total); header + `/context` unchanged |
| `/skills` | List discovered skills (`$id` to invoke on send) |
| `/export` [`md`\|`json`\|`csv`] [path] | Write UI transcript under workdir as Markdown, JSON, or CSV (format from explicit word or file extension; defaults `freeloop-transcript.md/.json/.csv`; skips `[sys]`) |
| `/copy` [`code`] | Copy latest assistant reply to the OS clipboard; `code` = last fenced ``` block only |
| `/theme` [`id`] | List palettes or set `mocha` / `hc`; saved under `[tui]` in `config.toml` |
| `/compact` | Replace older API tool bodies + assistant `tool_calls` argument blobs with placeholders (keeps last 6 tool results); no LLM call. `/compact <focus>` additionally queues a **focused rolling summary** — generated as one background model call (`/model` fetch pattern) that replaces the mechanical digest with a structured summary (Goal / Progress / Key Decisions / Next Steps / Files); queued for the next request when no event plumbing is available |
| `/rewind` [`n`] | Move the last `n` user turns (default 1) out of API + UI history at user-turn boundaries — the detached tail is kept as a restorable **branch**, then the session resaves |
| `/branch` [`n`] | List rewind branches (turn count + prompt preview) or swap branch `n` back in; the replaced tail becomes a branch itself, so switching is reversible |
| `/diff` | Replay this session's stored write diffs as expandable tool rows (`+N −M` totals per file; no filesystem reads) |
| `/undo` | Restore files edited since your last message from `.freeloop/backups/` |
| `/plan` | Toggle plan/read-only mode — write/exec tools denied; system prompt + status bar reflect it |
| `/fork` [`name`] | Checkpoint the session to `<hash>-<name>.json` (untouched by later auto-saves) |
| `/resume` [`n`\|`name`] | List all session files newest-first, or restore one by number/name — cross-workdir resumes also `/cd` |
| `/doctor` | Run local environment checks (config, tools, sandbox backend) into the transcript |
| `/init` | Send a canned prompt — model explores the workdir and writes `AGENTS.md` |
| `/review` [`focus…`] | One-shot plan-mode turn: inlined session write diffs + read-only review prompt (restores prior plan mode after the turn) |
| `/quit` | Exit (same as `q` when idle) |

`Tab` completes unique slash prefix. **`!cmd`** runs a shell command locally on a blocking thread — no model turn, no Busy state; output lands as a `[sys]` row (`$ cmd` echo + `exit=`/stdout/stderr). The user typed the command, so the shell **allowlist is bypassed**; the **deny list** (`rm -rf ~`, `curl | sh`, …) and `[sandbox]` wrap still apply.

**Project commands** (`src/commands.rs`): `.claude/commands/*.md` under the workdir **and `~/.claude/commands/*.md` (user-global, Claude Code layout)** are discovered as `/name` (filename stem); `description:` frontmatter shows in hints, and the body is sent to the model with any args appended. Built-ins win on name collisions, and project commands shadow user-global ones. Rescanned on `/cd`, `/reload`, sends, and unknown-slash dispatch.

### Session resume

Per canonical **workdir**, `~/.config/freeloop/sessions/<hash>.json` stores API history, UI messages (including `tool_call`, `file_diff`), and token stats. **`[sys]` lines are ephemeral**: shown in the live transcript but omitted from session save/restore. `/clear` wipes disk + memory. Saves are atomic (temp file + same-dir rename — a crash leaves the old or new file, never partial JSON). The transcript keeps at most **500 messages** (`MAX_UI_MESSAGES`; oldest drop first) so session files and per-frame rendering stay bounded.

## Agent behavior

- System prompt: concise coding helper; must use tools for filesystem/shell facts
- Loop: user message → model → (optional) tool calls → tool results → model until text reply or step cap (**16**)
- **Lean API context**: persisted user rows are composer text only; `@` file bodies and `$skill` bodies attach for the **active turn** only. Prior turns omit attachments when resent. Tool results in API history are capped (**6 KiB**); full output may still appear in the TUI.
- **Streaming**: assistant text appended live when supported; tool calls assembled from stream deltas before execution
- **Response dialects** (`provider/dialect.rs`): response parsing is lenient — `content` accepts a string or parts array (`[{"type":"text","text":…}]`), `reasoning_content`/`reasoning` fields, index-less `tool_calls` deltas, tool calls missing `id`/`type` (backfilled `call_{i}`/`function` via `normalize_tool_calls`), `function.arguments` as a JSON object (serialized), and `input_tokens`/`output_tokens` usage aliases are all accepted. Error responses read a **4 KiB-bounded** body (`error_body_capped` — HTML dumps would otherwise land in the transcript/history) and extract a message from `{"error":{"message"/"msg"/"detail"}}`, `{"error":"…"}`, or `{"message":"…"}` (`api_error_message`), falling back to the capped raw body. `ModelDialect::for_model` adds model-specific policy — today only `inline_think` (DeepSeek-R1/MiniMax-M1-style models emit `<think>…</think>` inside `content`; it's split into reasoning — live via a `ThinkSplitter` state machine that holds back tag fragments across deltas). Reasoning text renders as a muted `[think]` transcript row (streamed live via `ReasoningDelta`, or appended post-hoc for non-stream/field replies); it is **never** echoed back on the wire or persisted in API history (`ApiMessage.reasoning_content` is receive-only). Unknown models get the plain OpenAI dialect. Streamed requests send `stream_options: {"include_usage": true}` — providers omit the terminal `usage` chunk unless asked, so token stats would silently zero on every streamed turn (the field is cleared on the non-stream fallback). When SSE fails, the non-stream `chat()` retry is **cancelable** — Esc aborts the in-flight request (the select drops the future) instead of waiting out the HTTP timeout
- Tools: `read_file`, `write_file`, `patch_file`, `multi_edit`, `list_dir`, `grep`, `glob_file_search`, `run_command`, `background_task`, `calculate`, `todo_write`, `web_fetch`, `web_search`, `ask_user`, `spawn_agent`, `mcp_call`, `lsp` (schemas in `tools/schemas.rs`)
- **`read_file`**: `max_bytes` (default 64 KiB, hard max 512 KB) bounds the **read at the source** (`File::take` + `metadata` size for the truncation note) — an oversized file can never load whole.
- **`patch_file`**: exact match first; single-occurrence edits fall back to whitespace/indent-tolerant match (`tools/edit_match.rs`). **`replace_all`** requires exact `old_string` matches. Prior content is read-bounded at **1 MiB** — larger files refuse (`patch` must match against real content); `write_file` over one proceeds without backup or diff and says so in the summary.
- **`grep`** (non-`rg` fallback): reads at most `MAX_READ_BYTES`+1 per file (256 KiB) — binaries are skipped by NUL check on that bounded slice, not by loading the file.
- **`calculate`**: safe arithmetic (`+`, `-`, `*`, `/`, parentheses, decimals, commas as thousands separators) evaluated in-process — no shell, no filesystem access; expressions cap at 512 chars / 32 nesting levels and non-finite results are rejected. Allowed in plan mode.
- **`run_command`**: stdout and stderr drain on reader threads (excess discarded past **64 KiB** each, truncation note in the result) so high-output commands return promptly; ANSI escape sequences stripped. `timeout_secs` (default 120s, max 600s) kills the command's **whole process group** — subprocesses (sleeps, builds, servers) die with the shell — and reaps the child (no zombies). **Session cwd**: the final `$PWD` of each call is captured (via a temp file in `.freeloop/`, not an stdout marker — the stream cap keeps first bytes) and becomes the next call's start, so `cd` persists across calls and for `!cmd`. Fmt/heal hooks always start at workdir (a hook `cd` must not move the session); `/cd` and `spawn_agent` children get a fresh cwd.
- **`todo_write`**: replaces the whole task list (`items[].content`, `items[].status` ∈ `pending|in_progress|completed`, max 32) persisted to `.freeloop/todos.json` (`tools/todo.rs`); view with `/todo`
- **`web_fetch`** (`tools/web.rs`): GET an `http(s)` URL; HTML stripped to text (script/style dropped, entities decoded, blanks collapsed); body bounded at **64 KiB** read live off the stream; http/https schemes only; cancel-aware. Dispatched async from the turn loop (no `reqwest::blocking` dep). **SSRF guard**: instance-metadata endpoints are denied (`169.254.169.254`, `fd00:ec2::254`, `metadata.google.internal`, `100.100.100.200`) on the initial URL **and** every redirect hop — a model GET bypasses the shell allowlist, worst in plan mode. Residual: DNS-rebind (hostname resolving to the link-local IP) is a documented limit
- **`web_search`** (`tools/web.rs`): Brave Search API (`web`/`news`/`videos`, 1–10 results) returning compact title/url/snippet rows; query capped at Brave's 400 chars / 50 words and responses at 64 KiB. Key resolution: `BRAVE_SEARCH_API_KEY`/`BRAVE_API_KEY` env, then global `[web].brave_api_key`. Missing keys return an error string to the model, never a panic; cancel-aware like `web_fetch`. Failures surface Brave's own error body: their API answers **422** (not 401) for an invalid subscription token, so the message carries the error code, the detail, and the fix (`SUBSCRIPTION_TOKEN_INVALID` → the key is invalid/expired)
- **`background_task`** (`tools/background.rs`): process-local shell tasks for servers/watchers — `start` (shell-gated exactly like `run_command`), `list`, `status`, `output`, `cancel`; stdout/stderr capped at 64 KiB each, output preview at 8 KiB, max 32 tasks. Cancellation kills the whole process group; normal agent exit cancels leftovers. Tasks are not daemonized and do not survive the freeloop process. Only list/status/output inspection remains available in plan mode; start and cancel are denied as process control
- **Write-permission policy** (`policy.rs`, `[[policy]]` config tables): ordered `allow`/`deny` rules over workdir-relative globs, first match wins. Evaluated per write/edit call BEFORE the always-allow memory and any prompt — `deny` blocks outright (the model receives the denial as the tool result), `allow` skips the prompt, no match falls through to the interactive gate. Project-overlay rules append after global ones, so a project can tighten but never weaken a global deny — invariant machine-verified in `verify/formal_proofs.rs` (see `docs/verify.md` #8–9)
- **Write/edit approval gate** (`agent/approval.rs`): every `write_file`/`patch_file`/`multi_edit` batch prompts before execution when an interactive consumer is attached — TUI `y`/`n`/`a` or ACP v1 `session/request_permission` with Allow once / Always allow / Reject. `Always` flips session memory (`writes_always_approved`) and later write steps skip the prompt. Headless (no consumer) passes through ungated; denial reaches the model as the tool result; wire error/cancel/dropped channel fail closed. v1 and v2 wires both gated (v2 carries the prompt as a plain title — see MEMORY.md). Every approval carries a **capped unified-diff preview** (`tools/preview.rs` — per-file diffs computed against the pre-write disk state, capped in count/bytes/lines) so the user approves with context instead of blind: the TUI renders it inline in the approval banner (input box grows), the v1 wire attaches native `ToolCallContent::Diff` entries to the permission request, the v2 wire renders the same preview into the plain `description` field
- **`ask_user`** (`agent/approval.rs`): model-initiated clarifying question — TUI routes through `ui_tx`; ACP uses a separate negotiated form-elicitation channel, preserving headless shell-approval denial. Enter submits, TUI Esc declines, ACP decline/cancel returns `(user declined to answer)`. Exec and ACP clients without form support fail closed.
- **`spawn_agent`** (`agent/approval.rs`): delegates a self-contained prompt to a child `Agent` sharing the parent's client — own context, same tools, **depth-capped** (children cannot spawn), headless policy (shell approvals fail closed), cancel propagates through the shared watch token. The child's token usage folds into the parent's session + current-turn totals (`TokenStats::merge_subagent`) — the parent's turn line and `/status` include sub-agent spend; the parent's own step counters are untouched. `read_only: true` forces the child into plan mode — inherited automatically when the parent is in plan mode. **codebox sandbox** (`agent/codebox.rs`): when the `codebox` binary is on PATH (or `~/.cargo/bin`) and the workdir is a git repo, writable children run inside a `codebox new sub-<slug>` worktree — a clean finish auto-merges via `codebox apply --delete`; a failed/cancelled child or a merge conflict keeps the sandbox and the tool result names it for manual `codebox diff/apply/discard`. Read-only children and plan-mode parents stay in the real workdir (a worktree would hide uncommitted changes). Setup failure falls back to the workdir with a `[codebox]` note; `FREELOOP_SUBAGENT_SANDBOX=0` disables the integration
- **`mcp_call`** (`mcp/`): calls a tool on a `[mcp.<name>]` stdio server — newline-delimited JSON-RPC (`initialize` → `tools/list` cached → `tools/call`), spawned lazily on first use, 30s per-RPC deadline, dead servers respawn on next call. Omit `tool` to list the server's tools. Configured server names are advertised in the system prompt. Denied in plan mode (unknown side effects)
- **`lsp`** (`lsp/`): navigates via a `[lsp.<lang>]` stdio language server — `Content-Length` framed JSON-RPC, `initialize` per language, full-text `didOpen`/`didChange` sync (refused past 512 KiB — truncated docs would analyze wrong), 15s deadline, failed requests drop the server for respawn. `definition`/`references`/`hover`/`symbols`; language resolved from the file extension so the model never names a server
- **Plan mode** (`/plan`, `--read-only`): `write_file`/`patch_file`/`multi_edit`/`run_command`/process-controlling `background_task`/`mcp_call` are denied at the tool gate before approval/execution (`READ_ONLY_DENY`); read/search/`calculate`/`todo_write`/`web_fetch`/`web_search`/`ask_user`/`lsp` and background task inspection still run, `spawn_agent` runs with an inherited read-only child; the system prompt carries the mode so the model plans instead of discovering per-call; status bar shows `· plan`
- **HTTP**: chat requests use 120s timeout, 30s connect timeout, up to **3** retries on 429/5xx and transient transport errors (`provider/http.rs`). Retries honor `Retry-After: <secs>` (seconds only, capped at **30s** — `max(hint, exponential backoff)`) and the retry sleep is **cancelable**; discarded retry bodies are read capped (4 KiB), never in full — and scanned for **billing-exhaustion phrases** (`insufficient_quota`; provider wordings like Z.AI/GLM's `Insufficient balance` — 429 code 1302/1113 — MiniMax's plain phrase, or 余额不足), which short-circuit: billing failures are terminal, so neither the backoff retries nor the stream→non-stream fallback spend another request, and the surfaced error names the cause plus the provider's own message. **Z.AI host mismatch is retried once**: a GLM Coding Plan key authenticates on the pay-as-you-go host (`/api/paas/v4`) but is rejected there with 429/1113 `Insufficient balance or no resource package` for *every* model, so a billing-rejected request against an `/api/paas/v4` URL is replayed **once** on `/api/coding/paas/v4`; a 2xx is accepted (and the coding host memoized for the process, so later turns skip the wasted 429), a refusal falls through to the billing error which then states both hosts were tried. Only 2xx is ever accepted, so a nonexistent coding path just yields the original diagnosis. Cancel covers **every await phase**: the `send()` response-head wait races `cancel_wakeup`, so a hung endpoint aborts on Esc/`session/cancel` instead of parking for the full 120s (previously only retry backoff, the SSE chunk loop, and the non-stream fallback were cancelable).
- **Fallback model**: `--fallback-model <m>` or `fallback_model` in `config.toml` retries a failed model fetch **once** on the secondary model (any non-interrupt error); a `[sys]` line notes the switch
- **Model identity on the wire**: every request's system prompt carries a `model: <name>` line naming the model actually being asked — primary, weak (read-only steps), or fallback — re-stamped per request so it follows weak→primary escalation, `/model` switches, and fallback retries (pi v1.9.1 parity: unnamed models can skip reasoning). The stored history keeps the model-free prompt; the stamp lives in the wire copy only (`agent/context/wire.rs::stamp_model_label`)
- **Weak-model routing**: `--weak-model <m>` or `weak_model` runs each user turn on the cheaper model until a step calls a write/exec tool (`write_file`, `patch_file`, `multi_edit`, `run_command`, or process-starting `background_task`), then escalates to `model` for the rest of that turn (one `[sys]` note per escalation). Next turn starts weak again.
- **Thinking knob**: `thinking = "high"` in `config.toml` (global or trusted project overlay) is sent verbatim as `reasoning_effort` on every chat request. No validation — providers without support may ignore or reject the field; opt-in only.
- **`freeloop add <src>`**: install resources from a git URL (shallow clone, `GIT_TERMINAL_PROMPT=0`) or local dir — dirs containing `SKILL.md` copy to `~/.config/freeloop/skills/<slug>/` (same-id replaced; `.git`/oversized files skipped), `*.md` under a `commands/` dir copy to `~/.claude/commands/`. Scan/copy are bounded (8k entries, 5 depth, 200 files, 256 KiB/file).
- **Context pressure**: when estimated API context exceeds **~20k tokens**, the TUI shows a `[sys]` hint (respects `/quiet`).
- **Auto-continue (step cap)**: when a turn exhausts the tool-step cap (**16 steps**) mid-task, it is not an error — the turn is closed, a `[sys]` note announces `auto-continue n/3 — step cap hit; continuing the task`, and a canned continuation user turn re-enters the loop (`(auto-continue n/3) You hit the tool-step limit while working on the task. Continue exactly where you stopped.`). Bounded at **3 continuations**, cancel-aware (Esc still stops everything immediately), and configurable off via `auto_continue = false` in global `config.toml` (global file only). With it off, the cap is the old hard stop: `[err] Stopped after 16 tool steps`.
- **Wire window**: the model never receives the full stored history — each request is trimmed to the last user turns (backstop **12** on unknown windows, **200** on known ones) and a token budget — **~48k est** unknown, else the **model window − 16k** — oldest whole turns drop first (never the in-flight turn, never split tool_call pairs). `api_history` keeps everything for `/rewind` and session save; a one-time `[sys]` note announces the first trim, and `/context` shows `wire: X of Y turns`.
- **Auto-compact**: before each request, if the *stored* history estimate exceeds the **stub threshold** (~32k est unknown window; wire budget on known ones), tool results older than the recent-keep window (6 results, or ~20k est) and assistant `tool_calls` argument blobs (>512 chars) are stubbed in `api_history`; if still above the **drop threshold** (~64k, or wire + 48k), the oldest whole user turns are dropped permanently — each folded into the **rolling digest** first. A `[sys]` line reports what was removed. The estimate is recomputed via `chars/4`, not provider tokenizers.
- **Rolling digest (multi-task memory)**: dropped turns collapse to one line each — the ask, the assistant outcome snippet, files written — persisted in the session file, injected **wire-only** into the system prompt, capped at **8k chars**. `/compact <focus>` queues a focused structured summary (Goal / Progress / Key Decisions / Next Steps / Files) generated as one background model call; `[context].auto_summary = true` (global config, default off) does it automatically after every drop. The summary replaces — never stacks — the mechanical facts it summarized; failures keep the mechanical digest.
- **Overflow recovery**: when the provider rejects a request because the context window is full (HTTP 400 with a window message), stored history is compacted to the wire budget and the request is retried **once**; a second overflow surfaces untouched.
- **`grep`**: literal substring search under workdir; uses **`rg`** when on PATH else in-tree walk; skips `.git` / `target` / `node_modules`; capped matches/files/bytes (`tools/grep.rs`)
- **`glob_file_search`**: glob under workdir (max **200** paths); skips same dirs as grep (`tools/glob_search.rs`)
- **Backups**: before overwriting an existing file, prior content is saved under **`.freeloop/backups/`** in the workdir (`tools/backup.rs`); pruned to the newest 256 snapshots per workdir
- **CLI `exec`**: `freeloop exec -p "…"` one-shot agent turn to stdout; `--json` for scripting; `--jsonl` streams machine-readable `turn.started` / delta-only `item.updated` / full-text `item.completed` / `turn.completed` (or `turn.failed`) events with stable item ids, capped tool arguments, and end-of-turn usage; `--approve-shell` skips TUI approval (allowlist still applies); `--read-only` runs the turn in plan mode; `--output-schema <file-or-literal>` appends a JSON-schema instruction and requires the reply to parse as JSON
- **CLI `doctor --check`**: health report (config, keys, workdir, `rg`, rustc, local agent configs) without importing. When `[sandbox].on`, the backend check is a **live probe** (spawns `true` inside seatbelt/bwrap) — presence alone misleads: `bwrap` on PATH still fails when the kernel denies unprivileged userns (Debian default)
- **Shell deny list** (`tools/shell_deny.rs`): hard-block catastrophic commands (e.g. `rm -rf /`, fork bomb, `curl | sh`); not bypassed by TUI approval
- **Secret redaction with tagged placeholders**: tool results scrubbed for common key/token shapes before API history (`tools/redact.rs`, via `truncate_tool_api`) — placeholders are **tagged** (`[REDACTED:<8-hex of value>`, deterministic). Write tools resolve a tagged placeholder against the file's current contents before applying (crush v1.1.0 write-back parity): the model can rewrite a secrets file it read redacted without corrupting values it must not see, and patches built from a redacted read now match disk. The substitution count is noted in the tool result; the preview computes the identical resolution so the approved diff is what lands on disk. Bounded proof + proptest invariants in `src/verify/` (`docs/verify.md`, `cargo test verify::`)
- **Audit log**: every `run_command` or process-starting `background_task` decision appends a JSON line to `.freeloop/audit.log` — `{ts, tool, command, decision, result}` where decision is `auto` / `approved` / `approved_bypass` / `denied` / `denied_headless`. Command text **and** the short `result` line are secret-redacted. Rotates to `audit.log.1` past 256 KiB. Best-effort (failures are ignored). `.freeloop/` gets a `.gitignore` for machine state (`audit.log*`, `backups/`, `todos.json`, `memory.json`, `background/`) — `config.toml` stays committable.
- **Prompt-injection scan** (`tools/injection.rs`): tool results matching instruction-override patterns ("ignore previous instructions", "system prompt:", …) get a `[warning: …]` prefix prepended to the **API** history copy plus a `[sys]` transcript notice. Also applies to `[heal]` test output. Warning only — the result is still sent.
- **Workdir context**: `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `AIDER.md`, `.cursorrules`, `.windsurfrules`, `.github/copilot-instructions.md`, `.freeloop/AGENTS.md`, plus `*.md`/`*.mdc` under `.cursor/rules/` and `.windsurf/rules/` (frontmatter stripped), merged into system prompt (6 KiB cap each, ~12 KiB total). **User-global memory** appends after project sections: `~/.claude/CLAUDE.md` (Claude Code), `~/.config/freeloop/AGENTS.md`, plus `/memory` stores (`.freeloop/memory.json` project-first, then `~/.config/freeloop/memory.json`; max 24 entries in prompt) — project files win the shared budget
- **Skills**: `skills/mod.rs` scans `SKILL.md` directories (`[skills].paths` first — declared roots win id collisions and the 64-cap — then OpenCode import tree, Cursor, Claude Code, pi, Codex). Catalog appended to system prompt; `$skill-id` in the user message attaches skill body to the API payload (UI unchanged). `@path` file attach unchanged (`mentions.rs`). Rules from `~/.config/freeloop/rules/*.md` merge into system prompt. A `trigger:` frontmatter keyword shows a non-blocking `[sys]` hint when the user input contains it (and `$id` wasn't already used).
- **Heal loop** (`agent/turn.rs::heal_plan`): when `[shell].test_command` is set, it runs after each successful `write_file`/`patch_file`/`multi_edit` (max `heal_steps` per user turn, default 3; bypasses allowlist, deny list still applies). A pass shows `heal ok` in the transcript; a failure appends the output to the API history so the model can fix it
- **Formatter** (`[shell].format_command`, `format_plan`): runs after each successful write/edit, before heal — `{path}` substitutes the diff path (else appended shell-quoted); same bypass/120s spawn as heal; failures are reported to the model without the fix-it framing

## Configuration

Priority: **CLI/env > project overlay > config file > defaults** (`config/file.rs`, `config.example.toml`). API-key env vars feed the CLI tier through the parser's env fallbacks (`ZAI_API_KEY` → `--glm-api-key`, `MOONSHOT_API_KEY` → `--kimi-api-key`, `MINIMAX_API_KEY` → `--minimax-api-key`); the CLI itself is parsed in-tree (`src/cli.rs`, no `clap` dependency).

**Per-project overlay** (trust-gated): `<workdir>/.freeloop/config.toml` uses the same schema and layers over the global file, but only when the workdir is **trusted** — its canonical path is listed in global `[trust].dirs` (written by `/trust`) or the session started with `--trust` (one run). An untrusted project overlay is skipped with a startup `[sys]` notice (`/trust` to persist, `--trust` for one run). Only `model`, `fallback_model`, `weak_model`, `thinking`, `[shell]`, `[[policy]]`, `[mcp.*]`, and `[lsp.*]` are applied — a project `[shell]` section replaces the global one entirely; `[mcp]`/`[lsp]` entries merge (same-name project wins); `[[policy]]` rules append after the global ones (first match wins, so a project can tighten but never weaken a global deny). `provider`, `base_url`, `keys`, `endpoints`, `workdir`, and `extra_read_dirs` are parsed but ignored, so a repo file cannot redirect API calls, inject credentials, or widen its own read scope.

**`extra_read_dirs` / `--add-dir <path>`** — extra directories the agent may **read** (never write) beyond the workdir. `read_file`/`list_dir`/`grep`/`glob_file_search`/`lsp`/`@`-mentions resolve via `validate_read_path` (workdir → then each root, canonicalized). Global file + CLI flag only; writes stay confined to the workdir (use `/cd` to move write scope).

**Secret-bearing files** are written owner-only: `config.toml` (`save_tui_theme`, `migrate`, `import opencode` incl. the `opencode-import.toml` alt) and OpenCode `mcp.json` go through `write_private_file` — `mode(0o600)` at create plus `set_permissions` to normalize a pre-existing permissive file.

**`[endpoints]`** — per-provider base-url overrides (`kimi = "https://api.kimi.ai/coding/v1"`), used when a key targets a non-default endpoint (coding-plan/region variants). `AppConfig::endpoint_for(p)`: active provider's `base_url` wins → `[endpoints]` override → provider default. Migration writes it from OpenCode `options.baseURL` and known coding-plan auth ids.

### Shell allowlist

```toml
[shell]
allowlist = ["cargo ", "git ", "ls"]
```

When non-empty, `run_command` only runs if the command string equals or starts with an entry (prefix match). Blocked commands return an error string to the model; system prompt notes when allowlist is active.

### Shell approval (TUI)

```toml
[shell]
require_approval = true
```

When `require_approval` is true, the TUI prompts **y/n** before `run_command`, except **likely read-only** commands (`ls`, `git status`, `cargo check`, …) auto-run (`tools/shell_readonly.rs`; deny list still wins; `KEY=val` env prefixes are peeled before classifying). When the allowlist blocks a command, the same prompt appears; **y** runs it once (bypass allowlist for that invocation only). **n** or **Esc** denies and the tool returns `error: user denied shell command` to the model. While prompting, the input area shows the command(s) and other keys are ignored.

**Batched**: all `run_command` calls in one model step that need approval are collected into a **single** prompt (the block fits 3 rows: 2 command lines + `… +n more` when more than 3 — the summary row is reserved, never clipped); **y** approves every command in the step, **n** denies all. Read-only calls in the same step still auto-run. **ACP / headless** auto-runs the same read-only set; other commands fail closed without a TUI.

### OS sandbox for spawned commands

```toml
[sandbox]
on = true                                  # default false
writable = ["~/.cargo", "~/.rustup", "~/.npm"]  # extra writable roots (toolchain caches)
network = true                             # default true; false closes the exfil path
```

When `on`, every spawned child — `run_command`, `format`/`test` hooks, `[mcp.*]`/`[lsp.*]` servers — runs confined: **workspace-write** semantics (writes allowed only under the workdir + tmp + `writable` roots; read/exec everywhere; network per the flag). Backends: `sandbox-exec` (seatbelt) on macOS, `bwrap` on Linux; **fail-closed** when enabled with no backend. File tools are *not* sandboxed — they're already confined in-process by `validate_work_path` (the agent itself must write sessions/config outside workdir, so process-wide jails don't apply). Honest limit: network-on confinement stops destructive writes but not exfiltration of readable files — set `network = false` for that.

**Overlay rule**: `on`/`network` are GLOBAL-only — a project `[sandbox]` may add `writable` roots but can never weaken confinement (same redirect-attack class as `endpoints`). When a confined command exits non-zero with a permission-denial signature (`Operation not permitted` / `Permission denied` / `deny(`), the result appends a confinement hint naming `writable`/`on` as the escape — a raw EPERM otherwise sends the model hunting in the wrong place.

### MCP servers

```toml
[mcp.docs]
command = "npx -y @modelcontextprotocol/server-filesystem /tmp"
```

Each `[mcp.<name>]` registers a stdio MCP server reachable through `mcp_call`. Servers spawn lazily on first call and are killed at drop (whole process group — a launcher's children can't outlive it); framing is newline-delimited JSON-RPC 2.0 (the common stdio-server shape — not Content-Length). Response lines cap at 4 MiB (newlineless streams can't grow unbounded during the 30s deadline) and result text at 64 KiB. Project overlays may add/override entries (same risk profile as `test_command`).

### Language servers

```toml
[lsp.rust]
command = "rust-analyzer"
extensions = ["rs"]          # file extensions routed to this server

[lsp.ts]
command = "typescript-language-server --stdio"
extensions = ["ts", "tsx"]
```

Each `[lsp.<lang>]` registers a stdio language server for the `lsp` tool. `extensions` is required — it maps a file path to a server so the tool schema stays language-free. `command` runs via `sh -c` in the workdir (rootUri). Frames cap at 8 MiB, header lines at 8 KiB; drop kills the whole process group.

### Heal / post-edit check

```toml
[shell]
test_command = "cargo test"   # or "go test ./...", "npm test", "pytest"
heal_steps = 3                # max runs per user turn
```

### Model fallback

```toml
fallback_model = "kimi-k2-0905-preview"   # retried once on provider error
weak_model = "glm-4.5-air"                # read-only steps; escalates on write/exec
```

### Skills

```toml
[skills]
enabled = true
paths = []   # extra roots with skill subdirs or SKILL.md
```

Disabled when `enabled = false`. Catalog and rules refresh on each send and on `/reload` / `/skills`.

### Auto config refresh

Before each user message, if `config.toml` **or** `.freeloop/config.toml` mtime changed, `[shell]` is reloaded (same as `/reload` shell portion) without restarting the binary; `agent.heal` is re-synced too. `/cd` also re-reads the overlay for the new workdir.