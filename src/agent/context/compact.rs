//! Compact layer — shrinks the *stored* `api_history`: tool-result stubbing,
//! tool_call argument stubbing, and whole-turn drops. Unlike `wire`, this is
//! destructive by design (it is what `/compact` and `auto_compact_context` use).
//! Dropped turns are not lost blindly: each one is folded into the rolling
//! digest (pi-style rolling summary, mechanical stage) that rides the wire.

use super::tokens::estimate_text_tokens;
use crate::chat::{ApiMessage, ApiRole};

/// Max chars per tool result in API history (UI may show more).
pub(crate) const TOOL_API_MAX: usize = 6_144;

pub(crate) const COMPACTED_TOOL: &str = "[compacted tool result — use read_file if needed]";
pub(crate) const COMPACT_KEEP_TOOLS: usize = 6;

/// Compacted-tool-stub count within one user turn that triggers the one-shot
/// "context thrash" `[sys]` hint (3 stubs = the model is re-filling the
/// window instead of reading narrower slices).
pub(crate) const COMPACT_THRASH_NOTE: u32 = 3;

/// How much recent tool data compaction keeps intact: a plain count (the
/// unknown-window fallback) or a token budget walked backwards over results
/// (pi `keepRecentTokens` parity — known windows keep ~20k est of recent
/// results full-fidelity and stub everything older).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolKeepWindow {
    Count(usize),
    Tokens(u32),
}

/// Tool-result count kept intact for a backward token budget (sums result
/// bodies newest-first until the budget is reached).
pub(crate) fn keep_recent_tool_count(history: &[ApiMessage], budget: u32) -> usize {
    let mut acc = 0u32;
    let mut kept = 0usize;
    for m in history.iter().rev() {
        if m.role == ApiRole::Tool {
            acc += m.text_content().map_or(0, |t| estimate_text_tokens(&t));
            kept += 1;
            if acc >= budget {
                break;
            }
        }
    }
    kept
}

/// Replace older tool bodies with a short placeholder; keeps the last `keep_recent` tool messages intact.
pub(crate) fn compact_tool_messages(history: &mut [ApiMessage], keep_recent: usize) -> usize {
    let tool_idxs: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == ApiRole::Tool)
        .map(|(i, _)| i)
        .collect();
    if tool_idxs.len() <= keep_recent {
        return 0;
    }
    let n_compact = tool_idxs.len() - keep_recent;
    for idx in tool_idxs.into_iter().take(n_compact) {
        let msg = &history[idx];
        let Some(body) = msg.text_content() else {
            continue;
        };
        if body == COMPACTED_TOOL {
            continue;
        }
        let id = msg.tool_call_id.clone().unwrap_or_default();
        let name = msg.name.clone().unwrap_or_else(|| "tool".into());
        history[idx] = ApiMessage::tool_result(id, name, COMPACTED_TOOL);
    }
    n_compact
}

/// Arguments blobs above this size get stubbed to `{}` by `compact_tool_call_args`.
const CALL_ARGS_STUB_MAX: usize = 512;

/// Stub `tool_calls[].function.arguments` on assistant messages older than the
/// last `keep_recent` tool results (same window as `compact_tool_messages`).
/// Write/patch/multi_edit args hold full file bodies and would otherwise be
/// resent forever; `{}` stays valid JSON for the API.
pub(crate) fn compact_tool_call_args(history: &mut [ApiMessage], keep_recent: usize) -> usize {
    let tool_idxs: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == ApiRole::Tool)
        .map(|(i, _)| i)
        .collect();
    if tool_idxs.len() <= keep_recent {
        return 0;
    }
    let cutoff = tool_idxs[tool_idxs.len() - keep_recent];
    let mut n = 0;
    for msg in history[..cutoff].iter_mut() {
        let Some(calls) = &mut msg.tool_calls else {
            continue;
        };
        for call in calls.iter_mut() {
            if call.function.arguments.len() > CALL_ARGS_STUB_MAX {
                call.function.arguments = "{}".into();
                n += 1;
            }
        }
    }
    n
}

/// Range `[start, end)` of the oldest complete user turn (its user message
/// plus following assistant/tool messages up to the next user). `None` when
/// there is no user message or only the in-flight turn remains.
/// `history[0]` (system) is always kept.
pub(crate) fn oldest_turn_range(history: &[ApiMessage]) -> Option<(usize, usize)> {
    let start = history.iter().position(|m| m.role == ApiRole::User)?;
    let end = history[start + 1..]
        .iter()
        .position(|m| m.role == ApiRole::User)
        .map(|p| start + 1 + p)
        .unwrap_or(history.len());
    if end == history.len() {
        return None;
    }
    Some((start, end))
}

/// Remove the oldest complete user turn. Never splits tool_call
/// pairs, and refuses when only the in-flight turn remains.
/// `history[0]` (system) is always kept.
pub(crate) fn drop_oldest_turn(history: &mut Vec<ApiMessage>) -> bool {
    let Some((start, end)) = oldest_turn_range(history) else {
        return false;
    };
    history.drain(start..end);
    true
}

pub(crate) fn truncate_tool_api(body: &str) -> String {
    let body = crate::tools::redact::scrub_tool_output(body);
    if body.len() <= TOOL_API_MAX {
        return body;
    }
    format!(
        "{}\n\n[tool result truncated at {TOOL_API_MAX} chars]",
        crate::tools::truncate_bytes(&body, TOOL_API_MAX)
    )
}

// --- Rolling digest (pi-style rolling summary, mechanical stage) ---
// When stored compaction must drop a whole turn permanently, its shape is
// folded into a one-line digest fact so later tasks still see what earlier
// ones asked, did, and touched. The digest is injected into the wire copy
// only — `api_history` and `/rewind` stay untouched by it.

/// Max chars of rendered digest riding every request (≈2k tokens).
pub(crate) const DIGEST_MAX_CHARS: usize = 8_000;
/// Per-fact caps for the mechanical digest.
const DIGEST_ASK_MAX: usize = 200;
const DIGEST_ASST_MAX: usize = 150;

pub(crate) const DIGEST_HEADER: &str =
    "\n\n[earlier conversation digest — full details were trimmed from context]";
pub(crate) const DIGEST_TRUNCATED: &str = "\n[digest truncated]";

/// Write/edit tools whose path argument is recorded in digest facts.
const DIGEST_WRITE_TOOLS: &[&str] = &["write_file", "patch_file", "multi_edit"];

/// Fold a dropped turn (its message slice) into one digest fact line:
/// the user's ask, the assistant's outcome snippet, and files written.
pub(crate) fn turn_digest_fact(turn: &[ApiMessage]) -> String {
    let mut out = String::new();
    if let Some(ask) = turn
        .iter()
        .find(|m| m.role == ApiRole::User)
        .and_then(|m| m.text_content())
    {
        let slim = super::slim_stored_user_content(&ask);
        let long = slim.chars().count() > DIGEST_ASK_MAX;
        let ask: String = slim.chars().take(DIGEST_ASK_MAX).collect();
        out.push_str(&format!(
            "- asked: \"{}\"{}",
            ask.trim_end(),
            if long { "…" } else { "" }
        ));
    }
    if let Some(did) = turn
        .iter()
        .find(|m| m.role == ApiRole::Assistant)
        .and_then(|m| m.text_content())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
    {
        let long = did.chars().count() > DIGEST_ASST_MAX;
        let did: String = did.chars().take(DIGEST_ASST_MAX).collect();
        out.push_str(&format!(
            " → did: \"{}\"{}",
            did.trim_end(),
            if long { "…" } else { "" }
        ));
    }
    let files: Vec<String> = turn
        .iter()
        .filter(|m| m.role == ApiRole::Assistant)
        .filter_map(|m| m.tool_calls.as_ref())
        .flat_map(|calls| calls.iter())
        .filter(|c| DIGEST_WRITE_TOOLS.contains(&c.function.name.as_str()))
        .filter_map(|c| serde_json::from_str::<serde_json::Value>(&c.function.arguments).ok())
        .filter_map(|v| {
            v.get("path")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    if !files.is_empty() {
        out.push_str(&format!(" (files: {})", files.join(", ")));
    }
    out
}

/// Render the digest facts (one task per line, newest last).
pub(crate) fn render_digest(facts: &[String]) -> String {
    facts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_api_truncates() {
        let big = "x".repeat(TOOL_API_MAX + 100);
        let t = truncate_tool_api(&big);
        assert!(t.len() < big.len());
        assert!(t.contains("truncated"));
    }

    #[test]
    fn compact_drops_oldest_tools() {
        let mut h = vec![
            ApiMessage::system("s"),
            ApiMessage::tool_result("a", "read_file", "one"),
            ApiMessage::tool_result("b", "read_file", "two"),
            ApiMessage::tool_result("c", "read_file", "three"),
        ];
        let n = compact_tool_messages(&mut h, 1);
        assert_eq!(n, 2);
        assert_eq!(h[1].text_content().unwrap(), COMPACTED_TOOL);
        assert_eq!(h[3].text_content().unwrap(), "three");
    }

    fn assistant_call(args_len: usize) -> ApiMessage {
        use crate::chat::{FunctionCall, ToolCall};
        ApiMessage {
            role: ApiRole::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: "c".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "write_file".into(),
                    arguments: "x".repeat(args_len),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        }
    }

    #[test]
    fn compact_stubs_old_call_args_keeps_recent() {
        let mut h = vec![ApiMessage::system("s"), assistant_call(10_000)];
        for i in 0..6 {
            h.push(ApiMessage::tool_result(format!("t{i}"), "read_file", "b"));
        }
        h.push(assistant_call(10_000));
        h.push(ApiMessage::tool_result("t6", "read_file", "b"));

        let n = compact_tool_call_args(&mut h, 6);
        assert_eq!(n, 1);
        assert_eq!(
            h[1].tool_calls.as_ref().unwrap()[0].function.arguments,
            "{}"
        );
        // The call inside the recent window keeps its arguments.
        assert_eq!(
            h[8].tool_calls.as_ref().unwrap()[0]
                .function
                .arguments
                .len(),
            10_000
        );
    }

    #[test]
    fn compact_call_args_noop_under_keep_window() {
        let mut h = vec![
            ApiMessage::system("s"),
            assistant_call(10_000),
            ApiMessage::tool_result("t", "read_file", "b"),
        ];
        assert_eq!(compact_tool_call_args(&mut h, 6), 0);
        assert_eq!(
            h[1].tool_calls.as_ref().unwrap()[0]
                .function
                .arguments
                .len(),
            10_000
        );
    }

    #[test]
    fn drop_oldest_removes_whole_turn() {
        let mut h = vec![
            ApiMessage::system("s"),
            ApiMessage::user("u1"),
            ApiMessage::tool_result("t1", "read_file", "b"),
            ApiMessage::tool_result("t2", "read_file", "b"),
            ApiMessage::user("u2"),
            ApiMessage::tool_result("t3", "read_file", "b"),
        ];
        assert!(drop_oldest_turn(&mut h));
        assert_eq!(h.len(), 3);
        assert_eq!(h[0].role, ApiRole::System);
        assert_eq!(h[1].text_content().unwrap(), "u2");
    }

    #[test]
    fn drop_oldest_refuses_in_flight_only_turn() {
        let mut h = vec![
            ApiMessage::system("s"),
            ApiMessage::user("u1"),
            ApiMessage::tool_result("t1", "read_file", "b"),
        ];
        assert!(!drop_oldest_turn(&mut h));
        assert_eq!(h.len(), 3);
    }

    #[test]
    fn oldest_turn_range_matches_drop_oldest() {
        let h = vec![
            ApiMessage::system("s"),
            ApiMessage::user("u1"),
            ApiMessage::tool_result("t1", "x", "r"),
            ApiMessage::user("u2"),
            ApiMessage::tool_result("t2", "x", "r"),
        ];
        assert_eq!(oldest_turn_range(&h), Some((1, 3)));
        // No user messages at all / only the in-flight turn.
        let empty = vec![
            ApiMessage::system("s"),
            ApiMessage::tool_result("t", "x", "r"),
        ];
        assert_eq!(oldest_turn_range(&empty), None);
        let in_flight = vec![ApiMessage::system("s"), ApiMessage::user("only")];
        assert_eq!(oldest_turn_range(&in_flight), None);
    }

    #[test]
    fn keep_recent_walks_back_to_budget() {
        let mut h = vec![ApiMessage::system("s")];
        for i in 0..5 {
            // 4000 chars ≈ 1000 est tokens per result.
            h.push(ApiMessage::tool_result(
                format!("t{i}"),
                "read_file",
                "x".repeat(4000),
            ));
        }
        assert_eq!(keep_recent_tool_count(&h, 2_500), 3);
        assert_eq!(keep_recent_tool_count(&h, 100_000), 5);
    }

    #[test]
    fn turn_digest_fact_captures_ask_did_and_files() {
        use crate::chat::{FunctionCall, ToolCall};
        let user = ApiMessage::user("fix the parser\n\n[attached]\n--- @a.rs (3B) ---\nabc");
        let asst_call = ApiMessage {
            role: ApiRole::Assistant,
            content: Some(serde_json::Value::String("rewrote the tokenizer".into())),
            tool_calls: Some(vec![ToolCall {
                id: "c".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "write_file".into(),
                    arguments: serde_json::json!({"path": "src/parse.rs", "content": "x"})
                        .to_string(),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
        };
        let tool = ApiMessage::tool_result("t", "write_file", "wrote");
        let fact = turn_digest_fact(&[user, asst_call, tool]);
        assert!(fact.contains("- asked: \"fix the parser\""), "{fact}");
        assert!(
            !fact.contains("attached"),
            "attachment blocks stripped: {fact}"
        );
        assert!(fact.contains("did: \"rewrote the tokenizer\""), "{fact}");
        assert!(fact.contains("(files: src/parse.rs)"), "{fact}");
    }

    #[test]
    fn turn_digest_fact_tolerates_stubbed_args_and_empty_assistant() {
        let fact = turn_digest_fact(&[
            ApiMessage::user("run the checks"),
            ApiMessage::tool_result("t", "write_file", "ok"),
        ]);
        assert!(fact.contains("- asked: \"run the checks\""), "{fact}");
        assert!(!fact.contains("(files:"), "{fact}");
        assert_eq!(
            turn_digest_fact(&[ApiMessage::tool_result("t", "x", "r")]),
            ""
        );
    }

    #[test]
    fn render_digest_joins_facts() {
        assert_eq!(render_digest(&["a".into(), "b".into()]), "a\nb");
        assert_eq!(render_digest(&[]), "");
    }
}
