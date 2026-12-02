# Review

## 运行时/Agent 循环效率调查

**主循环**：`nini-core/src/agent.rs:1996-2230`，`try_stream!` 内单循环合并 Pi 的双层队列循环；每轮经 hooks 快照（:2204）→ `transform_context`/`convert_to_llm` → `build_request`（:3877）组装，`provider.stream` 流式消费（:2281），工具经 FuturesUnordered 工作池派发（:3225-3310）。

**正面信号**
- 工具并行：非串行批 0=不限并发（agent.rs:3228-3238），并行/串行事件序对齐 Pi。
- bash 直用 `tokio::process` 异步+上限读取防内存膨胀（bash.rs:169-200）。
- grep/find 为原生 Rust 实现，无子进程；read/edit/write 用 `tokio::fs`。
- 会话落盘批量化：内存 `append_chained` 攒批，回合末后台线程全量写，锁外 IO（state.rs:2671、runtime.rs:489、session/lib.rs:756）。
- 用量统计增量式：`last_usage` 快照+尾部估算，避免全量重扫（agent.rs:1355）。

**负面信号**
- 每轮 3-4 次全量消息克隆：steering/followup 快照（agent.rs:2047/2067）、hook 快照（:2204）、`build_request` 的 `to_vec`（:3880），O(n) 随上下文线性放大。
- 会话写为整文件重写+`sync_all`+rename（session/lib.rs:756-786），长会话每回合 O(n) 序列化+fsync。
- TUI 无节流：每个事件整帧 `terminal.draw`+整体状态克隆（runtime.rs:1062-1119），流式 TextDelta 高频触发全量重绘；watch 通道仅合并唤醒（:1036-1041）。
- `bash_runner::run_blocking` 为同步阻塞等待（bash_runner.rs:101），operations.rs:82 调用路径阻塞线程。

**瓶颈点**：每轮消息克隆、每回合全量落盘、流式期间全量重绘，三者随上下文/输出速率线性恶化。
