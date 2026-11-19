//! The shown session's turn (state::turn).

use opencode_client::state::turn::*;
use opencode_client::types::v2::keys as k;
use opencode_client::types::v2::EventEnvelope;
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
