# Gate

VERDICT: REVISE

被审计划：`/home/jin/nini/docs/plans/unattended-gap-closure-plan.md`
需求原文：UAP `nini-unattended-gap-closure.json` 的 `原始需求` / `DoD` / `红线` / `决策规则`

---

## 五个必答问题

**Q1 证据支撑 — 不通过**
- 证据成立的部分：4 个 Stopped 锚点（`workflow.rs:1025/1053/1113/1218`）、结构性 Stopped 行（`:1084/:1372/:1394/:1534/:1590/:1600`）、`run_role:533` / `run_role_with_budget:544` / `RoleOutput:323` / `RoleProviders:396` / `build_role_agent:508` / `run_pipeline_with_provider:979` / `main.rs:298 Cmd` / `:653 match cmd` / `app.rs:1143 build_role_providers` / `tool_registry.rs:49 build_workflow_tools` / `dispatch.sh:10 CODER_PORT=8793` / UAP json `DoD[].状态`，本次抽核全部与文件实际内容一致。
- 不成立的部分（逐条见 BLOCKER 1/2/3/4/5）：U1「模型调用失败属可重试瞬时故障」无任何证据，且与既有代码事实相反；U1 的「白名单」只覆盖 4 个失败点，漏掉同属模型失败的 `:1145`、`:1506`；U1 planner 降级的假设「复用 :918 既有 plan_text」有证据，但证据内容（写死 `src/main.rs` 的 demo 模板）否证了「可用作真实降级计划」；U3 的幂等假设无证据。
- 兜底路径审计：U1 的 4 条降级路径、U4 的 `--auto-start` 分支、U3 的默认循环模式，触发条件含糊或缺证据（见 BLOCKER 3/4/5）。

**Q2 失败模式 — 不通过**
- U1 planner 降级把 demo 假计划当真计划，会让 worker 真去写 `src/main.rs` —— 不是原地失败，是把「停下来找人工」换成「无人值守地把错误的改动落盘」，比现状更糟。
- U3 无幂等/锁，`状态` 永远是 `todo`，5 分钟一轮反复触发同一任务，会不断产生重复任务目录与重复 worker 执行 —— 引入新问题。
- U1 的降级会让 D2「fixture 跑通全流水线」在模型全不可用时也变绿（各阶段静默降级），验收变成空壳。

**Q3 验收与止血 — 不通过**
- U1/U2/U3/U4/U5 均写了回滚命令，这一项合格。
- 复现断言不合格：U2 的 `cargo test -p nini-cli workflow_cmd` 未固定测试名/模块，匹配 0 条时 cargo 仍退出 0（假绿）；U3 的 `--uap-dir /tmp/uap-smoke` 没有创建 fixture 的前置命令，D3 不可直接跑；D2/D3/D5 使用裸 `nini`，未固定到工作区构建产物（`target/debug/nini` 存在，但是既有构建产物，可能是旧二进制）。

**Q4 规模相称性 — 部分通过**
- U3/U4/U5 三个脚本 + U2 一个子命令，与缺口 1/3/4 相称。
- U1 不相称：缺口 2 是「停止白名单未对齐」，最小改动是把「哪些必须 Stopped」对齐并补测试；计划却新造 `run_stage_with_retry` public helper + 4 条降级语义，是新增机制而非对齐白名单（见 BLOCKER 1、2、3）。
- Out of scope 写了「不重构/不新增依赖/不改三态语义」，但 U1 的 gate 降级实质改变了 gate 双轨中「模型审方向」这一轨在标准/完整档下的可达性（现状只有 `minimal` 档按 `workflow.rs:183 skip_gate_model_review` 显式跳过），与红线「不改 gate 双轨契约校验」的边界冲突。

**Q5 极短路径 — 不通过**
- 新抽象无「现有实现为什么不够」的证据：仓库已有三层重试（`agent.rs:28 is_retryable_error`、`agent.rs:1542 retry_attempt >= config.retry.max_retries`、`agent.rs:4194 默认 max_retries=3`、`nini-ai/src/fallback.rs:239 is_retryable` 的整链重放），U1 再叠一层阶段级重试属重复机制，未给出既有重试不覆盖的具体证据行。
- U3 的默认「常驻循环」模式超出 DoD 所需（D3/D5 只要求 `--once --dry-run` 与串联冒烟），且未装 cron（红线）时该循环无宿主，属多余的「以防万一」。

**附加结构检查 — 通过（带 NIT）**
- 计划无真正的 [信息] 单元，但「需求与锚点」已把证据前置，抽核的锚点均成立，故不判 BLOCKER；按惯例仍应把证据采集显式标为 [信息] 步骤（见 NIT 2）。

---

## 问题清单

- [BLOCKER] 问题: Q1+Q5 | 计划条目: U1（`run_stage_with_retry` 与「模型失败重试≤3」前提） | 缺口: 前提「模型调用失败属可重试瞬时故障，阶段层再重试 3 次有意义」没有任何观测证据；既有事实指向相反——Agent 运行循环已按 `config.retry.max_retries`（默认 3）+ 指数退避重试瞬时错误，`FallbackProvider` 还会对 5xx/408/429/transport 整链重放。`run_role_with_budget` 返回 err 时，瞬时错误的重试额度早已用尽，残余失败多为非瞬时（auth/parse/context），用同一 prompt 在阶段层再试 3 次只会得到同一结果。计划也没写「既有重试为什么不够」+ 证据行，违反极短路径约束。 | 依据: `crates/nini-core/src/agent.rs:28`（`is_retryable_error`）、`agent.rs:1542`（`retry_attempt >= config.retry.max_retries`）、`agent.rs:4194`（默认 3）、`crates/nini-ai/src/fallback.rs:239-247`（可重试分类）、`workflow.rs` 全文 grep 无任何 retry 逻辑（证明阶段层没有，但也证明失败点上游已有） | 建议: 先加 [信息] 步骤取证「阶段层失败的实际错误分类分布」（`RoleOutput::error()` 落盘），再决定是补白名单映射还是加阶段重试；若要保留阶段层重试，必须写明既有 agent 层重试覆盖不到的**具体**错误类别与证据行。

- [BLOCKER] 问题: Q1+Q4 | 计划条目: U1（4 个模型失败点的白名单） | 缺口: 「白名单」只列了 `:1025/:1053/:1113/:1218` 4 个点，但同一文件里还有两处同属模型调用失败导致的 Stopped 未归类：gate REVISE 后的 planner 修订失败（`:1145`）、worker 单元执行失败聚合（`:1506`，由 `ContractVerdict::WorkerFailed` → `Err(format!(...))` 落到 `return Err(WorkflowResult::Stopped(msg))`）。`:1506` 既不在 4 个模型失败点里，也不在计划列出的 6 个「结构性 Stopped」里，属于既非降级也非保留的空白区。缺口 2 是「停止白名单未对齐」，这样收口仍是对齐不全。 | 依据: `workflow.rs:1145-1148`、`workflow.rs:1475-1476`（`WorkerFailed` → `Err`）、`workflow.rs:1506`（→ `Stopped`） | 建议: 把白名单做成一张完整表（文件:行 → 分类 [模型失败|结构性] → 处置 [重试后降级|Stopped]），覆盖文件内全部 `WorkflowResult::Stopped` 产生点，逐点给证据行；缺一个点就不算闭合。

- [BLOCKER] 问题: Q2 | 计划条目: U1 planner 降级分支 | 缺口: 「复用离线确定性计划文本（`:918` 模式）」的实证内容是离线 demo 的固定模板，写死 `# 计划 / 单元 u1 / 读取: src/main.rs / 写入: src/main.rs`。在真实任务上走降级，worker 会照这个模板去改真实仓库的 `src/main.rs`，与需求无关。无人值守硬需求下，这比现状的 Stopped（上交人工授权）更糟，且计划没有定义降级模板的正文格式与 `degraded` 标记写在哪个文件哪个字段。 | 依据: `workflow.rs:918-923`（`plan_text` 固定模板，含 `读取: src/main.rs`/`写入: src/main.rs`）、`workflow.rs:1053`（现为 Stopped） | 建议: 降级计划必须由需求原文生成「只读/不写」或「写入=需求声明的产物」的最小结构，禁止继承 demo 模板里的 `src/main.rs`；`degraded` 标记落到 `plan.md` 头与 `report.md` 的固定字段，并给出断言其存在的测试。

- [BLOCKER] 问题: Q2+Q4 | 计划条目: U1 gate 降级分支 | 缺口: gate 模型审方向失败后「跳过模型审方向、仅保留确定性内核」在 `standard/full` 档静默发生，输出里没有任何 degraded 标记（计划只给 planner 和 verifier 写了标记）。现状下「跳过模型审方向」只在 `minimal` 档由显式 tier 决策触发，属用户已知的选择；把标准/完整档的 gate 也降成只走确定性内核，等于在用户不知情时改掉 gate 双轨中的一轨，而 gate 正是需求里「唯一例外=人工授权」的判定点，也与 UAP 决策规则「授权粒度维持阶段级 Stopped 语义」冲突。 | 依据: `workflow.rs:183-185`（`skip_gate_model_review` 仅 `Minimal`）、`workflow.rs:1092-1113`（4a 确定性内核 / 4b 模型审方向）、UAP json 决策规则「授权粒度未知 → 维持阶段级 Stopped 语义」 | 建议: gate 模型失败要么维持 Stopped（授权例外），要么降级但强制在 report/plan 里写 `gate: degraded(model-review skipped)` 并有测试断言；不得静默等价于 minimal 档。

- [BLOCKER] 问题: Q2 | 计划条目: U3（`scripts/uap-trigger.sh`） | 缺口: 触发条件 `DoD[].状态 != done` 在真实 UAP json 里恒为真（D1-D5 全部 `"状态": "todo"`），而计划中唯一回写 `状态` 的角色不存在（没有任何单元写回 done/failed），也没有锁文件/上次触发时间/去重键。默认 300s 常驻循环会把同一任务每 5 分钟重跑一次，反复创建同名任务目录、反复启动 worker 改文件——这是把缺口 1 补成一台放大器。 | 依据: `/home/jin/.pi/agent/data/uap/nini-unattended-gap-closure.json`（`DoD[0..4].状态 = "todo"`，`差距.todo = 5`）、U3 契约「任一项 `状态 != done` 视为未完成」 | 建议: U3 必须写死幂等机制（每任务锁文件 `<uap-dir>/<task>.lock` 或 `last_run` 时间戳 + 最小间隔），并在契约里写明「同一 task 在锁存在期间不重复触发」+ 断言该行为的 dry-run 用例。

- [BLOCKER] 问题: Q3 | 计划条目: U2/U3/U5 的复现断言与 D2/D3/D5 | 缺口: 三处不可直接执行/可能假绿：(a) `cargo test -p nini-cli workflow_cmd` 未固定测试函数与所属模块，若测试写在 `workflow_e2e.rs` 的 `mod workflow_e2e` 下，该过滤匹配 0 条，cargo 仍退出 0；(b) `bash scripts/uap-trigger.sh --once --dry-run --uap-dir /tmp/uap-smoke` 没有创建 `/tmp/uap-smoke` 内模拟 json 的前置命令，D3「模拟 json 含未完成 DoD」无来源；(c) D3 要求退出码 0，但 U3 契约写「0=无需动作或全部触发成功，1=已触发续跑」，dry-run 检出待续跑该算哪个未定义；(d) D2/D3/D5 用裸 `nini`，未固定到本次构建产物，`target/debug/nini` 是既有产物，可能是旧二进制。 | 依据: 计划 U2 复现断言与 D2/D3/D5、`crates/nini-cli/src/workflow_e2e.rs:14`（`mod workflow_e2e`，现有唯一 e2e 测试在 `:73`）、`crates/nini-cli/Cargo.toml:9-11`（bin 名 `nini`）、`/home/jin/nini/target/debug/nini` 已存在 | 建议: 断言固定为具体测试全名（如 `cargo test -p nini-cli workflow_cmd::tests::fixture_pipeline_produces_report -- --exact`）+ 一条「该过滤至少跑到 1 条」的守卫；U3 断言前置 `mkdir -p /tmp/uap-smoke` 并给出 json 样例文件内容；契约补「`--dry-run` 恒返回 0（解析/执行错误除外）」；所有 DoD 命令改用 `cargo run -p nini-cli --` 或先 `cargo build -p nini-cli` 再调 `./target/debug/nini`。

- [BLOCKER] 问题: Q3+Q2 | 计划条目: D2/U2（fixture e2e 的判别力） | 缺口: U2 用 `--provider fixture`，但角色 provider 由 `build_role_providers(user_models, fallback)` 按 `agent_roles` 表从 `models.json` 逐岗位构造，`--provider fixture` 只影响 fallback；UAP 决策规则明说本地模型端口当前全 DOWN，构造不在连接时失败，于是每阶段请求失败 → 撞上 U1 的 4 条降级 → 流水线「跑通」并产出全部文件与 report。D2 的通过不能证明模型路径可用，反而会把 U1 的降级行为当成成功验收。 | 依据: `app.rs:1143-1182`（逐岗位构造，失败才回落到 fallback）、UAP json 决策规则「本地模型端口当前全 DOWN → 验证一律用 mock/fixture 确定性路径」、U1 降级契约 | 建议: D2 必须断言「无任何 degraded 标记 + worker 产出内容与需求对应」，或让 CLI 在 `--provider fixture` 时把全部岗位强制指向 fixture（接口里写死），使降级路径不可能被误判为成功。

- [NIT] 计划条目: U4 | 建议: 脚本路径必须写全 `scripts/local-models/dispatch.sh`、`scripts/local-models/supervise_dsv4pro.sh`（计划里只写文件名，仓库根 `scripts/` 下并无这两个文件），并修正行号：`start_bg` 实际在 `dispatch.sh:14`（计划标 `:19`）、`PORT="${1:-8126}"` 在 `supervise_dsv4pro.sh:16`（计划标 `:14`）；`dispatch.sh coder` 分支在 `:36-37`。

- [NIT] 计划条目: 全文结构 | 建议: 把「锚点核验」显式写成排在最前的 [信息] 单元（附命令与输出），使「所有 [信息] 在 [变更] 之前」的结构检查可机械判定；并把 U3 默认常驻循环标注为「仅在有宿主（cron/systemd）时使用，本次不启用」，避免 worker 顺手把它跑起来。

---

## 抽核证据（本次实测，grep/read 直读文件内容）

| 计划引用 | 实际内容 | 结论 |
|---|---|---|
| `workflow.rs:1025/1053/1113/1218` | `return WorkflowResult::Stopped(format!("scout/planner/gate/verifier 阶段失败: ..."))` | 成立 |
| `workflow.rs:317-323 RoleOutput` / `:396 RoleProviders` / `:508 build_role_agent` / `:533 run_role` / `:544 run_role_with_budget` / `:979 run_pipeline_with_provider` | 均按引用行命中 | 成立 |
| `workflow.rs:846-853` 三态 | `enum WorkflowResult` @846，`Stopped(String)` @850 | 成立 |
| 结构性 Stopped `:1084/:1372/:1394/:1534/:1590/:1600` | 全部命中 `Stopped` | 成立，但漏了 `:1065/:1119/:1145/:1170/:1506` |
| `main.rs:84 Args` / `:297 Subcommand` / `:653 match cmd` | `struct Args` @84，`enum Cmd` @298（Demo/Info/Acp，无 Workflow），`match cmd` @653 | 成立（`Cmd` 需新增 `Workflow` 变体） |
| `app.rs:883/889/1143/1315-1319` | `workflow_provider` @883、`role_providers` @889、`fn build_role_providers` @1143（**private，无 pub**）、`workflow_ctx.role_providers` @1319 | 成立；但 U2 未写把该函数提到 `pub(crate)`，且 U2 写入/回滚清单都不含 `app.rs` |
| `tool_registry.rs:49` | `pub(crate) fn build_workflow_tools(cfg: &AppConfig, cwd: &Path)` | 成立（需 `AppConfig`，U2 未说明如何构造） |
| `dispatch.rs:65-69`（TUI 侧异步提交） | 未在本轮抽核 | — |
| `workflow_e2e.rs:22-35/:129` | 该文件仅 160 行，`:22-35` 是 `build_role_providers` 局部版，`:129` 在测试内；现有测试函数 `full_pipeline_with_vision_scout` @73，模块 `workflow_e2e` @14 | 引用大致成立，`:129` 锚点不精确 |
| `provider_factory.rs:1265`（fixture） | 未在本轮抽核 | — |
| `supervise_dsv4pro.sh:14 PORT=8126` | `PORT="${1:-8126}"` 实际在 `:16`；文件位于 `scripts/local-models/` | 语义成立，行号偏差 |
| `dispatch.sh:10 CODER_PORT=8793`、`:19 start_bg` | `CODER_PORT=8793` @10 成立；`start_bg()` @14（非 :19）；`coder` 分支 @36 | 部分成立 |
| `agent_roles.rs` 端口真源 | `:106-109` 注释写「8126 本地调研/规划/验收」「8793 本地编码」；端口本体在 `models.json` | 决策 2 与代码事实相容 |
| UAP json | `DoD[].状态` 字段存在（5 条全 `todo`）；`决策规则` 含「重试≤3」「授权粒度维持阶段级 Stopped」「本地端口全 DOWN → 用 fixture」；`日志` 记录决策 1/2/3 | 三项决策与 UAP 协议相容；`8792` 口径与 `dispatch.sh:9 MAIN_PORT=8792` 一致 |
| 既有重试/降级 | `agent.rs:28/1542/4194`、`fallback.rs:239-247` | 与 U1 新抽象重复，构成 Q5 阻塞项 |
