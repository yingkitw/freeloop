use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use tokio::sync::{mpsc, watch};

use crate::chat::{ApiMessage, ChatRequest, TokenUsage, UiMessage, UiRole};
use crate::provider::{ModelClient, is_interrupted};
use crate::tools::{ShellPolicy, command_for_approval, execute_tool, tool_schemas};
use crate::tui::AgentEvent;

use super::approval::{ShellGate, ask_user_outcome, resolve_shell_gate, spawn_agent_outcome};
use super::helpers::{
    MAX_TOOL_STEPS, append_assistant_delta, append_thinking_delta, normalize_assistant_text,
    remove_trailing_empty_assistant, truncate_tool_ui,
};
use super::{Agent, ObserveEvent};

/// Tool steps per user turn before the step cap (`run_turn_steps` → StepCap).
/// With `[context]`-style auto-continue on (default), a StepCap is not an
/// error: the turn is closed and re-entered with a continuation turn up to
/// `MAX_AUTO_CONTINUES` times, so long multi-task sessions finish instead of
/// dying mid-task.
const MAX_AUTO_CONTINUES: u32 = 3;

/// The canned wire-only user nudge sent once after an empty reply — the
/// model sees its own empty assistant message plus this on the re-ask.
const EMPTY_REPLY_NUDGE: &str = "(your previous reply was empty — respond to the task now)";

/// What one run of the step loop produced.
enum StepOutcome {
    /// The model replied with text — the turn finished normally.
    Done(String),
    /// `MAX_TOOL_STEPS` exhausted while the model was still calling tools.
    StepCap,
}

impl Agent {
    pub(crate) fn begin_user_turn(&mut self, user_text: String) {
        self.heal_ran = 0;
        self.turn_compact_thrases = 0;
        self.thrash_noted = false;
        self.weak_active = self.weak_model.is_some();
        self.turn_started = Some(std::time::Instant::now());
        self.token_stats.begin_turn();
        self.ui_history
            .lock()
            .unwrap()
            .push(UiMessage::with_role(UiRole::User, user_text.clone()));
        let api_full = crate::skills::api_user_content(
            &self.workdir,
            &user_text,
            &self.skill_catalog,
            self.shell_policy.read_roots(),
        );
        self.active_user_expansion = super::context::user_expansion_suffix(&api_full, &user_text);
        // `$id` tokens that resolved to catalog skills — the attach is silent
        // on the wire, so record it for the status bar + transcript note.
        self.turn_skills = crate::skills::collect_skill_invocations(&user_text)
            .into_iter()
            .filter(|id| self.skill_catalog.skills.iter().any(|s| &s.id == id))
            .collect();
        self.api_history.push(ApiMessage::user(user_text));
        self.record_send_estimate(&api_full);
        if !self.turn_skills.is_empty() {
            let names = self
                .turn_skills
                .iter()
                .map(|id| format!("${id}"))
                .collect::<Vec<_>>()
                .join(", ");
            self.push_system(format!("skills attached: {names}"));
        }
        self.refresh_context_estimate();
        self.maybe_context_pressure_sys();
    }

    /// Pull queued steering lines into the conversation as ordinary user
    /// messages (same expansion as a submitted turn). Lines starting with
    /// `/` or `!` stay in the queue — they're local commands, not steering —
    /// and so do **pipeline** lines (`+ text`): they wait for the turn to
    /// end, then `pump_queued` sends them to the next task.
    fn drain_steering(
        &mut self,
        steer: &std::sync::Mutex<std::collections::VecDeque<super::QueuedLine>>,
    ) {
        let mut lines = Vec::new();
        {
            let mut q = steer.lock().unwrap();
            let mut i = 0;
            while i < q.len() {
                let line = &q[i];
                if line.pipeline || line.text.trim_start().starts_with(['/', '!']) {
                    i += 1;
                } else {
                    lines.push(q.remove(i).unwrap());
                }
            }
        }
        for line in lines {
            self.begin_user_turn(line.text);
        }
    }

    /// Headless turn (exec and unsupported ACP clients): no approval UI —
    /// shell commands that would need a prompt are denied.
    pub async fn run_user_turn_headless(
        agent: Arc<tokio::sync::Mutex<Self>>,
        user_text: String,
        on: impl FnMut(ObserveEvent<'_>) + Send,
    ) -> Result<String> {
        let (_stop, cancel) = watch::channel(false);
        Self::run_user_turn_shared(agent, user_text, on, cancel, None, None).await
    }

    pub async fn run_user_turn_shared(
        agent: Arc<tokio::sync::Mutex<Self>>,
        user_text: String,
        on: impl FnMut(ObserveEvent<'_>) + Send,
        cancel: watch::Receiver<bool>,
        ui_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        steer: Option<&Arc<std::sync::Mutex<std::collections::VecDeque<super::QueuedLine>>>>,
    ) -> Result<String> {
        Self::run_user_turn_shared_with_ask(agent, user_text, on, cancel, ui_tx, None, steer).await
    }

    /// Shared turn path with an independent `ask_user` channel. ACP uses this
    /// to support elicitation without making shell approval interactive.
    pub async fn run_user_turn_shared_with_ask(
        agent: Arc<tokio::sync::Mutex<Self>>,
        user_text: String,
        on: impl FnMut(ObserveEvent<'_>) + Send,
        cancel: watch::Receiver<bool>,
        ui_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        ask_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        steer: Option<&Arc<std::sync::Mutex<std::collections::VecDeque<super::QueuedLine>>>>,
    ) -> Result<String> {
        let out = Self::run_user_turn_shared_inner(
            agent.clone(),
            user_text,
            on,
            cancel,
            ui_tx,
            ask_tx,
            steer,
        )
        .await;
        if ui_tx.is_none()
            && let Err(error) = &out
            && !crate::provider::is_interrupted(error)
        {
            crate::error_log::log_error("turn", &format!("{error:#}"));
        }
        agent.lock().await.finish_read_only_turn();
        out
    }

    async fn run_user_turn_shared_inner(
        agent: Arc<tokio::sync::Mutex<Self>>,
        user_text: String,
        mut on: impl FnMut(ObserveEvent<'_>) + Send,
        cancel: watch::Receiver<bool>,
        ui_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        ask_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        steer: Option<&Arc<std::sync::Mutex<std::collections::VecDeque<super::QueuedLine>>>>,
    ) -> Result<String> {
        {
            let mut g = agent.lock().await;
            g.begin_user_turn(user_text);
        }

        // Auto-continue: a turn that exhausts the tool-step cap mid-task is
        // not an error — the model was making progress. Close the turn and
        // re-enter with a continuation user turn (bounded by budget + config;
        // cancel-aware because the inner loop re-checks `cancel` each step).
        for continuation in 0..=MAX_AUTO_CONTINUES {
            match Self::run_turn_steps(&agent, &mut on, cancel.clone(), ui_tx, ask_tx, steer)
                .await?
            {
                StepOutcome::Done(reply) => return Ok(reply),
                StepOutcome::StepCap => {
                    let enabled = agent.lock().await.auto_continue;
                    if !enabled || continuation >= MAX_AUTO_CONTINUES {
                        let msg = format!("Stopped after {MAX_TOOL_STEPS} tool steps.");
                        let mut g = agent.lock().await;
                        g.push_error(msg.clone());
                        g.finish_user_turn_api();
                        return Ok(msg);
                    }
                    {
                        let mut g = agent.lock().await;
                        g.finish_user_turn_api();
                        g.push_system(format!(
                            "auto-continue {}/{MAX_AUTO_CONTINUES} — step cap hit; continuing the task",
                            continuation + 1
                        ));
                        g.begin_user_turn(Self::continuation_prompt(continuation + 1));
                    }
                }
            }
        }
        unreachable!("continuation loop returns or continues the budget")
    }

    /// The canned user message that re-enters a step-capped turn.
    fn continuation_prompt(n: u32) -> String {
        format!(
            "(auto-continue {n}/{MAX_AUTO_CONTINUES}) You hit the tool-step limit while \
             working on the task. Continue exactly where you stopped."
        )
    }

    async fn run_turn_steps(
        agent: &Arc<tokio::sync::Mutex<Self>>,
        mut on: impl FnMut(ObserveEvent<'_>) + Send,
        cancel: watch::Receiver<bool>,
        ui_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        ask_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        steer: Option<&Arc<std::sync::Mutex<std::collections::VecDeque<super::QueuedLine>>>>,
    ) -> Result<StepOutcome> {
        // One bounded empty-reply recovery per turn (harness parity) — see
        // the `calls.is_empty()` branch below.
        let mut empty_recovered = false;
        for _step in 0..MAX_TOOL_STEPS {
            if *cancel.borrow() {
                anyhow::bail!(crate::provider::INTERRUPTED);
            }
            // Steering (pi-style): lines queued while busy are injected as
            // user messages at this step boundary, so the model can
            // course-correct mid-run. Slash/bang lines stay queued — they
            // dispatch locally after the run, not to the model.
            if let Some(steer) = steer {
                agent.lock().await.drain_steering(steer);
            }

            let (
                client,
                fallback,
                request,
                ui_history,
                workdir,
                shell_policy,
                summary_job,
                auto_approve,
            ) = {
                let mut g = agent.lock().await;
                let request = g.build_chat_request();
                // Stage-2 rolling summary may have been queued by the
                // compaction above (auto drops with `[context].auto_summary`)
                // or by `/compact <focus>` — generated off the lock, then the
                // request is rebuilt with the updated digest.
                let summary_job = g.take_pending_summary();
                (
                    g.client.clone(),
                    g.fallback_client.clone(),
                    request,
                    g.ui_transcript(),
                    Arc::clone(&g.workdir),
                    g.shell_policy.clone(),
                    summary_job,
                    g.auto_approve,
                )
            };
            let request = if let Some(job) = summary_job {
                match Self::generate_summary(&client, &job, &cancel).await {
                    Ok((text, usage)) => {
                        let mut g = agent.lock().await;
                        g.apply_summary_text(text);
                        g.record_summary_usage(usage.as_ref());
                    }
                    Err(e) => {
                        agent.lock().await.push_system(format!(
                            "context summary failed — mechanical digest kept ({e:#})"
                        ));
                    }
                }
                agent.lock().await.build_chat_request()
            } else {
                request
            };

            let result = Self::fetch_model_message(
                &client,
                fallback.as_ref(),
                request,
                &ui_history,
                &mut on,
                cancel.clone(),
            )
            .await;
            // Tier B — one recover-and-retry on a full context window: compact
            // stored history to the wire budget (digest records dropped turns),
            // then re-ask once. Any second failure surfaces untouched.
            let (message, finish_reason, usage) = match result {
                Err(e)
                    if !crate::provider::is_interrupted(&e)
                        && crate::provider::is_context_overflow(&e) =>
                {
                    let mut g = agent.lock().await;
                    g.push_system("context overflow — compacting history and retrying once");
                    g.recover_overflow();
                    let retry = g.build_chat_request();
                    drop(g);
                    Self::fetch_model_message(
                        &client,
                        fallback.as_ref(),
                        retry,
                        &ui_history,
                        &mut on,
                        cancel.clone(),
                    )
                    .await?
                }
                other => other?,
            };

            // Approval prompt must run with the mutex FREE: the TUI needs
            // `blocking_lock` to draw the banner and read the y/n reply.
            let calls = message.tool_calls.clone().unwrap_or_default();
            let shell_verdict = super::approval::resolve_shell_approvals(
                &calls,
                &shell_policy,
                ui_tx,
                auto_approve,
            )
            .await?;
            // Write/edit gating resolves in strict order — `[[policy]]`
            // rules FIRST (deny beats everything: no prompt, no memory, no
            // always-verdict can rescue a denied write), then the session
            // always-allow memory, then the interactive prompt covering
            // only the calls no rule decided. The prompt rides either
            // consumer: the TUI (ui_tx) or the ACP permission bridge.
            let (write_policy, writes_always) = {
                let g = agent.lock().await;
                (
                    g.write_policy.clone(),
                    g.writes_always_approved || g.auto_approve,
                )
            };
            let write_gates: Vec<crate::policy::WriteCallGate> = calls
                .iter()
                .map(|c| {
                    if super::approval::WRITE_TOOLS.contains(&c.function.name.as_str()) {
                        crate::policy::gate_write_call(
                            &write_policy,
                            &c.function.name,
                            &c.function.arguments,
                        )
                    } else {
                        crate::policy::WriteCallGate::Interactive
                    }
                })
                .collect();
            let interactive: Vec<crate::chat::ToolCall> = calls
                .iter()
                .zip(&write_gates)
                .filter(|(_, g)| **g == crate::policy::WriteCallGate::Interactive)
                .map(|(c, _)| c.clone())
                .collect();
            let write_verdict = if writes_always {
                None
            } else {
                let verdict = super::approval::resolve_write_approvals(
                    &workdir,
                    &interactive,
                    ui_tx.or(ask_tx),
                    auto_approve,
                )
                .await?;
                if verdict == Some(crate::tui::WriteVerdict::Always) {
                    agent.lock().await.writes_always_approved = true;
                }
                verdict
            };

            if calls.is_empty() {
                let empty_text = message
                    .text_content()
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty();
                if empty_text && !empty_recovered {
                    // Bounded recovery (harness parity): an empty reply with
                    // no tool calls gets ONE nudge-and-retry. Record the
                    // empty assistant message (keeps wire role alternation),
                    // append a canned wire-only user nudge, and consume this
                    // step — the next iteration re-asks through the same
                    // cancel checks and step budget. A second empty reply
                    // ends the turn exactly as before.
                    empty_recovered = true;
                    let mut g = agent.lock().await;
                    g.after_model_response(usage.as_ref(), finish_reason.as_deref());
                    g.record_empty_reply_recovery();
                    continue;
                }
                let mut g = agent.lock().await;
                g.after_model_response(usage.as_ref(), finish_reason.as_deref());
                return Ok(StepOutcome::Done(g.finish_text_turn(message)));
            }

            {
                let mut g = agent.lock().await;
                g.after_model_response(usage.as_ref(), finish_reason.as_deref());
                g.record_tool_call_step(message);
                g.escalate_from_weak(&calls);
            }
            // Tools run without the agent mutex held: slow subprocess calls and
            // heal commands must not freeze the UI.
            for (call, write_gate) in calls.iter().zip(&write_gates) {
                execute_one_tool_shared(
                    agent,
                    &workdir,
                    &shell_policy,
                    &call.function.name,
                    &call.function.arguments,
                    &call.id,
                    shell_verdict,
                    write_verdict,
                    write_gate,
                    cancel.clone(),
                    &mut on,
                    ui_tx,
                    ask_tx,
                )
                .await?;
            }
            agent.lock().await.refresh_context_estimate();
        }

        Ok(StepOutcome::StepCap)
    }

    fn build_chat_request(&mut self) -> ChatRequest {
        // Effective model first — it names the context-window denominator
        // (`context_budgets`) AND the wire label stamped below.
        let model = if self.weak_active {
            self.weak_model.clone().unwrap_or_default()
        } else {
            self.client.model().to_string()
        };
        self.auto_compact_context();
        self.close_orphaned_tool_calls();
        let mut messages = self.messages_for_request();
        // One-time transparency note when the wire window first trims history.
        let wire_turns = super::context::user_turn_count(&messages);
        let history_turns = super::context::user_turn_count(&self.api_history);
        if wire_turns < history_turns && !self.wire_window_noted {
            self.wire_window_noted = true;
            self.push_system(format!(
                "context window: sending last {wire_turns} of {history_turns} turns to the model (history kept for /rewind; /clear resets)"
            ));
        }
        // Wire-only system-prompt label: name the model actually being asked
        // (weak vs primary — follows escalation, `/model` switches). pi v1.9.1:
        // unnamed models skip reasoning; the stored prompt stays model-free.
        super::context::stamp_model_label(&mut messages, &model);
        ChatRequest {
            model,
            messages,
            tools: Some(tool_schemas()),
            tool_choice: Some(serde_json::json!("auto")),
            stream: None,
            stream_options: None,
            reasoning_effort: self.thinking.clone(),
        }
    }

    /// One model fetch; on a non-interrupt error, retry once on the fallback client.
    async fn fetch_model_message(
        client: &Arc<dyn ModelClient>,
        fallback: Option<&Arc<dyn ModelClient>>,
        request: ChatRequest,
        ui_history: &Arc<Mutex<Vec<UiMessage>>>,
        on: &mut (impl FnMut(ObserveEvent<'_>) + Send),
        cancel: watch::Receiver<bool>,
    ) -> Result<crate::provider::ModelReply> {
        on(ObserveEvent::ModelWait);
        let mut on_apply = |apply: crate::provider::StreamApply| match apply {
            crate::provider::StreamApply::ContentDelta(text) => {
                append_assistant_delta(ui_history, &text, on)
            }
            crate::provider::StreamApply::ReasoningDelta(text) => {
                append_thinking_delta(ui_history, &text, on)
            }
            crate::provider::StreamApply::ToolArgumentsDelta { .. } => {}
        };
        match client
            .send(request.clone(), &mut on_apply, cancel.clone())
            .await
        {
            Err(e) if is_interrupted(&e) => Err(e),
            Err(e) => {
                let Some(fb) = fallback else { return Err(e) };
                ui_history.lock().unwrap().push(UiMessage::with_role(
                    UiRole::System,
                    format!("model error — retrying with fallback `{}`", fb.model()),
                ));
                let mut retry = request;
                retry.model = fb.model().to_string();
                super::context::stamp_model_label(&mut retry.messages, fb.model());
                fb.send(retry, &mut on_apply, cancel).await
            }
            ok => ok,
        }
    }

    /// Stage-2 rolling summary (pi compaction parity): one structured-summary
    /// call that replaces the mechanical digest. Input is the digest itself
    /// (it already holds the dropped turns' shape) plus the session's changed
    /// files; the previous summary is part of the digest — chained by
    /// construction. On failure the turn loop keeps the mechanical digest.
    async fn generate_summary(
        client: &Arc<dyn ModelClient>,
        job: &super::SummaryJob,
        cancel: &watch::Receiver<bool>,
    ) -> Result<(String, Option<TokenUsage>)> {
        let request = super::summary_chat_request(client.model(), job);
        let (message, _, usage) = client.send(request, &mut |_| {}, cancel.clone()).await?;
        let text = message
            .text_content()
            .unwrap_or_default()
            .trim()
            .to_string();
        Ok((text, usage))
    }

    fn after_model_response(&mut self, usage: Option<&TokenUsage>, finish_reason: Option<&str>) {
        super::context::tokens::apply_usage(&mut self.token_stats, usage);
        self.refresh_context_estimate();
        self.record_model_usage(usage);
        self.maybe_context_pressure_sys();
        if matches!(finish_reason, Some("length" | "max_tokens")) {
            self.push_system("Model stopped: output length limit.");
        }
    }

    /// Record an assistant tool-call message into API history; UI trailing
    /// empty streaming bubble is removed first.
    fn record_tool_call_step(&mut self, message: ApiMessage) {
        remove_trailing_empty_assistant(&self.ui_history);
        self.api_history.push(message);
    }

    /// Weak-model routing (craftine pattern): a `weak_model` serves steps until
    /// one calls a write/exec tool, then the rest of the turn runs on the
    /// primary model — the weak pick still executes, only later reasoning
    /// escalates. One `[sys]` note per escalation.
    fn escalate_from_weak(&mut self, calls: &[crate::chat::ToolCall]) {
        const WRITE_STEP_TOOLS: &[&str] =
            &["write_file", "patch_file", "multi_edit", "run_command"];
        if self.weak_active
            && calls.iter().any(|c| {
                WRITE_STEP_TOOLS.contains(&c.function.name.as_str())
                    || command_for_approval(&c.function.name, &c.function.arguments).is_some()
            })
        {
            self.weak_active = false;
            self.push_system(format!(
                "weak model → {} (write/exec tool called)",
                self.client.model()
            ));
        }
    }

    /// The canned wire-only user nudge sent once after an empty reply — the
    /// model sees its own empty assistant message plus this on the re-ask.
    fn record_empty_reply_recovery(&mut self) {
        self.api_history.push(ApiMessage {
            role: crate::chat::ApiRole::Assistant,
            content: Some(serde_json::Value::String(String::new())),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        });
        self.api_history.push(ApiMessage::user(EMPTY_REPLY_NUDGE));
        self.push_system("model returned an empty reply — one recovery request sent");
    }

    /// Normal (non-tool) assistant text: store in both histories, end the API turn.
    /// Empty means the same thing here as in the recovery branch: `None` and
    /// whitespace-only content both display as `(empty response)`.
    fn finish_text_turn(&mut self, message: ApiMessage) -> String {
        let text = normalize_assistant_text(match message.text_content().as_deref() {
            Some(t) if !t.trim().is_empty() => t,
            _ => "(empty response)",
        });
        let mut stored = message;
        stored.content = Some(serde_json::Value::String(text.clone()));
        self.api_history.push(stored);
        let streamed = self
            .ui_history
            .lock()
            .unwrap()
            .last()
            .is_some_and(|m| m.role == UiRole::Assistant && !m.content.is_empty());
        if streamed {
            let mut ui = self.ui_history.lock().unwrap();
            if let Some(last) = ui.last_mut()
                && last.role == UiRole::Assistant
            {
                last.content = text.clone();
            }
        } else {
            self.ui_history
                .lock()
                .unwrap()
                .push(UiMessage::with_role(UiRole::Assistant, text.clone()));
        }
        self.finish_user_turn_api();
        text
    }

    /// Show the tool row immediately as `◌ … running` so slow calls are
    /// visible; `record_tool_*` replaces this row in place with the result.
    fn start_tool_ui(&mut self, name: &str, args: &str) {
        let mut row = UiMessage::tool_result(name, args, "running…", None);
        row.pending = true;
        let mut ui = self.ui_history.lock().unwrap();
        ui.push(row);
        self.pending_tool = Some((ui.len() - 1, std::time::Instant::now()));
    }

    /// Replace the pending tool row (or push when none — e.g. restored paths).
    fn finish_tool_ui(&mut self, mut row: UiMessage) {
        if let Some((idx, started)) = self.pending_tool.take() {
            let mut ui = self.ui_history.lock().unwrap();
            if ui.get(idx).is_some_and(|m| m.pending) {
                row.elapsed_ms = Some(started.elapsed().as_millis() as u64);
                ui[idx] = row;
                return;
            }
        }
        self.ui_history.lock().unwrap().push(row);
    }

    /// Push a denied-tool result into both histories.
    fn record_tool_denial(&mut self, name: &str, args: &str, call_id: &str, msg: &str) {
        self.finish_tool_ui(UiMessage::tool_result(
            name,
            args,
            truncate_tool_ui(msg),
            None,
        ));
        self.api_history.push(ApiMessage::tool_result(
            call_id,
            name,
            super::context::truncate_tool_api(msg),
        ));
    }

    /// Push a tool result into both histories; flags prompt-injection patterns
    /// in the API copy and notifies the transcript.
    fn record_tool_outcome(
        &mut self,
        name: &str,
        args: &str,
        call_id: &str,
        body: &str,
        file_diff: Option<crate::chat::FileDiffUi>,
    ) {
        if let Some(diff) = &file_diff {
            self.changed_files.insert(diff.path.clone());
        }
        self.finish_tool_ui(UiMessage::tool_result(
            name,
            args,
            truncate_tool_ui(body),
            file_diff,
        ));
        let mut api_body = super::context::truncate_tool_api(body);
        // On-demand nested rules ride the API copy only (UI row unchanged —
        // same split as `@` attachments). Appended AFTER truncation so the
        // rules always land intact even when the tool body itself is capped.
        if NESTED_RULES_TOOLS.contains(&name) {
            api_body.push_str(&self.nested_rules_suffix(args));
        }
        if let Some(pat) = crate::tools::injection::detect(body) {
            self.push_system(format!(
                "tool `{name}` output matched injection pattern {pat:?} — flagged for the model"
            ));
            api_body = format!("{}{api_body}", crate::tools::injection::flag_prefix(pat));
        }
        self.api_history
            .push(ApiMessage::tool_result(call_id, name, api_body));
    }

    /// On-demand nested rules for a file tool's arguments: every rule file
    /// between the touched path and the workdir root (nearest first),
    /// each injected once per session (`nested_rules_seen` dedup). Returns
    /// the appended block (empty when nothing new applies).
    fn nested_rules_suffix(&mut self, args: &str) -> String {
        let mut out = String::new();
        for target in rule_target_paths(args) {
            for (rel, body) in super::workdir_context::nested_rules_for(&self.workdir, &target) {
                if self.nested_rules_seen.iter().any(|s| s == &rel) {
                    continue;
                }
                out.push_str(&format!("\n\n[rules: {rel}]\n{body}"));
                self.nested_rules_seen.push(rel);
            }
        }
        // Bounded: a sprawling session can't grow the list forever.
        while self.nested_rules_seen.len() > NESTED_RULES_SEEN_MAX {
            self.nested_rules_seen.remove(0);
        }
        out
    }
}

/// Path arguments a nested-rules load keys off: `path` (read/write/patch/
/// list_dir) plus every `patches[].path` (multi_edit). Unknown shapes are
/// skipped — the tools themselves reject them.
fn rule_target_paths(args: &str) -> Vec<std::path::PathBuf> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(args) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(p) = v.get("path").and_then(serde_json::Value::as_str) {
        out.push(std::path::PathBuf::from(p));
    }
    if let Some(patches) = v.get("patches").and_then(serde_json::Value::as_array) {
        for p in patches {
            if let Some(p) = p.get("path").and_then(serde_json::Value::as_str) {
                out.push(std::path::PathBuf::from(p));
            }
        }
    }
    out
}

/// `(command, needed_interactive_approval)` for `run_command` calls — audit context.
fn shell_ctx(name: &str, args: &str, policy: &ShellPolicy) -> Option<(String, bool)> {
    let cmd = crate::tools::command_for_approval(name, args)?;
    Some((cmd.clone(), policy.needs_interactive_approval(&cmd)))
}

fn audit_denied(workdir: &Path, ctx: &Option<(String, bool)>, headless: bool, msg: &str) {
    if let Some((cmd, _)) = ctx {
        let decision = if headless {
            "denied_headless"
        } else {
            "denied"
        };
        crate::audit::log_shell(workdir, cmd, decision, &crate::audit::result_head(msg));
    }
}

fn audit_outcome(workdir: &Path, ctx: &Option<(String, bool)>, bypass: bool, body: &str) {
    if let Some((cmd, needs)) = ctx {
        let decision = match (*needs, bypass) {
            (true, true) => "approved_bypass",
            (true, false) => "approved",
            _ => "auto",
        };
        crate::audit::log_shell(workdir, cmd, decision, &crate::audit::result_head(body));
    }
}

/// Shared path — the agent lives behind `Arc<Mutex>` (TUI). The mutex is only
/// held for short record/mutate sections; tool execution and heal subprocesses
/// run on `spawn_blocking` so neither the UI nor the tokio worker stalls.
#[allow(clippy::too_many_arguments)]
async fn execute_one_tool_shared(
    agent: &Arc<tokio::sync::Mutex<Agent>>,
    workdir: &Path,
    shell_policy: &ShellPolicy,
    name: &str,
    args: &str,
    call_id: &str,
    shell_verdict: Option<bool>,
    write_verdict: Option<crate::tui::WriteVerdict>,
    write_gate: &crate::policy::WriteCallGate,
    cancel: watch::Receiver<bool>,
    on: &mut (impl FnMut(ObserveEvent<'_>) + Send),
    ui_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
    ask_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
) -> Result<()> {
    on(ObserveEvent::ToolStart {
        name,
        arguments: args,
    });
    agent.lock().await.start_tool_ui(name, args);
    let ctx = shell_ctx(name, args, shell_policy);
    let read_only_denied = READ_ONLY_DENY.contains(&name)
        && !(name == "background_task" && crate::tools::background_read_only_operation(args));
    if agent.lock().await.read_only() && read_only_denied {
        let msg =
            "error: plan mode is on — file edits and shell commands are disabled (/plan to exit)";
        audit_denied(workdir, &ctx, ui_tx.is_none(), msg);
        on(ObserveEvent::ToolEnd { body: msg });
        agent
            .lock()
            .await
            .record_tool_denial(name, args, call_id, msg);
        return Ok(());
    }
    if let Some(msg) = super::approval::write_gate_denied(name, write_gate, write_verdict) {
        audit_denied(workdir, &ctx, ui_tx.is_none(), &msg);
        on(ObserveEvent::ToolEnd { body: &msg });
        agent
            .lock()
            .await
            .record_tool_denial(name, args, call_id, &msg);
        return Ok(());
    }
    let bypass = match resolve_shell_gate(name, args, shell_policy, shell_verdict, ui_tx.is_none())?
    {
        ShellGate::Denied(msg) => {
            audit_denied(workdir, &ctx, ui_tx.is_none(), &msg);
            on(ObserveEvent::ToolEnd { body: &msg });
            agent
                .lock()
                .await
                .record_tool_denial(name, args, call_id, &msg);
            return Ok(());
        }
        ShellGate::NotShell => false,
        ShellGate::Run { bypass_allowlist } => bypass_allowlist,
    };
    let outcome = match name {
        "web_fetch" => crate::tools::web::run(workdir, args, Some(&cancel)).await,
        "web_search" => crate::tools::web::run_search(args, Some(&cancel)).await,
        "ask_user" => ask_user_outcome(args, ui_tx, ask_tx, &cancel).await,
        "spawn_agent" => spawn_agent_outcome(agent, workdir, args, &cancel).await,
        "mcp_call" => crate::mcp::call_outcome(agent, args, &cancel).await,
        "lsp" => crate::lsp::call_outcome(agent, workdir, args, &cancel).await,
        _ => {
            let (wd, n, a, p) = (
                workdir.to_path_buf(),
                name.to_string(),
                args.to_string(),
                shell_policy.clone(),
            );
            let cancel_rx = cancel.clone();
            tokio::task::spawn_blocking(move || {
                execute_tool(&wd, &n, &a, &p, bypass, Some(&cancel_rx))
            })
            .await
            .unwrap_or_else(|e| crate::tools::ToolOutcome::ok(format!("error: tool join: {e}")))
        }
    };
    if loggable_tool_failure(&outcome.body) {
        crate::error_log::log_error("tool", &format!("{name}: {}", outcome.body));
    }
    audit_outcome(workdir, &ctx, bypass, &outcome.body);
    on(ObserveEvent::ToolEnd {
        body: &outcome.body,
    });
    let (fmt_cmd, heal_cmd) = {
        let mut g = agent.lock().await;
        g.record_tool_outcome(
            name,
            args,
            call_id,
            &outcome.body,
            outcome.file_diff.clone(),
        );
        (
            g.format_plan(name, &outcome.body, outcome.file_diff.as_ref()),
            g.heal_plan(name, &outcome.body),
        )
    };
    for (label, cmd) in [("fmt", fmt_cmd), ("heal", heal_cmd)]
        .into_iter()
        .filter_map(|(l, c)| c.map(|c| (l, c)))
    {
        on(ObserveEvent::ToolStart {
            name: label,
            arguments: &cmd,
        });
        let (wd, p) = (workdir.to_path_buf(), shell_policy.clone());
        let c = cmd.clone();
        let hook_cancel = cancel.clone();
        let body =
            tokio::task::spawn_blocking(move || run_heal_command(&wd, &c, &p, Some(&hook_cancel)))
                .await
                .unwrap_or_else(|e| format!("error: {label} join: {e}"));
        on(ObserveEvent::ToolEnd { body: &body });
        agent.lock().await.hook_record(label, &cmd, &body);
    }
    Ok(())
}

/// What lands in the bounded runtime error log. A non-zero `run_command`
/// exit is a RESULT the model acts on (a failing `cargo test` is the task,
/// not a failure — the model sees the full body either way), so it is never
/// logged. `error:`-prefixed bodies are tool/system-level failures (timeouts,
/// deny, path escapes) — those stay loggable.
fn loggable_tool_failure(body: &str) -> bool {
    body.starts_with("error:")
}

/// Write/edit tools whose success triggers the configured post-edit check.
const HEAL_TOOLS: &[&str] = &["write_file", "patch_file", "multi_edit"];

/// File-touching tools that pull nested `AGENTS.md`/`CLAUDE.md` rules into
/// their API result on demand (Codex/OpenCode/Claude Code monorepo parity).
/// `grep`/`glob_file_search` are deliberately excluded: scattered matches
/// don't mark a working area the way opening or editing a file does
/// (Claude Code counts Read/Write/Edit-equivalent tools only).
const NESTED_RULES_TOOLS: &[&str] = &[
    "read_file",
    "write_file",
    "patch_file",
    "multi_edit",
    "list_dir",
];
/// Cap on remembered injected rule files (FIFO past it).
const NESTED_RULES_SEEN_MAX: usize = 128;

/// Tools denied outright in plan/read-only mode (`/plan`, `--read-only`).
/// `todo_write` stays — it's session scratch, not a file or shell change.
const READ_ONLY_DENY: &[&str] = &[
    "write_file",
    "patch_file",
    "multi_edit",
    "run_command",
    "background_task",
    // MCP tools have unknown side effects — fail closed in plan mode.
    "mcp_call",
];

/// Run the configured heal/test command (bypasses the shell policy, 120s cap).
fn run_heal_command(
    workdir: &Path,
    command: &str,
    shell_policy: &ShellPolicy,
    cancel: Option<&watch::Receiver<bool>>,
) -> String {
    crate::tools::shell::run_command(
        workdir,
        crate::tools::RunCommandArgs {
            command: command.into(),
            timeout_secs: Some(120),
        },
        shell_policy,
        true,
        cancel,
    )
    .unwrap_or_else(|e| format!("error: {e:#}"))
}

impl Agent {
    /// Whether this tool outcome should trigger a heal run; bumps `heal_ran`
    /// and returns the configured command when so.
    fn heal_plan(&mut self, tool_name: &str, tool_body: &str) -> Option<String> {
        if !HEAL_TOOLS.contains(&tool_name) || tool_body.starts_with("error:") {
            return None;
        }
        let heal = self.heal.as_ref()?;
        if self.heal_ran >= heal.max_steps {
            return None;
        }
        self.heal_ran += 1;
        Some(heal.command.clone())
    }

    /// Whether this write outcome should trigger the configured formatter
    /// (`[shell].format_command`). `{path}` substitutes the diff path;
    /// otherwise the path is appended, single-quoted.
    fn format_plan(
        &mut self,
        tool_name: &str,
        tool_body: &str,
        diff: Option<&crate::chat::FileDiffUi>,
    ) -> Option<String> {
        if !HEAL_TOOLS.contains(&tool_name) || tool_body.starts_with("error:") {
            return None;
        }
        let cmd = self.format_cmd.as_ref()?;
        let path = diff?.path.clone();
        if cmd.contains("{path}") {
            Some(cmd.replace("{path}", &path))
        } else {
            Some(format!("{cmd} '{}'", path.replace('\'', "'\\''")))
        }
    }

    /// Record a post-edit hook run's output (`fmt` or `heal`): transcript row
    /// plus model feedback on failure. Heal failures ask for a fix; fmt
    /// failures just report — the model decides whether to act.
    fn hook_record(&mut self, label: &str, command: &str, body: &str) {
        if !body.starts_with("exit=0") {
            crate::error_log::log_error(
                "hook",
                &format!(
                    "{label} failed for `{command}`: {}",
                    crate::audit::result_head(body)
                ),
            );
        }
        self.ui_history.lock().unwrap().push(UiMessage::tool_result(
            label,
            command.to_string(),
            truncate_tool_ui(body),
            None,
        ));
        if body.starts_with("exit=0") {
            self.push_system(format!("{label} ok: `{command}`"));
            return;
        }
        let hint = if label == "heal" {
            " — fix the errors before continuing"
        } else {
            ""
        };
        let mut api = format!(
            "[{label}] `{command}` failed after your edit{hint}.\n{}",
            super::context::truncate_tool_api(body)
        );
        if let Some(pat) = crate::tools::injection::detect(body) {
            self.push_system(format!(
                "{label} output matched injection pattern {pat:?} — flagged for the model"
            ));
            api = format!("{}{api}", crate::tools::injection::flag_prefix(pat));
        }
        self.api_history.push(ApiMessage::user(api));
    }
}

#[cfg(test)]
mod heal_tests {
    use super::*;
    use crate::agent::HealSetting;
    use crate::provider::LlmClient;
    use std::sync::Arc;

    fn make_agent(command: Option<&str>, max_steps: u32) -> Agent {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut agent = Agent::new(
            client,
            Arc::from(std::path::Path::new(".")),
            ShellPolicy::default(),
        );
        if let Some(cmd) = command {
            agent.set_heal(Some(HealSetting {
                command: cmd.into(),
                max_steps,
            }));
        }
        agent
    }

    /// Test shim: plan → run → record in one call (sync path).
    fn run_heal(agent: &mut Agent, workdir: &Path, tool: &str, body: &str) {
        if let Some(cmd) = agent.heal_plan(tool, body) {
            let out = run_heal_command(workdir, &cmd, &agent.shell_policy.clone(), None);
            agent.hook_record("heal", &cmd, &out);
        }
    }

    #[test]
    fn heal_failure_appends_user_message() {
        let dir = std::env::temp_dir();
        let mut agent = make_agent(Some("exit 7"), 3);
        let before = agent.api_history.len();
        run_heal(&mut agent, &dir, "write_file", "wrote");
        assert_eq!(agent.api_history.len(), before + 1);
        let last = agent.api_history.last().unwrap();
        assert!(matches!(last.role, crate::chat::ApiRole::User));
        assert!(last.text_content().unwrap().contains("[heal]"));
        assert_eq!(agent.heal_ran, 1);
    }

    #[test]
    fn heal_success_stays_out_of_api_history() {
        let dir = std::env::temp_dir();
        let mut agent = make_agent(Some("true"), 3);
        let before = agent.api_history.len();
        run_heal(&mut agent, &dir, "patch_file", "patched");
        assert_eq!(agent.api_history.len(), before);
        assert_eq!(agent.heal_ran, 1);
    }

    #[test]
    fn heal_skips_read_tools_and_failed_edits() {
        let dir = std::env::temp_dir();
        let mut agent = make_agent(Some("true"), 3);
        run_heal(&mut agent, &dir, "read_file", "x");
        run_heal(&mut agent, &dir, "write_file", "error: nope");
        assert_eq!(agent.heal_ran, 0);
    }

    #[test]
    fn heal_respects_step_cap() {
        let dir = std::env::temp_dir();
        let mut agent = make_agent(Some("true"), 1);
        run_heal(&mut agent, &dir, "write_file", "wrote");
        run_heal(&mut agent, &dir, "write_file", "wrote");
        assert_eq!(agent.heal_ran, 1);
    }

    #[test]
    fn heal_disabled_without_command() {
        let dir = std::env::temp_dir();
        let mut agent = make_agent(None, 3);
        run_heal(&mut agent, &dir, "write_file", "wrote");
        assert_eq!(agent.heal_ran, 0);
    }

    fn diff(path: &str) -> crate::chat::FileDiffUi {
        crate::chat::FileDiffUi {
            path: path.into(),
            unified: String::new(),
            lines_added: 1,
            lines_removed: 0,
            is_new_file: false,
        }
    }

    #[test]
    fn format_plan_substitutes_path_or_appends_quoted() {
        let mut agent = make_agent(None, 3);
        agent.set_format_command(Some("cargo fmt -- {path}".into()));
        let d = diff("src/main.rs");
        assert_eq!(
            agent
                .format_plan("write_file", "wrote", Some(&d))
                .as_deref(),
            Some("cargo fmt -- src/main.rs")
        );
        agent.set_format_command(Some("rustfmt".into()));
        let d = diff("weird 'name.rs");
        assert_eq!(
            agent.format_plan("patch_file", "ok", Some(&d)).as_deref(),
            Some("rustfmt 'weird '\\''name.rs'")
        );
        // Read tools, failed edits, and missing diffs never trigger the hook.
        assert!(agent.format_plan("read_file", "x", Some(&d)).is_none());
        assert!(
            agent
                .format_plan("write_file", "error: no", Some(&d))
                .is_none()
        );
        assert!(agent.format_plan("write_file", "wrote", None).is_none());
    }
}
#[cfg(test)]
mod model_tests {
    use super::*;
    use crate::chat::{FunctionCall, ToolCall};
    use crate::provider::{MockModel, ModelClient};

    fn agent() -> Agent {
        Agent::new(
            MockModel::text("m", "hi"),
            Arc::from(std::path::Path::new(".")),
            ShellPolicy::default(),
        )
    }

    fn chat_request() -> ChatRequest {
        ChatRequest {
            model: "m".into(),
            messages: vec![],
            tools: None,
            tool_choice: None,
            stream: None,
            stream_options: None,
            reasoning_effort: None,
        }
    }

    fn empty_reply() -> crate::chat::ApiMessage {
        crate::chat::ApiMessage {
            role: crate::chat::ApiRole::Assistant,
            content: Some(serde_json::Value::String(String::new())),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        }
    }

    fn text_reply(text: &str) -> crate::chat::ApiMessage {
        crate::chat::ApiMessage {
            role: crate::chat::ApiRole::Assistant,
            content: Some(serde_json::Value::String(text.into())),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        }
    }

    #[tokio::test]
    async fn empty_reply_recovers_once_with_a_wire_nudge() {
        let mock = Arc::new(MockModel::new(
            "m",
            vec![
                Ok((empty_reply(), Some("stop".into()), None)),
                Ok((text_reply("real answer"), Some("stop".into()), None)),
            ],
        ));
        let agent = Arc::new(tokio::sync::Mutex::new(Agent::new_shared(
            mock.clone(),
            Arc::from(std::path::Path::new(".")),
            ShellPolicy::default(),
            0,
        )));
        let (_tx, rx) = watch::channel(false);
        let reply = Agent::run_user_turn_shared(
            agent.clone(),
            "do the task".into(),
            |_| {},
            rx,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(reply, "real answer");

        // The re-ask carried the recorded empty assistant message plus the
        // canned wire-only nudge. Scoped: the std guard drops before the
        // `agent.lock().await` below.
        {
            let reqs = mock.requests.lock().unwrap();
            assert_eq!(reqs.len(), 2, "exactly one recovery request");
            let body = serde_json::to_string(&reqs[1]).unwrap();
            assert!(body.contains("your previous reply was empty"), "{body}");
        }

        let g = agent.lock().await;
        // api: system, user(task), assistant(""), user(nudge), assistant(answer)
        assert_eq!(g.api_history.len(), 5);
        assert!(
            g.ui_messages().iter().any(|m| m
                .content
                .contains("empty reply — one recovery request sent")),
            "recovery is visible as a [sys] note"
        );
    }

    #[tokio::test]
    async fn empty_reply_second_empty_ends_the_turn() {
        let mock = Arc::new(MockModel::new(
            "m",
            vec![
                Ok((empty_reply(), Some("stop".into()), None)),
                Ok((empty_reply(), Some("stop".into()), None)),
            ],
        ));
        let agent = Arc::new(tokio::sync::Mutex::new(Agent::new_shared(
            mock.clone(),
            Arc::from(std::path::Path::new(".")),
            ShellPolicy::default(),
            0,
        )));
        let (_tx, rx) = watch::channel(false);
        let reply = Agent::run_user_turn_shared(
            agent.clone(),
            "do the task".into(),
            |_| {},
            rx,
            None,
            None,
        )
        .await
        .unwrap();
        // Bounded: exactly one recovery, then the historical contract holds.
        assert_eq!(reply, "(empty response)");
        {
            let reqs = mock.requests.lock().unwrap();
            assert_eq!(reqs.len(), 2, "no third request after the bounded retry");
        }
        let g = agent.lock().await;
        assert_eq!(g.api_history.len(), 5);
    }

    #[tokio::test]
    async fn fallback_retries_on_primary_error() {
        let primary: Arc<dyn ModelClient> =
            Arc::new(MockModel::new("m", vec![Err(anyhow::anyhow!("boom"))]));
        let fb = Arc::new(MockModel::text("fb", "rescued"));
        let fb_dyn: Arc<dyn ModelClient> = fb.clone();
        let ui = Arc::new(Mutex::new(Vec::new()));
        let (_tx, rx) = watch::channel(false);
        let (msg, _, _) = Agent::fetch_model_message(
            &primary,
            Some(&fb_dyn),
            chat_request(),
            &ui,
            &mut |_| {},
            rx,
        )
        .await
        .expect("fallback rescues the step");

        assert_eq!(msg.text_content().unwrap(), "rescued");
        let reqs = fb.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].model, "fb", "request rewritten to fallback model");
        assert!(
            ui.lock()
                .unwrap()
                .iter()
                .any(|m| m.content.contains("retrying with fallback"))
        );
    }

    #[tokio::test]
    async fn reasoning_content_lands_in_thinking_row() {
        let msg = ApiMessage {
            role: crate::chat::ApiRole::Assistant,
            content: Some(serde_json::Value::String("the answer".into())),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: Some("step by step".into()),
        };
        let primary: Arc<dyn ModelClient> = Arc::new(MockModel::new(
            "m",
            vec![Ok((msg, Some("stop".into()), None))],
        ));
        let ui = Arc::new(Mutex::new(Vec::new()));
        let (_tx, rx) = watch::channel(false);
        Agent::fetch_model_message(&primary, None, chat_request(), &ui, &mut |_| {}, rx)
            .await
            .expect("reply");
        let lock = ui.lock().unwrap();
        assert_eq!(lock.len(), 1);
        assert_eq!(lock[0].role, UiRole::Thinking);
        assert_eq!(lock[0].content, "step by step");
    }

    #[tokio::test]
    async fn interrupt_never_retries_fallback() {
        let primary: Arc<dyn ModelClient> = Arc::new(MockModel::new(
            "m",
            vec![Err(anyhow::anyhow!("turn interrupted"))],
        ));
        let fb = Arc::new(MockModel::text("fb", "rescued"));
        let fb_dyn: Arc<dyn ModelClient> = fb.clone();
        let ui = Arc::new(Mutex::new(Vec::new()));
        let (_tx, rx) = watch::channel(false);
        let err = Agent::fetch_model_message(
            &primary,
            Some(&fb_dyn),
            chat_request(),
            &ui,
            &mut |_| {},
            rx,
        )
        .await
        .expect_err("interrupt propagates");

        assert!(is_interrupted(&err));
        assert_eq!(fb.requests.lock().unwrap().len(), 0, "no fallback retry");
    }

    #[test]
    fn weak_model_used_while_active() {
        let mut a = agent();
        a.set_weak_model(Some("weak".into()));
        a.weak_active = true;
        let req = a.build_chat_request();
        assert_eq!(req.model, "weak");
        assert!(
            req.messages[0]
                .text_content()
                .unwrap()
                .ends_with("\n\nmodel: weak"),
            "weak label stamped"
        );
        a.weak_active = false;
        let req = a.build_chat_request();
        assert_eq!(req.model, "m");
        assert!(
            req.messages[0]
                .text_content()
                .unwrap()
                .ends_with("\n\nmodel: m"),
            "primary label replaces weak"
        );
        // Stored history keeps the model-free prompt.
        assert!(!a.api_history[0].text_content().unwrap().contains("model: "));
    }

    #[test]
    fn pending_tool_row_replaced_in_place_with_elapsed() {
        let mut a = agent();
        let before = a.ui_history.lock().unwrap().len();
        a.start_tool_ui("run_command", "{\"command\":\"x\"}");
        {
            let ui = a.ui_history.lock().unwrap();
            assert_eq!(ui.len(), before + 1);
            assert!(ui[before].pending, "row starts pending");
        }
        a.record_tool_outcome("run_command", "{}", "c1", "done-body", None);
        {
            let ui = a.ui_history.lock().unwrap();
            assert_eq!(ui.len(), before + 1, "result replaced in place");
            assert!(!ui[before].pending);
            assert_eq!(ui[before].content, "done-body");
            assert!(ui[before].elapsed_ms.is_some());
        }
        assert!(a.pending_tool.is_none(), "pending slot consumed");
    }

    #[test]
    fn record_tool_outcome_tracks_changed_files() {
        let mut a = agent();
        a.start_tool_ui("write_file", "{}");
        a.record_tool_outcome(
            "write_file",
            "{}",
            "c1",
            "wrote",
            Some(crate::chat::FileDiffUi {
                path: "src/a.rs".into(),
                unified: "+x".into(),
                lines_added: 1,
                lines_removed: 0,
                is_new_file: false,
            }),
        );
        a.start_tool_ui("read_file", "{}");
        a.record_tool_outcome("read_file", "{}", "c2", "ok", None);
        let files: Vec<&String> = a.changed_files().collect();
        assert_eq!(files, ["src/a.rs"], "only diff-bearing tools count");
    }

    /// Workdir fixture with a nested rules tree + a real file to touch.
    /// One dir per test: the tests run in parallel and a shared `remove_dir_all`
    /// teardown deletes another test's fixture mid-run (the editor-test flake
    /// class in MEMORY) — a unique tag makes each test own its dir.
    fn nested_rules_workdir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("freeloop-rules-turn-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("packages/web/src")).unwrap();
        std::fs::write(dir.join("packages/web/AGENTS.md"), "web: run pnpm test").unwrap();
        std::fs::write(dir.join("packages/web/src/a.rs"), "fn a() {}").unwrap();
        dir
    }

    #[test]
    fn nested_rules_ride_api_copy_only_and_dedup() {
        let dir = nested_rules_workdir("api-copy");
        let mut a = Agent::new(
            MockModel::text("m", "hi"),
            Arc::from(dir.as_path()),
            ShellPolicy::default(),
        );
        let args = r#"{"path":"packages/web/src/a.rs"}"#;
        a.start_tool_ui("read_file", args);
        a.record_tool_outcome("read_file", args, "c1", "file body", None);

        let api_body = a.api_history.last().unwrap().text_content().unwrap();
        assert!(
            api_body.contains("[rules: packages/web/AGENTS.md]\nweb: run pnpm test"),
            "rules appended to API body: {api_body}"
        );
        // UI copy stays the plain tool body (same API-only split as @-mentions).
        let ui = a.ui_history.lock().unwrap();
        assert_eq!(ui.last().unwrap().content, "file body");
        drop(ui);

        // Second touch in the same directory: deduped, no second block.
        a.start_tool_ui("read_file", args);
        a.record_tool_outcome("read_file", args, "c2", "again", None);
        let api_body = a.api_history.last().unwrap().text_content().unwrap();
        assert_eq!(api_body, "again", "deduped: {api_body}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_rules_follow_multi_edit_patch_paths() {
        let dir = nested_rules_workdir("multi-edit");
        let mut a = Agent::new(
            MockModel::text("m", "hi"),
            Arc::from(dir.as_path()),
            ShellPolicy::default(),
        );
        let args =
            r#"{"patches":[{"path":"packages/web/src/a.rs","old_string":"a","new_string":"b"}]}"#;
        a.start_tool_ui("multi_edit", args);
        a.record_tool_outcome("multi_edit", args, "c1", "2 patches applied", None);
        let api_body = a.api_history.last().unwrap().text_content().unwrap();
        assert!(
            api_body.contains("[rules: packages/web/AGENTS.md]"),
            "{api_body}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_rules_skip_non_file_tools_and_unresolved_paths() {
        let dir = nested_rules_workdir("skip");
        let mut a = Agent::new(
            MockModel::text("m", "hi"),
            Arc::from(dir.as_path()),
            ShellPolicy::default(),
        );
        // run_command is not a rules trigger even when a path appears in args.
        a.start_tool_ui("run_command", "{}");
        a.record_tool_outcome(
            "run_command",
            r#"{"command":"cat packages/web/AGENTS.md"}"#,
            "c1",
            "out",
            None,
        );
        assert!(
            !a.api_history
                .last()
                .unwrap()
                .text_content()
                .unwrap()
                .contains("[rules:")
        );
        // A rules-trigger tool whose path resolves to nothing injects nothing.
        a.start_tool_ui("read_file", "{}");
        a.record_tool_outcome(
            "read_file",
            r#"{"path":"does/not/exist.rs"}"#,
            "c2",
            "error: no file",
            None,
        );
        assert!(
            !a.api_history
                .last()
                .unwrap()
                .text_content()
                .unwrap()
                .contains("[rules:")
        );
        assert!(a.nested_rules_seen.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_rules_survive_session_restore_without_reinjecting() {
        let dir = nested_rules_workdir("restore");
        let mut a = Agent::new(
            MockModel::text("m", "hi"),
            Arc::from(dir.as_path()),
            ShellPolicy::default(),
        );
        let args = r#"{"path":"packages/web/src/a.rs"}"#;
        a.record_tool_outcome("read_file", args, "c1", "body", None);
        assert_eq!(a.nested_rules_seen, ["packages/web/AGENTS.md"]);

        // Round-trip through a session file (serde default keeps old files loadable).
        let saved = crate::session::SessionFile {
            version: 1,
            workdir: dir.clone(),
            api_history: vec![],
            ui_history: vec![],
            token_stats: Default::default(),
            branches: vec![],
            digest_facts: vec![],
            nested_rules_seen: a.nested_rules_seen.clone(),
        };
        let json = serde_json::to_string(&saved).unwrap();
        let loaded: crate::session::SessionFile = serde_json::from_str(&json).unwrap();
        let mut b = Agent::new(
            MockModel::text("m", "hi"),
            Arc::from(dir.as_path()),
            ShellPolicy::default(),
        );
        b.restore_session(loaded);
        b.record_tool_outcome("read_file", args, "c2", "body2", None);
        assert!(
            !b.api_history
                .last()
                .unwrap()
                .text_content()
                .unwrap()
                .contains("[rules:")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn begin_user_turn_records_attached_skills() {
        let mut a = agent();
        a.set_skill_catalog(crate::skills::SkillCatalog {
            skills: vec![crate::skills::SkillEntry {
                id: "lean".into(),
                name: "Lean".into(),
                description: String::new(),
                path: std::path::PathBuf::from("."),
                body: "keep it small".into(),
                trigger: None,
            }],
            rules: String::new(),
        });
        a.begin_user_turn("run $lean and $ghost".into());
        assert_eq!(a.turn_skills(), &["lean"], "unknown $ids don't count");
        let ui = a.ui_history.lock().unwrap();
        assert!(
            ui.iter()
                .any(|m| m.content.contains("skills attached: $lean")),
            "transcript note missing"
        );
    }

    #[test]
    fn interrupted_turn_unsticks_pending_row() {
        let mut a = agent();
        a.start_tool_ui("run_command", "{}");
        let idx = a.ui_history.lock().unwrap().len() - 1;
        a.finish_user_turn_api();
        let ui = a.ui_history.lock().unwrap();
        assert!(!ui[idx].pending);
        assert_eq!(ui[idx].content, "(interrupted)");
        assert!(ui[idx].elapsed_ms.is_some());
    }

    #[test]
    fn write_tool_escalates_weak_to_primary() {
        let mut a = agent();
        a.set_weak_model(Some("weak".into()));
        a.weak_active = true;
        let call = |name: &str| ToolCall {
            id: "c".into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: name.into(),
                arguments: "{}".into(),
            },
        };
        a.escalate_from_weak(&[call("read_file")]);
        assert!(a.weak_active, "read-only stays weak");
        a.escalate_from_weak(&[call("write_file")]);
        assert!(!a.weak_active, "write escalates");
        let sys = a.ui_history.lock().unwrap();
        assert!(
            sys.iter()
                .any(|m| matches!(m.role, UiRole::System) && m.content.contains("weak model → m"))
        );
    }

    #[test]
    fn drain_steering_injects_text_keeps_slash_and_bang() {
        let mut a = agent();
        let q = std::sync::Mutex::new(std::collections::VecDeque::from([
            crate::agent::QueuedLine::steer("actually skip that"),
            crate::agent::QueuedLine::pipeline("after the task"),
            crate::agent::QueuedLine::steer(" /undo"),
            crate::agent::QueuedLine::steer("!ls"),
        ]));
        a.drain_steering(&q);
        assert!(
            a.api_history
                .iter()
                .any(|m| m.text_content().as_deref() == Some("actually skip that"))
        );
        let rest: Vec<String> = q.lock().unwrap().iter().map(|l| l.text.clone()).collect();
        assert_eq!(
            rest,
            vec![
                "after the task".to_string(),
                " /undo".to_string(),
                "!ls".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn steering_line_reaches_first_request() {
        // Queued before the run → drained at the step boundary → the model
        // sees it in the very next request, not after the run ends.
        let mock = std::sync::Arc::new(MockModel::text("m", "done"));
        let dyn_mock: std::sync::Arc<dyn ModelClient> = mock.clone();
        let agent = std::sync::Arc::new(tokio::sync::Mutex::new(Agent::new_shared(
            dyn_mock,
            Arc::from(std::path::Path::new(".")),
            ShellPolicy::default(),
            0,
        )));
        let steer = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
            crate::agent::QueuedLine::steer("hold on — wrong dir"),
        ])));
        let (_tx, rx) = watch::channel(false);
        Agent::run_user_turn_shared(agent, "go".into(), |_| {}, rx, None, Some(&steer))
            .await
            .expect("turn");
        assert!(steer.lock().unwrap().is_empty());
        let reqs = mock.requests.lock().unwrap();
        let texts: Vec<String> = reqs[0]
            .messages
            .iter()
            .filter_map(|m| m.text_content())
            .collect();
        assert!(texts.iter().any(|t| t.contains("hold on — wrong dir")));
    }
}
