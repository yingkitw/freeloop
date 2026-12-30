mod chrome;
mod transcript;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout};

use crate::agent::Agent;
use crate::tui::app::{App, RunState};
use crate::tui::info::header_row_count;

/// Desired composer inner rows before clamping to the available terminal
/// height. Plain input starts at 3 rows and grows with wrapped/multi-line
/// input up to 1/3 of the terminal; approvals reserve extra diff/command rows.
fn desired_input_rows(app: &App, width: u16, term_height: u16) -> u16 {
    if app.pending_write_approval.is_some() {
        let cap = (term_height / 2).clamp(4, chrome::WRITE_APPROVAL_ROWS as u16);
        return cap.clamp(4, chrome::WRITE_APPROVAL_ROWS as u16);
    }
    if app.pending_approval.is_some() {
        let n = app
            .pending_approval
            .as_ref()
            .map(|a| a.commands.len().min(3) as u16)
            .unwrap_or(1);
        return (n + 2).max(5);
    }
    let inner_w = usize::from(width.saturating_sub(2).max(1));
    let wrapped_rows: usize = app
        .input
        .split('\n')
        .map(|row| {
            let clean = chrome::sanitize_row(row);
            let cells = crate::tui::text_width::display_width(&clean);
            (cells / inner_w)
                + usize::from(!cells.is_multiple_of(inner_w)).max(usize::from(cells == 0))
        })
        .sum();
    (wrapped_rows as u16).clamp(3, (term_height / 3).max(3))
}

pub fn draw(frame: &mut Frame, app: &mut App, agent: &Agent) {
    crate::tui::theme::sync(&app.theme);
    let area = frame.area();
    let header_rows = header_row_count(area.height);
    let show_status = area.height >= 6;
    let chrome_rows = header_rows + u16::from(header_rows > 0) + u16::from(show_status);

    // Reserve at least 3 transcript rows whenever possible; clamp the input
    // block to what remains rather than letting ratatui's solver starve it.
    let avail_for_input = area.height.saturating_sub(chrome_rows + 3);
    let input_rows = if area.height < 5 {
        // Tiny terminals: header/status hidden, keep a bordered composer + ≥1 chat row.
        let cap = area.height.saturating_sub(3);
        desired_input_rows(app, area.width, area.height).min(cap.max(3))
    } else if app.pending_approval.is_some() {
        // Shell approvals keep their 3-row command window whenever the
        // terminal has room for chrome + 3-row window + 3-row transcript.
        let preferred = desired_input_rows(app, area.width, area.height);
        let room = area.height.saturating_sub(chrome_rows + 3).max(3);
        preferred.min(room)
    } else {
        desired_input_rows(app, area.width, area.height).min(avail_for_input.max(3))
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_rows + u16::from(header_rows > 0)),
            Constraint::Min(0),
            Constraint::Length(input_rows),
            Constraint::Length(u16::from(show_status)),
        ])
        .split(area);

    if header_rows > 0 {
        chrome::draw_header(frame, chunks[0], app, agent, header_rows);
    }
    transcript::draw_transcript(frame, chunks[1], agent, app);
    let input_area = chrome::draw_input(frame, chunks[2], app);
    if show_status {
        chrome::draw_status(frame, chunks[3], app, agent, header_rows > 0);
    }

    if app.state == RunState::Ready
        && app.pending_write_approval.is_none()
        && app.pending_approval.is_none()
    {
        chrome::place_input_cursor(frame, input_area, app);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crate::agent::Agent;
    use crate::chat::{FileDiffUi, UiMessage, UiRole};
    use crate::config::{AppConfig, Provider};
    use crate::provider::LlmClient;
    use crate::tools::ShellPolicy;
    use crate::tui::App;

    fn fixture() -> (App, Agent) {
        let app = App::new(AppConfig {
            model: "m".into(),
            workdir: PathBuf::from("/tmp/myproj"),
            ..AppConfig::test()
        });
        let agent = Agent::new(
            LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into()),
            Arc::from(PathBuf::from("/tmp/myproj").as_path()),
            ShellPolicy::default(),
        );
        (app, agent)
    }

    fn buffer_text(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let area = buf.area;
        let mut s = String::new();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    fn draw_text(app: &mut App, agent: &Agent, w: u16, h: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| super::draw(f, app, agent)).unwrap();
        buffer_text(&term)
    }

    #[test]
    fn input_box_survives_short_terminals_in_every_state() {
        // The constraint-solver bug: Min(3) won over the fixed input block on
        // short terminals, so the chat input vanished while busy (h ≤ 10).
        for h in [8u16, 10, 12] {
            // Busy + queued steering lines: input visible AND the live queue
            // count affordance renders in the title.
            let (mut app, agent) = fixture();
            app.state = crate::tui::app::RunState::Busy;
            app.queued
                .lock()
                .unwrap()
                .push_back(crate::agent::QueuedLine::steer("steer line"));
            let text = draw_text(&mut app, &agent, 80, h);
            assert!(
                text.contains("1 queued · Enter steers"),
                "h={h}: no live queued count\n{text}"
            );
            // The input block must be present; at h=8 the transcript (the
            // flexible filler) legitimately gets zero inner rows.
            assert!(text.contains('┌'), "h={h}: no bordered input block\n{text}");
            assert!(
                text.contains("1 queued · Enter steers"),
                "h={h}: queued title clipped\n{text}"
            );

            // Ready with a placeholder composer.
            let (mut app, agent) = fixture();
            let text = draw_text(&mut app, &agent, 80, h);
            if h >= 10 {
                assert!(
                    text.contains("Message…"),
                    "h={h}: composer placeholder missing\n{text}"
                );
            }
        }
    }

    #[test]
    fn draw_renders_header_transcript_status() {
        let (mut app, mut agent) = fixture();
        agent.push_ui_message(UiMessage::with_role(UiRole::User, "hello world"));
        agent.push_ui_message(UiMessage::tool_result(
            "run_command",
            "{\"command\":\"ls\"}",
            "exit=0\nfile.rs",
            None,
        ));
        let text = draw_text(&mut app, &agent, 80, 24);
        assert!(text.contains("myproj"), "header path missing:\n{text}");
        assert!(text.contains("hello world"), "user msg missing:\n{text}");
        assert!(text.contains("run_command"), "tool name missing:\n{text}");
        assert!(text.contains("file.rs"), "tool result missing:\n{text}");
        assert!(text.contains("/help"), "status hint missing:\n{text}");
    }

    #[test]
    fn draw_status_hint_names_both_expandable_row_kinds() {
        // The expand mechanism covers tool blocks AND thinking rows; the
        // copy used to say "tool detail" only, hiding the think-row toggle.
        let (mut app, agent) = fixture();
        let text = draw_text(&mut app, &agent, 80, 24);
        assert!(
            text.contains("expands detail"),
            "generic expand hint:\n{text}"
        );
    }

    #[test]
    fn draw_scroll_hint_when_scrolled() {
        let (mut app, mut agent) = fixture();
        // Enough rows that `clamp_scroll` doesn't reset the offset.
        for i in 0..40 {
            agent.push_ui_message(UiMessage::with_role(UiRole::User, format!("msg {i}")));
        }
        app.scroll = 7;
        let text = draw_text(&mut app, &agent, 80, 24);
        assert!(text.contains("scrolled"), "scroll hint missing:\n{text}");
        assert!(text.contains("End"), "jump key missing:\n{text}");
    }

    #[test]
    fn draw_input_renders_write_approval_banner() {
        let (mut app, agent) = fixture();
        use crate::tools::{PreviewContent, WritePreview};
        use crate::tui::WriteApproval;
        let (tx, _rx) = tokio::sync::oneshot::channel();
        let diff = crate::chat::FileDiffUi {
            path: "a.rs".into(),
            unified: "--- /dev/null\n+++ b/a.rs\n+added line\n".into(),
            lines_added: 1,
            lines_removed: 0,
            is_new_file: true,
        };
        app.pending_write_approval = Some(WriteApproval {
            previews: vec![
                WritePreview {
                    label: "src/a.rs".into(),
                    content: Some(PreviewContent {
                        path: "a.rs".into(),
                        old_text: None,
                        new_text: "added line\n".into(),
                        diff,
                    }),
                },
                WritePreview {
                    label: "src/b.rs".into(),
                    content: None,
                },
            ],
            reply: tx,
        });
        let text = draw_text(&mut app, &agent, 80, 24);
        assert!(
            text.contains("src/a.rs (+1 −0)"),
            "file count line missing:\n{text}"
        );
        assert!(
            text.contains("src/b.rs"),
            "preview-less file missing:\n{text}"
        );
        assert!(text.contains("+added line"), "diff body missing:\n{text}");
    }

    #[test]
    fn draw_input_summarizes_shell_approval_over_three_lines() {
        let (mut app, agent) = fixture();
        use crate::tui::CommandApproval;
        let (tx, _rx) = tokio::sync::oneshot::channel();
        app.pending_approval = Some(CommandApproval {
            commands: vec![
                "cargo test".into(),
                "cargo build".into(),
                "git status".into(),
                "ls -la".into(),
                "pwd".into(),
            ],
            reply: tx,
        });
        let text = draw_text(&mut app, &agent, 80, 24);
        assert!(
            text.contains("cargo test"),
            "first command missing:\n{text}"
        );
        // The block fits 3 rows: 2 commands + the overflow summary — the
        // summary must be visible, not clipped off as a 4th row.
        assert!(
            text.contains("+3 more"),
            "overflow summary missing:\n{text}"
        );
        assert!(
            !text.contains("pwd"),
            "5th command must be summarized away:\n{text}"
        );
    }

    #[test]
    fn input_cursor_at_end_tracks_newlines() {
        use super::chrome::input_cursor_at_end;
        assert_eq!(input_cursor_at_end("", 80), (0, 0));
        assert_eq!(input_cursor_at_end("abc", 80), (0, 3));
        assert_eq!(input_cursor_at_end("abc\n", 80), (1, 0));
        assert_eq!(input_cursor_at_end("a\nbc\nd", 80), (2, 1));
        // Narrow composer wraps and wide CJK chars occupy two cells.
        assert_eq!(input_cursor_at_end("abcde", 4), (1, 1));
        assert_eq!(input_cursor_at_end("abcd", 4), (0, 3));
        assert_eq!(input_cursor_at_end("🚀🚀", 80), (0, 4));
    }

    #[test]
    fn draw_pending_tool_and_branch() {
        let (mut app, mut agent) = fixture();
        app.git_branch = Some("main".into());
        let mut msg = UiMessage::tool_result("run_command", "{}", "", None);
        msg.pending = true;
        agent.push_ui_message(msg);
        let text = draw_text(&mut app, &agent, 80, 30);
        assert!(
            text.contains("myproj:main"),
            "branch header missing:\n{text}"
        );
        assert!(text.contains("running"), "pending row missing:\n{text}");
    }

    #[test]
    fn draw_file_diff_row_shows_counts() {
        let (mut app, mut agent) = fixture();
        agent.push_ui_message(UiMessage::tool_result(
            "write_file",
            "f.rs",
            "ok",
            Some(FileDiffUi {
                path: "f.rs".into(),
                unified: "+x".into(),
                lines_added: 4,
                lines_removed: 2,
                is_new_file: false,
            }),
        ));
        let text = draw_text(&mut app, &agent, 80, 24);
        assert!(text.contains("f.rs"), "diff path missing:\n{text}");
        assert!(text.contains("+4"), "add count missing:\n{text}");
    }

    #[test]
    fn status_bar_shows_deltas_and_skills() {
        let (mut app, mut agent) = fixture();
        agent.changed_files.insert("src/a.rs".into());
        agent.changed_files.insert("src/b.rs".into());
        agent.turn_skills = vec!["lean".into()];
        let text = draw_text(&mut app, &agent, 100, 24);
        assert!(
            text.contains("Δ src/a.rs, src/b.rs"),
            "files missing:\n{text}"
        );
        assert!(text.contains("$lean"), "skill missing:\n{text}");

        // Busy keeps the same indicators next to the progress label.
        app.set_busy();
        let busy = draw_text(&mut app, &agent, 100, 24);
        assert!(
            busy.contains("Δ") && busy.contains("$lean"),
            "busy:\n{busy}"
        );
    }

    #[test]
    fn painted_tool_header_shows_the_path_not_raw_json() {
        // Render-level pin for R5: the header row a user actually reads must
        // identify the call (`read_file src/x.rs`), not restate the arguments
        // JSON one row above the `arguments:` block.
        let (mut app, mut agent) = fixture();
        agent.push_ui_message(UiMessage::tool_result(
            "read_file",
            r#"{"path":"src/x.rs"}"#,
            "fn main() {}",
            None,
        ));
        let screen = draw_text(&mut app, &agent, 100, 20);
        assert!(
            screen.contains("read_file src/x.rs"),
            "header summary not semantic:\n{screen}"
        );
        assert!(
            !screen.contains(r#"{"path""#),
            "raw JSON still in the header:\n{screen}"
        );
    }

    #[test]
    fn context_gauge_is_printed_exactly_once_per_frame() {
        // Audit 2026-12-21: the header printed `~N ctx est (P%)` and the status
        // bar printed `~N ctx (P%)` in the same frame — one measurement, two
        // wordings. The header owns it; the status bar only picks it up when
        // the header is hidden.
        let (mut app, agent) = fixture();
        let big = draw_text(&mut app, &agent, 100, 24);
        assert_eq!(big.matches("ctx").count(), 1, "duplicated gauge:\n{big}");
        assert!(
            big.contains("ctx est"),
            "header must keep the full label:\n{big}"
        );

        // Header hidden (< 8 rows) but status still drawn (>= 6) → the gauge
        // moves to the status bar so this layout doesn't lose it. (Below 6
        // rows neither chrome row exists — nothing fits, unchanged behavior.)
        let small = draw_text(&mut app, &agent, 60, 7);
        assert!(
            !small.contains("freeloop"),
            "header expected hidden:\n{small}"
        );
        assert_eq!(small.matches("ctx").count(), 1, "gauge lost:\n{small}");
        assert!(
            !small.contains("ctx est"),
            "status uses the compact label:\n{small}"
        );
    }

    #[test]
    fn busy_progress_renders_in_exactly_one_place() {
        // The repeated-element audit in one assertion: with queued input and
        // streaming output, a busy frame used to print the spinner five times
        // and `⠋ streaming · 42 chars` three times verbatim (header, transcript
        // progress row, status bar), plus the queue count in the status label
        // as well as the input title.
        let (mut app, agent) = fixture();
        app.set_busy();
        app.status = "streaming".into();
        app.stream_chars = 42;
        app.queued
            .lock()
            .unwrap()
            .push_back(crate::agent::QueuedLine {
                text: "next".into(),
                pipeline: false,
            });
        let text = draw_text(&mut app, &agent, 110, 24);
        let spinners = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
            .iter()
            .map(|g| text.matches(g).count())
            .sum::<usize>();
        assert_eq!(spinners, 1, "one animation, not decoration:\n{text}");
        assert_eq!(
            text.matches("streaming").count(),
            1,
            "phase printed more than once:\n{text}"
        );
        assert_eq!(
            text.matches("42 chars").count(),
            1,
            "stream counter duplicated:\n{text}"
        );
        assert_eq!(
            text.matches("queued").count(),
            1,
            "queue count belongs to the input title only:\n{text}"
        );
        // The state word stays in the header, without the animation.
        assert!(text.contains("busy"), "header state word missing:\n{text}");
        assert!(
            text.contains("Esc or Ctrl+C stop"),
            "stop hint missing:\n{text}"
        );
    }

    #[test]
    fn status_bar_shows_error_text_over_hints() {
        // `set_error_status` flags the bar red — the message must render too,
        // not just recolor the hint text (previously style-only = invisible).
        let (mut app, agent) = fixture();
        app.set_error_status("api 500: blew up".into());
        let text = draw_text(&mut app, &agent, 100, 24);
        assert!(
            text.contains("api 500: blew up"),
            "error text missing:\n{text}"
        );
        assert!(text.contains("ctx"), "ctx indicator missing:\n{text}");
    }

    #[test]
    fn status_bar_shows_plan_indicator() {
        let (mut app, mut agent) = fixture();
        agent.set_read_only(true);
        let text = draw_text(&mut app, &agent, 100, 24);
        assert!(text.contains("plan"), "plan indicator missing:\n{text}");
    }

    #[test]
    fn status_bar_shows_live_model_filter_while_pick_pending() {
        let (mut app, agent) = fixture();
        app.model_choices = vec![
            (Provider::Kimi, "kimi-k2-0905-preview".into()),
            (Provider::Glm, "glm-4.6".into()),
            (Provider::Glm, "glm-4.5-air".into()),
        ];
        app.pending_model_pick = true;

        // Typed text narrows the list live, with the original pick numbers.
        app.input = "glm".into();
        let text = draw_text(&mut app, &agent, 120, 24);
        assert!(text.contains("2 glm-4.6"), "filter hint missing:\n{text}");
        assert!(text.contains("3 glm-4.5-air"), "{text}");

        // Empty input shows the pick affordance instead.
        app.input.clear();
        let text = draw_text(&mut app, &agent, 120, 24);
        assert!(text.contains("type a number or part of a name"), "{text}");

        // Without the pending pick the hint must not leak into normal typing.
        app.pending_model_pick = false;
        app.input = "4.5".into();
        let text = draw_text(&mut app, &agent, 120, 24);
        assert!(!text.contains("glm-4.5-air"), "{text}");
    }

    #[test]
    fn shell_stdout_code_block_is_painted_with_syntax_colors() {
        // Buffer-level pin for the reported gap: a fenced code block inside
        // `run_command` stdout rendered as flat body text. The unit tests above
        // assert the span styles; this asserts the terminal actually PAINTS
        // them (the "covered but wrong" class a style-only test can't catch).
        #[cfg(feature = "syntect")]
        {
            let (mut app, mut agent) = fixture();
            agent.push_ui_message(UiMessage::tool_result(
                "run_command",
                r#"{"command":"cat notes.md"}"#,
                "exit=0\n--- stdout ---\nsee this:\n```rust\nfn highlighted_fn() {}\n```\n",
                None,
            ));
            let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
            term.draw(|f| super::draw(f, &mut app, &agent)).unwrap();
            let buf = term.backend().buffer();
            let mut fn_color = None;
            for y in 0..40 {
                let row: String = (0..120)
                    .map(|x| buf.cell((x, y)).unwrap().symbol().to_string())
                    .collect();
                if let Some(col) = row.find("fn highlighted_fn") {
                    fn_color = buf.cell((col as u16, y)).unwrap().fg.into();
                    break;
                }
            }
            let fg = fn_color.expect("code line never painted");
            assert!(
                fg != ratatui::style::Color::Reset
                    && Some(fg) != Some(crate::tui::theme::active().text),
                "`fn` painted in the plain body color {fg:?} — no syntax highlight"
            );
        }
    }

    #[test]
    fn responsive_layout_adapts_to_terminal_width_and_height() {
        let (mut app, mut agent) = fixture();
        app.input = "🚀".repeat(80);
        agent.push_ui_message(UiMessage::with_role(
            UiRole::Assistant,
            String::from("# Plan\n\nHere is a table:\n\n| Feature | Status | Notes |\n|---|---|---|\n| narrow | 🚀 ok | 🚀🚀🚀🚀🚀🚀 |\n\n```rust\nlet x = 1;\n```\n\n---\n"),
        ));

        for (w, h) in [
            (10u16, 3u16),
            (24, 6),
            (40, 10),
            (60, 18),
            (80, 24),
            (120, 40),
            (200, 60),
        ] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| super::draw(f, &mut app, &agent)).unwrap();
            let buf = term.backend().buffer();
            // Every drawn cell stays inside the buffer and no line overflows
            // horizontally with wrapped wide graphemes.
            for y in 0..h {
                for x in 0..w {
                    let sym = buf.cell((x, y)).unwrap().symbol();
                    assert!(
                        crate::tui::text_width::display_width(sym) <= 2,
                        "invalid cell at {x},{y} on {w}x{h}: {sym:?}"
                    );
                }
            }
        }

        // Live resize on one terminal: re-wraps cleanly and restores full header/status.
        use ratatui::layout::Rect;
        let mut term = Terminal::new(TestBackend::new(200, 50)).unwrap();
        term.draw(|f| super::draw(f, &mut app, &agent)).unwrap();
        term.resize(Rect::new(0, 0, 36, 8)).unwrap();
        term.draw(|f| super::draw(f, &mut app, &agent)).unwrap();
        let small = buffer_text(&term);
        assert!(
            small.contains("freeloop"),
            "compact header missing:\n{small}"
        );
        term.resize(Rect::new(0, 0, 140, 45)).unwrap();
        term.draw(|f| super::draw(f, &mut app, &agent)).unwrap();
        let large = buffer_text(&term);
        assert!(
            large.contains("path: /tmp/myproj"),
            "full header missing:\n{large}"
        );
        assert!(large.contains("ctx"), "status ctx missing:\n{large}");
    }
}
