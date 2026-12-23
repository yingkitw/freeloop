//! `/btw <question>` — ask a side question in a read-only child agent
//! (dsh-code `/btw` parity, intel round 13). The answer lands as a `[sys]`
//! block through the event channel; the main conversation is never touched.

use std::sync::Arc;

use crate::agent::Agent;
use crate::tui::app::AgentEvent;
use crate::tui::App;

/// Kick the side question off on the background runtime (the `/model`-fetch
/// pattern): construct the read-only child synchronously — the slash handler
/// already holds the agent — run the turn on the runtime, and post
/// `BtwAnswered` through the event channel. Returns the dispatch note, or
/// `None` when the runtime/channel plumbing is absent (tests).
pub(super) fn start_btw(agent: &mut Agent, app: &App, question: &str) -> Option<String> {
    let rt = app.rt.clone()?;
    let tx = app.ev_tx.clone()?;
    let child = Arc::new(tokio::sync::Mutex::new(crate::agent::btw::side_question_child(
        agent,
    )));
    let question = question.to_string();
    // No tripper: the child is bounded by its step cap and the provider
    // timeouts. The sender stays alive inside the task so a dropped sender
    // can never read as a cancel through the watch channel.
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    rt.spawn(async move {
        let result = crate::agent::btw::run_side_question(child, question, cancel_rx).await;
        drop(cancel_tx);
        let _ = tx.send(AgentEvent::BtwAnswered(result));
    });
    Some("btw: asking a read-only side question (answer lands here; main chat untouched)".into())
}
