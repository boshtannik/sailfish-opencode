//! Global opencode permission policy (the `permissions` ruleset in
//! `$XDG_CONFIG_HOME/opencode/opencode.json`).
//!
//! The app exposes a few presets on top of opencode's ordered permission
//! rules (`[{action, resource, effect}]`, last match wins). `ask` and `each`
//! share the same server ruleset; `each` additionally forbids remembering
//! approvals in the client (`Settings::permission_remember`).

use serde_json::{json, Map, Value};

/// JSON keys in `opencode.json` / `opencode.jsonc`.
pub const KEY_PERMISSION: &str = "permission";
pub const KEY_PERMISSIONS: &str = "permissions";
pub const KEY_ACTION: &str = "action";
pub const KEY_RESOURCE: &str = "resource";
pub const KEY_EFFECT: &str = "effect";
pub const ACTION_ALL: &str = "*";
pub const RESOURCE_ALL: &str = "*";
pub const EFFECT_ALLOW: &str = "allow";
pub const EFFECT_ASK: &str = "ask";
pub const EFFECT_DENY: &str = "deny";

/// Action that executes code (Code Mode).
pub const ACTION_EXECUTE: &str = "execute";
/// Action for shell commands.
pub const ACTION_SHELL: &str = "shell";
/// Action for file edits (edit, write, patch).
pub const ACTION_EDIT: &str = "edit";
/// Action for paths outside the active project/location.
pub const ACTION_EXTERNAL_DIRECTORY: &str = "external_directory";

/// Policy names exchanged with QML (`permission_policy_json` /
/// `set_permission_policy`).
pub const POLICY_DEFAULT: &str = "default";
pub const POLICY_ASK_REMEMBER: &str = "ask";
pub const POLICY_ASK_EACH: &str = "each";
pub const POLICY_ESSENTIAL: &str = "essential";
pub const POLICY_ALLOW: &str = "allow";
/// Existing custom rules in the config (not one of our presets).
pub const POLICY_CUSTOM: &str = "custom";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionPolicy {
    /// No `permissions` override; opencode's built-in defaults.
    Default,
    /// Ask for every action; "Always allow" saves project rules.
    AskRemember,
    /// Ask for every action; saved approvals are not used/are revoked.
    AskEach,
    /// Ask only for actions that execute or modify (shell, edit, external
    /// directory access); reads/searches stay automatic.
    Essential,
    /// Allow all actions without prompting (overrides the base `.env` ask).
    Allow,
}

impl PermissionPolicy {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            POLICY_DEFAULT => Some(Self::Default),
            POLICY_ASK_REMEMBER => Some(Self::AskRemember),
            POLICY_ASK_EACH => Some(Self::AskEach),
            POLICY_ESSENTIAL => Some(Self::Essential),
            POLICY_ALLOW => Some(Self::Allow),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Default => POLICY_DEFAULT,
            Self::AskRemember => POLICY_ASK_REMEMBER,
            Self::AskEach => POLICY_ASK_EACH,
            Self::Essential => POLICY_ESSENTIAL,
            Self::Allow => POLICY_ALLOW,
        }
    }

    /// Whether approvals may be remembered ("Always allow") in this mode.
    pub fn remembers_approvals(self) -> bool {
        !matches!(self, Self::AskEach)
    }

    /// The server ruleset written to `opencode.json`; `None` for default
    /// (which removes the key instead of writing an empty ruleset).
    pub fn rules(self) -> Option<Vec<Value>> {
        let rule = |action: &str, resource: &str, effect: &str| {
            json!({
                KEY_ACTION: action,
                KEY_RESOURCE: resource,
                KEY_EFFECT: effect,
            })
        };
        match self {
            Self::Default => None,
            Self::AskRemember | Self::AskEach => {
                Some(vec![rule(ACTION_ALL, RESOURCE_ALL, EFFECT_ASK)])
            }
            Self::Essential => Some(vec![
                rule(ACTION_SHELL, RESOURCE_ALL, EFFECT_ASK),
                rule(ACTION_EDIT, RESOURCE_ALL, EFFECT_ASK),
                rule(ACTION_EXTERNAL_DIRECTORY, RESOURCE_ALL, EFFECT_ASK),
                rule(ACTION_EXECUTE, RESOURCE_ALL, EFFECT_ASK),
            ]),
            Self::Allow => Some(vec![rule(ACTION_ALL, RESOURCE_ALL, EFFECT_ALLOW)]),
        }
    }
}

/// Write a policy into a parsed `opencode.json` object.
///
/// The legacy singular `permission` key is removed: keeping it next to the
/// v2 `permissions` ruleset would let the server merge a stale policy.
pub fn apply_policy(root: &mut Map<String, Value>, policy: PermissionPolicy) {
    root.remove(KEY_PERMISSION);
    match policy.rules() {
        Some(rules) => {
            root.insert(KEY_PERMISSIONS.to_string(), Value::Array(rules));
        }
        None => {
            root.remove(KEY_PERMISSIONS);
        }
    }
}

/// Classify a parsed `opencode.json` object into one of the app's policy
/// names. `remember_allowed` distinguishes "ask once, then remember" from
/// "ask every time" (they share the same server ruleset).
pub fn classify_config(config: &Value, remember_allowed: bool) -> Option<String> {
    let obj = config.as_object()?;

    if let Some(permissions) = obj.get(KEY_PERMISSIONS) {
        let Some(rules) = permissions.as_array() else {
            return Some(POLICY_CUSTOM.to_string());
        };
        if rules.is_empty() {
            return Some(POLICY_DEFAULT.to_string());
        }
        let matches = |policy: PermissionPolicy| {
            policy
                .rules()
                .map(|r| Value::Array(rules.clone()) == Value::Array(r))
                .unwrap_or(false)
        };
        if matches(PermissionPolicy::AskRemember) || matches(PermissionPolicy::AskEach) {
            return Some(if remember_allowed {
                POLICY_ASK_REMEMBER.to_string()
            } else {
                POLICY_ASK_EACH.to_string()
            });
        }
        if matches(PermissionPolicy::Essential) {
            return Some(POLICY_ESSENTIAL.to_string());
        }
        if matches(PermissionPolicy::Allow) {
            return Some(POLICY_ALLOW.to_string());
        }
        return Some(POLICY_CUSTOM.to_string());
    }

    // Legacy v1 key still accepted by opencode 2.x and migrated on load.
    if let Some(legacy) = obj.get(KEY_PERMISSION) {
        return Some(match legacy {
            Value::String(s) if s == EFFECT_ALLOW => POLICY_ALLOW.to_string(),
            Value::String(s) if s == EFFECT_ASK => POLICY_ASK_REMEMBER.to_string(),
            Value::String(s) if s == EFFECT_DENY => POLICY_CUSTOM.to_string(),
            Value::Object(map) if map.len() == 1 => match map.get(ACTION_ALL) {
                Some(Value::String(s)) if s == EFFECT_ALLOW => POLICY_ALLOW.to_string(),
                Some(Value::String(s)) if s == EFFECT_ASK => POLICY_ASK_REMEMBER.to_string(),
                _ => POLICY_CUSTOM.to_string(),
            },
            _ => POLICY_CUSTOM.to_string(),
        });
    }

    Some(POLICY_DEFAULT.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ask_modes_write_ask_all() {
        let mut root = Map::new();
        apply_policy(&mut root, PermissionPolicy::AskRemember);
        assert_eq!(
            root.get(KEY_PERMISSIONS),
            Some(&json!([{ "action": "*", "resource": "*", "effect": "ask" }]))
        );
        let mut root2 = Map::new();
        apply_policy(&mut root2, PermissionPolicy::AskEach);
        assert_eq!(root.get(KEY_PERMISSIONS), root2.get(KEY_PERMISSIONS));
    }

    #[test]
    fn essential_asks_for_mutating_and_executing_actions() {
        let mut root = Map::new();
        apply_policy(&mut root, PermissionPolicy::Essential);
        assert_eq!(
            root.get(KEY_PERMISSIONS),
            Some(&json!([
                { "action": "shell", "resource": "*", "effect": "ask" },
                { "action": "edit", "resource": "*", "effect": "ask" },
                { "action": "external_directory", "resource": "*", "effect": "ask" },
                { "action": "execute", "resource": "*", "effect": "ask" }
            ]))
        );
    }

    #[test]
    fn allow_writes_allow_all_and_default_removes_both_keys() {
        let mut root = Map::new();
        root.insert(KEY_PERMISSION.to_string(), json!({"*": "ask"}));
        apply_policy(&mut root, PermissionPolicy::Allow);
        assert!(root.get(KEY_PERMISSION).is_none());
        assert_eq!(
            root.get(KEY_PERMISSIONS),
            Some(&json!([{ "action": "*", "resource": "*", "effect": "allow" }]))
        );

        apply_policy(&mut root, PermissionPolicy::Default);
        assert!(root.get(KEY_PERMISSION).is_none());
        assert!(root.get(KEY_PERMISSIONS).is_none());
    }

    #[test]
    fn classify_round_trips_every_preset() {
        for policy in [
            PermissionPolicy::Default,
            PermissionPolicy::AskRemember,
            PermissionPolicy::Essential,
            PermissionPolicy::Allow,
        ] {
            let mut root = Map::new();
            apply_policy(&mut root, policy);
            let v = Value::Object(root);
            assert_eq!(
                classify_config(&v, true).as_deref(),
                Some(policy.name()),
                "policy {policy:?}"
            );
        }

        let mut root = Map::new();
        apply_policy(&mut root, PermissionPolicy::AskEach);
        let v = Value::Object(root);
        assert_eq!(classify_config(&v, false).as_deref(), Some(POLICY_ASK_EACH));
        assert_eq!(
            classify_config(&v, true).as_deref(),
            Some(POLICY_ASK_REMEMBER)
        );
    }

    #[test]
    fn classify_reads_legacy_and_custom_configs() {
        assert_eq!(
            classify_config(&json!({"permission": "ask"}), true).as_deref(),
            Some(POLICY_ASK_REMEMBER)
        );
        assert_eq!(
            classify_config(&json!({"permission": {"*": "allow"}}), true).as_deref(),
            Some(POLICY_ALLOW)
        );
        assert_eq!(
            classify_config(&json!({"permissions": [{"action": "shell", "resource": "*", "effect": "deny"}]}), true)
                .as_deref(),
            Some(POLICY_CUSTOM)
        );
        assert_eq!(
            classify_config(&json!({}), true).as_deref(),
            Some(POLICY_DEFAULT)
        );
    }
}
