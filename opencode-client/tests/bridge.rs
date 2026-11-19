//! Prompts as QML hands them to the worker (bridge::app).

use opencode_client::bridge::app::OutgoingPrompt;

fn content(p: Option<OutgoingPrompt>) -> Option<(String, Vec<String>)> {
    p.map(|p| (p.text, p.files))
}

#[test]
fn outgoing_prompt_from_qml() {
    assert_eq!(
        content(OutgoingPrompt::from_qml("  hi  ", r#"["/home/u/a.png"]"#)),
        Some(("hi".into(), vec!["/home/u/a.png".into()]))
    );
    // Files alone are a valid prompt; bad entries and bad JSON are dropped.
    assert_eq!(
        content(OutgoingPrompt::from_qml("", r#"["/home/u/a.png", 5, ""]"#)),
        Some((String::new(), vec!["/home/u/a.png".into()]))
    );
    assert_eq!(content(OutgoingPrompt::from_qml("text", "not json")), Some(("text".into(), vec![])));
    assert_eq!(OutgoingPrompt::from_qml("   ", "[]"), None);
}

/// Every prompt is named by the client, and two sends of the same text are
/// two messages, not one.
#[test]
fn each_prompt_gets_its_own_message_id() {
    let a = OutgoingPrompt::from_qml("hi", "").unwrap();
    let b = OutgoingPrompt::from_qml("hi", "").unwrap();
    assert!(a.id.starts_with("msg_"), "{}", a.id);
    assert_ne!(a.id, b.id);
}

/// QML names the delivery ("steer" / "queue"); an empty or unknown name
/// leaves the choice to the server (steer).
#[test]
fn delivery_comes_from_its_qml_name() {
    use opencode_client::types::v2::Delivery;
    let p = OutgoingPrompt::from_qml("hi", "").unwrap();
    assert_eq!(p.delivery, None);
    assert_eq!(p.clone().with_delivery("queue").delivery, Some(Delivery::Queue));
    assert_eq!(p.clone().with_delivery("steer").delivery, Some(Delivery::Steer));
    assert_eq!(p.clone().with_delivery("").delivery, None);
    assert_eq!(p.with_delivery("later").delivery, None);
}

#[test]
fn resend_keeps_the_delivery() {
    use opencode_client::types::v2::Delivery;
    let p = OutgoingPrompt::from_qml("hi", "").unwrap().with_delivery("queue");
    assert_eq!(p.resend().delivery, Some(Delivery::Queue));
}

/// A prompt resent into a fresh session keeps its content but not its id:
/// the server would answer the old id with the old (other session's)
/// record instead of admitting the prompt.
#[test]
fn resend_mints_a_new_id() {
    let p = OutgoingPrompt::from_qml("hi", r#"["/home/u/a.png"]"#).unwrap();
    let again = p.resend();
    assert_eq!((again.text.as_str(), again.files.as_slice()), (p.text.as_str(), p.files.as_slice()));
    assert_ne!(again.id, p.id);
}
