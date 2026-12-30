use std::sync::Arc;

use tokio::sync::watch;

use crate::agent::Agent;
use crate::session;
use crate::tui::{AgentEvent, App};

/// Busy-state transition for live token streaming (pure aside from scroll
/// side effects). `live_phase` is derived from the agent's last UI row under
/// the same lock the caller already takes: `Some("thinking…")` while reasoning
/// streams, `Some("streaming")` while assistant content does, `None` when
/// nothing is streaming (tool running, model not yet responding) — `None`
/// preserves the phase a Progress event set instead of guessing. The stale
/// assistant count is hidden during the thinking phase: the live `[think]`
/// row's `⋯ +N chars` marker is the single volume carrier there.
pub(crate) fn apply_stream_refresh(
    app: &mut App,
    stream_chars: usize,
    live_phase: Option<&'static str>,
) -> bool {
    app.stream_chars = if live_phase == Some("thinking…") {
        0
    } else {
        stream_chars
    };
    if let Some(phase) = live_phase {
        app.status = phase.into();
    } else if app.status.is_empty() || app.status == "starting…" {
        app.status = "waiting for tokens…".into();
    }
    if app.pin_bottom {
        app.scroll_to_bottom();
    }
    true
}

pub(crate) fn apply_stream_progress(app: &mut App, status: String) -> bool {
    app.status = status;
    if app.pin_bottom {
        app.scroll_to_bottom();
    }
    true
}

/// Ring the terminal bell — a turn just ended while the user may be elsewhere.
fn bell() {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = out.write_all(b"\x07");
    let _ = out.flush();
}

/// Returns `true` when the UI should redraw immediately (streaming chunk).
pub(crate) fn handle_agent_event(
    agent: &Arc<tokio::sync::Mutex<Agent>>,
    app: &mut App,
    ev: AgentEvent,
) -> bool {
    match ev {
        AgentEvent::Done => {
            bell();
            let snapshot = app.config.clone();
            {
                let guard = agent.blocking_lock();
                let _ = session::save(&guard, app.workdir());
            }
            app.set_ready(&snapshot);
            if app.pin_bottom {
                app.scroll_to_bottom();
            }
            false
        }
        AgentEvent::Failed(msg) => {
            bell();
            {
                let mut guard = agent.blocking_lock();
                guard.push_error(msg.clone());
                let _ = session::save(&guard, app.workdir());
            }
            app.pending_approval = None;
            app.pending_ask = None;
            app.set_error_status(msg);
            if app.pin_bottom {
                app.scroll_to_bottom();
            }
            false
        }
        AgentEvent::Refresh => {
            let (chars, live_phase) = {
                let a = agent.blocking_lock();
                (a.streaming_assistant_chars(), a.live_stream_phase())
            };
            apply_stream_refresh(app, chars, live_phase)
        }
        AgentEvent::Progress(status) => apply_stream_progress(app, status),
        AgentEvent::Interrupted => {
            // A pending approval/ask outliving its turn would swallow every
            // key forever — the pending handlers return early for all input.
            app.pending_approval = None;
            app.pending_ask = None;
            // Abort returns queued messages to the editor (pi parity): the
            // user stopped the run — queued lines must not auto-fire next.
            let restored = !app.queued.lock().unwrap().is_empty();
            if restored {
                let lines = app
                    .queued
                    .lock()
                    .unwrap()
                    .drain(..)
                    .map(|l| {
                        // Pipeline lines keep their `+` marker so resubmitting
                        // while busy restores the same semantics.
                        if l.pipeline {
                            format!("+ {}", l.text)
                        } else {
                            l.text
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                app.input = if app.input.is_empty() {
                    lines
                } else {
                    format!("{lines}\n{}", app.input)
                };
            }
            // Persist on interrupt too: a crash/quit right after Esc must not
            // lose the whole turn's transcript on /resume.
            {
                let guard = agent.blocking_lock();
                let _ = session::save(&guard, app.workdir());
            }
            app.set_ready(&app.config.clone());
            if restored {
                app.status = "queued messages restored to input".into();
            }
            if app.pin_bottom {
                app.scroll_to_bottom();
            }
            false
        }
        AgentEvent::CommandApproval(req) => {
            app.pending_approval = Some(req);
            app.status = "approve or deny (y/n · Esc stops)".into();
            true
        }
        AgentEvent::WriteApproval(req) => {
            app.pending_write_approval = Some(req);
            app.status = "approve write (y/n, a=always · Esc stops)".into();
            true
        }
        AgentEvent::AskUser(req) => {
            app.status = format!(
                "model asks: {} — type answer · Esc stops the run",
                req.question
            );
            app.pending_ask = Some(req);
            true
        }
        AgentEvent::ModelsListed(entries) => {
            app.model_choices = crate::tui::slash::model_choices_from(&entries);
            app.pending_model_pick = !app.model_choices.is_empty();
            let text = crate::tui::slash::format_model_list(&entries, &app.config);
            agent.blocking_lock().push_system(text);
            true
        }
        AgentEvent::ShellDone(text) => {
            agent.blocking_lock().push_system(text);
            true
        }
        AgentEvent::SummaryReady(result) => {
            let mut g = agent.blocking_lock();
            match result {
                Ok((text, usage)) => {
                    g.apply_summary_text(text);
                    g.record_summary_usage(usage.as_ref());
                    g.push_system("rolling summary updated from the focused digest");
                }
                Err(e) => g.push_system(format!(
                    "context summary failed — mechanical digest kept ({e})"
                )),
            }
            true
        }
        AgentEvent::BtwAnswered(result) => {
            let mut g = agent.blocking_lock();
            match result {
                Ok((answer, stats)) => {
                    // Fold the side question's spend into the session totals
                    // (pi `appendUsage` parity) — the parent conversation
                    // itself stays untouched, which is the whole point.
                    g.token_stats.merge_subagent(&stats);
                    g.push_system(format!("btw: {}", answer.trim()));
                }
                Err(e) => g.push_system(format!("btw failed: {e}")),
            }
            true
        }
    }
}

pub(crate) fn is_interrupted(err: &anyhow::Error) -> bool {
    crate::provider::is_interrupted(err)
}

pub(crate) fn request_interrupt(cancel_tx: &watch::Sender<bool>) {
    let _ = cancel_tx.send(true);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::Mutex;

    use crate::config::AppConfig;
    use crate::provider::LlmClient;
    use crate::tools::ShellPolicy;
    use crate::tui::{AgentEvent, App, AskUserRequest, CommandApproval, RunState};

    use super::{apply_stream_progress, apply_stream_refresh, handle_agent_event};

    fn test_app(status: &str) -> App {
        let mut app = App::new(AppConfig::test());
        app.set_busy();
        app.status = status.into();
        app
    }

    /// Table-driven spec for `apply_stream_refresh` (phase derivation vs
    /// preservation). `chars` is what `streaming_assistant_chars()` reports;
    /// `live_phase` is what the agent's last UI row says is streaming. A
    /// stale assistant count (chars > 0 from the previous turn) must NOT
    /// clobber the tool/thinking phase — it used to flip "thinking…" to
    /// "streaming" on every turn after the first, showing a count that
    /// never grew while reasoning rolled (UX audit 2026-12-21).
    #[test]
    fn apply_stream_refresh_transition_table() {
        struct Row {
            before: &'static str,
            chars: usize,
            live: Option<&'static str>,
            after: &'static str,
            stream_chars: usize,
        }
        const STREAMING: Option<&str> = Some("streaming");
        const THINKING: Option<&str> = Some("thinking\u{2026}");
        const TABLE: &[Row] = &[
            Row {
                before: "starting…",
                chars: 0,
                live: None,
                after: "waiting for tokens…",
                stream_chars: 0,
            },
            Row {
                before: "starting…",
                chars: 3,
                live: STREAMING,
                after: "streaming",
                stream_chars: 3,
            },
            Row {
                before: "calling model…",
                chars: 0,
                live: None,
                after: "calling model…",
                stream_chars: 0,
            },
            Row {
                before: "tool: read_file…",
                chars: 0,
                live: None,
                after: "tool: read_file…",
                stream_chars: 0,
            },
            // The clobber pin, corrected: stale chars during a tool run no
            // longer claim "streaming".
            Row {
                before: "tool: read_file…",
                chars: 10,
                live: None,
                after: "tool: read_file…",
                stream_chars: 10,
            },
            // Reasoning streams: the phase names it, the stale count hides
            // (the live [think] row carries the reasoning volume marker).
            Row {
                before: "calling model…",
                chars: 0,
                live: THINKING,
                after: "thinking…",
                stream_chars: 0,
            },
            Row {
                before: "tool: read_file…",
                chars: 500,
                live: THINKING,
                after: "thinking…",
                stream_chars: 0,
            },
        ];
        for row in TABLE {
            let mut app = test_app(row.before);
            assert!(apply_stream_refresh(&mut app, row.chars, row.live));
            assert_eq!(app.status, row.after, "before={}", row.before);
            assert_eq!(
                app.stream_chars, row.stream_chars,
                "chars for {}",
                row.before
            );
        }
    }

    #[test]
    fn interrupted_persists_the_session_for_resume() {
        // Journey: interrupt a long turn, quit, crash — /resume must restore
        // what happened before the interrupt, so save on Interrupted too.
        let dir = std::env::temp_dir().join(format!("freeloop-events-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut inner =
            crate::agent::Agent::new(client, Arc::from(dir.as_path()), ShellPolicy::default());
        // A session is only persistable once something happened —
        // simulate a turn in progress.
        inner
            .api_history
            .push(crate::chat::ApiMessage::user("long task"));
        inner
            .ui_history
            .lock()
            .unwrap()
            .push(crate::chat::UiMessage::with_role(
                crate::chat::UiRole::User,
                "long task",
            ));
        let agent = Arc::new(Mutex::new(inner));
        let mut app = test_app("busy");
        app.config.workdir = dir.clone();

        let _ = handle_agent_event(&agent, &mut app, AgentEvent::Interrupted);

        let saved = crate::session::load(&dir).expect("session file readable");
        assert!(
            saved.is_some(),
            "interrupt must persist the session for /resume"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_stream_progress_sets_status_and_redraws() {
        let mut app = test_app("calling model…");
        assert!(apply_stream_progress(&mut app, "tool: grep…".into()));
        assert_eq!(app.status, "tool: grep…");
    }

    #[test]
    fn summary_ready_applies_or_reports_and_attributes_usage() {
        let dir = std::env::temp_dir().join(format!("freeloop-events-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let mut inner =
            crate::agent::Agent::new(client, Arc::from(dir.as_path()), ShellPolicy::default());
        inner.push_digest_fact("- asked: \"task a\"".into());
        let agent = Arc::new(Mutex::new(inner));
        let mut app = test_app("starting…");

        // Success: the summary replaces the mechanical facts and its model
        // usage lands in the session totals (not the per-step last_* values).
        let usage = crate::chat::TokenUsage {
            prompt_tokens: Some(120),
            completion_tokens: Some(30),
            total_tokens: None,
        };
        assert!(handle_agent_event(
            &agent,
            &mut app,
            AgentEvent::SummaryReady(Ok(("## Goal\nship it".into(), Some(usage))))
        ));
        {
            let g = agent.blocking_lock();
            assert_eq!(g.digest_facts(), &["## Goal\nship it".to_string()]);
            assert_eq!(g.token_stats.session_prompt, 120);
            assert_eq!(g.token_stats.session_completion, 30);
            assert_eq!(g.token_stats.last_prompt, 0, "summary is not a step");
        }
        let notes: Vec<String> = agent
            .blocking_lock()
            .ui_messages()
            .iter()
            .map(|m| m.content.clone())
            .collect();
        assert!(notes.iter().any(|s| s.contains("rolling summary updated")));

        // Failure: the mechanical digest is kept, the error is surfaced.
        assert!(handle_agent_event(
            &agent,
            &mut app,
            AgentEvent::SummaryReady(Err("provider down".into()))
        ));
        {
            let g = agent.blocking_lock();
            assert_eq!(g.digest_facts(), &["## Goal\nship it".to_string()]);
            let notes: Vec<String> = g.ui_messages().iter().map(|m| m.content.clone()).collect();
            assert!(notes.iter().any(|s| s.contains("mechanical digest kept")));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_from_agent_updates_stream_chars() {
        let dir = std::env::temp_dir().join(format!("freeloop-events-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let inner =
            crate::agent::Agent::new(client, Arc::from(dir.as_path()), ShellPolicy::default());
        inner
            .ui_history
            .lock()
            .unwrap()
            .push(crate::chat::UiMessage::with_role(
                crate::chat::UiRole::Assistant,
                "hello",
            ));

        let agent = Arc::new(Mutex::new(inner));
        let mut app = test_app("starting…");
        assert!(handle_agent_event(&agent, &mut app, AgentEvent::Refresh));
        assert_eq!(app.stream_chars, 5);
        assert_eq!(app.status, "streaming");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn btw_answered_pushes_sys_and_folds_usage() {
        // Unique dir tag — the three sibling tests share one pid-keyed dir
        // (harmless today because none reads the workdir mid-test, but the
        // nested-rules flake class means new tests get their own).
        let dir = std::env::temp_dir().join(format!("freeloop-events-btw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let inner =
            crate::agent::Agent::new(client, Arc::from(dir.as_path()), ShellPolicy::default());
        let agent = Arc::new(Mutex::new(inner));
        let mut app = test_app("ready");

        let stats = crate::agent::TokenStats {
            session_prompt: 110,
            session_completion: 25,
            ..Default::default()
        };
        assert!(handle_agent_event(
            &agent,
            &mut app,
            AgentEvent::BtwAnswered(Ok((
                "cache is cold because nothing warmed it".into(),
                stats
            )))
        ));
        {
            let g = agent.blocking_lock();
            assert_eq!(g.token_stats.session_prompt, 110);
            assert_eq!(g.token_stats.session_completion, 25);
            assert_eq!(
                g.token_stats.last_prompt, 0,
                "a side question is not a parent step"
            );
            let notes: Vec<String> = g.ui_messages().iter().map(|m| m.content.clone()).collect();
            assert!(
                notes.iter().any(|s| s.contains("btw: cache is cold")),
                "{notes:?}"
            );
        }

        assert!(handle_agent_event(
            &agent,
            &mut app,
            AgentEvent::BtwAnswered(Err("provider down".into()))
        ));
        {
            let g = agent.blocking_lock();
            let notes: Vec<String> = g.ui_messages().iter().map(|m| m.content.clone()).collect();
            assert!(
                notes
                    .iter()
                    .any(|s| s.contains("btw failed: provider down")),
                "{notes:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn models_listed_sets_choices_and_renders() {
        let dir = std::env::temp_dir().join(format!("freeloop-ev-models-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let agent = Arc::new(Mutex::new(crate::agent::Agent::new(
            client,
            Arc::from(dir.as_path()),
            ShellPolicy::default(),
        )));
        let mut app = test_app("ready");
        let entries = vec![(
            crate::config::Provider::Glm,
            Ok(vec!["glm-4.6".into(), "glm-5.3".into()]),
        )];
        assert!(handle_agent_event(
            &agent,
            &mut app,
            AgentEvent::ModelsListed(entries)
        ));
        assert_eq!(app.model_choices.len(), 2);
        assert_eq!(app.model_choices[1].1, "glm-5.3");
        assert!(app.pending_model_pick);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn progress_and_refresh_request_redraw() {
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let agent = Arc::new(Mutex::new(crate::agent::Agent::new(
            client,
            Arc::from(std::path::Path::new(".")),
            ShellPolicy::default(),
        )));
        let mut app = test_app("starting…");
        assert!(handle_agent_event(
            &agent,
            &mut app,
            AgentEvent::Progress("calling model…".into())
        ));
        assert!(handle_agent_event(&agent, &mut app, AgentEvent::Refresh));
        assert_eq!(app.state, RunState::Busy);
    }

    /// Simulated turn trace: observe mapping phases should match reducer-visible status.
    #[test]
    fn simulated_turn_observe_to_status() {
        use crate::agent::ObserveEvent;

        use crate::tui::run::observe::agent_events_from_observe;

        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let agent = Arc::new(Mutex::new(crate::agent::Agent::new(
            client,
            Arc::from(std::path::Path::new(".")),
            ShellPolicy::default(),
        )));
        let mut app = test_app("");

        let steps: &[(&str, &str)] = &[("model_wait", "calling model…"), ("delta", "streaming")];

        for &(step, want_status) in steps {
            if step == "delta" {
                let guard = agent.blocking_lock();
                guard
                    .ui_history
                    .lock()
                    .unwrap()
                    .push(crate::chat::UiMessage::with_role(
                        crate::chat::UiRole::Assistant,
                        "x".to_string(),
                    ));
            }
            let obs = if step == "model_wait" {
                ObserveEvent::ModelWait
            } else {
                ObserveEvent::AssistantDelta { text: "x" }
            };
            for ev in agent_events_from_observe(obs) {
                let _ = handle_agent_event(&agent, &mut app, ev);
            }
            assert_eq!(app.status, want_status);
        }
    }
    #[test]
    fn terminal_events_clear_pending_prompts() {
        // A pending approval/ask outliving its turn swallows every key —
        // the pending handlers return early for all input (UI lock).
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let agent = Arc::new(Mutex::new(crate::agent::Agent::new(
            client,
            Arc::from(std::path::Path::new(".")),
            ShellPolicy::default(),
        )));
        for ev in [AgentEvent::Interrupted, AgentEvent::Failed("x".into())] {
            let (tx1, _rx1) = tokio::sync::oneshot::channel();
            let (tx2, _rx2) = tokio::sync::oneshot::channel();
            let mut app = test_app("busy");
            app.pending_approval = Some(CommandApproval {
                commands: vec!["rm x".into()],
                reply: tx1,
            });
            app.pending_ask = Some(AskUserRequest {
                question: "q".into(),
                reply: tx2,
            });
            handle_agent_event(&agent, &mut app, ev);
            assert!(app.pending_approval.is_none() && app.pending_ask.is_none());
        }
    }

    #[test]
    fn interrupted_restores_queued_to_input() {
        // Abort returns queued messages to the editor instead of letting
        // pump_queued auto-fire them once the run ends.
        let client = LlmClient::new("http://127.0.0.1".into(), "k".into(), "m".into());
        let agent = Arc::new(Mutex::new(crate::agent::Agent::new(
            client,
            Arc::from(std::path::Path::new(".")),
            ShellPolicy::default(),
        )));
        let mut app = test_app("busy");
        app.queued
            .lock()
            .unwrap()
            .push_back(crate::agent::QueuedLine::steer("first"));
        app.queued
            .lock()
            .unwrap()
            .push_back(crate::agent::QueuedLine::steer("second"));

        handle_agent_event(&agent, &mut app, AgentEvent::Interrupted);

        assert!(app.queued.lock().unwrap().is_empty());
        assert_eq!(app.input, "first\nsecond");
        assert!(app.status.contains("restored"));

        // Pipeline lines keep their `+` marker — resubmitting while busy
        // restores the same wait-for-completion semantics.
        let mut app2 = test_app("busy");
        app2.queued
            .lock()
            .unwrap()
            .push_back(crate::agent::QueuedLine::pipeline("after"));
        handle_agent_event(&agent, &mut app2, AgentEvent::Interrupted);
        assert_eq!(app2.input, "+ after");
    }
}
