//! Minimal MCP stdio client — newline-delimited JSON-RPC 2.0 over a spawned
//! `sh -c <command>` child (`[mcp.<name>] command = "…"`). `initialize` +
//! `notifications/initialized` on first call, `tools/list` cached for
//! discovery, `tools/call` per invocation. Deliberately not a protocol
//! runtime: no transports beyond stdio, no progress/cancellation messages —
//! turn cancel kills via token select in the dispatch layer.

use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::tools::ToolOutcome;

/// Per-RPC deadline — a hung server must not hold a turn.
const RPC_TIMEOUT: Duration = Duration::from_secs(30);
/// Result text cap — same order as tool bodies elsewhere.
const RESULT_CAP: usize = 64 * 1024;
/// One response line must fit — a newlineless stream is otherwise unbounded
/// memory for the full RPC timeout (same class as the SSE line cap).
const LINE_MAX: usize = 4 * 1024 * 1024;

/// Per-server config from `[mcp.<name>]` in `config.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpSpec {
    pub command: String,
    /// When non-empty, only these tool names are exposed (after `tools/list`).
    pub enabled_tools: Vec<String>,
    /// Tool names omitted from discovery and `tools/call`.
    pub disabled_tools: Vec<String>,
}

/// Server specs from `[mcp.<name>]` config.
pub type McpSpecs = BTreeMap<String, McpSpec>;

const TOOL_DESC_MAX: usize = 96;
const LIST_TOOLS_MAX: usize = 12 * 1024;
const SCHEMA_MAX: usize = 4 * 1024;

/// Lazy MCP server registry. Lives behind `Arc<Mutex>` on `Agent` so the
/// agent lock is never held across a server RPC (approval-class deadlock).
pub struct McpManager {
    specs: McpSpecs,
    sandbox: crate::tools::sandbox::SandboxCfg,
    workdir: std::path::PathBuf,
    servers: HashMap<String, McpServer>,
}

struct McpServer {
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    child: Child,
    next_id: u64,
    tools: Vec<Value>,
}

impl McpManager {
    pub fn new(
        specs: McpSpecs,
        sandbox: crate::tools::sandbox::SandboxCfg,
        workdir: std::path::PathBuf,
    ) -> Self {
        Self {
            specs,
            sandbox,
            workdir,
            servers: HashMap::new(),
        }
    }

    /// `tools/list` formatted for the model: compact `name — description` lines
    /// (schemas omitted — use [`Self::tool_schema`] via `mcp_call` `schema: true`).
    pub async fn list_tools(&mut self, server: &str) -> Result<String> {
        let tools = match self.ensure(server).await {
            Ok(srv) => srv.tools.clone(),
            Err(e) => return Err(e),
        };
        Ok(format_tool_list(&tools))
    }

    /// One tool's `inputSchema` JSON (compact, capped) for on-demand discovery.
    pub async fn tool_schema(&mut self, server: &str, tool: &str) -> Result<String> {
        self.ensure(server).await?;
        let tools = self
            .servers
            .get(server)
            .map(|s| s.tools.as_slice())
            .unwrap_or(&[]);
        let Some(entry) = tools
            .iter()
            .find(|t| t.get("name").and_then(Value::as_str) == Some(tool))
        else {
            bail!("unknown MCP tool `{tool}` on `{server}`");
        };
        let schema = entry
            .get("inputSchema")
            .or_else(|| entry.get("input_schema"))
            .cloned()
            .unwrap_or(Value::Null);
        let mut text = serde_json::to_string(&schema).unwrap_or_else(|_| "null".into());
        text = crate::tools::truncate_bytes(&text, SCHEMA_MAX).to_string();
        Ok(format!("{tool} inputSchema: {text}"))
    }

    /// `tools/call` — joins text parts; `isError` results come back prefixed.
    /// A failed RPC drops the server — next call respawns (same rule as LSP).
    pub async fn call(&mut self, server: &str, tool: &str, arguments: Value) -> Result<String> {
        let result = {
            let srv = self.ensure(server).await?;
            srv.rpc("tools/call", json!({"name": tool, "arguments": arguments}))
                .await
        };
        let result = match result {
            Ok(r) => r,
            Err(e) => {
                self.servers.remove(server);
                return Err(e);
            }
        };
        let mut text = String::new();
        if let Some(content) = result.get("content").and_then(Value::as_array) {
            for part in content {
                if part.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(t) = part.get("text").and_then(Value::as_str)
                {
                    text.push_str(t);
                    text.push('\n');
                }
            }
        }
        if text.is_empty() {
            text = serde_json::to_string(&result).unwrap_or_default();
        }
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = crate::tools::truncate_bytes(text.trim_end(), RESULT_CAP).to_string();
        if is_error {
            Ok(format!("error: {text}"))
        } else {
            Ok(text)
        }
    }

    /// Spawn + handshake on first use; a dead server is dropped and respawned
    /// on the next call rather than cached as a permanent error.
    async fn ensure(&mut self, server: &str) -> Result<&mut McpServer> {
        if self.servers.contains_key(server) {
            return Ok(self.servers.get_mut(server).unwrap());
        }
        let spec = self
            .specs
            .get(server)
            .cloned()
            .with_context(|| format!("unknown MCP server `{server}`"))?;
        let srv = McpServer::spawn(&spec, &self.sandbox, &self.workdir).await?;
        Ok(self.servers.entry(server.to_string()).or_insert(srv))
    }
}

pub(crate) fn filter_tools(mut tools: Vec<Value>, spec: &McpSpec) -> Vec<Value> {
    if !spec.enabled_tools.is_empty() {
        let allow: std::collections::HashSet<_> =
            spec.enabled_tools.iter().map(String::as_str).collect();
        tools.retain(|t| {
            t.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| allow.contains(n))
        });
    }
    if !spec.disabled_tools.is_empty() {
        let deny: std::collections::HashSet<_> =
            spec.disabled_tools.iter().map(String::as_str).collect();
        tools.retain(|t| {
            t.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| !deny.contains(n))
        });
    }
    tools
}

pub(crate) fn format_tool_list(tools: &[Value]) -> String {
    if tools.is_empty() {
        return "no tools".into();
    }
    let mut lines = Vec::with_capacity(tools.len());
    let mut bytes = 0usize;
    for (i, t) in tools.iter().enumerate() {
        let name = t.get("name").and_then(Value::as_str).unwrap_or("?");
        let desc = t
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("");
        let desc = crate::tools::truncate_bytes(desc, TOOL_DESC_MAX);
        let line = format!("{name} — {desc}");
        let line_bytes = line.len() + 1;
        if bytes + line_bytes > LIST_TOOLS_MAX && !lines.is_empty() {
            let rest = tools.len() - i;
            let names: Vec<_> = tools[i..]
                .iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str))
                .take(12)
                .collect();
            lines.push(format!(
                "... and {rest} more tool(s); names include: {}. Use mcp_call with schema:true for inputSchema.",
                names.join(", ")
            ));
            return lines.join("\n");
        }
        bytes += line_bytes;
        lines.push(line);
    }
    lines
        .push("Use mcp_call with schema:true and tool set to fetch one tool's inputSchema.".into());
    lines.join("\n")
}

impl McpServer {
    async fn spawn(
        spec: &McpSpec,
        sandbox: &crate::tools::sandbox::SandboxCfg,
        workdir: &std::path::Path,
    ) -> Result<Self> {
        let command = &spec.command;
        let (prog, argv) = crate::tools::sandbox::wrap_spawn(
            sandbox,
            workdir,
            "sh",
            &["-c".into(), command.to_string()],
        )?;
        let mut child = Command::new(prog)
            .args(&argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .with_context(|| format!("spawn MCP `{command}`"))?;
        let stdin = child.stdin.take().context("mcp stdin")?;
        let stdout = child.stdout.take().context("mcp stdout")?;
        let mut srv = Self {
            stdin,
            reader: BufReader::new(stdout),
            child,
            next_id: 0,
            tools: Vec::new(),
        };
        // initialize handshake, then declare the server's tool set.
        srv.rpc(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "freeloop", "version": "0.1"},
            }),
        )
        .await
        .context("MCP initialize")?;
        srv.notify("notifications/initialized").await?;
        let listed = srv
            .rpc("tools/list", json!({}))
            .await
            .context("MCP tools/list")?;
        let raw = listed
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        srv.tools = filter_tools(raw, spec);
        Ok(srv)
    }

    async fn notify(&mut self, method: &str) -> Result<()> {
        let msg = json!({"jsonrpc": "2.0", "method": method});
        self.write(&msg).await
    }

    /// One request → its matching response. Server notifications are skipped;
    /// server→client *requests* get a method-not-found error so an eager
    /// server doesn't stall waiting on us.
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params,
        }))
        .await?;
        timeout(RPC_TIMEOUT, self.read_response(id))
            .await
            .context("MCP response timeout")?
    }

    async fn read_response(&mut self, want_id: u64) -> Result<Value> {
        let mut line = String::new();
        loop {
            line.clear();
            if (&mut self.reader)
                .take(LINE_MAX as u64 + 1)
                .read_line(&mut line)
                .await?
                == 0
            {
                bail!("MCP server closed stdout");
            }
            if line.len() > LINE_MAX {
                bail!("MCP response line over {LINE_MAX} B");
            }
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match msg.get("id").and_then(Value::as_u64) {
                Some(got) if got == want_id => {
                    if let Some(err) = msg.get("error") {
                        bail!("MCP error: {}", compact(err));
                    }
                    return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                }
                Some(their_id) if msg.get("method").is_some() => {
                    let err = json!({
                        "jsonrpc": "2.0", "id": their_id,
                        "error": {"code": -32601, "message": "method not found"},
                    });
                    let _ = self.write(&err).await;
                }
                _ => {}
            }
        }
    }

    async fn write(&mut self, msg: &Value) -> Result<()> {
        let bytes = serde_json::to_vec(msg)?;
        self.stdin.write_all(&bytes).await?;
        self.stdin.write_all(b"\n").await?;
        self.stdin.flush().await?;
        Ok(())
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        // process_group(0) at spawn — kill the whole group or grandchildren
        // (npx → node) survive every respawn cycle.
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            crate::tools::shell::kill_process_group(pid);
        }
        let _ = self.child.start_kill();
    }
}

fn compact(v: &Value) -> String {
    let s = serde_json::to_string(v).unwrap_or_default();
    crate::tools::truncate_bytes(&s, 300).to_string()
}

#[derive(serde::Deserialize)]
struct McpCallArgs {
    server: String,
    /// Omit to list the server's tools instead of calling one.
    tool: Option<String>,
    /// When true with `tool` set, return that tool's `inputSchema` instead of calling it.
    #[serde(default)]
    schema: bool,
    #[serde(default)]
    arguments: Value,
}

/// `mcp_call` dispatch — clones the manager `Arc` so the agent lock is free
/// while the server RPC is in flight. Cancel races the call.
pub async fn call_outcome(
    agent: &Arc<Mutex<crate::agent::Agent>>,
    args: &str,
    cancel: &tokio::sync::watch::Receiver<bool>,
) -> ToolOutcome {
    let mcp = agent.lock().await.mcp.clone();
    let Some(mcp) = mcp else {
        return ToolOutcome::ok(
            "error: no [mcp.<name>] servers configured (see config.example.toml)",
        );
    };
    let parsed: Result<McpCallArgs> = serde_json::from_str(args).context("parse mcp_call JSON");
    let fut = async {
        match parsed {
            Err(e) => format!("error: {e:#}"),
            Ok(a) => {
                let mut g = mcp.lock().await;
                let out = match (&a.tool, a.schema) {
                    (None, _) => g.list_tools(&a.server).await,
                    (Some(t), true) => g.tool_schema(&a.server, t).await,
                    (Some(t), false) => g.call(&a.server, t, a.arguments).await,
                };
                out.unwrap_or_else(|e| format!("error: {e:#}"))
            }
        }
    };
    let mut rx = cancel.clone();
    if *rx.borrow() {
        return ToolOutcome::ok(crate::provider::INTERRUPTED.to_string());
    }
    tokio::select! {
        out = fut => ToolOutcome::ok(out),
        r = rx.changed() => {
            let _ = r;
            ToolOutcome::ok(crate::provider::INTERRUPTED.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_tools_honors_allow_and_deny_lists() {
        let tools = vec![
            json!({"name": "a"}),
            json!({"name": "b"}),
            json!({"name": "c"}),
        ];
        let allow = filter_tools(
            tools.clone(),
            &McpSpec {
                enabled_tools: vec!["a".into(), "c".into()],
                ..Default::default()
            },
        );
        assert_eq!(allow.len(), 2);
        let deny = filter_tools(
            tools,
            &McpSpec {
                disabled_tools: vec!["b".into()],
                ..Default::default()
            },
        );
        assert_eq!(deny.len(), 2);
    }

    #[test]
    fn format_tool_list_caps_total_bytes() {
        let tools: Vec<Value> = (0..200)
            .map(|i| {
                json!({
                    "name": format!("tool_{i}"),
                    "description": "x".repeat(200),
                })
            })
            .collect();
        let out = format_tool_list(&tools);
        assert!(out.len() <= LIST_TOOLS_MAX + 512, "len {}", out.len());
        assert!(out.contains("more tool(s)"), "{out}");
    }

    /// Fake newline-JSON-RPC server: echoes each request id, serves
    /// initialize/tools/list/tools/call, ignores notifications.
    fn fake_server(dir: &std::path::Path) -> String {
        let script = dir.join("fake-mcp.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *notifications*) : ;;
    *initialize*) [ -n "$id" ] && printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"fake","version":"1"}}}\n' "$id" ;;
    *tools/list*) [ -n "$id" ] && printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"echoes back"}]}}\n' "$id" ;;
    *tools/call*) [ -n "$id" ] && printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"mcp-ok"}]}}\n' "$id" ;;
  esac
done
"#,
        )
        .unwrap();
        format!("sh {}", script.display())
    }

    #[tokio::test]
    async fn mcp_round_trips_over_stdio() {
        let dir = std::env::temp_dir().join(format!("freeloop-mcp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cmd = fake_server(&dir);
        let mut mgr = McpManager::new(
            BTreeMap::from([(
                "fake".to_string(),
                McpSpec {
                    command: cmd,
                    ..Default::default()
                },
            )]),
            crate::tools::sandbox::SandboxCfg::default(),
            dir.clone(),
        );
        let tools = mgr.list_tools("fake").await.unwrap();
        assert!(tools.contains("echo"), "{tools}");
        let out = mgr.call("fake", "echo", json!({})).await.unwrap();
        assert_eq!(out, "mcp-ok");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn unknown_server_errors() {
        let mut mgr = McpManager::new(
            BTreeMap::new(),
            crate::tools::sandbox::SandboxCfg::default(),
            std::path::PathBuf::new(),
        );
        let err = mgr.call("nope", "x", json!({})).await.unwrap_err();
        assert!(format!("{err:#}").contains("unknown MCP server"));
    }

    /// Server that answers init+list then exits — the next RPC fails and the
    /// dead entry must drop so the *following* call respawns.
    #[tokio::test]
    async fn dead_server_drops_and_respawns() {
        let dir = std::env::temp_dir().join(format!("freeloop-mcp-dead-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("short-lived.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
IFS= read -r l1
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"s","version":"1"}}}'
IFS= read -r l2
IFS= read -r l3
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo"}]}}'
exit 0
"#,
        )
        .unwrap();
        let mut mgr = McpManager::new(
            BTreeMap::from([(
                "s".to_string(),
                McpSpec {
                    command: format!("sh {}", script.display()),
                    ..Default::default()
                },
            )]),
            crate::tools::sandbox::SandboxCfg::default(),
            dir.clone(),
        );
        // tools/call hits a dead pipe → error + drop.
        assert!(mgr.call("s", "echo", json!({})).await.is_err());
        assert!(!mgr.servers.contains_key("s"), "dead server must drop");
        // Next call respawns and works again.
        let tools = mgr.list_tools("s").await.unwrap();
        assert!(tools.contains("echo"), "{tools}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A response line past `LINE_MAX` errors instead of growing `line`
    /// without bound — a newlineless stream would otherwise consume memory
    /// for the whole RPC timeout.
    #[tokio::test]
    async fn oversized_response_line_errors() {
        let dir = std::env::temp_dir().join(format!("freeloop-mcp-big-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("big-line.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
IFS= read -r l1
head -c 5000000 </dev/zero | tr '\0' 'a'
printf '\n'
"#,
        )
        .unwrap();
        let mut mgr = McpManager::new(
            BTreeMap::from([(
                "s".to_string(),
                McpSpec {
                    command: format!("sh {}", script.display()),
                    ..Default::default()
                },
            )]),
            crate::tools::sandbox::SandboxCfg::default(),
            dir.clone(),
        );
        let err = mgr.call("s", "echo", json!({})).await.unwrap_err();
        assert!(format!("{err:#}").contains("over"), "{err:#}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Dropping a server must kill its whole process group — a launcher like
    /// `npx` otherwise leaves its real server child orphaned on every
    /// respawn cycle.
    #[cfg(unix)]
    #[tokio::test]
    async fn drop_kills_process_group() {
        let dir = std::env::temp_dir().join(format!("freeloop-mcp-pgid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("grandchild.pid");
        let script = dir.join("spawner.sh");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
sleep 300 &
echo $! > {}
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *notifications*) : ;;
    *initialize*) [ -n "$id" ] && printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id" ;;
    *tools/list*) [ -n "$id" ] && printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[]}}}}\n' "$id" ;;
  esac
done
"#,
                pidfile.display()
            ),
        )
        .unwrap();
        let mut mgr = McpManager::new(
            BTreeMap::from([(
                "s".to_string(),
                McpSpec {
                    command: format!("sh {}", script.display()),
                    ..Default::default()
                },
            )]),
            crate::tools::sandbox::SandboxCfg::default(),
            dir.clone(),
        );
        mgr.list_tools("s").await.unwrap();
        drop(mgr);
        // SIGKILL is immediate; the grandchild is reparented+reaped by init.
        // Poll briefly for `kill -0` to start failing.
        let pid = std::fs::read_to_string(&pidfile).unwrap();
        let pid = pid.trim();
        let alive = |pid: &str| {
            std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        for _ in 0..50 {
            if !alive(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let alive = alive(pid);
        assert!(!alive, "grandchild still running after drop");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
