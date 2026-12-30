use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::agent::Agent;
use crate::chat::{UiMessage, UiRole};
use crate::config::resolve_work_output_path;

const DEFAULT_NAME: &str = "freeloop-transcript.md";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Markdown,
    Json,
    Csv,
}

/// Export the UI transcript. `spec` is either a path, a format (`md`, `json`,
/// `csv`), or `<format> <path>`; a path extension also selects the format.
pub fn export_ui(agent: &Agent, workdir: &Path, spec: Option<&str>) -> Result<PathBuf> {
    let (format, rel) = parse_export_spec(spec);
    let path = resolve_work_output_path(workdir, Path::new(&rel))?;
    let messages = agent.export_ui_history();
    let body = match format {
        ExportFormat::Markdown => ui_messages_to_markdown(&messages),
        ExportFormat::Json => ui_messages_to_json(&messages)?,
        ExportFormat::Csv => ui_messages_to_csv(&messages),
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    fs::write(&path, body).with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

/// Backwards-compatible markdown export used by older callers.
pub fn export_ui_markdown(
    agent: &Agent,
    workdir: &Path,
    rel_path: Option<&str>,
) -> Result<PathBuf> {
    let rel = rel_path.unwrap_or(DEFAULT_NAME);
    export_ui(agent, workdir, Some(rel))
}

fn parse_export_spec(spec: Option<&str>) -> (ExportFormat, String) {
    let Some(spec) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return (ExportFormat::Markdown, DEFAULT_NAME.to_string());
    };
    let (first, rest) = match spec.split_once(char::is_whitespace) {
        Some((f, r)) => (f, r.trim()),
        None => (spec, ""),
    };
    if let Some(format) = format_named(first) {
        let default = match format {
            ExportFormat::Markdown => DEFAULT_NAME,
            ExportFormat::Json => "freeloop-transcript.json",
            ExportFormat::Csv => "freeloop-transcript.csv",
        };
        return (
            format,
            if rest.is_empty() {
                default.into()
            } else {
                rest.into()
            },
        );
    }
    let format = match Path::new(spec).extension().and_then(|e| e.to_str()) {
        Some("json") => ExportFormat::Json,
        Some("csv") => ExportFormat::Csv,
        _ => ExportFormat::Markdown,
    };
    (format, spec.to_string())
}

fn format_named(s: &str) -> Option<ExportFormat> {
    match s {
        "md" | "markdown" => Some(ExportFormat::Markdown),
        "json" => Some(ExportFormat::Json),
        "csv" => Some(ExportFormat::Csv),
        _ => None,
    }
}

pub fn ui_messages_to_json(messages: &[UiMessage]) -> Result<String> {
    let visible: Vec<&UiMessage> = messages
        .iter()
        .filter(|m| m.role != UiRole::System)
        .collect();
    let body = serde_json::json!({
        "kind": "freeloop-transcript",
        "version": 1,
        "messages": visible,
    });
    Ok(format!("{}\n", serde_json::to_string_pretty(&body)?))
}

pub fn ui_messages_to_csv(messages: &[UiMessage]) -> String {
    let mut out = String::from("role,tool,arguments,content,diff_path\n");
    for m in messages.iter().filter(|m| m.role != UiRole::System) {
        let role = format!("{:?}", m.role).to_lowercase();
        let tool = m.tool_call.as_ref().map(|t| t.name.as_str()).unwrap_or("");
        let args = m
            .tool_call
            .as_ref()
            .map(|t| t.arguments.as_str())
            .unwrap_or("");
        let diff = m.file_diff.as_ref().map(|d| d.path.as_str()).unwrap_or("");
        for cell in [role.as_str(), tool, args, m.content.as_str(), diff] {
            out.push_str(&csv_cell(cell));
            out.push(',');
        }
        out.pop();
        out.push('\n');
    }
    out
}

fn csv_cell(s: &str) -> String {
    let flat = s.replace('\r', "\\r").replace('\n', "\\n");
    format!("\"{}\"", flat.replace('"', "\"\""))
}

pub fn ui_messages_to_markdown(messages: &[UiMessage]) -> String {
    let mut out = String::from("# freeloop transcript\n\n");
    for m in messages {
        if m.role == UiRole::System {
            continue;
        }
        let heading = role_heading(m.role);
        out.push_str(&format!("## {heading}\n\n"));
        if let Some(tc) = &m.tool_call {
            out.push_str(&format!("**tool:** `{}`\n\n", tc.name));
            if !tc.arguments.trim().is_empty() {
                out.push_str("### arguments\n\n```json\n");
                out.push_str(tc.arguments.trim());
                out.push_str("\n```\n\n");
            }
        }
        if !m.content.trim().is_empty() {
            out.push_str(&m.content);
            if !m.content.ends_with('\n') {
                out.push('\n');
            }
            out.push('\n');
        }
        if let Some(fd) = &m.file_diff {
            out.push_str(&format!(
                "### diff: `{}` (+{} −{})\n\n",
                fd.path, fd.lines_added, fd.lines_removed
            ));
            out.push_str("```diff\n");
            out.push_str(fd.unified.trim());
            out.push_str("\n```\n\n");
        }
    }
    out
}

fn role_heading(role: UiRole) -> &'static str {
    match role {
        UiRole::User => "You",
        UiRole::Assistant => "Assistant",
        UiRole::Tool => "Tool",
        UiRole::System => "System",
        UiRole::Error => "Error",
        UiRole::Thinking => "Thinking",
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use super::*;
    use crate::agent::Agent;
    use crate::chat::{FileDiffUi, UiMessage, UiRole};
    use crate::provider::LlmClient;
    use crate::tools::ShellPolicy;

    #[test]
    fn markdown_skips_sys_and_formats_user() {
        let msgs = vec![
            UiMessage::with_role(UiRole::User, "hello"),
            UiMessage::with_role(UiRole::System, "send · ~1k"),
            UiMessage::with_role(UiRole::Assistant, "hi there"),
        ];
        let md = ui_messages_to_markdown(&msgs);
        assert!(md.contains("## You"));
        assert!(md.contains("hello"));
        assert!(!md.contains("send ·"));
        assert!(md.contains("## Assistant"));
    }

    #[test]
    fn markdown_includes_tool_and_diff() {
        let msgs = vec![UiMessage::tool_result(
            "grep",
            r#"{"pattern":"fn main"}"#,
            "found 1 match",
            Some(FileDiffUi {
                path: "src/main.rs".into(),
                unified: "+fn main() {}\n".into(),
                lines_added: 1,
                lines_removed: 0,
                is_new_file: false,
            }),
        )];
        let md = ui_messages_to_markdown(&msgs);
        assert!(md.contains("**tool:** `grep`"));
        assert!(md.contains("```json"));
        assert!(md.contains("fn main"));
        assert!(md.contains("### diff: `src/main.rs` (+1 −0)"));
        assert!(md.contains("```diff"));
    }

    #[test]
    fn export_writes_default_file_under_workdir() {
        let dir = std::env::temp_dir().join(format!("freeloop-export-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let client = LlmClient::new("http://127.0.0.1".into(), "test".into(), "fixture".into());
        let agent = Agent::new(client, Arc::from(dir.as_path()), ShellPolicy::default());
        agent
            .ui_history
            .lock()
            .unwrap()
            .push(UiMessage::with_role(UiRole::User, "export me"));

        let path = export_ui_markdown(&agent, &dir, None).unwrap();
        assert_eq!(path, dir.join("freeloop-transcript.md"));
        let md = fs::read_to_string(&path).unwrap();
        assert!(md.contains("export me"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_rejects_path_escape() {
        let dir =
            std::env::temp_dir().join(format!("freeloop-export-guard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let client = LlmClient::new("http://127.0.0.1".into(), "test".into(), "fixture".into());
        let agent = Agent::new(client, Arc::from(dir.as_path()), ShellPolicy::default());
        let err = export_ui_markdown(&agent, &dir, Some("../outside.md"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("escapes workdir") || err.contains("path not found"));

        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn json_export_skips_system_and_stays_machine_readable() {
        let msgs = vec![
            UiMessage::with_role(UiRole::User, "hello json"),
            UiMessage::with_role(UiRole::System, "ephemeral"),
            UiMessage::tool_result("grep", "{\"pattern\":\"x\"}", "hit", None),
        ];
        let text = ui_messages_to_json(&msgs).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["kind"], "freeloop-transcript");
        assert_eq!(value["messages"].as_array().unwrap().len(), 2);
        assert!(!text.contains("ephemeral"));
        assert_eq!(value["messages"][1]["tool_call"]["name"], "grep");
    }

    #[test]
    fn csv_export_escapes_commas_quotes_and_newlines() {
        let msgs = vec![UiMessage::tool_result(
            "run_command",
            "{\"command\":\"echo hi\"}",
            "line one\nline two, with comma",
            None,
        )];
        let csv = ui_messages_to_csv(&msgs);
        assert!(csv.starts_with("role,tool,arguments,content,diff_path\n"));
        assert!(csv.contains("\\n"), "newline escaped: {csv}");
        assert!(csv.contains("\"\"command\"\""), "quotes escaped: {csv}");
        assert!(csv.contains("line two, with comma"));
    }

    #[test]
    fn export_spec_selects_format_and_default_names() {
        assert_eq!(
            parse_export_spec(None),
            (ExportFormat::Markdown, DEFAULT_NAME.into())
        );
        assert_eq!(
            parse_export_spec(Some("json")).1,
            "freeloop-transcript.json"
        );
        assert_eq!(parse_export_spec(Some("csv out.csv")).0, ExportFormat::Csv);
        assert_eq!(parse_export_spec(Some("out.json")).0, ExportFormat::Json);
        assert_eq!(parse_export_spec(Some("out.csv")).1, "out.csv");
        assert_eq!(parse_export_spec(Some("notes")).0, ExportFormat::Markdown);
    }
}
