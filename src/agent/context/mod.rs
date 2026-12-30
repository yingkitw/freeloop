//! Context management — what freeloop stores vs. what it sends. See
//! `docs/context.md` for the full budget spec.
//!
//! Three pieces, deliberately separate:
//! - **`wire`**: bounds each request payload (turn backstop + token budget,
//!   window-derived when the model's window is known) on a *copy* —
//!   `api_history` stays intact for `/rewind` and session save; the model
//!   label and rolling digest are stamped into the wire system prompt only.
//! - **`compact`**: shrinks stored history destructively (tool/arg stubs, then
//!   oldest-turn drops) so sessions stay small; dropped turns fold into the
//!   rolling digest so later tasks keep their memory.
//! - **`tokens`**: `chars/4` estimation + real provider usage + breakdowns.

pub(crate) mod compact;
pub(crate) mod tokens;
pub(crate) mod wire;

pub(crate) use compact::*;
pub(crate) use tokens::*;
pub(crate) use wire::*;

use crate::agent::Agent;
use crate::chat::{ApiMessage, ApiRole, TokenUsage};

/// Raw-history estimate at which stored compaction stubs old tool data
/// (unknown-window fallback).
pub(crate) const AUTO_COMPACT_TOKENS: u32 = 32_000;
/// Raw-history estimate above which whole oldest turns are dropped permanently
/// (unknown-window fallback).
pub(crate) const HISTORY_HARD_CAP_TOKENS: u32 = 64_000;
/// Headroom kept free on a *known* model window — output + safety (pi
/// `reserveTokens`). Everything above it is spendable on history.
pub(crate) const WINDOW_RESERVE_TOKENS: u32 = 16_000;
/// Slack beyond the wire budget before stored history drops whole turns.
pub(crate) const DROP_SLACK_TOKENS: u32 = 48_000;
/// Recent tool data kept full-fidelity by auto-compaction on known windows
/// (pi `keepRecentTokens` parity). Unknown windows keep `COMPACT_KEEP_TOOLS`
/// results instead.
pub(crate) const KEEP_RECENT_TOKENS: u32 = 20_000;
/// Turn-count backstop once the window is known — the token budget does the
/// real work (chars/4 can underestimate CJK, so the backstop stays generous).
pub(crate) const WINDOW_TURN_BACKSTOP: usize = 200;

/// Effective request/wire/history bounds for one build. Derived from the
/// *effective request model's* published window; the constants above are the
/// fallback for unknown or small windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ContextBudgets {
    /// Max user turns on the wire (`MAX_RESENT_TURNS` backstop).
    pub wire_turns: usize,
    /// Max estimated tokens on the wire (`WIRE_BUDGET_TOKENS` fallback).
    pub wire_tokens: u32,
    /// Raw-history estimate at which stale tool data gets stubbed.
    pub stub_at: u32,
    /// Raw-history estimate at which whole oldest turns drop (→ digest).
    pub drop_at: u32,
    /// Recent tool data compaction keeps intact.
    pub keep_recent: compact::ToolKeepWindow,
}

/// Window-derived budgets: wire ≈ window − 16k, stubs start once raw history
/// exceeds what the wire would send anyway, drops begin one legacy window
/// (48k) later. Unknown/small windows fall back to the fixed lean constants.
pub(crate) fn budgets_for_window(window: Option<u32>) -> ContextBudgets {
    match window {
        Some(w) if w > HISTORY_HARD_CAP_TOKENS => {
            let wire = w - WINDOW_RESERVE_TOKENS;
            ContextBudgets {
                wire_turns: WINDOW_TURN_BACKSTOP,
                wire_tokens: wire,
                stub_at: wire,
                drop_at: wire + DROP_SLACK_TOKENS,
                keep_recent: compact::ToolKeepWindow::Tokens(KEEP_RECENT_TOKENS),
            }
        }
        _ => ContextBudgets {
            wire_turns: MAX_RESENT_TURNS,
            wire_tokens: WIRE_BUDGET_TOKENS,
            stub_at: AUTO_COMPACT_TOKENS,
            drop_at: HISTORY_HARD_CAP_TOKENS,
            keep_recent: compact::ToolKeepWindow::Count(COMPACT_KEEP_TOOLS),
        },
    }
}

impl Agent {
    /// Budgets for the model the *next request* will use — weak routing stays
    /// active across read-only steps, so its window is the honest denominator.
    pub(crate) fn context_budgets(&self) -> ContextBudgets {
        budgets_for_window(crate::config::model_context_window(self.effective_model()))
    }

    /// Stored-history compaction run before every request (auto `/compact`):
    /// above `stub_at` stub tool data older than the recent-keep window;
    /// above `drop_at` drop whole oldest turns permanently, folding each into
    /// the rolling digest. Measured on the **raw** history estimate — the
    /// wire payload has its own tighter window in `wire::messages_for_api`.
    pub(crate) fn auto_compact_context(&mut self) {
        let b = self.context_budgets();
        let raw_est = estimate_context_tokens(&self.api_history);
        if raw_est < b.stub_at {
            return;
        }
        let keep = match b.keep_recent {
            compact::ToolKeepWindow::Count(n) => n,
            compact::ToolKeepWindow::Tokens(t) => {
                compact::keep_recent_tool_count(&self.api_history, t)
            }
        };
        let n_tools = compact_tool_messages(&mut self.api_history, keep);
        let n_args = compact_tool_call_args(&mut self.api_history, keep);
        // Context-thrash guard: if this turn itself keeps re-compacting,
        // tell the model once to switch strategy (narrower reads) — silence
        // lets the re-read → stub → re-read spiral eat the step budget.
        self.turn_compact_thrases += n_tools as u32;
        if self.turn_compact_thrases >= COMPACT_THRASH_NOTE && !self.thrash_noted {
            self.thrash_noted = true;
            self.push_system(
                "context thrash: several tool results this turn were already compacted — re-reading whole files re-fills the window. Prefer narrower grep/sed slices, or /compact with focus.",
            );
        }
        let mut dropped = 0usize;
        while estimate_context_tokens(&self.api_history) > b.drop_at
            && self.drop_oldest_turn_digestible()
        {
            dropped += 1;
        }
        if n_tools + n_args + dropped > 0 {
            self.refresh_context_estimate();
            let mut note = format!(
                "context auto-compact: {n_tools} tool result(s), {n_args} call arg(s), {dropped} old turn(s) dropped (~{raw_est} → ~{} est)",
                self.estimated_context_tokens
            );
            if dropped > 0 {
                note.push_str(" — dropped turns folded into the rolling digest");
                if self.auto_summary {
                    self.pending_summary = Some(self.summary_job(None));
                }
            }
            self.push_system(note);
        }
        self.context_warned_above = self.context_warned_above.max(raw_est);
    }

    /// Tier B — provider rejected the request because the window is full:
    /// stub stale tool data, then drop whole turns (digest recorded) until the
    /// estimate fits the wire budget again, and queue a stage-2 summary. The
    /// turn loop retries the request once; the summary rides the next step.
    pub(crate) fn recover_overflow(&mut self) {
        let b = self.context_budgets();
        let keep = match b.keep_recent {
            compact::ToolKeepWindow::Count(n) => n,
            compact::ToolKeepWindow::Tokens(t) => {
                compact::keep_recent_tool_count(&self.api_history, t)
            }
        };
        let n_tools = compact_tool_messages(&mut self.api_history, keep);
        let n_args = compact_tool_call_args(&mut self.api_history, keep);
        let mut dropped = 0usize;
        while estimate_context_tokens(&self.api_history) > b.wire_tokens
            && self.drop_oldest_turn_digestible()
        {
            dropped += 1;
        }
        self.refresh_context_estimate();
        self.push_system(format!(
            "context recovery: {n_tools} tool stub(s), {n_args} arg stub(s), {dropped} turn(s) dropped → digest (~{} est)",
            self.estimated_context_tokens
        ));
        if dropped > 0 {
            self.pending_summary = Some(self.summary_job(None));
        }
    }

    /// A turn interrupted mid-tool-batch leaves an assistant `tool_calls`
    /// message whose later calls never produced results — OpenAI 400s on that
    /// wire shape (every call needs a matching `tool` message directly
    /// following it). Insert a stub result for each unanswered call right
    /// after the batch's partial results; the model then sees the call was
    /// interrupted instead of the next request failing opaquely. Runs before
    /// every request so both live-session and restored orphans are repaired.
    pub(crate) fn close_orphaned_tool_calls(&mut self) {
        let Some(call_idx) = self.api_history.iter().rposition(|m| {
            m.role == ApiRole::Assistant && m.tool_calls.as_ref().is_some_and(|t| !t.is_empty())
        }) else {
            return;
        };
        // A later assistant message means the batch closed normally.
        if self.api_history[call_idx + 1..]
            .iter()
            .any(|m| m.role == ApiRole::Assistant)
        {
            return;
        }
        let answered: std::collections::HashSet<String> = self.api_history[call_idx + 1..]
            .iter()
            .filter_map(|m| m.tool_call_id.clone())
            .collect();
        let calls = self.api_history[call_idx]
            .tool_calls
            .clone()
            .unwrap_or_default();
        let mut insert_at = call_idx + 1;
        while self
            .api_history
            .get(insert_at)
            .is_some_and(|m| m.role == ApiRole::Tool)
        {
            insert_at += 1;
        }
        for call in calls {
            if !answered.contains(&call.id) {
                self.api_history.insert(
                    insert_at,
                    ApiMessage::tool_result(
                        call.id,
                        call.function.name,
                        "[interrupted — no result recorded]",
                    ),
                );
                insert_at += 1;
            }
        }
    }

    pub fn token_summary(&self) -> TokenSummary {
        TokenSummary {
            stats: self.token_stats,
            estimate: self.estimated_context_tokens,
        }
    }

    pub(crate) fn refresh_context_estimate(&mut self) {
        self.estimated_context_tokens = estimate_context_tokens(&self.messages_for_request());
    }

    /// Show a `[sys]` hint when API history is large (`/quiet` suppresses).
    pub(crate) fn maybe_context_pressure_sys(&mut self) {
        if self.quiet_token_sys {
            return;
        }
        let est = self.estimated_context_tokens;
        if est < CONTEXT_WARN_TOKENS {
            return;
        }
        const REWARN_DELTA: u32 = 4_000;
        if self.context_warned_above > 0
            && est < self.context_warned_above.saturating_add(REWARN_DELTA)
        {
            return;
        }
        if let Some(line) = context_pressure_line(est) {
            self.context_warned_above = est;
            self.push_system(line);
        }
    }

    pub fn set_quiet_token_sys(&mut self, quiet: bool) {
        self.quiet_token_sys = quiet;
    }

    pub fn quiet_token_sys(&self) -> bool {
        self.quiet_token_sys
    }

    pub(crate) fn record_send_estimate(&mut self, api_text: &str) {
        if self.quiet_token_sys {
            return;
        }
        let est = estimate_text_tokens(api_text);
        self.push_system(format!(
            "send · ~{} ctx",
            format_token_count(u64::from(est))
        ));
    }

    pub(crate) fn record_model_usage(&mut self, usage: Option<&TokenUsage>) {
        if self.quiet_token_sys {
            return;
        }
        if let Some(line) = step_usage_line(usage) {
            self.push_system(line);
        }
    }

    /// Count of stored API messages (history size, not wire size).
    pub fn api_context_len(&self) -> usize {
        self.api_history.len()
    }

    /// Manual `/compact`: stub old tool bodies + call args in stored history.
    /// With focus instructions, additionally queue a focused stage-2 rolling
    /// summary — generated from the digest with the next request (mechanical
    /// digest is the always-available fallback).
    pub fn compact_history(&mut self, focus: Option<String>) -> usize {
        let n = compact_tool_messages(&mut self.api_history, COMPACT_KEEP_TOOLS)
            + compact_tool_call_args(&mut self.api_history, COMPACT_KEEP_TOOLS);
        self.ensure_system_prompt();
        self.context_warned_above = 0;
        self.refresh_context_estimate();
        if let Some(focus) = focus {
            self.queue_summary(Some(focus));
        }
        n
    }

    /// `/context` detail: budget limits, wire-vs-history shape, per-role
    /// breakdown, heaviest messages, and the current turn's real usage.
    pub fn context_report(&self) -> String {
        let msgs = self.messages_for_request();
        let wire_turns = user_turn_count(&msgs);
        let history_turns = user_turn_count(&self.api_history);
        let window = crate::config::model_context_window(self.client.model());
        let b = budgets_for_window(window);
        let win_label = window.map_or_else(
            || "window ?".to_string(),
            |w| format!("window {}k", w / 1_000),
        );
        let wire_label = match window {
            Some(_) => format!(
                "wire ≤{} turns / ~{}k est (window −{}k)",
                b.wire_turns,
                b.wire_tokens / 1_000,
                WINDOW_RESERVE_TOKENS / 1_000
            ),
            None => format!(
                "wire ≤{} turns / ~{}k est",
                b.wire_turns,
                b.wire_tokens / 1_000
            ),
        };
        let stub_label = match window {
            Some(w) if w > HISTORY_HARD_CAP_TOKENS => format!(
                "stored stub ≥{}k / drop ≥{}k (window-derived)",
                b.stub_at / 1_000,
                b.drop_at / 1_000
            ),
            _ => format!(
                "stored stub ≥{}k / drop ≥{}k",
                b.stub_at / 1_000,
                b.drop_at / 1_000
            ),
        };
        let mut out = format!(
            "limits: {win_label} · {wire_label} · {stub_label} · tool ≤{}B · ui ≤{}\nwire: {wire_turns} of {history_turns} turns · {} msgs{}",
            TOOL_API_MAX,
            crate::agent::helpers::MAX_UI_MESSAGES,
            msgs.len(),
            window.map_or_else(String::new, |w| format!(
                " · ~{}% of window",
                u64::from(estimate_context_tokens(&msgs)) * 100 / u64::from(w)
            )),
        );
        if !self.digest_facts.is_empty() {
            let chars = compact::render_digest(&self.digest_facts).chars().count();
            out.push_str(&format!(
                "\ndigest: {} entr{} · ~{}k est on the wire",
                self.digest_facts.len(),
                if self.digest_facts.len() == 1 {
                    "y"
                } else {
                    "ies"
                },
                chars / 4 / 1_000 + 1,
            ));
        }
        out.push_str(&format!(
            "\nbreakdown: {}",
            format_breakdown(&context_breakdown(&msgs))
        ));
        let top = top_consumers(&msgs, 3);
        if !top.is_empty() {
            out.push_str(&format!("\ntop: {}", top.join(" · ")));
        }
        if let Some(turn) = turn_usage_line(&self.token_stats) {
            out.push_str(&format!("\nturn: {turn}"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::CONTEXT_WARN_TOKENS;
    use std::sync::Arc;

    use crate::agent::Agent;
    use crate::chat::{ApiMessage, ApiRole};
    use crate::provider::LlmClient;
    use crate::tools::ShellPolicy;

    fn agent() -> Agent {
        Agent::new(
            LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into()),
            Arc::from(std::path::Path::new(".")),
            ShellPolicy::default(),
        )
    }

    fn last_sys(agent: &Agent) -> String {
        agent
            .ui_messages()
            .last()
            .map(|m| m.content.clone())
            .unwrap_or_default()
    }

    #[test]
    fn thrash_note_fires_once_at_three_stubs_then_resets() {
        let mut a = agent();
        a.begin_user_turn("read a big file twice".into());
        // Past the stub threshold: 10 oversized read results, keep window 6
        // → first compact stubs 4 (over COMPACT_THRASH_NOTE=3).
        for i in 0..10 {
            a.api_history.push(ApiMessage::tool_result(
                format!("t{i}"),
                "read_file",
                "y".repeat(14_000),
            ));
        }
        let count_sys = |a: &Agent, needle: &str| {
            a.ui_messages()
                .iter()
                .filter(|m| m.content.contains(needle))
                .count()
        };

        a.auto_compact_context();
        assert!(
            a.turn_compact_thrases >= 3,
            "stubs counted: {}",
            a.turn_compact_thrases
        );
        assert_eq!(count_sys(&a, "context thrash"), 1, "exactly one note");

        // Idempotent within the turn.
        a.auto_compact_context();
        assert_eq!(count_sys(&a, "context thrash"), 1, "note fires once");

        // New turn resets counter + latch.
        a.begin_user_turn("next task".into());
        assert_eq!(a.turn_compact_thrases, 0);
        assert!(!a.thrash_noted);
    }

    #[test]
    fn report_lists_limits_wire_and_breakdown() {
        let a = agent();
        let report = a.context_report();
        assert!(report.contains("limits:") && report.contains("wire ≤12 turns / ~48k est"));
        assert!(report.contains("wire: 0 of 0 turns"));
        assert!(report.contains("breakdown:"));
    }

    #[test]
    fn quiet_gates_all_routine_sys_lines() {
        let mut a = agent();
        a.set_quiet_token_sys(true);
        let before = a.ui_messages().len();
        a.record_send_estimate("hello");
        a.record_model_usage(Some(&crate::chat::TokenUsage {
            prompt_tokens: Some(5),
            completion_tokens: Some(2),
            total_tokens: None,
        }));
        a.maybe_context_pressure_sys();
        assert_eq!(a.ui_messages().len(), before);
        assert!(a.quiet_token_sys());
    }

    #[test]
    fn send_estimate_and_usage_push_sys_when_loud() {
        let mut a = agent();
        a.record_send_estimate("hello world");
        assert!(last_sys(&a).starts_with("send · ~"));
        a.record_model_usage(Some(&crate::chat::TokenUsage {
            prompt_tokens: Some(10),
            completion_tokens: Some(4),
            total_tokens: None,
        }));
        assert!(last_sys(&a).contains("in") && last_sys(&a).contains("out"));
    }

    #[test]
    fn pressure_warns_once_then_rewarns_on_growth() {
        let mut a = agent();
        // Fake a large wire estimate so the pressure check trips.
        a.estimated_context_tokens = CONTEXT_WARN_TOKENS + 1;
        a.maybe_context_pressure_sys();
        let warned = last_sys(&a);
        assert!(warned.contains("context") || warned.contains("~"));

        let n = a.ui_messages().len();
        // Same level → no rewarn.
        a.maybe_context_pressure_sys();
        assert_eq!(a.ui_messages().len(), n);
        // +4k growth → rewarn.
        a.estimated_context_tokens += 4_001;
        a.maybe_context_pressure_sys();
        assert!(a.ui_messages().len() > n);
    }

    #[test]
    fn manual_compact_stubs_and_resets_warn() {
        let mut a = agent();
        for i in 0..8 {
            a.api_history.push(ApiMessage::tool_result(
                format!("id{i}"),
                "read_file",
                "x".repeat(400),
            ));
        }
        a.context_warned_above = 50_000;
        let n = a.compact_history(None);
        assert!(n >= 1, "expected stubs, got {n}");
        assert_eq!(a.context_warned_above, 0);
        // Older tool bodies stubbed; the keep-window tail stays intact.
        let texts: Vec<String> = a
            .api_history
            .iter()
            .filter_map(|m| m.text_content())
            .collect();
        assert!(texts.iter().any(|t| t.contains("compacted tool result")));
        assert!(texts.iter().any(|t| t.len() == 400));
    }

    #[test]
    fn api_context_len_counts_stored_history() {
        let mut a = agent();
        let base = a.api_context_len();
        a.api_history.push(ApiMessage::user("hi"));
        assert_eq!(a.api_context_len(), base + 1);
        let s = a.token_summary();
        assert_eq!(s.stats, a.token_stats);
    }

    fn assistant_calls(ids: &[&str]) -> ApiMessage {
        use crate::chat::{ApiRole, FunctionCall, ToolCall};
        ApiMessage {
            role: ApiRole::Assistant,
            content: None,
            tool_calls: Some(
                ids.iter()
                    .map(|id| ToolCall {
                        id: (*id).into(),
                        call_type: "function".into(),
                        function: FunctionCall {
                            name: "read_file".into(),
                            arguments: "{}".into(),
                        },
                    })
                    .collect(),
            ),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        }
    }

    /// Interrupt mid-batch: call 2 answered, call 3 orphaned → stub inserted
    /// after the partial results, before any later user message.
    #[test]
    fn close_orphaned_stubs_missing_results_in_position() {
        let mut a = agent();
        a.api_history.push(assistant_calls(&["c1", "c2", "c3"]));
        a.api_history
            .push(ApiMessage::tool_result("c1", "read_file", "ok"));
        a.api_history
            .push(ApiMessage::tool_result("c2", "read_file", "ok"));
        a.api_history.push(ApiMessage::user("next question"));
        let before = a.api_history.len();
        a.close_orphaned_tool_calls();
        assert_eq!(a.api_history.len(), before + 1);
        // Stub sits between the last real result and the user message.
        let stub = &a.api_history[before - 1];
        assert_eq!(stub.tool_call_id.as_deref(), Some("c3"));
        assert!(
            stub.text_content()
                .unwrap_or_default()
                .contains("interrupted"),
            "stub: {stub:?}"
        );
    }

    #[test]
    fn close_orphaned_noop_when_batch_complete() {
        let mut a = agent();
        a.api_history.push(assistant_calls(&["c1"]));
        a.api_history
            .push(ApiMessage::tool_result("c1", "read_file", "ok"));
        a.api_history.push(ApiMessage {
            role: crate::chat::ApiRole::Assistant,
            content: Some(serde_json::Value::String("done".into())),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        });
        let before = a.api_history.len();
        a.close_orphaned_tool_calls();
        assert_eq!(a.api_history.len(), before);
    }

    /// Restored-session orphan: call recorded, process killed before any
    /// result — the next request must not 400 on the dangling tool_calls.
    #[test]
    fn close_orphaned_repairs_fully_unanswered_batch() {
        let mut a = agent();
        a.api_history.push(assistant_calls(&["c1", "c2"]));
        let before = a.api_history.len();
        a.close_orphaned_tool_calls();
        assert_eq!(a.api_history.len(), before + 2);
        assert_eq!(a.api_history[before].tool_call_id.as_deref(), Some("c1"));
        assert_eq!(
            a.api_history[before + 1].tool_call_id.as_deref(),
            Some("c2")
        );
    }

    /// Claude Code 2.1.352 bug class (GB transcripts): every compaction
    /// re-saved a full tool-call list, so long sessions grew without bound.
    /// freeloop's compaction must stay **in-place**: it may only stub and
    /// drop — never append — and repeated rounds over a long session must
    /// keep both the message count and the raw estimate bounded.
    #[test]
    fn repeated_auto_compact_never_grows_history() {
        use crate::agent::context::tokens::estimate_context_tokens;
        use crate::chat::{ApiRole, FunctionCall, ToolCall};
        let mut a = agent();
        assert_eq!(a.api_history[0].role, ApiRole::System);
        for i in 0..40 {
            // One tool round: oversized call args (past the 512 B stub limit)
            // and an oversized tool result (past the 6 KiB tool cap), plus fat
            // user text that stubbing can't shrink — so whole-turn drops (the
            // digest path) genuinely run too.
            a.api_history.push(ApiMessage::user(format!(
                "turn {i}: {}",
                "u".repeat(40_000)
            )));
            a.api_history.push(ApiMessage {
                role: ApiRole::Assistant,
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: format!("c{i}"),
                    call_type: "function".into(),
                    function: FunctionCall {
                        name: "write_file".into(),
                        arguments: "x".repeat(20_000),
                    },
                }]),
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            });
            a.api_history.push(ApiMessage::tool_result(
                format!("t{i}"),
                "read_file",
                "y".repeat(12_000),
            ));
            let before_len = a.api_history.len();
            a.auto_compact_context();
            // Compaction is in-place: stub or drop, never append.
            assert!(
                a.api_history.len() <= before_len,
                "round {i}: compaction grew history {} → {}",
                before_len,
                a.api_history.len()
            );
            // Estimate stays at the hard cap plus at most one fresh turn.
            let est = estimate_context_tokens(&a.api_history);
            assert!(
                est <= super::HISTORY_HARD_CAP_TOKENS + 4_000,
                "round {i}: estimate {est} escaped the hard cap"
            );
            // The system prompt survives every round, still model-free
            // (the per-request model label lives in the wire copy only).
            assert_eq!(a.api_history[0].role, ApiRole::System);
            assert!(!a.api_history[0].text_content().unwrap().contains("model: "));
        }
        // Dropped turns fold into the rolling digest, and the digest is
        // bounded — it never grows with the number of compactions.
        assert!(!a.digest_facts.is_empty(), "drops fold into the digest");
        assert!(
            super::render_digest(&a.digest_facts).chars().count() <= super::DIGEST_MAX_CHARS,
            "digest escaped its cap"
        );
        // Old stubs are idempotent — old tool bodies are exactly the stub,
        // not stubs stacked on stubs.
        for m in a.api_history.iter().filter(|m| m.role == ApiRole::Tool) {
            let body = m.text_content().unwrap();
            assert!(
                body == "y".repeat(12_000) || body == crate::agent::context::COMPACTED_TOOL,
                "unexpected tool body: {:?}",
                &body[..body.len().min(60)]
            );
        }
    }

    #[test]
    fn budgets_fallback_for_unknown_window() {
        let b = super::budgets_for_window(None);
        assert_eq!(b.wire_turns, super::MAX_RESENT_TURNS);
        assert_eq!(b.wire_tokens, super::WIRE_BUDGET_TOKENS);
        assert_eq!(b.stub_at, super::AUTO_COMPACT_TOKENS);
        assert_eq!(b.drop_at, super::HISTORY_HARD_CAP_TOKENS);
        assert!(matches!(
            b.keep_recent,
            super::compact::ToolKeepWindow::Count(super::COMPACT_KEEP_TOOLS)
        ));
    }

    #[test]
    fn budgets_scale_with_known_window() {
        let b = super::budgets_for_window(Some(262_144)); // kimi-k2-0905
        assert_eq!(b.wire_tokens, 262_144 - super::WINDOW_RESERVE_TOKENS);
        assert_eq!(b.stub_at, b.wire_tokens);
        assert_eq!(b.drop_at, b.wire_tokens + super::DROP_SLACK_TOKENS);
        assert_eq!(b.wire_turns, super::WINDOW_TURN_BACKSTOP);
        assert!(matches!(
            b.keep_recent,
            super::compact::ToolKeepWindow::Tokens(super::KEEP_RECENT_TOKENS)
        ));
        // Unknown or too-small windows fall back to the lean constants.
        assert_eq!(
            super::budgets_for_window(Some(8_192)),
            super::budgets_for_window(None)
        );
        assert_eq!(super::budgets_for_window(Some(262_144)).wire_turns, 200);
    }

    #[test]
    fn glm_5_family_gets_a_window_derived_budget() {
        // Regression (2026-12-21): `glm-5.3-flash` was absent from the table,
        // so it got the 48k lean fallback and compacted ~20x earlier than the
        // model's real 1M window required. Tie the table to the budget so a
        // missing entry can't come back as silently degraded token efficiency.
        let window = crate::config::model_context_window("glm-5.3-flash");
        assert_eq!(window, Some(1_048_576));
        let b = super::budgets_for_window(window);
        assert_eq!(b.wire_tokens, 1_048_576 - super::WINDOW_RESERVE_TOKENS);
        assert_eq!(b.wire_turns, super::WINDOW_TURN_BACKSTOP);
        assert_ne!(
            b,
            super::budgets_for_window(None),
            "must not use the fallback"
        );
    }

    #[test]
    fn auto_compact_drops_turns_into_digest() {
        let mut a = agent(); // unknown model → fallback budgets (drop ≥ 64k est)
        // Fat *user* text — stubbing cannot shrink it, so whole-turn drops
        // (the digest path) must kick in.
        for i in 0..14 {
            a.api_history.push(ApiMessage::user(format!(
                "task {i}: fix bug {i}\n{}",
                "d".repeat(30_000)
            )));
            a.api_history.push(ApiMessage::tool_result(
                format!("t{i}"),
                "write_file",
                "x".repeat(1_000),
            ));
        }
        a.auto_compact_context();
        assert!(
            !a.digest_facts.is_empty(),
            "dropped turns fold into the digest"
        );
        assert!(
            a.digest_facts.iter().any(|f| f.contains("task 0:")),
            "oldest dropped turn recorded: {:?}",
            a.digest_facts
        );
        // The digest never lands in stored history.
        assert!(!a.api_history[0].text_content().unwrap().contains("digest"));
        // The in-flight turn and system prompt survive.
        assert_eq!(a.api_history[0].role, ApiRole::System);
        assert!(
            a.api_history
                .iter()
                .filter(|m| m.role == ApiRole::User)
                .count()
                >= 1
        );
    }

    #[test]
    fn recover_overflow_drops_to_wire_budget_with_digest() {
        use crate::agent::context::tokens::estimate_context_tokens;
        let mut a = agent(); // unknown model → wire budget 48k est
        for i in 0..14 {
            a.api_history.push(ApiMessage::user(format!(
                "task {i}: fix bug {i}\n{}",
                "d".repeat(24_000)
            )));
            a.api_history.push(ApiMessage::tool_result(
                format!("t{i}"),
                "write_file",
                "x".repeat(1_000),
            ));
        }
        a.recover_overflow();
        // Recovery targets the wire budget (not just the drop threshold).
        assert!(
            estimate_context_tokens(&a.api_history) <= super::WIRE_BUDGET_TOKENS,
            "estimate {} still over the wire budget",
            estimate_context_tokens(&a.api_history)
        );
        assert!(
            a.digest_facts.iter().any(|f| f.contains("task 0:")),
            "dropped turns folded into the digest"
        );
        // Recovery with drops queues the stage-2 summary regardless of the
        // auto flag — a window-full error is exactly when it matters.
        assert!(a.pending_summary.is_some());
        assert!(a.digest_facts[0].starts_with("- asked:"), "facts present");
    }

    #[test]
    fn digest_rides_wire_not_history() {
        let mut a = agent();
        a.push_digest_fact("- asked: \"fix the parser\" (files: src/parse.rs)".into());
        let wire = a.messages_for_request();
        let sys = wire[0].text_content().unwrap();
        assert!(sys.contains("earlier conversation digest"), "{sys}");
        assert!(sys.contains("src/parse.rs"), "{sys}");
        assert!(
            !a.api_history[0].text_content().unwrap().contains("digest"),
            "stored prompt stays digest-free"
        );
    }

    #[test]
    fn push_digest_fact_trims_oldest_and_caps_single_fact() {
        let mut a = agent();
        let fact = "x".repeat(500);
        for i in 0..20 {
            a.push_digest_fact(format!("{fact} #{i}"));
        }
        let render = super::render_digest(&a.digest_facts);
        assert!(
            render.chars().count() <= super::DIGEST_MAX_CHARS,
            "digest cap not enforced: {}",
            render.chars().count()
        );
        // Oldest facts were dropped first.
        assert!(!render.contains("#0"), "oldest fact trimmed first");
        // A single oversized fact is truncated in place, not dropped.
        let mut a = agent();
        a.push_digest_fact("y".repeat(super::DIGEST_MAX_CHARS + 500));
        assert_eq!(a.digest_facts.len(), 1);
        assert!(a.digest_facts[0].ends_with(super::DIGEST_TRUNCATED));
        assert!(
            a.digest_facts[0].chars().count()
                <= super::DIGEST_MAX_CHARS + super::DIGEST_TRUNCATED.len()
        );
    }
}
