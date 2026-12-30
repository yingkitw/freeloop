//! Redact likely secrets in tool output before it is sent to the model.
//!
//! Placeholders are **tagged** (`[REDACTED:<8-hex of value>]`) so that a
//! secret the model must not see can still be *restored on disk* without the
//! model ever seeing it: write tools resolve a placeholder against the file's
//! current contents before applying (crush v1.1.0 write-back parity — the
//! model reading a secrets file and rewriting it cannot corrupt the real
//! values). Deterministic hash ⇒ same value, same tag, always; no registry.

#[cfg(test)]
pub(crate) const REDACTED: &str = "[REDACTED]";
const REDACTED_TAG_PREFIX: &str = "[REDACTED:";

/// Scrub common secret shapes from tool result text (API history path).
pub fn scrub_tool_output(text: &str) -> String {
    redact_secrets(text)
}

pub fn redact_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&redact_line(line));
    }
    if text.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// FNV-1a over bytes — fixed constants, stable forever (a placeholder must
/// resolve identically across process restarts for write-back to be safe).
fn secret_hash(value: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in value.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

pub(crate) fn tagged(value: &str) -> String {
    format!("{REDACTED_TAG_PREFIX}{}]", secret_hash(value))
}

/// Redactable spans on one line: `(range, placeholder)` — the placeholder
/// that replaces the span in the model's view. Callers slice `line` by range
/// for the original value.
pub(crate) fn secret_spans(line: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut spans = Vec::new();
    if line.contains("-----BEGIN") && line.contains("PRIVATE KEY-----") {
        spans.push((0..line.len(), tagged(line)));
        return spans;
    }
    if looks_like_env_secret(line)
        && let Some((k, v)) = line.split_once('=')
        && !v.is_empty()
    {
        let start = k.len() + 1;
        spans.push((start..line.len(), tagged(v)));
        return spans;
    }
    if let Some(i) = line.to_ascii_lowercase().find("bearer ")
        && let Some(rest) = line.get(i + 7..)
        && let token = rest.split_whitespace().next().unwrap_or("")
        && token.len() >= 12
    {
        spans.push((i..i + 7 + token.len(), format!("Bearer {}", tagged(token))));
        return spans;
    }
    for prefix in [
        "sk-",
        "sk_live_",
        "sk_test_",
        "xoxb-",
        "ghp_",
        "gho_",
        "github_pat_",
    ] {
        let mut search = 0;
        while let Some(i) = line[search..].find(prefix) {
            let start = search + i;
            let rest = &line[start + prefix.len()..];
            let len = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .count();
            if len >= 8 {
                let value = prefix.to_string() + &rest[..len];
                spans.push((start..start + prefix.len() + len, tagged(&value)));
                search = start + prefix.len() + len;
            } else {
                search = start + prefix.len();
            }
        }
    }
    spans
}

fn redact_line(line: &str) -> String {
    let spans = secret_spans(line);
    if spans.is_empty() {
        return line.to_string();
    }
    let mut out = line.to_string();
    // Replace back-to-front so earlier ranges stay valid.
    for (range, placeholder) in spans.iter().rev() {
        out.replace_range(range.clone(), placeholder);
    }
    out
}

/// Resolve tagged placeholders in `incoming` against secrets actually
/// present in `disk` — the same file the write tools target. The model
/// copies `[REDACTED:…]` from its own redacted view; the real value is
/// restored on disk without ever being shown to the model. Returns the
/// restored content and the number of substitutions.
pub fn untag_secrets(disk: &str, incoming: &str) -> (String, usize) {
    if !incoming.contains(REDACTED_TAG_PREFIX) {
        return (incoming.to_string(), 0);
    }
    let mut out = incoming.to_string();
    let mut n = 0;
    for line in disk.lines() {
        for (range, placeholder) in secret_spans(line) {
            if placeholder == line {
                continue; // whole-line span identical to its own line
            }
            let original = &line[range];
            let mut search = 0;
            while let Some(i) = out[search..].find(&placeholder) {
                let at = search + i;
                out.replace_range(at..at + placeholder.len(), original);
                n += 1;
                search = at + original.len();
            }
        }
    }
    (out, n)
}

/// Restore path shared by write execution and the pre-execution preview, so
/// the approved diff is byte-identical to what lands on disk. Fast path:
/// content without tagged placeholders passes through untouched.
pub(crate) fn restore_tags(disk: Option<&str>, content: &str) -> (String, usize) {
    match disk {
        Some(disk) if content.contains(REDACTED_TAG_PREFIX) => untag_secrets(disk, content),
        _ => (content.to_string(), 0),
    }
}

fn looks_like_env_secret(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('=') {
        return false;
    }
    let key = trimmed.split('=').next().unwrap_or("").to_ascii_uppercase();
    key.contains("API_KEY")
        || key.contains("SECRET")
        || key.contains("TOKEN")
        || key.contains("PASSWORD")
        || key.contains("PRIVATE_KEY")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_sk_key_with_tagged_placeholder() {
        let line = "key=sk-abcdefghijklmnopqrstuvwxyz123456";
        let out = redact_line(line);
        assert!(out.starts_with("key=[REDACTED:"), "{out}");
        assert!(out.ends_with(']'), "{out}");
        assert!(!out.contains("abcdefghijklmnopqrstuvwxyz"));
    }

    #[test]
    fn tags_are_deterministic_per_value() {
        assert_eq!(tagged("sk-abcdefgh"), tagged("sk-abcdefgh"));
        assert_ne!(tagged("sk-abcdefgh"), tagged("sk-abcdefgh2"));
        assert!(tagged("v").starts_with(REDACTED_TAG_PREFIX));
    }

    #[test]
    fn leaves_normal_lines() {
        assert_eq!(redact_line("hello world"), "hello world");
    }

    #[test]
    fn bearer_tokens_tagged() {
        let line = "Authorization: Bearer 0123456789abcdef";
        let out = redact_line(line);
        assert!(out.contains("Bearer [REDACTED:"), "{out}");
        assert!(!out.contains("0123456789"));
    }

    #[test]
    fn private_key_lines_tagged_whole() {
        let line = "-----BEGIN OPENSSH PRIVATE KEY-----";
        let out = redact_line(line);
        assert!(out.starts_with("[REDACTED:"), "{out}");
        assert!(!out.contains("OPENSSH"));
    }

    #[test]
    fn untag_restores_value_against_disk() {
        let disk = "API_KEY=supersecretvalue123\nOTHER=plain\n";
        let view = redact_secrets(disk);
        assert!(view.contains("[REDACTED:"), "{view}");
        let (restored, n) = untag_secrets(disk, &view);
        assert_eq!(n, 1, "{view} → {restored}");
        assert_eq!(restored, disk);
    }

    #[test]
    fn untag_is_a_noop_without_placeholders_or_disk_matches() {
        let (out, n) = untag_secrets("plain disk", "content with [REDACTED:abcd1234]");
        assert_eq!(n, 0);
        assert!(
            out.contains("[REDACTED:abcd1234]"),
            "unresolvable tag stays literal"
        );
        assert_eq!(untag_secrets("x=1", "no markers here").1, 0);
    }

    #[test]
    fn boundary_lengths_redact_exactly_at_minimums() {
        // Minimums are part of the contract: a token shorter than the minimum
        // stays literal (false-positive guard), one at the minimum redacts.
        assert!(
            !redact_line("Authorization: Bearer abcdefghijk").contains("[REDACTED:"),
            "11-char bearer token stays literal"
        );
        assert!(
            redact_line("Authorization: Bearer abcdefghijkl").contains("[REDACTED:"),
            "exactly-12 bearer token redacts"
        );
        assert!(!redact_line("k=sk-1234567").contains("[REDACTED:"));
        assert!(redact_line("k=sk-12345678").contains("[REDACTED:"));
    }

    #[test]
    fn tag_hash_is_pinned_stable_forever() {
        // Golden FNV-1a pin: placeholders must resolve identically across
        // process restarts and versions (write-back restore depends on it) —
        // determinism-vs-itself tests cannot catch constant mutations.
        assert_eq!(tagged("sk-abcdefgh"), "[REDACTED:290ffed2]");
    }

    #[test]
    fn env_secret_keywords_each_redact_and_plain_keys_stay() {
        for key in ["SECRET", "PASSWORD", "PRIVATE_KEY", "API_KEY", "TOKEN"] {
            let line = format!("{key}=supersecretvalue123");
            assert!(
                redact_line(&line).contains("[REDACTED:"),
                "{key} arm must redact: {line}"
            );
        }
        assert_eq!(
            redact_line("DEBUG=1"),
            "DEBUG=1",
            "non-secret key stays literal"
        );
    }

    #[test]
    fn untag_preserves_unrelated_placeholder_text() {
        // Literally writing docs about redaction — a tag that matches no disk
        // secret is left alone (our own repo writes such text).
        let disk = "TOKEN=abcdef0123456789";
        let (out, n) = untag_secrets(disk, "docs say [REDACTED:deadbeef]");
        assert_eq!(n, 0, "{out}");
        assert_eq!(out, "docs say [REDACTED:deadbeef]");
    }
}
