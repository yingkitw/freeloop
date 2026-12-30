use std::sync::Arc;

use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use tokio::sync::{mpsc, watch};

use crate::agent::Agent;
use crate::session;
use crate::skills::tab_complete_skill;
use crate::tui::mentions::tab_complete_mention;
use crate::tui::slash::{SlashAction, is_slash_input, run_slash, tab_complete};
use crate::tui::{App, RunState};

use super::events::request_interrupt;

/// Whole-line keywords typed while `Busy` cancel the turn instead of queueing.
const INTERRUPT_KEYWORDS: &[&str] = &["stop", "wait", "halt"];

pub(crate) fn is_interrupt_keyword(trimmed: &str) -> bool {
    INTERRUPT_KEYWORDS.contains(&trimmed.to_ascii_lowercase().as_str())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputAction {
    Continue,
    /// `/editor` — suspend the TUI and open `$EDITOR` for the prompt.
    Editor,
    Quit,
}

/// Send a submitted line: run slash commands locally, otherwise start an agent turn.
pub(crate) fn submit_line(
    line: String,
    agent: &Arc<tokio::sync::Mutex<Agent>>,
    app: &mut App,
    kick_tx: &mpsc::UnboundedSender<String>,
) -> Result<InputAction> {
    if line.trim().is_empty() {
        return Ok(InputAction::Continue);
    }
    // `/model` list is up — a bare number is a pick, a name substring picks
    // the first match (type-to-filter), anything else clears the pending
    // state and runs normally (the abort path).
    let mut line = line;
    if app.pending_model_pick {
        app.pending_model_pick = false;
        let trimmed = line.trim().to_string();
        if trimmed.parse::<usize>().is_ok() {
            line = format!("/model {trimmed}");
        } else if let Some(&i) =
            crate::tui::slash::model_filter_matches(&trimmed, &app.model_choices).first()
        {
            line = format!("/model {}", i + 1);
        }
    }
    if let Some(cmd) = line.trim_start().strip_prefix('!') {
        return bang_command(cmd.trim(), agent, app);
    }
    if is_slash_input(&line) {
        let mut guard = agent.blocking_lock();
        let was_clear = line.trim() == "/clear";
        let action = run_slash(&line, &mut guard, app);
        return Ok(match action {
            SlashAction::Handled => {
                if !was_clear {
                    let _ = session::save(&guard, app.workdir());
                }
                drop(guard);
                app.scroll_to_bottom();
                InputAction::Continue
            }
            SlashAction::Quit => InputAction::Quit,
            SlashAction::Editor => InputAction::Editor,
            SlashAction::Prompt(prompt) => {
                drop(guard);
                // History recalls the typed `/name args`, not the expanded body.
                return kick_turn(prompt, &line, agent, app, kick_tx);
            }
            SlashAction::ReadOnlyPrompt(prompt) => {
                agent.blocking_lock().arm_read_only_turn();
                drop(guard);
                return kick_turn(prompt, &line, agent, app, kick_tx);
            }
        });
    }
    kick_turn(line.clone(), &line, agent, app, kick_tx)
}

/// `!cmd` — run a shell command locally without spending a model turn. The
/// user typed the command, so the allowlist is bypassed (`bypass_allowlist`);
/// the deny list and `[sandbox]` wrap still apply inside `run_command`. Runs
/// on a blocking thread so the TUI stays responsive; output lands as a
/// `[sys]` row via `AgentEvent::ShellDone`.
fn bang_command(
    cmd: &str,
    agent: &Arc<tokio::sync::Mutex<Agent>>,
    app: &mut App,
) -> Result<InputAction> {
    let (policy, workdir) = {
        let mut guard = agent.blocking_lock();
        if cmd.is_empty() {
            guard.push_system("usage: !<command> — run a shell command locally");
            return Ok(InputAction::Continue);
        }
        guard.push_system(format!("$ {cmd}"));
        (guard.shell_policy.clone(), guard.workdir.clone())
    };
    app.composer.commit(format!("!{cmd}"));
    let cmd = cmd.to_string();
    let run = move || {
        crate::tools::shell::run_command_session(
            &workdir,
            crate::tools::shell::RunCommandArgs {
                command: cmd,
                timeout_secs: None,
            },
            &policy,
            true,
            None,
        )
        .unwrap_or_else(|e| e.to_string())
    };
    if let (Some(rt), Some(tx)) = (&app.rt, &app.ev_tx) {
        let tx = tx.clone();
        rt.spawn(async move {
            let out = tokio::task::spawn_blocking(run)
                .await
                .unwrap_or_else(|e| e.to_string());
            let _ = tx.send(crate::tui::app::AgentEvent::ShellDone(out));
        });
    } else {
        let out = run();
        agent.blocking_lock().push_system(out);
    }
    Ok(InputAction::Continue)
}

/// Shared send path: config reload, skill/trigger refresh, busy state, kick.
fn kick_turn(
    text: String,
    history: &str,
    agent: &Arc<tokio::sync::Mutex<Agent>>,
    app: &mut App,
    kick_tx: &mpsc::UnboundedSender<String>,
) -> Result<InputAction> {
    app.maybe_reload_shell(agent);
    {
        let mut guard = agent.blocking_lock();
        app.refresh_skill_catalog(&mut guard);
        if let Some(hint) = crate::skills::trigger_hint(&text, &app.skill_catalog) {
            guard.push_system(hint);
        }
    }
    app.composer.commit(history.to_string());
    app.set_busy();
    let _ = kick_tx.send(text);
    Ok(InputAction::Continue)
}

pub(crate) fn handle_crossterm_event(
    event: Event,
    agent: &Arc<tokio::sync::Mutex<Agent>>,
    app: &mut App,
    cancel_tx: &watch::Sender<bool>,
    kick_tx: &mpsc::UnboundedSender<String>,
) -> Result<InputAction> {
    match event {
        Event::Key(key) => handle_key(key, agent, app, cancel_tx, kick_tx),
        Event::Paste(text) => {
            app.insert_text(&text);
            Ok(InputAction::Continue)
        }
        Event::Mouse(mouse) => {
            match mouse.kind {
                MouseEventKind::ScrollUp => app.scroll_up(3),
                MouseEventKind::ScrollDown => app.scroll_down(3),
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(idx) = app.tool_msg_at_transcript_click(mouse.column, mouse.row) {
                        app.toggle_row_expand(idx);
                    }
                }
                _ => {}
            }
            Ok(InputAction::Continue)
        }
        Event::Resize(_, _) => {
            // Ratatui's `draw` autoresizes the backend buffer, but the
            // width-keyed transcript cache and viewport clamp must be
            // invalidated immediately on SIGWINCH so wrapped lines, cursor
            // position, and mouse hit-spans recompute on the next frame.
            app.transcript_cache = None;
            app.expand_hit_spans.clear();
            app.focus_expandable_idx = None;
            Ok(InputAction::Continue)
        }
        _ => Ok(InputAction::Continue),
    }
}

fn handle_key(
    key: KeyEvent,
    agent: &Arc<tokio::sync::Mutex<Agent>>,
    app: &mut App,
    cancel_tx: &watch::Sender<bool>,
    kick_tx: &mpsc::UnboundedSender<String>,
) -> Result<InputAction> {
    if app.pending_approval.is_some() {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                app.resolve_approval(true);
                app.status.clear();
            }
            // `n` denies this batch and lets the turn adapt; Esc and the
            // interrupt chords stop the whole run. The busy hint promises
            // "Esc or Ctrl+C stop" in every busy state — the modal must not
            // swallow it (a denied command just re-prompts on the model's
            // next attempt, so Esc-without-interrupt could never stop it).
            KeyCode::Esc => {
                app.resolve_approval(false);
                app.status.clear();
                request_interrupt(cancel_tx);
            }
            KeyCode::Char('c') | KeyCode::Char('q')
                if key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                app.resolve_approval(false);
                app.status.clear();
                request_interrupt(cancel_tx);
            }
            KeyCode::Char('n') | KeyCode::Char('N') => {
                app.resolve_approval(false);
                app.status.clear();
            }
            _ => {}
        }
        return Ok(InputAction::Continue);
    }

    if app.pending_write_approval.is_some() {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                app.resolve_write_approval(crate::tui::WriteVerdict::Once);
                app.status.clear();
            }
            KeyCode::Char('a') | KeyCode::Char('A') => {
                app.resolve_write_approval(crate::tui::WriteVerdict::Always);
                app.status.clear();
            }
            // Same contract as the shell prompt: `n` denies this batch, Esc /
            // Ctrl+C / Ctrl+Q stop the run.
            KeyCode::Esc => {
                app.resolve_write_approval(crate::tui::WriteVerdict::Denied);
                app.status.clear();
                request_interrupt(cancel_tx);
            }
            KeyCode::Char('c') | KeyCode::Char('q')
                if key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                app.resolve_write_approval(crate::tui::WriteVerdict::Denied);
                app.status.clear();
                request_interrupt(cancel_tx);
            }
            KeyCode::Char('n') | KeyCode::Char('N') => {
                app.resolve_write_approval(crate::tui::WriteVerdict::Denied);
                app.status.clear();
            }
            _ => {}
        }
        return Ok(InputAction::Continue);
    }

    // `ask_user` pending — the composer is the answer field; Enter sends the
    // reply to the model (an empty line declines: "(user declined to
    // answer)"), Esc stops the run, Ctrl+C/Ctrl+Q stop it too. Other keys
    // edit normally.
    if app.pending_ask.is_some() {
        match key.code {
            KeyCode::Char('c') | KeyCode::Char('q')
                if key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                app.resolve_ask(String::new());
                app.status.clear();
                request_interrupt(cancel_tx);
            }
            KeyCode::Enter => {
                let line = app.take_input();
                app.composer.cancel_browse();
                app.resolve_ask(line);
                app.status.clear();
            }
            KeyCode::Esc => {
                app.resolve_ask(String::new());
                app.status.clear();
                request_interrupt(cancel_tx);
            }
            KeyCode::Char(c) => app.push_char(c),
            KeyCode::Backspace => app.backspace(),
            _ => {}
        }
        return Ok(InputAction::Continue);
    }

    match key.code {
        KeyCode::Char('c') | KeyCode::Char('q')
            if key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            if app.state == RunState::Busy {
                request_interrupt(cancel_tx);
            } else {
                return Ok(InputAction::Quit);
            }
        }
        KeyCode::Char('q') if app.state == RunState::Ready && app.input.is_empty() => {
            return Ok(InputAction::Quit);
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.clear_input();
        }
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
            app.push_char('\n');
        }
        KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.push_char('\n');
        }
        KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            if let Some(prev) = app.composer.recall_older(&app.input) {
                app.input = prev;
            }
        }
        KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            if let Some(next) = app.composer.recall_newer() {
                app.input = next;
            }
        }
        KeyCode::Enter if app.state == RunState::Busy => {
            let line = app.take_input();
            app.composer.cancel_browse();
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return Ok(InputAction::Continue);
            }
            if is_interrupt_keyword(trimmed) {
                request_interrupt(cancel_tx);
                return Ok(InputAction::Continue);
            }
            // `+ text` pipelines: the line waits for this task to complete
            // and only then sends — no steering injection mid-run. Plain
            // lines steer at the next tool-step boundary (unchanged).
            let pipeline = trimmed.starts_with("+ ") || trimmed == "+";
            let text: String = if pipeline {
                let body = trimmed.strip_prefix('+').unwrap().trim();
                if body.is_empty() {
                    agent.blocking_lock().push_system(
                        "usage: + <message> — pipelined; plain text steers at the next step",
                    );
                    return Ok(InputAction::Continue);
                }
                body.to_string()
            } else {
                trimmed.to_string()
            };
            app.composer.commit(line.clone());
            let n = {
                let mut q = app.queued.lock().unwrap();
                q.push_back(if pipeline {
                    crate::agent::QueuedLine::pipeline(text)
                } else {
                    crate::agent::QueuedLine::steer(text)
                });
                q.len()
            };
            let note = if pipeline {
                format!("pipelined ({n}) — sends when this task completes")
            } else {
                format!("queued ({n}) — steers at the next step; type \"stop\" to interrupt")
            };
            agent.blocking_lock().push_system(note);
        }
        KeyCode::Enter if app.state == RunState::Ready => {
            let line = app.take_input();
            app.composer.cancel_browse();
            return submit_line(line, agent, app, kick_tx);
        }
        // Ctrl+O toggles the focused tool block (plain `o` must type — it
        // collides with the first letter of a message when input is empty).
        KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            if let Some(idx) = app.focus_expandable_idx {
                app.toggle_row_expand(idx);
            }
        }
        KeyCode::Char(c) => app.push_char(c),
        KeyCode::Backspace => app.backspace(),
        KeyCode::Tab => {
            let wd = app.workdir();
            if let Some(completed) = tab_complete_mention(&app.input, wd) {
                app.input = completed;
            } else if let Some(completed) = tab_complete_skill(&app.input, &app.skill_catalog) {
                app.input = completed;
            } else if let Some(completed) = tab_complete(&app.input, &app.commands) {
                app.input = completed;
            }
        }
        KeyCode::Esc => {
            if app.state == RunState::Busy {
                request_interrupt(cancel_tx);
            } else {
                app.composer.cancel_browse();
                app.clear_input();
            }
        }
        KeyCode::Up if app.input.is_empty() => app.scroll_up(1),
        KeyCode::Down if app.input.is_empty() => app.scroll_down(1),
        KeyCode::PageUp if app.input.is_empty() => app.scroll_page_up(),
        KeyCode::PageDown if app.input.is_empty() => app.scroll_page_down(),
        KeyCode::Home if app.input.is_empty() => app.scroll_to_top(),
        KeyCode::End if app.input.is_empty() => app.scroll_to_bottom(),
        _ => {}
    }
    Ok(InputAction::Continue)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::config::{AppConfig, Provider};
    use crate::provider::LlmClient;
    use crate::tools::ShellPolicy;

    fn test_agent() -> Arc<tokio::sync::Mutex<Agent>> {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        Arc::new(tokio::sync::Mutex::new(Agent::new(
            client,
            Arc::from(std::path::Path::new(".")),
            ShellPolicy::default(),
        )))
    }

    fn test_app() -> App {
        App::new(AppConfig::test())
    }

    #[test]
    fn interrupt_keywords_match_whole_line() {
        for kw in ["stop", "wait", "halt", "STOP", "Wait"] {
            assert!(is_interrupt_keyword(kw), "{kw}");
        }
        for kw in ["stop now", "unstop", "stopped", ""] {
            assert!(!is_interrupt_keyword(kw), "{kw}");
        }
    }

    #[test]
    fn busy_enter_queues_message() {
        let agent = test_agent();
        let mut app = test_app();
        app.set_busy();
        app.input = "follow up".into();
        let (cancel_tx, _rx) = watch::channel(false);
        let (kick_tx, mut kick_rx) = mpsc::unbounded_channel::<String>();

        let action = handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &agent,
            &mut app,
            &cancel_tx,
            &kick_tx,
        )
        .unwrap();

        assert_eq!(action, InputAction::Continue);
        assert_eq!(app.queued.lock().unwrap().len(), 1);
        assert_eq!(app.queued.lock().unwrap()[0].text, "follow up");
        assert!(app.input.is_empty());
        assert!(kick_rx.try_recv().is_err());
    }

    #[test]
    fn plus_prefix_pipelines_instead_of_steering() {
        // `+ text` while busy: the line waits for the task to complete
        // (no steering injection); the marker is stripped at push time and
        // the pipelined note differs from the steering one.
        let agent = test_agent();
        let mut app = test_app();
        app.set_busy();
        app.input = "+ follow up after".into();
        let (cancel_tx, _rx) = watch::channel(false);
        let (kick_tx, _kick) = mpsc::unbounded_channel::<String>();

        let action = handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &agent,
            &mut app,
            &cancel_tx,
            &kick_tx,
        )
        .unwrap();

        assert_eq!(action, InputAction::Continue);
        let q = app.queued.lock().unwrap();
        assert_eq!(q.len(), 1);
        let line = &q[0];
        assert!(line.pipeline, "`+` prefix must pipeline, not steer");
        assert_eq!(line.text, "follow up after", "marker stripped");
        // The pipelined note reached the transcript (not the steering note).
        assert!(
            agent
                .blocking_lock()
                .ui_messages()
                .iter()
                .any(|m| m.content.contains("pipelined (1)"))
        );
    }

    #[test]
    fn busy_enter_stop_interrupts() {
        let agent = test_agent();
        let mut app = test_app();
        app.set_busy();
        app.input = " stop ".into();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (kick_tx, _kick_rx) = mpsc::unbounded_channel::<String>();

        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &agent,
            &mut app,
            &cancel_tx,
            &kick_tx,
        )
        .unwrap();

        assert!(*cancel_rx.borrow());
        assert!(app.queued.lock().unwrap().is_empty());
    }

    #[test]
    fn busy_typing_edits_composer() {
        let agent = test_agent();
        let mut app = test_app();
        app.set_busy();
        let (cancel_tx, _rx) = watch::channel(false);
        let (kick_tx, _kick_rx) = mpsc::unbounded_channel::<String>();

        for c in "hi".chars() {
            handle_key(
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                &agent,
                &mut app,
                &cancel_tx,
                &kick_tx,
            )
            .unwrap();
        }
        assert_eq!(app.input, "hi");
        handle_key(
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            &agent,
            &mut app,
            &cancel_tx,
            &kick_tx,
        )
        .unwrap();
        assert_eq!(app.input, "h");
    }

    #[test]
    fn ready_enter_sends_via_kick() {
        let agent = test_agent();
        let mut app = test_app();
        app.input = "do the thing".into();
        let (cancel_tx, _rx) = watch::channel(false);
        let (kick_tx, mut kick_rx) = mpsc::unbounded_channel::<String>();

        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &agent,
            &mut app,
            &cancel_tx,
            &kick_tx,
        )
        .unwrap();

        assert_eq!(kick_rx.try_recv().unwrap(), "do the thing");
        assert_eq!(app.state, crate::tui::RunState::Busy);
    }

    fn harness() -> (
        Arc<tokio::sync::Mutex<Agent>>,
        App,
        watch::Sender<bool>,
        mpsc::UnboundedSender<String>,
    ) {
        let (cancel_tx, _rx) = watch::channel(false);
        let (kick_tx, _kr) = mpsc::unbounded_channel();
        (test_agent(), test_app(), cancel_tx, kick_tx)
    }

    fn press(
        app: &mut App,
        agent: &Arc<tokio::sync::Mutex<Agent>>,
        cancel_tx: &watch::Sender<bool>,
        kick_tx: &mpsc::UnboundedSender<String>,
        code: KeyCode,
        mods: KeyModifiers,
    ) -> InputAction {
        handle_key(KeyEvent::new(code, mods), agent, app, cancel_tx, kick_tx).unwrap()
    }

    #[test]
    fn write_approval_keys_resolve_verdicts() {
        // `n` denies the batch but keeps the turn alive; Esc (and the
        // interrupt chords) deny AND trip the cancel token — "Esc stops"
        // holds in every busy state, modal or not. The receiver must stay
        // alive or `watch` drops the send (the real TUI holds one in the
        // background turn task).
        for (code, mods, want, stops) in [
            (
                KeyCode::Char('y'),
                KeyModifiers::NONE,
                crate::tui::WriteVerdict::Once,
                false,
            ),
            (
                KeyCode::Char('a'),
                KeyModifiers::NONE,
                crate::tui::WriteVerdict::Always,
                false,
            ),
            (
                KeyCode::Char('n'),
                KeyModifiers::NONE,
                crate::tui::WriteVerdict::Denied,
                false,
            ),
            (
                KeyCode::Esc,
                KeyModifiers::NONE,
                crate::tui::WriteVerdict::Denied,
                true,
            ),
            (
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
                crate::tui::WriteVerdict::Denied,
                true,
            ),
        ] {
            let (agent, mut app, _cancel_tx, kick_tx) = harness();
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let (tx, rx) = tokio::sync::oneshot::channel();
            app.pending_write_approval = Some(crate::tui::WriteApproval {
                previews: vec![crate::tools::WritePreview {
                    label: "write_file a.rs".into(),
                    content: None,
                }],
                reply: tx,
            });
            press(&mut app, &agent, &cancel_tx, &kick_tx, code, mods);
            assert_eq!(rx.blocking_recv().unwrap(), want);
            assert!(app.pending_write_approval.is_none());
            assert_eq!(
                *cancel_rx.borrow(),
                stops,
                "cancel token must {} for {code:?}",
                if stops { "trip" } else { "stay clear" }
            );
        }
    }

    #[test]
    fn approval_yes_no_and_esc_resolve() {
        // Same split as the write gate: y approves, n denies without
        // stopping, Esc stops the run (deny + interrupt).
        for (code, want, stops) in [
            (KeyCode::Char('y'), true, false),
            (KeyCode::Char('n'), false, false),
            (KeyCode::Esc, false, true),
        ] {
            let (agent, mut app, _cancel_tx, kick_tx) = harness();
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let (tx, rx) = tokio::sync::oneshot::channel();
            app.pending_approval = Some(crate::tui::CommandApproval {
                commands: vec!["rm x".into()],
                reply: tx,
            });
            app.input = "ignored".into();

            press(
                &mut app,
                &agent,
                &cancel_tx,
                &kick_tx,
                code,
                KeyModifiers::NONE,
            );

            assert_eq!(rx.blocking_recv().unwrap(), want);
            assert!(app.pending_approval.is_none());
            // Keys are swallowed while the prompt is up — no text typed.
            assert_eq!(app.input, "ignored");
            assert_eq!(*cancel_rx.borrow(), stops, "cancel state for {code:?}");
        }
    }

    #[test]
    fn approval_interrupt_chords_stop_the_run() {
        // Ctrl+C / Ctrl+Q were swallowed outright while an approval prompt
        // was up — no key could stop the turn. They now deny + interrupt.
        for code in [KeyCode::Char('c'), KeyCode::Char('q')] {
            let (agent, mut app, _cancel_tx, kick_tx) = harness();
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let (tx, rx) = tokio::sync::oneshot::channel();
            app.pending_approval = Some(crate::tui::CommandApproval {
                commands: vec!["rm x".into()],
                reply: tx,
            });
            press(
                &mut app,
                &agent,
                &cancel_tx,
                &kick_tx,
                code,
                KeyModifiers::CONTROL,
            );
            assert!(!rx.blocking_recv().unwrap(), "chord denies the batch");
            assert!(*cancel_rx.borrow(), "chord must trip the interrupt token");
        }
    }

    #[test]
    fn ask_esc_stops_but_enter_declines() {
        let (agent, mut app, _cancel_tx, kick_tx) = harness();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.pending_ask = Some(crate::tui::AskUserRequest {
            question: "which file?".into(),
            reply: tx,
        });
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Esc,
            KeyModifiers::NONE,
        );
        assert_eq!(rx.blocking_recv().unwrap(), "(user declined to answer)");
        assert!(*cancel_rx.borrow(), "Esc in ask stops the run");

        // Declining WITHOUT stopping stays reachable: Enter on an empty
        // composer submits the empty answer.
        let (agent2, mut app2, _cancel_tx2, kick_tx2) = harness();
        let (cancel_tx2, cancel_rx2) = watch::channel(false);
        let (tx2, rx2) = tokio::sync::oneshot::channel();
        app2.pending_ask = Some(crate::tui::AskUserRequest {
            question: "which file?".into(),
            reply: tx2,
        });
        press(
            &mut app2,
            &agent2,
            &cancel_tx2,
            &kick_tx2,
            KeyCode::Enter,
            KeyModifiers::NONE,
        );
        assert_eq!(rx2.blocking_recv().unwrap(), "(user declined to answer)");
        assert!(!*cancel_rx2.borrow(), "Enter-decline must not stop the run");
    }

    #[test]
    fn ctrl_quit_and_plain_q() {
        let (agent, mut app, cancel_tx, kick_tx) = harness();
        // Ready: Ctrl+Q exits.
        assert_eq!(
            press(
                &mut app,
                &agent,
                &cancel_tx,
                &kick_tx,
                KeyCode::Char('q'),
                KeyModifiers::CONTROL
            ),
            InputAction::Quit
        );
        // Ready + empty input: bare `q` exits.
        assert_eq!(
            press(
                &mut app,
                &agent,
                &cancel_tx,
                &kick_tx,
                KeyCode::Char('q'),
                KeyModifiers::NONE
            ),
            InputAction::Quit
        );
        // Busy: Ctrl+Q interrupts instead of quitting.
        app.set_busy();
        let (cancel_tx2, cancel_rx2) = watch::channel(false);
        assert_eq!(
            press(
                &mut app,
                &agent,
                &cancel_tx2,
                &kick_tx,
                KeyCode::Char('c'),
                KeyModifiers::CONTROL
            ),
            InputAction::Continue
        );
        assert!(*cancel_rx2.borrow());
    }

    #[test]
    fn q_types_into_nonempty_input() {
        let (agent, mut app, cancel_tx, kick_tx) = harness();
        app.input = "a".into();
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Char('q'),
            KeyModifiers::NONE,
        );
        assert_eq!(app.input, "aq");
    }

    #[test]
    fn edit_keys_and_newline_variants() {
        let (agent, mut app, cancel_tx, kick_tx) = harness();
        app.input = "abc".into();
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
        );
        assert!(app.input.is_empty());
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Enter,
            KeyModifiers::SHIFT,
        );
        assert_eq!(app.input, "\n");
        app.clear_input();
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Char('j'),
            KeyModifiers::CONTROL,
        );
        assert_eq!(app.input, "\n");
    }

    #[test]
    fn ctrl_p_n_recall_history() {
        let (agent, mut app, cancel_tx, kick_tx) = harness();
        app.composer.commit("first".into());
        app.composer.commit("second".into());
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Char('p'),
            KeyModifiers::CONTROL,
        );
        assert_eq!(app.input, "second");
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Char('p'),
            KeyModifiers::CONTROL,
        );
        assert_eq!(app.input, "first");
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Char('n'),
            KeyModifiers::CONTROL,
        );
        assert_eq!(app.input, "second");
    }

    #[test]
    fn ctrl_o_toggles_focused_tool_expand() {
        let (agent, mut app, cancel_tx, kick_tx) = harness();
        app.focus_expandable_idx = Some(3);
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Char('o'),
            KeyModifiers::CONTROL,
        );
        assert!(app.expanded_rows.contains(&3));
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Char('o'),
            KeyModifiers::CONTROL,
        );
        assert!(!app.expanded_rows.contains(&3));
        // Plain 'o' types normally even with no input text (regression: it
        // used to be swallowed by the empty-input expand binding).
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Char('o'),
            KeyModifiers::NONE,
        );
        assert_eq!(app.input, "o");
        app.clear_input();
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Char('o'),
            KeyModifiers::CONTROL,
        );
        assert!(app.expanded_rows.contains(&3));
    }

    #[test]
    fn esc_interrupts_busy_and_clears_when_ready() {
        let (agent, mut app, _cancel_tx, kick_tx) = harness();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        app.set_busy();
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Esc,
            KeyModifiers::NONE,
        );
        assert!(*cancel_rx.borrow());

        let mut app2 = test_app();
        app2.input = "draft".into();
        press(
            &mut app2,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Esc,
            KeyModifiers::NONE,
        );
        assert!(app2.input.is_empty());
    }

    #[test]
    fn scroll_keys_move_viewport() {
        // `scroll` is distance-from-bottom: Up grows it, Down shrinks it,
        // Home pins top (u16::MAX, clamped at draw), End pins bottom (0).
        let (agent, mut app, cancel_tx, kick_tx) = harness();
        app.scroll = 10;
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Up,
            KeyModifiers::NONE,
        );
        assert_eq!(app.scroll, 11);
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Down,
            KeyModifiers::NONE,
        );
        assert_eq!(app.scroll, 10);
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Home,
            KeyModifiers::NONE,
        );
        assert_eq!(app.scroll, u16::MAX);
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::End,
            KeyModifiers::NONE,
        );
        assert_eq!(app.scroll, 0);
    }

    #[test]
    fn paste_inserts_and_mouse_scrolls() {
        let (agent, mut app, cancel_tx, kick_tx) = harness();
        handle_crossterm_event(
            Event::Paste("pasted".into()),
            &agent,
            &mut app,
            &cancel_tx,
            &kick_tx,
        )
        .unwrap();
        assert_eq!(app.input, "pasted");

        app.scroll = 5;
        let mouse = |kind| crossterm::event::MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        handle_crossterm_event(
            Event::Mouse(mouse(MouseEventKind::ScrollUp)),
            &agent,
            &mut app,
            &cancel_tx,
            &kick_tx,
        )
        .unwrap();
        assert_eq!(app.scroll, 8);
    }

    #[test]
    fn submit_line_empty_slash_and_quit() {
        let (agent, mut app, cancel_tx, kick_tx) = harness();
        let _ = cancel_tx;
        assert_eq!(
            submit_line("   ".into(), &agent, &mut app, &kick_tx).unwrap(),
            InputAction::Continue
        );
        assert_eq!(
            submit_line("/quit".into(), &agent, &mut app, &kick_tx).unwrap(),
            InputAction::Quit
        );
        assert_eq!(
            submit_line("/editor".into(), &agent, &mut app, &kick_tx).unwrap(),
            InputAction::Editor
        );
    }

    #[test]
    fn tab_completes_slash_prefix() {
        let (agent, mut app, cancel_tx, kick_tx) = harness();
        app.input = "/sta".into();
        press(
            &mut app,
            &agent,
            &cancel_tx,
            &kick_tx,
            KeyCode::Tab,
            KeyModifiers::NONE,
        );
        assert_eq!(app.input, "/status");
    }

    #[test]
    fn project_command_kicks_expanded_prompt() {
        // run_slash rescans `.claude/commands/` from the workdir on each
        // unknown `/name` — the command file must exist on disk.
        let dir = std::env::temp_dir().join(format!("freeloop-pcmd-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".claude/commands")).unwrap();
        std::fs::write(dir.join(".claude/commands/audit.md"), "Audit the diff.").unwrap();

        let agent = test_agent();
        let mut app = test_app();
        app.config.workdir = dir.clone();
        let (kick_tx, mut kick_rx) = mpsc::unbounded_channel::<String>();

        let action = submit_line("/audit src/lib.rs".into(), &agent, &mut app, &kick_tx).unwrap();

        assert_eq!(action, InputAction::Continue);
        // Model gets the expanded body; composer history keeps the typed line.
        assert_eq!(kick_rx.try_recv().unwrap(), "Audit the diff.\n\nsrc/lib.rs");
        assert_eq!(app.state, RunState::Busy);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bang_runs_locally_without_kicking_turn() {
        // Test harness has no rt/ev_tx → bang_command runs inline.
        let agent = test_agent();
        let mut app = test_app();
        let (kick_tx, mut kick_rx) = mpsc::unbounded_channel::<String>();

        let action = submit_line("!echo hi".into(), &agent, &mut app, &kick_tx).unwrap();

        assert_eq!(action, InputAction::Continue);
        assert!(
            kick_rx.try_recv().is_err(),
            "bang must not start a model turn"
        );
        let guard = agent.blocking_lock();
        let text = guard
            .ui_messages()
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("$ echo hi"), "{text}");
        assert!(text.contains("hi") && text.contains("exit=0"), "{text}");
        drop(guard);
        assert_eq!(app.state, RunState::Ready, "bang never sets Busy");
    }

    #[test]
    fn bare_number_picks_listed_model() {
        let agent = test_agent();
        let mut app = test_app();
        app.model_choices = vec![
            (Provider::Kimi, "kimi-a".into()),
            (Provider::Kimi, "kimi-b".into()),
            (Provider::Kimi, "kimi-picked".into()),
        ];
        app.pending_model_pick = true;
        let (kick_tx, _kick_rx) = mpsc::unbounded_channel::<String>();

        let action = submit_line("3".into(), &agent, &mut app, &kick_tx).unwrap();

        assert_eq!(action, InputAction::Continue);
        assert_eq!(app.config.model, "kimi-picked");
        assert!(!app.pending_model_pick, "pick consumes the pending state");
    }

    #[test]
    fn non_number_clears_pending_pick() {
        let agent = test_agent();
        let mut app = test_app();
        app.model_choices = vec![(Provider::Kimi, "kimi-a".into())];
        app.pending_model_pick = true;
        let (kick_tx, mut kick_rx) = mpsc::unbounded_channel::<String>();

        submit_line("fix bug 7".into(), &agent, &mut app, &kick_tx).unwrap();

        assert!(!app.pending_model_pick);
        assert_eq!(kick_rx.try_recv().unwrap(), "fix bug 7");
    }

    #[test]
    fn model_name_filter_picks_first_match() {
        let agent = test_agent();
        let mut app = test_app();
        app.model_choices = vec![
            (Provider::Kimi, "kimi-a".into()),
            (Provider::Kimi, "kimi-picked".into()),
            (Provider::Kimi, "kimi-plus".into()),
        ];
        app.pending_model_pick = true;
        let (kick_tx, _kick_rx) = mpsc::unbounded_channel::<String>();

        // "kimi-p" matches #2 and #3 — first listed wins; consumed one-shot.
        let action = submit_line("kimi-p".into(), &agent, &mut app, &kick_tx).unwrap();

        assert_eq!(action, InputAction::Continue);
        assert_eq!(app.config.model, "kimi-picked");
        assert!(!app.pending_model_pick);
    }

    #[test]
    fn model_filter_pick_is_case_insensitive() {
        let agent = test_agent();
        let mut app = test_app();
        app.model_choices = vec![(Provider::Kimi, "kimi-a".into())];
        app.pending_model_pick = true;
        let (kick_tx, _kick_rx) = mpsc::unbounded_channel::<String>();

        // Uppercase input matches the lowercase id (same-provider choice —
        // cross-provider switches depend on ambient keys and skip in CI).
        submit_line("KIMI-A".into(), &agent, &mut app, &kick_tx).unwrap();

        assert_eq!(app.config.model, "kimi-a");
    }

    #[test]
    fn bang_still_applies_deny_list() {
        // User-typed commands bypass the allowlist but NOT the deny list —
        // a typo'd `rm -rf ~` is just as destructive from a `!`.
        let agent = test_agent();
        let mut app = test_app();
        let (kick_tx, mut kick_rx) = mpsc::unbounded_channel::<String>();

        submit_line("!rm -rf ~".into(), &agent, &mut app, &kick_tx).unwrap();

        assert!(kick_rx.try_recv().is_err());
        let guard = agent.blocking_lock();
        let text = guard
            .ui_messages()
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("denied"), "{text}");
    }

    #[test]
    fn bare_bang_shows_usage() {
        let agent = test_agent();
        let mut app = test_app();
        let (kick_tx, mut kick_rx) = mpsc::unbounded_channel::<String>();

        submit_line("!".into(), &agent, &mut app, &kick_tx).unwrap();

        assert!(kick_rx.try_recv().is_err());
        let guard = agent.blocking_lock();
        let text = guard
            .ui_messages()
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("usage: !"), "{text}");
    }
}
