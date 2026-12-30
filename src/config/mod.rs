mod file;

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::cli::ModelFlags;
use crate::migrate::{self, format_scan_report, infer_provider_from_env, scan_local_tools};
use crate::tools::ShellPolicy;

pub(crate) use file::write_private_file;
pub use file::{
    config_path, load_tui_theme, project_config_mtime, save_model_selection, save_provider_choice,
    save_trust_dir, save_tui_theme,
};

/// Last modification time of `config.toml`, if present.
pub fn config_file_mtime() -> Option<SystemTime> {
    std::fs::metadata(config_path()).ok()?.modified().ok()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Glm,
    Kimi,
    Minimax,
    /// Vercel AI Gateway — one key for many providers' models. Model ids are
    /// `creator/model` slugs (`anthropic/claude-sonnet-5`, `zai/glm-4.6`, …).
    Vercel,
}

impl Provider {
    pub fn default_base_url(self) -> &'static str {
        match self {
            Provider::Glm => "https://api.z.ai/api/paas/v4",
            Provider::Kimi => "https://api.moonshot.ai/v1",
            Provider::Minimax => "https://api.minimax.io/v1",
            Provider::Vercel => "https://ai-gateway.vercel.sh/v1",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Provider::Glm => "glm-4.6",
            Provider::Kimi => "kimi-k2-0905-preview",
            Provider::Minimax => "MiniMax-M2.1",
            Provider::Vercel => "anthropic/claude-sonnet-5",
        }
    }

    pub fn env_var(self) -> &'static str {
        match self {
            Provider::Glm => "ZAI_API_KEY",
            Provider::Kimi => "MOONSHOT_API_KEY",
            Provider::Minimax => "MINIMAX_API_KEY",
            // Vercel's own name for it (`AI_GATEWAY_API_KEY` in their docs
            // and SDK examples) — not the provider-id spelling.
            Provider::Vercel => "AI_GATEWAY_API_KEY",
        }
    }

    pub fn alt_env_var(self) -> Option<&'static str> {
        match self {
            Provider::Glm => Some("GLM_API_KEY"),
            Provider::Vercel => Some("VERCEL_AI_GATEWAY_API_KEY"),
            _ => None,
        }
    }

    /// Stable lowercase id used in `[endpoints]` config keys and CLI values.
    pub fn id(self) -> &'static str {
        match self {
            Provider::Glm => "glm",
            Provider::Kimi => "kimi",
            Provider::Minimax => "minimax",
            Provider::Vercel => "vercel",
        }
    }

    /// Case-insensitive lookup by [`Self::id`] (CLI/config spelling).
    pub fn from_id(s: &str) -> Option<Provider> {
        [
            Provider::Glm,
            Provider::Kimi,
            Provider::Minimax,
            Provider::Vercel,
        ]
        .into_iter()
        .find(|p| p.id().eq_ignore_ascii_case(s))
    }
}

/// Published context-window size for a model name (longest-prefix match).
/// `None` for unknown models — callers then show tokens without a %. Numbers
/// are provider-documented limits, not measured values.
///
/// Longest-prefix, not first-match: `glm-5.3-flash` also starts with `glm-5`
/// and `glm-5.3`, so table order must never be able to silently resolve a
/// variant to its family's smaller window.
///
/// Vercel AI Gateway ids are `creator/model` slugs — the creator prefix is
/// stripped before lookup, so `zai/glm-4.6` and `moonshotai/kimi-k2` resolve
/// through the same entries as the bare names. Claude numbers verified
/// against platform.claude.com (2026-12-22): Sonnet/Opus 5 = 1M, the 4.x era
/// = 200K standard (the `claude` baseline covers it — under-use is safe).
pub fn model_context_window(model: &str) -> Option<u32> {
    let m = model.to_ascii_lowercase();
    // `creator/model` → `model` (only the first segment drops — a slug's
    // model part never itself contains '/').
    let m = m.split_once('/').map_or(m.as_str(), |(_, rest)| rest);
    // GLM numbers verified against docs.z.ai model pages (2026-12-21):
    // GLM-5.4/5.3/5.3-Flash/FlashX/5.2 = 1M, GLM-5/5.1/4.7/4.6 = 200K,
    // GLM-4.5 family = 128K. `glm-5-turbo` has no published page — it falls
    // through to the `glm-5` (200K) prefix, which can only under-use a window,
    // never overrun one.
    const TABLE: &[(&str, u32)] = &[
        ("kimi-k2-0905", 262_144),
        ("kimi-k2", 131_072),
        ("moonshot-v1-128k", 131_072),
        ("moonshot-v1-32k", 32_768),
        ("moonshot-v1-8k", 8_192),
        ("claude-sonnet-5", 1_048_576),
        ("claude-opus-5", 1_048_576),
        ("claude", 200_000),
        ("glm-5.4", 1_048_576),
        ("glm-5.3-flashx-legal", 1_048_576),
        ("glm-5.3-flashx", 1_048_576),
        ("glm-5.3-flash", 1_048_576),
        ("glm-5.3", 1_048_576),
        ("glm-5.2", 1_048_576),
        ("glm-5.1", 204_800),
        ("glm-5", 204_800),
        ("glm-4.7", 204_800),
        ("glm-4.6", 204_800),
        ("glm-4.5", 131_072),
        ("glm-4", 131_072),
        ("minimax-m2", 204_800),
        ("minimax-m1", 1_048_576),
    ];
    // Longest matching prefix wins — `glm-5.3-flash` must not resolve to
    // `glm-5`. Equal-length distinct prefixes can't both match one string.
    TABLE
        .iter()
        .filter(|(p, _)| m.starts_with(p))
        .max_by_key(|(p, _)| p.len())
        .map(|(_, w)| *w)
}

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub provider: Provider,
    pub model: String,
    /// Secondary model retried once on provider errors (`--fallback-model` / `fallback_model`).
    pub fallback_model: Option<String>,
    /// Cheaper model for read-only steps (`--weak-model` / `weak_model`).
    pub weak_model: Option<String>,
    /// `thinking` → `reasoning_effort` request field, sent verbatim. Providers
    /// that don't support it ignore or reject the field — opt-in only.
    pub thinking: Option<String>,
    pub base_url: String,
    pub api_key: String,
    pub workdir: PathBuf,
    pub shell_policy: ShellPolicy,
    /// `[[policy]]` write/edit permission rules — global ++ project order.
    pub write_policy: Vec<crate::policy::PolicyRule>,
    /// Post-edit check command from `[shell].test_command` (heal loop).
    pub test_command: Option<String>,
    /// Formatter run after each write/edit tool (`[shell].format_command`).
    pub format_command: Option<String>,
    /// `--read-only` — plan mode from launch; write/exec tools denied.
    pub read_only: bool,
    /// Max heal runs per user turn (`[shell].heal_steps`, default 3).
    pub heal_steps: u32,
    /// Per-provider endpoint overrides from `[endpoints]` (e.g. a
    /// kimi-for-coding key needs `api.kimi.ai/coding/v1`, not moonshot).
    /// Global config only — project overlays ignore it like keys/base_url.
    pub endpoints: std::collections::BTreeMap<Provider, String>,
    /// `[mcp.<name>]` — name → stdio command (lazily spawned by `mcp_call`).
    pub mcp: crate::mcp::McpSpecs,
    /// `[lsp.<lang>]` — lang → (stdio command, extensions) for the `lsp` tool.
    pub lsp: crate::lsp::LspSpecs,
    /// A `.freeloop/config.toml` existed at load but was skipped — the dir
    /// isn't in `[trust].dirs`. Surfaced as a `[sys]` notice at session start.
    pub untrusted_project: bool,
    /// `--trust` run-scoped override — honored again by `/reload`.
    pub trust_project: bool,
    /// `[context].auto_summary` — stage-2 LLM rolling summary on auto-drops.
    /// Global file only (default false).
    pub auto_summary: bool,
    /// `auto_continue` — auto-continue a step-capped turn. Global file only
    /// (default true).
    pub auto_continue: bool,
    /// `auto_approve` — auto-answer would-be approval prompts. Global file
    /// only (default false).
    pub auto_approve: bool,
}

/// Startup `base_url` precedence: `--base-url` flag > file `base_url` >
/// `[endpoints]` override for the resolved provider > provider default.
/// Mirrors `endpoint_for` — without the `endpoints` leg a key that only
/// works on a custom endpoint (e.g. Kimi-for-Coding) hits the provider
/// default and fails auth.
fn resolve_base_url(
    flags: &ModelFlags,
    file: Option<&file::FileConfig>,
    provider: Provider,
) -> String {
    flags
        .base_url
        .clone()
        .or_else(|| file.and_then(|f| f.base_url.clone()))
        .or_else(|| {
            file.and_then(|f| f.endpoints.as_ref())
                .and_then(|m| m.get(provider.id()).cloned())
        })
        .unwrap_or_else(|| provider.default_base_url().to_string())
}

impl AppConfig {
    /// Base URL to reach `provider` — the active provider's explicit
    /// `base_url` wins, then a `[endpoints]` override, then the provider
    /// default.
    pub fn endpoint_for(&self, provider: Provider) -> String {
        if provider == self.provider {
            return self.base_url.clone();
        }
        self.endpoints
            .get(&provider)
            .cloned()
            .unwrap_or_else(|| provider.default_base_url().to_string())
    }

    /// Shared fixture: every field defaults sanely; tests override via
    /// `AppConfig { provider: Glm, ..AppConfig::test() }` so a new field
    /// never breaks a dozen literals again.
    #[cfg(test)]
    pub(crate) fn test() -> Self {
        Self {
            provider: Provider::Kimi,
            model: "test".into(),
            fallback_model: None,
            weak_model: None,
            thinking: None,
            base_url: "http://localhost".into(),
            api_key: String::new(),
            workdir: PathBuf::from("."),
            shell_policy: ShellPolicy::default(),
            write_policy: Vec::new(),
            test_command: None,
            format_command: None,
            read_only: false,
            heal_steps: 3,
            endpoints: Default::default(),
            mcp: Default::default(),
            lsp: Default::default(),
            untrusted_project: false,
            trust_project: false,
            auto_summary: false,
            auto_continue: true,
            auto_approve: false,
        }
    }
}

impl AppConfig {
    pub fn load(flags: &ModelFlags, auto_migrate: bool) -> Result<Self> {
        if auto_migrate {
            let _ = migrate::bootstrap_if_needed();
        }
        let file = file::load_config_file()?;
        let provider = flags
            .provider
            .or_else(|| file.as_ref().and_then(|f| f.provider))
            .unwrap_or_else(infer_provider_from_env);

        let workdir = if flags.workdir == *"." {
            file.as_ref()
                .and_then(|f| f.workdir.clone())
                .unwrap_or_else(|| flags.workdir.clone())
        } else {
            flags.workdir.clone()
        }
        .canonicalize()
        .or_else(|_| std::env::current_dir())
        .context("resolve working directory")?;

        // Per-project overlay: `<workdir>/.freeloop/config.toml` (safe subset
        // only) — gated on project trust: the overlay can auto-execute
        // (`[shell].test_command`, `[mcp]`/`[lsp]` spawns), so an untrusted
        // dir's file is skipped until `/trust` or `--trust`.
        let (project, untrusted_project) =
            file::trusted_project_overlay(&workdir, file.as_ref(), flags.trust)?;

        // Precedence: CLI flags > project overlay > global file.
        let model = flags
            .model
            .clone()
            .or_else(|| project.as_ref().and_then(|f| f.model.clone()))
            .or_else(|| file.as_ref().and_then(|f| f.model.clone()));
        let model = model.ok_or_else(|| {
            let hint = provider.default_model();
            anyhow::anyhow!(
                "no model configured (pass --model e.g. `{hint}` or run `freeloop migrate`).\n\n{}",
                format_scan_report(&scan_local_tools())
            )
        })?;

        let base_url = resolve_base_url(flags, file.as_ref(), provider);

        let api_key = file::resolve_api_key(flags, file.as_ref(), provider)?;

        let (allowlist, require_approval, test_command, format_command, heal_steps) =
            file::shell_from_files(project.as_ref(), file.as_ref());
        let external = file::external_from_files(project.as_ref(), file.as_ref());
        let mut shell_policy = shell_policy_from_parts(allowlist, require_approval);
        shell_policy.set_sandbox(external.sandbox.clone());
        // Extra read roots: global file + explicit `--add-dir` flags only —
        // project overlays can't widen their own read scope.
        let mut read_roots = external.read_roots.clone();
        read_roots.extend(flags.add_dir.iter().cloned());
        shell_policy.set_read_roots(read_roots);

        Ok(Self {
            provider,
            model,
            fallback_model: flags
                .fallback_model
                .clone()
                .or_else(|| project.as_ref().and_then(|f| f.fallback_model.clone()))
                .or_else(|| file.as_ref().and_then(|f| f.fallback_model.clone())),
            weak_model: flags
                .weak_model
                .clone()
                .or_else(|| project.as_ref().and_then(|f| f.weak_model.clone()))
                .or_else(|| file.as_ref().and_then(|f| f.weak_model.clone())),
            // CLI beats the project overlay beats the global file (same
            // precedence as fallback_model/weak_model).
            thinking: flags
                .thinking
                .clone()
                .or_else(|| project.as_ref().and_then(|f| f.thinking.clone()))
                .or_else(|| file.as_ref().and_then(|f| f.thinking.clone())),
            base_url,
            api_key,
            workdir,
            shell_policy,
            write_policy: merge_policy(file.as_ref(), project.as_ref()),
            test_command,
            format_command,
            read_only: flags.read_only,
            heal_steps,
            // Global file only — a project overlay `endpoints` is parsed but
            // never applied (same redirect-attack surface as base_url/keys).
            endpoints: file
                .as_ref()
                .and_then(|f| f.endpoints.as_ref())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| Provider::from_id(k).map(|p| (p, v.clone())))
                        .collect()
                })
                .unwrap_or_default(),
            mcp: external.mcp,
            lsp: external.lsp,
            // Global file only — a project overlay spending the user's
            // tokens on summary calls is not a repo decision.
            auto_summary: file
                .as_ref()
                .and_then(|f| f.context.as_ref())
                .is_some_and(|c| c.auto_summary),
            // Global file only — resilience defaults shouldn't be
            // project-toggleable.
            auto_continue: file.as_ref().and_then(|f| f.auto_continue).unwrap_or(true),
            // Same global-only rule: a repo file must not relax the gates.
            auto_approve: file.as_ref().and_then(|f| f.auto_approve).unwrap_or(false),
            untrusted_project,
            trust_project: flags.trust,
        })
    }

    /// Re-resolve an API key for `provider` from global config + env (no CLI
    /// flags — CLI keys only applied at startup). Used by `/model <provider>`.
    pub fn resolve_runtime_api_key(provider: Provider) -> Result<String> {
        let file = file::load_config_file()?;
        file::resolve_api_key(&ModelFlags::default(), file.as_ref(), provider)
    }

    /// Re-read `config.toml` + `.freeloop/config.toml` and apply `[shell]` (model/provider need restart).
    pub fn reload_shell_from_file(&mut self) -> Result<String> {
        let path = config_path();
        let file = file::load_config_file()?;
        let (project, skipped) =
            file::trusted_project_overlay(&self.workdir, file.as_ref(), self.trust_project)?;
        let (allowlist, require_approval, test_command, format_command, heal_steps) =
            file::shell_from_files(project.as_ref(), file.as_ref());
        let external = file::external_from_files(project.as_ref(), file.as_ref());
        let mut policy = shell_policy_from_parts(allowlist, require_approval);
        policy.set_sandbox(external.sandbox);
        // `[shell]`-only reload — CLI `--add-dir` roots (and file
        // `extra_read_dirs` edits) keep their startup value, same as `model`.
        policy.set_read_roots(self.shell_policy.read_roots().to_vec());
        self.shell_policy = policy;
        self.write_policy = merge_policy(file.as_ref(), project.as_ref());
        self.test_command = test_command;
        self.format_command = format_command;
        self.heal_steps = heal_steps;
        let project_note = if project.is_some() {
            " + project .freeloop/config.toml"
        } else if skipped {
            " (project .freeloop/config.toml skipped — dir untrusted)"
        } else {
            ""
        };
        Ok(format!(
            "Reloaded [shell] from {}{} — allowlist {} · require_approval={}",
            path.display(),
            project_note,
            if self.shell_policy.is_restrictive() {
                "on"
            } else {
                "off"
            },
            self.shell_policy.requires_all_commands_approved()
        ))
    }
}

/// Global rules evaluate before project rules — a trusted overlay may add
/// allows for its own tree, but first-match-wins means it can never weaken
/// a `deny` the user wrote in their global config.
fn merge_policy(
    global: Option<&file::FileConfig>,
    project: Option<&file::FileConfig>,
) -> Vec<crate::policy::PolicyRule> {
    let mut out = global.map(|f| f.policy.clone()).unwrap_or_default();
    out.extend(project.map(|f| f.policy.clone()).unwrap_or_default());
    out
}

fn shell_policy_from_parts(allowlist: Vec<String>, require_approval: bool) -> ShellPolicy {
    ShellPolicy::new(allowlist, require_approval)
}

#[cfg(test)]
mod tests {
    #[test]
    fn context_window_known_models() {
        assert_eq!(super::model_context_window("glm-4.6"), Some(204_800));
        assert_eq!(super::model_context_window("glm-4.5-air"), Some(131_072));
        assert_eq!(
            super::model_context_window("kimi-k2-0905-preview"),
            Some(262_144)
        );
        assert_eq!(super::model_context_window("kimi-k2-0711"), Some(131_072));
        assert_eq!(super::model_context_window("MiniMax-M2.1"), Some(204_800));
        assert_eq!(super::model_context_window("some-other-model"), None);
        // Vercel AI Gateway slugs resolve through the same entries.
        assert_eq!(super::model_context_window("zai/glm-4.6"), Some(204_800));
        assert_eq!(
            super::model_context_window("anthropic/claude-sonnet-5"),
            Some(1_048_576)
        );
        assert_eq!(
            super::model_context_window("anthropic/claude-sonnet-4.6"),
            Some(200_000)
        );
    }

    #[test]
    fn context_window_glm_5_family_uses_the_longest_prefix() {
        // Verified against docs.z.ai model pages (2026-12-21). The 5.x line
        // splits 1M / 200K, and every variant also starts with `glm-5` — a
        // first-match table would hand `glm-5.3-flash` its family's 200K and
        // silently compact ~5x too early. This is why the lookup is
        // longest-prefix rather than most-specific-first ordering.
        assert_eq!(
            super::model_context_window("glm-5.3-flash"),
            Some(1_048_576)
        );
        assert_eq!(
            super::model_context_window("glm-5.3-flashx"),
            Some(1_048_576)
        );
        assert_eq!(
            super::model_context_window("glm-5.3-flashx-legal"),
            Some(1_048_576)
        );
        assert_eq!(super::model_context_window("glm-5.3"), Some(1_048_576));
        assert_eq!(super::model_context_window("glm-5.4"), Some(1_048_576));
        assert_eq!(super::model_context_window("glm-5.2"), Some(1_048_576));
        assert_eq!(super::model_context_window("glm-5.1"), Some(204_800));
        assert_eq!(super::model_context_window("glm-5"), Some(204_800));
        assert_eq!(super::model_context_window("glm-4.7"), Some(204_800));
        // Unpublished variant falls back to the family prefix (under-use is
        // safe; over-running a window is not).
        assert_eq!(super::model_context_window("glm-5-turbo"), Some(204_800));
        // Case-insensitive, like the rest of the table.
        assert_eq!(
            super::model_context_window("GLM-5.3-Flash"),
            Some(1_048_576)
        );
    }

    use super::*;

    #[test]
    fn shell_policy_from_parts_matches_shell_policy_new() {
        let a = shell_policy_from_parts(vec!["cargo ".into()], true);
        let b = ShellPolicy::new(vec!["cargo ".into()], true);
        assert_eq!(a, b);
    }
}

/// `[skills]` from config file (defaults: enabled, no extra paths).
pub fn skills_settings() -> (bool, Vec<PathBuf>) {
    let file = file::load_config_file().ok().flatten();
    let sec = file.as_ref().and_then(|f| f.skills.as_ref());
    (
        sec.map(|s| s.enabled).unwrap_or(true),
        sec.map(|s| s.paths.clone()).unwrap_or_default(),
    )
}

/// Resolve a read path against the workdir OR any configured extra read root
/// (`extra_read_dirs` / `--add-dir` — read-only widening; writes stay workdir).
pub fn validate_read_path(
    workdir: &Path,
    extra_roots: &[PathBuf],
    user_path: &Path,
) -> Result<PathBuf> {
    match validate_work_path(workdir, user_path) {
        Ok(p) => Ok(p),
        Err(work_err) => {
            if extra_roots.is_empty() {
                return Err(work_err);
            }
            let joined = if user_path.is_absolute() {
                user_path.to_path_buf()
            } else {
                workdir.join(user_path)
            };
            let canonical = joined
                .canonicalize()
                .with_context(|| format!("path not found: {}", user_path.display()))?;
            for root in extra_roots {
                let root = root.canonicalize().unwrap_or_else(|_| root.clone());
                if canonical.starts_with(&root) {
                    return Ok(canonical);
                }
            }
            Err(work_err)
        }
    }
}

/// Resolve a path for reading or listing (target must exist on disk).
pub fn validate_work_path(workdir: &Path, user_path: &Path) -> Result<PathBuf> {
    let joined = if user_path.is_absolute() {
        user_path.to_path_buf()
    } else {
        workdir.join(user_path)
    };
    let canonical = joined
        .canonicalize()
        .with_context(|| format!("path not found: {}", user_path.display()))?;
    let work = workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf());
    if !canonical.starts_with(&work) {
        bail!("path escapes workdir: {}", user_path.display());
    }
    Ok(canonical)
}

/// Resolve a path for writing a new file (target may not exist yet).
pub fn resolve_work_output_path(workdir: &Path, user_path: &Path) -> Result<PathBuf> {
    if user_path.is_absolute() {
        let work = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        let target = user_path.to_path_buf();
        if target.exists() {
            let canon = target
                .canonicalize()
                .with_context(|| format!("path {}", target.display()))?;
            if !canon.starts_with(&work) {
                bail!("path escapes workdir: {}", user_path.display());
            }
            return Ok(canon);
        }
        if let Some(parent) = target.parent() {
            let parent_canon = parent
                .canonicalize()
                .unwrap_or_else(|_| parent.to_path_buf());
            if !parent_canon.starts_with(&work) {
                bail!("path escapes workdir: {}", user_path.display());
            }
        }
        return Ok(target);
    }
    use std::path::Component;
    let mut acc = workdir.to_path_buf();
    let mut depth = 0usize;
    for comp in user_path.components() {
        match comp {
            Component::ParentDir => {
                if depth == 0 {
                    bail!("path escapes workdir: {}", user_path.display());
                }
                depth -= 1;
                acc.pop();
            }
            Component::Normal(c) => {
                depth += 1;
                acc.push(c);
            }
            Component::CurDir => {}
            _ => bail!("invalid path: {}", user_path.display()),
        }
    }
    if acc.exists() {
        let work = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        let canon = acc
            .canonicalize()
            .with_context(|| format!("path {}", acc.display()))?;
        if !canon.starts_with(&work) {
            bail!("path escapes workdir: {}", user_path.display());
        }
        return Ok(canon);
    }
    Ok(acc)
}

#[cfg(test)]
mod path_tests {
    use std::fs;

    use super::*;

    #[test]
    fn resolve_output_allows_new_file() {
        let dir = std::env::temp_dir().join(format!("freeloop-path-out-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = resolve_work_output_path(&dir, Path::new("out/new.md")).unwrap();
        assert_eq!(path, dir.join("out/new.md"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_output_rejects_parent_escape() {
        let dir = std::env::temp_dir().join(format!("freeloop-path-esc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let err = resolve_work_output_path(&dir, Path::new("../escape.md"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("escapes workdir"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_output_absolute_new_file_under_workdir() {
        let dir = std::env::temp_dir().join(format!("freeloop-path-abs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("new.md");
        let path = resolve_work_output_path(&dir, &target).unwrap();
        assert_eq!(path, target);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_path_accepts_extra_root_rejects_outsiders() {
        let base = std::env::temp_dir().join(format!("freeloop-rr-{}", std::process::id()));
        let work = base.join("work");
        let extra = base.join("extra");
        let outside = base.join("outside");
        for d in [&work, &extra, &outside] {
            let _ = fs::remove_dir_all(d);
            fs::create_dir_all(d).unwrap();
        }
        fs::write(work.join("in.txt"), "w").unwrap();
        fs::write(extra.join("lib.rs"), "e").unwrap();
        fs::write(outside.join("secret.txt"), "s").unwrap();
        let roots = vec![extra.clone()];

        // workdir path still resolves
        assert_eq!(
            validate_read_path(&work, &roots, Path::new("in.txt")).unwrap(),
            work.join("in.txt").canonicalize().unwrap()
        );
        // extra root resolves (absolute + relative-looking abs path)
        assert_eq!(
            validate_read_path(&work, &roots, &extra.join("lib.rs")).unwrap(),
            extra.join("lib.rs").canonicalize().unwrap()
        );
        // outside both roots → reject
        let err = validate_read_path(&work, &roots, &outside.join("secret.txt"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("escapes workdir"), "{err}");
        // `..` climbing out of the extra root → reject
        let err = validate_read_path(&work, &roots, &extra.join("../outside/secret.txt"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("escapes workdir"), "{err}");
        let _ = fs::remove_dir_all(&base);
    }
}
#[cfg(test)]
mod endpoint_tests {
    use super::*;
    use std::collections::BTreeMap;

    fn cfg() -> AppConfig {
        AppConfig {
            provider: Provider::Glm,
            model: "glm-4.6".into(),
            base_url: "https://custom.example/v1".into(),
            api_key: "k".into(),
            endpoints: BTreeMap::from([(Provider::Kimi, "https://api.kimi.ai/coding/v1".into())]),
            ..AppConfig::test()
        }
    }

    #[test]
    fn endpoint_for_prefers_active_then_override_then_default() {
        let c = cfg();
        // Active provider: explicit base_url always wins.
        assert_eq!(c.endpoint_for(Provider::Glm), "https://custom.example/v1");
        // `[endpoints]` override for a non-active provider.
        assert_eq!(
            c.endpoint_for(Provider::Kimi),
            "https://api.kimi.ai/coding/v1"
        );
        // No override → provider default.
        assert_eq!(
            c.endpoint_for(Provider::Minimax),
            Provider::Minimax.default_base_url()
        );
    }

    #[test]
    fn startup_base_url_honors_endpoints_for_active_provider() {
        // Regression: `load` used to ignore `[endpoints]` for the startup
        // provider, so `--provider kimi` hit api.moonshot.ai even when the
        // file pinned api.kimi.ai/coding — a valid coding key then 401s.
        let file = file::FileConfig {
            endpoints: Some(BTreeMap::from([(
                "kimi".into(),
                "https://api.kimi.ai/coding/v1".into(),
            )])),
            ..Default::default()
        };
        assert_eq!(
            resolve_base_url(&ModelFlags::default(), Some(&file), Provider::Kimi),
            "https://api.kimi.ai/coding/v1"
        );
        // Explicit file base_url still wins for the active provider.
        let file = file::FileConfig {
            base_url: Some("https://custom.example/v1".into()),
            endpoints: Some(BTreeMap::from([(
                "kimi".into(),
                "https://api.kimi.ai/coding/v1".into(),
            )])),
            ..Default::default()
        };
        assert_eq!(
            resolve_base_url(&ModelFlags::default(), Some(&file), Provider::Kimi),
            "https://custom.example/v1"
        );
        // No override anywhere → provider default.
        assert_eq!(
            resolve_base_url(&ModelFlags::default(), None, Provider::Kimi),
            Provider::Kimi.default_base_url()
        );
    }

    #[test]
    fn provider_id_roundtrip() {
        for p in [
            Provider::Glm,
            Provider::Kimi,
            Provider::Minimax,
            Provider::Vercel,
        ] {
            assert_eq!(Provider::from_id(p.id()), Some(p));
        }
        assert_eq!(Provider::from_id("bogus"), None);
    }
}
