use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::shell_deny;
use super::shell_policy::ShellPolicy;

/// Per stream cap for `run_command` stdout/stderr (bytes).
pub const MAX_SHELL_STREAM_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
pub struct RunCommandArgs {
    pub command: String,
    pub timeout_secs: Option<u64>,
}

pub fn run_command(
    workdir: &Path,
    args: RunCommandArgs,
    policy: &ShellPolicy,
    bypass_allowlist: bool,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
) -> Result<String> {
    if let Some(reason) = shell_deny::deny_reason(&args.command) {
        bail!("command denied ({reason}): {}", args.command.trim());
    }
    if !bypass_allowlist && !policy.is_allowed(&args.command) {
        bail!(
            "command blocked by shell allowlist (configure [shell].allowlist in ~/.config/freeloop/config.toml): {}",
            args.command.trim()
        );
    }
    let timeout = args.timeout_secs.unwrap_or(120).min(600);
    // OS sandbox wraps the spawn when [sandbox].on — covers run_command and
    // the fmt/heal hooks (all funnel here). Fail-closed when backend missing.
    let (prog, argv) = super::sandbox::wrap_spawn(
        policy.sandbox(),
        workdir,
        "sh",
        &["-c".into(), args.command.clone()],
    )?;
    let mut cmd = Command::new(prog);
    cmd.args(&argv)
        .current_dir(workdir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // Own process group → timeout can kill `sh`'s whole subprocess tree
    // (builds, servers, sleeps), not just the shell.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().context("spawn shell")?;

    // Drain pipes on threads — a child that fills the OS pipe buffer blocks
    // on write and never exits, so reading only after try_wait would stall
    // every high-output command until the timeout.
    let out_rd = child
        .stdout
        .take()
        .map(|s| drain_stream(s, MAX_SHELL_STREAM_BYTES));
    let err_rd = child
        .stderr
        .take()
        .map(|s| drain_stream(s, MAX_SHELL_STREAM_BYTES));

    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().context("wait command")? {
            break status;
        }
        if cancel.is_some_and(|c| *c.borrow()) {
            kill_process_tree(&mut child);
            bail!("command interrupted");
        }
        if started.elapsed() > Duration::from_secs(timeout) {
            kill_process_tree(&mut child);
            bail!("command timed out after {timeout}s");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let (out, out_trunc) = out_rd
        .map(|h| h.join().unwrap_or_default())
        .unwrap_or_default();
    let (err, err_trunc) = err_rd
        .map(|h| h.join().unwrap_or_default())
        .unwrap_or_default();
    let out = strip_ansi(&String::from_utf8_lossy(&out));
    let err = strip_ansi(&String::from_utf8_lossy(&err));

    let mut body = format!(
        "exit={}\n--- stdout ---\n{}",
        status.code().unwrap_or(-1),
        out.trim_end(),
    );
    if out_trunc {
        body.push_str(&format!(
            "\n[stdout truncated at {MAX_SHELL_STREAM_BYTES} bytes]"
        ));
    }
    body.push_str(&format!("\n--- stderr ---\n{}", err.trim_end()));
    if err_trunc {
        body.push_str(&format!(
            "\n[stderr truncated at {MAX_SHELL_STREAM_BYTES} bytes]"
        ));
    }
    // Under confinement, an EPERM-style failure gets no sandbox context — the
    // child just sees a denied syscall. Hint when output carries the denial
    // signature so the fix (`writable` root / `.on = false`) is discoverable.
    if !status.success()
        && policy.sandbox().on
        && ["Operation not permitted", "Permission denied", "deny("]
            .iter()
            .any(|sig| out.contains(sig) || err.contains(sig))
    {
        body.push_str(
            "\n[note: [sandbox] confinement is on — if this was a write outside workdir/tmp/`writable` roots, the sandbox denied it ([sandbox].writable widens; on = false disables)]",
        );
    }
    Ok(body)
}

/// Like `run_command`, plus **session cwd persistence**: the command starts in
/// the last captured `$PWD` (or workdir on first call) and its final `$PWD`
/// becomes the next call's start — a `cd` survives across `run_command` calls.
/// Fmt/heal hooks deliberately use `run_command` (no persistence): a `cd` in a
/// hook must not move the model's session.
///
/// Capture goes through a file under `.freeloop/` — not an stdout marker: the
/// 64 KiB stream cap keeps the *first* bytes, so a trailing marker would be
/// silently dropped on big output. `.freeloop/` is writable under both sandbox
/// backends (workdir root).
pub fn run_command_session(
    workdir: &Path,
    args: RunCommandArgs,
    policy: &ShellPolicy,
    bypass_allowlist: bool,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
) -> Result<String> {
    // Validate the ORIGINAL command text — deny/allowlist on the wrapped
    // command would see `cd '/x' && <cmd>` and fail every prefix check.
    if let Some(reason) = shell_deny::deny_reason(&args.command) {
        bail!("command denied ({reason}): {}", args.command.trim());
    }
    if !bypass_allowlist && !policy.is_allowed(&args.command) {
        bail!(
            "command blocked by shell allowlist (configure [shell].allowlist in ~/.config/freeloop/config.toml): {}",
            args.command.trim()
        );
    }
    let cell = policy.session_cwd();
    let saved = cell.lock().unwrap().clone();
    let capture = workdir.join(format!(
        ".freeloop/.run-cwd-{}-{}",
        std::process::id(),
        CWD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_file(&capture);
    let cmd = match &saved {
        Some(dir) => format!(
            "cd {} && {} ; __rc=$?; printf %s \"$PWD\" > {} ; exit $__rc",
            shell_quote(&dir.to_string_lossy()),
            args.command,
            shell_quote(&capture.to_string_lossy())
        ),
        None => format!(
            "{} ; __rc=$?; printf %s \"$PWD\" > {} ; exit $__rc",
            args.command,
            shell_quote(&capture.to_string_lossy())
        ),
    };
    let _ = std::fs::create_dir_all(capture.parent().unwrap_or(workdir));
    let out = run_command(
        workdir,
        RunCommandArgs {
            command: cmd,
            timeout_secs: args.timeout_secs,
        },
        policy,
        true, // validation ran on the original text above; the spawn is wrapped
        cancel,
    );
    // The capture file is written inside the workdir by shell text the
    // command can influence — cap the read (PATH_MAX scale is generous).
    if let Some(cwd) = super::read_to_string_capped(&capture, 8 * 1024) {
        let cwd = std::path::PathBuf::from(cwd.trim());
        if cwd.is_dir() {
            *cell.lock().unwrap() = Some(cwd);
        }
    }
    let _ = std::fs::remove_file(&capture);
    out
}

static CWD_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Drain a child pipe on a reader thread, retaining at most `max` bytes —
/// data past the cap is **still consumed** so the child never blocks on a
/// full pipe (it would otherwise stall until the timeout).
pub(crate) fn drain_stream(
    mut r: impl std::io::Read + Send + 'static,
    max: usize,
) -> std::thread::JoinHandle<(Vec<u8>, bool)> {
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut tmp = [0u8; 8192];
        let mut truncated = false;
        loop {
            match r.read(&mut tmp) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = max.saturating_sub(kept.len());
                    if room > 0 {
                        kept.extend_from_slice(&tmp[..n.min(room)]);
                    }
                    truncated |= kept.len() >= max;
                }
            }
        }
        (kept, truncated)
    })
}

/// Kill a timed-out command and **reap** it. `kill()` alone signals the
/// shell and leaves an un-waited zombie; and without a group kill the
/// shell's children (sleep/build/server) keep running orphaned.
pub(crate) fn kill_process_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    kill_process_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// `kill -KILL -- -pgid` — child leads its own group (`process_group(0)` at
/// spawn), so the negative pid targets the whole tree. POSIX requires `--`
/// before a negative pid operand; failure is ignored by callers that also
/// signal the direct child.
#[cfg(unix)]
pub(crate) fn kill_process_group(pgid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pgid}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Render possibly-hostile text on a single-line surface (approval prompt,
/// status bar): control bytes become visible `\xNN` escapes instead of
/// reaching the terminal — CSI/OSC injection is stripped of its `ESC`, and a
/// `\n` can no longer forge extra rows. Clean strings pass through verbatim.
pub(crate) fn escape_controls(s: &str) -> String {
    if !s.chars().any(char::is_control) {
        return s.to_string();
    }
    s.chars().flat_map(char::escape_default).collect()
}

/// Strip ANSI escape sequences (CSI `ESC[…final`, OSC `ESC]…BEL`/`ESC\`,
/// two-char `ESC x`) — command output stays clean for API tokens and the
/// transcript, which can't render escapes anyway.
pub(crate) fn strip_ansi(s: &str) -> String {
    if !s.contains('\u{1b}') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                let mut prev_esc = false;
                for c in chars.by_ref() {
                    if c == '\u{7}' || (prev_esc && c == '\\') {
                        break;
                    }
                    prev_esc = c == '\u{1b}';
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi_from_csi_osc_and_two_char() {
        assert_eq!(strip_ansi("plain"), "plain");
        assert_eq!(strip_ansi("\u{1b}[32mok\u{1b}[0m!"), "ok!");
        assert_eq!(strip_ansi("a\u{1b}[1;31mred\u{1b}[m b"), "ared b");
        assert_eq!(strip_ansi("x\u{1b}[2Jy"), "xy"); // clear-screen CSI
        assert_eq!(strip_ansi("t\u{1b}]0;title\u{7}z"), "tz"); // OSC…BEL
    }

    /// Single-line surfaces (approval prompt, status bar) must never emit a
    /// control byte — `\x1b` would inject CSI/OSC, `\n` would forge rows.
    /// Controls render visibly instead of being silently dropped.
    #[test]
    fn escape_controls_shows_but_never_emits() {
        assert_eq!(escape_controls("cargo build"), "cargo build");
        assert_eq!(escape_controls("it's.rs"), "it's.rs");
        assert_eq!(escape_controls("a\u{1b}[2Jb"), "a\\u{1b}[2Jb");
        assert_eq!(
            escape_controls("rm x\nrm y"),
            "rm x\\nrm y",
            "newline stays visible, cannot forge a second row"
        );
        assert!(!escape_controls("a\tb\u{1b}c").contains('\u{1b}'));
        assert_eq!(strip_ansi("t\u{1b}]8;;u\u{1b}\\z"), "tz"); // OSC…ESC-backslash
        // Range and terminator endpoints (mutation-testing pins):
        // '@' and '~' are the CSI final-byte range endpoints — a bound shifted
        // by one only changes behavior at the edges.
        assert_eq!(strip_ansi("\u{1b}[@x"), "x");
        assert_eq!(strip_ansi("\u{1b}[3~y"), "y");
        // ESC *not* followed by '\' must not terminate an OSC — `&&` → `||`
        // survives any ESC\ test (same break point); only a sequence after the
        // ESC distinguishes: a CSI opening inside a malformed OSC must stay
        // swallowed, not be resurrected by the outer parser.
        assert_eq!(strip_ansi("t\u{1b}]8;;u\u{1b}[3mz"), "t"); // malformed OSC: CSI inside stays swallowed
        assert_eq!(strip_ansi("p\u{1b}cq"), "pq"); // two-char ESC c
        assert_eq!(strip_ansi("end\u{1b}"), "end"); // trailing lone ESC
    }

    #[test]
    fn caps_noisy_stdout() {
        let dir = std::env::temp_dir();
        let args = RunCommandArgs {
            command: "python3 -c \"print('x' * 200_000)\"".into(),
            timeout_secs: Some(30),
        };
        let policy = ShellPolicy::default();
        let out = run_command(&dir, args, &policy, false, None);
        match out {
            Ok(s) => assert!(s.len() < 200_000),
            Err(_) => {
                // python3 may be missing in CI — skip assert
            }
        }
    }

    /// Output > OS pipe buffer must return promptly — reading only after
    /// exit deadlocks the child on a full pipe until the timeout.
    #[test]
    fn high_output_command_returns_without_timeout() {
        let dir = std::env::temp_dir();
        let args = RunCommandArgs {
            command: "seq 100000".into(), // ~590 KiB ≫ 64 KiB pipe buffer
            timeout_secs: Some(10),
        };
        let policy = ShellPolicy::default();
        let t = std::time::Instant::now();
        let out = run_command(&dir, args, &policy, true, None).unwrap();
        assert!(
            t.elapsed() < Duration::from_secs(8),
            "blocked on full pipe for {:?}",
            t.elapsed()
        );
        assert!(out.contains("[stdout truncated at"), "out: {out:.200}");
    }

    /// Interrupting a running command must kill it promptly — the cancel
    /// receiver is checked on each poll iteration.
    #[test]
    fn cancel_stops_running_command() {
        let dir = std::env::temp_dir();
        let (tx, rx) = tokio::sync::watch::channel(false);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let _ = tx.send(true);
        });
        let args = RunCommandArgs {
            command: "sleep 30".into(),
            timeout_secs: Some(60),
        };
        let policy = ShellPolicy::default();
        let t = std::time::Instant::now();
        let err = run_command(&dir, args, &policy, true, Some(&rx)).unwrap_err();
        assert!(err.to_string().contains("interrupted"), "{err:#}");
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "took {:?}",
            t.elapsed()
        );
    }

    /// A timed-out command must kill its whole process group — a `sleep`
    /// grandchild can't survive to write its marker — and the shell must be
    /// reaped (no zombie), observable via `kill -0` failing after return.
    #[cfg(unix)]
    #[test]
    fn timeout_kills_process_group_and_reaps() {
        let dir = std::env::temp_dir().join(format!("freeloop-shell-{}", std::process::id()));
        let marker = dir.join("marker");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let args = RunCommandArgs {
            // Grandchild must outlive the timeout — a 1s touch race falsely passes.
            command: format!("(sleep 30; touch {}) & sleep 30", marker.display()),
            timeout_secs: Some(1),
        };
        let policy = ShellPolicy::default();
        let err = run_command(&dir, args, &policy, true, None).unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err:#}");
        // Group-killed grandchild never writes the marker.
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!marker.exists(), "sleep grandchild survived group kill");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A sandboxed command dying on a denied write must name the cause — the
    /// raw EPERM alone sends the model/user hunting in the wrong place.
    #[cfg(target_os = "macos")]
    #[test]
    fn sandbox_denied_write_hints_at_confinement() {
        let dir = std::env::temp_dir().join(format!("freeloop-hint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut policy = ShellPolicy::default();
        policy.set_sandbox(crate::tools::sandbox::SandboxCfg {
            on: true,
            ..Default::default()
        });
        // `touch` into a denied path exits non-zero with EPERM on stderr.
        let out = run_command(
            &dir,
            RunCommandArgs {
                command: "touch /var/empty/sbx-x".into(),
                timeout_secs: Some(10),
            },
            &policy,
            true,
            None,
        )
        .unwrap();
        assert!(
            out.contains("[note: [sandbox] confinement is on"),
            "denied write must hint at confinement: {out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `cd` in one `run_command_session` call must land the *next* call in
    /// that directory — the model expects shell state to persist.
    #[test]
    fn session_cwd_persists_across_calls() {
        let dir = std::env::temp_dir().join(format!("freeloop-cwd-{}", std::process::id()));
        let sub = dir.join("sub");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&sub).unwrap();
        let policy = ShellPolicy::default();
        let mk = |command: &str| RunCommandArgs {
            command: command.into(),
            timeout_secs: Some(10),
        };
        run_command_session(&dir, mk("cd sub"), &policy, true, None).unwrap();
        let out = run_command_session(&dir, mk("pwd"), &policy, true, None).unwrap();
        assert!(out.contains("sub"), "next call did not inherit cwd: {out}");
        // reset detaches the shared cell — back to workdir
        let mut p2 = policy.clone();
        p2.reset_session_cwd();
        let out = run_command_session(&dir, mk("pwd"), &p2, true, None).unwrap();
        assert!(!out.contains("/sub"), "reset cwd still in subdir: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Policy clones share the cwd cell — `Agent`'s clone of
    /// `cfg.shell_policy` sees the same session state.
    #[test]
    fn session_cwd_shared_across_clones() {
        let dir = std::env::temp_dir().join(format!("freeloop-cwd2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let policy = ShellPolicy::default();
        let args = RunCommandArgs {
            command: "pwd".into(),
            timeout_secs: Some(10),
        };
        run_command_session(&dir, args, &policy, true, None).unwrap();
        let clone = policy.clone();
        assert_eq!(
            *clone.session_cwd().lock().unwrap(),
            Some(dir.canonicalize().unwrap()),
            "clone must share the session cwd cell"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A failing `cd` must not corrupt the session — next call still works.
    #[test]
    fn session_cwd_survives_failed_cd() {
        let dir = std::env::temp_dir().join(format!("freeloop-cwd3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let policy = ShellPolicy::default();
        let mk = |command: &str| RunCommandArgs {
            command: command.into(),
            timeout_secs: Some(10),
        };
        // `cd missing && true` fails → printf still writes the pre-cd dir
        let _ = run_command_session(&dir, mk("cd /nonexistent-x && pwd"), &policy, true, None);
        let out = run_command_session(&dir, mk("pwd"), &policy, true, None).unwrap();
        assert!(out.contains("exit=0"), "recovery call failed: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
