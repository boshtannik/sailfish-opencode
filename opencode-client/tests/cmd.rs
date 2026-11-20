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
fn cancel_inbox_names_the_session_and_the_item() {
    let c = Cmd::CancelInbox { session: "ses1".into(), id: "msg_1".into() };
    assert_eq!(c.to_value(), json!({ "cmd": "cancel_inbox", "session": "ses1", "id": "msg_1" }));
    assert!(matches!(parse(c.to_value()), Cmd::CancelInbox { .. }));
}
