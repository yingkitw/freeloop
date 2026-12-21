use std::collections::HashSet;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::agent::Agent;
use crate::chat::{UiMessage, UiRole};
use crate::tui::app::App;
use crate::tui::highlight::{
    collapse_diff_preview, is_shell_stream_body, render_file_result_body, render_message_body,
    render_pre_body, render_shell_streams, render_system_body, render_unified_diff,
};
use crate::tui::theme;

const COLLAPSED_RESULT_CHARS: usize = 480;

pub fn draw_transcript(frame: &mut Frame, area: Rect, agent: &Agent, app: &mut App) {
    let width = area.width.saturating_sub(2).max(1) as usize;
    app.transcript_viewport = area.height.saturating_sub(2).max(1);
    let viewport = usize::from(app.transcript_viewport);

    let messages = agent.ui_messages();
    // Rebuild only when rendered inputs change — markdown/syntect parsing of
    // the whole history on every 16ms busy frame is the expensive part.
    let key = transcript_fingerprint(messages.as_slice(), width, &app.expanded_tools);
    // Rebuild only when a rendered input changed. On a hit the rendered form
    // stays in the cache and only the VISIBLE window is copied out — cloning
    // the whole transcript every frame (2400 lines ≈ 220 µs) to hand ratatui
    // ~20 rows was pure waste (2026-12-21).
    if !matches!(&app.transcript_cache, Some((k, _, _)) if *k == key) {
        let (lines, spans) = transcript_lines(messages.as_slice(), width, app);
        app.transcript_cache = Some((key, lines, spans));
    }
    let total = app.transcript_cache.as_ref().map_or(0, |(_, l, _)| l.len());
    let tool_spans = app
        .transcript_cache
        .as_ref()
        .map(|(_, _, s)| s.clone())
        .unwrap_or_default();
    app.focus_tool_msg_idx = pick_visible_tool(
        &tool_spans,
        total,
        viewport,
        usize::from(app.scroll),
    );
    // No busy row here on purpose: live progress renders once, in the status
    // bar (always visible; this row scrolls away and duplicated the same
    // spinner/phase/elapsed/chars string a third time — audit 2026-12-21).

    let max_scroll = total.saturating_sub(viewport).min(u16::MAX as usize) as u16;
    app.clamp_scroll(max_scroll);

    let scroll = usize::from(app.scroll);
    let start = total.saturating_sub(viewport + scroll);
    let end = (start + viewport).min(total);
    let visible = app
        .transcript_cache
        .as_ref()
        .map(|(_, l, _)| l[start..end].to_vec())
        .unwrap_or_default();

    app.transcript_rect = area;
    app.transcript_visible_start = start;
    app.tool_hit_spans = tool_spans;

    // Static title: the spinner already lives in the status bar. A second
    // animated glyph in a border adds motion without information.
    let mut title = " chat ".to_string();
    if app.scroll > 0 {
        title.push_str(&format!("↑{} ", app.scroll));
    }

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(theme::border());
    let paragraph = Paragraph::new(Text::from(visible)).block(block);
    frame.render_widget(paragraph, area);
}

/// `(first_line, last_line_exclusive, message_index)` for each tool block.
/// Fingerprint of every input `transcript_lines` reads — width, the expanded
/// set, and each message's rendered fields. A collision only costs a stale
/// frame, but full content bytes are hashed so an in-place same-length edit
/// can't slip through.
/// Content fingerprint for the transcript cache: length + a head/tail window
/// instead of every byte.
///
/// Hashing whole message bodies cost ~7 ms on *every* frame of a 300-message
/// session (measured 2026-12-21) — the cache-hit path was 42% of a 60 fps
/// frame budget spent proving nothing had changed. Transcript content only
/// ever changes wholesale (a tool result replacing `running…`, a diff landing)
/// or by appending (stream deltas), so length + head + tail catches every real
/// mutation at O(1) per message. The documented gap: a same-length edit that
/// differs *only* in the middle would keep the cached frame — no code path
/// produces one (streams append, results replace), and a stale-frame cost is
/// one redraw, not corruption.
fn hash_content(content: &str, h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    /// Bytes sampled from each end; a streaming append always moves `len`.
    const WINDOW: usize = 32;
    content.len().hash(h);
    if content.len() <= 2 * WINDOW {
        content.hash(h);
        return;
    }
    let bytes = content.as_bytes();
    bytes[..WINDOW].hash(h);
    bytes[bytes.len() - WINDOW..].hash(h);
}

fn transcript_fingerprint(messages: &[UiMessage], width: usize, expanded: &HashSet<usize>) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    width.hash(&mut h);
    // Order-independent: HashSet iteration order isn't a rendered input.
    let exp: u64 = expanded
        .iter()
        .fold(0u64, |acc, i| acc ^ (*i as u64).wrapping_mul(0x9e37_79b9));
    exp.hash(&mut h);
    for m in messages {
        std::mem::discriminant(&m.role).hash(&mut h);
        hash_content(&m.content, &mut h);
        m.pending.hash(&mut h);
        m.elapsed_ms.hash(&mut h);
        if let Some(tc) = &m.tool_call {
            tc.name.hash(&mut h);
            tc.arguments.hash(&mut h);
        }
        if let Some(fd) = &m.file_diff {
            fd.path.hash(&mut h);
            hash_content(&fd.unified, &mut h);
            fd.lines_added.hash(&mut h);
            fd.lines_removed.hash(&mut h);
            fd.is_new_file.hash(&mut h);
        }
    }
    h.finish()
}

fn transcript_lines(
    messages: &[UiMessage],
    width: usize,
    app: &App,
) -> (Vec<Line<'static>>, Vec<(usize, usize, usize)>) {
    let mut lines = Vec::new();
    let mut tool_spans = Vec::new();
    // Empty state: a brand-new session gets one line of orientation — the
    // primary action, where help lives, and the interrupt affordance.
    if messages.is_empty() {
        let orientation = if width < 40 {
            "type a task · Enter send · /help"
        } else {
            "type a task and press Enter — /help lists commands · Esc interrupts a busy run"
        };
        lines.extend(crate::tui::highlight::wrap::wrap_plain_lines(
            orientation,
            width,
            theme::body_muted(),
        ));
        return (lines, tool_spans);
    }
    for (idx, m) in messages.iter().enumerate() {
        if m.is_tool_block() {
            let tc = m.tool_call.as_ref().expect("tool_call when is_tool_block");
            let start = lines.len();
            render_tool_block(&mut lines, idx, m, tc, width, app);
            tool_spans.push((start, lines.len(), idx));
            continue;
        }
        if m.role == UiRole::Tool && m.content.starts_with("→") {
            lines.push(Line::from(Span::styled(
                m.content.clone(),
                Style::default().fg(theme::active().tool),
            )));
            lines.push(Line::from(""));
            continue;
        }
        if m.role == UiRole::System {
            lines.extend(render_system_body(&m.content, width));
            lines.push(Line::from(""));
            continue;
        }
        let (label, label_style) = theme::role_tag(m.role);
        let body_style = match m.role {
            UiRole::Tool => theme::body_muted(),
            UiRole::Thinking => theme::body_muted().add_modifier(Modifier::ITALIC),
            UiRole::Error => theme::error(),
            _ => theme::body(),
        };
        lines.push(Line::from(vec![Span::styled(format!("[{label}]"), label_style)]));
        lines.extend(render_message_body(&m.content, width, body_style));
        lines.push(Line::from(""));
    }
    (lines, tool_spans)
}

fn pick_visible_tool(
    spans: &[(usize, usize, usize)],
    total_lines: usize,
    viewport: usize,
    scroll: usize,
) -> Option<usize> {
    if spans.is_empty() {
        return None;
    }
    let start = total_lines.saturating_sub(viewport + scroll);
    let end = (start + viewport).min(total_lines);
    spans
        .iter()
        .filter(|(a, b, _)| *a < end && *b > start)
        .max_by_key(|(a, _, _)| a)
        .map(|(_, _, idx)| *idx)
}

fn render_tool_block(
    lines: &mut Vec<Line<'static>>,
    idx: usize,
    m: &UiMessage,
    tc: &crate::chat::ToolCallUi,
    width: usize,
    app: &App,
) {
    let expanded = app.expanded_tools.contains(&idx);
    let marker = if m.pending {
        "◌"
    } else if expanded {
        "▼"
    } else {
        "▸"
    };
    let mut header = vec![Span::styled(
        format!("{marker} {} ", tc.name),
        theme::tool_header(expanded),
    )];
    // One-line call summary stays in the header expanded or collapsed. It must
    // *identify* the call, not restate the JSON below it — see
    // `tool_call_summary`.
    let summary = if let Some(fd) = &m.file_diff {
        format!(
            "{} +{} −{}",
            crate::tools::shell::strip_ansi(&fd.path),
            fd.lines_added,
            fd.lines_removed
        )
    } else {
        tool_call_summary(&tc.name, &tc.arguments)
            .unwrap_or_else(|| truncate_inline(&tc.arguments, 72))
    };
    header.push(Span::styled(
        summary,
        Style::default().fg(theme::active().tool_args),
    ));
    if let Some(ms) = m.elapsed_ms {
        header.push(Span::styled(
            format!(" · {}", crate::chat::fmt_elapsed(ms)),
            Style::default().fg(theme::active().tool_args),
        ));
    }
    let action = if m.pending {
        "  running…"
    } else if width < 48 {
        if expanded { "  [−]" } else { "  [+]" }
    } else if expanded {
        "  (click or o collapse)"
    } else {
        "  (click or o expand)"
    };
    header.push(Span::styled(action, theme::hint()));
    lines.extend(crate::tui::highlight::wrap::wrap_styled_lines(vec![Line::from(header)], width));
    if expanded {
        lines.push(Line::from(Span::styled(
            "arguments:",
            theme::body_muted().add_modifier(Modifier::ITALIC),
        )));
        lines.extend(render_pre_body(
            &format_args_detail(&tc.arguments),
            width,
            theme::body(),
        ));
    }
    if let Some(fd) = &m.file_diff {
        // Path and +/− counts are already in the header summary — repeating
        // them here (`diff: src/x.rs (+3 −1)`) was the same facts twice in two
        // punctuation styles (audit 2026-12-21).
        let label = if fd.is_new_file {
            "diff: (new file)"
        } else {
            "diff:"
        };
        lines.push(Line::from(Span::styled(
            label,
            theme::body_muted().add_modifier(Modifier::ITALIC),
        )));
        let diff_text = if expanded {
            fd.unified.as_str()
        } else {
            &collapse_diff_preview(&fd.unified)
        };
        lines.extend(render_unified_diff(diff_text, width));
        if expanded {
            lines.push(Line::from(Span::styled(
                "summary:",
                theme::body_muted().add_modifier(Modifier::ITALIC),
            )));
            lines.extend(render_pre_body(&m.content, width, result_style(&m.content)));
        }
    } else {
        let body = if expanded {
            m.content.clone()
        } else {
            collapse_result(&m.content)
        };
        // No dangling label: an empty result (tool produced no output) used to
        // render a bare `result:` with nothing under it.
        if !body.trim().is_empty() {
            lines.push(Line::from(Span::styled(
                "result:",
                result_style(&body).add_modifier(Modifier::ITALIC),
            )));
            lines.extend(render_result_body(tc, &body, width));
        }
    }
    lines.push(Line::from(""));
}

/// `read_file` results are source text — syntax-highlight them with the path
/// extension. Everything else stays literal pre: tool output is data, never
/// markdown (a shell result's `#`/`|`/backticks would mangle under parsing).
/// `error:` bodies keep the flat error style.
fn render_result_body(tc: &crate::chat::ToolCallUi, body: &str, width: usize) -> Vec<Line<'static>> {
    let style = result_style(body);
    if body.trim_start().starts_with("error") {
        return render_pre_body(body, width, style);
    }
    if is_shell_stream_body(body) {
        return render_shell_streams(body, width);
    }
    match file_result_lang(tc) {
        Some(lang) => render_file_result_body(body, &lang, width),
        None => render_pre_body(body, width, style),
    }
}

/// Language hint from a file-tool call's `path` argument. The extension goes
/// straight to syntect (token → extension → plain-text fallback inside
/// `highlight_code`), so uncommon extensions still resolve.
fn file_result_lang(tc: &crate::chat::ToolCallUi) -> Option<String> {
    if tc.name != "read_file" {
        return None;
    }
    let args: serde_json::Value = serde_json::from_str(&tc.arguments).ok()?;
    let path = args.get("path")?.as_str()?;
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_string)
}

/// Tool bodies that begin `error:` render in the error color; successes in
/// normal body color (more legible than muting everything).
fn result_style(body: &str) -> Style {
    if body.trim_start().starts_with("error") {
        theme::error()
    } else {
        theme::body()
    }
}

fn collapse_result(text: &str) -> String {
    let t = text.trim();
    // ASCII fast path: cells == bytes, so no char counting or per-char collect
    // — this ran for every visible tool body on every render (2026-12-21).
    if t.is_ascii() {
        if t.len() <= COLLAPSED_RESULT_CHARS {
            return t.to_string();
        }
        let mut head = t[..COLLAPSED_RESULT_CHARS].to_string();
        head.push('…');
        return head;
    }
    if t.chars().count() <= COLLAPSED_RESULT_CHARS {
        return t.to_string();
    }
    let head: String = t.chars().take(COLLAPSED_RESULT_CHARS).collect();
    format!("{head}…")
}

fn truncate_inline(s: &str, max: usize) -> String {
    // Tool args are model-generated — escapes embedded mid-token survive
    // split_whitespace, so strip first.
    let s = crate::tools::shell::strip_ansi(s);
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_ascii() {
        if flat.len() <= max {
            return flat;
        }
        let mut head = flat[..max.saturating_sub(1)].to_string();
        head.push('…');
        return head;
    }
    if flat.chars().count() <= max {
        return flat;
    }
    let head: String = flat.chars().take(max.saturating_sub(1)).collect();
    format!("{head}…")
}

/// One-line, human-readable call summary for the tool header.
///
/// The header used to print `truncate_inline(&tc.arguments, 72)` — raw JSON cut
/// mid-token (`edit {"path":"src/x.rs"}`): machine text where a human wants the
/// call's identity, *and* a lossy copy of the `arguments:` block rendered one
/// row below it when expanded (audit 2026-12-21). This picks the argument that
/// identifies the call; the full JSON stays available under `arguments:`, so
/// exactness is preserved while the header stops being a prefix of it.
///
/// `None` when the args aren't the expected shape (streaming partial, unusual
/// provider nesting) — callers fall back to the raw truncation, so an unknown
/// or future tool never loses its header.
fn tool_call_summary(name: &str, raw: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    let s = |key: &str| v.get(key).and_then(|x| x.as_str()).filter(|x| !x.is_empty());
    let one = |key: &str| s(key).map(str::to_string);
    let summary = match name {
        // File tools: the target path is the identity of the call.
        "read_file" | "write_file" | "patch_file" | "multi_edit" | "list_dir" => one("path"),
        // Search tools: the pattern identifies the call; grep's scope is
        // informative enough to append, glob has none.
        "grep" => {
            let pattern = s("pattern")?;
            Some(match s("path") {
                Some(scope) => format!("{pattern} in {scope}"),
                None => pattern.to_string(),
            })
        }
        "glob_file_search" => one("pattern"),
        "run_command" => one("command"),
        // op-first tools read better as `op` + its target.
        "background_task" => match (s("op"), s("command")) {
            (Some(op), Some(cmd)) => Some(format!("{op} {cmd}")),
            (Some(op), None) => Some(op.to_string()),
            _ => None,
        },
        "lsp" => match (s("op"), s("path")) {
            (Some(op), Some(path)) => Some(format!("{op} {path}")),
            _ => None,
        },
        "web_fetch" => one("url"),
        "web_search" => one("query"),
        "ask_user" => one("question"),
        "spawn_agent" => one("prompt"),
        "calculate" => one("expression"),
        "mcp_call" => match (s("server"), s("tool")) {
            (Some(server), Some(tool)) => Some(format!("{server}/{tool}")),
            (Some(server), None) => Some(server.to_string()),
            _ => None,
        },
        _ => None,
    };
    summary.map(|text| truncate_inline(&text, 72))
}

fn format_args_detail(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        serde_json::to_string_pretty(&v).unwrap_or_else(|_| trimmed.to_string())
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::UiMessage;

    #[test]
    fn collapses_long_tool_output() {
        let long = "x".repeat(600);
        let c = collapse_result(&long);
        assert!(c.chars().count() < 600);
        assert!(c.ends_with('…'));
    }

    #[test]
    fn tool_header_summary_identifies_the_call_not_the_json() {
        // Audit 2026-12-21: the header printed truncated RAW JSON
        // (`read_file {"path":"src/x.rs"}`) — a lossy copy of the `arguments:`
        // block rendered right below it when expanded.
        let cases = [
            ("read_file", r#"{"path":"src/x.rs"}"#, "src/x.rs"),
            ("write_file", r#"{"path":"a/b.py","content":"x"}"#, "a/b.py"),
            ("patch_file", r#"{"path":"c.rs","old_string":"a"}"#, "c.rs"),
            ("list_dir", r#"{"path":"src"}"#, "src"),
            ("glob_file_search", r#"{"pattern":"**/*.rs"}"#, "**/*.rs"),
            ("grep", r#"{"pattern":"TODO"}"#, "TODO"),
            ("grep", r#"{"pattern":"TODO","path":"src"}"#, "TODO in src"),
            ("run_command", r#"{"command":"cargo test"}"#, "cargo test"),
            ("web_fetch", r#"{"url":"https://x.test"}"#, "https://x.test"),
            ("web_search", r#"{"query":"ratatui"}"#, "ratatui"),
            ("ask_user", r#"{"question":"which?"}"#, "which?"),
            ("calculate", r#"{"expression":"2+2"}"#, "2+2"),
            ("lsp", r#"{"op":"hover","path":"a.rs"}"#, "hover a.rs"),
            ("mcp_call", r#"{"server":"web2md","tool":"fetch"}"#, "web2md/fetch"),
        ];
        for (name, args, expect) in cases {
            assert_eq!(
                tool_call_summary(name, args).as_deref(),
                Some(expect),
                "{name} {args}"
            );
        }

        // Unknown tool, partial/malformed args, or a missing identifying field
        // → None, so the caller falls back to raw truncation instead of
        // rendering an empty header.
        assert_eq!(tool_call_summary("brand_new_tool", r#"{"x":1}"#), None);
        assert_eq!(tool_call_summary("read_file", r#"{"path":"src/x"#), None);
        assert_eq!(tool_call_summary("read_file", r#"{"not_path":"x"}"#), None);
        assert_eq!(tool_call_summary("read_file", r#"{"path":""}"#), None);
        // Long summaries still truncate (header is one line).
        let long = tool_call_summary("run_command", &format!(r#"{{"command":"{}"}}"#, "x".repeat(200)));
        assert!(long.unwrap().chars().count() <= 72);
    }

    #[test]
    fn expanded_diff_label_does_not_repeat_path_and_counts() {
        // The header summary carries `path +N −M`; the diff label repeated it
        // as `diff: path (+N −M)` — same facts, twice.
        let mut m = UiMessage::tool_result("patch_file", r#"{"path":"src/x.rs"}"#, "ok", None);
        m.file_diff = Some(crate::chat::FileDiffUi {
            path: "src/x.rs".into(),
            unified: "@@ -1 +1 @@\n-a\n+b".into(),
            lines_added: 1,
            lines_removed: 1,
            is_new_file: false,
        });
        let app = App::new(crate::config::AppConfig::test());
        let lines = transcript_lines(&[m], 80, &app).0;
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            flat.matches("src/x.rs").count(),
            1,
            "path repeated in the diff label:\n{flat}"
        );
        // The label carries no path and no counts — those stay in the header
        // summary (`+1 −1` also legitimately appears inside the hunk header,
        // so assert on the label shape rather than counting the string).
        assert!(flat.contains("diff:"), "diff label missing:\n{flat}");
        assert!(
            !flat.contains("diff: src/x.rs"),
            "diff label repeats the header summary:\n{flat}"
        );
        assert!(
            !flat.contains("(+1 −1)"),
            "diff label repeats the counts:\n{flat}"
        );
    }

    #[test]
    fn empty_result_renders_no_dangling_label() {
        let m = UiMessage::tool_result("run_command", r#"{"command":"true"}"#, "", None);
        let app = App::new(crate::config::AppConfig::test());
        let lines = transcript_lines(&[m], 80, &app).0;
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect::<String>();
        assert!(!flat.contains("result:"), "dangling label:\n{flat}");
    }

    #[test]
    fn pretty_prints_json_args() {
        let s = format_args_detail(r#"{"path":"a.rs"}"#);
        assert!(s.contains("path"));
    }

    #[test]
    fn truncate_inline_strips_embedded_escapes() {
        // Escapes mid-token survive split_whitespace — must be stripped.
        let out = truncate_inline("{\"cmd\":\"x\u{1b}[2Jy\"}", 72);
        assert!(!out.contains('\u{1b}'), "escape leaked: {out:?}");
        assert!(out.contains("cmd"));
    }

    #[test]
    fn empty_transcript_shows_first_run_orientation() {
        let app = App::new(crate::config::AppConfig::test());
        let (lines, _) = transcript_lines(&[], 120, &app);
        assert_eq!(lines.len(), 1, "one muted orientation line");
        assert!(lines[0]
            .spans[0]
            .content
            .contains("/help lists commands"));
        assert_eq!(
            lines[0].style.fg,
            Some(theme::active().muted),
            "orientation stays quiet once the conversation starts"
        );
    }

    #[test]
    fn tool_block_detection() {
        let m = UiMessage::tool_result("read_file", "{}", "ok", None);
        assert!(m.is_tool_block());
    }

    #[test]
    fn result_style_colors_errors() {
        assert_eq!(result_style("error: denied").fg, Some(theme::active().error));
        assert_eq!(result_style("  error: x").fg, Some(theme::active().error));
        assert_eq!(result_style("wrote 3 files").fg, Some(theme::active().text));
    }

    #[test]
    fn line_hit_maps_to_tool_message() {
        use crate::tui::app::tool_msg_index_at_line;
        let spans = vec![(10, 20, 3), (30, 45, 7)];
        assert_eq!(tool_msg_index_at_line(12, &spans), Some(3));
        assert_eq!(tool_msg_index_at_line(9, &spans), None);
        assert_eq!(tool_msg_index_at_line(30, &spans), Some(7));
    }

    #[test]
    fn fingerprint_stable_for_identical_inputs() {
        let no_exp = HashSet::new();
        let msgs = vec![UiMessage::with_role(UiRole::User, "hello")];
        assert_eq!(
            transcript_fingerprint(&msgs, 80, &no_exp),
            transcript_fingerprint(&msgs, 80, &no_exp)
        );
        // A rebuilt Vec with identical content must hit the cache.
        let msgs2 = vec![UiMessage::with_role(UiRole::User, "hello")];
        assert_eq!(
            transcript_fingerprint(&msgs, 80, &no_exp),
            transcript_fingerprint(&msgs2, 80, &no_exp)
        );
    }

    #[test]
    fn fingerprint_invalidates_on_each_rendered_input() {
        let msgs = || vec![UiMessage::with_role(UiRole::User, "hello")];
        let no_exp = || HashSet::new();
        let base = transcript_fingerprint(&msgs(), 80, &no_exp());
        assert_ne!(base, transcript_fingerprint(&msgs(), 81, &no_exp()), "width");
        let mut grown = msgs();
        grown.push(UiMessage::with_role(UiRole::Assistant, "reply"));
        assert_ne!(base, transcript_fingerprint(&grown, 80, &no_exp()), "append");
        let mut edited = msgs();
        edited[0].content = "hello2".into();
        assert_ne!(base, transcript_fingerprint(&edited, 80, &no_exp()), "edit");
        assert_ne!(
            base,
            transcript_fingerprint(&msgs(), 80, &HashSet::from([3])),
            "expand"
        );
        let mut timed = msgs();
        timed[0].elapsed_ms = Some(42);
        assert_ne!(base, transcript_fingerprint(&timed, 80, &no_exp()), "elapsed");
    }

    #[test]
    fn file_result_lang_reads_path_extension() {
        let tc = crate::chat::ToolCallUi {
            name: "read_file".into(),
            arguments: r#"{"path":"src/main.ts"}"#.into(),
        };
        assert_eq!(file_result_lang(&tc).as_deref(), Some("ts"));
    }

    #[test]
    fn file_result_lang_ignores_non_file_tools() {
        for (name, args) in [
            ("run_command", r#"{"command":"cat a.rs"}"#),
            ("write_file", r#"{"path":"a.rs","content":"x"}"#),
            ("read_file", r#"{"path":"LICENSE"}"#),
            ("read_file", "not json"),
        ] {
            let tc = crate::chat::ToolCallUi {
                name: name.into(),
                arguments: args.into(),
            };
            assert!(file_result_lang(&tc).is_none(), "{name} {args}");
        }
    }

    #[test]
    #[cfg(feature = "syntect")]
    fn result_body_highlights_read_file_source() {
        let tc = crate::chat::ToolCallUi {
            name: "read_file".into(),
            arguments: r#"{"path":"a.rs"}"#.into(),
        };
        let lines = render_result_body(&tc, "fn main() {\n    let x = 1;\n}", 80);
        let joined: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(joined.contains("    let x"), "indent lost: {joined:?}");
        assert!(
            lines[0].spans.iter().any(|s| s.style.fg.is_some()),
            "expected syntax colors on code result"
        );
    }

    #[test]
    fn result_body_keeps_errors_and_shell_literal() {
        let err = crate::chat::ToolCallUi {
            name: "read_file".into(),
            arguments: r#"{"path":"a.rs"}"#.into(),
        };
        let lines = render_result_body(&err, "error: not found", 80);
        assert_eq!(lines[0].style.fg, Some(theme::active().error));

        let shell = crate::chat::ToolCallUi {
            name: "run_command".into(),
            arguments: r#"{"command":"ls"}"#.into(),
        };
        let lines = render_result_body(&shell, "# not a heading | literal", 80);
        assert_eq!(lines.len(), 1, "shell output must not reflow as markdown");
    }

    #[test]
    fn result_body_visualizes_shell_streams() {
        let tc = crate::chat::ToolCallUi {
            name: "run_command".into(),
            arguments: r#"{"command":"cargo test"}"#.into(),
        };
        let body = "exit=1\n--- stdout ---\ncompiled\n--- stderr ---\nwarning: x\n";
        let lines = render_result_body(&tc, body, 80);
        let exit_line = &lines[0];
        assert_eq!(exit_line.spans[0].content, "✗ ", "shape glyph pairs with color");
        assert_eq!(exit_line.spans[1].content, "exit=1");
        assert_eq!(
            exit_line.spans[1].style.fg,
            Some(theme::active().error),
            "non-zero exit is error-colored"
        );
        let stderr_hit = lines
            .iter()
            .any(|l| l.spans[0].content == "warning: x"
                && l.spans[0].style.fg == Some(theme::active().error));
        assert!(stderr_hit, "stderr lines render in the error color");
        // Literal text preserved — the model's view and the transcript copy match.
        let joined: Vec<&str> = lines.iter().map(|l| l.spans[0].content.as_ref()).collect();
        assert!(joined.contains(&"--- stdout ---"));
    }
}