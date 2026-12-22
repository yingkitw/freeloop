//! End-to-end regression: `run_user_turn_shared` must not hold the agent mutex
//! while waiting for shell approval — the TUI needs `blocking_lock` to render
//! the prompt and read y/n, so a held mutex deadlocks the UI.

mod support;

use std::sync::Arc;

use freeloop::agent::Agent;
use freeloop::provider::LlmClient;
use freeloop::tools::ShellPolicy;
use freeloop::tui::AgentEvent;
use support::{serve_bodies, sse_text, sse_tool_calls};
use tokio::sync::{mpsc, watch};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_turn_prompts_once_and_releases_mutex_during_approval() {
    let (base, _reqs) = serve_bodies(vec![
        sse_tool_calls(&[("c1", "mkdir one"), ("c2", "touch two")]),
        sse_text("done"),
    ]);

    let dir = std::env::temp_dir().join(format!("freeloop-approval-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let client = LlmClient::new(base, "k".into(), "m".into());
    // require_approval = true → `mkdir`/`touch` need interactive approval.
    let agent = Arc::new(tokio::sync::Mutex::new(Agent::new(
        client,
        Arc::from(dir.as_path()),
        ShellPolicy::new(vec![], true),
    )));

    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<AgentEvent>();
    let responder = {
        let agent = Arc::clone(&agent);
        tokio::spawn(async move {
            match ui_rx.recv().await.expect("approval event") {
                AgentEvent::CommandApproval(req) => {
                    assert_eq!(req.commands, vec!["mkdir one", "touch two"]);
                    // THE regression check: the agent mutex must be free while
                    // the user is being asked, or the TUI can never respond.
                    assert!(
                        agent.try_lock().is_ok(),
                        "agent mutex held during approval wait — TUI deadlock"
                    );
                    let _ = req.reply.send(true);
                }
                _ => panic!("expected CommandApproval"),
            }
        })
    };

    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let reply = Agent::run_user_turn_shared(
        Arc::clone(&agent),
        "run the commands".into(),
        |_| {},
        cancel_rx,
        Some(&ui_tx),
        None,
    )
    .await
    .expect("turn completes");

    assert_eq!(reply, "done");
    responder.await.unwrap();
}

/// Esc at an approval prompt must stop the run, not just deny the batch:
/// the TUI now resolves the prompt with `false` AND trips the cancel token
/// (`input.rs` approval branch). This is the in-process shape of that key
/// flow — deny + interrupt must end the turn as interrupted, and the model
/// must never see the denial (no second request).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn esc_at_approval_stops_the_turn() {
    // Second body exists so the test FAILS if the turn continues after the
    // denial — a live request for it means Esc stopped nothing.
    let (base, reqs) = serve_bodies(vec![
        sse_tool_calls(&[("c1", "mkdir one")]),
        sse_text("kept going"),
    ]);

    let dir = std::env::temp_dir().join(format!(
        "freeloop-approval-esc-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let client = LlmClient::new(base, "k".into(), "m".into());
    let agent = Arc::new(tokio::sync::Mutex::new(Agent::new(
        client,
        Arc::from(dir.as_path()),
        ShellPolicy::new(vec![], true),
    )));

    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<AgentEvent>();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let responder = tokio::spawn(async move {
        match ui_rx.recv().await.expect("approval event") {
            AgentEvent::CommandApproval(req) => {
                // What handle_key now does for Esc: deny the batch…
                let _ = req.reply.send(false);
                // …and trip the interrupt token.
                let _ = cancel_tx.send(true);
            }
            _ => panic!("expected CommandApproval"),
        }
    });

    let result = Agent::run_user_turn_shared(
        Arc::clone(&agent),
        "run the commands".into(),
        |_| {},
        cancel_rx,
        Some(&ui_tx),
        None,
    )
    .await;

    let err = result.expect_err("deny + interrupt must end the turn");
    assert!(
        freeloop::provider::is_interrupted(&err),
        "expected interrupted, got: {err:#}"
    );
    responder.await.unwrap();
    assert_eq!(
        reqs.lock().unwrap().len(),
        1,
        "the model must not be re-asked after Esc at the approval"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
