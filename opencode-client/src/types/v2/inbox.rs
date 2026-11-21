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
