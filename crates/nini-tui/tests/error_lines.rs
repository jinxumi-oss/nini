//! Regression: the error notices of one failing turn must each own a line.
//!
//! A provider 429 makes one turn emit **four** error events in a row
//! (three retry notices + the terminal error). They used to be **merged
//! into a single transcript line**, because `push_assistant_raw` appends to
//! the previous `AssistantText` line — right for streaming prose
//! (`TextDelta`), wrong for error notices:
//!
//! ```text
//! [error] retrying after transient error (attempt 1, delay 2000ms)[error] retrying after transient error (attempt 2, delay 4000ms)[error] retrying after transient error (attempt 3, delay 8000ms)[error] provider error: api error (429): …
//! ```
//!
//! One unreadable row: the user cannot tell what happened. Error notices
//! must always start their own line.

use nini_tui::runtime::{AgentEventLite, AgentSink};
use nini_tui::state::{AppState, TranscriptLine};
use std::sync::Arc;

fn sink_for(
    tag: &str,
) -> (
    Arc<std::sync::Mutex<AppState>>,
    AgentSink,
    std::path::PathBuf,
) {
    let dir = std::env::temp_dir().join(format!("nini-error-lines-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let state = Arc::new(std::sync::Mutex::new(AppState::new("test-model")));
    state.lock().unwrap().session_init(dir.join("s.jsonl"));
    let (tx, _rx) = tokio::sync::watch::channel(false);
    let sink = AgentSink::new(Arc::clone(&state), tx);
    (state, sink, dir)
}

/// The assistant-text rows of the transcript, in order.
fn assistant_lines(state: &Arc<std::sync::Mutex<AppState>>) -> Vec<String> {
    state
        .lock()
        .unwrap()
        .transcript_state
        .lines
        .iter()
        .filter_map(|l| match l {
            TranscriptLine::AssistantText(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

const PROVIDER_ERROR: &str = "provider error: api error (429): request failed: 429 Too Many Requests: request frequency limit exceeded (code 11210)";

/// The headline: four notices in one turn → four rows, one notice each.
#[tokio::test]
async fn four_error_notices_each_get_their_own_line() {
    let (state, sink, dir) = sink_for("four");
    state.lock().unwrap().push_user("hello");

    for n in 1..=3u32 {
        sink.push(AgentEventLite::Error(format!(
            "retrying after transient error (attempt {n}, delay {}ms)",
            2000 * n
        )));
    }
    sink.push(AgentEventLite::Error(PROVIDER_ERROR.into()));

    let lines = assistant_lines(&state);
    assert_eq!(
        lines.len(),
        4,
        "every error notice needs its own row: {lines:?}"
    );
    for (i, l) in lines.iter().enumerate() {
        assert!(
            !(l.contains("retrying") && l.contains("provider error")),
            "row {i} merged two notices into one: {l}"
        );
    }
    assert!(lines[0].contains("attempt 1"), "{lines:?}");
    assert!(lines[1].contains("attempt 2"), "{lines:?}");
    assert!(lines[2].contains("attempt 3"), "{lines:?}");
    assert!(lines[3].contains("provider error"), "{lines:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The terminal failure owns its row too, and it must not swallow the
/// retry notices that came before it.
#[tokio::test]
async fn a_failed_turn_gets_its_own_line_and_keeps_the_earlier_ones() {
    let (state, sink, dir) = sink_for("failed");
    state.lock().unwrap().push_user("hello");

    sink.push(AgentEventLite::Error(
        "retrying after transient error (attempt 1, delay 2000ms)".into(),
    ));
    sink.push(AgentEventLite::TurnFailed(PROVIDER_ERROR.into()));

    let lines = assistant_lines(&state);
    assert_eq!(
        lines.len(),
        2,
        "the retry notice and the failure need one row each: {lines:?}"
    );
    assert!(lines[0].contains("retrying"), "{lines:?}");
    assert!(!lines[0].contains("provider error"), "{lines:?}");
    assert!(lines[1].contains("provider error"), "{lines:?}");
    assert!(!lines[1].contains("retrying"), "{lines:?}");

    let _ = std::fs::remove_dir_all(&dir);
}
