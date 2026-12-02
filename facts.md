# Facts
- F1: nini-tui 为 ratatui 交互 TUI：crate 下无 main.rs，入口是 lib.rs，导出 runtime::run；运行时采用 crossterm raw 模式 + 异步事件循环（从 keys 流读按键），不是 stdin 逐行文本读取。 (`/home/jin/nini/crates/nini-tui/src/runtime.rs:1`)
- F2: TUI 主路径不逐行读 stdin；stdin 读取只出现在诊断/测试路径：ambiguous_probe.rs:110（stdin().read）、ambiguous_probe.rs:153（wait_readable 用 poll 检测 stdin）。 (`/home/jin/nini/crates/nini-tui/src/ambiguous_probe.rs:110`、`ambiguous_probe.rs:153`)
- F3: TUI 有明确「提交输入」动作：Enter 提交。 keys.rs:147-148（Submit, "Enter without Shift"）；keys.rs:320-323（Enter 落 Submit）；runtime.rs:1477（On Submit 启动 agent runner）；runtime.rs:635（Submit 后驱动单轮 agent，push 事件）。 (`/home/jin/nini/crates/nini-tui/src/keys.rs:147`、`keys.rs:320`、`runtime.rs:1477`、`runtime.rs:635`)
- F4: 「composer ready」信号未确认：在 ini-tui/src 全库搜索 "composer" 无命中，未见 composer ready 信号；如需确认需检查 keys/state/commands 等键与状态定义。 (`/home/jin/nini/crates/nini-tui/src`)
- F5: 未发现 pi 的 rpc/ACP 协议实现：对 /home/jin/nini/crates 搜索 rpc、acp、agentSession（json-rpc 属 rpc 子串）全库无命中，无相关文件:行号。 (`/home/jin/nini/crates`)
- F6: CLI 单次执行输出格式（-p/--print）未找到/未确认：尚未在 ini-cli/src 定位 -p/--print 实现，无法确认 stdout 是结构化 JSON 事件流还是纯文本；需对 ini-cli/src 做 print/--print 项定位。 (`/home/jin/nini/crates/nini-cli/src`)
- F7: 会话文件格式：nini-session 实现 JSONL v3 会话编解码（与 pi v0.84.3 session-format.md 对齐），第 1 行 SessionHeader、第 2 行起 SessionEntry（9 种类型），格式版本常量 JSONL_FORMAT_VERSION=3；SessionHeader 含 type/version/id，且含向 pi-mono 转换函数 convert_to_pi_message。 (`/home/jin/nini/crates/nini-session/src/lib.rs:1`，行号未确认：本次 read 未输出行号，需 grep -n 复核)
