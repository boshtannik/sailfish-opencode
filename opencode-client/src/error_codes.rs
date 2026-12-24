//! Stable, append-only error codes for user-facing errors.
//!
//! Rules:
//! - Codes are strings `E0001`, `E0002`, ... in allocation order.
//! - Never renumber or reuse a code. If an error is fixed or a match arm stops
//!   producing a code, its constant and number stay reserved here.
//! - New errors get the next unused number appended to [`ALL`].
//! - Never compare by hard-coded strings at call sites — use these constants.

pub const E_UNKNOWN: &str = "E0001";
pub const E_SERVER_ERROR: &str = "E0002";
pub const E_SESSION_ERROR: &str = "E0003";
pub const E_PROMPT_ERROR: &str = "E0004";
pub const E_SUBAGENT_READ_ONLY: &str = "E0005";
pub const E_SESSION_CREATE: &str = "E0006";
pub const E_PROMPT_SEND: &str = "E0007";
pub const E_FORK_FAILED: &str = "E0008";
pub const E_REVERT_FAILED: &str = "E0009";
pub const E_UNREVERT_FAILED: &str = "E0010";
pub const E_SUMMARIZE_FAILED: &str = "E0011";
pub const E_HISTORY_LOAD_FAILED: &str = "E0012";
pub const E_MODEL_SWITCH_FAILED: &str = "E0013";
pub const E_MODEL_UNAVAILABLE: &str = "E0014";
pub const E_PROVIDER_KEY_REJECTED: &str = "E0015";
pub const E_AUTH_EMPTY: &str = "E0016";
pub const E_AUTH_KEY_INVALID: &str = "E0017";
pub const E_AUTH_SAVE_FAILED: &str = "E0018";
pub const E_AUTH_SIGNIN_FAILED: &str = "E0019";
pub const E_FORM_ANSWER_FAILED: &str = "E0020";
pub const E_PERMISSION_REVOKE_FAILED: &str = "E0021";
pub const E_ABORT_FAILED: &str = "E0022";
pub const E_SET_MODE_FAILED: &str = "E0023";
pub const E_RENAME_FAILED: &str = "E0024";
pub const E_DELETE_FAILED: &str = "E0025";
pub const E_DELETE_ALL_FAILED: &str = "E0026";
pub const E_INBOX_UPDATE_FAILED: &str = "E0027";
pub const E_INBOX_CANCEL_FAILED: &str = "E0028";
pub const E_MODEL_DOWNLOAD_FAILED: &str = "E0029";
pub const E_MODEL_NOT_DOWNLOADED: &str = "E0030";
pub const E_STT_NO_MODEL: &str = "E0031";
pub const E_STT_RUN_FAILED: &str = "E0032";
pub const E_STT_RESULT_FAILED: &str = "E0033";
pub const E_TTS_NO_MODEL: &str = "E0034";
pub const E_TTS_PIPER_MISSING: &str = "E0035";
pub const E_TTS_RUN_FAILED: &str = "E0036";
pub const E_TTS_RESULT_FAILED: &str = "E0037";
pub const E_CATALOG_REFRESH_FAILED: &str = "E0038";
pub const E_SESSION_GONE: &str = "E0039";
pub const E_PERMISSION_ANSWER_FAILED: &str = "E0040";
pub const E_MODEL_DELETE_FAILED: &str = "E0041";
pub const E_SIGNIN_RELOAD_FAILED: &str = "E0042";

/// Every allocated code in numeric order. Append new codes at the end.
pub const ALL: &[&str] = &[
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
        for (index, code) in ALL.iter().enumerate() {
            let expected = format!("E{:04}", index + 1);
            assert_eq!(*code, expected, "error code {} out of order", code);
        }
        let mut sorted = ALL.to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), ALL.len(), "duplicate error code");
    }
}
