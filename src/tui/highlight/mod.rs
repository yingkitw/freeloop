mod diff;
mod markdown;
mod sys;

pub use diff::{collapse_diff_preview, render_unified_diff};
mod mermaid;
mod syntect;
pub(crate) mod wrap;

use ratatui::style::{Modifier, Style};
use crate::tui::theme;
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
pub fn render_pre_body(content: &str, width: usize, base: Style) -> Vec<Line<'static>> {
    let content = crate::tools::shell::strip_ansi(content);
    let lines: Vec<Line<'static>> = content
        .trim_end()
        .split('\n')
        .map(|l| Line::styled(l.to_string(), base))
        .collect();
    let lines = wrap::wrap_code_lines(lines, width);
    strip_trailing_blank_lines(lines)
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
    for line in content.trim_end().split('\n') {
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
            out.push(span_line(line, theme::body_muted().add_modifier(Modifier::ITALIC)));
        } else if line == "--- stderr ---" {
            in_stderr = true;
            out.push(span_line(line, theme::error().add_modifier(Modifier::ITALIC)));
        } else if line.starts_with('[') && line.ends_with(']') && line.contains("truncated") {
            out.push(span_line(line, theme::body_muted()));
        } else if in_stderr {
            out.push(span_line(line, theme::error()));
        } else {
            out.push(span_line(line, theme::body()));
        }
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
    wrap::wrap_code_lines(syntect::highlight_code(&content, lang), width)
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
    use ratatui::style::Modifier;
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
        let lines =
            render_pre_body("fn main() {\n\tlet a = 1;\n        let b = 2;\n}", 80, Style::default());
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
        let colored = lines
            .iter()
            .any(|l| l.spans.iter().any(|s| s.style.fg.is_some() && s.content.contains("fn")));
        assert!(colored, "`fn` inside a rust fence lost its syntect fg color");
        // Wide glyphs / wrapping must not strip style either.
        let wrapped = render_message_body(src, 12, Style::default());
        let wrapped_colored = wrapped
            .iter()
            .any(|l| l.spans.iter().any(|s| s.style.fg.is_some() && s.content.contains("fn")));
        assert!(wrapped_colored, "narrow-width wrap dropped the code highlight");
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
        let lines = render_pre_body("\u{1b}[31m# not a heading | a|b\u{1b}[0m", 80, Style::default());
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
                l.spans.iter().any(|s| {
                    s.content.contains("fn") && s.style.fg.is_some()
                })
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
        assert!(joined.contains('1') && joined.contains('2'), "table cells: {joined}");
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
        let lines = render_message_body("**bold** and [link](https://x.test)", 80, Style::default());
        let bold = lines.iter().any(|l| {
            l.spans.iter().any(|s| {
                s.content.contains("bold")
                    && s.style.add_modifier.contains(Modifier::BOLD)
            })
        });
        let link = lines.iter().any(|l| {
            l.spans.iter().any(|s| {
                s.content.contains("link")
                    && s.style.fg == Some(crate::tui::theme::active().link)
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
        assert!(!is_shell_stream_body(
            "read this file\n--- stdout ---\nxyz"
        ));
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
    fn truncation_notes_render_muted() {
        let lines = render_shell_streams(
            "exit=0\n--- stdout ---\nx\n[stdout truncated at 65536 bytes]\n",
            80,
        );
        let found = lines
            .iter()
            .any(|l| l.spans[0].content.contains("truncated")
                && l.spans[0].style.fg == Some(theme::active().muted));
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
