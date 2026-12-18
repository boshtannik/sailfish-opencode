//! The v2 wire format: request bodies built and response payloads parsed,
//! without any HTTP. `V2Adapter` does the IO and uses these; they are kept
//! apart so they can be tested on their own.

use super::api::{InboxUpdate, PromptOptions};
use crate::types::v2::form::FormInfo;
use crate::types::v2::keys as k;
use crate::types::v2::permission::{PermissionRequest, SavedPermission};
use crate::types::v2::InboxItem;

/// Unwrap a `{data: T}` (or `{location, data}`) envelope into its `data`.
/// v2 wraps every payload; a bare value is returned as-is so the helper
/// stays usable for the handful of endpoints that answer unenveloped.
pub fn unwrap_data(mut v: serde_json::Value) -> serde_json::Value {
    if let Some(map) = v.as_object_mut() {
        if map.contains_key(k::DATA) {
            return map.remove(k::DATA).unwrap_or(serde_json::Value::Null);
        }
    }
    v
}

/// Parse a form list payload (`{data:[Form.Info]}`) into typed forms.
///
/// A malformed entry is skipped: one bad form must not hide the others.
/// `None` means the payload was not a list at all (the caller keeps the queue
/// as it is).
pub fn parse_form_list(v: serde_json::Value) -> Option<Vec<FormInfo>> {
    let data = unwrap_data(v);
    let arr = data.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        match serde_json::from_value::<FormInfo>(item.clone()) {
            Ok(f) => out.push(f),
            Err(e) => log::warn!("form: не удалось разобрать форму: {e}"),
        }
    }
    Some(out)
}

/// Parse a permission list (`{data:[Permission.Request]}`).
pub fn parse_permission_list(v: serde_json::Value) -> Option<Vec<PermissionRequest>> {
    let data = unwrap_data(v);
    let arr = data.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        match serde_json::from_value::<PermissionRequest>(item.clone()) {
            Ok(p) => out.push(p),
            Err(e) => log::warn!("permission: не удалось разобрать запрос: {e}"),
        }
    }
    Some(out)
}

/// Parse the saved ("always allow") rules (`{data:[PermissionSaved.Info]}`).
pub fn parse_saved_permission_list(v: serde_json::Value) -> Option<Vec<SavedPermission>> {
    let data = unwrap_data(v);
    let arr = data.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        match serde_json::from_value::<SavedPermission>(item.clone()) {
            Ok(p) => out.push(p),
            Err(e) => log::warn!("permission: не удалось разобрать сохранённое правило: {e}"),
        }
    }
    Some(out)
}

/// Provider ids with an active credential, from a `/api/credential` response
/// (`{data:[{integrationID, active}]}`), deduplicated in first-seen order.
/// Free so it can be unit-tested without an HTTP server.
pub fn active_credential_providers(v: &serde_json::Value) -> Vec<String> {
    let empty = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for c in v[k::DATA].as_array().unwrap_or(&empty) {
        if !c[k::ACTIVE].as_bool().unwrap_or(false) {
            continue;
        }
        if let Some(id) = c[k::INTEGRATION_ID].as_str() {
            if !id.is_empty() && !out.iter().any(|o| o == id) {
                out.push(id.to_string());
            }
        }
    }
    out
}

/// Percent-encode a URL component (the form cancel reason, a provider id).
pub fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Parse `GET …/inbox` (`{data: [Inbox.Info]}`). An item of an unknown shape
/// is logged and skipped, so one new item type cannot hide the others.
pub fn parse_inbox_list(v: serde_json::Value) -> Result<Vec<InboxItem>, String> {
    let data = unwrap_data(v);
    let arr = data.as_array().ok_or_else(|| format!("inbox: not a list: {data}"))?;
    Ok(arr
        .iter()
        .filter_map(|item| match serde_json::from_value::<InboxItem>(item.clone()) {
            Ok(i) => Some(i),
            Err(e) => {
                log::warn!("inbox: item not understood, skipped ({e}): {item}");
                None
            }
        })
        .collect())
}

pub fn inbox_update_outcome(status: u16) -> Result<InboxUpdate, String> {
    match status {
        200..=299 => Ok(InboxUpdate::Changed),
        409 => Ok(InboxUpdate::Conflict),
        other => Err(format!("HTTP {other}")),
    }
}

/// `…/api/session`, listing root sessions only, as opencode's own clients
/// do: `parentID=null` is the literal the server decodes as null.
pub fn sessions_url(base: &str, directory: Option<&str>) -> String {
    let url = format!("{base}/api/session?parentID=null");
    match directory {
        Some(d) => format!("{url}&directory={}", urlencode(d)),
        None => url,
    }
}

/// `…/api/session/{id}/inbox`, or one item of it with `inbox_id`. The ids
/// are escaped, so one holding `/`, `?` or `#` stays a single path segment.
pub fn inbox_url(base: &str, session_id: &str, inbox_id: Option<&str>) -> String {
    let url = format!("{base}/api/session/{}/inbox", urlencode(session_id));
    match inbox_id {
        Some(id) => format!("{url}/{}", urlencode(id)),
        None => url,
    }
}

pub fn interrupt_url(base: &str, session_id: &str, resume: bool) -> String {
    let url = format!("{base}/api/session/{}/interrupt", urlencode(session_id));
    if resume {
        format!("{url}?resume=true")
    } else {
        url
    }
}

/// The `POST …/prompt` body: `{text, files?, agents?, id?, delivery?}`, all at
/// the top level. Absent options are left out so the server applies its own
/// defaults. Kept free so it can be unit-tested without an HTTP server.
pub fn prompt_body(text: &str, files: &[String], agent: Option<String>, opts: &PromptOptions) -> serde_json::Value {
    let mut body = serde_json::Map::new();
    body.insert(k::TEXT.into(), serde_json::Value::String(text.to_string()));
    let attachments = file_attachments(files);
    if !attachments.is_empty() {
        body.insert(k::FILES.into(), serde_json::Value::Array(attachments));
    }
    if let Some(a) = agent {
        body.insert(k::AGENTS.into(), serde_json::json!([{ k::NAME: a }]));
    }
    if let Some(id) = &opts.id {
        body.insert(k::ID.into(), serde_json::Value::String(id.clone()));
    }
    if let Some(d) = opts.delivery {
        body.insert(k::DELIVERY.into(), serde_json::json!(d));
    }
    serde_json::Value::Object(body)
}

/// Prompt `files` entries for local paths: `{uri: "file://…", name}`. The
/// server reads each file, detects its type and inlines it for the model.
/// A path that is not absolute cannot become a file uri and is skipped.
pub fn file_attachments(paths: &[String]) -> Vec<serde_json::Value> {
    paths
        .iter()
        .filter_map(|p| match reqwest::Url::from_file_path(p) {
            Ok(uri) => {
                let name = std::path::Path::new(p)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.clone());
                Some(serde_json::json!({ k::URI: uri.as_str(), k::NAME: name }))
            }
            Err(()) => {
                log::warn!("prompt attachment {p:?} is not an absolute path; not sent");
                None
            }
        })
        .collect()
}

/// Build the v1-shaped provider catalog (`{providers:[{id, name, models}]}`)
/// from a v2 `/api/model` response (`{location, data:[{id, providerID, name}]}`).
///
/// Models are grouped by `providerID` (providers in first-seen order, models
/// within a provider sorted by id via the `BTreeMap`); each model carries the
/// `name` and the ids of its reasoning `variants`, which `refresh_models` reads. A model without `id`/`providerID`
/// is skipped. Kept free so it can be unit-tested without an HTTP server.
pub fn fold_models_into_providers(v: &serde_json::Value) -> serde_json::Value {
    let empty = Vec::new();
    let models = v[k::DATA].as_array().unwrap_or(&empty);
    let mut order: Vec<String> = Vec::new();
    let mut by_provider: std::collections::BTreeMap<String, serde_json::Map<String, serde_json::Value>> =
        std::collections::BTreeMap::new();
    for m in models {
        let pid = m[k::PROVIDER_ID].as_str().unwrap_or("");
        let id = m[k::ID].as_str().unwrap_or("");
        if pid.is_empty() || id.is_empty() {
            continue;
        }
        if !by_provider.contains_key(pid) {
            order.push(pid.to_string());
            by_provider.insert(pid.to_string(), serde_json::Map::new());
        }
        let name = m[k::NAME].as_str().unwrap_or(id);
        // Reasoning/effort presets, by id only (the settings stay server-side).
        let variants: Vec<serde_json::Value> = m[k::VARIANTS]
            .as_array()
            .map(|vs| {
                vs.iter()
                    .filter_map(|v| v[k::ID].as_str())
                    .map(|v| serde_json::Value::String(v.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        // Input kinds the model reads (`text`, `image`, `pdf`, …): the chat
        // offers attachments only for models that read images or PDFs.
        let inputs = m[k::CAPABILITIES][k::INPUT]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if let Some(ms) = by_provider.get_mut(pid) {
            ms.insert(
                id.to_string(),
                serde_json::json!({ k::NAME: name, k::VARIANTS: variants, k::INPUTS: inputs }),
            );
        }
    }
    let providers: Vec<serde_json::Value> = order
        .iter()
        .map(|pid| {
            let models = by_provider
                .remove(pid)
                .map(serde_json::Value::Object)
                .unwrap_or_else(|| serde_json::json!({}));
            serde_json::json!({ k::ID: pid, k::NAME: pid, k::MODELS: models })
        })
        .collect();
    serde_json::json!({ k::PROVIDERS: providers })
}
