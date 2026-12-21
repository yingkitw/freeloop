use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_client_protocol::v1::schema::{
    ContentBlock, Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus, SessionId,
    SessionNotification, SessionUpdate, TextContent, ToolCall, ToolCallStatus, ToolKind,
    ToolCallUpdate, ToolCallUpdateFields, UsageUpdate,
};
use agent_client_protocol::{Client, v1::ConnectionTo};
use anyhow::{Result, anyhow};
use tokio::sync::{mpsc, watch};

use crate::agent::{Agent, ObserveEvent};
use crate::config::AppConfig;
use crate::tui::{AgentEvent, AskUserRequest, WriteApproval, WriteVerdict};

const ASK_USER_DECLINED: &str = "(user declined to answer)";

pub fn prompt_text(blocks: &[ContentBlock]) -> Result<String> {
    let mut parts = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text(t) => parts.push(t.text.clone()),
            ContentBlock::ResourceLink(link) => {
                parts.push(format!("[resource] {}", link.uri));
            }
            other => {
                return Err(anyhow!(
                    "unsupported prompt block for freeloop: {:?}",
                    std::mem::discriminant(other)
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(anyhow!("prompt must include at least one text block"));
    }
    Ok(parts.join("\n"))
}

pub fn make_agent(cfg: &AppConfig, cwd: PathBuf) -> Result<Agent> {
    let workdir = cwd
        .canonicalize()
        .or_else(|_| cwd.canonicalize())
        .unwrap_or(cwd);
    Ok(Agent::from_config(cfg, Arc::from(workdir.as_path())))
}

pub async fn run_turn_v1(
    agent: Arc<tokio::sync::Mutex<Agent>>,
    user_text: String,
    connection: &ConnectionTo<Client>,
    session_id: &SessionId,
    cancel: tokio::sync::watch::Receiver<bool>,
    supports_elicitation: bool,
) -> Result<String> {
    let mut tool_index = 0u64;
    let usage_agent = Arc::clone(&agent);
    let (ask_tx, ask_rx) = mpsc::unbounded_channel();
    // The interactive-request channel is unconditional: write/edit approval
    // rides it as `session/request_permission` (core ACP), while `ask_user`
    // elicitation stays gated on the advertised capability inside the bridge.
    let ask_task = {
        let conn = connection.clone();
        let sid = session_id.clone();
        let cancel = cancel.clone();
        Some(tokio::spawn(answer_asks_v1(
            ask_rx,
            conn,
            sid,
            cancel,
            supports_elicitation,
        )))
    };
    let ask_tx = Some(ask_tx);
    let result = Agent::run_user_turn_shared_with_ask(
        agent,
        user_text,
        |ev| {
            if let Err(error) = (|| -> Result<()> {
                match ev {
                    ObserveEvent::ModelWait => {}
                    ObserveEvent::AssistantDelta { text } => {
                        send_chunk(connection, session_id, text, false)?;
                    }
                    ObserveEvent::ThinkingDelta { text } => {
                        send_chunk(connection, session_id, text, true)?;
                    }
                    ObserveEvent::ToolStart { name, arguments } => {
                        tool_index += 1;
                        let id = format!("freeloop-tool-{tool_index}");
                        let title = format!("{name} {}", truncate(arguments, 96));
                        let call = tool_call_start(id.clone(), name, arguments, title);
                        connection.send_notification(SessionNotification::new(
                            session_id.clone(),
                            SessionUpdate::ToolCall(call),
                        ))?;
                        // A `todo_write` call IS the plan — surface it as a
                        // native plan update so clients render the task list
                        // instead of only a tool card.
                        if name == "todo_write"
                            && let Some(update) = plan_update(arguments)
                        {
                            connection.send_notification(
                                SessionNotification::new(session_id.clone(), update),
                            )?;
                        }
                    }
                    ObserveEvent::ToolEnd { body } => {
                        let id = format!("freeloop-tool-{tool_index}");
                        let preview = truncate(body, 2000);
                        // Tool errors reach the UI as `error:`-prefixed bodies;
                        // surface the same failure status over the wire.
                        let status = if body.starts_with("error") {
                            ToolCallStatus::Failed
                        } else {
                            ToolCallStatus::Completed
                        };
                        let update = ToolCallUpdate::new(
                            id,
                            ToolCallUpdateFields::new()
                                .status(status)
                                .title(format!("tool result: {preview}")),
                        );
                        connection.send_notification(SessionNotification::new(
                            session_id.clone(),
                            SessionUpdate::ToolCallUpdate(update),
                        ))?;
                    }
                }
                Ok(())
            })() {
                eprintln!("freeloop: session/update failed: {error:#}");
            }
        },
        cancel,
        None,
        ask_tx.as_ref(),
        None,
    )
    .await;
    drop(ask_tx);
    if let Some(task) = ask_task {
        let _ = task.await;
    }

    // ACP's usage_update is context-window state, not a billing counter:
    // emit the post-turn estimate so clients can render live context pressure.
    if let Err(error) = send_usage_update(connection, session_id, &usage_agent).await {
        eprintln!("freeloop: usage_update failed: {error:#}");
    }
    result
}

async fn answer_asks_v1(
    mut requests: mpsc::UnboundedReceiver<AgentEvent>,
    connection: ConnectionTo<Client>,
    session_id: SessionId,
    mut cancel: watch::Receiver<bool>,
    supports_elicitation: bool,
) {
    while let Some(event) = requests.recv().await {
        match event {
            AgentEvent::WriteApproval(WriteApproval { previews, reply }) => {
                let verdict =
                    ask_permission_v1(&connection, &session_id, &previews, &mut cancel).await;
                let _ = reply.send(verdict);
            }
            AgentEvent::AskUser(AskUserRequest { question, reply }) => {
                if !supports_elicitation {
                    let _ = reply.send(
                        "error: ask_user is unavailable in this run (no interactive surface to answer in). Do not call ask_user again — decide with your best judgment and continue the task."
                            .to_string(),
                    );
                    continue;
                }
                answer_one_elicitation(&connection, &session_id, question, reply, &mut cancel)
                    .await;
            }
            _ => {}
        }
        if *cancel.borrow() {
            break;
        }
    }
}

/// `session/request_permission` roundtrip for one batch of write/edit
/// operations. Any wire error, cancellation, or non-allow selection denies —
/// the gate fails closed.
/// Cap for the before/after text carried in native diff blocks. Larger
/// writes degrade to labels-only for that file — the wire stays lean and
/// the title always lists every target regardless.
const PREVIEW_TEXT_CAP: usize = 48 * 1024;

async fn ask_permission_v1(
    connection: &ConnectionTo<Client>,
    session_id: &SessionId,
    previews: &[crate::tools::WritePreview],
    cancel: &mut watch::Receiver<bool>,
) -> WriteVerdict {
    use agent_client_protocol::v1::schema::{
        Diff, PermissionOption, PermissionOptionKind, RequestPermissionOutcome,
        RequestPermissionRequest, ToolCallContent,
    };
    let title = previews
        .iter()
        .map(|p| p.label.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    // Protocol-native carriage: one diff block per file whose before/after
    // fits the cap — clients render the actual change inline in the
    // permission prompt, so approval is informed consent.
    let content: Vec<ToolCallContent> = previews
        .iter()
        .filter_map(|p| p.content.as_ref())
        .filter(|c| {
            c.new_text.len() <= PREVIEW_TEXT_CAP
                && c.old_text.as_ref().is_none_or(|o| o.len() <= PREVIEW_TEXT_CAP)
        })
        .map(|c| {
            let mut diff = Diff::new(c.path.clone(), c.new_text.clone());
            diff.old_text = c.old_text.clone();
            ToolCallContent::Diff(diff)
        })
        .collect();
    let fields = ToolCallUpdateFields::new()
        .kind(ToolKind::Edit)
        .title(title)
        .content(content);
    let request = RequestPermissionRequest::new(
        session_id.clone(),
        ToolCallUpdate::new("freeloop-write-approval", fields),
        vec![
            PermissionOption::new("allow", "Allow once", PermissionOptionKind::AllowOnce),
            PermissionOption::new("always", "Always allow", PermissionOptionKind::AllowAlways),
            PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
        ],
    );
    let pending = connection.send_request(request).block_task();
    tokio::pin!(pending);
    let response = tokio::select! {
        response = &mut pending => response,
        _ = cancel.changed() => return WriteVerdict::Denied,
    };
    match response {
        Ok(response) => match response.outcome {
            RequestPermissionOutcome::Selected(ref selected)
                if selected.option_id.0.as_ref() == "allow" =>
            {
                WriteVerdict::Once
            }
            RequestPermissionOutcome::Selected(ref selected)
                if selected.option_id.0.as_ref() == "always" =>
            {
                WriteVerdict::Always
            }
            _ => WriteVerdict::Denied,
        },
        Err(_) => WriteVerdict::Denied,
    }
}

async fn answer_one_elicitation(
    connection: &ConnectionTo<Client>,
    session_id: &SessionId,
    question: String,
    reply: tokio::sync::oneshot::Sender<String>,
    cancel: &mut watch::Receiver<bool>,
) {
    {
        if *cancel.borrow() {
            return;
        }
        let request = agent_client_protocol::v1::schema::CreateElicitationRequest::new(
            agent_client_protocol::v1::schema::ElicitationFormMode::new(
                agent_client_protocol::v1::schema::ElicitationSessionScope::new(
                    session_id.clone(),
                ),
                agent_client_protocol::v1::schema::ElicitationSchema::new()
                    .string("answer", true),
            ),
            question,
        );
        let pending = connection.send_request(request).block_task();
        tokio::pin!(pending);
        let response = tokio::select! {
            response = &mut pending => response,
            _ = cancel.changed() => return,
        };
        let answer = match response {
            Ok(response) => serde_json::to_value(response)
                .map(|value| answer_from_elicitation(&value))
                .unwrap_or_else(|error| format!("error: elicitation response: {error}")),
            Err(error) => format!("error: ACP elicitation failed: {error}"),
        };
        let _ = reply.send(answer);
    }
}

pub(crate) fn answer_from_elicitation(response: &serde_json::Value) -> String {
    match response.get("action").and_then(serde_json::Value::as_str) {
        Some("accept") => response
            .get("content")
            .and_then(|content| content.get("answer"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| "error: elicitation response is missing the answer".into()),
        Some("decline" | "cancel") | None => ASK_USER_DECLINED.into(),
        Some(_) => ASK_USER_DECLINED.into(),
    }
}

/// Current context estimate → ACP `usage_update` when the model's window is
/// known. Unknown-model windows omit the update rather than inventing a size.
pub fn usage_update(agent: &Agent) -> Option<SessionUpdate> {
    let window = crate::config::model_context_window(agent.context_window_model())?;
    Some(SessionUpdate::UsageUpdate(UsageUpdate::new(
        u64::from(agent.estimated_context_tokens),
        u64::from(window),
    )))
}

pub(crate) async fn send_usage_update(
    connection: &ConnectionTo<Client>,
    session_id: &SessionId,
    agent: &Arc<tokio::sync::Mutex<Agent>>,
) -> agent_client_protocol::Result<()> {
    let mut guard = agent.lock().await;
    guard.refresh_context_estimate();
    let Some(update) = usage_update(&guard) else {
        return Ok(());
    };
    connection.send_notification(SessionNotification::new(session_id.clone(), update))
}

/// Parse `todo_write` arguments into items, for plan emission in both
/// dialects. Empty lists and junk args yield `None`.
pub(crate) fn todo_items(
    arguments: &str,
) -> Option<Vec<crate::tools::todo::TodoItem>> {
    let args = serde_json::from_str::<crate::tools::todo::TodoArgs>(arguments).ok()?;
    if args.items.is_empty() {
        return None;
    }
    Some(args.items)
}

/// `todo_write` arguments → a `session/update` plan notification, when the
/// args parse. freeloop keeps no priority — entries all map to `Medium`.
pub fn plan_update(arguments: &str) -> Option<SessionUpdate> {
    let entries = todo_items(arguments)?
        .iter()
        .map(|it| {
            PlanEntry::new(
                it.content.clone(),
                PlanEntryPriority::Medium,
                match it.status.as_str() {
                    "in_progress" => PlanEntryStatus::InProgress,
                    "completed" => PlanEntryStatus::Completed,
                    _ => PlanEntryStatus::Pending,
                },
            )
        })
        .collect();
    Some(SessionUpdate::Plan(Plan::new(entries)))
}

/// `thought = true` emits `AgentThoughtChunk` (reasoning), false emits
/// `AgentMessageChunk` (assistant text) — distinct channels in the schema.
pub fn send_chunk(
    connection: &ConnectionTo<Client>,
    session_id: &SessionId,
    text: &str,
    thought: bool,
) -> agent_client_protocol::Result<()> {
    let chunk = agent_client_protocol::v1::schema::ContentChunk::new(ContentBlock::Text(
        TextContent::new(text),
    ));
    let update = if thought {
        SessionUpdate::AgentThoughtChunk(chunk)
    } else {
        SessionUpdate::AgentMessageChunk(chunk)
    };
    connection.send_notification(SessionNotification::new(session_id.clone(), update))
}


pub fn workdir_from_cwd(cwd: impl AsRef<Path>) -> PathBuf {
    let cwd = cwd.as_ref();
    if cwd.as_os_str().is_empty() {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else {
        cwd.to_path_buf()
    }
}

/// `/name args` → the command's expanded body (project or user-global
/// command); anything else passes through unchanged. Built-ins stay
/// TUI-local — only prompt-expansion commands are exposed over ACP.
pub fn expand_slash_for_turn(text: &str, workdir: &Path, ui: &[crate::chat::UiMessage]) -> String {
    let Some(rest) = text.strip_prefix('/') else {
        return text.to_string();
    };
    let (name, args) = match rest.split_once(char::is_whitespace) {
        Some((n, a)) => (n, a.trim()),
        None => (rest, ""),
    };
    // Built-in prompt expansions shadow project commands of the same name,
    // matching the TUI's precedence (`/init`, `/review`).
    if name == "init" {
        return crate::commands::INIT_PROMPT.to_string();
    }
    if name == "review" {
        return crate::commands::format_review_prompt(ui, args);
    }
    crate::commands::load(workdir)
        .into_iter()
        .find(|d| d.name == name)
        .map(|d| crate::commands::expand(&d, args))
        .unwrap_or_else(|| text.to_string())
}

/// Map freeloop tool names to ACP `ToolKind` so clients can classify cards
/// without parsing the title JSON.
pub(crate) fn tool_kind_for_name(name: &str) -> ToolKind {
    match name {
        "read_file" | "grep" | "glob_file_search" | "list_dir" | "web_fetch" | "web_search"
        | "mcp_call" | "lsp" | "calculate" => ToolKind::Read,
        "write_file" | "patch_file" | "multi_edit" => ToolKind::Edit,
        "run_command" | "background_task" | "spawn_agent" => ToolKind::Execute,
        "todo_write" => ToolKind::Think,
        "ask_user" => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}

pub(crate) fn parse_tool_arguments(arguments: &str) -> Option<serde_json::Value> {
    serde_json::from_str(arguments).ok()
}

/// In-progress `tool_call` notification with structured args when JSON parses.
pub(crate) fn tool_call_start(id: String, name: &str, arguments: &str, title: String) -> ToolCall {
    let mut call = ToolCall::new(id, title)
        .name(name)
        .status(ToolCallStatus::InProgress)
        .kind(tool_kind_for_name(name));
    if let Some(args) = parse_tool_arguments(arguments) {
        call = call.raw_input(args);
    }
    call
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let end: String = s.chars().take(max).collect();
    format!("{end}…")
}

#[cfg(all(test, feature = "acp"))]
mod tests {
    use super::*;

    #[test]
    fn joins_text_blocks() {
        let blocks = vec![
            ContentBlock::Text(TextContent::new("hello")),
            ContentBlock::Text(TextContent::new("world")),
        ];
        assert_eq!(prompt_text(&blocks).unwrap(), "hello\nworld");
    }

    #[test]
    fn empty_prompt_errors() {
        assert!(prompt_text(&[]).is_err());
    }

    #[test]
    fn elicitation_accept_returns_answer_and_cancel_declines() {
        assert_eq!(
            answer_from_elicitation(&serde_json::json!({
                "action": "accept",
                "content": { "answer": "src/main.rs" }
            })),
            "src/main.rs"
        );
        assert_eq!(
            answer_from_elicitation(&serde_json::json!({ "action": "cancel" })),
            ASK_USER_DECLINED
        );
        assert!(answer_from_elicitation(&serde_json::json!({
            "action": "accept",
            "content": {}
        })).starts_with("error:"));
    }

    #[test]
    fn resource_link_renders_uri() {
        let link = agent_client_protocol::v1::schema::ResourceLink::new(
            "r",
            "file:///x.rs",
        );
        let blocks = vec![ContentBlock::ResourceLink(link)];
        assert_eq!(prompt_text(&blocks).unwrap(), "[resource] file:///x.rs");
    }

    #[test]
    fn tool_call_start_carries_kind_and_raw_input() {
        let call = tool_call_start(
            "t1".into(),
            "run_command",
            r#"{"command":"echo hi"}"#,
            r#"run_command {"command":"echo hi"}"#.into(),
        );
        assert_eq!(call.kind, ToolKind::Execute);
        let raw = call.raw_input.expect("parsed args");
        assert_eq!(raw.get("command").and_then(|v| v.as_str()), Some("echo hi"));
        assert_eq!(tool_kind_for_name("write_file"), ToolKind::Edit);
        assert!(parse_tool_arguments("not json").is_none());
    }

    #[test]
    fn truncate_bounds_chars() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("abcdefghij", 4), "abcd…");
    }

    #[test]
    fn todo_write_args_become_plan_update() {
        let args = r#"{"items":[
            {"content":"Read the diff","status":"in_progress"},
            {"content":"Summarize","status":"pending"}
        ]}"#;
        let Some(SessionUpdate::Plan(plan)) = plan_update(args) else {
            panic!("expected a plan update");
        };
        assert_eq!(plan.entries.len(), 2);
        assert_eq!(plan.entries[0].status, PlanEntryStatus::InProgress);
        assert_eq!(plan.entries[1].status, PlanEntryStatus::Pending);
        // Junk args and empty lists emit nothing.
        assert!(plan_update("{}").is_none());
        assert!(plan_update(r#"{"items":[]}"#).is_none());
        assert!(plan_update("not json").is_none());
    }

    #[test]
    fn workdir_from_cwd_empty_uses_current_dir() {
        assert_eq!(workdir_from_cwd(""), std::env::current_dir().unwrap());
        assert_eq!(workdir_from_cwd("/tmp"), PathBuf::from("/tmp"));
    }

    fn usage_agent(model: &str) -> Agent {
        let client = crate::provider::LlmClient::new(
            "http://127.0.0.1".into(),
            "k".into(),
            model.into(),
        );
        Agent::new(
            client,
            Arc::from(Path::new(".")),
            crate::tools::ShellPolicy::default(),
        )
    }

    #[test]
    fn usage_update_maps_context_estimate_to_known_window() {
        let mut agent = usage_agent("kimi-k2-0905-preview");
        agent.estimated_context_tokens = 42;
        let Some(SessionUpdate::UsageUpdate(update)) = usage_update(&agent) else {
            panic!("expected a usage update")
        };
        assert_eq!(update.used, 42);
        assert_eq!(update.size, 262_144);
    }

    #[test]
    fn usage_update_is_omitted_for_unknown_model_windows() {
        let agent = usage_agent("unknown-local-model");
        assert!(usage_update(&agent).is_none());
    }

    #[test]
    fn usage_update_uses_the_active_weak_model_window() {
        let mut agent = usage_agent("kimi-k2-0905-preview");
        agent.weak_model = Some("moonshot-v1-32k".into());
        agent.weak_active = true;
        let Some(SessionUpdate::UsageUpdate(update)) = usage_update(&agent) else {
            panic!("expected a usage update")
        };
        assert_eq!(update.size, 32_768);
    }
}
