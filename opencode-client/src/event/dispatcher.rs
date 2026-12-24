use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::sync::Mutex;

use crate::error_codes as ec;
use crate::i18n::{err_line, now_ms, svc_line};
use crate::markers::{
    proto_live_line, ANSWER_LIVE_TAG, THINK_LIVE_TAG,
};
use crate::state::permission::PermissionQueue;
use crate::state::form::FormQueue;
use crate::state::session::SessionFsm;
use crate::state::tool::ToolStore;
use crate::types::session::SessionStatus;
use crate::types::tool::ToolState;
use crate::state::inbox::{file_name, EntryKind};
use crate::types::v2::inbox::{InboxDeliveryChanged, InboxEnqueued, InboxRef};
use crate::types::v2::EventEnvelope;
use crate::types::v2::keys as k;

/// Minimum interval between two live pushes (reasoning or answer) — throttles a
/// long model turn so the QML queue is not flooded with tiny chunks. The final
/// full text is always sent once at `message.part.updated`/idle.
const REASONING_LIVE_MS: u64 = 150;

/// Handles the streaming accumulators need: the QML out-queue and the status
/// string, plus the per-connection accumulators for the live chat rendering.
///
/// Built by the SSE loop for every event. It is deliberately *this* module,
/// and not the caller, that decides how a message event touches these
/// accumulators — the caller only lends them. This keeps the "which server
/// event does what" responsibility in one place (`dispatch`, below).
pub struct StreamState<'a> {
    /// Lines queued for QML (`worker_pending`).
    pub pending: &'a std::sync::Mutex<Vec<String>>,
    /// Status token shown by QML (`idle`/`busy`/`error`/…).
    pub status: &'a std::sync::Mutex<String>,
    /// IDs of `mode:"compaction"` assistant messages — the summary of the
    /// compressed history. Their text streams into the transcript exactly like
    /// a normal answer (mirrors the TUI's growing compaction bubble); the
    /// caller reads this set to keep the summary out of auto-TTS.
    pub compaction_messages: &'a mut HashSet<String>,
    /// Reasoning parts accumulated by part.id.
    pub reasonings: &'a mut HashMap<String, String>,
    /// part.ids confirmed (via `message.part.updated`) to be `type:"reasoning"`,
    /// so `message.part.delta` (which carries only partID + field) routes right.
    pub reasoning_part_ids: &'a HashSet<String>,
    /// Reasoning part.ids already streamed live (`[[thinklive]]` pushed once).
    pub live_reasoned_ids: &'a mut HashSet<String>,
    /// Timestamp of the last live reasoning push (throttle).
    pub last_reasoning_push: &'a mut u64,
    /// Answer text parts accumulated live by part.id (`[[answerlive]]`).
    pub text_live: &'a mut HashMap<String, String>,
    /// Timestamp of the last live answer push (throttle).
    pub last_answer_push: &'a mut u64,
    /// Session currently shown in the UI (only its user messages are tracked
    /// for revert/fork — a user message of another session is ignored).
    pub current_session: Option<&'a str>,
    /// Set by `dispatch_v2` when the server reports a session was compacted
    /// (`session.compaction.ended`): the caller must re-load that session's
    /// history.
    /// The reload itself is HTTP IO and lives in the SSE loop — here we only
    /// record the intent, keeping "what the event means" in one place.
    pub compacted: &'a mut Option<String>,
    /// Session already announced with a "Compacting…" notice, so a repeated
    /// `session.compaction.started` does not stack duplicate bubbles. Reset by
    /// the history reload on `session.compaction.ended`.
    pub compaction_seen: &'a mut Option<String>,
    /// Shared "compaction in progress" flag (polled by QML for the activity
    /// banner). Set on `session.compaction.started` for the shown session
    /// (covers AUTO-compaction), cleared when the session is compacted or goes
    /// idle.
    pub compacting: &'a std::sync::Mutex<bool>,
    /// Set when the server may have changed the inbox without telling us (a
    /// revert commit deletes inbox rows silently): the caller re-reads it.
    pub inbox_stale: &'a mut bool,
    /// Every session's running blocks, the shown one's included, so a
    /// session opened mid-block shows the block from its start.
    pub running_blocks: &'a mut super::running_blocks::RunningBlocks,
    /// The blocks the chat shows from the history: their events add nothing.
    pub ended_in_history: &'a HashSet<String>,
}

// ── v2 event dispatch (`GET /api/event`) ─────────────────────────────────
//
// v2 events arrive as flat envelopes (`{id, type, created, data}`) on
// `/api/event`; their fields and identifiers differ from v1 (see
// `vault/Разведка-v2.md` §2–§4). The handlers below normalise them onto the
// `DispatcherState`/`StreamState` accumulators the main loop renders, keeping
// "what a server event does" (live text/reasoning, idle flush, tools strip)
// here.
//
// Key mapping (v1 → v2):
//   * text/reasoning part id → `(assistantMessageID, ordinal)`;
//   * tool `callID` → `id`;
//   * `message.updated` (register assistant) → `session.step.started` /
//     `session.text.started` (`assistantMessageID`);
//   * `session.compacted` → `session.compaction.ended` (v1 bridge only; 2.1.4
//     dropped `session.compacted` outright, the job events below remained).

/// Stable accumulator key for a v2 text block: `(assistantMessageID, ordinal)`.
/// opencode numbers ordinals SEPARATELY for reasoning and text parts (both
/// start at 0), so the kind prefix keeps a reasoning block and a text block of
/// the same message from colliding on one `[[p:key]]` (the official TUI
/// namespaces parts the same way: `text:<ord>` / `reasoning:<ord>`).
fn v2_text_key(assistant_message_id: &str, ordinal: i64) -> String {
    format!("t:{assistant_message_id}:{ordinal}")
}

/// Accumulator key for a v2 reasoning block — see [`v2_text_key`].
fn v2_reasoning_key(assistant_message_id: &str, ordinal: i64) -> String {
    format!("r:{assistant_message_id}:{ordinal}")
}

/// QML status token for a turn state: `idle`, `busy` or
/// `retry|<next_ms>|<attempt>|<message>`. This is the token the composer gates
/// on (`busy` disables sending/typing, a `retry|…` token keeps the input open
/// but send disabled — see `ChatPage.qml`).
fn status_token(status: &SessionStatus) -> String {
    match status {
        SessionStatus::Idle => crate::markers::STATUS_IDLE.to_string(),
        SessionStatus::Busy => crate::markers::STATUS_BUSY.to_string(),
        SessionStatus::Retry {
            attempt,
            message,
            next,
        } => crate::markers::ServerConnectionStatus::Retry {
            next: *next,
            attempt: *attempt,
            message: message.clone(),
        }
        .to_status_string(),
    }
}

/// The one place that writes "is this session working": store the server's
/// event in the per-session FSM and, when that session is the one on screen,
/// mirror it into the status token QML renders.
///
/// Turn state is driven exclusively by server events
/// (`session.status` / `session.execution.*` / step lifecycle / errors) — no
/// deadline ever flips it. A missed frame is repaired from the server's own
/// `GET /api/session/active` answer on (re)connect, see
/// [`reconcile_active_sessions`].
fn set_turn_status(
    state: &mut DispatcherState,
    stream: &StreamState<'_>,
    session_id: &str,
    status: SessionStatus,
) {
    let shown = stream.current_session == Some(session_id);
    let fsm = state
        .sessions
        .entry(session_id.to_string())
        .or_insert_with(SessionFsm::default);
    fsm.apply(status.clone());
    if shown {
        if let Ok(mut s) = stream.status.lock() {
            *s = status_token(&status);
        }
    }
}

/// Status token for a session, from its FSM state (`idle` when unknown).
///
/// Used by the worker after a UI session switch: the token is global, so it
/// must follow the session the user now sees. The session's own server events
/// keep it current afterwards.
pub fn status_token_for(state: &DispatcherState, session_id: &str) -> String {
    state
        .sessions
        .get(session_id)
        .map(|fsm| status_token(&fsm.status))
        .unwrap_or_else(|| status_token(&SessionStatus::Idle))
}

/// Repair the turn state from `GET /api/session/active` — the server's own
/// answer to "which sessions are running". Called when the SSE connection is
/// (re)established, where frames were missed while disconnected.
///
/// A session the server still runs is busy; a pending `retry|…` is kept (it is
/// a busy variant with the banner already on screen, and the server will move
/// it forward). Anything absent from the map is idle — including a retry whose
/// turn died while the client was away.
pub fn reconcile_active_sessions(state: &mut DispatcherState, active: &serde_json::Value) {
    let active: HashSet<&str> = active
        .as_object()
        .map(|m| {
            m.keys()
                .map(String::as_str)
                .filter(|id| id.starts_with("ses"))
                .collect()
        })
        .unwrap_or_default();
    for sid in &active {
        let fsm = state
            .sessions
            .entry((*sid).to_string())
            .or_insert_with(SessionFsm::default);
        if matches!(fsm.status, SessionStatus::Idle) {
            fsm.apply(SessionStatus::Busy);
        }
    }
    for (sid, fsm) in state.sessions.iter_mut() {
        if !active.contains(sid.as_str()) {
            fsm.apply(SessionStatus::Idle);
        }
    }
}

/// The events that build a turn in the chat, shown for the shown session only.
const TURN_CONTENT_EVENTS: &[&str] = {
    use crate::types::v2::keys as k;
    &[
        k::TEXT_STARTED,
        k::TEXT_DELTA,
        k::TEXT_ENDED,
        k::REASONING_STARTED,
        k::REASONING_DELTA,
        k::REASONING_ENDED,
        k::TOOL_INPUT_STARTED,
        k::TOOL_INPUT_DELTA,
        k::TOOL_INPUT_ENDED,
        k::TOOL_CALLED,
        k::TOOL_PROGRESS,
        k::TOOL_SUCCESS,
        k::TOOL_FAILED,
    ]
};

/// Keep `running` up to date with any session's block deltas and ends.
/// A step's or a run's end closes all of its session's blocks, as an abort
/// or a failure ends them without a block end. A malformed body is
/// skipped here; its handler in `dispatch_v2` reports it, unless the event
/// names another session than the shown one.
fn note_running_block(env: &EventEnvelope, running: &mut super::running_blocks::RunningBlocks) {
    use super::running_blocks::BlockKind;
    use crate::types::v2::event as v2;
    use crate::types::v2::keys as k;
    match env.kind.as_str() {
        k::TEXT_DELTA | k::REASONING_DELTA => {
            let Ok(d) = from_data::<v2::TextDeltaData>(env) else { return };
            let (kind, key) = if env.kind == k::TEXT_DELTA {
                (BlockKind::Answer, v2_text_key(&d.assistant_message_id, d.ordinal))
            } else {
                (BlockKind::Reasoning, v2_reasoning_key(&d.assistant_message_id, d.ordinal))
            };
            running.grow(&d.session_id, kind, &key, &d.delta);
        }
        k::TEXT_ENDED | k::REASONING_ENDED => {
            let Ok(d) = from_data::<v2::TextEndedData>(env) else { return };
            let key = if env.kind == k::TEXT_ENDED {
                v2_text_key(&d.assistant_message_id, d.ordinal)
            } else {
                v2_reasoning_key(&d.assistant_message_id, d.ordinal)
            };
            running.end(&d.session_id, &key);
        }
        k::STEP_ENDED
        | k::STEP_FAILED
        | k::EXECUTION_SUCCEEDED
        | k::EXECUTION_INTERRUPTED
        | k::EXECUTION_FAILED => {
            if let Some(session) = env.data.get(k::SESSION_ID).and_then(|v| v.as_str()) {
                running.end_all(session);
            }
        }
        _ => {}
    }
}

/// Record the child session any session's tool call names in its progress
/// or end (`data.metadata.sessionID`). The subagent tool names it once, in
/// a progress event as the subagent starts, which the server does not
/// store: a parent shown later learns it only here.
fn note_subagent_session(env: &EventEnvelope, state: &mut DispatcherState) {
    if !matches!(env.kind.as_str(), k::TOOL_PROGRESS | k::TOOL_SUCCESS | k::TOOL_FAILED) {
        return;
    }
    let field = |key| env.data.get(key).and_then(|v| v.as_str());
    let child = env
        .data
        .get(k::METADATA)
        .and_then(|m| m.get(k::SESSION_ID))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    if let (Some(session), Some(id), Some(child)) = (field(k::SESSION_ID), field(k::ID), child) {
        state
            .subagent_sessions
            .entry(session.to_string())
            .or_default()
            .insert(id.to_string(), child.to_string());
    }
}

/// Dispatch a single v2 envelope onto the shared state. Mirrors `dispatch`:
/// every known type is handled, the rest warn once via `note_unimplemented_v2`.
pub fn dispatch_v2(
    env: &EventEnvelope,
    state: &mut DispatcherState,
    stream: &mut StreamState<'_>,
) -> bool {
    use crate::types::v2::event as v2;
    use crate::types::v2::keys as k;
    // opencode 2.x emits the plain `session.*` v2 event names, so the raw
    // envelope type is matched directly (no bridge prefix to strip).
    let kind = env.kind.as_str();
    note_running_block(env, stream.running_blocks);
    note_subagent_session(env, state);
    // A turn's answer, reasoning and tools go to the chat of the session they
    // belong to. Sessions run side by side (a subagent's beside its parent's),
    // so another session's show up in its own history when it is opened.
    // An event naming no session goes on to its handler, which reports it.
    if TURN_CONTENT_EVENTS.contains(&kind) {
        let session = env.data.get(k::SESSION_ID).and_then(|v| v.as_str());
        if session.is_some() && session != stream.current_session {
            return true;
        }
    }
    match kind {
        // ── turn lifecycle ────────────────────────────────────────────
        k::STEP_STARTED => {
            match from_data::<v2::StepStartedData>(env) {
                Ok(d) => {
                    // Auto-compaction runs its summary as a regular step with
                    // no `mode:"compaction"` marker: while the compacting
                    // banner is up, any message that opens IS the summary —
                    // mark it so auto-TTS never speaks it (v1 keyed this off
                    // `mode:"compaction"` at message.updated).
                    if stream.current_session == Some(d.session_id.as_str())
                        && stream.compacting.lock().map(|g| *g).unwrap_or(false)
                    {
                        stream.compaction_messages.insert(d.assistant_message_id);
                    }
                    // The step carries the model in use — a source of the
                    // session's current model on v2 (whose session GET/list have
                    // no `model`), alongside `session.model.selected`.
                    if let Some(m) = record_step_model(d.model.as_ref()) {
                        state.session_models.insert(d.session_id.clone(), m);
                    }
                    // A step opening means the server is working again: busy,
                    // which also drops a stale `retry|…` banner (the retry
                    // succeeded and is generating).
                    set_turn_status(state, stream, &d.session_id, SessionStatus::Busy);
                    true
                }
                Err(e) => from_data_error(env, &e),
            }
        }
        k::STEP_ENDED | k::STEP_STREAMED => {
            // Terminal step info (cost/tokens/finish) is not rendered yet; the
            // turn end is driven by `session.idle`/`session.status`. Nothing to
            // record here — but the envelopes must still be recognised.
            false
        }
        k::STEP_FAILED => match from_data::<v2::StepEndedData>(env) {
            Ok(d) => {
                // A user-initiated abort also arrives as `step.failed` (payload
                // `{error:{type:"aborted",…}}`) right before
                // `session.execution.interrupted`. In v1 an abort was a clean
                // stop, so we must NOT paint the error banner for it — the
                // execution.* arm below drives the turn end. Real failures
                // (non-aborted) still surface as errors.
                if !is_aborted_error(d.error.as_ref()) {
                    // A refused key: lock that provider's models again and
                    // send the user to Settings (the error names no provider,
                    // so take it from the session's current model).
                    if error_type(d.error.as_ref()) == Some(k::ERR_PROVIDER_AUTH) {
                        if let Some((provider, _)) = state.session_models.get(&d.session_id) {
                            crate::auth::mark_rejected(provider);
                        }
                    }
                    on_session_error_v2(stream, d.error.as_ref());
                }
                // The step is over and the turn cannot make progress here: a
                // retry that dies on this step gets no follow-up status event,
                // so drop it now (idle). If the server retries instead, the
                // next `step.started` puts the session back to busy.
                set_turn_status(state, stream, &d.session_id, SessionStatus::Idle);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        // ── answer text ───────────────────────────────────────────────
        k::TEXT_STARTED => match from_data::<v2::TextStartedData>(env) {
            Ok(d) => {
                // Same defensive compaction guard as STEP_STARTED: a text
                // block that opens while the banner is up belongs to the
                // summary — keep it out of auto-TTS.
                if stream.current_session == Some(d.session_id.as_str())
                    && stream.compacting.lock().map(|g| *g).unwrap_or(false)
                {
                    stream.compaction_messages.insert(d.assistant_message_id);
                }
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::TEXT_DELTA => match from_data::<v2::TextDeltaData>(env) {
            Ok(d) => {
                on_v2_text_delta(stream, &d);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::TEXT_ENDED => match from_data::<v2::TextEndedData>(env) {
            Ok(d) => {
                on_v2_text_ended(stream, &d);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        // ── reasoning ─────────────────────────────────────────────────
        k::REASONING_STARTED => match from_data::<v2::TextStartedData>(env) {
            Ok(_) => true,
            Err(e) => from_data_error(env, &e),
        },
        k::REASONING_DELTA => match from_data::<v2::TextDeltaData>(env) {
            Ok(d) => {
                on_v2_reasoning_delta(stream, &d);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::REASONING_ENDED => match from_data::<v2::TextEndedData>(env) {
            Ok(d) => {
                on_v2_reasoning_ended(stream, &d);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        // ── tool calls ────────────────────────────────────────────────
        k::TOOL_INPUT_STARTED => match from_data::<v2::ToolInputStartedData>(env) {
            Ok(d) => {
                on_tool_input_started_v2(state, stream, &d.id, &d.name);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::TOOL_INPUT_DELTA => match from_data::<v2::ToolInputDeltaData>(env) {
            Ok(d) => {
                on_tool_input_delta_v2(state, &d.id, &d.delta);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::TOOL_INPUT_ENDED => match from_data::<v2::ToolInputEndedData>(env) {
            Ok(d) => {
                on_tool_input_ended_v2(state, stream, &d.id, &d.text);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::TOOL_CALLED => match from_data::<v2::ToolCalledData>(env) {
            Ok(d) => {
                on_tool_called_v2(state, stream, &d.id, &env.data);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::TOOL_PROGRESS => match from_data::<v2::ToolProgressData>(env) {
            Ok(d) => {
                on_tool_progress_v2(state, stream, &d.id, &env.data);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::TOOL_SUCCESS => match from_data::<v2::ToolSuccessData>(env) {
            Ok(d) => {
                on_tool_success_v2(state, stream, &d.id, &env.data);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::TOOL_FAILED => match from_data::<v2::ToolFailedData>(env) {
            Ok(d) => {
                on_tool_failed_v2(state, stream, &d.id, &env.data);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        // ── compaction ────────────────────────────────────────────────
        k::COMPACTION_STARTED => match from_data::<v2::CompactionStartedData>(env) {
            Ok(d) => {
                on_compaction_started_v2(stream, &d.session_id);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::COMPACTION_DELTA => match from_data::<v2::CompactionDeltaData>(env) {
            Ok(d) => {
                on_compaction_delta_v2(stream, &d);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::COMPACTION_ENDED => match from_data::<v2::CompactionEndedData>(env) {
            Ok(d) => {
                on_compaction_ended_v2(stream, &d);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::COMPACTION_FAILED => match from_data::<v2::CompactionFailedData>(env) {
            Ok(d) => {
                on_compaction_failed_v2(stream, &d);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        // ── session lifecycle ─────────────────────────────────────────
        // The v2 session GET/list does not return the model, so record it from
        // the dedicated event; the worker merges it into the sessions JSON.
        k::MODEL_SELECTED => match from_data::<v2::ModelSelectedData>(env) {
            Ok(d) => {
                state.session_models.insert(
                    d.session_id.clone(),
                    (d.model.providerID.clone(), d.model.id.clone()),
                );
                // Divider in the shown session's feed: "Switched to <model>".
                if stream.current_session == Some(d.session_id.as_str()) {
                    if let Ok(mut q) = stream.pending.lock() {
                        q.push(crate::markers::proto_model_switch_line(
                            now_ms(),
                            &d.model.providerID,
                            &d.model.id,
                            d.model.variant.as_deref().unwrap_or(""),
                        ));
                    }
                }
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::RENAMED | k::MOVED | k::AGENT_SELECTED => {
            // Session metadata changes are re-read from the sessions list on the
            // next poll; no live-accumulator effect.
            true
        }
        // ── notifications we recognise but do not render (yet) ────────
        // The UI gets nothing from them yet (turn end is
        // `session.idle`/`session.status`, prompt admission is driven by our
        // own send path). Recognised so they are not reported as unknown.
        k::SYNTHETIC | k::REVERT_STAGED | k::REVERT_CLEARED
        | k::SHELL_STARTED | k::SHELL_ENDED | k::MESSAGE_CONTENT_UPDATED
        | k::USAGE_RECORDED | k::USAGE_UPDATED => true,
        // ── turn lifecycle (2.x) ───────────────────────────────────
        // The real turn-end signal: `session.execution.succeeded` on success,
        // `session.execution.interrupted` on a user stop, `.failed` on a
        // failed turn. All three end it; `.failed` must NOT paint the
        // connection indicator red — that is reserved for a real SSE/daemon
        // loss. The red feed bubble explains the failure (quota, provider
        // error, …).
        k::EXECUTION_STARTED => {
            // The server started draining the turn: busy. This is also how a
            // resumed retry stops looking like a retry. Pending input will be
            // delivered again.
            if let Ok(d) = from_data::<v2::SessionIdleData>(env) {
                set_turn_status(state, stream, &d.sessionID, SessionStatus::Busy);
                if state.inbox.session() == Some(d.sessionID.as_str()) {
                    state.inbox.resume_all();
                }
            }
            true
        }
        // A stopped or failed run leaves pending input parked with nothing
        // scheduled to deliver it (`core/src/session/execution.ts`). So can a
        // successful one: a steer-only resume never promotes queued prompts.
        k::EXECUTION_SUCCEEDED | k::EXECUTION_INTERRUPTED => {
            if let Ok(d) = from_data::<v2::SessionIdleData>(env) {
                set_turn_status(state, stream, &d.sessionID, SessionStatus::Idle);
                if state.inbox.session() == Some(d.sessionID.as_str()) {
                    state.inbox.pause_all();
                }
            }
            true
        }
        k::EXECUTION_FAILED => match from_data::<v2::ExecutionFailedData>(env) {
            Ok(d) => {
                set_turn_status(state, stream, &d.session_id, SessionStatus::Idle);
                if state.inbox.session() == Some(d.session_id.as_str()) {
                    state.inbox.pause_all();
                }
                if !is_aborted_error(d.error.as_ref()) {
                    if error_type(d.error.as_ref()) == Some(k::ERR_PROVIDER_AUTH) {
                        if let Some((provider, _)) = state.session_models.get(&d.session_id) {
                            crate::auth::mark_rejected(provider);
                        }
                    }
                    on_session_error_v2(stream, d.error.as_ref());
                }
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        // ── session inbox ─────────────────────────────────────────────
        k::SESSION_INBOX_ENQUEUED => match from_data::<InboxEnqueued>(env) {
            Ok(d) => {
                state.inbox.enqueued(&d.into_item(env.created));
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        // The prompt joins the history here, at the point the server put it
        // (between steps), so the chat line is added now and not on send.
        k::SESSION_INBOX_DELIVERED => match from_data::<InboxRef>(env) {
            Ok(d) => {
                if let Some(entry) = state.inbox.delivered(&d.session_id, &d.inbox_id) {
                    match &entry.kind {
                        // The inbox follows the shown session a moment
                        // after a switch; the prompt is in its own history.
                        EntryKind::User { .. } if stream.current_session != Some(d.session_id.as_str()) => {}
                        EntryKind::User { text, files } => {
                            let names: Vec<String> = files.iter().map(|f| file_name(f).to_string()).collect();
                            let ts = if env.created > 0 { env.created } else { crate::i18n::now_ms() };
                            let body = crate::markers::user_text_with_attachments(text, &names);
                            if let Ok(mut q) = stream.pending.lock() {
                                q.push(crate::markers::proto_user_line(ts, &entry.id, &body));
                            }
                        }
                        // Server-made text enters the history, but the live
                        // chat has no bubble for it (a reload shows it).
                        EntryKind::Synthetic => note_unimplemented_v2("session.inbox.delivered (synthetic item)"),
                        // Shown through their own events (compaction.*,
                        // session.moved); the delivery adds nothing.
                        EntryKind::Compaction | EntryKind::Move => {}
                    }
                }
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        // Only now, on the server's word, does a cancel the user asked for
        // give the text back: the DELETE succeeds even when the prompt was
        // delivered in the race, and restoring it then would invite a
        // duplicate send.
        k::SESSION_INBOX_CANCELLED => match from_data::<InboxRef>(env) {
            Ok(d) => {
                if let Some((entry, true)) = state.inbox.cancelled(&d.session_id, &d.inbox_id) {
                    match &entry.kind {
                        EntryKind::User { text, .. } => {
                            if let Ok(mut q) = stream.pending.lock() {
                                q.push(format!("{}{text}", crate::markers::RESTORE_DRAFT_TAG));
                            }
                        }
                        EntryKind::Synthetic | EntryKind::Compaction | EntryKind::Move => {}
                    }
                }
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::SESSION_INBOX_DELIVERY_CHANGED => match from_data::<InboxDeliveryChanged>(env) {
            Ok(d) => {
                state.inbox.delivery_changed(&d.session_id, &d.inbox_id, d.delivery);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        // A revert commit deletes inbox rows without inbox events. Clearing
        // a staged revert deletes nothing (`projector.ts`, RevertEvent.Cleared).
        k::REVERT_COMMITTED => {
            *stream.inbox_stale = true;
            true
        }
        // ── catalog/config invalidation (2.x): re-read lazily ─────────
        k::PROJECT_UPDATED | k::INTEGRATION_UPDATED | k::PROVIDER_UPDATED | k::MODEL_UPDATED
        | k::AGENT_UPDATED | k::COMMAND_UPDATED | k::SKILL_UPDATED | k::WEBSEARCH_UPDATED
        | k::REFERENCE_UPDATED | k::PLUGIN_UPDATED => true,
        k::DELETED => {
            if let Some(sid) = env.data.get(k::SESSION_ID).and_then(|v| v.as_str()) {
                state.sessions.remove(sid);
            }
            true
        }
        // ── status / idle ─────────────────────────────────────────────
        k::IDLE => match from_data::<v2::SessionIdleData>(env) {
            Ok(d) => {
                set_turn_status(state, stream, &d.sessionID, SessionStatus::Idle);
                if stream.current_session == Some(d.sessionID.as_str()) {
                    if let Ok(mut g) = stream.compacting.lock() {
                        *g = false;
                    }
                }
                // The main loop flushes the answer on `session.idle` via
                // `idle_session_id_v2`.
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::STATUS => match from_data::<v2::SessionStatusData>(env) {
            Ok(d) => {
                let status = match d.status {
                    v2::SessionStatusValue::Idle => SessionStatus::Idle,
                    v2::SessionStatusValue::Busy => SessionStatus::Busy,
                    v2::SessionStatusValue::Retry {
                        attempt,
                        message,
                        next,
                    } => {
                        // Mirror the TUI: the human message, the attempt and
                        // the ms timestamp of the next try drive the banner
                        // (live countdown in QML).
                        if stream.current_session == Some(d.sessionID.as_str()) {
                            log::info!("session retry #{attempt} at {next}: {message}");
                        }
                        SessionStatus::Retry {
                            attempt,
                            message,
                            next,
                        }
                    }
                    v2::SessionStatusValue::Unknown => return true,
                };
                set_turn_status(state, stream, &d.sessionID, status);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        // ── permissions ───────────────────────────────────────────────
        //
        // `permission.asked` carries the whole request (`Permission.Request`),
        // `permission.replied` only its id.
        k::PERMISSION_ASKED => match from_data::<crate::types::v2::permission::PermissionRequest>(env) {
            Ok(d) => {
                state.permissions.push(d);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::PERMISSION_REPLIED => match from_data::<v2::PermissionRepliedData>(env) {
            Ok(d) => {
                state.permissions.pop(&d.request_id);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        // ── forms (opencode v2 replaces the v1 question model) ───────
        //
        // `form.created` carries the whole form (`{form: Form.Info}`), the
        // settled events carry only the form id. The queue is the UI's source
        // of truth — the worker snapshots it into the shared buffer for QML.
        k::FORM_CREATED => match from_data::<v2::FormCreatedData>(env) {
            Ok(d) => {
                state.forms.push(d.form);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        k::FORM_REPLIED | k::FORM_CANCELLED => match from_data::<v2::FormResolvedData>(env) {
            Ok(d) => {
                state.forms.pop(&d.id);
                true
            }
            Err(e) => from_data_error(env, &e),
        },
        // ── session errors ────────────────────────────────────────────
        //
        // `session.error` carries a structured error (`{type, message}`). The
        // permission-related one matters for the queue: `permission.rejected`
        // means the model gave up on the request, so the pending card must
        // not stay on screen (the server's list is the authority — the poll
        // would drop it too, but the card would linger until then).
        k::SESSION_ERROR => {
            // A failed turn must not leave the session busy: without a
            // follow-up event the composer would stay disabled. Idle here; a
            // retryable failure arrives as its own `session.status` afterwards.
            if let Some(sid) = env.data.get(k::SESSION_ID).and_then(|v| v.as_str()) {
                set_turn_status(state, stream, sid, SessionStatus::Idle);
            }
            let err = env.data.get(k::ERROR).cloned().unwrap_or_default();
            let err_type = err.get(k::TYPE).and_then(|v| v.as_str()).unwrap_or("");
            if err_type == k::PERMISSION_REJECTED {
                let session = env
                    .data
                    .get(k::SESSION_ID)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                state.permissions.clear_session(&session);
                log::info!("permission rejected: очередь очищена для {session:?}");
            } else if !is_aborted_error(Some(&err)) {
                on_session_error_v2(stream, Some(&err));
            }
            false
        }
        // ── notifications we do not render ────────────────────────────
        k::SERVER_CONNECTED => false,
        // Everything else is a v2 event with no UI handling. Recognised types
        // (see `RECOGNISED_V2`) are ignored silently; a genuinely unknown type
        // is reported once (never dropped). The completeness test keeps
        // `RECOGNISED_V2` in lockstep with the server registry.
        _ => {
            if !is_recognised_v2(kind) {
                note_unimplemented_v2(kind);
            }
            false
        }
    }
}

/// Deserialise an envelope's `data` into a typed v2 body. A malformed body is
/// reported like a parse error, not silently ignored.
fn from_data<T: serde::de::DeserializeOwned>(env: &EventEnvelope) -> Result<T, String> {
    serde_json::from_value(env.data.clone()).map_err(|e| format!("data: {e}"))
}

/// Log a malformed v2 body once per event type and keep going.
fn from_data_error(env: &EventEnvelope, err: &str) -> bool {
    log::warn!("v2 event '{}' has an unparseable body ({err})", env.kind);
    false
}

/// v2 answer-delta: append to the live answer accumulator keyed by
/// `(assistantMessageID, ordinal)` and (throttled) mirror it to QML. Only
/// the shown session's deltas get here (`TURN_CONTENT_EVENTS`), including
/// those of a step that started before the session was shown.
fn on_v2_text_delta(stream: &mut StreamState<'_>, d: &crate::types::v2::event::TextDeltaData) {
    let key = v2_text_key(&d.assistant_message_id, d.ordinal);
    if stream.ended_in_history.contains(&key) {
        return;
    }
    let entry = stream.text_live.entry(key.clone()).or_default();
    entry.push_str(&d.delta);
    if entry.trim().is_empty() {
        return;
    }
    let now = now_ms();
    if now.saturating_sub(*stream.last_answer_push) < REASONING_LIVE_MS {
        return;
    }
    *stream.last_answer_push = now;
    if let Ok(mut q) = stream.pending.lock() {
        q.push(proto_live_line(now, ANSWER_LIVE_TAG, entry.trim_end(), &key));
    }
}

/// v2 answer-end: the block's exact final text replaces the live-grown one in
/// the accumulator. The QML-facing final line is emitted by the worker loop
/// (`TurnState::on_v2_event`), which owns the per-turn text bookkeeping.
fn on_v2_text_ended(stream: &mut StreamState<'_>, d: &crate::types::v2::event::TextEndedData) {
    let key = v2_text_key(&d.assistant_message_id, d.ordinal);
    if stream.text_live.contains_key(&key) {
        stream.text_live.insert(key, d.text.clone());
    }
}

/// v2 reasoning-delta: same as the answer path but into the think accumulator.
fn on_v2_reasoning_delta(
    stream: &mut StreamState<'_>,
    d: &crate::types::v2::event::TextDeltaData,
) {
    let key = v2_reasoning_key(&d.assistant_message_id, d.ordinal);
    if stream.ended_in_history.contains(&key) {
        return;
    }
    let entry = stream.reasonings.entry(key.clone()).or_default();
    entry.push_str(&d.delta);
    if entry.trim().is_empty() {
        return;
    }
    let now = now_ms();
    if now.saturating_sub(*stream.last_reasoning_push) < REASONING_LIVE_MS {
        return;
    }
    *stream.last_reasoning_push = now;
    stream.live_reasoned_ids.insert(key.clone());
    if let Ok(mut q) = stream.pending.lock() {
        q.push(proto_live_line(now, THINK_LIVE_TAG, entry.trim_end(), &key));
    }
}

/// v2 reasoning-end: finalise the block in the accumulator (the worker loop
/// emits the QML-facing final line via `TurnState::on_v2_event`).
fn on_v2_reasoning_ended(
    stream: &mut StreamState<'_>,
    d: &crate::types::v2::event::TextEndedData,
) {
    let key = v2_reasoning_key(&d.assistant_message_id, d.ordinal);
    stream.reasonings.insert(key, d.text.clone());
}

/// v2 `session.compaction.started` — announce once for the shown session and
/// raise the "compacting" banner (mirrors the v1 `message.part.updated`
/// compaction part handling).
fn on_compaction_started_v2(stream: &mut StreamState<'_>, session_id: &str) {
    if stream.current_session != Some(session_id) {
        return;
    }
    if let Ok(mut g) = stream.compacting.lock() {
        *g = true;
    }
    if stream.compaction_seen.as_deref() != Some(session_id) {
        *stream.compaction_seen = Some(session_id.to_string());
        if let Ok(mut q) = stream.pending.lock() {
            q.push(svc_line(now_ms(), crate::i18n::K_COMPACTING, &[]));
        }
    }
}

/// Stable bubble key for the growing v2 compaction summary. Reuses the live
/// answer mechanism (`[[answerlive]]` + `[[p:<key>]]`) so the summary bubble
/// grows in place exactly like a normal answer and, like v1, can be replaced by
/// the final text in the same bubble.
fn v2_compaction_key(session_id: &str) -> String {
    format!("compact:{session_id}")
}

/// v2 `session.compaction.delta` — the growing summary. Mirror it to QML as a
/// live answer bubble (throttled), keyed so the text replace-in-place works.
fn on_compaction_delta_v2(stream: &mut StreamState<'_>, d: &crate::types::v2::event::CompactionDeltaData) {
    if stream.current_session != Some(d.session_id.as_str()) {
        return;
    }
    let key = v2_compaction_key(&d.session_id);
    let entry = stream.text_live.entry(key.clone()).or_default();
    entry.push_str(&d.text);
    if entry.trim().is_empty() {
        return;
    }
    let now = now_ms();
    if now.saturating_sub(*stream.last_answer_push) < REASONING_LIVE_MS {
        return;
    }
    *stream.last_answer_push = now;
    if let Ok(mut q) = stream.pending.lock() {
        q.push(proto_live_line(now, ANSWER_LIVE_TAG, entry.trim_end(), &key));
    }
}

/// v2 `session.compaction.ended` — push the exact final summary text into the
/// live bubble (so it matches even if trailing deltas were throttled) and record
/// the session for the caller to reload (mirrors v1 `session.compacted`).
fn on_compaction_ended_v2(stream: &mut StreamState<'_>, d: &crate::types::v2::event::CompactionEndedData) {
    if stream.current_session == Some(d.session_id.as_str()) && !d.text.trim().is_empty() {
        let key = v2_compaction_key(&d.session_id);
        stream.text_live.insert(key.clone(), d.text.clone());
        if let Ok(mut q) = stream.pending.lock() {
            q.push(proto_live_line(now_ms(), ANSWER_LIVE_TAG, d.text.trim_end(), &key));
        }
    }
    *stream.compacted = Some(d.session_id.clone());
    if stream.current_session == Some(d.session_id.as_str()) {
        if let Ok(mut g) = stream.compacting.lock() {
            *g = false;
        }
    }
}

/// v2 `session.compaction.failed`. A `compaction.unavailable` ("Nothing to
/// compact yet") is a benign no-op, not a failure: show it as a plain
/// informational feed line and leave the status alone (v1 parity — the message
/// is informative, the red error banner is not). Any other error is surfaced.
fn on_compaction_failed_v2(stream: &mut StreamState<'_>, d: &crate::types::v2::event::CompactionFailedData) {
    if stream.current_session == Some(d.session_id.as_str()) {
        if let Ok(mut g) = stream.compacting.lock() {
            *g = false;
        }
    }
    if is_compaction_unavailable(&d.error) {
        let msg = human_session_error_value(Some(&d.error));
        if !msg.is_empty() {
            if let Ok(mut q) = stream.pending.lock() {
                q.push(svc_line(now_ms(), crate::i18n::K_COMPACTION_UNAVAILABLE, &[msg]));
            }
        }
        return;
    }
    on_session_error_v2(stream, Some(&d.error));
}

/// True when a v2 structured error is the benign "nothing to compact yet"
/// (`{type:"compaction.unavailable", …}`).
fn is_compaction_unavailable(error: &serde_json::Value) -> bool {
    use crate::types::v2::keys as k;
    error.get(k::TYPE).and_then(|v| v.as_str()) == Some(k::ERR_COMPACTION_UNAVAILABLE)
}

/// Extract `(providerID, id)` from a `session.step.started` `model` value
/// (`Model.Ref`), if present and complete. Returns `None` when absent/blank.
fn record_step_model(model: Option<&serde_json::Value>) -> Option<(String, String)> {
    use crate::types::v2::keys as k;
    let m = model?;
    let provider = m.get(k::PROVIDER_ID)?.as_str()?.to_string();
    let id = m.get(k::ID)?.as_str()?.to_string();
    if provider.is_empty() || id.is_empty() {
        return None;
    }
    Some((provider, id))
}

/// `type` of a v2 structured error (`{type, message, …}`).
fn error_type(error: Option<&serde_json::Value>) -> Option<&str> {
    use crate::types::v2::keys as k;
    error.and_then(|e| e.get(k::TYPE)).and_then(|v| v.as_str())
}

/// v2 `session.error`-equivalent: surface a structured error as a feed line.
/// Key and routing failures get their own text that says what to do.
fn on_session_error_v2(stream: &mut StreamState<'_>, error: Option<&serde_json::Value>) {
    use crate::types::v2::keys as k;
    let msg = human_session_error_value(error);
    if msg.is_empty() {
        return;
    }
    log::error!("v2 session error: {msg}");
    let (code, key) = match error_type(error) {
        Some(k::ERR_PROVIDER_AUTH) => (ec::E_PROVIDER_KEY_REJECTED, crate::i18n::K_PROVIDER_KEY_REJECTED),
        Some(k::ERR_PROVIDER_NO_ROUTE) => (ec::E_MODEL_UNAVAILABLE, crate::i18n::K_MODEL_UNAVAILABLE),
        _ => (ec::E_SERVER_ERROR, crate::i18n::K_SERVER_ERROR),
    };
    if let Ok(mut q) = stream.pending.lock() {
        q.push(err_line(now_ms(), code, key, &[msg]));
    }
    // Connection/stream errors set status to "error" from run_stream (SSE closed).
    // Session execution errors (including quota/free-usage) must not flip the header
    // indicator red — just show a red bubble in the feed (v1 behavior).
}

/// True when a v2 structured error marks a user-initiated abort
/// (`{type:"aborted", …}`). Such a stop is a clean interrupt, not a failure, so
/// it must not raise the error banner (v1 parity).
fn is_aborted_error(error: Option<&serde_json::Value>) -> bool {
    use crate::types::v2::keys as k;
    error
        .and_then(|e| e.get(k::TYPE))
        .and_then(|v| v.as_str())
        == Some(k::ERR_ABORTED)
}

/// Human-readable text from a v2 structured error (`{type, message, status?}`).
fn human_session_error_value(error: Option<&serde_json::Value>) -> String {
    use crate::types::v2::keys as k;
    let Some(e) = error else {
        return String::new();
    };
    if let Some(m) = e.get(k::MESSAGE).and_then(|v| v.as_str()) {
        if !m.is_empty() {
            return m.to_string();
        }
    }
    String::new()
}

// v2 tool handlers: same ToolStore transitions as the v1 `on_tool_*`, but the
// v2 `data` uses `id` (not `callID`) and carries the v1 field-name-independent
// `input`/`content`/`error` shapes. Each transition also mirrors the new state
// into QML as a `[[tool]]` line, replace-in-place by callID on the QML side.
// Progress fires per output chunk and would spam the feed, so it pushes a
// line only when it first names a subagent's session.
// v1 fed these rows via `MessagePartUpdated`; the push was lost in the v2 port.

/// Mirror the current ToolStore state of `id` into the QML feed.
fn push_tool_line(state: &DispatcherState, stream: &StreamState<'_>, id: &str) {
    let Some(st) = state.tools.state_of(id) else {
        return;
    };
    let name = state.tools.name_of(id).unwrap_or("");
    let child_session = state.tools.child_session_of(id).unwrap_or("");
    if let Ok(mut q) = stream.pending.lock() {
        q.push(crate::markers::proto_tool_line(
            now_ms(),
            id,
            name,
            st.ui_status(),
            &st.description(),
            child_session,
        ));
    }
}

/// Record the child session a subagent call's event names (`data.metadata`).
/// Returns whether that changed what the call's row shows.
fn note_child_session(state: &mut DispatcherState, id: &str, data: &serde_json::Value) -> bool {
    let name = state.tools.name_of(id).unwrap_or("");
    let Some(session) = crate::types::v2::message::subagent_session(name, data.get(k::METADATA)) else {
        return false;
    };
    let session = session.to_string();
    state.tools.set_child_session(id, &session)
}

fn on_tool_input_started_v2(
    state: &mut DispatcherState,
    stream: &StreamState<'_>,
    id: &str,
    name: &str,
) {
    state.tools.upsert(
        id.to_string(),
        name.to_string(),
        ToolState::Pending {
            input: serde_json::Value::Null,
        },
    );
    push_tool_line(state, stream, id);
}

fn on_tool_input_delta_v2(state: &mut DispatcherState, id: &str, delta: &str) {
    if state.tools.name_of(id).is_none() {
        state.tools.ensure(id, "");
    }
    let prev = state.tools.input_of(id);
    let mut s = prev.as_str().unwrap_or("").to_string();
    s.push_str(delta);
    state.tools.set_state(
        id,
        ToolState::Pending {
            input: serde_json::Value::String(s),
        },
    );
}

fn on_tool_input_ended_v2(
    state: &mut DispatcherState,
    stream: &StreamState<'_>,
    id: &str,
    text: &str,
) {
    if state.tools.name_of(id).is_none() {
        state.tools.ensure(id, "");
    }
    let input = serde_json::from_str(text)
        .unwrap_or_else(|_| serde_json::Value::String(text.to_string()));
    state.tools.set_state(id, ToolState::Pending { input });
    push_tool_line(state, stream, id);
}

fn on_tool_called_v2(
    state: &mut DispatcherState,
    stream: &StreamState<'_>,
    id: &str,
    data: &serde_json::Value,
) {
    let name = state.tools.name_of(id).unwrap_or("").to_string();
    let input = data
        .get(k::INPUT)
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    // `name` is not in `tool.called`; keep the one learned at input.started.
    if name.is_empty() {
        state.tools.ensure(id, "");
    }
    state.tools.set_state(id, ToolState::Running { input });
    push_tool_line(state, stream, id);
}

/// Progress fires per output chunk, so it pushes a row only when it names
/// the subagent's session for the first time: the row can open it then,
/// while the subagent still works.
fn on_tool_progress_v2(
    state: &mut DispatcherState,
    stream: &StreamState<'_>,
    id: &str,
    data: &serde_json::Value,
) {
    if state.tools.name_of(id).is_none() {
        return;
    }
    let input = state.tools.input_of(id);
    state.tools.set_state(id, ToolState::Running { input });
    if note_child_session(state, id, data) {
        push_tool_line(state, stream, id);
    }
}

fn on_tool_success_v2(
    state: &mut DispatcherState,
    stream: &StreamState<'_>,
    id: &str,
    data: &serde_json::Value,
) {
    let input = state.tools.input_of(id);
    let title = short_input(&input)
        .or_else(|| state.tools.name_of(id).map(str::to_string))
        .unwrap_or_else(|| k::DEFAULT_TOOL_TITLE.to_string());
    let output = data
        .get(k::CONTENT)
        .map(content_to_string)
        .unwrap_or_default();
    state.tools.set_state(
        id,
        ToolState::Completed {
            input,
            output,
            title,
        },
    );
    note_child_session(state, id, data);
    push_tool_line(state, stream, id);
}

fn on_tool_failed_v2(
    state: &mut DispatcherState,
    stream: &StreamState<'_>,
    id: &str,
    data: &serde_json::Value,
) {
    let input = state.tools.input_of(id);
    let error = data
        .get(k::ERROR)
        .map(content_to_string)
        .unwrap_or_default();
    state.tools.set_state(id, ToolState::Error { input, error });
    note_child_session(state, id, data);
    push_tool_line(state, stream, id);
}

/// Every v2 event type this client consciously knows about — either handled by
/// a dedicated arm in `dispatch_v2`, or recognised and deliberately ignored.
///
/// This is the strict-gate source of truth for
/// `types::v2::tests::every_2_6_7_event_is_recognised`: that test asserts the
/// set below is *exactly* the event registry of the vendored opencode fixture
/// (`tests/fixtures/v2-events-2.6.7.txt`). A new upstream event (or a renamed
/// one) makes the test fail, so drift is caught at build time rather than by a
/// silent `note_unimplemented_v2` warning at runtime.
///
/// Keep in sync with `types::v2::keys` (each entry is one of those constants)
/// and refresh the fixture via `scripts/gen-v2-fixtures.sh` when bumping
/// opencode. See `vault/Разведка-v2.md` §10.
pub const RECOGNISED_V2: &[&str] = &[
    // Turn / step / text / reasoning
    k::STEP_STARTED,
    k::STEP_ENDED,
    k::STEP_STREAMED,
    k::STEP_FAILED,
    k::TEXT_STARTED,
    k::TEXT_DELTA,
    k::TEXT_ENDED,
    k::REASONING_STARTED,
    k::REASONING_DELTA,
    k::REASONING_ENDED,
    // Tool calls
    k::TOOL_INPUT_STARTED,
    k::TOOL_INPUT_DELTA,
    k::TOOL_INPUT_ENDED,
    k::TOOL_CALLED,
    k::TOOL_PROGRESS,
    k::TOOL_SUCCESS,
    k::TOOL_FAILED,
    // Tool diagnostics (no UI effect)
    k::TOOL_EXECUTION,
    k::TOOL_INPUT_INCOMPLETE,
    k::TOOL_INPUT_JSON,
    k::TOOL_INTERRUPTED,
    k::TOOL_RESULT_MISSING,
    // Compaction (session-scoped + top-level)
    k::COMPACTION_STARTED,
    k::COMPACTION_DELTA,
    k::COMPACTION_ENDED,
    k::COMPACTION_FAILED,
    k::COMPACTION_JOB_FAILED,
    k::COMPACTION_JOB_INTERRUPTED,
    k::COMPACTION_JOB_UNAVAILABLE,
    // Session lifecycle / metadata
    k::SESSION_CREATED,
    k::SESSION_UPDATED,
    k::SESSION_FORKED,
    k::SESSION_VIEWED,
    k::SESSION_ARCHIVED,
    k::SESSION_UNARCHIVED,
    k::SESSION_DIFF,
    k::SESSION_ERROR,
    k::SESSION_PERMISSIONS,
    k::SESSION_RETRY_SCHEDULED,
    k::SESSION_SKILL_ACTIVATED,
    k::SESSION_INSTRUCTIONS_UPDATED,
    k::SESSION_METADATA_UPDATED,
    k::RENAMED,
    k::MOVED,
    k::DELETED,
    k::IDLE,
    k::STATUS,
    k::AGENT_SELECTED,
    k::MODEL_SELECTED,
    k::MESSAGE_CONTENT_UPDATED,
    k::USAGE_RECORDED,
    k::USAGE_UPDATED,
    k::EXECUTION_STARTED,
    k::EXECUTION_FAILED,
    k::EXECUTION_INTERRUPTED,
    k::EXECUTION_SUCCEEDED,
    // Session inbox (durable prompt queue)
    k::SESSION_INBOX_ENQUEUED,
    k::SESSION_INBOX_DELIVERED,
    k::SESSION_INBOX_CANCELLED,
    k::SESSION_INBOX_DELIVERY_CHANGED,
    // Revert / shell / synthetic
    k::REVERT_STAGED,
    k::REVERT_CLEARED,
    k::REVERT_COMMITTED,
    k::SHELL_STARTED,
    k::SHELL_ENDED,
    k::SHELL_CREATED,
    k::SHELL_DELETED,
    k::SHELL_EXITED,
    k::SYNTHETIC,
    // Catalog / config invalidation
    k::PROJECT_UPDATED,
    k::INTEGRATION_UPDATED,
    k::PROVIDER_UPDATED,
    k::MODEL_UPDATED,
    k::AGENT_UPDATED,
    k::COMMAND_UPDATED,
    k::SKILL_UPDATED,
    k::WEBSEARCH_UPDATED,
    k::REFERENCE_UPDATED,
    k::PLUGIN_UPDATED,
    k::SDK_PLUGIN_UPDATED,
    k::CONFIG_UPDATED,
    k::CREDENTIAL_UPDATED,
    k::CREDENTIAL_SWITCHED,
    k::INSTRUCTION_DISCOVERY_UPDATED,
    k::MODELS_DEV_REFRESHED,
    k::WELLKNOWN_UPDATED,
    k::LSP_UPDATED,
    k::VCS_BRANCH_UPDATED,
    k::MCP_TOOLS_CHANGED,
    k::MCP_PROMPTS_CHANGED,
    k::MCP_RESOURCES_CHANGED,
    k::MCP_STATUS_CHANGED,
    k::FILE_EDITED,
    k::FILESYSTEM_CHANGED,
    k::COMMAND_EXECUTED,
    k::INSTALLATION_UPDATED,
    k::INSTALLATION_UPDATE_AVAILABLE,
    // Message lifecycle (v1 names, still on the bus)
    k::MESSAGE_UPDATED,
    k::MESSAGE_REMOVED,
    k::MESSAGE_PART_UPDATED,
    k::MESSAGE_PART_DELTA,
    k::MESSAGE_PART_REMOVED,
    // Provider diagnostics
    k::PROVIDER_AUTH,
    k::PROVIDER_CONTENT_FILTER,
    k::PROVIDER_NO_ROUTE,
    k::PROVIDER_UNKNOWN,
    k::PROVIDER_UNSUPPORTED_OPERATION,
    // PTY / persistent PTY
    k::PTY_CREATED,
    k::PTY_UPDATED,
    k::PTY_DELETED,
    k::PTY_EXITED,
    k::PERSISTENT_PTY_ADDED,
    k::PERSISTENT_PTY_REMOVED,
    // Permissions / forms / server
    // NOTE: the v1 question model (`question.asked` & co) is NOT in the 2.x
    // event registry — opencode v2 asks with forms — so it is gone entirely.
    k::PERMISSION_ASKED,
    k::PERMISSION_REPLIED,
    k::PERMISSION_REJECTED,
    k::FORM_CREATED,
    k::FORM_REPLIED,
    k::FORM_CANCELLED,
    k::SERVER_CONNECTED,
    // Turn / queue
    k::TURN_IDLE,
    k::TURN_SEND,
    k::TURN_DURATION,
    k::QUEUED_PROMPTS,
    // Workspace / worktree
    k::WORKSPACE_READY,
    k::WORKSPACE_FAILED,
    k::WORKSPACE_STATUS,
    k::WORKTREE_READY,
    k::WORKTREE_FAILED,
    k::WORKTREE_RESOLVED,
    k::WORKTREE_UPDATED,
    // TUI-driven (no effect in this client)
    k::TUI_COMMAND_EXECUTE,
    k::TUI_PROMPT_APPEND,
    k::TUI_SESSION_SELECT,
    k::TUI_TOAST_SHOW,
    // UI / transport / rpc internals
    k::CLIENT_CONNECTION,
    k::GLOBAL_DISPOSED,
    k::LOCATION_SHUTDOWN,
    k::LOG_SYNCED,
    k::RPC_INTERNAL,
    k::RESPONSE_CREATE,
    k::RESPONSE_OUTPUT_ITEM_DONE,
    k::STREAM_PATCH,
    k::STREAM_SUBAGENT,
    k::STREAM_VIEW,
    k::UI_ARROW,
    k::UI_CLICK,
    k::UI_ENTER,
    k::UI_FOCUS,
    k::UI_MOUSE,
    k::UI_PRESS,
    k::UI_RESIZE,
    k::UI_TYPE,
    // Added in opencode 2.2–2.6 (recognised; no dedicated UI handling yet)
    k::ARTIFACT_UPDATED,
    k::ATTACH_CLOSED,
    k::ATTACH_STARTED,
    k::EXPERIMENTAL_JOB_UPDATED,
    k::EXPERIMENTAL_MCP_EVENT,
    k::EXPERIMENTAL_MCP_SUBSCRIPTION_CHANGED,
    k::EXPERIMENTAL_PUSH_UPDATED,
    k::EXPERIMENTAL_SPACE_DELETED,
    k::EXPERIMENTAL_SPACE_RESYNC,
    k::EXPERIMENTAL_SPACE_UPDATED,
    k::MCP_SKILLS_CHANGED,
    k::NAVIGATE_PATH,
    k::OPEN_CONNECTED,
    k::OPEN_FAILED,
    k::OPEN_STARTED,
    k::PERMISSIONS_FAILED,
    k::PERSISTENT_PTY_UPDATED,
    k::PROVIDER_INTERNAL,
    k::PROVIDER_INVALID_OUTPUT,
    k::PROVIDER_INVALID_REQUEST,
    k::PROVIDER_QUOTA,
    k::PROVIDER_RATE_LIMIT,
    k::PROVIDER_TIMEOUT,
    k::PROVIDER_TRANSPORT,
    k::READ_SETTLED,
    k::READ_STARTED,
    k::REQUEST_CANCELLED,
    k::REQUEST_DISPATCH_FAILED,
    k::REQUEST_SETTLED,
    k::REQUEST_STARTED,
    k::REQUEST_TIMED_OUT,
    k::RESPONSE_FUNCTION_CALL_ARGUMENTS_DELTA,
    k::SESSION_ASSET_ADDED,
    k::SESSION_ASSET_REMOVED,
    k::SESSION_ASSET_UPDATED,
    k::SESSION_STEP_FIRST_TOKEN,
    k::SESSION_TOOL_DURABLE,
    k::SHELL_SELECT_UPDATED,
    k::SOCKET_CLOSED,
    k::SOCKET_ERRORED,
    k::STATE_UPDATED,
    k::TABS_FOCUS,
    k::TUNNEL_CLOSED,
    k::WRITE_SETTLED,
    k::WRITE_STARTED,
];

/// Is `kind` an event type this client knows about (handled or intentionally
/// ignored)? Backs the `dispatch_v2` fallback so only genuinely unknown types
/// are reported.
pub fn is_recognised_v2(kind: &str) -> bool {
    RECOGNISED_V2.contains(&kind)
}

/// Logs (once per event type) that a v2 event is not implemented in the UI.
fn note_unimplemented_v2(kind: &str) {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};

    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let first_time = seen
        .lock()
        .map(|mut set| set.insert(kind.to_string()))
        .unwrap_or(true);
    if first_time {
        log::warn!("v2 event '{kind}' is not implemented in the UI yet — dispatch ignores it");
    } else {
        log::debug!("v2 event '{kind}' (not implemented) ignored again");
    }
}

/// A short human label pulled from a tool-call input (command / path / …).
fn short_input(input: &serde_json::Value) -> Option<String> {
    use crate::types::keys as k;
    for key in [
        k::COMMAND,
        k::FILE_PATH,
        k::PATH,
        k::PATTERN,
        k::QUERY,
        k::URL,
        k::PROMPT,
        k::DESCRIPTION,
    ] {
        if let Some(s) = input.get(key).and_then(|v| v.as_str()) {
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

/// Render a tool `content`/`error` value: plain string as-is, an array of
/// `{"text": …}` parts joined, anything else as compact JSON.
fn content_to_string(v: &serde_json::Value) -> String {
    use crate::types::keys as k;
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        serde_json::Value::Array(items) => items
            .iter()
            .map(|it| {
                it.get(k::TEXT)
                    .and_then(|t| t.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| it.to_string())
            })
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

#[derive(Default)]
pub struct DispatcherState {
    pub sessions: std::collections::HashMap<String, SessionFsm>,
    /// Current model per session — `(providerID, modelID)`.
    ///
    /// `GET /api/session[/{id}]` includes `model` only once a model is bound to
    /// the session; a fresh/unset session has none. We record the model from the
    /// events that carry it (`session.model.selected`, `session.step.started`)
    /// and the worker also seeds it from history, so the sessions list / picker
    /// can show a current model even before the server list would.
    pub session_models: std::collections::HashMap<String, (String, String)>,
    pub tools: ToolStore,
    /// The session each subagent call was seen to start, by the call's
    /// session, then its id (the model provider's, so unique in its session
    /// only). Kept over session switches: the server stores a running call
    /// without it, so a history loaded while the subagent works cannot name
    /// it. Other tools' calls may be in it too; it is read for subagent calls
    /// only.
    pub subagent_sessions: std::collections::HashMap<String, std::collections::HashMap<String, String>>,
    pub permissions: PermissionQueue,
    pub forms: FormQueue,
    /// Pending input of the shown session.
    pub inbox: crate::state::inbox::PendingInbox,
}

pub type SharedState = Arc<Mutex<DispatcherState>>;
