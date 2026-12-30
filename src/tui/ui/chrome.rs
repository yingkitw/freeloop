use std::borrow::Cow;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

use crate::agent::{Agent, context_usage_text};
use crate::skills::skill_hint;
use crate::tui::app::{App, RunState};
use crate::tui::info::{fit_label, header_compact, header_lines};
use crate::tui::mentions::mention_hint;
use crate::tui::slash::{is_slash_input, slash_command_hint};
use crate::tui::text_width::{display_width, input_cursor_pos, sanitize_input_row};
use crate::tui::theme;

pub fn draw_header(frame: &mut Frame, area: Rect, app: &App, agent: &Agent, rows: u16) {
    let state_style = if app.state == RunState::Busy {
        theme::busy()
    } else {
        theme::ready_accent()
    };
    let ctx = context_usage_text(
        agent.token_summary(),
        agent.api_context_len(),
        crate::config::model_context_window(&app.config.model),
    );
    let text = if rows == 1 {
        Text::from(Line::styled(
            header_compact(&app.config, &ctx, app, area.width),
            state_style,
        ))
    } else {
        let lines = header_lines(&app.config, &ctx, app, area.width);
        Text::from(vec![
            Line::styled(lines[0].clone(), state_style),
            Line::styled(lines[1].clone(), theme::body_muted()),
        ])
    };
    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(theme::border());
    frame.render_widget(Paragraph::new(text).block(block), area);
}

/// Returns the inner rect of the input block for cursor placement.
/// Busy input-block title — affordance truth plus a live queued count.
///
/// Deliberately spinner-free: the animated glyph lives only in the status bar
/// (`App::busy_label`). The queued count lives only here — it is about *this*
/// control, and duplicating it into the status label made a single frame print
/// "3 queued" three times (audit 2026-12-21).
pub fn busy_input_title(queued: usize, max_cols: usize) -> String {
    if max_cols <= 1 {
        return String::new();
    }
    let full = if queued > 0 {
        format!(" {queued} queued · Enter steers ")
    } else {
        " input · type to steer ".to_string()
    };
    if display_width(&full) <= max_cols {
        return full;
    }
    let short = if queued > 0 {
        format!(" {queued} queued ")
    } else {
        " input ".to_string()
    };
    if display_width(&short) <= max_cols {
        short
    } else {
        crate::tui::info::truncate_end(&short, max_cols)
    }
}

pub fn draw_input(frame: &mut Frame, area: Rect, app: &App) -> Rect {
    let busy_input_title = if app.state == RunState::Busy {
        busy_input_title(app.queued.lock().unwrap().len(), usize::from(area.width))
    } else {
        String::new()
    };
    let raw_title: Cow<'_, str> = if app.pending_approval.is_some() {
        if app.pending_write_approval.is_some() {
            // `draw` keeps write approvals above shell approvals — never
            // show a shell-only `y/n` prompt over a three-way write banner.
            Cow::Borrowed(" approve write — y/n/a ")
        } else {
            Cow::Borrowed(" approve shell — y/n ")
        }
    } else if app.state == RunState::Busy {
        Cow::Owned(busy_input_title)
    } else if is_slash_input(&app.input) {
        Cow::Borrowed(" command ")
    } else {
        Cow::Borrowed(" input ")
    };
    let max_title = usize::from(area.width.saturating_sub(2));
    let title: Cow<'_, str> = if raw_title.is_empty() || max_title < 4 {
        Cow::Borrowed("")
    } else if display_width(&raw_title) > max_title {
        Cow::Owned(fit_label(&raw_title, max_title))
    } else {
        raw_title
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(if app.state == RunState::Busy {
            theme::border()
        } else {
            Style::default().fg(theme::active().accent)
        });
    let inner = block.inner(area);

    let input_lines: Vec<Line> = if let Some(ref ap) = app.pending_write_approval {
        write_approval_lines(ap, inner.width as usize, inner.height as usize)
    } else if let Some(ref ap) = app.pending_approval {
        // Reserve the last visible row for the overflow summary — otherwise
        // `… +N more` renders below the fold, invisible to the user.
        let max_rows = usize::from(inner.height).max(1);
        if max_rows == 1 {
            // Degenerate 1-row approval box: surface the first command.
            vec![Line::from(Span::styled(
                ap.commands
                    .first()
                    .map(|c| crate::tools::shell::escape_controls(c))
                    .unwrap_or_default(),
                theme::busy(),
            ))]
        } else {
            let overflow = ap.commands.len() > max_rows;
            let take = if overflow { max_rows - 1 } else { max_rows };
            let mut rows: Vec<Line> = ap
                .commands
                .iter()
                .take(take)
                .map(|c| {
                    Line::from(Span::styled(
                        crate::tools::shell::escape_controls(c),
                        theme::busy(),
                    ))
                })
                .collect();
            if overflow {
                rows.push(Line::from(Span::styled(
                    format!("… +{} more", ap.commands.len() - take),
                    theme::busy(),
                )));
            }
            rows
        }
    } else if app.input.is_empty() && app.state == RunState::Ready {
        let hint = if inner.width < 44 {
            "Message…  Enter send · /help"
        } else {
            "Message…  Enter send · @ file · $ skill · Tab complete · / commands"
        };
        vec![Line::from(vec![Span::styled(hint, theme::hint())])]
    } else if app.input.is_empty() {
        vec![Line::from("")]
    } else {
        app.input
            .split('\n')
            .map(|row| Line::from(sanitize_input_row(row)))
            .collect()
    };

    let style = if app.pending_approval.is_some() || app.pending_write_approval.is_some() {
        theme::busy()
    } else if app.state == RunState::Busy {
        theme::body_muted()
    } else {
        theme::body()
    };
    let paragraph = Paragraph::new(Text::from(input_lines))
        .style(style)
        .block(block)
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, area);
    inner
}

/// Inner rows available while a write approval is pending — the input
/// block grows to `WRITE_APPROVAL_HEIGHT` (see `ui/mod.rs`), so banners
/// fill at most this minus the two border rows.
pub(crate) const WRITE_APPROVAL_ROWS: usize = 12;

/// The informed-consent banner: one line per target file with +/− counts,
/// then as many of the first available pre-execution diff lines as fit.
/// Multi-file batches show the first file's diff — the GUI permission
/// banner is the full-fidelity surface; the counts keep every other
/// file's blast radius visible.
fn write_approval_lines(
    ap: &crate::tui::WriteApproval,
    width: usize,
    max_rows: usize,
) -> Vec<Line<'static>> {
    if max_rows == 0 {
        return Vec::new();
    }
    let mut rows: Vec<Line<'static>> = Vec::new();
    let max_files = if max_rows == 1 {
        0
    } else {
        ap.previews.len().min(3).min(max_rows)
    };
    for p in ap.previews.iter().take(max_files) {
        let counts = match &p.content {
            Some(c) => format!(" (+{} −{})", c.diff.lines_added, c.diff.lines_removed),
            None => String::new(),
        };
        let label = fit_label(
            &crate::tools::shell::escape_controls(&format!("{}{counts}", p.label)),
            width,
        );
        rows.push(Line::from(Span::styled(label, theme::busy())));
    }
    if ap.previews.len() > max_files && rows.len() < max_rows && max_rows > 1 {
        rows.push(Line::from(Span::styled(
            format!("… +{} more files", ap.previews.len() - max_files),
            theme::busy(),
        )));
    }
    if let Some(content) = ap.previews.iter().find_map(|p| p.content.as_ref()) {
        let budget = max_rows.min(WRITE_APPROVAL_ROWS).saturating_sub(rows.len());
        if budget > 0 {
            let diff_lines =
                crate::tui::highlight::render_unified_diff(&content.diff.unified, width);
            let take = diff_lines.len().min(budget.saturating_sub(1));
            let truncated = take < diff_lines.len();
            rows.extend(diff_lines.into_iter().take(take));
            if truncated && rows.len() < max_rows {
                rows.push(Line::from(Span::styled(
                    "… diff truncated".to_string(),
                    theme::hint(),
                )));
            }
        }
    }
    rows.truncate(max_rows.min(WRITE_APPROVAL_ROWS));
    rows
}

pub fn place_input_cursor(frame: &mut Frame, inner: Rect, app: &App) {
    frame.set_cursor_position(input_cursor_pos(&app.input, inner));
}

pub(crate) fn sanitize_row(row: &str) -> String {
    sanitize_input_row(row)
}

#[cfg(test)]
pub(crate) fn input_cursor_at_end(input: &str, width: u16) -> (usize, usize) {
    let pos = input_cursor_pos(input, Rect::new(0, 0, width.max(1), u16::MAX));
    (usize::from(pos.y), usize::from(pos.x))
}

/// `header_visible` decides who owns the context gauge: the header prints the
/// full session line (`N msg · ~X ctx est (P%) · session · last`), so the
/// status bar must NOT repeat the same estimate in a second wording. Only when
/// the header is hidden (tiny terminals) does the status bar pick it up, so no
/// layout ever loses the gauge. Audit 2026-12-21: both printed it every frame.
pub fn draw_status(frame: &mut Frame, area: Rect, app: &App, agent: &Agent, header_visible: bool) {
    let style = if app.state == RunState::Busy {
        theme::busy()
    } else if !app.status.is_empty() {
        theme::error()
    } else {
        theme::hint()
    };
    // Indicators: context estimate only when the header is gone, files changed
    // by write/edit tools this session, and `$skill`s attached to the latest
    // turn. Actions and deltas belong here; session stats belong to the header.
    let ctx = if header_visible {
        String::new()
    } else {
        crate::agent::context_compact_text(
            agent.token_summary(),
            crate::config::model_context_window(&app.config.model),
        )
    };
    let changed: Vec<&String> = agent.changed_files().collect();
    let files = if changed.is_empty() {
        String::new()
    } else {
        let shown: Vec<&str> = changed.iter().take(2).map(|s| s.as_str()).collect();
        let more = changed.len().saturating_sub(2);
        let list = if more > 0 {
            format!("{} +{more}", shown.join(", "))
        } else {
            shown.join(", ")
        };
        format!(" · Δ {list}")
    };
    let skills = if agent.turn_skills().is_empty() {
        String::new()
    } else {
        let ids = agent
            .turn_skills()
            .iter()
            .map(|id| format!("${id}"))
            .collect::<Vec<_>>()
            .join(",");
        format!(" · {ids}")
    };
    let plan = if agent.read_only() { " · plan" } else { "" };
    let w = usize::from(area.width);
    let hint = if app.state == RunState::Ready {
        // An error/notice set on Ready (failed turn, slash error) outranks
        // the hint chain — the style already flags it, the text must too.
        if !app.status.is_empty() {
            app.status.clone()
        } else if let Some(slash) = slash_command_hint(&app.input, &app.commands) {
            slash
        } else if let Some(mention) = mention_hint(&app.input, app.workdir()) {
            mention
        } else if let Some(skill) = skill_hint(&app.input, &app.skill_catalog) {
            skill
        } else if app.pending_model_pick {
            // Live model filter: typed text narrows the fetched list (the
            // numbers shown are the original list pick indices).
            if let Some(model) =
                crate::tui::slash::format_model_filter_hint(&app.input, &app.model_choices, w)
            {
                model
            } else if w >= 72 {
                "model: type a number or part of a name · /help · q quit".into()
            } else {
                "model: type a number or part of a name".into()
            }
        } else if !app.input.is_empty() {
            if w >= 40 {
                "Enter send · Esc clear · Ctrl+U clear".into()
            } else {
                "Enter send · Esc clear".into()
            }
        } else if app.scroll > 0 {
            if w >= 80 {
                format!("↑{} scrolled · End latest · /help · q quit", app.scroll)
            } else {
                format!("↑{} scrolled · End latest", app.scroll)
            }
        } else if w >= 72 {
            "↑↓ scroll · click/Ctrl+O expands detail · /help · q quit".into()
        } else if w >= 40 {
            "↑↓ scroll · /help · q quit".into()
        } else {
            "/help · q quit".into()
        }
    } else {
        // The live progress string is built once (`App::busy_label`) and shown
        // once — here. Keep the stop affordance next to it.
        let label = app.busy_label();
        if w >= display_width(&label) + 26 {
            format!("{label} · Esc or Ctrl+C stop")
        } else {
            label
        }
    };
    // Progressive degradation keeps `ctx` and the hint legible on narrow
    // terminals instead of truncating the whole line at the right edge.
    let mut indicators = String::new();
    if w >= 12 {
        indicators.push_str(&ctx);
    }
    if w >= 84 {
        indicators.push_str(&files);
        indicators.push_str(&skills);
    } else if w >= 60 {
        if !changed.is_empty() {
            indicators.push_str(&format!(" · Δ {}", changed.len()));
        }
        if !agent.turn_skills().is_empty() {
            indicators.push_str(&format!(" · ${}", agent.turn_skills().len()));
        }
    }
    indicators.push_str(plan);
    let full = if indicators.is_empty() {
        hint
    } else if hint.is_empty() {
        indicators
    } else if display_width(&hint) + display_width(&indicators) + 3 <= w
        || display_width(&indicators) + 3 < w / 2
    {
        format!("{indicators} · {hint}")
    } else {
        let room = w.saturating_sub(display_width(&indicators) + 3);
        if room >= 8 {
            format!(
                "{indicators} · {}",
                crate::tui::info::truncate_end(&hint, room)
            )
        } else {
            indicators
        }
    };
    // `hint` and the Δ-file names can carry model/repo-controlled text —
    // escape controls so nothing reaches the terminal or forges rows.
    let text = crate::tools::shell::escape_controls(&crate::tui::info::truncate_end(&full, w));
    frame.render_widget(Paragraph::new(text).style(style), area);
}
