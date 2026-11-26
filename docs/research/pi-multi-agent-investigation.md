# Pi 多 Agent 执行体系 · 深度调查报告

> 调查时间：2026-11-24
> 调查对象：`/home/jin/pi-agent/packages/coding-agent/examples/extensions/subagent/` 全部源码
> 方法：通读全部 18 个文件（约 5800 行）、7 个工作流定义、4 个 agent 定义、3 个 prompt 模板、5 个测试文件（约 54 个用例）

## 0. 总览：两套互补的多 agent 机制

pi 的多 agent 能力不是单一引擎，而是 **`subagent` 工具（轻量编排）+ `workflow` 工具（引擎化编排）** 两个注册进 pi 扩展体系的 tool，共享同一套**子进程执行器**（agent-runner）和**agent 发现机制**（agent-discovery）。

```
┌─────────────────────────────────────────────────────────────┐
│  pi 主会话（父 agent 循环，TUI / RPC / 脚本模式）              │
│  模型自主决定调用：                                            │
│  ├── subagent 工具（三种模式：single / parallel / chain）     │
│  └── workflow 工具（7 个工作流定义，自动路由 + 调度引擎）      │
└─────────────────────────────────────────────────────────────┘
        │ registerTool（pi 扩展 API）
        ▼
┌─────────────────────────────────────────────────────────────┐
│ index.ts —— 扩展入口：参数校验、模式分发、信任模型、流式更新   │
└──────┬──────────────────────────────────┬───────────────────┘
       ▼                                  ▼
┌───────────────────┐          ┌──────────────────────────────┐
│ agent-runner.ts   │◄─────────│ scheduler.ts（纯状态机）       │
│ 子进程执行器       │  被      │ + workflow-runner.ts（引擎）   │
│ spawn pi CLI      │  调用    │  契约检查/预算/路由/降级/报告  │
└───────────────────┘          └──────────────────────────────┘
        ▲                                   ▲
        │ 每次执行                            │ units.yaml（单元注册表）
        ▼                                   ▼
   每个 agent = 独立 pi 子进程         agents/（agent 定义 md）
   --mode json --no-session         workflows/*.md（工作流定义）
```

## 1. 核心设计理念（遵循的用户需求）

从源码注释与设计决策反推，pi 多 agent 明确遵循以下用户需求：

| # | 用户需求 | 体现机制 | 源码证据 |
|---|---------|---------|---------|
| U1 | **无人值守可靠运行**（unattended） | 确定性路由（不依赖模型选工作流）、契约机器校验、预算硬杀、歧义上交（needsHuman/questions） | "The router is deliberately biased… unattended run does not depend on the model to pick the workflow" |
| U2 | **成本可控** | chargedTokens 统一口径（input+cacheRead）、per-unit + workflow 双层预算、turns/wallClockS 硬约束 | "cache read volume was 109.6M against 4.6M fresh input (ratio 23.8)" |
| U3 | **失败可诊断、可归因** | budgetBreach 区分"预算耗尽"与"自身失败"；contractViolation 区分"契约违约"与"截断"；每个 slot 独立报告 | "a budget stop is never mistaken for a unit that failed on its own" |
| U4 | **上下文隔离** | 每个 agent 一个独立 pi 子进程（独立上下文窗口），父会话不被污染 | "Spawns a separate pi process for each subagent invocation, giving it an isolated context window" |
| U5 | **确定性优先** | scheduler 是纯函数状态机，可离线测试；skip 传播求不动点 | "Everything here is a pure function of (workflow, state)" |
| U6 | **安全（repo 不可信）** | project agents 需要人工确认；无 UI 时降级为警告但保留溯源 | "Project agents are repo-controlled… Only continue for trusted repositories" |
| U7 | **可观测** | usage 日志（PI_SUBAGENT_USAGE_LOG）、结构化 WorkflowReport、模型一致性校验（请求模型 vs 实际模型） | warnings: "requested model X but the upstream used Y" |
| U8 | **可扩展** | agent/workflow/units 三层均可用户覆盖（~/.pi/agent/ 目录），无需改代码 | "User overrides: ~/.pi/agent/units.yaml (same shape, merged per unit id)" |
| U9 | **歧义上交，不猜** | gate 的"需要人澄清"→ questions 提取到报告头部 | "Those are the items an unattended run must hand over instead of guessing" |

## 2. 模块知识图谱

### 2.1 subagent 工具（index.ts，三种模式）

**触发方式**：父会话模型自主调用 `subagent` tool（不是用户斜杠命令）。

**参数模型**（TypeBox schema）：
- `single`：`{agent, task, cwd?}` —— 单次委派
- `parallel`：`{tasks: [{agent, task, cwd?}], agentScope?}` —— 并行扇出
- `chain`：`{chain: [{agent, task, cwd?}]}` —— 链式，`task` 中可用 `{previous}` 占位符接收前序输出
- 公共参数：`agentScope`（user/project/both）、`confirmProjectAgents`（默认 true）

**模式选择规则**：三种模式**互斥**（modeCount 必须为 1），否则报错并列出可用 agent。

**三种模式的执行机制**：
- **single**：`runSingleAgent()` → 直接返回最终输出；失败时 `throw Error`
- **chain**：顺序循环，每步把 `{previous}` 替换为上一步的 `getFinalOutput()`；某步失败则停止，但**保留已累积的前序结果**到 details（父会话能看到部分产物）；返回最后一步的输出
- **parallel**：`mapWithConcurrencyLimit(tasks, MAX_CONCURRENCY=4)`，每任务独立流式更新；返回拼接摘要，单任务输出截断到 50KB（PER_TASK_OUTPUT_CAP），整体摘要截断到 150KB（PARALLEL_SUMMARY_CAP）；上限 MAX_PARALLEL_TASKS=8

**流式更新机制**：`onUpdate` 回调，subagent 模式上报 `(running...)` 中间输出；parallel 模式上报 `"Parallel: done/total done, running running..."`；chain 模式上报累积结果。TUI 中工具调用可展开查看。

**信任模型（安全机制）**：
- agent 分两级来源：**user**（`~/.pi/agent/agents/`）与 **project**（项目内 `.pi/agents/`，向上目录查找最近者）
- 默认只加载 user 级（`agentScope: "user"` 为默认）
- 当请求的 agent 含 project 级且 `!ctx.isProjectTrusted()`：有 UI 时弹 `ctx.ui.confirm()` 人工确认；无 UI（headless）时**不阻断**（因为 pi 本来就会加载仓库内 context 文件，阻断不增加安全），而是**记录 warning** 保持溯源可见

### 2.2 workflow 工具（workflow-runner.ts，引擎）

**触发方式**：父会话模型自主调用 `workflow` tool，参数 `{id?, tier?, task, cwd?, workdir?, modelOverrides?, maxTotalInputTokens?, maxWallClockS?, requireCleanRepo?, list?}`。

**参数行为**：
- `list=true`：列出所有可用工作流
- `id` 省略或为 `"auto"`：按规则**确定性路由**
- `task`：需求原文，逐字写入 `<workdir>/requirement.md`
- `tier`：s/m/l（s=build-minimal，m/l 等价走 fix 默认）

#### 2.2.1 路由（routeWorkflow）
纯函数，按**关键词信号**匹配，规则有序、首个命中生效：
- `VERIFY_SIGNALS`（验证/复验/verify…）→ `verify`
- `REVIEW_SIGNALS`（审查/评审/code review…）→ `review`
- tier=s → `build-minimal`
- 默认 → `fix`（有 bug 信号或"先验证再改"）

设计意图：**不依赖模型做路由决策**（unattended 可靠性）。

#### 2.2.2 工作流定义（WorkflowDef，markdown frontmatter YAML）
结构：
- `id` / `description`
- `slots[]`：每个 slot = `{id, unit, after?, when?, requires?, repeat?, parallel?}`
- `degrade[]`：`{unit, verdict, to}` —— 单元报某 verdict 时降级切换到另一工作流
- `policy`：`stopOn[]`（哪些 verdict 触发停机）、`maxTotalInputTokens`、`maxWallClockS`、`onContractFailure`、`requireCleanRepo`

**三种关系（正交）**：
| 关系 | 层级 | 语义 |
|------|------|------|
| `after` | slot 级 | 排序：这些 slot 必须完成（或可证明被跳过） |
| `when` | slot 级 | 条件：引用 slot 的**最后一次** verdict 必须匹配 |
| `requires` | unit 级 | 断言：引用 unit 的**最近一次** verdict 必须匹配（unit 可被多 slot 重复执行，所以取"最近一次"） |

`when` 与 `requires` 分两层的原因：修订分支会重跑同一 unit（gate），"gate 必须批准"要能表示"gate unit 最近 verdict=APPROVED"，而"只在首次拒绝时修订"要指向具体 slot。

**parallel 组**：slot 上声明 `parallel: [组名]`，同组成员并发执行（`Promise.all`）；无组名的 solo slot 串行执行（"Solo slots run one at a time so token spend stays predictable"）。

#### 2.2.3 调度状态机（scheduler.ts）
纯函数、无 IO，状态 `SchedulerState = {slotStates, verdicts, unitVerdicts, attempts, totalChargedTokens}`。

**Slot 状态**：`pending → running → done / skipped / blocked`。

**核心函数**：
- `effectiveStates()`：skip 传播求**不动点**（s4 因 when 跳过 → s5 级联跳过）
- `willSkip()`：when 目标已 skip/blocked，或 done 但 verdict 不匹配
- `afterSatisfied()` / `requiresSatisfied()`
- `decide()`：纯函数，对每个未完成 slot 给出 `ready / waiting / skipped / blocked` + reason
- `readyGroups()`：把 ready slot 按 parallel 组分组，solo 单独成组
- `markRunning/Finished/Skipped/Blocked`：状态变更（写回）
- `isComplete()`：全部 slot 进入终态

**skip 语义**：`when` 条件不满足的 slot 不是失败，是 **skipped**（`ok: true`），报告里带原因——报告要"诚实说明工作流没做什么"。

#### 2.2.4 单元注册表（units.yaml）
每个 unit 声明**契约**：
```yaml
units:
  scout:
    agent: scout              # 指向 agent 定义文件名
    reads: [requirement.md]    # 前置契约：启动前必须存在
    optionalReads: [...]       # 可选输入
    writes: [facts.md]         # 后置契约：必须产出
    verdicts: [FACTS_READY, FACTS_INCOMPLETE]  # 允许的 verdict 集合
    budget: { turns, inputTokens, wallClockS }
```
**model/tools 不在 units.yaml 声明**——属于 agent 定义（agents/*.md），避免两个入口声明同一份配置导致漂移（"Declaring them twice is how the two entry points silently drift apart"）。

用户覆盖：`~/.pi/agent/units.yaml` 同结构按 unit id 合并。

#### 2.2.5 契约检查（evaluateContract）
纯函数 `(unit, workdir, verdict) → {missingOutputs, verdictInvalid, contractViolation}`：
- 声明的 `writes` 文件必须存在
- 最终输出必须含 `VERDICT: <x>`，且 `<x>` 必须在 unit 声明的 `verdicts` 集合内
- 任何一项不满足 → contractViolation → 按 `policy.onContractFailure`（当前仅 `stop`）停止整个工作流

**前检查**：`reads` 声明的输入不存在 → slot 直接失败，不启动 agent。

**截断区分**：模型 token 上限截断输出（stop=length）导致的"无输出无 verdict"，**不是**契约违约——单独归因为 `describeTruncation()`，因为修复动作不同（缩小任务或提高限额，而非收紧契约）。

#### 2.2.6 预算体系（双层、运行时强制）
**统一口径**：`chargedTokens = input + cacheRead`（唯一 token 度量，单位预算与工作流预算共用，否则两个限额不可比）。

**Per-unit 预算**（`UnitBudget = {turns?, inputTokens?, wallClockS?}`）：
- 检查时机：**每个 assistant turn 之后**（`checkUsageBudget`），不是单元结束后——超限要在跑飞过程中就被杀掉
- **看门狗**：
  - turns/inputTokens：每条 message_end 事件后检查，超限 → `killChild()`
  - wallClockS：独立 `setTimeout` 计时器（无消息挂起也能触发）
- 杀掉流程：`SIGTERM` → 5 秒宽限 → `SIGKILL` 升级；杀不掉的子进程继续烧 token 正是预算要阻止的
- 被杀的子进程报无退出码（信号杀死）——用 `exited` 标志位（而非 `proc.killed`，后者只表示"调用过 kill"）保证升级逻辑执行；最终以 `BUDGET_EXIT_CODE=124` 报告，`budgetBreach` 字段携带具体超限信息

**Workflow 级预算**：`maxTotalInputTokens`（累计 chargedTokens）+ `maxWallClockS`（绝对 deadline）。检查在**启动新组之前**（"last moment where nothing of this group has been started yet"），超限则停止、不再启动新单元。**降级时预算继承**（`state.totalChargedTokens = spent`，不重置额度）。

**预算校准**（units.yaml 注释）：基于 84+ 次实测——scout p90 22.7k、repro 1.03M、planner 258k、gate 224k、worker 267k、reviewer 3.57M 等；限额设为典型值的数倍，只为拦截失控单元，不约束正常任务。6 路 scout 维度单元单独校准（1.5M tokens / 40 turns，因实测 500k 会切掉四分之一的记录运行）。

#### 2.2.7 降级（degrade）
`degrade: [{unit, verdict, to}]`：单元报某 verdict 时，**无缝切换到另一个工作流**继续：
- 记录 `degradations: [{from, to, reason}]`
- 目标工作流的 slot id **命名空间化**（`target:s1`）避免报告歧义
- 预算继承（不重置）
- 典型用例：`fix` 工作流的 `repro` 判 `NOT_REPRODUCIBLE`（不是缺陷而是新工作）→ 降级到 `build`

#### 2.2.8 哨兵（git 基线）
- 运行前 `captureBaseline(cwd)`：记录是否 git 仓库、HEAD、运行前已脏文件
- 运行后 `unexpectedChanges()`：找出"运行中变脏且运行前不脏"的文件
- **声明豁免**：`declaredFiles()` 从 `repro.md`（测试文件:）和 `changes.md`（反引号路径）提取工作流自己声明触碰的文件，这些是预期变更，不算意外
- 意外变更进入 `needsHuman`
- 非 git 仓库：报告明确标注 "no rollback baseline, no change detection"

#### 2.2.9 报告（WorkflowReport）
结构化、机器可读 + `formatReport()` 表格化文本：
- `status`：completed / stopped / failed（有 questions 或被停止 → stopped；有 needsHuman → failed）
- `slots[]`：每 slot 的 state/verdict/reason/output（失败时截断展示）/usage
- `totals`：聚合 input/output/cacheRead/turns/wallClock
- `budget`：chargedTokens 累计、限额、是否 exhausted
- `needsHuman[]`：需人工介入项（slot 失败、策略停机、预算耗尽、意外变更）
- `questions[]`：从 gate.md 提取的"需要人澄清"项，**置于报告最前**
- `degradations[]` / `warnings[]` / `sentinel` / `nextAction`（下一步行动指引）

**产物快照**：每个 slot 完成后把其 artifacts 复制到 `workdir/history/<slot-id>/`，防止后续 slot 覆盖证据（如修订分支覆盖 gate.md）。

### 2.3 agent 执行器（agent-runner.ts）

**核心机制：每个 agent = 一个独立 pi 子进程**。

**子进程命令**（`getPiInvocation` 智能解析）：
```
pi --mode json -p --no-session [--model X] [--thinking Y] [--tools a,b] 
    [--no-skills] [--no-context-files] [--append-system-prompt <tmpfile>] <task>
```
- `--mode json`：JSON 事件协议（stdout 每行一个事件）
- `--no-session`：独立会话（隔离上下文）
- 内嵌 pi 环境（pi-web）时自动检测避免传错参数（`looksLikePiCli`）
- 系统提示词写入临时文件（0600 权限）通过 `--append-system-prompt` 传入

**JSON 事件协议**：解析 `message_end` 事件收集消息、usage、model、stopReason、errorMessage；工具结果也是 `message_end`（toolResult 消息），不重复收集 `tool_execution_end`。

**usage 累计**：input/output/cacheRead/cacheWrite/cost/contextTokens/turns 每 turn 累加。

**超时与中止**：
- AbortSignal：外部中止（Ctrl+C）→ killChild（SIGTERM→SIGKILL）
- 预算看门狗（见 2.2.6）
- 信号杀死的子进程：`resolve(128 + signum)`，绝不把被杀运行报成成功

**特殊处理**：
- `stripInlineThinking()`：MiniMax M3/M2.7 等会把 `<think>...</think>` 内联进正文，在 subagent 边界剥离，避免污染答案、被计费、把真实答案挤出可视区
- `getFinalOutput()`：取最后一条 assistant 消息的文本
- `recordUsage()`：追加 JSONL usage 日志（`~/.tmp/pi-subagent-usage.jsonl`，`PI_SUBAGENT_USAGE_LOG` 可改路径，置空禁用）

### 2.4 agent 发现（agent-discovery.ts）

**agent 定义 = markdown 文件 + frontmatter**：
```markdown
---
name: scout
description: ...
tools: read, grep, find, ls, bash   # 字符串或数组均可
model: claude-haiku-4-5
thinking: medium                    # off/minimal/low/medium/high/xhigh/max
skills: false                      # skills 默认关闭（索引约 3.7k tokens 系统提示词开销）
noContextFiles: false
---
<系统提示词正文>
```

**发现规则**：
- user 级：`~/.pi/agent/agents/*.md`（`PI_AGENT_DIR` 可覆盖）
- project 级：从 cwd **向上逐级查找**最近的 `.pi/agents/` 目录
- scope 合并：user / project / both；同名时 project 覆盖 user
- 单个坏文件不拖垮整个目录（逐文件容错）
- 无 description 的文件被跳过

**模型继承规则**：agent 未 pin model → 继承父会话模型（`inheritedModel: true` 标记，作为能力错配隐患上报）；pin 了 model 则不继承 thinking 档。

### 2.5 内置角色（agents/）

| 角色 | model | tools | 职责与输出格式 |
|------|-------|-------|----------------|
| **scout** | claude-haiku-4-5 | read, grep, find, ls, bash | 快速侦察，产出压缩上下文（Files Retrieved / Key Code / Architecture / Start Here），供未读过文件的下游使用 |
| **planner** | claude-sonnet-4-5 | read, grep, find, ls | 只读分析，产出 Goal / Plan / Files to Modify / New Files / Risks，**不得改代码** |
| **worker** | claude-sonnet-4-5 | 全量 | 通用执行，产出 Completed / Files Changed / Notes |
| **reviewer** | claude-sonnet-4-5 | read, grep, find, ls, bash（**只读命令**） | 审查，产出 Critical / Warnings / Suggestions / Summary，文件:行定位 |

> 注：workflow 的 units.yaml 实际引用的 agent（scout-entry/data/tests/config/history/edge、scout-merge、repro、gate、tester、verifier）是 `~/.pi/agent/agents/` 下另行定义的，示例目录只放了 4 个。

### 2.6 内置工作流（workflows/，7 个）

| 工作流 | 结构 | 用途 | 预算(chargedTokens) |
|--------|------|------|---------------------|
| **fix** | repro → planner → gate → (planner→gate 修订分支) → worker → verifier | BUG 修复闭环；repro 判 NOT_REPRODUCIBLE 时降级到 build | 3M / 3600s |
| **build** | 6×scout 并行 → merge → planner → gate → 修订分支 → worker → tester | 常规开发闭环；6 路只读侦察 fan-out（入口/数据/测试/配置/历史/边界） | 5M / 4800s |
| **build-minimal** | scout → worker → verifier | 轻量闭环，跳过门禁，仅根因明确、改动面小时用 | 1.5M / 1800s |
| **build-full** | 6×scout → merge → planner → gate → 修订分支 → worker → (tester ∥ reviewer) → verifier | 完整闭环，测试与评审并行 | 12M / 6600s |
| **recon** | 两组 3 路 scout 并行 + merge | 宽口径侦察，只出 facts.md 不改代码 | 6M / 2400s |
| **review** | reviewer → worker(when ISSUES) | 审查已有改动并修一轮（不复审，预算 1 轮） | 6M / 1800s |
| **verify** | verifier（单单元） | 独立验证已有改动，不读 gate/review 保持独立性 | 0.4M / 1200s |

**parallel 组并发上限设计**（recon.md 注释）：spark 免费层限流 ~20 RPS，6 路同时并发会超限（实测第 21 个请求返回 429），所以拆成两组各 3 路，峰值并发 3，既低于限流门槛又保持维度不重叠。

### 2.7 prompt 模板（prompts/，3 个）
预置的 chain 模式模板（`$@` 为调用处任务占位）：implement / scout-and-plan / implement-and-review。用户可在自己的 prompts 目录扩展。

## 3. 执行时序（fix 工作流，完整链路）

```
父会话模型调用 workflow(task="修复登录报错")
  │
  ├─ routeWorkflow: "报错" 命中 BUG_SIGNALS → id=fix
  ├─ validateWorkflow: slot 引用与 registry 校验（不通过直接失败，不启动任何 agent）
  ├─ deriveWorkdir: /tmp/pi-work/修复登录报错-a1b2c3d4（按任务名+sha1 派生，先清空）
  ├─ captureBaseline: git HEAD + 脏文件清单
  └─ 主循环（每轮）：
       ├─ readyGroups → [s1] 
       ├─ runSlot(s1, repro):
       │    ├─ 前检查：requirement.md 存在
       │    ├─ spawn pi --mode json（repro agent 定义）
       │    ├─ 每 turn 后查预算 → 超限 SIGTERM→SIGKILL，budgetBreach 记录
       │    ├─ wallClock 计时器
       │    ├─ 输出解析：VERDICT: REPRODUCED
       │    ├─ evaluateContract：repro.md 存在 + verdict 合法 → ok
       │    ├─ artifacts 快照到 history/s1/
       │    └─ markFinished
       ├─ planner → gate → (REVISE 时) planner→gate 修订分支
       ├─ worker: requires {gate: APPROVED} → 取 gate unit 最近 verdict，满足才启动
       ├─ verifier → 报告
       └─ 报告生成：slots 表 + needsHuman + questions + sentinel(意外变更) + budget + nextAction
```

## 4. 关键设计规则（规则清单）

1. **单元契约是引擎的地基**：reads 前置、writes 后置、verdicts 集合校验，机器可判定，纯函数可离线审计。
2. **预算口径唯一**：chargedTokens = input + cacheRead，全部限额共用；缓存读是真实成本大头（23.8:1）。
3. **预算在运行中强制**：turn 级检查 + 硬超时杀进程 + 124 退出码 + budgetBreach 归因，预算耗尽≠单元失败。
4. **报告诚实**：没跑的 slot 必须出现在报告里（skipped/blocked 带原因），不能静默消失。
5. **证据不被覆盖**：每 slot 产物复制到 history/<slot-id>/。
6. **降级不重置预算**：切换工作流继承已消耗额度。
7. **路由不依赖模型**：关键词信号确定性路由，unattended 可复现。
8. **when/requires 两级条件**：slot 级看单次，unit 级看最近一次（支持同 unit 重复执行的修订分支）。
9. **模型不 pin 时继承父会话模型**，且必须标记 inheritedModel 上报（能力错配隐患）。
10. **project agent 是 repo 控制的提示词**：默认需人工确认，headless 时告警不阻断（阻断不增加安全）。
11. **solo slot 串行、组内并发**：并发只发生在显式声明的 parallel 组。
12. **scheduling 纯函数**：状态机与 IO 分离，可用 executor 测试缝离线测试整个引擎。

## 5. 与 nini workflow 的能力映射（对照基准）

| pi 能力 | nini 现状 | 差距 |
|---------|----------|------|
| 进程隔离执行 | 同进程共享 provider | 大 |
| 契约（reads/writes/verdicts） | 无 | 大 |
| 运行时预算强制（turns/tokens/wallClock 硬杀） | 仅计划结构校验，运行时不强制 | 大 |
| 路由（确定性） | 无 | 大 |
| 降级（degrade） | 无 | 大 |
| 多工作流数据驱动定义 | 硬编码单管线 | 大 |
| when/requires 条件与断言 | 仅依赖拓扑 + 并行组 | 大 |
| 结构化报告 / needsHuman / questions | 纯文本 report.md | 大 |
| token 统计 / 模型一致性校验 | 无 | 中-大 |
| git 哨兵与变更检测 | 文件快照（有路径 bug） | 中 |
| 子进程硬超时 / AbortSignal 传播 | 无 | 大 |
| 测试体系（54 用例、executor 缝） | ~10 个内嵌测试 | 大 |
| **gate 确定性结构内核（S1-S6）** | **有（nini 领先）** | — |
| 六阶段闭环主干 | 有 | 等价 |
| REVISE 修订分支 | 有 | 等价（nini 为 ≤1 轮定点修） |
| 岗位模型差异化 | 有 | 等价 |
