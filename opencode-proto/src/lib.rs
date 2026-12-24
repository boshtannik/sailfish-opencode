//! Worker <-> QML protocol: the single place describing the service
//! prefixes/labels used in chat feed lines, plus helpers that build lines.
//!
//! This crate is intentionally dependency-free so the protocol can be unit
//! tested on a normal host (`cargo test -p opencode-proto` / `make test`),
//! unlike `opencode-client`, which needs the SailfishOS cross toolchain.
//!
//! Mirrored on the QML side in `opencode-client/qml/harbour-opencode.qml`
//! (readonly constants `kTsOpen`, `kTsClose`, `kThinkTag`, `kUserPrefix`,
//! `kSvcOpen`, `kErrOpen`, `kTagClose`, `kErrTag`, `kSttTag`, `kTtsTag`,
//! `kTtsStopTag`, `kSttDoneTag`, `kArgSep`, `kMsgIdOpen`, `kRevertedTag`,
//! `kRestoreDraftTag`, `kInboxState*`, `kToolTag`, `kPartIdOpen`,
//! `kClearFeedTag`, `kErrOpen`, `kQuietErrOpen`, plus helpers
//! `stripTs`, `lineIs`, `partIdOf`, `stripPartId`, `liveIndexOf`). Keep both
//! files in sync: only change a marker here and in the QML mirror.

/// Line timestamp opener: `[[t:<ms>]]`.
pub const TS_OPEN: &str = "[[t:";
/// Line timestamp closer: `]]`.
pub const TS_CLOSE: &str = "]]";
/// Model-reasoning label. Placed AFTER the timestamp, BEFORE the answer text.
pub const THINK_TAG: &str = "[[think]]";
/// Live model-reasoning update. The worker streams `message.part.delta` chunks
/// as `[[thinklive]]<text>[[p:<partID>]]`; QML replaces the bubble carrying that
/// `partID` in place (or starts a new one), so thinking is visible WHILE the
/// model works. At `message.part.updated`/idle the worker sends the final
/// reasoning once more with the SAME `partID` — never duplicated.
pub const THINK_LIVE_TAG: &str = "[[thinklive]]";
/// Live answer update. The worker streams `message.part.delta` chunks of every
/// answer text part as `[[answerlive]]<text>[[p:<partID>]]` (reasoning, if any,
/// travels in separate `type:"reasoning"` parts as `[[thinklive]]`). QML
/// replaces the bubble carrying that `partID` in place, so the answer is visible
/// WHILE the model types — the same way opencode's TUI renders a text part on
/// each delta. The `partID` is what makes the replacement position-independent:
/// the text-end re-push can land after interleaved tool rows and still edits the
/// right bubble (a position-based heuristic used to append a duplicate).
pub const ANSWER_LIVE_TAG: &str = "[[answerlive]]";
/// Part-id marker appended to the TAIL of a live line:
/// `[[answerlive]]<text>[[p:<partID>]]`. QML reads it to find the exact bubble
/// to replace regardless of how many other lines landed in between. Mirrored as
/// `kPartIdOpen` in the QML, parsed by `partIdOf`/`liveIndexOf` there.
pub const PART_ID_OPEN: &str = "[[p:";
/// User-line prefix (goes after the timestamp).
pub const USER_PREFIX: &str = ">>> ";
/// Message-id marker, appended to the TAIL of a user-history line:
/// `[[t:<ms>]]>>> <text>[[m:<messageID>]]`. The id is the server `messageID`,
/// needed to offer revert/fork on that bubble. Only the worker attaches it
/// (from history, and when the server delivers a prompt).
pub const MSG_ID_OPEN: &str = "[[m:";
/// Control line carrying the session revert flag (`[[reverted]]<0|1>`): QML
/// shows a "Restore" banner while the tail is reverted.
pub const REVERTED_TAG: &str = "[[reverted]]";
/// Control line giving a cancelled prompt's text back to the composer
/// (`[[draft]]<text>`); QML appends it to whatever is being typed.
pub const RESTORE_DRAFT_TAG: &str = "[[draft]]";
/// Tool-call line, rendered INLINE in the transcript (like opencode's TUI):
/// `[[t:<ms>]][[tool]]<callID>\u001f<name>\u001f<status>\u001f<text>\u001f<session>`.
/// The worker re-emits it on EVERY state change; QML keeps one row per
/// `callID` and replaces it in place. `status` ∈ `running` | `completed` |
/// `error`; `text` is the command/path/pattern (newlines flattened);
/// `session` is the child session a subagent runs in, or empty.
pub const TOOL_OPEN: &str = "[[tool]]";
/// Model switch divider: `[[modelswitch]]<providerID>\u001f<modelID>\u001f<variant>`.
/// Rendered by QML as a slim "Switched to <model> · <reasoning>" row, both live
/// (`session.model.selected`) and from history (`model-switched` messages), so
/// the feed shows which model answered what. QML mirror: `kModelSwitchTag`.
pub const MODEL_SWITCH_TAG: &str = "[[modelswitch]]";
/// Prefix of an attachment line inside a user message ("📎 photo.jpg"), one
/// line per attached file under the prompt text. Used by the history feed and
/// by QML's local echo of a sent prompt (mirror: `kAttachmentPrefix`).
pub const ATTACHMENT_PREFIX: &str = "📎 ";
/// Recognized STT-text label (worker sends `[[stt]] <text>`).
pub const STT_TAG: &str = "[[stt]]";
/// Finished TTS-WAV label (worker sends `[[tts]]<path>`).
pub const TTS_TAG: &str = "[[tts]]";
/// Control: stop playback and drop the whole speech queue (worker emits when the
/// user starts dictating or presses a stop button; QML silences its player and
/// does not report the stop back as a finished playback).
pub const TTS_STOP_TAG: &str = "[[ttsstop]]";
/// Control: STT cycle finished (worker emits; QML stops the mic loader).
pub const STT_DONE_TAG: &str = "[[sttdone]]";
/// Control: drop the whole visible transcript (`[[clearfeed]]`). The worker
/// emits it right before loading a session's history, on an open and when
/// the server reports the session was compacted, so QML replaces the feed
/// instead of appending the loaded history to the old one.
pub const CLEAR_FEED_TAG: &str = "[[clearfeed]]";

// i18n tokens (see `i18n.rs`): the worker cannot call QML `qsTr`, so instead
// of building display text it emits a translation KEY plus placeholder args:
//   `[[t:<ms>]][[s:KEY]]`        service notice
//   `[[t:<ms>]][[s:KEY\u001fARG1]]`  notice with args (unit-separator)
//   `[[t:<ms>]][[e:CODE\u001fMODE\u001fKEY\u001fARG1]]` error (red bubble +
//   in-app notification). CODE is a stable append-only constant from
//   `error_codes.rs`; MODE is `report` (show code + report request) or
//   `guidance` (actionable guidance only, no code footer).
// QML resolves the active translation via `qsTr(key)` in `app.trSvc()`.
/// Service-notice token opener.
pub const SVC_OPEN: &str = "[[s:";
/// Error token opener (live error: red bubble + notification/sound).
pub const ERR_OPEN: &str = "[[e:";
/// Quiet error token opener: same payload/shape as `ERR_OPEN`, but rendered
/// as a red bubble WITHOUT re-notifying. Used for errors recovered from
/// session history, which were already shown when they originally happened
/// and must not ring/notify every time the session is reopened.
pub const QUIET_ERR_OPEN: &str = "[[q:";
/// Error-token mode: show/ask the user to report the error code.
pub const ERR_MODE_REPORT: &str = "report";
/// Error-token mode: guidance-only (no code/report footer).
pub const ERR_MODE_GUIDANCE: &str = "guidance";
/// Generic token closer (`]]`, same as the timestamp closer).
pub const TAG_CLOSE: &str = "]]";
/// Argument separator inside i18n tokens (unit separator; safe in chat lines).
pub const ARG_SEP: char = '\u{1f}';

/// Bubble marker for error lines. Built by QML only (red bubble styling);
/// the worker never sends it — it sends `[["e":…]]` tokens instead.
pub const ERR_TAG: &str = "[[e]]";

// ── Connection / Server daemon status ──────────────────────────────────────
/// Daemon connecting / negotiating SSE stream.
pub const STATUS_CONNECTING: &str = "connecting";
/// Daemon connected, SSE stream active, session idle.
pub const STATUS_IDLE: &str = "idle";
pub const STATUS_BUSY: &str = "busy";
/// Daemon / SSE connection broken.
pub const STATUS_ERROR: &str = "error";
/// Prefix for retry state: `retry|<next_ms>|<attempt>|<message>`.
pub const STATUS_RETRY_PREFIX: &str = "retry|";

// ── Pending inbox (worker → QML `inbox_json`) ──────────────────────────────
/// A prompt the client sent that the server has not confirmed yet.
pub const INBOX_STATE_SENDING: &str = "sending";
/// In the server's inbox, waiting for its delivery point.
pub const INBOX_STATE_PENDING: &str = "pending";
/// In the inbox with nothing running to deliver it (after a stop or a failure).
pub const INBOX_STATE_PAUSED: &str = "paused";
/// The user asked to cancel it; the server has not answered yet.
pub const INBOX_STATE_CANCELLING: &str = "cancelling";
/// The send failed; only the client knows the prompt.
pub const INBOX_STATE_FAILED: &str = "failed";

/// Strongly-typed connection lifecycle state of the background daemon / SSE stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerConnectionStatus {
    Connecting,
    Idle,
    Busy,
    Error,
    Retry {
        next: u64,
        attempt: u32,
        message: String,
    },
}

impl ServerConnectionStatus {
    pub fn as_base_str(&self) -> &str {
        match self {
            ServerConnectionStatus::Connecting => STATUS_CONNECTING,
            ServerConnectionStatus::Idle => STATUS_IDLE,
            ServerConnectionStatus::Busy => STATUS_BUSY,
            ServerConnectionStatus::Error => STATUS_ERROR,
            ServerConnectionStatus::Retry { .. } => STATUS_BUSY,
        }
    }

    pub fn to_status_string(&self) -> String {
        match self {
            ServerConnectionStatus::Connecting => STATUS_CONNECTING.to_string(),
            ServerConnectionStatus::Idle => STATUS_IDLE.to_string(),
            ServerConnectionStatus::Busy => STATUS_BUSY.to_string(),
            ServerConnectionStatus::Error => STATUS_ERROR.to_string(),
            ServerConnectionStatus::Retry { next, attempt, message } => {
                format!("{STATUS_RETRY_PREFIX}{next}|{attempt}|{message}")
            }
        }
    }
}

/// Build a feed line with a timestamp: `[[t:<ts>]]<body>`.
pub fn proto_line(ts: u64, body: &str) -> String {
    format!("{TS_OPEN}{ts}{TS_CLOSE}{body}")
}

/// Build a user feed line, appending the message-id marker when `id` is known:
/// `[[t:<ts>]]>>> <text>[[m:<id>]]`. An empty `id` yields a plain user line.
pub fn proto_user_line(ts: u64, id: &str, text: &str) -> String {
    let base = format!("{TS_OPEN}{ts}{TS_CLOSE}{USER_PREFIX}{text}");
    if id.is_empty() {
        base
    } else {
        format!("{base}{MSG_ID_OPEN}{id}{TAG_CLOSE}")
    }
}

/// User-message text with its attachments listed under it, one
/// [`ATTACHMENT_PREFIX`] line per file name.
pub fn user_text_with_attachments(text: &str, names: &[String]) -> String {
    let mut out = text.trim_end().to_string();
    for n in names {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(ATTACHMENT_PREFIX);
        out.push_str(n);
    }
    out
}

/// Build an inline tool-call line. Newlines and the arg separator are flattened
/// to spaces so the line survives the `\u001e`-joined / `\u001f`-split protocol.
/// `child_session` is the session a subagent runs in, or "".
pub fn proto_tool_line(ts: u64, call_id: &str, name: &str, status: &str, text: &str, child_session: &str) -> String {
    let flat = |s: &str| -> String {
        s.chars()
            .map(|c| if c == '\n' || c == '\r' || c == ARG_SEP { ' ' } else { c })
            .collect()
    };
    let body = format!(
        "{TOOL_OPEN}{call_id}{ARG_SEP}{name}{ARG_SEP}{status}{ARG_SEP}{}{ARG_SEP}{}",
        flat(text),
        flat(child_session)
    );
    proto_line(ts, &body)
}

/// Build a live answer/reasoning line:
/// `[[t:<ts>]]<tag><text>[[p:<partID>]]` (`tag` is [`ANSWER_LIVE_TAG`] or
/// [`THINK_LIVE_TAG`]). The trailing `partID` lets QML replace the exact bubble
/// for that part whatever else has been appended to the feed meanwhile — the
/// position-based replacement it replaces appended a duplicate final answer
/// whenever a tool row slipped in between the last delta and the text-end push.
pub fn proto_live_line(ts: u64, tag: &str, text: &str, part_id: &str) -> String {
    proto_line(ts, &format!("{tag}{text}{PART_ID_OPEN}{part_id}{TAG_CLOSE}"))
}

/// Build a model-switch divider line (see [`MODEL_SWITCH_TAG`]). An empty
/// `variant` means the server default.
pub fn proto_model_switch_line(ts: u64, provider: &str, model: &str, variant: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| if c == '\n' || c == '\r' || c == ARG_SEP { ' ' } else { c })
            .collect()
    };
    let body = format!(
        "{MODEL_SWITCH_TAG}{}{ARG_SEP}{}{ARG_SEP}{}",
        clean(provider),
        clean(model),
        clean(variant)
    );
    proto_line(ts, &body)
}
