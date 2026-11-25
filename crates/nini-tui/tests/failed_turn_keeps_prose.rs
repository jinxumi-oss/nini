//! A turn that failed **mid-stream** must keep the prose it already produced.
//!
//! The prose of a running turn lives only in
//! `AppState.session_state.pending_assistant.text` (`state.rs`, P0.1
//! buffer). `TurnEnd` flushes it (`session_flush_assistant`), but the
//! `TurnFailed` branch only wrote an *empty* assistant message carrying
//! `stopReason: error` — the words the provider had already streamed were
//! dropped on the floor. Reloading the session showed a turn that had
//! produced nothing at all.
//!
//! Pi puts both in the **same** message: the error is attached to the
//! message that is being accumulated
//! (`references/pi-0.85.1/dist/api/pi-messages.js:107-113` —
//! `Object.assign(partial, { stopReason: event.reason, errorMessage:
//! event.errorMessage, ... })`). So: one assistant message, prose + error.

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
    let dir = std::env::temp_dir().join(format!("nini-failed-turn-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("s.jsonl");
    let state = Arc::new(std::sync::Mutex::new(AppState::new("test-model")));
    state.lock().unwrap().session_init(path.clone());
    let (tx, _rx) = tokio::sync::watch::channel(false);
    let sink = AgentSink::new(Arc::clone(&state), tx);
    (state, sink, path)
}

/// The session file as it landed on disk, one JSON value per line.
fn session_lines(path: &std::path::Path) -> Vec<String> {
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.to_string())
        .collect()
}

/// The headline: the words the provider already streamed are in the file,
/// in the same message that carries the error.
#[tokio::test]
async fn a_failed_turn_keeps_the_prose_it_streamed() {
    let (state, sink, path) = sink_for("prose");
    {
        let mut g = state.lock().unwrap();
        g.push_user("say something long");
    }
    sink.push(AgentEventLite::TextDelta("已经说了一半".into()));
    sink.push(AgentEventLite::TurnFailed(
        "provider error: api error (429)".into(),
    ));
    state.lock().unwrap().session_flush();
    std::thread::sleep(std::time::Duration::from_millis(150));

    let lines = session_lines(&path);
    let with_prose: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("已经说了一半"))
        .collect();
    assert!(
        with_prose.len() == 1,
        "the streamed prose must reach the session file exactly once: {lines:?}"
    );
    let entry = with_prose[0];
    assert!(
        entry.contains("\"stopReason\":\"error\""),
        "that same message must say the turn failed: {entry}"
    );
    assert!(
        entry.contains("\"errorMessage\":\"provider error: api error (429)\""),
        "and carry the error text: {entry}"
    );

    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// No prose, no change: a turn that produced nothing still records the
/// failure the way it always has (an assistant message with no content and
/// `stopReason: error`).
#[tokio::test]
async fn a_failed_turn_without_prose_still_records_the_error() {
    let (state, sink, path) = sink_for("no-prose");
    {
        let mut g = state.lock().unwrap();
        g.push_user("do the thing");
    }
    sink.push(AgentEventLite::TurnFailed("503 service unavailable".into()));
    state.lock().unwrap().session_flush();
    std::thread::sleep(std::time::Duration::from_millis(150));

    let lines = session_lines(&path);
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
        errors[0].contains("\"errorMessage\":\"503 service unavailable\""),
        "and it must carry the error text: {}",
        errors[0]
    );

    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// A resumed session must show both the failure and the prose that came
/// before it.
#[tokio::test]
async fn a_reloaded_failed_turn_shows_the_error_and_the_prose() {
    let (state, sink, path) = sink_for("reload");
    {
        let mut g = state.lock().unwrap();
        g.push_user("say something long");
    }
    sink.push(AgentEventLite::TextDelta("已经说了一半".into()));
    sink.push(AgentEventLite::TurnFailed(
        "provider error: api error (429)".into(),
    ));
    state.lock().unwrap().session_flush();
    std::thread::sleep(std::time::Duration::from_millis(150));

    let mut fresh = AppState::new("test-model");
    fresh.session_load(path.clone()).expect("must load");

    let notice = fresh.transcript_state.lines.iter().find_map(|l| match l {
        TranscriptLine::StopNotice(s) => Some(s.clone()),
        _ => None,
    });
    assert!(
        notice
            .as_deref()
            .map(|s| s.contains("provider error: api error (429)"))
            .unwrap_or(false),
        "the resumed session must say the turn failed and why. Got {notice:?}"
    );

    let prose = fresh.transcript_state.lines.iter().find_map(|l| match l {
        TranscriptLine::AssistantText(s) => Some(s.clone()),
        _ => None,
    });
    assert!(
        prose
            .as_deref()
            .map(|s| s.contains("已经说了一半"))
            .unwrap_or(false),
        "and the prose the provider had already streamed must still be there. Got {prose:?}"
    );

    // v0.17: the error notice goes **after** the prose, the way Pi renders
    // it (`assistant-message.ts:172-193` — "show after partial content").
    // The notice used to be pushed before the content, so a resumed
    // session read as "why it stopped" and only then "what it said".
    let prose_at =
        fresh.transcript_state.lines.iter().position(
            |l| matches!(l, TranscriptLine::AssistantText(s) if s.contains("已经说了一半")),
        );
    let notice_at =
        fresh.transcript_state.lines.iter().position(
            |l| matches!(l, TranscriptLine::StopNotice(s) if s.contains("provider error")),
        );
    assert!(
        matches!((prose_at, notice_at), (Some(p), Some(n)) if p < n),
        "the prose must come before the error notice. prose_at={prose_at:?} notice_at={notice_at:?}"
    );

    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
