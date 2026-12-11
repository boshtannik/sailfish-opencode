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
use opencode_client::markers::{
    INBOX_STATE_FAILED, INBOX_STATE_PAUSED, INBOX_STATE_PENDING, MSG_ID_OPEN, RESTORE_DRAFT_TAG, STATUS_BUSY, STATUS_IDLE,
    STATUS_RETRY_PREFIX, TAG_CLOSE, USER_PREFIX,
};
use opencode_client::types::v2::form::FormInfo;
use opencode_client::types::v2::integration::{Attempt, AttemptStatus};
use opencode_client::types::v2::keys as v2keys;
use opencode_client::types::v2::permission::{PermissionReplyKind, PermissionRequest, SavedPermission};
use opencode_client::types::v2::{Delivery, EventEnvelope, InboxItem};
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
        async move { Ok(serde_json::json!({ "id": id })) }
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
    fn set_model(&self, _s: &str, _p: &str, _m: &str, _v: Option<&str>) -> impl Future<Output = Result<(), String>> + Send {
        async { Err(UNSCRIPTED.to_string()) }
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
        async { Ok(Vec::new()) }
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
    };
    let worker = run_stream(
        fake,
        Arc::new(Mutex::new(DispatcherState::default())),
        rig.pending.clone(),
        rig.prompts.clone(),
        rig.status.clone(),
        s(),
        rig.commands.clone(),
        s(),
        Arc::new(StdMutex::new(false)),
        Arc::new(StdMutex::new(0)),
        s(),
        s(),
        s(),
        opencode_client::voice::VoiceState::with_status(s()),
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
            c.push(Cmd::Open { id: "ses2".into() }.to_value().to_string());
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

/// A call that runs while its chat is (re)loaded, as after a switch to
/// another chat and back, is known from the history: its end updates the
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
