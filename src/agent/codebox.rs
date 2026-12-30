//! codebox git-worktree sandboxes for `spawn_agent` children.
//!
//! A writable child runs inside `codebox new <name>` (branch `codebox/<name>`,
//! worktree `<repo>-sandboxes/<name>`); a clean finish auto-merges via
//! `codebox apply --delete`. Setup failures fall back to the parent's
//! workdir; apply failures keep the sandbox for manual review.
//! `FREELOOP_SUBAGENT_SANDBOX=0` disables the integration.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A live codebox sandbox: CLI name + absolute worktree path.
pub(crate) struct Sandbox {
    pub name: String,
    pub path: PathBuf,
}

/// Locate the `codebox` binary: PATH first, then the default cargo install
/// dir (GUI-spawned processes often lack `~/.cargo/bin` on PATH).
fn codebox_bin() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join("codebox"))
                .collect()
        })
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(
            PathBuf::from(home)
                .join(".cargo")
                .join("bin")
                .join("codebox"),
        );
    }
    candidates.into_iter().find(|p| is_executable(p))
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

fn run(bin: &Path, workdir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(bin)
        .args(args)
        .current_dir(workdir)
        .output()
        .map_err(|e| format!("cannot run {}: {e}", bin.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() {
        return Ok(stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if stderr.is_empty() { stdout } else { stderr })
}

/// `sub-<slug>` — lowercase alnum words from the prompt, `-`-joined, capped.
fn base_name(prompt: &str) -> String {
    let mut slug = String::new();
    let mut pending_dash = false;
    for c in prompt.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            if pending_dash && !slug.is_empty() {
                slug.push('-');
            }
            pending_dash = false;
            slug.push(c);
            if slug.len() >= 24 {
                break;
            }
        } else {
            pending_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "sub-task".to_string()
    } else {
        format!("sub-{slug}")
    }
}

/// Create a sandbox named after the prompt. `Err` → run the child in
/// `workdir` instead (codebox missing, not a git repo, nested sandbox, …).
pub(crate) fn create(workdir: &Path, prompt: &str) -> Result<Sandbox, String> {
    let bin = codebox_bin().ok_or_else(|| "codebox not found".to_string())?;
    let base = base_name(prompt);
    for i in 0..8 {
        let name = if i == 0 {
            base.clone()
        } else {
            format!("{base}-{}", i + 1)
        };
        match run(&bin, workdir, &["new", &name]) {
            Ok(_) => {}
            Err(e) if e.contains("already exists") => continue,
            Err(e) => return Err(e),
        }
        return match run(&bin, workdir, &["path", &name]) {
            Ok(p) => Ok(Sandbox {
                name,
                path: PathBuf::from(p),
            }),
            Err(e) => {
                // The worktree exists but we can't locate it — don't leak it.
                let _ = run(&bin, workdir, &["discard", &name]);
                Err(format!("codebox path failed: {e}"))
            }
        };
    }
    Err("no free codebox sandbox name".to_string())
}

/// Merge `name` into the repo's current branch, then remove the worktree.
/// `Err` leaves the sandbox in place for `codebox diff/apply/discard`.
pub(crate) fn apply(workdir: &Path, name: &str) -> Result<String, String> {
    let bin = codebox_bin().ok_or_else(|| "codebox not found".to_string())?;
    run(&bin, workdir, &["apply", name, "--delete"])
}

/// `FREELOOP_SUBAGENT_SANDBOX=0|false` opts out entirely.
pub(crate) fn enabled() -> bool {
    !std::env::var_os("FREELOOP_SUBAGENT_SANDBOX")
        .is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("false"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_name_slugs_prompt() {
        assert_eq!(base_name("Fix the login bug!"), "sub-fix-the-login-bug");
        assert_eq!(base_name("  --weird__input..  "), "sub-weird-input");
        assert_eq!(base_name("!!!"), "sub-task");
        assert!(base_name(&"x".repeat(200)).len() <= 4 + 24);
        // Never starts with '-' or '.' — codebox rejects those.
        assert!(!base_name("-.-.-").starts_with("sub--"));
        assert!(
            base_name("-.-.-")
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        );
    }

    /// Real roundtrip: temp git repo → `codebox new` → write → `apply --delete`.
    /// Skips silently when codebox isn't installed (CI without the sibling tool).
    #[test]
    fn create_apply_roundtrip() {
        if codebox_bin().is_none() {
            eprintln!("skipping: codebox not found");
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "freeloop-cb-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let st = Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "init"]);

        let sb = create(&dir, "add a feature file").expect("create sandbox");
        assert!(sb.path.join(".git").exists() || sb.path.join("a.txt").exists());
        std::fs::write(sb.path.join("feat.txt"), "done\n").unwrap();

        let out = apply(&dir, &sb.name).expect("apply sandbox");
        assert!(
            dir.join("feat.txt").exists(),
            "merge must land feat.txt: {out}"
        );
        assert!(!sb.path.exists(), "--delete must remove the worktree");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().join(format!(
            "{}-sandboxes",
            dir.file_name().unwrap().to_string_lossy()
        )));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
