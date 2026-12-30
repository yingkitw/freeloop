# MEMORY.md

Institutional knowledge for freeloop. Agents should **consult this file before starting work** and **append harvest notes after completing features** (see `AGENTS.md`).

## Empty-reply bounded recovery (2026-12-23)

- **`unwrap_or` is not an emptiness check.** `finish_text_turn` displayed `(empty response)` via `text_content().as_deref().unwrap_or("(empty response)")` — which fires only on `None`. `content: Some("")` (a model that literally replies empty — the case that motivated the feature) sailed through and rendered as an empty string. When two code paths must agree on "what counts as empty", extract one predicate (`None` **or** trim-empty) and use it in both — here the recovery branch and the display fallback.
- **The nudge shape mirrors auto-continue's wire contract, not its UX**: record the empty assistant message + a canned user message into `api_history` (role alternation holds for the re-ask), but keep the nudge **wire-only** — no ui row. Redundancy principle: the `[sys]` note ("model returned an empty reply — one recovery request sent") is the transcript's single fact-owner; a fake user turn would be a second, noisier owner.
- **`continue` in the step loop is the whole cancel/step-budget story**: the loop top already checks the cancel token per iteration and the `for _step in 0..MAX_TOOL_STEPS` index is the budget — a recovery that just `continue`s inherits both for free, and composes with the auto-continue continuation loop (StepCap after a recovery still closes + re-enters correctly). Don't build a new mechanism when the loop already owns the invariants.
- MockModel gotcha: after the scripted replies run out it answers `"ok"` forever — so a bounded-retry test asserts **request count == 2** (catches an unbounded retry that would silently pass on "ok").

## API-twin landing, reconciled end-to-end (2026-12-23/24)

- **Twin ledger**: all four pairs reconciled. **Fourth reconciled 2026-12-30**: local `a2ece8c`/`a8cbd53` (the third-pair MEMORY record + the ledger commit itself) == remote `ef6b127944a281361e4cc1b115ae71cdac92a0db`/`6762ca0` — recovered by the standing recipe (`git fetch` → `git cherry origin/main` showed both as `-` → `git pull --rebase` printed `skipped previously applied commit a8cbd53` → six real work commits replayed → push fast-forwarded `6762ca0..d1ab570`). Third pair: local `cd0387e` == remote `ad6f8b9f7d375910fa81c6a8496df9315d69ec6f` (the session lifetime lease; tree `4dceb45a8e1394078b7e0111f8c4cbd7e7f7ef6f` identical) — reconciled via rebase auto-skip of `cd0387e`. **Verify twinness with `git cherry` patch-ids before rebasing — never force-push.**
- **Second twin pair reconciled 2026-12-24**: local `dcac641` == remote `44ccfcf0d1574bcd6506f6219d43527d1f7bbe07` (the empty-reply-recovery commit; tree `29af6231489a24d33f24d342a3eea7b164d69bfb` identical). The rebase auto-skipped `dcac641` and the twin-pair record replayed as `60706a6`.
- **First twin pair landed AND reconciled same session**: local `2782a1a` == remote `5f247ca1fbe24b29880ac2b2a861b28929e47d2e` — the `/btw` commit went through the GitHub Git Data API while `github.com:443` refused TCP connect entirely (plain + HTTP/1.1 pushes both timed out at 75s; `api.github.com` answered in <1s). Tree `6de4c4a277bd150c71d1f2cf52b83cc53891f237` verified **identical** pre-ref-move (13 blobs, byte-exact); the commit SHA differed only because the API normalizes the +0800 committer to UTC.
- **The rebase auto-skip is real and needs no cleanup**: on recovery `git fetch` + `git rebase origin/main` printed `skipped previously applied commit 2782a1a`, the follow-up commit replayed linearly (`3e26846`, the twin-pair record), and `git push` fast-forwarded. Zero conflicts, zero force, zero reset — the whole twin lifecycle was: land via API → record pair in MEMORY → fetch → rebase → push. The recipe is this section + the git-push-via-github-api skill (blobs → tree with `base_tree` → **verify tree SHA == expected or refuse** → commit with exact message/author/committer → `PATCH refs/heads/main force:false`, parent == remote-HEAD guard first; `jq -Rs` for blob content so trailing newlines survive).
- Driver script: `/private/var/folders/nr/1z5zq4yj1cjgn45lr8fydpc00000gn/T/opencode/intel/api-push.sh` (temp — gone after reboot; now arg-driven: `api-push.sh <local-sha> <parent-sha>`).

## /btw side-question child (2026-12-23)

- **A fresh `Agent`'s `api_history` is seeded with the system prompt at construction** (`new_inner` pushes it) — "the exchange never touched this agent" assertions are **`api_history.len() == 1`, never `is_empty()`**. Cost me three red tests to learn; the fix is the assertion, not the feature. Same idea for ui_history: it starts genuinely empty (no system ui row) — transcript-only.
- **`Agent::new_shared` shares exactly two things**: the client `Arc` (stateless per request) and depth accounting. Everything else on the child is an independent field — inheritance is MANUAL (fallback/weak/heal/format/catalog/mcp/lsp/mcp_names, each `.clone()`), which is why `spawn_agent` and `/btw` both carry an explicit inheritance list. When adding a new inheritable field, grep both lists (`rg "child\.\w+ = parent" src/agent/`).
- **A background turn must never lock the parent — fold usage through the event channel.** The slash handler holds the agent synchronously, so child construction happens there; the runner takes only the child `Arc` and returns `(answer, TokenStats)`; `AgentEvent::BtwAnswered` carries the stats and the events-loop arm folds via `token_stats.merge_subagent` (which deliberately skips `last_*`/`turn_calls`). This is the `SummaryReady` pattern generalized: any "async work that needs parent state at both ends" composes this way; locking the parent again inside the task would nest against a busy main turn.
- **Keep the cancel watch sender alive inside the spawned task** (`drop(cancel_tx)` after the turn): a dropped sender makes `changed()` resolve closed, which must never read as a cancel through the turn loop's watch checks.
- **`ui.len() == 1` is the honest transcript-contract assert for a side channel** — exactly one `[sys]` note (the dispatch note) and nothing else. Redundancy-audit rule ("one owner per fact") applied to side questions: the dispatch note says *asking*, the event note says *answered*, and the main history says *nothing*.
- Latent landmine recorded, deliberately not fixed: **three `events.rs` tests share `freeloop-events-<pid>`** — harmless today because none reads the workdir mid-test, but the nested-rules flake class means every NEW test gets a unique tag (`freeloop-events-btw-<pid>`).

## harness/dsh intel — paged grep + verified-coverage discipline (2026-12-23)

- **Paged tool results beat truncated dead ends.** fff-search semantics (alexlayton/harness): (1) a **per-file page cap (10)** so one dense file cannot fill the page and hide every other file — the exact failure mode freeloop's flat 80-match cap had; (2) `offset` as a **raw-window cursor**: the page prints the exact offset to resume at (`[more matches — call again with offset=N]`), and per-file-suppressed lines still advance the cursor so nothing is unreachable — dense files just page 10 at a time; (3) two truncation truths must stay distinct: fallback budget filled (total unknown, hint stays) vs rg output byte-capped — the `drain_stream` return's truncated bool is the honesty signal, **capture it, don't `_` it** (it was discarded before this round).
- **Both engines must share one page contract.** rg and the in-tree walk emit the same `path:line:…` line shape, so `page_window`/`page_tail` post-process a `Vec<String>` either engine collected. Engine-specific pagination would drift — the old code already had two footer formats; unification killed one. `page_tail` is appended AFTER the rg byte cap on purpose: the hint and footer are the actionable tail and must survive a truncated body.
- **`file_of(line)` = text before the first `:`** groups rg's absolute and the fallback's relative paths uniformly; a `:`-containing filename only mis-groups the cap, never alters a match line — acceptable degradation, documented at the fn.
- **Grep-fixture determinism**: walk order (readdir) is not stable across systems, so the per-file-cap tests assert on counts/notes and *presence* of the sparse file's match, not line ordering; the cursor algebra is pinned by a synthetic-hits `page_window` unit test instead (order-independent by construction). Watch the `:1:` vs `:11:` substring trap when asserting on match lines (`d.txt:1:1` does NOT occur inside `d.txt:11:1`, but eyeball it every time).
- **Before writing "already covered" in an intel round, grep the dispatch arms** (round-9 lesson, applied 2026-12-23 — five claims, five greps, zero guesses): exec stdout purity (`exec.rs:229` reply on stdout vs `:170` note on stderr — conforms), dsh's "failed steps record missing tool results" (`close_orphaned_tool_calls` — shipped), subagent model handling (`approval.rs:251` — children inherit `weak_model`/model layer, no per-child override), empty-response behavior (`turn.rs:526` — a note, no recovery request), kill path (`kill_process_group` only — the `setsid`-descendant survival hole is real on Linux; harness solves it with a private cgroup-v2 scope + `cgroup.kill`).
- **Stances recorded, not adopted**: harness's no-permission README ("THE ILLUSION OF CHOICE" — approval fatigue trains blind accept-all) is the deliberate opposite of freeloop's approval+`[[policy]]`+sandbox bet; `/yolo` (round 17) is our explicit opt-out lane. Their `read`-outside-workspace argument ("rejecting the read only pushed the model to `cat` the same file through bash") is true only while the shell is unsandboxed — freeloop's read scope stays meaningful when `[sandbox]` is on. **Headless stdout purity is a contract**: answer only on stdout, chatter/diagnostics on stderr (freeloop `exec` conforms — keep it).
- **dsh's audit-class formulation**: "Model-visible means logged. Every model request must be reconstructable from the log." freeloop's session file is a snapshot, not an event log, but the invariant is pin-able anyway: reload a saved session → rebuild request N → assert byte-identical to the captured wire request (Tier B backlog).
- dsh architecture in one line for future reference: Cordis plugin tree (model adapter, tool registry, session log, agent loop all replaceable), durable session events vs live `agent/*` events, waterfall interception (`tools/pre-execute`), capability seams (definition/provider/consumer triples — "one provider swap moves Bash/PTY/LSP to a remote sandbox"). The plugin economy stays the standing non-goal for the single-binary charter.

## Modal states are the blind spot of a global key contract (2026-12-22)

- **"Esc while busy stops the run" was true everywhere except where it mattered most**: the three modal early-return branches in `handle_key` (shell `y/n`, write `y/n/a`, `ask_user`) swallow every key they don't match — Esc answered the modal and **Ctrl+C/Ctrl+Q hit the `_ => {}` arm and did nothing**. So while an approval prompt was up, no key on the keyboard could stop the turn (deny just re-prompts on the model's next attempt — an approval loop with no exit), even though the busy label promised "Esc or Ctrl+C stop". Rule: **every early-return input branch must re-check the global contracts (interrupt, quit) before swallowing** — a modal narrows the keys it *answers* with, never the keys that *stop the machine*.
- **A modal answer and a turn-level action are different intents and need different keys**: `n` = "not this command, keep going" (denial is a tool result the model adapts to); Esc/interrupt chords = "stop the whole run". Folding them together (Esc = deny) is what made Esc look broken. The chosen shape: Esc resolves the modal with the deny/decline answer AND trips the cancel token — the denial still lands in history, then the step loop's cancel check ends the turn; `close_orphaned_tool_calls` repairs any dangling `tool_calls`.
- **Pty repro is the honest way to test a "Esc is broken" report** (`script -q log /bin/zsh -c 'stty rows…; exec freeloop …'` + a scripted SSE mock): streaming (slow + 5ms firehose drip) and mid-`run_command` Esc all interrupted fine — only the modal path failed, and the discriminator was the **mock's request count** (deny-and-continue fires request 2 the same millisecond; a real interrupt fires none). Two setup traps: **`script`/inline shells do not inherit a `HOME=` you forgot to export** (the run silently reads the real `~/.config/freeloop`, and `require_approval` never applies — model-picking via config is the cheap canary), and `pgrep -f` matches its own command line.
- **tokio watch: a dropped receiver makes `send` a silent no-op** — `Sender::send` returns `Err` *without updating the value* when no receiver lives, so a test asserting on the token must keep the receiver alive (`let (tx, rx) = watch::channel(false)` + assert on `*rx.borrow()`); asserting on `tx.borrow()` after `_rx` went out of scope always reads the initial `false`. The production TUI always holds a receiver (the background turn task), so the bug only appears in tests that drop it.
- **`ask_user` decline stayed reachable after Esc became "stop"**: Enter on an empty composer submits the empty answer, which `resolve_ask` maps to `(user declined to answer)` — check for an existing equivalent path before repurposing a key, the fallback often already exists.

## Nested rules / hierarchical AGENTS.md (2026-12-21)

- **Competitive survey (grounded, not guessed)**: Codex = global `~/.codex/AGENTS.md` + walk root→cwd **at launch only**, one file per dir (`AGENTS.override.md` > `AGENTS.md` > fallbacks), concatenated root-first, 32 KiB cap. OpenCode = global + walk up at start, **nested files below the workspace attach to the read/list tool result when the agent works there**, nearest-first, deduped "while the entry remains in history". Claude Code = launch files from cwd upward, **subdirectory CLAUDE.md loads on first Read/Write/Edit of that subtree** (grep/glob/`ls` do NOT count), `.claude/rules/*.md` with optional `paths:` frontmatter gating. freeloop took the intersection: launch stays root-only (already shipped), on-demand injects on read/write/patch/multi_edit/list_dir, and skips grep/glob (CC's tighter trigger set) — `list_dir` included per OpenCode (a deliberate `ls` into an area is an entry signal).
- **The seam that makes it safe: append rules to the tool result's API copy AFTER `truncate_tool_api`.** Tool API bodies cap at 6144 chars — appending before truncation would cut the rules off exactly when the read body is large (the common case). `record_tool_outcome` splits UI vs API copies anyway, so the rules ride the API copy only and the transcript stays clean (same split as `@`-mention attachments). Do NOT inject as a synthetic **user** message: `oldest_turn_range` treats User rows as turn delimiters — a mid-turn user message would split tool-call/result pairs and orphan calls on compaction (the 400-bug class `close_orphaned_tool_calls` exists to repair).
- **Relative arg paths canonicalize against the process CWD, not the workdir** — `nested_rules_for` must `workdir.join(target)` before `canonicalize()`, mirroring `validate_read_path`. This bug shipped invisible in unit tests that passed absolute paths; the turn-level test with a real workdir caught it. Rule: path-arg helpers get tested with the shapes tools actually receive (workdir-relative strings).
- **One file per directory (`AGENTS.md` before `CLAUDE.md`)** buys the symlinked-pair "loads once" property for free (OpenCode/agents.md convention). Empty file selects its directory but contributes nothing (Codex semantics).
- **Per-injection budget counts content, not the truncation marker** — `total + body.len().min(MAX_CHARS)` — else a single max-size file rejects ITSELF (marker pushes chunk past the cap) and the injection returns empty. Nearest file always lands; farther, less-specific files lose the budget first.
- **Dedup persists in `SessionFile.nested_rules_seen`** (serde default, v1 files load) — on `/resume` the old tool bodies already carry the rules, so re-injection would duplicate them. `/clear` resets (history gone → rules must re-inject). In-memory FIFO cap 128.
- e2e proof class: `tests/nested_rules.rs` asserts on the **recorded request body** (raw JSON — assert with `\\n`, not real newlines) that request 2 carries `[rules: packages/web/AGENTS.md]` inside the tool-role message and request 1 doesn't. The captured-request mock is the only honest evidence rules reached the model.

## Pipeline vs steering queued input (2026-12-21)

- **`QueuedLine { text, pipeline }`** (`agent/mod.rs`) — the busy queue carries a flag, not strings. Plain `Enter` steers (drained at each tool-step boundary), `+ <message>` **pipelines** (skips `drain_steering`, sends when the turn ends via `pump_queued`). Marker convention follows the `!cmd` bang: leading `+ ` on a busy line = pipeline, stripped at push, **restored as `+ text`** on Interrupt so resubmitting keeps the semantics.
- **Type change ripples to four call sites** — `app.queued` (app.rs), `drain_steering` (turn.rs), the `run_user_turn_shared`/`_with_ask`/headless signatures (`VecDeque<QueuedLine>`), and every test pushing into the queue (use the `QueuedLine::steer()` / `::pipeline()` constructors — they read better than `From` impls would, and no trait churn on a mature type).
- **Gotcha — `super` pathing in turn.rs tests**: `mod tests` inside `turn.rs` has `super::` == the `turn` module, so `QueuedLine` must be referenced as `crate::agent::QueuedLine` there, while the `impl Agent` blocks use `super::QueuedLine`.
- Steering vs pipeline UX rule: **steer is the default** (keeps the course-correct habit), pipeline is opt-in per line — pipelined lines still auto-send at turn end (that's what they were asked for), they just never hijack the in-flight task.

## Billing-exhaustion classification (2026-12-21)

- **The terminal-billing check must match PROVIDER wordings, not just OpenAI's.** The original `insufficient_quota` matcher silently missed Z.AI/GLM's 429 code-1302 body (`Invoking LLM failed due to insufficient balance` — space, different word order): billing exhaustion was retried as congestion (3 attempts + backoff) **and** the stream→non-stream fallback spent one more full request — every turn surfaced the same balance error several times (the "always notice insufficient balance" report). Fix: `provider/http.rs::billing_exhausted` — case-insensitive family: `insufficient_quota` | (`insufficient` AND `balance`, any order — MiniMax/GLM/Kimi) | `余额不足`. `is_quota_err` (provider.rs) now runs the same family over `{err:#}`.
- **Anti-pattern**: matching only the OpenAI error-code string when the backend is merely OpenAI-compatible — the /chat/completions surface is shared, the error bodies are not. Pin one e2e per provider wording family, and assert the REQUEST COUNT (1) not just the error text.
- The surfaced error keeps the provider's own message (`api_error_message`, ≤200 chars) after the `provider quota/billing exhausted (insufficient balance)` marker — a future new billing wording still lands visibly for the user; the family matcher may miss it but the message tells them why.
- **Auth errors share the word `insufficient`** (`insufficient permissions`) — the co-word requirement (`balance`/`quota`) is what keeps auth failures out of the billing classification.

## Z.AI: pay-as-you-go vs GLM Coding Plan hosts (2026-12-21)

- **GLM context windows are NOT uniform — verify per variant, don't infer from the family.** Checked against `docs.z.ai` model pages (2026-12-21): GLM-5.4 / 5.3 / 5.3-Flash / 5.3-FlashX / 5.2 = **1M**, GLM-5 / 5.1 / 4.7 / 4.6 = **200K**, GLM-4.5 family = **128K**. A model missing from `config::model_context_window` isn't an error — it silently gets the 48k lean fallback, which for a 1M model means compaction pressure ~20x too early. `glm-5.3-flash` (a real user's pick) was missing; adding it turned a 48k budget into ~1.03M.
- **The window table lookup had a latent ordering bug — now longest-prefix.** `TABLE.iter().find(|p| m.starts_with(p))` resolves by table order, and `glm-5.3-flash` starts with `glm-5`, `glm-5.3` *and* `glm-5.3-flash` — so any future entry added above the specific one would silently hand a variant its family's (possibly 5x smaller) window. Switched to `.max_by_key(|(p, _)| p.len())`: order-independent, and equal-length distinct prefixes can't both match one string, so it's deterministic. Pin table→budget with a test (`glm_5_family_gets_a_window_derived_budget`), not just the raw number, so a *missing* entry shows up as a fallback-budget assertion failure.
- How to read the slow path: the Z.AI docs site returns 404 for `/guides/llm/glm-5-4` but 200 for `/guides/llm/glm-5.4.md` — use the `.md` (Mintlify) form and `https://docs.z.ai/llms.txt` to discover real page slugs before concluding a model is undocumented.

- **"insufficient balance" on GLM is usually the WRONG HOST, not an empty account.** Z.AI sells two OpenAI-compatible products that share one key family but live on different hosts: pay-as-you-go `https://api.z.ai/api/paas/v4` (our default) and GLM Coding Plan `https://api.z.ai/api/coding/paas/v4`. Verified live with a real Coding Plan key (2026-12-21): `GET /models` succeeds on the paas host (13 ids — glm-4.5/4.5-air/4.6/4.7/5/5-turbo/5.1/5.2/**5.3**/5.3-flash/5.3-flashx/5.3-flashx-legal/5.4) yet **every** `/chat/completions` there returns `429 code 1113 Insufficient balance or no resource package. Please recharge.` — for `glm-4.6`, `glm-5.3` and `glm-5.3-flash` alike. The same key on `/api/coding/paas/v4` returns **200 with a real completion**. Lesson: a *per-model* theory is wrong, and `GET /models` succeeding is NOT proof the key works for chat — only `/chat/completions` is.
- Fix (`provider/http.rs`): on a billing-rejected request whose URL carries the `/api/paas/v4` suffix, replay **once** on `/api/coding/paas/v4` (`coding_plan_retry_url` — suffix rewrite, keeps the rest of the path). Only a **2xx** is accepted, so a nonexistent coding path on another platform just falls through to the original diagnosis — that property is what makes the unverified-host guess safe. The winning coding URL is then memoized per process (`CODING_HOSTS`, keyed by the full request URL so two providers can't collide) — without it a user whose config still names the paas host pays a wasted 429 on **every turn**, which is exactly the "always prompts insufficient balance" complaint resurfacing as latency instead of noise.
- If both hosts refuse, the error now says `(tried both the pay-as-you-go and GLM Coding Plan hosts)` — provider wording alone reads as "your account is empty" to a funded plan user.
- **Discriminate on the path suffix, not the host.** Gating the rewrite on `url.contains("z.ai")` made the mock-server e2e untestable (localhost base URLs) — the test is the reason this was relaxed. `/api/paas/v4` is Z.AI/Zhipu's versioned product path; `open.bigmodel.cn` shares it and exposes the same coding twin.
- Do **not** silently rewrite user config from the transport layer: the retry is a runtime fallback, the durable fix is `[endpoints] glm = "https://api.z.ai/api/coding/paas/v4"` (README documents it next to the GLM example).
- Mature-module note: `provider.rs`/`http.rs` are frozen except reproducible bugs + a regression test. This was such a bug (the same request always failed with a message that told the user to top up a funded account), so the diff stayed inside `post_json_with_retry` plus two pure helpers, and the send-with-cancel block was extracted to `send_json` (the coding retry must not have its own copy of the cancel race, and must **re-raise `is_interrupted`** rather than swallow an interrupt into a billing error).

## Informative-element redundancy audit (2026-12-21)

- **Measure redundancy, don't eyeball it.** A temporary test that draws one frame to a `TestBackend` and counts probe strings (`matches("ctx").count()`) turned "this feels busy" into a number: a busy streaming frame printed `⠋ streaming · 42 chars` **3× verbatim**, the spinner glyph **5×**, the context estimate **2×** in two wordings (`ctx est` vs `ctx`), and the queue count **4×**. Counts before/after are the only honest proof a de-duplication worked — keep that probe technique for future passes.
- **One owner per fact, chosen by guaranteed visibility.** Redundancy resolution is not "delete the copy you like less" — it is "which surface is *always* there?". The live progress label now renders only in the **status bar** (never hidden, never scrolled away; the header disappears below 8 rows, an in-transcript row scrolls out of view). The context gauge went the other way, to the **header**, which owns session stats — with a status-bar fallback for the 6–7-row window where the header is hidden but the status bar still draws, so no layout loses it. Consequences: `App::busy_label` is the single builder (the transcript had its own duplicate `extra` formatting of elapsed/chars), the header state is a static word (`ready`/`busy`, `rdy`/`bzy` narrow), chat/input block titles are static, and the queue count lives only in the input title where it is actionable.
- **Machine text is not an "informative element" — it is noise.** The tool header printed `truncate_inline(&tc.arguments, 72)`: raw JSON cut mid-token, immediately above the pretty `arguments:` block showing the same payload. Replaced with `tool_call_summary(name, args)` → the identifying argument (`read_file src/x.rs`, `grep TODO in src`, `lsp hover a.rs`, `mcp_call web2md/fetch`), returning `None` for unknown shapes so the raw-truncation fallback means no future tool loses its header. Same principle killed `diff: <path> (+N −M)` (header already prints `<path> +N −M`) and the dangling `result:` label on empty output.
- **Tests that assert a defect must be rewritten, not deleted.** `status_bar_shows_ctx_files_and_skills` survived the change unchanged — it asserted `contains("ctx")` on a full frame, which the *header* now satisfies; a naive rename would have left the duplicate free to return. Replaced with `context_gauge_is_printed_exactly_once_per_frame` (counts `ctx` == 1 at both layouts) and `busy_progress_renders_in_exactly_one_place` (spinner == 1, phase == 1, chars == 1, queued == 1).
- Layout fact worth remembering: `header_row_count` = 0 below 8 rows, 1 below 22, else 2; `show_status` = height ≥ 6. The only overlap where the fallback matters is height 6–7.

## Tool-output rendering: fences inside literal bodies (2026-12-21)

- **Tool bodies are literal — which silently excluded them from highlighting.** `render_pre_body` styled every line `base` and `render_shell_streams` styled stdout `body`, so a fenced block arriving through `run_command` stdout (`cat notes.md`, a formatter, a test runner echoing a snippet) rendered as flat text while the *same* block in a model message was highlighted. Two renderers meant the fix had to be shared: `highlighted_fence(lines, i, stop_at_section_marker)` in `highlight/mod.rs`, consumed by both loops (indexed `while`, so a matched block can `continue` past its body).
- **Fence detection here is not markdown parsing, and that changes the rules.** `fence_open` implements only the opener test (≥3 backticks/tildes, info string must not contain the fence char), and the helper refuses to highlight unless it can see a **closer**. Rationale: a stray ``` in a log, a diff hunk, or a truncated dump must never restyle — or visually swallow — the rest of the output. Same for a fence interrupted by a `--- stderr ---` marker (a block has to live inside one stream, otherwise the section marker itself gets recolored) and for any fence on stderr (diagnostics stay flat red).
- **Delimiters stay on screen, muted.** Highlighting replaces the body but keeps the fence lines, so selecting/copying tool output still yields the original bytes. Trade-off accepted deliberately: markdown rendering elsewhere shows a *reformatted* fence header, tool bodies stay verbatim.
- **Test the pixels, not just the spans.** Span-style unit tests are necessary but insufficient — the bug was visible only in the painted buffer (`fn` rendered in `theme::active().text`). `tui/ui/mod.rs::shell_stdout_code_block_is_painted_with_syntax_colors` draws to a `TestBackend` and asserts the `fn` cell's fg isn't the body color; verified RED against the pre-fix renderer (panicked with `Rgb(205, 214, 244)`) before going green — the only proof the assertion isn't vacuous. Reuse that stash-and-rerun trick whenever adding a render guard.
- Related, still unhandled by design: a **bare** code dump with no fences (`run_command cat src/foo.rs`) stays unhighlighted — inferring a language from command args (`cat`/`head`/`tail`) was considered and left out as speculation; it would misfire on multi-path commands (`cat a.rs b.py`).

## Type-to-filter model pick (2026-12-21)

- **Zero new state**: the `/model` filter is a pure function of `(app.input, app.model_choices)` computed at render time (`slash/model.rs::model_filter_matches` + `format_model_filter_hint`) — the one-shot `pending_model_pick` flag was already there. Match on model id OR provider name (`provider_name`), case-insensitive substring, list order preserved so "first match" is deterministic and the displayed numbers stay the original `/model <n>` indices.
- **Ordering rule in `submit_line`**: bare-number parse BEFORE the filter — `"3"` must stay an exact pick, never a filter. Non-matching text falls through to a normal message (the abort path users already know). Rewrite goes through `/model <n>` so cross-provider switches keep provider correctness.
- **Status hint chain ordering** (`chrome.rs::draw_status`): `app.status` (errors) > slash-command hint > `@`-mention > `$skill` > model-filter (pending) > generic typing hints. The slash/mention/skill hints naturally claim `@`/`$`/`/` inputs, so the filter branch only sees plain text. Status text still passes `escape_controls` — the filter embeds user input.
- **Test gotcha**: cross-provider model switches resolve ambient API keys (`resolve_runtime_api_key`) — dependent tests must use same-provider choices or skip; the case-insensitivity e2e uses `"KIMI-A"` against a Kimi choice, the MiniMax uppercase-id case lives in the pure-fn unit test only.

## Publishing to crates.io (2026-12-21)

- **First publish flow that worked**: `cargo publish --dry-run` (dirty tree ok) → commit → clean-tree `cargo publish`. The real publish **refuses a dirty worktree** — don't reach for `--allow-dirty` on the real upload; the published source must exist in git history.
- **crates.io API 403s without a `User-Agent` header** — `curl -H "User-Agent: <tool> (email)" https://crates.io/api/v1/crates/<name>` for version/metadata checks; cargo commands themselves need nothing.
- **Manifest metadata (`repository`/`keywords`/`categories`/`readme`) only reaches the crate page on republish** — a version bump is required for any metadata change; batch them into the next release rather than re-publishing repeatedly. First-publish check: `crates.io/api/v1/crates/<name>` returns `{"errors":["crate does not exist"]}` when free.
- **rustdoc warning class**: linking `[`crate::path::to_private_fn`]` from public docs warns `private_intra_doc_links`; use plain backticks for deliberately-private internals (`src/acp/builtins.rs:9`). docs.rs renders from the published crate — a warning-free `cargo doc --no-deps` is part of the publish gate.

## TUI Responsive Layout (2026-12-21)

- **Display-cell measurement**: never use `str::chars().count()` or `Line::width()` for layout/wrapping math in `src/tui/`. Ratatui lays out terminal *cells* using `unicode-width` (non-CJK mode: 🚀 = 2 cells, CJK ideographs = 1 cell in `unicode-width` 0.2). `src/tui/text_width.rs` centralizes `display_width`, `graphemes` (`unicode-segmentation`), `truncate_end` / `truncate_middle`, `input_cursor_pos`, and `sanitize_input_row`. `unicode-width` + `unicode-segmentation` are direct deps already present in the lockfile via `ratatui-core`.
- **Vertical solver gotcha (ratatui 0.30)**: `Length` constraints are guaranteed before `Min`, so an over-budget composer can starve the transcript to 0 rows. `tui/ui/mod.rs::draw` computes `desired_input_rows` and explicitly clamps it against `height - chrome_rows - 3` (reserving ≥3 chat rows) instead of trusting the solver.
- **Composer height**: dynamic (grows up to `height/3` for wrapped/multi-line input; shell approvals get 3 inner rows + borders; write approvals get up to `min(WRITE_APPROVAL_ROWS, height/2)` inner rows). Cursor placement uses `input_cursor_pos(input, inner)` so wrapped lines and wide glyphs don't push the cursor off-screen.
- **Narrow-width degradation**: `header_row_count` hides header below 8 rows; status bar hides below 6 rows; status hints, busy titles, and headers drop detail progressively (`width < 40` / `< 60` / `< 72`); markdown tables cap column widths to `self.width` and stack as `a · b · c` below 16 cols.
- **Resize handling**: `Event::Resize(_, _)` in `tui/run/input.rs` clears `app.transcript_cache`, `tool_hit_spans`, and `focus_tool_msg_idx` so wrapped rows and mouse hit-tests recompute immediately (ratatui's `draw` autoresizes the buffer but does not clear app caches).
- **Testing**: `responsive_layout_adapts_to_terminal_width_and_height` in `tui/ui/mod.rs` renders sizes `10x3` through `200x60` plus live `Terminal::resize` on `TestBackend`.
- **Workspace hygiene**: stale `target/llvm-cov-target` + `target/*/incremental` consumed >4 GB and caused `ENOSPC` mid-build; clean those first if disk space runs out.

## Dependency/footprint optimization pass (2026-12-20)

- **rustls provider swap (aws-lc-rs → ring)**: reqwest 0.13's `rustls` feature hard-wires `__rustls-aws-lc-rs` (hyper-rustls/tokio-rustls/rustls `aws-lc-rs` features) — the ONLY escape is `rustls-no-provider` + a direct `rustls = { default-features = false, features = ["ring","std","tls12","logging"] }` dep. **The trap**: rustls's "exactly one provider feature auto-selects" rule only applies to rustls's OWN internal `get_default_or_install_from_crate_features()`; reqwest calls `CryptoProvider::get_default()` directly and PANICS at client-build time ("No rustls crypto provider is configured") until something calls `default_provider().install_default()`. Fix: `provider::http::ensure_tls_provider` (std `Once` + ignored install error — idempotent, race-safe) called from `http_client_builder()` — the single funnel every `reqwest::Client` construction goes through (web_client included). Result: −14 lockfile crates (aws-lc-sys + cmake/combine/dunce/fs_extra/pkg-config build chain, quinn), no C toolchain, **5,305,552 → 4,848,336 B (−457 KB)** release. `ring::default_provider()` is deprecated since rustls 0.23.48 *only* for lacking X25519MLKEM768 (post-quantum KEX) — classical X25519 works on all three providers; documented `#[allow(deprecated)]`, live check `cargo test --release --lib -- --ignored live_tls_handshake` (real HTTPS to example.com).
- **LTO/profile measurements (this dep set, opt-z, CGU1)**: fat LTO = 4,848,336 B / ~3 min full build; **thin LTO + CGU16 = 7,492,272 B AND slower** — fat LTO wins BOTH axes because deps compile to bitcode only (codegen once at final link) and whole-program DCE strips cross-crate dead code thin+multi-CGU leaves in (the quick-profile delta between LTO on/off is ~2.6 MB here). `opt-level = "s"` = +1.2 MB over "z" — the earlier "size-for-speed is free" conclusion holds; network-bound TUI, no measurable hot path. Don't revisit without a CPU-bound benchmark.
- **Size attribution (no-LTO quick-profile deltas)**: syntect ≈ 1.7 MiB (368 KB `default_newlines.packdump` + ~1.3 MB syntect+fancy-regex+regex-automata/unicode-tables code — the dumps are SMALL, the regex stack is the weight); ACP ≈ 1.9 MiB (agent-client-protocol-schema + serde_with/uuid/indexmap/futures-lite subtree — the single heaviest optional feature). syntect's linker-GC note is real: only the packdump for the `load_defaults_*` method actually called is kept — `load_defaults_newlines` does not also embed the nonewlines dump.
- **Runtime**: `agent_runtime()` (lib.rs) = multi-thread **2 named workers** for all three entry points (TUI/ACP/exec) — one turn in flight, `spawn_blocking` has its own pool, background-task pumps use `std::thread`; ACP serve is sequential. `rt-multi-thread` is LOAD-BEARING for the TUI: `rt.spawn` runs the turn loop on runtime workers while the main thread draws + `blocking_lock`s — a current-thread runtime would never drive the spawned task (main thread never calls `block_on` after startup).
- reqwest feature audit: `stream` (bytes_stream for SSE) pulls tokio/fs+futures-util+tokio-util — required; `json` free (serde_json already direct); no `http2`/`charset`/`gzip` — providers are HTTP/1.1 + identity for our usage; `rustls-platform-verifier` comes with both rustls features (Security.framework on macOS) and is light.

## Dependency audit round 2 (2026-12-20, re-litigation guard)

Re-ran a full optimization sweep on the post-ring-swap dep set. **Conclusion: at a
local optimum — no further trim available without dropping a charter feature.**
Falsified so future passes don't retry these:

- **`crossterm` features CANNOT be trimmed.** `crossterm = { default-features = false, features = ["bracketed-paste","events","windows"] }` looks like a trim but is a **no-op**: `ratatui-crossterm` depends on `crossterm_0_29` *without* `default-features = false`, so unification re-enables crossterm's own `default` (`derive-more`) for the whole graph. Verified with `cargo tree -e features -i crossterm` (shows `crossterm feature "default"` sourced from `ratatui-crossterm feature "default"`) and identical 4,881,856 B binary. ratatui exposes no knob to disable it. Leave the manifest as plain `crossterm = "0.29"`; don't "tidy" it into an explicit feature list — that reads as a trim and isn't one.
- **`rustls` `tls12` + `logging` are free in practice.** Dropping both = 4,881,856 → 4,881,824 B (**32 bytes**). Not worth the TLS 1.2 compat risk for old corporate endpoints. Keep.
- **`uuid` is only reachable through `acp-v2`.** `agent-client-protocol-schema`'s `uuid` feature is optional and enabled *solely* by `unstable_protocol_v2` (which `acp-v2` needs). So uuid + getrandom 0.4 are a hard v2 cost, ~a few KB post-LTO — not a lever. Note schema's own `default = ["schemars"]` is already off (ACP passes `default-features = false`); the tree has no schemars/dyn-clone/ref-cast.
- **syntect syntax subsetting rejects as unprofitable.** The embedded `default_newlines.packdump` is 368 KB; the other ~1.2 MB of the 1.6 MB syntect delta is `fancy-regex` + `regex-automata` + `regex-syntax` + `aho-corasick` **code** (Sublime syntaxes need lookaround/backrefs, so `regex-fancy` can't be exchanged for plain `regex`). Hand-picking ~12 grammars would save maybe 200–300 KB while adding a build script + `dump-create` (bincode/walkdir/flate2/yaml) and embedding-ref fragility. LTO already drops the unused `nonewlines` dump.
- **`similar` has zero runtime deps** (TextDiff/ChangeTag are in the default `text` feature) — nothing to trim; do not replace it with a hand-rolled differ.
- Remaining duplicate versions are dev-only (`bit-set`/`bit-vec` via proptest) except `getrandom` 0.2 (ring, pinned) vs 0.4 (uuid) — unavoidable.
- Re-confirmed: `cargo machete` clean, 311 lockfile crates, 12 direct runtime deps.

Post-LTO feature deltas for reference (full 4,881,856 B): `--no-default-features`
2,772,688 B; `+acp` 3,272,496 B (≈+500 KB); `+syntect` ≈+1.6 MB. These, not
the no-LTO 1.9/1.7 MiB figures, are what a user actually downloads.


## Rebrand: lightrs → freeloop (2026-12-18)

- Global rename across ~80 files: crate/lib/bin `freeloop`, config dir `~/.config/freeloop`, project overlay `.freeloop/config.toml`, env prefix `LIGHTTRS_*`/`LIGHTRS_*` → `FREELOOP_*`, temp prefixes `freeloop-prompt-*` etc., `CARGO_BIN_EXE_freeloop` in spawned-binary tests.
- The developer's real config dir was migrated with `rsync` (old dir kept at `~/.config/lightrs.pre-freeloop.bak`). `AppConfig::load` reads the *ambient* user config — tests that call it (`acp::builtins::tests`) fail if the config dir vanishes; any future path rename must migrate the dir in the same change.
- **Pre-existing flaky test fixed** (`tui/editor.rs`): `tempfile_removed_on_editor_spawn_error` counts `freeloop-prompt-<pid>-*` files in the shared temp dir and raced with every other parallel editor test creating/removing files with the same prefix. Fix: test-only `EDITOR_TEMP_LOCK: std::sync::Mutex<()>` serializing all editor tests (counting test holds it across the measure window and calls the unlocked helper directly). Reproduced flakiness on pre-rename code (2/3 failures) before touching the test.

## Coverage pass 5 (2026-12-18)

- **Coverage % is the start, not the finding — match zero-hit functions against testability.** The 23% file (`tui/run/mod.rs`) is the TTY loop itself: leave it. The valuable catches were mid-tier files: `slash/model.rs` (64% — pure arg-resolution logic, fully testable) and `chrome.rs` (62% — render code, TestBackend-assertable).
- **Covered-but-wrong is the class coverage CAN'T show — render-assert tests can.** The `… +N more` approval summary branch executed (branch coverage!) but the pixels never rendered: the block's inner height fit exactly 3 rows and the summary was row 4. Only a TestBackend buffer assertion catches this. Rule: when a render branch computes rows near a height budget, add a buffer-contains assert that the LAST computed row actually paints.
- **`AppConfig::test()` defaults: provider = Kimi, base_url = `http://localhost`** — pin test expectations to these, not to provider defaults. Cross-provider switch tests read ambient env/keys (`resolve_runtime_api_key` is a static reading real env/config): conditionally skip when no key, and assert only the endpoint (deterministic).
- Re-export widening for test construction is acceptable (`tools::PreviewContent` now `pub(crate) use`) — cheaper than a seam.

## Verify-layer harvest (2026-12-18)

- **New pure helper → invariant the same session it ships.** `stamp_model_label`'s useful property is algebraic, not example-shaped: `stamp(stamp(x, m1), m2) == stamp(x, m2)` (idempotent projection) — it says restamping never stacks labels and never loses the prompt, which is exactly the multi-call-site risk (escalation + `/model` + fallback each re-stamp). When a function is called from N places, look for a projection/identity property over repeated calls; single-call examples test less.
- **proptest vs BMC is a domain-size decision**: the marker is 9 chars — an exhaustive alphabet can't reach it at feasible lengths, so the BMC proof would degenerate (adversarial inputs unrepresentable) and give false confidence. Rule: if the invariant's adversarial core (here: inputs *containing the marker*) is unreachable at the BMC bound, use proptest and say so in docs/verify.md.
- **proptest macro hygiene**: `prop_assert!` breaks inline `{var}` format captures — bind formatted strings to locals first. `text_content()` returns an owned `Option<String>` — `.as_deref()` on it needs a local binding too (E0716).
- Visibility rule: `pub(crate)` on `agent::context` + `context::wire` was required for verify/ to reach the helper — expect to widen a parent module when verifying helpers that live deep in the tree; keep it `pub(crate)` (crate-internal test surface, no API churn).

## Test-isolation pattern (2026-12-18)

- **Lib tests leak into real `$HOME` through every prod path fn that derives from it** — confirmed with 416 leaked session JSONs in the real `~/.config/freeloop/sessions/` (leaked by slash tests calling `/rewind`/`/export` handlers that `session::save`). The established path-injected seams (`load_from(workdir, home)`, `save_to(path, …)`) cover direct callers, but TUI handlers call the HOME-derived `save(agent, workdir)` wrapper — tests drive the wrapper, so the wrapper leaks.
- **Fix that worked: self-initializing `#[cfg(test)]` OnceLock overrides at the path fn itself** (`session::sessions_dir`, `error_log::path` → per-process temp root, set on first use, no test wiring, no unsafe `env::set_var` in parallel tests). Pin each override with a test asserting the path stays inside temp. Do NOT override `paths::freeloop_config_dir()` wholesale — `acp::builtins` tests read the real `config.toml` on purpose (they proved it by failing when the config dir vanished during the rebrand).
- **Blast-radius rule for renames**: after renaming a binary/brand/path, sweep siblings with `rg -l <old>` over the projects dir — `codebox` spawned the old binary name (`agent` subcommand fail-fast broke) and `codepane` probed it (`lightrs --version` health check, `LIGHTRS_COMMAND` env). Both carried same-session; `craftine` was clean. Renames that change env prefixes (`LIGHTRS_COMMAND` → `FREELOOP_COMMAND`) silently ignore existing user shell exports — document it in the consumer's docs.

## Audit round (2026-12-18 — bounded-reads sweep, scorecard rev 11)

- **The exempt classes make the sweep tractable**: bare reads split into (a) own-dir `~/.config/freeloop` (exempt), (b) user-global `$HOME` agent configs (user-controlled, exempt), (c) metadata-gated reads (`preview.rs` checks size >1 MiB → `None` BEFORE reading; `fs.rs` WRITE_PRIOR_MAX gate), (d) the real findings. This pass found the class in **agent-own state written into the workdir** — `.freeloop/config.toml` (trust-gated ≠ size-safe), `.freeloop/todos.json`, and `.git`/`HEAD` display reads. Rule refinement: *anything inside the workdir, even freeloop's own state dir, is repo-visible and therefore repo-controlled — bound it*.
- **Cap-then-fail beats cap-then-lie**: for config/state files the capped read truncates → the downstream parser (TOML/JSON) fails on the truncated junk → the existing error/empty contract handles it. No new error taxonomy needed; the bound is the feature.
- Scorecard rev 11: all dimensions 5; footprint 5,305,280 B; docs_sync green; backlog clear.

## Round-9 harvest (2026-12-18 — model label, compaction invariant, sub-agent usage)

- **Model identity is a wire-layer concern, not a stored-history one** (`agent/context/wire.rs::stamp_model_label`): stamp `\n\nmodel: <effective>` into the wire copy's system prompt per request. A stored label in `api_history[0]` goes stale the moment weak→primary escalation or `/model` fires mid-turn, and rewriting the stored system message would churn session files — the wire copy is rebuilt per request anyway, so it is the only seam that is always accurate. Re-stamping must REPLACE (find the `\n\nmodel: ` marker, cut there), not append. The fallback retry re-stamps at the same place it rewrites `retry.model` (`turn.rs::fetch_model_message`) — two sites, one invariant: the label always equals `request.model`.
- **In-place compaction is an invariant worth pinning**: `auto_compact_context` only stubs/drops, never appends — pinned by `repeated_auto_compact_never_grows_history` (40 rounds, len ≤ before, estimate ≤ hard cap, stubs idempotent). Claude Code shipped a fix for the append-per-compaction bug class (GB transcripts); a mechanical compactor can drift into the same class with one careless `push`.
- **Sub-agent usage dies with the child unless folded**: child `Agent`s own their `TokenStats`; `spawn_agent_outcome` now folds `child.token_stats` into the parent via `TokenStats::merge_subagent` — child lock released BEFORE parent lock taken (never nest these). Fold `turn_*`/`session_*` only; do NOT route through `apply_usage` (it resets `last_*` and inflates `turn_calls`, corrupting the parent's own step counters).
- Round-9 intel lesson: **check `BUILTINS`/dispatch arms before proposing CC-analog features** — `/review` was already shipped and the audit mis-flagged it; a 30-second grep beats a stale backlog item.

## Vercel AI Gateway provider (2026-12-22)

- **Provider facts (verified live + docs, 2026-12-22)**: base `https://ai-gateway.vercel.sh/v1` (OpenAI Chat Completions surface; the Anthropic-Messages surface is the same host WITHOUT `/v1`); key env `AI_GATEWAY_API_KEY` (Vercel's own spelling — the flag is `--vercel-api-key` after the provider id, mirroring `--glm-api-key`/`ZAI_API_KEY`), alt `VERCEL_AI_GATEWAY_API_KEY`; `GET /v1/models` is **unauthenticated** and OpenAI-shaped (`data[].id`), so the `/model` list fetch works for every keyed session. Model ids are `creator/model` slugs (`zai/glm-4.6`, `anthropic/claude-sonnet-5`) — the slug must survive to the wire verbatim; pinned by `exec_vercel_gateway_slug_round_trips` asserting `\"model\":\"zai/glm-4.6\"` on the captured request body.
- **`model_context_window` normalizes slugs before lookup**: lowercase, then strip everything up to the first `/` — `zai/glm-4.6` resolves through the existing `glm-4.6` entry instead of duplicating the table per creator. A `claude` family baseline (200K) plus 1M entries for `claude-sonnet-5`/`claude-opus-5` (verified on platform.claude.com + Bedrock, 2026-12-22); unknown creators fall to the lean 48k fallback — safe under-use, never overrun.
- **Adding a provider = a 15-file sweep; the compiler finds only half of it.** Exhaustive matches fail loudly (`provider_name` ×2, `resolve_api_key` ×2, `set_key`, `merge_auth_doc`, codex `env_key`, `write.rs`), but the silent class is everything that *lists* providers without matching on them: `PROVIDERS`/`GLOBAL_OPTIONS` help consts (cli.rs), the parse.rs env-fill block, `from_id`'s array, `start_model_fetch`'s loop (tui/slash/model.rs), the `/model` providers hint string (slash/mod.rs), the migrate bootstrap picker + `manual_setup_steps`, `infer_provider_from_env`, `append_keys`' none-check, `push_claude_code`'s key check, and README/SPEC/ARCHITECTURE/config.example.toml/AGENTS.md. Grep for the existing provider id (`rg -l minimax`) across src+docs before declaring done.
- **claude-code → gateway import**: `anthropic_base_to_profile` maps `ANTHROPIC_BASE_URL=…vercel…` to provider vercel + `/v1` base (one key works across the gateway's surfaces) — same shape as the Z.AI anthropic-surface branch above it.

## Providers

- **GLM (Z.AI)**: default base `https://api.z.ai/api/paas/v4`; keys `ZAI_API_KEY` / `GLM_API_KEY`.
- **Kimi (Moonshot)**: default `https://api.moonshot.ai/v1`; China endpoint `https://api.moonshot.cn/v1` via `--base-url`.
- **MiniMax**: default `https://api.minimax.io/v1`; key `MINIMAX_API_KEY`.
- **Vercel AI Gateway**: default `https://ai-gateway.vercel.sh/v1`; key `AI_GATEWAY_API_KEY` (alt `VERCEL_AI_GATEWAY_API_KEY`); models are `creator/model` slugs, default pick `anthropic/claude-sonnet-5`. `GET /models` needs no auth.

## Concurrency

- Agent state lives behind `tokio::sync::Mutex<Agent>`; async worker uses `.lock().await`.
- TUI thread uses `blocking_lock()` for draw and slash commands — do not use `std::sync::Mutex` across `.await` in `tokio::spawn`.

## Build features (2026-11-15)

- **Default features**: `full` (TUI + ACP v1/v2 + syntect). ACP must stay in the default install because lightdesktop probes the global `freeloop acp`; TUI-only custom builds use `--no-default-features [--features syntect]`.
- `syntect` uses `regex-fancy` (pure Rust) instead of `regex-onig` to drop the `onig` native dependency.
- `pulldown-cmark` built with `default-features = false` where applicable; the CLI parser is **in-tree** (`src/cli.rs` + `src/cli/parse.rs`) — no `clap` dependency (2026-12-07).
- `glob_file_search`: `tools/glob_pattern.rs` (`*`, `?`, `**`); no `glob` crate.
- `cargo build --release --no-default-features` — no syntect/ACP (smallest TUI binary); add `--features syntect` for the TUI-only highlighted build.

## grep tool (2026-11-14)

- `tools/grep.rs`: recursive literal search under `validate_work_path`; skip `.git`, `target`, `node_modules`, `.cursor`.
- Limits: page of 80 matches default (200 max) at **10 per file** (dense files page 10 at a time), 2000 files, 256 KiB read per file; `path:line:col:text` output. **Paged since 2026-12-23**: `offset` skips matches as a raw-window cursor (suppressed per-file lines still advance it), a stopped page prints `[more matches — call again with offset=N]`, footer `(S shown of C matches, offset O)`. The old `[truncated at N matches]` dead-end marker is gone — see the harness/dsh intel section.
- Uses **`rg -F`** when `rg` is on PATH (literal fixed string); else in-tree walk (`tools/walk.rs`).
- **`glob_file_search`**: in-tree glob matcher, max 200 paths, same skip dirs as grep.
- **Backups**: `write_file`/`patch_file` snapshot prior bytes to `.freeloop/backups/<rel>_<ts>.bak` under workdir.
- **CLI**: `freeloop exec -p` (optional `--json`, `--approve-shell`); `freeloop doctor --check` for setup health.

## Formal verification (2026-11-28)

- **`src/verify/`** — `formalmethods` bounded proofs (`proof::verify` in `formal_proofs.rs`, `formalmethods` dev-dep) on pure helpers: `truncate_bytes`, `escape_controls`, `strip_ansi`, redact shape; MCP `filter_tools` / `format_tool_list`; **proptest** (`cargo test verify::`) for the same plus tempdir path sandbox.
- **`docs/verify.md`** — invariant list and commands; `proptest` + `formalmethods` are dev-only.
- Path I/O stays in proptest + existing `config` unit tests — proof harnesses do not model `canonicalize` soundly.

## Tools & security

- Paths must stay under `workdir` after `canonicalize` (`config::validate_work_path` for reads).
- New files / `/export`: `config::resolve_work_output_path` (no pre-existing file; rejects `..` walks).
- `run_command` uses `sh -c` with timeout (default 120s, max 600s); stdout/stderr capped at 64 KiB each (`tools/shell.rs`).
- **`calculate` (2026-11-30, salvaged from nanochat-rs)**: `tools/calc.rs` evaluates basic arithmetic in-process — use it instead of `run_command` for math; input is ASCII-operator-only, 512 chars max, 32 nesting levels, division-by-zero/non-finite rejected. The nanochat parser validated spaces but failed on them; freeloop deliberately accepts whitespace.
- `patch_file` single replace: `tools/edit_match.rs` after exact match fails (`replace_all` stays exact-only).
- Provider HTTP: `provider/http.rs` — 120s / 30s connect, 3× retry with backoff on 429/5xx and transport errors. Retry waits are `max(backoff, Retry-After secs ≤ 30s)`, slept inside `interruptible_sleep` (watch-token select — a 30s hint must not outlive Esc), and retried bodies are discarded via `error_body_capped` (4 KiB) rather than `.text()`. Streamed requests must opt into usage: `stream_options.include_usage` is set in `post_chat_stream` and cleared with `stream` on the non-stream fallback — without it providers omit the terminal `usage` chunk and every streamed turn reports zero tokens.
- Context pressure: `CONTEXT_WARN_TOKENS` (= 20_000 est.) → `[sys]` hint via `maybe_context_pressure_sys` (re-warn every +4k est.; `/quiet` skips).
- **Tier 3 (minicode)**: `shell_deny` (hard block), `redact` in `truncate_tool_api`, workdir `AGENTS.md`/`AIDER.md` in system prompt, `multi_edit` (≤16 patches).
- `read_file` default cap 64 KiB (max 512 KiB per request).
- Optional `[shell].allowlist` in config → `ShellPolicy` prefix match on `run_command` (empty list = allow all). Not a substitute for OS sandboxing; blocks obvious out-of-policy commands.
- **Shell deny** (`shell_deny.rs`): catastrophic patterns always rejected before spawn (not approval-bypassable).
- **Redaction** (`redact.rs`): tool API bodies scrubbed in `agent/context/compact::truncate_tool_api`.
- **Workdir prompt**: `AGENTS.md` / `AIDER.md` / `.freeloop/AGENTS.md` in `agent/prompt.rs`.
- **`multi_edit`**: up to 16 `patch_file` ops in one tool call.
- `[shell].require_approval` or allowlist block → TUI **y/n** before `execute_tool`; `agent/approval.rs` + `agent/turn.rs::execute_one_tool_shared`; `AgentEvent::CommandApproval` + oneshot. No `ui_tx` (ACP) → tool error *requires TUI approval*. Approve on blocked allowlist sets `bypass_shell_allowlist` for that call only.

## code-cli migration patterns (2026-12-01)

- **Keep migrated capabilities process-local and bounded**: `background_task` is not a daemon/service manager — output pipes drain continuously into ≤64 KiB per stream, IDs are unique-prefix addressable, cancellation marks state before group-kill (the waiter can win the reap race), and `BackgroundCleanup` in `run()` kills leftovers on normal exit. Do not persist task state across freeloop restarts; PID reuse makes that unsafe.
- **Shell-like tools need one approval seam**: `tools::command_for_approval(name,args)` extracts the command for both `run_command` and process-starting `background_task` ops. `resolve_shell_approvals`, plan-mode gating, audit logging, and weak-model escalation must all use the same classification or policies diverge. Plan-mode inspection is narrower than "not start": only list/status/output are read-only; cancel kills a process and must be denied.
- **Brave search is a small reqwest addition, not a search framework**: build query strings with `Url::query_pairs_mut` (the reqwest `query` cargo feature is not enabled), send `X-Subscription-Token`, keep responses capped, and return missing-key/HTTP errors as model-visible `error:` text.
- **`/memory` is shared command logic, not a tool**: `memory::command(args, workdir, home)` serves both TUI slash and ACP built-ins; pass `home` explicitly in tests. Mutations must call `refresh_system_prompt` because memory stores are injected through `workdir_context`.
- **CSV exports escape rows, JSON exports stay structured**: CSV flattening replaces newline bytes with `\n` before quoting so one item stays one spreadsheet row; JSON exports should serialize `UiMessage` directly and omit ephemeral `[sys]` rows.

## Session persistence (2026-03-19)

- TUI saves conversation per canonical **workdir** to `~/.config/freeloop/sessions/<hash>.json` after each turn, on exit, and on slash actions (except `/clear`).
- Reload on startup restores API + UI history and token stats; system prompt is refreshed to current workdir.
- `/clear` deletes the session file for the project.

## Response dialects (2026-11-16)

- **Lenient parse, dialect for policy**: stream + non-stream parsers accept the union of OpenAI-compatible shapes unconditionally — `content` string OR `[{type,text}]` parts (serde `deserialize_with` on the delta; `ApiMessage::text_content` handles the Value array on replies), `reasoning_content` AND `reasoning` delta fields, index-less `tool_calls` deltas (`#[serde(default)] index` — was a hard-required field that killed streams on omit), tool calls missing `id`/`type` (defaulted + `normalize_tool_calls` backfills `call_{i}`/`function` in `send`'s finish path — a tool result must echo a real id), `function.arguments` as JSON object (`de_string_or_json` — spec says stringified JSON, some send the object), `usage` aliases `input_tokens`/`output_tokens` (Anthropic-style gateways). Error bodies are bounded *at the read* (`error_body_capped` 4 KiB — success reads full, failure reads capped; status checked before reading) and `api_error_message` digs `error.message|msg|detail`, `error`-as-string, or top-level `message`. The non-stream fallback inside `send` runs under `tokio::select!` with a `borrow+changed` cancel arm (drop aborts the in-flight request; `wait_for`'s `Ref` is **not Send** — use the borrow/changed loop in `Send` futures; a closed sender must park, not fire). `ModelDialect::for_model` only carries what a tolerant parser can't infer — `inline_think` for `<think>`-in-content models (deepseek/r1/minimax-m1 names); those streams route through `ThinkSplitter` (holds back a possible tag-fragment tail — tags split across deltas) so thinking becomes live `ReasoningDelta` instead of raw tags in the transcript; `saw_think` gates the post-hoc emit to prevent double-display.
- **Reasoning flow**: `StreamApply::ReasoningDelta` → `append_thinking_delta` → `UiRole::Thinking` row (`[think]`, muted italic). Field-streamed reasoning arrives live BEFORE content (providers emit it first — natural row order). `ModelClient::send` emits one post-hoc `ReasoningDelta` when the final `message.reasoning_content` is set — covers non-stream replies and inline-think splits uniformly; `into_assistant_message` deliberately leaves it `None` to avoid double-emit.
- **`ApiMessage.reasoning_content` is receive-only**: `#[serde(default, skip_serializing)]` — providers must NOT get reasoning echoed back (DeepSeek says omit it), and it must not persist into session `api_history`. `UiRole::Thinking` rows persist in session `ui_history` only.
- Mock fidelity: `MockModel::send` mirrors the post-hoc emit so turn tests exercise the same path.

## Streaming (2026-03-19)

- Fixture tests: `tests/fixtures/stream_tool_*.sse` — Kimi may stream `arguments` before `function.name`; GLM may emit assistant `content` then tool deltas; MiniMax may interleave multiple `index` values in one chunk.
- `StreamAccumulator` merges by `tool_calls[].index`; always run `into_assistant_message()` after full SSE replay.

- LLM turns use OpenAI-style SSE (`stream: true` on `/chat/completions`); deltas append to the last assistant `UiMessage` and emit `ObserveEvent::AssistantDelta`.
- TUI liveness: `ObserveEvent::ModelWait` fires before each HTTP stream; `ToolStart`/`ToolEnd` map to `AgentEvent::Progress` + `Refresh`. Busy UI shows phase status, elapsed seconds (≥1s), and streamed char count; 16ms poll keeps spinner moving even with no events.
- **Busy UX testing (formal-ish)**: `tui/run/observe.rs::agent_events_from_observe` is the observe→channel spec; `tui/run/events.rs::apply_stream_refresh` is the table-driven status reducer (preserves `calling model…` / tool labels until tokens arrive). Simulated turn trace test chains both. `tests/tui_busy_spec.rs` pins public `streaming_assistant_chars()` invariants.
- If the stream request fails (provider without SSE), the agent falls back to a non-streaming `chat()` call.
- Tool calls are reassembled from streamed `delta.tool_calls` chunks before the tool loop runs.

### Streaming frame cost budget (2026-12-21, user request: "continue to optimize streaming speed")

The busy streaming frame had **three** O(history) costs stacked; all are now O(#messages) or O(visible), and every step is measured by the `#[ignore]` bench `tui::ui::transcript::stream_frame_bench::frame_costs` (`cargo test --release --lib stream_frame -- --ignored --nocapture`):

1. **Whole-history re-render → per-message scratch (35 ms → ~90 µs frame)**. The flat transcript cache keyed on one outer fingerprint re-rendered ALL messages whenever the streamed content changed (the key misses every frame by construction — so the cache never helped during the exact phase it was built for). Fix: `TranscriptCache.per_msg: Vec<MsgRender>` (`fp` + rendered `lines` per message); on a key miss, `assemble_transcript` re-renders only messages whose per-message `msg_fingerprint` changed — during streaming that is exactly the one growing assistant message. `msg_fingerprint` covers position idx, width, theme, `expanded_tools.contains(idx)`, role, `hash_content`, pending/elapsed, and every tool/diff field — a theme or expand change still invalidates exactly the affected messages.
2. **Whole-history flat clone → `starts` offset table (166 µs @ 422 lines → 15 µs @ 30 rows)**. Even with per-message hits, rebuilding the flat `Vec<Line>` cloned every cached line per frame. Fix: no flat vec at all — `starts[i]` is the flat row of message `i`'s first line, `starts[len]` is `total`, and the separator gap (`starts[i+1]-starts[i]-lines_i`: 1 for non-tool, 0 for tool blocks) encodes the blank lines; `copy_visible` walks messages and clones only rows inside the scroll window. Pin: `visible_window_copy_matches_full_render_rows` checks EVERY `(start,end)` window against the flat render.
3. **Per-frame deep history clone → scoped borrow**. `agent.ui_messages()` deep-cloned the whole `Vec<UiMessage>` under the history lock every frame — O(total content) AND the longest lock hold in the loop. Fix: `Agent::with_ui_messages(f)` runs the fingerprint+assemble pass on a `&[UiMessage]` borrowed under the `std::sync::Mutex` (~90 µs hold — shorter than the old clone), and the scroll/window phase after it needs no messages. The lock must never be re-entered inside the closure (render fns are pure over `(messages, app)` — verified). **Guard the contract**: std `Mutex` is not reentrant, so any future agent-locking call inside the closure deadlocks.

Frame composition now: outer fingerprint ~18 µs (O(#messages) — `hash_content` samples len+head+tail, not bytes) + warm assemble ~13 µs + one miss render ~45 µs (the streamed message; grows with ITS length only) + visible copy ~15 µs ≈ **~90 µs vs 35–40 ms**. The 16ms poll / drain-then-paint batching (event-loop batching entry) is unchanged on top.

## Tool transcript UX (2026-11-14)

### UX-fundamentals audit pass (2026-12-21, user request) — 3 findings, 2 fixed + 1 accepted

Walked the main TUI through the real journeys (arrive empty → stream reasoning → content → tools → approve → error → interrupt → scroll) against the seven fundamentals, buffer-level `TestBackend` frames as the verification surface. Findings with receipts:

1. **feedback (High) — the busy phase lied during reasoning**: `ThinkingDelta` mapped to a bare `Refresh`, and `apply_stream_refresh` promoted any `chars>0` to "streaming" — on turn ≥2 the last ASSISTANT row is the previous turn's, so the whole reasoning phase showed `streaming · 500 chars` (a count that never grew) and clobbered the just-set `thinking…` phase from ToolEnd. Fix: `Agent::live_stream_phase()` derives the phase from the last UI row under the lock the Refresh handler already takes — `Some("thinking…")` for a Thinking last row, `Some("streaming")` only for a non-empty Assistant row, `None` preserves the Progress-set phase (tool runs, pre-token). The stale assistant count is zeroed while thinking — the live `[think]` row's `⋯ +N chars` marker is the single volume carrier there (one owner per fact). **The transition-table pin had the clobber as a row (`tool: read_file… + chars 10 → streaming`) — a test pinning buggy behavior is worse than no test; corrected the pin in the same commit.**
2. **consistency (Medium) — hint copy lagged the mechanism**: the idle status hint said "click/Ctrl+O tool detail" after the expand mechanism became row-generic (thinking rows included). Copy now says "expands detail"; pinned buffer-level (`draw_status_hint_names_both_expandable_row_kinds`) so copy can't drift behind mechanism again. This is also the discoverability answer for the live think row (which carries no per-frame hint by design — the idle hint teaches the mechanism).
3. **consistency (Medium) — animated dots fought the static ellipsis**: phase copy ends `…` and `busy_dots()` appends `.`/`..`/`...` → `thinking…….`. Fix: `busy_label` trims the trailing `…` — the animation owns the ellipsis, the copy owns the words.

Checked and found sound (no churn): keyboard-only completeness (approvals render `y/n/a`/`y/n` titles, scroll/expand/interrupt/quit all keyed), `/copy` takes the last assistant reply only (never reasoning), bell on Done/Failed, empty-state orientation, scroll window stability while streamed content grows. Deliberately not fixed: scroll offset renders in both the chat title (`↑N`) and the status hint (`↑N scrolled · End latest`) — two guaranteed-visible surfaces, low harm, and the previous redundancy audit chose them; revisit only with evidence of confusion.

### Thinking rows render compact (2026-12-21, user request: "thinking is quite verbose")

- **Why**: reasoning models (GLM 5.3, DeepSeek-R1, MiniMax-M1) stream thousands of chars of `reasoning_content` before any content — an uncapped `[think]` transcript row floods the screen and its per-frame re-render grows with the reasoning.
- **Contract** (`render_thinking_row`, `tui/ui/transcript.rs`): **live** (busy + last row + Thinking + not expanded) → newest ~320 **bytes** (char-snapped `tail_slice`, O(cap) per frame) under an exact `⋯ +N chars` marker; **collapsed** (default once the stream moves on) → ~240-char head excerpt + `⋯ +N chars — click or Ctrl+O to expand`; **expanded** → full text. Only the render is bounded — full text always lives in `ui_history` (session save, `/export`, ACP thought chunks unaffected).
- **Expand mechanism is row-generic now**: thinking rows joined the tool-block hit-span machinery — `expanded_rows`/`toggle_row_expand`/`expand_hit_spans`/`focus_expandable_idx`/`pick_visible_expandable` (renamed from `tool_*` — when a mechanism's domain grows, rename it in the same commit; compiler-verified, ~40 mechanical sites). `assemble_transcript` pushes spans for Thinking rows too.
- **fp interplay (the subtle part)**: the busy flip is NOT content, but it changes the render (tail ↔ collapsed) — so `transcript_fingerprint` hashes `busy_since.is_some()` AND `msg_fingerprint` takes a `live: bool` (busy && idx is last && Thinking). Without it the tail stuck forever after turn end. Rule: **a fingerprint must carry every render-relevant input, including state that lives outside the message**. Busy flips ≤2×/turn, so no rebuild storms.
- **`pending` is tool-block-only** (`pending_tool` slot in turn.rs) — don't reuse it as a "live streaming" signal for thinking rows; "live" there means busy + last row.
- Tests: collapse/hint, short-no-marker, live-tail↔collapse transitions, expanded-full, spans include thinking, busy-flip fp invalidation (6 new in `transcript.rs`).

- One `UiMessage::tool_result` per tool round-trip (`tool_call` metadata); legacy `→ name(...)` rows still render.
- Expand/collapse: `App.expanded_tools`, key `Ctrl+O` (bottom-visible tool) or mouse click on tool line span (`tool_hit_spans` updated each draw).
- `execute_tool` returns `ToolOutcome { body, file_diff }`; API history gets `body` only; UI may attach `FileDiffUi`.

## patch_file (2026-11-14)

- `patch_file`: `old_string` / `new_string` on existing files; unique match unless `replace_all`; same `FileDiffUi` path as `write_file` (`tools/fs.rs`).

## write_file diff (2026-11-14)

- Before write, read prior file text (if any); `tools/diff.rs` builds unified diff via `similar` (3-line context).
- New file: synthetic `--- /dev/null` / all `+` lines.
- Render: `tui/highlight/diff.rs` (+ green, − red, @@ blue); collapsed ~14 lines; theme `palette::DIFF_*`.
- Do not send full diff to the model (keeps context small).

## TUI rendering (2026-11-14)

- Markdown: `pulldown-cmark` in `tui/highlight/markdown.rs`; `mermaid` blocks → ASCII in `mermaid.rs`.
- Code fences: `syntect` (`base16-ocean.dark`), span-preserving wrap.
- Colors: single palette `tui/theme.rs` (Catppuccin-like).

## Provider fixtures (2026-11-14)

- Crate exposes `lib.rs`; binary is thin `main` → `freeloop::run()`.
- `tests/fixtures/*.json` + `.sse` — recorded OpenAI-shaped bodies; no live API in CI.
- `provider::replay_sse_body` replays `data: …` lines the same way as `post_chat_stream` line parsing.
- Extend fixtures when providers return new shapes (tool stream fragmentation, usage-only chunks).

## @ file mentions (2026-11-14)

- Composer: type `@relative/path` (no spaces in fragment); status bar lists matches; `Tab` completes unique or common prefix (`tui/mentions.rs`).
- `list_workdir_paths` walks workdir (cap 4000), skips `.git`, `target`, `node_modules`, `.cursor`.
- On send: `mentions::api_user_content` attaches file bodies to **API** user message only (12 KiB/file, 36 KiB total); transcript shows composer text unchanged.

## Agent module (2026-11-14)

- `src/agent/`: `mod.rs` (lifecycle), `turn.rs` (stream loop + `execute_one_tool_shared`), `approval.rs`, `prompt.rs`, `helpers.rs`, `tokens.rs`.
- Single turn loop `run_user_turn_shared` for TUI + `run_user_turn_headless` for exec/ACP via optional `ui_tx`.
- `approval.rs`: `resolve_shell_gate(..., None)` → `ShellGate::Denied` when `require_approval` (headless/ACP fail-closed); covered by `headless_resolve_denies_require_approval` tokio test.

## Markdown transcript (2026-11-14)

- `tui/highlight/markdown.rs`: all message bodies parsed; inline spans preserved through `wrap_styled_lines` (bold/italic/strike/link).
- Blockquotes: `▏` + muted; hard breaks flush paragraph.
- **GFM tables (pulldown-cmark 0.13)**: header cells live under `Tag::TableHead` **without** `TableRow` — collect row on `End(TableHead)`; body rows still use `TableRow`. Alignment rows filtered in `is_alignment_row`. Header rows rendered bold.
- `pad_display_cell`: truncate only when `n > width` (not `>=`) so exact-width cells don’t get ellipsized.

## Skills (2026-11-14)

- `skills/mod.rs`: roots = `~/.config/freeloop/skills`, `~/.cursor/skills`, `~/.cursor/skills-cursor`, `~/.claude/skills`, `~/.agents/skills`, `~/.pi/agent/skills`, `~/.codex/skills` + `[skills].paths`.
- OpenCode `freeloop import opencode` still links into `~/.config/freeloop/skills`; runtime scan picks them up without restart.
- System prompt: compact skill catalog + `rules/*.md` (skip `INDEX.md`). User invokes with `$skill-id`; API message gets `[skills]` blocks + existing `@` attachments (`skills::api_user_content` wraps `mentions::api_user_content`).
- Rescan on send, `/reload`, `/skills` via `App::refresh_skill_catalog`.

## Tier 4 UX / reliability (2026-11-15)

- `/compact`: `agent::compact_history` → `context::compact_tool_messages` keeps last **6** tool API bodies; older → `[compacted tool result…]`.
- `/undo`: `session/undo.rs` restores paths from last UI `file_diff` rows via `tools/backup::restore_from_backup` (`.freeloop/backups/*.bak`).
- `require_approval`: `shell_readonly::auto_approve_read_only` skips TUI/headless gate for heuristic read-only pipelines; `shell_deny` still blocks first.
- Tool args: `tools/json_repair.rs` — fences, brace slice, trailing commas before `parse` in `execute_tool`.
- Walk: `tools/gitignore.rs` loaded once per `walk::collect_files` (grep/glob respect `.gitignore` patterns; minimal glob).

## API context trimming (2026-11-15)

- `agent/context/` (`mod`/`wire`/`compact`/`tokens`) builds wire messages via `messages_for_request`: composer-only user rows in `api_history`; `@` / `$` expansions live in `active_user_expansion` for the **current turn only** (re-sent on each tool step until the assistant replies).
- Older user turns (and legacy sessions): attachment blocks stripped on send; note `[attachments omitted from history]`.
- Tool bodies to API capped at **6144** chars (`truncate_tool_api`); UI tool blocks may show up to **8000**.
- Session save / restore slims user messages with `slim_api_history_for_storage`.
- Skills system appendix: catalog **3500** chars, rules summary **4096** chars; shorter system prompt line.

## Token UX (2026-11-14)

- Per-turn `[sys]` lines: `send · ~N ctx` and model in/out from `agent/turn.rs` via `record_send_estimate` / `record_model_usage`.
- `/quiet` toggles `Agent.quiet_token_sys` (not persisted in session); header + `/context` still show usage.
- Render: `tui/highlight/sys.rs` — `▏ sys` bars; compact token/cwd styling; multi-line slash output with `/cmd` highlights.

## Export (2026-11-14)

- `/export` [path] → `session::export_ui_markdown`; default `freeloop-transcript.md` under workdir; `[sys]` omitted (same as session save filter).
- `session/export.rs` tests: markdown tool/diff sections; disk write; `resolve_work_output_path` rejects `..` escapes (same sandbox as file tools).

## Provider SSE fixtures (2026-11-14)

- Offline replay via `provider::replay_sse_body` in `tests/provider_fixtures.rs` + `tests/fixtures/*.sse`.
- To extend: save provider SSE verbatim, add a focused `replay_sse_body` assertion test (see module doc on `provider_fixtures.rs`).

## Session UI (2026-11-14)

- `session::conversation_ui_history` strips `UiRole::System` on save; `restore_session` filters on load — `[sys]` is live-transcript only, not conversation history on disk.

## Config reload (2026-11-14)

- `/reload` in TUI → `AppConfig::reload_shell_from_file()` + `Agent::set_shell_policy()` (refreshes system message).
- Before each user message send, `App::maybe_reload_shell` compares `config_file_mtime()` and applies `[shell]` when the file changed.
- Model, provider, base URL, and workdir still come from startup CLI/env (restart required).

## Docs sync tests (2026-11-14)

- `tests/docs_sync.rs` checks tool names in `schemas.rs` + SPEC/README, slash commands in `slash.rs` + SPEC, key module paths in ARCHITECTURE, AGENTS doc set.
- Extend `ARCHITECTURE_PATHS` when adding major modules; keeps the loop’s “docs are code” rule testable.

## Competitive intel (2026-11-15)

- Sibling repo `../craftine` (Rust TUI agent, ~39k lines) + its `minicode/` vendored reference surveyed; curated picks live in `TODO.md` "Competitive intel" section.
- Tier A shipped 2026-11-15 (queued input, interrupt keywords, `/cd`, fallback, `todo_write`, heal, `/editor`, skill `trigger`); remaining items in TODO.
- Reusable patterns: `Arc<dyn ModelClient>`/`ToolExecutor` mock injection for tool-loop tests without HTTP; drain-ready-events-then-paint-once event loop.

## Competitive intel round 9 (2026-12-18 — Claude Code, codex, pi, DSH)

- Full analysis + tiered backlog in `TODO.md` "Competitive intelligence round 9". Adoption candidate: **model identity in the system prompt** (pi v1.9.1 evidence: Qwen4 35B skipped reasoning ~half of turns without it; freeloop's weak-model escalation makes the label per-turn, `src/agent/prompt.rs::system_prompt` gains a model param). `/review` **verified already shipping** (2026-12-04, session-diff review via carried built-in) — the audit initially mis-flagged it as a gap; check `BUILTINS` before proposing CC-analog commands. Other CC signals filed as non-goals or Tier-B audits.
- **Verified-equivalent sweeps** (no action needed, re-check after refactors): MCP dead-server respawn (`mcp/mod.rs` `dead_server_drops_and_respawns`, codex 0.179 parity); HTTP connection reuse (`provider.rs` holds one `reqwest::Client` field); interrupt-vs-reject semantics (interrupted stubs ≠ approval-rejection text); project MCP trust ([mcp.*] applies only in trusted dirs — Claude Code's pending-approval queue covers the same hole differently).
- **Audit classes learned from competitor bugs**: (1) compaction must not re-append growing tool-call lists per compaction — Claude Code shipped a GB-transcript fix for exactly this; pin freeloop's mechanical compaction flatness with a test. (2) Privilege escalation requires a *fresh* approval — codex requires separate approval to retry a command outside the sandbox; applies if freeloop ever adds sandbox-escalation flows.
- **DeepSeek Harness (dsh, 297k★)** = "everything is a plugin" over Cordis (model adapter/tools/session log/agent loop all replaceable; profiles = ordered bundle compositions; durable session events vs live extension events). Read as the boundary marker: extension economy beyond `add` + config-declared MCP/LSP stays a non-goal; the durable-vs-live event split already maps to freeloop session-JSON vs in-memory `AgentEvent`. No terminal agent ships named "harness" alone — the name is either dsh or the category pi self-describes as.

## Busy input queue (2026-11-15)

- `App.queued: VecDeque<String>` holds lines submitted while `RunState::Busy`; `tui/run/mod.rs::pump_queued` pops one per turn end (Done/Failed/Interrupted) and re-enters `submit_line` so slash commands still work on queued lines.
- Interrupt keywords (`stop`/`wait`/`halt`, `is_interrupt_keyword`) are intercepted in `handle_key` *before* queueing — they set `cancel_tx` like Esc.
- Gotcha: special `KeyCode::Char` modifier arms (e.g. `Ctrl+O` tool-toggle) must sit *before* the generic `Char(c)` editing arm or they're unreachable. Plain letter keys on empty input that toggle UI state (the old `o` binding) swallow the first character of a typed message — bind modifier variants instead.

## Heal loop (2026-11-15)

- `agent::turn` heal stage (`heal_plan`/`heal_record`) runs `[shell].test_command` via `sh -c` after successful write/edit tool results only (`HEAL_TOOLS`; skips `error:` bodies and the `heal_steps` cap).
- Failures are pushed to `api_history` as a synthetic `[heal]` user message (truncated via `context::truncate_tool_api`) so the model fixes them next step — success only adds an ephemeral `[sys]` line.
- `Agent.heal_ran` counts per-turn runs; reset in `run_user_turn*` entry. Config: `test_command`, `heal_steps` (default 3) under `[shell]`.

## Fallback model (2026-11-15)

- `Agent.fallback_client` (same `LlmClient`, different model) built from `--fallback-model` / `fallback_model` config; `fetch_model_message` retries the whole step once on `Err`, swapping `request.model`.
- Retry is per-step, not per-token — a mid-stream failure replays the step's request.

## `/cd` workdir switch (2026-11-15)

- `/cd` arm in `run_slash` (`resolve_cd_target` handles `~`, `~/x`, absolute, relative): saves the session under the *old* workdir hash first, then re-anchors `app.config.workdir` + `Agent::set_workdir` (rebuilds system prompt). Session file follows the new workdir on next save.

## Project slash commands (2026-11-15)

- `src/commands.rs` loads `.claude/commands/*.md` (Claude Code layout): filename stem = `/name`, `description:` frontmatter for hints, body → model prompt (`commands::expand` appends args). Scans project dir **plus `~/.claude/commands/`** (user-global) — project shadows user on name collision. `commands::load_from(workdir, home)` is the home-parametrized inner — tests must use it, not `load`, or they read the real `$HOME`.
- **Claude Code carries** (2026-11-16): user-global commands (`commands::load_from`), global memory `~/.claude/CLAUDE.md` + `~/.config/freeloop/AGENTS.md` appended **after** project files in `workdir_context` (project wins the shared 12 KiB budget), and `permissions.allow` `Bash(x:*)` → `ModelProfile.shell_allowlist` → `[shell].allowlist` at migrate. `deny`/`ask`/non-Bash rules are **skipped deliberately** — freeloop has no deny-list config and carrying a partial security semantic silently is worse than none. Same parametrized-home testability pattern: `load_workdir_context_for(workdir, home)`.
- Dispatch lives in `slash.rs` `other` arm → `SlashAction::Prompt`; `input.rs::kick_turn` is the shared send tail (reload/refresh/hint/busy/kick). Composer history stores the typed `/name args`, not the expanded body.
- Built-ins win collisions — `COMMANDS` match runs first; dedup filter in `tab_complete`/`slash_command_hint` keeps colliding names out.
- Rescan points: `App::refresh_skill_catalog` (each send, `/cd`, `/reload`) + `other` arm itself (so a file added mid-session works immediately).

## Context budget (2026-11-15)

- Latency leak found: `api_history` had no cap — resent every request ×16 steps/turn. Biggest offender was assistant `tool_calls[].function.arguments` (full `write_file`/`multi_edit` bodies), never truncated — tool *result* capping alone doesn't bound the wire.
- `context::compact_tool_call_args` stubs args >512 chars to `"{}"` (stays valid JSON) outside the same `keep_recent=6` tool window as `compact_tool_messages`. `/compact` runs both.
- `Agent::auto_compact_context` runs inside `build_chat_request` (per step): ≥32k est → stub tool bodies+args; ≥64k est → `drop_oldest_turn` prunes whole user turns at `User` boundaries (never splits tool_call/tool pairs, refuses to eat the in-flight turn).
- `build_chat_request` is `&mut self` for this — `run_user_turn_shared` locks the mutex for request build anyway.
- Thresholds are `chars/4` estimate, not real tokenizers — cheap and close enough.
- **Two-layer context model**: `messages_for_api` bounds the *wire* copy — last **12** user turns (`MAX_RESENT_TURNS`) then `drop_oldest_turn` until ≤ **48k est** (`WIRE_BUDGET_TOKENS`); `api_history` is never trimmed there so `/rewind` + session save keep everything. `auto_compact_context` shrinks *stored* history (stub 32k / drop 64k) and must measure `api_history` **raw** — `refresh_context_estimate` reports the wire view, so tests asserting raw size need `estimate_context_tokens(&agent.api_history)` directly.
- Wire-window transparency: one-shot `[sys]` via `wire_window_noted` flag (reset in `clear_conversation`); `/context` leads with `wire: X of Y turns` — windowing is visible, not silent.

- **Weak-model routing** (craftine pattern, adapted): `Agent.weak_model` + `weak_active` (reset per `begin_user_turn`); `build_chat_request` picks `weak_model` while `weak_active`; `escalate_from_weak(&calls)` flips to primary when a step's tool_calls include `write_file`/`patch_file`/`multi_edit`/`run_command` — the weak-decided write still executes, only later reasoning escalates. Same-provider model-name swap (no provider split — all freeloop providers are OpenAI-compatible). Included in the `.freeloop/config.toml` safe subset.

- **Tool body rendering**: shell output is literal text — render via `highlight::render_pre_body` (plain wrap + `strip_ansi`), never markdown (mangles `#`/`|`/`---`/backticks). `tools::shell::strip_ansi` also runs at capture → ANSI junk never reaches API history (token savings). When inserting a `#[test]` before an existing test fn, keep the attribute on BOTH.
- **Live tool rows**: `UiMessage.pending` (`#[serde(default, skip_serializing_if=is_false)]`) + `Agent.pending_tool = (ui_idx, Instant)` — pushed at ToolStart, replaced **in place** by `record_tool_denial`/`record_tool_outcome` (keeps `expanded_tools` idx stable). Three unstick paths needed: normal replace, `finish_user_turn_api` sweep (interrupt/error → `(interrupted)` + elapsed), `restore_session` sweep (crash mid-tool would restore `◌` forever). `elapsed_ms` renders via `chat::fmt_elapsed`; `turn_started` feeds the `· Ns` close-line suffix.
- **`ModelClient` seam** (`provider.rs`): object-safe trait (`model()` + `send(request, on_delta, cancel) -> BoxFuture<Result<ModelReply>>`) — hand-rolled `Pin<Box<dyn Future>>`, no `async-trait` dep. `Agent::new`/`set_fallback_client` take `impl ModelClient + 'static` and wrap in `Arc<dyn>` — call sites unchanged, tests inject `MockModel` (canned FIFO replies + `requests` log). SSE→non-stream fallback lives inside `LlmClient::send`; UI wiring (`ModelWait`, `append_assistant_delta`) stays in `turn.rs`. Interrupt sentinel `provider::INTERRUPTED` shared by stream.rs/turn.rs/events.rs — check via `provider::is_interrupted`. `on_delta` needs `+ Send` (future is awaited under tokio tasks); `FnMut(ObserveEvent)` params need `+ Send` too; no-op test observers pass `&mut |_| {}` inline so closure inference picks the HRTB.

## Context module extraction (2026-11-15)

- `agent/context.rs` → `agent/context/` domain module: `wire.rs` (request window: `MAX_RESENT_TURNS=12`, `WIRE_BUDGET_TOKENS=48k`), `compact.rs` (stored-history stubs/drops: `TOOL_API_MAX=6144`, `COMPACT_KEEP_TOOLS=6`), `tokens.rs` (chars/4 estimate, `TokenStats`, breakdown/top/usage lines), `mod.rs` (re-exports + `Agent` context-policy methods + thresholds `AUTO_COMPACT_TOKENS=32k`, `HISTORY_HARD_CAP_TOKENS=64k` — lifted to module consts so `/context`'s `limits:` line can't drift).
- Thresholds live as named consts next to the policy that uses them; `/context` renders `limits:` from the same consts — never hardcode the numbers in display strings.
- `tests/support/mod.rs` — shared `TcpListener` mock (`serve_bodies`) captures raw request bodies; `tests/context_budget.rs` asserts the *wire* payload (12-user-turn cap, `"{}"` arg stubs, `[compacted tool result]` markers), `tests/approval_turn.rs` uses it for the mutex-free approval regression. Reuse it for any test needing real `LlmClient` traffic.
- Full policy spec: `docs/context.md` (linked from README + SPEC `/context` row).

## Session rewind + atomic save (2026-11-15)

- `/rewind n` → `Agent::rewind_turns`: truncate `api_history`/`ui_history` at the nth-from-last `User` index (clamps to first user when fewer turns exist). Truncating at a `User` boundary removes whole turns — same protocol-safety rule as `drop_oldest_turn` (never split tool_call pairs).
- Session `save` writes `<hash>.json.tmp` then `fs::rename` — same-dir rename is atomic; a crash mid-write can't leave truncated JSON. Orphaned `.tmp` after a crash is ignored by `load` (only reads `.json`).
- Rewind also clears `active_user_expansion` — a rewound turn must not carry stale `@`/`$` attach state.
- **Escape-strip coverage**: `tools::shell::strip_ansi` handles CSI + OSC (52 clipboard/title) + two-char escapes — but only paths that CALL it are safe. Sweep found 3 render paths passing untrusted strings raw: `render_message_body` (model text), `render_unified_diff` (file bytes), `truncate_inline` + `fd.path` headers (model-generated args/paths — escapes mid-token survive `split_whitespace`). Heuristic: every `Span::styled`/text reaching the terminal from model/file/session sources must pass through strip. `render_result_body`/`render_pre_body`/`render_file_result_body` already strip.
- **Secret-bearing writes are 0o600**: `config::write_private_file` (`mode(0o600)` at create + `set_permissions` to normalize existing permissive files — `OpenOptions::mode` is create-only). Used by `save_tui_theme`, `migrate`, `import opencode` (incl. `opencode-import.toml`), `mcp.json`. `fs::write` on a keys file = umask 0o644 leak.
- **Index-keyed state vs truncation**: any `HashSet<usize>`/index into `ui_history` must be pruned on shrink — `/rewind` retains `expanded_tools` to `i < len` (prefix stays valid: rewind truncates the tail only; `/clear` resets the whole set). Sweep heuristic: for every `Vec` the UI indexes into, check every mutation site (truncate/clear/restore) against every index-keyed field.

## Shell audit log (2026-11-15)

- `src/audit.rs::log_shell` appends `{ts, tool, command, decision, result}` JSONL to `.freeloop/audit.log` — command redacted via `redact_secrets`, `result` is `result_head` (first nonblank line, 160 chars) not full output.
- Decision labels derive in `execute_one_tool_shared` from `needs_interactive_approval` + gate outcome: `auto` / `approved` / `approved_bypass` / `denied` / `denied_headless`.
- Best-effort semantics: `create_dir_all`/`OpenOptions` errors swallowed — audit failure must never break a tool call.

## Prompt-injection scan (2026-11-15)

- `tools/injection.rs::detect` — lowercase substring match against craftine's curated pattern list (low-FP by design; docs about injection will flag, that's fine — warning not block).
- The flag goes **into** `api_history` (prepended `[warning: …]` prefix in `execute_one_tool_shared`) so the model sees it inline, plus an ephemeral `[sys]` line. Scanning UI-only would leave the model blind.
- Scan points: `execute_one_tool_shared` api push (all tools) + heal-loop `[heal]` output (`heal_record`) — any path where external text enters API history needs it.

## Token transparency (2026-11-15)

- Three visibility layers: **header** (always-on `N msg · ~est · session · last in+out`), **`[sys]` lines** (`send · ~N`, per-step `model · in+out`, turn-close `turn · N calls · in+out` — all gated by `/quiet`), **`/context`** (per-role breakdown `sys/user/asst/tool-out/call-args` + top-3 heaviest messages `role #idx ~tok` + turn usage). `/status` shares the tokens line via `context_details`.
- `TokenStats` carries `last_*` (real API), `session_*` (cumulative real), `turn_*` (reset in `begin_user_turn`, accumulated in `apply_usage` — `turn_calls` counts every model call incl. no-usage ones). New fields need `#[serde(default)]` — TokenStats lives in session JSON.
- Estimate is `chars/4` and self-consistent; comparing `est` vs `last_prompt` (real) in `/context` shows drift without a tokenizer dep.

## Agent-mutex discipline / approval deadlock fix (2026-11-15)

- **Audit found**: `run_user_turn_shared` held the `tokio::Mutex<Agent>` guard across `handle_model_message().await`, which contained (a) the approval oneshot wait → **deterministic TUI deadlock** (draw needs `blocking_lock`, which blocks until the mutex frees — the prompt could never render, approval was never functional in the TUI), and (b) synchronous subprocess exec (`run_command`, heal's 120s `run_command`) → full UI freeze per command.
- **Fix**: split `handle_model_message` into sync record helpers (`record_tool_call_step`, `finish_text_turn`, `record_tool_denial`, `record_tool_outcome`, `heal_plan`/`heal_record`). `run_user_turn_shared` now: resolves `resolve_shell_approvals` **before** locking, then `execute_one_tool_shared` locks only for record sections and runs `execute_tool`/heal via `tokio::task::spawn_blocking` with the mutex free.
- **Rule**: never await UI-bound oneshots or run subprocesses while holding `tokio::Mutex<Agent>` — the TUI thread needs `blocking_lock` every frame. Regression test: `tests/approval_turn.rs` asserts `agent.try_lock().is_ok()` inside the approval responder (mock `TcpListener` serving SSE bodies).
- `ui_history` now capped at `MAX_UI_MESSAGES = 500` (`helpers::trim_ui_history` at turn end + session restore) — was unbounded, persisted in session JSON and rebuilt per frame.

## Single turn loop (2026-11-15)

- After the deadlock fix there were two parallel loops (`run_user_turn_shared` Arc<Mutex> + `drive_turn_loop` `&mut self`) duplicating the whole gate→exec→record→heal orchestration — a drift hazard (the deadlock itself came from them diverging). Ponytail pass deleted the `&mut self` path entirely: `run_user_turn`, `run_user_turn_observed`, `drive_turn_loop`, `handle_model_message`, sync `execute_one_tool_shared` (~160 lines) are gone.
- Single entry: `run_user_turn_shared(agent, text, on, cancel, ui_tx)`; ACP may use `run_user_turn_shared_with_ask(..., ask_tx, ...)` so `ask_user` has a protocol channel without making shell approvals interactive. `run_user_turn_headless` wraps the shared path for exec and unsupported ACP clients (`ui_tx: None`, `ask_tx: None`).
- Bonus fix found while building: `acp/mod.rs` had a `#[cfg(not(acp-v2))]` arm matching `AcpProtocol::V2` — a variant that doesn't exist without the feature, so `--features acp` alone never compiled. Dead arm deleted.

## Approval batching (2026-11-15)

- `resolve_shell_approvals` pre-scans a step's `tool_calls` **before** the exec loop: collects every `run_command` needing `needs_interactive_approval`, sends ONE `CommandApproval { commands: Vec<String>, reply }`. Verdict is all-or-nothing for the step — `Ok(None)` = nothing needed approval OR headless (denial wording picked by `ui_tx.is_none()` in the gate).
- `resolve_shell_gate` is **sync** — the only `.await` in the approval path is the batch oneshot in `run_user_turn_shared`. Per-call gate just maps `verdict: Option<bool>` → Run/Denied; `Some(true)` + allowlist-blocked → `bypass_allowlist`.
- Audit decisions (`auto`/`approved`/`approved_bypass`/`denied`/`denied_headless`) unchanged — batch approval still reads as `approved*` per call.
- Input-area banner: fixed 5-row block → cap display at 3 command lines + `… +n more`.

## Per-project config overlay (2026-11-15)

- `<workdir>/.freeloop/config.toml` reuses `FileConfig`; applied via `file::shell_from_files` + model/fallback precedence (CLI > project > global). Project `[shell]` replaces global wholesale — `allowlist` is `Vec` not `Option`, so presence-vs-empty can't be distinguished; whole-section replace avoids that ambiguity.
- **Security**: `provider`, `base_url`, `keys`, `workdir` are parsed but never applied — a hostile repo file must not redirect API calls or inject keys. AGENTS.md remains a bigger injection surface regardless; this keeps config from adding another.
- mtime watching: `App::watched_config_mtime` = max(global, project) — project file create/delete both trigger the auto `[shell]` reload before send; `/cd` + `/reload` re-sync `agent.heal` via `sync_heal` (latent gap: `/reload` previously never refreshed heal).

## Mouse reporting vs native copy (2026-11-15)

- Crossterm `EnableMouseCapture` = `?1000h;?1002h;?1006h` — `?1002` drag reporting is what kills terminal drag-select (the app eats every drag, copy impossible). freeloop never uses `Drag`/`Moved`/`Up` events, so it writes **`tui::{MOUSE_ON,MOUSE_OFF}`** (`?1000h;?1006h` only) directly instead — clicks + wheel still reported, drags fall back to native selection (Cmd+C copy). Do NOT "fix" back to `EnableMouseCapture`.
- Applied in `run/mod.rs` (enter/exit) and `editor.rs` (suspend/resume for `$EDITOR`); `MOUSE_OFF` also clears `?1002` in case a prior session leaked it.
- Paste path is separate and already worked: `EnableBracketedPaste` → `Event::Paste` → composer `insert_text`.

## TUI header/status signals (2026-11-15)

- `tui::info::git_branch_label(dir)` reads `.git/HEAD` directly — worktree-safe (`.git` file → `gitdir:` path, absolute or relative) and detached-HEAD → 7-char sha. Never spawn `git` per frame; cache in `App.git_branch`, refresh only on `/cd`.
- `config::model_context_window(model)` — static prefix table (longest match): glm-4.6/M2.1 → 204_800, kimi-k2-0905 → 262_144, glm-4.5/kimi-k2-0711 → 131_072, unknown → `None`. Fed to `context_usage_text` → `ctx est (N%)`; `None` omits the `%` rather than guessing.
- Status line when `app.scroll > 0`: `↑N scrolled · End latest` — the affordance appears only when needed.

## Mermaid ASCII layout (2026-11-15)

- `tui/highlight/mermaid.rs` renders real diagrams: Kahn longest-path ranks → layers, barycenter ordering, `Canvas` char grid. Key invariant: `put_line` never writes into `blocked` (box) cells — edges pass *behind* boxes; `junction()` merges overlapping line cells into `┬`/`├`/`┼` from a neighbor bitmask.
- **Render-cache pattern**: `draw_transcript` fingerprints (DefaultHasher: width + order-independent XOR of `expanded_tools` + discriminant/content/pending/elapsed_ms/tool_call/file_diff per message) → `app.transcript_cache`. Hash **full content bytes**, not len — a same-length in-place edit would otherwise serve a stale frame. Cache lives on `App` (`TranscriptCache` alias — tuple hits clippy::type_complexity); hit path still clones the Vec (memcpy vs re-parse). Invalidation-by-hash beats tracking dirty flags across every mutation site.
- **Secrets-to-disk audit class**: redaction must cover every field of a logged record — `log_shell` redacted `command` but wrote `result` (first result line) raw; `env`-style output → disk leak. Sweep: `grep` for `fs::write|writeln` of tool-derived text into workdir/user dirs. Companion: `.freeloop/` machine state gets `.gitignore` via `ensure_freeloop_dir` (exists-check, never clobbers).
- **Read-before-cap audit class**: `fs::read_to_string`/`fs::read` then `&s[..cap]` bounds the *content*, not the *read* — `tools::read_to_string_capped(path, 256KiB)` (`File::open`+`take`, `from_utf8_lossy` handles a mid-UTF8 cut) applied at workdir_context push_section, skills SKILL.md, skills rules loader, `.gitignore`, and `.claude/commands/*.md`. **The tool layer is the worst variant** — the model picks the path: `read_file` uses `File::take(max)` + `metadata` for the size note; `patch_file`/`write_file` bound prior-content reads at `WRITE_PRIOR_MAX` (1 MiB — patch refuses past it since it must match real content, write proceeds sans backup/diff with a summary note); `grep` fallback reads `MAX+1` bytes then binary-checks the slice; `@`-mentions use `metadata`+`take(cap)`. Provider success bodies are bounded too (`http::response_body` 16 MiB — `error_body_capped` already covered failures). Own-dir files (`~/.config/freeloop` sessions/config) exempt — they're freeloop' own data, needed whole. Rule: **any read of a path the model or workdir controls must bound at the source** — audit bare `fs::read`/`read_to_string` outside `~/.config` first in every sweep.
- **Cancellation-reach audit class**: `spawn_blocking` is unabortable — checking cancel only between steps means a `sleep 600` ignores Esc until timeout. Fix: thread `Option<&watch::Receiver<bool>>` through `execute_tool` → `run_command` poll loop → `kill_process_tree` + bail. `Receiver` clones into the `'static` closure (`Some(&rx)`), headless passes `None`. Any future blocking tool loop must take the same param.
- **Pipe-deadlock audit class**: *never read child pipes only after `try_wait` exit* — a child emitting >64 KiB OS pipe buffer blocks on write and never exits → full-timeout kill instead of prompt return. Fix pattern (`tools::shell::drain_stream`): reader thread consumes the whole stream, retains ≤cap, discards the rest; main thread polls `try_wait`+deadline then joins. Same applies to `Command::output()` (buffers unbounded + no timeout) — `grep`'s rg spawn now pipes+drains with a 60s deadline. Reader threads must drain-to-EOF, not stop at cap (stopping = same deadlock).
- **Cleanup/bounds audit class**: `?` between resource-acquire and release leaks (`run_editor_on_tempfile` tempfile on spawn error — fix: run→capture result→cleanup→return result, never `?` mid-cleanup). Buffers fed by external streams need a no-delimiter cap (`take_completed_lines`: >1 MiB without `\n` → bail). `drain(..=nl)` beats `buf = buf[nl+1..].to_string()` (remainder copy per line).
- **Process-lifecycle audit class**: `Child::kill()` ≠ cleanup — it signals only the direct child and drop doesn't reap (zombie until parent exit). `run_command` timeout now: spawn `sh` with `process_group(0)` (own pg leader) → `kill -KILL -- -pgid` (POSIX requires `--` before negative pid) kills the whole tree → `wait()` reaps. Observable test: `(sleep 1; touch marker) & sleep 30` at 1s timeout → marker must never appear.
- **Unbounded-growth audit class**: sweep = `OpenOptions::append` / `fs::write` into per-workdir dirs with no cap — found `audit.log` (rotates to `.1` at 256 KiB) and `.freeloop/backups/` (pruned to newest 256 via `prune_backups` after `snapshot_prior`; ts parsed from `{safe}.{ts}.bak` name). Rule: *anything the agent writes into the user's workdir must have a retention bound* — session JSON under `~/.config` is exempt (that's freeloop' own dir, and it's the transcript record). If the filename timestamp is also the retention ordering key, it must be unique and monotonic: whole-second timestamps tied in burst writes and made pruning order filesystem-dependent; `backup_timestamp` now uses wall-clock nanoseconds with a process-local monotonic lower bound.
- **Bounded-*copy* variant**: the bounded-reads rule extends to `fs::copy` of config-declared paths — `opencode assets` imported `instructions`/`hooks.json` paths with no size check (a repo `opencode.json` can declare a huge file → fills `~/.config` disk). `copy_bounded` caps at 1 MiB and returns `bool` so INDEX/`found` stay honest. Same fix class: `load_jsonc` reads project `opencode.json` → `read_to_string_capped`. Sweep pattern: trust-boundary crossing points (project file → global state) audit *both* directions — reads AND copies.
- **Config writes in unit tests**: handler code that persists to `~/.config/freeloop/config.toml` must gate the write on `cfg!(test)` — in-process tests share the dev's real HOME, so a `/model` pick test would clobber the user's actual selection. Keep the file logic path-injectable (`save_*_to(path, …)`) for unit coverage; integration binaries (non-test build) persist for real. `edit_config_at` is the shared read-merge-write — new config writers go through it (preserves `[keys]`/`[tui]` + `write_private_file` perms).
- **pi (badlogic pi-mono) architecture facts** (intel round 5, 2026-11-19): session = **tree of parent-linked JSONL entries**, "current entry" pointer marks the active branch — rewind moves a pointer (non-destructive), continuing earlier forks a branch in-file; **steering vs follow-up**: queued input enters at the next tool-step boundary mid-run, follow-ups after run end; **abort returns queued messages to the editor** (adopted); **trust resolved before project settings/resources load**; kernel+resources seam (tools/skills/templates/themes) as the lean-extensibility answer — our MCP/skills/commands/themes is the same shape without a JS runtime. Deliberate non-adoptions noted in TODO.
- **Tool result highlighting**: `transcript::render_result_body` routes `read_file` results through `highlight::render_file_result_body` (syntect, ANSI-stripped — file bytes are untrusted, ESC would inject terminal control) keyed on `file_result_lang` = extension from `tc.arguments` JSON `path`. Everything else stays `render_pre_body` (literal — never markdown-parse tool output). Write/patch results unaffected (they render via `file_diff` + `render_unified_diff`).
- **Gotcha**: `wrap_plain_lines`/`wrap_styled_lines` word-wrap via `split_whitespace` — they destroy indentation, tabs, and ASCII-art spacing. Anything whitespace-significant goes through `wrap_code_lines` (verbatim, char-boundary hard-wrap): code fences, `render_pre_body` tool output, unified diffs, mermaid diagram/source rows. `wrap_plain_lines` remains correct only for prose (message fallback, `[sys]` notices). Audit: `grep -rn "wrap_plain_lines" src/tui/highlight/` — every hit must be a prose path.
- Panel styling: `Canvas.kind` grid (0=edge, 1=box border, 2=box label) survives layout → `segment_row` splits each row into styled spans over the `code_bg`/`inline_code_bg`/`muted`/`text` ladder, padded to a solid rectangle. Reuses existing palette colors — no new theme fields.
- Fallbacks → flat edge list: cycles (Kahn leaves nodes unprocessed), `BT`/`RL` directions, `width < 24` or canvas > width, >48 nodes. `flowchart`/`graph` default to TD when no direction keyword.

## Release footprint (2026-11-15)

- `[profile.release]` had **no** LTO/strip — adding `lto = true` + `codegen-units = 1` + `strip = "symbols"` cut the binary ~32%: default 11M→7.4M, `--no-default-features` 8.1M→5.6M, `--features full` →9.0M. `panic = "abort"` was skipped on purpose — the TUI installs a panic hook to restore the terminal, and abort kills unwinding before the hook path runs. `opt-level = "z"` also skipped — trades render/regex speed for a marginal size win.

## TUI terminal integration (2026-11-15)

- **OSC title**: `\x1b]2;…\x07` in `tui::title_escape` — compare with last emitted, write only on change (once per loop pass is enough; events that flip state always pass through the same loop). Clear with an empty title on exit so the shell takes over. Always strip control chars from user-influenced pieces (dir/branch names) — a `\x1b` or `\x07` in a branch name would break the escape or inject sequences.
- **Event-loop batching (verified, don't regress)**: `tui/run` draws once at loop top, drains `rx.try_recv()` in batches, and `redraw_immediately` continues the loop without polling input while events are queued — streamed deltas get one paint per wakeup, not per delta. If this pattern is ever refactored, keep the drain-then-paint ordering.
- **Composer history nav**: `Composer.draft` snapshots in-progress input on first Ctrl+P and `recall_newer` returns it at the newest end — don't regress to replacing input in place (opencode's "dirty composer" bug class).

## Session change review (2026-11-15, aider intel)

- `/diff` replays **stored `FileDiffUi`s** as tool rows instead of recomputing diffs — the write-time diff is already the source of truth, zero fs reads, and the existing tool-row renderer (collapse/preview/color) does all the display work. When a review-style command needs data that was already rendered once, prefer replaying stored UI data over recomputing from disk (backups are for *restore*, not display).
- New slash command checklist: `COMMANDS` entry → handler arm → `docs_sync::SLASH` → SPEC table + ARCH slash row + README enumeration. The suite fails on any miss.

## Coverage-driven testing (2026-11-16)

- **`cargo llvm-cov --summary-only`** = the real per-file number; `--lib` alone undercounts (integration tests add ~4%). Rank by *missed lines*, not %. First pass: 68.6%→73.9%.
- **Ratatui `TestBackend`** makes draw paths testable without a pty: `Terminal::new(TestBackend::new(w,h))` → `term.draw(|f| draw(f, &mut app, &agent))` → scan `buffer()[(x,y)].symbol()` into a string, assert substrings. One smoke test covers header+transcript+chrome at once.
- **Border-eats-a-row bug class**: `Paragraph::new(text).block(Block::borders(BOTTOM))` in a `Length(n)` area renders only n−1 text rows — the border row comes out of the same allocation. It silently clipped `header_lines[1]` for months; string-builder unit tests can't see it, only a rendered frame can. When a widget has borders, always `+1..+2` the constraint.
- Fixture pattern for TUI tests: `App::new(AppConfig{...})` + `Agent::new(LlmClient::new("http://127.0.0.1",...))` + `run_slash`/`draw` directly — no network ever contacted.
- Temp dirs: `std::env::temp_dir() + pid`, `create_dir_all` first, `remove_dir_all` at end (no tempfile dep, by convention).

## Latent bugs found by coverage tests (2026-11-16)

- **Cross-canonicalization**: any `canonicalize()` on one side of a `starts_with`/strip comparison while the other stays literal breaks on macOS (`/var`→`/private/var`) — grep scanned 0 files under `path=` when workdir was non-canonical. Rule: canonicalize once at the API boundary (`grep()`), same as `validate_work_path` does internally.
- **Token misalignment after peeling**: `shell_readonly` peeled `KEY=val` env prefixes into `s` but classified git/cargo/find on the original `segment` — `tokens[1]` was the env pair, so `FOO=bar git status` was rejected while `FOO=bar ls` passed. When a parser produces a normalized remainder, downstream classification must use *it*.
- **Cap-eviction ordering**: `skills::load` scanned ambient roots first, so a machine with ≥64 skills silently dropped `extra_paths`. Declared/configured sources should be scanned before ambient discovery — order *is* precedence here (`or_insert` keeps the first).
- Test-writing uncovered these precisely because the paths had never executed — good tests assert behavior, then investigate surprises rather than fitting expectations.

## Patterns to harvest next

- Tool-call JSON differences between GLM / Kimi / MiniMax
- Assistant messages with empty `content` but populated `tool_calls`
- Error body shapes (`ApiErrorBody` vs raw HTML)
- `agent-client-protocol-schema` 1.18 blocked on `agent-client-protocol` 5.2 pin to 1.17
## Mid-session model switch + cli e2e (2026-11-16)

- **`/model` swaps the whole client, not a field**: `Agent.client` is `Arc<dyn ModelClient>` — `set_client(new LlmClient)` replaces it (mirrors `set_fallback_client`); header + context % read `client.model()` at render so nothing else needs syncing. `AppConfig` in `App` is the source of base_url/api_key for the rebuild — the agent doesn't store them.
- **Provider switch re-resolves the key** via `AppConfig::resolve_runtime_api_key` (global file + env, no CLI flags — flags only applied at startup); fails fast naming the missing env var rather than half-switching. Same-provider switch keeps custom `--base-url` + session key.
- **Path-seam for HOME-bound code**: `session::load/save/remove` hardcode `session_path()`; splitting each into a pub wrapper + private `load_file(path, workdir)` / `save_to(agent, workdir, path)` / `remove_file(path)` made every reject branch (version, workdir mismatch, empty history, malformed) unit-testable in temp dirs — 6-line cost, 41%→90% coverage.
- **Spawned-binary tests cover what unit tests can't**: anything touching `config_path()`/`HOME` (opencode import orchestrator, migrate, exec) goes in `tests/cli.rs` with isolated `HOME` + cleared key env vars (`run_isolated`). `env!("CARGO_BIN_EXE_freeloop")` gives the built binary; support mock serves SSE.
- llvm-cov after pass 3: 79.4% total. Still thin: `tui/run/mod` (pty event loop, ~25%), `migrate/` (mostly spawnable paths), `acp/` (feature-gated, needs protocol frames).

## Coverage pass 4 findings (2026-11-16)

- **Substring `replace` without segment awareness**: `base.replace("/anthropic", "/api/paas/v4")` on `https://api.z.ai/api/anthropic` produced `…/api/api/paas/v4` — the anchor matched mid-path. Handle the longer segment first (`/api/anthropic` → `/api/paas/v4`) or use `strip_suffix`. Latent until `migrate/profile.rs` got tests.
- **`app.scroll` is distance-from-bottom**: `scroll_up` *adds*, `scroll_down` subtracts, `scroll_to_top` = `u16::MAX` (draw clamps), `scroll_to_bottom` = 0 + `pin_bottom`. Don't assume top=0 when writing tests.
- **Synthetic `crossterm::event::Event`s make the whole keymap testable** without a pty: `Event::Key(KeyEvent::new(code, mods))`, `Event::Paste`, `Event::Mouse(MouseEvent{kind,column,row,modifiers})` → `handle_key`/`handle_crossterm_event` + channel assertions (`oneshot` for approvals, `watch` for interrupt, `mpsc` for kicks).
- **`Agent::from_config(cfg, workdir)`** is the shared client bootstrap (primary + fallback + weak). TUI `run` and ACP `make_agent` both call it — don't re-add inline `LlmClient` wiring in a third caller.
- Env-dependent assertions (real API keys may exist on a dev box): assert the *contract*, not the branch — `Ok(key)` nonempty OR `Err` names the env var; never `env::remove_var` in parallel tests (races).
- llvm-cov note: `--summary-only` prints three `(total missed %)` triplets — lines coverage is the *third* ($8/$9/$10 when awk-split).

## Coverage pass 5 findings (2026-11-16)

- **`run_slash` rescans `.claude/commands/` on every unknown `/name`** (`other` arm reloads `app.commands` from disk) — injecting `app.commands` in a test is silently overwritten. Write a real `.claude/commands/<name>.md` into the fixture workdir instead. `expand` = body + "\n\n" + args; `SlashAction::Prompt` flows to `submit_line` → `kick_turn` (composer commits the *typed* line, model gets the *expanded* body).
- `tui/slash.rs` 61%→86% via the `fixture::build` pattern for every handler; remaining misses are `/editor` ($EDITOR-bound) and error paths needing real session files.
- `git diff` after big batches still the cheapest sanity: 333 tests, **84.99%** lines total.

## Coverage pass 6 findings (2026-11-16)

- **HOME-bound orchestrators are fully testable via spawned binary + fabricated fixtures**: `migrate::run_migrate`/`bootstrap_if_needed` scan `~/.claude`, `~/.config/opencode`, etc. — write the fake tool config under the isolated `HOME` in `tests/cli.rs` and run the real subcommand. `doctor --check` doubles as a bootstrap e2e: `AppConfig::load(auto_migrate)` → `bootstrap_if_needed` → writes config → doctor runs on the imported profile.
- **Verify flag names against clap, not memory**: `migrate`'s filter flag is `--from` (not `--only`); `doctor` is a `visible_alias` of `migrate` and prints `format_scan_report` at the end. Provider in doctor output is `{:?}` — "Glm", not "GLM".
- `pick_best` priority (opencode > claude-code > aider > pi > cursor, else any-with-profile) is pure — unit-test it directly; `migrate/mod.rs` 22.6%→86.4%, scan/mod.rs →100%.

## Coverage pass 7 findings (2026-11-16)

- **`$EDITOR`-bound code: extract the spawn from the terminal suspend**: `run_editor_on_tempfile(editor)` takes the command *string*, not `std::env::var("EDITOR")` — unit-testable with a real executable fixture script (temp `.sh` + `chmod 0o755`; freeloop appends the temp path as last arg so `$1`/`$2` indexing exercises arg forwarding). Terminal suspend/resume stays in the pty-bound caller. `tui/editor.rs` 0→73%.
- **Parallel lib tests need unique temp paths per call**: `freeloop-prompt-{pid}.md` made `editor_*` tests flake under `cargo test` — use `{pid}-{AtomicU64}` per `run_editor_on_tempfile` invocation; leak test compares before/after counts of matching temps, not a single fixed path.
- **Timeout/group-kill tests must not race the grandchild**: `(sleep 1; touch) & sleep 30` with `timeout_secs: 1` lets the background touch win at t=1 — use a grandchild sleep well past the post-timeout probe window (e.g. `sleep 30` before `touch`).
- **`split_whitespace` can't parse quoted `EDITOR` args** (`EDITOR='sh -c "echo x"'` splits inside the quotes) — acceptable for `code --wait`/`vim`; use a path-only script in tests.
- Fake-tool detection fixtures: `~/.pi/agent/settings.json` (any file = installed), `~/.cursor/mcp.json` (parsed as mcp_json), `~/.aider.conf.yml` (`model:` line = profile) — one `migrate --dry-run` asserts all names in the report. `detect.rs` →86%.

## ACP coverage note (2026-11-16)

- `cargo llvm-cov --summary-only` uses *default* features, which now include ACP; measure minimal builds separately when comparing no-default coverage. The `Stdio` wiring remains the intentionally untestable protocol-crate boundary.
- ACP testable seam = the `Mutex<HashMap<SessionId, _>>` state machine (`AcpV1State`, `V2State`) — `#[tokio::test]` + fixture `AppConfig`; `make_agent` needs no network. The `Agent.v1().on_receive_request…connect_to(Stdio)` table is protocol-crate wiring — skip it, same class as the pty `run` loop.

## ACP capability exposure (2026-11-16)

- **`session/cancel` must signal, not delete** — the v1 handler originally ran `remove_session`, deleting state instead of interrupting work (protocol violation; next prompt dies "unknown session"). Right shape: per-session `Mutex<Option<watch::Sender<bool>>>` armed at prompt start, cleared on turn end; the handler sends `true` into the armed token → `run_user_turn_shared`'s cancel path interrupts HTTP/retry/shell → the prompt responds `StopReason::Cancelled`. `cancel_turn` on a missing/unarmed session is a no-op.
- **Deltas are the single delivery channel** — the non-stream fallback never emitted `ContentDelta`, so ACP appended the whole `reply` at turn end (only delivery for fallback replies, **duplicate** for streamed ones — chunks accumulate in clients). Fix at the source: `send()`'s `finish` closure emits one post-hoc `ContentDelta` when `streamed_content=false` (mirrors the post-hoc `ReasoningDelta`); the v1 tail now just responds `EndTurn`, v2 drops its `chunk+AgentMessage` tail.
- **Reasoning ≠ message text** — `ObserveEvent::ThinkingDelta` → `AgentThoughtChunk`, `AssistantDelta` → `AgentMessageChunk` (`engine::send_chunk(_, thought)`). `append_thinking_delta` used to emit `AssistantDelta`, leaking reasoning into the message stream; `append_thinking_delta_emits_thinking_not_assistant` guards it.
- **Tool status**: `ToolStart` → `ToolCall`/`ToolCallUpdate(InProgress)`, `ToolEnd` → same id with `Completed`/`Failed` (`error`-prefixed bodies map to Failed). Sequential tool execution means a single `tool_index` counter stays correct.
- **Tool wire shape** (2026-12-04): in-progress notifications carry `kind` (`engine::tool_kind_for_name`) and parsed `raw_input` JSON when args are valid (`engine::tool_call_start` / v2 `ToolCallUpdate`) — clients classify `run_command` and read `command` without scraping the title. Terminal updates still use `title: "tool result: …"` only.
- **Errors**: v1 has no `error` stop reason → `responder.respond_with_error(Error::into_internal_error(&*e))`; v2 → `Idle(ErrorStopReason::new().error(schema::Error::internal_error().data(msg)))` plus a message chunk so the failure text stays visible.
- **Commands**: `AvailableCommandsUpdate` sent on `session/new` (project + `~/.claude/commands`, project shadows); `engine::expand_slash` rewrites `/name args` prompts through `commands::load` before the turn — built-ins stay TUI-local. (Superseded 2026-11-24: the 13 ACP-safe built-ins are now carried over the wire — see 'Built-in slash commands carried over ACP'.)
- **Modes** (2026-11-19): `session/new` carries `modes` (`build`/`plan` ↔ `agent.read_only()`); `session/set_mode` → `set_read_only` + `current_mode_update` notification — spec wants the change surfaced via notification, the response body is empty. `set_mode` blocks on `agent.lock()` while a turn holds it — switching mid-turn applies after the turn finishes (same as client UX expectations).
- **`session/load`** (2026-11-19): sessions are **per-workdir** (`session_path` = hash16 of cwd) — the request's `sessionId` is *advisory*; store the entry under the client's id so its `session/prompt`s find it. Persistence order matters: `session::save` runs in the prompt `Ok` arm **before** `respond`, so a `session/load` issued right after `end_turn` always sees the file. Replay = `ui_history` mapped via `replay_update` (`User`→`user_message_chunk`, `Assistant`→`agent_message_chunk`, `Thinking`→`agent_thought_chunk`; Tool/System/Error have no chunk type — skip). Send replays **before** the response — clients drain them while awaiting Ready. `restore_session` brings back `api_history` (the real context win), not just transcript. Context-restore e2e trick: the recorded mock-request body asserts prior replies reached the wire.
- **Plans** (2026-11-19): `todo_write` IS the plan — `ObserveEvent::ToolStart { name: "todo_write" }` → `engine::plan_update` parses `TodoArgs` (`{items:[{content,status}]}`, `pub(crate) tools::todo`) → `SessionUpdate::Plan` with `Priority::Medium` (freeloop keeps none). ACP `Plan` updates replace the whole list each time — matches `todo_write`'s replace semantics exactly. Emitted *after* the `ToolCall` notification so clients see the tool card first. v2 parity (`c553199`): same trigger → `SessionUpdate::PlanUpdate(PlanUpdateContent::items("freeloop-todo", …))` — v2 plans are *identified* objects so a stable plan id replaces the whole list; shared parse is `engine::todo_items`. Prefer native plan updates over `ToolCall.rawInput` sniffing — rawInput isn't populated and forcing tool-arg parsing on clients duplicates the schema knowledge both sides already have.

## No hosted CI (owner decision, 2026-11-16)

- freeloop deliberately runs **no GitHub Actions / hosted CI** — do not scaffold `.github/workflows`, CI badges, or status checks. Verification is local only: `cargo test`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo build --release`. If binary-size regressions matter, check `stat -f%z target/release/freeloop` (macOS) locally.

## Leanness audit results (2026-11-16)

- **Dep tree clean**: `cargo tree --duplicates` shows only `syn` v2+v3 (proc-macro build deps from different derive crates — unavoidable, build-time only).
- **Zero dead code**: all 308 `pub`/`pub(crate) fn` have ≥2 references (grep single-mention scan). Clippy `-D warnings` already covers unused imports/vars.
- **`cargo audit` clean**: 0 vulnerabilities / 309 crates; one *unmaintained* warning — `bincode 1.3.3` via `syntect` (`dump-load` for `default-syntaxes`/`default-themes`). syntect 5.3 is latest and wires it unconditionally; the dumps are syntect's own baked assets, not untrusted input. No action possible without dropping syntax highlighting — **accepted risk, documented**.
- `cargo audit` is installed (`cargo-audit-audit 0.22.1`); rerun after any dep bump.

## run/ refactor (2026-11-16, commit d951927)

- The "pty-bound" gap resolved by extraction, not a pty harness: `tui/run/mod.rs` shrank to a thin shell (terminal setup + `pump_queued` + 3-arm `InputAction` dispatch); the event machinery moved to `events.rs` (apply/progress table, 80% cov) and `observe.rs` (stream→event mapping, 91%). `run/mod.rs` 26.6% is now genuinely irreducible — remaining lines need a real terminal.

## Attachment-strip precision (2026-11-16)

- `slim_stored_user_content` previously truncated at a bare `\n[attached]`/`\n[skills]` — a user typing that literal text lost the tail of their message on resend/session-save. Real blocks always emit `\n\n[marker]\n--- @file` / `\n--- $skill:` (mentions.rs / skills/mod.rs), so the marker now requires the `\n---` header. Rule for text-stripping markers: match the full block signature, not just the label — labels are user-typable, headers aren't.

## UTF-8 boundary bug class (2026-11-16)

- **`String::truncate(n)` panics mid-char** — `tools/grep.rs` capped rg output at 64KiB with a raw `s.truncate(65536)`; a multi-byte char straddling the boundary → panic in the tool path. Shared fix: `tools::truncate_bytes(&s, n) -> &str` (walks back to `is_char_boundary`), now deduped with skills' private copy. When auditing truncation: byte-index slices/truncates are suspect anywhere *external* text flows (tool output, file bodies); `chars().take()` or `from_utf8_lossy` paths are safe by construction.
- rg-path fixture trick: compute the exact prefix rg prints (`<abs>:1:`), then fill so a 3-byte char straddles the cap — deterministic boundary test through the real `grep()`.

- **Same bug, two more sites** (skills): `&rules[..RULES_MAX_CHARS]` in `system_appendix` and `&chunk[..room]` in `load_rules` — a `rules/*.md` file pushing the catalog over 4KiB mid-char would panic *on every send* (appendix rebuilds per request). Both now use `tools::truncate_bytes`. Sweep heuristic that found all three: `grep -rn "\[\.\.[A-Z_]*\]\|\.truncate(" src/ | grep -v lossy\|chars()` — every raw byte-index on a `&str`/`String` carrying external text is a candidate panic.

## Convention mining (2026-11-16)

- When a feature already exists, mine it for *convention coverage* before declaring done: `workdir_context` loaded AGENTS/AIDER but not `CLAUDE.md`/`GEMINI.md` — the two most common names in the wild. Candidate-list gaps are invisible to tests until you check each competitor's filename.
- `floor_char_boundary` (stable since Rust 1.9-era API, stabilized later) is the built-in boundary-safe byte cut — prefer it over re-adding walk-backs in new code; `tools::truncate_bytes` already exists for `&str` caps.

## Codex migration (2026-11-16)

- **`~/.codex/config.toml`** shape: top-level `model` + `model_provider = "<name>"`; `[model_providers.<name>]` table holds `base_url` + `env_key` (name of the env var holding the key, not the key itself). Parsed with the existing `toml` dep in `migrate/scan/detect.rs::parse_codex_config`.
- **Id substring ≠ URL host**: `map_opencode_provider_id` matches provider *ids* (`zai`, `glm4`, `zhipu-*`) — feeding it `https://api.z.ai/…` fails because `z.ai` has a dot (`zai` isn't contiguous). Use `profile::provider_from_base_url` for URLs (substrings `z.ai`/`bigmodel`/`moonshot`/`minimax`, same vocabulary as `anthropic_base_to_profile`), then fall back to the provider *name* for custom proxies (`glm-proxy` → Glm).
- **e2e key-resolution trick**: `env_key = "HOME"` in a fixture config — HOME is always set in the spawned binary's env, so the env_key→`Keys` path is asserted without env plumbing or real secrets.
- Priority order in `pick_best` is now `opencode, claude-code, codex, aider, pi, cursor` — codex sits above aider because its provider table carries base_url + env_key (richer import than aider's model-only yaml).

## OpenCode key carrying (2026-11-16)

- Keys live in **two** places: `opencode.json` → `provider.<id>.options.apiKey`, and `~/.local/share/opencode/auth.json` → `{ "<id>": {"type":"api","key":"…"} }` written by `opencode auth login`. Migrate + import must merge both (`merge_opencode_auth` fills only *missing* slots — explicit config wins). OAuth-type auth entries and unmapped provider ids are skipped.
- OpenCode data dir is `~/.local/share/opencode` (or `$XDG_DATA_HOME/opencode`) on **all** platforms — no `~/Library/Application Support` on macOS.
- `{env:VAR}` placeholders in opencode.json values resolve at import time; an unset var drops the key rather than carrying the literal placeholder as a secret. `options.baseURL` (not just `settings`) is the documented provider URL location.
- e2e trick: fabricated `auth.json` under isolated `HOME` exercises the full merge without env plumbing; `run_isolated` now also clears `XDG_DATA_HOME` so ambient auth files can't leak into tests.

## Real-world OpenCode carry + trailing-newline bug (2026-11-16)

- A real auth.json held 7 entries (`zai-coding-plan`, 4 kimi-mapping ids like `kimi-code-plan-global`/`moonshotai-cn`, `minimax-cn-coding-plan`, `openrouter`) — per-provider first-sorted-id wins per Keys slot; unmapped ids skip silently. Multiple same-provider auth entries is normal (regional/plan variants).
- **`config_lines().join("\n")` wrote files with no trailing newline** — both `migrate` and `import opencode` writers. Any later line-append glues onto the last line and corrupts the TOML (`glm = "…"kimi = "…"`). Both writers now emit `+ "\n"`; `write_config_lands_in_dir` asserts `ends_with('\n')`. Appending to files you didn't generate: always check/emit trailing newline first.

## Async slash fetches (2026-11-16, /model list)

- Pattern for "slash command needs network": `App.rt: Option<Handle>` + `App.ev_tx: Option<UnboundedSender<AgentEvent>>` — set once in `run()` next to channel creation, `None` in tests so handlers stay sync-testable (offline fallback path). The fetch spawns on `rt`, sends back a new `AgentEvent` variant; `events.rs` formats + `push_system`. Do NOT extend `kick_tx` — the worker loop is one-turn-at-a-time; a job sent there queues behind an active turn.
- `LlmClient::list_models` — `GET {base}/models` bearer → `data[].id` sorted. Z.AI verified live: 12 ids incl. glm-5.3/glm-4.7. Errors (401/no key/unreachable) are per-provider *rows*, not fatal — eligibility = key resolves via `resolve_runtime_api_key`; `provider.env_var()` names the fix.
- Numeric pick: `model_choices` stored in display order on `App`; `/model <n>` → `model_switch` (same path as named/provider forms — keeps base_url for same provider). Numbered arg without a fetched list bails with "run /model first".

## Per-provider endpoints + coding-plan variants (2026-11-16)

- Provider keys and provider endpoints are **independent axes** — a `Keys.kimi` entry says nothing about which host the key belongs to. Coding-plan/region auth ids pin it: `kimi-code-plan-global`→`api.kimi.ai/coding/v1`, `kimi-for-coding`→`api.kimi.com/coding/v1`, `moonshotai-cn`→`api.moonshot.cn/v1`, `minimax-cn-*`→`api.minimaxi.com/v1` (MiniMax CN host is `.com`, global is `.io` — inverted from Kimi where `.com` is CN and `.ai` is global!). Verified live: coding keys 401 on pay-as-you-go hosts and vice versa.
- `[endpoints] <provider> = <base_url>` in global config only; `endpoint_for(p)` = active `base_url` → override → provider default. Project overlays must NOT apply it (same redirect/key-exfil surface as `[keys]` — a repo pointing kimi at an attacker host sends the key there).
- **Startup provider ignored `[endpoints]` until 2026-11-19** — `AppConfig::load` resolved `flag > file.base_url > provider default` and never read `endpoints`, so `acp --provider kimi` hit `api.moonshot.ai` → 401 with a valid coding key (same for minimax→`.io`). Fixed by `resolve_base_url` (flag > file.base_url > `endpoints[p]` > default; `config/mod.rs`, commits `902bfff`/`b6b0eb1`, regression test `startup_base_url_honors_endpoints_for_active_provider`). Symptom: lightdesktop chat worked against mock but every live provider 401/429'd.
- Kimi Code `GET /coding/v1/models` works and returns `kimi-for-coding`; minimax CN `GET /v1/models` returns `MiniMax-M3*` ids. 2026-11-19: coding endpoint **echoes any `model` field** (accepts `glm-5.3`, replies normally) — model name is cosmetic there.
- **Stale provider defaults** (2026-11-19): `Provider::Minimax.default_model()` = `MiniMax-M2.1` is retired server-side (`404 "no longer available"` on minimaxi.com; live ids: `MiniMax-M3`, `MiniMax-M3.1-Flash`, `MiniMax-M2.7*`). GLM key authenticates but the account is out of balance (`429` body `1113 Insufficient balance or no resource package`) — a balance error, not auth.

## Always-on status indicators (2026-11-16)

- The bottom status bar is the only guaranteed-visible surface (header is 1-row below 22 rows, transcript scrolls) — "always show X" belongs there. `draw_status` now takes `agent` (was App-only) and composes `{ctx} · Δfiles · $skills · {hint}` truncated to width.
- `Agent.changed_files` (`BTreeSet`) records `FileDiffUi.path` inside `record_tool_outcome` — NOT derived from ui_history at render (transcript caps at 500 and `/rewind` truncates; the set is session truth). Rebuilt on `restore_session` from persisted `file_diff` rows; cleared on `/clear`, kept across `/cd` and `/rewind` (writes happened).
- `Agent.turn_skills` = `collect_skill_invocations(user_text)` ∩ catalog ids, set in `begin_user_turn` — `$ghost` tokens that don't resolve aren't "used" and don't show. `[sys]` `skills attached:` note lands per turn so the attach is no longer silent.

## Style-only status bug (2026-11-16)

- `set_error_status` set `app.state = Ready` + `app.status = msg`, and `draw_status` used `!app.status.is_empty()` for the **style** but the Ready branch never rendered `app.status` as **text** — failures surfaced only via the transcript `push_error` row, leaving a red-but-generic status line. Rule: when a status field drives color, it must also drive text (or the color is a lie). Fixed in the Ready branch — non-empty `app.status` outranks the hint chain.

## Competitive-gap batch (2026-11-16) — patterns worth keeping

- **Async tools**: `execute_tool` is sync on `spawn_blocking` — a tool needing async (`web_fetch`) dispatches in `execute_one_tool_shared` beside the spawn branch, keeping the audit/observer/record tail shared. Don't add `reqwest::blocking` for one tool.
- **Mode gates belong before the approval gate**: `READ_ONLY_DENY` runs before `resolve_shell_gate` — a denied tool must never reach approval or execution, and the deny body names the exit (`/plan`).
- **Model-visible mode**: a status indicator alone doesn't reach the model — put the mode in `system_prompt` (rebuilt via `ensure_system_prompt`) so `/cd`, `/clear`, and restore all carry it for free.
- **Hooks share the spawn path**: `format_command` reuses `run_heal_command`'s bypass+120s spawn; `hook_record(label,…)` generalizes record/feedback so `fmt` and `heal` differ only in failure framing (heal demands a fix; fmt just reports).
- **Session forks are filename conventions**: canonical file is `<hash(workdir)>.json`; forks are `<hash>-<slug>.json` — auto-save never touches them; `/resume` restores any file by name over the canonical path. `list`/`load_named`/`fork` all take `*_in(dir)` testable inners — real `sessions_dir()` never appears in tests (same rule as `load_workdir_context_for` HOME).
- **`ask_user`** keeps the TUI oneshot path and supports ACP only after form-capability negotiation. Its ACP listener races the outgoing `elicitation/create` request against the turn's cancellation watch; don't reuse the UI shell-approval channel for this request. The v1/v2 payload is one required string named `answer`; clients with no form capability stay fail-closed.
- **Turn-end notify is one byte**: `\x07` on Done/Failed in the event handler — ratatui's alt screen doesn't corrupt on BEL.
- **Pending modal state must die with its event**: `pending_ask`/`pending_approval` handlers return early for *every* key — if the turn's terminal event (Interrupted/Failed) doesn't clear them the UI is locked. Clear pending prompts on every terminal `AgentEvent`.
- **New runtime flags belong in `Agent::from_config`**: TUI and ACP both build via `from_config`; wiring `read_only`/`format_command` there beat three call sites — ACP was silently ignoring both. exec keeps its own (different shell_policy for `--approve-shell`).

## MCP / LSP / sub-agents (2026-11-16)

- **Two stdio framings, don't confuse them**: MCP servers speak **newline-delimited** JSON-RPC; LSP servers speak `Content-Length: N\r\n\r\n` + body. `Content-Length:` header parse tolerates `Content-Type` siblings — read headers until blank line, then `read_exact(len)`.
- **Server→client requests need a reply**: an eager server (roots/list, workspace/configuration) that gets silence can stall — both clients answer method-not-found (`-32601`) for inbound requests instead of ignoring them.
- **Async recursion in the tool loop**: `execute_one_tool_shared` → `spawn_agent_outcome` → `run_user_turn_shared` recurses — `Box::pin` the child future or rustc rejects it (E0733).
- **Sub-agent sharing, not copying**: `Agent::new_shared` clones the client `Arc` (stateless per request) + shell policy, records `depth`; child gets own history/ui buffers. Plan mode is *inherited* (`parent.read_only || args.read_only`) — a writable child would bypass the mode.
- **Managers behind their own `Arc<Mutex>`**: `agent.mcp`/`agent.lsp` — `call_outcome` clones the Arc and drops the agent lock before the server RPC (same rule as approvals: never hold the agent lock across external IO).
- **`.into()` into `impl Into<String>` params is ambiguous** (E0283): `ToolOutcome::ok("...".into())` fails to infer — pass the `&str` directly.
- **codebox sandbox for `spawn_agent`** (`agent/codebox.rs`, 2026-12-15): writable children get `workdir = <repo>-sandboxes/sub-<slug>` via `codebox new` + `codebox path` (the machine-readable subcommand added for GUI/agent clients — never parse `codebox list`'s human output). Auto-`apply --delete` ONLY on a clean child turn — a failed/cancelled child may hold partial work that must not merge; apply/merge-conflict failure keeps the sandbox and the tool result carries `codebox diff/apply/discard` hints. Read-only children deliberately skip the sandbox: a worktree contains committed state only, so it would hide the parent's uncommitted changes. Tests that spawn children MUST use a non-git temp workdir — `"."` is a real repo and an installed `codebox` would create+merge actual sandboxes during `cargo test`. `spawn_blocking` wraps every codebox/git subprocess (executor discipline); binary lookup checks PATH then `~/.cargo/bin` (GUI-spawned processes lack cargo's PATH). Escape hatch: `FREELOOP_SUBAGENT_SANDBOX=0`.
- **Fake protocol servers for e2e tests**: a `while read`-loop `sh` script emulates MCP (newline JSON); for LSP framing, `dd bs=1 count=$len` reads the exact body (POSIX `read` is byte-wise on pipes so buffered over-read isn't a problem; `head -c` WOULD over-read). Echo the request `id` back via `sed`.
- **Deny-by-default for unknown side effects**: `mcp_call` is in `READ_ONLY_DENY` — an MCP tool might write; `lsp` is navigation-only and allowed; `spawn_agent` is allowed but forced read-only.
- **MCP tool catalogs are on-demand, not inlined** (2026-12-04): `list_tools` caps output (12 KiB, 96-char desc) and omits schemas; `mcp_call` with `schema: true` returns one `inputSchema`. Config `enabled_tools` / `disabled_tools` filters after `tools/list`.
- **ACP `loadSession` must match `session/load`** (2026-12-04): v1 `initialize` sets `AgentCapabilities::load_session(true)` — lightdesktop and other clients can resume without guessing.
- **lightdesktop v2 handshake** (2026-12-04): when `light_args` include `--protocol v2`, the GUI child and health probe spawn `freeloop acp --protocol v2` and send `initialize` with `protocolVersion: 2`, `info`, and `capabilities` — not v1's `clientInfo` / `clientCapabilities`. Smoke pin: `tests/smoke_builtin.rs` `smoke_acp_v2_resume_*`.
- **ACP v2 resume** (2026-12-04): `session/resume` loads the same per-workdir `SessionFile` as v1 `session/load`; `replayFrom: {type:"start"}` replays user/agent/thought rows as v2 chunks then `replay_complete`. No separate capability flag — clients try it like v1 load.
- **Model can't guess config names**: `[mcp.<name>]` server names are injected into `system_prompt` (param `mcp_names`) — the schema description alone doesn't tell the model which servers exist. `lsp` avoids this entirely by resolving lang from the file extension.
- **`join` is not a safe validation fallback**: `Path::join` with an *absolute* argument returns it verbatim — `unwrap_or_else(|_| workdir.join(p))` after a failed `validate_work_path` silently escapes the sandbox (`../` and `/abs` both). Propagate the error. The `lsp` tool had this; sweep for the pattern when adding path-taking tools.
- **Dead external processes must leave the registry**: a failed RPC means the child is gone — keeping it in the servers map makes `ensure` return a zombie forever. Drop on error, respawn on next call (both managers now do this; MCP initially didn't).
- **`new_shared` inheritance audit**: when a child agent is built from parent state, diff every `Agent` field against "would the model expect this?" — children silently lost fallback/weak/heal/format/catalog/mcp/lsp on first cut. Rule of thumb: model-layer + tool-behavior fields inherit, conversation/identity fields don't.

## OS sandbox (2026-11-17)

- **Sandbox spawned children, not the process**: file tools are already confined by `validate_work_path`; a process-wide jail can't work anyway (the agent writes sessions/config outside workdir). The gap is `sh -c` children — the allowlist approves the *command string*, never the *binary's behavior*.
- **All shell spawns funnel through `shell::run_command`** — fmt/heal hooks call it with `bypass=true`, so one `wrap_spawn` call covers commands AND hooks. MCP/LSP `Command::new("sh")` are the only other spawn sites.
- **Seatbelt minimum-viable profile** (verified on Darwin 27): `file-read*` + `file-write-data /dev` + `file-ioctl` + `process-exec/fork/signal` + `file-write* (subpath writable…)` + `network*` + `sysctl-read` + `mach-lookup` + `ipc-posix-shm` + `system-socket`. Miss any of the last four and toolchains/DNS die mysteriously; miss `/dev` write-data and every `>/dev/null` redirect fails. Writable paths need **realpaths** (canonicalize workdir — `/tmp` is a symlink on macOS).
- **Config safety asymmetry**: `on`/`network` global-only, `writable` merges project ∪ global — a project file can never weaken confinement (same rule class as `endpoints`). Fail-closed when enabled without a backend.
- **`SandboxCfg` rides inside `ShellPolicy`** — the policy already reaches every gate (`resolve_shell_gate`, `run_command`, managers) so zero new plumbing.

## Release footprint (2026-11-17)

- **`opt-level = "z"` + `panic = "abort"` cut the release binary ~46%** (7.8→4.2 MB default, 6.1→3.0 minimal, 9.5→4.9 full). Size-for-speed is free here — the binary is network-bound (API latency dominates), CPU is never the bottleneck. Verified safe: no `catch_unwind`/`should_panic` in the tree, and the TUI panic *hook* still runs before abort so terminal restore is preserved. Dev/test profiles are unaffected (unwind stays on).
- **Measure the resolve graph with `cargo tree` line count**, not `Cargo.lock` `[[package]]` count — the docs' "~407 crates" is tree lines (408 measured); lockfile was 309. Two different metrics, easy to confuse.
- **New tokio features don't imply new crates**: `process`/`io-util`/`time` added zero lockfile packages — their transitive deps (libc, mio, signal-hook-registry) were already in the graph via reqwest/hyper. Check `git diff Cargo.lock` before assuming feature additions cost footprint.
- **`cargo build --release --config 'profile.release.opt-level="z"'`** — one-off profile experiments without editing Cargo.toml.

## `!cmd` escape + doc mermaid (2026-11-17)

- **User-typed commands bypass the allowlist, never the deny list**: `run_command(bypass_allowlist=true)` still runs `shell_deny::deny_reason` first — a `!rm -rf ~` typo is as destructive as a model-suggested one. Sandbox wraps either way.
- **Receiver evaluates before arguments**: `agent.blocking_lock().push_system(run())` holds the agent lock through `run()`'s whole blocking command — bind `let out = run()` first. Same trap class as mutex-across-await, one line subtler.
- **Background local work idiom**: spawn on `app.rt` + `spawn_blocking` → `AgentEvent::X(String)` → handler `blocking_lock().push_system()` — the `/model` fetch and `!cmd` share it. No Busy state, runs during a turn.
- **Doc mermaid must fit our own grammar**: ASCII layout bails (`pre_wrapped=false`) when the widest rank exceeds width (~100 cols) or syntax leaves `flowchart TD/LR` + sequence — no `subgraph`, `A --> B & C`, `classDiagram`. Keep nodes ≤ ~12 and labels terse. `docs_mermaid_fences_all_render` enforces it on every ```` ```mermaid ```` fence in ARCHITECTURE.md + docs/.
- **New slash commands touch 4 lists**: `COMMANDS` const + `run_slash` match arm + SPEC table + ARCHITECTURE slash line (README `/help` parenthetical too) — `docs_sync` fails on drift for SPEC/ARCH. `SlashAction::Prompt(body)` is the lean path for "send a canned/expanded prompt" (`/init`, project commands) — no new machinery.
- **`doctor::report(cfg) -> String`, not println**: CLI `run_check` prints it, TUI `/doctor` pushes it — one source of truth for check output. Same pattern for any future CLI-output-in-TUI reuse.
- **Widening read scope is a TWO-gate problem**: validating the search *root* against extra roots isn't enough — `grep`/`glob` then filter walked files by `starts_with(workdir)`, which silently emptied every extra-root result. Filter by the validated root instead. When widening any confinement, audit the *filter* sites, not just the *validation* site.
- **Global-only for scope-widening keys**: `extra_read_dirs` (like `sandbox.on`, `endpoints`) must be global file + CLI only — a project overlay granting itself `~/.ssh` read access is a consent violation. Merge inside `external_from_files` under `is_global`.
- **Advertise widened scope in `system_prompt`** (mcp_names rule): the model can't guess `--add-dir` roots exist — `system_prompt` prints them when non-empty.

## Shell cwd persistence (2026-11-17)

- **Capture session state via temp file, not stdout markers**: `run_command`'s 64 KiB stream cap keeps the *first* bytes — a trailing `\x1fPWD\x1f` marker is silently dropped on big output. `printf %s "$PWD" > .freeloop/.run-cwd-N` survives truncation and is writable inside both sandbox backends (workdir root). Deleted before spawn (stale) + after read.
- **Validate the ORIGINAL command before wrapping**: wrapping first means `deny_reason`/`is_allowed` see `cd '/x' && <cmd>` — the `cd` prefix fails every allowlist prefix check. `run_command_session` checks deny+allowlist on the raw text, then spawns the wrapper with `bypass=true` (deny re-runs on wrapped text harmlessly — idempotent).
- **Wrap shape**: `cd '<saved>' && <cmd> ; __rc=$?; printf … ; exit $__rc` — `cd` failing skips cmd but still captures the pre-cd dir → session self-heals back to a real dir. `exit` inside user cmd kills the shell before printf → no capture file → old cwd kept (acceptable).
- **Ephemeral runtime state in a config struct → manual `PartialEq`**: `Mutex` has no `PartialEq`/`Eq` impls (self-compare deadlocks). `ShellPolicy`'s `session_cwd` cell excluded from `eq` — policy identity is configuration, not runtime state. Dropping derives broke `config/mod.rs`'s `shell_policy_from_parts` test — the one caller.
- **Shared cell semantics need explicit reset points**: policy `Clone` shares the `Arc<Mutex>` — `/cd` (`set_workdir`) and `spawn_agent` (`new_shared`) call `reset_session_cwd` to detach a fresh cell, else the child's `cd` leaks into the parent's session.
- **Session state belongs to model+user commands, not hooks**: `run_heal_command` keeps plain `run_command` — a `cd` inside a format/test hook moving the session cwd would be invisible to the model.

## File→dir split (2026-11-18)

- **`foo.rs` → `foo/mod.rs` + `foo/domain.rs` keeps every caller**: `git mv` preserves history; `mod.rs` adds `mod domain;` + `pub(crate) use domain::{pub_items}` — `crate::tui::slash::model_choices_from` resolves unchanged. `pub(super)` on struct/fields gives sibling access without widening the crate-visible surface.
- **Field access doesn't need the type in scope**: moving `ModelSwitch` out left `use model::ModelSwitch` unnecessary in mod.rs — the arm binds `sw` and touches `.provider` etc. Clean the orphaned imports the move creates (`ValueEnum`, `AppConfig`, `AgentEvent` all went unused when the domain moved).
- **Update `docs_sync` + AGENTS.md tree in the same pass** — `read("src/tui/slash.rs")` silently breaks on file→dir moves; the drift guard can't guard itself.

## Orphaned tool_call repair (2026-11-18)

- **Interrupt mid-tool-batch leaves dangling `tool_calls`**: `record_tool_call_step` pushes the assistant msg before the per-call loop; `?` propagation skips remaining calls → call_ids without `tool` messages → the NEXT request 400s (OpenAI requires every tool_call answered). Live session AND restored sessions both hit it — codex 0.73 #8048 hit the same class as a panic.
- **Repair at the request choke point, not the error site**: `close_orphaned_tool_calls` in `build_chat_request` covers live orphans + `/resume` orphans with one call — don't chase every `Err` path that can orphan.
- **Stub position matters**: tool messages must directly follow their call — appending after a later user msg is still an invalid order. Scan forward past the batch's existing `tool` rows and insert there.
- **Stub body is honest, not silent**: `[interrupted — no result recorded]` tells the model the call was cut — better than fabricating success or dropping the assistant message (transcript still shows the attempt).

## Doctor live probe (2026-11-18)

- **Presence checks lie for sandbox backends**: `bwrap` on PATH fails on Debian's `kernel.unprivileged_userns_clone=0` — the #1 Linux sandbox failure is a *runtime* denial, not a missing binary. `probe_backend` spawns `true` inside the actual confinement (seatbelt profile / bwrap argv) — a ~10-line check that catches the real failure class.
- **Write-blind code gets static-verified, not hoped-for**: `bwrap_argv` is extracted for `wrap_spawn`; `sandbox.rs::bwrap_argv_shape` pins ro-bind/bind order and flag coverage on every OS; `bwrap_actually_confines` mirrors the seatbelt live test on Linux when `bwrap` is on PATH.

## web_fetch SSRF guard (2026-11-18)

- **`web_fetch` bypasses the shell allowlist** — the allowlist gates `curl`, not the tool. A model GET to `169.254.169.254` leaks cloud credentials; plan mode allows it *by design* as a "safe" read. Any tool that reaches the network needs its own deny list — don't assume the shell gate covers it.
- **Redirect hops need the same check as the initial URL**: `redirect::Policy::custom` per-hop — `attempt.stop()` returns the 302 response itself (not an error) → surfaces as a non-success status to the model. Blocking only the first URL leaves a one-line bypass.
- **IPv6 `host_str` returns brackets** — `[fd00:ec2::254]`, not `fd00:ec2::254`. Normalize before comparing or the IPv6 deny entry silently never matches.
- **Don't restrict the shared HTTP client**: `build_http_client` serves provider API calls where internal base_urls are legit — `http_client_builder()` exposes the base so callers add their own policies.

## Scope consistency audit (2026-11-18)

- **Every path-taking surface must use the SAME resolver**: `read_roots` widened `read_file`/`grep`/`glob`/`lsp` but `mentions.rs` kept `validate_work_path` — `@`-mentions under user-declared roots silently skipped. When widening a scope boundary, grep for the OLD validator — the sites that didn't migrate are the bugs.
- **Dead pub fn → delegation, not deletion**: once all reads moved to `validate_read_path`, `validate_work_path` was dead — refactoring `validate_read_path` to delegate to it deduped the canonicalize+prefix logic AND kept the primitive alive. Two near-identical validators > one canonicalize path.

## Sandbox denial hint (2026-11-18)

- **Confined failures need a named cause**: seatbelt denials reach the child as a bare EPERM — the tool's own stderr ("Operation not permitted") carries zero sandbox context, so every sandboxed write failure reads as a permissions mystery. Signature-match on non-zero exit + denial strings → append a hedged possible-cause note (not a claim — same signatures come from ordinary fs perms).
- **No unsandboxed escape valve is intentional**: `!cmd` bypasses the allowlist (user consented by typing) but NOT the sandbox — confinement guards against what binaries do, and a user-typed `cargo build` can still carry a compromised dep. `writable` roots are the designed escape; the hint surfaces that.

## MCP/LSP stdio bounds + process-group drop (2026-11-18)

- **Every `read_line` on untrusted output needs a byte cap** — tokio `read_line` grows the buffer until `\n`; a newlineless stream from a spawned server is unbounded memory for the whole RPC timeout. Bound at the source: `(&mut reader).take(CAP + 1).read_line(&mut line)` — `take` on `&mut BufReader` stays `AsyncBufRead` (no `by_ref` in tokio — that's futures/std). If `line.len() > CAP` the stream can't be resynced mid-line anyway, so bail → drop → respawn. LSP framing caps the body but *not* headers — audit each read site, not each protocol.
- **`process_group(0)` without group-kill is a dead setting** — `start_kill`/`.kill()` signal the leader pid only; wrapper launchers (`npx` → node, `sh -c` → real server) leave grandchildren orphaned on every respawn cycle. `kill_process_group(pgid)` (`kill -KILL -- -pgid`) is the reusable primitive; a dead/zombie group returns EPERM — harmless, ignore status.

## Chrome surfaces need escaping, not stripping (2026-11-18)

- **Escape-injection sweeps must enumerate every render surface, not just the transcript**: approval prompts, status bar, busy label, header, and hint chains all render strings — each is an injection surface for model args (tool names, paths, ask questions) AND repo-controlled names (workdir files via @-hints, command names via slash hints, SKILL.md ids).
- **`escape_controls` (`char::escape_default`) ≠ `strip_ansi`**: strip drops the sequence entirely — fine for transcript bodies; chrome prompts show controls *visibly* (`\u{1b}`, `\n`) so nothing hidden survives into an approval decision, and `\n` can't forge a second prompt row. Clean strings pass through verbatim (guard on `char::is_control` first).
- **Escape at the compose site, not per-source**: `draw_status`'s hint chain merges 5 sources — one escape on the composed string covers all, including sources added later. Double-escaping is the trap when mixing site-level and compose-level fixes.

## Import/migrate = foreign data crossing a trust boundary (2026-11-18)

- **Every emitted config line is a serialization boundary**: `config_lines` builds TOML by hand — any `{x}` interpolation of a foreign-sourced value is an injection hole (`"`/`\n` → new sections). `{s:?}` debug quoting is TOML basic-string escaping and was already the file's own convention for `allowlist`; apply it to *all* value emissions.
- **Secret-adjacent writes must all go through `write_private_file`**: a sweep covering one call site (opencode `import_mcp`) doesn't cover others (`migrate::apply_tool` mcp.json) — audit by *searching for the primitive's competitors* (`fs::write` on config paths), not by checking sites.
- **`import` merges repo-controlled docs into global state by design** — opencode `skills.paths`/`instructions`/`mcp` carry persistent effects (prompt injection, global endpoints). The escape fix closes the serialization hole; the feature-level trust (don't `import` inside untrusted repos) is documented in SPEC.

## Quota errors are terminal, not congestion (2026-11-18)

- **`insufficient_quota` ≠ 429-rate-limit**: the retriable-status table lumps billing failures in with congestion; the 4 KiB-capped error body (already read for discard) is the discriminator. Two gates needed: the retry loop itself AND `send()`'s stream→non-stream fallback, which catches *any* non-interrupt stream error.
- **`err.to_string()` sees only the outermost context** — errors wrapped in `.context("...")` hide the marker from `to_string()`; match on `format!("{err:#}")` (chain-walk) when the check must survive wrapping. `is_interrupted` gets away with `to_string()` only because INTERRUPTED is never context-wrapped.
- **e2e mock ordering matters for two-path tests**: stream-path errors consume one mock response, then the fallback consumes the next — a 200/SSE answer in slot 2 produces a parse error, not the error you're testing. Assert request *count* to prove which paths ran.

## Pi round-5 batch — steering, trust, branches, thinking, installer (2026-11-19)

- **Steering needs a shared queue cell, not a new channel**: `app.queued` moved to `Arc<Mutex<VecDeque>>` — the TUI pushes, the turn loop drains. Reusing the existing queue avoids a second input path; `drain_steering` filters ` `/`/`!` lines (local dispatch stays after the run — a queued `/quit` must not become a model message).
- **Branch-swap > pointer-rewind for flat histories**: pi's full session tree tracks parent links per entry; freeloop' flat `api_history`/`ui_history` only needs the *tails* — `split_off(cut)` detaches them into a `TurnBranch`, and restore swaps the current tail in exchange (the replaced tail becomes a branch — switching is reversible, no pointer bookkeeping). `#[serde(default)]` on the new `SessionFile` field keeps v1 files loading and old readers forward-compatible.
- **New `AppConfig`/`SessionFile` fields break every struct literal** — including feature-gated ones. `cargo test` now catches acp fixture drift because default features include ACP, but the full gate for every target remains `cargo clippy --all-features --all-targets`.
- **Trust gates belong at the config seam, not the feature**: one `trusted_project_overlay(workdir, file, cli_trust)` helper shared by `AppConfig::load` and `reload_shell_from_file` — a second call site that forgets the gate would silently reopen it.
- **Pass-through request fields stay verbatim**: `thinking` → `reasoning_effort` is copied unvalidated to the wire — provider dialect differences (GLM `thinking.type` vs OpenAI `reasoning_effort`) are the user's opt-in problem; validation would ossify the field set.
- **`freeloop add` trusts the operator, bounds the payload**: explicit `add` of a URL is the same consent class as `git clone` — but the copy is bounded (depth 5, 8k entries, 200 files, 256 KiB/file, `.git` skipped) because repo content is still untrusted *data* even when the action is trusted. `GIT_TERMINAL_PROMPT=0` turns private-repo hangs into fast errors.
- **Path injection for anything that writes under `$HOME`**: `install_from(src, skill_root, command_root)` and `save_trust_dir_at(path, dir)` take roots so tests never touch `~/.config` or `~/.claude` for real — same pattern as `save_model_selection_to`.

## Cancel must cover every await phase, not just the convenient ones (2026-11-19)

- **The un-cancellable phase is where bugs hide**: cancel reached retry backoff, the SSE chunk loop, and the non-stream fallback — but NOT the `client.send().await` response-head wait. A hang-server mock (accept + never respond) exposed it in 30 seconds of live testing; 120s client timeout masked it everywhere else. Test cancel against a *never-responding* server, not a slow one — a slow-response mock lets a later cancel-check claim the credit (the first validation "passed" because the chunk-loop check fired after the mock's sleep ended).
- **`select!` + a `cancel_wakeup` helper is the pattern**: `tokio::select! { res = fut => res, _ = cancel_wakeup(&mut rx) => bail!(INTERRUPTED) }` — dropping the request future aborts the in-flight HTTP exchange. The watch receiver must be *cloned* before awaiting (`rx.clone()`), and the loop must park forever on sender-drop (`changed().is_err()` → `pending()`) or a closed channel cancels every request.
- **Live stdio validation beats unit-test confidence**: the ACP server had green unit tests for insert/cancel/session-survive, but the wire contract (method names, notification vs request, v2's async prompt semantics where the response is `messageId` and completion streams as `state_update idle + stopReason`) only proved out against a real spawned process + NDJSON driver. Keep the driver as `tests/acp_e2e.rs` — it now runs the same lifecycle on every `--features acp` build.
- **v2 ≠ v1 semantics**: `session/prompt` in v2 returns `messageId` immediately (async) — `stopReason` lives in the `state_update` notification, not the response. Asserting on the response id misses the turn result entirely.

## Built-in slash commands carried over ACP (2026-11-24)

- **The `/` surface splits by runtime, not by name**: terminal/session-lifecycle commands (`/editor /theme /copy /export /resume /cd /rewind /branch /reload /trust`) stay TUI-local; the rest (14 commands, `src/acp/builtins.rs`) are advertised in the same `AvailableCommandsUpdate` as `.claude/commands` files and shadow same-name project files (TUI precedence — built-ins win). Clients (lightdesktop) render the list and send `/name args` verbatim; no client-side command table.
- **No-model-turn commands need an explicit early path per dialect**: v1 responds `PromptResponse(EndTurn)` with one `send_chunk` before the cancel-token arming; v2 responds `PromptResponse(messageId)` *immediately*, so the built-in branch must emit the message chunk **and** the trailing `StateUpdate(Idle, stopReason)` itself — the shared turn tail never runs. A built-in that skips the tail without sending Idle leaves v2 clients stuck in `Running`.
- **Session-local config for `/model`**: `SessionEntry.config: Arc<Mutex<AppConfig>>` (clone of defaults at insert) — `/model` swaps the agent's `LlmClient` and the session view; the global config (and the TUI) are untouched. The TUI's numbered `/model <n>` picks need its fetched models list, so `resolve_model_args` keeps the digits branch TUI-only.
- **`push_system` in both paths** keeps `ui_history` parity: the built-in reply lands as a system row (TUI replays it; ACP `session/load` skips system rows — same as tool/system output, accepted gap).
- **Wire-verified**: `/cwd` → `agent_message_chunk "cwd: /tmp"` → `stopReason end_turn` with zero provider calls; `available_commands_update` lists all 15 carried built-ins even with an empty `.claude/commands`; `/review` expands into a one-shot plan-mode turn with session diffs in the prompt (shadows `.claude/commands/review.md`); `/memory add …` is wire-pinned as an agent-side reply plus an isolated `.freeloop/memory.json` write (`tests/acp_e2e.rs`, v1).

## Git transport on this machine (2026-11-24)

- **freeloop stays on the HTTPS remote with the `gh` credential helper**:
  the per-repo SSH deploy keys (`github.com-*` aliases) cover
  lightdesktop/pdfrs/diagram but none has push rights to `freeloop`, and
  `gh`'s token lacks `admin:public_key` scope (cannot add a deploy key).
  HTTPS push works (`gh auth` supplies the credential) but the network is
  flaky to github.com:443 — a push can time out *silently* (exit 0, no
  output). After pushing, confirm with `git status -sb` (no "ahead") or
  `git ls-remote origin main`; retry the push before assuming success.

## rcode migration: structured events + ACP usage (2026-12-01)

- `exec --jsonl` is a reducer problem, not a print-the-observer problem: aggregate assistant/reasoning deltas into stable synthetic items (`assistant-1`, `reasoning-1`) and emit delta-only `item.updated` values (`delta`, not a cumulative snapshot); `item.completed` carries the full text. Streaming snapshots are quadratic output volume for long turns — do not regress to cumulative updates. Tool rows use monotonic `tool-N` ids; `turn.completed` is the only usage carrier, so scripts do not need provider-specific SSE parsing.
- ACP `usage_update` means **context-window occupancy**, not cumulative billing. Populate `used` from `estimated_context_tokens` after `refresh_context_estimate()` and `size` from `model_context_window`; omit the update for unknown models instead of inventing a denominator.
- Emit `usage_update` after both success and failure tails in v1/v2, and also after context-changing non-model operations (`/clear`, `/compact`, `/model`, mode changes) plus session new/load — clients care that context pressure is current even when no model turn ran. Treat notification failure as non-fatal (`eprintln`/drop), never fail the completed prompt because a UI metric could not be delivered. Weak-model turns use the weak model's window as the denominator; fallback retries do not persist beyond the failed step.

## Write/edit approval gate (2026-12-06)

Every `write_file`/`patch_file`/`multi_edit` now prompts approve/reject before
executing when an interactive consumer is attached. Design notes:

- `resolve_write_approvals` mirrors the shell batch pattern: one prompt per
  step covering all write calls, verdict applies batch-wide. Headless (no
  channel) passes through ungated — a gate with nobody to ask would make
  headless read-only.
- The gate rides `ui_tx.or(ask_tx)`: TUI reuses the `CommandApproval` banner;
  ACP v1 bridges to `session/request_permission` (core wire, no capability
  negotiation needed) inside `answer_asks_v1`, which is now a `match` loop —
  the old `while let Some(AskUser(..))` pattern would have ENDED the loop on
  any non-AskUser event.
- **v2 is gated identically to v1** (corrected 2026-12-06, same day):
  an earlier version of this entry claimed the v2 crate fabricates permission
  responses — that was a misdiagnosis. The real bug was in the e2e test:
  v2 `state_update` frames are internally tagged (`state` is a FLAT string,
  stop reason flattened as a sibling), and the test's terminal predicate
  indexed nested `type` objects that never exist on the wire. The permission
  wait had already matched and the test HAD answered — verdict true was
  legitimate. Lesson: `drain_until` forgivingly returns on timeout, so the
  v2 elicitation test passed for weeks with a predicate that never matched;
  strict `wait` on the terminal condition is the honest choice. Verified by
  `acp_v2_write_file_requires_permission` — file absent before approval,
  present after.
- Wire-verified: `tests/acp_e2e.rs` `acp_v1_write_file_requires_permission_and_allow_executes`
  (file does not exist before approval, lands after) + `..._reject_denies_the_write`
  (denial reaches the model as the tool result).

## Approval memory pattern (2026-12-06)

Session approval memory lives on the `Agent` (`writes_always_approved` flag),
not in the bridges — one memory serves TUI and ACP uniformly, and the turn
loop consults it before prompting. Verdict channels must be three-way enums
(`WriteVerdict::Once/Always/Denied`), not bools — bool cannot express
"approve this batch and remember". Write approvals use a separate
`AgentEvent::WriteApproval`/`pending_write_approval` lane from shell
`CommandApproval` because the interaction shapes differ (y/n/a vs y/n).
ACP `allow_always` wire option maps to the same verdict — the client needs
zero changes since it renders wire options generically. e2e proof pattern:
`acp_v1_write_always_allow_skips_later_prompts` — two sequential write turns
in one session, assert zero permission frames on the second.

- **Audit: streaming copy beats read+write for restores** (2026-12-07): `backup::restore_from_backup` read the whole `.bak` into a String then wrote it back — a workdir-controlled unbounded allocation, and UTF-8 validation would have failed any non-text snapshot. `fs::copy` streams, restores byte-exact, and is fewer lines. When a file move/copy is the actual operation, never round-trip through memory "for validation" unless the format genuinely requires it.
- **Audit: cap reads of files shell output can influence** (2026-12-07): the persistent-cwd capture file (`.freeloop/.run-cwd-*`) is written by `printf %s "$PWD"` appended to the user command — but the command itself can write anything to `.freeloop/` first, so the capture is workdir-controlled input and takes the bounded-read rule. `read_to_string_capped` at PATH_MAX scale (8 KiB) — over-cap simply fails the `is_dir` check, no behavior change for real paths.
- **Shell working-directory note for agents** (2026-12-07): when a task spans the freeloop/lightdesktop repo pair, never rely on `cd` persisting between separate shell invocations — pin the absolute path in every command. Several commands in this session silently ran against the wrong repo (wrong-TODO read, clippy "no such feature acp-v2") before being caught.

## Write policy + diff previews (2026-05 harvest)

**Diff-preview architecture** — previews are computed in `tools/preview.rs` as a pure
function of (workdir, ops) BEFORE the write executes, capped in file-count/bytes/lines.
`describe_write` was pure-extracted so the gate and the preview share arg parsing — never
parse tool args twice (they'd drift). Wire carriage: v1 attaches native
`ToolCallContent::Diff` entries to the permission request's ToolCallUpdate; v2 has no
diff carriage so the SAME preview renders into the plain `description` field — one
preview, two wire shapes, client parses both (keywords: diff preview, permission banner).

**formalmethods budget failure mode** — a `proof::verify_with` verdict of `Incomplete`
(not `Violated`) means the execution budget exhausted before the domain explored out —
NOT a counterexample. The composition invariant (global-first ordering can never be
weakened by an overlay) is airtight by construction; the failing proof was a domain-size
artifact: rule patterns × list-lengths × paths multiplied past 400k executions. Fix:
size the domain to what the theorem actually quantifies over — the composition theorem
is about LIST ORDERING, not glob breadth, so single-pattern rules and len-2/len-1 caps
cover every ordering interaction in ~3k cases (verified in 0.04s vs 22s Incomplete).
When a formal proof fails, read the verdict enum before touching the implementation
(keywords: formalmethods, Incomplete, execution budget, proof domain sizing).

**Policy evaluation order is the security contract** — deny evaluates BEFORE the
session `writes_always_approved` memory and BEFORE any prompt, per individual write
call, not per step batch. Per-call resolution matters: one model step can write
`src/ok.rs` and `.env` together; batch-level policy would either over-deny or
over-allow. Composition: rules concatenate global ++ project overlay; first-match-wins
makes ordering the enforcement mechanism — no priority numbers needed (keywords:
write policy, first match, global project overlay, deny before memory).

## Hand-rolled CLI parser (2026-12-07)

- **Dropping a CLI framework is a fidelity project, not a weekend hack**: rebuild
  the *old* code with the framework still present in a scratch dir, then diff
  stdout/stderr/exit code per invocation — 108 cases caught what reading could
  not (set-once flags, order-aware conflicts, help precedence, the `tip:` line
  placement, clap's "smart usage" line). Keep the reference build **outside** the
  repo; never ship a test that shells out to it.
- **clap rules worth remembering**: a non-repeatable arg/flag errors on a second
  occurrence ("cannot be used multiple times"); conflicts name the arguments in
  order of appearance (`--check` first lists every other flag); `--help`
  short-circuits later tokens but earlier token errors still win; bool flags
  reject `--flag=value` ("no more were expected"); `env =` counts a set-but-empty
  variable as present; `-hV` resolves on the first short.
- **Two-phase parse**: the first pass consumes global flags wherever they appear
  and hands the subcommand its own tokens; the second pass parses them. Deferred
  help needs the *position* of the help token — end-of-parse checks (required
  args, conflicts) are validations and must not fire once help was asked for,
  while token errors before it still must.
- **Keep path values as `OsString`**: when parsing inline assignments such as
  `--workdir=<path>` or `import opencode --config=<path>`, use the original
  option token to extract the value. The lossy `String` view is only for
  recognizing the ASCII flag name; round-tripping it corrupts non-UTF-8 Unix
  paths (and can lose invalid UTF-16 on Windows). Separated path values already
  retain their original `OsString`.
- **Cost measured, not guessed**: the scratch build predicted ~150 KB; the real
  binary lost 100 KB (5,388,800 → 5,288,656 B), with 13 → 12 direct deps and
  329 → 324 lockfile packages. Feature-trimming was already exhausted — every
  dep is `default-features = false`, `toml`'s `display` is required by
  `config/file.rs:338` (`toml::to_string_pretty`), and tokio's `macros` feature
  is required by `tokio::select!` (`tokio/src/macros/cfg.rs`: `cfg_macros!` is
  `#[cfg(feature = "macros")]`).

## API error bodies must reach the model (2026-12-07)

- **An HTTP status is not a diagnosis**: Brave answers **422 Unprocessable
  Entity** for an *invalid subscription token* — not 401 — so `web_search`
  reported a credential problem as if the request were malformed. The fix is
  the same one the provider path already uses (`error_body_capped` +
  `api_error_message`): read the capped error body and put its code/detail in
  the message, then map the known codes to a fix (`SUBSCRIPTION_TOKEN_INVALID`
  → the key is invalid/expired; 429 → rate limited; 402 → plan/quota).
- **Own-API integrations should name the fix**: the model can only recover if
  the message says *what* is wrong and *where to change it* (`set
  BRAVE_SEARCH_API_KEY or [web].brave_api_key in ~/.config/freeloop/config.toml`).
- **Watch for unusual status codes**: a vendor's error taxonomy is not HTTP's.
  Capture a real error body once (curl with the same key) and pin it in a
  test — the code, not the prose, is the part worth asserting.
- `web_fetch` keeps the bare status: its body is untrusted remote content, so
  there is no known error shape to parse — asymmetric on purpose.

## ACP crate churn (2026-12-15)

- `cargo install --path .` re-resolves deps against crates.io — `Cargo.lock`
  does NOT pin what gets installed, so a semver-compatible upstream release
  can break the install while `cargo build`/`test` stay green on the locked
  version. `agent-client-protocol-schema` 1.22→1.25 turned
  `UsageUpdate::new(used, size)` into a builder (`new().used(..).size(..)`);
  fixed in `acp/v2.rs` and lock bumped via `cargo update -p`. When install
  fails but the tree builds, suspect a fresh resolve first — `cargo update -p
  <crate>` reproduces it locally.
## Long-conversation compaction (pi deep-read, 2026-12-20)

- **pi's trick is a chained summary, not a bigger window**: compaction
  appends a `CompactionEntry` (summary + `firstKeptEntryId`) to an
  append-only session tree — raw entries are never removed. The summary has
  fixed sections (Goal / Progress Done-In Progress-Blocked / Key Decisions /
  Next Steps / Critical Context) plus **cumulative** read/modified file lists
  carried across compactions; the previous summary is input to the next one.
  That is what keeps task N+1 aware of tasks 1..N. freeloop now mirrors this
  with `Agent.digest_facts` + `summary_chat_request` (see `docs/context.md`).
- **Budgets must follow the model window, not constants**: freeloop's old
  fixed wire budget (48k est) showed a kimi-k2-0905 only ~18% of its 262k
  window. `budgets_for_window` derives wire ≈ window − 16k and
  `MAX_RESENT_TURNS`-style caps become backstops. Keep the constants as the
  fallback for unknown windows — they also keep mock-based e2e deterministic.
- **Stub what the wire drops anyway**: auto-compaction's stub threshold on a
  known window equals the wire budget — stubbing is pure storage win with
  zero model impact. Manual `/compact` keeps aggressive keep-6 semantics
  (user opted in).
- **Test determinism beats auto-magic**: stage-2 LLM summaries default off
  (`[context].auto_summary`, global config only) so `MockModel`/mock-server
  request indices never shift; `/compact <focus>` is the explicit path. If
  you ever default it on, audit every captured-request test first.
- **Overflow is recoverable, not fatal**: provider window-full messages
  ("maximum context length", HTTP 400) reach the error chain on both stream
  and non-stream paths — match the formatted chain (`is_context_overflow`),
  compact to the wire budget, retry once. Recovery with nothing dropped must
  queue nothing (no phantom summary spend).
- **Digest = wire-only state**: the digest rides the rebuilt system prompt
  (after the base prompt, before the model stamp), lives in the session file
  as facts, and never touches `api_history` — same wire-only convention as
  `stamp_model_label` (session files and `/rewind` stay stable).
## Tagged redaction write-back (crush v1.1.0 parity, 2026-12-20)

- **The corruption class**: model reads a secrets file (values →
  `[REDACTED]`), then rewrites it — flat placeholders written literally back
  destroy real values silently. `write_file`/`multi_edit` full-content paths
  were the danger; `patch_file` failed safe (tag ≠ disk) but that also broke
  legitimate patches built from a redacted read.
- **Fix = deterministic tags, not a registry**: `[REDACTED:<fnv32-of-value>]`
  — same value, same tag, forever. Write tools resolve placeholders against
  the **target file's disk content only** (`untag_secrets`/`restore_tags`).
  No session state, no persistence, survives restarts. False positives
  require an exact tag matching a real secret in that file.
- **One seam, three consumers**: `restore_tags` is called identically by
  `write_file` exec, `patch_file` exec (covers multi_edit), and the preview
  (`preview.rs`) — the approved diff must be byte-identical to what lands on
  disk or the approval gate is lying.
- **Span-based matcher**: one `secret_spans(line) -> (range, placeholder)`
  function feeds both redaction (replace ranges back-to-front) and untag
  (slice ranges for originals) — two implementations of the matcher is the
  bug class to avoid. Precedence: private-key line > env value > bearer >
  token prefixes (the old code double-replaced env lines after tokens).
- Unresolvable tags stay literal — writing docs about redaction still works.
- The substitution count is noted in the tool result summary, so the model
  knows its write was adjusted.
## Step-cap auto-continue (2026-12-20, user-reported)

- **"Stopped after N tool steps" is not an error state**: the model was
  making progress — freeloop treated the cap as fatal and long multi-task
  sessions died mid-task (the exact scenario the rolling digest serves).
  Auto-continue closes the turn and re-enters with a canned continuation
  user turn (max 3), bounded and cancel-aware.
- **Extracted the step loop into `run_turn_steps` → `StepOutcome::{Done,
  StepCap}`** — the outer wrapper owns continuation semantics; the inner
  loop stays unaware. `begin_user_turn` is the correct re-entry machinery
  (resets weak routing, turn stats, expansion state — a real new turn).
- **Resilience knobs default ON are safe when the behavior is visible and
  bounded** (3 × `[sys]` notes); the config kill-switch (`auto_continue`,
  global-only) exists for users who want the cap as a hard stop. Global-only
  reasoning: a repo file must not decide loop resilience.
- Integration-test fixture note: the canned-response FIFO must cover the
  full continuation ladder (4×16 steps) — `serve_bodies_then_hang` parks
  the turn if the logic misfires, which fails the test visibly instead of
  silently.
## Tool-error hygiene (2026-12-20, user report "typical err in tool call")

- **Read the real error log before designing a fix** — `~/.config/freeloop/
  errors.log` held 651 entries; the dominant class (448×) was test pollution,
  not product bugs. Three real findings: integration-test log leak, benign
  run_command exits logged as errors, ask_user retry loop on a bare
  fail-closed message.
- **cfg(test) self-init does not cover integration tests** — `tests/*.rs`
  binaries link the crate WITHOUT cfg(test). Any test-isolation mechanism
  (session dirs, error-log roots) must be reachable via a pub
  `#[doc(hidden)] install_*` fn called from `tests/support` — the shared
  helpers are the hook points, since every turn-loop e2e goes through them.
- **A non-zero `run_command` exit is a result, not an error** — exit codes
  are the model's information channel (a failing `cargo test` is the task).
  The bounded error log is for system/tool-level failures only
  (`error:`-prefixed bodies: timeouts, deny, path escapes).
- **Fail-closed messages must tell the model what to do next**: "needs an
  interactive TUI" ×42 — the model retried. "Do not call ask_user again —
  decide with your best judgment and continue" converts the error into
  actionable guidance and breaks the retry loop.
## Vanished input box on short terminals (2026-12-20)

- **ratatui layout constraint priority bit us**: `Min(3)` for the transcript
  won over `Length(5)` for the input when the terminal was short — the
  composer chunk got zero rows and "the chat input box disappeared
  sometimes" (h ≤ ~10, most visible while busy). TestBackend render asserts
  (`draw_text` + buffer scan) reproduce it in CI; hand-modeling the solver
  did not.
- **Fix pattern**: the interactive composer must never compete with the
  flexible filler — transcript = `Constraint::Min(0)`, input/status/header =
  fixed Lengths. In an interactive layout, fixed-length user-input surfaces
  are higher priority than the scrollable view's minimum.
- Debugging a UI "sometimes missing" element: build the exact render at
  failing sizes with TestBackend and scan the buffer for the element's
  markers — span-level unit tests miss layout-level starvation entirely.
## Auto-approval (yolo) (2026-12-20, user report)

- **Approval prompt inventory** (freeloop): shell y/n batches
  (`[shell].require_approval` or restrictive allowlist), write batches
  (every write_file/patch_file/multi_edit), and the headless fail-closed
  path. In-session "Always" memory exists for writes only
  (`writes_always_approved`, not persisted).
- **Auto-approve design**: `Agent.auto_approve` (global config default off,
  TUI /yolo toggle) answers would-be prompts — shell → yes, writes → Always
  — inside the resolve functions, gated on `ui_tx.is_some()`: headless/exec
  stays fail-closed (exec has --approve-shell for unattended runs). The deny
  list and [[policy]] rules win BEFORE any prompt logic — auto-approve never
  bypasses them.
- **Gating a prompt short-circuit on the consumer, not the mode**: auto
  answers only when a UI/bridge exists (`ui_tx.is_some()`); unattended runs
  have no one to confirm, so fail-closed stands. If you ever want headless
  auto-approval, that is an explicit exec flag, not this knob.
- Slash-command reminders land in THREE sync points: the COMMANDS table
  (tab-complete/help), tests/docs_sync.rs SLASH const, and the SPEC +
  ARCHITECTURE slash rows — docs_sync enforces all of them.
## User-journey audit (TUI/CLI flavor, 2026-12-20)

- **Walk the journey with the real binary in an isolated HOME** — `HOME=$(mktemp -d) freeloop doctor/migrate` surfaced dead-ends no code review had: the launch error recommended `freeloop migrate`, which repeated the same error on fresh machines.
- **A recommended next step must lead somewhere**: when an error message names a command, that command must handle the state the error describes (bootstrap path, not the same error).
- **Interrupt is a persistence boundary too** — Done/Failed/exit saved the session but Interrupted didn't; auto-continue makes turns longer, so an interrupt+quit lost more. Save on every turn end regardless of outcome.
- **Onboarding reads keys from env, never stdin** — the fresh-machine bootstrap writes provider+model only and tells the user to export the key (no secret on disk, no echo problem, no rpassword dep).
- CLI harness: `tests/cli.rs::run_isolated` clears provider env vars — extend it when a journey depends on "clean machine" semantics.
