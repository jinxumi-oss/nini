# Review

## Findings

- [MAJOR] `crates/nini-core/src/agent.rs:2917` | 问题: length-stop 拒绝路径（`length_stop_reject`）把合成的 `[reject]` 错误结果直接 push 进 `self.messages`，但既不调用 `annotate_tool_result` 也不调用 `note_turn_progress`（判定与升级只写在 `else` 分支，`agent.rs:3186`）。该路径下 `turn_gained_information=false / turn_all_errors=true` 停在本轮重置值，停滞计数永不累加，模型连续产出「被长度截断的 tool_call + 复读意图」时，停滞守卫完全无感，只有 20000 轮 `RUNAWAY_TURN_BACKSTOP` 能兜住（`length_truncated` 要求 `tool_calls.is_empty()`，`agent.rs:2222`，此处不触发，截断计数也不加）。 | 修法: 在拒绝分支 push 完 Tool 消息后，同样调用 `if let Some(notice) = self.note_turn_progress()? { ... }` 注入 `STALL_NOTICE`（拒绝结果本来就是 `is_error=true` 且无新信息，重置值即正确语义）；或把该判定/注入从 `else` 分支提出来，两条路径共用。

- [MINOR] `crates/nini-core/src/agent.rs:1568` | 问题: `(!turn_gained_information || turn_all_errors)` 中 `turn_all_errors` 一旦为真就压过「本轮有新内容」，即使每轮错误文本各不相同（`content_is_new` 已置 `turn_gained_information=true`）也算停滞。反例：正常排错会话，模型每轮换不同命令、每条都是**不同的**错误信息（确有新信息），但 assistant 措辞高度相似（如「让我再试一次」），连续 6 轮后被误判 `Stalled`。 | 修法: 若希望「新错误内容也算进展」，把条件收紧为 `repeats_intent && !turn_gained_information`（或区分「新非错结果」与「新错结果」）；若维持现状，建议在注释中明示「本轮全错优先于内容是否新」这一取舍。

- [MINOR] `crates/nini-core/src/agent.rs:596` | 问题: `intent_similarity` 注释写「只保留字母/数字/汉字」，实际用 `char::is_alphanumeric()`，保留的是全部 Unicode 字母/数字（西里尔、阿拉伯、希腊、谚文等都会保留），与注释口径不符。 | 修法: 把注释改为「保留 Unicode 字母/数字（`is_alphanumeric`），忽略空白与标点、大小写」，或改用显式的 ASCII + CJK 判定，二者取其一保持注释与实现一致。

## 逐条结论（审查要点 1-5）

1. 结论: 通过。`stalled = repeats_intent && (!turn_gained_information || turn_all_errors)`（`agent.rs:1568`）在正常任务上无确定性误触发：只要本轮有任意一条「新内容且非错」的结果，`turn_gained_information=true && turn_all_errors=false` → 不停滞。`turn_all_errors` 初值 `true`（`agent.rs:878`）不会被误用：`note_turn_progress` 仅在 `!tool_results.is_empty()`（`agent.rs:3186`）时调用，而该路径每条结果都经 `annotate_tool_result` 的 `self.turn_all_errors &= is_error`（`agent.rs:1537`）修正，初值必被覆盖；空工具结果的轮根本不进判定。

2. 结论: 有问题。重置点 `agent.rs:1883-1884` 位于主循环体顶部、每轮 LLM 调用前，覆盖并行批、顺序批、compact/truncation `continue`、`break 'outer` 重试等所有进入工具批的路径。但**判定**不完整：`length_stop_reject` 分支（`agent.rs:2917-2940`）直接 push 结果后跳过 `annotate_tool_result` 与 `note_turn_progress`，该路径无判定（见上 MAJOR）。其余路径重置与判定均覆盖。

3. 结论: 通过。`last_turn_text` 仅在 `note_turn_progress` 内更新（`agent.rs:1566-1567`），即只在有工具结果的轮更新。无工具结果的轮（`has_more_tool_calls=false`，`agent.rs:2842`）通常直接结束运行；仅在 follow-up 复活时继续，此时下一轮 `turn_text` 会在 `agent.rs:2771` 重新覆盖，比较对象是上一「有工具结果轮」的文本。跳过无工具轮文本不会制造误判——模型若回到与上一个工具轮相同的意图且结果仍无进展，正是要判的停滞，无构造出的误判反例。

4. 结论: 通过。以 `Role::User` 注入干预消息（`agent.rs:3191`）未破坏既有不变量：(a) follow-up/steering 钩子忽略传入快照、只从队列取消息（`crates/nini-cli/src/app.rs:696,717`），角色不参与判断；(b) `usage_at_len` 在 `agent.rs:2800` 记录于 assistant 消息之后、工具批之前，注入的通知落在 `messages_after_last_usage()` 的尾部（`agent.rs:1075`），被正确计入尾部估计，不产生重复计数；(c) 压缩边界按 `estimated_tokens()` 计算，通知在尾部范围内一并估算，无越界；(d) 与既有 `[CONTEXT SUMMARY]` / `TRUNCATION_CONTINUATION_NOTICE` 的 User 注入约定一致（`agent.rs:2274,3189`）。

5. 结论: 通过。`intent_similarity`（`agent.rs:600-626`）无 panic 风险：单字符走 `(c,c)` 兜底、空串走 `is_empty` 分支，`windows(2)` 不会越界；`shared / union` 仅在两集合均非空时执行（`union≥1`），无除零；插入点 `STALL_NOTICE.replace(...)`、`self.messages.push`、`stalled_turns - 1`（先自增后判断，`agent.rs:1573-1576`）均安全，无 unwrap/索引风险。
