use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::agent::{Agent, ObserveEvent, TokenStats};
use crate::config::AppConfig;
use crate::tools::ShellPolicy;

/// Streaming-JSONL turn state. `exec --jsonl` carries the useful part of the
/// Codex `exec --json` interface into freeloop: stable item ids, item lifecycle
/// events, and end-of-turn usage — while leaving the freeloop tool model intact.
/// `item.updated` carries only the new delta; `item.completed` carries the
/// full item text, so long generations do not re-send quadratic snapshots.
const JSONL_ARGS_MAX_CHARS: usize = 4_096;

#[derive(Default)]
struct JsonlEvents {
    assistant: String,
    reasoning: String,
    tool_index: u64,
}

impl JsonlEvents {
    fn turn_started(model: &str, workdir: &Path) -> Value {
        json!({
            "type": "turn.started",
            "model": model,
            "workdir": workdir.display().to_string(),
        })
    }

    fn observe(&mut self, ev: &ObserveEvent<'_>) -> Vec<Value> {
        match ev {
            ObserveEvent::ModelWait => Vec::new(),
            ObserveEvent::AssistantDelta { text } => {
                self.assistant.push_str(text);
                vec![json!({
                    "type": "item.updated",
                    "item": {
                        "id": "assistant-1",
                        "type": "agent_message",
                        "delta": text,
                    }
                })]
            }
            ObserveEvent::ThinkingDelta { text } => {
                self.reasoning.push_str(text);
                vec![json!({
                    "type": "item.updated",
                    "item": {
                        "id": "reasoning-1",
                        "type": "reasoning",
                        "delta": text,
                    }
                })]
            }
            ObserveEvent::ToolStart { name, arguments } => {
                self.tool_index += 1;
                let truncated = arguments.chars().count() > JSONL_ARGS_MAX_CHARS;
                vec![json!({
                    "type": "item.started",
                    "item": {
                        "id": format!("tool-{}", self.tool_index),
                        "type": "tool_call",
                        "name": name,
                        "arguments": clip(arguments, JSONL_ARGS_MAX_CHARS),
                        "arguments_truncated": truncated,
                        "status": "in_progress",
                    }
                })]
            }
            ObserveEvent::ToolEnd { body } => {
                let status = if body.starts_with("error") {
                    "failed"
                } else {
                    "completed"
                };
                vec![json!({
                    "type": "item.completed",
                    "item": {
                        "id": format!("tool-{}", self.tool_index),
                        "type": "tool_call",
                        "output": clip(body, 20_000),
                        "status": status,
                    }
                })]
            }
        }
    }

    fn reasoning_completed(text: &str) -> Value {
        json!({
            "type": "item.completed",
            "item": {
                "id": "reasoning-1",
                "type": "reasoning",
                "text": text,
            }
        })
    }

    fn assistant_completed(text: &str) -> Value {
        json!({
            "type": "item.completed",
            "item": {
                "id": "assistant-1",
                "type": "agent_message",
                "text": text,
            }
        })
    }

    fn turn_completed(stats: &TokenStats, context_tokens: u32) -> Value {
        json!({
            "type": "turn.completed",
            "usage": {
                "input_tokens": stats.turn_prompt,
                "output_tokens": stats.turn_completion,
                "calls": stats.turn_calls,
                "context_tokens": context_tokens,
            }
        })
    }

    fn turn_failed(error: &anyhow::Error) -> Value {
        json!({
            "type": "turn.failed",
            "error": { "message": format!("{error:#}") }
        })
    }
}

fn clip(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn print_jsonl(event: Value) {
    println!(
        "{}",
        serde_json::to_string(&event).expect("jsonl event serializes")
    );
}

pub async fn run_prompt(
    mut cfg: AppConfig,
    prompt: String,
    json: bool,
    jsonl: bool,
    approve_shell: bool,
    output_schema: Option<String>,
) -> Result<String> {
    // `--approve-shell` widens policy by mutating cfg before from_config —
    // every agent-built-from-config feature (mcp/lsp/read_only/weak/…)
    // reaches exec for free, and the mutation stays exec-local.
    if approve_shell {
        cfg.shell_policy = ShellPolicy::new(cfg.shell_policy.allowlist().to_vec(), false);
    }
    let workdir: Arc<Path> = Arc::from(cfg.workdir.as_path());
    let mut agent = Agent::from_config(&cfg, Arc::clone(&workdir));
    // `--output-schema` accepts a literal JSON schema or a path to a file.
    // An existing but unreadable schema path is an error: silently treating
    // the path string as the schema would hide a user mistake.
    let output_schema = output_schema
        .map(|s| {
            let p = std::path::Path::new(&s);
            if p.exists() {
                std::fs::read_to_string(p)
                    .with_context(|| format!("failed to read output schema {}", p.display()))
            } else {
                Ok(s)
            }
        })
        .transpose()?;
    if cfg.untrusted_project {
        eprintln!("note: .freeloop/config.toml skipped — dir untrusted (use --trust or /trust)");
    }
    if let Some(cmd) = &cfg.test_command {
        agent.set_heal(Some(crate::agent::HealSetting {
            command: cmd.clone(),
            max_steps: cfg.heal_steps,
        }));
    }
    let catalog = crate::skills::load(&crate::skills::load_settings());
    agent.set_skill_catalog(catalog);
    let agent = Arc::new(tokio::sync::Mutex::new(agent));
    let prompt = match &output_schema {
        Some(schema) => format!(
            "{prompt}\n\nRespond with only a JSON value matching this JSON schema — no prose, no code fences:\n{schema}"
        ),
        None => prompt,
    };

    let mut jsonl_events = jsonl.then(JsonlEvents::default);
    if jsonl {
        print_jsonl(JsonlEvents::turn_started(&cfg.model, &cfg.workdir));
    }
    let result = Agent::run_user_turn_headless(Arc::clone(&agent), prompt, |ev| {
        if let Some(events) = jsonl_events.as_mut() {
            for event in events.observe(&ev) {
                print_jsonl(event);
            }
        }
    })
    .await;
    let text = match result {
        Ok(text) => text,
        Err(error) => {
            if jsonl {
                print_jsonl(JsonlEvents::turn_failed(&error));
            }
            return Err(error);
        }
    };
    if output_schema.is_some()
        && let Err(error) = validate_json_reply(&text)
    {
        if jsonl {
            print_jsonl(JsonlEvents::turn_failed(&error));
        }
        return Err(error);
    }
    if jsonl {
        if let Some(events) = jsonl_events.as_ref()
            && !events.reasoning.is_empty()
        {
            print_jsonl(JsonlEvents::reasoning_completed(&events.reasoning));
        }
        print_jsonl(JsonlEvents::assistant_completed(&text));
        let mut guard = agent.lock().await;
        guard.refresh_context_estimate();
        let summary = guard.token_summary();
        print_jsonl(JsonlEvents::turn_completed(
            &summary.stats,
            summary.estimate,
        ));
    } else if json {
        println!(
            "{}",
            serde_json::json!({
                "text": text,
                "workdir": cfg.workdir.display().to_string(),
                "model": cfg.model,
            })
        );
    } else {
        println!("{text}");
    }
    Ok(text)
}

/// Strip a lone ```json fence then require the reply to parse as JSON —
/// `--output-schema` validates syntactically, not against the schema itself
/// (a full JSON-schema validator would be a heavy dep for this charter).
fn validate_json_reply(text: &str) -> Result<()> {
    let trimmed = text.trim();
    let candidate = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    if serde_json::from_str::<serde_json::Value>(candidate).is_err() {
        anyhow::bail!("reply did not parse as JSON (--output-schema)");
    }
    Ok(())
}

pub fn run_prompt_blocking(
    cfg: AppConfig,
    prompt: String,
    json: bool,
    jsonl: bool,
    approve_shell: bool,
    output_schema: Option<String>,
) -> Result<()> {
    let rt = crate::agent_runtime()?;
    rt.block_on(run_prompt(
        cfg,
        prompt,
        json,
        jsonl,
        approve_shell,
        output_schema,
    ))?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_json_reply_accepts_plain_and_fenced() {
        validate_json_reply("{\"a\":1}").unwrap();
        validate_json_reply("```json\n{\"a\":1}\n```").unwrap();
        validate_json_reply("[1,2]").unwrap();
    }

    #[test]
    fn validate_json_reply_rejects_prose() {
        assert!(validate_json_reply("sure, here is the answer").is_err());
        assert!(validate_json_reply("```\nnot json\n```").is_err());
    }

    #[test]
    fn jsonl_events_aggregate_assistant_deltas() {
        let mut events = JsonlEvents::default();
        let first = events.observe(&ObserveEvent::AssistantDelta { text: "hel" });
        let second = events.observe(&ObserveEvent::AssistantDelta { text: "lo" });
        assert_eq!(first[0]["item"]["delta"], "hel");
        assert_eq!(second[0]["item"]["delta"], "lo");
        assert_eq!(second[0]["type"], "item.updated");
    }

    #[test]
    fn jsonl_tool_events_use_stable_ids_and_failure_status() {
        let mut events = JsonlEvents::default();
        let started = events.observe(&ObserveEvent::ToolStart {
            name: "read_file",
            arguments: "{}",
        });
        let ended = events.observe(&ObserveEvent::ToolEnd {
            body: "error: missing",
        });
        assert_eq!(started[0]["item"]["id"], "tool-1");
        assert_eq!(ended[0]["item"]["id"], "tool-1");
        assert_eq!(ended[0]["item"]["status"], "failed");
    }

    #[test]
    fn jsonl_tool_arguments_are_capped_and_marked() {
        let mut events = JsonlEvents::default();
        let long = "x".repeat(JSONL_ARGS_MAX_CHARS + 10);
        let started = events.observe(&ObserveEvent::ToolStart {
            name: "write_file",
            arguments: &long,
        });
        let args = started[0]["item"]["arguments"].as_str().unwrap();
        assert_eq!(args.chars().count(), JSONL_ARGS_MAX_CHARS);
        assert_eq!(started[0]["item"]["arguments_truncated"], true);
    }

    #[test]
    fn jsonl_turn_completed_carries_usage() {
        let stats = TokenStats {
            turn_prompt: 10,
            turn_completion: 3,
            turn_calls: 1,
            ..TokenStats::default()
        };
        let event = JsonlEvents::turn_completed(&stats, 42);
        assert_eq!(event["usage"]["input_tokens"], 10);
        assert_eq!(event["usage"]["output_tokens"], 3);
        assert_eq!(event["usage"]["context_tokens"], 42);
    }

    #[test]
    fn jsonl_turn_failed_is_a_terminal_event() {
        let error = anyhow::anyhow!("bad schema reply");
        let event = JsonlEvents::turn_failed(&error);
        assert_eq!(event["type"], "turn.failed");
        assert_eq!(event["error"]["message"], "bad schema reply");
    }
}
