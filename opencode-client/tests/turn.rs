//! Turn boundaries of the shown session (state::turn).

use opencode_client::state::turn::*;
use opencode_client::types::v2::keys as k;
use opencode_client::types::v2::{Delivery, EventEnvelope};
use serde_json::json;

fn env(kind: &str, data: serde_json::Value) -> EventEnvelope {
    EventEnvelope {
        id: "evt".into(),
        kind: kind.into(),
        created: 0,
        data,
        location: None,
        metadata: None,
        durable: None,
    }
}

fn ses(id: &str) -> serde_json::Value {
    json!({ "sessionID": id })
}

// --- TurnTracker -----------------------------------------------------

/// An idle send starts a turn; a steer sent while it runs joins it.
#[test]
fn a_steer_joins_the_running_turn() {
    let mut t = TurnTracker::new(false);
    assert!(t.delivered(Delivery::Steer), "the first prompt starts a turn");
    assert!(!t.delivered(Delivery::Steer), "a steer joins it");
    assert!(!t.delivered(Delivery::Steer), "and so does the next");
}

/// One execution can hold two turns: a queued prompt delivered while the
/// first runs is the next turn, with no turn-end event in between.
#[test]
fn a_queued_prompt_starts_the_next_turn_inside_one_execution() {
    let mut t = TurnTracker::new(false);
    t.delivered(Delivery::Steer);
    assert!(t.delivered(Delivery::Queue));
    assert!(!t.delivered(Delivery::Steer), "a steer then joins the second turn");
}

#[test]
fn the_shown_sessions_turn_end_closes_the_turn() {
    for kind in [k::IDLE, k::EXECUTION_SUCCEEDED, k::EXECUTION_INTERRUPTED, k::EXECUTION_FAILED] {
        let mut t = TurnTracker::new(true);
        t.observe(&env(kind, ses("ses1")), Some("ses1"), false);
        assert!(t.delivered(Delivery::Steer), "{kind}: the next prompt starts a turn");
    }
}

#[test]
fn other_events_and_other_sessions_leave_the_turn_open() {
    let ends = [
        env(k::EXECUTION_SUCCEEDED, ses("ses2")),
        env(k::EXECUTION_STARTED, ses("ses1")),
        env(k::EXECUTION_SUCCEEDED, json!({})),
        env(k::EXECUTION_SUCCEEDED, json!("garbage")),
    ];
    for e in &ends {
        let mut t = TurnTracker::new(true);
        t.observe(e, Some("ses1"), true);
        assert!(!t.delivered(Delivery::Steer), "{}: the turn stays open", e.kind);
    }
    let mut t = TurnTracker::new(true);
    t.observe(&env(k::EXECUTION_SUCCEEDED, ses("ses1")), None, false);
    assert!(!t.delivered(Delivery::Steer), "with no session shown nothing is ours");
}

/// A run started by something other than the user's prompt (a subagent's
/// report, a compaction, another client) is a turn already: a steer into
/// it keeps its tools.
#[test]
fn a_run_started_by_something_else_is_a_turn_a_steer_joins() {
    let mut t = TurnTracker::new(false);
    t.observe(&env(k::EXECUTION_STARTED, ses("ses1")), Some("ses1"), false);
    assert!(!t.delivered(Delivery::Steer));
}

/// A run started for the user's waiting prompt opens its turn only when
/// that prompt is delivered, so the delivery still starts the new turn.
#[test]
fn a_run_started_for_a_waiting_prompt_opens_on_its_delivery() {
    let mut t = TurnTracker::new(false);
    t.observe(&env(k::EXECUTION_STARTED, ses("ses1")), Some("ses1"), true);
    assert!(t.delivered(Delivery::Steer), "the waiting prompt starts the turn");
}

#[test]
fn another_sessions_run_opens_nothing() {
    let mut t = TurnTracker::new(false);
    t.observe(&env(k::EXECUTION_STARTED, ses("ses2")), Some("ses1"), false);
    t.observe(&env(k::EXECUTION_STARTED, ses("ses1")), None, false);
    assert!(t.delivered(Delivery::Steer));
}

/// After a reconnect (or a turn started by another client) the turn-end
/// events were never seen: the server's state decides. A running turn
/// must keep its tools when a steer arrives.
#[test]
fn a_reconnect_takes_the_servers_word() {
    let mut t = TurnTracker::new(false);
    t.reset(true);
    assert!(!t.delivered(Delivery::Steer));
}

/// Switching sessions drops the old session's state: an open turn there
/// says nothing about the new one.
#[test]
fn a_session_switch_starts_from_the_new_sessions_state() {
    let mut t = TurnTracker::new(false);
    t.delivered(Delivery::Steer);
    t.reset(false);
    assert!(t.delivered(Delivery::Steer), "the first send in the new session starts a turn");
}

// --- delivered_to ----------------------------------------------------

#[test]
fn a_delivery_to_the_shown_session_names_its_item() {
    let d = json!({ "sessionID": "ses1", "inboxID": "msg_1" });
    assert_eq!(delivered_to(&env(k::SESSION_INBOX_DELIVERED, d.clone()), Some("ses1")), Some("msg_1".to_string()));
    assert_eq!(delivered_to(&env(k::SESSION_INBOX_DELIVERED, d.clone()), Some("ses2")), None);
    assert_eq!(delivered_to(&env(k::SESSION_INBOX_DELIVERED, d.clone()), None), None);
    assert_eq!(delivered_to(&env(k::SESSION_INBOX_CANCELLED, d), Some("ses1")), None);
    assert_eq!(delivered_to(&env(k::SESSION_INBOX_DELIVERED, json!({ "inboxID": 5 })), Some("ses1")), None);
}
