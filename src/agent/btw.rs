//! `/btw` side question (intel round 13, dsh-code `/btw` parity): a
//! read-only child agent answers one question without the exchange ever
//! entering the parent conversation. The parent's histories are untouched;
//! only the final answer is rendered (as a `[sys]` block via the event
//! channel) and the child's usage folds into the parent's session totals.

use std::sync::Arc;

use tokio::sync::watch;

use super::{Agent, TokenStats};

/// Build the read-only side-question child from the parent's current state.
/// Mirrors the `spawn_agent` inheritance list (fallback client, model layer,
/// hooks, skills, MCP/LSP managers) so "same tools" is honest, with two
/// deliberate differences: the child is always **read-only** (and therefore
/// never sandboxed — a codebox worktree would hide the parent's uncommitted
/// changes, which is exactly what a side question usually needs to see), and
/// its session cwd resets (a side question must not move the main shell cwd).
pub(crate) fn side_question_child(parent: &mut Agent) -> Agent {
    let mut policy = parent.shell_policy.clone();
    // Fresh session cwd — a child's `cd` must not move the parent's session.
    policy.reset_session_cwd();
    let mut child = Agent::new_shared(
        parent.client.clone(),
        parent.workdir.clone(),
        policy,
        parent.depth + 1,
    );
    child.fallback_client = parent.fallback_client.clone();
    child.weak_model = parent.weak_model.clone();
    child.heal = parent.heal.clone();
    child.format_cmd = parent.format_cmd.clone();
    child.skill_catalog = parent.skill_catalog.clone();
    // Shared managers: the child hits the same server processes — the mutex
    // serializes access and no second spawn is needed.
    child.mcp = parent.mcp.clone();
    child.lsp = parent.lsp.clone();
    child.mcp_names = parent.mcp_names.clone();
    child.set_read_only(true);
    // Rebuild the prompt so the read-only mode + inherited catalog are visible.
    child.ensure_system_prompt();
    child
}

/// Run the question to completion in the child. Returns the answer plus the
/// child's token stats for the caller to fold — this function never locks
/// the parent, so it composes safely with a busy main turn (the usage fold
/// rides the event channel, exactly like `SummaryReady`).
pub(crate) async fn run_side_question(
    child: Arc<tokio::sync::Mutex<Agent>>,
    question: String,
    cancel: watch::Receiver<bool>,
) -> Result<(String, TokenStats), String> {
    let answer = Agent::run_user_turn_shared(child.clone(), question, |_| {}, cancel, None, None)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let stats = child.lock().await.token_stats;
    Ok((answer, stats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{ApiMessage, ApiRole, FunctionCall, ToolCall};
    use crate::provider::MockModel;
    use crate::tools::ShellPolicy;

    /// One dir per test — the nested-rules flake class (MEMORY): a shared
    /// pid-keyed dir lets one test's teardown delete another's fixture.
    fn tmp_workdir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("freeloop-btw-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn text_reply(text: &str) -> ApiMessage {
        ApiMessage {
            role: ApiRole::Assistant,
            content: Some(serde_json::Value::String(text.into())),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        }
    }

    #[tokio::test]
    async fn side_question_answers_without_touching_parent_history() {
        let wd = tmp_workdir("answer");
        let mock = Arc::new(MockModel::new(
            "m",
            vec![Ok((
                text_reply("the cache is cold on the first turn because nothing is warm yet"),
                Some("stop".into()),
                Some(crate::chat::TokenUsage {
                    prompt_tokens: Some(30),
                    completion_tokens: Some(7),
                    total_tokens: None,
                }),
            ))],
        ));
        let mut parent = Agent::new_shared(
            mock,
            std::sync::Arc::from(wd.as_path()),
            ShellPolicy::default(),
            0,
        );

        let child = side_question_child(&mut parent);
        assert!(child.read_only, "the side-question child is read-only");
        let child = Arc::new(tokio::sync::Mutex::new(child));
        let (_tx, rx) = watch::channel(false);
        let (answer, stats) = run_side_question(child, "why is the cache cold?".into(), rx)
            .await
            .unwrap();
        assert_eq!(
            answer,
            "the cache is cold on the first turn because nothing is warm yet"
        );
        assert_eq!(stats.session_prompt, 30, "child usage returns for the fold");
        assert_eq!(stats.session_completion, 7);

        // The core /btw contract: the exchange never entered the parent —
        // the only api_history row is the construction-time system prompt,
        // the ui transcript is empty, and no usage arrived until the fold.
        assert_eq!(parent.api_history.len(), 1, "system prompt only");
        let ui = parent.ui_history.lock().unwrap();
        assert!(ui.is_empty(), "side question must not touch the transcript");
        drop(ui);
        assert_eq!(parent.token_stats.session_prompt, 0);
        let _ = std::fs::remove_dir_all(&wd);
    }

    #[tokio::test]
    async fn side_question_child_denies_writes() {
        let wd = tmp_workdir("deny");
        let write_call = ApiMessage {
            role: ApiRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "w1".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "write_file".into(),
                    arguments: r#"{"path":"pwned.rs","content":"written by the side question"}"#
                        .into(),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        };
        let mock = Arc::new(MockModel::new(
            "m",
            vec![
                Ok((write_call, Some("tool_calls".into()), None)),
                Ok((
                    text_reply("I could not write — answered from reading only"),
                    Some("stop".into()),
                    None,
                )),
            ],
        ));
        let mut parent = Agent::new_shared(
            mock,
            std::sync::Arc::from(wd.as_path()),
            ShellPolicy::default(),
            0,
        );
        let child = Arc::new(tokio::sync::Mutex::new(side_question_child(&mut parent)));
        let (_tx, rx) = watch::channel(false);
        let (answer, _) = run_side_question(child, "try to write a file".into(), rx)
            .await
            .unwrap();

        // Unavailable tools, not prompt wording, enforce the restriction —
        // the read-only gate denied the write and nothing landed on disk.
        assert!(
            !wd.join("pwned.rs").exists(),
            "read-only child must not write"
        );
        assert_eq!(answer, "I could not write — answered from reading only");
        assert_eq!(parent.api_history.len(), 1, "parent history untouched");
        let _ = std::fs::remove_dir_all(&wd);
    }
}
