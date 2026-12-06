# Gate（复审 r2）

VERDICT: REVISE

被审计划：`/home/jin/nini/docs/plans/unattended-gap-closure-plan.md`（修订版）
上一轮报告：`/home/jin/nini/docs/plans/unattended-gap-closure-gate.md`
说明：本岗无 shell，抽核全部以 read/grep 直读源文件为准（下文均为「文件:行 + 实际内容」，无退出码）。

## 上一轮 8 项的消解情况

1. **U1 重试前提（原 BLOCKER 1）— 部分消解**：修订版确实引用 `agent.rs:28/1542/4194` + `fallback.rs:239-247`，并给出「现有重试只覆盖传输层」的论证；`grep retry|重试 crates/nini-core/src/workflow.rs` → 0 命中，佐证阶段层无重试。UAP `决策规则`「阶段重试次数 3 次，重试仍败才按白名单处置」构成该层的决策授权，故上一轮「Q5 重复机制」不再成立。**但举证里的「空 facts、空 verify」在代码里不是失败路径（见 BLOCKER 1）**。
2. **白名单漏点（原 BLOCKER 2）— 形式消解、实质矛盾**：修订版列出 17 个 `WorkflowResult::Stopped` 产生点（grep 实测 17 处生产代码点，全覆盖），`:1145`/`:1506` 均已归类；但两处归类与代码事实冲突（见 BLOCKER 2）。
3. **planner 降级（原 BLOCKER 3）— 消解**：planner 改「重试仍败 → Stopped」（理由引用 `:915` 写死 `src/main.rs` 的模板）；degraded 标记落点写死（`facts.md` 一行 `- [degraded] ...`、`verify.md` `## degraded` 段）。但该改动与 UAP 日志 决策1 冲突（见 BLOCKER 5）。
4. **gate 降级（原 BLOCKER 4）— 消解**：gate 改「重试仍败 → Stopped」，并显式与 `workflow.rs:183-185`（`skip_gate_model_review` 仅 `Minimal`）区分；Out of scope 补「标准/完整档不做任何降级」。
5. **U3 幂等（原 BLOCKER 5）— 消解**：默认 `--once`、原子写回（`日志` 条目 + `last_triggered_at`）、间隔内跳过同一任务；回写格式写死；退出码改为 `0=扫描成功 / 1=触发失败 / 2=扫描解析回写错误`，与 D3 断言一致；`--interval 300` 有 UAP 决策规则「默认 5 分钟」背书。
6. **验收可取证（原 BLOCKER 6）— 部分消解**：D2/D5 固定 `cargo build -p nini-cli` + `target/debug/nini`，退出码契约三处统一，D3 有 fixture 创建步骤。**测试名一项仍未消解（见 BLOCKER 4）**。
7. **D2 判别力（原 BLOCKER 7）— 消解**：新增 `--mock-roles` 强制全部岗位 provider 为 `nini_ai::fixture::ProgrammedProvider`（`nini-ai/src/fixture.rs:155/161` 存在，`provider_factory.rs:1265` 亦已在用），不再依赖 `models.json` 逐岗位构造；`app.rs:1143-1182` 的降级假绿通道被关闭。fixture 内容未写死（NIT 3）。
8. **U4 路径/行号、app.rs（原 NIT）— 消解**：`scripts/local-models/dispatch.sh:9-12` 端口变量、`:14 start_bg()`、`:43 coder) start_bg ... "$CODER_PORT"` 实测一致；`supervise_dsv4pro.sh` 用全路径；`app.rs` 已进 U2 写入与回滚清单。

## 仍存在的问题

- [BLOCKER] 问题: Q1 | 计划条目: U1（假设行 + 降级契约前的论证段） | 缺口: 论证称 U1 补「阶段输出质量失败（空 facts、计划文本不可解析、空 verify）」层，但「空 facts / 空 verify」在现有代码里根本不进入失败分支：`is_ok()` 只判 `error.is_none()`，空文本由 `RoleOutput::ok(stage, collected)` 正常返回。因此这两类既不会触发 `:1025`/`:1218`，也不会被新增重试层覆盖；剩下唯一成立的证据是计划解析失败（`:1065`），而「同一 prompt 重试能修好解析失败」无任何观测样本。 | 依据: `workflow.rs:381-383`（`is_ok` = `error.is_none()`）、`workflow.rs:633-637`（空 `collected` 走 `RoleOutput::ok`）、`workflow.rs:1025`/`:1218`（仅 `!is_ok()` 时 Stopped）、`grep retry crates/nini-core/src/workflow.rs` = 0 命中（无任何失败样本/无既有阶段重试） | 建议: 删掉「空 facts/空 verify」这两条理由；若确实要覆盖空输出，必须把它作为**新增检查**写进 U1 契约（哪一行加、什么算空、检查在 `:1025`/`:1218` 之前还是之后），并给出该检查的复现断言。

- [BLOCKER] 问题: Q1+Q2 | 计划条目: U1（Stopped 全量归类表） | 缺口: 两处归类与代码事实相反，导致「白名单对齐」仍不闭合：(a) `:1145`「planner 修订失败」是 `revise_out.is_ok()` 为假——与 `:1053` 同一个 planner 模型调用失败，却被归入「结构性、不重试」，表内自相矛盾；(b) worker 失败不只落 `:1506`：串行路径（无并行组的单元，含常见的单单元计划）由 `Truncated` → `:1590`、其余（含 `ContractVerdict::WorkerFailed`/`MissingWrites`/`MissingReads`）→ 通用 `_` 分支 → `:1600`「单元契约违约」，而 `:1600` 被归为「结构性、保持 Stopped」。即 U1 的「worker 重试」在串行路径上永远不会触发。另外 `:1506` 前已执行 `rollback_unit`，重跑单元需要重新做基线快照，计划未定义该机制，`run_stage_with_retry(agent, stage, prompt, ...)` 的固定签名也无法覆盖单元级重跑。 | 依据: `workflow.rs:1145-1148`、`workflow.rs:1475-1476`（`WorkerFailed` → `Err`）、`workflow.rs:1500-1506`（并行：rollback → Stopped）、`workflow.rs:1583-1604`（串行：`:1590` 截断、`:1600` 契约违约，含 WorkerFailed） | 建议: 把「worker 失败」按**判定来源**而非行号归类（`ContractVerdict::WorkerFailed`/`MissingWrites` 两处出口都算），并明确串行/并行各自的处置；`:1145` 要么归入模型失败类（同 planner），要么写明「修订不做阶段重试」的理由；若保留 worker 重试，必须在契约里写清单元级重跑（重新快照 + 重新判契约）而不是复用 stage 级 helper。

- [BLOCKER] 问题: Q2 | 计划条目: U1（`run_stage_with_retry` 语义「失败原样重调，最多 3 次」） | 缺口: 契约没有排除不可重试的错误类别。`run_role_with_budget` 在预算超限时返回 `err("预算超限中止: ...")`，而工作流级 token 判定用的是**累计值**——超限后每次重试都会在第一个 turn 后再次超限，「原样重调 3 次」等于纯增 3 轮模型调用与墙钟，无人值守场景下线性的成本放大。`AgentEvent::Aborted`（`agent aborted`）同理。计划既没写排除条件，也没写「哪些 error 字符串不重试」。 | 依据: `workflow.rs:628-630`（`over_budget` → `abort_handle.abort()` + `RoleOutput::err("预算超限中止")`）、`workflow.rs:1826-1831`（`wf.exceeds_tokens` 用累计 `total_charged`）、`workflow.rs:619-622`（`Aborted` → err） | 建议: 在 U1 契约里写死「不重试的 error 类别」（至少 `预算超限中止`、`agent aborted`），并给一条断言该类别只调用 1 次的测试。

- [BLOCKER] 问题: Q3 | 计划条目: U2 复现断言 + D1 的「测试名命中」守卫 | 缺口: 断言仍是 `cargo test -p nini-cli workflow_e2e`，未固定新测试全名。该过滤会命中既有用例 `workflow_e2e::full_pipeline_with_vision_scout`，而它在 8126/8790/8793 不可达时打印 `[workflow_e2e] 本地服务未就绪，跳过 E2E` 后 `return`；UAP 决策规则明确「本地模型端口当前全 DOWN」。于是：新 fixture 用例一条不写，`cargo test -p nini-cli workflow_e2e` 依然退出 0、输出里也出现 `workflow_e2e` 测试名，D1/U5 的「≥1 条测试名命中」守卫同样被这条跳过用例满足——上一轮指出的「假绿」通道只是从 `workflow_cmd` 换成了 `workflow_e2e`。 | 依据: `workflow_e2e.rs:14`（`mod workflow_e2e`）、`:73`（既有测试，内含端口预检 + 不可达即 `return` 的跳过块）、UAP `决策规则`「本地模型端口当前全 DOWN」 | 建议: 断言写死新测试全名并 `-- --exact`（或用 `--nocapture` 后断言 `N passed` 且 `N ≥ 2`），守卫改为「新测试名出现且行内含 `... ok`」，不得用模块名过滤。

- [BLOCKER] 问题: Q1 | 计划条目: 已决口径 1、U1 降级契约、Stopped 归类表 `:1145` | 缺口: 修订版把 planner 从「降级」改成「Stopped」，并声称「决策已入 UAP 状态文件日志」，但 UAP 日志 决策1 记录的是「接受 planner 降级用离线确定性模板+degraded 标记」，修订版既未撤销该条也未写「以 gate 意见覆盖决策1」。同时 决策4「规划岗修订超时（wallClock 预算耗尽），由主 agent 收口修订计划」直接对应 `:1145`，而计划对 `:1145` 只写「保持 Stopped」，未处置该决策。执行者无法判断该服从哪一条。 | 依据: `/home/jin/.pi/agent/data/uap/nini-unattended-gap-closure.json` 日志[0]（决策1）、日志[3]（决策4）、日志[4]（只声明 gate 意见消解，未撤销决策1） | 建议: **需要人澄清：planner 失败与 `:1145` 修订失败以哪条口径为准？** 口径 A（计划现版）重试仍败即 Stopped → 任务挂起等人工授权，无人值守中断；口径 B（日志决策1/4）降级或由主 agent 收口 → 无人值守继续，但交付的是非真实分解的计划/无新增视角的修订。确认后要么更新 UAP 日志（撤销/改写决策1、决策4 的适用范围），要么把计划改回 B。

- [NIT] 计划条目: U2 子命令契约 + D2 | 建议: D2 断言任务目录含 `facts.md`，但 U2 未写 `--tier` 默认值；`minimal` 档 `enable_scout=false`（`workflow.rs:188-189`、`:3941`）不产 `facts.md`，默认档一旦取 minimal，D2 即红。建议写死「默认 `--tier standard`」。
- [NIT] 计划条目: D3 | 建议: D3 的 fixture 创建只写在 U5 冒烟脚本里，D3 单命令仍不可直接执行。建议把 `mkdir -p /tmp/uap-smoke` + `cat > .../demo-task.json` 内联进 D3 命令行。
- [NIT] 计划条目: U2 `--mock-roles` | 建议: 未写 fixture 脚本来源与内容，而它必须同时满足：plan 文本能被 `parse_plan` 解析、gate 首行 `APPROVE`、worker 真发出 Write 工具调用写出 `plan.写入` 声明的文件（`writes_exist` 后置校验）。建议写死 fixture 位置（新文件或 inline const）与「写入=out.txt」这一对齐关系。

## 抽核证据（read/grep 直读，无 shell）

| 计划引用 | 实际内容 | 结论 |
|---|---|---|
| `workflow.rs:1025/1053/1065/1113/1145/1218/1506` | 逐行 grep `WorkflowResult::Stopped` 全部命中；生产代码共 17 处：`937,1025,1053,1065,1084,1113,1119,1145,1156,1170,1218,1372,1394,1506,1534,1590,1600` | 行号成立，17 点全覆盖 |
| 计划「结构类保持 Stopped」`937/1084/1119/1145/1156/1170/1372/1394/1534/1590/1600` | `:1145` 为 `revise_out.is_ok()` 为假的模型失败；`:1600` 的 `_` 分支同时承载串行 worker 的 `WorkerFailed/MissingWrites/MissingReads` | 归类错 2 处（BLOCKER 2） |
| `workflow.rs:1506` 前 `rollback_unit` | `if let Some(dir) = &baseline_dir { rollback_unit(dir, task_dir, &msg); } return Err(WorkflowResult::Stopped(msg));` | 成立 |
| `workflow.rs:183-185 skip_gate_model_review` | `pub fn skip_gate_model_review(self) -> bool { matches!(self, WorkflowTier::Minimal) }` | 成立 |
| `workflow.rs:381-383 is_ok` / `:633-637` 空输出 | `pub fn is_ok(&self) -> bool { self.error.is_none() }`；无 last_stop_reason 时 `RoleOutput::ok(stage, collected)` | 「空 facts/空 verify 是失败」不成立（BLOCKER 1） |
| `workflow.rs:628-630` 预算中止 / `:1826-1831` 累计判定 | `abort_handle.abort(); return RoleOutput::err(stage, format!("预算超限中止: {reason}"))`；`if budget.total_tokens > 0 && wf.exceeds_tokens(budget.total_tokens)` | BLOCKER 3 成立 |
| `agent.rs:28/1542/4194` + `fallback.rs:239-247` | `pub fn is_retryable_error`@28、`if self.retry_attempt >= config.retry.max_retries`@1542、`assert_eq!(s.max_retries, 3)`@4194、`fn is_retryable(err: &ProviderError)`@239（5xx/408/429/Http/Io/Sse） | 引用成立；`grep retry\|重试 workflow.rs` = 0 命中 |
| `workflow_e2e.rs:14` / 既有用例 | `mod workflow_e2e`@14；`full_pipeline_with_vision_scout` 内含 8126/8790/8793 TcpStream 预检，不可达即 `eprintln!("[workflow_e2e] 本地服务未就绪，跳过 E2E…"); return;` | BLOCKER 4 成立 |
| `nini_ai::fixture::ProgrammedProvider` | `crates/nini-ai/src/fixture.rs:155/161 pub struct ProgrammedProvider` + `from_turns`；`provider_factory.rs:1265` 已在用 | `--mock-roles` 可实现 |
| `dispatch.sh:9-12/:14/:43` | `MAIN_PORT=8792`@9、`CODER_PORT=8793`@10、`TEST_PORT`@11、`NET_PORT`@12、`start_bg() {`@14、`coder)  start_bg "coder(写代码)" "$BASE/start_coder.sh" "$CODER_PORT"`@43 | U4 行号消解 |
| `app.rs:1143` | `fn build_role_providers(` 无 `pub`；计划已写「提升为 pub(crate)」且 `app.rs` 进写入/回滚清单 | 消解 |
| UAP json 日志 / 决策规则 | 日志[0] 决策1「接受 planner 降级用离线确定性模板+degraded 标记」；日志[3] 决策4「规划岗修订超时…由主 agent 收口」；决策规则「阶段重试 3 次」「本地端口全 DOWN」「默认 5 分钟」 | BLOCKER 5 成立；U3/U1 授权成立 |
