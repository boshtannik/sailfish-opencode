use std::cell::RefCell;
use std::ffi::CStr;
use std::io::Write as _;
use std::sync::{mpsc, Arc};

use qmetaobject::{qml_register_type, QObjectPinned};
use sailors::sailfishapp::QmlApp;
use tokio::sync::Mutex;

use opencode_client::bridge::app::AppBridge;
use opencode_client::bridge::markdown::MarkdownBridge;
use opencode_client::event;
use opencode_client::markers;
use opencode_client::server;
use opencode_client::settings::Settings;
use opencode_client::voice;
use opencode_client::worker::{run_worker, set_server_status};

/// The only QML file of the application (located in /usr/share/harbour-opencode/qml).
const MAIN_QML: &str = "qml/harbour-opencode.qml";
/// Application name: determines both the data directory `SailfishApp::pathTo` and argv[0].
const APP_NAME: &str = "harbour-opencode";

/// Logger writes both to stderr and to `~/.cache/harbour-opencode/app.log`
/// (when running via booster, stdout is inherited and lost).
struct Tee(std::fs::File);

impl std::io::Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(buf);
        self.0.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        let _ = std::io::stderr().flush();
        self.0.flush()
    }
}

/// Initialize logging: `RUST_LOG` (default `warn`) + file in the application cache.
fn init_logging() {
    // Default `warn`: `info` logged every SSE event (~1 s) and grew app.log
    // tens of MB. Set `RUST_LOG=info` / `debug` for verbose troubleshooting.
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"));
    if let Some(home) = std::env::var_os("HOME") {
        let dir = std::path::PathBuf::from(home).join(".cache/harbour-opencode");
        let _ = std::fs::create_dir_all(&dir);
        install_panic_log(&dir);
        let path = dir.join("app.log");
        // Rotate: keep the previous run, start a fresh file (bounds growth).
        if path.exists() {
            let _ = std::fs::rename(&path, dir.join("app.log.1"));
        }
        if let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            builder.target(env_logger::Target::Pipe(Box::new(Tee(file))));
        }
    }
    let _ = builder.try_init();
    log::info!(
        "--- harbour-opencode starting (pid={}) ---",
        std::process::id()
    );
}

/// Routed to the file — the launcher does not capture the app's stderr, so a
/// panic from the icon launch would otherwise be lost. Writes the payload and
/// a symbolicated backtrace to `panic.log` in the app cache.
fn install_panic_log(dir: &std::path::Path) {
    let path = dir.join("panic.log");
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        let msg = format!(
            "\n[{} PANIC] thread={:?}\n{}\n{}",
            humantime_since_epoch(),
            std::thread::current().id(),
            info,
            bt
        );
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = f.write_all(msg.as_bytes());
            let _ = f.flush();
        }
        // If the app was started from a terminal, keep the visible output too.
        let _ = std::io::stderr().write_all(msg.as_bytes());
    }));
}

fn humantime_since_epoch() -> String {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => format!("{}s", d.as_secs()),
        Err(e) => format!("{e:?}"),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    init_logging();
    // Do not force-create opencode.jsonc with {"permission":{"*":"ask"}} on first
    // run: that made the agent ask for every action and annoyed users. If the
    // user wants strict permissions they can create the config themselves; the
    // server's defaults remain.
    // Drop leftover temp files from a previous run (old /tmp WAVs, half-written
    // TTS cache entries) so they don't accumulate.
    voice::cleanup_tmp();

    // QML ←→ Rust bridge (created before Qt to pass queues to the worker).
    qml_register_type::<AppBridge>(
        CStr::from_bytes_with_nul(b"OpenCodeClient\0")?,
        1,
        0,
        CStr::from_bytes_with_nul(b"AppBridge\0")?,
    );
    let bridge = RefCell::new(AppBridge::default());
    let bridge_pinned = unsafe { QObjectPinned::new(&bridge) };
    let (pending, prompts) = bridge_pinned.borrow().queues();
    let status = bridge_pinned.borrow().status_handle();
    let sessions = bridge_pinned.borrow().sessions_handle();
    let commands = bridge_pinned.borrow().commands_handle();
    let current_session = bridge_pinned.borrow().current_session_handle();
    let compacting = bridge_pinned.borrow().compacting_handle();
    let nav = bridge_pinned.borrow().nav_handle();
    if let Ok(mut n) = nav.lock() {
        *n = -1;
    }
    let todos = bridge_pinned.borrow().todo_handle();
    let models = bridge_pinned.borrow().models_handle();
    let sounds = bridge_pinned.borrow().sounds_handle();
    let voice = voice::VoiceState::with_status(bridge_pinned.borrow().voice_status_handle());
    let tools = bridge_pinned.borrow().tools_handle();
    let permissions = bridge_pinned.borrow().permissions_handle();
    let permission_error = bridge_pinned.borrow().permission_error_handle();
    let saved_permissions = bridge_pinned.borrow().saved_permissions_handle();
    let forms = bridge_pinned.borrow().forms_handle();
    let inbox = bridge_pinned.borrow().inbox_handle();
    let settings = bridge_pinned.borrow().settings_handle();
    let console_login = bridge_pinned.borrow().console_login_handle();
    bridge_pinned
        .borrow()
        .set_status_shared(markers::STATUS_CONNECTING);

    let dispatcher: event::dispatcher::SharedState = Arc::new(Mutex::new(Default::default()));

    let (url_tx, _url_rx) = mpsc::channel::<Option<String>>();
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let env_base = std::env::var("OPENCODE_SERVER_URL").ok();
    let env_auth = std::env::var("OPENCODE_SERVER_PASSWORD").ok().map(|pw| {
        let user =
            std::env::var("OPENCODE_SERVER_USERNAME").unwrap_or_else(|_| "opencode".to_string());
        (user, pw)
    });

    // Async stack (SSE, HTTP, model downloads) runs in a separate std thread:
    // QML must stay on the main thread; the tokio runtime runs off the main thread.
    let worker_status = status.clone();
    let worker_sessions = sessions.clone();
    let worker_commands = commands.clone();
    let worker_current = current_session.clone();
    let worker_compacting = compacting.clone();
    let worker_nav = nav.clone();
    let worker_todos = todos.clone();
    let worker_models = models.clone();
    let worker_sounds = sounds.clone();
    let worker_voice = voice.clone();
    let worker_tools = tools.clone();
    let worker_permissions = permissions.clone();
    let worker_permission_error = permission_error.clone();
    let worker_saved_permissions = saved_permissions.clone();
    let worker_forms = forms.clone();
    let worker_inbox = inbox.clone();
    let worker_url_tx = url_tx.clone();
    let worker_dispatcher = dispatcher.clone();
    let worker_base = env_base.clone();
    let worker_auth = env_auth.clone();
    let worker_stop_rx = stop_rx;
    let worker_settings = settings.clone();
    let worker = std::thread::Builder::new()
        .name("opencode-worker".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(async move {
                let st = Settings::load();
                let cwd = std::path::PathBuf::from(&st.workdir);
                if let Err(e) = std::fs::create_dir_all(&cwd) {
                    log::warn!("failed to create workdir {cwd:?}: {e}");
                }
                let guard = server::ServerGuard::start(server::ServerConfig {
                    cwd: Some(cwd),
                    ..Default::default()
                })
                .await;
                // Auth for the connection the worker will use. Our own server
                // (2.1.x) prints a Basic-auth password on startup → take it
                // from the guard; the env auth only matters for a pre-existing
                // external server (`base` from the environment).
                let mut worker_auth = worker_auth;
                let base = match &guard {
                    Ok(g) => {
                        log::info!("opencode serve started: {}", g.base_url());
                        if worker_base.is_none() {
                            worker_auth = g.auth.clone();
                        }
                        Some(worker_base.unwrap_or_else(|| g.base_url().to_string()))
                    }
                    Err(e) => {
                        log::error!("failed to start opencode serve: {e}");
                        worker_base
                    }
                };
                let _ = worker_url_tx.send(base.clone());
                match base {
                    Some(base) => {
                        run_worker(
                            base,
                            worker_auth,
                            worker_dispatcher,
                            pending,
                            prompts,
                            worker_status,
                            worker_sessions,
                            worker_commands,
                            worker_current,
                            worker_compacting,
                            worker_nav,
                            worker_todos,
                            worker_models,
                            worker_sounds,
                            worker_voice,
                            worker_tools,
                            worker_permissions,
                            worker_permission_error,
                            worker_saved_permissions,
                            worker_forms,
                            worker_inbox,
                            worker_settings,
                            console_login,
                            worker_stop_rx,
                        )
                        .await
                    }
                    None => {
                        set_server_status(&worker_status, &markers::ServerConnectionStatus::Error)
                    }
                }
                // Guard drop happens here: after the stop signal.
                drop(guard);
            });
        })
        .expect("spawn worker");

    // The window is shown immediately: the worker sets the live status
    // ("connecting" → "idle"/"error") once `opencode serve` is ready, so a slow
    // cold start no longer blocks the UI or flashes a false "error" badge.

    // Declared before `app`, so it is dropped after the QML engine that
    // holds it (locals drop in reverse order).
    let markdown = RefCell::new(MarkdownBridge::default());
    // QML runs on the main thread; exec() blocks until the window is closed.
    let mut app = QmlApp::application(APP_NAME.to_string());
    // Native Qt i18n: load translation (harbour-opencode-ru.qm, etc.) according to system locale.
    match app.install_default_translator() {
        Ok(()) => log::info!("translation loaded"),
        Err(e) => log::warn!("translation not loaded: {e}"),
    }
    app.set_object_property("bridge".into(), bridge_pinned);
    app.set_object_property("markdown".into(), unsafe { QObjectPinned::new(&markdown) });
    app.set_source(QmlApp::path_to(MAIN_QML.into()));
    app.show_full_screen();
    app.exec();

    log::info!("QML closed, exiting");

    // Give the worker time to exit the SSE loop and drop ServerGuard
    // (to kill serve), otherwise the process will exit without Drop and serve may be orphaned.
    let _ = stop_tx.send(true);
    let _ = worker.join();
    log::info!("worker stopped, opencode serve released");
    Ok(())
}
