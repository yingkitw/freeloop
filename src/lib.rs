#[cfg(feature = "acp")]
pub mod acp;
pub mod agent;
pub mod audit;
pub mod chat;
pub mod cli;
pub mod commands;
pub mod config;
pub mod doctor;
pub mod error_log;
pub mod exec;
pub mod install;
pub mod policy;
pub mod lsp;
pub mod mcp;
pub mod mentions;
pub mod memory;
pub mod migrate;
pub mod opencode;
pub mod paths;
pub mod provider;
pub mod session;
pub mod skills;
pub mod tools;
pub mod tui;

#[cfg(test)]
pub mod verify;

use anyhow::Result;

use crate::cli::{Command, ImportSource};
use crate::config::AppConfig;

/// Shared async runtime for all entry points (TUI, ACP, headless exec).
///
/// Two worker threads are enough: one agent turn is in flight at a time and
/// blocking work (shell commands, file tools) goes through `spawn_blocking`'s
/// separate pool. Capping workers keeps startup and idle RSS flat on many-core
/// machines instead of spawning `num_cpus` threads.
pub fn agent_runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("freeloop")
        .enable_all()
        .build()?)
}

pub fn run() -> Result<()> {
    let _background_cleanup = tools::BackgroundCleanup;
    let cli = cli::Cli::parse();
    let result = (|| {
        match cli.command.unwrap_or(Command::Tui) {
            Command::Tui => tui::run(AppConfig::load(&cli.model, cli.auto_migrate)?),
            Command::Acp { protocol } => {
                #[cfg(feature = "acp")]
                {
                    let cfg = AppConfig::load(&cli.model, cli.auto_migrate)?;
                    let rt = agent_runtime()?;
                    rt.block_on(acp::serve(cfg, protocol))
                        .map_err(|e| anyhow::anyhow!("{e}"))
                }
                #[cfg(not(feature = "acp"))]
                {
                    let _ = protocol;
                    anyhow::bail!("ACP support disabled; rebuild with `--features acp`")
                }
            }
            Command::Import { source } => match source {
                ImportSource::Opencode { config, project } => opencode::import(config, project),
            },
            Command::Migrate {
                dry_run,
                from,
                check,
            } => {
                if check {
                    // Journey: `doctor --check` on a machine freeloop cannot
                    // self-configure should still diagnose — print the setup
                    // steps, then the underlying reason.
                    match AppConfig::load(&cli.model, cli.auto_migrate) {
                        Ok(cfg) => doctor::run_check(&cfg),
                        Err(e) => {
                            println!("{}", migrate::manual_setup_steps());
                            Err(e)
                        }
                    }
                } else {
                    migrate::run_migrate(dry_run, from.as_deref())
                }
            }
            Command::Add { source } => install::add(&source).map(|r| println!("{r}")),
            Command::Exec {
                prompt,
                json,
                jsonl,
                approve_shell,
                output_schema,
            } => {
                let cfg = AppConfig::load(&cli.model, cli.auto_migrate)?;
                exec::run_prompt_blocking(cfg, prompt, json, jsonl, approve_shell, output_schema)
            }
        }
    })();
    if let Err(error) = &result {
        error_log::log_error("cli", &format!("{error:#}"));
    }
    result
}
