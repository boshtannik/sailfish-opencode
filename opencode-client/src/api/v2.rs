//! v2 protocol adapter (opencode 2.x).
//!
//! The client's server protocol: session CRUD, prompt, history and the
//! event-stream boundary (see `vault/План-v2.md` §8), all behind the
//! [`OpenCodeApi`] trait the worker stack is generic over.
//!
//! Endpoints follow `vault/Разведка-v2.md` §5. The v2 HTTP surface differs in
//! three ways this module already accounts for:
//!   * prefix `/api`;
//!   * response envelopes `{data: …}` / `{data, cursor}` / `{location, data}`;
//!   * `204 No Content` for mutations (rename/delete/revert/reply…).
//!
//! Type shape migration (message `type` union, `content[]`, compaction message,
//! forms) is step 4; until then read methods return the unwrapped `data` as
//! [`serde_json::Value`], so callers in `worker.rs` compile unchanged.

use std::future::Future;

use futures_util::Stream;
use reqwest::Client;

use crate::types::v2::form::FormInfo;
use crate::types::v2::permission::{PermissionReplyKind, PermissionRequest, SavedPermission};
use crate::types::v2::{Delivery, EventEnvelope, InboxItem};
use crate::types::v2::keys as k;

use super::api::{InboxUpdate, OpenCodeApi, PromptOptions};
use super::wire::{self, active_credential_providers, fold_models_into_providers, inbox_update_outcome, inbox_url, interrupt_url, parse_form_list, parse_inbox_list, parse_permission_list, parse_saved_permission_list, prompt_body, urlencode};

/// v2 protocol adapter. Cheap to clone (shared `reqwest` pool), so a
/// background task can hold a copy.
#[derive(Clone)]
pub struct V2Adapter {
    pub http: Client,
    pub base: String,
    pub auth: Option<(String, String)>,
    /// Working directory of the server the app runs in. The session list is
    /// limited to it: `GET /api/session` returns the sessions of EVERY
    /// directory in opencode's database, and a session of another (or deleted)
    /// directory answers 404 to prompt/model calls on this server.
    pub directory: Option<String>,
}

impl V2Adapter {
    pub fn new(base: String, auth: Option<(String, String)>) -> Self {
        Self {
            http: Client::new(),
            base,
            auth,
            directory: None,
        }
    }

    /// Limit the session list to `directory` (ignored when empty).
    pub fn with_directory(mut self, directory: String) -> Self {
        let d = directory.trim().trim_end_matches('/').to_string();
        self.directory = if d.is_empty() { None } else { Some(d) };
        self
    }

    fn authed(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.auth {
            Some((u, p)) => req.basic_auth(u, Some(p)),
            None => req,
        }
    }

    /// See [`wire::unwrap_data`].
    fn unwrap_data(v: serde_json::Value) -> serde_json::Value {
        wire::unwrap_data(v)
    }

    /// POST with no body, expecting `204 No Content`.
    async fn post_no_content(&self, url: &str) -> Result<(), String> {
        let resp = self
            .authed(self.http.post(url))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status()))
        }
    }

    /// GET /api/model → `{location, data:[Model.Info]}` (the server's model
    /// catalog for the current directory).
    async fn models(&self) -> Result<serde_json::Value, String> {
        let url = format!("{}/api/model", self.base);
        let resp = self
            .authed(self.http.get(&url))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json().await.map_err(|e| e.to_string())
    }

    /// GET a JSON endpoint (the envelope is unwrapped by the caller).
    async fn get_json(&self, url: &str) -> Result<serde_json::Value, String> {
        let resp = self
            .authed(self.http.get(url))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json().await.map_err(|e| e.to_string())
    }
}

impl OpenCodeApi for V2Adapter {
    /// GET /api/info — a bare `ServerInfo`, no envelope. Reachable means up.
    fn health(&self) -> impl Future<Output = Result<bool, String>> + Send {
        async move {
            let url = format!("{}/api/info", self.base);
            let resp = self
                .authed(self.http.get(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            Ok(resp.status().is_success())
        }
    }

    /// POST /api/location/reload — v2 has no `/global/dispose`; reloading the
    /// location makes the next request pick up freshly written credentials.
    fn global_dispose(&self) -> impl Future<Output = Result<(), String>> + Send {
        async move {
            self.post_no_content(&format!("{}/api/location/reload", self.base))
                .await
        }
    }

    /// POST /api/session `{title?}` → `{data: Session.Info}`.
    fn create_session(
        &self,
        title: Option<&str>,
    ) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async move {
            let url = format!("{}/api/session", self.base);
            let mut body = serde_json::Map::new();
            if let Some(t) = title {
                body.insert("title".into(), serde_json::Value::String(t.to_string()));
            }
            let resp = self
                .authed(self.http.post(&url).json(&body))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            Ok(Self::unwrap_data(v))
        }
    }

    /// GET /api/session → `{data: [Session.Info], cursor}`. Callers key into
    /// the array, so expose the plain array in place of the envelope.
    fn list_sessions(&self) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async move {
            let url = match &self.directory {
                Some(d) => format!("{}/api/session?directory={}", self.base, urlencode(d)),
                None => format!("{}/api/session", self.base),
            };
            let resp = self
                .authed(self.http.get(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            Ok(Self::unwrap_data(v))
        }
    }

    /// GET /api/session/active — `{data: {"ses…": {type:"running"}}}`. The
    /// server's own view of which sessions are draining; absent = inactive.
    fn active_sessions(&self) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async move {
            let url = format!("{}/api/session/active", self.base);
            let resp = self
                .authed(self.http.get(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            Ok(Self::unwrap_data(v))
        }
    }

    /// POST /api/integration/{id}/connect/oauth `{methodID}` → the attempt
    /// (`{location, data: {attemptID, url, instructions, mode, time}}`).
    fn integration_oauth_connect(
        &self,
        integration_id: &str,
        method_id: &str,
    ) -> impl Future<Output = Result<crate::types::v2::integration::Attempt, String>> + Send {
        async move {
            let url = format!("{}/api/integration/{}/connect/oauth", self.base, integration_id);
            let body = serde_json::json!({ k::METHOD_ID: method_id });
            let resp = self
                .authed(self.http.post(&url).json(&body))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status();
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            if !status.is_success() {
                return Err(format!("HTTP {status}: {v}"));
            }
            serde_json::from_value(Self::unwrap_data(v))
                .map_err(|e| format!("connect/oauth answer: {e}"))
        }
    }

    /// GET /api/integration/{id}/connect/oauth/{attemptID} → attempt status.
    fn integration_oauth_status(
        &self,
        integration_id: &str,
        attempt_id: &str,
    ) -> impl Future<Output = Result<crate::types::v2::integration::AttemptStatus, String>> + Send
    {
        async move {
            let url = format!(
                "{}/api/integration/{}/connect/oauth/{}",
                self.base, integration_id, attempt_id
            );
            let resp = self
                .authed(self.http.get(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status();
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            if !status.is_success() {
                return Err(format!("HTTP {status}: {v}"));
            }
            serde_json::from_value(Self::unwrap_data(v))
                .map_err(|e| format!("connect/oauth status: {e}"))
        }
    }

    /// POST …/{attemptID}/complete `{code: null}` → 204 (credential persisted).
    fn integration_oauth_complete(
        &self,
        integration_id: &str,
        attempt_id: &str,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async move {
            let url = format!(
                "{}/api/integration/{}/connect/oauth/{}/complete",
                self.base, integration_id, attempt_id
            );
            let body = serde_json::json!({ k::CODE: serde_json::Value::Null });
            let resp = self
                .authed(self.http.post(&url).json(&body))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            Ok(())
        }
    }

    /// DELETE …/{attemptID} → 204 (abandoned attempt).
    fn integration_oauth_cancel(
        &self,
        integration_id: &str,
        attempt_id: &str,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async move {
            let url = format!(
                "{}/api/integration/{}/connect/oauth/{}",
                self.base, integration_id, attempt_id
            );
            let resp = self
                .authed(self.http.delete(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            Ok(())
        }
    }

    /// PATCH /api/session/{id} `{title}` → 204.
    fn rename_session(        &self,
        session_id: &str,
        title: &str,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async move {
            let url = format!("{}/api/session/{}", self.base, session_id);
            let body = serde_json::json!({ k::TITLE: title });
            let resp = self
                .authed(self.http.patch(&url).json(&body))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok(())
            } else {
                Err(format!("HTTP {}", resp.status()))
            }
        }
    }

    /// DELETE /api/session/{id} → 204.
    fn delete_session(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async move {
            let url = format!("{}/api/session/{}", self.base, session_id);
            let resp = self
                .authed(self.http.delete(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok(())
            } else {
                Err(format!("HTTP {}", resp.status()))
            }
        }
    }

    /// GET /api/session/{id} → `{data: Session.Info}`.
    fn get_session(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async move {
            let url = format!("{}/api/session/{}", self.base, session_id);
            let resp = self
                .authed(self.http.get(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            Ok(Self::unwrap_data(v))
        }
    }

    /// POST /api/session/{id}/fork `{before?}` → `{data: Session.Info}`.
    fn fork_session(
        &self,
        session_id: &str,
        message_id: Option<&str>,
    ) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async move {
            let url = format!("{}/api/session/{}/fork", self.base, session_id);
            let mut body = serde_json::Map::new();
            if let Some(m) = message_id {
                body.insert(k::BEFORE.into(), serde_json::Value::String(m.to_string()));
            }
            let resp = self
                .authed(self.http.post(&url).json(&body))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            Ok(Self::unwrap_data(v))
        }
    }

    /// POST /api/session/{id}/revert/stage `{messageID}` → `{data: Session.Revert}`.
    fn revert_session(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async move {
            let url = format!("{}/api/session/{}/revert/stage", self.base, session_id);
            let body = serde_json::json!({ k::MESSAGE_ID: message_id });
            let resp = self
                .authed(self.http.post(&url).json(&body))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok(())
            } else {
                Err(format!("HTTP {}", resp.status()))
            }
        }
    }

    /// POST /api/session/{id}/revert/commit → 204.
    fn unrevert_session(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async move {
            self.post_no_content(&format!(
                "{}/api/session/{}/revert/commit",
                self.base, session_id
            ))
            .await
        }
    }

    /// POST /api/session/{id}/compact → `{data: Inbox.Compaction}`. The model
    /// is taken from the session in v2; the v1 provider/model args are ignored.
    fn summarize_session(
        &self,
        session_id: &str,
        _provider_id: &str,
        _model_id: &str,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async move {
            let url = format!("{}/api/session/{}/compact", self.base, session_id);
            let resp = self
                .authed(self.http.post(&url).json(&serde_json::json!({})))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok(())
            } else {
                Err(format!("HTTP {}", resp.status()))
            }
        }
    }

    /// Provider/model catalog, normalised to the v1 `{providers:[{id, name,
    /// models:{id:{name}}}]}` shape that `refresh_models` flattens for QML.
    ///
    /// v2 has no equivalent to v1's `/config/providers`: `/api/provider` needs a
    /// `location[directory]` query and only lists *configured* providers (empty
    /// on the bundled 1.19.0 → the model picker would be blank), while the
    /// catalog actually offered by the server is `GET /api/model`
    /// (`{location, data:[{id, providerID, name, …}]}`, verified live — see
    /// `vault/План-v2.md` §12.2). We therefore build the v1 shape from
    /// `/api/model`, synthesising a provider entry per `providerID` (the display
    /// name is the id — v2 does not expose a provider title we need here).
    fn providers(&self) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async move {
            let v = self.models().await?;
            Ok(fold_models_into_providers(&v))
        }
    }

    /// todo has no v2 HTTP route (see `vault/Разведка-v2.md` §5). Report an
    /// empty checklist instead of an error: the poll loop calls this often and
    /// an error would spam the log. Real handling is deferred to step 6.
    fn session_todo(
        &self,
        _session_id: &str,
    ) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async move { Ok(serde_json::Value::Array(Vec::new())) }
    }

    /// POST /api/session/{id}/model `{model: Model.Ref}` → 204. A ref without
    /// `variant` resets the session to the server's default variant
    /// (verified on 2.1.4), so the caller passes the one to keep.
    fn set_model(
        &self,
        session_id: &str,
        provider_id: &str,
        model_id: &str,
        variant: Option<&str>,
    ) -> impl Future<Output = Result<(), String>> + Send {
        let variant = variant.filter(|v| !v.is_empty()).map(str::to_string);
        async move {
            let url = format!("{}/api/session/{}/model", self.base, session_id);
            let mut model_ref = serde_json::json!({ k::PROVIDER_ID: provider_id, k::ID: model_id });
            if let Some(v) = variant {
                model_ref[k::VARIANT] = serde_json::Value::String(v);
            }
            let body = serde_json::json!({ k::MODEL: model_ref });
            let resp = self
                .authed(self.http.post(&url).json(&body))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok(())
            } else {
                Err(format!("HTTP {}", resp.status()))
            }
        }
    }

    /// GET /api/model/default → `{location, data: Model.Info}`; the model a
    /// fresh session uses. Used to bind a session that has no model yet so the
    /// picker has something to check.
    fn default_model(
        &self,
    ) -> impl Future<Output = Result<Option<(String, String)>, String>> + Send {
        async move {
            let url = format!("{}/api/model/default", self.base);
            let resp = self
                .authed(self.http.get(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            let d = &v["data"];
            let provider = d[k::PROVIDER_ID].as_str().unwrap_or("");
            let id = d[k::ID].as_str().unwrap_or("");
            if provider.is_empty() || id.is_empty() {
                return Ok(None);
            }
            Ok(Some((provider.to_string(), id.to_string())))
        }
    }

    /// POST /api/session/{id}/agent `{agent}` → 204.
    fn set_session_agent(
        &self,
        session_id: &str,
        agent: &str,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async move {
            let url = format!("{}/api/session/{}/agent", self.base, session_id);
            let body = serde_json::json!({ k::AGENT: agent });
            let resp = self
                .authed(self.http.post(&url).json(&body))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok(())
            } else {
                Err(format!("HTTP {}", resp.status()))
            }
        }
    }

    /// GET /api/session/{id}/message → `{data: [Message.Info], cursor}`. v2
    /// messages carry `content[]` instead of `parts` (type migration is step 4);
    /// the raw array is returned for now.
    fn session_messages(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<serde_json::Value, String>> + Send {
        async move {
            let url = format!("{}/api/session/{}/message", self.base, session_id);
            let resp = self
                .authed(self.http.get(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            Ok(Self::unwrap_data(v))
        }
    }

    /// POST /api/session/{id}/prompt `{text*, files?, agents?, id?, delivery?}`
    /// → `{data: Inbox.User}` (body: see [`prompt_body`]). v2 `agents` is an
    /// array of `Prompt.AgentAttachment` objects (`{name}`), not bare name
    /// strings — sending `["build"]` is rejected with 400. The response's `data.id` is
    /// the user-message ID the server assigned (same value it later stores as
    /// the user `MessageInfo.id`), so the caller gets revert/fork id without
    /// waiting for an SSE event.
    fn prompt_async(
        &self,
        session_id: &str,
        text: &str,
        files: &[String],
        agent: Option<String>,
        opts: &PromptOptions,
    ) -> impl Future<Output = Result<Option<String>, String>> + Send {
        let body = prompt_body(text, files, agent, opts);
        async move {
            let url = format!("{}/api/session/{}/prompt", self.base, session_id);
            let resp = self
                .authed(self.http.post(&url).json(&body))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            Ok(Self::unwrap_data(v)
                .get(k::ID)
                .and_then(|id| id.as_str())
                .map(str::to_string))
        }
    }

    /// POST /api/session/{id}/interrupt[?resume=true] → `{interrupted: bool}`.
    fn abort(&self, session_id: &str, resume: bool) -> impl Future<Output = Result<bool, String>> + Send {
        async move {
            let url = interrupt_url(&self.base, session_id, resume);
            let resp = self
                .authed(self.http.post(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            Ok(v.get(k::INTERRUPTED).and_then(|b| b.as_bool()).unwrap_or(false))
        }
    }

    /// GET /api/session/{id}/inbox → `{data: [Inbox.Info]}`.
    fn inbox(&self, session_id: &str) -> impl Future<Output = Result<Vec<InboxItem>, String>> + Send {
        async move {
            let url = inbox_url(&self.base, session_id, None);
            let resp = self
                .authed(self.http.get(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            parse_inbox_list(v)
        }
    }

    /// DELETE /api/session/{id}/inbox/{inboxID} → 204.
    fn cancel_inbox(&self, session_id: &str, inbox_id: &str) -> impl Future<Output = Result<(), String>> + Send {
        async move {
            let url = inbox_url(&self.base, session_id, Some(inbox_id));
            let resp = self
                .authed(self.http.delete(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            Ok(())
        }
    }

    /// PATCH /api/session/{id}/inbox/{inboxID} `{delivery}` → 204 | 409.
    fn update_inbox(
        &self,
        session_id: &str,
        inbox_id: &str,
        delivery: Delivery,
    ) -> impl Future<Output = Result<InboxUpdate, String>> + Send {
        async move {
            let url = inbox_url(&self.base, session_id, Some(inbox_id));
            let body = serde_json::json!({ k::DELIVERY: delivery });
            let resp = self
                .authed(self.http.patch(&url).json(&body))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            inbox_update_outcome(resp.status().as_u16())
        }
    }

    /// POST /api/session/{id}/permission/{reqID}/reply `{decision, message?}`
    /// → 204.
    ///
    /// `message` is the optional reason the server shows to the model (why a
    /// request was rejected).
    fn answer_permission(
        &self,
        session_id: &str,
        permission_id: &str,
        response: &PermissionReplyKind,
        message: Option<&str>,
    ) -> impl Future<Output = Result<bool, String>> + Send {
        async move {
            let url = format!(
                "{}/api/session/{}/permission/{}/reply",
                self.base, session_id, permission_id
            );
            let decision = match response {
                PermissionReplyKind::Once => k::DECISION_ONCE,
                PermissionReplyKind::Always => k::DECISION_ALWAYS,
                PermissionReplyKind::Reject => k::DECISION_REJECT,
            };
            let mut body = serde_json::json!({ k::DECISION: decision });
            if let Some(m) = message {
                if !m.is_empty() {
                    body[k::MESSAGE] = serde_json::Value::String(m.to_string());
                }
            }
            let resp = self
                .authed(self.http.post(&url).json(&body))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok(true)
            } else {
                Err(format!("HTTP {}", resp.status()))
            }
        }
    }

    /// GET /api/permission/request → `{location, data:[Permission.Request]}` —
    /// the pending permission requests of the server's location (all sessions).
    fn list_permissions(&self) -> impl Future<Output = Result<Option<Vec<PermissionRequest>>, String>> + Send {
        async move {
            let url = format!("{}/api/permission/request", self.base);
            match self.get_json(&url).await {
                Ok(v) => Ok(parse_permission_list(v)),
                Err(e) => Err(e),
            }
        }
    }

    /// GET /api/session/{sessionID}/permission → `{data:[Permission.Request]}`.
    fn list_session_permissions(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<Option<Vec<PermissionRequest>>, String>> + Send {
        async move {
            let url = format!("{}/api/session/{}/permission", self.base, session_id);
            match self.get_json(&url).await {
                Ok(v) => Ok(parse_permission_list(v)),
                Err(e) => Err(e),
            }
        }
    }

    /// GET /api/permission/saved → `{data:[PermissionSaved.Info]}` — the rules
    /// the server remembers ("always allow").
    fn list_saved_permissions(
        &self,
    ) -> impl Future<Output = Result<Option<Vec<SavedPermission>>, String>> + Send {
        async move {
            let url = format!("{}/api/permission/saved", self.base);
            match self.get_json(&url).await {
                Ok(v) => Ok(parse_saved_permission_list(v)),
                Err(e) => Err(e),
            }
        }
    }

    /// DELETE /api/permission/saved/{id} → 204 — revoke a stored rule.
    fn remove_saved_permission(&self, id: &str) -> impl Future<Output = Result<bool, String>> + Send {
        async move {
            let url = format!("{}/api/permission/saved/{}", self.base, id);
            let resp = self
                .authed(self.http.delete(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok(true)
            } else {
                Err(format!("HTTP {}", resp.status()))
            }
        }
    }

    /// POST /api/session/{sessionID}/form/{formID}/reply `{answer: {…}}` → 204.
    ///
    /// The route is session-scoped in opencode 2.1.4 (the form id alone is not
    /// enough): `GET /api/session/{sessionID}/form/{formID}/reply`.
    fn reply_form(
        &self,
        session_id: &str,
        form_id: &str,
        answer: serde_json::Value,
    ) -> impl Future<Output = Result<bool, String>> + Send {
        async move {
            let url = format!(
                "{}/api/session/{}/form/{}/reply",
                self.base, session_id, form_id
            );
            let body = serde_json::json!({ k::ANSWER: answer });
            let resp = self
                .authed(self.http.post(&url).json(&body))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok(true)
            } else {
                Err(format!("HTTP {}", resp.status()))
            }
        }
    }

    /// DELETE /api/session/{sessionID}/form/{formID}[?message=…] → 204.
    fn cancel_form(
        &self,
        session_id: &str,
        form_id: &str,
        message: Option<&str>,
    ) -> impl Future<Output = Result<bool, String>> + Send {
        async move {
            let mut url = format!("{}/api/session/{}/form/{}", self.base, session_id, form_id);
            if let Some(m) = message {
                url.push_str(&format!("?message={}", urlencode(m)));
            }
            let resp = self
                .authed(self.http.delete(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status().is_success() {
                Ok(true)
            } else {
                Err(format!("HTTP {}", resp.status()))
            }
        }
    }

    /// GET /api/form → `{location, data:[Form.Info]}` — the pending forms of
    /// the server's location (all sessions).
    fn list_forms(&self) -> impl Future<Output = Result<Option<Vec<FormInfo>>, String>> + Send {
        async move {
            let url = format!("{}/api/form", self.base);
            match self.get_json(&url).await {
                Ok(v) => Ok(parse_form_list(v)),
                Err(e) => Err(e),
            }
        }
    }

    /// GET /api/session/{sessionID}/form → `{data:[Form.Info]}`.
    fn list_session_forms(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<Option<Vec<FormInfo>>, String>> + Send {
        async move {
            let url = format!("{}/api/session/{}/form", self.base, session_id);
            match self.get_json(&url).await {
                Ok(v) => Ok(parse_form_list(v)),
                Err(e) => Err(e),
            }
        }
    }

    /// auth moved to credentials/integrations in v2 (see `vault/Разведка-v2.md`
    /// §5); the replacement is step 6 work.
    /// POST /api/integration/{id}/connect/key `{key}` → 204. The server
    /// persists the credential and the provider's models show up in
    /// `/api/model` right away (verified on 2.1.4 with `anthropic`).
    ///
    /// Right after `serve` starts the integrations are still loading and the
    /// route answers 404 `IntegrationNotFoundError` (seen on the phone), so a
    /// 404 is retried a few times before it is reported.
    fn set_api_key(
        &self,
        provider_id: &str,
        key: &str,
    ) -> impl Future<Output = Result<(), String>> + Send {
        async move {
            const ATTEMPTS: u32 = 6;
            const RETRY_DELAY_MS: u64 = 1_000;
            let url = format!(
                "{}/api/integration/{}/connect/key",
                self.base,
                urlencode(provider_id)
            );
            let body = serde_json::json!({ k::KEY: key });
            let mut attempt = 1;
            loop {
                let resp = self
                    .authed(self.http.post(&url).json(&body))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                let status = resp.status();
                if status.is_success() {
                    return Ok(());
                }
                if status == reqwest::StatusCode::NOT_FOUND && attempt < ATTEMPTS {
                    log::warn!(
                        "set_api_key: integration {provider_id:?} not loaded yet (attempt {attempt}/{ATTEMPTS}), retrying"
                    );
                    attempt += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(RETRY_DELAY_MS)).await;
                    continue;
                }
                let detail = resp.text().await.unwrap_or_default();
                return Err(if detail.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {detail}")
                });
            }
        }
    }

    /// GET /api/credential → `{data:[{id, integrationID, label, active}]}`.
    fn connected_providers(&self) -> impl Future<Output = Result<Vec<String>, String>> + Send {
        async move {
            let url = format!("{}/api/credential", self.base);
            let resp = self
                .authed(self.http.get(&url))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
            Ok(active_credential_providers(&v))
        }
    }

    /// Subscribe to `/api/event`, yielding [`EventEnvelope`] frames.
    fn event_stream(
        &self,
    ) -> impl Future<
        Output = Result<
            std::pin::Pin<
                Box<dyn Stream<Item = Result<EventEnvelope, String>> + Send>,
            >,
            String,
        >,
    > + Send {
        async move {
            let sse = crate::event::sse::SseClient::new(self.base.clone(), self.auth.clone());
            sse.stream().await
        }
    }
}
