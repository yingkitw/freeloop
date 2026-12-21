//! Bounded exhaustive proofs via the `formalmethods` proof harness (CI-friendly `cargo test`).
//!
//! Panics inside a harness report `Violated`, so these double as never-panics checks.

use formalmethods::{ProofOptions, ProofVerdict, proof};
use serde_json::json;

use crate::mcp::{McpSpec, filter_tools, format_tool_list};
use crate::tools::redact::{REDACTED, redact_secrets};
use crate::tools::shell::{escape_controls, strip_ansi};
use crate::tools::truncate_bytes;

/// Small alphabet: ASCII, controls, ESC, and multi-byte UTF-8.
const BMC_ALPHA: &[char] = &[
    'a', ' ', '\n', '\r', '\t', '\u{1b}', ':', '0', '中', 'é',
];

fn sym_string(len: usize) -> String {
    (0..len).map(|_| proof::any_of(BMC_ALPHA)).collect()
}

fn proof_opts() -> ProofOptions {
    ProofOptions {
        execution_budget: 400_000,
        ..proof::default_options()
    }
}

#[test]
fn proof_truncate_bytes_valid_prefix() {
    let r = proof::verify_with(&proof_opts(), || {
        let len = proof::any_of(&[0usize, 1, 2, 3]);
        let s = sym_string(len);
        let max = usize::from(proof::any::<u8>());
        let t = truncate_bytes(&s, max);
        proof::assert(s.starts_with(t), "truncate_bytes is a prefix of input");
        proof::assert(t.is_char_boundary(t.len()), "truncate at char boundary");
        proof::assert(t.len() <= s.len(), "never longer than input");
        proof::assert(
            t.len() <= max || t.len() == s.len(),
            "bounded by max or full string when max >= len",
        );
    });
    assert_eq!(r.verdict, ProofVerdict::Verified);
}

#[test]
fn proof_escape_controls_never_emits_controls() {
    let r = proof::verify_with(&proof_opts(), || {
        let len = proof::any_of(&[0usize, 1, 2, 3]);
        let s = sym_string(len);
        let out = escape_controls(&s);
        proof::assert(
            !out.chars().any(char::is_control),
            "escape_controls output has no control chars",
        );
    });
    assert_eq!(r.verdict, ProofVerdict::Verified);
}

#[test]
fn proof_strip_ansi_removes_escape() {
    let r = proof::verify_with(&proof_opts(), || {
        let len = proof::any_of(&[0usize, 1, 2, 3]);
        let s = sym_string(len);
        let out = strip_ansi(&s);
        proof::assert(
            !out.contains('\u{1b}'),
            "strip_ansi removes ESC (U+001B)",
        );
    });
    assert_eq!(r.verdict, ProofVerdict::Verified);
}

#[test]
fn proof_redact_marker_has_min_length() {
    let r = proof::verify_with(&proof_opts(), || {
        let len = proof::any_of(&[0usize, 1, 2, 3]);
        let s = sym_string(len);
        let out = redact_secrets(&s);
        if out.contains("[REDACTED:") {
            proof::assert(
                out.len() >= REDACTED.len() + 2,
                "tagged redacted output at least marker length (+tag)",
            );
        }
    });
    assert_eq!(r.verdict, ProofVerdict::Verified);
}

const TOOL_NAMES: &[&str] = &["a", "b", "c", "x"];

#[test]
fn proof_mcp_filter_tools_subset_and_allow() {
    let r = proof::verify_with(&proof_opts(), || {
        let count = proof::any_of(&[0usize, 1, 2, 3]);
        let tools: Vec<serde_json::Value> = (0..count)
            .map(|_| json!({"name": proof::any_of(TOOL_NAMES)}))
            .collect();
        let orig: Vec<String> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(str::to_string))
            .collect();
        let mode = proof::any_of(&[0u8, 1, 2]);
        let spec = match mode {
            1 => McpSpec {
                enabled_tools: vec![proof::any_of(TOOL_NAMES).to_string()],
                ..Default::default()
            },
            2 => McpSpec {
                disabled_tools: vec![proof::any_of(TOOL_NAMES).to_string()],
                ..Default::default()
            },
            _ => McpSpec::default(),
        };
        let out = filter_tools(tools, &spec);
        proof::assert(out.len() <= count, "filter never grows tool list");
        for t in &out {
            let name = t.get("name").and_then(|v| v.as_str()).unwrap_or("");
            proof::assert(
                orig.iter().any(|o| o == name),
                "filtered tools subset of input",
            );
        }
        if !spec.enabled_tools.is_empty() {
            for t in &out {
                let n = t.get("name").and_then(|v| v.as_str()).unwrap_or("");
                proof::assert(
                    spec.enabled_tools.iter().any(|e| e == n),
                    "enabled_tools allow-list",
                );
            }
        }
        if !spec.disabled_tools.is_empty() {
            let banned = &spec.disabled_tools[0];
            for t in &out {
                let n = t.get("name").and_then(|v| v.as_str()).unwrap_or("");
                proof::assert(n != banned.as_str(), "disabled_tools deny");
            }
        }
    });
    assert_eq!(r.verdict, ProofVerdict::Verified);
}

#[test]
fn proof_mcp_format_tool_list_bounded() {
    const DESCS: &[&str] = &["", "d", "longer"];
    let r = proof::verify_with(&proof_opts(), || {
        let count = proof::any_of(&[0usize, 1, 2]);
        if count == 0 {
            proof::assert(format_tool_list(&[]) == "no tools", "empty catalog");
            return;
        }
        let tools: Vec<serde_json::Value> = (0..count)
            .map(|_| {
                json!({
                    "name": proof::any_of(TOOL_NAMES),
                    "description": proof::any_of(DESCS),
                })
            })
            .collect();
        let out = format_tool_list(&tools);
        proof::assert(
            out.len() <= 12 * 1024 + 600,
            "format_tool_list output stays bounded",
        );
        proof::assert(out.contains("schema:true"), "schema discovery hint");
    });
    assert_eq!(r.verdict, ProofVerdict::Verified);
}

/// Interesting glob shapes: exact dotfiles, star-suffixes, `**` subtrees,
/// catch-alls — the cases where first-match ordering actually bites.
// Domain sized for exhaustive verification within the execution budget:
// the theorem is about LIST ORDERING (first-match over global ++ project),
// not glob breadth — glob correctness is proptest-covered separately. What
// matters is covering exact/globstar/catch-all shapes × matching and
// non-matching positions × both actions.
const POLICY_PATTERNS: &[&str] = &[".env", "src/**", "**", "*.rs"];
const POLICY_PATHS: &[&str] = &[".env", "src/a.rs", "src/deep/b.rs", "README.md", "src2/x.rs"];

fn sym_policy_rule() -> crate::policy::PolicyRule {
    let action = if proof::any_of(&[true, false]) {
        crate::policy::PolicyAction::Allow
    } else {
        crate::policy::PolicyAction::Deny
    };
    crate::policy::PolicyRule {
        action,
        paths: vec![proof::any_of(POLICY_PATTERNS).to_string()],
    }
}

fn sym_policy_rules() -> Vec<crate::policy::PolicyRule> {
    let len = proof::any_of(&[0usize, 1, 2]);
    (0..len).map(|_| sym_policy_rule()).collect()
}

/// The enforcement theorem behind `[[policy]]` composition: rules evaluate
/// global ++ project with first-match-wins, so a project overlay — trusted
/// or not — can NEVER weaken a deny the user wrote in their global config.
/// Proven exhaustively over the bounded domain: all rule lists of length
/// ≤ 2 (both sides) × the interesting pattern/path pools.
#[test]
fn proof_policy_project_never_weakens_global_deny() {
    use crate::policy::{PolicyAction, eval_write_policy};
    let r = proof::verify_with(&proof_opts(), || {
        let global = sym_policy_rules();
        let project_len = proof::any_of(&[0usize, 1]);
        let project: Vec<_> = (0..project_len).map(|_| sym_policy_rule()).collect();
        let path = proof::any_of(POLICY_PATHS);
        let mut concatenated = global.clone();
        concatenated.extend(project.clone());
        let g = eval_write_policy(&global, path);
        let c = eval_write_policy(&concatenated, path);
        if g == Some(PolicyAction::Deny) {
            proof::assert(
                c == Some(PolicyAction::Deny),
                "project rules never weaken a global deny",
            );
        }
        // Stronger: ANY global verdict (allow or deny) is stable under
        // project extension — global always wins the first match.
        if g.is_some() {
            proof::assert(c == g, "global verdict is stable under project extension");
        }
    });
    assert_eq!(r.verdict, ProofVerdict::Verified);
}

/// First-match totality: evaluation is deterministic — same input, same
/// verdict — and only ever yields the three documented outcomes.
#[test]
fn proof_policy_eval_is_deterministic() {
    use crate::policy::eval_write_policy;
    let r = proof::verify_with(&proof_opts(), || {
        let rules = sym_policy_rules();
        let path = proof::any_of(POLICY_PATHS);
        proof::assert(
            eval_write_policy(&rules, path) == eval_write_policy(&rules, path),
            "evaluation is deterministic",
        );
    });
    assert_eq!(r.verdict, ProofVerdict::Verified);
}
