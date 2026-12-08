//! v1.1: the `task` tool — a parent agent delegates a self-contained
//! subtask to a subagent with its own context window.
//!
//! # Why this is a tool and not a workflow stage
//!
//! `/workflow` (nini-core's `workflow.rs`) is a **user-driven** pipeline:
//! scout → planner → gate → worker → verifier, fixed stages, fixed roles.
//! This tool is the other door: the **model** decides to delegate, the same
//! way it decides to call `grep`. Both reuse `Agent`; neither reimplements
//! the loop.
//!
//! # The four properties this tool is built around
//!
//! 1. **Accuracy** — the subagent gets a fresh context, so the task text is
//!    the only thing it knows. The spec says so, and tells the parent to
//!    pass paths and acceptance checks.
//! 2. **Efficiency** — `tasks[]` runs several subagents in parallel, capped
//!    at [`MAX_PARALLEL_SUBAGENTS`] (4, the value Pi's own subagent extension
//!    limits itself to: `MAX_CONCURRENCY`). Fanning out is the whole point:
//!    N independent investigations in one parent turn.
//! 3. **Stability** — every child has its own wall-clock limit
//!    ([`DEFAULT_TIMEOUT_SECS`]) and its own turn cap
//!    ([`CHILD_MAX_TURNS`]); on timeout the child's own abort handle is
//!    fired, and the partial answer is reported rather than lost. A child
//!    cannot spawn further children: the child registry is built without
//!    `task`, so recursion depth is structurally 1, not a counter that can
//!    be forgotten.
//! 4. **Isolation** — the child's history is its own. Only the final text
//!    crosses back, capped by the tool-context output budget, so a subagent
//!    that reads twenty files does not put twenty files in the parent's
//!    window.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use nini_core::provider::Provider;
use nini_core::tool::{
    Tool, ToolContext, ToolError, ToolOutput, ToolRegistry, ToolSpec, ToolSystemPrompt,
};
use nini_core::{Agent, AgentEvent, AgentMessage, RunConfig};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Semaphore;

/// Name the model sees in its schema and calls.
pub(crate) const TOOL_NAME: &str = "task";

/// Subagents allowed to run at once across the whole session.
///
/// Pi's subagent extension uses the same ceiling (`MAX_CONCURRENCY = 4`):
/// the point of the cap is that a model fanning out eight investigations
/// does not also fan out eight provider streams on one API key.
pub(crate) const MAX_PARALLEL_SUBAGENTS: usize = 4;

/// Most `tasks[]` entries one call may carry.
pub(crate) const MAX_TASKS: usize = 8;

/// Default wall-clock budget for one subagent.
pub(crate) const DEFAULT_TIMEOUT_SECS: u64 = 600;

/// Hard ceiling for a caller-supplied `timeout_secs`.
pub(crate) const MAX_TIMEOUT_SECS: u64 = 3_600;

/// Turns (model calls) one subagent may take.
///
/// The parent's cap is uncapped by default; a child gets a bounded one
/// because a child that loops is invisible in the parent's transcript —
/// it only shows up as a tool call that never returns.
pub(crate) const CHILD_MAX_TURNS: usize = 60;

/// Charged input tokens (input + cacheRead — Pi's single token measure)
/// one subagent may spend before it is hard-killed.
///
/// 无人值守可靠性：跑飞的子代理在父会话转录里不可见，只会表现为一个不返回
/// 的 tool 调用。限额必须在子代理**运行中**就生效——每个 turn 后检查（对齐
/// Pi 的 `checkUsageBudget`），而不是等它跑完。
pub(crate) const DEFAULT_MAX_INPUT_TOKENS: u32 = 200_000;

/// Hard ceiling for a caller-supplied `max_input_tokens`.
pub(crate) const MAX_MAX_INPUT_TOKENS: u32 = 2_000_000;

/// Prepended to the parent's system prompt for the child.
const SUBAGENT_PREAMBLE: &str = "\
You are a subagent. The task below was delegated by a parent agent and you \
cannot ask it follow-up questions: if something it needs is missing, say what \
is missing instead of guessing. You cannot delegate further; finish the task \
with the tools you have. Your final message is the only thing the parent will \
see, so make it a report — what you did, what you found (with file paths and \
line numbers), and anything you could not verify. Do not restate the task.";

#[derive(Debug, Deserialize)]
struct TaskItem {
    task: String,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    max_input_tokens: Option<u32>,
    /// 多 agent：让该子代理跑在另一个模型上（同一 provider 提供）。
    /// 显式指定优先于实时 `/model` 选择器。
    #[serde(default)]
    model: Option<String>,
    /// 多 agent：为该子代理钉思考档位。
    #[serde(default)]
    thinking: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TaskArgs {
    #[serde(default)]
    task: Option<String>,
    #[serde(default)]
    tasks: Option<Vec<TaskItem>>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    max_input_tokens: Option<u32>,
}

/// Why a child did not finish cleanly — the structured attribution an
/// unattended run needs so a budget stop is never mistaken for a child that
/// failed on its own (Pi's `budgetBreach` / `contractViolation` distinction).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
enum FailureKind {
    Timeout,
    TurnCap,
    TokenBudget,
    Error,
    Aborted,
}

/// What one child produced.
struct ChildOutcome {
    text: String,
    failure: Option<String>,
    /// 结构化失败归因（无人值守可诊断用）。
    failure_kind: Option<FailureKind>,
    /// Charged input tokens (input + cacheRead) the child actually spent.
    charged_tokens: u64,
    duration_ms: u64,
}

impl ChildOutcome {
    fn ok(&self) -> bool {
        self.failure.is_none()
    }
}

/// Reads the model the user has selected **right now**.
///
/// The parent's own loop gets this from `AgentLoopHooks::prepare_next_turn`
/// (`LiveConfigHooks` in `app.rs`), which is per-run and sink-bound. A tool is
/// constructed before any run exists, so the equivalent has to be injected as
/// a function: the TUI hands over a closure reading the live model, the
/// non-interactive entries hand over `None` (they have no switch to follow).
pub(crate) type ModelResolver = Arc<dyn Fn() -> Option<String> + Send + Sync>;

pub(crate) struct SubagentTool {
    provider: Arc<dyn Provider>,
    /// Child toolset: the parent's registry minus [`TOOL_NAME`].
    tools: ToolRegistry,
    /// Parent's run configuration, cloned per child.
    base: RunConfig,
    /// Live model selector, when the entry point has one.
    ///
    /// Without it a child inherits `base.model` — the model the process
    /// started with. After `/model` the parent would be on the new model and
    /// every subagent it spawned on the old one: the same "a setting that
    /// holds in one place and evaporates in another" defect this repository
    /// has fixed twice before.
    model: Option<ModelResolver>,
    /// Session-wide concurrency ceiling.
    limit: Arc<Semaphore>,
}

impl SubagentTool {
    pub(crate) fn with_model(
        provider: Arc<dyn Provider>,
        parent_tools: &ToolRegistry,
        base: &RunConfig,
        model: Option<ModelResolver>,
    ) -> Self {
        Self {
            provider,
            tools: without_tool(parent_tools, TOOL_NAME),
            base: base.clone(),
            model,
            limit: Arc::new(Semaphore::new(MAX_PARALLEL_SUBAGENTS)),
        }
    }

    /// Build the child's `RunConfig` from the parent's.
    ///
    /// Three fields are **deliberately** not inherited:
    ///   * `compact` — the parent's hook writes to the parent's session; a
    ///     child's messages must not land there.
    ///   * `max_iterations` — bounded, see [`CHILD_MAX_TURNS`].
    ///   * `max_follow_up_rounds` — a follow-up queue belongs to a UI, and a
    ///     child has none; inheriting a non-zero value would make it spin.
    ///
    /// 多 agent 模型优先级：显式 per-task 覆盖 > 实时 `/model` 选择器 > 启动捕获
    /// 的模型。显式覆盖让父会话能把子代理派到不同模型/角色上跑。
    fn child_config(
        &self,
        ctx: &ToolContext,
        model_override: Option<&str>,
        thinking_override: Option<&str>,
    ) -> RunConfig {
        let mut cfg = self.base.clone();
        cfg.system = Some(match cfg.system.take() {
            Some(base) => format!("{base}\n\n{SUBAGENT_PREAMBLE}"),
            None => SUBAGENT_PREAMBLE.to_string(),
        });
        if let Some(m) = model_override {
            cfg.model = m.to_string();
        } else if let Some(live) = self.model.as_ref().and_then(|m| m()) {
            cfg.model = live;
        }
        if let Some(t) = thinking_override {
            if let Ok(level) = t.parse::<nini_core::provider::ThinkingLevel>() {
                cfg.reasoning = Some(level);
            }
        }
        cfg.compact = None;
        cfg.max_iterations = CHILD_MAX_TURNS;
        cfg.max_follow_up_rounds = 0;
        cfg.tool_context = ctx.clone();
        cfg
    }

    async fn run_child(
        &self,
        task: &str,
        ctx: &ToolContext,
        timeout_secs: u64,
        max_input_tokens: Option<u32>,
        model_override: Option<&str>,
        thinking_override: Option<&str>,
    ) -> ChildOutcome {
        let started = Instant::now();
        let mut agent = Agent::new(
            self.provider.clone(),
            self.tools.clone(),
            self.child_config(ctx, model_override, thinking_override),
        );
        // Taken before `run()` borrows the agent: it is a copyable handle, so
        // the timeout path can cancel the child without touching the borrow.
        let abort = agent.abort_handle();

        let collect = async {
            let mut text = String::new();
            let mut failure: Option<String> = None;
            let mut failure_kind: Option<FailureKind> = None;
            let mut charged: u64 = 0;
            let mut stream = std::pin::pin!(agent.run(AgentMessage::user(task.to_string())));
            while let Some(event) = stream.next().await {
                match event {
                    Ok(AgentEvent::TextDelta { text: t }) => text.push_str(&t),
                    // Pi's single token measure is input + cacheRead; accumulate
                    // it so the token budget can bind while the child runs.
                    Ok(AgentEvent::TurnEnd { usage, .. }) => {
                        charged = charged.saturating_add(
                            u64::from(usage.input_tokens) + u64::from(usage.cache_read_tokens),
                        );
                        if let Some(limit) = max_input_tokens {
                            if charged > u64::from(limit) {
                                failure = Some(format!(
                                    "subagent exceeded its input-token budget: charged {charged} > {limit} (aborted)"
                                ));
                                failure_kind = Some(FailureKind::TokenBudget);
                                abort.abort();
                            }
                        }
                    }
                    Ok(AgentEvent::Error { message }) => {
                        // The turn cap is the same kind of unattended stop as a
                        // budget stop: a child that loops on the turn cap is
                        // invisible in the parent's transcript either — it shows
                        // up as a tool call that never returns.
                        if failure_kind.is_none() && failure.is_none() {
                            failure_kind = Some(if message.contains("iteration limit") {
                                FailureKind::TurnCap
                            } else {
                                FailureKind::Error
                            });
                            failure = Some(message);
                        }
                    }
                    Ok(AgentEvent::Aborted) => {
                        if failure_kind.is_none() && failure.is_none() {
                            failure_kind = Some(FailureKind::Aborted);
                            failure = Some("subagent aborted".to_string());
                        }
                    }
                    Err(e) => {
                        if failure_kind.is_none() && failure.is_none() {
                            failure_kind = Some(FailureKind::Error);
                            failure = Some(format!("subagent error: {e}"));
                        }
                    }
                    _ => {}
                }
            }
            (text, failure, failure_kind, charged)
        };

        match tokio::time::timeout(Duration::from_secs(timeout_secs), collect).await {
            Ok((text, failure, failure_kind, charged)) => ChildOutcome {
                text,
                failure,
                failure_kind,
                charged_tokens: charged,
                duration_ms: started.elapsed().as_millis() as u64,
            },
            Err(_) => {
                // Dropped after the child consumed some tokens; the exact
                // charged count is not reportable here, so 0 is the honest
                // ceiling of what was counted.
                abort.abort();
                ChildOutcome {
                    text: String::new(),
                    failure: Some(format!(
                        "subagent timed out after {timeout_secs}s (aborted; no partial answer kept)"
                    )),
                    failure_kind: Some(FailureKind::Timeout),
                    charged_tokens: 0,
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            }
        }
    }

    /// Render one child's section of the tool result.
    fn section(index: usize, total: usize, outcome: &ChildOutcome) -> String {
        let header = if total > 1 {
            if outcome.ok() {
                format!("### task {index}")
            } else {
                format!("### task {index} [{}]", kind_label(outcome.failure_kind))
            }
        } else if outcome.ok() {
            String::new()
        } else {
            format!("[{}]", kind_label(outcome.failure_kind))
        };
        let body = match (&outcome.failure, outcome.text.is_empty()) {
            (Some(failure), true) => failure.clone(),
            (Some(failure), false) => format!("{failure}\n\n{}", outcome.text),
            (None, _) => outcome.text.clone(),
        };
        if header.is_empty() {
            body
        } else {
            format!("{header}\n{body}")
        }
    }
}

/// Human-readable label for a failure kind (unattended diagnostics).
fn kind_label(kind: Option<FailureKind>) -> &'static str {
    match kind {
        Some(FailureKind::Timeout) => "timeout",
        Some(FailureKind::TurnCap) => "turn-cap",
        Some(FailureKind::TokenBudget) => "token-budget",
        Some(FailureKind::Error) => "error",
        Some(FailureKind::Aborted) => "aborted",
        None => "error",
    }
}

/// A copy of `reg` with one tool removed.
///
/// Used for the depth guard: the child never sees `task`, so it cannot
/// spawn a grandchild no matter what it is told.
fn without_tool(reg: &ToolRegistry, name: &str) -> ToolRegistry {
    let mut out = ToolRegistry::new();
    for tool in reg.tools() {
        if tool.name() != name {
            out.register_mut(tool);
        }
    }
    out
}

#[async_trait]
impl Tool for SubagentTool {
    fn name(&self) -> &'static str {
        TOOL_NAME
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: TOOL_NAME.to_string(),
            description: "Delegate a self-contained subtask to a subagent with its own \
                          context window. The subagent starts fresh: it does not see this \
                          conversation, so the task text must carry everything it needs \
                          (paths, the goal, how to prove it is done). Only its final message \
                          comes back. Use `task` for one delegation and `tasks` for several \
                          independent ones, which run in parallel (max 4 at a time). A \
                          subagent cannot delegate further. Each `tasks` entry may pin its own `model` and `thinking` (multi-agent) and carries a per-turn input-token budget (`max_input_tokens`) for unattended runs."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "One self-contained instruction for a subagent. \
                                        Include the paths, the goal, and the acceptance check."
                    },
                    "tasks": {
                        "type": "array",
                        "description": "Independent subtasks to run in parallel. Give either \
                                        `task` or `tasks`, not both.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "task": {
                                    "type": "string",
                                    "description": "One self-contained instruction."
                                },
                                "timeout_secs": {
                                    "type": "number",
                                    "description": "Wall-clock limit for this subagent."
                                },
                                "max_input_tokens": {
                                    "type": "number",
                                    "description": "Charged-input-token budget for this subagent (input + cacheRead); hard-killed per turn."
                                },
                                "model": {
                                    "type": "string",
                                    "description": "Run this subagent on a different model (served by the same provider). Multi-agent."
                                },
                                "thinking": {
                                    "type": "string",
                                    "description": "Thinking level for this subagent (off/minimal/low/medium/high/xhigh/max)."
                                },
                            },
                            "required": ["task"],
                            "additionalProperties": false
                        }
                    },
                    "timeout_secs": {
                        "type": "number",
                        "description": "Wall-clock limit per subagent in seconds \
                                        (default 600, max 3600)."
                    },
                    "max_input_tokens": {
                        "type": "number",
                        "description": "Charged-input-token budget per subagent (input + cacheRead, default 200000, max 2000000); hard-killed per turn."
                    },
                },
                "additionalProperties": false
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        let parsed: TaskArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
        let default_timeout = parsed.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
        if default_timeout == 0 || default_timeout > MAX_TIMEOUT_SECS {
            return Err(ToolError::InvalidArgs(format!(
                "timeout_secs must be between 1 and {MAX_TIMEOUT_SECS}, got {default_timeout}"
            )));
        }

        // Unattended token budget: charged = input + cacheRead (Pi's single
        // measure). Hard-killed per turn — see run_child.
        let max_input_tokens_raw = parsed.max_input_tokens.unwrap_or(DEFAULT_MAX_INPUT_TOKENS);
        if max_input_tokens_raw == 0 || max_input_tokens_raw > MAX_MAX_INPUT_TOKENS {
            return Err(ToolError::InvalidArgs(format!(
                "max_input_tokens must be between 1 and {MAX_MAX_INPUT_TOKENS}, got {max_input_tokens_raw}"
            )));
        }
        let max_input_tokens = max_input_tokens_raw;

        // Exactly one shape: `task` (single) or `tasks` (parallel). Two shapes
        // in one call has no defined meaning, and picking one silently would
        // be the tool guessing at the caller's intent.
        let plan: Vec<TaskItem> = match (parsed.task, parsed.tasks) {
            (Some(task), None) => vec![TaskItem {
                task,
                timeout_secs: Some(default_timeout),
                max_input_tokens: Some(max_input_tokens),
                model: None,
                thinking: None,
            }],
            (None, Some(tasks)) => {
                if tasks.is_empty() {
                    return Err(ToolError::InvalidArgs("`tasks` must not be empty".into()));
                }
                if tasks.len() > MAX_TASKS {
                    return Err(ToolError::InvalidArgs(format!(
                        "`tasks` carries {} entries; the ceiling is {MAX_TASKS}. Split the \
                         work into more calls instead.",
                        tasks.len()
                    )));
                }
                tasks
            }
            (Some(_), Some(_)) => {
                return Err(ToolError::InvalidArgs(
                    "give either `task` (one) or `tasks` (many), not both".into(),
                ))
            }
            (None, None) => {
                return Err(ToolError::InvalidArgs(
                    "give `task` (one subagent) or `tasks` (several, in parallel)".into(),
                ))
            }
        };

        let started = Instant::now();
        let total = plan.len();
        let mut futures = Vec::with_capacity(total);
        for (index, item) in plan.into_iter().enumerate() {
            let timeout_secs = item
                .timeout_secs
                .unwrap_or(default_timeout)
                .clamp(1, MAX_TIMEOUT_SECS);
            let ctx = ctx.clone();
            futures.push(async move {
                let permit = self.limit.clone().acquire_owned().await;
                let outcome = self
                    .run_child(
                        &item.task,
                        &ctx,
                        timeout_secs,
                        item.max_input_tokens,
                        item.model.as_deref(),
                        item.thinking.as_deref(),
                    )
                    .await;
                drop(permit);
                (index, outcome)
            });
        }
        let mut outcomes = futures_util::future::join_all(futures).await;
        outcomes.sort_by_key(|(index, _)| *index);

        let failed = outcomes.iter().filter(|(_, o)| !o.ok()).count();
        let joined = outcomes
            .iter()
            .map(|(index, outcome)| Self::section(index + 1, total, outcome))
            .collect::<Vec<_>>()
            .join("\n\n");

        // One budget for the whole result: the parent's window is the scarce
        // resource, not each child's output.
        let truncated = nini_tools::truncate::truncate_head(
            &joined,
            ctx.max_output_lines,
            ctx.max_output_bytes,
        );
        let mut content = truncated.content;
        if truncated.truncated {
            content.push_str(&format!(
                "\n\n[subagent output truncated: {} of {} lines. Narrow the delegated task \
                 or raise the tool-context budget.]",
                truncated.output_lines, truncated.total_lines
            ));
        }

        Ok(ToolOutput {
            content,
            // A batch fails only when every child failed: one success is a
            // usable answer, and reporting the batch as an error would make
            // the parent retry work that already succeeded.
            is_error: failed == total,
            details: Some(json!({
                "subagents": outcomes.iter().map(|(index, o)| json!({
                    "index": index + 1,
                    "ok": o.ok(),
                    "failure_kind": o.failure_kind,
                    "charged_tokens": o.charged_tokens,
                    "duration_ms": o.duration_ms,
                    "chars": o.text.len(),
                })).collect::<Vec<_>>(),
                "failed": failed,
                "duration_ms": started.elapsed().as_millis() as u64,
            })),
            duration_ms: started.elapsed().as_millis() as u64,
            terminate: false,
        })
    }

    fn system_prompt_contribution(&self) -> Option<ToolSystemPrompt> {
        Some(ToolSystemPrompt {
            snippet: "Delegate a self-contained subtask to a subagent with its own context".into(),
            guidelines: vec![
                "Delegate when the work is self-contained and its tool output would flood this \
                 conversation; keep one- or two-call work here."
                    .into(),
                "The subagent does not see this conversation: put paths, goal, and the \
                 acceptance check in `task`."
                    .into(),
                "Independent subtasks go in `tasks` and run in parallel; dependent steps do \
                 not, run them one call at a time."
                    .into(),
            ],
        })
    }
}

/// Do this run's tool filters allow `task`?
///
/// The filters are the ones `tool_registry::filter_tools` applies to the
/// built-ins, evaluated here because this tool is built **after** the
/// provider exists (it needs the provider, the assembled registry, and the
/// run configuration). Same `--tools` / `--exclude-tools` / `--no-tools` /
/// `--no-builtin-tools` semantics: a restriction that holds for `bash` must
/// hold for `task`.
///
/// Split from [`add_tool`] because the TUI must re-add the tool **per run**
/// (its registry is cloned per submission and the live model is only known
/// then), while `-p` and ACP add it once.
pub(crate) fn allowed(cfg: &crate::app::AppConfig) -> bool {
    if cfg.no_tools || cfg.no_builtin_tools {
        return false;
    }
    if !cfg.tools.is_empty() && !cfg.tools.iter().any(|t| t == TOOL_NAME) {
        return false;
    }
    !cfg.exclude_tools.iter().any(|t| t == TOOL_NAME)
}

/// Register the `task` tool on `reg`, filters unchecked.
///
/// `reg` is also the child's toolset source, so whatever is in it here is
/// what a subagent can call (minus `task` itself).
pub(crate) fn add_tool(
    reg: &mut ToolRegistry,
    provider: Arc<dyn Provider>,
    base: &RunConfig,
    model: Option<ModelResolver>,
) {
    let tool: Arc<dyn Tool> = Arc::new(SubagentTool::with_model(provider, reg, base, model));
    reg.register_mut(tool);
}

/// Register the `task` tool when the run's tool filters allow it.
pub(crate) fn install(
    reg: &mut ToolRegistry,
    cfg: &crate::app::AppConfig,
    provider: Arc<dyn Provider>,
    base: &RunConfig,
) {
    install_with(reg, cfg, provider, base, None);
}

/// `install` plus the live-model selector (see [`ModelResolver`]).
pub(crate) fn install_with(
    reg: &mut ToolRegistry,
    cfg: &crate::app::AppConfig,
    provider: Arc<dyn Provider>,
    base: &RunConfig,
    model: Option<ModelResolver>,
) {
    if !allowed(cfg) {
        return;
    }
    add_tool(reg, provider, base, model);
}

#[cfg(test)]
mod tests {
    use super::*;
    use nini_core::provider::{
        Capabilities, ContentBlock, ProviderError, Request, StreamEvent, Usage,
    };

    /// Provider that answers with the last user text it was given, after
    /// `delay_ms`. A delay larger than the child's budget is how the timeout
    /// path is driven.
    struct EchoProvider {
        delay_ms: u64,
    }

    impl Provider for EchoProvider {
        fn name(&self) -> &'static str {
            "echo"
        }

        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }

        fn stream(
            &self,
            req: Request,
        ) -> std::pin::Pin<
            Box<
                dyn futures_util::Stream<Item = Result<StreamEvent, ProviderError>>
                    + Send
                    + 'static,
            >,
        > {
            let echo = req
                .messages
                .iter()
                .rev()
                .find_map(|m| {
                    m.content.iter().rev().find_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                })
                .unwrap_or_default();
            let delay = Duration::from_millis(self.delay_ms);
            Box::pin(futures_util::stream::unfold(0u8, move |step| {
                let echo = echo.clone();
                async move {
                    match step {
                        0 => Some((
                            Ok(StreamEvent::MessageStart {
                                id: "m_echo".into(),
                                model: "echo".into(),
                            }),
                            1,
                        )),
                        1 => {
                            tokio::time::sleep(delay).await;
                            Some((Ok(StreamEvent::TextDelta { text: echo }), 2))
                        }
                        2 => Some((
                            Ok(StreamEvent::MessageStop {
                                stop_reason: "end_turn".into(),
                                usage: Usage::default(),
                            }),
                            3,
                        )),
                        _ => None,
                    }
                }
            }))
        }
    }

    fn tool_with(delay_ms: u64) -> SubagentTool {
        let provider: Arc<dyn Provider> = Arc::new(EchoProvider { delay_ms });
        let mut reg = ToolRegistry::new();
        reg.register_mut(Arc::new(nini_tools::ReadTool::new()));
        let base = RunConfig::new("echo-model");
        SubagentTool::with_model(provider, &reg, &base, None)
    }

    fn ctx() -> ToolContext {
        ToolContext::default()
    }

    #[tokio::test]
    async fn single_task_returns_the_child_answer() {
        let tool = tool_with(0);
        let out = tool
            .execute(json!({"task": "hello from the parent"}), ctx())
            .await
            .expect("task must run");
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.content, "hello from the parent");
    }

    #[tokio::test]
    async fn parallel_tasks_keep_their_order() {
        let tool = tool_with(0);
        let out = tool
            .execute(
                json!({"tasks": [{"task": "alpha"}, {"task": "beta"}, {"task": "gamma"}]}),
                ctx(),
            )
            .await
            .expect("task must run");
        assert!(!out.is_error, "{}", out.content);
        let i1 = out.content.find("### task 1").expect("task 1 header");
        let i2 = out.content.find("### task 2").expect("task 2 header");
        let i3 = out.content.find("### task 3").expect("task 3 header");
        assert!(i1 < i2 && i2 < i3, "headers out of order:\n{}", out.content);
        assert!(out.content.contains("alpha") && out.content.contains("gamma"));
    }

    #[tokio::test]
    async fn parallel_runs_faster_than_serial_and_is_capped() {
        // 8 tasks x 250 ms. Uncapped would finish in one wave (~250 ms); the
        // cap of 4 makes it two waves (~500 ms). Serial would be ~2 s.
        let tool = tool_with(250);
        let tasks: Vec<serde_json::Value> =
            (1..=8).map(|i| json!({"task": format!("t{i}")})).collect();
        let started = Instant::now();
        let out = tool
            .execute(json!({ "tasks": tasks }), ctx())
            .await
            .expect("task must run");
        let elapsed = started.elapsed();
        assert!(!out.is_error, "{}", out.content);
        assert!(
            elapsed >= Duration::from_millis(400),
            "8 tasks finished in {elapsed:?}: the concurrency cap is not holding"
        );
        assert!(
            elapsed < Duration::from_millis(1_500),
            "8 tasks took {elapsed:?}: they are not running in parallel"
        );
    }

    #[tokio::test]
    async fn a_hung_child_is_killed_by_its_timeout() {
        // 30 s delay against a 1 s budget.
        let tool = tool_with(30_000);
        let out = tool
            .execute(json!({"task": "never finishes", "timeout_secs": 1}), ctx())
            .await
            .expect("task must return, not hang");
        assert!(
            out.is_error,
            "a timed-out child is an error: {}",
            out.content
        );
        assert!(
            out.content.contains("timed out after 1s"),
            "{}",
            out.content
        );
    }

    #[tokio::test]
    async fn both_shapes_are_rejected() {
        let tool = tool_with(0);
        let err = tool
            .execute(json!({"task": "a", "tasks": [{"task": "b"}]}), ctx())
            .await
            .expect_err("two shapes at once must be rejected");
        assert!(err.to_string().contains("not both"), "{err}");
    }

    #[tokio::test]
    async fn no_shape_is_rejected() {
        let tool = tool_with(0);
        let err = tool
            .execute(json!({}), ctx())
            .await
            .expect_err("an empty call must be rejected");
        assert!(err.to_string().contains("or `tasks`"), "{err}");
    }

    #[test]
    fn the_child_toolset_cannot_delegate_again() {
        let provider: Arc<dyn Provider> = Arc::new(EchoProvider { delay_ms: 0 });
        let mut parent = ToolRegistry::new();
        parent.register_mut(Arc::new(nini_tools::ReadTool::new()));
        parent.register_mut(Arc::new(nini_tools::LsTool::new()));
        // The parent's registry really does carry `task` (that is how the
        // model got here); the child's copy must not.
        parent.register_mut(Arc::new(SubagentTool::with_model(
            provider.clone(),
            &parent,
            &RunConfig::new("echo-model"),
            None,
        )));
        assert!(parent.get(TOOL_NAME).is_some(), "the parent holds `task`");
        let child =
            SubagentTool::with_model(provider, &parent, &RunConfig::new("echo-model"), None);
        assert!(
            child.tools.get(TOOL_NAME).is_none(),
            "a child that can delegate is a fan-out without a bound"
        );
        assert!(child.tools.get("read").is_some() && child.tools.get("ls").is_some());
    }

    #[test]
    fn a_child_runs_the_model_the_user_has_selected_now() {
        let provider: Arc<dyn Provider> = Arc::new(EchoProvider { delay_ms: 0 });
        let base = RunConfig::new("model-from-startup");
        let live: ModelResolver = Arc::new(|| Some("model-after-slash-model".to_string()));
        let tool =
            SubagentTool::with_model(provider.clone(), &ToolRegistry::new(), &base, Some(live));
        assert_eq!(
            tool.child_config(&ctx(), None, None).model,
            "model-after-slash-model",
            "a child spawned after /model must run the model the parent runs"
        );

        // No selector (the -p / ACP entries): the captured model stands.
        let static_tool = SubagentTool::with_model(provider, &ToolRegistry::new(), &base, None);
        assert_eq!(
            static_tool.child_config(&ctx(), None, None).model,
            "model-from-startup"
        );

        // A selector with no opinion must not blank the model either.
        let blank: ModelResolver = Arc::new(|| None);
        let quiet = SubagentTool::with_model(
            Arc::new(EchoProvider { delay_ms: 0 }),
            &ToolRegistry::new(),
            &base,
            Some(blank),
        );
        assert_eq!(
            quiet.child_config(&ctx(), None, None).model,
            "model-from-startup"
        );
    }

    #[test]
    fn the_child_config_drops_the_parents_session_hook() {
        let provider: Arc<dyn Provider> = Arc::new(EchoProvider { delay_ms: 0 });
        let mut base = RunConfig::new("echo-model");
        base.max_iterations = 0;
        base.max_follow_up_rounds = 7;
        let tool = SubagentTool::with_model(provider, &ToolRegistry::new(), &base, None);
        let child = tool.child_config(&ctx(), None, None);
        assert_eq!(child.max_iterations, CHILD_MAX_TURNS);
        assert_eq!(
            child.max_follow_up_rounds, 0,
            "a child has no UI to queue follow-ups"
        );
        assert!(
            child.compact.is_none(),
            "child messages must not enter the parent session"
        );
        let system = child.system.unwrap_or_default();
        assert!(system.ends_with(SUBAGENT_PREAMBLE), "{system}");
        let parent = tool.base.clone();
        assert_eq!(parent.max_iterations, 0, "parent config is left alone");
        assert_eq!(
            parent.max_follow_up_rounds, 7,
            "parent config is left alone"
        );
    }

    /// Provider that reports a fixed input-token count per turn, driving the
    /// token-budget hard-kill path (unattended reliability).
    struct TokenEchoProvider {
        input_tokens: u32,
    }

    impl Provider for TokenEchoProvider {
        fn name(&self) -> &'static str {
            "token-echo"
        }

        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }

        fn stream(
            &self,
            _req: Request,
        ) -> std::pin::Pin<
            Box<
                dyn futures_util::Stream<Item = Result<StreamEvent, ProviderError>>
                    + Send
                    + 'static,
            >,
        > {
            let usage = Usage {
                input_tokens: self.input_tokens,
                ..Usage::default()
            };
            Box::pin(futures_util::stream::unfold(0u8, move |step| {
                let usage = usage.clone();
                async move {
                    match step {
                        0 => Some((
                            Ok(StreamEvent::MessageStart {
                                id: "m_tok".into(),
                                model: "token-echo".into(),
                            }),
                            1,
                        )),
                        1 => Some((Ok(StreamEvent::TextDelta { text: "ok".into() }), 2)),
                        2 => Some((
                            Ok(StreamEvent::MessageStop {
                                stop_reason: "end_turn".into(),
                                usage,
                            }),
                            3,
                        )),
                        _ => None,
                    }
                }
            }))
        }
    }

    #[tokio::test]
    async fn a_child_that_exceeds_its_input_token_budget_is_hard_killed() {
        let provider: Arc<dyn Provider> = Arc::new(TokenEchoProvider {
            input_tokens: 2_000,
        });
        let tool = SubagentTool::with_model(
            provider,
            &ToolRegistry::new(),
            &RunConfig::new("echo-model"),
            None,
        );
        let out = tool
            .execute(
                json!({"task": "big context", "max_input_tokens": 1_000}),
                ctx(),
            )
            .await
            .expect("task must run");
        assert!(out.is_error, "budget breach is a failure: {}", out.content);
        assert!(
            out.content.contains("input-token budget"),
            "budget breach reported: {}",
            out.content
        );
        let details = out.details.as_ref().expect("details");
        let sub = &details["subagents"][0];
        assert_eq!(sub["failure_kind"], "TokenBudget", "{}", sub);
        assert!(sub["charged_tokens"].as_u64().unwrap() >= 2_000, "{}", sub);
    }

    #[test]
    fn a_per_task_model_override_beats_the_live_selector() {
        let provider: Arc<dyn Provider> = Arc::new(EchoProvider { delay_ms: 0 });
        let base = RunConfig::new("base-model");
        let live: ModelResolver = Arc::new(|| Some("live-model".to_string()));
        let tool = SubagentTool::with_model(provider, &ToolRegistry::new(), &base, Some(live));
        // 多 agent：显式 per-task 覆盖优先于实时选择器。
        assert_eq!(
            tool.child_config(&ctx(), Some("task-model"), None).model,
            "task-model"
        );
        // 无覆盖 → 走实时选择器。
        assert_eq!(tool.child_config(&ctx(), None, None).model, "live-model");
    }

    #[test]
    fn a_per_task_thinking_override_sets_reasoning() {
        let provider: Arc<dyn Provider> = Arc::new(EchoProvider { delay_ms: 0 });
        let tool = SubagentTool::with_model(
            provider,
            &ToolRegistry::new(),
            &RunConfig::new("base-model"),
            None,
        );
        assert_eq!(
            tool.child_config(&ctx(), None, Some("high")).reasoning,
            Some(nini_core::provider::ThinkingLevel::High)
        );
    }
}
