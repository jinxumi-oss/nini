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
use std::path::PathBuf;
use std::sync::Arc;

use crate::agent::{Agent, RunConfig};
use crate::agent_roles::{get as get_role, RoleKind};
use crate::gate::{self, BudgetLimits, ChangeUnit, Plan, Verdict};
use crate::provider::Provider;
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
    /// 工作区哨兵：worker 执行前是否对写入文件做基线快照（可回滚）。
    pub workspace_sentry: bool,
    /// 基线快照目录名（相对任务目录）。
    pub baseline_dir: String,
}

impl Default for WorkflowConfig {
    fn default() -> Self {
        Self {
            work_dir: PathBuf::from("/tmp/nini-work"),
            budget: BudgetLimits::default(),
            enable_scout: true,
            max_revise_rounds: 1,
            workspace_sentry: true,
            baseline_dir: "baseline".to_string(),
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

/// 岗位的模型调用结果。
#[derive(Debug, Clone)]
pub struct RoleOutput {
    /// 岗位阶段。
    pub stage: Stage,
    /// 模型输出文本。
    pub text: String,
    /// 是否出错。
    pub error: Option<String>,
}

impl RoleOutput {
    /// 成功输出。
    pub fn ok(stage: Stage, text: impl Into<String>) -> Self {
        Self {
            stage,
            text: text.into(),
            error: None,
        }
    }

    /// 错误输出。
    pub fn err(stage: Stage, error: impl Into<String>) -> Self {
        Self {
            stage,
            text: String::new(),
            error: Some(error.into()),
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
            "你是调研员 scout。你的职责是：调用视觉工具（截图、摄像头）获取第一手事实，\
             整理成可核验的事实清单。\n\n\
             【边界】你不做计划判断，不执行变更，不审代码。你只产出事实。\
             你调用视觉模型时，它只描述事实；你收到视觉事实后，整理成清单输出。",
        ),
        RoleKind::Planner => Some(
            "你是规划师 planner。你的职责是：依据调研事实制定计划，把计划分解为最小单元。\
             每个单元必须标注：目标文件（读取/写入）、改动、验收断言、依赖、可并行性。\n\n\
             【输出格式】严格使用以下 markdown 结构：\n\
             # 计划\n\
             ## 信息\n- 调研事实...\n\
             ## 变更\n\
             ### 单元 u1\n- 读取: 文件路径\n- 写入: 文件路径\n\
             - 假设: 前提\n- 证据: 依据\n- 复现断言: 命令\n\
             - 回滚: 命令\n- 验收: 标准\n- 依赖: 单元id\n- 并行组: 组名\n\n\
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
             调用视觉工具确认事实（端到端/回归/破坏），依据需求验收标准判断。\n\n\
             【边界】你不重复审计划，不执行变更。你只确认做对。",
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
pub fn build_role_agent(
    role: RoleKind,
    provider: Arc<dyn Provider>,
    tools: ToolRegistry,
) -> Option<Agent> {
    let run_cfg = build_run_config(role)?;
    Some(Agent::new(provider, tools, run_cfg))
}

/// 驱动一个岗位的 Agent 运行，返回其输出。
///
/// 这是编排器驱动单个岗位的**唯一方式**。消费 Agent 事件流，
/// 累积文本输出，返回结果。
pub async fn run_role(agent: &mut Agent, stage: Stage, prompt: &str) -> RoleOutput {
    use futures_util::StreamExt;

    let mut collected = String::new();
    let mut stream = std::pin::pin!(agent.run(AgentMessage::user(prompt.to_string())));

    while let Some(event) = stream.next().await {
        match event {
            Ok(crate::AgentEvent::TextDelta { text }) => {
                collected.push_str(&text);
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

    RoleOutput::ok(stage, collected)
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
pub fn parse_plan(text: &str) -> ParseResult {
    let lines: Vec<&str> = text.lines().collect();
    let mut plan = Plan::new();
    let mut i = 0;

    // 跳过前导非计划行，找 "## 信息" 或 "## 变更"
    while i < lines.len() {
        let line = lines[i].trim();
        if line.starts_with("## 信息") {
            i += 1;
            break;
        }
        i += 1;
    }

    // 解析信息段
    while i < lines.len() {
        let line = lines[i].trim();
        if line.starts_with("## 变更") {
            i += 1;
            break;
        }
        if line.starts_with("- ") || line.starts_with("* ") {
            plan.info.push(line[2..].trim().to_string());
        }
        i += 1;
    }

    // 解析变更段
    while i < lines.len() {
        let line = lines[i].trim();
        if line.starts_with("### 单元 ") {
            let id = line["### 单元 ".len()..].trim().to_string();
            if id.is_empty() {
                return ParseResult::Err("单元 id 为空".into());
            }
            let mut unit = ChangeUnit::new(id);
            i += 1;
            // 解析单元字段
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

/// 把 "file1, file2" 形式的字符串拆成文件列表。
fn split_files(s: &str) -> Vec<String> {
    s.split(',')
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

        // gate 确定性内核
        match gate::validate(&plan, &self.config.budget) {
            Verdict::Pass => {}
            Verdict::Blockers(violations) => {
                let msg = format!(
                    "计划结构校验未通过，存在 {} 条违规：\n{}",
                    violations.len(),
                    violations
                        .iter()
                        .map(|v| format!("  [{}] {}", v.rule, v.reason))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
                return WorkflowResult::Stopped(msg);
            }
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
        self.write_report(&task_dir, requirement, &plan, &verify_text);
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

        // 2. scout（可选）。
        let mut facts_text = String::new();
        if self.config.enable_scout {
            let scout_provider = match providers.scout.clone() {
                Some(p) => p,
                None => return WorkflowResult::Failed("未配置 scout provider".into()),
            };
            let mut scout_agent =
                match build_role_agent(RoleKind::Scout, scout_provider, tools.clone()) {
                    Some(a) => a,
                    None => return WorkflowResult::Failed("无法构建 scout agent".into()),
                };
            let scout_prompt = format!(
                "任务需求：\n{}\n\n请调研相关事实，整理成可核验的事实清单。输出 markdown。",
                requirement
            );
            let scout_out = run_role(&mut scout_agent, Stage::Scout, &scout_prompt).await;
            if !scout_out.is_ok() {
                return WorkflowResult::Stopped(format!("scout 阶段失败: {}", scout_out.error()));
            }
            facts_text = scout_out.text;
            if std::fs::write(task_dir.join("facts.md"), &facts_text).is_err() {
                return WorkflowResult::Failed("无法写事实文件".into());
            }
        }

        // 3. planner。
        let planner_provider = providers.planner.clone();
        let mut planner_agent =
            match build_role_agent(RoleKind::Planner, planner_provider, tools.clone()) {
                Some(a) => a,
                None => return WorkflowResult::Failed("无法构建 planner agent".into()),
            };
        let planner_prompt = format!(
            "任务需求：\n{}\n\n调研事实：\n{}\n\n请制定计划，把计划分解为最小单元。严格使用规定格式输出。",
            requirement, facts_text
        );
        let plan_out = run_role(&mut planner_agent, Stage::Planner, &planner_prompt).await;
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
        // 4a. 确定性内核
        match gate::validate(&plan, &self.config.budget) {
            Verdict::Pass => {}
            Verdict::Blockers(violations) => {
                let msg = format!(
                    "计划结构校验未通过，存在 {} 条违规：\n{}",
                    violations.len(),
                    violations
                        .iter()
                        .map(|v| format!("  [{}] {}", v.rule, v.reason))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
                return WorkflowResult::Stopped(msg);
            }
        }

        // 4b. gate 模型审方向
        let gate_provider = providers.gate.clone();
        let mut gate_agent = match build_role_agent(RoleKind::Gate, gate_provider, tools.clone()) {
            Some(a) => a,
            None => return WorkflowResult::Failed("无法构建 gate agent".into()),
        };
        let gate_prompt = format!(
            "任务需求：\n{}\n\n请审查以下计划，判断方向是否正确、分解是否合理。\n\n计划内容：\n{}",
            requirement, plan_out.text
        );
        let gate_out = run_role(&mut gate_agent, Stage::Gate, &gate_prompt).await;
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
            let mut planner_agent2 =
                match build_role_agent(RoleKind::Planner, providers.planner.clone(), tools.clone())
                {
                    Some(a) => a,
                    None => return WorkflowResult::Failed("无法构建 planner agent（修订）".into()),
                };
            let revise_prompt = format!(
                "任务需求：\n{}\n\n上一轮计划存在以下问题，请修订计划：\n{}\n\n请输出修订后的完整计划，严格使用规定格式。",
                requirement, issues
            );
            let revise_out = run_role(&mut planner_agent2, Stage::Planner, &revise_prompt).await;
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
            // 确定性内核再校验一次
            if let Verdict::Blockers(violations) = gate::validate(&plan, &self.config.budget) {
                let msg = format!(
                    "修订后计划结构校验未通过：\n{}",
                    violations
                        .iter()
                        .map(|v| format!("  [{}] {}", v.rule, v.reason))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
                return WorkflowResult::Stopped(msg);
            }
        }

        // 5. worker：按依赖拓扑 + 并行组调度执行（带工作区哨兵）。
        let changes = match self
            .run_workers(&plan, &providers, tools.clone(), &task_dir)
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
        let mut verifier_agent =
            match build_role_agent(RoleKind::Verifier, verifier_provider, tools.clone()) {
                Some(a) => a,
                None => return WorkflowResult::Failed("无法构建 verifier agent".into()),
            };
        let verifier_prompt = format!(
            "任务需求：\n{}\n\n请验收以下执行结果，判断是否符合需求。\n\n变更记录：\n{}\n\n计划验收标准：\n{}",
            requirement,
            changes,
            plan.units.iter().map(|u| format!("- {}: {}", u.id, u.acceptance)).collect::<Vec<_>>().join("\n")
        );
        let verify_out = run_role(&mut verifier_agent, Stage::Verifier, &verifier_prompt).await;
        if !verify_out.is_ok() {
            return WorkflowResult::Stopped(format!("verifier 阶段失败: {}", verify_out.error()));
        }
        if std::fs::write(task_dir.join("verify.md"), &verify_out.text).is_err() {
            return WorkflowResult::Failed("无法写验证文件".into());
        }

        // 7. report。
        self.write_report(&task_dir, requirement, &plan, &verify_out.text);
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
    ) {
        let writes: Vec<&str> = plan
            .units
            .iter()
            .flat_map(|u| u.files_writes.iter())
            .map(|s| s.as_str())
            .collect();
        let report = format!(
            "# 交付交接单\n\n\
             ## 任务\n{}\n\n\
             ## 计划摘要\n- 单元数: {}\n- 写入文件: {}\n\n\
             ## 验证结果\n{}\n\n\
             ## 状态\nCOMPLETED\n\n\
             ## 产物清单\n- requirement.md（需求原文）\n\
             - facts.md（调研事实）\n- plan.md（计划）\n\
             - changes.md（变更记录）\n- verify.md（验证结果）\n\
             ## 待决策问题\n无\n",
            requirement,
            plan.units.len(),
            writes.join(", "),
            verify_text
        );
        let _ = std::fs::write(task_dir.join("report.md"), report);
    }

    /// 获取配置。
    pub fn config(&self) -> &WorkflowConfig {
        &self.config
    }

    /// 按依赖拓扑 + 并行组调度，执行所有最小单元（带工作区哨兵）。
    ///
    /// - 拓扑排序：依赖未满足的单元不启动。
    /// - 并行组：同组内无依赖的单元用 `JoinSet` 并发执行。
    /// - 无并行组的单元串行执行。
    /// - 工作区哨兵：执行前对写入文件做基线快照，单元失败时可一键回滚。
    ///
    /// 返回 `Ok(changes_text)` 表示全部成功；`Err(WorkflowResult)` 表示失败/停止。
    pub async fn run_workers(
        &self,
        plan: &Plan,
        providers: &RoleProviders,
        tools: ToolRegistry,
        task_dir: &std::path::Path,
    ) -> std::result::Result<String, WorkflowResult> {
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

            // 按并行组分组
            let mut groups: HashMap<String, Vec<&ChangeUnit>> = HashMap::new();
            let mut serial: Vec<&ChangeUnit> = Vec::new();
            for unit in &ready {
                match &unit.parallel_group {
                    Some(g) => groups.entry(g.clone()).or_insert_with(Vec::new).push(unit),
                    None => serial.push(unit),
                }
            }

            // 并发执行每个并行组
            for group_units in groups.values() {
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
                    let prompt = format!(
                        "执行以下最小单元：\n\n单元 id: {}\n读取文件: {}\n写入文件: {}\n假设: {}\n验收标准: {}\n\n请执行该单元，改你负责的文件，跑断言，报告结果。",
                        unit.id,
                        unit.files_reads.join(", "),
                        unit.files_writes.join(", "),
                        unit.assumption,
                        unit.acceptance
                    );
                    let baseline_dir = baseline_dir.clone();
                    let task_dir_buf = task_dir.to_path_buf();
                    tasks.spawn(async move {
                        // 哨兵：执行前对写入文件做基线快照（失败可回滚）
                        if let Some(dir) = baseline_dir.as_ref() {
                            if let Err(e) = snapshot_files(dir, &task_dir_buf, &writes) {
                                return Err(format!("单元 {} 基线快照失败: {}", unit_id, e));
                            }
                        }
                        let mut agent = build_role_agent(RoleKind::Worker, provider, tools)
                            .ok_or_else(|| "无法构建 worker agent".to_string())?;
                        let out = run_role(&mut agent, Stage::Worker, &prompt).await;
                        if out.is_ok() {
                            Ok((unit_id, out.text, writes))
                        } else {
                            Err(format!("单元 {} 执行失败: {}", unit_id, out.error()))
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
                let mut agent = build_role_agent(RoleKind::Worker, provider, tools.clone())
                    .ok_or_else(|| WorkflowResult::Failed("无法构建 worker agent".into()))?;
                let writes: Vec<String> = unit
                    .files_writes
                    .iter()
                    .map(|f| resolve_path(task_dir, f))
                    .collect();
                let prompt = format!(
                    "执行以下最小单元：\n\n单元 id: {}\n读取文件: {}\n写入文件: {}\n假设: {}\n验收标准: {}\n\n请执行该单元，改你负责的文件，跑断言，报告结果。",
                    unit.id,
                    unit.files_reads.join(", "),
                    unit.files_writes.join(", "),
                    unit.assumption,
                    unit.acceptance
                );
                // 哨兵：执行前对写入文件做基线快照（失败可回滚）
                if let Some(dir) = &baseline_dir {
                    if let Err(e) = snapshot_files(dir, task_dir, &writes) {
                        return Err(WorkflowResult::Failed(format!(
                            "单元 {} 基线快照失败: {}",
                            unit.id, e
                        )));
                    }
                }
                let out = run_role(&mut agent, Stage::Worker, &prompt).await;
                if !out.is_ok() {
                    // 哨兵：失败回滚
                    if let Some(dir) = &baseline_dir {
                        rollback_unit(dir, task_dir, &format!("单元 {} 失败", unit.id));
                    }
                    return Err(WorkflowResult::Stopped(format!(
                        "worker 执行单元 {} 失败: {}",
                        unit.id,
                        out.error()
                    )));
                }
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
                "25" => { out.push(b'%'); i += 3; }
                "2F" => { out.push(b'/'); i += 3; }
                "5C" => { out.push(b'\\'); i += 3; }
                _ => { out.push(b'%'); i += 1; }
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
fn cleanup_baselines(baseline_dir: &std::path::Path, task_dir: &std::path::Path, writes: &[String]) {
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
    fn build_run_config_for_scout_uses_light_model() {
        let cfg = build_run_config(RoleKind::Scout).expect("scout 配置存在");
        assert_eq!(cfg.model, "spark-x2.6-4b");
    }

    #[test]
    fn role_system_prompts_are_non_empty() {
        for role in RoleKind::all() {
            let prompt = role_system_prompt(*role);
            assert!(prompt.is_some(), "岗位 {:?} 缺系统提示词", role);
            assert!(!prompt.unwrap().is_empty());
        }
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

    fn mock(text: impl Into<String>) -> Arc<dyn Provider> {
        Arc::new(MockProvider {
            model: "mock-model".into(),
            text: text.into(),
        })
    }

    #[tokio::test]
    async fn real_model_mode_with_fixtures_completes() {
        let work_dir = temp_work_dir("real-fixture");
        let engine = WorkflowEngine::new(WorkflowConfig::from_path(&work_dir));

        let scout = mock("# 调研事实\n\n## 需求\n修复 bug\n\n## 事实\n- 需求已确认");
        let planner = mock(PLAN_MD);
        let gate = mock("APPROVE\n计划合理");
        let worker = mock("执行完成，断言通过");
        let verifier = mock("验证通过，符合需求");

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
        let worker = mock("执行完成");
        let verifier = mock("验证通过");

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
            .run_workers(&plan, &providers, ToolRegistry::new(), &work_dir)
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
        let worker = mock("执行完成");
        let verifier = mock("验证通过");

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
}
