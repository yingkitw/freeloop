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
    // ASCII fast path. `unicode-width` differs from one-cell-per-byte only for
    // control chars (width 0) and non-ASCII, so one cheap scan decides — the
    // table walk it replaces was in every wrap loop iteration (2026-12-21:
    // transcript re-render was ~6 ms/frame on a 300-message session).
    if s.is_ascii() && !s.bytes().any(|b| b.is_ascii_control()) {
        return s.len();
    }
    UnicodeWidthStr::width(s)
}

#[inline]
pub(crate) fn line_width(line: &Line<'_>) -> usize {
    line.spans.iter().map(|s| display_width(&s.content)).sum()
}

/// Blanket zero-width/diacritic ranges that can attach to a *preceding ASCII*
/// base char. Used to keep ASCII batching from splitting a combined cluster.
fn starts_combining(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF
        | 0x20D0..=0x20F0 | 0xFE20..=0xFE2F)
}

/// Iterate `s` as `(slice, display width)` pieces, batching runs of printable
/// ASCII so the common case never touches the unicode tables or the grapheme
/// splitter — while non-ASCII clusters (`…`, box drawing, emoji) stay atomic.
///
/// Why it exists: a wrapped line whose only non-ASCII char was the `…` that
/// truncation appends fell back to per-grapheme wrapping, making collapsed tool
/// output ~5x slower to render than plain ASCII (2026-12-21).
///
/// `cap` bounds an ASCII run's cell width (pass the target row width). An ASCII
/// run is cut anywhere, so capping keeps every emitted piece placeable in an
/// empty row — which is what lets wrap loops stay one flat "does it fit" check
/// with no inner splitting. A single grapheme cluster can still exceed `cap`;
/// callers treat that as undrawable.
pub(crate) fn width_pieces(s: &str, cap: usize) -> WidthPieces<'_> {
    WidthPieces {
        rest: s,
        cap: cap.max(1),
    }
}

pub(crate) struct WidthPieces<'a> {
    rest: &'a str,
    cap: usize,
}

impl<'a> Iterator for WidthPieces<'a> {
    type Item = (&'a str, usize);

    fn next(&mut self) -> Option<(&'a str, usize)> {
        let rest = self.rest;
        if rest.is_empty() {
            return None;
        }
        let bytes = rest.as_bytes();
        if bytes[0].is_ascii() && !bytes[0].is_ascii_control() {
            let mut n = bytes
                .iter()
                .take_while(|b| b.is_ascii() && !b.is_ascii_control())
                .count()
                .min(self.cap);
            // A trailing ASCII base char may own a following combining mark —
            // give it back to the grapheme branch so the cluster stays whole
            // (this may leave nothing, e.g. cap 1 at "e" + U+0301).
            if let Some(next) = rest[n..].chars().next()
                && starts_combining(next)
            {
                n -= rest[..n].chars().next_back().map_or(0, char::len_utf8);
            }
            if n > 0 {
                let (head, tail) = rest.split_at(n);
                self.rest = tail;
                return Some((head, head.len()));
            }
        }
        // Non-ASCII or control char: take one whole grapheme cluster.
        let g = graphemes(rest).next().unwrap_or(rest);
        self.rest = &rest[g.len()..];
        Some((g, UnicodeWidthStr::width(g)))
    }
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
    fn width_pieces_batches_ascii_and_keeps_clusters_atomic() {
        // Pure ASCII collapses to one piece (the fast path that makes wrapping
        // cheap) …
        let pieces: Vec<_> = width_pieces("hello world", 100).collect();
        assert_eq!(pieces, vec![("hello world", 11)]);

        // … a non-ASCII cluster is its own piece, so it can never be split
        // across rows — this is the `…` truncation appends, which used to drag
        // the whole line onto the per-grapheme path.
        let pieces: Vec<_> = width_pieces("xx…yy", 100).collect();
        assert_eq!(pieces, vec![("xx", 2), ("…", 1), ("yy", 2)]);

        // ASCII runs are capped at the row width so every piece is placeable.
        let pieces: Vec<_> = width_pieces("abcdefgh", 3).collect();
        assert_eq!(pieces, vec![("abc", 3), ("def", 3), ("gh", 2)]);

        // A control char is its own piece with `unicode-width`'s value (1 for
        // a tab — the same number the per-grapheme path used, so wrapping
        // behavior is unchanged).
        let pieces: Vec<_> = width_pieces("a\tb", 100).collect();
        assert_eq!(pieces, vec![("a", 1), ("\t", 1), ("b", 1)]);
    }

    #[test]
    fn width_pieces_do_not_split_a_combining_cluster_off_its_base() {
        // "e" + combining acute must stay one cluster: splitting them would
        // wrap between a base char and its accent.
        let pieces: Vec<_> = width_pieces("e\u{301}x", 100).collect();
        assert_eq!(pieces.len(), 2, "{pieces:?}");
        assert_eq!(pieces[0].0, "e\u{301}");
        assert_eq!(pieces[0].1, 1);
        assert_eq!(pieces[1], ("x", 1));
    }

    #[test]
    fn display_width_ascii_fast_path_matches_unicode_width() {
        for s in ["", "abc", "a b", "\t", "a\tb", "🚀", "héllo", "…"] {
            assert_eq!(display_width(s), UnicodeWidthStr::width(s), "{s:?}");
        }
    }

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
        assert_eq!(
            display_width(&truncate_middle("/very/long/🚀/project", 12)),
            12
        );
        assert_eq!(truncate_middle("abc", 2), "a…");
    }
}
