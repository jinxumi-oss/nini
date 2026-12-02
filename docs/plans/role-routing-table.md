# 岗位模型路由表（最终定稿）

> 驱动原则：**计划与计划审查分模型（独立制衡）**；执行型岗位用本地；最小依赖、最高质量。
> 配置位置：`~/.nini/agent/models.json`（sapis / xfyun provider）+ 本地调度脚本。

## 岗位路由

| 岗位 | 模型 | 位置 | 端点 / 调用 | 调用方式 |
|---|---|---|---|---|
| 专业调研 | spark-x2.6 | 云端讯飞 | `https://maas-api.cn-huabei-1.xf-yun.com/anthropic` | anthropic-messages |
| 任务理解 | spark-x2.6 | 云端讯飞 | `https://maas-api.cn-huabei-1.xf-yun.com/anthropic` | anthropic-messages |
| **计划** | **spark-x2.6** | 云端讯飞 | `https://maas-api.cn-huabei-1.xf-yun.com/anthropic` | anthropic-messages |
| **计划审查** | **deepseek-v4.1-flash** | 云端 sapis | `https://api.sapis.cn/v1` | openai-completions |
| **计划审查(备选)** | **GLM-5.3** | 云端 sapis | `https://api.sapis.cn/v1` | openai-completions |
| 专业写代码 | Qwen3-Coder-30B-A3B | 本地 | `:8793` | llama-server |
| 专业测试 | TestMaster-7B | 本地 | `:8794` | llama-server |
| 专业网络/快速执行 | Qwen3VL-4B | 本地 | `:8790` | llama-server |
| 离线兜底 | Inkling-2-Mini-Uncensored | 本地 | `:8792` | llama-server |

## 关键制衡
- **计划（spark-x2.6）与计划审查（deepseek-v4.1-flash）模型不同**：审查方独立判断计划漏洞，避免自审盲区。（2026-11-27 用户要求互换角色后维持此制衡）
- **计划外调整（已固化）**：sapis 端点的 **mimo-v2.6-flash 渠道下线**（`get_channel_failed`，与 key/余额无关，两个 key 均报相同错误，mimo 全系列不可用）。经实测 sapis 各候选，计划审查**锁定 deepseek-v4.1-flash**（结构最清晰、含阶段0修正建议），GLM-5.3 为备选。Kimi-K3、Qwen3.8-Max 不满足要求。**结论：放弃 mimo 回切，审查岗固定 deepseek。**
- **spark-x2.6 约束**：真实上下文 ≈670k tokens（非1M），并发上限恒定 20，~1s 恢复；超限返回 400。

## 本地岗位调用
```bash
# 调度脚本统一管理本地岗（错峰，8GB 显存单模型独占）
bash /home/jin/nini/scripts/local-models/dispatch.sh status      # 查看
bash /home/jin/nini/scripts/local-models/dispatch.sh coder       # 拉起写代码(:8793)
bash /home/jin/nini/scripts/local-models/dispatch.sh test        # 拉起测试(:8794)
bash /home/jin/nini/scripts/local-models/dispatch.sh network     # 拉起执行(:8790)
bash /home/jin/nini/scripts/local-models/dispatch.sh stop <岗位>  # 释放
```

## 云端岗位调用
统一客户端 `scripts/local-models/cloud_call.py`（内置并发限流≤20、429短退避、400分块）：
- **计划侧（spark-x2.6）**：`--role plan`，Anthropic 兼容，max_tokens 需 ≥2000
- **计划审查（deepseek-v4.1-flash）**：`--role review`，OpenAI 兼容（**已固化，mimo 不再回切**）
- **计划审查备选（GLM-5.3）**：`--role review-glm`

## 已舍弃
- MiniMax-M3 / M2.7（即将到期，已从配置移除）
- spark-x2.6-4b（思维链失控，质量岗不可用）
- 本地 Inkling 主力地位（降为离线兜底）
