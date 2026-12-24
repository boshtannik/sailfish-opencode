//! Stable, append-only error codes for user-facing errors.
//!
//! Rules:
//! - Codes are strings `E0001`, `E0002`, ... in allocation order.
//! - Never renumber or reuse a code. If an error is fixed or a match arm stops
//!   producing a code, its constant and number stay reserved here.
//! - New errors get the next unused number appended to [`ALL`].
//! - Never compare by hard-coded strings at call sites — use these constants.
//! - `ErrorPolicy::GuidanceOnly` errors (e.g. a model unavailable because the
//!   user needs to sign in to the right provider / add an API key) still have a
//!   stable code internally, but the UI shows only the actionable guidance, not
//!   the code/report-to-developer footer.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorPolicy {
    /// Unexpected/internal error: show the code and ask the user to report it.
    Reportable,
    /// User-actionable condition: show guidance without code/report footer.
    GuidanceOnly,
}

#[derive(Debug, Clone, Copy)]
pub struct ErrorCode {
    pub code: &'static str,
    pub policy: ErrorPolicy,
}

impl ErrorCode {
    const fn reportable(code: &'static str) -> Self {
        Self {
            code,
            policy: ErrorPolicy::Reportable,
        }
    }

    const fn guidance(code: &'static str) -> Self {
        Self {
            code,
            policy: ErrorPolicy::GuidanceOnly,
        }
    }

    pub fn should_report(self) -> bool {
        self.policy == ErrorPolicy::Reportable
    }
}

pub const E_UNKNOWN: ErrorCode = ErrorCode::reportable("E0001");
pub const E_SERVER_ERROR: ErrorCode = ErrorCode::reportable("E0002");
pub const E_SESSION_ERROR: ErrorCode = ErrorCode::reportable("E0003");
pub const E_PROMPT_ERROR: ErrorCode = ErrorCode::reportable("E0004");
pub const E_SUBAGENT_READ_ONLY: ErrorCode = ErrorCode::reportable("E0005");
pub const E_SESSION_CREATE: ErrorCode = ErrorCode::reportable("E0006");
pub const E_PROMPT_SEND: ErrorCode = ErrorCode::reportable("E0007");
pub const E_FORK_FAILED: ErrorCode = ErrorCode::reportable("E0008");
pub const E_REVERT_FAILED: ErrorCode = ErrorCode::reportable("E0009");
pub const E_UNREVERT_FAILED: ErrorCode = ErrorCode::reportable("E0010");
pub const E_SUMMARIZE_FAILED: ErrorCode = ErrorCode::reportable("E0011");
pub const E_HISTORY_LOAD_FAILED: ErrorCode = ErrorCode::reportable("E0012");
pub const E_MODEL_SWITCH_FAILED: ErrorCode = ErrorCode::reportable("E0013");
/// Expected user-actionable condition: model unavailable until the user picks
/// another model, signs in under the right provider, or adds an API key.
pub const E_MODEL_UNAVAILABLE: ErrorCode = ErrorCode::guidance("E0014");
pub const E_PROVIDER_KEY_REJECTED: ErrorCode = ErrorCode::reportable("E0015");
pub const E_AUTH_EMPTY: ErrorCode = ErrorCode::reportable("E0016");
pub const E_AUTH_KEY_INVALID: ErrorCode = ErrorCode::reportable("E0017");
pub const E_AUTH_SAVE_FAILED: ErrorCode = ErrorCode::reportable("E0018");
pub const E_AUTH_SIGNIN_FAILED: ErrorCode = ErrorCode::reportable("E0019");
pub const E_FORM_ANSWER_FAILED: ErrorCode = ErrorCode::reportable("E0020");
pub const E_PERMISSION_REVOKE_FAILED: ErrorCode = ErrorCode::reportable("E0021");
pub const E_ABORT_FAILED: ErrorCode = ErrorCode::reportable("E0022");
pub const E_SET_MODE_FAILED: ErrorCode = ErrorCode::reportable("E0023");
pub const E_RENAME_FAILED: ErrorCode = ErrorCode::reportable("E0024");
pub const E_DELETE_FAILED: ErrorCode = ErrorCode::reportable("E0025");
pub const E_DELETE_ALL_FAILED: ErrorCode = ErrorCode::reportable("E0026");
pub const E_INBOX_UPDATE_FAILED: ErrorCode = ErrorCode::reportable("E0027");
pub const E_INBOX_CANCEL_FAILED: ErrorCode = ErrorCode::reportable("E0028");
pub const E_MODEL_DOWNLOAD_FAILED: ErrorCode = ErrorCode::reportable("E0029");
pub const E_MODEL_NOT_DOWNLOADED: ErrorCode = ErrorCode::reportable("E0030");
pub const E_STT_NO_MODEL: ErrorCode = ErrorCode::reportable("E0031");
pub const E_STT_RUN_FAILED: ErrorCode = ErrorCode::reportable("E0032");
pub const E_STT_RESULT_FAILED: ErrorCode = ErrorCode::reportable("E0033");
pub const E_TTS_NO_MODEL: ErrorCode = ErrorCode::reportable("E0034");
pub const E_TTS_PIPER_MISSING: ErrorCode = ErrorCode::reportable("E0035");
pub const E_TTS_RUN_FAILED: ErrorCode = ErrorCode::reportable("E0036");
pub const E_TTS_RESULT_FAILED: ErrorCode = ErrorCode::reportable("E0037");
pub const E_CATALOG_REFRESH_FAILED: ErrorCode = ErrorCode::reportable("E0038");
pub const E_SESSION_GONE: ErrorCode = ErrorCode::reportable("E0039");
pub const E_PERMISSION_ANSWER_FAILED: ErrorCode = ErrorCode::reportable("E0040");
pub const E_MODEL_DELETE_FAILED: ErrorCode = ErrorCode::reportable("E0041");
pub const E_SIGNIN_RELOAD_FAILED: ErrorCode = ErrorCode::reportable("E0042");

/// Every allocated code in numeric order. Append new codes at the end.
pub const ALL: &[ErrorCode] = &[
    E_UNKNOWN,
    E_SERVER_ERROR,
    E_SESSION_ERROR,
    E_PROMPT_ERROR,
    E_SUBAGENT_READ_ONLY,
    E_SESSION_CREATE,
    E_PROMPT_SEND,
    E_FORK_FAILED,
    E_REVERT_FAILED,
    E_UNREVERT_FAILED,
    E_SUMMARIZE_FAILED,
    E_HISTORY_LOAD_FAILED,
    E_MODEL_SWITCH_FAILED,
    E_MODEL_UNAVAILABLE,
    E_PROVIDER_KEY_REJECTED,
    E_AUTH_EMPTY,
    E_AUTH_KEY_INVALID,
    E_AUTH_SAVE_FAILED,
    E_AUTH_SIGNIN_FAILED,
    E_FORM_ANSWER_FAILED,
    E_PERMISSION_REVOKE_FAILED,
    E_ABORT_FAILED,
    E_SET_MODE_FAILED,
    E_RENAME_FAILED,
    E_DELETE_FAILED,
    E_DELETE_ALL_FAILED,
    E_INBOX_UPDATE_FAILED,
    E_INBOX_CANCEL_FAILED,
    E_MODEL_DOWNLOAD_FAILED,
    E_MODEL_NOT_DOWNLOADED,
    E_STT_NO_MODEL,
    E_STT_RUN_FAILED,
    E_STT_RESULT_FAILED,
    E_TTS_NO_MODEL,
    E_TTS_PIPER_MISSING,
    E_TTS_RUN_FAILED,
    E_TTS_RESULT_FAILED,
    E_CATALOG_REFRESH_FAILED,
    E_SESSION_GONE,
    E_PERMISSION_ANSWER_FAILED,
    E_MODEL_DELETE_FAILED,
    E_SIGNIN_RELOAD_FAILED,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_unique_and_strictly_incremental() {
        for (index, def) in ALL.iter().enumerate() {
            let expected = format!("E{:04}", index + 1);
            assert_eq!(def.code, expected, "error code {} out of order", def.code);
        }
        let mut sorted: Vec<&str> = ALL.iter().map(|e| e.code).collect();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), ALL.len(), "duplicate error code");
    }

    #[test]
    fn model_unavailable_is_guidance_only() {
        assert_eq!(E_MODEL_UNAVAILABLE.policy, ErrorPolicy::GuidanceOnly);
        assert!(!E_MODEL_UNAVAILABLE.should_report());
    }
}
