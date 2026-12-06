# Gate（第五轮复审：r4 七项意见消解核验）

VERDICT: REVISE

## r4 七项意见逐条核验

1. 并行组单元级重跑（BLOCKER）→ **已消解**。计划「【r4】并行组失败保持 Stopped（不重试）」+ Out of scope「不做并行组单元级重跑」+ 已决口径 6；:1501-1506 `Ok(Err(msg))` 保持现状（核验 workflow.rs:1501-1506 确为 `rollback_unit` → `return Err(Stopped)`）；:2413-2440 rollback_unit 为全局遍历基线目录，与计划描述一致。
2. 预算/abort 排除先于重试（BLOCKER）→ **已消解**。计划语义「失败后先判类别——err 含『预算超限』(:628-630) 或 aborted(:618) → 不重试」，且「阶段级与单元级统一」（已决口径 5、U1 单元级分支同口径）。核验 workflow.rs:630 `format!("预算超限中止: {reason}")`、:618 `RoleOutput::err(stage, "agent aborted")`，均出现在 `RoleOutput::err` 文本中，`out.error()` 可含。
3. 每次重试重建 agent（BLOCKER）→ **已消解**。`run_stage_with_retry` 签名不含 `&mut Agent`，内部 `build_role_agent(role, provider, tools)` 新建（核验 workflow.rs:510-530：`build_role_agent` 返回 owned `Agent`，`build_run_config(role)` 自行取配置，无需外部 config）。
4. 并行新逻辑复现断言（BLOCKER）→ **已消解（断言内容仍弱，见 NIT）**。U1 复现断言、D1、D5 均含 `workflow::tests::retry_layer::parallel_group_failure_stops_without_retry`。
5. U3 二进制解析 + D3 build 前置（BLOCKER）→ **已消解（默认值写法见 NIT）**。U3 契约含 `NINI_BIN` 解析 + 缺失/无 workflow 子命令退出码 2；D3 含 `cargo build -p nini-cli`（capture-tui.sh:31 确为 `NINI_BIN="${NINI_BIN:-$REPO/target/debug/nini}"`）。
6. 前缀匹配含变量 id（NIT）→ **已消解**。串行路径改为显式 `ContractVerdict::WorkerFailed` 分支（workflow.rs:1864-1875 枚举可判定），无字符串前缀判定。
7. 并行 reads 文本映射表（NIT）→ **已消解**。并行重试撤回后计划不再需要前缀映射；:1464-1481 现为 `evaluate_contract` → 消息字符串，计划仅保留「保持现状 Stopped」。

## 仍存在的 BLOCKER

- [BLOCKER] 问题: Q2 | 计划条目: U1「worker 单元级重试仅串行路径」/ :1594 细化 | 缺口: 重试前的基线处置顺序与现有实现冲突，计划原话「重新进入同一执行路径（:1542 snapshot_files 自然重新快照，无需额外逻辑；rollback 已恢复基线）」不成立：(a) workflow.rs:2371-2397 `snapshot_files` 对已存在文件**无条件**覆盖基线备份，对不存在文件只追加 `.missing__` 标记，无「已有基线则跳过」守卫；(b) workflow.rs:2413-2440 `rollback_unit` 只还原文件、**不清理**基线目录里的备份与 `.missing__` 标记；(c) 串行路径首次失败时 rollback 在 `_` 分支内（:1594-1600）执行后即 `return Stopped`，重试分支若不先 rollback 就直接重入 :1542，则第二次快照会把第 1 次尝试的坏内容当作「原始基线」写回（后续 rollback 还原坏内容，用户文件被静默污染）；若先 rollback 再重入，则第 1 次留下的 `.missing__` 标记仍在，最终 rollback 遍历时「删文件」与「写回备份」两条路径并存，结果取决于目录遍历顺序（原存文件可被误删）。两种实现都比现状更糟。 | 依据: workflow.rs:2371-2397、:2398-2411、:2413-2440、:1570-1600 | 建议: 在计划里写死每轮失败后的固定序列「`cleanup_baselines`(该单元) → `rollback_unit` → 重新 `snapshot_files`」，删掉「无需额外逻辑」这句；`worker_unit_retry_after_rollback` 用例须断言重试仍败后目标文件恢复到**第一次执行前**的内容（含「原本不存在 → 现在不存在」）。

- [BLOCKER] 问题: Q3 | 计划条目: U2「fixture 脚本内容写死」/ D2 / D5 | 缺口: 写死的 planner fixture 内容不满足 gate 确定性内核，按字面实现 D2/D5 必然停在 workflow.rs:1080-1084（`assert_dual_track_contract` 违规 → Stopped），「退出码 0 + 六件套齐备」不可能达成。要求来自 gate.rs:82-89 `has_required_fields` / `missing_fields`（假设、证据、复现断言、回滚、验收**五字段均须非空**）与 gate.rs:204（`plan.info.is_empty() && !units.is_empty()` → S1 违规）；而计划只写「可解析计划（`# 计划`/`## 变更` + 单行单元，`写入`=out.txt）」，未写 `## 信息` 段与五字段。计划自称「与 parse_plan/gate/writes_exist 对齐」无对应证据行。 | 依据: gate.rs:82-89、:227-245、:201-208、:566-575；workflow.rs:1079-1084 | 建议: 把 planner fixture 的**逐字文本**写死成含 `## 信息` + `- 事实…` 与含「假设/证据/复现断言/回滚/验收」的单行单元（例：`单元 u1|写入: out.txt|假设: …|证据: …|复现断言: …|回滚: rm -f out.txt|验收: out.txt 内容为 DONE`），使其能通过 `assert_dual_track_contract`；D2 断言里加「无 `计划结构校验未通过` 字样」。

## NIT

- [NIT] 计划条目: U3 脚本契约 | 建议: 默认值写成 `NINI_BIN="${NINI_BIN:-$REPO/target/debug/nini}"`（与所引惯例 capture-tui.sh:31 一致），不要写死 `/home/jin/nini/...`；否则脚本不可移植且与自引惯例不符。
- [NIT] 计划条目: U1 签名语义 / planner 解析重试 | 建议: 写明「3 次」是总尝试数还是额外重试次数（对齐 UAP「重试≤3」），并写明 planner 解析重试循环是否复用 `run_stage_with_retry`（也须每次重建 agent），否则实现者可照旧复用同一 `&mut planner_agent`（:1044-1054），r4 第 3 项在 planner 上复发。
- [NIT] 计划条目: U1 复现断言（五用例） | 建议: 写死断言内容——`retry_succeeds_after_transient_error` 断言 provider 调用 3 次且每次是新建 agent；`no_retry_on_budget_or_abort` 断言调用 1 次；`parallel_group_failure_stops_without_retry` 断言失败单元 provider 调用 1 次 + 结果 Stopped。仅断言「1 passed」无法排除空用例假绿。
- [NIT] 计划条目: U1 降级契约（verifier）/ U2 退出码 | 建议: 写明 verifier 降级后最终 `WorkflowResult` 是 `Completed` 还是 `Stopped`（对应 `nini workflow` 退出码 0 还是 2），当前两种读法都成立，D2/D5 无法据此断言。
