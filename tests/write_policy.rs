//! End-to-end `[[policy]]` enforcement through real agent turns against the
//! mock provider: the security ordering (deny beats memory, per-call split
//! inside one batch, no-match stays interactive) pinned at the level users
//! actually depend on.

mod support;

use std::sync::Arc;

use freeloop::agent::Agent;
use freeloop::policy::{PolicyAction, PolicyRule};
use freeloop::provider::LlmClient;
use freeloop::tools::ShellPolicy;
use freeloop::tui::AgentEvent;
use support::{serve_bodies, sse_calls, sse_text};
use tokio::sync::{mpsc, watch};

fn rule(action: PolicyAction, paths: &[&str]) -> PolicyRule {
    PolicyRule {
        action,
        paths: paths.iter().map(|s| s.to_string()).collect(),
    }
}

fn write_args(path: &str, content: &str) -> String {
    serde_json::json!({"path": path, "content": content}).to_string()
}

fn tmp(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("freeloop-policy-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn cancel_pair() -> (watch::Sender<bool>, watch::Receiver<bool>) {
    watch::channel(false)
}

async fn run(
    agent: Arc<tokio::sync::Mutex<Agent>>,
    ui_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
) -> String {
    let (_tx, rx) = cancel_pair();
    Agent::run_user_turn_shared(agent, "write the files".into(), |_| {}, rx, ui_tx, None)
        .await
        .expect("turn completes")
}

/// One batch, two write calls, split verdicts: `.env` matches deny, `src/a.rs`
/// matches allow. The deny never executes and never prompts; the allow executes
/// with no prompt at all — zero WriteApproval events for the whole batch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn policy_splits_one_batch_per_call_without_prompting() {
    let env_args = write_args(".env", "SECRET=x");
    let src_args = write_args("src/a.rs", "fn a() {}");
    let (base, reqs) = serve_bodies(vec![
        sse_calls(&[
            ("c1", "write_file", &env_args),
            ("c2", "write_file", &src_args),
        ]),
        sse_text("done"),
    ]);
    let dir = tmp("split");
    let client = LlmClient::new(base, "k".into(), "m".into());
    let mut agent = Agent::new(client, Arc::from(dir.as_path()), ShellPolicy::default());
    agent.set_write_policy(vec![
        rule(PolicyAction::Deny, &[".env"]),
        rule(PolicyAction::Allow, &["src/**"]),
    ]);
    let agent = Arc::new(tokio::sync::Mutex::new(agent));

    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<AgentEvent>();
    let listener = tokio::spawn(async move {
        // Any approval event at all is a policy failure: deny doesn't ask,
        // allow doesn't ask — nothing in this batch is interactive.
        if let Ok(Some(event)) =
            tokio::time::timeout(std::time::Duration::from_millis(500), ui_rx.recv()).await
        {
            panic!("unexpected interactive event: {}", event_name(&event));
        }
    });

    let reply = run(Arc::clone(&agent), Some(&ui_tx)).await;
    assert_eq!(reply, "done");
    listener.await.unwrap();

    assert!(!dir.join(".env").exists(), "denied write must never land");
    assert_eq!(
        std::fs::read_to_string(dir.join("src/a.rs")).unwrap(),
        "fn a() {}",
        "allowed write executes with no prompt"
    );
    // The denial reaches the model as the tool result — second request
    // carries it in the tool message.
    let bodies = reqs.lock().unwrap();
    assert!(bodies.len() >= 2, "expected a follow-up request");
    assert!(
        bodies[1].contains("denied by [[policy]]"),
        "denial must reach the model: {}",
        &bodies[1][..bodies[1].len().min(400)]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The security ordering that matters most: the session always-allow memory
/// must never rescue a policy deny.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn policy_deny_beats_session_always_allow_memory() {
    let env_args = write_args(".env", "SECRET=x");
    let (base, _reqs) = serve_bodies(vec![
        sse_calls(&[("c1", "write_file", &env_args)]),
        sse_text("done"),
    ]);
    let dir = tmp("beats");
    let client = LlmClient::new(base, "k".into(), "m".into());
    let mut agent = Agent::new(client, Arc::from(dir.as_path()), ShellPolicy::default());
    agent.set_write_policy(vec![rule(PolicyAction::Deny, &[".env"])]);
    agent.set_writes_always_approved(true); // memory ON — deny must still win
    let agent = Arc::new(tokio::sync::Mutex::new(agent));

    let reply = run(Arc::clone(&agent), None).await;
    assert_eq!(reply, "done");
    assert!(!dir.join(".env").exists(), "memory rescued a policy deny");
    let _ = std::fs::remove_dir_all(&dir);
}

/// No matching rule = exactly the pre-policy behavior: the interactive
/// prompt fires and the user's verdict decides.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unmatched_write_still_prompts_interactively() {
    let readme_args = write_args("README.md", "hi");
    let (base, _reqs) = serve_bodies(vec![
        sse_calls(&[("c1", "write_file", &readme_args)]),
        sse_text("done"),
    ]);
    let dir = tmp("ask");
    let client = LlmClient::new(base, "k".into(), "m".into());
    let mut agent = Agent::new(client, Arc::from(dir.as_path()), ShellPolicy::default());
    agent.set_write_policy(vec![rule(PolicyAction::Allow, &["src/**"])]);
    let agent = Arc::new(tokio::sync::Mutex::new(agent));

    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<AgentEvent>();
    let responder = tokio::spawn(async move {
        match ui_rx.recv().await.expect("approval event") {
            AgentEvent::WriteApproval(req) => {
                assert_eq!(req.previews.len(), 1);
                assert_eq!(req.previews[0].label, "write_file README.md");
                let _ = req.reply.send(freeloop::tui::WriteVerdict::Once);
            }
            other => panic!("expected WriteApproval, got {}", event_name(&other)),
        }
    });

    let reply = run(Arc::clone(&agent), Some(&ui_tx)).await;
    assert_eq!(reply, "done");
    responder.await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("README.md")).unwrap(),
        "hi"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn event_name(event: &AgentEvent) -> &'static str {
    match event {
        AgentEvent::WriteApproval(_) => "WriteApproval",
        AgentEvent::CommandApproval(_) => "CommandApproval",
        AgentEvent::AskUser(_) => "AskUser",
        _ => "other",
    }
}
