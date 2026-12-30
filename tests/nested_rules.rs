//! End-to-end: nested `AGENTS.md` rules load on demand when a file tool
//! touches a subdirectory, and reach the provider inside the tool result
//! (asserted on the recorded request body — the wire, not the code path).

mod support;

use std::sync::Arc;

use freeloop::agent::Agent;
use freeloop::provider::LlmClient;
use freeloop::tools::ShellPolicy;
use support::{serve_bodies, sse_calls, sse_text};
use tokio::sync::watch;

fn workdir_fixture() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("freeloop-rules-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("packages/web/src")).unwrap();
    std::fs::write(dir.join("packages/web/AGENTS.md"), "web: run pnpm test").unwrap();
    std::fs::write(dir.join("packages/AGENTS.md"), "mono: pnpm workspaces").unwrap();
    std::fs::write(dir.join("packages/web/src/a.rs"), "fn a() {}").unwrap();
    dir
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nested_rules_reach_the_wire_inside_the_tool_result() {
    // First response: read a file inside the nested rules area. Second: done.
    let read_args = serde_json::json!({"path": "packages/web/src/a.rs"}).to_string();
    let (base, reqs) = serve_bodies(vec![
        sse_calls(&[("c1", "read_file", &read_args)]),
        sse_text("done"),
    ]);

    let dir = workdir_fixture();
    let agent = Arc::new(tokio::sync::Mutex::new(Agent::new(
        LlmClient::new(base, "k".into(), "m".into()),
        Arc::from(dir.as_path()),
        ShellPolicy::default(),
    )));

    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let reply = Agent::run_user_turn_shared(
        Arc::clone(&agent),
        "read the file".into(),
        |_| {},
        cancel_rx,
        None,
        None,
    )
    .await
    .expect("turn completes");
    assert_eq!(reply, "done");

    // Scoped: the std MutexGuard must drop before the `agent.lock().await`
    // below (clippy::await_holding_lock).
    {
        let reqs = reqs.lock().unwrap();
        assert_eq!(reqs.len(), 2, "model turn + post-tool turn");
        // Request 1 predates the file touch — no rules yet.
        assert!(!reqs[0].contains("[rules:"), "no rules before the touch");
        // Request 2 carries the tool result with both nested rule files,
        // nearest first. The recorded body is raw JSON, so newlines are `\n`.
        assert!(
            reqs[1].contains("[rules: packages/web/AGENTS.md]\\nweb: run pnpm test"),
            "nearest rules missing from the wire: {}",
            reqs[1]
        );
        assert!(
            reqs[1].contains("[rules: packages/AGENTS.md]\\nmono: pnpm workspaces"),
            "parent rules missing from the wire: {}",
            reqs[1]
        );
    }
    // The transcript copy stays the plain tool body — rules are API-only.
    for m in agent.lock().await.ui_messages() {
        assert!(
            !m.content.contains("[rules:"),
            "rules leaked into the UI copy: {}",
            m.content
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
