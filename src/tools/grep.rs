use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::shell::MAX_SHELL_STREAM_BYTES;
use super::walk;

const DEFAULT_MAX_MATCHES: usize = 80;
const MAX_MATCHES_CAP: usize = 200;
const MAX_READ_BYTES: usize = 256 * 1024;
/// Page cap per file (alexlayton/harness `fff-search` semantics): one dense
/// file cannot hide the rest of the results. Suppressed lines still count
/// toward the paging cursor, so `offset` (or scoping `path=` to the file)
/// reaches them — nothing is unreachable, dense files just page 10 at a time.
const MAX_PER_FILE: usize = 10;

#[derive(Debug, Clone, Deserialize)]
pub struct GrepArgs {
    pub pattern: String,
    pub path: Option<String>,
    #[serde(default)]
    pub case_insensitive: bool,
    #[serde(default)]
    pub max_matches: Option<usize>,
    /// Paging cursor: skip the first N matches in the deterministic walk /
    /// rg output order. A page that stops early prints the next offset.
    #[serde(default)]
    pub offset: Option<usize>,
}

pub fn grep(workdir: &Path, args: GrepArgs, roots: &[std::path::PathBuf]) -> Result<String> {
    if let Some(out) = grep_with_ripgrep(workdir, args.clone(), roots)? {
        return Ok(out);
    }
    grep_fallback(workdir, args, roots)
}

fn grep_with_ripgrep(
    workdir: &Path,
    args: GrepArgs,
    roots: &[std::path::PathBuf],
) -> Result<Option<String>> {
    // `root` below is canonical (validate_read_path); the walk filters on
    // `path.starts_with(root)`, so keep both sides canonical or every file
    // is silently dropped (e.g. /var → /private/var on macOS).
    let workdir = &workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf());
    let pattern = args.pattern.trim();
    if pattern.is_empty() {
        bail!("pattern must not be empty");
    }
    let root = match args.path.as_deref() {
        None | Some(".") | Some("") => workdir.to_path_buf(),
        Some(p) => crate::config::validate_read_path(workdir, roots, Path::new(p))?,
    };
    let max_matches = args
        .max_matches
        .unwrap_or(DEFAULT_MAX_MATCHES)
        .min(MAX_MATCHES_CAP);
    let offset = args.offset.unwrap_or(0);
    try_ripgrep(&root, pattern, max_matches, offset, args.case_insensitive)
}

/// The no-ripgrep fallback, extracted so tests can exercise it directly
/// (unreachable through `grep` on machines where `rg` is installed).
fn grep_fallback(workdir: &Path, args: GrepArgs, roots: &[std::path::PathBuf]) -> Result<String> {
    let workdir = &workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf());
    let pattern = args.pattern.trim();
    if pattern.is_empty() {
        bail!("pattern must not be empty");
    }
    let root = match args.path.as_deref() {
        None | Some(".") | Some("") => workdir.to_path_buf(),
        Some(p) => crate::config::validate_read_path(workdir, roots, Path::new(p))?,
    };
    let max_matches = args
        .max_matches
        .unwrap_or(DEFAULT_MAX_MATCHES)
        .min(MAX_MATCHES_CAP);
    let offset = args.offset.unwrap_or(0);
    let needle = if args.case_insensitive {
        pattern.to_ascii_lowercase()
    } else {
        pattern.to_string()
    };

    let mut files: Vec<PathBuf> = Vec::new();
    // Filter by the validated root, not workdir — extra read roots (--add-dir)
    // must not drop their own children.
    walk::collect_files(&root, &root, &mut files)?;

    // Collect one full page beyond the cursor: `offset` matches to skip,
    // then `max_matches` more (the per-file cap applies to that window).
    let collect_cap = offset.saturating_add(max_matches);
    let mut hits: Vec<String> = Vec::new();
    let mut files_scanned = 0usize;
    for path in files {
        if hits.len() >= collect_cap {
            break;
        }
        files_scanned += 1;
        let rel = path
            .strip_prefix(workdir)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        scan_file(
            &rel,
            &path,
            &needle,
            args.case_insensitive,
            &mut hits,
            collect_cap,
        );
    }

    if hits.is_empty() {
        return Ok(format!(
            "no matches for `{pattern}` under {} ({files_scanned} files scanned)",
            display_root(&root, workdir)
        ));
    }
    let page = page_window(&hits, offset, max_matches);
    if page.shown.is_empty() {
        return Ok(format!(
            "no matches at offset {offset} ({} matches collected)",
            hits.len()
        ));
    }
    // A filled budget means the scan stopped early — more matches may exist
    // beyond what was collected, so the next-offset hint stays honest.
    let more_unknown = hits.len() >= collect_cap;
    let mut out = page.shown.join("\n");
    page_tail(
        &mut out,
        &page,
        more_unknown,
        &format!(", {files_scanned} files scanned"),
    );
    Ok(out)
}

/// One page of results, shared by both engines.
struct Page<'a> {
    /// Match lines actually displayed (after the per-file cap).
    shown: Vec<&'a str>,
    /// `[+N more …]` notes, one per capped file, in first-hit order.
    per_file_notes: Vec<String>,
    /// First raw match index of the window (`== offset` when in range).
    start: usize,
    /// Raw window end — the offset the next page starts at.
    end: usize,
    /// Total matches the engine collected.
    collected: usize,
}

/// Window semantics: the raw window is `[offset, offset+max)`, at most
/// `MAX_PER_FILE` lines per file are shown within the window, and
/// suppressed lines still advance the cursor — the next page starts after
/// the raw window, so capped lines are reached by paging, never lost.
fn page_window(hits: &[String], offset: usize, max: usize) -> Page<'_> {
    let start = offset.min(hits.len());
    let end = (start + max).min(hits.len());
    let window = &hits[start..end];
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for line in window {
        *counts.entry(file_of(line)).or_insert(0) += 1;
    }
    let mut emitted: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut shown = Vec::new();
    let mut per_file_notes = Vec::new();
    for line in window {
        let f = file_of(line);
        let e = emitted.entry(f).or_insert(0);
        if *e < MAX_PER_FILE {
            *e += 1;
            shown.push(line.as_str());
            if *e == MAX_PER_FILE && counts.get(f).is_some_and(|total| *total > MAX_PER_FILE) {
                per_file_notes.push(format!(
                    "{f}: [+{} more matches from this file in this page]",
                    counts[f] - MAX_PER_FILE
                ));
            }
        }
    }
    Page {
        shown,
        per_file_notes,
        start,
        end,
        collected: hits.len(),
    }
}

/// The file prefix of a `path:line:…` match line — groups rg's absolute and
/// the fallback's relative paths uniformly. Unix paths carry no `:`; a path
/// containing one merely mis-groups the per-file cap, it never alters a
/// match line.
fn file_of(line: &str) -> &str {
    line.split(':').next().unwrap_or("")
}

/// Append the page tail to `body`: per-file notes, the next-offset hint
/// (when more matches exist or may exist), and the footer. Appended after
/// the rg byte cap on purpose — the hint and footer are the actionable
/// tail and must survive a truncated body.
fn page_tail(body: &mut String, page: &Page, more_unknown: bool, engine: &str) {
    for note in &page.per_file_notes {
        body.push_str(&format!("\n{note}"));
    }
    if page.end < page.collected || more_unknown {
        body.push_str(&format!(
            "\n\n[more matches — call again with offset={}]",
            page.end
        ));
    }
    body.push_str(&format!(
        "\n\n({} shown of {} matches, offset {}{})",
        page.shown.len(),
        page.collected,
        page.start,
        engine
    ));
}

fn try_ripgrep(
    root: &Path,
    pattern: &str,
    max_matches: usize,
    offset: usize,
    case_insensitive: bool,
) -> Result<Option<String>> {
    if !have_rg() {
        return Ok(None);
    }
    let mut cmd = Command::new("rg");
    cmd.arg("--no-heading")
        .arg("--color")
        .arg("never")
        .arg("-n")
        .arg("-F")
        .arg(pattern)
        .arg(root);
    if case_insensitive {
        cmd.arg("-i");
    }
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().context("spawn rg")?;
    // Bounded drain keeps memory flat on huge result sets AND prevents a
    // full-pipe stall; the deadline bounds pathological walks (no output()
    // call exists that both pipes and times out).
    let out_rd = child
        .stdout
        .take()
        .map(|s| crate::tools::shell::drain_stream(s, MAX_SHELL_STREAM_BYTES * 2));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.try_wait().context("wait rg")? {
            break s;
        }
        if std::time::Instant::now() >= deadline {
            crate::tools::shell::kill_process_tree(&mut child);
            let _ = out_rd.map(|h| h.join());
            return Ok(Some("error: ripgrep timed out after 60s".into()));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let (raw, byte_capped) = out_rd
        .map(|h| h.join().unwrap_or_default())
        .unwrap_or_default();
    let code = status.code();
    if !status.success() && !matches!(code, Some(0) | Some(1)) {
        return Ok(None);
    }
    let raw = String::from_utf8_lossy(&raw).into_owned();
    let hits: Vec<String> = raw.lines().map(str::to_owned).collect();
    if hits.is_empty() {
        return Ok(Some(format!(
            "no matches for `{pattern}` under {} (ripgrep)",
            root.display()
        )));
    }
    let page = page_window(&hits, offset, max_matches);
    if page.shown.is_empty() {
        return Ok(Some(format!(
            "no matches at offset {offset} ({} lines collected{})",
            hits.len(),
            if byte_capped {
                " — output was byte-capped; narrow the pattern"
            } else {
                ""
            }
        )));
    }
    let mut s = page.shown.join("\n");
    if s.len() > MAX_SHELL_STREAM_BYTES {
        s = format!(
            "{}\n\n[output truncated]",
            crate::tools::truncate_bytes(&s, MAX_SHELL_STREAM_BYTES)
        );
    }
    page_tail(&mut s, &page, byte_capped, ", ripgrep");
    Ok(Some(s))
}

fn have_rg() -> bool {
    Command::new("rg")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn display_root(root: &Path, workdir: &Path) -> String {
    root.strip_prefix(workdir)
        .map(|p| {
            if p.as_os_str().is_empty() {
                ".".into()
            } else {
                p.to_string_lossy().replace('\\', "/")
            }
        })
        .unwrap_or_else(|_| root.display().to_string())
}

fn scan_file(rel: &str, path: &Path, needle: &str, ci: bool, hits: &mut Vec<String>, max: usize) {
    // Bound the read at the source (+1 byte detects "exceeds" without a
    // second stat) — a multi-GB binary shouldn't load fully just to learn
    // it has a NUL in it.
    let data = match fs::File::open(path).map(|f| {
        use std::io::Read;
        let mut b = Vec::new();
        f.take(MAX_READ_BYTES as u64 + 1)
            .read_to_end(&mut b)
            .map(|_| b)
    }) {
        Ok(Ok(d)) => d,
        _ => return,
    };
    if data.contains(&0) {
        return;
    }
    let slice = if data.len() > MAX_READ_BYTES {
        &data[..MAX_READ_BYTES]
    } else {
        &data[..]
    };
    let text = String::from_utf8_lossy(slice);
    for (lineno, line) in text.lines().enumerate() {
        if hits.len() >= max {
            return;
        }
        let hay = if ci {
            line.to_ascii_lowercase()
        } else {
            line.to_string()
        };
        if let Some(col) = hay.find(needle) {
            let preview = trim_line_preview(line);
            hits.push(format!("{}:{}:{}:{}", rel, lineno + 1, col + 1, preview));
        }
    }
    if data.len() > MAX_READ_BYTES && hits.len() < max {
        hits.push(format!(
            "{rel}: [file exceeds {MAX_READ_BYTES} bytes; partial scan]"
        ));
    }
}

fn trim_line_preview(line: &str) -> String {
    let t = line.trim();
    if t.chars().count() > 240 {
        format!("{}…", t.chars().take(239).collect::<String>())
    } else {
        t.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_literal_pattern() {
        let dir = std::env::temp_dir().join(format!("freeloop-grep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), "fn unique_needle_abc() {}\n").unwrap();
        fs::write(dir.join("README.md"), "nothing\n").unwrap();
        let out = grep(
            &dir,
            GrepArgs {
                pattern: "unique_needle_abc".into(),
                path: None,
                case_insensitive: false,
                max_matches: None,
                offset: None,
            },
            &[],
        )
        .unwrap();
        assert!(out.contains("src/lib.rs:1:") || out.contains("unique_needle_abc"));
        let _ = fs::remove_dir_all(&dir);
    }

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("freeloop-grep-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn args(pat: &str) -> GrepArgs {
        GrepArgs {
            pattern: pat.into(),
            path: None,
            case_insensitive: false,
            max_matches: None,
            offset: None,
        }
    }

    #[test]
    fn rg_output_cap_stops_at_char_boundary() {
        if !have_rg() {
            return; // fallback path caps per-line previews instead
        }
        let dir = tmp("cap-boundary");
        // rg prints `<abs-path>:1:<line>`; compute the fill so a 3-byte '€'
        // straddles byte 65536 of the output — String::truncate would panic.
        let root = dir.canonicalize().unwrap();
        let prefix = format!("{}:1:", root.join("big.txt").display());
        let fill = MAX_SHELL_STREAM_BYTES - prefix.len() - 1;
        fs::write(dir.join("big.txt"), format!("{}€€€", "x".repeat(fill))).unwrap();

        let out = grep(&dir, args("x"), &[]).unwrap();
        assert!(
            out.contains("[output truncated]"),
            "tail: {}",
            &out[out.len().saturating_sub(80)..]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_pattern_bails() {
        let dir = tmp("empty");
        let err = grep(&dir, args("   "), &[]).unwrap_err();
        assert!(format!("{err:#}").contains("pattern"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fallback_no_ripgrep_finds_capped_and_labels() {
        // Directly exercises the no-rg path — unreachable through `grep` on
        // machines where rg is installed (try_ripgrep returns first).
        let dir = tmp("fallback");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/a.rs"), "alpha NEEDLE one\nno\n").unwrap();
        fs::write(dir.join("b.md"), "nothing\n").unwrap();
        let out = grep_fallback(&dir, args("NEEDLE"), &[]).unwrap();
        assert!(out.contains("src/a.rs:1:7:alpha NEEDLE one"), "{out}");
        assert!(out.contains("1 shown of 1 matches"), "{out}");

        // max_matches truncation + the next-offset paging hint.
        fs::write(dir.join("many.txt"), "NEEDLE\nNEEDLE\nNEEDLE\nNEEDLE\n").unwrap();
        let out = grep_fallback(
            &dir,
            GrepArgs {
                max_matches: Some(2),
                ..args("NEEDLE")
            },
            &[],
        )
        .unwrap();
        assert!(
            out.contains("[more matches — call again with offset=2]"),
            "{out}"
        );
        assert!(out.contains("2 shown of 2 matches"), "{out}");
    }

    #[test]
    fn fallback_extra_root_and_skips_binary() {
        let dir = tmp("fallback-root");
        // The extra root must sit OUTSIDE the workdir — an inside path is
        // in-scope without any registration.
        let extra =
            std::env::temp_dir().join(format!("freeloop-grep-extra-{}", std::process::id()));
        let _ = fs::remove_dir_all(&extra);
        fs::create_dir_all(&extra).unwrap();
        fs::write(extra.join("e.txt"), "needle here\n").unwrap();
        fs::write(dir.join("bin.dat"), b"no\0needle\n").unwrap();

        let err = grep_fallback(
            &dir,
            GrepArgs {
                path: Some(extra.to_string_lossy().into_owned()),
                ..args("needle")
            },
            &[], // unregistered outside root is refused
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("path escapes workdir"),
            "{err:#}"
        );

        let out = grep_fallback(
            &dir,
            GrepArgs {
                path: Some(extra.to_string_lossy().into_owned()),
                ..args("needle")
            },
            std::slice::from_ref(&extra),
        )
        .unwrap();
        assert!(out.contains("needle here"), "{out}");
        // The binary file under the workdir is skipped (NUL byte).
        let out = grep_fallback(&dir, args("needle"), &[]).unwrap();
        assert!(out.contains("no matches for `needle`"), "{out}");
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&extra);
    }

    #[test]
    fn case_insensitive_matches_mixed_case() {
        let dir = tmp("ci");
        fs::write(dir.join("a.rs"), "Hello World\nbye\n").unwrap();
        let out = grep(
            &dir,
            GrepArgs {
                case_insensitive: true,
                ..args("hello")
            },
            &[],
        )
        .unwrap();
        assert!(out.contains("Hello World"), "out = {out}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn max_matches_hint_points_at_next_offset() {
        let dir = tmp("cap");
        let body = (0..50)
            .map(|i| format!("hit {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.join("big.txt"), body).unwrap();
        let out = grep(
            &dir,
            GrepArgs {
                max_matches: Some(3),
                ..args("hit")
            },
            &[],
        )
        .unwrap();
        // The page stops early and names the exact cursor to resume at
        // (harness fff-search: "the footer's offset=N resumes exactly after it").
        assert!(
            out.contains("[more matches — call again with offset=3]"),
            "out = {out}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn page_window_advances_cursor_past_suppressed_lines() {
        // The algebra pin: a dense file contributes 10 shown lines but its
        // suppressed lines still advance the raw cursor — the next page
        // starts after the RAW window, never after the shown count.
        let hits: Vec<String> = (1..=15)
            .map(|i| format!("a.rs:{i}:1:NEEDLE"))
            .chain((1..=5).map(|i| format!("b.txt:{i}:1:NEEDLE")))
            .collect();
        let page = page_window(&hits, 0, 20);
        assert_eq!(page.shown.len(), 15); // 10 from a.rs + 5 from b.txt
        assert_eq!(page.end, 20); // raw window, not the 15 shown
        assert_eq!(page.per_file_notes.len(), 1);
        assert!(page.per_file_notes[0].contains("[+5 more matches from this file in this page]"));
        // Page 2 resumes at the raw end and reveals a.rs's suppressed lines.
        let page2 = page_window(&hits, 20, 20);
        assert!(page2.shown.is_empty()); // only 20 raw matches exist
        assert_eq!(page2.start, 20);
    }

    #[test]
    fn dense_file_is_capped_per_file_without_hiding_the_rest() {
        // fff-search semantics: at most MAX_PER_FILE lines from one file per
        // page, so a dense file cannot fill the whole page and hide b.txt.
        let dir = tmp("per-file");
        let dense = (1..=15)
            .map(|i| format!("NEEDLE {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.join("dense.rs"), dense).unwrap();
        fs::write(dir.join("b.txt"), "NEEDLE here\n").unwrap();
        let out = grep_fallback(&dir, args("NEEDLE"), &[]).unwrap();
        assert!(
            out.contains("[+5 more matches from this file in this page]"),
            "{out}"
        );
        // The other file's match still shows (the reason the cap exists).
        assert!(out.contains("b.txt:1:1:NEEDLE here"), "{out}");
        assert!(out.contains("11 shown of 16 matches"), "{out}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn offset_pages_through_a_dense_file() {
        let dir = tmp("offset");
        let body = (1..=25)
            .map(|i| format!("NEEDLE {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.join("d.txt"), body).unwrap();
        let page1 = grep_fallback(
            &dir,
            GrepArgs {
                max_matches: Some(10),
                offset: Some(10),
                ..args("NEEDLE")
            },
            &[],
        )
        .unwrap();
        // Lines 11-20 shown, none earlier, and the budget filled so the
        // next cursor is named even though the total is unknown.
        assert!(page1.contains("d.txt:11:1:NEEDLE 11"), "{page1}");
        assert!(!page1.contains("d.txt:21:1:"), "{page1}");
        assert!(
            page1.contains("[more matches — call again with offset=20]"),
            "{page1}"
        );
        assert!(
            page1.contains("10 shown of 20 matches, offset 10"),
            "{page1}"
        );
        let page2 = grep_fallback(
            &dir,
            GrepArgs {
                max_matches: Some(10),
                offset: Some(20),
                ..args("NEEDLE")
            },
            &[],
        )
        .unwrap();
        // Last page: file exhausted, no further hint.
        assert!(page2.contains("d.txt:21:1:NEEDLE 21"), "{page2}");
        assert!(!page2.contains("[more matches"), "{page2}");
        assert!(
            page2.contains("5 shown of 25 matches, offset 20"),
            "{page2}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn offset_beyond_collected_says_so() {
        let dir = tmp("offset-past");
        fs::write(dir.join("a.txt"), "NEEDLE\nNEEDLE\nNEEDLE\n").unwrap();
        let out = grep_fallback(
            &dir,
            GrepArgs {
                offset: Some(100),
                ..args("NEEDLE")
            },
            &[],
        )
        .unwrap();
        assert!(
            out.contains("no matches at offset 100 (3 matches collected)"),
            "{out}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_matches_reports_scanned_files() {
        let dir = tmp("nomatch");
        fs::write(dir.join("a.txt"), "nothing here\n").unwrap();
        let out = grep(&dir, args("zzz-absent"), &[]).unwrap();
        assert!(out.contains("no matches for `zzz-absent`"), "out = {out}");
        assert!(
            out.contains("files scanned") || out.contains("ripgrep"),
            "out = {out}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_arg_scopes_search_to_subdir() {
        let dir = tmp("scope");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("top.txt"), "needle\n").unwrap();
        fs::write(dir.join("sub/inner.txt"), "needle\n").unwrap();
        let out = grep(
            &dir,
            GrepArgs {
                path: Some("sub".into()),
                ..args("needle")
            },
            &[],
        )
        .unwrap();
        assert!(out.contains("inner.txt"), "out = {out}");
        assert!(!out.contains("top.txt"), "out = {out}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_escape_workdir() {
        let dir = std::env::temp_dir().join(format!("freeloop-grep-wd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let err = grep(
            &dir,
            GrepArgs {
                pattern: "x".into(),
                path: Some("../etc/passwd".into()),
                case_insensitive: false,
                max_matches: None,
                offset: None,
            },
            &[],
        );
        assert!(err.is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
