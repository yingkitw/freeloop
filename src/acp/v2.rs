//! ACP protocol v2 (draft) — baseline session lifecycle with async prompts.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use agent_client_protocol::v2::{ConnectionTo, Responder, schema};
use agent_client_protocol::{Agent, Client, Error, Result, Stdio};
use tokio::sync::Mutex;
use tokio::sync::{mpsc, watch};

use crate::acp::builtins;
use crate::acp::engine::{expand_slash_for_turn, make_agent, workdir_from_cwd};
use crate::agent::{Agent as LightAgent, ObserveEvent};
use crate::chat::{UiMessage, UiRole};
use crate::config::AppConfig;
use crate::tui::{AgentEvent, AskUserRequest};

struct Session {
    agent: Arc<Mutex<LightAgent>>,
    workdir: PathBuf,
    cancel_tx: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
    /// Session-local config view — carried `/model` mutates this, not the
    /// global config other sessions see.
    config: Arc<Mutex<AppConfig>>,
}

struct V2State {
    defaults: AppConfig,
    sessions: Mutex<HashMap<schema::SessionId, Session>>,
    next_id: Mutex<u64>,
    supports_form_elicitation: AtomicBool,
}

impl V2State {
    fn new(defaults: AppConfig) -> Self {
        Self {
            defaults,
            sessions: Mutex::new(HashMap::new()),
            next_id: Mutex::new(1),
            supports_form_elicitation: AtomicBool::new(false),
        }
    }

    fn set_form_elicitation(&self, supported: bool) {
        self.supports_form_elicitation
            .store(supported, Ordering::Release);
    }

    fn supports_form_elicitation(&self) -> bool {
        self.supports_form_elicitation.load(Ordering::Acquire)
    }

    /// `session/resume`: restore the workdir's saved session under the client id.
    async fn resume(&self, request: &schema::ResumeSessionRequest) -> Result<Vec<UiMessage>> {
        let cwd = workdir_from_cwd(&request.cwd);
        let Some(saved) = crate::session::load(&cwd)
            .map_err(|e| Error::internal_error().data(format!("{e:#}")))?
        else {
            return Err(
                Error::internal_error().data(format!("no saved session for {}", cwd.display()))
            );
        };
        let ui = saved.ui_history.clone();
        let mut agent = make_agent(&self.defaults, cwd.clone())
            .map_err(|e| Error::internal_error().data(format!("{e:#}")))?;
        agent.restore_session(saved);
        self.sessions.lock().await.insert(
            request.session_id.clone(),
            Session {
                agent: Arc::new(Mutex::new(agent)),
                workdir: cwd,
                cancel_tx: Mutex::new(None),
                config: Arc::new(Mutex::new(self.defaults.clone())),
            },
        );
        Ok(ui)
    }

    async fn create(&self, cwd: PathBuf) -> Result<schema::SessionId> {
        let agent = make_agent(&self.defaults, cwd.clone())
            .map_err(|e| Error::internal_error().data(format!("{e:#}")))?;
        let mut n = self.next_id.lock().await;
        *n += 1;
        let id = schema::SessionId::new(format!("freeloop-v2-{n}"));
        self.sessions.lock().await.insert(
            id.clone(),
            Session {
                agent: Arc::new(Mutex::new(agent)),
                workdir: cwd,
                cancel_tx: Mutex::new(None),
                config: Arc::new(Mutex::new(self.defaults.clone())),
            },
        );
        Ok(id)
    }
}

fn advertise_commands(
    connection: &ConnectionTo<Client>,
    session_id: &schema::SessionId,
    cwd: &std::path::Path,
) -> Result<()> {
    let builtin_names: std::collections::HashSet<&str> =
        builtins::BUILTINS.iter().map(|b| b.name).collect();
    let mut commands: Vec<_> = crate::commands::load(cwd)
        .into_iter()
        .filter(|d| !builtin_names.contains(d.name.as_str()))
        .map(|d| {
            let desc = if d.description.is_empty() {
                d.name.clone()
            } else {
                d.description
            };
            schema::AvailableCommand::Command(schema::Command::new(d.name, desc))
        })
        .collect();
    commands.extend(
        builtins::BUILTINS.iter().map(|b| {
            schema::AvailableCommand::Command(schema::Command::new(b.name, b.description))
        }),
    );
    if commands.is_empty() {
        return Ok(());
    }
    send_update(
        connection,
        session_id,
        schema::SessionUpdate::AvailableCommandsUpdate(schema::AvailableCommandsUpdate::new(
            commands,
        )),
    )
}

/// Persisted UI rows → v2 replay chunks (`session/resume` with `replayFrom`).
fn replay_v2_update(m: &UiMessage, seq: &mut u64) -> Option<schema::SessionUpdate> {
    *seq += 1;
    let id = schema::MessageId::new(format!("replay-{seq}"));
    let chunk = schema::ContentChunk::new(m.content.clone().into(), id);
    match m.role {
        UiRole::User => Some(schema::SessionUpdate::UserMessageChunk(chunk)),
        UiRole::Assistant => Some(schema::SessionUpdate::AgentMessageChunk(chunk)),
        UiRole::Thinking => Some(schema::SessionUpdate::AgentThoughtChunk(chunk)),
        _ => None,
    }
}

fn send_update(
    connection: &ConnectionTo<Client>,
    session_id: &schema::SessionId,
    update: schema::SessionUpdate,
) -> Result<()> {
    connection.send_notification(schema::UpdateSessionNotification::new(
        session_id.clone(),
        update,
    ))
}

async fn answer_asks_v2(
    mut requests: mpsc::UnboundedReceiver<AgentEvent>,
    connection: ConnectionTo<Client>,
    session_id: schema::SessionId,
    mut cancel: watch::Receiver<bool>,
    supports_elicitation: bool,
) {
    while let Some(event) = requests.recv().await {
        match event {
            AgentEvent::WriteApproval(crate::tui::WriteApproval { previews, reply }) => {
                let verdict =
                    ask_permission_v2(&connection, &session_id, &previews, &mut cancel).await;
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
                answer_one_elicitation_v2(&connection, &session_id, question, reply, &mut cancel)
                    .await;
            }
            _ => {}
        }
        if *cancel.borrow() {
            break;
        }
    }
}

/// v2 permission roundtrip mirroring v1: three options, any error,
/// cancellation, or non-allow selection denies — the gate fails closed.
/// v2 carries no native diff blocks in the permission subject — the
/// markdown `description` is the sanctioned rich-text channel, so the
/// pre-execution unified diffs travel in fenced diff blocks. Capped:
/// past the budget the banner still lists every target in the title.
const V2_DIFF_DESCRIPTION_CAP: usize = 8 * 1024;

fn v2_diff_description(previews: &[crate::tools::WritePreview]) -> Option<String> {
    let mut out = String::new();
    let mut included = 0usize;
    let mut total_with_diff = 0usize;
    for content in previews.iter().filter_map(|p| p.content.as_ref()) {
        total_with_diff += 1;
        let block = format!("```diff\n{}\n```\n\n", content.diff.unified.trim_end());
        if out.len() + block.len() > V2_DIFF_DESCRIPTION_CAP {
            break;
        }
        out.push_str(&block);
        included += 1;
    }
    if included == 0 {
        return None;
    }
    if included < total_with_diff {
        out.push_str(&format!(
            "… {} more file(s) not shown\n",
            total_with_diff - included
        ));
    }
    Some(out)
}

async fn ask_permission_v2(
    connection: &ConnectionTo<Client>,
    session_id: &schema::SessionId,
    previews: &[crate::tools::WritePreview],
    cancel: &mut watch::Receiver<bool>,
) -> crate::tui::WriteVerdict {
    let title = previews
        .iter()
        .map(|p| p.label.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut request = schema::RequestPermissionRequest::new(
        session_id.clone(),
        title,
        vec![
            schema::PermissionOption::new(
                "allow",
                "Allow once",
                schema::PermissionOptionKind::AllowOnce,
            ),
            schema::PermissionOption::new(
                "always",
                "Always allow",
                schema::PermissionOptionKind::AllowAlways,
            ),
            schema::PermissionOption::new(
                "reject",
                "Reject",
                schema::PermissionOptionKind::RejectOnce,
            ),
        ],
    );
    if let Some(desc) = v2_diff_description(previews) {
        request = request.description(desc);
    }
    let pending = connection.send_request(request).block_task();
    tokio::pin!(pending);
    let response = tokio::select! {
        response = &mut pending => response,
        _ = cancel.changed() => return crate::tui::WriteVerdict::Denied,
    };
    match response {
        Ok(response) => match response.outcome {
            schema::RequestPermissionOutcome::Selected(ref selected)
                if selected.option_id.0.as_ref() == "allow" =>
            {
                crate::tui::WriteVerdict::Once
            }
            schema::RequestPermissionOutcome::Selected(ref selected)
                if selected.option_id.0.as_ref() == "always" =>
            {
                crate::tui::WriteVerdict::Always
            }
            _ => crate::tui::WriteVerdict::Denied,
        },
        Err(_) => crate::tui::WriteVerdict::Denied,
    }
}

async fn answer_one_elicitation_v2(
    connection: &ConnectionTo<Client>,
    session_id: &schema::SessionId,
    question: String,
    reply: tokio::sync::oneshot::Sender<String>,
    cancel: &mut watch::Receiver<bool>,
) {
    {
        if *cancel.borrow() {
            return;
        }
        let request = schema::CreateElicitationRequest::new(
            schema::ElicitationFormMode::new(
                schema::ElicitationSessionScope::new(session_id.clone()),
                schema::ElicitationSchema::new().string("answer", true),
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
                .map(|value| crate::acp::engine::answer_from_elicitation(&value))
                .unwrap_or_else(|error| format!("error: elicitation response: {error}")),
            Err(error) => format!("error: ACP elicitation failed: {error}"),
        };
        let _ = reply.send(answer);
    }
}

/// ACP `usage_update` is context-window state. Emit the post-turn estimate
/// when the model has a known window; unknown models omit it rather than
/// inventing a size.
async fn send_usage_update(
    connection: &ConnectionTo<Client>,
    session_id: &schema::SessionId,
    agent: &Arc<Mutex<LightAgent>>,
) {
    let mut guard = agent.lock().await;
    guard.refresh_context_estimate();
    let Some(window) = crate::config::model_context_window(guard.context_window_model()) else {
        return;
    };
    let _ = send_update(
        connection,
        session_id,
        schema::SessionUpdate::UsageUpdate(
            schema::UsageUpdate::new()
                .used(u64::from(guard.estimated_context_tokens))
                .size(u64::from(window)),
        ),
    );
}

pub async fn serve(cfg: AppConfig) -> Result<()> {
    let state = Arc::new(V2State::new(cfg));

    Agent
        .v2()
        .name("freeloop")
        .on_receive_request(
            {
                let state = Arc::clone(&state);
                async move |request: schema::InitializeRequest, responder, _cx| {
                    let supports_form = request
                        .capabilities
                        .elicitation
                        .as_ref()
                        .is_some_and(|caps| caps.supports_form());
                    state.set_form_elicitation(supports_form);
                    responder.respond(
                        schema::InitializeResponse::new(
                            request.protocol_version,
                            schema::Implementation::new("freeloop", env!("CARGO_PKG_VERSION")),
                        )
                        .capabilities(
                            schema::AgentCapabilities::new()
                                .session(schema::SessionCapabilities::new()),
                        ),
                    )
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = Arc::clone(&state);
                async move |request: schema::NewSessionRequest,
                            responder: Responder<schema::NewSessionResponse>,
                            connection: ConnectionTo<Client>| {
                    let cwd = workdir_from_cwd(&request.cwd);
                    let session_id = match state.create(cwd.clone()).await {
                        Ok(id) => id,
                        Err(e) => return responder.respond_with_error(e),
                    };
                    responder.respond(schema::NewSessionResponse::new(session_id.clone()))?;
                    advertise_commands(&connection, &session_id, &cwd)?;
                    let agent = {
                        let sessions = state.sessions.lock().await;
                        sessions.get(&session_id).map(|s| Arc::clone(&s.agent))
                    };
                    if let Some(agent) = agent {
                        send_usage_update(&connection, &session_id, &agent).await;
                    }
                    send_update(
                        &connection,
                        &session_id,
                        schema::SessionUpdate::StateUpdate(schema::StateUpdate::Idle(
                            schema::IdleStateUpdate::new(),
                        )),
                    )
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = Arc::clone(&state);
                async move |request: schema::ResumeSessionRequest,
                            responder: Responder<schema::ResumeSessionResponse>,
                            connection: ConnectionTo<Client>| {
                    let replay = match &request.replay_from {
                        None => false,
                        Some(schema::ReplayFrom::Start(_)) => true,
                        Some(_) => {
                            return responder.respond_with_error(
                                Error::invalid_params().data("unsupported replay cursor"),
                            );
                        }
                    };
                    let ui = match state.resume(&request).await {
                        Ok(ui) => ui,
                        Err(e) => return responder.respond_with_error(e),
                    };
                    if replay {
                        let mut seq = 0u64;
                        for m in &ui {
                            if let Some(update) = replay_v2_update(m, &mut seq) {
                                send_update(&connection, &request.session_id, update)?;
                            }
                        }
                        send_update(
                            &connection,
                            &request.session_id,
                            schema::SessionUpdate::ReplayComplete(schema::ReplayComplete::new()),
                        )?;
                    }
                    let cwd = workdir_from_cwd(&request.cwd);
                    advertise_commands(&connection, &request.session_id, &cwd)?;
                    let agent = {
                        let sessions = state.sessions.lock().await;
                        sessions
                            .get(&request.session_id)
                            .map(|s| Arc::clone(&s.agent))
                    };
                    if let Some(agent) = agent {
                        send_usage_update(&connection, &request.session_id, &agent).await;
                    }
                    send_update(
                        &connection,
                        &request.session_id,
                        schema::SessionUpdate::StateUpdate(schema::StateUpdate::Idle(
                            schema::IdleStateUpdate::new(),
                        )),
                    )?;
                    responder.respond(schema::ResumeSessionResponse::new())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let state = Arc::clone(&state);
                async move |request: schema::PromptRequest,
                            responder: Responder<schema::PromptResponse>,
                            connection: ConnectionTo<Client>| {
                    let prompt: String = request
                        .prompt
                        .iter()
                        .filter_map(|b| match b {
                            schema::ContentBlock::Text(t) => Some(t.text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    if prompt.is_empty() {
                        return responder.respond_with_error(
                            Error::invalid_params().data("prompt must include text content"),
                        );
                    }

                    let session_id = request.session_id.clone();
                    let user_message_id = schema::MessageId::new("user-1");
                    responder.respond(schema::PromptResponse::new(user_message_id))?;

                    let task_conn = connection.clone();
                    connection.spawn({
                        let state = Arc::clone(&state);
                        async move {
                            let _ = send_update(
                                &task_conn,
                                &session_id,
                                schema::SessionUpdate::StateUpdate(schema::StateUpdate::Running(
                                    schema::RunningStateUpdate::new(),
                                )),
                            );

                            let session = {
                                let sessions = state.sessions.lock().await;
                                sessions.get(&session_id).map(|s| {
                                    (
                                        Arc::clone(&s.agent),
                                        s.workdir.clone(),
                                        Arc::clone(&s.config),
                                    )
                                })
                            };
                            let Some((agent, workdir, config)) = session else {
                                return Ok(());
                            };
                            let message_id = schema::MessageId::new("agent-1");

                            // Carried built-ins run against agent state only —
                            // no model turn: reply as one chunk and end the
                            // round early (the tail below stays turn-only).
                            if let Some((cmd, args)) = builtins::dispatch(&prompt) {
                                match builtins::run(
                                    cmd,
                                    &args,
                                    builtins::Ctx {
                                        agent: &agent,
                                        workdir: &workdir,
                                        cfg: &config,
                                    },
                                )
                                .await
                                {
                                    Ok(text) => {
                                        let _ = send_update(
                                            &task_conn,
                                            &session_id,
                                            schema::SessionUpdate::AgentMessageChunk(
                                                schema::ContentChunk::new(
                                                    text.into(),
                                                    message_id.clone(),
                                                ),
                                            ),
                                        );
                                        let guard = agent.lock().await;
                                        let _ = crate::session::save(&guard, &workdir);
                                        drop(guard);
                                        send_usage_update(&task_conn, &session_id, &agent).await;
                                        let _ = send_update(
                                            &task_conn,
                                            &session_id,
                                            schema::SessionUpdate::StateUpdate(
                                                schema::StateUpdate::Idle(
                                                    schema::IdleStateUpdate::new()
                                                        .stop_reason(schema::StopReason::EndTurn),
                                                ),
                                            ),
                                        );
                                    }
                                    Err(error) => {
                                        // v1-tail parity: error chunk + Idle(Error).
                                        let msg = format!("{error:#}");
                                        let _ = send_update(
                                            &task_conn,
                                            &session_id,
                                            schema::SessionUpdate::AgentMessageChunk(
                                                schema::ContentChunk::new(
                                                    format!("error: {msg}").into(),
                                                    message_id.clone(),
                                                ),
                                            ),
                                        );
                                        let _ = send_update(
                                            &task_conn,
                                            &session_id,
                                            schema::SessionUpdate::StateUpdate(
                                                schema::StateUpdate::Idle(
                                                    schema::IdleStateUpdate::new().stop_reason(
                                                        schema::StopReason::Error(
                                                            schema::ErrorStopReason::new().error(
                                                                schema::Error::internal_error()
                                                                    .data(serde_json::json!(msg)),
                                                            ),
                                                        ),
                                                    ),
                                                ),
                                            ),
                                        );
                                    }
                                }
                                return Ok(());
                            }
                            let review_turn = prompt
                                .trim()
                                .strip_prefix('/')
                                .and_then(|r| r.split_whitespace().next())
                                .is_some_and(|n| n == "review");
                            let prompt = {
                                let guard = agent.lock().await;
                                expand_slash_for_turn(&prompt, &workdir, &guard.ui_messages())
                            };
                            if review_turn {
                                agent.lock().await.arm_read_only_turn();
                            }
                            let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
                            {
                                let sessions = state.sessions.lock().await;
                                if let Some(s) = sessions.get(&session_id) {
                                    *s.cancel_tx.lock().await = Some(cancel_tx);
                                }
                            }

                            let think_id = schema::MessageId::new("think-1");
                            let mut tool_index = 0u64;
                            let (ask_tx, ask_rx) = mpsc::unbounded_channel();
                            // Unconditional like v1: write/edit approval
                            // rides this channel as core `session/request_permission`;
                            // elicitation stays capability-gated in the bridge.
                            let elicitation = state.supports_form_elicitation();
                            let ask_task = {
                                let conn = task_conn.clone();
                                let sid = session_id.clone();
                                let cancel = cancel_rx.clone();
                                Some(tokio::spawn(answer_asks_v2(
                                    ask_rx,
                                    conn,
                                    sid,
                                    cancel,
                                    elicitation,
                                )))
                            };
                            let ask_tx = Some(ask_tx);
                            let tool_update =
                                |u: schema::SessionUpdate| -> agent_client_protocol::Result<()> {
                                    send_update(&task_conn, &session_id, u)
                                };
                            let usage_agent = Arc::clone(&agent);
                            let result = LightAgent::run_user_turn_shared_with_ask(
                                agent,
                                prompt,
                                |ev| {
                                    let update = match ev {
                                        ObserveEvent::ModelWait => return,
                                        ObserveEvent::AssistantDelta { text } => {
                                            schema::SessionUpdate::AgentMessageChunk(
                                                schema::ContentChunk::new(
                                                    text.to_string().into(),
                                                    message_id.clone(),
                                                ),
                                            )
                                        }
                                        ObserveEvent::ThinkingDelta { text } => {
                                            schema::SessionUpdate::AgentThoughtChunk(
                                                schema::ContentChunk::new(
                                                    text.to_string().into(),
                                                    think_id.clone(),
                                                ),
                                            )
                                        }
                                        ObserveEvent::ToolStart { name, arguments } => {
                                            tool_index += 1;
                                            let title = format!(
                                                "{name} {}",
                                                crate::acp::engine::truncate(arguments, 96)
                                            );
                                            {
                                                let mut update = schema::ToolCallUpdate::new(
                                                    format!("freeloop-tool-{tool_index}"),
                                                )
                                                .name(name)
                                                .title(title)
                                                .status(schema::ToolCallStatus::InProgress)
                                                .kind(tool_kind_v2(name));
                                                if let Some(args) =
                                                    crate::acp::engine::parse_tool_arguments(
                                                        arguments,
                                                    )
                                                {
                                                    update = update.raw_input(args);
                                                }
                                                schema::SessionUpdate::ToolCallUpdate(update)
                                            }
                                        }
                                        ObserveEvent::ToolEnd { body } => {
                                            let status = if body.starts_with("error") {
                                                schema::ToolCallStatus::Failed
                                            } else {
                                                schema::ToolCallStatus::Completed
                                            };
                                            schema::SessionUpdate::ToolCallUpdate(
                                                schema::ToolCallUpdate::new(format!(
                                                    "freeloop-tool-{tool_index}"
                                                ))
                                                .status(status)
                                                .title(format!(
                                                    "tool result: {}",
                                                    crate::acp::engine::truncate(body, 2000)
                                                )),
                                            )
                                        }
                                    };
                                    let _ = tool_update(update);
                                    // Same as v1: a `todo_write` call IS the
                                    // plan — emit a native plan update after
                                    // the tool call so the list panel tracks.
                                    if let ObserveEvent::ToolStart {
                                        name: "todo_write",
                                        arguments,
                                    } = ev
                                        && let Some(items) =
                                            crate::acp::engine::todo_items(arguments)
                                    {
                                        let entries = items
                                            .iter()
                                            .map(|it| {
                                                schema::PlanEntry::new(
                                                    it.content.clone(),
                                                    schema::PlanEntryPriority::Medium,
                                                    match it.status.as_str() {
                                                        "in_progress" => {
                                                            schema::PlanEntryStatus::InProgress
                                                        }
                                                        "completed" => {
                                                            schema::PlanEntryStatus::Completed
                                                        }
                                                        _ => schema::PlanEntryStatus::Pending,
                                                    },
                                                )
                                            })
                                            .collect();
                                        let _ = tool_update(schema::SessionUpdate::PlanUpdate(
                                            schema::PlanUpdate::new(
                                                schema::PlanUpdateContent::items(
                                                    "freeloop-todo",
                                                    entries,
                                                ),
                                            ),
                                        ));
                                    }
                                },
                                cancel_rx,
                                None,
                                ask_tx.as_ref(),
                                None,
                            )
                            .await;
                            drop(ask_tx);
                            if let Some(task) = ask_task {
                                let _ = task.await;
                            }

                            {
                                let sessions = state.sessions.lock().await;
                                if let Some(s) = sessions.get(&session_id) {
                                    *s.cancel_tx.lock().await = None;
                                }
                            }
                            send_usage_update(&task_conn, &session_id, &usage_agent).await;
                            // Deltas (live or the post-hoc emit on the
                            // non-stream path) already delivered the reply —
                            // the tail only reports how the turn ended.
                            let stop = match &result {
                                Ok(_) => {
                                    let guard = usage_agent.lock().await;
                                    let _ = crate::session::save(&guard, &workdir);
                                    schema::StopReason::EndTurn
                                }
                                Err(e) if crate::provider::is_interrupted(e) => {
                                    schema::StopReason::Cancelled
                                }
                                Err(e) => {
                                    let msg = format!("{e:#}");
                                    let _ = send_update(
                                        &task_conn,
                                        &session_id,
                                        schema::SessionUpdate::AgentMessageChunk(
                                            schema::ContentChunk::new(
                                                format!("error: {msg}").into(),
                                                message_id.clone(),
                                            ),
                                        ),
                                    );
                                    schema::StopReason::Error(
                                        schema::ErrorStopReason::new().error(
                                            schema::Error::internal_error()
                                                .data(serde_json::json!(msg)),
                                        ),
                                    )
                                }
                            };
                            let _ = send_update(
                                &task_conn,
                                &session_id,
                                schema::SessionUpdate::StateUpdate(schema::StateUpdate::Idle(
                                    schema::IdleStateUpdate::new().stop_reason(stop),
                                )),
                            );
                            Ok(())
                        }
                    })?;
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            {
                let state = Arc::clone(&state);
                async move |notification: schema::CancelSessionNotification, _cx| {
                    let sessions = state.sessions.lock().await;
                    if let Some(s) = sessions.get(&notification.session_id)
                        && let Some(tx) = s.cancel_tx.lock().await.as_ref()
                    {
                        let _ = tx.send(true);
                    }
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_to(Stdio::new())
        .await
}

/// v2 `ToolKind` mirrors [`crate::acp::engine::tool_kind_for_name`] (separate types).
fn tool_kind_v2(name: &str) -> schema::ToolKind {
    match name {
        "read_file" | "grep" | "glob_file_search" | "list_dir" | "web_fetch" | "web_search"
        | "mcp_call" | "lsp" | "calculate" => schema::ToolKind::Read,
        "write_file" | "patch_file" | "multi_edit" => schema::ToolKind::Edit,
        "run_command" | "background_task" | "spawn_agent" => schema::ToolKind::Execute,
        "todo_write" => schema::ToolKind::Think,
        "ask_user" => schema::ToolKind::Fetch,
        _ => schema::ToolKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppConfig, Provider};

    fn cfg() -> AppConfig {
        AppConfig {
            provider: Provider::Glm,
            model: "m".into(),
            base_url: "http://127.0.0.1:9".into(),
            api_key: "k".into(),
            workdir: std::env::temp_dir(),
            ..AppConfig::test()
        }
    }

    #[test]
    fn replay_v2_maps_roles_to_chunks() {
        let cases = [
            (UiRole::User, "user_message_chunk"),
            (UiRole::Assistant, "agent_message_chunk"),
            (UiRole::Thinking, "agent_thought_chunk"),
        ];
        let mut seq = 0u64;
        for (role, want) in cases {
            let upd = replay_v2_update(&UiMessage::with_role(role, "body"), &mut seq)
                .expect("chunk expected");
            let tag = serde_json::to_value(&upd).unwrap()["sessionUpdate"]
                .as_str()
                .unwrap()
                .to_string();
            assert_eq!(tag, want, "role {role:?}");
        }
        assert!(replay_v2_update(&UiMessage::with_role(UiRole::Tool, "x"), &mut seq).is_none());
    }

    #[tokio::test]
    async fn create_allocates_distinct_sessions() {
        let state = V2State::new(cfg());
        let dir = std::env::temp_dir();

        let id1 = state.create(dir.clone()).await.unwrap();
        let id2 = state.create(dir).await.unwrap();
        assert_ne!(id1, id2);
        assert_eq!(state.sessions.lock().await.len(), 2);
    }
}
