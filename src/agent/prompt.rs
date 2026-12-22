use std::path::Path;

use super::workdir_context::load_workdir_context;
use crate::skills::{SkillCatalog, system_appendix};
use crate::tools::ShellPolicy;

pub(crate) fn system_prompt(
    workdir: &Path,
    shell: &ShellPolicy,
    skills: &SkillCatalog,
    read_only: bool,
    mcp_names: &[String],
) -> String {
    let mut text = format!(
        "freeloop agent. Workdir: {}. Use tools for filesystem facts; grep/glob to find paths; patch_file or multi_edit for edits; calculate for arithmetic; concise replies. Tag every code fence in replies with its language (```rust, not bare ```), including ```text for non-code output, so the terminal renders syntax highlighting. run_command cwd persists across calls (`cd` is remembered); use background_task for servers, watchers, and other long-running commands.",
        workdir.display()
    );
    if shell.is_restrictive() {
        text.push_str(" Shell allowlist active.");
    }
    if shell.requires_all_commands_approved() {
        text.push_str(" User approves shell commands in TUI.");
    }
    if !shell.read_roots().is_empty() {
        text.push_str(&format!(
            " Extra read-only roots beyond the workdir: {} — reads allowed, writes are not.",
            shell
                .read_roots()
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if read_only {
        text.push_str(
            " Plan/read-only mode: file edits and shell commands are disabled — explore, analyze, and propose a plan instead.",
        );
    }
    if !mcp_names.is_empty() {
        text.push_str(&format!(
            " MCP servers configured: {} — mcp_call: omit `tool` to list tools (compact); `schema: true` with `tool` for inputSchema.",
            mcp_names.join(", ")
        ));
    }
    text.push_str(&load_workdir_context(workdir));
    text.push_str(&system_appendix(skills));
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ShellPolicy;

    #[test]
    fn includes_agents_md() {
        let dir = std::env::temp_dir().join(format!("freeloop-prompt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "always run clippy").unwrap();
        let p = system_prompt(&dir, &ShellPolicy::default(), &SkillCatalog::default(), false, &[]);
        assert!(p.contains("always run clippy"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn asks_for_language_tagged_code_fences() {
        // Bare ``` fences render unhighlighted — the prompt asks the model
        // to tag them so syntect can pick the right syntax.
        let dir = std::env::temp_dir().join("freeloop-prompt-fences");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = system_prompt(&dir, &ShellPolicy::default(), &SkillCatalog::default(), false, &[]);
        assert!(
            p.contains("Tag every code fence in replies with its language")
                && p.contains("```text"),
            "fence guidance missing: {p}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}