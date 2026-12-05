//! What `/resume` puts back into the TUI state.
//!
//! A resumed session used to restore exactly two things — the history and the
//! session id — and leave the rest describing whatever was on screen before:
//! the model came from the process start, and the token counters carried the
//! previous conversation's numbers. Both are visible in the status bar, and
//! the model is more than visible: it is what the next request goes out with.
//!
//! These drive `AppState::session_load` directly, because that is the one
//! door both `/resume <n>` and the session picker go through
//! (`commands/dispatch.rs`, `runtime.rs`).

use nini_tui::state::AppState;
use std::path::{Path, PathBuf};

/// Write a session with the given `model_change` entries, in order.
fn seed(dir: &Path, id: &str, models: &[&str]) -> PathBuf {
    let path = dir.join("agent/sessions/proj/resume.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut out = String::new();
    out.push_str(&format!(
        "{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\
         \"timestamp\":\"2026-01-01T00:00:00.000Z\",\"cwd\":\"/tmp/proj\"}}\n"
    ));
    out.push_str(
        "{\"type\":\"message\",\"id\":\"msg_1\",\"parentId\":null,\
         \"timestamp\":\"2026-01-01T00:00:01.000Z\",\
         \"message\":{\"role\":\"user\",\"content\":\"hello\",\"timestamp\":1767225601000}}\n",
    );
    for (i, model) in models.iter().enumerate() {
        out.push_str(&format!(
            "{{\"type\":\"model_change\",\"id\":\"mc_{i}\",\"parentId\":null,\
             \"timestamp\":\"2026-01-01T00:00:0{}.000Z\",\
             \"provider\":\"sapis\",\"modelId\":\"{model}\"}}\n",
            i + 2
        ));
    }
    std::fs::write(&path, out).unwrap();
    path
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nini-resume-state-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn model_changes(state: &AppState) -> Vec<String> {
    let arc = state.session_state.session.clone().expect("a session");
    let guard = nini_tui::state::lock_session(&arc);
    guard
        .entries
        .iter()
        .filter_map(|e| match e {
            nini_core::SessionEntry::ModelChange(m) => Some(m.model_id.clone()),
            _ => None,
        })
        .collect()
}

/// The last `model_change` is the model the session was running.
#[test]
fn resuming_restores_the_model_the_session_was_last_run_with() {
    let dir = scratch("model");
    let path = seed(&dir, "u_model", &["model-a", "model-b"]);

    let mut state = AppState::new("model-from-startup");
    assert_eq!(state.model_state.model, "model-from-startup");

    state.session_load(path).expect("the session loads");

    assert_eq!(
        state.model_state.model, "model-b",
        "the resumed session must continue on its own model, not the startup one"
    );
    assert_eq!(
        model_changes(&state),
        vec!["model-a", "model-b"],
        "resuming is not a model change — it must not append an entry"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A session with no `model_change` (an older file) keeps the process model.
#[test]
fn a_session_without_a_model_change_keeps_the_current_model() {
    let dir = scratch("no-model");
    let path = seed(&dir, "u_no_model", &[]);

    let mut state = AppState::new("model-from-startup");
    state.session_load(path).expect("the session loads");
    assert_eq!(state.model_state.model, "model-from-startup");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The fallback provider has no model at all: resuming must not paint a
/// model name over it (that is the lie the "no model" state exists to stop).
#[test]
fn a_broken_provider_keeps_the_no_model_state() {
    let dir = scratch("fallback");
    let path = seed(&dir, "u_fallback", &["model-a"]);

    let mut state = AppState::new("test-model");
    state.model_state.model = "no model".to_string();
    state.provider_fallback_reason = Some("OPENAI_API_KEY is not set".to_string());

    state.session_load(path).expect("the session loads");
    assert_eq!(
        state.model_state.model, "no model",
        "a session's model must not hide a provider that never started"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Token counters describe one conversation; resuming starts another.
#[test]
fn resuming_resets_the_token_counters() {
    let dir = scratch("tokens");
    let path = seed(&dir, "u_tokens", &[]);

    let mut state = AppState::new("test-model");
    state.run_state.tokens.input = 41_000;
    state.run_state.tokens.output = 3_200;

    state.session_load(path).expect("the session loads");
    assert_eq!(state.run_state.tokens.input, 0, "stale input tokens");
    assert_eq!(state.run_state.tokens.output, 0, "stale output tokens");

    let _ = std::fs::remove_dir_all(&dir);
}

/// `/model` records the change, once per distinct model.
#[test]
fn setting_the_model_writes_one_model_change_entry() {
    let dir = scratch("record");
    let path = seed(&dir, "u_record", &[]);

    let mut state = AppState::new("test-model");
    state.session_load(path).expect("the session loads");
    assert!(model_changes(&state).is_empty(), "nothing recorded yet");

    state.set_model("sapis/mimo");
    assert_eq!(model_changes(&state), vec!["sapis/mimo"]);

    // The same model twice is not two changes.
    state.set_model("sapis/mimo");
    assert_eq!(
        model_changes(&state),
        vec!["sapis/mimo"],
        "a repeated /model must not grow the session"
    );

    state.set_model("deepseek/deepseek-v4-flash");
    assert_eq!(
        model_changes(&state),
        vec!["sapis/mimo", "deepseek/deepseek-v4-flash"],
        "a real change is a new entry, so a resume can find it"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
/// The switch is said out loud, and it survives the transcript rebuild.
#[test]
fn a_restored_model_is_announced_in_the_transcript() {
    let dir = scratch("notice");
    let path = seed(&dir, "u_notice", &["model-b"]);

    let mut state = AppState::new("model-from-startup");
    state.session_load(path).expect("the session loads");

    let text: Vec<String> = state
        .transcript_state
        .lines
        .iter()
        .map(|l| format!("{l:?}"))
        .collect();
    let joined = text.join("\n");
    assert!(
        joined.contains("session model: model-b"),
        "the resumed model must be visible: {joined}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
