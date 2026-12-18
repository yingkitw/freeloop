//! `/editor` — compose the prompt in `$EDITOR` (e.g. `vim`, `code --wait`).

use std::io::Stdout;
use std::process::Command;
use std::sync::Arc;

use anyhow::{Context, Result};
use crossterm::ExecutableCommand;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use crate::tui::{MOUSE_OFF, MOUSE_ON};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::agent::Agent;
use crate::tui::App;

/// Suspend the TUI, run `$EDITOR` on a temp file, and load the result into the composer.
pub fn compose_into_input(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    agent: &Arc<tokio::sync::Mutex<Agent>>,
    app: &mut App,
) -> Result<()> {
    let editor = std::env::var("EDITOR").unwrap_or_default();
    let editor = editor.trim();
    if editor.is_empty() {
        agent.blocking_lock().push_system(
            "set $EDITOR to use /editor (e.g. vim, nano, \"code --wait\")",
        );
        return Ok(());
    }
    disable_raw_mode()?;
    let _ = std::io::Write::write_all(&mut *terminal.backend_mut(), MOUSE_OFF.as_bytes());
    let leave = terminal.backend_mut().execute(LeaveAlternateScreen);
    let result = if leave.is_ok() {
        run_editor_on_tempfile(editor)
    } else {
        Err(std::io::Error::other("leave alternate screen").into())
    };
    let _ = terminal.backend_mut().execute(EnterAlternateScreen);
    let _ = std::io::Write::write_all(&mut *terminal.backend_mut(), MOUSE_ON.as_bytes());
    enable_raw_mode()?;
    terminal.clear()?;
    let text = result?;
    if !text.trim().is_empty() {
        app.input = text.trim_end().to_string();
    }
    Ok(())
}

/// Run `editor` (a command line like `vim` or `code --wait`) on a fresh temp
/// file and return the file contents after it exits. Non-zero exit is an error.
fn run_editor_on_tempfile(editor: &str) -> Result<String> {
    static PROMPT_FILE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = PROMPT_FILE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "freeloop-prompt-{}-{}.md",
        std::process::id(),
        seq
    ));
    std::fs::write(&path, "").with_context(|| format!("write {}", path.display()))?;

    let mut parts = editor.split_whitespace();
    let prog = parts.next().unwrap_or(editor);
    let args: Vec<&str> = parts.collect();

    let status = Command::new(prog).args(&args).arg(&path).status();
    let result = match status {
        Ok(s) if s.success() => Ok(std::fs::read_to_string(&path).unwrap_or_default()),
        Ok(s) => Err(anyhow::anyhow!("$EDITOR exited with {s}")),
        Err(e) => Err(e).context("run $EDITOR"),
    };
    let _ = std::fs::remove_file(&path);
    result
}

#[cfg(test)]
mod tests {
    use super::run_editor_on_tempfile;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    /// Every editor test creates a `freeloop-prompt-<pid>-*` tempfile in the
    /// shared temp dir, so the count-based leak check races with any editor
    /// test running in parallel. Serialize them all behind this lock.
    static EDITOR_TEMP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// [`run_editor_on_tempfile`] under [`EDITOR_TEMP_LOCK`].
    fn run_editor_serialized(editor: &str) -> anyhow::Result<String> {
        let _guard = EDITOR_TEMP_LOCK.lock().unwrap();
        run_editor_on_tempfile(editor)
    }

    /// A fake `$EDITOR`: an executable shell script that edits the file path
    /// it is given (freeloop always appends the temp path as the last arg).
    fn fake_editor(tag: &str, body: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("freeloop-ed-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("editor.sh");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    #[test]
    fn editor_writes_are_read_back() {
        let script = fake_editor("edit", "#!/bin/sh\necho 'edited body' > \"$1\"\n");
        let text = run_editor_serialized(script.to_str().unwrap()).unwrap();
        assert_eq!(text, "edited body\n");
        let _ = std::fs::remove_dir_all(script.parent().unwrap());
    }

    #[test]
    fn missing_editor_errors() {
        let err = run_editor_serialized("/nonexistent-freeloop-editor-xyz").unwrap_err();
        assert!(err.to_string().contains("run $EDITOR"), "err: {err}");
    }

    #[test]
    fn tempfile_removed_on_editor_spawn_error() {
        // Hold the lock across the whole measure window (before/after) and
        // call the unlocked helper directly — no other editor test may create
        // or remove a prompt tempfile in between.
        let _guard = EDITOR_TEMP_LOCK.lock().unwrap();
        let prefix = format!("freeloop-prompt-{}-", std::process::id());
        let count_prompt_temps = || {
            std::fs::read_dir(std::env::temp_dir())
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
                .count()
        };
        let before = count_prompt_temps();
        let _ = run_editor_on_tempfile("/nonexistent-freeloop-editor-xyz");
        assert_eq!(
            count_prompt_temps(),
            before,
            "tempfile leaked after spawn error"
        );
    }

    #[test]
    fn failing_editor_errors_with_status() {
        let script = fake_editor("fail", "#!/bin/sh\nexit 3\n");
        let err = run_editor_serialized(script.to_str().unwrap()).unwrap_err();
        assert!(err.to_string().contains("exited with"), "err: {err}");
        let _ = std::fs::remove_dir_all(script.parent().unwrap());
    }

    #[test]
    fn editor_args_are_split_and_passed() {
        // `editor --flag path` — args between program and path must forward.
        let dir = std::env::temp_dir().join(format!("freeloop-ed-args-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("editor.sh");
        // $1 is the flag, $2 is the path — echo the flag into the file.
        std::fs::write(&script, "#!/bin/sh\necho \"$1\" > \"$2\"\n").unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let text = run_editor_serialized(&format!("{} --marker", script.display())).unwrap();
        assert_eq!(text, "--marker\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
