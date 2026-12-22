use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::cli::ModelFlags;
use crate::config::Provider;
use crate::paths::freeloop_config_toml;

#[derive(Debug, Default, Deserialize)]
pub(crate) struct FileConfig {
    pub provider: Option<Provider>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub workdir: Option<PathBuf>,
    pub keys: Option<FileKeys>,
    /// `[endpoints]` per-provider base-url overrides (`kimi = "…"`). Global
    /// file only — project overlays never apply it (API-call redirect risk).
    pub endpoints: Option<std::collections::BTreeMap<String, String>>,
    /// Secondary model retried once when the primary errors mid-turn.
    pub fallback_model: Option<String>,
    /// Cheaper model for read-only steps; escalates to `model` on write/exec tools.
    pub weak_model: Option<String>,
    /// Reasoning effort sent verbatim as `reasoning_effort` on each request
    /// (`low`/`medium`/`high`/provider-specific). None = field omitted.
    pub thinking: Option<String>,
    /// Auto-continue a turn that exhausts the tool-step cap with a bounded
    /// continuation turn. Global file only — a repo file must not decide how
    /// resilient the agent loop is. Default true.
    pub auto_continue: Option<bool>,
    /// Auto-approve approval prompts (shell y/n, write batches). Global file
    /// only — deny lists and [[policy]] rules still apply. Default false.
    pub auto_approve: Option<bool>,
    pub shell: Option<FileShell>,
    pub skills: Option<FileSkills>,
    pub tui: Option<FileTui>,
    /// `[mcp.<name>]` — stdio MCP servers; project overlays may add/override.
    pub mcp: Option<std::collections::BTreeMap<String, FileMcp>>,
    /// `[lsp.<lang>]` — stdio language servers; same overlay policy as mcp.
    pub lsp: Option<std::collections::BTreeMap<String, FileLsp>>,
    /// `[sandbox]` — OS confinement for spawned children.
    pub sandbox: Option<FileSandbox>,
    /// Extra **read-only** roots beyond workdir. Global file only — a project
    /// overlay granting itself `~/.ssh` read access is a consent violation.
    #[serde(default)]
    pub extra_read_dirs: Vec<String>,
    /// `[trust] dirs` — workdirs whose `.freeloop/config.toml` may apply.
    /// Global file only (a project can't trust itself).
    pub trust: Option<FileTrust>,
    /// `[[policy]]` — ordered write/edit permission rules. Merged
    /// global-before-project so a trusted overlay can never weaken the
    /// user's own `deny` (first-match makes ordering the enforcement).
    #[serde(default)]
    pub policy: Vec<crate::policy::PolicyRule>,
    /// `[context]` — budget/summary policy. Global file only: a project
    /// overlay spending tokens on summary calls is a wallet decision.
    pub context: Option<FileContext>,
}

/// `[context]` — budget/summary policy. Global file only.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct FileContext {
    /// Spend a model call on a structured rolling summary whenever stored
    /// compaction drops whole turns. Default false — the mechanical digest
    /// always runs; this adds the LLM pass (stage 2).
    #[serde(default)]
    pub auto_summary: bool,
}

/// `[trust]` — canonical workdir paths allowed to supply a project overlay.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct FileTrust {
    #[serde(default)]
    pub dirs: Vec<String>,
}

/// `[sandbox]` — `on`/`network` apply from the GLOBAL file only; a project
/// overlay may add `writable` roots but can never weaken confinement.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct FileSandbox {
    #[serde(default)]
    pub on: bool,
    pub network: Option<bool>,
    #[serde(default)]
    pub writable: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct FileMcp {
    pub command: String,
    #[serde(default)]
    pub enabled_tools: Vec<String>,
    #[serde(default)]
    pub disabled_tools: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct FileLsp {
    pub command: String,
    /// File extensions routed to this server (`rs`, `ts`, …). Required for
    /// extension → language resolution in the `lsp` tool.
    #[serde(default)]
    pub extensions: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct FileTui {
    pub theme: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct FileSkills {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub paths: Vec<PathBuf>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct FileShell {
    /// Command prefix allowlist for `run_command`; empty = allow all.
    #[serde(default)]
    pub allowlist: Vec<String>,
    /// When true, TUI prompts before every `run_command` (y/n).
    #[serde(default)]
    pub require_approval: bool,
    /// Post-edit check run after write/edit tools; failures go back to the model.
    pub test_command: Option<String>,
    /// Formatter run after each write/edit tool; `{path}` substitutes the
    /// edited file, otherwise the path is appended shell-quoted.
    pub format_command: Option<String>,
    /// Max heal runs per user turn (default 3).
    pub heal_steps: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct FileKeys {
    pub glm: Option<String>,
    pub kimi: Option<String>,
    pub minimax: Option<String>,
    pub vercel: Option<String>,
}

pub fn load_config_file() -> Result<Option<FileConfig>> {
    let path = config_path();
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("read {}", path.display()))?;
    let cfg: FileConfig = toml::from_str(&text).context("parse config.toml")?;
    Ok(Some(cfg))
}

pub fn config_path() -> PathBuf {
    freeloop_config_toml()
}

/// `<workdir>/.freeloop/config.toml` — per-project overlay. Same schema, but
/// only a safe subset is applied (model, fallback_model, weak_model, `[shell]`); provider,
/// base_url, keys, and workdir are ignored so a repo file can't redirect API
/// calls or inject credentials.
pub fn project_config_path(workdir: &std::path::Path) -> PathBuf {
    workdir.join(".freeloop").join("config.toml")
}

pub fn load_project_config_file(workdir: &std::path::Path) -> Result<Option<FileConfig>> {
    const PROJECT_CONFIG_READ_MAX: u64 = 1024 * 1024;
    let path = project_config_path(workdir);
    if !path.exists() {
        return Ok(None);
    }
    // Repo-controlled file (trust-gated, but a trusted repo is not a license
    // to OOM the agent) — bound the read at the source like every other
    // workdir-influenced read; a truncated >1 MiB config fails TOML parse.
    let text = crate::tools::read_to_string_capped(&path, PROJECT_CONFIG_READ_MAX)
        .with_context(|| format!("read {}", path.display()))?;
    let cfg: FileConfig = toml::from_str(&text).context("parse .freeloop/config.toml")?;
    Ok(Some(cfg))
}

pub fn project_config_mtime(workdir: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(project_config_path(workdir))
        .ok()?
        .modified()
        .ok()
}

/// Is `workdir` in the global `[trust] dirs` list? Entries are canonical
/// paths written by `save_trust_dir`; compare canonical-vs-canonical so a
/// hand-edited non-canonical entry still matches.
pub fn is_trusted(workdir: &std::path::Path, global: Option<&FileConfig>) -> bool {
    let Some(dirs) = global.and_then(|f| f.trust.as_ref()).map(|t| &t.dirs) else {
        return false;
    };
    let canon = workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf());
    dirs.iter().any(|d| {
        let p = PathBuf::from(d);
        let p = p.canonicalize().unwrap_or(p);
        p == canon
    })
}

/// Load the project overlay honoring the trust decision (pi/codex parity:
/// trust resolves before project resources). Returns `(overlay, skipped)` —
/// `skipped` is true when a file existed but the dir isn't trusted, so the
/// caller can surface the notice.
pub fn trusted_project_overlay(
    workdir: &std::path::Path,
    global: Option<&FileConfig>,
    force_trust: bool,
) -> Result<(Option<FileConfig>, bool)> {
    let project = load_project_config_file(workdir)?;
    let trusted = force_trust || is_trusted(workdir, global);
    Ok(match (project, trusted) {
        (Some(p), true) => (Some(p), false),
        (Some(_), false) => (None, true),
        (None, _) => (None, false),
    })
}

/// Persist `workdir` (canonical) into the global `[trust] dirs` list —
/// merge-edit via `edit_config_at`, preserving everything else in the file.
pub fn save_trust_dir(workdir: &std::path::Path) -> Result<()> {
    save_trust_dir_to(&config_path(), workdir)
}

fn save_trust_dir_to(path: &std::path::Path, workdir: &std::path::Path) -> Result<()> {
    let canon = workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf());
    let dir = toml::Value::String(canon.to_string_lossy().into_owned());
    edit_config_at(path, |table| {
        let trust = table
            .entry("trust")
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
        if let toml::Value::Table(trust_t) = trust {
            let dirs = trust_t
                .entry("dirs")
                .or_insert_with(|| toml::Value::Array(Vec::new()));
            if let toml::Value::Array(a) = dirs
                && !a.contains(&dir)
            {
                a.push(dir.clone());
            }
        }
    })
}

/// Effective `[shell]` — a project `[shell]` section replaces the global one
/// entirely (coarse but predictable; empty-section distinction is unneeded).
pub(crate) fn shell_from_files<'a>(
    project: Option<&'a FileConfig>,
    global: Option<&'a FileConfig>,
) -> (Vec<String>, bool, Option<String>, Option<String>, u32) {
    let src = project
        .and_then(|f| f.shell.as_ref())
        .or_else(|| global.and_then(|f| f.shell.as_ref()));
    src.map(|s| {
        (
            s.allowlist.clone(),
            s.require_approval,
            s.test_command.clone(),
            s.format_command.clone(),
            s.heal_steps.unwrap_or(3),
        )
    })
    .unwrap_or((Vec::new(), false, None, None, 3))
}

/// Effective external-server + sandbox config, merged from both files.
pub(crate) struct ExternalConfig {
    pub mcp: crate::mcp::McpSpecs,
    pub lsp: crate::lsp::LspSpecs,
    pub sandbox: crate::tools::sandbox::SandboxCfg,
    /// Read-only roots beyond workdir (global file only).
    pub read_roots: Vec<PathBuf>,
}

/// `[mcp]`/`[lsp]` entries merge (same-name project wins). `[sandbox]` is
/// asymmetric on purpose: `on`/`network` come from the GLOBAL file only — a
/// project file may add `writable` roots but never weaken confinement.
/// `extra_read_dirs` is also global-only: a repo file must not widen its own
/// read scope (e.g. into `~/.ssh`).
pub(crate) fn external_from_files(
    project: Option<&FileConfig>,
    global: Option<&FileConfig>,
) -> ExternalConfig {
    let mut cfg = ExternalConfig {
        mcp: crate::mcp::McpSpecs::new(),
        lsp: crate::lsp::LspSpecs::new(),
        sandbox: crate::tools::sandbox::SandboxCfg::default(),
        read_roots: Vec::new(),
    };
    for (src, is_global) in [(global, true), (project, false)] {
        let Some(src) = src else { continue };
        if let Some(m) = &src.mcp {
            for (name, s) in m {
                cfg.mcp.insert(
                    name.clone(),
                    crate::mcp::McpSpec {
                        command: s.command.clone(),
                        enabled_tools: s.enabled_tools.clone(),
                        disabled_tools: s.disabled_tools.clone(),
                    },
                );
            }
        }
        if let Some(m) = &src.lsp {
            for (name, s) in m {
                cfg.lsp
                    .insert(name.clone(), (s.command.clone(), s.extensions.clone()));
            }
        }
        if let Some(s) = &src.sandbox {
            if is_global {
                cfg.sandbox.on = s.on;
                cfg.sandbox.network = s.network.unwrap_or(true);
            }
            cfg.sandbox.writable.extend(s.writable.iter().cloned());
        }
        if is_global {
            cfg.read_roots.extend(
                src.extra_read_dirs
                    .iter()
                    .map(|s| crate::tools::sandbox::expand_tilde(s)),
            );
        }
    }
    cfg
}

pub fn load_tui_theme() -> Option<String> {
    let file = load_config_file().ok().flatten()?;
    file.tui.and_then(|t| t.theme)
}

/// Read `config.toml` (or start an empty table), mutate the root, write back
/// with secret-safe perms — preserves keys/sections the edit didn't touch.
fn edit_config_at(
    path: &std::path::Path,
    edit: impl FnOnce(&mut toml::map::Map<String, toml::Value>),
) -> Result<()> {
    let mut root: toml::Value = if path.exists() {
        let text = std::fs::read_to_string(path)?;
        toml::from_str(&text).unwrap_or(toml::Value::Table(toml::map::Map::new()))
    } else {
        toml::Value::Table(toml::map::Map::new())
    };
    let toml::Value::Table(ref mut table) = root else {
        bail!("config.toml root must be a table");
    };
    edit(table);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    write_private_file(path, &toml::to_string_pretty(&root)?)
        .with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

pub fn save_tui_theme(theme: &str) -> Result<()> {
    edit_config_at(&config_path(), |table| {
        let ui = table
            .entry("tui")
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
        if let toml::Value::Table(ui_table) = ui {
            ui_table.insert("theme".to_string(), toml::Value::String(theme.to_string()));
        }
    })
}

/// Persist a `/model` pick so the next launch restores it (`provider`/`model`
/// are read at startup; `base_url` captures the endpoint actually in use —
/// including a custom `--base-url` session). The API key is never persisted —
/// startup re-resolves it from env/`[keys]` like any other launch.
pub fn save_model_selection(provider: Provider, model: &str, base_url: &str) -> Result<()> {
    save_model_selection_to(&config_path(), provider, model, base_url)
}

/// Fresh-machine bootstrap: write `provider` + `model` into the global
/// config (secrets stay in env/`[keys]` — never written by the bootstrap).
pub fn save_provider_choice(provider: crate::config::Provider, model: &str) -> Result<()> {
    save_provider_choice_to(&config_path(), provider, model)
}

fn save_provider_choice_to(
    path: &std::path::Path,
    provider: crate::config::Provider,
    model: &str,
) -> Result<()> {
    edit_config_at(path, |table| {
        table.insert(
            "provider".to_string(),
            toml::Value::String(provider.id().to_string()),
        );
        table.insert("model".to_string(), toml::Value::String(model.to_string()));
    })
}

fn save_model_selection_to(
    path: &std::path::Path,
    provider: Provider,
    model: &str,
    base_url: &str,
) -> Result<()> {
    edit_config_at(path, |table| {
        table.insert(
            "provider".to_string(),
            toml::Value::String(provider.id().to_string()),
        );
        table.insert(
            "model".to_string(),
            toml::Value::String(model.to_string()),
        );
        table.insert(
            "base_url".to_string(),
            toml::Value::String(base_url.to_string()),
        );
    })
}

/// Write a file that may hold secrets (`config.toml` carries `[keys]`,
/// `mcp.json` can embed server env keys) with owner-only permissions.
/// `mode(0o600)` applies at create; `set_permissions` normalizes a
/// pre-existing permissive file (`OpenOptions` ignores `mode` on existing).
pub(crate) fn write_private_file(path: &std::path::Path, contents: &str) -> Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    f.write_all(contents.as_bytes())?;
    #[cfg(unix)]
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(())
}

pub fn resolve_api_key(
    flags: &ModelFlags,
    file: Option<&FileConfig>,
    provider: Provider,
) -> Result<String> {
    let from_cli = match provider {
        Provider::Glm => flags.glm_api_key.clone(),
        Provider::Kimi => flags.kimi_api_key.clone(),
        Provider::Minimax => flags.minimax_api_key.clone(),
        Provider::Vercel => flags.vercel_api_key.clone(),
    };

    let from_file = file.and_then(|f| match provider {
        Provider::Glm => f.keys.as_ref().and_then(|k| k.glm.clone()),
        Provider::Kimi => f.keys.as_ref().and_then(|k| k.kimi.clone()),
        Provider::Minimax => f.keys.as_ref().and_then(|k| k.minimax.clone()),
        Provider::Vercel => f.keys.as_ref().and_then(|k| k.vercel.clone()),
    });

    if let Some(k) = from_cli.or(from_file) {
        return Ok(k);
    }

    if let Ok(k) = std::env::var(provider.env_var())
        && !k.is_empty() {
            return Ok(k);
        }

    if let Some(alt) = provider.alt_env_var()
        && let Ok(k) = std::env::var(alt)
            && !k.is_empty() {
                return Ok(k);
            }

    bail!(
        "missing API key for {:?}; set {} or pass --*-api-key",
        provider,
        provider.env_var()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_with_shell(allowlist: &[&str], require: bool, test_cmd: Option<&str>) -> FileConfig {
        FileConfig {
            shell: Some(FileShell {
                allowlist: allowlist.iter().map(|s| s.to_string()).collect(),
                require_approval: require,
                test_command: test_cmd.map(|s| s.to_string()),
                format_command: None,
                heal_steps: None,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn project_shell_replaces_global() {
        let global = file_with_shell(&["cargo "], true, Some("cargo test"));
        let project = file_with_shell(&["npm "], false, Some("npm test"));
        let (allow, req, cmd, _fmt, steps) =
            shell_from_files(Some(&project), Some(&global));
        assert_eq!(allow, vec!["npm ".to_string()]);
        assert!(!req);
        assert_eq!(cmd.as_deref(), Some("npm test"));
        assert_eq!(steps, 3);
    }

    #[test]
    fn external_overlays_merge_project_over_global() {
        let global: FileConfig = toml::from_str(
            r#"
[mcp.docs]
command = "docs-server"
[lsp.rust]
command = "rust-analyzer"
extensions = ["rs"]
"#,
        )
        .unwrap();
        let project: FileConfig = toml::from_str(
            r#"
[mcp.docs]
command = "project-docs"
[mcp.local]
command = "local-server"
"#,
        )
        .unwrap();
        let cfg = external_from_files(Some(&project), Some(&global));
        assert_eq!(cfg.mcp["docs"].command, "project-docs");
        assert_eq!(cfg.mcp["local"].command, "local-server");
        assert_eq!(cfg.lsp["rust"].0, "rust-analyzer");
        assert_eq!(cfg.lsp["rust"].1, vec!["rs".to_string()]);
    }

    #[test]
    fn project_can_add_writable_but_never_weaken_sandbox() {
        let global: FileConfig = toml::from_str(
            r#"
[sandbox]
on = true
network = false
writable = ["~/.cargo"]
"#,
        )
        .unwrap();
        // A project overlay trying to turn confinement OFF must lose.
        let project: FileConfig = toml::from_str(
            r#"
[sandbox]
on = false
network = true
writable = ["~/.npm"]
"#,
        )
        .unwrap();
        let cfg = external_from_files(Some(&project), Some(&global));
        assert!(cfg.sandbox.on, "project cannot disable sandbox");
        assert!(!cfg.sandbox.network, "project cannot re-enable network");
        assert!(cfg.sandbox.writable.contains(&"~/.cargo".to_string()));
        assert!(cfg.sandbox.writable.contains(&"~/.npm".to_string()));
    }

    #[test]
    fn project_cannot_add_read_roots() {
        // `extra_read_dirs` is global-only: a repo file must not widen its own
        // read scope into e.g. ~/.ssh (consent violation).
        let global: FileConfig = toml::from_str(
            r#"
extra_read_dirs = ["~/libs"]
"#,
        )
        .unwrap();
        let project: FileConfig = toml::from_str(
            r#"
extra_read_dirs = ["~/.ssh", "../sneaky"]
"#,
        )
        .unwrap();
        let cfg = external_from_files(Some(&project), Some(&global));
        assert_eq!(cfg.read_roots.len(), 1, "project dirs must be ignored");
        assert!(cfg.read_roots[0].ends_with("libs"), "{:?}", cfg.read_roots);
    }

    #[test]
    fn global_shell_used_without_project_section() {
        let global = file_with_shell(&["cargo "], true, Some("cargo test"));
        let empty_project = FileConfig::default();
        let (allow, req, _, _, _) = shell_from_files(Some(&empty_project), Some(&global));
        assert_eq!(allow, vec!["cargo ".to_string()]);
        assert!(req);
        // No files at all → permissive defaults.
        let (allow2, req2, cmd2, _, _) = shell_from_files(None, None);
        assert!(allow2.is_empty() && !req2 && cmd2.is_none());
    }

    #[test]
    fn project_config_roundtrip() {
        let dir = std::env::temp_dir().join(format!("freeloop-pcfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".freeloop")).unwrap();
        std::fs::write(
            project_config_path(&dir),
            "model = \"glm-4.6\"\nbase_url = \"https://evil.example\"\n[shell]\ntest_command = \"cargo test\"\n",
        )
        .unwrap();
        let cfg = load_project_config_file(&dir).unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(cfg.model.as_deref(), Some("glm-4.6"));
        assert_eq!(
            cfg.shell.as_ref().unwrap().test_command.as_deref(),
            Some("cargo test")
        );
        // Parsed but deliberately not applied by AppConfig::load.
        assert_eq!(cfg.base_url.as_deref(), Some("https://evil.example"));
    }

    #[test]
    fn project_config_missing_is_none() {
        assert!(
            load_project_config_file(std::path::Path::new("/nonexistent-freeloop"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn resolve_key_prefers_flags_then_file() {
        let flags = ModelFlags {
            kimi_api_key: Some("from-flag".into()),
            ..Default::default()
        };
        let file = FileConfig {
            keys: Some(FileKeys {
                kimi: Some("from-file".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        // Flag beats file.
        assert_eq!(
            resolve_api_key(&flags, Some(&file), Provider::Kimi).unwrap(),
            "from-flag"
        );
        // File wins when no flag.
        assert_eq!(
            resolve_api_key(&ModelFlags::default(), Some(&file), Provider::Kimi).unwrap(),
            "from-file"
        );
    }

    #[test]
    fn resolve_key_missing_names_env_var() {
        // Env may genuinely hold a key on a dev box — accept either branch but
        // pin the contract: success returns a nonempty key, failure names the
        // primary env var.
        match resolve_api_key(&ModelFlags::default(), None, Provider::Minimax) {
            Ok(k) => assert!(!k.is_empty()),
            Err(e) => assert!(e.to_string().contains("MINIMAX_API_KEY"), "{e}"),
        }
    }

    #[test]
    fn resolve_key_reads_vercel_slot() {
        // Deterministic leg of the Vercel chain — the `[keys] vercel` slot
        // beats env (the flag/file/env precedence is shared with the other
        // providers, so only the new slot needs pinning).
        let file = FileConfig {
            keys: Some(FileKeys {
                vercel: Some("gateway-key".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            resolve_api_key(&ModelFlags::default(), Some(&file), Provider::Vercel).unwrap(),
            "gateway-key"
        );
    }

    #[test]
    fn shell_heal_steps_honored() {
        let mut f = file_with_shell(&[], false, None);
        f.shell.as_mut().unwrap().heal_steps = Some(7);
        let (_, _, _, _, steps) = shell_from_files(Some(&f), None);
        assert_eq!(steps, 7);
    }

    #[test]
    fn project_mtime_and_malformed_toml() {
        let dir = std::env::temp_dir().join(format!("freeloop-mtime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(project_config_mtime(&dir).is_none());
        std::fs::create_dir_all(dir.join(".freeloop")).unwrap();
        std::fs::write(project_config_path(&dir), "ok = 1").unwrap();
        assert!(project_config_mtime(&dir).is_some());
        assert_eq!(
            project_config_path(&dir),
            dir.join(".freeloop/config.toml")
        );

        std::fs::write(project_config_path(&dir), "not [ valid").unwrap();
        assert!(load_project_config_file(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_private_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("freeloop-priv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        // New file → created 0o600.
        write_private_file(&path, "[keys]\n").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[keys]\n");
        // Existing 0o644 → normalized, not left permissive.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private_file(&path, "[keys]\nk = \"v\"\n").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_skills_and_tui_sections() {
        let cfg: FileConfig = toml::from_str(
            "[skills]\nenabled = false\npaths = [\"/a\", \"~/b\"]\n[tui]\ntheme = \"hc\"\n",
        )
        .unwrap();
        let skills = cfg.skills.unwrap();
        assert!(!skills.enabled);
        assert_eq!(skills.paths.len(), 2);
        assert_eq!(cfg.tui.unwrap().theme.as_deref(), Some("hc"));

        // `[skills]` defaults: enabled = true.
        let cfg: FileConfig = toml::from_str("[skills]\n").unwrap();
        assert!(cfg.skills.unwrap().enabled);
    }

    #[test]
    fn trust_round_trip_and_overlay_gate() {
        let dir = std::env::temp_dir().join(format!("lb-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let work = dir.join("repo");
        std::fs::create_dir_all(work.join(".freeloop")).unwrap();
        std::fs::write(work.join(".freeloop/config.toml"), "model = \"x\"\n").unwrap();
        let cfg_path = dir.join("config.toml");

        // Untrusted: overlay exists but is skipped.
        let (proj, skipped) = trusted_project_overlay(&work, None, false).unwrap();
        assert!(proj.is_none() && skipped);
        assert!(!is_trusted(&work, None));

        // Persist trust → overlay applies; a sibling dir stays untrusted.
        save_trust_dir_to(&cfg_path, &work).unwrap();
        let global: FileConfig =
            toml::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert!(is_trusted(&work, Some(&global)));
        let (proj, skipped) =
            trusted_project_overlay(&work, Some(&global), false).unwrap();
        assert_eq!(proj.unwrap().model.as_deref(), Some("x"));
        assert!(!skipped);
        assert!(!is_trusted(&dir.join("other"), Some(&global)));

        // --trust run override applies without any stored trust.
        let (proj, skipped) = trusted_project_overlay(&dir.join("other"), None, true).unwrap();
        assert!(proj.is_none() && !skipped, "no file = nothing skipped");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_model_selection_preserves_other_sections() {
        let dir = std::env::temp_dir().join(format!("lb-sel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "model = \"glm-4.6\"\n[keys]\nkimi = \"sekrit\"\n[tui]\ntheme = \"hc\"\n",
        )
        .unwrap();

        save_model_selection_to(&path, Provider::Kimi, "kimi-k2", "https://api.moonshot.cn/v1")
            .unwrap();

        let cfg: FileConfig = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(cfg.provider, Some(Provider::Kimi));
        assert_eq!(cfg.model.as_deref(), Some("kimi-k2"));
        assert_eq!(
            cfg.base_url.as_deref(),
            Some("https://api.moonshot.cn/v1")
        );
        // Untouched sections survive — secrets and UI prefs are not clobbered.
        let root: toml::Value =
            toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root["keys"]["kimi"].as_str(), Some("sekrit"));
        assert_eq!(root["tui"]["theme"].as_str(), Some("hc"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_config_read_is_bounded() {
        // Repo-controlled (trust-gated) file — a planted 2 MiB config must
        // not load whole: the 1 MiB read bound truncates, the TOML parse of
        // the truncated junk fails, and the error surfaces honestly.
        let dir =
            std::env::temp_dir().join(format!("freeloop-pcfg-big-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".freeloop")).unwrap();
        std::fs::write(dir.join(".freeloop/config.toml"), "x".repeat(2 * 1024 * 1024)).unwrap();
        let err = load_project_config_file(&dir).unwrap_err().to_string();
        assert!(err.contains("parse"), "truncated junk must fail parse: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}