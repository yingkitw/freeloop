use anyhow::{Context, Result};
use tokio::sync::{mpsc, watch};

use crate::chat::ToolCall;
use crate::provider::INTERRUPTED;
use crate::tools::{ShellPolicy, ToolOutcome, command_for_approval};
use crate::tui::{AgentEvent, AskUserRequest, CommandApproval, WriteApproval, WriteVerdict};

/// Result of shell gating before `execute_tool`.
pub(crate) enum ShellGate {
    NotShell,
    Run { bypass_allowlist: bool },
    Denied(String),
}

/// One approval prompt per step: collect every `run_command` call in `calls`
/// that needs interactive approval and ask the TUI once. `Ok(Some(verdict))`
/// applies to all calls in the batch; `Ok(None)` means nothing needed approval
/// or no TUI is attached (headless denial is worded in `resolve_shell_gate`).
pub(crate) async fn resolve_shell_approvals(
    calls: &[ToolCall],
    policy: &ShellPolicy,
    ui_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
    auto: bool,
) -> Result<Option<bool>> {
    let commands: Vec<String> = calls
        .iter()
        .filter_map(|c| command_for_approval(&c.function.name, &c.function.arguments))
        .filter(|cmd| policy.needs_interactive_approval(cmd))
        .collect();
    if commands.is_empty() {
        return Ok(None);
    }
    // Auto-approve answers would-be prompts with yes — but only when an
    // interactive consumer exists: headless/exec stays fail-closed (exec has
    // `--approve-shell` for unattended runs). The deny list and the
    // allowlist were already consulted inside `needs_interactive_approval`.
    if auto && ui_tx.is_some() {
        return Ok(Some(true));
    }
    let Some(tx) = ui_tx else {
        return Ok(None);
    };
    let (reply, rx) = tokio::sync::oneshot::channel();
    tx.send(AgentEvent::CommandApproval(CommandApproval {
        commands,
        reply,
    }))
    .map_err(|_| anyhow::anyhow!("ui channel closed"))?;
    Ok(Some(rx.await.unwrap_or(false)))
}

/// `verdict`: batch approval result for this call (`Some`) when it was in an
/// approval batch; `None` means the step never prompted (no approval needed or
/// headless). `headless` only picks the denial wording.
pub(crate) fn resolve_shell_gate(
    name: &str,
    args: &str,
    policy: &ShellPolicy,
    verdict: Option<bool>,
    headless: bool,
) -> Result<ShellGate> {
    let Some(command) = command_for_approval(name, args) else {
        return Ok(ShellGate::NotShell);
    };
    if !policy.needs_interactive_approval(&command) {
        return Ok(ShellGate::Run {
            bypass_allowlist: false,
        });
    }
    match verdict {
        Some(true) => Ok(ShellGate::Run {
            bypass_allowlist: policy.is_restrictive() && !policy.is_allowed(&command),
        }),
        _ => Ok(ShellGate::Denied(
            if headless {
                "error: shell command requires TUI approval (use freeloop TUI or relax [shell] in config)"
            } else {
                "error: user denied shell command"
            }
            .into(),
        )),
    }
}

/// File-mutating tools — every call is gated when an interactive consumer
/// (TUI or the ACP permission bridge) is attached. Headless runs keep the
/// old ungated behavior: with nobody to ask, a gate would make headless
/// read-only.
pub(crate) const WRITE_TOOLS: &[&str] = &["write_file", "patch_file", "multi_edit"];

/// Human-readable `name path` label for the approval banner. `multi_edit`
/// lists each target file as its own line so the user sees the full blast
/// radius before approving.
pub(crate) fn describe_write(name: &str, args: &str) -> Vec<String> {
    let parsed: serde_json::Result<serde_json::Value> = serde_json::from_str(args);
    let Ok(json) = parsed else {
        return vec![name.to_string()];
    };
    if name == "multi_edit" {
        let paths: Vec<String> = json
            .get("edits")
            .and_then(|e| e.as_array())
            .map(|edits| {
                edits
                    .iter()
                    .filter_map(|e| e.get("path").and_then(|p| p.as_str()))
                    .map(|p| format!("{name} {p}"))
                    .collect()
            })
            .unwrap_or_default();
        return if paths.is_empty() {
            vec![name.to_string()]
        } else {
            paths
        };
    }
    match json.get("path").and_then(|p| p.as_str()) {
        Some(path) => vec![format!("{name} {path}")],
        None => vec![name.to_string()],
    }
}

/// One approval prompt per step covering every write/edit call in `calls`,
/// mirroring `resolve_shell_approvals`. Returns `Ok(None)` when no write
/// calls exist or no interactive channel is attached (headless pass-through);
/// `Some(verdict)` applies to all write calls in the batch.
pub(crate) async fn resolve_write_approvals(
    workdir: &std::path::Path,
    calls: &[ToolCall],
    ui_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
    auto: bool,
) -> Result<Option<WriteVerdict>> {
    // Auto-approve: answer Always without building the diff banner or
    // prompting. `[[policy]]` deny rules were resolved before this call and
    // still win. Headless stays fail-closed.
    if auto && ui_tx.is_some() {
        return Ok(Some(WriteVerdict::Always));
    }
    let mut previews: Vec<crate::tools::WritePreview> = Vec::new();
    for call in calls
        .iter()
        .filter(|c| WRITE_TOOLS.contains(&c.function.name.as_str()))
    {
        let mut per_call = crate::tools::preview_write_call(
            workdir,
            &call.function.name,
            &call.function.arguments,
        );
        if per_call.is_empty() {
            // Unparseable args still gate — labels only, no diff.
            per_call = describe_write(&call.function.name, &call.function.arguments)
                .into_iter()
                .map(|label| crate::tools::WritePreview {
                    label,
                    content: None,
                })
                .collect();
        }
        previews.extend(per_call);
    }
    if previews.is_empty() {
        return Ok(None);
    }
    let Some(tx) = ui_tx else {
        return Ok(None);
    };
    let (reply, rx) = tokio::sync::oneshot::channel();
    tx.send(AgentEvent::WriteApproval(WriteApproval { previews, reply }))
        .map_err(|_| anyhow::anyhow!("ui channel closed"))?;
    // Dropped channel fails closed, same as shell.
    Ok(Some(rx.await.unwrap_or(WriteVerdict::Denied)))
}

/// Per-tool gate applied inside `execute_one_tool_shared`. Resolution
/// order: `[[policy]]` deny beats everything (no verdict can rescue it),
/// then the interactive batch verdict. Non-write tools, policy-allowed
/// calls, and ungated batches (`None`) pass.
pub(crate) fn write_gate_denied(
    name: &str,
    gate: &crate::policy::WriteCallGate,
    verdict: Option<WriteVerdict>,
) -> Option<String> {
    if !WRITE_TOOLS.contains(&name) {
        return None;
    }
    if let crate::policy::WriteCallGate::PolicyDenied(path) = gate {
        return Some(format!(
            "error: write to `{path}` denied by [[policy]] in config — remove or narrow the rule to allow"
        ));
    }
    if verdict == Some(WriteVerdict::Denied) {
        Some("error: user denied file write".into())
    } else {
        None
    }
}

#[derive(serde::Deserialize)]
struct AskUserArgs {
    question: String,
}

/// `ask_user` — route the question through the TUI or a negotiated ACP
/// elicitation channel. Headless and unsupported ACP clients fail closed.
pub(crate) async fn ask_user_outcome(
    args: &str,
    ui_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
    ask_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
    cancel: &watch::Receiver<bool>,
) -> ToolOutcome {
    let Some(tx) = ui_tx.or(ask_tx) else {
        return ToolOutcome::ok(
            "error: ask_user is unavailable in this run (no interactive surface to answer in). Do not call ask_user again — decide with your best judgment and continue the task.".to_string(),
        );
    };
    let fut = async {
        match serde_json::from_str::<AskUserArgs>(args).context("parse ask_user JSON") {
            Err(e) => ToolOutcome::ok(format!("error: {e:#}")),
            Ok(q) => {
                let (reply, rx) = tokio::sync::oneshot::channel();
                let req = AskUserRequest {
                    question: q.question,
                    reply,
                };
                if tx.send(AgentEvent::AskUser(req)).is_err() {
                    return ToolOutcome::ok("error: ui channel closed".to_string());
                }
                ToolOutcome::ok(
                    rx.await
                        .unwrap_or_else(|_| "error: answer channel dropped".to_string()),
                )
            }
        }
    };
    let mut rx = cancel.clone();
    if *rx.borrow() {
        return ToolOutcome::ok(INTERRUPTED.to_string());
    }
    tokio::select! {
        out = fut => out,
        r = rx.changed() => {
            let _ = r;
            ToolOutcome::ok(INTERRUPTED.to_string())
        }
    }
}

#[derive(serde::Deserialize)]
struct SpawnAgentArgs {
    prompt: String,
    #[serde(default)]
    read_only: bool,
}

/// `spawn_agent` — run a delegated prompt in a child `Agent` sharing the
/// parent's client `Arc` (stateless per request). Depth-capped: sub-agents
/// cannot spawn agents. Headless — shell approvals inside the child fail
/// closed like `exec`. Cancel propagates through the shared watch token.
pub(crate) async fn spawn_agent_outcome(
    parent: &std::sync::Arc<tokio::sync::Mutex<super::Agent>>,
    workdir: &std::path::Path,
    args: &str,
    cancel: &watch::Receiver<bool>,
) -> ToolOutcome {
    let parsed: Result<SpawnAgentArgs> =
        serde_json::from_str(args).context("parse spawn_agent JSON");
    let (
        client,
        fallback,
        weak,
        heal,
        fmt,
        catalog,
        mcp,
        lsp,
        mcp_names,
        policy,
        depth,
        parent_read_only,
    ) = {
        let g = parent.lock().await;
        (
            g.client.clone(),
            g.fallback_client.clone(),
            g.weak_model.clone(),
            g.heal.clone(),
            g.format_cmd.clone(),
            g.skill_catalog.clone(),
            g.mcp.clone(),
            g.lsp.clone(),
            g.mcp_names.clone(),
            g.shell_policy.clone(),
            g.depth,
            g.read_only,
        )
    };
    let mut policy = policy;
    // Fresh session cwd — a child's `cd` must not move the parent's session.
    policy.reset_session_cwd();
    if depth >= 1 {
        return ToolOutcome::ok(
            "error: spawn_agent depth limit — sub-agents cannot spawn agents".to_string(),
        );
    }
    let a = match parsed {
        Ok(a) if !a.prompt.trim().is_empty() => a,
        Ok(_) => return ToolOutcome::ok("error: spawn_agent needs a non-empty prompt"),
        Err(e) => return ToolOutcome::ok(format!("error: {e:#}")),
    };
    // Writable children run in a codebox worktree when available — the
    // sandbox isolates their writes and auto-merges on a clean finish.
    // Read-only children stay in the real workdir: they can't write anyway
    // and a worktree would hide the parent's uncommitted changes.
    let sandbox = if a.read_only || parent_read_only || !super::codebox::enabled() {
        None
    } else {
        let (wd, p) = (workdir.to_path_buf(), a.prompt.clone());
        Some(
            tokio::task::spawn_blocking(move || super::codebox::create(&wd, &p))
                .await
                .unwrap_or_else(|e| Err(format!("sandbox task failed: {e}"))),
        )
    };
    let child_workdir = match &sandbox {
        Some(Ok(s)) => s.path.as_path(),
        _ => workdir,
    };
    let mut child = super::Agent::new_shared(
        client,
        std::sync::Arc::from(child_workdir),
        policy,
        depth + 1,
    );
    // Inherit the model-layer + hook settings so "same tools" is honest:
    // without fallback the child dies where the parent recovers; without
    // format/heal its writes skip the project's checks.
    child.fallback_client = fallback;
    child.weak_model = weak;
    child.heal = heal;
    child.format_cmd = fmt;
    child.skill_catalog = catalog;
    // Shared managers: the child hits the same server processes — the mutex
    // serializes access and no second spawn is needed.
    child.mcp = mcp;
    child.lsp = lsp;
    child.mcp_names = mcp_names;
    // Plan mode inherits: a writable child would bypass the parent's mode.
    if a.read_only || parent_read_only {
        child.set_read_only(true);
    }
    // Rebuild the prompt so the inherited catalog + mode are visible.
    child.ensure_system_prompt();
    let child = std::sync::Arc::new(tokio::sync::Mutex::new(child));
    let child_for_stats = child.clone();
    // Boxed: spawn_agent → run_user_turn → spawn_agent is async recursion.
    let fut = Box::pin(super::Agent::run_user_turn_shared(
        child,
        a.prompt,
        |_| {},
        cancel.clone(),
        None,
        None,
    ));
    let (body, clean) = match fut.await {
        Ok(text) => (text, true),
        Err(e) => (format!("error: sub-agent failed: {e:#}"), false),
    };
    // Fold the child's spent usage into the parent's totals (pi `appendUsage`
    // parity) — otherwise the child's token spend dies with the dropped child
    // agent and the parent's turn line + `/status` undercount. The child lock
    // is released before the parent lock is taken (no nested locks).
    let child_usage = child_for_stats.lock().await.token_stats;
    parent.lock().await.token_stats.merge_subagent(&child_usage);
    let mut out = body;
    if let Some(sb) = sandbox {
        match sb {
            // Only a clean finish auto-merges — a failed/cancelled child may
            // have left partial work that shouldn't land in the checkout.
            Ok(sb) if clean => {
                let (wd, name) = (workdir.to_path_buf(), sb.name.clone());
                let applied =
                    tokio::task::spawn_blocking(move || super::codebox::apply(&wd, &name))
                        .await
                        .unwrap_or_else(|e| Err(format!("apply task failed: {e}")));
                match applied {
                    Ok(msg) => {
                        out.push_str(&format!(
                            "\n\n[codebox] sandbox '{}' merged and removed",
                            sb.name
                        ));
                        let msg = msg.trim();
                        if !msg.is_empty() {
                            out.push_str(&format!("\n{msg}"));
                        }
                    }
                    Err(e) => out.push_str(&format!(
                        "\n\n[codebox] sandbox '{}' kept at {} — auto-apply failed: {e}\n\
                         Review with `codebox diff {}` / `codebox apply {}` / `codebox discard {}`",
                        sb.name,
                        sb.path.display(),
                        sb.name,
                        sb.name,
                        sb.name
                    )),
                }
            }
            Ok(sb) => out.push_str(&format!(
                "\n\n[codebox] sandbox '{}' kept at {} — sub-agent did not finish cleanly; \
                 review with `codebox diff {}` / `codebox apply {}` / `codebox discard {}`",
                sb.name,
                sb.path.display(),
                sb.name,
                sb.name,
                sb.name
            )),
            Err(e) => out.push_str(&format!(
                "\n\n[codebox] sandbox unavailable ({e}) — sub-agent ran in {}",
                workdir.display()
            )),
        }
    }
    ToolOutcome::ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{FunctionCall, ToolCall};
    use crate::tools::ShellPolicy;

    fn shell_call(id: &str, command: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "run_command".into(),
                arguments: format!(r#"{{"command":"{command}"}}"#),
            },
        }
    }

    #[test]
    fn headless_read_only_skips_approval_when_required() {
        let policy = ShellPolicy::new(vec![], true);
        let gate =
            resolve_shell_gate("run_command", r#"{"command":"ls"}"#, &policy, None, true).unwrap();
        assert!(matches!(gate, ShellGate::Run { .. }));
    }

    #[test]
    fn headless_denies_write_under_require_approval() {
        let policy = ShellPolicy::new(vec![], true);
        let gate = resolve_shell_gate(
            "run_command",
            r#"{"command":"rm foo"}"#,
            &policy,
            None,
            true,
        )
        .unwrap();
        match gate {
            ShellGate::Denied(msg) => assert!(msg.contains("requires TUI approval")),
            _ => panic!("expected Denied"),
        }
    }

    #[test]
    fn batch_approve_runs_all() {
        let policy = ShellPolicy::new(vec![], true);
        for cmd in ["rm a", "mv b c"] {
            let args = format!(r#"{{"command":"{cmd}"}}"#);
            let gate =
                resolve_shell_gate("run_command", &args, &policy, Some(true), false).unwrap();
            assert!(matches!(gate, ShellGate::Run { .. }));
        }
    }

    #[test]
    fn batch_deny_denies_all() {
        let policy = ShellPolicy::new(vec![], true);
        let gate = resolve_shell_gate(
            "run_command",
            r#"{"command":"rm a"}"#,
            &policy,
            Some(false),
            false,
        )
        .unwrap();
        match gate {
            ShellGate::Denied(msg) => assert_eq!(msg, "error: user denied shell command"),
            _ => panic!("expected Denied"),
        }
    }

    fn write_call(id: &str, name: &str, args: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: name.into(),
                arguments: args.into(),
            },
        }
    }

    #[test]
    fn describe_write_shows_path_for_single_file_tools() {
        assert_eq!(
            describe_write("write_file", r#"{"path":"src/a.rs","content":"x"}"#),
            vec!["write_file src/a.rs".to_string()]
        );
        assert_eq!(
            describe_write("patch_file", r#"{"path":"b.rs"}"#),
            vec!["patch_file b.rs".to_string()]
        );
    }

    #[test]
    fn describe_write_lists_every_multi_edit_target() {
        let args = r#"{"edits":[{"path":"a.rs"},{"path":"b.rs"}]}"#;
        assert_eq!(
            describe_write("multi_edit", args),
            vec!["multi_edit a.rs".to_string(), "multi_edit b.rs".to_string()]
        );
    }

    #[test]
    fn describe_write_degrades_to_the_tool_name_on_bad_json() {
        assert_eq!(
            describe_write("write_file", "not json"),
            vec!["write_file".to_string()]
        );
    }

    #[test]
    fn write_gate_denies_only_write_tools_on_reject() {
        let interactive = crate::policy::WriteCallGate::Interactive;
        assert!(
            write_gate_denied("write_file", &interactive, Some(WriteVerdict::Denied)).is_some()
        );
        assert!(
            write_gate_denied("patch_file", &interactive, Some(WriteVerdict::Denied)).is_some()
        );
        assert!(
            write_gate_denied("multi_edit", &interactive, Some(WriteVerdict::Denied)).is_some()
        );
        assert!(write_gate_denied("read_file", &interactive, Some(WriteVerdict::Denied)).is_none());
        assert!(write_gate_denied("write_file", &interactive, Some(WriteVerdict::Once)).is_none());
        assert!(
            write_gate_denied("write_file", &interactive, Some(WriteVerdict::Always)).is_none()
        );
        // Headless pass-through: no verdict means no gate.
        assert!(write_gate_denied("write_file", &interactive, None).is_none());
        // Policy deny beats even an approving batch verdict.
        let denied = crate::policy::WriteCallGate::PolicyDenied(".env".into());
        let msg = write_gate_denied("write_file", &denied, Some(WriteVerdict::Always)).unwrap();
        assert!(msg.contains("denied by [[policy]]"), "{msg}");
        assert!(msg.contains(".env"), "{msg}");
        // Policy allow passes even without any verdict.
        assert!(
            write_gate_denied(
                "write_file",
                &crate::policy::WriteCallGate::PolicyAllowed,
                None
            )
            .is_none()
        );
    }

    #[tokio::test]
    async fn write_approvals_empty_without_write_calls_or_channel() {
        let read_only = [write_call("1", "read_file", r#"{"path":"a"}"#)];
        assert!(
            resolve_write_approvals(std::path::Path::new("."), &read_only, None, false)
                .await
                .unwrap()
                .is_none()
        );
        let writes = [write_call("1", "write_file", r#"{"path":"a"}"#)];
        // Headless: no channel, no gate.
        assert!(
            resolve_write_approvals(std::path::Path::new("."), &writes, None, false)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn write_approvals_batch_verdict_applies_to_all() {
        let calls = [
            write_call("1", "write_file", r#"{"path":"a.rs"}"#),
            write_call("2", "patch_file", r#"{"path":"b.rs"}"#),
        ];
        let (tx, mut rx) = mpsc::unbounded_channel();
        let approve = tokio::spawn(async move {
            match rx.recv().await {
                Some(AgentEvent::WriteApproval(req)) => {
                    assert_eq!(req.previews.len(), 2);
                    let _ = req.reply.send(WriteVerdict::Once);
                }
                _ => panic!("expected WriteApproval"),
            }
        });
        let verdict = resolve_write_approvals(std::path::Path::new("."), &calls, Some(&tx), false)
            .await
            .unwrap();
        approve.await.unwrap();
        assert_eq!(verdict, Some(WriteVerdict::Once));
    }

    #[tokio::test]
    async fn write_approvals_dropped_channel_fails_closed() {
        let calls = [write_call("1", "write_file", r#"{"path":"a.rs"}"#)];
        let (tx, mut rx) = mpsc::unbounded_channel();
        let dropper = tokio::spawn(async move {
            if let Some(AgentEvent::WriteApproval(req)) = rx.recv().await {
                drop(req.reply); // bridge died mid-flight
            }
        });
        let verdict = resolve_write_approvals(std::path::Path::new("."), &calls, Some(&tx), false)
            .await
            .unwrap();
        dropper.await.unwrap();
        assert_eq!(verdict, Some(WriteVerdict::Denied));
    }

    #[tokio::test]
    async fn approvals_empty_when_nothing_needs_prompt() {
        let policy = ShellPolicy::new(vec![], true);
        let calls = vec![shell_call("1", "ls"), shell_call("2", "git status")];
        let verdict = resolve_shell_approvals(&calls, &policy, None, false)
            .await
            .unwrap();
        assert_eq!(verdict, None);
    }

    #[tokio::test]
    async fn approvals_batch_two_commands_one_prompt() {
        let policy = ShellPolicy::new(vec![], true);
        let calls = vec![
            shell_call("1", "rm target/x"),
            shell_call("2", "git status"), // read-only: not in the prompt
            shell_call("3", "mv a b"),
        ];
        let (tx, mut rx) = mpsc::unbounded_channel::<AgentEvent>();
        let approve = tokio::spawn(async move {
            match rx.recv().await.unwrap() {
                AgentEvent::CommandApproval(req) => {
                    assert_eq!(req.commands, vec!["rm target/x", "mv a b"]);
                    let _ = req.reply.send(true);
                }
                _ => panic!("expected CommandApproval"),
            }
        });
        let verdict = resolve_shell_approvals(&calls, &policy, Some(&tx), false)
            .await
            .unwrap();
        assert_eq!(verdict, Some(true));
        approve.await.unwrap();
    }

    fn text_reply(text: &str) -> crate::provider::ModelReply {
        (
            crate::chat::ApiMessage {
                role: crate::chat::ApiRole::Assistant,
                content: Some(serde_json::Value::String(text.into())),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
            },
            Some("stop".into()),
            None,
        )
    }

    /// Non-git temp dir — keeps `spawn_agent` tests on the codebox fallback
    /// path (a real repo + installed codebox would create actual sandboxes).
    fn tmp_workdir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "freeloop-agent-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn spawn_agent_runs_child_and_returns_reply() {
        use crate::provider::MockModel;
        let wd = tmp_workdir();
        let tool_call_msg = crate::chat::ApiMessage {
            role: crate::chat::ApiRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "s1".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "spawn_agent".into(),
                    arguments: r#"{"prompt":"child task"}"#.into(),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        };
        let mock = std::sync::Arc::new(MockModel::new(
            "m",
            vec![
                Ok((tool_call_msg, Some("tool_calls".into()), None)),
                Ok(text_reply("child answer")),
                Ok(text_reply("parent final")),
            ],
        ));
        let agent = std::sync::Arc::new(tokio::sync::Mutex::new(crate::agent::Agent::new_shared(
            mock.clone(),
            std::sync::Arc::from(wd.as_path()),
            ShellPolicy::default(),
            0,
        )));
        let (_tx, rx) = watch::channel(false);
        let reply =
            crate::agent::Agent::run_user_turn_shared(agent, "go".into(), |_| {}, rx, None, None)
                .await
                .unwrap();
        assert_eq!(reply, "parent final");
        let reqs = mock.requests.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        // Request #2 is the child's — its user message carries the delegated prompt.
        assert!(reqs[1].messages.iter().any(|m| {
            serde_json::to_string(&m.content)
                .unwrap_or_default()
                .contains("child task")
        }));
    }

    #[tokio::test]
    async fn spawn_agent_usage_folds_into_parent_stats() {
        use crate::provider::MockModel;
        let wd = tmp_workdir();
        let tool_call_msg = crate::chat::ApiMessage {
            role: crate::chat::ApiRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "s1".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "spawn_agent".into(),
                    arguments: r#"{"prompt":"child task"}"#.into(),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        };
        let usage = |p: u32, c: u32| {
            Some(crate::chat::TokenUsage {
                prompt_tokens: Some(p),
                completion_tokens: Some(c),
                total_tokens: None,
            })
        };
        let reply_with_usage = |text: &str, p: u32, c: u32| {
            (
                crate::chat::ApiMessage {
                    role: crate::chat::ApiRole::Assistant,
                    content: Some(serde_json::Value::String(text.into())),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                    reasoning_content: None,
                },
                Some("stop".into()),
                usage(p, c),
            )
        };
        // Shared mock: parent spawn call (no usage) → child turn (100/20) →
        // parent final (10/5).
        let mock = std::sync::Arc::new(MockModel::new(
            "m",
            vec![
                Ok((tool_call_msg, Some("tool_calls".into()), None)),
                Ok(reply_with_usage("child answer", 100, 20)),
                Ok(reply_with_usage("parent final", 10, 5)),
            ],
        ));
        let agent = std::sync::Arc::new(tokio::sync::Mutex::new(crate::agent::Agent::new_shared(
            mock.clone(),
            std::sync::Arc::from(wd.as_path()),
            ShellPolicy::default(),
            0,
        )));
        let (_tx, rx) = watch::channel(false);
        crate::agent::Agent::run_user_turn_shared(
            agent.clone(),
            "go".into(),
            |_| {},
            rx,
            None,
            None,
        )
        .await
        .unwrap();
        let g = agent.lock().await;
        assert_eq!(
            g.token_stats.turn_prompt, 110,
            "child usage joins the parent's turn"
        );
        assert_eq!(g.token_stats.turn_completion, 25);
        assert_eq!(g.token_stats.session_prompt, 110);
        assert_eq!(
            g.token_stats.turn_calls, 2,
            "child steps are not parent steps"
        );
    }

    #[tokio::test]
    async fn spawn_agent_inherits_fallback_client() {
        use crate::provider::MockModel;
        let tool_call_msg = crate::chat::ApiMessage {
            role: crate::chat::ApiRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "s1".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "spawn_agent".into(),
                    arguments: r#"{"prompt":"child task"}"#.into(),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        };
        // Primary serves: parent's spawn call, an ERROR for the child's first
        // request, then the parent's final reply.
        let primary = std::sync::Arc::new(MockModel::new(
            "m",
            vec![
                Ok((tool_call_msg, Some("tool_calls".into()), None)),
                Err(anyhow::anyhow!("primary down")),
                Ok(text_reply("parent final")),
            ],
        ));
        // Fallback serves the child's rescued request — only reachable if the
        // child actually inherited it.
        let fallback = std::sync::Arc::new(MockModel::text("fb", "child answer"));
        let wd = tmp_workdir();
        let parent = {
            let mut a = crate::agent::Agent::new_shared(
                primary.clone(),
                std::sync::Arc::from(wd.as_path()),
                ShellPolicy::default(),
                0,
            );
            a.fallback_client = Some(fallback.clone());
            std::sync::Arc::new(tokio::sync::Mutex::new(a))
        };
        let (_tx, rx) = watch::channel(false);
        let reply =
            crate::agent::Agent::run_user_turn_shared(parent, "go".into(), |_| {}, rx, None, None)
                .await
                .unwrap();
        assert_eq!(reply, "parent final");
        assert_eq!(
            fallback.requests.lock().unwrap().len(),
            1,
            "child turn must fall back to the inherited client"
        );
    }

    #[tokio::test]
    async fn spawn_agent_denied_at_depth_one() {
        use crate::provider::MockModel;
        let mock = std::sync::Arc::new(MockModel::text("m", "x"));
        let agent = std::sync::Arc::new(tokio::sync::Mutex::new(crate::agent::Agent::new_shared(
            mock,
            std::sync::Arc::from(std::path::Path::new(".")),
            ShellPolicy::default(),
            1,
        )));
        let (_tx, rx) = watch::channel(false);
        let out =
            spawn_agent_outcome(&agent, std::path::Path::new("."), r#"{"prompt":"x"}"#, &rx).await;
        assert!(out.body.contains("depth limit"), "{}", out.body);
    }
}

#[cfg(test)]
mod auto_approve_tests {
    use super::*;
    use crate::tui::WriteVerdict;
    use tokio::sync::mpsc;

    fn shell_call(id: &str, command: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            call_type: "function".into(),
            function: crate::chat::FunctionCall {
                name: "run_command".into(),
                arguments: format!(r#"{{"command":"{command}"}}"#),
            },
        }
    }

    fn write_call(id: &str, name: &str, args: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            call_type: "function".into(),
            function: crate::chat::FunctionCall {
                name: name.into(),
                arguments: args.into(),
            },
        }
    }

    #[tokio::test]
    async fn shell_auto_answers_yes_without_prompting() {
        let policy = ShellPolicy::new(vec![], true); // every command prompts
        let (tx, mut rx) = mpsc::unbounded_channel();
        let verdict = resolve_shell_approvals(
            &[shell_call("c", "rm -rf target")],
            &policy,
            Some(&tx),
            true, // auto
        )
        .await
        .unwrap();
        assert_eq!(verdict, Some(true), "auto answers yes");
        assert!(
            rx.try_recv().is_err(),
            "no CommandApproval event may reach the UI under auto-approve"
        );
    }

    #[tokio::test]
    async fn shell_auto_does_not_bypass_headless_fail_closed() {
        let policy = ShellPolicy::new(vec![], true);
        let verdict = resolve_shell_approvals(
            &[shell_call("c", "rm -rf target")],
            &policy,
            None, // headless
            true,
        )
        .await
        .unwrap();
        assert_eq!(verdict, None, "headless has no consumer to auto-answer");
    }

    #[tokio::test]
    async fn write_auto_answers_always_without_prompting() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let writes = [write_call(
            "w",
            "write_file",
            r#"{"path":"a.txt","content":"x"}"#,
        )];
        let verdict = resolve_write_approvals(std::path::Path::new("."), &writes, Some(&tx), true)
            .await
            .unwrap();
        assert_eq!(verdict, Some(WriteVerdict::Always));
        assert!(
            rx.try_recv().is_err(),
            "no WriteApproval event may reach the UI under auto-approve"
        );
    }

    #[tokio::test]
    async fn write_auto_does_not_bypass_headless_fail_closed() {
        let writes = [write_call(
            "w",
            "write_file",
            r#"{"path":"a.txt","content":"x"}"#,
        )];
        let verdict = resolve_write_approvals(std::path::Path::new("."), &writes, None, true)
            .await
            .unwrap();
        assert_eq!(verdict, None, "headless stays fail-closed");
    }
}
