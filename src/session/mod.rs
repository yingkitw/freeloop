mod export;
mod undo;

pub use export::{export_ui, export_ui_markdown};
pub use undo::{collect_file_diffs, paths_from_last_turn, undo_last_turn};

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::OnceLock;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::agent::{Agent, TokenStats};
use crate::chat::{ApiMessage, UiMessage, UiRole};
use crate::paths::freeloop_sessions_dir;

const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionFile {
    pub version: u32,
    pub workdir: PathBuf,
    pub api_history: Vec<ApiMessage>,
    pub ui_history: Vec<UiMessage>,
    #[serde(default)]
    pub token_stats: TokenStats,
    /// Tails detached by `/rewind` — swap-restoreable via `/branch`.
    /// `default` keeps v1 files loadable and old readers forward-compatible.
    #[serde(default)]
    pub branches: Vec<crate::chat::TurnBranch>,
    /// Rolling digest of turns dropped by stored compaction — persisted so a
    /// resumed session keeps the same task memory. `default` = v1 files.
    #[serde(default)]
    pub digest_facts: Vec<String>,
    /// Workdir-relative rule files already injected on demand (nested
    /// `AGENTS.md`/`CLAUDE.md`) — persisted so a resumed session doesn't
    /// re-inject. `default` = older files.
    #[serde(default)]
    pub nested_rules_seen: Vec<String>,
}

pub fn sessions_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = test_sessions_dir() {
        return dir;
    }
    freeloop_sessions_dir()
}

/// Lib tests run in-process with the real `$HOME`, and the TUI save paths
/// (`session::save`, driven by slash tests like `/rewind`/`/export`) write
/// here — without this override every such test leaks a session file into
/// the developer's real sessions dir. Self-initializing per-process temp
/// root: hash-keyed per workdir, so parallel tests never collide. Prod
/// builds are untouched (`#[cfg(test)]`).
#[cfg(test)]
fn test_sessions_dir() -> Option<PathBuf> {
    static TEST_DIR: OnceLock<PathBuf> = OnceLock::new();
    Some(
        TEST_DIR
            .get_or_init(|| {
                let d = std::env::temp_dir()
                    .join(format!("freeloop-lib-test-sessions-{}", std::process::id()));
                let _ = std::fs::create_dir_all(&d);
                d
            })
            .clone(),
    )
}

pub fn session_path(workdir: &Path) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    workdir.hash(&mut hasher);
    let id = format!("{:016x}", hasher.finish());
    sessions_dir().join(format!("{id}.json"))
}

/// Lifetime lease — `<hash>.lease` beside the session file, holding the
/// owner's pid. Two live freeloop processes on one workdir interleave
/// whole-file saves (last writer wins) and silently drop each other's turns;
/// the lease makes the second instance's arrival **visible**, it does not
/// block (deliberate parallel use — e.g. a second terminal on the same repo
/// — stays possible). Staleness is self-healing: a dead pid's lease (crash,
/// kill -9) is replaced on the next acquire, so nothing needs cleanup on
/// exit. pid recycling can warn falsely; rare and warning-only. Best-effort:
/// I/O errors never fail the session load.
pub(crate) fn acquire_lease(workdir: &Path) -> Option<String> {
    let path = session_path(workdir).with_extension("lease");
    if let Ok(existing) = fs::read_to_string(&path)
        && let Ok(pid) = existing.trim().parse::<u32>()
        && pid != std::process::id()
        && pid_alive(pid)
    {
        return Some(format!(
            "another freeloop instance (pid {pid}) owns this workdir's session — parallel saves overwrite each other's turns"
        ));
    }
    let _ = fs::write(&path, format!("{}\n", std::process::id()));
    None
}

/// `kill -0` liveness probe (a spawn, not a libc dependency — same idiom as
/// `kill_process_group`). Conservative `true` when the probe itself fails.
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(true)
}

pub fn load(workdir: &Path) -> Result<Option<SessionFile>> {
    load_file(&session_path(workdir), workdir)
}

fn load_file(path: &Path, workdir: &Path) -> Result<Option<SessionFile>> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let file: SessionFile = serde_json::from_str(&text).context("parse session json")?;
    if file.version != FORMAT_VERSION {
        return Ok(None);
    }
    let current = workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf());
    let saved = file.workdir.canonicalize().unwrap_or(file.workdir.clone());
    if saved != current {
        return Ok(None);
    }
    if file.api_history.is_empty() {
        return Ok(None);
    }
    Ok(Some(file))
}

pub fn save(agent: &Agent, workdir: &Path) -> Result<()> {
    save_to(agent, workdir, &session_path(workdir))
}

fn save_to(agent: &Agent, workdir: &Path, path: &Path) -> Result<()> {
    if !agent.is_persistable() {
        return Ok(());
    }
    let dir = path.parent().context("session path has no parent")?;
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let file = SessionFile {
        version: FORMAT_VERSION,
        workdir: workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf()),
        api_history: agent.export_api_history(),
        ui_history: conversation_ui_history(agent.export_ui_history()),
        token_stats: agent.token_summary().stats,
        branches: agent.branches().to_vec(),
        digest_facts: agent.digest_facts().to_vec(),
        nested_rules_seen: agent.nested_rules_seen.clone(),
    };
    let json = serde_json::to_string_pretty(&file).context("serialize session")?;
    // Temp file + same-dir rename: a crash leaves old or new, never half JSON.
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("rename {}", path.display()))?;
    Ok(())
}

/// UI messages that belong in a resumed chat (excludes ephemeral `[sys]` lines).
pub fn conversation_ui_history(ui: Vec<UiMessage>) -> Vec<UiMessage> {
    ui.into_iter()
        .filter(|m| m.role != UiRole::System)
        .collect()
}

pub fn remove(workdir: &Path) -> Result<()> {
    remove_file(&session_path(workdir))
}

/// Checkpoint the current session as a named fork (`<hash>-<slug>.json`).
/// The fork file is untouched by later auto-saves; `/resume <slug>` restores
/// it over the canonical session. Returns the fork filename.
pub fn fork(agent: &Agent, workdir: &Path, name: &str) -> Result<String> {
    fork_in(&sessions_dir(), agent, workdir, name)
}

fn fork_in(dir: &Path, agent: &Agent, workdir: &Path, name: &str) -> Result<String> {
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(24)
        .collect();
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "fork" } else { slug };
    let stem = session_path(workdir)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let file_name = format!("{stem}-{slug}.json");
    save_to(agent, workdir, &dir.join(&file_name))?;
    Ok(file_name)
}

/// All session files across workdirs, newest first.
pub fn list() -> Vec<SessionMeta> {
    list_in(&sessions_dir())
}

/// One sessions-file entry for `/resume`.
pub struct SessionMeta {
    pub file_name: String,
    pub workdir: PathBuf,
    pub user_turns: usize,
}

fn list_in(dir: &Path) -> Vec<SessionMeta> {
    #[derive(Deserialize)]
    struct Meta {
        workdir: PathBuf,
        #[serde(default)]
        api_history: Vec<serde_json::Value>,
    }
    let mut rows: Vec<(std::time::SystemTime, SessionMeta)> = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<Meta>(&text) else {
            continue;
        };
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        rows.push((
            mtime,
            SessionMeta {
                file_name: entry.file_name().to_string_lossy().into_owned(),
                workdir: meta.workdir,
                user_turns: meta
                    .api_history
                    .iter()
                    .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
                    .count(),
            },
        ));
    }
    rows.sort_by_key(|b| std::cmp::Reverse(b.0));
    rows.into_iter().map(|(_, m)| m).collect()
}

/// Load a session file by plain filename for `/resume <name>` — bypasses the
/// workdir-keyed path lookup; only the file's own version field is checked.
pub fn load_named(file_name: &str) -> Result<Option<SessionFile>> {
    load_named_in(&sessions_dir(), file_name)
}

fn load_named_in(dir: &Path, file_name: &str) -> Result<Option<SessionFile>> {
    if file_name.contains(['/', '\\']) || file_name == ".." {
        return Ok(None);
    }
    let path = dir.join(file_name);
    if !path.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let file: SessionFile = serde_json::from_str(&text).context("parse session json")?;
    if file.version != FORMAT_VERSION {
        return Ok(None);
    }
    Ok(Some(file))
}

fn remove_file(path: &Path) -> Result<()> {
    if path.is_file() {
        fs::remove_file(path).with_context(|| format!("remove {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;

    #[test]
    fn stable_session_path_for_same_workdir() {
        let a = session_path(Path::new("/tmp/myproject"));
        let b = session_path(Path::new("/tmp/myproject"));
        assert_eq!(a, b);
    }

    #[test]
    fn lease_warns_on_live_other_pid_and_takes_over_stale() {
        // Unique workdir tag → unique hash → isolated lease file.
        let wd = temp_dir().join(format!("freeloop-lease-{}", std::process::id()));
        let _ = fs::remove_dir_all(&wd);
        fs::create_dir_all(&wd).unwrap();
        let lease = session_path(&wd).with_extension("lease");

        // A live foreign pid warns (spawn `sleep` and keep the handle so the
        // pid stays alive for the kill -0 probe).
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("spawn sleep for a live foreign pid");
        fs::write(&lease, format!("{}\n", child.id())).unwrap();
        let warning = acquire_lease(&wd).expect("live foreign pid must warn");
        assert!(warning.contains(&child.id().to_string()), "{warning}");
        // Still live on a second acquire — the warning persists until the
        // other instance actually goes away (we do not take over a live one).
        assert!(acquire_lease(&wd).is_some());

        // Self-pid is never warned about (re-acquiring our own lease is the
        // normal restart path).
        let _ = child.kill();
        child.wait().unwrap();
        fs::write(&lease, format!("{}\n", std::process::id())).unwrap();
        assert!(acquire_lease(&wd).is_none(), "own pid must not warn");

        // A dead pid's lease is stale — replaced silently, and the file now
        // holds our pid.
        fs::write(&lease, format!("{}\n", child.id())).unwrap();
        assert!(
            acquire_lease(&wd).is_none(),
            "stale lease takes over silently"
        );
        let now = fs::read_to_string(&lease).unwrap();
        assert_eq!(now.trim(), std::process::id().to_string());

        // Garbage content is stale, not a warning.
        fs::write(&lease, "not a pid").unwrap();
        assert!(acquire_lease(&wd).is_none());
        let _ = fs::remove_dir_all(&wd);
    }

    #[test]
    fn lib_tests_route_sessions_to_temp_not_real_home() {
        // The cfg(test) override in `sessions_dir` must keep every in-process
        // test save out of the developer's real `~/.config/freeloop/sessions`.
        let p = session_path(Path::new("/tmp/myproject"));
        assert!(
            p.starts_with(std::env::temp_dir()),
            "lib-test session save leaked outside temp: {p:?}"
        );
        assert!(
            !p.starts_with(crate::paths::freeloop_config_dir()),
            "lib-test session save wrote the real config dir: {p:?}"
        );
    }

    #[test]
    fn conversation_ui_omits_system() {
        let ui = vec![
            UiMessage::with_role(UiRole::User, "hi"),
            UiMessage::with_role(UiRole::System, "send · ~1k ctx"),
            UiMessage::with_role(UiRole::Assistant, "hello"),
        ];
        let kept = conversation_ui_history(ui);
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|m| m.role != UiRole::System));
    }

    #[test]
    fn round_trip_file_shape() {
        let file = SessionFile {
            version: FORMAT_VERSION,
            workdir: temp_dir(),
            api_history: vec![ApiMessage::user("hi")],
            ui_history: vec![UiMessage::with_role(crate::chat::UiRole::User, "hi")],
            token_stats: TokenStats::default(),
            branches: vec![],
            digest_facts: vec![],
            nested_rules_seen: vec![],
        };
        let json = serde_json::to_string(&file).unwrap();
        let again: SessionFile = serde_json::from_str(&json).unwrap();
        assert_eq!(again.ui_history[0].content, "hi");
    }

    fn write_session(path: &Path, file: &SessionFile) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_string(file).unwrap()).unwrap();
    }

    fn file_for(workdir: &Path) -> SessionFile {
        SessionFile {
            version: FORMAT_VERSION,
            workdir: workdir.to_path_buf(),
            api_history: vec![ApiMessage::user("hi")],
            ui_history: vec![UiMessage::with_role(UiRole::User, "hi")],
            token_stats: TokenStats::default(),
            branches: vec![],
            digest_facts: vec![],
            nested_rules_seen: vec![],
        }
    }

    #[test]
    fn load_file_missing_and_malformed() {
        let dir = temp_dir().join(format!("lb-sess-miss-{}", std::process::id()));
        let path = dir.join("s.json");
        assert!(load_file(&path, &dir).unwrap().is_none());

        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, "{ not json").unwrap();
        assert!(load_file(&path, &dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_file_rejects_version_workdir_and_empty_history() {
        let dir = temp_dir().join(format!("lb-sess-rej-{}", std::process::id()));
        let path = dir.join("s.json");

        let mut bad_version = file_for(&dir);
        bad_version.version = 99;
        write_session(&path, &bad_version);
        assert!(load_file(&path, &dir).unwrap().is_none());

        let other = temp_dir().join(format!("lb-sess-other-{}", std::process::id()));
        fs::create_dir_all(&other).unwrap();
        write_session(&path, &file_for(&other));
        assert!(load_file(&path, &dir).unwrap().is_none());

        let mut empty = file_for(&dir);
        empty.api_history.clear();
        write_session(&path, &empty);
        assert!(load_file(&path, &dir).unwrap().is_none());

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&other);
    }

    #[test]
    fn fork_writes_named_copy_and_list_finds_it() {
        use crate::provider::LlmClient;
        use crate::tools::ShellPolicy;
        use std::sync::Arc;

        let dir = temp_dir().join(format!("lb-sess-fork-{}", std::process::id()));
        let workdir = dir.join("wd");
        let store = dir.join("sessions");
        fs::create_dir_all(&workdir).unwrap();
        fs::create_dir_all(&store).unwrap();
        let workdir = workdir.canonicalize().unwrap();

        let mut agent = Agent::new(
            LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into()),
            Arc::from(workdir.as_path()),
            ShellPolicy::default(),
        );
        agent.api_history.push(ApiMessage::user("hello"));
        let name = fork_in(&store, &agent, &workdir, "try a risky thing!").unwrap();
        assert!(name.ends_with("-try-a-risky-thing.json"));
        assert!(store.join(&name).is_file());

        let metas = list_in(&store);
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].workdir, workdir);
        assert_eq!(metas[0].user_turns, 1);

        let loaded = load_named_in(&store, &name).unwrap().expect("fork loads");
        assert_eq!(loaded.workdir, workdir);
        assert!(load_named_in(&store, "../etc/passwd").unwrap().is_none());
    }

    #[test]
    fn save_to_and_load_file_round_trip() {
        use crate::provider::LlmClient;
        use crate::tools::ShellPolicy;
        use std::sync::Arc;

        let dir = temp_dir().join(format!("lb-sess-rt-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let path = dir.join("s.json");

        let mut agent = Agent::new(
            LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into()),
            Arc::from(dir.as_path()),
            ShellPolicy::default(),
        );
        save_to(&agent, &dir, &path).unwrap();
        assert!(!path.exists(), "non-persistable agent writes nothing");

        agent.push_ui_message(UiMessage::with_role(UiRole::User, "hi"));
        save_to(&agent, &dir, &path).unwrap();
        assert!(path.is_file());

        let loaded = load_file(&path, &dir).unwrap().expect("loads back");
        assert_eq!(loaded.ui_history[0].content, "hi");

        remove_file(&path).unwrap();
        assert!(!path.exists());
        remove_file(&path).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    /// "Model-visible means logged" pin (dsh parity — intel round 13 Tier B):
    /// a session saved mid-run and restored into a fresh `Agent` must put a
    /// byte-identical request on the wire as the uninterrupted run. Any
    /// wire-relevant state that stops round-tripping through `SessionFile`
    /// fails here.
    #[tokio::test]
    async fn restored_session_rebuilds_identical_wire_request() {
        use crate::chat::{ApiMessage, ApiRole, FunctionCall, ToolCall};
        use crate::provider::MockModel;
        use crate::tools::ShellPolicy;
        use std::sync::Arc;
        use tokio::sync::watch;

        let wd = temp_dir().join(format!("lb-sess-wire-{}", std::process::id()));
        let _ = fs::remove_dir_all(&wd);
        fs::create_dir_all(&wd).unwrap();
        let wd = wd.canonicalize().unwrap();

        let calc_call = ApiMessage {
            role: ApiRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "c1".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "calculate".into(),
                    arguments: r#"{"expression":"2+2"}"#.into(),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        };
        let reply = |text: &str| {
            Ok((
                ApiMessage {
                    role: ApiRole::Assistant,
                    content: Some(serde_json::Value::String(text.into())),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                    reasoning_content: None,
                },
                Some("stop".into()),
                None,
            ))
        };
        // Requests: 0/1 = live agent's first turn (tool call, then answer);
        // 2 = restored agent's second turn; 3 = live agent's second turn.
        let mock = Arc::new(MockModel::new(
            "m",
            vec![
                Ok((calc_call, Some("tool_calls".into()), None)),
                reply("turn one done"),
                reply("restored answer"),
                reply("live answer"),
            ],
        ));
        let (tx, rx) = watch::channel(false);
        let live = Arc::new(tokio::sync::Mutex::new(Agent::new_shared(
            mock.clone(),
            Arc::from(wd.as_path()),
            ShellPolicy::default(),
            0,
        )));
        Agent::run_user_turn_shared(
            live.clone(),
            "first task".into(),
            |_| {},
            rx.clone(),
            None,
            None,
        )
        .await
        .unwrap();

        {
            let g = live.lock().await;
            save(&g, &wd).unwrap();
        }
        let saved = load(&wd).unwrap().expect("session persisted");
        let mut restored_inner = Agent::new_shared(
            mock.clone(),
            Arc::from(wd.as_path()),
            ShellPolicy::default(),
            0,
        );
        restored_inner.restore_session(saved);
        let restored = Arc::new(tokio::sync::Mutex::new(restored_inner));

        Agent::run_user_turn_shared(
            restored.clone(),
            "second task".into(),
            |_| {},
            rx.clone(),
            None,
            None,
        )
        .await
        .unwrap();
        Agent::run_user_turn_shared(live.clone(), "second task".into(), |_| {}, rx, None, None)
            .await
            .unwrap();
        drop(tx);

        let reqs = mock.requests.lock().unwrap();
        assert_eq!(reqs.len(), 4, "two requests per side, got {}", reqs.len());
        let restored_wire = serde_json::to_value(&reqs[2]).unwrap();
        let live_wire = serde_json::to_value(&reqs[3]).unwrap();
        assert_eq!(
            restored_wire, live_wire,
            "restored session must rebuild the identical wire request"
        );
        let _ = fs::remove_dir_all(&wd);
    }
}
