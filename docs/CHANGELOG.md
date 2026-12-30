# CHANGELOG

Completed work, newest first. Open items live in `TODO.md`; durable patterns in `MEMORY.md`.

## Done

- [x] **"Model-visible means logged" invariant pin (2026-12-30, intel round 13 Tier B — last open item)**: dsh's reconstructability contract, pinned for freeloop's snapshot session format — `session::tests::restored_session_rebuilds_identical_wire_request` runs a real turn through `MockModel` (tool call + answer, so `api_history` carries assistant `tool_calls` and a tool-result message), `session::save`/`load`, `restore_session` into a fresh `Agent`, then asserts the restored agent's next `ChatRequest` is **identical** to the uninterrupted agent's (serde-value compare). First run green — the wire is already a pure function of logged state: wire-only projections (model label, digest, one-turn expansions, window budgets) are re-derived per request and never stored. SPEC session-resume section documents the pin. Test-only change, no deps.

- [x] **Dependency optimization pass 2 — IDNA backend swap (2026-12-30, user: "optimize the dependency" → "further optimize")**: pinned `idna_adapter = "=1.1.0"` in the manifest — the adapter crate's documented top-level backend-selection mechanism (rustup pins the same crate) — switching reqwest→url→idna from the default 1.2.x ICU4X 2.2 stream to the unicode-rs backend. **−17 lockfile packages (315→298), −16 compiled crates (196→180)**: icu_* ×7 + the zerovec/yoke/zerofrom/zerotrie families + derives, displaydoc, synstructure, tinystr, litemap, potential_utf, stable_deref_trait, utf8_iter/utf_types out; idna_mapping, unicode-normalization, unicode-bidi, unicode-joining-type, tinyvec in. No ICU4X data-table compile time. Trade: release binary 4,915,200 → **5,064,272 B (+146 KB** of runtime tables — the upstream README's stated unicode-rs cost; revert = drop the pin). IDNA runtime perf is irrelevant here (a handful of ASCII API hosts per process); the 1.0.0 stub was rejected outright (breaks non-ASCII hosts, upstream-discouraged). Sweep verified-not-assumed keeps: reqwest `json` (used at http.rs:149), rustls-platform-verifier + security-framework (system CA trust behind proxies), syntect's unconditional bincode/walkdir/fnv/flate2, crossterm defaults + its unconditional document-features dep (both owned by ratatui-crossterm/crossterm upstream — feature unification re-enables them), ACP already minimal (`default = []` + stdio), 17 dev-only crates (proptest + formalmethods, both used by verify/). Gates: full suite green incl. integration + docs_sync; clippy -D warnings clean; `live_tls_handshake` real-network PASS on the new backend. First suite run showed 8 failures — all the documented spawn-timing rotation class (shell/lsp/mcp), caused by a *sibling session's concurrent `cargo build --release` hook compounds* pegging the machine (ps receipts: pid 62010's `.run-cwd` markers), green in the idle queued run — load flake, not regression. Docs: README footprint row (~5.1M bin, 14 deps), ARCHITECTURE dep paragraph + profile sizes (two minimal-profile numbers date-tagged 2026-12-20 pre-swap rather than rebuilt — target/ had been wiped for disk).

- [x] **`/effort` — mid-session reasoning-effort override (2026-12-30, closes the round-14 gap)**: `/effort [level|off]` slash command (TUI) + carried ACP builtin (advertised in `AvailableCommandsUpdate`, agent-side, no model turn) — sets `agent.thinking`, which flows verbatim into `reasoning_effort` on every subsequent request (round-14: CC `/effort` + Codex `--effort` both ship this; freeloop was config-file-only). `freeloop exec --thinking <v>` presets it headless; CLI beats project-overlay beats global file (same precedence as `fallback_model`). `off`/`none` clears to provider default; bare `/effort` shows current. Sweep: COMMANDS + BUILTINS + README `/help` list + thinking-config blurb + SPEC carried list + SPEC slash table + config.example.toml — docs_sync green (9/9). Tests: slash dispatch (set/show/clear) + `--thinking` parse. acp_e2e builtins-count fixture 15 → 16.

- [x] **Competitive intel round 14 (2026-12-30, peer skill harvest — CC 2.1.35x, Codex 0.177–0.180, OpenCode 2.6–2.7)**: scanned four peers' December releases; one adoptable gap queued (`/effort` slash + exec `--thinking` — CC and Codex both ship mid-session reasoning-effort overrides, freeloop was config-only) — **shipped same session, see above**. Three signals verified already at parity, no code needed: Codex's steering-during-compaction fix (freeloop drains steering at step boundaries into per-request wire rebuilds — no drop window) and compaction-accounts-for-incoming-prompt fix (freeloop's `context_overflow_compacts_and_retries_once` covers the overflow path mechanistically); CC's resume-elsewhere notice (lifetime lease, round 13). OpenCode 2.7 subagent/compaction-checkpoint items fold into the deferred background-sub-agents TODO. Benchmark items explicitly parked in TODO (owner decision).

- [x] **Mutation-testing validation campaign (2026-12-30, "leverage mutation test to help validation")**: cargo-mutants scoped to the 7 files backing the docs/verify.md invariants — 325 mutants in 18m (-j 4): 20 caught, 305 unviable (FnValue/Default noise), **0 missed = 100% kill on viable mutants**. A pre-fix partial run had exposed the real gaps (5/14 missed on chat.rs): the `is_false` skip-serializing contract (3 mutants), the `fmt_elapsed` minute boundary (vacuous `59_950` pin, identical under `<` and `<=`), `is_tool_block` truth table (`&&`→`||`). Class-killing tests: exact-minimum token lengths (11/12 bearer, 7/8 `sk-`), golden FNV tag (`[REDACTED:290ffed2]`), per-keyword env-secret arms, CSI `@`/`~` endpoint finals, malformed-OSC swallow pin (first predicted input was wrong — the state-machine trace corrected it: an unterminated OSC swallows the rest either way, only `ESC[` inside one distinguishes `&&`→`||`), `pending` serialize contract. Layer 3 documented in `docs/verify.md`; practice distilled into the global `mutation-testing` skill.

- [x] **Lint guardrails (2026-12-30, lint-guardrails skill)**: three-layer defense with zero new deps — `.githooks/pre-commit` mirroring the AGENTS.md gates in fast-fail order (`cargo fmt --check` → `cargo clippy --all-targets -- -D warnings`; opt-in `git config core.hooksPath .githooks`, bypass `--no-verify`), `[lints.rust] unsafe_code = "deny"` in Cargo.toml (grep-verified zero `unsafe` in src/ + tests/ first — the deny is free, compile-time, hook-independent), and the loop discipline (AGENTS.md step 3) as backstop since there is no hosted CI by owner decision. Baselines were born red: fmt 782 diffs across ~100 files (one-time `cargo fmt` normalize landed first, its own commit) and clippy 1 needless borrow (`http.rs` `&str_at` → `str_at`). Hook verified end-to-end via `git hook run pre-commit`.

- [x] **Session lifetime lease (2026-12-24, intel round 13 Tier B — harness lease parity, warn-not-block)**: two live freeloop processes on one workdir interleave whole-file saves (last writer wins) and silently drop each other's turns. `session::acquire_lease` — a `<hash>.lease` sidecar beside the session file holding the owner pid — warns the second arrival via `[sys]` ("another freeloop instance (pid N) owns this workdir's session…") without blocking, so deliberate parallel use (a quick `exec` beside an open TUI — exec itself is session-less) stays possible. Staleness is self-healing: a dead pid's lease (crash, kill -9) is replaced silently on the next acquire — no cleanup on exit, no stale-lock recovery dance; pid recycling can warn falsely (rare, warning-only). Wired at TUI startup, `/cd`, and `/resume` (incl. same-dir resumes); ACP `session/load` deliberately not leased (no clean warning surface in the protocol — documented in SPEC). Liveness via `kill -0` spawn (same idiom as `kill_process_group` — no libc dep). Tests: `lease_warns_on_live_other_pid_and_takes_over_stale` (live foreign pid warns twice, own pid silent, stale takes over + rewrites, garbage is stale).

- [x] **Scope-discipline prompt line (2026-12-24, first SWE-bench gap fix)**: failure analysis of instance 2148 showed the agent fixing the first recognisable half of a two-part issue and stopping. The shared system prompt now requires full-task coverage — "If a task mentions several behaviors or requirements, address every one and re-check your changes against the full task text before finishing" — one sentence, ~22 tokens/request, all frontends (TUI/ACP/exec). Prompt mechanism per the TODO's sanctioned options; validation on the next benchmark run, escalation to a weak-model self-review pass only if the gap persists. Test: `scope_discipline_guidance_present` (both clauses pinned). SPEC system-prompt row synced.

- [x] **First SWE-bench benchmark run (2026-12-24, user: "run the benchmark" → podman instead of Docker)**: SWE-bench Lite subset (2 `psf/requests` instances) end-to-end on podman (libkrun arm64): `freeloop exec` agent runs at `base_commit`, locally built arm64 eval images, official 4.1.0 harness scoring, gold-patch control. Raw 0/2 resolved; 1963 F2P 7/7 (unresolved only via env-flaky P2P), 2148 F2P 8/10 = 1 test short of gold on the same images. Harness gotchas + env noise floor harvested to MEMORY; improvement items in TODO. Results: `docs/benchmarks/swebench-lite-2026-12-24.md` + rolling `docs/benchmarks/summary.md`.

- [x] **Empty-reply bounded recovery (2026-12-23, intel round 13 Tier B — harness parity, "must be cancel-aware and count toward the step budget")**: a reply with no tool calls and no meaningful text got recorded verbatim and ended the turn — the model saw nothing, the user saw an empty bubble (or `(empty response)` for `content: None`). Now: **one** nudge-and-retry — the empty assistant message is recorded into `api_history` (wire role alternation holds, mirroring how auto-continue keeps `[assistant, tool, user]` shaped), a canned **wire-only** user nudge follows (`(your previous reply was empty — respond to the task now)` — never a ui row; the redundancy principle says the `[sys]` note is the transcript's single fact-owner), and the re-ask is a plain `continue` in `run_turn_steps` — so it consumes a step of the 16-step budget, re-enters through the same per-iteration cancel check, and composes with the auto-continue/overflow machinery unchanged. Bounded by the `empty_recovered` flag in the loop: a second empty reply ends the turn exactly as before. **Consistency fix riding along**: `finish_text_turn`'s `(empty response)` fallback was `unwrap_or` — it fired only on `content: None`; `Some("")` (the very case that motivated the feature) displayed as an empty string. Emptiness is now one definition everywhere (`None` or trim-empty → `(empty response)`). Tests: 2 turn-level (recovery carries the nudge on captured request 2 + api shape `[system, user, assistant(""), user(nudge), assistant(answer)]` + `[sys]` note; second empty → `(empty response)` with exactly 2 requests, no third). 738 lib tests green.

- [x] **`/btw <question>` — read-only side-question child (2026-12-23, intel round 13 Tier A: dsh-code `/btw` parity, "next session" item shipped this session)**: ask a side question without the exchange ever entering the main conversation — a read-only child agent runs the question (`src/agent/btw.rs`: `side_question_child` mirrors the `spawn_agent` inheritance list — fallback client, weak/heal/format hooks, skills, MCP/LSP managers — always read-only, never codebox-sandboxed because a side question usually needs the parent's *uncommitted* state, session cwd resets so a child `cd` can't move the main shell), the answer lands as a `[sys]` block (`btw: <answer>`) and the child's token usage folds into the parent's session totals (pi `appendUsage` parity). The runner never locks the parent — construction happens synchronously in the slash handler (which already holds the agent), the turn runs on the background runtime (`/model`-fetch pattern), and usage rides the new `AgentEvent::BtwAnswered` exactly like `SummaryReady`, so it composes safely with a busy main turn. Guardrails: read-only gate denies writes (unavailable tools, not prompt wording), the cancel watch sender stays alive inside the spawned task (a dropped sender must never read as cancel), no plumbing (tests) answers honestly instead of queueing into the main conversation. TUI-only; queued while busy like every other slash command; the old `[truncated…]`-style dead ends don't apply — a failed child says `btw failed: <e>`. Tests: 6 new (child answers with parent history untouched — the system prompt is the only api row, `len()==1` not `is_empty()`, the construction-seed gotcha; write attempt denied with nothing on disk; bare `/btw` usage; no-runtime fallback; event-channel e2e with MockModel incl. `ui.len()==1`; event arm folds usage without touching `last_*`). Docs: SPEC slash row + TUI-only list, ARCHITECTURE slash list, README, docs_sync SLASH const, AGENTS.md tree. 736 lib tests green (was 730); all integration suites green; clippy zero; release 4,915,200 B (+~16 KB).

- [x] **grep result paging — `offset` cursor + per-file page cap (2026-12-23, competitive intel round 13; alexlayton/harness fff-search semantics)**: a dense file could fill the whole 80-match page and hide every other file's results, and a truncated result was a dead end (`[truncated at N matches]` — the model's only recourse was to re-guess). Both engines now share one page contract (`page_window`/`page_tail` in `tools/grep.rs`): `offset` skips matches in the deterministic walk/rg order, `max_matches` bounds the **page** (collection runs to `offset + max_matches`), at most **10 matches per file per page** with a `[+N more matches from this file in this page]` note, and a page that stops early prints **`[more matches — call again with offset=N]`** — the cursor advances by the raw window length, so suppressed lines are reached by paging, never lost. Footer: `(S shown of C matches, offset O, …)`. Honesty fixes riding along: rg's previously-discarded `drain_stream` truncated flag now drives the more-unknown hint (byte-capped output admits more may exist), and an offset past the end answers `no matches at offset K (N collected)` instead of a bare no-matches. `offset` is `#[serde(default)]` (stored tool calls parse unchanged); the schema description teaches the model the paging protocol. Tests: 14 in `tools/grep` (5 new — per-file cap keeps the sparse file visible, offset pages through a dense file incl. last-page no-hint, offset-beyond-end, a `page_window` cursor-algebra unit pin, hint-names-next-offset; 2 rewritten to the new contract — the old truncation marker was the dead end this fixes). SPEC grep row + schema + MEMORY synced.

- [x] **Esc stops the run from approval/ask modals (2026-12-22, user report: "allow esc to stop the session" — broken in the TUI)**: root-caused live with a pty repro (`script` + scripted SSE mock + request-count as the discriminator — streaming slow/fast drip and mid-`run_command` Esc all interrupted correctly; the only states that swallowed Esc were the three modal early-return branches in `handle_key`). The trap: while a shell `y/n` or write `y/n/a` prompt was up, **Esc denied one batch and the turn kept running** (a denial just re-prompts on the model's next attempt — an approval loop with no exit), and **Ctrl+C/Ctrl+Q were swallowed outright** — no key could stop the session, while the busy label promised "Esc or Ctrl+C stop". Fix (`tui/run/input.rs`): Esc and the interrupt chords now resolve the modal (`n`-style deny / declined answer) **and** trip the cancel token in all three modal states; `n` keeps plain deny-and-adapt; `ask_user` keeps decline reachable via Enter on an empty composer. Status hints say so (`y/n · Esc stops`); SPEC/README interrupt contracts synced. Tests: modal key tables extended with a stops/stays-clear cancel pin (kept the watch receiver alive — a dropped receiver makes `send` a no-op, the tokio watch trap), new `approval_interrupt_chords_stop_the_run` + `ask_esc_stops_but_enter_declines`, e2e `esc_at_approval_stops_the_turn` (deny+interrupt ⇒ turn ends Interrupted, mock sees exactly 1 request), live pty re-run: 1 request + "Turn interrupted" (was: 2 requests + turn completed). 723 lib tests green.

- [x] **UX-fundamentals audit — busy phase honesty + hint/dot consistency (2026-12-21, user request: "audit with ux foundational")**: walked the TUI's main screen through the real journeys (arrive/stream/approve/error/interrupt/scroll) against the seven fundamentals with buffer-level verification. Fixed: **(feedback, High)** the busy phase lied during reasoning — `ThinkingDelta` → bare `Refresh` and `chars>0 → "streaming"` meant turn ≥2 showed `streaming · 500 chars` (the previous turn's count, never growing) for the whole reasoning phase and clobbered the ToolEnd-set `thinking…`; now `Agent::live_stream_phase()` derives `thinking…`/`streaming`/preserve-`None` from the last UI row under the lock the Refresh handler already takes, and the stale count is zeroed while thinking (the live `[think]` row's `⋯ +N chars` marker owns reasoning volume — one owner per fact). The transition-table pin had the clobber as a desired row — corrected in the same commit (a test pinning a bug is worse than no test). **(consistency, Medium)** status hint "click/Ctrl+O tool detail" lagged the row-generic mechanism → "expands detail", pinned buffer-level. **(consistency, Medium)** animated dots doubled the static phase ellipsis (`thinking…….`) → `busy_label` trims the `…` (animation owns it). Accepted: scroll offset in both title and status (deliberate, low harm). Sound: keyboard-only completeness, `/copy` excludes reasoning, bell, orientation. 797 tests green (4 new: phase table rows incl. reasoning + no-clobber, busy-label no-double-ellipsis, hint copy pin). SPEC busy row rewritten; MEMORY harvested.

- [x] **Thinking rows render compact — live tail, collapsed head, one expand mechanism (2026-12-21, user request: "thinking is quite verbose")**: reasoning models stream thousands of chars of `reasoning_content` before any content, and the uncapped `[think]` transcript row flooded the screen (and re-rendered O(msg) per frame). New contract in `render_thinking_row` (`tui/ui/transcript.rs`): **live** (busy + last row, not expanded) → newest ~320 bytes char-snapped (`tail_slice`, O(cap) per frame) under an exact `⋯ +N chars` volume marker (the status bar counter tracks the assistant message, which is still empty during a reasoning phase — this row is that fact's owner for thinking); **collapsed** → ~240-char head + `⋯ +N chars — click or Ctrl+O to expand` hint; **expanded** → full text. Thinking rows joined the tool-block expand machinery — renamed to row-generic `expanded_rows` / `toggle_row_expand` / `expand_hit_spans` / `focus_expandable_idx` / `pick_visible_expandable` (~40 compiler-verified sites) — so click and `Ctrl+O` work uniformly. fp rule harvested: the busy flip is not content but changes the render, so it's hashed in the outer fingerprint and passed as `live` into `msg_fingerprint`. Full text always stays in `ui_history` (session/export/ACP unaffected — only the render is bounded). Tests: 6 new units (collapse/hint, short-no-marker, live↔collapse transitions, expanded, spans, busy-flip fp) + window-copy pin extended with a thinking row; 795 green. README keys/UX rows, SPEC mouse/layout/response-dialect rows + stale README progress-row line synced; MEMORY harvested.

- [x] **Streaming frame cost budget — 35 ms → ~90 µs (2026-12-21, user request: "continue to optimize streaming speed")**: the busy streaming frame stacked three O(history) costs, each measured with a `#[ignore]` bench (`stream_frame_bench::frame_costs`) before and after. (1) **Whole-history re-render → per-message scratch**: the outer-fingerprint-keyed cache re-rendered ALL messages whenever streamed content changed (the key misses every frame by construction); `TranscriptCache.per_msg` (`MsgRender { fp, lines }`) + `msg_fingerprint` (idx, width, theme, expansion, role, content, pending/elapsed, tool/diff fields) make a miss re-render only the one growing assistant message. (2) **Whole-history flat clone → `starts` offset table**: no flat `Vec<Line>` in the cache — `starts[i]`/`starts[len]=total` plus the separator gap (1 non-tool / 0 tool block) let `copy_visible` clone only the scroll window's rows (166 µs @ 422 lines → 15 µs @ 30 rows, and O(visible) as history grows); `visible_window_copy_matches_full_render_rows` pins every `(start,end)` window against the flat render. (3) **Per-frame deep history clone → scoped borrow**: `Agent::with_ui_messages` runs fingerprint+assemble on a `&[UiMessage]` under the history `std::sync::Mutex` — the per-frame `ui_messages()` deep clone (O(total content), longest lock hold in the loop) is gone; lock is held ~90 µs and never re-entered (render fns are pure over `(messages, app)` — future agent-locking calls inside the closure would deadlock). Frame now: fp ~18 µs (hash_content samples len+head+tail) + warm assemble ~13 µs + one miss render ~45 µs + visible copy ~15 µs. 788 tests green; release 4,898,464 B (+16 KB vs last-recorded binary, Cargo.lock tokio/rustix bump included). MEMORY streaming-frame section synced.

- [x] **Hierarchical rules — nested `AGENTS.md` on-demand loading + `.claude/rules` (2026-12-21, user request: "support rules in agent, learn from other agents")**: surveyed Codex / OpenCode / Claude Code (grounded via live research, not recall) and shipped the intersection that fits the lean charter. **Launch-time**: `.claude/rules/*.md` (project) and `~/.claude/rules/*.md` (global) join the rule-dir scan (frontmatter stripped, sorted, same shared budget) — Claude Code's rule dirs were the one launch candidate freeloop still missed. **On-demand (the monorepo gap)**: when `read_file`/`write_file`/`patch_file`/`multi_edit`/`list_dir` touches a path below the workdir, the `AGENTS.md`/`CLAUDE.md` files between the target and the root load nearest-first, at most one per directory (`AGENTS.md` beats `CLAUDE.md` — a symlinked pair loads once), appended to the tool result's **API copy** as `[rules: <rel>]` blocks after `truncate_tool_api` (rules always land intact even when the body caps; UI transcript unchanged — the `@`-mention API/UI split). Caps: 6 KiB/file, 6 KiB/injection (nearest wins), dedup list persisted in `SessionFile.nested_rules_seen` so `/resume` doesn't re-inject, `/clear` resets. `grep`/`glob` never trigger (scattered matches don't mark a working area — Claude Code's trigger set); CC `paths:` frontmatter gating deliberately not implemented (documented in SPEC). Tests: 7 discovery units (nearest-first, one-per-dir incl. empty-file semantics, root/outside/unresolvable → empty, budget), 4 turn units (API-only + dedup, multi_edit patch paths, non-file tools skip, session-restore no-reinject), 1 wire e2e (`tests/nested_rules.rs` — captured request 2 carries both nested files inside the tool message, request 1 doesn't, UI copy clean). Docs: SPEC nested-rules row, README rules section, ARCHITECTURE context bullet, AGENTS test tree, MEMORY harvest. 709 lib tests green; release 4,881,904 B (+568 B).

- [x] **Informative-element redundancy audit + fixes (2026-12-21, user request)**: measured, not eyeballed — a throwaway `TestBackend` frame that counts probe strings showed a busy streaming frame printing `⠋ streaming · 42 chars` **3× verbatim**, the spinner **5×**, the context estimate **2×** in two different wordings, and the queue count **4×**. Resolved by *one owner per fact, chosen by guaranteed visibility*: `App::busy_label` is now the single live-progress builder rendered only in the status bar (always visible; the header hides below 8 rows and an in-transcript row scrolls away) — the header shows a static `ready`/`busy` word, chat/input block titles are static (spinner-free), the duplicate transcript progress row and `busy_label`'s own queued count are gone; the context gauge moved wholly to the header (which owns session stats) with a status-bar fallback for the 6–7-row window where the header is hidden but the status bar draws. Tool blocks: header summaries are semantic via `tool_call_summary` (`read_file src/x.rs`, `grep TODO in src`, `lsp hover a.rs`) instead of truncated raw JSON — the machine-facing copy that sat above the pretty `arguments:` block — with raw-truncation fallback for unknown shapes; `diff:` dropped its duplicated path/counts; empty results no longer print a dangling `result:`. After: spinner 1, phase 1, chars 1, queued 1, `ctx` 1 per frame. Tests: `busy_progress_renders_in_exactly_one_place` + `context_gauge_is_printed_exactly_once_per_frame` (buffer-level counts at two layouts), `painted_tool_header_shows_the_path_not_raw_json`, 14-case `tool_call_summary` table + unknown-shape fallbacks, diff-label and empty-result pins; the old `status_bar_shows_ctx_files_and_skills` (which `contains("ctx")` still satisfied via the header, leaving the duplicate free to return) was rewritten rather than deleted. SPEC header/status/tool-block contracts + MEMORY synced.

- [x] **Fenced code inside tool output is now syntax-highlighted (2026-12-21, user report: "codeblock in stdout yet not do syntax highlight")**: tool bodies are deliberately literal, so `render_pre_body` and `render_shell_streams` styled every line flat — a fenced block arriving through `run_command` stdout (`cat notes.md`, a formatter, a test run echoing a snippet) rendered as plain text while the *same* block in a model message was highlighted. Added a shared `highlighted_fence(lines, i, stop_at_section_marker)` consumed by both renderers (indexed loops so a block can be consumed whole). Conservative by design because tool output is data, never markdown: an unterminated fence stays literal (a stray ``` must not restyle the rest of a log), a fence interrupted by `--- stderr ---` stays literal, stderr fences stay flat red, and a prose line whose info string contains the fence char is not an opener; delimiter lines stay visible (muted) so copied output is byte-identical. Tests: 4 unit (highlight, unterminated, tilde+info, inline-code prose) + 3 stream (stdout highlighted, stderr flat, boundary-spanning literal) + a **buffer-level** `TestBackend` pin that the `fn` cell is actually painted with a syntax color — verified RED against the pre-fix renderer before going green. SPEC tool-block contract + MEMORY synced.

- [x] **GLM-5.x context windows + longest-prefix table (2026-12-21, follow-up to the host fix)**: `config::model_context_window` had no `glm-5*` entries at all, so a GLM-5.x user (incl. the reported `glm-5.3-flash`) silently got the 48k lean fallback instead of a window-derived budget — for a **1M**-token model that is compaction pressure ~20x too early. Added per-variant windows verified against `docs.z.ai` model pages (5.4/5.3/5.3-Flash/5.3-FlashX/5.2 = 1M; 5/5.1/4.7/4.6 = 200K; 4.5 = 128K; `glm-5-turbo` unpublished → falls through to 200K, under-use only). While adding variants, found the lookup's latent bug: `find` resolves by **table order**, and `glm-5.3-flash` starts with `glm-5`/`glm-5.3`/`glm-5.3-flash` — so a future entry inserted above a specific one would hand a variant its family's smaller window. Switched to **longest-prefix** (`max_by_key(len)`), which is order-independent and deterministic. Tests: 11-assertion table test (variants, case-insensitivity, unpublished fallback) + `glm_5_family_gets_a_window_derived_budget` pinning table→budget so a *missing* entry fails as a budget assertion, not just a number.

- [x] **GLM "insufficient balance" was the wrong host, not an empty account (2026-12-21, user report: "always prompt insufficient balance when I point to glm-5.3, I am sure I have balance")**: root-caused live, not by inspection. A GLM **Coding Plan** key authenticates and lists models on the pay-as-you-go host `api.z.ai/api/paas/v4` but every `/chat/completions` there returns `429 code 1113 Insufficient balance or no resource package` — for `glm-4.6`, `glm-5.3` and `glm-5.3-flash` alike (so the model name was a red herring), while the same key on `api.z.ai/api/coding/paas/v4` returns 200 with a real completion. Fix in `provider/http.rs`: a billing-rejected request against an `/api/paas/v4` URL is replayed **once** on the coding host (`coding_plan_retry_url`, suffix rewrite); only a 2xx is accepted, the winning URL is memoized per process (so later turns skip the wasted 429), both-refused errors now say both hosts were tried, and the send-with-cancel block moved to `send_json` so the retry shares the cancel race and re-raises interrupts instead of folding them into a billing error. Tests: URL-rewrite unit (paas→coding, no double-nest, CN host, non-Z.AI untouched), 3 e2e on the mock (fallback wins, both-refused message, memo = 2 then 3 requests). Verified end-to-end live: `freeloop exec --base-url …/api/paas/v4 --model glm-5.3-flash` now answers. README documents pinning `[endpoints] glm`; SPEC HTTP row + MEMORY synced.

- [x] **Pipeline queued input — `+ <message>` (2026-12-21, user request)**: while busy, `Enter` steers (unchanged); a leading `+ ` pipelines the line instead — it skips steering drains entirely and sends once the current task completes. `QueuedLine { text, pipeline }` flows through the queue (drain_steering skips pipeline lines; pump_queued dispatches at turn end; Interrupt restores with the `+` marker so semantics survive a stop/resubmit). Notes distinguish `pipelined (N) — sends when this task completes` from the steering note; bare `+` shows usage. Tests: push semantics, drain skip, restore marker; README/SPEC synced.
- [x] **Billing-exhaustion fix — `insufficient balance` notices (2026-12-21, user report: "always notice insufficient balance")**: GLM/Kimi/MiniMax word billing failures differently from OpenAI's `insufficient_quota` code — Z.AI/GLM 429s with `Invoking LLM failed due to insufficient balance` (code 1302), which missed the terminal-billing check and was retried as congestion: 3 backoff attempts + a stream→non-stream fallback request, every turn, all surfacing the same notice. `provider/http.rs::billing_exhausted` now matches the family (case-insensitive: `insufficient_quota` | `insufficient`+`balance` co-words | `余额不足`), shared by `is_quota_err` for the fallback guard; the surfaced error names the classification AND keeps the provider's own message (≤200 chars). Tests: matcher unit (incl. `insufficient permissions` NOT matching), GLM-shaped e2e asserting exactly **1** request; SPEC HTTP row synced.
- [x] **Type-to-filter `/model` pick (2026-12-21, user request)**: while the pick is pending, typed text narrows the fetched list live in the status bar (case-insensitive substring on model id / provider name; numbers shown are the original `/model <n>` indices). Enter picks the first listed match — a bare number still picks exactly, non-matching text still sends as a normal message (abort path). Zero new state: filter is a pure fn of `(input, model_choices)` rendered into the status hint chain. Also fixed the stale `click/o` hint left from the Ctrl+O rename. Tests: matcher + hint-formatter units, submit-line first-match/case-insensitivity e2e, status render pin; SPEC `/model` row + README keys section synced.
- [x] **Publish polish — crate metadata + README install path (2026-12-21, loop cycle post-0.1.0)**: `freeloop` v0.1.1 on crates.io — `[package]` gained `repository` (crate page now links GitHub), `keywords` (ai/cli/tui/agent/llm), `categories` (command-line-utilities, development-tools), explicit `readme`; README Install now leads with `cargo install freeloop` (from-source variants kept). Metadata-only patch bump is the honest versioning for this class — next real feature ride goes to 0.2.0. Doc warning fixed same cycle (private intra-doc link → plain code ref, `src/acp/builtins.rs`). Full suite green, dry-run validated (146 files, ~490 KiB), API-verified live.
- [x] **Round-11 audit pass — test-gap closure + formal invariant #11 (2026-12-20)**: self-audit of the long-conversation batch found two untested arms and one new pure helper without a pinned invariant, all closed same-session:
  - **`SummaryReady` event arm** (`tui/run/events.rs`): success replaces the mechanical facts, attributes summary usage to session totals (120/30 → `session_*`, `last_prompt == 0` — a summary is not a step), pushes the `[sys]` note; failure keeps the digest and surfaces "mechanical digest kept".
  - **`recover_overflow` drop path** (`agent/context/mod.rs`): drops to the **wire budget** (not just the drop threshold), folds drops into the digest, and queues the stage-2 summary **regardless of the auto flag** — a window-full error is exactly when the semantic summary matters (documented in docs/context.md).
  - **verify invariant #11** (`verify/properties.rs::append_digest_to_system_is_an_idempotent_projection`): the rolling digest is an idempotent projection over the wire system prompt — re-injecting the same digest never stacks, the base prompt stays a prefix, non-empty digests land under the header (proptest, unicode printable domain, same algebra as stamp #10). `docs/verify.md` updated.
  - 633 lib tests green (19 in `verify::`), clippy clean.

- [x] **Round-11 Tier A+B+C — very long conversations / multi-task (2026-12-20, pi compaction deep-read)**:
  - **Rolling digest (stage 1, always on)**: when auto-compact permanently drops a whole user turn, the turn folds into a one-line digest fact (`- asked: "…" → did: "…" (files: …)` — ask capped 200 chars, assistant snippet 150, files parsed from write-tool args). `Agent.digest_facts` persists in `SessionFile.digest_facts` (serde default — v1 files load), restored on `/resume`/`session/load`, cleared by `/clear`, injected **wire-only** into the system prompt (`append_digest_to_system` — same string-content guard as `stamp_model_label`; stamp still lands after it). Rendered digest capped `DIGEST_MAX_CHARS = 8000` chars (~2k tokens); oldest facts trim first, a single oversized fact truncates in place. Invariant extended: `repeated_auto_compact_never_grows_history` now drives fat user text so drops genuinely run and pins the digest cap.
  - **Stage-2 structured summary (pi parity)**: pi's Goal / Progress / Key Decisions / Next Steps / Files format replaces the mechanical facts it was built from (chained — later drops append after it; never stacks). Two triggers: `/compact <focus>` (TUI: immediate background generation via the `/model` fetch pattern — `AgentEvent::SummaryReady`, degrading to queue-for-next-request when no event plumbing; ACP: uniform queue) and `[context].auto_summary = true` (global config only — a project overlay spending the user's tokens is a wallet decision; default **off**, so mocks/e2e stay deterministic). Summary usage attributed to session+turn totals, not `last_*`/`turn_calls`. Failure → mechanical digest kept + `[sys]` note.
  - **Window-derived budgets (Tier A)**: `budgets_for_window` derives bounds from the effective request model's published window — wire ≈ window − `WINDOW_RESERVE_TOKENS = 16_000` (kimi-k2-0905: 246k vs the old fixed 48k ≈ 18% of the window), turn backstop `WINDOW_TURN_BACKSTOP = 200`, stub threshold = wire budget (stub only what the wire would drop anyway), drop threshold = wire + `DROP_SLACK_TOKENS = 48_000`, recent tool data kept by token budget `KEEP_RECENT_TOKENS = 20_000` (`ToolKeepWindow::Tokens`, pi `keepRecentTokens` parity) instead of the fixed count. Unknown/small windows fall back to the unchanged lean constants (12 / 48k / 32k / 64k / 6). `/context` shows derived-vs-fallback labels.
  - **Overflow recovery (Tier B)**: `provider::is_context_overflow` matches window-full messages on the error chain (HTTP 400 body text reaches it on both stream and non-stream paths); the turn loop calls `recover_overflow` — stub stale tool data, drop whole turns (digest-recorded) to the wire budget — and retries **once**. Second overflow surfaces untouched; a recovery with nothing dropped queues no summary job (no phantom spend).
  - **`compact_history` keeps keep-6 semantics** for manual `/compact` — user-initiated, aggressive is fine; only the auto path is window-aware. Skipped (lean charter, round-11 plan): session-tree entries, branch summarization on `/rewind`, extension hooks.
  - Tests: 13 new lib units (digest facts/render/caps, keep-window walk, budget derivation, wire injection/stacking, summary replace-chain-cap, restore/clear/effective-model, overflow markers) + 3 e2e in `tests/context_budget.rs` (digest+stage-2 summary reaching the wire via captured bodies, overflow 400→compact→retry completes, default-off summaries spend nothing). 630 lib tests green; all feature combos clippy-clean; release 4,865,072 B (+17 KB, no deps).

- [x] **`/review` runtime-bug focus** (2026-12-20, competitive intel round 10 Tier A — CC 2.1.353 parity): `REVIEW_PROMPT` (src/commands.rs) now steers the review to "bugs that show up when the code runs — correctness, security, state and error handling", explicitly skipping compiler/type-checker/linter-visible findings (clippy already gates the loop — review output shouldn't duplicate it) and demoting maintainability notes unless they hide a real bug. One-line prompt change, no tests pinned the old wording, no doc drift (SPEC/README describe `/review` structurally). Round-10 audit companion finding: queued-input-after-interrupt (CC 2.1.353 bug class) verified already correct — `events.rs` drains queued lines back into the composer on `Interrupted` so stopped work is never auto-restarted.

- [x] **Dependency/footprint/speed optimization pass (2026-12-20)** — release **5,305,552 → 4,848,336 B (−457 KB)** with no feature loss, faster clean builds (no C toolchain), and smaller idle footprint:
  - **TLS stack: aws-lc-rs → ring**. reqwest 0.13's `rustls` feature hard-wires the aws-lc-rs provider (C/C++ `aws-lc-sys` + cmake build chain). Switched to `rustls-no-provider` + a direct `rustls`(ring) dep and added `provider::http::ensure_tls_provider` — the one-funnel `Once` install of ring as the process default (reqwest panics at client-build time otherwise: rustls's feature-flag auto-selection only covers its own internal paths, not reqwest's explicit `get_default()` check; 123 tests failed until the install landed, which is the regression signal to remember). −14 lockfile crates (aws-lc-sys, cmake, combine, dunce, fs_extra, jobserver, pkg-config, quinn×3, …), no C toolchain needed to build. `ring::default_provider` deprecation = post-quantum KEX only (aws-lc-rs exclusive); classical X25519 is fine for GLM/Kimi/MiniMax — documented `#[allow]`. Pinned by a live-network `#[ignore]` test: `cargo test --release --lib -- --ignored live_tls_handshake` (real HTTPS round-trip through `build_http_client`).
  - **Profile validated, not changed**: fat LTO + CGU 1 beats thin LTO + CGU 16 on BOTH axes for this dep set — 4,848,336 B vs 7,492,272 B and faster (deps stay bitcode-only; single whole-program codegen pass does cross-crate DCE). `opt-level = "s"` costs +1.2 MB over "z". The 2026-11 size-tuning conclusions re-confirmed with numbers; recorded in MEMORY.md so they're not re-litigated.
  - **Runtime: 2 named worker threads** (`agent_runtime()` in lib.rs, shared by TUI/ACP/exec entry points) instead of `num_cpus` workers — one turn is in flight at a time and blocking tools use `spawn_blocking`'s separate pool; keeps startup and idle RSS flat on many-core machines. `rt-multi-thread` remains load-bearing (the TUI's `rt.spawn` turn loop runs on runtime workers while the main thread draws).
  - Test-hygiene: `PreviewContent` re-export `#[cfg(test)]`-gated (warning-free non-test builds). Variant sizes re-measured for docs: full 4,848,336 B / TUI+syntect 4,048,544 B / minimal 2,739,216 B. 613 lib tests + all integration suites green; clippy zero across default/acp-v2/no-default `--all-targets`; live TLS check green.

- [x] **Formal invariant #10 — `stamp_model_label` (2026-12-18)**: the wire model label's algebra pinned in `src/verify/properties.rs` — **idempotent projection**: `stamp(stamp(x, m1), m2) == stamp(x, m2)` for non-empty `m2` (arbitrary unicode strings, including marker-containing model names and label-embedded bases — the adversarial inputs that would expose stacked labels). Plus: marker-free model appends exactly one marker after the untouched base; empty model is the identity. Chose proptest over a BMC proof deliberately: the 9-char marker makes exhaustive adversarial domains infeasible at meaningful string lengths (`docs/verify.md` #10 documents the choice). This is the differentiator-class check the verify/ layer exists for — the newest pure helper got its invariant the same session it shipped. Widened `agent::context` and `context::wire` to `pub(crate)` (visibility needed by verify/; no behavior change).
- [x] **Coverage pass 5 (2026-12-18): 80.8% → 81.1%, found a real UI bug.** llvm-cov sweep surfaced the zero-hit functions; targeted tests added where the uncovered code was testable logic (not OS/process boundaries — `tui/run/mod.rs` at 23% is the `run()` TTY loop itself, structurally out of scope):
  - **Latent UI bug fixed** (`tui/ui/chrome.rs::draw_input`): the shell-approval banner's `… +N more` overflow summary was generated as row 4 of a 3-row block — **never visible** to the user; a 5-command step showed 3 commands with no summary. Fix: reserve the last visible row for the summary (2 commands + summary when >3). Found precisely because the branch *ran* (covered) but the pixels never did — a render-assert TestBackend test is the only kind that catches this. Test: `draw_input_summarizes_shell_approval_over_three_lines` (asserts `+3 more` visible, 5th command absent). SPEC batched-approval wording corrected to match.
  - `tui/slash/model.rs` 63.5% → 78%: 8 unit tests on `resolve_model_args`/`model_switch` (numeric pick incl. the `checked_sub` zero-guard, plain-name same-provider switch keeping base_url/key, provider-flag+name form, usage bail, cross-provider endpoint reset). Cross-provider key resolution is ambient (reads real env/config) — the dependent test conditionally skips when no key exists. Render tests for the approval banners: chrome.rs 62% → 90% (`draw_input_renders_write_approval_banner`, shell-approval summary, `input_cursor_at_end` multiline math; `WritePreview`/`PreviewContent` re-exported `pub(crate)` for test construction).
  - `AppConfig::test()` provider is **Kimi** with localhost base_url — pinned assumptions about test defaults cost one wrong test each; checked before asserting the second time.
- [x] **Test-hygiene leak fixed + cross-repo rebrand carry (2026-12-18)**:
  - **Leak**: lib tests were writing into the developer's real `~/.config/freeloop/` — TUI save paths (`session::save`, driven by slash tests like `/rewind`/`/export`) and turn/tool error paths (`log_error`) derive from real `$HOME`. 416 leaked test-session JSONs had accumulated in the real dir (5 real sessions kept). Fix: self-initializing `#[cfg(test)]` OnceLock overrides in `session::sessions_dir()` and `error_log::path()` — per-process temp roots, zero test wiring, prod untouched. Pin tests: `lib_tests_route_sessions_to_temp_not_real_home`, `lib_tests_route_error_log_to_temp_not_real_home`. Verified sealed: file count before/after a full test run unchanged. Config.toml reads deliberately NOT overridden — `acp::builtins` tests read the real config on purpose.
  - **Cross-repo carry**: the rebrand broke sibling consumers — `codebox agent` spawned `lightrs exec --jsonl` (now `freeloop …`; fake-toolchain fixture, error strings, docs carried; 33 tests green) and **codepane (lightdesktop GUI client)** probed `lightrs --version` with `LIGHTRS_COMMAND`/`LIGHTRS_ACP_ARGS` env vars (now `freeloop` / `FREELOOP_*`; 326 tests green; **breaking**: users exporting the old env names are silently ignored — settings UI still overridable). `craftine` verified clean. Lesson: a brand/binary rename must sweep sibling repos — `rg -l lightrs` over the projects dir, not just the renamed repo.
- [x] **Audit round — bounded-reads sweep re-run over the whole prod tree (2026-12-18)**: classified every bare `fs::read`/`fs::read_to_string` outside `#[cfg(test)]` (own-dir `~/.config/freeloop` and user-global `$HOME` agent configs exempt per the rule; `preview.rs`/`fs.rs` already metadata-bounded ✓). Three real instances of the class fixed:
  - `.freeloop/config.toml` project overlay (`load_project_config_file`) — repo-controlled file read unbounded; now capped at 1 MiB like the opencode-import sweep (truncation → TOML parse error surfaces honestly). Test: `project_config_read_is_bounded`.
  - `.freeloop/todos.json` (`todo::load`) — repo-visible state read unbounded; now capped at 256 KiB, truncation fails the JSON parse and degrades to the existing empty-list contract. Test: `load_is_bounded_against_giant_todos_json`.
  - `.git`/HEAD display label (`tui/info.rs::git_branch_label`) — workdir-controlled reads unbounded; now capped at 4 KiB (HEAD is a one-line ref). Test: `git_branch_label_bounded_reads` (giant HEAD → bounded nonsense-but-harmless label; giant pointer file → None).
  Secrets-perms (`write_private_file` coverage), panic sites, and spawn surface re-verified clean this pass. 595 lib tests, clippy zero, release 5,305,280 B.
- [x] **Round-9 Tier A + Tier B shipped (2026-12-18)** — all three open items from competitive-intel round 9:
  - **Model identity on the wire** (pi v1.9.1 parity — unnamed models skip reasoning): `wire::stamp_model_label` appends `\n\nmodel: <effective>` to the wire copy's system prompt **per request** — follows weak→primary escalation, `/model` switches, AND the fallback retry (`fetch_model_message` re-stamps when it rewrites `retry.model`). Deliberately wire-only: stored `api_history` keeps the model-free prompt so session files and `/rewind` stay stable — this is why the label lives in `build_chat_request` instead of `ensure_system_prompt` (a stored label would go stale mid-turn on escalation). Tests: 3 wire units (stamp/restamp/skip), `weak_model_used_while_active` extended (label follows weak→primary, stored prompt stays clean), `tests/weak_model.rs` e2e asserts `messages[0].content` ends `model: weak/weak/m` across the captured requests.
  - **Compaction growth invariant pinned** (CC 2.1.352 GB-transcript bug class): `repeated_auto_compact_never_grows_history` drives 40 synthetic tool rounds through `auto_compact_context` — asserts compaction never appends (`len ≤ before`), the raw estimate never escapes `HISTORY_HARD_CAP_TOKENS`, old stubs are idempotent (no stacked stubs), and the system prompt survives model-free. freeloop's mechanical compaction was already in-place — now it *stays* that way under test.
  - **Sub-agent usage attribution** (pi `appendUsage` parity): `TokenStats::merge_subagent` folds a child's `turn_*`/`session_*` totals into the parent at `spawn_agent_outcome` end — the parent's turn line and `/status` now include sub-agent spend (previously the child's usage died with the dropped child agent). Child lock released before the parent lock is taken (no nesting). The parent's `last_*` and `turn_calls` are deliberately untouched — child steps are not parent steps. Tests: `merge_subagent_folds_turn_and_session_not_last_or_calls`, `spawn_agent_usage_folds_into_parent_stats` (110/25 totals, `turn_calls == 2`).
- [x] **Docs audit — all 8 md files + config.example.toml (2026-12-18)**: verified every checkable claim against source (17 tools vs `schemas.rs`, 29 slash commands vs `tui/slash/`, 15 ACP built-ins vs `BUILTINS`, wire/compact consts vs `agent/context/`, mention caps 12/36 KiB, step cap 16, `MAX_UI_MESSAGES` 500, export names, env vars, provider URLs) and fixed the drift found: README install sizes stale (→ measured 5.3/4.5/3.2 MB), README landscape row "13 deps/~4.2M" (→ 12 deps, ~5.3M full) + dated to round 9, README/SPEC migrate list missing pi/Cursor, **SPEC project-overlay field list omitted `[[policy]]`** (it IS applied — `merge_policy` global++project, config.example.toml was right), SPEC `read_file` "512 KiB" → 512 KB (byte-accurate vs `512_000`), ARCHITECTURE missing `provider/http.rs` + stale `tui/slash.rs`/`tui/theme.rs` paths → dirs, AGENTS.md structure missing `skills/ commands.rs audit.rs exec.rs doctor.rs error_log.rs provider/http.rs docs/context.md` + stale pre-split paths (`config.rs`/`tools.rs`/`agent.rs`), config.example.toml mangled parenthetical. Also corrected round-9 intel: `/review` already ships (was mis-flagged as a gap; `BUILTINS` checked). Historical dated size/test-count entries left as-is — true at their date.
- [x] **`spawn_agent` runs writable children in `codebox` sandboxes** (2026-12-15): new `agent/codebox.rs` — `codebox new sub-<slug>` before the child turn (slug from prompt, `-2..-9` on name collisions, PATH + `~/.cargo/bin` lookup), child `Agent.workdir` = the worktree so all file/shell tools are confined there; clean finish → `codebox apply --delete` (merge `--no-ff` into current branch + worktree cleanup), failed/cancelled child or merge conflict → sandbox kept and the tool result names it for manual `codebox diff/apply/discard`. Read-only children and plan-mode parents stay in the real workdir (a worktree only has committed state — it would hide the parent's uncommitted changes). Any setup failure falls back to the parent workdir with a `[codebox]` note; `FREELOOP_SUBAGENT_SANDBOX=0` opts out. codebox/git subprocess calls go through `spawn_blocking` (never block the executor). Tests: `base_name` slug cases + a real `create → write → apply` roundtrip against a temp git repo (skips when codebox absent); the two existing spawn_agent tests moved to a non-git temp workdir so they exercise the fallback deterministically instead of sandboxing the dev repo. SPEC/ARCHITECTURE/README/AGENTS synced; tool description now tells the model its edits auto-merge.
- [x] Preserve non-UTF-8 inline path arguments in the in-tree CLI parser: `--workdir=`, `--add-dir=`, `import opencode --config=`, and `--project=` now take bytes/code units from the original `OsString` instead of its lossy display form. Regression test covers Unix paths with invalid UTF-8; split-value forms were already preserved.
- [x] **`web_search` failure names the cause** (2026-12-07): Brave answers **422 Unprocessable Entity** for an invalid subscription token (not 401), and `tools/web.rs` discarded the error body — the model saw a bare status and could not tell a credential problem from a malformed request. `search()` now reads the capped error body and surfaces Brave's `error.code` + `error.detail`, mapping the known codes to the fix (`SUBSCRIPTION_TOKEN_INVALID`/401/403 → the key is invalid or expired, with where to set it; 429 → rate limited; 402 → plan/quota). `web_fetch` keeps the bare status on purpose — its body is untrusted remote content with no known error shape. Tests: 3 new unit tests (pure mapping + a mock 422 end-to-end); verified live against Brave's real error body.
- [x] **Drop `clap` — in-tree CLI parser** (2026-12-07): `src/cli.rs` keeps the same types (`Cli`, `Command`, `ImportSource`, `ModelFlags`) but parses arguments itself — no `clap`, no `clap_builder`/`clap_lex`/`clap_derive`/`anstyle`. **12 direct deps** (was 13), **324 lockfile packages** (was 329), normal resolve graph **479 → 470** lines, release binary **5,388,800 → 5,288,656 B (−100 KB)**. The parser lives in `src/cli/parse.rs` (types + help text stay in `cli.rs`), so no module exceeds the previous 1382-line record. Behaviour is a drop-in: help text, error wording, exit codes (0 help/version, 2 usage), value forms (`--opt v`, `--opt=v`, `-p v`, `-pvalue`, `--`), global model flags before *or* after the subcommand, env fallbacks (`ZAI_API_KEY`/`MOONSHOT_API_KEY`/`MINIMAX_API_KEY`, set-but-empty counts as present), aliases (`run`, `doctor`), `help <sub>`. Mirrored clap's finer rules: every non-repeatable flag/option errors on a second occurrence; conflicts name the arguments in order of appearance (`--check` first lists every other flag); `--help`/`--version` win over later tokens but not over earlier token errors; the `tip: to pass '--x' as a value, use '-- --x'` line precedes the usage line; unknown long flags after an accepted option shorten the usage. **Verified byte-for-byte** against a scratch build of the old `cli.rs` with clap: 108/108 invocations identical in stdout, stderr and exit code. `Provider::from_id` is now hand-rolled (case-insensitive, `glm`/`kimi`/`minimax`) instead of `clap::ValueEnum`. Tests: 20 unit tests in `src/cli.rs`; `tests/cli.rs` e2e unchanged. Also closed two minimal-build gaps found while validating: the `syntect`-only transcript test is now feature-gated and `tui/highlight/syntect.rs`'s non-syntect branch is lint-clean — all five feature configs pass `clippy --all-targets -- -D warnings` and their tests.

- [x] ACP v2 `session/resume` (2026-12-04): restores per-workdir saved session under client `sessionId`; optional `replayFrom: {type:start}` replays user/agent/thought chunks + `replay_complete`; advertises commands + `usage_update` like `session/new`. Test: `acp_v2_full_session_lifecycle` resume arm
- [x] `/review` read-only built-in (2026-12-04): carried prompt expansion like `/init` — session `FileDiffUi`s inlined (24 KiB cap), one-shot plan mode (`arm_read_only_turn` / `finish_read_only_turn` on turn end), shadows project `review.md`; TUI `ReadOnlyPrompt`, ACP v1+v2 wire path
- [x] MCP formal proofs (2026-12-04): `proof_mcp_filter_tools_subset_and_allow` + `proof_mcp_format_tool_list_bounded` in `verify/formal_proofs.rs`; `docs/verify.md` invariant #7
- [x] Competitive lean batch (2026-12-04): ACP v1 advertises `loadSession: true`; MCP discovery capped (`format_tool_list` 12 KiB, per-tool desc 96 B) + on-demand `mcp_call` `schema: true`; `[mcp.*] enabled_tools` / `disabled_tools` filter after `tools/list`
- [x] Formal verification on `formalmethods` (replaced Kani): `formalmethods` dev-dep; `src/verify/formal_proofs.rs` (`proof::verify` on truncate/shell chrome/redact shape) + `properties.rs` proptest; `docs/verify.md` + README/ARCHITECTURE/AGENTS/MEMORY aligned. Run: `cargo test verify::`
- [x] `timeout_kills_process_group_and_reaps` race fixed — background `(sleep 1; touch)` aligned with 1s timeout; grandchild now sleeps 30s before touch
- [x] `/editor` temp paths parallel-safe: `run_editor_on_tempfile` uses `{pid}-{seq}.md` so lib tests don't race on one file; leak test uses before/after count
- [x] Linux `bwrap` sandbox pinned: extracted `bwrap_argv` (cross-platform shape test: ro-bind, workdir bind, tmpfs/dev/proc, `--unshare-net`, writable extras); `bwrap_actually_confines` live on Linux when `bwrap` on PATH. `docs_sync` now requires `docs/verify.md` in AGENTS.md

- [x] Default install keeps ACP enabled: `default = ["full"]` in `Cargo.toml` so plain `cargo install --path .` can no longer clobber the global lightdesktop-compatible binary with a TUI-only build. TUI-only remains available as `--no-default-features [--features syntect]`; README/ARCHITECTURE/MEMORY and lightdesktop operator notes updated. Regression pin: `docs_sync::default_features_keep_acp_in_the_install`

- [x] code-cli capability migration (lean subset): Brave **`web_search`** (`tools/web.rs` — web/news/videos endpoints, 1–10 titled results, 400-char/50-word query validation, `BRAVE_SEARCH_API_KEY`/`BRAVE_API_KEY` then global `[web].brave_api_key`, 64 KiB response cap, cancel-aware) · process-local **`background_task`** (`tools/background.rs` — start/list/status/output/cancel, shell deny+allowlist+approval parity through `command_for_approval`, process-group cancel, 64 KiB/stream + 8 KiB preview caps, 32-task cap, cleanup-on-exit guard; inspection ops stay plan-mode allowed while start/cancel process control is denied) · **`/memory`** (`memory.rs` — project `.freeloop/memory.json` + global `~/.config/freeloop/memory.json`, add/list/search/delete, 128×2 KiB caps, system-prompt injection, shared TUI/ACP built-in implementation) · multi-format **`/export`** (Markdown plus structured JSON and flattened CSV selected by explicit format or extension). Tests: Brave response fixtures, memory CRUD/search/context, export JSON/CSV/spec parsing, background lifecycle/cancel/policy/approval parsing, ACP `/memory` advertisement + isolated execution, docs-sync extension

- [x] rcode capability migration — structured headless output + ACP usage: `exec --jsonl` streams typed JSONL `turn.started`, delta-only assistant/reasoning `item.updated` plus terminal full-text reasoning/assistant `item.completed`, tool `item.started`/`item.completed` with stable ids/statuses, and terminal `turn.completed` usage (or `turn.failed`, including output-schema validation failure); ACP v1+v2 emit post-turn `usage_update` when the model context window is known, plus after context-changing built-ins/mode changes and session new/load (unknown models omit rather than inventing a size). Tests: JSONL aggregation/id/usage/failure units, spawned `exec_jsonl_streams_turn_items_and_usage`, known/unknown-window units, v1+v2 live ACP lifecycle assertions

- [x] `calculate` tool salvaged from nanochat-rs (`tools/calc.rs`): safe in-process arithmetic (`+ - * /`, parentheses, decimals, commas) with whitespace support, 512-char input cap, 32-level nesting cap, division-by-zero/non-finite rejection — no shell spawn, plan-mode allowed, weak-model stays weak. Diverged deliberately from the nanochat reference by accepting whitespace (its parser allowed spaces in validation but rejected them in parsing). Tests: parser precedence/safety/depth/input-limit/non-finite cases, `execute_tool` dispatch, plan-mode e2e

- [x] Built-in slash commands carried over ACP (`src/acp/builtins.rs`): 13 agent-safe built-ins (`/clear /compact /context /cwd /diff /doctor /fork /init /model /skills /status /todo /undo`) advertise in the same `AvailableCommandsUpdate` as `.claude/commands` and shadow same-name project files; handled ones reply as one `AgentMessageChunk` + `EndTurn` with no model turn (v1: early `PromptResponse`; v2: message chunk + trailing `Idle(EndTurn)` — the shared turn tail never runs), `/init` expands via `expand_slash` (`INIT_PROMPT` moved to `crate::commands`), `/model` mutates a session-local config (`SessionEntry.config`). Wire-verified: `/cwd` → chunk + `end_turn`, zero provider calls; all 13 listed with empty `.claude/commands`. Tests: `carried_builtins_are_sorted_and_dispatchable`, `dispatch_needs_slash_and_splits_args`, `cwd_and_status_reply_without_a_provider`, `model_bare_prints_current`

- [x] ACP v1 `session/load` (bob-desktop lesson — real resume): successful turns now persist the per-workdir `SessionFile` (`session::save` in the prompt Ok arm); `session/load` restores `api_history` via `Agent::restore_session` (context, not just transcript), replays `ui_history` as `user`/`agent`/`thought` chunks before responding (`replay_update` role map — tool/system/error rows skip), honors the client `sessionId`, carries `modes`. No saved file → error, clients fall back to `session/new`. Tests: `replay_update_maps_roles_to_chunks` unit + `acp_v1_session_load_replays_and_restores_context` e2e (replay frames, mode state, and the recorded provider request proving restored history reached the wire)
- [x] ACP v1 native plan updates (bob-desktop lesson): `ToolStart` on `todo_write` → `engine::plan_update` → `SessionUpdate::Plan` (whole list each call, `Medium` priority). Clients render the task panel natively instead of sniffing `ToolCall.rawInput`. Test: `todo_write_args_become_plan_update` (status map, empty/junk args → None)
- [x] ACP v1 session modes (`build`/`plan`): `session/new` responds `modes: {currentModeId, availableModes}` off the agent's `read_only` flag; `session/set_mode` calls `set_read_only` and emits `current_mode_update` (response body empty per spec); unknown mode/session → `invalid_params`. Same gate as TUI `/plan` — `Agent::set_read_only` was already a runtime toggle. Tests: `set_mode_toggles_read_only` unit + `acp_v1_full_session_lifecycle` e2e extended (advertised modes, update notification, bogus-mode error)
- [x] ACP `ask_user` elicitation (2026-12-04): v1/v2 negotiate client form capability, bridge the tool's independent oneshot channel to `elicitation/create`, and return accepted answer or declined sentinel; clients without form support remain fail-closed. `tests/acp_e2e.rs` covers v1/v2 acceptance, cancellation and unnegotiated fallback; `tests/ask_user.rs` covers the separate channel. lightdesktop renders the supported one-string form and rejects other schemas.
- [x] ACP live validation + cancel-coverage fix (user-requested audit): spawned `freeloop acp` and drove real NDJSON JSON-RPC — **v1 6/6 and v2 7/7 end-to-end** (initialize → session/new → prompt streams `agent_message_chunk` → `end_turn`; `session/cancel` mid-turn → `stopReason: cancelled`; session survives). Validation exposed a real bug: **`client.send().await` wasn't cancel-wrapped** — cancel reached retry backoff, the SSE chunk loop, and the non-stream fallback, but a server that accepts and never responds parked the turn for the full 120s HTTP timeout (affected TUI Esc identically — same watch token). `post_json_with_retry` now races `send()` against `cancel_wakeup` (shared helper, deduped the fallback's inline copy). Permanent coverage: `tests/acp_e2e.rs` (feature-gated live NDJSON driver, v1+v2 lifecycles incl. hang-server cancel) + `cancel_interrupts_response_head_wait` unit test
- [x] Pi round-5 batch — all five brainstorm items shipped (462 lib tests):
  - **Steering messages** — `app.queued` became a shared `Arc<Mutex<VecDeque>>` passed into `run_user_turn_shared`; the loop calls `drain_steering` at each tool-step boundary, injecting non-`/`/`!` lines as ordinary user messages via `begin_user_turn` (mention/skill expansion comes free). Slash/bang lines stay queued for local dispatch. Tests: `drain_steering_injects_text_keeps_slash_and_bang`, `steering_line_reaches_first_request`
  - **Project trust gate** — `[trust].dirs` in global `config.toml` gates the `.freeloop/config.toml` overlay (`trusted_project_overlay` shared by `AppConfig::load` + `reload_shell_from_file`). `--trust` = one-run; `/trust` persists. Untrusted startup notice: `untrusted dir — skipped .freeloop/config.toml`. Repo-controlled `[shell]`/`[mcp]`/`[lsp]` no longer load by default in a fresh clone. Test: `trust_round_trip_and_overlay_gate`
  - **Non-destructive rewind** — `/rewind` `split_off`s the tail into a `TurnBranch` (fork-point lens + api/ui tails) instead of truncating; `/branch` lists branches (turn count + escaped prompt preview), `/branch <n>` swap-restores — the replaced tail becomes a branch itself, so switching is reversible. Branches persist in `SessionFile` (`#[serde(default)]` — v1 files load, old readers skip). Test: `rewind_tail_is_restorable_via_branch`
  - **Thinking knob** — `thinking = "high"` (global or trusted overlay) → `reasoning_effort` sent verbatim on each request; opt-in, no validation. Same precedence path as `weak_model` minus the CLI flag
  - **Resource installer** — `freeloop add <git-url|dir>` (`src/install.rs`): shallow clone (`--depth 1`, `GIT_TERMINAL_PROMPT=0`) or local dir; `*/SKILL.md` dirs → `~/.config/freeloop/skills/<slug>/`, `commands/*.md` → `~/.claude/commands/`; bounded scan/copy (8k entries, 5 depth, 200 files, 256 KiB each, `.git` skipped). Tests: `installs_skills_and_commands`, `no_resources_errors`, `skill_dir_name_slugs_to_id`
- [x] Abort returns queued messages to the composer (pi parity — intel round 5): "stop"/Esc left `app.queued` intact, so `pump_queued` auto-fired queued lines the moment the interrupted run went Ready — the user said stop and the queue sent anyway. `AgentEvent::Interrupted` now drains queued lines back into `app.input` (preserving any partially-typed text, queued lines first) with a "restored to input" status hint — same abort-returns-to-editor semantics as pi. Test: `interrupted_restores_queued_to_input`
- [x] `/model` pick persisted + bare-number select: successful switches now write `provider`/`model`/`base_url` to `config.toml` via `save_model_selection` — merge-edit preserving `[keys]`/`[tui]`/etc., `write_private_file` perms, key never persisted (re-resolved from env/`[keys]` next launch). Startup already honored all three keys so restore was free. Selection eased: after the numbered list renders, `pending_model_pick` lets the next bare-number input pick directly (one-shot — any other input clears it, mirroring `pending_ask`'s composer-as-field pattern). `edit_config_at` extracted as the shared read-merge-write (save_tui_theme refactored onto it). Disk write gated on `cfg!(test)` in the handler — unit tests share the dev's real config.toml; file logic covered by `save_model_selection_to` path-injected test. Tests: round-trip preserving `[keys]`/`[tui]`, bare-number pick updates `app.config.model`, non-number clears + normal turn, `ModelsListed` sets the flag
- [x] Import-path bounds (audit sweep tail): `opencode.json` (project-level → repo-controlled) was read unbounded in `load_jsonc` — now `read_to_string_capped` 1 MiB. `import_rules`/`import_hooks` `fs::copy`ed config-declared paths into `~/.config` with no size check — a repo could declare a 100GB `instructions` file → disk fill; `copy_bounded` (1 MiB) skips with honest `(skipped — oversized)` INDEX marks, and `found`/`copied` semantics return whether the copy happened. Tests: `load_jsonc_rejects_oversized`, `rules_marks_oversized_as_skipped`. Rest of the full-class sweep (sessions, ACP locks, panic sites, spawn surface, perms, channels) verified clean — all `unwrap`s on prod paths are the `lock().unwrap()` convention
- [x] `insufficient_quota` not retried (codex 0.59 #6340 parity — intel round 4): `post_json_with_retry` retried every 429 including billing/quota failures — 3 requests + backoff on a terminal error. The discarded 4 KiB error body is now scanned for `insufficient_quota` → bail immediately. Two-path fix: the retry loop itself, plus a `is_quota_err` guard in `send()` so the stream→non-stream fallback doesn't spend a request either (it caught *any* non-interrupt stream error). `is_quota_err` matches `{err:#}` not `to_string()` — callers wrap errors in `.context()`, and `to_string()` sees only the outermost layer. e2e: `insufficient_quota_is_not_retried` (429+quota → exactly 1 request, error surfaces verbatim)
- [x] Migrate/import hardening (audit pass): **`config_lines` TOML injection** — `model`/`base_url`/keys/endpoints interpolated into `key = "…"` unescaped while `append_shell` already used `{s:?}`; a quote or newline in a source value (repo-level `opencode.json` can supply them — `import` merges project docs into GLOBAL state) could split the TOML or inject a `[keys]`/`[endpoints]` section. All value emissions now `{s:?}` (debug quoting = TOML basic-string escaping). Plus `apply_tool`'s `mcp.json` write used plain `fs::write` → umask 0o644 — the secrets-perms sweep covered the opencode-import path but missed the migrate one; now `write_private_file`. Test: `hostile_values_stay_inside_strings` (quote+newline payload round-trips literally, parses, injects nothing). Claude-code scan verified global-only (`~/.claude/settings.json`) — allowlist carry never crosses the repo trust boundary
- [x] Chrome-surface escape injection (audit pass — non-transcript renderers the earlier sweep missed): the escape-injection fix covered transcript bodies but the **approval prompt's command list** (`chrome.rs` raw `Span`), **status bar** (`app.status` — carries `model asks:` question text, progress labels, error text), **busy label** (embeds `app.status`), and **hint chain** (`@`-mention filenames, slash-command names, Δ changed-file paths — all repo/model-controlled) still passed model/repo bytes to the terminal raw. New `escape_controls` (`char::escape_default` — controls show as visible `\xNN`, clean strings pass through) applied at render sites: approval rows, composed status line, `busy_label` (covers header too). Chose *visible* escapes over `strip_ansi` for chrome: a hidden control in an approved command is worse than an ugly one. `undo`/`backup` audited clean meanwhile — `resolve_work_output_path` confines restores, `../`-escape test already existed
- [x] MCP/LSP stdio hardening (audit pass): `read_line` on child stdout was **unbounded** in both clients — a newlineless stream from a buggy/hostile server grew memory for the whole RPC timeout (MCP had no cap at all; LSP's 8 MiB cap only covered the body, not headers). MCP lines now bound at 4 MiB, LSP header lines at 8 KiB — over-cap bails → server drops → next call respawns. Plus `Drop` called `start_kill()` on the leader only despite `process_group(0)` — an `npx`-wrapped server leaked grandchildren every respawn; shared `kill_process_group` (extracted from `kill_process_tree`) now kills the whole group in both clients. Tests: `oversized_response_line_errors` (5 MiB line → clean error), `oversized_header_line_errors` (9 KiB header → error), `drop_kills_process_group` (live: grandchild `sleep` dies on drop)
- [x] Sandbox denial hint (UX gap found in sandbox review): under `[sandbox].on` a command denied a write gets a bare EPERM — "Operation not permitted" with nothing naming confinement as the cause (the escape — `writable` roots / `on = false` — was undiscoverable). Non-zero exit + denial signature (`Operation not permitted`/`Permission denied`/`deny(`) now appends a `[note: [sandbox] confinement is on — …]` line to the tool result. Hedged as a possible-cause note since the same signatures come from ordinary fs perms. Test: `sandbox_denied_write_hints_at_confinement` (live seatbelt denial → hint present)
- [x] `@`-mentions honor `read_roots` + `validate_work_path` dedup (scope-consistency audit): `mentions.rs` used `validate_work_path` — user-declared `--add-dir`/`extra_read_dirs` roots were silently skipped on attach (`Err → continue`). Now `api_user_content(workdir, composer, roots)` → `validate_read_path` — same consent boundary as `read_file`. `validate_read_path` refactored to delegate to `validate_work_path` (was duplicating canonicalize+prefix; the pub fn had gone dead — kept alive as the workdir-read primitive). Test: `api_attach_reaches_extra_root` (absolute path under root attaches; without root silently skipped)
- [x] `web_fetch` SSRF guard (audit pass on under-checked surface): the tool bypasses the shell allowlist entirely — the model could GET `169.254.169.254/latest/meta-data` (cloud instance credentials) even in **plan mode** where web_fetch is deliberately allowed. Added `DENIED_HOSTS` (AWS/Azure/GCP/DO link-local v4+v6, `metadata.google.internal`, Alibaba) checked on the initial URL **and every redirect hop** via a dedicated `web_client` (shared `http_client_builder` base + custom `redirect::Policy` — the provider client stays unrestricted since internal base_urls are legit). `stop()` returns the 302 → non-success error to the model. localhost dev servers stay fetchable (real use case). Residual documented: DNS rebind needs resolved-IP checks. Tests: host coverage incl. bracketed IPv6 + localhost carve-out, direct deny, live redirect-stop
- [x] Sandbox backend live probe in `doctor` (scorecard weakest-next): presence-check upgraded to actually spawning `true` inside seatbelt/bwrap — `bwrap` on PATH still fails on Debian's `unprivileged_userns_clone=0` (the #1 Linux failure), so `found` alone lied. Report now reads "live probe ok" / "probe FAILED (userns disabled?) — spawns fail closed". Static-verified the blind-written bwrap argv meanwhile: mount order ro-`/` → rw-workdir → rw-extras, `--dev`/`--proc`/`--tmpfs /tmp` match seatbelt coverage, `--unshare-net` mirrors `network=false`, `--die-with-parent` matches our spawn model — correct as-is. Test: `seatbelt_probe_runs_confined_true` (live on macOS)
- [x] Orphaned tool_call repair (codex 0.73 #8048 parity — competitive intel found the bug class in our tree): interrupt mid-tool-batch left assistant `tool_calls` with unanswered call_ids in `api_history` (record at :119, `?` propagation skips later calls) → next request 400s on the dangling call, live session AND after `/resume`. `close_orphaned_tool_calls` runs in `build_chat_request` — single choke point covering both — and inserts `[interrupted — no result recorded]` stubs **at the correct position** (after the batch's partial results, before any later user msg — tool messages must directly follow their call). Tests: partial batch + position, complete-batch noop, fully-unanswered (kill-before-first-result)
- [x] `slash.rs` → `slash/{mod,model}.rs` domain split (scorecard rev-3 weakest: 1390 lines, ~2× next file): `git mv` preserved history; `/model` domain (ModelSwitch + 5 helpers, ~145 prod lines) extracted — the only cohesive cluster inside. `pub(crate) use` re-exports keep `crate::tui::slash::*` paths — zero external churn. docs_sync + AGENTS.md tree updated for the path change
- [x] Shell cwd persistence (brainstorm round-2 item 5): `run_command_session` wraps `run_command` — the command runs as `cd '<saved>' && <cmd>; __rc=$?; printf %s "$PWD" > .freeloop/.run-cwd-N; exit $__rc`, the captured `$PWD` becomes the next call's start. Temp-file capture, not an stdout marker — the 64 KiB stream cap keeps *first* bytes, so a trailing marker would be silently dropped on big output. `session_cwd: Arc<Mutex<Option<PathBuf>>>` rides `ShellPolicy` (shared cell — policy clones see the same state; `PartialEq` now manual, config fields only, cwd excluded as ephemeral). Validates the ORIGINAL command before wrapping — deny/allowlist on `cd '/x' && <cmd>` would fail every prefix check. `!cmd` shares the session; fmt/heal hooks keep plain `run_command` (a hook `cd` must not move the model's session); `/cd` + `spawn_agent` children reset to a fresh cell; prompt advertises persistence. Tests: `session_cwd_persists_across_calls` (cd→pwd→reset→pwd), `session_cwd_shared_across_clones`, `session_cwd_survives_failed_cd`
- [x] `--add-dir` / `extra_read_dirs` (brainstorm round-2 item 4): extra **read-only** roots beyond workdir. `ShellPolicy.read_roots` (rides the established policy carrier — zero new `execute_tool` params) → `validate_read_path` resolves workdir then each root. Covers `read_file`/`list_dir`/`grep`/`glob_file_search`/`lsp`; writes stay workdir-only (`/cd` to move scope). **Global-only** merge like `sandbox.on` — a project overlay can't widen its own read scope (`project_cannot_add_read_roots`). `--add-dir` CLI flag (repeatable) merges at load; `/reload` preserves roots ([shell]-only reload). Roots are **advertised in system_prompt** (mcp_names lesson — the model can't guess allowed dirs). Walk-filter bug found + fixed: `grep`/`glob` filtered collected files by `starts_with(workdir)`, which would have silently emptied every extra-root search — now filters by the validated `root` (also stops a workdir-symlink leak outside the requested path). Tests: `read_path_accepts_extra_root_rejects_outsiders` (workdir ✓ / extra ✓ / outside ✗ / `..`-escape ✗), `project_cannot_add_read_roots`, `read_file_through_extra_root`
- [x] `/init` + `/doctor` (brainstorm round-2 items 2–3): **`/init`** returns a canned `SlashAction::Prompt` — model explores the workdir and writes `AGENTS.md` through its normal write tools (approval/deny rules intact; prompt says improve-don't-overwrite when the file exists). ~10 lines via the existing project-command Prompt path. **`/doctor`** — `doctor::run_check` refactored to `report(cfg) -> String` (println → push_str, CLI prints the same text); TUI pushes the report as a `[sys]` block. Added a sandbox-backend probe line (`sandbox-exec`/`bwrap` MISSING → "spawns fail closed") since `[sandbox]` confinement silently erroring is exactly what doctor exists to surface. Tests: `init_returns_canned_prompt`, `doctor_pushes_report`
- [x] `!cmd` shell escape (brainstorm round-2 top item): leading `!` in composer runs the command locally — no model turn, no Busy state (side channel, can run during a turn). Intercepted in `submit_line` before slash routing; `run_command` with `bypass_allowlist=true` (user typed it — allowlist skipped, **deny list + `[sandbox]` still apply**), 120s default cap, output as `$ cmd` echo + `exit=`/stdout/stderr `[sys]` rows. Spawns on `app.rt` + `spawn_blocking` → `AgentEvent::ShellDone` → `push_system` (same idiom as `/model` background fetch); inline path when no runtime (tests). Fixed the receiver-eval trap: `agent.blocking_lock().push_system(run())` would have held the agent lock through the whole command. Tests: `bang_runs_locally_without_kicking_turn`, `bang_still_applies_deny_list`, `bare_bang_shows_usage` + `observe.rs` ShellDone arm
- [x] ARCHITECTURE.md UML mermaid diagrams + drift guard: module component graph (`flowchart TD`) + turn-lifecycle `sequenceDiagram` — the only two kinds the app's own mermaid highlighter layouts. First draft fell back to flat edges (14 nodes → widest layer ~178 cols vs ~100-col budget; no `subgraph`/`&`/classDiagram in the grammar) — tightened to 11 nodes/5 layers (~72 col widest). New test `docs_mermaid_fences_all_render` runs every ```` ```mermaid ```` fence in ARCHITECTURE.md + docs/*.md through `interpret` and fails if a flowchart falls back or a kind is unrecognized — doc diagrams can't silently degrade in-app
- [x] Release footprint audit + tuning: **`opt-level = "z"` + `panic = "abort"` → 4.2 MB default / 3.0 minimal / 4.9 full** (was 7.8/6.1/9.5 — 46% cut). Size-for-speed is free in a network-bound TUI agent; verified no `catch_unwind`/`should_panic` in tree, TUI panic hook still runs before abort. Zero deps added by MCP/LSP/sandbox (`git diff Cargo.lock` empty — tokio features' transitive deps were already in-graph via reqwest/hyper). Fixed doc drift it exposed (README ×3 stale sizes, ARCHITECTURE profile line, TODO scorecard)- [x] OS sandbox (thin layer — graduates the last ⛔ competitive row): `tools/sandbox.rs` `wrap_spawn` wraps every `sh -c` spawn — all command spawns funnel through `shell::run_command` (run_command + fmt/heal hooks covered by ONE call site) plus the `Command::new("sh")` in mcp/lsp managers. `SandboxCfg` rides inside `ShellPolicy` (already flows to every gate — zero new plumbing). Backends: macOS seatbelt profile verified live on Darwin 27 (workdir+tmp+`/dev` writable, `~` write denied, HTTPS outbound ok — needed `ipc-posix-shm`/`system-socket`/`mach-lookup`), Linux `bwrap` argv (`--ro-bind / / --bind wd wd --tmpfs /tmp`), fail-closed when no backend. Config `[sandbox] on|writable|network` — `on`/`network` **global-only** (project overlay can add `writable` roots but never weaken — a repo file must not remove confinement). File tools deliberately NOT sandboxed: already confined by `validate_work_path`, and process-wide jail can't work (agent writes sessions outside workdir). Tests: `seatbelt_actually_confines` (real OS enforcement e2e), `project_can_add_writable_but_never_weaken_sandbox`, profile assertions, off-passthrough
- [x] MCP/LSP/sub-agent audit pass: **`lsp` workdir escape** — `validate_work_path` failure fell back to `workdir.join(path)`, and `join` with an absolute arg returns it verbatim (`/etc/…` escaped the sandbox); validation error now propagates. **LSP read-before-cap** — `sync_doc` read whole files then checked `DOC_MAX`; now `File::open` + `metadata` + `take` like `read_file`. **MCP dead-server caching** — a failed `tools/call` left the dead server in the map and `ensure` returned it forever; now dropped like LSP's rule. **`spawn_agent` inheritance gaps** — children lost `fallback_client` (died where parents recover), `weak_model`, `heal`, `format_cmd`, `skill_catalog`, and the `mcp`/`lsp` managers ("no servers configured" lie); all now inherited — managers shared via `Arc` (no double-spawn, mutex serializes). Dead code removed (`McpManager::{is_empty, server_names}`, `LspManager::is_empty`), one-use `Merge` trait → `with_doc` fn, `didChange` version uses a real counter, `document_symbols` folded into `request`. Regression tests: `lsp_rejects_paths_outside_workdir` (`..` + absolute), `dead_server_drops_and_respawns`, `spawn_agent_inherits_fallback_client`
- [x] Full MCP / sub-agents / LSP (user-approved charter override — graduated the three ⛔ rows): **`spawn_agent`** — in-process child `Agent` sharing the client `Arc` via `new_shared`, depth-capped (children can't spawn), headless approvals fail closed, plan mode inherited, cancel propagates, `Box::pin` for the spawn→turn→spawn async recursion · **`mcp_call`** — hand-rolled stdio MCP client (`mcp/mod.rs`): newline-delimited JSON-RPC `initialize`→`tools/list`→`tools/call`, lazy spawn, 30s deadline, dead-server respawn, server→client requests get method-not-found, `[mcp.<name>] command` config merging project-over-global, names advertised in system prompt, denied in plan mode (unknown side effects) · **`lsp`** — hand-rolled stdio LSP client (`lsp/mod.rs`): `Content-Length` framing, per-language `initialize` (rootUri=workdir), full-text `didOpen`/`didChange` sync refused past 512 KiB, extension→lang routing (`[lsp.<lang>] command` + `extensions`), definition/references/hover/symbols, 15s deadline, failed request drops server for respawn, allowed in plan mode (navigation is read-only). `McpManager`/`LspManager` live behind their own `Arc<Mutex>` — agent lock never held across a server RPC. tokio gained `process`/`io-util`/`time` (were transitive). Tests: spawn_agent e2e via MockModel (parent→child→parent request sequence + depth denial), MCP round-trip against a fake `sh` newline-RPC server, LSP definition round-trip against a fake Content-Length server (`dd bs=1` body read), config overlay merge, `docs_sync` TOOLS extended (it had silently missed web_fetch/ask_user)
- [x] Gap-batch audit fixes: **ACP now honors `--read-only` + `[shell].format_command`** — both were wired in TUI/exec only; moved into `Agent::from_config` so TUI + ACP get them free (exec keeps its own calls — different shell-policy path for `--approve-shell`). **UI lock on pending prompts**: `Interrupted`/`Failed` didn't clear `pending_ask`/`pending_approval`, whose key handlers swallow *all* input — a pending prompt outliving its turn locked the UI; both cleared on terminal events, and Ctrl+C/Q now interrupts while an ask is open (`terminal_events_clear_pending_prompts` regression)
- [x] Competitive-gap batch (README "Competitive landscape" — all 8 ranked gaps): **`web_fetch`** (tools/web.rs — async dispatch from the turn loop since no `reqwest::blocking`; http(s)-only, HTML→text strip, 64 KiB live-bound, cancel-aware) · **plan mode** (`/plan` + global `--read-only`: `READ_ONLY_DENY` gate before shell approval, system-prompt line so the model plans proactively, `· plan` status indicator, `todo_write`/reads/fetch/ask still allowed) · **session fork + resume** (`/fork [name]` → `<hash>-<slug>.json` checkpoint off the canonical path; `/resume` lists all sessions newest-first across workdirs, `/resume <n|name>` restores — cross-workdir also `/cd`s) · **`[shell].format_command`** (`format_plan` — `{path}` substitute or appended quoted; runs before heal via the same bypass/120s spawn; failures report without the fix-it framing; `hook_record` generalizes `heal_record` for fmt+heal labels) · **turn-end bell** (BEL on Done/Failed in events.rs) · **`exec --output-schema <file|literal>`** (appends a JSON-schema instruction; reply must parse as JSON — `validate_json_reply` strips a lone fence; syntactic not schema validation, full validator = heavy dep) · **`ask_user`** (`AskUserRequest` oneshot like CommandApproval; Enter sends answer, Esc → `(user declined)`; headless/ACP fail closed). Tests: plan_mode.rs, ask_user.rs e2e (mutex-free during ask wait like the approval regression), fork/list/load_named, format_plan substitution, validate_json_reply, resolve_ask, /plan toggle, status-bar plan indicator, web strip/fetch/scheme tests
- [x] Indicator audit fixes: Ready-state `app.status` (turn failure, slash error) now renders its **text** in the status bar — `set_error_status` previously recolored the hints red but the message itself was invisible (error rows still land in the transcript via `push_error`); `/status` gained a `files changed: N (a.rs, b.rs…)` line off the new `Agent.changed_files` tracker. Tests: `status_bar_shows_error_text_over_hints`, `status_lists_changed_files` (+empty case)
- [x] Always-on session indicators in the status bar: `~N ctx (P%)` estimate now leads the bottom status line in both ready and busy states (was header-only, easy to lose under `<22` rows or while scrolling); `Δ file1, file2 +n` lists files written by write/edit tools this session — `Agent.changed_files` (BTreeSet) records `FileDiffUi` paths in `record_tool_outcome`, rebuilt from persisted diff rows on `restore_session`, cleared on `/clear`; `$skill` ids show which skills attached to the latest turn — `Agent.turn_skills` filters `collect_skill_invocations` to real catalog ids in `begin_user_turn` plus a `[sys]` `skills attached:` transcript note. `context_compact_text` is the short form of `context_usage_text`. Tests: compact text, record/restore tracking, skill filtering + sys note, status-bar render (ready + busy)
- [x] ACP capability exposure (v1+v2 parity): reasoning as `AgentThoughtChunk` (new `ObserveEvent::ThinkingDelta` — was leaking as `AssistantDelta`), tool `InProgress`→`Completed`/`Failed` statuses, `AvailableCommandsUpdate` + `/name` prompt expansion through the shared command table, and **real `session/cancel`** — per-session `watch` token armed/cleared around the turn (was `remove_session` = protocol violation, killed the session). Non-stream fallback now emits a post-hoc `ContentDelta` in `send()`'s `finish` — deltas are the single delivery channel, ending the duplicate "final reply" send in both protocols. Errors map properly: v1 JSON-RPC `respond_with_error`, v2 `Idle(ErrorStopReason)` + visible error chunk. Regressions: cancel-trips-token + session-survives, expand_slash dispatch, thinking-not-assistant event kind, `fallback_emits_post_hoc_content_delta` e2e
- [x] Claude Code parity carries: `~/.claude/commands/*.md` user-global commands merged (project shadows user — `commands::load_from(workdir, home)`); global memory `~/.claude/CLAUDE.md` + `~/.config/freeloop/AGENTS.md` appended to workdir context after project files (`load_workdir_context_for` — home-parametrized so tests never read real `$HOME`); `permissions.allow` `Bash(x:*)` → `ModelProfile.shell_allowlist` → `[shell].allowlist` emitted by `config_lines` at migrate (`deny`/`ask`/non-Bash skipped — no freeloop equivalent, partial security semantics are worse than none)
- [x] Read-before-cap full sweep: `read_file` read whole files before `max_bytes` applied (`File::take`+`metadata` now); `patch_file`/`write_file` prior-content reads bounded at `WRITE_PRIOR_MAX` 1 MiB (patch refuses — needs real content to match; write proceeds sans backup/diff with a summary note); `grep` fallback reads `MAX+1` bytes before the NUL binary-check; `@` mentions use `metadata`+`take`; `.gitignore` + `.claude/commands/*.md` via `read_to_string_capped`; provider success bodies bounded (`http::response_body` 16 MiB — a misbehaving endpoint can't stream GBs inside the timeout). Convention added to AGENTS.md: bare `fs::read`/`read_to_string` outside `~/.config/freeloop` is a finding
- [x] Stream usage opt-in: `ChatRequest.stream_options` (`{"include_usage": true}`) sent on streamed requests — OpenAI-compatible providers omit the terminal `usage` chunk unless asked, so `acc.usage` was silently `None` on every normal turn (header `· N in` + `/context` undercounted). Cleared alongside `stream` on the non-stream fallback; recorded-body assertions in `cancel_interrupts_nonstream_fallback` prove both directions (present on stream, absent on fallback)
- [x] HTTP retry politeness + cancel: `post_json_with_retry` now honors `Retry-After: <secs>` (`max(hint ≤ 30s, exponential backoff)` — a provider's 30s rate-limit hint no longer gets re-hit after 400ms), retries bodies are discarded via the capped 4 KiB reader not `.text()`, and the retry sleep is cancelable (`interruptible_sleep` select on the watch token — a long hint can't outlive Esc). `tests/support` gained `Served::Raw`/`serve_raw` for status+header-driven mocks; e2e regressions: `retry_after_header_is_honored`, `cancel_interrupts_retry_sleep` (and `cancel_interrupts_nonstream_fallback` from the prior pass)
- [x] Per-model response dialects: parsers now accept the union of OpenAI-compatible shapes unconditionally — `content` string or `[{type,text}]` parts, `reasoning_content`/`reasoning` delta fields, index-less `tool_calls` deltas (was hard-required, killed streams on omit), id/type-less tool calls (`normalize_tool_calls` backfills `call_{i}`/`function`), object-form `function.arguments`, and `input_tokens`/`output_tokens` usage aliases. `provider/dialect.rs` `ModelDialect::for_model` holds model policy — `inline_think` splits `<think>…</think>` for deepseek/r1/minimax-m1 names — live via `ThinkSplitter` (tag-fragment hold-back) so thinking streams as `ReasoningDelta`, `saw_think` gates the post-hoc emit. Reasoning → `StreamApply::ReasoningDelta` → muted `[think]` transcript row (live, or post-hoc for non-stream/inline); `ApiMessage.reasoning_content` is receive-only (`skip_serializing`) — never echoed to providers or persisted in api_history
- [x] Terminal-escape injection + secrets-file perms: 3 render paths passed untrusted strings raw — `render_message_body` (model text: OSC 52/title injection), `render_unified_diff` (file bytes), `truncate_inline`/`fd.path` headers (model args; escapes mid-token survive `split_whitespace`) — all now strip via `strip_ansi` (CSI+OSC+two-char). Plus `write_private_file` (0o600 create + normalize existing) for `config.toml`/`mcp.json`/`opencode-import.toml` — keys no longer umask-0o644 world-readable
- [x] Index-stability sweep: `/rewind` truncated `ui_history` but left `expanded_tools` holding dead indices — now retains `i < ui_len` on rewind (prefix indices stay valid since rewind only drops the tail); pending-on-restore (`mod.rs`) and `/clear`→`clear_tool_expansion` already handled. `rewind_prunes_expanded_tool_indices` regression
- [x] Transcript render cache: `transcript_fingerprint` (DefaultHasher over width + expanded set + every rendered field per message, full content bytes) gates the per-frame `transcript_lines` rebuild — a cache hit skips all markdown/syntect work, only the viewport slice runs each frame; prior behavior rebuilt the entire history every 16ms busy tick
- [x] Secrets-to-disk sweep: `audit.log` redacted the command but wrote `result` raw — `env`/`cat .env` output landed on disk unredacted; `result` now passes `redact_secrets`. Plus `ensure_freeloop_dir` drops `.freeloop/.gitignore` (`audit.log*`, `backups/`, `todos.json`) once — machine state can't be `git add -A`'d; `config.toml` stays committable, user's own `.gitignore` never clobbered
- [x] Bounded reads on user-supplied files: `tools::read_to_string_capped` (open + `take(cap)` — bound at the source, `from_utf8_lossy` on the cut) applied to workdir instruction files (`AGENTS.md`/`CLAUDE.md`/rules), `SKILL.md`, and `rules/*.md` — a 1 GB instruction file no longer loads fully before the 6/4 KiB content caps (256 KiB read bound); own-dir reads (`~/.config` session/config) exempt
- [x] Interrupt reaches running shell commands: `watch::Receiver` plumbed turn → `execute_tool` → `run_command` poll loop → `kill_process_tree` — Esc/`stop` now kills a `sleep 600` in ~50ms instead of only acting between steps (heal command covered too); `cancel_stops_running_command` regression
- [x] Full-pipe deadlock fix: `run_command` read stdout/stderr only **after** `try_wait` — any command emitting >64 KiB OS pipe buffer blocked on write and ate the whole timeout (seq 100000: was 120s kill, now ~0.2s). `drain_stream` reader threads consume continuously, retaining ≤64 KiB; same pattern applied to `grep`'s `rg` spawn (was `output()` = no timeout + unbounded buffering → 60s deadline + bounded drain + group kill)
- [x] Cleanup/bounds sweep: `/editor` tempfile leaked when the `$EDITOR` binary failed to spawn (`?` before `remove_file` — restructured so cleanup always runs); SSE `line_buf` unbounded on newlineless streams — extracted `take_completed_lines` (1 MiB line cap + `drain()` instead of per-line remainder copy)
- [x] `run_command` timeout lifecycle: `kill()` alone left un-reaped zombies **and** only signaled the `sh` shell — subprocesses (sleep/build/server) survived orphaned. Now `process_group(0)` spawn + `kill -KILL -- -pgid` + `wait()` — whole tree dies, no zombie; regression test proves the `sleep` grandchild never writes its marker
- [x] Bounded `.freeloop/` growth: `audit.log` rotates to `audit.log.1` past 256 KiB (was append-forever); `.freeloop/backups/` prunes to newest 256 `.bak` snapshots per workdir (was unbounded — `/undo` only reads newest-per-path, tail is preserved)
- [x] Tool `result:` syntax highlight: `read_file` results render through syntect (ANSI-stripped first — file bytes are untrusted), lang derived from `arguments.path` extension; `error:` bodies and shell/grep/ls output stay literal pre (never markdown-parsed)
- [x] Whitespace-preserving render: new `wrap_code_lines` (verbatim chars, char-boundary hard-wrap) replaces the `split_whitespace` word-wrap in code fences, tool/pre output, unified diffs, and mermaid diagram/source rows — fixes lost tab/leading indentation; `wrap_plain_lines` kept for prose only
- [x] `[endpoints]` per-provider base-url overrides: `AppConfig::endpoint_for` (active `base_url` → override → default) used by `/model` switch + list fetch; OpenCode import fills it from `options.baseURL` + coding-plan auth ids (`kimi-code-plan-global`→api.kimi.ai, `minimax-cn-*`→api.minimaxi.com); project overlays ignore it (redirect-attack surface)

- [x] `/model` live picker: bare `/model` fetches `GET /models` per keyed provider on the background runtime (`App.rt`/`ev_tx` wiring, `AgentEvent::ModelsListed`), renders numbered rows (`← current`, error rows for missing keys/401s); `/model <n>` applies the pick through the existing `model_switch` path

- [x] OpenCode key carry is complete: all providers' `options.apiKey` (with `{env:VAR}` resolution), `options.baseURL`, and `opencode auth login`'s `~/.local/share/opencode/auth.json` `type:"api"` entries merged into `[keys]` (config apiKey wins; oauth/unmapped skipped) — covers both `migrate` scan and `import opencode`

- [x] Workdir context reads rule conventions: `.cursorrules`, `.windsurfrules`, `.github/copilot-instructions.md`, and `*.md`/`*.mdc` under `.cursor/rules/` + `.windsurf/rules/` (`.mdc` frontmatter stripped, sorted by name, shared ~12 KiB total cap bounds all sources)

- [x] Migrate detects Codex (`~/.codex/config.toml` → `model_provider`/`model`/`[model_providers.*] base_url`+`env_key`); `provider_from_base_url` host mapper (id substrings ≠ URL hosts: `api.z.ai` ≠ `zai`); priority slot between claude-code and aider; e2e via `env_key = "HOME"`

- [x] Workdir context reads `CLAUDE.md` + `GEMINI.md` (competitor-convention intel: codex→AGENTS, aider→AIDER already covered); SPEC cap corrected 4→6 KiB drift

- [x] Panic fix ×3: `grep` rg-path 64KiB output cap + `skills` rules caps (`&rules[..RULES_MAX_CHARS]`, `&chunk[..room]`) all used raw byte slices — mid-UTF-8 panic; shared `tools::truncate_bytes` boundary walk, boundary-straddling fixtures per site used `String::truncate` — panics on mid-UTF-8 cuts; shared `tools::truncate_bytes` boundary walk (deduped skills copy), regression test with a computed '€'-straddling fixture

- [x] Context precision fix: `slim_stored_user_content` now requires the `\n---` block header — a user-typed literal `[attached]`/`[skills]` no longer truncates their message on resend/session-save; regression test + `docs/context.md` note

- [x] Leanness audit: dep tree clean (only `syn` v2/v3 build dup), 0 dead `pub fn` of 308, `cargo audit` 0 vulns (bincode-via-syntect unmaintained warning accepted — no fix without losing syntax highlighting); CI skipped by owner decision

- [x] ACP state machines: `AcpV1State` (insert/alloc/remove, distinct ids, remove-miss noop) + `V2State::create` tokio tests — `acp/v1.rs` 0→43% lines; remainder is `Stdio` wiring only

- [x] `run_editor_on_tempfile` seam: `/editor` spawn + read-back unit-testable via fake executable scripts (0→73%); `detect.rs` pi/cursor/aider covered via scan-all fixture test

- [x] Migrate orchestrator coverage: `pick_best` unit tests + spawned-binary e2e (`migrate` real run from fake `~/.claude/settings.json`, `--from` miss error, `doctor` auto-bootstrap → config.toml → GLM doctor pass); `migrate/mod.rs` 22.6→86.4%

- [x] `/model` mid-session switch (`/model`, `/model <name>`, `/model <provider> [name]`); `Agent::set_client` swap + `resolve_runtime_api_key`; coverage passes: `tui/slash.rs` 61→86%, `tui/run/input.rs` →94% (synthetic key events + project-command kick), total 84.99%

- [x] Mermaid renderer: layered box layout for `flowchart TD`/`LR` (Kahn ranks, barycenter ordering, `Canvas` junction merging, edge labels on wide spans); flat edge list for cycles / `BT`/`RL` / over-width; sequence rows unchanged; panel bg (`code_bg` + `inline_code_bg` node fill) via `Canvas.kind` → `segment_row`

- [x] OpenCode-style UX signals: `path:branch` in header (`.git/HEAD`, worktree-safe, refreshed on `/cd`), context `%` of model window (`model_context_window` table; glm-4.6/M2.1 204.8k, kimi-k2 256k), `↑N scrolled · End latest` hint

- [x] Scaffold Rust TUI agent with GLM / Kimi / MiniMax
- [x] ACP v1/v2 agent mode (`freeloop acp`, optional via features)
- [x] OpenCode settings import + machine migrate scan
- [x] Streaming assistant tokens in TUI (SSE + live transcript)
- [x] Session resume per workdir (`session.rs`)
- [x] Token usage in header + `/context`
- [x] Codex-style composer (multi-line, history, interrupt, busy spinner)
- [x] Collapsible tool-call transcript (`tool_call` UI; click / `o`)
- [x] Unified diff view for `write_file` / `patch_file` (`similar`, `FileDiffUi`)
- [x] Markdown transcript + syntect + Mermaid ASCII + GFM tables
- [x] Central TUI theme (`tui/theme.rs`)
- [x] Module split (`config/`, `tools/`, `tui/highlight/`, `provider/stream.rs`, `agent/`, `skills/`)
- [x] `tests/docs_sync.rs` — doc/tool/slash alignment
- [x] Recorded HTTP/SSE fixtures (`tests/fixtures/`, `provider_fixtures.rs`)
- [x] Codex-style `@` file mentions + `$skill` attach; `/skills` catalog
- [x] `run_command` allowlist + TUI **y/n** approval (`agent/approval.rs`)
- [x] `/reload`, auto `[shell]` mtime reload, `/quiet` token lines
- [x] Track `MEMORY.md` in git
- [x] `[sys]` transcript styling (`tui/highlight/sys.rs`); ephemeral in session JSON

- [x] `grep` tool — literal workdir search (`tools/grep.rs`; caps on matches/files/bytes)
- [x] Doc audit sync (README/SPEC/ARCHITECTURE/TODO/MEMORY + `docs_sync`)
- [x] Provider stream fixtures (Kimi / GLM / MiniMax SSE shapes in `tests/fixtures/`)

- [x] Optional `syntect` feature — plain code fences when off (`Cargo.toml` `syntect`)
- [x] `/export` — markdown transcript under workdir (`session/export.rs`)
- [x] `/export` tests — tool/diff markdown, workdir write, path escape guard
- [x] Fix `/export` default path — `resolve_work_output_path` (file need not exist pre-write)
- [x] Tier 1 sibling carry: shell 64 KiB cap, HTTP retry/timeouts, flexible `patch_file`, context pressure `[sys]`
- [x] Tier 2: `glob_file_search`, grep→`rg` fallback, `exec`, `doctor --check`, `.freeloop/backups`
- [x] Lean API context — composer-only history, one-turn `@`/`$` attach, tool API cap, slimmer skills/rules system block
- [x] Tier 3 (minicode): shell deny, secret redaction, workdir `AGENTS.md`, `multi_edit`
- [x] Tier 4: `/undo` from backups, `/compact`, read-only shell auto-approve, tool JSON repair, `.gitignore` walk
- [x] Tier A craftine batch 1: queued input while `Busy` + interrupt keywords (`stop`/`wait`/`halt`)
- [x] `/cd <path>` — mid-session workdir switch (session saved under old dir, skills/AGENTS.md rescanned)
- [x] Fallback model — `--fallback-model` / `fallback_model` retries once on provider error
- [x] `todo_write` tool + `/todo` — `.freeloop/todo.md` round-trip, `[todo n/done]` status chip
- [x] Heal loop — `[shell].test_command` runs after write/patch/multi_edit; failures fed back to model, `heal_steps` cap (default 3)
- [x] `/editor` — compose prompt in `$EDITOR`, loads into composer on save
- [x] Skill `trigger` hint — frontmatter keyword prints a non-blocking `tip:` line when input matches (no auto-attach)
- [x] `.claude/commands/*.md` → `/name` project slash commands (`src/commands.rs`; body sent to model, args appended)
- [x] Context auto-compact — `tool_calls` arg stubbing + oldest-turn drop (32k/64k est thresholds); `/compact` now stubs args too
- [x] Clippy cleanup — zero warnings on `cargo clippy --all-targets` (collapsed ifs, let-chains, dead `streaming` branch)
- [x] Atomic session save — temp file + same-dir rename (`session/mod.rs`)
- [x] `/rewind [n]` — drop last n user turns from API+UI history at user boundaries, resave session
- [x] `.freeloop/audit.log` — JSONL record per `run_command` decision (`src/audit.rs`, redacted, best-effort)
- [x] Prompt-injection scan — tool output flagged inline for the model + `[sys]` warning (`tools/injection.rs`)
- [x] Per-project config overlay — `.freeloop/config.toml` applies model/fallback/`[shell]` only (provider/base_url/keys ignored); `/reload`, auto-mtime, and `/cd` all re-sync (heal included)
- [x] Approval batching — one y/n prompt covers all `run_command` calls needing approval in a single model step (`agent/approval.rs::resolve_shell_approvals`)
- [x] Audit fix: agent-mutex deadlock + UI freeze — approval/tool exec no longer run under `tokio::Mutex<Agent>` (`execute_one_tool_shared` + `spawn_blocking`); `ui_history` capped at 500 (`helpers::trim_ui_history`); e2e regression `tests/approval_turn.rs`
- [x] Token transparency — `TokenStats` gains per-turn totals (`turn_prompt/completion/calls`, `begin_turn`); `/context` adds per-role breakdown + top-3 consumers + turn in/out; `turn · N calls · X in + Y out` closes each turn; `/status` now shows the tokens line; `/quiet` gates all routine token sys lines
- [x] Context module extraction — `agent/context/` domain module (`wire`/`compact`/`tokens` + policy `mod.rs`); `/context` gains a `limits:` line rendered from the same consts; `tests/support` mock server captures request bodies; `tests/context_budget.rs` e2e asserts the wire cap (12 turns) + stub markers on real requests; full policy in `docs/context.md`
- [x] Wire context window — `messages_for_api` trims the request payload to last **12** user turns / ≤**48k est** (non-destructive; `/rewind`+session keep full history); stored-history auto-compact unchanged (stub 32k / drop 64k raw); one-shot `[sys]` note + `/context` `wire: X of Y turns`
- [x] Tool output renders clean — ANSI escapes stripped at `run_command` capture (`tools/shell::strip_ansi`: CSI/OSC/two-char) and defensively at render; tool bodies + args render preformatted via `highlight::render_pre_body` (no markdown mangling of `#`/`|`/`---`)
- [x] Live tool rows + elapsed — `UiMessage.pending` row (`◌ name … running`) pushed at ToolStart and replaced in place by the result (`agent.pending_tool`); `elapsed_ms` renders `· 1.2s`; turn-close line gains wall-clock (`turn · N calls · X in + Y out · Ns`); stale `◌` cleared on turn end + session restore (`chat::fmt_elapsed`)
- [x] `ModelClient` trait seam — `provider::ModelClient` (object-safe, hand-rolled `BoxFuture`, no `async-trait` dep); `Agent` holds `Arc<dyn ModelClient>` via generic `new`/`set_fallback_client`; stream→non-stream fallback moved inside `LlmClient::send`; `MockModel` serves canned replies + records requests → in-memory turn tests (fallback retry, interrupt propagation, weak-model pick); interrupt sentinel moved to `provider::INTERRUPTED`
- [x] Weak-model routing — `weak_model`/`--weak-model` serves read-only steps on a cheaper model; first write/exec tool call (`write_file`/`patch_file`/`multi_edit`/`run_command`) escalates to `model` for the rest of the turn (`agent/turn.rs::escalate_from_weak`); e2e `tests/weak_model.rs` asserts the `model` field on captured requests
- [x] Ponytail audit — single turn loop: deleted `&mut self` path (`drive_turn_loop`, `handle_model_message`, sync `execute_one_tool`); exec/ACP use `run_user_turn_headless` over the shared loop; ACP sessions hold `Arc<Mutex<Agent>>` (sessions lock no longer spans turns); fixed dead `not(acp-v2)` match arm that broke `--features acp` build
- [x] Coverage pass 2 (73.9%→76.1%): skills 67→95% (load/hints/attach/slug/rules/parse edges), shell_readonly 70→98% (env-prefix, chains, git/cargo/find tables), grep 63→80% (caps/scope/ci/no-match). Fixed 3 latent bugs: `extra_paths` scanned after ambient roots + `MAX_SKILLS` cap eviction (now first = precedence); `FOO=bar git status` misrejected (classify on env-stripped remainder); grep `path=` silently scanned 0 files under non-canonical workdir (canonicalize at entry)
- [x] Coverage pass (llvm-cov 68.6%→73.9%): backup.rs 33→92% (snapshot/restore/escape-guard tests), slash `run_slash` 27→55% (quit/unknown/diff/rewind/undo/cd handlers), TestBackend draw tests → transcript 19→79%, chrome 0→58%, ui/mod 100%; **found+fixed**: 2-line header's `path:`/ctx row clipped by the bottom border (`Length(header_rows)` → `header_rows + 1`) — `path:branch` was invisible at h≥22
- [x] `/diff` — session change review (aider-style): `session::collect_file_diffs` replays stored `FileDiffUi`s as collapsed `diff` tool rows (expand with `o`/click); `[sys]` summary totals unique files + `+N −M` across writes — zero filesystem reads
- [x] Terminal title — OSC 2 `freeloop · dir[:branch]` + `· ●` while Busy, set on change each loop pass, cleared on exit (`tui::title_escape`, control chars stripped)
- [x] Native copy without losing scroll — mouse reporting narrowed to `?1000h`+`?1006h` (`tui::MOUSE_ON/OFF`); `?1002` drag tracking off → terminal drag-select + Cmd/Ctrl+C work while wheel scroll and tool-row clicks are unaffected
- [x] `/model` — mid-session switch: `/model <name>` (same provider, keeps base URL + key), `/model <provider> [name]` (provider default endpoint + model; key re-resolved via `AppConfig::resolve_runtime_api_key`, fails fast); `Agent::set_client` swaps `Arc<dyn ModelClient>` — header + context % recompute from `client.model()`
- [x] Coverage pass 3 (76.8%→79.4%): `session/mod` 41→90% (`load_file`/`save_to`/`remove_file` path-seam refactor + all reject branches), `opencode/assets` 0→90% (mcp/skills/rules/hooks import + tilde), `tui/info` 66→98% (header/session builders, host label, row-count threshold); `tests/cli.rs` + import e2e → `opencode/mod` orchestrator covered
- [x] Coverage pass 4 (81.5%→84.4%): `run/input` 63→94% (synthetic crossterm keymap: approval y/n/Esc, ctrl-q/q quit-vs-interrupt, history recall, scroll keys, paste/mouse), `agent/context/mod` 50→97% (report/quiet/pressure/compact policy), `config/file` 69→83% (resolve_api_key layers, mtime, skills/tui parse), `tui/mentions` 57→91% (skip-dirs, common prefix, hints), `migrate/` write 98% + profile 90% — **found+fixed**: `anthropic_base_to_profile` doubled `/api/api/paas/v4` on `/api/anthropic` bases. Extracted `Agent::from_config` (shared TUI/ACP client bootstrap dedup)

## Backlog

- [x] MCP import documented (stored `mcp.json`; no in-process server in v0.1)

## Scorecard (2026-12-04, rev 5)

| Dimension | Score | Note |
|-----------|-------|------|
| Correctness & coverage | 5 | 532 lib tests + `verify::` (incl. MCP `filter_tools`/`format_tool_list` proofs); `acp_e2e` 3/3 (v1 load, v2 resume + persist-on-prompt fix); Linux bwrap live when present |
| Agent reliability | 5 | `/review` one-shot plan mode; 15 carried ACP built-ins; v2 `session/resume` + `replay_complete` parity with v1 load |
| UX (TUI) | 5 | `/review` inlines session diffs; existing `/diff`, `/init`, plan mode, OpenCode signals |
| Maintainability | 5 | Single `expand_slash_for_turn` seam (no dead `expand_slash` wrapper); shared v2 `advertise_commands` |
| Docs alignment | 5 | SPEC/README/ARCHITECTURE + `docs_sync` slash list; lightdesktop README builtin drift test |
| Footprint | 5 | Unchanged release sizes; no new runtime deps |
| Token efficiency | 5 | MCP list cap + on-demand `schema:true`; conditional system prompt |

**Weakest next:** brainstorm items are incremental (background sub-agents, timeout→background, sandbox escalation) — deliberate non-goals unless requested.

## Scorecard (2026-12-04, rev 6)

| Dimension | Score | Note |
|-----------|-------|------|
| Correctness & coverage | 5 | Unchanged; desktop pins v1/v2 smoke (`smoke_builtin` v2 resume) |
| Agent reliability | 5 | `tool_call` `kind` + `raw_input` on wire; v2 handshake documented in MEMORY |
| UX (TUI) | 5 | Unchanged |
| Maintainability | 5 | Unchanged |
| Docs alignment | 5 | MEMORY ↔ lightdesktop v2 `initialize` (`info`/`capabilities`); plan cap on v1 init in GUI |
| Footprint | 5 | Unchanged |
| Token efficiency | 5 | Unchanged |

**Weakest next:** same non-goals unless requested; desktop charter closes v2 resume/initialize/smoke loop (2026-12-04).

## Competitive analysis round 7 (2026-12-06 — detailed)

Matrix vs opencode 2.x / crush / goose / codex CLI (agentpedia + ryanalberts
feature matrices, Nov 2026), verified against source:

| Capability | opencode | crush | goose | codex | freeloop |
|---|---|---|---|---|---|
| MCP | yes | yes | yes | yes | yes |
| Sub-agents | yes | n/s | n/s | yes | yes (`spawn_agent`) |
| Plan/read-only mode | yes | n/s | n/s | yes | yes (`/plan`, ACP modes) |
| Permission prompts | yes, fine-grained | yes | 4 modes + per-tool rules | yes, sandbox-tiered | yes — shell + write batch (2026-12-06) |
| AGENTS.md load | yes | yes | yes | yes | yes (8 filenames + rule dirs) |
| Skills | yes | yes | n/s | yes | yes (`freeloop add`) |
| LSP | no | yes | no | no | yes |
| Headless/SDK | SDK | n/s | ACP | yes | `exec --jsonl` + ACP v1/v2 |
| Client/server split | yes | no | partial | yes | yes (acp subprocess model) |
| Providers | 75+ | multi | 85+ | OpenAI-first | 3 presets + any OpenAI-compatible |
| OS sandbox | partial | no | partial | yes (default) | workspace-confine + Linux bwrap |
| Auto-commit | no | no | no | no | no (deliberate — aider-only feature) |
| Release footprint | bun runtime | Go binary | large | large Rust | **5.3 MB single binary** |
| Formal verification | no | no | no | no | yes (`verify::` proofs) |

**Honest gaps ranked by user impact:**

1. **Approval fatigue / no approval memory** — every write batch prompts
   (gate added 2026-12-06). Goose's smart-approval modes and opencode's
   fine-grained permissions exist because naive always-ask trains users to
   approve blindly or abandon the gate. No competitor ships always-ask
   without a remember mechanism. → implemented this round (session
   always-allow).
2. **Provider preset breadth** — 75+/85+ vs 3 presets. Low real impact:
   `--base-url` covers any OpenAI-compatible endpoint; presets are sugar.
   Deliberate non-goal unless requested.
3. **OS-level sandbox default** (codex's bet) — bwrap exists on Linux;
   macOS seatbelt not wired. Deliberate non-goal per lightweight charter.
4. **Background sub-agents / timeout→background** — opencode 2.3 job-table
   machinery. Already recorded as deliberate non-goal below.

## Scorecard (2026-12-06, rev 7)

| Dimension | Score | Note |
|-----------|-------|------|
| Correctness & coverage | 5 | 540 lib + 9 acp_e2e incl. wire-verified permission roundtrips (physical disk state before/after approval) |
| Agent reliability | 5 | Write gate cannot execute pre-approval (e2e-pinned); fail-closed on wire error/cancel/dropped channel |
| UX (TUI) | 5 | Fixed this round: session always-allow — TUI `a` key, ACP `allow_always` wire option, agent-side memory; `acp_v1_write_always_allow_skips_later_prompts` e2e proves the second write never prompts |
| Maintainability | 5 | Largest module 1382 lines (`tui/slash`); clippy zero |
| Docs alignment | 5 | docs_sync green across repo pair |
| Footprint | 5 | 5.4 MB release binary; smallest in matrix by an order of magnitude |
| Token efficiency | 5 | Unchanged |

**Weakest next:** all dimensions at 5 — remaining gaps are deliberate
non-goals (provider breadth sugar, OS sandbox default, background job table).

## Scorecard (2026-12-07, rev 8 — audit round)

| Dimension | Score | Note |
|-----------|-------|------|
| Correctness & coverage | 5 | 603 tests green incl. backup/shell audit-path regressions |
| Agent reliability | 5 | Unchanged |
| UX (TUI) | 5 | Unchanged |
| Maintainability | 5 | Largest module 1382 lines; clippy zero across `--all-targets --features acp-v2` |
| Docs alignment | 5 | docs_sync green |
| Footprint | 5 | 12 direct deps; 5.3 MB release binary |
| Token efficiency | 5 | Unchanged |

**Audit round findings (step 6, all classes swept):**
- Bounded-reads class: two non-test bare reads found + fixed —
  `shell.rs` cwd-capture (workdir-influenced, now 8 KiB capped) and
  `backup.rs` restore (now streaming `fs::copy` — no whole-file alloc,
  byte-exact for non-UTF8 snapshots)
- Panic sites / spawn surface / channels / secrets-perms: clean
  (all prod-path `unwrap`s are the `lock().unwrap()` convention)
- Competitive intel: round 7 was 2026-12-06 (fresh); codex alpha
  releases ship without changelogs — no new lean candidates this cycle

**Weakest next:** unchanged — remaining gaps are deliberate non-goals.

## Scorecard (2026-12-07, rev 9 — tier-1 advanced features)

| Dimension | Score | Note |
|-----------|-------|------|
| Correctness & coverage | 5 | 616+ lib tests; write_policy integration ×3; formal proofs ×2 green; acp_e2e asserts diff wire carriage |
| Agent reliability | 5 | Unchanged |
| UX (TUI) | 5 | Approval banner now renders capped per-file diffs inline — informed consent, not blind approve |
| Maintainability | 5 | clippy zero; preview/gate share arg parsing via pure-extracted `describe_write` |
| Docs alignment | 5 | docs_sync green; verify.md invariants #8–9 |
| Footprint | 5 | No new deps (policy reuses glob_pattern; preview reuses `similar`) |
| Token efficiency | 5 | Unchanged |

**Shipped this round (both tier-1 picks from the advanced-feature analysis):**
- Diff preview inside the write-approval banner — computed pre-write in
  `tools/preview.rs`, capped; TUI renders inline (input box grows); v1 wire
  carries native `ToolCallContent::Diff`, v2 renders into `description`;
  lightdesktop parses both shapes and renders in the permission banner
- Persistent `[policy]` permission rules — first-match allow/deny over
  workdir-relative globs; evaluated per write call BEFORE always-allow
  memory and the prompt; project overlay appends after global rules so it
  can tighten but never weaken a user deny — composition invariant
  machine-verified (formalmethods exhaustive proof, docs/verify.md #8)

**Weakest next:** unchanged — remaining gaps are deliberate non-goals.

## Brainstorm (unprioritized)

*(intel round 6 — Claude Code + Codex CLI, 2026-12-04 — see competitive chat; shipped: MCP list cap + schema fetch, loadSession, tool allowlists)*

*(intel round 3 — codex rust-v0.70–0.73 + opencode 2.3.x, 2026-11-18)*

- **Background sub-agents** — opencode v2.3: `spawn_agent` returns immediately, child reports back when idle; parent keeps working with N concurrent children. Real machinery (job table, report channel, turn interleave) — v2, not lean-now.
- **Timeout→background** — opencode v2.3.1: a command hitting `timeout_secs` keeps running in background and reports later, instead of pgkill. Same job-table machinery as above; our kill contract is deliberate and safer as default — flag-gated at most.
- **Sandbox escalation** — codex "Elevated Sandbox" (0.71–0.72): a denied command can be re-run once outside confinement with approval. Currently sandbox denial is terminal — the user edits `writable`/`on` and retries. Medium machinery (needs a second approval lane + audit trail).
- **Ghost snapshots/commits** — codex 0.73: git-backed invisible checkpoints per turn for instant rewind. Our `/undo` per-file backups + `/fork` checkpoints cover the recovery cases without shadowing the user's git state.
- ~~**Trusted-directory gating**~~ — **shipped** (see Done): `[trust].dirs` gate + `/trust` + `--trust`.
- ~~**`insufficient_quota` retry skip**~~ — **shipped** (see Done): codex #6340 parity.

*(intel round 5 — pi/badlogic pi-mono `how-pi-works.md` + repo, 2026-11-19)*

- ~~**Steering messages**~~ — **shipped** (see Done): shared queue cell drained at each tool-step boundary.
- ~~**Session tree / non-destructive rewind**~~ — **shipped, leaner variant** (see Done): `/rewind` keeps the detached tail as a `TurnBranch`; `/branch <n>` swap-restores. Full parent-linked entry tree (pointer-rewind, fork-on-continue) remains the v2 form if branches prove too shallow.
- ~~**Project trust before resources**~~ — **shipped** (see Done): merged into the `[trust].dirs` gate.
- ~~**Thinking-level knob**~~ — **shipped** (see Done): `thinking` → `reasoning_effort`, verbatim.
- ~~**Resource installer**~~ — **shipped** (see Done): `freeloop add <git-url|dir>` → skills/commands dirs.
- ~~**Abort returns queued messages to the editor**~~ — **shipped** (see Done): on `Interrupted`, queued lines restore to the composer instead of auto-firing via `pump_queued` — previously typing "stop" still sent everything queued behind it.

Pi deliberately non-adopted (charter): in-process TS extensions (no JS runtime — MCP is our tool-extension answer), model-generated compaction entries (ours is mechanical — zero model calls), provider matrix beyond OpenAI-compatible, OAuth login flows.

Verified already-covered: `CLAUDE.md` fallback (we read AGENTS+CLAUDE+GEMINI+cursor/windsurf+global — broader than opencode's fallback-only), malformed-glob honesty (`{}` bails; `[]` isn't glob syntax for us — `[` is literal, result echoes the pattern back), model-based compact (n/a — mechanical).

Competitive gaps adopted 2026-11-16 (full table in README "Competitive landscape"; see Done below): `web_fetch`, plan mode (`/plan`, `--read-only`), session fork + `/resume`, `[shell].format_command`, turn-end bell, `--output-schema`, `ask_user`. Remaining brainstorm:

- ~~Release binary size badge in CI~~ — **deliberately skipped**: project runs no GitHub Actions / hosted CI (owner decision 2026-11-16). Verification stays local: `cargo test`, `clippy`, `cargo build --release` per AGENTS.md Step 3.

### Competitive intel — round 2 (2026-11-17, codex rust-v0.44–0.69 + aider releases)

Lean candidates only (vim nav, MCP OAuth, remote-branch review, pricing tables filtered out):

- ~~**`!cmd` shell escape in composer**~~ — **shipped** (see Done): runs locally on `spawn_blocking`, no turn, allowlist bypassed (user typed) but deny list + sandbox apply.
- ~~**`/init`**~~ — **shipped** (see Done): canned `SlashAction::Prompt`; model writes `AGENTS.md` via its own tools.
- ~~**`/doctor` in TUI**~~ — **shipped** (see Done): `doctor::report()` returns the text; TUI pushes it as `[sys]`. Includes a sandbox-backend probe.
- ~~**`--add-dir <path>`**~~ — **shipped** (see Done): `extra_read_dirs` global-only + `--add-dir` flag; read-only roots via `validate_read_path`; advertised in system prompt.
- ~~**Shell cwd persistence**~~ — shipped (see Done)
- ~~**Configurable compaction prompt**~~ — **not applicable**: freeloop compaction is mechanical (tool/arg stubbing + turn drops — zero model calls), codex's `compact_prompt` rides a model-based summarization call that doesn't exist here. A dead config key is worse than none; revisit only if model-based summarization ever lands.

## Competitive intel — craftine + vendored minicode (2026-11-15)

Sourced from `../craftine` (sibling Rust TUI agent, ~39k lines) and its `craftine/minicode/` vendored reference. Filtered for the lightweight charter — MCP, tree-sitter, vim mode, semantic index, sub-agents, worktrees, pricing tables, browser tools, modes, SDD, hooks system, OS sandbox, keyring deliberately skipped.

### Tier A — cheap, high value

Shipped 2026-11-15 (see Done): queued input while `Busy`, interrupt keywords, `/cd`, fallback model, `todo_write` + `/todo`, heal loop (`[shell].test_command` — config only, no auto-detect), `/editor`, skill `trigger` hints, `.claude/commands/*.md` project slash commands. **Tier A complete.**

### Tier B — moderate weight

- ~~**Approval batching**~~ — shipped: `resolve_shell_approvals` pre-scans the step, one prompt, all-or-nothing verdict.
- ~~**Audit log**~~ — shipped: `.freeloop/audit.log` JSONL per `run_command` decision.
- ~~**Weak model routing**~~ — shipped: `weak_model` config/flag; per-turn escalation on write/exec tools.
- ~~**Per-project config overlay**~~ — shipped: safe-subset `.freeloop/config.toml` (model/fallback/weak/`[shell]`).
- ~~**Prompt-injection warning**~~ — shipped: `tools/injection.rs` scans tool results; flagged prefix goes into API history + `[sys]` notice.
- ~~**Atomic session save**~~ — shipped: temp file + same-dir rename.

### Patterns worth borrowing (not features)

- ~~**Trait seam for tests**~~ — shipped as `provider::ModelClient` + `MockModel` (see Done); `ToolExecutor` seam skipped — tools run against temp dirs cheaply already.
- ~~**Event loop batching**~~ — verified already correct: `tui/run` drains `rx.try_recv()` batches then paints once per wakeup; `redraw_immediately` skips the input poll while events queue; 16ms busy cadence caps delta draws. Opencode's "don't navigate prompt history if dirty" also already covered — `Composer.draft` preserves in-progress input across Ctrl+P/N recall and restores it at the newest end.

## Competitive intelligence round 8 (2026-12-07)

Checked current official release notes after round 7:

| Project | Current signal | Fit for freeloop |
|---|---|---|
| [OpenCode v2.4.5](https://opencode.ai/changelog) | MCP tools survive disconnects and reconnect on the next call; desktop question UI | Existing `McpManager` already drops failed servers and respawns on the next call. Keeping stale tools usable while disconnected adds state without a demonstrated need |
| [Codex CLI 0.174](https://github.com/openai/codex/releases/tag/rust-v0.174.0) | Cloud sessions, docked cloud workspace, richer `/status`, range-highlighted citations | Cloud runtime and workspace orchestration are a different product surface; no lean carry |
| [Goose 1.62](https://github.com/aaif-goose/goose/releases/tag/v1.62.0) | Ongoing desktop, ACP, and MCP development | No new lightweight gap identified |
| [Crush 0.105](https://github.com/charmbracelet/crush/releases/tag/v0.105.0) | Bash plugins can add custom tools and OAuth providers | MCP plus `freeloop add` cover extension needs without executing arbitrary plugin scripts at startup |
| [Pi 1.8](https://pi.dev/changelog/releases/1.8.0) | Stateless MCP revision and local-model discovery | MCP remote/stateless transport is outside the current stdio client; revisit only with an explicit remote-server requirement |

**Decision:** no new backlog item. The remaining feature ideas
(sub-agent orchestration, timeout-to-background, sandbox escalation) remain
explicit non-goals; the newer competitor signals either match existing
behavior or require a different product/transport.

## Competitive intelligence round 9 (2026-12-18 — Claude Code, codex, pi, DeepSeek Harness)

Sources: Claude Code 2.1.352 changelog (raw GitHub), codex `rust-v0.179.0`
release notes, pi v1.8.0–v1.10.0 release notes (pi is also the local
reference install — docs read offline), `deepseek-ai/deepseek-harness`
("dsh", README + docs/architecture.md). "harness" as a standalone product
name: no terminal coding agent ships under that exact name — the two readings
are DeepSeek Harness itself and the harness *category* pi self-describes as
("minimal, extensible agent harness"); both covered below.

| Project | Current signal | Fit for freeloop |
|---|---|---|
| Claude Code 2.1.352 | Built-in `/code-review` (+ `--stack` multi-branch); project MCP servers get a pending/rejected approval queue in `/mcp`; deny/ask rules scoped to *one parameter* of an MCP tool; plan saved to a file, approve can start with cleared context; background job escalation; compaction bug class — every compaction re-saved a full tool-call list → GB transcripts on long sessions; interrupt-after-start no longer reported as "rejected" | Canned-prompt machinery exists — **verified: `/review` already ships** (2026-12-04: session-diff review, one-shot plan turn, carried over ACP); the remaining CC delta is only `--stack`/base-branch review — optional extension. MCP approval queue: covered — project `[mcp.*]` only applies in trusted dirs (`/trust`). Per-parameter MCP permissions: fine-grained-perms non-goal. Plan-approve→compact: interesting UX pairing, defer until requested. Compaction growth: audit-class, see Tier B. Interrupt-vs-reject: verified equivalent (`[interrupted — no result recorded]` stubs) |
| codex rust-v0.179.0 | Retrying a sandboxed command *without* sandbox requires a separate approval; read-only sandbox survives symlinked dirs; MCP tools restored on later turns after startup failure; HTTP connections reused across model requests; bundled ripgrep | Approval-escalation-requires-fresh-prompt is a *principle* for any future "retry unsandboxed" flow — record, no feature. Symlink class: covered by `validate_read_path` root filtering + seatbelt/bwrap real enforcement. MCP restart: verified equivalent (`dead_server_drops_and_respawns`). HTTP reuse: verified equivalent (`reqwest::Client` is a held field, `provider.rs:67`) |
| pi v1.9.0–v1.10.0 | **System prompt names the model it is sent to** (evidence: without it, Qwen4 35B A3B skipped reasoning on ~half of turns); `pi.appendUsage()` attributes sub-agent usage to session stats; MCP 2026-07-28 stateless transport; extension pending-namespace API; 50k-line transcript render 57ms→8ms | **Model-name-in-prompt: adopt** — freeloop's weak-model escalation makes the *effective* model vary per turn, so the label must follow the switch (Tier A). `appendUsage`: spawn_agent usage currently uncounted in session stats — lean candidate, Tier B. Stateless MCP transport: non-goal (round 8). Extension APIs/render perf: n/a (ratatui diffing + truncation already) |
| DeepSeek Harness (dsh) 297k★ | "Everything is a Plugin" over Cordis: model adapter, tool registry, session log, agent loop are all replaceable plugins; profiles = ordered bundle compositions; durable session events vs live extension events; web/desktop/SSH-remote surfaces; `dsh-plugin` topic for ecosystem discoverability; SAFETY.md ships with the repo | Plugin economy is the antithesis of the single-binary charter — freeloop's extension surface stays `add` (skills/commands) + config-declared MCP/LSP. Durable-vs-live event taxonomy already implicit (session JSON vs in-memory `AgentEvent`). `SAFETY.md` pattern: README already documents tool risk. No action |

### Tier A — adopt

- ~~**Model identity in the system prompt, following model switches**~~ — **shipped** (see Done, 2026-12-18).
- ~~**`/review [base]` built-in**~~ — **verified already shipping** (2026-12-04):
  `/review` is a carried built-in — one-shot plan-mode turn inlining the
  session's stored write diffs; README/SPEC/BUILTINS all document it. The only
  unshipped CC delta is reviewing against an explicit `--stack`/base branch
  rather than session diffs — backlog only if requested.

### Tier B — audit, then decide

- ~~**Compaction growth audit**~~ — **shipped** (see Done, 2026-12-18): invariant pinned by test.
- ~~**Sub-agent usage attribution**~~ — **shipped** (see Done, 2026-12-18): child usage folds into the parent; was previously dropped.

### Non-goals reaffirmed

Per-parameter MCP permission rules, project-MCP approval queue, extension
host APIs (pending namespaces), local llama.cpp model routing, subscriptions,
background job table / job escalation, web/desktop/SSH remote surfaces,
plugin/bundle economy.

## Competitive intelligence round 10 (2026-12-20 — post-footprint-pass sweep)

Sources: Claude Code 2.1.353 changelog (official), opencode v2.5.0–v2.6.5
releases, goose v1.62–1.64, crush v1.0.0 (Dec 10 — FSL license, positioning
only), codex 0.180.0-alpha (alpha, skipped), aider v0.86 (model churn).
pi 1.10.0 remains latest (covered round 9).

| Project | Current signal | Fit for freeloop |
|---|---|---|
| Claude Code 2.1.353 | Code Review "stop looking for errors your compiler or type checker would catch… focus on bugs that show up when the code runs"; `ctrl+x d` deny-and-continue; auto mode injects block rules into the prompt; queued-message-restarts-stopped-work bug fixed; compaction/idle-compaction transcript bugs (GB class, round 9) | **Review prompt focus: adopt** (Tier A — one-line change to `REVIEW_PROMPT`). Queued-after-interrupt: **verified already correct** (`events.rs` drains queued lines back into the editor on `Interrupted` — pi parity, anticipated the class). Compaction growth: invariant pinned round 9. Deny-rules-in-prompt: low value (freeloop allowlists are usually empty) — pattern note only |
| opencode v2.5–v2.6.5 | Desktop tab strip / Home / sessions sidebar churn; v2.5.0 shares one connection for stateless-transport remote MCP servers; v2.4.4 custom model responses in HTTP hooks | Desktop/plugin economy — non-goals reaffirmed. Stateless MCP connection sharing: non-goal (round 8 standing) |
| goose v1.62–1.64 | v1.63 "deliver subdirectory hints in tool results to preserve the prompt cache"; v1.64 passes tool result+error to PostToolUse hooks; v1.62 verified elicitation requesters | Cache-preserving tool-result context: pattern worth remembering (context rides in tool results, not prompts) but no freeloop action — no prompt-cache engineering against GLM/Kimi/MiniMax yet. Hooks: not in charter |
| crush v1.0.0 | FSL source-available license, 1.0 milestone | License/positioning data point only |
| aider v0.86.0 | Model alias churn | Nothing |

### Tier A — adopt

- **`/review` runtime-bug focus** — **shipped same session** (2026-12-20):
  `REVIEW_PROMPT` now steers to "bugs that show up when the code runs —
  correctness, security, state and error handling" and explicitly skips
  compiler/type-checker/linter-visible issues (freeloop already runs clippy
  in the loop; review output shouldn't duplicate it). CC 2.1.353 parity.

### Tier B — audited, no action

- Queued-input-after-interrupt (CC bug class): verified freeloop drains the
  queue into the composer on interrupt — the exact CC fix, already shipped.

## Competitive intelligence round 11 (2026-12-20 — pi compaction deep-read: very long conversations / multiple tasks)

Source: pi 1.10.0 docs — compaction.md (read in full), sessions.md.
Question: how does pi keep one session useful across many sequential
tasks, and what does freeloop lack for the same scenario?

pi's mechanisms (doc-verified):
1. **Compaction is a view, not a deletion** — a `CompactionEntry`
   (summary, `firstKeptEntryId`, `tokensBefore`) is appended to the
   append-only session tree; raw entries are never removed; wire context
   = summary + entries from the kept boundary. freeloop's stored
   compaction permanently drops (only /rewind TurnBranches keep tails).
2. **LLM-generated structured summary** — Goal / Constraints &
   Preferences / Progress (Done·In Progress·Blocked) / Key Decisions /
   Next Steps / Critical Context + cumulative `<read-files>` /
   `<modified-files>` lists carried across compactions. This is what
   lets task N+1 know what tasks 1..N did and touched.
3. **Chained summaries** — previous summary passed into the next summary
   request; a single over-budget user-message span gets two summaries
   merged (split-span). Cuts only at user-message boundaries; tool
   results truncated to 2000 chars in the serialization; thinking
   omitted.
4. **Window-derived thresholds** — trigger at context > window − 16k
   reserve, keep 20k recent, per-model overrides (1M model compacts at
   ~600k).
5. **Overflow recovery** — provider context-overflow error or early
   `stopReason: length` → one compact-and-retry attempt.
6. Branch summarization on /tree switch; summary-request usage recorded
   into session totals; cache-writes disabled for one-off summary calls.

freeloop deltas: wire 12 turns / 48k est and stored 32k stub / 64k drop
are **fixed constants** though `model_context_window` is known and
shown in the header — on kimi-k2-0905 (262k) the model never sees more
than ~18% of its window; compaction is mechanical only (stubs tell the
model *that* data existed, not *what it concluded*); no overflow
recover-then-retry.

| freeloop gap | tier |
|---|---|
| No semantic memory across compactions — dropped turns carry no digest | A |
| Fixed budgets ignore the known window | A |
| No overflow compact-and-retry — long conversation dies on first window error | B |
| `/compact` takes no focus instructions | C |
| No branch summary on /rewind (TurnBranch already preserves tails) | skip (lean) |

### Tier A design — rolling task summary + window-derived budgets

1. **Rolling summary** — `SessionFile.summary` (`#[serde(default)]`),
   regenerated when the hard-cap path is about to drop turns:
   serialize dropped spans (tool results already ≤ TOOL_API_MAX,
   thinking never persisted), pass the previous summary, append
   `changed_files` (already tracked in `record_tool_outcome` and
   rebuilt on restore — pi's cumulative modified-files list for free),
   prompt pi's section format. Inject **wire-only** after the system
   prompt (the `stamp_model_label` convention — api_history stays
   stable, /rewind unaffected). Stage 1 = mechanical zero-LLM digest
   (one line per dropped user ask + files touched); stage 2 = LLM
   summary, failing open to stage 1.
2. **Window-derived budgets** — when `config::model_context_window` is
   Some: auto-compact ≈ window − 16k, hard cap ≈ window − 20k, wire
   budget ≈ window − 16k with `MAX_RESENT_TURNS` demoted to a backstop
   (e.g. 200). Current constants remain the fallback for unknown
   models. /context shows derived vs fallback.
3. **Invariants to extend** — `repeated_auto_compact_never_grows_history`
   also pins: summary regen replaces (never stacks), wire summary
   injection never mutates api_history.

### Tier B design — overflow recovery

On a context-overflow error class or terminal `stop_reason: length`
without tool calls → `auto_compact_context` once + retry the request via
the `fetch_model_message` fallback-retry machinery (already re-stamps
the model label; `close_orphaned_tool_calls` already runs per request).
One attempt, then surface the error.

### Tier C — `/compact <instructions>` focus arg (with stage-2 summaries)

Not adopted (lean charter): session-tree entries (parentId/checkpoint
economy), extension compaction hooks, share/bug-report surface,
per-model override validation machinery, branch summarization.

Cost note: one summary request per compaction event (rare — only when
spans actually drop); summary prompts are one-off so no prompt-cache
engineering applies (goose round-10 note).

## Scorecard (2026-12-07, rev 10 — loop + CLI audit)

| Dimension | Score | Evidence |
|---|---:|---|
| Correctness & coverage | 5 | 645 tests green; new non-UTF-8 inline-path regression covers global and import path flags |
| Agent reliability | 5 | ACP v1/v2 and approval lifecycle remain wire-tested |
| UX (TUI) | 5 | No new UX regression; write approval previews and persistent policy are intact |
| Maintainability | 5 | CLI parser audit found and fixed lossy inline `PathBuf` conversion; no dependency added |
| Docs alignment | 5 | TODO/MEMORY record the regression, fix, and current competitive findings |
| Footprint | 5 | 12 direct dependencies; release binary is 5,288,656 B |
| Token efficiency | 5 | No change |

**Audit finding fixed:** the in-tree CLI parser used a lossy text view to
rebuild inline path values. It now extracts the value from the original
`OsString`/platform units. Backlog remains clear; no speculative feature added.

## Scorecard (2026-12-18, rev 11 — post-rebrand audit round)

| Dimension | Score | Evidence |
|---|---:|---|
| Correctness & coverage | 5 | 595 lib + 64 integration tests green; bounded-read regressions ×3; compaction-growth invariant pinned |
| Agent reliability | 5 | Model label follows every switch path (wire-tested); sub-agent usage now reaches parent stats |
| UX (TUI) | 5 | Unchanged; git-branch label degrades gracefully on hostile repo files |
| Maintainability | 5 | clippy zero; largest module unchanged (`tui/slash` 1382); no new deps |
| Docs alignment | 5 | Full docs audit this session — every checkable claim verified vs source; docs_sync green |
| Footprint | 5 | 12 direct deps; release 5,305,280 B (~5.3 MB) |
| Token efficiency | 5 | Wire window/compaction invariants test-pinned; model label costs ~10 tokens/request |

**Audit findings fixed (step 6):** three unbounded reads of workdir-controlled
files (project config overlay, todos.json, `.git`/HEAD label) — same
bounded-reads class, agent-own-state-in-workdir refinement recorded in
MEMORY.md. **Weakest next:** none at 5; backlog clear — next cycle is
research (step 8) or user-directed work.

## Scorecard (2026-12-20, rev 12 — dependency/footprint/speed pass)

| Dimension | Score | Evidence |
|---|---:|---|
| Correctness & coverage | 5 | 613 lib + integration tests green (full + minimal feature sets); live TLS handshake test (ignored-in-CI) green |
| Agent reliability | 5 | TLS provider swap pinned by live HTTPS round-trip + full mock-server suites unchanged |
| UX (TUI) | 5 | Unchanged; startup ~55 ms warm |
| Maintainability | 5 | clippy zero across default / acp-v2 / no-default `--all-targets`; runtime helper deduplicates 3 construction sites |
| Docs alignment | 5 | README/ARCHITECTURE sizes re-measured; MEMORY records the provider-swap trap + profile measurements |
| Footprint | 5 | 13 direct deps; release 4,848,336 B (~4.8 MB, was 5,305,552); −14 lockfile crates; no C toolchain |
| Token efficiency | 5 | Unchanged |

**Audit findings fixed (step 6):** none — this was a footprint/build pass.
**Weakest next:** ACP is ~1.9 MB of the binary (agent-client-protocol-schema
subtree); an in-tree minimal ACP implementation is the one remaining big cut —
deliberately deferred (large rewrite vs. frozen-charter value; revisit only if
footprint pressure returns).

## Scorecard (2026-12-20, rev 13 — long-conversation compaction pass)

| Dimension | Score | Evidence |
|---|---:|---|
| Correctness & coverage | 5 | 633 lib (19 verify::) + all integration suites green incl. 3 new captured-request e2e; invariant #11 proptest |
| Agent reliability | 5 | Overflow recover-and-retry e2e; digest survives /rewind, /resume, session save; orphan-repair unchanged |
| UX (TUI) | 5 | Digest + summary notes surfaced as `[sys]` rows; `/context` shows digest + derived-vs-fallback budgets |
| Maintainability | 5 | clippy zero across default / acp-v2 / no-default `--all-targets`; digest lives in `context/compact.rs`, summary request shared by both callers |
| Docs alignment | 5 | docs/context.md rewritten (budget table, digest, recovery); SPEC/README/ARCHITECTURE/config.example synced; docs_sync pins the five new consts |
| Footprint | 5 | 12 direct deps (unchanged); release 4,865,072 B (+17 KB for round-11 scope) |
| Token efficiency | 5 | Wire budget now window-derived (246k on kimi vs 48k fixed) while per-request spend stays bounded by the same window math; digest capped ~2k tokens |

**Audit findings fixed (step 6):** SummaryReady event arm untested → tested; recover_overflow drop path untested → unit-tested; digest injection unpinned → verify #11.
**Weakest next (llvm-cov re-sweep run):** none — round-11 paths measure above the codebase average (compact.rs 98.7%, wire.rs 96.8%, context/mod.rs 92.4%, total 81.21%); provider.rs's 27.5% is the standing structural exception (HTTP transport covered by integration suites + fixtures, incl. the new `is_context_overflow` unit). No uncovered fallback arm found in the new code.

## Competitive intelligence round 12 (2026-12-20 — redaction corruption class + release sweep)

Sources: GitHub release API + release notes for pi 1.10.0 (unchanged since
round 11), Claude Code 2.1.353 (unchanged since round 10), opencode v2.6.6
(2026-12-20), goose v1.64.0, codex rust-v0.179.0, crush v1.1.0, aider v0.86.2.

| Project | Signal | Fit |
|---|---|---|
| crush v1.1.0 | **Tagged secret placeholders with write-back** — the model reading a secrets file sees `[REDACTED:hash]`; when it writes/edits that file, real values are restored on disk without the model ever seeing them | **Adopted this session** (Tier A): freeloop's flat `[REDACTED]` placeholder would be written literally back by `write_file`/`multi_edit` full-content paths — silent corruption of the user's secrets (dangerous especially with writes-always-approved). Tagged placeholders are deterministic per value (FNV-1a, stable forever) and resolved **file-scoped** (against the target file's disk content only) — no registry, no persistence, false positives effectively impossible (an exact tag must match a real secret in that file) |
| opencode v2.6.6 | GUI plugins on Web/remote, sidebar grouping, Media infinite scroll | Non-goals reaffirmed (desktop/plugin economy) |
| goose v1.64 | PostToolUse hooks (round-10 known), models.dev catalog consolidation; DeepSeek fix: **send thinking=disabled explicitly rather than omitting** — some providers misbehave on omission | Pattern note only: freeloop's `thinking` knob is opt-in omitted-when-None; GLM/Kimi/MiniMax are unaffected today. Revisit if a provider ever needs the explicit-off flag |
| codex 0.179.0 | TUI polish (sidebar, vim select motions, grouped transcript expand); sandbox fixes: separate approval for un-sandboxed retry; symlink read-only preservation; "reuse HTTP connections across model requests" | freeloop already: reuse via per-client reqwest::Client ✓; symlinks — `validate_work_path` canonicalizes ✓; un-sandboxed-retry approval — sandbox denial is terminal by design (MEMORY: kill contract), no action |
| Claude Code / pi / aider | No new releases beyond covered versions | — |

### Tier A — shipped this session (2026-12-20)

### Coverage pass 6 (2026-12-20 — attached to round 12)

- Targeted sweep after the redaction batch: **`tools/grep.rs` 66.6% → 92.6%**
  — the no-ripgrep fallback (`scan_file`, `display_root`, max-match truncation,
  binary NUL skip, extra-root scoping) was unreachable through `grep` on
  machines with `rg` installed; extracted `grep_fallback` (pure seam) and
  tested it directly. Real finding: the fallback's outside-root error wording
  is `path escapes workdir` — the test pins it.
- **`acp/builtins.rs` 47.8% → 64.4%** — the round-11 compact-focus arm and the
  `clear`/`memory` arms had no unit tests; `compact_arms_cover_stub_focus_and_empty_digest`
  + `clear_and_memory_arms_run_agent_side` added (memory add goes project-scoped —
  no real-home writes in tests).
- **TUI immediate-generation path tested** (`compact_focus_generates_in_background_with_event_plumbing`):
  with a real runtime + event channel wired into `App`, `/compact <focus>`
  spawns the summary task (`/model`-fetch pattern), does NOT queue, and the
  spawned task posts `SummaryReady` through the actual channel (dead-endpoint
  client → fast Err) — both fulfillment paths of the focused summary are now
  covered end-to-end.
- Remaining sub-70% modules are integration-covered by design (`acp/*` e2e,
  `exec.rs` spawned-binary e2e, `opencode/*` import e2e) or OS boundaries
  (`clipboard`, `provider.rs` transport).
- 646 lib tests (+6), coverage 81.89% total.


**Tagged redaction write-back** (crush parity, file-scoped):

- `tools/redact.rs` — placeholders now carry a deterministic 8-hex tag of the
  original value (`[REDACTED:1a2b3c4d]`); spans env-value > bearer > token
  prefixes > private-key-line (cleaner precedence than the old
  tokens-then-env double-replace). `untag_secrets(disk, incoming)` +
  `restore_tags(disk, content)` restore real values without a registry.
- `write_file` resolves placeholders in the outgoing content against the
  file's current contents before writing (note in the result summary);
  `patch_file` (and therefore `multi_edit`) resolves old/new strings before
  matching — patches built from a redacted read now apply instead of
  failing on tag≠disk. The pre-execution preview runs the identical
  restoration (`preview.rs`), so the approved diff is byte-identical to disk.
- Unresolvable tags stay literal (writing docs about redaction still works);
  no substitutions → zero behavior change.
- Tests: 8 redact units (tag determinism, env/bearer/private-key shapes,
  round-trip, unresolvable-tag stay-literal) + 2 fs round-trips
  (write_file restores values on disk; patch_file applies an edit built from
  a redacted read) + **preview==execution parity test** (the approval diff is
  the resolved content — the audit round's only remaining gap). Verify asserts
  updated to the tagged shape (#5 proptest, marker-length proof covers `+tag`).

## Scorecard (2026-12-20, rev 14 — round 12 + coverage pass 6)

| Dimension | Score | Evidence |
|---|---:|---|
| Correctness & coverage | 5 | 712 tests green; grep.rs 67→93%, builtins 48→64%; preview==execution parity pinned for the redaction path |
| Agent reliability | 5 | Redaction write-back round-trips e2e; patches from redacted reads now apply |
| UX (TUI) | 5 | Redaction tags visible in read output; write results note restored placeholders |
| Maintainability | 5 | One span-matcher (`secret_spans`) feeds redact + untag; `grep_fallback` seam; clippy zero on all feature configs |
| Docs alignment | 5 | SPEC redaction bullet + docs/verify #5 describe the tagged scheme; MEMORY harvested |
| Footprint | 5 | 12 direct deps unchanged; release 4,865,104 B |
| Token efficiency | 5 | Unchanged from rev 13 (window-derived budgets; digest capped ~2k tokens) |

**Audit findings fixed:** none beyond the pass itself — the two uncovered-logic pockets (grep fallback, ACP built-in arms) were the batch's own gaps.
**Weakest next:** none — remaining sub-70% modules are integration-covered by design or OS boundaries. The loop is converged; next cycle starts from fresh competitive intel or a new user goal.

## Round 13 — auto-continue on step-cap stops (2026-12-20, user-reported)

- **The report**: "auto continue the conversation if something stop in
  between … typically happen when show [err] stopped after tool steps" — a
  turn exhausting the tool-step cap (16) mid-task died with an error row even
  though the model was making progress; long multi-task sessions (the exact
  scenario rounds 11–12 improved) stop dead.
- **Fix**: `run_user_turn_shared_inner` restructured — the step loop is
  `run_turn_steps` returning `StepOutcome::{Done, StepCap}`; on StepCap the
  turn is closed (`finish_user_turn_api`), a `[sys]` note announces
  `auto-continue n/3 — step cap hit; continuing the task`, and a canned
  continuation user turn (`(auto-continue n/3) You hit the tool-step limit …
  Continue exactly where you stopped.`) re-enters the loop. Bounded at
  **3 continuations**; Esc still cancels immediately (the inner loop
  re-checks cancel each step); steering/summary jobs flow into continuation
  turns for free.
- **Config**: `auto_continue = true` default (global file only — resilience
  defaults are not project-toggleable, same reasoning as
  `[context].auto_summary` global-only). Off ⇒ the old hard stop verbatim.
- Tests: `tests/auto_continue.rs` — 3 e2e on a live mock (auto-continue
  finishes the task and the recorded request carries the continuation turn;
  hard stop when disabled verbatim; continuation budget exhausts to the hard
  stop after `auto-continue 3/3`). 716 tests green; AGENTS.md test tree,
  SPEC/README/config.example updated.

## Round 14 — shell stream visualization (2026-12-20, user request)

- **"Appropriate visualization for the stdout section"**: `run_command` results
  (`exit=N` / `--- stdout ---` / `--- stderr ---`) rendered as one flat block
  — success/failure and the two streams were indistinguishable at a glance.
- **Fix**: `render_shell_streams` (`highlight/mod.rs`) — a display-only state
  machine over the result body: `exit=0` in the palette's `diff_add`
  (success green) vs `theme::error()` for non-zero; `--- stdout ---` as a
  muted-italic section label; stderr lines in the error color (the classic
  two-terminal distinction); truncation notes muted. Literal text preserved
  (copy fidelity) and the model-facing tool result untouched — the detector
  (`is_shell_stream_body`) requires the exact `exit=N` head, so other tools'
  output quoting the marker mid-text never restyles. Wired at
  `render_result_body` (transcript.rs) before the read_file/highlight branch.
- Tests: 5 highlight units (detection, exit badge colors, stderr tint,
  muted truncation notes, non-shell passthrough) + transcript-level test
  (non-zero exit error-colored, stderr tinted, literal labels preserved).
  722 tests green; clippy zero.

## Round 15 — `[err]` in tool calls: root-cause investigation (2026-12-20, user report)

- **Data**: read the real `~/.config/freeloop/errors.log` (651 entries) — three
  classes found, two of them ours:
  1. **448× `read_file: error: path not found: x`** + dozens of slash/heal
     entries — **integration tests leaked into the real log**: `#[cfg(test)]`
     self-init only compiles for lib tests, so `tests/*.rs` binaries logged
     tool errors to the developer's real `~/.config/freeloop/errors.log`.
     Fix: `error_log::install_test_path` (doc-hidden pub) + support-harness
     isolation called from every mock helper; regression test
     `tool_errors_route_to_the_test_root_not_the_real_log` (real log bytes
     unchanged across a logging turn; test root receives the write).
  2. **`run_command: exit=1` bodies logged as errors** — a non-zero exit is a
     RESULT the model acts on (a failing `cargo test` is the task), not a
     runtime failure. `tool_outcome_failed` → `loggable_tool_failure`:
     only `error:`-prefixed results (timeouts, deny, path escapes) log.
  3. **42× `ask_user needs an interactive TUI or ACP elicitation support`** —
     the model called `ask_user` in headless/exec runs, got the bare error,
     and kept calling. Message is now actionable: *"ask_user is unavailable
     in this run (no interactive surface to answer in). Do not call ask_user
     again — decide with your best judgment and continue the task."*
- The 25× `Stopped after 16 tool steps` entries are already fixed (round 13).
- Tests: e2e pin for the log routing + ask_user/acp_e2e assertions updated to
  the actionable wording. 723 tests green; clippy zero.

## Round 16 — vanished chat input on short terminals (2026-12-20, user report)

- **"The new version not show the chat input box some time"** — reproduced at
  TestBackend level: the vertical layout allocated
  `Length(header) + Min(3) transcript + Length(5) input + Length(1) status`,
  and the constraint solver satisfied the transcript's Min **before** the
  fixed-length input — on terminals ≤ ~10 rows the input block got **zero
  rows** and vanished (most visible while busy, where the queued-title
  assert first caught it).
- **Fix**: the transcript is the flexible filler — `Constraint::Min(0)`.
  The composer always gets its rows; at tiny heights the transcript
  legitimately gets zero inner rows (scrollable, not interactive).
- Regression: `input_box_survives_short_terminals_in_every_state` — busy with
  a queued steer (input title + live `1 queued · Enter steers` count) and
  Ready with the composer placeholder at h=8/10/12.
- 725 tests green; clippy zero.

## Round 17 — auto-approval (2026-12-20, user report "alot of approval comes up")

- **The approval surface**: shell `y/n` batches (`[shell].require_approval` /
  restrictive allowlist) and write batches (every `write_file`/`patch_file`/
  `multi_edit`) prompt interactively. Writes have an in-session "Always"
  memory (`writes_always_approved`), shell has `require_approval=false` as
  default — the prompts the user sees are mostly writes.
- **Fix**: `auto_approve` (global config, default off) + TUI `/yolo`
  session toggle. Answers would-be prompts automatically: shell batches →
  yes, write batches → Always. **Guardrails preserved**: `[[policy]]` deny
  rules win first-match (no prompt, no memory), shell deny lists still
  block, headless/exec stays fail-closed (exec keeps `--approve-shell`).
- Resolver short-circuits: `resolve_shell_approvals(..., auto)` /
  `resolve_write_approvals(..., auto)` answer without touching the event
  channel (asserted by unit tests — no CommandApproval/WriteApproval event
  may reach the UI under auto-approve) and only when an interactive consumer
  exists.
- `/yolo` flips it per session with a loud `[sys]` note (ON/OFF).
- Tests: 4 resolver units (auto yes/auto headless/write auto Always/write
  headless) + config wiring + `/yolo` toggle e2e. 730 tests green.

## Round 18 — user-journey audit (user-journey-alignment pass, 2026-12-20)

**Journeys walked** (isolated-HOME runs of the real binary, not grep):
1. Install → first run · 2. First task → approvals · 3. Interrupt/crash →
resume · 4. Unconfigured diagnostics.

| # | Journey gap | Severity | Fix |
|---|---|---|---|
| J1 | `freeloop migrate` on a fresh machine dead-ends: the launch error says "run freeloop migrate", migrate answers the same error. Interactive (TTY) bootstrap added: provider → model (default offered) → env-key check → writes config.toml (never writes keys); non-TTY prints exact manual steps (env vars per provider, config example, CLI one-liner). `--from <tool>` keeps the specific error | **High** | `migrate::bootstrap_fresh_machine` + `manual_setup_steps` |
| J2 | `doctor --check` unconfigured printed a bare `Error:` — doctor is the diagnostic, it must diagnose | Medium | load-failure path prints the setup steps before the reason (stdout), exit code still signals not-configured |
| J3 | Interrupt did not persist the session (Done/Failed/exit did) — Esc on a long auto-continued turn then quit/crash lost the whole turn on /resume | **High** | `AgentEvent::Interrupted` arm saves the session (parity with Done/Failed) |
| ✓ | Trust gate, [err] actionable wording, stream colors, queued-count affordance, /help discoverability, quit-while-busy protection | — | already shipped (rounds 12–15) |

**Tests**: `migrate_fresh_machine_prints_setup_steps_instead_of_dead_end`,
`doctor_check_unconfigured_prints_setup_steps` (both isolated-HOME spawned
binary), `interrupted_persists_the_session_for_resume`. 734 tests green.

## Competitive intelligence round 13 (2026-12-23 — alexlayton/harness + DeepSeek Harness (dsh) deep-read)

User-directed: "learn from other agent harness, include harness, dsh".
Sources read in full: **alexlayton/harness** README + ARCHITECTURE.md +
AGENTS.md + docs/configuration.md (Rust single-binary TUI/headless/ACP
agent — the closest cousin species), **deepseek-ai/deepseek-harness**
README + docs/architecture.md (the Cordis "everything is a plugin" harness,
~299k★), plus its terminal-client ecosystem (dsh-code, dscode, codsh) for
UX-level signals. Every "already covered" claim was grepped against source
before writing it (round-9 lesson; receipts in MEMORY).

| Project | Signal | Fit for freeloop |
|---|---|---|
| alexlayton/harness v0.14.x | 10-crate workspace; **no permission system at all** ("THE ILLUSION OF CHOICE" — tools run unconfirmed; `read` outside workspace allowed because "the shell was never a sandbox and rejecting the read only pushed the model to `cat` the same file"); headless **stdout purity** (answer on stdout, chatter on stderr behind `-v`); bash 120s / 2000-line / 50 KiB caps; Linux **cgroup-v2 private scope** so `setsid` descendants cannot survive cleanup; fff-search shared watched index with **per-file match caps + `offset` paging**; RTK external token-optimizer (opt-in, silent fallback); codemode (one Monty Python snippet calls tools as functions — MCP schemas stay out of every request); append-only JSONL sessions with sidecar lock + **lifetime lease** (two live agents cannot own one conversation); **empty response gets a bounded recovery request**; subagent per-child model (`[<provider>:]<model>` resolved in code, ambiguous fails with candidates); `harness worktree BRANCH` launch mode | **Grep paging: adopted this session** (Tier A, the one shipped item — see Done). Stdout purity: verified `exec` already conforms. cgroup scope, session lease, empty-response recovery, per-child model, worktree mode: backlog Tier B. The no-permission stance is recorded as the deliberate opposite of freeloop's approval+policy+sandbox bet (both honest; `/yolo` is our opt-out lane) |
| DeepSeek Harness (dsh) | Cordis plugin tree — model adapter, tool registry, session log, and the agent loop itself are replaceable; profiles = ordered bundle layers; **session log is the source of model context ("Model-visible means logged. Every model request must be reconstructable from the log")**; versioned session generations with adjacent vN→vN+1 migrations, never rewritten; waterfall interception events (`agent/pre-step`, `tools/pre-execute`); capability seams (definition/provider/consumer — "one provider swap moves Bash, PTY, LSP to a remote sandbox"); turn "opens before its first input is claimed and closes once nothing is owed"; failed steps record missing tool results | Plugin economy = standing non-goal (round 9; single-binary charter). Durable-vs-live event taxonomy already implicit (session JSON vs `AgentEvent`). Failed-step recording = `close_orphaned_tool_calls` ✓ shipped. **"Model-visible means logged" is a pin-worthy invariant** — Tier B: reload a saved session, rebuild request N, assert byte-identical to the captured wire request |
| dsh-code / dscode (dsh terminal clients) | **`/btw` side question** — read-only child session answers in a panel, never enters the main conversation; independent reviewer decides approvals from natural-language instruction; auto post-change review (diff to a separate read-only model before ending the turn); per-child effort; agent-to-agent session mailbox (list/read/send, queue/steer/defer); background host (TUI + runtime as separate processes; work survives closing a terminal) | **`/btw` via `spawn_agent` — Tier A candidate, next session**: every ingredient ships (read-only children stay in the real workdir, the `/model`-fetch background pattern, `[sys]` rendering); a command wrapper that answers a side question without polluting parent history. Auto-review/mailbox/background-host: token cost or architecture scale — non-goals |
| (context: microsoft FreeHand, harn, orca-harness) | Model-owned context + a meter after every turn (ctx, tokens + cached share, cost, elapsed); 100-parallel tool-call fan-out; "the loop is sacred, everything around it is extensible" | Turn meter: `/context` + header gauge cover it. Parallel tool calls: freeloop executes a step's calls sequentially — a read-only concurrency class is real machinery (harness: "schedules tool calls by their declared concurrency class"); Tier C |

### Tier A — shipped this session

- ~~**grep `offset` paging + per-file page cap (10)**~~ — **shipped**
  (see Done): one dense file can no longer hide the rest of a page, and
  every truncated page names the exact cursor to resume at.

### Tier B — backlog (lean, real gaps, not yet scheduled)

- ~~**`/btw <question>`**~~ — **shipped** (see Done, 2026-12-23): read-only
  `spawn_agent`-style child answers a side question; result lands as `[sys]`
  rows; parent history untouched.
- ~~**Empty-response bounded recovery**~~ — **shipped** (see Done, 2026-12-23):
  one nudge-and-retry on an empty reply; second empty ends the turn as before.
- **Session lifetime lease** — two freeloop TUIs in one workdir silently
  interleave last-writer-wins saves (harness: sidecar lease prevents two
  live agents diverging in-memory histories). Cheap guard: lockfile in the
  session dir, warn on second instance.
- ~~**"Model-visible means logged" invariant pin**~~ — **shipped** (see
  Done, 2026-12-30): restored session rebuilds a byte-identical wire
  request; test-pinned in `session::tests`.
- **spawn_agent per-child model** — children inherit the model layer only
  (`approval.rs:251`); harness resolves `[<provider>:]<model>` in code
  (family → newest id, ambiguous fails with candidates before any request).
- **Linux cgroup-v2 scope for `run_command`** — the one documented hole in
  the kill contract: a `setsid` descendant survives process-group kill;
  harness's private writable cgroup scope + `cgroup.kill` reaches them.

### Tier C — noted, likely never (charter)

- RTK-style external command rewriter (opt-in, silent fallback — token
  optimization as an optional external binary the user installs).
- OSC 11 background-color → auto light/dark theme pick.
- Session auto-title generation.
- Main-session worktree launch mode — codebox sandbox + `/cd` cover the
  child-isolation and scope cases.
- Concurrency-class tool scheduling (parallel read-only calls in a step).
- Monty-style in-process Python (`calculate` covers arithmetic). `outline`
  tool — LSP `document_symbols` already ships.

### Non-goals reaffirmed

Cordis/plugin economy, web/desktop/SSH surfaces, background host + session
bridge + agent-to-agent mailbox, subscription OAuth providers, self-update
command (crates.io is the distributor), Python embedding, codemode/PTC
(multi-tool composition needs an interpreter — `multi_edit` is the write
batch case), permission auto-review by a model.

## Scorecard (2026-12-23, rev 15 — intel round 13)

| Dimension | Score | Evidence |
|---|---:|---|
| Correctness & coverage | 5 | 730 lib tests green + every integration suite green; grep paging pinned (cursor algebra, dense-file cap, last-page no-hint, offset-beyond-end). Push round completed the in-flight bare-fence batch (infer_lang toml-before-json + C-before-bash ordering, stale prompt test) and killed the nested-rules test flake (shared temp-dir fixture — one dir per test) |
| Agent reliability | 5 | Grep truncation is now actionable (named cursor) instead of a dead end; both engines share one contract |
| UX (TUI) | 5 | Unchanged |
| Maintainability | 5 | One page contract (`page_window`/`page_tail`) shared by both engines; clippy zero across `--all-targets` (the two rust-1.96 drift warnings — text_width collapsible-if, nested_rules MutexGuard-across-await — fixed this round) |
| Docs alignment | 5 | SPEC grep row + schema description + MEMORY/TODO updated same session; docs_sync green |
| Footprint | 5 | No new deps; release size unchanged |
| Token efficiency | 5 | Per-file cap bounds dense-file flood per page; offset paging avoids re-fetching page 1 |

**Weakest next:** none at 5 — Tier B backlog above is the queue for the
next user-directed or loop cycle.

## Scorecard (2026-12-23, rev 16 — loop cycle: /btw shipped from round-13 Tier B)

| Dimension | Score | Evidence |
|---|---:|---|
| Correctness & coverage | 5 | 736 lib tests green (6 new: parent-history-untouched incl. the `len()==1` seed gotcha, write-denied-with-nothing-on-disk, usage fold w/o touching `last_*`, bare/no-runtime/event-plumbing slash paths); every integration suite green |
| Agent reliability | 5 | Side question is read-only by construction (gate-enforced, test-pinned with a real write attempt + disk assert); composes with a busy main turn (no parent locks in the runner) |
| UX (TUI) | 5 | Answer lands as one `[sys]` block; dispatch note is the only transcript row; failed children say `btw failed:` — no dead ends |
| Maintainability | 5 | Runner is a pure seam (`side_question_child` + `run_side_question`); TUI side is a 25-line spawn; no deps added; clippy zero `--all-targets` |
| Docs alignment | 5 | SPEC slash row + TUI-only list, ARCHITECTURE slash list, README, docs_sync SLASH const, AGENTS.md tree — all synced; docs_sync green |
| Footprint | 5 | 12 direct deps unchanged; release 4,915,200 B (+~16 KB for the subsystem) |
| Token efficiency | 5 | Side question spends only its own child turn; usage folds into session totals so `/status`/turn lines stay honest; main context never grows |

**Audit findings fixed (step 6):** the events.rs shared-dir landmine recorded
(new tests get unique tags); no drift found in the docs sweep.
**Weakest next:** none at 5 — remaining Tier B queue: empty-response bounded
recovery, session lifetime lease, "model-visible means logged" invariant pin,
spawn_agent per-child model, Linux cgroup-v2 kill scope.

## Scorecard (2026-12-23, rev 17 — loop cycle: empty-reply recovery + API-twin reconciliation)

| Dimension | Score | Evidence |
|---|---:|---|
| Correctness & coverage | 5 | 738 lib tests green (2 new: nudge on captured request 2 + api shape; second-empty bound with request-count assert); all integration suites green |
| Agent reliability | 5 | An empty reply is now one bounded recovery instead of a dead turn; the `Some("")` display hole closed (one emptiness definition in recovery + display) |
| UX (TUI) | 5 | Recovery is visible as a single `[sys]` note; the nudge never renders as a fake user turn; second-empty behavior unchanged |
| Maintainability | 5 | The recovery is a `continue` inside the existing step loop — cancel checks and budget inherited, no new mechanism; clippy zero `--all-targets` |
| Docs alignment | 5 | SPEC loop/empty-recovery row, README long-tasks line, round-13 Tier B struck through; docs_sync green |
| Footprint | 5 | No deps added; release size unchanged from rev 16 (+0 — turn-loop-only change) |
| Token efficiency | 5 | The recovery costs exactly one extra request, bounded once per turn; usage flows through `after_model_response` as any step |

**Audit findings fixed (step 6):** API-twin reconciliation completed
(`github.com:443` recovered → fetch → rebase auto-skipped `2782a1a` →
fast-forward push; MEMORY record updated to a resolved incident).
**Weakest next:** none at 5 — Tier B queue: session lifetime lease,
"model-visible means logged" invariant pin, spawn_agent per-child model,
Linux cgroup-v2 kill scope.
