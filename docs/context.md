# Context Management

How freeloop bounds what it sends to the model, what it stores, and how to see it.

## Why not send full history?

Every model call pays for its input tokens — resending a whole conversation each
step is the single biggest latency and cost driver in a coding agent. freeloop
therefore keeps two distinct views of the conversation:

| Layer | What | Mutable? | Code |
|---|---|---|---|
| **Stored history** | `agent.api_history` — everything; backs `/rewind`, `/context` counts, session save | Yes, by compaction only | `agent/context/compact.rs` |
| **Wire history** | The bounded copy actually sent per request | Rebuilt per request | `agent/context/wire.rs` |
| **Rolling digest** | One line per dropped task (or a structured summary) | Replaced, never stacked | `agent/context/compact.rs` |

The wire layer is **non-destructive**: `messages_for_api` returns a trimmed copy;
`api_history` keeps the full conversation. Nothing the model can't see is lost.

## Budgets: window-derived with lean fallbacks

The bounds below are **derived from the effective request model's published
context window** (`config::model_context_window` — weak routing stays the honest
denominator while active). Unknown or small windows fall back to the fixed lean
constants:

| Budget | Known window (≥ 64k) | Fallback |
|---|---|---|
| Wire turns | `WINDOW_TURN_BACKSTOP = 200` (backstop only — tokens do the work) | `MAX_RESENT_TURNS = 12` |
| Wire tokens | window − `WINDOW_RESERVE_TOKENS = 16_000` (e.g. kimi-k2-0905: 262k − 16k = 246k) | `WIRE_BUDGET_TOKENS = 48_000` |
| Stored stub at | wire budget (stub only what the wire would drop anyway) | `AUTO_COMPACT_TOKENS = 32_000` |
| Stored drop at | wire budget + `DROP_SLACK_TOKENS = 48_000` | `HISTORY_HARD_CAP_TOKENS = 64_000` |
| Recent tool data kept | `KEEP_RECENT_TOKENS = 20_000` est (walked backwards over results) | `COMPACT_KEEP_TOOLS = 6` results |

## Wire layer (per request)

`wire::messages_for_api` builds the request payload:

1. **System prompt** — always first, never dropped. Before each request the
   effective model name is **stamped** into the wire copy's system prompt
   (`stamp_model_label` — `\n\nmodel: <name>`), following weak-model
   escalation, `/model` switches, and fallback retries; the stored prompt
   stays model-free.
2. **Rolling digest** — appended to the wire copy's system prompt
   (`append_digest_to_system`), wire-only.
3. **Active-turn expansion** — `@file` contents and `$skill` bodies are appended
   to the *current* user message only. Older user messages keep their composer
   text but have legacy attachment blocks stripped (`strip_legacy_user_expansions`)
   — attachments don't ride along forever. Stripping requires the block header
   (`\n--- @file` / `\n--- $skill:`); a literal `[attached]` typed by the user
   is kept as-is.
4. **Turn window** — at most the last `wire_turns` user turns. Whole turns only:
   an assistant `tool_calls` message is never split from its `tool` results, and
   the in-flight turn is never dropped.
5. **Token budget** — `wire_tokens` (estimated); oldest whole turns drop until
   the copy fits.

## Stored layer (persistent)

`auto_compact_context` runs inside `build_chat_request` on the **raw**
`api_history` estimate — not the wire estimate, which is already bounded:

- `≥ stub_at` — stub tool data **older than the recent-keep window** (see the
  budget table): tool result bodies become `[compacted tool result — use
  read_file if needed]` and tool-call arguments `> 512 B` become `"{}"`.
- `> drop_at` — additionally drop oldest whole turns permanently, folding each
  into the rolling digest (below).
- Compaction emits one `[sys]` line summarizing what was stubbed/dropped.

`/compact` applies the same stubbing policy on demand (keep-6 fallback semantics);
`/clear` resets history entirely. `MAX_UI_MESSAGES = 500` caps the rendered
transcript (dropped at turn end and session restore).

## Rolling digest (multi-task memory)

The model can only see the wire window — so anything outside it must be
represented. When stored compaction **drops a whole turn**, the turn is folded
into a one-line digest fact before it disappears:

- asked: "fix the parser" → did: "rewrote the tokenizer…" (files: src/parse.rs)

Facts live in `Agent.digest_facts`, are persisted in the session file
(`digest_facts`, serde default), restored on `/resume`/`session/load`, cleared by
`/clear`, and **injected into the wire copy of the system prompt only** — stored
history, `/rewind`, and branches never contain them. The rendered digest is
capped at `DIGEST_MAX_CHARS = 8000` chars (~2k tokens); the oldest facts trim
first, and a single oversized fact is truncated in place.

### Stage 2 — structured LLM summary

The mechanical digest is the default (zero model calls). Two paths can replace
it with a pi-style structured summary (Goal / Progress / Key Decisions / Next
Steps / Files):

- **`/compact <focus>`** — queues a focused summary immediately (TUI generates
  it in the background via the `/model` fetch pattern; ACP queues it for the
  next prompt). Falls back to queue-only when no event plumbing exists.
- **`[context].auto_summary = true`** (global config, default off) — generate a
  summary automatically whenever auto-compaction drops whole turns.

The summary call replaces (never stacks) the mechanical facts it was built
from; later drops append after it — chained. Its usage is attributed to session
and turn totals, but not to the per-step `last_*` values or the step counter.
On failure the mechanical digest is kept and the error surfaces as a `[sys]` note.

## Overflow recovery

When a provider rejects a request because the context window is full
(`provider::is_context_overflow` — HTTP 400 with a window message, matched on
both the streamed and non-stream error paths), the turn loop compacts stored
history to the wire budget (`recover_overflow` — stubs + digest-recorded drops)
and **retries the request once**. A second overflow surfaces untouched. Nothing
dropped → no summary job queued.

## Per-message caps

- **Tool results**: truncated to `TOOL_API_MAX = 6_144` chars before they enter
  `api_history` (`truncate_tool_api` — appended at tool-result record time).
- **Tool-call args**: full-fidelity while recent; stubbed to `"{}"` once old
  enough — a `write_file` of a 20 KB file doesn't cost 20 KB on every later
  request.

## Estimates are estimates

Token math is `chars / 4` (`tokens::estimate_context_tokens`) — deliberately
dependency-free, not a provider tokenizer. Drift is visible and intended: the
header shows `~Nk ctx est` next to real usage (`last Xk+Yk`), and `/context`
shows both so you can eyeball calibration. CJK text can exceed the estimate —
the generous turn backstop on known windows covers the gap.

## Transparency surface

| Where | What it shows |
|---|---|
| Header | `N msg · ~Xk ctx est (P%) · Yk session · last A in + B out` — `(P%)` when the model's window is known (`config::model_context_window`) |
| `/context` | `limits:` `window Nk` + all budgets (window-derived or fallback) · `digest:` entries + est · `wire: M of N turns · K msgs · ~P% of window` · `breakdown:` by role · `top:` heaviest messages · `turn:` real usage |
| `/status` | Session + the same `tokens:` line |
| Per step | `model · X in + Y out` real usage lines |
| Turn end | `turn · N call(s) · X in + Y out · Ns` (wall-clock) |
| First trim | `[sys] context window: sending last M of N turns …` (once per session) |
| Compaction | `[sys] context auto-compact: … old turn(s) dropped … rolling digest` |
| `/quiet` | Suppresses the routine sys lines only — header and `/context` unaffected |

## Invariants

- Never split an assistant `tool_calls` message from its `tool` results.
- Never drop the in-flight user turn (wire window or compaction).
- Wire trimming and digest injection never mutate `api_history`.
- Stored compaction is the only destructive path, and it always preserves the
  newest turn.
- Digest regeneration replaces; it never stacks (same header twice = a bug).
- The digest estimate is bounded (`DIGEST_MAX_CHARS`), so it can't become the
  new unbounded growth path.

## Tests

- `agent/context/wire.rs` — window, budget, identity-under-limits, pair safety,
  digest injection/stacking guards.
- `agent/context/compact.rs` — stubbing, arg caps, whole-turn drops, digest
  facts, keep-recent token window.
- `agent/context/tokens.rs` — estimate, breakdown, ranking, usage accumulation.
- `agent/context/mod.rs` — budget derivation, drop→digest path, digest caps,
  repeated-compaction growth invariant.
- `tests/context_budget.rs` — e2e via a local HTTP mock: captured request bodies
  prove wire caps, stubs reaching the wire, digest facts on the wire, the
  stage-2 summary call, default-off summaries, and overflow compact-and-retry.
