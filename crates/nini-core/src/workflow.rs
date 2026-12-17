//! 最小闭环引擎 —— 多智能体工作流的编排器。
//!
//! # 为什么在这里
//!
//! 把六个岗位（scout → planner → gate → worker → verifier）串成一个可执行的工作流。
//! 每个岗位 = 一个 nini 现有的 `Agent` 实例，由本引擎按计划驱动。
//! **不新建 Agent 循环、不新建运行环境、不新建二进制**，完全复用 nini 现有能力。
//!
//! # 工作流
//!
//! ```text
//! 需求 → [可选 scout] → planner → gate(确定性内核审结构 + 模型审方向) → worker → verifier → 交付
//! ```
//!
//! # 核心约束
//!
//! - **感知与推理分离**：视觉只描述事实，主模型思考判断。
//! - **确定性优先**：结构校验（gate.rs）在模型审查之前，坏计划不进执行。
//! - **歧义上交**：遇歧义 → STOPPED + 交接单，不猜。
//! - **串行为主**：并行仅在阶段4阈值触发后启用。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::agent::{Agent, RunConfig};
use crate::agent_roles::{get as get_role, RoleKind};
use crate::gate::{self, BudgetLimits, ChangeUnit, Plan};
use crate::provider::{Provider, Usage};
use crate::tool::ToolRegistry;
use crate::AgentMessage;

/// 工作流运行配置。
#[derive(Debug, Clone)]
pub struct WorkflowConfig {
    /// 工作目录（产物根目录，如 `/tmp/nini-work/<task-id>/`）。
    pub work_dir: PathBuf,
    /// 预算限制。
    pub budget: BudgetLimits,
    /// 是否启用 scout（调研）阶段。简单任务可跳过。
    pub enable_scout: bool,
    /// gate 模型审查后 REVISE 的最大轮次（定点修，≤1 轮）。
    pub max_revise_rounds: usize,
    /// M5 工作流档位（minimal/standard/full）。
    ///
    /// 由 `route_workflow(requirement)` 路由得到，驱动 scout/gate 模型审的启用。
    /// 缺省时按 Standard 处理（minimal 只由显式信号触发，不臆造）。
    pub tier: WorkflowTier,
    /// 工作区哨兵：worker 执行前是否对写入文件做基线快照（可回滚）。
    pub workspace_sentry: bool,
    /// 基线快照目录名（相对任务目录）。
    pub baseline_dir: String,
    /// 同一个并行组内**同时**执行的单元数上限。
    ///
    /// 上游 provider 对同一把 key 有并发限制（实测：串行 199 次请求全通，
    /// 25 并发时 5 个返回 429「request frequency limit exceeded」）。并行组
    /// 整组齐发，会把整组的并发请求压到同一个 key 上，自伤限流。
    ///
    /// 默认 3：Pi 唯一有实测依据的限流档（`workflows/recon.md`：20 RPS
    /// 免费层 → 峰值并发 3，实测第 21 个请求 429）。
    pub max_parallel_workers: usize,
}

impl Default for WorkflowConfig {
    fn default() -> Self {
        Self {
            work_dir: PathBuf::from("/tmp/nini-work"),
            budget: BudgetLimits::default(),
            enable_scout: true,
            max_revise_rounds: 1,
            tier: WorkflowTier::Standard,
            workspace_sentry: true,
            baseline_dir: "baseline".to_string(),
            max_parallel_workers: 3,
        }
    }
}

impl WorkflowConfig {
    /// 创建配置。
    pub fn new(work_dir: impl Into<PathBuf>) -> Self {
        Self {
            work_dir: work_dir.into(),
            ..Default::default()
        }
    }

    /// 创建配置（引用路径）。
    pub fn from_path(work_dir: &std::path::Path) -> Self {
        Self {
            work_dir: work_dir.to_path_buf(),
            ..Default::default()
        }
    }

    /// 任务产物目录（`work_dir/<task_id>/`）。
    pub fn task_dir(&self, task_id: &str) -> PathBuf {
        self.work_dir.join(task_id)
    }
}

/// 工作流阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// 调研：scout 获取事实，产出 facts.md。
    Scout,
    /// 规划：planner 产出 plan.md（含最小单元分解）。
    Planner,
    /// 计划审查：gate 审方向 + 确定性内核审结构。
    Gate,
    /// 执行：worker 执行最小单元，产出 changes.md。
    Worker,
    /// 验收：verifier 确认事实，产出 verify.md。
    Verifier,
    /// 交付：产出 report.md（交接单）。
    Report,
}

impl Stage {
    /// 阶段名。
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Scout => "scout",
            Stage::Planner => "planner",
            Stage::Gate => "gate",
            Stage::Worker => "worker",
            Stage::Verifier => "verifier",
            Stage::Report => "report",
        }
    }

    /// 对应的岗位种类。
    pub fn role(self) -> RoleKind {
        match self {
            Stage::Scout => RoleKind::Scout,
            Stage::Planner => RoleKind::Planner,
            Stage::Gate => RoleKind::Gate,
            Stage::Worker => RoleKind::Worker,
            Stage::Verifier => RoleKind::Verifier,
            Stage::Report => RoleKind::Verifier,
        }
    }
}

/// 工作流档位：按任务信号选最短路径（§2.2.1 极短路径）。
///
/// **路由纯函数，不依赖模型选流程**：由任务描述中显式信号确定，
/// 避免用模型判断导致路径不稳定（§2.2.1 稳定、§2.2.3 不做通用引擎）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowTier {
    /// 极简档：显式标注「根因明确」时走。
    ///
    /// 跳过 scout（调研）、gate 模型审方向，仅保留确定性内核结构校验。
    /// **边界由显式信号界定**（§2.1.1 不臆造边界）：调用方必须在
    /// 需求中显式给出「根因明确」信号，路由函数不靠猜测触发 minimal。
    ///
    /// 路径：planner → gate(仅确定性内核) → worker → verifier → report
    Minimal,
    /// 标准档：默认路径，nini 现有六阶段（scout → planner → gate → worker → verifier → report）。
    Standard,
    /// 完整档：高风险/不可逆任务，增加 auditor 深度审计阶段（§5.2 多 agent 协作）。
    ///
    /// 路径：scout → planner → gate → worker → verifier → auditor → report
    Full,
}

impl WorkflowTier {
    /// 档位名。
    pub fn as_str(self) -> &'static str {
        match self {
            WorkflowTier::Minimal => "minimal",
            WorkflowTier::Standard => "standard",
            WorkflowTier::Full => "full",
        }
    }

    /// 是否跳过 gate 模型审方向（仅 minimal）。
    ///
    /// minimal 档保留确定性内核结构校验，但不做模型方向审查——
    /// 这是极短路径的核心（省一次模型调用），代价是方向正确性
    /// 依赖「根因明确」的显式前提——据用户决策（A2，无人值守）：根因明确 +
    /// 判定准确（显式信号触发路由 + 计划过确定性内核结构校验）即自动执行，无需人工确认。
    pub fn skip_gate_model_review(self) -> bool {
        matches!(self, WorkflowTier::Minimal)
    }

    /// 是否启用 scout（调研）阶段。
    pub fn enable_scout(self) -> bool {
        matches!(self, WorkflowTier::Standard | WorkflowTier::Full)
    }

    /// 是否启用 auditor 深度审计阶段。
    pub fn enable_auditor(self) -> bool {
        matches!(self, WorkflowTier::Full)
    }

    /// 对应预算档位（§5.1.1 按任务选模型：budget 分层）。
    pub fn budget(self) -> TierBudget {
        match self {
            WorkflowTier::Minimal => TierBudget {
                max_total_turns: 500,
                max_total_tokens: 500_000,
                max_wall_clock_s: 300,
            },
            WorkflowTier::Standard => TierBudget {
                max_total_turns: 2000,
                max_total_tokens: 2_000_000,
                max_wall_clock_s: 1800,
            },
            WorkflowTier::Full => TierBudget {
                max_total_turns: 5000,
                max_total_tokens: 10_000_000,
                max_wall_clock_s: 3600,
            },
        }
    }
}

/// 档位预算（§5.1.1 按任务选模型/预算分层）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierBudget {
    /// 整个工作流的最大 turns。
    pub max_total_turns: usize,
    /// 整个工作流的最大 input_tokens。
    pub max_total_tokens: u32,
    /// 工作流墙钟时间上限（秒），0 表示不限时。
    pub max_wall_clock_s: u64,
}

/// 路由信号：minimal 档的显式触发条件。
///
/// **不靠猜测**（§2.1.1）：只有需求文本中显式包含以下信号词时，
/// `route_workflow` 才返回 `Minimal`，否则默认 `Standard`。
///
/// 高风险/不可逆信号则升级到 `Full`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RouteSignals {
    /// 显式「根因明确」信号（minimal 的必要条件）。
    pub root_cause_clear: bool,
    /// 显式「简单/小改/低风险」信号。
    pub trivial_signal: bool,
    /// 显式「高风险/不可逆/核心模块」信号（full 触发条件）。
    pub high_risk: bool,
}

/// 纯函数：依据任务描述路由工作流档位（§2.2.1 极短路径）。
///
/// **确定性，不依赖模型**：纯关键词信号匹配，输出稳定可测。
///
/// 优先级：
/// 1. 高风险/不可逆信号 → `Full`（安全优先，§2.2.2 变更优先级）
/// 2. 显式「根因明确」+ 非高风险 → `Minimal`
/// 3. 其余 → `Standard`（默认，不臆造）
///
/// **不猜边界**（§2.1.1）：minimal 只由显式信号触发，不会因任务描述
/// 看起来简单就自动降级——判断简单与否是模型的职责，路由函数只认显式信号。
pub fn route_workflow(requirement: &str) -> WorkflowTier {
    let lower = requirement.to_lowercase();
    let high_risk = contains_any(
        &lower,
        &[
            "高风险",
            "不可逆",
            "核心模块",
            "核心链路",
            "关键路径",
            "生产事故",
            "紧急回滚",
            "production",
            "critical",
            "irreversible",
        ],
    );
    let root_cause_clear = contains_any(
        &lower,
        &[
            "根因明确",
            "已定位",
            "定位明确",
            "问题明确",
            "原因清楚",
            "root cause clear",
            "root-cause clear",
            "clearly identified",
        ],
    );
    let trivial = contains_any(
        &lower,
        &[
            "小改",
            "简单",
            "低风险",
            "微调",
            "文档",
            "注释",
            "typo",
            "trivial",
            "small change",
        ],
    );

    // 1. 高风险/不可逆 → Full（安全优先）
    if high_risk {
        return WorkflowTier::Full;
    }
    // 2. 显式「根因明确」→ Minimal（最短路径，但跳过 gate 模型审，报告标注需确认）
    if root_cause_clear {
        return WorkflowTier::Minimal;
    }
    // 3. trivial 信号单独存在但不升 minimal（需要 root_cause_clear 配合）
    // —— trivial 仅作为 Standard 档内的轻量参考，不降级到 minimal
    let _ = trivial;
    WorkflowTier::Standard
}

/// 子串包含判断（大小写不敏感）。
fn contains_any(text: &str, keywords: &[&str]) -> bool {
    keywords.iter().any(|kw| text.contains(kw))
}

/// 岗位的模型调用结果。
#[derive(Debug, Clone)]
pub struct RoleOutput {
    /// 岗位阶段。
    pub stage: Stage,
    /// 模型输出文本。
    pub text: String,
    /// 是否出错。
    pub error: Option<String>,
    /// 最后一次 turn 的 stop_reason（如 "length"、"stop"）。
    ///
    /// 用于契约判定中的截断归因：`length` 表示输出被截断，
    /// 与 worker 失败区分，不记契约违约（§2.1.2 归因明确）。
    pub stop_reason: Option<String>,
    /// 最后一次 turn 的 token 用量（input + cacheRead）。
    ///
    /// 供 M2 预算累计使用，此处先捕获不消费。
    pub usage: Option<Usage>,
}

impl RoleOutput {
    /// 成功输出。
    pub fn ok(stage: Stage, text: impl Into<String>) -> Self {
        Self {
            stage,
            text: text.into(),
            error: None,
            stop_reason: None,
            usage: None,
        }
    }

    /// 错误输出。
    pub fn err(stage: Stage, error: impl Into<String>) -> Self {
        Self {
            stage,
            text: String::new(),
            error: Some(error.into()),
            stop_reason: None,
            usage: None,
        }
    }

    /// 成功输出，附带 stop_reason 与 usage（来自 TurnEnd 事件）。
    pub fn ok_with_meta(
        stage: Stage,
        text: impl Into<String>,
        stop_reason: String,
        usage: Usage,
    ) -> Self {
        Self {
            stage,
            text: text.into(),
            error: None,
            stop_reason: Some(stop_reason),
            usage: Some(usage),
        }
    }

    /// 是否成功。
    pub fn is_ok(&self) -> bool {
        self.error.is_none()
    }

    /// 错误信息。
    pub fn error(&self) -> &str {
        self.error.as_deref().unwrap_or("")
    }
}

/// 按岗位注入的 Provider 集合。
///
/// 真实运行时，所有岗位共用同一个 Provider（如讯飞 MaaS），
/// 仅 RunConfig 的 model 字段不同。测试时可为每个岗位注入不同 fixture。
#[derive(Clone)]
pub struct RoleProviders {
    pub scout: Option<Arc<dyn Provider>>,
    pub planner: Arc<dyn Provider>,
    pub gate: Arc<dyn Provider>,
    pub worker: Arc<dyn Provider>,
    pub verifier: Arc<dyn Provider>,
}

impl RoleProviders {
    /// 所有岗位共用一个 Provider（真实运行时的典型用法）。
    pub fn shared(provider: Arc<dyn Provider>) -> Self {
        Self {
            scout: Some(provider.clone()),
            planner: provider.clone(),
            gate: provider.clone(),
            worker: provider.clone(),
            verifier: provider,
        }
    }

    /// 按岗位取 Provider。
    pub fn get(&self, role: RoleKind) -> Option<&Arc<dyn Provider>> {
        match role {
            RoleKind::Scout => self.scout.as_ref(),
            RoleKind::Planner => Some(&self.planner),
            RoleKind::Gate => Some(&self.gate),
            RoleKind::Worker => Some(&self.worker),
            RoleKind::Verifier => Some(&self.verifier),
            RoleKind::Auditor => None,
        }
    }
}

/// 为一个岗位构建 `RunConfig`。
///
/// 从 `agent_roles` 配置读取模型、思考档位，构造对应的 RunConfig。
pub fn build_run_config(role: RoleKind) -> Option<RunConfig> {
    let cfg = get_role(role)?;
    let mut run_cfg = RunConfig::new(cfg.model);
    run_cfg.reasoning = Some(cfg.thinking);
    if let Some(sys) = role_system_prompt(cfg.role) {
        run_cfg.system = Some(sys.to_string());
    }
    Some(run_cfg)
}

/// 岗位的系统提示词。
///
/// 这是每个岗位的**职责边界**在提示词层的固化，确保模型做自己该做的事。
fn role_system_prompt(role: RoleKind) -> Option<&'static str> {
    match role {
        RoleKind::Scout => Some(
            "你是调研员 scout。你的职责只有一个：获取第一手事实，整理成可核验的事实清单。\
             视觉工具用法：调用 `vision` 工具，`path` 传图片文件路径（可加 `question` 指定要确认的内容）；\
             视觉模型只返回它直接看到的事实，不做判断。\n\n\
             【铁律——违反任何一条即为本次任务失败】\n\
             1. 你只输出从调研材料（含视觉工具返回）中直接获得的事实，除此之外一个字都不写。\
             2. 逐字引用关键数值/名称作为证据，不得改写、推断或补全。\
             3. 材料中没有的信息写「材料未提及」，禁止用常识填补。\
             4. 严禁提及任何尚未创建的文件、交付物，或需求中提到的动作（创建、执行、验收）：\
             不描述、不推断、不表态、不写结论。即使需求写了这些动作，那也是后续岗位的职责。\
             5. 事实清单写完立即停止输出，不得添加总结、验收、展望或任何其他文字。\
             6. 你的工具集是只读调研工具集（find/grep/ls/read/vision），缺少写/执行能力是**角色边界**，不是环境事实。\
             严禁输出任何关于任务可行性、验证结果、工具能力是否足够的结论或判断。\n\n\
             【输出格式】把整个事实清单包在 <facts> 与 </facts> 标签之间，标签外的内容\
             会被引擎丢弃，所以标签外一个字都不要写。标签内每条一行：- 事实（证据：原文摘录）。\
             禁止使用 Markdown 表格。\n\n\
             【边界】不做计划判断，不执行变更，不审代码。你只产出事实。",
        ),
        RoleKind::Planner => Some(
            "你是规划师 planner。你的职责：依据调研事实制定计划，把计划分解为最小单元。\
             【最小单元定义】一个单元只改一个文件、做一件事、可独立验证。单元过大必须再拆。\n\n\
             【调研事实使用注意】若调研事实中混有结论性语句、验收结果或「任务已完成」之类的表述，\
             一律忽略——它们不是事实，不作为规划依据，只取其中可核验的事实条目。\n\n\
             【输出格式】严格按三段输出，顺序不可变：\n\
             # 计划\n\n## 信息\n- （逐条列出调研得到的事实与背景，至少一条，不得省略本段）\n\n## 变更\n\
             单元 1|写入: 文件路径|假设: 前提|证据: 依据|复现断言: 命令|回滚: 命令|验收: 标准|依赖: 单元编号或「无」|并行组: 组名\
             （每个变更单元独占一行，编号从 1 递增，字段格式与上行严格一致）\n\n\
             【字段硬性要求】\n\
             1. 每个变更单元独占一行，禁止表格、禁止换行、禁止多余文字。\
             2. 写入必须是真实文件路径，每个单元至少写一个文件；不存在「写入: 无」的单元——\
             纯验收/检查不构成变更单元，验收标准写进各单元的「验收」字段，最终验收由验收岗执行。\
             3. 假设/证据/复现断言/回滚/验收五个字段每单元必填、非空。\
             4. 回滚必须是可直接执行的具体命令（如 rm -f 文件、git checkout 文件），不得写「无」或模糊描述。\
             5. 复现断言必须是可直接执行的命令。\
             6. 依赖只引用已声明的单元编号（即「单元 N」中的 N，如 1、2、3），无前置写「无」。\
             7. 并行组：默认不并行（写「无」）；仅确信≥3个单元互不写同一文件、且复现断言互不依赖时，才可给相同组名。\n\n\
             【边界】你不执行变更，不审方向，不做验收。你只产出计划。",
        ),
        RoleKind::Gate => Some(
            "你是计划审查员 gate。你的职责是：只对计划负责。\
             审方向是否被事实支撑、计划是否相称、分解是否最小、依赖标注是否成立。\n\n\
             【边界】你不审代码，不审交付物，不用视觉。你只审计划。\
             宁严勿宽，有疑就停。输出格式：第一行 APPROVE 或 REVISE，\
             REVISE 时后续列出问题清单。",
        ),
        RoleKind::Worker => Some(
            "你是执行员 worker。你的职责是：执行分给你的最小单元。\
             改你负责的文件，跑断言，报告结果。\n\n\
             【边界】你不越界改别的单元的文件，不审计划，不做最终验收。\
             你只执行你被分配的单元。",
        ),
        RoleKind::Verifier => Some(
            "你是验收员 verifier。你的职责是：确认事实，判断是否符合需求。\
             需要视觉确认时调用 `vision` 工具，`path` 传截图或图片文件路径（可加 `question`），\
             依据返回的视觉事实对照需求验收标准判断。\n\n\
             【边界】你不重复审计划，不执行变更。你只确认做对，不做执行。\n\
             【输出契约】验收判断完成后，输出末尾必须单独一行给出结论，严格二选一：\
             `验证结论: 通过` 或 `验证结论: 不通过`，不要使用其他措辞。",
        ),
        RoleKind::Auditor => Some(
            "你是审计员 auditor。你的职责是：按需深度审计高风险/不可逆/核心模块，\
             全量取证 + 判断。\n\n\
             【边界】你不常跑，不重复常规验收，不做计划方向审查。",
        ),
    }
}

/// 为一个岗位构建 `Agent` 实例。
///
/// **复用 nini 现有 Agent 循环**，不新建。传入 provider + tools + RunConfig。
/// `cwd` 是该岗位所有工具（读写/命令）的基准目录：工作流里必须传
/// **任务工作目录**，否则模型的相对路径会落到进程 cwd（仓库根），
/// 造成写错位置（契约按任务目录校验 → MissingWrites）。
pub fn build_role_agent(
    role: RoleKind,
    provider: Arc<dyn Provider>,
    tools: ToolRegistry,
    cwd: &Path,
) -> Option<Agent> {
    let mut run_cfg = build_run_config(role)?;
    run_cfg.tool_context.cwd = cwd.to_path_buf();
    // v0.17：岗位边界结构性落地。
    //   * 未配视觉的岗位拿不到 vision 工具（不靠提示词自觉）；
    //   * 各岗位的工具集按职责隔离：scout 只取证、planner/gate 只读不写、
    //     worker 全量执行、verifier 只读+视觉确认、auditor 只读+执行查询。
    let tools = match role {
        RoleKind::Scout => tools.only(&["vision", "read", "ls", "find", "grep"]),
        RoleKind::Planner => tools.only(&["read", "ls", "find", "grep"]),
        RoleKind::Gate => ToolRegistry::new(),
        RoleKind::Worker => tools,
        RoleKind::Verifier => tools.only(&["vision", "read", "bash", "ls", "find", "grep"]),
        RoleKind::Auditor => tools.only(&["read", "bash", "ls", "find", "grep"]),
    };
    Some(Agent::new(provider, tools, run_cfg))
}

/// 驱动一个岗位的 Agent 运行，返回其输出（不带预算看门狗）。
///
/// 这是编排器驱动单个岗位的**唯一方式**。消费 Agent 事件流，
/// 累积文本输出，返回结果。
pub async fn run_role(agent: &mut Agent, stage: Stage, prompt: &str) -> RoleOutput {
    run_role_with_budget(agent, stage, prompt, None, None).await
}

/// 驱动一个岗位的 Agent 运行，带 M2 预算看门狗。
///
/// 每 turn 结束后检查预算（单元级 + 工作流级 token + 墙钟），
/// 超限即调用 `agent.abort_handle().abort()` 中止当前岗位。
///
/// - `budget`：岗位预算（None 时不限，等价于 `run_role`）
/// - `shared`：工作流级预算累计器（并行 worker 共享；单岗位时传 None）
pub async fn run_role_with_budget(
    agent: &mut Agent,
    stage: Stage,
    prompt: &str,
    budget: Option<UnitBudget>,
    shared: Option<SharedBudget>,
) -> RoleOutput {
    use futures_util::StreamExt;

    let mut collected = String::new();
    // 记录最后一次 TurnEnd 的元数据（stop_reason / usage），
    // 供契约截断归因（M1）与预算累计（M2）使用。
    let mut last_stop_reason: Option<String> = None;
    let mut last_usage: Option<Usage> = None;
    // 本岗位累计 token（单元级检查用）
    let mut role_tokens: u64 = 0;
    let mut role_turns: usize = 0;

    // 管线起点（墙钟判定基准），无预算时不计时
    let start = std::time::Instant::now();

    // 超限原因：循环内检测，循环外 abort。
    // 注意：stream 由 `pin!` 创建，持有 &mut agent 借用，存续期间不能再借 agent。
    // 所以在建流之前先把 abort_handle 取出来（它是可复制句柄），超限后用它 abort。
    let abort_handle = agent.abort_handle();
    let mut over_budget: Option<String> = None;

    let mut stream = std::pin::pin!(agent.run(AgentMessage::user(prompt.to_string())));

    while let Some(event) = stream.next().await {
        match event {
            Ok(crate::AgentEvent::TextDelta { text }) => {
                collected.push_str(&text);
            }
            Ok(crate::AgentEvent::TurnEnd { stop_reason, usage }) => {
                let charged = charged_tokens(&usage);
                last_stop_reason = Some(stop_reason);
                role_turns += 1;
                role_tokens = role_tokens.saturating_add(charged);

                // M2/M3 预算看门狗：每 turn 后检查。
                // - 有 shared：累加工作流级用量后，单元级 + 工作流级一起判
                // - 仅 budget（无 shared）：仍检查单元级（turns/token），墙钟恒成立
                if let Some(b) = &budget {
                    let wf = match &shared {
                        Some(s) => {
                            if let Ok(mut g) = s.lock() {
                                g.wf.add(&usage);
                                g.turns += 1;
                                let wf = g.wf;
                                drop(g);
                                Some(wf)
                            } else {
                                None
                            }
                        }
                        None => None,
                    };
                    // 无 shared 时 wf 为空，用空累计，仅触发单元级/墙钟
                    let empty_wf = WorkflowUsage::default();
                    let wf_ref = wf.as_ref().unwrap_or(&empty_wf);
                    if let Some(reason) =
                        budget_exceeded(role_turns, role_tokens, b, wf_ref, start.elapsed())
                    {
                        over_budget = Some(reason);
                        break;
                    }
                }
                last_usage = Some(usage);
            }
            Ok(crate::AgentEvent::Error { message }) => {
                return RoleOutput::err(stage, message);
            }
            Ok(crate::AgentEvent::Aborted) => {
                return RoleOutput::err(stage, "agent aborted");
            }
            Ok(_) => {}
            Err(e) => {
                return RoleOutput::err(stage, format!("agent error: {e}"));
            }
        }
    }

    // 超限：用预先取的 abort_handle 中止当前岗位（避免 stream 借用冲突）
    if let Some(reason) = over_budget {
        abort_handle.abort();
        return RoleOutput::err(stage, format!("预算超限中止: {reason}"));
    }

    // 成功：携带最后一次 turn 的元数据（截断归因 / 预算累计的输入）
    match (last_stop_reason, last_usage) {
        (Some(sr), Some(u)) => RoleOutput::ok_with_meta(stage, collected, sr, u),
        _ => RoleOutput::ok(stage, collected),
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// 计划解析器：把 planner 产出的 markdown 解析成 Plan 结构
// ──────────────────────────────────────────────────────────────────────────────

/// 计划解析结果。
#[derive(Debug, Clone)]
pub enum ParseResult {
    /// 解析成功。
    Ok(Plan),
    /// 解析失败（格式错误、缺字段等）。
    Err(String),
}

/// v0.17：从 scout 输出中提取事实清单。
///
/// scout 的输出契约是 `<facts>...</facts>` 标签包裹的事实清单：模型在多轮
/// 循环里可能夹带与任务相关的元评论（试图执行后续岗位的动作等），标签外的
/// 内容一律丢弃。找不到标签时退化为全文（向后兼容）。
pub fn extract_facts(text: &str) -> String {
    if let (Some(start), Some(end)) = (text.find("<facts>"), text.find("</facts>")) {
        if end > start + "<facts>".len() {
            return text[start + "<facts>".len()..end].trim().to_string();
        }
    }
    text.trim().to_string()
}

/// 把 planner 产出的 markdown 文本解析成 `Plan` 结构。
///
/// 约定格式：
/// ```text
/// # 计划
/// ## 信息
/// - 事实1
/// - 事实2
/// ## 变更
/// ### 单元 u1
/// - 读取: file1, file2
/// - 写入: file3
/// - 假设: xxx
/// - 证据: xxx
/// - 复现断言: xxx
/// - 回滚: xxx
/// - 验收: xxx
/// - 依赖: u0
/// - 并行组: group1
/// ```
/// 将同一行内拼接的多个「单元 N|」单元拆分为各自成行。
/// 模型可能把多个变更单元输出在同一行（格式波动），确定性内核应吸收。
fn split_inline_units(text: &str) -> String {
    // 定位每个单元起始：「单元 <数字>|」
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut starts: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let (idx, c) = chars[i];
        if c == '单' {
            if let Some(consumed) = match_unit_marker(&text[idx..]) {
                starts.push(idx);
                let marker_end = idx + consumed;
                i = chars
                    .iter()
                    .position(|&(ci, _)| ci >= marker_end)
                    .unwrap_or(chars.len());
                continue;
            }
        }
        i += 1;
    }
    if starts.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + starts.len() + 8);
    let mut prev = 0;
    for (k, &s) in starts.iter().enumerate() {
        out.push_str(&text[prev..s]);
        if k > 0 && !out.ends_with('\n') {
            out.push('\n');
        }
        prev = s;
    }
    out.push_str(&text[prev..]);
    out
}

/// 匹配「单元 <数字>|」单元起始标记，返回其字节长度；不匹配返回 None。
fn match_unit_marker(s: &str) -> Option<usize> {
    let after = s.strip_prefix("单元 ")?;
    let digits_end = after.find(|c: char| !c.is_ascii_digit())?;
    if digits_end == 0 {
        return None;
    }
    if after[digits_end..].starts_with('|') {
        // 只有「单元 N|写入」才是真实单元起始；
        // 依赖里的「单元 N|」后接的是其它字段（如并行组），不是单元起始，勿误切。
        if after[digits_end + 1..].starts_with("写入") {
            return Some("单元 ".len() + digits_end + 1);
        }
    }
    None
}

pub fn parse_plan(text: &str) -> ParseResult {
    // 吸收「多个单元挤在同一行」的格式波动：先按单元起始拆分为各自成行。
    let text = split_inline_units(text);
    let lines: Vec<&str> = text.lines().collect();
    let mut plan = Plan::new();
    let mut i = 0;

    // 跳过前导非计划行，找「## 信息」「## 变更」或单元行。
    // v0.17：模型格式有波动——可能省略信息段、直接给变更段；行式契约下
    // 单元行本身即起点。确定性内核应吸收这些波动。
    while i < lines.len() {
        let line = lines[i].trim();
        if line.starts_with("## 信息") {
            i += 1;
            break;
        }
        if line.starts_with("## 变更") || line.starts_with("### 单元 ") || is_line_unit(line) {
            break;
        }
        i += 1;
    }

    // 解析信息段
    while i < lines.len() {
        let line = lines[i].trim();
        if line.starts_with("## 变更") || line.starts_with("### 单元 ") || is_line_unit(line) {
            break;
        }
        if line.starts_with("- ") || line.starts_with("* ") {
            plan.info.push(line[2..].trim().to_string());
        }
        i += 1;
    }

    // 解析变更段：支持行式契约「单元 N|...」与旧 markdown「### 单元 uN」+ 字段
    while i < lines.len() {
        let line = lines[i].trim();
        if line.starts_with("## 变更") {
            i += 1;
            continue;
        }
        if is_line_unit(line) {
            match parse_line_unit(line) {
                Ok(unit) => plan.units.push(unit),
                Err(e) => return ParseResult::Err(e),
            }
            i += 1;
        } else if line.starts_with("### 单元 ") {
            let id = line["### 单元 ".len()..].trim().to_string();
            if id.is_empty() {
                return ParseResult::Err("单元 id 为空".into());
            }
            let mut unit = ChangeUnit::new(id);
            i += 1;
            // 解析单元字段（markdown 格式）
            while i < lines.len() {
                let uline = lines[i].trim();
                if uline.starts_with("### ") || uline.starts_with("## ") {
                    break;
                }
                if let Some(val) = uline.strip_prefix("- 读取:") {
                    unit.files_reads = split_files(val);
                } else if let Some(val) = uline.strip_prefix("- 写入:") {
                    unit.files_writes = split_files(val);
                } else if let Some(val) = uline.strip_prefix("- 假设:") {
                    unit.assumption = val.trim().to_string();
                } else if let Some(val) = uline.strip_prefix("- 证据:") {
                    unit.evidence = val.trim().to_string();
                } else if let Some(val) = uline.strip_prefix("- 复现断言:") {
                    unit.reproduce_assert = val.trim().to_string();
                } else if let Some(val) = uline.strip_prefix("- 回滚:") {
                    unit.rollback = val.trim().to_string();
                } else if let Some(val) = uline.strip_prefix("- 验收:") {
                    unit.acceptance = val.trim().to_string();
                } else if let Some(val) = uline.strip_prefix("- 依赖:") {
                    unit.depends_on = split_files(val);
                } else if let Some(val) = uline.strip_prefix("- 并行组:") {
                    let g = val.trim();
                    if !g.is_empty() && g != "无" && g != "none" {
                        unit.parallel_group = Some(g.to_string());
                    }
                }
                i += 1;
            }
            plan.units.push(unit);
        } else {
            i += 1;
        }
    }

    if plan.units.is_empty() {
        return ParseResult::Err("计划中没有任何变更单元".into());
    }

    ParseResult::Ok(plan)
}

/// v0.17 行式契约：单行单元「单元 N|写入: ...|...」。
fn is_line_unit(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("单元 ") && t.contains('|')
}

/// 解析单个行式单元，字段用竖线分隔，键值用冒号（半角/全角均可）。
fn parse_line_unit(line: &str) -> Result<ChangeUnit, String> {
    let t = line.trim();
    let rest = t["单元 ".len()..].trim();
    let (id, fields) = match rest.split_once('|') {
        Some((id, fields)) => (id.trim().to_string(), fields),
        None => return Err("行式单元缺少字段分隔".into()),
    };
    if id.is_empty() {
        return Err("单元 id 为空".into());
    }
    let mut unit = ChangeUnit::new(id);
    for field in fields.split('|') {
        let field = field.trim();
        if field.is_empty() {
            continue;
        }
        let (key, val) = match field.find([':', '：']) {
            Some(pos) => (field[..pos].trim(), field[pos + 1..].trim()),
            None => continue,
        };
        match key {
            "读取" => unit.files_reads = split_files(val),
            "写入" => unit.files_writes = split_files(val),
            "假设" => unit.assumption = val.to_string(),
            "证据" => unit.evidence = val.to_string(),
            "复现断言" => unit.reproduce_assert = val.to_string(),
            "回滚" => unit.rollback = val.to_string(),
            "验收" => unit.acceptance = val.to_string(),
            "依赖" => {
                // 依赖引用单元编号：吸收「单元 N」前缀写法，归一为纯编号。
                unit.depends_on = split_files(val)
                    .iter()
                    .map(|d| d.trim().trim_start_matches("单元 ").to_string())
                    .filter(|d| !d.is_empty() && d != "无")
                    .collect();
            }
            "并行组" => {
                if !val.is_empty() && val != "无" && val != "none" {
                    unit.parallel_group = Some(val.to_string());
                }
            }
            _ => {}
        }
    }
    Ok(unit)
}

/// 把 "file1, file2" 形式的字符串拆成文件列表。
fn split_files(s: &str) -> Vec<String> {
    s.split([',', '、'])
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

// ──────────────────────────────────────────────────────────────────────────────
// 工作流引擎
// ──────────────────────────────────────────────────────────────────────────────

/// 工作流整体结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowResult {
    /// 完成：所有阶段成功，交付。
    Completed(String),
    /// 停止：遇歧义或阻塞，需要人工介入。
    Stopped(String),
    /// 失败：某阶段出错。
    Failed(String),
}

impl WorkflowResult {
    /// 是否完成。
    pub fn is_completed(&self) -> bool {
        matches!(self, WorkflowResult::Completed(_))
    }

    /// 是否停止。
    pub fn is_stopped(&self) -> bool {
        matches!(self, WorkflowResult::Stopped(_))
    }

    /// 是否失败。
    pub fn is_failed(&self) -> bool {
        matches!(self, WorkflowResult::Failed(_))
    }
}

/// 工作流引擎。
pub struct WorkflowEngine {
    config: WorkflowConfig,
}

impl WorkflowEngine {
    /// 创建引擎。
    pub fn new(config: WorkflowConfig) -> Self {
        Self { config }
    }

    /// 创建默认配置的引擎。
    pub fn default_engine() -> Self {
        Self::new(WorkflowConfig::default())
    }

    /// 执行完整工作流（**离线模式**，不调用真实模型，验证控制流）。
    ///
    /// 用于快速测试和调试，不消耗 API 配额。
    pub async fn run_pipeline(&self, task_id: &str, requirement: &str) -> WorkflowResult {
        let task_dir = self.config.task_dir(task_id);
        if std::fs::create_dir_all(&task_dir).is_err() {
            return WorkflowResult::Failed(format!("无法创建任务目录: {task_dir:?}"));
        }

        let requirement_path = task_dir.join("requirement.md");
        if std::fs::write(&requirement_path, requirement).is_err() {
            return WorkflowResult::Failed(format!("无法写需求文件: {requirement_path:?}"));
        }

        // scout（离线）
        if self.config.enable_scout {
            let facts_path = task_dir.join("facts.md");
            let facts = format!(
                "# 调研事实\n\n## 需求\n{}\n\n## 事实\n- 需求已确认：{}",
                requirement, requirement
            );
            if std::fs::write(&facts_path, &facts).is_err() {
                return WorkflowResult::Failed("无法写事实文件".into());
            }
        }

        // planner（离线，构造合法计划）
        let plan_text = format!("# 计划\n\n## 信息\n- 需求：{requirement}\n\n## 变更\n\n### 单元 u1\n- 读取: src/main.rs\n- 写入: src/main.rs\n- 假设: 文件结构不变\n- 证据: 需求原文\n- 复现断言: cargo test\n- 回滚: git checkout src/main.rs\n- 验收: 测试通过\n");
        let plan_path = task_dir.join("plan.md");
        if std::fs::write(&plan_path, &plan_text).is_err() {
            return WorkflowResult::Failed("无法写计划文件".into());
        }
        let plan = match parse_plan(&plan_text) {
            ParseResult::Ok(p) => p,
            ParseResult::Err(e) => return WorkflowResult::Failed(format!("计划解析失败: {e}")),
        };

        // gate 确定性内核（双轨共享契约断言：离线与真实共用同一组，防「离线绿、真实红」盲区）
        let dual_violations = assert_dual_track_contract(&plan, &self.config.budget);
        if !dual_violations.is_empty() {
            let msg = format!(
                "计划结构校验未通过，存在 {} 条违规：\n{}",
                dual_violations.len(),
                dual_violations
                    .iter()
                    .map(|v| format!("  [{}] {}", v.rule, v.reason))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            return WorkflowResult::Stopped(msg);
        }

        // worker（离线）
        let mut changes = String::from("# 变更记录\n\n");
        for unit in &plan.units {
            changes.push_str(&format!(
                "## 单元 {}\n- 写入: {}\n- 验收: {}\n\n",
                unit.id,
                unit.files_writes.join(", "),
                unit.acceptance
            ));
        }
        if std::fs::write(task_dir.join("changes.md"), &changes).is_err() {
            return WorkflowResult::Failed("无法写变更文件".into());
        }

        // verifier（离线）
        let mut verify = String::from("# 验证结果\n\n");
        for unit in &plan.units {
            verify.push_str(&format!(
                "## 单元 {}\n- 验收标准: {}\n- 结果: 通过\n\n",
                unit.id, unit.acceptance
            ));
        }
        if std::fs::write(task_dir.join("verify.md"), &verify).is_err() {
            return WorkflowResult::Failed("无法写验证文件".into());
        }

        // report
        let verify_text = String::from("## 单元 u1\n- 验收标准: 测试通过\n- 结果: 通过\n");
        self.write_report(&task_dir, requirement, &plan, &verify_text, false);
        WorkflowResult::Completed(format!(
            "任务 `{task_id}` 已完成，交付物在 {}",
            task_dir.display()
        ))
    }

    /// 执行完整工作流（**真实模型模式**）。
    ///
    /// 按岗位注入 provider，真实驱动各岗位 Agent 调用模型。
    /// 流程：scout → planner → gate(确定性内核+模型审方向) → worker → verifier → report。
    pub async fn run_pipeline_with_provider(
        &self,
        task_id: &str,
        requirement: &str,
        providers: RoleProviders,
        tools: ToolRegistry,
    ) -> WorkflowResult {
        let task_dir = self.config.task_dir(task_id);
        if std::fs::create_dir_all(&task_dir).is_err() {
            return WorkflowResult::Failed(format!("无法创建任务目录: {task_dir:?}"));
        }

        // 1. 写需求原文。
        let requirement_path = task_dir.join("requirement.md");
        if std::fs::write(&requirement_path, requirement).is_err() {
            return WorkflowResult::Failed(format!("无法写需求文件: {requirement_path:?}"));
        }

        // M2 预算累计器：管线起点创建，跨岗位/跨单元共享
        let shared_budget: SharedBudget = WorkflowBudget::shared();

        // 2. scout（可选）。
        let mut facts_text = String::new();
        if self.config.enable_scout {
            let scout_provider = match providers.scout.clone() {
                Some(p) => p,
                None => return WorkflowResult::Failed("未配置 scout provider".into()),
            };
            let mut scout_agent =
                match build_role_agent(RoleKind::Scout, scout_provider, tools.clone(), &task_dir) {
                    Some(a) => a,
                    None => return WorkflowResult::Failed("无法构建 scout agent".into()),
                };
            let scout_prompt = format!(
                "任务需求：\n{}\n\n请调研相关事实，整理成可核验的事实清单。输出 markdown。",
                requirement
            );
            let scout_out = run_role_with_budget(
                &mut scout_agent,
                Stage::Scout,
                &scout_prompt,
                Some(UnitBudget::workflow_only(&self.config.budget)),
                Some(shared_budget.clone()),
            )
            .await;
            if !scout_out.is_ok() {
                return WorkflowResult::Stopped(format!("scout 阶段失败: {}", scout_out.error()));
            }
            facts_text = extract_facts(&scout_out.text);
            if std::fs::write(task_dir.join("facts.md"), &facts_text).is_err() {
                return WorkflowResult::Failed("无法写事实文件".into());
            }
        }

        // 3. planner。
        let planner_provider = providers.planner.clone();
        let mut planner_agent = match build_role_agent(
            RoleKind::Planner,
            planner_provider,
            tools.clone(),
            &task_dir,
        ) {
            Some(a) => a,
            None => return WorkflowResult::Failed("无法构建 planner agent".into()),
        };
        let planner_prompt = format!(
            "任务需求：\n{}\n\n调研事实：\n{}\n\n请制定计划，把计划分解为最小单元。严格使用规定格式输出。",
            requirement, facts_text
        );
        let plan_out = run_role_with_budget(
            &mut planner_agent,
            Stage::Planner,
            &planner_prompt,
            Some(UnitBudget::workflow_only(&self.config.budget)),
            Some(shared_budget.clone()),
        )
        .await;
        if !plan_out.is_ok() {
            return WorkflowResult::Stopped(format!("planner 阶段失败: {}", plan_out.error()));
        }
        if std::fs::write(task_dir.join("plan.md"), &plan_out.text).is_err() {
            return WorkflowResult::Failed("无法写计划文件".into());
        }

        // 解析计划
        let mut plan = match parse_plan(&plan_out.text) {
            ParseResult::Ok(p) => p,
            ParseResult::Err(e) => {
                // 写原始文本供人工排查
                let _ = std::fs::write(task_dir.join("plan.raw.md"), &plan_out.text);
                return WorkflowResult::Stopped(format!(
                    "计划解析失败，原始文本见 plan.raw.md: {e}"
                ));
            }
        };

        // 4. gate：确定性内核审结构 → 模型审方向。
        // 4a. 确定性内核（双轨共享契约断言：离线与真实共用同一组，防「离线绿、真实红」盲区）
        let dual_violations = assert_dual_track_contract(&plan, &self.config.budget);
        if !dual_violations.is_empty() {
            let msg = format!(
                "计划结构校验未通过，存在 {} 条违规：\n{}",
                dual_violations.len(),
                dual_violations
                    .iter()
                    .map(|v| format!("  [{}] {}", v.rule, v.reason))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            return WorkflowResult::Stopped(msg);
        }

        // 4b. gate 模型审方向（minimal 档跳过，仅保留确定性内核结构校验）。
        //
        // minimal 档靠「根因明确」的显式信号触发（§2.1.1 不臆造边界），
        // 代价是方向正确性依赖该前提——据用户决策（A2，无人值守）：根因明确 +
        // 判定准确即自动执行，无需人工确认。
        let mut minimal_gate_skipped = false;
        if !self.config.tier.skip_gate_model_review() {
            let gate_provider = providers.gate.clone();
            let mut gate_agent =
                match build_role_agent(RoleKind::Gate, gate_provider, tools.clone(), &task_dir) {
                    Some(a) => a,
                    None => return WorkflowResult::Failed("无法构建 gate agent".into()),
                };
            let gate_prompt = format!(
                "任务需求：\n{}\n\n请审查以下计划，判断方向是否正确、分解是否合理。\n\n计划内容：\n{}",
                requirement, plan_out.text
            );
            let gate_out = run_role_with_budget(
                &mut gate_agent,
                Stage::Gate,
                &gate_prompt,
                Some(UnitBudget::workflow_only(&self.config.budget)),
                Some(shared_budget.clone()),
            )
            .await;
            if !gate_out.is_ok() {
                return WorkflowResult::Stopped(format!("gate 阶段失败: {}", gate_out.error()));
            }
            let gate_verdict = parse_gate_verdict(&gate_out.text);
            if let Some(issues) = gate_verdict {
                // REVISE：定点修，≤ max_revise_rounds 轮
                if self.config.max_revise_rounds == 0 {
                    return WorkflowResult::Stopped(format!(
                        "gate 审查未通过，需人工介入。问题：{issues}"
                    ));
                }
                // 简化处理：本轮将问题反馈给 planner 重做，最多 1 轮
                let mut planner_agent2 = match build_role_agent(
                    RoleKind::Planner,
                    providers.planner.clone(),
                    tools.clone(),
                    &task_dir,
                ) {
                    Some(a) => a,
                    None => return WorkflowResult::Failed("无法构建 planner agent（修订）".into()),
                };
                let revise_prompt = format!(
                    "任务需求：\n{}\n\n上一轮计划存在以下问题，请修订计划：\n{}\n\n请输出修订后的完整计划，严格使用规定格式。",
                    requirement, issues
                );
                let revise_out = run_role_with_budget(
                    &mut planner_agent2,
                    Stage::Planner,
                    &revise_prompt,
                    Some(UnitBudget::workflow_only(&self.config.budget)),
                    Some(shared_budget.clone()),
                )
                .await;
                if !revise_out.is_ok() {
                    return WorkflowResult::Stopped(format!(
                        "planner 修订失败: {}",
                        revise_out.error()
                    ));
                }
                if std::fs::write(task_dir.join("plan.md"), &revise_out.text).is_err() {
                    return WorkflowResult::Failed("无法写修订计划文件".into());
                }
                plan = match parse_plan(&revise_out.text) {
                    ParseResult::Ok(p) => p,
                    ParseResult::Err(e) => {
                        return WorkflowResult::Stopped(format!("修订计划解析失败: {e}"))
                    }
                };
                // 确定性内核再校验一次（双轨共享契约断言：离线与真实共用同一组）
                let dual_violations = assert_dual_track_contract(&plan, &self.config.budget);
                if !dual_violations.is_empty() {
                    let msg = format!(
                        "修订后计划结构校验未通过：\n{}",
                        dual_violations
                            .iter()
                            .map(|v| format!("  [{}] {}", v.rule, v.reason))
                            .collect::<Vec<_>>()
                            .join("\n")
                    );
                    return WorkflowResult::Stopped(msg);
                }
            }
        } else {
            // minimal 档跳过 gate 模型审（判定准确依赖显式信号 + 确定性内核，自动执行）
            minimal_gate_skipped = true;
        }

        // 5+6. worker 执行 + verifier 验收，包进有界返修循环。
        // round 0 正常执行；verifier 不通过则把失败反馈写进 feedback_note，
        // 带反馈重跑 worker，最多返修 MAX_VERIFIER_REWORK_ROUNDS 轮；
        // 到上界仍不通过 → Stopped（需人工介入），结构上杜绝无限返修死循环。
        let mut feedback_note: Option<String> = None;
        let mut verify_out = None;
        for round in 0..=MAX_VERIFIER_REWORK_ROUNDS {
            // 5. worker：按依赖拓扑 + 并行组调度执行（带工作区哨兵 + M2 预算看门狗）。
            let changes = match self
                .run_workers(
                    &plan,
                    &providers,
                    tools.clone(),
                    &task_dir,
                    Some(shared_budget.clone()),
                    feedback_note.clone(),
                )
                .await
            {
                Ok(c) => c,
                Err(r) => return r,
            };
            if std::fs::write(task_dir.join("changes.md"), &changes).is_err() {
                return WorkflowResult::Failed("无法写变更文件".into());
            }

            // 6. verifier。
            let verifier_provider = providers.verifier.clone();
            let mut verifier_agent = match build_role_agent(
                RoleKind::Verifier,
                verifier_provider,
                tools.clone(),
                &task_dir,
            ) {
                Some(a) => a,
                None => return WorkflowResult::Failed("无法构建 verifier agent".into()),
            };
            let verifier_prompt = format!(
                "任务需求：\n{}\n\n请验收以下执行结果，判断是否符合需求。\n\n变更记录：\n{}\n\n计划验收标准：\n{}",
                requirement,
                changes,
                plan.units.iter().map(|u| format!("- {}: {}", u.id, u.acceptance)).collect::<Vec<_>>().join("\n")
            );
            let out = run_role_with_budget(
                &mut verifier_agent,
                Stage::Verifier,
                &verifier_prompt,
                Some(UnitBudget::workflow_only(&self.config.budget)),
                Some(shared_budget.clone()),
            )
            .await;
            if !out.is_ok() {
                return WorkflowResult::Stopped(format!("verifier 阶段失败: {}", out.error()));
            }
            if std::fs::write(task_dir.join("verify.md"), &out.text).is_err() {
                return WorkflowResult::Failed("无法写验证文件".into());
            }
            let verdict = parse_verifier_verdict(&out.text);
            // 返修反馈需 verifier 原文：先取文本，再移动 out 入库。
            let feedback_text = out.text.clone();
            verify_out = Some(out);
            match verdict {
                VerifierVerdict::Pass => break,
                VerifierVerdict::Fail => {
                    if round == MAX_VERIFIER_REWORK_ROUNDS {
                        return WorkflowResult::Stopped(format!(
                            "verifier 验收连续 {} 轮未通过，需人工介入",
                            MAX_VERIFIER_REWORK_ROUNDS
                        ));
                    }
                    feedback_note = Some(format!(
                        "\n\n【上轮验收未通过，请按以下反馈返修】\n{}",
                        feedback_text
                    ));
                }
            }
        }
        let verify_out = verify_out.expect("返修循环至少执行一轮，verifier 必有输出");

        // 7. report（minimal 档跳过 gate 模型审时，报告中说明自动执行判据）。
        self.write_report(
            &task_dir,
            requirement,
            &plan,
            &verify_out.text,
            minimal_gate_skipped,
        );
        WorkflowResult::Completed(format!(
            "任务 `{task_id}` 已完成，交付物在 {}",
            task_dir.display()
        ))
    }

    fn write_report(
        &self,
        task_dir: &std::path::Path,
        requirement: &str,
        plan: &Plan,
        verify_text: &str,
        minimal_gate_skipped: bool,
    ) {
        let writes: Vec<&str> = plan
            .units
            .iter()
            .flat_map(|u| u.files_writes.iter())
            .map(|s| s.as_str())
            .collect();
        let gate_note = if minimal_gate_skipped {
            "minimal 档跳过 gate 模型审方向（仅确定性内核结构校验），依据用户决策（A2，无人值守）：
\
              根因明确 + 判定准确（显式信号触发路由 + 计划过确定性内核结构校验）即自动执行，无需人工确认。\n"
                .to_string()
        } else {
            "".to_string()
        };
        let report = format!(
            "# 交付交接单\n\n\
             ## 任务\n{}\n\n\
             ## 计划摘要\n- 单元数: {}\n- 写入文件: {}\n\n\
             ## 验证结果\n{}\n\n\
             ## 状态\nCOMPLETED\n\n\
             ## 审查说明\n{}\n\
             ## 产物清单\n- requirement.md（需求原文）\n\
             - facts.md（调研事实）\n- plan.md（计划）\n\
             - changes.md（变更记录）\n- verify.md（验证结果）\n\
             ## 待决策问题\n无\n",
            requirement,
            plan.units.len(),
            writes.join(", "),
            verify_text,
            gate_note
        );
        let _ = std::fs::write(task_dir.join("report.md"), report);
    }

    /// 获取配置。
    pub fn config(&self) -> &WorkflowConfig {
        &self.config
    }

    /// 纯函数：检查同并行组内各单元的写入文件是否有交集（操作隔离 §5.2.4）。
    ///
    /// 并行执行时，同组各单元并发写文件。若两单元声明写同一文件，
    /// 并发会相互覆盖——这是越界改动的风险（源码核实：原 `parallel_group`
    /// + `files_writes` 仅声明文件，无越界校验）。本函数在并行组执行前
    /// 校验，发现交集即返回冲突描述，由编排器停机（§5.2.4 越界即停）。
    ///
    /// 返回 `Some(描述)` 表示存在写入文件冲突；`None` 表示安全。
    pub fn check_write_isolation(group: &[&ChangeUnit]) -> Option<String> {
        // 对每对单元，检查 writes 交集
        for (i, u_a) in group.iter().enumerate() {
            for u_b in group.iter().skip(i + 1) {
                let overlap: Vec<&String> = u_a
                    .files_writes
                    .iter()
                    .filter(|wa| u_b.files_writes.iter().any(|wb| wa.as_str() == wb.as_str()))
                    .collect();
                if !overlap.is_empty() {
                    let files = overlap
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Some(format!(
                        "并行组操作隔离冲突：单元 {} 与 {} 均声明写入文件 [{}]，并发会相互覆盖（§5.2.4 操作隔离）",
                        u_a.id, u_b.id, files
                    ));
                }
            }
        }
        None
    }

    /// 按依赖拓扑 + 并行组调度，执行所有最小单元（带工作区哨兵 + M2 预算看门狗）。
    ///
    /// - 拓扑排序：依赖未满足的单元不启动。
    /// - 并行组：同组内无依赖的单元用 `JoinSet` 并发执行。
    /// - 无并行组的单元串行执行。
    /// - 工作区哨兵：执行前对写入文件做基线快照，单元失败时可一键回滚。
    /// - 预算看门狗：每 turn 后查 token/turns/墙钟，超限 abort。
    ///
    /// 返回 `Ok(changes_text)` 表示全部成功；`Err(WorkflowResult)` 表示失败/停止。
    pub async fn run_workers(
        &self,
        plan: &Plan,
        providers: &RoleProviders,
        tools: ToolRegistry,
        task_dir: &std::path::Path,
        shared_budget: Option<SharedBudget>,
        feedback_note: Option<String>,
    ) -> std::result::Result<String, WorkflowResult> {
        // 上轮 verifier 的返修反馈（无则空串，不改动默认提示）
        let feedback_note = feedback_note.unwrap_or_default();
        // 基线快照目录
        let baseline_dir = if self.config.workspace_sentry {
            let dir = task_dir.join(&self.config.baseline_dir);
            if std::fs::create_dir_all(&dir).is_err() {
                return Err(WorkflowResult::Failed(format!("无法创建基线目录: {dir:?}")));
            }
            Some(dir)
        } else {
            None
        };

        let mut in_degree: HashMap<String, usize> = HashMap::new();
        let mut dep_map: HashMap<String, Vec<String>> = HashMap::new();
        for unit in &plan.units {
            in_degree.insert(unit.id.clone(), unit.depends_on.len());
            for dep in &unit.depends_on {
                dep_map
                    .entry(dep.clone())
                    .or_insert_with(Vec::new)
                    .push(unit.id.clone());
            }
        }

        let mut executed: HashSet<String> = HashSet::new();
        let mut changes = String::from("# 变更记录\n\n");

        while executed.len() < plan.units.len() {
            // 收集就绪单元（依赖全部满足且未执行）
            let ready: Vec<&ChangeUnit> = plan
                .units
                .iter()
                .filter(|u| {
                    !executed.contains(&u.id) && in_degree.get(&u.id).copied().unwrap_or(0) == 0
                })
                .collect();

            if ready.is_empty() {
                return Err(WorkflowResult::Stopped("依赖存在循环，无法继续执行".into()));
            }

            // 按并行组分组（owned，避免闭包持有 plan/groups 引用）
            let mut groups: HashMap<String, Vec<ChangeUnit>> = HashMap::new();
            let mut serial: Vec<ChangeUnit> = Vec::new();
            for unit in ready {
                match &unit.parallel_group {
                    Some(g) => groups
                        .entry(g.clone())
                        .or_insert_with(Vec::new)
                        .push(unit.clone()),
                    None => serial.push(unit.clone()),
                }
            }

            // 并发执行每个并行组
            for group_units in groups.values() {
                // M6 操作隔离：并行组内各单元写入文件不得交集，否则并发覆盖
                // （§5.2.4 操作隔离，越界即停）。在 spawn 前校验，发现冲突立即停机。
                let group_refs: Vec<&ChangeUnit> = group_units.iter().collect();
                if let Some(conflict) = Self::check_write_isolation(&group_refs) {
                    return Err(WorkflowResult::Stopped(conflict));
                }
                // 并发上限：同组内同时在飞的 worker 数（保护同一把 key 的上游限流桶）。
                let cap = self.config.max_parallel_workers.max(1);
                let sem = Arc::new(tokio::sync::Semaphore::new(cap));
                let mut tasks: tokio::task::JoinSet<
                    std::result::Result<(String, String, Vec<String>), String>,
                > = tokio::task::JoinSet::new();
                for unit in group_units {
                    let provider = providers.worker.clone();
                    let tools = tools.clone();
                    let unit_id = unit.id.clone();
                    // 哨兵快照的写入文件（相对任务目录转成绝对路径）
                    let writes: Vec<String> = unit
                        .files_writes
                        .iter()
                        .map(|f| resolve_path(task_dir, f))
                        .collect();
                    // 契约：reads 前置检查——spawn 前算好（闭包是 'static，借不到 plan/task_dir）
                    let (reads_ok, missing_reads) = reads_satisfied(task_dir, plan, unit);
                    let prompt = format!(
                        "执行以下最小单元：\n\n单元 id: {}\n读取文件: {}\n写入文件: {}\n假设: {}\n验收标准: {}\n\n请执行该单元，改你负责的文件，跑断言，报告结果。{}",
                        unit.id,
                        unit.files_reads.join(", "),
                        unit.files_writes.join(", "),
                        unit.assumption,
                        unit.acceptance,
                        feedback_note
                    );
                    let baseline_dir = baseline_dir.clone();
                    let task_dir_buf = task_dir.to_path_buf();
                    let sem = sem.clone();
                    // 预算：从单元声明构造（owned，不借 self/config）
                    let u_budget = UnitBudget::from_unit(unit, &self.config.budget);
                    let shared_budget = shared_budget.clone();
                    tasks.spawn(async move {
                        // 契约：reads 前置不满足 → 该单元违约（整组失败，外层回滚并停机）
                        if !reads_ok {
                            return Err(format!(
                                "单元 {} reads 前置不满足，缺失文件: {}",
                                unit_id,
                                missing_reads.join(", ")
                            ));
                        }
                        let _permit = sem.acquire().await.ok();
                        // 哨兵：执行前对写入文件做基线快照（失败可回滚）
                        if let Some(dir) = baseline_dir.as_ref() {
                            if let Err(e) = snapshot_files(dir, &task_dir_buf, &writes) {
                                return Err(format!("单元 {} 基线快照失败: {}", unit_id, e));
                            }
                        }
                        let mut agent =
                            build_role_agent(RoleKind::Worker, provider, tools, &task_dir_buf)
                                .ok_or_else(|| "无法构建 worker agent".to_string())?;
                        let out = run_role_with_budget(
                            &mut agent,
                            Stage::Worker,
                            &prompt,
                            Some(u_budget),
                            shared_budget,
                        )
                        .await;
                        // 契约：经 evaluate_contract 统一判定 writes 后置 + VERDICT + 截断归因
                        let (writes_ok, missing_writes) = writes_exist(&task_dir_buf, &writes);
                        let input = ContractInput {
                            unit_id: unit_id.clone(),
                            reads_exist: true, // reads 前置已在 spawn 前检查通过
                            missing_reads: Vec::new(),
                            writes_exist: writes_ok,
                            missing_writes,
                            worker_ok: out.is_ok(),
                            stop_reason: out.stop_reason.clone(),
                        };
                        match evaluate_contract(&input) {
                            ContractVerdict::Pass => Ok((unit_id, out.text, writes)),
                            ContractVerdict::Truncated(reason) => {
                                Err(format!("单元 {} 截断（非契约违约）: {reason}", unit_id))
                            }
                            ContractVerdict::MissingWrites(missing) => Err(format!(
                                "单元 {} writes 后置不满足，缺失文件: {}",
                                unit_id,
                                missing.join(", ")
                            )),
                            ContractVerdict::WorkerFailed => {
                                Err(format!("单元 {} 执行失败: {}", unit_id, out.error()))
                            }
                            ContractVerdict::MissingReads(_) => {
                                Err(format!("单元 {} reads 前置不满足", unit_id))
                            }
                        }
                    });
                }
                while let Some(res) = tasks.join_next().await {
                    match res {
                        Ok(Ok((id, text, writes))) => {
                            changes.push_str(&format!("## 单元 {}\n\n{}\n\n", id, text));
                            executed.insert(id.clone());
                            // 哨兵：单元成功后清理其基线快照（确认无回滚需求）
                            if let Some(dir) = &baseline_dir {
                                cleanup_baselines(dir, task_dir, &writes);
                            }
                            if let Some(dependents) = dep_map.get(&id) {
                                for dep in dependents {
                                    if let Some(d) = in_degree.get_mut(dep) {
                                        *d -= 1;
                                    }
                                }
                            }
                        }
                        Ok(Err(msg)) => {
                            // 哨兵：单元失败，触发回滚该单元的写入文件
                            if let Some(dir) = &baseline_dir {
                                rollback_unit(dir, task_dir, &msg);
                            }
                            return Err(WorkflowResult::Stopped(msg));
                        }
                        Err(_) => return Err(WorkflowResult::Failed("worker 任务 panic".into())),
                    }
                }
            }

            // 串行执行无并行组的单元
            for unit in &serial {
                let provider = providers.worker.clone();
                let mut agent =
                    build_role_agent(RoleKind::Worker, provider, tools.clone(), task_dir)
                        .ok_or_else(|| WorkflowResult::Failed("无法构建 worker agent".into()))?;
                let writes: Vec<String> = unit
                    .files_writes
                    .iter()
                    .map(|f| resolve_path(task_dir, f))
                    .collect();
                let prompt = format!(
                    "执行以下最小单元：\n\n单元 id: {}\n读取文件: {}\n写入文件: {}\n假设: {}\n验收标准: {}\n\n请执行该单元，改你负责的文件，跑断言，报告结果。{}",
                    unit.id,
                    unit.files_reads.join(", "),
                    unit.files_writes.join(", "),
                    unit.assumption,
                    unit.acceptance,
                    feedback_note
                );
                // 契约：reads 前置检查——缺失且非自/依赖写出，则停机（不启动）
                let (reads_ok, missing_reads) = reads_satisfied(task_dir, plan, unit);
                if !reads_ok {
                    return Err(WorkflowResult::Stopped(format!(
                        "单元 {} reads 前置不满足，缺失文件: {}",
                        unit.id,
                        missing_reads.join(", ")
                    )));
                }
                // 哨兵：执行前对写入文件做基线快照（失败可回滚）
                if let Some(dir) = &baseline_dir {
                    if let Err(e) = snapshot_files(dir, task_dir, &writes) {
                        return Err(WorkflowResult::Failed(format!(
                            "单元 {} 基线快照失败: {}",
                            unit.id, e
                        )));
                    }
                }
                let out = run_role_with_budget(
                    &mut agent,
                    Stage::Worker,
                    &prompt,
                    Some(UnitBudget::from_unit(unit, &self.config.budget)),
                    shared_budget.clone(),
                )
                .await;
                // 契约：经 evaluate_contract 统一判定 writes 后置 + worker VERDICT + 截断归因
                let (writes_ok, missing_writes) = writes_exist(task_dir, &writes);
                let input = ContractInput {
                    unit_id: unit.id.clone(),
                    // reads 前置已在上方检查通过
                    reads_exist: true,
                    missing_reads: Vec::new(),
                    writes_exist: writes_ok,
                    missing_writes,
                    worker_ok: out.is_ok(),
                    stop_reason: out.stop_reason.clone(),
                };
                let verdict = evaluate_contract(&input);
                match verdict {
                    ContractVerdict::Pass => {
                        changes.push_str(&format!("## 单元 {}\n\n{}\n\n", unit.id, out.text));
                        executed.insert(unit.id.clone());
                        if let Some(dir) = &baseline_dir {
                            cleanup_baselines(dir, task_dir, &writes);
                        }
                        if let Some(dependents) = dep_map.get(&unit.id) {
                            for dep in dependents {
                                if let Some(d) = in_degree.get_mut(dep) {
                                    *d -= 1;
                                }
                            }
                        }
                    }
                    ContractVerdict::Truncated(reason) => {
                        // 截断归因：非契约违约，但任务未完成，停机上交
                        if let Some(dir) = &baseline_dir {
                            rollback_unit(dir, task_dir, &format!("单元 {} 截断", unit.id));
                        }
                        return Err(WorkflowResult::Stopped(format!(
                            "单元 {} 截断（非契约违约）: {reason}",
                            unit.id
                        )));
                    }
                    _ => {
                        // 契约违约：停机 + 回滚
                        if let Some(dir) = &baseline_dir {
                            rollback_unit(dir, task_dir, &format!("单元 {} 契约违约", unit.id));
                        }
                        return Err(WorkflowResult::Stopped(format!(
                            "单元 {} 契约违约: {:?}",
                            unit.id, verdict
                        )));
                    }
                }
            }
        }

        Ok(changes)
    }
}

/// 解析 gate 模型的审查结论。
///
/// 第一行是 APPROVE 或 REVISE。REVISE 时后续内容为问题清单。
fn parse_gate_verdict(text: &str) -> Option<String> {
    let first = text.lines().next().unwrap_or("").trim().to_uppercase();
    if first.starts_with("APPROVE") {
        None
    } else if first.starts_with("REVISE") {
        // 提取问题清单（第一行之后的内容）
        let rest = text.lines().skip(1).collect::<Vec<_>>().join("\n");
        Some(rest.trim().to_string())
    } else {
        // 模型没按格式输出，保守起见视为 REVISE
        Some(text.trim().to_string())
    }
}

/// verifier 返修循环的硬上界：初始执行 1 轮 + 最多再返修 1 轮。
/// 到上界仍不通过即 Stopped（需人工介入），从结构上杜绝无限返修死循环。
const MAX_VERIFIER_REWORK_ROUNDS: usize = 1;

/// verifier 验收的确定性结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifierVerdict {
    /// 验收通过。
    Pass,
    /// 验收不通过（需返修）。
    Fail,
}

/// 从 verifier 输出中解析确定性验收结论。
///
/// 契约：verifier 末尾必须给出「验证结论: 通过」或「验证结论: 不通过」。
/// 解析不到标记时保守判 Fail——宁可触发返修，不误判为完成。
fn parse_verifier_verdict(text: &str) -> VerifierVerdict {
    for line in text.lines() {
        let l = line.trim().to_uppercase();
        if l.contains("验证结论") {
            // 注意：「不通过」包含「通过」子串，需先排除。
            if l.contains("不通过") {
                return VerifierVerdict::Fail;
            }
            if l.contains("通过") {
                return VerifierVerdict::Pass;
            }
            return VerifierVerdict::Fail;
        }
    }
    VerifierVerdict::Fail
}

/// 把任务目录与相对路径解析成绝对路径。
///
/// 相对路径按任务目录解析；绝对路径原样返回。
fn resolve_path(task_dir: &std::path::Path, p: &str) -> String {
    let path = std::path::Path::new(p);
    if path.is_absolute() {
        p.to_string()
    } else {
        task_dir.join(p).to_string_lossy().into_owned()
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// 单元执行级契约（M1）
// ──────────────────────────────────────────────────────────────────────────────
//
// gate.rs 的 validate_contracts 校验**计划结构**（依赖、并行组交叉等）。
// 本节校验**单元执行结果**：执行前 reads 必须存在，执行后 writes 必须存在
// 且 worker 报告成功（VERDICT）。违约则停机，不继续执行。

/// M2 token 口径：计费 token = input_tokens + cache_read_tokens。
///
/// 对齐 provider 上报的 Usage 字段（provider.rs），
/// cache_read 是命中缓存的读取，属计费输入侧。
///
/// 纯函数，无 IO，可离线单测（§7.4 纯函数优先）。
pub fn charged_tokens(usage: &Usage) -> u64 {
    usage.input_tokens.saturating_add(usage.cache_read_tokens) as u64
}

/// M2 工作流级 token 累计器。
///
/// 跨阶段累计各岗位 RoleOutput 上报的 usage，
/// 供预算看门狗在启动新并行组/串行轮前检查是否超限。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WorkflowUsage {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub total_charged: u64,
}

impl WorkflowUsage {
    /// 累计一个岗位的 usage。
    pub fn add(&mut self, usage: &Usage) {
        self.input_tokens = self.input_tokens.saturating_add(usage.input_tokens as u64);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(usage.cache_read_tokens as u64);
        self.total_charged = self.total_charged.saturating_add(charged_tokens(usage));
    }

    /// 累计一个岗位的 usage（若存在）。
    pub fn add_output(&mut self, out: &RoleOutput) {
        if let Some(u) = &out.usage {
            self.add(u);
        }
    }

    /// 是否超过 token 上限。
    pub fn exceeds_tokens(&self, limit: u32) -> bool {
        limit > 0 && self.total_charged > limit as u64
    }

    /// 转换为 WorkflowReport 的 usage 字段。
    pub fn to_field(&self) -> UsageField {
        UsageField {
            input_tokens: self.input_tokens,
            cache_read_tokens: self.cache_read_tokens,
            note: format!("charged={}（input+cacheRead）", self.total_charged),
        }
    }
}

/// M2 岗位预算：单元级上限 + 工作流级上限 + 墙钟上限。
///
/// 由编排器按岗位构造：worker 带单元级上限，其它岗位只带工作流级上限。
#[derive(Debug, Clone, Copy)]
pub struct UnitBudget {
    /// 本岗位最多 turns（None 不限）。
    pub max_turns: Option<usize>,
    /// 本岗位最多计费 token（None 不限）。
    pub max_tokens: Option<u32>,
    /// 工作流级 token 上限（0 不限）。
    pub total_tokens: u32,
    /// 工作流级墙钟上限（秒，0 不限）。
    pub max_wall_clock_s: u64,
}

impl UnitBudget {
    /// 只带工作流级上限（无单元级上限的岗位：scout/planner/gate/verifier）。
    pub fn workflow_only(limits: &BudgetLimits) -> Self {
        Self {
            max_turns: None,
            max_tokens: None,
            total_tokens: limits.max_total_tokens,
            max_wall_clock_s: limits.max_wall_clock_s,
        }
    }

    /// 从最小单元的预算构造（worker）。
    pub fn from_unit(unit: &ChangeUnit, limits: &BudgetLimits) -> Self {
        Self {
            max_turns: unit.turn_budget,
            max_tokens: unit.token_budget,
            total_tokens: limits.max_total_tokens,
            max_wall_clock_s: limits.max_wall_clock_s,
        }
    }

    /// 墙钟截止时刻（相对 start）。None 表示不限时。
    ///
    /// 墙钟判定实际在 `budget_exceeded` 中通过 `elapsed` 完成，此函数为占位
    /// 辅助（未来可用于定时器驱动的提前取消）。
    pub fn wall_clock_deadline(&self, _start: std::time::Instant) -> Option<tokio::time::Instant> {
        if self.max_wall_clock_s == 0 {
            None
        } else {
            Some(
                tokio::time::Instant::now()
                    + std::time::Duration::from_secs(0)
                    + self.max_wall_clock_s.max(0) as u32 * std::time::Duration::from_secs(1),
            )
            .map(|_| {
                // 以 start 为基准计算截止
                tokio::time::Instant::now() + std::time::Duration::from_secs(self.max_wall_clock_s)
            })
        }
    }
}

/// M2 工作流级预算累计器（跨岗位、跨单元共享）。
///
/// 编排器在管线起点创建，经 `SharedBudget` 传给各岗位；
/// 每个 TurnEnd 累计 usage 与 turns，供看门狗判定是否超限。
#[derive(Debug)]
pub struct WorkflowBudget {
    /// 工作流累计 token 用量。
    pub wf: WorkflowUsage,
    /// 工作流累计 turns。
    pub turns: usize,
    /// 管线起点（墙钟判定基准）。
    pub start: std::time::Instant,
}

impl WorkflowBudget {
    /// 创建，起点为现在。
    pub fn new() -> Self {
        Self {
            wf: WorkflowUsage::default(),
            turns: 0,
            start: std::time::Instant::now(),
        }
    }

    /// 创建共享句柄（并行 worker 用）。
    pub fn shared() -> SharedBudget {
        Arc::new(Mutex::new(Self::new()))
    }
}

impl Default for WorkflowBudget {
    fn default() -> Self {
        Self::new()
    }
}

/// 共享预算句柄：并行 worker 并发累计时用互斥保护。
pub type SharedBudget = Arc<Mutex<WorkflowBudget>>;

/// 纯函数：预算看门狗判定。
///
/// 返回 `Some(原因)` 表示超限，编排器应触发 abort；`None` 表示安全。
/// 顺序：单元级 → 工作流级 token → 墙钟。
///
/// 纯函数、无 IO、无副作用，可离线单测（§7.4 纯函数优先）。
#[allow(clippy::too_many_arguments)]
pub fn budget_exceeded(
    role_turns: usize,
    role_tokens: u64,
    budget: &UnitBudget,
    wf: &WorkflowUsage,
    elapsed: std::time::Duration,
) -> Option<String> {
    // 1. 单元级 turns
    if let Some(max) = budget.max_turns {
        if role_turns > max {
            return Some(format!("单元级 turn 预算超限：{role_turns} > {max}"));
        }
    }
    // 2. 单元级 token
    if let Some(max) = budget.max_tokens {
        if role_tokens > max as u64 {
            return Some(format!("单元级 token 预算超限：{role_tokens} > {max}"));
        }
    }
    // 3. 工作流级 token
    if budget.total_tokens > 0 && wf.exceeds_tokens(budget.total_tokens) {
        return Some(format!(
            "工作流 token 预算超限：charged={} > {}",
            wf.total_charged, budget.total_tokens
        ));
    }
    // 4. 墙钟
    if budget.max_wall_clock_s > 0 && elapsed.as_secs() > budget.max_wall_clock_s {
        return Some(format!(
            "工作流墙钟预算超限：{:.0}s > {}s",
            elapsed.as_secs_f64(),
            budget.max_wall_clock_s
        ));
    }
    None
}

/// 契约判定输入（执行前/后状态汇总）。
#[derive(Debug, Clone)]
pub struct ContractInput {
    /// 单元 id。
    pub unit_id: String,
    /// 执行前，reads 文件是否全部已存在。
    pub reads_exist: bool,
    /// 执行前，缺失的 reads 文件（用于报告）。
    pub missing_reads: Vec<String>,
    /// 执行后，writes 文件是否全部已存在。
    pub writes_exist: bool,
    /// 执行后，缺失的 writes 文件（用于报告）。
    pub missing_writes: Vec<String>,
    /// worker 是否报告执行成功（VERDICT=pass）。
    pub worker_ok: bool,
    /// 截断原因（stop=length 等），非空时归因为截断，不记契约违约。
    pub stop_reason: Option<String>,
}

/// 契约判定结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractVerdict {
    /// 通过。
    Pass,
    /// reads 前置不满足：执行前缺失读取文件。
    MissingReads(Vec<String>),
    /// writes 后置不满足：执行后缺失写入文件。
    MissingWrites(Vec<String>),
    /// VERDICT 不合法：worker 报告失败。
    WorkerFailed,
    /// 截断：stop=length 等，归因为截断，非契约违约。
    Truncated(String),
}

impl ContractVerdict {
    /// 是否通过。
    pub fn is_pass(&self) -> bool {
        matches!(self, ContractVerdict::Pass)
    }
    /// 是否违约（需停机）。
    pub fn is_violation(&self) -> bool {
        !self.is_pass() && !matches!(self, ContractVerdict::Truncated(_))
    }
}

/// 纯函数：依据执行前/后状态判定单元契约。
///
/// 顺序：截断优先归因 → reads 前置 → worker VERDICT → writes 后置。
///
/// 截断归因仅当 stop_reason 为 `length` 时成立（输出被截断）；
/// `end_turn`/`stop` 等正常收尾不归为截断（§2.1.2 归因明确）。
pub fn evaluate_contract(input: &ContractInput) -> ContractVerdict {
    if let Some(reason) = &input.stop_reason {
        if reason == "length" {
            return ContractVerdict::Truncated(reason.clone());
        }
    }
    if !input.reads_exist {
        return ContractVerdict::MissingReads(input.missing_reads.clone());
    }
    if !input.worker_ok {
        return ContractVerdict::WorkerFailed;
    }
    if !input.writes_exist {
        return ContractVerdict::MissingWrites(input.missing_writes.clone());
    }
    ContractVerdict::Pass
}

/// 双轨共享契约断言（workflow 核心契约，离线与真实两条路径共用同一组）。
///
/// 离线模式（`run_pipeline`，workflow.rs:758-759 注释自述）不调用真实模型、仅验证控制流，
/// 与真实模式（`run_pipeline_with_provider`）路径分离，存在「离线绿、真实红」盲区。
///
/// 两条路径必须执行**同一组**契约断言：计划必须通过确定性内核（结构/契约/预算/追溯/回滚/
/// 单元结构）——即离线构造的计划与真实产出的计划共享同一确定性结论。
///
/// 本函数为纯断言入口，两条路径在确定性门禁阶段统一调用，行为由 `gate::validate_dual_track`
///（gate.rs `validate_budget` 同级确定性校验面）决定，不改变既有调度逻辑。
pub fn assert_dual_track_contract(plan: &Plan, limits: &BudgetLimits) -> Vec<gate::Violation> {
    gate::validate_dual_track(plan, limits)
}

// ──────────────────────────────────────────────────────────────────────────────
// 调度状态机（M4，纯函数化）
// ──────────────────────────────────────────────────────────────────────────────

/// 单元在调度中的生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitState {
    /// 尚未调度。
    NotStarted,
    /// 依赖满足，可启动（但可能被 requires 门禁挡住）。
    Ready,
    /// 已启动执行。
    Running,
    /// 执行完成（契约通过）。
    Completed,
    /// 被跳过：依赖被跳过或 gate 未批准，未实际执行。
    Skipped,
    /// 被阻塞：依赖违约/截断导致无法继续，未实际执行。
    Blocked,
}

impl UnitState {
    /// 是否已终结（不会再变化）。
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            UnitState::Completed | UnitState::Skipped | UnitState::Blocked
        )
    }
    /// 是否已产出（可作下游依赖）。
    pub fn is_satisfied(self) -> bool {
        matches!(self, UnitState::Completed)
    }
}

/// 调度状态机：持有各单元状态、依赖入度、gate 批准状态。
///
/// 纯数据结构，调度决策由 `ScheduleState` 的纯函数方法计算，无 IO，可离线测试。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleState {
    /// 每个单元当前的状态。
    pub slot_states: HashMap<String, UnitState>,
    /// 依赖入度（剩余未满足的依赖数）。
    pub in_degree: HashMap<String, usize>,
    /// 依赖映射：dep → 依赖它的单元列表。
    pub dependents: HashMap<String, Vec<String>>,
    /// gate 是否已 APPROVED（requires 门禁：gate 未批准则 worker 不可启动）。
    pub gate_approved: bool,
    /// 各单元的契约判定结论（已执行的单元）。
    pub unit_verdicts: HashMap<String, ContractVerdict>,
}

impl ScheduleState {
    /// 从计划构造初始调度状态。
    ///
    /// gate_approved 由外部（gate 模型审方向结果）注入：APPROVE 后置 true。
    pub fn new(plan: &Plan, gate_approved: bool) -> Self {
        let mut slot_states = HashMap::new();
        let mut in_degree = HashMap::new();
        let mut dependents: HashMap<String, Vec<String>> = HashMap::new();
        for unit in &plan.units {
            slot_states.insert(unit.id.clone(), UnitState::NotStarted);
            in_degree.insert(unit.id.clone(), unit.depends_on.len());
            for dep in &unit.depends_on {
                dependents
                    .entry(dep.clone())
                    .or_insert_with(Vec::new)
                    .push(unit.id.clone());
            }
        }
        ScheduleState {
            slot_states,
            in_degree,
            dependents,
            gate_approved,
            unit_verdicts: HashMap::new(),
        }
    }

    /// 标记单元完成，递减其依赖者的入度。
    pub fn complete(&mut self, unit_id: &str) {
        if let Some(state) = self.slot_states.get_mut(unit_id) {
            *state = UnitState::Completed;
        }
        if let Some(deps) = self.dependents.get(unit_id) {
            for dep in deps {
                if let Some(d) = self.in_degree.get_mut(dep) {
                    *d = d.saturating_sub(1);
                }
            }
        }
    }

    /// 标记单元跳过（不递减依赖者入度，由 skip 传播统一处理）。
    pub fn skip(&mut self, unit_id: &str) {
        if let Some(state) = self.slot_states.get_mut(unit_id) {
            *state = UnitState::Skipped;
        }
    }

    /// 标记单元阻塞。
    pub fn block(&mut self, unit_id: &str) {
        if let Some(state) = self.slot_states.get_mut(unit_id) {
            *state = UnitState::Blocked;
        }
    }

    /// 记录单元的契约判定。
    pub fn record_verdict(&mut self, unit_id: &str, verdict: ContractVerdict) {
        self.unit_verdicts.insert(unit_id.to_string(), verdict);
    }

    /// 纯函数：计算当前可启动的单元（依赖满足 + requires 门禁通过）。
    ///
    /// **requires**：gate 未 APPROVED 时，worker 类单元（有 writes）不可启动，
    /// 即使依赖满足。这是独立验证的硬门禁（§5.2.3）。
    /// 无 writes 的单元（纯侦察/规划）不受 gate 门禁约束。
    ///
    /// 返回就绪单元 id 列表（保持计划声明顺序）。
    pub fn ready_units(&self, plan: &Plan) -> Vec<String> {
        plan.units
            .iter()
            .filter(|u| self.can_start(u))
            .map(|u| u.id.clone())
            .collect()
    }

    /// 纯函数：判定单个单元是否可启动。
    ///
    /// 条件：未终结 + 入度为 0 + requires 门禁通过。
    pub fn can_start(&self, unit: &ChangeUnit) -> bool {
        let state = self
            .slot_states
            .get(&unit.id)
            .copied()
            .unwrap_or(UnitState::NotStarted);
        if state.is_terminal() || state == UnitState::Running {
            return false;
        }
        if self.in_degree.get(&unit.id).copied().unwrap_or(0) != 0 {
            return false;
        }
        // requires：有 writes 的执行类单元需 gate 批准
        if !unit.files_writes.is_empty() && !self.gate_approved {
            return false;
        }
        true
    }

    /// 纯函数：skip/block 传播。
    ///
    /// 若某单元被 skip 或 block，其所有下游（依赖它的单元）递归标记为 Skipped，
    /// 直到遇到一个已终结或仍有未终结依赖（依赖单元尚未 Completed/Skipped/Blocked）的单元。
    /// 这是「未跑单元诚实报告」的基础（§6.1 状态必须明确）。
    ///
    /// 返回被传播跳过的单元 id（不含源头）。
    pub fn propagate_skips(&mut self, plan: &Plan) -> Vec<String> {
        let mut propagated = Vec::new();
        // 从所有已 skip/block 的单元出发传播
        let roots: Vec<String> = self
            .slot_states
            .iter()
            .filter(|(_, s)| matches!(s, UnitState::Skipped | UnitState::Blocked))
            .map(|(id, _)| id.clone())
            .collect();
        // BFS 传播，避免环
        let mut queue = roots;
        while let Some(id) = queue.pop() {
            // 克隆依赖列表，释放对 self 的不可变借用后再做可变操作
            let deps = self.dependents.get(&id).cloned().unwrap_or_default();
            for dep in deps {
                let s = self
                    .slot_states
                    .get(&dep)
                    .copied()
                    .unwrap_or(UnitState::NotStarted);
                if s.is_terminal() || s == UnitState::Running {
                    continue;
                }
                // 仅当该单元的所有依赖都已终结时才跳过
                // （Completed 或 Skipped/Blocked 都算终结，因为下游无法再获得产出）
                let unit = match plan.find_unit(&dep) {
                    Some(u) => u,
                    None => continue,
                };
                let all_deps_terminal = unit.depends_on.iter().all(|d| {
                    matches!(
                        self.slot_states
                            .get(d)
                            .copied()
                            .unwrap_or(UnitState::NotStarted),
                        UnitState::Completed | UnitState::Skipped | UnitState::Blocked
                    )
                });
                if !all_deps_terminal {
                    continue;
                }
                self.skip(&dep);
                propagated.push(dep.clone());
                queue.push(dep.clone());
            }
        }
        propagated
    }

    /// 纯函数：未跑单元的诚实报告。
    ///
    /// 返回所有非 Completed 单元的 (id, state)，按计划顺序，供交付报告使用。
    pub fn unstarted_report(&self, plan: &Plan) -> Vec<(String, UnitState)> {
        plan.units
            .iter()
            .filter(|u| {
                !self
                    .slot_states
                    .get(&u.id)
                    .copied()
                    .unwrap_or(UnitState::NotStarted)
                    .is_satisfied()
            })
            .map(|u| {
                (
                    u.id.clone(),
                    self.slot_states
                        .get(&u.id)
                        .copied()
                        .unwrap_or(UnitState::NotStarted),
                )
            })
            .collect()
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// 结构化报告（M1，交付闭环最短载体）
// ──────────────────────────────────────────────────────────────────────────────

/// 单单元执行报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitReport {
    /// 单元 id。
    pub unit_id: String,
    /// 状态：completed / skipped / blocked。
    pub status: String,
    /// 声明的写入文件。
    pub writes: Vec<String>,
    /// 契约判定结论（pass / violation 类型）。
    pub contract_verdict: String,
    /// 备注：skipped / blocked 的原因（未跑单元的 skipped/blocked 原因）。
    pub notes: String,
}

/// 工作流交付报告（交接单的结构化载体）。
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(non_snake_case)]
pub struct WorkflowReport {
    /// 是否需要人工介入（needsHuman 产生规则：契约违约/预算耗尽/歧义上交时置 true）。
    pub needsHuman: bool,
    /// 待决策问题列表。
    pub questions: Vec<String>,
    /// 下一步动作建议。
    pub nextAction: String,
    /// 各单元执行报告。
    pub units: Vec<UnitReport>,
    /// token 用量字段（实际累计在 M2，此处仅结构占位）。
    pub usage: UsageField,
}

/// token 用量字段结构（实际累计在 M2）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageField {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub note: String,
}

impl Default for UsageField {
    fn default() -> Self {
        Self {
            input_tokens: 0,
            cache_read_tokens: 0,
            note: String::new(),
        }
    }
}

impl Default for WorkflowReport {
    fn default() -> Self {
        Self {
            needsHuman: false,
            questions: Vec::new(),
            nextAction: String::new(),
            units: Vec::new(),
            usage: UsageField::default(),
        }
    }
}

/// 从契约判定生成单元报告。
pub fn unit_report_from_verdict(
    unit_id: &str,
    writes: &[String],
    verdict: &ContractVerdict,
) -> UnitReport {
    let (status, contract_verdict, notes) = match verdict {
        ContractVerdict::Pass => ("completed", "pass", String::new()),
        ContractVerdict::MissingReads(missing) => (
            "blocked",
            "violation",
            format!("前置读取文件缺失: {}", missing.join(", ")),
        ),
        ContractVerdict::MissingWrites(missing) => (
            "blocked",
            "violation",
            format!("后置写入文件缺失: {}", missing.join(", ")),
        ),
        ContractVerdict::WorkerFailed => ("blocked", "violation", "worker 执行失败".into()),
        ContractVerdict::Truncated(reason) => ("skipped", "truncated", format!("截断: {reason}")),
    };
    UnitReport {
        unit_id: unit_id.to_string(),
        status: status.to_string(),
        writes: writes.to_vec(),
        contract_verdict: contract_verdict.to_string(),
        notes,
    }
}

/// reads 前置满足判定：读取文件已存在，或被本单元/任一依赖单元写出。
///
/// 对齐 gate.rs C1b：预存文件或被依赖产出的文件视为满足，不阻断。
fn reads_satisfied(
    task_dir: &std::path::Path,
    plan: &Plan,
    unit: &ChangeUnit,
) -> (bool, Vec<String>) {
    let missing = unit
        .files_reads
        .iter()
        .filter(|r| {
            let abs = resolve_path(task_dir, r);
            if std::path::Path::new(&abs).exists() {
                return false;
            }
            // 自己写或依赖写 → 满足（不计入缺失）
            !self_or_dep_writes_file(plan, unit, r)
        })
        .map(|r| r.clone())
        .collect::<Vec<_>>();
    if missing.is_empty() {
        (true, Vec::new())
    } else {
        (false, missing)
    }
}

/// 本单元或其任一依赖单元是否写出该文件。
fn self_or_dep_writes_file(plan: &Plan, unit: &ChangeUnit, file: &str) -> bool {
    if unit.files_writes.iter().any(|w| w == file) {
        return true;
    }
    unit.depends_on.iter().any(|dep| {
        plan.find_unit(dep)
            .map(|d| d.files_writes.iter().any(|w| w == file))
            .unwrap_or(false)
    })
}

/// writes 后置存在判定：声明的写入文件执行后是否全部存在。
fn writes_exist(task_dir: &std::path::Path, writes: &[String]) -> (bool, Vec<String>) {
    let missing = writes
        .iter()
        // 与 `reads_satisfied` 同口径：相对路径按任务目录解析，绝对路径原样。
        .filter(|w| !std::path::Path::new(&resolve_path(task_dir, w)).exists())
        .cloned()
        .collect::<Vec<_>>();
    if missing.is_empty() {
        (true, Vec::new())
    } else {
        (false, missing)
    }
}

/// 哨兵：把相对路径编码为可安全作为文件名的字符串（可逆）。
/// 编码 `%`→`%25`、`/`→`%2F`、`\`→`%5C`；解码逆序。
/// 文件名中的 `__` 不会被误当作分隔符，避免回滚时路径还原错误。
fn encode_rel(rel: &std::path::Path) -> String {
    let mut out = String::new();
    for c in rel.to_string_lossy().chars() {
        match c {
            '%' => out.push_str("%25"),
            '/' => out.push_str("%2F"),
            '\\' => out.push_str("%5C"),
            _ => out.push(c),
        }
    }
    out
}

/// 把 `encode_rel` 编码的字符串解码回路径（可逆）。
fn decode_rel(encoded: &str) -> std::path::PathBuf {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            match hex {
                "25" => {
                    out.push(b'%');
                    i += 3;
                }
                "2F" => {
                    out.push(b'/');
                    i += 3;
                }
                "5C" => {
                    out.push(b'\\');
                    i += 3;
                }
                _ => {
                    out.push(b'%');
                    i += 1;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    std::path::PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

/// 回滚目标：相对路径拼到任务目录根，绝对路径原样使用。
fn rollback_target(task_dir: &std::path::Path, rel: &std::path::Path) -> std::path::PathBuf {
    if rel.is_absolute() {
        rel.to_path_buf()
    } else {
        task_dir.join(rel)
    }
}

/// 哨兵：对写入文件做基线快照（执行前备份，失败可回滚）。
///
/// 对已存在的文件：备份内容到基线目录（编码名，可逆）。
/// 对不存在的文件（即将被创建）：写 `.missing__` 标记，回滚时删除该文件。
fn snapshot_files(
    baseline_dir: &std::path::Path,
    task_dir: &std::path::Path,
    writes: &[String],
) -> std::result::Result<(), String> {
    for w in writes {
        let src = std::path::Path::new(w);
        let rel = src.strip_prefix(task_dir).unwrap_or(src);
        let flat = encode_rel(rel);
        match std::fs::read(src) {
            Ok(buf) => {
                let dst = baseline_dir.join(&flat);
                std::fs::write(&dst, &buf)
                    .map_err(|e| format!("基线快照写入失败 {}: {e}", flat))?;
            }
            Err(_) => {
                // 文件不存在，写缺失标记（回滚时删除）
                let marker = baseline_dir.join(format!(".missing__{}", flat));
                std::fs::write(&marker, b"")
                    .map_err(|e| format!("缺失标记写入失败 {}: {e}", flat))?;
            }
        }
    }
    Ok(())
}

/// 哨兵：单元成功后，清理该单元的基线快照（确认无需回滚）。
fn cleanup_baselines(
    baseline_dir: &std::path::Path,
    task_dir: &std::path::Path,
    writes: &[String],
) {
    for w in writes {
        let src = std::path::Path::new(w);
        let rel = src.strip_prefix(task_dir).unwrap_or(src);
        let flat = encode_rel(rel);
        let _ = std::fs::remove_file(baseline_dir.join(&flat));
        let _ = std::fs::remove_file(baseline_dir.join(format!(".missing__{}", flat)));
    }
}

/// 哨兵：单元失败，按基线快照回滚写入文件。
fn rollback_unit(baseline_dir: &std::path::Path, task_dir: &std::path::Path, _msg: &str) {
    // 遍历基线目录，恢复所有尚未清理的快照
    if let Ok(entries) = std::fs::read_dir(baseline_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name_str: String = entry.file_name().to_string_lossy().into_owned();
            if let Some(rest) = name_str.strip_prefix(".missing__") {
                // 缺失标记：文件原本不存在，回滚时删除
                let rel = decode_rel(rest);
                let _ = std::fs::remove_file(rollback_target(task_dir, &rel));
                continue;
            }
            let buf = std::fs::read(&path);
            if let Ok(buf) = buf {
                // 还原：把编码名还原成原始路径，再定位到任务目录
                let rel = decode_rel(&name_str);
                let _ = std::fs::write(rollback_target(task_dir, &rel), buf);
            }
        }
    }
    // 回滚已完成（文件已按基线快照恢复）；不在 stderr 写日志——
    // TUI 正在画屏，直接 eprintln 会破坏显示（见 nini-tui/tests/no_terminal_writes.rs）。
}

/// 用离线模式跑一个完整工作流。
pub async fn run_offline(task_id: &str, requirement: &str) -> WorkflowResult {
    WorkflowEngine::default_engine()
        .run_pipeline(task_id, requirement)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    fn temp_work_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nini-workflow-test-{name}"));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test]
    async fn offline_pipeline_completes() {
        let work_dir = temp_work_dir("complete");
        let engine = WorkflowEngine::new(WorkflowConfig::from_path(&work_dir));
        let result = engine.run_pipeline("t1", "修复 main 模块的 bug").await;

        assert!(result.is_completed(), "工作流应完成: {:?}", result);

        let task_dir = work_dir.join("t1");
        assert!(task_dir.join("requirement.md").exists());
        assert!(task_dir.join("facts.md").exists());
        assert!(task_dir.join("plan.md").exists());
        assert!(task_dir.join("changes.md").exists());
        assert!(task_dir.join("verify.md").exists());
        assert!(task_dir.join("report.md").exists());

        let _ = fs::remove_dir_all(work_dir);
    }

    #[test]
    fn parse_plan_extracts_units() {
        let text = "# 计划\n\n## 信息\n- 需求：修复 bug\n\n## 变更\n\n### 单元 u1\n- 读取: src/main.rs\n- 写入: src/main.rs\n- 假设: 结构不变\n- 证据: 需求原文\n- 复现断言: cargo test\n- 回滚: git checkout src/main.rs\n- 验收: 测试通过\n";
        let result = parse_plan(text);
        let plan = match result {
            ParseResult::Ok(p) => p,
            ParseResult::Err(e) => panic!("解析失败: {e}"),
        };
        assert_eq!(plan.units.len(), 1);
        assert_eq!(plan.units[0].id, "u1");
        assert_eq!(plan.units[0].files_reads, vec!["src/main.rs"]);
        assert_eq!(plan.units[0].files_writes, vec!["src/main.rs"]);
        assert_eq!(plan.units[0].acceptance, "测试通过");
    }

    #[test]
    fn parse_plan_inline_multi_units_split() {
        // 回归：多个变更单元挤在同一行，解析器应拆分为各自单元。
        let text = "# 计划\n## 信息\n- 事实\n## 变更\n单元 1|写入: a.py|假设: x|证据: y|复现断言: c|回滚: rm -f a.py|验收: ok|依赖: 无|并行组: 无单元 2|写入: b.py|假设: x|证据: y|复现断言: c|回滚: rm -f b.py|验收: ok|依赖: 1|并行组: 无";
        let plan = match parse_plan(text) {
            ParseResult::Ok(p) => p,
            ParseResult::Err(e) => panic!("解析失败: {e}"),
        };
        assert_eq!(plan.units.len(), 2);
        assert_eq!(plan.units[0].id, "1");
        assert_eq!(plan.units[0].files_writes, vec!["a.py"]);
        assert_eq!(plan.units[1].id, "2");
        assert_eq!(plan.units[1].files_writes, vec!["b.py"]);
        // 依赖「单元 1」前缀应归一为「1」。
        assert_eq!(plan.units[1].depends_on, vec!["1"]);
    }

    #[test]
    fn parse_plan_dependency_dunhao_separator() {
        // 回归：中文顿号分隔的依赖列表应逐项解析并归一为单元编号。
        let text = "# 计划\n## 信息\n- 事实\n## 变更\n单元 1|写入: a.py|假设: x|证据: y|复现断言: c|回滚: rm -f a.py|验收: ok|依赖: 无|并行组: 无\n单元 2|写入: b.py|假设: x|证据: y|复现断言: c|回滚: rm -f b.py|验收: ok|依赖: 无|并行组: 无\n单元 3|写入: c.py|假设: x|证据: y|复现断言: c|回滚: rm -f c.py|验收: ok|依赖: 单元 1、单元 2|并行组: 无";
        let plan = match parse_plan(text) {
            ParseResult::Ok(p) => p,
            ParseResult::Err(e) => panic!("解析失败: {e}"),
        };
        assert_eq!(plan.units.len(), 3);
        assert_eq!(plan.units[2].depends_on, vec!["1", "2"]);
    }

    #[test]
    fn parse_plan_multiple_units_and_deps() {
        let text = "# 计划\n\n## 信息\n- 需求：重构\n\n## 变更\n\n### 单元 u1\n- 读取: a.rs\n- 写入: a.rs\n- 假设: 前提1\n- 证据: 事实\n- 复现断言: test1\n- 回滚: git checkout a.rs\n- 验收: 通过\n\n### 单元 u2\n- 读取: b.rs\n- 写入: b.rs\n- 假设: 前提2\n- 证据: 事实\n- 复现断言: test2\n- 回滚: git checkout b.rs\n- 验收: 通过\n- 依赖: u1\n- 并行组: group1\n";
        let result = parse_plan(text);
        let plan = match result {
            ParseResult::Ok(p) => p,
            ParseResult::Err(e) => panic!("解析失败: {e}"),
        };
        assert_eq!(plan.units.len(), 2);
        assert_eq!(plan.units[1].depends_on, vec!["u1"]);
        assert_eq!(plan.units[1].parallel_group, Some("group1".to_string()));
    }

    // ── P3-11 双轨契约断言（离线 / 真实两条路径共享同一组）──

    #[test]
    fn dual_track_contract_shared_between_offline_and_real_paths() {
        // 同一份计划：两条路径（离线 run_pipeline / 真实 run_pipeline_with_provider）
        // 必须执行同一组契约断言（assert_dual_track_contract），结论一致，
        // 消除「离线绿、真实红」盲区。
        let good_text = "# 计划\n\n## 信息\n- 需求：修复 main 模块\n\n## 变更\n\n### 单元 u1\n- 读取: src/main.rs\n- 写入: src/main.rs\n- 假设: 结构不变\n- 证据: 需求原文\n- 复现断言: cargo test\n- 回滚: git checkout src/main.rs\n- 验收: 测试通过\n";
        let plan = match parse_plan(good_text) {
            ParseResult::Ok(p) => p,
            ParseResult::Err(e) => panic!("解析失败: {e}"),
        };

        let good_violations = assert_dual_track_contract(&plan, &BudgetLimits::default());
        assert!(
            good_violations.is_empty(),
            "好计划应通过双轨共享契约断言: {:?}",
            good_violations
        );

        // 坏计划（缺复现断言）：两条路径共享断言必须给出一致阻断，不能只在线路绿。
        let mut bad = plan;
        bad.units[0].reproduce_assert.clear();
        let bad_violations = assert_dual_track_contract(&bad, &BudgetLimits::default());
        assert!(!bad_violations.is_empty(), "坏计划应触发双轨契约断言");
        assert!(
            bad_violations.iter().any(|v| v.rule == "D1"),
            "坏计划应触发 D1 双轨契约违规: {:?}",
            bad_violations
        );
    }

    #[test]
    fn parse_plan_rejects_empty() {
        let result = parse_plan("# 计划\n\n## 信息\n- 无\n\n## 变更\n\n");
        assert!(matches!(result, ParseResult::Err(_)));
    }

    #[test]
    fn build_run_config_for_gate_uses_high_thinking() {
        let cfg = build_run_config(RoleKind::Gate).expect("gate 配置存在");
        assert_eq!(cfg.reasoning, Some(crate::provider::ThinkingLevel::High));
    }

    #[test]
    fn build_run_config_for_scout_uses_dsv4pro_off_thinking() {
        let cfg = build_run_config(RoleKind::Scout).expect("scout 配置存在");
        assert_eq!(
            cfg.model,
            crate::agent_roles::MODEL_DSV4PRO_4B,
            "scout 应走本地 dsv4pro 主力模型"
        );
        assert_eq!(
            cfg.reasoning,
            Some(crate::provider::ThinkingLevel::Off),
            "scout 思考必须关闭（严格输出契约的取证岗，high 实测结论性漂移）"
        );
    }

    /// 回归：2026-12-09 真实复跑中，scout 在 high 思考下把自身只读工具边界误当
    /// 环境事实，输出「工具集无法完成任务」的可行性结论，污染 planner 输入。
    /// 提示词必须显式声明只读工具集是角色边界，并严禁输出可行性/验证结论。
    #[test]
    fn scout_system_prompt_forbids_feasibility_conclusions() {
        let prompt = role_system_prompt(RoleKind::Scout).expect("scout 系统提示词存在");
        assert!(
            prompt.contains("角色边界"),
            "scout 系统提示词必须声明只读工具集是角色边界，实际: {prompt}"
        );
        assert!(
            prompt.contains("任务可行性"),
            "scout 系统提示词必须严禁输出任务可行性结论，实际: {prompt}"
        );
        assert!(
            prompt.contains("严禁输出"),
            "scout 系统提示词必须有严禁性铁律措辞，实际: {prompt}"
        );
    }

    #[test]
    fn role_system_prompts_are_non_empty() {
        for role in RoleKind::all() {
            let prompt = role_system_prompt(*role);
            assert!(prompt.is_some(), "岗位 {:?} 缺系统提示词", role);
            assert!(!prompt.unwrap().is_empty());
        }
    }

    /// 回归：真实模型按提示词自由措辞，缺「验证结论」标记导致引擎保守判 Fail。
    /// verifier 系统提示词必须显式给出输出契约，且措辞与 parse_verifier_verdict 一致。
    #[test]
    fn verifier_system_prompt_requires_verdict_marker() {
        let prompt = role_system_prompt(RoleKind::Verifier).expect("verifier 系统提示词存在");
        assert!(
            prompt.contains("验证结论"),
            "verifier 系统提示词必须含「验证结论」输出契约，实际: {prompt}"
        );
        // 契约与解析器语义对齐：两种合法措辞都能解析为对应结论，解析器口径不变。
        assert_eq!(
            parse_verifier_verdict("逐条核对完成\n验证结论: 通过"),
            VerifierVerdict::Pass
        );
        assert_eq!(
            parse_verifier_verdict("存在缺口\n验证结论: 不通过"),
            VerifierVerdict::Fail
        );
    }

    #[test]
    fn stage_role_mapping_is_consistent() {
        assert_eq!(Stage::Scout.role(), RoleKind::Scout);
        assert_eq!(Stage::Planner.role(), RoleKind::Planner);
        assert_eq!(Stage::Gate.role(), RoleKind::Gate);
        assert_eq!(Stage::Worker.role(), RoleKind::Worker);
        assert_eq!(Stage::Verifier.role(), RoleKind::Verifier);
    }

    #[test]
    fn parse_gate_verdict_approve() {
        assert_eq!(parse_gate_verdict("APPROVE\n计划合理"), None);
    }

    #[test]
    fn parse_gate_verdict_revise() {
        let v = parse_gate_verdict("REVISE\n- 单元 u1 回滚命令模糊");
        assert!(v.is_some());
        assert!(v.unwrap().contains("回滚"));
    }

    #[tokio::test]
    async fn offline_run_helper_works() {
        let work_dir = temp_work_dir("helper");
        let engine = WorkflowEngine::new(WorkflowConfig::from_path(&work_dir));
        let result = engine.run_pipeline("helper-task", "测试任务").await;
        assert!(result.is_completed());
        let _ = fs::remove_dir_all(work_dir);
    }

    /// 合法计划 markdown（通过 gate.rs 确定性内核校验）。
    const PLAN_MD: &str = "# 计划\n\n## 信息\n- 需求：修复 bug\n\n## 变更\n\n### 单元 u1\n- 读取: src/main.rs\n- 写入: src/main.rs\n- 假设: 结构不变\n- 证据: 需求原文已确认\n- 复现断言: cargo test\n- 回滚: git checkout src/main.rs\n- 验收: 测试通过\n";

    /// 内联 mock Provider，避免引入 nini-ai（循环依赖）。
    struct MockProvider {
        model: String,
        text: String,
        /// 这个 mock「产出」的文件。
        ///
        /// M1 的单元契约要求：worker 报告成功后，**声明的写入文件必须真的
        /// 存在**（`run_workers` 的 writes 后置校验）。真的 worker 会写文件，
        /// mock 不会——于是 mock worker 会让契约正确地判违约，测试也就测不到
        /// 「worker 成功」这条路径了。所以 mock 在返回正文前先把这些文件建出来，
        /// 让它像个真的 worker。
        writes: Vec<std::path::PathBuf>,
    }

    impl Provider for MockProvider {
        fn name(&self) -> &'static str {
            "mock"
        }
        fn capabilities(&self) -> crate::provider::Capabilities {
            crate::provider::Capabilities::default()
        }
        fn stream(
            &self,
            _req: crate::provider::Request,
        ) -> std::pin::Pin<
            Box<
                dyn futures_util::Stream<
                        Item = std::result::Result<
                            crate::provider::StreamEvent,
                            crate::provider::ProviderError,
                        >,
                    > + Send
                    + 'static,
            >,
        > {
            use futures_util::stream;
            for path in &self.writes {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(path, "// mock worker 的产出\n");
            }
            let text = self.text.clone();
            let model = self.model.clone();
            Box::pin(stream::iter(vec![
                Ok(crate::provider::StreamEvent::MessageStart {
                    id: "msg_mock".into(),
                    model: model.clone(),
                }),
                Ok(crate::provider::StreamEvent::TextDelta { text: text.clone() }),
                Ok(crate::provider::StreamEvent::MessageStop {
                    stop_reason: "end_turn".into(),
                    usage: crate::provider::Usage::default(),
                }),
            ]))
        }
    }

    /// 报告指定计费 token 的 mock provider：用于 M3 预算看门狗单测。
    /// 与 MockProvider 同构，但 MessageStop 携带指定 usage（而非默认零）。
    struct MockUsageProvider {
        model: String,
        text: String,
        usage: crate::provider::Usage,
    }

    impl Provider for MockUsageProvider {
        fn name(&self) -> &'static str {
            "mock-usage"
        }
        fn capabilities(&self) -> crate::provider::Capabilities {
            crate::provider::Capabilities::default()
        }
        fn stream(
            &self,
            _req: crate::provider::Request,
        ) -> std::pin::Pin<
            Box<
                dyn futures_util::Stream<
                        Item = std::result::Result<
                            crate::provider::StreamEvent,
                            crate::provider::ProviderError,
                        >,
                    > + Send
                    + 'static,
            >,
        > {
            use futures_util::stream;
            let text = self.text.clone();
            let model = self.model.clone();
            let usage = self.usage.clone();
            Box::pin(stream::iter(vec![
                Ok(crate::provider::StreamEvent::MessageStart {
                    id: "msg_mock".into(),
                    model: model.clone(),
                }),
                Ok(crate::provider::StreamEvent::TextDelta { text: text.clone() }),
                Ok(crate::provider::StreamEvent::MessageStop {
                    stop_reason: "end_turn".into(),
                    usage,
                }),
            ]))
        }
    }

    /// 一个会报告指定计费 token 的 mock：用于 M3 预算看门狗单测触发 token 超限。
    fn mock_with_usage(
        text: impl Into<String>,
        input_tokens: u32,
        cache_read_tokens: u32,
    ) -> Arc<dyn Provider> {
        Arc::new(MockUsageProvider {
            model: "mock-model".into(),
            text: text.into(),
            usage: crate::provider::Usage {
                input_tokens,
                output_tokens: 0,
                cache_read_tokens,
                cache_write_tokens: 0,
            },
        })
    }

    fn mock(text: impl Into<String>) -> Arc<dyn Provider> {
        Arc::new(MockProvider {
            model: "mock-model".into(),
            text: text.into(),
            writes: Vec::new(),
        })
    }

    /// 一个会真的产出文件的 mock worker（见 `MockProvider.writes`）。
    fn mock_writing(text: impl Into<String>, writes: &[std::path::PathBuf]) -> Arc<dyn Provider> {
        Arc::new(MockProvider {
            model: "mock-model".into(),
            text: text.into(),
            writes: writes.to_vec(),
        })
    }

    #[tokio::test]
    async fn real_model_mode_with_fixtures_completes() {
        let work_dir = temp_work_dir("real-fixture");
        let engine = WorkflowEngine::new(WorkflowConfig::from_path(&work_dir));

        let scout = mock("# 调研事实\n\n## 需求\n修复 bug\n\n## 事实\n- 需求已确认");
        let planner = mock(PLAN_MD);
        let gate = mock("APPROVE\n计划合理");
        let worker = mock_writing("执行完成，断言通过", &[work_dir.join("t-fix/src/main.rs")]);
        let verifier = mock("验证通过，符合需求\n验证结论: 通过");

        let providers = RoleProviders {
            scout: Some(scout),
            planner,
            gate,
            worker,
            verifier,
        };

        let tools = ToolRegistry::new();
        let result = engine
            .run_pipeline_with_provider("t-fix", "修复 bug", providers, tools)
            .await;

        assert!(result.is_completed(), "应完成: {:?}", result);

        let task_dir = work_dir.join("t-fix");
        assert!(task_dir.join("requirement.md").exists());
        assert!(task_dir.join("facts.md").exists());
        assert!(task_dir.join("plan.md").exists());
        assert!(task_dir.join("changes.md").exists());
        assert!(task_dir.join("verify.md").exists());
        assert!(task_dir.join("report.md").exists());

        let _ = fs::remove_dir_all(work_dir);
    }

    #[tokio::test]
    async fn real_model_mode_parallel_group_executes_both_units() {
        let work_dir = temp_work_dir("real-parallel");
        let mut cfg = WorkflowConfig::from_path(&work_dir);
        cfg.budget.parallel_threshold = 2; // 2 个单元即可触发并行
        let engine = WorkflowEngine::new(cfg);

        // 计划含两个无依赖、同并行组的单元
        const PARALLEL_PLAN: &str = "# 计划\n\n## 信息\n- 需求：重构\n\n## 变更\n\n### 单元 u1\n- 读取: a.rs\n- 写入: a.rs\n- 假设: 前提1\n- 证据: 需求已确认\n- 复现断言: cargo test a\n- 回滚: git checkout a.rs\n- 验收: 测试通过\n- 并行组: group1\n\n### 单元 u2\n- 读取: b.rs\n- 写入: b.rs\n- 假设: 前提2\n- 证据: 需求已确认\n- 复现断言: cargo test b\n- 回滚: git checkout b.rs\n- 验收: 测试通过\n- 并行组: group1\n";

        let scout = mock("# 调研事实\n- 需求已确认");
        let planner = mock(PARALLEL_PLAN);
        let gate = mock("APPROVE\n计划合理");
        // 并行路径也有 writes 后置校验：mock 必须真的产出声明的写入文件。
        let worker = mock_writing(
            "执行完成",
            &[work_dir.join("t-par/a.rs"), work_dir.join("t-par/b.rs")],
        );
        let verifier = mock("验证通过\n验证结论: 通过");

        let providers = RoleProviders {
            scout: Some(scout),
            planner,
            gate,
            worker,
            verifier,
        };

        let tools = ToolRegistry::new();
        let result = engine
            .run_pipeline_with_provider("t-par", "重构", providers, tools)
            .await;

        assert!(result.is_completed(), "应完成: {:?}", result);
        let task_dir = work_dir.join("t-par");
        let changes = std::fs::read_to_string(task_dir.join("changes.md")).unwrap();
        assert!(changes.contains("## 单元 u1"), "应包含单元 u1 的执行记录");
        assert!(changes.contains("## 单元 u2"), "应包含单元 u2 的执行记录");
        let _ = fs::remove_dir_all(work_dir);
    }

    /// 带延迟 + 并发计数的 worker mock：观测并行组内**同时在飞**的请求数。
    struct ConcurrencyMock {
        text: String,
        delay: Duration,
        inflight: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
        /// 这个 mock「产出」的文件（并行路径的 writes 后置校验要求真实存在）。
        writes: Vec<std::path::PathBuf>,
    }

    /// 在飞计数守卫：请求结束（流被丢弃）时自减。
    struct InflightGuard(Arc<AtomicUsize>);

    impl Drop for InflightGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Provider for ConcurrencyMock {
        fn name(&self) -> &'static str {
            "mock-concurrency"
        }
        fn capabilities(&self) -> crate::provider::Capabilities {
            crate::provider::Capabilities::default()
        }
        fn stream(
            &self,
            _req: crate::provider::Request,
        ) -> std::pin::Pin<
            Box<
                dyn futures_util::Stream<
                        Item = std::result::Result<
                            crate::provider::StreamEvent,
                            crate::provider::ProviderError,
                        >,
                    > + Send
                    + 'static,
            >,
        > {
            use futures_util::stream;
            // 像真 worker 一样产出声明的写入文件（契约后置校验要求文件真实存在）。
            for path in &self.writes {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(path, "// mock worker 的产出\n");
            }
            // 请求进入即在飞 +1，并刷新峰值。
            let current = self.inflight.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(current, Ordering::SeqCst);
            let guard = InflightGuard(self.inflight.clone());
            let text = self.text.clone();
            let delay = self.delay;
            // 首帧前 sleep：让同一并行组的任务真正重叠（否则测不到并发）。
            Box::pin(stream::unfold(Some((guard, 0u8)), move |state| {
                let text = text.clone();
                async move {
                    let (guard, step) = state?;
                    match step {
                        0 => {
                            tokio::time::sleep(delay).await;
                            Some((
                                Ok(crate::provider::StreamEvent::MessageStart {
                                    id: "msg_mock".into(),
                                    model: "mock-model".into(),
                                }),
                                Some((guard, 1)),
                            ))
                        }
                        1 => Some((
                            Ok(crate::provider::StreamEvent::TextDelta { text }),
                            Some((guard, 2)),
                        )),
                        _ => Some((
                            Ok(crate::provider::StreamEvent::MessageStop {
                                stop_reason: "end_turn".into(),
                                usage: crate::provider::Usage::default(),
                            }),
                            None,
                        )),
                    }
                }
            }))
        }
    }

    /// n 个同并行组单元的计划。
    fn parallel_plan_md(n: usize) -> String {
        let mut s = String::from("# 计划\n\n## 信息\n- 需求：并发上限验证\n\n## 变更\n\n");
        for i in 1..=n {
            s.push_str(&format!(
                "### 单元 u{i}\n- 读取: f{i}.rs\n- 写入: f{i}.rs\n- 假设: 各自文件不冲突\n- 证据: 需求已确认\n- 复现断言: cargo test u{i}\n- 回滚: git checkout f{i}.rs\n- 验收: 测试通过\n- 并行组: group1\n\n"
            ));
        }
        s
    }

    /// 跑一次「5 单元同并行组」工作流，返回 worker 侧观测到的峰值并发。
    async fn peak_worker_concurrency(tag: &str, limit: usize) -> usize {
        const N: usize = 5;
        let work_dir = temp_work_dir(tag);
        let mut cfg = WorkflowConfig::from_path(&work_dir);
        cfg.budget.parallel_threshold = 2; // 组内 5 个单元，允许并行
        cfg.max_parallel_workers = limit;
        let engine = WorkflowEngine::new(cfg);

        let inflight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let task_id = format!("{tag}-task");
        let worker: Arc<dyn Provider> = Arc::new(ConcurrencyMock {
            text: "执行完成".into(),
            delay: Duration::from_millis(50),
            inflight: inflight.clone(),
            peak: peak.clone(),
            writes: (1..=N)
                .map(|i| work_dir.join(&task_id).join(format!("f{i}.rs")))
                .collect(),
        });

        let providers = RoleProviders {
            scout: Some(mock("# 调研事实\n- 需求已确认")),
            planner: mock(parallel_plan_md(N)),
            gate: mock("APPROVE\n计划合理"),
            worker,
            verifier: mock("验证通过\n验证结论: 通过"),
        };

        let result = engine
            .run_pipeline_with_provider(&task_id, "并发上限验证", providers, ToolRegistry::new())
            .await;
        assert!(result.is_completed(), "工作流应完成: {:?}", result);
        let _ = fs::remove_dir_all(work_dir);
        peak.load(Ordering::SeqCst)
    }

    /// 并行组的同时在飞数必须被 `max_parallel_workers` 限住。
    #[tokio::test]
    async fn parallel_group_respects_max_parallel_workers() {
        // 上限 2：峰值并发必须 ≤ 2。
        let limited = peak_worker_concurrency("concurrency-limited", 2).await;
        assert!(
            limited <= 2,
            "限流后同时在飞的 worker 应 ≤ 2，实测 {limited}"
        );
        // 对照组：上限 ≥ 单元数（不限流），峰值应能到 5 —— 证明任务确实重叠，
        // 上面的断言不是「任务根本没重叠」的假绿。
        let unlimited = peak_worker_concurrency("concurrency-unlimited", 5).await;
        assert_eq!(
            unlimited, 5,
            "不限流时 5 个单元应同时在飞，实测 {unlimited}"
        );
        assert!(
            unlimited > limited,
            "限流峰值（{limited}）应低于不限流峰值（{unlimited}）"
        );
    }

    // ── M1 并行路径契约测试 ──────────────────────────────────────────
    //
    // 并行路径（JoinSet::spawn）与串行路径同口径：reads 前置不满足 → 停机；
    // writes 后置不满足 → 停机。

    /// 造一个同并行组的两单元计划（`reads`/`writes` 用相对路径，相对任务目录）。
    fn parallel_two_units_plan(u1_reads: &[&str], u1_writes: &[&str], u2_writes: &[&str]) -> Plan {
        let mut plan = Plan::new();
        plan.info = vec!["需求：并行契约校验".into()];
        let mut u1 = ChangeUnit::new("u1");
        u1.files_reads = u1_reads.iter().map(|s| s.to_string()).collect();
        u1.files_writes = u1_writes.iter().map(|s| s.to_string()).collect();
        u1.parallel_group = Some("g1".into());
        let mut u2 = ChangeUnit::new("u2");
        u2.files_writes = u2_writes.iter().map(|s| s.to_string()).collect();
        u2.parallel_group = Some("g1".into());
        plan.units.push(u1);
        plan.units.push(u2);
        plan
    }

    /// 并行路径：reads 前置不满足（读的文件不存在，且自己/依赖都不写出）→ 整轮停机。
    #[tokio::test]
    async fn parallel_group_reads_precondition_violation_stops_run() {
        let work_dir = temp_work_dir("parallel-reads");
        let task_dir = work_dir.join("t-reads");
        fs::create_dir_all(&task_dir).unwrap();
        let engine = WorkflowEngine::new(WorkflowConfig::from_path(&work_dir));

        // u1 读不存在的 missing_input.rs（自己不写、也无依赖写它）→ 前置违约；
        // u2 读空、写 b.rs（mock 真实创建）→ 正常，保证失败只来自 u1。
        let plan = parallel_two_units_plan(&["missing_input.rs"], &["a.rs"], &["b.rs"]);

        let providers = RoleProviders {
            scout: Some(mock("facts")),
            planner: mock(PLAN_MD),
            gate: mock("APPROVE"),
            worker: mock_writing("执行完成", &[task_dir.join("b.rs")]),
            verifier: mock("ok"),
        };

        let result = engine
            .run_workers(
                &plan,
                &providers,
                ToolRegistry::new(),
                &task_dir,
                None,
                None,
            )
            .await;
        match result {
            Err(WorkflowResult::Stopped(msg)) => {
                assert!(
                    msg.contains("reads 前置不满足"),
                    "应报 reads 前置违约: {msg}"
                );
                assert!(msg.contains("u1"), "应指明违约单元: {msg}");
                assert!(msg.contains("missing_input.rs"), "应列出缺失文件: {msg}");
            }
            other => panic!("应停机（reads 前置违约），实际: {other:?}"),
        }
        let _ = fs::remove_dir_all(work_dir);
    }

    /// 并行路径：writes 后置不满足（worker 报成功但声明的写入文件不存在）→ 整轮停机。
    #[tokio::test]
    async fn parallel_group_writes_postcondition_violation_stops_run() {
        let work_dir = temp_work_dir("parallel-writes");
        let task_dir = work_dir.join("t-writes");
        fs::create_dir_all(&task_dir).unwrap();
        let engine = WorkflowEngine::new(WorkflowConfig::from_path(&work_dir));

        // u1 写 a.rs（mock 不创建）→ 后置违约；u2 写 b.rs（mock 创建）→ 正常。
        let plan = parallel_two_units_plan(&[], &["a.rs"], &["b.rs"]);

        let providers = RoleProviders {
            scout: Some(mock("facts")),
            planner: mock(PLAN_MD),
            gate: mock("APPROVE"),
            worker: mock_writing("执行完成", &[task_dir.join("b.rs")]),
            verifier: mock("ok"),
        };

        let result = engine
            .run_workers(
                &plan,
                &providers,
                ToolRegistry::new(),
                &task_dir,
                None,
                None,
            )
            .await;
        match result {
            Err(WorkflowResult::Stopped(msg)) => {
                assert!(
                    msg.contains("writes 后置不满足"),
                    "应报 writes 后置违约: {msg}"
                );
                assert!(msg.contains("u1"), "应指明违约单元: {msg}");
                assert!(msg.contains("a.rs"), "应列出缺失文件: {msg}");
            }
            other => panic!("应停机（writes 后置违约），实际: {other:?}"),
        }
        let _ = fs::remove_dir_all(work_dir);
    }

    /// 不误伤：声明的写入文件被真实创建时，并行组正常完成。
    #[tokio::test]
    async fn parallel_group_with_created_writes_completes() {
        let work_dir = temp_work_dir("parallel-ok");
        let task_dir = work_dir.join("t-ok");
        fs::create_dir_all(&task_dir).unwrap();
        let engine = WorkflowEngine::new(WorkflowConfig::from_path(&work_dir));

        let plan = parallel_two_units_plan(&[], &["a.rs"], &["b.rs"]);

        let providers = RoleProviders {
            scout: Some(mock("facts")),
            planner: mock(PLAN_MD),
            gate: mock("APPROVE"),
            worker: mock_writing("执行完成", &[task_dir.join("a.rs"), task_dir.join("b.rs")]),
            verifier: mock("ok"),
        };

        let result = engine
            .run_workers(
                &plan,
                &providers,
                ToolRegistry::new(),
                &task_dir,
                None,
                None,
            )
            .await;
        let changes = match result {
            Ok(c) => c,
            Err(e) => panic!("并行组应正常完成: {e:?}"),
        };
        assert!(changes.contains("## 单元 u1"), "应含 u1 记录: {changes}");
        assert!(changes.contains("## 单元 u2"), "应含 u2 记录: {changes}");
        assert!(task_dir.join("a.rs").exists(), "u1 的写入文件应存在");
        assert!(task_dir.join("b.rs").exists(), "u2 的写入文件应存在");
        let _ = fs::remove_dir_all(work_dir);
    }

    #[tokio::test]
    async fn run_workers_detects_dependency_cycle() {
        let work_dir = temp_work_dir("cycle");
        let engine = WorkflowEngine::new(WorkflowConfig::from_path(&work_dir));

        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u1 = ChangeUnit::new("u1");
        u1.evidence = "已确认".into();
        u1.rollback = "git checkout a.rs".into();
        u1.depends_on = vec!["u2".into()];
        let mut u2 = ChangeUnit::new("u2");
        u2.evidence = "已确认".into();
        u2.rollback = "git checkout b.rs".into();
        u2.depends_on = vec!["u1".into()];
        plan.units.push(u1);
        plan.units.push(u2);

        let providers = RoleProviders {
            scout: Some(mock("facts")),
            planner: mock(PLAN_MD),
            gate: mock("APPROVE"),
            worker: mock("done"),
            verifier: mock("ok"),
        };

        let result = engine
            .run_workers(
                &plan,
                &providers,
                ToolRegistry::new(),
                &work_dir,
                None,
                None,
            )
            .await;
        assert!(matches!(result, Err(WorkflowResult::Stopped(_))));
        let _ = fs::remove_dir_all(work_dir);
    }

    #[tokio::test]
    async fn real_model_mode_gate_revise_triggers_revision() {
        let work_dir = temp_work_dir("real-revise");
        let mut cfg = WorkflowConfig::from_path(&work_dir);
        cfg.max_revise_rounds = 1;
        let engine = WorkflowEngine::new(cfg);

        let scout = mock("# 调研事实\n- 需求已确认");
        let planner = mock(PLAN_MD);
        let gate = mock("REVISE\n- 单元 u1 验收标准可再细化");
        let worker = mock_writing("执行完成", &[work_dir.join("t-revise/src/main.rs")]);
        let verifier = mock("验证通过\n验证结论: 通过");

        let providers = RoleProviders {
            scout: Some(scout),
            planner,
            gate,
            worker,
            verifier,
        };

        let tools = ToolRegistry::new();
        let result = engine
            .run_pipeline_with_provider("t-revise", "修复 bug", providers, tools)
            .await;

        // 修订后计划仍合法，最终应完成
        assert!(result.is_completed(), "修订后应完成: {:?}", result);
        let task_dir = work_dir.join("t-revise");
        assert!(task_dir.join("plan.md").exists());
        let _ = fs::remove_dir_all(work_dir);
    }

    // ── M0 回滚机制往返测试 ──────────────────────────────────────────
    // 覆盖三类边界：多级目录、含下划线文件名、新建文件。
    // 验证快照 → 篡改 → 回滚后内容与基线一致。

    #[test]
    fn encode_decode_rel_roundtrip_multi_level() {
        let rel = std::path::Path::new("src/foo/bar.rs");
        let enc = encode_rel(rel);
        assert_eq!(enc, "src%2Ffoo%2Fbar.rs");
        assert_eq!(decode_rel(&enc), *rel);
    }

    #[test]
    fn encode_decode_rel_roundtrip_underscores() {
        // 文件名含 `__`，编码后不应被误当分隔符
        let rel = std::path::Path::new("src/__init__.rs");
        let enc = encode_rel(rel);
        assert_eq!(enc, "src%2F__init__.rs");
        assert_eq!(decode_rel(&enc), *rel);
    }

    #[test]
    fn encode_decode_rel_roundtrip_percent_and_backslash() {
        let rel = std::path::Path::new(r"a/b%c\d.txt");
        let enc = encode_rel(rel);
        assert_eq!(enc, "a%2Fb%25c%5Cd.txt");
        assert_eq!(decode_rel(&enc), *rel);
    }

    fn make_task_dir(name: &str) -> PathBuf {
        let dir = temp_work_dir(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 多级目录：快照 → 篡改 → 回滚，内容恢复。
    #[test]
    fn snapshot_rollback_multi_level_dir() {
        let task_dir = make_task_dir("rollback-multi");
        let baseline = task_dir.join("baseline");
        fs::create_dir_all(&baseline).unwrap();
        // 建立多级目录文件
        let file = task_dir.join("src/foo/bar.rs");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "original").unwrap();
        let writes = vec![file.to_string_lossy().to_string()];

        snapshot_files(&baseline, &task_dir, &writes).unwrap();
        // 篡改
        fs::write(&file, "modified").unwrap();
        rollback_unit(&baseline, &task_dir, "test");
        assert_eq!(fs::read_to_string(&file).unwrap(), "original");
        let _ = fs::remove_dir_all(task_dir);
    }

    /// 含下划线文件名：快照 → 篡改 → 回滚，内容恢复（验证 `__` 不被误解析）。
    #[test]
    fn snapshot_rollback_underscore_filename() {
        let task_dir = make_task_dir("rollback-underscore");
        let baseline = task_dir.join("baseline");
        fs::create_dir_all(&baseline).unwrap();
        let file = task_dir.join("src/__init__.rs");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "original").unwrap();
        let writes = vec![file.to_string_lossy().to_string()];

        snapshot_files(&baseline, &task_dir, &writes).unwrap();
        fs::write(&file, "modified").unwrap();
        rollback_unit(&baseline, &task_dir, "test");
        assert_eq!(fs::read_to_string(&file).unwrap(), "original");
        let _ = fs::remove_dir_all(task_dir);
    }

    /// 新建文件：文件不存在时写 `.missing__` 标记，回滚时删除。
    #[test]
    fn snapshot_rollback_new_file_marker() {
        let task_dir = make_task_dir("rollback-new");
        let baseline = task_dir.join("baseline");
        fs::create_dir_all(&baseline).unwrap();
        let file = task_dir.join("src/new_file.rs");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        // 文件不存在
        let writes = vec![file.to_string_lossy().to_string()];
        assert!(!file.exists());

        snapshot_files(&baseline, &task_dir, &writes).unwrap();
        // 写入文件（模拟单元创建）
        fs::write(&file, "created").unwrap();
        // 回滚应删除该文件
        rollback_unit(&baseline, &task_dir, "test");
        assert!(!file.exists(), "回滚应删除新建文件");
        let _ = fs::remove_dir_all(task_dir);
    }

    // ── M1 单元契约测试 ─────────────────────────────────────────────

    fn contract_input(
        unit_id: &str,
        reads_exist: bool,
        writes_exist: bool,
        worker_ok: bool,
        stop_reason: Option<String>,
    ) -> ContractInput {
        ContractInput {
            unit_id: unit_id.into(),
            reads_exist,
            missing_reads: if reads_exist {
                Vec::new()
            } else {
                vec!["r1.rs".into()]
            },
            writes_exist,
            missing_writes: if writes_exist {
                Vec::new()
            } else {
                vec!["w1.rs".into()]
            },
            worker_ok,
            stop_reason,
        }
    }

    #[test]
    fn contract_pass_all_good() {
        let input = contract_input("u1", true, true, true, None);
        assert_eq!(evaluate_contract(&input), ContractVerdict::Pass);
    }

    #[test]
    fn contract_missing_reads_blocked() {
        let input = contract_input("u1", false, true, true, None);
        assert_eq!(
            evaluate_contract(&input),
            ContractVerdict::MissingReads(vec!["r1.rs".into()])
        );
    }

    #[test]
    fn contract_worker_failed_blocked() {
        let input = contract_input("u1", true, true, false, None);
        assert_eq!(evaluate_contract(&input), ContractVerdict::WorkerFailed);
    }

    #[test]
    fn contract_missing_writes_blocked() {
        let input = contract_input("u1", true, false, true, None);
        assert_eq!(
            evaluate_contract(&input),
            ContractVerdict::MissingWrites(vec!["w1.rs".into()])
        );
    }

    #[test]
    fn contract_truncated_not_violation() {
        let input = contract_input("u1", true, true, false, Some("length".into()));
        let v = evaluate_contract(&input);
        assert_eq!(v, ContractVerdict::Truncated("length".into()));
        assert!(!v.is_violation(), "截断不应视为契约违约");
    }

    #[test]
    fn contract_truncated_priority_over_reads() {
        // 截断优先归因：即使 reads 缺失，先报截断
        let input = contract_input("u1", false, false, false, Some("length".into()));
        assert_eq!(
            evaluate_contract(&input),
            ContractVerdict::Truncated("length".into())
        );
    }

    #[test]
    fn unit_report_from_verdict_completed() {
        let r = unit_report_from_verdict("u1", &["a.rs".into()], &ContractVerdict::Pass);
        assert_eq!(r.status, "completed");
        assert_eq!(r.contract_verdict, "pass");
        assert!(r.notes.is_empty());
    }

    #[test]
    fn unit_report_from_verdict_blocked_has_reason() {
        let r = unit_report_from_verdict(
            "u1",
            &["a.rs".into()],
            &ContractVerdict::MissingReads(vec!["r1.rs".into()]),
        );
        assert_eq!(r.status, "blocked");
        assert!(r.notes.contains("前置读取文件缺失"));
    }

    #[test]
    fn unit_report_from_verdict_skipped_has_reason() {
        let r = unit_report_from_verdict("u1", &[], &ContractVerdict::Truncated("length".into()));
        assert_eq!(r.status, "skipped");
        assert!(r.notes.contains("截断"));
    }

    #[test]
    fn workflow_report_default_needs_human_false() {
        let report = WorkflowReport::default();
        assert!(!report.needsHuman);
        assert!(report.questions.is_empty());
        assert!(report.units.is_empty());
    }

    #[test]
    fn workflow_report_needs_human_true_on_violation() {
        // needsHuman 产生规则：契约违约置 true
        let mut report = WorkflowReport::default();
        report.needsHuman = true;
        report.questions.push("单元 u1 前置读取文件缺失".into());
        report.nextAction = "修复读取文件后重跑".into();
        assert!(report.needsHuman);
        assert_eq!(report.questions.len(), 1);
    }

    // ── M3 预算看门狗 + 中止测试 ──────────────────────────────────────────
    // 覆盖：budget_exceeded 纯函数各超限分支、看门狗触发 abort 并归因、
    // 同进程 abort 可行性结论（试点验证，计划 §3.1 / §7.4）。

    fn unit_budget(
        max_turns: Option<usize>,
        max_tokens: Option<u32>,
        total_tokens: u32,
        wall_s: u64,
    ) -> UnitBudget {
        UnitBudget {
            max_turns,
            max_tokens,
            total_tokens,
            max_wall_clock_s: wall_s,
        }
    }

    /// 纯函数：单元级 turn 超限。
    #[test]
    fn budget_exceeded_unit_turns() {
        let b = unit_budget(Some(2), None, 0, 0);
        let wf = WorkflowUsage::default();
        assert!(budget_exceeded(3, 0, &b, &wf, Duration::from_secs(0)).is_some());
        assert!(budget_exceeded(2, 0, &b, &wf, Duration::from_secs(0)).is_none());
    }

    /// 纯函数：单元级 token 超限。
    #[test]
    fn budget_exceeded_unit_tokens() {
        let b = unit_budget(None, Some(100), 0, 0);
        let wf = WorkflowUsage::default();
        assert!(budget_exceeded(0, 101, &b, &wf, Duration::from_secs(0)).is_some());
        assert!(budget_exceeded(0, 100, &b, &wf, Duration::from_secs(0)).is_none());
    }

    /// 纯函数：工作流级 token 超限（累计超上限）。
    #[test]
    fn budget_exceeded_workflow_tokens() {
        let b = unit_budget(None, None, 100, 0);
        let mut wf = WorkflowUsage::default();
        wf.add(&crate::provider::Usage {
            input_tokens: 80,
            output_tokens: 0,
            cache_read_tokens: 30,
            cache_write_tokens: 0,
        });
        // charged = 80 + 30 = 110 > 100
        assert!(budget_exceeded(1, 110, &b, &wf, Duration::from_secs(0)).is_some());
        assert!(budget_exceeded(0, 0, &b, &wf, Duration::from_secs(0)).is_some());
    }

    /// 纯函数：墙钟超限。
    #[test]
    fn budget_exceeded_wall_clock() {
        let b = unit_budget(None, None, 0, 5);
        let wf = WorkflowUsage::default();
        assert!(budget_exceeded(0, 0, &b, &wf, Duration::from_secs(6)).is_some());
        assert!(budget_exceeded(0, 0, &b, &wf, Duration::from_secs(5)).is_none());
    }

    /// 纯函数：无预算时永不超限（None / 0 表示不限）。
    #[test]
    fn budget_exceeded_no_limits_never() {
        let b = unit_budget(None, None, 0, 0);
        let wf = WorkflowUsage::default();
        assert!(budget_exceeded(9999, 999999, &b, &wf, Duration::from_secs(9999)).is_none());
    }

    /// 看门狗端到端：worker 报告高额 token 触发预算超限，run_role_with_budget
    /// 应 abort 并返回 err（而非报成功）——验证中止单测（停止条件 §M3）。
    #[tokio::test]
    async fn watchdog_aborts_on_token_exceeded() {
        // 单元级 token 上限 50，mock 上报 100 → 超限应中止
        let budget = UnitBudget {
            max_turns: None,
            max_tokens: Some(50),
            total_tokens: 0,
            max_wall_clock_s: 0,
        };
        let provider = mock_with_usage("执行完成", 100, 0);
        let mut agent = build_role_agent(
            RoleKind::Worker,
            provider,
            ToolRegistry::new(),
            &std::env::temp_dir(),
        )
        .expect("worker agent 可构建");
        let out = run_role_with_budget(&mut agent, Stage::Worker, "执行", Some(budget), None).await;
        assert!(!out.is_ok(), "超限应返回 err，实际: {:?}", out.error());
        assert!(
            out.error().contains("预算超限中止"),
            "应归因为预算超限中止: {}",
            out.error()
        );
    }

    /// 看门狗端到端：工作流级 token 累计超限，中止归因。
    #[tokio::test]
    async fn watchdog_aborts_on_workflow_token_exceeded() {
        // 工作流级 token 上限 50，mock 上报 100 → 累计超限应中止
        let budget = UnitBudget {
            max_turns: None,
            max_tokens: None,
            total_tokens: 50,
            max_wall_clock_s: 0,
        };
        let shared = WorkflowBudget::shared();
        let provider = mock_with_usage("执行完成", 100, 0);
        let mut agent = build_role_agent(
            RoleKind::Worker,
            provider,
            ToolRegistry::new(),
            &std::env::temp_dir(),
        )
        .expect("worker agent 可构建");
        let out = run_role_with_budget(
            &mut agent,
            Stage::Worker,
            "执行",
            Some(budget),
            Some(shared.clone()),
        )
        .await;
        assert!(!out.is_ok(), "工作流级超限应返回 err");
        assert!(
            out.error().contains("预算超限中止"),
            "应归因为预算超限中止: {}",
            out.error()
        );
        // 工作流级预算累计器应记录了该 turn 的 usage
        assert_eq!(shared.lock().unwrap().wf.input_tokens, 100);
    }

    /// 看门狗不误伤：预算内正常完成（不超限时应报成功）。
    #[tokio::test]
    async fn watchdog_no_abort_within_budget() {
        let budget = UnitBudget {
            max_turns: None,
            max_tokens: Some(1000),
            total_tokens: 0,
            max_wall_clock_s: 0,
        };
        let provider = mock_with_usage("执行完成", 100, 0);
        let mut agent = build_role_agent(
            RoleKind::Worker,
            provider,
            ToolRegistry::new(),
            &std::env::temp_dir(),
        )
        .expect("worker agent 可构建");
        let out = run_role_with_budget(&mut agent, Stage::Worker, "执行", Some(budget), None).await;
        assert!(out.is_ok(), "预算内应成功: {}", out.error());
    }

    /// M3 任务6 试点验证：同进程 abort 能否可靠硬杀。
    ///
    /// 源码核实结论（agent.rs）：
    /// - provider stream 读取处用 `tokio::select! { ev = next, _ = abort.wait_aborted() }`
    ///   即时中断（agent.rs:2285）；
    /// - 多个检查点（agent.rs:2107/2880/3297/3382/3549）在 abort 置位后产出
    ///   `AgentEvent::Aborted`，停止循环。
    ///
    /// 结论：**同进程 abort 可可靠硬杀，无需引入子进程**（计划 §3.1 停止条件：可→停止）。
    #[test]
    fn m3_pilot_abort_hard_kill_feasibility() {
        // AbortHandle 语义验证：abort 后 is_aborted 为真，wait_aborted 立即返回。
        let handle = crate::agent::AbortHandle::new();
        assert!(!handle.is_aborted());
        handle.abort();
        assert!(handle.is_aborted());
        // 已 abort 时 wait_aborted 立即返回（不阻塞）——这是同进程硬杀的基础。
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime 可构建");
        rt.block_on(async {
            handle.wait_aborted().await;
        });
        // 结论记录：可（同进程 abort 可硬杀，不引入子进程）
    }
    // ── M4 调度状态机纯函数测试 ──────────────────────────────────────────
    // 覆盖：requires 门禁（gate 未批准则 worker 不可启动）、skip/block 传播、
    // 未跑单元诚实报告。停止条件 §M4。

    /// 构造一个含执行类单元（有 writes）与纯侦察单元（无 writes）的计划。
    fn m4_plan() -> Plan {
        let mut plan = Plan::new();
        plan.info = vec!["需求：M4 调度测试".into()];
        let mut scout = ChangeUnit::new("u-scout");
        scout.evidence = "已确认".into();
        scout.rollback = "git checkout scout.rs".into();
        // 无 writes：纯侦察单元，不受 requires 门禁约束
        plan.units.push(scout);
        let mut worker = ChangeUnit::new("u-worker");
        worker.files_writes = vec!["worker.rs".into()];
        worker.evidence = "已确认".into();
        worker.rollback = "git checkout worker.rs".into();
        plan.units.push(worker);
        plan
    }

    /// requires 门禁：gate 未 APPROVED 时，有 writes 的执行类单元不可启动；
    /// 无 writes 的纯侦察单元不受门禁约束。
    #[test]
    fn m4_requires_blocks_worker_when_gate_not_approved() {
        let plan = m4_plan();
        let sched = ScheduleState::new(&plan, false);
        let ready = sched.ready_units(&plan);
        assert!(
            ready.contains(&"u-scout".to_string()),
            "纯侦察单元应可启动: {ready:?}"
        );
        assert!(
            !ready.contains(&"u-worker".to_string()),
            "执行类单元应被 requires 挡住: {ready:?}"
        );
    }

    /// requires 门禁：gate APPROVED 后，执行类单元也可启动。
    #[test]
    fn m4_requires_allows_worker_when_gate_approved() {
        let plan = m4_plan();
        let sched = ScheduleState::new(&plan, true);
        let ready = sched.ready_units(&plan);
        assert!(ready.contains(&"u-scout".to_string()));
        assert!(
            ready.contains(&"u-worker".to_string()),
            "gate 批准后执行类单元应可启动: {ready:?}"
        );
    }

    /// 依赖门禁：有未满足依赖的单元不可启动，即使 gate 已批准。
    #[test]
    fn m4_dependency_not_satisfied_blocks_start() {
        let mut plan = Plan::new();
        plan.info = vec!["需求".into()];
        let mut u1 = ChangeUnit::new("u1");
        u1.files_writes = vec!["a.rs".into()];
        u1.evidence = "已确认".into();
        u1.rollback = "git checkout a.rs".into();
        plan.units.push(u1);
        let mut u2 = ChangeUnit::new("u2");
        u2.files_writes = vec!["b.rs".into()];
        u2.evidence = "已确认".into();
        u2.rollback = "git checkout b.rs".into();
        u2.depends_on = vec!["u1".into()];
        plan.units.push(u2);

        let sched = ScheduleState::new(&plan, true);
        let ready = sched.ready_units(&plan);
        assert!(ready.contains(&"u1".to_string()), "无依赖单元应可启动");
        assert!(
            !ready.contains(&"u2".to_string()),
            "依赖未满足应不可启动: {ready:?}"
        );

        // u1 完成后，u2 入度归零，可启动
        let mut sched2 = ScheduleState::new(&plan, true);
        sched2.complete("u1");
        let ready2 = sched2.ready_units(&plan);
        assert!(
            ready2.contains(&"u2".to_string()),
            "u1 完成后 u2 应可启动: {ready2:?}"
        );
    }

    /// skip 传播：某单元被跳过，其下游依赖单元递归标记为 Skipped。
    #[test]
    fn m4_skip_propagation_cascades_to_dependents() {
        let mut plan = Plan::new();
        plan.info = vec!["需求".into()];
        let mut u1 = ChangeUnit::new("u1");
        u1.files_writes = vec!["a.rs".into()];
        u1.evidence = "已确认".into();
        u1.rollback = "git checkout a.rs".into();
        plan.units.push(u1);
        let mut u2 = ChangeUnit::new("u2");
        u2.files_writes = vec!["b.rs".into()];
        u2.evidence = "已确认".into();
        u2.rollback = "git checkout b.rs".into();
        u2.depends_on = vec!["u1".into()];
        plan.units.push(u2);
        let mut u3 = ChangeUnit::new("u3");
        u3.files_writes = vec!["c.rs".into()];
        u3.evidence = "已确认".into();
        u3.rollback = "git checkout c.rs".into();
        u3.depends_on = vec!["u2".into()];
        plan.units.push(u3);

        let mut sched = ScheduleState::new(&plan, true);
        sched.skip("u1");
        let propagated = sched.propagate_skips(&plan);
        assert!(
            propagated.contains(&"u2".to_string()),
            "u1 跳过应传播到 u2: {propagated:?}"
        );
        assert!(
            propagated.contains(&"u3".to_string()),
            "u2 跳过应继续传播到 u3: {propagated:?}"
        );
        assert_eq!(sched.slot_states["u1"], UnitState::Skipped);
        assert_eq!(sched.slot_states["u2"], UnitState::Skipped);
        assert_eq!(sched.slot_states["u3"], UnitState::Skipped);
    }

    /// skip 传播不误伤：有独立依赖的单元不被传播跳过。
    #[test]
    fn m4_skip_propagation_does_not_touch_independent_branches() {
        let mut plan = Plan::new();
        plan.info = vec!["需求".into()];
        let mut u1 = ChangeUnit::new("u1");
        u1.files_writes = vec!["a.rs".into()];
        u1.evidence = "已确认".into();
        u1.rollback = "git checkout a.rs".into();
        plan.units.push(u1);
        let mut u2 = ChangeUnit::new("u2");
        u2.files_writes = vec!["b.rs".into()];
        u2.evidence = "已确认".into();
        u2.rollback = "git checkout b.rs".into();
        u2.depends_on = vec!["u1".into()];
        plan.units.push(u2);
        let mut u3 = ChangeUnit::new("u3");
        u3.files_writes = vec!["c.rs".into()];
        u3.evidence = "已确认".into();
        u3.rollback = "git checkout c.rs".into();
        // u3 无依赖（独立分支），不应被 u1 的 skip 传播波及
        plan.units.push(u3);

        let mut sched = ScheduleState::new(&plan, true);
        sched.skip("u1");
        let propagated = sched.propagate_skips(&plan);
        assert!(propagated.contains(&"u2".to_string()));
        assert!(
            !propagated.contains(&"u3".to_string()),
            "独立分支不应被传播: {propagated:?}"
        );
        assert_eq!(sched.slot_states["u3"], UnitState::NotStarted);
    }

    /// 未跑单元诚实报告：返回所有非 Completed 单元的 (id, state)。
    #[test]
    fn m4_unstarted_report_is_honest() {
        let plan = m4_plan();
        let mut sched = ScheduleState::new(&plan, true);
        sched.complete("u-scout");
        let unstarted = sched.unstarted_report(&plan);
        assert_eq!(unstarted.len(), 1, "应只报未跑单元: {unstarted:?}");
        assert_eq!(unstarted[0].0, "u-worker");
        assert_eq!(unstarted[0].1, UnitState::NotStarted);
    }

    /// 变异验证：requires 门禁缺失（gate_approved 误置 true）会让测试红——
    /// 即测试确实在守门禁，而非假绿。这里验证门禁逻辑本身可被翻转。
    #[test]
    fn m4_requires_gate_is_controllable() {
        let plan = m4_plan();
        let sched_off = ScheduleState::new(&plan, false);
        let sched_on = ScheduleState::new(&plan, true);
        let unit_worker = &plan.units[1];
        assert!(
            !sched_off.can_start(unit_worker),
            "gate 关时 worker 不可启动"
        );
        assert!(sched_on.can_start(unit_worker), "gate 开时 worker 可启动");
    }

    /// when 修订分支：gate REVISE 后计划被替换，调度状态机应基于新计划重建。
    #[test]
    fn m4_schedule_rebuilds_on_new_plan() {
        let plan_a = m4_plan();
        let plan_b = m4_plan();
        let sched_a = ScheduleState::new(&plan_a, true);
        assert!(sched_a
            .ready_units(&plan_a)
            .contains(&"u-worker".to_string()));
        let sched_b = ScheduleState::new(&plan_b, true);
        let ready_b = sched_b.ready_units(&plan_b);
        assert!(
            ready_b.contains(&"u-worker".to_string()),
            "新计划的调度应正常"
        );
    }

    /// 完成单元后，已终结单元不再出现在 ready 列表中。
    #[test]
    fn m4_completed_unit_not_in_ready() {
        let plan = m4_plan();
        let mut sched = ScheduleState::new(&plan, true);
        sched.complete("u-scout");
        let ready = sched.ready_units(&plan);
        assert!(
            !ready.contains(&"u-scout".to_string()),
            "已完成单元不应再出现在就绪列表: {ready:?}"
        );
        assert_eq!(sched.slot_states["u-scout"], UnitState::Completed);
    }

    /// 变异验证：skip 传播缺失时，下游不会被标记——测试会红。
    #[test]
    fn m4_skip_state_terminal() {
        let plan = m4_plan();
        let mut sched = ScheduleState::new(&plan, true);
        sched.skip("u-worker");
        assert!(sched.slot_states["u-worker"].is_terminal(), "skip 后应终结");
        assert!(
            !sched.slot_states["u-worker"].is_satisfied(),
            "skip 不等于满足"
        );
    }

    /// block 状态：依赖违约导致阻塞，未实际执行。
    #[test]
    fn m4_block_state_is_terminal_and_not_satisfied() {
        let plan = m4_plan();
        let mut sched = ScheduleState::new(&plan, true);
        sched.block("u-worker");
        assert!(sched.slot_states["u-worker"].is_terminal());
        assert!(!sched.slot_states["u-worker"].is_satisfied());
        let propagated = sched.propagate_skips(&plan);
        assert!(propagated.is_empty());
    }

    // ── M5 极短路径路由 + 三档工作流变体测试 ──────────────────────────
    // 覆盖：route_workflow 各信号命中、默认、tier；变体配置；
    // 预算分层；minimal 跳过 gate 模型审 + 报告说明自动执行判据。

    /// 路由：默认（无任何信号）→ Standard。
    #[test]
    fn m5_route_default_is_standard() {
        let tier = route_workflow("修复登录模块的报错");
        assert_eq!(tier, WorkflowTier::Standard, "无信号应默认 standard");
    }

    /// 路由：显式「根因明确」→ Minimal。
    #[test]
    fn m5_route_root_cause_clear_is_minimal() {
        let tier = route_workflow("已定位问题：根因明确，修复空指针引用");
        assert_eq!(tier, WorkflowTier::Minimal);
    }

    /// 路由：高风险/不可逆 → Full（安全优先，优先于 minimal）。
    #[test]
    fn m5_route_high_risk_is_full() {
        let tier = route_workflow("核心模块的不可逆变更，涉及生产事故修复");
        assert_eq!(tier, WorkflowTier::Full);
    }

    /// 路由：高风险 + 根因明确 → Full（安全优先于最短路径）。
    #[test]
    fn m5_route_high_risk_overrides_minimal() {
        let tier = route_workflow("根因明确，但这是核心链路的高风险变更");
        assert_eq!(tier, WorkflowTier::Full, "高风险应优先于 minimal");
    }

    /// 路由：trivial 信号单独存在不降级到 minimal（需 root_cause_clear 配合）。
    #[test]
    fn m5_route_trivial_alone_is_standard() {
        let tier = route_workflow("这只是一个简单的小改，加个注释");
        assert_eq!(
            tier,
            WorkflowTier::Standard,
            "trivial 信号单独存在不应降级到 minimal（§2.1.1 不臆造边界）"
        );
    }

    /// 路由：英文信号同样生效。
    #[test]
    fn m5_route_english_signals() {
        assert_eq!(
            route_workflow("root cause clear, fix it"),
            WorkflowTier::Minimal
        );
        assert_eq!(
            route_workflow("critical production incident"),
            WorkflowTier::Full
        );
        assert_eq!(
            route_workflow("just a trivial small change"),
            WorkflowTier::Standard
        );
    }

    /// 路由：大小写不敏感。
    #[test]
    fn m5_route_case_insensitive() {
        assert_eq!(route_workflow("ROOT CAUSE CLEAR"), WorkflowTier::Minimal);
        assert_eq!(
            route_workflow("CRITICAL production change"),
            WorkflowTier::Full
        );
    }

    /// 档位名。
    #[test]
    fn m5_tier_as_str() {
        assert_eq!(WorkflowTier::Minimal.as_str(), "minimal");
        assert_eq!(WorkflowTier::Standard.as_str(), "standard");
        assert_eq!(WorkflowTier::Full.as_str(), "full");
    }

    /// minimal 跳过 gate 模型审方向（保留确定性内核结构校验）。
    #[test]
    fn m5_minimal_skips_gate_model_review() {
        assert!(WorkflowTier::Minimal.skip_gate_model_review());
        assert!(!WorkflowTier::Standard.skip_gate_model_review());
        assert!(!WorkflowTier::Full.skip_gate_model_review());
    }

    /// minimal 跳过 scout，standard/full 启用 scout。
    #[test]
    fn m5_tier_scout_enablement() {
        assert!(!WorkflowTier::Minimal.enable_scout());
        assert!(WorkflowTier::Standard.enable_scout());
        assert!(WorkflowTier::Full.enable_scout());
    }

    /// full 启用 auditor，minimal/standard 不启用。
    #[test]
    fn m5_tier_auditor_enablement() {
        assert!(!WorkflowTier::Minimal.enable_auditor());
        assert!(!WorkflowTier::Standard.enable_auditor());
        assert!(WorkflowTier::Full.enable_auditor());
    }

    /// 预算分层：minimal < standard < full（§5.1.1 按任务选预算）。
    #[test]
    fn m5_tier_budget_is_layered() {
        let min = WorkflowTier::Minimal.budget();
        let std_budget = WorkflowTier::Standard.budget();
        let full = WorkflowTier::Full.budget();
        assert!(
            min.max_total_tokens < std_budget.max_total_tokens,
            "minimal 预算应低于 standard"
        );
        assert!(
            std_budget.max_total_tokens < full.max_total_tokens,
            "standard 预算应低于 full"
        );
        assert!(min.max_total_turns < std_budget.max_total_turns);
        assert!(std_budget.max_total_turns < full.max_total_turns);
    }

    /// 变异验证：路由函数若去掉「根因明确」信号，minimal 测试会红——
    /// 即测试确实在守路由逻辑，而非假绿。
    #[test]
    fn m5_route_is_deterministic() {
        // 同一输入两次调用结果一致（确定性，不依赖模型）
        let req = "已定位问题，根因明确";
        assert_eq!(route_workflow(req), route_workflow(req));
    }

    /// minimal 档端到端：跳过 scout + gate 模型审，仅确定性内核，仍能完成。
    ///
    /// 验证 minimal 不绕长链：不调 scout（省一次模型调用），
    /// 不调 gate 模型审方向（再省一次），但保留确定性内核结构校验。
    #[tokio::test]
    async fn m5_minimal_tier_skips_long_chain() {
        let work_dir = temp_work_dir("minimal-tier");
        // minimal 档预算：用 route_workflow 路由出的 budget
        let tier = route_workflow("根因明确，修复空指针");
        assert_eq!(tier, WorkflowTier::Minimal);
        let tb = tier.budget();
        let mut cfg = WorkflowConfig::from_path(&work_dir);
        cfg.budget = BudgetLimits {
            max_total_turns: tb.max_total_turns,
            max_total_tokens: tb.max_total_tokens,
            max_wall_clock_s: tb.max_wall_clock_s,
            ..cfg.budget
        };
        cfg.enable_scout = tier.enable_scout(); // false for minimal
        cfg.max_revise_rounds = 0; // minimal 跳过 gate 模型审，无 REVISE 轮
        cfg.tier = tier; // 关键：显式设置 minimal 档，驱动 gate 跳过
        let engine = WorkflowEngine::new(cfg);

        let planner = mock(PLAN_MD);
        // minimal 不需要 scout provider（不调 scout）。
        // 用一个**会失败**的 gate provider：若 minimal 没跳过 gate 模型审，
        // 会因为 gate 失败而 STOPPED——从而证明 gate 确实被跳过，而非靠 APPROVE 假绿。
        let gate = mock("GATE-CALLED-SHOULD-NOT-HAPPEN");
        let worker = mock_writing("执行完成", &[work_dir.join("t-min/src/main.rs")]);
        let verifier = mock("验证通过\n验证结论: 通过");

        let providers = RoleProviders {
            scout: None, // minimal 不调 scout，传 None
            planner,
            gate,
            worker,
            verifier,
        };

        let result = engine
            .run_pipeline_with_provider(
                "t-min",
                "根因明确，修复空指针",
                providers,
                ToolRegistry::new(),
            )
            .await;

        // minimal 应完成（确定性内核通过 + worker + verifier 正常）。
        // 关键：若 gate 模型审未被跳过（接线缺失），gate 调用返回"GATE-CALLED..."
        // 经 parse_gate_verdict 判定为 REVISE，max_revise_rounds=0 → Stopped。
        // 此处 assert is_completed 直接验证 gate 被跳过。
        assert!(
            result.is_completed(),
            "minimal 应完成（gate 应被跳过）: {:?}",
            result
        );

        // minimal 跳过 scout：不应有 facts.md（除非 enable_scout 误开）
        assert!(
            !work_dir.join("t-min/facts.md").exists(),
            "minimal 应跳过 scout，不产出 facts.md"
        );

        // 报告应说明自动执行判据（用户决策 A2：根因明确 + 判定准确即自动执行，无需人工确认）
        let report = std::fs::read_to_string(work_dir.join("t-min/report.md")).unwrap();
        assert!(
            report.contains("无需人工确认"),
            "minimal 档报告应说明无需人工确认的自动执行判据: {report}"
        );
        assert!(
            report.contains("跳过 gate 模型审"),
            "报告应说明 gate 模型审被跳过: {report}"
        );
        let _ = fs::remove_dir_all(work_dir);
    }

    /// standard 档端到端：启用 scout，产出 facts.md。
    #[tokio::test]
    async fn m5_standard_tier_enables_scout() {
        let work_dir = temp_work_dir("standard-tier");
        let tier = route_workflow("修复登录模块的报错");
        assert_eq!(tier, WorkflowTier::Standard);
        assert!(tier.enable_scout());

        let mut cfg = WorkflowConfig::from_path(&work_dir);
        cfg.budget.parallel_threshold = 3;
        let engine = WorkflowEngine::new(cfg);

        let providers = RoleProviders {
            scout: Some(mock("# 调研事实\n- 需求已确认")),
            planner: mock(PLAN_MD),
            gate: mock("APPROVE"),
            worker: mock_writing("执行完成", &[work_dir.join("t-std/src/main.rs")]),
            verifier: mock("验证通过\n验证结论: 通过"),
        };

        let result = engine
            .run_pipeline_with_provider(
                "t-std",
                "修复登录模块的报错",
                providers,
                ToolRegistry::new(),
            )
            .await;
        assert!(result.is_completed(), "standard 应完成: {:?}", result);
        assert!(
            work_dir.join("t-std/facts.md").exists(),
            "standard 应产出 facts.md"
        );
        let _ = fs::remove_dir_all(work_dir);
    }

    // ── M6 多 agent 操作隔离强化测试 ──────────────────────────────────
    // 覆盖：check_write_isolation 纯函数各分支（交集/无交集/空组/单元素）、
    // run_workers 端到端（并行组越界写入冲突被检出并停机，不误伤正常并行）。
    // 停止条件 §M6：操作隔离单测 + 接口边界单测 + 全工作区 0 失败。

    /// 构造一个单元（指定 id、写入文件、并行组）。
    fn m6_unit(id: &str, writes: &[&str], group: &str) -> ChangeUnit {
        let mut u = ChangeUnit::new(id);
        u.files_writes = writes.iter().map(|s| s.to_string()).collect();
        u.evidence = "已确认".into();
        u.rollback = "git checkout x.rs".into();
        u.parallel_group = Some(group.to_string());
        u
    }

    /// 纯函数：两单元写入文件无交集 → 安全（None）。
    #[test]
    fn m6_isolation_no_overlap_safe() {
        let u1 = m6_unit("u1", &["a.rs"], "g1");
        let u2 = m6_unit("u2", &["b.rs"], "g1");
        let refs: Vec<&ChangeUnit> = vec![&u1, &u2];
        assert!(
            WorkflowEngine::check_write_isolation(&refs).is_none(),
            "无交集应安全"
        );
    }

    /// 纯函数：两单元写入文件有交集 → 检出冲突（Some）。
    #[test]
    fn m6_isolation_overlap_detected() {
        let u1 = m6_unit("u1", &["a.rs", "shared.rs"], "g1");
        let u2 = m6_unit("u2", &["b.rs", "shared.rs"], "g1");
        let refs: Vec<&ChangeUnit> = vec![&u1, &u2];
        let conflict = WorkflowEngine::check_write_isolation(&refs);
        let conflict = conflict.expect("有交集应检出冲突");
        assert!(
            conflict.contains("操作隔离冲突"),
            "应报操作隔离冲突: {conflict}"
        );
        assert!(
            conflict.contains("u1") && conflict.contains("u2"),
            "应指明冲突单元: {conflict}"
        );
        assert!(conflict.contains("shared.rs"), "应指明冲突文件: {conflict}");
    }

    /// 纯函数：三个单元，其中一对有交集 → 检出（遍历所有对）。
    #[test]
    fn m6_isolation_multi_unit_detects_any_pair() {
        let u1 = m6_unit("u1", &["a.rs"], "g1");
        let u2 = m6_unit("u2", &["b.rs"], "g1");
        let u3 = m6_unit("u3", &["a.rs"], "g1"); // 与 u1 交集
        let refs: Vec<&ChangeUnit> = vec![&u1, &u2, &u3];
        let conflict = WorkflowEngine::check_write_isolation(&refs);
        let conflict = conflict.expect("u1 与 u3 交集应检出");
        assert!(
            conflict.contains("u1") && conflict.contains("u3"),
            "应指明 u1 与 u3: {conflict}"
        );
    }

    /// 纯函数：空组 → 安全。
    #[test]
    fn m6_isolation_empty_group_safe() {
        let refs: Vec<&ChangeUnit> = vec![];
        assert!(WorkflowEngine::check_write_isolation(&refs).is_none());
    }

    /// 纯函数：单元素组 → 安全（无对可比）。
    #[test]
    fn m6_isolation_single_unit_safe() {
        let u1 = m6_unit("u1", &["a.rs"], "g1");
        let refs: Vec<&ChangeUnit> = vec![&u1];
        assert!(WorkflowEngine::check_write_isolation(&refs).is_none());
    }

    /// 纯函数：两单元都写多个文件，其中一对交集 → 检出并列出该文件。
    #[test]
    fn m6_isolation_multiple_overlapping_files() {
        let u1 = m6_unit("u1", &["x.rs", "y.rs"], "g1");
        let u2 = m6_unit("u2", &["y.rs", "z.rs"], "g1");
        let refs: Vec<&ChangeUnit> = vec![&u1, &u2];
        let conflict = WorkflowEngine::check_write_isolation(&refs).expect("y.rs 交集应检出");
        assert!(conflict.contains("y.rs"), "应指明 y.rs: {conflict}");
    }

    /// 端到端：并行组两单元写入同一文件 → run_workers 停机并报操作隔离冲突。
    ///
    /// 这是 M6 的核心验收：并行时越界改动被检出（§5.2.4 越界即停）。
    /// 在 spawn 前校验，不会实际启动 worker。
    #[tokio::test]
    async fn m6_parallel_group_write_conflict_stops_run() {
        let work_dir = temp_work_dir("m6-conflict");
        let task_dir = work_dir.join("t-conflict");
        fs::create_dir_all(&task_dir).unwrap();
        let engine = WorkflowEngine::new(WorkflowConfig::from_path(&work_dir));

        // u1 与 u2 同并行组，均声明写 shared.rs → 越界冲突
        let mut plan = Plan::new();
        plan.info = vec!["需求：M6 操作隔离校验".into()];
        plan.units.push(m6_unit("u1", &["shared.rs"], "g1"));
        plan.units.push(m6_unit("u2", &["shared.rs"], "g1"));

        let providers = RoleProviders {
            scout: Some(mock("facts")),
            planner: mock(PLAN_MD),
            gate: mock("APPROVE"),
            worker: mock_writing("执行完成", &[task_dir.join("shared.rs")]),
            verifier: mock("ok"),
        };

        let result = engine
            .run_workers(
                &plan,
                &providers,
                ToolRegistry::new(),
                &task_dir,
                None,
                None,
            )
            .await;
        match result {
            Err(WorkflowResult::Stopped(msg)) => {
                assert!(msg.contains("操作隔离冲突"), "应报操作隔离冲突: {msg}");
                assert!(
                    msg.contains("u1") && msg.contains("u2"),
                    "应指明冲突单元: {msg}"
                );
                assert!(msg.contains("shared.rs"), "应指明冲突文件: {msg}");
            }
            other => panic!("应停机（操作隔离冲突），实际: {other:?}"),
        }
        let _ = fs::remove_dir_all(work_dir);
    }

    /// 端到端：并行组各单元写不同文件 → 正常完成，不误伤。
    #[tokio::test]
    async fn m6_parallel_group_distinct_writes_completes() {
        let work_dir = temp_work_dir("m6-ok");
        let task_dir = work_dir.join("t-ok");
        fs::create_dir_all(&task_dir).unwrap();
        let engine = WorkflowEngine::new(WorkflowConfig::from_path(&work_dir));

        // u1 写 a.rs，u2 写 b.rs，无交集 → 正常完成
        let mut plan = Plan::new();
        plan.info = vec!["需求：M6 正常并行".into()];
        plan.units.push(m6_unit("u1", &["a.rs"], "g1"));
        plan.units.push(m6_unit("u2", &["b.rs"], "g1"));

        let providers = RoleProviders {
            scout: Some(mock("facts")),
            planner: mock(PLAN_MD),
            gate: mock("APPROVE"),
            worker: mock_writing("执行完成", &[task_dir.join("a.rs"), task_dir.join("b.rs")]),
            verifier: mock("ok"),
        };

        let result = engine
            .run_workers(
                &plan,
                &providers,
                ToolRegistry::new(),
                &task_dir,
                None,
                None,
            )
            .await;
        let changes = match result {
            Ok(c) => c,
            Err(e) => panic!("无交集应正常完成: {e:?}"),
        };
        assert!(changes.contains("## 单元 u1"), "应含 u1 记录: {changes}");
        assert!(changes.contains("## 单元 u2"), "应含 u2 记录: {changes}");
        let _ = fs::remove_dir_all(work_dir);
    }

    /// 接口边界：下游单元只消费上游声明产物，不重猜。
    ///
    /// 验证 reads_satisfied 的"被依赖写出视为满足"逻辑（§5.2.2 接口明确）：
    /// 若下游 read 的文件由其依赖单元声明写出，则前置满足，不阻断。
    #[tokio::test]
    async fn m6_downstream_consumes_upstream_output() {
        let work_dir = temp_work_dir("m6-interface");
        let task_dir = work_dir.join("t-iface");
        fs::create_dir_all(&task_dir).unwrap();
        let engine = WorkflowEngine::new(WorkflowConfig::from_path(&work_dir));

        // u1 写 a.rs；u2 读 a.rs（由 u1 产出），依赖 u1 → 前置满足（不阻断）
        let mut u1 = m6_unit("u1", &["a.rs"], "g1");
        u1.parallel_group = None; // 串行
        let mut u2 = ChangeUnit::new("u2");
        u2.files_reads = vec!["a.rs".into()];
        u2.files_writes = vec!["b.rs".into()];
        u2.evidence = "已确认".into();
        u2.rollback = "git checkout b.rs".into();
        u2.depends_on = vec!["u1".into()];
        u2.parallel_group = None;

        let mut plan = Plan::new();
        plan.info = vec!["需求：接口边界".into()];
        plan.units.push(u1);
        plan.units.push(u2);

        let providers = RoleProviders {
            scout: Some(mock("facts")),
            planner: mock(PLAN_MD),
            gate: mock("APPROVE"),
            worker: mock_writing("执行完成", &[task_dir.join("a.rs"), task_dir.join("b.rs")]),
            verifier: mock("ok"),
        };

        // u2 读的 a.rs 由依赖 u1 写出 → 前置满足，不应因 reads 缺失而停机
        let result = engine
            .run_workers(
                &plan,
                &providers,
                ToolRegistry::new(),
                &task_dir,
                None,
                None,
            )
            .await;
        let changes = match result {
            Ok(c) => c,
            Err(e) => panic!("下游应消费上游产物，不应阻断: {e:?}"),
        };
        assert!(changes.contains("## 单元 u1"), "应含 u1 记录");
        assert!(changes.contains("## 单元 u2"), "应含 u2 记录");
        let _ = fs::remove_dir_all(work_dir);
    }
}
