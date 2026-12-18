//! The text each session's running answer and reasoning blocks have
//! streamed so far.
//!
//! The server stores a block only when it ends, and sends its text before
//! that only as deltas, once. A session opened while one of its blocks runs
//! would show that block from the open on; with this record it shows the
//! block from its start. An ended block is dropped: the history has it.

use std::collections::HashMap;

/// What a running block will show as in the chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Answer,
    Reasoning,
}

/// One running block: its chat key (the `[[p:…]]` of its live line) and
/// the text it has streamed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningBlock {
    pub kind: BlockKind,
    pub key: String,
    pub text: String,
}

/// The running blocks of every session, each session's in the order they
/// started.
#[derive(Debug, Default)]
pub struct RunningBlocks {
    by_session: HashMap<String, Vec<RunningBlock>>,
}

impl RunningBlocks {
    /// Add a delta to block `key` of `session`, starting the block if it
    /// is new.
    pub fn grow(&mut self, session: &str, kind: BlockKind, key: &str, delta: &str) {
        let blocks = self.by_session.entry(session.to_string()).or_default();
        match blocks.iter_mut().find(|b| b.key == key) {
            Some(b) => b.text.push_str(delta),
            None => blocks.push(RunningBlock {
                kind,
                key: key.to_string(),
                text: delta.to_string(),
            }),
        }
    }

    /// Block `key` of `session` ended.
    pub fn end(&mut self, session: &str, key: &str) {
        if let Some(blocks) = self.by_session.get_mut(session) {
            blocks.retain(|b| b.key != key);
            if blocks.is_empty() {
                self.by_session.remove(session);
            }
        }
    }

    /// Every block of `session` ended: its step or its run is over.
    pub fn end_all(&mut self, session: &str) {
        self.by_session.remove(session);
    }

    /// The running blocks of `session`, in the order they started.
    pub fn of(&self, session: &str) -> &[RunningBlock] {
        self.by_session.get(session).map(Vec::as_slice).unwrap_or(&[])
    }
}
