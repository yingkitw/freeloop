//! Context-budget e2e: the *wire* payload (what the mock provider receives)
//! must stay bounded even as stored history grows — user turns are windowed
//! to the last 12, and stored compaction stubs fat tool data in later requests.

mod support;

use std::sync::Arc;

use freeloop::agent::Agent;
use freeloop::provider::LlmClient;
use freeloop::tools::ShellPolicy;
use support::{serve_bodies, serve_raw, sse_calls, sse_text};

fn temp_workdir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("freeloop-ctx-test-{name}-{}", std::process::id()));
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

/// The wire never sends the full history: after 15 user turns the last request
/// still carries only the last 12 (MAX_RESENT_TURNS), while `api_history`
/// keeps everything for `/rewind` / session save.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wire_window_caps_user_turns_on_real_requests() {
    const TURNS: usize = 15;
    let (base, reqs) = serve_bodies((0..TURNS).map(|_| sse_text("ok")).collect());
    let agent = make_agent(base, &temp_workdir("window"));

    for _ in 0..TURNS {
        Agent::run_user_turn_headless(Arc::clone(&agent), "hi".into(), |_| {})
            .await
            .expect("turn completes");
    }

    let users = {
        let reqs = reqs.lock().unwrap();
        assert_eq!(reqs.len(), TURNS, "one request per text reply");
        let last: serde_json::Value = serde_json::from_str(reqs.last().unwrap()).unwrap();
        last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "user")
            .count()
    };
    assert_eq!(users, 12, "wire keeps last 12 user turns only");

    // Stored history keeps everything: system + 15 user + 15 assistant.
    assert_eq!(agent.lock().await.api_context_len(), 1 + TURNS * 2);
}

/// Stored compaction (`auto_compact_context`) is visible on the wire: after a
/// step whose tool-call arguments hold ~160KB of file bodies, the next request
/// sends `"arguments":"{}"` stubs and `[compacted tool result]` placeholders.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_compact_stubs_fat_tool_data_on_wire() {
    let calls: Vec<(String, String, String)> = (0..8)
        .map(|i| {
            (
                format!("w{i}"),
                "write_file".into(),
                serde_json::json!({
                    "path": format!("f{i}.txt"),
                    "content": "x".repeat(20_000),
                })
                .to_string(),
            )
        })
        .collect();
    let refs: Vec<(&str, &str, &str)> = calls
        .iter()
        .map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str()))
        .collect();
    let (base, reqs) = serve_bodies(vec![sse_calls(&refs), sse_text("done")]);
    let agent = make_agent(base, &temp_workdir("compact"));

    Agent::run_user_turn_headless(Arc::clone(&agent), "write the files".into(), |_| {})
        .await
        .expect("turn completes");

    let reqs = reqs.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let second = &reqs[1];
    // 8 call args > 512B each → stubbed to valid-JSON `{}`.
    assert!(
        second.contains("\"arguments\":\"{}\""),
        "call args should be stubbed in the second request"
    );
    // 8 tool results, keep-recent 6 → oldest 2 bodies stubbed.
    assert!(
        second.contains("[compacted tool result"),
        "old tool bodies should be stubbed in the second request"
    );
    // The second request is far smaller than the ~160KB of raw args it replaced.
    assert!(
        second.len() < 100_000,
        "second request should be compacted, got {} bytes",
        second.len()
    );
}

/// Stage-1 rolling digest: when stored compaction permanently drops whole
/// turns, each dropped task folds into a digest fact, the digest rides the
/// wire system prompt (never stored history), and `[context].auto_summary`
/// replaces the mechanical facts with a structured stage-2 summary generated
/// before the next request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_turns_fold_into_digest_and_stage2_summary_reaches_the_wire() {
    // Turn 1: fat user text (stubbing can't shrink it) → stored est > 64k.
    // Turn 2's compaction drops turn 1 → digest fact → (auto_summary) summary
    // call → rebuilt turn-2 request carries the structured summary.
    let fat = "x".repeat(280_000);
    let (base, reqs) = serve_bodies(vec![
        sse_text("ok"),
        sse_text("## Goal\nfinish task 1"),
        sse_text("done"),
    ]);
    let agent = make_agent(base, &temp_workdir("digest"));
    agent.lock().await.set_auto_summary(true);

    Agent::run_user_turn_headless(Arc::clone(&agent), format!("task 1: {fat}"), |_| {})
        .await
        .expect("turn 1");
    Agent::run_user_turn_headless(Arc::clone(&agent), "task 2".into(), |_| {})
        .await
        .expect("turn 2");

    let (second, third) = {
        let bodies = reqs.lock().unwrap();
        assert_eq!(bodies.len(), 3, "turn1 + summary + turn2 requests");
        (bodies[1].clone(), bodies[2].clone())
    }; // guard dropped before the awaited lock below

    // Request 2 is the stage-2 summary call: the mechanical digest fact is
    // its input, no tools attached.
    let summary: serde_json::Value = serde_json::from_str(&second).unwrap();
    assert!(summary["tools"].is_null(), "summary call carries no tools");
    let summary_user = summary["messages"][1]["content"].as_str().unwrap();
    assert!(summary_user.contains("Current digest"), "{summary_user}");
    assert!(
        summary_user.contains("- asked: \"task 1:"),
        "{summary_user}"
    );

    // Request 3 (turn 2) rides the structured summary, not the mechanical facts.
    let turn2: serde_json::Value = serde_json::from_str(&third).unwrap();
    let sys = turn2["messages"][0]["content"].as_str().unwrap();
    assert!(sys.contains("earlier conversation digest"), "{sys}");
    assert!(sys.contains("## Goal"), "{sys}");
    // Stored history never contains the digest.
    let agent = agent.lock().await;
    let stored_sys = agent.export_api_history()[0].text_content().unwrap();
    assert!(
        !stored_sys.contains("earlier conversation digest"),
        "digest leaked into stored prompt"
    );
    assert_eq!(
        agent.digest_facts(),
        &["## Goal\nfinish task 1".to_string()],
        "summary replaced the mechanical facts"
    );
}

/// Tier B — a provider context-overflow error (HTTP 400 with a window
/// message, surfaced identically by the stream and non-stream paths) triggers
/// exactly one compact-and-retry; the retry completes the turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_overflow_compacts_and_retries_once() {
    fn http_resp(status: &str, extra_headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n{extra_headers}\r\n{body}",
            body.len()
        )
    }
    let err = serde_json::json!({
        "error": {"message": "This model's maximum context length is 200000 tokens"}
    })
    .to_string();
    let (base, reqs) = serve_raw(vec![
        // 1) streamed request rejected — the in-`send` non-stream fallback
        //    consumes response 2,
        http_resp(
            "400 Bad Request",
            "content-type: application/json\r\n",
            &err,
        ),
        // 2) plain chat retry gets the same overflow answer,
        http_resp(
            "400 Bad Request",
            "content-type: application/json\r\n",
            &err,
        ),
        // 3) after recovery the retry succeeds.
        http_resp(
            "200 OK",
            "content-type: text/event-stream\r\n",
            &sse_text("recovered"),
        ),
    ]);
    let agent = make_agent(base, &temp_workdir("overflow"));

    let out = Agent::run_user_turn_headless(Arc::clone(&agent), "hi".into(), |_| {})
        .await
        .expect("recovery rescues the turn");
    assert_eq!(out, "recovered");
    assert_eq!(
        reqs.lock().unwrap().len(),
        3,
        "stream + fallback + one retry"
    );

    let notes: Vec<String> = agent
        .lock()
        .await
        .ui_messages()
        .iter()
        .map(|m| m.content.clone())
        .collect();
    assert!(
        notes
            .iter()
            .any(|s| s.contains("context overflow — compacting history and retrying once")),
        "{notes:?}"
    );
    // Nothing was dropped (tiny history) — no summary job is queued/spent.
    assert!(!notes.iter().any(|s| s.contains("rolling summary")));
}

/// Tier C — `/compact <focus>` queues a focused stage-2 summary; bare
/// `/compact` keeps the mechanical stub-only behavior.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_summary_off_by_default_mechanical_digest_still_records_drops() {
    let fat = "y".repeat(280_000);
    let (base, reqs) = serve_bodies(vec![sse_text("ok"), sse_text("done")]);
    let agent = make_agent(base, &temp_workdir("digest-off"));

    Agent::run_user_turn_headless(Arc::clone(&agent), format!("task 1: {fat}"), |_| {})
        .await
        .expect("turn 1");
    Agent::run_user_turn_headless(Arc::clone(&agent), "task 2".into(), |_| {})
        .await
        .expect("turn 2");

    // Exactly two model requests — no summary call spent by default.
    assert_eq!(reqs.lock().unwrap().len(), 2);
    let agent = agent.lock().await;
    assert!(
        agent
            .digest_facts()
            .iter()
            .any(|f| f.contains("- asked: \"task 1:")),
        "mechanical digest still records the dropped task: {:?}",
        agent.digest_facts()
    );
    let turn2: serde_json::Value =
        serde_json::from_str(reqs.lock().unwrap().last().unwrap()).unwrap();
    let sys = turn2["messages"][0]["content"].as_str().unwrap();
    assert!(sys.contains("earlier conversation digest"), "{sys}");
}
