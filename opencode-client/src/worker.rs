//! The background worker: one SSE connection to `opencode serve` at a time
//! (`run_stream`), reconnecting forever (`run_worker`). It turns server events
//! and QML commands into the shared buffers QML polls. Runs in its own tokio
//! runtime off the Qt main thread (see `main.rs`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;

use opencode_client::api;
use opencode_client::cmd::Cmd;
use opencode_client::event;
use opencode_client::error_codes as ec;
use opencode_client::i18n::{self, err_line, now_ms, quiet_err_line, svc_line};
use opencode_client::markers::{self, *};
use opencode_client::settings::Settings;
use opencode_client::types::keys;
use opencode_client::types::tool::ToolState;
use opencode_client::bridge::app::OutgoingPrompt;
use opencode_client::types::v2::keys as v2keys;
use opencode_client::types::v2::Delivery;
use opencode_client::state::turn::{delivered_to, TurnTracker};
use opencode_client::types::v2::permission::PermissionReplyKind;
use opencode_client::voice;

/// Background worker: (1) SSE events → QML bridge, (2) prompts from QML → server.
/// Why the SSE loop stopped. Drives the worker's decision: reconnect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEnd {
    /// The server closed the stream (or the session was dropped) — reconnect.
    Reconnect,
    // FIXME: Only one variant? Why this enum was created, maybe some other variants still required
    // when it's used?
}

#[allow(clippy::too_many_arguments)]
pub async fn run_worker(
    base: String,
    auth: Option<(String, String)>,
    dispatcher: event::dispatcher::SharedState,
    worker_pending: Arc<std::sync::Mutex<Vec<String>>>,
    worker_prompts: Arc<std::sync::Mutex<Vec<OutgoingPrompt>>>,
    status: Arc<std::sync::Mutex<String>>,
    sessions: Arc<std::sync::Mutex<String>>,
    commands: Arc<std::sync::Mutex<Vec<String>>>,
    current_session: Arc<std::sync::Mutex<String>>,
    compacting: Arc<std::sync::Mutex<bool>>,
    nav: Arc<std::sync::Mutex<i32>>,
    todos: Arc<std::sync::Mutex<String>>,
    models: Arc<std::sync::Mutex<String>>,
    sounds: Arc<std::sync::Mutex<String>>,
    voice: Arc<voice::VoiceState>,
    tools: Arc<std::sync::Mutex<String>>,
    permissions: Arc<std::sync::Mutex<String>>,
    permission_error: Arc<std::sync::Mutex<String>>,
    saved_permissions: Arc<std::sync::Mutex<String>>,
    forms: Arc<std::sync::Mutex<String>>,
    inbox: Arc<std::sync::Mutex<String>>,
    settings: Arc<std::sync::Mutex<String>>,
    console_login: opencode_client::auth::ConsoleLogin,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    loop {
        log::info!("stream adapter: v2");
        tokio::select! {
            _ = stop_rx.changed() => {
                log::info!("stop signal received, exiting");
                return;
            }
            r = run_stream_adapter(
                base.clone(),
                auth.clone(),
                dispatcher.clone(),
                worker_pending.clone(),
                worker_prompts.clone(),
                status.clone(),
                sessions.clone(),
                commands.clone(),
                current_session.clone(),
                compacting.clone(),
                nav.clone(),
                todos.clone(),
                models.clone(),
                sounds.clone(),
                voice.clone(),
                tools.clone(),
                permissions.clone(),
                permission_error.clone(),
                saved_permissions.clone(),
                forms.clone(),
                inbox.clone(),
                settings.clone(),
                console_login.clone(),
            ) => {
                match r {
                    Ok(StreamEnd::Reconnect) => log::warn!("SSE stream ended, reconnecting…"),
                    Err(e) => log::error!("SSE error: {e}, reconnecting…"),
                }
                set_server_status(&status, &markers::ServerConnectionStatus::Connecting);
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
}

/// Run one SSE session with the v2 adapter.
#[allow(clippy::too_many_arguments)]
async fn run_stream_adapter(
    base: String,
    auth: Option<(String, String)>,
    dispatcher: event::dispatcher::SharedState,
    worker_pending: Arc<std::sync::Mutex<Vec<String>>>,
    worker_prompts: Arc<std::sync::Mutex<Vec<OutgoingPrompt>>>,
    status: Arc<std::sync::Mutex<String>>,
    sessions: Arc<std::sync::Mutex<String>>,
    commands: Arc<std::sync::Mutex<Vec<String>>>,
    current_session: Arc<std::sync::Mutex<String>>,
    compacting: Arc<std::sync::Mutex<bool>>,
    nav: Arc<std::sync::Mutex<i32>>,
    todos: Arc<std::sync::Mutex<String>>,
    models: Arc<std::sync::Mutex<String>>,
    sounds: Arc<std::sync::Mutex<String>>,
    voice: Arc<voice::VoiceState>,
    tools: Arc<std::sync::Mutex<String>>,
    permissions: Arc<std::sync::Mutex<String>>,
    permission_error: Arc<std::sync::Mutex<String>>,
    saved_permissions: Arc<std::sync::Mutex<String>>,
    forms: Arc<std::sync::Mutex<String>>,
    inbox: Arc<std::sync::Mutex<String>>,
    settings: Arc<std::sync::Mutex<String>>,
    console_login: opencode_client::auth::ConsoleLogin,
) -> Result<StreamEnd, String> {
    // Same directory the server was started in (Settings::workdir).
    let client = api::V2Adapter::new(base.clone(), auth.clone()).with_directory(Settings::load().workdir);
    run_stream(
        client,
        dispatcher,
        worker_pending,
        worker_prompts,
        status,
        sessions,
        commands,
        current_session,
        compacting,
        nav,
        todos,
        models,
        sounds,
        voice,
        tools,
        permissions,
        permission_error,
        saved_permissions,
        forms,
        inbox,
        settings,
        console_login,
    )
    .await
}

/// Per-turn streaming accumulators plus the shared IO handles a terminal
/// streaming event needs. Bundling them keeps the v2 terminal handlers
/// (`on_v2_event`/`on_v2_idle`) signature small.
struct TurnState<'a> {
    parts: &'a mut std::collections::HashMap<String, String>,
    text_order: &'a mut Vec<String>,
    text_live: &'a mut std::collections::HashMap<String, String>,
    spoken_parts: &'a mut std::collections::HashSet<String>,
    compaction_messages: &'a std::collections::HashSet<String>,
    reasonings: &'a mut std::collections::HashMap<String, String>,
    reasoning_order: &'a mut Vec<String>,
    reasoning_part_ids: &'a mut std::collections::HashSet<String>,
    live_reasoned_ids: &'a mut std::collections::HashSet<String>,
    /// See `StreamState::ended_in_history`.
    ended_in_history: &'a std::collections::HashSet<String>,
    last_reasoning_push: &'a mut u64,
    last_answer_push: &'a mut u64,
    current_session: Option<&'a str>,
    shown_child: bool,
    pending: &'a Arc<std::sync::Mutex<Vec<String>>>,
    voice: &'a Arc<voice::VoiceState>,
}

impl<'a> TurnState<'a> {
    /// Whether to read answers aloud as they end. A subagent's are only
    /// shown: what is read aloud is the user's own chat.
    fn speaks_answers(&self) -> bool {
        let mode = self.voice.tts_mode.lock().map(|m| *m).unwrap_or_default();
        mode == voice::TtsMode::Auto && !self.shown_child
    }

    /// v2 terminal streaming events: `session.text.ended` / `session.reasoning.ended`
    /// carry the final text of one block (v1 delivered the same at
    /// `message.part.updated`; hence the shared accumulator semantics).
    async fn on_v2_event(
        &mut self,
        env: &opencode_client::types::v2::EventEnvelope,
        _client: &impl api::OpenCodeApi,
    ) {
        use opencode_client::types::v2::event as v2;
        match env.kind.as_str() {
            "session.text.ended" => {
                let Ok(d): Result<v2::TextEndedData, _> = serde_json::from_value(env.data.clone())
                else {
                    return;
                };
                // The shown session's block, even one whose step started
                // before the session was shown.
                if self.current_session != Some(d.session_id.as_str()) {
                    return;
                }
                let key = v2_text_key(&d.assistant_message_id, d.ordinal);
                if self.ended_in_history.contains(&key) {
                    return;
                }
                if self.compaction_messages.contains(&d.assistant_message_id) {
                    self.spoken_parts.insert(key.clone());
                }
                let was_live = self.text_live.contains_key(&key);
                if self.parts.insert(key.clone(), d.text.clone()).is_none() {
                    self.text_order.push(key.clone());
                }
                if was_live && !d.text.trim().is_empty() {
                    if let Ok(mut q) = self.pending.lock() {
                        q.push(proto_live_line(
                            now_ms(),
                            ANSWER_LIVE_TAG,
                            d.text.trim_end(),
                            &key,
                        ));
                    }
                    if self.speaks_answers()
                        && self.current_session == Some(d.session_id.as_str())
                        && !self.voice.dictating()
                        && self.spoken_parts.insert(key.clone())
                    {
                        voice::tts_from_call(self.voice, d.text.trim_end(), self.pending).await;
                    }
                }
            }
            // FIXME: Maybe better enum with str values to let compiler help us?
            "session.reasoning.ended" => {
                let Ok(d): Result<v2::TextEndedData, _> = serde_json::from_value(env.data.clone())
                else {
                    return;
                };
                // The shown session's block, even one whose step started
                // before the session was shown.
                if self.current_session != Some(d.session_id.as_str()) {
                    return;
                }
                let key = v2_reasoning_key(&d.assistant_message_id, d.ordinal);
                if self.ended_in_history.contains(&key) {
                    return;
                }
                self.reasoning_part_ids.insert(key.clone());
                if self
                    .reasonings
                    .insert(key.clone(), d.text.clone())
                    .is_none()
                {
                    self.reasoning_order.push(key.clone());
                }
                if self.live_reasoned_ids.contains(&key) && !d.text.trim().is_empty() {
                    if let Ok(mut q) = self.pending.lock() {
                        q.push(proto_live_line(
                            now_ms(),
                            THINK_LIVE_TAG,
                            d.text.trim_end(),
                            &key,
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    /// v2 `session.idle` — flush the accumulated answer + reasoning to QML and
    /// reset the turn (mirrors the v1 `idle_session_id` block).
    async fn on_v2_idle(
        &mut self,
        env: &opencode_client::types::v2::EventEnvelope,
        client: &impl api::OpenCodeApi,
        sessions: &Arc<std::sync::Mutex<String>>,
        dispatcher: &event::dispatcher::SharedState,
    ) {
        use opencode_client::types::v2::event as v2;
        use opencode_client::types::v2::keys as k;
        // Turn end in 2.1.x is `session.execution.succeeded` (success) or
        // `session.execution.interrupted` (user abort) — the legacy
        // `session.idle` is not emitted on this path. All three end the turn
        // cleanly; only `session.execution.failed` is an error (handled in the
        // dispatcher).
        if !matches!(
            env.kind.as_str(),
            k::IDLE | k::EXECUTION_SUCCEEDED | k::EXECUTION_INTERRUPTED
        ) {
            return;
        }
        let Ok(d): Result<v2::SessionIdleData, _> = serde_json::from_value(env.data.clone()) else {
            return;
        };
        if self.current_session != Some(d.sessionID.as_str()) {
            return;
        }
        // The user aborted the turn: the partial answer in `parts` is not a
        // completed reply — never auto-speak it (Jack's smoke: abort
        // mid-generation spoke the fragment).
        let aborted = env.kind.as_str() == k::EXECUTION_INTERRUPTED;
        self.finish_turn(aborted, client, sessions, dispatcher).await;
    }

    /// Flush what the turn produced so far (answer, reasoning, auto-TTS) and
    /// reset the accumulators. Runs at a turn's end, and before a delivered
    /// prompt's line so the chat keeps answer → prompt → continuation order.
    async fn finish_turn(
        &mut self,
        aborted: bool,
        client: &impl api::OpenCodeApi,
        sessions: &Arc<std::sync::Mutex<String>>,
        dispatcher: &event::dispatcher::SharedState,
    ) {
        let text: String = self
            .text_order
            .iter()
            .filter_map(|pid| self.parts.get(pid))
            .map(|s| s.as_str())
            .collect();
        if !text.trim().is_empty() {
            for rid in self.reasoning_order.iter() {
                if let Some(rea) = self.reasonings.get(rid) {
                    if !rea.trim().is_empty() && !self.live_reasoned_ids.contains(rid) {
                        if let Ok(mut q) = self.pending.lock() {
                            let body = format!("{THINK_TAG}{}", rea.trim_end());
                            q.push(proto_line(now_ms(), &body));
                        }
                    }
                }
            }
            let answer_was_live = self.parts.keys().any(|k| self.text_live.contains_key(k));
            if !answer_was_live {
                if let Ok(mut q) = self.pending.lock() {
                    q.push(proto_line(now_ms(), text.trim_end()));
                }
            }
            if self.speaks_answers() && !aborted {
                for pid in self.text_order.iter() {
                    if self.spoken_parts.contains(pid) || self.voice.dictating() {
                        continue;
                    }
                    if let Some(p) = self.parts.get(pid) {
                        let p = p.trim_end();
                        if !p.is_empty() {
                            self.spoken_parts.insert(pid.clone());
                            voice::tts_from_call(self.voice, p, self.pending).await;
                        }
                    }
                }
            }
        }
        // Note: the turn status (`busy` → `idle`) is published by the
        // dispatcher's FSM when it sees the same `session.execution.*` /
        // `session.idle` event — the single writer of the composer gate.
        self.parts.clear();
        self.text_live.clear();
        self.text_order.clear();
        self.spoken_parts.clear();
        self.reasonings.clear();
        self.reasoning_order.clear();
        self.reasoning_part_ids.clear();
        self.live_reasoned_ids.clear();
        *self.last_reasoning_push = 0;
        *self.last_answer_push = 0;
        refresh_sessions(client, sessions, &dispatcher).await;
    }
}

/// Accumulator key for a v2 text block (`t:<assistantMessageID>:<ordinal>`).
/// opencode numbers ordinals SEPARATELY for reasoning and text parts (both
/// start at 0), so the kind prefix keeps the two from colliding on one
/// `[[p:key]]` (the official TUI namespaces parts the same way).
fn v2_text_key(assistant_message_id: &str, ordinal: i64) -> String {
    format!("t:{assistant_message_id}:{ordinal}")
}

/// Accumulator key for a v2 reasoning block — see [`v2_text_key`].
fn v2_reasoning_key(assistant_message_id: &str, ordinal: i64) -> String {
    format!("r:{assistant_message_id}:{ordinal}")
}

/// A single SSE session: `Ok(())` means the stream ended, `Err` means connection failed.
#[allow(clippy::too_many_arguments)]
pub async fn run_stream<A: api::OpenCodeApi>(
    client: A,
    dispatcher: event::dispatcher::SharedState,
    worker_pending: Arc<std::sync::Mutex<Vec<String>>>,
    worker_prompts: Arc<std::sync::Mutex<Vec<OutgoingPrompt>>>,
    status: Arc<std::sync::Mutex<String>>,
    sessions: Arc<std::sync::Mutex<String>>,
    commands: Arc<std::sync::Mutex<Vec<String>>>,
    current_session_shared: Arc<std::sync::Mutex<String>>,
    compacting: Arc<std::sync::Mutex<bool>>,
    nav: Arc<std::sync::Mutex<i32>>,
    todos: Arc<std::sync::Mutex<String>>,
    models: Arc<std::sync::Mutex<String>>,
    sounds: Arc<std::sync::Mutex<String>>,
    voice: Arc<voice::VoiceState>,
    tools: Arc<std::sync::Mutex<String>>,
    permissions: Arc<std::sync::Mutex<String>>,
    permission_error: Arc<std::sync::Mutex<String>>,
    saved_permissions: Arc<std::sync::Mutex<String>>,
    forms: Arc<std::sync::Mutex<String>>,
    inbox: Arc<std::sync::Mutex<String>>,
    settings: Arc<std::sync::Mutex<String>>,
    console_login: opencode_client::auth::ConsoleLogin,
) -> Result<StreamEnd, String> {
    let mut stream = client.event_stream().await?;
    log::info!("SSE connected");
    set_server_status(&status, &markers::ServerConnectionStatus::Idle);

    // Accumulate assistant text parts by part.id (see example full_cycle).
    let mut parts: std::collections::HashMap<String, String> = Default::default();
    let mut current_session: Option<String> = None;
    // The shown session is a subagent's, opened from its parent's tool row:
    // shown read-only, so nothing is sent to it or set on it.
    let mut shown_child = false;
    // Per-session agent mode (build/plan) as chosen in the UI. Must be re-sent
    // on every prompt: the server resets the session agent to "build" when a
    // prompt arrives without an agent, which silently disables plan mode.
    let mut session_agents: std::collections::HashMap<String, String> = Default::default();
    // Model "reasoning": accumulate reasoning parts by part.id (same as text).
    // Two event sources feed this map:
    //   - `message.part.updated` with `Part::Reasoning` — a FULL part. The server
    //     emits it at reasoning-start (empty text) and at reasoning-end (complete).
    //   - `message.part.delta` — the ON-THE-FLY chunks (server's `reasoning-delta` →
    //     `session.updatePartDelta({ field: "text" })`). The TUI mirrors these to
    //     show thinking while the model works.
    // The worker streams live chunks to QML as `[[thinklive]]` lines that REPLACE
    // the trailing `[[think]]` bubble in place; at reasoning-end/idle the final
    // text is re-sent once (so the bubble is exact even if throttling skipped
    // trailing deltas) and the static `[[think]]` line is NOT duplicated.
    // TTS does not read reasoning: auto-TTS takes only the answer text.
    let mut reasonings: std::collections::HashMap<String, String> = Default::default();
    // Reasoning part.ids in ARRIVAL ORDER. A single model turn may contain several
    // reasoning blocks (think → tool → think): the map above can't keep the
    // sequence, and sorting values alphabetically would shuffle them. Each block
    // is rendered as its OWN [[think]] bubble — see the idle handler below.
    let mut reasoning_order: Vec<String> = Vec::new();
    // part.id of parts confirmed to be `type:"reasoning"` (via message.part.updated).
    // Needed to route `message.part.delta` (which carries only partID + field) to
    // the right accumulator instead of the text one.
    let mut reasoning_part_ids: std::collections::HashSet<String> = Default::default();
    // Reasoning part.ids already streamed live (`[[thinklive]]` pushed at least once):
    // the QML bubble exists, so on idle we must NOT push a static [[think]] duplicate.
    let mut live_reasoned_ids: std::collections::HashSet<String> = Default::default();
    // Timestamp of the last live reasoning push — throttle so a long thinking
    // phase does not flood the QML queue with hundreds of tiny lines.
    let mut last_reasoning_push: u64 = 0;
    // Live text-part streaming: deltas of every answer text part accumulate
    // per part.id and are pushed as `[[answerlive]]` while the model types,
    // so the answer bubble grows in place (mirrors opencode's TUI rendering
    // the text part on each delta). Without this the whole answer would pop
    // in at once on idle. Reasoning, if any, arrives in separate
    // `type:"reasoning"` parts and streams as `[[thinklive]]` (see above).
    let mut text_live: std::collections::HashMap<String, String> = Default::default();
    let mut last_answer_push: u64 = 0;
    // Every session's running blocks, to show from their start when a
    // session is opened mid-block. A reconnect starts it empty: the deltas
    // sent while disconnected are gone.
    let mut running_blocks = event::running_blocks::RunningBlocks::default();
    // Answer text part.ids in ARRIVAL ORDER. A turn may contain several text
    // parts (text → tool → text); the map keyed by id cannot keep the sequence
    // and sorting by value would shuffle the answer. Each part is also spoken
    // as its OWN auto-TTS job, bound to its own bubble.
    let mut text_order: Vec<String> = Vec::new();
    // Text part.ids already queued for auto-TTS. A part is spoken as soon as
    // its bubble is final (text-end during the turn — no waiting for idle), so
    // the fallback idle pass must not queue it a second time.
    let mut spoken_parts: std::collections::HashSet<String> = Default::default();
    // Periodically refresh sessions list (tick every 200ms; query roughly every 3s).
    let mut ticks: u32 = 0;
    // Persistent ticker (NOT a fresh `sleep` per loop turn): a recreated timer
    // never completes when the SSE stream keeps returning immediately (e.g. a
    // reconnect storm against a missing server), which starved the command
    // queue — QML never received settings.
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(200));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The first `tick()` resolves immediately; consume it so the loop body runs
    // on a steady 200ms cadence.
    tick.tick().await;
    // Session the server reported compacted (`session.compaction.ended`).
    // `dispatch_v2` records it here; below, after the dispatch call, we reload
    // that session's history so the summary replaces the old turns without
    // re-entering the chat.
    let mut compacted_session: Option<String> = None;
    // Set by the dispatcher when the inbox may have changed silently.
    let mut inbox_stale = false;
    // Compaction part.id already announced with a "Compacting…" notice, so a
    // repeat `message.part.updated` for the same compaction does not stack a
    // second bubble (the dispatcher fills/reads this; see `StreamState`).
    let mut compaction_seen: Option<String> = None;
    // Time of the last automatic "session gone" recovery (see
    // session_recovery_allowed) and the model to apply to the fresh session.
    let mut last_session_recovery: u64 = 0;
    let mut pending_model: Option<(String, String, Option<String>)> = None;
    // IDs of `mode:"compaction"` assistant messages (the compressed-history
    // summary). They render as a normal growing bubble, but auto-TTS must skip
    // them — the summary is internal machinery, not an answer to the user.
    let mut compaction_messages: std::collections::HashSet<String> = Default::default();

    // Show previously started sessions and available models immediately.
    refresh_sessions(&client, &sessions, &dispatcher).await;
    opencode_client::auth::refresh_connected(&client).await;
    // opencode 2.6 loads the model catalog asynchronously after boot/location
    // reload: an immediate `/api/model` can be empty or a stale pre-login list.
    // Retry shortly when empty; catalog events below refresh it when it settles.
    let model_catalog_loaded = refresh_models(&client, &models).await == Some(true);
    let mut model_refresh_due: Option<Instant> = if model_catalog_loaded {
        None
    } else {
        Some(Instant::now() + Duration::from_millis(1_200))
    };
    let mut model_refresh_retries: u8 = 0;
    refresh_sounds(&sounds);
    // Resume the last session on startup — the chat shows its history.
    // The blocks the history loaded last holds as ended. Events queue while
    // it is fetched, so a block's last events may follow its history.
    let mut ended_in_history = resume_last_session(
        &client,
        &mut current_session,
        &current_session_shared,
        &worker_pending,
        &todos,
        &dispatcher,
        &sessions,
    )
    .await;
    // Repair the turn state from the server's own answer: frames sent while
    // we were disconnected are gone from the stream, and a turn may have
    // started or ended in that window. No timeout is involved — this is the
    // authoritative `GET /api/session/active` map, checked on every (re)connect.
    match client.active_sessions().await {
        Ok(active) => {
            {
                let mut st = dispatcher.lock().await;
                event::dispatcher::reconcile_active_sessions(&mut st, &active);
            }
            sync_status_from_fsm(&dispatcher, &status, current_session.as_deref()).await;
        }
        Err(e) => log::warn!("session/active: {e}"),
    }
    // The server may already be waiting for an answer (the client started
    // late, or the `form.created` frame was missed): ask for the pending
    // forms once, up front.
    refresh_forms(&client, &dispatcher, &forms, current_session.as_deref()).await;
    // The same for the permission requests: the server may already be waiting
    // for an answer (the client started late, or the `permission.asked` frame
    // was missed).
    refresh_permissions(
        &client,
        &dispatcher,
        &permissions,
        current_session.as_deref(),
    )
    .await;
    refresh_saved_permissions_json(&client, &saved_permissions).await;
    // Inbox events sent while we were disconnected are gone: re-read it.
    resync_inbox(&client, &dispatcher, &inbox, current_session.as_deref()).await;

    // Whether the shown session's turn is running (a steer delivered now
    // joins it). Starts from the server's state: after a reconnect the
    // turn-end events in between were not seen.
    let mut turns = TurnTracker::new(match current_session.as_deref() {
        Some(sid) => session_running(&dispatcher, sid).await,
        None => false,
    });
    // The per-turn accumulators, lent to TurnState; built in two places.
    macro_rules! turn_state {
        () => {
            TurnState {
                parts: &mut parts,
                text_order: &mut text_order,
                text_live: &mut text_live,
                spoken_parts: &mut spoken_parts,
                compaction_messages: &compaction_messages,
                reasonings: &mut reasonings,
                reasoning_order: &mut reasoning_order,
                reasoning_part_ids: &mut reasoning_part_ids,
                live_reasoned_ids: &mut live_reasoned_ids,
                ended_in_history: &ended_in_history,
                last_reasoning_push: &mut last_reasoning_push,
                last_answer_push: &mut last_answer_push,
                current_session: current_session.as_deref(),
                shown_child,
                pending: &worker_pending,
                voice: &voice,
            }
        };
    }

    // Main loop: listen to SSE and poll the bridge for new prompts in parallel.
    loop {
        tokio::select! {
            item = stream.next() => {
                // FIXME: As i get - this is the main place of soring out anything that goes out of
                // server or GUI (doesnt matter too much). But i guess insteard of making this
                // match statement - monster-like, maybe subdivide those arms into separate
                // functions moved into their own files, like module handlers/rename.rs,
                // handlers/...rs, etc?? It may allow also to have tests right in there? Do you
                // agree?
                match item {
                    Some(Ok(env)) => {
                        // A delivered prompt closes the turn so far: its output
                        // goes into the chat before the prompt's own line,
                        // which the dispatcher adds below.
                        let delivered = match delivered_to(&env, current_session.as_deref()) {
                            Some(id) => dispatcher.lock().await.inbox.peek_prompt(&id),
                            None => None,
                        };
                        // Read before the event is handled: a run's start
                        // also wakes paused prompts, which did not start it.
                        let user_input_waiting = dispatcher.lock().await.inbox.holds_user_input();
                        if let Some(delivery) = delivered {
                            let new_turn = turns.delivered(delivery);
                            turn_state!().finish_turn(false, &client, &sessions, &dispatcher).await;
                            if new_turn {
                                clear_tools(&dispatcher, &tools).await;
                            }
                        }
                        {
                            // The event hub (`dispatch`) owns what each server
                            // event does — including the turn status the
                            // composer gates on; we only lend it the streaming
                            // accumulators for this turn.
                            let mut stream = event::dispatcher::StreamState {
                                pending: &*worker_pending,
                                status: &*status,
                                compaction_messages: &mut compaction_messages,
                                reasonings: &mut reasonings,
                                reasoning_part_ids: &reasoning_part_ids,
                                live_reasoned_ids: &mut live_reasoned_ids,
                                last_reasoning_push: &mut last_reasoning_push,
                                text_live: &mut text_live,
                                last_answer_push: &mut last_answer_push,
                                current_session: current_session.as_deref(),
                                compacted: &mut compacted_session,
                                compaction_seen: &mut compaction_seen,
                                compacting: &*compacting,
                                inbox_stale: &mut inbox_stale,
                                running_blocks: &mut running_blocks,
                                ended_in_history: &ended_in_history,
                            };
                            let mut st = dispatcher.lock().await;
                            let _ = event::dispatcher::dispatch_v2(&env, &mut st, &mut stream);
                        }
                        // Catalog/config invalidation: model.updated fires once
                        // the server has finished rebuilding the model list after
                        // boot or a credential/location reload. Debounce the burst
                        // of updated events and re-read `/api/model` after it.
                        if is_model_catalog_event(env.kind.as_str()) {
                            model_refresh_retries = 0;
                            model_refresh_due = Some(Instant::now() + Duration::from_millis(300));
                        }
                        if inbox_stale {
                            inbox_stale = false;
                            read_inbox(&client, &dispatcher, &inbox, current_session.as_deref(), InboxRead::AfterRevert).await;
                        } else if matches!(
                            env.kind.as_str(),
                            v2keys::SESSION_INBOX_ENQUEUED
                                | v2keys::SESSION_INBOX_DELIVERED
                                | v2keys::SESSION_INBOX_CANCELLED
                                | v2keys::SESSION_INBOX_DELIVERY_CHANGED
                                | v2keys::EXECUTION_STARTED
                                | v2keys::EXECUTION_SUCCEEDED
                                | v2keys::EXECUTION_INTERRUPTED
                                | v2keys::EXECUTION_FAILED
                        ) {
                            publish_inbox(&dispatcher, &inbox).await;
                        }
                        // A form arrived (or was settled): hand the new queue
                        // to QML right away — waiting for the 1 s tick would
                        // delay the form dialog by a whole tick.
                        if matches!(
                            env.kind.as_str(),
                            v2keys::FORM_CREATED | v2keys::FORM_REPLIED | v2keys::FORM_CANCELLED
                        ) {
                            refresh_forms_json(&dispatcher, &forms).await;
                        }
                        // The same for a permission request: hand the new queue
                        // to QML right away — waiting for the 1 s tick would
                        // delay the dialog by a whole tick.
                        if matches!(
                            env.kind.as_str(),
                            v2keys::PERMISSION_ASKED
                                | v2keys::PERMISSION_REPLIED
                                | v2keys::SESSION_ERROR
                        ) {
                            refresh_permissions_json(&dispatcher, &permissions).await;
                        }
                        // The server compacted the shown session: reload its
                        // history so the summary and the "Context compacted"
                        // marker appear right away (previously the feed only
                        // refreshed after leaving and re-entering the chat).
                        if let Some(sid) = compacted_session.take() {
                            // The compaction that was announced is over: drop
                            // the dedup marker regardless of which session it
                            // belonged to, so a later compaction (or a return
                            // to this session) starts from a clean state.
                            compaction_seen = None;
                            if current_session.as_deref() == Some(sid.as_str()) {
                                log::info!("session compacted: reloading history of {sid}");
                                parts.clear();
                                compaction_messages.clear();
                                reasonings.clear();
                                reasoning_order.clear();
                                text_live.clear();
                                text_order.clear();
                                spoken_parts.clear();
                                last_answer_push = 0;
                                if let Ok(mut g) = compacting.lock() {
                                    *g = false;
                                }
                                clear_tools(&dispatcher, &tools).await;
                                ended_in_history = load_history(&client, &sid, &worker_pending, &dispatcher, true).await;
                                refresh_sessions(&client, &sessions, &dispatcher).await;
                                refresh_todo(&client, &sid, &todos).await;
                            } else {
                                // Compaction ended in a session the user is not
                                // looking at: nothing on screen to reload.
                                log::info!("session {sid} compacted in background");
                            }
                        }
                        let mut turn = turn_state!();
                        turn.on_v2_event(&env, &client).await;
                        turn.on_v2_idle(&env, &client, &sessions, &dispatcher).await;
                        turns.observe(&env, current_session.as_deref(), user_input_waiting);
                    }
                    Some(Err(e)) => log::error!("sse error: {e}"),
                    None => {
                        log::error!("SSE closed");
                        set_server_status(&status, &markers::ServerConnectionStatus::Error);
                        return Ok(StreamEnd::Reconnect);
                    }
                }
            }
            _ = tick.tick() => {
                ticks = ticks.wrapping_add(1);

                if let Some(due) = model_refresh_due {
                    if Instant::now() >= due {
                        model_refresh_due = None;
                        match refresh_models(&client, &models).await {
                            Some(true) => model_refresh_retries = 0,
                            // Still empty (slow catalog load): retry a few times;
                            // a model.updated event also re-arms this.
                            Some(false) if model_refresh_retries < 5 => {
                                model_refresh_retries += 1;
                                model_refresh_due = Some(Instant::now() + Duration::from_millis(1_200));
                            }
                            Some(false) | None => {}
                        }
                        // Credential events also re-arm this refresh (login,
                        // logout, key changes, credential switches): keep the
                        // cached connected-provider state in sync so Settings
                        // shows the persisted signed-in state across launches.
                        opencode_client::auth::refresh_connected(&client).await;
                    }
                }

                // The shown session changed (opened, created, deleted): its
                // inbox starts from the server's list.
                if follow_inbox_session(&dispatcher, current_session.as_deref()).await {
                    turns.reset(match current_session.as_deref() {
                        Some(sid) => session_running(&dispatcher, sid).await,
                        None => false,
                    });
                    resync_inbox(&client, &dispatcher, &inbox, current_session.as_deref()).await;
                }

                // Commands from QML: new / open / rename / delete (JSON).
                for raw in commands.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default() {
                    let command: Cmd = match serde_json::from_str(&raw) {
                        Ok(c) => c,
                        Err(e) => {
                            log::error!("command not JSON: {e}: {raw}");
                            continue;
                        }
                    };
                    match &command {
                        Cmd::New { title } => match client.create_session(title.as_deref()).await {
                            Ok(sess) => match sess["id"].as_str() {
                                Some(id) => {
                                    log::info!("new session: {id}");
                                    shown_child = false;
                                        // FIXME: Batches of similar calls - maybe move centralize
                                        // into function like clean(vec![PARTS, REASONINGS,
                                        // REASONING_ORDER, TEXT_LIVE, TEXT_ORDER])?
                                    current_session = Some(id.to_string());
                                    persist_last_session(Some(id));
                                    parts.clear();
                                    compaction_messages.clear();
                                    reasonings.clear();
                                    reasoning_order.clear();
                                    text_live.clear();
                                    text_order.clear();
                                    spoken_parts.clear();
                                    last_answer_push = 0;
                                    // Fresh session: no compaction state carries
                                    // over from the previously shown one.
                                    compaction_seen = None;
                                    if let Ok(mut g) = compacting.lock() {
                                        *g = false;
                                    }
                                    clear_tools(&dispatcher, &tools).await;
                                    ensure_session_model(&client, id, &dispatcher).await;
                                    // A model chosen for a session that turned out to
                                    // be gone goes to this fresh one.
                                    if let Some((provider, model, variant)) = pending_model.take() {
                                        match client.set_model(id, &provider, &model, variant.as_deref()).await {
                                            Ok(()) => {
                                                dispatcher
                                                    .lock()
                                                    .await
                                                    .session_models
                                                    .insert(id.to_string(), (provider, model));
                                            }
                                            Err(e) => {
                                                log::error!("set_model (new session): {e}");
                                                if let Ok(mut q) = worker_pending.lock() {
                                                    q.push(err_line(
                                                        now_ms(),
                                                        ec::E_MODEL_SWITCH_FAILED,
                                                        i18n::K_MODEL_SWITCH_FAILED,
                                                        &[e],
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                    refresh_sessions(&client, &sessions, &dispatcher).await;
                                    set_current_session(&current_session_shared, &current_session);
                                    sync_status_from_fsm(&dispatcher, &status, current_session.as_deref()).await;
                                    if let Ok(mut g) = todos.lock() {
                                        *g = "[]".to_string();
                                    }
                                    // A fresh session is never reverted.
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(format!("{REVERTED_TAG}0"));
                                    }
                                }
                                None => {
                                    let msg = format!("new session: missing id in response: {sess}");
                                    log::error!("{msg}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_SESSION_CREATE,
                                            i18n::K_SESSION_ERROR,
                                            &[msg],
                                        ));
                                    }
                                }
                            },
                            Err(e) => {
                                log::error!("new_session: {e}");
                                if let Ok(mut q) = worker_pending.lock() {
                                    q.push(err_line(
                                        now_ms(),
                                        ec::E_SESSION_CREATE,
                                        i18n::K_SESSION_ERROR,
                                        &[e],
                                    ));
                                }
                            }
                        },
                        Cmd::Open { id, child } => {
                            if id.is_empty() {
                                continue;
                            }
                            log::info!("open session: {id} (child: {child})");
                            current_session = Some(id.to_string());
                            // The status first: QML reads a busy-to-idle change
                            // under one id as that session's run finishing.
                            sync_status_from_fsm(&dispatcher, &status, current_session.as_deref()).await;
                            // Before the history: QML takes a tapped row to
                            // belong to the session this id names.
                            set_current_session(&current_session_shared, &current_session);
                            shown_child = *child;
                            if !child {
                                persist_last_session(Some(id.as_str()));
                            }
                            parts.clear();
                            compaction_messages.clear();
                            reasonings.clear();
                            reasoning_order.clear();
                            text_live.clear();
                            text_order.clear();
                            spoken_parts.clear();
                            last_answer_push = 0;
                            // The compaction state is per-shown-session: a
                            // switch must not leave the "Compacting…" banner
                            // (or the dedup marker) behind on the new session.
                            compaction_seen = None;
                            if let Ok(mut g) = compacting.lock() {
                                *g = false;
                            }
                            clear_tools(&dispatcher, &tools).await;
                            // The clear also drops lines of the session shown
                            // before that are still on their way to QML: a
                            // reconnect reloads the session under a subagent's
                            // page just before QML opens the page's session
                            // again.
                            ended_in_history =
                                load_history(&client, id, &worker_pending, &dispatcher, true).await;
                            show_running_blocks(
                                running_blocks.of(id),
                                &ended_in_history,
                                &mut text_live,
                                &mut reasonings,
                                &mut live_reasoned_ids,
                                &worker_pending,
                            );
                            if !child {
                                ensure_session_model(&client, id, &dispatcher).await;
                            }
                            refresh_sessions(&client, &sessions, &dispatcher).await;
                            // The token belongs to the session now on screen:
                            // show ITS turn state (it may still be working in
                            // the background) rather than a guessed idle.
                            sync_status_from_fsm(&dispatcher, &status, current_session.as_deref()).await;
                            refresh_todo(&client, id, &todos).await;
                        }
                        Cmd::Fork { id, message } => {
                            if id.is_empty() {
                                continue;
                            }
                            match client.fork_session(id, message.as_deref()).await {
                                Ok(sess) => match sess["id"].as_str() {
                                    Some(new_id) => {
                                        log::info!("fork {id} -> {new_id}");
                                        shown_child = false;
                                        current_session = Some(new_id.to_string());
                                        persist_last_session(Some(new_id));
                                        parts.clear();
                                        compaction_messages.clear();
                                        reasonings.clear();
                                        reasoning_order.clear();
                                        text_live.clear();
                                        text_order.clear();
                                        spoken_parts.clear();
                                        last_answer_push = 0;
                                        // The fork is a different session: reset
                                        // the per-shown-session compaction state.
                                        compaction_seen = None;
                                        if let Ok(mut g) = compacting.lock() {
                                            *g = false;
                                        }
                                        clear_tools(&dispatcher, &tools).await;
                                        ended_in_history = load_history(&client, new_id, &worker_pending, &dispatcher, false).await;
                                        ensure_session_model(&client, new_id, &dispatcher).await;
                                        refresh_sessions(&client, &sessions, &dispatcher).await;
                                        set_current_session(&current_session_shared, &current_session);
                                        sync_status_from_fsm(&dispatcher, &status, current_session.as_deref()).await;
                                        refresh_todo(&client, new_id, &todos).await;
                                        request_nav(&nav, 2);
                                    }
                                    None => {
                                        let msg = format!("fork: missing id in response: {sess}");
                                        log::error!("{msg}");
                                        if let Ok(mut q) = worker_pending.lock() {
                                            q.push(err_line(
                                                now_ms(),
                                                ec::E_FORK_FAILED,
                                                i18n::K_SESSION_ERROR,
                                                &[msg],
                                            ));
                                        }
                                    }
                                },
                                Err(e) => {
                                    log::error!("fork_session: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_FORK_FAILED,
                                            i18n::K_SESSION_ERROR,
                                            &[e],
                                        ));
                                    }
                                }
                            }
                        }
                        Cmd::Revert { id, message } => {
                            if id.is_empty() || message.is_empty() {
                                continue;
                            }
                            if current_session.as_deref() != Some(id.as_str()) {
                                log::warn!("revert for non-current session {id}, ignored");
                                continue;
                            }
                            log::info!("revert {id} at {message}");
                            match client.revert_session(id, message).await {
                                Ok(()) => {
                                    parts.clear();
                                    compaction_messages.clear();
                                    reasonings.clear();
                                    reasoning_order.clear();
                                    text_live.clear();
                                    text_order.clear();
                                    spoken_parts.clear();
                                    last_answer_push = 0;
                                    clear_tools(&dispatcher, &tools).await;
                                    ended_in_history = load_history(&client, id, &worker_pending, &dispatcher, false).await;
                                    set_server_status(&status, &markers::ServerConnectionStatus::Idle);
                                    refresh_todo(&client, id, &todos).await;
                                }
                                Err(e) => {
                                    log::error!("revert_session: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_REVERT_FAILED,
                                            i18n::K_SESSION_ERROR,
                                            &[e],
                                        ));
                                    }
                                }
                            }
                        }
                        Cmd::Unrevert { id } => {
                            if id.is_empty() {
                                continue;
                            }
                            if current_session.as_deref() != Some(id.as_str()) {
                                log::warn!("unrevert for non-current session {id}, ignored");
                                continue;
                            }
                            log::info!("unrevert {id}");
                            match client.unrevert_session(id).await {
                                Ok(()) => {
                                    parts.clear();
                                    compaction_messages.clear();
                                    reasonings.clear();
                                    reasoning_order.clear();
                                    text_live.clear();
                                    text_order.clear();
                                    spoken_parts.clear();
                                    last_answer_push = 0;
                                    clear_tools(&dispatcher, &tools).await;
                                    ended_in_history = load_history(&client, id, &worker_pending, &dispatcher, false).await;
                                    set_server_status(&status, &markers::ServerConnectionStatus::Idle);
                                }
                                Err(e) => {
                                    log::error!("unrevert_session: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_UNREVERT_FAILED,
                                            i18n::K_SESSION_ERROR,
                                            &[e],
                                        ));
                                    }
                                }
                            }
                        }
                        #[cfg(debug_assertions)]
                        Cmd::MockPermission => {
                            let mut st = dispatcher.lock().await;
                            st.permissions.push(opencode_client::types::PermissionRequest {
                                id: format!("mock-perm-{}", std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_millis()).unwrap_or(0)),
                                session_id: "mock-session".to_string(),
                                action: "bash".to_string(),
                                resources: vec!["npm install && npm run build".to_string()],
                                save: None,
                                metadata: None,
                                source: None,
                                message: Some("Разрешить запуск команды?".to_string()),
                            });
                            drop(st);
                            refresh_permissions_json(&dispatcher, &permissions).await;
                        }
                        Cmd::Permission { session, id, response, message } => {
                            if session.is_empty() || id.is_empty() {
                                continue;
                            }
                            // "Ask every time" disables remembering approvals even
                            // if a stale caller sends `always`; the bridge/QML also
                            // hide that option, this keeps the server consistent.
                            let response = if *response == PermissionReplyKind::Always
                                && !Settings::load().permission_remember
                            {
                                log::info!(
                                    "permission {session}/{id}: ask-every-time mode, treating always as once"
                                );
                                PermissionReplyKind::Once
                            } else {
                                *response
                            };
                            // Mock permission doesn't exist on server — just remove from queue.
                            // (This branch is only in debug build; no point looking for mock-session in release.)
                            #[cfg(debug_assertions)]
                            if session == "mock-session" {
                                let mut st = dispatcher.lock().await;
                                st.permissions.pop(id);
                                drop(st);
                                refresh_permissions_json(&dispatcher, &permissions).await;
                                log::info!("permission mock {id} removed from queue");
                                continue;
                            }
                            match client
                                .answer_permission(session, id, &response, message.as_deref())
                                .await
                            {
                                Ok(true) => {
                                    log::info!("permission {session}/{id} -> {response:?}");
                                    // Drop it from the queue right away; the
                                    // `permission.replied` event does the same.
                                    {
                                        let mut st = dispatcher.lock().await;
                                        st.permissions.pop(id);
                                    }
                                    set_permission_error(&permission_error, "");
                                    refresh_permissions_json(&dispatcher, &permissions).await;
                                }
                                Ok(false) => {
                                    let msg = "the server did not accept the answer — try again".to_string();
                                    log::warn!("permission {session}/{id}: {msg}");
                                    // The request is still pending — keep the card
                                    // and tell the user why nothing happened.
                                    set_permission_error(&permission_error, &msg);
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_PERMISSION_ANSWER_FAILED,
                                            i18n::K_SERVER_ERROR,
                                            &[msg],
                                        ));
                                    }
                                    refresh_permissions_json(&dispatcher, &permissions).await;
                                }
                                Err(e) => {
                                    log::error!("answer_permission: {e}");
                                    // The card stays on screen: the user must be
                                    // able to answer again (the queue is only
                                    // cleared on success).
                                    let msg = format!("could not answer: {e}");
                                    set_permission_error(&permission_error, &msg);
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_PERMISSION_ANSWER_FAILED,
                                            i18n::K_SERVER_ERROR,
                                            &[msg],
                                        ));
                                    }
                                    refresh_permissions_json(&dispatcher, &permissions).await;
                                }
                            }
                        }
                        Cmd::RemoveSavedPermission { id } => {
                            if id.is_empty() {
                                continue;
                            }
                            match client.remove_saved_permission(&id).await {
                                Ok(true) => log::info!("saved permission {id} revoked"),
                                Ok(false) => {
                                    let msg = format!("the server did not accept revoking saved permission {id}");
                                    log::warn!("{msg}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_PERMISSION_REVOKE_FAILED,
                                            i18n::K_SERVER_ERROR,
                                            &[msg],
                                        ));
                                    }
                                }
                                Err(e) => {
                                    log::error!("remove_saved_permission: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_PERMISSION_REVOKE_FAILED,
                                            i18n::K_SERVER_ERROR,
                                            &[e],
                                        ));
                                    }
                                }
                            }
                            refresh_saved_permissions_json(&client, &saved_permissions).await;
                        }
                        Cmd::Form { session, id, answer } => {
                            if session.is_empty() || id.is_empty() {
                                continue;
                            }
                            // No answer → the user dismissed the form: cancel it.
                            let result = match answer {
                                Some(a) => client.reply_form(session, id, a.clone()).await,
                                None => client.cancel_form(session, id, None).await,
                            };
                            match result {
                                Ok(accepted) => {
                                    if accepted {
                                        log::info!("form {session}/{id} settled");
                                    } else {
                                        let msg = format!("the server did not accept the form answer ({id})");
                                        log::warn!("{msg}");
                                        if let Ok(mut q) = worker_pending.lock() {
                                            q.push(err_line(
                                                now_ms(),
                                                ec::E_FORM_ANSWER_FAILED,
                                                i18n::K_SERVER_ERROR,
                                                &[msg],
                                            ));
                                        }
                                    }
                                    // Drop it from the queue right away; the
                                    // `form.replied`/`form.cancelled` event does
                                    // the same.
                                    {
                                        let mut st = dispatcher.lock().await;
                                        st.forms.pop(id);
                                    }
                                    refresh_forms_json(&dispatcher, &forms).await;
                                }
                                Err(e) => {
                                    log::error!("form {session}/{id}: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_FORM_ANSWER_FAILED,
                                            i18n::K_SERVER_ERROR,
                                            &[e],
                                        ));
                                    }
                                }
                            }
                        }
                        Cmd::Summarize { id } => {
                            if id.is_empty() {
                                continue;
                            }
                            // Show the "compacting" banner the instant the user
                            // asks.
                            if current_session.as_deref() == Some(id.as_str()) {
                                if let Ok(mut g) = compacting.lock() {
                                    *g = true;
                                }
                            }
                            // `POST /summarize` (v1) / `POST /compact` (v2) on the
                            // server only returns once the whole compaction is
                            // DONE (~20 s). Awaiting it here would freeze this loop
                            // — the very loop that reads the SSE stream — so every
                            // live event of the compaction (the growing summary
                            // text) would only be drained after the fact, and then
                            // immediately wiped by the `session.compacted` reload:
                            // the summary bubble would never grow live. Run the
                            // blocking POST off-task so SSE keeps flowing while it
                            // is written.
                            //
                            // The model gate was removed: the v2 server takes the
                            // model from the session itself (its GET/list carry no
                            // `model` field at all), and the v1 server accepts the
                            // ids only as hints — requiring them here silently
                            // blocked every compact on v2.
                            let task_client = client.clone();
                            let task_compacting = compacting.clone();
                            let task_pending = worker_pending.clone();
                            let task_id = id.clone();
                            tokio::spawn(async move {
                                use opencode_client::types::v2::keys as k;
                                let mut provider = String::new();
                                let mut model = String::new();
                                if let Ok(s) = task_client.get_session(&task_id).await {
                                    provider = s[k::MODEL][k::PROVIDER_ID]
                                        .as_str()
                                        .unwrap_or("")
                                        .to_string();
                                    model = s[k::MODEL][k::ID].as_str().unwrap_or("").to_string();
                                }
                                match task_client
                                    .summarize_session(&task_id, &provider, &model)
                                    .await
                                {
                                    Ok(()) => log::info!("summarize {task_id} requested"),
                                    Err(e) => {
                                        log::error!("summarize_session: {e}");
                                        if let Ok(mut q) = task_pending.lock() {
                                            q.push(err_line(
                                                now_ms(),
                                                ec::E_SUMMARIZE_FAILED,
                                                i18n::K_SERVER_ERROR,
                                                &[e],
                                            ));
                                        }
                                    }
                                }
                                // The compaction is over (the buffered
                                // `session.compacted` also clears this for the
                                // shown session; do it here too so a failed or
                                // duplicate path never leaves the banner on).
                                if let Ok(mut g) = task_compacting.lock() {
                                    *g = false;
                                }
                            });
                        }
                        Cmd::SetDelivery { session, id, delivery } => {
                            match client.update_inbox(session, id, *delivery).await {
                                // `session.inbox.delivery.changed` relabels it.
                                Ok(api::InboxUpdate::Changed) => {}
                                // Delivered or cancelled meanwhile, or already
                                // that delivery: re-read what the server holds.
                                Ok(api::InboxUpdate::Conflict) => {
                                    refresh_inbox(&client, &dispatcher, &inbox, current_session.as_deref()).await;
                                }
                                Err(e) => {
                                    log::warn!("update_inbox {id}: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_INBOX_UPDATE_FAILED,
                                            i18n::K_PROMPT_ERROR,
                                            &[e],
                                        ));
                                    }
                                }
                            }
                        }
                        Cmd::RetryPrompt { id } => {
                            let again = dispatcher.lock().await.inbox.retry(id);
                            if let Some(e) = again {
                                match e.kind {
                                    // Same id: the server answers a prompt it
                                    // already admitted with that record.
                                    opencode_client::state::inbox::EntryKind::User { text, files } => {
                                        if let Ok(mut q) = worker_prompts.lock() {
                                            q.push(OutgoingPrompt { id: e.id, text, files, delivery: Some(e.delivery) });
                                        }
                                    }
                                    opencode_client::state::inbox::EntryKind::Synthetic
                                    | opencode_client::state::inbox::EntryKind::Compaction
                                    | opencode_client::state::inbox::EntryKind::Move => {}
                                }
                                publish_inbox(&dispatcher, &inbox).await;
                            }
                        }
                        Cmd::EditPrompt { id } => {
                            let (taken, session) = {
                                let mut st = dispatcher.lock().await;
                                (st.inbox.take_failed(id), st.inbox.session().map(str::to_string))
                            };
                            if let Some(e) = taken {
                                // The failed send may have reached the server
                                // after all; the edit replaces it, so it must
                                // not be delivered too. The server answers
                                // success whether or not it holds the id.
                                if let Some(sid) = session {
                                    if let Err(e) = client.cancel_inbox(&sid, id).await {
                                        log::info!("cancel_inbox {id} after edit: {e}");
                                    }
                                }
                                match e.kind {
                                    opencode_client::state::inbox::EntryKind::User { text, .. } => {
                                        if let Ok(mut q) = worker_pending.lock() {
                                            q.push(format!("{RESTORE_DRAFT_TAG}{text}"));
                                        }
                                    }
                                    opencode_client::state::inbox::EntryKind::Synthetic
                                    | opencode_client::state::inbox::EntryKind::Compaction
                                    | opencode_client::state::inbox::EntryKind::Move => {}
                                }
                                publish_inbox(&dispatcher, &inbox).await;
                            }
                        }
                        Cmd::CancelInbox { session, id } => {
                            // Marked first, so a second tap sends nothing.
                            if !dispatcher.lock().await.inbox.request_cancel(id) {
                                continue;
                            }
                            publish_inbox(&dispatcher, &inbox).await;
                            // Success proves nothing (the server answers it
                            // for a prompt already delivered too):
                            // `session.inbox.cancelled` settles it.
                            if let Err(e) = client.cancel_inbox(session, id).await {
                                log::warn!("cancel_inbox {id}: {e}");
                                if let Ok(mut q) = worker_pending.lock() {
                                    q.push(err_line(
                                        now_ms(),
                                        ec::E_INBOX_CANCEL_FAILED,
                                        i18n::K_PROMPT_ERROR,
                                        &[e],
                                    ));
                                }
                                dispatcher.lock().await.inbox.cancel_failed(id);
                                publish_inbox(&dispatcher, &inbox).await;
                            }
                        }
                        Cmd::Abort { id, resume } => {
                            if id.is_empty() {
                                continue;
                            }
                            match client.abort(id, *resume).await {
                                // The run stops: its `execution.interrupted`
                                // sets the status, through the dispatcher like
                                // every turn change. Setting Idle here as well
                                // would flicker when the server resumes at once.
                                Ok(true) => log::info!("abort {id}"),
                                // Nothing was running (a turn end we missed):
                                // no event will come, so stop looking busy.
                                Ok(false) => {
                                    log::info!("abort {id}: nothing was running");
                                    set_server_status(&status, &markers::ServerConnectionStatus::Idle);
                                }
                                Err(e) => {
                                    log::error!("abort: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_ABORT_FAILED,
                                            i18n::K_SERVER_ERROR,
                                            &[e],
                                        ));
                                    }
                                }
                            }
                        }
                        Cmd::SetModel { id, provider, model, variant } => {
                            if id.is_empty() {
                                continue;
                            }
                            match client.set_model(id, provider, model, variant.as_deref()).await {
                                Ok(()) => {
                                    log::info!("set_model {id} -> {provider}/{model} variant={variant:?}");
                                    // Record it immediately so the picker/sessions
                                    // list reflect the change even before the
                                    // `session.model.selected` event arrives.
                                    dispatcher.lock().await.session_models.insert(
                                        id.clone(),
                                        (provider.clone(), model.clone()),
                                    );
                                    refresh_sessions(&client, &sessions, &dispatcher).await;
                                }
                                // Same "session gone" case as a prompt: open a
                                // fresh session and apply the chosen model to it.
                                Err(e) if is_http_not_found(&e) && session_recovery_allowed(&mut last_session_recovery) => {
                                    log::warn!("set_model: session {id} not found; starting a new session with {provider}/{model}");
                                    pending_model = Some((provider.clone(), model.clone(), variant.clone()));
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(svc_line(now_ms(), i18n::K_SESSION_GONE, &[]));
                                    }
                                    if let Ok(mut q) = commands.lock() {
                                        q.push(Cmd::New { title: None }.to_value().to_string());
                                    }
                                }
                                Err(e) => {
                                    log::error!("set_model: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_MODEL_SWITCH_FAILED,
                                            i18n::K_MODEL_SWITCH_FAILED,
                                            &[e],
                                        ));
                                    }
                                }
                            }
                        }
                        Cmd::SetMode { id, mode } => {
                            if id.is_empty() {
                                continue;
                            }
                            if !mode.is_empty() {
                                session_agents.insert(id.to_string(), mode.to_string());
                            }
                            match client.set_session_agent(id, mode).await {
                                Ok(()) => log::info!("set_mode {id} -> {mode}"),
                                Err(e) => {
                                    log::error!("set_mode: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_SET_MODE_FAILED,
                                            i18n::K_SERVER_ERROR,
                                            &[e],
                                        ));
                                    }
                                }
                            }
                        }
                        Cmd::Rename { id, title } => {
                            if id.is_empty() {
                                continue;
                            }
                            match client.rename_session(id, title).await {
                                Ok(()) => {
                                    log::info!("renamed {id} -> {title:?}");
                                    refresh_sessions(&client, &sessions, &dispatcher).await;
                                }
                                Err(e) => {
                                    log::error!("rename_session: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_RENAME_FAILED,
                                            i18n::K_SESSION_ERROR,
                                            &[e],
                                        ));
                                    }
                                }
                            }
                        }
                        Cmd::Delete { id } => {
                            if id.is_empty() {
                                continue;
                            }
                            match client.delete_session(id).await {
                                Ok(()) => {
                                    log::info!("deleted {id}");
                                    if current_session.as_deref() == Some(id.as_str()) {
                                        current_session = None;
                                        persist_last_session(None);
                                        set_current_session(&current_session_shared, &current_session);
                                        sync_status_from_fsm(&dispatcher, &status, current_session.as_deref()).await;
                                        if let Ok(mut g) = todos.lock() {
                                            *g = "[]".to_string();
                                        }
                                    }
                                    refresh_sessions(&client, &sessions, &dispatcher).await;
                                }
                                Err(e) => {
                                    log::error!("delete_session: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_DELETE_FAILED,
                                            i18n::K_SESSION_ERROR,
                                            &[e],
                                        ));
                                    }
                                }
                            }
                        }
                        Cmd::DeleteAll => {
                            let ids: Vec<String> = match client.list_sessions().await {
                                Ok(v) => v
                                    .as_array()
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(|s| {
                                                s["id"].as_str().map(|x| x.to_string())
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default(),
                                Err(e) => {
                                    log::error!("delete_all: list_sessions: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_DELETE_ALL_FAILED,
                                            i18n::K_SESSION_ERROR,
                                            &[e],
                                        ));
                                    }
                                    Vec::new()
                                }
                            };
                            if ids.is_empty() {
                                log::info!("delete_all: сессий нет");
                            } else {
                                let mut ok = 0;
                                for id in &ids {
                                    match client.delete_session(id).await {
                                        Ok(()) => ok += 1,
                                        Err(e) => {
                                            log::error!("delete_all: {id}: {e}");
                                            if let Ok(mut q) = worker_pending.lock() {
                                                q.push(err_line(
                                                    now_ms(),
                                                    ec::E_DELETE_ALL_FAILED,
                                                    i18n::K_SESSION_ERROR,
                                                    &[format!("{id}: {e}")],
                                                ));
                                            }
                                        }
                                    }
                                }
                                log::info!("delete_all: удалено {ok}/{}", ids.len());
                            }
                            if current_session.is_some() {
                                current_session = None;
                                persist_last_session(None);
                                set_current_session(&current_session_shared, &current_session);
                                sync_status_from_fsm(&dispatcher, &status, current_session.as_deref()).await;
                                if let Ok(mut g) = todos.lock() {
                                    *g = "[]".to_string();
                                }
                            }
                            refresh_sessions(&client, &sessions, &dispatcher).await;
                            // After deleting all sessions, immediately create a new one — the chat must not be empty.
                            match client.create_session(None).await {
                                Ok(sess) => match sess["id"].as_str() {
                                    Some(id) => {
                                        log::info!("delete_all: creating new session {id}");
                                        current_session = Some(id.to_string());
                                        persist_last_session(Some(id));
                                        parts.clear();
                                        compaction_messages.clear();
                                        reasonings.clear();
                                        reasoning_order.clear();
                                        text_live.clear();
                                        text_order.clear();
                                        spoken_parts.clear();
                                        last_answer_push = 0;
                                        // A brand-new session: no compaction state
                                        // from the deleted one survives.
                                        compaction_seen = None;
                                        if let Ok(mut g) = compacting.lock() {
                                            *g = false;
                                        }
                                        clear_tools(&dispatcher, &tools).await;
                                        set_current_session(&current_session_shared, &current_session);
                                        sync_status_from_fsm(&dispatcher, &status, current_session.as_deref()).await;
                                        if let Ok(mut g) = todos.lock() {
                                            *g = "[]".to_string();
                                        }
                                        // A new session must appear in the sessions list immediately.
                                        refresh_sessions(&client, &sessions, &dispatcher).await;
                                    }
                                    None => {
                                        let msg = format!("delete all: new session has no id: {sess}");
                                        log::error!("{msg}");
                                        if let Ok(mut q) = worker_pending.lock() {
                                            q.push(err_line(
                                                now_ms(),
                                                ec::E_SESSION_CREATE,
                                                i18n::K_SESSION_ERROR,
                                                &[msg],
                                            ));
                                        }
                                    }
                                },
                                Err(e) => {
                                    log::error!("delete_all: create_session: {e}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_SESSION_CREATE,
                                            i18n::K_SESSION_ERROR,
                                            &[e],
                                        ));
                                    }
                                }
                            }
                            request_nav(&nav, 2);
                        }
                        Cmd::VoiceLang { .. }
                        | Cmd::VoiceSelectStt { .. }
                        | Cmd::VoiceSelectTts { .. }
                        | Cmd::VoiceDownload { .. }
                        | Cmd::VoiceDownloadCancel { .. }
                        | Cmd::VoiceDelete { .. }
                        | Cmd::VoiceRecordStart
                        | Cmd::VoiceRecordStop
                        | Cmd::VoiceStt
                        | Cmd::VoiceTts { .. }
                        | Cmd::VoiceTtsMode { .. }
                        | Cmd::VoiceTtsCancel
                        | Cmd::VoiceTtsPlayed { .. }
                        | Cmd::VoiceCatalogUpdate => {
                            voice::run_command(&voice, &command, &worker_pending).await;
                        }

                        Cmd::GetSettings => {
                            let mut st = Settings::load();
                            st.save();
                            if let Ok(mut g) = settings.lock() {
                                *g = st.to_json();
                            }
                        }
                        Cmd::SaveSettings { value } => {
                            let mut value = value.clone();
                            value.save();
                            if let Ok(mut g) = settings.lock() {
                                *g = value.to_json();
                            }
                        }
                        Cmd::SetWorkdir { workdir } => {
                            let mut st = Settings::load();
                            st.workdir = workdir.clone();
                            st.save();
                            if let Ok(mut g) = settings.lock() {
                                *g = st.to_json();
                            }
                        }
                        Cmd::SetProviderKey { provider, key } => {
                            let key = key.trim().to_string();
                            if key.is_empty() {
                                if let Ok(mut q) = worker_pending.lock() {
                                    q.push(err_line(now_ms(), ec::E_AUTH_EMPTY, i18n::K_AUTH_EMPTY, &[]));
                                }
                            } else {
                                // Check the key with the provider first (Anthropic
                                // only): a refused key is not stored at all; an
                                // unreachable provider does not block saving.
                                use opencode_client::auth::{self as oauth, KeyCheck};
                                let check = if provider == oauth::ANTHROPIC_PROVIDER {
                                    oauth::check_anthropic_key(&key).await
                                } else {
                                    KeyCheck::Valid
                                };
                                if let KeyCheck::Rejected(why) = &check {
                                    log::warn!("auth: {provider:?} refused the new key ({why}); not saving it");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_AUTH_KEY_INVALID,
                                            i18n::K_AUTH_KEY_INVALID,
                                            &[provider.clone(), why.clone()],
                                        ));
                                    }
                                    continue;
                                }
                                match client.set_api_key(&provider, &key).await {
                                    Ok(()) => {
                                        log::info!("auth: saved API key for provider {provider:?} ({check:?})");
                                        oauth::clear_rejected(&provider);
                                        // The provider's models appear in the
                                        // catalog at once; reload the picker
                                        // and the "key set" state.
                                        oauth::refresh_connected(&client).await;
                                        refresh_models(&client, &models).await;
                                        if let Ok(mut q) = worker_pending.lock() {
                                            match &check {
                                                KeyCheck::Unverified(why) => q.push(svc_line(
                                                    now_ms(),
                                                    i18n::K_AUTH_KEY_UNVERIFIED,
                                                    &[provider.clone(), why.clone()],
                                                )),
                                                KeyCheck::Valid | KeyCheck::Rejected(_) => q.push(svc_line(
                                                    now_ms(),
                                                    i18n::K_AUTH_SAVED,
                                                    &[provider.clone()],
                                                )),
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        log::warn!("auth: failed to save key for {provider:?}: {e}");
                                        if let Ok(mut q) = worker_pending.lock() {
                                            q.push(err_line(
                                                now_ms(),
                                                ec::E_AUTH_SAVE_FAILED,
                                                i18n::K_AUTH_SAVE_FAILED,
                                                &[provider.clone(), e],
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        Cmd::ConsoleLogin => {
                            if let Err(e) = console_login.begin(&client).await {
                                log::warn!("console login: {e}");
                                if let Ok(mut q) = worker_pending.lock() {
                                    q.push(err_line(
                                        now_ms(),
                                        ec::E_AUTH_SIGNIN_FAILED,
                                        i18n::K_AUTH_SIGNIN_FAILED,
                                        &[e],
                                    ));
                                }
                            }
                        }
                        Cmd::ConsoleLoginCancel => {
                            console_login.cancel();
                            log::info!("console login: cancelled");
                        }
                    }
                }

                // Advance a pending device login: one throttled status poll of
                // the server's attempt. Event-driven on the server side (it
                // polls the provider itself); this only reads its answer.
                console_login.poll(&client).await;

                // A key was rejected mid-session: rebuild the catalog so that
                // provider's models are shown locked again.
                if opencode_client::auth::take_models_dirty() {
                    refresh_models(&client, &models).await;
                }

                // Device login finished: on success reload the server config so
                // the fresh account (org/models) is used, then tell the user.
                if let Some(ok) = console_login.take_finished() {
                    let msg = console_login.message();
                    if ok {
                        log::info!("console login: success, disposing instances to reload config");
                        if let Err(e) = client.global_dispose().await {
                            log::warn!("console login: /global/dispose failed: {e}");
                            if let Ok(mut q) = worker_pending.lock() {
                                q.push(err_line(
                                    now_ms(),
                                    ec::E_SIGNIN_RELOAD_FAILED,
                                    i18n::K_SERVER_ERROR,
                                    &[e],
                                ));
                            }
                        }
                        opencode_client::auth::refresh_connected(&client).await;
                        refresh_models(&client, &models).await;
                        // The reload rebuilds the catalog asynchronously; keep a
                        // delayed refresh even if the SSE model.updated is missed.
                        model_refresh_due = Some(Instant::now() + Duration::from_millis(600));
                        if let Ok(mut q) = worker_pending.lock() {
                            q.push(svc_line(now_ms(), i18n::K_AUTH_SIGNED_IN, &[]));
                        }
                    } else {
                        log::warn!("console login: failed: {msg}");
                        if let Ok(mut q) = worker_pending.lock() {
                            q.push(err_line(now_ms(), ec::E_AUTH_SIGNIN_FAILED, i18n::K_AUTH_SIGNIN_FAILED, &[msg]));
                        }
                    }
                }

                for prompt in worker_prompts.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default() {
                    log::info!("QML prompt: {:?} ({} attachment(s))", prompt.text, prompt.files.len());
                    if shown_child {
                        log::error!("prompt refused: the shown session is a subagent's");
                        if let Ok(mut q) = worker_pending.lock() {
                            q.push(err_line(
                                now_ms(),
                                ec::E_SUBAGENT_READ_ONLY,
                                i18n::K_PROMPT_ERROR,
                                &["a subagent's session is read-only".to_string()],
                            ));
                            q.push(format!("{RESTORE_DRAFT_TAG}{}", prompt.text));
                        }
                        continue;
                    }
                    // A send can land mid-turn: remember whether a run was
                    // already going, so a failed send does not end it on screen.
                    let was_running = match current_session.as_deref() {
                        Some(sid) => session_running(&dispatcher, sid).await,
                        None => false,
                    };
                    // A session this send creates starts with an empty inbox.
                    let created_here = current_session.is_none();
                    // A run that is going owns the status, which may be a
                    // server retry with its countdown.
                    if !was_running {
                        set_server_status(&status, &markers::ServerConnectionStatus::Busy);
                    }
                    // Create a session if there is none.
                    if current_session.is_none() {
                        match client.create_session(None).await {
                            Ok(sess) => match sess["id"].as_str() {
                                Some(id) => {
                                    current_session = Some(id.to_string());
                                    persist_last_session(Some(id));
                                    set_current_session(&current_session_shared, &current_session);
                                }
                                None => {
                                    let msg = format!("в ответе нет session.id: {sess}");
                                    log::error!("{msg}");
                                    if let Ok(mut q) = worker_pending.lock() {
                                        q.push(err_line(
                                            now_ms(),
                                            ec::E_SESSION_CREATE,
                                            i18n::K_SESSION_ERROR,
                                            &[msg],
                                        ));
                                    }
                                    set_server_status(&status, &markers::ServerConnectionStatus::Idle);
                                    continue;
                                }
                            },
                            Err(e) => {
                                log::error!("create_session: {e}");
                                let emsg = e.to_string();
                                if let Ok(mut q) = worker_pending.lock() {
                                    q.push(err_line(
                                        now_ms(),
                                        ec::E_SESSION_CREATE,
                                        i18n::K_SESSION_ERROR,
                                        &[emsg],
                                    ));
                                }
                                set_server_status(&status, &markers::ServerConnectionStatus::Idle);
                                continue;
                            }
                        }
                    }
                    if let Some(sid) = current_session.clone() {
                        // The tool feed is not cleared here: a prompt sent
                        // mid-turn steers the running turn, whose tools stay.
                        // It is cleared when a delivery starts a new turn.
                        // A new prompt drops the reverted tail server-side
                        // (SessionRevert.cleanup), so the "History reverted"
                        // banner no longer applies — clear it here so EVERY send
                        // path is covered (text input AND voice/PTT), not just
                        // QML `send()`. This is the "clear on new history" hook.
                        if let Ok(mut q) = worker_pending.lock() {
                            q.push(format!("{REVERTED_TAG}0"));
                        }
                        // The shown session changed in this tick (opened by a
                        // command before this send, or created for it): its
                        // inbox comes from the server, unless it is new.
                        if follow_inbox_session(&dispatcher, Some(&sid)).await {
                            turns.reset(session_running(&dispatcher, &sid).await);
                            if !created_here {
                                resync_inbox(&client, &dispatcher, &inbox, Some(&sid)).await;
                            }
                        }
                        // Without a choice the server steers.
                        let shown_delivery = prompt.delivery.unwrap_or(Delivery::Steer);
                        dispatcher.lock().await.inbox.sent(&prompt.id, &prompt.text, &prompt.files, shown_delivery);
                        publish_inbox(&dispatcher, &inbox).await;
                        let sent = client.prompt_async(&sid, &prompt.text, &prompt.files, session_agents.get(&sid).cloned(), &api::PromptOptions { id: Some(prompt.id.clone()), delivery: prompt.delivery }).await;
                        {
                            let mut st = dispatcher.lock().await;
                            match &sent {
                                Ok(_) => st.inbox.send_ok(&prompt.id),
                                Err(e) => st.inbox.send_failed(&prompt.id, e),
                            }
                        }
                        publish_inbox(&dispatcher, &inbox).await;
                        match sent {
                            // The session is gone on this server (deleted, or it
                            // belongs to a directory that no longer exists): start
                            // a fresh session and resend the prompt there, once.
                            Err(e) if is_http_not_found(&e) && session_recovery_allowed(&mut last_session_recovery) => {
                                log::warn!("prompt_async: session {sid} not found; starting a new session and resending");
                                if let Ok(mut q) = worker_pending.lock() {
                                    q.push(svc_line(now_ms(), i18n::K_SESSION_GONE, &[]));
                                }
                                if let Ok(mut q) = commands.lock() {
                                    q.push(Cmd::New { title: None }.to_value().to_string());
                                }
                                if let Ok(mut q) = worker_prompts.lock() {
                                    q.push(prompt.resend());
                                }
                            }
                            Err(e) => {
                                log::error!("prompt_async: {e}");
                                let emsg = if is_http_not_found(&e) {
                                    i18n::K_SESSION_GONE_RETRY.to_string()
                                } else {
                                    e.to_string()
                                };
                                if let Ok(mut q) = worker_pending.lock() {
                                    let code = if is_http_not_found(&e) {
                                        ec::E_SESSION_GONE
                                    } else {
                                        ec::E_PROMPT_SEND
                                    };
                                    q.push(err_line(now_ms(), code, i18n::K_PROMPT_ERROR, &[emsg]));
                                }
                                // Only this send failed: a run that was going
                                // goes on, and its events own the status.
                                if !was_running {
                                    set_server_status(&status, &markers::ServerConnectionStatus::Idle);
                                }
                            }
                            // The chat line, with its id, is added when the
                            // server delivers the prompt (session.inbox.delivered).
                            Ok(Some(_)) => {}
                            // No id in the answer: a server anomaly on v2
                            // (the id is part of a successful response).
                            Ok(None) => {
                                log::warn!("prompt_async returned no user message id");
                                if let Ok(mut q) = worker_pending.lock() {
                                    q.push(err_line(
                                        now_ms(),
                                        ec::E_PROMPT_SEND,
                                        i18n::K_PROMPT_ERROR,
                                        &["the server returned no message id".to_string()],
                                    ));
                                }
                            }
                        }
                    }
                }

                // Safety-net refreshes; the SSE stream is the fast path. Every ~3 s
                // while the app is on screen, every ~30 s in the background
                // (each round is four HTTP requests to the local server).
                let app_active = opencode_client::bridge::app::APP_ACTIVE
                    .load(std::sync::atomic::Ordering::Relaxed);
                let (slow_every, snap_every) = if app_active { (15, 5) } else { (150, 25) };
                // Every ~3 seconds refresh sessions list and TODOs for current session.
                if ticks % slow_every == 0 {
                    refresh_sessions(&client, &sessions, &dispatcher).await;
                    if let Some(sid) = current_session.clone() {
                        refresh_todo(&client, &sid, &todos).await;
                    }
                    // Reconcile the form queue with the server (the SSE event is
                    // the fast path; this poll is the safety net).
                    refresh_forms(&client, &dispatcher, &forms, current_session.as_deref()).await;
                    // Same safety net for the permission requests (the SSE
                    // event is the fast path).
                    refresh_permissions(
                        &client,
                        &dispatcher,
                        &permissions,
                        current_session.as_deref(),
                    )
                    .await;
                    // And for the inbox (the SSE events are the fast path).
                    refresh_inbox(&client, &dispatcher, &inbox, current_session.as_deref()).await;
                }

                // Every ~1 second — snapshot of tools and permission requests for QML.
                if ticks % snap_every == 0 {
                    refresh_tools_json(&dispatcher, &tools).await;
                    refresh_permissions_json(&dispatcher, &permissions).await;
                    refresh_forms_json(&dispatcher, &forms).await;
                }
            }
        }
    }
}

/// Load compact sessions list into shared buffer for QML.
///
/// `dispatcher` supplies the per-session current model tracked from v2
/// `session.model.selected` / `session.step.started` / history. The v2 session
/// list includes `model` only once the server has bound one, so this fills the
/// gap for sessions whose model we learned another way.
async fn refresh_sessions(
    client: &impl api::OpenCodeApi,
    sessions: &Arc<std::sync::Mutex<String>>,
    dispatcher: &event::dispatcher::SharedState,
) {
    let tracked_models: std::collections::HashMap<String, (String, String)> = {
        let state = dispatcher.lock().await;
        state.session_models.clone()
    };
    match client.list_sessions().await {
        Ok(v) => {
            let compact: Vec<serde_json::Value> = v
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|s| {
                            let id = s.get(keys::ID)?.clone();
                            let title = s
                                .get(keys::TITLE)
                                .cloned()
                                .unwrap_or(serde_json::Value::String(String::new()));
                            let updated = s
                                .get(keys::TIME)
                                .and_then(|t| t.get(keys::UPDATED))
                                .cloned()
                                .unwrap_or(serde_json::Value::Number(0.into()));
                            // Prefer the server's `model` (v1); fall back to the
                            // model we tracked from `session.model.selected`
                            // (v2, whose list has no `model`).
                            let id_str = id.as_str().unwrap_or("");
                            let tracked = tracked_models.get(id_str);
                            let provider_id = s
                                .get(keys::MODEL)
                                .and_then(|m| m.get(keys::PROVIDER_ID))
                                .cloned()
                                .unwrap_or_else(|| {
                                    serde_json::Value::String(
                                        tracked.map(|(p, _)| p.clone()).unwrap_or_default(),
                                    )
                                });
                            let model_id = s
                                .get(keys::MODEL)
                                .and_then(|m| m.get(keys::ID))
                                .cloned()
                                .unwrap_or_else(|| {
                                    serde_json::Value::String(
                                        tracked.map(|(_, m)| m.clone()).unwrap_or_default(),
                                    )
                                });
                            // Reasoning preset; "" when the server list has
                            // no model yet (the picker then shows "Default").
                            let variant = s
                                .get(keys::MODEL)
                                .and_then(|m| m.get(keys::VARIANT))
                                .cloned()
                                .unwrap_or(serde_json::Value::String(String::new()));
                            let cost = s
                                .get(keys::COST)
                                .cloned()
                                .unwrap_or(serde_json::Value::Number(0.into()));
                            let tokens = s
                                .get(keys::TOKENS)
                                .cloned()
                                .unwrap_or(serde_json::Value::Null);
                            Some(serde_json::json!({
                                "id": id,
                                "title": title,
                                "updated": updated,
                                "providerID": provider_id,
                                "modelID": model_id,
                                "variant": variant,
                                "cost": cost,
                                "tokens": tokens,
                            }))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let json = serde_json::Value::Array(compact).to_string();
            if let Ok(mut g) = sessions.lock() {
                *g = json;
            }
        }
        Err(e) => log::error!("list_sessions: {e}"),
    }
}

/// Load session TODOs into shared buffer for QML.
async fn refresh_todo(
    client: &impl api::OpenCodeApi,
    session_id: &str,
    todos: &Arc<std::sync::Mutex<String>>,
) {
    match client.session_todo(session_id).await {
        Ok(v) => {
            if let Ok(mut g) = todos.lock() {
                *g = v.to_string();
            }
        }
        Err(e) => log::error!("session_todo: {e}"),
    }
}

// Model-catalog fields for QML (the picker greys out and explains locked rows).
const QML_LOCKED: &str = "locked";
const QML_LOCK_REASON: &str = "lockReason";
/// No key stored for the provider.
const LOCK_NO_KEY: &str = "nokey";
/// A key is stored but the provider refused it.
const LOCK_REJECTED: &str = "rejected";

/// Add the models of key-unlockable providers that the server does not list
/// (no key yet) as locked rows, from opencode's cached models.dev catalog. When
/// the catalog is unavailable, a single row with an empty `modelID` keeps the
/// provider visible so the picker can still say "add a key to unlock".
fn append_locked_models(flat: &mut Vec<serde_json::Value>) {
    let mut catalog: Option<Option<serde_json::Value>> = None;
    for provider in opencode_client::auth::LOCKABLE_PROVIDERS {
        let listed = flat
            .iter()
            .any(|m| m["providerID"].as_str() == Some(*provider));
        if listed {
            continue;
        }
        let cat = catalog.get_or_insert_with(opencode_client::auth::read_models_catalog);
        let models = cat
            .as_ref()
            .map(|c| opencode_client::auth::catalog_models(c, provider))
            .unwrap_or_default();
        if models.is_empty() {
            flat.push(serde_json::json!({
                "providerID": provider,
                "providerName": provider,
                "modelID": "",
                "modelName": "",
                "variants": [],
                QML_LOCKED: true,
                QML_LOCK_REASON: LOCK_NO_KEY,
            }));
            continue;
        }
        for (id, name) in models {
            flat.push(serde_json::json!({
                "providerID": provider,
                "providerName": provider,
                "modelID": id,
                "modelName": name,
                "variants": [],
                QML_LOCKED: true,
                QML_LOCK_REASON: LOCK_NO_KEY,
            }));
        }
    }
}

/// Event kinds after which the server's `/api/model` catalog may have changed
/// (credential login/logout, provider/config reload, async catalog build).
fn is_model_catalog_event(kind: &str) -> bool {
    matches!(
        kind,
        v2keys::MODEL_UPDATED
            | v2keys::PROVIDER_UPDATED
            | v2keys::INTEGRATION_UPDATED
            | v2keys::CREDENTIAL_UPDATED
            | v2keys::CREDENTIAL_SWITCHED
            | v2keys::CONFIG_UPDATED
            | v2keys::MODELS_DEV_REFRESHED
    )
}

/// Load providers/models and flatten for QML. Returns `Some(true)` when the
/// server listed at least one model (the locked-catalog fallback does not
/// count), `Some(false)` when the list is still empty, `None` on HTTP error.
async fn refresh_models(client: &impl api::OpenCodeApi, models: &Arc<std::sync::Mutex<String>>) -> Option<bool> {
    let v = match client.providers().await {
        Ok(v) => v,
        Err(e) => {
            log::error!("providers: {e}");
            return None;
        }
    };
    let mut flat: Vec<serde_json::Value> = Vec::new();
    let mut server_models = 0usize;
    if let Some(providers) = v["providers"].as_array() {
        for p in providers {
            let pid = p["id"].as_str().unwrap_or("");
            let pname = p["name"].as_str().unwrap_or(pid);
            if let Some(models_map) = p["models"].as_object() {
                server_models += models_map.len();
                let mut entries: Vec<(&String, &serde_json::Value)> = models_map.iter().collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));
                for (mid, m) in entries {
                    let mname = m["name"].as_str().unwrap_or(mid);
                    let variants = m
                        .get(v2keys::VARIANTS)
                        .cloned()
                        .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
                    let inputs = m
                        .get(v2keys::INPUTS)
                        .cloned()
                        .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
                    let rejected = opencode_client::auth::is_rejected(pid);
                    flat.push(serde_json::json!({
                        "providerID": pid,
                        "providerName": pname,
                        "modelID": mid,
                        "modelName": mname,
                        "variants": variants,
                        v2keys::INPUTS: inputs,
                        QML_LOCKED: rejected,
                        QML_LOCK_REASON: if rejected { LOCK_REJECTED } else { "" },
                    }));
                }
            }
        }
    }
    append_locked_models(&mut flat);
    let total_models = flat.len();
    let json = serde_json::Value::Array(flat).to_string();
    if let Ok(mut g) = models.lock() {
        *g = json;
    }
    log::info!(
        "model catalog refreshed: {server_models} server model(s), {total_models} total"
    );
    Some(server_models > 0)
}

/// Scan system sound directories and build JSON `[{name,path}]` for QML selection
/// (SoundEffect plays only WAV).
fn refresh_sounds(sounds: &Arc<std::sync::Mutex<String>>) {
    let dirs = [
        "/usr/share/sounds/jolla-ambient/stereo",
        "/usr/share/sounds/jolla-ringtones/stereo",
        "/usr/share/sounds/freedesktop/stereo",
    ];
    let mut items: Vec<(String, String)> = Vec::new();
    for dir in dirs {
        let mut in_dir: Vec<(String, String)> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                if !e.path().is_file() {
                    continue;
                }
                let p = e.path();
                let ext = p
                    .extension()
                    .map(|x| x.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                if ext != "wav" {
                    continue;
                }
                let disp = p.display().to_string();
                let fname = p
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let pretty = fname
                    .trim_end_matches(".wav")
                    .replace('_', " ")
                    .replace('-', " ");
                let pretty = pretty
                    .chars()
                    .enumerate()
                    .map(|(i, c)| {
                        if i == 0 {
                            c.to_uppercase().collect::<String>()
                        } else {
                            c.to_string()
                        }
                    })
                    .collect::<String>();
                in_dir.push((pretty, format!("file://{disp}")));
            }
        }
        in_dir.sort_by(|a, b| a.0.cmp(&b.0));
        items.extend(in_dir);
    }
    let arr: Vec<serde_json::Value> = items
        .iter()
        .map(|(n, p)| serde_json::json!({ "name": n, "path": p }))
        .collect();
    log::info!("найдено системных звуков: {}", arr.len());
    if let Ok(mut g) = sounds.lock() {
        *g = serde_json::Value::Array(arr).to_string();
    }
}

/// A tool call the history stores as still running: its events go on after
/// the history is shown, and update its row only if the call is known.
struct RunningCall {
    id: String,
    name: String,
    state: ToolState,
    /// Empty when no subagent session is known.
    child_session: String,
}

/// A v2 history rendered for the chat.
struct HistoryV2 {
    lines: Vec<String>,
    /// The *most recent* assistant model seen in the history (`(providerID,
    /// modelID)`), which the caller stores so the sessions/picker list can
    /// show a model for a session the server never told us about (v2
    /// session GET/list carry no `model`).
    model: Option<(String, String)>,
    running_calls: Vec<RunningCall>,
    /// The keys of the answer and reasoning blocks it holds as ended.
    ended_blocks: std::collections::HashSet<String>,
}

/// Render a v2 `MessageInfo[]` history (`GET /api/session/{id}/message`) into
/// the same feed lines the v1 `load_history` path emits: user bubbles, `[[think]]`
/// reasoning bubbles, answer text, inline tool rows and compaction notices.
/// `revert_id` hides the reverted tail (id >= boundary) exactly as in v1.
///
/// `subagent_sessions`: the session each of its subagent calls was seen to
/// start live, for a call the history stores while it still runs (without one).
fn history_lines_v2(
    arr: &[serde_json::Value],
    revert_id: Option<&str>,
    subagent_sessions: &std::collections::HashMap<String, String>,
) -> HistoryV2 {
    use opencode_client::types::v2::message::{
        subagent_session, CompactionStatus, Content, IdleOutcome, MessageBody, MessageInfo,
        ToolState as V2ToolState,
    };
    let mut msgs: Vec<MessageInfo> = Vec::new();
    for raw in arr {
        match serde_json::from_value::<MessageInfo>(raw.clone()) {
            Ok(m) => msgs.push(m),
            Err(e) => log::warn!("history v2: message is unparseable ({e}) — skipped"),
        }
    }
    msgs.sort_by_key(|m| m.time.created);

    let mut lines: Vec<String> = Vec::new();
    let mut last_model: Option<(String, String)> = None;
    let mut running_calls: Vec<RunningCall> = Vec::new();
    let mut ended_blocks: std::collections::HashSet<String> = Default::default();
    for m in &msgs {
        // Hide the reverted tail (mirror SessionRevert.cleanup boundaries).
        if let Some(r) = revert_id {
            if !m.id.is_empty() && m.id.as_bytes() >= r.as_bytes() {
                continue;
            }
        }
        let created = m.time.created;
        match &m.body {
            MessageBody::User { text, files } => {
                let names: Vec<String> = files.iter().map(|f| f.display_name()).collect();
                let shown = user_text_with_attachments(text, &names);
                if !shown.trim().is_empty() {
                    lines.push(proto_user_line(created, &m.id, &shown));
                }
            }
            MessageBody::Assistant(a) => {
                if let Some(mdl) = &a.model {
                    last_model = Some((mdl.providerID.clone(), mdl.id.clone()));
                }
                // Reasoning first (mirrors the live stream), then answer, then tool rows.
                let reasoning_ts = created;
                let mut reasoning = String::new();
                let mut text = String::new();
                let mut tool_lines: Vec<String> = Vec::new();
                // The server numbers a message's text and reasoning blocks
                // apart, in start order, and stores a block empty until it
                // ends (`message-updater.ts`).
                let (mut text_ordinal, mut reasoning_ordinal) = (0, 0);
                for c in &a.content {
                    match c {
                        Content::Text { text: t } => {
                            if !t.is_empty() {
                                ended_blocks.insert(v2_text_key(&m.id, text_ordinal));
                            }
                            text_ordinal += 1;
                            text.push_str(t);
                        }
                        Content::Reasoning { text: t, time } => {
                            let _ = time;
                            if !t.is_empty() {
                                ended_blocks.insert(v2_reasoning_key(&m.id, reasoning_ordinal));
                            }
                            reasoning_ordinal += 1;
                            reasoning.push_str(t);
                        }
                        Content::Tool { id, name, state, .. } => {
                            if !id.is_empty() {
                                let child_session = subagent_session(name, state.metadata())
                                    .or_else(|| {
                                        if name == v2keys::SUBAGENT_TOOL {
                                            subagent_sessions.get(id.as_str()).map(String::as_str)
                                        } else {
                                            None
                                        }
                                    })
                                    .unwrap_or("");
                                tool_lines.push(proto_tool_line(
                                    created,
                                    id,
                                    name,
                                    state.ui_status(),
                                    &state.description(),
                                    child_session,
                                ));
                                let live = match state {
                                    V2ToolState::Streaming { .. } => {
                                        Some(ToolState::Pending { input: state.input() })
                                    }
                                    V2ToolState::Running { .. } => {
                                        Some(ToolState::Running { input: state.input() })
                                    }
                                    _ => None,
                                };
                                if let Some(live) = live {
                                    running_calls.push(RunningCall {
                                        id: id.clone(),
                                        name: name.clone(),
                                        state: live,
                                        child_session: child_session.to_string(),
                                    });
                                }
                            }
                        }
                        Content::Unknown => log::warn!(
                            "history v2: assistant content type is not implemented in the UI (skipped)"
                        ),
                    }
                }
                if !reasoning.trim().is_empty() {
                    let body = format!("{THINK_TAG}{}", reasoning.trim_end());
                    lines.push(proto_line(reasoning_ts, &body));
                }
                if !text.trim().is_empty() {
                    lines.push(proto_line(created, &text));
                }
                lines.extend(tool_lines);
            }
            MessageBody::Compaction { status, .. } => {
                // The summary text is the compacted history itself — render it
                // as a normal answer bubble (NOT just a generic "compacted"
                // marker), so the bubble that grew live during the compaction
                // does not vanish when this reload replaces the feed. `running`
                // has the growing text; `completed` the final summary.
                match status {
                    CompactionStatus::Running { summary, .. }
                    | CompactionStatus::Completed { summary, .. } => {
                        if !summary.trim().is_empty() {
                            lines.push(proto_line(created, summary.trim_end()));
                        }
                    }
                    // A failed compaction is not a "context compacted" marker: a
                    // benign "nothing to compact yet" carries only an error, so
                    // do not render a misleading success line. (The live feed
                    // already shows the informational notice when it happens.)
                    CompactionStatus::Failed { .. } => {}
                    CompactionStatus::Unknown => log::warn!(
                        "history v2: compaction status is not implemented in the UI (skipped)"
                    ),
                }
            }
            // A model switch renders as a slim divider, so the feed shows which
            // model answered what.
            MessageBody::ModelSwitched { model, .. } => {
                lines.push(proto_model_switch_line(
                    created,
                    &model.providerID,
                    &model.id,
                    model.variant.as_deref().unwrap_or(""),
                ));
            }
            // A failed idle record stores the error that ended the turn (e.g.
            // provider.no-route for a vanished model). Show it just like the
            // live `session.execution.failed` line, so reopening the session
            // does not hide why the prompt went unanswered.
            MessageBody::Idle { outcome, error } => {
                if *outcome == IdleOutcome::Failed {
                    if let Some(err) = error {
                        if err.kind != v2keys::ERR_ABORTED && !err.message.is_empty() {
                            let (code, key) = match err.kind.as_str() {
                                v2keys::ERR_PROVIDER_AUTH => {
                                    (ec::E_PROVIDER_KEY_REJECTED, i18n::K_PROVIDER_KEY_REJECTED)
                                }
                                v2keys::ERR_PROVIDER_NO_ROUTE => {
                                    (ec::E_MODEL_UNAVAILABLE, i18n::K_MODEL_UNAVAILABLE)
                                }
                                _ => (ec::E_SERVER_ERROR, i18n::K_SERVER_ERROR),
                            };
                            // History record: show the red bubble, but do not
                            // notify again when the session is reopened.
                            lines.push(quiet_err_line(
                                created,
                                code,
                                key,
                                &[err.message.clone()],
                            ));
                        }
                    }
                }
            }
            // Agent/location switches, synthetic/system/skill/shell messages
            // and unknown kinds do not render in the feed (mirrors the v1 path
            // skipping non-user/assistant roles).
            _ => {}
        }
    }
    HistoryV2 { lines, model: last_model, running_calls, ended_blocks }
}

/// Show an opened session's running blocks after its history, which holds
/// only ended blocks. Each becomes the live line its next delta grows and
/// its end replaces, as if the block had streamed since the open.
fn show_running_blocks(
    blocks: &[event::running_blocks::RunningBlock],
    ended_in_history: &std::collections::HashSet<String>,
    text_live: &mut std::collections::HashMap<String, String>,
    reasonings: &mut std::collections::HashMap<String, String>,
    live_reasoned_ids: &mut std::collections::HashSet<String>,
    pending: &Arc<std::sync::Mutex<Vec<String>>>,
) {
    use event::running_blocks::BlockKind;
    // A block that ended during the history's fetch is in it already.
    for b in blocks.iter().filter(|b| !ended_in_history.contains(&b.key)) {
        let tag = match b.kind {
            BlockKind::Answer => {
                text_live.insert(b.key.clone(), b.text.clone());
                ANSWER_LIVE_TAG
            }
            BlockKind::Reasoning => {
                reasonings.insert(b.key.clone(), b.text.clone());
                live_reasoned_ids.insert(b.key.clone());
                THINK_LIVE_TAG
            }
        };
        if b.text.trim().is_empty() {
            continue;
        }
        if let Ok(mut q) = pending.lock() {
            q.push(proto_live_line(now_ms(), tag, b.text.trim_end(), &b.key));
        }
    }
}

/// Load session history (info/parts pairs) and push strings to QML queue.
/// Returns the keys of the answer and reasoning blocks a v2 history holds
/// as ended.
///
/// `clear_feed` puts `[[clearfeed]]` in front of the history, under the same
/// lock: QML drains both in one poll, so the chat it replaces never shows
/// empty while the history is fetched. A failed fetch still clears it.
async fn load_history(
    client: &impl api::OpenCodeApi,
    session_id: &str,
    pending: &Arc<std::sync::Mutex<Vec<String>>>,
    dispatcher: &event::dispatcher::SharedState,
    clear_feed: bool,
) -> std::collections::HashSet<String> {
    // Revert boundary: messages with `id >= revert.messageID` are hidden. The
    // server does not flag them — it only records the boundary on the session
    // (SessionRevert.cleanup deletes the tail later, on the next prompt), so the
    // filter is ours. The presence of a boundary also drives the QML "Restore"
    // banner (control line `[[reverted]]1`).
    let revert_id = match client.get_session(session_id).await {
        Ok(s) => s[keys::REVERT][keys::MESSAGE_ID]
            .as_str()
            .map(str::to_string),
        Err(e) => {
            log::warn!("get_session (revert state): {e}");
            None
        }
    };
    if let Ok(mut q) = pending.lock() {
        q.push(format!(
            "{REVERTED_TAG}{}",
            if revert_id.is_some() { "1" } else { "0" }
        ));
    }
    match client.session_messages(session_id).await {
        Ok(v) => {
            let arr = v.as_array().cloned().unwrap_or_default();
            // v2 returns `MessageInfo[]` inline (no `{info, parts}` wrapper — the
            // v2 body carries its parts as `content[]`). Route it to the v2
            // renderer so history renders the same way as the v1 path does.
            let is_v2 = arr
                .first()
                .map(|e| e.get(keys::INFO).is_none() && e.get(keys::TYPE).is_some())
                .unwrap_or(false);
            if is_v2 {
                let known = dispatcher.lock().await.subagent_sessions.get(session_id).cloned().unwrap_or_default();
                let HistoryV2 { lines, model, running_calls, ended_blocks } =
                    history_lines_v2(&arr, revert_id.as_deref(), &known);
                log::info!("история сессии {session_id} (v2): {} строк", lines.len());
                let mut st = dispatcher.lock().await;
                // Remember the model the history reveals (the source of truth on
                // v2, where session GET/list carry none) so the picker checkmark
                // works for a session whose model we never saw selected live.
                if let Some(m) = model {
                    st.session_models.insert(session_id.to_string(), m);
                }
                for c in running_calls {
                    st.tools.upsert(c.id.clone(), c.name, c.state);
                    if !c.child_session.is_empty() {
                        st.tools.set_child_session(&c.id, &c.child_session);
                    }
                }
                drop(st);
                if let Ok(mut q) = pending.lock() {
                    if clear_feed {
                        q.push(CLEAR_FEED_TAG.to_string());
                    }
                    q.extend(lines);
                }
                return ended_blocks;
            }
            let mut items: Vec<&serde_json::Value> =
                v.as_array().map(|a| a.iter().collect()).unwrap_or_default();
            items.sort_by_key(|e| {
                e[keys::INFO][keys::TIME][keys::CREATED]
                    .as_u64()
                    .unwrap_or(0)
            });
            let mut lines: Vec<String> = Vec::new();
            for e in items {
                let id = e[keys::INFO][keys::ID].as_str().unwrap_or("");
                // Hide the reverted tail (mirror SessionRevert.cleanup boundaries).
                if let Some(r) = &revert_id {
                    if !id.is_empty() && id.as_bytes() >= r.as_bytes() {
                        continue;
                    }
                }
                let role = e[keys::INFO][keys::ROLE].as_str().unwrap_or("");
                let created = e[keys::INFO][keys::TIME][keys::CREATED]
                    .as_u64()
                    .unwrap_or(0);
                let mut text = String::new();
                // Collect model reasoning separately: they come as parts with
                // `type:"reasoning"` and are shown in the feed as [[think]]
                // BEFORE the answer (same as live stream) — otherwise reasoning from history
                // would be lost after app restart.
                let mut reasoning = String::new();
                let mut reasoning_ts = created;
                // Inline tool calls (TUI-style): one feed line per callID, in
                // part order, so history matches the live stream.
                let mut tool_lines: Vec<String> = Vec::new();
                // Set when the message carries a `type:"compaction"` part (the
                // opencode compaction marker): the message has no text, so the
                // empty-message guard below must still keep its notice line.
                let mut has_compaction = false;
                if let Some(parts) = e[keys::PARTS].as_array() {
                    for p in parts {
                        match p[keys::TYPE].as_str() {
                            Some(keys::PART_TEXT) => {
                                if let Some(t) = p[keys::TEXT].as_str() {
                                    text.push_str(t);
                                }
                            }
                            Some(keys::PART_REASONING) => {
                                if let Some(t) = p[keys::TEXT].as_str() {
                                    if reasoning.is_empty() {
                                        reasoning_ts = p[keys::TIME][keys::START]
                                            .as_u64()
                                            .unwrap_or(created);
                                    }
                                    reasoning.push_str(t);
                                }
                            }
                            Some(keys::PART_TOOL) => {
                                let call = p[keys::CALL_ID].as_str().unwrap_or("");
                                let tool = p[keys::TOOL].as_str().unwrap_or("");
                                match serde_json::from_value::<ToolState>(p[keys::STATE].clone()) {
                                    Ok(st) if !call.is_empty() => tool_lines.push(proto_tool_line(
                                        created,
                                        call,
                                        tool,
                                        st.ui_status(),
                                        &st.description(),
                                        "",
                                    )),
                                    Ok(_) => log::warn!(
                                        "history: tool part without callID is not implemented (skipped)"
                                    ),
                                    Err(e) => log::warn!(
                                        "history: tool part state is unparseable ({e}) — skipped"
                                    ),
                                }
                            }
                            Some(keys::PART_COMPACTION) => {
                                // Compaction marker: the model's summary of the
                                // compressed history arrives as the following
                                // `summary:true` assistant message; the user
                                // message carrying this part only marks where the
                                // compaction happened. Show it as a service
                                // notice (mirrors the TUI's compaction row)
                                // instead of silently dropping it.
                                lines.push(svc_line(created, i18n::K_COMPACTED, &[]));
                                has_compaction = true;
                            }
                            other => log::warn!(
                                "history: part type {other:?} is not implemented in the UI (skipped)"
                            ),
                        }
                    }
                }
                if text.trim().is_empty() && tool_lines.is_empty() && !has_compaction {
                    continue;
                }
                if role == keys::ROLE_USER {
                    // A compaction-only user message has no body — the notice
                    // line was already pushed above, so skip the empty bubble.
                    if !text.trim().is_empty() {
                        // The messageID rides in the line so QML can offer revert/fork.
                        lines.push(proto_user_line(created, id, &text));
                    }
                } else {
                    if !reasoning.trim().is_empty() {
                        let body = format!("{THINK_TAG}{}", reasoning.trim_end());
                        lines.push(proto_line(reasoning_ts, &body));
                    }
                    // Answer = the text parts, exactly as opencode's TUI shows
                    // them (reasoning was already separated above by PART TYPE).
                    if !text.trim().is_empty() {
                        lines.push(proto_line(created, &text));
                    }
                    lines.extend(tool_lines);
                }
            }
            log::info!("история сессии {session_id}: {} строк", lines.len());
            if let Ok(mut q) = pending.lock() {
                if clear_feed {
                    q.push(CLEAR_FEED_TAG.to_string());
                }
                q.extend(lines);
            }
        }
        Err(e) => {
            log::error!("session_messages: {e}");
            if let Ok(mut q) = pending.lock() {
                if clear_feed {
                    q.push(CLEAR_FEED_TAG.to_string());
                }
                q.push(err_line(
                    now_ms(),
                    ec::E_HISTORY_LOAD_FAILED,
                    i18n::K_SESSION_ERROR,
                    &[e],
                ));
            }
        }
    }
    Default::default()
}

/// Thread-safely set server connection status for QML (no Qt signals).
pub fn set_server_status(status: &Arc<std::sync::Mutex<String>>, s: &markers::ServerConnectionStatus) {
    if let Ok(mut g) = status.lock() {
        *g = s.to_status_string();
    }
}

/// Mirror the turn status of the session on screen (kept by the dispatcher's
/// per-session FSM) into the QML token. Called after the UI switches sessions:
/// the token is global, so it must follow the session the user now sees.
///
/// Only a turn token is replaced — `connecting`/`error` belong to the SSE
/// connection, not to a session, and must survive a switch.
async fn sync_status_from_fsm(
    dispatcher: &event::dispatcher::SharedState,
    status: &Arc<std::sync::Mutex<String>>,
    current_session: Option<&str>,
) {
    let token = {
        let st = dispatcher.lock().await;
        match current_session {
            Some(sid) => event::dispatcher::status_token_for(&st, sid),
            None => markers::STATUS_IDLE.to_string(),
        }
    };
    let Ok(mut g) = status.lock() else { return };
    let is_turn = g.is_empty()
        || g.as_str() == markers::STATUS_IDLE
        || g.as_str() == markers::STATUS_BUSY
        || g.starts_with(markers::STATUS_RETRY_PREFIX);
    if is_turn {
        *g = token;
    }
}

/// Publish current session ID for QML (`None` -> empty string).
fn set_current_session(shared: &Arc<std::sync::Mutex<String>>, session: &Option<String>) {
    if let Ok(mut g) = shared.lock() {
        *g = session.clone().unwrap_or_default();
    }
}

/// Request QML to switch carousel page (0..3) on next poll.
fn request_nav(nav: &Arc<std::sync::Mutex<i32>>, page: i32) {
    if let Ok(mut n) = nav.lock() {
        *n = page;
    }
}

/// File where the ID of the last opened session is stored (for auto-open on startup).
fn last_session_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = std::path::PathBuf::from(home).join(".local/share/harbour-opencode");
    let _ = std::fs::create_dir_all(&dir);
    Some(dir.join("last_session"))
}

/// Remember current session (`None` — clear record).
fn persist_last_session(session: Option<&str>) {
    let Some(path) = last_session_path() else {
        return;
    };
    match session {
        Some(id) => {
            if let Err(e) = std::fs::write(&path, id) {
                log::error!("persist last_session: {e}");
            }
        }
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// True for an API error that is an HTTP 404 (the adapters format errors as
/// `HTTP <status>`).
fn is_http_not_found(e: &str) -> bool {
    const NOT_FOUND: &str = "HTTP 404";
    e.starts_with(NOT_FOUND)
}

/// Rate-limit automatic session recovery to once per window, so a server that
/// keeps answering 404 cannot make the worker create sessions in a loop.
fn session_recovery_allowed(last: &mut u64) -> bool {
    const WINDOW_MS: u64 = 15_000;
    let now = now_ms();
    if now.saturating_sub(*last) < WINDOW_MS {
        return false;
    }
    *last = now;
    true
}

/// On startup, open the last session: check existence, load history.
/// If there is no last session — create a new one (chat must not be empty).
async fn resume_last_session(
    client: &impl api::OpenCodeApi,
    current_session: &mut Option<String>,
    current_session_shared: &Arc<std::sync::Mutex<String>>,
    pending: &Arc<std::sync::Mutex<Vec<String>>>,
    todos: &Arc<std::sync::Mutex<String>>,
    dispatcher: &event::dispatcher::SharedState,
    sessions: &Arc<std::sync::Mutex<String>>,
) -> std::collections::HashSet<String> {
    let last: Option<String> = last_session_path()
        .and_then(|path| std::fs::read_to_string(&path).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Check if the remembered session still exists in this directory; if not,
    // fall back to the newest session there (the list is limited to the app's
    // working directory and comes newest first), and only then create one.
    let listed = match client.list_sessions().await {
        Ok(v) => v.as_array().cloned().unwrap_or_default(),
        Err(e) => {
            log::error!("resume: list_sessions: {e}");
            Vec::new()
        }
    };
    let ids: Vec<String> = listed
        .iter()
        .filter_map(|s| s[keys::ID].as_str().map(str::to_string))
        .collect();
    let resume_id = match last {
        Some(id) if ids.iter().any(|i| *i == id) => Some(id),
        Some(id) => {
            let newest = ids.first().cloned();
            log::info!("resume: last session {id} is gone; using {newest:?} instead");
            newest
        }
        None => ids.first().cloned(),
    };

    // No last session (first run or after deleting all) — create a new one.
    let sid = match resume_id {
        Some(id) => id,
        None => match client.create_session(None).await {
            Ok(sess) => match sess["id"].as_str() {
                Some(id) => {
                    log::info!("создаю новую сессию: {id}");
                    id.to_string()
                }
                None => {
                    log::error!("new: в ответе нет session.id");
                    return Default::default();
                }
            },
            Err(e) => {
                log::error!("create_session: {e}");
                return Default::default();
            }
        },
    };

    log::info!("активная сессия: {sid}");
    *current_session = Some(sid.clone());
    persist_last_session(Some(&sid));
    set_current_session(current_session_shared, &*current_session);
    let ended_blocks = load_history(client, &sid, pending, dispatcher, false).await;
    ensure_session_model(client, &sid, dispatcher).await;
    // History may have revealed the session's model (v2): republish the list so
    // the sessions/picker show it right away.
    refresh_sessions(client, sessions, dispatcher).await;
    refresh_todo(client, &sid, todos).await;
    ended_blocks
}

/// Make sure `session_id` has a model bound, so the picker has something to
/// check. On v2 a session may have no `model` (the server only includes one once
/// a model is bound); when the history revealed none either, bind the server's
/// default model (`GET /api/model/default`). No-op when a model is already
/// known.
async fn ensure_session_model(
    client: &impl api::OpenCodeApi,
    session_id: &str,
    dispatcher: &event::dispatcher::SharedState,
) {
    if dispatcher
        .lock()
        .await
        .session_models
        .contains_key(session_id)
    {
        return;
    }
    // The server may already hold a model for the session (chosen elsewhere,
    // or before its first message): keep it instead of overwriting it with the
    // default. Only a session with no model at all gets the default.
    if let Ok(sess) = client.get_session(session_id).await {
        let provider = sess
            .get(keys::MODEL)
            .and_then(|m| m.get(keys::PROVIDER_ID))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let model = sess
            .get(keys::MODEL)
            .and_then(|m| m.get(keys::ID))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !provider.is_empty() && !model.is_empty() {
            dispatcher
                .lock()
                .await
                .session_models
                .insert(session_id.to_string(), (provider.to_string(), model.to_string()));
            return;
        }
    }
    let default = match client.default_model().await {
        Ok(m) => m,
        Err(e) => {
            log::warn!("default_model: {e}");
            None
        }
    };
    let Some((provider, model)) = default else {
        return;
    };
    match client.set_model(session_id, &provider, &model, None).await {
        Ok(()) => {
            log::info!("bound default model {provider}/{model} to {session_id}");
            dispatcher
                .lock()
                .await
                .session_models
                .insert(session_id.to_string(), (provider, model));
        }
        Err(e) => log::warn!("bind default model: {e}"),
    }
}

/// Reset tools snapshot (when switching sessions so old tools don't mix into new history).
async fn clear_tools(
    dispatcher: &event::dispatcher::SharedState,
    tools: &Arc<std::sync::Mutex<String>>,
) {
    {
        let mut st = dispatcher.lock().await;
        st.tools.clear();
    }
    if let Ok(mut g) = tools.lock() {
        *g = "[]".to_string();
    }
}

/// Snapshot of active tools for chat feed.
async fn refresh_tools_json(
    dispatcher: &event::dispatcher::SharedState,
    tools: &Arc<std::sync::Mutex<String>>,
) {
    let st = dispatcher.lock().await;
    let arr: Vec<serde_json::Value> = st
        .tools
        .order
        .iter()
        .filter_map(|call_id| {
            let e = st.tools.states.get(call_id)?;
            Some(serde_json::json!({
                "id": call_id,
                "name": e.name,
                "status": e.state.ui_status(),
                "text": e.state.description(),
            }))
        })
        .collect();
    drop(st);
    let tj = serde_json::Value::Array(arr).to_string();
    if let Ok(mut g) = tools.lock() {
        *g = tj;
    }
}

/// Store the last failed permission answer for the UI (empty — no error).
fn set_permission_error(buf: &Arc<std::sync::Mutex<String>>, msg: &str) {
    if let Ok(mut g) = buf.lock() {
        *g = msg.to_string();
    }
}

/// Snapshot of permission requests for the dialog.
///
/// Each request keeps the server's own shape (`{id, sessionID, action,
/// resources, message, save, source}`) plus the answer options — the dialog
/// shows what is asked (`message`/`resources`) and who asked (`source`).
async fn refresh_permissions_json(
    dispatcher: &event::dispatcher::SharedState,
    permissions: &Arc<std::sync::Mutex<String>>,
) {
    let st = dispatcher.lock().await;
    let pending = &st.permissions.pending;
    let options: Vec<serde_json::Value> = [
        ("Разрешить один раз", PermissionReplyKind::Once),
        ("Всегда разрешать", PermissionReplyKind::Always),
        ("Запретить", PermissionReplyKind::Reject),
    ]
    .iter()
    .map(|(label, kind)| serde_json::json!({ "label": label, "value": kind }))
    .collect();
    let arr: Vec<serde_json::Value> = pending
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "sessionID": p.session_id,
                "action": p.action,
                "resources": p.resources,
                "message": p.message.as_deref().unwrap_or_default(),
                "save": p.save.clone().unwrap_or_default(),
                "source": p.source.as_ref().map(|s| serde_json::json!({
                    "type": s.kind,
                    "messageID": s.message_id,
                    "id": s.id,
                })),
                "options": options,
            })
        })
        .collect();
    drop(st);
    let pj = serde_json::Value::Array(arr).to_string();
    if let Ok(mut g) = permissions.lock() {
        *g = pj;
    }
}

/// Reconcile the permission queue with the server.
///
/// The SSE `permission.asked` event is the fast path; this poll is the safety
/// net (a request created while the client was offline, a lost SSE frame, or a
/// request the server already settled — the ghost card). The server's list is
/// authoritative: the queue is replaced with it, the current session's request
/// first.
async fn refresh_permissions(
    client: &impl api::OpenCodeApi,
    dispatcher: &event::dispatcher::SharedState,
    permissions: &Arc<std::sync::Mutex<String>>,
    current_session: Option<&str>,
) {
    let mut list = match client.list_permissions().await {
        Ok(Some(l)) => l,
        Ok(None) => return,
        Err(e) => {
            log::warn!("list_permissions: {e}");
            // A server without the location route: ask the current session.
            let sid = match current_session {
                Some(s) => s,
                None => return,
            };
            match client.list_session_permissions(sid).await {
                Ok(Some(l)) => l,
                _ => return,
            }
        }
    };
    // The request of the session the user is looking at comes first.
    if let Some(sid) = current_session {
        if let Some(idx) = list.iter().position(|p| p.session_id == sid) {
            let p = list.remove(idx);
            list.insert(0, p);
        }
    }
    {
        let mut st = dispatcher.lock().await;
        st.permissions.replace(list);
    }
    refresh_permissions_json(dispatcher, permissions).await;
}

/// Snapshot of the saved ("always allow") permission rules.
async fn refresh_saved_permissions_json(
    client: &impl api::OpenCodeApi,
    saved: &Arc<std::sync::Mutex<String>>,
) {
    let list = match client.list_saved_permissions().await {
        Ok(Some(l)) => l,
        Ok(None) => return,
        Err(e) => {
            log::warn!("list_saved_permissions: {e}");
            return;
        }
    };
    // "Ask every time" must not let previous "Always allow" rules bypass the
    // prompt: revoke every stored rule and publish an empty list.
    if !list.is_empty() && !Settings::load().permission_remember {
        for p in &list {
            match client.remove_saved_permission(&p.id).await {
                Ok(true) => log::info!(
                    "saved permission {} revoked (ask-every-time mode)",
                    p.id
                ),
                Ok(false) => log::warn!(
                    "saved permission {}: server did not accept removal",
                    p.id
                ),
                Err(e) => log::warn!("remove_saved_permission {}: {e}", p.id),
            }
        }
        if let Ok(mut g) = saved.lock() {
            *g = "[]".to_string();
        }
        return;
    }
    let arr: Vec<serde_json::Value> = list
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "action": p.action,
                "resource": p.resource,
                "projectID": p.project_id,
            })
        })
        .collect();
    let sj = serde_json::Value::Array(arr).to_string();
    if let Ok(mut g) = saved.lock() {
        *g = sj;
    }
}

/// Snapshot of the pending forms (opencode v2) for the form dialog.
///
/// The forms go to QML in the server's own shape (`Form.Info`), so the QML
/// side reads the field list as it arrived (no re-mapping, no lost fields).
async fn refresh_forms_json(
    dispatcher: &event::dispatcher::SharedState,
    forms: &Arc<std::sync::Mutex<String>>,
) {
    let st = dispatcher.lock().await;
    let arr: Vec<serde_json::Value> = st
        .forms
        .pending
        .iter()
        .filter_map(|f| serde_json::to_value(f).ok())
        .collect();
    drop(st);
    let fj = serde_json::Value::Array(arr).to_string();
    if let Ok(mut g) = forms.lock() {
        *g = fj;
    }
}

/// Whether the server is running `session_id` (busy or retrying), as the
/// dispatcher's per-session state knows it.
async fn session_running(dispatcher: &event::dispatcher::SharedState, session_id: &str) -> bool {
    dispatcher.lock().await.sessions.get(session_id).is_some_and(|s| s.is_busy())
}

/// Hand the shown session's pending input to QML.
async fn publish_inbox(dispatcher: &event::dispatcher::SharedState, inbox: &Arc<std::sync::Mutex<String>>) {
    let json = dispatcher.lock().await.inbox.qml_json().to_string();
    if let Ok(mut g) = inbox.lock() {
        *g = json;
    }
}

/// Point the pending inbox at the shown session (empty until a resync).
/// `true` if it changed.
async fn follow_inbox_session(dispatcher: &event::dispatcher::SharedState, current_session: Option<&str>) -> bool {
    let mut st = dispatcher.lock().await;
    if st.inbox.session() == current_session {
        return false;
    }
    match current_session {
        Some(sid) => st.inbox.open(sid),
        None => st.inbox.close(),
    }
    true
}

/// Replace the shown session's pending inbox with the server's list, after
/// a reconnect or a session switch (see `PendingInbox::resync`), and hand it
/// to QML.
async fn resync_inbox(
    client: &impl api::OpenCodeApi,
    dispatcher: &event::dispatcher::SharedState,
    inbox: &Arc<std::sync::Mutex<String>>,
    current_session: Option<&str>,
) {
    read_inbox(client, dispatcher, inbox, current_session, InboxRead::Resync).await;
}

/// Merge the server's inbox list while the stream is live; see
/// `PendingInbox::refresh`.
async fn refresh_inbox(
    client: &impl api::OpenCodeApi,
    dispatcher: &event::dispatcher::SharedState,
    inbox: &Arc<std::sync::Mutex<String>>,
    current_session: Option<&str>,
) {
    read_inbox(client, dispatcher, inbox, current_session, InboxRead::Refresh).await;
}

/// How a `GET …/inbox` list is merged; see the `PendingInbox` method each
/// one calls.
#[derive(Clone, Copy)]
enum InboxRead {
    Resync,
    Refresh,
    AfterRevert,
}

async fn read_inbox(
    client: &impl api::OpenCodeApi,
    dispatcher: &event::dispatcher::SharedState,
    inbox: &Arc<std::sync::Mutex<String>>,
    current_session: Option<&str>,
    how: InboxRead,
) {
    follow_inbox_session(dispatcher, current_session).await;
    if let Some(sid) = current_session {
        match client.inbox(sid).await {
            Ok(items) => {
                let running = session_running(dispatcher, sid).await;
                let mut st = dispatcher.lock().await;
                match how {
                    InboxRead::Resync => st.inbox.resync(sid, &items, running),
                    InboxRead::Refresh => st.inbox.refresh(sid, &items, running),
                    InboxRead::AfterRevert => st.inbox.reverted(sid, &items, running),
                }
            }
            Err(e) => log::warn!("inbox of {sid}: {e}"),
        }
    }
    publish_inbox(dispatcher, inbox).await;
}

/// Reconcile the form queue with the server.
///
/// The SSE `form.created` event is the fast path; this poll is the safety
/// net (a form created while the client was offline, or a form settled
/// elsewhere). The server's list is authoritative: the queue is replaced with
/// it, the current session's form first.
async fn refresh_forms(
    client: &impl api::OpenCodeApi,
    dispatcher: &event::dispatcher::SharedState,
    forms: &Arc<std::sync::Mutex<String>>,
    current_session: Option<&str>,
) {
    let mut list = match client.list_forms().await {
        Ok(Some(l)) => l,
        Ok(None) => return,
        Err(e) => {
            log::warn!("list_forms: {e}");
            // A server without the global route: ask the current session.
            let sid = match current_session {
                Some(s) => s,
                None => return,
            };
            match client.list_session_forms(sid).await {
                Ok(Some(l)) => l,
                _ => return,
            }
        }
    };
    // The form of the session the user is looking at comes first.
    if let Some(sid) = current_session {
        if let Some(idx) = list.iter().position(|f| f.session_id == sid) {
            let f = list.remove(idx);
            list.insert(0, f);
        }
    }
    {
        let mut st = dispatcher.lock().await;
        st.forms.replace(list);
    }
    refresh_forms_json(dispatcher, forms).await;
}
