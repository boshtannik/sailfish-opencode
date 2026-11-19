//! The shown session's turn, as the worker needs it.

use crate::types::v2::inbox::InboxRef;
use crate::types::v2::keys as k;
use crate::types::v2::EventEnvelope;

/// The inbox id `env` delivers to the shown session's history, if it is a
/// `session.inbox.delivered` for that session.
pub fn delivered_to(env: &EventEnvelope, current_session: Option<&str>) -> Option<String> {
    if env.kind != k::SESSION_INBOX_DELIVERED {
        return None;
    }
    let d: InboxRef = serde_json::from_value(env.data.clone()).ok()?;
    (current_session == Some(d.session_id.as_str())).then_some(d.inbox_id)
}
