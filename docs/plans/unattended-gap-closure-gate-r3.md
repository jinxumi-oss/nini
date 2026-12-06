# Gate（复审 r3）

VERDICT: REVISE

被审计划：`/home/jin/nini/docs/plans/unattended-gap-closure-plan.md`（文内标注【r2】）
上轮报告：`unattended-gap-closure-gate-r2.md`（8 项）
说明：本岗无 shell，抽核以 read/grep 直读源文件为准（下文「文件:行 + 实际内容」，无退出码，与 r2 同法）。

## 上轮 8 项消解情况

1. **U1 举证（原 BLOCKER 1）— 形式消解，引入新扩展**：计划已改为「ok 后输出质量门」，并抽核 `workflow.rs:381-383 is_ok = error.is_none()`、`:636 RoleOutput::ok(stage, collected)` 成立。但 scout/verifier 质量门无任何「空产出曾发生」的证据（见第 7 条）。
2. **Stopped 归类（原 BLOCKER 2）— 部分消解**：`:1594` 串行 match 已按 verdict 细化（WorkerFailed 单独分支），抽核一致。但并行路径仍按行号整段归类（见第 2 条），单元级重跑机制仍未定义（见第 3 条）。
3. **不重试类别（原 BLOCKER 3）— 消解**：U1 契约写死「err 含『预算超限』(:628-630) / agent aborted (:618) → 不重试」，抽核 `:619-621` `RoleOutput::err(stage,"agent aborted")`、`:628-630` `RoleOutput::err(stage, format!("预算超限中止: {reason}"))` 一致；并有 `::no_retry_on_budget_or_abort` 用例。
4. **U2 断言假绿（原 BLOCKER 4）— 未消解，换了通道**：改用 `--exact`，但测试路径少一层模块（见第 1 条），`--exact` 零命中时 cargo test 仍退出 0。
5. **决策口径（原 BLOCKER 5）— 部分消解**：状态文件已新增「裁决（gate r2 询问 A/B）：…取 A…撤销决策1，由决策5替代」；但 决策4 未被撤销/限定范围（见第 5 条）。
6. **NIT --tier 默认**：已写死 standard（`--tier 默认 standard`），抽核 `workflow.rs:3941 cfg.enable_scout = tier.enable_scout() // false for minimal` 一致。**消解**。
7. **NIT D3 fixture 内联**：D3 已写「命令内联」。**消解**。
8. **NIT fixture 内容**：U2 已写死回合内容（facts 标签 / 可解析计划 / 首行 APPROVE / 写 out.txt / 通过判定）。**消解**（但对齐关系见第 2、3 条的 verdict 分类）。

## 仍存在的问题

- [BLOCKER] 问题: Q3 | 计划条目: U2 复现断言 + D1/U5 精确用例守卫 | 缺口: `--exact workflow_e2e::mock_roles_full_pipeline` 路径少一层模块：`main.rs:30` 声明 `mod workflow_e2e;`，而 `workflow_e2e.rs:14` 内又是 `#[cfg(test)] mod workflow_e2e {`，既有用例真实路径为 `workflow_e2e::workflow_e2e::full_pipeline_with_vision_scout`。`--exact` 零命中时 libtest 仍返回 0 且打印「0 passed」，D1/D5 只断言退出码 0 → 假绿通道未关闭。 | 依据: `main.rs:30`、`workflow_e2e.rs:14`、`workflow_e2e.rs:73 #[tokio::test] async fn full_pipeline_with_vision_scout()` | 建议: 写死完整测试路径（含内层 `workflow_e2e::` 或明确新用例放在内层 mod 之外），并断言输出含 `1 passed` / 该测试行含 `... ok`。

- [BLOCKER] 问题: Q1+Q2 | 计划条目: U1「Stopped 触发点全量归类」`:1501-1506` 与 worker 重跑 | 缺口: 并行路径的 verdict 信息在闭包内已被压成字符串——`:1479-1500` 把 `Truncated/MissingWrites/WorkerFailed/MissingReads` 全部 `Err(format!(...))`，外层只用 `Ok(Err(msg))` → `:1501-1506`。计划把 `:1501-1506` 整段归「重试类」，于是并行模式下 `MissingWrites/MissingReads/Truncated` 也会被重执行 ≤3 次，与自述「结构性不重试/确定性检查重试同结论」直接矛盾（同解析代价、同结论）。 | 依据: `workflow.rs:1479-1500`（四种 verdict → 统一 `Err(format!`）、`workflow.rs:1501-1506`（`Ok(Err(msg))` 无 verdict）、`workflow.rs:1586-1604`（串行 match 保留 verdict） | 建议: 归类按判定来源而非行号：让并行闭包返回 `ContractVerdict`（或带类别的错误），`:1501-1506` 内再按 `WorkerFailed` 单独可重试。

- [BLOCKER] 问题: Q1+Q2 | 计划条目: U1「worker 单元级重跑」 | 缺口: 重跑机制仍无落点：没写改哪个函数、并行路径如何把单个单元重新入队（JoinSet/`in_degree` 结构）、重跑时如何重判契约与累加 `changes`；且「基线已恢复，无需重新快照」与代码相反——`:1444-1447`（并行）与 `:1555-1562`（串行）在每个单元执行前**无条件** `snapshot_files`，回环重跑必然再快照一次。U1 唯一给出的签名是 stage 级 `run_stage_with_retry`，覆盖不了单元级重跑。 | 依据: `workflow.rs:1444-1447`、`:1555-1562`、`:2398-2410 cleanup_baselines`、`:2413-2420 rollback_unit` | 建议: 写明重跑落点（串行 for 回环 / 并行重新 spawn）与快照语义（重跑前是否保基线），并给 `worker_unit_retry_after_rollback` 明确改哪段。

- [BLOCKER] 问题: Q1 | 计划条目: U1 降级契约「:1145/:1156 修订失败：修订预算（max_revise_rounds）未用尽则重试 1 次」 | 缺口: 条件自我否定。`max_revise_rounds` 的语义是 gate REVISE 轮次（`workflow.rs:43` 注释、`:1118` 用 `==0` 判 Stopped、默认 `:70 max_revise_rounds: 1`），而 `:1130-1148` 的这次 planner 修订本身就是那唯一一轮；「未用尽」在默认配置下永不成立 → `:1145` 实际仍零重试，却出现在「重试类」表里，与 UAP 决策规则「阶段重试 3 次，重试仍败才按白名单处置」不符。 | 依据: `workflow.rs:43`、`:70`、`:1117-1119`、`:1130-1148` | 建议: 用独立的重试计数（与 gate REVISE 轮次解耦）表达「修订失败重试 ≤3 次」，并给该路径的用例。

- [BLOCKER] 问题: Q1（需求歧义） | 计划条目: U1 `:1145` 处置 + 已决口径 1 | 缺口: 状态文件新增日志只撤销决策1，决策4「规划岗修订超时（wallClock 预算耗尽），由主 agent 收口修订计划」仍然有效，且正对 `:1145` 场景；计划把它改为「重试仍败 → Stopped」。执行者无法判断 wallClock 耗尽的修订失败应「主 agent 收口继续」还是「Stopped 等授权」。 | 依据: `/home/jin/.pi/agent/data/uap/nini-unattended-gap-closure.json` 日志[3]（决策4）与日志[5]（裁决仅写「撤销决策1，由决策5替代」） | 建议: **需要人澄清：规划岗修订超时/`:1145` 以哪条为准？** 口径 A（计划现版）= 重试仍败即 Stopped → 无人值守中断等人工；口径 B（决策4）= 主 agent 收口修订继续 → 无人值守不断，但修订无新增视角。确认后同步改写 UAP 日志（撤销或限定决策4 适用范围）或改计划。

- [BLOCKER] 问题: Q3 | 计划条目: U3 脚本契约 + D3 | 缺口: DoD D3 原文要求「能检出并触发续跑（mock 模式）」，但 U3 契约的调用是 `nini workflow <task-id> --requirement <原始需求>`，无 `--mock-roles`（也无注入命令的开关），而 UAP 决策规则写明「本地模型端口当前全 DOWN」。于是非 dry-run 触发在 D3 环境里必然失败 → U3 退出码 1 且「触发成功才回写日志」→ D3「触发后断言 日志 新增条目」不可达。 | 依据: DoD D3 判定原文；UAP 决策规则「本地模型端口当前全 DOWN」；U3 契约（无 mock 透传）；计划 U2 的 `--mock-roles` 仅存在于 CLI | 建议: U3 增 `--mock-roles`（或 `--nini-cmd "<cmd>"` 注入）并透传给 `nini workflow`，D3 非 dry-run 断言用该通道。

- [BLOCKER] 问题: Q5 | 计划条目: U1 输出质量门（scout / verifier 两条） | 缺口: 需求缺口 2 是「停止白名单未对齐」，没有任何观测显示 scout 产出过空 facts 或 verifier 产出过空 verify；新增「空产出→重试」属需求未要求的防御性检查，且把 scout/verifier 的模型调用上限从 1 次抬到 4 次，与「不重构、最小闭合」红线相悖。planner 的 `parse_plan` 重试有 `:1065` 这一真实 Stopped 点作依据，可保留。 | 依据: 计划内 Risks 自述「同 prompt 重试修好解析/传输失败尚无观测样本」；无任何 repro 行显示空 facts/空 verify；`workflow.rs:1025/1218` 仅 `!is_ok()` 触发 | 建议: 删除 scout/verifier 质量门，仅保留「传输层幸存错误 + planner 计划解析失败」作为重试对象；若坚持保留，须给出该类失败实际发生过的观测证据。

- [NIT] 计划条目: U2 构造路径 + app.rs | 建议: `--mock-roles` 要求「全岗位强制为 ProgrammedProvider」，与「复用 `build_role_providers`（models.json 岗位映射）并把 `app.rs:1143` 提 pub(crate)」互斥；若只走 fixture，则 `app.rs` 的改动不必要，应从 U2 写入/回滚清单移除。

- [NIT] 计划条目: U1 复现断言 | 建议: 断言里仍是占位符 `workflow::tests::retry_layer::<各用例名>`；直接在单元表里写死四个用例名（D1 已有）。

## 抽核证据（read/grep 直读，无 shell → 无退出码）

| 计划引用 | 实际内容 | 结论 |
|---|---|---|
| `workflow.rs:381-383` / `:633-637` | `pub fn is_ok(&self) -> bool { self.error.is_none() }`；末尾 `_ => RoleOutput::ok(stage, collected)` | 成立（空输出不失败） |
| `workflow.rs:618` / `:628-630` | `Ok(AgentEvent::Aborted) => return RoleOutput::err(stage,"agent aborted")`；`return RoleOutput::err(stage, format!("预算超限中止: {reason}"))` | 不重试类可判定 |
| `workflow.rs:1117-1119` | `// REVISE：定点修，≤ max_revise_rounds 轮` + `if self.config.max_revise_rounds == 0 { return Stopped(...) }` | max_revise_rounds = gate 轮次，非重试预算 |
| `workflow.rs:43` / `:70` | `pub max_revise_rounds: usize`（注释「gate 模型审查后 REVISE 的最大轮次」）/ `max_revise_rounds: 1` | 「未用尽 → 重试 1 次」永不成立 |
| `workflow.rs:1479-1500` | 闭包内 `ContractVerdict::Truncated/MissingWrites/WorkerFailed/MissingReads` 全 `Err(format!(...))` | 并行路径 verdict 丢失（BLOCKER 2） |
| `workflow.rs:1501-1506` | `Ok(Err(msg)) => { rollback_unit(...); return Err(WorkflowResult::Stopped(msg)) }` | 无法区分结构性/可重试 |
| `workflow.rs:1586-1604` | 串行：`Truncated` → `:1590` Stopped；`_` → `:1600` `契约违约: {:?}`（含 WorkerFailed） | r2 已按 verdict 细化的目标成立 |
| `workflow.rs:1444-1447` / `:1555-1562` | 单元执行前无条件 `snapshot_files(dir, &task_dir_buf, &writes)` / `snapshot_files(dir, task_dir, &writes)` | 「无需重新快照」与代码冲突 |
| `workflow.rs:1864-1878` | `pub enum ContractVerdict { Pass, MissingReads(Vec<String>), MissingWrites(Vec<String>), WorkerFailed, Truncated(String) }` | WorkerFailed 可单独分支 |
| `main.rs:30` + `workflow_e2e.rs:14` | `mod workflow_e2e;` / `#[cfg(test)] mod workflow_e2e {` | 实际测试名双层模块（BLOCKER 1） |
| `workflow_e2e.rs:73-97` | `#[tokio::test] async fn full_pipeline_with_vision_scout()` + 8126/8790/8793 不可达即 `return` | 跳过行为仍在（--exact 需精确名） |
| `app.rs:1143` / `tool_registry.rs:49` | `fn build_role_providers(`（无 pub）/ `pub(crate) fn build_workflow_tools(cfg, cwd)` | 引用成立 |
| UAP json 日志[3]/[5] | 决策4「规划岗修订超时…由主 agent 收口」；[5]「裁决…取 A…撤销决策1」 | 决策4 未撤销（BLOCKER 5） |
| UAP json DoD D3 | 「检出并触发续跑（mock 模式）」 | U3 无 mock 透传（BLOCKER 6） |
