//! Agent support types: phases, events, errors, abort handles,
//! retry settings, compaction hook/result, run config. These types
//! are the type surface of the agent loop; the `Agent` type and its
//! `run` loop live in the module root (`crate::agent::agent.rs`) and
//! re-export them so existing call sites keep resolving the same
//! paths (`crate::agent::AgentPhase`, `crate::agent::RunConfig`, …).

use crate::provider::{Message, ProviderError, Usage};
use crate::tool::{ToolContext, ToolError, ToolOutput};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::Notify;
// Public constants the `Agent` impl and other crates reference by bare name.
use crate::agent::DEFAULT_RETRY_BASE_MS;

/// Turn cap for one `Agent::run`. `0` means **no cap**.
///
/// v0.11.4 (P0/Pi parity): this used to be 50. Pi 0.85.1 has **no** turn
/// limit at all — `references/pi-0.85.1/src/loop/agent-loop.ts` runs one
/// `loop` with no counter, and nothing under `references/pi-0.85.1/src/`
/// counts turns (`maxIterations` / `max_turns` / `turnCount`: zero hits).
///
/// The 50-turn ceiling was therefore a ceiling Pi does not have, and it
/// bit in the worst possible place: a 60-step task died with `too many
/// tool iterations (50)` **before delivering anything**, while Pi
/// finished the same task. A stop that lands between "still working" and
/// "done" is not a safety net, it is a truncation.
///
/// The default is now "no cap" (Pi semantics). A user who wants a
/// ceiling sets `max_iterations` — `--max-iterations N` or
/// `maxIterations` in `settings.json`.
pub const MAX_TOOL_ITERATIONS: usize = 0;

/// Backstop for an uncapped run: turns after which the agent gives up
/// even when the user asked for no cap.
///
/// nini-only; Pi has no equivalent — there, a model that keeps calling
/// the same tool burns tokens until the user presses Esc. Without *some*
/// bound, "no cap" would mean "no bound, ever", which is not what a
/// default should promise. 72 小时不间断工作（v0.17）要求这个兜底在 72
/// 小时内不触发：约 13 秒/轮，72 小时 ≈ 20_000 轮，所以这里取 20_000；
/// 用户显式设了 `max_iterations` 时不受此值影响。10_000 轮（≈14.4 小时）
/// 在 72 小时连续工作里仍会触发，必须至少覆盖整个工作日。
pub const RUNAWAY_TURN_BACKSTOP: usize = 20_000;

/// 连续长度截断的容忍上限（v0.17）。
///
/// 截断是模型侧失败（输出上限），不是 nini 的失败。nini 的职责是
/// **把这一轮接住并继续**，而不是把任务扔回给用户。上限的作用是
/// 兜住「模型每次都截断」这种真正的死局：超过它就结束运行并汇报，
/// 而不是永远烧输出预算。
pub const MAX_CONSECUTIVE_TRUNCATIONS: usize = 5;

/// Agent event emitted to consumers (UI, logs, etc.).
/// Phase indicator surfaced to the UI / extension host. Mirrors the five
/// states used by Pi's `StatusIndicator` component (see
/// `dist/modes/interactive/components/status-indicator.js`):
/// Idle / Working / Compacting / Retrying / BranchSummary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum AgentPhase {
    /// Ready for input; no active run.
    Idle,
    /// Streaming an LLM response or running tool calls.
    Working,
    /// Compacting context. Carries the trigger reason ("manual",
    /// "overflow") and an optional 0..=100 progress estimate.
    Compacting {
        reason: String,
        progress: Option<u8>,
    },
    /// Retrying after a transient failure. Carries the attempt index
    /// (0 = first attempt, 1 = first retry, …).
    Retrying { attempt: u32 },
    /// Generating a branch summary.
    BranchSummary,
}

impl AgentPhase {
    /// **稳定的机器标签**（v0.10.8 / A2，review finding）。
    ///
    /// TUI 需要知道「现在是不是在压缩」，而 `Display` 是**给人看的**：
    /// 它的格式一变（`compacting:overflow` → 别的写法），靠
    /// `starts_with("compacting")` 判断的地方就会**静默失效**——没有测试会红，
    /// 而 TUI 会以为没在压缩。
    ///
    /// 所以：标签单独给一份，与 Display **解耦**。
    pub fn tag(&self) -> &'static str {
        match self {
            AgentPhase::Idle => "idle",
            AgentPhase::Working => "working",
            AgentPhase::Compacting { .. } => "compacting",
            AgentPhase::Retrying { .. } => "retrying",
            AgentPhase::BranchSummary => "branch_summary",
        }
    }
}

impl std::fmt::Display for AgentPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AgentPhase::Idle => write!(f, "idle"),
            AgentPhase::Working => write!(f, "working"),
            AgentPhase::Compacting { reason, progress } => {
                if let Some(p) = progress {
                    write!(f, "compacting:{reason} ({p}%)")
                } else {
                    write!(f, "compacting:{reason}")
                }
            }
            AgentPhase::Retrying { attempt } => write!(f, "retrying (attempt {attempt})"),
            AgentPhase::BranchSummary => write!(f, "branch summary"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// Agent started (called once per `run`).
    AgentStart,
    /// A user turn has been appended to the conversation.
    TurnStart,
    /// A turn's response from the model is complete.
    TurnEnd { stop_reason: String, usage: Usage },
    /// The agent phase changed. Surfaces Idle / Working / Compacting /
    /// Retrying / BranchSummary to the UI and extension host.
    PhaseChanged(AgentPhase),
    /// Incremental text delta from the model.
    TextDelta { text: String },
    /// v0.8: incremental reasoning delta (inside `<think>`).
    /// The TUI renders this with dim/italic style so users can
    /// follow the model's reasoning without it dominating the
    /// transcript (Pi-style).
    ThinkingDelta { text: String },
    /// A tool call started, ended, or emitted a delta.
    ToolCallStart { id: String, name: String },
    /// B20 — a tool is **about to execute**.
    ///
    /// This is a *different moment* from [`AgentEvent::ToolCallStart`],
    /// and the difference is load-bearing. `ToolCallStart` is emitted
    /// while the **model stream** is being consumed: the model said
    /// "I want to call this". `ToolExecutionStart` is emitted when the
    /// tool is **really about to run**.
    ///
    /// Pi has exactly the same split (`agent-loop.ts:487` / `:431`):
    /// the parallel branch emits every `tool_execution_start` before
    /// any result, the sequential branch interleaves them
    /// (`start(A), end(A), start(B), end(B)`). The TUI needs it to
    /// tell a *queued* call apart from the one that is running right
    /// now — in a sequential batch that is the only way to see which
    /// tool the agent is sitting in.
    ToolExecutionStart { id: String, name: String },
    ToolCallDelta {
        id: String,
        input_json_delta: String,
    },
    ToolCallStop {
        id: String,
        input_json: serde_json::Value,
    },
    /// v0.10 (R2a): a compaction just rewrote history.
    ///
    /// Emitted by the loop after `compact_history` splices the summary in.
    /// The `Agent` has no session handle — the TUI's `AppState` owns the
    /// session, and the driver closure builds a fresh `Agent` per run — so
    /// without an event the summary reached the model and then vanished on
    /// `/resume` or a restart.
    ///
    /// Pi reaches the same outcome differently: its session layer
    /// orchestrates compaction (`agent-session.ts:789`) and Pi's
    /// `AgentEvent` has no compaction variant. nini compacts inside the
    /// loop, so the loop has to publish the fact for the session to record.
    Compacted {
        /// The summary text, already carrying `CONTEXT_SUMMARY_MARKER`
        /// semantics via `compaction::context_summary_message`.
        summary: String,
        /// `tokens_before` at the moment of compaction, for the cursor.
        tokens_before: u32,
    },
    /// A tool finished executing.
    /// A tool finished executing. `name` lets the TUI render
    /// `✓ bash (4ms)` instead of just `✓`, so parallel tool results
    /// are distinguishable (v0.8.8 tool-identity fix).
    ToolResult {
        id: String,
        name: String,
        output: ToolOutput,
    },
    /// Agent finished (called once per `run`).
    AgentEnd,
    /// Agent aborted (user or system cancellation).
    Aborted,
    /// An error occurred mid-run.
    Error { message: String },
}

/// Top-level error type.
#[derive(Debug, Error)]
pub enum AgentError {
    #[error("provider error: {0}")]
    Provider(#[from] ProviderError),
    #[error("tool error ({name}): {message}")]
    Tool { name: String, message: String },
    #[error("aborted")]
    Aborted,
    /// The turn cap was reached. The run stops *here* — the history is
    /// kept, so the user can continue with another message.
    ///
    /// The wording matters: the old text ("too many tool iterations")
    /// said what the counter did and nothing about what the user can do
    /// next, which is why a truncated task looked like a crash.
    #[error("iteration limit reached ({0}); this turn is unfinished — the history is kept, so send another message to continue")]
    TooManyIterations(usize),
    /// The runaway backstop tripped: the run went on for `turns` turns
    /// without settling, and the user had set no limit of their own.
    ///
    /// A separate variant from `TooManyIterations` because the two mean
    /// different things to the user: "you asked for 30 turns and got 30"
    /// versus "this thing was not going to stop on its own".
    #[error("runaway guard: {turns} turns without settling — the history is kept; send another message to continue, or check whether the model is looping on one tool call")]
    RunawayGuard { turns: usize },
    /// v0.17（72h 不间断）：连续长度截断超过上限，运行结束并汇报。
    ///
    /// 截断是模型侧失败（输出上限），不是 nini 的失败；nini 已经把这一轮
    /// 接住并继续了若干次（每个截断都丢掉半截输出、塞一句继续提示），
    /// 仍然每次都截断 → 这是真正的死局，结束运行并给出可操作的汇报：
    /// 历史保留，用户可再发一条消息继续。
    #[error("the response was truncated {attempts} times in a row (output token limit) and produced no tool call; the task is unfinished — the history is kept, so send another message to continue")]
    RepeatedTruncation { attempts: usize },
    /// v1.2（停滞守卫）：连续 `turns` 轮工具结果没有带来新信息，且模型在
    /// 复读同一意图——同一个失败方法换措辞重发。
    ///
    /// 与 `RunawayGuard` 的区别：后者是「跑了很多轮」的兜底（20000 轮，
    /// 那时用户早已手动中断）；这里是**已确认在空转**：没有新信息、没有新意图。
    /// 历史保留，用户可再发一条消息换一路。
    #[error("stalled: {turns} turns in a row returned no new tool output while repeating the same intent — the history is kept; send another message with a different approach, or unblock the tool that keeps failing")]
    Stalled { turns: usize },
    #[error("invalid state: {0}")]
    InvalidState(String),
}

impl From<ToolError> for AgentError {
    fn from(e: ToolError) -> Self {
        AgentError::Tool {
            name: "<unknown>".to_string(),
            message: e.to_string(),
        }
    }
}
#[derive(Debug, Default, Clone)]
pub struct AbortHandle {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl AbortHandle {
    /// Create a new abort handle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Trigger cancellation. Wakes any `.wait_aborted()` callers.
    pub fn abort(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// True if `abort()` was called.
    pub fn is_aborted(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Wait until `abort()` is called (or return immediately if already aborted).
    pub async fn wait_aborted(&self) {
        if self.is_aborted() {
            return;
        }
        self.notify.notified().await;
    }
}

/// Per-model retry policy for transient LLM errors. Mirrors pi's
/// `RetrySettings` from `core/settings-manager.js`.
///
/// Default maximum number of retry attempts for transient errors.
/// Mirrors Pi's `_runDefaultCompaction` retry pattern (max 3 attempts
/// in v0.84.3 for compaction; we use 3 for general LLM streaming too).
#[derive(Debug, Clone)]
pub struct RetrySettings {
    /// Maximum number of retry attempts before giving up.
    pub max_retries: u32,
    /// Base delay between attempts (doubled each retry).
    pub base_delay_ms: u64,
}

impl Default for RetrySettings {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay_ms: DEFAULT_RETRY_BASE_MS,
        }
    }
}

/// v0.8.9 (P2-10) put a default ceiling on concurrently-running tool
/// calls from one assistant turn; v0.14 removed it (see below).
///
/// v0.14 (Pi parity): the default is now **0 = no ceiling**, the way Pi
/// 0.85.1 runs a turn's tool calls (`references/pi-0.85.1/src/loop/agent-loop.ts:547-549`
/// — an unbounded `Promise.all`). The cap of 8 was nini's own; Pi has
/// no counterpart, and the user had no way to change it.
///
/// The v0.8.9 rationale — "30 `bash` calls fork 30 process trees, and
/// each buffers `STREAM_CAPTURE_CAP`" — did not survive the numbers:
/// `STREAM_CAPTURE_CAP` is 8MiB **per stream**
/// (`crates/nini-tools/src/bash.rs:395`), while production sends 64KiB
/// per stream (`crates/nini-tools/src/bash.rs:180` +
/// `crates/nini-core/src/tool.rs:158`), so 30 concurrent calls buffer
/// about 3.75MiB — two streams per child (stdout **and** stderr), 64KiB
/// each — not 240MiB. The per-stream cap follows `ctx.max_output_bytes`,
/// so a caller who raises it raises this figure too; there is no
/// measured data in the repo backing the original number either.
///
/// The dangerous half is already guarded elsewhere: writes are
/// serialised per canonical path (`crates/nini-tools/src/mutation_queue.rs:90-112`,
/// the lock is taken at `:110`), which is the same shape as Pi's
/// `withFileMutationQueue`. A user who wants the ceiling back asks for
/// it with `--max-parallel-tools N` or `maxParallelTools` in
/// settings.json.
pub const DEFAULT_MAX_PARALLEL_TOOLS: usize = 0;

/// v0.10 (R1): default bound on follow-up revivals of the turn loop.
///
/// v0.11.4 (P0/Pi parity): the default is now **0 = no bound**. Pi's
/// outer loop (`references/pi-0.85.1/src/loop/agent-loop.ts:264`) is
/// `while (true)` and revives as long as the follow-up queue is
/// non-empty — a 16-revival ceiling is another stop Pi does not have,
/// and it lands in the same place this one did: a task that was still
/// making progress when the counter ran out.
///
/// The runaway is still bounded: `RUNAWAY_TURN_BACKSTOP` counts *every*
/// turn, revivals included, so a hook that always produces work is
/// stopped rather than followed forever.
pub const DEFAULT_MAX_FOLLOW_UP_ROUNDS: usize = 0;

/// What a caller-supplied compaction did.
///
/// v0.10 (R2a/A3b). The overflow path used to compact the Agent's own
/// memory and nothing else: the `Compacted` event it emitted had no
/// consumer, so an overflow compaction was the one case that changed the
/// model's context without being recorded anywhere. The session is now
/// reachable from the driver, so it does the compaction and hands back the
/// history to continue with.
#[derive(Debug, Clone)]
pub struct CompactionResult {
    /// The summary that was persisted.
    pub summary: String,
    /// Estimated tokens before compaction.
    pub tokens_before: u32,
    /// Estimated tokens after.
    pub tokens_after: u32,
    /// The history to continue the run with.
    pub messages: Vec<Message>,
}

/// Compaction performed by the caller, which can reach the session.
///
/// Returning `None` means "nothing to compact", and the run continues
/// unchanged.
///
/// A newtype rather than a bare `Arc<dyn Fn>` because `RunConfig` derives
/// `Debug`, and a closure is not `Debug`. A manual impl that prints the
/// type name keeps `RunConfig`'s derive working and says nothing false.
#[derive(Clone)]
pub struct CompactionHook(Arc<dyn Fn(&[Message]) -> Option<CompactionResult> + Send + Sync>);

impl CompactionHook {
    pub fn new(f: impl Fn(&[Message]) -> Option<CompactionResult> + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    /// Run the hook, if there is one.
    pub fn run(&self, messages: &[Message]) -> Option<CompactionResult> {
        (self.0)(messages)
    }
}

impl std::fmt::Debug for CompactionHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CompactionHook(<opaque>)")
    }
}

/// Configuration for one `Agent::run` invocation.
#[derive(Debug, Clone)]
pub struct RunConfig {
    pub model: String,
    pub system: Option<String>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    /// Turn cap for one run. `0` = no cap (the default, Pi semantics).
    ///
    /// v0.11.4: the default used to be 50 — a hard ceiling Pi 0.85.1
    /// does not have, which truncated long tasks before they delivered.
    /// See `MAX_TOOL_ITERATIONS`.
    pub max_iterations: usize,
    /// nini 自己那道「用户没设上限时的兜底」（见 [`RUNAWAY_TURN_BACKSTOP`]）。
    /// `None` = 用默认值。
    ///
    /// v0.17：默认值提到 20_000 轮（72 小时 ÷ 约 13 秒/轮）之后，跑满兜底的
    /// 测试要 20000 轮（十几分钟）。这个字段让**测试**能注入一个小的上限来验证
    /// 兜底本身，生产默认值保持 72 小时口径。
    pub runaway_turn_backstop: Option<usize>,
    pub tool_context: ToolContext,
    /// Compaction settings (context window + reserve).
    pub compaction: crate::compaction::CompactionSettings,
    /// v0.10 (R2a/A3b): compaction performed by the caller.
    ///
    /// `None` falls back to the Agent compacting its own memory, which
    /// records nothing - the behaviour this field exists to replace. The
    /// overflow path is the only thing that consults it; the threshold
    /// check was removed in A3 because the session compacts before each
    /// submission instead.
    pub compact: Option<CompactionHook>,
    /// Retry policy for transient LLM errors.
    pub retry: RetrySettings,
    /// How many tool calls from a single assistant turn may be in flight
    /// at once.
    ///
    /// v0.8.9 (P2-10) put a ceiling of 8 here: models happily emit 30
    /// parallel tool calls, and before that limit every one of them got
    /// its own future immediately — 30 `bash` calls forking 30 process
    /// trees in the same instant.
    ///
    /// v0.14 removed the ceiling: the default is now **0 = no ceiling**,
    /// the way Pi 0.85.1 runs a turn's tool calls (an unbounded
    /// `Promise.all`). Pi has no counterpart for this knob — it is
    /// nini's own, and the user puts it back with `--max-parallel-tools N`
    /// or the `maxParallelTools` settings key.
    ///
    /// `0` means "no ceiling" (the default); `N > 0` means at most N tool
    /// calls at a time.
    pub max_parallel_tools: usize,
    /// v0.10 (R1): how many times the loop may be revived by a follow-up
    /// before the run gives up and returns to Idle.
    ///
    /// `max_iterations` bounds turns, not revivals. Without a separate bound,
    /// a follow-up hook that always yields work would keep the agent running
    /// indefinitely with no counter tripping.
    pub max_follow_up_rounds: usize,
    /// v0.10 (R1f): how much the model should think.
    ///
    /// Pi carries this as `reasoning` on the stream options
    /// (`pi-ai/src/types.ts:305`). It was previously unreachable in nini:
    /// `/thinking` validated the level, the TUI showed it, settings.json
    /// persisted it — and no provider ever received it, because `Request`
    /// had no field to hold it.
    pub reasoning: Option<crate::provider::ThinkingLevel>,
    /// v0.10 (R1c): force the whole tool batch serial, mirroring Pi's
    /// `config.toolExecution` (`agent-loop.ts:421`). A single tool can
    /// also opt in with `Tool::execution_mode`; this is the global switch.
    pub tool_execution: crate::tool::ToolExecutionMode,
}

impl RunConfig {
    /// Create with sensible defaults.
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            compact: None,
            system: None,
            max_tokens: Some(8192),
            temperature: None,
            max_iterations: MAX_TOOL_ITERATIONS,
            runaway_turn_backstop: None,
            tool_context: ToolContext::default(),
            compaction: crate::compaction::CompactionSettings::default(),
            retry: crate::agent::RetrySettings::default(),
            max_parallel_tools: DEFAULT_MAX_PARALLEL_TOOLS,
            max_follow_up_rounds: DEFAULT_MAX_FOLLOW_UP_ROUNDS,
            tool_execution: crate::tool::ToolExecutionMode::default(),
            reasoning: None,
        }
    }
}
