//! Display-cell measurement shared by responsive TUI layout and wrapping.
//!
//! Ratatui lays out terminal cells (CJK / emoji take 2 columns), so sizing
//! chrome and wrapping content in `char` counts overflows narrow terminals.
//! Both crates below are already in the tree via `ratatui-core`.

use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[inline]
pub(crate) fn display_width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

#[inline]
pub(crate) fn line_width(line: &Line<'_>) -> usize {
    line.spans.iter().map(|s| display_width(&s.content)).sum()
}

pub(crate) fn graphemes(s: &str) -> impl Iterator<Item = &str> {
    UnicodeSegmentation::graphemes(s, true)
}

/// Replace tabs/control bytes in composer rows so cursor math and rendered
/// cells stay in sync.
pub(crate) fn sanitize_input_row(row: &str) -> String {
    row.chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect()
}

/// Truncate to `max_cols` display cells with a trailing `…`.
pub(crate) fn truncate_end(s: &str, max_cols: usize) -> String {
    if display_width(s) <= max_cols {
        return s.to_string();
    }
    if max_cols == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for g in graphemes(s) {
        let w = display_width(g);
        if used + w > max_cols.saturating_sub(1) {
            break;
        }
        out.push_str(g);
        used += w;
    }
    out.push('…');
    out
}

/// Keep the head and tail of a path/label within `max_cols` display cells.
pub(crate) fn truncate_middle(s: &str, max_cols: usize) -> String {
    if display_width(s) <= max_cols {
        return s.to_string();
    }
    if max_cols < 4 {
        return truncate_end(s, max_cols);
    }
    let left_budget = (max_cols - 1) / 2;
    let right_budget = max_cols - 1 - left_budget;
    let mut head = String::new();
    let mut used = 0usize;
    for g in graphemes(s) {
        let w = display_width(g);
        if used + w > left_budget {
            break;
        }
        head.push_str(g);
        used += w;
    }
    let mut tail_rev = String::new();
    let mut used = 0usize;
    for g in graphemes(s).collect::<Vec<_>>().into_iter().rev() {
        let w = display_width(g);
        if used + w > right_budget {
            break;
        }
        tail_rev.push_str(g);
        used += w;
    }
    let tail: String = tail_rev.chars().rev().collect();
    format!("{head}…{tail}")
}

/// Cursor position at the end of `input` rendered in `inner` with ratatui's
/// `Wrap { trim: false }`, measured in display cells and clamped inside `inner`.
pub(crate) fn input_cursor_pos(input: &str, inner: Rect) -> Position {
    if inner.width == 0 || inner.height == 0 {
        return Position::new(inner.x, inner.y);
    }
    let w = usize::from(inner.width);
    let (mut row, mut col) = (0usize, 0usize);
    for (idx, raw) in input.split('\n').enumerate() {
        if idx > 0 {
            row += 1;
            col = 0;
        }
        let clean = sanitize_input_row(raw);
        for g in graphemes(&clean) {
            let gw = display_width(g);
            if gw > w {
                continue;
            }
            if col > 0 && col + gw > w {
                row += 1;
                col = 0;
            }
            col += gw;
        }
    }
    let r = row.min(usize::from(inner.height - 1));
    let c = if row >= usize::from(inner.height) {
        usize::from(inner.width - 1)
    } else {
        col.min(usize::from(inner.width - 1))
    };
    Position::new(inner.x + c as u16, inner.y + r as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_measure_two_cells_matching_ratatui() {
        assert_eq!(display_width("ab"), 2);
        // Ratatui uses non-CJK unicode-width: 🚀 is 2 cells, CJK ideographs are 1.
        assert_eq!(display_width("🚀"), 2);
        assert_eq!(display_width("a🚀b"), 4);
    }

    #[test]
    fn cursor_wraps_on_display_cells() {
        let inner = Rect::new(2, 3, 4, 3);
        assert_eq!(input_cursor_pos("", inner), Position::new(2, 3));
        assert_eq!(input_cursor_pos("abcd", inner), Position::new(5, 3));
        assert_eq!(input_cursor_pos("abcde", inner), Position::new(3, 4));
        assert_eq!(input_cursor_pos("🚀🚀🚀", inner), Position::new(4, 4));
        assert_eq!(input_cursor_pos("ab\nc", inner), Position::new(3, 4));
    }

    #[test]
    fn truncation_respects_cells_and_never_splits_graphemes() {
        assert_eq!(truncate_end("🚀🚀🚀", 5), "🚀🚀…");
        assert_eq!(display_width(&truncate_middle("/very/long/🚀/project", 12)), 12);
        assert_eq!(truncate_middle("abc", 2), "a…");
    }
}
