use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::agent::Agent;
use crate::chat::{UiMessage, UiRole};
use crate::tui::app::{App, MsgRender, TranscriptCache};
use crate::tui::highlight::{
    collapse_diff_preview, is_shell_stream_body, render_file_result_body, render_message_body,
    render_pre_body, render_shell_streams, render_system_body, render_unified_diff,
};
use crate::tui::theme;

const COLLAPSED_RESULT_CHARS: usize = 480;

/// Thinking rows collapse harder than tool results: reasoning is prose a
/// user skims at most, and the full text stays one toggle away.
const THINKING_COLLAPSED_CHARS: usize = 240;
/// Live tail window in BYTES (char-snapped) so the per-frame cost is constant
/// regardless of how long the reasoning grows.
const THINKING_TAIL_BYTES: usize = 320;

pub fn draw_transcript(frame: &mut Frame, area: Rect, agent: &Agent, app: &mut App) {
    let width = area.width.saturating_sub(2).max(1) as usize;
    app.transcript_viewport = area.height.saturating_sub(2).max(1);
    let viewport = usize::from(app.transcript_viewport);

    // Rebuild only when rendered inputs change — markdown/syntect parsing of
    // the whole history on every 16ms busy frame is the expensive part. The
    // history is borrowed under the history lock for this pass only (a deep
    // clone per frame was the last O(history) cost in the streaming loop);
    // the window copy after scroll math needs no messages.
    let (total, expandable_spans, cached) = agent.with_ui_messages(|messages: &[UiMessage]| {
        if messages.is_empty() {
            // Fresh session: one orientation line, nothing to cache.
            return (1, Vec::new(), false);
        }
        let key = transcript_fingerprint(messages, width, app);
        // On an outer-key hit the rendered form stays cached and only the
        // VISIBLE window is copied out. On a miss the per-message scratch
        // re-renders only messages whose fingerprint changed — during
        // streaming that is exactly the one growing assistant message
        // (35 ms whole-history rebuild -> ~90 µs frame, measured
        // 2026-12-21), and every per-frame step is O(#messages) or
        // O(visible), never O(history).
        let rebuild = !matches!(&app.transcript_cache, Some(c) if c.key == key);
        if rebuild {
            let mut scratch = app
                .transcript_cache
                .take()
                .map_or(Vec::new(), |c| c.per_msg);
            let (starts, spans) = assemble_transcript(messages, width, app, &mut scratch);
            let total = starts.last().copied().unwrap_or(0);
            app.transcript_cache = Some(TranscriptCache {
                key,
                per_msg: scratch,
                starts,
                total,
                expandable_spans: spans,
            });
        }
        let cache = app
            .transcript_cache
            .as_ref()
            .expect("rebuild populated the cache");
        (cache.total, cache.expandable_spans.clone(), true)
    });
    app.focus_expandable_idx =
        pick_visible_expandable(&expandable_spans, total, viewport, usize::from(app.scroll));
    // No busy row here on purpose: live progress renders once, in the status
    // bar (always visible; this row scrolls away and duplicated the same
    // spinner/phase/elapsed/chars string a third time — audit 2026-12-21).

    let max_scroll = total.saturating_sub(viewport).min(u16::MAX as usize) as u16;
    app.clamp_scroll(max_scroll);

    let scroll = usize::from(app.scroll);
    let start = total.saturating_sub(viewport + scroll);
    let end = (start + viewport).min(total);
    let visible = if cached {
        let cache = app.transcript_cache.as_ref().expect("cached transcript");
        copy_visible(cache, start, end)
    } else {
        orientation_lines(width)
    };

    app.transcript_rect = area;
    app.transcript_visible_start = start;
    app.expand_hit_spans = expandable_spans;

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

/// Content fingerprint helpers.
///
/// `hash_content`: length + a head/tail window instead of every byte.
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

fn transcript_fingerprint(messages: &[UiMessage], width: usize, app: &App) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    width.hash(&mut h);
    // Theme changes restyle every message — the per-message fingerprints
    // below carry it too, this keeps the outer key honest.
    app.theme.as_str().hash(&mut h);
    // Busy flips re-render the live thinking row (tail view ↔ collapsed)
    // even when no content changed — at most two flips per turn.
    app.busy_since.is_some().hash(&mut h);
    // Order-independent: HashSet iteration order isn't a rendered input.
    let exp: u64 = app
        .expanded_rows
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

/// Fingerprint of everything one message's render reads: position, expansion,
/// theme, role, body text, live-streaming state, and every tool/diff field. A
/// mismatch re-renders that message alone; a hit reuses the cached lines
/// verbatim.
fn msg_fingerprint(m: &UiMessage, idx: usize, width: usize, live: bool, app: &App) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    idx.hash(&mut h);
    width.hash(&mut h);
    app.theme.as_str().hash(&mut h);
    app.expanded_rows.contains(&idx).hash(&mut h);
    live.hash(&mut h);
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
    h.finish()
}

/// Flat layout of the transcript without materializing it: `starts[i]` is the
/// flat row of message `i`'s first line (`starts[len]` is `total`), and
/// `expandable_spans` carries the flat ranges of every expandable row (tool
/// blocks and thinking rows). Cached lines are
/// reused per message; only fingerprints that changed re-render.
fn assemble_transcript(
    messages: &[UiMessage],
    width: usize,
    app: &App,
    scratch: &mut Vec<MsgRender>,
) -> (Vec<usize>, Vec<(usize, usize, usize)>) {
    let mut starts = Vec::with_capacity(messages.len() + 1);
    let mut expandable_spans = Vec::new();
    starts.push(0);
    // Structural changes (undo, clear, restore) shift or shrink positions —
    // a length mismatch invalidates every slot, same as a fingerprint miss.
    if scratch.len() != messages.len() {
        scratch.clear();
    }
    for (idx, m) in messages.iter().enumerate() {
        // The live thinking row is the last message while the turn runs —
        // it renders a moving tail instead of the collapsed head.
        let live =
            m.role == UiRole::Thinking && idx + 1 == messages.len() && app.busy_since.is_some();
        let fp = msg_fingerprint(m, idx, width, live, app);
        let hit = scratch
            .get(idx)
            .is_some_and(|c| c.fp == fp && !c.lines.is_empty());
        let rendered_len = if hit {
            scratch[idx].lines.len()
        } else {
            let mut rendered = Vec::new();
            render_msg_lines(m, idx, width, live, app, &mut rendered);
            if idx < scratch.len() {
                scratch[idx] = MsgRender {
                    fp,
                    lines: rendered,
                };
            } else {
                scratch.push(MsgRender {
                    fp,
                    lines: rendered,
                });
            }
            scratch[idx].lines.len()
        };
        // Tool blocks carry their own trailing spacing; everything else gets
        // one blank separator line (uncached — layout stays identical).
        let row_start = *starts.last().unwrap();
        let row_end = row_start + rendered_len;
        if m.is_tool_block() || m.role == UiRole::Thinking {
            expandable_spans.push((row_start, row_end, idx));
        }
        starts.push(row_end + usize::from(!m.is_tool_block()));
    }
    (starts, expandable_spans)
}

/// The visible window copied out of the per-message cache — O(visible),
/// not O(history): only rows inside `[start, end)` clone a `Line`, and only
/// messages overlapping the window are visited (the rest costs one usize
/// compare).
fn copy_visible(c: &TranscriptCache, start: usize, end: usize) -> Vec<Line<'static>> {
    let mut out = Vec::with_capacity(end - start);
    for (i, &s) in c.starts.iter().enumerate().take(c.per_msg.len()) {
        let next = c.starts[i + 1];
        if next <= start {
            continue;
        }
        if s >= end {
            break;
        }
        let body_end = s + c.per_msg[i].lines.len();
        let a = start.max(s);
        let b = end.min(next);
        for row in a..b {
            out.push(if row < body_end {
                c.per_msg[i].lines[row - s].clone()
            } else {
                Line::from("") // trailing separator
            });
        }
    }
    out
}

/// Empty-state orientation line — the primary action, where help lives, and
/// the interrupt affordance.
fn orientation_lines(width: usize) -> Vec<Line<'static>> {
    let orientation = if width < 40 {
        "type a task · Enter send · /help"
    } else {
        "type a task and press Enter — /help lists commands · Esc interrupts a busy run"
    };
    crate::tui::highlight::wrap::wrap_plain_lines(orientation, width, theme::body_muted())
}

/// Whole-history flat render — the test/bench oracle for the cached path.
/// Same assembly + same `copy_visible` production uses, window = everything.
#[cfg(test)]
fn render_flat(messages: &[UiMessage], width: usize, app: &App) -> Vec<Line<'static>> {
    if messages.is_empty() {
        return orientation_lines(width);
    }
    let mut scratch = Vec::new();
    let (starts, spans) = assemble_transcript(messages, width, app, &mut scratch);
    let total = starts.last().copied().unwrap_or(0);
    let cache = TranscriptCache {
        key: 0,
        per_msg: scratch,
        starts,
        total,
        expandable_spans: spans,
    };
    copy_visible(&cache, 0, total)
}

/// One message's rendered lines (the trailing blank separator is pushed by
/// the caller and is not cached).
fn render_msg_lines(
    m: &UiMessage,
    idx: usize,
    width: usize,
    live: bool,
    app: &App,
    out: &mut Vec<Line<'static>>,
) {
    if m.is_tool_block() {
        let tc = m.tool_call.as_ref().expect("tool_call when is_tool_block");
        render_tool_block(out, idx, m, tc, width, app);
        return;
    }
    if m.role == UiRole::Thinking {
        render_thinking_row(out, idx, m, width, live, app);
        return;
    }
    if m.role == UiRole::Tool && m.content.starts_with("→") {
        out.push(Line::from(Span::styled(
            m.content.clone(),
            Style::default().fg(theme::active().tool),
        )));
        return;
    }
    if m.role == UiRole::System {
        out.extend(render_system_body(&m.content, width));
        return;
    }
    let (label, label_style) = theme::role_tag(m.role);
    let body_style = match m.role {
        UiRole::Tool => theme::body_muted(),
        UiRole::Error => theme::error(),
        _ => theme::body(),
    };
    out.push(Line::from(vec![Span::styled(
        format!("[{label}]"),
        label_style,
    )]));
    out.extend(render_message_body(&m.content, width, body_style));
}

/// `[think]` rows render compact — reasoning text is the most verbose thing
/// a reasoning model emits, and an uncapped italic block floods the
/// transcript while it streams:
///
/// - **live** (busy, last row, not expanded): the newest ~`THINKING_TAIL_BYTES`
///   bytes only, under an exact `⋯ +N chars` marker — the tail rolls with the
///   stream, the per-frame render stays O(capped), and the marker carries the
///   volume fact the status bar can't (its counter tracks the assistant
///   message, which is still empty during a reasoning phase).
/// - **collapsed** (default once the stream moves on): a head excerpt plus a
///   `⋯ +N chars — click or Ctrl+O to expand` hint.
/// - **expanded** (click / Ctrl+O — the same hit-span mechanism as tool
///   blocks): the full text.
///
/// Only the RENDER is bounded: the full text always lives in `ui_history`
/// (session save, `/export`, ACP thought chunks are unaffected).
fn render_thinking_row(
    out: &mut Vec<Line<'static>>,
    idx: usize,
    m: &UiMessage,
    width: usize,
    live: bool,
    app: &App,
) {
    let (label, label_style) = theme::role_tag(UiRole::Thinking);
    let body_style = theme::body_muted().add_modifier(Modifier::ITALIC);
    out.push(Line::from(vec![Span::styled(
        format!("[{label}]"),
        label_style,
    )]));
    if app.expanded_rows.contains(&idx) {
        out.extend(render_message_body(&m.content, width, body_style));
        return;
    }
    if live {
        let tail = tail_slice(&m.content, THINKING_TAIL_BYTES);
        let hidden = m.content.chars().count() - tail.chars().count();
        if hidden > 0 {
            out.push(Line::from(Span::styled(
                format!("⋯ +{hidden} chars"),
                theme::body_muted(),
            )));
        }
        out.extend(render_message_body(tail, width, body_style));
        return;
    }
    let chars = m.content.chars().count();
    if chars <= THINKING_COLLAPSED_CHARS {
        out.extend(render_message_body(&m.content, width, body_style));
        return;
    }
    let head: String = m.content.chars().take(THINKING_COLLAPSED_CHARS).collect();
    out.extend(render_message_body(&head, width, body_style));
    out.push(Line::from(Span::styled(
        format!(
            "⋯ +{} chars — click or Ctrl+O to expand",
            chars - THINKING_COLLAPSED_CHARS
        ),
        theme::body_muted(),
    )));
}

/// Last `cap_bytes` of `s`, snapped forward to a char boundary — O(cap),
/// never O(content) (a live tail must not get slower as reasoning grows).
fn tail_slice(s: &str, cap_bytes: usize) -> &str {
    if s.len() <= cap_bytes {
        return s;
    }
    let mut start = s.len() - cap_bytes;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

fn pick_visible_expandable(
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
    let expanded = app.expanded_rows.contains(&idx);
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
    lines.extend(crate::tui::highlight::wrap::wrap_styled_lines(
        vec![Line::from(header)],
        width,
    ));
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
fn render_result_body(
    tc: &crate::chat::ToolCallUi,
    body: &str,
    width: usize,
) -> Vec<Line<'static>> {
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
    let s = |key: &str| {
        v.get(key)
            .and_then(|x| x.as_str())
            .filter(|x| !x.is_empty())
    };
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
            (
                "mcp_call",
                r#"{"server":"web2md","tool":"fetch"}"#,
                "web2md/fetch",
            ),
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
        let long = tool_call_summary(
            "run_command",
            &format!(r#"{{"command":"{}"}}"#, "x".repeat(200)),
        );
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
        let lines = render_flat(&[m], 80, &app);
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
        let lines = render_flat(&[m], 80, &app);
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
        let lines = render_flat(&[], 120, &app);
        assert_eq!(lines.len(), 1, "one muted orientation line");
        assert!(lines[0].spans[0].content.contains("/help lists commands"));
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
        assert_eq!(
            result_style("error: denied").fg,
            Some(theme::active().error)
        );
        assert_eq!(result_style("  error: x").fg, Some(theme::active().error));
        assert_eq!(result_style("wrote 3 files").fg, Some(theme::active().text));
    }

    #[test]
    fn line_hit_maps_to_tool_message() {
        use crate::tui::app::expandable_msg_at_line;
        let spans = vec![(10, 20, 3), (30, 45, 7)];
        assert_eq!(expandable_msg_at_line(12, &spans), Some(3));
        assert_eq!(expandable_msg_at_line(9, &spans), None);
        assert_eq!(expandable_msg_at_line(30, &spans), Some(7));
    }

    #[test]
    fn visible_window_copy_matches_full_render_rows() {
        // The starts/separator encoding is the riskiest part of the
        // O(visible) window copy — pin every window boundary against the
        // whole-history flat render (same assembly, same copy fn).
        let app = App::new(crate::config::AppConfig::test());
        let msgs = vec![
            UiMessage::with_role(UiRole::User, "run the checks"),
            UiMessage::tool_result("run_command", r#"{"command":"cargo test"}"#, "ok", None),
            UiMessage::with_role(UiRole::Thinking, "weigh the options".repeat(40)),
            UiMessage::with_role(UiRole::Assistant, "All green.\n\nDone."),
            UiMessage::with_role(UiRole::System, "note"),
            UiMessage::with_role(UiRole::Error, "boom"),
        ];
        let flat = render_flat(&msgs, 80, &app);
        let mut scratch = Vec::new();
        let (starts, spans) = assemble_transcript(&msgs, 80, &app, &mut scratch);
        let total = starts.last().copied().unwrap_or(0);
        assert_eq!(flat.len(), total, "starts encoding must match flat layout");
        assert_eq!(spans.len(), 2, "tool block + thinking row");
        let cache = TranscriptCache {
            key: 0,
            per_msg: scratch,
            starts,
            total,
            expandable_spans: spans,
        };
        for start in 0..total {
            for end in start + 1..=total {
                let win = copy_visible(&cache, start, end);
                assert_eq!(win, flat[start..end], "window {start}..{end}");
            }
        }
    }

    #[test]
    fn long_thinking_collapses_to_head_with_expand_hint() {
        let app = App::new(crate::config::AppConfig::test());
        let long = format!("{}THE-END", "word ".repeat(80)); // 405 chars
        let lines = render_flat(&[UiMessage::with_role(UiRole::Thinking, long)], 80, &app);
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(flat.contains("word word"), "head excerpt: {flat}");
        assert!(!flat.contains("THE-END"), "tail must be hidden: {flat}");
        assert!(flat.contains("⋯ +"), "hidden-char marker: {flat}");
        assert!(flat.contains("Ctrl+O to expand"), "expand hint: {flat}");
    }

    #[test]
    fn short_thinking_renders_in_full_without_hint() {
        let app = App::new(crate::config::AppConfig::test());
        let lines = render_flat(
            &[UiMessage::with_role(UiRole::Thinking, "short thought")],
            80,
            &app,
        );
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(flat.contains("short thought"));
        assert!(!flat.contains("⋯"), "no marker for short reasoning: {flat}");
    }

    #[test]
    fn live_thinking_shows_tail_and_marker_then_collapses_when_not_last() {
        let long = format!("{}THE-END", "word ".repeat(80));
        let mut app = App::new(crate::config::AppConfig::test());
        app.busy_since = Some(std::time::Instant::now());

        // Live: busy + thinking is the last row → tail view.
        let lines = render_flat(
            &[UiMessage::with_role(UiRole::Thinking, long.clone())],
            80,
            &app,
        );
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(flat.contains("THE-END"), "newest text visible: {flat}");
        assert!(flat.contains("⋯ +"), "hidden-volume marker: {flat}");
        assert!(
            !flat.contains("Ctrl+O to expand"),
            "no hint while live: {flat}"
        );

        // Stream moved on (assistant row appended): collapsed head again.
        let msgs = vec![
            UiMessage::with_role(UiRole::Thinking, long.clone()),
            UiMessage::with_role(UiRole::Assistant, "answer"),
        ];
        let lines = render_flat(&msgs, 80, &app);
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(!flat.contains("THE-END"), "collapsed once not last: {flat}");

        // Turn over (idle): collapsed even as the last row.
        let app_idle = App::new(crate::config::AppConfig::test());
        let lines = render_flat(
            &[UiMessage::with_role(UiRole::Thinking, long)],
            80,
            &app_idle,
        );
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(!flat.contains("THE-END"), "collapsed once idle: {flat}");
    }

    #[test]
    fn expanded_thinking_renders_full_text() {
        let mut app = App::new(crate::config::AppConfig::test());
        app.expanded_rows.insert(0);
        let long = format!("{}THE-END", "word ".repeat(80));
        let lines = render_flat(&[UiMessage::with_role(UiRole::Thinking, long)], 80, &app);
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(flat.contains("word word"));
        assert!(flat.contains("THE-END"), "full text when expanded: {flat}");
        assert!(!flat.contains("⋯"), "no markers when expanded: {flat}");
    }

    #[test]
    fn thinking_rows_join_the_expand_hit_spans() {
        let app = App::new(crate::config::AppConfig::test());
        let msgs = vec![
            UiMessage::with_role(UiRole::User, "go"),
            UiMessage::with_role(UiRole::Thinking, "ponder".repeat(80)),
            UiMessage::tool_result("read_file", "{}", "ok", None),
        ];
        let mut scratch = Vec::new();
        let (_, spans) = assemble_transcript(&msgs, 80, &app, &mut scratch);
        let thinking = spans.iter().any(|&(_, _, i)| i == 1);
        let tool = spans.iter().any(|&(_, _, i)| i == 2);
        assert!(
            thinking && tool,
            "both expandable kinds in spans: {spans:?}"
        );
    }

    #[test]
    fn busy_flip_invalidates_the_outer_fingerprint() {
        // Tail view ↔ collapsed must re-render even with identical content.
        let msgs = || vec![UiMessage::with_role(UiRole::Thinking, "deep thought")];
        let app = App::new(crate::config::AppConfig::test());
        let mut busy = App::new(crate::config::AppConfig::test());
        busy.busy_since = Some(std::time::Instant::now());
        assert_ne!(
            transcript_fingerprint(&msgs(), 80, &app),
            transcript_fingerprint(&msgs(), 80, &busy),
            "busy flip must rebuild"
        );
    }

    #[test]
    fn fingerprint_stable_for_identical_inputs() {
        let app = App::new(crate::config::AppConfig::test());
        let msgs = vec![UiMessage::with_role(UiRole::User, "hello")];
        assert_eq!(
            transcript_fingerprint(&msgs, 80, &app),
            transcript_fingerprint(&msgs, 80, &app)
        );
        // A rebuilt Vec with identical content must hit the cache.
        let msgs2 = vec![UiMessage::with_role(UiRole::User, "hello")];
        assert_eq!(
            transcript_fingerprint(&msgs, 80, &app),
            transcript_fingerprint(&msgs2, 80, &app)
        );
    }

    #[test]
    fn fingerprint_invalidates_on_each_rendered_input() {
        let msgs = || vec![UiMessage::with_role(UiRole::User, "hello")];
        let app = App::new(crate::config::AppConfig::test());
        let base = transcript_fingerprint(&msgs(), 80, &app);
        assert_ne!(base, transcript_fingerprint(&msgs(), 81, &app), "width");
        let mut grown = msgs();
        grown.push(UiMessage::with_role(UiRole::Assistant, "reply"));
        assert_ne!(base, transcript_fingerprint(&grown, 80, &app), "append");
        let mut edited = msgs();
        edited[0].content = "hello2".into();
        assert_ne!(base, transcript_fingerprint(&edited, 80, &app), "edit");
        let mut expanded = App::new(crate::config::AppConfig::test());
        expanded.expanded_rows.insert(3);
        assert_ne!(
            base,
            transcript_fingerprint(&msgs(), 80, &expanded),
            "expand"
        );
        let mut themed = App::new(crate::config::AppConfig::test());
        themed.theme = "hc".into();
        assert_ne!(base, transcript_fingerprint(&msgs(), 80, &themed), "theme");
        let mut timed = msgs();
        timed[0].elapsed_ms = Some(42);
        assert_ne!(base, transcript_fingerprint(&timed, 80, &app), "elapsed");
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
        assert_eq!(
            exit_line.spans[0].content, "✗ ",
            "shape glyph pairs with color"
        );
        assert_eq!(exit_line.spans[1].content, "exit=1");
        assert_eq!(
            exit_line.spans[1].style.fg,
            Some(theme::active().error),
            "non-zero exit is error-colored"
        );
        let stderr_hit = lines.iter().any(|l| {
            l.spans[0].content == "warning: x" && l.spans[0].style.fg == Some(theme::active().error)
        });
        assert!(stderr_hit, "stderr lines render in the error color");
        // Literal text preserved — the model's view and the transcript copy match.
        let joined: Vec<&str> = lines.iter().map(|l| l.spans[0].content.as_ref()).collect();
        assert!(joined.contains(&"--- stdout ---"));
    }
}
#[cfg(test)]
mod stream_frame_bench {
    use super::*;
    use crate::tui::highlight::render_message_body;
    use std::time::Instant;

    const W: usize = 100;

    fn synthetic() -> Vec<UiMessage> {
        let code = "```rust\nfn render(rows: &[Row], width: usize, gutter: &str) -> Vec<Line<'a>> {\n    let mut out = Vec::with_capacity(rows.len());\n    for (i, row) in rows.iter().enumerate() {\n        let cell = row.render(width, gutter);\n        out.push(Line::styled(cell, theme::body()));\n    }\n    out\n}\n```\n";
        let mut msgs = Vec::new();
        for i in 0..20 {
            msgs.push(UiMessage {
                role: UiRole::User,
                content: format!(
                    "task {i}: audit the transcript render path and report frame costs"
                ),
                tool_call: None,
                file_diff: None,
                pending: false,
                elapsed_ms: None,
            });
            msgs.push(UiMessage { role: UiRole::Assistant, content: format!("Working on task {i}. Here is the analysis:\n\n## Findings\n\nThe render pipeline wraps prose, wraps code verbatim, and syntax-highlights fenced blocks.\n\n{}\n\n{code}\nApplied per frame.", "paragraph ".repeat(8)), tool_call: None, file_diff: None, pending: false, elapsed_ms: None });
            msgs.push(UiMessage {
                role: UiRole::Tool,
                content: "read_file src/tui/ui/transcript.rs — 420 lines read — 420 lines read"
                    .repeat(3),
                tool_call: None,
                file_diff: None,
                pending: false,
                elapsed_ms: None,
            });
        }
        // The message being streamed right now.
        msgs.push(UiMessage {
            role: UiRole::Assistant,
            content: "Streaming frame: the answer so far. ".repeat(60),
            tool_call: None,
            file_diff: None,
            pending: false,
            elapsed_ms: None,
        });
        msgs
    }

    fn fingerprint(messages: &[UiMessage]) -> u64 {
        // Same shape as transcript_fingerprint (content hash per message).
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        W.hash(&mut h);
        for m in messages {
            std::mem::discriminant(&m.role).hash(&mut h);
            m.content.hash(&mut h);
        }
        h.finish()
    }

    #[test]
    #[ignore] // throwaway measurement: cargo test --release --lib stream_frame -- --ignored --nocapture
    fn frame_costs() {
        let msgs = synthetic();
        let chars: usize = msgs.iter().map(|m| m.content.len()).sum();
        println!("\nmessages={} total_chars={chars}", msgs.len());

        let t = Instant::now();
        for _ in 0..5 {
            let _ = render_flat(&msgs, W, &App::new(crate::config::AppConfig::test()));
        }
        let full = t.elapsed() / 5;
        let n = render_flat(&msgs, W, &App::new(crate::config::AppConfig::test())).len();
        println!("FULL render_flat:       {:>10.1?}  ({n} lines)", full);

        // per-message cache: render only the LAST message.
        let last = msgs.last().unwrap();
        let t = Instant::now();
        for _ in 0..50 {
            let _ = render_message_body(&last.content, W, theme::body());
        }
        println!("CACHED rebuild (last):  {:>10.1?}", t.elapsed() / 50);

        let t = Instant::now();
        for _ in 0..50 {
            std::hint::black_box(fingerprint(&msgs));
        }
        println!("fingerprint hash:       {:>10.1?}", t.elapsed() / 50);

        // Streaming frame: assemble (fp hits + last-message render) + the
        // real visible-window copy. The warm pass measures the all-hit walk
        // (no misses to render); a live streaming frame adds exactly one
        // miss — the growing last message, costed by CACHED rebuild above.
        let app = App::new(crate::config::AppConfig::test());
        let mut scratch = Vec::new();
        assemble_transcript(&msgs, W, &app, &mut scratch); // warm the scratch
        let t = Instant::now();
        for _ in 0..50 {
            let (starts, spans) = assemble_transcript(&msgs, W, &app, &mut scratch);
            std::hint::black_box((starts.last(), spans.len()));
        }
        let warm_assemble = t.elapsed() / 50;
        let (starts, spans) = assemble_transcript(&msgs, W, &app, &mut scratch);
        let total = starts.last().copied().unwrap_or(0);
        let cache = TranscriptCache {
            key: 0,
            per_msg: scratch,
            starts,
            total,
            expandable_spans: spans,
        };
        let t = Instant::now();
        for _ in 0..50 {
            let visible = copy_visible(&cache, total.saturating_sub(30), total);
            std::hint::black_box(visible.len());
        }
        let copy = t.elapsed() / 50;
        println!("STREAMING frame (copy): {:>10.1?}  (30 visible rows)", copy);
        println!(
            "warm-scratch assemble:  {:>10.1?}  ({} msgs, all fp hits)",
            warm_assemble,
            msgs.len()
        );
        println!("=> streaming frame ≈ fp + warm assemble + one miss render + copy");
    }
}
