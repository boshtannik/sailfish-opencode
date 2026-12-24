//! What each server event does to the dispatcher state and the QML feed.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use opencode_client::event::dispatcher::*;
use opencode_client::event::running_blocks::{BlockKind, RunningBlocks};
use opencode_client::state::session::SessionFsm;
use opencode_client::types::session::SessionStatus;
use opencode_client::types::v2::keys as k;
use opencode_client::types::v2::EventEnvelope;

/// Owns the accumulators a `StreamState` borrows, so tests do not repeat
/// the full field list. `stream()` borrows the fixture mutably; the borrow
/// ends with the returned value, so the test can read the accumulators
/// afterwards.
struct Fixture {
    pending: Mutex<Vec<String>>,
    status: Mutex<String>,
    compaction_messages: HashSet<String>,
    reasonings: HashMap<String, String>,
    reasoning_part_ids: HashSet<String>,
    live_reasoned_ids: HashSet<String>,
    last_reasoning_push: u64,
    text_live: HashMap<String, String>,
    last_answer_push: u64,
    compacted: Option<String>,
    compaction_seen: Option<String>,
    compacting: Mutex<bool>,
    inbox_stale: bool,
    running_blocks: RunningBlocks,
    ended_in_history: std::collections::HashSet<String>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            pending: Mutex::new(Vec::new()),
            status: Mutex::new(String::new()),
            compaction_messages: HashSet::new(),
            reasonings: HashMap::new(),
            reasoning_part_ids: HashSet::new(),
            live_reasoned_ids: HashSet::new(),
            last_reasoning_push: 0,
            text_live: HashMap::new(),
            last_answer_push: 0,
            compacted: None,
            compaction_seen: None,
            compacting: Mutex::new(false),
            inbox_stale: false,
            running_blocks: RunningBlocks::default(),
            ended_in_history: Default::default(),
        }
    }

    /// A `StreamState` over this fixture's accumulators. The shown session
    /// (if any) must outlive the borrow, hence the shared lifetime.
    fn stream<'a>(&'a mut self, current_session: Option<&'a str>) -> StreamState<'a> {
        StreamState {
            pending: &self.pending,
            status: &self.status,
            compaction_messages: &mut self.compaction_messages,
            reasonings: &mut self.reasonings,
            reasoning_part_ids: &self.reasoning_part_ids,
            live_reasoned_ids: &mut self.live_reasoned_ids,
            last_reasoning_push: &mut self.last_reasoning_push,
            text_live: &mut self.text_live,
            last_answer_push: &mut self.last_answer_push,
            current_session,
            compacted: &mut self.compacted,
            compaction_seen: &mut self.compaction_seen,
            compacting: &self.compacting,
            inbox_stale: &mut self.inbox_stale,
            running_blocks: &mut self.running_blocks,
            ended_in_history: &self.ended_in_history,
        }
    }
}

/// A v2 envelope carrying `data` as the body of a `kind` event.
fn envelope(kind: &str, data: serde_json::Value) -> EventEnvelope {
    EventEnvelope {
        id: "evt".to_string(),
        kind: kind.to_string(),
        created: 0,
        data,
        location: None,
        metadata: None,
        durable: None,
    }
}

/// A v2 text/reasoning delta body. v2 has no part id: the QML bubble is
/// keyed by `(assistantMessageID, ordinal)`.
fn text_delta(kind: &str, message: &str, ordinal: i64, text: &str) -> EventEnvelope {
    envelope(
        kind,
        serde_json::json!({
            "sessionID": "ses", "assistantMessageID": message, "ordinal": ordinal, "delta": text
        }),
    )
}

/// Dispatch `env` with a throwaway dispatcher state.
fn dispatch(stream: &mut StreamState<'_>, env: &EventEnvelope) {
    dispatch_v2(env, &mut DispatcherState::default(), stream);
}

/// The live answer line MUST carry the block key so QML can edit the exact
/// bubble in place, position-independently (the duplicate-bubble fix). The
/// key is namespaced `t:` so it never collides with a reasoning block of
/// the same message (opencode numbers ordinals separately per part kind).
#[test]
fn answer_delta_line_carries_block_key() {
    let mut fx = Fixture::new();
    {
        let mut stream = fx.stream(Some("ses"));
        dispatch(&mut stream, &text_delta(k::TEXT_DELTA, "msg1", 0, "hello"));
    }
    let q = fx.pending.lock().unwrap();
    assert_eq!(q.len(), 1, "{q:?}");
    assert!(q[0].ends_with("[[answerlive]]hello[[p:t:msg1:0]]"), "{}", q[0]);
}

/// Reasoning deltas route to the think-live tag, same block-key shape,
/// namespaced `r:`.
#[test]
fn reasoning_delta_line_carries_block_key() {
    let mut fx = Fixture::new();
    {
        let mut stream = fx.stream(Some("ses"));
        dispatch(&mut stream, &text_delta(k::REASONING_DELTA, "msg1", 3, "why"));
    }
    let q = fx.pending.lock().unwrap();
    assert_eq!(q.len(), 1, "{q:?}");
    assert!(q[0].ends_with("[[thinklive]]why[[p:r:msg1:3]]"), "{}", q[0]);
}

/// A reasoning block and a text block of the same message BOTH start at
/// ordinal 0 (opencode numbers them per part kind). Their live keys must
/// differ, or the answer bubble replaces the think bubble in place
/// (the disappearing-think-bubble bug).
#[test]
fn reasoning_and_text_blocks_of_one_message_have_distinct_keys() {
    let mut fx = Fixture::new();
    {
        let mut stream = fx.stream(Some("ses"));
        dispatch(&mut stream, &text_delta(k::REASONING_DELTA, "msg1", 0, "think"));
        dispatch(&mut stream, &text_delta(k::TEXT_DELTA, "msg1", 0, "answer"));
    }
    assert!(fx.reasonings.contains_key("r:msg1:0"), "{:?}", fx.reasonings);
    assert!(fx.text_live.contains_key("t:msg1:0"), "{:?}", fx.text_live);
    let q = fx.pending.lock().unwrap();
    assert_eq!(q.len(), 2, "{q:?}");
    assert!(q[0].contains("[[thinklive]]"), "{}", q[0]);
    assert!(q[1].contains("[[answerlive]]"), "{}", q[1]);
}

/// `session.compaction.ended` records the session to reload, so the SSE
/// loop can rebuild the transcript (summary replaces the old turns)
/// without the user leaving and re-entering the chat.
#[test]
fn compaction_ended_records_the_session_to_reload() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let env = envelope(
        k::COMPACTION_ENDED,
        serde_json::json!({ "sessionID": "ses_compact", "reason": "auto", "text": "" }),
    );
    let mut state = DispatcherState::default();
    {
        let mut stream = fx.stream(None);
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    assert_eq!(fx.compacted.as_deref(), Some("ses_compact"));
}

/// A v2 permission request as the server sends it (`Permission.Request`).
fn permission_request(id: &str, session: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "sessionID": session,
        "action": "bash",
        "resources": ["rm -rf /tmp/x"],
        "save": ["bash"],
        "message": "Run it?",
        "source": { "type": "tool", "messageID": "msg_1", "id": "call_1" }
    })
}

/// `permission.asked` puts the whole request into the queue — the card
/// needs the action, the resources and the server's explanation.
#[test]
fn permission_asked_queues_the_request() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    let env = envelope(k::PERMISSION_ASKED, permission_request("per_1", "ses1"));
    {
        let mut stream = fx.stream(None);
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    let p = state.permissions.first().expect("the request is queued");
    assert_eq!(p.id, "per_1");
    assert_eq!(p.session_id, "ses1");
    assert_eq!(p.action, "bash");
    assert_eq!(p.resources, vec!["rm -rf /tmp/x".to_string()]);
    assert_eq!(p.message.as_deref(), Some("Run it?"));
    assert_eq!(p.source.as_ref().map(|s| s.id.as_str()), Some("call_1"));
}

/// The same request twice (the event and the poll) must not double the
/// card.
#[test]
fn permission_asked_is_not_duplicated() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    let env = envelope(k::PERMISSION_ASKED, permission_request("per_1", "ses1"));
    {
        let mut stream = fx.stream(None);
        assert!(dispatch_v2(&env, &mut state, &mut stream));
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    assert_eq!(state.permissions.pending.len(), 1);
}

/// `permission.replied` settles the request — the card must go away.
#[test]
fn permission_replied_drops_the_request() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    let asked = envelope(k::PERMISSION_ASKED, permission_request("per_1", "ses1"));
    let replied = envelope(
        k::PERMISSION_REPLIED,
        serde_json::json!({ "sessionID": "ses1", "requestID": "per_1", "reply": "once" }),
    );
    {
        let mut stream = fx.stream(None);
        assert!(dispatch_v2(&asked, &mut state, &mut stream));
        assert!(state.permissions.contains("per_1"));
        assert!(dispatch_v2(&replied, &mut state, &mut stream));
    }
    assert!(!state.permissions.contains("per_1"));
}

/// `session.error` with `permission.rejected` means the model gave up on
/// the request — the ghost card must disappear (only for that session).
#[test]
fn permission_rejected_error_clears_the_session() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    let a = envelope(k::PERMISSION_ASKED, permission_request("per_1", "ses1"));
    let b = envelope(k::PERMISSION_ASKED, permission_request("per_2", "ses2"));
    let rejected = envelope(
        k::SESSION_ERROR,
        serde_json::json!({
            "sessionID": "ses1",
            "error": { "type": "permission.rejected", "message": "the model gave up" }
        }),
    );
    {
        let mut stream = fx.stream(None);
        assert!(dispatch_v2(&a, &mut state, &mut stream));
        assert!(dispatch_v2(&b, &mut state, &mut stream));
        dispatch_v2(&rejected, &mut state, &mut stream);
    }
    assert!(!state.permissions.contains("per_1"));
    assert!(state.permissions.contains("per_2"));
}

/// `session.compaction.started` pushes ONE "Compacting…" notice for the
/// shown session (a repeat does not stack a second bubble) and raises the
/// banner; another session's compaction is ignored; `session.compaction.ended`
/// lowers the banner again (the reload replaces the feed). This is what
/// makes AUTO-compaction (context overflow) visible, not just the button.
#[test]
fn compaction_started_announces_once_for_the_shown_session() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    let start = |session: &str| {
        envelope(
            k::COMPACTION_STARTED,
            serde_json::json!({ "sessionID": session, "reason": "auto" }),
        )
    };
    {
        let mut stream = fx.stream(Some("ses1"));
        // Another session's compaction: no notice, flag stays down.
        assert!(dispatch_v2(&start("other"), &mut state, &mut stream));
        assert!(!*stream.compacting.lock().unwrap());
        // Shown session, twice: ONE notice.
        assert!(dispatch_v2(&start("ses1"), &mut state, &mut stream));
        assert!(dispatch_v2(&start("ses1"), &mut state, &mut stream));
        // The banner flag is up while the compaction runs.
        assert!(*stream.compacting.lock().unwrap());
        // Empty summary text: the notice itself is the only line pushed.
        let done = envelope(
            k::COMPACTION_ENDED,
            serde_json::json!({ "sessionID": "ses1", "reason": "auto", "text": "" }),
        );
        assert!(dispatch_v2(&done, &mut state, &mut stream));
        assert!(!*stream.compacting.lock().unwrap());
    }
    let q = fx.pending.lock().unwrap();
    assert_eq!(q.len(), 1, "expected exactly one notice, got {q:?}");
    assert!(q[0].contains("[[s:Compacting history"), "{}", q[0]);
}

#[test]
fn v2_event_constants_are_plain_session_names() {
    // opencode 2.x emits plain `session.*` event names (no `session.next.`
    // bridge prefix). Guard the dispatch constants against a stray prefix or
    // typo: each must be exactly the unprefixed wire spelling.
    use opencode_client::types::v2::keys as k;
    for (const_name, value) in [
        ("STEP_STARTED", k::STEP_STARTED),
        ("STEP_ENDED", k::STEP_ENDED),
        ("STEP_STREAMED", k::STEP_STREAMED),
        ("STEP_FAILED", k::STEP_FAILED),
        ("TEXT_STARTED", k::TEXT_STARTED),
        ("TEXT_DELTA", k::TEXT_DELTA),
        ("TEXT_ENDED", k::TEXT_ENDED),
        ("REASONING_STARTED", k::REASONING_STARTED),
        ("REASONING_DELTA", k::REASONING_DELTA),
        ("REASONING_ENDED", k::REASONING_ENDED),
        ("TOOL_INPUT_STARTED", k::TOOL_INPUT_STARTED),
        ("TOOL_INPUT_DELTA", k::TOOL_INPUT_DELTA),
        ("TOOL_INPUT_ENDED", k::TOOL_INPUT_ENDED),
        ("TOOL_CALLED", k::TOOL_CALLED),
        ("TOOL_PROGRESS", k::TOOL_PROGRESS),
        ("TOOL_SUCCESS", k::TOOL_SUCCESS),
        ("TOOL_FAILED", k::TOOL_FAILED),
        ("COMPACTION_STARTED", k::COMPACTION_STARTED),
        ("COMPACTION_DELTA", k::COMPACTION_DELTA),
        ("COMPACTION_ENDED", k::COMPACTION_ENDED),
        ("COMPACTION_FAILED", k::COMPACTION_FAILED),
    ] {
        assert!(
            value.starts_with("session."),
            "{const_name} = {value:?} must be a session.* event"
        );
        assert!(
            !value.starts_with("session.next."),
            "{const_name} = {value:?} must not carry the 1.19.0 bridge prefix"
        );
    }
}

/// `session.model.selected` records the session's current model. The v2
/// session GET/list do not carry `model`, so this map is the only source the
/// sessions/picker list can use on v2.
#[test]
fn v2_model_selected_records_the_session_model() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let env = envelope(
        k::MODEL_SELECTED,
        serde_json::json!({
            "sessionID": "ses_x",
            "model": { "id": "claude-sonnet-4", "providerID": "anthropic" },
        }),
    );
    let mut state = DispatcherState::default();
    {
        let mut stream = fx.stream(None);
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    assert_eq!(
        state.session_models.get("ses_x"),
        Some(&("anthropic".to_string(), "claude-sonnet-4".to_string()))
    );
}

/// `session.step.started` also records the model in use — a second source of
/// the session's current model on v2 (alongside `session.model.selected`).
#[test]
fn v2_step_started_records_the_model() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let env = envelope(
        k::STEP_STARTED,
        serde_json::json!({
            "sessionID": "ses_y",
            "assistantMessageID": "msg_a",
            "model": { "id": "gpt-5", "providerID": "openai" },
        }),
    );
    let mut state = DispatcherState::default();
    {
        let mut stream = fx.stream(None);
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    assert_eq!(
        state.session_models.get("ses_y"),
        Some(&("openai".to_string(), "gpt-5".to_string()))
    );
}

/// Live tool calls: `tool.input.started` opens a `[[tool]]` row and
/// `tool.success` replaces it in place with the completed status. Without
/// these pushes the feed row only appeared after a session switch (the
/// v1 `MessagePartUpdated` push was lost in the v2 port).
#[test]
fn tool_lifecycle_pushes_tool_lines() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    {
        let mut stream = fx.stream(Some("ses"));
        let started = envelope(
            k::TOOL_INPUT_STARTED,
            serde_json::json!({
                "sessionID": "ses",
                "assistantMessageID": "msg1",
                "id": "call_1",
                "name": "bash",
            }),
        );
        assert!(dispatch_v2(&started, &mut state, &mut stream));
        let ok = envelope(
            k::TOOL_SUCCESS,
            serde_json::json!({
                "sessionID": "ses",
                "assistantMessageID": "msg1",
                "id": "call_1",
                "content": [{ "type": "text", "text": "done" }],
            }),
        );
        assert!(dispatch_v2(&ok, &mut state, &mut stream));
    }
    let q = fx.pending.lock().unwrap();
    let tools: Vec<&String> = q.iter().filter(|l| l.contains("[[tool]]")).collect();
    assert_eq!(tools.len(), 2, "{q:?}");
    assert!(
        tools[0].contains("call_1") && tools[0].contains("bash") && tools[0].contains("running"),
        "{}",
        tools[0]
    );
    assert!(
        tools[1].contains("call_1") && tools[1].contains("completed"),
        "{}",
        tools[1]
    );
}

/// `session.tool.progress` must NOT push a feed line: it fires per output
/// chunk and would flood the transcript (status stays "running").
#[test]
fn tool_progress_does_not_push_lines() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    {
        let mut stream = fx.stream(Some("ses"));
        let started = envelope(
            k::TOOL_INPUT_STARTED,
            serde_json::json!({
                "sessionID": "ses",
                "assistantMessageID": "msg1",
                "id": "call_1",
                "name": "bash",
            }),
        );
        assert!(dispatch_v2(&started, &mut state, &mut stream));
        let progress = envelope(
            k::TOOL_PROGRESS,
            serde_json::json!({
                "sessionID": "ses",
                "assistantMessageID": "msg1",
                "id": "call_1",
            }),
        );
        assert!(dispatch_v2(&progress, &mut state, &mut stream));
    }
    let q = fx.pending.lock().unwrap();
    let tools: Vec<&String> = q.iter().filter(|l| l.contains("[[tool]]")).collect();
    assert_eq!(tools.len(), 1, "progress must not push: {q:?}");
}

/// The `[[tool]]` rows `events` push, in order, for a fresh dispatcher
/// showing their session.
fn tool_rows(events: &[(&str, serde_json::Value)]) -> Vec<String> {
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    {
        let mut stream = fx.stream(Some("ses"));
        for (kind, data) in events {
            assert!(dispatch_v2(&envelope(kind, data.clone()), &mut state, &mut stream));
        }
    }
    let q = fx.pending.lock().unwrap();
    q.iter().filter(|l| l.contains("[[tool]]")).cloned().collect()
}

/// The fifth field of a `[[tool]]` row: the subagent's session, or "".
fn child_session(row: &str) -> &str {
    row.split('\u{1f}').nth(4).expect("a fifth field")
}

fn tool_event(name: Option<&str>, extra: serde_json::Value) -> serde_json::Value {
    let mut v = serde_json::json!({ "sessionID": "ses", "assistantMessageID": "msg1", "id": "call_1" });
    if let Some(n) = name {
        v["name"] = n.into();
    }
    for (key, value) in extra.as_object().unwrap() {
        v[key] = value.clone();
    }
    v
}

/// A subagent's progress names the session it runs in: the row is pushed
/// again once, carrying it, so the row can open that session while the
/// subagent still works. Later progress pushes nothing.
#[test]
fn a_subagents_progress_names_its_session_once() {
    let meta = serde_json::json!({ "metadata": { "sessionID": "ses_child", "status": "running" } });
    let rows = tool_rows(&[
        (k::TOOL_INPUT_STARTED, tool_event(Some("subagent"), serde_json::json!({}))),
        (k::TOOL_PROGRESS, tool_event(None, meta.clone())),
        (k::TOOL_PROGRESS, tool_event(None, meta)),
    ]);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(child_session(&rows[0]), "");
    assert_eq!(child_session(&rows[1]), "ses_child");
}

/// The session learned from progress stays on the row when the success
/// carries no metadata.
#[test]
fn a_subagents_session_outlasts_its_success() {
    let rows = tool_rows(&[
        (k::TOOL_INPUT_STARTED, tool_event(Some("subagent"), serde_json::json!({}))),
        (k::TOOL_PROGRESS, tool_event(None, serde_json::json!({ "metadata": { "sessionID": "ses_child" } }))),
        (k::TOOL_SUCCESS, tool_event(None, serde_json::json!({ "content": [{ "type": "text", "text": "done" }] }))),
    ]);
    let last = rows.last().unwrap();
    assert!(last.contains("completed"), "{last}");
    assert_eq!(child_session(last), "ses_child");
}

/// A success that names the session is enough on its own, and so is a
/// failure: the session holds the subagent's work either way.
#[test]
fn a_subagents_success_or_failure_names_its_session() {
    for end in [k::TOOL_SUCCESS, k::TOOL_FAILED] {
        let rows = tool_rows(&[
            (k::TOOL_INPUT_STARTED, tool_event(Some("subagent"), serde_json::json!({}))),
            (end, tool_event(None, serde_json::json!({
                "content": [], "error": { "type": "unknown", "message": "boom" },
                "metadata": { "sessionID": "ses_child" } }))),
        ]);
        assert_eq!(child_session(rows.last().unwrap()), "ses_child", "{end}: {rows:?}");
    }
}

/// Only the subagent tool's `sessionID` names a child session; another
/// tool's metadata may hold any value under that key.
#[test]
fn other_tools_name_no_session() {
    let rows = tool_rows(&[
        (k::TOOL_INPUT_STARTED, tool_event(Some("bash"), serde_json::json!({}))),
        (k::TOOL_PROGRESS, tool_event(None, serde_json::json!({ "metadata": { "sessionID": "ses_x" } }))),
        (k::TOOL_SUCCESS, tool_event(None, serde_json::json!({ "content": [], "metadata": { "sessionID": "ses_x" } }))),
    ]);
    assert_eq!(rows.len(), 2, "progress of another tool pushes nothing: {rows:?}");
    assert!(rows.iter().all(|r| child_session(r).is_empty()), "{rows:?}");
}

/// A metadata `sessionID` that is not a non-empty string names nothing.
#[test]
fn a_malformed_session_names_nothing() {
    for bad in [serde_json::json!(""), serde_json::json!(42), serde_json::json!(null)] {
        let rows = tool_rows(&[
            (k::TOOL_INPUT_STARTED, tool_event(Some("subagent"), serde_json::json!({}))),
            (k::TOOL_PROGRESS, tool_event(None, serde_json::json!({ "metadata": { "sessionID": bad } }))),
        ]);
        assert_eq!(rows.len(), 1, "{bad}: {rows:?}");
        assert_eq!(child_session(&rows[0]), "");
    }
}

/// A business/turn failure (quota, provider, …) arrives as `step.failed`
/// with a structured error: it pushes the red feed line but must NOT paint
/// the connection plate red. Red is reserved for a real SSE/daemon loss
/// (set by the SSE loop), otherwise a quota error falsely claims the daemon
/// died. The turn is over, so the session goes idle (composer usable again).
#[test]
fn business_error_does_not_paint_the_connection_red() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    *fx.status.lock().unwrap() = "busy".to_string();
    let mut state = DispatcherState::default();
    let env = envelope(
        k::STEP_FAILED,
        serde_json::json!({
            "sessionID": "ses1",
            "assistantMessageID": "msg1",
            "error": {
                "type": "free-usage-exceeded",
                "message": "Free usage limit exceeded. Subscribe to GO."
            }
        }),
    );
    {
        let mut stream = fx.stream(Some("ses1"));
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    assert_eq!(
        fx.status.lock().unwrap().as_str(),
        opencode_client::markers::STATUS_IDLE
    );
    let q = fx.pending.lock().unwrap();
    assert_eq!(q.len(), 1, "{q:?}");
    assert!(q[0].contains("Free usage limit exceeded"), "{}", q[0]);
}

/// `session.execution.failed` ends the turn while the connection stays
/// alive: status returns to idle, NOT error. The red feed bubble explains
/// the failure; the connection plate must not turn red.
#[test]
fn execution_failed_sets_idle_not_error() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    *fx.status.lock().unwrap() = "busy".to_string();
    let mut state = DispatcherState::default();
    let env = envelope(k::EXECUTION_FAILED, serde_json::json!({ "sessionID": "ses1" }));
    {
        let mut stream = fx.stream(Some("ses1"));
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    assert_eq!(
        fx.status.lock().unwrap().as_str(),
        opencode_client::markers::STATUS_IDLE
    );
}

/// A retry that ends in a hard failure never gets a follow-up state event:
/// `step.failed` must therefore drop the `retry|…` token. Otherwise the
/// session stays "busy" forever — the composer is disabled while busy, so
/// the user could not type at all.
#[test]
fn step_failed_clears_a_pending_retry_token() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    *fx.status.lock().unwrap() = format!(
        "{}{}",
        opencode_client::markers::STATUS_RETRY_PREFIX,
        "1700000000000|3|quota"
    );
    let mut state = DispatcherState::default();
    let env = envelope(
        k::STEP_FAILED,
        serde_json::json!({
            "sessionID": "ses1",
            "assistantMessageID": "msg1",
            "error": {
                "type": "free-usage-exceeded",
                "message": "Free usage limit exceeded. Subscribe to GO."
            }
        }),
    );
    {
        let mut stream = fx.stream(Some("ses1"));
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    assert_eq!(
        fx.status.lock().unwrap().as_str(),
        opencode_client::markers::STATUS_IDLE
    );
}

/// `session.error` for the same reason: the turn is over, so a pending
/// retry token must not survive it.
#[test]
fn session_error_clears_a_pending_retry_token() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    *fx.status.lock().unwrap() = format!(
        "{}{}",
        opencode_client::markers::STATUS_RETRY_PREFIX,
        "1700000000000|1|quota"
    );
    let mut state = DispatcherState::default();
    let env = envelope(
        k::SESSION_ERROR,
        serde_json::json!({
            "sessionID": "ses1",
            "error": {
                "type": "free-usage-exceeded",
                "message": "Free usage limit exceeded. Subscribe to GO."
            }
        }),
    );
    {
        let mut stream = fx.stream(Some("ses1"));
        dispatch_v2(&env, &mut state, &mut stream);
    }
    assert_eq!(
        fx.status.lock().unwrap().as_str(),
        opencode_client::markers::STATUS_IDLE
    );
}

/// `session.execution.failed` carries the error that ended the turn. A failed
/// model selection (`provider.no-route`) must appear in the feed instead of
/// looking like a no-op; otherwise the user sends a prompt and nothing happens.
#[test]
fn execution_failed_surfaces_model_unavailable_error() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    *fx.status.lock().unwrap() = opencode_client::markers::STATUS_BUSY.to_string();
    let mut state = DispatcherState::default();
    let env = envelope(
        k::EXECUTION_FAILED,
        serde_json::json!({
            "sessionID": "ses1",
            "error": {
                "type": "provider.no-route",
                "message": "Model unavailable: opencode/deepseek-v4.1-flash"
            }
        }),
    );
    {
        let mut stream = fx.stream(Some("ses1"));
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    assert_eq!(
        fx.status.lock().unwrap().as_str(),
        opencode_client::markers::STATUS_IDLE
    );
    let q = fx.pending.lock().unwrap();
    assert_eq!(q.len(), 1, "expected one error line, got {q:?}");
    assert!(q[0].contains(opencode_client::error_codes::E_MODEL_UNAVAILABLE.code), "{}", q[0]);
    assert!(q[0].contains(opencode_proto::ERR_MODE_GUIDANCE), "{}", q[0]);
    assert!(q[0].contains(opencode_client::i18n::K_MODEL_UNAVAILABLE), "{}", q[0]);
    assert!(q[0].contains("Model unavailable: opencode/deepseek-v4.1-flash"), "{}", q[0]);
}

/// An aborted execution is a clean stop: its error must not paint a red line.
#[test]
fn execution_failed_abort_is_not_an_error() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    let env = envelope(
        k::EXECUTION_FAILED,
        serde_json::json!({
            "sessionID": "ses1",
            "error": { "type": "aborted", "message": "aborted" }
        }),
    );
    {
        let mut stream = fx.stream(Some("ses1"));
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    assert!(fx.pending.lock().unwrap().is_empty());
}

/// A `session.error` with a real provider error is surfaced too (not just the
/// permission-rejected cleanup branch).
#[test]
fn session_error_surfaces_the_error_message() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    let env = envelope(
        k::SESSION_ERROR,
        serde_json::json!({
            "sessionID": "ses1",
            "error": { "type": "provider.no-route", "message": "No route for the model" }
        }),
    );
    {
        let mut stream = fx.stream(Some("ses1"));
        dispatch_v2(&env, &mut state, &mut stream);
    }
    let q = fx.pending.lock().unwrap();
    assert_eq!(q.len(), 1, "expected one error line, got {q:?}");
    assert!(q[0].contains(opencode_client::error_codes::E_MODEL_UNAVAILABLE.code), "{}", q[0]);
    assert!(q[0].contains("No route for the model"), "{}", q[0]);
}

/// `session.status retry` is the server's own word: the shown session gets
/// the retry banner token (the FSM records busy-with-a-deadline) and the
/// main loop no longer has to parse the event itself.
#[test]
fn retry_status_publishes_the_banner_token() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    let env = envelope(
        k::STATUS,
        serde_json::json!({
            "sessionID": "ses1",
            "status": { "type": "retry", "attempt": 2, "message": "quota", "next": 1_700_000_000_000u64 }
        }),
    );
    {
        let mut stream = fx.stream(Some("ses1"));
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    assert_eq!(
        fx.status.lock().unwrap().as_str(),
        "retry|1700000000000|2|quota"
    );
    assert!(state.sessions.get("ses1").unwrap().is_busy());
}

/// The status token is global and belongs to the session on screen: another
/// session's status updates only its own FSM entry.
#[test]
fn other_sessions_status_does_not_touch_the_shown_token() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    let busy_elsewhere = envelope(
        k::STATUS,
        serde_json::json!({ "sessionID": "ses2", "status": { "type": "busy" } }),
    );
    {
        let mut stream = fx.stream(Some("ses1"));
        assert!(dispatch_v2(&busy_elsewhere, &mut state, &mut stream));
    }
    assert_eq!(fx.status.lock().unwrap().as_str(), "");
    assert!(state.sessions.get("ses2").unwrap().is_busy());
    assert!(state.sessions.get("ses1").is_none());
    // Switching to ses2 must surface its busy state.
    assert_eq!(status_token_for(&state, "ses2"), opencode_client::markers::STATUS_BUSY);
    assert_eq!(status_token_for(&state, "ses1"), opencode_client::markers::STATUS_IDLE);
}

/// `session.execution.started` means the server is draining the turn —
/// busy, even if no status event arrived (or a previous turn ended late).
#[test]
fn execution_started_sets_busy() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    *fx.status.lock().unwrap() = opencode_client::markers::STATUS_IDLE.to_string();
    let mut state = DispatcherState::default();
    let env = envelope(
        k::EXECUTION_STARTED,
        serde_json::json!({ "sessionID": "ses1" }),
    );
    {
        let mut stream = fx.stream(Some("ses1"));
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    assert_eq!(
        fx.status.lock().unwrap().as_str(),
        opencode_client::markers::STATUS_BUSY
    );
}

/// A retry that succeeds: the next `step.started` means generation resumed,
/// so the `retry|…` banner must go away (and the composer's send button
/// come back as a stop).
#[test]
fn step_started_clears_a_pending_retry_token() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    *fx.status.lock().unwrap() = format!(
        "{}{}",
        opencode_client::markers::STATUS_RETRY_PREFIX,
        "1700000000000|3|quota"
    );
    let mut state = DispatcherState::default();
    state.sessions.insert(
        "ses1".to_string(),
        SessionFsm {
            status: SessionStatus::Retry {
                attempt: 3,
                message: "quota".to_string(),
                next: 1_700_000_000_000,
            },
        },
    );
    let env = envelope(
        k::STEP_STARTED,
        serde_json::json!({
            "sessionID": "ses1",
            "assistantMessageID": "msg1"
        }),
    );
    {
        let mut stream = fx.stream(Some("ses1"));
        assert!(dispatch_v2(&env, &mut state, &mut stream));
    }
    assert_eq!(
        fx.status.lock().unwrap().as_str(),
        opencode_client::markers::STATUS_BUSY
    );
    assert!(state.sessions.get("ses1").unwrap().is_busy());
}

/// Reconnect repair: `GET /api/session/active` is the server's own answer.
/// A running session is busy, a pending retry is kept, anything absent is
/// idle — no timer involved.
#[test]
fn reconcile_active_sessions_follows_the_server_map() {
    let mut state = DispatcherState::default();
    state.sessions.insert(
        "ses_running".to_string(),
        SessionFsm {
            status: SessionStatus::Idle,
        },
    );
    state.sessions.insert(
        "ses_retrying".to_string(),
        SessionFsm {
            status: SessionStatus::Retry {
                attempt: 1,
                message: "quota".to_string(),
                next: 1_700_000_000_000,
            },
        },
    );
    state.sessions.insert(
        "ses_stale".to_string(),
        SessionFsm {
            status: SessionStatus::Busy,
        },
    );
    let active = serde_json::json!({
        "ses_running": { "type": "running" },
        "ses_retrying": { "type": "running" },
        "ses_new": { "type": "running" },
    });
    reconcile_active_sessions(&mut state, &active);
    assert!(state.sessions.get("ses_running").unwrap().is_busy());
    assert!(state.sessions.get("ses_retrying").unwrap().is_busy());
    assert!(state.sessions.get("ses_retrying").unwrap().is_retry());
    assert!(!state.sessions.get("ses_stale").unwrap().is_busy());
    assert!(state.sessions.get("ses_new").unwrap().is_busy());
}

// ── session inbox ────────────────────────────────────────────────

fn inbox_state() -> DispatcherState {
    let mut state = DispatcherState::default();
    state.inbox.open("ses1");
    state
}

fn run(fx: &mut Fixture, state: &mut DispatcherState, kind: &str, data: serde_json::Value) -> bool {
    let env = envelope(kind, data);
    let mut stream = fx.stream(Some("ses1"));
    dispatch_v2(&env, state, &mut stream)
}

fn enqueued_user(id: &str, delivery: &str) -> serde_json::Value {
    serde_json::json!({
        "sessionID": "ses1", "inboxID": id,
        "item": { "type": "user", "payload": { "text": "hi" }, "delivery": delivery }
    })
}

fn inbox_ids(state: &DispatcherState) -> Vec<(String, opencode_client::types::v2::Delivery)> {
    state.inbox.user_entries().iter().map(|e| (e.id.clone(), e.delivery)).collect()
}

#[test]
fn inbox_events_drive_the_pending_inbox() {
    use opencode_client::types::v2::keys as k;
    use opencode_client::types::v2::Delivery;
    let mut fx = Fixture::new();
    let mut state = inbox_state();
    assert!(run(&mut fx, &mut state, k::SESSION_INBOX_ENQUEUED, enqueued_user("msg_1", "steer")));
    assert_eq!(inbox_ids(&state), vec![("msg_1".to_string(), Delivery::Steer)]);
    let changed = serde_json::json!({ "sessionID": "ses1", "inboxID": "msg_1", "delivery": "queue" });
    assert!(run(&mut fx, &mut state, k::SESSION_INBOX_DELIVERY_CHANGED, changed));
    assert_eq!(inbox_ids(&state), vec![("msg_1".to_string(), Delivery::Queue)]);
    let r = serde_json::json!({ "sessionID": "ses1", "inboxID": "msg_1" });
    assert!(run(&mut fx, &mut state, k::SESSION_INBOX_DELIVERED, r));
    assert!(inbox_ids(&state).is_empty());
}

/// The inbox follows the shown session a moment after a switch: a prompt of
/// the session shown before, delivered in between, stays out of the chat.
#[test]
fn a_prompt_delivered_after_a_switch_stays_out_of_the_opened_chat() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = inbox_state();
    run(&mut fx, &mut state, k::SESSION_INBOX_ENQUEUED, enqueued_user("msg_1", "steer"));
    let r = serde_json::json!({ "sessionID": "ses1", "inboxID": "msg_1" });
    let env = envelope(k::SESSION_INBOX_DELIVERED, r);
    assert!(dispatch_v2(&env, &mut state, &mut fx.stream(Some("ses2"))));
    assert_eq!(pushed(&fx), Vec::<String>::new());
    assert!(inbox_ids(&state).is_empty());
}

#[test]
fn inbox_cancelled_removes_the_entry() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = inbox_state();
    run(&mut fx, &mut state, k::SESSION_INBOX_ENQUEUED, enqueued_user("msg_1", "steer"));
    let r = serde_json::json!({ "sessionID": "ses1", "inboxID": "msg_1" });
    assert!(run(&mut fx, &mut state, k::SESSION_INBOX_CANCELLED, r));
    assert!(inbox_ids(&state).is_empty());
}

/// A malformed body is logged and changes nothing.
#[test]
fn malformed_inbox_events_change_nothing() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = inbox_state();
    let bad_item = serde_json::json!({ "sessionID": "ses1", "inboxID": "msg_1", "item": { "type": "future" } });
    run(&mut fx, &mut state, k::SESSION_INBOX_ENQUEUED, bad_item);
    run(&mut fx, &mut state, k::SESSION_INBOX_DELIVERED, serde_json::json!({ "inboxID": 5 }));
    run(&mut fx, &mut state, k::SESSION_INBOX_DELIVERY_CHANGED,
        serde_json::json!({ "sessionID": "ses1", "inboxID": "msg_1", "delivery": "later" }));
    assert!(inbox_ids(&state).is_empty());
}

/// After a stop or a failed run nothing will deliver what is pending; a
/// new run (a resume, or any wake) will.
#[test]
fn a_stop_or_a_failure_pauses_pending_input_until_the_next_run() {
    use opencode_client::state::inbox::EntryState;
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = inbox_state();
    run(&mut fx, &mut state, k::SESSION_INBOX_ENQUEUED, enqueued_user("msg_1", "steer"));
    let ses = |s: &str| serde_json::json!({ "sessionID": s });
    let state_of = |st: &DispatcherState| st.inbox.user_entries()[0].state.clone();

    run(&mut fx, &mut state, k::EXECUTION_INTERRUPTED, ses("ses2"));
    assert_eq!(state_of(&state), EntryState::Pending, "another session's stop changes nothing");
    run(&mut fx, &mut state, k::EXECUTION_INTERRUPTED, ses("ses1"));
    assert_eq!(state_of(&state), EntryState::Paused);
    run(&mut fx, &mut state, k::EXECUTION_STARTED, ses("ses1"));
    assert_eq!(state_of(&state), EntryState::Pending);
    run(&mut fx, &mut state, k::EXECUTION_FAILED, ses("ses1"));
    assert_eq!(state_of(&state), EntryState::Paused);
}

/// A run can end with input still parked: a steer-only resume never
/// promotes queued prompts. Nothing will deliver it, so it is paused.
#[test]
fn input_left_after_a_successful_run_is_paused() {
    use opencode_client::state::inbox::EntryState;
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = inbox_state();
    run(&mut fx, &mut state, k::SESSION_INBOX_ENQUEUED, enqueued_user("msg_1", "queue"));
    run(&mut fx, &mut state, k::EXECUTION_SUCCEEDED, serde_json::json!({ "sessionID": "ses1" }));
    assert_eq!(state.inbox.user_entries()[0].state, EntryState::Paused);
}

fn pushed(fx: &Fixture) -> Vec<String> {
    fx.pending.lock().unwrap().clone()
}

/// A prompt enters the chat when the server delivers it, as a user line
/// carrying its message id (so revert/fork work on it at once).
#[test]
fn a_delivered_prompt_enters_the_chat_once() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = inbox_state();
    state.inbox.sent("msg_1", "look", &["/home/u/a.png".into()], opencode_client::types::v2::Delivery::Steer);
    let r = serde_json::json!({ "sessionID": "ses1", "inboxID": "msg_1" });
    run(&mut fx, &mut state, k::SESSION_INBOX_DELIVERED, r.clone());
    run(&mut fx, &mut state, k::SESSION_INBOX_DELIVERED, r);
    let lines = pushed(&fx);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let body = opencode_client::markers::user_text_with_attachments("look", &["a.png".to_string()]);
    use opencode_client::markers::{MSG_ID_OPEN, TAG_CLOSE, USER_PREFIX};
    assert!(lines[0].ends_with(&format!("{USER_PREFIX}{body}{MSG_ID_OPEN}msg_1{TAG_CLOSE}")), "{}", lines[0]);
}

#[test]
fn deliveries_that_are_not_our_prompts_add_no_line() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = inbox_state();
    let compaction = serde_json::json!({
        "sessionID": "ses1", "inboxID": "msg_c",
        "item": { "type": "compaction", "payload": {}, "delivery": "steer" }
    });
    run(&mut fx, &mut state, k::SESSION_INBOX_ENQUEUED, compaction);
    run(&mut fx, &mut state, k::SESSION_INBOX_DELIVERED, serde_json::json!({ "sessionID": "ses1", "inboxID": "msg_c" }));
    run(&mut fx, &mut state, k::SESSION_INBOX_ENQUEUED, enqueued_user("msg_2", "steer"));
    run(&mut fx, &mut state, k::SESSION_INBOX_DELIVERED, serde_json::json!({ "sessionID": "ses2", "inboxID": "msg_2" }));
    assert!(pushed(&fx).is_empty());
}

/// A cancel the user asked for gives the prompt's text back to the
/// composer, once the server confirms it; one the user did not ask for
/// (another client, a revert) gives nothing back.
#[test]
fn a_confirmed_cancel_puts_the_text_back_in_the_composer() {
    use opencode_client::markers::RESTORE_DRAFT_TAG;
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = inbox_state();
    run(&mut fx, &mut state, k::SESSION_INBOX_ENQUEUED, enqueued_user("msg_1", "steer"));
    run(&mut fx, &mut state, k::SESSION_INBOX_ENQUEUED, enqueued_user("msg_2", "steer"));
    assert!(state.inbox.request_cancel("msg_1"));
    let r = |id: &str| serde_json::json!({ "sessionID": "ses1", "inboxID": id });
    run(&mut fx, &mut state, k::SESSION_INBOX_CANCELLED, r("msg_1"));
    run(&mut fx, &mut state, k::SESSION_INBOX_CANCELLED, r("msg_1"));
    run(&mut fx, &mut state, k::SESSION_INBOX_CANCELLED, r("msg_2"));
    assert_eq!(pushed(&fx), vec![format!("{RESTORE_DRAFT_TAG}hi")]);
}

/// A revert commit deletes inbox rows without any event, so the worker is
/// asked to re-read the inbox. Staging or clearing a revert deletes nothing.
#[test]
fn a_revert_commit_asks_for_an_inbox_resync() {
    use opencode_client::types::v2::keys as k;
    let mut fx = Fixture::new();
    let mut state = inbox_state();
    run(&mut fx, &mut state, k::REVERT_COMMITTED, serde_json::json!({ "sessionID": "ses1" }));
    assert!(fx.inbox_stale);
    for kind in [k::REVERT_STAGED, k::REVERT_CLEARED] {
        let mut fx = Fixture::new();
        let mut state = inbox_state();
        run(&mut fx, &mut state, kind, serde_json::json!({ "sessionID": "ses1" }));
        assert!(!fx.inbox_stale, "{kind} has not touched the inbox");
    }
}

/// The events of another session than the shown one: a subagent's step and
/// answer, which run while its parent's chat is on screen.
fn another_sessions_turn() -> Vec<EventEnvelope> {
    let on = |kind: &str, extra: serde_json::Value| {
        let mut v = serde_json::json!({ "sessionID": "ses_child", "assistantMessageID": "msg_c" });
        for (key, value) in extra.as_object().unwrap() {
            v[key] = value.clone();
        }
        envelope(kind, v)
    };
    vec![
        on(k::STEP_STARTED, serde_json::json!({})),
        on(k::TEXT_STARTED, serde_json::json!({ "ordinal": 0 })),
        on(k::TEXT_DELTA, serde_json::json!({ "ordinal": 0, "delta": "the child's answer" })),
        on(k::REASONING_DELTA, serde_json::json!({ "ordinal": 0, "delta": "the child's thoughts" })),
        on(k::TOOL_INPUT_STARTED, serde_json::json!({ "id": "call_c", "name": "bash" })),
        on(k::TOOL_SUCCESS, serde_json::json!({ "id": "call_c", "content": [] })),
    ]
}

/// Another session's answer, reasoning and tools stay out of the shown
/// chat: they belong to that session's own history.
#[test]
fn another_sessions_turn_stays_out_of_the_chat() {
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    {
        let mut stream = fx.stream(Some("ses"));
        for env in another_sessions_turn() {
            dispatch_v2(&env, &mut state, &mut stream);
        }
    }
    assert!(fx.pending.lock().unwrap().is_empty(), "{:?}", fx.pending.lock().unwrap());
    assert!(fx.reasonings.is_empty(), "{:?}", fx.reasonings);
    assert_eq!(state.tools.state_of("call_c").map(|_| ()), None);
}

/// With no session shown yet (before the resume), no session's turn shows.
#[test]
fn no_turn_shows_before_a_session_is_shown() {
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    {
        let mut stream = fx.stream(None);
        for env in another_sessions_turn() {
            dispatch_v2(&env, &mut state, &mut stream);
        }
    }
    assert!(fx.pending.lock().unwrap().is_empty(), "{:?}", fx.pending.lock().unwrap());
}

/// A turn's event without the session it belongs to is a broken event, not
/// another session's: it is reported as unparseable, as its handler does.
#[test]
fn a_turn_event_without_its_session_is_reported() {
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    let mut stream = fx.stream(Some("ses"));
    for session in [None, Some(serde_json::json!(7))] {
        let mut data = serde_json::json!({ "assistantMessageID": "msg1", "ordinal": 0, "delta": "hello" });
        if let Some(s) = session {
            data["sessionID"] = s;
        }
        let handled = dispatch_v2(&envelope(k::TEXT_DELTA, data.clone()), &mut state, &mut stream);
        assert!(!handled, "{data} was taken for another session's");
    }
}

/// Another session's step still counts for that session: it is busy. (Its
/// model is recorded too: `v2_step_started_records_the_model`.)
#[test]
fn another_sessions_step_still_marks_it_busy() {
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    {
        let mut stream = fx.stream(Some("ses"));
        let step = envelope(k::STEP_STARTED, serde_json::json!({ "sessionID": "ses_child", "assistantMessageID": "msg_c" }));
        dispatch_v2(&step, &mut state, &mut stream);
    }
    assert_eq!(status_token_for(&state, "ses_child"), opencode_client::markers::STATUS_BUSY);
}

/// The running blocks of `session` as `(kind, key, text)`.
fn running(fx: &Fixture, session: &str) -> Vec<(BlockKind, String, String)> {
    fx.running_blocks
        .of(session)
        .iter()
        .map(|b| (b.kind, b.key.clone(), b.text.clone()))
        .collect()
}

/// Another session's running blocks are kept, keyed as its chat keys them,
/// for when that session is opened mid-block.
#[test]
fn another_sessions_running_blocks_are_kept() {
    let mut fx = Fixture::new();
    let mut state = DispatcherState::default();
    {
        let mut stream = fx.stream(Some("ses"));
        for env in another_sessions_turn() {
            dispatch_v2(&env, &mut state, &mut stream);
        }
    }
    assert_eq!(
        running(&fx, "ses_child"),
        vec![
            (BlockKind::Answer, "t:msg_c:0".into(), "the child's answer".into()),
            (BlockKind::Reasoning, "r:msg_c:0".into(), "the child's thoughts".into()),
        ]
    );
}

/// The shown session's running blocks are kept too, for a switch away and
/// back while one runs.
#[test]
fn the_shown_sessions_running_blocks_are_kept() {
    let mut fx = Fixture::new();
    {
        let mut stream = fx.stream(Some("ses"));
        dispatch(&mut stream, &text_delta(k::TEXT_DELTA, "msg1", 0, "hello"));
    }
    assert_eq!(running(&fx, "ses"), vec![(BlockKind::Answer, "t:msg1:0".into(), "hello".into())]);
}

/// A block's end drops it: the server stores the ended block, so the
/// history has it.
#[test]
fn an_ended_block_is_no_longer_running() {
    let mut fx = Fixture::new();
    let ended = |kind: &str| {
        envelope(kind, serde_json::json!({
            "sessionID": "ses_child", "assistantMessageID": "msg_c", "ordinal": 0, "text": "all of it" }))
    };
    {
        let mut stream = fx.stream(Some("ses"));
        let mut state = DispatcherState::default();
        for env in another_sessions_turn() {
            dispatch_v2(&env, &mut state, &mut stream);
        }
        dispatch_v2(&ended(k::REASONING_ENDED), &mut state, &mut stream);
    }
    assert_eq!(
        running(&fx, "ses_child"),
        vec![(BlockKind::Answer, "t:msg_c:0".into(), "the child's answer".into())]
    );
    {
        let mut stream = fx.stream(Some("ses"));
        dispatch(&mut stream, &ended(k::TEXT_ENDED));
    }
    assert!(running(&fx, "ses_child").is_empty());
}

/// A step or a run that ends without its blocks' ends (an abort, a
/// failure) leaves no block running.
#[test]
fn a_sessions_step_or_run_end_drops_its_running_blocks() {
    for end in [
        k::STEP_ENDED,
        k::STEP_FAILED,
        k::EXECUTION_SUCCEEDED,
        k::EXECUTION_INTERRUPTED,
        k::EXECUTION_FAILED,
    ] {
        let mut fx = Fixture::new();
        {
            let mut stream = fx.stream(Some("ses"));
            let mut state = DispatcherState::default();
            for env in another_sessions_turn() {
                dispatch_v2(&env, &mut state, &mut stream);
            }
            dispatch(&mut stream, &text_delta(k::TEXT_DELTA, "msg1", 0, "the shown one's"));
            let body = serde_json::json!({ "sessionID": "ses_child", "assistantMessageID": "msg_c" });
            dispatch_v2(&envelope(end, body), &mut state, &mut stream);
        }
        assert!(running(&fx, "ses_child").is_empty(), "{end}");
        assert_eq!(running(&fx, "ses").len(), 1, "{end}");
    }
}
