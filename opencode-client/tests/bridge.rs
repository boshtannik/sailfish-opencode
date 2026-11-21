//! Prompts as QML hands them to the worker (bridge::app).

use opencode_client::bridge::app::OutgoingPrompt;

#[test]
fn outgoing_prompt_from_qml() {
    assert_eq!(
        OutgoingPrompt::from_qml("  hi  ", r#"["/home/u/a.png"]"#),
        Some(OutgoingPrompt { text: "hi".into(), files: vec!["/home/u/a.png".into()] })
    );
    // Files alone are a valid prompt; bad entries and bad JSON are dropped.
    assert_eq!(
        OutgoingPrompt::from_qml("", r#"["/home/u/a.png", 5, ""]"#),
        Some(OutgoingPrompt { text: String::new(), files: vec!["/home/u/a.png".into()] })
    );
    assert_eq!(
        OutgoingPrompt::from_qml("text", "not json"),
        Some(OutgoingPrompt { text: "text".into(), files: vec![] })
    );
    assert_eq!(OutgoingPrompt::from_qml("   ", "[]"), None);
}
