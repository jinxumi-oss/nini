## v1.2.0 — 模型可以自己派子代理：`task` 工具 + 工具失败可被修复

**新增：`task` 工具**（nini 原生能力，不是 Pi 对齐项——Pi 0.85.1 没有子代理）

- 模型自主把一段自成一体的子任务交给**独立上下文**的子代理。`task` 单派，
  `tasks` 并行派：并发上限 4、单次最多 8 个子任务。
- **隔离**：只回传子代理的最终文本（整批共用父的输出预算截断），它的工具输出
  不进父窗口；子代理的工具集**去掉 `task` 自身**，嵌套深度结构化为 1；
  子代理的 `RunConfig` 强制 `compact=None`，子会话不写进父会话。
- **有界**：每个子代理有独立墙钟上限（默认 600 s，超时 abort 并如实报错）与
  轮数上限（60 轮），父 agent 被取消时子代理随 future 一起结束。
- **模型一致**：子代理跑**用户此刻选中**的模型（`ModelResolver` 注入点；TUI 在
  每轮 driver 内注册，`/model` 之后派发的子代理不再回落到启动时模型）。
  `-p` / ACP 没有切换入口，沿用捕获值。
- **入口一致**：TUI、`-p`、ACP 三处都注册，且与 `--tools` / `--exclude-tools` /
  `--no-tools` / `--no-builtin-tools` 同语义。

**修复：工具的 `invalid arguments` 可以被修复**

- 失败文本现在带**工具名 + 该工具 schema 的参数名 + required 列表**。此前模型
  只收到 serde 原话（如 `missing field \`path\``），不知道该传什么，只能换个
  拼法再错一次；现在下一次调用可以是修复而不是猜。

**性能与结构**

- 独立子任务的一条工具调用换取 N 路并行执行，父上下文只承担一份最终文本；
  没有新增抽象（未改 `ToolContext`、未加事件类型、未起子进程、未加配置键）。

**修复：`/resume` 的准确性、效率与两个会丢数据的 bug**

- **恢复会话自己的模型**（准确性）：会话里早已有 `model_change` 条目，但 nini 从不写、`/resume`
  也不读——恢复一个用过模型 X 的会话，实际跑的是进程启动时的模型，状态栏与线上请求都和会话对不上。
  现在 `/model` 写一条 `model_change`（同一模型重复设置不重复写），`/resume` 取**最后一条**恢复，
  并在转录里说出来（`(session model: …)`）；提供方启动失败时会话模型不覆盖 "no model"。
- **当前目录的范围判定改用会话自己的 `cwd`**（准确性）：`sessions/<目录名>/` 只用项目路径的**最后
  一段**做键，`~/a/nini` 与 `~/b/nini` 共用一个目录，目录名根本分不开；旧规则还拿「路径里任意一段
  等于当前目录名」去判，在名为 `agent` 的目录下运行时匹配到机器上**所有**会话。现在以会话
  header 的 `cwd` 为准（Pi 的 `sessionCwdMatches`），没有 `cwd` 的旧文件退回「整个项目目录相等」。
- **列表不再为排序反复 `stat`**（效率）：旧比较器每次比较都 `metadata()` 两边，`n log n` 次系统调用；
  改为先取一次 key 再排序。会话元数据读取并行（按可用核数，块按顺序归并）。
  实测 4330 个会话：`session_paths` 228 ms → 43 ms，`picker_order`（`/resume <n>` 与选择器的共同顺序）
  646 ms → 218 ms。
- **恢复会话时清零 token 计数**（bug）：状态栏此前显示的是**上一个会话**的 input/output token。
- **重命名当前打开的会话不再被下一次 flush 抹掉**（bug）：选择器直接把 `session_info` 追加进文件，
  而 flush 是从内存会话整体重写文件——重命名 → 发一条消息 → 新名字就没了。现在当前会话的改名交给
  运行时写进内存会话并 flush，其它会话仍是直接追加。

**修复：分支摘要计入 token（收口 v1.0.3 记录的已知偏差）**

- `BranchSummary` 的摘要此前对切点预算贡献 **0 token**（v1.0.3 记录的已知偏差：Pi 计、
  nini 不计）。现 `estimate_entry_tokens` 对分支摘要与压缩摘要同等处理——按文本经
  `estimate_string_tokens` 计数，对齐 Pi 的 `compaction.ts:302-306`
  （`branchSummary` / `compactionSummary` → `summary.length`）。入口流里的一条分支摘要
  从此按其摘要文本计入切点预算。原先钉住「0 token」旧行为的测试改写为钉住新行为。

**修复：含图会话 token 不再严重低估（收口 v1.0.3 记录的已知偏差）**

- 图像在 nini 无独立变体（`ContentBlock` 仅 Text/ToolUse/ToolResult），Pi 图在转换层
  降级为占位文本，此前按占位符字面长度计费（~41 字符 ≈ 10 token），比 Pi 的
  `ESTIMATED_IMAGE_CHARS=4800`（1200 token）低估约 120 倍。现三个估算器
  （`estimate_message_tokens` / `estimate_provider_messages_tokens` /
  `estimate_legacy_message_tokens`）识别图像占位符并按 Pi 口径计费 1200 token。
  补 3 条测试锁定图像占位符计费与普通文本不受影响。

**修复：fixture（mock 模拟）从用户面彻底删除，绝不静默进入**

- `--provider` 不再默认 `fixture`：裸敲 `nini` / `nini -p "..."` 时，provider
  从 `NINI_PROVIDER` / `--provider` / `settings.json` 的 `default_model` 解析；
  **解析不到就明确报错**并给出配置指引（退出码非 0），绝不静默跑模拟。
- `fixture` 不再是合法 provider 名：`--provider fixture` /
  `NINI_PROVIDER=fixture` 原样流到 `build_provider`，被 unknown-provider 拒绝
  （exit 2），不进入 mock。`nini_ai::fixture` 仅作为测试替身保留，用户面不可达。
- `nini demo` 子命令（脚本化演示）已删除，`nini demo` 现在是未知命令（exit 2）。
- 真实 provider 构建失败时不再用空脚本 fixture 兜底「让 TUI 照常启动」，而是直接
  报错并带原始失败原因；TUI、`-p`、ACP、`nini workflow` 四个入口同一规则。

**质量门**

- 2570 tests, all green。本版新增用例 37 条：子代理 13、注册过滤 4、错误文本 3、
  循环接线 1、`/resume` 11、fixture 彻底删除 3、keymap scratch 竞态 1、moli L1 1。
- 变异验证（各自会红）：去掉失败接线 / 并发上限 4→8 / 子工具集回退父全集 /
  去掉实时模型覆盖。
- 版本号三处对齐（`Cargo.toml` / `nini --version` / 本文件首段）；`~/.local/bin/nini`
  由 `scripts/build-release.sh --package --install` 从本版 release 产物重装。

## v1.1.0 — 长任务不再「看着像死了」：存活指示器 + provider 挂死自愈 + 循环源头预防 + 多 agent 编排落地

本版把 v1.0.3 之后的两条主线收口成一个发布版本：**长任务的可见性与自愈**，
以及**多 agent 编排**（含它需要的循环预防）。共 44 个提交，测试 2533 全部通过。

**症状**

1. 长任务跑到一半没有任何输出，界面上与「死掉了」无法区分——用户只能猜是模型在想、provider 挂了，还是自己按错了键。
2. provider 挂死（连接不断、字节不来）时整轮永远挂着，没有任何一方会主动放弃。
3. 模型在工具链受阻后把同一个失败方法换措辞重发，循环没有尽头；唯一出口是轮次兜底（20000 轮）或用户按 Esc。
4. 模型把工具调用写进正文（不是结构化的 tool_call）时，同时静默卡死与末行报错并存。

**修复**

- **存活指示器**（`e232a6c`）：活动串 + 5 态相位 + abort 留痕；provider 空闲超时后自愈，不再无限挂起。
- **存活阈值可配**（`59b5d02` / `fbec13c`）：provider 空闲超时与「无进展」告警分开，带校验、当前值可见；首响应超时独立于后续空闲。
- **`/settings` 能用 + 阈值热生效**（`e905dce`）：改完立即生效，不必重开一轮。
- **正文里的工具调用还原**（`af8e3c7`）：识别出正文中的调用并真的执行，不再静默丢弃。
- **上下文用量重复计数**（`d922a55`）：新增 `usage_at_len`，只对快照之后的尾部做估算；此前整份历史被算两遍（≈1.5–2×），压缩触发点比真实窗口早一半。
- **循环源头预防**（`4fb7347` + 本版收口）：历史携带循环状态——同一「工具+参数+结果」重复时结果带 `[repeat: N]`；提示词层修掉两块土壤（反馈粒度：一次收集全部错误再批量修；同步等待：前台阻塞 + 大超时，禁止后台起任务再轮询）。本版再补一层**停滞守卫**：连续多轮「没带来新信息 + 全部失败 + 复读同一意图」时先注入干预消息要求换路线，超过上限以 `Stalled` 结束运行并汇报，而不是烧到轮次兜底。

**新增：多 agent 编排**（`crates/nini-core/src/workflow.rs` 等）

- **调度状态机**（`6dbdd5e`）：单元契约 `evaluate_contract` 接线、`requires` 门禁、skip 传播、未跑单元诚实报告。
- **预算看门狗**（`517e871` / `d5f0c46`）：跨岗位、跨单元累计，超限中止；单元级看门狗修复。
- **操作隔离**（`8c9175f`）：并行组写入文件交集校验，冲突即停机，不让两个 agent 互相覆盖。
- **极短路径路由**（`53e937d`）：按体量/风险三档工作流变体。
- **无人值守决策**（`34bb67b`）：根因明确且判定准确即自动执行，不必逐轮问人。
- **回滚可逆**（`ed25253`）：可逆编码消除路径歧义。

**性能与结构**

- session 追加写替代每回合整写；agent 主循环 hook 快照改共享引用，消除整轮克隆；TUI 渲染帧节流（16 ms）；bash_runner 阻塞路径改异步；流式渲染两处提速（`f4e32bc` / `6a61723`）。
- `agent.rs` 纯类型面机械拆分到 `agent/types.rs`，逻辑零变更；`Entry.entry_type` 收敛到单一 `EntryType`，删除并行类型（`7b4187f` / `f91a91c`）。
- 清理冗余依赖声明，消除 unused-dependency 告警（`ab956ce`）。

**质量门**

- 测试数声明与实测对齐（2271 → 2533）。
- `cargo fmt` / `cargo clippy -D warnings` / 全仓 rustfmt 收口；`sweep-unwired` 基线 51→55 附四条归因。
- 离线 e2e 纳入快门禁（`tool-execution-cli` + long-task nini 侧），workflow 离线/真实双轨契约断言接入 gate 校验。

## v1.0.3 — 一次网络抖动不再让整轮工作作废：传输失败会重试并说清原因

**症状**（用户截图）：一次网络抖动后整轮直接死掉，报错还不说原因：

```
[error] provider error: http error: error sending request for url (https://maas-api.cn-huabei-1.xf-yun.com/v2/chat/completions)
```

同一批修掉的还有三件用户能直接撞上的事：地址拼错（非法 URL）也要白等 2+4+8 秒才报错；
`settings.json` 里写了 `{"retry": {...}}` 完全没效果；**压缩预算**（cut-point）对中文会话偏高。

**根因**（五处）

1. **传输层失败被拍平，原因掉在 source 链里**。reqwest 的传输层失败（DNS / 连接 / TLS / 超时）
   一律变成 `ProviderError::Http(String)`，而 `to_string()` 只留下 "error sending request for url"——
   真正的原因（`dns error` / `connection refused` / `operation timed out`）没人去读。
2. **agent 层的重试判定与 fallback 链不是同一套口径**。agent 层只看 HTTP 状态码与文本，
   传输失败的措辞一个都不匹配 → 不重试、整轮作废；而同一仓的 fallback 链早就把
   `ProviderError::Http` 当可重试（`fallback.rs:122`）——agent loop 是唯一不一致的地方。
3. **退避基数与 Pi 不一致**。`DEFAULT_RETRY_BASE_MS` 是 500（Pi 是 2000），退避 `base × 2^(n-1)`
   → 一次 1~3 秒的常见抖动在 0.5/1/2 秒之后就放弃了。
4. **「这次失败是不是瞬时的」没有专门的位置**。`ProviderError::Http` 一身兼两职（传输失败 /
   chain 耗尽），耗尽后的终态只能从 summary 文本里启发式地猜；`ProviderError::Sse`
   （响应不是合法 SSE）在 core 与 fallback 链里一个可重试一个不可重试。
5. **token 估算按「字节数 / 4」**。中文一个字 3 字节，同样一段中文按旧口径被算成约
   **1.5 倍**的真实消耗 → **压缩预算**（cut-point）偏大。（Pi 的按**字符** / 4 才是 3 倍，
   见下方偏差 1）

**修复**

- **错误说清原因**：`provider.rs` 新增 `describe_reqwest_error`，沿 source 链收集真正的原因；
  URL 可让位、原因不让（头 ≤256、原因 ≤256，总长 ≤512，按字符截断不切坏 UTF-8）。
  前缀 `http error:` → `transport error:`（传输失败根本没有 HTTP）。
- **传输失败会重试**：agent 层新增 `is_transient_provider_failure`——Http / Io（没拿到可用的
  响应）一律可重试；Api 仍由状态码决定；其余变体维持改动前的文本兜底（不收窄语义）。
- **重试只发生在「还没产出任何内容」时**：已经流给用户的内容收不回来，重放会让它在终端和
  session 文件里出现两遍。Pi 在 HTTP 层、产出之前重试
  （`openai-codex-responses.ts:381-451`），fallback 链同口径（`fallback.rs:199`）。
- **退避对齐 Pi**：`DEFAULT_RETRY_BASE_MS` 500 → 2000（Pi `settings-manager.ts:882-886`：
  maxRetries 3 / baseDelayMs 2000，退避 `base × 2^(n-1)`）→ 2/4/8 秒。
- **非法地址立即失败**：`From<reqwest::Error>` 按 kind 分流，`is_builder() || is_redirect()`
  （URL 非法 / 重定向成环，永久性）→ `InvalidRequest`，其余 → `Http`；agent 层不再白等 2+4+8 秒。
- **chain 耗尽有专用变体**：新增 `ChainExhausted { message: String, transient: bool }`，agent 层按
  这个**标志**决定要不要重放整条链（不再靠 summary 里的 "500" 被文本启发式误判）；`Http` 回到原义
  ——「请求发出去了但没有可用的响应」。
- **fallback 链的诊断带原因**：`kind_of` 的 `Http` / `Io` / `InvalidRequest` 分支剥掉 reqwest 冗余的
  URL 片段、括号**配平**扫描（URL 里带括号也不会切错），截断规则与 `brief_reason` 同风格；链耗尽的
  终态判据从「全是传输失败」改成「全是**瞬时失败**」（5xx / 408 / 429 / Http / Io）→
  瞬时耗尽才重放，含永久性失败、**响应不是合法 SSE** 或 empty-stream 的链不重放；「有事件但没有
  MessageStop」不再静默结束（那会给出没有结论也没有错误的一轮），而是
  `Err(ProviderError::Sse(...))`（含 provider 名字）。
- **settings 的 `retry` 段真的生效**：TUI 门（`app.rs`）与 demo / `-p` 门（`demo.rs`）把
  `settings.retry` 灌进 `RunConfig.retry`——此前它被解析、被覆盖，然后就没人读了；并接受 Pi 的
  camelCase 别名 `maxRetries` / `baseDelayMs`（照着 Pi 的 settings.json 写以前会被静默忽略）。
- **溢出恢复对齐 Pi**：`recover_from_overflow` 增加 `will_retry` 参数
  （`agent-session.ts:2164-2170`：`willRetry = stopReason !== "stop"`）→ 成功完成的响应**压缩但不
  重放**，也不消耗「一次恢复」预算；溢出恢复预算的复位规则改成 Pi 的
  `stopReason !== "error" && !== "length"`（`agent-session.ts:695-699`）→ 一次「成功完成但输入超窗」
  的响应也会清掉预算，下一次溢出还能再恢复一次。
- **token 估算改成 CJK 感知**：按字形分类（CJK 2 字/token、ASCII 4 字/token、其它 3 字/token）
  + 每条消息的 role base（System 1 / User 1 / Assistant 2 / Tool 1），tool name / input JSON /
  tool result 全部计入；条目级估算开始计入压缩摘要（`LegacyEntryType::Compaction` 的 summary）——
  此前它躺在 entry 流里对 cut-point 预算贡献 0，预算会被花两遍。

| | 旧 | 新 |
|---|---|---|
| 传输失败（DNS / 连接 / TLS / 超时） | 不重试，整轮作废 | 重试（2 / 4 / 8 秒），且只在还没产出内容时 |
| 报错内容 | `http error: error sending request for url` | `transport error: … dns error: failed to lookup address information` |
| 非法 URL / 重定向成环 | 当成传输失败，等 2+4+8 秒 | 立即 `invalid request`，不重试 |
| 退避基数 | 500 ms（0.5 / 1 / 2 秒） | **2000 ms**（2 / 4 / 8 秒，对齐 Pi） |
| chain 耗尽 | 靠 summary 文本猜要不要重放 | 专用变体 `ChainExhausted { transient }`，按标志判 |
| SSE 解析失败（响应不是合法 SSE） | core 与 fallback 链口径不同（链内换 key 会试，agent 层不重试） | 维持各自的语义：流被掐断走 `Http`，会重试 |
| `settings.json` 的 `retry` 段 | 解析了但没人读 | 生效（TUI / demo / `-p` 三条入口） |
| 溢出恢复 | 成功完成也重放；预算永不复位 | 成功完成只压缩不重放；预算按 Pi 规则复位 |
| token 估算 | 字节数 / 4 | CJK 2 字/token + ASCII 4 字/token + role base，计入 tool 细节与压缩摘要 |

**四处有意的偏差**（写在这里，免得被当成 bug）：

1. **token 估算不跟 Pi 的 `chars / 4`**。Pi 的 `estimateTokens`
   （`references/spec-v0.85.1/compaction/compaction.ts:270-310`）按**字符**数 / 4 估：中文一个字
   只算 0.25 token，相对本轮之前的**字节**口径（0.75 token/字）低估约 **3 倍**——nini 现在的字形
   口径是 0.5 token/字（Pi 的两倍）；nini 的会话里中文占比高，改成按字形分类更接近真实消耗。
   role base（System 1 / User 1 / Assistant 2 / Tool 1）同样是 nini 自定的，不是「mirroring Pi」。
2. **重试次数仍由 `settings.retry` 决定**，默认沿用 3 次（与 Pi 一致）；本轮动的只是退避基数。
3. **「整条链全瞬时才重放」是 nini 自定的口径**：Pi 侧没有 chain 耗尽这个概念，nini 的 fallback
   链按这条规则决定终态，避免把 401 / 400 当成抖动再打一遍。
4. **溢出恢复的预算复位按 Pi 的 `stopReason` 判定**（`"error"` / `"length"` 不复位，其余复位），
   而不是按「上一轮有没有溢出过」——后者会让一次成功轮之后再也恢复不了。

**已知偏差（本轮未动，留给后续决策）**：分支摘要（`BranchSummary`）的摘要不计 token（Pi 计）；
`ctx%` 与压缩预算不同源；压缩路径没有 provider usage 可回落；含图会话仍被严重低估。

台账/oracle：`crates/nini-core/tests/provider_transport_retry.rs`、
`crates/nini-core/tests/overflow_replay_guard.rs`、`crates/nini-ai/tests/fallback_diagnostics.rs`、
`crates/nini-conformance/tests/overflow_recovery.rs`。

2495 tests, all green.

## v1.0.2 — TUI 上下文滚动：单位改成渲染行，长消息能逐屏看完

**症状**（用户实测截图）：在最后一页往上翻，内容整段消失——同一条超长助手消息（几百个
渲染行）被**整条跳过**，中间内容从未被渲染；相邻两屏也没有接续。

**根因**：`scroll_offset` 计的是**转录行**（TranscriptLine），而视口、滚动条几何、翻页步长
全是**渲染行**。一条消息渲染成几百行时：翻页步长在**底部**测量（底部行多为 1 行），
作用点却在当前区域 → 一次翻页跨过远超一屏的渲染行；单行超过视口时渲染器只能取该行
**尾部**（tail-truncate），行中间永远看不到；翻页 0 行重叠 ⇒ 相邻两屏内容不连续。

**修复**（向 Pi 对齐：Pi 的 `scrollTop` 单位就是渲染行，`tui-alt-screen.ts:488-490`）：

| | 旧 | 新 |
|---|---|---|
| 滚动位置单位 | 转录行（整条跳过） | **渲染行**（可停在大行内部） |
| 翻页步长 | 一屏（底部测量的转录行数），0 行重叠 | 一屏 **渲染行** − **4 行重叠**（Pi `PAGE_SCROLL_OVERLAP`，`:74`） |
| 滚轮 | 3 转录行/格 | **1 渲染行**/格，**Alt+滚轮 ×5** |
| 键盘滚动 | 只有整屏一档 | 逐行（`Shift+↑/↓`）+ 半页（`Alt+PageUp/Down`）+ 整页（`PageUp/Down`） |
| 滚动条拖拽 | 逐事件绝对比例映射，单事件可跨多行 | 增量平滑：首事件完整映射，其后事件增量 50% 低通 |
| 超长消息 | 只能看尾部 | 可逐屏看完任意一段 |

**三处有意的偏差**（写在这里，免得被当成 bug）：

1. **滚动条拖拽的增量平滑**。Pi 是逐事件绝对比例映射、无插值（`tui-alt-screen.ts:1056-1066`、
   `:1068-1088`）；nini 对增量做低通，拖起来更连续。
2. **状态行的上下文段永不牺牲**。长摘要状态（如 compaction 摘要）曾经把 `ctx %` 段一起裁掉，
   用户既看不全摘要、也看不到上下文；现在只裁 status/diff 与 tokens/cost。Pi 的 footer 截断
   不在参照子集内，所以这是 nini 自定的 UX 决策。
3. **逐行/半页给了默认键**。Pi 有这两个动作但默认不绑定（`tui/keybindings.ts:168-185`）。

**随本版一起发布**（此前几轮已完成、此前未发版的在途工作）：

- **鼠标文本选择与复制粘贴**：左键拖拽选区（双击选词、三击选行）、选择即复制、右键粘贴、
  OSC 52 兜底、边缘自动滚动；复制成功的反馈移到状态栏（不再每复制一次就往转录里插一行）。
  实现见 `crates/nini-tui/src/selection.rs`、`crates/nini-tui/src/osc52.rs`。
- **输出被截断时接住并继续**（`crates/nini-core/src/agent.rs`）：模型侧长度截断不再把任务扔回
  给用户——丢掉半截输出、塞一句继续提示、继续下一轮；连续截断超过容忍上限才结束并汇报。
  oracle：`crates/nini-core/tests/truncation_continues.rs`。
- **质量左移工具链**（`crates/nini-core/src/constraint.rs`、`docs/quality-left-shift/`）：对
  改动增量做静态约束检查（副作用跨界、注释占比等），把问题挡在进主干之前。

台账/oracle：`crates/nini-tui/tests/scroll_row_granularity.rs`（4 条）、`crates/nini-tui/tests/mouse_e2e.rs`、
`crates/nini-tui/tests/scrollbar_units.rs`、`crates/nini-core/tests/truncation_continues.rs`。

2208 tests, all green.

## v1.0.1 — `/resume` 打开交互式会话选择器（B34）+ Pi 选择器四件套（B35）

**症状**：`/resume` 是一堵文本墙。屏幕上最多 50 行
`N: 2026-11-08T14-54-20-331Z_8a2e1aa3-….jsonl [38762 bytes, 2026-11-08 14:54]`——
全是 UUID 文件名，认不出是哪个会话；而且这些行是命令的 Output，运行时用
`push_assistant` 逐行写进 **session 文件**，清单被当成了助手说过的话（下次 resume
它又回来了）。

**旧行为 → 新行为**（这是有意的语义变更，不是「一直如此」）：

| | 旧 | 新 |
|---|---|---|
| `/resume` | 打印 50 行清单进转录 | 打开**交互式会话选择器浮层** |
| `/resume <query>` | 打印匹配的清单（并写进 session 文件） | 打开浮层并**用 query 预填过滤**（与 Pi 一致：Pi 的 `/resume` 只开选择器，从不打印清单） |
| `/resume <n>` | 直接加载第 n 个会话 | 不变——浮层的第 n 行与 `/resume n` 是同一个会话 |
| 清单进 session 文件 | 是 | **否**——命令不再返回任何 Output 行 |

**浮层里认得出是哪个会话**：标签 = 会话名 → 首条用户消息 → `(no messages)`（存 60
字符，屏上按主列宽度截断）；描述 = 相对时间（`now` / `5m` / `3h` / `2d`）· 项目目录名。
排序沿用既有规则：当前项目目录优先，其余按最近修改倒序。方向键移动、输入即过滤、
Enter 选中即切会话、Esc 取消——**取消不加载任何会话**（旧的选择器把结果预置成第一项，
Esc 会静默切到列表第一项）。

台账：**B34**（fixed）。oracle：`crates/nini-tui/tests/resume_selector.rs`（12 条）、
`crates/nini-tui/tests/slash_command_e2e.rs`（1 条）。

**B35：Pi 选择器的四件套**（上一段登记为「下一轮做」的 B35，本轮做掉）：

| 键 | 作用 |
|---|---|
| `Tab` | scope：当前目录 ↔ 全部 |
| `Ctrl+S` | 排序模式：threaded → recent → relevance |
| `Ctrl+N` | 只看有名字的会话 |
| `Ctrl+P` | 显示 / 隐藏会话路径 |
| `Ctrl+R` | 重命名会话（在会话文件里**追加一条 `session_info`**，文件名不动） |
| `Ctrl+D` | 删除会话（先确认；**当前会话不可删**） |
| `Ctrl+Backspace` | 查询为空时的删除别名 |

行内容对齐 Pi：标签 = 会话名 → 首条用户消息 → `(no messages)`；右侧 = 消息数 · 相对时间 ·
项目目录（`Ctrl+P` 再加路径）。空态按 scope 与名字过滤给不同的提示（“No sessions in current
folder. Press Tab to view all.”）。排序模式里的 threaded 会把 fork 出来的会话画在它
的父会话下面（带树形前缀）。

顺带修了一处**行号对不上**：`/resume <n>` 原来数的是磁盘上的清单，选择器数的是它显示的
行。threaded 排序下两者会错开（fork 画在父会话下面，就不再占第一行）。现在两边都走
`picker_order`——同一个函数、同一个顺序——所以「第 n 行」和「第 n 个会话」始终是同一个
会话。

两处**有意的偏差**（写在这里，免得被当成 bug）：

1. **scope 默认是「全部」，不是 Pi 的「当前目录」。** 浮层的第 n 行必须与 `/resume n` 是
   同一个会话（B34 锁住的性质）；从「当前目录」起步会让行号与 `/resume n` 错位。
2. **Pi 的 `re:` 正则搜索没有实现。** nini-tui 没有 regex 依赖，为一个搜索模式加依赖
   不划算；这样的查询被当成普通词处理。

台账：**B35**（fixed）。oracle：`crates/nini-tui/tests/resume_selector_pi.rs`（14 条）、
`crates/nini-tui/tests/resume_selector.rs`（12 条）。

2193 tests, all green.

## v1.0.0 — 本版把 v0.17.0 之后的两段 Unreleased 工作全部收口为发布版本：TUI 键位/浮层 oracle、provider 层四个真缺陷（错误体/HTTP 400/空 content/瞬时错误）的修复与独立审查、baseUrl 版本段与 --model 环境变量、D5 剩余字段承载（oauth/model_overrides/models.json 解析与消费、模型面）、watchdog 锁修复、agent 异常结束显式终止通知、版本收口（B1–B4/B6/B7）。测试 2104 全部通过。

2104 tests, all green.

这一轮不是发布，是 **v0.16.0 之后的两次工作合流**：前半是 TUI 的对照 oracle
（第 1–4 节），后半是一次**线上故障的复盘**（第 5–13 节）——用户的 provider 是
讯飞星辰 MaaS，跑一个长任务（`cargo test` 跑了 218 秒、上下文累积很大）之后，
nini 报 `[error] provider error: api error (400): request failed: 400 Bad Request`
——**零信息**，任务直接死掉。

### 1. 键位语义层对照：从「屏幕取真相」换成「源码取真相」

屏幕级对照（`scripts/tui-oracle.py`）**进不了门禁**——它的提取器把表头框线当成
键名，110 列下 Pi 侧只提到 11 个键（真实约 25 个），`docs/invariant-audit.md`
§5.4 自己记着这件事。

于是换了一条路：**Pi 的键位表在源码里**
（`references/pi-0.85.1/src/ui/keybindings.ts` 的 `KEYBINDINGS` 47 个 id +
`src/tui/keybindings.ts` 的 `TUI_KEYBINDINGS` 47 个（**两个文件去重后共 90 个**）+ `interactive-mode.ts` 的
`handleHotkeysCommand` 模板），nini 的键位表也在源码里
（`crates/nini-tui/src/keys.rs` 的 `default_keymap`）。

* **`scripts/keymap-parity.py`**：把两边逐条对齐，**退出码即判定**。
  主轴是 **binding id ↔ nini 的 KeyAction**，不是键——Pi 的同一个键在不同上下文
  里是不同动作，而 nini 刻意换过几个键，按键比对必然误报。
* **`scripts/keymap-parity.json`**：这张表的**唯一数据源**（与台账同一个规矩），
  里有四段：Pi 的语义类、nini 的语义类、配对表、**已知冲突**与**豁免**（每条
  带理由）。
* **判红三件事**：Pi 新增了一个键位 id 而没有人裁决；契约指向的 nini 动作不
  存在；配对的**语义类**对不上且没登记成已知冲突。
* **进两个地方**：`scripts/gate.sh` 新增「链④ 键位对照」；CI 的 parity target
  lock job 新增一步。**新增**判定项，不改既有项的判定逻辑。
* **自测**（`crates/nini-tui/tests/keymap_parity.rs`，5 条）：把契约改坏**四种
  方式**（删一条 Pi 键位登记 / 把配对指向别的动作 / 改 nini 自己的键绑定 / 删掉
  一条已知冲突的登记），每一种都必须让 oracle 变红——**一个不会失败的 oracle
  比没有 oracle 更糟**（它会躺在门禁里装作绿的）。

**它当场逮住了三处语义分叉**（登记为台账 **B25**）：`Ctrl+T` 在 Pi 是「显隐
thinking 块」而 nini 是「thinking 档位 +」；`Ctrl+U` 在 Pi 是「删到行首」而 nini
是「清空输入框」（**nini 里有 `KillToLineStart` 动作但没绑定**）；`Ctrl+C` 在 Pi
是「先清空输入框、再按退出」而 nini 是「中止回合」。另有 5 个 Pi 的键位 nini 没有
（挂起后台 / 复制上一条助手消息 / 取回排队消息 / 跳字符 / 选区复制）。

**改键是用户可见的行为变更，本轮只登记不改**——由 owner 决定。

### 2. 五个浮层的帧级 oracle

`model` / `settings` / `trust` / `help` / `palette` 五个浮层此前**没有帧级
oracle**，其中 `command_palette.rs`（Ctrl+Shift+K）**全仓零测试引用**。

新增 22 条帧级断言（五个文件）：打开后帧里有它、**选中项会动**（写死是哪一
行）、关闭后帧里没有它，外加 palette 的过滤生效与 model 的选中项。每个浮层
3–5 条。

### 3. 顺带修掉的两个真缺陷

* **浮层面板不透明**：`selector.rs` 写着「Explicit Clear over the inner area」，
  但只调了 `cell.set_style(bg)`——**符号没清**，于是转录从面板的空行里**透出
  文字**（v0.5 时代的「text fragments peeking out」缺陷，注释一直声称已经防
  住）。修法是多一句 `cell.set_symbol(" ")`。
* **`keyHint` 读了一个不存在的槽**：欢迎卡片的示例键读
  `theme.fg_style("keyHint")`，而 `keyHint` 不在 `theme.rs` 的 `COLOR_NAMES`
  里 → 落到默认色 = **白色 + 粗体**（冷启动画面上最刺眼的东西），而 nini 自己
  的 `keyhint.rs` 与 Pi 的 `keybinding-hints.js` 都用 `dim`。改成读 `dim`，并
  加了一条**按颜色**断言的回归测试。

### 4. R9 决策包（语法高亮）

台账 **B7** 的体积估算被实测推翻了：syntect+fancy-regex 是 **+0.63 MiB**
（6.63 → 7.28 MiB），不是当初估的 +2–5 MB（高估 3–8 倍）。顺带查清了一件事：
**Pi 的终端确实做语法高亮**，而且用的正是那 9 个 `syntax*` 槽——所以 B7 是**真
差距**，nini 的 9 个槽只是 v0.8.3 照抄主题键表时一并抄来、至今零读取。

完整证据、三个选项与各自的代价在
[`docs/plans/r9-syntax-highlighting.md`](./docs/plans/r9-syntax-highlighting.md)。
**决策仍是 owner 的**：实现者不替 owner 拍板。

### 4a. R（resume）：`/resume` 重建 transcript 的三处失真（B26）

**是什么**。`/resume <n>` 加载会话之后，`crates/nini-tui/src/commands/dispatch.rs`
的 `cmd_resume` 里有一段 **v0.8.9 之前的手写重建循环**：先 `ts.lines.clear()`，
再遍历 `guard.entries`，只取 `ContentBlock::Text` 块，用 `push_user` /
`push_assistant` 把消息重新压回去。它把 `session_load` 刚刚用 **live context**
建好的 transcript **覆盖**成了一份更差的纯文本副本。

**为什么是缺陷**（三处后果）：

① **工具调用 / 工具结果 / bash 执行全丢** —— 手写循环只认文本块，一个编码会话
resume 回来变成一段散文。屏幕上显示的东西，与模型下一轮真正看到的 live context
不是同一份。
② **确认行 `(loaded session <id>)` 用 `push_assistant` 写进了 session 文件** ——
它成了会话历史里的一条真 assistant 消息，于是**每次 resume 都积累一条假消息**。
③ **同一条确认行因 `push_assistant` 的 same-turn 合并，粘连进最后一条 assistant
文本** —— 在 transcript 里和 `/export` 里，它都成了模型消息的一部分。

**根因只有一处**：A4（`6683f36`）给 `session_load` 加了
`transcript_from_context()`，它渲染的是 **live context**（工具、bash、错误轮、
compaction 摘要）；手写循环是 A4 之前的残留。文本恰好全对，所以 A4 的测试没抓到。

**顺带更正一个探针结论**：计划文档早期写的「每条消息重复两遍」**不成立** ——
重建循环期间 session 已被 `.take()` 掉，`push_user` / `push_assistant` 只写
transcript、不写 session。真实后果是上面那三条，**不是重复**。

**修法**。**删**掉那 40 行手写循环（**删，不是重写**——它本该产生的正确结果
`session_load` 已经产生了）；确认行改 `push_notice`（TUI 自己说的话，只进
transcript 不进 session）；skipped 提示改 `push_stop_notice`（它要说的正是
「内联在受影响内容旁边」这件事）；`/session` 补报 `session_path`。

**oracle**：`crates/nini-tui/tests/resume_rebuild.rs` 共 **6 条** —— resume 后
transcript 里有 ToolCall / ToolResult；resume 后 session 文件与 resume 前
**逐字节相同**；确认行是独立的 `Notice` 行、不与 assistant 文本粘连；bash 执行
resume 后仍在；skipped > 0 → `StopNotice` 且不进文件；`/session` 报告
`session_path`。两种变异注入各自变红：① 把 `push_notice` 改回 `push_assistant`
→ 红；② 恢复手写重建循环 → 红。计划文档与探针 P1–P5 的实测表在
[`docs/plans/r-resume-transcript-rebuild.md`](./docs/plans/r-resume-transcript-rebuild.md)。

### 4b. TUI：浮层里的滚轮此前是死操作

**是什么**。两处，各自独立，都在 `crates/nini-tui/src/runtime.rs`：

① **selector 打开时滚轮被就地丢弃** —— 事件循环此前 overlay 一开就 `return false`，
所有鼠标事件不落任何地方，于是模型选择器这类列表里的滚轮是**死操作**。
② **completion 弹窗没有鼠标输入路径** —— 它是纯键盘驱动的（Up / Down），
`handle_mouse` 里从没有把滚轮接到它身上，弹窗里的滚轮同样无效。

**为什么是缺陷**。浮层是**模态**的：它盖住转录并接管指针。此时滚轮既不滚转录
（被浮层挡住，用户看不见结果），也不滚浮层（没人接这个事件）——用户唯一能得出的
结论是「这个界面卡住了」。

**修法**。① **selector**：事件循环把 `ScrollUp` / `ScrollDown` 翻译成
`KeyCode::Up` / `KeyCode::Down` 交给 `handle_selector_key` —— **不新增一套鼠标语义**，
复用键盘那条路径（同一个函数、同一份边界与回绕处理，两条路径不会各自漂）。
② **completion**：`handle_mouse` 在弹窗存在时把滚轮接到 `popup.select_up()` /
`popup.select_down()` 并 `return true`（事件已消费，不再往下滚转录）。

**顺带清掉一处死代码**：`handle_mouse` 里原本有
`if state.ui_state.selector.is_some()` 分支，但 **`ui_state.selector` 从来没被写过**
（活的 selector 在 `run_loop` 的 `active_selector` 里）——所以那个分支只对
completion 弹窗生效。改成显式注释说明真实的接线位置，免得下次有人以为在改
selector 的鼠标。

**oracle**：`crates/nini-tui/tests/mouse_overlay_wheel.rs` 共 **4 条** —— 弹窗里
滚轮下移选中项、上移选中项、到边界回绕、以及**弹窗打开时滚轮不滚转录**（断言
`scroll_offset` 一字不变）。selector 那条路径由事件循环的翻译逻辑覆盖：
`ScrollUp` / `ScrollDown` 经 `handle_selector_key` 走的就是真的按 Up / Down 那条
路径，不需要第二套鼠标断言。

**这条不进台账**。`scripts/parity-gaps.json` 记的是「与 Pi 的差距」，而这是 nini
**自己的可用性缺陷**（不存在对标的 Pi 行为可抄）。登记原则的原文在
[`docs/plans/parity-with-pi.md`](./docs/plans/parity-with-pi.md)：nini 自己的
正确性问题**不登记进台账**，塞进去会让那张表失去意义。所以它只出现在这里。

### 4c. owner 拍板 8 个决策，台账关账（open 7 → 1）

**这一轮不是实现优先，是把「卡在决策上」的东西一次性推到能动手。**
`docs/plans/owner-decision-packs.md` 把 6 个待决项从「一句话提问」写成「事实 +
选项表 + 工作量 + 不做的代价」；owner 拍板后，台账的 `blocked-owner` **归零**。

| 决策 | owner 结论 | 落地 |
|---|---|---|
| **R5** | 补 **28 个 provider 薄壳**；不做 5 个（bedrock / vertex / codex / azure / copilot） | 新增 `crates/nini-ai/src/provider_registry.rs`：Pi 的 39 个有目录 provider 里 6 个已原生实现、5 个不做、**28 个用的都是 nini 已实现的方言**——缺的只是「名字 → base URL + 密钥环境变量」。表**逐条抄自** Pi 的 `models.generated.js` 与 `env-api-keys.js`（`huggingface` → `HF_TOKEN`，不是自创的 `HUGGINGFACE_API_KEY`） |
| **R10** | `/clone` 对齐 Pi | 取 session 树叶子 → fork-at-leaf → **切到新 session** → 清空编辑器，**不带参数**。复用 `cmd_fork` 的既有能力 |
| **R11** | 不做扩展运行时，关账 | README 明写「扩展工具不在 parity 范围内」；B21/C4 → fake |
| **R12** | 不做 mermaid 真图 | 保留降级占位 + known limitations；**也不接 `markdown.mermaid` 键**（只有占位框时两个取值等价，那正是 v0.9.2 清掉的「打印成功但什么都没做」） |
| **R13** | 接 thinking×7 + 删 legacy×6 并显式提示 | `COLOR_NAMES` **61 → 55**；输入框外框按档位取色（bash mode 优先）；用户 `theme.json` 里被忽略的旧键**显式提示一次** |
| **R14** | `Ctrl+U` / `Ctrl+X` / `Ctrl+Z` | `Ctrl+U`→删到行首、`Ctrl+X`→复制上一条助手消息、`Ctrl+Z`→挂起到后台；`Ctrl+C`/`Ctrl+T` 保留 nini 语义并登记理由 |
| **R9** | 本轮不做语法高亮 | 判据改成「9 个槽各能出对应颜色」；发现 Pi 的高亮实现**不在快照里**（`src/utils/` 整个目录缺失） |
| **R4** | 不做凭据存储 | 保持 env-var-only，写明这是**有意的产品决定** |

**顺带逮住并修掉的三个真缺陷**：

1. **`InputBuffer::kill_to_line_start` 名不副实** —— 它删的是**上一个词的边界**
   （readline 的 `unix-word-rubout`），不是行首。R14 之前 `Ctrl+U` 走的是
   `ClearInput`，这个动作**没有任何键绑定**，所以只改绑定不改实现时，
   parity 契约里那句「delete to start」就是假话。已改成按 `\n` 找行首。
2. **`/login` 在教用户用一个二进制会拒绝的 provider** —— 清单里有 `together`
   （10 个），而 `build_provider` 的 `other =>` 臂会打印 `unknown provider: together`
   然后 `exit(2)`。清单现在**与实现同源**（都从 `provider_registry` 生成，37 个 id），
   并有一条 oracle 钉住「清单数量 == 注册表数量」防漂移。
3. **`openai_compat.rs` 的注释指向不存在的符号与行号** —— 写着 Pi 的兼容表是
   `getCompatOptions`、`openai-completions.ts:1462-1502`，实际是 `getCompat`（`:1682`，
   且**按 model**）与 `detectCompat`（`:1577-1670`），而 `:1462` 现在是 `convertTools`。
   做 R5 的人会被这条注释带偏。

**`detectCompat` 移植**：Pi 的 OpenAl 兼容生态不统一（DeepSeek / Together / Zai /
Moonshot / Nvidia / AntLing / Cerebras / Xai / OpenRouter 各有 wire 差异），
nini 此前一律继承 OpenAI 的拼写。已把 `detectCompat`（101 行 TS）移植进
`openai_compat::detect_compat`，薄壳走 OpenAI 兼容方言时**自动带上**正确的 compat。

**两条**需要用户自己给值：`cloudflare-ai-gateway` / `cloudflare-workers-ai` 的 Pi
baseUrl 带 `{CLOUDFLARE_ACCOUNT_ID}` 占位符，静态表填不了 → 必须给
`{ID}_BASE_URL` 或写进 `models.json`，否则**显式拒绝并说明**（不接受静默失败，
也不接受拿一个猜的 URL 去请求）。

**测试数 1997 → 2043**（+46）。其中 `provider_registry` 在 `nini-cli` 上开了个
**lib 目标**（`src/lib.rs`）给集成测试用，它与 bin 编的是**同一份**
`provider_factory.rs` —— 所以 `[lib] test = false` 是必须的：不关掉，那 27 条
单测会被**数两遍**，而 README 的徽章与实测是**精确相等**的关系。

### 4d. 声明的东西要真的生效：provider/model 级配置的承载点（D5）+ 取回排队消息

**这一轮处理两件事**：把「用户声明了但被 serde 丢掉」的东西接上，以及把 nini 少的一个
键位补上。**先说一个决定载体形状的实测**：`nini_core::provider::Request` 有 **30 个构造点**、
**没有一个**用 `..Default::default()`，其中 20 个在 oracle/测试文件里——给 `Request` 加字段会
**打破 20 个 oracle 的构造点**，而项目的纪律是「oracle 只能引用修复前后都存在的 API」。
**所以载体必须落在 provider 构造上，不能落在请求上。**

# 一、D5 的可实施部分：provider/model 级配置

| 字段 | Pi 的拼写 | 载体 |
|---|---|---|
| provider 级 `headers` | `headers` | `crates/nini-ai/src/provider_overrides.rs` 的 `HeaderOverrides` |
| provider 级 `authHeader` | `authHeader` | 同上（覆盖认证头的名字，发**裸值**） |
| provider 级 `compat` | `compat` | `crates/nini-core/src/settings.rs` 的 `ProviderCompat` |
| model 级 `name` / `baseUrl` / `headers` | `name` / `baseUrl` / `headers` | `ModelOverride`（按 `models[].id` 组表） |

三个 provider（openai / anthropic / openai_responses）各加 `with_headers` /
`with_auth_header` / `with_model_overrides` 三个 builder，**语义由同一份代码保证**
（`HeaderOverrides::resolve`），不是三份实现各自对齐。

**合并顺序照 Pi**（`provider-composer.js:162-169` 的 `{...auth.headers, ...headers}`）：
provider 默认头 → provider 级自定义头 → model 级自定义头，同名（大小写不敏感）后者覆盖前者。

**两个 Pi 的细节被接住了**：

* Pi 的 `authHeader` 在 schema 里是**布尔**（`authHeader: true` = `Authorization: Bearer`），
  只认字符串会让那种文件**整个被丢掉**。所以反序列化器两种形态都收：`true/false` 保持
  provider 自己的头，字符串则是头名。
* `models.json` **省略 `api`** 时的缺省值，现在按 Pi 的口径：命中 nini 的 9 个原生实现或
  Pi 的 28 个薄壳就用表里的方言；**自定义名字显式拒绝**并点名「必须写 `api`」。

# 二、R14 的最后一项：把排队的消息取回编辑器（`app.message.dequeue`）

nini 的 agent loop 有两个队列（`steer` 与 `followUp`），但**没有取回的入口**——用户改主意时
取不回来。Pi 的键是 **`Alt+Up`**（Windows `Alt+Q`），nini 的 `Alt+Up` 本来空着，所以键与 Pi 一致。

实现**复用**了既有的 `return_queue_to_editor`（它已经实现了 Pi 的合并语义：两个队列都取、
steer 在前、`\n\n` 连接、排在编辑器原有文字**之前**、纯空白部分丢弃、队列清空、光标落在末尾、
**不**中止当前回合——Pi 的 `{abort:true}` 是 Esc 那条路，不是这条）。成功与失败都给用户看，
用的是 Pi 的原话。

# 三、顺带修掉的一个**静默**坑

R14 新增的三个动作（`CopyLastAssistant` / `Suspend` / `DequeueMessages`）**没登记**进
`keybindings_manager::parse_action`。后果不是报错而是**静默忽略**：用户在
`keybindings.json` 里写 `"action": "DequeueMessages"`，`parse_action` 返回 `None`，
用户以为改绑了，重启后行为一点没变，而**没有任何东西会告诉他**。已登记并加了 oracle。

# 四、计划文档的 status 字段曾经与事实不符（r2a）

`docs/plans/r2a-compaction-persistence.md` 长期写着「A2 blocked by P0」，而它 §0 的两个 P0
**早已被修掉**：真实 session 文件里 `parentId` 是**链式**的、`toolCall`/`toolResult` 行数实测
27–213；`/compact` 与自动压缩都走 session 层（`session_compact` → `Session::compact` →
`append_compaction`）；resume 的转录由 `build_context_entries` 重建。

**A1–A4 全部交付**，包括 A3（阈值压缩走 session hook 而不是就地改内存；`AgentEvent::Compacted`
被**保留**——它从「没人消费的空信号」变成了「session 层压缩的可观察契约」，被 4 个测试文件断言）。

这份文档现在补了 §5，把「计划文档的 status 字段一旦写下就不会自己更新；它的读者会拿它当事实」
写成了教训。`docs/GOALS.md` §6 与 `docs/plans/parity-with-pi.md` §8 的台账行同步订正。

**测试数 2043 → 2074**（+31）。

### 5. 线上一次 400：长任务直接死掉，零信息

**现象**。用户的 provider 是讯飞星辰 MaaS（`~/.nini/agent/models.json` 的 `xfyun`，
`api = openai-completions`，baseUrl = `https://maas-api.cn-huabei-1.xf-yun.com/v2`，
model = `spark-x2.6`，contextWindow 1048576）。跑一个长任务（`cargo test` 跑了
218 秒、上下文累积很大）之后，nini 报：

```text
[error] provider error: api error (400): request failed: 400 Bad Request
```

**零信息**，任务直接死掉。

**根因不是一处**，是**四个缺陷叠加**（第 6–9 节逐条拆开），另有两件顺手修的
（第 10 节）。四个缺陷里，**只有最后一个是致命的**：HTTP 400 从不触发上下文溢出
压缩重试（缺陷 ④）——其余三个决定的是「为什么这条错误这么难查」。

**黑盒对照**（mock 讯飞服务器：第一次返回真实的 400
`{"error":{"code":10907,"message":"Bad Request"}}`，之后返回正常 SSE；跑编译出来的
二进制）：

| | 请求数 | 请求路径 | 结果 | 退出码 |
|---|---|---|---|---|
| 修复前（HEAD `e2a4299`） | 1 | `/v2/**v1**/chat/completions` | `api error (400): request failed: 400 Bad Request` | 1 |
| 修复后 | 2 | `/v2/chat/completions` | `OK`（自动压缩重试后交付） | 0 |

### 6. 缺陷 ①：`baseUrl` 的版本段被改写（这一条已有条目，这里补上「它为什么是本次故障的一半」）

**现象**：请求路径是 `/v2/v1/chat/completions`——路径本身就是错的。

**根因**：`crates/nini-ai/src/api_url.rs` 的 `chat_completions_url` 只认 `/v1` 结尾，
别的结尾一律被改写成 `.../v1/chat/completions`。OpenAI SDK 是**字符串拼接**
（`baseURL + '/' + 'chat/completions'`），base 里带的版本就是请求要走的版本。

**改法**：末段是 `v` + 数字（`v1` / `v2` / `v3`）就保留它；`v1beta` 与 `vertex`
**不是**版本段，仍走默认 —— 这条规则要认的是用户特意写下的版本，不是去猜一个。

**断言**：`api_url.rs` 新增 2 条单元测试（文件内共 12 条），逐条钉住「`/v2` / `/v3`
保留」与「`v1beta` / `vertex` / `v` / `v2beta/chat` 不算版本段」。

> 这一条的完整记录在下面那个 Unreleased 段（`baseUrl` 的版本段不再被改写成 `/v1`），
> 此处只补它在本次故障里的位置：**请求连对了地方，400 才是真的 400**——否则连
> 「服务端说了什么」都无从谈起。

### 7. 缺陷 ②：HTTP 错误响应体被整个丢弃

**现象**：三个 provider 的非 2xx 分支只做 `format!("request failed: {}", status)`，
服务端 body（真正的原因）被扔掉。用户看到的是**零信息**，而且——

**根因还有第二层**：`crates/nini-core/src/overflow.rs` 的 `is_context_overflow()` 靠
**错误文本**匹配（`OVERFLOW_PATTERNS`），文本没了 → **上下文溢出永远识别不出来**。
这不是两个独立的 bug，是同一个 bug 的两副面孔：丢掉 body 既让人看不见原因，也让
机器看不见原因。

**Pi 的证据**（这一版的所有形状都照着 Pi 0.85.1 抄）：Pi 自己的错误格式就把服务端
原文与供应商错误码放进错误消息 ——
`references/pi-0.85.1/src/api/pi-messages.ts#formatPiMessagesResponseError` 拼成
`${status} ${statusText}: ${message} (${code})`，同文件的
`#createPiMessagesResponseError` 还把原始 body 留作诊断（截到 8192 字节）。
**Pi 从不把 body 扔掉**：错误消息本身就是判据（nini 的 `overflow.rs` 顶部注释引的
`pi-ai/src/utils/overflow.ts:134-162`，Case 1 就是「在错误原文里匹配 overflow 词」）。

**改法**：新增 `crates/nini-ai/src/error_body.rs` ——

* 有界读取 body（**8 KiB**，坏服务器不能把 nini 撑爆）；
* 提取结构化错误消息（`{"error":{"message","code"}}` / 顶层 `message` / `msg` /
  `detail` / 纯文本）；
* **保留数字或字符串错误码**（`10907` 与 `context_length_exceeded` 都要）；
* 剥 HTML（网关的 502 页面不是错误消息，是页面）、脱敏 `sk-…` 凭证、限长 4096 字节。

最终格式：`request failed: 400 Bad Request: Bad Request (code 10907)`。
`fallback` 的 `kind_of()` 摘要也从 `HTTP 400` 改成
`HTTP 400: Bad Request (code 10907)`——原来那里把原因**二次丢弃**了。

**断言**：`crates/nini-ai/tests/error_body_wire.rs`（13 条，wiremock 端到端：
结构化原文 / 数字码 / 字符串码 / 纯文本 / HTML 页 / 空 body / 二进制 body /
凭证脱敏 / 长度上限），`error_body.rs` 的 22 条单元测试，`fallback.rs` 新增 3 条
（`kind_of` 保留原因、不复活提示、无原因时保持短式）。

### 8. 缺陷 ③：空文本 user 消息被序列化成 `content: ""`

**现象**：讯飞对空 content 返回 400 `{"error":{"code":10005,"message":"invalid request"}}`，
整轮丢掉。

**根因**：nini 把 content block 塌成字符串，于是造出了一个 **Pi 永远不会产生的形状**。
Pi 的 user content **永远是 block / parts 数组**：

* `references/pi-0.85.1/src/api/openai-completions.ts#convertMessages`（`:1233-1259`）：
  user content 是 content-parts 数组，从不产生裸空串；
* 同文件 `:1363-1372`：没有内容也没有 tool_calls 的 assistant 轮**被丢弃**；
* 同文件 `:1394-1396`：空 tool result → `"(no tool output)"`；
* `references/pi-0.85.1/src/api/anthropic-messages.ts#convertMessages`（`:1264-1268`）：
  空 user 轮**整轮丢弃**；
* `references/pi-0.85.1/src/api/openai-responses-shared.ts#convertResponsesMessages`（`:206`）：
  没有 block 的 user 消息**整条丢弃**。

**改法**（三条路径各按 Pi 的那一条来）：

| 路径 | 做法 | 为什么不是别的做法 |
|---|---|---|
| OpenAI 兼容 | 空 user 轮保留但发成 `" "`（`EMPTY_USER_CONTENT`） | 丢掉轮次会改消息条数，甚至撞上「`messages` 不能为空」的另一个 400；实测讯飞对 `"   "` 返回 200 |
| Anthropic | 空 user 轮**丢弃** | Pi 就是这么做的（`content: []` 在 Anthropic 侧是 400） |
| Responses | 无 block 的 user 消息**丢弃** | Pi 就是这么做的（`:206`） |

顺带对齐了两处：空 tool result → `"(no tool output)"`；无内容且无 tool_calls 的
assistant 轮 → 丢弃（Pi `:1363-1372` 原话：「Some providers require 'either content
or tool_calls, but not none'」）。

**断言**：`crates/nini-ai/tests/openai_empty_user_message.rs`（11 条）。

### 9. 缺陷 ④：HTTP 400 从不触发上下文溢出压缩重试 —— **「长任务必死」的直接原因**

**根因**：agent loop 有三条错误出口，而**所有 provider 的 HTTP 非 2xx 都走第三条**：

| 出口 | 溢出判定 | 瞬时重试 |
|---|---|---|
| `Some(Ok(StreamEvent::MessageStop { .. }))` | 有（只看 usage） | — |
| `Some(Ok(StreamEvent::Error { message }))` | 有（看文本） | 有 |
| `Some(Err(e))` ← **所有 provider 的非 2xx 都走这条** | **无** | **无** |

→ 真实世界的 400 **永远不经过任何恢复逻辑**。（HTTP 200 但 SSE 里带 error 才走第二条。）
上下文超限恰恰就是 HTTP 400 到达的，所以长任务一超窗就死。

**改法**：

* 抽出公共方法 `recover_from_overflow(...)`，把 MessageStop 分支、StreamEvent::Error
  分支、**新增的 HTTP 分支三处统一**到一套压缩重试语义（一次性上限、
  `begin_auto_compaction()` / `end_auto_compaction()`、
  `AgentPhase::Compacting{reason:"overflow"}`、`retry_after_compaction`）。
  三份拷贝迟早会漂（此前那两份**已经**漂了：一个查了压缩取消、另一个没查；一个先
  发 `Compacted` 再清标志、另一个先清标志再发）——所以这次是**合并**，不是**复制**。
* HTTP 分支里「pop 掉失败的 assistant 轮」必须**条件化**：HTTP 错误不产生 assistant
  消息，无条件 pop 会删掉真实的一轮历史。

**Pi 的证据**：Pi 的压缩重试在
`references/pi-0.85.1/src/session/agent-session.ts#_checkCompaction` →
`#_runAutoCompaction("overflow")`，一次性上限是 `_overflowRecoveryAttempted`。
而 Pi 的判定第一条（`pi-ai/src/utils/overflow.ts:134-162` 的 Case 1）是**在错误原文里
匹配 overflow 词** —— 原文在，Case 1 才可能命中。nini 之前把 body 扔了（缺陷 ②），
于是这一条在 nini 侧**恒不命中**。

#### 9.1 讯飞 10907：一个自然语言 pattern 永远识别不出来的溢出

**这是本轮最关键的事实**：讯飞（讯飞星火 MaaS）的上下文超限 body 是

```json
{"error":{"code":10907,"message":"Bad Request"}}
```

**一个 overflow 词都没有**。现有 `OVERFLOW_PATTERNS`（Pi 逐字抄来的那 9 个词）的
命中率是 **0%**。同一句 `Bad Request` 还对应另外两个码：`10005`（参数非法）与
`10404`（模型不可用）——纯靠自然语言**永远分不开**。

所以 `crates/nini-core/src/overflow.rs` 新增了**供应商错误码通道**
（`OverflowSignals` / `VENDOR_ERROR_CODES` / `lookup_vendor_code` /
`extract_vendor_error_code`）。码表（实测 / 文档来源）：

| vendor | code | 判定 |
|---|---|---|
| iFlytek | 10907 | **Overflow**（上下文超限，实测 2026-11） |
| iFlytek | 10005 | NotOverflow（invalid request，参数非法，实测） |
| iFlytek | 10404 | NotOverflow（No Available Source，模型不可用，实测） |
| OpenAI | context_length_exceeded | **Overflow** |
| OpenAI | invalid_api_key / model_not_found / insufficient_quota | NotOverflow |
| Anthropic | request_too_large | **Overflow** |
| Anthropic | invalid_api_key / overloaded_error | NotOverflow |
| Google | RESOURCE_EXHAUSTED | NotOverflow（是配额 429，压缩会白丢历史） |

判定必须**保守**：不在表里的码一律「什么都不说」；`NotOverflow` 也不否决服务端原文
自己的说法；被限流的请求（429 / 529 / 503）**永远不是**溢出。
旧签名 `is_context_overflow(...)` 保留并委托到新函数（向后兼容）。
**Pi 的两个 pattern 列表原样不动** —— 那是 Pi 的东西，本表是**多出来的**通道。

**断言**：`crates/nini-core/tests/overflow_http_400.rs`（10 条：HTTP 400 走压缩
生命周期并重试；10907 被认成溢出；10005 / 10404 **不得**被认成溢出；被限流的请求仍
不是溢出；非溢出的 400 保留服务端原文并附上行动建议；恢复只做一次），
`overflow.rs` 新增 7 条单元测试（文件内共 12 条）。

### 10. 顺手修的两件：瞬时错误不重试；提示语分层

**瞬时错误**。`Some(Err(e))` 分支此前**一次都不重试**：429 / 500 / 502 / 503 / 504 /
529 死在第一次 —— 而这个文件自己写着「529 与 503 一样瞬时」。补上
`is_transient_status()`（408 / 429 / 全部 5xx 含 529）与
`is_transient_provider_error(status, text)`：**状态码已知则状态码拍板**；仅
`status == 0` 的网络级失败才回落到文本判定 `is_retryable_error`。
4xx **不重试** —— 即使 body 里写着 "timeout"（那是客户端要改的请求，重发只是烧
重试预算）；5xx / 429 / 408 **一律重试** —— 即使 body 是空的（空 body 正是 503 最
常见的形状）。两条错误出口共用 `begin_transient_retry(...)`。

**提示语分层**。provider 层只放**事实**（状态码 + 服务端原文 + 错误码），
**不猜原因**；agent 层放**行动建议**（`/compact`、缩小任务、换大窗口模型）。原先两层
各加一段提示：既重复，又**误导** —— provider 那段把上下文超限说成「空 user message /
model id 错」，而线上那次 400 的真实原因恰恰是上下文超限（讯飞 10907）。

**断言**：`crates/nini-core/tests/provider_http_retry.rs`（9 条）。

### 11. 差距台账的变化

台账从 49 条变成 56 条：`open` 7 → 7，`fixed` 34 → 40，`fake` 5 → 6，
`blocked-owner` 3 → 3，可机器判定 36 → 43。（「更新前」= HEAD `e2a4299` 加上上一轮
未提交的 **B26**；HEAD 本身是 48 条 / open 7 / fixed 33 / fake 5 / blocked-owner 3 /
可机器判定 35。）

| | 总数 | open | fixed | fake | blocked-owner | 可机器判定 |
|---|---|---|---|---|---|---|
| 更新前 | 49 | 7 | 34 | 5 | 3 | 36 |
| 更新后 | 56 | 7 | 40 | 6 | 3 | 43 |
| 本轮文档收尾后 | 56 | 1 | 40 | 6 | 9 | 43 |
| **owner 拍板后（最终）** | **56** | **1** | **45** | **10** | **0** | 43 |

「本轮文档收尾后」这一行是收尾时才落的：6 条原本 `status=open` 的条目
（B21 / B22 / B24 / B25 / C3 / C4）**自己的 `exit_criterion` 就写着「要先有 owner
决策」**——状态字段与自己的判据互相打架，那本身就是一条要修的缺陷。已改成
`blocked-owner` 并各自挂上决策号（C3 → **R5**；B21 / C4 → **R11**；B22 → **R12**；
B24 → **R13**；B25 → **R14**）。**open 只剩 D5**，因为它的 `exit_criterion` 明写
「在此之前本条保持 open」。总数不变（56），变的只是状态口径。

（A 类仍是 9 条 —— **只减不增**；本轮新增的七条全在 B 类。）

| id | 状态 | 是什么 |
|---|---|---|
| **B27** | fixed | HTTP 错误响应体被整个丢弃（§7） |
| **B28** | fixed | HTTP 400 从不触发上下文溢出压缩重试（§9） |
| **B29** | fixed | 空文本 user 消息被序列化成 `content: ""`（§8） |
| **B30** | fixed | HTTP 路径不重试瞬时错误（§10） |
| **B31** | fake | 供应商错误码通道是 **nini 独有**的能力 —— Pi 同样识别不了讯飞的 10907，所以它不是「补 Pi 的欠账」，而是有意增强；登记为伪差距是为了说清它**要人来养**（厂商改码就得改表） |
| **B32** | fixed | 溢出恢复的一次性上限**永不复位**：Pi 在成功的 assistant 轮之后复位（§13 的 W5） |
| **B33** | fixed | Anthropic 侧 assistant 轮的空白 text 未过滤：nini 会发出 Anthropic 会拒的形状（§13 的 W6） |
| **A2** | fixed（更正） | 此前写「**两条**溢出路径都发 Compacting 相位」——台账写窄了：agent loop 共有**三条**错误出口，第三条（HTTP 错误出口）**从未**有压缩生命周期，长任务在它上面直接死掉。标题与 oracle 随之更正 |

`B27`–`B30` 都是**真差距**（Pi 有 / nini 无，或两边行为不一致），不是伪差距。
每一条的 `nini_state` 都指向真实存在的代码符号（`crates/nini-core/tests/ledger_anchors.rs`
守着这条规矩），判据都是**一条命令 + 一个退出码**。

### 12. 这一版没有解决的 / 留给 owner 的

* **B31 的码表要人来养。** 供应商改码就得改表，而 Pi 那边不用管 —— 这是 nini 独有的
  维护负担。本轮只登记，不做「自动发现错误码」这种过度设计。
* **`request_too_large`（Anthropic）与 `context_length_exceeded`（OpenAI）没有在本轮
  实测**，码表里标的是**文档来源**。等哪天真的撞上，再补实测记录。
* **讯飞 10907 的判定只在实测里成立过一次**（2026-11）。厂商改语义（把 10907 挪作
  他用）不会有任何测试变红 —— 这是**外部依赖的漂移风险**，只能靠人盯。
* **`baseUrl` 的版本段规则目前只覆盖 OpenAI 兼容路径**（`chat_completions_url`）。
  Anthropic / Responses 两条路径的版本段仍按各自 SDK 的拼接口径处理（`/v1/messages`
  等），本轮**没有**动它们 —— 它们不是这次的故障面，且 Pi 那边同样是固定拼接。
* **owner 决策一条都没有新增。** 这一轮不需要 owner 拍板：B7（语法高亮）、B9
  （provider 覆盖面）、D5（provider/model 级字段）仍是 `blocked-owner`，状态未变。
* **独立审查留下一条没修的（W8）：厂商错误码查表不看厂商。**
  `crates/nini-core/src/overflow.rs` 的 `lookup_vendor_code` 只比**码值**，不看这个
  错误来自哪个 provider —— 所以**别的厂商**拿 `10907` 报一个与上下文毫无关系的错时，
  nini 会照样压缩历史。要修得让 provider 层把厂商身份一路带下来（表从「一维码表」
  变成「按厂商选表」），那是另一轮的事；本轮刻意不做这种过度设计，**如实记在这里**。

### 13. 独立审查后的修复：2 个 Critical、9 个 Warning，外加一次端到端回归

上一节的主体修复写完之后，另有一个 agent 做了一次**独立审查**（它实际做了变异验证：
把实现改坏，看断言会不会红）。它抓到了 2 个 Critical 与 9 个 Warning——其中两个
Critical 都是**「本轮要修的 bug 被原样装回去，而测试仍然全绿」**，这类缺陷比没写
测试更坏，因为它让人以为这里有保护。测试数 1965 → **1997**（+32）。

#### 13.1 Critical ①：「裸 5 位数字回落」误判溢出

`crates/nini-core/src/overflow.rs` 的 `extract_vendor_error_code` 有一级兜底正则
`\b(\d{5})\b`：它把错误消息里**恰好等于码表数值**的 5 位数字当成厂商错误码。

实测：`invalid request id 10907` → 被读成讯飞的上下文溢出码 → 判成上下文溢出 →
**真的压缩历史并落盘** → 压缩后重发**同样被拒** → 服务端真正的原话（"invalid
request id"）被固定句覆盖掉。

修法：只认**带 label** 的码——`(code 10907)` / `"code":10907` / `code=10907`；
删掉裸数字与无 label 括号两级兜底。

**关键证据**：那两级兜底**对主路径是多余的** —— provider 层本来就渲染成
`(code 10907)`，删掉后 10/10 测试仍全绿。也就是说，它们从头到尾只制造过假阳性，
一次真阳性都没有。

#### 13.2 Critical ②：测试没钉住「压缩后重试用的是压缩后的历史」

原实现只断言 provider 被调用了 2 次，而测试用的 provider 把 `Request` 整个丢掉 →
把 `self.messages = result.messages.clone();` **原样改坏**（即把本轮要修的 bug 装
回去）后，**19 条测试仍全绿**。

修法：provider 记录每次请求的**消息内容**（按角色 + 块渲染成一条字符串），断言第二份
请求与第一份**不是同一份历史**（`the_retry_carries_a_different_history`）。实测：把
实现改坏之后，该文件 6 条变红。

#### 13.3 审查报出的 9 个 Warning

| | 是什么 | 修了什么 |
|---|---|---|
| **W1** | **5xx 也会触发压缩**：500 / 502 / 504 不在 `NON_OVERFLOW_PATTERNS` 里 → 服务端故障被当成上下文溢出 → **改写历史** | 按**状态码分流**：400 / 413 查溢出；408 / 429 / 5xx 走瞬时重试；其它 4xx 直接报错；`status == 0`（网络级失败）才走文本判定 |
| **W2** | **读错误体没有时间上限**（**新引入的行为回退** —— 修复前不读 body、错误立刻返回）：`Client::new()` 默认无 timeout，`response.chunk().await` 无 deadline，服务端返回 400 但不结束 body → 请求**永久挂死**（实测挂住 > 30s） | `tokio::time::timeout(3s, …)` 包住读体，超时降级成普通的 `request failed: 400`；client 加 `connect_timeout(10s)`；**刻意不设**客户端级总超时 —— 那会杀掉 SSE 流式响应 |
| **W3** | 恢复失败分支丢掉服务端原话 | 拼上 `(server said: …)` |
| **W4** | 400 在转录里显示两遍（`AgentEvent::Error` + 终态 `Err` 各一份，TUI 又把相邻行合并） | 只报一次（留终态 `Err` 那一份） |
| **W5** | `overflow_recovery_attempted` 永不复位：Pi（`references/pi-0.85.1/src/session/agent-session.ts:697-699`）在成功的 assistant 轮后复位，nini 没有 → 长任务里第二次溢出就不肯再压了 | 按 Pi 复位（登记为台账 **B32**） |
| **W6** | Anthropic 侧 assistant 轮的空白 text 未过滤（Pi 在 `references/pi-0.85.1/src/api/anthropic-messages.ts:1276-1330` 对 assistant 轮同样 `if (block.text.trim().length === 0) continue;`，`blocks.length === 0` 则整轮丢弃）。nini 只过滤了 user 轮 → 会发出 `{"role":"assistant","content":[{"type":"text","text":""}]}` 这种 Anthropic 会拒的形状 | assistant 轮也过滤（`tool_use` / `tool_result` 永不被过滤）（登记为台账 **B33**） |
| **W7** | `{"code":10907}` 这种 body 丢码 | 消息找不到时回落到顶层 code，并保持 `(code X)` 形态 |
| **W8** | 厂商码查表**不看厂商** | **没修**（见第 12 节的「留给 owner 的」） |
| **W9** | fallback 耗尽摘要被二次解析成溢出码 | 只从 `ProviderError::Api` 读厂商码 |

#### 13.4 端到端 e2e 抓到的、审查没抓到的回归（这一条是本轮最有价值的部分）

修 Critical ② 时引入的「压缩后历史**必须变小**才允许重试」这个硬否决是**错判据**：
摘要在历史**极小**时可能比原文**更长**。实测（mock 讯飞 400/10907）：

| | mock 收到请求数 | 退出码 | 输出 |
|---|---|---|---|
| 带错判据的版本 | 1 | 1 | `… did not make it smaller (5 → 83 bytes) …` |
| 修正后 | 2 | 0 | 正常交付 |

→ 「压缩没生效」的正确判据是**压缩前后的历史内容逐字相同**（内容指纹，忽略
timestamp），不是「变小了」。修正后新增小历史场景的回归测试
（`a_small_history_is_still_compacted_and_retried`：压缩后的历史**更长**，仍然必须
重试）。

#### 13.5 这一轮新增/改写的断言

* `crates/nini-core/tests/overflow_http_400.rs`：10 → **19 条**
* `crates/nini-core/tests/overflow_recovery_parity.rs`（**新增**，6 条）
* `crates/nini-ai/tests/anthropic_blank_blocks.rs`（**新增**，5 条）
* `crates/nini-ai/tests/error_body_timeout.rs`（**新增**，3 条）
* `crates/nini-core/src/agent.rs` / `crates/nini-core/src/overflow.rs` /
  `crates/nini-ai/src/anthropic.rs` / `crates/nini-ai/src/error_body.rs` 的单元测试

#### 13.6 台账

本轮审查里**两条**是真差距（Pi 有、nini 无），关掉并登记：**B32**（§13.3 的 W5）与
**B33**（§13.3 的 W6）。其余的审查项是 **nini 自己的正确性问题**，不是与 Pi 的差距，
因此**不登记** —— 台账记的是「与 Pi 的差距」，把内部健壮性改进塞进去会让这张表失去
意义。台账 54 → 56 条，`fixed` 38 → 40，可机器判定 41 → 43。



**`chat_completions_url` 认得任何版本段了**（`crates/nini-ai/src/api_url.rs`）。此前只有
`/v1` 被当作「base 已经带版本」，别的结尾一律被改写成 `.../v1/chat/completions`。
OpenAI SDK 是**字符串拼接**（`baseURL + '/' + 'chat/completions'`），base 里带的版本
就是请求要走的版本 —— 于是用户照着自己网关的文档写 `.../v2`，请求却被发到了
`.../v2/v1/chat/completions`，一个 404，且没有任何提示说 URL 被改写过。

规则现在是：末段是 `v` + 数字（`v1` / `v2` / `v3`）就保留它，不是就照旧补 `/v1`。
`v1beta` 与 `vertex` **不是**版本段，仍然走默认 —— 这条规则要认的是用户特意写下的
版本，不是去猜一个。

**`--model` 认 `NINI_MODEL`**（`crates/nini-cli/src/main.rs`），与 `--provider` 的
`NINI_PROVIDER` 对称。此前 provider 能从环境变量选，模型不能：裸跑 `nini` 时
`--model` 的默认值总是赢过 settings 文件，用户自己的 provider 没有一条路能让
`nini` 开口说它的话。

### 14. models.json 的字段真正被解析与承载（D5 剩余承载，2026-11-06）

本轮把上一轮台账里 D5 仍缺的字段，在**解析层 + provider 构造路径 + 模型面**上真正承载起来（全部是加法，不改任何既有解析行为）：

- **解析层**（`crates/nini-core/src/settings.rs`）：`ProviderConfig` 的 `oauth`（Pi 只接受 `Literal("radius")`，nini **没有 OAuth 实现、也没有 radius provider**，所以**只读 + 显式提示**、不静默丢弃）、`model_overrides`（按模型 id 的覆盖记录）；`ModelConfig` 的 `api` / `thinking_level_map` / `sampling_params` / `compat`；新增 `ThinkingLevelMap` 类型（`model-config.js:46-55`）。`ModelOverride` / `ModelCost` / `ModelCostTier` 补成 Pi `ModelOverrideSchema` 的完整形态。
- **消费层**（`crates/nini-cli/src/provider_factory.rs`）：provider 级 `model_overrides` 按 Pi 语义合并进 per-model 覆盖表（`thinkingLevelMap`/`samplingParams` 是**合并**、`headers`/`compat` 是**覆盖**，引用 `provider-composer.js:277-281` 与 `304/314`）；`oauth` 给出**显式提示**；模型级 `compat` 经 `compat_for` 真正落到请求体。
- **模型面**（`crates/nini-core/src/model_runtime.rs`）：`ModelSpec` 新增 `compat` / `thinking_level_map` / `sampling_params`；`user_model_specs` 按 Pi 优先级填（模型级 `api` 优先，`model-config.js:142` + `provider-composer.js:49`）；模型级字段此前被 serde **静默丢弃**，现在被承载。

测试数 **1878 → 2074 → 2097**（本轮 +18：解析层 +6、消费层 +8、模型面 +4）。README 徽章/正文与 CHANGELOG 顶部同步为 2097（门禁要求对外声明与实测精确相等）。

**仍缺、不冒充支持**：provider 级 `oauth` 无实现（R4 凭据 env-only、R5 无 radius）——已读 + 提示，能力仍缺；model 级 `cost`（计价展示是产品决定，不在本轮范围）；Pi 口径差异②（同名内置 provider 的 stream 优先级）需单独设计轮。


## v0.17.0 — provider/model 级配置真的生效（D5）+ 取回排队消息（R14）+ 计划状态订正

2100 tests, all green.

这一版做三件事，**都是把「说出去的比做到的多」纠回来**：

1. **D5 的可实施部分：用户写在 `models.json` 里的 provider/model 级字段，此前被 serde 直接丢掉**，
   现在真正接到请求上。载体落在 **provider 构造**上（不在 `Request` 上，理由见下）。
2. **R14 的最后一项：把排队的消息取回编辑器**（`app.message.dequeue`，Pi 的 `Alt+Up`）。
3. **订正一份计划的 status 字段**：`docs/plans/r2a-compaction-persistence.md` 长期写着
   「A2 blocked by P0」，而它 §0 的两个 P0 **早已被修掉**；A1–A4 全部交付，其中 A3 的
   `AgentEvent::Compacted` 被**保留**（它从「没人消费的空信号」变成了「session 层压缩的可观察
   契约」，4 个测试文件断言它）——这是比原计划更好的设计。

**载体为什么落在 provider 构造上，而不是请求上**：`nini_core::provider::Request` 有 **30 个构造点**、
**没有一个**用 `..Default::default()`，其中 **20 个在 oracle/测试文件里**。给 `Request` 加字段会
**打破 20 个 oracle 的构造点**，而项目的纪律是「oracle 只能引用修复前后都存在的 API；接口会变的
修复，oracle 必须走签名不变的更高层入口」。所以载体落在 provider 上，`Provider` trait **一行未改**。

测试数 1878 → **1997**：TUI 轮 +14，本轮主体 +73（新增测试文件
`crates/nini-core/tests/overflow_http_400.rs`（10 条）、
`crates/nini-core/tests/provider_http_retry.rs`（9 条）、
`crates/nini-ai/tests/error_body_wire.rs`（13 条，wiremock 端到端）、
`crates/nini-ai/tests/openai_empty_user_message.rs`（11 条），
外加 `error_body.rs` / `overflow.rs` / `fallback.rs` / `api_url.rs` 里的单元测试），
**独立审查后的修复 +32**（第 13 节：`overflow_http_400.rs` 10 → 19 条，
新增 `crates/nini-core/tests/overflow_recovery_parity.rs`（6 条）、
`crates/nini-ai/tests/anthropic_blank_blocks.rs`（5 条）、
`crates/nini-ai/tests/error_body_timeout.rs`（3 条），
外加 `agent.rs` / `overflow.rs` / `anthropic.rs` / `error_body.rs` 里的单元测试）。


## v0.16.0 — 把台账里剩下的三条真差距关掉：`!cmd` 边跑边出、工具「执行开始」的时机、三个符号的接线

1850 tests, all green.

> 这一版做的不是「加功能」，是**把差距变成可判定的断言**。台账从 44 条到 45 条：
> `open` 8 → 5，`fixed` 29 → 33。关掉的是 B4a（`!cmd` 不可中止、不流式、阻塞 UI）、
> B20（串行模式下工具事件的时机）、D1（三个「已就位但没接线」的符号）、B8
> （mermaid 的**明确降级占位**）；新登记一条 B22（mermaid 的**真图**渲染仍未做）。
> 剩下的 5 条 `open` 与 3 条 `blocked-owner` 在最后一节**逐条**列出来，每一条都写着
> 它为什么还在——其中 3 条要 owner 拍板，不是「还没做」。

### 1. B4a：`!cmd` 边跑边出、Esc 杀整棵进程树、不再卡住 UI

`!cmd` / `!!cmd` 此前**同步跑在 UI 事件循环线程上**。三件事同时坏掉：命令跑完之前
**不重绘、不出输出**（用户盯着一个静止的界面）；`Esc` **够不着它**（`EscapeTarget`
的五态里没有「bash 正在跑」）；命令期间**整个 TUI 无响应**。

Pi 是**边跑边出、Esc 可中止**（`references/pi-0.85.1/src/ui/interactive-mode.ts:2855-2856`
的 `abortBash` 与 `:6535-6538` 的逐 chunk 追加）。

这一版：

* `crates/nini-tools/src/bash_runner.rs` 新增 `run_streaming(cmd, cwd, timeout,
  on_chunk, cancel)`：procgroup `setsid` 起子进程，stdout/stderr 各一条 pump
  线程按 4 KiB 读并回调，等待循环 20 ms 轮询 `cancel` 与超时（命中即
  SIGTERM → 200 ms → SIGKILL，**整棵进程树**）。**没有引入 tokio**——runner 是
  同步模块，为它拉一个 reactor 会在测试里 panic。
* `crates/nini-tui/src/state.rs` 新增 `EscapeTarget::Bash` 与
  `RunState.bash_job: Option<BashJob>`：作业的 id、取消标志、已累计输出、`!!`
  隐私标记、命令，以及**作业开始前的 Escape target 与状态栏文案**，都在这一个
  字段里。
* `crates/nini-tui/src/runtime.rs`：UI 路径起后台作业并**立刻返回**，collector
  线程逐块写进同一条转录行，并用**既有的 watch 重绘通道**叫醒事件循环（不轮询、
  不睡 UI、不新增 timer）；API 路径起**同一条**作业，等待期间**放掉状态锁**，
  否则观察者看不到中间块，那就不是流式。
* Esc → `AbortBash`：只抬作业自己的取消标志并 `killpg`，**不碰**回合的
  `abort_signal` / `mode` / 队列（Pi 的 `abortBash()`）。
* **不串台**：每个回调带作业 id，`append_bash_chunk` / `finish_bash_job` 在
  **持锁读 `bash_job.id` 的同一临界区**里比较，对不上就丢弃——迟到的完成回调
  不可能清掉新作业的守卫（v0.15 的 A1 教训）。
* 结束时**恰好一条** `bashExecution` session 记录（完整输出，不是最后一次
  chunk），`/resume` 仍能回放；`!cmd` 进模型上下文、`!!cmd` 不进的边界不变。

**与 Pi 的一处有意差异（登记在台账 B4a）**：Pi 的 Esc 阶梯是 `isStreaming` →
`isBashRunning` → `isBashMode`，即**回合优先**；nini 把 `isBashRunning` 提到回合
之前——命令活着时 Esc 只杀命令。理由是 B4a 自己的判据「Esc 能中止正在跑的
`!cmd`」在 Pi 的顺序下**不成立**（回合还活着时 Esc 够不着命令）。这条差异由
断言钉住，不许无声漂移。

断言：`crates/nini-tui/tests/b4a_bash_stream.rs` 9 条（流式用**时间点**断言，不是
只看最终结果；中止后 1.5 s 内出现 `…(aborted)` 且作业被清空；Esc 不误伤回合；
session 恰好一条记录；超时标记；迟到的回调动不了新作业；第二条命令被拒）。

### 2. B20：工具「执行开始」的事件时机

nini 只有**模型流**里的开始事件（`AgentEvent::ToolCallStart`），模型把这一批工具
调用吐完时就发完了，于是**一批工具的 start 全部排在任何结果之前**。

Pi 有**两个不同的时刻**：「模型说我要调它」与「**真的要执行了**」
（`tool_execution_start`）。快照里读得到两者的顺序
（`references/pi-0.85.1/src/loop/agent-loop.ts`）：

* **并行分支**（:487 `executeToolCallsParallel`）：循环里逐个先发 start，执行塞进
  数组，最后 `Promise.all` 一起跑 → **所有 start 在任何 end 之前**；
* **串行分支**（:431 `executeToolCallsSequential`）：`await emit(start)` 在**每个
  工具的循环体里** → **start 与 end 交错**：`start(A), end(A), start(B), end(B)`。

nini 两个分支都走同一个 worker 池（串行时 `parallelism = 1`），所以发出点按模式
分开：并行时在**推任何 future 之前**把整批 start 全 yield 出来；串行时每个调用
**被 dispatch 的那一刻**才 yield——于是顺序就是 Pi 的交错顺序。

TUI 侧真的用上了这个事件：`UiState::executing_tools: HashSet<String>` 记住正在
执行的工具 id，渲染按 id 查它——排队/已结束仍是 `▸ `（**不变**，既有快照与既有
测试的期望值一个都没动），**正在执行**是 `» `。于是串行批次里用户能一眼看出
agent 此刻坐在哪个工具上，那正是这个事件存在的意义。

状态放在 `UiState` 而不是 `TranscriptLine::ToolCall` 上：后者被十几处结构体字面量
构造（测试里也有），加字段会把整个 crate 的改动面拉大，而「正在执行」本来就不是
那一行的内容。

断言：`crates/nini-core/tests/tool_execution_events.rs` 5 条（串行批次断言**下标
关系** `idx(start(A)) < idx(result(A)) < idx(start(B))`；并行批次两个 start 都排在
任何 result 之前；模型流的 start 仍排在所有执行开始之前；id 一致；serde tag）+
`crates/nini-tui/tests/b20_tool_execution_events.rs` 2 条（帧文本断言两种画法
**不同**且写死，执行标记跟随调用而不是行号）。

### 3. D1：三个「已就位但没接线」的符号接进运行时

D1 的判定书里写着：「三个『做』的符号已就位，但还没接线进运行时……**接线完成前
本条不得标 fixed**」。已就位的三个符号有 8 条测试，但那 8 条测的是**积木**——
没有任何一条证明运行时**真的调用**了它们。这一版把三者接上，并补上证明接线的
断言。

* **终端标题**（Pi 的 `updateTerminalTitle`，`interactive-mode.ts:1020`）：形状是
  `<产品> - <会话标识> - <cwd basename>`；nini 没有「会话名」，用 session id 近似，
  没有会话时退化成 Pi 的第二形态。新增 `update_startup_title(shared, write)`——
  **写入器是注入的**（TUI 运行期 stdout 归渲染器所有，测试一个字节都不落终端），
  真 sink 是 crossterm 的 `SetTitle`（OSC 2，不是文本）。在
  `EnterAlternateScreen` **之后**调用。
* **tmux 键盘检查**（Pi 的 `checkTmuxKeyboardSetup`，`:1161`）：nini 把 **Alt+Enter**
  绑成 followUp，而 modified Enter 正是 tmux 会吃掉的东西——用户敲了 Alt+Enter，
  什么都没发生，那条 follow-up 就**静默丢了**。警告只走 `push_notice` 进**转录**
  （TUI 运行期转录是唯一的用户可见通道，直接写终端会盖在画好的帧上）；
  `NotApplicable` / `Ok` / `Unknown` **一个字都不说**（Pi：读不到的设置不警告）。
* **资源诊断**（Pi 的 `formatDiagnostics`，`:1589`）：nini 的 skills 加载器此前把
  同名碰撞的**落败者直接丢掉**。现在 `LoadSkillsResult` 带 `collisions`，每个
  落败者都被记下来（路径是真正读过的 `SKILL.md`），CLI 在加载处用
  `format_diagnostics` 打到 stderr（启动期，TUI 还没接管屏幕；没有诊断就一个字都
  不打）。依赖方向不变：碰撞信息住 nini-core，映射在 nini-cli。

断言：`crates/nini-tui/tests/d1_startup_wiring.rs` 9 条（含一条**源码级**断言：
`include_str!` 读 `runtime.rs`，断言它**真的调用了**那两个函数——真正的 `run()` 在
TTY 后面，测试够不着，这是唯一能证明「符号不是死的」的办法）+
`crates/nini-core/tests/skill_collision_precedence.rs` 5 条。

### 4. B8：mermaid 的**明确降级占位**（不是对齐）

Pi 把 mermaid 接进转录（`interactive-mode.ts:131` / `:439` / `:2025`），设置项是
`markdown.mermaid: off | final | streaming`（默认 `streaming`）。

**但 `components/mermaid.ts` 不在参考快照里**——Pi 真正的画图代码读不到，它的盒形、
配色、截断规则**无法从快照验证**；nini 也没有 mermaid 布局引擎（没有图布局、没有
节点标签的文本测量），这一轮**不加任何依赖**。

所以交付的**不是对齐**，是一个说清楚「这里是一张图、本机不画」的占位块：首行给出
图种（`◇ mermaid · flowchart`），第二行直说没画，正文是源码**逐行保留**、可复制、
给了宽度就按宽度截断（**没有一行会消失**）。模式这一侧对齐的是**设置**而不是
渲染；`Off` 必须**逐字节**走回原来的代码块路径。

断言：`crates/nini-tui/tests/b8_mermaid_block.rs` 10 条（含一条「`Off` 的输出与写死
的旧代码块渲染逐行相等」——防回归的关键）。

**真图渲染仍未做**，单独登记为 **B22**：那需要一个布局引擎（以及引哪个），要先有
owner 决策。

### 5. 顺带修掉的三个缺陷

* **`install.sh` 的 trap 吞掉了真正的错误**：临时目录是 `download_and_install` 的
  **local**，下载失败时 `set -e` 从函数内部退出，函数的局部作用域先没了，trap 于是
  撞上 `set -u` 报 `tmpdir: unbound variable` 并死掉——用户看到的是「unbound
  variable」，**真正的原因（下载失败/404/无网络）被吞掉了**，退出码也不对，临时
  目录还泄漏。改成全局 `NINI_TMPDIR` + 具名 trap，下载失败时先打印**带 URL 的**
  错误再 `exit 1`。
* **`--skill` 的优先级与它自己的帮助文本相悖**：`load_skills_from_paths` 的注释写着
  「显式指定的 skill 赢下同名碰撞」，帮助文本写着 "Overrides automatic skill
  discovery"——**两处都说显式的赢**，但代码是反的：用户**点名**的
  `--skill path/to/SKILL.md` 输给同一次调用里另一个**目录**里的同名 skill。D1 的
  碰撞报告会让这件事对用户可见（「你点名的那个 skill 被跳过了」），所以代码改成
  与两处声明一致。
* **`/export --include-thinking` 是个不存在的 flag**——而导出器里的注释写着
  「Users can re-export with --include-thinking if they want it」。全仓 grep
  `include-thinking` **只命中那条注释自己**：注释在承诺一个用户敲不出来的选项，
  而导出物**永远**丢掉 thinking 内容（Pi 的导出保留它）。这一版把 flag 真的做
  出来（可与路径同时给、顺序随意；thinking 内容按 HTML 转义——它是模型输出）。
  默认口径**不变**（仍省略，那是有意的产品决定，登记为伪差距 **B23**）。
  这条是跑 `scripts/gate.sh --full` 的导出对照时撞出来的：那一格「thinking」恒红，
  原因是 nini 默认省略而 Pi 默认保留——**oracle 没读这个开关**，本轮**没有去改
  oracle**（不许为了让门禁变绿而改判定）。

### 6. 台账现在长什么样

`scripts/parity-gap.py`（机器台账的唯一出口）：

| | v0.15 | v0.16 |
|---|---|---|
| 条数 | 44 | 46 |
| `open` | 8 | **5** |
| `fixed` | 29 | **33** |
| `fake` | 4 | **5**（新登记 B23） |
| `blocked-owner` | 3 | 3 |
| 可机器判定 | 30 | **34** |

### 7. 还在的（逐条：为什么还在）

**`open`（5 条）**

| id | 级别 | 为什么还在 |
|---|---|---|
| B21 | P2 | 工具级 `executionMode` 的**声明通道**：Pi 靠扩展注册来声明，nini 没有运行时扩展系统（`crates/nini-ext` 写着 NOT WIRED）——缺的是**承载主体**，不是判定逻辑 |
| B22 | P3 | mermaid 的**真图**渲染：需要布局引擎，且 Pi 的实现不在快照里，「对齐 Pi 的画图」无从验证——**要 owner 先拍板引不引引擎** |
| C3 | P2 | 投入单侧化：provider / 成本层长期无人推进（与 B9 同源，B9 要 owner 拍板） |
| C4 | P2 | 扩展层能力缺口：nini 的 Tool 能贡献 prompt，但不能贡献自己的渲染、流式更新与 signal——**要 owner 先决定要不要做扩展兼容** |
| D5 | P3 | Pi 的 provider / model 级字段（oauth、headers、authHeader、modelOverrides、cost、samplingParams、thinkingLevelMap…）在 nini 侧无承载点 |

**`blocked-owner`（3 条）**：B1（`/clone` 的语义：Pi 是 fork-at-leaf 并切到新
session，nini 只复制 JSONL 文件，**要 R10 拍板**）、B7（语法高亮：**要 R9 拍板**）、
B9（provider 覆盖面：**要 R5 拍板**）。

这 8 条**都不是「还没人做」**：每一条要么缺一个承载主体，要么缺一个 owner 决策，
要么缺一个布局引擎。台账把缺什么写在了每一条的 `nini_state` 里。

## v0.15.0 — 批次级工具执行模式：对齐的是**这一层**，不是「与 Pi 完全一致」

1803 tests, all green.

> 复审后补了一条**黑盒端到端** oracle：差分 oracle 的 nini 侧是用测试内的
> 环境变量切模式的，根本没经过 CLI —— 「用户敲的 `--tool-execution sequential`
> 真的让工具一个一个跑」一直没有端到端证据，而 v0.14 恰恰栽在「CLI flag 被
> 丢弃时全仓测试仍然全绿」上。`scripts/e2e-tool-execution-cli.sh` 跑**编译出来的
> 二进制**，用墙钟耗时判并发度。实测反向变异都会让它红：把 CLI flag 丢弃、
> 去掉批次级降级判定、mock 不再记录工具结果数。
>
> 黑盒 oracle 的**阈值也归中点管**：`MID = (K+1)×S/2`，而不是拍脑袋的倍数 ——
> 真值是 `S+开销` 与 `K×S+开销`，中点让「机器慢 → 假红」与「变异 → 假绿」
> **同时**余量最大（K=4、S=1s 时余量 1.5s，实测开销 ≈ 40ms）。**墙钟阈值也能被
> 放宽到永不失败**，所以它与差分 oracle 的判据一样由
> `crates/nini-core/tests/oracle_criteria.rs` 逐字钉住。

上一版的标题写的是「工具**执行阶段**的并发度与 Pi 0.85.1 对齐」——那句话太宽，
reviewer 抓过。这一版把话说死：**对齐的是「批次级」工具执行模式**；**没有**对齐
的有两件事，一件是缺一个承载主体，一件是事件时机。两件都登记在台账里，不含糊。

### 对齐了什么：批次级 `toolExecution`

Pi 的这个旋钮在 **SDK 的 agent config** 上：`config.toolExecution`，取值
`parallel`（默认）或 `sequential`，判定的落点是
`references/pi-0.85.1/src/loop/agent-loop.ts:420`（`config.toolExecution ===
"sequential"` 或本轮任一工具声明 sequential → **整批**降级为串行）。Pi 的 CLI 与
settings 里**没有**这个开关——0.85.1 快照里 `toolExecution` 只出现在 agent loop
的两处。

nini 现在有同一个开关的三个入口：

- `--tool-execution parallel|sequential`：命令行；非法值直接报错退出（退出码 2），
  消息里写明合法值；
- settings.json 的 `tool_execution` 键：**nini 自己的键**（Pi 0.85.1 的 settings
  里根本没有它；**规范拼写是蛇形**，与 nini 其它 settings 键一致，
  `toolExecution` 作为**别名**也读——与 `maxIterations` / `maxParallelTools` 同款）；
- 默认 `parallel`——没人声明时，两边跑法一样。

三扇装配门（TUI、`nini demo`、`nini -p`）**都**带上它。上一轮出过「TUI 里有、
`-p` 里没有」的事故（`crates/nini-cli/src/demo.rs` 的注释还记着它），所以这一轮
每扇门各有断言，缺一扇就红。

判据是差分 oracle：`scripts/e2e-tool-execution.sh` 让 nini 与真 Pi 0.85.1 跑
**同一个剧本**（K 个工具调用），三条断言同时成立——

1. Pi 侧并发峰值 == 1（Pi 的两个独立证据：自报峰值与重叠区间数，互相一致）；
2. nini 侧并发峰值 == 1；
3. **对照组**：parallel 模式下**两侧**峰值都 == K。

第三条不是凑数：没有它，「nini 永远峰值 1」也能骗过第二条。K 只有一个来源，
脚本会核对 nini 侧报出的调用数，防止两侧剧本漂移。

settings 那边有一个**既有行为**本轮不为新键破例：**一个非法值会让整个
settings 文件被忽略**（与 `maxIterations` 同款）。

### 明确**没有**对齐的两件事

1. **工具级 `executionMode` 的声明通道**（台账 **B21**，open）。Pi 的扩展工具
   可以在自己的定义里写 `executionMode`
   （`references/pi-0.85.1/src/ext/types.ts:479`），声明「这个工具必须一个一个
   跑」。nini 没有运行时扩展系统（`crates/nini-ext/src/lib.rs` 写着 NOT WIRED，
   CLI 明确拒绝 `--extension`），所以**没有工具能声明它**。这不是「还没做」，是
   缺一个承载主体。两边的**默认行为因此一致**：Pi 的 8 个内建工具无一声明
   executionMode，谁都没声明，所以两边都不降级。
2. **串行模式下的工具事件时机**（台账 **B20**，open）。Pi 的串行分支逐个工具先
   发「执行开始」、执行完再发结束，所以 start 与 end **交错**；nini 只有模型流里
   的开始事件，一批工具的 start 会**全部**排在任何结果之前。修它要新增事件类型
   并改 TUI 渲染，会牵动默认的并行路径，所以这一轮**只登记，不半修**。

### 顺带说清的两件事

- **`/share` 不做云端分享**：Pi 的 `/share` 把会话传成 secret GitHub gist，要 gh
  账号、要出网。nini 的原则是「无账号、无云、不回传」，所以它**永远不做**——不是
  「还没做」。命令现在明说这一点，并指向 `/export <path>`（写本地 HTML 或
  JSONL）。命令面板里的描述串也从「分享会话」改成「导出到本地文件（无云端分享）」。
- **中断时丢弃部分工具结果是有意设计**：发一部分 `tool_results` 消息会破坏与
  下一次模型调用的 API 契约，所以 nini 丢掉在途结果，并给每个未完成的调用补发
  一条 `[aborted]`。Pi 保留已完成的结果——两边确实不同，这是**设计分歧**，不是
  缺陷（台账把它从「待修」改成伪差距）。

### 台账也同步了

逐条核实过代码之后，四条**伪差距**从「待修」改成「不是差距」（状态 `fake`）：
bash mode 早就实现了（台账措辞过期）、`/share` 是产品原则差异、项目级
`models.json` 不参与 provider 构造是有意的安全决策、abort 丢弃部分结果是有意
设计。另修掉三条对外说明（`/clone` 不再声明一个它从来不读的参数、`/share` 的
文案、README 里的项目级 `models.json` 说明），并新登记 B20 与 B21。

### 路径

nini 自己的目录是 `~/.nini/agent/` 与 `<cwd>/.nini/`——**不是** `.pi`（那是 Pi
的目录）。上一轮的 README 把 `/export` 的落盘目录写成了 `~/.pi/agent/exports/`，
本轮改正为 `~/.nini/agent/exports/`。

## v0.14.0 — 工具**执行阶段**的并发度与 Pi 0.85.1 对齐

1764 tests, all green. 这一版对齐的是**工具执行阶段的并发度**：nini 以前给一次
run 的工具并发设了上限，默认 8——模型一轮发 20 个工具调用，nini 分 3 批跑
（8+8+4），Pi 0.85.1 一次全跑。

对齐的范围只有这一层。Pi 的 **prepare 阶段**（参数校验、工具查找）是**串行**
的（`references/pi-0.85.1/src/loop/agent-loop.ts:487-545`），nini 的对应阶段在
被并发 poll 的 future 内部（`crates/nini-core/src/agent.rs:2227-2258`），仍是
并发的；abort 的**部分结果**语义也不同（Pi 保留已完成工具的结果，nini 明确丢弃
并补发 `[aborted]`，见台账 B19）。所以这里说的是「并发度上限一致」，不是
「与 Pi 完全一致」。

### 默认从 8 改成不限

Pi 0.85.1 的并行分支是**无上限**的 `Promise.all`
（`references/pi-0.85.1/src/loop/agent-loop.ts:547-549`）——全文没有 limit、
没有 semaphore、没有分块。nini 的 8 是 nini 自己加的，Pi 没有对应物。

v0.8.9 立这个上限的理由是「30 个 `bash` 调用会 fork 30 个进程树，每个缓冲
`STREAM_CAPTURE_CAP`」。**那个数字经核查不成立**：`STREAM_CAPTURE_CAP` 是
**单流** 8MiB（`crates/nini-tools/src/bash.rs:395`），而生产每流实际只有 64KiB
（`crates/nini-tools/src/bash.rs:180` + `crates/nini-core/src/tool.rs:158`），
所以 30 条并发约 **3.75MiB** 捕获缓冲（每个子进程两条流——stdout **和**
stderr——各 64KiB），不是 240MiB；而且仓库里从来没有这份实测数据。这个预算
随 `ctx.max_output_bytes` 可配，把它调大，这个数字就跟着涨。
危险的那一半（并发写坏文件）早就由**按 canonical path 串行**的写队列挡住了
（`crates/nini-tools/src/mutation_queue.rs`），与 Pi 的
`withFileMutationQueue` 同构。

**「不限并发」限的是并发度，不是进程数**：一轮 30 个 `bash` 调用就是 30 个
进程树同时 fork（每个都在自己的进程组里，`crates/nini-tools/src/procgroup.rs`）。
内存那一半被上面的数字否证了，**进程树那一半没有被否证**——它只是被藏在了
「默认 8」后面。要收回它，用 `--max-parallel-tools N`。

### 旋钮从不可用变成可用

上限的能力没丢，只是从「只能改代码重编译」变成了用户真的摸得到：

- `--max-parallel-tools N`：命令行（`0` = 不限，默认；`N > 0` = 最多 N 个并发）；
- settings.json 的 `maxParallelTools`：同样的口径，项目级覆盖用户级。

`maxParallelTools` 是 **nini 自己**的键：Pi 0.85.1 既没有它，也没有
`maxIterations`（Pi 快照里 grep 不到）。camelCase 别名是 nini 沿用
`maxIterations` 的写法，不是 Pi 的设置项。

非法值（负数/非数字）的处理与 `--max-iterations` **完全同构**：clap 自己的
报错，退出码 2。

这是 nini **比 Pi 多**的能力（Pi 没有这个旋钮），属于 superset，不是新的
不一致。

### 判据是差分 oracle

`scripts/e2e-parallel-tools.sh`：两侧跑**同一个剧本**（K=20 个工具调用，每个
睡 60ms），各自报出**并发峰值**——nini 侧用 Rust 的原子计数器，Pi 侧用
`scripts/pi-parallel-tools-probe.mjs`（node 探针，注入假流 + 假工具）。

判据是这些同时成立：**nini peak == Pi peak == K=20**，**且 Pi 侧自己的两个
证据一致**。只要求「两个相等」太弱——「两个都等于 1」也相等；只信 Pi 侧
**自报**的数字也太弱——探针测错了却写死 `PI_PEAK=20`，oracle 照样绿。所以 Pi
侧探针给两个**独立**的证据：① 工具体内的 in-flight 计数器报的高水位；② 每个
假工具自己记的开始/结束时间戳，探针用扫描线算出的最大重叠区间数。两者算法
不同、依据不同，一致才算数。

K 也只有一个来源：脚本的 `K` 同时喂给两侧（Pi 侧 `--calls`，nini 侧 Rust 测试
读环境变量 `NINI_PARALLEL_CALLS`），并且脚本会核对 nini 侧报出的调用数。

峰值为什么恒等于 K（与 sleep 长短无关）：nini 侧全部 future 在
`FuturesUnordered` 的同一次 poll 里各被首次 poll，每个 future 在第一个 await
之前就把 in-flight 计数加一；Pi 侧 `Promise.all` 在同一个同步 map 里调用每个
`tool.execute`。两侧的工具都是**进程内**的（没有 fork 开销），sleep 只用来保证
in-flight 窗口不塌。

两条反向变异都实测过：默认值改回 8 → nini peak=8；worker pool 串行化 →
nini peak=1。两次都让 oracle 变红（见 `docs/invariant-verification.md`）。

### 已知限制（本轮明确不修）

**对齐只限并发度这一层。** Pi 的 prepare 阶段（参数校验、工具查找）是串行的
（`references/pi-0.85.1/src/loop/agent-loop.ts:487-545`），nini 那一层是并发的
（`crates/nini-core/src/agent.rs:2227-2258`）；abort 的部分结果语义也不同
（台账 B19）。

**中止时在途的 `bash` 会留下什么。** 中止会取消在途的 future
（`crates/nini-core/src/agent.rs` 的 `drop(futures)`），被取消的 `bash` 的**直接
子进程**会被杀掉——`crates/nini-tools/src/procgroup.rs:130` 给子进程加了
`kill_on_drop`。但它**自己 spawn 出来的子孙进程**不会被整组杀掉（`kill_on_drop`
只杀直接子进程），所以一条自己开后台进程的 bash 命令仍可能留下孤儿进程。
另外，不限并发之后，**一次**中止最多同时丢下 N 个在途命令（N = 那一轮模型发了
多少工具调用），而不是以前的 ≤8。这是「默认不限」这个选择的直接代价，写在这里
而不是藏起来：想收回它就用 `--max-parallel-tools N`。

**用户级 `~/.nini/agent/settings.json` 里的 `maxParallelTools` 键，会在 TUI 保存
设置时被抹掉**——`crates/nini-tui/src/settings.rs` 的 `flush()` 只序列化它自己的
`Settings` 结构（里面既没有 `maxIterations` 也没有 `maxParallelTools`）。
这是**既有缺陷**，今天写 `maxIterations` 也是同样的下场，与本轮无关；**项目级**
`.nini/settings.json` 不受影响（它不会被写回）。它**不影响默认行为**：键丢了 →
回落默认 0 = 不限 = 与 Pi 一致。

---

## v0.13.0 — models.json 里的 provider，真的能用了（2026-10-29）

1744 tests, all green. 这一版修的是一个**自相矛盾**的事实：nini 的
`--list-models` 能把你写在 `~/.nini/agent/models.json` 里的 provider 与模型
一条不落地列出来，而你用 `--provider` 去点名它，nini 说「没这个 provider」。

### 一、目录里有，用不了

用户级 `models.json` 里写着：

```json
{ "providers": { "my-gw": {
  "baseUrl": "http://127.0.0.1:9877/v1",
  "api": "openai-completions",
  "apiKey": "secret-from-models-json",
  "models": [ { "id": "gw-model" } ] } } }
```

nini 0.12.0 的回答是 `nini: unknown provider: my-gw`（退出码 2）。两个原因叠在
一起，都不是「差一点」：

* **字段根本没读进来**：`ProviderConfig` 只有 snake_case 的 `base_url`/`api_key`，
  没有 camelCase 别名。serde 遇到 `baseUrl`/`apiKey` **整条丢弃**——Pi 写的字段
  在 nini 侧从来不存在。
* **构造层不查这份文件**：`build_provider` 只认十一个硬编码的 provider 名字，
  其它一律 `process::exit(2)`。目录（`--list-models`）与构造（`--provider`）
  读的是两份世界。

### 二、改法：把 Pi 的判定抄过来，而不是自己发明一套

* `ProviderConfig` 加 camelCase 别名（`baseUrl`/`apiKey`）与 `name`；snake_case
  旧拼法仍然能解析（不回归）。
* 新增 Pi 的**配置值求值**（`$VAR`、`${VAR}`、`!cmd`、`$$`、`$!`）：缺环境变量
  → 整个值缺（不是空串、不部分展开）；`!cmd` 走 `/bin/sh -c`，10 秒超时，
  取 stdout 并 trim，空或非零退出 → 缺。
* `build_provider` 入口先查**用户级** `models.json`，命中即优先，十一个内置分支
  **一行未改**。`api` 决定实现（`openai-completions` / `anthropic-messages` /
  `openai-responses`）；`baseUrl` 回退链 = models.json > 原分支的 `*_BASE_URL`
  环境变量 > 内置默认常量 > 报 `"baseUrl" is required`。
* 三条报错文案**逐字照 Pi**：`"baseUrl" is required`、`no "api" specified`、
  `No API key found for`——差一个词，用户就得自己去查是哪一层缺东西。
* `--list-models` 在 stderr 打 Pi 同款警告：`Warning: errors loading models.json:`
  加上原始短语。

### 三、边界：项目级的那份文件**不是配置**

nini 有项目级 `<cwd>/.nini/models.json`（模型目录），Pi 0.85.1 根本没有这个概念
（它只读 `~/.pi/agent/models.json`）。这一版把两者分清：**只有用户级那份参与
provider 构造**，项目级那份只用于展示。一个用户 merely clone 的仓库，不该能
指使 nini 去连它选的主机、把凭证发过去，或执行它写的 `!cmd`。

### 四、这次凭什么算数

* `crates/nini-cli/tests/models_json_provider.rs`：真二进制 + wiremock，断言请求
  真的打到文件里的 `baseUrl`（`POST /v1/chat/completions`）并带上文件里的
  `apiKey`；另一条断言项目级文件不被采用。
* `scripts/e2e-models-json-provider.sh`：**同一份文件**喂给 nini 与真 Pi 0.85.1，
  比的是两边 mock 收到的 `Authorization` 头**字面相等**；缺 baseUrl / 缺 api /
  缺凭证时两边指向同一个缺失项；`$VAR`/`${VAR}`/`!cmd` 三种写法求值结果字面相等；
  安全场景断言项目级的 `!cmd` 不执行、零请求（同一份内容放到 Pi 的用户级就会
  执行——所以这条 oracle 不空转）。本地没有 Pi 时它**明确说「没做」**（退出码 2），
  不静默跳过。

### 五、代码审查改掉的四处（发布前）

这一版的实现先过了一遍独立审查，审查提的每一条都对着 Pi 0.85.1 的源码核过，
四条里有三条是真的，改了：

* **`baseUrl` 不再求值。** Pi 只对**凭证与请求头**求值（`provider-composer.js:241`
  是 provider 凭证唯一的求值调用点），`baseUrl` 是**字面量**（`:53`）。原先 nini
  也去求值它，后果有两个：baseUrl 里的 `!cmd` 会被执行（Pi 不会），
  求值失败时又会被当成「没写」，于是内置 provider **静默改指默认主机**，
  把凭证发到一个用户没有选的地方。现在 baseUrl 按字面量用，
  `!cmd` 形状的 baseUrl 只是一个以叹号开头的 URL。
* **凭证「写了但读不出」时不退回。** Pi 的 `resolveConfigValueOrThrow`
  （`resolve-config-value.js:199-217`）在这种情形下抛错，用户看到的是
  `No API key found for <provider>.`（`auth-guidance.js:17-19`）。原先 nini 会
  静默退回内置 provider 的同名环境变量——用户在自己的文件里写错一个变量名，
  请求就发去了别处。现在不退回，文案与 Pi 逐字一致，原因留在内部字段里。
* **`google` 的 api 写的是 nini 能实现的那个。** Pi 内置的 `google` 用
  `google-generative-ai`，nini 没有这个实现（它的 google 走 OpenAI 兼容协议），
  照抄会让用户文件里的一条 `google` 条目把内置 google 弄坏。
* **`models.json` 读不了不再装作没有。** Pi 对读失败与解析失败各有一句话
  （`model-config.js:226/233`），原先 nini 把坏文件静静丢掉，用户只看到
  provider「不存在」。

四处各配一条测试，且都做过反向破坏：把实现改回原样，测试必须变红。
差分 oracle 也补了两个场景（凭证指向不存在的变量、baseUrl 里的 `!cmd`），
现在一共八个场景。

### 六、再审一轮：抓住了一条「自己的测试抓不住自己」的测试

上一节那四条改完，审查又来了一遍，这回抓到的不是实现，是**测试**：

* **「凭证读不出就不退回」那条测试，本身是空的。** 它用一个没有内置凭证的
  provider（`my-gw`），所以「退回内置环境变量」这条路径**根本不存在**——
  退回与否，输出都是同一句话，测试自然绿。改成一个**内置** provider
  （`openai`），并让环境查找交出一个现成的 `OPENAI_API_KEY`：这时「退回」
  会让请求成功，不退回才报错，测试才真正咬得住东西。差分 oracle 的对应
  场景（4b）也是同样的毛病，一并改了。
* **`models.json` 里的注释，Pi 认得 nini 认不得。** Pi 解析前会
  `stripJsonComments(stripBom(content))`（`model-config.js:230`），所以一份带
  `//` 注释、尾随逗号或 BOM 的文件在 Pi 里是好的，在 nini 里却是
  「Failed to parse models.json」。现在 nini 也先剥再 parse。
* **「配置了却读不出」的错误信息，Pi 列的是全部缺失的变量**，不是第一个。
  nini 原来只报第一个，复数那支是死代码。现在按 Pi 的做法（分别收集）
  列出全部。
* **几个新增的公开函数没人用**（`resolve_config_value`、环境变量名收集），
  其中一个还被台账的代码锚点指着。删掉冗余的那个，把另一个接上
  （它本来就是报「缺了哪些变量」要用的），台账锚点跟着改。

还有一处**自己引入的不一致**：上一节给构造层（用户级 models.json）加了
剥注释，却漏了展示层（`--list-models` 读的那一份）——同一份带注释的文件，
Pi 列出 `my-gw/gw-model`，nini 静默不列。现在两个 reader 共用同一个
parse 入口。

这一轮还澄清了一件**不是差距**的事：`models.json` 坏掉时，Pi 的
`--provider` 路径**也不**报解析错误，只给 `Unknown provider`；解析错误
只出现在 `--list-models` 的警告里。实测过 Pi 之后，nini 的 TUI 与 `-p`
路径不报解析错误，与它一致。

### 七、发布前 CI 变红，抓出一个**跟 provider 无关**的老毛病

v0.13.0 的第一个 CI（run 40829135270）在 **macOS** 上变红：
`crates/nini-tui/tests/agent_wire_e2e.rs` 的
`submit_triggers_agent_and_renders_response` 挂在 `tool result label missing`
——工具结果渲染成了 `✗` 而不是 `✓`，说明**工具执行失败了**。

顺着往下查，发现根因不在 TUI，也不在 provider，而在 **bash 工具挑 shell 的规则**：

* Pi 挑 shell 的规则是 `getShellConfig`（`dist/utils/shell.js:92-102`）——
  `/bin/bash` 存在就用 → PATH 上的 `bash` → 兜底 `sh`，**从不问环境**；
* nini 原来读 `$SHELL`；
* 而 GitHub Actions 的 macOS runner 上 `$SHELL` 指向 runner 的**包装脚本**
  `/Users/runner/bin/bash`——那不是能跑命令的 shell，于是**每一条**命令都失败。

这不只是「CI 偶发」：登录 shell 是 zsh 的用户，nini 会拿 zsh 去跑命令，而 Pi 给的是
bash——本来就是一个与 Pi 不一致的行为。现在 nini 用与 Pi 同一套规则
（`/bin/bash` → PATH 上的 `bash` → `sh`）。

反向验证：把实现改回读 `$SHELL`，在 `SHELL=/Users/runner/bin/bash` 下那条 TUI 测试
立即变红（`tool result label missing`），改回即绿——和 macOS CI 上看到的一模一样。

测试 1743 → 1744。

## v0.12.0 — 长任务不再在半路被截断（2026-10-28）

1705 tests, all green. 这一版修的是一个 **Pi 没有、nini 独有的停止条件**：
nini 曾给一次 run 设 **50 轮硬上限**，撞上就抛错终止整轮。

### 一、50 轮不是「很多工作」，是「做了一半」

用户截图里的那一行就是这个：

```
[error] too many tool iterations (50)
⚠ [nini] agent stream error: too many tool iterations (50).
```

`crates/nini-core/src/agent.rs` 的 `MAX_TOOL_ITERATIONS = 50`，循环里
`if iteration > config.max_iterations { Err(AgentError::TooManyIterations(50))? }`
——是**抛错终止**，不是软停。于是：

* transcript 里留下 49 条工具结果，**没有答案**（模型还没来得及说「做完了」）；
* session 回到 idle，任务**没交付**；
* 这个上限**用户改不了**（没有 CLI flag、没有 settings 项）。

而 Pi 0.85.1 **没有这个上限**：`references/pi-0.85.1/src/loop/agent-loop.ts`
的内外两层循环都没有计数器，`references/pi-0.85.1/src/` 全目录 grep
`maxIterations|max_turns|maxTurns|turnCount|iterationCount` **零命中**。Pi 只在
三种情况下停：模型自己停、用户 Esc、上下文溢出且压不动。

同一个 mock provider、同一个 60 步剧本，实测：

| | 模型被调用次数 | 终态 |
|---|---|---|
| Pi 0.85.1 | 61 | `TASK DELIVERED: all 60 steps done` ✅ |
| nini（修复前） | 50 | `[error] too many tool iterations (50)` ❌ 没交付 |
| nini（修复后） | 61 | `TASK DELIVERED: all 60 steps done` ✅ |

**停在「还在干」和「干完了」之间的停止不是安全网，是截断。**

### 二、改法：对齐 Pi 的语义，而不是放宽一个数字

* `MAX_TOOL_ITERATIONS`：50 → **0 = 不限**（Pi 语义）；
* 循环里的判定改为 `config.max_iterations > 0 && iteration > config.max_iterations`；
* `DEFAULT_MAX_FOLLOW_UP_ROUNDS`：16 → **0 = 不限**（Pi 的外层是 `while (true)`，
  16 轮复活上限是同一族的截断）；
* 上限改为**可配置**：`--max-iterations N`、`settings.json` 的 `maxIterations`、
  TUI 与 `-p` 两条路径一致；
* 无上限时由 `RUNAWAY_TURN_BACKSTOP`（1000 轮，nini 独有）兜底——Pi 没有这个
  兜底（那里是用户按 Esc），但「不设限」不能等于「永远不限」；
* 撞上**用户自己设的**上限时，错误文案改成可操作：说明历史已保留、再发一条
  消息即可继续，而不是只报一个计数器。

### 三、门禁：这条不许再退化

* `crates/nini-conformance/tests/long_task_delivery.rs`（4 条）：60 步任务必须
  交付且 provider 恰好被叫 61 次；显式上限仍然生效且历史保留；`0` 表示不限
  而不是「立刻停止」；无上限但一直不停时由 runaway 兜底收住；
* `scripts/e2e-long-task.sh`：**真二进制 + mock provider**，nini 与真 Pi 0.85.1
  跑同一个 60 步剧本，断言两边都交付、请求次数都是 61 且相等。已进 CI
  （parity-target job）。
* 台账新增 **A8**（P0，fixed）。

### 四、顺带补上 v0.11.3 欠下的三条裸奔不变量

`scripts/invariants.py` 的测试语料只有 Rust，于是 v0.11.3 那三条改 **shell 脚本
与 CI 配置** 的修复被判为「没有断言保护」，裸奔数从 1 涨到 4（门禁因此变红）。
它们的形状是可断言的，现补上 `crates/nini-core/tests/tooling_invariants.rs`
（7 条）：提示里不能出现要等的那个词、必须等启动流程结束再贴第一条提示、
快照里的黄金值只能有一个生产者、CI 必须真的装上被冻结的那个 Pi。

## v0.11.3 — 门禁开始跑它自己（2026-10-28）

1694 tests, all green. 这一版不含用户可见的行为变更：它修的是**门禁本身**——
连续 6 次 CI 红灯（2026-10-26 起）里，没有一次是产品坏了，两次红灯都是门禁在
说假话。

### 一、两个生产者抢同一个文件，于是快照随时可能被近似版覆盖

`references/pi-0.85.1/tool-contracts.json` 有**两个生产者**：

| 生产者 | 写出的东西 | 真相程度 |
|---|---|---|
| `scripts/pi-tool-dump.mjs` | 执行 Pi 自己的 `createToolDefinition`，冻结**运行时值**（插值后的描述、参数 schema、required、prompt 片段） | 真相 |
| `scripts/pi-tool-contracts.py --extract` | **读源码**的近似：描述还是带 `${...}` 占位符的模板，参数只有名字（`params: []`） | 近似 |

两者写**同一个路径**。CI 的步骤是「先跑近似版 → 再 `git diff` 快照 → 不一致就红」，
所以它**永远红**：红灯的理由（近似版 ≠ 运行时版）与「快照是否被篡改」毫无关系。
更要命的是，任何人在本地跑一次 `--extract`，就会把登记在 `SNAPSHOT.lock` 里
（sha256 + bytes）的运行时黄金值**覆盖成近似版**，而近似版进不了那份哈希账。

改法：**一份文件一个生产者**。

* 近似版搬去 `references/derived/tool-contracts.from-source.json`——**不在**快照目录里，
  因此不受 `SNAPSHOT.lock` 管辖（快照目录里的每个字节都该由黄金值生成器写）；
* 快照目录里的 `tool-contracts.json` 只由 `pi-tool-dump.mjs` 写；
* CI 的「快照是不是它声称的样子」改为核对**近似版**那份（它由快照源码推导，
  所以快照被改它就会漂），而运行时黄金值另有一步在核。

### 二、最硬的那道门禁在 CI 里其实**没有跑**

`tool-contracts.json` / `truncate-oracle.json` / 会话 fixture 三份黄金值，都是
**执行 Pi 0.85.1** 产出的。CI 的 runner 上**没有 Pi**，那三步要么跳过、要么直接
失败——也就是说，最贵、最容易骗过人的那道门禁，在 CI 里是**空转**的。

现在 CI 自己装上被冻结的那个版本：`npm i -g @earendil-works/pi-coding-agent@0.85.1`，
并把 `PI_ROOT` 传给 `pi-tool-dump.mjs` / `truncate-oracle.mjs`。版本必须等于
`references/TARGET.json`：黄金值只对**那一个**版本成立。

### 三、macOS 上的偶发红灯：`try_lock().unwrap()` 撞上后台 flush 线程

`crates/nini-tui/tests/p01_persist.rs` 等 7 个测试文件用
`arc.try_lock().unwrap()` 读会话。`try_lock` 在锁被占时返回 `Err`，而**后台 flush
线程**正好会持有会话锁做一次「序列化 + 原子重命名」——于是 macOS runner 上偶发
`WouldBlock` panic（2026-10-28 的 `test (macos-latest)` 红灯即此）。

生产代码 v0.10 起就已经用 `state::lock_session()`（阻塞 + 恢复中毒）了；**测试**没跟上。
现在测试也用它：`crates/nini-tui/tests/` 下 11 处 `try_lock().unwrap()` 全部改成
`nini_tui::state::lock_session(&arc)`。
`tests/session_lock.rs` 里的两处 `try_lock()` **故意保留**——它们断言的正是
「持锁者没放手时别人拿不到锁」。

## v0.11.2 — 台账开始说真话（C2）、D1 的判定书、D3 的收尾（2026-10-28）

1694 tests, all green. 三块治理类的工作，外加一条**审查发现我自己上一轮引入的**缺陷。

### C2：台账的 `nini_state` 从此必须指向真实存在的代码符号

差距 C2 说的是「计划文档与代码失真：文档里的状态字段不能指向代码符号」。实测：
**30 条差距里 18 条的 `nini_state` 是纯散文**（没有 `file.rs:line`，也没有符号名），
**4 条的行号已经漂了**（B1 的 `cmd_clone` 805→863、B4 的 bash passthrough 2207→2655、
C2 自称的 805、以及 C3 那两个 git 计数）。

而**没有任何一条自动检查能发现这件事**：`--check-plan` 只比 gap id 与计数（其中三项
因计划文档结构变化而空转），S5/S7 只看字段非空，S14（F2/F3）只看 `oracle` 字段。

现在：

* **18 条补上锚点**（仓库路径 + 真实存在的符号名），**4 条漂移**改成符号或可复算口径
  ——**行号会漂，符号不会**，凡是能用符号表达的，行号一律从台账里删掉；
* **新** `crates/nini-core/tests/ledger_anchors.rs`（**Rust**）：逐条检查路径存在、符号存在、
  每条 gap 至少有一个可解析锚点（行号漂移只报告、不判死——行号本来就会漂）。它跑在
  `cargo test` 里，标准测试门禁直接覆盖。

> **一度写成两份**：这个检查最初还有一份 Python 实现（`scripts/ledger-anchors.py`，588 行），
> 与 Rust 那份是**同一条规则的两份实现**。同一条规则写两遍 = 两处都要改、迟早分叉。
> 本项目的「第二实现」纪律是为**已有**的检查补盲区（`pi-oracle-lock.py` 先在，Rust 侧那份
> 还额外查哈希），用在**全新**的检查上只是净增维护成本——所以收敛成 Rust 一份，
> Python 那份删掉了。

### D1：六个终端/诊断小项，逐条判定

Pi 有、nini 无的 6 项，判定书在 `docs/plans/d1-decision.md`：

* **做 3 项**：`updateTerminalTitle`（终端标题）、`checkTmuxKeyboardSetup`（tmux 的
  extended-keys 检查——nini 的 A4 把 **Alt+Enter** 绑成 followUp，正是「modified Enter」，
  tmux 下没开 extended-keys 就真的不灵）、`formatDiagnostics` 缩小版（只覆盖
  skills/prompts，nini 无扩展运行时）；
* **明确不做 3 项**：右键粘贴（**Pi 此项是 win32-only**，nini 只发 Linux/macOS）、
  缓存未命中提示（nini 不发缓存标记，没有 miss 可报）、包更新检查（与「no updater /
  no phone-home」的定位冲突，且要联网）。

**符号已就位，但尚未接线进运行时**——所以 D1 **保持 `open`**，台账里写明剩下那一步。

### D3：OSC 8 可点击链接，收尾

判据的两个分支各走了一遍：① ratatui 支持 hyperlink —— **对 nini 当前锁定的 ratatui 0.29 /
crossterm 0.28 排除**（`src/` 下 grep `hyperlink` 0 命中；`Buffer::set_stringn` 丢弃含控制
字符的 grapheme、`Terminal::flush` 只重绘变化的 cell，承载不了有状态的 OSC 8 转义对）。
**注意**：上游 main 已有 Hyperlink 类型，所以本条**不**声称「上游不支持」，只声称「本仓库
锁定的版本不支持」——一条不可复算的证据，比没有证据更糟。② README 明说「链接不可点击」
——**早已满足**。

新 oracle 把这句话钉住（中英文各一条，断言的是**整句**，段落标题被改名即失败）。

### 审查

三个子代理接力：侦察（两份：C2/D1 的台账体检、B8/D3 的能力调研）→ 执行（三块并行，
文件互不重叠）→ **审查**。

审查找出 **2 条 Critical + 8 条 Warning**，我逐条核实后确认成立并修完：

* **`cwd_basename("/")` 复刻错了 Node 的语义**——Node 的 `path.basename('/')` 是**空串**
  （node 实测），而实现返回 `"/"`，**而且 oracle 把这个错误钉死了**。一个把错误写成断言的
  测试比没有测试更糟：它让错误看起来像决定。
* **C2 自己的锚点是「裸标识符」弱锚点**——把它改名后台禁照样绿。已把它改成反引号形式
  （强锚点），实测改名后两侧都判死。
* `run_with_timeout` 的**管道死锁**（子进程写满 64 KiB 管道就卡住，父进程却在它退出后才读）、
  终端标题的 **OSC 2 未清洗控制字符**（目录名里的 ESC/BEL 能提前结束序列）、
  一条**恒真断言**（`assert!(sink as usize != 0)` 对函数指针永远成立）、
  本轮新增 Pi 引用差 1–2 行、B7/D1 的行号没按本轮自己的规则删掉、
  `exit_criterion` 被改写成「执行日志」（判据一旦可以按「我做了什么」重写，它就不再是判据）。

---

## v0.11.2 — 一行超长的 file:// 路径把框撑破了（2026-10-27）

1670 tests, all green. 一条真实的 agent 会话里，transcript 出现 JS 堆栈，
每一行形如 `    at processSessionCache.connect (file:///…/run.js:277:37):` ——
屏幕上那一行**比终端还宽**，后面的行整体错位。

**根因不是宽度算错，是转义序列变成了 cell 文本。** nini 会把裸 URL 自动包成
OSC 8 超链接（`hyperlink::auto_link`）——那是 Pi 的做法：Pi 自己往终端写字节，
能正确发出这个序列。而 nini 的 transcript 经 **ratatui 的 cell 缓冲区**绘制，
ratatui 0.29 **没有** hyperlink 支持（没有 `Modifier::HYPERLINK`）。于是那段
`ESC ]8;;<url> ESC \` 变成**字面的 cell 文本**：终端把它当 OSC 开始，把后面的
URL 当**可见文字**画出来——那一行比屏幕宽，**框破了**。

而且宽度计算把零宽的转义当成了可见字符，于是行被**提前截断**：实测吃掉
139 格，内容凭空消失（用户看到的是「路径被砍掉一半」）。

两处修复：

* `hyperlink::auto_link` **不再注入 OSC 8**。URL 以纯文本呈现——这与 Pi 在
  不支持 OSC 8 的终端上的行为一致。代价是链接不可点击（记为差距 **D3**：
  ratatui 0.29 没有出口，要复刻得等 ratatui 支持）。
* `width::str_width` **忽略转义序列**：它们是零宽的，不该算进显示宽度。
  这条是通用修复——任何仍带转义的内容（模型原样输出、工具结果）都不该
  再被误判为超宽。

Oracle：`crates/nini-tui/tests/hyperlink_frame_fit.rs`（3 条：cell 里不能有 ESC
字节；长 URL 不破框且内容不被吃掉；宽度计算忽略转义）。两条变异注入均验证会红
（把 OSC 8 注入放回去 / 让宽度不再清洗）。

## v0.11.1 — 排队的话不许被吞掉，也不许被重新解释（2026-10-27）

1670 tests, all green. A4（Pi 的 steering / followUp 两个队列）落地，
而**审查比实现更值钱**：它在 A4 的改动里挖出了三条真缺陷，其中一条是
**我自己上一轮引入**的。

### 自动投递会把刚取出的消息吞掉

`submit_queued_turn` 从队列里 `mem::take` 出**一条**消息，把它当
`explicit_text` 交给 `submit_user_input_inner`——而那个函数的**第一件事**
是检查 `agent_alive`，撞上就 `return`：`explicit_text` 被**无视**，
消息**既不在队列里、也没被提交、也没有任何报错**。它消失了。

触发路径真实存在：`Done` 把 `auto_turn_pending` 置真、运行循环随即取消息；
同一时刻用户按 Enter 会起**新一轮**（`agent_alive = true`），`select!` 在
事件与按键之间随机挑一个。

A4 把 followUp 接上真实生产者后，这条老路被放大：Alt+Enter 的消息本来
多半会被 agent 的 followUp 钩子取走，取不到才落到这里。

现在：**有显式文本就用它**，撞上 `agent_alive` 时它回到**原来的队列**
（且不重复上屏——它在排队时已经显示过了）。

### 排队的 `!cmd` 会在投递时被真的执行

自动投递走的是同一条 `submit_user_input_inner` 路径，于是用户排队的
`!cargo test` 会在**投递时真的执行**，`/clear` 会被**真的派发**。
从「排队一句话」变成「执行一条命令」。

Pi 把排队的消息**原样**送出（`agent-session.ts#steer` / `#followUp` 的入参
就是用户文本），从不重新解释。现在**只有用户亲手敲的提交**才解释 `!` 与 `/`。

### `/reload` 改键位，改了个寂寞（我自己上一轮引入的）

v0.11 (B3) 把用户键位覆盖做成「可重载的缓存」，却写成了**两份**：
`resolve_with_user_overrides()` 读缓存 A，`reload_user_overrides()` 写
缓存 B。于是键位**从头到尾没有变过**，而 `/reload` 说的话
（「N user override(s) in effect」）是**关于它并没有做到的事**。

现在只有一份缓存，读写都走它。

顺带修掉同一处的一个**假承诺**：`keybindings_manager.rs` 的模块文档写着
「用户照抄一份 Pi 的 `keybindings.json` 到 nini 也不该一行都不生效」——
而 **Pi 的用户文件是扁平的**（`references/pi-0.85.1/src/ui/keybindings.ts`
的 `toKeybindingsConfig`），nini 却只认 `{"bindings": {...}}`，照抄过来
serde 直接解析失败。现在**两种形状都收**。

### A4：Pi 的 steering / followUp 两个队列

nini 此前只有一条 `pending_next_turn_messages`，同时被**三个**用途争抢
（steering 钩子 / 轮后自动投递 / Esc 退回编辑器），谁先谁拿 → 语义不确定。

现在拆成 `pending_steer_messages` 与 `pending_followup_messages`，按 Pi
路由：流式中 Enter → steer、**Alt+Enter** → followUp、压缩期同样两分。
四个消费点各归其位：steering 钩子取 steer；**新实现的**
`get_followup_messages` 取 followUp（此前 `nini-core` 早有这个钩子、agent
也在轮询它，但**没人实现** → nini 的 followUp 语义此前根本不存在）；
轮后投递降级为竞态兜底；Esc 把**两个队列**一起退回编辑器且 **steering 在前**。

另：`!cmd` 的 bash 输出与分支摘要**不再进用户消息队列**（Pi 的 bash 结果走
`recordBashResult` 记进 session，不是用户指令），改为当场写 session。

### 审查

A4 由三个子代理接力完成：侦察（40 个读写点 + Pi 语义）→ 计划（**纠正了
原 N2 的三处错误**：followUp 的消费者是钩子不是轮后投递、Esc 退回的顺序
硬约束、工具输出不该进队列）→ 执行（拆成四块派发）→ **审查**。

审查找出 2 条 Critical + 6 条 Warning + 6 条 Suggestion。**两条 Critical
都是我自己核实后确认的真缺陷**（不是误报），已修并各有 oracle 与变异注入
记录。判据：`crates/nini-tui/tests/queue_routing.rs`（7 条）、
`auto_delivery_no_loss.rs`（3 条）、`keybinding_reload_effect.rs`（4 条）。

---

## v0.11.0 — Esc 说谎了这么久（2026-10-27）

1657 tests, all green. 一个计划（`docs/plans/next-parity.md`）、四条差距、
一个计划外发现的缺陷。

### 「aborted」只是一句没有兑现的话

`run_state.abort_signal` 是一个 `Arc<Notify>`：TUI 在 Esc 时
`notify_waiters()`，而**驱动那一侧根本没人读它**。

于是「Esc 中止了这一轮」是一句**没有兑现的话**——状态栏写着 `aborted`，
编辑器立刻可用（v0.10.1 的行为），而模型**继续往下写**，transcript 继续长。
用户按 Esc 是为了停下一次跑飞的回合；nini 只是把「aborted」写在了状态栏上。

两处让它更糟：

* `Notify::notify_waiters()` **不留存许可**：先触发后等待的一方永远等不到；
* 信号是在**键处理**里创建的，所以「轮后自动投递」那条路径**根本没有信号**。

现在：

* 信号是 `nini_core::abort_signal::AbortSignal`——**标志先落、通知后发**；
  等待方**先注册再看标志**。两个顺序都不会丢。
* 它在 `submit_user_input_inner`（每一轮的唯一入口）创建。
* 驱动在 `select!` 里等它，收到就 `agent.abort_handle().abort()`
  （agent 的循环本来就在观察这个句柄）。
* 两个派发点（`handle_key` 与 `apply_action`）都触发它——它们做的是**同一件事**。

差距台账新增 **A7**（P1），已闭。

### 压缩期间的 Esc 只取消压缩（A2b）

Pi 在压缩期间**替换**编辑器的 Esc 处理器为 `session.abortCompaction()`
（`interactive-mode.ts#autoCompactionEscapeHandler`），压缩结束时换回来。
nini 把 `EscapeTarget::Compacting` 归到 `AbortTurn`——于是用户想取消一次
压缩，丢掉的是**整轮**工作。

现在有两个信号：`abort_signal`（整轮）与 `abort_compaction_signal`（只压缩），
压缩期的 Esc 只触发后者，agent 侧对应 `auto_compaction_abort_handle()`。
agent 也区分「压缩被取消」与「没什么可压缩」：前者以
*"Auto-compaction cancelled"* 结束这一轮（Pi 的原话），后者仍报溢出。

### double-ESC：两次 Esc 打开 tree 选择器（B5）

Pi 的 Esc 处理器有一条 nini 没有的分支：**编辑器为空**时，500 ms 内第二次
Esc 打开 tree 选择器 / 消息选择器 / 什么都不做，取决于
`settings-manager.ts#getDoubleEscapeAction`（`"none" | "tree" | "fork"`，
默认 `"tree"`）。

nini 现在有同样的规则、同样的三个条件，设置项用 Pi 的拼写
`double_escape_action`。判定函数**把时间戳当参数**——测试说「两次相隔
100 ms」而不必 sleep，CI 也不会有那种 flaky 的 500 ms 等待。

`"fork"` 被接受，并**出声说**没有实现：Pi 的 fork 打开的是「历史用户消息
选择器」，nini 没有对应物——打开 tree 冒充是不行的。

### `/reload` 的范围（B3）

Pi 的 `/reload` 重载 settings、资源装载器（skills / prompts / themes /
`AGENTS.md`）、**键位**，并重建运行时与聊天。nini 此前只重载 settings，
而且**键位根本不可能重载**（用户覆盖缓存在 `OnceLock` 里，进程一生只读一次）。

现在键位与**模型目录**都会重读（用户新加的模型不用重启就出现），而且
skills 那行改成了实话：nini **不能**重载 skills（系统提示词在会话开始时
固定），**并且写明 Pi 能**（因为它重建运行时）。说「已重载」是谎报。

### 顺带修掉的两处真缺陷

1. **键位文件按文档的格式写，一行也不生效**：运行时用的是**另一个**解析器，
   而且方向相反（把 JSON 的键当按键规格、值当动作名）。现在只有一个解析器。
2. **键位路径绕过了 `NINI_AGENT_DIR`**：它自己拼 `$HOME/.nini/agent/…`，
   于是 agent 目录在别处时，键位读的是**另一个**目录里的那一份。

### 计划与它的自审

`docs/plans/next-parity.md` 是这一轮的执行细则（含 18 条自审漏洞与修法）。
看板：`python3 scripts/next-parity-check.py`（7/7 绿；**A4 双队列顺延**
到下一轮，理由写在 §8）。

---

## v0.10.9 — the default model is one the operator actually has (2026-10-26)

1633 tests, all green. Three things that were quietly wrong, and one that
was asked for.

### The default model is `MiniMax-M2.7-highspeed`

It was `MiniMax-M3.1-Flash-Preview`. The new one is the model the
operator's own `models.json` declares under the gateway provider that
serves it, so the default is a model that exists on the other side of the
connection instead of one nini has to hope for.

The id is sent to the provider **as it is**: nini does not qualify it with
a provider prefix, because the provider is chosen separately
(`--provider` / `NINI_PROVIDER`) and a prefix would make the id a
*different* id to every server that is not the one it was written for.

The promise is pinned in three places that cannot drift apart silently:
the constant in the source, the `--help` text the binary prints, and
`--list-models` (`crates/nini-cli/tests/default_model.rs`). A default
model is a promise made to a user who types nothing; the previous default
(`test-model`) was replaced for exactly this reason — it named a model no
server had heard of, and the failure surfaced as a 404 at the first turn.

### nini can finally read the models a user's `models.json` declares

Pi writes `contextWindow`, `maxTokens` and `reasoning`. nini's
`ModelConfig` had `context_window` and nothing else, so serde **ignored
every key Pi had written** — a user's `models.json` parsed into an empty
model list. The symptom was silent and total: every model the user had
declared was invisible to nini, and the context window nini used was the
200 000 fallback rather than the number written in the file.

Three consequences, all now fixed:

1. **The models are known.** A model the user declares becomes a
   `ModelSpec` — with their id, their window and their output ceiling.
   The price is **not** carried over: `models.json` states no rates, and
   inventing them is the defect this project removed when it stopped
   fabricating costs. A user model therefore has a zero cost, and the
   status bar hides a zero-cost pill — "unknown" reads as absent, not as
   free.
2. **The `/model` selector offers them.** A catalogue that hides the
   models this installation can reach is a catalogue that lies about what
   is available.
3. **The context window is theirs.** `refresh_context_window` consults
   the catalog, then the user's declaration, then the settings fallback —
   in that order, because the catalog's numbers are measured, the user's
   are their own fact about their setup, and the settings value is a
   default nobody has adjusted for this model.

The dead `BUILTIN_CATALOG` — thirteen hand-written model ids with a
comment claiming they were the fallback for `--list-models`, read by
nothing — is **gone**. A second, hand-written list of models next to the
generated one is how two answers to one question get written down.

### `/model` searches the way Pi searches (B6)

Pi does not filter the model selector on the model id. It filters on
`getModelSelectorSearchText` (`model-search.js`) —

```text
`${provider} ${provider}/${id} ${provider} ${id}${name}`
```

— and ranks the survivors by `fuzzyFilter` (`fuzzy.js`) from
`@earendil-works/pi-tui`.

nini filtered on the **label** with a generic substring-then-fuzzy rule
and never saw the provider at all. The consequence was not a cosmetic
ordering difference: typing `openai/gpt-5` found
`openrouter/openai/gpt-5` — the proxy whose id merely *contains* the
query — and could not find `openai/gpt-5` at all, because that id was not
a prefix of the proxy's id. Pi's provider-first search text is precisely
the rule that puts the model the user meant on top.

The filter is now the selector's own (`SelectorState::state_filter`),
with nini's generic rule kept as the default for every other selector.

**The port was checked against Pi's own function, score for score**, and
that check found three defects:

| defect | symptom |
|---|---|
| the first matched character did not earn Pi's first `-5` (Pi starts `lastMatchIndex` at `-1`, so it *is* consecutive) | every score was too high by 5–30 points; the order could change |
| only one of Pi's two alphanumeric-swap patterns was implemented | `5gpt` found nothing where Pi finds `gpt5` |
| the catalogue handed Pi's template a **qualified** id (`openai/gpt-5`) where Pi's `item.id` is **bare** (`gpt-5`) | the search text was `openai openai/openai/gpt-5 …` — a text Pi never builds, and one whose scores are not Pi's |

The expectations in `crates/nini-tui/tests/pi_fuzzy_oracle.rs` are **Pi's
output**, produced by running `fuzzy.js` from `pi-tui` 0.85.1 and pinned
verbatim. A port that is 90 % faithful is a port whose remaining 10 % is
invisible, and the score is what decides the order.

### `/trust` without an argument asks a question

nini had a complete `TrustSelector` — and **nothing ever called it**. The
command layer answered the no-argument case by falling back to
`sub = "trusted"`: typing `/trust` *marked the working directory
trusted*, silently, with no question asked and no list shown.

Pi answers a bare `/trust` with `showTrustSelector()`
(`interactive-mode.ts#showTrustSelector`). So does nini now. The
argument forms (`/trust ask`, `/trust distrust`, `/trust list`,
`/trust clear`) are nini's own and keep working.

The oracle asserts the thing the runtime actually watches —
`AppState::run_state.status` becoming `open_selector:trust` — and, just
as importantly, that a bare `/trust` writes **no** decision.

### The session shape gets its first executable oracle (C1, first brick)

C1 says the behaviour layer had no executable Pi-side comparison: every
oracle was "a comment citing a line number, plus an assertion about
nini". The tool contracts and the truncation rules got their Pi-side
oracles in v0.10.8; this release adds the third — the **shape** of a
session.

The comparison is `crates/nini-conformance/fixtures/pi-0.85.1-session.jsonl`,
written by **real Pi 0.85.1** (recorded by `scripts/pi-session-record.sh`
against a mock provider, paths washed out). What is asserted is the
shape — entry types, roles, content-block types — and not the words: the
words are the mock's, and pinning them would pin the mock.

The shape matters because the shape *is* the context the model reads. An
assistant `toolCall` and its `toolResult` are two messages in Pi's
convention; if nini wrote them as one, the model would be reading a
different conversation on the next turn.

### Four citations that pointed at nothing, and two files the lock did not know about

The behaviour layer's citations are **symbols** (`file#symbol`), and
`scripts/pi-oracle-lock.py --verify-refs` resolves every one of them
inside the 0.85.1 snapshot — a symbol that disappears turns the run red.
Running it found **four** that did not resolve, and all four were wrong:

| citation | reality in 0.85.1 |
|---|---|
| `agent-session.ts#queueCompactionMessage` (×2) | the method lives in `interactive-mode.ts` |
| `interactive-mode.ts#handleSlashCommand` (×2) | there is no such method; the dispatch is inside `setupEditorSubmitHandler` |

A citation that points at a symbol which is not there is worse than a
line number that drifted: it looks like evidence and resolves to nothing.
All four are fixed, and the run now resolves **111 citations with
`drift=0` and `missing=0`**.

The snapshot check (`--check`) was red for a different reason: two files
sat in the snapshot directory that `SNAPSHOT.lock` did not describe —
`tool-contracts.json` and `truncate-oracle.json`, both dumps of Pi's own
runtime. A lock that does not describe everything in the directory cannot
detect tampering with it, so both are now recorded in the lock (with
their hashes), and the check reports **413 files, all matching**.

---

## v0.10.8 — the guard against a second agent was the editor's state (2026-10-23)

1600 tests, all green. The defect was measured on v0.10.2 and had been sitting
in the plan as a P0 with a written exit criterion that nobody had executed.

### Esc could start a second agent, and the session file kept the receipts

Reproduce the old one:

```console
cargo test -p nini-tui --test esc_concurrency_probe -- --ignored --nocapture
# → 2 spawns, 2 live
```

The path is ordinary use: type while the agent is streaming, press **Esc**,
press **Enter**. Pi cannot reach that state — `AgentSession.isIdle` is
`!_isAgentRunActive` (`agent-session.js:592`), a property of the *agent*,
and Esc only calls `agent.abort()` without touching it; a submission during
streaming is steered into the running turn, so a second agent is never
spawned.

nini had **one field doing both jobs**. `RunMode` answered "may the editor
take a submission?" *and* "is an agent running?" — and v0.10.1 (fixing the
real bug "after Esc I cannot type for four seconds") set it back to `Editing`
the instant Esc was pressed, which removed the only guard against a second
spawn. Two turns then wrote to one session file, shared one `TokenStats`, and
interleaved their events into one transcript.

### Two facts, two fields

`RunState` now carries `agent_alive: bool` — "has the spawned task finished
pushing events?" — next to `mode`, which keeps its own job. The guard in
`submit_user_input_inner` reads `agent_alive`; Esc still hands the editor
back immediately, because that is what the user asked for and it is what Pi
does.

A flag that is raised must also be lowered, and the lowering is where this
kind of fix usually leaks:

* the terminal `Done` event clears it;
* a **watchdog** clears it too, because `Done` is the *driver's* promise and
  the driver is a `dyn Fn` — a panic, an early return or a poisoned lock
  inside the task would otherwise leave the flag up forever, and the symptom
  of that is silence: nothing could ever be submitted again;
* the watchdog is armed with a monotonic `run_seq`, so a task that finishes a
  moment *after* its `Done` landed cannot disarm the guard of the next turn.

A submission that arrives while the agent is still alive is **steered into
the existing queue** rather than refused — refusing it silently threw away
what the user had typed.

### The receipt

`tests/esc_concurrency_probe.rs` is no longer `#[ignore]`d: a defect that was
fixed and then re-introduced has to fail a plain `cargo test`. It now has
seven tests — the original one, the four that guard the *other* direction
(`Done` clears the guard; a `Done` reopens the editor; an erroring turn
reopens it; a driver that never says `Done` still reopens it), and two that
the **review** below asked for. A guard that is never lowered is not a fix,
it is a mute button.

### The review found five things in the fix itself

An independent review of the change (`docs/reviews/parity-v3-review.md`)
found five critical problems — three of them **in the fix that was supposed
to close the hole**. All five were confirmed and closed, each with its own
mutation test:

1. **The watchdog's turn number was read outside the critical section**, so
   it could capture a *newer* turn's number and then disarm that newer
   turn — reopening the window A1 closed. The number is now read in the
   same critical section that raises the guard.
2. **A late `Done` from an interrupted turn cleared the guard of the turn
   running now.** The sink now knows which turn it belongs to, and a stale
   terminal event is ignored instead of acted upon.
3. **A queued message was written into the session twice** — once when it
   was queued and once when it was delivered — so the model saw it twice
   and `/resume` showed it twice. Queueing now writes to the transcript
   only; delivery writes to the session.
4. **The steer path required `mode == Editing`**, so a submission that
   reached the API while a turn was running (mode `Running`) was silently
   dropped — the text stayed in the input box and nothing was queued. The
   product's key handler queued it on its own, which is why only the API
   path lost it. A new test dug this out.
5. **Two of the new checks were vacuous** — a `--check-plan` that matched
   zero ids and passed anyway, and a self-check whose regular expression
   matched nothing. A check that cannot fail is decoration. The plan
   cross-check now works on the prose (every gap id the plan mentions must
   exist in the ledger; every gap the ledger calls fixed must be written
   down), and the self-check gained a rule that **every regex-based check
   must catch its own synthetic sample**.

Four mutations were injected to prove the assertions can go red: deleting
the `Done` reset, disarming the watchdog, writing to the session at queue
time, and restoring the old `mode == Editing` condition — each turns a
different test red.

### The end-to-end version, and why a unit test was not enough

`scripts/e2e-interrupt.sh` starts the **real binary** against the scripted
mock provider, interrupts a turn that is really streaming, submits again, and
then reads two artefacts instead of the screen:

1. the mock provider's request log — **no two requests may overlap**;
   overlap is the machine-checkable signature of a second agent starting
   while the first was still streaming;
2. the session JSONL — the second turn's text must not be written before the
   first turn's, and the timestamps must be monotonic.

It is not a decoration: with the fix reverted, the script fails with
*"request #1 and #2 overlap — a second agent started while the first was
still streaming"*.

### The target version is now **one** version (0.85.1)

Until now nini aimed at two Pi versions at once: the format layer was frozen
against the spec copied from **v0.85.1**, while the behaviour layer could only
be checked against the **v0.84.2** installed on this machine. That is not
"layering", it is **two targets** — and the same piece of code can be answered
two different ways.

The cost was measured, not guessed:

- **90 of the tree's line-number citations pointed at Pi source lines.**
  Between 0.84.2 and 0.85.1, **11 of them still pointed at the same line**;
  78 pointed at something else; 1 was out of range — and **nothing turned red**.
  A citation that silently points at the wrong statement is worse than no
  citation at all: it looks like evidence.
- The machine's Pi was upgraded to **0.85.1** (`pi --version` = 0.85.1; the
  four sibling packages moved with it). The one-time `migrateAuthToAuthJson`
  migration was a **no-op** here — `auth.json` already existed — and the
  user's `~/.pi/agent/auth.json` is byte-identical after the upgrade.
- Both versions were snapshotted into the repository while the diff was
  taken, then **the 0.84.2 snapshot was removed**: one installed Pi, one
  snapshot, one target. The diff's findings live on in
  `docs/pi-version-delta-0.84.2-to-0.85.1.md` — they are evidence, not
  clutter.
- Citations changed shape: **`file#symbol`** instead of `file:line`
  (`agent-loop.ts#shouldStopAfterTurn`). The meaning is pinned; the line
  number is resolved by `scripts/pi-oracle-lock.py --verify-refs` in the
  target snapshot. A symbol that disappears turns the run red; a symbol that
  moved is reported as movement. 101 citations resolve against 0.85.1 with
  zero drift.

### Three structural moves between the versions (they change what "parity" means)

1. **`pi-client` and `pi-protocol` were removed**, replaced by
   `@earendil-works/chord`. nini's counterpart for that layer was zero nodes
   to begin with — and now the layer has a different name too.
2. **Keybindings moved into `pi-tui`.** In 0.85.1 the coding agent *also* has
   a file called `keybindings.ts` (the app-level bindings). **Same name,
   different thing** — so the alias table lives in exactly one place
   (`scripts/pi_refs.py`); three copies would repeat the "same distortion in
   three copies" bug this project already paid for in its keymap.
3. **The search-hit styling moved from the coding-agent layer to the `pi-tui`
   layer.** nini copied that styling from 0.84.2's coding agent — the
   counterpart is no longer there. That is the price of not knowing whose
   responsibility a piece of code was when you copied it.

### The target version is frozen, and the freeze is machine-enforced

owner's standing directive (2026-10-23): *from now on, nini's parity work
anchors to **one** version, until I say there is no problem left with it.*

A rule that lives only in a conversation evaporates at the next session, and a
rule without a gate is not a rule. So it is now machine-checked
(`scripts/pi-target-lock.py`, wired into CI and into
`scripts/plan-selfcheck.py`):

- exactly **one** Pi snapshot under `references/` — two snapshots means two
  answers for the same piece of code;
- the snapshot, the format spec and the machine's `pi --version` must all be
  the **same** version;
- no source file may point at another Pi version;
- `docs/GOALS.md` and this plan must declare the same target;
- the freeze flag itself must be true — **releasing it is the owner's action,
  not the script's**.

The order for a future version change is written down in
`references/TARGET.json` and cannot be reversed: **diff first, re-anchor
second, change the target last.** Skipping the first step is exactly how the
0.84.2 round produced 78 citations that quietly pointed at the wrong
statements with nothing turning red.

### A plan for the built-in tools, with a board you can run

`docs/plans/tool-parity.md` is the execution detail for **WF-BUILTIN** — the
eight built-in tools (read/write/edit/bash/grep/find/ls/powershell) against
**Pi 0.85.1**, in four items:

| | item | criterion (one command, one exit code) |
|---|---|---|
| **T1** | re-capture every tool's **contract** (description + parameter schema) from 0.85.1 — nini's are transcribed from 0.84.2 and all seven differ | `python3 scripts/pi-tool-contracts.py --compare` |
| **T2** | add the missing **`ls` tool** (Pi's coding layer; `path` + `limit`, default 500) | `python3 scripts/tool-parity-check.py --quick` |
| **T3** | **tool set → system prompt**: Pi only lists a tool in "Available tools" when the caller gave it a one-line snippet, and the guidelines depend on which tools are enabled (`hasBash && !grep && !find && !ls` → "Use bash for file operations like ls, rg, find"). nini has neither rule, and its prompt is assembled in `nini-core` while Pi 0.85.1 assembles it in **`pi-ai`** — the layering is inverted there | `cargo test -p nini-core --test prompt_tool_linkage` |
| **T4** | **truncation semantics**: Pi has one `truncate.js` (50 KiB head/tail, 500-char grep lines); nini has per-tool implementations (bash 1 MiB / 2000 lines) | `cargo test -p nini-tools --test truncation_parity` |

Every item states how to make its own assertion go red, because a criterion
that cannot fail is decoration. The board starts red on purpose — it is the
baseline:

```
T1 ✗  7 个工具与 0.85.1 不一致：bash edit find grep ls read write
T2 ✗  crates/nini-tools/src/ls.rs 不存在
T3 ✗  测试不存在
T4 ✗  测试不存在
```

In CI the board runs as a **report** (`continue-on-error`) until the plan is
done; then it becomes a hard gate.

### `/export` now honours the path you give it

Pi's `/export` says *"Export session (HTML default, or specify path:
.html/.jsonl)"*. nini **declared that argument and then ignored it** — the
signature was literally `_args` — so the file always landed in the exports
directory no matter what you typed. Declaring a parameter the implementation
does not read is a dishonesty bug (T4), and the ledger had it as B1b.

`/export <path>.html` writes the transcript there; `/export <path>.jsonl`
writes the **session** (Pi's own JSONL format, first line the session
header); any other extension is refused **out loud** — *"use .html or
.jsonl"* — instead of quietly writing somewhere else. With no argument the
behaviour is unchanged (HTML into the exports directory).

### Esc finally means something different in different contexts

Pi does not have one Esc handler: it **replaces** the handler before entering
compaction, a retry or a branch summary (`autoCompactionEscapeHandler`,
`retryEscapeHandler` — see the EscapeTarget in `interactive-mode.ts`), and
puts the old one back when it leaves that context.

nini had one if-else chain (completion → search → pending quit → running →
clear), so "Esc during compaction" had no meaning of its own — it happened to
land in the "running" arm, which is close, but it was not *designed*.

There is now an explicit `EscapeTarget { Idle, Agent, Compacting, Retrying,
BranchSummary }`, derived from the agent's phase, and Esc dispatches on it:
Idle clears the input, while Compacting/Retrying/BranchSummary interrupt the
turn — so the text you are typing is never thrown away by an Esc in the
middle of a compaction.

The two dispatch points (the runtime's key handler and `apply_action`) used
to be **two independent if-else chains** — the same "one truth, several
copies" defect this project already paid for in its keymap. They now share
one decision function, `escape_action()`.

One difference from Pi remains: Pi cancels *only* the compaction and lets
the turn continue; nini interrupts the whole turn (its compaction is local
and takes milliseconds). Tracked as gap **A2b**.

### Context compaction has a lifecycle now — and the code that was dead is alive

nini detected a context overflow, compacted, and carried on — **silently**.
There was no phase, no flag, nothing. Which meant that
`runtime.rs`'s branch *"if compaction is in progress, queue the message
instead of spawning an agent"* was **unreachable dead code**: the flag it
tests (`run_state.is_compacting`) was never set by anything. Pi has an
explicit meaning there (`agent-session.ts#queueCompactionMessage`); nini had
a comment describing one.

The agent now emits a `Compacting` phase around the compaction and clears it
afterwards, on **both** overflow paths — the recoverable length stop *and*
the provider's `StreamEvent::Error`, which is the one that arrives in
production (providers map HTTP 400 to it). The TUI turns that phase into
`run_state.is_compacting`, so the queueing branch is live: a message typed
during compaction is queued and delivered with the next turn instead of
starting a second agent.

The phase is carried as a **stable machine tag** (`AgentPhase::tag()`), not
as the `Display` string. The TUI used to decide "are we compacting?" by
`starts_with("compacting")` — a display format that, if it ever changed,
would have silently disabled the whole mechanism with nothing going red.

An independent review of this change found three critical problems in it —
a queue that was dropped while the comment claimed it was handed back, a
`None` branch that never ended the lifecycle (the flag would have stayed
true forever, and the TUI would have queued every later message and run
none of them), and a missing reset when a run ended. All three are fixed,
each with an oracle and a mutation check.

What is **not** fixed yet: pressing Esc *during* a compaction should cancel
the compaction and let the turn continue — Pi swaps its Esc handler per
context. nini's Esc is still one if-else chain, so that is tracked
separately (gap **A2b**, part of the EscapeTarget work).

### A message you typed during an interrupt no longer disappears

The A1 fix made Esc hand the editor back immediately — which is right — but it
also created a hole: a message submitted in that window was **queued** (the
agent was still winding down, so a second agent must not start), and then
**nobody ever picked it up**. The agent loop polls for steering messages
*during* a turn; once the turn is over there is no poll left, so the message
sat in the queue forever. What the user typed was simply gone.

Pi solves this in its session layer: when a run settles, the session sends
the pending messages as follow-up turns. nini's equivalent is the runtime
loop, and it now does the same thing: when a turn ends (or the watchdog
reaps it) and messages are queued, the loop sends them as **new turns** —
one message per turn, in order, so the order is preserved and each message
gets its own turn, exactly like Pi's follow-up shape.

The user does not press Enter again. A message already shown in the
transcript (it was shown when it was queued) is written to the session but
**not displayed a second time**, and the number of automatic deliveries is
bounded so that "delivered → the user queues another → delivered again"
cannot loop forever.

### A conversation no longer disappears when you close the TUI

nini started, ran, and **never wrote a session file**. The footer said
`[no session]`, `/resume` listed nothing, and everything said in a session
was gone the moment the process exited — unless you happened to run `/new`
first. Pi creates a session file per conversation, under
`~/.pi/agent/sessions/<project>/`.

nini now does the same, with Pi's shape:
`~/.nini/agent/sessions/<project>/<timestamp>_<suffix>.jsonl`. The startup
path and `/new` share one helper (`paths::new_session_path`), so the files
sort the same way in `/resume`; the suffix keeps two sessions opened in the
same second from colliding (the second would have overwritten the first).
The file is written on the first flush, so starting and quitting immediately
does not litter empty files.

The footer now shows the session id instead of `[no session]`, and when
there is no agent directory at all, nini says so plainly rather than
letting the user believe the conversation was saved.

Also: the no-TTY banner said **`nini v0.4.0`** while the binary was 0.10.8.
It now reports the real version.

### The conformance fixture is now Pi 0.85.1's own output — and it proves the graph

The session fixtures were recorded from **Pi 0.84.2**, and their values were
scrubbed: every entry id was replaced with an 8-character hash *without*
carrying the change through to `parentId`. Seventeen of twenty-one parent
references dangled, so the fixture could prove **line-level schema** and
nothing else — not `get_path`, not compaction reconstruction, not branch
selection. One of its own tests pinned that limitation so it could not be
mistaken for a property of Pi.

`scripts/pi-session-record.sh` now records the real thing: it starts the
scripted mock provider, drives the **installed Pi 0.85.1** through a turn
that includes a tool call, and takes the session file Pi wrote. Only the
path is scrubbed; **ids, parent ids, timestamps and bodies stay verbatim**.

So the fixture now proves two things at once:

- every line Pi writes is readable by nini (`failed == 0`);
- **the parent chain resolves completely**, so it can be used to test
  everything that walks the tree;
- and it contains the full turn shape — user → assistant(`toolCall`) →
  `toolResult` → assistant(text) → user → assistant(text) — because **tool
  calls and tool results are recorded in Pi's sessions**. nini's own P0.1
  notes that nini *writes* without them; this proves nini cannot *read*
  without them either.

The old 0.84.2 fixtures stay, labelled as historical evidence in
`fixtures/README.md`. CI re-records the fixture and compares its **shape**
(entry types and role sequence) — ids and timestamps differ every time,
because a real Pi wrote them.

### The tools: seven of Pi's eight, with the contract checked against Pi's own runtime

The built-in tool set now matches **Pi 0.85.1** — `read`, `write`, `edit`,
`bash`, `grep`, `find`, `ls` — down to the tool descriptions, the parameter
schemas, and the prompt contributions. The only exception is `powershell`
(Windows-only in Pi), which nini does not ship.

**How the comparison is made.** Not by transcribing Pi's source: Pi's tool
descriptions are *template literals* (`Output is truncated to
${DEFAULT_MAX_BYTES / 1024}KB`), so reading the source yields the wrong
string, and comparing it against nini's Rust literals compares two *ways of
writing* rather than one contract. `scripts/pi-tool-dump.mjs` now **executes
Pi's own `createToolDefinition`** and freezes the runtime values — description,
parameter names/types/descriptions, `required`, `promptSnippet`,
`promptGuidelines` — into `references/pi-0.85.1/tool-contracts.json`.
`crates/nini-tools/tests/tool_contract_parity.rs` asserts nini against that
file, tool by tool.

**What the alignment exposed** — four behavioural differences that no schema
comparison would have caught:

- **`bash` had a 120-second default timeout.** Pi's contract says "optional, no
  default timeout". nini's cap would **kill a long build** — exactly the thing
  a user asks an agent to do. Now there is no default timeout; an explicit one
  is still bounded.
- **`read`'s `offset` was 0-indexed** while the contract (now Pi's) says
  1-indexed. A contract that lies is worse than an inconsistency: the model
  would read the wrong line. Both are now 1-indexed.
- **`grep` advertised three parameters** (`pattern`/`path`/`include`) while Pi
  has seven. The model never used what it was not shown — `glob`,
  `ignoreCase`, `literal`, `context` and `limit` are now implemented, and
  `include` is renamed to Pi's `glob`.
- **The output formats differed**: grep printed `path:line:content` where Pi
  prints `path:line: content` (with a space), and Pi truncates long lines at
  500 characters.

**The system prompt now follows Pi's rules**, which nini did not have at all:

- a tool appears in "Available tools" **only when it provides a one-line
  snippet** (Pi: `visibleTools = tools.filter(name => !!toolSnippets?.[name])`);
- the guidelines depend on **which tools are enabled** — Pi emits "Use bash
  for file operations like ls, rg, find" only when there is a shell but no
  grep/find/ls;
- two guidelines are always present ("Be concise in your responses", "Show
  file paths clearly when working with files");
- and the sections are assembled **exactly once** — the CLI used to build them
  and the agent built them again, so the model saw the same instructions twice.

**One truncation path instead of five.** Pi has a single `truncate.js`
(2000 lines *and* 50 KiB, whichever comes first; head never splits a line,
tail may keep half a line; single lines cut at 500 characters). nini had a
per-tool implementation with a 1 MiB budget — twenty times Pi's, so the same
command consumed twenty times the context. `crates/nini-tools/src/truncate.rs`
implements Pi's semantics, and `scripts/truncate-oracle.mjs` **executes Pi's
own `truncate.js`** to freeze the expected values
(`references/pi-0.85.1/truncate-oracle.json`) that
`crates/nini-tools/tests/truncation_parity.rs` asserts against. `bash` now
also spills the full output to a temp file and says so, because its contract
promises that ("If truncated, full output is saved to a temp file") — a
description that lies is a bug.

An independent review of the plan found five holes in it (the comparison was
heuristic, the ordering rationale was wrong, two checks could pass vacuously,
and the prompt was assembled twice); all five are closed, and the plan records
the corrections in `docs/plans/tool-parity.md` §3.5 and
`docs/reviews/tool-parity-review.md`.

### The tools are two different projects, and now they are labelled as such

Pi's own words (`dist/core/sdk.d.ts`): `noTools: "builtin"` disables "the
default built-in tools (**read, bash, edit, write**) but keep
**extension/custom tools** enabled", and `customTools` registers "in
addition to built-in tools".

- **Original built-in tools** — functions that ship with the binary:
  `read/write/edit/bash` (harness layer) and `grep/find/ls` + `powershell`
  (coding layer). nini has six of the eight, **missing `ls`**, and every
  description was captured from **0.84.2** and never re-captured.
- **Extension tools** — plugins registered by third parties. **Pi ships none
  by default** (its one built-in extension, llama.cpp, is hidden and registers
  no tool). The contract is a different animal: an extension tool can bring
  its own `renderCall`/`renderResult`, receive `onUpdate` and a `signal`, and
  contribute prompt fragments.

nini already has **half** of the extension contract — `Tool::system_prompt_contribution()`
is Pi's `promptSnippet`/`promptGuidelines` equivalent, assembled
deterministically. What it lacks is the other half: **no per-tool renderer
registry, no streaming update callback, no signal** in `ToolContext`. So the
honest statement is not "nini has no extension runtime" but: **a nini
extension can contribute a function-shaped tool and a prompt fragment, but not
a tool with its own appearance and streaming progress.**

`references/pi-0.85.1/tool-contracts.json` now holds Pi 0.85.1's tool
contracts, and `scripts/pi-tool-contracts.py --compare` reports where nini
still speaks 0.84.2 (all seven differ).

### The plan was rewritten, because the plan had holes

`docs/plans/parity-with-pi.md` is now **v3**. The v2 plan was audited and
found to have thirteen holes, five of which would have sent an executor
somewhere wrong (the most serious: its "Pi cannot be triggered offline"
branch allowed the P0 to be deferred behind P2 work, with no owner in the
loop). v3:

* moves the gap table out of Markdown into `scripts/parity-gaps.json`, so
  every count is produced by a script instead of remembered — the plan had
  convicted itself of "hand-counted numbers are unreliable" and then kept
  hand-counting;
* locks the behaviour layer: Pi 0.84.2's source is snapshotted into
  `references/pi-0.84.2/` with a sha256 lock, and
  `scripts/pi-oracle-lock.py --verify-refs` resolves every one of the **89**
  line-number references in the tree (v2's plan counted 31 — it had only
  counted the `.js` ones) and reports the ones that drifted;
* makes every exit criterion a command with an exit code, including the ones
  that used to be "tick the box" or "look at it in tmux";
* resolves the conflict with `docs/GOALS.md`, which had a second, different
  ordering rule and a second "only list".

`scripts/plan-selfcheck.py` checks that the plan and the ledger still agree
(9 checks, all green), and `scripts/parity-gap.py` refuses to report on a
ledger with an empty field.

### Two things this round found that the ledger did not know

* **A5 — the TUI does not create a session file.** The footer says
  `[no session]` and the conversation is gone after exit; only `/new` (or
  `/fork`) creates a file. Measured on v0.10.7. The README's known
  limitations claimed the opposite ("sessions themselves are persisted"), so
  both READMEs now say what the binary does. Tracked, not fixed — it is a
  product decision, and it is bigger than this round.
* **A6 — a queued message is not delivered after an interrupt.** Pi steers it
  into the running turn; nini only flushes the queue on the next spawn, so a
  message typed right after an Esc waits for another Enter.

The provider counts in the docs were wrong too: Pi 0.84.2 ships **40**
builtin providers (the plan said 51) and nini implements **9** (the plan said
5). Both READMEs and `docs/GOALS.md` now carry the measured numbers.

## v0.10.7 — the ASCII stand-in had to cover the whole box-drawing block (2026-10-23)

1550 tests, all green. v0.10.6 fixed the frame width; this completes it.

### One character was missing, and it was the one that showed

The ASCII stand-in for a terminal that draws ambiguous characters two
cells wide was a hand-written list. It had every box-drawing character
except `┤` (U+2524) — the right-hand junction of a table's separator
row. So every separator was one column wider than the rows above and
below it: the frame fitted, and the borders did not meet.

The list is now a **range rule** over the whole block: horizontal to
`-`, vertical to `|`, corners and junctions to `+`, block elements to
`#` and `.`. A character cannot be missed by being forgotten.

### The test that would have caught it

The frame test measured whether a row *fits* the terminal. It could not
see a frame that is the right width and still wrong, so it is joined by
two assertions:

* rows are grouped into bordered blocks, and every row of a block must
  have the same width as the first;
* the measurement ignores the trailing padding — the buffer is always
  the terminal's full width, so measuring it would say every row is
  exactly as wide as the terminal and the alignment question would
  never be asked.

Verified by injection: halving the rule segments again (the mistake this
change fixes) turns the assertion red with `a bordered block is not one
width`.

## v0.10.6 — the frame was drawn at twice the terminal's width, because of the box-drawing characters (2026-10-23)

1550 tests, all green. The report's second photo: every row shifted by a
different amount, and the horizontal rules cut in half.

### The frame was twice as wide as the terminal — because of the box-drawing characters

Every character nini draws as chrome is East-Asian **Ambiguous**: `─ │ ┌ ┐ └ ┘ ├ ┤ ┬ ┴ ┼`, the `░ ▓ █` context bar, `• ▸ ✓ ✗ ❯ ↑ ↓`, and the braille spinner. `unicode-width` — and most terminals — draw those one cell wide. A terminal configured for a Chinese, Japanese or Korean locale very often draws them **two**.

That is not cosmetic. A row of `cols` cells carrying *k* ambiguous characters is `cols + k` columns wide in such a terminal: the row overflows, the terminal folds it, and **every row below it moves down a line**. One rule is enough to shift the whole lower half of the screen — the transcript, the input box, the cursor. Measured on this repository's own TUI capture at 100 columns: **501 of 4920 rows overflow, the widest at 200 columns**. That is what the report's "乱码 + 下划线" looks like, and why each row in the screenshot was shifted by a different amount.

There is no capability query for this, so nini now **asks the terminal**: it writes a known number of `─` on a scratch row, sends a Device Status Report, and reads back where the cursor ended up (`crates/nini-tui/src/ambiguous_probe.rs`). Eight characters, one column each → narrow; sixteen → wide. The ladder is measure, then the locale, then the historical assumption; and `NINI_AMBIGUOUS_WIDTH=wide|narrow` overrides all of it, because a terminal that does not answer the probe (tmux does not) or does not follow its locale is a real thing.

In wide mode the frame is drawn with one-cell ASCII stand-ins — box drawing to `+-|`, bars to `#`, bullets to `*` — and every layout decision is sized with the widths the terminal actually uses, including the table frame's minimum (Pi's `3n + 1` becomes `7n + 2`). The assertion lives in `crates/nini-tui/tests/frame_fits_cjk_terminal.rs`: no row of the frame may exceed the terminal *when measured the way a CJK terminal measures it*, at 60/80/100/120 columns, for every kind of line nini can draw — prose, tables, quotes, code fences, tool calls, tool results, bash output, and the running status line with its spinner and context bar.

## v0.10.5 — a character cut in half by the network killed the whole turn (2026-10-22)

1548 tests, all green. The report is 「一遇到复杂任务/工具调用任务就乱码」, and
v0.10.4 fixed one cause of it. This is another one, and it is the one that
matches the report's shape: a *streaming* failure, in Chinese, while a task
is running.

### The parser decoded each chunk on its own

`SseParser::feed` decoded **each network chunk in isolation**:

```text
let s = std::str::from_utf8(chunk).map_err(|e| SseError::InvalidUtf8(e.to_string()))?;
```

A chunk boundary is wherever the network put it, and a Chinese character is
three bytes long — so one of every three of them lands on a boundary from
time to time. The chunk that holds the first byte of a character is not
valid UTF-8 on its own, and the decoder said so: `ProviderError::Sse`, the
turn died, and the screen kept a half-written answer and an error.

The bytes of a character that has not finished arriving are not an error —
they are a character in transit. The parser now holds them and prepends them
to the next chunk. A byte that can never be valid (0xFF) is still an error,
because buffering it would hide a broken stream.

### The failure is now deterministic, and it is a script

"Every so often" cannot be an acceptance criterion, so the mock provider
grew a `--split-bytes` flag: it writes the stream in N-byte pieces, the way
a real network does. `scripts/e2e-hostile-stream.sh` then drives the **real
TUI** against hostile content — Chinese, emoji, a table, a heading, a code
block — and asserts that the answer is *whole*, that the table's columns
line up, and that no replacement character (U+FFFD) reaches the screen.

It fails on the published v0.10.4 binary:

```text
FAIL
  - the stream died with `invalid utf-8` — a character was cut in half by a chunk boundary
  - the answer is not complete on screen
```

and passes on the fixed one. That is the difference between "I think this
is fixed" and "the failure is a script that goes red without the fix".

## v0.10.4 — the TUI, the library and the terminal were all writing to the same screen (2026-10-22)

1540 tests, all green. The report was 「一遇到工具调用任务就乱码」: a tool call makes the screen garble.
Three defects, all of them two writers fighting over one row.

中文：nini 是一个干净的 Pi agent，用 Rust 重写——作者力求保留 Pi agent 最初的原滋味。
本版修的正是"TUI、库和终端同时往同一块屏幕上写字"这件事。

### 1. The library wrote to the terminal the TUI was painting

#### Two texts, one row

The report was "一遇到工具调用任务就乱码" — a tool call makes the screen
garble. The cause is one line, printed on **every** tool call:

```text
[nini] trust: cwd '/home/jin/nini2' is at Ask level; defaulting to Allow (v0.8 will add interactive prompt)
```

`nini_core::project_trust::check` prints it, and the default trust
level is `Ask` (there is no `trust.json`), so every ordinary user saw
it on every call. It went to fd 2 — the alternate screen the TUI is
painting — and the repaint interleaved with it:

```text
 nini   ⠼[nini] trust: cwd '/home/jin/nini2' is at Ask level; d5f3ulting 6o Allow (v0.8 will add interactive prompt)
```

The `5` and the `3` are the TUI's own `ctx 3%` and `out 662` digits.
The escape-sequence capture shows the polluted characters carrying
`[38;2;102;102;102m` — the status bar's own dim style. It was never a
terminal encoding problem: two writers, one row.

#### The choke point

The TUI is the only thing that owns the terminal, so it is the only
place where this can be fixed. While the TUI runs, fd 2 is now a
**pipe**: `crates/nini-tui/src/terminal_guard.rs` dups the real stderr
aside, points fd 2 at the pipe, and reads it on a background thread.
Every line becomes a `TranscriptLine::Notice` in the transcript — dim,
prefixed with `⚠`, and unmistakably not model output. The TUI's own
writes (`/copy` without a clipboard, a settings write that failed) took
the same road.

Three properties the guard has to keep, each with an assertion:

* **Nothing is lost.** A line the reader could not deliver goes back to
  the real stderr when the guard is dropped.
* **Nothing deadlocks.** If the reader thread ever stops, fd 2 is
  handed back immediately — otherwise the pipe fills up and the next
  `eprintln!` wedges the whole process.
* **stdout is untouched.** The renderer writes to stdout; changing
  stdout's meaning would break the frame, not fix it.

#### The recurrence has a name now

`crates/nini-tui/tests/no_terminal_writes.rs` reads the sources of
`nini-tui` and `nini-core` and fails on any `print!`/`eprintln!` that
is not on a short whitelist with a stated reason. The whitelist pins a
**count** per file, not a line number, so a new write in a whitelisted
file breaks the test too: an exemption has to be re-decided, not
silently widened.

### 2. The scroll indicator was painted over the transcript

The `↑ N more above` hint was drawn on the same
row as the first line of the transcript, and the `↓ N more` hint on the
row of the last one.

#### The hint ate the text

`render.rs` painted the transcript list into the whole transcript area
and then drew the overflow indicators on top of it — the first row for
`↑ N more above`, the last row for `↓ N more`. The indicator is 17 cells
wide, so the beginning of the first visible line was gone:

```text
 ↑ 30 more above r: turn `AppState` into ratatui `Frame` drawing calls.
```

(the line was `//! Render layer: turn `AppState` into …`). The same
overwrite chopped the input box's border into fragments — the
"underlines" the report showed.

The indicators now get a row of their own, and the transcript gets one
row less. Which row is reserved depends on the mode: the autoscroll
hint sits on the first row (there is content above the fold), the
user-scroll hint on the last (there is content below it). The decision
is made against the *full* height first, so "how much is hidden" and
"how much room is left" never depend on each other.

Everything that counts rows moved with it: the visible height, the
hidden-above count, the items skipped from the bottom, the page size
PageUp scrolls by, and the scrollbar's viewport — the bar describes
the content area, because the reader scrolls the transcript, not the
hint.

### 3. The review found three new problems — one of them worse than the bug

An independent review (`nini-reviewer`) of the two fixes above found
that the root cause was right and the *edges* were not. Three of its
findings were serious enough to be fixed before shipping.

**The exit could hang.** The guard turned fd 2 into a pipe and its
`Drop` joined the reader thread — which only returns when every write
end of that pipe is closed. The external editor is spawned with
inherited stdio, and `$EDITOR=code` (without `--wait`), `emacsclient` or
`gvim -f` all leave a daemon holding the descriptor. So Ctrl+D never
returned the shell, on a terminal that had already left the alternate
screen. That is worse than the garbled screen it replaced.

The stop is now a signal, not an EOF, and the wait is bounded: a
self-pipe tells the reader to stop, a completion channel with a timeout
means a wedged reader is detached rather than waited on, and the editor
is not a pipe citizen at all — the guard is suspended while it runs, so
the editor's own diagnostics reach the user's terminal.

**The slot was claimed with a check-then-act.** Two threads could both
be halfway through installing the guard, and the second one would save
*the pipe* as "the original stderr". A failed thread-spawn left the
global slot pointing at a descriptor that was about to be closed: every
later install was refused, and the panic hook's `dup2` pointed fd 2 at
whatever that number meant by then. The slot is claimed with one
compare-and-swap now, and a failed install leaves nothing behind.

**The reader blocked on the render loop's lock.** It took the state
lock to push a notice, while the render loop held the same lock for
whole key handling. A writer filling the pipe could block the process.
`try_lock` now, and a line that cannot be delivered goes to the real
stderr at exit instead of waiting.

### 4. stdout was invisible to the test that guards the screen

The guard captures stderr. stdout is the screen the renderer paints on
and cannot be captured — so a stdout write during a TUI session is the
original defect, unfixed. And the test written to prevent a recurrence
could not see it: it grepped four macro names, treated `print!` and
`eprintln!` as the same thing, and scanned two crates. Measured: turning
one `eprintln!` into a `println!` in a whitelisted file left the test
green, and the bug was back.

stdout and stderr are judged separately now. stdout is a violation
everywhere except the one-shot commands (`nini info`, `nini demo`,
`--list-models`), which never open a TUI. stderr stays allowed in the
files that are listed, with the count pinned. Every crate is scanned,
`writeln!(io::stdout(), …)` is caught as well, a whitelist entry whose
file no longer writes is reported as a stale exemption, and a new crate
that nobody scans fails the test.

### 5. The copy fallback put a whole answer into the transcript

`/copy` without a clipboard used to print to stdout — the alternate
screen, which is how a copy became garbage. It became a transcript
notice instead, and then it became too right: the whole assistant
message went in. A 200 KB answer is 200 KB of rendered rows, all of it
indexed for search, all of it in the HTML export, for a fallback whose
job is to show the reader something they can copy from somewhere better.
The notice carries the head of the message and a pointer to the rest.

Two smaller corrections in the same pass: the `↓ N more` hint stayed on
screen when a stale scroll offset said there was more below while every
line was already visible (and it took a row the content could have used),
and the trust test that claimed a trusted project "never asks" only
asserted the decision, not the silence.

### 6. The second review found four things that were not true

The fixes above were reviewed again, independently, and the review found
that the *repair* had four defects of its own — none of them the
garbled screen, all of them the project cares about more: claims that
were not true.

**The copy fallback counted bytes it never copied.** It said "copied 3482
bytes to the transcript" — 3482 being the length of the *source*
message, while the transcript received a truncated copy of it. The
message now says what happened: the clipboard was unavailable, the
message is in the transcript above, the full text is in `/export`.

**A notice reached the HTML export unescaped.** A notice can carry
model output (the copy fallback puts the assistant's text in one), so a
`<script>` in a model answer became markup in the exported file. Notices
are escaped like every other content that reaches the export.

**A notice was clipped instead of wrapped.** It was built as one string
and drawn in a `List`, which clips rather than wraps — so the tail of a
long diagnostic was never on screen. A notice that stops mid-word looks
exactly like the corruption this whole change was about.

**The order that keeps lines from being lost had no assertion.** The
guard has to stop delivering to the transcript before the alternate
screen goes away; the call was once missing and nothing noticed. There
is now a test that reads `runtime.rs` and fails if the order is wrong.

Two smaller ones: the dropped-lines notice now says *how many* lines
were dropped (and says it even when the reader thread was detached and
could not say it itself), and the structural test now catches
`print ! ("…")` — Rust allows whitespace between a macro name and its
`!`, and the test had been blind to it. The crate-coverage test was
also rewritten: it compared a list with itself, so it could never fail,
and it now compares the scan with a list written out by hand.

### 7. Five more claims that were not true

The third review round (and one end-to-end run that turned out to be
*testing the wrong thing*) found five more:

* **The exported session carried live markup.** The export escaped what
  the user typed and what the model said, but not the tool arguments,
  the bash command line, or the provider's stop reason. A model asked
  to `echo '<script>…</script>'` produced a working `<script>` in the
  exported HTML, which the user then opens in a browser.
* **The trust warning was printed under the trust store's lock.** While
  the TUI runs, stderr is a pipe; a blocked print held the mutex every
  other tool call waits for, so the agent could look frozen with no way
  out. The decision is now taken under the lock and printed after it.
* **The queue died with the queue.** A diagnostic that the reader had
  read but the render loop had not yet drawn was dropped on exit: not
  in the transcript, not in the scrollback, gone.
* **The "N lines were dropped" warning appeared twice** — once from the
  reader, once from the guard. A warning that appears twice is a warning
  nobody reads.
* **The provider could fail silently.** A missing API key left the TUI
  talking to a fixture provider while the status bar said
  `(openai-compat) MiniMax-M3.1-Flash-Preview`; the user's message went
  in and nothing came back. The reason is now a transcript notice, and
  the status bar names the fallback.

Plus two that were not "claims" but plain costs: the guard's batch was
drained one line at a time (now one operation on the transcript per
drain, which is an upper bound rather than a measured speed-up — the
per-line form did **not** copy the transcript, because nothing else
held a clone of it at that moment); and the scrollbar's thumb was drawn
in rendered rows but hit-tested in transcript lines, so a press on the
visible thumb made it jump.

### 8. The notice queue is the guard's own

The reader thread used to take the render loop's state lock to push a
notice — with `try_lock`, so it could never block. That was right about
the blocking and wrong about everything else: `try_lock` turns every
collision into a **lost** notice. The line went to the residual, and the
residual is written to the real stderr when the guard goes away, so the
user saw the diagnostic in their scrollback at exit, or not at all,
instead of in the transcript. It happened on the very first tool call of
a session, because that is when the render loop is busiest.

The reader now hands the lines to a queue the guard owns, and the render
loop drains that queue on every tick. The reader never touches the
state lock: a writer that fills the pipe cannot block, and a line is
never lost because the render loop happened to hold the lock at that
instant.

### 9. The trust warning repeated once per tool call

Routing stderr into the transcript made a second defect visible: the
warning was a fact about the *tool call*, and `check()` runs before every
call, so a twenty-tool-call task produced twenty identical rows.

It is a fact about the **project's** trust posture, so it is now stated
once per cwd (`ask_level_warning`). The test that says so is red when the
dedupe is removed — it was verified that way, not assumed.

### 10. The last review found a claim of ours that was not true

The end-to-end run that finally *worked* (it had been testing nothing:
no API key in a non-interactive shell, so the provider never started)
found four more things, and one of them was a claim we had written
ourselves.

**The claim was false.** The comment said every `push_notice` deep-copied
the whole transcript — because the render loop's snapshot holds another
`Arc` clone — so a 200-line drain copied the transcript 200 times and
froze the UI. It does not: the snapshot from the previous iteration has
been dropped by the time the next drain runs, so the refcount is 1 and
`Arc::make_mut` copies nothing. The comment, the paragraph here, and a
structural test that locked the false premise are all corrected. A test
that locks a false premise is worse than no test — it sends the next
reader looking for a cost that was never paid.

**The exit printed the tail before the head.** The guard flushes two
buffers on the way out: the queue (read before the guard started
closing) and the residual (read after). The reader writes the residual
out when it stops, and the queue was flushed *after* it, so the older
lines were printed last — a diagnostic that arrives in pieces showed
its tail before its head. The queue is flushed before the reader is
told to stop.

**The width was measured in the wrong terminal.** The CJK fix covered
the warning sign in the prefix; the body has ambiguous characters of
its own (`→`, `…`, `✓`, `•`), and a library diagnostic is full of them,
so the row was still one column per ambiguous character too wide in a
CJK terminal and the tail was still cut.

**The fallback could be talked out of.** The provider's failure was
reported once, in a notice. The notice scrolls away, and `/model`
wrote the model name straight into the state — so the status bar went
back to looking completely normal while the app was still talking to
the fixture, and the user had no way to tell that no model would
answer. The reason now lives in the state, and every later model change
says it again.

And `ProjectTrustStore::check()` — the "decide and print" shape this
whole campaign removed — is test-only now. It was a public API waiting
for the next person to put the print back under the lock.

### The installer named a repository that had been renamed (2026-10-21)

v0.10.3 is published (tag + release + binary asset); this is what came
out of shipping it.

### The one-liner that could not install anything

`install.sh` said `REPO="jinxumi/nini"`. The repository is
`jinxumi-oss/nini`, so **every** download 404'd — including the ones for
releases whose binaries were published and sitting there waiting:

```text
$ curl -sIL https://github.com/jinxumi/nini/releases/download/v0.10.1/nini-x86_64-unknown-linux-gnu.tar.xz
HTTP/2 404
```

The header's own one-liner carried the same wrong slug, so the documented
command fetched a 404 and piped it into bash. The fix is one string; the
part that mattered is the **assertion** that did not exist: `install.sh`
is shell, the suite is Rust, and no test ever read the file. The 404 was
invisible from inside the repository — the tag existed, the release
existed, the asset existed, and the installer was the only broken link.
`crates/nini-cli/tests/installer_source.rs` now checks the script
against the world rather than against itself: the slug the releases are
published under, the one-liner in the header, and the asset naming
convention the published releases carry.

### The gate caught its own author

That fix is a `fix:` commit, so `scripts/invariants.py` counted it as a
new invariant — and with no assertion, the bare-invariant count went
**1 → 2** and `scripts/gate.sh` went red. Which is the gate working:
a fix without an assertion is a fix that can recur. The assertion above
brings the count back to 1.

## v0.10.3 — the audit that asked what a fix costs when it leaves no assertion (2026-10-19)

1488 tests, all green. The theme: **every parity claim in this file had a
fixture of its own making.** Two of them turned out to be wrong about the
real Pi, and the way they were wrong is now measurable.

### What a fix without an assertion costs

`scripts/invariants.py` walks all 90 `fix:` commits — each one a real
failure whose subject is already a decidable invariant — and asks whether
any test asserts on the fix. Of 90: 64 shipped their own test, 8 were
corroborated elsewhere, **18 have no assertion at all**. Regression
protection is 80%.

That was the opening position, and the campaign closed it at **1**: 67
ship their own test, 7 are corroborated elsewhere, 15 are now *declared*
(`//! invariant: <sha>`), and 1 is still bare — `78593581`, a second
clipboard entry point. `scripts/invariants.py` prints the tally and the
gate locks it at 1, so it can only go down.

That number is not the problem. The problem is that a test written inside
the same commit as the fix is **same-source**: it blocks regression, and
it cannot block the misunderstanding that produced the fix. `stop_reason`'s
casing and the 3 footer falsity copies both lived under green tests for
exactly that reason.

### The first oracle that could not have been written from the bug

`nini-ai`'s streaming `tool_call` had 4 unprotected defects of precisely
this shape — *args dropped on first chunk*, *inline-args emits no Stop*,
*single-shot and streaming share one Start*. `openai_wire_e2e.rs:18` says
its fixtures are **"hand-built"**, and a hand-built sample cannot catch a
wrong understanding: the sample and the parser share the one error.

So chain 2 was built. `scripts/capture-sse.py` proxies Pi to its provider
and writes each SSE event as it arrives — event granularity, because
`arguments` arrives in increments and the boundaries *are* the evidence.
What Pi actually sends, unedited:

```text
[0] delta is role only — content/tool_calls are absent, not null
[1] index:0 id name:"bash" arguments:"{"     <- a lone open brace
[2] index:0, no id, no name, arguments increment
[3] index:0, arguments:"}"
[4] finish_reason:"tool_calls", tool_calls null
[5] "choices":[] usage-only
```

Re-injecting the original bug turns exactly one of the 5 new assertions
red, with `input_json: Null`. An expectation corrected by that experiment:
nini's own `inline_args_on_start_chunk_emits_complete_stop` fails under
the same mutation, so these 5 are not "more tests". The real difference is
the **shape** being asserted — the existing sample puts a complete body in
the first chunk and its comment calls that "aiio-shape"; this provider
sends a lone `{` and streams the rest.

### TUI: record the screen, not my belief about it

`/hotkeys` printing `Home ?` was caught by looking at a screen. No test
caught it. Screen recording was impossible because model output varies —
so the upstream was replaced. Pi identifies providers by protocol, not by
who answers, which was verified rather than assumed: it drives
`scripts/mock-provider.py` and replies with the script verbatim. Same
script now feeds Pi and nini, so the difference between their screens is
the parity difference — deterministic, free, offline.

Four isolation traps, each measured: user skills leaked into the boot
screen (29 names — a snapshot, not an oracle), an empty trust store blocks
on a prompt, a reused tmux server inherits its old environment, and
`send-keys -l` corrupts input (`/hotkeys/hotkeys` one-shot, `0/ho`
char-by-char; `load-buffer` + `paste-buffer` is correct).

The screen then showed: Pi draws `/hotkeys` as a boxed table, nini emits
one flowing blob; and Pi binds `Ctrl+-` Undo, `Ctrl+Z`, `Shift+Tab`,
`Ctrl+X`, `Alt+Enter`, `Alt+Up`, and `/` `!` `!!`, none of which nini binds.

### Exports compared as data, because pixels were the wrong axis

Pi's `/export` is a self-contained HTML whose `entries` sit in a `<script>`
as base64(JSON) — `{header, entries[8], leafId, systemPrompt, tools}`.
nini's is `render_transcript_html(&[TranscriptLine])`: it renders the
structure away before writing. 279,049 bytes vs 815 is the symptom.

Compared on content preservation, with a real exit code: Pi keeps all six
things that happened, nini drops `thinking` (8 structured entries vs 0).

### Two flags accepted, documented, and dropped

`--export <path>` (`main.rs` had `export: _`) and `--tui-mode`
(`tui_mode: _`) were both advertised in `--help` and discarded.
Measured: `nini --export /tmp/x.html -p hello` exited 0, `/tmp/x.html` did
not exist, and the HTML landed in `~/.nini/agent/exports/`. `--tui-mode` is
a real Pi flag; nini ships only the regular layout. Both are now refused
with a reason.

The interesting part is why no test noticed. `cli_flag_contract.rs` is
**enumerative** — it lists the flags it cares about — so a flag added later
and dropped on the floor was never caught unless someone remembered to add
it to a list. It is now **coverage-based**: read the source, find every
field destructured as `_`, require that each advertised one is named in a
refusal. That test found `--tui-mode` the moment it existed.

### A gate, with a baseline that cannot silently regress

`scripts/gate.sh` — fmt, clippy, two build profiles, tests, and two
baseline locks: bare invariants (**1**, down from the 18 the campaign
opened on) and unwired signatures (51) may not increase. Full-green tests are not the same as correct, so the gate locks
the trend instead of trusting the count. It was self-tested by lowering the
baselines: both checks went red, exit code 1.

Details and the open items (`tui-oracle.py`'s extractor is not yet
trustworthy and is kept out of the gate) are in `docs/invariant-audit.md`.

### The tag, corrected before it left the machine (2026-10-21)

This release was audited before it was published, and the audit found
three things that would have shipped broken:

- **`Cargo.lock` still said 0.10.2.** A clean checkout of the tag could
  not build with `--locked` — `cargo metadata --locked` exited 101. The
  lockfile now carries 0.10.3, so the tag builds the version it names.
- **The `--full` version check could only fail.** It grepped the output
  of `nini --version` for the word "commit"; the binary prints
  `nini 0.10.3 - 34ddd5a +dirty (...)` and never that word. The check
  now matches the sha it was always meant to match.
- **The README contradicted itself.** The badge claimed 1488 tests, the
  body claimed 1436, and the version stamps said v0.10.2. All three are
  corrected, and the gate now reads the body's count as well — one
  number, read in both places, equal to the measurement.

Two further corrections to the gate: an unparsable test count used to be
a *skip*, which is how a check quietly stops existing; and a
`//! invariant:` declaration now has to be backed by
`docs/invariant-verification.md` — for each declared sha, the bug that
was injected and the assertion that turned red.

## v0.10.2 — the binary could not tell you what it was (2026-10-18)

1428 tests, all green. Two themes, both found by asking a question of the
artifact rather than of the code: *which commit is this?* and *can this
binary do what its tests say it can?*

### A user's hook panic killed the whole session

`catch_hook_panic` (`nini-core/src/agent_hooks.rs:312`) exists so that a
**misbehaving user-supplied hook** degrades to a default and logs instead
of taking the agent down; `nini-core/src/agent.rs:2022,2057` does the same
around tool calls. Under `[profile.release] panic = "abort"` — which is how
nini has been built since it shipped — none of that ran. The process died
mid-turn, and the hook's own bug became the user's lost work. Pi's hooks
are TypeScript and cannot abort the process, so this was a behaviour-layer
divergence too.

It stayed invisible because **cargo forces `panic = "unwind"` for test
targets**, `cargo test --release` included. Every hook-isolation test in
this repo passed, under both profiles, while the shipped binary had the
guard compiled out. Verified both ways, with the real profile:

```console
$ cargo run --release --example panic_probe -p nini-cli
recovered: the release profile unwinds          # exit 0

# with panic = "abort" restored:
$ cargo run --release --example panic_probe -p nini-cli
thread 'main' panicked at panic_probe.rs:26:58
                                              # exit 134, no "recovered"
```

`examples/` is the only Cargo target that is built by the real profile
*and* is not a test harness, which is why the probe lives there and is now
a CI step. Cost of unwinding: 6 054 472 → 6 716 744 bytes (+11%).

### Four ways one number said four different things

`nini 0.10.1` was on its own an unanswerable question: the commit could be
nine behind the working tree, the release artifact could not name itself at
all, and `target/release` and `target/debug` were different programs
(`panic = "abort"`, overflow checks off, LTO on) claiming the same identity.
All four are now decidable:

```console
$ nini --version
nini 0.10.2 - 8c8a009 +dirty (2026-10-18 00:53:23 UTC) [release]
```

- `crates/nini-cli/build.rs` derives commit, timestamp, dirty and profile
  from git. The function's doc comment already promised "embedded by
  `build.rs`"; there was no `build.rs`, so CI's release artifact shipped
  `unknown (unknown)` and nothing noticed.
- `[profile]` is in the line because the two profiles genuinely are two
  programs. CI's `cli-smoke` now fails if it is missing.
- `rerun-if-changed` now covers `Cargo.toml`, after flipping `panic`
  relinked the binary while `--version` still reported the previous
  build's timestamp.
- `scripts/build-release.sh` builds, refuses to proceed if `--version`
  cannot name a commit, then smokes `info` / `demo` / `-p`.

### Also in this release

- **Six places where the TUI said one thing and did another** — the footer
  advertising keys the keymap does not have, search indexing 60 characters
  of each line, search hits that were never painted, `Up`/`Down` deleting
  the prompt, no scroll-to-top, and a thinking block that was a string
  rather than Markdown. Unreleased entries below keep the detail.
- A blockquote body carrying Pi's `mdQuote` + italic.
- One flake fixed rather than worked around: the bash timeout assertion was
  losing to scheduler noise at 2.5 s; the regression it guards takes 6 s.

### Upgrade note

Nothing to do. `~/.pi/agent/` config, session JSONL, and the slash-command
surface are unchanged.

## v0.10.2 · detail — thinking blocks and blockquotes render as what they are (2026-10-18)

Ten new tests; **1418 → 1428**. The last two items of the 10-17
audit list that had been implemented but not written up. Both are the
same shape of defect: **the palette and the header table promised a
rendering that the code did not perform.**

### A thinking block was a string

Pi renders each run of thinking blocks through a full `Markdown`
(`assistant-message.ts:147`), with
`fg("thinkingText") + italic` as the default style. nini split the
accumulated text on `\n` and handed the strings to the transcript, so
inside a reasoning block the model saw:

```text
  💭 - weigh the options
  💭 - **this part matters**
```

— raw list markers and raw emphasis delimiters, which models emit in
reasoning constantly. `thinkingText` was defined in the palette and
read by **nothing**; the block was drawn with `dim`.

`rich::render_thinking_block` now builds the Markdown first and applies
the style at the **outer** layer, so inline formatting sits on top of
`thinkingText` the way it does in Pi. The `  💭 ` gutter and the
continuation indent are nini's own and stay — Pi's label belongs to the
collapsed state only. The old `wrap_thinking_block` (v0.8.4, hard wrap
at 180 cells) is gone with it: wrapping is the renderer's job now, and
hard-wrapping text before it reaches the Markdown layer is what made
lists and fences unrenderable in the first place.

Pinned by `thinking_markdown.rs` (4 oracles).

### A blockquote body carried no style

`markdown.rs`'s own header table claimed the quote body uses `mdQuote`
+ italic. The implementation painted only the `│ ` border with
`mdQuoteBorder` and left the text with whatever inline formatting it
had — so `**bold**` inside a quote rendered bold, where Pi renders it
in the quote colour with bold on top.

The fix is applied at flush time rather than in `base_style`, because
Pi wraps the **finished** line (`quoteStyle(line)`,
`markdown.ts:557`). Patching the parser's base style instead is what
would leave the nested case wrong — which is precisely the case the
claim is about.

Pinned by `blockquote_style.rs` (6 oracles).

### What is still open from the same audit

One item survives, and it is the largest: **no syntax highlighting.**
Pi has `highlightCode` and uses it in the write tool's diff too. All
nine `syntax*` slots in the palette are dead; `theme.rs` says "reserved
for future synctact integration" and the README still does not say so.

## v0.10.2 · detail — Home jumps to the top, like Pi (2026-10-17)

Six new tests; **1412 → 1418**.

### The wiring, and why it is not a style choice

Pi binds `home` to `tui.altScreen.top` — "Scroll viewport to top"
(`pi-tui/src/keybindings.ts:208`) — and `end` to
`tui.altScreen.bottom`. That the editor *also* lists `"home"` for
`cursorLineStart` (`:186`) looks like a conflict, and it is one, resolved
by dispatch order rather than by intent:

```ts
// tui.ts:336
private inputListeners = new Set<TUIInputListener>();
// tui.ts:836
for (const listener of this.inputListeners) { … if (result?.consume) return; }
```

A `Set` iterates in insertion order, and `tui-alt-screen.ts:224` registers
the viewport's `handleViewportInput` at construction, before any child
component. `scrollToTop()` returns `{ consume: true }` (`:634`). So in
the full-screen layout **`home` reaches the transcript first, and the
editor's `cursorLineStart` is unreachable.**

nini had this exactly backwards, and had no top-jump at all:
`grep -rn ScrollToTop` over the workspace returned nothing. A user who had
scrolled back through hundreds of lines had one way forward: `PageUp`,
once per screenful — where `PageUp` counts `TranscriptLine`s and a single
one can render across fifty rows.

`Home` → `ScrollToTop`, `End` → `ScrollToBottom`.

### What the editor got instead

`MoveLineStart` / `MoveLineEnd` keep their real bindings: `Ctrl+A`, and
newly `Ctrl+E` — Pi's second key for each
(`["end", "ctrl+end", "ctrl+e"]`, `keybindings.ts:186`). Without this the
change would have traded one broken key for a missing one, which is what
P0-5's first draft did by redefining `move_to_start`.

### Two dispatch points, one of which dropped half the actions

`apply_action` is `pub` and its scrolling match was **entirely empty**:

```rust
KeyAction::ScrollUp | KeyAction::ScrollDown | KeyAction::ScrollToBottom => {}
// "this branch exists so the second key-dispatch site is exhaustive"
```

It has no production caller — only tests — but that is exactly how P0-5's
`Up`/`Down` stayed broken for three releases while tests passed, and how
the keymap ended up in three divergent copies the same day. The scrolling
is now one `scroll_transcript` / `scroll_to_top` / `scroll_to_bottom`
triple, called from both dispatch points.

### And a fourth copy, in the test suite

`tests/tui_e2e.rs` had `drive()` — commented "the same logic
`runtime::handle_key` uses, but inlined here". It had drifted three ways
while every test stayed green:

- `MoveUp` / `MoveDown` still called `recall_history(±1)` — the P0-5
  defect, so this file *could not* have caught it;
- `ScrollUp` / `ScrollDown` / `ScrollToBottom` were `{}`;
- `ScrollToTop` did not exist, so adding it did not compile.

`drive()` now delegates to `runtime::apply_action`. All 736 `nini-tui`
tests pass unchanged, which is the useful part: the expectations were
already right, the copy was just not the code under test. This is the
`nini-conformance` argument — "every test round-tripped nini against
itself" — applied to the test harness itself.

## v0.10.2 · detail — Up and Down could delete your prompt (2026-10-17)

Seven new tests; **1405 → 1412**. The last P0 from the 10-17 audit.

`Up` and `Down` were **only** a history browser. Both call sites did
`state.input.recall_history(±1)` unconditionally, so a single keypress
replaced the entire prompt buffer with an earlier message.

### Why that was destructive and not merely wrong

nini's renderer draws the input as several rows — `render_prompt` splits
on `\n` and paints a `❯` gutter per line — while `InputBuffer` had no row
concept at all: one byte offset, `move_to_start` / `move_to_end` meaning
"whole buffer", no way to ask which row the caret is on. The user *saw*
three rows, pressed Up expecting the caret to rise, and the draft was
gone. Rendering and editing disagreed about what a row is.

### Pi's ladder, implemented

`editor.ts:833`:

```text
  Up   : first row && (empty || browsing history || column 0)
            -> navigateHistory(-1)
         first row                        -> moveToLineStart()
         otherwise                        -> moveCursor(-1, 0)

  Down : browsing history && last row    -> navigateHistory(1)
         last row                         -> moveToLineEnd()
         otherwise                        -> moveCursor(1, 0)
```

The asymmetry is the point: **history is the fallback, not the action.**

Rows are *visual* rows — soft-wrapped, not just `\n`-separated — because
that is what Pi's `buildVisualLineMap` uses and what nini's own
`prompt_cursor_geometry` already computes for cursor placement
(`row = explicit_rows + column_in_line / width`). A caret that only
understood `\n` would disagree with the pixel it is drawn on for any
prompt wider than the box — the §22.4 family: the feature exists, the
arithmetic does not match the thing it describes.

All the geometry is in **display columns**, not bytes, or a CJK glyph
would put the caret mid-character and make Up jump sideways.

### The width dependency, which Pi has too

Vertical motion needs the prompt width, and the renderer is the only
place it exists. So `render_prompt` publishes it, mirroring Pi's
`this.lastWidth` — a second `AtomicUsize` next to the existing
`page_lines`, because `render_frame` takes `&AppState` and interior
mutability is the only route. It is published **unconditionally**: the key
handler must not depend on whether a cursor happened to be drawn.

`width == 0` (no frame yet) reads as "rows are `\n`-separated", so every
single-line prompt behaves exactly as it did before.

### One function, not two call sites

`handle_key` and `apply_action` each carried their own copy of this
match, and I fixed only the first — the tests went on failing because
`apply_action` was still calling `recall_history`. That is exactly how the
keymap ended up in three divergent copies (footer, `/hotkeys`, README)
earlier the same day, so the ladder is now a single
`move_prompt_vertically` both call.

`move_to_line_start` / `move_to_line_end` were added rather than
redefining `move_to_start` / `move_to_end`: the latter still mean "whole
buffer" and still back `Ctrl+A`, and silently changing `Ctrl+A` for every
existing user is not a fix, it is a second surprise.

### The oracle, and two wrong expected values

The first draft called `InputBuffer::move_visual_up` and set
`ui_state.prompt_inner_width` — neither exists yet, so it could not build
against the unfixed code. **A compile error is not an oracle**, and this
is the fourth time this project has lost a day to it. Everything now goes
through `runtime::apply_action` (same signature on both sides) and
establishes the width the way the product does, by rendering a frame.

Then two hand-written expected values were wrong and the implementation
was right:

- "a round trip restores the column" — no. Pi clamps to the target row's
  width and keeps nothing across rows; moving up into `line one` (8 cols)
  from column 10 leaves the caret at 8, and it comes back down as 8.
- The corrected draft then hand-computed the resulting byte offset and
  got *that* wrong too. It now asserts `(row, column)` from
  `visual_position` — the same "又一条我写错的期望值" the plan already logs
  twice (§19.6, §20.7).

A test whose expected value is derived by hand from a fixture is a test
that will be "corrected" to agree with whatever the code happens to do.

## v0.10.2 · detail — search found things and showed you none of them (2026-10-17)

Second half of the Ctrl+F fix in the entry below. Four new tests;
**1401 → 1405**.

Search was fully wired on the control side: `update_search_query` filled
`SearchState::matches` with line indices, the bar drew the `2/2` counter,
`n`/`N` moved `current`. Neither half of the *display* existed.

**The hits were not painted.** A TestBackend snapshot of a search with two
hits contains exactly one style across every transcript row:
`bg=Reset fg=Reset m=NONE`. Pi builds two closures at
`interactive-mode.ts:349` — `underline + bg(searchMatchBg) +
fg(searchMatchText)` for a hit, `bold + inverse` on top for the current one
— and hands both to the scroll view. nini's `searchMatchBg` and
`searchMatchText` were palette entries with no reader: the same dead-slot
shape as `mdCodeBlockBorder` (§32) and `thinkingText` (below).

**The viewport did not follow.** `search_next` moved `current` and wrote
nothing else, while `autoscroll` kept the transcript pinned to the tail.
Measured: a hit at line 60 of 121 in a 20-row frame, viewport showing
48–59, and pressing `n` left the screen byte-identical.

So the feature told you it had found two things and then displayed zero of
them.

### The fix

`SearchHighlight::{None, Hit, Current}` is threaded into
`items_for_line` and applied per `Span`. Two constraints shaped that:
ratatui resolves `span > line > item`, and every renderer in that function
sets a per-span foreground, so a `ListItem::style` would colour the
background and be ignored for the text; and `ListItem::content` is
`pub(crate)` in ratatui 0.29, so a post-pass over finished items is not
expressible — the paint has to happen while the `Line` is still ours.
That is why `items_for_line` now builds `Vec<Line>` and wraps at the end.

`reveal_search_match` sets `scroll_offset = total - 1 - idx` and clears
`autoscroll` (which otherwise takes the tail-aligned branch and ignores
`scroll_offset` entirely). It deliberately always scrolls rather than only
when off-screen: the renderer does not report visibility back into state,
and re-deriving it would duplicate the item-count cache the renderer owns.
`end_search` now calls `reset_view()`, because leaving `autoscroll` off
would strand the user scrolled into the past after they closed the search.

### Two more false greens, same family

The first draft of these tests passed for the wrong reason, twice over:

- `push_assistant` **appends to the current turn's line**
  (`push_assistant_raw` merges into the previous `AssistantText` until the
  turn breaks), so a 121-line fixture built from it was a **one-line**
  transcript. The "hit is 60 lines up" test was green on a fixture that
  contained one line.
- The viewport scanner matched `NEEDLE` in the **search bar's own query
  echo**, so "the hit must be on screen" was satisfied by the query text
  the user had just typed.

That is the same shape as the three `/hotkeys` tests: an assertion
satisfied by something else on screen. Four tests, three fixtures, one
lesson — a test that cannot distinguish the thing under test from its
neighbour is not covering it.

### And an unrelated flaky found while verifying

`bash::tests::timeout_does_not_sit_out_the_full_grace_period` failed one
full-workspace run out of four, then passed five times in isolation. It
asserts wall-clock `elapsed < 2500 ms` for work that takes ~1800 ms
unloaded, and a full run schedules ~87 test binaries. The bound is now
4000 ms — still far below the 6000 ms the pre-v0.8.9 behaviour needed, so
the regression it guards is still caught loudly.

## v0.10.2 · detail — four places where the TUI said one thing and did another (2026-10-17)

Found by an enumeration audit of `nini-tui` against the installed Pi
(0.84.2) source, not by user report. Six new tests; **1395 → 1401**.
All six were written to fail on the unfixed code first.

### The shape of it

The same defect lived in **three independent copies of the keybinding
table** — the footer's four branches, `/hotkeys`, and the README — and
all three disagreed with `default_keymap()` and with each other. Two of
the three advertised keys that **do not exist at all**:

| advertised | footer said | `default_keymap()` |
|---|---|---|
| `Ctrl+Z` | `undo` | **no such binding** (undo is `Ctrl+/`) |
| `Alt+Backspace` | `kill-word` | **no such binding** (`Ctrl+W` is) |
| `Ctrl+C` | `quit` | bound to `Abort` — which, with no popup open, **clears the input buffer** |

The third is worse than a dead key. The footer promised an exit and
delivered the destruction of half-typed input: the footer, the README,
and the implementation were three different claims about one key, and
the user's most likely reading of them was the one that lost data.

This is §35's family — a hint and an implementation that never met — one
version later, and it had grown a second and third copy meanwhile.

### The three tests that were hiding it

Fixing the footer turned three green tests red, and all three were false
positives rather than regressions:

```rust
let _ = dispatch(&mut state, &mut settings, CommandId::Hotkeys, "");
// ... then assert the frame contains "Ctrl+C"
```

`CommandOutcome::Output` reaches the transcript only because the runtime
pushes it; with the result discarded, nothing was ever added. The
assertion was satisfied by the **key hint bar**, not by the command. The
footer stopped lying about `Ctrl+C`, the three tests went red, and what
was underneath was a suite that had never checked a single command's
output reaching the screen. Two defects were covering for each other.

### Ctrl+F could not search a real answer

`line_summary_text_impl` is the *only* input `update_search_query` matches
against, and it truncated every assistant / thinking / tool-result line to
60 characters — under a doc comment calling it "suitable for transcript
search". Measured on an 88-character message:

```text
索引含 NEEDLE_AT_70 ? false
原文含 NEEDLE_AT_70 ? true
```

Model answers are routinely longer than 60 characters, so this was not an
edge case: `Ctrl+F` could not reach the text a user could see on screen.
The truncation is gone; the cost is one `to_lowercase()` + `contains()`
per keystroke over the line's own text.

### And a flake I had already located

`nini_core::logging` is a process-global `AtomicBool`, and `/debug` is one
of the 28 entries in `REGISTRY`. `dispatch_is_total_over_all_commands`
exists to call every command, so it wrote that global while
`debug_command_moves_the_real_logging_switch` read it as its baseline —
cargo runs those threads in parallel, and the test failed about one run
in ten. Fixed on both sides: `DEBUG_LOCK` in the test binary, and
`cmd_debug` now derives its new state from the global switch rather than
from the per-`AppState` field that could disagree with it. The second
change also fixes a real bug — after `--verbose` the CLI sets the global
while the field stays at its default, so the first `/debug` would have
switched logging *off*.

### Oracles

`tests/footer_binding_truth.rs` (2) and `tests/search_index_coverage.rs`
(4), plus `footer_quitting_mode_names_the_two_keys_that_actually_work`,
which replaces a test that had pinned the string `force-quit` — an action
that exists nowhere in the codebase.

The first draft of the footer oracle reported eleven unbound keys instead
of two, because I had guessed the modifier bit values instead of reading
them (`CTRL` is `0b010`, not `1`). A green test that cannot go red proves
nothing; neither does a red one for the wrong reason.

### `/hotkeys` is now derived, not written

It reads `default_keymap()` and labels every binding, so it cannot claim a
key the TUI does not have. First draft had two bugs the tests caught
immediately: characters rendered lowercase (`Ctrl+c`), and modifiers
compared with `==` instead of `contains`, which would have printed
`Ctrl+Shift+P` as a bare `Shift+P`.

### Still open from the same audit

Recorded here because this list is the audit's own record. Five of the
six items it named have since been fixed and each now has an oracle
that was red before the fix:

| Item | Fixed in |
|---|---|
| Search hits are invisible (`searchMatchBg`/`searchMatchText` defined, read by nothing; `search_next` did not move the viewport) | `feat(tui): six places where the TUI said one thing and did another` — `search_match_visible.rs` |
| Up/Down overwrite what you are typing (`InputBuffer` had no line concept, so `recall_history(-1)` ate the buffer) | same commit — `prompt_vertical_motion.rs` (visual-row geometry added) |
| There is no scroll-to-top (`grep -rn ScrollToTop` was empty; Pi binds `Home`) | same commit — `transcript_scroll_to_top.rs` |
| Blockquote bodies carry no style | `feat(tui): a blockquote body carries Pi's quote style` |
| Thinking text is not markdown | `feat(tui): six places where the TUI said one thing and did another` — `rich::render_thinking_block` |

**One item is still open, and it is the largest:**

- **No syntax highlighting.** Pi has `highlightCode` and uses it in the
  write tool's diff too. All nine `syntax*` slots in the palette are dead;
  `theme.rs` says "reserved for future synctect integration" and the README
  still does not say so.

## v0.10.2 · detail — an interrupt used to cost you your next four seconds (2026-10-16)

Reported as: "while nini is running, pressing Esc means I cannot type". Measured
in tmux against a provider that takes eight seconds to answer:

```text
  t≈ 2s after Esc   status "aborted"   footer "Enter retry  Esc clear"
  t≈ 6s after Esc   status "idle"      footer back to normal
  typing at t≈2s: discarded
  typing at t≈16s: works
```

### The cause: a state nothing returned from

`KeyAction::Abort` set `RunMode::Aborted`. Every input path gates on
`mode == Editing` — `handle_key`'s insert branch, `submit_user_input`, the
editor's own handlers — and nothing in the codebase ever moved *out* of
`Aborted` except the agent stream's `Done`, which arrives when the aborted
run winds down on its own. So from the keystroke after Esc until that
`Done`, every key was dropped with no message, no echo, no status change.

### Pi has no such state

```js
this.defaultEditor.onEscape = () => {
    if (this.session.isStreaming) {
        this.restoreQueuedMessagesToEditor({ abort: true });
    } else if (this.session.isBashRunning) { this.session.abortBash(); }
    else if (this.isBashMode) { this.editor.setText(""); this.isBashMode = false; }
    ...
};
```

`interactive-mode.js:2219`. The interrupt is synchronous and the editor is
usable the instant you press the key — no waiting for a stream to finish.

`RunMode::Aborted` is deleted. An abort returns to `Editing` and keeps
`run_state.status = "aborted"`, so the user still sees that the turn was cut
short.

### The footer promised a key that did nothing

`RunMode::Aborted` rendered `Enter retry  Esc clear`. There is no `Aborted`
branch anywhere in the submit path — `submit_user_input` returns unless the
mode is `Editing` — so `Enter` did nothing. The hint is gone, and the footer
offers `send`, which is true again.

### Oracles

`crates/nini-tui/tests/interrupt_editing_e2e.rs`. Stashing the source and
keeping the tests: **1 passed, 2 failed** —

```
an interrupt must not park the TUI in a state no key handler accepts
input in — every insert and submit is gated on Editing
```

They name `RunMode::Editing` and nothing else. `RunMode::Aborted` no longer
exists, so a test referencing it would fail to *build* against the parent —
and a test that cannot build is not an oracle, which this session has now
got wrong twice for the better.

### Still short of Pi

While a turn is *running*, nini still refuses input; Pi accepts it and queues
it (`restoreQueuedMessagesToEditor` is that queue). That gap is unchanged and
is not addressed here.

## v0.10.2 · detail — a thematic break was sixty columns of guess (2026-10-16)

The turn-divider fix above did not cover this report. "Long horizontal lines
late in a long task" had **two** sources, and the second one only shows up
when the model uses `---` — which it does constantly between sections of a
long answer, and which no scripted fixture ever produced.

`markdown.rs:466`:

```rust
// Use the full terminal width — but we don't know it here, so use a
// generous default. ratatui's wrap will clip anyway.
let rule = "\u{2500}".repeat(60);
```

The comment's premise was false. The caller *did* know: `rich.rs` holds
`max_width` and passes it to every other constructor in the same match arm.
`render_markdown(s, theme)` simply never received it.

### Pi's rule

`@mariozechner/pi-tui` `dist/components/markdown.js`, `case "hr"`:

```js
lines.push(this.theme.hr("─".repeat(Math.min(width, 80))));
```

Both halves matter. `width` because a rule that ignores it is not a rule,
it is a constant; and the **cap at 80** because that is what stops a rule
becoming a full-width band on a wide terminal.

### Why it hid below 60 columns

`rich.rs` truncates finished lines to `max_width`, so a 60-column rule
became a 40-column rule on a 40-column terminal. The old code was correct
below 60 and wrong above it — which is why the defect only appeared on the
terminals people actually use, and why it survived a look at narrow ones.

tmux, 100 columns, real binary, before → after:

```
line  4: ─= 60      line  4: ─= 80      ← min(100, 80)
line 37: ─= 89      line 87: ─= 89      ← prompt border, unchanged
line 39: ─= 98      line 89: ─= 98
```

### The fix

`render_markdown` takes the width, `MdState` keeps it, and `on_rule` uses
`min(width, 80)`. With no width — only reachable from tests or a degenerate
area — the rule is the shortest one that still reads as a rule (1), rather
than sixty columns of claim about a screen this code cannot see.

### The oracles, and two mistakes in reaching them

`crates/nini-tui/tests/markdown_hr_width.rs`. Stashing the source and
keeping the tests: **1 passed, 3 failed** — `expected the minimal rule when
no width is known, got 60`, and `each rule must follow min(width, 80), not
a constant: [60, 60]`.

They call `render_assistant_message`, not `render_markdown`, and the reason
is worth writing down: the first version called `render_markdown` directly
and **did not compile against the old code**, because that function is what
gained the parameter. A test that cannot build proves nothing — the same
trap the turn-separator tests fell into earlier in this same session.
`render_assistant_message(text, theme, max_width)` had its third parameter
on both sides of the fix.

## v0.10.2 · detail — a turn boundary is a blank line, not a rule (2026-10-16)

Reported as "the TUI still draws long horizontal lines". Reproduced in tmux
across four terminal widths, and the cause was a single line of code that
had been there since the first public release.

### The rule was `min(60, terminal width)`

`rich::render_divider` built `"─".repeat(60)` — sixty hard-coded
box-drawing characters, drawn after every turn and after the output of
nearly every slash command (`push_divider` has 20+ call sites). It knows
nothing about width, so what reaches the screen is the terminal clipping
it:

| terminal width | on-screen length | measured in |
|---|---|---|
| 200 | 60 — stranded mid-screen | tmux |
| 100 | 60 | tmux |
| 50 | 50 | tmux |
| 40 | 40 — a full-width rule | tmux |

The 40-column case is the report. At narrow widths it stops being a divider
and becomes a line across the screen.

### Pi draws no such line

Every message boundary in Pi is a `Spacer(1)`: `assistant-message.js:74`,
`:121`, `:131`, `:139`, `:144`, `bash-execution.js:30`,
`branch-summary-message.js:30`, `compaction-summary-message.js:31`. Not
one draws a rule. The single rule Pi does draw is sized from the real
width — `dynamic-border.js:18`, `"─".repeat(Math.max(1, width))` — which
is the prompt's own border, and which nini still draws correctly.

So this was never a rendering bug. It was an element nini invented, with a
length chosen once and never revisited, and with `render_divider_is_sixty_dashes`
asserting that 60 — a test that gave the defect a specification.

### The fix

`render_divider` is now `turn_separator`, and it returns one blank row.
`TranscriptLine::Divider` stays, and so do all 20-odd `push_divider` call
sites and the tests that count transcript lines: what a turn boundary *is*
has not changed, only how it is drawn. The separator is a single space
rather than an empty string — ratatui measures an empty `RLine` as zero
rows tall, which would have deleted the gap the rule was standing in for,
and the test that checks this fails if it regresses.

HTML export keeps `<hr class="divider">`; its stylesheet already carries
`margin:1em 0`, which is the HTML spelling of the same gap.

### The oracles, and their falsification

`crates/nini-tui/tests/turn_separator_e2e.rs`, stashing the source and
keeping the tests: **0 passed, 2 failed**.

```
at width 40, turn boundaries added 80 rule(s) to the frame
```

Two rules of forty — the defect, counted.

They compare a frame with turn boundaries against a baseline frame with an
empty transcript, rather than counting from a fixed row, because the
prompt's border is a legitimate `─` line and hard-coding a coordinate
would encode a layout guess.

One existing test, `transcript_width_e2e::clear_while_scrolled_up_resets_the_viewport`,
used "the divider is still visible" as its evidence that the renderer
works. That evidence died with the rule, so the probe is now a line with
content. The test's purpose is unchanged; its witness was the defect.

## v0.10.1 — one lock, eleven silent answers (2026-10-16)

### Release bookkeeping, stated plainly

The `v0.10.0` **tag points at `be783e9`**, which is where the GitHub Release
was created. The CI diagnosis quoted in the v0.10 section below (the
`RUST_BACKTRACE` step) landed afterwards, in `7009e55`, so that text is not
in the tag — it is in this release. The v0.10.0 assets were built from
`be783e9`, which is the state that text describes. The tag was not moved:
it is published, it carries a binary, and rewriting it is a destructive act
that belongs to the owner, not to the next commit.

The v0.10 release left `main` red: the `7009e55` run failed on
`ubuntu-latest` in `a3_seed::the_seed_carries_tool_calls_and_results`, with
the seed coming back as `[]`. The macOS leg passed that run, and had
SIGSEGV'd the run before it — so the note in v0.10 ("macOS is not green,
ubuntu passes") described a state that no longer exists and now describes
the reverse.

The failure was not a flaky test. It was a `try_lock`.

Tests: **1357 → 1360**.

### The category: contention encoded as data loss

`Session` lived in an `Arc<tokio::sync::Mutex<_>>`, and all eleven access
points took it with `try_lock`. Each one had invented its own answer to
"another thread holds it", and not one of them told anyone:

| Access point | What a busy lock meant |
|---|---|
| `session_context_messages` | an empty seed — the model is asked the next question with no history |
| `session_append_message` | the agent turn is never recorded |
| `session_push_message` | the user/assistant message is never recorded |
| `session_compact` | compaction silently does not happen |
| `transcript_from_context` | the transcript stops matching the session |
| `session_flush` | this write is skipped, and nothing logs that |
| `/tree`, branch summary | an empty tree; a status line stuck on "computing…" |
| `/fork` ×2 | "(fork: the session is busy — try again in a moment)" |

None of those is a state the product has. A lock held for microseconds by
another reader is not an error condition, and every one of those answers was
indistinguishable from the honest one: an empty session.

The contention was self-inflicted. `session_flush` holds the lock across
`write_to_file` — a full serialise of every entry plus an atomic rename —
and every turn end flushes. Measured on the pre-fix code, a 200-turn loop
read **198 empty seeds**: the flush thread owned the lock for the length of
the write and every reader looked straight past it.

### Why the lock was the wrong primitive

`tokio::sync::Mutex` exists for a guard that lives across `.await`. The
file's own comment claimed "`session` is held across `.await` points in the
agent task, so it needs the async mutex" — and that claim is false. Every
one of the eleven sites is a short synchronous section in an ordinary `fn`,
and the workspace contains exactly one `.lock().await`:
`nini-tools/mutation_queue`, a different crate and a different lock.

A mutex you cannot `.await` across is an invitation to `try_lock`, and
`try_lock` is where every silent failure above came from. The lock is now
`std::sync::Mutex`, poisoning recovered the way `lock_state` already
recovers it (`unwrap_or_else(|e| e.into_inner())`) — a panic while holding
the session lock leaves the session intact, and refusing to read it again
would turn a recoverable panic into total data loss.

### Fix — the flush thread no longer holds the lock across the write

Making readers wait is only correct if the wait is short. It is: the lock
is now held for one `Session::clone` and released, and the serialise and the
rename happen outside it. `Session` is `Clone`, so this costs one copy of
what was about to be written anyway.

What lands on disk is the session as of the flush call — what the previous
code wrote, minus the window in which every reader was blind. The write
error path moved from `eprintln!` to `tracing::error!`; a dropped session
write is invisible (the transcript shows the turn, a restart does not),
and `eprintln!` reached nobody unless a terminal happened to be attached to
the thread that lost the race. v0.10 wired `tracing`; this is the first
consumer on a path where losing it costs data.

`/fork`'s two "the session is busy" branches are gone. They could only ever
have been a lie told to a user mid-command.

### The oracles, and how they were falsified

Three tests in `crates/nini-tui/tests/session_lock.rs`, each written to fail
on the old code:

| Test | Fix | Property |
|---|---|---|
| `a_contended_read_yields_the_context_not_an_empty_seed` | the lock | a busy session is waited for, not reported as empty |
| `a_contended_append_is_still_recorded` | the lock | a message written under contention is still recorded |
| `flushing_does_not_make_the_seed_disappear` | the flush | 200 turn-ends, zero empty seeds |

`git stash` of the source, tests kept: **0 passed, 3 failed**, and the
assertion messages are the defects themselves. Two things were wrong on the
way to that, and both are recorded in the test file:

- The first version called `session.lock()`, which does not compile against
  `tokio::sync::Mutex` — so on the old code it *failed to build* rather than
  failing its assertions. A test that cannot run is not an oracle.
- The second version handed the lock to a spawned thread and read
  immediately. The holder had often not been scheduled yet, so a test of
  contention never contended and **passed on the code it was written to
  catch**. The holder now signals once the lock is actually held.

## v0.10 — Three chains that were built and never connected (2026-10-15)

A long task used to break in one specific shape: it would run, cross
the context window, and die. Not with an error — with the history
intact, nothing compacted, and a retry that could not succeed. The
cause was not one bug but a **category**: nini accumulates working
code that is never connected to anything, and the suite is green
because every test exercises the piece rather than the assembly.

Tests: **1280 → 1357**.

| Area | Change |
|---|---|
| **Compaction** | Pi's `_checkCompaction` runs after *every* assistant message; nini's ran between submissions. A run of 50 tool turns compacted **zero** times. Restored, routed through the session hook. |
| **Overflow** | The detector's error-message branch was dead — the production call passed `None`, and real 400s arrive on `StreamEvent::Error`, a different branch that treated them as fatal. Rewritten to Pi's three cases. |
| **Recovery** | No `_overflowRecoveryAttempted` equivalent: a failed compaction `continue`d with the same oversized context until `max_iterations`. Bounded at one, with an actionable message. |
| **Context bar** | `set_status_bar_usage` had no caller, so the status bar could only draw `ctx 0%`. `Usage` also dropped the cache counters Pi includes. Both wired. |
| **Project trust** | `/trust` persisted a decision and nothing ever read it during a run. A directory marked untrusted ran `bash`, `write` and `edit` anyway. Enforced through `BeforeExecute`. |
| **`-p` / `demo`** | Both called `build_tools()` directly, ignoring `--tools` / `--exclude-tools` / `--no-tools` **and** the trust gate. A restriction that holds in the TUI and evaporates in `-p` is not a restriction. |
| **`/fork`** | Copied transcript lines into a local variable and printed a count. No session, no file, no branch — so `/tree` had nothing to draw. Now `createBranchedSession`. |
| **CLI flags** | 16 accepted, described in `--help`, dropped. 5 now work; 11 refused with a reason naming the flag. |
| **Logging** | `tracing` initialised nowhere; `/debug` flipped a flag with no consumers. There was no logging at all. |
| **Themes** | `SettingsManager::theme()` returned `Theme::default()` and the runtime never read the settings at all, so `--use-theme`, `/settings` and the theme watcher all resolved to a hard-coded "dark". |
| **`/reload`** | Counted the skills on disk and discarded the count — the prompt is fixed per run, so nothing was reloaded. Now re-reads settings and names what cannot change. |

### Known issue in this release — macOS CI is not green

The `test (macos-latest)` job fails intermittently with **SIGSEGV** in
`nini-tui --test agent_wire_e2e`. `test (ubuntu-latest)` passes.

This predates the release: the v0.9.1 run of the same workflow failed on
macOS too (in a different test). It could not be reproduced on Linux,
including pinned to two cores, so the fix is not in this release and the
log says nothing about where it dies — a segfault gives no Rust backtrace.

What changed here is the diagnosis: the job now sets `RUST_BACKTRACE=1`
and names the job. Until it is reproduced, the honest statement is that
nini's macOS build is not continuously verified, and that is a real gap in
the release rather than a footnote to it.

> **Corrected by the `Unreleased` section above.** The `7009e55` run had
> macOS passing and `ubuntu` failing. The macOS SIGSEGV is still
> un-reproduced; the ubuntu failure had a cause, and it was in nini.

### Fix — a long run never compacted (Pi `agent-session.ts:1098` Case 2)

`agent.rs:956-975` had removed the in-run threshold check, on the
correct observation that a self-compaction never reached the session.
The follow-through was wrong: compaction moved to a check that runs
*between submissions*, and a single run never reaches it. A run of
50 tool turns therefore crossed the window with compaction disabled
for its entire life.

The check is back, routed through the session hook R2a built, so the
fold is persisted and the model's context and the session agree:

```rust
if let Some(result) = self.maybe_compact_at_threshold() {
    yield AgentEvent::Compacted { … };
    continue;   // the request below is built from the compacted history
}
```

Gated on a hook being present. Without one there is nowhere to persist
a summary, and an Agent that folds its own history records nothing —
the exact divergence A3 was right to object to.

### Fix — overflow detection could not see a real overflow

`agent.rs:1146` called `is_context_overflow(&stop_reason, None, …)`.
The `None` was the error message, so the only branch that matches a
real HTTP 400 (`overflow.rs:18-31`) never ran in the product. The
providers report the failure on `StreamEvent::Error`
(`nini-ai/src/openai.rs:418`), which reached a different arm that
classifies it as non-retryable (`agent.rs:216`) and ends the run.

`overflow.rs` is now Pi's three cases
(`pi-ai/src/utils/overflow.ts:134-162`): error-message patterns with
the non-overflow exclusions first (a throttled request must never
discard real history), silent overflow on a *successful* response
whose input exceeds the window, and the length-stop-with-no-output
case. The `Error` arm consults it before deciding fatality.

`is_recoverable_length` also gained Pi's `desiredMaxOutput > 0` guard
(`overflow.ts:172`) — without it an unset `max_tokens` resolved to a
`0 < 0` comparison that happened to be false for the wrong reason.

### Fix — recovery is bounded and says why

Pi allows one compact-and-retry
(`agent-session.ts:329/2001`) and, on the second failure, emits:
*"Context overflow recovery failed after one compact-and-retry
attempt. Try reducing context or switching to a larger-context
model."*

nini had no bound: `agent.rs:1179` `continue`d with an identical
oversized history, which overflowed again, until `max_iterations`
(50) tripped and the user saw `TooManyIterations` — a message that
says nothing about context.

The turn that hit the ceiling is now dropped whole — no assistant
message, no tool calls, no `turn_end` — and the request is rebuilt
from the compacted history, which is Pi's `willRetry`.

One deliberate deviation from Pi's ordering: a `length` stop that
*carried tool calls* is not compacted. Pi refuses that batch on
purpose (`agent-loop.ts:122`: *"its arguments may be truncated"*), and
compacting instead would run tools whose arguments were cut
mid-string. The next turn's threshold check does the compressing.

### Fix — the status bar's context bar (`set_status_bar_usage`)

The writer, the two fields and the renderer (`render.rs:390-405`,
`ctx 42% [████░░░░]`) all existed. Nothing called the writer, so
`context_used` stayed at its initialiser for the life of the process.
`AgentEventLite::Usage` also carried `(input, output)` and dropped the
cache counters, so the number could not have been right once wired:
Pi budgets with `totalTokens || input + output + cacheRead + cacheWrite`
(`compaction/compaction.ts:146`), and on a provider with prompt
caching the cached read is most of the context.

Context used is the **latest** turn, not a running total — the next
request carries the last context plus the answer to it.

### Fix — `/trust` now decides something

`ProjectTrustStore` has been fully implemented since v0.9.2 (atomic
0600 writes, per-cwd map, four levels, `check()`), `/trust` persists
and reads it back — and `check()` had **zero production callers**. The
`BeforeExecute` surface that exists to host such a gate had no
production implementation either, though the agent loop consults it
(`agent.rs:2019`).

So a security control displayed a decision and enforced nothing, which
converts "I marked this directory unsafe" into a belief. The gate
rides `BeforeExecute`, is keyed on the **session** directory rather
than the argument path (otherwise "untrust this repo" evaporates the
moment a call reads one file from elsewhere), and tells the user how
to change it when it denies.

`Ask` — the default, and the level a user who has never run `/trust`
is at — still allows. Turning a first release of this gate into a
prompt would break every existing session on upgrade.

### Fix — `-p` and `demo` had no tool policy at all

`nini -p "…"` is what CI and every script calls. It built its tool set
with `tool_registry::build_tools()` directly, so `--tools`,
`--exclude-tools`, `--no-tools` and `--no-builtin-tools` were accepted,
documented in `--help`, and applied to nothing — and the trust gate was
absent with it. All three entry points now share `build_run_tools`.

### Fix — `/fork` was a message, not a branch

`cmd_fork` copied `transcript_state.lines[..cut_at]` into a local
variable, appended the text `[fork] branch cut at user msg #N` to the
current transcript, and reported how many entries it had kept. Nothing
else happened. The code said so in a comment: *"We don't actually
create a new JSONL file here."*

So the branch could not be resumed (no file), `/tree` had no second
leaf to draw (v0.9.2's gap list: *"/fork creates no branches"*), and
the 585 lines of `branch_summary.rs` had no caller.

Pi writes a new session file whose entries are the retained path,
re-chained, under a header naming its parent
(`session-manager.ts:1412-1489`), then replaces the live runtime with
it (`agent-session-runtime.ts:318-325`). That is what happens now.

Two details that are not cosmetic:

- **`LabelEntry` re-chaining.** A label is a real tree node, so
  dropping one without re-linking orphans everything beneath it and
  `get_path()` returns a one-entry branch — which compaction, `/tree`
  and `/fork` all walk.
- **`session_id` was a second, unrelated id.** `session_begin()`
  minted a `Uuid::now_v7()` while the session carried `u_{v4}` in its
  header, so the number in the status bar and the number in the file
  were different values for the same conversation, and a fork's
  `parentSession` reference named something nothing could resolve.
  `session_load` already read the id off the header; only this path
  invented one.

Both of Pi's positions are supported, because they are different
actions: `/fork 2` branches *before* the second question and hands its
text back (Pi's default, which returns `selectedText` for the editor),
`/fork at 2` branches *at* it and keeps it.

The four `/fork` tests asserted the old behaviour — one of them
literally `assert_eq!(lines.len(), before + 2)` for "the echo +
divider", pinning the marker line that was *not* a fork. They now
assert what the command is for: a new file, the retained prefix, a
parent link, and a live state that became the branch.

### Fix — a theme system where the theme was the missing part

871 lines of `theme.rs`: the built-ins, `load_from_file`, `parse`,
`merge`, the full Pi palette, serde. `--use-theme` writing the field.
`/settings` offering a picker. A watcher reloading on file change.

And `SettingsManager::theme()`:

```rust
pub fn theme(&mut self) -> crate::theme::Theme {
    crate::theme::Theme::default()      // the name is never read
}
```

Worse, `runtime.rs` did not use `SettingsManager` at all — it built
`SettingsManager::default()`, whose theme field is the literal `"dark"`.
So the theme a user picked in `/settings`, the theme named by
`--use-theme`, and the theme in `settings.json` all stopped there, while
the **watcher** correctly re-read the real file and changed the colours
mid-session to something startup had never agreed with.

Resolution follows Pi (`settings-manager.ts:737-740`,
`package-manager.ts:2367`): `dark` / `light` are built-ins; a value
containing a `/` is a **path** (which is how a theme becomes shareable
rather than something every user copies); anything else names a file in
the agent's `themes/` directory. The rules live in `Theme::resolve`, which
both startup and the watcher call, so the two cannot disagree.

An unresolvable name falls back to dark **and says so on stderr**.

`--theme-file`, refused in the previous entry with the reason *"custom
themes are not implemented"*, is honoured again — that reason was wrong.

### Fix — `/reload` reported a reload that did not happen

It counted the skills on disk and threw the count away. The skills a
session carries live in the system prompt built at startup, so counting
them changed nothing the model can see.

It now re-reads the settings file, re-derives the context window (a
catalogue lookup, so a settings edit can move it), reports what changed
(`dark → light`), and says plainly that skills need a restart. The model
is deliberately *not* switched: `RunConfig` is cloned once per run, so
changing it here would leave the status bar and the provider disagreeing
until the next prompt — the class of bug R1e fixed for `/model`.

### Fix — flags that were accepted and dropped

Sixteen flags were destructured as `_` in `main.rs`. The comment above
the destructure said it plainly: *"these were all `_: _` … i.e. accepted,
documented in `--help`, and then dropped on the floor."*

**Five now work**, each against Pi's definition rather than a guess:

| Flag | Behaviour | Pi |
|---|---|---|
| `--system-prompt` | Replaces the base; skills, tool descriptions and the cwd hint still land on top | `system-prompt.ts:46-68` |
| `--append-system-prompt` | Appended to whatever base is in force, after it | `system-prompt.ts:41,49-51` |
| `--skill` | **Overrides** discovery, as its help says. Accepts a skills root, a single skill directory, or a `SKILL.md` | — |
| `--thinking` | Reaches `RunConfig::reasoning`, and beats the settings file | `main.ts:487` |
| `--verbose` | Starts the log before the first event | — |

**Eleven are now refused individually.** The old blanket message said
*"TUI session persistence is not implemented yet"* about `--offline`,
`--theme-file` and `--no-context-files` among others — none of which
has anything to do with sessions. A wrong reason is only marginally
better than silence, and worse once the user has learned to distrust it.
Each refusal now states what the flag would have done and what to use
instead.

`--skill`'s "overrides" is the operative word: appending to the
discovered set would make the flag unable to *narrow* anything, which
is the only reason to reach for it. A path that is not there is an
error rather than an empty skill set that looks like "I have no
skills installed".

### Fix — there was no logging

`/debug` flipped `ui_state.debug_logging` and printed a confirmation;
nothing read the field. `tracing-subscriber` was a declared, unused
dependency. A user who hit a problem had one documented diagnostic
action, and it produced no output.

`/debug` and `--verbose` now move one process-wide switch
(`nini_core::logging`). The subscriber is installed once, at DEBUG, and
the switch gates whether the call sites emit fine-grained events — a
`reload`-based filter would have to be threaded through every
construction site to stay reachable from a slash command, to change a
single predicate.

Output goes to `~/.nini/agent/log`, the location `/debug`'s help text
has always named. Initialised once in `main` before any entry point:
it lived in `run_tui`, so `nini -p` and `nini demo` — the entry points
CI uses — installed no subscriber at all. Same shape as the tool-policy
gap above: wired for one entry point, invisible for the others.

---

## v0.9.2 — Things that told you they worked when they didn't

> **Never released.** These fixes are in the v0.10 release above; tagging a
> v0.9.2 for them would have produced two releases of the same code, and the
> numbers below (950 tests) describe a state that never shipped.

The v0.8.9 and v0.9.1 releases fixed crashes. This one fixes a
different class of problem: **nini reporting success it had not
achieved.** Three of the four items below shipped through a fully
green 937-test suite with zero clippy warnings.

Tests: **937 → 950**.

---

### Fix — the TUI never told the model about your skills (P0-1)

`app.rs` built the system prompt with a hardcoded empty string where
the skills block belonged:

```rust
settings_to_system_prompt(&settings, &cwd, &shared_tools, "")
//                                                     ^ this
```

Meanwhile `settings_to_system_prompt` already accepted a
`skills_prompt` argument and appended it, `format_skills_for_prompt`
already rendered the Pi-style `<available_skills>` XML, and the status
bar told the user **"loaded 5 skills — type to begin"**. The only
caller that ever passed a real value was the scripted `nini demo` path.

So: interactive nini advertised your skills to you, and told the model
nothing. Every skill-driven workflow — the reason to run nini instead
of `cat`-ing a file at an LLM — silently did nothing.

This survived 937 green tests because the assembly lived inside
`run_tui`, an `async fn` behind a TTY that **no test can call**. There
was no seam. The fix extracts `build_tui_run_config()` so the prompt
is testable, then injects the real block.

The new tests were validated by re-injecting the bug and confirming
they fail: three go red, three that don't depend on the fix stay green.

`--no-skills` was wired in the same change. It was also being dropped
in `main.rs` (`no_skills: _`) while `--help` advertised it, and a new
always-on feature with no working opt-out isn't shippable.

### Fix — /copy claimed the clipboard and touched nothing (P0-4)

`clipboard::copy` was a seven-line stub whose body was `Ok(())`. Since
`cmd_copy` treated `Ok(())` as success, `/copy` printed

```
(copied 812 bytes to clipboard)
```

and the clipboard stayed empty. The stdout fallback further down the
call site was **unreachable** — it only ran on `Err`, and `Err` could
never happen.

`arboard` was already a dependency (`image_paste.rs` uses it for
images), so the real implementation cost nothing. On a headless
machine it now correctly reports the failure and prints the text:

```
(copied 15 bytes to stdout — no clipboard: clipboard unavailable:
 Unknown error while interacting with the clipboard: X11 server
 connection timed out because it was unreachable)
```

The lesson is now enforced in the module docs: **never report success
we cannot verify.** The dead `read_image` stub went with it.

### Fix — /logout removed nothing while reporting a tally (P0-5)

`/logout` called `std::env::var_os(env).is_some()`, counted the hits,
and announced `credentials unset in this session: ANTHROPIC_API_KEY`.
Nothing was ever unset.

It now hands over the exact command instead:

```
nini cannot unset credentials in your shell (1 found).
Run this in the shell that launched nini, then restart nini:

  unset ANTHROPIC_API_KEY
```

`std::env::remove_var` would have been the one-liner, and is the wrong
answer: the TUI is a multi-threaded tokio runtime, and mutating the
environment while another thread reads it is undefined behaviour. This
crate is edition 2021, so the compiler will *not* warn you — on
edition 2024 the same code stops compiling. A comment now says so.

A real bug fell out of this too: `openai`, `openai-responses` and
`openai-compat` all map to `OPENAI_API_KEY`, so a bare `/logout`
listed it three times. Deduplicated, with a regression test.

---

## Known gaps carried into v0.9.2 (unchanged)

Phase 0 of the plan (`docs/plans/v0.9.2-honesty-and-deadcode-sweep.md`)
audited every user-visible promise in the codebase against its
implementation. The following are **still broken** and are the next
targets:

| # | Gap | State |
|---|---|---|
| P0-2 | `ProjectTrustStore::load`/`save`/`get`/`clear` are all no-ops and `check()` has **zero call sites** — project trust is entirely unenforced. Worse, `default_path()` returns a CWD-relative `.pi/agent/trust.json` while the selector writes `~/.pi/agent/trust.json`. | ✅ v0.10：store 自 v0.9.2 起已真实实现；本轮把 `check()` 接进 `BeforeExecute` 执行闸门（`nini-core/src/trust_gate.rs`） |
| P0-3 | 16 further CLI flags are dropped in `main.rs` and advertised in `--help`. 6 others are warned about; 13 work. | ⬜ |
| P1-1 | `/debug` toggles a flag with no consumers; `tracing` is declared in four crates and initialised nowhere. There is no logging. | ⬜ |
| P1-2 | Theme hot-reload does not exist. `notify` is a declared, unused dependency. | ⬜ |
| P1-3 | `/tree` is broken in three layers, and would still render a straight line once two of them were fixed, because `/fork` creates no branches. | ⬜ |
| P1-4 | `/reload` counts skills and discards the result. | ⬜ |
| P1-7 | `set_status_bar_usage` is dead, so `context_window` is always 0 — the status-bar context bar and `/status`'s context line never render. The test at `status_lines.rs:73` sets the field by hand, which is why it is green. | ✅ v0.10：`Usage` 事件（含 cache 计数）经 setter 写入 context bar |
| — | `/share` returns "not yet implemented". | ⬜ |

Roughly 1,400 lines of unreferenced code remain (`nini-ext`,
`branch_summary.rs`, `operations.rs`, 25 dead `pub fn`, 7 dead
dependencies). None is deleted yet: v0.8.4 and v0.9.0 both deleted
something that turned out to be a regression and had to restore it.

## v0.9.1 — Two panics that would have ended your session (2026-10-05)

The last two items on the v0.8.9 plan. Both are about **what happens
after something goes wrong**, which is precisely what the previous
release never tested.

Tests: **929 → 937**.

---

### Fix — one panic used to kill the TUI permanently (P2-8)

The runtime had 29 `shared.lock().unwrap()` calls. A `Mutex` is poisoned
when a thread panics while holding it, and every later `lock()` on a
poisoned mutex returns `Err`. So `unwrap()` converts **one** panic into
a permanent condition: the next frame's first `lock()` panics again, and
again, for the rest of the process. The user is left with a frozen or
blank terminal and no way out short of killing nini.

That is a much worse outcome than the panic that started it — and it was
not hypothetical for this codebase. v0.8.9 and v0.9.0 shipped fixes for
**three panics reachable from ordinary input**: an integer overflow in
`read`, a UTF-8 boundary panic in bash output truncation, and a
concurrent-agent indexing panic. Any of them would have ended the
session, and the only symptom would have been "nini froze".

A poisoned lock means "some state may be inconsistent", not "the state
is unreadable". The TUI re-derives nearly everything it draws from
`AppState`'s own fields; the failure mode of proceeding is a transient
glitch, while the failure mode of panicking is a dead application. So
`lock_state()` recovers the guard and carries on.

Applied to all 29 sites in `runtime.rs` plus the global event bus — a
poisoned *global* is worse still, because it outlives every session and
would make the next run of nini panic on its first event. Production
code is now free of `lock().unwrap()`; the remaining occurrences are all
inside `#[cfg(test)]` blocks.

### Fix — small terminals no longer render nonsense (P2-12)

The chrome was a fixed 6 rows (2 footer + 3 prompt + 1 hint) before the
transcript got anything. Below that, ratatui squeezed the overflow into
whatever was left. A 20x5 terminal rendered:

```text
> hello idle       m          ← the user's message and the status bar, same line
┌ ─ input ─ ───────┐
 Enter  send  …     ← and the input row is gone
```

Nothing panicked — ratatui clipped — but it no longer read as an
application, and "make your terminal bigger" is not advice you can give
someone in a 60-column split pane or an SSH window on a phone.

Degradation is now explicit and ordered: drop the hint bar, then the
footer's second row, then the prompt's border. The transcript and the
prompt are last to go, because they are the two things you cannot work
without.

Two details the tests caught while building it:

- `render_footer` had a `height < 2` fallback that *invented* a row
  (`tmp.height = 1`) and drew the stats line on top of the transcript —
  that is where `> hello idle m` came from. Zero rows now means zero rows.
- `Borders::ALL` on the prompt costs two rows, so at the 2-row height the
  layout hands us on a short terminal, the frame consumed the whole
  widget and the input line was pushed out. Below 3 rows the border is
  dropped and the text drawn bare: an unframed prompt you can type into
  beats a handsome empty box.

---

### Tests +8

`crates/nini-tui/tests/lock_poison_e2e.rs` (5): the guard is usable after
poisoning, the render path survives three consecutive frames, a
simulated runtime tick survives, the global bus survives, and state
written *before* the panic is still intact afterwards.

Verified red-then-green: restoring `lock().unwrap()` reproduces
`called \`Result::unwrap()\` on an \`Err\` value: PoisonError { .. }` and
fails 4 of the 5.

`transcript_width_e2e.rs` (3): degenerate sizes (10x4, 5x3, 20x5, 40x3,
8x2, 3x1) never panic or overflow; the prompt survives at usable widths;
the transcript keeps at least one row. Verified red-then-green too.

## v0.9.0 — Honour `--api-key`, and make the default model real (2026-10-05)

A v0.8.9 post-release acceptance pass, released as **0.9.0** rather than a patch: the default model changes, which is a behaviour change. Cargo also rejects a four-part semver, so `0.8.9.1` was never on
the table. Two things it turned up that the green suite could not: a
documented flag that did nothing, and a default model that was a placeholder.

Tests: **920 → 929**.

---

### Fix — `--api-key` was silently ignored

`main.rs` destructured the flag as `api_key: _` and dropped it.
`provider_factory` read `OPENAI_API_KEY` straight from the environment
and never heard about the flag, so `--help`'s *"API key (overrides env
vars)"* was false in both directions:

```console
$ nini --provider openai-compat --api-key deliberately-wrong ...   # env correct
  → succeeded                                                        # flag ignored

$ nini --provider openai-compat --api-key <correct> ...             # env unset
  → Error: OPENAI_API_KEY required for openai-compat                # flag ignored
```

`--api-key` now overrides the environment variable, and
`resolve_api_key()` distinguishes three cases with three different
messages: explicit key, environment key, and neither.

### Fix — an empty API key failed silently

`std::env::var` returns `Ok("")` for a variable that is set but blank, so
`--api-key ""` (or an exported-but-empty `OPENAI_API_KEY`) sailed past the
old `.context(...)` check and built a provider that sent
`Authorization: Bearer ` — a **401 with no diagnostic anywhere in the
TUI**, just two dividers and silence. An empty key is a configuration
mistake and now says so:

```console
$ nini --provider openai-compat --api-key "" ...
  Error: --api-key was passed but is empty. Pass a real key, or unset it
         and set OPENAI_API_KEY instead.

$ OPENAI_API_KEY="   " nini --provider openai-compat ...
  Error: OPENAI_API_KEY is set but empty. Unset it, or pass --api-key <key>.
```

The same run showed that an *invalid* key was reported properly
(`[error] provider error: api error (401)`), so the two failure shapes
were inconsistent — same root cause, opposite symptoms.

### Fix — session flags are now refused out loud, not ignored

`--continue-session`, `--session-id`, `--no-session`, `--name`, `--fork`
and `--session-dir` were also `_: _`. TUI session persistence is a
known, README-declared gap, so they cannot be implemented here — but
silently accepting a flag is worse than refusing it. They now print
what is being ignored and why.

### Change — the default model is a real one

`--model` defaulted to `test-model`, a placeholder that only means
anything to the `fixture` provider. `nini --provider openai-compat`
without `--model` therefore sent a model id no server has heard of.

The default is now **`MiniMax-M3.1-Flash-Preview`** — real, fast and
cheap, which is what you want as a default because an agent's first
token matters more than its fifth. Override with `--model` or `/model`.

### Fix — `delta.reasoning_content` was dropped

Switching the default exposed a latent parsing gap. MiniMax's reasoning
models disagree about where the thinking goes, *intermittently on the
same model and prompt*: `MiniMax-M3` inlines it in `delta.content`
inside `<think>` tags, while `MiniMax-M3.1-Flash-Preview` sends it as
`delta.reasoning_content`. serde ignores unknown fields, so the
reasoning parsed successfully and was then thrown away — the user saw an
answer with no thinking block, the same failure shape as the v0.8.9 P0-4
text loss one layer down.

`OpenAiDelta` now carries the field and routes it to `ThinkingDelta`.
Both kinds of text go into the same queue in arrival order, and neither
returns early — the v0.8.4 lesson is that returning on one kind of text
drops the other.

### Fix — 529 is retryable

The first run on the new default model failed with
`api error (529)`. That is MiniMax's gateway reporting a saturated
model, and it is exactly as transient as a 503 — but `is_retryable_error`
did not list it, so the run failed outright when a retry would have
succeeded. It is now covered.

---

### Verified end to end

Against `https://minnimax.chat/v1` with the new default model, in the
real TUI:

```text
 nini   idle                                     (openai-compat) MiniMax-M3.1-Flash-Preview
> 用一句话说明 Rust 的所有权
────────────────────────────────────────────────────────────
  💭 The user asks in Chinese: "用一句话说明 Rust 的所有权" …
  💭
  💭 Just answer concisely in Chinese, one sentence.
Rust 的所有权是一套编译期规则：每个值有且仅有一个所有者，所有者离开
作用域时值被释放，而赋值或传参会…
```

## v0.8.9 — What the transcript was hiding (2026-10-05)

A release driven by a single question: *why does the UI feel heavy after a
big task?* The answer turned out to be four separate P0s, three of which
only a real end-to-end run could find — 920 tests were green while the
agent could not say a word, could not pass a tool argument, and could not
kill a process.

Tests: **812 → 920** (+108, every one a regression guard with a verified
red-then-green cycle).

---

### P0 — assistant text was 100% dropped on the OpenAI path

`nini --provider openai-compat --model MiniMax-M3 -p "..."` printed
**nothing**: no output, exit code 0, no error message anywhere. `curl`
against the same endpoint returned a perfectly good answer.

v0.8.4 had fixed a real bug — a chunk carrying both a `</think>` close and
a tool-call start lost the tool call, because the text handler did
`return Some(fragment)` and skipped the `tool_calls` loop — by stashing the
fragments in `State::fragments_pending` instead. **The drain that stash was
waiting for was never written.** The field had one writer and no reader,
and `TextDelta` / `ThinkingDelta` were never constructed anywhere in
`openai.rs`.

```text
$ grep -n fragments_pending crates/nini-ai/src/openai.rs
144:    fragments_pending: Vec<ThinkFragment>,            # declaration
364:                        state.fragments_pending = frags;   # only writer
```

Every test either used the `fixture` provider (which never touches SSE
parsing) or hand-built `SseEvent` values and asserted on **tool-call**
events — because tool calls were what v0.8.4 fixed. Nobody asserted that
`TextDelta` comes out of a real wire payload.

The fix drains one fragment per `translate_sse` call, *after* the
tool_calls handling (v0.8.4's ordering must survive), plus a `finalize`
flush so the last sentence of an answer isn't lost, plus
`ThinkTagFilter::flush()` for streams that end mid-`<think>`.

**Also found by the new wire tests, in the same file:**

- **Duplicate `ToolCallStop`.** The single-shot inline-args path emitted a
  Stop and left the entry in `tool_calls`, so `finalize` emitted a second
  one for the same id — two transcript lines, `tool_results` written twice.
- **Usage was permanently zero.** `finalize(&mut state, None)` hard-coded
  `None` and discarded the parsed `chunk.usage`, so the status bar's token
  and cost counters read 0 for every OpenAI-compatible provider no matter
  what the model actually spent.

### P0 — interleaved parallel tool calls lost their arguments

Driving the real TUI with *"read these four files in parallel"*:

```text
▸ read {"path":"target1.rs"}
▸ read {"path":"target2.rs"}
▸ read {"path":"target3.rs"}
▸ read {"path":"target4.rs"}
✗ read Took 0ms
  invalid arguments: invalid type: null, expected struct ReadArgs
```

The agent accumulated tool calls in a **single `current_call` slot**: every
`ToolCallStart` pushed the previous call out with its `input_json` still
empty, and every `ToolCallStop` discarded whatever did not match. That is
correct for a strictly serial `Start→Stop→Start→Stop` sequence — which is
exactly what `fixture` emits, and therefore exactly what every test in the
repo exercised. Real models interleave, and the result was most tool calls
reaching the tool layer as `Value::Null`.

The transcript still looked perfect, because v0.8.8 made the TUI sink
track each line by id independently — so the arguments rendered
beautifully while the tools received nothing. Two bugs hiding each other.

Now accumulated in a `HashMap` keyed by id, with stragglers flushed (and
logged) if a Stop never arrives.

### P0 — the bash tool never actually killed the process tree

`kill_process_tree` passed `child.id()` to `killpg()` — but `BashTool`
never called `setsid(2)`, so the child was not a process-group leader and
the group it named did not exist:

```text
child pid=550789
child's real pgid (/proc/550789/stat field 5) = 550786   # the parent's group
killpg(child_pid=550789) target group exists? false      # ESRCH, swallowed
```

The tool description promises *"on timeout the process tree is killed"*.
On the path the LLM actually uses, that was false. And because the
process-group kill was dead, every timeout also sat out the full grace
period: a `timeout: 1` call really cost **6177 ms** (1 s + 5000 ms grace,
after which the child was finally reaped by `kill_on_drop`).

The root cause was two divergent bash implementations — `bash_runner.rs`
(hook path) had the `pre_exec(setsid)`, `bash.rs` (tool path) had a comment
claiming it did and no code to match, with zero test overlap. Both now go
through one `procgroup` module, and `KILL_GRACE_MS` is 500 instead of 5000.

### P0 — a CJK bash result panicked the whole agent

`truncate()` cut the byte budget with a raw `&kept[..half]`:

```text
panicked at src/bash.rs: end byte index 524288 is not a char
boundary; it is inside '文' (bytes 524286..524289 of string)
```

This is the same bug class v0.8.4 fixed twice (`render_tool_call`,
`render_bash_execution`) — `truncate` was missed both times. It lives on
the tool-execution path, so a >1 MiB Chinese bash result unwound the entire
agent. 812 tests were green because every fixture was ASCII.

### P0 — `read` overflowed, or silently lied

`limit` defaulted to `usize::MAX`, so `offset + limit` overflowed. Debug
builds (what `cargo test` runs) panicked with `attempt to add with
overflow`; release wrapped to `offset - 1` and the tool **returned an empty
string**, so the model concluded the file had no content past the offset.
A model passing `offset` without `limit` is completely ordinary, and it
could take the agent down.

### P0 — bash output was buffered in full before truncation

Both readers were unbounded `read_to_end`, so the 1 MiB budget was a
post-hoc cosmetic number. `yes | head -c 64MB` reported
`original_bytes=67108864` and `original_lines=6100806` while returning
22 KB — the peak held the 64 MB, a second 64 MB `from_utf8_lossy` copy,
and ~6.1 M fat pointers for the `lines().collect()` inside `truncate`.

Now capped *while streaming* (draining past the cap so the child never
blocks on a full pipe) with honest totals, and `truncate` is a single pass
on character boundaries. `read` also got a real ceiling, checked against
metadata *before* loading.

---

### P1 — the transcript lied about what it cut, then got 200× faster

**Rendering (`P1-3` … `P1-6`).** Only `tool_result` had a width budget.
Everything else was handed to ratatui's `List`, which does **not** wrap —
it cuts at the screen edge with no marker. A 210-character user message
rendered as `> STARTAAAA…` with the tail simply gone; `render_tool_call`'s
flat 120-**byte** budget put its `…` at column 120, i.e. *off-screen*, so
the truncation marker was itself truncated away. The unit test "covering"
it asserted `joined.contains('…')` on the returned string, so it stayed
green while the screen showed a bare hard cut.

Every renderer now takes a cell budget; `truncate_cells` /
`truncate_cells_head` are the shared primitives (the latter for paths and
model ids, where the tail is the informative end). The truncation
indicator now reports what was *actually* dropped, in the unit it was
dropped in — it was subtracting a 2 KB budget that v0.8.7 had already
stopped applying, so it said nothing when 1460 cells were hidden and said
"2 KB" when 4.7 KB was. The footer no longer overflows (it measured with
`chars().count()`, and appended the right half past the terminal edge when
the halves did not fit — pushing the model name, of all things, off
screen). Shrinking the transcript (compaction, `/clear`, `/new`, session
reload) resets the scroll viewport, which previously left a completely
blank transcript with a meaningless `↓ 59 more`.

**Performance (`P1-7`).** *"After finishing a complex task, typing in the
prompt felt sluggish and the TUI felt like it was holding a lot of
resources."* The renderer needed each line's row count and got it by
rendering **every line, fully, on every frame** — then rendering the
visible ones a second time.

```text
                       before      after    speedup
   16 lines /   8 KB    5.94 ms    1.67 ms      3.6x
  307 lines / 164 KB   90.65 ms    1.87 ms     48x
 1227 lines / 661 KB  361.53 ms    1.82 ms    199x
```

A linear **0.545 ms/KB** with no intercept; a 16 ms budget is 60 fps, so
~29 KB saturated a frame. The cost was *independent of what was on screen*:
34 visible rows, 1227 lines rendered, 1193 discarded. Now cached on
`(width, content fingerprint)`, which is self-invalidating — a streamed
`AssistantText` grows, its length changes, only that line is re-counted.

---

### P2 — durability, cancellation, resource bounds

- **Session JSONL** (`P2-9`): one malformed line used to make the *entire*
  session unreadable — a hand-edit, a disk that filled mid-append, a
  truncated copy, a field from a newer nini. Now salvaged line by line,
  with the damage reported in the transcript rather than only in a log
  (a silent tolerance is its own kind of lie).
- **Abort** (`P2-11`): the abort path returned without emitting
  `ToolResult`, so every in-flight tool call stayed pending in the
  transcript for the rest of the session. The test for it asserts the
  **invariant** (every `ToolCallStart` id appears as a `ToolResult` id) —
  the pre-existing test only checked that the task ended, which is why it
  never noticed.
- **Parallel tool execution** (`P2-10`): batch size was whatever the model
  emitted. 30 `bash` calls meant 30 process trees at once, multiplying
  against the memory ceiling above. Now a worker pool bounded by
  `RunConfig::max_parallel_tools` (default 8; `0` = unlimited).
- **CI** (`P3-14`): the clippy job's `-D` flags were cancelled by `-A`
  flags for the same lints later in the same command — it had been
  allowing everything. The fmt job had been red since the repo was
  created. Both now gate for real.

---

### Testing discipline (v0.8.9)

Four bugs in this release could not be caught by the tests that existed,
and the pattern is consistent: **they all lived on code paths the
`fixture` provider never takes.** Fixture turns are serial, well-formed,
non-truncating, and never interleave.

So v0.8.9 adds two layers that had been missing entirely:

- `crates/nini-ai/tests/openai_wire_e2e.rs` — 14 tests through the real
  `stream()`: real HTTP (wiremock), real SSE bytes, real `translate_sse`,
  real `finalize`.
- `crates/nini-tui/tests/transcript_width_e2e.rs` (14) and
  `transcript_perf_e2e.rs` (8) — `TestBackend` cell-level assertions, not
  string-level ones.

And a rule, learned the hard way three times this release: **assert the
property that broke, not an adjacent symptom.** Removing the text drain
still produced every character in the right order, just at the wrong
*moment*; counting events couldn't tell it apart, so it took an ordering
assertion. Performance needed a *ratio*, not an absolute millisecond
count, or it would go flaky on slow CI.

---

## v0.8.8 — Tool identity preservation (2026-10-03)

Driving real LLM tasks after v0.8.7 revealed 3 additional bugs where
tool call identity was lost between the agent and the TUI:

**Bug fix — parallel tool calls keep distinct args**

`AgentSink::push(ToolCallStop)` previously updated the LAST
`TranscriptLine::ToolCall` unconditionally. For N parallel tool calls
in one assistant turn, each Stop event overwrote the LAST line — so
only the final call's args survived in the transcript and earlier
calls' args were silently lost. Fix: `TranscriptLine::ToolCall` and
`TranscriptLine::ToolResult` gain an `id` field; the sink looks up the
target line by id (reverse-walked from the end) and updates in place.
Falls back to pushing a new line if no matching id is found (handles
out-of-order events from buggy providers).

**Bug fix — tool results display tool name**

`render_tool_result` previously emitted just `✓ ` or `✗ ` followed by
a duration pill — no tool name. For N parallel tool results the user
couldn't tell which `✓ Took Nms` block belonged to which call. Fix:
`AgentEvent::ToolResult` carries the tool name end-to-end (agent →
cli driver → sink → `TranscriptLine::ToolResult.name` →
`render_tool_result`). Renders as `✓ bash (4ms)` / `✗ read (0ms)`.

**Bug fix — `--model` flag now propagates to the status bar**

`crates/nini-tui/src/runtime.rs:214` hardcoded `AppState::new("test-model")`,
silently dropping the user's `--model MiniMax-M3` (or any other) flag
at the TUI layer. The CLI-side `cfg.model` was already plumbed to
`RunConfig.model` and used for the actual LLM call, but the status
bar always displayed `test-model`. Fix: `run()` takes a new
`initial_model: &str` parameter; `cli::app::run_tui_bootstrap` passes
`&cfg.model`. Closes a sister issue to v0.7.2 ux-report #7 (model
selector not synced).

**Breaking — `TranscriptLine::ToolCall/ToolResult` add `id`/`name`**
fields

Session JSONL v4 codec handles arbitrary enum fields; old session
files reload with the new fields populated as `""`. In-memory
transcripts round-trip cleanly through `Arc::make_mut` clones.

**Tests**: 836 → 842 (+6 e2e regression in
`crates/nini-tui/tests/tool_identity_e2e.rs`):
  * `parallel_tool_calls_keep_distinct_args` — 3 parallel reads, each
    preserves its own path
  * `tool_result_renders_tool_name` — `✓ bash` appears in result header
  * `failing_tool_result_renders_tool_name` — `✗ read` on errors
  * `parallel_tool_results_keep_distinct_names` — bash/read/grep names
    distinct in mixed parallel runs
  * `tool_call_stop_unknown_id_falls_back` — out-of-order Stop
    without matching Start doesn't panic
  * `initial_model_arg_propagates_to_status_bar` — status bar shows
    `--model` argument

All existing tests pass unchanged. `cargo clippy` clean.

---

## v0.8.7 — TUI transcript continuity + Pi collapse parity (2026-10-03)

**Bug fix — transcript overflow no longer clips tool-call headers**

When the model emits parallel tool calls with substantial bodies
(typical: 8× `read` of large files), the previous TUI showed
tool-result body fragments without their `▸ <name>{…}` headers — the
user could no longer tell which tool produced which body fragment
("窗口工具调用输出不连续,会断开"). Root cause: `render_transcript` used
`lines.len()` (TranscriptLine count) for autoscroll math, but each
TranscriptLine expands to 1..N ListItems at render time. When items
> visible_height (~18 at 80x24), ratatui's List widget clipped the
bottom — but the latest tool-call *header* sat right above its result
body, so the header scrolled off the top while the body stayed
visible. Fix:
  * Render all items into a `Vec<ListItem>`, then truncate to
    `visible_height` keeping the tail (autoscroll) or the user-scroll
    window. Truncation is in **item space**, not line space, so it
    respects the actual rendered row count.
  * Per-line item counts (`items_for_line` helper) drive both the
    truncation decision and the new overflow indicator count.
  * User-scroll path translates `scroll_offset` (TranscriptLine
    count) to an item-space offset, keeping the existing keybindings
    (`PageUp`/`PageDown`/`j`/`k`) but with item-space-respected view.

**Enhancement — `↑ N more above` indicator in autoscroll mode**

When autoscroll has hidden items above (the common case during /
after a burst of parallel tool calls), show `↑ N more above` at the
top of the transcript. Mirrors the existing user-scroll `↓ N more`
indicator at the bottom-right — same coverage of the corner cell.
Tells the user they can scroll up to see hidden content.

**Cleanup — single combined truncation indicator for tool results**

Old behavior emitted TWO consecutive truncation rows when a tool
result exceeded both the per-line (200 bytes) and total (2 KB)
budgets: `…(N more lines)` then `…(truncated, N more bytes)`. New
behavior emits ONE row: `…(N more lines, M KB hidden)`. Single
visual cue, less noise.

**Bug fix — `…` truncation indicator stays visible**

`render_tool_result` now accepts `max_width: Option<usize>` and the
TUI threads `area.width` through. Per-line budget is
`max_width - 2 - 1` cells (subtracting the 2-space indent and 1 cell
for the `…` indicator itself). Truncation uses display-cell width
(via `unicode-width`) instead of byte length, so CJK content (2
cells per char) packs the visible area without wasting width.

**Tests**: 829 → 836 (+7 e2e regression tests in
`crates/nini-tui/tests/transcript_overflow_e2e.rs`):
  * 8 parallel reads don't bottom-clip the latest tool call header
  * `↑ N more above` appears when overflow
  * single-tool control flow shows no indicator
  * 200x50 keeps call→result adjacency + body rows
  * CJK args don't panic and respect visible_height
  * long single-line result shows visible `…` indicator
  * single combined truncation row replaces the old double row

All existing tests pass unchanged. `cargo clippy` clean.

---

## v0.8.6 — Wire up tool self-descriptions + length-stop safety (2026-09-30)

**Bug fix — system prompt now exposes tool snippets + guidelines**

Every tool (`bash`/`read`/`edit`/`find`/`grep`) has implemented
`system_prompt_contribution()` since v0.7.1, and `nini-core` has had
`build_system_prompt_with_contributions()` since then too. None of
this was ever wired up. The CLI was using a hardcoded
"Available tools: bash, read, write, edit, grep, find" string with
no snippets or guidelines — the model had no idea each tool's
distinguishing characteristics (e.g. "bash is default for any shell
operation" vs "read is for whole files", "edit is for targeted
patches", "find is for glob enumeration"). This release wires it up.

`write` was missing its `system_prompt_contribution()` (added now).
Output is now sorted alphabetically by tool name to fix the
HashMap-random-iteration flakiness in tests + LLM cache hit rate.

New system prompt section (sorted, alphabetical):

    ## Tool self-descriptions
    - bash: Run shell commands (ls, grep, cat, cargo test, ...).
    - edit: Apply a targeted text replacement to a file.
    - find: Enumerate files matching a glob (e.g. `*.rs`).
    - grep: Regex search file CONTENTS (not file names).
    - read: Read a file's contents into your context.
    - write: Write a file atomically (temp file + rename).

    ## Tool usage guidelines
    - bash: Default for any shell operation; pick this unless ...
    - bash: Set `timeout` for anything that could run unboundedly.
    - bash: Confirm with the user before destructive commands ...
    - edit: `old_text` must match EXACTLY ONCE — include enough ...
    - read: Always read a file before editing it — never edit blind.
    - write: For whole-file rewrites use write, not edit.

**Bug fix — reject tool_calls on length stop**

When the LLM hits its output_tokens limit, the assistant message
may end mid-tool-call-JSON. The current code falls through to the
tool execution loop with truncated args (`serde_json::from_str`
returns `Value::Null`, the tool runs with empty args, the user sees
a cryptic "tool error: invalid args"). This release matches Pi's
`failToolCallsFromTruncatedMessage`: when stop_reason == "length"
AND tool_calls is non-empty, emit synthetic `[reject] tool call
truncated by output token limit` ToolResults, push them to messages,
and let the next LLM turn recover.

The existing auto-compaction-on-length-stop path is preserved
(shrinks context before next turn); only the tool execution is
skipped.

**Enhancement — skill prompt includes `<location>` for model loading**

Previously, `format_skills_for_prompt` emitted markdown bullets
`- name: description` with no file path. The model knew a skill
existed but had no way to load it via `read`. Now uses Pi-style
`<available_skills>` XML with `<location>` (the path to SKILL.md).
Models can now actually load skill content.

**Tests**: 822 → 826 (+4 new regression tests across 3 PRs).
All existing tests pass unchanged. `cargo clippy` clean.

---

## v0.8.5 — TUI hang on parallel reads + AppState clone perf (2026-09-30)

**Bug fix — TUI unresponsive during / after parallel tool execution**

Reproducer: ask the agent to read 14 docs in one turn. The TUI would
appear frozen: status bar stuck on the last frame, key presses
ignored, no spinner animation. Root cause was a silent no-op in the
v0.7.4 wake-on-event mechanism (Notify wired to the wrong handle)
combined with an O(transcript-size) `AppState::clone()` on every
runtime loop iteration. Both fixed.

  * **Watch-channel wake-up (`runtime.rs`)** — replaced v0.7.4's
    per-iteration `Arc<Notify>` (which `submit_user_input` created
    independently and never connected to the runtime loop's
    `select!`) with a single shared `tokio::sync::watch::Sender<bool>`
    owned by the loop. Every agent task spawned during one session
    sends on the same channel; the loop drains coalesced changes in
    `<5ms` (well under the 50ms tick). Regression test
    `sink_push_wakes_watcher_within_5ms` pins the timing contract.
  * **Single lock per `AgentSink::push`** — was two locks
    (`lock → release → lock → release`) which opened a race window
    where concurrent pushes could interleave `PhaseChanged` and the
    body of an event, causing `status` to lag the transcript.
  * **`AppState::clone()` is O(1)** — wrapped
    `transcript_state: TranscriptState` in `Arc<TranscriptState>`.
    With 14 tool results each carrying ~25 KB of file content, the
    old code did ~350 KB of memcpy per render-frame (~3.5 s/s at
    20 FPS). Now it's an Arc bump. Mutation sites use
    `Arc::make_mut(&mut self.transcript_state)` which, since the
    outer `Mutex` gives unique access, never triggers the CoW
    branch. Regression test
    `appstate_clone_is_cheap_regardless_of_transcript_size` asserts
    100 clones of a 350 KB transcript take <50 ms.

- **Parallel tool execution** — replaced the serial
  `for tc in tool_calls` loop in `agent.rs` with a
  `FuturesUnordered<...>` pool. The model often emits N parallel
  tool_calls in one turn (e.g. 14 reads); before this change, nini
  ran them serially even though the provider API treats them as
  independent. Now they execute concurrently — 8 × 100ms sleeps
  finish in ~100ms (was ~800ms).
  - **Slot-ordering invariant preserved**: tool_results in the
    message sent to the next LLM call are in the SAME order as
    tool_calls in the preceding assistant message. Anthropic's API
    requires this; breaking it 400-errors the next turn. Verified
    by `parallel_tool_results_in_slot_order_for_llm_message`.
  - **Abort semantics preserved**: firing `abort.abort()` while
    futures are mid-flight cancels the whole agent run (returns
    `Aborted` event). We never emit partial tool_results — that
    would break the API contract. Verified by
    `abort_during_parallel_tool_returns_aborted_event`.
  - **Per-future abort check**: each spawned future checks abort at
    its first await point so a pre-aborted batch doesn't begin
    running tool bodies at all.

**Out of scope (next iterations)**
- Truncating `ToolResult.content` at push time (would also need
  `/export` HTML to either accept truncated output or read from a
  separate `raw_content` field)
- Capping `transcript_state.lines` length
- Replacing `auto_link` with a regex-based scan (10× faster on
  large tool results)

**Tests**: 816 → 824 (+5 new regression tests in `agent_integration`
+ `agent_wire_e2e`). All other tests pass unchanged. `cargo clippy`
clean across workspace.

---

## v0.8.4 — Pi TUI parity + AI streaming protocol fixes (2026-09-28)

**AI streaming protocol — correctness**

The single-shot and streaming code paths through `nini-ai` had drifted
apart, dropping tool_call args on the first chunk, swallowing agent
errors, and emitting `MessageStop` inconsistently. All paths now share
one canonical lifecycle:

  * `9c9783e` single-shot + streaming tool_call share one `Start`, drain
    only when complete (no partial-args leakage)
  * `7a71f5b` `aiio` inline-args tool_call now emits both `Start` + `Stop`
  * `c3944d1` tool_call args dropped on first chunk + agent errors
    swallowed — both fixed
  * `8b4ff90` openai `stream()` must emit `MessageStop` at end of stream
    (closes loop with TUI renderer)

**TUI multi-byte UTF-8 safety — zero panics**

Five regressions were panicking on CJK / emoji / accented input by
byte-slicing at non-char-boundary indices. All replaced with
`UnicodeWidthStr` for display width and `chars().take()` / proper
`char_indices()` slicing:

  * `7f7f24c` eliminate every remaining byte-slicing panic in `tui` + `core`
  * `3a31fe9` `prompt_template` description no longer panics on multi-byte
  * `30db289` `render_tool_call` no longer panics on multi-byte args
  * `0f8232d` `UnicodeWidthStr` for emoji and CJK display width

**TUI UX (Pi parity polish)**

  * `dda5f51` v0.8.4 UX improvements — Pi-parity refinements
  * `8744ceb` complete wiring: `StopReason` + welcome card + narrow hints
  * `ffb3d96` transcript autoscroll
  * `82df71c` transcript scroll indicator (fixes "ommand." truncation on
    long thinking — ux-001)
  * `0233372` restore `/hotkeys` command output (v0.8 regression)
  * `0afb740` update e2e tests for v0.8.4 TUI changes

**Provider configuration**

  * `24950d4` honor `{PROVIDER}_BASE_URL` env var for openai / deepseek /
    groq / mistral / cohere (previously only Anthropic picked up the
    override)

**Tests**

  * `ee105b2` regression coverage for v0.8.4 thinking + tool-call +
    provider-error paths
  * Total: **816 passing** (v0.8.3: 760, +56)

---

## v0.8.3 — commands.rs拆分计划 (2026-09-25)

`crates/nini-tui/src/commands.rs` (1833 LOC, 含1个1200 LOC的`dispatch()`
函数处理28个slash命令) 拆为7个子模块:

  * **mod.rs** (25 LOC) — pub use facade (保留外部API)
  * **registry.rs** (351 LOC) — CommandId + REGISTRY (28 entries) + by_name + complete
  * **result.rs** (98 LOC) — CommandOutcome + CommandResult
  * **parse.rs** (64 LOC) — parse() input → (CommandId, String)
  * **status_lines.rs** (71 LOC) — build_status_lines() (for /status)
  * **html_export.rs** (110 LOC) — render_transcript_html() (for /export)
  * **dispatch.rs** (1237 LOC) — dispatch() + entry_legacy_message

外部API不变 — lib.rs的`pub use commands::{...}` 通过新mod.rs facade 重导出。

**附带修复**:

  * 为 CommandOutcome + CommandResult 添加 `PartialEq` (之前缺失, 阻塞了下游测试)
  * `html_escape()` 现在用于 User / Assistant / ToolCall 文本
    (之前是 /export 的轻度 XSS 隐患)
  * REGISTRY 顺序: ScopedModels 移到 Status 之前 (恢复 v0.8 之前的顺序, slash_command_e2e 测试依赖此顺序)

测试: **739 → 760** (+21 净增).
  * registry: 8 tests
  * result: 4 tests
  * parse: 6 tests
  * status_lines: 3 tests
  * html_export: 3 tests

**v0.8.4 候选**: dispatch.rs 拆 28 match arm 为 cmd_xxx fn (per-command 单测).

## v0.8.2 — main.rs拆分计划 (2026-09-25)

main.rs (1230 LOC的"上帝函数")按职责拆分为6个子模块:

  * **prompt_setup.rs** (99 LOC) — model_for_cfg + system prompt
  * **provider_factory.rs** (276 LOC) — build_provider + parse_scripted_turns
  * **tool_registry.rs** (133 LOC) — build_tools + filter_tools
  * **info.rs** (50 LOC) — `nini info` 子命令
  * **demo.rs** (279 LOC) — run_demo + run_print + fixtures
  * **app.rs** (220 LOC) — AppConfig + run_tui + AgentDriver闭包

main() body: **314 → 87 LOC** (72% reduction).

**新增单元测试** (10个):

  * prompt_setup: model_for_cfg 3 paths + system_prompt 内容 (6 tests)
  * provider_factory: parse_scripted_turns 5 个 variants (6 tests)
  * tool_registry: filter_tools 6 个组合 (6 tests)
  * demo: find_first_file_with_todo (2 tests)
  * info: smoke test (1 test)

main.rs 从0测试覆盖 → 现在每个sub-module可独立单元测试。

**Fix**: v0.8.2附带修复demo_fix_todos_turns()fixture bug——
原single-turn fixture导致agent循环50次 (ProgrammedProvider
循环队列)。改为2-turn fixture后正常退出。

总测试: **723 → 739** (+16).
外部API不变: `nini -p`、`nini demo`、`nini info`、`nini` (TUI)
行为完全相同。
## v0.8.1 — AppState split into 5 sub-structs (2026-09-25)

Internal refactor. **No external API change** — all method calls
(`state.push_user`, etc.) work unchanged. Only field-access
syntax changed (e.g., `state.tokens.input` →
`state.run_state.tokens.input`).

**Why**: AppState grew to 38 pub fields, 70 pub methods in
v0.8.0-pre1. Adding any new field required touching 6+ files.
Splitting by concern reduces future surface area.

**New layout** (6 fields, down from 38):
  * `state.input`               — InputBuffer (edit buffer)
  * `state.transcript_state`    — TranscriptState (lines + scroll)
  * `state.run_state`           — RunState (mode + stats + abort)
  * `state.model_state`         — ModelState (LLM config)
  * `state.session_state`       — SessionState (persistence + cwd)
  * `state.ui_state`            — UiState (overlays + theme + debug)

**Migration**: ~315 field-access sites across 11 files.
Pure sed pipeline was too brittle (chained multi-line patterns,
multiple local names, cascading substitutions, same field names
on different types). Final implementation: ~10 sed rounds +
targeted Python scripts.

**Tests**: 723 pass / 0 fail (was 714). Added 9 sub-struct unit
tests proving each sub-struct can be tested independently.

**Out of scope** (next iterations):
  * Lock-free reads (would require changing SharedState type)
  * Splitting main.rs (separate refactor)
  * Splitting commands.rs (lower priority)

## v0.8.0-pre1 — Pi-parity TUI improvements (2026-09-25)

**Tool selection (the user-reported bug)**

The model used to pick `find` for "list files" prompts because
nini's `find` description read "Find files by glob pattern" —
matching the word "find" too well. Fixed by:

  * `find` description now says **"NOT for listing a directory's
    contents — use bash (`ls`) for that."** (Pi-style cross-ref).
  * 5 tool snippets shortened to 4–10 words (was 24-word
    paragraphs describing mechanics).
  * Each tool's `system_prompt_contribution.guidelines` now
    cross-references its sibling tools ("For finding files by
    NAME use find", "For whole-file rewrites use write").
  * Regression suite: 4 tests lock in bash/grep/find/tokens.

**TUI status bar (Pi parity)**

  * `(provider) model` prefix — `(anthropic) MiniMax-M3`.
    Lets users tell at a glance which backend is active.
  * `• thinking-level` indicator (when set).
  * Tool calls show **`Took 1.23s`** / **`Took 850ms`** pill
    on the result line. New `duration_ms` field plumbed
    through `ToolOutput` → `AgentEvent` → `AgentEventLite`
    → transcript.

**Reasoning display**

`<think>...</think>` content is no longer stripped (the
v0.7.4 choice). It now renders with a 💭 prefix and
dim/italic style so users can follow the model's reasoning
without it dominating the transcript. Stored in the
transcript but NOT in the session log — replays don't
re-emit reasoning. Pi-style.

**Tests**: 714 pass / 0 fail (was 698).

**End-to-end verified** with real MiniMax-M3 LLM:
  * "List files in src/" → model picks `bash` (was `find`)
  * "Find files containing TODO" → `grep`
  * "List all .rs files" → `find`
  * "Search 'provider' in *.rs" → `grep` with `include`

# Changelog

All notable changes to nini will be documented here. The format is
based on [Keep a Changelog](https://keepachangelog.com/), and this
project follows [Semantic Versioning](https://semver.org/).

## [0.7.4] - 2026-09-24

One commit on top of v0.7.3. Closes the 3 remaining medium
follow-up issues from the end-to-end UX test documented at
`docs/ux-reports/v0.7.2-end-to-end.md`.

### Bug fixes

**TUI didn't redraw between agent events**

- Symptom: status bar always showed `idle` even when the agent
  was actively streaming. Cause: the runtime loop only redraws
  on the 50ms tick, on user input, or on agent-finished. Fast
  agents that completed in <50ms never showed `working` or
  `Working` — user only saw the final state.
- Fix: `AgentSink` now carries an `Arc<Notify>`. Every `push`
  call notifies the runtime's `select!` loop, which falls through
  to re-snapshot and re-render. New `_ = sink_notify.notified()`
  branch added in `tokio::select!`.

**`<think>...</think>` reasoning blocks leaked to transcript**

- Symptom: MiniMax-M3 and similar reasoning-capable models emit
  their `thinking` inside the same `delta.content` as the
  answer, wrapped in `<think>...</think>` tags. Without
  stripping, the user sees the model's internal monologue
  before the real answer.
- Fix: `ThinkTagFilter` (new struct in `nini-ai/src/openai.rs`)
  walks text chunks in order and emits only the content OUTSIDE
  `<think>...</think>` blocks. Tags may span chunk boundaries
  (e.g., chunk N ends with `<` and chunk N+1 starts with
  `mm:think>`), so the filter holds back text from the last `<`
  to the end of the chunk as a potential partial-tag buffer.
- 10 new unit tests cover: pass-through, full block stripping,
  tag at start/end, newlines inside tag, multiple blocks,
  unclosed tag across chunks (both opening and closing), empty
  input, and a realistic MiniMax-M3-shaped stream.

**Status bar always showed `test-model` even when `--model` was set**

- Symptom: `nini test-model | ~/nini | ...` regardless of CLI flag
  or `settings.json` content.
- Cause: the bootstrap function in `nini-cli/src/main.rs` had a
  logic bug — it read `s.provider` first and assigned it to
  `state.model`, then read `s.model`. The intended order is:
  1. CLI `--model` flag
  2. `settings.json` model field
  3. `settings.json` provider field (fallback)
  4. `"test-model"` (last resort)
- Fix: reordered the bootstrap priority list to match the
  intended order.

### Test coverage

- **689 tests passing** (was 679 in v0.7.3). +10 from
  `ThinkTagFilter` tests.
- All 689 tests green across 14 suites.

### Compatibility

- No public API breakage.
- Tests in `crates/nini-tui/tests/agent_wire_e2e.rs` and
  `crates/nini-tui/tests/interactive_e2e.rs` updated to pass the
  new notify arg to `AgentSink::new` (10 occurrences).

## [0.7.3] - 2026-09-24

One commit on top of v0.7.2. Closes the architectural purity
gap identified in the v0.7 plan review: `convert_to_llm` was
identity at the agent loop because the actual 7→3 (nini's
10→4) conversion was duplicated in 3 crates AND had a real
behavioral bug.

### Bug fixes

**ToolResult messages were DROPPED on session reload** (v0.6.1
→ v0.7.0 regression)

- The legacy read direction used `_ => None` for every
  non-User/Assistant `entries::AgentMessage` variant, so
  `ToolResult` messages stored in session files vanished
  after reload. **Effect**: any agent loop that saved a
  session and reloaded it lost all tool results — the model
  no longer knew what its tools had returned.
- **Fix**: introduced `nini_core::conversion` as the single
  chokepoint for `SessionEntry::Message → provider::Message`.
  The new chokepoint emits `Role::Tool` (preserving
  `tool_use_id` + `is_error`) per the wiki 7→3 table.

**Assistant messages were stored as `Custom("assistant")`** in
session files

- `nini_session::convert_to_pi_message` was using the wrong
  `entries::AgentMessage` variant (`pi::Custom` with a
  discriminator string) instead of the dedicated
  `pi::Assistant(AssistantMessage)` variant that has existed
  since v0.6.x.
- **Fix**: write direction now maps `Role::Assistant →
  pi::Assistant` and `Role::Tool → pi::ToolResult`. The
  read direction (new chokepoint) handles the inverse
  mapping correctly.

### Added

- **`nini_core::conversion`** — single chokepoint for
  `entries::AgentMessage → provider::Message` conversion.
  Three public functions:
  - `session_entry_to_llm_message(&SessionEntry) -> Option<Message>`
  - `default_session_to_llm(&[AgentMessage]) -> Vec<Message>`
  - `session_message_to_llm(&AgentMessage) -> Option<Message>`
- `nini_tui::commands::entry_legacy_message` and
  `nini_cli::main::cli_entry_legacy` delegate to the
  chokepoint (was 28 + 25 lines of per-variant match; now 9 +
  8 lines of delegation).
- `push_then_read_round_trip` regression test in
  `nini-session` — any future change that breaks the
  write→read round-trip (User / Assistant / ToolResult) fails
  loudly.

### Test coverage

- **665 tests passing** (was 663 in v0.7.0). 20 new
  conversion unit tests + 1 round-trip integration test.

### Compatibility

- Session files written by v0.7.0 with the wrong variants
  (`Custom("assistant")`, `Custom("toolResult")`) still
  round-trip — the new chokepoint handles `Custom` in the
  read direction per the wiki (custom → user).
- No public API surface change.

## [0.7.2] - 2026-09-24

One commit on top of v0.7.1. Closes Pi hook #9 — the last
remaining Pi reference architecture piece.

### Added

**Hook #9 — `system_prompt_contribution`**

- New `ToolSystemPrompt { snippet, guidelines }` struct in
  `nini_core::tool`. Default = empty; convenience
  `Self::empty()` for tools that want to opt in with no content.
- `Tool::system_prompt_contribution(&self) -> Option<ToolSystemPrompt>`
  trait method (default `None`).
- `build_system_prompt_with_contributions(base, registry)` —
  walks every tool, collects contributions, formats Pi-style
  sections appended to the base prompt.
- `build_system_prompt(config, registry)` chokepoint in
  `nini-core/src/agent.rs` — the agent loop calls this once per
  request, replacing `config.system` with the augmented
  prompt before `build_request`.
- The 5 built-in tools (Bash / Read / Edit / Find / Grep) each
  contribute a snippet + 2–3 guidelines.

### Test coverage

- **675 tests passing** (was 665 in v0.7.1). 10 new tests
  (9 unit + 1 integration) cover: empty base + no tools →
  None; populated base + tools → appended; multiple tools each
  get their own line; empty snippet / empty guidelines
  silently skipped; default None vs explicit `Some(empty())`
  both behave as no-op; end-to-end integration test verifies
  the augmented system prompt reaches the request builder.

### Compatibility

- No public API breakage. `ToolSystemPrompt` is additive;
  existing tools continue to compile and behave identically
  unless they override `system_prompt_contribution`.

### Reference architecture status

Pi Agent Loop architecture parity: **23 / 23 = 100%**.

## [0.7.1] - 2026-09-24

One commit on top of v0.7.0. Closes the architectural purity
gap identified in the v0.7 plan review: `convert_to_llm` was
identity at the agent loop because the actual 7→3 (nini's
10→4) conversion was duplicated in 3 crates AND had a real
behavioral bug.

### Bug fixes

**ToolResult messages were DROPPED on session reload** (v0.6.1
→ v0.7.0 regression)

- The legacy read direction used `_ => None` for every
  non-User/Assistant `entries::AgentMessage` variant, so
  `ToolResult` messages stored in session files vanished
  after reload. **Effect**: any agent loop that saved a
  session and reloaded it lost all tool results — the model
  no longer knew what its tools had returned.
- **Fix**: introduced `nini_core::conversion` as the single
  chokepoint for `SessionEntry::Message → provider::Message`.
  The new chokepoint emits `Role::Tool` (preserving
  `tool_use_id` + `is_error`) per the wiki 7→3 table.

**Assistant messages were stored as `Custom("assistant")`** in
session files

- `nini_session::convert_to_pi_message` was using the wrong
  `entries::AgentMessage` variant (`pi::Custom` with a
  discriminator string) instead of the dedicated
  `pi::Assistant(AssistantMessage)` variant that has existed
  since v0.6.x.
- **Fix**: write direction now maps `Role::Assistant →
  pi::Assistant` and `Role::Tool → pi::ToolResult`. The
  read direction (new chokepoint) handles the inverse
  mapping correctly.

### Added

- **`nini_core::conversion`** — single chokepoint for
  `entries::AgentMessage → provider::Message` conversion.
  Three public functions:
  * `session_entry_to_llm_message(&SessionEntry) -> Option<Message>`
  * `default_session_to_llm(&[AgentMessage]) -> Vec<Message>`
  * `session_message_to_llm(&AgentMessage) -> Option<Message>`
- `nini_tui::commands::entry_legacy_message` and
  `nini_cli::main::cli_entry_legacy` delegate to the
  chokepoint (was 28 + 25 lines of per-variant match; now 9 +
  8 lines of delegation).
- `push_then_read_round_trip` regression test in
  `nini-session` — any future change that breaks the
  write→read round-trip (User / Assistant / ToolResult) fails
  loudly.

### Test coverage

- **665 tests passing** (was 663 in v0.7.0). 20 new
  conversion unit tests + 1 round-trip integration test.
- Net additions: 1 session round-trip + 1 conversion
  round-trip = +21 new tests across 2 crates.

### Compatibility

- Session files written by v0.7.0 with the wrong variants
  (`Custom("assistant")`, `Custom("toolResult")`) still
  round-trip — the new chokepoint handles `Custom` in the
  read direction per the wiki (custom → user).
- No public API surface change.

## [0.7.0] - 2026-09-23

Five commits on top of v0.6.1, taking nini from "feature-complete
but hardcoded" to "Pi-compatible hook architecture". The headline:
**every agent-loop extension point is now a trait method with a
default implementation, so in-process Rust extensions can shape
agent behavior without forking nini-core**.

This is the release described in `docs/plans/v0.7-hook-parity.md`.
Every existing call site stays byte-equivalent: `Agent::new`,
`Tool::execute`, `provider::stream`, etc. — all unchanged
signatures, all unchanged behavior unless the caller opts into a
custom hook.

### Added

**v0.7 M1 — Steering / Follow-up message queues**
(`AgentLoopHooks` trait, 2 methods)

- New `crates/nini-core/src/agent_hooks.rs` defines
  `AgentLoopHooks` with two hook methods (default impl = v0.6.1
  no-op behavior):
  * `get_steering_messages(&[Message]) -> Vec<Message>` —
 invoked
    once per loop iteration after tool execution, before the
    next LLM call. Pi contract: lets the user redirect the
    agent mid-run (e.g. "actually, check X first").
  * `get_followup_messages(&[Message]) -> Vec<Message>` —
 invoked
    once per `Agent::run` call when the model emits no further
    tool calls. Pi contract: lets the user schedule work
    after the current task (e.g. Alt+Enter "then run cargo
    test").
- `Agent::with_hooks(...)` constructor + `Agent::new(...)`
  installed with `NoopHooks` by default (no behavior change
  for existing callers).
- `catch_hook_panic` + `catch_hook_panic_async` defensive
  wrappers — a panicking hook never crashes the agent loop;
  the fallback is `R::default()` + a warn to stderr.

**v0.7 M2 — Tool lifecycle hooks (before / after execute)**

- `Tool` trait gained two methods with default `None`:
  * `fn before(&self) -> Option<Box<dyn BeforeExecute>>`
  * `fn after(&self) -> Option<Box<dyn AfterExecute>>`
- New `BeforeExecute` / `AfterExecute` traits in
  `nini_core::tool`. `BeforeExecute::run` may substitute args
  (`Ok(Some(replaced))`), pass through (`Ok(None)`), or deny
  the call (`Err(permission_denied)`). `AfterExecute::run`
  may rewrite the `ToolOutput` (for redaction / truncation /
  extra details).
- `WrappedTool` newtype + public `ArcBoxAdapterBefore` /
  `ArcBoxAdapterAfterTool` adapters let extensions wrap an
  existing tool without rewriting it.
- `ProjectTrustStore::check(&ToolCall) -> BinaryDecision` —
  per-cwd decision collapses the 4-state `TrustLevel` into a
  2-state `BinaryDecision` (Allow / Deny). The `Ask` level
  collapses to `Allow` with a warn log; interactive prompting
  is deferred to v0.8 (needs cross-task async signaling).
- `panic_msg` helper for extracting human-readable strings
  from `Box<dyn Any>` payloads (used by `catch_unwind` on
  panicking async hooks via `FutureExt::catch_unwind`).

**v0.7 M3a — Internal-only message variants**

- `entries::AgentMessage` gained 3 variants per the wiki's
  7-variant model:
  * `Notification(NotificationMessage { kind, data, timestamp })`
  * `UiMessage(UiMessage { component, props, timestamp })`
  * `AppMessage(AppMessage { source, payload, timestamp })`
- Wire format matches pi JSONL v4 (`role: notification` /
  `uiMessage` / `appMessage`).
- `AgentMessage::is_internal_only()` predicate returns `true`
  for these 3 variants — used by `convert_to_llm` (M3b) to
  filter them from the LLM view.
- `filter_internal_only_messages` skeleton in `agent_hooks.rs`
  documents the hook point (M3a's filter lives at the
  entries→provider boundary, not at the provider layer).

**v0.7 M3b — Context hooks**

- `AgentLoopHooks` trait grew from 2 to 5 methods:
  * `transform_context(&[Message]) -> TransformResult` —
    non-mutating view of messages for the LLM. Returns
    `{ messages, dropped_count, reason }` for observability.
  * `convert_to_llm(&[Message]) -> Vec<Message>` — last
    filter before the LLM sees the messages. Default =
    identity at the provider layer (the real filtering
    happens at the entries→provider boundary in callers).
  * `should_stop_after_turn(&[Message]) -> bool` — soft-stop
    hook. Returns `true` to end the run early. Default =
    `false`. Coexists with the hard `max_iterations` cap
    (both fire; whichever trips first wins).
- `TransformResult` struct + `Default` impl (for
  panic-safety fallback).
- All 3 hooks are wired into `Agent::run` and panic-safe via
  `catch_hook_panic`.

**v0.7 M5b — Operations traits + BashRunner cross-crate
migration**

- New `crates/nini-tools/src/operations.rs` (320 lines):
  * `BashOperations` trait — `exec` / `which` / `kill_pg`
  * `ReadOperations` trait — `read` / `stat_size`
  * `ExecOutcome` struct mirrors the wire shape of the
    previous `nini-tui::BashResult`
  * `DefaultBashOperations` (delegates to migrated
    `BashRunner`) + `DefaultReadOperations` (uses
    `std::fs`)
  * `bash_which` helper
- `crates/nini-tui/src/bash_runner.rs` **moved** to
  `crates/nini-tools/src/bash_runner.rs` via `git mv`. The
  runner had no TUI dependencies, so the move is
  pure-organization. `nini-tui::runtime.rs` updated to use
  `nini_tools::bash_runner::BashRunner`.
- 6 existing BashRunner tests + 11 new Operations tests
  pass under the new location.

### Compatibility

- **No public API breakage.** `Agent::new`, `Tool::execute`,
  `provider::stream`, every CLI flag, every slash command —
  all unchanged. v0.7.0 is a pure-additive release.
- `Tool::before` / `Tool::after` default to `None`; existing
  tool implementations (BashTool, ReadTool, EditTool,
  FindTool, GrepTool) compile and behave identically to
  v0.6.1.
- `ProjectTrustStore`'s public API (`load`, `get`, `set`,
  `save`, `clear`, `default_path`) is unchanged; new
  methods (`check`, `get_for_cwd`, `to_binary`) are
  additive.
- Session JSONL files written by v0.6.x read back unchanged
  into v0.7.0. The 3 new variants use distinct `role`
  tags; old variants keep their existing shape.

### Test coverage

- **644 tests passing** (was 580 in v0.6.1). 14 test suites,
  all green on `cargo test --workspace`.
- Net additions by milestone:
  * M1: +14 (steering / followup / noop integration)
  * M2: +14 (project_trust 9 + tool lifecycle 5)
  * M3a: +10 (entries 8 + agent_hooks skeleton 2)
  * M3b: +15 (agent_hooks 6 + context_hook_tests 9)
  * M5b: +11 (operations 11)
- All new hooks have at least one regression test
  confirming v0.6.1 behavior is preserved when the default
  hooks (`NoopHooks`) are used.

### Known gaps (intentional, for v0.8+)

- Mouse support (click, double-click, wheel) — ratatui
  `EnableMouseCapture` is enabled but `MouseEventKind` dispatch
  is not yet wired.
- OSC 52 image paste path (Kitty / iTerm2). Currently
  `arboard` only.
- OAuth / device-flow auth (env API keys only).
- ~46 of ~51 Pi providers not yet wired (have 5 builtin:
  anthropic, openai, openai-responses, openai-compat, fixture).
- Extension stable C ABI — currently nini-ext is in-process
  Rust only.
- TrustStore "Ask" level needs cross-task async signaling;
  deferred to v0.8 alongside the C ABI bridge.
- Parallel tool execution (M4 from the plan) — file-path
  dependency detection unresolved; deferred to v0.8.
- Concrete `before()` implementations on Bash / Read / Edit
  that call `TrustStore::check` — blocked on `ToolContext`
  learning to carry the trust store.

### Architectural change (the headline)

v0.6.1's `Agent::run` was ~333 lines with hardcoded compaction,
retry, and tool execution. v0.7.0 keeps the same control flow
but layers 5 new extension points on top, each backed by a
trait method with a sensible default. The next release can
swap any one of those defaults without touching the others —
the textbook "open-closed principle" payoff of the Pi design
philosophy.

### Credits

Reference architecture: `docs/spec-v0.85.1` (sourced from the
wiki `concepts/pi-agent-loop-architecture.md`). Plan source:
`docs/plans/v0.7-hook-parity.md`.

## [0.6.1] - 2026-09-23

## [0.6.1] - 2026-09-23

One commit on top of v0.6.0 closing the last known P0 stub:
the `/editor` slash command and `Ctrl+G` are now wired to a real
external editor dance.

### Added

**F020 — External editor (Ctrl+G / `/editor`)**

- New `crates/nini-tui/src/editor.rs` (290 lines): `resolve_editor()`
  with `$VISUAL` → `$EDITOR` → `nano` → `vi` → `notepad` fallback
  chain and a tiny `which()` helper; `temp_path()` for per-process
  unique file paths; `edit_in_external_editor(initial)` writes
  initial to a temp file with a 2-line header comment (stripped
  on read-back), spawns the editor synchronously, reads the file
  back, returns `Some(new_text)` / `None` (no change) / `Err`.
- New `KeyAction::OpenExternalEditor`, bound to `Ctrl+G`
  (readline / bash / Pi muscle memory).
- `AppState.pending_external_editor: bool` flag that the run
  loop polls on a dedicated 25 ms tick; the dance itself runs
  via `handle_external_editor_dance()` which:
  1. Snapshots the input and clears the flag.
  2. `LeaveAlternateScreen` + `disable_raw_mode` + show cursor.
  3. Spawns the editor synchronously (run loop is blocked but
     the TUI is suspended so no UI updates are expected).
  4. `enable_raw_mode` + `EnterAlternateScreen` + hide cursor.
  5. Applies the result: `InputBuffer::replace_whole()` for
     changes, status hint for no-changes, error line for
     spawn failure.
  6. `terminal.clear()` to wipe any stale editor output.
- `InputBuffer::replace_whole(new_text)` — pushes an undo
  snapshot before swapping, so Ctrl+Z restores the pre-edit
  buffer. No-op when text is unchanged (avoids polluting the
  undo stack on round-trip-no-change).
- The previously dead `/editor` slash command now actually
  works: it sets `state.pending_external_editor = true`
  instead of writing a dead status string.

### Test coverage

- **580 tests passing** (was 569 in v0.6.0). All 14 suites green.
- New tests in `nini-tui::editor`:
  `temp_path_is_unique_per_call`,
  `strip_header_drops_only_header`,
  `strip_header_preserves_content_without_header`,
  `strip_header_handles_empty_buffer`,
  `which_finds_absolute_paths`,
  `which_returns_none_for_nonexistent`,
  `resolve_editor_finds_something`,
  `edit_in_external_editor_spawns_and_reads_back`,
  `replace_whole_noop_when_unchanged`,
  `replace_whole_swaps_and_pushes_undo`.
- New keymap test in `nini-tui::keys`:
  `ctrl_g_opens_external_editor`.

### Known gaps (intentional, for v0.7+)

- Mouse support (click, double-click, wheel) — ratatui
  `EnableMouseCapture` is enabled but `MouseEventKind` dispatch
  is not yet wired (`F017`).
- OSC 52 image paste path (Kitty / iTerm2). Currently
  `arboard` only (`F018`).
- OAuth / device-flow auth (env API keys only).
- ~46 of ~51 Pi providers not yet wired (have 5 builtin:
  anthropic, openai, openai-responses, openai-compat, fixture).
- Extension stable C ABI (the v1 host invokes
  `nini_ext_activate` but extensions register commands directly
  through the API rather than returning a typed Rust object).

## [0.6.0] - 2026-09-23

Four commits on top of 0.5.0. The headline is "users can actually
finish a workflow now": end-to-end tmux survey of v0.5 surfaced 18
UX issues that blocked basic flows; this release closes the 9 P0/P1
gaps, lands the 5 P2 polish items, and adds 3 of the v0.6 P3
"beyond Pi" features (command palette, transcript search, verified
undo / kill ring).

### Milestone 1 — basic workflows unblocked

**Bash runner** (was a 25-line stub)

- Real `BashRunner` using `std::process::Command` + thread + mpsc +
  `setsid` + process-group kill (`SIGTERM` → `SIGKILL`) on timeout.
  Unix takes the full path; Windows falls back to best-effort.
- `TranscriptLine::BashExecution` now carries an explicit `stderr`
  field, rendered in error color with a `stderr:` header so the
  three streams (stdout / stderr / exit) stay distinguishable.
- Timed-out runs surface the partial output plus a `timed out`
  suffix instead of swallowing stdout.
- 6 new unit tests (stdout / stderr / exit / timeout / no-timeout /
  max-clamp).

**`@` file completion** (was 8-line stub)

- `extract_at_prefix_pair` walks backward to the most recent `@`
  with a whitespace boundary and skips past `/` so `@src/foo` works.
- `search_files_as_struct` uses `walkdir` (4 levels) + prefix
  filter + `SKIP_DIRS` short-circuit (`.git`, `node_modules`,
  `target`, …).
- `CompletionCache` (5 s TTL, `Arc<Mutex>`) avoids re-scanning on
  every keystroke.
- Capped at `MAX_RESULTS = 50` with a "refine to narrow" hint.
- 10 new unit tests, including the email-`@`-rejection and
  end-of-line cursor cases.

**`Ctrl+L` opens the ModelSelector** (was just a status string)

- Wired through `open_selector:model` flag; the runtime spawns
  `ModelSelector` exactly like `/model`.

**Status bar — cwd / git / cost / context%**

- `nini_core::git::git_branch()` (wrapping `git rev-parse`) and
  `set_status_bar_metadata` plumb the start of 5-state status bar.
- `AgentEventLite::Usage(input, output, cost)` surfaces
  `ProviderUsage.cost.total` as `cost_usd` so the renderer can
  format it.
- "Loaded N skills" banner moved out of the transcript into the
  status toast so it no longer collides with selector overlays.

**Slash command coverage** (REGISTRY: 23 → 28)

- `/help` — opens the help overlay (see M2).
- `/debug` — toggles `debug_logging` state.
- `/status` — prints session id / cwd / git branch / tokens /
  cost / context%.
- `/editor` — sets `open_editor:true` for the runtime to spawn
  `$VISUAL` / `$EDITOR`.

**`/resume` scans session subdirectories** (was always "No
sessions found" on real layouts)

- Replaced `read_dir(base)` with `walkdir` at `max_depth = 4`
  over the whole `~/.pi/agent/sessions/` tree.
- Sorts: cwd-name subdir first, then by mtime descending.
- Capped at 50 entries with a `refine with /resume <query>` hint.

**Slash completion popup is scrollable**

- `CompletionPopup` gained `scroll_offset` + `max_visible` (default
  8) and `select_up` / `select_down` call `scroll_into_view`.
- Only `[scroll_offset..scroll_offset + max_visible]` rows render.
- Title shows `N/total ↕` when the popup overflows.
- `complete()` on empty query returns ALL 28 commands (was capped at
  8, hiding 20 of them).

**Single-Enter submit when completion matches**

- `KeyAction::Submit` checks the popup:
  - 1 candidate OR exact prefix → submit immediately.
  - multiple with `argument_hint` → apply + space (do not submit).
  - multiple without hint → apply + submit.
- Tab still does pure accept for power users.

**Selector panel no longer corrupts layout**

- `selector_area` exactly equals the transcript slice
  (`area.height - status(1) - prompt(3) - footer(1) - padding(1)`).
- `SelectorPanel` fills its inner area with `bg_style` and `Clear`
  so prior transcript content doesn't bleed through (the
  `i│put` artifact).
- Removed the in-transcript banner — it overlapped with the
  selector border.

### Milestone 2 — Pi parity polish

**Unified footer**

- F1 toggles `help_extended`; the bottom footer swaps between a
  5-row short footer and a 13-row exhaustive keymap dump.
- Footer toggling does NOT push transcript lines (was a bug in the
  earlier iteration that littered the visible history).

**`Ctrl+D` double-tap confirm**

- `state.pending_quit` is set on the first press; the status bar
  shows a "press Ctrl+D again to quit" prompt.
- Second press within 3 s actually exits; otherwise the flag clears
  and normal operation resumes.

**`!!cmd` private marker**

- `submit_user_input` distinguishes `!cmd` (regular bash run, sent
  to agent) from `!!cmd` (runs and pushes to transcript but is
  NOT injected into agent context). Useful for sensitive commands
  that you don't want logged into the conversation history.

**Selector cleanup**

- `clear_status_after_selector` wipes stale `open_selector:*` and
  `switch model` strings when a selector closes, so the status bar
  doesn't get stuck on a stale prompt.

**Real `/help` overlay**

- New `help_overlay` module wraps `SelectorPanel` to list all 28
  commands with descriptions, argument hints, and fuzzy filter.
- `SelectorState` trait gained `state_query` / `state_set_query`;
  `state.close_help` lets F1 also clear the active selector.

### Milestone 3 — beyond Pi

**F015 — Command palette (Ctrl+Shift+K)**

- VSCode-style single input + fuzzy search across all 28 slash
  commands plus 2 meta actions ("Clear transcript", "Quit nini").
- New `crates/nini-tui/src/command_palette.rs` implements
  `SelectorState` and reuses the `SelectorPanel` widget.
- Dispatch is prefix-based: `cmd:/<name>` → `commands::dispatch`;
  `action:clear` / `action:exit` → direct state mutation.
- Fixed an upstream bug in `handle_selector_key` where
  `visible` (filtered indices) and `state_selected()` (items
  index) were mixed up; filtering + ↑↓ now navigates correctly.
- Keymap note — Ctrl+K **stays** as `KillToLineEnd` (readline /
  bash / Pi muscle memory). Palette lives on **Ctrl+Shift+K**;
  the Shift modifier avoids breaking either the muscle memory for
  Ctrl+K or the existing Ctrl+Shift+P (CycleModelPrev).

**F016 — Verified undo + kill ring end-to-end**

- `KeyAction::Undo / Yank / YankPop / KillWordBackward /
  KillWordForward` all wired through the runtime; previously
  `kill_to_line_end` and `kill_word_backward` pushed undo
  snapshots AFTER truncation, which broke Ctrl+Z roundtrip.
- Reorder: kill ops now snapshot BEFORE truncating so undo
  restores the deleted text.
- 6 new unit tests covering `kill_word_backward`,
  `kill_word_forward`, yank restores, undo restores, and the
  full kill+undo roundtrip.

**F019 — Transcript full-text search (Ctrl+F)**

- New `KeyAction::OpenSearch` bound to `Ctrl+F`. Original
  attempt to bind plain `/` collided with empty-input
  slash-command autocomplete, so the key was switched.
- `SearchState` on `AppState` tracks query + match indices +
  cursor. Printable chars update the query in search mode (not
  the input buffer).
- `n` / `N` jump to next / previous match with wrap-around.
- Backspace pops one char from the query.
- `Esc` exits search.
- `render_search_bar` shows query + `N/total` counter + hint.
- Layout fix (commit `d4070d0`): extend to 5 rows when search
  is active; ratatui keeps chunk indices stable so chunks[2..4]
  are the same regardless of search state. Earlier code
  hard-coded different indices and pushed the prompt up by a row.

### Test coverage

- **569 tests passing** (was 532 in v0.5.0). 10 consecutive
  `cargo test --workspace` runs all green.
- Test breakdown: 36 nini-ai + 6 nini-cli lib + 21 cli e2e +
  110 nini-core + 3 agent integration + 9 nini-ext + 4
  extension integration + 38 nini-tools + 173 nini-tui +
  15 agent wire e2e + 37 autocomplete e2e + 9 compaction e2e +
  31 interactive e2e + 52 slash command e2e + 24 tui e2e.

### Known gaps (intentional, for v0.7+)

- Mouse support (click, double-click, wheel) — ratatui
  `EnableMouseCapture` is enabled but `MouseEventKind` dispatch
  is not yet wired (`F017`).
- OSC 52 image paste path (Kitty / iTerm2). Currently
  `arboard` only (`F018`).
- Ctrl+G external editor (stubbed; would spawn `$VISUAL` /
  `$EDITOR` / `nano`).
- OAuth / device-flow auth (env API keys only).
- ~46 of ~51 Pi providers not yet wired (have 5 builtin:
  anthropic, openai, openai-responses, openai-compat, fixture).
- Extension stable C ABI (the v1 host invokes
  `nini_ext_activate` but extensions register commands directly
  through the API rather than returning a typed Rust object).

## [0.5.0] - 2026-09-22

Eight sessions of work on top of 0.4.0, taking nini from a public
skeleton to a feature-complete Pi-compatible coding agent.

### Added

**Transcript rendering**

- Full markdown rendering for assistant messages: ATX headings
  (h1-h6), bullet/ordered/task lists, blockquotes, fenced code
  blocks (with language tag), inline `code`, **bold**, *italic* /
  _italic_, `[label](url)` links, soft-wrap at 100 chars.
- ANSI-strip pass before markdown so tool-output escapes don't leak
  through the renderer.
- OSC 8 hyperlink auto-linking (URLs in assistant text become
  clickable on supported terminals).

**Themes**

- Theme system with 15 named color slots (background/foreground/dim/
  muted/borderMuted/accent/success/warning/error/info/code/link/text/
  toolPendingBg/header).
- Two built-in palettes (`Theme::dark()` Pi-style, `Theme::light()`)
  with real hex colors instead of the previous stub.
- JSON theme load via `Theme::load_from_file` / `Theme::parse`.
  Accepts `#RGB`, `#RRGGBB`, `#RRGGBBAA`, and ANSI color names.
- `theme.fg_style(slot)` adds BOLD for emphatic slots (accent,
  success, error, warning, info, header).

**Selectors** — all 6 wired up

- `ModelSelector` lists the 10-entry builtin catalog from
  `ModelRuntime::with_defaults`, tags the current model as
  `is_current`.
- `SessionSelector` scans `~/.pi/agent/sessions/*.jsonl`, sorted
  newest-first.
- `ThinkingSelector` — 5 levels (off/minimal/low/medium/high).
- `TrustSelector` — 3 levels (ask/trusted/never) tied to the
  project's `ProjectTrustStore`.
- `SettingsSelector` — 3 categories (model/theme/thinking), each
  showing the current value.
- `TreeSelector` — visualizes a `&[SessionEntry]` slice with
  per-entry icons (◇ branch, ◆ compaction, › user, • assistant, etc.).
- `SelectorState::state_items` returns fresh items every call so the
  runtime can re-render after every key press.
- `SelectorPanel` is a real ratatui `Widget` — border, title bar,
  filter prompt, scrollable list with selection highlight.
- Word-bounded fuzzy filter (subsequence match within a single
  whitespace-delimited word) so typing "oai" matches "openai" but
  NOT "claude opus 4.7".

**Slash commands**

- `/resume <filter>` — substring filter on session filename; surfaces
  mtime + size for each entry; emits "(no sessions matching ...)"
  on a fully-filtered list.
- `/resume 99` — proper `CommandResult::error` with "Invalid index
  ... Available: 1-N" instead of silently falling through to list.
- 23 slash commands total (was 24; the registry was already complete
  before 0.5.0).

**Editor**

- Ctrl+O toggle collapsed on tool output / tool call / bash
  execution. `AppState::toggle_collapsed(idx)` flips the flag;
  `AppState::collapse_all()` folds every collapsible line.
- Collapsed lines render only their header + a dim "▸ Ctrl+O to
  expand" hint.

**Compaction**

- `BRANCH_SUMMARY_PROMPT` — 6-section prompt (Goal / Constraints /
  Progress / Key Decisions / Next Steps / Output Format) modelled
  after pi-mono.
- `summarize_branch_with_llm(entries, provider, model, ...)` —
  streams an LLM-backed summary, falls back to deterministic
  heuristic on any provider error.
- `summarize_branch(entries)` — offline fallback that extracts
  file operations and user-message counts.
- `serialize_entries_for_prompt` — flattens entries to
  `[NNNN] role body` lines, dropping oldest entries when the running
  total exceeds 24 KB.
- `format_file_operations` — `<read-files>`/`<modified-files>` XML
  block for prompt input (matches pi-mono).

**Settings**

- `SettingsManager` is real (was a 49-line stub). Loads from
  `~/.pi/agent/settings.json`, writes back on `flush()`.
- `Settings` struct has `context_window` (200k default), `reserve_tokens`
  (16k), `keep_recent_tokens` (20k) — used by the auto-compaction
  trigger.
- `Settings::model_name`, `set_default_model`, `set_default_thinking_level`
  — all wired through to the inner struct + JSON serialization.

**Auto-compaction trigger**

- `AppState::should_auto_compact(&Settings) -> bool` — cheap
  `(chars / 4)` heuristic that returns true when the transcript
  exceeds `context_window - reserve_tokens`.
- `AppState::auto_compact_local() -> usize` — deterministic local
  compaction: fold the older half into a `[CONTEXT SUMMARY]` block
  at the head.
- Wired into `submit_user_input`: before each user prompt, if the
  trigger fires, the runtime folds the prefix and pushes a
  "[auto-compact] folded N entries before next turn" line.

**Extensions** (nini-ext now usable)

- `ExtensionLoader::discover(dir)` — walks `dir` for shared-library
  suffixes (`*.so` / `*.dylib` / `*.dll` / `*.ext` / `*.nini_ext`),
  strips the conventional `lib` prefix.
- `ExtensionLoader::load_all(dir, api)` — opens each library with
  `libloading`, looks up the `nini_ext_activate` symbol, and calls
  it. Extensions that fail to load are silently skipped (pi parity).
- `RuntimeApi` is the concrete `ExtensionAPI` implementation,
  thread-safe (`Arc<Mutex<RegisteredState>>` underneath).
- 6 `ExtensionAPI` methods: `register_command`, `register_tool`,
  `send_user_message`, `get_active_model`, `get_current_cwd`,
  `set_status`.
- Each loaded library is kept alive via an `Arc<libloading::Library>`
  held in a `LoadedHandle`.

**Misc**

- Save image with atomic counter + microseconds in
  `save_image_to_temp` (was: `pid + millis` — racy under parallel
  test execution).
- `Entry::default()` added (was missing).
- `AgentMessage = provider::Message` type alias, `entries::EntryType`
  enum, etc. — several internal types reshaped from the 0.4.0
  stub shape.

### Test coverage

- **532 tests passing** (was 233 in 0.4.0) — 10 consecutive
  `cargo test --workspace` runs all green.
- Test breakdown: 36 nini-ai + 6 nini-cli lib + 21 cli e2e +
  108 nini-core + 3 agent integration + 4 nini-ext + 38 nini-tools +
  138 nini-tui + 15 agent wire e2e + 37 autocomplete e2e + 9
  compaction e2e + 31 interactive e2e + 52 slash command e2e + 24
  tui e2e.

### Known gaps (intentional, for v0.6+)

- Ctrl+G external editor (stubbed; would spawn `$VISUAL` /
  `$EDITOR` / `nano`).
- OAuth / device-flow auth (env API keys only).
- ~46 of ~51 Pi providers not yet wired (have 5 builtin: anthropic,
  openai, openai-responses, openai-compat, fixture).
- LLM-based compaction prompt in addition to the heuristic fallback
  (the agent loop calls `compact_history` with `inline_llm_summary`,
  but the prompt is still the v1 one).
- Extension stable C ABI (the v1 host invokes `nini_ext_activate`
  but extensions register commands directly through the API rather
  than returning a typed Rust object).

## [0.4.0] - 2026-09-12

Initial public release. Not announced on any external channel.

[0.7.4]: https://github.com/jinxumi-oss/nini/compare/v0.7.3...v0.7.4
[0.7.3]: https://github.com/jinxumi-oss/nini/compare/v0.7.2...v0.7.3
[0.7.2]: https://github.com/jinxumi-oss/nini/compare/v0.7.1...v0.7.2
[0.7.1]: https://github.com/jinxumi-oss/nini/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/jinxumi-oss/nini/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/jinxumi-oss/nini/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/jinxumi-oss/nini/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/jinxumi-oss/nini/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/jinxumi-oss/nini/releases/tag/v0.4.0
