# nini 多 Agent 工作流 · 用户需求分析

> 输入依据：
> 1. nini workflow 现状调查（触发条件、实现、与 pi 差距）
> 2. pi 多 agent 执行体系深度调查（docs/research/pi-multi-agent-investigation.md）
> 3. nini 项目定位：对标 pi 的 Rust 实现（README: pi-agent / pi-coding-agent / pi-agent-rust）
>
> 目的：站在**用户视角**梳理 nini 多 agent 工作流应满足的需求，作为后续补齐/实现的需求基线。

## 1. 用户画像与使用场景

### 1.1 用户分层

| 用户层 | 定义 | 核心诉求 | 对 workflow 的用法 |
|--------|------|----------|-------------------|
| **U-A 交互式用户** | 在 nini TUI 里用 `/workflow <任务>` 的人 | 把复杂任务交给多 agent 自动跑，看到过程与结果，必要时接管 | 手动提交、看状态、中止、读报告 |
| **U-B 父会话模型** | nini 主会话的 agent（若未来支持 agent 自主调用 workflow） | 自主判断何时委派多 agent、传什么任务、如何收报告 | 以工具形式被模型调用 |
| **U-C 开发者/配置者** | 维护 agent 定义、工作流、units 配置的人 | 不改 Rust 代码即可增删角色、调整流程、校准预算 | 数据驱动配置、覆盖合并 |
| **U-D 无人值守运行者** | 脚本 / CI / 批量任务中运行 workflow 的人 | 不在线也能可靠跑完，失败了能归因、能续跑 | 确定性、契约、预算、报告 |

> 当前 nini 只服务 U-A（手动 `/workflow`）。U-B 是自然演进（pi 的默认触发方式），U-C/U-D 是可靠性要求的来源。

### 1.2 典型使用场景（用户故事）

- **S1 修 bug**：用户 `/workflow 修复登录超时报错` → 期望工作流自动复现、定位、改、验证，全程不需要逐步盯着；改坏了能知道坏在哪、花了多少钱。
- **S2 做新功能**：用户 `/workflow 增加导出 PDF 功能` → 期望先侦察代码再计划再执行再测试，中途门禁拦下不合理计划时能自动修订或停下来让人决策。
- **S3 无人值守批量**：脚本里调 workflow 跑一批任务 → 期望失败有明确原因（预算耗尽？契约违约？依赖阻塞？）、不静默吞错、不产生未声明的脏改动。
- **S4 中断与恢复**：长任务用户按 Esc 中止 → 期望已跑的单元产物保留、能定位到停在哪、可人工决策后继续。
- **S5 扩展自定义流程**：开发者想加一个"安全审计"角色和对应流程 → 期望只加配置（agent md + workflow md + units 条目），不碰引擎代码。
- **S6 成本兜底**：模型跑飞（循环调工具、上下文爆涨）→ 期望被预算硬杀，且报告明确区分"预算耗尽"与"任务失败"，便于决定是提额还是修任务。

## 2. 功能需求（FR）

按 pi 机制与 nini 现状差距推导。优先级：**P0 必须 / P1 应当 / P2 可以**。

### 2.1 控制流与调度

| 编号 | 需求 | 说明 | 优先级 | 来源证据 | nini 现状 |
|------|------|------|--------|----------|-----------|
| FR-1 | 六阶段闭环可执行 | scout→planner→gate→worker→verifier→report 端到端跑通并产出交付物 | P0 | nini 已有 | ✅ 已具备 |
| FR-2 | 依赖拓扑 + 并行组调度 | 按单元依赖排序，同组并发，无组串行 | P0 | nini 已有 | ✅ 已具备 |
| FR-3 | **条件触发（when）** | slot 仅当上游 slot 的 verdict 匹配时才运行 | P1 | pi `when` | ❌ 缺失 |
| FR-4 | **断言门槛（requires）** | 启动某 slot 前校验关键 unit 最近 verdict（如 gate 必须 APPROVED） | P1 | pi `requires` | ❌ 缺失 |
| FR-5 | **同 unit 重复执行（repeat）** | 修订分支重跑同一 unit，取最近 verdict | P2 | pi `repeat` | ❌ 缺失（nini 固定 ≤1 轮） |
| FR-6 | skip 传播与诚实报告 | 条件不满足的下游 slot 标记 skipped 而非消失，报告含原因 | P1 | pi `effectiveStates` | ❌ 缺失 |

### 2.2 门禁与计划质量

| 编号 | 需求 | 优先级 | 来源 | nini 现状 |
|------|------|--------|------|-----------|
| FR-7 | 确定性结构内核审计划 | 坏计划（缺字段、顺序错、预算非法）不进执行 | P0 | nini gate.rs S1-S6 | ✅ **领先，保留** |
| FR-8 | 模型审方向（gate verdict） | APPROVE/REVISE 语义化裁决 | P0 | nini 已有 | ✅ 已具备 |
| FR-9 | REVISE 定点修订 | 把 gate 的 BLOCKER 反馈给 planner，只改问题不清重写 | P1 | pi `extractBlockers` | ⚠️ 部分（≤1 轮，未提取 BLOCKER 精确反馈） |

### 2.3 契约（可靠性地基）

| 编号 | 需求 | 优先级 | 来源 | nini 现状 |
|------|------|--------|------|-----------|
| FR-10 | **单元前置契约** | 启动前 reads 文件必须存在，否则单元直接失败不启动 agent | P0 | pi 前检查 | ❌ 缺失 |
| FR-11 | **单元后置契约** | 声明的 writes 产物必须存在，否则判契约违约 | P0 | pi `evaluateContract` | ❌ 缺失 |
| FR-12 | **VERDICT 声明集合校验** | 最终输出必须含 VERDICT 且在 unit 声明集合内 | P0 | pi `verdicts` | ❌ 缺失 |
| FR-13 | 契约违约停机策略 | 违约按策略停止工作流，不静默继续 | P0 | pi `onContractFailure` | ❌ 缺失 |
| FR-14 | 截断与违约区分 | token 上限截断（stop=length）不算契约违约，单独归因 | P1 | pi `describeTruncation` | ❌ 缺失 |

### 2.4 预算与成本控制

| 编号 | 需求 | 优先级 | 来源 | nini 现状 |
|------|------|--------|------|-----------|
| FR-15 | **统一 token 口径** | chargedTokens = input + cacheRead，所有限额共用同一度量 | P0 | pi chargedTokens | ❌ 缺失 |
| FR-16 | **运行时预算强制（unit 级）** | turns / inputTokens / wallClockS 在运行中检查，超限硬杀 | P0 | pi 看门狗 | ❌ 缺失（仅计划校验） |
| FR-17 | **工作流级预算** | 累计 chargedTokens + 总 wallClock 上限，超限不再启动新单元 | P0 | pi workflow budget | ❌ 缺失 |
| FR-18 | 预算耗尽归因 | 明确标记 budgetBreach，与单元自身失败区分 | P0 | pi `budgetBreach` | ❌ 缺失 |
| FR-19 | 硬超时与进程强杀 | wallClock 到期 SIGTERM→宽限→SIGKILL | P0 | pi 看门狗 | ❌ 缺失（依赖进程隔离） |
| FR-20 | 预算继承 | 降级/修订不重置已消耗额度 | P1 | pi 降级继承 | ❌ 缺失 |

### 2.5 隔离与执行

| 编号 | 需求 | 优先级 | 来源 | nini 现状 |
|------|------|--------|------|-----------|
| FR-21 | **进程隔离** | 每个岗位/单元独立进程，独立上下文，可独立杀 | P0 | pi 子进程 | ❌ 缺失（同进程共享 provider） |
| FR-22 | 外部中止传播 | Esc/AbortSignal 能杀掉在跑的单元 | P0 | pi AbortSignal | ❌ 缺失 |
| FR-23 | 岗位模型/工具差异化 | 每角色可配 model、thinking、tools 白名单 | P1 | pi agent frontmatter | ⚠️ 部分（nini 有角色模型，无 tools 白名单） |
| FR-24 | 上下文隔离 | 子 agent 不污染父会话上下文 | P1 | pi --no-session | ⚠️ 部分（同进程但独立 Agent 实例） |

### 2.6 路由、降级与流程定义

| 编号 | 需求 | 优先级 | 来源 | nini 现状 |
|------|------|--------|------|-----------|
| FR-25 | **确定性路由** | 按任务信号选择工作流，不依赖模型决策 | P1 | pi routeWorkflow | ❌ 缺失 |
| FR-26 | **降级切换** | unit 报某 verdict 时无缝切到另一工作流，记录降级链 | P1 | pi degrade | ❌ 缺失 |
| FR-27 | **多工作流数据驱动定义** | 用 md/yaml 声明工作流，而非改代码 | P1 | pi workflows/*.md | ❌ 缺失（硬编码） |
| FR-28 | 用户覆盖合并 | 用户层配置与内置配置按 id 合并 | P2 | pi units 覆盖 | ❌ 缺失 |

### 2.7 报告与可观测

| 编号 | 需求 | 优先级 | 来源 | nini 现状 |
|------|------|--------|------|-----------|
| FR-29 | **结构化报告** | slots/state/verdict/reason/usage 机器可读 | P0 | pi WorkflowReport | ❌ 缺失（纯文本） |
| FR-30 | **needsHuman 清单** | 需人工介入项集中列出 | P0 | pi needsHuman | ⚠️ 部分（report.md 有"待决策问题"，无结构化） |
| FR-31 | **questions 提取** | gate 的"需要人澄清"提取到报告头部 | P1 | pi extractQuestions | ⚠️ 部分 |
| FR-32 | **token/用量统计** | 每单元与总计的 input/output/cacheRead/turns/成本 | P0 | pi usage | ❌ 缺失 |
| FR-33 | **证据快照** | 每单元产物复制存档，防后续覆盖 | P1 | pi history/ | ❌ 缺失 |
| FR-34 | **模型一致性校验** | 请求模型与实际模型不符时告警 | P2 | pi warnings | ❌ 缺失 |
| FR-35 | usage 日志 | 追加 jsonl 便于跨流程统计 | P2 | pi recordUsage | ❌ 缺失 |

### 2.8 哨兵与回滚

| 编号 | 需求 | 优先级 | 来源 | nini 现状 |
|------|------|--------|------|-----------|
| FR-36 | 变更检测 | 运行后检测未声明的脏改动 | P1 | pi git sentinel | ❌ 缺失 |
| FR-37 | 声明豁免 | 工作流声明的触碰文件不算意外变更 | P1 | pi declaredFiles | ❌ 缺失 |
| FR-38 | **回滚正确性** | 单元失败按基线回滚，路径正确 | P0 | pi git / nini 快照 | ❌ **有 bug**（task_dir_of 恒空、decode_flat 错误） |
| FR-39 | 干净基线要求 | 可要求运行前仓库干净 | P2 | pi requireCleanRepo | ❌ 缺失 |

### 2.9 触发与交互

| 编号 | 需求 | 优先级 | 来源 | nini 现状 |
|------|------|--------|------|-----------|
| FR-40 | 手动 `/workflow` 触发 | 用户在 TUI 提交任务 | P0 | nini 已有 | ✅ 已具备 |
| FR-41 | **agent 自主调用（tool 形态）** | 父会话模型可作为工具调用 workflow | P1 | pi registerTool | ❌ 缺失（仅手动） |
| FR-42 | 流式进度 | 运行中可看各单元进度 | P1 | pi onUpdate | ⚠️ 部分（状态栏 status） |
| FR-43 | 中止 | 用户可中断运行 | P0 | pi AbortSignal | ⚠️ 部分（需依赖 FR-22 才可靠） |
| FR-44 | 列举工作流 | 用户/模型可查看可用工作流 | P2 | pi list | ❌ 缺失 |

### 2.10 安全

| 编号 | 需求 | 优先级 | 来源 | nini 现状 |
|------|------|--------|------|-----------|
| FR-45 | **repo 不可信防护** | 项目级 agent 定义（repo 控制的提示词）需人工确认或告警 | P1 | pi 信任模型 | ❌ 缺失 |
| FR-46 | 溯源可见 | 用了来源不明的 agent 时报告中可见 | P1 | pi warnings | ❌ 缺失 |

## 3. 非功能需求（NFR）

| 编号 | 需求 | 优先级 | 说明与验收思路 |
|------|------|--------|----------------|
| NFR-1 | 确定性 | P0 | 相同输入 + 相同配置，控制流决策可复现（路由/调度为纯逻辑，不依赖模型选流程） |
| NFR-2 | 可靠性 | P0 | 任何失败都有明确归因（预算/契约/依赖/截断），不静默吞错、不静默跳过未跑单元 |
| NFR-3 | 可测试性 | P0 | 调度状态机为纯函数，可用 stub executor 离线测试引擎（条件/降级/契约/预算） |
| NFR-4 | 可扩展性 | P1 | 新增角色/工作流不改引擎代码，仅加配置 |
| NFR-5 | 成本可控 | P0 | 预算硬约束，跑飞被拦截且可归因 |
| NFR-6 | 隔离性 | P1 | 子 agent 上下文与父会话隔离，互不污染 |
| NFR-7 | 可观测性 | P1 | 报告完整、用量可统计、告警可见 |
| NFR-8 | 性能 | P2 | 并行组并发执行；不引入不必要的串行瓶颈 |
| NFR-9 | 兼容性 | P2 | 与 nini 现有 Agent/Tool/Provider 复用，不另起炉灶（nini workflow.rs 的设计约束） |

## 4. 需求优先级总览与建设阶段

**P0（地基，决定 workflow 能否"可靠无人值守"）：**
FR-1/2（已有）、FR-7/8（已有，领先）、FR-10~19（契约+预算）、FR-21/22（进程隔离+中止）、FR-29/30/32（报告+用量）、FR-38（修回滚 bug）

> 观察：**P0 几乎全部是 nini 当前缺失的**。核心闭环 nini 已有，但缺"治理层"——契约、预算强制、进程隔离、结构化报告。这三者叠加，意味着 nini workflow 目前**不具备无人值守条件**（正是 pi 设计的核心目标 U1）。

**P1（完整生产级）：**
FR-3/4/6（条件/断言/skip）、FR-9（BLOCKER 定点修）、FR-14（截断区分）、FR-15 已含、FR-20（预算继承）、FR-23/24（差异化/隔离）、FR-25/26/27（路由/降级/数据驱动）、FR-31/33（questions/证据快照）、FR-36/37（变更检测/豁免）、FR-41/42（tool 形态/流式）、FR-45/46（安全）

**P2（增强）：**
FR-5（repeat）、FR-28（覆盖合并）、FR-34/35（模型校验/usage 日志）、FR-39（干净基线）、FR-44（列举）

### 建议建设顺序（依赖关系驱动）

1. **修 FR-38**（回滚路径 bug）——低成本高收益，立即做
2. **FR-10~14 契约** + **FR-29/30/32 报告**——纯逻辑，可离线实现与测试，是可靠性的地基
3. **FR-15~20 预算**——需先有 token 统计（FR-32）；硬杀依赖 FR-21 进程隔离
4. **FR-21/22 进程隔离 + 中止**——工程量最大，是预算硬杀、上下文隔离、外部中止的前提
5. **FR-3/4/6 调度增强**（when/requires/skip）——纯逻辑，依赖契约的 verdict 语义
6. **FR-25/26/27 路由/降级/数据驱动**——依赖多工作流定义
7. **FR-41 tool 形态**——让模型可自主触发，释放多 agent 的自主性
8. **FR-45/46 安全**——随 agent 配置化一并引入

## 5. 需求 → pi 机制 → nini 差距 对照总表

（详见 docs/research/pi-multi-agent-investigation.md 第 5 节，此处为需求视角汇总）

| 需求簇 | pi 机制 | nini 差距 | 影响面 |
|--------|---------|----------|--------|
| 契约 | reads/writes/verdicts/evaluateContract | 完全缺失 | 可靠性地基 |
| 预算 | chargedTokens/双层/看门狗/124 | 纸面配置，不强制 | 成本与无人值守 |
| 隔离 | 子进程/--no-session/AbortSignal | 同进程 | 预算硬杀、中止、上下文 |
| 调度增强 | when/requires/repeat/skip | 仅依赖+并行组 | 流程灵活性 |
| 路由降级 | routeWorkflow/degrade | 无 | 自适应与复用 |
| 数据驱动 | workflows/agents/units.yaml | 硬编码 | 可扩展性 |
| 报告观测 | WorkflowReport/needsHuman/usage | 纯文本、无统计 | 可诊断性 |
| 哨兵回滚 | git baseline/declaredFiles | 文件快照+路径 bug | 变更安全 |
| 安全 | 信任模型 | 无 | repo 防护 |
| **确定性门禁** | （pi 无） | **nini 已有且领先** | 保留优势 |

## 6. 关键风险与假设

- **R1 进程隔离是最大工程量**：nini 当前复用同进程 Agent，改子进程会牵动 provider/tools/配置注入与 TUI 状态写回，需评估对现有 146 个集成测试的影响。
- **R2 token 统计依赖 provider 事件**：chargedTokens 需要 provider 在流中上报 input/cacheRead；若 nini provider 当前不上报 cacheRead，需先补协议。
- **R3 契约格式需对齐**：VERDICT 行、reads/writes 声明的格式要与 planner 输出、prompt 约定一致，否则模型不遵守契约，校验形同虚设。
- **R4 数据驱动与硬编码的迁移**：若引入 workflows/*.md，需决定 nini 内置六阶段是"一个默认工作流"还是保留特殊地位，避免两套语义冲突。
- **R5 回滚 bug（FR-38）优先级最高**：当前实现会把回滚写到错误目录，且 decode_flat 对含双下划线文件名错误，属于"有机制但不可用"，必须先修。

## 7. 验收标准（P0 需求，示例）

- **FR-10**：构造 unit.reads 文件缺失，引擎不 spawn agent，slot 标记 failed，reason 含缺失文件列表。
- **FR-11/12**：unit 未产出声明 writes，或 VERDICT 不在声明集合 → contractViolation=true → 按策略停止，报告含具体缺失项。
- **FR-16**：单元在 turns/inputTokens/wallClockS 超限 → 进程被杀、budgetBreach 记录、slot 状态 failed 且 reason 明确"budget exhausted"，与"单元自身失败"可区分。
- **FR-17**：累计 chargedTokens 达工作流上限 → 不再启动新组，报告 budget.exhausted 标记。
- **FR-21/22**：Esc 中止后，在跑子进程收到信号并被强杀，父会话可恢复，已产出证据保留。
- **FR-38**：单元失败回滚后，目标文件恢复为基线内容（含新建文件被删除），路径正确。
- **NFR-3**：用 stub executor 离线跑引擎，覆盖条件跳过、降级、契约违约、预算耗尽四类场景，全部可断言。
