//! Pre-execution write previews: compute what a write/patch/multi_edit
//! call *would* produce, without touching disk. Powers the approval
//! banner's informed-consent diff. Everything here is best-effort — a
//! preview that can't be computed degrades to `content: None` and never
//! affects the gate verdict itself (the gate is the security mechanism;
//! the preview is information).

use std::path::Path;

use crate::chat::FileDiffUi;
use crate::config::resolve_work_output_path;
use crate::tools::diff::build_file_diff;
use crate::tools::fs::{PatchFileArgs, WriteFileArgs, apply_patch_text};
use crate::tools::multi_edit::MultiEditArgs;

/// Full-fidelity preview content: the before/after text plus the derived
/// unified diff. `old_text: None` strictly means the file did not exist —
/// unreadable/oversized/binary priors yield no preview at all rather than
/// misrepresenting an overwrite as a creation.
pub struct PreviewContent {
    /// The model's relative spelling — matches the post-write transcript diff.
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: String,
    pub diff: FileDiffUi,
}

/// One banner line plus its pre-execution content when computable.
pub struct WritePreview {
    pub label: String,
    pub content: Option<PreviewContent>,
}

fn content_for(
    path: &Path,
    rel: &str,
    prior: Option<String>,
    new: String,
) -> Option<PreviewContent> {
    let diff = build_file_diff(prior.as_deref(), &new, rel);
    let _ = path; // resolution happened at the call sites — see note in callers
    Some(PreviewContent {
        path: rel.to_string(),
        old_text: prior,
        new_text: new,
        diff,
    })
}

/// Prior read with three-way honesty: missing file → `Some(None)` (a real
/// creation), readable file → `Some(Some(text))`, exists-but-unusable
/// (oversized/binary/unreadable) → `None` (no honest preview possible).
fn honest_prior(path: &Path) -> Option<Option<String>> {
    if !path.exists() {
        return Some(None);
    }
    let size = std::fs::metadata(path).ok()?.len();
    if size > 1024 * 1024 {
        return None;
    }
    std::fs::read_to_string(path).ok().map(Some)
}

/// Preview one write tool call. Returns one entry per target file —
/// `multi_edit` expands to cumulative per-file diffs (edits to the same
/// file thread, matching real execution order). Empty vec means the call
/// was unparseable — the banner falls back to the bare tool name upstream.
pub(crate) fn preview_write_call(workdir: &Path, name: &str, args: &str) -> Vec<WritePreview> {
    match name {
        "write_file" => {
            let Ok(a) = serde_json::from_str::<WriteFileArgs>(args) else {
                return Vec::new();
            };
            let content = resolve_work_output_path(workdir, Path::new(&a.path))
                .ok()
                .and_then(|p| {
                    honest_prior(&p).and_then(|prior| {
                        // Restore tags exactly as execution will, so the
                        // approved diff is what lands on disk.
                        let (content, _) =
                            crate::tools::redact::restore_tags(prior.as_deref(), &a.content);
                        content_for(&p, &a.path, prior, content)
                    })
                });
            vec![WritePreview {
                label: format!("write_file {}", a.path),
                content,
            }]
        }
        "patch_file" => {
            let Ok(a) = serde_json::from_str::<PatchFileArgs>(args) else {
                return Vec::new();
            };
            vec![WritePreview {
                label: format!("patch_file {}", a.path),
                content: preview_one_patch(workdir, &a),
            }]
        }
        "multi_edit" => {
            let Ok(a) = serde_json::from_str::<MultiEditArgs>(args) else {
                return Vec::new();
            };
            preview_multi(workdir, &a.edits)
        }
        _ => Vec::new(),
    }
}

fn preview_one_patch(workdir: &Path, a: &PatchFileArgs) -> Option<PreviewContent> {
    let path = resolve_work_output_path(workdir, Path::new(&a.path)).ok()?;
    let prior = honest_prior(&path)??; // missing file: patch can't apply either
    let (old_string, _) = crate::tools::redact::restore_tags(Some(&prior), &a.old_string);
    let (new_string, _) = crate::tools::redact::restore_tags(Some(&prior), &a.new_string);
    let cleaned = PatchFileArgs {
        old_string,
        new_string,
        ..a.clone()
    };
    let new = apply_patch_text(&prior, &cleaned).ok()?;
    content_for(&path, &a.path, Some(prior), new)
}

/// Cumulative per-file previews: edits against the same path apply to the
/// running content (as real execution does via disk round-trips), and the
/// diff shown is original-disk vs final — what approval needs to judge.
fn preview_multi(workdir: &Path, edits: &[PatchFileArgs]) -> Vec<WritePreview> {
    // Insertion-ordered per-file threading: rel → (original prior, running content).
    let mut order: Vec<String> = Vec::new();
    let mut files: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    for edit in edits {
        if !files.contains_key(&edit.path) {
            let prior = resolve_work_output_path(workdir, Path::new(&edit.path))
                .ok()
                .and_then(|p| honest_prior(&p).and_then(|pr| pr));
            let Some(prior) = prior else {
                continue; // missing/unreadable target — no honest preview
            };
            order.push(edit.path.clone());
            files.insert(edit.path.clone(), (prior.clone(), prior));
        }
        let Some((_, running)) = files.get_mut(&edit.path) else {
            continue;
        };
        // Same restore-tags step as execution (patch_file) — keep the
        // cumulative preview byte-identical to what multi_edit writes.
        let (old_string, _) = crate::tools::redact::restore_tags(Some(running), &edit.old_string);
        let (new_string, _) = crate::tools::redact::restore_tags(Some(running), &edit.new_string);
        let cleaned = PatchFileArgs {
            old_string,
            new_string,
            ..edit.clone()
        };
        let Ok(new) = apply_patch_text(running, &cleaned) else {
            files.remove(&edit.path);
            order.retain(|p| p != &edit.path);
            continue;
        };
        *running = new;
    }
    order
        .into_iter()
        .filter_map(|rel| {
            let (prior, final_text) = files.remove(&rel)?;
            let content = resolve_work_output_path(workdir, Path::new(&rel))
                .ok()
                .and_then(|p| content_for(&p, &rel, Some(prior), final_text));
            Some(WritePreview {
                label: format!("multi_edit {rel}"),
                content,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("freeloop-preview-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_file_preview_new_file_is_all_additions() {
        let dir = tmp("new");
        let args = r#"{"path":"out.txt","content":"hello\nworld\n"}"#;
        let previews = preview_write_call(&dir, "write_file", args);
        assert_eq!(previews.len(), 1);
        assert_eq!(previews[0].label, "write_file out.txt");
        let content = previews[0].content.as_ref().expect("preview content");
        assert!(content.old_text.is_none(), "missing file = creation");
        assert_eq!(content.new_text, "hello\nworld\n");
        assert!(content.diff.is_new_file);
        assert_eq!(content.diff.lines_added, 2);
        // Nothing written — preview must not touch disk.
        assert!(!dir.join("out.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_file_preview_existing_shows_delta() {
        let dir = tmp("delta");
        std::fs::write(dir.join("a.txt"), "old line\n").unwrap();
        let args = r#"{"path":"a.txt","content":"new line\n"}"#;
        let previews = preview_write_call(&dir, "write_file", args);
        let content = previews[0].content.as_ref().expect("content");
        assert_eq!(content.old_text.as_deref(), Some("old line\n"));
        assert!(!content.diff.is_new_file);
        assert_eq!(content.diff.lines_added, 1);
        assert_eq!(content.diff.lines_removed, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_resolves_redacted_placeholders_identically_to_execution() {
        // The approved diff must be byte-identical to what lands on disk:
        // tagged placeholders from the model's redacted view are resolved in
        // the preview exactly as write_file will resolve them.
        let dir = tmp("untag-preview");
        let real = "API_KEY=supersecretvalue123\nLOG_LEVEL=debug\n";
        std::fs::write(dir.join(".env"), real).unwrap();
        let view = crate::tools::redact::redact_secrets(real);
        let edited = view.replace("LOG_LEVEL=debug", "LOG_LEVEL=info");
        let args = serde_json::json!({"path": ".env", "content": edited}).to_string();
        let previews = preview_write_call(&dir, "write_file", args.as_str());
        let content = previews[0].content.as_ref().expect("content");
        assert!(
            !content.new_text.contains("[REDACTED:"),
            "preview shows the resolved content: {}",
            content.new_text
        );
        assert!(content.new_text.contains("supersecretvalue123"));
        // ...and execution produces exactly that file.
        let out = crate::tools::fs::write_file(
            &dir,
            crate::tools::fs::WriteFileArgs {
                path: ".env".into(),
                content: edited,
            },
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(".env")).unwrap(),
            content.new_text,
            "preview == execution"
        );
        assert!(out.summary.contains("restored 1 redacted placeholder"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn patch_preview_applies_exact_match_semantics() {
        let dir = tmp("patch");
        std::fs::write(dir.join("b.rs"), "fn main() {}\n").unwrap();
        let args = r#"{"path":"b.rs","old_string":"main","new_string":"start"}"#;
        let previews = preview_write_call(&dir, "patch_file", args);
        let content = previews[0].content.as_ref().expect("content");
        assert!(
            content.diff.unified.contains("fn start() {}"),
            "{}",
            content.diff.unified
        );
        // Unmatched patch → no preview, never an error.
        let bad = r#"{"path":"b.rs","old_string":"missing","new_string":"x"}"#;
        assert!(
            preview_write_call(&dir, "patch_file", bad)[0]
                .content
                .is_none()
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("b.rs")).unwrap(),
            "fn main() {}\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_edit_threads_edits_to_the_same_file() {
        let dir = tmp("multi");
        std::fs::write(dir.join("m.rs"), "aaa\n").unwrap();
        // Second edit's old_string only exists after the first applies —
        // proves threading, not independent application against disk.
        let args = r#"{"edits":[
            {"path":"m.rs","old_string":"aaa","new_string":"bbb"},
            {"path":"m.rs","old_string":"bbb","new_string":"ccc"}
        ]}"#;
        let previews = preview_write_call(&dir, "multi_edit", args);
        assert_eq!(previews.len(), 1, "one cumulative preview per file");
        let content = previews[0].content.as_ref().expect("content");
        assert!(
            content.diff.unified.contains("+ccc"),
            "{}",
            content.diff.unified
        );
        assert!(
            content.diff.unified.contains("-aaa"),
            "{}",
            content.diff.unified
        );
        assert_eq!(content.new_text, "ccc\n");
        assert_eq!(std::fs::read_to_string(dir.join("m.rs")).unwrap(), "aaa\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_edit_two_files_two_previews() {
        let dir = tmp("multi2");
        std::fs::write(dir.join("x.rs"), "x\n").unwrap();
        std::fs::write(dir.join("y.rs"), "y\n").unwrap();
        let args = r#"{"edits":[
            {"path":"x.rs","old_string":"x","new_string":"x2"},
            {"path":"y.rs","old_string":"y","new_string":"y2"}
        ]}"#;
        let previews = preview_write_call(&dir, "multi_edit", args);
        assert_eq!(previews.len(), 2);
        assert!(previews.iter().all(|p| p.content.is_some()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn binary_or_missing_target_gives_no_preview() {
        let dir = tmp("bin");
        std::fs::write(dir.join("bin.dat"), [0xff, 0xfe, 0x00]).unwrap();
        let args = r#"{"path":"bin.dat","content":"text"}"#;
        assert!(
            preview_write_call(&dir, "write_file", args)[0]
                .content
                .is_none()
        );
        // patch against a missing file — can't apply, no preview.
        let missing = r#"{"path":"nope.rs","old_string":"a","new_string":"b"}"#;
        assert!(
            preview_write_call(&dir, "patch_file", missing)[0]
                .content
                .is_none()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_json_yields_no_previews_not_a_failure() {
        let dir = tmp("bad");
        assert!(preview_write_call(&dir, "write_file", "junk").is_empty());
        assert!(preview_write_call(&dir, "read_file", "{}").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
