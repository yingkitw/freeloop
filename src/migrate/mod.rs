mod profile;
mod scan;
mod write;

pub(crate) use profile::provider_from_base_url;
pub use profile::{Keys, ModelProfile, infer_provider_from_env, map_opencode_provider_id};
pub use scan::{DetectedTool, format_scan_report, scan_local_tools};
pub use write::{config_lines, write_config};

use std::fs;

use anyhow::{Context, Result};

use crate::config::config_path;
use crate::opencode;

/// If `~/.config/freeloop/config.toml` is missing, import from the best local agent config found.
pub fn bootstrap_if_needed() -> Result<Option<String>> {
    if config_path().exists() {
        return Ok(None);
    }
    let Some(tool) = pick_best(scan_local_tools()) else {
        return Ok(None);
    };
    eprintln!(
        "freeloop: no config.toml — migrating from {} ({})",
        tool.name,
        tool.config_path.display()
    );
    apply_tool(&tool)?;
    Ok(Some(tool.name.to_string()))
}

pub fn run_migrate(dry_run: bool, only: Option<&str>) -> Result<()> {
    let tools = scan_local_tools();
    if dry_run {
        println!("{}", format_scan_report(&tools));
        return Ok(());
    }
    let tools: Vec<_> = if let Some(name) = only {
        tools
            .into_iter()
            .filter(|t| t.name.eq_ignore_ascii_case(name))
            .collect()
    } else {
        tools
    };
    let Some(tool) = pick_best(tools) else {
        // Fresh-machine journey: the launch error told the user to run
        // `freeloop migrate` — arriving here must NOT dead-end. Interactive
        // setup when a terminal answers; exact manual steps otherwise.
        // (`--from <tool>` is explicit intent — keep the specific error.)
        if only.is_some() {
            anyhow::bail!(
                "no recognizable agent config on this machine; set API keys and --model manually"
            );
        }
        return bootstrap_fresh_machine();
    };
    if dry_run {
        return Ok(());
    }
    apply_tool(&tool)?;
    println!(
        "Migrated settings from {} → {}",
        tool.name,
        config_path().display()
    );
    Ok(())
}

/// Manual setup steps — printed whenever freeloop cannot self-configure.
pub(crate) fn manual_setup_steps() -> String {
    let mut s = String::from("freeloop is not configured yet. Two ways to set it up:\n\n");
    s.push_str("1) Import from an existing agent CLI (if you have one):\n");
    s.push_str("       freeloop migrate\n\n");
    s.push_str("2) Manual setup:\n");
    s.push_str("       - Put an API key in the environment:\n");
    s.push_str("           ZAI_API_KEY        (glm — Z.ai GLM)\n");
    s.push_str("           MOONSHOT_API_KEY   (kimi — Moonshot)\n");
    s.push_str("           MINIMAX_API_KEY    (minimax)\n");
    s.push_str("           AI_GATEWAY_API_KEY (vercel — Vercel AI Gateway)\n");
    s.push_str("       - or write ~/.config/freeloop/config.toml:\n");
    s.push_str("           provider = \"glm\"\n");
    s.push_str("           model = \"glm-4.6\"\n");
    s.push_str("           [keys]\n");
    s.push_str("           glm = \"...\"\n");
    s.push_str("       - Then run: freeloop\n\n");
    s.push_str("Or pass everything on the command line:\n");
    s.push_str("       freeloop --provider kimi --kimi-api-key KEY --model kimi-k2-0905-preview\n");
    s
}

/// Fresh-machine onboarding: no importable tool config exists. Interactive
/// (TTY) — three questions, then config.toml; non-TTY — the manual steps.
fn bootstrap_fresh_machine() -> Result<()> {
    use crate::config::Provider;
    use std::io::IsTerminal;
    use std::io::Write;

    if !std::io::stdin().is_terminal() {
        println!("{}", manual_setup_steps());
        anyhow::bail!("freeloop is not configured yet — follow the steps above");
    }
    println!("No existing agent config found — set freeloop up (2 questions).");
    println!("  1) glm (Z.ai GLM)   — ZAI_API_KEY");
    println!("  2) kimi (Moonshot)  — MOONSHOT_API_KEY");
    println!("  3) minimax          — MINIMAX_API_KEY");
    println!("  4) vercel (AI Gateway) — AI_GATEWAY_API_KEY");
    print!("Provider [1-4, enter=1]: ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let provider = match line.trim() {
        "2" | "kimi" => Provider::Kimi,
        "3" | "minimax" => Provider::Minimax,
        "4" | "vercel" => Provider::Vercel,
        _ => Provider::Glm,
    };
    print!("Model [enter = {}]: ", provider.default_model());
    let _ = std::io::stdout().flush();
    let mut model_line = String::new();
    std::io::stdin().read_line(&mut model_line)?;
    let model = model_line.trim();
    let model = if model.is_empty() {
        provider.default_model()
    } else {
        model
    };

    crate::config::save_provider_choice(provider, model)?;
    println!("wrote {}", crate::config::config_path().display());
    match std::env::var(provider.env_var()) {
        Ok(_) => println!("{} is set — run `freeloop` to start.", provider.env_var()),
        Err(_) => {
            println!(
                "{} is not set. Either export it, or add this to the config file:",
                provider.env_var()
            );
            println!("  [keys]");
            println!("  {} = \"...\"", provider.id());
        }
    }
    Ok(())
}

fn pick_best(tools: Vec<DetectedTool>) -> Option<DetectedTool> {
    const ORDER: &[&str] = &["opencode", "claude-code", "codex", "aider", "pi", "cursor"];
    for name in ORDER {
        if let Some(t) = tools
            .iter()
            .find(|t| t.name == *name && t.profile.is_some())
        {
            return Some(t.clone());
        }
    }
    tools.into_iter().find(|t| t.profile.is_some())
}

fn apply_tool(tool: &DetectedTool) -> Result<()> {
    match tool.name {
        "opencode" => opencode::import(
            Some(tool.config_path.clone()),
            opencode::discover_project_opencode()?,
        ),
        other => {
            let profile = tool
                .profile
                .clone()
                .context(format!("{other} has no model profile to import"))?;
            let cfg_path = config_path();
            let dir = cfg_path.parent().context("config directory")?;
            fs::create_dir_all(dir)?;
            write_config(&profile, dir)?;
            if let Some(mcp) = &tool.mcp_json {
                crate::config::write_private_file(
                    &dir.join("mcp.json"),
                    &serde_json::to_string_pretty(mcp)?,
                )?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tool(name: &'static str, with_profile: bool) -> DetectedTool {
        DetectedTool {
            name,
            config_path: PathBuf::from(format!("/fake/{name}")),
            installed: true,
            profile: with_profile.then(ModelProfile::default),
            mcp_json: None,
        }
    }

    #[test]
    fn pick_best_prefers_opencode_over_others() {
        let picked = pick_best(vec![tool("aider", true), tool("opencode", true)]).unwrap();
        assert_eq!(picked.name, "opencode");
    }

    #[test]
    fn pick_best_follows_declared_order() {
        // claude-code outranks aider and pi regardless of input order.
        let picked = pick_best(vec![
            tool("pi", true),
            tool("aider", true),
            tool("claude-code", true),
        ])
        .unwrap();
        assert_eq!(picked.name, "claude-code");
        // codex sits between claude-code and aider.
        let picked = pick_best(vec![tool("aider", true), tool("codex", true)]).unwrap();
        assert_eq!(picked.name, "codex");
    }

    #[test]
    fn pick_best_falls_back_to_any_tool_with_profile() {
        // A tool outside the priority list still wins when it has a profile
        // and ordered candidates do not.
        let picked = pick_best(vec![tool("opencode", false), tool("cursor", true)]).unwrap();
        assert_eq!(picked.name, "cursor");
    }

    #[test]
    fn pick_best_returns_none_without_profiles() {
        assert!(pick_best(vec![tool("opencode", false), tool("pi", false)]).is_none());
        assert!(pick_best(vec![]).is_none());
    }
}
