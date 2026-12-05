# nini

> 一个干净的 Pi agent，用 Rust 重写——作者力求保留 Pi agent 最初的原滋味。
>
> A clean Pi agent, rewritten in Rust — the author's aim is to keep Pi's
> original flavor.

**在找 Pi agent 的 Rust 版本？就是这个。**
nini 是 [Pi](https://github.com/earendil-works/pi)（Mario Zechner 写的
TypeScript AI coding agent）的 **Rust 重写版**：同样的 `~/.pi/agent` 格式、
同样的 23 条斜杠命令，用一个 6.7 MiB 的单文件二进制代替整套 Node.js 工具链。
也常被搜作：*Pi agent Rust*、*Pi 的 Rust 版本*、*Pi agent 的 Rust 版本*、
*Pi coding agent 的 Rust 实现*、*Rust implementation of Pi*、*Rust 版 Pi agent*、
*Pi 的 Rust 重写*——按标签找的话是 `pi-agent` / `pi-coding-agent` / `pi-agent-rust`。

[English](README.md) | **简体中文**

[![Status](https://img.shields.io/badge/status-v1.2.0-green)](https://github.com/jinxumi-oss/nini/releases)
[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Tests](https://img.shields.io/badge/tests-2545%20passing-green)](https://github.com/jinxumi-oss/nini/actions)
[![Rust](https://img.shields.io/badge/rust-1.85%2B-orange)](https://www.rust-lang.org)

nini 是 [Pi](https://github.com/earendil-works/pi)（Mario Zechner 写的
AI coding agent）的 **Rust 重写版**。它读 `~/.nini/agent/`——
**nini 自己的目录**——但*格式*与 Pi 兼容：同一种 session JSONL v4，
同样的 23 条斜杠命令，外加 5 条自己的。把你的 skills、`settings.json`
和 `models.json` 放进 `~/.nini/agent/`，它们照常可用。

nini 不是想做一个"不一样的 agent"。它就是 **Pi，只不过用 Rust 写**——
作者的目标是保留 Pi 最初的原滋味：同一份配置、同样的 session 文件、
同样的命令、同样的手感，不多加东西，也不少拿东西。

> nini is not trying to be a different agent. It is Pi, in Rust — and the
> author's aim is to keep Pi's original flavor.

这里"干净"是两层意思，两层都是字面意义上的：它的**代码是从零用 Rust 写的**
——没有翻译或抄写 Pi 的任何一行 TypeScript——同时它也是**以 Pi v0.85.1 的
固定行为基线为参照的 Rust 重写**：`references/pi-0.85.1/` 钉住了 Pi 的源码
（422 个文件，每个带 sha256 锁），仓库里任何关于 Pi 行为的断言都对着这个
快照复算核对，而不是单纯声称——它不是逐行移植，而是用 Pi 的源码当行为契约。
同时它也是一个**干净** 的 agent：没有账号、没有云、没有遥测、没有功能膨胀，
凡 Pi 没做的事 nini 也不做。

## 致敬——Pi 是原作，我们只是把它翻译成了 Rust

**Pi 是原作，nini 是译本。** 让这个项目有价值的一切——agent loop、session JSONL
格式、斜杠命令面、settings schema、压缩算法，以及"保持小巧、保持无聊、保持本地"
的整套哲学——都由 **[Mario Zechner](https://mariozechner.at)
（[@badlogic](https://github.com/badlogic)）** 与
**[earendil-works/pi](https://github.com/earendil-works/pi)**（MIT）的维护者与
贡献者设计出来。**没有 Pi 就没有 nini。谢谢你们。**

为了让这份"欠债"**可核验**而不只是一句声明：**Pi v0.85.1 的源码被固定在本仓库里**
——`references/pi-0.85.1/`，422 个文件，每个都带 sha256 锁——并且指向它的 **每一条符号引用**（写下时是 340 条，由 `scripts/pi-oracle-lock.py --verify-refs` 实时复算）
（`agent-loop.ts#shouldStopAfterTurn`，而不是 `agent-loop.ts:225`）每次跑门禁都会
重新解析。本仓库里任何一句关于 Pi 行为的断言，要么能落到 Pi 源码的某一行上，
要么它就是个 bug。

也感谢 **[Armin Ronacher](https://github.com/arminronacher)** 和 Rust 社区——
tokio、ratatui、reqwest、serde——正是这套生态让这样的项目几周内能落地。

nini 里的任何错误都由我们自己承担，与 Pi 无关。如果 Pi 上游出了你急需的功能，
请提 [issue](https://github.com/jinxumi-oss/nini/issues/new)——优先级列表对齐的是
上游被要求最多的功能。

### 保留 Pi 最初的原滋味 (Keeping Pi's original flavor)

具体就是下面这些，不多也不少：

- **自己的 `~/.nini/agent/`，格式与 Pi 兼容。** 你的 skills、`settings.json`、
  `models.json` 原样读取（放进 nini 的目录后）；nini 读写的都是同一套 session JSONL v4——**真实的 Pi 会话语料
  读完 0 行丢失**（conformance 套件实测；在 v0.10 之前 nini 会丢掉其中 48%）。
- **同样的 23 条斜杠命令**，同样的分发方式。其中 `/share` **永远不会**做 Pi
  那一版做的事——Pi 把会话传到 secret GitHub gist，而 nini 无账号、无云、
  不回传，所以它会直说这一点，并指向 `/export`（把会话写成本地文件）；
  另外 5 条 nini 自有命令是**增补，不是替换**。
- **没有账号、没有云、不会打电话回家。** 没有登录、没有遥测、没有同步、
  没有自动更新。唯一的网络流量就是你配置的模型 provider；`/login` 只是
  告诉你该设哪个环境变量。
- **一个可执行文件。** 不需要 Node 运行时、包管理器或守护进程——纯 MIT，
  无任何授权附加条款。
- **同样的手感。** Pi 的键位、流式节奏、命令面板、transcript：只是换
  ratatui 来画，画出来还是 Pi。

## 为什么用 nini

- **单个 6.7 MiB 可执行文件**（压缩后 2.5 MB），取代一整套 Node.js 工具链
- **无授权附加条款**——纯 MIT，不像某些带着 OpenAI/Anthropic 再分发限制的分支
- **2545 个单元 + 集成测试**，含基于属性的 SSE 模糊测试，以及会真的拉起
  HTTP 服务器的端到端线格式测试
- **内置工具可扩展**——bash、read、write、edit、grep、find
- **流式 TUI**，带斜杠命令自动补全

## 功能

| 领域 | 已实现 |
|---|---|
| **Provider** | Anthropic、OpenAI（Chat + Responses）、OpenAI-compatible（任何 `/v1/chat/completions`）、fixture（离线测试） |
| **默认模型** | `MiniMax-M2.7-highspeed`——用 `--model` 或 `/model` 覆盖 |
| **工具** | `bash`（进程树 kill、超时、SIGTERM→SIGKILL）、`read`、`write`（原子写）、`edit`（精确匹配）、`grep`（正则 + .gitignore）、`find`（glob + .gitignore） |
| **TUI** | ratatui + crossterm，readline 式编辑、kill ring、历史回溯、斜杠命令补全下拉、命令面板（Ctrl+Shift+K）、transcript 搜索（Ctrl+F）、外部编辑器（Ctrl+G） |
| **斜杠命令** | Pi 全部 23 条内建命令（`/model`、`/export`、`/new`、`/quit`……），外加 5 条 nini 独有（`/help`、`/status`、`/prompt`、`/debug`、`/editor`） |
| **Session** | JSONL v4 编解码 + 旧版 v3 读取；读 `~/.nini/agent/skills/`、`settings.json`、`models.json` |
| **压缩** | 本地确定性摘要（未做 LLM 摘要，属后续）；上下文溢出时自动触发 |
| **Hooks（v0.7）** | 与 Pi 兼容的 5 方法 `AgentLoopHooks` trait：steering / followup / transform_context / convert_to_llm / should_stop_after_turn。工具执行前后的生命周期 hook。BashOperations + ReadOperations 让后端可 mock。 |

## 为什么可信

nini 让每一项关于 Pi 行为的断言都**可核验**，而不是只做声明。证据在仓库里，且在 CI 里执行：

- **唯一且版本锁定的 Pi 基线。** Pi v0.85.1 被钉成行为基线（`references/pi-0.85.1/`，422 个文件，每个带 sha256 锁）与文件格式规范（`references/spec-v0.85.1/`）同版本。目标版本在 `references/TARGET.json` 里冻结，并由 `scripts/pi-target-lock.py` 锁定；要重锚到其他版本，必须先有书面差分计划。
- **工具面是验证，不是断言**。`crates/nini-tools/tests/tool_contract_parity.rs` 逐字段比对 nini 每个工具与 Pi 运行时工具契约（description、参数名/类型/参数描述、`required`、`promptSnippet`、`promptGuidelines`），并断言 Pi 的每个工具都存在（唯一例外是明确登记的 `powershell`）。它在 CI 里跑。
- **行为断言来自运行真实 Pi 的产物，而不是手写样本。** 对标 fixture 由真实 Pi 0.85.1 会话录制（`scripts/pi-session-record.sh`）；工具契约与截断期望值由执行 Pi 自身代码产出（`scripts/pi-tool-dump.mjs`、`scripts/truncate-oracle.mjs`），CI 会重新生成并发现漂移即失败。
- **每个门禁都有变红路径。** 不变量在「`fix` 没配对应断言」时会让 CI 失败；目标锁定、键位对照、工具契约对照各自在无法满足时都会变红。没有靠眼睛判断的断言。
- **发布产物有身份校验。** 发布二进制内嵌提交、构建时间与 dirty 标记，`scripts/build-release.sh` 拒绝无法解析身份的二进制，每个 release 包都带 `.sha256` sidecar（`release/nini-x86_64-unknown-linux-gnu.tar.xz.sha256`）。
- **依赖锁定。** `Cargo.lock` 已提交；`cargo fmt` 与 `clippy -D warnings` 在 CI 里跑，测试还额外在 release profile 下跑（因为测试无法执行 release 二进制会运行的代码：profile 与 `panic` 策略不同）。

## 快速开始

### 安装

```bash
curl -fsSL https://raw.githubusercontent.com/jinxumi-oss/nini/main/install.sh | bash
```

安装脚本把 `nini`（以及给旧版 pi 安装用的 `nini` 启动器）放进
`~/.local/bin`。如果它还不在 `PATH` 里，把这个目录加进去。

### 不配 API key 先跑起来（fixture provider）

```bash
nini -p "echo hello"
nini demo "find TODOs and fix them"
```

fixture provider 返回写好的脚本回复，让你不花一个 token 也能走遍每条代码路径。

### 接真 provider

```bash
export ANTHROPIC_API_KEY="sk-ant-..."
nini --provider anthropic -p "refactor the auth middleware"

# 或者用环境变量
export NINI_PROVIDER=openai
export OPENAI_API_KEY="sk-..."
nini -p "summarize this codebase"

# OpenAI-compatible（vLLM、OpenRouter、Together 等）
export NINI_PROVIDER=openai-compat
export OPENAI_BASE_URL="http://localhost:8000/v1"
export OPENAI_API_KEY="local"
nini -p "what does this function do?"
```

### 交互式 TUI

```bash
nini
```

你会得到一个四块式终端界面：状态栏、transcript、输入编辑器、按键提示。
输入 `/` 唤出斜杠命令补全。`Ctrl+C` 中断，`Ctrl+D` 退出。

## CLI 命令

| 命令 | 作用 |
|---|---|
| `nini` | 启动交互式 TUI（需要 TTY） |
| `nini -p "<task>"` | 单次 print 模式 |
| `nini demo [task]` | 脚本化自主演示（不需要 API key） |
| `nini info` | 显示已加载的 skills、settings 和 provider |
| `nini --provider <name>` | 指定 provider（`anthropic`、`openai`、`openai-responses`、`openai-compat`、`fixture`） |
| `nini --model <id>` | 覆盖默认模型 |
| `nini --tool-execution <mode>` | 一批工具调用逐个跑（`sequential`）或全部一起跑（`parallel`，默认） |
| `nini --help` / `--version` | 帮助 / 版本 |

## TUI 键位

| 按键 | 作用 |
|---|---|
| `Enter` | 发送输入 |
| `Shift+Enter` | 换行（多行输入） |
| `Esc` | 中断运行 / 清空输入 / 关闭弹层 |
| `Ctrl+C` | 中断当前操作 |
| `Ctrl+D` | 退出 nini（3 秒内按两次） |
| `Ctrl+L` | 切换模型 |
| `Ctrl+F` | 打开 transcript 搜索 |
| `Ctrl+G` | 用外部编辑器打开当前输入（$VISUAL/$EDITOR） |
| `Ctrl+Shift+K` | 打开命令面板 |
| `F1` | 切换短/长页脚 |
| `Ctrl+A` / `Ctrl+E` | 行首 / 行尾 |
| `Home` / `End` | transcript 跳到最旧 / 最新（与 Pi 一致） |
| `Ctrl+K` | 删到行尾 |
| `Ctrl+U` | 清空输入 |
| `Ctrl+W` | 向前删一个词 |
| `Alt+D` / `Alt+Y` | 向前删词 / 弹出删除 |
| `Ctrl+Y` / `Ctrl+/` | 粘贴 / **撤销** |
| `Ctrl+T` | 切换思考等级 |
| `Ctrl+P` / `Ctrl+Shift+P` | 下一个 / 上一个模型 |
| `Ctrl+O` | 折叠/展开工具输出 |
| `Ctrl+V` | 从剪贴板粘贴图片 |
| `PageUp` / `PageDown` / `Shift+End` | transcript 上翻 / 下翻 / 跳到最新 |
| `Ctrl+←` / `Ctrl+→` | 按词左右跳 |
| `↑` / `↓` | 在行间移动光标；到首/末行时回溯历史输入 |
| `Tab` | 接受选中的补全 |

## 斜杠命令

Pi `builtin.json`（v0.85.1）里的 23 条命令全部可识别，另有五条 nini 独有
的增补——`/help`、`/status`、`/prompt`、`/debug`、`/editor`——它们是
**扩展，不是对等**，不计入对等声明。标为 **stub** 的命令会输出"尚未实现"，
而不是假装干了什么。`/share` 不是 stub：它是一次**有意拒绝**（本机不做云端
分享），并指向 `/export`。
nini 没有实现的开关或命令会**带着理由被拒绝**——绝不会收下然后丢掉。

| 命令 | 参数 | 状态 |
|---|---|---|
| `/settings` | — | 完整实现（选择器） |
| `/model` | `<provider/model>` | 部分实现（只改状态，**不**落盘） |
| `/tree` | — | 真实实现（session 的 ASCII 树） |
| `/thinking` | `<off\|minimal\|low\|medium\|high\|xhigh\|max>` | 完整实现（校验并**落盘**到 `settings.json`） |
| `/scoped-models` | `add` / `remove` / `clear` / `list` | 完整实现（模型循环表，落盘） |
| `/export` | `[path]` `--include-thinking` | 完整实现（写 HTML 到 `~/.nini/agent/exports/`） |
| `/import` | `<path>` | 真实实现 |
| `/share` | — | 拒绝（本机不做云端分享），并指向 `/export` |
| `/copy` | — | 完整实现（剪贴板；失败时回落到 stdout） |
| `/name` | `<name>` | 部分实现（只在内存，不落盘） |
| `/session` | — | 部分实现（报告 session id 与文件路径） |
| `/changelog` | — | 真实实现 |
| `/hotkeys` | — | 完整实现（**运行时从键位表推导**） |
| `/fork` | `[n]` / `at n` | 真实实现（写出分支 session 文件） |
| `/clone` | — | 真实实现（复制 session 文件） |
| `/trust` | — | 完整实现（落盘到信任存储） |
| `/login` | `<provider>` | 列出 provider + 密钥该放哪 |
| `/logout` | — | 告诉你该取消哪个变量（无法改父 shell） |
| `/new` | — | 完整实现（清空 transcript） |
| `/compact` | — | 真实实现（session 层压缩） |
| `/resume` | `[<n\|query>]` | 真实实现（交互式 session 选择器） |
| `/reload` | — | 完整实现（重读 `settings.json`；**skills 需要新 session**——prompt 在一个 run 的生命周期内是固定的） |
| `/quit` | — | 完整实现 |

五条 nini 独有命令是**扩展，不是 parity**——它们不在 Pi 的 `builtin.json` 里，
也不计入那 23 条：

| 命令 | 参数 | 状态 |
|---|---|---|
| `/help` | — | 真实实现（列出全部命令） |
| `/status` | — | 真实实现（一次性状态块） |
| `/prompt` | `<name> [args]` | 真实实现（跑一个 prompt 模板） |
| `/debug` | — | 完整实现（切换 debug 日志到文件） |
| `/editor` | — | 真实实现（用 `$EDITOR` 打开当前输入） |

## Pi 生态兼容性

nini 读写与 Pi v0.85.1 完全相同的文件格式：

| 内容 | 位置 |
|---|---|
| 用户级设置 | `~/.nini/agent/settings.json` |
| 项目级设置 | `./.nini/settings.json` |
| 用户级 skills | `~/.nini/agent/skills/<name>/SKILL.md` |
| 项目级 skills | `./.nini/skills/<name>/SKILL.md` |
| 模型 | `~/.nini/agent/models.json`（项目级 `./.nini/models.json` **不**用于构造 provider——见下） |
| 会话 | `~/.nini/agent/sessions/<project>/<timestamp>.jsonl` |
| 斜杠命令 | 23 个名字一致（另加 5 条 nini 独有）；参数提示不一致——Pi 只对 `model`、`thinking`、`login` 声明参数提示 |

`settings.json` 的 `retry` 段现在真的生效：它决定瞬时错误重试几次（`maxRetries`，
默认 3）与退避多久（`baseDelayMs`，默认 2000ms，每次翻倍）；Pi 的 camelCase 拼写与
nini 的 snake_case 都认。

`settings.json` 的 `liveness` 段控制存活指示器的时间阈值：
`provider_response_secs`（默认 60，等响应头的上限——请求已发出、服务器迟迟不回
响应头时的上限；与「流空闲」分开）、
`provider_stream_idle_secs`（默认 120，provider 流多久没数据算挂死）、
`no_progress_model_secs`（默认 60，等模型时多久没动静算"无进展"）、
`no_progress_tool_secs`（默认 180，等工具时的同一阈值；必须大于
`provider_stream_idle_secs`）。
校验规则：`no_progress_tool_secs` 必须不小于 120（bash 的默认超时），否则正常的
`cargo test` 会被误报成"卡住了"；任何一个阈值写 0 会被换回默认值。

你可以在一个终端跑 `nini -p`、另一个终端跑 `pi`——两边写的是同一种
session JSONL。

## 已知限制（截至 v1.0.0）

**有意的范围决定**（owner 于 2026-11-05 拍板）——它们**不是缺陷**，也不在等待修复：

- **没有语法高亮。** 代码块不着色。Pi 会着色，nini 不做。卡点**不是体积**
  （实测：syntect + fancy-regex +0.63 MiB，onig +0.90 MiB），而是
  **scope → 主题槽的映射表**；而且 Pi 的高亮实现
  （`src/utils/syntax-highlight.ts`）**不在对照快照里**，所以「逐行对齐 Pi 的输出」
  在本仓库内无法验证。九个 `syntax*` 主题槽**保留为契约位**——它们的名字是 Pi 自己的
  （`docs/plans/r9-syntax-highlighting.md` §4）。
- **扩展不在 parity 范围内。** Pi 用 `jiti` 加载 TypeScript 扩展；`crates/nini-ext`
  是 `dlopen` 的 cdylib，两者没有共同的执行模型。接上也跑不通，所以保留为
  NOT WIRED 并写明原因，而不是半接上（`docs/GOALS.md` §4 R6/R11）。
- **mermaid 块是占位，不是图。** nini 画 `◇ mermaid · <kind>` 加源码行。
  真图需要布局引擎；Pi 用的是 npm 包，其 Rust 上游在本机不可得。
  **刻意不提供 `markdown.mermaid` 设置**：只有占位框时，`final` 与 `streaming`
  两个取值行为完全相同，而一个什么都不做的设置比没有设置更糟
  （`docs/GOALS.md` §4 R12）。

都是对着这个二进制验证过的，不是从旧 README 抄来的。项目目标与当前状态
写在 [`docs/GOALS.md`](docs/GOALS.md)——它是"nini 想成为什么"的权威；
本节只是面向用户的摘要。

- **`/share` 永远不做云端分享。** Pi 的 `/share` 把会话传到 secret GitHub
  gist——那要账号、要出网，而 nini 按设计两者都没有（无账号、无云、不回传）。
  所以 nini 的 `/share` 会直说这一点，并指向 **`/export <path>`**（把会话写成本地
  HTML 或 JSONL 文件）。其余 23 条 Pi 命令都能分发；
  `/tree`、`/fork`、`/settings` 是真实实现
- **工具执行模式是「按批次」设的，不是「按工具」设的。** `--tool-execution
  sequential`（或 settings.json 里的 `tool_execution`——`toolExecution` 也作为别名
  认，与 `maxIterations` 同款）让一整批工具调用**逐个**
  跑——这与 Pi 的 SDK 里的批次级开关（`config.toolExecution`）是同一件事。Pi 的
  **工具级** `executionMode` 在 nini 这边没有对应物：nini 没有运行时扩展系统，
  没有工具能声明它（差距 **B21**）。两边的**默认行为一致**：Pi 的内建工具与
  nini 的都没声明它，所以两边都不会把整批降级
- **串行模式下工具事件的顺序与 Pi 不同。** Pi 逐个工具发「执行开始」，所以
  start 与 end 交错；nini 只有模型流里的开始事件，一批工具的 start 会全部排在
  任何结果之前（差距 **B20**）
- **被中断的那一轮，已经拿到的工具结果会被丢弃。** Pi 保留中断前已完成工具的
  结果；nini 把它们丢掉，并给每个未完成的调用补发一条 `[aborted]`——发一部分
  `tool_results` 会破坏与下一次模型调用的 API 契约。这是**有意设计**，不是疏忽
- 压缩用的是本地确定性摘要，不是基于 LLM 的摘要
- 命令行上的 `--continue-session` / `--session-id` / `--fork` 会被拒绝，
  并指向对应的 TUI 命令。**TUI 里开始的对话会落盘**：写在
  `~/.nini/agent/sessions/<project>/<timestamp>_<suffix>.jsonl`（Pi 的形状），
  footer 显示会话 id，`/resume` 能列出来。（v0.10.8 之前，对话退出即丢，
  除非先执行 `/new`——那是差距 **A5**）
- 没有基于 LLM 的**分支**摘要：`/fork` 会创建真正的分支，但 Pi 的
  `navigateTree`（在同一个文件里跳到另一个节点，并可选地总结被放弃的内容）
  尚未实现
- Pi 0.85.1 的 40 个 provider 里，nini 有 37 个实现（9 个 native + 28 个 thin shells，7 个品牌：`anthropic`、`openai`（含 `openai-responses` / `openai-compat`）、`google`、`deepseek`、`groq`、`mistral`、`cohere`），其余用 `models.json` 配置
- **你在 `models.json` 里声明的模型现在能被读懂了**（用 Pi 的拼写：
  `contextWindow`、`maxTokens`、`reasoning`），它们会出现在 `/model` 与
  `--list-models` 里，context window 用的就是你写下的那个数字。
  但**价格不随之而来**：`models.json` 不写费率，nini 也不会编一个——
  没有已知价格的模型不显示费用标签，读起来是「未知」，绝不是「免费」
- **项目级 `models.json` 里的 provider 条目不参与 provider 构造。** 只有用户级的
  `~/.nini/agent/models.json` 能**构造** provider。项目级那份
  （`<cwd>/.nini/models.json`）只用于**模型目录**：它声明的模型确实会出现在
  `/model` 与 `--list-models` 里，但它的 `providers` 条目**不采用**——里面的
  base URL、凭证，以及 `apiKey` 里写成 `"!cmd"` 的命令，都到不了任何一次请求。
  原因是安全，不是「还没做」：你只是 clone 了一个目录，那份文件不该有权把 nini
  指向它自己选的主机、塞给它一份凭证，更不该有权让它执行一条命令（provider 的
  `apiKey` 可以写成 shell 命令，nini 与 Pi 一样会执行它）。Pi 0.85.1 压根没有
  项目级 `models.json` 这个概念。
- **运行中的 `!cmd` 边跑边出，`Esc` 就能中止。** `!cmd`（与 `!!cmd`）在 UI 线程
  **之外**执行：输出逐块推进 transcript，命令跑着的时候 TUI 照常重绘，
  `Esc` 会杀掉这条命令的**整棵进程树**（SIGTERM → SIGKILL）。Pi 也是边跑边
  逐块推输出，并且 `Esc` 就能中止。对应差距 **B4a**，v0.16 关掉。
- **mermaid 代码块渲染成一块**明确的降级占位**，不是图。** Pi 的 mermaid 渲染器
  （`src/ui/components/mermaid.ts`）**不在参考快照里**，它的确切输出无从验证，
  而 nini 没有 mermaid 布局引擎（也不会为此引入依赖）。nini 做的是把话说清楚：
  标题是 `◇ mermaid · flowchart`（图种），正文直说「没画」，源码逐行保留——
  所以不会有任何一行丢失。把它变成真图需要布局引擎，对应差距 **B22**。
- **transcript 里的 URL 以纯文本呈现，不可点击。** Pi 自己往终端写字节，能发出
  OSC 8 超链接；nini 经 ratatui 的 cell 缓冲区绘制，没有 hyperlink 支持 ——
  把那段转义序列塞进去，它会变成**字面 cell 文本**，终端把 URL 当可见文字画出来，
  那一行比屏幕还宽，**框就破了**（对应差距 **D3**）。
- **内置工具集与 Pi 0.85.1 一致**——`read` / `write` / `edit` / `bash` / `grep` /
  `find` / `ls`，连**工具描述、参数 schema、prompt 贡献**都逐条对齐
  （对照物是 Pi 自己的工具定义在**运行时**的转储，见
  `references/pi-0.85.1/tool-contracts.json`）。唯一的例外是 **`powershell`**
  （Pi 里是 Windows 专用），nini 不提供；POSIX 下由 `bash` 覆盖同样的场景
- **在这 8 个之上，nini 自己多一个 `task` 工具**（v1.1）——把一段自成一体的子任务
  交给**独立上下文**的子代理，`tasks` 形态并发出最多 4 个，各自有墙钟上限（默认
  600 s）与轮数上限（60 轮），子代理**拿不到 `task` 本身**所以不能再分派。这是
  **nini 原生能力，不是 Pi 对齐项**（Pi 0.85.1 没有子代理），工具描述与 schema 见
  `crates/nini-cli/src/subagent.rs`
- **连按两次 Esc 会打开 tree 选择器**（`settings.json` 里的
  `double_escape_action`：`"tree"` 或 `"none"`）。Pi 的第三种取值 `"fork"`
  打开的是「历史用户消息选择器」——nini 没有对应物，所以它**出声说**
  没有，而不是打开 tree 冒充
- `/reload` 会重读 settings、主题、**键位**与**模型目录**；但它**不能**重读
  **skills**——nini 的系统提示词在会话一生里固定（Pi 能，因为它重建运行时）。
  命令会把这句实话说出来，而不是声称「已重载」
- 不支持 OAuth / device-flow 授权——只用环境变量里的 API key
- 没有扩展运行时。这是**刻意**移出范围的：它当初被规定为 Rust cdylib，
  而 Pi 加载的是 TypeScript，两者没有共同的执行模型。见
  `docs/plans/v0.10-pi-parity-refactor.md` §26
- 提示词模板和 AGENTS.md / CLAUDE.md 上下文文件会被**带着理由拒绝**，
  而不是被悄悄忽略
- **没有语法高亮。** Pi 会给围栏代码块上色（`highlightCode`），write
  工具的 diff 里也一样；nini 只用基础样式渲染代码块。那九个 `syntax*`
  主题槽位存在但没人读——是预留，不是实现
- **平台覆盖：当前 release 只提供 Linux x86_64 的预编译二进制（无 macOS /
  Windows / arm64 预编译）；要构建其他平台，用 install.sh 从源码构建（Rust
  1.85+）。**

## 架构

```
crates/
├── nini-core/   # Agent 循环、provider trait、tool trait、session、skills、
│                 #   settings、压缩、消息类型
├── nini-ai/      # Anthropic + OpenAI + OpenAI-Responses + OpenAI-compat +
│                 #   fixture provider + SSE 解析器
├── nini-tools/   # bash、read、write、edit、grep、find
├── nini-session/ # JSONL v4 编解码 + 旧版 v3 桥接
├── nini-tui/     # 按键 + 状态 + 渲染 + 运行时 + 斜杠命令 + 自动补全
├── nini-cli/     # `nini` 可执行入口
├── nini-conformance/  # Pi 对等 oracle——没有产品代码，只有
│                 #   关于 Pi 的、会变红的陈述
└── nini-ext/     # 空。留在 workspace 里，并带一个说明为什么的头注释；
                  #   它的路线已被证伪（见计划 §26）
```

依赖方向是 `nini-cli` → `nini-tui` → `nini-core` → 不再有别的。
`nini-ai` 和 `nini-tools` 通过 trait 接到 `nini-core` 上，所以新增一个
provider 或工具只是改一个文件。

## 开发

### 构建与测试

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
```

测试套件里有针对 SSE 解析器的基于属性模糊测试（`proptest`）、会拉起编译
出来的二进制的端到端 CLI 测试、用 `ratatui::backend::TestBackend` 做
帧级快照断言的 TUI 集成套件，以及一个 `nini-conformance` crate——它**只**
装 Pi 对等的 oracle：关于 Pi 0.85.1 的、可执行的陈述，改 nini 就能让它们变红。

conformance 测试的规矩：fixture 必须来自 Pi 的真实输出，绝不来自 nini 自己。
一个拿 nini 和自己对照往返的测试抓不住线格式的 bug，因为那类 bug 是对称的
——`stop_reason` / `stopReason` 的大小写差异就是这样在 950 个绿灯里活下来的。

本次发布的每一个修复，都用"重新注入缺陷、确认对应测试变红"的方式验证过。

### 新增一个 provider

1. 新建 `crates/nini-ai/src/<provider>.rs`
2. 实现 `nini_core::Provider` trait（只有 `name()` 和 `stream()`）
3. 把 SSE 事件翻译成 `nini_core::StreamEvent`
4. 在 `crates/nini-cli/src/main.rs::build_provider` 里注册
5. 在 `crates/nini-ai/src/<provider>.rs` 里加测试

### 新增一个工具

1. 新建 `crates/nini-tools/src/<tool>.rs`
2. 实现 `nini_core::tool::Tool`（只有 `name()`、`spec()` 和 `execute()`）
3. 在 `crates/nini-cli/src/main.rs::build_tools` 里注册
4. 测试与实现写在一起

## 致谢

见文件顶部的 [「致敬——Pi 是原作，我们只是把它翻译成了 Rust」
](#致敬pi-是原作我们只是把它翻译成了-rust)。

## 许可

MIT——见 [LICENSE](LICENSE)。

## 参与贡献

欢迎贡献。提交信息风格、PR 模板和 `good first issue` 标签见
[CONTRIBUTING.md](CONTRIBUTING.md)。安全问题见 [SECURITY.md](SECURITY.md)。
