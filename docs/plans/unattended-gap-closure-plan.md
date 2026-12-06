# 无人值守 4 机械层缺口闭合计划（修订版 r5 / gate 五轮 REVISE 后定点修）

> 修订记录：gate 五轮审查共 34 项意见。r5 全部消解；所有行号均亲自 sed/grep 核验。

## 需求与锚点

需求原文（UAP 状态文件 `/home/jin/.pi/agent/data/uap/nini-unattended-gap-closure.json` `原始需求` 字段）：
> 多agent，无人值守，完成任务。无人值守是硬需求，除非过程中需要人工授权。补齐 v4 评估发现的 4 个机械层缺口（缺口1 续跑触发层缺失、缺口2 停止白名单未对齐、缺口3 执行入口未接线、缺口4 无人值守可用性保障缺失）。

锚点（均已核验）：

- 缺口2 Stopped 点与结构：
  - 阶段级：`workflow.rs:1025`(scout)、`:1053`(planner)、`:1060-1065`(计划解析失败)、`:1113`(gate)、`:1145`(revise_out 失败)、`:1156`(修订解析失败)、`:1218`(verifier)。
  - worker 单元级：串行路径 `:1542` snapshot_files → `:1555-1562` evaluate_contract → `:1586-1593` Truncated → Stopped、`:1594-1600` `_` 分支（含 MissingWrites/WorkerFailed）→ Stopped；并行路径 `:1401-1483` 一次性 spawn、`:1440` snapshot_files、闭包 `:1464-1481` verdict 压缩、`:1488-1500` Pass 记账、`:1501-1506` `Ok(Err(msg))` → Stopped。
  - **【r5】基线机制不支持单元级重试**：`snapshot_files`(:2371-2397) 无条件覆盖基线、缺失写 `.missing__` 标记；`rollback_unit`(:2413-2440) 还原后**不清理**基线与标记；:1594-1600 现行 rollback 后即 return。重试若复位不当 → 第二次快照把坏内容当原始基线（静默污染）/ 残留标记致最终回滚按遍历顺序二选一（原文件可被误删）。修改回滚机制超出最小改动 → **worker 单元级重试整体撤回**。
  - `ContractVerdict` 枚举 `:1864-1875`；`evaluate_contract` `:1894-1907`（`!worker_ok` 一律 WorkerFailed，含预算/abort 文本）。
  - 三态 `:846-853`；`run_role` `:533`、`run_role_with_budget` `:544`（同 agent 追加 prompt；`agent.rs:1542-1550` retry_attempt 不重置）、`RoleOutput` `:323`、`is_ok` `:381-383`；`build_role_agent` `:510-530`。
- **【r5】传输层重试三层兜底**：`agent.rs:28/1542/4194`、`nini-ai/src/fallback.rs:239-247`。U1 不重复传输层。
- **【r5】不可重试类别**（阶段级统一）：`预算超限中止`（:628-630，工作流 token 累计判定 :1826-1831）、`agent aborted`（:618）。
- **【r5】修订预算**：`max_revise_rounds` :43/:70(默认1)/:1117-1118——:1145/:1156 无重试空间。
- **【r5】确定性内核字段要求**：`gate.rs:82-89` 单元五字段（假设/证据/复现断言/回滚/验收）非空；`gate.rs:204` `## 信息` 非空（S1 违规）。
- 缺口3：`dispatch.rs:65-69`；CLI 基座 `main.rs:297/653`、`:30`(mod workflow_e2e)、`tool_registry.rs:49`、`app.rs:889/1143`、`workflow.rs:979`；测试全名双嵌套 `workflow_e2e::workflow_e2e::<用例>`；既有 e2e :73 端口不可达跳过；fixture `provider_factory.rs:1265`。
- 缺口1：无 uap-trigger、无 cron；UAP schema 见状态 json。
- 缺口4：`scripts/local-models/supervise_dsv4pro.sh`、`scripts/local-models/dispatch.sh`（:9-12/:14/:43）。8792 不在范围（已决口径 2）。
- **【r5】仓库脚本二进制惯例**：`scripts/capture-tui.sh:31` 等 `${NINI_BIN:-$REPO/target/debug/nini}`。
- 红线：不改三态语义与 gate 双轨、不新增依赖、不重构、不做逐动作授权、不做需求无据的防御性扩展、不改回滚机制语义。

## 变更单元表

单元 U1|写入: crates/nini-core/src/workflow.rs|假设: 阶段级错误按类别重试且每次重建 agent；worker 单元级失败不重试（基线机制约束，:2371-2397/:2413-2440）|证据: 上列行号；:1894-1907；:628-630/:618；:70/:1117-1118|复现断言: `cd /home/jin/nini && cargo test -p nini-core -- --exact workflow::tests::retry_layer::retry_succeeds_after_transient_error`、`::no_retry_on_budget_or_abort`、`::plan_parse_failure_retries`、`::worker_failure_stops_without_retry`（四用例逐一 --exact，断言 "1 passed" + provider 调用次数）|回滚: `cd /home/jin/nini && git checkout -- crates/nini-core/src/workflow.rs`|验收: 四用例通过；降级仅 scout/verifier；planner/gate 重试仍败保持 Stopped；worker 失败保持 Stopped；结构性 Stopped 不变|依赖: 无|并行组: G1

单元 U2|写入: crates/nini-cli/src/main.rs, crates/nini-cli/src/workflow_cmd.rs, crates/nini-cli/src/workflow_e2e.rs, crates/nini-cli/src/app.rs|假设: CLI 子命令非交互驱动 WorkflowEngine；--mock-roles 全岗位 fixture（内容对齐 gate.rs 字段要求）；真实路径复用 build_role_providers|证据: main.rs:297/653/:30；app.rs:883-889/1143；workflow.rs:979；workflow_e2e.rs:14/73；gate.rs:82-89/:204|复现断言: `cd /home/jin/nini && cargo test -p nini-cli -- --exact workflow_e2e::workflow_e2e::mock_roles_full_pipeline`（断言 "1 passed" + fixture 调用次数）且 `target/debug/nini workflow demo-1 --requirement "创建 out.txt 写 DONE" --mock-roles --work-dir /tmp/nini-wf-smoke`|回滚: `cd /home/jin/nini && git checkout -- crates/nini-cli/src/main.rs crates/nini-cli/src/workflow_e2e.rs crates/nini-cli/src/app.rs && rm -f crates/nini-cli/src/workflow_cmd.rs`|验收: 精确全名用例通过（fixture 驱动、端口 DOWN 不跳过）；--mock-roles 全流水线产出六件套，退出码 0|依赖: U1|并行组: G2

单元 U3|写入: scripts/uap-trigger.sh|假设: DoD 可解析；默认单次扫描+幂等回写；--mock 透传 --mock-roles；二进制按仓库惯例解析|证据: UAP json DoD/日志字段；capture-tui.sh:31 惯例|复现断言: `cd /home/jin/nini && cargo build -p nini-cli && mkdir -p /tmp/uap-smoke && bash scripts/uap-trigger.sh --once --dry-run --uap-dir /tmp/uap-smoke`|回滚: `cd /home/jin/nini && rm -f scripts/uap-trigger.sh`|验收: dry-run 检出并列出，退出码 0；--mock 触发（端口 DOWN 下）成功且状态文件回写日志条目；间隔内跳过；二进制缺失/无子命令退出码 2|依赖: U2|并行组: G3

单元 U4|写入: scripts/preflight.sh|假设: 端口缺失时 --auto-start 拉起，否则显式报告降级|证据: scripts/local-models/supervise_dsv4pro.sh；scripts/local-models/dispatch.sh:9-12/:14/:43|复现断言: `cd /home/jin/nini && bash scripts/preflight.sh --dry-run`|回滚: `cd /home/jin/nini && rm -f scripts/preflight.sh`|验收: dry-run 报告 8126/8793 状态与拉起动作，退出码 0|依赖: 无|并行组: G1

单元 U5|写入: scripts/unattended-smoke.sh|假设: 全链路各步退出码可串联取证；精确测试名+断言 "1 passed"+调用次数防假绿|证据: DoD D1-D5|复现断言: `cd /home/jin/nini && bash scripts/unattended-smoke.sh`|回滚: `cd /home/jin/nini && rm -f scripts/unattended-smoke.sh`|验收: 构建→精确测试（断言 "1 passed" + 调用次数）→D2→D3(--mock)→D4 全绿，各步退出码记录，report 产出|依赖: U2,U3,U4|并行组: G4

## 跨单元接口固定（worker 不得各自发明）

**【r5】U1 暴露签名**（workflow.rs，pub）——**每次重试重建 Agent**：
```
pub async fn run_stage_with_retry(
    provider: &Arc<dyn Provider>, tools: &ToolRegistry, role: RoleKind,
    prompt: &str, budget: Option<UnitBudget>, shared: Option<SharedBudget>,
    max_retries: usize,
) -> RoleOutput
```
**语义**：每次尝试用 `build_role_agent(role, provider, tools)`(:510-530) 构建**新 Agent**，调 `run_role_with_budget`(:544)；失败后先判类别——err 含「预算超限」(:628-630) 或 aborted(:618) → **不重试**直接返回；其余 → 重建 agent 重调 ≤max_retries 次（**调用点统一传 3**），返回最后一次 RoleOutput。helper 只重试不降级。planner 重试走同一 helper（同样重建 agent）。
**【r5】planner 解析重试（唯一质量门，依据 :1065）**：planner 调用点重试循环 = 阶段失败 或 `parse_plan` 失败（:1060-1065）都计入，≤3 次；仍败 → Stopped（plan.raw.md 已 dump）。**scout/verifier 不设质量门**（无据，不扩展）。

**【r5】U1 降级契约（仅 scout/verifier；其余重试仍败保持 Stopped）**：
- scout(:1025)：重试仍败 → facts.md 追加 `- [degraded] scout 重试仍失败，事实缺失（stage error: <错误>）`，继续。
- verifier(:1218)：重试仍败 → verify.md 追加 `## degraded\nverifier 重试仍失败，验收未完成（stage error: <错误>）`，**流水线继续到 report，WorkflowResult 为 Completed（带 degraded 标记）**。
- planner(:1053/:1065)：重试仍败 → **Stopped**。
- gate(:1113)：重试仍败 → **Stopped**（minimal 档跳过是 :183-185 既有显式语义，标准/完整档不得静默降级）。
- :1145/:1156 修订失败 → **结构性 Stopped（不重试）**（:70/:1117-1118）。
- **【r5】worker 单元级失败不重试**：串行 :1586-1600、并行 :1501-1506 全部保持现状 Stopped（授权挂起）。理由：基线机制（snapshot_files 无条件覆盖 :2371-2397、rollback_unit 不清理 :2413-2440）未为重试设计，重试需改回滚语义，超出最小改动且有污染风险。

**【r5】Stopped 触发点全量归类**：
- 重试类（U1 目标，仅阶段级）：:1025、:1053、:1065（planner 解析）、:1113、:1218。
- 结构性类（不重试）：:937、:1084、:1119、:1145、:1156、:1372、:1394、:1534、:1586-1593、:1594-1600、:1600、:1501-1506（并行）、一切预算超限/aborted。

**U2 子命令契约**：
- `nini workflow <task-id> --requirement <text|@file> [--tier minimal|standard|full] [--work-dir <dir>] [--mock-roles]`；--tier 默认 standard。
- --mock-roles：全部岗位 provider 为 `nini_ai::fixture::ProgrammedProvider`（**此路径不经 build_role_providers**）；不带旗标走真实路径用 `build_role_providers`（**app.rs:1143 提 pub(crate)，app.rs 在写入/回滚清单**——两路径并存，非互斥）。
- **【r5】fixture 脚本内容写死（对齐 gate.rs:82-89/:204 与 parse_plan/writes_exist）**：
  - scout 回合返回 `<facts>- 事实：out.txt 不存在（证据：mock fixture）</facts>`；
  - planner 回合返回（字段全非空，`写入` 指向 work-dir 内 `out.txt`）：
    ```
    # 计划

    ## 信息
    - 需求：创建 out.txt 写 DONE（mock）

    ## 变更
    单元 u1|写入: out.txt|假设: work-dir 为空|证据: 需求原文|复现断言: grep -x DONE out.txt|回滚: rm -f out.txt|验收: out.txt 含 DONE|依赖: 无|并行组: g1
    ```
  - gate 回合首行 `APPROVE`；
  - worker 回合含真实写文件工具调用（写 `out.txt` 内容 DONE）；
  - verifier 回合返回通过判定。
- 退出码：`0`=Completed，`1`=Failed，`2`=Stopped。输出：任务目录六件套 + stdout 打印 WorkflowResult。

**U3 脚本契约**：
- `scripts/uap-trigger.sh [--once] [--loop] [--interval 300] [--dry-run] [--mock] [--uap-dir ~/.pi/agent/data/uap]`；--once 默认。
- **【r5】二进制解析**：`REPO="$(cd "$(dirname "$0")/.." && pwd)"; NINI_BIN="${NINI_BIN:-$REPO/target/debug/nini}"`（对齐 capture-tui.sh:31 惯例）；二进制不存在或无 workflow 子命令 → stderr 明确报错，退出码 2。
- 扫描 `*.json`，DoD 任一项 `状态 != done` → 未完成；取 `原始需求` 逐字作续跑需求，调 `$NINI_BIN workflow <task-id> --requirement <原始需求>`，带 `--mock` 时追加 `--mock-roles`。
- **幂等回写**：触发成功后状态文件原子写（tmp→mv）：`日志` 追加 `{"时间":"<ISO>","动作":"触发续跑","task_id":"<id>","dod":"<D1,D2>"}`，写 `last_triggered_at`；距今 < --interval 且无新增未完成 DoD → 跳过。
- `--dry-run` 仅打印，不调 nini、不写状态文件。
- 退出码：`0`=扫描成功（dry-run 列出待续跑 / 非 dry-run 全部触发成功），`1`=存在触发失败，`2`=扫描/解析/回写/二进制错误。

**U4 脚本契约**：
- `scripts/preflight.sh [--dry-run] [--auto-start] [--ports 8126,8793]`；`ss -ltn` 检查；缺失且 --auto-start：8126 → `scripts/local-models/supervise_dsv4pro.sh`，8793 → `scripts/local-models/dispatch.sh coder`。
- 退出码：`0`=端口全在或 dry-run 通过，`1`=缺失且未 auto-start，`2`=auto-start 失败。

## 测试与验收（对齐 DoD D1-D5）

**全部精确测试名用 --exact + 断言输出含 "1 passed" + fixture 调用次数断言；二进制固定新构建。**

- D1：`cd /home/jin/nini && cargo test -p nini-core -p nini-cli` 退出码 0；U5 逐一运行并断言 "1 passed" + 调用次数：
  - `cargo test -p nini-core -- --exact workflow::tests::retry_layer::retry_succeeds_after_transient_error`（fixture 断言 provider 调用 2 次：1 败 1 成）；
  - `::no_retry_on_budget_or_abort`（断言调用 1 次）；
  - `::plan_parse_failure_retries`（断言调用 3 次后 Stopped）；
  - `::worker_failure_stops_without_retry`（断言 worker 阶段 provider 调用 1 次即 Stopped，无重试）。
- D2：`cd /home/jin/nini && cargo build -p nini-cli && target/debug/nini workflow demo-1 --requirement "创建 out.txt 写 DONE" --mock-roles --work-dir /tmp/nini-wf-smoke` 退出码 0；六件套齐备（tier 默认 standard 产 facts.md）。
- D3：`cd /home/jin/nini && cargo build -p nini-cli && mkdir -p /tmp/uap-smoke` + 内联写入含未完成 DoD 的模拟 json；`bash scripts/uap-trigger.sh --once --dry-run --uap-dir /tmp/uap-smoke` 退出码 0 且列出待续跑；`bash scripts/uap-trigger.sh --once --mock --uap-dir /tmp/uap-smoke` 触发成功（退出码 0），断言状态文件 `日志` 新增触发条目。
- D4：`bash scripts/preflight.sh --dry-run` 退出码 0，报告 8126/8793 状态。
- D5：`bash scripts/unattended-smoke.sh`：构建→精确测试（D1 四用例 + `cargo test -p nini-cli -- --exact workflow_e2e::workflow_e2e::mock_roles_full_pipeline`，均断言 "1 passed" + 调用次数）→D2→D3→D4，各步退出码记录，report 产出。

## Out of scope

- 不改 WorkflowResult 三态语义与 gate 双轨契约校验；gate 模型审标准/完整档失败一律 Stopped。
- 不新增依赖（仅 std + 现有依赖；脚本仅 bash/python3/ss/fuser）。
- 不重构、不迁移、不顺手优化、不动无关文件；不做需求无据的防御性扩展。
- 不做逐动作授权（授权粒度维持阶段级 Stopped）。
- 不安装 cron（影子验证通过后可执行，属后续动作）。
- 不改 dispatch.sh / supervise_dsv4pro.sh 本身（仅被 U4 调用）。
- **不改回滚/基线机制语义**（snapshot_files/rollback_unit 保持现状）；**不做 worker 单元级重试**（基线机制约束）。

## 已决口径（UAP 状态文件日志已记录）

1. planner/gate 重试仍败 → Stopped；降级仅 scout/verifier 带 degraded 标记（决策1 已撤销，裁决 A）。
2. 端口口径：preflight 覆盖 8126+8793；8792 不在范围。
3. 续跑需求来源：UAP json `原始需求` 整段逐字传递。
4. 决策4（主 agent 收口修订）是过程决策；:1145 运行行为归结构性 Stopped，两层不矛盾。
5. 阶段级统一：预算超限/aborted 不重试；每次重试重建 agent（build_role_agent）。
6. **【r5】worker 单元级失败不重试（串行+并行均保持 Stopped）**：基线机制（snapshot_files 无条件覆盖、rollback_unit 不清理）未为重试设计，重试需改回滚语义，超出最小改动且有污染风险。

## Risks

- **【r5】**「同 prompt 重试修好阶段错误」尚无观测样本：缓解=精确单元测试（含调用次数断言）+ mock 冒烟；重试仅白名单类别，结构性失败不重试。
- **【r5】**重试重建 agent 的上下文隔离：每次尝试全新会话，无上下文翻倍；代价是丢失前次尝试上下文（对同 prompt 重试语义无影响）。
- **【r5】**worker 失败保持 Stopped 的代价：worker 阶段故障即任务挂起待授权（不重试）；符合「授权唯一例外」口径，不交付坏结果；如需 worker 重试，须先改造基线/回滚机制（明确列为后续工作，不在本次范围）。
- WorkerFailed 底层错误含预算/abort 的判定依赖消息文本：单测锁定两类不重试；格式漂移按「不重试」保守方向处理。
- U1 与 agent 层传输重试不重叠（前者管阶段层，后者管 ProviderError），测试覆盖两类失败区分。
- U2 真实路径复用 app.rs 构造逻辑（提 pub(crate) 后确认 CLI 非交互无 TUI 上下文依赖）；mock 路径不经 build_role_providers。
- U3 幂等回写依赖状态文件可写与 JSON 结构稳定；回写失败按退出码 2 上报，不静默。
- U3/U4 调用现有拉起脚本，模型启动耗时长时单次扫描可能漏检；--dry-run 先验证契约，真实拉起留待无人值守运行时。
