//! Client-made user-message ids (`Session.Message.ID`, `msg_…`).
//!
//! The client names its own prompts so a pending bubble is keyed from the tap,
//! before the server answers. The server accepts any `msg_` string but sorts
//! messages by id, so this mirrors its generator (`schema/src/identifier.ts`,
//! `create(false)`): `msg_` + 12 hex digits of the low 48 bits of
//! `ms * 0x1000 + counter` + 14 random base62 characters. The server runs on
//! the same phone, so both use the same clock.

use std::hash::{BuildHasher, Hasher};
use std::sync::Mutex;

const PREFIX: &str = "msg_";
const RANDOM_LEN: usize = 14;
const ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Id generator state: the counter orders ids made in the same millisecond.
#[derive(Debug, Default)]
pub struct MessageIds {
    last_ms: u64,
    counter: u64,
}

impl MessageIds {
    /// The next id at `now_ms`, with the suffix drawn from `random`.
    pub fn next(&mut self, now_ms: u64, random: &mut impl FnMut() -> u8) -> String {
        if now_ms != self.last_ms {
            self.last_ms = now_ms;
            self.counter = 0;
        }
        self.counter += 1;
        let time = now_ms.wrapping_mul(0x1000).wrapping_add(self.counter) & 0xffff_ffff_ffff;
        let mut id = format!("{PREFIX}{time:012x}");
        id.extend((0..RANDOM_LEN).map(|_| ALPHABET[usize::from(random()) % ALPHABET.len()] as char));
        id
    }
}

static IDS: Mutex<MessageIds> = Mutex::new(MessageIds { last_ms: 0, counter: 0 });

/// A fresh id for a prompt about to be sent.
pub fn new_message_id() -> String {
    // The suffix only has to keep ids from separate processes apart (the
    // time part already orders them), so std's randomly keyed hasher is
    // enough; no crypto-grade randomness is needed.
    let seed = std::collections::hash_map::RandomState::new();
    let mut n = 0u64;
    let mut random = || {
        n += 1;
        let mut h = seed.build_hasher();
        h.write_u64(n);
        h.finish() as u8
    };
    let now_ms = crate::i18n::now_ms();
    // A panic elsewhere cannot leave the counter inconsistent: keep using it.
    IDS.lock().unwrap_or_else(|e| e.into_inner()).next(now_ms, &mut random)
}
