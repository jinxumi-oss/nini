//! TUI runtime: alternate screen + raw mode + event loop + agent integration.
//!
//! Two main pieces:
//! - [`run_loop`]: drives the terminal in async mode, handles keystrokes
//!   and triggers redraws.
//! - [`AgentTask`]: spawned on Submit, runs the agent and pushes events
//!   into the shared state via [`AgentSink`].
#![allow(unused_mut)] // render/runtime use mut bindings for future hook points

use crate::keys::{resolve, Key, KeyAction};
use crate::render::render_frame_with_theme;
use crate::selector::SelectorItem;
use crate::state::{AppState, RunMode, TranscriptLine};
use anyhow::Result;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyEvent, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use std::io::{stdout, Stdout};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

/// P1-5 (frame throttling): minimum interval between two actual frame
/// redraws (`terminal.draw` calls). State updates stay immediate — only
/// the full redraw is coalesced into this beat, so streaming events keep
/// repainting state (cheap snapshot + clone) but never flood the terminal
/// buffer with a full redraw per event.
/// 16 ms keeps 60 fps responsiveness for interactive key/mouse input;
/// it is also a conservative ceiling for the streaming path.
const FRAME_THROTTLE_MS: u64 = 16;

use tokio::task::JoinHandle;

/// Handle to the live TUI state, shared between the runtime loop and the
/// agent task. The runtime owns the state; the agent task borrows it.
pub type SharedState = Arc<Mutex<AppState>>;

/// Builder: `SharedState::new(state)` produces an `Arc<Mutex<AppState>>`.
pub fn shared_state(state: AppState) -> SharedState {
    Arc::new(Mutex::new(state))
}

/// Which of Pi's two queues a message goes into.
///
/// Pi: `agent-session.ts#_steeringMessages` (steer) 与
/// `agent-session.ts#_followUpMessages` (followUp)。
/// 差别在**什么时候被消费**：steer 在下一轮模型调用前就插进当前这一轮；
/// followUp 等 agent 本来要停下时才取。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueKind {
    /// Pi's steering queue — the message joins the turn that is running
    /// right now.
    Steer,
    /// Pi's follow-up queue — the message waits until this turn is over.
    FollowUp,
}

impl QueueKind {
    /// The word the status line uses for this queue.
    ///
    /// Pi lists the two queues **separately** ("Steering:" / "Follow-up:",
    /// `interactive-mode.ts#updatePendingMessagesDisplay`), so nini's
    /// status line says which queue a message went into.
    fn label(self) -> &'static str {
        match self {
            QueueKind::Steer => "steer",
            QueueKind::FollowUp => "follow-up",
        }
    }
}

/// v0.9.1: acquire the shared state **without inheriting a poisoned
/// lock**.
///
/// The runtime had 28 `lock_state(&shared)` calls. A `Mutex` is
/// poisoned when a thread panics while holding it, and a poisoned mutex
/// makes *every* subsequent `lock()` return `Err`. So a single panic
/// anywhere in the state — a `no session` path, a formatting bug, an
/// arithmetic overflow (this release fixed three of those) — turned the
/// TUI into a panic loop: every subsequent frame, at the very first
/// `lock().unwrap()` on the render path, panicked again, and the user
/// was left staring at a frozen or blank terminal with no way out short
/// of killing the process.
///
/// A poisoned lock means "some state may be inconsistent", not "the
/// state is unreadable". The TUI re-derives almost everything it draws
/// from `AppState`'s own fields, and the failure mode of proceeding is a
/// transient glitch, while the failure mode of panicking is a dead
/// application. So: recover the guard and carry on.
///
/// This is why the failures above were survivable at all — but they were
/// survivable *until the next keypress*.
pub fn lock_state(shared: &SharedState) -> std::sync::MutexGuard<'_, AppState> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// Push a system notice into the transcript.
///
/// v0.10.3: the TUI used to write these to stderr, which is the
/// alternate screen while the TUI runs — the message landed on top of
/// the painted frame and read as garbage. A notice is a row in the
/// transcript instead: readable, scrollable, and unmistakably not model
/// output.
fn push_notice(shared: &SharedState, msg: impl Into<String>) {
    lock_state(shared).push_notice(msg);
}

/// Push a **batch** of system notices into the transcript.
///
/// v0.10.x: the guard's pending lines used to be pushed one at a time,
/// each through its own `Arc::make_mut(&mut transcript_state)`.
///
/// The honest version of what that cost: `Arc::make_mut` copies the
/// transcript only when another clone of it is still alive, and in the
/// drain path none is (the previous frame's snapshot has been dropped
/// by then) — so the per-line form copied nothing in practice. The
/// batch form is not a measured speed-up; it is an upper bound (at
/// most one copy-on-write per drain instead of one per line) and one
/// operation on the transcript instead of N.
fn push_notices(shared: &SharedState, msgs: Vec<String>) {
    if msgs.is_empty() {
        return;
    }
    lock_state(shared).push_notices(msgs);
}

/// v0.11 (X): watchdog 异常分支的显式终止通知文案（**纯函数**）。
///
/// 当 agent 任务异常结束（未产生正常 Done）时，watchdog 除了复位状态，
/// 还要向 transcript 推一条用户可见的终止通知，否则「断开后完全静止、
/// 无回复」。文案生成抽成纯函数：只接收「异常类型 + 原因」，返回通知
/// 文案，不碰任何状态、不产生副作用，便于后续单独测试。
#[derive(Debug, Clone)]
enum WatchdogStopReason {
    /// 正常结束路径但没走到 Done（驱动没承诺正常结束）。
    NoDone,
    /// 任务 panic（携带 panic 信息）。
    Panicked(String),
}

/// watchdog 异常分支的显式终止通知文案（纯函数：只接收输入、返回文案）。
fn watchdog_stop_notice(reason: &WatchdogStopReason) -> String {
    match reason {
        WatchdogStopReason::NoDone => {
            "agent run stopped: the agent task ended without a Done event".to_string()
        }
        WatchdogStopReason::Panicked(msg) => {
            format!("agent run stopped: the agent task panicked ({msg})")
        }
    }
}

/// A trimmed-down agent event for cross-task delivery. Avoids leaking
/// `nini_core::AgentEvent` (and its `AgentError`/`Provider` dependencies)
/// across the spawn boundary.
#[derive(Debug, Clone)]
pub enum AgentEventLite {
    TextDelta(String),
    /// v0.8: reasoning content from the model (inside `<think>`).
    /// Renders with dim/italic style in the transcript (Pi-style).
    ThinkingDelta(String),
    ToolCallStart {
        id: String,
        name: String,
    },
    /// B20 — the tool is **about to execute**.
    ///
    /// Distinct from [`AgentEventLite::ToolCallStart`], which fires when
    /// the MODEL announces the call. Pi has the same two moments
    /// (`agent-loop.ts:487` / `:431`): `tool_execution_start` is the
    /// "we are running it now" signal, and in a sequential batch it
    /// arrives interleaved with the results
    /// (`start(A), end(A), start(B), end(B)`).
    ///
    /// The TUI keeps the id in `UiState::executing_tools` so the
    /// renderer can tell the running call apart from the queued ones.
    ToolExecutionStart {
        id: String,
        name: String,
    },
    ToolCallStop {
        id: String,
        args: String,
    },
    ToolResult {
        id: String,
        name: String,
        ok: bool,
        content: String,
        details: Option<serde_json::Value>,
        /// Wall-clock duration of the tool execution in milliseconds.
        /// Surfaced in the transcript as `Took N.Ns` (Pi-style) so
        /// the user can see how long each tool took.
        duration_ms: u64,
    },
    TurnEnd,
    /// v0.10 (R2h): the run returned an error, so the turn produced no
    /// assistant message at all.
    ///
    /// Distinct from `Error`, which is also used for transient notices
    /// ("retrying after transient error") that are not failures. A failed
    /// turn used to leave no trace in the session: `run()` returns `Err`,
    /// the driver pushes `Error`, and that path renders transcript-only, so
    /// a resumed session showed a conversation that had silently lost its
    /// last turn.
    TurnFailed(String),
    Error(String),
    /// v0.8.4 (ux-001): non-success stop reason surfaced at the end of
    /// an assistant turn. Mirrors Pi's `AssistantMessageComponent`
    /// end-of-turn notice ("Response was truncated before completion."
    /// / "Operation aborted" / "Error: …"). The string is a
    /// human-readable label that already maps to a friendly message.
    StopReason(String),
    /// v0.10 (R2e): tokens only. The cost used to travel as a third field,
    /// which `app.rs` filled with a hardcoded `0.0` - so `run_state.cost_usd`
    /// never moved and `render.rs`, which shows the cost pill only when
    /// `cost_usd > 0.0`, never showed one.
    ///
    /// Pricing moved here instead. The TUI is what knows the selected
    /// model, and the catalog is what knows its rates, so the two are in the
    /// same process and the arithmetic is testable through the sink. Sending
    /// a precomputed number across a boundary made it possible for that
    /// number to be a constant, which is exactly what happened.
    /// `input`, `output`, `cache_read`, `cache_write`.
    ///
    /// v0.10 (fix): the cache half was dropped on the floor. Pi prices and
    /// budgets a turn with `calculateContextTokens(usage) = totalTokens ||
    /// input + output + cacheRead + cacheWrite` (`compaction/compaction.ts:146`),
    /// and a cached read is most of the context on any provider that has
    /// prompt caching — so a two-field variant cannot compute the context
    /// bar, and the bar was therefore never drawn (`context_used` stayed at
    /// 0, so `render.rs` rendered `ctx 0%` or nothing at all).
    Usage(u32, u32, u32, u32),
    /// Agent phase transition. Mirrors `AgentEvent::PhaseChanged` from
    /// nini-core but as a lightweight payload (just the phase name).
    PhaseChanged(String),
    /// 整轮被中止（Esc / Ctrl-C）。
    ///
    /// core 产出的 `AgentEvent::Aborted` 以前被 CLI 的事件桥接吞进
    /// `Ok(_) => continue`，于是转录里**没有任何痕迹**——用户分不清
    /// 「被中断」和「静默挂死」。
    ///
    /// sink 收到它就写一行可见痕迹，并把运行时相位复位回 idle。
    Aborted,
    /// Marks end of agent run; flips state back to Editing.
    Done,
}

/// Cloneable handle for pushing agent events into the TUI state from a
/// background tokio task.
#[derive(Clone)]
pub struct AgentSink {
    state: SharedState,
    /// v0.8.5: shared `watch::Sender<bool>` so every agent task spawned
    /// during one runtime lifetime wakes the SAME runtime loop
    /// subscription. Replaces v0.7.4's per-iteration `Arc<Notify>`
    /// which was created inside `submit_user_input` and never wired
    /// to the runtime's select!, making the wake-on-event mechanism
    /// a silent no-op (notifications went to a Notify with zero
    /// listeners). The `watch` channel also deduplicates: 14 rapid
    /// pushes from parallel tool results collapse into a single
    /// `changed()` signal that the runtime consumes on its next
    /// iteration.
    notify: tokio::sync::watch::Sender<bool>,
    /// **Which turn this sink belongs to.**
    ///
    /// v0.10.8 (P2/A1): the terminal `Done` of an *older* turn must not
    /// disarm the guard of a *newer* one. A turn that was aborted can push
    /// its `Done` late — after the user has already started turn N+1 — and
    /// an unconditional reset would re-open exactly the window A1 closed.
    /// `None` means "unknown" (sinks built by tests and by callers that
    /// are not the spawn path); those keep the old unconditional behaviour.
    seq: Option<u64>,
}

impl AgentSink {
    pub fn new(state: SharedState, notify: tokio::sync::watch::Sender<bool>) -> Self {
        Self {
            state,
            notify,
            seq: None,
        }
    }

    /// v0.10.8 (P2/A1): the spawn path's sink, which knows its turn.
    pub fn with_seq(
        state: SharedState,
        notify: tokio::sync::watch::Sender<bool>,
        seq: u64,
    ) -> Self {
        Self {
            state,
            notify,
            seq: Some(seq),
        }
    }

    /// The shared state behind this sink.
    ///
    /// v0.10 (R2a/A3b): the driver needs the session to compact through, and
    /// the sink is the only handle it is given per run. Pi's `AgentSession`
    /// holds both the agent and the session manager for exactly this reason.
    pub fn state(&self) -> SharedState {
        self.state.clone()
    }

    /// v0.10 (R1e): the model the user currently has selected.
    ///
    /// Read by `LiveConfigHooks::prepare_next_turn` on every completed
    /// turn. This is how a Ctrl+L / `/model` change made *while the agent
    /// is running* reaches the next provider request — before this, the
    /// status bar showed the new model while the loop kept calling the
    /// old one, because `RunConfig` was cloned once at `run()` entry.
    pub fn current_model(&self) -> Option<String> {
        let m = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .model_state
            .model
            .clone();
        // An empty selection would blank the model on the next request,
        // so treat it as "no opinion" and let the loop keep its model.
        if m.is_empty() {
            None
        } else {
            Some(m)
        }
    }

    /// Apply an `AgentEventLite` to the state.
    ///
    /// v0.8.5 (perf + correctness):
    ///   * **Single lock acquisition per event** (was: two). The
    ///     previous double-lock opened a race window where concurrent
    ///     pushes could interleave `PhaseChanged` and the rest of the
    ///     event, causing `status` to lag behind the actual transcript
    ///     update. Single lock also halves syscall cost during bursty
    ///     event streams (e.g. 14 parallel tool results).
    ///   * **Wakes the runtime via shared `watch` channel** (was:
    ///     per-iteration `Notify` that was wired to the wrong handle
    ///     and never fired).
    pub fn push(&self, ev: AgentEventLite) {
        let phase_status: Option<String> = if let AgentEventLite::PhaseChanged(phase) = &ev {
            Some(phase.clone())
        } else {
            None
        };
        if let Ok(mut s) = self.state.lock() {
            // 存活指示器：**每个**事件到达都刷新「上次活动」时刻，
            // 渲染层据此判断「多久没有进展」。
            s.run_state.last_event_at = std::time::Instant::now();
            if let Some(phase) = phase_status {
                // v0.10.8 (A2)：压缩的相位要变成**状态**。
                //
                // `run_state.is_compacting` 此前**永远**是 false，所以
                // runtime.rs 里「压缩期间提交进队列」的分支是不可达死代码。
                // 现在压缩一开始，这个标志就立起来；压缩结束（相位离开
                // compacting）就落下。Pi 在压缩期间是有明确语义的。
                s.run_state.is_compacting = phase == "compacting";
                // v0.10.8 (A3)：相位同时决定 **Esc 的语义**。
                // Pi 在进入压缩/重试/分支摘要前会替换 Esc 处理器；nini 用一个
                // 显式的 target 来表达同一件事。
                s.run_state.escape_target = match phase.as_str() {
                    "compacting" => crate::state::EscapeTarget::Compacting,
                    "retrying" => crate::state::EscapeTarget::Retrying,
                    "branch_summary" => crate::state::EscapeTarget::BranchSummary,
                    "working" => crate::state::EscapeTarget::Agent,
                    _ => crate::state::EscapeTarget::Idle,
                };
                // 存活指示器：相位**不再**占用 `status` 槽——`status` 从此
                // 只装瞬时消息（"queued (steer): N pending"、"model: xxx" …），
                // 相位有自己的槽，不会被瞬时消息顶掉。
                s.run_state.phase = phase.clone();
            }
            match ev {
                AgentEventLite::TextDelta(text) => {
                    s.push_assistant_raw(text.clone());
                    // P0.1: the transcript copy is display only; without
                    // this the model's prose never reached the session.
                    s.session_buffer_text(&text);
                }
                AgentEventLite::ThinkingDelta(text) => s.push_thinking_raw(text),
                AgentEventLite::ToolCallStart { id, name } => {
                    s.push_tool_call(id.clone(), name.clone(), "");
                    s.session_buffer_tool_call_start(&id, &name);
                }
                // B20 — the tool is running NOW. Remember it so the
                // renderer paints this row differently from the calls
                // that are still queued.
                AgentEventLite::ToolExecutionStart { id, name } => {
                    s.ui_state.executing_tools.insert(id.clone());
                    // 存活指示器：记下**正在跑的工具名**和它的开始时刻，
                    // 底部活动指示器据此显示「工具名 · 已跑 N 秒」。
                    s.run_state.current_tool = Some((name.clone(), std::time::Instant::now()));
                }
                AgentEventLite::ToolCallStop { id, args } => {
                    // v0.8.8 (tool-identity): update the SPECIFIC tool
                    // call line by id, not by last position. Parallel
                    // tool calls (8× read in one turn) previously had
                    // every Stop event overwrite the LAST line, so
                    // only the final call's args survived — earlier
                    // calls' args were silently lost. Now we find the
                    // line by id and update in place.
                    let found = {
                        let mut found_idx: Option<usize> = None;
                        let lines = Arc::make_mut(&mut s.transcript_state);
                        for (i, line) in lines.lines.iter().enumerate().rev() {
                            if let TranscriptLine::ToolCall {
                                id: existing_id, ..
                            } = line
                            {
                                if existing_id == &id {
                                    found_idx = Some(i);
                                    break;
                                }
                            }
                        }
                        found_idx
                    };
                    if let Some(idx) = found {
                        let lines = Arc::make_mut(&mut s.transcript_state);
                        if let Some(TranscriptLine::ToolCall { args: a, .. }) =
                            lines.lines.get_mut(idx)
                        {
                            *a = args.clone();
                        }
                    } else {
                        // Stop without matching Start (out-of-order
                        // event from buggy provider). Fall back to
                        // pushing a new line; id is preserved for
                        // any later ToolResult to find.
                        s.push_tool_call(id.clone(), String::new(), args.clone());
                    }
                    // P0.1: the arguments arrive here, not at Start, so
                    // this is the first point where the call is complete.
                    s.session_buffer_tool_call_args(&id, &args);
                }
                AgentEventLite::ToolResult {
                    id,
                    name,
                    ok,
                    content,
                    details,
                    duration_ms,
                } => {
                    // B20 — the call is over; it is no longer running.
                    s.ui_state.executing_tools.remove(&id);
                    // 存活指示器：工具结束 → 此刻没有工具在跑。
                    s.run_state.current_tool = None;
                    // Capture edit-tool diff stats for the status bar pill.
                    if let Some(d) = &details {
                        if let (Some(adds), Some(dels)) = (
                            d.get("additions").and_then(|v| v.as_u64()),
                            d.get("deletions").and_then(|v| v.as_u64()),
                        ) {
                            s.ui_state.last_diff = Some((adds as usize, dels as usize));
                        }
                    }
                    // v0.8.8 (tool-identity): ToolResult event carries the
                    // tool name so the TUI can render `✓ bash (4ms)`
                    // instead of just `✓`. This is critical when
                    // multiple tools run in parallel — the user needs
                    // to know which result belongs to which call.
                    s.push_tool_result_raw(
                        id.clone(),
                        name.clone(),
                        ok,
                        content.clone(),
                        Some(duration_ms),
                    );
                    // P0.1: the assistant message holding the call must be
                    // written before its result. This is the first moment the
                    // turn's shape is known.
                    s.session_flush_assistant(None);
                    s.session_append_tool_result(
                        &id,
                        &name,
                        ok,
                        &content,
                        details,
                        Some(duration_ms),
                    );
                }
                AgentEventLite::TurnEnd => {
                    s.push_divider();
                    // P0.1: a turn that made no tool call still has prose
                    // worth keeping, and nothing else would flush it.
                    s.session_flush_assistant(None);
                    // Flush session to disk on turn end. Errors are logged but
                    // never propagated — IO failures must not break the TUI.
                    s.session_flush();
                }
                AgentEventLite::Error(message) => {
                    s.push_error_line(format!("[error] {message}"));
                }
                AgentEventLite::TurnFailed(message) => {
                    // The prose the provider had already streamed must not
                    // be lost: it goes into the SAME assistant message as
                    // the error, the way Pi does it
                    // (`pi-messages.js:107-113` — the error is attached to
                    // the message being accumulated).
                    if !s.session_flush_assistant(Some(&message)) {
                        // Nothing was streamed this turn, so there is no
                        // message to carry the error: keep the "no content
                        // + error" shape a failed turn has always had.
                        s.session_append_turn_error(&message);
                    }
                    s.session_flush();
                    s.push_error_line(format!("[error] {message}"));
                    s.push_divider();
                }
                AgentEventLite::StopReason(label) => {
                    Arc::make_mut(&mut s.transcript_state)
                        .lines
                        .push(TranscriptLine::StopNotice(label));
                }
                AgentEventLite::Usage(input, output, cache_read, cache_write) => {
                    s.run_state.tokens.input += input as u64;
                    s.run_state.tokens.output += output as u64;
                    // Priced against the model the TUI currently has
                    // selected, which is the one that produced this turn.
                    let cost = s.run_state.cost_usd
                        + nini_core::model_lookup::turn_cost(&s.model_state.model, input, output);
                    // v0.10 (fix): context used is the *latest* turn's
                    // context, not a running total — the next request sends
                    // the last context plus the answer to it, so a sum over
                    // turns would grow without bound.
                    //
                    // Routed through the setter that already existed for
                    // this and had no caller: the renderer reads the two
                    // fields, the setter is their only intended writer, and
                    // writing them here instead would have left the two
                    // paths able to disagree.
                    let window = s.run_state.context_window;
                    let used = input
                        .saturating_add(output)
                        .saturating_add(cache_read)
                        .saturating_add(cache_write);
                    s.set_status_bar_usage(cost, window, used);
                }
                AgentEventLite::PhaseChanged(_) => {
                    // Already handled at top of this match (set phase).
                }
                AgentEventLite::Aborted => {
                    // 整轮被中止：转录里留一行可见痕迹（此前这里什么都没有，
                    // 用户无法区分「被中断」和「挂死」），并把相位/工具复位。
                    s.push_notice("[aborted] run aborted");
                    s.run_state.phase = "idle".to_string();
                    s.run_state.current_tool = None;
                }
                AgentEventLite::Done => {
                    // v0.10.8 (P2/A1): the terminal event of an agent run
                    // is also where the spawn guard comes back down. It is
                    // a property of the *agent*, not of the editor, so Esc
                    // must not touch it — see `RunState::agent_alive`.
                    // `run_state::watchdog` in `submit_user_input_inner` is
                    // the second writer, covering a driver that ends
                    // without ever pushing this event.
                    //
                    // The reset is **scoped to this sink's turn**: a late
                    // `Done` from an aborted turn N must not clear the
                    // guard of turn N+1 (review finding, 2026-10-23).
                    let is_current = match self.seq {
                        Some(seq) => s.run_state.run_seq == seq,
                        None => true,
                    };
                    if is_current {
                        s.run_state.agent_alive = false;
                        // v0.10.8 (A2, review finding)：**运行结束就复位**。
                        // 之前若这一轮死在 Compacting 相位之后，标志会**永久**为真，
                        // 于是之后每次 Enter 都被收进队列、再也不执行——
                        // 症状是「按了 Enter，什么也没发生」。
                        s.run_state.is_compacting = false;
                        // 存活指示器：整轮结束 → 相位回 idle、没有工具在跑。
                        s.run_state.phase = "idle".to_string();
                        s.run_state.current_tool = None;
                        s.run_state.mode = RunMode::Editing;
                        s.run_state.status = "ready".to_string();
                        s.run_state.abort_signal = None; // clear stale abort signal
                                                         // v0.10.8 (A6): 回合收尾了，但队列里还压着消息
                                                         // （典型场景：用户在 Esc 之后、agent 还在收尾时又提交了
                                                         // 一条）。agent 循环已经结束，不会再去捞它们——
                                                         // 消息会永远躺在队列里。标记出来，运行循环会把它
                                                         // 作为**新的一轮**送出去。
                                                         // v0.11 (A4)：**任一**队列非空都要投递——steer 与
                                                         // followUp 都是「用户说了话、等下一轮」。
                        if !s.run_state.pending_steer_messages.is_empty()
                            || !s.run_state.pending_followup_messages.is_empty()
                        {
                            s.run_state.auto_turn_pending = true;
                        }
                    } else {
                        // A stale turn's terminal event: it must not touch
                        // the current turn's state at all.
                        tracing::warn!(
                            "ignoring a Done event from a stale turn \
                             (sink seq {:?}, current {:?})",
                            self.seq,
                            s.run_state.run_seq
                        );
                    }
                }
            }
        } else {
            // v0.10.1 (diagnosis): the agent's events stopped reaching the
            // transcript after the first run in a long session, with no
            // error anywhere — and this `if let Ok` is the only place that
            // can swallow them. A poisoned mutex keeps returning `Err`
            // forever, so one panic anywhere in code that holds the state
            // lock silently disables every later turn. `lock_state` and
            // `LiveConfigHooks` recover poisoning via `into_inner`; this
            // path did not, which is why only the agent went quiet.
            tracing::error!(
                "agent event dropped: the state lock is poisoned — every later \
                 agent event is being discarded"
            );
        }
        // v0.8.5: notify via shared watch channel. send() ignores
        // the error if the receiver (runtime loop) has been dropped,
        // so we never block or panic here. Watch's "latest value"
        // semantics also coalesce 14+ rapid pushes from parallel tool
        // results into one `changed()` that the runtime drains on
        // its next iteration.
        let _ = self.notify.send(true);
    }

    /// Inject a tool result into the transcript synchronously. Used by local
    /// commands (!bash) that run outside the agent driver and need to contribute
    /// to the same turn's transcript without spawning an async task.
    pub fn inject_tool_result(&self, ok: bool, content: String) {
        if let Ok(mut s) = self.state.lock() {
            s.push_tool_result("placeholder", "placeholder", ok, content, None);
        }
    }
}

/// A function that drives one agent turn. Called by the runtime after Submit.
/// `sink` receives the agent's events. `done` is notified when the turn
/// finishes (whether successfully, with error, or aborted).
/// Drives one turn.
///
/// v0.10 (R2a/A3): takes the messages the session's live context resolves
/// to, so the Agent starts from the session rather than from an empty
/// history. This is Pi's `agent.state.messages = buildSessionContext(...)`,
/// moved to the boundary where the session is actually reachable — the
/// Agent has no session handle, and the driver used to hand it an empty
/// history while the session held the real one.
/// v0.10.8 (P2/A1): how long the watchdog waits for an agent task before
/// it declares it dead and lowers the spawn guard.
///
/// Without a timeout, a driver that never returns (a wedged provider
/// socket, a task that awaits forever) would leave `agent_alive` up for
/// the rest of the session — and the symptom of that is a TUI that accepts
/// input and then does nothing with it. Ten minutes is far longer than a
/// legitimate turn and far shorter than "the user gave up".
///
/// 超时**不再是**「任务已死」的判据（v0.17）：它只是「多久看一眼」的心跳。
/// 长任务（72 小时连续工作里任何一轮都可能超过 10 分钟）会长时间超过它；
/// 超时只记日志并**继续等待同一个任务**（重新武装计时），只有任务真正结束
/// （正常结束但没走 Done / panic）才复位状态并推终止通知。
const WATCHDOG_TIMEOUT_SECS: u64 = 600;

pub type AgentDriver = Arc<
    dyn Fn(String, Vec<nini_core::provider::Message>, AgentSink, Arc<Notify>) -> JoinHandle<()>
        + Send
        + Sync,
>;

/// Public entrypoint: run the TUI. `bootstrap` is called once to seed the
/// `AppState`. `agent_driver` is spawned whenever the user submits a message.
///
/// v0.8.8 (tool-identity): `initial_model` seeds `AppState::model` so the
/// status bar reflects the user-chosen model (e.g. `--model MiniMax-M3`).
/// Previously this was hardcoded to `"test-model"` and the user's `--model`
/// flag was silently ignored at the TUI layer (cf. v0.7.2 ux-report #7).
/// `bootstrap` may override the model again if the caller needs to.
/// Build the initial `AppState` the way a real session does.
///
/// v0.10 (R2c): extracted from `run` so the production sequence can be
/// tested rather than described. The sequence matters — the bootstrap is
/// what installs the settings snapshot, so the context window can only be
/// derived *after* it runs, and getting that order wrong leaves the window
/// at 0.
///
/// An earlier version of this test called `refresh_context_window` itself,
/// which meant it verified the method and not that anything called it: an
/// injection that deleted the call site from `run` passed clean. With the
/// sequence here, `run` and the test cannot diverge.
pub fn initial_state<F>(initial_model: &str, bootstrap: F) -> AppState
where
    F: FnOnce(&mut AppState),
{
    let mut state = AppState::new(initial_model);
    bootstrap(&mut state);
    state.refresh_context_window();
    state
}

/// The theme the session starts with, and the name the status bar shows.
///
/// v0.10: extracted from `run` for the same reason `initial_state` was
/// (see its doc comment) — the sequence lives inside an `async fn` behind a
/// TTY, so a test cannot reach it, which is exactly how
/// `SettingsManager::default()`'s hard-coded "dark" survived every test in
/// the file. Two callers must agree on the answer — startup and the theme
/// watcher — so the function both of them use is the thing under test.
pub fn startup_theme(shared: &SharedState) -> (String, crate::theme::Theme) {
    let name = {
        let g = lock_state(shared);
        let from_settings = g.model_state.settings_snapshot.theme.clone();
        if from_settings.trim().is_empty() {
            "dark".to_string()
        } else {
            from_settings
        }
    };
    let theme = crate::theme::Theme::resolve(&name);
    // Mirror the resolved name into AppState so the status bar shows what is
    // actually in use rather than what was asked for.
    lock_state(shared).ui_state.theme_name = Some(theme.name.clone());
    (theme.name.clone(), theme)
}

/// Set the terminal title, the way Pi's `updateTerminalTitle` does.
///
/// Pi's shape (`references/pi-0.85.1/src/ui/interactive-mode.ts:1020`):
///
/// ```text
/// nini - <session label> - <cwd basename>
/// nini - <cwd basename>              // no session yet
/// ```
///
/// nini has no session *name*; the session's identity is its id
/// (`u_<uuid>`), so the id stands in for the label. The session id comes
/// from the live state — never from a made-up constant — and a state with
/// no session yet degrades to Pi's second form instead of panicking.
///
/// The writer is **injected**: the TUI owns stdout while it runs, so the
/// test hands this function a recorder and asserts the string without a
/// single byte reaching the terminal. The runtime passes the real sink
/// ([`crate::terminal_title::write_title_to_terminal`], crossterm's
/// `SetTitle` — an OSC 2 sequence, not text).
pub fn update_startup_title<F>(shared: &SharedState, mut write: F)
where
    F: FnMut(&str),
{
    let (session_id, cwd) = {
        let g = lock_state(shared);
        (
            g.session_state.session_id.clone(),
            g.session_state.cwd.clone(),
        )
    };
    let cwd = cwd
        .map(|p| p.to_string_lossy().into_owned())
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    crate::terminal_title::update_terminal_title(session_id.as_deref(), &cwd, &mut write);
}

/// Report the startup diagnostics that belong in the transcript.
///
/// The tmux keyboard check (Pi's `checkTmuxKeyboardSetup`,
/// `interactive-mode.ts:1161`) answers one question: is tmux going to
/// eat a **modified Enter**? nini binds Alt+Enter to `followUp`, so a
/// "yes" here is a silent data loss waiting to happen — the user types a
/// follow-up, presses Alt+Enter, and nothing happens.
///
/// The warning goes into the **transcript**, not to the terminal: while
/// the TUI runs, the transcript is the only user-visible channel (a write
/// to stderr would land on top of the painted frame — the defect the
/// terminal guard exists for). Pi shows the same warning in its own
/// message area.
///
/// A status that means "fine" — or a status nini could not read
/// (`Unknown`) — produces nothing: Pi does not warn about a setup it
/// could not see.
pub fn push_startup_diagnostics(
    shared: &SharedState,
    status: crate::tmux_setup::TmuxKeyboardStatus,
) {
    if let Some(msg) = crate::tmux_setup::warning_message(status) {
        push_notice(shared, msg);
    }
}

pub async fn run<F>(
    bootstrap: F,
    agent_driver: AgentDriver,
    initial_model: &str,
    verbose: bool,
) -> Result<()>
where
    F: FnOnce(&mut AppState),
{
    let state = initial_state(initial_model, bootstrap);
    let shared = shared_state(state);

    // Install SIGINT/SIGTERM/SIGHUP handlers + panic hook before enabling
    // raw mode. The panic hook calls emergency_cleanup() to restore the
    // terminal if anything blows up.
    let _ = crate::signals::install_handlers();

    // Ask the terminal how wide it draws East-Asian **Ambiguous**
    // characters (`─ │ ┌ ░ •` and the braille spinner), *before* taking
    // over the screen.
    //
    // A row of `cols` cells carrying k ambiguous characters is `cols + k`
    // columns wide in a terminal that draws them two cells wide: the row
    // overflows, the terminal folds it, and every row below moves down a
    // line. Nothing in the frame can be trusted after that — which is
    // what "the TUI garbles my Chinese" looks like.
    //
    // There is no capability query for this, so the terminal is measured
    // (`ambiguous_probe`), and the answer decides whether the frame uses
    // box-drawing characters or their one-cell ASCII stand-ins.
    // `NINI_AMBIGUOUS_WIDTH` overrides the measurement; a terminal that
    // does not answer keeps the historical behaviour.
    let forced = std::env::var("NINI_AMBIGUOUS_WIDTH")
        .ok()
        .filter(|v| !v.trim().is_empty());
    if let Some(mode) = forced.as_deref() {
        // The user said so; the terminal does not get a vote.
        crate::width::set_ambiguous_width(mode);
        if verbose {
            push_notice(
                &shared,
                format!(
                    "ambiguous-width: forced to {mode:?} by NINI_AMBIGUOUS_WIDTH → {} cell(s) wide",
                    if crate::width::ambiguous_width_is_wide() {
                        "two"
                    } else {
                        "one"
                    }
                ),
            );
        }
    } else {
        if let Some((cols, rows)) = crossterm::terminal::size().ok() {
            match crate::ambiguous_probe::detect(rows) {
                crate::ambiguous_probe::AmbiguousProbe::Measured { wide } => {
                    crate::width::set_ambiguous_width(if wide { "wide" } else { "narrow" });
                    if verbose {
                        push_notice(
                            &shared,
                            format!(
                                "ambiguous-width characters: {} cell(s) wide{}",
                                if wide { "two" } else { "one" },
                                if wide {
                                    " — ASCII chrome, so no row can overflow"
                                } else {
                                    " — box-drawing chrome"
                                }
                            ),
                        );
                    }
                }
                crate::ambiguous_probe::AmbiguousProbe::Unknown => {
                    // The terminal did not answer — tmux does not, for
                    // one. Fall back to the locale, which is a
                    // correlation rather than a fact, and then to the
                    // historical behaviour. The order matters: assuming
                    // **wide** costs a plainer frame, assuming narrow on
                    // a wide terminal costs the whole screen.
                    let wide = crate::width::locale_is_cjk();
                    crate::width::set_ambiguous_width(if wide { "wide" } else { "narrow" });
                    if verbose {
                        push_notice(
                            &shared,
                            format!(
                                "ambiguous-width: the terminal did not answer; using the \
                                 locale ({}) → {} cell(s) wide{}",
                                if wide { "CJK" } else { "western" },
                                if wide { "two" } else { "one" },
                                if wide {
                                    " — ASCII chrome, so no row can overflow"
                                } else {
                                    " — box-drawing chrome"
                                }
                            ),
                        );
                    }
                }
            }
            let _ = cols;
        }
    }

    // D1 (Pi's `checkTmuxKeyboardSetup`): ask tmux whether it is going to
    // swallow a modified Enter key — **before** the alternate screen is
    // entered, so the answer can still reach the user as a transcript
    // notice rather than as a line on a screen the TUI is about to own.
    //
    // The check itself is a `tmux show -gv` with a 2-second timeout; on a
    // machine without tmux it answers `Unknown` and says nothing, which
    // is Pi's rule: do not warn about a setup you could not read.
    let tmux_status = crate::tmux_setup::check_tmux_keyboard_setup_env();
    push_startup_diagnostics(&shared, tmux_status);

    enable_raw_mode()?;
    crate::signals::mark_raw_mode(true);
    // v0.10.3: from here on, the library's stderr is a pipe, not the
    // terminal. The TUI owns the screen; anything else that writes to
    // it lands on top of the painted frame (the trust warning printed
    // on every tool call did exactly that, and the user saw two texts
    // fighting over one row). The guard turns those lines into
    // transcript notices.
    //
    // Installed after raw mode and before the alternate screen, and
    // dropped after the event loop returns — so a line that arrives
    // while the TUI is shutting down goes to the real terminal, not to
    // a screen that is about to be erased.
    let guard = crate::terminal_guard::TerminalGuard::install();
    let mut guard = match guard {
        Ok(g) => Some(g),
        Err(e) => {
            // A TUI without the guard is still a TUI — just a noisier
            // one. Say so where the reader will see it: a notice in the
            // transcript, not a line on the screen the TUI is about to
            // paint over.
            push_notice(&shared, format!("terminal guard not installed: {e}"));
            None
        }
    };
    let mut stdout = stdout();
    execute!(stdout, EnterAlternateScreen)?;
    // D1 (Pi's `updateTerminalTitle`): the window title, **after** the
    // alternate screen is entered — the title belongs to the running
    // TUI, not to the shell that launched it.
    //
    // `SetTitle` is an OSC 2 sequence: it sets the tab/window title and
    // puts no glyph on the painted screen, so it does not violate the
    // no-terminal-writes invariant (that one is about *text*).
    update_startup_title(&shared, |title| {
        let _ = crate::terminal_title::write_title_to_terminal(title);
    });
    if verbose {
        // The size nini believes it has, and the size the terminal
        // actually has, are the two numbers that decide whether the
        // frame fits. A mismatch is the one failure the screen cannot
        // show: the terminal folds every over-wide row and shifts the
        // rest of the session down by a line.
        let size = crossterm::terminal::size().unwrap_or((0, 0));
        push_notice(
            &shared,
            format!("terminal: {}x{} (nini's own reading)", size.0, size.1),
        );
    }
    // v0.10: mouse capture, for wheel scrolling and dragging the transcript
    // scrollbar. crossterm's `EnableMouseCapture` emits
    // 1000+1002+1003+1015+1006; Pi uses 1000+1002+1004+1006 and
    // deliberately leaves out 1003 (all-motion reporting) so a stationary
    // pointer sends nothing. crossterm offers no narrower mode, so `Moved`
    // is dropped in `handle_mouse` instead. Recorded in the plan.
    execute!(stdout, EnableMouseCapture)?;
    crate::signals::mark_alt_screen(true);
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;
    terminal.hide_cursor()?;

    let result = run_loop(&mut terminal, shared, agent_driver, &mut guard, verbose).await;

    terminal.show_cursor()?;
    // Must go before leaving the alt screen or the shell inherits a
    // reporting mode and starts eating clicks.
    let _ = execute!(terminal.backend_mut(), DisableMouseCapture);
    // The transcript is about to disappear with the alternate screen, so
    // the guard must stop delivering to it **before** the screen goes
    // away — a line delivered after that point would be delivered to a
    // screen that no longer exists, which is the same as losing it.
    // The lines go to the real stderr instead.
    if let Some(g) = guard.as_ref() {
        g.begin_shutdown();
    }
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    disable_raw_mode()?;
    crate::signals::mark_raw_mode(false);
    crate::signals::mark_alt_screen(false);
    // The guard is dropped here, not before: the alternate screen is
    // already gone, so the lines that were still in the pipe land in
    // the user's scrollback instead of on a screen that no longer
    // exists.
    drop(guard);
    result
}

/// Main event loop. Returns when the user quits.
async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    shared: SharedState,
    agent_driver: AgentDriver,
    guard: &mut Option<crate::terminal_guard::TerminalGuard>,
    verbose: bool,
) -> Result<()> {
    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    tick.tick().await; // skip the immediate first tick

    // F020: separate fast poll tick for the external editor flag.
    // 25ms feels snappy without flooding the lock with reads.
    let mut editor_poll_tick = tokio::time::interval(Duration::from_millis(25));
    editor_poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    editor_poll_tick.tick().await;

    // P1-5: render frame throttling. Tracks the ms since the last actual
    // `terminal.draw`; the frame is coalesced into a `FRAME_THROTTLE_MS`
    // beat. State updates are applied immediately in the event handlers;
    // only this draw is deferred/merged, so streaming bursts cannot flood
    // the terminal buffer. Key/mouse input responsiveness is unchanged at
    // 16 ms (below one normal frame).
    let mut last_draw_ms = now_ms();

    // Selector state lives outside AppState so we can keep AppState Clone-able.
    let mut active_selector: Option<Box<dyn crate::selector::SelectorState + Send>> = None;
    let mut selector_query: String = String::new();
    let mut selector_visible: Vec<usize> = Vec::new();

    // Load the user's configured theme once. Hot-reload via theme watcher:
    // when a theme file changes, the watcher emits a `ThemeEvent` and we
    // reload from settings.
    let (_theme_name, mut theme) = startup_theme(&shared);
    // 当前生效的主题是"配置里的哪个名字" —— 变了才重新解析（每帧重新解析
    // 会把用户的 themes/<name>.json 读一遍）。
    let mut applied_theme = lock_state(&shared)
        .model_state
        .settings_snapshot
        .theme
        .clone();

    // Spawn theme watcher (best-effort; falls back silently if dirs missing).
    let (theme_tx, mut theme_rx) = tokio::sync::mpsc::unbounded_channel();
    // Watch the file the settings were actually loaded from, not one
    // derived from `cwd`: they differ whenever settings come from the
    // agent directory, which is the usual case.
    let watched = lock_state(&shared).model_state.settings_path.clone();
    let _watcher = crate::theme_watcher::spawn_theme_watcher(watched, theme_tx);

    // v0.8.5: SINGLE shared `watch` channel between runtime and ALL
    // agent tasks spawned during this session. Replaces v0.7.4's
    // per-iteration `Arc<Notify>` which was created inside
    // `submit_user_input` and never wired to this loop's select! —
    // making the "wake-on-event" mechanism a silent no-op. Watch
    // coalesces: 14 rapid pushes from parallel tool results collapse
    // into one `changed()` that the loop drains on its next iteration.
    let (event_tx, mut event_rx) = tokio::sync::watch::channel(false);

    loop {
        // v0.10.8 (A6)：回合收尾后，队列里还压着消息 → 作为**新的一轮**送出去。
        //
        // 放在循环开头（而不是 select! 之后）是有意的：agent 的 Done 事件
        // 会唤醒这个循环，下一轮就会把消息送出去——用户不需要再按一次 Enter。
        if lock_state(&shared).run_state.auto_turn_pending {
            let auto_done = Arc::new(Notify::new());
            submit_queued_turn(&shared, &agent_driver, auto_done, event_tx.clone());
        }

        // The guard's lines become transcript notices here, and only
        // here: the reader thread hands them over through its own
        // queue, so it never takes the state lock (a writer that
        // filled the pipe would then block) and a line is never lost
        // because the render loop held the lock at that instant.
        if let Some(g) = guard.as_ref() {
            // One `Arc::make_mut` for the whole batch — see
            // `push_notices`.
            let lines = g.take_pending();
            push_notices(&shared, lines);
        }
        // Snapshot state for rendering (cheap clone, doesn't hold lock long).
        // v0.8.5: large transcripts make this clone expensive; we still
        // hold the lock briefly. The watch channel above means we no
        // longer have to spin-lock on a Notify that nobody listens to.
        let snapshot = {
            let g = lock_state(&shared);
            g.clone()
        };
        // v0.6: F1 sets `state.ui_state.close_help` to ask the runtime to drop
        // any active help selector. Pick up that signal here so the
        // overlay actually disappears when the user toggles F1 again.
        if snapshot.ui_state.close_help {
            active_selector = None;
            selector_query.clear();
            selector_visible.clear();
            let mut g = lock_state(&shared);
            g.ui_state.close_help = false;
            drop(g);
        }
        // Compute selector visible indices (for rendering).
        if let Some(sel) = active_selector.as_ref() {
            if selector_query.is_empty() {
                selector_visible = (0..sel.state_items().len()).collect();
            } else {
                // The selector's own filter, not nini's generic one: the
                // model selector searches Pi's search text
                // (`model-search.js#getModelSelectorSearchText`) and ranks
                // by fuzzy score, which the generic filter cannot
                // reproduce.
                selector_visible = sel.state_filter(&selector_query);
            }
        }
        let selector_title = active_selector
            .as_ref()
            .map(|s| s.state_title().to_string());
        // Pi's session picker says something useful when the list is
        // empty; every other panel keeps the generic wording.
        let selector_empty_message = active_selector
            .as_ref()
            .and_then(|s| s.state_empty_message());
        // While the session picker is renaming, the input row shows the
        // name being typed instead of the filter text.
        let selector_input = active_selector
            .as_ref()
            .and_then(|s| s.state_input_text())
            .unwrap_or_else(|| selector_query.clone());
        let selector_items: Vec<SelectorItem> = active_selector
            .as_ref()
            .map(|s| s.state_items())
            .unwrap_or_default();
        let selector_selected = active_selector
            .as_ref()
            .map(|s| s.state_selected())
            .unwrap_or(0);

        // P1-5: only actually draw once every FRAME_THROTTLE_MS; between
        // draws, the loop keeps handling events immediately (state
        // updates land on the beat, not on the event).
        if now_ms().saturating_sub(last_draw_ms) >= FRAME_THROTTLE_MS {
            last_draw_ms = now_ms();
            terminal.draw(|f| {
                render_frame_with_theme(f, &snapshot, &theme);
                // Overlay the selector panel if active. Crucially, the
                // selector only covers the *transcript* area — never the
                // input bar or footer. v0.5 used `height = area.height - 4`
                // which left the selector's bottom edge overlapping the
                // input row, producing the `i│put` / transcript-bleed
                // glitch reported in the v0.6 UX survey.
                if let Some(title) = selector_title.clone() {
                    let area = f.area();
                    // Same vertical layout as render_frame_with_theme:
                    //   [status 1] [transcript N] [prompt 3] [footer 1]
                    // Selector fills the transcript area only.
                    let selector_area = if area.height >= 5 {
                        ratatui::layout::Rect {
                            x: area.x + 2,
                            y: area.y + 1,
                            width: area.width.saturating_sub(4),
                            // Subtract status(1) + prompt(3) + footer(1) +
                            // 1 row padding so the selector doesn't bleed.
                            height: area.height.saturating_sub(6),
                        }
                    } else {
                        area
                    };
                    crate::render::render_selector_panel_with_empty(
                        f,
                        &title,
                        &selector_input,
                        &selector_items,
                        &selector_visible,
                        selector_selected,
                        &theme,
                        selector_area,
                        selector_empty_message.clone(),
                    );
                }
            })?;
        }

        let done = Arc::new(Notify::new()); // per-iteration done signal
        let done_for_select = done.clone();
        // v0.8.5: sink_notify removed (was per-iteration, never wired).
        // The shared `event_rx` above is the runtime's wake-up channel
        // for all agent events, regardless of which iteration spawned
        // them.

        // Check if submit_user_input signaled a selector-open request via
        // state.run_state.status. Run AFTER done.notify_waiters() in submit_user_input.
        if active_selector.is_none() {
            let status = lock_state(&shared).run_state.status.clone();
            if let Some(kind) = status.strip_prefix("open_selector:") {
                // `open_selector:session?<query>` — the query prefills the
                // picker's filter box (`/resume <query>`).
                let (kind, prefill) = match kind.split_once('?') {
                    Some((k, q)) => (k, q),
                    None => (kind, ""),
                };
                let current_model = lock_state(&shared).model_state.model.clone();
                match kind {
                    "model" => {
                        // The catalogue is the shipped catalog **plus** the
                        // models the user's own `models.json` declares.
                        // Without the second half, a model reached through
                        // the user's gateway — the one nini is pointed at by
                        // default — was not in the list at all, and the
                        // selector could not show the model actually in
                        // use.
                        let mut specs =
                            nini_core::model_runtime::ModelRuntime::with_defaults().list();
                        specs.extend(lock_state(&shared).model_state.user_models.clone());
                        let sel = Box::new(crate::selectors::ModelSelector::from_specs(
                            specs,
                            Some(&current_model),
                        ));
                        active_selector = Some(sel);
                        selector_query.clear();
                    }
                    "thinking" => {
                        // Read current thinking level from settings.
                        let cur = {
                            let mut s = crate::settings::SettingsManager::default();
                            s.theme_name(); // force load
                            s.get().default_thinking_level.clone().unwrap_or_default()
                        };
                        let sel = Box::new(crate::selectors::ThinkingSelector::new(Some(&cur)));
                        active_selector = Some(sel);
                        selector_query.clear();
                    }
                    "session" => {
                        // /resume and /session share this picker: every
                        // session under the sessions root, in Pi's
                        // threaded order (a fork nests under the session
                        // it came from) — the same order `/resume <n>`
                        // numbers them in (`selectors::session::picker_order`).
                        //
                        // The running session is handed over so the picker
                        // can refuse to delete it (Pi:
                        // `session-selector.js:430`).
                        let current = lock_state(&shared).session_state.session_path.clone();
                        let sel = Box::new(
                            crate::selectors::SessionSelector::all_sessions()
                                .with_current_session(current),
                        );
                        active_selector = Some(sel);
                        selector_query = prefill.to_string();
                    }
                    "tree" => {
                        // Open tree selector against the active session's entries.
                        let session_arc = lock_state(&shared).session_state.session.clone();
                        let entries: Vec<nini_core::SessionEntry> = if let Some(arc) = session_arc {
                            // v0.10 (fix): was `try_lock` with an empty
                            // `else`, so a `/tree` opened while a turn was
                            // being appended showed an empty tree — which
                            // is indistinguishable from "this session has
                            // no branches".
                            crate::state::lock_session(&arc).entries.clone()
                        } else {
                            Vec::new()
                        };
                        let sel = Box::new(crate::selectors::TreeSelector::from_entries(&entries));
                        active_selector = Some(sel);
                        selector_query.clear();
                    }
                    "trust" => {
                        let cwd = std::env::current_dir().ok();
                        let cwd_str = cwd
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let trust_path = nini_core::paths::trust_file().and_then(|p| {
                            nini_core::project_trust::ProjectTrustStore::load(&p).ok()
                        });
                        let current = trust_path.as_ref().and_then(|t| t.get(&cwd_str));
                        let sel = Box::new(crate::selectors::TrustSelector::new(cwd_str, current));
                        active_selector = Some(sel);
                        selector_query.clear();
                    }
                    "settings" => {
                        // Built from `SettingsManager::default()`, so it
                        // listed a fabricated model, theme and thinking
                        // level no matter what the user had configured -
                        // the same throwaway-default shape as the
                        // `/thinking` selector had.
                        let path = lock_state(&shared).model_state.settings_path.clone();
                        let manager = match path {
                            Some(p) => crate::settings::SettingsManager::load_from_disk(p),
                            None => crate::settings::SettingsManager::default(),
                        };
                        let sel = Box::new(crate::selectors::SettingsSelector::new(manager));
                        active_selector = Some(sel);
                        selector_query.clear();
                    }
                    "help" => {
                        // v0.6: real /help overlay (was a 1-line status
                        // string in v0.5). Lists every registered slash
                        // command with fuzzy filter + description.
                        let sel = Box::new(crate::help_overlay::HelpSelector::new());
                        active_selector = Some(sel);
                        selector_query.clear();
                    }
                    "palette" => {
                        // F015 Ctrl+K command palette: fuzzy-search
                        // every command + meta action. Enter on a
                        // hit dispatches it (handled in
                        // apply_selector_result).
                        let sel = Box::new(crate::command_palette::CommandPalette::new());
                        active_selector = Some(sel);
                        selector_query.clear();
                    }
                    _ => {}
                }
                // Clear the status flag so it doesn't re-trigger.
                lock_state(&shared).run_state.status = "ready".to_string();
            }
        }

        tokio::select! {
            maybe = events.next() => {
                match maybe {
                    Some(Ok(Event::Key(k))) => {
                        // If a selector is active, route keys to it instead.
                        if active_selector.is_some() {
                            handle_selector_key(
                                k,
                                &shared,
                                active_selector.as_mut().unwrap(),
                                &mut selector_query,
                                &mut selector_visible,
                            );
                            // Check if selector closed itself.
                            if selector_visible.is_empty() && selector_query.is_empty() {
                                // Selector was confirmed or cancelled — apply result.
                                //
                                // `/settings` 选了一个分类 → 打开对应的子选择器
                                // （以前这里什么都不发生）。接上了子选择器就**不**
                                // 再走 apply_selector_result：那一段处理的是
                                // "选完了"，不是"要去改哪一项"。
                                let mut chained: Option<Box<dyn crate::selector::SelectorState + Send>> =
                                    None;
                                let model_update = if let Some(mut s) = active_selector.take() {
                                    chained = chained_selector(&mut s, &shared);
                                    if chained.is_some() {
                                        None
                                    } else {
                                        apply_selector_result(s, &shared)
                                    }
                                } else {
                                    None
                                };
                                if let Some(sel) = chained {
                                    // 装回去：用户接着选模型 / 主题 / 思考档位。
                                    active_selector = Some(sel);
                                    selector_query.clear();
                                    selector_visible.clear();
                                }
                                if let Some(new_model) = model_update {
                                    lock_state(&shared).set_model(new_model);
                                }
                                // 主题改了之后，渲染要立刻用上新的那份。
                                refresh_theme(&shared, &mut theme, &mut applied_theme);
                                // Selector closed: reset any residual
                                // open_selector:* flag so the status bar
                                // doesn't display stale 'switch model…'
                                // / 'open_selector:tree' after the user
                                // has navigated away.
                                clear_status_after_selector(&shared);
                                if let Ok(mut g) = shared.lock() {
                                    if g.run_state.status.is_empty() || g.run_state.status.starts_with("open_selector:") {
                                        g.run_state.status = "ready".to_string();
                                    }
                                }
                            }
                        } else {
                            handle_key(
                                k,
                                &shared,
                                &agent_driver,
                                done,
                                event_tx.clone(),
                                terminal,
                                guard,
                            );
                        }
                    }
                    Some(Ok(Event::Mouse(m))) => {
                        // v0.16 fix: route wheel events to the active selector
                        // as Up/Down key presses. The selector overlay owns
                        // the mouse pointer; a wheel scroll in the list is
                        // equivalent to pressing Up/Down.
                        if active_selector.is_some()
                            && matches!(
                                m.kind,
                                crossterm::event::MouseEventKind::ScrollUp
                                    | crossterm::event::MouseEventKind::ScrollDown
                            )
                        {
                            let code = if matches!(
                                m.kind,
                                crossterm::event::MouseEventKind::ScrollDown
                            ) {
                                crossterm::event::KeyCode::Down
                            } else {
                                crossterm::event::KeyCode::Up
                            };
                            let key =
                                crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);
                            handle_selector_key(
                                key,
                                &shared,
                                active_selector.as_mut().unwrap(),
                                &mut selector_query,
                                &mut selector_visible,
                            );
                        } else {
                            let _ = handle_mouse(m, &shared);
                        }
                    }
                    Some(Ok(Event::Resize(cols, rows))) => {
                        // ratatui handles the buffer; the *report* is
                        // here, because a resize is exactly when the
                        // two sizes can drift apart.
                        if verbose {
                            push_notice(&shared, format!("terminal resized: {cols}x{rows}"));
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => push_notice(&shared, format!("event error: {e}")),
                    None => break,
                }
            }
            _ = done_for_select.notified() => {
                // Agent finished; loop will redraw on next iteration.
            }
            _ = event_rx.changed() => {
                // v0.8.5: agent emitted one or more events since last
                // redraw. Watch coalesces — one `changed()` covers
                // bursts (e.g. 14 parallel tool results). Mark seen
                // so the next iteration can detect new changes.
                let _ = event_rx.borrow_and_update();
            }
            // F020: external editor dance. Polled each iteration
            // because the dance is synchronous (we leave alt screen
            // + spawn editor + re-enter) so a Notify wouldn't fire
            // until after we'd already resumed anyway. We just
            // check the flag cheaply here.
            _ = editor_poll_tick.tick() => {
                if lock_state(&shared).run_state.pending_external_editor {
                    handle_external_editor_dance(terminal, &shared, guard);
                }
            }
            _ = tick.tick() => {
                // R3: edge auto-scroll while a selection is being dragged
                // (Pi: `autoScrollSelection`, 50 ms interval). The tick
                // already runs at 50 ms, so no extra timer is needed.
                let scrolled = {
                    let mut g = lock_state(&shared);
                    auto_scroll_step(&mut g)
                };
                if scrolled {
                    let _ = event_tx.send(true);
                }
            }
            Some(theme_event) = theme_rx.recv() => {
                // Theme file changed — reload from settings.
                use crate::theme_watcher::ThemeEvent;
                match theme_event {
                    ThemeEvent::Changed(_) | ThemeEvent::Removed(_) => {
                        // `SettingsManager::default()`: the reload read a
                        // *default* manager, not the user's settings, so
                        // this would have replaced whatever theme they had
                        // with "dark". Same throwaway-default shape as
                        // `/thinking` and `/settings` had.
                        let path = lock_state(&shared).model_state.settings_path.clone();
                        let mut settings = match path {
                            Some(p) => crate::settings::SettingsManager::load_from_disk(p),
                            None => crate::settings::SettingsManager::default(),
                        };
                        let name = settings.theme_name();
                        lock_state(&shared).ui_state.theme_name = name.clone();
                        theme = settings.theme();
                        // `name` is applied above; all that was left
                        // here was formatting a status line the event
                        // bus used to receive and discard.
                        let _ = name;
                    }
                }
            }
        }

        let mode = lock_state(&shared).run_state.mode;
        if mode == RunMode::Quitting {
            return Ok(());
        }
    }
    Ok(())
}

/// Map a `crossterm::KeyEvent` to a `KeyAction` and apply to state.
/// On Submit (in Editing mode), spawn the agent runner.
/// Handle a key press while a selector is active. Updates `query`,
/// `visible`, and the selector's selected index. When user confirms (Enter)
/// or cancels (Esc), clears the query so the caller can detect closure.
/// Feed one key to the open selector.
///
/// Public because it is the seam between "the key was pressed" and
/// "the picker reacted" — without it, a picker whose keys are not wired
/// up looks exactly like a picker that works (the unit tests drive the
/// selector directly).
pub fn handle_selector_key(
    k: KeyEvent,
    shared: &SharedState,
    selector: &mut Box<dyn crate::selector::SelectorState + Send>,
    query: &mut String,
    visible: &mut Vec<usize>,
) {
    use crate::keys::Key as K;
    let key: K = k.into();

    // ---- Pi 的会话选择器 ------------------------------------------------
    //
    // 它有自己的两种模式（重命名输入框、删除确认），这两种模式**先于**
    // 通用按键处理（Pi: `session-selector.js:459-503`：确认期间所有键都
    // 被吞掉，重命名时按键进输入框而不是列表）。
    if let Some(sess) = selector
        .as_any_mut()
        .downcast_mut::<crate::selectors::session::SessionSelector>()
    {
        if sess.confirming_delete().is_some() {
            match key.code {
                crossterm::event::KeyCode::Enter => {
                    sess.confirm_delete();
                }
                crossterm::event::KeyCode::Esc => {
                    sess.cancel_delete();
                }
                _ => return, // 确认期间其它键一律不响应
            }
            // "Session deleted" / "Failed to delete: …" 得有人说出来。
            if let Some(msg) = sess.take_status() {
                push_notice(shared, msg);
            }
            refresh_selector_view(selector, query, visible);
            return;
        }
        if sess.renaming().is_some() {
            match key.code {
                crossterm::event::KeyCode::Enter => {
                    sess.commit_rename();
                    // v1.2: renaming the **open** session cannot be written
                    // to the file directly — every flush rewrites that file
                    // from the live session, so the line would be erased.
                    if let Some((path, name)) = sess.take_pending_rename() {
                        let mut g = lock_state(shared);
                        g.session_apply_rename(&path, &name);
                    }
                }
                crossterm::event::KeyCode::Esc => {
                    sess.cancel_rename();
                }
                crossterm::event::KeyCode::Char(c) => sess.rename_push(c),
                crossterm::event::KeyCode::Backspace => sess.rename_backspace(),
                _ => return,
            }
            if let Some(msg) = sess.take_status() {
                push_notice(shared, msg);
            }
            refresh_selector_view(selector, query, visible);
            return;
        }
        // 会话动作：Tab / Ctrl+S / Ctrl+N / Ctrl+P / Ctrl+R / Ctrl+D /
        // Ctrl+Backspace（Pi 的 `app.session.*`）。
        let action = crate::keys::resolve(&session_selector_keymap(), key);
        if crate::keys::is_session_action(action) {
            match action {
                crate::keys::KeyAction::ToggleSessionScope => {
                    sess.toggle_scope();
                }
                crate::keys::KeyAction::ToggleSessionSort => {
                    sess.toggle_sort();
                }
                crate::keys::KeyAction::ToggleSessionNamedFilter => {
                    sess.toggle_name_filter();
                }
                crate::keys::KeyAction::ToggleSessionPath => {
                    sess.toggle_show_path();
                }
                crate::keys::KeyAction::RenameSession => {
                    sess.start_rename();
                }
                crate::keys::KeyAction::DeleteSession => {
                    if !sess.start_delete() {
                        // 当前会话不能删——不吭声等于没反应（Pi: `onError`）。
                        if let Some(msg) = sess.take_status() {
                            push_notice(shared, msg);
                        }
                    }
                }
                crate::keys::KeyAction::DeleteSessionNoninvasive => {
                    // Pi：只有搜索框为空时才删，否则这个键**进搜索框**
                    // （`session-selector.js:494`）。
                    if query.is_empty() {
                        if !sess.start_delete() {
                            if let Some(msg) = sess.take_status() {
                                push_notice(shared, msg);
                            }
                        }
                    } else {
                        query.pop();
                    }
                }
                _ => {}
            }
            refresh_selector_view(selector, query, visible);
            return;
        }
    }

    match key.code {
        crossterm::event::KeyCode::Up => {
            // visible holds *indices into the full items list*, so we
            // navigate by position within visible, then translate back
            // to the item index. v0.5's bug: it treated cur as both a
            // visible position AND an items index, so after typing a
            // filter the highlighted item jumped around unexpectedly.
            if visible.is_empty() {
                return;
            }
            let cur = selector.state_selected();
            let cur_pos = visible.iter().position(|&i| i == cur).unwrap_or(0);
            let new_pos = if cur_pos == 0 {
                visible.len() - 1
            } else {
                cur_pos - 1
            };
            selector.state_set_selected(visible[new_pos]);
        }
        crossterm::event::KeyCode::Down => {
            if visible.is_empty() {
                return;
            }
            let cur = selector.state_selected();
            let cur_pos = visible.iter().position(|&i| i == cur).unwrap_or(0);
            let new_pos = (cur_pos + 1) % visible.len();
            selector.state_set_selected(visible[new_pos]);
        }
        crossterm::event::KeyCode::Backspace => {
            query.pop();
            *visible = compute_visible(query, selector.as_ref());
            // After filter change, keep selection valid (clamp to first
            // visible item) so Enter picks what the user actually sees.
            if let Some(&first) = visible.first() {
                selector.state_set_selected(first);
            }
        }
        crossterm::event::KeyCode::Esc => {
            query.clear();
            visible.clear();
        }
        crossterm::event::KeyCode::Enter => {
            // Translate the items-level `selected` index through the
            // current `visible` filter so the runtime picks what the
            // user sees highlighted.
            let outcome = if !visible.is_empty() {
                let cur = selector.state_selected();
                if !visible.contains(&cur) {
                    selector.state_set_selected(visible[0]);
                }
                selector.state_on_select()
            } else {
                selector.state_on_select()
            };
            match outcome {
                crate::selector::SelectorOutcome::Picked(_)
                | crate::selector::SelectorOutcome::Back => {
                    query.clear();
                    visible.clear();
                }
                crate::selector::SelectorOutcome::Cancelled => {
                    query.clear();
                    visible.clear();
                }
            }
        }
        crossterm::event::KeyCode::Char(c) => {
            query.push(c);
            *visible = compute_visible(query, selector.as_ref());
            // Reset selection to first visible item so Enter picks the
            // top match (matches the prior "always pick what I see" UX).
            if let Some(&first) = visible.first() {
                selector.state_set_selected(first);
            }
        }
        _ => {}
    }
}

fn compute_visible(query: &str, selector: &dyn crate::selector::SelectorState) -> Vec<usize> {
    if query.is_empty() {
        return (0..selector.state_items().len()).collect();
    }
    // The selector's own filter — see `SelectorState::state_filter`.
    selector.state_filter(query)
}

/// Recompute the visible rows after the session picker changed its list,
/// and keep the cursor on a row that is still there.
fn refresh_selector_view(
    selector: &mut Box<dyn crate::selector::SelectorState + Send>,
    query: &str,
    visible: &mut Vec<usize>,
) {
    *visible = compute_visible(query, selector.as_ref());
    let cur = selector.state_selected();
    if !visible.contains(&cur) {
        if let Some(&first) = visible.first() {
            selector.state_set_selected(first);
        }
    }
}

/// The session picker's own keymap: the built-in `app.session.*` bindings
/// plus the user's overrides for those actions.
///
/// It is a **separate** map on purpose. Pi binds `ctrl+d` to both
/// `app.exit` and `app.session.delete`
/// (`references/pi-0.85.1/src/ui/keybindings.ts:178`) — the same key,
/// two contexts. nini's global map keeps `Ctrl+D` for "quit", and the
/// picker resolves its keys against this map alone, so the two never meet.
fn session_selector_keymap() -> Vec<crate::keys::KeyBinding> {
    let mut map: Vec<crate::keys::KeyBinding> = crate::keys::default_keymap()
        .into_iter()
        .filter(|b| crate::keys::is_session_action(b.action))
        .collect();
    let snapshot: Vec<(crate::keys::KeyAction, crate::keys::Key)> = user_overrides_cache()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    for (action, key) in snapshot {
        if crate::keys::is_session_action(action) {
            map.retain(|b| b.action != action);
            map.push(crate::keys::KeyBinding { key, action });
        }
    }
    map
}

/// Helper for early-return in `submit_user_input`: drop state lock and
/// notify `done` (so the runtime loop wakes up). The actual selector open
/// happens in the loop body (which can mutate its `active_selector`
/// without deadlock).
fn drop_and_signal(_text: String, done: Arc<Notify>) {
    done.notify_waiters();
}

/// v0.16: `/workflow` is an async multi-agent pipeline. Spawn it on the
/// tokio runtime and write the result back when it finishes.
fn spawn_workflow(shared: &SharedState, done: Arc<Notify>, requirement: String) {
    use nini_core::workflow::{RoleProviders, WorkflowConfig, WorkflowEngine, WorkflowResult};

    let task_id = format!("wf-{}", chrono::Utc::now().format("%Y%m%d-%H%M%S"));
    let shared_arc = Arc::clone(shared);

    tokio::task::spawn(async move {
        let (provider, role_providers, tools) = {
            let g = lock_state(&shared_arc);
            (
                g.workflow_ctx.provider.clone(),
                g.workflow_ctx.role_providers.clone(),
                g.workflow_ctx.tools.clone(),
            )
        };

        let Some(provider) = provider else {
            let mut g = lock_state(&shared_arc);
            g.push_assistant("[workflow] no provider available".to_string());
            g.push_divider();
            g.run_state.status = "ready".to_string();
            done.notify_waiters();
            return;
        };

        let work_dir = std::env::temp_dir().join("nini-workflow");
        let _ = std::fs::create_dir_all(&work_dir);
        let engine = WorkflowEngine::new(WorkflowConfig::new(&work_dir));
        // v0.17: 优先使用按岗位的 provider（每个岗位连各自的模型服务）；
        // 未配置时回落到共享 provider（旧行为）。
        let providers = role_providers.unwrap_or_else(|| RoleProviders::shared(provider));

        let result = engine
            .run_pipeline_with_provider(&task_id, &requirement, providers, tools)
            .await;

        let mut g = lock_state(&shared_arc);
        match &result {
            WorkflowResult::Completed(msg) => {
                g.push_assistant(format!("[workflow] {msg}"));
            }
            WorkflowResult::Stopped(msg) => {
                g.push_assistant(format!("[workflow] stopped: {msg}"));
            }
            WorkflowResult::Failed(msg) => {
                g.push_assistant(format!("[workflow] failed: {msg}"));
            }
        }
        g.push_divider();
        g.run_state.status = "ready".to_string();
        done.notify_waiters();
    });
}

/// Apply a confirmed selector's result to AppState. Returns the new model
/// name if the selector was ModelSelector (caller writes to state).
/// Persist a thinking level for the next run.
///
/// Loads the existing file first: `flush` writes the whole `Settings`, so
/// starting from a default manager would erase the user's theme and model
/// to record one word about thinking.
///
/// Without a settings path there is nowhere to write, and this does not
/// invent one - it reports, and the caller says so.
/// Persist a thinking level for the next run.
///
/// Loads the existing file first: `flush` writes the whole `Settings`, so
/// starting from a default manager would erase the user's theme and model
/// to record one word about thinking.
///
/// Without a settings path there is nowhere to write, and this does not
/// invent one - it reports, and the caller says so.
///
/// v0.10.3: the report used to be an `eprintln!`, which lands on the
/// alternate screen the TUI is painting. It is returned instead, and the
/// caller puts it in the transcript as a notice.
fn persist_thinking_level(path: Option<&std::path::Path>, level: &str) -> Option<String> {
    let Some(path) = path else {
        return Some(format!(
            "thinking level set to {level} for this session only (no settings file)"
        ));
    };
    let mut settings = crate::settings::SettingsManager::load_from_disk(path.to_path_buf());
    settings.set_default_thinking_level(level);
    if let Err(e) = settings.flush() {
        return Some(format!("thinking level not saved: {e}"));
    }
    None
}

/// `/settings` 里选中的分类 → 该打开的子选择器。
///
/// `/settings` 以前是惰性的：选一个分类什么都不会发生（模块 doc 自己
/// 写着 "picking a category does nothing"）。这个函数把"分类"接到真正
/// 的选择器上：
///
/// * `model` → [`crate::selectors::ModelSelector`]（目录 = 内置模型 +
///   用户自己 `models.json` 里声明的模型）
/// * `thinking` → [`crate::selectors::ThinkingSelector`]
/// * `theme` → [`crate::selectors::ThemeSelector`]
///
/// 返回 `None` 表示"这个分类没有子选择器"（只读行，比如存活阈值）——
/// 那时由 `apply_selector_result` 推一条 notice，告诉用户去哪儿改。
///
/// 只有用户**真的选了**一行时才接上：取消（Esc）时 `result` 是 None，
/// 不能因为光标停在某一行就替用户打开一个选择器。
pub fn chained_selector(
    selector: &mut Box<dyn crate::selector::SelectorState + Send>,
    shared: &SharedState,
) -> Option<Box<dyn crate::selector::SelectorState + Send>> {
    use crate::selectors::model::ModelSelector;
    use crate::selectors::settings::SettingsSelector;
    use crate::selectors::theme::ThemeSelector;
    use crate::selectors::thinking::ThinkingSelector;

    let settings_sel = selector
        .state_as_any_mut()
        .downcast_mut::<SettingsSelector>()?;
    // `result` 是"用户选了哪一行"（取消时是 None）。
    let picked = settings_sel.result.clone()?;
    match picked.as_str() {
        "model" => {
            // 和 `/model` 用同一份目录：内置模型 + 用户自己 models.json 里
            // 声明的模型 —— 用户网关上的那个模型通常不在内置目录里。
            let current_model = lock_state(shared).model_state.model.clone();
            let mut specs = nini_core::model_runtime::ModelRuntime::with_defaults().list();
            specs.extend(lock_state(shared).model_state.user_models.clone());
            Some(Box::new(ModelSelector::from_specs(
                specs,
                Some(&current_model),
            )))
        }
        "thinking" => {
            let current = lock_state(shared).model_state.thinking_level.clone();
            Some(Box::new(ThinkingSelector::new(current.as_deref())))
        }
        "theme" => {
            // 当前生效的主题 = runtime 读的那份快照（不是文件里的值 ——
            // 文件里的值在启动时并没有被读进快照）。
            let current = lock_state(shared)
                .model_state
                .settings_snapshot
                .theme
                .clone();
            Some(Box::new(ThemeSelector::new(Some(&current))))
        }
        _ => None,
    }
}

/// 主题改了之后，让渲染立刻用上新的那份。
///
/// 渲染用的是启动时解析出来的 `theme`（每帧重新解析会把用户的
/// `themes/<name>.json` 读一遍），所以改了主题必须显式把它换掉 ——
/// 否则屏幕上的颜色不变，而状态栏已经报了一个新名字。
fn refresh_theme(shared: &SharedState, theme: &mut crate::theme::Theme, applied: &mut String) {
    let configured = lock_state(shared)
        .model_state
        .settings_snapshot
        .theme
        .clone();
    if configured == *applied {
        return;
    }
    *applied = configured.clone();
    *theme = crate::theme::Theme::resolve(&configured);
}

fn apply_selector_result(
    mut selector: Box<dyn crate::selector::SelectorState + Send>,
    shared: &SharedState,
) -> Option<String> {
    // Downcast to concrete selectors to read their `result` field, then
    // persist via SettingsManager / ProjectTrustStore / etc.
    use crate::selectors::model::ModelSelector;
    use crate::selectors::session::SessionSelector;
    use crate::selectors::settings::SettingsSelector;
    use crate::selectors::theme::ThemeSelector;
    use crate::selectors::thinking::ThinkingSelector;
    use crate::selectors::tree::TreeSelector;
    use crate::selectors::trust::TrustSelector;
    use crate::settings::SettingsManager;

    if let Some(model_sel) = selector.state_as_any_mut().downcast_mut::<ModelSelector>() {
        let model = model_sel.result.clone();
        if let Some(m) = &model {
            // 写盘：此前这里建了一个 `SettingsManager::default()`、把模型写进
            // 它、然后丢掉 —— 什么都没写。用户选完模型重启就没了。
            //
            // 现在用**真实的 settings 文件**（`settings_path` 由 nini-cli 在
            // 启动时给出）：读进来 → 改 → flush（merge 式，用户自己写的其它
            // 键保留）。
            let path = lock_state(shared).model_state.settings_path.clone();
            match path {
                Some(p) => {
                    let mut settings = SettingsManager::load_from_disk(p);
                    settings.set_default_model(m.clone());
                    if let Err(e) = settings.flush() {
                        push_notice(
                            shared,
                            format!("could not write the model to settings.json: {e}"),
                        );
                    }
                }
                None => {
                    push_notice(
                        shared,
                        "no settings file to write the model into — it applies to this \
                         session only",
                    );
                }
            }
        }
        return model;
    }
    if let Some(think_sel) = selector
        .state_as_any_mut()
        .downcast_mut::<ThinkingSelector>()
    {
        if let Some(level) = &think_sel.result {
            // This built `SettingsManager::default()`, wrote the level into
            // it, and dropped it. Nothing was loaded from the settings file
            // and nothing was written back, so choosing a level from the
            // selector had no effect at all.
            let path = lock_state(shared).model_state.settings_path.clone();
            if let Some(msg) = persist_thinking_level(path.as_deref(), level) {
                push_notice(shared, msg);
            }
            lock_state(shared).model_state.thinking_level = Some(level.clone());
        }
        return None;
    }
    if let Some(theme_sel) = selector.state_as_any_mut().downcast_mut::<ThemeSelector>() {
        if let Some(name) = theme_sel.result.clone() {
            // 写盘（merge 式，只改 theme 这一个键）。失败要说出来：主题
            // 没存住 = 下次启动又变回去，而用户以为它存住了。
            if let Some(err) = theme_sel.persist() {
                push_notice(shared, err);
            }
            // 立刻生效：runtime 读的是 settings_snapshot.theme（渲染用的
            // 那份 theme 由 `refresh_theme` 跟着换）。
            let mut g = lock_state(shared);
            g.model_state.settings_snapshot.theme = name.clone();
            g.ui_state.theme_name = Some(name.clone());
        }
        return None;
    }
    if let Some(trust_sel) = selector.state_as_any_mut().downcast_mut::<TrustSelector>() {
        if let Some(decision) = trust_sel.result {
            // Persist to ProjectTrustStore.
            let cwd = trust_sel.cwd.clone();
            if let Some(path) = nini_core::paths::trust_file() {
                let mut store =
                    nini_core::project_trust::ProjectTrustStore::load(&path).unwrap_or_default();
                store.set(&cwd, decision);
                if let Err(e) = store.save(&path) {
                    // This was `let _ =` on a `save` that wrote nothing at
                    // all, so a trust decision that could not be recorded
                    // looked exactly like one that had been.
                    push_notice(
                        shared,
                        format!("trust: could not write {}: {e}", path.display()),
                    );
                }
            }
        }
        return None;
    }
    if let Some(session_sel) = selector
        .state_as_any_mut()
        .downcast_mut::<SessionSelector>()
    {
        if let Some(path_str) = session_sel.result.clone() {
            // Load the session file into AppState.
            let path = std::path::PathBuf::from(&path_str);
            // The lock is taken and released before the notice is
            // pushed: `Mutex` is not reentrant, and the notice needs
            // the very lock `session_load` was holding.
            let loaded = lock_state(&shared).session_load(path);
            if let Err(e) = loaded {
                push_notice(shared, format!("session load failed: {e}"));
            }
        }
        return None;
    }
    if let Some(tree_sel) = selector.state_as_any_mut().downcast_mut::<TreeSelector>() {
        // Compute branch summary for the picked branch and:
        // (a) surface a preview in the transcript,
        // (b) record the full summary into the session so
        //     the next user turn has it as context (Pi parity — mirrors
        //     the session's live-message table). v0.11 (A4/Q1): it does
        //     **not** go into a user-message queue any more.
        let session_arc = lock_state(&shared).session_state.session.clone();
        let prev_status = lock_state(&shared).run_state.status.clone();
        lock_state(&shared).run_state.status = "branch summary: computing…".into();
        if let Some(arc) = session_arc {
            // v0.10 (fix): was `if let Ok(guard) = arc.try_lock()`, and the
            // summary is the point of picking a branch — a skipped one left
            // the status line reading "branch summary: computing…" forever,
            // because the status was restored inside the same `if let`.
            let entries = crate::state::lock_session(&arc).entries.clone();
            {
                let summary = tree_sel.summarize_at(0, &entries);
                if let Some(s) = summary {
                    // (a) Preview in transcript.
                    let truncated: String = if s.len() > 400 {
                        let mut t = s.clone();
                        t.truncate(400);
                        t.push_str("…");
                        t
                    } else {
                        s.clone()
                    };
                    let len = truncated.len();
                    let mut g = lock_state(&shared);
                    g.push_assistant(format!("(branch summary: {len} chars)\n{truncated}",));
                    g.push_divider();
                    // (b) Record the full summary into the session.
                    //
                    // v0.11 (A4/Q1)：分支摘要**不再**进用户消息队列。
                    // 队列里只该有**用户说的话**；分支摘要是 nini 自己
                    // 产生的上下文，不是用户指令。Pi 的做法是把它记进
                    // session（`agent-session.ts#recordBashResult` 记 bash
                    // 结果，同理），而不是当成一条用户消息排队。
                    //
                    // **session 内容不变**：今天这条摘要也是以一条 User
                    // 消息被冲刷进 session 的，只是时机提前了。
                    g.deliver_queued_user(format!("[BRANCH SUMMARY]\n\n{}", s,));
                }
                lock_state(&shared).run_state.status = prev_status;
            }
        }
        return None;
    }
    if let Some(settings_sel) = selector
        .state_as_any_mut()
        .downcast_mut::<SettingsSelector>()
    {
        // The comment here used to claim "the settings manager inside the
        // selector persists to disk via its internal mechanism". There is
        // no manager inside the selector, only a snapshot, and nothing was
        // persisted. It then called `apply(0)`, which ignored its index, so
        // picking "theme" or "thinking" returned the model name and this
        // function reported a model change that had not happened.
        //
        // 走到这里 = 这个分类**没有**子选择器（有子选择器的分类在选择器
        // 关闭时就被 `chained_selector` 接走了，不会走到这一段）。所以这里
        // 要告诉用户去哪儿改 —— 一行死胡同比不说更糟。
        if let Some(category) = settings_sel.result.clone() {
            if let Some(msg) = crate::selectors::settings::read_only_notice(&category) {
                push_notice(shared, msg);
            }
        }
        None
    } else if let Some(palette) = selector
        .state_as_any_mut()
        .downcast_mut::<crate::command_palette::CommandPalette>()
    {
        // F015: the user picked a palette entry. Read the selected
        // item and dispatch based on its id prefix.
        use crate::selector::SelectorState;
        let selected_idx = palette.state_selected();
        let items = palette.state_items();
        if let Some(item) = items.get(selected_idx) {
            // Read the id first so we can drop the lock before
            // mutating shared state via dispatch().
            let id = item.value.clone();
            let label = item.label.clone();
            match id.as_str() {
                id if id.starts_with("cmd:/") => {
                    // Inject the slash command into the input buffer
                    // and call submit_user_input via the same path
                    // the runtime uses for an Enter keypress.
                    let name = id.trim_start_matches("cmd:/").to_string();
                    let cmd_line = format!("/{name}");
                    let mut g = lock_state(&shared);
                    g.input.text.clear();
                    g.input.cursor = 0;
                    drop(g);
                    if let Some((cmd_id, args)) = crate::commands::parse(&cmd_line) {
                        let mut g2 = lock_state(&shared);
                        let mut settings = crate::settings::SettingsManager::default();
                        let result =
                            crate::commands::dispatch(&mut g2, &mut settings, cmd_id, &args);
                        // Mirror the runtime's submit_user_input Output
                        // branch so palette-dispatched commands actually
                        // show their output.
                        if let Some(err) = result.error {
                            g2.push_assistant(format!("[command error] {err}"));
                            g2.push_divider();
                        }
                        match result.outcome {
                            crate::commands::CommandOutcome::Output(lines) => {
                                for line in lines {
                                    g2.push_assistant(line);
                                }
                                g2.push_divider();
                            }
                            crate::commands::CommandOutcome::Quit => {
                                g2.run_state.mode = crate::state::RunMode::Quitting;
                            }
                            crate::commands::CommandOutcome::PromptArgument { prompt, next: _ } => {
                                g2.push_assistant(format!("(prompt: {prompt})"));
                                g2.push_divider();
                            }
                        }
                    }
                }
                "action:clear" => {
                    let mut g = lock_state(&shared);
                    // v0.8.9 (P1-5): a stale `scroll_offset` from a
                    // longer transcript would survive the clear and
                    // render an empty box.
                    let ts = Arc::make_mut(&mut g.transcript_state);
                    ts.lines.clear();
                    ts.reset_view();
                    // v0.8.9 (perf): the line indices are about to be
                    // reused by new content.
                    g.invalidate_item_counts();
                    g.push_divider();
                }
                "action:exit" => {
                    let mut g = lock_state(&shared);
                    g.run_state.mode = RunMode::Quitting;
                }
                _ => {
                    let mut g = lock_state(&shared);
                    g.push_assistant(format!("[palette] unknown action id: {}", id));
                    g.push_divider();
                    let _ = label;
                }
            }
        }
        None
    } else {
        None
    }
}

// Status-string cleanup: every selector branch above eventually falls
// through to here; we reset state.run_state.status to "ready" so that stale
// strings like "switch model (not yet implemented)" or
// "open_selector:model" don't linger after the selector closes.
fn clear_status_after_selector(shared: &SharedState) {
    if let Ok(mut g) = shared.lock() {
        if g.run_state.status.starts_with("open_selector:")
            || g.run_state.status == "switch model (not yet implemented)"
        {
            g.run_state.status = "ready".to_string();
        }
    }
}

/// F020: handle Ctrl+G / `/editor` — the external editor dance.
///
/// We:
///   1. Snapshot the current input buffer.
///   2. Leave the alternate screen + disable raw mode + show cursor.
///   3. Spawn `$VISUAL` / `$EDITOR` / `nano` / `vi` on a temp file
///      pre-populated with the snapshot.
///   4. Read the file back; if it changed, replace the input buffer.
///   5. Re-enter the alternate screen + enable raw mode + hide cursor
///      + force a full redraw (the alternate screen is wiped on entry).
///
/// Anything that can fail does so gracefully — we surface the error
/// to the status bar / transcript and continue. The TUI itself is
/// restored unconditionally via a try-finally-style pattern so a
/// crash in the editor child doesn't leave the user with a broken
/// terminal.
fn handle_external_editor_dance(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    shared: &SharedState,
    guard: &mut Option<crate::terminal_guard::TerminalGuard>,
) {
    // 1. Snapshot input and clear the flag.
    let (initial_text, initial_cursor) = {
        let mut g = lock_state(&shared);
        g.run_state.pending_external_editor = false;
        (g.input.text.clone(), g.input.cursor)
    };

    // 2. Suspend the TUI.
    // We deliberately use execute! on stdout rather than on the
    // terminal's backend: crossterm's LeaveAlternateScreen /
    // disable_raw_mode write to the file descriptor directly,
    // and the terminal wrapper holds its own buffered copy. Going
    // through execute!() bypasses the buffer and reaches the real
    // stdout immediately.
    {
        let mut stdout = stdout();
        let _ = execute!(stdout, DisableMouseCapture);
        let _ = execute!(stdout, LeaveAlternateScreen);
        let _ = disable_raw_mode();
        crate::signals::mark_alt_screen(false);
        crate::signals::mark_raw_mode(false);
        let _ = execute!(stdout, crossterm::cursor::Show);
    }

    // 3. The editor runs in the user's **real** terminal, not in the
    // TUI's. The guard would swallow the editor's diagnostics — `vim:
    // error reading ...`, `code: command not found` — into a
    // transcript that is *not on screen* right now, so the user would
    // never see them. The guard is therefore taken down for the
    // duration of the editor and put back afterwards.
    crate::terminal_guard::suspend_for_external_editor(guard);

    // 4. Spawn the editor synchronously. This call blocks the
    // run loop until the user finishes editing. That's OK —
    // the TUI is suspended, so no UI updates are expected.
    let result = crate::editor::edit_in_external_editor(&initial_text);

    // 5. Put the guard back before the TUI paints again: the library's
    // stderr must not land on the frame we are about to draw. If the
    // guard cannot be installed, the TUI keeps running without it —
    // noisier, but not broken — and says so in the transcript.
    if let Err(e) = crate::terminal_guard::resume_after_external_editor(guard) {
        push_notice(
            shared,
            format!("terminal guard not reinstalled after the editor: {e}"),
        );
    }

    // 6. Resume the TUI BEFORE applying the result. We must be
    // able to write to the terminal again to redraw the new state.
    {
        let mut stdout = stdout();
        let _ = enable_raw_mode();
        crate::signals::mark_raw_mode(true);
        let _ = execute!(stdout, EnterAlternateScreen);
        crate::signals::mark_alt_screen(true);
        let _ = execute!(stdout, crossterm::cursor::Hide);
    }

    // 7. Apply the result (or the error) and force a redraw.
    match result {
        Ok(Some(new_text)) => {
            let mut g = lock_state(&shared);
            // Replace the entire input buffer + push an undo snapshot
            // so Ctrl+Z restores the pre-edit version.
            g.input.replace_whole(new_text.clone());
            g.run_state.status = format!("editor: {} chars", new_text.chars().count());
        }
        Ok(None) => {
            // No change.
            let mut g = lock_state(&shared);
            g.run_state.status = "editor: no changes".to_string();
            // Suppress the unused warning on initial_cursor.
            let _ = initial_cursor;
        }
        Err(e) => {
            let mut g = lock_state(&shared);
            g.run_state.status = format!("editor error: {e}");
            g.push_assistant(format!("[editor error] {e}"));
            g.push_divider();
        }
    }

    // 8. Force the next render — terminal.clear() wipes any stale
    // content from the editor session.
    let _ = terminal.clear();
}

/// Ctrl+X —— 复制最后一条助手消息（Pi 的 `app.message.copy`）。
///
/// 找法与 `/copy`（`commands/dispatch.rs#cmd_copy`）一致：反向遍历转录，
/// 取最后一条 `TranscriptLine::AssistantText`。
///
/// 成功与失败**都要让用户看见**：
/// - 成功：`(copied N bytes to clipboard)`；
/// - 失败：把剪贴板给的原因**原样**说出来（nini 的剪贴板只有写没有读，
///   无头环境里失败是常态，不是例外）；
/// - 压根没有助手消息：说一句「没有可复制的」。
fn copy_last_assistant(state: &mut AppState) {
    let last = state
        .transcript_state
        .lines
        .iter()
        .rev()
        .find_map(|l| match l {
            TranscriptLine::AssistantText(s) => Some(s.clone()),
            _ => None,
        });
    let Some(msg) = last else {
        state.push_notice("(no assistant message to copy)".to_string());
        return;
    };
    match crate::clipboard::copy(&msg) {
        Ok(()) => state.push_notice(format!("(copied {} bytes to clipboard)", msg.len())),
        Err(reason) => state.push_notice(format!("(copy failed: {reason})")),
    }
}

/// Ctrl+Z —— 挂起到后台（Pi 的 `app.suspend`）。
///
/// 照 Pi 的 `interactive-mode.ts#handleCtrlZ`（约 4088 行）：
/// 1. Windows 上**不做**——Pi 明确拒绝（"Suspend to background is not
///    supported on Windows"），nini 同样拒绝并说明原因；
/// 2. 离开 raw mode + alternate screen（终端回到普通状态，挂起期间用户
///    用的是自己的 shell）；
/// 3. 给**进程组**发 `SIGTSTP`（`kill(0, …)`，0 = 自己的进程组）——
///    整个进程组停住，等 `SIGCONT` 把它叫醒；
/// 4. 醒来后重新进入 raw mode + alternate screen，并**强制重绘一帧**
///    （alternate screen 重新进入后是空的，而 ratatui 手里还记着旧帧，
///    不强制重绘就会留下半张空屏）。
///
/// 收尾/恢复的顺序与外部编辑器那套 dance（`handle_external_editor_dance`）
/// 一致：先用 `execute!` 直接写 stdout 离开屏幕，再关 raw mode；回来时反着来。
fn suspend_to_background(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    guard: &mut Option<crate::terminal_guard::TerminalGuard>,
    shared: &SharedState,
) {
    #[cfg(windows)]
    {
        // Pi 明确拒绝，nini 同样拒绝并说明原因。
        let _ = (terminal, guard);
        push_notice(
            shared,
            "Suspend to background is not supported on Windows".to_string(),
        );
        return;
    }
    #[cfg(not(windows))]
    {
        // 2. 离开 raw mode + alternate screen。
        {
            let mut stdout = stdout();
            let _ = execute!(stdout, DisableMouseCapture);
            let _ = execute!(stdout, LeaveAlternateScreen);
            let _ = disable_raw_mode();
            crate::signals::mark_alt_screen(false);
            crate::signals::mark_raw_mode(false);
            let _ = execute!(stdout, crossterm::cursor::Show);
        }
        // 转录屏已经不在了，诊断信息要落到**真实终端**上——与外部编辑器
        // 同一套处理：摘掉守护进程，回来再装回去。
        crate::terminal_guard::suspend_for_external_editor(guard);

        // 3. 给**进程组**发 SIGTSTP（0 = 自己的进程组）。
        //
        // 进程在这里停住，直到 SIGCONT 把它叫醒；醒来后代码从下一行继续。
        //
        // SAFETY: `kill(2)` 只发信号，不触碰内存。
        let failed = unsafe { libc::kill(0, libc::SIGTSTP) } != 0;
        let reason = if failed {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };

        // 4. 醒了：先把守护进程装回来（转录屏马上又要有了，库里的 stderr
        //    不能落到画面上），再重新进入 raw mode + alternate screen。
        //
        //    顺序与外部编辑器那套 dance 一致。
        if let Err(e) = crate::terminal_guard::resume_after_external_editor(guard) {
            push_notice(
                shared,
                format!("terminal guard not reinstalled after suspend: {e}"),
            );
        }
        {
            let mut stdout = stdout();
            let _ = enable_raw_mode();
            crate::signals::mark_raw_mode(true);
            let _ = execute!(stdout, EnterAlternateScreen);
            crate::signals::mark_alt_screen(true);
            let _ = execute!(stdout, crossterm::cursor::Hide);
            let _ = execute!(stdout, EnableMouseCapture);
        }
        // 强制重绘一帧：alternate screen 重新进入后是空的，ratatui 手里
        // 还记着旧帧——不 `clear()` 就会留下半张空屏。
        let _ = terminal.clear();
        if let Some(e) = reason {
            push_notice(shared, format!("suspend failed: {e}"));
        }
    }
}

/// Cycle to the next/previous model in `state.model_state.models_cycle`.
/// Updates `state.model_state.model`, persists to settings.json, and updates status.
fn cycle_model(state: &mut crate::state::AppState, direction: i32) {
    if state.model_state.models_cycle.is_empty() {
        state.run_state.status = "(no model cycle configured; use /model)".to_string();
        return;
    }
    // Find current model in cycle; advance by `direction`.
    let current_pos = state
        .model_state
        .models_cycle
        .iter()
        .position(|m| m == &state.model_state.model)
        .unwrap_or(0);
    let n = state.model_state.models_cycle.len() as i32;
    let mut new_pos = current_pos as i32 + direction;
    if new_pos < 0 {
        new_pos += n;
    } else if new_pos >= n {
        new_pos -= n;
    }
    let new_pos = new_pos as usize;
    state.model_state.models_cycle_idx = Some(new_pos);
    let new_model = state.model_state.models_cycle[new_pos].clone();
    state.set_model(new_model.clone());
    // Persist to settings.json if the runtime wired in a real path.
    let mut settings = match state.model_state.settings_path.clone() {
        Some(p) => crate::settings::SettingsManager::load_from_disk(p),
        None => crate::settings::SettingsManager::default(),
    };
    settings.set_default_model(&new_model);
    state.run_state.status = format!("model: {new_model}");
}

/// Cycle thinking level through the standard set.
fn cycle_thinking(state: &mut crate::state::AppState, direction: i32) {
    const LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];
    // Read current level from dedicated state field; fall back to "medium"
    // if never set.
    let current = state
        .model_state
        .thinking_level
        .as_deref()
        .unwrap_or("medium");
    let current_pos = LEVELS.iter().position(|l| *l == current).unwrap_or(3);
    let n = LEVELS.len() as i32;
    let mut new_pos = current_pos as i32 + direction;
    if new_pos < 0 {
        new_pos += n;
    } else if new_pos >= n {
        new_pos -= n;
    }
    let new_level = LEVELS[new_pos as usize];
    // The per-model branch called `set_model_thinking_level`, an empty
    // function, so `/thinking` persisted nothing whenever a model was
    // selected - the normal case. And neither branch called `flush`, so
    // even the working one never reached disk.
    //
    // There is no per-model level to write. Pi persists one knob,
    // `defaultThinkingLevel`
    // (`pi-coding-agent/src/core/settings-manager.ts:753`); its per-model
    // levels come from the `--models` CLI scope (`core/model-resolver.ts:
    // 295`, `provider/*:high`), a runtime concept nini does not have.
    if let Some(msg) = persist_thinking_level(state.model_state.settings_path.as_deref(), new_level)
    {
        state.push_notice(msg);
    }
    // Also update live state so the selector stays in sync.
    state.model_state.thinking_level = Some(new_level.to_string());
    state.run_state.status = format!("thinking: {new_level}");
}

/// The completion-popup part of the Enter path (runtime dispatch point).
///
/// Returns `true` when the submit should go on, `false` when the popup
/// consumed the keypress (the completion was inserted instead of the text
/// being submitted).
///
/// v0.11 (A4)：抽出来是为了让 **Enter** 与 **Alt+Enter** 走**同一份**弹窗
/// 判定（Pi 的 `interactive-mode.ts#handleFollowUp`：空闲时 Alt+Enter ≡
/// Enter）——复制两份就会迟早分叉。
fn submit_popup_gate(state: &mut AppState) -> bool {
    // v0.6: smarter Enter behavior when the completion popup is
    // open. v0.5 always just inserted the highlighted completion
    // into the buffer, requiring a second Enter to actually
    // submit. Now we:
    //   * If exactly one item matches (or the typed prefix is
    //     already exact): submit immediately.
    //   * If multiple candidates AND the highlighted item carries
    //     an `argument_hint`: insert the full command + space
    //     and leave the cursor for arguments (don't submit yet).
    //   * If multiple candidates AND no hint: insert + submit in
    //     one shot.
    //
    // Tab still does the pure "accept" path, so power users can
    // always preview before submitting.
    if let Some(popup) = state.ui_state.completion.as_ref() {
        let items = &popup.items;
        let unique = items.len() == 1;
        let exact = state
            .input
            .text
            .trim_start()
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .map(|cmd| items.iter().any(|i| i.name == cmd))
            .unwrap_or(false);
        if unique || exact {
            // Fall through to submit below — but clear the popup
            // first so submit_user_input sees Editing without
            // completion.
            state.ui_state.completion = None;
        } else if popup.selected_item_has_argument_hint() {
            state.apply_completion();
            return false;
        } else {
            state.apply_completion();
            // Don't return — let submit proceed.
            state.ui_state.completion = None;
        }
    }
    if state.ui_state.completion.is_some() {
        state.apply_completion();
        return false;
    }
    true
}

fn handle_key(
    k: KeyEvent,
    shared: &SharedState,
    agent_driver: &AgentDriver,
    done: Arc<Notify>,
    event_tx: tokio::sync::watch::Sender<bool>,
    // 挂起（Ctrl+Z）要动终端：离开/重进 alternate screen、强制重绘一帧。
    // 只有运行循环才拿得到 `&mut Terminal` 与守护进程，所以这两个参数
    // 跟着按键处理一路传下来。
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    guard: &mut Option<crate::terminal_guard::TerminalGuard>,
) {
    let mut state = lock_state(&shared);
    let key: Key = k.into();
    let action = resolve_with_user_overrides(key);
    // Drop the lock while we hold it; the rest of the match needs it.

    match action {
        KeyAction::Insert(c) => {
            // F019: search-mode special keys (n/N) jump matches.
            if state.ui_state.search.is_some() {
                if c == 'n' {
                    state.search_next();
                    return;
                } else if c == 'N' {
                    state.search_prev();
                    return;
                }
                // Otherwise treat as query char.
                if let Some(search) = state.ui_state.search.as_mut() {
                    search.query.push(c);
                }
                let q = state
                    .ui_state
                    .search
                    .as_ref()
                    .map(|s| s.query.clone())
                    .unwrap_or_default();
                state.update_search_query(q);
                return;
            }
            // v0.10.1 (M1): no mode gate. The neighbours — Backspace,
            // Delete, Move*, Kill*, Undo, ClearInput — never had one, so a
            // running turn could delete text and move the caret but could
            // not type a character. Pi's editor is a separate component and
            // `isStreaming` never decides whether it accepts keystrokes
            // (`interactive-mode.ts#streamingBehavior`).
            state.input.insert_char(c);
            state.refresh_completion();
        }
        KeyAction::OpenSearch => {
            // F019: open search when input is empty AND no popup is up;
            // otherwise insert literal `/` so the user can still type
            // a slash command.
            if state.run_state.mode == RunMode::Editing
                && state.ui_state.completion.is_none()
                && state.input.text.is_empty()
            {
                state.begin_search();
            } else if state.run_state.mode == RunMode::Editing {
                state.input.insert_char('/');
                state.refresh_completion();
            }
        }
        KeyAction::OpenCommandPalette => {
            // F015 Ctrl+K: open the command palette. Works from any
            // editing state; closes any open slash popup first.
            if state.run_state.mode == RunMode::Editing {
                state.ui_state.completion = None;
                state.run_state.status = "open_selector:palette".to_string();
            }
        }
        KeyAction::CopyLastAssistant => {
            // Ctrl+X —— 复制最后一条助手消息（Pi 的 `app.message.copy`）。
            copy_last_assistant(&mut state);
        }
        KeyAction::Suspend => {
            // Ctrl+Z —— 挂起到后台（Pi 的 `app.suspend`）。
            //
            // 挂起要动终端，所以先把状态锁放掉：挂起期间（进程停在
            // SIGTSTP 上）整场对话不该被一把锁按住。
            drop(state);
            suspend_to_background(terminal, guard, &shared);
        }
        KeyAction::PasteImage => {
            // One implementation, two dispatch sites: try the image first,
            // and when the clipboard holds no image, paste the text at the
            // cursor. See `paste_from_clipboard`.
            paste_from_clipboard(&mut state);
        }
        KeyAction::Newline => {
            // v0.10.1 (M1): same as Insert — a multi-line prompt is being
            // composed, not submitted.
            state.input.insert_char('\n');
            state.refresh_completion();
        }
        KeyAction::Backspace => {
            // F019: search-mode backspace mutates the query, not the
            // input buffer.
            if state.ui_state.search.is_some() {
                if let Some(search) = state.ui_state.search.as_mut() {
                    search.query.pop();
                }
                let q = state
                    .ui_state
                    .search
                    .as_ref()
                    .map(|s| s.query.clone())
                    .unwrap_or_default();
                state.update_search_query(q);
                return;
            }
            state.input.backspace();
            state.refresh_completion();
        }
        KeyAction::Delete => {
            state.input.delete();
            state.refresh_completion();
        }
        KeyAction::MoveLeft => {
            if state.ui_state.completion.is_some() {
                state.ui_state.completion.as_mut().unwrap().select_up();
            } else {
                state.input.move_left();
            }
        }
        KeyAction::MoveRight => {
            if state.ui_state.completion.is_some() {
                state.ui_state.completion.as_mut().unwrap().select_down();
            } else {
                state.input.move_right();
            }
        }
        KeyAction::MoveLineStart => state.input.move_to_start(),
        KeyAction::MoveLineEnd => state.input.move_to_end(),
        KeyAction::MoveWordLeft => state.input.move_word_left(),
        KeyAction::MoveWordRight => state.input.move_word_right(),
        // v0.10.2: Pi's three-step ladder — see `move_prompt_vertically`.
        KeyAction::MoveUp => {
            if state.ui_state.completion.is_some() {
                state.ui_state.completion.as_mut().unwrap().select_up();
            } else {
                move_prompt_vertically(&mut state, -1);
            }
        }
        KeyAction::MoveDown => {
            if state.ui_state.completion.is_some() {
                state.ui_state.completion.as_mut().unwrap().select_down();
            } else {
                move_prompt_vertically(&mut state, 1);
            }
        }
        KeyAction::KillToLineStart => state.input.kill_to_line_start(),
        KeyAction::KillToLineEnd => state.input.kill_to_line_end(),
        KeyAction::KillWordBackward => state.input.kill_word_backward(),
        KeyAction::KillWordForward => state.input.kill_word_forward(),
        KeyAction::Yank => {
            if !state.input.yank() {
                state.run_state.status = "(kill ring empty)".to_string();
            }
        }
        KeyAction::YankPop => {
            if !state.input.yank_pop() {
                state.run_state.status = "(no previous yank)".to_string();
            }
        }
        KeyAction::Undo => {
            if !state.input.undo() {
                state.run_state.status = "(nothing to undo)".to_string();
            }
        }
        KeyAction::ClearInput => state.input.clear(),
        KeyAction::AcceptCompletionOrInsertTab => {
            if state.ui_state.completion.is_some() {
                state.apply_completion();
            } else if state.run_state.mode == RunMode::Editing {
                // No popup: insert literal tab.
                state.input.insert_char('\t');
            }
        }
        KeyAction::Submit => {
            // v0.10.1 (M1): while a turn is running, Enter queues instead of
            // spawning a second agent. Two agents sharing one
            // `SharedState` and one session file is not what the user meant,
            // and Pi steers the message into the running turn instead.
            if state.run_state.mode == RunMode::Running {
                if state.ui_state.completion.is_some() {
                    state.apply_completion();
                } else {
                    let text = state.input.submit();
                    if !text.trim().is_empty() {
                        queue_while_running(&mut state, &text, QueueKind::Steer);
                    }
                }
                return;
            }
            // v0.6: smarter Enter behavior when the completion popup is
            // open — 见 `submit_popup_gate`（Enter 与 Alt+Enter 共用）。
            if !submit_popup_gate(&mut state) {
                return;
            }
            // v0.15 (B4a)：`!cmd` / `!!cmd` 不再在事件循环里同步跑完。
            //
            // 此前这条路径把 `BashRunner::run_blocking` 直接调在 UI 线程上：
            // 命令跑完之前不重绘、不出输出、Esc 完全无效（只有 runner 自己
            // 的 10 s 超时能结束它）。现在它起一个后台作业，块由 collector
            // 线程逐块写进同一条转录行，并叫醒循环重绘。
            //
            // 只解释**用户亲手提交**的文本（A4 的那条不许被破坏），
            // 所以这里看的是 `state.input`，不是自动投递的显式文本。
            //
            // 判定用的是**原始前缀**（`!`），与 `submit_user_input_inner`
            // 里那条分支同一条规则——两处若用不同规则，同一行输入会在
            // 两个入口得到不同的解释。
            let is_bash_input = state.input.text.starts_with('!');
            // v0.11 (N5)：中止信号**不再**在这里创建——它在
            // `submit_user_input_inner` 里创建（每一轮的唯一入口），
            // 否则自动投递那条路径（轮后把队列里的消息送出去）就没有
            // 信号可用。
            //
            // 放锁：`start_bash_job_from_input` 自己要拿这把锁（std 的
            // Mutex 不可重入，握着它再拿就是死锁）。
            drop(state);
            if is_bash_input && start_bash_job_from_input(shared, event_tx.clone()) {
                return;
            }
            submit_user_input(shared, agent_driver, done, event_tx.clone());
        }
        KeyAction::FollowUp => {
            // v0.11 (A4)：Alt+Enter —— Pi 的 **followUp** 队列。
            //
            // Pi: `interactive-mode.ts#handleFollowUp` —— 流式中
            // `prompt(text,{streamingBehavior:"followUp"})` 进
            // `agent-session.ts#_followUpMessages`；**空闲时 Alt+Enter
            // ≡ Enter**（走 `editor.onSubmit`，即一次普通提交）。
            if state.run_state.mode == RunMode::Running {
                if state.ui_state.completion.is_some() {
                    state.apply_completion();
                } else {
                    let text = state.input.submit();
                    if !text.trim().is_empty() {
                        queue_while_running(&mut state, &text, QueueKind::FollowUp);
                    }
                }
                return;
            }
            // 空闲：与 Enter 同路（同一个弹窗处理 helper）。
            if !submit_popup_gate(&mut state) {
                return;
            }
            drop(state);
            submit_user_input_with_kind(
                shared,
                agent_driver,
                done,
                event_tx.clone(),
                QueueKind::FollowUp,
            );
        }
        KeyAction::DequeueMessages => {
            // Alt+Up —— 把排队的消息取回输入框（Pi 的 `app.message.dequeue`）。
            //
            // Pi: `interactive-mode.ts#handleDequeue` → `restoreQueuedMessagesToEditor()`
            // （**不带** `{ abort: true }`：取回不中止回合）。
            dequeue_messages(&mut state);
        }
        KeyAction::Abort => match escape_action(&state) {
            EscapeAction::CloseCompletion => {
                state.ui_state.completion = None;
            }
            EscapeAction::EndSearch => {
                // Esc exits transcript search (F019).
                state.end_search();
                state.run_state.status = "ready".to_string();
            }
            EscapeAction::CancelQuit => {
                // Esc cancels the pending Ctrl+D quit confirmation.
                state.run_state.pending_quit = None;
                state.run_state.status = "ready".to_string();
            }
            EscapeAction::AbortTurn => {
                // Signal the agent to abort, then hand the editor back.
                //
                // v0.10.1 (M1): the queue goes back to the editor FIRST —
                // Pi: `restoreQueuedMessagesToEditor({ abort: true })`
                // merges queued messages with what is being typed and
                // returns, then aborts (`interactive-mode.js:3615`). Doing
                // it in that order means an interrupt never destroys
                // something the user wrote and had queued.
                let restored = return_queue_to_editor(&mut state);
                if let Some(sig) = state.run_state.abort_signal.as_ref() {
                    // v0.11 (N5)：`trigger()` 而不是 `notify_waiters()`——
                    // 后者不留存许可，先触发后等待的一方永远等不到。
                    sig.trigger();
                }
                if restored > 0 {
                    state.run_state.status =
                        format!("aborted — {restored} queued message(s) returned to the editor");
                }
                // v0.10.1 (fix): this used to set `RunMode::Aborted`, a state
                // Pi does not have. Every input path in this file gates on
                // `mode == Editing`, and nothing set `Aborted` back, so the
                // keys typed after an interrupt were dropped until the agent
                // stream finished on its own and pushed `Done` — measured in
                // tmux at roughly four seconds against a slow provider.
                //
                // Pi's interrupt is synchronous: `onEscape` aborts and calls
                // `restoreQueuedMessagesToEditor({ abort: true })`, so the
                // editor is usable the instant you press Esc. The `aborted`
                // label stays, as `run_state.status`, so the user still sees
                // that the turn was cut short.
                state.run_state.mode = RunMode::Editing;
                state.run_state.status = "aborted".to_string();
            }
            EscapeAction::AbortCompaction => {
                // v0.11 (A2b)：**只**取消压缩。
                //
                // Pi：压缩期间 Esc → `session.abortCompaction()`；这一轮
                // **继续**（Pi 自己决定后续：压缩没成功 → 那一轮结束，
                // 队列被冲刷）。nini 此前把压缩期的 Esc 当成「中止整轮」，
                // 于是用户想取消一次压缩，丢掉的却是整轮工作。
                //
                // 这里**不动** `abort_signal`：整轮不该被中止。
                if let Some(sig) = state.run_state.abort_compaction_signal.as_ref() {
                    sig.trigger();
                }
                state.run_state.status = "compaction cancelled".to_string();
            }
            EscapeAction::AbortBash => {
                // v0.15 (B4a)：bash 作业活着 → Esc 只中止**命令**。
                //
                // `abort_bash_job` 抬的是作业自己的取消标志，读管道的
                // runner 看见它 `killpg(SIGTERM→SIGKILL)` 整棵进程树。
                // 这里**不碰** `abort_signal` / `mode` / 队列（Pi：
                // `session.abortBash()`）。
                let aborted = state.abort_bash_job();
                tracing::debug!("abort bash job: {aborted:?}");
                // 立即让循环醒一次：帧要显示 "aborting bash…"，而命令
                // 真正退出还要一个 SIGTERM 宽限期。
                let _ = event_tx.send(true);
            }
            EscapeAction::ExitBashMode => {
                // v0.11 (B4)：清空输入框 → 退出 bash mode。
                //
                // Pi: `interactive-mode.ts:2857-2861` —
                // `this.editor.setText(""); this.isBashMode = false;`
                //
                // **不中止任何东西**：不碰 `abort_signal`、不碰 `mode`、
                // 不动队列。nini 的 bash mode 是派生的
                // （`AppState::is_bash_mode`），所以清空输入框就是退出
                // bash mode，边框色下一帧自己回去。
                state.input.clear();
                state.run_state.status = "exited bash mode".to_string();
            }
            EscapeAction::ClearInput => {
                // v0.11 (B5)：编辑器**为空**时，这一次 Esc 参与 double-Escape
                // 判定（Pi 的规则）；否则就是清空输入。
                //
                // Pi: `interactive-mode.ts#setupKeyHandlers` — 空编辑器时
                // 走 double-Escape 分支，非空时走它自己的编辑逻辑。
                if state.input.text.trim().is_empty() {
                    match double_escape_action(&mut state, now_ms()) {
                        DoubleEscapeOutcome::Tree => {
                            state.push_assistant("(opening tree selector...)".to_string());
                            state.push_divider();
                        }
                        DoubleEscapeOutcome::ForkUnsupported => {
                            state.push_assistant(
                                "(nini has no message picker yet — use /fork)".to_string(),
                            );
                            state.push_divider();
                        }
                        DoubleEscapeOutcome::None => {}
                    }
                } else {
                    state.input.clear();
                }
            }
        },
        KeyAction::Quit => {
            // v0.6: Ctrl+D requires double-tap to actually quit. The
            // first press sets a pending flag + a status message; the
            // second press within `QUIT_CONFIRM_WINDOW_MS` exits. After
            // the window elapses without confirmation, the pending flag
            // clears and Ctrl+D is a no-op again. This prevents losing
            // a half-written prompt or in-flight work to a stray Ctrl+D.
            use std::time::{Duration, Instant};
            const QUIT_CONFIRM_WINDOW_MS: u64 = 3000;
            let now = Instant::now();
            if let Some(pending_at) = state.run_state.pending_quit {
                if now.duration_since(pending_at) <= Duration::from_millis(QUIT_CONFIRM_WINDOW_MS) {
                    state.run_state.pending_quit = None;
                    state.run_state.mode = RunMode::Quitting;
                } else {
                    // Window expired; treat this as the first tap again.
                    state.run_state.pending_quit = Some(now);
                    state.run_state.status =
                        "Press Ctrl+D again to quit, or Esc to cancel".to_string();
                }
            } else {
                state.run_state.pending_quit = Some(now);
                state.run_state.status = "Press Ctrl+D again to quit, or Esc to cancel".to_string();
            }
        }
        KeyAction::SwitchModel => {
            // Mirror `/model` (no args) — set the status flag so the main
            // loop's "open_selector:model" branch spins up the selector.
            // The previous implementation only set a status string, which
            // made Ctrl+L a no-op despite the CHANGELOG claiming
            // ModelSelector is wired.
            state.run_state.status = "open_selector:model".to_string();
        }
        KeyAction::OpenExternalEditor => {
            // F020: signal the run loop to suspend the TUI, spawn
            // $VISUAL/$EDITOR on the current input, then resume.
            // We just set the flag here; the loop owns the actual
            // suspend/resume dance because it has access to the
            // terminal handle. The flag is checked on the next
            // event-loop iteration.
            state.run_state.pending_external_editor = true;
            state.run_state.status = "opening editor…".to_string();
        }
        KeyAction::CycleModelNext => cycle_model(&mut state, 1),
        KeyAction::CycleModelPrev => cycle_model(&mut state, -1),
        KeyAction::CycleThinkingNext => cycle_thinking(&mut state, 1),
        KeyAction::CycleThinkingPrev => cycle_thinking(&mut state, -1),
        KeyAction::ShowHelp => {
            // v0.6: F1 toggles the help overlay + extended footer.
            // The overlay-close half is handled in the main loop via
            // `state.ui_state.close_help` (set true here; loop clears the
            // active selector and resets the flag).
            if state.ui_state.help_extended {
                state.ui_state.help_extended = false;
                state.ui_state.close_help = true;
                state.run_state.status = "ready".to_string();
            } else {
                state.ui_state.help_extended = true;
                state.run_state.status = "open_selector:help".to_string();
            }
        }
        // v0.10.2: shared with `apply_action` — see `scroll_transcript`.
        KeyAction::ScrollUp => scroll_transcript(&mut state, 1),
        KeyAction::ToggleCollapse => {
            // Toggle collapsed on the most-recent collapsible transcript
            // line.
            //
            // The comment here used to add: "The user can scroll first
            // (PageUp/PageDown) to put a specific line at the top, then
            // press Ctrl+O." That interaction does not exist — the code
            // below starts at `total - 1` and `scroll_offset` is never
            // read. It described a feature and sat next to code that did
            // the opposite, which is worse than no comment. Either the
            // scroll-aware behaviour gets written or the claim stays gone;
            // as of v0.10 it is not implemented and the test below says so.
            let total = state.transcript_len();
            if total > 0 {
                let mut idx = total - 1;
                loop {
                    if state.toggle_collapsed(idx) {
                        break;
                    }
                    if idx == 0 {
                        break;
                    }
                    idx -= 1;
                }
            }
        }
        KeyAction::ScrollDown => scroll_transcript(&mut state, -1),
        KeyAction::ScrollToBottom => scroll_to_bottom(&mut state),
        KeyAction::ScrollToTop => scroll_to_top(&mut state),
        // v0.11: fine-grained scrolling. Pi ships the same four actions
        // (`tui.altScreen.lineUp`/`lineDown`/`halfPageUp`/`halfPageDown`,
        // `references/pi-0.85.1/src/tui/keybindings.ts:168-183`) but leaves
        // them unbound by default; nini binds them on purpose — the
        // deviation is registered in `keys.rs`.
        //
        // The unit is the **rendered row**: one row is one row, a half
        // page is half of `page_rows` (Pi's `max(1, floor(h / 2))`), and a
        // page is a screen minus Pi's four-row overlap.
        KeyAction::LineUp => scroll_transcript_by_rows(&mut state, 1),
        KeyAction::LineDown => scroll_transcript_by_rows(&mut state, -1),
        KeyAction::HalfPageUp => {
            let step = half_page_rows(&state);
            scroll_transcript_by_rows(&mut state, step);
        }
        KeyAction::HalfPageDown => {
            let step = half_page_rows(&state);
            scroll_transcript_by_rows(&mut state, -step);
        }
        // 会话选择器的动作只在浮层里解析（它有自己的键位表），到这里
        // 是不可能的——写清楚，免得以后有人以为它们在全局生效。
        KeyAction::ToggleSessionScope
        | KeyAction::ToggleSessionSort
        | KeyAction::ToggleSessionNamedFilter
        | KeyAction::ToggleSessionPath
        | KeyAction::RenameSession
        | KeyAction::DeleteSession
        | KeyAction::DeleteSessionNoninvasive => {}
        KeyAction::Noop => {}
    }
}

// ---------------------------------------------------------------------------
// Mouse
// ---------------------------------------------------------------------------

/// A scrollbar drag in progress.
///
/// Pi's `ScrollbarDrag` (`tui-alt-screen.ts:114-117`) is exactly these two
/// fields: which scroll view, and how far below the thumb's top the pointer
/// grabbed it. The grab offset is what makes a drag feel attached rather than
/// teleporting - the thumb keeps the same point under the cursor.
///
/// **Item 4 (intentional deviation from Pi).** nini adds two more fields so
/// that a drag can be smoothed: `last_row` (the pointer row of the last
/// event) and `smooth_increment` (the increment the last event applied).
/// Pi maps every drag event to an absolute proportional position
/// (`scrollScrollbarToPointer`, `references/pi-0.85.1/src/tui/tui-alt-screen.ts:1056-1066`,
/// called per event from `handleScrollbarMouseEvent`, `:1079-1088`), so a
/// single event can jump many rows at once. nini keeps Pi's mapping for the
/// first event of a drag and low-pass filters the *increments* of the events
/// after it: every event applies half of its own increment plus half of the
/// previous event's increment, so a jump that is much larger than the one
/// before it is damped to about half of it instead of being applied in full.
/// This is a deliberate difference from Pi, registered here and pinned by
/// `mouse_e2e.rs::a_drag_smooths_incremental_steps`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollbarDrag {
    /// `event.y - geometry.thumbTop` at the moment of the press.
    /// Signed, because Pi's is (`event.y - geometry.thumbTop`,
    /// `tui-alt-screen.ts:777`) and a press *above* the thumb gives a
    /// negative offset. The first version used `u16` with a saturating
    /// subtraction, which silently turned "grabbed two rows above the thumb"
    /// into "grabbed the thumb's top" — the pointer then jumps the thumb up
    /// by two rows the instant the drag starts. Found by a test that was
    /// itself wrong for an unrelated reason and had to be fixed first.
    pub grab_offset: i32,
    /// The pointer's row at the last event of this drag: the press row until
    /// the first drag event, then the row of every drag event. The drag
    /// branch maps this row to a target offset so it can tell how far the
    /// pointer moved since the previous event.
    pub last_row: u16,
    /// The increment the last drag event applied, after smoothing. Zero
    /// means no drag event has applied anything yet, which is how the first
    /// event of a drag is recognised.
    pub smooth_increment: i64,
}

/// Handle one mouse event.
///
/// Returns whether it was consumed. Everything here is deliberately
/// narrow: wheel, scrollbar drag, and hover. Pi also does text selection
/// and right-click paste, and nini does not yet - see the plan.
pub fn handle_mouse(m: crossterm::event::MouseEvent, shared: &SharedState) -> bool {
    use crossterm::event::{MouseButton, MouseEventKind};

    let mut state = lock_state(shared);

    // `Moved` arrives for every pointer motion because crossterm enables
    // 1003. Pi leaves that mode off. Nothing here acts on motion alone, so
    // it is dropped rather than forcing a redraw.
    if matches!(m.kind, MouseEventKind::Moved) {
        return false;
    }

    // v0.16 fix: completion popup owns the wheel while it is up.
    // The old code dropped every mouse event when an overlay was active,
    // but the completion popup is keyboard-driven (Up/Down) with no
    // mouse input path at all — so a wheel scroll inside the popup
    // was a dead no-op. Route the wheel to the popup's select_up/down
    // so the user can scroll it with the pointer.
    if matches!(
        m.kind,
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
    ) {
        if let Some(popup) = state.ui_state.completion.as_mut() {
            if matches!(m.kind, MouseEventKind::ScrollDown) {
                popup.select_down();
            } else {
                popup.select_up();
            }
            return true;
        }
    }

    // Overlays own the pointer while they are up: a wheel event inside a
    // selector scrolls the list, not the transcript behind it.
    //
    // `ui_state.selector` is never written (the live selector lives in
    // `run_loop`'s `active_selector`), so this branch only fires for
    // completion popups — which are handled above. Selectors are
    // routed via `handle_selector_key` in the run_loop event loop.
    if state.ui_state.selector.is_some() || state.ui_state.completion.is_some() {
        return false;
    }

    let current_offset = state.transcript_state.scroll_offset;

    // v0.10.x: the scrollbar's unit is **rendered rows**, and so is the
    // scroll offset now.
    //
    // `current_offset` counts rendered rows skipped from the bottom, and
    // the scrollbar's geometry is expressed in the same rows. The render
    // path publishes the number it used.
    let skipped_items = state.items_skipped_from_bottom();

    match m.kind {
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            let up = matches!(m.kind, MouseEventKind::ScrollUp);
            // Pi multiplies the wheel step by 5 when Alt is held:
            // `ALT_WHEEL_SCROLL_MULTIPLIER` (`tui-alt-screen.ts:75`) applied
            // in `getWheelScrollLines` (`tui-alt-screen.ts:968-971`), which
            // reads the Alt bit of the SGR mouse button code. crossterm
            // reports the same modifier as `KeyModifiers::ALT`.
            let alt = m.modifiers.contains(KeyModifiers::ALT);
            // The step is in **rendered rows**: one wheel event moves one
            // row (Pi's `wheelScrollLines` default of 1,
            // `references/pi-0.85.1/src/tui/tui-alt-screen.ts:264`), and Pi
            // multiplies it by 5 while Alt is held
            // (`ALT_WHEEL_SCROLL_MULTIPLIER`, `tui-alt-screen.ts:75`).
            let step = crate::scrollbar::wheel_lines() * if alt { 5 } else { 1 };
            let max_offset = total_rendered_rows(&state).saturating_sub(1);
            let next = if up {
                current_offset.saturating_add(step).min(max_offset)
            } else {
                current_offset.saturating_sub(step)
            };
            if next != current_offset {
                Arc::make_mut(&mut state.transcript_state).scroll_offset = next;
                Arc::make_mut(&mut state.transcript_state).autoscroll = next == 0;
                state.mark_scroll_activity();
                // R3: the selection lives in screen-row space, so a
                // user-initiated scroll invalidates it.
                clear_selection(&mut state);
                return true;
            }
            false
        }
        MouseEventKind::Down(MouseButton::Left) => {
            let vp = match transcript_viewport(&state) {
                Some(v) => v,
                None => return false,
            };
            if !vp.hits_column(m.column, m.row) {
                // Not the scrollbar: this is a text selection (R3).
                //
                // This check comes **before** the scrollbar's geometry:
                // `geometry()` is `None` when the content fits on screen
                // (no scrollbar to draw), and asking for it first made
                // every click in a short transcript return early — no
                // selection, no copy, nothing.
                return begin_selection(&mut state, &m);
            }
            let Some(g) = vp.geometry(skipped_items) else {
                return false;
            };
            // Grabbing the rail above or below the thumb starts a drag too,
            // which is how a single press jumps. The thumb then snaps to the
            // pointer minus this offset.
            let grab_offset = m.row as i32 - g.thumb_top as i32;
            state.ui_state.scrollbar_drag = Some(ScrollbarDrag {
                grab_offset,
                last_row: m.row as u16,
                smooth_increment: 0,
            });
            state.mark_scroll_activity();
            true
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            // Item 4: incremental smoothing, an **intentional deviation from
            // Pi**. Pi maps every drag event to an absolute proportional
            // position - `scrollScrollbarToPointer`
            // (`references/pi-0.85.1/src/tui/tui-alt-screen.ts:1056-1066`),
            // called per event from `handleScrollbarMouseEvent`
            // (`:1079-1088`) - so one event can span many rows at once.
            //
            // nini keeps Pi's complete proportional mapping for the *first*
            // event of a drag (so the thumb still lands exactly where the
            // row geometry says it should) and low-pass filters the
            // *increments* of the events after it: every event applies half
            // of its own increment plus half of the previous event's
            // increment, so an increment much larger than the one before it
            // is damped to about half of it instead of being applied in full.
            //
            // The increments are counted in **rendered rows**, the unit the
            // mapping produces.
            //
            // A turn-around drops the filter state: the low-pass describes
            // the other direction, and keeping it would make the pointer
            // refuse to go back.
            let Some(drag) = state.ui_state.scrollbar_drag else {
                // No scrollbar drag: this is a selection drag (R3).
                return extend_selection(&mut state, &m, true);
            };
            let vp = match transcript_viewport(&state) {
                Some(v) => v,
                None => return false,
            };
            let Some(g) = vp.geometry(skipped_items) else {
                return false;
            };
            let thumb_offset = (m.row as i64 - vp.y as i64 - drag.grab_offset as i64)
                .clamp(0, i64::from(u16::MAX)) as usize;
            // Where the pointer was at the previous event: its target offset.
            let prev_thumb_offset = (drag.last_row as i64 - vp.y as i64 - drag.grab_offset as i64)
                .clamp(0, i64::from(u16::MAX)) as usize;
            // The mapping is in **rendered rows**: the thumb's proportional
            // position becomes a row offset directly (Pi's
            // `scrollScrollbarToPointer`, `tui-alt-screen.ts:1056-1066`),
            // with no row-height conversion in between.
            let cur = crate::scrollbar::scroll_rows_for_thumb_offset(thumb_offset, &g);
            let prev = crate::scrollbar::scroll_rows_for_thumb_offset(prev_thumb_offset, &g);
            let delta = match (cur, prev) {
                (Some(c), Some(p)) => c as i64 - p as i64,
                _ => 0,
            };
            let step = if drag.smooth_increment == 0 {
                // The first event of this drag: the complete proportional
                // mapping, exactly as Pi does it.
                cur.map(|c| c as i64 - current_offset as i64).unwrap_or(0)
            } else {
                let mut smooth = drag.smooth_increment;
                if (delta > 0) != (smooth > 0) {
                    // The pointer turned around: the filter state belongs to
                    // the other direction and is dropped.
                    smooth = 0;
                }
                if smooth == 0 {
                    delta
                } else {
                    // 50% low pass on the increment, integer division
                    // truncating towards zero.
                    (delta + smooth) / 2
                }
            };
            let max_offset = total_rendered_rows(&state).saturating_sub(1);
            let next = (current_offset as i64 + step).clamp(0, max_offset as i64) as usize;
            if next != current_offset {
                Arc::make_mut(&mut state.transcript_state).scroll_offset = next;
                Arc::make_mut(&mut state.transcript_state).autoscroll = next == 0;
                state.mark_scroll_activity();
                // R3: the selection lives in screen-row space, so a
                // scrollbar drag invalidates it — the visible rows moved,
                // and the highlight would point at different text.
                clear_selection(&mut state);
            }
            state.ui_state.scrollbar_drag = Some(ScrollbarDrag {
                last_row: m.row as u16,
                smooth_increment: step,
                ..drag
            });
            true
        }
        MouseEventKind::Up(MouseButton::Left) => {
            if state.ui_state.scrollbar_drag.take().is_some() {
                state.mark_scroll_activity();
                true
            } else {
                // R3/R6: finish the selection, then copy it if the user
                // asked for copy-on-select.
                finish_selection(&mut state, &m)
            }
        }
        MouseEventKind::Down(MouseButton::Right) => {
            // R8: right-click pastes into the prompt.
            //
            // nini has **no input-box focus model** (the prompt is always
            // editable), so a right-click in the transcript pastes into the
            // prompt — the same target Pi uses. The transcript's own
            // selection is untouched by this.
            //
            // Pi only does this on Windows; nini does it everywhere, which
            // is a deliberate extension (the plan's stage 3).
            if selection_row_at(&state, &m).is_none() {
                return false;
            }
            paste_into_prompt(&mut state)
        }
        _ => false,
    }
}

// ── R3: mouse text selection ────────────────────────────────────────────
//
// The coordinate space (plan.md §2):
//
// * `state.screen_text_rows` holds the **visible** screen rows, top to
//   bottom; a row's index is `mouse.y - content_area.y`.
// * `SelectionPoint.col` is a **character index** into that row's text
//   (`selection::col_to_char_offset` maps a terminal column onto it).

/// The row a mouse event landed on, and that row's text.
///
/// `None` when the event is outside the transcript content area, or on the
/// scrollbar column — the scrollbar owns those clicks.
fn selection_row_at(state: &AppState, m: &crossterm::event::MouseEvent) -> Option<(usize, String)> {
    selection_row_at_inner(state, m, false)
}

/// The row a **drag** landed on, clamped to the last published row.
///
/// Dragging past the last text row is the normal way to reach the edge
/// (and to start the auto-scroll), so the drag must not give up there:
/// the row is clamped to the last one, the way Pi clamps the point to the
/// scroll view.
fn selection_row_at_drag(
    state: &AppState,
    m: &crossterm::event::MouseEvent,
) -> Option<(usize, String)> {
    selection_row_at_inner(state, m, true)
}

fn selection_row_at_inner(
    state: &AppState,
    m: &crossterm::event::MouseEvent,
    clamp_to_last_row: bool,
) -> Option<(usize, String)> {
    let vp = transcript_viewport(state)?;
    if m.column < vp.x || m.row < vp.y {
        return None;
    }
    if m.row >= vp.y.saturating_add(vp.height) {
        return None;
    }
    if vp.hits_column(m.column, m.row) {
        return None;
    }
    let idx = (m.row - vp.y) as usize;
    let rows = state.screen_text_rows.lock().ok()?;
    if rows.is_empty() {
        return None;
    }
    let idx = if clamp_to_last_row {
        idx.min(rows.len() - 1)
    } else {
        idx
    };
    let text = rows.get(idx)?.clone();
    Some((idx, text))
}

/// The selection point (row + character index) for a mouse position.
fn selection_point_at(
    state: &AppState,
    row: usize,
    text: &str,
    column: u16,
) -> crate::selection::SelectionPoint {
    let screen_col = match transcript_viewport(state) {
        Some(vp) => column.saturating_sub(vp.x) as usize,
        None => column as usize,
    };
    crate::selection::SelectionPoint {
        row,
        col: crate::selection::col_to_char_offset(text, screen_col),
    }
}

/// How many clicks in a row: 1 = character, 2 = word, 3 = line.
///
/// Pi's `getClickCount` (`references/pi-0.85.1/src/tui/tui-alt-screen.ts:1220`):
/// the count only grows when the next press is within 500 ms, on the same
/// row, and on the same word; otherwise it restarts at 1. A press that is
/// not on a word character never counts as a double-click (Pi drops
/// `lastClick` in that case).
fn click_count_for(
    state: &mut AppState,
    row: usize,
    col: usize,
    word: Option<(usize, usize)>,
) -> u32 {
    const DOUBLE_CLICK_INTERVAL_MS: u128 = 500;
    let now = std::time::Instant::now();
    let count = match (state.ui_state.last_click.as_ref(), word) {
        (Some(prev), Some(w))
            if now.duration_since(prev.clicked_at).as_millis() <= DOUBLE_CLICK_INTERVAL_MS
                && prev.row == Some(row)
                && prev.word == Some(w) =>
        {
            (prev.count % 3) + 1
        }
        _ => 1,
    };
    state.ui_state.last_click = word.map(|w| crate::state::MouseClickRecord {
        clicked_at: now,
        row: Some(row),
        col: Some(col),
        word: Some(w),
        count,
    });
    count
}

/// The granularity a click count means (Pi: `selectionGranularity`).
fn granularity_for(count: u32) -> crate::selection::SelectionGranularity {
    use crate::selection::SelectionGranularity;
    match count {
        2 => SelectionGranularity::Word,
        3 => SelectionGranularity::Line,
        _ => SelectionGranularity::Character,
    }
}

/// R3: a left press in the transcript starts a selection.
fn begin_selection(state: &mut AppState, m: &crossterm::event::MouseEvent) -> bool {
    use crate::selection::Selection;
    let Some((row, text)) = selection_row_at(state, m) else {
        return false;
    };
    let point = selection_point_at(state, row, &text, m.column);
    // The word under the pointer decides the click count (Pi's rule): a
    // press on whitespace is never a double-click.
    let bounds = crate::selection::word_bounds(&text, point.col);
    let word = if bounds.0 < bounds.1 {
        Some(bounds)
    } else {
        None
    };
    let count = click_count_for(state, row, point.col, word);
    let granularity = granularity_for(count);
    state.ui_state.selection_granularity = granularity;
    // The initial range for the granularity (Pi: `selectionInitialRange`).
    let range = crate::selection::range_for_point(&text, point, granularity)
        .unwrap_or((point.col, point.col));
    let anchor = crate::selection::SelectionPoint { row, col: range.0 };
    let focus = crate::selection::SelectionPoint { row, col: range.1 };
    state.ui_state.selection = Some(Selection { anchor, focus });
    // The range the drag is measured against (Pi: `selectionInitialRange`).
    state.ui_state.selection_initial = Some((anchor, focus));
    state.ui_state.selection_dragged = false;
    true
}

/// R3: a drag extends the selection to the pointer.
///
/// `mark_dragged` distinguishes a real drag from the release event, which
/// only refreshes the focus.
fn extend_selection(
    state: &mut AppState,
    m: &crossterm::event::MouseEvent,
    mark_dragged: bool,
) -> bool {
    use crate::selection::Selection;
    use crate::selection::SelectionGranularity;
    let Some((row, text)) = selection_row_at_drag(state, m) else {
        return false;
    };
    let Some(sel) = state.ui_state.selection.clone() else {
        return false;
    };
    // The drag is measured against the range the press started with
    // (Pi: `selectionInitialRange`); without it a drag that crosses the
    // start flips the anchor and the next mouse move flips it back.
    let (initial_anchor, initial_focus) = state
        .ui_state
        .selection_initial
        .unwrap_or((sel.anchor, sel.focus));
    let point = selection_point_at(state, row, &text, m.column);
    let granularity = state.ui_state.selection_granularity;
    // The range under the pointer. For the character granularity it is the
    // character itself; for word/line it is the word/row (`range_for_point`
    // returns `None` when the pointer is not on a word character).
    let range = match granularity {
        SelectionGranularity::Character => Some((point.col, point.col + 1)),
        _ => crate::selection::range_for_point(&text, point, granularity),
    };
    let next = match range {
        Some((s, e)) => {
            // Pi's `updateSelectionFocus` (`tui-alt-screen.ts:1199`): the
            // range at the new point replaces the focus end, and the anchor
            // stays on the initial range's opposite end — so dragging back
            // past the start flips the selection instead of collapsing it.
            let range_start = crate::selection::SelectionPoint { row, col: s };
            let range_end = crate::selection::SelectionPoint { row, col: e };
            let before_initial =
                (range_start.row, range_start.col) < (initial_anchor.row, initial_anchor.col);
            if before_initial {
                Selection {
                    anchor: initial_focus,
                    focus: range_start,
                }
            } else {
                Selection {
                    anchor: initial_anchor,
                    focus: range_end,
                }
            }
        }
        None => Selection {
            anchor: sel.anchor,
            focus: point,
        },
    };
    state.ui_state.selection = Some(next);
    if mark_dragged {
        state.ui_state.selection_dragged = true;
    }
    // Edge auto-scroll direction (Pi: `updateSelectionAutoScroll`,
    // `tui-alt-screen.ts:1249`): the pointer on the top/bottom edge of
    // the content area scrolls the transcript while the drag continues.
    state.ui_state.selection_auto_scroll_dir = auto_scroll_direction(state, m);
    true
}

/// R3: drop the selection (and anything that would keep it alive).
///
/// The selection's coordinates are **screen rows**, so any scroll invalidates
/// it: the text the highlight covers would silently change.
fn clear_selection(state: &mut AppState) {
    state.ui_state.selection = None;
    state.ui_state.selection_dragged = false;
    state.ui_state.selection_initial = None;
    state.ui_state.selection_auto_scroll_dir = 0;
}

/// Which edge the pointer is on: -1 = top (older), 1 = bottom (newer), 0 = none.
fn auto_scroll_direction(state: &AppState, m: &crossterm::event::MouseEvent) -> i8 {
    let Some(vp) = transcript_viewport(state) else {
        return 0;
    };
    if m.row <= vp.y {
        -1
    } else if m.row >= vp.y.saturating_add(vp.height).saturating_sub(1) {
        1
    } else {
        0
    }
}

/// R3: the release ends the selection; R6: then copy it if enabled.
fn finish_selection(state: &mut AppState, m: &crossterm::event::MouseEvent) -> bool {
    // The release position is the final focus.
    let _ = extend_selection(state, m, false);
    state.ui_state.selection_dragged = false;
    state.ui_state.selection_auto_scroll_dir = 0;
    state.ui_state.selection_initial = None;
    copy_selection(state);
    true
}

/// R3: one tick of edge auto-scroll (Pi: `autoScrollSelection`, 50 ms).
///
/// The window moved, so the selection's screen rows move with it — the
/// selection stays anchored to the same text.
fn auto_scroll_step(state: &mut AppState) -> bool {
    let dir = state.ui_state.selection_auto_scroll_dir;
    if dir == 0 {
        return false;
    }
    // One tick moves one **rendered row**.
    let max_offset = total_rendered_rows(&state).saturating_sub(1);
    let current = state.transcript_state.scroll_offset;
    let next = if dir < 0 {
        current.saturating_add(1).min(max_offset)
    } else {
        current.saturating_sub(1)
    };
    if next == current {
        state.ui_state.selection_auto_scroll_dir = 0;
        return false;
    }
    {
        let ts = Arc::make_mut(&mut state.transcript_state);
        ts.scroll_offset = next;
        ts.autoscroll = next == 0;
    }
    // Scrolling toward older content moves every visible row one row
    // down, so the selection's rows move with it (-dir). The unit is one
    // **rendered row**, the same unit the tick scrolls.
    let shift = (-dir) as i64;
    if let Some(sel) = state.ui_state.selection.as_mut() {
        sel.anchor.row = (sel.anchor.row as i64 + shift).max(0) as usize;
        sel.focus.row = (sel.focus.row as i64 + shift).max(0) as usize;
    }
    state.mark_scroll_activity();
    true
}

/// R6: copy the selection to the clipboard (copy-on-select).
///
/// The native clipboard is tried first — it is the only channel nini can
/// *verify*. When it is unreachable (headless, tmux without a bridge), the
/// OSC 52 fallback asks the **terminal** to do it; that cannot be
/// verified, so the feedback says so instead of claiming a copy.
fn copy_selection(state: &mut AppState) {
    let Some(sel) = state.ui_state.selection.clone() else {
        return;
    };
    if !crate::settings::copy_on_select_from_settings(state.model_state.settings_path.as_deref()) {
        return;
    }
    let rows = state
        .screen_text_rows
        .lock()
        .map(|r| r.clone())
        .unwrap_or_default();
    let text = crate::selection::selection_text(&rows, &sel);
    if text.is_empty() {
        return;
    }
    let bytes = text.len();
    // The feedback goes to the **status bar only**: a copy happens on every
    // click, and a transcript line per click buried the conversation in
    // "Copied N bytes" noise (the reader's own words were pushed off the
    // screen). The status bar is transient — it holds one line and the next
    // status replaces it.
    //
    // The one exception is the failure: it is rare, and a failure nobody
    // sees is a failure nobody acts on — so it also gets a transcript line.
    match write_clipboard_text(&text) {
        Ok(()) => {
            state.run_state.status = format!("copied {bytes} bytes");
        }
        Err(reason) => match crate::osc52::write_clipboard(&text) {
            Ok(()) => {
                state.run_state.status = format!("copied {bytes} bytes (OSC 52)");
            }
            Err(osc_reason) => {
                state.push_notice(format!("Copy failed: {reason} ({osc_reason})"));
                state.run_state.status = "copy failed".to_string();
            }
        },
    }
}

/// R8: paste the clipboard's text into the prompt.
///
/// `Ok(None)` (the clipboard holds no text) is a normal state, not an
/// error: nothing happens and nothing is claimed.
fn paste_into_prompt(state: &mut AppState) -> bool {
    match read_clipboard_text() {
        Ok(Some(text)) => {
            state.input.insert_str(&text);
            state.refresh_completion();
            state.run_state.status = format!("pasted {} chars", text.chars().count());
            true
        }
        Ok(None) => false,
        Err(reason) => {
            state.run_state.status = format!("paste failed: {reason}");
            true
        }
    }
}

// R3–R7 (mouse selection and the testable clipboard seam).
//
// R7: headless CI has no system clipboard, so the copy/paste paths go
// through these wrappers. The override lets stage-2/3 tests inject
// clipboard content; with no override the real clipboard is used.
thread_local! {
    static CLIPBOARD_OVERRIDE: std::cell::RefCell<Option<String>> = const {
        std::cell::RefCell::new(None)
    };
}

/// R7: read the clipboard text, using the override when one is set and the
/// real clipboard otherwise.
pub(crate) fn read_clipboard_text() -> Result<Option<String>, String> {
    CLIPBOARD_OVERRIDE.with(|c| {
        let value = c.borrow().clone();
        if value.is_some() {
            Ok(value)
        } else {
            crate::clipboard::read()
        }
    })
}

/// R7: write the clipboard text, using the override when one is set and the
/// real clipboard otherwise.
pub(crate) fn write_clipboard_text(text: &str) -> Result<(), String> {
    CLIPBOARD_OVERRIDE.with(|c| {
        let mut slot = c.borrow_mut();
        if slot.is_some() {
            *slot = Some(text.to_string());
            Ok(())
        } else {
            // Native-clipboard failure seam: the copy feedback paths
            // must not depend on a real clipboard being reachable.
            #[cfg(test)]
            if NATIVE_CLIPBOARD_FAILS.with(|f| f.get()) {
                return Err("native clipboard disabled by the test seam".to_string());
            }
            crate::clipboard::copy(text)
        }
    })
}

/// R7: inject clipboard content for tests (headless CI has no clipboard).
#[cfg(test)]
pub(crate) fn set_clipboard_override(value: Option<String>) {
    CLIPBOARD_OVERRIDE.with(|c| {
        *c.borrow_mut() = value;
    });
}

// Native-clipboard failure seam, mirroring osc52's: with the override
// unset it forces the native write to fail on any host.
#[cfg(test)]
thread_local! {
    static NATIVE_CLIPBOARD_FAILS: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

#[cfg(test)]
pub(crate) fn set_native_clipboard_fail_for_tests(value: bool) {
    NATIVE_CLIPBOARD_FAILS.with(|f| f.set(value));
}

/// The transcript's on-screen rectangle, as last drawn.
///
/// The render pass is the only place that knows it, so it is published
/// alongside `line_heights`. Without a prior frame there is nothing to hit
/// and every mouse event is a no-op, which is the correct answer for the
/// first few milliseconds of startup.
pub fn transcript_viewport(state: &AppState) -> Option<crate::scrollbar::Viewport> {
    state.transcript_viewport.lock().ok().map(|v| *v)
}

/// Submit handler: extract text, intercept slash commands, otherwise spawn agent.
///
/// Slash commands are dispatched locally — they run synchronously and do NOT
/// transition the TUI to Running mode. Non-slash input goes to the agent
/// driver as before.
pub fn submit_user_input(
    shared: &SharedState,
    agent_driver: &AgentDriver,
    done: Arc<Notify>,
    event_tx: tokio::sync::watch::Sender<bool>,
) {
    // v0.8.5: caller (the runtime loop) passes the SHARED watch sender
    // so all agent tasks created during this runtime lifetime wake
    // the same loop subscription. Replaces v0.7.4's per-call fresh
    // `Arc::new(Notify::new())` that was never connected to the
    // runtime's select!.
    //
    // v0.11 (A4)：Enter 的默认队列是 **steer**
    // （`interactive-mode.ts#setupEditorSubmitHandler` → `prompt(text,
    // {streamingBehavior:"steer"})`）。Alt+Enter 走
    // `submit_user_input_with_kind(..., QueueKind::FollowUp)`。
    submit_user_input_inner(shared, agent_driver, done, event_tx, None, QueueKind::Steer)
}

/// The same submit path, but with an explicit queue kind.
///
/// v0.11 (A4)：Pi 的两个队列（`agent-session.ts#_steeringMessages` /
/// `#_followUpMessages`）的区别只在**消息落在哪儿**：
///
/// * `QueueKind::Steer` —— Enter 提交（流式中也一样）
///   （`interactive-mode.ts#setupEditorSubmitHandler`）。
/// * `QueueKind::FollowUp` —— Alt+Enter 提交
///   （`interactive-mode.ts#handleFollowUp`）。
///
/// 消息若当场能开始一轮，两条路都一样；只有当它**不能**开始一轮时
/// （回合在跑、压缩在跑），队列才显出区别。
pub fn submit_user_input_with_kind(
    shared: &SharedState,
    agent_driver: &AgentDriver,
    done: Arc<Notify>,
    event_tx: tokio::sync::watch::Sender<bool>,
    kind: QueueKind,
) {
    submit_user_input_inner(shared, agent_driver, done, event_tx, None, kind)
}

/// v0.10.8 (A6)：把**排队中的**消息作为新的一轮送出去。
///
/// 排队消息的正常归宿：回合还活着时，agent 循环每轮 `get_steering_messages`
/// 会把它捞进当前 turn（Pi 的 steer）。可如果它是在**回合收尾之后**排进来的
/// （典型：用户按了 Esc，又在 agent 还在收尾时提交了一条），就没有人再捞它了——
/// 消息永远躺在队列里，**用户说的那句话凭空消失**。
///
/// Pi 在 session 层解决这件事：run 结算之后，session 会把 pending 的消息作为
/// follow-up 送出去。nini 的等价物是这个运行循环。
///
/// 一次只送**一条**：其余的留在队列里，等这一轮结束后再送——于是顺序不乱，
/// 每条消息也各自成为一轮（与 Pi 的 follow-up 形状一致）。
///
/// 已经在 transcript 里显示过的消息（排队时就显示了）这一轮**不再显示一遍**，
/// 只写 session。
///
/// ── 它与 Pi 的 followUp **不是同一件事** ──────────────────────────
///
/// Pi 的 followUp 在**同一个 run 内**续跑：`agent-loop.ts#runAgentLoop` 在
/// 外层循环里取它，agent「本该停下时」又跑一轮，整个 run 并没有结束
/// （Pi 的 `agent-session.ts#followUp` 只是入队）。
///
/// nini 的这个函数是**另起一轮**：它提交一条消息、生成一个新 run。
/// 所以它是**竞态兜底**，不是 followUp 的实现——正常情况下 steer 会被
/// steering 钩子在当前这一轮里捞走（Pi 的 `agent-session.ts#steer`），
/// followUp 会被 agent 循环在自己的 run 里续跑；只有当这两条路都错过
/// 了（消息是在回合**收尾之后**排进来的），才轮到这里把它作为新一轮发出去。
pub fn submit_queued_turn(
    shared: &SharedState,
    agent_driver: &AgentDriver,
    done: Arc<Notify>,
    event_tx: tokio::sync::watch::Sender<bool>,
) -> bool {
    /// 自动投递的轮数上限：防止「投递 → 用户又排队 → 再投递」无限循环。
    const MAX_AUTO_TURNS: usize = 8;

    let text = {
        let mut g = lock_state(shared);
        if !g.run_state.auto_turn_pending {
            return false;
        }
        g.run_state.auto_turn_pending = false;
        if g.run_state.auto_turn_count >= MAX_AUTO_TURNS {
            tracing::warn!("auto-delivery stopped after {MAX_AUTO_TURNS} turns");
            return false;
        }
        // v0.11 (A4)：**先**取 steer 的第一条；steer 空则取 followUp 的第一条。
        // 其余的放回**原**队列（不换队列）——顺序不乱。
        //
        // 取的是**一条**，不是整个队列：一次一轮，其余的等这一轮结束后再送。
        let mut steer = std::mem::take(&mut g.run_state.pending_steer_messages);
        let mut followup = std::mem::take(&mut g.run_state.pending_followup_messages);
        let first = if !steer.is_empty() {
            steer.remove(0)
        } else if !followup.is_empty() {
            followup.remove(0)
        } else {
            g.run_state.pending_steer_messages = steer;
            g.run_state.pending_followup_messages = followup;
            return false;
        };
        g.run_state.auto_turn_count += 1;
        // 其余的留在队列里：这一轮结束后会再投递（顺序不乱）
        g.run_state.pending_steer_messages = steer;
        g.run_state.pending_followup_messages = followup;
        // v0.11 (A4 审查发现)：**不要**在这里写 `mode = Editing`。
        //
        // 此前写在这里，是因为 `submit_user_input_inner` 会用
        // `mode != Editing` 拒绝提交；而如果提交随后被拒（agent 还活着），
        // `mode` 就停在 `Editing`——状态栏显示空闲，而 agent 还在跑。
        // 现在那条检查只管**用户发起的**提交（见 `submit_user_input_inner`），
        // 自动投递不受它约束，所以这里不需要（也不该）改运行态。
        first
    };

    if text.trim().is_empty() {
        return false;
    }
    submit_user_input_inner(
        shared,
        agent_driver,
        done,
        event_tx,
        Some(text),
        QueueKind::Steer,
    );
    true
}

// ── v0.15 (B4a)：`!cmd` 的后台作业 ──────────────────────────────────────
//
// 设计（为何是这个形状）：
//
// * **不阻塞 UI**：命令跑在一个 `std::thread` 里（runner 是同步模块，不为
//   它拉一个 tokio 运行时），拼块（collector）跑在**第二个** `std::thread`
//   上；两个线程都不碰 UI。UI 线程只在 `start_bash_job_from_input` 里起作业
//   并立刻返回；
// * **不轮询**：每块输出由 collector 通过既有的 `event_tx`（watch 重绘通道）
//   叫醒事件循环，不新增 timer、不睡 UI；
// * **可中止**：Esc → `AbortBash` → `BashJob::request_abort()` 抬取消标志；
//   runner 的 20 ms 等待循环看见它就 `killpg(SIGTERM→SIGKILL)` 整棵进程树；
// * **不串台**：每个回调都带作业 `id`，`append_bash_chunk` /
//   `finish_bash_job` 在**持锁读 `bash_job.id` 的同一临界区**里比较它，
//   对不上就丢弃——迟到的完成回调不可能清掉新作业的守卫（v0.15 A1）。

/// What a spawned bash job's collector sends back.
enum BashFeed {
    /// One block of output, tagged with the job it belongs to.
    Chunk {
        id: String,
        is_stderr: bool,
        text: String,
    },
    /// The runner returned.
    Done {
        id: String,
        ok: bool,
        exit_code: Option<i32>,
        duration_ms: u64,
        timed_out: bool,
        /// The runner killed the command because the cancel flag was
        /// raised (Esc). This — not the mere fact that Esc was pressed —
        /// decides the `…(aborted)` marker.
        aborted: bool,
    },
}

/// What one feed item did to the state.
enum BashFeedOutcome {
    /// A chunk landed on the job's transcript line.
    Chunk,
    /// The item named a job that is no longer running; it must be dropped.
    Stale,
    /// The job finished. The payload is what the caller needs to close the
    /// turn: the full output, its stderr, and the `!!` privacy flag.
    Finished {
        output: String,
        stderr: String,
        private: bool,
    },
}

/// Apply one [`BashFeed`] item to the state.
///
/// **The single place both entry points share** — the event loop's
/// collector and the blocking `submit_user_input` path both call it, so
/// chunk appending, the id check, and the finish bookkeeping cannot drift
/// apart.
///
/// The id comparison and the mutation happen under the caller's state
/// guard, so "is this still the running job?" and "write to it" are one
/// critical section (v0.15 A1).
fn apply_bash_feed(g: &mut AppState, feed: BashFeed) -> BashFeedOutcome {
    match feed {
        BashFeed::Chunk {
            id,
            is_stderr,
            text,
        } => {
            if g.append_bash_chunk(&id, is_stderr, &text) {
                BashFeedOutcome::Chunk
            } else {
                BashFeedOutcome::Stale
            }
        }
        BashFeed::Done {
            id,
            ok,
            exit_code,
            duration_ms,
            timed_out,
            aborted,
        } => match g.finish_bash_job(&id, ok, exit_code, duration_ms, timed_out, aborted) {
            Some((output, stderr, private)) => BashFeedOutcome::Finished {
                output,
                stderr,
                private,
            },
            None => BashFeedOutcome::Stale,
        },
    }
}

/// Start the `!cmd` / `!!cmd` in `state.input`, if it is one.
///
/// Returns `true` when the input was a command — a job was started, or the
/// input was refused because another command is running. The caller then
/// does **not** fall through to `submit_user_input_inner` (a local escape
/// is not a turn). Returns `false` for everything else, leaving the editor
/// untouched.
pub fn start_bash_job_from_input(
    shared: &SharedState,
    event_tx: tokio::sync::watch::Sender<bool>,
) -> bool {
    let (id, cmd, cancel) = {
        let mut g = lock_state(shared);
        // 原始前缀判定（不是 `trim_start`）——与 `submit_user_input_inner`
        // 里那条分支的 `strip_prefix('!')` 同一规则。
        let text = g.input.text.clone();
        let Some(rest) = text.strip_prefix('!') else {
            return false;
        };
        let (private, cmd) = match rest.strip_prefix('!') {
            Some(c) => (true, c.trim()),
            None => (false, rest.trim()),
        };
        if cmd.is_empty() {
            // 只有一个 `!`：不是命令。**不动输入框**——让它照旧走普通提交
            // （旧行为：空命令会作为一条普通消息送出去）。
            return false;
        }
        if g.run_state.bash_job.is_some() {
            // One command at a time: Pi's bash mode is a single editor row,
            // and a second job would have no line to append to.
            //
            // 输入框**不动**：用户可以在第一条命令结束后直接重按 Enter。
            g.run_state.status = "a command is already running".to_string();
            return true;
        }
        // 命令被认领了：输入框清空、进历史。
        g.input.submit();
        // `private` lives on the job: `finish_bash_job` reports it back and
        // is the only place that decides whether the output reaches the
        // model.
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let id = g.begin_bash_job(cmd, private, Arc::clone(&cancel));
        (id, cmd.to_string(), cancel)
    };
    spawn_bash_job(shared, event_tx, id, cmd, cancel);
    true
}

/// Run `cmd` off the event loop and feed its output back into `shared`.
///
/// Two threads: the runner (owns the child and the cancel flag) and the
/// collector (drains the feed, patches the transcript, wakes the loop).
/// Neither touches the terminal or the UI thread.
pub fn spawn_bash_job(
    shared: &SharedState,
    watch: tokio::sync::watch::Sender<bool>,
    id: String,
    cmd: String,
    cancel: Arc<std::sync::atomic::AtomicBool>,
) {
    let cwd = std::env::current_dir().unwrap_or_default();
    let (tx, rx) = std::sync::mpsc::channel::<BashFeed>();
    let shared = Arc::clone(shared);

    {
        let tx = tx.clone();
        let chunk_id = id.clone();
        let done_id = id.clone();
        let run_cmd = cmd.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("nini-bash-{id}"))
            .spawn(move || {
                let mut runner = nini_tools::bash_runner::BashRunner::new();
                let chunk_tx = tx.clone();
                let result = runner.run_streaming(
                    &run_cmd,
                    &cwd,
                    nini_tools::bash_runner::DEFAULT_TIMEOUT_MS,
                    move |chunk| {
                        use nini_tools::bash_runner::BashChunk;
                        let (is_stderr, text) = match chunk {
                            BashChunk::Stdout(t) => (false, t),
                            BashChunk::Stderr(t) => (true, t),
                        };
                        let _ = chunk_tx.send(BashFeed::Chunk {
                            id: chunk_id.clone(),
                            is_stderr,
                            text,
                        });
                    },
                    cancel,
                );
                let _ = tx.send(BashFeed::Done {
                    id: done_id,
                    ok: result.ok,
                    exit_code: result.exit_code,
                    duration_ms: result.duration_ms,
                    timed_out: result.timed_out,
                    aborted: result.aborted,
                });
            });
        if let Err(e) = spawned {
            let mut g = lock_state(&shared);
            g.finish_bash_job(&id, false, None, 0, false, false);
            g.push_notice(format!("could not start the command: {e}"));
            g.push_divider();
            drop(g);
            let _ = watch.send(true);
            return;
        }
    }

    // The collector. It exits when the runner's channel closes, or when the
    // job it is collecting is no longer the running one.
    let _ = std::thread::Builder::new()
        .name(format!("nini-bash-collect-{id}"))
        .spawn(move || {
            while let Ok(feed) = rx.recv() {
                let outcome = {
                    let mut g = lock_state(&shared);
                    apply_bash_feed(&mut g, feed)
                };
                match outcome {
                    BashFeedOutcome::Chunk => {
                        // Repaint now — Pi: `appendOutput(chunk);
                        // requestRender()`. `watch` coalesces a burst into
                        // one frame, so a chatty command does not cost a
                        // frame per 4 KiB read.
                        let _ = watch.send(true);
                    }
                    BashFeedOutcome::Stale => {
                        // No longer the running job: painting here, or
                        // reporting to whatever job *is* running, is exactly
                        // the cross-talk the id check prevents.
                        return;
                    }
                    BashFeedOutcome::Finished {
                        output,
                        stderr,
                        private,
                    } => {
                        deliver_bash_output(&shared, &cmd, output, stderr, private);
                        let _ = watch.send(true);
                        return;
                    }
                }
            }
        });
}

/// Close out a finished command: divider, and — for `!cmd` only — the output
/// as a user message so the model sees it.
///
/// v0.11 (B4)：`!cmd` 的输出**进**模型上下文，`!!cmd` 不进。
///
/// Pi 的分界线（`agent-session.ts:2979`：「If true, command output won't be
/// sent to LLM (**!!** prefix)」）：nini 的会话转换会丢掉 `bashExecution`
/// 条目（`crates/nini-core/src/conversion.rs:172`），所以要让模型看见只能
/// 写成一条 **User** 消息；`!!` 则**不写**，这正是隐私标记的语义。
fn deliver_bash_output(
    shared: &SharedState,
    cmd: &str,
    output: String,
    stderr: String,
    private: bool,
) {
    let mut g = lock_state(shared);
    g.push_divider();
    if !private {
        g.deliver_queued_user(format!(
            "[bash $ {cmd}]\n{}",
            if stderr.is_empty() {
                output
            } else {
                format!("{output}\n[stderr]\n{stderr}")
            }
        ));
    }
}

/// Internal helper for `submit_user_input` — takes an additional
/// `event_tx` arg that is passed to the agent sink so the runtime
/// can wake on each event arrival.
pub fn submit_user_input_inner(
    shared: &SharedState,
    agent_driver: &AgentDriver,
    done: Arc<Notify>,
    event_tx: tokio::sync::watch::Sender<bool>,
    explicit_text: Option<String>,
    kind: QueueKind,
) {
    // 阈值热生效：每轮开始重读一次 settings.json 的 liveness 段。
    //
    // 用户改了文件不必重启 nini —— `/reload` 之外再给一条自动路径。
    //
    // 两个约束：
    // * 只在**确实有 settings 文件**时才重读：`load_settings` 在文件缺失时
    //   返回全默认，照搬会把用户已配的阈值抹成默认。
    // * 只在读到的值与当前生效值**不同**时才写回：否则每次提交都在改
    //   进程全局（同进程里的其它读者会看到一次无意义的写）。
    //
    // 读在锁外：settings.json 很小，但持锁做文件 IO 会把整个 TUI 卡住。
    let liveness = {
        let cwd = lock_state(&shared)
            .session_state
            .cwd
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let user_exists = nini_core::settings::user_settings_path()
            .as_deref()
            .map(|p| p.exists())
            .unwrap_or(false);
        let project_exists = nini_core::settings::project_settings_path(&cwd)
            .as_deref()
            .map(|p| p.exists())
            .unwrap_or(false);
        if user_exists || project_exists {
            Some(nini_core::settings::load_settings(&cwd).liveness_settings())
        } else {
            None
        }
    };

    let (text, seq) = {
        let mut g = lock_state(&shared);
        // v0.10.8 (P2/A1): the guard against a second agent is
        // `agent_alive`, NOT `mode`. Esc sets `mode = Editing` the instant
        // it is pressed (v0.10.1/M1) while the first agent is still
        // streaming, so `mode != Editing` answered "is a turn in flight?"
        // with "no" and Enter went on to spawn driver #2 onto one
        // `SharedState` and one session file (measured `spawns=2 live=2`;
        // `tests/esc_concurrency_probe.rs`).
        //
        // A submit that lands while the agent is still alive is *steered*
        // into the existing queue rather than refused: Pi sends it to the
        // running turn (`streamingBehavior: "steer"`,
        // `interactive-mode.ts#streamingBehavior`), and refusing it silently threw away
        // whatever the user had typed. `queue_while_running` is the queue
        // write — the same one the `mode == Running` branch of the key
        // handler already uses, so there is one queue, not two.
        if g.run_state.agent_alive {
            // v0.10.8 (P2/A1, review finding): the steer branch used to
            // require `mode == Editing`. During a running turn `mode` is
            // `Running`, so a submit that reached this path **silently
            // dropped the user's text** — it stayed in the input buffer and
            // nothing was queued. The key handler queues a submit during a
            // turn on its own (`KeyAction::Submit` → `queue_while_running`),
            // but the API path — which is what a driver, a test or any
            // future caller uses — dropped it. Queueing is the Pi behaviour
            // in both states, so queue it in both.
            //
            // `Quitting` is the one state where nothing may be queued.
            //
            // v0.11 (A4 审查发现)：**显式文本优先**。
            //
            // 此前这个分支只读 `g.input.submit()`（输入框），把
            // `explicit_text` **无视**了。而自动投递（`submit_queued_turn`）
            // 恰恰是**从队列里取出**一条消息、把它当 `explicit_text` 传进来
            // 的——输入框此时是空的。于是那条消息**既不在队列里、也没被提交、
            // 也没有任何报错**：它消失了。
            //
            // 触发路径真实存在：`Done` 把 `auto_turn_pending` 置真，运行
            // 循环随即取消息；而同一时刻用户按 Enter 会起**新一轮**
            // （`agent_alive = true`），`select!` 在事件与按键之间随机挑一个。
            //
            // 所以：**有显式文本就用它**，没有才读输入框；两者都没有就
            // 什么都不做。
            if g.run_state.mode != RunMode::Quitting {
                match explicit_text.clone() {
                    Some(t) => {
                        // 显式文本（自动投递）已经**在排队时上屏过**，
                        // 所以回队列时**不能再上屏一次**——否则用户会看到
                        // 自己那句话出现两遍。
                        requeue_shown_message(&mut g, &t, kind);
                    }
                    None => {
                        let steered = g.input.submit();
                        if !steered.trim().is_empty() {
                            queue_while_running(&mut g, &steered, kind);
                        }
                    }
                }
            }
            return;
        }
        // v0.11 (A4 审查发现)：`mode` 的检查只约束**用户发起的**提交。
        //
        // 自动投递（`explicit_text`）是内部路径：它不经过编辑器，不受
        // 「用户此刻在不在编辑」影响。此前 `submit_queued_turn` 为了绕过
        // 这条检查，**提前**把 `mode` 写成 `Editing`——而如果提交随后
        // 被拒（agent 还活着），`mode` 就停在 `Editing`，于是状态栏显示
        // 空闲、而 agent 还在跑。
        if explicit_text.is_none() && g.run_state.mode != RunMode::Editing {
            return;
        }
        // v0.10.8 (A6)：**显式文本**的提交路径。
        //
        // 正常提交：文本来自输入框。
        // 自动投递（A6）：文本来自排队队列，而且**它已经在 transcript 里
        // 显示过了**（排队时就显示过），所以这一轮不能再往 transcript 里
        // 推一遍——否则用户会看到自己那句话出现两次。
        let is_auto_delivery = explicit_text.is_some();
        let (text, already_shown) = match explicit_text {
            Some(t) => (t, true),
            None => {
                let t = g.input.submit();
                (t, false)
            }
        };
        if text.trim().is_empty() {
            return;
        }

        // ── Bash passthrough (!cmd, !!cmd) ──────────────────────────────────
        // `!cmd` executes locally and pushes a BashExecution transcript line.
        // `!!cmd` does the same, and marks the command as private.
        //
        // v0.11 (B4)：**两者的输出都不进模型上下文**——Pi 的 bash mode 是
        // 本地逃逸，输出只给用户看。详见下面那段注释。
        //
        // v0.11 (A4 审查发现)：**自动投递的文本不重新解释**。
        //
        // 排队的消息在 Pi 那里是**原样**送出的（`agent-session.ts#steer` /
        // `#followUp` 的入参就是用户文本），Pi 从不把排队的消息重新当成命令
        // 或斜杠命令。而 nini 的自动投递走的是同一条 `submit_user_input_inner`
        // 路径——于是用户排队的 `!cargo test` 会在**投递时真的执行**，
        // `/clear` 会被**真的派发**。从「排队一句话」变成「执行一条命令」，
        // 这是审查指出的最危险的一条。
        //
        // 所以：**只有用户亲手敲的提交**才解释 `!` 与 `/`。
        let is_user_submit = !is_auto_delivery;
        // v0.15 (B4a)：`submit_user_input` 是**已提交文本**的入口，没有事件
        // 循环可借，所以这里起同一条后台作业（同一个 `AppState::bash_job`、
        // 同一条转录行、同一个 `finish_bash_job`：唯一一条 session 记录、
        // `!`/`!!` 的上下文边界都只有一份），然后**在本线程**把 feed 消费到
        // `Done` 为止——`submit_user_input` 的契约本来就是「返回时这一轮已经
        // 记完账」。
        //
        // 同步等待只发生在这个 API 入口：UI 走 `start_bash_job_from_input`，
        // 它立刻返回，由 collector 线程逐块拼进转录并叫醒循环重绘。
        if is_user_submit {
            if let Some(rest) = text.strip_prefix('!') {
                let (private, cmd) = match rest.strip_prefix('!') {
                    Some(c) => (true, c.trim()),
                    None => (false, rest.trim()),
                };
                if !cmd.is_empty() {
                    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let id = g.begin_bash_job(cmd, private, Arc::clone(&cancel));
                    let cwd = std::env::current_dir().unwrap_or_default();
                    let (tx, rx) = std::sync::mpsc::channel::<BashFeed>();
                    let cmd_owned = cmd.to_string();
                    let spawned = {
                        let chunk_id = id.clone();
                        let done_id = id.clone();
                        std::thread::Builder::new()
                            .name(format!("nini-bash-{id}"))
                            .spawn(move || {
                                let mut runner = nini_tools::bash_runner::BashRunner::new();
                                let chunk_tx = tx.clone();
                                let result = runner.run_streaming(
                                    &cmd_owned,
                                    &cwd,
                                    nini_tools::bash_runner::DEFAULT_TIMEOUT_MS,
                                    move |chunk| {
                                        use nini_tools::bash_runner::BashChunk;
                                        let (is_stderr, text) = match chunk {
                                            BashChunk::Stdout(t) => (false, t),
                                            BashChunk::Stderr(t) => (true, t),
                                        };
                                        let _ = chunk_tx.send(BashFeed::Chunk {
                                            id: chunk_id.clone(),
                                            is_stderr,
                                            text,
                                        });
                                    },
                                    cancel,
                                );
                                let _ = tx.send(BashFeed::Done {
                                    id: done_id,
                                    ok: result.ok,
                                    exit_code: result.exit_code,
                                    duration_ms: result.duration_ms,
                                    timed_out: result.timed_out,
                                    aborted: result.aborted,
                                });
                            })
                    };
                    // 关键：**放掉状态锁**再去等下一块。
                    //
                    // 否则整个等待期间 `state` 都被这把锁占着——观察者（UI
                    // 的重绘、别的线程）看不到「已经流出来的那一块」，看到的
                    // 只有命令结束后的完整输出；那就不是流式。
                    drop(g);
                    if spawned.is_ok() {
                        while let Ok(feed) = rx.recv() {
                            let outcome = {
                                let mut g = lock_state(shared);
                                apply_bash_feed(&mut g, feed)
                            };
                            match outcome {
                                BashFeedOutcome::Chunk => {}
                                BashFeedOutcome::Stale => break,
                                BashFeedOutcome::Finished {
                                    output,
                                    stderr,
                                    private,
                                } => {
                                    // Same boundary as the collector thread:
                                    // `!` reaches the model, `!!` never does.
                                    deliver_bash_output(shared, cmd, output, stderr, private);
                                    break;
                                }
                            }
                        }
                    }
                    return;
                }
            }
        }
        // ── Slash-command interception ──────────────────────────────────────
        // Mirror the same dispatch logic as apply_action (tests) so the live
        // TUI and tests share one code path.
        if is_user_submit {
            if let Some((cmd_id, args)) = crate::commands::parse(&text) {
                // Special-case: /model, /thinking, /session, /tree, /trust open
                // interactive selectors when invoked WITHOUT arguments.
                use crate::commands::CommandId;
                match cmd_id {
                    CommandId::Model if args.trim().is_empty() => {
                        g.push_assistant("(opening model selector...)".to_string());
                        g.push_divider();
                        g.run_state.status = "open_selector:model".to_string();
                        let text_for_agent = text.clone();
                        return drop_and_signal(text_for_agent, done);
                    }
                    CommandId::Thinking if args.trim().is_empty() => {
                        g.push_assistant("(opening thinking selector...)".to_string());
                        g.push_divider();
                        g.run_state.status = "open_selector:thinking".to_string();
                        let text_for_agent = text.clone();
                        return drop_and_signal(text_for_agent, done);
                    }
                    CommandId::Session if args.trim().is_empty() => {
                        g.push_assistant("(opening session selector...)".to_string());
                        g.push_divider();
                        g.run_state.status = "open_selector:session".to_string();
                        let text_for_agent = text.clone();
                        return drop_and_signal(text_for_agent, done);
                    }
                    CommandId::Tree if args.trim().is_empty() => {
                        g.push_assistant("(opening tree selector...)".to_string());
                        g.push_divider();
                        g.run_state.status = "open_selector:tree".to_string();
                        let text_for_agent = text.clone();
                        return drop_and_signal(text_for_agent, done);
                    }
                    CommandId::Trust if args.trim().is_empty() => {
                        g.push_assistant("(opening trust selector...)".to_string());
                        g.push_divider();
                        g.run_state.status = "open_selector:trust".to_string();
                        let text_for_agent = text.clone();
                        return drop_and_signal(text_for_agent, done);
                    }
                    CommandId::Settings if args.trim().is_empty() => {
                        g.push_assistant("(opening settings selector...)".to_string());
                        g.push_divider();
                        g.run_state.status = "open_selector:settings".to_string();
                        let text_for_agent = text.clone();
                        return drop_and_signal(text_for_agent, done);
                    }
                    // v0.16: async multi-agent pipeline; spawn + write back.
                    CommandId::Workflow => {
                        let requirement = args.trim().to_string();
                        if requirement.is_empty() {
                            g.push_assistant("Usage: /workflow <task description>".to_string());
                            g.push_divider();
                            return;
                        }
                        g.push_assistant(
                            "(workflow: scout -> planner -> gate -> worker -> verifier)"
                                .to_string(),
                        );
                        g.push_divider();
                        g.run_state.status = "workflow: running".to_string();
                        spawn_workflow(shared, done.clone(), requirement);
                        return;
                    }
                    _ => {}
                }
                // SettingsManager is created per-call so concurrent turns don't share state.
                let mut settings = crate::settings::SettingsManager::default();
                // Dispatch locally; slash commands are synchronous — no Running mode.
                let result = crate::commands::dispatch(&mut g, &mut settings, cmd_id, &args);
                // Error from dispatch: show error in transcript and stop (do NOT fall
                // through to agent). Matches pi's try/catch per-command pattern.
                if let Some(err) = result.error {
                    g.push_assistant(format!("[command error] {err}"));
                    g.push_divider();
                    return;
                }
                match result.outcome {
                    crate::commands::CommandOutcome::Output(lines) => {
                        for line in lines {
                            g.push_assistant(line);
                        }
                        g.push_divider();
                    }
                    crate::commands::CommandOutcome::Quit => {
                        g.run_state.mode = RunMode::Quitting;
                    }
                    crate::commands::CommandOutcome::PromptArgument { prompt, next: _ } => {
                        // v1: prompt-argument flow not wired; show fallback.
                        g.push_assistant(format!("(prompt: {prompt})"));
                        g.push_divider();
                    }
                }
                return; // Slash commands are fully handled — do NOT spawn agent.
            }
        }

        // ── Regular user message: push to transcript and spawn agent ───────
        // Pi parity: if compaction is in progress, queue the message
        // instead of spawning an agent.
        //
        // Pi: `interactive-mode.ts#queueCompactionMessage` — Enter puts
        // the message in the **steer** bucket, Alt+Enter in the
        // **followUp** bucket. Two buckets, two queues.
        if g.run_state.is_compacting {
            let n = match kind {
                QueueKind::Steer => {
                    g.run_state.pending_steer_messages.push(text.clone());
                    g.run_state.pending_steer_messages.len()
                }
                QueueKind::FollowUp => {
                    g.run_state.pending_followup_messages.push(text.clone());
                    g.run_state.pending_followup_messages.len()
                }
            };
            // Use explicit let-bindings to avoid `format!` holding
            // simultaneous borrows on `g`.
            let msg = format!(
                "(queued [{}]: {} message{} pending; will run after compaction)",
                kind.label(),
                n,
                if n == 1 { "" } else { "s" }
            );
            g.push_assistant(msg);
            g.push_divider();
            return;
        }

        // Pi parity: flush any branch summaries or compaction-time queued
        // messages into the transcript as User-content (so the agent sees
        // them as context asides on the next turn). Then clear the queue.
        // v0.10.8 (A6)：**显式文本**的投递路径**不冲刷**队列——
        // 队列由投递链自己管（一次送一条，其余留下轮后送），在这里冲刷会把
        // 它们写成 aside，下一轮又当消息送一遍 → 同一句话出现两次。
        if !is_auto_delivery {
            // v0.11 (A4)：**只**冲刷 steer 队列（维持今天的 aside 语义）。
            //
            // steer 的消息是「插进当前这一轮」的上下文——它要的就是在下一轮
            // 模型调用前出现在上下文里，作为 aside 写进 session 是对的。
            let queued = std::mem::take(&mut g.run_state.pending_steer_messages);
            for aside in &queued {
                // v0.10.8 (P2/A1): delivery writes to the **session**; the
                // transcript already showed the message when it was queued, so
                // pushing it again would show the user's own message to them
                // twice, and `push_user` would write it to the session a
                // second time on top of the queue-time write that
                // `push_user_queued` no longer makes.
                g.deliver_queued_user(aside.clone());
                g.push_divider();
            }
            // followUp 队列是「**要做的事**」，不是上下文：它不能被冲刷成
            // aside（那样模型只会把它当背景），而要作为**新的一轮**送出去。
            //
            // Pi 的 followUp 就是 agent 本该停下时再跑一轮
            // （`agent-loop.ts#runAgentLoop` 在外层循环里取它），nini 的
            // 等价物是运行循环的自动投递（`submit_queued_turn`）。
            if !g.run_state.pending_followup_messages.is_empty() {
                g.run_state.auto_turn_pending = true;
            }
        }

        // ── Auto-compaction trigger ───────────────────────────────────────
        // Before dispatching the user message, check whether the transcript
        // is over budget. If so, fold the older half into a deterministic
        // summary. This is the local-heuristic fallback path; when an
        // LLM provider is wired in (via the agent driver), the driver
        // also calls `should_auto_compact` and produces an LLM summary
        // before the model request, so this serves as the offline
        // default.
        // A2: this used to call `auto_compact_local`, which folded the
        // first half of the *transcript lines* at `total / 2` and wrote
        // nothing anywhere - the model never saw a summary and a restart
        // brought the whole prefix back. The cut now comes from the token
        // budget and the result is a real CompactionEntry.
        if g.should_auto_compact(&g.model_state.settings_snapshot) {
            let keep = g.model_state.settings_snapshot.keep_recent_tokens;
            match g.session_compact(keep) {
                Some(r) => {
                    g.session_flush();
                    g.push_divider();
                    g.push_assistant(format!(
                        "[auto-compact] folded {} entries into a summary \
                         ({} tokens before)",
                        r.folded, r.tokens_before
                    ));
                }
                None => {
                    g.push_assistant("[auto-compact] nothing to compact".to_string());
                }
            }
        }

        if already_shown {
            // 排队时就显示过了（push_user_queued）——这一轮只写 session，
            // 否则 transcript 里会出现同一句话两次。
            g.deliver_queued_user(text.clone());
        } else {
            g.push_user(text.clone());
        }
        g.push_divider();
        g.run_state.mode = RunMode::Running;
        // v0.10.8 (P2/A1): the guard goes up at the same instant, and not
        // one line earlier — a turn that is refused above never reaches
        // here, so nothing can leave this flag set without an agent behind
        // it.
        g.run_state.agent_alive = true;
        g.run_state.run_seq = g.run_state.run_seq.wrapping_add(1);
        // 存活指示器：这一轮从**此刻**开始计时。
        //
        // 原来的 `status = "running..."` 被这几行取代：相位不再占用 `status`
        // 槽（`status` 从此只装瞬时消息），而「本轮开始时刻」和「上次活动
        // 时刻」必须有确切起点，否则活动指示器算不出已跑秒数。
        // 阈值热生效：写进 RunState 的必须是**清洗后**的生效值。
        //
        // 不能直接写 `lv`：`lv` 是文件里的原始值，而 0 是非法值
        // （0 会让无进展告警立刻触发）。`set_liveness_settings` 内部已经
        // 清洗过，所以生效值要从全局读回来 —— 这也是 `/status` 显示的那个值
        // （否则界面说 60s、界面却按 0s 跑，自相矛盾）。
        if let Some(lv) = liveness {
            let before = nini_core::liveness::liveness_warnings();
            nini_core::liveness::set_liveness_settings(lv);
            let effective = nini_core::liveness::liveness_settings();
            g.run_state.no_progress_model_secs = effective.no_progress_model_secs;
            g.run_state.no_progress_tool_secs = effective.no_progress_tool_secs;
            // 配置改了，校验警告也可能跟着变了 —— 但只说**新增**的那些：
            // 每轮都把同一句警告再推一遍，转录会被刷屏。
            for warning in nini_core::liveness::liveness_warnings() {
                if !before.contains(&warning) {
                    g.push_notice(warning);
                }
            }
        }
        g.run_state.phase = "working".to_string();
        g.run_state.run_started_at = std::time::Instant::now();
        g.run_state.last_event_at = std::time::Instant::now();
        g.run_state.current_tool = None;
        // The turn's own number is read **inside the same critical
        // section** that raised the guard. Reading it later (after the
        // driver was spawned) would let a *newer* turn's number be
        // captured, and then this turn's watchdog would clear the newer
        // turn's guard — re-opening the window A1 closed
        // (review finding, 2026-10-23).
        let seq = g.run_state.run_seq;
        (text, seq)
    };

    // v0.10 (R2a/A3): hand the driver the session's live context.
    //
    // This is the point where the session is reachable, so it is where
    // `build_context_entries` belongs. The Agent used to start empty every
    // run while the session held the whole history — two stores, one of
    // which the model never saw. A compaction recorded in the session is
    // therefore visible to the very next turn, which is the entire reason
    // P0.1, P0.2 and A1 were worth doing.
    let seed: Vec<nini_core::provider::Message> = {
        let g = lock_state(&shared);
        g.session_context_messages()
    };

    // v0.11 (N5)：**每一轮**的中止信号在这里创建——单一位置。
    //
    // 此前信号是在键处理里创建的（只覆盖「用户按键提交」这一条路径），
    // 而且是 `Arc<Notify>`：`notify_waiters()` 不留存许可，先触发后等待
    // 的一方永远等不到；更糟的是产品里**根本没有人在等它**。
    // 现在：两个信号（整轮 / 只压缩）都是 `AbortSignal`，标志先落、
    // 通知后发，驱动那一侧会在 `select!` 里等它们。
    {
        let mut g = lock_state(&shared);
        g.run_state.abort_signal = Some(Arc::new(nini_core::abort_signal::AbortSignal::new()));
        g.run_state.abort_compaction_signal =
            Some(Arc::new(nini_core::abort_signal::AbortSignal::new()));
    }

    // Spawn the agent task with its own sink.
    let sink = AgentSink::with_seq(shared.clone(), event_tx.clone(), seq);
    let handle = (agent_driver)(text, seed, sink, done.clone());

    // v0.10.8 (P2/A1) — the watchdog. `Done` is the normal way
    // `agent_alive` comes back down, but it is the *driver's* promise, and
    // the driver is a `dyn Fn` supplied by the wiring crate. Every path
    // where that promise is not kept leaves the flag up forever, and the
    // symptom is silent and total: **nothing can ever be submitted again**.
    // The paths are real — a panic inside the task, a `?`/early `return`
    // before the terminal push, a poisoned state lock (`AgentSink::push`
    // discards events when the mutex is poisoned; see the v0.10.1 note
    // there). So the handle is awaited here and the flag is cleared on
    // task exit whatever happened inside it.
    //
    // `run_seq` is what makes the reaper safe: the task can finish a
    // moment *after* its `Done` landed, by which time the user may already
    // have started turn N+1. Clearing the flag of turn N then would
    // silently re-open the very window this fix closes, so the reap only
    // applies if no newer turn has been spawned.
    //
    // The handle is consumed rather than dropped — dropping it did NOT
    // abort anything (the comment below that claim was wrong: a
    // `JoinHandle` is just a receiver), so awaiting it changes nothing
    // about the agent's lifetime.
    //
    // `seq` comes from the critical section that raised the guard, not
    // from a later read: a later read could capture a *newer* turn's
    // number, and then this turn's watchdog would disarm the newer turn
    // (review finding, 2026-10-23).
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => {
            let watchdog_shared = shared.clone();
            rt.spawn(async move {
                // A driver that never returns would leave the guard up
                // forever — the symptom is a TUI that can no longer submit
                // anything. The timeout is the backstop for that.
                // 超时**不再是**「任务已死」的判据（v0.17）：它只是「多久看一眼」的
                // 心跳。长任务（72 小时连续工作里任何一轮都可能超过 10 分钟）会长时间
                // 超过它，所以超时只记日志并**继续等待同一个任务**（用新一轮 timeout
                // 重新武装计时）；只有任务真正结束（正常结束但没走 Done / panic）才走
                // 既有的状态复位 + 终止通知逻辑。
                // `&mut JoinHandle` 仍是 Future，超时不会取消任务（与原直接 await 等价）。
                let mut handle = handle;
                let outcome = loop {
                    let o = tokio::time::timeout(
                        std::time::Duration::from_secs(WATCHDOG_TIMEOUT_SECS),
                        &mut handle,
                    )
                    .await;
                    if o.is_ok() {
                        break o;
                    }
                    tracing::warn!(
                        "agent task did not finish within {WATCHDOG_TIMEOUT_SECS}s; \
                         this round is still running (a long task is normal), continue waiting for the same task"
                    );
                };
                let mut g = lock_state(&watchdog_shared);
                if g.run_state.run_seq != seq {
                    // A newer turn is running: this watchdog has nothing
                    // to say about it.
                    return;
                }
                if !g.run_state.agent_alive {
                    // The turn already finished properly (`Done` cleared
                    // the guard). Nothing to repair — and **nothing to
                    // warn about**: the normal path ends here.
                    return;
                }
                g.run_state.agent_alive = false;
                // 存活指示器：异常收尾（没走 Done / panic）同样要把相位与工具复位，
                // 否则相位永远停在 "working" → 顶部一直转圈，底部活动串也永远显示。
                g.run_state.phase = "idle".to_string();
                g.run_state.current_tool = None;
                // v0.10.8 (A2, review finding)：同样要复位压缩标志。
                g.run_state.is_compacting = false;
                // v0.10.8 (A6): 同 `Done` —— 收尾时队列里还有消息就该投递。
                // v0.11 (A4)：**任一**队列（steer 或 followUp）非空。
                if !g.run_state.pending_steer_messages.is_empty()
                    || !g.run_state.pending_followup_messages.is_empty()
                {
                    g.run_state.auto_turn_pending = true;
                }
                // Same reasoning as `Done`, applied to the editor half of
                // the state: if the TUI still believes a turn is in flight,
                // it is wrong, and leaving it wrong locks the editor for
                // the rest of the session — the submit guard refuses
                // everything while `mode` is not `Editing`. Only `Running`
                // is rewritten, so a quit or a shutdown in progress is
                // never resurrected by a task that ended a moment ago.
                if g.run_state.mode == RunMode::Running {
                    g.run_state.mode = RunMode::Editing;
                    g.run_state.abort_signal = None;
                }
                // v0.11 (X)：先定终止原因（纯 helper 的输入），异常分支在
                // tracing::warn! 处据此推一条显式终止通知给 transcript。
                // `g` 必须先 drop 再推通知：`push_notices` 会重新取一次状态锁，
                // 而状态锁是非重入 Mutex，持锁调用会死锁（会让 watchdog 永远
                // 不复位 `agent_alive`，把「断开后冻结」变成永久冻结）。
                drop(g);
                // 超时已由上面的重新武装循环处理（只记日志并继续等待同一个任务），
                // 走到这里只有两种终态：正常结束（没走 Done）或 panic。
                let stop_reason = match &outcome {
                    Ok(Ok(())) => WatchdogStopReason::NoDone,
                    Ok(Err(join_err)) => WatchdogStopReason::Panicked(join_err.to_string()),
                    Err(_) => unreachable!(
                        "timeout 只记日志并继续等待同一个任务，不会到达终止通知分支"
                    ),
                };
                match outcome {
                    Ok(Ok(())) => {
                        tracing::warn!(
                            "agent task ended without a Done event; \
                             cleared run_state::agent_alive"
                        );
                        push_notices(&watchdog_shared, vec![watchdog_stop_notice(&stop_reason)]);
                    }
                    Ok(Err(join_err)) => {
                        tracing::warn!(
                            "agent task panicked ({join_err}); \
                             cleared run_state::agent_alive"
                        );
                        push_notices(&watchdog_shared, vec![watchdog_stop_notice(&stop_reason)]);
                    }
                    // 超时不再是「任务已死」的判据：超时只记日志并继续等待同一个任务，
                    // 不会到达这里的终止通知分支。
                    Err(_) => unreachable!(
                        "timeout 只记日志并继续等待同一个任务，不会到达终止通知分支"
                    ),
                }
            });
        }
        Err(_) => {
            // No tokio runtime in this thread: the driver could not have
            // spawned a task either, so there is no agent behind the
            // guard. Leaving it up would mute the TUI for good.
            let mut g = lock_state(&shared);
            if g.run_state.run_seq == seq {
                g.run_state.agent_alive = false;
                // 存活指示器：这里也是异常收尾，相位与工具同样要复位（同上）。
                g.run_state.phase = "idle".to_string();
                g.run_state.current_tool = None;
                if g.run_state.mode == RunMode::Running {
                    g.run_state.mode = RunMode::Editing;
                }
                tracing::warn!(
                    "no tokio runtime for the agent watchdog; \
                     cleared run_state::agent_alive"
                );
                // 同样先 drop 状态锁再推通知（非重入 Mutex，不能持锁调用）。
                drop(g);
                // v0.11 (X)：无 tokio runtime 的 watchdog 分支同样属于异常结束，
                // 也要推显式终止通知，避免「断开后完全静止、无回复」。
                push_notices(
                    &shared,
                    vec![watchdog_stop_notice(&WatchdogStopReason::NoDone)],
                );
            }
        }
    }
}

/// Esc 在当前状态下该做什么（v0.10.8 / A3）。
///
/// **两个 dispatch 点（运行时的按键处理与 `apply_action`）共用这一份判定。**
/// 它们此前是两份独立的 if-else 链 —— 两个 dispatch 点行为不同，正是这个
/// 项目在键位表上已经付过学费的那类失真。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscapeAction {
    /// 关闭补全弹窗。
    CloseCompletion,
    /// 退出 transcript 搜索。
    EndSearch,
    /// 取消待确认的退出。
    CancelQuit,
    /// 中止当前这一轮（并把队列还回编辑器）。
    AbortTurn,
    /// v0.11 (A2b)：**只**取消正在进行的压缩，这一轮继续。
    ///
    /// Pi 在压缩期间把编辑器的 Esc 处理器换成 `session.abortCompaction()`
    /// （`interactive-mode.ts#autoCompactionEscapeHandler`），压缩结束时
    /// 再换回来。nini 此前把压缩期的 Esc 也归到 `AbortTurn`——那会连
    /// **整轮**工作一起丢掉，而用户只想取消这次压缩。
    AbortCompaction,
    /// 清空输入框（Idle 上下文）。
    ClearInput,
    /// v0.11 (B4)：**退出 bash mode** —— 清空输入框里的命令。
    ///
    /// Pi: `interactive-mode.ts:2857-2861` —
    /// ```text
    /// } else if (this.isBashMode) {
    ///     this.editor.setText("");
    ///     this.isBashMode = false;
    ///     this.updateEditorBorderColor();
    /// }
    /// ```
    ///
    /// 它**不**中止任何东西：不是回合，也不是别的什么。nini 的 bash mode
    /// 是**派生**的（`AppState::is_bash_mode`），所以清空输入框就等于
    /// 退出 bash mode，边框色随之回去——没有第二个状态需要维护。
    ExitBashMode,
    /// v0.15 (B4a)：**中止正在跑的 `!cmd`**（Pi 的 `abortBash()`）。
    ///
    /// Pi: `interactive-mode.ts:2855-2856` —
    /// ```text
    /// if (this.session.isStreaming) {
    ///     this.restoreQueuedMessagesToEditor({ abort: true });
    /// } else if (this.session.isBashRunning) {
    ///     this.session.abortBash();
    /// ```
    ///
    /// 它只杀**命令的进程树**：不碰 `abort_signal`、不碰 `mode`、不动队列。
    /// 一个回合同时在跑时，Esc 也只中止命令（bash 作业优先：nini 的
    /// `escape_action` 在 `EscapeTarget` 分派之前就判它）。
    AbortBash,
}

/// Pi 的 double-ESC 窗口：两次 Esc 相隔不超过 500 ms。
///
/// Pi: `interactive-mode.ts#lastEscapeTime` — `now - this.lastEscapeTime < 500`。
pub const DOUBLE_ESCAPE_WINDOW_MS: u64 = 500;

/// The wall clock, in milliseconds since the epoch.
///
/// The double-Escape window is a **wall-clock** window (Pi uses
/// `Date.now()`), but the *decision* takes the timestamp as an argument —
/// so a test can say "two presses 100 ms apart" without sleeping, and
/// without a flaky 500 ms sleep in CI.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// What a double-Escape did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoubleEscapeOutcome {
    /// Nothing: the action is `"none"`, or the window has not elapsed.
    None,
    /// The tree selector was opened.
    Tree,
    /// The fork selector was requested — nini has no message picker yet,
    /// so the caller says so out loud instead of pretending.
    ForkUnsupported,
}

/// Handle one Esc press in the Idle context with an **empty** editor.
///
/// Pi's rule (`interactive-mode.ts#setupKeyHandlers`): with an empty
/// editor, two Escs within 500 ms open the tree selector, the message
/// picker, or nothing, depending on `getDoubleEscapeAction()`.
///
/// Returns what happened so the caller can report it. The first press
/// only records the timestamp.
pub fn double_escape_action(state: &mut AppState, now_ms: u64) -> DoubleEscapeOutcome {
    let action = state
        .model_state
        .settings_snapshot
        .double_escape_action
        .clone();
    if action == "none" {
        return DoubleEscapeOutcome::None;
    }
    let within_window = match state.run_state.last_escape_ms {
        Some(prev) => now_ms.saturating_sub(prev) < DOUBLE_ESCAPE_WINDOW_MS,
        None => false,
    };
    if !within_window {
        // First press (or the window has elapsed): remember it.
        state.run_state.last_escape_ms = Some(now_ms);
        return DoubleEscapeOutcome::None;
    }
    // The window elapsed: fire, and reset so a third press starts over.
    state.run_state.last_escape_ms = None;
    match action.as_str() {
        "fork" => DoubleEscapeOutcome::ForkUnsupported,
        // "tree" and anything else nini does not know: the tree is the
        // one Pi action nini actually has.
        _ => {
            state.run_state.status = "open_selector:tree".to_string();
            DoubleEscapeOutcome::Tree
        }
    }
}

/// 按当前状态判定 Esc 的动作。
///
/// 顺序与 Pi 的 EscapeTarget 一致：上下文优先（补全/搜索/退出确认），
/// 然后按 **EscapeTarget** 分派，最后才是 Idle 的「清空输入」。
pub fn escape_action(state: &AppState) -> EscapeAction {
    if state.ui_state.completion.is_some() {
        return EscapeAction::CloseCompletion;
    }
    if state.ui_state.search.is_some() {
        return EscapeAction::EndSearch;
    }
    if state.run_state.pending_quit.is_some() {
        return EscapeAction::CancelQuit;
    }
    // v0.15 (B4a)：**正在跑的 `!cmd` 最先**（Pi 的 `isBashRunning` 档）。
    //
    // Pi 自己的顺序是 `isStreaming` → abort、**`isBashRunning` →
    // `abortBash()`**（`interactive-mode.ts:2855-2861`）；B4a 把
    // `isBashRunning` 提到**回合**之前——一条本地命令和一轮对话可以同时
    // 在跑，这时 Esc 必须只杀命令（杀进程树），**不动那一轮**：回合的
    // `abort_signal`、队列、`mode` 都不碰。
    //
    // 读的是 `bash_job` 而不是 `escape_target`，所以即使相位事件把 target
    // 改了回去（例：压缩 + `!cmd` 同时在跑），命令也仍然可中止。
    if state.run_state.bash_job.is_some() {
        return EscapeAction::AbortBash;
    }
    // v0.10.8 (A3)：target 优先于 mode —— 压缩/重试/分支摘要的上下文里，
    // Esc 是「中止这一轮」，而 Idle 里才是「清空输入」。
    match state.run_state.escape_target {
        // v0.11 (A2b)：压缩期的 Esc **只**取消压缩（Pi 的
        // `autoCompactionEscapeHandler`），其余上下文仍然是中止整轮。
        crate::state::EscapeTarget::Compacting => EscapeAction::AbortCompaction,
        crate::state::EscapeTarget::Retrying
        | crate::state::EscapeTarget::BranchSummary
        | crate::state::EscapeTarget::Agent => EscapeAction::AbortTurn,
        // `escape_target` 只在 `bash_job` 非空时才会是 `Bash`（两者同临界区
        // 读写，见 `AppState::begin_bash_job` / `finish_bash_job`），而上面
        // 已经拦下了那种情况；万一有一条路径只改了 target，这里仍然中止
        // **命令**——宁可少中止一次回合，也不能去杀一条正在跑的本地命令
        // 时反而把回合砍了。
        crate::state::EscapeTarget::Bash => EscapeAction::AbortBash,
        crate::state::EscapeTarget::Idle => {
            if state.run_state.mode == RunMode::Running {
                EscapeAction::AbortTurn
            } else if state.is_bash_mode() {
                // v0.11 (B4)：bash mode 优先于「清空输入」。
                //
                // Pi 的顺序是：streaming → abort、bashRunning → abortBash、
                // isBashMode → 清空并退出 bash mode、空编辑器 → double-Escape。
                // nini 的「回合在跑」就是 Pi 的 streaming（上面的
                // `mode == Running` 与 `EscapeTarget::Agent` 两条都归到
                // `AbortTurn`），所以这里就是 Pi 的第三档。
                //
                // 与 `ClearInput` 的区别只有**语义**（两者都清空输入框）：
                // 这一档不走 double-Escape——Pi 的 bash mode 分支在
                // double-Escape 之前就返回了。
                EscapeAction::ExitBashMode
            } else {
                EscapeAction::ClearInput
            }
        }
    }
}

/// Apply a `KeyAction` to a state without spawning anything. Used by tests
/// and the no-agent mode.
/// The prompt's inner width, as published by `render_prompt`.
/// Pi's `Up` / `Down` ladder (`editor.ts:833-857`).
///
/// v0.10.2. Both keys used to call `recall_history(±1)` unconditionally,
/// so they were *only* a history browser — while `render_prompt` draws
/// the prompt as several rows. The user saw a three-row draft, pressed
/// Up expecting the caret to rise, and the entire prompt was replaced by
/// an earlier message. Measured: one keypress, the whole draft gone.
///
/// ```text
///   Up   : first row && (empty || browsing history || column 0)
///             -> navigateHistory(-1)
///          first row                        -> moveToLineStart()
///          otherwise                        -> moveCursor(-1, 0)
///
///   Down : browsing history && last row    -> navigateHistory(1)
///          last row                         -> moveToLineEnd()
///          otherwise                        -> moveCursor(1, 0)
/// ```
///
/// One function, not one per call site: `handle_key` and `apply_action`
/// each carried their own copy of this match, which is precisely how the
/// keymap ended up in three divergent copies (footer, `/hotkeys`,
/// README) — see the CHANGELOG entry for 2026-10-17.
fn move_prompt_vertically(state: &mut AppState, delta: i32) {
    // `prompt_inner_width` is published by `render_prompt`. 0 means no
    // frame has been drawn yet, and `visual_rows_of` reads that as "rows
    // are `\n`-separated" — every single-line prompt then behaves exactly
    // as it did before.
    let w = prompt_width(state);
    let (row, col) = state.input.visual_position(w);
    let rows = state.input.visual_row_count(w).max(1);
    let browsing = state.input.history_cursor.is_some();

    if delta < 0 {
        if row == 0 && (state.input.text.is_empty() || browsing || col == 0) {
            state.input.recall_history(-1);
        } else if row == 0 {
            state.input.move_to_line_start();
        } else {
            state.input.move_visual_row(-1, w);
        }
    } else if browsing && row + 1 >= rows {
        state.input.recall_history(1);
    } else if row + 1 >= rows {
        state.input.move_to_line_end();
    } else {
        state.input.move_visual_row(1, w);
    }
}

// ---- v0.10.2: transcript scrolling ------------------------------------
//
// One implementation, two dispatch sites. `handle_key` and `apply_action`
// each carried their own copy of the scrolling match, and `apply_action`'s
// copy was **entirely empty**:
//
//     KeyAction::ScrollUp | ScrollDown | ScrollToBottom => {}
//
// with the comment "this branch exists so the second key-dispatch site is
// exhaustive". It has no production caller today — only tests — but that
// is exactly how P0-5's `Up`/`Down` went unfixed for three releases while
// the tests kept passing, and how the keymap ended up in three divergent
// copies on the same day. A dispatch point that silently drops half the
// actions is a trap, not a convenience.

/// One page up or down.
///
/// The page is a screen of **rendered rows** (`state.page_rows()`, the
/// viewport height the renderer publishes) minus Pi's page overlap
/// (`PAGE_SCROLL_OVERLAP`, `references/pi-0.85.1/src/tui/tui-alt-screen.ts:74`),
/// so four rows of the previous page stay on screen — Pi's
/// `scrollBy(max(1, viewportHeight - PAGE_SCROLL_OVERLAP))`
/// (`tui-alt-screen.ts:724-734`).
///
/// The unit used to be transcript lines, which is why this needed the
/// renderer's help: one transcript line can render across fifty rows, so
/// a "page" of lines was not a page of screen. The unit is the rendered
/// row now, the same unit `scroll_offset` counts.
fn scroll_transcript(state: &mut AppState, delta: i32) {
    let step = (state.page_rows() as i32 - crate::scrollbar::PAGE_SCROLL_OVERLAP as i32).max(1);
    scroll_transcript_by_rows(state, delta * step);
}

/// Scroll by an exact number of **rendered rows**.
///
/// The shared core of every keyboard scroll: the page scroll and the
/// fine-grained scroll (one row / half a page) differ only in the step
/// they pass in. Clamping, the autoscroll flag and the scroll-activity
/// stamp therefore cannot drift apart between them.
fn scroll_transcript_by_rows(state: &mut AppState, delta_rows: i32) {
    let max_offset = total_rendered_rows(state).saturating_sub(1) as i32;
    let current = state.transcript_state.scroll_offset as i32;
    let next = (current + delta_rows).clamp(0, max_offset) as usize;
    let ts = Arc::make_mut(&mut state.transcript_state);
    ts.scroll_offset = next;
    ts.autoscroll = next == 0;
    state.mark_scroll_activity();
}

/// Half a page, in **rendered rows**.
///
/// Pi: `tui.altScreen.halfPageUp` / `halfPageDown`
/// (`references/pi-0.85.1/src/tui/tui-alt-screen.ts:736-742`) scroll by
/// `Math.max(1, Math.floor(viewportHeight / 2))` — half the viewport.
///
/// `viewportHeight` is Pi's unit of rendered rows, and nini's is the same
/// now: half of `page_rows()`, the number of rendered rows that fill the
/// viewport. The `max(1, …)` is Pi's guard against a dead key: with a
/// one-row page, half of it is zero and the key would do nothing at all.
fn half_page_rows(state: &AppState) -> i32 {
    ((state.page_rows() / 2) as i32).max(1)
}

/// `home` — `tui.altScreen.top` (`keybindings.ts:208`).
///
/// `scroll_offset` counts rendered rows skipped **from the bottom**, so
/// the top of the transcript is the last row: `total rows - 1`.
/// `autoscroll` must come off: the renderer's tail-aligned branch ignores
/// `scroll_offset` entirely.
fn scroll_to_top(state: &mut AppState) {
    let total = total_rendered_rows(state);
    let ts = Arc::make_mut(&mut state.transcript_state);
    ts.autoscroll = false;
    ts.scroll_offset = total.saturating_sub(1);
    state.mark_scroll_activity();
}

/// How many **rendered rows** the transcript occupies.
///
/// The render path publishes the scrollbar's content height
/// (`scrollbar::Viewport::content_height`), which is the number of
/// rendered rows the transcript takes up — the same unit `scroll_offset`
/// counts. The per-line row counts (`state.line_heights`) are the second
/// source of the same number.
///
/// The number of transcript *lines* is the third: a line is at least one
/// row tall, so it is a lower bound, and it is the only number available
/// before the first frame has published anything. It is also what keeps
/// the scroll alive when the published numbers are stale (a transcript
/// that grew since the last frame): the clamp must not be smaller than
/// the content it clamps.
fn total_rendered_rows(state: &AppState) -> usize {
    // The lock order matches `render.rs` (`line_heights` before
    // `transcript_viewport`), so the two cannot deadlock against each
    // other.
    let heights = state
        .line_heights
        .lock()
        .map(|h| h.iter().sum::<usize>())
        .unwrap_or(0);
    let published = state
        .transcript_viewport
        .lock()
        .map(|vp| vp.content_height)
        .unwrap_or(0);
    published
        .max(heights)
        .max(state.transcript_state.lines.len())
}

// ---- clipboard paste ------------------------------------------------
//
// One implementation, two dispatch sites (`apply_action` and the test's
// mirrored dispatch). Both used to carry their own `KeyAction::PasteImage`
// arm that tried the clipboard **image** and fell through to a silent
// Noop when there was no image — which meant plain-text paste via Ctrl+V
// did nothing at all, the most common clipboard case. Aligned with Pi's
// `handleClipboardPaste`: try the image first, and when the clipboard
// holds no image, read the text and insert it at the cursor.

/// Paste whatever is on the system clipboard into the input buffer.
///
/// Mirrors Pi's `handleClipboardPaste`: image first (encoded to a temp
/// PNG and inserted as `[pasted image: <path>]`), then text. A clipboard
/// that is unreachable is reported honestly in the status bar rather
/// than silently swallowed — see `clipboard.rs`'s "never report success
/// we cannot verify" rule.
fn paste_from_clipboard(state: &mut AppState) {
    // Try the image path first. `paste_image_with_size_from_clipboard`
    // returns `Ok(None)` when the clipboard holds no image, which is the
    // normal text-clipboard case, not an error.
    match crate::image_paste::paste_image_with_size_from_clipboard() {
        Ok(Some((path, size))) => {
            let desc = crate::image_paste::describe_path(&path);
            // Insert the description into the prompt input at the cursor.
            state.input.insert_str(&desc);
            state.refresh_completion();
            // Surface a short echo in the transcript.
            state.push_assistant(format!(
                "[pasted] {} ({:.1} KB)",
                path.display(),
                size as f64 / 1024.0
            ));
            // Brief status-bar hint.
            state.run_state.status = format!("pasted {:.1} KB", size as f64 / 1024.0);
            return;
        }
        // A real I/O / arboard error on the image path: report it rather
        // than pretending nothing happened.
        Err(e) => {
            state.push_assistant(format!("[paste error] {e}"));
            state.run_state.status = "paste error".to_string();
            return;
        }
        Ok(None) => {}
    }

    // No image on the clipboard — fall through to text. Read whatever
    // text the clipboard holds and insert it at the cursor.
    match crate::clipboard::read() {
        Ok(Some(text)) => {
            // An empty clipboard string pastes nothing; the status hint
            // still tells the user the paste was attempted.
            state.input.insert_str(&text);
            state.refresh_completion();
            let n = text.chars().count();
            state.run_state.status = format!("pasted {n} chars");
        }
        // The clipboard held no text (empty, or an image-only clipboard
        // that the image path above already declined): silent Noop, as
        // before — there is genuinely nothing to paste.
        Ok(None) => {}
        Err(reason) => {
            // No clipboard reachable: be honest about it in the status bar
            // instead of pretending the paste worked.
            state.push_assistant(format!("[paste error] {reason}"));
            state.run_state.status = "paste error".to_string();
        }
    }
}

/// `end` — `tui.altScreen.bottom` (`keybindings.ts:240`).
///
/// Re-enabling autoscroll is the point: it is what makes subsequent
/// streaming tokens stick to the bottom again.
fn scroll_to_bottom(state: &mut AppState) {
    let ts = Arc::make_mut(&mut state.transcript_state);
    ts.scroll_offset = 0;
    ts.autoscroll = true;
    state.mark_scroll_activity();
}

fn prompt_width(state: &AppState) -> usize {
    state
        .prompt_inner_width
        .load(std::sync::atomic::Ordering::Relaxed)
}

/// The Editing-mode submit of the headless dispatch point.
///
/// v0.11 (A4)：Enter 与 Alt+Enter 共用这一份——Pi 空闲时 Alt+Enter ≡ Enter
/// （`interactive-mode.ts#handleFollowUp`）。两份实现迟早分叉，所以只写一份。
fn apply_action_submit(state: &mut AppState) {
    // If completion popup is showing, accept the selected item
    // instead of submitting.
    if state.ui_state.completion.is_some() {
        state.apply_completion();
        return;
    }
    let text = state.input.submit();
    if text.trim().is_empty() {
        return;
    }
    // Slash command interception
    if let Some((cmd_id, args)) = crate::commands::parse(&text) {
        use crate::commands::dispatch;
        let mut settings = crate::settings::SettingsManager::default();
        let result = dispatch(state, &mut settings, cmd_id, &args);
        if let Some(err) = result.error {
            state.push_assistant(format!("[command error] {err}"));
            state.push_divider();
            return;
        }
        match result.outcome {
            crate::commands::CommandOutcome::Output(lines) => {
                for line in lines {
                    state.push_assistant(line);
                }
                state.push_divider();
            }
            crate::commands::CommandOutcome::Quit => {
                state.run_state.mode = RunMode::Quitting;
            }
            crate::commands::CommandOutcome::PromptArgument { .. } => {
                // v1: prompt-argument flow not implemented; show fallback.
                state.push_assistant("(prompt argument — not yet wired)".to_string());
                state.push_divider();
            }
        }
    } else {
        state.push_user(text);
        state.push_divider();
    }
}

pub fn apply_action(state: &mut AppState, key: Key) {
    let action = resolve_with_user_overrides(key);
    match action {
        KeyAction::Insert(c) => {
            // v0.10.1 (M1): same reasoning as the runtime path.
            state.input.insert_char(c);
            state.refresh_completion();
        }
        KeyAction::OpenCommandPalette => {
            // Test path: same as the runtime path (open_selector:palette).
            if state.run_state.mode == RunMode::Editing {
                state.ui_state.completion = None;
                state.run_state.status = "open_selector:palette".to_string();
            }
        }
        KeyAction::CopyLastAssistant => {
            // Test path: same as the runtime path.
            copy_last_assistant(state);
        }
        KeyAction::Suspend => {
            // 挂起要动终端（离开/重进 alternate screen、回来后强制重绘一帧），
            // 那是**交互式运行循环**才有的东西：这个 dispatch 点没有终端，
            // 所以把「为什么不能挂起」说出来，而不是静默无事发生。
            #[cfg(windows)]
            {
                // Pi 明确拒绝，nini 同样拒绝并说明原因。
                state.push_notice("Suspend to background is not supported on Windows".to_string());
            }
            #[cfg(not(windows))]
            {
                state.push_notice(
                    "(suspend to background is only available in the interactive TUI)".to_string(),
                );
            }
        }
        KeyAction::OpenSearch => {
            // Test path mirrors the runtime path.
            if state.run_state.mode == RunMode::Editing
                && state.ui_state.completion.is_none()
                && state.input.text.is_empty()
            {
                state.begin_search();
            } else if state.run_state.mode == RunMode::Editing {
                state.input.insert_char('/');
                state.refresh_completion();
            }
        }
        KeyAction::OpenExternalEditor => {
            // F020: same as the runtime path — set the flag and
            // let the run loop handle the suspend/resume dance.
            state.run_state.pending_external_editor = true;
            state.run_state.status = "opening editor…".to_string();
        }
        KeyAction::PasteImage => {
            // One implementation, two dispatch sites: try the image first,
            // and when the clipboard holds no image, paste the text at the
            // cursor. See `paste_from_clipboard`.
            paste_from_clipboard(state);
        }
        KeyAction::Newline => {
            // v0.10.1 (M1): same as Insert — a multi-line prompt is being
            // composed, not submitted.
            state.input.insert_char('\n');
            state.refresh_completion();
        }
        KeyAction::Backspace => {
            // F019: search-mode backspace mutates the query, not the
            // input buffer.
            if state.ui_state.search.is_some() {
                if let Some(search) = state.ui_state.search.as_mut() {
                    search.query.pop();
                }
                let q = state
                    .ui_state
                    .search
                    .as_ref()
                    .map(|s| s.query.clone())
                    .unwrap_or_default();
                state.update_search_query(q);
                return;
            }
            state.input.backspace();
            state.refresh_completion();
        }
        KeyAction::Delete => {
            state.input.delete();
            state.refresh_completion();
        }
        KeyAction::MoveLeft => {
            // Popup navigation: if popup visible and cursor is at start,
            // arrow up should select previous item. Otherwise it's
            // standard cursor motion.
            if state.ui_state.completion.is_some() {
                if state.ui_state.completion.as_ref().unwrap().selected == 0 {
                    // wrap
                } else {
                    state.ui_state.completion.as_mut().unwrap().select_up();
                }
            } else {
                state.input.move_left();
            }
        }
        KeyAction::MoveRight => {
            if state.ui_state.completion.is_some() {
                state.ui_state.completion.as_mut().unwrap().select_down();
            } else {
                state.input.move_right();
            }
        }
        KeyAction::MoveLineStart => state.input.move_to_start(),
        KeyAction::MoveLineEnd => state.input.move_to_end(),
        KeyAction::MoveWordLeft => state.input.move_word_left(),
        KeyAction::MoveWordRight => state.input.move_word_right(),
        KeyAction::MoveUp => {
            if state.ui_state.completion.is_some() {
                state.ui_state.completion.as_mut().unwrap().select_up();
            } else {
                move_prompt_vertically(state, -1);
            }
        }
        KeyAction::MoveDown => {
            if state.ui_state.completion.is_some() {
                state.ui_state.completion.as_mut().unwrap().select_down();
            } else {
                move_prompt_vertically(state, 1);
            }
        }
        KeyAction::KillToLineStart => state.input.kill_to_line_start(),
        KeyAction::KillToLineEnd => state.input.kill_to_line_end(),
        KeyAction::KillWordBackward => state.input.kill_word_backward(),
        KeyAction::KillWordForward => state.input.kill_word_forward(),
        KeyAction::Yank => {
            if !state.input.yank() {
                state.run_state.status = "(kill ring empty)".to_string();
            }
        }
        KeyAction::YankPop => {
            if !state.input.yank_pop() {
                state.run_state.status = "(no previous yank)".to_string();
            }
        }
        KeyAction::Undo => {
            if !state.input.undo() {
                state.run_state.status = "(nothing to undo)".to_string();
            }
        }
        KeyAction::ClearInput => state.input.clear(),
        KeyAction::Submit => {
            // v0.10.1 (M1): a turn in flight no longer swallows the
            // message. Pi steers it into the running turn
            // (`interactive-mode.ts#setupEditorSubmitHandler`); the queue is
            // where nini keeps pending messages.
            if state.run_state.mode == RunMode::Running {
                if state.ui_state.completion.is_some() {
                    state.apply_completion();
                } else {
                    let text = state.input.submit();
                    if !text.trim().is_empty() {
                        queue_while_running(state, &text, QueueKind::Steer);
                    }
                }
            } else if state.run_state.mode == RunMode::Editing {
                apply_action_submit(state);
            }
        }
        KeyAction::FollowUp => {
            // v0.11 (A4)：Alt+Enter —— Pi 的 **followUp** 队列。
            //
            // Pi: `interactive-mode.ts#handleFollowUp` —— 流式中
            // `prompt(text,{streamingBehavior:"followUp"})` 进
            // `agent-session.ts#_followUpMessages`；**空闲时 Alt+Enter ≡
            // Enter**（走 `editor.onSubmit`，即一次普通提交）。
            if state.run_state.mode == RunMode::Running {
                if state.ui_state.completion.is_some() {
                    state.apply_completion();
                } else {
                    let text = state.input.submit();
                    if !text.trim().is_empty() {
                        queue_while_running(state, &text, QueueKind::FollowUp);
                    }
                }
            } else if state.run_state.mode == RunMode::Editing {
                // 空闲：与 Enter 同路（同一个 helper）。
                apply_action_submit(state);
            }
        }
        KeyAction::DequeueMessages => {
            // Alt+Up —— 把排队的消息取回输入框（Pi 的 `app.message.dequeue`）。
            // 见 `handle_key` 里的同名分支。
            dequeue_messages(state);
        }
        KeyAction::Abort => match escape_action(state) {
            EscapeAction::CloseCompletion => {
                // Cancel popup without changing input.
                state.ui_state.completion = None;
            }
            EscapeAction::EndSearch => {
                state.end_search();
                state.run_state.status = "ready".to_string();
            }
            EscapeAction::CancelQuit => {
                state.run_state.pending_quit = None;
                state.run_state.status = "ready".to_string();
            }
            EscapeAction::AbortTurn => {
                // v0.10.1: the queue returns to the editor, then the turn is
                // interrupted.
                return_queue_to_editor(state);
                // v0.11 (N5)：中止信号也要在这里触发——两个派发点
                // （`handle_key` 与 `apply_action`）做的是**同一件事**，
                // 信号是这件事的一部分。
                if let Some(sig) = state.run_state.abort_signal.as_ref() {
                    sig.trigger();
                }
                state.run_state.mode = RunMode::Editing;
                state.run_state.status = "aborted".to_string();
            }
            EscapeAction::AbortCompaction => {
                // v0.11 (A2b)：见 `handle_key` 里的同名分支。
                if let Some(sig) = state.run_state.abort_compaction_signal.as_ref() {
                    sig.trigger();
                }
                state.run_state.status = "compaction cancelled".to_string();
            }
            EscapeAction::AbortBash => {
                // v0.15 (B4a)：见 `handle_key` 里的同名分支。
                let _ = state.abort_bash_job();
            }
            EscapeAction::ExitBashMode => {
                // v0.11 (B4)：见 `handle_key` 里的同名分支。
                state.input.clear();
                state.run_state.status = "exited bash mode".to_string();
            }
            EscapeAction::ClearInput => {
                // v0.11 (B5)：见 `handle_key` 里的同名分支。
                if state.input.text.trim().is_empty() {
                    match double_escape_action(state, now_ms()) {
                        DoubleEscapeOutcome::Tree => {
                            state.push_assistant("(opening tree selector...)".to_string());
                            state.push_divider();
                        }
                        DoubleEscapeOutcome::ForkUnsupported => {
                            state.push_assistant(
                                "(nini has no message picker yet — use /fork)".to_string(),
                            );
                            state.push_divider();
                        }
                        DoubleEscapeOutcome::None => {}
                    }
                } else {
                    state.input.clear();
                }
            }
        },
        KeyAction::Quit => state.run_state.mode = RunMode::Quitting,
        KeyAction::SwitchModel | KeyAction::ShowHelp => {}
        // v0.10.2: these used to be no-ops here. See the comment on
        // `scroll_transcript` — a second dispatch point that silently
        // drops half the actions is a trap.
        KeyAction::ScrollUp => scroll_transcript(state, 1),
        KeyAction::ScrollDown => scroll_transcript(state, -1),
        KeyAction::ScrollToBottom => scroll_to_bottom(state),
        KeyAction::ScrollToTop => scroll_to_top(state),
        // v0.11: the fine-grained scroll actions, same semantics as the
        // first dispatch site above.
        KeyAction::LineUp => scroll_transcript_by_rows(state, 1),
        KeyAction::LineDown => scroll_transcript_by_rows(state, -1),
        KeyAction::HalfPageUp => {
            let step = half_page_rows(state);
            scroll_transcript_by_rows(state, step);
        }
        KeyAction::HalfPageDown => {
            let step = half_page_rows(state);
            scroll_transcript_by_rows(state, -step);
        }
        KeyAction::CycleModelNext => cycle_model(state, 1),
        KeyAction::CycleModelPrev => cycle_model(state, -1),
        KeyAction::CycleThinkingNext => cycle_thinking(state, 1),
        KeyAction::CycleThinkingPrev => cycle_thinking(state, -1),
        KeyAction::ToggleCollapse => {
            // No-op: the primary handler at the top of the loop already
            // performed the toggle. This branch exists so the second
            // key-dispatch site (for event-bus integration) is exhaustive.
        }
        KeyAction::AcceptCompletionOrInsertTab => {}
        // 会话选择器的动作只在浮层里解析（它有自己的键位表）。
        KeyAction::ToggleSessionScope
        | KeyAction::ToggleSessionSort
        | KeyAction::ToggleSessionNamedFilter
        | KeyAction::ToggleSessionPath
        | KeyAction::RenameSession
        | KeyAction::DeleteSession
        | KeyAction::DeleteSessionNoninvasive => {}
        KeyAction::Noop => {}
    }
}

// Suppress unused warning for the dropped-join-handle field.
#[allow(dead_code)]
fn _typecheck_handle_is_used() {
    let _ = std::mem::size_of::<JoinHandle<()>>();
}

/// Queue a message submitted while a turn is in flight.
///
/// v0.10.1 (M1). Pi: `await this.session.prompt(text, { streamingBehavior:
/// "steer" })` followed by `updatePendingMessagesDisplay()`
/// (`interactive-mode.ts#setupEditorSubmitHandler` and
/// `agent-session.ts#steer`) — the message goes to the running turn, and the
/// user is told it is pending.
///
/// v0.11 (A4)：Pi 有**两个**队列，Enter 与 Alt+Enter 各进一个：
///
/// * `QueueKind::Steer` —— `agent-session.ts#_steeringMessages`
///   （`prompt(text,{streamingBehavior:"steer"})`）：插进**当前这一轮**。
/// * `QueueKind::FollowUp` —— `agent-session.ts#_followUpMessages`
///   （`prompt(text,{streamingBehavior:"followUp"})`）：等**这一轮结束**。
///
/// Pi 把两者**分列显示**（"Steering:" / "Follow-up:"，
/// `interactive-mode.ts#updatePendingMessagesDisplay`），所以 nini 的状态行
/// 也说清楚是哪一个队列。
///
/// The transcript line is the "pending" display. It is pushed as a user
/// message so the agent sees it in context, exactly like the compaction
/// queue does today.
/// Put an already-shown message back into its queue, **without** showing
/// it a second time.
///
/// v0.11 (A4 审查发现)：自动投递撞上「agent 还活着」时，消息必须回到
/// 队列（否则它就消失了），但它在**排队时已经上屏过**——再上屏一次，
/// 用户会看到自己那句话出现两遍。
///
/// 与 [`queue_while_running`] 的差别只有这一点：那个函数是「新消息进来，
/// 顺便上屏」，这个是「消息回来，它已经在了」。
pub fn requeue_shown_message(state: &mut AppState, text: &str, kind: QueueKind) {
    match kind {
        QueueKind::Steer => state
            .run_state
            .pending_steer_messages
            .push(text.to_string()),
        QueueKind::FollowUp => state
            .run_state
            .pending_followup_messages
            .push(text.to_string()),
    }
}

pub fn queue_while_running(state: &mut AppState, text: &str, kind: QueueKind) {
    let n = match kind {
        QueueKind::Steer => {
            state
                .run_state
                .pending_steer_messages
                .push(text.to_string());
            state.run_state.pending_steer_messages.len()
        }
        QueueKind::FollowUp => {
            state
                .run_state
                .pending_followup_messages
                .push(text.to_string());
            state.run_state.pending_followup_messages.len()
        }
    };
    // The transcript gets the message verbatim. An earlier version appended
    // "(queued: N pending…)" to it, and `push_user` writes the same string
    // to the session — so the model would have been handed the marker as
    // part of the user's own words, once through the session and again
    // through steering. The pending count belongs in the status line.
    //
    // v0.10.8 (P2/A1): `push_user_queued`, not `push_user`. `push_user`
    // writes to the session **as well as** the transcript, and the queue
    // is flushed into the session again when the message is finally
    // delivered — so the same user message landed in the session twice and
    // the model saw it twice (review finding, 2026-10-23). The session
    // write belongs to the delivery, not to the queueing.
    state.push_user_queued(text);
    state.push_divider();
    state.run_state.status = format!("queued ({}): {n} pending", kind.label());
    state.mark_scroll_activity();
}

/// Take the **steer** queue and turn it into provider messages.
///
/// Pi: `agent-session.ts#_steeringMessages` —— 用户在流式期间输入的消息，
/// 在**下一次模型调用之前**插进当前这一轮
/// （`interactive-mode.ts#setupEditorSubmitHandler` → `prompt(text,
/// {streamingBehavior:"steer"})`）。
///
/// The session write is part of the **delivery**, not of the queueing:
/// `deliver_queued_user` writes the session and **not** the transcript
/// (the transcript already showed the message when it was queued), so the
/// user does not see their own sentence twice.
///
/// Before v0.11 the steering hook took the queue and converted it to
/// messages **without any session write** — the message the agent acted on
/// never made it into the session file (an existing defect).
pub fn take_steer_messages(state: &mut AppState) -> Vec<nini_core::provider::Message> {
    take_queue_messages(state, QueueKind::Steer)
}

/// Take the **followUp** queue and turn it into provider messages.
///
/// Pi: `agent-session.ts#_followUpMessages` —— 用户用 Alt+Enter 提交的消息，
/// 等 agent **本该停下时**才被取走，在**同一个 run 内**续跑
/// （`interactive-mode.ts#handleFollowUp` → `prompt(text,
/// {streamingBehavior:"followUp"})`；`agent-loop.ts#runAgentLoop` 取它）。
///
/// Session semantics are the same as the steer queue's: the write happens on
/// delivery (`deliver_queued_user`), not on queueing.
pub fn take_followup_messages(state: &mut AppState) -> Vec<nini_core::provider::Message> {
    take_queue_messages(state, QueueKind::FollowUp)
}

/// Drain one queue into provider messages, writing the session on the way.
///
/// `deliver_queued_user` writes the **session** and not the transcript, so a
/// queued message is shown to the user once (at queue time) and reaches the
/// model once (at delivery time).
fn take_queue_messages(state: &mut AppState, kind: QueueKind) -> Vec<nini_core::provider::Message> {
    let queued = match kind {
        QueueKind::Steer => std::mem::take(&mut state.run_state.pending_steer_messages),
        QueueKind::FollowUp => std::mem::take(&mut state.run_state.pending_followup_messages),
    };
    queued
        .into_iter()
        .map(|text| {
            state.deliver_queued_user(text.clone());
            nini_core::provider::Message {
                role: nini_core::provider::Role::User,
                content: vec![nini_core::provider::ContentBlock::Text { text }],
                timestamp: chrono::Utc::now().timestamp_millis(),
            }
        })
        .collect()
}

/// Hand the queue back to the editor, then abort.
///
/// Pi: `restoreQueuedMessagesToEditor({ abort: true })`
/// (`interactive-mode.ts#restoreQueuedMessagesToEditor`) — queues are
/// drained, merged with whatever is in the editor, and put back so nothing
/// the user typed is lost when a turn is interrupted.
///
/// v0.11 (A4)：Pi 一次清**两个**队列（`agent-session.ts#clearQueue`，
/// `interactive-mode.ts#clearAllQueues`），并且顺序是 **steering 在前、
/// followUp 在后**（`[...steering, ...followUp]`），用 `"\n\n"` 连接。
pub fn return_queue_to_editor(state: &mut AppState) -> usize {
    let steering = std::mem::take(&mut state.run_state.pending_steer_messages);
    let followup = std::mem::take(&mut state.run_state.pending_followup_messages);
    let count = steering.len() + followup.len();
    if count == 0 {
        return 0;
    }
    let queued_text = steering
        .iter()
        .chain(followup.iter())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n\n");
    let combined = [queued_text, state.input.text.clone()]
        .into_iter()
        .filter(|t| !t.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    state.input.text = combined;
    // Caret at the end, which is where a restored queue is useful: the user
    // edits what comes back.
    state.input.cursor = state.input.text.len();
    state.refresh_completion();
    count
}

/// 把排队的消息取回输入框（Pi 的 `app.message.dequeue`）。
///
/// Pi: `interactive-mode.ts#handleDequeue` → `restoreQueuedMessagesToEditor()`
/// —— **不带** `{ abort: true }`。那个参数是 **Esc 中断回合**时用的
/// （取回之后顺带 `agent.abort()`）；`app.message.dequeue` 只取回，
/// **不**中止当前回合。
///
/// 语义与 Pi 逐字一致（`interactive-mode.ts#restoreQueuedMessagesToEditor`）：
/// * **两个**队列都取（steer 在前、followUp 在后），用空行（`"\n\n"`）连接；
/// * 接在输入框里**已有**的文字**前面**，两段里空白的部分被丢掉；
/// * 队列取空（否则消息会被投递两次）。
///
/// 成功与失败都要给用户看一句话（Pi 的 `showStatus`）：nini 的对应物是
/// 转录里的一行提示（Pi 的 `showStatus` 也是往聊天区加一行 dim 文字）
/// **加上**状态栏——状态栏会被下一次事件覆盖，转录那一行不会。
pub fn dequeue_messages(state: &mut AppState) -> usize {
    let restored = return_queue_to_editor(state);
    let message = if restored == 0 {
        "No queued messages to restore".to_string()
    } else {
        format!(
            "Restored {restored} queued message{} to editor",
            if restored > 1 { "s" } else { "" }
        )
    };
    state.push_notice(message.clone());
    state.run_state.status = message;
    restored
}

/// The one cache of user keybinding overrides.
///
/// v0.11 (B3 修复)：此前 `resolve_with_user_overrides()` 与
/// `reload_user_overrides()` **各自**有一个 `static OVERRIDES`——两份
/// 互不相干的缓存。于是 `/reload` 把自己读到的那份写进缓存 A，而按键解析
/// 读的是缓存 B：**键位从头到尾没有变过**。而 `/reload` 的输出会说
/// 「N user override(s) in effect」——一句关于它并没有做到的事的话。
///
/// 现在**只有一份缓存**，读写都走它。
fn user_overrides_cache() -> &'static std::sync::RwLock<Vec<(KeyAction, Key)>> {
    use std::sync::OnceLock;
    static OVERRIDES: OnceLock<std::sync::RwLock<Vec<(KeyAction, Key)>>> = OnceLock::new();
    OVERRIDES
        .get_or_init(|| std::sync::RwLock::new(crate::keybindings_manager::load_user_overrides()))
}

/// Resolve a key against the built-in keymap plus any user overrides
/// from `~/.nini/agent/keybindings.json`.
///
/// The overrides are cached — but the cache is **reloadable** since
/// v0.11 (B3): Pi's `/reload` re-reads the keybindings
/// (`interactive-mode.ts#handleReloadCommand` → `keybindings.reload()`),
/// and a cache that can never be refreshed makes that impossible.
pub fn resolve_with_user_overrides(key: Key) -> KeyAction {
    // User overrides take priority over built-ins.
    let snapshot: Vec<(KeyAction, Key)> = user_overrides_cache()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    for (action, k) in snapshot {
        if k == key {
            return action;
        }
    }
    resolve(&crate::keys::default_keymap(), key)
}

/// Re-read the user's keybindings file and replace the cached overrides.
///
/// Returns the number of overrides now in effect. v0.11 (B3): Pi's
/// `/reload` re-reads the keybindings, and a `/reload` that cannot
/// change them is a `/reload` that lies about its scope.
pub fn reload_user_overrides() -> usize {
    let fresh = crate::keybindings_manager::load_user_overrides();
    let mut guard = user_overrides_cache()
        .write()
        .unwrap_or_else(|e| e.into_inner());
    *guard = fresh.clone();
    fresh.len()
}

#[cfg(test)]
mod mouse_selection_tests {
    // 不变量声明（链③）：复制/粘贴反馈的断言必须与真实剪贴板是否可达无关 ——
    // 两个通道都强制失败时，反馈必须如实报失败（不得声称复制成功）。
    // 由 `20ef77d`（原生剪贴板失败缝 + osc52 失败，两个通道都强制失败，
    // 保证反馈路径确定可控）确定化；变异验证留痕见 docs/invariant-verification.md。
    // invariant: 20ef77d5156b4b1212d1d973b85039ec18409ea8 —— 复制/粘贴反馈的断言必须与真实剪贴板是否可达无关（两个通道都强制失败时如实报失败）；
    // 由 `20ef77d` 的原生剪贴板失败缝 + osc52 失败确定化，变异验证留痕见 docs/invariant-verification.md。
    use super::*;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    /// A state with the given published screen rows and a transcript
    /// viewport that covers them.
    fn state_with_rows(rows: &[&str]) -> AppState {
        let mut state = AppState::new("test-model");
        {
            let mut published = state.screen_text_rows.lock().unwrap();
            published.clear();
            published.extend(rows.iter().map(|r| r.to_string()));
        }
        *state.transcript_viewport.lock().unwrap() = crate::scrollbar::Viewport {
            x: 0,
            y: 0,
            width: 80,
            height: 24,
            content_height: rows.len(),
            viewport_height: 24,
        };
        state
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn press(column: u16, row: u16) -> MouseEvent {
        mouse(MouseEventKind::Down(MouseButton::Left), column, row)
    }

    fn drag(column: u16, row: u16) -> MouseEvent {
        mouse(MouseEventKind::Drag(MouseButton::Left), column, row)
    }

    fn release(column: u16, row: u16) -> MouseEvent {
        mouse(MouseEventKind::Up(MouseButton::Left), column, row)
    }

    /// The selected text of the current selection.
    fn selected_text(state: &AppState) -> String {
        let Some(sel) = state.ui_state.selection.clone() else {
            return String::new();
        };
        let rows = state.screen_text_rows.lock().unwrap().clone();
        crate::selection::selection_text(&rows, &sel)
    }

    #[test]
    fn a_click_selects_the_character_under_the_pointer() {
        let shared = shared_state(state_with_rows(&["hello world"]));
        handle_mouse(press(2, 0), &shared);
        let state = lock_state(&shared);
        let sel = state
            .ui_state
            .selection
            .clone()
            .expect("a press starts a selection");
        assert_eq!(sel.anchor.col, 2);
        assert_eq!(
            sel.focus.col, 3,
            "a character selection covers one character"
        );
        assert_eq!(selected_text(&state), "l");
    }

    #[test]
    fn a_drag_selects_everything_between_the_two_points() {
        let shared = shared_state(state_with_rows(&["hello world"]));
        handle_mouse(press(2, 0), &shared);
        handle_mouse(drag(7, 0), &shared);
        handle_mouse(release(7, 0), &shared);
        let state = lock_state(&shared);
        assert_eq!(selected_text(&state), "llo wo");
        assert!(
            !state.ui_state.selection_dragged,
            "the release ends the drag"
        );
    }

    #[test]
    fn a_drag_upwards_selects_the_same_text() {
        let shared = shared_state(state_with_rows(&["hello world"]));
        handle_mouse(press(7, 0), &shared);
        handle_mouse(drag(2, 0), &shared);
        handle_mouse(release(2, 0), &shared);
        let state = lock_state(&shared);
        assert_eq!(selected_text(&state), "llo wo");
    }

    #[test]
    fn a_double_click_selects_the_word() {
        let shared = shared_state(state_with_rows(&["hello world"]));
        handle_mouse(press(2, 0), &shared);
        handle_mouse(release(2, 0), &shared);
        // The second press within the double-click window, on the same word.
        handle_mouse(press(3, 0), &shared);
        handle_mouse(release(3, 0), &shared);
        let state = lock_state(&shared);
        assert_eq!(
            state.ui_state.selection_granularity,
            crate::selection::SelectionGranularity::Word
        );
        assert_eq!(selected_text(&state), "hello");
    }

    #[test]
    fn a_triple_click_selects_the_line() {
        let shared = shared_state(state_with_rows(&["hello world"]));
        handle_mouse(press(2, 0), &shared);
        handle_mouse(release(2, 0), &shared);
        handle_mouse(press(3, 0), &shared);
        handle_mouse(release(3, 0), &shared);
        handle_mouse(press(4, 0), &shared);
        handle_mouse(release(4, 0), &shared);
        let state = lock_state(&shared);
        assert_eq!(
            state.ui_state.selection_granularity,
            crate::selection::SelectionGranularity::Line
        );
        assert_eq!(selected_text(&state), "hello world");
    }

    #[test]
    fn a_press_on_the_scrollbar_column_does_not_select() {
        // A scrollbar only exists when the content is taller than the
        // viewport, so the transcript needs more rows than fit.
        let mut state = state_with_rows(&["hello world"]);
        {
            let mut vp = state.transcript_viewport.lock().unwrap();
            vp.content_height = 100;
            vp.viewport_height = 24;
        }
        let shared = shared_state(state);
        handle_mouse(press(79, 0), &shared);
        let state = lock_state(&shared);
        assert!(
            state.ui_state.selection.is_none(),
            "the scrollbar column belongs to the scrollbar"
        );
        assert!(
            state.ui_state.scrollbar_drag.is_some(),
            "the press started a scrollbar drag instead"
        );
    }

    #[test]
    fn the_selection_is_copied_on_release() {
        // The override makes the native copy succeed without a system
        // clipboard — the path whose feedback can be verified.
        set_clipboard_override(Some(String::new()));
        crate::osc52::set_fail_for_tests(true);
        let shared = shared_state(state_with_rows(&["hello world"]));
        handle_mouse(press(2, 0), &shared);
        handle_mouse(drag(7, 0), &shared);
        handle_mouse(release(7, 0), &shared);
        let state = lock_state(&shared);
        assert!(
            state.run_state.status.contains("copied"),
            "the release reports the copy: {}",
            state.run_state.status
        );
        assert!(
            !state.run_state.status.contains("OSC 52"),
            "a verified copy does not need the OSC 52 fallback: {}",
            state.run_state.status
        );
        set_clipboard_override(None);
        crate::osc52::set_fail_for_tests(false);
    }

    #[test]
    fn a_successful_copy_does_not_add_a_transcript_line() {
        // A copy happens on every click. A transcript line per click buried
        // the conversation in "Copied N bytes" noise, so the success feedback
        // is the status bar only.
        set_clipboard_override(Some(String::new()));
        crate::osc52::set_fail_for_tests(true);
        let shared = shared_state(state_with_rows(&["hello world"]));
        let before = {
            let state = lock_state(&shared);
            state.transcript_state.lines.len()
        };
        handle_mouse(press(2, 0), &shared);
        handle_mouse(drag(7, 0), &shared);
        handle_mouse(release(7, 0), &shared);
        let state = lock_state(&shared);
        assert_eq!(
            state.transcript_state.lines.len(),
            before,
            "a successful copy must not push a line into the transcript"
        );
        assert!(
            state.run_state.status.contains("copied"),
            "the status bar still reports it: {}",
            state.run_state.status
        );
        set_clipboard_override(None);
        crate::osc52::set_fail_for_tests(false);
    }

    #[test]
    fn a_failed_copy_leaves_a_line_in_the_transcript() {
        // The exception: a failure is rare, and a failure nobody sees is a
        // failure nobody acts on.
        // Both channels forced to fail so the path is deterministic on a
        // host that has a real clipboard.
        set_clipboard_override(None);
        set_native_clipboard_fail_for_tests(true);
        crate::osc52::set_fail_for_tests(true);
        let shared = shared_state(state_with_rows(&["hello world"]));
        let before = {
            let state = lock_state(&shared);
            state.transcript_state.lines.len()
        };
        handle_mouse(press(2, 0), &shared);
        handle_mouse(drag(7, 0), &shared);
        handle_mouse(release(7, 0), &shared);
        let state = lock_state(&shared);
        assert!(
            state.transcript_state.lines.len() > before,
            "a failed copy must leave a visible line in the transcript"
        );
        assert!(
            state.run_state.status.contains("copy failed"),
            "and it says so in the status bar: {}",
            state.run_state.status
        );
        crate::osc52::set_fail_for_tests(false);
        set_native_clipboard_fail_for_tests(false);
    }

    #[test]
    fn a_copy_that_cannot_be_verified_says_so() {
        // Neither channel works: the feedback must not claim a copy.
        set_clipboard_override(None);
        set_native_clipboard_fail_for_tests(true);
        crate::osc52::set_fail_for_tests(true);
        let shared = shared_state(state_with_rows(&["hello world"]));
        handle_mouse(press(2, 0), &shared);
        handle_mouse(drag(7, 0), &shared);
        handle_mouse(release(7, 0), &shared);
        let state = lock_state(&shared);
        assert!(
            state.run_state.status.contains("copy failed"),
            "an unverifiable copy is reported as a failure: {}",
            state.run_state.status
        );
        crate::osc52::set_fail_for_tests(false);
        set_native_clipboard_fail_for_tests(false);
    }

    #[test]
    fn a_right_click_pastes_into_the_prompt() {
        set_clipboard_override(Some("pasted text".to_string()));
        let shared = shared_state(state_with_rows(&["hello world"]));
        handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Right), 2, 0),
            &shared,
        );
        let state = lock_state(&shared);
        assert_eq!(state.input.text, "pasted text");
        set_clipboard_override(None);
    }

    #[test]
    fn the_click_count_cycles_through_one_two_three() {
        let shared = shared_state(state_with_rows(&["hello world"]));
        // Three presses on the same word inside the window: character, word, line.
        for expected in [
            crate::selection::SelectionGranularity::Character,
            crate::selection::SelectionGranularity::Word,
            crate::selection::SelectionGranularity::Line,
        ] {
            handle_mouse(press(2, 0), &shared);
            handle_mouse(release(2, 0), &shared);
            let state = lock_state(&shared);
            assert_eq!(
                state.ui_state.selection_granularity, expected,
                "the click count must cycle character -> word -> line"
            );
        }
        // A fourth press starts over (Pi: `(previous.count % 3) + 1`).
        handle_mouse(press(2, 0), &shared);
        handle_mouse(release(2, 0), &shared);
        let state = lock_state(&shared);
        assert_eq!(
            state.ui_state.selection_granularity,
            crate::selection::SelectionGranularity::Character,
            "the fourth click starts the cycle over"
        );
    }

    #[test]
    fn a_click_outside_the_double_click_window_starts_over() {
        let shared = shared_state(state_with_rows(&["hello world"]));
        handle_mouse(press(2, 0), &shared);
        handle_mouse(release(2, 0), &shared);
        // The second press is on a *different* word: Pi's rule only grows the
        // count for the same word.
        handle_mouse(press(8, 0), &shared);
        handle_mouse(release(8, 0), &shared);
        let state = lock_state(&shared);
        assert_eq!(
            state.ui_state.selection_granularity,
            crate::selection::SelectionGranularity::Character,
            "a press on another word is a fresh single click"
        );
    }

    #[test]
    fn the_edge_auto_scroll_moves_the_selection_with_the_window() {
        let mut state = state_with_rows(&["hello world", "second row", "third row"]);
        // A transcript taller than the viewport, so the window can move.
        Arc::make_mut(&mut state.transcript_state).lines.extend(
            (0..10).map(|i| crate::state::TranscriptLine::AssistantText(format!("line {i}"))),
        );
        {
            let mut vp = state.transcript_viewport.lock().unwrap();
            vp.content_height = 100;
            vp.viewport_height = 24;
        }
        // Scrolled up, so scrolling down has somewhere to go.
        {
            let ts = Arc::make_mut(&mut state.transcript_state);
            ts.scroll_offset = 5;
            ts.autoscroll = false;
        }
        let shared = shared_state(state);
        // Press on the third visible row, then drag to the bottom edge: the
        // auto-scroll direction points down.
        handle_mouse(press(2, 2), &shared);
        handle_mouse(drag(2, 23), &shared);
        {
            let state = lock_state(&shared);
            assert_eq!(
                state.ui_state.selection_auto_scroll_dir, 1,
                "the pointer on the bottom edge scrolls down"
            );
        }
        let before = {
            let state = lock_state(&shared);
            state.ui_state.selection.as_ref().unwrap().anchor.row
        };
        // One auto-scroll tick.
        {
            let mut state = lock_state(&shared);
            assert!(auto_scroll_step(&mut state), "the tick scrolls");
        }
        let after = {
            let state = lock_state(&shared);
            state.ui_state.selection.as_ref().unwrap().anchor.row
        };
        assert_eq!(
            after,
            before.saturating_sub(1),
            "scrolling toward newer content moves the selection's rows with it"
        );
    }

    #[test]
    fn a_copy_that_falls_back_to_osc52_says_the_terminal_may_not_keep_it() {
        // No native clipboard (headless CI) and OSC 52 available: the copy
        // is *unverified*, and the feedback has to say so. The native seam
        // forces the fallback on a host that has a real clipboard.
        set_clipboard_override(None);
        set_native_clipboard_fail_for_tests(true);
        crate::osc52::set_fail_for_tests(false);
        let shared = shared_state(state_with_rows(&["hello world"]));
        handle_mouse(press(2, 0), &shared);
        handle_mouse(drag(7, 0), &shared);
        handle_mouse(release(7, 0), &shared);
        let state = lock_state(&shared);
        assert!(
            state.run_state.status.contains("OSC 52"),
            "the OSC 52 fallback is named in the feedback: {}",
            state.run_state.status
        );
        set_clipboard_override(None);
        set_native_clipboard_fail_for_tests(false);
    }

    #[test]
    fn a_user_scroll_clears_the_selection() {
        let mut state = state_with_rows(&["hello world"]);
        // Lines for the scroll to move over.
        Arc::make_mut(&mut state.transcript_state).lines.extend(
            (0..10).map(|i| crate::state::TranscriptLine::AssistantText(format!("line {i}"))),
        );
        let shared = shared_state(state);
        handle_mouse(press(2, 0), &shared);
        {
            let state = lock_state(&shared);
            assert!(state.ui_state.selection.is_some());
        }
        handle_mouse(mouse(MouseEventKind::ScrollUp, 0, 0), &shared);
        let state = lock_state(&shared);
        assert!(
            state.ui_state.selection.is_none(),
            "the selection lives in screen-row space: scrolling invalidates it"
        );
    }
}

// ---------------------------------------------------------------------------
// v0.11: fine-grained keyboard scrolling.
//
// Pi ships `tui.altScreen.lineUp` / `lineDown` / `halfPageUp` /
// `halfPageDown` (`references/pi-0.85.1/src/tui/keybindings.ts:168-183`)
// with **no default key**; nini binds them on purpose (the deviation is
// registered in `keys.rs` and in the implementation report). What these
// tests pin down is the *behaviour* of the four actions:
//
//   - one line = exactly one rendered row;
//   - half a page = half of `page_rows` (Pi's `max(1, floor(h / 2))`);
//   - the existing page scroll still moves a whole page.
//
// The unit is the **rendered row**, the same unit Pi scrolls in
// (`references/pi-0.85.1/src/tui/tui-alt-screen.ts:488-490`) and the same
// unit `scroll_offset` counts. The page scroll keeps Pi's four-row overlap
// (`PAGE_SCROLL_OVERLAP`, `tui-alt-screen.ts:74`), so a page moves
// `page_rows - 4` rows.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod fine_scroll_tests {
    use crate::keys::{Key, KeyCode, KeyModifiers};
    use crate::state::AppState;
    use std::sync::atomic::Ordering;

    /// A state with `count` transcript lines and a published page size.
    ///
    /// The page size is published in **rendered rows** — the field is
    /// `page_rows` since the `page_lines` → `page_rows` rename in
    /// `state.rs`; only the storage name changed, not the assertions.
    fn state_with_lines(count: usize, page_rows: usize) -> AppState {
        let mut state = AppState::new("test-model");
        for i in 0..count {
            state.push_user(format!("line {i}"));
        }
        state.page_rows.store(page_rows, Ordering::Relaxed);
        state
    }

    fn offset(state: &AppState) -> usize {
        state.transcript_state.scroll_offset
    }

    fn shift(code: KeyCode) -> Key {
        Key::new(code, KeyModifiers::SHIFT)
    }

    fn alt(code: KeyCode) -> Key {
        Key::new(code, KeyModifiers::ALT)
    }

    #[test]
    fn one_line_scroll_moves_exactly_one_transcript_line() {
        let mut state = state_with_lines(20, 10);
        super::apply_action(&mut state, shift(KeyCode::Up));
        assert_eq!(offset(&state), 1, "one line up is one rendered row");
        super::apply_action(&mut state, shift(KeyCode::Up));
        assert_eq!(offset(&state), 2);
        super::apply_action(&mut state, shift(KeyCode::Down));
        assert_eq!(offset(&state), 1, "one line down is one rendered row");
    }

    #[test]
    fn a_half_page_scroll_moves_half_a_page() {
        let mut state = state_with_lines(40, 10);
        super::apply_action(&mut state, alt(KeyCode::PageUp));
        assert_eq!(offset(&state), 5, "half of a ten-line page");
        super::apply_action(&mut state, alt(KeyCode::PageDown));
        assert_eq!(offset(&state), 0);
    }

    #[test]
    fn the_page_scroll_still_moves_a_whole_page() {
        let mut state = state_with_lines(40, 10);
        super::apply_action(&mut state, Key::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(
            offset(&state),
            6,
            "a page moves `page_rows - PAGE_SCROLL_OVERLAP` rows — the old \
             expectation (10, a whole page) pinned the pre-row-unit \
             semantics; Pi keeps a four-row overlap between pages \
             (`PAGE_SCROLL_OVERLAP`, tui-alt-screen.ts:74)"
        );
    }

    #[test]
    fn the_fine_scroll_clamps_at_both_ends() {
        let mut state = state_with_lines(5, 10);
        // Down at the bottom stays at the bottom.
        super::apply_action(&mut state, shift(KeyCode::Down));
        assert_eq!(offset(&state), 0);
        // Up past the top clamps to the oldest line.
        for _ in 0..20 {
            super::apply_action(&mut state, shift(KeyCode::Up));
        }
        assert_eq!(offset(&state), 4, "clamped to the last line");
    }

    #[test]
    fn the_fine_scroll_turns_autoscroll_off_and_back_on() {
        let mut state = state_with_lines(20, 10);
        assert!(state.transcript_state.autoscroll);
        super::apply_action(&mut state, shift(KeyCode::Up));
        assert!(
            !state.transcript_state.autoscroll,
            "a scrolled-away transcript is not the live tail"
        );
        super::apply_action(&mut state, shift(KeyCode::Down));
        assert!(
            state.transcript_state.autoscroll,
            "back at the bottom, the tail follows again"
        );
    }

    /// Pi's `Math.max(1, …)` guard: a one-line page has no half, and a
    /// half of zero would make the key do nothing at all.
    #[test]
    fn a_half_page_of_a_one_line_page_is_still_one_line() {
        let mut state = state_with_lines(20, 1);
        super::apply_action(&mut state, alt(KeyCode::PageUp));
        assert_eq!(offset(&state), 1, "never a dead key");
    }
}

// ---------------------------------------------------------------------------
// `/settings` 的链式子选择器。
//
// `/settings` 以前是惰性的：选一个分类什么都不会发生。这几条钉住"选一个
// 分类 → 打开对应的子选择器"这条接线 —— 它是 `/settings` 从"看着做完的"
// 变成"能用的"的那一步。
// ---------------------------------------------------------------------------

#[cfg(test)]
mod settings_chain_tests {
    use super::*;
    use crate::selector::SelectorState;
    use crate::selectors::model::ModelSelector;
    use crate::selectors::settings::SettingsSelector;
    use crate::selectors::theme::ThemeSelector;
    use crate::selectors::thinking::ThinkingSelector;
    use crate::settings::SettingsManager;

    /// 一个 `/settings` 选择器，光标停在第 `row` 行，并且**已经选了**它。
    fn settings_picked(row: usize) -> Box<dyn SelectorState + Send> {
        let mut sel: Box<dyn SelectorState + Send> =
            Box::new(SettingsSelector::new(SettingsManager::default()));
        sel.state_set_selected(row);
        sel.state_on_select();
        sel
    }

    /// 选 model → 接上的是模型选择器。
    #[test]
    fn picking_model_opens_the_model_selector() {
        let shared = shared_state(AppState::new("test-model"));
        let mut sel = settings_picked(0);
        let mut chained = chained_selector(&mut sel, &shared).expect("model 没有接上子选择器");
        assert!(
            chained
                .as_any_mut()
                .downcast_mut::<ModelSelector>()
                .is_some(),
            "接上的不是模型选择器"
        );
    }

    /// 选 theme → 接上的是主题选择器。
    #[test]
    fn picking_theme_opens_the_theme_selector() {
        let shared = shared_state(AppState::new("test-model"));
        let mut sel = settings_picked(1);
        let mut chained = chained_selector(&mut sel, &shared).expect("theme 没有接上子选择器");
        assert!(
            chained
                .as_any_mut()
                .downcast_mut::<ThemeSelector>()
                .is_some(),
            "接上的不是主题选择器"
        );
    }

    /// 选 thinking → 接上的是思考档位选择器。
    #[test]
    fn picking_thinking_opens_the_thinking_selector() {
        let shared = shared_state(AppState::new("test-model"));
        let mut sel = settings_picked(2);
        let mut chained = chained_selector(&mut sel, &shared).expect("thinking 没有接上子选择器");
        assert!(
            chained
                .as_any_mut()
                .downcast_mut::<ThinkingSelector>()
                .is_some(),
            "接上的不是思考档位选择器"
        );
    }

    /// 只读行（存活阈值）没有子选择器 —— 那条路走的是 notice。
    #[test]
    fn the_read_only_row_opens_no_sub_selector() {
        let shared = shared_state(AppState::new("test-model"));
        let mut sel = settings_picked(3);
        assert!(
            chained_selector(&mut sel, &shared).is_none(),
            "只读行不该接上子选择器"
        );
        assert!(crate::selectors::settings::read_only_notice("liveness").is_some());
    }

    /// 取消（Esc）时 `result` 是 None —— 不能因为光标停在某一行就替用户
    /// 打开一个选择器。
    #[test]
    fn cancelling_opens_no_sub_selector() {
        let shared = shared_state(AppState::new("test-model"));
        let mut sel: Box<dyn SelectorState + Send> =
            Box::new(SettingsSelector::new(SettingsManager::default()));
        sel.state_set_selected(0);
        assert!(
            chained_selector(&mut sel, &shared).is_none(),
            "取消却打开了一个选择器"
        );
    }
}
