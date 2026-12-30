//! End-to-end CLI tests: spawn the built `freeloop` binary against an isolated
//! `HOME` (config/session writes stay in temp) and the shared mock server for
//! `exec` model traffic.

mod support;

use std::path::PathBuf;
use std::process::{Command, Output};

use support::{serve_bodies, sse_chunk, sse_text};

fn freeloop() -> Command {
    Command::new(env!("CARGO_BIN_EXE_freeloop"))
}

fn tmp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("freeloop-cli-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run `freeloop` with HOME pointed at `home` so nothing touches the real
/// `~/.config`. API-key env vars are cleared so defaults can't leak in.
fn run_isolated(home: &PathBuf, args: &[&str]) -> Output {
    freeloop()
        .args(args)
        .env("HOME", home)
        .env_remove("ZAI_API_KEY")
        .env_remove("GLM_API_KEY")
        .env_remove("MOONSHOT_API_KEY")
        .env_remove("MINIMAX_API_KEY")
        .env_remove("AI_GATEWAY_API_KEY")
        .env_remove("VERCEL_AI_GATEWAY_API_KEY")
        .env_remove("XDG_DATA_HOME")
        .output()
        .expect("spawn freeloop")
}

/// `run_isolated` plus extra env pairs — for the env-fallback tier.
fn run_isolated_env(home: &PathBuf, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = freeloop();
    cmd.args(args)
        .env("HOME", home)
        .env_remove("ZAI_API_KEY")
        .env_remove("GLM_API_KEY")
        .env_remove("MOONSHOT_API_KEY")
        .env_remove("MINIMAX_API_KEY")
        .env_remove("AI_GATEWAY_API_KEY")
        .env_remove("VERCEL_AI_GATEWAY_API_KEY")
        .env_remove("XDG_DATA_HOME");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn freeloop")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn help_lists_all_subcommands() {
    let home = tmp("help");
    let out = run_isolated(&home, &["--help"]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    for cmd in ["tui", "acp", "import", "migrate", "exec"] {
        assert!(text.contains(cmd), "help missing {cmd}:\n{text}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn version_prints() {
    let home = tmp("ver");
    let out = run_isolated(&home, &["--version"]);
    assert!(out.status.success());
    assert!(stdout(&out).contains("freeloop"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn unknown_subcommand_exits_nonzero() {
    let home = tmp("unk");
    let out = run_isolated(&home, &["bogus-cmd"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("bogus-cmd") || stderr(&out).contains("error"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn doctor_check_reports_without_key_error_first() {
    let home = tmp("doctor");
    // No keys anywhere → config load fails before doctor runs.
    let out = run_isolated(&home, &["doctor", "--check"]);
    assert!(!out.status.success());
    // Model is validated before the API key is resolved.
    assert!(stderr(&out).contains("model"), "stderr: {}", stderr(&out));
    let log_path = home.join(".config/freeloop/errors.log");
    let log = std::fs::read_to_string(&log_path).expect("top-level error is persisted");
    assert!(log.contains("\"component\":\"cli\""), "log: {log}");

    // With a key flag the check runs and reports provider/model.
    let out = run_isolated(
        &home,
        &[
            "doctor",
            "--check",
            "--provider",
            "kimi",
            "--kimi-api-key",
            "k",
            "--model",
            "m",
            "--workdir",
            home.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("freeloop doctor"), "out: {text}");
    assert!(text.contains("Kimi"), "out: {text}");
    assert!(text.contains(&log_path.display().to_string()));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn migrate_fresh_machine_prints_setup_steps_instead_of_dead_end() {
    // Journey: the launch error says "run freeloop migrate" — arriving here
    // on a machine with nothing to import must teach the manual path, not
    // repeat the failure.
    let home = tmp("migrate-fresh");
    let out = run_isolated(&home, &["migrate"]);
    assert!(
        stdout(&out).contains("ZAI_API_KEY"),
        "stdout: {}",
        stdout(&out)
    );
    assert!(
        stdout(&out).contains("MOONSHOT_API_KEY"),
        "stdout: {}",
        stdout(&out)
    );
    assert!(
        stdout(&out).contains("MINIMAX_API_KEY"),
        "stdout: {}",
        stdout(&out)
    );
    assert!(
        stdout(&out).contains("freeloop --provider"),
        "stdout: {}",
        stdout(&out)
    );
    // Not configured — the process must not pretend success.
    assert!(!out.status.success());
    // ...and no config was half-written.
    assert!(!home.join(".config/freeloop/config.toml").exists());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn doctor_check_unconfigured_prints_setup_steps() {
    let home = tmp("doctor-fresh");
    let out = run_isolated(&home, &["doctor", "--check"]);
    assert!(
        stdout(&out).contains("Two ways to set it up"),
        "stdout: {}",
        stdout(&out)
    );
    assert!(!out.status.success());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn migrate_dry_run_scans_without_writing() {
    let home = tmp("migrate");
    let out = run_isolated(&home, &["migrate", "--dry-run"]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    // Dry run prints the scan table and must not create a freeloop config.
    assert!(!home.join(".config/freeloop/config.toml").exists());
    let _ = std::fs::remove_dir_all(&home);
}

fn write_fake_claude_settings(home: &std::path::Path) {
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(
        home.join(".claude/settings.json"),
        r#"{"model":"claude-glm-4.6","env":{"ANTHROPIC_BASE_URL":"https://api.z.ai/api/anthropic","ANTHROPIC_AUTH_TOKEN":"tok-123"}}"#,
    )
    .unwrap();
}

#[test]
fn migrate_imports_claude_code_profile() {
    let home = tmp("migrate-apply");
    write_fake_claude_settings(&home);

    let out = run_isolated(&home, &["migrate"]);

    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert!(
        stdout(&out).contains("Migrated settings from claude-code"),
        "out: {}",
        stdout(&out)
    );
    let cfg = std::fs::read_to_string(home.join(".config/freeloop/config.toml")).unwrap();
    assert!(cfg.contains("provider = \"glm\""), "cfg: {cfg}");
    assert!(cfg.contains("model = \"glm-4.6\""), "cfg: {cfg}");
    assert!(cfg.contains("api/paas/v4"), "cfg: {cfg}");
    assert!(cfg.contains("glm = \"tok-123\""), "cfg: {cfg}");
    let _ = std::fs::remove_dir_all(&home);
}

fn write_fake_codex_config(home: &std::path::Path) {
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    // env_key = "HOME" is always set in the spawned env, proving the
    // env_key → key resolution end-to-end without extra env plumbing.
    std::fs::write(
        home.join(".codex/config.toml"),
        "model = \"glm-4.6\"\nmodel_provider = \"zai\"\n\n[model_providers.zai]\nname = \"Z.AI\"\nbase_url = \"https://api.z.ai/api/paas/v4\"\nenv_key = \"HOME\"\n",
    )
    .unwrap();
}

#[test]
fn migrate_imports_codex_profile() {
    let home = tmp("migrate-codex");
    write_fake_codex_config(&home);

    let out = run_isolated(&home, &["migrate"]);

    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert!(
        stdout(&out).contains("Migrated settings from codex"),
        "out: {}",
        stdout(&out)
    );
    let cfg = std::fs::read_to_string(home.join(".config/freeloop/config.toml")).unwrap();
    assert!(cfg.contains("provider = \"glm\""), "cfg: {cfg}");
    assert!(cfg.contains("model = \"glm-4.6\""), "cfg: {cfg}");
    assert!(cfg.contains("api/paas/v4"), "cfg: {cfg}");
    assert!(cfg.contains("glm ="), "cfg: {cfg}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn migrate_carries_opencode_auth_json_keys() {
    let home = tmp("migrate-opencode-auth");
    // opencode.json: model + provider id, but credentials live in auth.json
    // (`opencode auth login`) — the migration must merge both.
    std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
    std::fs::write(
        home.join(".config/opencode/opencode.json"),
        r#"{"model":"zai/glm-4.6","provider":{"zai":{"options":{"baseURL":"https://api.z.ai/api/paas/v4"}}}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(home.join(".local/share/opencode")).unwrap();
    std::fs::write(
        home.join(".local/share/opencode/auth.json"),
        r#"{"zai":{"type":"api","key":"auth-tok-9"},"kimi-code-plan-global":{"type":"api","key":"kimi-tok"},"openai":{"type":"oauth","access":"skip-me"}}"#,
    )
    .unwrap();

    let out = run_isolated(&home, &["migrate"]);

    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let cfg = std::fs::read_to_string(home.join(".config/freeloop/config.toml")).unwrap();
    assert!(cfg.contains("provider = \"glm\""), "cfg: {cfg}");
    assert!(cfg.contains("model = \"glm-4.6\""), "cfg: {cfg}");
    assert!(cfg.contains("api/paas/v4"), "cfg: {cfg}");
    assert!(cfg.contains("glm = \"auth-tok-9\""), "cfg: {cfg}");
    assert!(cfg.contains("kimi = \"kimi-tok\""), "cfg: {cfg}");
    // Coding-plan auth ids carry their non-default endpoint.
    assert!(cfg.contains("[endpoints]"), "cfg: {cfg}");
    assert!(
        cfg.contains("kimi = \"https://api.kimi.ai/coding/v1\""),
        "cfg: {cfg}"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn migrate_scan_reports_all_detected_tools() {
    let home = tmp("scan-all");
    write_fake_claude_settings(&home);
    // pi: any file under ~/.pi/agent counts as installed
    std::fs::create_dir_all(home.join(".pi/agent")).unwrap();
    std::fs::write(home.join(".pi/agent/settings.json"), "{}").unwrap();
    // cursor: mcp.json content is imported as mcp_json
    std::fs::create_dir_all(home.join(".cursor")).unwrap();
    std::fs::write(home.join(".cursor/mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
    // aider: yaml model line yields a profile
    std::fs::write(home.join(".aider.conf.yml"), "model: glm-4.6\n").unwrap();
    // codex: ~/.codex/config.toml with a recognized provider yields a profile
    write_fake_codex_config(&home);

    let out = run_isolated(&home, &["migrate", "--dry-run"]);

    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    for name in ["claude-code", "codex", "aider", "pi", "cursor"] {
        assert!(text.contains(name), "missing {name} in: {text}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn migrate_only_unknown_tool_errors() {
    let home = tmp("migrate-only");
    write_fake_claude_settings(&home);
    // Filtering to a tool that was not detected leaves nothing to import.
    let out = run_isolated(&home, &["migrate", "--from", "aider"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("no recognizable agent config"),
        "stderr: {}",
        stderr(&out)
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn doctor_bootstraps_config_from_claude_settings() {
    let home = tmp("bootstrap");
    write_fake_claude_settings(&home);

    // No freeloop config yet: AppConfig::load auto-migrates from the best
    // detected tool, then doctor runs against the imported GLM profile.
    let out = run_isolated(&home, &["doctor", "--check"]);

    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert!(
        stderr(&out).contains("migrating from claude-code"),
        "stderr: {}",
        stderr(&out)
    );
    assert!(stdout(&out).contains("Glm"), "out: {}", stdout(&out));
    assert!(home.join(".config/freeloop/config.toml").exists());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn exec_prints_mock_reply() {
    let home = tmp("exec");
    let (base, _reqs) = serve_bodies(vec![sse_text("hello from mock")]);
    let out = run_isolated(
        &home,
        &[
            "exec",
            "-p",
            "hi",
            "--provider",
            "kimi",
            "--kimi-api-key",
            "k",
            "--base-url",
            &base,
            "--model",
            "m",
            "--workdir",
            home.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert!(
        stdout(&out).contains("hello from mock"),
        "out: {}",
        stdout(&out)
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn exec_vercel_gateway_slug_round_trips() {
    let home = tmp("exec-vercel");
    let (base, reqs) = serve_bodies(vec![sse_text("gateway reply")]);
    let out = run_isolated(
        &home,
        &[
            "exec",
            "-p",
            "hi",
            "--provider",
            "vercel",
            "--vercel-api-key",
            "vg",
            "--base-url",
            &base,
            "--model",
            "zai/glm-4.6",
            "--workdir",
            home.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert!(
        stdout(&out).contains("gateway reply"),
        "out: {}",
        stdout(&out)
    );
    // The creator/model slug must reach the wire verbatim — any layer that
    // mangles the '/' would 404 on the gateway (model not found).
    let body = reqs.lock().unwrap()[0].clone();
    assert!(
        body.contains("\"model\":\"zai/glm-4.6\""),
        "request body lost the slug: {body}"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn exec_vercel_key_fills_from_gateway_env_name() {
    let home = tmp("exec-vercel-env");
    let (base, _reqs) = serve_bodies(vec![sse_text("env key ok")]);
    // No --vercel-api-key flag: the parser fills it from Vercel's own env
    // spelling (AI_GATEWAY_API_KEY), like ZAI_API_KEY → --glm-api-key.
    let out = run_isolated_env(
        &home,
        &[
            "exec",
            "-p",
            "hi",
            "--provider",
            "vercel",
            "--base-url",
            &base,
            "--model",
            "zai/glm-4.6",
            "--workdir",
            home.to_str().unwrap(),
        ],
        &[("AI_GATEWAY_API_KEY", "from-env")],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert!(stdout(&out).contains("env key ok"), "out: {}", stdout(&out));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn exec_json_wraps_reply() {
    let home = tmp("execj");
    let (base, _reqs) = serve_bodies(vec![sse_text("json reply")]);
    let out = run_isolated(
        &home,
        &[
            "exec",
            "-p",
            "hi",
            "--json",
            "--provider",
            "kimi",
            "--kimi-api-key",
            "k",
            "--base-url",
            &base,
            "--model",
            "m",
            "--workdir",
            home.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let v: serde_json::Value = serde_json::from_str(stdout(&out).trim()).unwrap();
    assert_eq!(v["text"], "json reply");
    assert_eq!(v["model"], "m");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn exec_jsonl_streams_turn_items_and_usage() {
    let home = tmp("execjsonl");
    let body = format!(
        "{}{}data: [DONE]\n\n",
        sse_chunk(
            serde_json::json!({"choices":[{"delta":{"content":"jsonl reply"},"finish_reason":null}]})
        ),
        sse_chunk(serde_json::json!({
            "choices":[{"delta":{},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":10,"completion_tokens":3,"total_tokens":13}
        })),
    );
    let (base, _reqs) = serve_bodies(vec![body]);
    let out = run_isolated(
        &home,
        &[
            "exec",
            "-p",
            "hi",
            "--jsonl",
            "--provider",
            "kimi",
            "--kimi-api-key",
            "k",
            "--base-url",
            &base,
            "--model",
            "m",
            "--workdir",
            home.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let events: Vec<serde_json::Value> = stdout(&out)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let types: Vec<&str> = events.iter().filter_map(|e| e["type"].as_str()).collect();
    assert_eq!(
        types,
        vec![
            "turn.started",
            "item.updated",
            "item.completed",
            "turn.completed"
        ],
        "events: {events:?}"
    );
    assert_eq!(events[1]["item"]["type"], "agent_message");
    assert_eq!(events[2]["item"]["text"], "jsonl reply");
    assert_eq!(events[3]["usage"]["input_tokens"], 10);
    assert_eq!(events[3]["usage"]["output_tokens"], 3);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn import_opencode_copies_assets_into_isolated_config() {
    let home = tmp("import");
    let src = tmp("import-src");
    let oc = src.join("opencode.json");
    std::fs::write(
        &oc,
        r#"{"mcp": {"srv": {"command": "x"}}, "instructions": []}"#,
    )
    .unwrap();

    let out = run_isolated(
        &home,
        &["import", "opencode", "--config", oc.to_str().unwrap()],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert!(stdout(&out).contains("Imported"), "out: {}", stdout(&out));

    let mcp = home.join(".config/freeloop/mcp.json");
    assert!(mcp.is_file(), "expected mcp.json under isolated config dir");
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
    assert_eq!(v["srv"]["command"], "x");

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn exec_reports_provider_error_cleanly() {
    let home = tmp("execerr");
    let out = run_isolated(
        &home,
        &[
            "exec",
            "-p",
            "hi",
            "--provider",
            "kimi",
            "--kimi-api-key",
            "k",
            "--base-url",
            "http://127.0.0.1:1", // nothing listens
            "--model",
            "m",
            "--workdir",
            home.to_str().unwrap(),
        ],
    );
    assert!(!out.status.success());
    assert!(!stderr(&out).is_empty());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn exec_errors_when_schema_path_cannot_be_read() {
    let home = tmp("schema-path");
    let schema_dir = home.join("schema-dir");
    std::fs::create_dir_all(&schema_dir).unwrap();
    let out = run_isolated(
        &home,
        &[
            "exec",
            "-p",
            "hi",
            "--provider",
            "kimi",
            "--kimi-api-key",
            "k",
            "--model",
            "m",
            "--workdir",
            home.to_str().unwrap(),
            "--output-schema",
            schema_dir.to_str().unwrap(),
        ],
    );
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("failed to read output schema"),
        "stderr: {}",
        stderr(&out)
    );
    let _ = std::fs::remove_dir_all(&home);
}
