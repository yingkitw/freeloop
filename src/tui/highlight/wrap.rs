use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::tui::text_width::{display_width, line_width, width_pieces};

pub(crate) fn wrap_plain_lines(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    if width == 0 {
        return vec![Line::styled(text.to_string(), style)];
    }
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        if paragraph.is_empty() {
            out.push(Line::from(""));
            continue;
        }
        let mut line = String::new();
        let mut col = 0usize;
        for word in paragraph.split_whitespace() {
            push_token(&mut line, &mut col, word, width, style, &mut out);
        }
        if !line.is_empty() {
            out.push(Line::styled(line, style));
        }
    }
    if out.is_empty() {
        out.push(Line::from(""));
    }
    out
}

fn push_token(
    line: &mut String,
    col: &mut usize,
    token: &str,
    width: usize,
    style: Style,
    out: &mut Vec<Line<'static>>,
) {
    let token_len = display_width(token);
    if token_len > width {
        if !line.is_empty() {
            out.push(Line::styled(std::mem::take(line), style));
            *col = 0;
        }
        push_long_token(token, width, style, out, line, col);
        return;
    }
    let need_sep = !line.is_empty();
    let next_len = *col + usize::from(need_sep) + token_len;
    if need_sep && next_len > width {
        out.push(Line::styled(std::mem::take(line), style));
        *col = 0;
    }
    if !line.is_empty() {
        line.push(' ');
        *col += 1;
    }
    line.push_str(token);
    *col += token_len;
}

fn push_long_token(
    token: &str,
    width: usize,
    style: Style,
    out: &mut Vec<Line<'static>>,
    pending: &mut String,
    col: &mut usize,
) {
    if !pending.is_empty() {
        out.push(Line::styled(std::mem::take(pending), style));
        *col = 0;
    }
    let mut chunk = String::new();
    let mut chunk_w = 0usize;
    for (text, w) in width_pieces(token, width) {
        if w > width {
            // A single grapheme wider than the whole column (e.g. width=1
            // CJK) cannot be drawn without clipping — skip it like ratatui.
            continue;
        }
        if chunk_w + w > width && !chunk.is_empty() {
            out.push(Line::styled(std::mem::take(&mut chunk), style));
            chunk_w = 0;
        }
        chunk.push_str(text);
        chunk_w += w;
    }
    if !chunk.is_empty() {
        out.push(Line::styled(chunk, style));
    }
}

/// Verbatim wrap for code/pre lines: every character — leading whitespace,
/// tabs, internal spacing — is preserved; a line is only hard-broken when it
/// exceeds `width` display cells. Used for fenced code and tool output where
/// whitespace is content, unlike prose which re-flows through `wrap_styled_lines`.
pub(crate) fn wrap_code_lines(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    if width == 0 {
        return lines;
    }
    let mut out = Vec::new();
    for line in lines {
        if line_width(&line) <= width {
            out.push(line);
            continue;
        }
        // Batched pieces: printable-ASCII runs are measured as bytes (cells ==
        // bytes, no unicode tables, no grapheme splitter), and only real
        // non-ASCII clusters take the slow path. One `String` per span row
        // instead of one `push_str` per grapheme — this loop dominated the
        // transcript frame cost (2026-12-21).
        let mut row: Vec<Span<'static>> = Vec::new();
        let mut col = 0usize;
        for span in line.spans {
            let style = span.style;
            let mut piece = String::new();
            for (text, w) in width_pieces(&span.content, width) {
                // Wider than a whole row can't be placed — same rule as before.
                if w > width {
                    continue;
                }
                if col > 0 && col + w > width {
                    if !piece.is_empty() {
                        row.push(Span::styled(std::mem::take(&mut piece), style));
                    }
                    out.push(Line::from(std::mem::take(&mut row)));
                    col = 0;
                }
                piece.push_str(text);
                col += w;
            }
            if !piece.is_empty() {
                row.push(Span::styled(piece, style));
            }
        }
        if !row.is_empty() {
            out.push(Line::from(row));
        }
    }
    out
}

/// Extend every line with a bg-only space span so block backgrounds paint
/// edge-to-edge: ratatui only draws a span's background where that span's
/// text is, so an unpadded short line leaves the code color stopping at the
/// last glyph. Runs after wrapping — continuation rows must be padded too.
/// Lines wider than `width` are left untouched (nothing to fill).
pub(crate) fn pad_full_width(
    lines: Vec<Line<'static>>,
    width: usize,
    bg: Style,
) -> Vec<Line<'static>> {
    if width == 0 {
        return lines;
    }
    lines
        .into_iter()
        .map(|mut line| {
            let w = line_width(&line);
            if w < width {
                line.spans.push(Span::styled(" ".repeat(width - w), bg));
            }
            line
        })
        .collect()
}

pub(crate) fn wrap_styled_lines(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    if width == 0 {
        return lines;
    }
    let mut out = Vec::new();
    for line in lines {
        out.extend(wrap_spans_line(line, width));
    }
    out
}

fn wrap_spans_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    let words = explode_words(line);
    if words.is_empty() {
        return vec![Line::from("")];
    }

    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut col = 0usize;

    for word in words {
        let wlen = display_width(&word.content);
        let sep = usize::from(col > 0);
        if col > 0 && col + sep + wlen > width {
            rows.push(std::mem::take(&mut row));
            col = 0;
        }
        if wlen > width {
            let style = word.style;
            let mut piece = String::new();
            let mut pw = 0usize;
            for (text, w) in width_pieces(&word.content, width) {
                if w > width {
                    continue;
                }
                if pw > 0 && pw + w > width {
                    row.push(Span::styled(std::mem::take(&mut piece), style));
                    rows.push(std::mem::take(&mut row));
                    col = 0;
                    pw = 0;
                }
                piece.push_str(text);
                pw += w;
            }
            if !piece.is_empty() {
                row.push(Span::styled(piece, style));
                col += pw;
            }
            continue;
        }
        if col > 0 {
            row.push(Span::styled(" ", word.style));
            col += 1;
        }
        row.push(word);
        col += wlen;
    }
    if !row.is_empty() {
        rows.push(row);
    }
    if rows.is_empty() {
        return vec![Line::from("")];
    }
    rows.into_iter().map(Line::from).collect()
}

fn explode_words(line: Line<'static>) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    for span in line.spans {
        let style = span.style;
        let content = span.content.into_owned();
        for piece in content.split_whitespace() {
            if !piece.is_empty() {
                out.push(Span::styled(piece.to_string(), style));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_widths(lines: &[Line<'_>]) -> Vec<usize> {
        lines.iter().map(line_width).collect()
    }

    #[test]
    fn pad_full_width_fills_short_blank_and_skips_wide() {
        let bg = Style::default().bg(ratatui::style::Color::Rgb(1, 2, 3));
        let padded = pad_full_width(
            vec![
                Line::from("abc"),
                Line::from(""),
                Line::from(vec![Span::raw("0123456789")]),
            ],
            10,
            bg,
        );
        assert!(row_widths(&padded).iter().all(|&w| w == 10), "{padded:?}");
        // Original glyph content survives with its own spans, pad is bg-only.
        assert_eq!(padded[0].spans[0].content, "abc");
        assert_eq!(padded[0].spans[1].content, "       ");
        assert_eq!(padded[0].spans[1].style, bg);
        assert_eq!(padded[1].spans[0].content, "          ");
        // Already-full lines get no extra pad span.
        assert_eq!(padded[2].spans.len(), 1);
    }

    #[test]
    fn styled_wrap_uses_single_spaces() {
        let line = Line::from("Retro arcade CRT aesthetic");
        let rows = wrap_spans_line(line, 80);
        let flat: String = rows[0]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(
            !flat.contains("  "),
            "double spaces in wrapped text: {:?}",
            flat
        );
    }

    #[test]
    fn plain_wrap_keeps_paren_with_following_word() {
        let lines = wrap_plain_lines("call(foo, bar)", 12, Style::default());
        assert!(
            !lines.first().is_some_and(|l| {
                let t: String = l
                    .spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect();
                t.ends_with('(')
            }),
            "should not orphan opening paren: {:?}",
            lines
        );
    }

    #[test]
    fn wide_text_wraps_by_display_cells_everywhere() {
        let prose = wrap_plain_lines("你好世界 你好世界", 6, Style::default());
        assert!(row_widths(&prose).iter().all(|&w| w <= 6), "{prose:?}");

        let styled = wrap_styled_lines(
            vec![Line::from(vec![
                Span::raw("你好"),
                Span::raw("世界你好世界"),
            ])],
            5,
        );
        assert!(row_widths(&styled).iter().all(|&w| w <= 5), "{styled:?}");

        let code = wrap_code_lines(vec![Line::from("  🚀🚀🚀🚀")], 6);
        assert_eq!(row_widths(&code), vec![6, 4], "{code:?}");
    }
}
