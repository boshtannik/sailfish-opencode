//! The worker loop (`worker::run_stream`) driven end to end against a fake
//! server: scripted SSE events in, recorded API calls and QML-bound output
//! out. These cover what only the loop decides: the order of its calls, how
//! a send or a stop moves the status, and the pending inbox it hands QML.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use futures_util::Stream;
use tokio::sync::{mpsc, Mutex};

use opencode_client::api::{InboxUpdate, OpenCodeApi, PromptOptions};
use opencode_client::bridge::app::OutgoingPrompt;
use opencode_client::cmd::Cmd;
use opencode_client::event::dispatcher::DispatcherState;
use opencode_client::i18n::K_TTS_NO_MODEL_SELECTED;
use opencode_client::markers::{
    CLEAR_FEED_TAG, ERR_OPEN, INBOX_STATE_FAILED, INBOX_STATE_PAUSED, INBOX_STATE_PENDING, MSG_ID_OPEN, QUIET_ERR_OPEN,
    RESTORE_DRAFT_TAG, STATUS_BUSY, STATUS_IDLE, STATUS_RETRY_PREFIX, TAG_CLOSE, USER_PREFIX,
};
use opencode_client::types::v2::form::FormInfo;
use opencode_client::types::v2::integration::{Attempt, AttemptStatus};
use opencode_client::types::v2::keys as v2keys;
use opencode_client::types::v2::permission::{PermissionReplyKind, PermissionRequest, SavedPermission};
use opencode_client::types::v2::{Delivery, EventEnvelope, InboxItem};
use opencode_client::voice::{TtsMode, VoiceState};
use opencode_client::worker::{run_stream, StreamEnd};

const SES: &str = "ses1";
const UNSCRIPTED: &str = "fake server: not scripted";

/// The worker writes a "last session" file and every test runs the same
/// session: one test at a time.
static SERIAL: StdMutex<()> = StdMutex::new(());

/// What the fake server is told to answer, and what it was asked.
#[derive(Default)]
struct Server {
    /// Every scripted call in order, as `name:arg` (e.g. `prompt:ses1`).
    calls: Vec<String>,
    /// `(session, text)` of every prompt.
    prompts: Vec<(String, String)>,
    /// The `prompt.id` each prompt was sent with.
    ids: Vec<Option<String>>,
    fail_prompts: bool,
    /// `interrupted` in the reply to a stop: was a run going?
    interrupted: bool,
    /// What `GET …/inbox` lists.
    inbox: Vec<InboxItem>,
    /// What `GET …/message` lists for a session; others have no history.
    history: Vec<(String, serde_json::Value)>,
    /// The server's default model, which a session without one is given.
    default_model: Option<(String, String)>,
    /// Provider ids with an active credential (`GET /api/credential`).
    connected_providers: Vec<String>,
    /// `GET …/session/{id}` answers late, as over a slow link.
    slow_get_session: bool,
}

#[derive(Clone)]
struct Fake {
    server: Arc<StdMutex<Server>>,
    events: Arc<StdMutex<Option<mpsc::UnboundedReceiver<EventEnvelope>>>>,
}

impl Fake {
    fn log(&self, call: String) {
        self.server.lock().unwrap().calls.push(call);
    }
}

impl OpenCodeApi for Fake {
    fn event_stream(
        &self,
    ) -> impl Future<Output = Result<Pin<Box<dyn Stream<Item = Result<EventEnvelope, String>> + Send>>, String>> + Send
    {
        let rx = self.events.lock().unwrap().take();
        async move {
            let rx = rx.ok_or_else(|| "fake server: stream already taken".to_string())?;
            let s = futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (Ok(e), rx)) });
            Ok(Box::pin(s) as Pin<Box<dyn Stream<Item = Result<EventEnvelope, String>> + Send>>)
        }
    }
    fn health(&self) -> impl Future<Output = Result<bool, String>> + Send {
        async { Ok(true) }
    }
    fn global_dispose(&self) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn create_session(&self, _title: Option<&str>) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    /// Only `ses1` exists, so every run resumes it, whatever the last session
    /// file says.
    fn list_sessions(&self) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async { Ok(serde_json::json!([{ "id": SES, "title": "t", "time": { "created": 1, "updated": 1 } }])) }
    }
    /// The worker asks this once it has resumed the session.
    fn active_sessions(&self) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        self.log("active".to_string());
        async { Ok(serde_json::json!({})) }
    }
    fn integration_oauth_connect(&self, _i: &str, _m: &str) -> impl Future<Output = Result<Attempt, String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn integration_oauth_status(&self, _i: &str, _a: &str) -> impl Future<Output = Result<AttemptStatus, String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn integration_oauth_complete(&self, _i: &str, _a: &str) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn integration_oauth_cancel(&self, _i: &str, _a: &str) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn rename_session(&self, _s: &str, _t: &str) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn delete_session(&self, _s: &str) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn get_session(&self, session_id: &str) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        let id = session_id.to_string();
        let slow = self.server.lock().unwrap().slow_get_session;
        async move {
            if slow {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Ok(serde_json::json!({ "id": id }))
        }
    }
    fn fork_session(&self, _s: &str, _m: Option<&str>) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn revert_session(&self, _s: &str, _m: &str) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn unrevert_session(&self, _s: &str) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn summarize_session(&self, _s: &str, _p: &str, _m: &str) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn providers(&self) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn session_todo(&self, _s: &str) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async { Ok(serde_json::json!([])) }
    }
    fn set_model(&self, session_id: &str, _p: &str, _m: &str, _v: Option<&str>) -> impl Future<Output = Result<(), String>> + Send {
        self.log(format!("set_model:{session_id}"));
        async { Ok(()) }
    }
    fn default_model(&self) -> impl Future<Output = Result<Option<(String, String)>, String>> + Send {
        let m = self.server.lock().unwrap().default_model.clone();
        async move { Ok(m) }
    }
    fn set_session_agent(&self, _s: &str, _a: &str) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn session_messages(&self, session_id: &str) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        let server = self.server.lock().unwrap();
        let v = server.history.iter().find(|(s, _)| s == session_id).map(|(_, h)| h.clone());
        async move { Ok(v.unwrap_or_else(|| serde_json::json!([]))) }
    }
    fn prompt_async(
        &self,
        session_id: &str,
        text: &str,
        _files: &[String],
        _agent: Option<String>,
        opts: &PromptOptions,
    ) -> impl Future<Output = Result<Option<String>, String>> + Send {
        self.log(format!("prompt:{session_id}"));
        let fail = {
            let mut s = self.server.lock().unwrap();
            s.prompts.push((session_id.to_string(), text.to_string()));
            s.ids.push(opts.id.clone());
            s.fail_prompts
        };
        // The server answers with the id it stored the message under.
        let id = opts.id.clone();
        async move { if fail { Err("HTTP 500".to_string()) } else { Ok(id) } }
    }
    fn abort(&self, session_id: &str, resume: bool) -> impl Future<Output = Result<bool, String>> + Send {
        self.log(format!("abort:{session_id}:{resume}"));
        let interrupted = self.server.lock().unwrap().interrupted;
        async move { Ok(interrupted) }
    }
    fn inbox(&self, session_id: &str) -> impl Future<Output = Result<Vec<InboxItem>, String>> + Send {
        self.log(format!("inbox:{session_id}"));
        let items = self.server.lock().unwrap().inbox.clone();
        async move { Ok(items) }
    }
    fn cancel_inbox(&self, session_id: &str, inbox_id: &str) -> impl Future<Output = Result<(), String>> + Send {
        self.log(format!("cancel:{session_id}:{inbox_id}"));
        async { Ok(()) }
    }
    fn update_inbox(&self, session_id: &str, inbox_id: &str, delivery: Delivery) -> impl Future<Output = Result<InboxUpdate, String>> + Send {
        self.log(format!("update:{session_id}:{inbox_id}:{delivery:?}"));
        async { Ok(InboxUpdate::Changed) }
    }
    fn answer_permission(&self, _s: &str, _p: &str, _r: &PermissionReplyKind, _m: Option<&str>) -> impl Future<Output = Result<bool, String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn list_permissions(&self) -> impl Future<Output = Result<Option<Vec<PermissionRequest>>, String>> + Send {
        async { Ok(Some(Vec::new())) }
    }
    fn list_session_permissions(&self, _s: &str) -> impl Future<Output = Result<Option<Vec<PermissionRequest>>, String>> + Send {
        async { Ok(Some(Vec::new())) }
    }
    fn list_saved_permissions(&self) -> impl Future<Output = Result<Option<Vec<SavedPermission>>, String>> + Send {
        async { Ok(Some(Vec::new())) }
    }
    fn remove_saved_permission(&self, _id: &str) -> impl Future<Output = Result<bool, String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn reply_form(&self, _s: &str, _f: &str, _a: serde_json::Value) -> impl Future<Output = Result<bool, String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn cancel_form(&self, _s: &str, _f: &str, _m: Option<&str>) -> impl Future<Output = Result<bool, String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn list_forms(&self) -> impl Future<Output = Result<Option<Vec<FormInfo>>, String>> + Send {
        async { Ok(Some(Vec::new())) }
    }
    fn list_session_forms(&self, _s: &str) -> impl Future<Output = Result<Option<Vec<FormInfo>>, String>> + Send {
        async { Ok(Some(Vec::new())) }
    }
    fn set_api_key(&self, _p: &str, _k: &str) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
    }
    fn connected_providers(&self) -> impl Future<Output = Result<Vec<String>, String>> + Send {
        let list = self.server.lock().unwrap().connected_providers.clone();
        async move { Ok(list) }
    }
}

/// The handles a test drives and reads; the worker gets clones.
struct Rig {
    events: mpsc::UnboundedSender<EventEnvelope>,
    server: Arc<StdMutex<Server>>,
    pending: Arc<StdMutex<Vec<String>>>,
    prompts: Arc<StdMutex<Vec<OutgoingPrompt>>>,
    commands: Arc<StdMutex<Vec<String>>>,
    status: Arc<StdMutex<String>>,
    inbox: Arc<StdMutex<String>>,
    tools: Arc<StdMutex<String>>,
    /// The id QML reads as the shown session.
    current: Arc<StdMutex<String>>,
    voice: Arc<VoiceState>,
}

impl Rig {
    fn send(&self, kind: &str, data: serde_json::Value) {
        let env = EventEnvelope {
            id: "evt".into(),
            kind: kind.into(),
            created: 1,
            data,
            location: None,
            metadata: None,
            durable: None,
        };
        self.events.send(env).expect("the worker listens");
    }

    /// Queue a prompt as QML would; its client-made id.
    fn prompt(&self, text: &str) -> String {
        let p = OutgoingPrompt::from_qml(text, "").unwrap();
        let id = p.id.clone();
        self.prompts.lock().unwrap().push(p);
        id
    }

    fn command(&self, c: Cmd) {
        self.commands.lock().unwrap().push(c.to_value().to_string());
    }

    fn calls(&self) -> Vec<String> {
        self.server.lock().unwrap().calls.clone()
    }

    fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }

    fn lines(&self) -> Vec<String> {
        self.pending.lock().unwrap().clone()
    }

    /// The tool feed as QML gets it: the call ids.
    fn tools(&self) -> Vec<String> {
        let raw = self.tools.lock().unwrap().clone();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
        v.as_array()
            .map(|a| a.iter().map(|t| t["id"].as_str().unwrap_or("").to_string()).collect())
            .unwrap_or_default()
    }

    fn reads_of_the_inbox(&self) -> usize {
        self.calls().iter().filter(|c| *c == "inbox:ses1").count()
    }

    /// The server took a prompt in, as `session.inbox.enqueued` says.
    fn enqueued(&self, id: &str, text: &str, delivery: &str) {
        self.send(v2keys::SESSION_INBOX_ENQUEUED, serde_json::json!({
            "sessionID": SES, "inboxID": id,
            "item": { "type": "user", "payload": { "text": text }, "delivery": delivery } }));
    }

    fn delivered(&self, id: &str) {
        self.send(v2keys::SESSION_INBOX_DELIVERED, serde_json::json!({ "sessionID": SES, "inboxID": id }));
    }

    /// Whether a chat line holds `needle` (lines start with a timestamp).
    fn has_line(&self, needle: &str) -> bool {
        self.lines().iter().any(|l| l.contains(needle))
    }

    fn has(&self, id: &str, state: &str) -> bool {
        self.inbox().contains(&(id.to_string(), state.to_string()))
    }

    /// The pending prompts as QML gets them: `(id, state)`.
    fn inbox(&self) -> Vec<(String, String)> {
        let raw = self.inbox.lock().unwrap().clone();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
        v.as_array()
            .map(|a| {
                a.iter()
                    .map(|e| (e["id"].as_str().unwrap_or("").to_string(), e["state"].as_str().unwrap_or("").to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Poll until `cond` holds; the loop ticks every 200 ms, slower under
    /// emulation, so a fixed sleep would be flaky.
    async fn until(&self, what: &str, cond: impl Fn(&Rig) -> bool) {
        for _ in 0..500 {
            if cond(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!(
            "timed out waiting for: {what}\ncalls: {:?}\nstatus: {:?}\ninbox: {:?}\nlines: {:?}",
            self.calls(),
            self.status(),
            self.inbox(),
            self.lines()
        );
    }

    /// The worker has resumed `ses1`.
    async fn started(&self) {
        self.until("startup", |r| r.calls().iter().any(|c| c == "active")).await;
    }

    async fn busy(&self) {
        self.send(v2keys::EXECUTION_STARTED, serde_json::json!({ "sessionID": SES }));
        self.until("busy", |r| r.status() == STATUS_BUSY).await;
    }
}

/// Run `script` against a fresh worker; closing the event channel at the
/// end of the script ends the worker's stream, and with it the test.
async fn with_worker<F, Fut>(setup: impl FnOnce(&mut Server), script: F)
where
    F: FnOnce(Rig) -> Fut,
    Fut: Future<Output = ()>,
{
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut server = Server::default();
    setup(&mut server);
    let server = Arc::new(StdMutex::new(server));
    let (tx, rx) = mpsc::unbounded_channel();
    let fake = Fake { server: server.clone(), events: Arc::new(StdMutex::new(Some(rx))) };
    let s = || Arc::new(StdMutex::new(String::new()));
    let rig = Rig {
        events: tx,
        server,
        pending: Arc::new(StdMutex::new(Vec::new())),
        prompts: Arc::new(StdMutex::new(Vec::new())),
        commands: Arc::new(StdMutex::new(Vec::new())),
        status: s(),
        inbox: s(),
        tools: s(),
        current: s(),
        voice: VoiceState::with_status(s()),
    };
    let worker = run_stream(
        fake,
        Arc::new(Mutex::new(DispatcherState::default())),
        rig.pending.clone(),
        rig.prompts.clone(),
        rig.status.clone(),
        s(),
        rig.commands.clone(),
        rig.current.clone(),
        Arc::new(StdMutex::new(false)),
        Arc::new(StdMutex::new(0)),
        s(),
        s(),
        s(),
        rig.voice.clone(),
        rig.tools.clone(),
        s(),
        s(),
        s(),
        s(),
        rig.inbox.clone(),
        s(),
        opencode_client::auth::ConsoleLogin::default(),
    );
    let (ended, ()) = tokio::join!(worker, async move {
        rig.started().await;
        script(rig).await;
    });
    assert!(matches!(ended, Ok(StreamEnd::Reconnect)), "the worker ends with the stream");
}

fn position(lines: &[String], needle: &str) -> usize {
    lines.iter().position(|l| l.contains(needle)).unwrap_or_else(|| panic!("no line with {needle:?} in {lines:?}"))
}

#[tokio::test]
async fn a_prompt_goes_to_the_shown_session() {
    with_worker(|_| {}, |r| async move {
        r.prompt("hello");
        r.until("the prompt is sent", |r| !r.server.lock().unwrap().prompts.is_empty()).await;
        assert_eq!(r.server.lock().unwrap().prompts, vec![(SES.to_string(), "hello".to_string())]);
    })
    .await;
}

/// A credential persisted by the server is seen at startup, so the UI can
/// show the signed-in state on a fresh app launch without signing in again.
#[tokio::test]
async fn a_stored_credential_is_connected_on_startup() {
    with_worker(|s| s.connected_providers = vec!["opencode".into()], |r| async move {
        r.started().await;
        assert!(opencode_client::auth::has_api_key(opencode_client::auth::OPENCODE_PROVIDER));
    })
    .await;
}

/// A prompt goes out under the id the client made for it.
#[tokio::test]
async fn a_prompt_goes_out_under_its_client_id() {
    with_worker(|_| {}, |r| async move {
        let id = r.prompt("hello");
        r.until("the prompt is sent", |r| !r.server.lock().unwrap().ids.is_empty()).await;
        assert_eq!(r.server.lock().unwrap().ids, vec![Some(id)]);
    })
    .await;
}

/// Opening a session and sending in the same tick reads that session's
/// inbox before the prompt goes out.
#[tokio::test]
async fn opening_and_sending_at_once_reads_the_new_inbox_first() {
    with_worker(|_| {}, |r| async move {
        {
            let mut c = r.commands.lock().unwrap();
            let mut p = r.prompts.lock().unwrap();
            c.push(Cmd::Open { id: "ses2".into(), child: false }.to_value().to_string());
            p.push(OutgoingPrompt::from_qml("hello", "").unwrap());
        }
        r.until("the prompt is sent", |r| r.calls().iter().any(|c| c == "prompt:ses2")).await;
        let calls = r.calls();
        let read = calls.iter().position(|c| c == "inbox:ses2");
        let sent = calls.iter().position(|c| c == "prompt:ses2");
        assert!(read.is_some() && read < sent, "{calls:?}");
    })
    .await;
}

/// A sent prompt shows as pending until the server takes it, and a failed
/// one keeps its text, as "failed".
#[tokio::test]
async fn a_failed_send_is_kept_as_failed() {
    with_worker(|s| s.fail_prompts = true, |r| async move {
        let id = r.prompt("hello");
        r.until("the send fails", |r| r.inbox().contains(&(id.clone(), INBOX_STATE_FAILED.to_string()))).await;
    })
    .await;
}

/// A failed steer while a run goes on: the run is still busy (stop stays
/// offered), and the bubble says the send failed.
#[tokio::test]
async fn a_failed_steer_keeps_the_run_busy() {
    with_worker(|s| s.fail_prompts = true, |r| async move {
        r.busy().await;
        let id = r.prompt("fix it");
        r.until("the send fails", |r| r.inbox().contains(&(id.clone(), INBOX_STATE_FAILED.to_string()))).await;
        assert_eq!(r.status(), STATUS_BUSY);
    })
    .await;
}

/// A failed send that started from idle must not leave the app busy.
#[tokio::test]
async fn a_failed_send_from_idle_returns_to_idle() {
    with_worker(|s| s.fail_prompts = true, |r| async move {
        r.prompt("hello");
        r.until("the send is tried", |r| r.calls().iter().any(|c| c == "prompt:ses1")).await;
        r.until("idle", |r| r.status() == STATUS_IDLE).await;
    })
    .await;
}

#[tokio::test]
async fn a_stop_interrupts_the_shown_session() {
    with_worker(|s| s.interrupted = true, |r| async move {
        r.busy().await;
        r.command(Cmd::Abort { id: SES.into(), resume: false });
        r.until("the stop is sent", |r| r.calls().iter().any(|c| c == "abort:ses1:false")).await;
    })
    .await;
}

/// A steer delivered mid-turn lands between the answer so far and the rest
/// of it: the turn is flushed before the prompt's line is added.
#[tokio::test]
async fn a_steer_lands_between_the_answer_and_its_continuation() {
    with_worker(|_| {}, |r| async move {
        r.busy().await;
        r.send(v2keys::STEP_STARTED, serde_json::json!({ "sessionID": SES, "assistantMessageID": "msg_a1" }));
        r.send(v2keys::TEXT_ENDED, serde_json::json!({
            "sessionID": SES, "assistantMessageID": "msg_a1", "ordinal": 0, "text": "first answer" }));
        let id = r.prompt("fix it");
        r.until("the prompt is sent", |r| !r.server.lock().unwrap().prompts.is_empty()).await;
        r.send(v2keys::SESSION_INBOX_ENQUEUED, serde_json::json!({
            "sessionID": SES, "inboxID": id,
            "item": { "type": "user", "payload": { "text": "fix it" }, "delivery": "steer" } }));
        r.send(v2keys::SESSION_INBOX_DELIVERED, serde_json::json!({ "sessionID": SES, "inboxID": id }));
        r.send(v2keys::STEP_STARTED, serde_json::json!({ "sessionID": SES, "assistantMessageID": "msg_a2" }));
        r.send(v2keys::TEXT_ENDED, serde_json::json!({
            "sessionID": SES, "assistantMessageID": "msg_a2", "ordinal": 0, "text": "second answer" }));
        r.send(v2keys::EXECUTION_SUCCEEDED, serde_json::json!({ "sessionID": SES }));
        r.until("the turn ends", |r| r.lines().iter().any(|l| l.contains("second answer"))).await;
        let lines = r.lines();
        let prompt_line = format!("{USER_PREFIX}fix it{MSG_ID_OPEN}{id}{TAG_CLOSE}");
        let (a, p, b) = (position(&lines, "first answer"), position(&lines, &prompt_line), position(&lines, "second answer"));
        assert!(a < p && p < b, "answer {a}, prompt {p}, continuation {b}: {lines:?}");
        assert!(r.inbox().is_empty(), "the delivered prompt left the footer");
    })
    .await;
}

/// A stop that interrupts a run leaves the status to the run's own
/// `execution.interrupted`; until then the app stays busy.
#[tokio::test]
async fn a_stop_leaves_the_status_to_the_runs_events() {
    with_worker(|s| s.interrupted = true, |r| async move {
        r.busy().await;
        r.command(Cmd::Abort { id: SES.into(), resume: false });
        r.until("the stop is sent", |r| r.calls().iter().any(|c| c == "abort:ses1:false")).await;
        assert_eq!(r.status(), STATUS_BUSY);
        r.send(v2keys::EXECUTION_INTERRUPTED, serde_json::json!({ "sessionID": SES }));
        r.until("idle", |r| r.status() == STATUS_IDLE).await;
    })
    .await;
}

/// A stop when nothing was running (a missed turn end): no event will come,
/// so the app stops looking busy at once.
#[tokio::test]
async fn a_stop_with_nothing_running_returns_to_idle() {
    with_worker(|s| s.interrupted = false, |r| async move {
        r.busy().await;
        r.command(Cmd::Abort { id: SES.into(), resume: false });
        r.until("idle", |r| r.status() == STATUS_IDLE).await;
    })
    .await;
}

/// Cancel gives the text back only on the server's cancelled event, once.
#[tokio::test]
async fn a_cancel_gives_the_text_back_on_the_event() {
    with_worker(|_| {}, |r| async move {
        r.busy().await;
        r.send(v2keys::SESSION_INBOX_ENQUEUED, serde_json::json!({
            "sessionID": SES, "inboxID": "msg_x",
            "item": { "type": "user", "payload": { "text": "oops" }, "delivery": "steer" } }));
        r.until("pending", |r| r.inbox().contains(&("msg_x".to_string(), INBOX_STATE_PENDING.to_string()))).await;
        r.command(Cmd::CancelInbox { session: SES.into(), id: "msg_x".into() });
        r.command(Cmd::CancelInbox { session: SES.into(), id: "msg_x".into() });
        r.until("the cancel is sent", |r| r.calls().iter().any(|c| c == "cancel:ses1:msg_x")).await;
        let restore = format!("{RESTORE_DRAFT_TAG}oops");
        assert!(!r.lines().contains(&restore), "no text back before the server confirms");
        r.send(v2keys::SESSION_INBOX_CANCELLED, serde_json::json!({ "sessionID": SES, "inboxID": "msg_x" }));
        r.until("text back", |r| r.lines().contains(&restore)).await;
        let calls = r.calls();
        assert_eq!(calls.iter().filter(|c| *c == "cancel:ses1:msg_x").count(), 1, "a second tap sends nothing");
        assert_eq!(r.lines().iter().filter(|l| **l == restore).count(), 1);
    })
    .await;
}

/// Retry sends a failed prompt again under the same id.
#[tokio::test]
async fn retry_resends_under_the_same_id() {
    with_worker(|s| s.fail_prompts = true, |r| async move {
        let id = r.prompt("hello");
        r.until("the send fails", |r| r.inbox().contains(&(id.clone(), INBOX_STATE_FAILED.to_string()))).await;
        r.server.lock().unwrap().fail_prompts = false;
        r.command(Cmd::RetryPrompt { id: id.clone() });
        r.until("the retry is sent", |r| r.server.lock().unwrap().ids.len() == 2).await;
        assert_eq!(r.server.lock().unwrap().ids, vec![Some(id.clone()), Some(id)]);
    })
    .await;
}

fn user_line(text: &str, id: &str) -> String {
    format!("{USER_PREFIX}{text}{MSG_ID_OPEN}{id}{TAG_CLOSE}")
}

fn items(list: &[(&str, &str, &str)]) -> Vec<InboxItem> {
    list.iter()
        .map(|(id, text, delivery)| {
            serde_json::from_value(serde_json::json!({
                "id": id, "sessionID": SES, "time": { "created": 1 },
                "type": "user", "delivery": delivery, "payload": { "text": text } }))
            .unwrap()
        })
        .collect()
}

/// The safety-net read of the inbox can be newer than the events handled so
/// far: it no longer lists a steer the server has just delivered, while the
/// `delivered` event is still on its way. The steer must still reach the chat.
#[tokio::test]
async fn a_delivery_the_inbox_read_saw_first_still_reaches_the_chat() {
    with_worker(|_| {}, |r| async move {
        r.busy().await;
        let id = r.prompt("fix it");
        r.enqueued(&id, "fix it", "steer");
        r.until("pending", |r| r.has(&id, INBOX_STATE_PENDING)).await;
        let reads = r.reads_of_the_inbox();
        r.until("the next inbox read", |r| r.reads_of_the_inbox() > reads).await;
        r.delivered(&id);
        r.until("the steer is in the chat", |r| r.has_line(&user_line("fix it", &id))).await;
        assert!(r.inbox().is_empty());
    })
    .await;
}

/// A send while the server waits to retry the model leaves the retry
/// status, and with it the countdown, in place.
#[tokio::test]
async fn a_send_during_a_server_retry_keeps_the_retry_status() {
    with_worker(|_| {}, |r| async move {
        r.busy().await;
        r.send(v2keys::STATUS, serde_json::json!({
            "sessionID": SES,
            "status": { "type": "retry", "attempt": 2, "message": "quota", "next": 1_700_000_000_000u64 } }));
        r.until("retrying", |r| r.status().starts_with(STATUS_RETRY_PREFIX)).await;
        let id = r.prompt("fix it");
        r.until("the prompt is sent", |r| r.has(&id, INBOX_STATE_PENDING)).await;
        assert!(r.status().starts_with(STATUS_RETRY_PREFIX), "status: {}", r.status());
    })
    .await;
}

/// The app in the background, where the inbox is read every ~30 s instead
/// of every ~3 s, until dropped.
struct InBackground;

impl InBackground {
    fn new() -> Self {
        opencode_client::bridge::app::APP_ACTIVE.store(false, std::sync::atomic::Ordering::Relaxed);
        InBackground
    }
}

impl Drop for InBackground {
    fn drop(&mut self) {
        opencode_client::bridge::app::APP_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// A run that ends well leaves its queued prompts parked: they show as
/// paused at once, not at the next read of the inbox. In the background no
/// read comes within the test, so only the event can show it.
#[tokio::test]
async fn a_successful_run_shows_what_is_left_as_paused() {
    with_worker(|_| {}, |r| async move {
        let _slow_reads = InBackground::new();
        r.busy().await;
        r.server.lock().unwrap().inbox = items(&[("msg_q", "later", "queue")]);
        r.enqueued("msg_q", "later", "queue");
        r.until("pending", |r| r.has("msg_q", INBOX_STATE_PENDING)).await;
        let reads = r.reads_of_the_inbox();
        r.send(v2keys::EXECUTION_SUCCEEDED, serde_json::json!({ "sessionID": SES }));
        r.until("paused", |r| r.has("msg_q", INBOX_STATE_PAUSED)).await;
        assert_eq!(r.reads_of_the_inbox(), reads, "the event alone shows it");
    })
    .await;
}

fn tool_started(r: &Rig, call: &str) {
    r.send(v2keys::TOOL_INPUT_STARTED, serde_json::json!({
        "sessionID": SES, "assistantMessageID": "msg_a1", "id": call, "name": "bash" }));
}

/// A run the app did not start (a subagent's report, another client) is a
/// turn already: a steer into it keeps its tools. A queued prompt then
/// starts the next turn inside the same run: the first answer goes into the
/// chat before it, and the tool feed starts again.
#[tokio::test]
async fn a_steer_keeps_the_turns_tools_and_a_queued_prompt_starts_the_next_turn() {
    with_worker(|_| {}, |r| async move {
        r.busy().await;
        r.send(v2keys::STEP_STARTED, serde_json::json!({ "sessionID": SES, "assistantMessageID": "msg_a1" }));
        tool_started(&r, "call_1");
        r.until("the tool shows", |r| r.tools() == vec!["call_1".to_string()]).await;
        let steer = r.prompt("fix it");
        r.until("the steer is sent", |r| r.has(&steer, INBOX_STATE_PENDING)).await;
        r.delivered(&steer);
        r.until("the steer is in the chat", |r| r.has_line(&user_line("fix it", &steer))).await;
        r.send(v2keys::TEXT_ENDED, serde_json::json!({
            "sessionID": SES, "assistantMessageID": "msg_a1", "ordinal": 0, "text": "first answer" }));
        // A clear empties the feed before the prompt's line is added.
        assert_eq!(r.tools(), vec!["call_1".to_string()], "the steer kept the turn's tools");

        let queued = r.prompt("then this");
        r.until("the queued prompt is sent", |r| r.has(&queued, INBOX_STATE_PENDING)).await;
        r.enqueued(&queued, "then this", "queue");
        r.delivered(&queued);
        r.until("the queued prompt is in the chat", |r| r.has_line(&user_line("then this", &queued))).await;
        r.until("the tool feed starts again", |r| r.tools().is_empty()).await;
        r.send(v2keys::STEP_STARTED, serde_json::json!({ "sessionID": SES, "assistantMessageID": "msg_a2" }));
        r.send(v2keys::TEXT_ENDED, serde_json::json!({
            "sessionID": SES, "assistantMessageID": "msg_a2", "ordinal": 0, "text": "second answer" }));
        r.send(v2keys::EXECUTION_SUCCEEDED, serde_json::json!({ "sessionID": SES }));
        r.until("the turn ends", |r| r.lines().iter().any(|l| l.contains("second answer"))).await;
        let lines = r.lines();
        let (a, q, b) = (
            position(&lines, "first answer"),
            position(&lines, &user_line("then this", &queued)),
            position(&lines, "second answer"),
        );
        assert!(a < q && q < b, "answer {a}, queued prompt {q}, next answer {b}: {lines:?}");
    })
    .await;
}

/// Edit after a failed send: the failed copy is removed on the server, in
/// case it got there after all, and cannot come back; the edited text goes
/// out under a new id.
#[tokio::test]
async fn an_edit_replaces_the_failed_send_under_a_new_id() {
    with_worker(|s| s.fail_prompts = true, |r| async move {
        let id = r.prompt("fix it");
        r.until("the send fails", |r| r.has(&id, INBOX_STATE_FAILED)).await;
        r.command(Cmd::EditPrompt { id: id.clone() });
        let restore = format!("{RESTORE_DRAFT_TAG}fix it");
        r.until("text back", |r| r.lines().contains(&restore)).await;
        r.until("the failed copy is removed", |r| r.calls().contains(&format!("cancel:ses1:{id}"))).await;
        r.enqueued(&id, "fix it", "steer");
        r.server.lock().unwrap().fail_prompts = false;
        let edited = r.prompt("fix it properly");
        r.until("the edit is pending", |r| r.has(&edited, INBOX_STATE_PENDING)).await;
        assert_ne!(edited, id);
        assert_eq!(r.server.lock().unwrap().ids, vec![Some(id.clone()), Some(edited.clone())]);
        assert!(!r.inbox().iter().any(|(i, _)| *i == id), "the failed copy stays gone: {:?}", r.inbox());
    })
    .await;
}

/// Stop, then Send for the unsent steers: the status goes busy → idle →
/// busy, each step owned by the run's events, and the parked steer is
/// pending again.
#[tokio::test]
async fn stop_then_send_goes_busy_idle_busy() {
    with_worker(|s| s.interrupted = true, |r| async move {
        r.busy().await;
        r.server.lock().unwrap().inbox = items(&[("msg_s", "fix it", "steer")]);
        r.enqueued("msg_s", "fix it", "steer");
        r.until("pending", |r| r.has("msg_s", INBOX_STATE_PENDING)).await;
        r.command(Cmd::Abort { id: SES.into(), resume: false });
        r.until("the stop is sent", |r| r.calls().iter().any(|c| c == "abort:ses1:false")).await;
        assert_eq!(r.status(), STATUS_BUSY);
        r.send(v2keys::EXECUTION_INTERRUPTED, serde_json::json!({ "sessionID": SES }));
        r.until("idle and parked", |r| r.status() == STATUS_IDLE && r.has("msg_s", INBOX_STATE_PAUSED)).await;
        // Send on an idle session: nothing is interrupted, the steers wake.
        r.server.lock().unwrap().interrupted = false;
        r.command(Cmd::Abort { id: SES.into(), resume: true });
        r.until("the resume is sent", |r| r.calls().iter().any(|c| c == "abort:ses1:true")).await;
        r.send(v2keys::EXECUTION_STARTED, serde_json::json!({ "sessionID": SES }));
        r.until("busy and pending", |r| r.status() == STATUS_BUSY && r.has("msg_s", INBOX_STATE_PENDING)).await;
    })
    .await;
}

/// Stop tapped twice: both reach the server, and the app stays busy until
/// the run's own `execution.interrupted`; the steer is then parked.
#[tokio::test]
async fn a_stop_tapped_twice_waits_for_the_runs_end() {
    with_worker(|s| s.interrupted = true, |r| async move {
        r.busy().await;
        r.server.lock().unwrap().inbox = items(&[("msg_s", "fix it", "steer")]);
        r.enqueued("msg_s", "fix it", "steer");
        r.until("pending", |r| r.has("msg_s", INBOX_STATE_PENDING)).await;
        r.command(Cmd::Abort { id: SES.into(), resume: false });
        r.command(Cmd::Abort { id: SES.into(), resume: false });
        r.until("both stops are sent", |r| r.calls().iter().filter(|c| *c == "abort:ses1:false").count() == 2).await;
        assert_eq!(r.status(), STATUS_BUSY);
        r.send(v2keys::EXECUTION_INTERRUPTED, serde_json::json!({ "sessionID": SES }));
        r.until("idle", |r| r.status() == STATUS_IDLE).await;
        assert_eq!(r.inbox(), vec![("msg_s".to_string(), INBOX_STATE_PAUSED.to_string())]);
    })
    .await;
}

/// A prompt sent while a revert is staged commits it. The read of the inbox
/// after `revert.committed` can come after the prompt was delivered: it must
/// not drop the prompt, whose `enqueued` and `delivered` are still on the way.
#[tokio::test]
async fn a_prompt_that_commits_a_revert_still_reaches_the_chat() {
    with_worker(|_| {}, |r| async move {
        let id = r.prompt("try again");
        r.until("the prompt is sent", |r| r.has(&id, INBOX_STATE_PENDING)).await;
        let reads = r.reads_of_the_inbox();
        r.send(v2keys::REVERT_COMMITTED, serde_json::json!({ "sessionID": SES, "to": "msg_old" }));
        r.until("the inbox is read after the revert", |r| r.reads_of_the_inbox() > reads).await;
        r.enqueued(&id, "try again", "steer");
        r.delivered(&id);
        r.until("the prompt is in the chat", |r| r.has_line(&user_line("try again", &id))).await;
    })
    .await;
}

/// A failed turn remembered in the history is rendered as an error bubble
/// but marked quiet: reopening the session must not alert again for an old
/// failure (it was notified when it originally happened).
#[tokio::test]
async fn failed_history_turn_is_shown_without_a_fresh_alert() {
    let history = serde_json::json!([{
        "id": "msg_idle_failed",
        "type": "idle",
        "time": { "created": 7 },
        "outcome": "failed",
        "error": { "type": "provider.no-route", "message": "Model unavailable: old/model" }
    }]);
    with_worker(|s| s.history.push((SES.to_string(), history)), |r| async move {
        r.until("the failed history turn shows", |r| r.has_line("Model unavailable: old/model")).await;
        let lines = r.lines();
        let line = lines
            .iter()
            .find(|l| l.contains("Model unavailable: old/model"))
            .expect("failed history line");
        assert!(line.contains(QUIET_ERR_OPEN), "{line}");
        assert!(!line.contains(ERR_OPEN), "{line}");
    })
    .await;
}

/// A subagent's row in the history names the session it ran in, read from
/// the tool state's metadata as the live events give it; another tool's
/// row names none.
#[tokio::test]
async fn a_subagents_row_in_the_history_names_its_session() {
    let history = serde_json::json!([{
        "id": "msg_a1", "sessionID": SES, "type": "assistant", "time": { "created": 1 },
        "content": [
            { "type": "tool", "id": "call_sub", "name": "subagent",
              "state": { "status": "completed", "input": { "description": "review" },
                         "content": [{ "type": "text", "text": "done" }],
                         "metadata": { "sessionID": "ses_child" } } },
            { "type": "tool", "id": "call_bash", "name": "bash",
              "state": { "status": "completed", "input": { "command": "ls" }, "content": [],
                         "metadata": { "sessionID": "ses_other" } } }
        ]
    }]);
    with_worker(|s| s.history.push((SES.to_string(), history)), |r| async move {
        r.until("the history shows", |r| r.has_line("call_bash")).await;
        let row = |call: &str| r.lines().into_iter().find(|l| l.contains(call)).unwrap();
        assert!(row("call_sub").ends_with("\u{1f}review\u{1f}ses_child"), "{}", row("call_sub"));
        assert!(row("call_bash").ends_with("\u{1f}ls\u{1f}"), "{}", row("call_bash"));
    })
    .await;
}

/// What the worker remembers as the session to resume on the next start.
fn remembered_session() -> Option<String> {
    let home = std::env::var_os("HOME")?;
    std::fs::read_to_string(std::path::Path::new(&home).join(".local/share/harbour-opencode/last_session")).ok()
}

/// A subagent's session opened from its parent's row is shown like any
/// session, but the app keeps resuming the parent: the page that shows the
/// child is gone on the next start.
#[tokio::test]
async fn a_child_session_is_shown_but_not_remembered() {
    let history = serde_json::json!([{
        "id": "msg_c1", "sessionID": "ses_child", "type": "assistant", "time": { "created": 1 },
        "content": [{ "type": "text", "text": "the subagent's answer" }]
    }]);
    with_worker(|s| s.history.push(("ses_child".to_string(), history)), |r| async move {
        r.command(Cmd::Open { id: SES.into(), child: false });
        r.until("the session is remembered", |_| remembered_session().as_deref() == Some(SES)).await;
        r.command(Cmd::Open { id: "ses_child".into(), child: true });
        r.until("the child's history shows", |r| r.has_line("the subagent's answer")).await;
        assert_eq!(remembered_session().as_deref(), Some(SES));
    })
    .await;
}

/// A reconnect reloads the remembered session, the one under a subagent's
/// page, and QML then opens the page's session again. Whenever the reloaded
/// lines reach QML, the opened session's history replaces them.
#[tokio::test]
async fn an_opened_session_replaces_what_the_chat_showed() {
    let history = serde_json::json!([{
        "id": "msg_c1", "sessionID": "ses_child", "type": "assistant", "time": { "created": 1 },
        "content": [{ "type": "text", "text": "the subagent's answer" }]
    }]);
    with_worker(|s| s.history.push(("ses_child".to_string(), history)), |r| async move {
        r.command(Cmd::Open { id: "ses_child".into(), child: true });
        r.until("the child's history shows", |r| r.has_line("the subagent's answer")).await;
        let lines = r.lines();
        let clear = lines.iter().rposition(|l| l == CLEAR_FEED_TAG).expect("the feed is cleared");
        assert!(clear < position(&lines, "the subagent's answer"), "{lines:?}");
    })
    .await;
}

/// The subagent's session is shown read-only: a prompt that reaches the
/// worker anyway (dictation on the cover, say) is refused with an error
/// line, not sent to the subagent. Back on the parent, sending works again.
#[tokio::test]
async fn a_prompt_is_refused_while_a_child_is_shown() {
    with_worker(|_| {}, |r| async move {
        r.command(Cmd::Open { id: "ses_child".into(), child: true });
        r.prompt("meant for the parent");
        r.until("the refusal shows", |r| r.has_line("Prompt error")).await;
        assert!(r.server.lock().unwrap().prompts.is_empty());
        let draft = format!("{RESTORE_DRAFT_TAG}meant for the parent");
        assert!(r.lines().contains(&draft), "its text goes back to the chat's field: {:?}", r.lines());
        r.command(Cmd::Open { id: SES.into(), child: false });
        r.prompt("hello");
        r.until("the prompt is sent", |r| !r.server.lock().unwrap().prompts.is_empty()).await;
        assert_eq!(r.server.lock().unwrap().prompts, vec![(SES.to_string(), "hello".to_string())]);
    })
    .await;
}

/// Showing a subagent's session writes nothing to it: a session without a
/// model keeps none, where a session opened in the chat gets the default.
#[tokio::test]
async fn a_child_session_is_not_given_a_model() {
    with_worker(|s| s.default_model = Some(("prov".into(), "mod".into())), |r| async move {
        r.command(Cmd::Open { id: "ses_child".into(), child: true });
        r.command(Cmd::Open { id: "ses2".into(), child: false });
        r.until("the chat session gets the default", |r| r.calls().iter().any(|c| c == "set_model:ses2")).await;
        assert!(!r.calls().iter().any(|c| c == "set_model:ses_child"), "{:?}", r.calls());
    })
    .await;
}

/// QML reads the shown session's id to know which session a tapped row
/// belongs to, so the id names the new session before any of its history
/// shows, however slow the calls that follow the history are.
#[tokio::test]
async fn an_opened_session_is_named_before_its_history_shows() {
    let history = serde_json::json!([{
        "id": "msg_b1", "sessionID": "ses2", "type": "assistant", "time": { "created": 1 },
        "content": [{ "type": "text", "text": "ses2's answer" }]
    }]);
    with_worker(|s| { s.history.push(("ses2".to_string(), history)); s.slow_get_session = true; }, |r| async move {
        r.command(Cmd::Open { id: "ses2".into(), child: false });
        loop {
            let current = r.current.lock().unwrap().clone();
            if r.has_line("ses2's answer") {
                assert_eq!(current, "ses2", "the history shows under the previous session's id");
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

/// QML drops the chat on the clear and shows what follows it. Cleared while
/// the history is still being fetched, the chat would show empty in
/// between, so the clear comes with the history, in the same drain.
#[tokio::test]
async fn an_opened_session_replaces_the_chat_without_showing_it_empty() {
    let history = serde_json::json!([{
        "id": "msg_b1", "sessionID": "ses2", "type": "assistant", "time": { "created": 1 },
        "content": [{ "type": "text", "text": "ses2's answer" }]
    }]);
    with_worker(|s| { s.history.push(("ses2".to_string(), history)); s.slow_get_session = true; }, |r| async move {
        let clears = || r.lines().iter().filter(|l| *l == CLEAR_FEED_TAG).count();
        let before = clears();
        for child in [false, true] {
            r.command(Cmd::Open { id: "ses2".into(), child });
            // get_session answers after 500 ms: the history is not in yet.
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(clears(), before, "cleared before the history came: {:?}", r.lines());
            r.until("the history shows", |r| r.has_line("ses2's answer")).await;
            let lines = r.lines();
            let at = lines.iter().rposition(|l| l == CLEAR_FEED_TAG).expect("the chat is cleared");
            assert!(lines[at + 1].contains("ses2's answer"), "{lines:?}");
            r.pending.lock().unwrap().clear();
        }
    })
    .await;
}

/// QML plays the "agent finished" sound when the status goes from busy to
/// idle. Once the shown id names the opened session, the status must be
/// that session's: the previous one's, read under the new id, would turn a
/// switch between a working and an idle session into a finish.
#[tokio::test]
async fn an_opened_sessions_status_comes_with_its_id() {
    with_worker(|s| s.slow_get_session = true, |r| async move {
        r.started().await;
        r.busy().await;
        for (id, child, want) in [("ses_child", true, STATUS_IDLE), (SES, false, STATUS_BUSY)] {
            r.command(Cmd::Open { id: id.into(), child });
            loop {
                let current = r.current.lock().unwrap().clone();
                let status = r.status();
                if current == id {
                    assert_eq!(status, want, "{id} is shown with the other session's status");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    })
    .await;
}

/// The server stores a running subagent call without the session it runs
/// in: only the live progress names it. A chat reloaded while the subagent
/// still works (a swipe back from its page) keeps the row's way in, from
/// what the live progress said.
#[tokio::test]
async fn a_running_subagents_row_keeps_its_session_over_a_reload() {
    let history = serde_json::json!([{
        "id": "msg_a1", "sessionID": SES, "type": "assistant", "time": { "created": 1 },
        "content": [
            { "type": "tool", "id": "call_sub", "name": "subagent",
              "state": { "status": "running", "input": { "description": "review" }, "metadata": {} } }
        ]
    }]);
    with_worker(|s| s.history.push((SES.to_string(), history)), |r| async move {
        let call = |extra: serde_json::Value| {
            let mut v = serde_json::json!({ "sessionID": SES, "assistantMessageID": "msg_a1", "id": "call_sub" });
            for (key, value) in extra.as_object().unwrap() {
                v[key] = value.clone();
            }
            v
        };
        r.send(v2keys::TOOL_INPUT_STARTED, call(serde_json::json!({ "name": "subagent" })));
        r.send(v2keys::TOOL_PROGRESS, call(serde_json::json!({ "metadata": { "sessionID": "ses_child", "status": "running" } })));
        r.until("the progress names the session", |r| r.has_line("\u{1f}ses_child")).await;
        let before = r.lines().len();
        r.command(Cmd::Open { id: SES.into(), child: false });
        r.until("the chat is reloaded", |r| r.lines()[before..].iter().any(|l| l.contains("call_sub"))).await;
        let row = r.lines()[before..].iter().find(|l| l.contains("call_sub")).unwrap().clone();
        assert!(row.ends_with("\u{1f}review\u{1f}ses_child"), "{row}");
    })
    .await;
}

/// A subagent call the history stores as running, as `SES` holds it.
fn running_subagent_history() -> serde_json::Value {
    serde_json::json!([{
        "id": "msg_a1", "sessionID": SES, "type": "assistant", "time": { "created": 1 },
        "content": [
            { "type": "tool", "id": "call_sub", "name": "subagent",
              "state": { "status": "running", "input": { "description": "review" }, "metadata": {} } }
        ]
    }])
}

fn on_call_sub(extra: serde_json::Value) -> serde_json::Value {
    let mut v = serde_json::json!({ "sessionID": SES, "assistantMessageID": "msg_a1", "id": "call_sub" });
    for (key, value) in extra.as_object().unwrap() {
        v[key] = value.clone();
    }
    v
}

/// A call that runs while its chat is (re)loaded, as after a swipe back
/// from the subagent's page, is known from the history: its end updates the
/// row, which would otherwise spin on.
#[tokio::test]
async fn a_call_running_in_the_loaded_history_shows_its_end() {
    with_worker(|s| s.history.push((SES.to_string(), running_subagent_history())), |r| async move {
        r.until("the history shows", |r| r.has_line("call_sub")).await;
        r.send(v2keys::TOOL_SUCCESS, on_call_sub(serde_json::json!({
            "content": [{ "type": "text", "text": "done" }],
            "metadata": { "sessionID": "ses_child", "status": "completed" } })));
        r.until("the row shows the end", |r| {
            r.has_line("call_sub\u{1f}subagent\u{1f}completed\u{1f}review\u{1f}ses_child")
        })
        .await;
    })
    .await;
}

/// The progress that names a subagent's session comes once, as the
/// subagent starts. A chat loaded before it gets the way in from it.
#[tokio::test]
async fn a_subagent_started_after_its_chat_loaded_can_be_opened() {
    with_worker(|s| s.history.push((SES.to_string(), running_subagent_history())), |r| async move {
        r.until("the history shows", |r| r.has_line("call_sub")).await;
        r.send(v2keys::TOOL_PROGRESS, on_call_sub(serde_json::json!({
            "metadata": { "sessionID": "ses_child", "status": "running" } })));
        r.until("the row can open the subagent", |r| r.has_line("\u{1f}review\u{1f}ses_child")).await;
    })
    .await;
}

/// A subagent that starts while its parent's chat is not shown can be
/// opened from the parent's row once the parent is shown.
#[tokio::test]
async fn a_subagent_started_while_another_chat_is_shown_can_be_opened() {
    with_worker(|s| s.history.push((SES.to_string(), running_subagent_history())), |r| async move {
        r.command(Cmd::Open { id: "ses2".into(), child: false });
        r.until("the other chat is shown", |r| *r.current.lock().unwrap() == "ses2").await;
        r.send(v2keys::TOOL_PROGRESS, on_call_sub(serde_json::json!({
            "metadata": { "sessionID": "ses_child", "status": "running" } })));
        let before = r.lines().len();
        r.command(Cmd::Open { id: SES.into(), child: false });
        r.until("the parent is reloaded", |r| r.lines()[before..].iter().any(|l| l.contains("call_sub"))).await;
        let row = r.lines()[before..].iter().find(|l| l.contains("call_sub")).unwrap().clone();
        assert!(row.ends_with("\u{1f}review\u{1f}ses_child"), "{row}");
    })
    .await;
}

/// Call ids are the model provider's, and another session's call may have
/// the same one: a row leads only to the subagent its own session started.
#[tokio::test]
async fn a_row_does_not_lead_to_another_sessions_subagent() {
    with_worker(|s| s.history.push((SES.to_string(), running_subagent_history())), |r| async move {
        r.send(v2keys::TOOL_PROGRESS, on_call_sub(serde_json::json!({
            "sessionID": "ses2", "metadata": { "sessionID": "ses_theirs", "status": "running" } })));
        r.send(v2keys::TOOL_PROGRESS, on_call_sub(serde_json::json!({
            "metadata": { "sessionID": "ses_child", "status": "running" } })));
        r.send(v2keys::TOOL_PROGRESS, on_call_sub(serde_json::json!({
            "sessionID": "ses3", "metadata": { "sessionID": "ses_theirs", "status": "running" } })));
        r.until("the row can open the subagent", |r| r.has_line("\u{1f}review\u{1f}ses_child")).await;
        let before = r.lines().len();
        r.command(Cmd::Open { id: SES.into(), child: false });
        r.until("the chat is reloaded", |r| r.lines()[before..].iter().any(|l| l.contains("call_sub"))).await;
        let row = r.lines()[before..].iter().find(|l| l.contains("call_sub")).unwrap().clone();
        assert!(row.ends_with("\u{1f}review\u{1f}ses_child"), "{row}");
    })
    .await;
}

/// With answers read aloud, a subagent's are not: its page is for reading
/// along. Those of the user's own chat are, after it too.
#[tokio::test]
async fn a_subagents_answers_are_not_read_aloud() {
    // No voice model is chosen, so reading aloud shows this line instead.
    let spoken = |r: &Rig| r.lines().iter().filter(|l| l.contains(K_TTS_NO_MODEL_SELECTED)).count();
    with_worker(|_| {}, |r| async move {
        *r.voice.tts_mode.lock().unwrap() = TtsMode::Auto;
        let answer = |session: &str, message: &str, text: &str| {
            let on = |extra: serde_json::Value| {
                let mut v = serde_json::json!({ "sessionID": session, "assistantMessageID": message, "ordinal": 0 });
                for (key, value) in extra.as_object().unwrap() {
                    v[key] = value.clone();
                }
                v
            };
            r.send(v2keys::STEP_STARTED, on(serde_json::json!({})));
            r.send(v2keys::TEXT_STARTED, on(serde_json::json!({})));
            r.send(v2keys::TEXT_DELTA, on(serde_json::json!({ "delta": text })));
            r.send(v2keys::TEXT_ENDED, on(serde_json::json!({ "text": text })));
            r.send(v2keys::EXECUTION_SUCCEEDED, serde_json::json!({ "sessionID": session }));
        };
        r.command(Cmd::Open { id: "ses_child".into(), child: true });
        r.until("the child is shown", |r| *r.current.lock().unwrap() == "ses_child").await;
        answer("ses_child", "msg_c", "the subagent's answer");
        r.until("the subagent's answer shows", |r| r.has_line("the subagent's answer")).await;
        r.command(Cmd::Open { id: SES.into(), child: false });
        r.until("the chat is shown", |r| *r.current.lock().unwrap() == SES).await;
        assert_eq!(spoken(&r), 0, "{:?}", r.lines());
        answer(SES, "msg_p", "the chat's answer");
        r.until("the chat's answer is read aloud", |r| spoken(r) > 0).await;
    })
    .await;
}

/// A subagent's page opened while its answer streams shows that answer:
/// the step and the block started before the page was shown, so only what
/// comes after shows live, and the block's end shows all of it.
#[tokio::test]
async fn a_session_opened_mid_answer_shows_the_rest_of_it() {
    with_worker(|_| {}, |r| async move {
        let on = |extra: serde_json::Value| {
            let mut v = serde_json::json!({ "sessionID": "ses_child", "assistantMessageID": "msg_c", "ordinal": 0 });
            for (key, value) in extra.as_object().unwrap() {
                v[key] = value.clone();
            }
            v
        };
        r.send(v2keys::STEP_STARTED, on(serde_json::json!({})));
        r.send(v2keys::TEXT_STARTED, on(serde_json::json!({})));
        r.send(v2keys::REASONING_STARTED, on(serde_json::json!({})));
        r.command(Cmd::Open { id: "ses_child".into(), child: true });
        r.until("the child is shown", |r| *r.current.lock().unwrap() == "ses_child").await;
        r.send(v2keys::REASONING_DELTA, on(serde_json::json!({ "delta": "thinking it over" })));
        r.send(v2keys::REASONING_ENDED, on(serde_json::json!({ "text": "the whole thought" })));
        r.send(v2keys::TEXT_DELTA, on(serde_json::json!({ "delta": "so far" })));
        r.until("the answer streams", |r| r.has_line("so far")).await;
        r.send(v2keys::TEXT_ENDED, on(serde_json::json!({ "text": "the whole answer, so far and on" })));
        r.until("the answer ends", |r| r.has_line("the whole answer, so far and on")).await;
        r.until("the thought ends", |r| r.has_line("the whole thought")).await;
    })
    .await;
}

/// A subagent's page opened while a block runs shows what the block wrote
/// before the page was opened, at once, and the rest joins it.
#[tokio::test]
async fn a_session_opened_mid_block_shows_what_the_block_wrote_before() {
    with_worker(|_| {}, |r| async move {
        let on = |extra: serde_json::Value| {
            let mut v = serde_json::json!({ "sessionID": "ses_child", "assistantMessageID": "msg_c", "ordinal": 0 });
            for (key, value) in extra.as_object().unwrap() {
                v[key] = value.clone();
            }
            v
        };
        r.send(v2keys::STEP_STARTED, on(serde_json::json!({})));
        r.send(v2keys::REASONING_STARTED, on(serde_json::json!({})));
        r.send(v2keys::REASONING_DELTA, on(serde_json::json!({ "delta": "thought before the open" })));
        r.send(v2keys::TEXT_STARTED, on(serde_json::json!({})));
        r.send(v2keys::TEXT_DELTA, on(serde_json::json!({ "delta": "written before the open" })));
        r.command(Cmd::Open { id: "ses_child".into(), child: true });
        r.until("the thought so far shows", |r| r.has_line("[[thinklive]]thought before the open")).await;
        r.until("the answer so far shows", |r| r.has_line("[[answerlive]]written before the open")).await;
        r.send(v2keys::TEXT_DELTA, on(serde_json::json!({ "delta": ", and after" })));
        r.until("the rest joins it", |r| r.has_line("written before the open, and after")).await;
    })
    .await;
}

/// A block that ends while the opened session's history is fetched is in
/// that history, and its last events come after it: the chat shows it once,
/// from the history, through the turn's end.
#[tokio::test]
async fn a_block_that_ends_during_the_open_shows_once() {
    let history = serde_json::json!([{
        "id": "msg_c", "sessionID": "ses_child", "type": "assistant", "time": { "created": 1 },
        "content": [
            { "type": "reasoning", "text": "the whole thought", "time": { "created": 1, "completed": 2 } },
            { "type": "text", "text": "the whole answer" }
        ]
    }]);
    with_worker(|s| s.history.push(("ses_child".to_string(), history)), |r| async move {
        let on = |extra: serde_json::Value| {
            let mut v = serde_json::json!({ "sessionID": "ses_child", "assistantMessageID": "msg_c", "ordinal": 0 });
            for (key, value) in extra.as_object().unwrap() {
                v[key] = value.clone();
            }
            v
        };
        r.send(v2keys::STEP_STARTED, on(serde_json::json!({})));
        r.send(v2keys::REASONING_STARTED, on(serde_json::json!({})));
        r.send(v2keys::REASONING_DELTA, on(serde_json::json!({ "delta": "the whole" })));
        r.send(v2keys::TEXT_STARTED, on(serde_json::json!({})));
        r.send(v2keys::TEXT_DELTA, on(serde_json::json!({ "delta": "the whole" })));
        r.command(Cmd::Open { id: "ses_child".into(), child: true });
        r.until("the history shows", |r| r.has_line("the whole answer")).await;
        r.send(v2keys::REASONING_DELTA, on(serde_json::json!({ "delta": " thought" })));
        r.send(v2keys::REASONING_ENDED, on(serde_json::json!({ "text": "the whole thought" })));
        r.send(v2keys::TEXT_DELTA, on(serde_json::json!({ "delta": " answer" })));
        r.send(v2keys::TEXT_ENDED, on(serde_json::json!({ "text": "the whole answer" })));
        r.send(v2keys::EXECUTION_SUCCEEDED, serde_json::json!({ "sessionID": "ses_child" }));
        // Events are handled in order: once this row shows, so has the rest.
        r.send(v2keys::TOOL_INPUT_STARTED, serde_json::json!({
            "sessionID": "ses_child", "assistantMessageID": "msg_d", "id": "call_after", "name": "bash" }));
        r.until("the later row shows", |r| r.has_line("call_after")).await;
        let lines = r.lines();
        let shown = &lines[lines.iter().rposition(|l| l == CLEAR_FEED_TAG).unwrap()..];
        let count = |needle: &str| shown.iter().filter(|l| l.contains(needle)).count();
        assert_eq!(count("the whole answer"), 1, "{shown:?}");
        assert_eq!(count("the whole thought"), 1, "{shown:?}");
        assert_eq!(count(":msg_c:0"), 0, "a live line for an ended block: {shown:?}");
    })
    .await;
}

/// The same for the session resumed at the start: the events of a block
/// that ended while its history was fetched add nothing to the chat.
#[tokio::test]
async fn a_block_that_ends_during_the_resume_shows_once() {
    let history = serde_json::json!([{
        "id": "msg_r", "sessionID": SES, "type": "assistant", "time": { "created": 1 },
        "content": [{ "type": "text", "text": "the whole answer" }]
    }]);
    with_worker(|s| s.history.push((SES.to_string(), history)), |r| async move {
        let on = |extra: (&str, &str)| {
            let mut v = serde_json::json!({ "sessionID": SES, "assistantMessageID": "msg_r", "ordinal": 0 });
            v[extra.0] = extra.1.into();
            v
        };
        r.send(v2keys::TEXT_DELTA, on(("delta", " answer")));
        r.send(v2keys::TEXT_ENDED, on(("text", "the whole answer")));
        r.send(v2keys::EXECUTION_SUCCEEDED, serde_json::json!({ "sessionID": SES }));
        // Events are handled in order: once this row shows, so has the rest.
        r.send(v2keys::TOOL_INPUT_STARTED, serde_json::json!({
            "sessionID": SES, "assistantMessageID": "msg_d", "id": "call_after", "name": "bash" }));
        r.until("the later row shows", |r| r.has_line("call_after")).await;
        let answers = r.lines().iter().filter(|l| l.contains("answer")).count();
        assert_eq!(answers, 1, "{:?}", r.lines());
    })
    .await;
}
