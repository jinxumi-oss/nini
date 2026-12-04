//! Tool trait, spec, output, context, error, and registry.
//!
//! Concrete tool impls (Bash, Read, etc.) live in `nini-tools`.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use thiserror::Error;

/// Static specification of a tool (name + description + JSON schema).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// v0.7.1 (Pi hook #9) — a tool's contribution to the system prompt.
///
/// Each tool can provide a short `snippet` (model-facing intro) and a
/// list of `guidelines` (usage rules). The agent loop gathers these
/// from all registered tools at request-build time and appends them
/// to the user's `RunConfig.system` prompt.
///
/// Different from `ToolSpec.description`:
///   * `ToolSpec.description` is the LONG documentation the model
///     sees in the tool schema at every turn.
///   * `ToolSystemPrompt.snippet` is the SHORT blurb that appears in
///     the system prompt ONCE at conversation start.
///   * `ToolSystemPrompt.guidelines` are per-tool usage rules that
///     appear in the system prompt and are NOT repeated in every
///     tool schema call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ToolSystemPrompt {
    /// Short description (~1-2 sentences) for the system prompt.
    /// Example: "Execute shell commands via $SHELL -c, return
    /// captured stdout+stderr, support timeout."
    #[serde(default)]
    pub snippet: String,
    /// Usage guidelines ("Be careful with destructive ops", "Use
    /// absolute paths"). Empty Vec means no guidelines.
    #[serde(default)]
    pub guidelines: Vec<String>,
}

impl ToolSystemPrompt {
    /// Convenience: empty (default) contribution. Tools that opt
    /// out of hook #9 can return `Some(Self::empty())` to force
    /// "no contribution" without returning `None`.
    pub fn empty() -> Self {
        Self::default()
    }
}

/// Result of a tool invocation, returned to the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// Text content (already-truncated if necessary).
    pub content: String,
    /// True if the tool errored (network, exit non-zero, etc.).
    pub is_error: bool,
    /// Optional structured details (exit code, duration, etc.).
    pub details: Option<Value>,
    /// Wall-clock duration of the tool execution in milliseconds.
    /// Surfaced in the TUI transcript as `Took N.Ns` (Pi-style)
    /// so the user can see how long each tool took. `0` when the
    /// tool does not measure its own duration (e.g. read of a
    /// cached file).
    pub duration_ms: u64,
    /// v0.10 (R1c): this tool has the final answer — end the turn
    /// instead of asking the model again.
    ///
    /// Pi: `AgentToolResult.terminate`, consumed by
    /// `shouldTerminateToolBatch` (`agent-loop.ts:589-584`). A tool that
    /// collects a complete answer sets this so the loop stops rather than
    /// spending another model call to be told what the tool already knows.
    ///
    /// Defaults to false. The batch-level verdict is the **logical and**
    /// over every result — see [`should_terminate_tool_batch`].
    #[serde(default)]
    pub terminate: bool,
}

/// Per-tool execution-mode override. Mirrors Pi's `ToolExecutionMode`
/// (the value set is `references/spec-v0.85.1/session/types.ts:192`:
/// `toolExecution: "sequential" | "parallel";`; the type itself lives in
/// `node_modules/@earendil-works/pi-agent-core/dist/types.d.ts:22` —
/// **not in the snapshot**, which only carries the `pi-coding-agent`
/// package).
///
/// v0.15: derives `Serialize`/`Deserialize` so the mode can be read out
/// of a config file. The spelling is `lowercase` — `"parallel"` /
/// `"sequential"` — the same two values Pi's type has. The parse is
/// case-sensitive on purpose: Pi accepts no other spelling, and nini
/// growing a third dialect would be drift nobody asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolExecutionMode {
    /// This tool may run concurrently with the rest of the batch.
    #[default]
    Parallel,
    /// This tool must run one at a time, with the other tool calls too.
    Sequential,
}

/// Decide whether a finished tool batch ends the turn.
///
/// Mirrors Pi's `shouldTerminateToolBatch` (`agent-loop.ts:589-584`):
///
/// ```ts
/// return finalizedCalls.length > 0 && finalizedCalls.every((f) => f.result.terminate === true);
/// ```
///
/// The `every` is the load-bearing detail. "any result terminated" would
/// let one finished tool cut off a sibling that still has something to
/// report, and the empty-batch guard stops a batch of zero from ending the
/// turn.
pub fn should_terminate_tool_batch(results: &[bool]) -> bool {
    !results.is_empty() && results.iter().all(|t| *t)
}

impl ToolOutput {
    /// Convenience: a successful text output.
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            details: None,
            duration_ms: 0,
            terminate: false,
        }
    }

    /// Convenience: an error output.
    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            details: None,
            duration_ms: 0,
            // An errored tool never holds a final answer.
            terminate: false,
        }
    }
}

/// Context passed to a tool on each invocation.
#[derive(Debug, Clone)]
pub struct ToolContext {
    /// Working directory for the tool (typically the session's cwd).
    pub cwd: std::path::PathBuf,
    /// 字节预算。
    ///
    /// v0.10.8 (T4): 之前是 1 MiB —— 比 Pi 大二十倍，于是同一条命令在两侧
    /// 占用的上下文完全不同。Pi 的上限是 50 KiB
    /// （`references/pi-0.85.1/dist/api/...` → tools/truncate.js 的
    /// `DEFAULT_MAX_BYTES = 50 * 1024`）。
    pub max_output_bytes: usize,
    /// 行数预算（2000 行，与 Pi 的 `DEFAULT_MAX_LINES` 一致）。
    pub max_output_lines: usize,
}

impl Default for ToolContext {
    fn default() -> Self {
        Self {
            cwd: std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
            max_output_bytes: 50 * 1024, // Pi 0.85.1 的 DEFAULT_MAX_BYTES
            max_output_lines: 2000,      // Pi 0.85.1 的 DEFAULT_MAX_LINES
        }
    }
}

/// Tool error type.
#[derive(Debug, Error)]
pub enum ToolError {
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    #[error("io error: {0}")]
    Io(String),
    #[error("execution timed out after {0} ms")]
    Timeout(u64),
    #[error("tool not found: {0}")]
    NotFound(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("internal: {0}")]
    Internal(String),
}

impl From<std::io::Error> for ToolError {
    fn from(e: std::io::Error) -> Self {
        ToolError::Io(e.to_string())
    }
}

/// The parameter names a tool's schema advertises, for a repair hint.
///
/// Returns `(accepted, required)`, both sorted, both empty when the
/// schema carries no `properties`.
pub fn schema_parameters(spec: &ToolSpec) -> (Vec<String>, Vec<String>) {
    let Some(props) = spec
        .input_schema
        .get("properties")
        .and_then(|p| p.as_object())
    else {
        return (Vec::new(), Vec::new());
    };
    let mut accepted: Vec<String> = props.keys().cloned().collect();
    accepted.sort();
    let mut required: Vec<String> = spec
        .input_schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    required.sort();
    (accepted, required)
}

/// Model-facing text for a tool failure.
///
/// v1.1: `invalid arguments` used to reach the model as the bare serde
/// sentence — `invalid arguments: missing field `path``. The model cannot
/// repair a call from that: it does not learn which parameters the tool
/// accepts, so it guesses a spelling and the next call fails the same
/// way. Naming the tool and listing its schema's parameters turns a blind
/// retry into a repair.
///
/// Other error kinds keep their existing wording: they are about I/O,
/// absence, timeouts, or permission, none of which a parameter list helps.
pub fn tool_error_message(tool_name: &str, spec: &ToolSpec, err: &ToolError) -> String {
    match err {
        ToolError::InvalidArgs(msg) => {
            let (accepted, required) = schema_parameters(spec);
            if accepted.is_empty() {
                return format!("{tool_name}: invalid arguments: {msg}");
            }
            let mut hint = format!(
                "{tool_name}: invalid arguments: {msg}. Accepted parameters: {}",
                accepted.join(", ")
            );
            if !required.is_empty() {
                hint.push_str(&format!(" (required: {})", required.join(", ")));
            }
            hint
        }
        other => other.to_string(),
    }
}

/// The `Tool` trait: implementors provide a name, spec, and async execute.
///
/// v0.7 (M2) — extends the trait with optional `before()` / `after()`
/// hook slots so extensions can intercept tool execution without
/// rewriting the tool itself. Both default to `None`, which means
/// "no hook installed" = v0.6.x behavior. Existing tool impls are
/// unaffected.
#[async_trait]
pub trait Tool: Send + Sync {
    /// Tool name as it appears in the model's tool schema.
    fn name(&self) -> &'static str;
    /// Static spec (description + JSON schema).
    fn spec(&self) -> ToolSpec;
    /// Execute the tool with the given (already-validated) arguments.
    async fn execute(&self, args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError>;

    /// v0.7 (M2) — return a `BeforeExecute` hook to intercept the
    /// tool call BEFORE `execute()` runs. Default: no hook.
    ///
    /// The hook receives the parsed `Value` and the `ToolContext`
    /// and may:
    ///   * Return `Ok(Some(modified_args))` to substitute new args
    ///   * Return `Ok(None)` to pass through unchanged
    ///   * Return `Err(...)` to deny execution with that error
    ///     message (the agent surfaces it as a `ToolResult` with
    ///     `is_error: true`).
    ///
    /// Common use cases: permission checks (TrustStore), path
    /// sanitization, arg rewriting, audit logging.
    /// v0.10 (R1c): per-tool execution-mode override, mirroring Pi's
    /// `AgentTool.executionMode` (`types.ts:402-408`).
    ///
    /// Returning [`ToolExecutionMode::Sequential`] downgrades the **entire
    /// batch** to serial execution, not just this tool — Pi's behaviour at
    /// `agent-loop.ts:416-426`:
    ///
    /// ```ts
    /// const hasSequentialToolCall = toolCalls.some(
    ///     (tc) => tools?.find((t) => t.name === tc.name)?.executionMode === "sequential");
    /// if (config.toolExecution === "sequential" || hasSequentialToolCall) { … }
    /// ```
    ///
    /// The downgrade is all-or-nothing because a sequential tool needs
    /// exclusive use of whatever shared state it touches; interleaving
    /// siblings around it breaks that guarantee just as surely as running
    /// it alongside them.
    ///
    /// Default: [`ToolExecutionMode::Parallel`], which preserves the worker
    /// pool added in v0.8.5.
    fn execution_mode(&self) -> ToolExecutionMode {
        ToolExecutionMode::default()
    }

    fn before(&self) -> Option<Box<dyn BeforeExecute>> {
        None
    }

    /// v0.7 (M2) — return an `AfterExecute` hook to intercept the
    /// tool output AFTER `execute()` succeeds. Default: no hook.
    ///
    /// The hook receives the raw `ToolOutput` and may rewrite
    /// `content` (e.g. for redaction), flip `is_error`, or attach
    /// extra `details`.
    ///
    /// NOTE: hooks only fire on the success path. Coll a tool that
    /// returns `Err` from `execute()` is surfaced as-is.
    fn after(&self) -> Option<Box<dyn AfterExecute>> {
        None
    }

    /// v0.7.1 (Pi hook #9) — return this tool's contribution to
    /// the system prompt: a short `snippet` + a list of usage
    /// `guidelines`. The agent loop gathers contributions from
    /// all registered tools and appends them to
    /// `RunConfig.system` at request-build time.
    ///
    /// Default: no contribution (Pi parity behavior for tools that
    /// don't opt in).
    ///
    /// Pi contract: each tool can have its own self-description.
    /// The full system prompt then reads like:
    ///
    /// ```text
    /// <user's system prompt>
    ///
    /// ## Tool self-descriptions
    /// - bash: Execute shell commands...
    /// - read: Read a file's contents...
    ///
    /// ## Tool usage guidelines
    /// - bash: Use absolute paths
    /// - edit: Always provide unique oldText
    /// ```
    fn system_prompt_contribution(&self) -> Option<ToolSystemPrompt> {
        None
    }
}

/// v0.7 (M2) hook trait — runs BEFORE `Tool::execute()`.
///
/// Implementors may return modified args, deny the call, or pass
/// through unchanged. See `Tool::before()` for the contract.
#[async_trait]
pub trait BeforeExecute: Send + Sync {
    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<Option<Value>, ToolError>;
}

/// v0.7 (M2) hook trait — runs AFTER `Tool::execute()` succeeds.
///
/// Implementors may rewrite the output. See `Tool::after()` for the
/// contract.
#[async_trait]
pub trait AfterExecute: Send + Sync {
    async fn run(&self, output: ToolOutput, ctx: &ToolContext) -> Result<ToolOutput, ToolError>;
}

/// Registry of tools, indexed by name.
#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: HashMap<String, Arc<dyn Tool>>,
}

impl ToolRegistry {
    /// Create a new empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a tool. Replaces any existing tool with the same name.
    pub fn register(mut self, tool: Arc<dyn Tool>) -> Self {
        self.tools.insert(tool.name().to_string(), tool);
        self
    }

    /// In-place registration. Useful when the registry is mutated inside a
    /// loop where chaining would consume the receiver.
    pub fn register_mut(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    /// Look up a tool by name.
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    /// Iterate over all registered tools (as `Arc<dyn Tool>`).
    pub fn tools(&self) -> impl Iterator<Item = Arc<dyn Tool>> + '_ {
        self.tools.values().cloned()
    }

    /// List all registered tool specs (for the model).
    pub fn specs(&self) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = self.tools.values().map(|t| t.spec()).collect();
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        specs
    }

    /// List all registered tool names.
    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    /// 返回只保留指定工具的新注册表（原注册表不变）。
    ///
    /// v0.17：岗位工具集隔离用——scout 只有取证工具，拿不到写/执行工具，
    /// 结构性保证「不执行变更」的边界，而不是靠提示词自觉。
    pub fn only(&self, names: &[&str]) -> ToolRegistry {
        let mut out = ToolRegistry::new();
        for tool in self.tools() {
            if names.contains(&tool.name()) {
                out.register_mut(tool);
            }
        }
        out
    }

    /// 返回剔除指定工具后的新注册表（原注册表不变）。
    ///
    /// v0.17：岗位边界落地用——未配视觉的岗位（gate/planner/auditor）
    /// 结构性拿不到 `vision` 工具，而不是靠提示词自觉。
    pub fn without(&self, name: &str) -> ToolRegistry {
        let mut out = ToolRegistry::new();
        for tool in self.tools() {
            if tool.name() != name {
                out.register_mut(tool);
            }
        }
        out
    }
}

/// v0.7 (M2) — `WrappedTool` lets extensions inject before/after
/// hooks around an existing tool without rewriting the tool.
///
/// The wrapper forwards `name()` and `spec()` to the inner tool and
/// only adds the hook slots. The agent loop still drives
/// `execute()` directly on the inner tool, but the wrapper exposes
/// `before()` / `after()` so the run loop can call the hooks around
/// the execute.
///
/// Common pattern: wrap an existing Read tool with a path whitelist
/// `BeforeExecute` to block reads outside the project root.
///
/// Hooks are stored as `Arc<dyn ...>` so the `before()` /
/// `after()` methods can return a fresh `Box<dyn ...>` clone on
/// every call (the trait return type owns the hook).
pub struct WrappedTool {
    inner: Arc<dyn Tool>,
    before_hook: Option<Arc<dyn BeforeExecute>>,
    after_hook: Option<Arc<dyn AfterExecute>>,
}

impl WrappedTool {
    /// Wrap `inner` with optional hooks. Pass `None` for slots you
    /// don't want to override.
    pub fn new(
        inner: Arc<dyn Tool>,
        before_hook: Option<Arc<dyn BeforeExecute>>,
        after_hook: Option<Arc<dyn AfterExecute>>,
    ) -> Self {
        Self {
            inner,
            before_hook,
            after_hook,
        }
    }

    /// Borrow the inner tool (e.g. to call `execute()` directly).
    pub fn inner(&self) -> &Arc<dyn Tool> {
        &self.inner
    }
}

#[async_trait]
impl Tool for WrappedTool {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }
    /// v0.15: the wrapper must not swallow the inner tool's execution
    /// mode.
    ///
    /// The trust gate wraps **every** tool the project registers
    /// (`crates/nini-core/src/trust_gate.rs`), so a missing forward
    /// here silently turns every `Sequential` tool into a `Parallel`
    /// one — the tool that must run alone ends up running with its
    /// siblings.
    fn execution_mode(&self) -> ToolExecutionMode {
        self.inner.execution_mode()
    }
    /// X1: the wrapper must forward the inner tool's prompt contribution.
    ///
    /// `apply_project_trust` wraps **every** tool the project registers in a
    /// `WrappedTool`. A missing forward here means the wrapper inherits the
    /// `Tool` trait's default `None`, so **every tool's snippet and guidelines
    /// vanish from the system prompt** once the trust gate is active — the model
    /// no longer sees `bash`'s usage, and a custom tool is invisible outright.
    /// This is "declared but silently dropped", pinned by
    /// `crates/nini-conformance/tests/custom_tool_end_to_end.rs`.
    fn system_prompt_contribution(&self) -> Option<ToolSystemPrompt> {
        self.inner.system_prompt_contribution()
    }
    async fn execute(&self, args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        self.inner.execute(args, ctx).await
    }
    fn before(&self) -> Option<Box<dyn BeforeExecute>> {
        // Return a thin adapter that clones the Arc so the call
        // site gets an owned Box<dyn BeforeExecute + 'static>.
        let hook = self.before_hook.as_ref()?.clone();
        let boxed: Box<dyn BeforeExecute> = Box::new(ArcBoxAdapter(hook));
        Some(boxed)
    }
    fn after(&self) -> Option<Box<dyn AfterExecute>> {
        let hook = self.after_hook.as_ref()?.clone();
        let boxed: Box<dyn AfterExecute> = Box::new(ArcBoxAdapterAfter(hook));
        Some(boxed)
    }
}

/// Adapter from `Arc<dyn BeforeExecute>` to `Box<dyn BeforeExecute>`.
/// Wrapping the Arc in a newtype lets us box it on each call without
/// the lifetime problem that a raw `&dyn` adapter would have.
struct ArcBoxAdapter(Arc<dyn BeforeExecute>);
#[async_trait]
impl BeforeExecute for ArcBoxAdapter {
    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<Option<Value>, ToolError> {
        self.0.run(args, ctx).await
    }
}

/// Public re-export of the Arc adapter so test code (and any
/// downstream extension) can construct `Box<dyn BeforeExecute>` from
/// an `Arc<dyn BeforeExecute>` without rolling their own adapter.
pub struct ArcBoxAdapterBefore(pub Arc<dyn BeforeExecute>);
#[async_trait]
impl BeforeExecute for ArcBoxAdapterBefore {
    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<Option<Value>, ToolError> {
        self.0.run(args, ctx).await
    }
}

struct ArcBoxAdapterAfter(Arc<dyn AfterExecute>);
#[async_trait]
impl AfterExecute for ArcBoxAdapterAfter {
    async fn run(&self, output: ToolOutput, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        self.0.run(output, ctx).await
    }
}

/// Public re-export of the Arc adapter for `AfterExecute`.
pub struct ArcBoxAdapterAfterTool(pub Arc<dyn AfterExecute>);
#[async_trait]
impl AfterExecute for ArcBoxAdapterAfterTool {
    async fn run(&self, output: ToolOutput, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        self.0.run(output, ctx).await
    }
}

/// v0.7.1 — aggregate `system_prompt_contribution()` calls from
/// every tool in `registry` and append them to `base`. Returns
/// `None` if no tool provides a contribution AND `base` is
/// `None`; otherwise returns the assembled string.
///
/// Format (Pi-style):
///
/// ```text
/// <base prompt>
///
/// ## Tool self-descriptions
/// - bash: Execute shell commands...
/// - read: Read a file's contents...
///
/// ## Tool usage guidelines
/// - bash: Use absolute paths
/// - edit: Always provide unique oldText
/// ```
///
/// Snippets are emitted in the order `ToolRegistry::tools()`
/// yields them (currently insertion order — the registry uses a
/// `HashMap` but `register` is monotonic). Empty `snippet`s
/// and empty `guideline`s are skipped.
pub fn build_system_prompt_with_contributions(
    base: Option<&str>,
    registry: &ToolRegistry,
) -> Option<String> {
    // v0.10.8 (T3)：与 Pi 0.85.1 同构（`references/pi-0.85.1/dist/api/system-prompt.js`）。
    //
    // Pi 的三条规则：
    //   1. 「Available tools」段**只列有 snippet 的工具**
    //      （`visibleTools = tools.filter(name => !!toolSnippets?.[name])`），
    //      一个都没有时写 "(none)"；
    //   2. guideline 由**已启用的工具集**决定：
    //      `if ((hasBash || hasPowerShell) && !hasGrep && !hasFind && !hasLs)`
    //      → "Use bash for file operations like ls, rg, find"；
    //   3. 永远有两条："Be concise in your responses" /
    //      "Show file paths clearly when working with files"。
    //
    // 旧实现是 nini 自己发明的两段式（"## Tool self-descriptions" +
    // "## Tool usage guidelines"），**没有**第 1、2 条——
    // 也就是说「工具集变了，模型收到的引导就变了」这件事在 nini 上不成立。
    let mut snippets: Vec<(String, String)> = Vec::new();
    let mut guidelines: Vec<String> = Vec::new();
    let mut has_bash = false;
    let mut has_powershell = false;
    let mut has_grep = false;
    let mut has_find = false;
    let mut has_ls = false;

    for tool in registry.tools() {
        let name = tool.name().to_string();
        match name.as_str() {
            "bash" => has_bash = true,
            "powershell" => has_powershell = true,
            "grep" => has_grep = true,
            "find" => has_find = true,
            "ls" => has_ls = true,
            _ => {}
        }
        if let Some(contrib) = tool.system_prompt_contribution() {
            if !contrib.snippet.trim().is_empty() {
                snippets.push((name, contrib.snippet));
            }
            for g in contrib.guidelines {
                if !g.trim().is_empty() {
                    guidelines.push(g);
                }
            }
        }
    }

    // 确定性排序（v0.8.5 的修复：HashMap 的随机顺序会打掉 LLM 的 token 缓存）
    snippets.sort_by(|a, b| a.0.cmp(&b.0));
    guidelines.sort();

    // Pi 的条件规则：有 shell、但没有 grep/find/ls → 让模型用 shell 做文件操作
    let mut all_guidelines: Vec<String> = Vec::new();
    if (has_bash || has_powershell) && !has_grep && !has_find && !has_ls {
        if has_bash && has_powershell {
            all_guidelines.push(
                "Use bash or PowerShell for file operations like listing, searching, and finding files"
                    .to_string(),
            );
        } else if has_powershell {
            all_guidelines.push(
                "Use PowerShell for file operations like listing, searching, and finding files"
                    .to_string(),
            );
        } else {
            all_guidelines.push("Use bash for file operations like ls, rg, find".to_string());
        }
    }
    all_guidelines.extend(guidelines);
    all_guidelines.push("Be concise in your responses".to_string());
    all_guidelines.push("Show file paths clearly when working with files".to_string());

    // ── 决策规则：工具调用准确性（v1.2，实测基线 90%，目标 ≥99%）──────────────
    //
    // 基线取证：唯一失败模式是**终止判断**——任务明确要求「直接回答、不要调用
    // 工具」时模型仍调用了 bash。小模型需要显式的决策规则，而不是靠暗示猜测。
    //
    // v1.2.1 反转：上一版「能凭知识答就直答」把模型调得太保守——真实对话里
    // 任务不提工具名，模型就默认凭知识答、不主动调用，自动化受阻。现拆成两条
    // 平衡规则：**环境相关必须调工具核实**，**仅纯知识题才直答**，疑则核实。
    all_guidelines.push(
        "Whenever a task touches the working directory, files, directories, commands, or any current state, call a tool to get the real information — never answer from memory or guess, because your knowledge of file contents, directory structure, or command output may be outdated or wrong"
            .to_string(),
    );
    all_guidelines.push(
        "Answer directly in text without calling any tool only when the question is purely general knowledge, a concept, or arithmetic that involves nothing in the environment — when in doubt whether a tool is needed, call the tool and verify"
            .to_string(),
    );
    all_guidelines.push(
        "Pick the most specific tool for the job: bash for running commands, read for viewing file contents, write for creating or overwriting a file, edit for replacing specific text in a file, ls for listing a directory, find for searching files by name, grep for searching file contents"
            .to_string(),
    );
    // 选择纪律：bash 的 snippet 写着 "ls, grep, find, etc."，小模型会习得
    // 「bash 万能」而用 cat/head 代替 read。显式划清边界（实测基线暴露）。
    all_guidelines.push(
        "Never use bash for file operations a dedicated tool covers: use read instead of cat/head/tail — read's limit parameter reads the first N lines and its offset parameter starts at a line — ls instead of listing via bash, find and grep instead of their shell equivalents — reserve bash for commands and scripts"
            .to_string(),
    );
    all_guidelines.push(
        "Task-pattern mapping — follow it exactly: finding a file by name → find with name and path; reading the first N lines or the start of a file → read with limit=N (never bash head); replacing given text in a file → edit directly with the given oldText and newText (no prior read needed; read first only if oldText was not given); searching file contents → grep; listing directory entries → ls; the current working directory → bash pwd"
            .to_string(),
    );
    // 主动调用实测：问「文件是否存在 + 读内容」时模型用 ls -la 做存在性检查。
    // read 一次调用即可兼顾（文件不存在时 read 报错即告知），更省且符合映射。
    all_guidelines.push(
        "When a task asks whether a file exists and/or to read its contents, call read directly — a read that errors tells you the file is missing, so one call covers both; do not use ls or bash for a simple existence-plus-contents check"
            .to_string(),
    );
    // 功能级基线暴露：模型执行工具后产出空回答（finish_reason=length/stop 但
    // content 为空）。显式要求工具结果后必须给出文本回答。
    all_guidelines.push(
        "After a tool result comes back, always reply with a clear text answer that summarizes what was found or done — never reply with empty content"
            .to_string(),
    );

    // ── Prevention: anti-loop strategy guidelines ────────────────────────
    //
    // Derived from real-session forensics (two incidents, see the analysis
    // in `docs/plans/`): the loop is not a code bug, it is a *structural*
    // condition. These guidelines are injected into every system prompt so
    // the model is told the strategy **before** it enters the loop — a
    // root-cause prevention, not a post-hoc interrupt.
    //
    // 1. Batch-collect all errors before fixing. The classic loop shape is
    //    \"run → see one error → fix one → run → see next error → …". Compiler
    //    errors and test failures are *naturally batchable*: one command
    //    returns all of them. Fixing one at a time re-enters the loop forever.
    //    Collect the complete error list first, then fix in one pass.
    //
    // 2. Never poll to wait for a background task. The other loop shape is
    //    \"start background task → tail log → report → tail log again → …".
    //    Each poll returns fast (looks like progress), the loop self-sustains.
    //    Use a single foreground blocking call with a generous timeout instead;
    //    a synchronous wait is one action, not a cycle.
    //
    // 3. Recognize repetition and change strategy. If the same tool call with
    //    the same arguments keeps returning the same result, you are looping —
    //    stop repeating it and try a fundamentally different approach.
    all_guidelines.push(
        "Collect ALL errors/failures in one pass before fixing any of them, then fix them in a single batch — never fix one error at a time and re-run repeatedly"
            .to_string(),
    );
    all_guidelines.push(
        "To wait for a long-running task, use a single foreground blocking command with a generous timeout — never start a background task and poll its log repeatedly"
            .to_string(),
    );
    all_guidelines.push(
        "If the same tool call with the same arguments keeps returning the same result, you are stuck in a loop — stop repeating it and switch to a different strategy entirely"
            .to_string(),
    );

    let mut out = base.unwrap_or("").to_string();
    out.push_str("\n\nAvailable tools:\n");
    if snippets.is_empty() {
        out.push_str("(none)\n");
    } else {
        for (name, snippet) in &snippets {
            out.push_str(&format!("- {name}: {snippet}\n"));
        }
    }
    out.push_str("\nGuidelines:\n");
    for g in &all_guidelines {
        out.push_str(&format!("- {g}\n"));
    }
    Some(out)
}

#[cfg(test)]
mod error_message_tests {
    //! v1.1：工具失败要能被**修**而不只是被看到。
    //! `invalid arguments` 以前只有 serde 的那句「缺字段」，模型
    //! 不知道该传哪些参数，于是一直猜。
    use super::*;

    fn spec() -> ToolSpec {
        ToolSpec {
            name: "read".into(),
            description: "d".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "offset": {"type": "number"},
                    "limit": {"type": "number"}
                },
                "required": ["path"]
            }),
        }
    }

    #[test]
    fn invalid_args_names_the_tool_and_its_parameters() {
        let msg = tool_error_message(
            "read",
            &spec(),
            &ToolError::InvalidArgs("missing field `path`".into()),
        );
        assert!(
            msg.starts_with("read: invalid arguments: missing field `path`"),
            "{msg}"
        );
        assert!(
            msg.contains("Accepted parameters: limit, offset, path"),
            "{msg}"
        );
        assert!(msg.contains("(required: path)"), "{msg}");
    }

    #[test]
    fn invalid_args_without_a_schema_still_names_the_tool() {
        let bare = ToolSpec {
            name: "x".into(),
            description: "d".into(),
            input_schema: serde_json::json!({}),
        };
        let msg = tool_error_message("x", &bare, &ToolError::InvalidArgs("bad".into()));
        assert_eq!(msg, "x: invalid arguments: bad");
    }

    #[test]
    fn other_error_kinds_keep_their_wording() {
        let msg = tool_error_message("bash", &spec(), &ToolError::Timeout(1200));
        assert_eq!(msg, "execution timed out after 1200 ms");
    }
}

#[cfg(test)]
mod system_prompt_tests {
    //! v0.10.8 (T3): 这些用例的**形状**随 prompt 结构改成 Pi 的形状而变，
    //! 但**性质**不变：每个工具的 snippet/guideline 都要出现在模型收到的
    //! prompt 里，顺序确定，空的贡献不占位。
    use super::*;
    use async_trait::async_trait;

    /// Test tool with controllable contribution.
    struct ContribTool {
        name: &'static str,
        contrib: Option<ToolSystemPrompt>,
    }
    #[async_trait]
    impl Tool for ContribTool {
        fn name(&self) -> &'static str {
            self.name
        }
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.name.into(),
                description: "d".into(),
                input_schema: serde_json::json!({"type": "object"}),
            }
        }
        async fn execute(&self, _a: Value, _c: ToolContext) -> Result<ToolOutput, ToolError> {
            Ok(ToolOutput {
                content: String::new(),
                is_error: false,
                details: None,
                duration_ms: 0,
                terminate: false,
            })
        }
        fn system_prompt_contribution(&self) -> Option<ToolSystemPrompt> {
            self.contrib.clone()
        }
    }

    fn reg_with(tools: Vec<Arc<dyn Tool>>) -> ToolRegistry {
        let mut reg = ToolRegistry::new();
        for t in tools {
            reg.register_mut(t);
        }
        reg
    }

    fn contrib(name: &'static str, snippet: &str, guidelines: &[&str]) -> Arc<dyn Tool> {
        Arc::new(ContribTool {
            name,
            contrib: Some(ToolSystemPrompt {
                snippet: snippet.into(),
                guidelines: guidelines.iter().map(|g| g.to_string()).collect(),
            }),
        })
    }

    #[test]
    fn no_tools_returns_base_unchanged() {
        let reg = reg_with(vec![]);
        let out = build_system_prompt_with_contributions(Some("base"), &reg).unwrap();
        assert!(out.starts_with("base"), "base must survive: {out}");
        // Pi 的形状下，即使没有工具也有两段（"(none)" + 固定引导）
        assert!(out.contains("Available tools:\n(none)"), "{out}");
        assert!(out.contains("- Be concise in your responses"), "{out}");
    }

    #[test]
    fn no_base_and_no_tools_returns_none() {
        let reg = reg_with(vec![]);
        // Pi 的 prompt 永远有工具段与引导段；没有基座时也要给出一份。
        // 这条断言从「返回 None」改成「仍返回一份完整的 prompt」——
        // 性质变了：以前是「没有内容就别造内容」，现在是
        // 「工具段与引导段是**必备**的，与基座无关」。
        let out = build_system_prompt_with_contributions(None, &reg).unwrap();
        assert!(out.contains("Available tools:"), "{out}");
        assert!(out.contains("- Be concise in your responses"), "{out}");
    }

    #[test]
    fn tools_with_contribution_get_appended() {
        let reg = reg_with(vec![contrib(
            "bash",
            "Run shell commands",
            &["Use absolute paths"],
        )]);
        let out = build_system_prompt_with_contributions(Some("base"), &reg).unwrap();
        assert!(out.starts_with("base"), "{out}");
        assert!(out.contains("Available tools:"), "{out}");
        assert!(out.contains("- bash: Run shell commands"), "{out}");
        assert!(out.contains("Guidelines:"), "{out}");
        assert!(out.contains("- Use absolute paths"), "{out}");
    }

    #[test]
    fn no_base_with_contribution_starts_with_header() {
        let reg = reg_with(vec![contrib("read", "Read files", &[])]);
        let out = build_system_prompt_with_contributions(None, &reg).unwrap();
        assert!(out.contains("Available tools:"), "{out}");
        assert!(out.contains("- read: Read files"), "{out}");
        // 没有工具自己的 guideline，但固定的引导仍在
        assert!(
            out.contains("- Show file paths clearly when working with files"),
            "{out}"
        );
    }

    #[test]
    fn multiple_tools_each_get_their_own_line() {
        let reg = reg_with(vec![
            contrib("bash", "run cmds", &["use paths"]),
            contrib("read", "read files", &["use limit"]),
        ]);
        let out = build_system_prompt_with_contributions(Some("base"), &reg).unwrap();
        assert!(out.contains("- bash: run cmds"), "{out}");
        assert!(out.contains("- read: read files"), "{out}");
        assert!(out.contains("- use paths"), "{out}");
        assert!(out.contains("- use limit"), "{out}");
    }

    #[test]
    fn empty_snippet_skipped() {
        let reg = reg_with(vec![contrib("x", "", &["a guideline"])]);
        let out = build_system_prompt_with_contributions(Some("base"), &reg).unwrap();
        // 空 snippet 不占位（Pi 的规则 1：没有 snippet 就不列）
        assert!(out.contains("Available tools:\n(none)"), "{out}");
        assert!(out.contains("- a guideline"), "{out}");
    }

    #[test]
    fn empty_guidelines_skipped() {
        let reg = reg_with(vec![contrib("x", "a snippet", &[])]);
        let out = build_system_prompt_with_contributions(Some("base"), &reg).unwrap();
        assert!(out.contains("- x: a snippet"), "{out}");
        // 工具自己没有 guideline，但固定的引导仍然在
        assert!(out.contains("- Be concise in your responses"), "{out}");
    }

    #[test]
    fn anti_loop_guidelines_are_always_present() {
        // Prevention: anti-loop strategy is a root-cause fix injected into
        // every system prompt. Pin all three guidelines so a future refactor
        // cannot silently drop them — each corresponds to one of the three
        // structural conditions that produce loops in real sessions.
        let reg = reg_with(vec![]);
        let out = build_system_prompt_with_contributions(Some("base"), &reg).unwrap();

        assert!(
            out.contains("Collect ALL errors/failures in one pass"),
            "batch-collect guideline must be present: {out}"
        );
        assert!(
            out.contains("single foreground blocking command with a generous timeout"),
            "no-poll guideline must be present: {out}"
        );
        assert!(
            out.contains("you are stuck in a loop — stop repeating it"),
            "recognize-repetition guideline must be present: {out}"
        );
    }

    #[test]
    fn tool_returning_none_default_is_no_contribution() {
        struct NoneTool;
        #[async_trait]
        impl Tool for NoneTool {
            fn name(&self) -> &'static str {
                "none"
            }
            fn spec(&self) -> ToolSpec {
                ToolSpec {
                    name: "none".into(),
                    description: "d".into(),
                    input_schema: serde_json::json!({"type": "object"}),
                }
            }
            async fn execute(&self, _a: Value, _c: ToolContext) -> Result<ToolOutput, ToolError> {
                Ok(ToolOutput {
                    content: String::new(),
                    is_error: false,
                    details: None,
                    duration_ms: 0,
                    terminate: false,
                })
            }
        }
        let reg = reg_with(vec![Arc::new(NoneTool)]);
        let out = build_system_prompt_with_contributions(Some("base"), &reg).unwrap();
        assert!(
            out.contains("Available tools:\n(none)"),
            "没有贡献的工具不进 Available tools：{out}"
        );
    }

    #[test]
    fn tool_returning_some_empty_skipped() {
        let reg = reg_with(vec![contrib("x", "", &[])]);
        let out = build_system_prompt_with_contributions(Some("base"), &reg).unwrap();
        assert!(!out.contains("- x:"), "空 snippet 不该占一行：{out}");
    }
}

/// Stub tool used by the integration test below. Defined BEFORE
/// the test module so the test can reference it via `super`.
#[cfg(test)]
mod tool_under_test {
    use super::*;
    use async_trait::async_trait;

    pub struct BashStub;
    #[async_trait]
    impl Tool for BashStub {
        fn name(&self) -> &'static str {
            "bash"
        }
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "bash".into(),
                description: String::new(),
                input_schema: serde_json::json!({}),
            }
        }
        async fn execute(&self, _a: Value, _c: ToolContext) -> Result<ToolOutput, ToolError> {
            unreachable!()
        }
        fn system_prompt_contribution(&self) -> Option<ToolSystemPrompt> {
            Some(ToolSystemPrompt {
                snippet: "test-stub-snippet".into(),
                guidelines: vec!["test-stub-guideline".into()],
            })
        }
    }
}

#[cfg(test)]
mod system_prompt_integration_tests {
    use super::*;

    /// Integration: a stub tool's contribution lands in the
    /// augmented system prompt. This is the end-to-end smoke
    /// test for Pi hook #9.
    #[test]
    fn bash_tool_contribution_lands_in_system_prompt() {
        let mut reg = ToolRegistry::new();
        reg.register_mut(Arc::new(tool_under_test::BashStub));
        let out = build_system_prompt_with_contributions(Some("BASE"), &reg).unwrap();
        assert!(out.starts_with("BASE"));
        // The stub tool provides a recognizable snippet.
        assert!(
            out.contains("test-stub-snippet"),
            "expected stub snippet in: {out}"
        );
        assert!(out.contains("test-stub-guideline"));
    }

    #[test]
    fn specs_are_sorted_by_name_deterministically() {
        struct Named(&'static str);
        #[async_trait::async_trait]
        impl Tool for Named {
            fn name(&self) -> &'static str {
                self.0
            }
            fn spec(&self) -> ToolSpec {
                ToolSpec {
                    name: self.0.into(),
                    description: String::new(),
                    input_schema: serde_json::json!({}),
                }
            }
            async fn execute(&self, _: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
                unreachable!()
            }
        }
        let mut reg = ToolRegistry::new();
        reg.register_mut(Arc::new(Named("zeta")));
        reg.register_mut(Arc::new(Named("alpha")));
        reg.register_mut(Arc::new(Named("mid")));
        let names: Vec<_> = reg.specs().into_iter().map(|s| s.name).collect();
        assert_eq!(names, vec!["alpha", "mid", "zeta"]);
        let names2: Vec<_> = reg.specs().into_iter().map(|s| s.name).collect();
        assert_eq!(names, names2, "specs() must be deterministic across calls");
    }
}
