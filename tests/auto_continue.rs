//! Auto-continue e2e: a turn that exhausts the tool-step cap mid-task is not
//! an error — the turn is closed and re-entered with a continuation user turn
//! (bounded budget, `[shell]`-style `auto_continue` config knob), so long
//! multi-task sessions finish instead of dying with `[err] Stopped after N
//! tool steps`.

mod support;

use std::sync::Arc;

use freeloop::agent::Agent;
use freeloop::provider::LlmClient;
use freeloop::tools::ShellPolicy;
use support::{serve_bodies, serve_bodies_then_hang, sse_calls, sse_text};

/// `agent::helpers::MAX_TOOL_STEPS` — not visible to integration tests;
/// pinned by the `step_cap_*` tests below (they fail if the cap changes).
const STEPS: usize = 16;

fn temp_workdir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("freeloop-autocont-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_agent(base: String, workdir: &std::path::Path) -> Arc<tokio::sync::Mutex<Agent>> {
    let client = LlmClient::new(base, "k".into(), "m".into());
    Arc::new(tokio::sync::Mutex::new(Agent::new(
        client,
        Arc::from(workdir),
        ShellPolicy::default(),
    )))
}

/// One step's worth of tool calls (read_file — plan-safe, no approvals).
fn canned_steps(count: usize) -> Vec<String> {
    (0..count)
        .map(|i| {
            sse_calls(&[(
                &format!("c{i}"),
                "read_file",
                r#"{"path":"x"}"#,
            )])
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn step_cap_auto_continues_and_finishes() {
    // Run 1: 16 tool steps → cap. Run 2: 16 more → cap. Run 3: text reply.
    let mut bodies = canned_steps(STEPS);
    bodies.extend(canned_steps(STEPS));
    bodies.push(sse_text("done"));
    let (base, reqs) = serve_bodies(bodies);
    let agent = make_agent(base, &temp_workdir("auto"));

    let out = Agent::run_user_turn_headless(Arc::clone(&agent), "long task".into(), |_| {})
        .await
        .expect("auto-continue finishes the task");
    assert_eq!(out, "done");

    let notes: Vec<String> = agent
        .lock()
        .await
        .ui_messages()
        .iter()
        .map(|m| m.content.clone())
        .collect();
    assert!(
        notes.iter().any(|s| s.contains("auto-continue 1/3")),
        "transcript notes the continuation: {notes:?}"
    );
    assert!(
        !notes.iter().any(|s| s.contains("Stopped after")),
        "no error row when auto-continue rescued the turn"
    );

    // The continuation reached the model as a user message in the next run.
    let bodies = reqs.lock().unwrap();
    assert!(bodies.len() > STEPS * 2, "{}", bodies.len());
    assert!(
        bodies[STEPS].contains("auto-continue"),
        "request {} must carry the continuation turn",
        STEPS
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn step_cap_hard_stop_when_disabled() {
    let (base, _reqs) = serve_bodies_then_hang(canned_steps(STEPS));
    let agent = make_agent(base, &temp_workdir("hard"));
    agent.lock().await.set_auto_continue(false);

    let out = Agent::run_user_turn_headless(Arc::clone(&agent), "go".into(), |_| {})
        .await
        .expect("hard stop is an Ok turn with an error row");
    assert!(out.contains("Stopped after 16 tool steps"), "{out}");
    let notes: Vec<String> = agent
        .lock()
        .await
        .ui_messages()
        .iter()
        .map(|m| m.content.clone())
        .collect();
    assert!(
        notes.iter().any(|s| s.contains("Stopped after")),
        "{notes:?}"
    );
    assert!(
        !notes.iter().any(|s| s.contains("auto-continue")),
        "disabled: no continuation"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn continuation_budget_exhausts_to_the_hard_stop() {
    // Original run + 3 continuations, all tool steps → budget out → hard stop.
    let (base, _reqs) = serve_bodies_then_hang(canned_steps(STEPS * 4));
    let agent = make_agent(base, &temp_workdir("budget"));

    let out = Agent::run_user_turn_headless(Arc::clone(&agent), "runaway task".into(), |_| {})
        .await
        .expect("budget exhaustion surfaces the stop");
    assert!(out.contains("Stopped after 16 tool steps"), "{out}");
    let notes: Vec<String> = agent
        .lock()
        .await
        .ui_messages()
        .iter()
        .map(|m| m.content.clone())
        .collect();
    assert!(
        notes.iter().any(|s| s.contains("auto-continue 3/3")),
        "all three continuations ran: {notes:?}"
    );
}
/// Integration binaries link the crate without `cfg(test)` — without the
/// support-harness isolation, every turn e2e here appended its tool errors
/// to the developer's real `~/.config/freeloop/errors.log` (448 leaked
/// entries before the fix). This test proves the routing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_errors_route_to_the_test_root_not_the_real_log() {
    let real_log = freeloop::paths::freeloop_config_dir().join("errors.log");
    let before = std::fs::read(&real_log).ok();

    // One turn, one failing tool result — log_error("tool", …) fires.
    let (base, _reqs) = serve_bodies(vec![sse_calls(&[(
        "c0",
        "read_file",
        r#"{"path":"does-not-exist"}"#,
    )]), sse_text("done")]);
    let agent = make_agent(base, &temp_workdir("leak"));
    Agent::run_user_turn_headless(Arc::clone(&agent), "go".into(), |_| {})
        .await
        .expect("turn");

    let after = std::fs::read(&real_log).ok();
    assert_eq!(
        before.as_deref().unwrap_or(b"").len(),
        after.as_deref().unwrap_or(b"").len(),
        "the real errors.log must not grow during integration tests"
    );
    // …and the test root did receive the write.
    let test_log = std::fs::read_to_string(support::error_log_isolation().join("errors.log"))
        .unwrap_or_default();
    assert!(
        test_log.contains("read_file"),
        "the error log routed to the test root"
    );
}
