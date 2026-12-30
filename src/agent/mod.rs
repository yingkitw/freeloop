mod approval;
pub(crate) mod btw;
mod codebox;
pub(crate) mod context;
mod helpers;
mod prompt;
mod turn;
mod workdir_context;

use std::path::Path;
use std::sync::{Arc, Mutex};

pub use context::tokens::{
    ContextBreakdown, TokenStats, TokenSummary, context_compact_text, context_usage_text,
};

use crate::chat::{ApiMessage, ApiRole, ChatRequest, TokenUsage, UiMessage, UiRole};
use crate::provider::{LlmClient, ModelClient};
use crate::session::SessionFile;
use crate::skills::SkillCatalog;
use crate::tools::ShellPolicy;
use context::tokens::turn_usage_line;
use helpers::remove_trailing_empty_assistant;
use prompt::system_prompt;

pub enum ObserveEvent<'a> {
    /// HTTP/stream not yet delivering tokens (user-visible wait).
    ModelWait,
    AssistantDelta {
        text: &'a str,
    },
    /// Reasoning/thinking tokens — routed to the `[think]` UI row and to ACP
    /// `AgentThoughtChunk`; never part of the assistant message.
    ThinkingDelta {
        text: &'a str,
    },
    ToolStart {
        name: &'a str,
        arguments: &'a str,
    },
    ToolEnd {
        body: &'a str,
    },
}

/// Post-edit verification: run `command` after write/edit tools; failures go back to the model.
#[derive(Clone, Debug)]
pub struct HealSetting {
    pub command: String,
    pub max_steps: u32,
}

/// A line queued while a turn is busy. Plain lines **steer** — injected into
/// the conversation at the next tool-step boundary. Pipeline lines (queued
/// with a leading `+` in the TUI) never steer: they wait in the queue and
/// send when the current task completes. Slash/bang lines are local commands
/// and stay queued either way.
#[derive(Clone, Debug, PartialEq)]
pub struct QueuedLine {
    pub text: String,
    pub pipeline: bool,
}

impl QueuedLine {
    pub fn steer(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            pipeline: false,
        }
    }
    pub fn pipeline(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            pipeline: true,
        }
    }
}

pub struct Agent {
    pub(crate) client: Arc<dyn ModelClient>,
    /// Optional secondary model client retried once when the primary errors mid-turn.
    pub(crate) fallback_client: Option<Arc<dyn ModelClient>>,
    /// Cheaper model name for read-only steps (`weak_model`); escalates to
    /// `client.model()` once a step calls a write/exec tool.
    pub(crate) weak_model: Option<String>,
    /// Whether the current turn is still running on `weak_model`.
    pub(crate) weak_active: bool,
    /// `thinking` config → `reasoning_effort` request field, sent verbatim.
    pub(crate) thinking: Option<String>,
    /// In-flight tool's transcript row + start time — replaced in place by the
    /// result so slow tools are visible while running.
    pub(crate) pending_tool: Option<(usize, std::time::Instant)>,
    /// Turn wall-clock start, for the `turn · … · Ns` close line.
    pub(crate) turn_started: Option<std::time::Instant>,
    pub(crate) workdir: Arc<Path>,
    pub(crate) shell_policy: ShellPolicy,
    /// `[[policy]]` write/edit rules — evaluated before the session
    /// always-allow memory and any prompt (deny beats everything).
    pub(crate) write_policy: Vec<crate::policy::PolicyRule>,
    pub(crate) api_history: Vec<ApiMessage>,
    /// UI transcript; readable from the TUI thread while the worker streams LLM output.
    pub(crate) ui_history: Arc<Mutex<Vec<UiMessage>>>,
    pub(crate) token_stats: TokenStats,
    pub(crate) estimated_context_tokens: u32,
    /// When true, skip `send · ~N ctx` and per-step model usage lines in the UI transcript.
    pub(crate) quiet_token_sys: bool,
    pub(crate) skill_catalog: SkillCatalog,
    /// Last `estimated_context_tokens` at which a context-pressure `[sys]` was shown.
    pub(crate) context_warned_above: u32,
    /// `@` / `$` expansion for the in-flight user turn only (not persisted in `api_history`).
    pub(crate) active_user_expansion: Option<String>,
    /// `$skill` ids attached for the current/latest turn — surfaced in the
    /// status bar and a `[sys]` transcript note.
    pub(crate) turn_skills: Vec<String>,
    /// Files written by write/edit tools this session (diff paths, sorted).
    pub(crate) changed_files: std::collections::BTreeSet<String>,
    /// Tails detached by `/rewind` — `/branch` swaps them back in. Persisted
    /// in the session file (non-destructive rewind).
    pub(crate) branches: Vec<crate::chat::TurnBranch>,
    pub(crate) heal: Option<HealSetting>,
    /// Formatter run after each write/edit tool (`[shell].format_command`);
    /// `{path}` is replaced with the diff path, shell-quoted otherwise.
    pub(crate) format_cmd: Option<String>,
    /// Plan/read-only mode — write/exec tools denied at the tool gate.
    pub(crate) read_only: bool,
    /// Session approval memory: an `Always` verdict on any write batch
    /// flips this, and later write steps skip the approval prompt entirely.
    pub(crate) writes_always_approved: bool,
    /// When set, [`Self::finish_read_only_turn`] restores plan mode after a one-shot `/review`.
    pub(crate) read_only_turn_restore: Option<bool>,
    /// Sub-agent depth — `spawn_agent` children get depth+1; depth ≥1 cannot spawn.
    pub(crate) depth: u8,
    /// Lazy MCP servers (`[mcp.<name>]`); behind its own mutex so the agent
    /// lock is never held across a server RPC.
    pub(crate) mcp: Option<Arc<tokio::sync::Mutex<crate::mcp::McpManager>>>,
    /// Lazy LSP servers (`[lsp.<lang>]`); same lock-isolation rule.
    pub(crate) lsp: Option<Arc<tokio::sync::Mutex<crate::lsp::LspManager>>>,
    /// Configured MCP server names — advertised in the system prompt so the
    /// model knows valid `mcp_call.server` values.
    pub(crate) mcp_names: Vec<String>,
    /// Heal runs so far this user turn (reset in `begin_user_turn`).
    pub(crate) heal_ran: u32,
    /// Tool results compacted to stubs during the current user turn. At
    /// `COMPACT_THRASH_NOTE` the model gets a one-shot `[sys]` hint to read
    /// narrower slices instead of re-reading whole files (the re-read loop
    /// burns steps and re-compacts — the context-thrash spiral).
    pub(crate) turn_compact_thrases: u32,
    /// Set once the thrash note has fired this turn (reset in `begin_user_turn`).
    pub(crate) thrash_noted: bool,
    /// One-shot `[sys]` note once the wire window first sends fewer turns than history holds.
    pub(crate) wire_window_noted: bool,
    /// Rolling digest of completed turns dropped from stored history — one
    /// entry per task (or a single stage-2 LLM summary). Injected wire-only;
    /// persisted so sessions stay resumable across compactions.
    pub(crate) digest_facts: Vec<String>,
    /// Workdir-relative rule files already injected on demand (nested
    /// `AGENTS.md`/`CLAUDE.md` — see `turn.rs::record_tool_outcome`).
    /// Persisted so a resumed session doesn't re-inject files whose tool
    /// bodies already carry them. `/clear` resets it.
    pub(crate) nested_rules_seen: Vec<String>,
    /// Queued stage-2 summary job (auto after drops when `[context].auto_summary`,
    /// or `/compact <focus>`); fulfilled by the turn loop before the next request.
    pub(crate) pending_summary: Option<SummaryJob>,
    /// `[context].auto_summary` — spend a model call to replace the mechanical
    /// digest with a structured summary whenever drops occur. Default off.
    pub(crate) auto_summary: bool,
    /// Auto-continue on step-cap exhaustion — re-enter the turn with a
    /// continuation user turn (bounded). Default on.
    pub(crate) auto_continue: bool,
    /// Auto-approve would-be prompts: shell y/n batches answer yes, write
    /// batches answer Always. Deny lists and `[[policy]]` rules still win.
    /// Default off.
    pub(crate) auto_approve: bool,
}

/// Pending stage-2 rolling-summary request: the current mechanical digest,
/// cumulative changed files, and optional `/compact <focus>` instructions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummaryJob {
    pub focus: Option<String>,
    pub digest: String,
    pub changed_files: Vec<String>,
}

/// The stage-2 summary model request — shared by the turn-loop path and the
/// TUI's background `/compact <focus>` spawn (pi section format).
pub(crate) fn summary_chat_request(model: &str, job: &SummaryJob) -> ChatRequest {
    let focus = job
        .focus
        .as_deref()
        .map(|f| format!("\nFocus: preserve everything relevant to this thread: {f}\n"))
        .unwrap_or_default();
    let prompt = format!(
        "You maintain the rolling digest of completed work earlier in this session. \
Rewrite it as a structured summary that lets a continuation carry on seamlessly.\n\
\nCurrent digest:\n{digest}\n\
\nFiles modified this session: {files}\n{focus}\
\nRespond with ONLY the summary in these sections:\n\
## Goal\n## Progress (Done / In Progress / Blocked)\n## Key Decisions\n## Next Steps\n## Files\n\n\
Keep it under 800 words. Preserve specifics: file paths, commands, error messages, decisions.",
        digest = job.digest,
        files = job.changed_files.join(", "),
        focus = focus,
    );
    ChatRequest {
        model: model.to_string(),
        messages: vec![
            ApiMessage::system(
                "You compress coding-session history. Output the structured summary only.",
            ),
            ApiMessage::user(prompt),
        ],
        tools: None,
        tool_choice: None,
        stream: None,
        stream_options: None,
        reasoning_effort: None,
    }
}

impl Agent {
    /// Sub-agent constructor — shares the parent's client `Arc` (clients are
    /// stateless per request) and records depth so grandchildren are denied.
    pub(crate) fn new_shared(
        client: Arc<dyn ModelClient>,
        workdir: Arc<Path>,
        shell_policy: ShellPolicy,
        depth: u8,
    ) -> Self {
        let mut agent = Self::new_inner(client, workdir, shell_policy);
        agent.depth = depth;
        agent
    }

    pub fn new(
        client: impl ModelClient + 'static,
        workdir: Arc<Path>,
        shell_policy: ShellPolicy,
    ) -> Self {
        Self::new_inner(Arc::new(client), workdir, shell_policy)
    }

    fn new_inner(
        client: Arc<dyn ModelClient>,
        workdir: Arc<Path>,
        shell_policy: ShellPolicy,
    ) -> Self {
        let mut api_history = Vec::new();
        let skill_catalog = SkillCatalog::default();
        api_history.push(ApiMessage::system(system_prompt(
            &workdir,
            &shell_policy,
            &skill_catalog,
            false,
            &[],
        )));
        let mut agent = Self {
            client,
            fallback_client: None,
            weak_model: None,
            thinking: None,
            weak_active: false,
            pending_tool: None,
            turn_started: None,
            workdir,
            shell_policy,
            write_policy: Vec::new(),
            api_history,
            ui_history: Arc::new(Mutex::new(Vec::new())),
            token_stats: TokenStats::default(),
            estimated_context_tokens: 0,
            quiet_token_sys: false,
            skill_catalog,
            context_warned_above: 0,
            active_user_expansion: None,
            turn_skills: Vec::new(),
            changed_files: std::collections::BTreeSet::new(),
            branches: Vec::new(),
            heal: None,
            format_cmd: None,
            read_only: false,
            writes_always_approved: false,
            read_only_turn_restore: None,
            depth: 0,
            mcp: None,
            lsp: None,
            mcp_names: Vec::new(),
            heal_ran: 0,
            turn_compact_thrases: 0,
            thrash_noted: false,
            wire_window_noted: false,
            digest_facts: Vec::new(),
            nested_rules_seen: Vec::new(),
            pending_summary: None,
            auto_summary: false,
            auto_continue: true,
            auto_approve: false,
        };
        agent.refresh_context_estimate();
        agent
    }

    /// Build from config: primary `LlmClient` + fallback client + weak-model
    /// routing. Callers add session restore, heal, and skills as needed
    /// (TUI `run`, ACP `make_agent`).
    pub fn from_config(cfg: &crate::config::AppConfig, workdir: Arc<Path>) -> Self {
        let mut agent = Self::new(
            LlmClient::new(cfg.base_url.clone(), cfg.api_key.clone(), cfg.model.clone()),
            workdir,
            cfg.shell_policy.clone(),
        );
        if let Some(fm) = &cfg.fallback_model {
            agent.set_fallback_client(Some(LlmClient::new(
                cfg.base_url.clone(),
                cfg.api_key.clone(),
                fm.clone(),
            )));
        }
        agent.set_weak_model(cfg.weak_model.clone());
        agent.thinking = cfg.thinking.clone();
        agent.set_auto_summary(cfg.auto_summary);
        agent.auto_continue = cfg.auto_continue;
        agent.set_auto_approve(cfg.auto_approve);
        agent.set_format_command(cfg.format_command.clone());
        agent.write_policy = cfg.write_policy.clone();
        if cfg.read_only {
            agent.set_read_only(true);
        }
        if !cfg.mcp.is_empty() {
            agent.mcp_names = cfg.mcp.keys().cloned().collect();
            agent.mcp = Some(Arc::new(tokio::sync::Mutex::new(
                crate::mcp::McpManager::new(
                    cfg.mcp.clone(),
                    cfg.shell_policy.sandbox().clone(),
                    cfg.workdir.clone(),
                ),
            )));
            agent.ensure_system_prompt();
        }
        if !cfg.lsp.is_empty() {
            agent.lsp = Some(Arc::new(tokio::sync::Mutex::new(
                crate::lsp::LspManager::new(
                    cfg.lsp.clone(),
                    cfg.workdir.clone(),
                    cfg.shell_policy.sandbox().clone(),
                ),
            )));
        }
        agent
    }

    pub(crate) fn messages_for_request(&self) -> Vec<ApiMessage> {
        let mut wire = context::messages_for_api(
            &self.api_history,
            self.active_user_expansion.as_deref(),
            self.context_budgets(),
        );
        // Rolling digest rides the wire system prompt only — stored history
        // (and therefore `/rewind`, `/rewind`'s branches, and session files)
        // never contains it.
        if !self.digest_facts.is_empty() {
            context::append_digest_to_system(
                &mut wire,
                &context::render_digest(&self.digest_facts),
            );
        }
        wire
    }

    pub(crate) fn finish_user_turn_api(&mut self) {
        self.active_user_expansion = None;
        // Turn ended mid-tool (interrupt/error): unstick any `◌ running` row.
        if let Some((idx, started)) = self.pending_tool.take() {
            let mut ui = self.ui_history.lock().unwrap();
            if let Some(m) = ui.get_mut(idx)
                && m.pending
            {
                m.pending = false;
                m.elapsed_ms = Some(started.elapsed().as_millis() as u64);
                m.content = "(interrupted)".into();
            }
        }
        helpers::trim_ui_history(&self.ui_history);
        if !self.quiet_token_sys
            && let Some(line) = turn_usage_line(&self.token_stats)
        {
            let elapsed = self
                .turn_started
                .take()
                .map(|t| {
                    format!(
                        " · {}",
                        crate::chat::fmt_elapsed(t.elapsed().as_millis() as u64)
                    )
                })
                .unwrap_or_default();
            self.push_system(format!("{line}{elapsed}"));
        } else {
            self.turn_started = None;
        }
    }

    pub fn restore_session(&mut self, saved: SessionFile) {
        self.active_user_expansion = None;
        let mut api_history = saved.api_history;
        context::slim_api_history_for_storage(&mut api_history);
        self.api_history = api_history;
        self.ensure_system_prompt();
        *self.ui_history.lock().unwrap() =
            crate::session::conversation_ui_history(saved.ui_history);
        // A row pending at save-time (crash/quit mid-tool) must not restore as
        // `◌ running` — mark it finished-but-interrupted.
        for m in self.ui_history.lock().unwrap().iter_mut() {
            if m.pending {
                m.pending = false;
                m.content = "(interrupted)".into();
            }
        }
        helpers::trim_ui_history(&self.ui_history);
        // Rebuild the changed-files indicator from persisted diff rows.
        self.changed_files = self
            .ui_history
            .lock()
            .unwrap()
            .iter()
            .filter_map(|m| m.file_diff.as_ref().map(|d| d.path.clone()))
            .collect();
        self.token_stats = saved.token_stats;
        self.branches = saved.branches;
        self.digest_facts = saved.digest_facts;
        self.nested_rules_seen = saved.nested_rules_seen;
        self.refresh_context_estimate();
    }

    pub fn is_persistable(&self) -> bool {
        self.api_history.len() > 1
            || self
                .ui_history
                .lock()
                .unwrap()
                .iter()
                .any(|m| m.role == UiRole::User)
    }

    pub fn export_api_history(&self) -> Vec<ApiMessage> {
        let mut h = self.api_history.clone();
        context::slim_api_history_for_storage(&mut h);
        h
    }

    pub fn export_ui_history(&self) -> Vec<UiMessage> {
        self.ui_history.lock().unwrap().clone()
    }

    pub fn ui_transcript(&self) -> Arc<Mutex<Vec<UiMessage>>> {
        Arc::clone(&self.ui_history)
    }

    pub(crate) fn refresh_system_prompt(&mut self) {
        self.ensure_system_prompt();
    }

    fn ensure_system_prompt(&mut self) {
        let prompt = ApiMessage::system(system_prompt(
            &self.workdir,
            &self.shell_policy,
            &self.skill_catalog,
            self.read_only,
            &self.mcp_names,
        ));
        match self.api_history.first_mut() {
            Some(first) if matches!(first.role, ApiRole::System) => *first = prompt,
            _ => self.api_history.insert(0, prompt),
        }
    }

    pub fn ui_messages(&self) -> Vec<UiMessage> {
        self.ui_history.lock().unwrap().clone()
    }

    /// Runs `f` with the UI history borrowed under the history lock. The TUI
    /// draw path uses this instead of `ui_messages()` — a deep clone of the
    /// whole history on every streaming frame was O(total content) and the
    /// longest lock hold of all (the clone itself). Here the lock is held for
    /// the fingerprint/assemble pass (~100 µs) and never across user code
    /// that locks again or awaits.
    pub fn with_ui_messages<R>(&self, f: impl FnOnce(&[UiMessage]) -> R) -> R {
        f(self.ui_history.lock().unwrap().as_slice())
    }

    pub fn streaming_assistant_chars(&self) -> usize {
        use crate::chat::UiRole;
        self.ui_history
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|m| m.role == UiRole::Assistant)
            .map(|m| m.content.chars().count())
            .unwrap_or(0)
    }

    /// Phase word for what is streaming right now, derived from the last UI
    /// row — the status bar must name what is actually happening. Reasoning
    /// deltas roll during `thinking…` (and "streaming · N chars" would
    /// otherwise show a stale previous-turn count for the whole reasoning
    /// phase); "streaming" is only true once assistant content exists; a tool
    /// or pre-token row yields `None`, which preserves the phase a Progress
    /// event set ("tool: …", "calling model…").
    pub fn live_stream_phase(&self) -> Option<&'static str> {
        use crate::chat::UiRole;
        let ui = self.ui_history.lock().unwrap();
        match ui.last() {
            Some(m) if m.role == UiRole::Thinking => Some("thinking…"),
            Some(m) if m.role == UiRole::Assistant && !m.content.is_empty() => Some("streaming"),
            _ => None,
        }
    }

    pub fn last_assistant_text(&self) -> Option<String> {
        use crate::chat::UiRole;
        self.ui_history
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|m| m.role == UiRole::Assistant && !m.content.trim().is_empty())
            .map(|m| m.content.clone())
    }

    pub fn push_system(&mut self, content: impl Into<String>) {
        self.ui_history
            .lock()
            .unwrap()
            .push(UiMessage::with_role(UiRole::System, content));
    }

    /// `$skill` ids attached for the current/latest user turn.
    pub fn turn_skills(&self) -> &[String] {
        &self.turn_skills
    }

    /// Sorted paths written by write/edit tools this session.
    pub fn changed_files(&self) -> impl Iterator<Item = &String> {
        self.changed_files.iter()
    }

    /// Model whose context window describes the next request — weak routing
    /// is the honest denominator while active.
    pub(crate) fn effective_model(&self) -> &str {
        if self.weak_active
            && let Some(model) = &self.weak_model
        {
            model
        } else {
            self.client.model()
        }
    }

    /// Current digest facts — one line per dropped task, or a single
    /// stage-2 summary. Persisted in the session file.
    pub fn digest_facts(&self) -> &[String] {
        &self.digest_facts
    }

    /// Fold a dropped turn into the rolling digest; trims oldest facts first
    /// when the rendered digest would exceed `DIGEST_MAX_CHARS` (a single
    /// oversized fact is truncated rather than dropped entirely).
    pub(crate) fn push_digest_fact(&mut self, fact: String) {
        if fact.trim().is_empty() {
            return;
        }
        self.digest_facts.push(fact);
        while context::render_digest(&self.digest_facts).chars().count() > context::DIGEST_MAX_CHARS
        {
            if self.digest_facts.len() <= 1 {
                let only = self.digest_facts[0].clone();
                let cut: String = only.chars().take(context::DIGEST_MAX_CHARS).collect();
                self.digest_facts = vec![format!("{cut}{}", context::DIGEST_TRUNCATED)];
                break;
            }
            self.digest_facts.remove(0); // oldest task loses its record first
        }
    }

    /// Drop the oldest complete user turn, folding it into the rolling digest
    /// first. Same guards as `drop_oldest_turn` (whole turns only, in-flight
    /// turn never dropped).
    pub(crate) fn drop_oldest_turn_digestible(&mut self) -> bool {
        let Some((start, end)) = context::oldest_turn_range(&self.api_history) else {
            return false;
        };
        let fact = context::turn_digest_fact(&self.api_history[start..end]);
        self.api_history.drain(start..end);
        self.push_digest_fact(fact);
        true
    }

    /// Stage-2 summary job from the current digest state.
    pub(crate) fn summary_job(&self, focus: Option<String>) -> SummaryJob {
        SummaryJob {
            focus,
            digest: context::render_digest(&self.digest_facts),
            changed_files: self.changed_files.iter().cloned().collect(),
        }
    }

    /// `/compact <focus>` — queue a focused rolling summary for the next
    /// request. Returns `false` when there is no digest to summarize yet.
    pub fn queue_summary(&mut self, focus: Option<String>) -> bool {
        if self.digest_facts.is_empty() {
            return false;
        }
        self.pending_summary = Some(self.summary_job(focus));
        true
    }

    /// Consume a queued summary job (turn loop fulfills it off the lock).
    pub(crate) fn take_pending_summary(&mut self) -> Option<SummaryJob> {
        self.pending_summary.take()
    }

    /// Apply a generated stage-2 summary: it *replaces* the mechanical facts
    /// it was built from (chained — later drops append after it). The turn
    /// loop keeps the mechanical digest when the call fails.
    pub(crate) fn apply_summary_text(&mut self, text: String) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return; // degenerate reply — mechanical digest stays
        }
        let mut summary = trimmed.to_string();
        if summary.chars().count() > context::DIGEST_MAX_CHARS {
            let cut: String = summary.chars().take(context::DIGEST_MAX_CHARS).collect();
            summary = format!("{cut}{}", context::DIGEST_TRUNCATED);
        }
        self.digest_facts = vec![summary];
        self.refresh_context_estimate();
    }

    /// Attribution for summary-model calls: session + turn spend, but not
    /// `last_*` step values and not `turn_calls` (a summary is not a step).
    pub(crate) fn record_summary_usage(&mut self, usage: Option<&TokenUsage>) {
        if let Some(u) = usage {
            self.token_stats.session_prompt += u64::from(u.prompt_tokens.unwrap_or(0));
            self.token_stats.session_completion += u64::from(u.completion_tokens.unwrap_or(0));
            self.token_stats.turn_prompt += u64::from(u.prompt_tokens.unwrap_or(0));
            self.token_stats.turn_completion += u64::from(u.completion_tokens.unwrap_or(0));
        }
    }

    pub fn push_error(&mut self, content: impl Into<String>) {
        let content = content.into();
        crate::error_log::log_error("tui", &content);
        self.ui_history
            .lock()
            .unwrap()
            .push(UiMessage::with_role(UiRole::Error, content));
    }

    /// Append a fully-formed UI message (e.g. `/diff` replay rows).
    pub fn push_ui_message(&mut self, msg: UiMessage) {
        self.ui_history.lock().unwrap().push(msg);
    }

    pub fn finish_interrupt(&mut self) {
        remove_trailing_empty_assistant(&self.ui_history);
        self.finish_user_turn_api();
        self.push_system("Turn interrupted.");
    }

    /// `/cd` — switch workdir mid-session; rebuilds the system prompt for the new root.
    pub fn set_workdir(&mut self, workdir: Arc<Path>) {
        self.workdir = workdir;
        // `/cd` is a new root — a stale session cwd would leak the old tree.
        self.shell_policy.reset_session_cwd();
        self.ensure_system_prompt();
    }

    /// `/model` — swap the primary client mid-session; fallback/weak unchanged.
    /// The header reads `client.model()` at render, so no other state needs
    /// updating; context-window lookups use the active weak or primary model.
    pub fn set_client(&mut self, client: impl ModelClient + 'static) {
        self.client = Arc::new(client);
        self.refresh_context_estimate();
    }

    /// Model whose context window describes the next request — weak routing
    /// is the honest denominator while active. ACP session reporting reads
    /// this; fallback retries do not persist beyond the failed step.
    #[cfg(feature = "acp")]
    pub(crate) fn context_window_model(&self) -> &str {
        self.effective_model()
    }

    /// `[context].auto_summary` — spend a model call on the structured rolling
    /// summary whenever stored compaction drops whole turns.
    pub fn set_auto_summary(&mut self, on: bool) {
        self.auto_summary = on;
    }

    /// Auto-continue a step-capped turn with a bounded continuation turn.
    /// Default on.
    pub fn set_auto_continue(&mut self, on: bool) {
        self.auto_continue = on;
    }

    /// Auto-approve would-be approval prompts (shell y/n batches answer yes,
    /// write batches answer Always). Deny lists and `[[policy]]` still apply.
    pub fn set_auto_approve(&mut self, on: bool) {
        self.auto_approve = on;
    }

    pub fn set_fallback_client(&mut self, client: Option<impl ModelClient + 'static>) {
        self.fallback_client = client.map(|c| Arc::new(c) as Arc<dyn ModelClient>);
    }

    /// Model name used for read-only steps until a write/exec tool appears
    /// (`None` disables routing — every step uses the primary model).
    pub fn set_weak_model(&mut self, model: Option<String>) {
        self.weak_model = model;
        self.weak_active = false;
    }

    pub fn set_heal(&mut self, heal: Option<HealSetting>) {
        self.heal = heal;
    }

    /// Test hook for the session always-allow memory flag.
    pub fn set_writes_always_approved(&mut self, on: bool) {
        self.writes_always_approved = on;
    }

    /// Replace the write/edit `[[policy]]` rules (tests; future `/reload`).
    pub fn set_write_policy(&mut self, rules: Vec<crate::policy::PolicyRule>) {
        self.write_policy = rules;
    }

    pub fn set_format_command(&mut self, cmd: Option<String>) {
        self.format_cmd = cmd;
    }

    /// Plan/read-only mode (`/plan`, `--read-only`): write/exec tools are
    /// denied at the tool gate, and the rebuilt system prompt tells the
    /// model to explore and propose instead of discovering per-call.
    pub fn set_read_only(&mut self, on: bool) {
        if self.read_only == on {
            return;
        }
        self.read_only = on;
        self.ensure_system_prompt();
        self.push_system(if on {
            "Plan mode ON — file edits and shell commands are disabled."
        } else {
            "Plan mode OFF — file edits and shell commands are allowed again."
        });
    }

    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// One-shot plan mode for `/review` — restores prior mode when the turn ends.
    pub(crate) fn arm_read_only_turn(&mut self) {
        if self.read_only_turn_restore.is_some() {
            return;
        }
        let prev = self.read_only;
        if !prev {
            self.set_read_only(true);
        }
        self.read_only_turn_restore = Some(prev);
    }

    pub(crate) fn finish_read_only_turn(&mut self) {
        if let Some(prev) = self.read_only_turn_restore.take() {
            self.set_read_only(prev);
        }
    }

    pub fn set_shell_policy(&mut self, policy: ShellPolicy) {
        self.shell_policy = policy;
        self.ensure_system_prompt();
    }

    pub fn set_skill_catalog(&mut self, catalog: SkillCatalog) {
        self.skill_catalog = catalog;
        self.ensure_system_prompt();
    }

    pub fn skill_catalog(&self) -> &SkillCatalog {
        &self.skill_catalog
    }

    /// `/rewind n` — truncate API + UI history back n complete user turns.
    /// Truncates at a `User` boundary so tool_call pairs are never split.
    /// Returns the number of turns actually dropped.
    pub fn rewind_turns(&mut self, n: usize) -> usize {
        let n = n.max(1);
        let cut = nth_last_user_index(&self.api_history, n);
        let Some(api_cut) = cut else {
            return 0;
        };
        // Count turns being removed for the report.
        let dropped = self.api_history[api_cut..]
            .iter()
            .filter(|m| m.role == crate::chat::ApiRole::User)
            .count()
            .max(1);
        let api_tail = self.api_history.split_off(api_cut);
        self.active_user_expansion = None;
        let mut ui = self.ui_history.lock().unwrap();
        let (ui_len, ui_tail) = match nth_last_ui_user_index(&ui, n) {
            Some(ui_cut) => (ui_cut, ui.split_off(ui_cut)),
            None => (ui.len(), Vec::new()),
        };
        drop(ui);
        // Non-destructive: the detached tail becomes a swap-restoreable branch.
        self.branches.push(crate::chat::TurnBranch {
            api_len: api_cut,
            ui_len,
            api_tail,
            ui_tail,
        });
        self.context_warned_above = 0;
        self.refresh_context_estimate();
        dropped
    }

    pub fn branches(&self) -> &[crate::chat::TurnBranch] {
        &self.branches
    }

    /// Swap the current history tail for branch `i`: truncate to the branch's
    /// fork point, append its tail, and stash the replaced tail as a new
    /// branch (switching branches is itself reversible). Returns the
    /// restored user-turn count, or `None` for a bad index.
    pub fn restore_branch(&mut self, i: usize) -> Option<usize> {
        let b = self.branches.get(i)?.clone();
        let api_cut = b.api_len.min(self.api_history.len());
        let api_tail = self.api_history.split_off(api_cut);
        let mut ui = self.ui_history.lock().unwrap();
        let ui_cut = b.ui_len.min(ui.len());
        let ui_tail = ui.split_off(ui_cut);
        if api_tail.is_empty() && ui_tail.is_empty() {
            self.branches.remove(i);
        } else {
            self.branches[i] = crate::chat::TurnBranch {
                api_len: api_cut,
                ui_len: ui_cut,
                api_tail,
                ui_tail,
            };
        }
        self.api_history.extend(b.api_tail);
        ui.extend(b.ui_tail);
        drop(ui);
        self.context_warned_above = 0;
        self.refresh_context_estimate();
        Some(
            self.api_history
                .iter()
                .filter(|m| m.role == crate::chat::ApiRole::User)
                .count(),
        )
    }

    pub fn clear_conversation(&mut self) {
        self.active_user_expansion = None;
        self.api_history.clear();
        self.api_history.push(ApiMessage::system(system_prompt(
            &self.workdir,
            &self.shell_policy,
            &self.skill_catalog,
            self.read_only,
            &self.mcp_names,
        )));
        let mut ui = self.ui_history.lock().unwrap();
        ui.clear();
        ui.push(UiMessage::with_role(
            UiRole::System,
            "Conversation cleared.",
        ));
        drop(ui);
        self.token_stats = TokenStats::default();
        self.turn_skills.clear();
        self.changed_files.clear();
        self.branches.clear();
        self.digest_facts.clear();
        self.nested_rules_seen.clear();
        self.pending_summary = None;
        self.context_warned_above = 0;
        self.wire_window_noted = false;
        self.refresh_context_estimate();
    }
}

/// Index where the `n`th-from-last `User` message starts; clamps to the first
/// user turn when fewer than `n` exist. `None` when no user messages at all.
fn nth_last_user_index(history: &[ApiMessage], n: usize) -> Option<usize> {
    let mut seen = 0usize;
    for (i, m) in history.iter().enumerate().rev() {
        if m.role == crate::chat::ApiRole::User {
            seen += 1;
            if seen == n {
                return Some(i);
            }
        }
    }
    history
        .iter()
        .position(|m| m.role == crate::chat::ApiRole::User)
}

fn nth_last_ui_user_index(ui: &[UiMessage], n: usize) -> Option<usize> {
    let mut seen = 0usize;
    for (i, m) in ui.iter().enumerate().rev() {
        if m.role == UiRole::User {
            seen += 1;
            if seen == n {
                return Some(i);
            }
        }
    }
    ui.iter().position(|m| m.role == UiRole::User)
}

#[cfg(test)]
mod streaming_tests {
    use std::path::Path;
    use std::sync::Arc;

    use crate::agent::context::tokens::estimate_context_tokens;
    use crate::chat::{ApiMessage, ApiRole, FunctionCall, ToolCall, UiMessage, UiRole};
    use crate::provider::LlmClient;
    use crate::tools::ShellPolicy;

    use super::Agent;

    #[test]
    fn from_config_wires_fallback_and_weak() {
        let cfg = crate::config::AppConfig {
            model: "main".into(),
            fallback_model: Some("fb".into()),
            weak_model: Some("weak".into()),
            thinking: Some("high".into()),
            base_url: "http://x".into(),
            api_key: "k".into(),
            ..crate::config::AppConfig::test()
        };
        let agent = Agent::from_config(&cfg, Arc::from(Path::new(".")));
        assert_eq!(agent.client.model(), "main");
        assert!(agent.fallback_client.is_some());
        assert_eq!(agent.fallback_client.as_ref().unwrap().model(), "fb");
        assert_eq!(agent.weak_model.as_deref(), Some("weak"));
        assert_eq!(agent.thinking.as_deref(), Some("high"));

        let mut slim = cfg.clone();
        slim.fallback_model = None;
        slim.weak_model = None;
        let agent = Agent::from_config(&slim, Arc::from(Path::new(".")));
        assert!(agent.fallback_client.is_none() && agent.weak_model.is_none());
    }

    #[test]
    fn streaming_assistant_chars_counts_unicode_scalars() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());
        assert_eq!(agent.streaming_assistant_chars(), 0);

        agent
            .ui_history
            .lock()
            .unwrap()
            .push(UiMessage::with_role(UiRole::User, "hi"));
        assert_eq!(agent.streaming_assistant_chars(), 0);

        agent
            .ui_history
            .lock()
            .unwrap()
            .push(UiMessage::with_role(UiRole::Assistant, "αβ"));
        assert_eq!(agent.streaming_assistant_chars(), 2);
    }

    #[test]
    fn streaming_assistant_chars_uses_last_assistant_only() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());
        let ui = agent.ui_history.lock().unwrap();
        drop(ui);
        {
            let mut ui = agent.ui_history.lock().unwrap();
            ui.push(UiMessage::with_role(UiRole::Assistant, "old"));
            ui.push(UiMessage::with_role(UiRole::Assistant, "new"));
        }
        assert_eq!(agent.streaming_assistant_chars(), 3);
    }

    #[test]
    fn auto_compact_prunes_oversized_history() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());

        let big_call = || ApiMessage {
            role: ApiRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "c".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "write_file".into(),
                    arguments: "x".repeat(60_000),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        };
        for i in 0..8 {
            agent.api_history.push(ApiMessage::user(format!("u{i}")));
            agent.api_history.push(big_call());
            agent.api_history.push(ApiMessage::tool_result(
                format!("t{i}"),
                "write_file",
                "b".repeat(6_000),
            ));
        }
        // Raw stored history (not the bounded wire estimate) must exceed the cap.
        let before = estimate_context_tokens(&agent.api_history);
        assert!(before > 64_000, "fixture should exceed the hard cap");
        let len_before = agent.api_history.len();

        agent.auto_compact_context();

        assert!(estimate_context_tokens(&agent.api_history) < before);
        assert!(agent.api_history.len() < len_before);
        // The in-flight (most recent) user turn is never dropped.
        let last_user = agent
            .api_history
            .iter()
            .rposition(|m| m.role == ApiRole::User)
            .unwrap();
        assert_eq!(agent.api_history[last_user].text_content().unwrap(), "u7");
        // And the history fits under the hard cap.
        assert!(estimate_context_tokens(&agent.api_history) <= 64_000);
    }

    #[test]
    fn thrash_note_counts_stubs_across_compactions() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());
        agent.begin_user_turn("read a big file twice".into());
        for i in 0..10 {
            agent.api_history.push(ApiMessage::tool_result(
                format!("t{i}"),
                "read_file",
                "b".repeat(14_000),
            ));
        }
        agent.auto_compact_context();
        // Counter accumulates this turn's stubbed results (≥1 when the raw
        // estimate is past the stub threshold; reset on the next turn).
        assert!(
            agent.turn_compact_thrases > 0,
            "stub count {} should grow",
            agent.turn_compact_thrases
        );
        agent.begin_user_turn("next task".into());
        assert_eq!(agent.turn_compact_thrases, 0);
        assert!(!agent.thrash_noted);
    }

    #[test]
    fn rewind_drops_turns_at_user_boundary() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());
        for i in 0..3 {
            agent.api_history.push(ApiMessage::user(format!("u{i}")));
            agent
                .api_history
                .push(ApiMessage::tool_result(format!("t{i}"), "read_file", "b"));
        }
        {
            let mut ui = agent.ui_history.lock().unwrap();
            ui.push(UiMessage::with_role(UiRole::User, "u2"));
            ui.push(UiMessage::with_role(UiRole::Assistant, "a2"));
        }

        assert_eq!(agent.rewind_turns(1), 1);
        // sys + u0/t0 + u1/t1 remain; the u2 turn and its tools are gone.
        assert_eq!(agent.api_history.len(), 5);
        assert_eq!(
            agent.api_history.last().unwrap().name.as_deref(),
            Some("read_file")
        );
        assert!(
            agent
                .ui_history
                .lock()
                .unwrap()
                .iter()
                .all(|m| m.role != UiRole::User)
        );
    }

    #[test]
    fn restore_session_rebuilds_changed_files() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());
        let mut diff_row = UiMessage::tool_result("write_file", "{}", "wrote", None);
        diff_row.file_diff = Some(crate::chat::FileDiffUi {
            path: "src/x.rs".into(),
            unified: String::new(),
            lines_added: 1,
            lines_removed: 0,
            is_new_file: false,
        });
        let saved = crate::session::SessionFile {
            version: 1,
            workdir: std::path::PathBuf::from("."),
            api_history: vec![ApiMessage::user("u")],
            ui_history: vec![UiMessage::with_role(UiRole::User, "u"), diff_row],
            token_stats: Default::default(),
            branches: vec![],
            digest_facts: vec![],
            nested_rules_seen: vec![],
        };
        agent.restore_session(saved);
        let files: Vec<&String> = agent.changed_files().collect();
        assert_eq!(files, ["src/x.rs"]);
    }

    #[test]
    fn rewind_more_than_available_drops_all_turns() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());
        for i in 0..2 {
            agent.api_history.push(ApiMessage::user(format!("u{i}")));
            agent
                .api_history
                .push(ApiMessage::tool_result(format!("t{i}"), "read_file", "b"));
        }
        assert_eq!(agent.rewind_turns(5), 2);
        assert_eq!(agent.api_history.len(), 1); // system prompt only
        assert_eq!(agent.rewind_turns(1), 0); // nothing left to rewind
    }

    #[test]
    fn rewind_tail_is_restorable_via_branch() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());
        for i in 0..2 {
            agent.api_history.push(ApiMessage::user(format!("u{i}")));
            agent
                .api_history
                .push(ApiMessage::tool_result(format!("t{i}"), "read_file", "b"));
        }
        {
            let mut ui = agent.ui_history.lock().unwrap();
            ui.push(UiMessage::with_role(UiRole::User, "u1"));
            ui.push(UiMessage::with_role(UiRole::Assistant, "a1"));
        }

        assert_eq!(agent.rewind_turns(1), 1);
        assert_eq!(agent.api_history.len(), 3); // sys + u0/t0
        assert_eq!(agent.branches().len(), 1);

        // A new turn after the rewind: restoring must swap, not lose it.
        agent.api_history.push(ApiMessage::user("new"));
        assert_eq!(agent.restore_branch(0), Some(2));
        // sys + u0/t0 + u1/t1 restored; "new" became the branch tail.
        assert_eq!(agent.api_history.len(), 5);
        assert_eq!(agent.branches().len(), 1);
        assert_eq!(
            agent.branches()[0].api_tail[0].text_content().unwrap(),
            "new"
        );

        // Swap back: the original tail returns, "new" comes back.
        assert_eq!(agent.restore_branch(0), Some(2));
        assert_eq!(agent.api_history.len(), 4);
        assert_eq!(
            agent.api_history.last().unwrap().text_content().unwrap(),
            "new"
        );
        assert_eq!(agent.branches().len(), 1);
    }

    #[test]
    fn read_only_turn_restores_prior_mode() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());
        assert!(!agent.read_only());
        agent.arm_read_only_turn();
        assert!(agent.read_only());
        agent.finish_read_only_turn();
        assert!(!agent.read_only());

        agent.set_read_only(true);
        agent.arm_read_only_turn();
        assert!(agent.read_only());
        agent.finish_read_only_turn();
        assert!(agent.read_only(), "stays in plan mode when already on");
    }

    #[test]
    fn apply_summary_replaces_facts_chains_and_caps() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());
        assert!(
            !agent.queue_summary(None),
            "no digest yet — nothing to summarize"
        );

        agent.push_digest_fact("- asked: \"task a\"".into());
        agent.apply_summary_text("## Goal\nship task a".into());
        assert_eq!(agent.digest_facts(), &["## Goal\nship task a".to_string()]);

        // Later drops append after the summary — chained by construction.
        agent.push_digest_fact("- asked: \"task b\"".into());
        assert_eq!(agent.digest_facts().len(), 2);

        // Degenerate reply keeps the digest as-is.
        agent.apply_summary_text("   \n".into());
        assert_eq!(agent.digest_facts().len(), 2);

        // Oversized summaries are truncated, not rejected.
        let big = "z".repeat(crate::agent::context::DIGEST_MAX_CHARS + 100);
        agent.apply_summary_text(big);
        assert_eq!(agent.digest_facts().len(), 1);
        assert!(agent.digest_facts()[0].ends_with(crate::agent::context::DIGEST_TRUNCATED));
    }

    #[test]
    fn clear_conversation_resets_digest_and_summary() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());
        agent.push_digest_fact("- asked: \"task a\"".into());
        agent.pending_summary = Some(agent.summary_job(Some("focus".into())));
        agent.clear_conversation();
        assert!(agent.digest_facts().is_empty());
        assert!(agent.pending_summary.is_none());
    }

    #[test]
    fn restore_session_restores_digest_facts() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());
        let saved = crate::session::SessionFile {
            version: 1,
            workdir: std::path::PathBuf::from("."),
            api_history: vec![ApiMessage::user("u")],
            ui_history: vec![UiMessage::with_role(UiRole::User, "u")],
            token_stats: Default::default(),
            branches: vec![],
            digest_facts: vec!["## Goal\nresumed task".to_string()],
            nested_rules_seen: vec![],
        };
        agent.restore_session(saved);
        assert_eq!(agent.digest_facts(), &["## Goal\nresumed task".to_string()]);
        // …and the restored digest reaches the wire system prompt.
        let wire = agent.messages_for_request();
        assert!(
            wire[0]
                .text_content()
                .unwrap()
                .contains("earlier conversation digest")
        );
    }

    #[test]
    fn effective_model_follows_weak_routing() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "main".into());
        let mut agent = Agent::new(client, Arc::from(Path::new(".")), ShellPolicy::default());
        assert_eq!(agent.effective_model(), "main");
        agent.set_weak_model(Some("weak".into()));
        agent.weak_active = true;
        assert_eq!(agent.effective_model(), "weak");
    }
}
