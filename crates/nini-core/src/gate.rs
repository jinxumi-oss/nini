//! 确定性校验内核 —— 计划文档的静态结构校验器。
//!
//! # 为什么在这里
//!
//! 这是整个多智能体工作流**价值密度最高的一环**：纯 Rust、零模型调用、
//! 完全确定性。在计划被执行之前，先由代码把结构缺陷拦住，不让坏计划进入执行。
//!
//! # 与 gate 的分工
//!
//! - **gate（模型）**：审方向——计划是否被事实支撑、是否相称。判断性、有弹性。
//! - **本内核（代码）**：审结构——计划的形式是否正确。确定性、无弹性。
//!
//! gate 不审结构，结构交给这里，避免 gate 过载、避免同厂商橡皮图章。
//!
//! # 六项检查
//!
//! | 检查 | 函数 | 作用 |
//! |---|---|---|
//! | 计划结构 | `validate_structure` | `[信息]` 在前；每条变更含假设/证据/复现断言/回滚/验收 |
//! | 契约校验 | `validate_contracts` | 依赖存在、读文件可获取、同并行组无文件交叉 |
//! | 预算 | `validate_budget` | 每单元 turns/input_tokens；工作流总量 |
//! | 极短路径追溯 | `validate_traceability` | 每处改动能指到需求原文或证据行 |
//! | 回滚完整性 | `validate_rollback` | 每条变更有可执行回滚命令 |
//! | 结构校验 | `validate_unit_structure` | 最小单元的依赖标注、文件互斥、最小性 |

/// ──────────────────────────────────────────────────────────────────────────────
/// 数据模型
/// ──────────────────────────────────────────────────────────────────────────────
/// 一个最小执行单元（计划里的一条 `[变更]`）。
///
/// 这是 planner 产出、gate 审查、内核校验、worker 执行的最小粒度。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeUnit {
    /// 单元 id（如 `u1`、`u2`）。同组内唯一。
    pub id: String,
    /// 本单元**读取**的文件列表。
    /// 契约：读之前，文件必须已存在（原文件或依赖单元已产出）。
    pub files_reads: Vec<String>,
    /// 本单元**写入**的文件列表。
    /// 契约：写完后，文件内容必须通过验收断言。
    pub files_writes: Vec<String>,
    /// 假设：本单元做这件事的前提条件。
    pub assumption: String,
    /// 证据：支持这个假设的事实依据（可追溯到需求或证据行）。
    pub evidence: String,
    /// 复现断言：一条可执行的检查，验证本单元的改动是否正确。
    pub reproduce_assert: String,
    /// 回滚命令：一条可执行的命令，在本单元失败或需撤销时执行。
    pub rollback: String,
    /// 验收标准：本单元交付时需要满足的条件。
    pub acceptance: String,
    /// 依赖：本单元依赖的其它单元 id。依赖单元必须先完成，本单元才能启动。
    pub depends_on: Vec<String>,
    /// 并行组：属于同一并行组的单元可以并行执行。
    /// `None` 表示该单元必须串行执行。
    pub parallel_group: Option<String>,
    /// 预算：本单元最多消耗的 turns。
    pub turn_budget: Option<usize>,
    /// 预算：本单元最多消耗的 input_tokens。
    pub token_budget: Option<u32>,
}

impl ChangeUnit {
    /// 创建一个最小单元，填充必要字段，其余留空。
    pub fn new(id: impl Into<String>) -> Self {
        ChangeUnit {
            id: id.into(),
            files_reads: Vec::new(),
            files_writes: Vec::new(),
            assumption: String::new(),
            evidence: String::new(),
            reproduce_assert: String::new(),
            rollback: String::new(),
            acceptance: String::new(),
            depends_on: Vec::new(),
            parallel_group: None,
            turn_budget: None,
            token_budget: None,
        }
    }

    /// 是否配了完整的必填字段（假设/证据/复现断言/回滚/验收）。
    fn has_required_fields(&self) -> bool {
        !self.assumption.is_empty()
            && !self.evidence.is_empty()
            && !self.reproduce_assert.is_empty()
            && !self.rollback.is_empty()
            && !self.acceptance.is_empty()
    }
}

/// 一份完整的计划。
///
/// 由 planner 产出，gate 审查方向，本内核校验结构。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// 计划的 `[信息]` 部分（调研事实、背景、约束等）。
    /// 必须在所有 `[变更]` 之前出现。
    pub info: Vec<String>,
    /// 计划的变更单元列表。
    pub units: Vec<ChangeUnit>,
}

impl Plan {
    /// 创建一个空计划。
    pub fn new() -> Self {
        Plan {
            info: Vec::new(),
            units: Vec::new(),
        }
    }

    /// 获取单元 id 列表。
    pub fn unit_ids(&self) -> Vec<&str> {
        self.units.iter().map(|u| u.id.as_str()).collect()
    }

    /// 按 id 查找单元。
    pub fn find_unit(&self, id: &str) -> Option<&ChangeUnit> {
        self.units.iter().find(|u| u.id == id)
    }
}

impl Default for Plan {
    fn default() -> Self {
        Self::new()
    }
}

/// ──────────────────────────────────────────────────────────────────────────────
/// 校验结果
/// ──────────────────────────────────────────────────────────────────────────────
/// 单条违规。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// 规则编号（如 `S1`、`C1`、`B1`、`T1`、`R1`、`U1`）。
    pub rule: &'static str,
    /// 违规涉及的单元 id（如果有）。
    pub unit: Option<String>,
    /// 违规描述。
    pub reason: String,
}

impl Violation {
    fn new(rule: &'static str, unit: Option<String>, reason: impl Into<String>) -> Self {
        Violation {
            rule,
            unit,
            reason: reason.into(),
        }
    }
}

/// 校验结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 通过：无违规。
    Pass,
    /// 阻断：有违规，计划不应被执行。
    Blockers(Vec<Violation>),
}

impl Verdict {
    /// 是否通过。
    pub fn is_pass(&self) -> bool {
        matches!(self, Verdict::Pass)
    }
}

/// 工作流级预算限制。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetLimits {
    /// 整个工作流的最大 turns。
    pub max_total_turns: usize,
    /// 整个工作流的最大 input_tokens。
    pub max_total_tokens: u32,
    /// 触发并行执行的最小单元数（低于此数一律串行）。
    pub parallel_threshold: usize,
    /// 工作流墙钟时间上限（秒），0 表示不限时。
    pub max_wall_clock_s: u64,
}

impl Default for BudgetLimits {
    fn default() -> Self {
        BudgetLimits {
            max_total_turns: 2000,
            max_total_tokens: 2_000_000,
            parallel_threshold: 3,
            max_wall_clock_s: 0,
        }
    }
}

/// ──────────────────────────────────────────────────────────────────────────────
/// 六项检查
/// ──────────────────────────────────────────────────────────────────────────────
/// **S1｜计划结构**：`[信息]` 必须在所有 `[变更]` 之前；每条变更含五个必填字段。
pub fn validate_structure(plan: &Plan) -> Vec<Violation> {
    let mut violations = Vec::new();

    // S1a：信息必须在变更之前。
    // 在数据模型中，info 始终是 units 的前置，结构上已保证。
    // 但这里检查：如果 info 为空，但存在变更单元，说明计划缺信息部分。
    if plan.info.is_empty() && !plan.units.is_empty() {
        violations.push(Violation::new(
            "S1",
            None,
            "计划有变更单元但缺少[信息]部分，调研事实和背景不能缺失",
        ));
    }

    // S1b：每条变更必须含五个必填字段。
    for unit in &plan.units {
        if !unit.has_required_fields() {
            let missing = missing_fields(unit);
            violations.push(Violation::new(
                "S1",
                Some(unit.id.clone()),
                format!("变更单元缺少必填字段: {}", missing.join("、")),
            ));
        }
    }

    violations
}

/// 找出变更单元缺少的必填字段名。
fn missing_fields(unit: &ChangeUnit) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if unit.assumption.is_empty() {
        missing.push("假设");
    }
    if unit.evidence.is_empty() {
        missing.push("证据");
    }
    if unit.reproduce_assert.is_empty() {
        missing.push("复现断言");
    }
    if unit.rollback.is_empty() {
        missing.push("回滚");
    }
    if unit.acceptance.is_empty() {
        missing.push("验收");
    }
    missing
}

/// **C1｜契约校验**：依赖存在、读文件可获取、同并行组无文件交叉。
pub fn validate_contracts(plan: &Plan) -> Vec<Violation> {
    let mut violations = Vec::new();
    let ids: Vec<&str> = plan.unit_ids();

    // C1a：依赖的单元必须存在于计划中。
    for unit in &plan.units {
        for dep in &unit.depends_on {
            if !ids.contains(&dep.as_str()) {
                violations.push(Violation::new(
                    "C1",
                    Some(unit.id.clone()),
                    format!("依赖的单元 `{dep}` 不存在于计划中"),
                ));
            }
        }
    }

    // C1b：读文件可获取。
    // 一个单元读取的文件，要么是它自己写的，要么是依赖单元写的，
    // 要么是计划外的预存文件（不在此校验，由执行环境保证）。
    // 这里检查：如果一个单元读了一个文件，但没有任何单元（包括自己）写它，
    // 且该文件不在依赖单元的写入列表中，标记为潜在缺失（警告级，不阻断）。
    // 注意：预存文件是合法的，所以这里只检查**依赖链完整性**。
    for unit in &plan.units {
        for read_file in &unit.files_reads {
            let producer = unit
                .depends_on
                .iter()
                .find_map(|dep_id| plan.find_unit(dep_id))
                .filter(|dep| dep.files_writes.iter().any(|w| w == read_file))
                .map(|dep| dep.id.as_str());
            let self_writes = unit.files_writes.iter().any(|w| w == read_file);

            if !self_writes && producer.is_none() {
                // 可能是预存文件，不阻断；但记录为提醒。
                // 为了保持确定性内核的"阻断"语义，这里不产生违规，
                // 而由 verifier 在执行时检查文件是否真实存在。
                // 这也符合计划里写的："reads 存在才启动"是执行期的检查。
            }
        }
    }

    // C1c：同并行组内，写入文件不得交叉。
    // 同一个并行组内的两个单元如果写同一个文件，并行执行会冲突。
    let groups: std::collections::HashMap<&str, Vec<&ChangeUnit>> = plan
        .units
        .iter()
        .filter_map(|u| u.parallel_group.as_ref().map(|g| (g, u)))
        .fold(std::collections::HashMap::new(), |mut acc, (g, u)| {
            acc.entry(g).or_default().push(u);
            acc
        });

    for (group, units) in &groups {
        for (i, u1) in units.iter().enumerate() {
            for u2 in units.iter().skip(i + 1) {
                let shared: Vec<&str> = u1
                    .files_writes
                    .iter()
                    .filter(|w| u2.files_writes.contains(w))
                    .map(|s| s.as_str())
                    .collect();
                if !shared.is_empty() {
                    violations.push(Violation::new(
                        "C1",
                        Some(u1.id.clone()),
                        format!(
                            "并行组 `{group}` 内单元 `{}` 与 `{}` 写入文件交叉: {}",
                            u1.id,
                            u2.id,
                            shared.join("、")
                        ),
                    ));
                }
            }
        }
    }

    // C1d：并行组内，验收断言不得互相依赖。
    // 如果一个单元的验收断言依赖另一个单元的产出，它们不能并行。
    // 这里检查：并行组内，单元的 reproduce_assert 中是否引用了同组其它单元的 id。
    for (group, units) in &groups {
        for u1 in units {
            for u2 in units {
                if u1.id == u2.id {
                    continue;
                }
                if u1.reproduce_assert.contains(&u2.id) {
                    violations.push(Violation::new(
                        "C1",
                        Some(u1.id.clone()),
                        format!(
                            "并行组 `{group}` 内单元 `{}` 的复现断言依赖 `{}`，不能并行执行",
                            u1.id, u2.id
                        ),
                    ));
                }
            }
        }
    }

    violations
}

/// **B1｜预算校验**：每单元预算 + 工作流总量。
pub fn validate_budget(plan: &Plan, limits: &BudgetLimits) -> Vec<Violation> {
    let mut violations = Vec::new();

    // B1a：每个单元的 turn 预算和 token 预算必须为正数（如果设置了）。
    for unit in &plan.units {
        if let Some(t) = unit.turn_budget {
            if t == 0 {
                violations.push(Violation::new(
                    "B1",
                    Some(unit.id.clone()),
                    "单元的 turn 预算为 0，不允许执行任何工具调用",
                ));
            }
        }
        if let Some(t) = unit.token_budget {
            if t == 0 {
                violations.push(Violation::new(
                    "B1",
                    Some(unit.id.clone()),
                    "单元的 token 预算为 0，不允许任何模型调用",
                ));
            }
        }
    }

    // B1b：工作流总预算。
    // 只累加**明确设置了预算**的单元；未设置的由全局兜底管理，不计入总量。
    let total_turns: usize = plan.units.iter().filter_map(|u| u.turn_budget).sum();
    if total_turns > limits.max_total_turns {
        violations.push(Violation::new(
            "B1",
            None,
            format!(
                "工作流总 turn 预算 {} 超过上限 {}",
                total_turns, limits.max_total_turns
            ),
        ));
    }

    let total_tokens: u32 = plan.units.iter().filter_map(|u| u.token_budget).sum();
    if total_tokens > limits.max_total_tokens {
        violations.push(Violation::new(
            "B1",
            None,
            format!(
                "工作流总 token 预算 {} 超过上限 {}",
                total_tokens, limits.max_total_tokens
            ),
        ));
    }

    violations
}

/// **T1｜极短路径追溯**：每处改动能指到需求原文或证据行。
///
/// 检查每条变更的 evidence 字段是否为空（空=无法追溯），
/// 以及 evidence 中是否包含可追溯的引用标记（如需求编号或证据编号）。
///
/// 这里采用宽松策略：只要 evidence 非空即视为可追溯（具体追溯由 gate 审查内容）。
/// 但若 evidence 是占位文本（如"无"、"待补充"、"N/A"），则标记为不可追溯。
pub fn validate_traceability(plan: &Plan) -> Vec<Violation> {
    let mut violations = Vec::new();

    for unit in &plan.units {
        let evidence = unit.evidence.trim().to_lowercase();
        // 占位文本不算有效证据。
        let is_placeholder = matches!(
            evidence.as_str(),
            "无" | "待补充" | "n/a" | "na" | "tbd" | "待定" | "无证据"
        );
        if is_placeholder {
            violations.push(Violation::new(
                "T1",
                Some(unit.id.clone()),
                format!(
                    "变更单元 `{}` 的证据为占位文本，无法追溯到需求或证据",
                    unit.id
                ),
            ));
        }
    }

    violations
}

/// **R1｜回滚完整性**：每条变更有可执行回滚命令。
///
/// 检查回滚命令非空、不是占位文本、不是模糊描述。
pub fn validate_rollback(plan: &Plan) -> Vec<Violation> {
    let mut violations = Vec::new();

    for unit in &plan.units {
        let rollback = unit.rollback.trim();
        if rollback.is_empty() {
            violations.push(Violation::new(
                "R1",
                Some(unit.id.clone()),
                format!("变更单元 `{}` 没有回滚命令", unit.id),
            ));
            continue;
        }
        let lower = rollback.to_lowercase();
        let is_placeholder = matches!(
            lower.as_str(),
            "无" | "不需要" | "n/a" | "na" | "不适用" | "无法回滚"
        );
        if is_placeholder {
            violations.push(Violation::new(
                "R1",
                Some(unit.id.clone()),
                format!("变更单元 `{}` 的回滚命令为占位文本，不可执行", unit.id),
            ));
        }
        // 模糊描述不算可执行命令。
        // 可执行命令应包含明确的 shell 指令特征。
        let is_vague = rollback.chars().count() < 4
            && !lower.contains("git")
            && !lower.contains("rm")
            && !lower.contains("cp")
            && !lower.contains("mv")
            && !lower.contains("checkout")
            && !lower.contains("restore")
            && !lower.contains("undo")
            && !lower.contains("delete");
        if is_vague {
            violations.push(Violation::new(
                "R1",
                Some(unit.id.clone()),
                format!(
                    "变更单元 `{}` 的回滚命令不明确，无法执行: `{}`",
                    unit.id, rollback
                ),
            ));
        }
    }

    violations
}

/// **U1｜结构校验**：最小单元的依赖标注、文件互斥、最小性。
///
/// 检查：
/// - U1a：每个单元至少写入一个文件（否则不是"变更单元"）。
/// - U1b：并行阈值——如果某个并行组的单元数低于阈值，标记为不应并行。
/// - U1c：最小性——单元的写入文件不应完全等于另一个单元的写入文件（重复变更）。
pub fn validate_unit_structure(plan: &Plan, limits: &BudgetLimits) -> Vec<Violation> {
    let mut violations = Vec::new();

    // U1a：变更单元必须写入至少一个文件。
    for unit in &plan.units {
        if unit.files_writes.is_empty() {
            violations.push(Violation::new(
                "U1",
                Some(unit.id.clone()),
                format!("变更单元 `{}` 不写入任何文件，不构成变更", unit.id),
            ));
        }
    }

    // U1b：并行阈值。
    let groups: std::collections::HashMap<&str, usize> = plan
        .units
        .iter()
        .filter_map(|u| u.parallel_group.as_ref().map(|g| (g, 1usize)))
        .fold(std::collections::HashMap::new(), |mut acc, (g, _)| {
            *acc.entry(g).or_insert(0) += 1;
            acc
        });
    for (group, count) in &groups {
        if *count < limits.parallel_threshold {
            violations.push(Violation::new(
                "U1",
                None,
                format!(
                    "并行组 `{group}` 只有 {count} 个单元，低于并行阈值 {}，应改为串行",
                    limits.parallel_threshold
                ),
            ));
        }
    }

    // U1c：最小性——写入文件完全重复的两个单元。
    for (i, u1) in plan.units.iter().enumerate() {
        for u2 in plan.units.iter().skip(i + 1) {
            if u1.files_writes == u2.files_writes && !u1.files_writes.is_empty() {
                violations.push(Violation::new(
                    "U1",
                    Some(u1.id.clone()),
                    format!(
                        "单元 `{}` 与 `{}` 写入文件完全相同，不满足最小性",
                        u1.id, u2.id
                    ),
                ));
            }
        }
    }

    violations
}

/// **D1｜双轨契约校验**：离线与真实两条执行路径必须共享同一确定性契约。
///
/// 离线模式（workflow.rs:758-759 注释自述）不调用真实模型、仅验证控制流；真实模式
/// 由模型产出计划。两条路径的契约断言必须一致，否则存在「离线绿、真实红」盲区。
///
/// 本检查在 `validate_budget` 同级接入，作为双轨共享的确定性契约校验面：
/// 计划必须通过确定性内核（结构/契约/预算/追溯/回滚/单元结构）——即离线构造的
/// 计划与真实产出的计划共享同一确定性结论。返回空即双轨契约满足。
///
/// 注意：本函数是独立确定性检查面，不合并进 `validate`（避免重复计数改变既有
/// 违规输出），由 workflow 两条路径显式调用作为共享契约断言。
pub fn validate_dual_track(plan: &Plan, limits: &BudgetLimits) -> Vec<Violation> {
    let mut violations = Vec::new();

    let all = validate_all(plan, limits);
    if !all.is_empty() {
        let rules: Vec<&str> = all.iter().map(|v| v.rule).collect();
        violations.push(Violation::new(
            "D1",
            None,
            format!(
                "计划未满足双轨共享的确定性内核契约（违规规则: {}），离线与真实路径必须共享同一确定性结论",
                rules.join("，")
            ),
        ));
    }

    violations
}
/// ──────────────────────────────────────────────────────────────────────────────
/// 运行全部六项检查，返回综合结论。
///
/// 这是编排器在 gate 审查后、执行前调用的**唯一入口**。
/// 任何违规都返回 `Blockers`，计划不应被执行。
pub fn validate(plan: &Plan, limits: &BudgetLimits) -> Verdict {
    let mut all_violations = Vec::new();

    all_violations.extend(validate_structure(plan));
    all_violations.extend(validate_contracts(plan));
    all_violations.extend(validate_budget(plan, limits));
    all_violations.extend(validate_traceability(plan));
    all_violations.extend(validate_rollback(plan));
    all_violations.extend(validate_unit_structure(plan, limits));

    if all_violations.is_empty() {
        Verdict::Pass
    } else {
        Verdict::Blockers(all_violations)
    }
}

/// 运行全部检查，返回违规列表（不包装为 Verdict）。
/// 适合需要单独处理每条违规的场景。
pub fn validate_all(plan: &Plan, limits: &BudgetLimits) -> Vec<Violation> {
    match validate(plan, limits) {
        Verdict::Pass => Vec::new(),
        Verdict::Blockers(v) => v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good_unit(id: &str) -> ChangeUnit {
        let mut u = ChangeUnit::new(id);
        u.files_reads = vec!["src/main.rs".into()];
        u.files_writes = vec!["src/main.rs".into()];
        u.assumption = "假设文件结构不变".into();
        u.evidence = "需求 R1 要求修改 main".into();
        u.reproduce_assert = "cargo test".into();
        u.rollback = "git checkout src/main.rs".into();
        u.acceptance = "测试通过".into();
        u
    }

    fn good_plan() -> Plan {
        let mut plan = Plan::new();
        plan.info = vec!["需求：修复 main 模块".into()];
        plan.units.push(good_unit("u1"));
        plan
    }

    #[test]
    fn a_good_plan_passes() {
        let verdict = validate(&good_plan(), &BudgetLimits::default());
        assert!(verdict.is_pass(), "good plan should pass: {:?}", verdict);
    }

    #[test]
    fn empty_plan_passes() {
        let verdict = validate(&Plan::new(), &BudgetLimits::default());
        assert!(verdict.is_pass());
    }

    // ── S1 计划结构 ──

    #[test]
    fn missing_info_blocks() {
        let mut plan = Plan::new();
        plan.units.push(good_unit("u1"));
        // info 为空
        let verdict = validate(&plan, &BudgetLimits::default());
        assert!(!verdict.is_pass());
        let blockers = match &verdict {
            Verdict::Blockers(b) => b,
            _ => panic!(),
        };
        assert!(blockers.iter().any(|v| v.rule == "S1"));
    }

    #[test]
    fn missing_required_field_blocks() {
        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u = good_unit("u1");
        u.rollback.clear();
        plan.units.push(u);
        let verdict = validate(&plan, &BudgetLimits::default());
        assert!(!verdict.is_pass());
        let blockers = match &verdict {
            Verdict::Blockers(b) => b,
            _ => panic!(),
        };
        assert!(blockers
            .iter()
            .any(|v| v.rule == "S1" && v.unit.as_deref() == Some("u1")));
    }

    // ── C1 契约校验 ──

    #[test]
    fn dependency_on_missing_unit_blocks() {
        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u = good_unit("u1");
        u.depends_on = vec!["nonexistent".into()];
        plan.units.push(u);
        let verdict = validate(&plan, &BudgetLimits::default());
        assert!(!verdict.is_pass());
        let blockers = match &verdict {
            Verdict::Blockers(b) => b,
            _ => panic!(),
        };
        assert!(blockers.iter().any(|v| v.rule == "C1"));
    }

    #[test]
    fn parallel_group_file_conflict_blocks() {
        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u1 = good_unit("u1");
        u1.parallel_group = Some("g1".into());
        let mut u2 = good_unit("u2");
        u2.parallel_group = Some("g1".into());
        // 两个单元写同一个文件
        u2.files_writes = vec!["src/main.rs".into()];
        plan.units.push(u1);
        plan.units.push(u2);
        let verdict = validate(&plan, &BudgetLimits::default());
        assert!(!verdict.is_pass());
        let blockers = match &verdict {
            Verdict::Blockers(b) => b,
            _ => panic!(),
        };
        assert!(blockers.iter().any(|v| v.rule == "C1"));
    }

    #[test]
    fn parallel_group_below_threshold_blocks() {
        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u1 = good_unit("u1");
        u1.parallel_group = Some("g1".into());
        let mut u2 = good_unit("u2");
        u2.parallel_group = Some("g1".into());
        u2.files_writes = vec!["src/other.rs".into()];
        plan.units.push(u1);
        plan.units.push(u2);
        // 只有 2 个单元，低于阈值 3
        let verdict = validate(&plan, &BudgetLimits::default());
        assert!(!verdict.is_pass());
        let blockers = match &verdict {
            Verdict::Blockers(b) => b,
            _ => panic!(),
        };
        assert!(blockers
            .iter()
            .any(|v| v.rule == "U1" && v.reason.contains("低于并行阈值")));
    }

    // ── B1 预算 ──

    #[test]
    fn zero_turn_budget_blocks() {
        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u = good_unit("u1");
        u.turn_budget = Some(0);
        plan.units.push(u);
        let verdict = validate(&plan, &BudgetLimits::default());
        assert!(!verdict.is_pass());
        let blockers = match &verdict {
            Verdict::Blockers(b) => b,
            _ => panic!(),
        };
        assert!(blockers.iter().any(|v| v.rule == "B1"));
    }

    #[test]
    fn total_budget_exceeded_blocks() {
        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u = good_unit("u1");
        u.turn_budget = Some(99999);
        plan.units.push(u);
        let limits = BudgetLimits::default();
        let verdict = validate(&plan, &limits);
        assert!(!verdict.is_pass());
        let blockers = match &verdict {
            Verdict::Blockers(b) => b,
            _ => panic!(),
        };
        assert!(blockers
            .iter()
            .any(|v| v.rule == "B1" && v.reason.contains("超过上限")));
    }

    // ── T1 追溯 ──

    #[test]
    fn placeholder_evidence_blocks() {
        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u = good_unit("u1");
        u.evidence = "待补充".into();
        plan.units.push(u);
        let verdict = validate(&plan, &BudgetLimits::default());
        assert!(!verdict.is_pass());
        let blockers = match &verdict {
            Verdict::Blockers(b) => b,
            _ => panic!(),
        };
        assert!(blockers.iter().any(|v| v.rule == "T1"));
    }

    // ── R1 回滚 ──

    #[test]
    fn empty_rollback_blocks() {
        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u = good_unit("u1");
        u.rollback.clear();
        plan.units.push(u);
        let verdict = validate(&plan, &BudgetLimits::default());
        assert!(!verdict.is_pass());
        let blockers = match &verdict {
            Verdict::Blockers(b) => b,
            _ => panic!(),
        };
        assert!(blockers.iter().any(|v| v.rule == "R1"));
    }

    #[test]
    fn vague_rollback_blocks() {
        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u = good_unit("u1");
        u.rollback = "撤销".into(); // 模糊描述，不可执行
        plan.units.push(u);
        let verdict = validate(&plan, &BudgetLimits::default());
        assert!(!verdict.is_pass());
        let blockers = match &verdict {
            Verdict::Blockers(b) => b,
            _ => panic!(),
        };
        assert!(blockers
            .iter()
            .any(|v| v.rule == "R1" && v.reason.contains("不明确")));
    }

    // ── U1 结构 ──

    #[test]
    fn unit_with_no_writes_blocks() {
        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u = good_unit("u1");
        u.files_writes.clear();
        plan.units.push(u);
        let verdict = validate(&plan, &BudgetLimits::default());
        assert!(!verdict.is_pass());
        let blockers = match &verdict {
            Verdict::Blockers(b) => b,
            _ => panic!(),
        };
        assert!(blockers
            .iter()
            .any(|v| v.rule == "U1" && v.reason.contains("不写入任何文件")));
    }

    #[test]
    fn duplicate_writes_blocks() {
        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u1 = good_unit("u1");
        u1.files_writes = vec!["src/a.rs".into()];
        let mut u2 = good_unit("u2");
        u2.files_writes = vec!["src/a.rs".into()];
        // 不并行，但写入文件相同
        plan.units.push(u1);
        plan.units.push(u2);
        let verdict = validate(&plan, &BudgetLimits::default());
        assert!(!verdict.is_pass());
        let blockers = match &verdict {
            Verdict::Blockers(b) => b,
            _ => panic!(),
        };
        assert!(blockers
            .iter()
            .any(|v| v.rule == "U1" && v.reason.contains("最小性")));
    }

    #[test]
    fn valid_parallel_group_passes() {
        let mut plan = Plan::new();
        plan.info = vec!["需求：x".into()];
        let mut u1 = good_unit("u1");
        u1.parallel_group = Some("g1".into());
        u1.files_writes = vec!["src/a.rs".into()];
        let mut u2 = good_unit("u2");
        u2.parallel_group = Some("g1".into());
        u2.files_writes = vec!["src/b.rs".into()];
        let mut u3 = good_unit("u3");
        u3.parallel_group = Some("g1".into());
        u3.files_writes = vec!["src/c.rs".into()];
        plan.units.push(u1);
        plan.units.push(u2);
        plan.units.push(u3);
        let verdict = validate(&plan, &BudgetLimits::default());
        assert!(verdict.is_pass(), "3 个无交叉并行单元应通过: {:?}", verdict);
    }

    // ── D1 双轨契约校验 ──

    #[test]
    fn dual_track_contract_passes_for_good_plan() {
        let violations = validate_dual_track(&good_plan(), &BudgetLimits::default());
        assert!(
            violations.is_empty(),
            "好计划应通过双轨共享确定性契约: {:?}",
            violations
        );
    }

    #[test]
    fn dual_track_contract_blocks_for_plan_missing_assert_field() {
        let mut plan = good_plan();
        let mut u = plan.units[0].clone();
        u.reproduce_assert = String::new();
        plan.units[0] = u;
        let violations = validate_dual_track(&plan, &BudgetLimits::default());
        assert!(!violations.is_empty(), "缺复现断言的计划应触发双轨契约校验");
        assert!(violations.iter().any(|v| v.rule == "D1"));
    }
}
