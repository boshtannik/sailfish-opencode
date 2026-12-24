#![allow(non_snake_case)]

// The worker names this crate the way a binary does (`opencode_client::…`);
// this alias keeps those paths valid.
extern crate self as opencode_client;

pub mod api;
pub mod auth;
#[cfg(feature = "voice")]
pub mod audio;
pub mod bridge;
pub mod cmd;
pub mod error_codes;
pub mod event;
pub mod i18n;
pub mod markers;
pub mod permission_policy;
pub mod server;
pub mod settings;
pub mod state;
pub mod types;
pub mod voice;
pub mod worker;
