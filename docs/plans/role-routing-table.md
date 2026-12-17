# 岗位模型路由表

> **现行标准（2026-12-09 owner 编排）**：岗位→模型匹配的唯一真源是
> `crates/nini-core/src/agent_roles.rs` 的 `ROLE_CONFIGS`，决策登记见
> [`role-config-alignment-decision.md`](role-config-alignment-decision.md)。
> 下表岗位路由已对齐现行标准；mimo 下线、spark 约束等为**历史结论**，保留供追溯，
> **非现行匹配标准**。
>
> 驱动原则：**计划与计划审查分模型（独立制衡）**；执行型岗位用本地；最小依赖、最高质量。
> 配置位置：`crates/nini-core/src/agent_roles.rs`（ROLE_CONFIGS，匹配唯一真源）+
> `~/.nini/agent/models.json`（provider/model 声明）。

## 岗位路由（对齐现行标准）

| 岗位 | 模型 | 位置 | 端点 / 调用 | 调用方式 |
|---|---|---|---|---|
| 主力（调研/规划，scout/planner） | DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic | 本地 | `:8126` | openai-completions |
| 计划审查（gate） | glm-5.3-flash | 云端 sapis | `https://api.sapis.cn/v1` | openai-completions |
| 深度审计（auditor） | glm-5.3-flash | 云端 sapis | `https://api.sapis.cn/v1` | openai-completions |
| 编码执行（worker） | openai_gpt-oss-20b-MXFP4 | 本地 | `:8796` | openai-completions |
| 编码验证（verifier） | Qwen3-Coder-30B-A3B-Instruct | 本地 | `:8793` | openai-completions |
| 视觉感知（scout/verifier 必配，worker 按需） | Qwen3VL-4B | 本地 | `:8790` | openai-completions |

## 关键制衡
- **计划（本地 dsv4pro）与计划审查（云端 glm-5.3-flash）不同模型、不同 provider**：审查方独立判断计划漏洞，避免自审盲区。（2026-11-27 用户要求互换角色后维持此制衡，现行标准继承该结构）
- **历史结论（非现行标准）**：**sapis 端点的 mimo-v2.6-flash 渠道下线**（`get_channel_failed`，与 key/余额无关，两个 key 均报相同错误，mimo 全系列不可用）。经实测 sapis 各候选，审查岗曾**锁定 deepseek-v4.1-flash**（结构最清晰、含阶段0修正建议），GLM-5.3 为备选。Kimi-K3、Qwen3.8-Max 不满足要求。**现行标准**：审查岗（gate/auditor）固定 **glm-5.3-flash**，见 role-config-alignment-decision.md。
- **历史背景（讯飞安排期）**：**spark-x2.6 约束**：真实上下文 ≈670k tokens（非1M），并发上限恒定 20，~1s 恢复；超限返回 400。现行标准不分配任何岗位到 xfyun，xfyun 仅保留为云端兜底。

## 本地岗位调用
> 注：以下为运维调度脚本，**非岗位匹配标准**；匹配以上方 ROLE_CONFIGS 对齐的岗位路由表为准。

```bash
# 调度脚本统一管理本地岗（错峰，8GB 显存单模型独占）
bash /home/jin/nini/scripts/local-models/dispatch.sh status      # 查看
bash /home/jin/nini/scripts/local-models/dispatch.sh coder       # 拉起写代码(:8793)
bash /home/jin/nini/scripts/local-models/dispatch.sh test        # 拉起测试(:8794)
bash /home/jin/nini/scripts/local-models/dispatch.sh network     # 拉起执行(:8790)
bash /home/jin/nini/scripts/local-models/dispatch.sh stop <岗位>  # 释放
```

## 云端岗位调用
> 注：以下客户端为运维工具，**非岗位匹配标准**；`--role` 映射为历史运维映射，现行匹配以上方 ROLE_CONFIGS 对齐的岗位路由表为准。

统一客户端 `scripts/local-models/cloud_call.py`（内置并发限流≤20、429短退避、400分块）：
- **计划侧（历史运维映射：spark-x2.6）**：`--role plan`，Anthropic 兼容，max_tokens 需 ≥2000
- **计划审查（历史运维映射：deepseek-v4.1-flash）**：`--role review`，OpenAI 兼容（**mimo 不再回切**）
- **计划审查备选（历史运维映射：GLM-5.3）**：`--role review-glm`

## 已舍弃（历史结论）
> 以下为讯飞安排期的历史结论，保留供追溯；现行标准见本文档上方「岗位路由（对齐现行标准）」。

- MiniMax-M3 / M2.7（即将到期，已从配置移除）
- spark-x2.6-4b（思维链失控，质量岗不可用）
- 本地 Inkling 主力地位（降为离线兜底）
