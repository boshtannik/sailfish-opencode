//! The QML to worker command protocol (cmd).

use opencode_client::cmd::*;
use serde_json::json;

fn parse(v: serde_json::Value) -> Cmd {
    serde_json::from_value(v).expect("command parses")
}

/// A plain stop (the old shape, without `resume`) still parses.
#[test]
fn abort_resumes_only_when_asked() {
    assert!(matches!(parse(json!({ "cmd": "abort", "id": "ses1" })), Cmd::Abort { resume: false, .. }));
    assert!(matches!(
        parse(json!({ "cmd": "abort", "id": "ses1", "resume": true })),
        Cmd::Abort { resume: true, .. }
    ));
}

#[test]
fn set_delivery_carries_the_wire_name() {
    use opencode_client::types::v2::Delivery;
    let c = Cmd::SetDelivery { session: "ses1".into(), id: "msg_1".into(), delivery: Delivery::Steer };
    assert_eq!(
        c.to_value(),
        json!({ "cmd": "set_delivery", "session": "ses1", "id": "msg_1", "delivery": "steer" })
    );
    assert!(serde_json::from_value::<Cmd>(json!({
        "cmd": "set_delivery", "session": "ses1", "id": "msg_1", "delivery": "soon"
    }))
    .is_err());
}

#[test]
fn failed_prompts_are_retried_or_edited_by_id() {
    assert_eq!(Cmd::RetryPrompt { id: "msg_1".into() }.to_value(), json!({ "cmd": "retry_prompt", "id": "msg_1" }));
    assert_eq!(Cmd::EditPrompt { id: "msg_1".into() }.to_value(), json!({ "cmd": "edit_prompt", "id": "msg_1" }));
}

#[test]
fn cancel_inbox_names_the_session_and_the_item() {
    let c = Cmd::CancelInbox { session: "ses1".into(), id: "msg_1".into() };
    assert_eq!(c.to_value(), json!({ "cmd": "cancel_inbox", "session": "ses1", "id": "msg_1" }));
    assert!(matches!(parse(c.to_value()), Cmd::CancelInbox { .. }));
}

/// An open that leaves out `child` opens a session to keep.
#[test]
fn open_is_a_child_only_when_asked() {
    assert!(matches!(parse(json!({ "cmd": "open", "id": "ses1" })), Cmd::Open { child: false, .. }));
    let c = Cmd::Open { id: "ses_c".into(), child: true };
    assert_eq!(c.to_value(), json!({ "cmd": "open", "id": "ses_c", "child": true }));
    assert!(matches!(parse(c.to_value()), Cmd::Open { child: true, .. }));
}
