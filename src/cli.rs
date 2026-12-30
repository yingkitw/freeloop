//! CLI surface and its argument parser.
//!
//! Hand-rolled rather than `clap`: the flag set is small and stable, and the
//! crate cost ~150 KB of the release binary plus five packages in the
//! dependency graph (`clap`, `clap_builder`, `clap_lex`, `clap_derive`,
//! `anstyle`). Syntax mirrors clap 4 — `--opt value`, `--opt=value`, `-p
//! value`, `-pvalue`, `--` ends options — with the model flags accepted
//! before or after the subcommand. Help text, error wording and exit codes
//! (0 for help/version, 2 for usage errors) match the previous clap output.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::config::Provider;

const ABOUT: &str = "Lightweight TUI / ACP coding agent (GLM, Kimi, MiniMax, Vercel AI Gateway)";
const PROVIDERS: &str = "glm, kimi, minimax, vercel";
const HINT: &str = "For more information, try '--help'.";
const TOP_USAGE: &str = "[OPTIONS] [COMMAND]";
const VERSION: &str = concat!("freeloop ", env!("CARGO_PKG_VERSION"), "\n");

/// The global model/config options block, shared by every help screen.
const GLOBAL_OPTIONS: &str = concat!(
    "      --provider <PROVIDER>\n",
    "          [possible values: glm, kimi, minimax, vercel]\n",
    "      --model <MODEL>\n",
    "          \n",
    "      --fallback-model <FALLBACK_MODEL>\n",
    "          Secondary model retried once when the primary errors mid-turn\n",
    "      --weak-model <WEAK_MODEL>\n",
    "          Cheaper model used for read-only steps; escalates to `model` on write/exec\n",
    "      --thinking <THINKING>\n",
    "          Reasoning effort sent verbatim as `reasoning_effort` (low|medium|high; provider-specific)\n",
    "      --read-only\n",
    "          Plan mode — deny file edits and shell commands (read/search tools only)\n",
    "      --trust\n",
    "          Trust this workdir's `.freeloop/config.toml` for this run (see `/trust`)\n",
    "      --add-dir <PATH>\n",
    "          Extra directory the agent may READ (never write) — repeat for several\n",
    "      --base-url <BASE_URL>\n",
    "          \n",
    "      --workdir <WORKDIR>\n",
    "          [default: .]\n",
    "      --glm-api-key <GLM_API_KEY>\n",
    "          [env: ZAI_API_KEY=]\n",
    "      --kimi-api-key <KIMI_API_KEY>\n",
    "          [env: MOONSHOT_API_KEY=]\n",
    "      --minimax-api-key <MINIMAX_API_KEY>\n",
    "          [env: MINIMAX_API_KEY=]\n",
    "      --vercel-api-key <VERCEL_API_KEY>\n",
    "          [env: AI_GATEWAY_API_KEY=]\n",
);

const HELP_TAIL: &str = "  -h, --help\n          Print help\n";
const HELP_HELP: &str = "Print this message or the help of the given subcommand(s)";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AcpProtocol {
    #[default]
    V1,
    #[cfg(feature = "acp-v2")]
    V2,
}

impl AcpProtocol {
    fn from_id(s: &str) -> Option<Self> {
        match s {
            "v1" => Some(Self::V1),
            #[cfg(feature = "acp-v2")]
            "v2" => Some(Self::V2),
            _ => None,
        }
    }

    fn possible_values() -> &'static str {
        if cfg!(feature = "acp-v2") {
            "v1, v2"
        } else {
            "v1"
        }
    }
}

#[derive(Debug)]
pub struct Cli {
    pub command: Option<Command>,
    pub model: ModelFlags,
    /// On startup, import from OpenCode / Claude Code / Aider if config.toml is missing
    pub auto_migrate: bool,
}

#[derive(Debug)]
pub enum Command {
    /// Interactive terminal UI (default)
    Tui,
    /// Agent Client Protocol server on stdio (for Zed, JetBrains, etc.)
    Acp { protocol: AcpProtocol },
    /// Copy settings from OpenCode into the freeloop config directory
    Import { source: ImportSource },
    /// Scan this machine for agent configs and import the best match
    Migrate {
        dry_run: bool,
        /// Print setup health (config, keys, workdir, rg) without importing
        check: bool,
        /// Only migrate from this tool (opencode, claude-code, codex, aider, pi, cursor)
        from: Option<String>,
    },
    /// Install skills/commands from a git repo or local directory
    Add {
        /// Git URL or local dir containing SKILL.md dirs and/or commands/*.md
        source: String,
    },
    /// Run one prompt without the TUI (stdout or JSON)
    Exec {
        /// Prompt text (non-interactive agent turn)
        prompt: String,
        /// Print `{"text":...}` instead of plain text
        json: bool,
        /// Stream machine-readable JSONL turn/item events instead of plain text
        jsonl: bool,
        /// Auto-approve shell commands (no TUI); allowlist still applies
        approve_shell: bool,
        /// Guide the reply with a JSON schema and require syntactically valid JSON
        output_schema: Option<String>,
    },
}

#[derive(Debug)]
pub enum ImportSource {
    /// Model keys, MCP, skills paths, instructions/rules, hooks
    Opencode {
        /// Global opencode config (default `~/.config/opencode/opencode.json`)
        config: Option<PathBuf>,
        /// Project config to merge (walk cwd for `opencode.json` / `.opencode/opencode.json`)
        project: Option<PathBuf>,
    },
}

/// Top-level model/config flags. `global = true` lets them appear before or
/// after the subcommand (`freeloop exec -p hi --model x` and vice versa).
#[derive(Debug, Clone, Default)]
pub struct ModelFlags {
    pub provider: Option<Provider>,

    pub model: Option<String>,

    /// Secondary model retried once when the primary errors mid-turn
    pub fallback_model: Option<String>,

    /// Cheaper model used for read-only steps; escalates to `model` on write/exec
    pub weak_model: Option<String>,

    /// `reasoning_effort` request field, sent verbatim (`--thinking`)
    pub thinking: Option<String>,

    /// Plan mode — deny file edits and shell commands (read/search tools only)
    pub read_only: bool,

    /// Trust this workdir's `.freeloop/config.toml` for this run (see `/trust`)
    pub trust: bool,

    /// Extra directory the agent may READ (never write) — repeat for several
    pub add_dir: Vec<PathBuf>,

    pub base_url: Option<String>,

    pub workdir: PathBuf,

    pub glm_api_key: Option<String>,

    pub kimi_api_key: Option<String>,

    pub minimax_api_key: Option<String>,

    pub vercel_api_key: Option<String>,
}

/// A parse that ended before producing a [`Cli`]: text for stdout (help,
/// version — exit 0) or stderr (usage error — exit 2).
#[derive(Debug, PartialEq, Eq)]
pub enum CliExit {
    Stdout(String),
    Stderr(String),
}

/// Global flags as the first pass collects them: every non-repeatable slot is
/// an `Option` so a second occurrence can be reported.
#[derive(Default)]
struct Flags {
    provider: Option<Provider>,
    model: Option<String>,
    fallback_model: Option<String>,
    weak_model: Option<String>,
    thinking: Option<String>,
    read_only: bool,
    trust: bool,
    add_dir: Vec<PathBuf>,
    base_url: Option<String>,
    workdir: Option<PathBuf>,
    glm_api_key: Option<String>,
    kimi_api_key: Option<String>,
    minimax_api_key: Option<String>,
    vercel_api_key: Option<String>,
    auto_migrate: bool,
}

impl Cli {
    pub fn parse() -> Self {
        let bin = std::env::args_os()
            .next()
            .and_then(|a| {
                Path::new(&a)
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "freeloop".to_string());
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        match Self::try_parse_from(&bin, &args, |name| {
            std::env::var_os(name).map(|v| v.to_string_lossy().into_owned())
        }) {
            Ok(cli) => cli,
            Err(CliExit::Stdout(text)) => {
                print!("{text}");
                std::process::exit(0)
            }
            Err(CliExit::Stderr(text)) => {
                eprint!("{text}");
                std::process::exit(2)
            }
        }
    }
}

mod parse;

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, CliExit> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        Cli::try_parse_from("freeloop", &args, |_| None)
    }

    fn ok(args: &[&str]) -> Cli {
        parse(args).expect("parses")
    }

    fn exec(cli: &Cli) -> (String, bool, bool, bool, Option<String>) {
        match &cli.command {
            Some(Command::Exec {
                prompt,
                json,
                jsonl,
                approve_shell,
                output_schema,
            }) => (
                prompt.clone(),
                *json,
                *jsonl,
                *approve_shell,
                output_schema.clone(),
            ),
            other => panic!("expected exec, got {other:?}"),
        }
    }

    fn stderr_of(args: &[&str]) -> String {
        match parse(args).unwrap_err() {
            CliExit::Stderr(text) => text,
            other => panic!("{args:?}: expected a usage error, got {other:?}"),
        }
    }

    fn stderr_contains(args: &[&str], needles: &[&str]) {
        let text = stderr_of(args);
        for n in needles {
            assert!(text.contains(n), "{args:?}: missing {n:?} in\n{text}");
        }
    }

    #[test]
    fn bare_invocation_runs_the_tui_with_defaults() {
        let cli = ok(&[]);
        assert!(cli.command.is_none());
        assert!(cli.auto_migrate);
        assert_eq!(cli.model.workdir, PathBuf::from("."));
        assert!(cli.model.model.is_none());
        assert!(cli.model.provider.is_none());
        assert!(ok(&["--auto-migrate"]).command.is_none());
        assert!(ok(&["--"]).command.is_none());
    }

    #[test]
    fn model_flags_accept_either_side_of_the_subcommand() {
        let before = ok(&["--provider", "kimi", "--model", "m1", "exec", "-p", "hi"]);
        let after = ok(&["exec", "-p", "hi", "--model=m1", "--provider=kimi"]);
        assert_eq!(before.model.provider, Some(Provider::Kimi));
        assert_eq!(before.model.provider, after.model.provider);
        assert_eq!(before.model.model.as_deref(), Some("m1"));
        assert_eq!(after.model.model, before.model.model);
        assert_eq!(exec(&after).0, "hi");
        let cli = ok(&[
            "--fallback-model",
            "fb",
            "--weak-model",
            "w",
            "--thinking",
            "high",
            "--base-url",
            "http://x",
            "--workdir",
            "/tmp/w",
            "--glm-api-key",
            "g",
            "--kimi-api-key",
            "k",
            "--minimax-api-key",
            "m",
            "--vercel-api-key",
            "v",
            "run",
        ]);
        assert_eq!(cli.model.fallback_model.as_deref(), Some("fb"));
        assert_eq!(cli.model.weak_model.as_deref(), Some("w"));
        assert_eq!(cli.model.thinking.as_deref(), Some("high"));
        assert_eq!(cli.model.base_url.as_deref(), Some("http://x"));
        assert_eq!(cli.model.workdir, PathBuf::from("/tmp/w"));
        assert_eq!(cli.model.glm_api_key.as_deref(), Some("g"));
        assert_eq!(cli.model.kimi_api_key.as_deref(), Some("k"));
        assert_eq!(cli.model.minimax_api_key.as_deref(), Some("m"));
        assert_eq!(cli.model.vercel_api_key.as_deref(), Some("v"));
        assert!(matches!(cli.command, Some(Command::Tui)));
    }

    #[test]
    fn attached_short_equals_and_repeated_forms() {
        let cli = ok(&[
            "exec",
            "-phi",
            "--add-dir=a",
            "--add-dir",
            "b",
            "--read-only",
            "--trust",
        ]);
        assert_eq!(exec(&cli).0, "hi");
        assert_eq!(
            cli.model.add_dir,
            vec![PathBuf::from("a"), PathBuf::from("b")]
        );
        assert!(cli.model.read_only && cli.model.trust);
        assert_eq!(exec(&ok(&["exec", "-p=hey"])).0, "hey");
        assert_eq!(exec(&ok(&["exec", "-p", ""])).0, "");
        assert_eq!(ok(&["--model="]).model.model.as_deref(), Some(""));
    }

    #[cfg(unix)]
    #[test]
    fn inline_path_options_preserve_non_utf8_bytes() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        let inline = |flag: &[u8], path: &[u8]| {
            let mut token = flag.to_vec();
            token.push(b'=');
            token.extend_from_slice(path);
            OsString::from_vec(token)
        };
        let workdir = b"/tmp/work\xff";
        let extra = b"/tmp/read\xfe";
        let cli = Cli::try_parse_from(
            "freeloop",
            &[inline(b"--workdir", workdir), inline(b"--add-dir", extra)],
            |_| None,
        )
        .unwrap();
        assert_eq!(cli.model.workdir.as_os_str().as_bytes(), workdir);
        assert_eq!(cli.model.add_dir[0].as_os_str().as_bytes(), extra);

        let config = b"/tmp/config\xfd.json";
        let project = b"/tmp/project\xfc.json";
        let cli = Cli::try_parse_from(
            "freeloop",
            &[
                OsString::from("import"),
                OsString::from("opencode"),
                inline(b"--config", config),
                inline(b"--project", project),
            ],
            |_| None,
        )
        .unwrap();
        match cli.command {
            Some(Command::Import {
                source:
                    ImportSource::Opencode {
                        config: Some(config_path),
                        project: Some(project_path),
                    },
            }) => {
                assert_eq!(config_path.as_os_str().as_bytes(), config);
                assert_eq!(project_path.as_os_str().as_bytes(), project);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn double_dash_ends_options() {
        let source = match ok(&["add", "--", "-x"]).command {
            Some(Command::Add { source }) => source,
            other => panic!("{other:?}"),
        };
        assert_eq!(source, "-x");
        // `--` right after an option is not that option's value.
        stderr_contains(
            &["exec", "-p", "--", "--json"],
            &["a value is required for '-p <PROMPT>'"],
        );
        stderr_contains(&["--", "--help"], &["unrecognized subcommand '--help'"]);
    }

    #[test]
    fn subcommand_aliases_and_nested_import() {
        assert!(matches!(ok(&["run"]).command, Some(Command::Tui)));
        assert!(matches!(
            ok(&["doctor", "--dry-run"]).command,
            Some(Command::Migrate { dry_run: true, .. })
        ));
        match ok(&[
            "import",
            "opencode",
            "--config",
            "c.json",
            "--project=p.json",
        ])
        .command
        {
            Some(Command::Import {
                source: ImportSource::Opencode { config, project },
            }) => {
                assert_eq!(config, Some(PathBuf::from("c.json")));
                assert_eq!(project, Some(PathBuf::from("p.json")));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            ok(&["import", "opencode"]).command,
            Some(Command::Import {
                source: ImportSource::Opencode {
                    config: None,
                    project: None
                }
            })
        ));
    }

    #[test]
    fn exec_flags_conflicts_and_required_prompt() {
        let cli = ok(&[
            "exec",
            "-p",
            "x",
            "--jsonl",
            "--approve-shell",
            "--output-schema",
            "{}",
        ]);
        assert_eq!(
            exec(&cli),
            ("x".into(), false, true, true, Some("{}".into()))
        );
        assert!(exec(&ok(&["exec", "-p", "x", "--json"])).1);
        assert_eq!(
            stderr_of(&["exec", "-p", "x", "--json", "--jsonl"]),
            "error: the argument '--json' cannot be used with '--jsonl'\n\nUsage: freeloop exec -p <PROMPT> --json\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            stderr_of(&["exec", "-p", "x", "--jsonl", "--json"]),
            "error: the argument '--jsonl' cannot be used with '--json'\n\nUsage: freeloop exec -p <PROMPT> --jsonl\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            stderr_of(&["exec", "--json"]),
            "error: the following required arguments were not provided:\n  -p <PROMPT>\n\nUsage: freeloop exec -p <PROMPT>\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            stderr_of(&["add"]),
            "error: the following required arguments were not provided:\n  <SOURCE>\n\nUsage: freeloop add <SOURCE>\n\nFor more information, try '--help'.\n"
        );
        let source = match ok(&["add", "./skills"]).command {
            Some(Command::Add { source }) => source,
            other => panic!("{other:?}"),
        };
        assert_eq!(source, "./skills");
        stderr_contains(&["add", "a", "b"], &["unexpected argument 'b' found"]);
    }

    #[test]
    fn migrate_check_conflicts_with_dry_run_and_from() {
        assert_eq!(
            stderr_of(&["migrate", "--check", "--dry-run"]),
            "error: the argument '--check' cannot be used with '--dry-run'\n\nUsage: freeloop migrate --check\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            stderr_of(&["migrate", "--from", "x", "--check"]),
            "error: the argument '--from <FROM>' cannot be used with '--check'\n\nUsage: freeloop migrate --from <FROM>\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            stderr_of(&["doctor", "--check", "--from", "x"]),
            "error: the argument '--check' cannot be used with '--from <FROM>'\n\nUsage: freeloop migrate --check\n\nFor more information, try '--help'.\n"
        );
        // Three-way conflicts list every other flag; the usage line shows the
        // non-`--check` flags in the order they appeared.
        assert_eq!(
            stderr_of(&["migrate", "--check", "--from", "x", "--dry-run"]),
            "error: the argument '--check' cannot be used with:\n  --from <FROM>\n  --dry-run\n\nUsage: freeloop migrate --check\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            stderr_of(&["migrate", "--from", "x", "--dry-run", "--check"]),
            "error: the argument '--from <FROM>' cannot be used with '--check'\n\nUsage: freeloop migrate --from <FROM> --dry-run\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            stderr_of(&["migrate", "--dry-run", "--check", "--from", "x"]),
            "error: the argument '--dry-run' cannot be used with '--check'\n\nUsage: freeloop migrate --dry-run --from <FROM>\n\nFor more information, try '--help'.\n"
        );
        assert!(matches!(
            ok(&["migrate", "--from", "codex", "--dry-run"]).command,
            Some(Command::Migrate {
                from: Some(f),
                check: false,
                dry_run: true
            }) if f == "codex"
        ));
        assert!(matches!(
            ok(&["doctor", "--check"]).command,
            Some(Command::Migrate { check: true, .. })
        ));
    }

    #[test]
    fn protocol_values_follow_the_acp_v2_feature() {
        assert_eq!(AcpProtocol::from_id("v1"), Some(AcpProtocol::V1));
        assert_eq!(
            AcpProtocol::from_id("v2").is_some(),
            cfg!(feature = "acp-v2")
        );
        assert_eq!(AcpProtocol::from_id("V1"), None, "case-sensitive");
        assert_eq!(
            parse(&["acp", "--protocol", "v2"]).is_ok(),
            cfg!(feature = "acp-v2")
        );
        stderr_contains(
            &["acp", "--protocol", "v9"],
            &[
                "invalid value 'v9' for '--protocol <PROTOCOL>'",
                "[possible values: v1",
            ],
        );
        assert!(matches!(
            ok(&["acp"]).command,
            Some(Command::Acp {
                protocol: AcpProtocol::V1
            })
        ));
    }

    #[test]
    fn unknown_input_is_a_usage_error_on_stderr() {
        assert_eq!(
            stderr_of(&["bogus"]),
            "error: unrecognized subcommand 'bogus'\n\nUsage: freeloop [OPTIONS] [COMMAND]\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            stderr_of(&["--nope"]),
            "error: unexpected argument '--nope' found\n\nUsage: freeloop [OPTIONS] [COMMAND]\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            stderr_of(&["exec", "-p", "x", "--foo"]),
            "error: unexpected argument '--foo' found\n\nUsage: freeloop exec -p <PROMPT>\n\nFor more information, try '--help'.\n"
        );
        // Nothing of exec's own had been accepted yet → the full usage line.
        assert_eq!(
            stderr_of(&["exec", "--foo", "-p", "x"]),
            "error: unexpected argument '--foo' found\n\nUsage: freeloop exec [OPTIONS] -p <PROMPT>\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            stderr_of(&["exec", "hello"]),
            "error: unexpected argument 'hello' found\n\nUsage: freeloop exec [OPTIONS] -p <PROMPT>\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            stderr_of(&["exec", "-p", "x", "extra"]),
            "error: unexpected argument 'extra' found\n\nUsage: freeloop exec [OPTIONS] -p <PROMPT>\n\nFor more information, try '--help'.\n"
        );
        stderr_contains(&["exec", "hello"], &["unexpected argument 'hello' found"]);
        assert_eq!(
            stderr_of(&["exec", "-p", "x", "-V"]),
            "error: unexpected argument '-V' found\n\nUsage: freeloop exec [OPTIONS] -p <PROMPT>\n\nFor more information, try '--help'.\n"
        );
        stderr_contains(&["exec", "-"], &["unexpected argument '-' found"]);
        stderr_contains(&["tui", "--json"], &["unexpected argument '--json' found"]);
        stderr_contains(
            &["exec", "-p", "x", "--auto-migrate"],
            &["unexpected argument '--auto-migrate' found"],
        );
        stderr_contains(
            &["exec", "-p", "x", "-V"],
            &["unexpected argument '-V' found"],
        );
        stderr_contains(&["-x"], &["unexpected argument '-x' found"]);
        stderr_contains(
            &["--provider", "nope"],
            &[
                "invalid value 'nope' for '--provider <PROVIDER>'",
                PROVIDERS,
            ],
        );
        assert_eq!(
            stderr_of(&["import", "nope"]),
            "error: unrecognized subcommand 'nope'\n\nUsage: freeloop import [OPTIONS] <COMMAND>\n\nFor more information, try '--help'.\n"
        );
        stderr_contains(
            &["import", "opencode", "hello"],
            &[
                "unexpected argument 'hello' found",
                "Usage: freeloop import opencode [OPTIONS]",
            ],
        );
        stderr_contains(&["help", "nope"], &["unrecognized subcommand 'nope'"]);
    }

    #[test]
    fn boolean_flags_reject_inline_values() {
        assert_eq!(
            stderr_of(&["--read-only=x"]),
            "error: unexpected value 'x' for '--read-only' found; no more were expected\n\nUsage: freeloop --read-only\n\nFor more information, try '--help'.\n"
        );
        stderr_contains(
            &["exec", "-p", "x", "--json=1"],
            &[
                "unexpected value '1' for '--json' found; no more were expected",
                "Usage: freeloop exec -p <PROMPT> --json",
            ],
        );
        stderr_contains(
            &["migrate", "--dry-run=x"],
            &["Usage: freeloop migrate --dry-run"],
        );
    }

    #[test]
    fn help_yields_only_to_earlier_token_errors() {
        let stdout = |args: &[&str]| match parse(args).unwrap_err() {
            CliExit::Stdout(text) => text,
            other => panic!("{args:?}: expected help, got {other:?}"),
        };
        assert!(stdout(&["exec", "--help", "-p"]).contains("Usage: freeloop exec"));
        assert!(
            stdout(&["exec", "-p", "x", "--json", "--jsonl", "--help"])
                .contains("Usage: freeloop exec")
        );
        assert!(
            stdout(&["exec", "--help", "--model", "a", "--model", "b"])
                .contains("Usage: freeloop exec")
        );
        assert!(
            stdout(&["import", "--help"]).contains("Usage: freeloop import [OPTIONS] <COMMAND>")
        );
        assert!(stdout(&["-h", "exec"]).starts_with(ABOUT));
        // Token errors before `--help` win; end-of-parse checks never run.
        for (args, needle) in [
            (
                vec!["exec", "-p", "x", "--foo", "--help"],
                "unexpected argument '--foo' found",
            ),
            (
                vec!["exec", "-p", "x", "extra", "--help"],
                "unexpected argument 'extra' found",
            ),
            (
                vec!["tui", "extra", "--help"],
                "unexpected argument 'extra' found",
            ),
            (
                vec!["add", "a", "b", "--help"],
                "unexpected argument 'b' found",
            ),
            (
                vec!["exec", "--model", "a", "--model", "b", "--help"],
                "cannot be used multiple times",
            ),
            (
                vec!["exec", "-p", "--help"],
                "a value is required for '-p <PROMPT>'",
            ),
            (
                vec!["exec", "--model", "--help"],
                "a value is required for '--model <MODEL>'",
            ),
        ] {
            assert!(
                stderr_of(&args).contains(needle),
                "{args:?}:\n{}",
                stderr_of(&args)
            );
        }
    }

    #[test]
    fn inline_values_on_help_and_version_flags_are_rejected() {
        assert_eq!(
            stderr_of(&["--help=x"]),
            "error: unexpected value 'x' for '--help' found; no more were expected\n\nUsage: freeloop --help\n\nFor more information, try '--help'.\n"
        );
        assert_eq!(
            stderr_of(&["exec", "--help=x"]),
            "error: unexpected value 'x' for '--help' found; no more were expected\n\nUsage: freeloop exec -p <PROMPT> --help\n\nFor more information, try '--help'.\n"
        );
        for (args, usage) in [
            (
                vec!["add", "--help=x"],
                "Usage: freeloop add --help <SOURCE>",
            ),
            (
                vec!["import", "--help=x"],
                "Usage: freeloop import --help <COMMAND>",
            ),
            (
                vec!["import", "opencode", "--help=x"],
                "Usage: freeloop import opencode --help",
            ),
            (
                vec!["migrate", "--help=x"],
                "Usage: freeloop migrate --help",
            ),
        ] {
            assert!(
                stderr_of(&args).contains(&format!(
                    "unexpected value 'x' for '--help' found; no more were expected\n\n{usage}\n"
                )),
                "{args:?}:\n{}",
                stderr_of(&args)
            );
        }
        assert_eq!(
            stderr_of(&["--version=x"]),
            "error: unexpected value 'x' for '--version' found; no more were expected\n\nUsage: freeloop --version\n\nFor more information, try '--help'.\n"
        );
        // A short flag ignores what follows it.
        assert!(matches!(parse(&["-h=x"]).unwrap_err(), CliExit::Stdout(_)));
        assert_eq!(
            parse(&["-V=x"]).unwrap_err(),
            CliExit::Stdout(VERSION.into())
        );
    }

    #[test]
    fn every_non_repeatable_flag_may_appear_once() {
        for (args, spec, usage) in [
            (
                vec!["--model", "a", "--model", "b"],
                "--model <MODEL>",
                "Usage: freeloop [OPTIONS] [COMMAND]",
            ),
            (
                vec!["--workdir", "a", "--workdir", "b"],
                "--workdir <WORKDIR>",
                "Usage: freeloop [OPTIONS] [COMMAND]",
            ),
            (
                vec!["--read-only", "--trust", "--read-only"],
                "--read-only",
                "Usage: freeloop [OPTIONS] [COMMAND]",
            ),
            (
                vec!["--auto-migrate", "--auto-migrate"],
                "--auto-migrate",
                "Usage: freeloop [OPTIONS] [COMMAND]",
            ),
            (
                vec!["exec", "-p", "x", "-p", "y"],
                "-p <PROMPT>",
                "Usage: freeloop exec [OPTIONS] -p <PROMPT>",
            ),
            (
                vec!["exec", "-p", "x", "--json", "--json"],
                "--json",
                "Usage: freeloop exec [OPTIONS] -p <PROMPT>",
            ),
            (
                vec!["migrate", "--dry-run", "--dry-run"],
                "--dry-run",
                "Usage: freeloop migrate [OPTIONS]",
            ),
            (
                vec!["acp", "--protocol", "v1", "--protocol", "v1"],
                "--protocol <PROTOCOL>",
                "Usage: freeloop acp [OPTIONS]",
            ),
            (
                vec!["import", "opencode", "--config", "a", "--config", "b"],
                "--config <CONFIG>",
                "Usage: freeloop import opencode [OPTIONS]",
            ),
        ] {
            let text = stderr_of(&args);
            assert!(
                text.contains(&format!(
                    "error: the argument '{spec}' cannot be used multiple times\n\n{usage}\n"
                )),
                "{args:?}:\n{text}"
            );
        }
    }

    #[test]
    fn combined_shorts_resolve_by_the_first_one() {
        for args in [vec!["-hV"], vec!["exec", "-p", "x", "-hV"]] {
            assert!(
                matches!(parse(&args).unwrap_err(), CliExit::Stdout(_)),
                "{args:?}"
            );
        }
        assert_eq!(
            parse(&["-Vh"]).unwrap_err(),
            CliExit::Stdout(VERSION.into())
        );
    }

    #[test]
    fn add_suggests_double_dash_for_unknown_flags() {
        assert_eq!(
            stderr_of(&["add", "--nope", "x"]),
            "error: unexpected argument '--nope' found\n\n  tip: to pass '--nope' as a value, use '-- --nope'\n\nUsage: freeloop add [OPTIONS] <SOURCE>\n\nFor more information, try '--help'.\n"
        );
        assert!(!stderr_of(&["add", "a", "b"]).contains("tip:"));
        assert!(!stderr_of(&["--nope"]).contains("tip:"));
    }

    #[test]
    fn missing_values_name_the_option_without_a_usage_line() {
        for (args, spec) in [
            (vec!["--model"], "--model <MODEL>"),
            (
                vec!["exec", "-p", "x", "--output-schema"],
                "--output-schema <SCHEMA>",
            ),
            (vec!["--add-dir"], "--add-dir <PATH>"),
            (vec!["acp", "--protocol"], "--protocol <PROTOCOL>"),
            (vec!["migrate", "--from"], "--from <FROM>"),
            (vec!["import", "opencode", "--config"], "--config <CONFIG>"),
        ] {
            assert_eq!(
                stderr_of(&args),
                format!(
                    "error: a value is required for '{spec}' but none was supplied\n\n{HINT}\n"
                ),
                "{args:?}"
            );
        }
    }

    #[test]
    fn help_and_version_go_to_stdout_and_name_the_binary() {
        for args in [vec!["--help"], vec!["-h"], vec!["help"]] {
            match parse(&args).unwrap_err() {
                CliExit::Stdout(text) => {
                    assert!(text.starts_with(ABOUT), "{text}");
                    assert!(text.contains(&format!("Usage: freeloop {TOP_USAGE}")));
                    for needle in [
                        "Commands:\n  tui      ",
                        "\n  acp      ",
                        "\n  import   ",
                        "\n  migrate  ",
                        "\n  add      ",
                        "\n  exec     ",
                        "\n  help     ",
                        "\n      --auto-migrate\n",
                        "\n  -h, --help\n",
                        "\n  -V, --version\n",
                        GLOBAL_OPTIONS,
                    ] {
                        assert!(
                            text.contains(needle),
                            "top help missing {needle:?}:\n{text}"
                        );
                    }
                }
                other => panic!("{args:?}: {other:?}"),
            }
        }
        for (args, usage) in [
            (
                vec!["exec", "--help"],
                "Usage: freeloop exec [OPTIONS] -p <PROMPT>",
            ),
            (
                vec!["help", "exec"],
                "Usage: freeloop exec [OPTIONS] -p <PROMPT>",
            ),
            (
                vec!["exec", "-p", "x", "-h"],
                "Usage: freeloop exec [OPTIONS] -p <PROMPT>",
            ),
            (
                vec!["import", "--help"],
                "Usage: freeloop import [OPTIONS] <COMMAND>",
            ),
            (
                vec!["help", "import"],
                "Usage: freeloop import [OPTIONS] <COMMAND>",
            ),
            (
                vec!["import", "opencode", "-h"],
                "Usage: freeloop import opencode [OPTIONS]",
            ),
            (
                vec!["help", "import", "opencode"],
                "Usage: freeloop import opencode [OPTIONS]",
            ),
            (vec!["acp", "--help"], "Usage: freeloop acp [OPTIONS]"),
            (
                vec!["migrate", "--help"],
                "Usage: freeloop migrate [OPTIONS]",
            ),
            (
                vec!["doctor", "--help"],
                "Usage: freeloop migrate [OPTIONS]",
            ),
            (
                vec!["add", "--help"],
                "Usage: freeloop add [OPTIONS] <SOURCE>",
            ),
            (vec!["tui", "--help"], "Usage: freeloop tui [OPTIONS]"),
            (vec!["run", "--help"], "Usage: freeloop tui [OPTIONS]"),
        ] {
            match parse(&args).unwrap_err() {
                CliExit::Stdout(text) => {
                    assert!(text.contains(usage), "{args:?}:\n{text}");
                    assert!(text.ends_with(HELP_TAIL), "{args:?}:\n{text}");
                    assert!(text.contains(GLOBAL_OPTIONS), "{args:?}: globals missing");
                }
                other => panic!("{args:?}: {other:?}"),
            }
        }
        for args in [vec!["--version"], vec!["-V"], vec!["-Vh"]] {
            assert_eq!(parse(&args).unwrap_err(), CliExit::Stdout(VERSION.into()));
        }
        // The `help` subcommand's own screen carries no global options.
        assert_eq!(
            parse(&["help", "help"]).unwrap_err(),
            CliExit::Stdout(format!(
                "{HELP_HELP}\n\nUsage: freeloop help [COMMAND]...\n\nArguments:\n  [COMMAND]...  Print help for the subcommand(s)\n"
            ))
        );
    }

    #[test]
    fn subcommand_help_carries_its_own_options() {
        let CliExit::Stdout(exec) = parse(&["exec", "--help"]).unwrap_err() else {
            panic!("expected help");
        };
        for needle in [
            "  -p <PROMPT>\n",
            "      --json\n",
            "      --jsonl\n",
            "      --approve-shell\n",
            "      --output-schema <SCHEMA>\n",
        ] {
            assert!(exec.contains(needle), "{needle:?}:\n{exec}");
        }
        let CliExit::Stderr(import) = parse(&["import"]).unwrap_err() else {
            panic!("expected help on stderr");
        };
        assert!(import.contains("  opencode  "), "{import}");
        assert!(
            import.contains("\n  help      Print this message"),
            "{import}"
        );
    }

    #[test]
    fn env_fills_only_absent_key_flags() {
        let args: Vec<OsString> = ["--glm-api-key", "flag"]
            .iter()
            .map(OsString::from)
            .collect();
        let cli = Cli::try_parse_from("freeloop", &args, |name| {
            assert!(
                [
                    "ZAI_API_KEY",
                    "MOONSHOT_API_KEY",
                    "MINIMAX_API_KEY",
                    "AI_GATEWAY_API_KEY"
                ]
                .contains(&name),
                "{name}"
            );
            (name == "ZAI_API_KEY").then(|| "env".to_string())
        })
        .unwrap();
        assert_eq!(cli.model.glm_api_key.as_deref(), Some("flag"), "flag wins");
        assert_eq!(cli.model.kimi_api_key, None);
        let cli = Cli::try_parse_from("freeloop", &[], |_| Some(String::new())).unwrap();
        assert_eq!(
            cli.model.minimax_api_key.as_deref(),
            Some(""),
            "set-but-empty env counts as present"
        );
        // The vercel flag fills from Vercel's own env spelling.
        let cli = Cli::try_parse_from("freeloop", &[], |name| {
            (name == "AI_GATEWAY_API_KEY").then(|| "vkey".to_string())
        })
        .unwrap();
        assert_eq!(cli.model.vercel_api_key.as_deref(), Some("vkey"));
    }

    #[test]
    fn provider_names_match_the_cli_spelling_case_insensitively() {
        for (name, p) in [
            ("glm", Provider::Glm),
            ("KIMI", Provider::Kimi),
            ("Minimax", Provider::Minimax),
            ("Vercel", Provider::Vercel),
        ] {
            assert_eq!(Provider::from_id(name), Some(p));
        }
        assert_eq!(Provider::from_id("zai"), None);
    }
}
