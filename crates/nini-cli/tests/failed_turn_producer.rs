//! invariant: a failed turn must have a producer.
//!
//! # The invariant
//!
//! `AgentEventLite::TurnFailed` is the only lite event that records a
//! failed turn in the **session file**. Its consumer arm in
//! `nini-tui/src/runtime.rs` calls `session_append_turn_error(&message)`
//! followed by `session_flush()`, i.e. the failed turn is written to
//! disk with `stopReason=error` + `errorMessage`.
//!
//! `AgentEventLite::Error` is a *different* thing: it is documented as
//! "transient notices that are not failures" (the "retrying after a
//! transient error" line). Its consumer arm only calls
//! `push_error_line(...)` — transcript-only, nothing is flushed to the
//! session file.
//!
//! The `Err(e) =>` arm of the agent-event stream in `crates/nini-cli/
//! src/app.rs` is the arm that receives `agent.run()`'s
//! `Err(AgentError::Provider(..))` after the provider's retry budget is
//! exhausted (HTTP 429 and friends). So **that** arm is the only
//! production point that can make a failed turn leave a trace in the
//! session file, and it must push `TurnFailed` — not `Error`. Pushing
//! `Error` there leaves the session file empty of the failure: the turn
//! is gone the moment the user resumes, and the conversation looks like
//! it never happened.
//!
//! # Why nothing asserted it
//!
//! A variant nobody pushes is not a crash, not a lint and not a type
//! error — exactly like the sibling invariant
//! `crates/nini-cli/tests/stop_reason_producer.rs` (invariant 8744ceb5)
//! for `StopReason`. The consumer half was fully built and tested
//! (`nini-tui/tests/r2h_turn_error.rs` pushes `TurnFailed` by hand and
//! asserts the session file gets the error), the producer half was
//! missing, and the whole suite stayed green while the feature did
//! nothing.
//!
//! # Why this file reads the source instead of calling a function
//!
//! `run_tui` lives in `pub(crate) async fn run_tui` inside
//! `src/app.rs`, which is part of the **binary** target; the crate's
//! lib target (`src/lib.rs`) only exposes `provider_factory`, so no
//! integration test can call the arm. Spawning the TUI against a
//! provider that returns 429 three times would be a slow, flaky
//! stand-in for a one-line structural fact. So this file parses the arm
//! out of `src/app.rs` and asserts its shape — which is exactly the
//! property that regressed.

const APP_RS: &str = include_str!("../src/app.rs");

/// The stderr notice the failing-run arm must keep: the transcript
/// guard turns it into a notice, and it is the only place the raw
/// provider error is shown outside the TUI's own rendering.
const STDERR_MARKER: &str = "eprintln!(\"[nini] agent stream error: {e}\")";

/// Extract the body of every match arm whose pattern text is `needle`:
/// from the `{` that opens its **block** to its matching `}`. The `=>`
/// is the anchor, because a struct-pattern arm's own braces come before
/// it.
fn arm_bodies(needle: &str) -> Vec<String> {
    let bytes = APP_RS.as_bytes();
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = APP_RS[from..].find(needle) {
        let start = from + rel;
        from = start + needle.len();
        let arrow = from;
        let Some(rel_open) = APP_RS[arrow..].find('{') else {
            continue;
        };
        let open = arrow + rel_open;
        let mut depth = 0usize;
        for (i, b) in bytes.iter().enumerate().skip(open) {
            match b {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        out.push(APP_RS[open..=i].to_string());
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// The arm body with its `//` comment lines removed.
///
/// The assertions below are about the code, not about prose: a comment
/// that happens to mention `AgentEventLite::Error(` must not decide
/// whether the arm produces a transient notice.
fn code_only(arm: &str) -> String {
    arm.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The one match arm that receives a failed `agent.run()`: the `Err(e)`
/// arm that reports an agent stream error.
fn failing_run_arm() -> String {
    let arms: Vec<String> = arm_bodies("Err(e) =>")
        .into_iter()
        .filter(|body| body.contains("agent stream error"))
        .collect();
    assert_eq!(
        arms.len(),
        1,
        "expected exactly one `Err(e) =>` arm reporting an agent stream \
         error, found {} — the arm this file pins has moved or split:\n{:#?}",
        arms.len(),
        arms
    );
    arms.into_iter().next().expect("checked above")
}

/// The heart of it: the arm that receives a failed run must produce a
/// `TurnFailed`, because that is the only event that writes the failed
/// turn into the session file.
#[test]
fn the_failed_run_arm_produces_a_turn_failed() {
    let arm = failing_run_arm();
    let code = code_only(&arm);
    assert!(
        code.contains("AgentEventLite::TurnFailed("),
        "the failed-run arm no longer pushes `AgentEventLite::TurnFailed` — \
         a turn that failed (e.g. the provider's 429 retry budget \
         exhausted) leaves no trace in the session file, so a resumed \
         session looks like the turn never happened:\n{arm}"
    );
}

/// And it must not produce a plain `Error`: `Error` is the transient
/// notice ("retrying after a transient error"), transcript-only, so
/// pushing it here is the very defect this file pins.
#[test]
fn the_failed_run_arm_does_not_produce_a_transient_error() {
    let arm = failing_run_arm();
    let code = code_only(&arm);
    assert!(
        !code.contains("AgentEventLite::Error("),
        "the failed-run arm pushes `AgentEventLite::Error` — that variant is \
         a transient notice, it never reaches the session file, so the \
         failed turn is lost on resume:\n{arm}"
    );
}

/// The stderr notice is not the fix, it is the companion: it tells the
/// user *now* (the transcript guard turns it into a notice), while
/// `TurnFailed` is what makes it survive the session. Dropping it would
/// lose the error message entirely.
#[test]
fn the_failed_run_arm_still_reports_the_error_on_stderr() {
    let arm = failing_run_arm();
    let code = code_only(&arm);
    assert!(
        code.contains(STDERR_MARKER),
        "the failed-run arm no longer prints {STDERR_MARKER:?} — the raw \
         provider error must still reach the user:\n{arm}"
    );
}
