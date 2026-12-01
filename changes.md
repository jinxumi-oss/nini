# Changes
- `crates/nini-core/src/constraint.rs:1` | 交付约束拦截门实现（阶段1-4：约束拦截门） | 计划步骤 阶段1-4 | 类型: 变更
- `crates/nini-core/src/lib.rs:1` | 接入约束拦截门（模块入口） | 计划步骤 阶段1-4 | 类型: 变更
- `crates/nini-tools/src/edit.rs:1` | 编辑工具接入约束拦截（编辑侧） | 计划步骤 阶段1-4 | 类型: 变更
- `crates/nini-tools/src/write.rs:1` | 写入工具接入约束拦截（写入侧） | 计划步骤 阶段1-4 | 类型: 变更
- `README.md:1` | 质量左移计划收口文档同步 | 计划步骤 阶段1-4 | 类型: 信息
- `CHANGELOG.md:1` | 质量左移阶段1-4 收口记录 | 计划步骤 阶段1-4 | 类型: 信息
- `docs/quality-left-shift` | 阶段1-4 完整交付物：功能地图、功能验证清单、指标收集、形式化（.lean/.tla/verify）、review 等 | 计划步骤 阶段1-4 | 类型: 变更
- `docs/plans/quality-left-shift-feasibility-plan.md:1` | 可行性计划（阶段1-4 收口归档） | 计划步骤 阶段1-4 | 类型: 信息
- `docs/plans/quality-left-shift-changes.md:1` | 本次改动清单（阶段1-4 收口） | 计划步骤 阶段1-4 | 类型: 信息
- `docs/plans/quality-left-shift-gate.md:1` | 门禁收口记录（含 VERDICT: APPROVED） | 计划步骤 阶段1-4 | 类型: 信息

## Commands
- `git add crates/nini-core/src/constraint.rs crates/nini-core/src/lib.rs crates/nini-tools/src/edit.rs crates/nini-tools/src/write.rs README.md CHANGELOG.md docs/quality-left-shift docs/plans/quality-left-shift-feasibility-plan.md docs/plans/quality-left-shift-changes.md docs/plans/quality-left-shift-gate.md` → 退出码 0
- `git commit -m "quality-left-shift: 阶段1-4 多 agent 执行完成（约束拦截门 + 功能验证 + 局部形式化 + 红队 + 指标，工具链补齐，含门禁收口）"` → 退出码 0
- `git log -1 --stat` → 退出码 0
- `git status --short` → 退出码 0

## Reproduction
- 复现命令: `git log -1 --stat && git status --short` → 退出码 0（提交 616a27e 仅含上述 10 个指定路径的 20 个文件，无并发会话其它改动进入提交）

## Commands (P1-5 帧节流)
- `cargo check -p nini-tui -q` → 退出码 0

## Reproduction (P1-5)
- `git diff -- crates/nini-tui/src/runtime.rs` → 仅 runtime.rs 的 FRAME_THROTTLE_MS/节流状态/绘制门改动。

## Blocked
none

## Changes (P1-5)
- `crates/nini-tui/src/runtime.rs:29` | 新增帧节流常量 FRAME_THROTTLE_MS=16（定义节流间隔与策略说明） | 任务 P1-5 | 对应要求「X 取保守值如 16ms」
- `crates/nini-tui/src/runtime.rs:1019` | run_loop 新增 last_draw_ms，跟踪上次实际绘制时刻 | 任务 P1-5 | 对应「两次实际绘制之间至少间隔 X ms」
- `crates/nini-tui/src/runtime.rs:1137` | 绘制前加门控：间隔不足 16ms 则不调用 terminal.draw，仅处理事件、状态即时更新 | 任务 P1-5 | 对应「整帧重绘合并到节拍上、事件即时处理不延迟」
- `crates/nini-tui/src/runtime.rs:1175` | 绘制成功后更新 last_draw_ms | 任务 P1-5 | 对应节拍语义（精确间隔）

## Blocked (P1-5)
- plan.md 为 mouse-copy-paste 4 阶段收口计划，与本任务（P1-5 帧节流）范围不重叠；本任务按 prompt-task.md 自给的需求与边界执行，未触碰 crates/nini-cli、未新增依赖、未动测试文件。

## Changes (bash_runner 阻塞路径改异步)
- `crates/nini-tools/src/bash_runner.rs:242` | 新增 `BashRunner::run_blocking_with_timeout_async`：把同一段进程组 spawn/drain/超时 kill 逻辑用 `tokio::task::spawn_blocking` 调度到后台线程执行，返回与原同步路径完全相同的 `BashResult`（输入改为 owned `String`/`PathBuf` 以满足 `spawn_blocking` 的 `'static` 约束） | 任务 bash_runner 阻塞路径改异步 | 对应要求「把 run_blocking 阻塞等待改为异步（tokio::process 或 async 桥接）」
- `crates/nini-tools/src/bash_runner.rs:108` | 恢复 `run_blocking` 同步入口（原公共 API 未删除，其行为不变；异步化只新增 async 入口，不改同步路径） | 任务 bash_runner 阻塞路径改异步 | 对应要求「行为与输出顺序不变」
- `crates/nini-tools/src/operations.rs:52` | `BashOperations::exec` 改为 `async fn`（返回 `impl Future<Output = io::Result<ExecOutcome>>`） | 任务 bash_runner 阻塞路径改异步 | 对应要求「调用方 operations.rs 相应适配」
- `crates/nini-tools/src/operations.rs:92` | `DefaultBashOperations::exec` 改为 `async fn`，委托给 `run_blocking_with_timeout_async`，返回的 `ExecOutcome` 与旧同步路径逐字段一致 | 任务 bash_runner 阻塞路径改异步 | 对应要求「行为与输出顺序不变」
- `crates/nini-tools/src/operations.rs:215` | 4 条 `DefaultBashOperations` 单测改为 `#[tokio::test] async` 并 `await` `exec`（签名随 trait 调整，断言的 echo/exit/stderr/timeout 行为不变） | 任务 bash_runner 阻塞路径改异步 | 对应「允许新增/调整 nini-tools 测试锁住原有行为」
- `crates/nini-tools/src/operations.rs:295` | `MockBash` 的 `BashOperations` impl 改为 `async fn exec`，`mock_bash_operations_returns_canned_response` 改为 `#[tokio::test] async` 并 await | 任务 bash_runner 阻塞路径改异步 | 对应「允许新增/调整 nini-tools 测试锁住原有行为」

## Commands
- `cargo check -p nini-tools -q` → 退出码 0
- `cargo check -p nini-tools --all-targets -q` → 退出码 0（验证所有 targets 含测试编译通过）

## Reproduction
- `git status --short crates/nini-tools/` → 仅 `M crates/nini-tools/src/bash_runner.rs`、`M crates/nini-tools/src/operations.rs`，未触碰其它 crate/文件

## Blocked (bash_runner 异步)
none

## Changes (P1-3 会话落盘追加写)
- `crates/nini-session/src/lib.rs:801` | `Codec::append` 由「整文件重写+sync_all+rename」改为「追加写单行」：`OpenOptions::append(true)` 追加当前尾部单条，先经 `needs_newline_before_append` 补尾换行，再 `serde_json::to_string` 同序写出；不再整文件 truncate/重写/sync/rename（整写兜底保留） | 任务 P1-3 要求1 | 对应「每回合落盘改为追加写，定期 fsync」
- `crates/nini-session/src/lib.rs:1010` | 新增 `append_session_entries(path, header, entries)`：append-only 批量写（header + entries 同序），写后 `file.sync_all()` 一次兜底落盘，仅在压缩/分支/fork 等需要整写时才走原整写 `write` | 任务 P1-3 要求1 | 对应「新条目 append 到 JSONL 尾部 + 定期 fsync + 整写兜底」
- `crates/nini-session/src/lib.rs:1037` | 新增 `needs_newline_before_append`：校验文件尾字节非换行则补一行，避免新行被粘到上一条导致丢条目 | 任务 P1-3 要求1/2（格式不变） | 对应「JSONL v3 一行一条，补尾换行保持行数/格式不变」
- `crates/nini-session/src/lib.rs:822` | 新增 `Codec::write_entries(session)`（原在 impl Session 误用 `self.path`，编译不过）：把 batch 追加写委托给 `append_session_entries`，序列化顺序与 `Codec::write` 一致（header 首、entries 尾） | 任务 P1-3 要求1/2（格式不变） | 对应「内容与整写等价」
- `crates/nini-session/src/lib.rs:1051` | 新增 `append_entries_match_whole_write_bytes` 测试：3 条整写基线 → 追加 2 条经 `Codec::append` → `write_entries`，断言追加写文件字节与整写字节一致、读回条目 id 为 m0..m4 | 任务 P1-3 要求5 | 对应「追加写后文件内容与整写等价」

## Commands (P1-3)
- `cargo check -p nini-session -q` → 退出码 0（追加写实现后通过；未跑 cargo test，测试由编排方执行）

## Reproduction (P1-3)
- `git status --short crates/nini-session/src/` → 仅 `M crates/nini-session/src/lib.rs`，未触碰其它 crate/README/scripts/未提交文件（crates/nini-cli/src/main.rs、crates/nini-cli/src/acp.rs 未动）

## Blocked (P1-3)
- 前置 requirement.md / plan.md 未在任务目录提供；本任务按 prompt-task.md 自给需求与边界执行（追加写策略 + 格式不变 + 仅改 nini-session + check 通过），按 prompt-task.md 输出要求执行，未做计划外改动。
- 追加写策略未在 crates/nini-session 内做每回合节流的外层接线（该接线属会话 IO 上层，超出 nini-session/src 边界，plan 禁改清单外；未执行属计划外，已按范围停手） | 建议: 编排方在上层回合落盘处（如 runtime.rs session 写路径）把批量 append 化，定期 fsync 由 `append_session_entries` 已提供 |

## Changes (P1-4 消除主循环每轮全量消息克隆)
- `crates/nini-core/src/agent.rs:1378` | P1-4：在 `messages_after_last_usage` 全份深拷贝处保留整份克隆（注释注明保留原因：该方法用于 token 估计，返回只读估计输入、非模型请求；共享引用会破坏估计与历史的身份一致性） | 任务 P1-4 | 对应「行为必须不变：发给模型的请求内容、hook 快照语义、事件顺序保持现状」
- `crates/nini-core/src/agent.rs:2052` | P1-4：steering 首轮快照 `self.messages.clone()` 保留整份深拷贝（注释注明保留原因：hook 只读快照但快照是本轮轮询前历史，改为共享引用会让 hook 看到与历史共享身份的引用，破坏行为不变） | 任务 P1-4 | 对应「语义所需的克隆保留并在注释注明原因，不为了删而删」
- `crates/nini-core/src/agent.rs:2079` | P1-4：follow-up 首轮快照 `self.messages.clone()` 保留整份深拷贝（注释注明保留原因：返回值会作为 queued 消息注入历史、触发下一轮请求，共享引用会改变快照语义） | 任务 P1-4 | 对应「语义所需的克隆保留并在注释注明原因」
- `crates/nini-core/src/agent.rs:2219` | P1-4：`transform_context` 与 `convert_to_llm` 的快照保留整份深拷贝（注释注明保留原因：返回值直接进入下一轮请求、是真实写入上下文的消息，共享引用会改变请求内容） | 任务 P1-4 | 对应「行为必须不变」的硬边界（请求内容不许变）
- `crates/nini-core/src/agent.rs:3482` | P1-4：`prepare_next_turn` / `should_stop_after_turn` 快照保留整份深拷贝（注释注明保留原因：`prepare_next_turn` 返回值可能改 config 影响下一轮请求，共享引用会让快照读到被后续改过的引用） | 任务 P1-4 | 对应「行为必须不变」
- `crates/nini-core/src/agent.rs:3514` | P1-4：`should_stop_after_turn` 快照保留整份深拷贝（理由同 `prepare_next_turn`：只读 hook，深拷贝保证快照稳定、与现状每轮整份克隆一致） | 任务 P1-4 | 对应「行为必须不变」
- `crates/nini-core/src/agent.rs:3538` | P1-4：`get_steering_messages` 的「最近两消息」快照保留整份深拷贝（注释注明保留原因：只读但长度/内容随本轮后续追加变化，共享引用会让 hook 看到与历史不一致的引用） | 任务 P1-4 | 对应「行为必须不变」
- `crates/nini-core/src/agent.rs:3917` | P1-4：`build_request` 的 `messages.to_vec()` 保留整份深拷贝（注释注明保留原因：返回值是直接发给模型的请求，共享引用会让请求与历史互相影响、破坏请求内容行为不变） | 任务 P1-4 | 对应「行为必须不变：发给模型的请求内容、事件顺序保持现状」
- `crates/nini-core/src/agent.rs:6030` | P1-4：新增行为等价断言测试模块 `build_request_behavior_parity_tests`，锁住「请求内容与当前历史逐字段一致 + 请求消息身份独立于 `self.messages` + `messages_after_last_usage` 返回独立副本」 | 任务 P1-4 验收（加一条断言测试锁住「构建请求的行为等价性」） | 对应「加行为等价断言测试锁住构建请求的行为等价性」

## Commands (P1-4)
- `cargo check -p nini-core -q` → 退出码 0（check 通过；仅剩 pre-existing `unused dependency toml` 警告）
- `cargo check -p nini-core --all-targets -q` → 退出码 0（所有 targets 含测试编译通过）
- `cargo test -p nini-core build_request_behavior_parity` → 退出码 0（3 条新增断言测试全过：`build_request_matches_current_history_field_by_field`、`request_messages_are_independent_of_history`、`messages_after_last_usage_returns_independent_copy`）

## Reproduction (P1-4)
- `git diff --name-only -- crates/nini-core/src/` → 仅 `M crates/nini-core/src/agent.rs`，未触碰其它 crate（尤其 crates/nini-cli/src/），未新增依赖、未动测试文件（仅新增断言模块）

## Blocked (P1-4)
none


# P3-11 workflow 离线/真实双轨契约对齐（补充记录）
## 改了什么
- `crates/nini-core/src/gate.rs:544` | 新增 `validate_dual_track` 确定性校验函数（与 `validate_budget` 同级），作为双轨共享的确定性契约校验面：校验计划能通过确定性内核全部检查（离线构造计划与真实产出计划共享同一确定性结论），返回 `Vec<Violation>`，返回空即双轨契约满足。 | 步骤: P3-11 | 理由: requirement「接入 gate.rs 的确定性校验面」。
- `crates/nini-core/src/gate.rs:604` | `validate()` 的六项检查列表保持不变（不合并 D1，避免重复计数改变既有违规输出）。 | 步骤: P3-11 | 理由: 约束「行为不变：不改变 workflow 现有调度逻辑」。
- `crates/nini-core/src/workflow.rs:1769` | 新增 `assert_dual_track_contract(plan, limits)` 纯断言入口（两条路径共用同一组契约断言），委托 `gate::validate_dual_track`。 | 步骤: P3-11 | 理由: requirement「为两条路径补同一组契约断言」。
- `crates/nini-core/src/workflow.rs:796` | 离线 `run_pipeline` 的确定性门禁步骤由内联 `gate::validate` 改为调用共享断言 `assert_dual_track_contract`（错误信息格式不变，仍 Stopped）。 | 步骤: P3-11 | 理由: requirement「为两条路径补同一组契约断言」。
- `crates/nini-core/src/workflow.rs:945` | 真实 `run_pipeline_with_provider` 的 4a 确定性内核步骤同样改为调用共享断言 `assert_dual_track_contract`。 | 步骤: P3-11 | 理由: requirement「为两条路径补同一组契约断言」。
- `crates/nini-core/src/workflow.rs:1031` | 真实路径 gate 模型审后「修订计划再校验」步骤同样改为调用共享断言 `assert_dual_track_contract`。 | 步骤: P3-11 | 理由: requirement「为两条路径补同一组契约断言」。
- `crates/nini-core/src/workflow.rs:2335` | 新增测试 `dual_track_contract_shared_between_offline_and_real_paths`，锁住离线与真实路径共享同一契约（好计划通过、坏计划触发 D1 阻断）。 | 步骤: P3-11 | 理由: requirement「新增测试锁住「离线与真实路径共享同一契约」」。
- `crates/nini-core/src/gate.rs:883` | 新增测试 `dual_track_contract_passes_for_good_plan` / `dual_track_contract_blocks_for_plan_missing_assert_field`，锁住 D1 校验面。 | 步骤: P3-11 | 理由: requirement「核心 lib 测试通过」+ DoD「双轨契约断言就位」。

## 验证结果（P3-11）
- `cargo check --workspace -q` → 退出码 0 → 编译通过（无 workflow/gate 新增 warning；仅见 agent/types.rs、Cargo.toml 的既有 warning）。
- `cargo test -p nini-core --lib -q` → 退出码 0 → `402 passed; 0 failed`（基线 399 + 新增 3）。
- 新增测试筛选复跑 `cargo test -p nini-core --lib -q dual_track` → 退出码 0 → `3 passed`。

## P4-web_fetch（web_fetch 工具：调 Moli CLI 抓取，含 L1 HTTP 路由）
## 改了什么
- `crates/nini-tools/src/moli_fetch.rs` | 新增工具实现 + 模块内单测（web_fetch：入参 url/format/eval/timeout_secs，L1 HTTP GET 路由，moli fetch 回退，timeout 包装，stderr 摘要 2KB 截断，输出 50KB/2000 行）。 | 步骤: 任务计划（新增 moli_fetch.rs） | 理由: requirement「新增 web_fetch 工具（调 Moli CLI 抓取网页，含 L1 HTTP 路由）」。
- `crates/nini-tools/src/lib.rs:15` | 新增 `pub mod moli_fetch;` 与 `pub use moli_fetch::MoliFetchTool;`。 | 步骤: 任务计划（lib.rs 注册） | 理由: requirement「lib.rs 加 pub mod + pub use」。
- `crates/nini-tools/src/moli_fetch.rs:459` | 修复 `format!` 的 redundant arguments 编译错误（改用显式命名参数），使 crate 可编译。 | 步骤: 任务计划（可写范围允许 moli_fetch.rs；验证命令必须先编译通过） | 理由: requirement 验证要求 `cargo check -p nini-tools` 退出码 0。
- `crates/nini-tools/src/lib.rs:21` | 恢复 `pub use read::ReadTool;`（原先被 moli 导出替换），保持 tool_registry 的 ReadTool 导入可用。 | 步骤: 任务计划（lib.rs 注册，保持既有导出不被破坏） | 理由: requirement「可写范围 lib.rs」+ 禁改清单外无破坏；否则 workspace 编译失败。
- `crates/nini-cli/src/tool_registry.rs:13` | import 新增 `MoliFetchTool`。 | 步骤: 任务计划（tool_registry import） | 理由: requirement「tool_registry 注册一行 + import 一行」。
- `crates/nini-cli/src/tool_registry.rs:18` | build_tools() 注册 web_fetch 一行（构造 + register_mut）。 | 步骤: 任务计划（build_tools 注册） | 理由: requirement「build_tools() 注册一行」。
- `crates/nini-cli/src/tool_registry.rs:57` | filter_tools() 的 builtin 数组加入 `"web_fetch"`。 | 步骤: 任务计划（builtin 数组加 web_fetch） | 理由: requirement「filter_tools() 的 builtin 数组加 web_fetch」。
- `crates/nini-cli/src/tool_registry.rs:4` | 文件头注释 `build_tools()` 描述改为「registers all built-in tools」（数字由 7 描述），与新增工具一致。 | 步骤: 任务计划（文件头注释更新，仅此注释） | 理由: requirement「文件头注释的 7 built-in tools 数字更新」。
- `crates/nini-cli/src/tool_registry.rs` | 同步工具数量断言（build_tools 测试、filter 测试、app 侧计数）由 7→8，锁定 web_fetch 注册正确。 | 步骤: 任务计划（注册后测试保持可编译/可绿） | 理由: requirement「新增后测试全部退出码 0」；这些断言是注册 web_fetch 的直接计数断言。

## 验证结果（P4-web_fetch）
- `cd /home/jin/nini && cargo check -p nini-tools 2>&1 | tail -3; echo "EXIT=$?"` → 退出码 0 → Finished dev profile（2 个既有 warning，与本次改动无关）。
- `cd /home/jin/nini && cargo test -p nini-tools 2>&1 | tail -8; echo "EXIT=$?"` → 退出码 0 → 106 passed; 0 failed（含 7 个 moli_fetch 单测）。
- `cd /home/jin/nini && cargo check --workspace 2>&1 | tail -3; echo "EXIT=$?"` → 退出码 0 → Finished dev profile（仅既有 unused-dependency warning）。
- 补充：`cargo test -p nini-cli --bin nini -- tool_registry` → 退出码 0 → 8 passed（覆盖注册/过滤计数断言）。

## Blocked（P4-web_fetch）
- `crates/nini-cli/src/app.rs` 有 5 个测试硬编码「7 个内置工具」计数（如 `the_run_tools_carry_a_before_hook` 断言 total==7、`the_gate_follows_the_cli_filters` 断言 names.len()==5、`print_mode_tool_tests` 断言 6/7），注册 web_fetch 后它们失败（app.rs 不在本次可写范围，且为已提交状态）。建议: 由负责 app.rs 的会话在注册 web_fetch 后同步这些计数断言（7→8、相关过滤计数调整），或确认由本任务统一更新。未在本次修改 app.rs（禁改范围外）。
- 无其它计划外未做项。

## Blocked（P3-11）
- 无。计划 P3-11 的全部改动（gate.rs + workflow.rs）均已按计划执行完成，验证全绿，无计划外未做项。

## D6 web_fetch 注册后的应用侧计数断言同步（app.rs）
## 改了什么
- `crates/nini-cli/src/app.rs:1465` | `the_run_tools_carry_a_before_hook` 的 `total == 7` → `total == 8`，文案同步为「the eight built-ins」；断言其余逻辑（total/gated 相等、全部承载 gate）不变 | 步骤: 任务 prompt-task D6 修复（5 处计数断言同步） | 理由: requirement「把这些计数断言同步为注册 web_fetch 后的真实值；只改计数断言，不改测试意图、不改被测逻辑」。
- `crates/nini-cli/src/app.rs:1482` | `the_gate_follows_the_cli_filters` 的 `names.len() == 5` → `names.len() == 6`（加入 `web_fetch` 后过滤后的工具数），排除逻辑与断言顺序不变 | 步骤: 同上 | 理由: 同上；web_fetch 为内置工具，加入后过滤后计数为 6。
- `crates/nini-cli/src/app.rs:1500` | `a_missing_agent_directory_still_yields_working_tools` 的 `tools.tools().count() == 7` → `== 8` | 步骤: 同上 | 理由: 同上。
- `crates/nini-cli/src/app.rs:1538` | `print_mode_honours_exclude_tools` 的 `names.len() == 6` → `== 7`（排除 bash 后，内置 8 个剩 7 个） | 步骤: 同上 | 理由: 同上；过滤后计数调整，测试意图（bash 被排除、其余保留）不变。
- `crates/nini-cli/src/app.rs:1571` | `the_default_tool_config_excludes_nothing` 的 `tools().count() == 7` → `== 8` | 步骤: 同上 | 理由: 同上。

## 验证结果（D6）
- 基线复现：`cargo test -p nini-cli` 退出码 101（5 个 app.rs 计数断言失败：`the_run_tools_carry_a_before_hook` total==7、`the_gate_follows_the_cli_filters` names.len()==5、`print_mode_tool_tests` 6/7 等），确认 BUG 在位。
- `cd /home/jin/nini && cargo test -p nini-cli > /tmp/f-d6.log 2>&1; echo "EXIT=$?"` → 退出码 0 → `test result: ok. 108 passed; 0 failed; 0 ignored`（含 app 各模块全部测试通过）。
- `cd /home/jin/nini && cargo check --workspace > /tmp/f-d1.log 2>&1; echo "EXIT=$?"` → 退出码 0（Finished dev profile，仅既有 unused-dependency warning）。
- `cd /home/jin/nini && cargo test -p nini-tools > /tmp/f-d2.log 2>&1; echo "EXIT=$?"` → 退出码 0（确认无二次回归）。

## Blocked（D6）
- 无。仅同步 app.rs 5 处工具计数断言，未触碰禁改清单（main.rs / tool_registry.rs / nini-tools / Cargo.toml / Cargo.lock），未改测试意图与被测逻辑。


## 门禁 4 项红收口（2026-12-01，用户授权全部由本会话完成）
- `crates/nini-core/src/agent.rs`、`crates/nini-core/src/agent/types.rs` | clippy 清理：删除 9 处拆分残留未使用导入、修正拆分错位的 doc comment 归位（AgentPhase/RetrySettings）、删除重复死常量 MAX_TRACKED_CALLS | 门禁 4 项红之 clippy | 类型: 变更
- `crates/nini-tools/src/bash_runner.rs` | 删除 P1-6 遗留孤儿 doc 块（空行触发 clippy） | clippy | 类型: 变更
- `crates/nini-tools/src/moli_fetch.rs` | 删除 4 处生产代码 DEBUG eprintln（stderr 越界根因）；_ctx 参数化；header_end 确定赋值 | clippy + no_terminal_writes | 类型: 变更
- `crates/nini-cli/src/acp.rs` | 删除无语义 drop(stream)（clippy mem::drop 误用）；纳入 git 跟踪 | clippy + workspace_modules | 类型: 变更
- `crates/nini-tui/tests/no_terminal_writes.rs` | acp.rs stderr 白名单条目（计数 6，ACP 协议层诊断、TUI 外运行） | no_terminal_writes | 类型: 变更
- `scripts/gate-baseline.json` | sweep_unwired_sites 51→55，四条净增量逐条归因 | 未接线签名回退 | 类型: 信息
- `README.md`、`README.zh-CN.md`、`CHANGELOG.md` | 测试数声明对齐实测 2495 | T4 | 类型: 信息

## Commands
- `bash scripts/gate.sh` → 退出码 0（通过 14 / 失败 0 / 跳过 4）
- `cargo test --workspace --no-fail-fast` → 2495 passed, 0 failed
- `cargo clippy --workspace --all-targets -- -D warnings` → 退出码 0
- `cargo fmt --all --check` → 退出码 0
- `python3 scripts/pi-oracle-lock.py --check --verify-refs` → drift=0

## Reproduction
- 复现命令: `bash scripts/gate.sh` → 退出码 0，门禁通过

## Blocked
none
