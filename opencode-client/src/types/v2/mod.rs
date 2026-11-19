//! opencode **v2** server types (see `vault/Разведка-v2.md` §1).
//!
//! Additive module: the v1 types in the parent (`types/message.rs`,
//! `types/session.rs`, …) stay for the v1 adapter, which lives on
//! (`vault/План-v2.md` §10 decision #3). Steps 5–6 (events, forms) parse into
//! these as the v2 path is wired up.

pub mod event;
pub mod form;
pub mod inbox;
pub mod integration;
pub mod keys;
pub mod message;
pub mod permission;
pub mod session;

pub use event::EventEnvelope;
pub use form::{Choice, Condition, Field, FormInfo};
pub use inbox::{Delivery, InboxItem, InboxKind};
pub use integration::{Attempt, AttemptMode, AttemptStatus};
pub use message::{
    AssistantFields, CompactionReason, CompactionStatus, Content, FileAttachment, FileSource, IdleOutcome,
    MessageBody, MessageInfo, MessageTime, ModelRef, SessionError, ShellStatus, ToolContent,
    ToolState, TokenUsage,
};
pub use permission::{PermissionRequest, PermissionSource};
pub use session::{Fork, Location, SessionInfo, SessionRevert, SessionTime};
