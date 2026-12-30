//! Project slash commands from `.claude/commands/*.md` (Claude Code layout).
//!
//! The filename stem becomes the command name; optional `---` frontmatter may
//! carry `description`. The markdown body is the prompt sent to the model —
//! `/name args...` appends the args after the body. Built-in `/` commands win
//! on name collisions (a project file can never shadow them).

use std::path::Path;

use crate::chat::UiMessage;

/// One project command discovered under `.claude/commands/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashDef {
    pub name: String,
    pub description: String,
    pub body: String,
}

/// Scan `~/.claude/commands/*.md` (user-global) plus
/// `workdir/.claude/commands/*.md` (project) — Claude Code semantics, where
/// a project command shadows a user command of the same name.
pub fn load(workdir: &Path) -> Vec<SlashDef> {
    load_from(workdir, &crate::paths::home_dir())
}

pub(crate) fn load_from(workdir: &Path, home: &Path) -> Vec<SlashDef> {
    let mut out = scan_dir(&workdir.join(".claude").join("commands"));
    let names: std::collections::HashSet<String> = out.iter().map(|d| d.name.clone()).collect();
    out.extend(
        scan_dir(&home.join(".claude").join("commands"))
            .into_iter()
            .filter(|d| !names.contains(&d.name)),
    );
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn scan_dir(dir: &Path) -> Vec<SlashDef> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("md"))
        .filter_map(|p| parse(&p).ok())
        .filter(|d| !d.name.is_empty() && !d.body.is_empty())
        .collect()
}

/// `/init` — canned prompt; the model explores the workdir and writes
/// AGENTS.md with its normal write tools (approval/deny rules apply).
/// Shared by the TUI and the ACP prompt-expansion seam (a carried built-in).
pub const INIT_PROMPT: &str = "Analyze this project — read the manifest and README, skim the module layout — then write a concise AGENTS.md in the repo root. Include: project overview, structure map, build/test/lint commands, code conventions, and known pitfalls. If AGENTS.md already exists, read it first and improve it rather than overwriting blindly.";

/// `/review` — read-only model pass over session write diffs (plan mode for one turn).
pub const REVIEW_PROMPT: &str = "Review the code changes made in this session (diffs below when present). Focus on bugs that show up when the code runs — correctness, security, state and error handling. Skip issues a compiler, type checker, or linter would catch; mention maintainability only when it hides a real bug. Use read-only tools (`read_file`, `grep`, `list_dir`, `glob_file_search`, `lsp`, `web_fetch`) as needed. Do not write files, patch, run shell commands, call MCP tools, or spawn sub-agents — review only. Reply with findings grouped by severity.";

const REVIEW_DIFF_MAX: usize = 24 * 1024;

/// Build the `/review` prompt: canned instructions + optional focus args + stored session diffs.
pub fn format_review_prompt(ui: &[UiMessage], extra_args: &str) -> String {
    let mut out = REVIEW_PROMPT.to_string();
    if !extra_args.is_empty() {
        out.push_str("\n\nFocus: ");
        out.push_str(extra_args);
    }
    let diffs = crate::session::collect_file_diffs(ui);
    if diffs.is_empty() {
        out.push_str(
            "\n\n(no file diffs recorded this session — read paths the user named, or ask what to review)",
        );
        return out;
    }
    out.push_str("\n\n## Session diffs\n");
    let mut bytes = 0usize;
    for d in diffs {
        let block = format!("\n### {}\n```diff\n{}\n```\n", d.path, d.unified);
        if bytes + block.len() > REVIEW_DIFF_MAX && bytes > 0 {
            out.push_str("\n… (diff output truncated — use `/diff` in the TUI or read_file)\n");
            break;
        }
        bytes += block.len();
        out.push_str(&block);
    }
    out
}

fn parse(path: &Path) -> std::io::Result<SlashDef> {
    let text = crate::tools::read_to_string_capped(path, 64 * 1024).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, path.display().to_string())
    })?;
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();
    let (description, body) = parse_md(&text);
    Ok(SlashDef {
        name,
        description,
        body,
    })
}

/// `description` frontmatter value + trimmed markdown body.
fn parse_md(text: &str) -> (String, String) {
    let trimmed = text.trim_start();
    let Some(rest) = trimmed.strip_prefix("---") else {
        return (String::new(), trimmed.trim().to_string());
    };
    let rest = rest.trim_start_matches('-').trim_start();
    let Some(end) = rest.find("\n---") else {
        return (String::new(), trimmed.trim().to_string());
    };
    let mut description = String::new();
    for line in rest[..end].lines() {
        if let Some(v) = line.trim().strip_prefix("description:") {
            description = v.trim().trim_matches('"').to_string();
        }
    }
    (description, rest[end + 4..].trim().to_string())
}

/// Full prompt for a dispatched command: body plus trailing args.
pub fn expand(def: &SlashDef, args: &str) -> String {
    if args.is_empty() {
        def.body.clone()
    } else {
        format!("{}\n\n{args}", def.body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, text: &str) {
        let d = dir.join(".claude/commands");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(name), text).unwrap();
    }

    #[test]
    fn parses_frontmatter_and_body() {
        let (desc, body) =
            parse_md("---\ndescription: review the diff\n---\n\nReview staged changes.\n");
        assert_eq!(desc, "review the diff");
        assert_eq!(body, "Review staged changes.");
    }

    #[test]
    fn plain_markdown_has_no_frontmatter() {
        let (desc, body) = parse_md("Just do the thing.\n");
        assert!(desc.is_empty());
        assert_eq!(body, "Just do the thing.");
    }

    #[test]
    fn load_sorted_and_skips_junk() {
        let dir = std::env::temp_dir().join(format!("freeloop-cmds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write(&dir, "b.md", "body b");
        write(&dir, "a.md", "---\ndescription: first\n---\nbody a");
        write(&dir, "note.txt", "ignored");
        let defs = load_from(&dir, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(defs.len(), 2);
        assert_eq!(defs[0].name, "a");
        assert_eq!(defs[0].description, "first");
        assert_eq!(defs[1].name, "b");
    }

    #[test]
    fn user_commands_load_and_project_shadows() {
        let dir = std::env::temp_dir().join(format!("freeloop-cmds2-{}", std::process::id()));
        let home = std::env::temp_dir().join(format!("freeloop-cmdsh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&home);
        write(&dir, "shared.md", "project body");
        write(&home, "shared.md", "user body");
        write(&home, "onlyuser.md", "user only");
        let defs = load_from(&dir, &home);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&home);
        assert_eq!(defs.len(), 2);
        let shared = defs.iter().find(|d| d.name == "shared").unwrap();
        assert_eq!(shared.body, "project body", "project must shadow user");
        assert!(defs.iter().any(|d| d.name == "onlyuser"));
    }

    #[test]
    fn load_missing_dir_is_empty() {
        assert!(
            load_from(
                Path::new("/nonexistent-freeloop-dir"),
                Path::new("/nonexistent-freeloop-home")
            )
            .is_empty()
        );
    }

    #[test]
    fn expand_appends_args() {
        let def = SlashDef {
            name: "x".into(),
            body: "Do it".into(),
            description: String::new(),
        };
        assert_eq!(expand(&def, ""), "Do it");
        assert_eq!(expand(&def, "src/main.rs"), "Do it\n\nsrc/main.rs");
    }

    #[test]
    fn format_review_prompt_includes_diffs_and_focus() {
        use crate::chat::{FileDiffUi, UiRole};

        let ui = vec![
            UiMessage::with_role(UiRole::User, "go"),
            UiMessage::tool_result(
                "patch_file",
                "a.rs",
                "ok",
                Some(FileDiffUi {
                    path: "a.rs".into(),
                    unified: "+fn main() {}".into(),
                    lines_added: 1,
                    lines_removed: 0,
                    is_new_file: false,
                }),
            ),
        ];
        let p = format_review_prompt(&ui, "auth module");
        assert!(p.contains("Focus: auth module"));
        assert!(p.contains("### a.rs"));
        assert!(p.contains("+fn main()"));
    }
}
