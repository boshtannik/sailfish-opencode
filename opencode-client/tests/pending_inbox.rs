//! The pending inbox: what was sent but is not in the history yet (state::inbox).

use opencode_client::state::inbox::*;
use opencode_client::types::v2::{Delivery, InboxItem};
use serde_json::json;

const SES: &str = "ses1";

fn inbox() -> PendingInbox {
    let mut p = PendingInbox::default();
    p.open(SES);
    p
}

fn user_item(id: &str, text: &str, delivery: &str) -> InboxItem {
    serde_json::from_value(json!({
        "id": id, "sessionID": SES, "time": { "created": 1 },
        "type": "user", "delivery": delivery, "payload": { "text": text }
    }))
    .unwrap()
}

fn compaction_item(id: &str) -> InboxItem {
    serde_json::from_value(json!({
        "id": id, "sessionID": SES, "time": { "created": 1 },
        "type": "compaction", "delivery": "steer", "payload": {}
    }))
    .unwrap()
}

fn states(p: &PendingInbox) -> Vec<(String, EntryState)> {
    p.user_entries().iter().map(|e| (e.id.clone(), e.state.clone())).collect()
}

fn st(id: &str, s: EntryState) -> (String, EntryState) {
    (id.to_string(), s)
}

// --- turn boundaries -------------------------------------------------

/// A queued prompt is the next turn even inside one execution; a steer
/// joins the turn running, unless that turn already ended.
#[test]
fn which_deliveries_start_a_turn() {
    assert!(starts_turn(Delivery::Queue, true));
    assert!(starts_turn(Delivery::Queue, false));
    assert!(starts_turn(Delivery::Steer, false));
    assert!(!starts_turn(Delivery::Steer, true));
}

#[test]
fn a_prompt_can_be_looked_at_before_it_is_delivered() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "a", "queue"));
    p.enqueued(&compaction_item("msg_2"));
    assert_eq!(p.peek_prompt("msg_1"), Some(Delivery::Queue));
    assert_eq!(p.peek_prompt("msg_2"), None, "not a prompt");
    assert_eq!(p.peek_prompt("msg_3"), None, "unknown");
    assert_eq!(p.user_entries().len(), 1, "peeking changes nothing");
}

// --- QML view --------------------------------------------------------

/// QML gets the prompts to show, in display order, with what it needs to
/// draw and label each bubble; non-prompt items are left out. File paths
/// are shown by name.
#[test]
fn qml_view_lists_prompts_in_display_order() {
    use opencode_client::markers::{INBOX_STATE_FAILED, INBOX_STATE_PAUSED, INBOX_STATE_SENDING};
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "later", "queue"));
    p.enqueued(&compaction_item("msg_2"));
    p.sent("msg_3", "now", &["/home/u/a.png".into()], Delivery::Steer);
    p.sent("msg_4", "broken", &[], Delivery::Steer);
    p.send_failed("msg_4", "HTTP 500");
    p.pause_all();
    assert_eq!(
        p.qml_json(),
        json!([
            { "id": "msg_3", "text": "now", "files": ["a.png"], "delivery": "steer",
              "state": INBOX_STATE_SENDING, "error": null },
            { "id": "msg_4", "text": "broken", "files": [], "delivery": "steer",
              "state": INBOX_STATE_FAILED, "error": "HTTP 500" },
            { "id": "msg_1", "text": "later", "files": [], "delivery": "queue",
              "state": INBOX_STATE_PAUSED, "error": null }
        ])
    );
}

#[test]
fn every_state_has_its_own_qml_name() {
    use opencode_client::markers::*;
    let mut p = inbox();
    p.sent("msg_1", "a", &[], Delivery::Steer);
    p.enqueued(&user_item("msg_2", "b", "steer"));
    p.enqueued(&user_item("msg_3", "c", "steer"));
    p.pause_all();
    p.enqueued(&user_item("msg_4", "d", "steer"));
    assert!(p.request_cancel("msg_4"));
    p.sent("msg_5", "e", &[], Delivery::Steer);
    p.send_failed("msg_5", "x");
    p.enqueued(&user_item("msg_6", "f", "steer"));
    p.resume_all();
    p.enqueued(&user_item("msg_2", "b", "steer"));
    let names: Vec<(String, String)> = p
        .qml_json()
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["id"].as_str().unwrap().to_string(), e["state"].as_str().unwrap().to_string()))
        .collect();
    let want = |id: &str, state: &str| (id.to_string(), state.to_string());
    assert_eq!(
        names,
        vec![
            want("msg_1", INBOX_STATE_SENDING),
            want("msg_2", INBOX_STATE_PENDING),
            want("msg_3", INBOX_STATE_PENDING),
            want("msg_4", INBOX_STATE_CANCELLING),
            want("msg_5", INBOX_STATE_FAILED),
            want("msg_6", INBOX_STATE_PENDING),
        ]
    );
    p.pause_all();
    assert!(p.qml_json().as_array().unwrap().iter().any(|e| e["state"] == INBOX_STATE_PAUSED));
}

#[test]
fn closing_stops_tracking() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "a", "steer"));
    p.close();
    assert_eq!(p.session(), None);
    assert!(p.user_entries().is_empty());
    p.enqueued(&user_item("msg_2", "b", "steer"));
    assert!(p.user_entries().is_empty());
}

// --- sending ---------------------------------------------------------

#[test]
fn a_sent_prompt_is_pending_once_the_server_takes_it() {
    let mut p = inbox();
    p.sent("msg_1", "fix it", &[], Delivery::Steer);
    assert_eq!(states(&p), vec![st("msg_1", EntryState::Sending)]);
    p.send_ok("msg_1");
    assert_eq!(states(&p), vec![st("msg_1", EntryState::Pending)]);
}

/// The SSE event can beat the HTTP reply; the reply must not turn the
/// entry back into "sending".
#[test]
fn enqueued_before_the_reply_is_already_pending() {
    let mut p = inbox();
    p.sent("msg_1", "fix it", &[], Delivery::Steer);
    p.enqueued(&user_item("msg_1", "fix it", "steer"));
    p.send_ok("msg_1");
    assert_eq!(states(&p), vec![st("msg_1", EntryState::Pending)]);
}

#[test]
fn a_failed_send_keeps_the_text_and_says_why() {
    let mut p = inbox();
    p.sent("msg_1", "fix it", &[], Delivery::Steer);
    p.send_failed("msg_1", "HTTP 500");
    assert_eq!(states(&p), vec![st("msg_1", EntryState::Failed { error: "HTTP 500".into() })]);
}

/// A send that timed out may still have been admitted: the server's
/// event then wins over our failure.
#[test]
fn a_failed_send_the_server_admitted_after_all_becomes_pending() {
    let mut p = inbox();
    p.sent("msg_1", "fix it", &[], Delivery::Steer);
    p.send_failed("msg_1", "timeout");
    p.enqueued(&user_item("msg_1", "fix it", "steer"));
    assert_eq!(states(&p), vec![st("msg_1", EntryState::Pending)]);
}

#[test]
fn retry_resends_a_failed_prompt_under_the_same_id() {
    let mut p = inbox();
    p.sent("msg_1", "fix it", &["/a.png".into()], Delivery::Queue);
    assert!(p.retry("msg_1").is_none(), "only a failed send can be retried");
    p.send_failed("msg_1", "HTTP 500");
    let again = p.retry("msg_1").expect("a failed send can be retried");
    assert_eq!((again.id.as_str(), again.delivery), ("msg_1", Delivery::Queue));
    assert_eq!(again.kind, EntryKind::User { text: "fix it".into(), files: vec!["/a.png".into()] });
    assert_eq!(states(&p), vec![st("msg_1", EntryState::Sending)]);
    assert!(p.retry("msg_1").is_none(), "a retry in flight is not retried twice");
}

#[test]
fn edit_takes_a_failed_prompt_back_out() {
    let mut p = inbox();
    p.sent("msg_1", "admitted", &[], Delivery::Steer);
    p.send_ok("msg_1");
    p.sent("msg_2", "fix it", &[], Delivery::Steer);
    p.send_failed("msg_2", "HTTP 500");
    assert!(p.take_failed("msg_1").is_none(), "a pending prompt is cancelled, not taken");
    let taken = p.take_failed("msg_2").expect("a failed prompt can be edited");
    assert_eq!(taken.kind, EntryKind::User { text: "fix it".into(), files: vec![] });
    assert_eq!(states(&p), vec![st("msg_1", EntryState::Pending)]);
}

/// A send that failed on the way back may have reached the server after
/// all: once the text is taken out to be edited, that copy must not come
/// back as pending, or both the original and the edit would be sent.
#[test]
fn an_edited_prompt_does_not_come_back() {
    let mut p = inbox();
    p.sent("msg_1", "fix it", &[], Delivery::Steer);
    p.send_failed("msg_1", "connection reset");
    p.take_failed("msg_1").expect("a failed prompt can be edited");
    p.enqueued(&user_item("msg_1", "fix it", "steer"));
    p.refresh(SES, &[user_item("msg_1", "fix it", "steer")], true);
    p.resync(SES, &[user_item("msg_1", "fix it", "steer")], true);
    assert!(p.user_entries().is_empty());
}

// --- delivery --------------------------------------------------------

#[test]
fn delivery_hands_the_entry_over_once() {
    let mut p = inbox();
    p.sent("msg_1", "fix it", &[], Delivery::Steer);
    p.send_ok("msg_1");
    let e = p.delivered(SES, "msg_1").expect("the entry is handed over");
    assert_eq!((e.id.as_str(), e.delivery), ("msg_1", Delivery::Steer));
    assert!(p.user_entries().is_empty());
    assert!(p.delivered(SES, "msg_1").is_none(), "a duplicate event hands over nothing");
}

/// Delivery can also beat the HTTP reply; the late reply must not bring
/// the bubble back.
#[test]
fn delivery_before_the_reply_is_final() {
    let mut p = inbox();
    p.sent("msg_1", "fix it", &[], Delivery::Steer);
    assert!(p.delivered(SES, "msg_1").is_some());
    p.send_ok("msg_1");
    p.send_failed("msg_1", "late");
    assert!(p.user_entries().is_empty());
}

/// A resync list fetched before a delivery can arrive after it.
#[test]
fn a_stale_resync_does_not_resurrect_a_delivered_prompt() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "a", "steer"));
    p.delivered(SES, "msg_1");
    p.resync(SES, &[user_item("msg_1", "a", "steer")], true);
    p.enqueued(&user_item("msg_1", "a", "steer"));
    assert!(p.user_entries().is_empty());
}

#[test]
fn delivery_of_an_unknown_id_is_remembered() {
    let mut p = inbox();
    assert!(p.delivered(SES, "msg_x").is_none());
    p.resync(SES, &[user_item("msg_x", "a", "steer")], true);
    assert!(p.user_entries().is_empty());
}

// --- cancel ----------------------------------------------------------

#[test]
fn a_requested_cancel_gives_the_text_back_on_the_event() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "oops", "steer"));
    assert!(p.request_cancel("msg_1"));
    assert_eq!(states(&p), vec![st("msg_1", EntryState::Cancelling { was_paused: false })]);
    let (e, restore) = p.cancelled(SES, "msg_1").expect("the entry is handed over");
    assert!(restore, "the user asked: the text goes back to the composer");
    assert_eq!(e.kind, EntryKind::User { text: "oops".into(), files: vec![] });
    assert!(p.cancelled(SES, "msg_1").is_none(), "a duplicate event hands over nothing");
}

/// The server answers a cancel with success even when the item was
/// already delivered; only the events tell which one happened.
#[test]
fn a_cancel_that_loses_the_race_restores_nothing() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "oops", "steer"));
    assert!(p.request_cancel("msg_1"));
    assert!(p.delivered(SES, "msg_1").is_some());
    assert!(p.cancelled(SES, "msg_1").is_none());
}

#[test]
fn a_cancel_the_user_did_not_ask_for_restores_nothing() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "a", "steer"));
    let (_, restore) = p.cancelled(SES, "msg_1").unwrap();
    assert!(!restore);
}

#[test]
fn cancel_is_requested_once_and_rolls_back_if_the_request_fails() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "a", "steer"));
    assert!(p.request_cancel("msg_1"));
    assert!(!p.request_cancel("msg_1"), "a second tap sends nothing");
    p.cancel_failed("msg_1");
    assert_eq!(states(&p), vec![st("msg_1", EntryState::Pending)]);
    assert!(!p.request_cancel("msg_x"), "unknown ids are not cancelled");
}

#[test]
fn a_prompt_still_sending_cannot_be_cancelled() {
    let mut p = inbox();
    p.sent("msg_1", "a", &[], Delivery::Steer);
    assert!(!p.request_cancel("msg_1"));
}

// --- delivery mode and order -----------------------------------------

#[test]
fn steers_come_before_queued_prompts_in_send_order() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "later", "queue"));
    p.enqueued(&user_item("msg_2", "now", "steer"));
    p.enqueued(&user_item("msg_3", "also now", "steer"));
    let ids: Vec<String> = p.user_entries().iter().map(|e| e.id.clone()).collect();
    assert_eq!(ids, vec!["msg_2", "msg_3", "msg_1"]);
    p.delivery_changed(SES, "msg_1", Delivery::Steer);
    let ids: Vec<String> = p.user_entries().iter().map(|e| e.id.clone()).collect();
    assert_eq!(ids, vec!["msg_1", "msg_2", "msg_3"]);
}

/// Only the user's own prompts on their way to the agent (sent or
/// pending) count as waiting input. A paused one waits for a wake, not for
/// a run; one being cancelled or that failed waits for nothing.
#[test]
fn only_the_users_prompts_on_their_way_are_waiting_input() {
    let mut p = inbox();
    p.enqueued(&compaction_item("msg_1"));
    assert!(!p.holds_user_input(), "a compaction is not the user's");
    p.sent("msg_2", "x", &[], Delivery::Steer);
    p.send_failed("msg_2", "HTTP 500");
    assert!(!p.holds_user_input(), "a failed send waits for nothing");
    for (state, waiting) in [("sending", true), ("pending", true), ("paused", false), ("cancelling", false)] {
        let mut p = inbox();
        p.sent("msg_3", "x", &[], Delivery::Queue);
        if state != "sending" {
            p.send_ok("msg_3");
        }
        if state == "paused" {
            p.pause_all();
        }
        if state == "cancelling" {
            p.request_cancel("msg_3");
        }
        assert_eq!(p.holds_user_input(), waiting, "{state}");
    }
}

/// A revert commit deletes, without events, the rows that existed when it
/// ran: those whose `enqueued` came before its event. Such an entry the
/// list lacks goes, restoring nothing. An entry known only from our send or
/// from an earlier list may have been admitted after the commit (a prompt
/// sent while a revert is staged commits it) and delivered since: it stays
/// for its events.
#[test]
fn a_revert_drops_only_what_was_announced_before_it() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "reverted", "queue"));
    p.enqueued(&user_item("msg_2", "being cancelled", "queue"));
    p.request_cancel("msg_2");
    p.sent("msg_3", "commits the revert", &[], Delivery::Steer);
    p.send_ok("msg_3");
    p.refresh(SES, &[user_item("msg_4", "listed", "queue")], true);
    p.reverted(SES, &[], true);
    let ids: Vec<String> = p.user_entries().iter().map(|e| e.id.clone()).collect();
    assert_eq!(ids, vec!["msg_3", "msg_4"]);
    assert!(p.cancelled(SES, "msg_2").is_none(), "the reverted cancel restores nothing");
    let delivered = p.delivered(SES, "msg_3").expect("the delivery still finds its prompt");
    assert_eq!(delivered.kind, EntryKind::User { text: "commits the revert".into(), files: vec![] });
}

/// Non-prompt work is tracked so the list mirrors the server, but it is
/// never shown as a message.
#[test]
fn non_user_items_are_tracked_but_not_shown() {
    let mut p = inbox();
    p.enqueued(&compaction_item("msg_1"));
    assert!(p.user_entries().is_empty());
    assert!(p.delivered(SES, "msg_1").is_some());
}

// --- pause -----------------------------------------------------------

#[test]
fn a_stop_pauses_what_is_pending_and_a_new_run_resumes_it() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "a", "steer"));
    p.sent("msg_2", "b", &[], Delivery::Steer);
    p.pause_all();
    assert_eq!(
        states(&p),
        vec![st("msg_1", EntryState::Paused), st("msg_2", EntryState::Sending)]
    );
    p.resume_all();
    assert_eq!(
        states(&p),
        vec![st("msg_1", EntryState::Pending), st("msg_2", EntryState::Sending)]
    );
}

// --- sessions and resync ---------------------------------------------

#[test]
fn events_of_another_session_are_ignored() {
    let mut p = inbox();
    let mut other = user_item("msg_1", "a", "steer");
    other.session_id = "ses2".into();
    p.enqueued(&other);
    assert!(p.user_entries().is_empty());
    p.enqueued(&user_item("msg_2", "b", "steer"));
    assert!(p.delivered("ses2", "msg_2").is_none());
    assert!(p.cancelled("ses2", "msg_2").is_none());
    p.delivery_changed("ses2", "msg_2", Delivery::Queue);
    p.resync("ses2", &[], true);
    assert_eq!(p.user_entries()[0].delivery, Delivery::Steer);
}

#[test]
fn opening_a_session_starts_empty() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "a", "steer"));
    p.open("ses2");
    assert!(p.user_entries().is_empty());
    p.open(SES);
    assert!(p.user_entries().is_empty(), "the list is rebuilt by a resync, not remembered");
}

/// The server's list is the truth for what it holds; prompts it has not
/// answered yet (and failed ones) are only ours and stay.
#[test]
fn resync_replaces_what_the_server_holds() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "gone", "steer"));
    p.enqueued(&user_item("msg_2", "kept", "steer"));
    p.sent("msg_3", "in flight", &[], Delivery::Steer);
    p.sent("msg_4", "failed", &[], Delivery::Steer);
    p.send_failed("msg_4", "HTTP 500");
    p.resync(SES, &[user_item("msg_2", "kept", "queue"), user_item("msg_5", "new", "queue")], true);
    let got: Vec<(String, Delivery)> = p.user_entries().iter().map(|e| (e.id.clone(), e.delivery)).collect();
    assert_eq!(
        got,
        vec![
            ("msg_3".to_string(), Delivery::Steer),
            ("msg_4".to_string(), Delivery::Steer),
            ("msg_2".to_string(), Delivery::Queue),
            ("msg_5".to_string(), Delivery::Queue),
        ]
    );
}

/// After a reconnect, a resync that no longer lists a prompt being
/// cancelled drops it without restoring the text, since it may as well
/// have been delivered.
#[test]
fn resync_drops_a_vanished_cancel_without_restoring() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "a", "steer"));
    p.request_cancel("msg_1");
    p.resync(SES, &[], true);
    assert!(p.user_entries().is_empty());
    assert!(p.cancelled(SES, "msg_1").is_none());
}

/// Input the server holds while nothing runs is parked: after an app
/// restart or a reconnect it must come back paused, not "next step".
#[test]
fn a_resync_while_idle_shows_parked_input_as_paused() {
    let mut p = inbox();
    p.sent("msg_0", "in flight", &[], Delivery::Steer);
    p.enqueued(&user_item("msg_1", "a", "steer"));
    p.resync(SES, &[user_item("msg_1", "a", "steer"), user_item("msg_2", "b", "queue")], false);
    assert_eq!(
        states(&p),
        vec![
            st("msg_0", EntryState::Sending),
            st("msg_1", EntryState::Paused),
            st("msg_2", EntryState::Paused)
        ]
    );
}

#[test]
fn a_failed_cancel_restores_the_paused_state() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "a", "steer"));
    p.pause_all();
    assert!(p.request_cancel("msg_1"));
    p.cancel_failed("msg_1");
    assert_eq!(states(&p), vec![st("msg_1", EntryState::Paused)]);
}

/// The server's word that the session runs again (after a reconnect that
/// missed `execution.started`) means its items will be delivered: they no
/// longer show as paused, so "Send now" cannot interrupt the live run.
#[test]
fn a_paused_entry_resumes_when_the_server_says_the_session_runs() {
    for live in [false, true] {
        let mut p = inbox();
        p.enqueued(&user_item("msg_1", "a", "steer"));
        p.pause_all();
        if live {
            p.refresh(SES, &[user_item("msg_1", "a", "steer")], true);
        } else {
            p.resync(SES, &[user_item("msg_1", "a", "steer")], true);
        }
        assert_eq!(states(&p), vec![st("msg_1", EntryState::Pending)], "live: {live}");
    }
}

/// A list read while the stream is live can be newer than the events
/// handled so far. An entry it lacks may have been delivered, with the
/// event still on the way: it stays until that event, which hands it over.
#[test]
fn a_live_refresh_keeps_what_the_list_lacks_until_its_event() {
    let mut p = inbox();
    p.enqueued(&user_item("msg_1", "fix it", "steer"));
    p.enqueued(&user_item("msg_2", "oops", "steer"));
    p.request_cancel("msg_2");
    p.refresh(SES, &[], true);
    assert_eq!(
        states(&p),
        vec![st("msg_1", EntryState::Pending), st("msg_2", EntryState::Cancelling { was_paused: false })]
    );
    let delivered = p.delivered(SES, "msg_1").expect("the delivery still finds its prompt");
    assert_eq!(delivered.kind, EntryKind::User { text: "fix it".into(), files: vec![] });
    let (_, asked) = p.cancelled(SES, "msg_2").expect("the cancel still finds its prompt");
    assert!(asked, "so its text goes back");
}

/// A live refresh still takes in what it lists and parks it when the
/// session is not running.
#[test]
fn a_live_refresh_adds_and_pauses_like_a_resync() {
    let mut p = inbox();
    p.refresh(SES, &[user_item("msg_1", "a", "queue")], false);
    assert_eq!(states(&p), vec![st("msg_1", EntryState::Paused)]);
    p.refresh("ses2", &[user_item("msg_2", "b", "queue")], false);
    assert_eq!(states(&p), vec![st("msg_1", EntryState::Paused)], "another session's list is ignored");
}
