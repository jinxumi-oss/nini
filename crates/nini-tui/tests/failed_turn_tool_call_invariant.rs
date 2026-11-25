//! A failed turn must not leave a `tool_use` without its `tool_result`.
//!
//! The session format's invariant is that every `tool_use` in an
//! assistant message has a matching `tool_result` — the pair is what
//! binds a result back to its call on resume (`p01_persist.rs`).
//!
//! A turn that fails **mid-stream** breaks that pairing: the model has
//! already announced the tool call (`ToolCallStart` lands in
//! `pending_assistant.tool_calls`), but the agent's error path returns
//! before the straggler completion that would run the unfinished calls
//! (`nini-core/src/agent.rs`: the `Err(...)` propagates out of `run()`,
//! the straggler block below the stream loop is never reached). The tool
//! therefore never runs and no `tool_result` will ever exist.
//!
//! `session_flush_assistant(Some(...))` — the `TurnFailed` branch of
//! `runtime.rs` — used to write those pending calls into the failed
//! assistant message, so the session file ended up with a call that had
//! no result. The old path (`session_append_turn_error`) wrote an empty
//! message and dropped the pending call, which kept the invariant; the
//! fix keeps the prose **and** the invariant.

use nini_tui::runtime::{AgentEventLite, AgentSink};
use nini_tui::state::AppState;
use std::sync::Arc;

/// The same helper `r2h_turn_error.rs` opens with: a state with a
/// session file, and a sink that pushes events into it.
fn sink_for(
    tag: &str,
) -> (
    Arc<std::sync::Mutex<AppState>>,
    AgentSink,
    std::path::PathBuf,
) {
    let dir = std::env::temp_dir().join(format!(
        "nini-failed-turn-call-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let state = Arc::new(std::sync::Mutex::new(AppState::new("test-model")));
    state.lock().unwrap().session_init(dir.join("s.jsonl"));
    let (tx, _rx) = tokio::sync::watch::channel(false);
    let sink = AgentSink::new(Arc::clone(&state), tx);
    (state, sink, dir)
}

/// The session file as it landed on disk, one JSON value per line.
///
/// The flush is a background thread (`session_flush`), so the file is
/// read once it carries the failed turn (bounded wait, not a fixed
/// sleep).
fn session_lines(path: &std::path::Path) -> Vec<String> {
    for _ in 0..40 {
        let raw = std::fs::read_to_string(path).unwrap_or_default();
        let lines: Vec<String> = raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.to_string())
            .collect();
        if lines.iter().any(|l| l.contains("\"stopReason\":\"error\"")) {
            return lines;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.to_string())
        .collect()
}

/// The headline: a tool call that never ran must not reach the file.
#[tokio::test]
async fn a_failed_turn_does_not_write_the_tool_call_it_never_ran() {
    let (state, sink, dir) = sink_for("call-only");
    state.lock().unwrap().push_user("read the config");
    sink.push(AgentEventLite::ToolCallStart {
        id: "call-never-runs".into(),
        name: "read".into(),
    });
    sink.push(AgentEventLite::TurnFailed("boom".into()));
    state.lock().unwrap().session_flush();

    let lines = session_lines(&dir.join("s.jsonl"));
    let joined = lines.join("\n");

    assert!(
        !joined.contains("toolCall"),
        "the failed turn must not write a tool call that has no result: {joined}"
    );
    assert!(
        !joined.contains("tool_use"),
        "nor a tool_use in any spelling: {joined}"
    );
    assert!(
        !joined.contains("call-never-runs"),
        "the call's id must not reach the session file: {joined}"
    );

    // The failure itself must still be there: an assistant message with
    // no content, `stopReason: error` and the error text.
    let errors: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("\"stopReason\":\"error\""))
        .collect();
    assert_eq!(
        errors.len(),
        1,
        "exactly one failed-turn message must be recorded: {lines:?}"
    );
    assert!(
        errors[0].contains("\"errorMessage\":\"boom\""),
        "and it must carry the error text: {}",
        errors[0]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The prose of a failed turn is kept; the call it never ran is not.
#[tokio::test]
async fn a_failed_turn_keeps_the_prose_and_drops_the_unfinished_call() {
    let (state, sink, dir) = sink_for("prose-and-call");
    state.lock().unwrap().push_user("read the config");
    sink.push(AgentEventLite::TextDelta("我先读一下配置".into()));
    sink.push(AgentEventLite::ToolCallStart {
        id: "call-never-runs".into(),
        name: "read".into(),
    });
    sink.push(AgentEventLite::TurnFailed("boom".into()));
    state.lock().unwrap().session_flush();

    let lines = session_lines(&dir.join("s.jsonl"));
    let joined = lines.join("\n");

    let with_prose: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("我先读一下配置"))
        .collect();
    assert_eq!(
        with_prose.len(),
        1,
        "the streamed prose must reach the session file exactly once: {lines:?}"
    );
    assert!(
        with_prose[0].contains("\"stopReason\":\"error\""),
        "in the same message that carries the error: {}",
        with_prose[0]
    );
    assert!(
        with_prose[0].contains("\"errorMessage\":\"boom\""),
        "and that message must carry the error text: {}",
        with_prose[0]
    );

    assert!(
        !joined.contains("toolCall"),
        "the unfinished call must not be written next to the prose: {joined}"
    );
    assert!(!joined.contains("call-never-runs"), "nor its id: {joined}");

    let _ = std::fs::remove_dir_all(&dir);
}
