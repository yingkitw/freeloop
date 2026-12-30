use std::fs;
use std::path::Path;

const MAX_CHARS: usize = 6_144;
/// Instruction files are user-supplied — bound the read itself.
const MAX_FILE_READ: usize = 256 * 1024;

const CANDIDATE_NAMES: &[&str] = &[
    "AGENTS.md",
    "CLAUDE.md",
    "GEMINI.md",
    "AIDER.md",
    ".cursorrules",
    ".windsurfrules",
    ".github/copilot-instructions.md",
    ".freeloop/AGENTS.md",
];

/// Cursor / Windsurf / Claude Code rule directories — every `*.md`/`*.mdc`
/// inside, sorted by name so injection order is stable.
const CANDIDATE_RULE_DIRS: &[&str] = &[".cursor/rules", ".windsurf/rules", ".claude/rules"];

/// User-global rule directories (Claude Code's `~/.claude/rules/`) — scanned
/// with the project rule dirs' semantics, after the global single files.
const GLOBAL_RULE_DIRS: &[&str] = &[".claude/rules"];

/// User-global memory — Claude Code's `~/.claude/CLAUDE.md` plus freeloop' own
/// `~/.config/freeloop/AGENTS.md`. Appended after project sections so project
/// files win the shared `MAX_CHARS` budget.
const GLOBAL_NAMES: &[&str] = &[".claude/CLAUDE.md", ".config/freeloop/AGENTS.md"];

/// Nested rule filenames for on-demand loading (Codex/OpenCode/Claude Code
/// monorepo convention): first existing file per directory wins — `AGENTS.md`
/// before `CLAUDE.md`, so a symlinked pair loads once. Root-level files are
/// not on this path (they already ride the system prompt).
const NESTED_NAMES: &[&str] = &["AGENTS.md", "CLAUDE.md"];
/// Total chars one on-demand injection may add (nearest files win the budget).
const NESTED_TOTAL_CHARS: usize = MAX_CHARS;

/// Load project-local agent hints from the workdir (Aider/Codex/Claude/Gemini-style).
pub fn load_workdir_context(workdir: &Path) -> String {
    load_workdir_context_for(workdir, &crate::paths::home_dir())
}

pub(crate) fn load_workdir_context_for(workdir: &Path, home: &Path) -> String {
    let mut sections = Vec::new();
    for rel in CANDIDATE_NAMES {
        push_section(&mut sections, rel, &workdir.join(rel), false);
    }
    for dir in CANDIDATE_RULE_DIRS {
        push_rule_dir(&mut sections, workdir, dir, dir);
    }
    if let Some(memory) = crate::memory::project_context(workdir) {
        sections.push(memory);
    }
    for rel in GLOBAL_NAMES {
        push_section(&mut sections, &format!("~/{rel}"), &home.join(rel), false);
    }
    for dir in GLOBAL_RULE_DIRS {
        push_rule_dir(&mut sections, home, dir, &format!("~/{dir}"));
    }
    if let Some(memory) = crate::memory::global_context(home) {
        sections.push(memory);
    }
    if sections.is_empty() {
        return String::new();
    }
    let mut out = String::from("\n\nWorkdir agent context:\n");
    for sec in sections {
        if out.len() + sec.len() > MAX_CHARS * 2 {
            out.push_str("\n[workdir context truncated]");
            break;
        }
        out.push_str(&sec);
        out.push('\n');
    }
    out
}

/// Scan a rule directory (`.cursor/rules`, `.claude/rules`, …): every
/// `*.md`/`*.mdc` sorted by name, frontmatter stripped, one section each.
fn push_rule_dir(sections: &mut Vec<String>, base: &Path, dir_rel: &str, label: &str) {
    let Ok(rd) = fs::read_dir(base.join(dir_rel)) else {
        return;
    };
    let mut names: Vec<_> = rd.flatten().map(|e| e.file_name()).collect();
    names.sort();
    for name in names {
        let fname = name.to_string_lossy();
        if !(fname.ends_with(".md") || fname.ends_with(".mdc")) {
            continue;
        }
        push_section(
            sections,
            &format!("{label}/{fname}"),
            &base.join(dir_rel).join(&*name),
            true,
        );
    }
}

/// On-demand nested rules (Codex/OpenCode/Claude Code monorepo parity):
/// rule files between `target` and the workdir (exclusive), **nearest
/// first**. At most one file per directory — `AGENTS.md` before `CLAUDE.md`,
/// so a symlinked pair loads once; an existing-but-empty file selects its
/// directory and contributes nothing (Codex semantics). Returns
/// `(workdir-relative label, capped body)` pairs. `target` outside the
/// workdir (or unreadable) yields nothing — read roots don't gain rules.
pub(crate) fn nested_rules_for(workdir: &Path, target: &Path) -> Vec<(String, String)> {
    // Tool args carry workdir-relative paths — resolve them the same way the
    // tools do (join before canonicalize) or a relative path silently
    // canonicalizes against the process CWD.
    let joined = if target.is_absolute() {
        target.to_path_buf()
    } else {
        workdir.join(target)
    };
    let Ok(target) = joined.canonicalize() else {
        return Vec::new();
    };
    let Some(mut dir) = target.parent().map(Path::to_path_buf) else {
        return Vec::new();
    };
    let root = workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf());
    let mut out = Vec::new();
    let mut total = 0usize;
    while dir != root && dir.starts_with(&root) {
        for name in NESTED_NAMES {
            let Some(data) =
                crate::tools::read_to_string_capped(&dir.join(name), MAX_FILE_READ as u64)
            else {
                continue;
            };
            let body = data.trim();
            if body.is_empty() {
                break; // selected its directory; contributes nothing
            }
            // Nearest file always lands (at most one per-file cap); the total
            // budget then drops the farther, less specific files. Count the
            // content, not the truncation marker.
            if total + body.len().min(MAX_CHARS) > NESTED_TOTAL_CHARS {
                return out;
            }
            let chunk = if body.len() > MAX_CHARS {
                format!(
                    "{}\n[truncated at {MAX_CHARS} bytes]",
                    &body[..body.floor_char_boundary(MAX_CHARS)]
                )
            } else {
                body.to_string()
            };
            let rel = format!(
                "{}/{}",
                dir.strip_prefix(&root).unwrap_or(&dir).display(),
                name
            );
            total += chunk.len();
            out.push((rel, chunk));
            break; // one file per directory
        }
        match dir.parent() {
            Some(parent) if parent != dir => dir = parent.to_path_buf(),
            _ => break,
        }
    }
    out
}

fn push_section(sections: &mut Vec<String>, rel: &str, path: &Path, strip_meta: bool) {
    let Some(data) = crate::tools::read_to_string_capped(path, MAX_FILE_READ as u64) else {
        return;
    };
    let mut body = data.trim();
    if strip_meta {
        body = strip_frontmatter(body);
    }
    if body.is_empty() {
        return;
    }
    let chunk = if body.len() > MAX_CHARS {
        format!(
            "{}\n[truncated at {MAX_CHARS} bytes]",
            &body[..body.floor_char_boundary(MAX_CHARS)]
        )
    } else {
        body.to_string()
    };
    sections.push(format!("--- {rel} ---\n{chunk}"));
}

/// Drop a leading `---\n…\n---` YAML block (Cursor `.mdc` rule metadata:
/// description/globs/alwaysApply carry no instruction value for the model).
fn strip_frontmatter(body: &str) -> &str {
    let Some(rest) = body.strip_prefix("---\n") else {
        return body;
    };
    match rest.find("\n---") {
        Some(end) => rest[end + 4..].trim(),
        None => body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn loads_claude_rules_dir_stripping_frontmatter() {
        let dir =
            std::env::temp_dir().join(format!("freeloop-wd-ctx-clrules-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".claude/rules")).unwrap();
        fs::write(
            dir.join(".claude/rules/rust.md"),
            "---\ndescription: rust\n---\nprefer thiserror over anyhow",
        )
        .unwrap();
        let ctx = load_workdir_context_for(&dir, &dir);
        assert!(ctx.contains("prefer thiserror over anyhow"), "ctx: {ctx}");
        assert!(!ctx.contains("description: rust"), "ctx: {ctx}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_global_claude_rules_dir_after_global_files() {
        let dir =
            std::env::temp_dir().join(format!("freeloop-wd-ctx-gclrules-{}", std::process::id()));
        let home =
            std::env::temp_dir().join(format!("freeloop-wd-ctx-gclhome-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(home.join(".claude/rules")).unwrap();
        fs::write(home.join(".claude/CLAUDE.md"), "global file").unwrap();
        fs::write(home.join(".claude/rules/style.md"), "global rule body").unwrap();
        let ctx = load_workdir_context_for(&dir, &home);
        assert!(ctx.contains("global rule body"), "ctx: {ctx}");
        assert!(
            ctx.contains("--- ~/.claude/rules/style.md ---"),
            "ctx: {ctx}"
        );
        assert!(
            ctx.find("global file").unwrap() < ctx.find("global rule body").unwrap(),
            "global rules land after the global CLAUDE.md: {ctx}"
        );
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn nested_rules_load_nearest_first_excluding_root() {
        let dir = std::env::temp_dir().join(format!("freeloop-wd-nested-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("packages/web/src")).unwrap();
        fs::write(dir.join("AGENTS.md"), "root rules").unwrap();
        fs::write(dir.join("packages/AGENTS.md"), "package rules").unwrap();
        fs::write(dir.join("packages/web/AGENTS.md"), "web rules").unwrap();
        let target = dir.join("packages/web/src/a.rs");
        fs::write(&target, "fn a() {}").unwrap();

        let rules = nested_rules_for(&dir, &target);
        let labels: Vec<&str> = rules.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(
            labels,
            ["packages/web/AGENTS.md", "packages/AGENTS.md"],
            "nearest first, root excluded"
        );
        assert_eq!(rules[0].1, "web rules");
        assert_eq!(rules[1].1, "package rules");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_rules_take_one_file_per_directory() {
        let dir = std::env::temp_dir().join(format!("freeloop-wd-nested2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("packages/web")).unwrap();
        fs::write(dir.join("packages/web/AGENTS.md"), "agents wins").unwrap();
        fs::write(dir.join("packages/web/CLAUDE.md"), "claude loses").unwrap();
        let target = dir.join("packages/web/a.rs");
        fs::write(&target, "x").unwrap();

        let rules = nested_rules_for(&dir, &target);
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].1, "agents wins");
        // An empty AGENTS.md selects the directory and contributes nothing.
        fs::write(dir.join("packages/web/AGENTS.md"), "   ").unwrap();
        assert!(nested_rules_for(&dir, &target).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_rules_empty_for_root_files_and_outside_targets() {
        let dir = std::env::temp_dir().join(format!("freeloop-wd-nested3-{}", std::process::id()));
        let outside =
            std::env::temp_dir().join(format!("freeloop-wd-nested3-out-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(dir.join("AGENTS.md"), "root only").unwrap();
        let root_file = dir.join("a.rs");
        fs::write(&root_file, "x").unwrap();
        let outside_file = outside.join("a.rs");
        fs::write(&outside_file, "x").unwrap();

        assert!(
            nested_rules_for(&dir, &root_file).is_empty(),
            "root-level files ride the system prompt"
        );
        assert!(
            nested_rules_for(&dir, &outside_file).is_empty(),
            "outside the workdir"
        );
        assert!(
            nested_rules_for(&dir, &dir.join("missing.rs")).is_empty(),
            "unresolvable target"
        );
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn nested_rules_cap_total_injection_nearest_wins() {
        let dir = std::env::temp_dir().join(format!("freeloop-wd-nested4-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("packages/web/src")).unwrap();
        let big: String = "x".repeat(MAX_CHARS + 10);
        fs::write(dir.join("packages/web/AGENTS.md"), &big).unwrap();
        fs::write(dir.join("packages/AGENTS.md"), "package rules").unwrap();
        let target = dir.join("packages/web/src/a.rs");
        fs::write(&target, "x").unwrap();

        let rules = nested_rules_for(&dir, &target);
        assert_eq!(
            rules.len(),
            1,
            "nearest file fills the budget; farther files dropped"
        );
        assert!(rules[0].1.contains("[truncated at"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_agents_md() {
        let dir = std::env::temp_dir().join(format!("freeloop-wd-ctx-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("AGENTS.md"), "use cargo test").unwrap();
        let ctx = load_workdir_context_for(&dir, &dir);
        assert!(ctx.contains("use cargo test"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_claude_and_gemini_md() {
        let dir = std::env::temp_dir().join(format!("freeloop-wd-ctx2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("CLAUDE.md"), "claude rule").unwrap();
        fs::write(dir.join("GEMINI.md"), "gemini rule").unwrap();
        let ctx = load_workdir_context_for(&dir, &dir);
        assert!(ctx.contains("claude rule"), "ctx: {ctx}");
        assert!(ctx.contains("gemini rule"), "ctx: {ctx}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_legacy_dotfiles_and_copilot_instructions() {
        let dir = std::env::temp_dir().join(format!("freeloop-wd-ctx3-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".github")).unwrap();
        fs::write(dir.join(".cursorrules"), "cursor dotfile").unwrap();
        fs::write(dir.join(".windsurfrules"), "windsurf dotfile").unwrap();
        fs::write(dir.join(".github/copilot-instructions.md"), "copilot rules").unwrap();
        let ctx = load_workdir_context_for(&dir, &dir);
        for needle in ["cursor dotfile", "windsurf dotfile", "copilot rules"] {
            assert!(ctx.contains(needle), "missing {needle} in: {ctx}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_rule_dirs_sorted_and_strips_mdc_frontmatter() {
        let dir = std::env::temp_dir().join(format!("freeloop-wd-ctx4-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".cursor/rules")).unwrap();
        fs::create_dir_all(dir.join(".windsurf/rules")).unwrap();
        fs::write(
            dir.join(".cursor/rules/rust.mdc"),
            "---\ndescription: rust rules\nalwaysApply: true\n---\nprefer thiserror",
        )
        .unwrap();
        fs::write(dir.join(".windsurf/rules/style.md"), "no wildcard imports").unwrap();
        // Non-md files in rule dirs are ignored.
        fs::write(dir.join(".cursor/rules/notes.txt"), "ignore me").unwrap();

        let ctx = load_workdir_context_for(&dir, &dir);
        assert!(ctx.contains("prefer thiserror"), "ctx: {ctx}");
        assert!(ctx.contains("no wildcard imports"), "ctx: {ctx}");
        assert!(!ctx.contains("alwaysApply"), "ctx: {ctx}");
        assert!(!ctx.contains("ignore me"), "ctx: {ctx}");
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn loads_user_global_memory_after_project() {
        let dir = std::env::temp_dir().join(format!("freeloop-wd-ctx5-{}", std::process::id()));
        let home = std::env::temp_dir().join(format!("freeloop-wd-home-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(home.join(".config/freeloop")).unwrap();
        fs::write(dir.join("CLAUDE.md"), "project rules").unwrap();
        fs::write(home.join(".claude/CLAUDE.md"), "user global rules").unwrap();
        fs::write(home.join(".config/freeloop/AGENTS.md"), "freeloop global").unwrap();

        let ctx = load_workdir_context_for(&dir, &home);
        let proj = ctx.find("project rules").unwrap();
        let user = ctx.find("user global rules").unwrap();
        let light = ctx.find("freeloop global").unwrap();
        assert!(
            proj < user && user < light,
            "project first, globals in order: {ctx}"
        );
        assert!(ctx.contains("--- ~/.claude/CLAUDE.md ---"), "ctx: {ctx}");
        assert!(
            ctx.contains("--- ~/.config/freeloop/AGENTS.md ---"),
            "ctx: {ctx}"
        );
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn loads_project_and_global_memory_stores() {
        let dir = std::env::temp_dir().join(format!("freeloop-wd-mem-{}", std::process::id()));
        let home =
            std::env::temp_dir().join(format!("freeloop-wd-mem-home-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(dir.join(".freeloop")).unwrap();
        fs::create_dir_all(home.join(".config/freeloop")).unwrap();
        fs::write(
            dir.join(".freeloop/memory.json"),
            r#"[{"id":"m1","content":"project remembers tests","tags":[],"created_unix_ms":1}]"#,
        )
        .unwrap();
        fs::write(
            home.join(".config/freeloop/memory.json"),
            r#"[{"id":"m2","content":"user prefers concise answers","tags":[],"created_unix_ms":1}]"#,
        )
        .unwrap();

        let ctx = load_workdir_context_for(&dir, &home);
        assert!(ctx.contains("project remembers tests"), "ctx: {ctx}");
        assert!(ctx.contains("user prefers concise answers"), "ctx: {ctx}");
        assert!(
            ctx.find("project remembers tests").unwrap()
                < ctx.find("user prefers concise answers").unwrap()
        );
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&home);
    }
}
