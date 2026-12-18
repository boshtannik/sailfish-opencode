//! The opencode v2 types parse what the server sends.

use opencode_client::types::v2::*;
use serde_json::json;

fn msg(v: serde_json::Value) -> MessageInfo {
    serde_json::from_value(v).expect("message deserialises")
}

#[test]
fn user_message_parses() {
    let m = msg(json!({
        "id": "msg_1", "type": "user", "time": {"created": 5}, "text": "hi"
    }));
    assert_eq!(m.id, "msg_1");
    assert!(matches!(m.body, MessageBody::User { ref text, .. } if text == "hi"));
}

#[test]
fn assistant_message_with_content_parses() {
    let m = msg(json!({
        "id": "msg_2", "type": "assistant", "time": {"created": 6},
        "content": [
            {"type": "text", "text": "answer"},
            {"type": "reasoning", "text": "thinking"},
            {"type": "tool", "id": "t1", "name": "bash",
             "state": {"status": "completed", "input": {"command": "ls"},
                       "content": [{"type": "text", "text": "out"}]}}
        ]
    }));
    let MessageBody::Assistant(fields) = m.body else {
        panic!("expected assistant");
    };
    let content = fields.content;
    assert_eq!(content.len(), 3);
    assert!(matches!(content[0], Content::Text { .. }));
    assert!(matches!(content[1], Content::Reasoning { .. }));
    assert!(matches!(
        content[2],
        Content::Tool { ref state, .. } if matches!(state, ToolState::Completed { .. })
    ));
}

#[test]
fn streaming_tool_state_has_string_input() {
    let m = msg(json!({
        "id": "msg_3", "type": "assistant", "time": {"created": 7},
        "content": [
            {"type": "tool", "id": "t1", "name": "edit",
             "state": {"status": "streaming", "input": "{\"file\":"}}
        ]
    }));
    let MessageBody::Assistant(fields) = m.body else { panic!() };
    let content = fields.content;
    assert!(matches!(
        content[0],
        Content::Tool { state: ToolState::Streaming { ref input }, .. } if input == "{\"file\":"
    ));
}

#[test]
fn compaction_message_parses_with_status_and_reason() {
    let m = msg(json!({
        "id": "msg_4", "type": "compaction", "time": {"created": 8},
        "status": "completed", "reason": "auto", "summary": "S"
    }));
    assert!(matches!(
        m.body,
        MessageBody::Compaction {
            status: CompactionStatus::Completed { .. },
            reason: CompactionReason::Auto
        }
    ));
}

/// 2.1.4 dropped the required `recent` field from both compaction states
/// (2.0.32 always sent it). A stale `recent` must not break parsing either,
/// so both the old and the new payload load.
#[test]
fn compaction_message_parses_with_and_without_recent() {
    for payload in [
        json!({
            "id": "msg_6", "type": "compaction", "time": {"created": 10},
            "status": "running", "reason": "auto", "summary": "S"
        }),
        json!({
            "id": "msg_7", "type": "compaction", "time": {"created": 11},
            "status": "running", "reason": "auto", "summary": "S", "recent": "R"
        }),
    ] {
        let m = msg(payload);
        assert!(matches!(
            m.body,
            MessageBody::Compaction { status: CompactionStatus::Running { .. }, .. }
        ));
    }
}

#[test]
fn unknown_message_type_is_caught_not_dropped() {
    let m = msg(json!({
        "id": "msg_5", "type": "future-thing", "time": {"created": 9}
    }));
    assert!(matches!(m.body, MessageBody::Unknown));
}

#[test]
fn session_info_parses_env_shape() {
    let s: SessionInfo = serde_json::from_value(json!({
        "id": "ses_1", "projectID": "p", "cost": 0.5,
        "tokens": {"input": 10, "output": 20, "reasoning": 0},
        "time": {"created": 1, "updated": 2},
        "title": "T", "location": {"directory": "/home"}
    }))
    .expect("session deserialises");
    assert_eq!(s.id, "ses_1");
    assert_eq!(s.title.as_deref(), Some("T"));
}

#[test]
fn permission_request_parses() {
    let p: PermissionRequest = serde_json::from_value(json!({
        "id": "per_1", "sessionID": "ses_1", "action": "bash",
        "resources": ["ls"],
        "source": {"type": "tool", "messageID": "msg_1", "id": "call_1"}
    }))
    .expect("permission deserialises");
    assert_eq!(p.action, "bash");
    let src = p.source.as_ref().expect("source");
    assert_eq!(src.kind, "tool");
    assert_eq!(src.message_id, "msg_1");
    assert_eq!(src.id, "call_1");
}

/// A form of opencode 2.1.4: the fields are keyed by `key` and labelled
/// by `title` (NOT `id`/`label` — that was the v1 question model).
#[test]
fn form_parses_the_2_0_32_field_union() {
    let f: FormInfo = serde_json::from_value(json!({
        "id": "frm_1", "sessionID": "ses_1", "title": "Ask",
        "fields": [
            {"type": "string", "key": "a", "title": "A"},
            {"type": "boolean", "key": "b", "title": "B"}
        ]
    }))
    .expect("form deserialises");
    assert_eq!(f.fields.len(), 2);
    assert!(f.fields[0].is_text());
    assert!(f.fields[1].is_boolean());
    assert_eq!(f.fields[0].key, "a");
}

/// Strict coverage gate for the v2 event surface.
///
/// The vendored fixture is the *exact* event registry extracted from the
/// opencode 2.1.4 binary (`scripts/gen-v2-fixtures.sh`). This test asserts
/// it matches `event::dispatcher::RECOGNISED_V2` as a set, in both
/// directions:
///   - every fixture event is recognised (a new/renamed upstream event
///     fails the build instead of silently logging at runtime), and
///   - every recognised event is in the fixture (a stale entry we no longer
///     need, or a typo, fails too).
#[test]
fn every_2_1_4_event_is_recognised() {
    use opencode_client::event::dispatcher::RECOGNISED_V2;
    use std::collections::BTreeSet;

    let fixture: BTreeSet<&str> = include_str!("fixtures/v2-events-2.1.4.txt")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let recognised: BTreeSet<&str> = RECOGNISED_V2.iter().copied().collect();

    let unhandled: Vec<&&str> = fixture.difference(&recognised).collect();
    assert!(
        unhandled.is_empty(),
        "events in the 2.1.4 registry but missing from RECOGNISED_V2 \
         (add the constant to types/v2/keys.rs and list it): {unhandled:?}"
    );

    let stale: Vec<&&str> = recognised.difference(&fixture).collect();
    assert!(
        stale.is_empty(),
        "RECOGNISED_V2 lists events not in the 2.1.4 registry \
         (remove them, or refresh the fixture via scripts/gen-v2-fixtures.sh): {stale:?}"
    );
}

/// No duplicate entries in the recognition table (a copy-paste slip would
/// otherwise hide a missing event behind a duplicate).
#[test]
fn recognised_v2_has_no_duplicates() {
    use opencode_client::event::dispatcher::RECOGNISED_V2;
    use std::collections::BTreeSet;

    let unique: BTreeSet<&str> = RECOGNISED_V2.iter().copied().collect();
    assert_eq!(
        unique.len(),
        RECOGNISED_V2.len(),
        "RECOGNISED_V2 has duplicate entries"
    );
}

/// A subagent call is labelled by its short `description` ("a short 3-5
/// word label for the task, displayed to the user", says the tool's schema),
/// not by the prompt it hands the subagent, which runs to paragraphs.
#[test]
fn a_subagent_call_is_labelled_by_its_task() {
    let state: ToolState = serde_json::from_value(json!({
        "status": "running",
        "input": {"agent": "general", "description": "Review the parser",
                  "prompt": "Read src/parse.rs and list every place that\npanics on bad input."}
    }))
    .expect("tool state deserialises");
    assert_eq!(state.description(), "Review the parser");
}
