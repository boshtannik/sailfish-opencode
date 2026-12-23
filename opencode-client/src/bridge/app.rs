use qmetaobject::*;
use std::sync::{Arc, Mutex};

use crate::cmd::Cmd;
use crate::i18n::{err_line, now_ms};
use crate::settings::Settings;
use crate::state::message_id::new_message_id;
use crate::types::v2::permission::PermissionReplyKind;
use crate::types::v2::Delivery;

/// Diagnostic marker written by the QML main thread: which poll() phase is
/// running right now. `t` is `now_ms()` at the moment of the last write.
#[derive(Default, Clone)]
pub struct GuiMark {
    pub s: String,
    pub t: u64,
}

/// One prompt from QML to the worker: the text and the absolute paths of the
/// files attached to it (sent to the server as `file://` uris), under the
/// user-message id the client chose for it, and when it should reach the
/// agent (`None`: the server default).
#[derive(Debug, Clone, PartialEq)]
pub struct OutgoingPrompt {
    pub id: String,
    pub text: String,
    pub files: Vec<String>,
    pub delivery: Option<Delivery>,
}

impl OutgoingPrompt {
    /// Build a prompt from QML input: the text (trimmed) and a JSON array of
    /// file paths. Unreadable JSON or non-string entries are dropped with a
    /// warning. `None` when there is neither text nor a file to send.
    pub fn from_qml(text: &str, files_json: &str) -> Option<Self> {
        let text = text.trim().to_string();
        let files: Vec<String> = if files_json.trim().is_empty() {
            Vec::new()
        } else {
            match serde_json::from_str::<serde_json::Value>(files_json) {
                Ok(serde_json::Value::Array(items)) => items
                    .into_iter()
                    .filter_map(|v| match v {
                        serde_json::Value::String(p) if !p.trim().is_empty() => Some(p),
                        other => {
                            log::warn!("send_prompt_files: ignoring attachment entry {other} (not a path)");
                            None
                        }
                    })
                    .collect(),
                Ok(other) => {
                    log::warn!("send_prompt_files: attachments are not a JSON array ({other}); sending without them");
                    Vec::new()
                }
                Err(e) => {
                    log::warn!("send_prompt_files: bad attachments JSON ({e}); sending without them");
                    Vec::new()
                }
            }
        };
        if text.is_empty() && files.is_empty() {
            None
        } else {
            Some(Self { id: new_message_id(), text, files, delivery: None })
        }
    }

    /// Set the delivery QML chose by name (`steer` / `queue`; serde is the
    /// single source of the names). Empty means the server default; an
    /// unknown name is logged and falls back to it.
    pub fn with_delivery(mut self, name: &str) -> Self {
        self.delivery = if name.is_empty() {
            None
        } else {
            match serde_json::from_value::<Delivery>(serde_json::Value::String(name.to_string())) {
                Ok(d) => Some(d),
                Err(_) => {
                    log::warn!("send_prompt: unknown delivery {name:?}; leaving it to the server");
                    None
                }
            }
        };
        self
    }

    /// The same prompt under a fresh id, for sending it again as a new message
    /// (e.g. into a new session).
    pub fn resend(&self) -> Self {
        Self { id: new_message_id(), ..self.clone() }
    }
}

/// Whether the app window is on screen, as reported by QML. The worker reads
/// it to space out its safety-net server polls while the app is in the
/// background (battery). Starts `true`: the app opens in the foreground.
pub static APP_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Bridge Rust-core ←→ QML.
///
/// Threads: the QML engine lives in the main thread and calls the `drain_messages`
/// / `send_prompt` methods. The tokio worker (SSE) concurrently writes to `pending_messages`
/// via `Arc<Mutex<Vec>>`. Qt signals are not emitted from other threads.
#[derive(Default, QObject)]
pub struct AppBridge {
    base: qt_base_class!(trait QObject),
    /// Current status: "idle" | "busy" | "connecting" | "error".
    session_status: qt_property!(String; NOTIFY session_status_changed),
    session_status_changed: qt_signal!(),
    last_text: qt_property!(String; NOTIFY last_text_changed),
    last_text_changed: qt_signal!(),
    message_received: qt_signal!(message: String),

    /// Queue of ready strings for QML (worker → QML).
    #[allow(dead_code)]
    pending_messages: Arc<Mutex<Vec<String>>>,
    /// Queue of outgoing prompts (QML → worker).
    #[allow(dead_code)]
    outgoing_prompts: Arc<Mutex<Vec<OutgoingPrompt>>>,
    /// Status written by the worker (non-Qt thread) and read by QML via polling.
    /// We don't emit Qt signals from foreign threads — hence a separate Arc.
    #[allow(dead_code)]
    status_shared: Arc<Mutex<String>>,
    /// Session list (JSON `[{id,title,updated}]`), written by the worker, read by QML.
    #[allow(dead_code)]
    sessions_shared: Arc<Mutex<String>>,
    /// Commands from QML to the worker: `"new"` | `"open:<sessionID>"`.
    #[allow(dead_code)]
    commands_shared: Arc<Mutex<Vec<String>>>,
    /// id of the current session (written by the worker, read by QML). Empty string — no session.
    #[allow(dead_code)]
    current_session_shared: Arc<Mutex<String>>,
    /// True while a compaction of the shown session runs (written by the worker,
    /// polled by QML to show the activity banner). `POST /summarize` blocks the
    /// worker for the whole compaction (~20 s), so the only reliable progress
    /// signal is this flag — set the instant the user asks, cleared on
    /// `session.compacted`/idle.
    #[allow(dead_code)]
    compacting_shared: Arc<Mutex<bool>>,
    /// QML request to change the carousel page (`take_nav` takes and clears it; <0 — none).
    #[allow(dead_code)]
    nav_shared: Arc<Mutex<i32>>,
    /// TODO tasks of the current session (JSON), written by the worker, read by QML.
    #[allow(dead_code)]
    todo_shared: Arc<Mutex<String>>,
    /// Flat model list (JSON), written by the worker, read by QML.
    #[allow(dead_code)]
    models_shared: Arc<Mutex<String>>,
    /// List of available system sounds (JSON `[{name,path}]`), written by the worker, read by QML.
    #[allow(dead_code)]
    sounds_shared: Arc<Mutex<String>>,
    /// JSON status of the voice module (model catalog + progress), written by the worker.
    #[allow(dead_code)]
    voice_status_shared: Arc<Mutex<String>>,
    /// Snapshot of active tools for the chat feed (JSON), written by the worker.
    #[allow(dead_code)]
    tools_shared: Arc<Mutex<String>>,
    /// Queue of permission requests for the dialog (JSON), written by the worker.
    #[allow(dead_code)]
    permissions_shared: Arc<Mutex<String>>,
    /// The last failed permission answer (text) — the card stays on screen and
    /// the UI shows the reason, written by the worker.
    #[allow(dead_code)]
    permission_error_shared: Arc<Mutex<String>>,
    /// Saved ("always allow") permission rules (JSON), written by the worker.
    #[allow(dead_code)]
    saved_permissions_shared: Arc<Mutex<String>>,
    /// Pending forms from the model (JSON), written by the worker.
    #[allow(dead_code)]
    forms_shared: Arc<Mutex<String>>,
    /// Pending input of the shown session (JSON), written by the worker.
    #[allow(dead_code)]
    inbox_shared: Arc<Mutex<String>>,
    /// JSON settings status (directory handling, etc.), written by the worker/backend.
    #[allow(dead_code)]
    settings_shared: Arc<Mutex<String>>,
    /// QML poll() progress marker (diagnostics), written by the main thread.
    #[allow(dead_code)]
    gui_mark_shared: Arc<Mutex<GuiMark>>,
    /// OpenCode Console device-login state/child (shared with the worker).
    #[allow(dead_code)]
    console_login: crate::auth::ConsoleLogin,

    /// QML: take and clear accumulated messages (polling).
    /// We separate elements with the Record Separator control character (`\x1e`), not
    /// `\n`: AI response texts may contain newlines that with
    /// `join("/`split`("\n")` would tear the message into pieces in the feed.
    drain_messages: qt_method!(fn drain_messages(&self) -> QString {
        const RS: char = '\u{1e}';
        let out = self
            .pending_messages
            .lock()
            .map(|mut q| std::mem::take(&mut *q).join(&RS.to_string()))
            .unwrap_or_default();
        QString::from(out)
    }),
    /// QML: accept a prompt from the user. `delivery` is `steer`, `queue`
    /// or empty (server default).
    send_prompt: qt_method!(fn send_prompt(&self, text: QString, delivery: QString) {
        let t = text.to_string();
        log::info!("QML send_prompt -> {t:?} ({delivery})");
        if let Some(p) = OutgoingPrompt::from_qml(&t, "").map(|p| p.with_delivery(&delivery.to_string())) {
            if let Ok(mut q) = self.outgoing_prompts.lock() {
                q.push(p);
            }
        }
    }),
    /// QML: a prompt with attachments; `files_json` is a JSON array of
    /// absolute file paths. The text may be empty when files are attached.
    send_prompt_files: qt_method!(fn send_prompt_files(&self, text: QString, files_json: QString, delivery: QString) {
        let t = text.to_string();
        let f = files_json.to_string();
        log::info!("QML send_prompt_files -> {t:?} files {f} ({delivery})");
        if let Some(p) = OutgoingPrompt::from_qml(&t, &f).map(|p| p.with_delivery(&delivery.to_string())) {
            if let Ok(mut q) = self.outgoing_prompts.lock() {
                q.push(p);
            }
        }
    }),
    /// QML: record where poll() is right now (diagnostics for GUI stalls).
    gui_mark: qt_method!(fn gui_mark(&self, m: QString) {
        if let Ok(mut g) = self.gui_mark_shared.lock() {
            g.s = m.to_string();
            g.t = now_ms();
        }
    }),
    /// QML: current status (read-only, updated by the worker).
    status_text: qt_method!(fn status_text(&self) -> QString {
        let v = self.status_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: session list as JSON (read-only, updated by the worker).
    sessions_json: qt_method!(fn sessions_json(&self) -> QString {
        let v = self.sessions_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: create a new session. `title` is optional — an empty string lets
    /// the server generate the session title automatically.
    new_session: qt_method!(fn new_session(&self, title: QString) {
        let title = title.to_string();
        log::info!("QML new_session title={title:?}");
        let title = if title.trim().is_empty() { None } else { Some(title) };
        self.push_command(Cmd::New { title }.to_value());
    }),
    /// QML: open a session by id (loads the history).
    open_session: qt_method!(fn open_session(&self, id: QString) {
        let id = id.to_string();
        log::info!("QML open_session -> {id:?}");
        if !id.is_empty() {
            self.push_command(Cmd::Open { id, child: false }.to_value());
        }
    }),
    /// QML: show a subagent's session, opened from its parent's tool row.
    /// It is not remembered as the session to resume.
    open_child_session: qt_method!(fn open_child_session(&self, id: QString) {
        let id = id.to_string();
        log::info!("QML open_child_session -> {id:?}");
        if !id.is_empty() {
            self.push_command(Cmd::Open { id, child: true }.to_value());
        }
    }),
    /// QML: rename a session.
    rename_session: qt_method!(fn rename_session(&self, id: QString, title: QString) {
        let id = id.to_string();
        let title = title.to_string();
        log::info!("QML rename_session {id:?} -> {title:?}");
        if !id.is_empty() {
            self.push_command(Cmd::Rename { id, title }.to_value());
        }
    }),
    /// QML: delete a session.
    delete_session: qt_method!(fn delete_session(&self, id: QString) {
        let id = id.to_string();
        log::info!("QML delete_session {id:?}");
        if !id.is_empty() {
            self.push_command(Cmd::Delete { id }.to_value());
        }
    }),
    /// QML: delete all sessions.
    delete_all_sessions: qt_method!(fn delete_all_sessions(&self) {
        log::info!("QML delete_all_sessions");
        self.push_command(Cmd::DeleteAll.to_value());
    }),
    /// QML: fork a session (create a branch).
    fork_session: qt_method!(fn fork_session(&self, id: QString) {
        let id = id.to_string();
        log::info!("QML fork_session {id:?}");
        if !id.is_empty() {
            self.push_command(Cmd::Fork { id, message: None }.to_value());
        }
    }),
    /// QML: fork a session at a message (branch from that point).
    fork_from: qt_method!(fn fork_from(&self, id: QString, message: QString) {
        let id = id.to_string();
        let message = message.to_string();
        log::info!("QML fork_from {id:?} @ {message:?}");
        if !id.is_empty() && !message.is_empty() {
            self.push_command(Cmd::Fork { id, message: Some(message) }.to_value());
        }
    }),
    /// QML: revert the session tail starting at a message.
    revert_to: qt_method!(fn revert_to(&self, id: QString, message: QString) {
        let id = id.to_string();
        let message = message.to_string();
        log::info!("QML revert_to {id:?} @ {message:?}");
        if !id.is_empty() && !message.is_empty() {
            self.push_command(Cmd::Revert { id, message }.to_value());
        }
    }),
    /// QML: restore a previously reverted tail.
    unrevert_session: qt_method!(fn unrevert_session(&self, id: QString) {
        let id = id.to_string();
        log::info!("QML unrevert_session {id:?}");
        if !id.is_empty() {
            self.push_command(Cmd::Unrevert { id }.to_value());
        }
    }),
    /// QML: summarize (compact) the session history.
    summarize_session: qt_method!(fn summarize_session(&self, id: QString) {
        let id = id.to_string();
        log::info!("QML summarize_session {id:?}");
        if !id.is_empty() {
            self.push_command(Cmd::Summarize { id }.to_value());
        }
    }),
    /// QML: switch a pending prompt of `session` to `delivery` (steer/queue).
    set_pending_delivery: qt_method!(fn set_pending_delivery(&self, session: QString, id: QString, delivery: QString) {
        let (session, id, name) = (session.to_string(), id.to_string(), delivery.to_string());
        log::info!("QML set_pending_delivery {session:?} {id:?} {name:?}");
        match serde_json::from_value::<Delivery>(serde_json::Value::String(name.clone())) {
            Ok(delivery) if !session.is_empty() && !id.is_empty() => {
                self.push_command(Cmd::SetDelivery { session, id, delivery }.to_value());
            }
            Ok(_) => log::warn!("set_pending_delivery: no session or id; ignored"),
            Err(_) => log::warn!("set_pending_delivery: unknown delivery {name:?}"),
        }
    }),
    /// QML: send a failed prompt again.
    retry_pending: qt_method!(fn retry_pending(&self, id: QString) {
        let id = id.to_string();
        if !id.is_empty() {
            self.push_command(Cmd::RetryPrompt { id }.to_value());
        }
    }),
    /// QML: take a failed prompt back into the composer.
    edit_pending: qt_method!(fn edit_pending(&self, id: QString) {
        let id = id.to_string();
        if !id.is_empty() {
            self.push_command(Cmd::EditPrompt { id }.to_value());
        }
    }),
    /// QML: cancel a pending prompt of `session`.
    cancel_pending: qt_method!(fn cancel_pending(&self, session: QString, id: QString) {
        let (session, id) = (session.to_string(), id.to_string());
        log::info!("QML cancel_pending {session:?} {id:?}");
        if !session.is_empty() && !id.is_empty() {
            self.push_command(Cmd::CancelInbox { session, id }.to_value());
        }
    }),
    /// QML: abort execution in the session.
    abort_session: qt_method!(fn abort_session(&self, id: QString) {
        let id = id.to_string();
        log::info!("QML abort_session {id:?}");
        if !id.is_empty() {
            self.push_command(Cmd::Abort { id, resume: false }.to_value());
        }
    }),
    /// QML: carry on with the steers a stop left waiting (an interrupt with
    /// resume; nothing is running, so only the wake remains).
    resume_session: qt_method!(fn resume_session(&self, id: QString) {
        let id = id.to_string();
        log::info!("QML resume_session {id:?}");
        if !id.is_empty() {
            self.push_command(Cmd::Abort { id, resume: true }.to_value());
        }
    }),
    /// QML: id of the current session (read-only, updated by the worker).
    current_session_id: qt_method!(fn current_session_id(&self) -> QString {
        let v = self.current_session_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: true while the shown session is being compacted (polled by the
    /// activity banner in ChatPage).
    compaction_active: qt_method!(fn compaction_active(&self) -> bool {
        self.compacting_shared.lock().map(|g| *g).unwrap_or(false)
    }),
    /// QML: TODO tasks of the current session as JSON (read-only).
    todo_json: qt_method!(fn todo_json(&self) -> QString {
        let v = self.todo_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: flat model list as JSON (read-only).
    models_json: qt_method!(fn models_json(&self) -> QString {
        let v = self.models_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: list of available system sounds as JSON (read-only).
    sounds_json: qt_method!(fn sounds_json(&self) -> QString {
        let v = self.sounds_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: voice module status as JSON (read-only).
    voice_status_json: qt_method!(fn voice_status_json(&self) -> QString {
        let v = self.voice_status_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: switch the session model.
    set_model: qt_method!(fn set_model(&self, id: QString, provider: QString, model: QString) {
        let id = id.to_string();
        let provider = provider.to_string();
        let model = model.to_string();
        log::info!("QML set_model {id:?} -> {provider}/{model}");
        if !id.is_empty() && !provider.is_empty() && !model.is_empty() {
            self.push_command(Cmd::SetModel { id, provider, model, variant: None }.to_value());
        }
    }),
    /// QML: whether the app window is on screen (Qt.application.state). The
    /// worker re-polls the server less often while it is not.
    set_app_active: qt_method!(fn set_app_active(&self, active: bool) {
        log::info!("QML set_app_active {active}");
        APP_ACTIVE.store(active, std::sync::atomic::Ordering::Relaxed);
    }),
    /// QML: switch the session model together with its reasoning variant
    /// (`Model.Info.variants[].id`; empty = the server default).
    set_model_variant: qt_method!(fn set_model_variant(&self, id: QString, provider: QString, model: QString, variant: QString) {
        let id = id.to_string();
        let provider = provider.to_string();
        let model = model.to_string();
        let variant = variant.to_string();
        log::info!("QML set_model_variant {id:?} -> {provider}/{model} variant={variant:?}");
        if !id.is_empty() && !provider.is_empty() && !model.is_empty() {
            let variant = if variant.is_empty() { None } else { Some(variant) };
            self.push_command(Cmd::SetModel { id, provider, model, variant }.to_value());
        }
    }),
    /// QML: switch the session mode/agent (Build | Plan).
    set_mode: qt_method!(fn set_mode(&self, id: QString, mode: QString) {
        let id = id.to_string();
        let mode = mode.to_string();
        log::info!("QML set_mode {id:?} -> {mode:?}");
        if !id.is_empty() {
            self.push_command(Cmd::SetMode { id, mode }.to_value());
        }
    }),
    /// QML: take the requested carousel page (or -1).
    take_nav: qt_method!(fn take_nav(&self) -> i32 {
        self.nav_shared
            .lock()
            .map(|mut n| {
                let v = *n;
                *n = -1;
                v
            })
            .unwrap_or(-1)
    }),
    /// QML: voice command (cmd + payload: model id / lang). Async — worker.
    /// The string from QML is validated via `Cmd` — unknown values are discarded.
    voice_command: qt_method!(fn voice_command(&self, cmd: QString, val: QString) {
        let name = cmd.to_string();
        let val = val.to_string();
        match Cmd::from_name_id(&name, &val) {
            Some(action) if action.is_voice() => {
                log::info!("QML voice {action:?} {val:?}");
                self.push_command(action.to_value());
            }
            Some(action) => log::warn!("QML voice: не голосовая команда {action:?}"),
            None => log::warn!("QML voice: неизвестная команда {name:?}"),
        }
    }),
    /// QML: active tools of the current turn as JSON `[{id,name,status,text}]`.
    tools_json: qt_method!(fn tools_json(&self) -> QString {
        let v = self.tools_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: permission requests as JSON `[{id,sessionID,action,resources,message,save,source,options}]`.
    permissions_json: qt_method!(fn permissions_json(&self) -> QString {
        let v = self.permissions_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: the last failed permission answer (empty — no error).
    permission_error: qt_method!(fn permission_error(&self) -> QString {
        let v = self.permission_error_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: saved ("always allow") permission rules as JSON
    /// `[{id,action,resource,projectID}]`.
    saved_permissions_json: qt_method!(fn saved_permissions_json(&self) -> QString {
        let v = self.saved_permissions_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: global agent permission policy from opencode config.
    /// Returns JSON `{policy, configPath, writable, warning?, restartRequired?}`.
    permission_policy_json: qt_method!(fn permission_policy_json(&self) -> QString {
        QString::from(global_permission_policy_json())
    }),
    /// QML: set global agent permission policy in opencode config.
    /// `policy`: "default" | "ask" | "allow". Returns same JSON shape as permission_policy_json plus `ok`.
    set_permission_policy: qt_method!(fn set_permission_policy(&self, policy: QString) -> QString {
        let policy = policy.to_string();
        log::info!("QML set_permission_policy {policy:?}");
        QString::from(set_global_permission_policy(&policy))
    }),
    /// QML: pending forms from the model as JSON (read-only).
    ///
    /// The list holds the forms the server still waits an answer for (the
    /// worker reconciles it with the server on every poll), each one in the
    /// server's own shape: `{id, sessionID, title, fields:[…]}`.
    forms_json: qt_method!(fn forms_json(&self) -> QString {
        let v = self.forms_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: prompts of the shown session not yet in its history, as JSON
    /// `[{id, text, files, delivery, state, error}]` in display order
    /// (`PendingInbox::qml_json`).
    inbox_json: qt_method!(fn inbox_json(&self) -> QString {
        let v = self.inbox_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),

    /// QML: answer a form. `session` is the session the form belongs to (the
    /// v2 route is session-scoped), `id` the form id and `answer` the JSON
    /// object `{fieldKey: value}`. An empty `answer` cancels the form.
    answer_form: qt_method!(fn answer_form(&self, session: QString, id: QString, answer: QString) {
        let session = session.to_string();
        let id = id.to_string();
        let answer = answer.to_string();
        log::info!("QML answer_form {session:?}/{id:?}");
        if session.is_empty() || id.is_empty() {
            return;
        }
        // An empty answer means "cancel" — the user dismissed the form.
        let parsed = if answer.trim().is_empty() {
            None
        } else {
            match serde_json::from_str::<serde_json::Value>(&answer) {
                Ok(v) => Some(v),
                Err(e) => {
                    log::warn!("QML answer_form: неверный JSON ответа: {e}");
                    return;
                }
            }
        };
        self.push_command(Cmd::Form { session, id, answer: parsed }.to_value());
    }),
    /// QML: app settings as JSON `{"workdir":"...","..."}`.
    settings_json: qt_method!(fn settings_json(&self) -> QString {
        let v = self.settings_shared.lock().map(|s| s.clone()).unwrap_or_default();
        QString::from(v)
    }),
    /// QML: request current settings.
    get_settings: qt_method!(fn get_settings(&self) {
        log::info!("QML get_settings");
        self.push_command(Cmd::GetSettings.to_value());
    }),
    /// QML: save settings (JSON settings object).
    save_settings: qt_method!(fn save_settings(&self, json: QString) {
        let json = json.to_string();
        log::info!("QML save_settings -> {json:?}");
        if !json.is_empty() {
            match serde_json::from_str::<Settings>(&json) {
                Ok(value) => self.push_command(Cmd::SaveSettings { value }.to_value()),
                Err(e) => log::warn!("QML save_settings: неверный JSON: {e}"),
            }
        }
    }),
    /// QML: set the working directory (path string).
    set_workdir: qt_method!(fn set_workdir(&self, path: QString) {
        let path = path.to_string();
        log::info!("QML set_workdir -> {path:?}");
        self.push_command(Cmd::SetWorkdir { workdir: path }.to_value());
    }),
    /// QML: URL of the OpenCode API-key page (for `Qt.openUrlExternally`).
    auth_url: qt_method!(fn auth_url(&self) -> QString {
        QString::from(crate::auth::OPENCODE_AUTH_URL)
    }),
    /// QML: whether an OpenCode provider key is already stored on the device.
    provider_key_set: qt_method!(fn provider_key_set(&self) -> bool {
        crate::auth::has_api_key(crate::auth::OPENCODE_PROVIDER)
    }),
    /// QML: store the OpenCode provider API key (via the server's PUT /auth).
    save_provider_key: qt_method!(fn save_provider_key(&self, key: QString) {
        let key = key.to_string().trim().to_string();
        log::info!("QML save_provider_key (len={})", key.len());
        if !key.is_empty() {
            self.push_command(
                Cmd::SetProviderKey {
                    provider: crate::auth::OPENCODE_PROVIDER.to_string(),
                    key,
                }
                .to_value(),
            );
        }
    }),
    /// QML: whether a credential is stored for `provider` (e.g. "anthropic").
    provider_key_set_for: qt_method!(fn provider_key_set_for(&self, provider: QString) -> bool {
        crate::auth::has_api_key(&provider.to_string())
    }),
    /// QML: whether the stored key of `provider` was refused by the provider.
    provider_key_rejected: qt_method!(fn provider_key_rejected(&self, provider: QString) -> bool {
        crate::auth::is_rejected(&provider.to_string())
    }),
    /// QML: store an API key for `provider` (via the server's connect/key).
    save_provider_key_for: qt_method!(fn save_provider_key_for(&self, provider: QString, key: QString) {
        let provider = provider.to_string().trim().to_string();
        let key = key.to_string().trim().to_string();
        log::info!("QML save_provider_key_for {provider:?} (len={})", key.len());
        if !provider.is_empty() && !key.is_empty() {
            self.push_command(Cmd::SetProviderKey { provider, key }.to_value());
        }
    }),
    /// QML: URL of the Anthropic API-key page (for `Qt.openUrlExternally`).
    anthropic_keys_url: qt_method!(fn anthropic_keys_url(&self) -> QString {
        QString::from(crate::auth::ANTHROPIC_KEYS_URL)
    }),
    /// QML: current OpenCode Console device-login state as JSON
    /// (`{state,url,code,message}`).
    console_login_json: qt_method!(fn console_login_json(&self) -> QString {
        QString::from(self.console_login.status_json())
    }),
    /// QML: start the device login (`opencode console login`).
    start_console_login: qt_method!(fn start_console_login(&self) {
        log::info!("QML start_console_login");
        self.push_command(Cmd::ConsoleLogin.to_value());
    }),
    /// QML: cancel an in-progress device login.
    cancel_console_login: qt_method!(fn cancel_console_login(&self) {
        log::info!("QML cancel_console_login");
        self.push_command(Cmd::ConsoleLoginCancel.to_value());
    }),
    /// QML: answer a permission request (`response`: once | always | reject).
    /// `message` is the optional reason shown to the model.
    answer_permission: qt_method!(fn answer_permission(&self, session: QString, id: QString, response: QString, message: QString) {
        let session = session.to_string();
        let id = id.to_string();
        let response = response.to_string();
        let message = message.to_string();
        log::info!("QML answer_permission {session:?} {id:?} -> {response:?}");
        if !session.is_empty() && !id.is_empty() && !response.is_empty() {
            match PermissionReplyKind::from_name(&response) {
                Some(response) => {
                    let message = if message.is_empty() { None } else { Some(message) };
                    self.push_command(Cmd::Permission { session, id, response, message }.to_value());
                }
                None => log::warn!("QML answer_permission: неизвестный ответ {response:?}"),
            }
        }
    }),
    /// QML: revoke a saved ("always allow") permission rule.
    remove_saved_permission: qt_method!(fn remove_saved_permission(&self, id: QString) {
        let id = id.to_string();
        log::info!("QML remove_saved_permission {id:?}");
        if !id.is_empty() {
            self.push_command(Cmd::RemoveSavedPermission { id }.to_value());
        }
    }),
    /// QML (dev): generate a mock server error into the feed, as if a
    /// `session.error` with the corresponding type arrived. Useful for debugging the GUI without
    /// a real server. We put the lines through the same `human_session_error`
    /// as real events, so the bubble format is guaranteed to match.
    /// Available only in debug builds (`cargo build` without `--release`).
    #[cfg(debug_assertions)]
    mock_error: qt_method!(fn mock_error(&self, kind: QString) {
        let kind = kind.to_string();
        let payload = match kind.as_str() {
            "ProviderAuthError" => serde_json::json!({
                "name": "ProviderAuthError",
                "data": { "providerID": "anthropic", "message": "No API key found" }
            }),
            "APIError401" => serde_json::json!({
                "name": "APIError",
                "data": { "message": "Unauthorized", "statusCode": 401, "isRetryable": false }
            }),
            "APIError429" => serde_json::json!({
                "name": "APIError",
                "data": {
                    "message": "Rate limit exceeded",
                    "statusCode": 429,
                    "isRetryable": true,
                    "responseBody": "Free usage exceeded. Resets at 14:32 UTC"
                }
            }),
            "MessageOutputLengthError" => serde_json::json!({
                "name": "MessageOutputLengthError",
                "data": {}
            }),
            "MessageAbortedError" => serde_json::json!({
                "name": "MessageAbortedError",
                "data": { "message": "Response aborted by user" }
            }),
            "UnknownError" => serde_json::json!({
                "name": "UnknownError",
                "data": { "message": "Unexpected upstream failure" }
            }),
            other => {
                log::warn!("QML mock_error: неизвестный тип {other:?}");
                return;
            }
        };
        let msg = crate::types::event::human_session_error(Some(&payload));
        log::info!("QML mock_error {kind:?} -> {msg:?}");
        if let Ok(mut q) = self.pending_messages.lock() {
            q.push(err_line(now_ms(), crate::i18n::K_SERVER_ERROR, &[msg]));
        }
    }),
    /// QML (dev): generate a mock access request, as if the agent requested
    /// permission. Goes through the worker (Cmd::MockPermission) so the permission
    /// lands in the dispatcher queue and isn't overwritten by the periodic snapshot.
    /// Available only in debug builds.
    #[cfg(debug_assertions)]
    mock_permission: qt_method!(fn mock_permission(&self) {
        log::info!("QML mock_permission");
        self.push_command(Cmd::MockPermission.to_value());
    }),
    /// QML (dev): whether this is a debug build (true = mock buttons available).
    // The method always exists so the result can be read in release too
    // (there it's just false); the mock methods themselves are absent in release.
    dev_tools: qt_method!(fn dev_tools(&self) -> bool {
        cfg!(debug_assertions)
    }),
}

/// Access from Rust tasks (not from QML, safe from any thread).
impl AppBridge {
    /// Main thread: update status + QML signal.
    pub fn set_session_status_rs(&mut self, s: String) {
        self.session_status = s.into();
        self.session_status_changed();
    }

    /// Worker (non-Qt thread): push a string onto the queue for QML.
    pub fn push_message(&self, text: &str) {
        if let Ok(mut q) = self.pending_messages.lock() {
            q.push(text.to_string());
        }
    }

    /// Worker: take outgoing prompts from QML.
    pub fn take_prompts(&self) -> Vec<OutgoingPrompt> {
        self.outgoing_prompts.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
    }

    /// Clones of the queues for passing to the tokio worker (Send + 'static).
    pub fn queues(&self) -> (Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<OutgoingPrompt>>>) {
        (self.pending_messages.clone(), self.outgoing_prompts.clone())
    }

    /// Status handle for the worker (can be written from any thread).
    pub fn status_handle(&self) -> Arc<Mutex<String>> {
        self.status_shared.clone()
    }

    /// Thread-safely set the status (without Qt signals).
    pub fn set_status_shared(&self, s: &str) {
        if let Ok(mut g) = self.status_shared.lock() {
            *g = s.to_string();
        }
    }

    /// Session list handle for the worker.
    pub fn sessions_handle(&self) -> Arc<Mutex<String>> {
        self.sessions_shared.clone()
    }

    /// Command queue handle for the worker.
    pub fn commands_handle(&self) -> Arc<Mutex<Vec<String>>> {
        self.commands_shared.clone()
    }

    /// Current session id handle for the worker.
    pub fn current_session_handle(&self) -> Arc<Mutex<String>> {
        self.current_session_shared.clone()
    }

    /// Compaction-in-progress flag handle for the worker.
    pub fn compacting_handle(&self) -> Arc<Mutex<bool>> {
        self.compacting_shared.clone()
    }

    /// Navigation request handle for the worker.
    pub fn nav_handle(&self) -> Arc<Mutex<i32>> {
        self.nav_shared.clone()
    }

    /// TODO tasks handle for the worker.
    pub fn todo_handle(&self) -> Arc<Mutex<String>> {
        self.todo_shared.clone()
    }

    /// Model list handle for the worker.
    pub fn models_handle(&self) -> Arc<Mutex<String>> {
        self.models_shared.clone()
    }

    /// System sound list handle for the worker.
    pub fn sounds_handle(&self) -> Arc<Mutex<String>> {
        self.sounds_shared.clone()
    }

    /// Voice module status handle for the worker.
    pub fn voice_status_handle(&self) -> Arc<Mutex<String>> {
        self.voice_status_shared.clone()
    }

    /// Tools snapshot handle for the worker.
    pub fn tools_handle(&self) -> Arc<Mutex<String>> {
        self.tools_shared.clone()
    }

    /// Permission queue handle for the worker.
    pub fn permissions_handle(&self) -> Arc<Mutex<String>> {
        self.permissions_shared.clone()
    }

    /// Handle of the last failed permission answer (the worker writes it).
    pub fn permission_error_handle(&self) -> Arc<Mutex<String>> {
        self.permission_error_shared.clone()
    }

    /// Handle of the saved permission rules (the worker writes them).
    pub fn saved_permissions_handle(&self) -> Arc<Mutex<String>> {
        self.saved_permissions_shared.clone()
    }

    /// Form queue handle for the worker.
    pub fn forms_handle(&self) -> Arc<Mutex<String>> {
        self.forms_shared.clone()
    }

    /// Pending inbox handle for the worker.
    pub fn inbox_handle(&self) -> Arc<Mutex<String>> {
        self.inbox_shared.clone()
    }

    /// Settings handle for the worker.
    pub fn settings_handle(&self) -> Arc<Mutex<String>> {
        self.settings_shared.clone()
    }

    /// Diagnostic GUI-mark handle for the dumper thread in main().
    pub fn gui_mark_handle(&self) -> Arc<Mutex<GuiMark>> {
        self.gui_mark_shared.clone()
    }

    /// Device-login handle for the worker (start/cancel/read status).
    pub fn console_login_handle(&self) -> crate::auth::ConsoleLogin {
        self.console_login.clone()
    }

    /// Push a JSON command onto the queue for the worker.
    fn push_command(&self, v: serde_json::Value) {
        if let Ok(mut q) = self.commands_shared.lock() {
            q.push(v.to_string());
        }
    }
}

fn opencode_global_config_dir() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/home/defaultuser".into());
    let xdg = std::env::var("XDG_CONFIG_HOME").unwrap_or_else(|_| format!("{home}/.config"));
    std::path::PathBuf::from(xdg).join("opencode")
}

fn global_permission_policy_json() -> String {
    let dir = opencode_global_config_dir();
    let jsonc = dir.join("opencode.jsonc");
    let json = dir.join("opencode.json");

    if jsonc.exists() {
        // JSONC may contain comments/trailing commas; don't overwrite it.
        let policy = read_permission_policy_from_file(&jsonc).unwrap_or_else(|| "unknown".to_string());
        return serde_json::json!({
            "policy": policy,
            "configPath": jsonc.to_string_lossy(),
            "writable": false,
            "warning": "opencode.jsonc detected; edit it manually to change permission policy."
        })
        .to_string();
    }

    if json.exists() {
        let policy = read_permission_policy_from_file(&json).unwrap_or_else(|| "unknown".to_string());
        let writable = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&json).unwrap_or_default(),
        )
        .is_ok();
        let mut obj = serde_json::json!({
            "policy": policy,
            "configPath": json.to_string_lossy(),
            "writable": writable,
        });
        if !writable {
            obj["warning"] = serde_json::Value::String(
                "opencode.json is not valid JSON; not overwriting it.".to_string(),
            );
        }
        return obj.to_string();
    }

    serde_json::json!({
        "policy": "default",
        "configPath": json.to_string_lossy(),
        "writable": true,
    })
    .to_string()
}

fn read_permission_policy_from_file(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let perm = v.get("permission")?;
    match perm {
        serde_json::Value::String(s) if s == "allow" => Some("allow".to_string()),
        serde_json::Value::String(s) if s == "ask" => Some("ask".to_string()),
        serde_json::Value::String(s) if s == "deny" => Some("deny".to_string()),
        serde_json::Value::Object(map) => {
            if map.get("*") == Some(&serde_json::Value::String("allow".to_string())) {
                Some("allow".to_string())
            } else if map.get("*") == Some(&serde_json::Value::String("ask".to_string())) {
                Some("ask".to_string())
            } else if map.get("*") == Some(&serde_json::Value::String("deny".to_string())) {
                Some("deny".to_string())
            } else {
                Some("custom".to_string())
            }
        }
        _ => Some("custom".to_string()),
    }
}

fn set_global_permission_policy(policy: &str) -> String {
    let dir = opencode_global_config_dir();
    let jsonc = dir.join("opencode.jsonc");
    let json = dir.join("opencode.json");

    if jsonc.exists() {
        return serde_json::json!({
            "ok": false,
            "policy": read_permission_policy_from_file(&jsonc).unwrap_or_else(|| "unknown".to_string()),
            "configPath": jsonc.to_string_lossy(),
            "writable": false,
            "warning": "opencode.jsonc detected; edit it manually to change permission policy."
        })
        .to_string();
    }

    let target = if json.exists() { json.clone() } else { json.clone() };
    let mut root = if target.exists() {
        let text = match std::fs::read_to_string(&target) {
            Ok(t) => t,
            Err(e) => {
                return serde_json::json!({
                    "ok": false,
                    "policy": "unknown",
                    "configPath": target.to_string_lossy(),
                    "writable": false,
                    "warning": format!("Cannot read config: {e}")
                })
                .to_string();
            }
        };
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(serde_json::Value::Object(map)) => serde_json::Value::Object(map),
            Ok(_) => {
                return serde_json::json!({
                    "ok": false,
                    "policy": "unknown",
                    "configPath": target.to_string_lossy(),
                    "writable": false,
                    "warning": "opencode.json root is not an object; not overwriting it."
                })
                .to_string();
            }
            Err(e) => {
                return serde_json::json!({
                    "ok": false,
                    "policy": "unknown",
                    "configPath": target.to_string_lossy(),
                    "writable": false,
                    "warning": format!("opencode.json is not valid JSON; not overwriting it ({e}).")
                })
                .to_string();
            }
        }
    } else {
        serde_json::json!({})
    };

    let obj = root.as_object_mut().unwrap();
    match policy {
        "allow" => {
            obj.insert("permission".to_string(), serde_json::Value::String("allow".to_string()));
        }
        "ask" => {
            obj.insert("permission".to_string(), serde_json::Value::String("ask".to_string()));
        }
        "default" => {
            obj.remove("permission");
        }
        _ => {
            return serde_json::json!({
                "ok": false,
                "policy": read_permission_policy_from_file(&target).unwrap_or_else(|| "default".to_string()),
                "configPath": target.to_string_lossy(),
                "writable": true,
                "warning": format!("Unknown policy: {policy}")
            })
            .to_string();
        }
    }

    if let Err(e) = std::fs::create_dir_all(&dir) {
        return serde_json::json!({
            "ok": false,
            "policy": policy,
            "configPath": target.to_string_lossy(),
            "writable": false,
            "warning": format!("Cannot create config dir: {e}")
        })
        .to_string();
    }

    let pretty = match serde_json::to_string_pretty(&root) {
        Ok(s) => s + "\n",
        Err(e) => {
            return serde_json::json!({
                "ok": false,
                "policy": policy,
                "configPath": target.to_string_lossy(),
                "writable": false,
                "warning": format!("Cannot serialize config: {e}")
            })
            .to_string();
        }
    };

    if let Err(e) = std::fs::write(&target, pretty) {
        return serde_json::json!({
            "ok": false,
            "policy": policy,
            "configPath": target.to_string_lossy(),
            "writable": false,
            "warning": format!("Cannot write config: {e}")
        })
        .to_string();
    }

    serde_json::json!({
        "ok": true,
        "policy": policy,
        "configPath": target.to_string_lossy(),
        "writable": true,
        "restartRequired": true
    })
    .to_string()
}
