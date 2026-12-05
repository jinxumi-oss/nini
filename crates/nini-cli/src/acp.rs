//! v1.0.4: ACP (Agent Client Protocol) server — `nini acp`.
//!
//! Orca drives this over JSON-RPC 2.0 on stdio, one JSON object per line
//! (JSONL, no length prefix). The wire shapes below are the ones Orca's
//! ACP client actually parses — see
//! `/home/jin/opt/Orca/resources/app.asar.unpacked/out/main/chunks/antigravity-chat-route-BtkNi3oI.js`
//! (`yt` = initialize result, `zn` = session/update params, `tn` = prompt
//! result, `Vt` = session/new result).
//!
//! What Orca asks of an agent, in the order it asks:
//!
//! 1. `initialize` → `{protocolVersion: 1, agentCapabilities, agentInfo}`.
//!    `protocolVersion` must be exactly 1 (the client throws
//!    `Unsupported ACP protocol version` otherwise).
//! 2. `session/new` → the client sends `cwd` and `mcpServers`; the agent
//!    answers `{sessionId}`. **The `cwd` is the workspace**, so the agent's
//!    tools, system prompt and trust decision are built for *that*
//!    directory, not for the process's own.
//! 3. `session/prompt` → the user turn. The agent streams `session/update`
//!    notifications while it works and answers `{stopReason}`.
//! 4. `session/cancel` → a notification (no id, no answer) asking the
//!    running turn to stop.
//!
//! The client may also ask for `session/load` / `session/resume`, but only
//! when the agent advertises `loadSession` or `sessionCapabilities.resume`.
//! nini advertises neither, so the client always uses `session/new` —
//! which is the truth: nini's ACP surface starts a fresh agent per session
//! and keeps no ACP-side history.

use anyhow::{Context, Result};
use futures_util::StreamExt;
use nini_core::provider::Provider;
use nini_core::settings::{load_settings, load_user_models_json};
use nini_core::skills::{format_skills_for_prompt, load_skills};
use nini_core::{AbortHandle, Agent, AgentEvent, AgentMessage};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::AsyncBufReadExt;

use crate::{app, prompt_setup, provider_factory};

/// The ACP protocol version this server speaks.
///
/// Orca's client hard-checks it: `antigravity-chat-route-BtkNi3oI.js`
/// `initialize()` throws `Unsupported ACP protocol version: ${e.protocolVersion}`
/// for anything but 1.
const PROTOCOL_VERSION: u64 = 1;

/// One live ACP session.
///
/// The agent lives behind a mutex because a turn holds it borrowed for the
/// whole run (`Agent::run` borrows `&mut self`), and the abort handle lives
/// beside it rather than inside it: `session/cancel` has to reach a running
/// turn, and the turn holds the agent's lock.
struct AcpSession {
    agent: Arc<tokio::sync::Mutex<Agent>>,
    /// The abort handle of the turn that is running right now, if any.
    ///
    /// `AbortHandle` is a clone of the agent's own handle (both share one
    /// atomic flag), so aborting this copy interrupts the run — which is
    /// exactly what `Agent::abort_handle()` is for.
    abort: Arc<Mutex<Option<AbortHandle>>>,
    /// The workspace this session works in.
    #[allow(dead_code)]
    cwd: PathBuf,
}

/// The server's state: every session it has opened.
#[derive(Default)]
struct AcpState {
    sessions: HashMap<String, AcpSession>,
    /// Monotonic counter behind the session ids we mint.
    next_session: u64,
}

/// Everything a session needs to build its agent.
struct AcpContext {
    /// The provider every session talks to. One process, one provider: the
    /// credentials come from the same place for all of them.
    provider: Arc<dyn Provider>,
    /// The CLI's tool selection, applied per session.
    tool_cfg: app::AppConfig,
    /// The model every session talks to.
    model: String,
}

/// The writer every frame goes through.
///
/// Frames from a prompt turn and frames from the frame loop can interleave,
/// so the write of one line is atomic: the lock is held for the whole
/// line, and a line is written in one `write_all`.
#[derive(Clone)]
struct FrameWriter {
    out: Arc<Mutex<std::io::Stdout>>,
}

impl FrameWriter {
    fn new() -> Self {
        Self {
            out: Arc::new(Mutex::new(std::io::stdout())),
        }
    }

    /// Write one frame as a single line.
    fn write(&self, frame: &Value) {
        let mut line = match serde_json::to_string(frame) {
            Ok(line) => line,
            Err(err) => {
                eprintln!("[acp] could not serialize a frame: {err}");
                return;
            }
        };
        line.push('\n');
        let mut guard = match self.out.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Err(err) = guard.write_all(line.as_bytes()).and_then(|_| guard.flush()) {
            eprintln!("[acp] could not write a frame: {err}");
        }
    }

    /// Write a JSON-RPC success frame.
    fn respond(&self, id: &Value, result: Value) {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    /// Write a JSON-RPC error frame.
    fn error(&self, id: &Value, code: i64, message: &str) {
        self.write(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": message}
        }));
    }

    /// Send a `session/update` notification.
    ///
    /// A notification has no id: Orca's client routes it by method
    /// (`session/update`) and answers nothing.
    fn notify_update(&self, session_id: &str, update: Value) {
        self.write(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {"sessionId": session_id, "update": update}
        }));
    }
}

/// Run the ACP server on stdio until stdin closes.
///
/// Stdout is the transport: every frame is one JSON object on its own line.
/// Anything a human might want to read goes to stderr, because stdout
/// belongs to the protocol.
pub(crate) async fn run_acp(
    provider_name: &str,
    model_name: &str,
    tool_cfg: app::AppConfig,
) -> Result<()> {
    let user_models = load_user_models_json();
    let provider_impl = provider_factory::build_provider(
        provider_name,
        Vec::new(),
        &tool_cfg.fallback_keys,
        &tool_cfg.fallback_base_urls,
        tool_cfg.api_key.as_deref(),
        Some(&user_models),
    )?;
    let provider_impl: Arc<dyn Provider> = provider_impl;

    let context = AcpContext {
        provider: provider_impl,
        tool_cfg,
        model: model_name.to_string(),
    };
    let state = Arc::new(Mutex::new(AcpState::default()));
    let writer = FrameWriter::new();

    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await.context("read ACP frame")? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let frame: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(err) => {
                // A malformed frame is a protocol error, not a crash: report
                // it with a null id (the frame had no usable id) and keep going.
                eprintln!("[acp] malformed frame: {err}");
                writer.error(&Value::Null, -32700, "Parse error");
                continue;
            }
        };
        handle_frame(&frame, &context, &state, &writer).await;
    }
    Ok(())
}

/// Handle one frame.
async fn handle_frame(
    frame: &Value,
    context: &AcpContext,
    state: &Arc<Mutex<AcpState>>,
    writer: &FrameWriter,
) {
    let method = match frame.get("method").and_then(Value::as_str) {
        Some(method) => method,
        None => return,
    };
    let id = frame.get("id").cloned();
    let params = frame.get("params").cloned().unwrap_or(Value::Null);

    match method {
        "initialize" => {
            // `protocolVersion` must be 1. `agentCapabilities` and
            // `agentInfo` are optional in Orca's schema, but nini states
            // them: a client that asks "can this agent resume?" deserves an
            // answer, and the answer is no.
            writer.respond(
                &id.unwrap_or(Value::Null),
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "agentCapabilities": {
                        // nini starts a fresh agent per session and keeps no
                        // ACP-side history, so the client must never ask for
                        // a load or a resume.
                        "loadSession": false,
                        "promptCapabilities": {
                            "image": false,
                            "audio": false,
                            "embeddedContext": false
                        }
                    },
                    "agentInfo": {
                        "name": "nini",
                        "title": "nini",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            );
        }
        "authenticate" => {
            // nini has no ACP-level auth: the provider's own credentials
            // come from the environment, the same way they do for `nini -p`.
            writer.respond(&id.unwrap_or(Value::Null), json!({}));
        }
        "session/new" => {
            let cwd = params
                .get("cwd")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
            match build_session(&cwd, context) {
                Ok(session) => {
                    let session_id = {
                        let mut guard = lock(state);
                        guard.next_session += 1;
                        let id = format!("nini-acp-{}", guard.next_session);
                        guard.sessions.insert(id.clone(), session);
                        id
                    };
                    writer.respond(&id.unwrap_or(Value::Null), json!({"sessionId": session_id}));
                }
                Err(err) => {
                    eprintln!("[acp] could not start a session in {cwd:?}: {err}");
                    writer.error(
                        &id.unwrap_or(Value::Null),
                        -32603,
                        &format!("nini could not start a session in {cwd:?}: {err}"),
                    );
                }
            }
        }
        "session/prompt" => {
            let session_id = params
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let prompt = prompt_text(&params);
            let request_id = id.clone();
            // The turn runs in its own task so the frame loop keeps reading:
            // `session/cancel` arrives *while* the prompt is in flight, and
            // a server that only reads between turns never sees it.
            let state = state.clone();
            let writer = writer.clone();
            tokio::spawn(async move {
                let stop_reason = run_turn(&session_id, &prompt, &state, &writer).await;
                if let Some(request_id) = request_id {
                    writer.respond(&request_id, json!({"stopReason": stop_reason}));
                }
            });
        }
        "session/cancel" => {
            // A notification: no id, no answer. The turn's own
            // `session/prompt` is what answers.
            let session_id = params
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            abort_session(&session_id, state);
        }
        "session/close" => {
            let session_id = params
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            lock(state).sessions.remove(&session_id);
            writer.respond(&id.unwrap_or(Value::Null), json!({}));
        }
        "session/list" => {
            let sessions: Vec<String> = lock(state).sessions.keys().cloned().collect();
            writer.respond(&id.unwrap_or(Value::Null), json!({"sessions": sessions}));
        }
        "session/set_mode" | "session/set_model" => {
            // nini's model comes from its own settings, not from the chat's
            // composer. Acknowledge so the client does not treat it as an error.
            writer.respond(&id.unwrap_or(Value::Null), json!({}));
        }
        other => {
            // An unknown method is a protocol error Orca will surface.
            if id.is_some() {
                writer.error(
                    &id.unwrap_or(Value::Null),
                    -32601,
                    &format!("Method not found: {other}"),
                );
            }
        }
    }
}

/// Build the agent of one session, for the workspace Orca named.
///
/// The workspace decides the tools (a project trust decision is made per
/// directory) and the system prompt (the model is told which directory it
/// is in, so it uses relative paths).
fn build_session(cwd: &PathBuf, context: &AcpContext) -> Result<AcpSession> {
    let settings = load_settings(cwd);
    let skills = load_skills(cwd);
    let skills_prompt = format_skills_for_prompt(&skills.skills);
    let mut tools = app::build_run_tools(&context.tool_cfg, cwd);
    let (context_files, _diag, cerr) =
        app::load_context_files_for_run(cwd, context.tool_cfg.trusted, &context.tool_cfg);
    for err in &cerr {
        eprintln!("[nini] context file: {err}");
    }
    let system = prompt_setup::settings_to_system_prompt(
        &settings,
        cwd,
        &tools,
        &skills_prompt,
        &context_files,
    );
    let config =
        crate::demo::print_run_config(&context.tool_cfg, &settings, &context.model, system);
    // v1.1: the ACP door gets `task` too, otherwise an Orca session is less
    // capable than a terminal one on the same machine.
    crate::subagent::install(
        &mut tools,
        &context.tool_cfg,
        context.provider.clone(),
        &config,
    );
    let agent = Agent::new(context.provider.clone(), tools, config);
    Ok(AcpSession {
        agent: Arc::new(tokio::sync::Mutex::new(agent)),
        abort: Arc::new(Mutex::new(None)),
        cwd: cwd.clone(),
    })
}

/// Run one turn of the agent, streaming `session/update` as it goes.
///
/// Returns the ACP `stopReason`.
async fn run_turn(
    session_id: &str,
    prompt: &str,
    state: &Arc<Mutex<AcpState>>,
    writer: &FrameWriter,
) -> &'static str {
    let (agent, abort) = {
        let guard = lock(state);
        match guard.sessions.get(session_id) {
            Some(session) => (session.agent.clone(), session.abort.clone()),
            None => return "end_turn",
        }
    };

    let mut agent_guard = agent.lock().await;
    // A previous turn's abort must not abort this one: the flag is reset
    // before the handle is taken.
    agent_guard.reset_aborts();
    let handle = agent_guard.abort_handle();
    if let Ok(mut slot) = abort.lock() {
        *slot = Some(handle);
    }

    let mut stream = std::pin::pin!(agent_guard.run(AgentMessage::user(prompt)));
    let mut stop_reason = "end_turn";

    while let Some(event) = stream.next().await {
        match event {
            Ok(AgentEvent::TextDelta { text }) => {
                writer.notify_update(
                    session_id,
                    json!({
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": text}
                    }),
                );
            }
            Ok(AgentEvent::ThinkingDelta { text }) => {
                writer.notify_update(
                    session_id,
                    json!({
                        "sessionUpdate": "agent_thought_chunk",
                        "content": {"type": "text", "text": text}
                    }),
                );
            }
            Ok(AgentEvent::ToolCallStart { id, name }) => {
                writer.notify_update(
                    session_id,
                    json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": id,
                        "title": name,
                        "kind": tool_kind(&name),
                        "status": "pending"
                    }),
                );
            }
            Ok(AgentEvent::ToolExecutionStart { id, name }) => {
                writer.notify_update(
                    session_id,
                    json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": id,
                        "title": name,
                        "status": "in_progress"
                    }),
                );
            }
            Ok(AgentEvent::ToolResult { id, name, output }) => {
                let failed = output.is_error;
                writer.notify_update(
                    session_id,
                    json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": id,
                        "title": name,
                        "status": if failed { "failed" } else { "completed" },
                        "content": [{
                            "type": "content",
                            "content": {"type": "text", "text": output.content}
                        }]
                    }),
                );
            }
            Ok(AgentEvent::TurnEnd {
                stop_reason: reason,
                ..
            }) => {
                stop_reason = match reason.as_str() {
                    "max_tokens" => "max_tokens",
                    "refusal" => "refusal",
                    _ => "end_turn",
                };
            }
            Ok(AgentEvent::Aborted) => {
                stop_reason = "cancelled";
            }
            Ok(AgentEvent::Error { message }) => {
                eprintln!("[acp] agent error: {message}");
            }
            Err(err) => {
                eprintln!("[acp] agent error: {err}");
            }
            _ => {}
        }
    }
    // `stream` is a `Pin<&mut …>` from `std::pin::pin!`; the underlying
    // stream is released with `agent_guard`'s scope, so an explicit
    // `drop(stream)` had no effect (clippy: mem::drop on a non-Drop type).

    if let Ok(mut slot) = abort.lock() {
        *slot = None;
    }
    stop_reason
}

/// Abort the turn running in a session.
fn abort_session(session_id: &str, state: &Arc<Mutex<AcpState>>) {
    let handle = {
        let guard = lock(state);
        guard
            .sessions
            .get(session_id)
            .and_then(|session| session.abort.lock().ok().and_then(|slot| slot.clone()))
    };
    if let Some(handle) = handle {
        handle.abort();
    }
}

/// The user's turn as text.
///
/// ACP's prompt is a list of content blocks; nini's agent takes one user
/// message. Text blocks are concatenated, and a block of another kind
/// (an image, say) is noted rather than silently dropped.
fn prompt_text(params: &Value) -> String {
    let blocks = params
        .get("prompt")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut parts: Vec<String> = Vec::new();
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "text" {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    parts.push(text.to_string());
                }
            }
        } else if !kind.is_empty() {
            parts.push(format!("[{kind} content not supported by nini]"));
        }
    }
    parts.join("\n")
}

/// The ACP tool kind for a nini tool name.
///
/// ACP's `kind` vocabulary is fixed (`read`, `edit`, `delete`, `move`,
/// `search`, `execute`, `think`, `fetch`, `switch_mode`, `other`), so a
/// nini tool name is mapped onto it.
fn tool_kind(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("read") || lower.contains("cat") || lower.contains("glob") {
        "read"
    } else if lower.contains("edit") || lower.contains("write") || lower.contains("patch") {
        "edit"
    } else if lower.contains("delete") || lower.contains("remove") {
        "delete"
    } else if lower.contains("move") || lower.contains("rename") {
        "move"
    } else if lower.contains("search") || lower.contains("grep") {
        "search"
    } else if lower.contains("fetch") || lower.contains("web") {
        "fetch"
    } else if lower.contains("bash") || lower.contains("shell") || lower.contains("exec") {
        "execute"
    } else if lower.contains("think") {
        "think"
    } else {
        "other"
    }
}

/// Lock the state, ignoring a poisoned mutex.
///
/// A poisoned mutex means another thread panicked while holding it. The
/// state is a map of sessions; a panic in one turn must not take the
/// server down.
fn lock(state: &Arc<Mutex<AcpState>>) -> std::sync::MutexGuard<'_, AcpState> {
    match state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}
