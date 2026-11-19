//! Turn boundaries of the shown session, as the worker needs them.
//!
//! A delivered prompt either joins the turn that is running (a steer) or
//! starts a new one (a queued prompt, or any prompt after the turn ended);
//! the worker clears the tool feed only for a new turn. One execution can
//! hold several turns, so "running" cannot be read off the execution events
//! alone.

use crate::state::inbox::starts_turn;
use crate::types::v2::inbox::InboxRef;
use crate::types::v2::keys as k;
use crate::types::v2::{Delivery, EventEnvelope};

/// Whether the shown session's turn is running.
#[derive(Debug, Default)]
pub struct TurnTracker {
    open: bool,
}

impl TurnTracker {
    pub fn new(running: bool) -> Self {
        Self { open: running }
    }

    /// The shown session changed, or the stream reconnected: that session's
    /// turn-end events were not tracked, so take the server's state.
    pub fn reset(&mut self, running: bool) {
        self.open = running;
    }

    /// One of our prompts was delivered; `true` if it starts a new turn.
    pub fn delivered(&mut self, delivery: Delivery) -> bool {
        let new_turn = starts_turn(delivery, self.open);
        self.open = true;
        new_turn
    }

    /// Follow the shown session's turn through `env`. A run that starts
    /// with none of the user's prompts waiting (`user_input_waiting`) was
    /// started by something else: a subagent's report, a compaction or
    /// another client. It is a turn already, so a steer joins it. A run
    /// that starts for a waiting prompt opens its turn when that prompt is
    /// delivered.
    pub fn observe(&mut self, env: &EventEnvelope, current_session: Option<&str>, user_input_waiting: bool) {
        if ends_turn(env, current_session) {
            self.open = false;
        } else if !user_input_waiting && starts_run(env, current_session) {
            self.open = true;
        }
    }
}

/// Whether `env` ends the shown session's turn.
fn ends_turn(env: &EventEnvelope, current_session: Option<&str>) -> bool {
    let ends = matches!(
        env.kind.as_str(),
        k::IDLE | k::EXECUTION_SUCCEEDED | k::EXECUTION_INTERRUPTED | k::EXECUTION_FAILED
    );
    ends && is_shown(env, current_session)
}

fn starts_run(env: &EventEnvelope, current_session: Option<&str>) -> bool {
    env.kind == k::EXECUTION_STARTED && is_shown(env, current_session)
}

fn is_shown(env: &EventEnvelope, current_session: Option<&str>) -> bool {
    current_session.is_some() && env.data.get(k::SESSION_ID).and_then(|v| v.as_str()) == current_session
}

/// The inbox id `env` delivers to the shown session's history, if it is a
/// `session.inbox.delivered` for that session.
pub fn delivered_to(env: &EventEnvelope, current_session: Option<&str>) -> Option<String> {
    if env.kind != k::SESSION_INBOX_DELIVERED {
        return None;
    }
    let d: InboxRef = serde_json::from_value(env.data.clone()).ok()?;
    (current_session == Some(d.session_id.as_str())).then_some(d.inbox_id)
}
