//! Property-based checks (proptest) — filesystem-backed sandbox invariants.

use std::fs;
use std::path::Path;

use proptest::prelude::*;

use crate::config::{validate_read_path, validate_work_path};
use crate::agent::context::wire::{stamp_model_label, MODEL_LABEL_MARKER};
use crate::chat::ApiMessage;
use crate::tools::redact::{REDACTED, redact_secrets};
use crate::tools::shell::{escape_controls, strip_ansi};
use crate::tools::truncate_bytes;
use crate::tools::web::{DENIED_METADATA_HOSTS, metadata_host_denied};

proptest! {
    #[test]
    fn truncate_bytes_prefix_and_bound(s in "\\PC{0,200}", max in 0usize..512) {
        let t = truncate_bytes(&s, max);
        prop_assert!(s.starts_with(t));
        prop_assert!(t.is_char_boundary(t.len()));
        if max >= s.len() {
            prop_assert_eq!(t, s.as_str());
        } else {
            prop_assert!(t.len() <= max);
        }
    }

    #[test]
    fn escape_controls_has_no_control_chars(s in "\\PC{0,200}") {
        let out = escape_controls(&s);
        prop_assert!(!out.chars().any(char::is_control));
    }

    #[test]
    fn strip_ansi_has_no_esc(s in "\\PC{0,200}") {
        let out = strip_ansi(&s);
        let esc = '\u{001b}';
        prop_assert!(!out.contains(esc));
    }

    #[test]
    fn sk_token_redacted(body in "[a-zA-Z0-9_-]{8,40}") {
        let line = format!("key=sk-{body}");
        let out = redact_secrets(&line);
        prop_assert!(out.contains(REDACTED));
        prop_assert!(!out.contains(&body));
    }

}

#[test]
fn metadata_table_hosts_denied() {
    for h in DENIED_METADATA_HOSTS {
        assert!(metadata_host_denied(h), "{h}");
        assert!(metadata_host_denied(&format!("[{h}]")), "[{h}]");
    }
}

fn temp_workdir(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("freeloop-formal-{label}-{}", std::process::id()))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn stamp_model_label_is_an_idempotent_projection(
        base in "[^\u{0000}]{0,80}",
        m1 in "[^\u{0000}]{0,40}",
        m2 in "[^\u{0000}]{1,40}",
    ) {
        // Algebraic contract of the wire model label: restamping never grows
        // the label stack and never loses the original prompt — stamp(stamp(x,
        // m1), m2) == stamp(x, m2) for non-empty m2. This is what makes the
        // per-request stamp safe across weak→primary escalation, `/model`
        // switches, and fallback retries.
        let mk = |m: &str| {
            let mut msgs = vec![ApiMessage::system(&base)];
            stamp_model_label(&mut msgs, m);
            msgs
        };
        let once = mk(&m2);
        let twice = {
            let first = mk(&m1);
            let mut again = first.clone();
            stamp_model_label(&mut again, &m2);
            again
        };
        prop_assert_eq!(twice[0].text_content(), once[0].text_content());
    }

    #[test]
    fn stamp_model_label_appends_marker_free_model_exactly_once(
        base in "[^\u{0000}]{0,80}",
        model in "[^\\n: ]{0,30}",
    ) {
        // Marker-free model: output = base + marker + model (exactly one
        // marker, base preserved as prefix).
        if model.is_empty() {
            return Ok(()); // empty model is the no-op arm, covered below
        }
        let mut msgs = vec![ApiMessage::system(&base)];
        stamp_model_label(&mut msgs, &model);
        let text = msgs[0].text_content().unwrap();
        let expected = format!("{MODEL_LABEL_MARKER}{model}");
        prop_assert_eq!(text.matches(MODEL_LABEL_MARKER).count(), 1);
        prop_assert!(text.ends_with(&expected));
        prop_assert!(text.starts_with(base.as_str()));
    }

    #[test]
    fn stamp_model_label_empty_model_is_identity(s in "[^\u{0000}]{0,80}") {
        let mut msgs = vec![ApiMessage::system(&s)];
        stamp_model_label(&mut msgs, "");
        let text = msgs[0].text_content();
        prop_assert_eq!(text.as_deref(), Some(s.as_str()));
    }

    #[test]
    fn append_digest_to_system_is_an_idempotent_projection(
        base in "[^\u{0000}]{0,80}",
        digest in r"\PC{0,200}",
    ) {
        use crate::agent::context::wire::append_digest_to_system;
        // Algebraic contract of the rolling digest: re-injecting the same
        // digest never stacks a second copy and never loses the prompt or
        // earlier content — the digest is rebuilt fresh per request, so
        // injection is idempotent and the stored history stays digest-free.
        let mk = |d: &str| {
            let mut msgs = vec![ApiMessage::system(&base)];
            append_digest_to_system(&mut msgs, d);
            msgs
        };
        let once = mk(&digest);
        let mut twice = once.clone();
        append_digest_to_system(&mut twice, &digest);
        prop_assert_eq!(
            twice[0].text_content(),
            once[0].text_content(),
            "digest must not stack"
        );
        if !digest.is_empty() {
            let text = twice[0].text_content().unwrap();
            prop_assert!(text.starts_with(base.as_str()), "base prompt preserved");
            prop_assert!(text.contains(&digest), "digest content present");
            prop_assert!(text.contains("earlier conversation digest"));
        }
    }

    #[test]
    fn validate_work_path_accepts_nested_file(name in "[a-z][a-z0-9]{0,12}") {
        let dir = temp_workdir("work");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rel = format!("sub/{name}.txt");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join(&rel), "x").unwrap();
        let resolved = validate_work_path(&dir, Path::new(&rel)).unwrap();
        let work = dir.canonicalize().unwrap();
        prop_assert!(resolved.starts_with(work));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_read_path_extra_root(name in "[a-z][a-z0-9]{0,8}") {
        let base = temp_workdir("extra");
        let work = base.join("work");
        let extra = base.join("extra");
        let _ = fs::remove_dir_all(&base);
        for d in [&work, &extra] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(extra.join(format!("{name}.rs")), "e").unwrap();
        let roots = vec![extra.clone()];
        let resolved = validate_read_path(&work, &roots, &extra.join(format!("{name}.rs"))).unwrap();
        prop_assert!(resolved.starts_with(extra.canonicalize().unwrap()));
        let _ = fs::remove_dir_all(&base);
    }
}