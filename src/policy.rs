//! Persistent write/edit permission policy — the mature form of the
//! session always-allow memory. Ordered rules, first match wins:
//!
//! ```toml
//! [[policy]]
//! action = "deny"
//! paths = [".env", ".env.*", "**/.env", "**/.env.*", "*.pem", "id_*"]
//!
//! [[policy]]
//! action = "allow"
//! paths = ["src/**", "tests/**", "docs/**"]
//! ```
//!
//! Semantics (security-critical, proof-pinned in `verify/formal_proofs.rs`):
//!
//! - **First match wins** — evaluation is ordered; a path matched by an
//!   earlier rule is never affected by later ones.
//! - **Global-before-project composition** — rules concatenate global ++
//!   project overlay, so a trusted project's `allow` can never weaken the
//!   user's own `deny` (first-match makes ordering the enforcement).
//! - **Deny beats everything** — policy evaluation happens before the
//!   session `writes_always_approved` memory and before any prompt; a
//!   denied write never reaches the interactive gate at all.
//! - **No match = ask** — absence of rules is exactly today's behavior.

use serde::Deserialize;

use crate::tools::glob_matches;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PolicyAction {
    Allow,
    Deny,
}

/// One `[[policy]]` table. `paths` are workdir-relative globs (`*`/`?`/`**`
/// — the same matcher as `glob_file_search`).
#[derive(Debug, Clone, Deserialize)]
pub struct PolicyRule {
    pub action: PolicyAction,
    #[serde(default)]
    pub paths: Vec<String>,
}

impl PolicyRule {
    pub fn matches(&self, rel_path: &str) -> bool {
        self.paths.iter().any(|p| glob_matches(p, rel_path))
    }
}

/// First-match-wins evaluation. `None` = no rule covers the path — the
/// interactive gate decides (today's behavior).
pub fn eval_write_policy(rules: &[PolicyRule], rel_path: &str) -> Option<PolicyAction> {
    rules.iter().find(|r| r.matches(rel_path)).map(|r| r.action)
}

/// The write batch resolves per call, not per step: different targets in
/// one model step can split across deny/allow/ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WriteCallGate {
    /// Hard deny — the write never executes, no prompt can rescue it.
    PolicyDenied(String),
    /// Silent allow — executes with no prompt and no banner noise.
    PolicyAllowed,
    /// No rule matched — the interactive gate (memory or prompt) decides.
    Interactive,
}

/// Resolve one write call's gate from its target paths. Deny is sticky:
/// ANY denied target refuses the whole call (a multi_edit is atomic — it
/// can't partially apply). Allow requires EVERY target allowed; a mixed
/// batch stays interactive so the uncovered files still prompt.
pub(crate) fn gate_write_call(rules: &[PolicyRule], name: &str, args: &str) -> WriteCallGate {
    let paths = write_target_paths(name, args);
    if paths.is_empty() {
        return WriteCallGate::Interactive;
    }
    let verdicts: Vec<Option<PolicyAction>> =
        paths.iter().map(|p| eval_write_policy(rules, p)).collect();
    if let Some((i, _)) = verdicts
        .iter()
        .enumerate()
        .find(|(_, v)| **v == Some(PolicyAction::Deny))
    {
        return WriteCallGate::PolicyDenied(paths[i].clone());
    }
    if verdicts.iter().all(|v| *v == Some(PolicyAction::Allow)) {
        return WriteCallGate::PolicyAllowed;
    }
    WriteCallGate::Interactive
}

/// Every workdir-relative path a write call mutates — same expansion as
/// the approval banner (`multi_edit` lists each target).
pub(crate) fn write_target_paths(name: &str, args: &str) -> Vec<String> {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(args) else {
        return Vec::new();
    };
    if name == "multi_edit" {
        return json
            .get("edits")
            .and_then(|e| e.as_array())
            .map(|edits| {
                edits
                    .iter()
                    .filter_map(|e| e.get("path").and_then(|p| p.as_str()).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
    }
    json.get("path")
        .and_then(|p| p.as_str())
        .map(|p| vec![p.to_string()])
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(pairs: &[(&str, &[&str])]) -> Vec<PolicyRule> {
        pairs
            .iter()
            .map(|(action, paths)| PolicyRule {
                action: if *action == "deny" {
                    PolicyAction::Deny
                } else {
                    PolicyAction::Allow
                },
                paths: paths.iter().map(|s| s.to_string()).collect(),
            })
            .collect()
    }

    #[test]
    fn first_match_wins_over_later_rules() {
        let r = rules(&[("deny", &[".env"]), ("allow", &["**"])]);
        assert_eq!(eval_write_policy(&r, ".env"), Some(PolicyAction::Deny));
        assert_eq!(eval_write_policy(&r, "src/a.rs"), Some(PolicyAction::Allow));
        // Reversed order flips the verdict — ordering IS the enforcement.
        let flipped = rules(&[("allow", &["**"]), ("deny", &[".env"])]);
        assert_eq!(
            eval_write_policy(&flipped, ".env"),
            Some(PolicyAction::Allow)
        );
    }

    #[test]
    fn no_match_means_interactive() {
        let r = rules(&[("allow", &["src/**"])]);
        assert_eq!(eval_write_policy(&r, "README.md"), None);
        assert_eq!(eval_write_policy(&[], "src/a.rs"), None);
    }

    #[test]
    fn glob_segments_do_not_leak() {
        let r = rules(&[("allow", &["src/**"])]);
        // `src/**` must not swallow `src2/` or a bare `src` file.
        assert_eq!(eval_write_policy(&r, "src2/a.rs"), None);
        assert_eq!(eval_write_policy(&r, "srcx"), None);
        // `.env` exact does not match `.envx` — but `.env.*` does.
        let env = rules(&[("deny", &[".env", ".env.*"])]);
        assert_eq!(eval_write_policy(&env, ".envx"), None);
        assert_eq!(
            eval_write_policy(&env, ".env.local"),
            Some(PolicyAction::Deny)
        );
    }

    #[test]
    fn deny_in_any_target_refuses_the_whole_call() {
        let r = rules(&[("deny", &[".env"]), ("allow", &["src/**"])]);
        let args = r#"{"edits":[{"path":"src/a.rs","old_string":"x","new_string":"y"},{"path":".env","old_string":"x","new_string":"y"}]}"#;
        assert_eq!(
            gate_write_call(&r, "multi_edit", args),
            WriteCallGate::PolicyDenied(".env".into())
        );
    }

    #[test]
    fn allow_requires_every_target_covered() {
        let r = rules(&[("allow", &["src/**"])]);
        let covered = r#"{"edits":[{"path":"src/a.rs","old_string":"x","new_string":"y"},{"path":"src/b.rs","old_string":"x","new_string":"y"}]}"#;
        assert_eq!(
            gate_write_call(&r, "multi_edit", covered),
            WriteCallGate::PolicyAllowed
        );
        // One uncovered target keeps the whole call interactive.
        let mixed = r#"{"edits":[{"path":"src/a.rs","old_string":"x","new_string":"y"},{"path":"README.md","old_string":"x","new_string":"y"}]}"#;
        assert_eq!(
            gate_write_call(&r, "multi_edit", mixed),
            WriteCallGate::Interactive
        );
    }

    #[test]
    fn single_file_tools_gate_on_their_path() {
        let r = rules(&[("deny", &["secrets/**"]), ("allow", &["src/**"])]);
        assert_eq!(
            gate_write_call(
                &r,
                "write_file",
                r#"{"path":"secrets/key.pem","content":"x"}"#
            ),
            WriteCallGate::PolicyDenied("secrets/key.pem".into())
        );
        assert_eq!(
            gate_write_call(
                &r,
                "patch_file",
                r#"{"path":"src/a.rs","old_string":"x","new_string":"y"}"#
            ),
            WriteCallGate::PolicyAllowed
        );
        assert_eq!(
            gate_write_call(&r, "write_file", r#"{"path":"notes.md","content":"x"}"#),
            WriteCallGate::Interactive
        );
    }

    #[test]
    fn unparseable_args_stay_interactive() {
        let r = rules(&[("allow", &["**"])]);
        assert_eq!(
            gate_write_call(&r, "write_file", "junk"),
            WriteCallGate::Interactive
        );
    }
}
