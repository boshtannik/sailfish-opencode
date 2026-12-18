//! The worker-to-QML line protocol: markers and line builders.

#[test]
fn user_text_lists_attachments() {
    let names = vec!["a.png".to_string(), "b.pdf".to_string()];
    assert_eq!(user_text_with_attachments("look", &names), "look\n📎 a.png\n📎 b.pdf");
    assert_eq!(user_text_with_attachments("", &names[..1]), "📎 a.png");
    assert_eq!(user_text_with_attachments("plain", &[]), "plain");
}

use opencode_proto::*;

#[test]
fn model_switch_line_has_three_fields() {
    let line = proto_model_switch_line(5, "opencode", "big-pickle", "");
    assert_eq!(line, "[[t:5]][[modelswitch]]opencode\u{1f}big-pickle\u{1f}");
    let line = proto_model_switch_line(6, "anthropic", "claude-opus-4-8", "high");
    assert_eq!(line, "[[t:6]][[modelswitch]]anthropic\u{1f}claude-opus-4-8\u{1f}high");
}

/// The live line must end with the part-id marker so QML can key the bubble
/// by part, independent of its position in the feed.
#[test]
fn live_line_carries_part_id_at_the_tail() {
    let line = proto_live_line(42, ANSWER_LIVE_TAG, "hello", "prt_abc");
    assert_eq!(line, "[[t:42]][[answerlive]]hello[[p:prt_abc]]");
}

/// Reasoning uses the same shape with the think-live tag.
#[test]
fn think_live_line_carries_part_id() {
    let line = proto_live_line(7, THINK_LIVE_TAG, "think", "prt_x");
    assert_eq!(line, "[[t:7]][[thinklive]]think[[p:prt_x]]");
}

/// The text sits between the live tag and the part-id marker.
#[test]
fn live_line_keeps_text_before_the_marker() {
    let line = proto_live_line(1, ANSWER_LIVE_TAG, "a[[b", "id");
    assert!(line.contains("a[[b"));
    assert!(line.ends_with("[[p:id]]"));
}

/// A user line carries the message id only when it is known.
#[test]
fn user_line_appends_msg_id_only_when_known() {
    assert_eq!(
        proto_user_line(5, "", "hi"),
        "[[t:5]]>>> hi"
    );
    assert_eq!(
        proto_user_line(5, "msg1", "hi"),
        "[[t:5]]>>> hi[[m:msg1]]"
    );
}

/// Tool rows flatten newlines and the arg separator so the line survives
/// the unit-separator framing.
#[test]
fn tool_line_flattens_separators() {
    let line = proto_tool_line(3, "call_1", "bash", "running", "ls\n-a\u{1f}x", "");
    assert_eq!(line, "[[t:3]][[tool]]call_1\u{1f}bash\u{1f}running\u{1f}ls -a x\u{1f}");
}

/// A subagent's row carries the session it runs in as a fifth field, after
/// the text, so the fields QML already reads keep their places.
#[test]
fn tool_line_carries_the_child_session() {
    let line = proto_tool_line(3, "call_1", "subagent", "running", "review", "ses_child");
    assert_eq!(line, "[[t:3]][[tool]]call_1\u{1f}subagent\u{1f}running\u{1f}review\u{1f}ses_child");
}

/// The session id is flattened like the text, so a stray separator cannot
/// add a field.
#[test]
fn tool_line_flattens_the_child_session() {
    let line = proto_tool_line(3, "call_1", "subagent", "running", "review", "ses\u{1f}x\ny");
    assert!(line.ends_with("\u{1f}review\u{1f}ses x y"), "{line:?}");
}

#[test]
fn server_connection_status_serialization() {
    assert_eq!(ServerConnectionStatus::Connecting.to_status_string(), STATUS_CONNECTING);
    assert_eq!(ServerConnectionStatus::Idle.to_status_string(), STATUS_IDLE);
    assert_eq!(ServerConnectionStatus::Busy.to_status_string(), STATUS_BUSY);
    assert_eq!(ServerConnectionStatus::Error.to_status_string(), STATUS_ERROR);
    assert_eq!(
        ServerConnectionStatus::Retry {
            next: 1000,
            attempt: 2,
            message: "quota exceeded".to_string(),
        }
        .to_status_string(),
        "retry|1000|2|quota exceeded"
    );
}
