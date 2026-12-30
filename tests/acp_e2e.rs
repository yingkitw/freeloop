//! End-to-end ACP validation: spawn `freeloop acp` and speak real NDJSON
//! JSON-RPC over stdio against the shared mock provider — initialize,
//! session/new, session/prompt (streamed chunks + stop reason), and
//! session/cancel mid-turn. Feature-gated: `cargo test --features acp`.
#![cfg(feature = "acp")]

mod support;

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use support::{serve_bodies, serve_bodies_then_hang, sse_calls, sse_text};

const T: Duration = Duration::from_secs(20);

fn tmp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("freeloop-acp-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Spawned `freeloop acp` child + its stdout as an mpsc line channel.
struct Acp {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<serde_json::Value>,
}

impl Acp {
    fn spawn(home: &PathBuf, base: &str, extra: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_freeloop"))
            .args([
                "--provider",
                "kimi",
                "--kimi-api-key",
                "k",
                "--base-url",
                base,
                "--model",
                "kimi-k2-0905-preview",
                "--workdir",
                home.to_str().unwrap(),
                "acp",
            ])
            .args(extra)
            .env("HOME", home)
            .env_remove("ZAI_API_KEY")
            .env_remove("GLM_API_KEY")
            .env_remove("MOONSHOT_API_KEY")
            .env_remove("MINIMAX_API_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr({
                let f = std::fs::File::create(home.join("acp-stderr.log")).unwrap();
                Stdio::from(f)
            })
            .spawn()
            .expect("spawn freeloop acp");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str(&line) {
                    let _ = tx.send(v);
                }
            }
        });
        Acp {
            child,
            stdin,
            lines: rx,
        }
    }

    fn send(&mut self, v: serde_json::Value) {
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// Next frame satisfying `pred`, or panic on timeout.
    fn wait(&self, pred: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
        let deadline = std::time::Instant::now() + T;
        loop {
            let v = self
                .lines
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .expect("acp frame timeout");
            if pred(&v) {
                return v;
            }
        }
    }

    /// Drain frames until `pred` or timeout; returns all frames seen.
    fn drain_until(&self, pred: impl Fn(&serde_json::Value) -> bool) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        let deadline = std::time::Instant::now() + T;
        loop {
            match self
                .lines
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            {
                Ok(v) => {
                    let hit = pred(&v);
                    out.push(v);
                    if hit {
                        return out;
                    }
                }
                Err(_) => return out,
            }
        }
    }
}

#[test]
fn acp_v1_full_session_lifecycle() {
    let home = tmp("v1");
    // Request 1 streams a reply; request 2 hangs until the client cancels.
    let (base, _reqs) = serve_bodies_then_hang(vec![sse_text("acp hello")]);
    let mut acp = Acp::spawn(&home, &base, &[]);

    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":0,"method":"initialize",
        "params":{"protocolVersion":1,"clientCapabilities":{}}}),
    );
    let init = acp.wait(|m| m["id"] == 0);
    assert_eq!(init["result"]["protocolVersion"], 1, "init: {init}");
    assert_eq!(init["result"]["agentInfo"]["name"], "freeloop");
    assert_eq!(
        init["result"]["agentCapabilities"]["loadSession"], true,
        "load: {init}"
    );

    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"session/new",
        "params":{"cwd":home,"mcpServers":[]}}),
    );
    let new = acp.wait(|m| m["id"] == 1);
    let sid = new["result"]["sessionId"].as_str().unwrap().to_string();
    assert!(!sid.is_empty(), "new: {new}");
    // Session modes are advertised: build (current) + plan (read-only).
    let modes = &new["result"]["modes"];
    assert_eq!(modes["currentModeId"], "build", "modes: {modes}");
    assert!(
        modes["availableModes"]
            .as_array()
            .is_some_and(|ms| ms.iter().any(|m| m["id"] == "plan")),
        "modes: {modes}"
    );
    let commands =
        acp.wait(|m| m["params"]["update"]["sessionUpdate"] == "available_commands_update");
    let cmds = commands["params"]["update"]["availableCommands"]
        .as_array()
        .expect("available commands array");
    assert_eq!(
        cmds.len(),
        16,
        "carried built-ins + no project files: {cmds:?}"
    );
    assert!(
        cmds.iter().any(|c| c["name"] == "memory"),
        "available commands: {commands}"
    );
    assert!(
        cmds.iter().any(|c| c["name"] == "review"),
        "available commands: {commands}"
    );
    let initial_usage = acp.wait(|m| m["params"]["update"]["sessionUpdate"] == "usage_update");
    assert_eq!(initial_usage["params"]["update"]["size"], 262_144);
    assert!(initial_usage["params"]["update"]["used"].as_u64().unwrap() > 0);

    // Prompt: streamed agent_message_chunk updates + end_turn response.
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"hi"}]}}),
    );
    let frames = acp.drain_until(|m| m["id"] == 2);
    let streamed: String = frames
        .iter()
        .filter(|m| m["method"] == "session/update")
        .filter_map(|m| m["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert!(streamed.contains("acp hello"), "streamed: {streamed}");
    let resp = frames.last().unwrap();
    assert_eq!(resp["result"]["stopReason"], "end_turn", "resp: {resp}");
    let usage = frames
        .iter()
        .find(|m| m["params"]["update"]["sessionUpdate"] == "usage_update")
        .expect("usage_update frame");
    assert_eq!(usage["params"]["update"]["size"], 262_144, "usage: {usage}");
    assert!(usage["params"]["update"]["used"].as_u64().unwrap() > 0);

    // Cancel: the hanging second request must end with stopReason=cancelled.
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"hang"}]}}),
    );
    std::thread::sleep(Duration::from_millis(800)); // let the turn arm
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","method":"session/cancel",
        "params":{"sessionId":sid}}),
    );
    let resp = acp.wait(|m| m["id"] == 3);
    assert_eq!(resp["result"]["stopReason"], "cancelled", "resp: {resp}");

    // `/memory` is a carried built-in: it is handled agent-side with no
    // provider turn, persists in the isolated workdir store, and replies as
    // ordinary streamed agent text.
    acp.send(serde_json::json!({"jsonrpc":"2.0","id":34,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"/memory add acp memory integration"}]}}));
    let frames = acp.drain_until(|m| m["id"] == 34);
    let streamed: String = frames
        .iter()
        .filter(|m| m["method"] == "session/update")
        .filter_map(|m| m["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert!(
        streamed.contains("memory added (project)"),
        "streamed: {streamed}"
    );
    assert_eq!(frames.last().unwrap()["result"]["stopReason"], "end_turn");
    assert!(home.join(".freeloop/memory.json").is_file());

    // Context-changing built-ins emit a fresh usage update even though no
    // model turn runs — otherwise clients keep showing pre-clear pressure.
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":35,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"/clear"}]}}),
    );
    let frames = acp.drain_until(|m| m["id"] == 35);
    assert!(
        frames
            .iter()
            .any(|m| m["params"]["update"]["sessionUpdate"] == "usage_update"),
        "/clear frames: {frames:?}"
    );

    // session/set_mode flips the read-only flag; the client learns it via
    // a current_mode_update notification, not the response body.
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"session/set_mode",
        "params":{"sessionId":sid,"modeId":"plan"}}),
    );
    let frames = acp.drain_until(|m| m["id"] == 4);
    assert!(
        frames.iter().any(
            |m| m["params"]["update"]["sessionUpdate"] == "current_mode_update"
                && m["params"]["update"]["currentModeId"] == "plan"
        ),
        "frames: {frames:?}"
    );
    assert!(
        frames
            .iter()
            .any(|m| m["params"]["update"]["sessionUpdate"] == "usage_update"),
        "set_mode usage frames: {frames:?}"
    );
    assert!(
        frames.last().unwrap()["result"].is_object(),
        "set_mode: {frames:?}"
    );

    // An unadvertised mode is an error, not a silent accept.
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"session/set_mode",
        "params":{"sessionId":sid,"modeId":"bogus"}}),
    );
    let resp = acp.wait(|m| m["id"] == 5);
    assert!(resp["error"].is_object(), "bogus mode: {resp}");

    let _ = acp.child.kill();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn acp_v1_ask_user_round_trips_through_form_elicitation() {
    let home = tmp("v1-elicitation");
    let ask_args = serde_json::json!({"question":"Which file should I edit?"}).to_string();
    let (base, _reqs) = serve_bodies(vec![
        sse_calls(&[("call-1", "ask_user", &ask_args)]),
        sse_text("I will edit src/main.rs"),
    ]);
    let mut acp = Acp::spawn(&home, &base, &[]);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":0,"method":"initialize",
        "params":{"protocolVersion":1,"clientCapabilities":{"elicitation":{"form":{}}}}
    }));
    acp.wait(|m| m["id"] == 0);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"session/new",
        "params":{"cwd":home,"mcpServers":[]}
    }));
    let new = acp.wait(|m| m["id"] == 1);
    let sid = new["result"]["sessionId"].as_str().unwrap();
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":2,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"Ask me first"}]}
    }));
    let question = acp.wait(|m| m["method"] == "elicitation/create");
    assert_eq!(question["params"]["mode"], "form");
    assert_eq!(question["params"]["message"], "Which file should I edit?");
    assert_eq!(
        question["params"]["requestedSchema"]["properties"]["answer"]["type"],
        "string"
    );
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":question["id"],
        "result":{"action":"accept","content":{"answer":"src/main.rs"}}
    }));
    let frames = acp.drain_until(|m| m["id"] == 2);
    assert!(
        frames
            .iter()
            .any(|m| m["params"]["update"]["title"] == "tool result: src/main.rs"),
        "tool result should contain the user's answer: {frames:?}"
    );
    assert_eq!(frames.last().unwrap()["result"]["stopReason"], "end_turn");
    let _ = acp.child.kill();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn acp_v1_ask_user_without_negotiated_form_fails_closed() {
    let home = tmp("v1-elicitation-unsupported");
    let ask_args = serde_json::json!({"question":"Which file?"}).to_string();
    let (base, _reqs) = serve_bodies(vec![
        sse_calls(&[("call-1", "ask_user", &ask_args)]),
        sse_text("I cannot ask interactively here"),
    ]);
    let mut acp = Acp::spawn(&home, &base, &[]);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":0,"method":"initialize",
        "params":{"protocolVersion":1,"clientCapabilities":{}}
    }));
    acp.wait(|m| m["id"] == 0);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"session/new",
        "params":{"cwd":home,"mcpServers":[]}
    }));
    let new = acp.wait(|m| m["id"] == 1);
    let sid = new["result"]["sessionId"].as_str().unwrap();
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":2,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"Ask me first"}]}
    }));
    let frames = acp.drain_until(|m| m["id"] == 2);
    assert!(!frames.iter().any(|m| m["method"] == "elicitation/create"));
    assert!(frames.iter().any(|m| {
        m["params"]["update"]["title"]
            .as_str()
            .is_some_and(|title| title.contains("ask_user is unavailable in this run"))
    }));
    assert_eq!(frames.last().unwrap()["result"]["stopReason"], "end_turn");
    let _ = acp.child.kill();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn acp_v1_cancel_interrupts_pending_ask_user_elicitation() {
    let home = tmp("v1-elicitation-cancel");
    let ask_args = serde_json::json!({"question":"Which file?"}).to_string();
    let (base, _reqs) =
        serve_bodies_then_hang(vec![sse_calls(&[("call-1", "ask_user", &ask_args)])]);
    let mut acp = Acp::spawn(&home, &base, &[]);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":0,"method":"initialize",
        "params":{"protocolVersion":1,"clientCapabilities":{"elicitation":{"form":{}}}}
    }));
    acp.wait(|m| m["id"] == 0);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"session/new",
        "params":{"cwd":home,"mcpServers":[]}
    }));
    let new = acp.wait(|m| m["id"] == 1);
    let sid = new["result"]["sessionId"].as_str().unwrap();
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":2,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"Ask me first"}]}
    }));
    acp.wait(|m| m["method"] == "elicitation/create");
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":sid}
    }));
    let response = acp.wait(|m| m["id"] == 2);
    assert_eq!(response["result"]["stopReason"], "cancelled");
    let _ = acp.child.kill();
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(feature = "acp-v2")]
#[test]
fn acp_v2_ask_user_round_trips_through_form_elicitation() {
    let home = tmp("v2-elicitation");
    let ask_args = serde_json::json!({"question":"Which file should I edit?"}).to_string();
    let (base, _reqs) = serve_bodies(vec![
        sse_calls(&[("call-1", "ask_user", &ask_args)]),
        sse_text("I will edit src/main.rs"),
    ]);
    let mut acp = Acp::spawn(&home, &base, &["--protocol", "v2"]);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":0,"method":"initialize",
        "params":{"protocolVersion":2,"info":{"name":"test","version":"0"},
            "capabilities":{"elicitation":{"form":{}}}}
    }));
    acp.wait(|m| m["id"] == 0);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":home,"mcpServers":[]}
    }));
    let new = acp.wait(|m| m["id"] == 1);
    let sid = new["result"]["sessionId"].as_str().unwrap();
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":2,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"Ask me first"}]}
    }));
    acp.wait(|m| m["id"] == 2);
    let question = acp.wait(|m| m["method"] == "elicitation/create");
    assert_eq!(question["params"]["mode"], "form");
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":question["id"],
        "result":{"action":"accept","content":{"answer":"src/main.rs"}}
    }));
    // v2 state updates are internally tagged: `state` is a flat string and
    // the stop reason flattens to a sibling — no nested `type` objects.
    let frames = acp.drain_until(|m| {
        m["method"] == "session/update"
            && m["params"]["update"]["sessionUpdate"] == "state_update"
            && m["params"]["update"]["state"] == "idle"
    });
    assert!(
        frames
            .iter()
            .any(|m| m["params"]["update"]["title"] == "tool result: src/main.rs"),
        "tool result should contain the user's answer: {frames:?}"
    );
    let _ = acp.child.kill();
    let _ = std::fs::remove_dir_all(&home);
}

fn write_prompt_fixture() -> (Vec<String>, serde_json::Value) {
    let write_args = serde_json::json!({"path":"out.txt","content":"hello"}).to_string();
    (
        vec![
            sse_calls(&[("call-1", "write_file", &write_args)]),
            sse_text("wrote it"),
        ],
        serde_json::json!({"type":"text","text":"write out.txt"}),
    )
}

#[test]
fn acp_v1_write_file_requires_permission_and_allow_executes() {
    let home = tmp("v1-perm-allow");
    let (bodies, prompt) = write_prompt_fixture();
    let (base, _reqs) = serve_bodies(bodies);
    let mut acp = Acp::spawn(&home, &base, &[]);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":0,"method":"initialize",
        "params":{"protocolVersion":1,"clientCapabilities":{}}
    }));
    acp.wait(|m| m["id"] == 0);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"session/new",
        "params":{"cwd":home,"mcpServers":[]}
    }));
    let new = acp.wait(|m| m["id"] == 1);
    let sid = new["result"]["sessionId"].as_str().unwrap();
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":2,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[prompt]}
    }));
    // The write must NOT execute before the client answers: the permission
    // request arrives first, carrying the batch description and options.
    let perm = acp.wait(|m| m["method"] == "session/request_permission");
    let title = perm["params"]["toolCall"]["title"].as_str().unwrap_or("");
    assert!(title.contains("write_file out.txt"), "title: {title}");
    let kinds: Vec<&str> = perm["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"allow_once") && kinds.contains(&"reject_once"));
    // Informed consent travels the wire: the pre-execution diff rides as
    // native content blocks — new file means oldText absent, newText exact.
    let content = perm["params"]["toolCall"]["content"]
        .as_array()
        .unwrap_or_else(|| {
            panic!(
                "permission request carries no diff content: {}",
                perm["params"]
            )
        });
    let diff = content
        .iter()
        .find(|c| c["type"] == "diff")
        .expect("a diff block");
    assert_eq!(diff["path"], "out.txt");
    assert_eq!(diff["newText"], "hello");
    assert!(
        diff.get("oldText").is_none_or(|o| o.is_null()),
        "creation has no oldText"
    );
    assert!(
        !home.join("out.txt").exists(),
        "write executed before approval"
    );
    let allow_id = perm["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["kind"] == "allow_once")
        .unwrap()["optionId"]
        .clone();
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":perm["id"],
        "result":{"outcome":{"outcome":"selected","optionId":allow_id}}
    }));
    let frames = acp.drain_until(|m| m["id"] == 2);
    assert_eq!(frames.last().unwrap()["result"]["stopReason"], "end_turn");
    assert_eq!(
        std::fs::read_to_string(home.join("out.txt")).unwrap(),
        "hello",
        "approved write lands on disk"
    );
    let _ = acp.child.kill();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn acp_v1_write_always_allow_skips_later_prompts() {
    let home = tmp("v1-perm-always");
    // Two turns, each writing a different file. After `always` on the first,
    // the second must execute with no permission request at all.
    let w1 = serde_json::json!({"path":"one.txt","content":"1"}).to_string();
    let w2 = serde_json::json!({"path":"two.txt","content":"2"}).to_string();
    let (base, _reqs) = serve_bodies(vec![
        sse_calls(&[("call-1", "write_file", &w1)]),
        sse_text("first done"),
        sse_calls(&[("call-2", "write_file", &w2)]),
        sse_text("second done"),
    ]);
    let mut acp = Acp::spawn(&home, &base, &[]);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":0,"method":"initialize",
        "params":{"protocolVersion":1,"clientCapabilities":{}}
    }));
    acp.wait(|m| m["id"] == 0);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"session/new",
        "params":{"cwd":home,"mcpServers":[]}
    }));
    let new = acp.wait(|m| m["id"] == 1);
    let sid = new["result"]["sessionId"].as_str().unwrap().to_string();
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":2,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"write one"}]}
    }));
    let perm = acp.wait(|m| m["method"] == "session/request_permission");
    // The wire now offers always-allow alongside once/reject.
    let kinds: Vec<&str> = perm["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"allow_always"), "options: {kinds:?}");
    let always_id = perm["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["kind"] == "allow_always")
        .unwrap()["optionId"]
        .clone();
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":perm["id"],
        "result":{"outcome":{"outcome":"selected","optionId":always_id}}
    }));
    acp.wait(|m| m["id"] == 2);
    assert!(home.join("one.txt").exists());

    // Second turn: collect every frame until the prompt response. No
    // session/request_permission may appear, and the write must land.
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":3,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"write two"}]}
    }));
    let frames = acp.drain_until(|m| m["id"] == 3);
    assert!(
        !frames
            .iter()
            .any(|m| m["method"] == "session/request_permission"),
        "always-allow must suppress later prompts: {frames:?}"
    );
    assert_eq!(std::fs::read_to_string(home.join("two.txt")).unwrap(), "2");
    let _ = acp.child.kill();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn acp_v1_write_file_reject_denies_the_write() {
    let home = tmp("v1-perm-reject");
    let (bodies, prompt) = write_prompt_fixture();
    let (base, _reqs) = serve_bodies(bodies);
    let mut acp = Acp::spawn(&home, &base, &[]);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":0,"method":"initialize",
        "params":{"protocolVersion":1,"clientCapabilities":{}}
    }));
    acp.wait(|m| m["id"] == 0);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"session/new",
        "params":{"cwd":home,"mcpServers":[]}
    }));
    let new = acp.wait(|m| m["id"] == 1);
    let sid = new["result"]["sessionId"].as_str().unwrap();
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":2,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[prompt]}
    }));
    let perm = acp.wait(|m| m["method"] == "session/request_permission");
    let reject_id = perm["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["kind"] == "reject_once")
        .unwrap()["optionId"]
        .clone();
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":perm["id"],
        "result":{"outcome":{"outcome":"selected","optionId":reject_id}}
    }));
    let frames = acp.drain_until(|m| m["id"] == 2);
    assert!(
        frames.iter().any(|m| m["params"]["update"]["title"]
            .as_str()
            .unwrap_or("")
            .contains("user denied file write")),
        "denial should reach the model as the tool result: {frames:?}"
    );
    assert!(
        !home.join("out.txt").exists(),
        "rejected write must not land"
    );
    let _ = acp.child.kill();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn acp_v2_write_file_requires_permission() {
    let home = tmp("v2-perm-allow");
    let (bodies, prompt) = write_prompt_fixture();
    let (base, _reqs) = serve_bodies(bodies);
    let mut acp = Acp::spawn(&home, &base, &["--protocol", "v2"]);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":0,"method":"initialize",
        "params":{"protocolVersion":2,"info":{"name":"test","version":"0"},
            "capabilities":{}}
    }));
    acp.wait(|m| m["id"] == 0);
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":home,"mcpServers":[]}
    }));
    let new = acp.wait(|m| m["id"] == 1);
    let sid = new["result"]["sessionId"].as_str().unwrap();
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":2,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[prompt]}
    }));
    let perm = acp.wait(|m| m["method"] == "session/request_permission");
    // v2 carries the prompt as a plain title with three verdict options.
    let title = perm["params"]["title"].as_str().unwrap_or("");
    assert!(title.contains("write_file out.txt"), "title: {title}");
    let kinds: Vec<&str> = perm["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["kind"].as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"allow_once")
            && kinds.contains(&"allow_always")
            && kinds.contains(&"reject_once")
    );
    // v2's rich channel is the markdown description: unified diff in a
    // fenced block, new file content visible before approval.
    let desc = perm["params"]["description"].as_str().unwrap_or_else(|| {
        panic!(
            "v2 permission carries no diff description: {}",
            perm["params"]
        )
    });
    assert!(desc.contains("```diff"), "description: {desc}");
    assert!(desc.contains("+hello"), "description: {desc}");
    assert!(
        !home.join("out.txt").exists(),
        "write executed before approval"
    );
    let allow_id = perm["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["kind"] == "allow_once")
        .unwrap()["optionId"]
        .clone();
    acp.send(serde_json::json!({
        "jsonrpc":"2.0","id":perm["id"],
        "result":{"outcome":{"outcome":"selected","optionId":allow_id}}
    }));
    // Flat v2 state shape: `state` is a string tag, not a nested object.
    acp.wait(|m| {
        m["method"] == "session/update"
            && m["params"]["update"]["sessionUpdate"] == "state_update"
            && m["params"]["update"]["state"] == "idle"
    });
    assert_eq!(
        std::fs::read_to_string(home.join("out.txt")).unwrap(),
        "hello",
        "approved write lands on disk"
    );
    let _ = acp.child.kill();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn acp_v1_session_load_replays_and_restores_context() {
    let home = tmp("v1-load");
    // Two turns: "acp hello" then, post-load, "reloaded".
    let (base, recorded) = support::serve_bodies(vec![sse_text("acp hello"), sse_text("reloaded")]);
    let mut acp = Acp::spawn(&home, &base, &[]);

    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":0,"method":"initialize",
        "params":{"protocolVersion":1,"clientCapabilities":{}}}),
    );
    acp.wait(|m| m["id"] == 0);
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"session/new",
        "params":{"cwd":home,"mcpServers":[]}}),
    );
    let new = acp.wait(|m| m["id"] == 1);
    let sid = new["result"]["sessionId"].as_str().unwrap().to_string();

    // One completed turn → session is persisted under the workdir key.
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"hi"}]}}),
    );
    acp.wait(|m| m["id"] == 2);

    // session/load: replayed transcript chunks arrive before the response,
    // and the client-supplied session id is honored.
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"session/load",
        "params":{"cwd":home,"sessionId":"load-1","mcpServers":[]}}),
    );
    let frames = acp.drain_until(|m| m["id"] == 3);
    let kinds: Vec<String> = frames
        .iter()
        .filter(|m| m["method"] == "session/update")
        .filter_map(|m| {
            m["params"]["update"]["sessionUpdate"]
                .as_str()
                .map(str::to_string)
        })
        .collect();
    assert!(
        kinds.iter().any(|k| k == "user_message_chunk"),
        "replay should include the user turn: {kinds:?}"
    );
    assert!(
        kinds.iter().any(|k| k == "agent_message_chunk"),
        "replay should include the agent reply: {kinds:?}"
    );
    assert!(
        kinds.iter().any(|k| k == "usage_update"),
        "load should report restored context usage: {kinds:?}"
    );
    let load = frames.last().unwrap();
    assert!(load["result"].is_object(), "load: {load}");
    assert_eq!(
        load["result"]["modes"]["currentModeId"], "build",
        "load carries mode state: {load}"
    );

    // The loaded session answers under its new id — and the provider
    // request proves the restored api_history reached the wire.
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"session/prompt",
        "params":{"sessionId":"load-1","prompt":[{"type":"text","text":"again"}]}}),
    );
    let frames = acp.drain_until(|m| m["id"] == 4);
    let streamed: String = frames
        .iter()
        .filter_map(|m| m["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert!(streamed.contains("reloaded"), "streamed: {streamed}");
    assert_eq!(frames.last().unwrap()["result"]["stopReason"], "end_turn");
    let body = &recorded.lock().unwrap()[1];
    assert!(
        body.contains("acp hello") && body.contains("again"),
        "loaded context + new prompt on the wire: {body}"
    );

    let _ = acp.child.kill();
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(feature = "acp-v2")]
#[test]
fn acp_v2_full_session_lifecycle() {
    let home = tmp("v2");
    let (base, _reqs) = serve_bodies_then_hang(vec![sse_text("acp v2 hello")]);
    let mut acp = Acp::spawn(&home, &base, &["--protocol", "v2"]);

    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":0,"method":"initialize",
        "params":{"protocolVersion":2,"info":{"name":"t","version":"0"},"capabilities":{}}}),
    );
    let init = acp.wait(|m| m["id"] == 0);
    assert_eq!(init["result"]["protocolVersion"], 2, "init: {init}");

    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"session/new",
        "params":{"cwd":home,"mcpServers":[]}}),
    );
    let new = acp.wait(|m| m["id"] == 1);
    let sid = new["result"]["sessionId"].as_str().unwrap().to_string();
    let initial_usage = acp.wait(|m| m["params"]["update"]["sessionUpdate"] == "usage_update");
    assert_eq!(initial_usage["params"]["update"]["size"], 262_144);

    // v2 prompt returns messageId immediately; the turn result streams as
    // state_update idle notifications carrying stopReason.
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"hi"}]}}),
    );
    let ack = acp.wait(|m| m["id"] == 2);
    assert!(ack["result"]["messageId"].is_string(), "ack: {ack}");
    let frames = acp.drain_until(|m| {
        m["params"]["update"]["sessionUpdate"] == "state_update"
            && m["params"]["update"]["state"] == "idle"
    });
    let streamed: String = frames
        .iter()
        .filter(|m| m["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|m| m["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert!(streamed.contains("acp v2 hello"), "streamed: {streamed}");
    let idle = frames.last().unwrap();
    assert_eq!(idle["params"]["update"]["stopReason"], "end_turn");
    let usage = frames
        .iter()
        .find(|m| m["params"]["update"]["sessionUpdate"] == "usage_update")
        .expect("usage_update frame");
    assert_eq!(usage["params"]["update"]["size"], 262_144, "usage: {usage}");

    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"session/prompt",
        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"hang"}]}}),
    );
    let _ = acp.wait(|m| m["id"] == 3);
    acp.wait(|m| m["params"]["update"]["state"] == "running");
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","method":"session/cancel",
        "params":{"sessionId":sid}}),
    );
    let idle = acp.wait(|m| {
        m["params"]["update"]["sessionUpdate"] == "state_update"
            && m["params"]["update"]["state"] == "idle"
    });
    assert_eq!(
        idle["params"]["update"]["stopReason"], "cancelled",
        "idle: {idle}"
    );

    // session/resume: same workdir persistence as v1 `session/load`.
    acp.send(
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"session/resume",
        "params":{"sessionId":"resume-1","cwd":home,"replayFrom":{"type":"start"}}}),
    );
    let frames = acp.drain_until(|m| m["id"] == 4);
    assert!(
        frames
            .iter()
            .any(|m| { m["params"]["update"]["sessionUpdate"] == "agent_message_chunk" }),
        "replay should include agent text: {frames:?}"
    );
    assert!(
        frames
            .iter()
            .any(|m| m["params"]["update"]["sessionUpdate"] == "replay_complete"),
        "replay should end with replay_complete: {frames:?}"
    );
    assert!(
        frames.last().unwrap()["result"].is_object(),
        "resume: {:?}",
        frames.last()
    );

    let _ = acp.child.kill();
    let _ = std::fs::remove_dir_all(&home);
}
