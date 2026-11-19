//! Pending input of the open session: prompts sent but not yet in its history.
//!
//! Two sources feed it: local actions (a send, its HTTP outcome, a cancel the
//! user asked for) and server facts (the `session.inbox.*` events and the
//! `GET …/inbox` list). Server facts win. Every operation is idempotent and
//! may arrive in any order relative to the others: the HTTP reply to a prompt
//! can come after its events, and a resync list can be older than an event
//! already applied. Ids that have left the inbox are remembered so such late
//! news cannot bring an entry back.

use std::collections::VecDeque;

use serde::Serialize;

use crate::markers;
use crate::types::v2::{Delivery, InboxItem, InboxKind};

/// How many finished ids are remembered (a stale list is at most one poll
/// old, so a few screens of chat is plenty).
const FINISHED_CAP: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    /// A prompt; `files` are local paths for our own sends, names for items
    /// learnt from the server.
    User { text: String, files: Vec<String> },
    Synthetic,
    Compaction,
    Move,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryState {
    /// Sent by us; the server has not confirmed it.
    Sending,
    /// In the server's inbox, waiting for its delivery point.
    Pending,
    /// In the inbox, but nothing is running that would deliver it (after a
    /// stop or a failed run).
    Paused,
    /// The user asked to cancel it; waiting for the server's verdict.
    /// `was_paused` is the state to go back to if the request fails.
    Cancelling { was_paused: bool },
    /// Our send failed; only we know about it.
    Failed { error: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub kind: EntryKind,
    pub delivery: Delivery,
    pub state: EntryState,
    /// Arrival order, which is the server's admission order for its items.
    seq: u64,
    /// Its `session.inbox.enqueued` was handled. The stream is ordered, so
    /// an item announced before a revert's event existed when the revert
    /// was committed.
    announced: bool,
}

#[derive(Debug, Default)]
pub struct PendingInbox {
    session: Option<String>,
    entries: Vec<Entry>,
    finished: VecDeque<String>,
    next_seq: u64,
}

impl PendingInbox {
    /// Start tracking `session_id`, empty: its list comes from a resync.
    pub fn open(&mut self, session_id: &str) {
        self.session = Some(session_id.to_string());
        self.entries.clear();
        self.finished.clear();
    }

    /// Stop tracking: no session is shown.
    pub fn close(&mut self) {
        self.session = None;
        self.entries.clear();
        self.finished.clear();
    }

    /// The session being tracked.
    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// We sent a prompt under `id`.
    pub fn sent(&mut self, id: &str, text: &str, files: &[String], delivery: Delivery) {
        if self.is_finished(id) || self.find(id).is_some() {
            return;
        }
        let kind = EntryKind::User { text: text.to_string(), files: files.to_vec() };
        self.push(id, kind, delivery, EntryState::Sending);
    }

    pub fn send_ok(&mut self, id: &str) {
        if let Some(e) = self.find_mut(id) {
            if e.state == EntryState::Sending {
                e.state = EntryState::Pending;
            }
        }
    }

    /// Our send failed. Ignored once the server has shown it holds the item.
    pub fn send_failed(&mut self, id: &str, error: &str) {
        if let Some(e) = self.find_mut(id) {
            if e.state == EntryState::Sending {
                e.state = EntryState::Failed { error: error.to_string() };
            }
        }
    }

    /// `session.inbox.enqueued`.
    pub fn enqueued(&mut self, item: &InboxItem) {
        if self.is_current(&item.session_id) {
            self.admit(item);
            if let Some(e) = self.find_mut(&item.id) {
                e.announced = true;
            }
        }
    }

    /// `session.inbox.delivered`: the entry, if we had one, leaves for the
    /// history.
    pub fn delivered(&mut self, session_id: &str, id: &str) -> Option<Entry> {
        if !self.is_current(session_id) {
            return None;
        }
        self.finish(id)
    }

    /// `session.inbox.cancelled`: the entry, and whether the user asked for
    /// it (then its text goes back to the composer).
    pub fn cancelled(&mut self, session_id: &str, id: &str) -> Option<(Entry, bool)> {
        if !self.is_current(session_id) {
            return None;
        }
        self.finish(id).map(|e| {
            let asked = matches!(e.state, EntryState::Cancelling { .. });
            (e, asked)
        })
    }

    /// `session.inbox.delivery.changed`.
    pub fn delivery_changed(&mut self, session_id: &str, id: &str, delivery: Delivery) {
        if !self.is_current(session_id) {
            return;
        }
        if let Some(e) = self.find_mut(id) {
            e.delivery = delivery;
        }
    }

    /// Replace what the server holds with its `GET …/inbox` list, read after
    /// a reconnect or a session switch: the events that would settle an
    /// entry the list no longer has were missed, so that entry goes. It was
    /// delivered or cancelled; which one is unknown, so a pending cancel
    /// restores nothing. Entries
    /// the server never had (still sending, or failed) are ours and stay.
    pub fn resync(&mut self, session_id: &str, items: &[InboxItem], running: bool) {
        self.reconcile(session_id, items, running, |_| true);
    }

    /// Merge a `GET …/inbox` list read after `session.revert.committed`. The
    /// commit deleted, without events, rows that existed when it ran; an
    /// entry announced before that event is one of those if the list lacks
    /// it, and goes, restoring nothing. Any other entry the list lacks was
    /// admitted after the commit and has its events on the way, as with
    /// `refresh`.
    pub fn reverted(&mut self, session_id: &str, items: &[InboxItem], running: bool) {
        self.reconcile(session_id, items, running, |e| e.announced);
    }

    /// Merge a `GET …/inbox` list read while the event stream is live. The
    /// list can be newer than the last event handled, so an entry it lacks
    /// may have been delivered with its `session.inbox.delivered` still on
    /// the way, and that event needs the entry to put the prompt in the chat.
    /// So nothing is dropped here; the events settle it.
    pub fn refresh(&mut self, session_id: &str, items: &[InboxItem], running: bool) {
        self.reconcile(session_id, items, running, |_| false);
    }

    /// The server's word on whether the session runs decides whether the
    /// items it holds will be delivered: they show as pending while it runs
    /// and as paused (parked, nothing will deliver them) while it does not.
    /// `may_drop` picks which entries the list lacks are gone.
    fn reconcile(&mut self, session_id: &str, items: &[InboxItem], running: bool, may_drop: impl Fn(&Entry) -> bool) {
        if !self.is_current(session_id) {
            return;
        }
        let gone: Vec<String> = self
            .entries
            .iter()
            .filter(|e| !matches!(e.state, EntryState::Sending | EntryState::Failed { .. }))
            .filter(|e| !items.iter().any(|i| i.id == e.id))
            .filter(|e| may_drop(e))
            .map(|e| e.id.clone())
            .collect();
        for id in gone {
            self.finish(&id);
        }
        for item in items {
            self.admit(item);
        }
        if running {
            self.resume_all();
        } else {
            self.pause_all();
        }
    }

    /// Nothing will deliver the pending items until the session is woken.
    pub fn pause_all(&mut self) {
        for e in &mut self.entries {
            if e.state == EntryState::Pending {
                e.state = EntryState::Paused;
            }
        }
    }

    /// The session runs again, so pending items will be delivered.
    pub fn resume_all(&mut self) {
        for e in &mut self.entries {
            if e.state == EntryState::Paused {
                e.state = EntryState::Pending;
            }
        }
    }

    /// Mark an item as being cancelled. `false` if there is nothing to send:
    /// unknown, not yet admitted, failed, or already being cancelled.
    pub fn request_cancel(&mut self, id: &str) -> bool {
        match self.find_mut(id) {
            Some(e) if matches!(e.state, EntryState::Pending | EntryState::Paused) => {
                e.state = EntryState::Cancelling { was_paused: e.state == EntryState::Paused };
                true
            }
            _ => false,
        }
    }

    /// The cancel request itself failed: the item is back as it was.
    pub fn cancel_failed(&mut self, id: &str) {
        if let Some(e) = self.find_mut(id) {
            if let EntryState::Cancelling { was_paused } = e.state {
                e.state = if was_paused { EntryState::Paused } else { EntryState::Pending };
            }
        }
    }

    /// Send a failed prompt again, under the same id (the server dedupes).
    pub fn retry(&mut self, id: &str) -> Option<Entry> {
        let e = self.find_mut(id)?;
        if !matches!(e.state, EntryState::Failed { .. }) {
            return None;
        }
        e.state = EntryState::Sending;
        Some(e.clone())
    }

    /// Take a failed prompt back out for editing; the edit is a new message.
    /// The id is remembered: a send that failed on the way back may still
    /// have reached the server, and that copy must not come back as pending.
    pub fn take_failed(&mut self, id: &str) -> Option<Entry> {
        self.find(id).filter(|e| matches!(e.state, EntryState::Failed { .. }))?;
        self.finish(id)
    }

    /// The delivery of a pending prompt, without changing anything; `None`
    /// for unknown ids and for items that are not prompts.
    pub fn peek_prompt(&self, id: &str) -> Option<Delivery> {
        self.find(id).filter(|e| matches!(e.kind, EntryKind::User { .. })).map(|e| e.delivery)
    }

    /// Whether one of the user's prompts is on its way to the agent: sent,
    /// or pending. A run that starts with none of them was started by
    /// something else. Paused prompts wait for a wake, not for a run, and
    /// a prompt being cancelled or that failed waits for nothing.
    pub fn holds_user_input(&self) -> bool {
        self.entries.iter().any(|e| {
            matches!(e.kind, EntryKind::User { .. }) && matches!(e.state, EntryState::Sending | EntryState::Pending)
        })
    }

    /// The prompts to show: steers, then queued, each in arrival order (the
    /// order the server delivers them in).
    pub fn user_entries(&self) -> Vec<&Entry> {
        let mut v: Vec<&Entry> =
            self.entries.iter().filter(|e| matches!(e.kind, EntryKind::User { .. })).collect();
        v.sort_by_key(|e| (e.delivery == Delivery::Queue, e.seq));
        v
    }

    /// The prompts as QML draws them (`inbox_json`), in display order.
    pub fn qml_json(&self) -> serde_json::Value {
        let view: Vec<QmlEntry<'_>> = self
            .user_entries()
            .into_iter()
            .filter_map(|e| match &e.kind {
                EntryKind::User { text, files } => Some(QmlEntry {
                    id: &e.id,
                    text,
                    files: files.iter().map(|f| file_name(f)).collect(),
                    delivery: e.delivery,
                    state: state_name(&e.state),
                    error: match &e.state {
                        EntryState::Failed { error } => Some(error),
                        EntryState::Sending | EntryState::Pending | EntryState::Paused | EntryState::Cancelling { .. } => None,
                    },
                }),
                EntryKind::Synthetic | EntryKind::Compaction | EntryKind::Move => None,
            })
            .collect();
        serde_json::to_value(view).unwrap_or_default()
    }

    fn admit(&mut self, item: &InboxItem) {
        if self.is_finished(&item.id) {
            return;
        }
        if let Some(e) = self.find_mut(&item.id) {
            e.delivery = item.delivery;
            if matches!(e.state, EntryState::Sending | EntryState::Failed { .. }) {
                e.state = EntryState::Pending;
            }
            return;
        }
        let kind = match &item.kind {
            InboxKind::User(u) => EntryKind::User { text: u.text.clone(), files: u.file_names() },
            InboxKind::Synthetic(_) => EntryKind::Synthetic,
            InboxKind::Compaction(_) => EntryKind::Compaction,
            InboxKind::Move(_) => EntryKind::Move,
        };
        self.push(&item.id, kind, item.delivery, EntryState::Pending);
    }

    fn push(&mut self, id: &str, kind: EntryKind, delivery: Delivery, state: EntryState) {
        self.next_seq += 1;
        self.entries.push(Entry { id: id.to_string(), kind, delivery, state, seq: self.next_seq, announced: false });
    }

    /// Remove `id` for good, remembering it.
    fn finish(&mut self, id: &str) -> Option<Entry> {
        if !self.is_finished(id) {
            if self.finished.len() == FINISHED_CAP {
                self.finished.pop_front();
            }
            self.finished.push_back(id.to_string());
        }
        let i = self.entries.iter().position(|e| e.id == id)?;
        Some(self.entries.remove(i))
    }

    fn is_current(&self, session_id: &str) -> bool {
        self.session.as_deref() == Some(session_id)
    }

    fn is_finished(&self, id: &str) -> bool {
        self.finished.iter().any(|f| f == id)
    }

    fn find(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    fn find_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }
}

/// Whether delivering a prompt starts a new turn rather than steering the
/// running one. One execution can hold several turns: a queued prompt is
/// promoted in the same drain loop, with no turn-end event between them.
pub fn starts_turn(delivery: Delivery, turn_open: bool) -> bool {
    delivery == Delivery::Queue || !turn_open
}

#[derive(Serialize)]
struct QmlEntry<'a> {
    id: &'a str,
    text: &'a str,
    files: Vec<&'a str>,
    delivery: Delivery,
    state: &'static str,
    error: Option<&'a String>,
}

fn state_name(state: &EntryState) -> &'static str {
    match state {
        EntryState::Sending => markers::INBOX_STATE_SENDING,
        EntryState::Pending => markers::INBOX_STATE_PENDING,
        EntryState::Paused => markers::INBOX_STATE_PAUSED,
        EntryState::Cancelling { .. } => markers::INBOX_STATE_CANCELLING,
        EntryState::Failed { .. } => markers::INBOX_STATE_FAILED,
    }
}

/// The last path component; a server-side name has none and stays as is.
pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
