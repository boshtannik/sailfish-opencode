//! Client-made user-message ids (state::message_id).

use opencode_client::state::message_id::*;

fn zeros() -> impl FnMut() -> u8 {
    || 0
}

/// `msg_` + 12 hex digits + 14 characters from `0-9A-Za-z`, like the
/// server's own `SessionMessage.ID.create()`.
#[test]
fn id_has_the_server_shape() {
    let mut ids = MessageIds::default();
    let id = ids.next(1_700_000_000_000, &mut || 61);
    assert_eq!(id.len(), "msg_".len() + 26);
    assert!(id.starts_with("msg_"));
    let (time, rest) = id["msg_".len()..].split_at(12);
    assert!(time.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert_eq!(rest, "z".repeat(14));
}

/// The hex part is the low 48 bits of `ms * 0x1000 + counter`, the counter
/// starting at 1 in each millisecond (`schema/src/identifier.ts`).
#[test]
fn time_part_matches_the_server_encoding() {
    let mut ids = MessageIds::default();
    let ms: u64 = 1_700_000_000_000;
    let expect = |counter: u64| format!("{:012x}", (ms * 0x1000 + counter) & 0xffff_ffff_ffff);
    assert_eq!(&ids.next(ms, &mut zeros())[4..16], expect(1));
    assert_eq!(&ids.next(ms, &mut zeros())[4..16], expect(2));
}

/// Ids sort in creation order, within one millisecond and across them,
/// so they sort correctly against the server's ids.
#[test]
fn ids_ascend() {
    let mut ids = MessageIds::default();
    let a = ids.next(1_000, &mut || 61);
    let b = ids.next(1_000, &mut zeros());
    let c = ids.next(1_001, &mut zeros());
    assert!(a < b && b < c, "{a} < {b} < {c}");
}

/// The counter restarts when the millisecond changes.
#[test]
fn counter_restarts_each_millisecond() {
    let mut ids = MessageIds::default();
    ids.next(5, &mut zeros());
    ids.next(5, &mut zeros());
    let id = ids.next(6, &mut zeros());
    assert_eq!(&id[4..16], format!("{:012x}", 6 * 0x1000 + 1));
}

/// Random bytes map onto the 62-character alphabet by `byte % 62`.
#[test]
fn random_part_uses_the_base62_alphabet() {
    let mut ids = MessageIds::default();
    let mut bytes = [0u8, 9, 10, 35, 36, 61, 62, 255, 0, 0, 0, 0, 0, 0].into_iter();
    let id = ids.next(1, &mut || bytes.next().unwrap());
    assert_eq!(&id[16..], "09AZaz07000000");
}

/// Two real ids made back to back differ (default randomness).
#[test]
fn new_message_id_is_unique() {
    assert_ne!(new_message_id(), new_message_id());
}
