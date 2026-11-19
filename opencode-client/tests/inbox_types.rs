//! The session inbox types parse what the server sends.

use opencode_client::types::v2::inbox::*;
use serde_json::json;

fn item(v: serde_json::Value) -> InboxItem {
    serde_json::from_value(v).expect("inbox item parses")
}

/// A user prompt as `GET …/inbox` and `session.inbox.enqueued` carry it:
/// stored files come with their bytes, of which only the name is kept.
#[test]
fn user_item_parses_text_and_file_names() {
    let it = item(json!({
        "id": "msg_1", "sessionID": "ses1", "time": { "created": 5 },
        "type": "user", "delivery": "steer",
        "payload": {
            "text": "look here",
            "files": [{ "data": "AAAA", "mime": "image/png", "source": { "type": "inline" }, "name": "a.png" }],
            "agents": [{ "name": "build" }]
        }
    }));
    assert_eq!(it.id, "msg_1");
    assert_eq!(it.delivery, Delivery::Steer);
    match it.kind {
        InboxKind::User(u) => {
            assert_eq!(u.text, "look here");
            assert_eq!(u.file_names(), vec!["a.png".to_string()]);
        }
        other => panic!("expected a user item, got {other:?}"),
    }
}

/// The inbox also carries non-prompt work; each is its own variant so a
/// `match` over the kinds stays exhaustive (AGENTS.md §1).
#[test]
fn every_item_type_is_recognised() {
    let base = |ty: &str, payload: serde_json::Value| {
        json!({ "id": "msg_1", "sessionID": "ses1", "time": { "created": 1 },
                "type": ty, "delivery": "queue", "payload": payload })
    };
    assert!(matches!(item(base("synthetic", json!({ "text": "x" }))).kind, InboxKind::Synthetic(_)));
    assert!(matches!(item(base("compaction", json!({}))).kind, InboxKind::Compaction(_)));
    assert!(matches!(
        item(base("move", json!({ "location": { "directory": "/p" }, "projectID": "prj" }))).kind,
        InboxKind::Move(_)
    ));
}

#[test]
fn unknown_item_type_is_an_error_not_a_catch_all() {
    let v = json!({ "id": "msg_1", "sessionID": "ses1", "time": { "created": 1 },
                    "type": "future", "delivery": "queue", "payload": {} });
    assert!(serde_json::from_value::<InboxItem>(v).is_err());
}

#[test]
fn delivery_round_trips_through_its_wire_names() {
    assert_eq!(serde_json::to_value(Delivery::Steer).unwrap(), json!("steer"));
    assert_eq!(serde_json::from_value::<Delivery>(json!("queue")).unwrap(), Delivery::Queue);
    assert!(serde_json::from_value::<Delivery>(json!("later")).is_err());
}
