# MEMORY.md

Durable patterns and gotchas for freeloop. Full session history: `docs/memory-archive.md`; completed work log: `docs/CHANGELOG.md`. Keep this file **under 12 KB** — it is read before every task.

## Architecture quick map

- Turn loop: `agent/turn.rs` — `run_user_turn_shared` → auto-continue (≤`MAX_AUTO_CONTINUES`=3) → `run_turn_steps` (≤`MAX_TOOL_STEPS`=16). Tool recovery that `continue`s inherits cancel + step budget for free.
- Context: `agent/context/` — stored history (all, compaction-only) vs wire window (rebuilt per request, non-destructive). See `docs/context.md`.
- Provider: `provider.rs` + `http.rs` (retry/backoff, bounded bodies) + `stream.rs` (SSE) + `dialect.rs` (per-model policy). Non-stream fallback inside `send` under `tokio::select!` cancel arm.
- Frontends converge on `Agent::run_user_turn_shared`: `tui/`, `acp/` (stdio), `exec` (headless) — approval/steering semantics identical everywhere.

## Providers

- GLM (Z.AI): `https://api.z.ai/api/paas/v4`, keys `ZAI_API_KEY`/`GLM_API_KEY`. **"Insufficient balance" usually means wrong host** (Coding Plan vs pay-as-you-go endpoints), not an empty account.
- Kimi (Moonshot): `https://api.moonshot.ai/v1`; CN endpoint `api.moonshot.cn/v1` via `--base-url`.
- MiniMax: `https://api.minimax.io/v1`, key `MINIMAX_API_KEY`.
- Vercel AI Gateway: `https://ai-gateway.vercel.sh/v1`, key `AI_GATEWAY_API_KEY`; model ids are `creator/model` slugs — must reach the wire verbatim; `model_context_window` strips the creator prefix for lookup.
- **Adding a provider = a ~15-file sweep.** Exhaustive matches fail at compile time, but the silent class is *list* sites: `PROVIDERS`/`GLOBAL_OPTIONS` help consts, `parse.rs` env-fill, `from_id` array, `/model` fetch loop + hint, migrate picker, `infer_provider_from_env`, README/SPEC/ARCHITECTURE/config.example.toml/AGENTS.md. Grep an existing id (`rg -l minimax`) before declaring done.

## Response parsing (lenient-union contract)

- Parsers accept the union of OpenAI-compatible shapes: `content` string OR parts array; `reasoning_content` AND `reasoning`; index-less `tool_calls` deltas (`#[serde(default)] index` — a hard-required field killed streams on omit); missing `id`/`type` (backfill `call_{i}`); `function.arguments` as object via `de_string_or_json`; usage aliases `input_tokens`/`output_tokens`.
- Error bodies bounded **at the read** (4 KiB on failure); status checked before reading.
- `reasoning_content` is receive-only (`skip_serializing`) — never echo to provider, never persist in api_history.
- Fixtures: `tests/fixtures/*.sse` pin Kimi arguments-before-name, GLM content-then-tool-deltas, MiniMax interleaved indexes. Always run `into_assistant_message()` after SSE replay.
- MockModel gotcha: after scripted replies run out it answers `"ok"` forever — bounded-retry tests must assert **request count == 2**.

## Concurrency

- Agent state: `tokio::sync::Mutex<Agent>`; workers `.lock().await`; TUI thread `blocking_lock()` (draw + slash). Never `std::sync::Mutex` across `.await`.
- **A background task must never lock the parent agent while a turn may run.** Pattern (from `/btw` + SummaryReady): construct child synchronously in the slash handler (already holds the lock), run on the background runtime, return results via a new `AgentEvent` variant; parent folds usage/stats in the events loop (`merge_subagent`).
- Keep the cancel watch **sender alive** inside spawned tasks — a dropped sender makes `changed()` resolve closed, which must never read as cancel. A closed sender parks, never fires.
- `wait_for`'s `Ref` is not Send — use the `borrow()+changed()` loop inside `Send` futures.

## TUI rendering

- **Measure display cells, not chars** (`tui/text_width.rs`): grapheme + `unicode-width` (ratatui non-CJK mode: 🚀 = 2 cells). Never `chars().count()` or `Line::width()` for wrap/cursor math.
- **ratatui 0.30 solver**: `Length` constraints are satisfied before `Min` — an over-budget composer starves the transcript to 0 rows. `draw` pre-computes `desired_input_rows` clamped to `height - chrome - 3`.
- Per-message transcript cache keyed on `msg_fingerprint` (position, width, theme, expand state, content hash) — streaming re-renders only the growing message; `starts[]` offset table avoids flat clones. Bench: `stream_frame_bench::frame_costs` (`--ignored`).
- `Event::Resize` clears the width-keyed cache + tool hit-spans (ratatui autoresizes the buffer but not app caches).
- Syntect engine prewarmed off-thread at startup; `normalize_lang` maps aliases (rs→rust, ts→typescript…); bare fences get `infer_lang` content-sniffing fallback.

## Tool contracts

- grep: paged — `offset` raw-window cursor, 10/file/page, `[more matches — call again with offset=N]` (never dead-end truncation markers). `rg -F` when on PATH, else in-tree walk. Skip `.git`, `target`, `node_modules`.
- `write_file`/`patch_file` snapshot to `.freeloop/backups/*.bak` before writing.
- Read results are capped (256 KiB/file) and may appear as `[compacted tool result — use read_file if needed]` stubs; re-reading the same file repeatedly is the **context-thrash smell** — prefer narrower greps or `sed -n` ranges.
- Approvals: shell y/n (+Esc stops), write y/n/a; headless fails closed. Deny lists and `[policy]` rules beat memory/prompt always-allow.

## Testing discipline

- Doc drift is tested: `tests/docs_sync.rs` fails on AGENTS.md module lists, slash/tool inventories, and TODO counts out of sync — update docs in the same commit as code.
- Verify pure invariants in `src/verify/` (`formal_proofs.rs`, `properties.rs`); document in `docs/verify.md`, run `cargo test verify::`.
- Fixture-based HTTP tests over live calls; mock server records request bodies (`tests/support/`).
- Unique test workdir tags (`freeloop-<feature>-<pid>`) — shared names are the nested-rules flake class. A fresh `Agent`'s `api_history` starts at **len 1** (system prompt), ui_history at 0.
- Workspace hygiene: stale `target/llvm-cov-target` + incremental caches can eat >4 GB (ENOSPC mid-build) — clean those first.
- Reconstructability pin (2026-12-30): `session::tests::restored_session_rebuilds_identical_wire_request` — save→load→`restore_session` must yield an identical next `ChatRequest` vs the live run; wire-only projections (model label, digest, expansions, budgets) re-derive per request, never stored.
- Extreme-load flake signature (2026-12-30): sibling `cargo-mutants`/`llvm-cov` jobs pegged the box (load ~40) — **every** spawn-class test failed at once (lsp/mcp/shell/background, 12 tests) and even `sh -c 'pwd'` took 11.9 s wall. Discriminator before blaming code: time a bare `sh -c`; if spawn itself is slow, it's environmental — rerun when idle.
- Hooks: `[shell].test_command` runs after writes; `heal_steps` bounds retries. Don't add heavyweight post-write builds.
- Lint guardrails (2026-12-30): `.githooks/pre-commit` mirrors AGENTS.md gates fast-fail (fmt --check → clippy -D warnings); opt-in per clone `git config core.hooksPath .githooks`. `unsafe_code = "deny"` in `[lints.rust]` — compile-time, hook-independent. Repo was born-red on both gates: one-time `cargo fmt` normalize landed 2026-12-30 (782 diffs); never wire a gate without a green baseline first.
- Lockfile "orphans" (empty `cargo tree -i`) are usually feature-gated **optional** deps resolved into the lock (flate2 1.2 → sirocco/adler32furious, 2026-12-30) — never compiled for our features; check the parent's `Cargo.toml` `[dependencies.X] optional = true` before hand-pruning, or cargo just re-adds them.
- GitHub API landing (github.com:443 refused, api.github.com fine — 2026-12-30, twice at 75s): blob → tree with `base_tree` → **compare tree SHA vs `git rev-parse <local>^{tree}` or refuse** → commit with exact message/author/committer **dates verbatim (+08:00 preserved — landed the identical local SHA `987a896`, no twin)** → `PATCH refs/heads/main {force:false}` after remote-HEAD == parent guard. The 2026-12-23 "+0800 → UTC normalization" did NOT reproduce: twins may be obsolete for date-verbatim API pushes — always compare SHAs after landing before recording a pair.
- Full-suite timing flakes **rotate**: `cancel_stops_running_command`, `acp_v1_full_session_lifecycle`, and friends each failed once across three full runs (2026-12-30) and passed in isolation every time. Signature = a *different* spawn/kill-timing test failing per run. Discriminator: rerun the failed test alone + the suite once; only a recurring same-test failure is a regression.
- Mutation testing (2026-12-30): cargo-mutants scoped to the verify.md-invariant files — 20 caught / 0 missed; unviable-heavy output (FnValue on constructors without `Default`) is noise, judge by missed-on-viable only. Predict survivors before the run; the recurring blind spot is the vacuous boundary pin (e.g. `59_950` renders identically under `<` and `<=` — only the exact edge value distinguishes operators).
- Dep-pin pattern (2026-12-30): transitive "adapter" crates often expose top-level backend choice by version — `idna_adapter = "=1.1.0"` swapped reqwest→url→idna from ICU4X 2.x to unicode-rs (−17 lockfile pkgs, −16 compiled, +146 KB binary; revert = drop the pin). Not fixable from our manifest: crossterm's defaults (ratatui-crossterm re-enables them) + its unconditional `document-features` dep; syntect's unconditional bincode/walkdir/flate2. Spawn-class tests (shell/lsp/mcp) time out when a sibling session's `cargo build --release` runs concurrently — the idle-suite rerun is the discriminator, not the code.

## Session & config

- Sessions per canonical workdir: `~/.config/freeloop/sessions/<hash>.json`; `/clear` deletes. Reload restores api+ui history; system prompt refreshed to current workdir.
- **Lifetime lease** (`<hash>.lease`, pid sidecar): warns a second live instance on the same workdir (`[sys]`, never blocks); stale (dead pid / garbage) replaced silently — self-healing, no exit cleanup. Wired: TUI startup, `/cd`, `/resume`; ACP not leased. pid recycling can warn falsely (rare).
- Config precedence: env < file < CLI. Paths via `paths.rs` (`~/.config/freeloop`), no directories crate.
- Rules: `.claude/rules/`, `.cursor/rules/`, `.windsurf/rules/` + `~/.claude/rules/` global; nested AGENTS.md loaded on demand (≤6,144 chars each). First-match policy, deny wins.

## Benchmark harness on this machine (SWE-bench via podman, 2026-12-24)

- **Registry reality**: registry-1.docker.io + huggingface.co are SNI-blocked (DNS resolves, TLS dies). DockerHub via `docker.m.daocloud.io` mirror (allowlist: ubuntu/alpine yes; swebench/* no — not on ghcr either). HF via `HF_ENDPOINT=https://hf-mirror.com` + `HF_HUB_OFFLINE=1` after first cache (datasets-server subdomain also blocked; plain hf.co flaps 200→000).
- **swebench pin**: `pip install swebench==4.1.0` — 5.x only supports new task-repo format, drops legacy `princeton-nlp/SWE-bench_Lite` datasets.
- **Arm64-native trick**: patch venv `swebench/harness/test_spec/test_spec.py` default `arch: str = "x86_64"` → `"arm64"` → locally built images run native (no qemu), and run_evaluation (no `--arch` flag) picks the same keys.
- **Eval flags that matter**: `--namespace none` (default `swebench` prefixes image names AND mangles `__`→`_1776_` for DockerHub — never matches locally built `sweb.eval.arm64.<id>`); `prepare_images` needs BOTH `--env_image_tag latest` and `--tag latest` (None → assertion crash); `--cache_level none` avoids harness `remove_image` 404 races under podman (Docker idempotent, podman errors → instance misclassified as errored).
- **Env noise floor**: locally built arm64 requests env flakes 1–2 network/SSL P2P tests per run (`test_pyopenssl_redirect`, `test_stream_timeout`, `test_unicode_get`); gold patches also fail under it. Score unresolved instances twice; mark flaky-if-pass-on-retry.
- Run artifacts (venv, repos, logs, patches): `~/swebench-run/`; driver `~/swebench-run/run_instance.sh`; results `docs/benchmarks/`.
