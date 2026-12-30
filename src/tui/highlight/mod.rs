mod diff;
mod markdown;
mod sys;

pub use diff::{collapse_diff_preview, render_unified_diff};
mod mermaid;
mod syntect;
pub(crate) mod wrap;

use crate::tui::theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

/// Render message body as ratatui lines (Markdown + highlighted fenced code).
pub use sys::render_system_body;

pub fn render_message_body(content: &str, width: usize, base: Style) -> Vec<Line<'static>> {
    // Model text is untrusted — strip terminal escapes (OSC 52/title etc.)
    // before markdown parsing, same defense as tool-output paths.
    let content = crate::tools::shell::strip_ansi(content);
    let content = content.trim_end();
    let lines = markdown::render_markdown(content, width, base);
    let lines = if lines.is_empty() {
        wrap::wrap_plain_lines(content, width, base)
    } else {
        lines
    };
    strip_trailing_blank_lines(lines)
}

/// Tool bodies render preformatted — command output is literal text, not
/// markdown; ANSI escapes are stripped (defense for non-shell tools).
/// Whitespace is content here (indented code, aligned tables) — verbatim wrap.
/// Fenced code inside the body is the one exception: see `highlighted_fence`.
pub fn render_pre_body(content: &str, width: usize, base: Style) -> Vec<Line<'static>> {
    let content = crate::tools::shell::strip_ansi(content);
    let src: Vec<&str> = content.trim_end().split('\n').collect();
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut i = 0;
    while i < src.len() {
        if let Some((next, block)) = highlighted_fence(&src, i, false, width) {
            out.extend(block);
            i = next;
            continue;
        }
        out.push(Line::styled(src[i].to_string(), base));
        i += 1;
    }
    let lines = wrap::wrap_code_lines(out, width);
    strip_trailing_blank_lines(lines)
}

/// A fenced-code **opener** in literal tool output: `(fence char, fence run
/// length, info string)`. Loose CommonMark: ≥3 backticks or tildes, then an
/// optional info string that must not itself contain the fence char (so a
/// prose line like ```` ```a``` ```` can't open a block).
fn fence_open(line: &str) -> Option<(char, usize, String)> {
    let t = line.trim_start();
    let ch = t.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = t.chars().take_while(|c| *c == ch).count();
    if len < 3 {
        return None;
    }
    let info = t[len..].trim();
    if info.contains(ch) {
        return None;
    }
    Some((ch, len, info.to_string()))
}

/// Closing fence: same char, run at least as long, nothing else on the line.
fn fence_close(line: &str, ch: char, len: usize) -> bool {
    let t = line.trim();
    let run = t.chars().take_while(|c| *c == ch).count();
    run >= len && t[run..].trim().is_empty()
}

/// Highlight the fenced code block opening at `lines[i]`, returning
/// `(index after the block, rendered lines)`.
///
/// Tool output is data, not markdown — so this is deliberately conservative and
/// never guesses:
/// - an **unterminated** fence is emitted literally (a stray ``` in a log or a
///   diff must not restyle, or visually swallow, everything after it);
/// - with `stop_at_section_marker`, a fence interrupted by a `--- stderr ---`
///   boundary is literal too — a block has to live inside one stream;
/// - the delimiter lines stay visible (muted) so copied output is unchanged.
fn highlighted_fence(
    lines: &[&str],
    i: usize,
    stop_at_section_marker: bool,
    width: usize,
) -> Option<(usize, Vec<Line<'static>>)> {
    let (ch, len, info) = fence_open(lines[i])?;
    let mut end = None;
    for (j, line) in lines.iter().enumerate().skip(i + 1) {
        if stop_at_section_marker && (*line == "--- stdout ---" || *line == "--- stderr ---") {
            return None;
        }
        if fence_close(line, ch, len) {
            end = Some(j);
            break;
        }
    }
    let end = end?;
    let label = theme::body_muted().add_modifier(Modifier::ITALIC);
    let body = lines[i + 1..end].join("\n");
    let mut out = vec![span_line(lines[i], label)];
    // Wrap and pad here so only the highlighted code body paints the full
    // width; the delimiter label lines above stay unpadded. The caller's
    // final `wrap_code_lines` pass is a no-op on already-wrapped code rows.
    out.extend(wrap::pad_full_width(
        wrap::wrap_code_lines(syntect::highlight_code(&body, &info), width),
        width,
        theme::code_pad(),
    ));
    out.push(span_line(lines[end], label));
    Some((end + 1, out))
}

/// `run_command` result shape detector: `exit=N` on the first line plus a
/// literal `--- stdout ---` section marker. Only the exact shell-tool head
/// triggers the stream visualization — other tools' output that happens to
/// quote the marker mid-text never starts a body with `exit=`.
pub fn is_shell_stream_body(content: &str) -> bool {
    let first = content.lines().next().unwrap_or("");
    first.starts_with("exit=")
        && first[5..].chars().all(|c| c.is_ascii_digit())
        && content.contains("\n--- stdout ---\n")
}

/// Visualize shell streams in the transcript: `exit=0` renders green on
/// success and red on failure, `--- stdout ---` stays a muted-italic section
/// label, and stderr lines take the error color — the classic two-terminal
/// distinction. Literal text is preserved (copy fidelity) and the
/// model-facing tool result is untouched; this is display-only styling.
pub fn render_shell_streams(content: &str, width: usize) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut exit_done = false;
    let mut in_stderr = false;
    let src: Vec<&str> = content.trim_end().split('\n').collect();
    let mut i = 0;
    while i < src.len() {
        let line = src[i];
        if !exit_done && line.starts_with("exit=") {
            exit_done = true;
            let code = line[5..].parse::<i32>().unwrap_or(-1);
            let (glyph, style) = if code == 0 {
                ("✓ ", theme::success())
            } else {
                ("✗ ", theme::error())
            };
            // Color paired with a shape glyph — green/red alone is invisible
            // to colorblind users.
            out.push(Line::from(vec![
                ratatui::text::Span::styled(glyph.to_string(), style),
                ratatui::text::Span::styled(line.to_string(), style),
            ]));
        } else if line == "--- stdout ---" {
            in_stderr = false;
            out.push(span_line(
                line,
                theme::body_muted().add_modifier(Modifier::ITALIC),
            ));
        } else if line == "--- stderr ---" {
            in_stderr = true;
            out.push(span_line(
                line,
                theme::error().add_modifier(Modifier::ITALIC),
            ));
        } else if line.starts_with('[') && line.ends_with(']') && line.contains("truncated") {
            out.push(span_line(line, theme::body_muted()));
        } else if in_stderr {
            // stderr is diagnostics, not prose — a fence there stays literal.
            out.push(span_line(line, theme::error()));
        } else if let Some((next, block)) = highlighted_fence(&src, i, true, width) {
            // `cat notes.md`-style output: fenced code inside stdout gets the
            // same syntax colors as a fenced block in a model message.
            out.extend(block);
            i = next;
            continue;
        } else {
            out.push(span_line(line, theme::body()));
        }
        i += 1;
    }
    let lines = wrap::wrap_code_lines(out, width);
    strip_trailing_blank_lines(lines)
}

/// One styled line on the span (not the line-level style) so wrapping keeps
/// the style per chunk and tests can inspect `spans[0].style` directly.
fn span_line(text: &str, style: Style) -> Line<'static> {
    Line::from(vec![ratatui::text::Span::styled(text.to_string(), style)])
}

/// File-reading tool results are source text — syntax-highlight with the
/// fenced-code path keyed on a language/extension token. ANSI is stripped
/// first: file bytes are untrusted input and escapes would inject terminal
/// control into the transcript.
pub fn render_file_result_body(content: &str, lang: &str, width: usize) -> Vec<Line<'static>> {
    let content = crate::tools::shell::strip_ansi(content);
    wrap::pad_full_width(
        wrap::wrap_code_lines(syntect::highlight_code(&content, lang), width),
        width,
        theme::code_pad(),
    )
}

/// Load the syntax engine on a background thread at TUI startup — the
/// default syntax dump takes tens of milliseconds; without this the first
/// code block janks the transcript draw that triggers the lazy load.
pub fn prewarm_syntax_engine() {
    #[cfg(feature = "syntect")]
    let _ = std::thread::Builder::new()
        .name("syntect-prewarm".into())
        .spawn(syntect::engine);
}

fn strip_trailing_blank_lines(mut lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    while let Some(last) = lines.last() {
        if last.spans.iter().all(|s| s.content.trim().is_empty()) {
            lines.pop();
        } else {
            break;
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::text_width::line_width;
    use ratatui::style::Modifier;

    #[test]
    fn code_block_background_is_full_width() {
        // Every code line (including blank rows inside the block and wrap
        // continuation rows) must extend to the full render width so the
        // code_bg band paints edge-to-edge instead of stopping at the last
        // glyph. Only the fence header above the block is exempt.
        let src = "```rust\nfn main() {}\n\nlet long_line = {x};\n```";
        let width = 40usize;
        let lines = render_message_body(src, width, Style::default());
        assert_eq!(lines.first().map(line_width), Some(10));
        for line in &lines[1..] {
            assert_eq!(line_width(line), width, "unpadded code row: {line:?}");
            assert!(
                line.spans
                    .last()
                    .is_some_and(|s| s.style.bg == Some(theme::active().code_bg)),
                "pad span lost code bg: {line:?}"
            );
        }
        // File-result bodies share the same full-width band.
        let file = render_file_result_body("use std::io;\n\nfn a() {}", "rust", width);
        for line in &file {
            assert_eq!(line_width(line), width, "unpadded file row: {line:?}");
        }
        // Fenced code inside tool output too — delimiters stay unpadded.
        let pre = render_pre_body("```toml\nkey = 1\n```", width, Style::default());
        assert_eq!(line_width(&pre[0]), 7, "fence delimiter must not pad");
        assert_eq!(line_width(&pre[1]), width);
        assert_eq!(line_width(&pre[2]), 3, "closing fence must not pad");
    }
    #[test]
    fn mermaid_fence_renders_diagram_header() {
        let src = "```mermaid\nflowchart LR\n  A[One] --> B[Two]\n```";
        let lines = render_message_body(src, 80, Style::default());
        let joined: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(joined.contains("mermaid"));
        assert!(joined.contains("One"));
    }

    #[test]
    fn pre_body_preserves_indent_and_tabs() {
        let lines = render_pre_body(
            "fn main() {\n\tlet a = 1;\n        let b = 2;\n}",
            80,
            Style::default(),
        );
        let joined: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(joined.contains("\tlet a"), "indent lost: {joined:?}");
        assert!(joined.contains("        let b"), "indent lost: {joined:?}");
    }

    #[test]
    fn code_fence_preserves_indentation() {
        let lines = render_message_body(
            "```python\ndef f():\n    if x:\n        return 1\n```",
            80,
            Style::default(),
        );
        let joined: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(joined.contains("    if x"), "indent lost: {joined:?}");
        assert!(joined.contains("        return"), "indent lost: {joined:?}");
    }

    #[cfg(feature = "syntect")]
    #[test]
    fn code_fence_is_syntax_highlighted_end_to_end() {
        // Contract: fenced code inside an agent message renders with
        // syntect fg colors through the full markdown path (not just the
        // inner `highlight_code` unit) — regressed areas to watch: the
        // fence-header split, `wrap_code_lines` style preservation, and
        // the `full` default feature wiring the engine in.
        let src = "```rust\nfn main() { let x = 1; }\n```";
        let lines = render_message_body(src, 80, Style::default());
        let colored = lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.style.fg.is_some() && s.content.contains("fn"))
        });
        assert!(
            colored,
            "`fn` inside a rust fence lost its syntect fg color"
        );
        // Wide glyphs / wrapping must not strip style either.
        let wrapped = render_message_body(src, 12, Style::default());
        let wrapped_colored = wrapped.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.style.fg.is_some() && s.content.contains("fn"))
        });
        assert!(
            wrapped_colored,
            "narrow-width wrap dropped the code highlight"
        );
    }

    #[test]
    fn unfenced_lang_falls_back_to_plain_theme_color() {
        let lines = render_message_body("```\nplain text\n```", 80, Style::default());
        let joined: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(joined.contains("plain text"));
    }

    #[test]
    fn long_code_line_hard_wraps_without_losing_chars() {
        let src = "        ".repeat(8) + &"x".repeat(100);
        let lines = render_pre_body(&src, 30, Style::default());
        let joined: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        // Every char survives the wrap — including the leading spaces.
        assert_eq!(joined.replace('\n', ""), src);
        assert!(lines.len() > 4);
    }

    #[test]
    fn pre_body_keeps_markdown_chars_literal_and_strips_ansi() {
        let lines = render_pre_body(
            "\u{1b}[31m# not a heading | a|b\u{1b}[0m",
            80,
            Style::default(),
        );
        let joined: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(joined.contains("# not a heading | a|b"));
        assert!(!joined.contains('\u{1b}'), "no raw escapes: {joined:?}");
    }

    #[test]
    fn message_body_strips_terminal_escapes() {
        // Model output is untrusted — OSC 52 (clipboard) / CSI must not
        // reach the terminal through the markdown path.
        let lines = render_message_body(
            "look \u{1b}]52;c;aGk=\u{7} here \u{1b}[31mred\u{1b}[0m",
            80,
            Style::default(),
        );
        let joined: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(!joined.contains('\u{1b}'), "escape leaked: {joined:?}");
        assert!(!joined.contains("aGk="), "OSC payload leaked: {joined:?}");
        assert!(joined.contains("look") && joined.contains("red"));
    }

    #[test]
    fn trailing_newline_does_not_add_blank_body_line() {
        let lines = render_message_body("Hello world.\n\n", 80, Style::default());
        assert!(
            lines
                .last()
                .is_none_or(|l| l.spans.iter().any(|s| !s.content.trim().is_empty())),
            "should not end with an empty rendered line"
        );
    }

    #[test]
    fn pre_body_highlights_fenced_code_block() {
        // Tool output is literal, so a fenced block used to render as flat
        // body text — even though the same text in a model message was
        // highlighted. Fences are now honored *inside* tool bodies too.
        let body = "compiling...\n```rust\nfn main() { let x = 1; }\n```\ndone";
        let lines = render_pre_body(body, 80, Style::default());
        #[cfg(feature = "syntect")]
        {
            let colored = lines.iter().any(|l| {
                l.spans
                    .iter()
                    .any(|s| s.content.contains("fn") && s.style.fg.is_some())
            });
            assert!(colored, "fenced block in a tool body lost its highlighting");
        }
        // Non-code lines and the delimiters stay: copy fidelity, and the
        // surrounding output must not be swallowed by the block.
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(flat.contains("compiling..."), "{flat}");
        assert!(flat.contains("done"), "{flat}");
        assert!(flat.contains("```rust"), "fence delimiter dropped: {flat}");
        assert!(flat.contains("let x = 1;"), "{flat}");
    }

    #[test]
    fn unterminated_fence_in_tool_output_stays_literal() {
        // A stray ``` in a log or diff must never restyle everything after it.
        let body = "```rust\nfn main() { let x = 1; }";
        let lines = render_pre_body(body, 80, Style::default());
        let styled = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .any(|s| s.content.contains("fn main") && s.style != Style::default());
        assert!(!styled, "unterminated fence must not be treated as code");
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(flat.contains("fn main() { let x = 1; }"), "{flat}");
    }

    #[test]
    fn tilde_fence_and_info_string_are_honored() {
        let body = "~~~python\nx = 1\n~~~";
        let lines = render_pre_body(body, 80, Style::default());
        #[cfg(feature = "syntect")]
        {
            // syntect splits tokens (`x`, ` `, `=`, ` `, `1`), so match on the
            // joined line, not a single span.
            let line = lines
                .iter()
                .find(|l| {
                    let flat: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
                    flat.contains("x = 1")
                })
                .expect("fence body line");
            assert!(
                line.spans.iter().any(|s| s.style.fg.is_some()),
                "tilde fence not highlighted: {:?}",
                line.spans
            );
        }
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(flat.contains("x = 1"), "{flat}");
    }

    #[test]
    fn prose_with_backticks_does_not_open_a_fence() {
        // `info` containing the fence char is CommonMark's "not an opener"
        // rule — inline-code prose must stay literal.
        let body = "run ```a``` then stop";
        let lines = render_pre_body(body, 80, Style::default());
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(flat.contains("run ```a``` then stop"), "{flat}");
    }

    #[test]
    fn rust_fence_renders_fence_header() {
        let lines = render_message_body("```rust\nfn main() {}\n```", 80, Style::default());
        let joined: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(joined.contains("rust"));
        assert!(joined.contains("fn main"));
        #[cfg(feature = "syntect")]
        {
            let colored = lines.iter().any(|l| {
                l.spans
                    .iter()
                    .any(|s| s.content.contains("fn") && s.style.fg.is_some())
            });
            assert!(colored, "expected syntect-colored tokens");
        }
    }

    #[test]
    fn markdown_heading() {
        let lines = render_message_body("# Title\n\nbody", 80, Style::default());
        let joined: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(joined.contains("Title"));
    }

    #[test]
    fn markdown_table_rows() {
        let md = "| one | two |\n| --- | --- |\n| 1 | 2 |";
        let lines = render_message_body(md, 48, Style::default());
        let joined: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(joined.contains('│'), "expected table pipes: {joined}");
        assert!(joined.contains("one"), "table header: {joined}");
        assert!(
            joined.contains('1') && joined.contains('2'),
            "table cells: {joined}"
        );
    }

    #[test]
    fn inline_code_stays_in_paragraph() {
        let md = "logic (`stepDemo`, `types`, `constants`) vs layer";
        let lines = render_message_body(md, 100, Style::default());
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(flat.contains("`stepDemo`"), "{flat}");
        assert!(flat.contains("`types`"), "{flat}");
        assert!(
            lines.len() <= 2,
            "inline code should not be one line per backtick: {:?}",
            lines
        );
    }

    #[test]
    fn markdown_bold_and_link_styles() {
        let lines =
            render_message_body("**bold** and [link](https://x.test)", 80, Style::default());
        let bold = lines.iter().any(|l| {
            l.spans.iter().any(|s| {
                s.content.contains("bold") && s.style.add_modifier.contains(Modifier::BOLD)
            })
        });
        let link = lines.iter().any(|l| {
            l.spans.iter().any(|s| {
                s.content.contains("link") && s.style.fg == Some(crate::tui::theme::active().link)
            })
        });
        assert!(bold, "expected bold span");
        assert!(link, "expected link-colored span");
    }
}
#[cfg(test)]
mod stream_tests {
    use super::*;

    #[test]
    fn shell_stream_shape_detection() {
        let body = "exit=0\n--- stdout ---\nhello\n--- stderr ---\nwarn";
        assert!(is_shell_stream_body(body));
        assert!(is_shell_stream_body("exit=0\n--- stdout ---\n"));
        // Not a shell body: wrong head, no marker, or marker only mid-text.
        assert!(!is_shell_stream_body("error: command denied"));
        assert!(!is_shell_stream_body("plain output\nno markers"));
        assert!(!is_shell_stream_body("read this file\n--- stdout ---\nxyz"));
    }

    #[test]
    fn exit_badge_success_is_green_failure_is_red() {
        let ok = render_shell_streams("exit=0\n--- stdout ---\nhi", 80);
        assert_eq!(ok[0].spans[0].content, "✓ ", "glyph pairs with color");
        assert_eq!(ok[0].spans[1].content, "exit=0");
        assert_eq!(
            ok[0].spans[1].style.fg,
            Some(theme::active().success),
            "exit=0 takes the success color"
        );
        let failed = render_shell_streams("exit=2\n--- stdout ---\n", 80);
        assert_eq!(
            failed[0].spans[0].style.fg,
            Some(theme::active().error),
            "non-zero exit is error-colored"
        );
    }

    #[test]
    fn stderr_lines_take_error_color_stdout_stays_body() {
        let lines = render_shell_streams(
            "exit=0\n--- stdout ---\nplain out\n--- stderr ---\nerr line\n",
            80,
        );
        let mut saw_stdout_body = false;
        let mut saw_stderr_body = false;
        for l in &lines {
            let c: &str = &l.spans[0].content;
            let fg = l.spans[0].style.fg;
            match c {
                "plain out" => {
                    saw_stdout_body = true;
                    assert_eq!(fg, Some(theme::active().text));
                }
                "err line" => {
                    saw_stderr_body = true;
                    assert_eq!(fg, Some(theme::active().error));
                }
                "--- stdout ---" => {
                    assert_eq!(fg, Some(theme::active().muted));
                }
                "--- stderr ---" => {
                    assert_eq!(fg, Some(theme::active().error));
                }
                _ => {}
            }
        }
        assert!(saw_stdout_body && saw_stderr_body);
    }

    #[test]
    fn shell_stdout_fence_is_highlighted() {
        // The reported gap: a fenced code block arriving through run_command
        // stdout (e.g. `cat notes.md`) stayed flat text while the same block
        // in a model message was highlighted.
        let body = "exit=0\n--- stdout ---\ncontext:\n```rust\nfn main() {}\n```\n";
        let lines = render_shell_streams(body, 80);
        #[cfg(feature = "syntect")]
        {
            let colored = lines.iter().any(|l| {
                l.spans
                    .iter()
                    .any(|s| s.content.contains("fn") && s.style.fg.is_some())
            });
            assert!(colored, "stdout fenced block not highlighted");
        }
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(flat.contains("context:"), "{flat}");
        assert!(flat.contains("fn main() {}"), "{flat}");
    }

    #[test]
    fn shell_stderr_fence_stays_flat_red() {
        // stderr is diagnostics; a fence there is literal text, never code.
        let body = "exit=1\n--- stdout ---\nok\n--- stderr ---\n```\nboom\n```";
        let lines = render_shell_streams(body, 80);
        let fence_lines: Vec<_> = lines
            .iter()
            .filter(|l| l.spans[0].content.contains("boom") || l.spans[0].content == "```")
            .collect();
        assert!(!fence_lines.is_empty(), "stderr fence lines must render");
        for l in fence_lines {
            assert_eq!(
                l.spans[0].style.fg,
                Some(theme::active().error),
                "stderr fence must keep the flat error style: {:?}",
                l.spans[0].content
            );
        }
    }

    #[test]
    fn fence_spanning_a_stream_boundary_is_literal() {
        // A block has to live inside one stream — otherwise highlighting could
        // recolor the section marker that delimits stdout from stderr.
        let body = "exit=0\n--- stdout ---\n```rust\nfn main() {}\n--- stderr ---\nwarn\n```";
        let lines = render_shell_streams(body, 80);
        assert!(
            lines.iter().any(|l| l.spans[0].content == "--- stderr ---"),
            "section marker must survive"
        );
        let flat: String = lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(flat.contains("warn"), "{flat}");
    }

    #[test]
    fn truncation_notes_render_muted() {
        let lines = render_shell_streams(
            "exit=0\n--- stdout ---\nx\n[stdout truncated at 65536 bytes]\n",
            80,
        );
        let found = lines.iter().any(|l| {
            l.spans[0].content.contains("truncated")
                && l.spans[0].style.fg == Some(theme::active().muted)
        });
        assert!(found);
    }

    #[test]
    fn unstyled_passthrough_when_no_streams() {
        // A body without the shell head must not be restyled — read_file
        // results go through their own path; this only guards the detector.
        assert!(!is_shell_stream_body("fn main() {}\n"));
        assert!(!is_shell_stream_body("exit soon\n--- stdout ---\n"));
    }
}
