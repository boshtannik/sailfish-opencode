//! The v2 wire format: request bodies and response payloads (api::wire).

use opencode_client::api::wire::*;
use opencode_client::api::PromptOptions;
use opencode_client::types::v2::Delivery;
use serde_json::json;

/// Without options the body is exactly what the client always sent, so the
/// server keeps choosing the id and the delivery (its default: steer).
#[test]
fn prompt_body_without_options_is_unchanged() {
    let body = prompt_body("hi", &[], None, &PromptOptions::default());
    assert_eq!(body, json!({ "text": "hi" }));
}

#[test]
fn prompt_body_carries_files_and_agent() {
    let body = prompt_body(
        "",
        &["/home/u/a.png".to_string()],
        Some("plan".to_string()),
        &PromptOptions::default(),
    );
    assert_eq!(
        body,
        json!({
            "text": "",
            "files": [{ "uri": "file:///home/u/a.png", "name": "a.png" }],
            "agents": [{ "name": "plan" }]
        })
    );
}

/// `id` and `delivery` sit at the top level of the body, next to `text`
/// (protocol `session.prompt` payload), not inside a nested object.
#[test]
fn prompt_body_carries_id_and_delivery() {
    let opts = PromptOptions { id: Some("msg_abc".into()), delivery: Some(Delivery::Queue) };
    let body = prompt_body("hi", &[], None, &opts);
    assert_eq!(body, json!({ "text": "hi", "id": "msg_abc", "delivery": "queue" }));
    let steer = PromptOptions { id: None, delivery: Some(Delivery::Steer) };
    assert_eq!(prompt_body("hi", &[], None, &steer), json!({ "text": "hi", "delivery": "steer" }));
}

/// The server's pending permission list (`{location, data:[Permission.Request]}`).
#[test]
fn permission_list_parses_requests() {
    let v = serde_json::json!({
        "location": "/home/user/proj",
        "data": [{
            "id": "per_1",
            "sessionID": "ses1",
            "action": "bash",
            "resources": ["ls -la"],
            "save": ["bash"],
            "message": "Run `ls -la`?",
            "source": { "type": "tool", "messageID": "msg_1", "id": "call_1" }
        }]
    });
    let list = parse_permission_list(v).expect("the list is parsed");
    assert_eq!(list.len(), 1);
    let p = &list[0];
    assert_eq!(p.id, "per_1");
    assert_eq!(p.session_id, "ses1");
    assert_eq!(p.action, "bash");
    assert_eq!(p.resources, vec!["ls -la".to_string()]);
    assert_eq!(p.save, Some(vec!["bash".to_string()]));
    assert_eq!(p.message.as_deref(), Some("Run `ls -la`?"));
    let src = p.source.as_ref().expect("the source is parsed");
    assert_eq!(src.kind, "tool");
    assert_eq!(src.message_id, "msg_1");
    assert_eq!(src.id, "call_1");
}

/// A broken item does not break the whole list (the server may send a
/// shape we do not know yet) — the good ones are still shown.
#[test]
fn permission_list_skips_broken_items() {
    let v = serde_json::json!({
        "data": [
            { "id": "per_1", "sessionID": "ses1", "action": "bash", "resources": [] },
            { "unexpected": true }
        ]
    });
    let list = parse_permission_list(v).expect("the list is parsed");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "per_1");
}

/// The saved rules (`{data:[PermissionSaved.Info]}`).
#[test]
fn saved_permission_list_parses() {
    let v = serde_json::json!({
        "data": [{
            "id": "saved_1",
            "projectID": "prj_1",
            "action": "bash",
            "resource": "ls",
            "time": { "created": 1.0, "updated": 2.0 }
        }]
    });
    let list = parse_saved_permission_list(v).expect("the list is parsed");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "saved_1");
    assert_eq!(list[0].project_id, "prj_1");
    assert_eq!(list[0].action, "bash");
    assert_eq!(list[0].resource, "ls");
    let t = list[0].time.as_ref().expect("the time is parsed");
    assert_eq!(t.created, 1.0);
    assert_eq!(t.updated, 2.0);
}

/// `/api/credential` → providers with an *active* credential, each once
/// (shape captured from opencode 2.1.4 after `connect/key` for anthropic).
#[test]
fn active_credentials_list_providers() {
    let v = json!({
        "data": [
            { "id": "cred_1", "integrationID": "anthropic", "label": "Claude", "active": true },
            { "id": "cred_2", "integrationID": "anthropic", "label": "old", "active": true },
            { "id": "cred_3", "integrationID": "openai", "label": "off", "active": false },
            { "id": "cred_4", "integrationID": "opencode", "active": true },
            { "id": "cred_5", "active": true }
        ]
    });
    assert_eq!(
        active_credential_providers(&v),
        vec!["anthropic".to_string(), "opencode".to_string()]
    );
    assert!(active_credential_providers(&json!({})).is_empty());
}

#[test]
fn fold_models_groups_by_provider() {
    let v = json!({
        "location": { "directory": "/tmp" },
        "data": [
            { "id": "b-model", "providerID": "opencode", "name": "B" },
            { "id": "a-model", "providerID": "opencode", "name": "A" },
            { "id": "x", "providerID": "other", "name": "X" }
        ]
    });
    let out = fold_models_into_providers(&v);
    let provs = out["providers"].as_array().expect("providers array");
    assert_eq!(provs.len(), 2);
    assert_eq!(provs[0]["id"], "opencode");
    assert_eq!(provs[1]["id"], "other");
    // v1 consumes `{id: {name}}`; models sorted by id.
    let opencode = provs[0]["models"].as_object().unwrap();
    let keys: Vec<&String> = opencode.keys().collect();
    assert_eq!(keys, vec!["a-model", "b-model"]);
    assert_eq!(opencode["a-model"]["name"], "A");
}

/// Variant ids are carried per model (shape of opencode 2.1.4's
/// `claude-haiku-5-5`); a model without `variants` gets an empty list.
#[test]
fn fold_models_keeps_variant_ids() {
    let v = json!({ "data": [
        { "id": "claude-haiku-5-5", "providerID": "anthropic", "name": "Claude Haiku 5.5",
          "variants": [
            { "id": "none", "settings": { "thinking": { "type": "disabled" } } },
            { "id": "low", "settings": { "effort": "low" } },
            { "settings": {} }
          ] },
        { "id": "big-pickle", "providerID": "opencode", "name": "Big Pickle" }
    ] });
    let out = fold_models_into_providers(&v);
    let provs = out["providers"].as_array().unwrap();
    assert_eq!(
        provs[0]["models"]["claude-haiku-5-5"]["variants"],
        json!(["none", "low"])
    );
    assert_eq!(provs[1]["models"]["big-pickle"]["variants"], json!([]));
}

/// Local paths become `file://` uris (spaces percent-encoded) with the
/// file name; relative paths are dropped.
#[test]
fn file_attachments_build_file_uris() {
    let out = file_attachments(&[
        "/home/defaultuser/Pictures/my photo.jpg".to_string(),
        "relative.png".to_string(),
    ]);
    assert_eq!(
        out,
        vec![json!({ "uri": "file:///home/defaultuser/Pictures/my%20photo.jpg",
                     "name": "my photo.jpg" })]
    );
}

/// `capabilities.input` reaches the model list as `inputs`.
#[test]
fn fold_models_keeps_input_kinds() {
    let v = json!({ "data": [
        { "id": "claude-haiku-5-5", "providerID": "anthropic", "name": "Claude Haiku 5.5",
          "capabilities": { "tools": true, "input": ["text", "image", "pdf"], "output": ["text"] } },
        { "id": "big-pickle", "providerID": "opencode", "name": "Big Pickle" }
    ] });
    let out = fold_models_into_providers(&v);
    let provs = out["providers"].as_array().unwrap();
    assert_eq!(
        provs[0]["models"]["claude-haiku-5-5"]["inputs"],
        json!(["text", "image", "pdf"])
    );
    assert_eq!(provs[1]["models"]["big-pickle"]["inputs"], json!([]));
}

#[test]
fn fold_models_skips_incomplete_entries() {
    let v = json!({ "data": [
        { "id": "", "providerID": "opencode", "name": "n" },
        { "id": "m", "providerID": "", "name": "n" },
        { "id": "ok", "providerID": "p" }
    ] });
    let out = fold_models_into_providers(&v);
    let provs = out["providers"].as_array().unwrap();
    assert_eq!(provs.len(), 1);
    let models = provs[0]["models"].as_object().unwrap();
    assert!(models.contains_key("ok"));
    // Missing `name` falls back to the id.
    assert_eq!(models["ok"]["name"], "ok");
}

#[test]
fn fold_models_handles_empty_catalog() {
    let out = fold_models_into_providers(&json!({ "data": [] }));
    assert_eq!(out["providers"].as_array().unwrap().len(), 0);
}
