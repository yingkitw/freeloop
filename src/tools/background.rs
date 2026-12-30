//! Process-local background shell tasks carried over from code-cli in a lean
//! form. Tasks are managed by the agent process: output is capped, cancellation
//! kills the process group, and `BackgroundCleanup` terminates leftovers when
//! the binary exits normally.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::shell_policy::ShellPolicy;
use super::{shell_deny, truncate_bytes};

const MAX_TASKS: usize = 32;
const MAX_STREAM_BYTES: usize = 64 * 1024;
const OUTPUT_PREVIEW: usize = 8 * 1024;

#[derive(Deserialize)]
pub struct BackgroundArgs {
    pub op: String,
    pub command: Option<String>,
    pub id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Status {
    Running,
    Exited(i32),
    WaitFailed(String),
    Cancelled,
}

impl Status {
    fn label(&self) -> String {
        match self {
            Status::Running => "running".into(),
            Status::Exited(code) => format!("exited({code})"),
            Status::WaitFailed(e) => format!("wait failed: {e}"),
            Status::Cancelled => "cancelled".into(),
        }
    }

    fn active(&self) -> bool {
        matches!(self, Status::Running)
    }
}

#[derive(Default)]
struct TaskState {
    status: Option<Status>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stdout_truncated: bool,
    stderr_truncated: bool,
}

struct Task {
    id: String,
    command: String,
    cwd: PathBuf,
    pid: u32,
    started: std::time::Instant,
    state: Arc<Mutex<TaskState>>,
}

fn registry() -> &'static Mutex<HashMap<String, Arc<Task>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, Arc<Task>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drop guard installed by the binary entrypoint — normal exits cancel any
/// task the agent started. A hard abort/panic=abort cannot run this, which is
/// why tasks are documented as process-local rather than daemonized.
pub struct BackgroundCleanup;

impl Drop for BackgroundCleanup {
    fn drop(&mut self) {
        kill_all();
    }
}

pub fn run(
    workdir: &Path,
    args: BackgroundArgs,
    policy: &ShellPolicy,
    bypass_allowlist: bool,
) -> Result<String> {
    match args.op.as_str() {
        "start" | "run" => start(workdir, args, policy, bypass_allowlist),
        "list" => list(),
        "status" => show(args, false),
        "output" => show(args, true),
        "cancel" | "stop" | "kill" => cancel(args),
        other => bail!("op must be start, list, status, output, or cancel (got {other})"),
    }
}

fn start(
    workdir: &Path,
    args: BackgroundArgs,
    policy: &ShellPolicy,
    bypass_allowlist: bool,
) -> Result<String> {
    let command = args
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("start needs a non-empty command")?;
    if let Some(reason) = shell_deny::deny_reason(command) {
        bail!("command denied ({reason}): {command}");
    }
    if !bypass_allowlist && !policy.is_allowed(command) {
        bail!(
            "command blocked by shell allowlist (configure [shell].allowlist in ~/.config/freeloop/config.toml): {command}"
        );
    }
    prune_finished();
    {
        let tasks = registry().lock().unwrap();
        if tasks.len() >= MAX_TASKS {
            bail!("background task limit reached ({MAX_TASKS}) — cancel or wait for some tasks");
        }
    }

    let cwd = policy
        .session_cwd()
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| workdir.to_path_buf());
    let (prog, argv) = super::sandbox::wrap_spawn(
        policy.sandbox(),
        workdir,
        "sh",
        &["-c".into(), command.to_string()],
    )?;
    let mut cmd = Command::new(prog);
    cmd.args(&argv)
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().context("spawn background command")?;
    let pid = child.id();
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id = format!("bg-{pid:x}-{seq:x}");
    let state = Arc::new(Mutex::new(TaskState {
        status: Some(Status::Running),
        ..TaskState::default()
    }));

    if let Some(stdout) = child.stdout.take() {
        drain_pipe(stdout, state.clone(), true);
    }
    if let Some(stderr) = child.stderr.take() {
        drain_pipe(stderr, state.clone(), false);
    }
    let wait_state = state.clone();
    std::thread::spawn(move || {
        let status = match child.wait() {
            Ok(s) => Status::Exited(s.code().unwrap_or(-1)),
            Err(e) => Status::WaitFailed(e.to_string()),
        };
        let mut state = wait_state.lock().unwrap();
        if matches!(state.status, Some(Status::Running)) {
            state.status = Some(status);
        }
    });

    let task = Arc::new(Task {
        id: id.clone(),
        command: command.to_string(),
        cwd,
        pid,
        started: std::time::Instant::now(),
        state,
    });
    registry().lock().unwrap().insert(id.clone(), task);
    Ok(format!(
        "background task started: {id}\ncommand: {command}\nuse background_task {{\"op\":\"output\",\"id\":\"{id}\"}} or cancel with op=cancel"
    ))
}

static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn drain_pipe(mut pipe: impl Read + Send + 'static, state: Arc<Mutex<TaskState>>, stdout: bool) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut state = state.lock().unwrap();
                    if stdout {
                        let room = MAX_STREAM_BYTES.saturating_sub(state.stdout.len());
                        if room > 0 {
                            state.stdout.extend_from_slice(&buf[..n.min(room)]);
                        }
                        state.stdout_truncated |= state.stdout.len() >= MAX_STREAM_BYTES;
                    } else {
                        let room = MAX_STREAM_BYTES.saturating_sub(state.stderr.len());
                        if room > 0 {
                            state.stderr.extend_from_slice(&buf[..n.min(room)]);
                        }
                        state.stderr_truncated |= state.stderr.len() >= MAX_STREAM_BYTES;
                    }
                }
            }
        }
    });
}

fn prune_finished() {
    let mut tasks = registry().lock().unwrap();
    if tasks.len() < MAX_TASKS {
        return;
    }
    let finished: Vec<String> = tasks
        .iter()
        .filter(|(_, t)| !status_of(t).active())
        .map(|(id, _)| id.clone())
        .collect();
    for id in finished {
        tasks.remove(&id);
    }
}

fn status_of(task: &Task) -> Status {
    task.state
        .lock()
        .unwrap()
        .status
        .clone()
        .unwrap_or(Status::Running)
}

fn list() -> Result<String> {
    let tasks = registry().lock().unwrap();
    if tasks.is_empty() {
        return Ok("no background tasks".into());
    }
    let mut rows: Vec<&Arc<Task>> = tasks.values().collect();
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    let mut out = String::from("background tasks:");
    for task in rows {
        let status = status_of(task);
        out.push_str(&format!(
            "\n  {} · {} · {}s · {}\n    {}",
            task.id,
            status.label(),
            task.started.elapsed().as_secs(),
            task.cwd.display(),
            task.command
        ));
    }
    Ok(out)
}

fn find(id_or_prefix: &str) -> Result<Arc<Task>> {
    let tasks = registry().lock().unwrap();
    if let Some(task) = tasks.get(id_or_prefix) {
        return Ok(task.clone());
    }
    let matches: Vec<Arc<Task>> = tasks
        .values()
        .filter(|t| t.id.starts_with(id_or_prefix))
        .cloned()
        .collect();
    match matches.len() {
        0 => bail!("no background task matching {id_or_prefix}"),
        1 => Ok(matches[0].clone()),
        _ => bail!("background task id prefix {id_or_prefix} is ambiguous"),
    }
}

fn show(args: BackgroundArgs, output: bool) -> Result<String> {
    let id = args.id.as_deref().context("status/output needs id")?;
    let task = find(id)?;
    let state = task.state.lock().unwrap();
    let status = state.status.clone().unwrap_or(Status::Running);
    let mut out = format!(
        "{} · {} · {}s\ncommand: {}\ncwd: {}",
        task.id,
        status.label(),
        task.started.elapsed().as_secs(),
        task.command,
        task.cwd.display()
    );
    if output {
        let stdout = String::from_utf8_lossy(&state.stdout);
        let stderr = String::from_utf8_lossy(&state.stderr);
        out.push_str(&format!(
            "\n--- stdout ---\n{}",
            truncate_bytes(stdout.trim_end(), OUTPUT_PREVIEW)
        ));
        if state.stdout_truncated {
            out.push_str("\n[stdout truncated]");
        }
        out.push_str(&format!(
            "\n--- stderr ---\n{}",
            truncate_bytes(stderr.trim_end(), OUTPUT_PREVIEW)
        ));
        if state.stderr_truncated {
            out.push_str("\n[stderr truncated]");
        }
    }
    Ok(out)
}

fn cancel(args: BackgroundArgs) -> Result<String> {
    let id = args.id.as_deref().context("cancel needs id")?;
    let task = find(id)?;
    cancel_task(&task);
    Ok(format!("background task cancelled: {}", task.id))
}

fn cancel_task(task: &Task) {
    // Mark first: the wait thread can reap a killed child before a post-kill
    // status update runs, which would erase the user-visible cancellation.
    {
        let mut state = task.state.lock().unwrap();
        if matches!(state.status, Some(Status::Running)) {
            state.status = Some(Status::Cancelled);
        }
    }
    #[cfg(unix)]
    super::shell::kill_process_group(task.pid);
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &task.pid.to_string(), "/T", "/F"])
            .status();
    }
}

fn kill_all() {
    let tasks: Vec<Arc<Task>> = registry().lock().unwrap().values().cloned().collect();
    for task in tasks {
        if status_of(&task).active() {
            cancel_task(&task);
        }
    }
}

/// Is this a pure inspection operation? Plan mode may read the task table,
/// but starting or cancelling processes stays denied with other shell execution.
pub(crate) fn read_only_operation(args: &str) -> bool {
    serde_json::from_str::<BackgroundArgs>(args)
        .ok()
        .is_some_and(|parsed| matches!(parsed.op.as_str(), "list" | "status" | "output"))
}

/// Shell-command text gated for approval, if this operation starts a process.
pub(crate) fn command_for_approval(name: &str, args: &str) -> Option<String> {
    if name == "run_command" {
        return serde_json::from_str::<super::RunCommandArgs>(args)
            .ok()
            .map(|a| a.command);
    }
    if name != "background_task" {
        return None;
    }
    let parsed = serde_json::from_str::<BackgroundArgs>(args).ok()?;
    if matches!(parsed.op.as_str(), "start" | "run") {
        parsed.command
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn wait_finished(id: &str) -> Status {
        let task = find(id).unwrap();
        // Full-suite runs parallelize hundreds of tests; a trivial shell can
        // still wait seconds for a process slot on a loaded machine.
        for _ in 0..200 {
            let status = status_of(&task);
            if !status.active() {
                return status;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("task {id} did not finish");
    }

    fn extract_id(started: &str) -> &str {
        started
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("background task started: "))
            .unwrap()
    }

    #[test]
    fn start_status_output_lifecycle() {
        let dir = std::env::temp_dir();
        let started = start(
            &dir,
            BackgroundArgs {
                op: "start".into(),
                command: Some("printf 'hello bg'; printf 'warn' >&2".into()),
                id: None,
            },
            &ShellPolicy::default(),
            false,
        )
        .unwrap();
        let id = extract_id(&started).to_string();
        assert!(matches!(wait_finished(&id), Status::Exited(0)));
        let out = show(
            BackgroundArgs {
                op: "output".into(),
                command: None,
                id: Some(id.clone()),
            },
            true,
        )
        .unwrap();
        assert!(out.contains("hello bg"), "{out}");
        // The drain threads can lag the waiter briefly; poll for stderr.
        let mut saw_warn = out.contains("warn");
        for _ in 0..20 {
            if saw_warn {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            saw_warn = show(
                BackgroundArgs {
                    op: "output".into(),
                    command: None,
                    id: Some(id.clone()),
                },
                true,
            )
            .unwrap()
            .contains("warn");
        }
        assert!(saw_warn);
        cancel(BackgroundArgs {
            op: "cancel".into(),
            command: None,
            id: Some(id),
        })
        .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cancel_stops_long_running_task() {
        let started = start(
            &std::env::temp_dir(),
            BackgroundArgs {
                op: "start".into(),
                command: Some("sleep 30".into()),
                id: None,
            },
            &ShellPolicy::default(),
            false,
        )
        .unwrap();
        let id = extract_id(&started).to_string();
        cancel(BackgroundArgs {
            op: "cancel".into(),
            command: None,
            id: Some(id.clone()),
        })
        .unwrap();
        let status = status_of(&find(&id).unwrap());
        assert!(
            status == Status::Cancelled || matches!(status, Status::Exited(code) if code < 0),
            "cancel should win the race or the killed process should exit by signal: {status:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cancel_prevents_a_delayed_marker_write() {
        let marker =
            std::env::temp_dir().join(format!("freeloop-bg-cancel-marker-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let started = start(
            &std::env::temp_dir(),
            BackgroundArgs {
                op: "start".into(),
                command: Some(format!("sleep 1; touch {}", marker.display())),
                id: None,
            },
            &ShellPolicy::default(),
            false,
        )
        .unwrap();
        let id = extract_id(&started).to_string();
        cancel(BackgroundArgs {
            op: "cancel".into(),
            command: None,
            id: Some(id),
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(1300));
        assert!(
            !marker.exists(),
            "cancelled background command survived and wrote its marker"
        );
    }

    #[test]
    fn start_uses_shell_deny_and_allowlist() {
        let denied = start(
            &std::env::temp_dir(),
            BackgroundArgs {
                op: "start".into(),
                command: Some("rm -rf /".into()),
                id: None,
            },
            &ShellPolicy::default(),
            false,
        );
        assert!(denied.unwrap_err().to_string().contains("denied"));
        let policy = ShellPolicy::new(vec!["cargo ".into()], false);
        let blocked = start(
            &std::env::temp_dir(),
            BackgroundArgs {
                op: "start".into(),
                command: Some("echo no".into()),
                id: None,
            },
            &policy,
            false,
        );
        assert!(blocked.unwrap_err().to_string().contains("allowlist"));
    }

    #[test]
    fn approval_command_only_for_start_operations() {
        assert_eq!(
            command_for_approval(
                "background_task",
                r#"{"op":"start","command":"make serve"}"#
            )
            .as_deref(),
            Some("make serve")
        );
        assert!(command_for_approval("background_task", r#"{"op":"list"}"#).is_none());
        assert!(read_only_operation(r#"{"op":"list"}"#));
        assert!(read_only_operation(r#"{"op":"output","id":"bg-1"}"#));
        assert!(!read_only_operation(r#"{"op":"cancel","id":"bg-1"}"#));
        assert!(!read_only_operation(
            r#"{"op":"start","command":"make serve"}"#
        ));
        assert_eq!(
            command_for_approval("run_command", r#"{"command":"ls"}"#).as_deref(),
            Some("ls")
        );
    }
}
