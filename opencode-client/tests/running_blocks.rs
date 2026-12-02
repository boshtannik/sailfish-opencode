//! The text each session's running blocks have streamed so far.

use opencode_client::event::running_blocks::{BlockKind, RunningBlocks};

fn texts(blocks: &RunningBlocks, session: &str) -> Vec<(BlockKind, String, String)> {
    blocks
        .of(session)
        .iter()
        .map(|b| (b.kind, b.key.clone(), b.text.clone()))
        .collect()
}

#[test]
fn a_blocks_deltas_add_up() {
    let mut b = RunningBlocks::default();
    b.grow("ses", BlockKind::Answer, "t:m:0", "so ");
    b.grow("ses", BlockKind::Answer, "t:m:0", "far");
    assert_eq!(texts(&b, "ses"), vec![(BlockKind::Answer, "t:m:0".into(), "so far".into())]);
}

#[test]
fn blocks_keep_the_order_they_started_in() {
    let mut b = RunningBlocks::default();
    b.grow("ses", BlockKind::Reasoning, "r:m:0", "thinking");
    b.grow("ses", BlockKind::Answer, "t:m:0", "answer");
    b.grow("ses", BlockKind::Reasoning, "r:m:0", " more");
    assert_eq!(
        texts(&b, "ses"),
        vec![
            (BlockKind::Reasoning, "r:m:0".into(), "thinking more".into()),
            (BlockKind::Answer, "t:m:0".into(), "answer".into()),
        ]
    );
}

#[test]
fn each_session_keeps_its_own_blocks() {
    let mut b = RunningBlocks::default();
    b.grow("ses_a", BlockKind::Answer, "t:m:0", "a's");
    b.grow("ses_b", BlockKind::Answer, "t:n:0", "b's");
    assert_eq!(texts(&b, "ses_a"), vec![(BlockKind::Answer, "t:m:0".into(), "a's".into())]);
    assert_eq!(texts(&b, "ses_b"), vec![(BlockKind::Answer, "t:n:0".into(), "b's".into())]);
}

#[test]
fn a_session_without_running_blocks_has_none() {
    let b = RunningBlocks::default();
    assert!(b.of("ses").is_empty());
}

#[test]
fn an_ended_block_is_dropped_and_the_others_stay() {
    let mut b = RunningBlocks::default();
    b.grow("ses", BlockKind::Reasoning, "r:m:0", "thought");
    b.grow("ses", BlockKind::Answer, "t:m:0", "answer");
    b.end("ses", "r:m:0");
    assert_eq!(texts(&b, "ses"), vec![(BlockKind::Answer, "t:m:0".into(), "answer".into())]);
}

#[test]
fn a_block_that_grows_again_after_its_end_starts_empty() {
    let mut b = RunningBlocks::default();
    b.grow("ses", BlockKind::Answer, "t:m:0", "old");
    b.end("ses", "t:m:0");
    b.grow("ses", BlockKind::Answer, "t:m:0", "new");
    assert_eq!(texts(&b, "ses"), vec![(BlockKind::Answer, "t:m:0".into(), "new".into())]);
}

#[test]
fn ending_an_unknown_block_or_session_changes_nothing() {
    let mut b = RunningBlocks::default();
    b.grow("ses", BlockKind::Answer, "t:m:0", "answer");
    b.end("ses", "t:m:9");
    b.end("ses_other", "t:m:0");
    b.end_all("ses_other");
    assert_eq!(texts(&b, "ses"), vec![(BlockKind::Answer, "t:m:0".into(), "answer".into())]);
}

#[test]
fn ending_a_sessions_step_drops_only_its_blocks() {
    let mut b = RunningBlocks::default();
    b.grow("ses_a", BlockKind::Answer, "t:m:0", "a's");
    b.grow("ses_a", BlockKind::Reasoning, "r:m:0", "a's thought");
    b.grow("ses_b", BlockKind::Answer, "t:n:0", "b's");
    b.end_all("ses_a");
    assert!(b.of("ses_a").is_empty());
    assert_eq!(texts(&b, "ses_b"), vec![(BlockKind::Answer, "t:n:0".into(), "b's".into())]);
}
