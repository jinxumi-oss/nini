# 决策登记：六岗大模型配置对齐 owner 编排

- **日期**：2026-12-09
- **决策人**：owner（已逐条确认）
- **执行人**：nini 交付 worker
- **状态**：已执行，门禁已接入（`scripts/check-role-config.py` 经 `scripts/gate.sh` 步骤「岗位配置一致性」）

## 1. 背景与根因

代码六岗表现行是讯飞 spark 安排，与 owner 的编排不符。根因分析（盲审 PASS，见
`/tmp/nini-role-config-root-cause.md`）：

1. **匹配信息 6 处存储**：代码表（`ROLE_CONFIGS`）、路由文档、部署文档、岗位配置
   方案文档×2、脚本层（`dispatch.sh` / `cloud_call.py`）、运行时数据
   （`models.json` / `settings.json`）各自独立修订，互不同步；
2. **无一致性断言**：代码表与 `models.json` 声明之间没有任何机器校验，漂移不可检
   不可纠；
3. **变更无登记**：代码表改向 xfyun 安排（提交 `150f3ec`）时无决策登记，文档层
   留下 mimo / deepseek / spark / 本地 Inkling 多套互相矛盾的口径；
4. **层累不清理**：脚本时代 → 代码内建 → subagent 原生的每代机制都保留，未对齐。

## 2. 旧标准（讯飞 spark 安排，自 `150f3ec` 起）

| 岗位 | provider | model | thinking |
|---|---|---|---|
| scout / planner / verifier | xfyun | spark-x2.6-4b | off |
| gate | xfyun | spark-x2.6 | high |
| worker | local-coder | Qwen3-Coder-30B-A3B-Instruct | off |
| auditor | xfyun | spark-x2.6 | medium |

## 3. 新标准（owner 编排，现行）

唯一代码真源：`crates/nini-core/src/agent_roles.rs` 的 `ROLE_CONFIGS`。

| 岗位 | provider | model | thinking | vision |
|---|---|---|---|---|
| scout | local-dsv4pro（:8126） | DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic | off | 必配 |
| planner | local-dsv4pro（:8126） | 同上 | high | 不配 |
| gate | sapis（api.sapis.cn/v1） | glm-5.3-flash | high（对抗审查中枢，继承原 gate 最高档位；云端 flash 无显存约束） | 明确不配 |
| worker | local-gptoss（:8796） | openai_gpt-oss-20b-MXFP4 | off | 按需（vision 字段声明保留） |
| verifier | local-coder（:8793） | Qwen3-Coder-30B-A3B-Instruct | off | 必配 |
| auditor | sapis（api.sapis.cn/v1） | glm-5.3-flash | medium（继承原 auditor 深度审计定位，按需触发；flash 按 token 计费，避免 high 放大成本） | 不配 |

思考档位口径：planner 为 high（主力管「思考」，与 `settings.json`
`default_thinking_level=high` 一致，直测开/关思考均能产出合规计划）；scout 为 off
（严格输出契约的取证岗，实测 high 思考在真实工具上下文下发生结论性漂移，见 §7
第二笔登记）；执行/验收岗（worker/verifier）为 off；gate/auditor 按 glm-flash
定位定档，理由已写入 `ROLE_CONFIGS` 表内注释。

**兜底保留**：xfyun provider 与 spark-x2.6 / spark-x2.6-4b 常量保留为云端兜底，
不分配任何岗位（`models.json` 中的声明一并保留）。

**证据锚点**：四个岗位 provider 与全部模型已在 `~/.nini/agent/models.json` 中
声明（local-dsv4pro / local-gptoss / local-coder / sapis，含 glm-5.3-flash）。

## 4. 理由

1. **owner 决策（2026-12-09）**：六岗表改为 owner 的编排——dv4pro 主力、
   glm-flash 审查、GPT-OSS 执行、Qwen3-Coder 验证，并要求对齐所有 nini 多 agent
   岗位相关元素，避免多套口径并存的混乱。
2. **根因治理（对应四件）**：
   - **单一真源**：`ROLE_CONFIGS` 是岗位→模型匹配的唯一代码标准，本次把 owner
     编排写进表内；
   - **一致性断言**：新增 `scripts/check-role-config.py`（经 `scripts/gate.sh`
     接入）——表中每个岗位的 provider+model 必须在 `models.json` 有声明，改表
     忘改声明直接门禁红；models.json 不存在（CI）时跳过并退出 0；
   - **决策登记**：本文档；今后岗位表的任何变更必须引用本决策；
   - **冗余集清理**：路由表对齐新标准，方案/部署文档与脚本注释标注或对齐
     （见 §5）。
3. **视觉双路径收敛**：运行时标准为 VisionTool 的 `VISION_*` 环境变量；
   `ROLE_CONFIGS` 的 vision 字段为声明性真源（只声明哪些岗位可用视觉）。

## 5. 配套对齐（本次一并完成）

- `docs/plans/role-routing-table.md`：岗位路由表对齐新标准；mimo 下线等历史结论
  保留并标注为历史背景。
- `docs/plans/best-role-config-spark-local-plan.md`、
  `docs/plans/final-role-config-mimo-spark-local-plan.md`、
  `docs/plans/local-model-team-deployment-plan.md`（§3）：头部标注「历史参考，
  非现行标准」。
- `scripts/local-models/cloud_call.py`：过时的 `--role review`（mimo）注释对齐为
  代码实际所用模型，并标注本脚本为运维工具、匹配标准以 `ROLE_CONFIGS` 为准。
- `scripts/local-models/dispatch.sh`：保留（运维调度脚本，非匹配标准），加注释
  指向 `ROLE_CONFIGS` 为岗位匹配唯一真源。
- 代码内注释漂移对齐：`crates/nini-cli/src/app.rs`（build_role_providers）、
  `workflow_cmd.rs`、`workflow_e2e.rs`、`scout_debug.rs`、`planner_debug.rs`。
- 测试：`agent_roles.rs` 与 `workflow.rs` 中锁定旧搭配的断言全部改写为锁定新
  搭配（每岗 provider/model/thinking/vision）。

## 6. 约束（今后必须遵守）

1. 岗位→模型匹配只改 `ROLE_CONFIGS` 一处；改表必须同步：
   a) `~/.nini/agent/models.json` 声明（否则门禁红）；
   b) 锁搭配的测试（否则测试红）；
   c. 引用本决策的变更登记（在本文 §7 追加，或新建决策文档并引用本文）。
2. 文档、脚本中的岗位匹配信息只允许两种状态：与 `ROLE_CONFIGS` 一致，或显式
   标注「历史参考，非现行标准，现行标准见 role-config-alignment-decision.md」。
3. 不允许再出现无理由的 thinking 档位——定档必须在表内注释写明理由。

## 7. 变更历史

- 2026-12-09：初版。旧标准（讯飞 spark 安排）→ 新标准（owner 编排，§3），
  接入一致性门禁，完成冗余集对齐/标注。
- 2026-12-09（第二笔）：scout thinking high → off，并在 scout 系统提示词补铁律
  「只读工具集（find/grep/ls/read/vision）是角色边界、不是环境事实，严禁输出
  任务可行性/验证结果/工具能力结论」。证据：2026-12-09 16:45 真实全档 workflow
  复跑中，scout 在 high 思考下输出「验证失败：无法创建文件 out.txt / 当前工具集
  无法完成任务」的可行性结论，把自身只读工具边界误当环境事实，污染 planner 输入
  （planner 据此产出无合规变更单元的计划导致解析失败；对照直测：planner 提示词
  开/关思考均合规，失败系下游污染，故 planner 保持 high 不动）。
