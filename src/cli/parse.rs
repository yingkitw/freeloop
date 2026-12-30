//! Argument parsing for the CLI: token handling, the global-flag pass, and
//! the per-subcommand parsers. The surface (types, help text, `Cli::parse`)
//! lives in the parent module.

use std::ffi::OsStr;

use super::*;

impl Cli {
    /// `env` resolves the API-key fallbacks (`ZAI_API_KEY` → `--glm-api-key`,
    /// …) for flags absent from the command line; a set-but-empty value
    /// counts as present, as with clap's `env =`.
    pub fn try_parse_from(
        bin: &str,
        args: &[OsString],
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, CliExit> {
        let texts: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let mut f = Flags::default();
        // First pass: consume the global flags wherever they appear and hand
        // the subcommand its own tokens (`rest`) for the second pass.
        let mut path: Option<&'static str> = None;
        let mut rest: Vec<OsString> = Vec::new();
        // Help wins over anything after it; tokens before it still validate.
        let mut help_at: Option<usize> = None;
        let mut only_values = false;
        let mut i = 0;
        while i < args.len() {
            let text = texts[i].as_str();
            if only_values || !is_flag_like(text) {
                match path {
                    None if text == "help" => {
                        let asked: Vec<String> = texts[i + 1..].to_vec();
                        let asked: Vec<&str> = asked.iter().map(String::as_str).collect();
                        return Err(help(bin, &asked).map_or_else(
                            || {
                                usage_error(
                                    format!(
                                        "unrecognized subcommand '{}'",
                                        asked.last().copied().unwrap_or_default()
                                    ),
                                    Some(usage_line(bin, &[TOP_USAGE])),
                                )
                            },
                            CliExit::Stdout,
                        ));
                    }
                    None => {
                        path = Some(match text {
                            "tui" | "run" => "tui",
                            "acp" => "acp",
                            "import" => "import",
                            "migrate" | "doctor" => "migrate",
                            "add" => "add",
                            "exec" => "exec",
                            other => {
                                return Err(usage_error(
                                    format!("unrecognized subcommand '{other}'"),
                                    Some(usage_line(bin, &[TOP_USAGE])),
                                ));
                            }
                        });
                    }
                    Some(_) => rest.push(args[i].clone()),
                }
                i += 1;
                continue;
            }
            if text == "--" {
                only_values = true;
                if path.is_some() {
                    rest.push(args[i].clone());
                }
                i += 1;
                continue;
            }
            let (name, inline) = split_flag(text);
            i += 1;
            match name {
                "h" if text.starts_with("-h") => {
                    help_at = Some(rest.len());
                    break;
                }
                "help" if inline.is_none() => {
                    help_at = Some(rest.len());
                    break;
                }
                "help" => {
                    return Err(unexpected_value(
                        inline.unwrap_or_default(),
                        "--help",
                        help_flag_usage(bin, path, &rest),
                    ));
                }
                "V" if path.is_none() && text.starts_with("-V") => {
                    return Err(CliExit::Stdout(VERSION.to_string()));
                }
                "version" if path.is_none() && inline.is_none() => {
                    return Err(CliExit::Stdout(VERSION.to_string()));
                }
                "version" if path.is_none() => {
                    return Err(unexpected_value(
                        inline.unwrap_or_default(),
                        "--version",
                        usage_line(bin, &["--version"]),
                    ));
                }
                "provider" => {
                    let v = text_value(args, &mut i, inline, "--provider <PROVIDER>")?;
                    let p = Provider::from_id(&v)
                        .ok_or_else(|| invalid_value(&v, "--provider <PROVIDER>", PROVIDERS))?;
                    once(&mut f.provider, p, bin, TOP_USAGE, "--provider <PROVIDER>")?;
                }
                "model" => {
                    let v = text_value(args, &mut i, inline, "--model <MODEL>")?;
                    once(&mut f.model, v, bin, TOP_USAGE, "--model <MODEL>")?;
                }
                "fallback-model" => {
                    let v = text_value(args, &mut i, inline, "--fallback-model <FALLBACK_MODEL>")?;
                    once(
                        &mut f.fallback_model,
                        v,
                        bin,
                        TOP_USAGE,
                        "--fallback-model <FALLBACK_MODEL>",
                    )?;
                }
                "weak-model" => {
                    let v = text_value(args, &mut i, inline, "--weak-model <WEAK_MODEL>")?;
                    once(
                        &mut f.weak_model,
                        v,
                        bin,
                        TOP_USAGE,
                        "--weak-model <WEAK_MODEL>",
                    )?;
                }
                "thinking" => {
                    let v = text_value(args, &mut i, inline, "--thinking <THINKING>")?;
                    once(&mut f.thinking, v, bin, TOP_USAGE, "--thinking <THINKING>")?;
                }
                "read-only" => {
                    flag_once(&mut f.read_only, inline, bin, TOP_USAGE, "", "--read-only")?
                }
                "trust" => flag_once(&mut f.trust, inline, bin, TOP_USAGE, "", "--trust")?,
                "add-dir" => f.add_dir.push(PathBuf::from(take_value(
                    args,
                    &mut i,
                    inline,
                    "--add-dir <PATH>",
                )?)),
                "base-url" => {
                    let v = text_value(args, &mut i, inline, "--base-url <BASE_URL>")?;
                    once(&mut f.base_url, v, bin, TOP_USAGE, "--base-url <BASE_URL>")?;
                }
                "workdir" => {
                    let v = take_value(args, &mut i, inline, "--workdir <WORKDIR>")?;
                    once(
                        &mut f.workdir,
                        PathBuf::from(v),
                        bin,
                        TOP_USAGE,
                        "--workdir <WORKDIR>",
                    )?;
                }
                "glm-api-key" => {
                    let v = text_value(args, &mut i, inline, "--glm-api-key <GLM_API_KEY>")?;
                    once(
                        &mut f.glm_api_key,
                        v,
                        bin,
                        TOP_USAGE,
                        "--glm-api-key <GLM_API_KEY>",
                    )?;
                }
                "kimi-api-key" => {
                    let v = text_value(args, &mut i, inline, "--kimi-api-key <KIMI_API_KEY>")?;
                    once(
                        &mut f.kimi_api_key,
                        v,
                        bin,
                        TOP_USAGE,
                        "--kimi-api-key <KIMI_API_KEY>",
                    )?;
                }
                "minimax-api-key" => {
                    let v =
                        text_value(args, &mut i, inline, "--minimax-api-key <MINIMAX_API_KEY>")?;
                    once(
                        &mut f.minimax_api_key,
                        v,
                        bin,
                        TOP_USAGE,
                        "--minimax-api-key <MINIMAX_API_KEY>",
                    )?;
                }
                "vercel-api-key" => {
                    let v = text_value(args, &mut i, inline, "--vercel-api-key <VERCEL_API_KEY>")?;
                    once(
                        &mut f.vercel_api_key,
                        v,
                        bin,
                        TOP_USAGE,
                        "--vercel-api-key <VERCEL_API_KEY>",
                    )?;
                }
                "auto-migrate" if path.is_none() => {
                    flag_once(
                        &mut f.auto_migrate,
                        inline,
                        bin,
                        TOP_USAGE,
                        "",
                        "--auto-migrate",
                    )?;
                }
                _ if path.is_none() => return Err(unexpected(bin, TOP_USAGE, text)),
                _ => rest.push(args[i - 1].clone()),
            }
        }
        // Errors in the tokens before `--help` win over it; the end-of-parse
        // checks (required args, conflicts) never run when help was asked for.
        let validate = help_at.is_none();
        let pre = &rest[..help_at.unwrap_or(rest.len())];
        let command = match path {
            None => None,
            Some("tui") => {
                reject_rest(bin, "tui [OPTIONS]", pre)?;
                Some(Command::Tui)
            }
            Some("acp") => Some(parse_acp(bin, pre)?),
            Some("exec") => Some(parse_exec(bin, pre, validate)?),
            Some("migrate") => Some(parse_migrate(bin, pre, validate)?),
            Some("add") => Some(parse_add(bin, pre, validate)?),
            Some("import") => Some(parse_import(bin, pre, validate)?),
            Some(_) => unreachable!("subcommand names are validated above"),
        };
        if help_at.is_some() {
            return Err(CliExit::Stdout(help_in(bin, path, pre)));
        }
        if f.glm_api_key.is_none() {
            f.glm_api_key = env("ZAI_API_KEY");
        }
        if f.kimi_api_key.is_none() {
            f.kimi_api_key = env("MOONSHOT_API_KEY");
        }
        if f.minimax_api_key.is_none() {
            f.minimax_api_key = env("MINIMAX_API_KEY");
        }
        if f.vercel_api_key.is_none() {
            // Vercel's own env spelling — the flag is named for the provider
            // id, like `--glm-api-key`/`ZAI_API_KEY`.
            f.vercel_api_key = env("AI_GATEWAY_API_KEY");
        }
        Ok(Self {
            command,
            model: ModelFlags {
                provider: f.provider,
                model: f.model,
                fallback_model: f.fallback_model,
                weak_model: f.weak_model,
                thinking: f.thinking,
                read_only: f.read_only,
                trust: f.trust,
                add_dir: f.add_dir,
                base_url: f.base_url,
                workdir: f.workdir.unwrap_or_else(|| PathBuf::from(".")),
                glm_api_key: f.glm_api_key,
                kimi_api_key: f.kimi_api_key,
                minimax_api_key: f.minimax_api_key,
                vercel_api_key: f.vercel_api_key,
            },
            // `--auto-migrate` only ever turns the default (on) back on.
            auto_migrate: true,
        })
    }
}

fn is_flag_like(text: &str) -> bool {
    text.starts_with('-') && text.len() > 1
}

/// (`name`, inline value) for one token: `--model=x` → (`model`, `x`),
/// `-px` / `-p=x` → (`p`, `x`). A token that is not a flag comes back whole.
fn split_flag(text: &str) -> (&str, Option<&str>) {
    if let Some(long) = text.strip_prefix("--") {
        return match long.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (long, None),
        };
    }
    let short = text
        .strip_prefix('-')
        .and_then(|_| text.get(1..2).filter(|s| s.is_ascii()));
    match (short, text.get(2..)) {
        (Some(short), rest) => {
            let rest = rest.unwrap_or("");
            let inline = rest
                .strip_prefix('=')
                .or_else(|| (!rest.is_empty()).then_some(rest));
            (short, inline)
        }
        _ => (text, None),
    }
}

#[cfg(unix)]
fn inline_os_value(token: &OsStr, flag: &str) -> Option<OsString> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let rest = token.as_bytes().strip_prefix(flag.as_bytes())?;
    let value = rest.strip_prefix(b"=").unwrap_or(rest);
    Some(OsString::from_vec(value.to_vec()))
}

#[cfg(windows)]
fn inline_os_value(token: &OsStr, flag: &str) -> Option<OsString> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let token: Vec<u16> = token.encode_wide().collect();
    let flag: Vec<u16> = flag.encode_utf16().collect();
    let rest = token.strip_prefix(flag.as_slice())?;
    let value = rest.strip_prefix(&[b'=' as u16]).unwrap_or(rest);
    Some(OsString::from_wide(value))
}

#[cfg(not(any(unix, windows)))]
fn inline_os_value(token: &OsStr, flag: &str) -> Option<OsString> {
    let rest = token.to_str()?.strip_prefix(flag)?;
    Some(OsString::from(rest.strip_prefix('=').unwrap_or(rest)))
}

fn take_value(
    args: &[OsString],
    i: &mut usize,
    inline: Option<&str>,
    spec: &str,
) -> Result<OsString, CliExit> {
    if inline.is_some() {
        let flag = spec.split_ascii_whitespace().next().unwrap_or_default();
        let option = i.checked_sub(1).and_then(|index| args.get(index));
        return Ok(option
            .and_then(|token| inline_os_value(token, flag))
            .unwrap_or_else(|| OsString::from(inline.unwrap_or_default())));
    }
    let value = match args.get(*i) {
        Some(v) if !is_flag_like(&v.to_string_lossy()) => {
            *i += 1;
            v.clone()
        }
        _ => {
            return Err(usage_error(
                format!("a value is required for '{spec}' but none was supplied"),
                None,
            ));
        }
    };
    Ok(value)
}

fn text_value(
    args: &[OsString],
    i: &mut usize,
    inline: Option<&str>,
    spec: &str,
) -> Result<String, CliExit> {
    take_value(args, i, inline, spec)?
        .into_string()
        .map_err(|_| usage_error(format!("invalid UTF-8 value for '{spec}'"), None))
}

/// Assign an option's one allowed occurrence.
fn once<T>(
    slot: &mut Option<T>,
    value: T,
    bin: &str,
    usage: &str,
    spec: &str,
) -> Result<(), CliExit> {
    if slot.is_some() {
        return Err(usage_error(
            format!("the argument '{spec}' cannot be used multiple times"),
            Some(usage_line(bin, &[usage])),
        ));
    }
    *slot = Some(value);
    Ok(())
}

/// Raise a boolean flag's one allowed occurrence. `smart` is the context's
/// required-args prefix clap prints when the flag carries an inline value.
fn flag_once(
    seen: &mut bool,
    inline: Option<&str>,
    bin: &str,
    usage: &str,
    smart: &str,
    name: &str,
) -> Result<(), CliExit> {
    match inline {
        Some(v) => Err(usage_error(
            format!("unexpected value '{v}' for '{name}' found; no more were expected"),
            Some(usage_line(bin, &[smart, name])),
        )),
        None if *seen => Err(usage_error(
            format!("the argument '{name}' cannot be used multiple times"),
            Some(usage_line(bin, &[usage])),
        )),
        None => {
            *seen = true;
            Ok(())
        }
    }
}

fn usage_line(bin: &str, parts: &[&str]) -> String {
    let mut out = bin.to_string();
    for part in parts.iter().filter(|p| !p.is_empty()) {
        out.push(' ');
        out.push_str(part);
    }
    out
}

fn error_text(msg: String, usage: Option<String>, tip: Option<String>) -> CliExit {
    let mut out = format!("error: {msg}\n");
    if let Some(t) = tip {
        out.push_str(&format!("\n  tip: {t}\n"));
    }
    if let Some(u) = usage {
        out.push_str(&format!("\nUsage: {u}\n"));
    }
    out.push_str(&format!("\n{HINT}\n"));
    CliExit::Stderr(out)
}

fn usage_error(msg: String, usage: Option<String>) -> CliExit {
    error_text(msg, usage, None)
}

fn invalid_value(value: &str, spec: &str, possible: &str) -> CliExit {
    usage_error(
        format!("invalid value '{value}' for '{spec}'\n  [possible values: {possible}]"),
        None,
    )
}

fn unexpected_value(value: &str, flag: &str, usage: String) -> CliExit {
    usage_error(
        format!("unexpected value '{value}' for '{flag}' found; no more were expected"),
        Some(usage),
    )
}

/// clap's usage line for an inline value on the help flag: the context's
/// required arguments around `--help`.
fn help_flag_usage(bin: &str, path: Option<&str>, rest: &[OsString]) -> String {
    let opencode_first = || {
        rest.first()
            .is_some_and(|r| r.to_string_lossy() == "opencode")
    };
    let parts: &[&str] = match path {
        None => &["--help"],
        Some("tui") => &["tui", "--help"],
        Some("acp") => &["acp", "--help"],
        Some("migrate") => &["migrate", "--help"],
        Some("add") => &["add", "--help", "<SOURCE>"],
        Some("import") if opencode_first() => &["import", "opencode", "--help"],
        Some("import") => &["import", "--help", "<COMMAND>"],
        Some("exec") => &["exec", "-p <PROMPT>", "--help"],
        Some(_) => &[],
    };
    usage_line(bin, parts)
}

fn unexpected(bin: &str, usage: &str, raw: &str) -> CliExit {
    error_text(
        format!("unexpected argument '{raw}' found"),
        Some(usage_line(bin, &[usage])),
        None,
    )
}

/// Like [`unexpected`], with clap's hint for subcommands that take a value.
fn unexpected_with_tip(bin: &str, usage: &str, raw: &str) -> CliExit {
    let tip = is_flag_like(raw).then(|| format!("to pass '{raw}' as a value, use '-- {raw}'"));
    error_text(
        format!("unexpected argument '{raw}' found"),
        Some(usage_line(bin, &[usage])),
        tip,
    )
}

fn required(bin: &str, usage: &str, arg: &str) -> CliExit {
    usage_error(
        format!("the following required arguments were not provided:\n  {arg}"),
        Some(usage_line(bin, &[usage])),
    )
}

/// Help for `-h`/`--help` in the current context; `rest` may already hold the
/// nested `opencode` name under `import`.
fn help_in(bin: &str, path: Option<&str>, rest: &[OsString]) -> String {
    let mut asked: Vec<&str> = path.into_iter().collect();
    if asked.as_slice() == ["import"]
        && rest
            .first()
            .is_some_and(|r| r.to_string_lossy() == "opencode")
    {
        asked.push("opencode");
    }
    help(bin, &asked).unwrap_or_default()
}

/// `path` is the subcommand path (`[]`, `["exec"]`, `["import", "opencode"]`,
/// …). `None` for an unknown path.
fn help(bin: &str, path: &[&str]) -> Option<String> {
    let g = GLOBAL_OPTIONS;
    Some(match path {
        ["help"] => format!(
            "{HELP_HELP}\n\nUsage: {bin} help [COMMAND]...\n\nArguments:\n  [COMMAND]...  Print help for the subcommand(s)\n"
        ),
        [] => format!(
            "{ABOUT}\n\nUsage: {bin} [OPTIONS] [COMMAND]\n\nCommands:\n  tui      Interactive terminal UI (default) [alias: run]\n  acp      Agent Client Protocol server on stdio (for Zed, JetBrains, etc.)\n  import   Copy settings from OpenCode into the freeloop config directory\n  migrate  Scan this machine for agent configs and import the best match [alias: doctor]\n  add      Install skills/commands from a git repo or local directory\n  exec     Run one prompt without the TUI (stdout or JSON)\n  help     Print this message or the help of the given subcommand(s)\n\nOptions:\n{g}      --auto-migrate\n          On startup, import from OpenCode / Claude Code / Aider if config.toml is missing\n  -h, --help\n          Print help\n  -V, --version\n          Print version\n"
        ),
        ["tui"] | ["run"] => format!(
            "Interactive terminal UI (default)\n\nUsage: {bin} tui [OPTIONS]\n\nOptions:\n{g}{HELP_TAIL}"
        ),
        ["acp"] => format!(
            "Agent Client Protocol server on stdio (for Zed, JetBrains, etc.)\n\nUsage: {bin} acp [OPTIONS]\n\nOptions:\n      --protocol <PROTOCOL>\n          [default: v1] [possible values: {}]\n{g}{HELP_TAIL}",
            AcpProtocol::possible_values()
        ),
        ["migrate"] | ["doctor"] => format!(
            "Scan this machine for agent configs and import the best match\n\nUsage: {bin} migrate [OPTIONS]\n\nOptions:\n      --dry-run\n          \n      --check\n          Print setup health (config, keys, workdir, rg) without importing\n      --from <FROM>\n          Only migrate from this tool (opencode, claude-code, codex, aider, pi, cursor)\n{g}{HELP_TAIL}"
        ),
        ["add"] => format!(
            "Install skills/commands from a git repo or local directory\n\nUsage: {bin} add [OPTIONS] <SOURCE>\n\nArguments:\n  <SOURCE>  Git URL or local dir containing SKILL.md dirs and/or commands/*.md\n\nOptions:\n{g}{HELP_TAIL}"
        ),
        ["exec"] => format!(
            "Run one prompt without the TUI (stdout or JSON)\n\nUsage: {bin} exec [OPTIONS] -p <PROMPT>\n\nOptions:\n  -p <PROMPT>\n          Prompt text (non-interactive agent turn)\n      --json\n          Print `{{\"text\":...}}` instead of plain text\n      --jsonl\n          Stream machine-readable JSONL turn/item events instead of plain text\n      --approve-shell\n          Auto-approve shell commands (no TUI); allowlist still applies\n      --output-schema <SCHEMA>\n          Guide the reply with a JSON schema and require syntactically valid JSON\n{g}{HELP_TAIL}"
        ),
        ["import"] => format!(
            "Copy settings from OpenCode into the freeloop config directory\n\nUsage: {bin} import [OPTIONS] <COMMAND>\n\nCommands:\n  opencode  Model keys, MCP, skills paths, instructions/rules, hooks\n  help      Print this message or the help of the given subcommand(s)\n\nOptions:\n{g}{HELP_TAIL}"
        ),
        ["import", "opencode"] => format!(
            "Model keys, MCP, skills paths, instructions/rules, hooks\n\nUsage: {bin} import opencode [OPTIONS]\n\nOptions:\n      --config <CONFIG>\n          Global opencode config (default `~/.config/opencode/opencode.json`)\n      --project <PROJECT>\n          Project config to merge (walk cwd for `opencode.json` / `.opencode/opencode.json`)\n{g}{HELP_TAIL}"
        ),
        _ => return None,
    })
}

fn reject_rest(bin: &str, usage: &str, rest: &[OsString]) -> Result<(), CliExit> {
    match rest.first() {
        Some(tok) => Err(unexpected(bin, usage, &tok.to_string_lossy())),
        None => Ok(()),
    }
}

/// Walk a subcommand's tokens, handing each flag to `on` with the cursor for
/// reading its value. Positionals — and everything after `--` — arrive with
/// `name` equal to `raw`.
fn each_flag(
    toks: &[OsString],
    mut on: impl FnMut(&str, &str, Option<&str>, &mut usize) -> Result<(), CliExit>,
) -> Result<(), CliExit> {
    let mut only_values = false;
    let mut i = 0;
    while i < toks.len() {
        let raw = toks[i].to_string_lossy().into_owned();
        i += 1;
        if raw == "--" {
            only_values = true;
            continue;
        }
        let (name, inline) = if only_values {
            (raw.as_str(), None)
        } else {
            split_flag(&raw)
        };
        on(&raw, name, inline, &mut i)?;
    }
    Ok(())
}

fn parse_acp(bin: &str, toks: &[OsString]) -> Result<Command, CliExit> {
    const USAGE: &str = "acp [OPTIONS]";
    let mut protocol = None;
    each_flag(toks, |raw, name, inline, i| {
        match name {
            "protocol" => {
                let v = text_value(toks, i, inline, "--protocol <PROTOCOL>")?;
                let p = AcpProtocol::from_id(&v).ok_or_else(|| {
                    invalid_value(&v, "--protocol <PROTOCOL>", AcpProtocol::possible_values())
                })?;
                once(&mut protocol, p, bin, USAGE, "--protocol <PROTOCOL>")?;
            }
            _ => return Err(unexpected(bin, USAGE, raw)),
        }
        Ok(())
    })?;
    Ok(Command::Acp {
        protocol: protocol.unwrap_or_default(),
    })
}

fn parse_exec(bin: &str, toks: &[OsString], validate: bool) -> Result<Command, CliExit> {
    const USAGE: &str = "exec [OPTIONS] -p <PROMPT>";
    const SMART: &str = "exec -p <PROMPT>";
    let (mut prompt, mut json, mut jsonl, mut approve_shell, mut output_schema) =
        (None, false, false, false, None);
    let mut first_clash = None;
    each_flag(toks, |raw, name, inline, i| {
        match name {
            "p" => {
                let v = text_value(toks, i, inline, "-p <PROMPT>")?;
                once(&mut prompt, v, bin, USAGE, "-p <PROMPT>")?;
            }
            "json" => {
                flag_once(&mut json, inline, bin, USAGE, SMART, "--json")?;
                first_clash = first_clash.or(Some("--json"));
            }
            "jsonl" => {
                flag_once(&mut jsonl, inline, bin, USAGE, SMART, "--jsonl")?;
                first_clash = first_clash.or(Some("--jsonl"));
            }
            "approve-shell" => flag_once(
                &mut approve_shell,
                inline,
                bin,
                USAGE,
                SMART,
                "--approve-shell",
            )?,
            "output-schema" => {
                let v = text_value(toks, i, inline, "--output-schema <SCHEMA>")?;
                once(
                    &mut output_schema,
                    v,
                    bin,
                    USAGE,
                    "--output-schema <SCHEMA>",
                )?;
            }
            // An unknown long flag after one of exec's own options was
            // accepted shortens the usage to the required args, as in clap;
            // anything else keeps the full usage.
            _ => {
                let provided =
                    prompt.is_some() || json || jsonl || approve_shell || output_schema.is_some();
                let usage = if provided && raw.starts_with("--") {
                    SMART
                } else {
                    USAGE
                };
                return Err(unexpected(bin, usage, raw));
            }
        }
        Ok(())
    })?;
    if validate && json && jsonl {
        let (first, second) = if first_clash == Some("--json") {
            ("--json", "--jsonl")
        } else {
            ("--jsonl", "--json")
        };
        return Err(usage_error(
            format!("the argument '{first}' cannot be used with '{second}'"),
            Some(usage_line(bin, &[SMART, first])),
        ));
    }
    let prompt = match prompt {
        Some(prompt) => prompt,
        None if validate => return Err(required(bin, "exec -p <PROMPT>", "-p <PROMPT>")),
        None => String::new(),
    };
    Ok(Command::Exec {
        prompt,
        json,
        jsonl,
        approve_shell,
        output_schema,
    })
}

/// How a flag is named in errors (`--from` carries its value placeholder).
fn shown_flag(flag: &str) -> &str {
    if flag == "--from" {
        "--from <FROM>"
    } else {
        flag
    }
}

fn parse_migrate(bin: &str, toks: &[OsString], validate: bool) -> Result<Command, CliExit> {
    const USAGE: &str = "migrate [OPTIONS]";
    let (mut dry_run, mut check, mut from) = (false, false, None);
    let mut order: Vec<&'static str> = Vec::new();
    each_flag(toks, |raw, name, inline, i| {
        match name {
            "dry-run" => {
                flag_once(&mut dry_run, inline, bin, USAGE, "migrate", "--dry-run")?;
                order.push("--dry-run");
            }
            "check" => {
                flag_once(&mut check, inline, bin, USAGE, "migrate", "--check")?;
                order.push("--check");
            }
            "from" => {
                let v = text_value(toks, i, inline, "--from <FROM>")?;
                once(&mut from, v, bin, USAGE, "--from <FROM>")?;
                order.push("--from");
            }
            _ => return Err(unexpected(bin, USAGE, raw)),
        }
        Ok(())
    })?;
    // `--check` excludes the other two; clap names whichever came first and
    // lists every other flag when `--check` came first.
    let others: Vec<&str> = order.iter().copied().filter(|f| *f != "--check").collect();
    if validate && check && !others.is_empty() {
        let (msg, usage_parts): (String, Vec<&str>) = if order.first() == Some(&"--check") {
            let list = if others.len() == 1 {
                format!(" '{}'", shown_flag(others[0]))
            } else {
                format!(
                    ":\n{}",
                    others
                        .iter()
                        .map(|f| format!("  {}", shown_flag(f)))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            };
            (
                format!("the argument '--check' cannot be used with{list}"),
                vec!["--check"],
            )
        } else {
            (
                format!(
                    "the argument '{}' cannot be used with '--check'",
                    shown_flag(others[0])
                ),
                others.clone(),
            )
        };
        let mut parts = vec!["migrate"];
        parts.extend(usage_parts.iter().map(|f| shown_flag(f)));
        return Err(usage_error(msg, Some(usage_line(bin, &parts))));
    }
    Ok(Command::Migrate {
        dry_run,
        check,
        from,
    })
}

fn parse_add(bin: &str, toks: &[OsString], validate: bool) -> Result<Command, CliExit> {
    const USAGE: &str = "add [OPTIONS] <SOURCE>";
    let mut source = None;
    each_flag(toks, |raw, name, _inline, _i| {
        if source.is_none() && name == raw {
            source = Some(raw.to_string());
            Ok(())
        } else {
            Err(unexpected_with_tip(bin, USAGE, raw))
        }
    })?;
    let source = match source {
        Some(source) => source,
        None if validate => return Err(required(bin, "add <SOURCE>", "<SOURCE>")),
        None => String::new(),
    };
    Ok(Command::Add { source })
}

fn parse_import(bin: &str, toks: &[OsString], validate: bool) -> Result<Command, CliExit> {
    const USAGE: &str = "import [OPTIONS] <COMMAND>";
    const INNER: &str = "import opencode [OPTIONS]";
    let import = |config, project| {
        Ok(Command::Import {
            source: ImportSource::Opencode { config, project },
        })
    };
    let Some(first) = toks.first() else {
        return if validate {
            Err(CliExit::Stderr(help(bin, &["import"]).unwrap_or_default()))
        } else {
            import(None, None)
        };
    };
    let mut asked = vec!["import"];
    match first.to_string_lossy().as_ref() {
        "opencode" => {}
        "help" => {
            if toks
                .get(1)
                .is_some_and(|t| t.to_string_lossy() == "opencode")
            {
                asked.push("opencode");
            }
            return Err(CliExit::Stdout(help(bin, &asked).unwrap_or_default()));
        }
        other => {
            return Err(usage_error(
                format!("unrecognized subcommand '{other}'"),
                Some(usage_line(bin, &[USAGE])),
            ));
        }
    }
    let inner = &toks[1..];
    let (mut config, mut project) = (None, None);
    each_flag(inner, |raw, name, inline, i| {
        match name {
            "config" => {
                let v = take_value(inner, i, inline, "--config <CONFIG>")?;
                once(
                    &mut config,
                    PathBuf::from(v),
                    bin,
                    INNER,
                    "--config <CONFIG>",
                )?;
            }
            "project" => {
                let v = take_value(inner, i, inline, "--project <PROJECT>")?;
                once(
                    &mut project,
                    PathBuf::from(v),
                    bin,
                    INNER,
                    "--project <PROJECT>",
                )?;
            }
            _ => return Err(unexpected(bin, INNER, raw)),
        }
        Ok(())
    })?;
    import(config, project)
}
