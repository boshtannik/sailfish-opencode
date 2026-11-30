//! Session inbox (`schema/src/session-inbox.ts`): the server's durable queue
//! of input admitted to a session but not yet in its history.

use serde::{Deserialize, Serialize};

/// When pending input reaches the agent (`Session.Inbox.Delivery`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    /// At the next step boundary of the running turn.
    Steer,
    /// As the next turn, once the session is idle.
    Queue,
}

/// One pending inbox entry (`Session.Inbox.Info`), as listed by
/// `GET …/inbox` and carried by `session.inbox.enqueued`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InboxItem {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub time: InboxTime,
    pub delivery: Delivery,
    #[serde(flatten)]
    pub kind: InboxKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct InboxTime {
    pub created: u64,
}

/// What an inbox entry is (`type` + `payload`). Only user prompts are shown
/// as pending bubbles; the rest are tracked so the list mirrors the server.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "lowercase")]
pub enum InboxKind {
    User(UserPayload),
    /// Text the server injects on the agent's behalf.
    Synthetic(SyntheticPayload),
    /// A `/compact` request.
    Compaction(EmptyPayload),
    /// A move of the session to another directory.
    Move(EmptyPayload),
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct UserPayload {
    pub text: String,
    /// Stored attachments; their bytes (`data`) are not kept.
    #[serde(default)]
    pub files: Vec<StoredFile>,
}

impl UserPayload {
    pub fn file_names(&self) -> Vec<String> {
        self.files.iter().filter_map(|f| f.name.clone()).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StoredFile {
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SyntheticPayload {
    pub text: String,
}

/// `session.inbox.delivered` / `.cancelled` body.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InboxRef {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "inboxID")]
    pub inbox_id: String,
}

/// `session.inbox.enqueued` body: the item without its id and time.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InboxEnqueued {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "inboxID")]
    pub inbox_id: String,
    pub item: InboxItemBody,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InboxItemBody {
    pub delivery: Delivery,
    #[serde(flatten)]
    pub kind: InboxKind,
}

impl InboxEnqueued {
    /// The item as `GET …/inbox` would list it; `created` is the event time.
    pub fn into_item(self, created: u64) -> InboxItem {
        InboxItem {
            id: self.inbox_id,
            session_id: self.session_id,
            time: InboxTime { created },
            delivery: self.item.delivery,
            kind: self.item.kind,
        }
    }
}

/// `session.inbox.delivery.changed` body.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InboxDeliveryChanged {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "inboxID")]
    pub inbox_id: String,
    pub delivery: Delivery,
}

/// A payload whose fields the client does not use.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct EmptyPayload {}
