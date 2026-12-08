# nini

> A clean Pi agent, rewritten in Rust — the author's aim is to keep Pi's
> original flavor.
>
> 一个干净的 Pi agent，用 Rust 重写——作者力求保留 Pi agent 最初的原滋味。

**Looking for the Rust version of the Pi agent? / 在找 Pi agent 的 Rust 版本？**
**This is it.** nini is a Rust reimplementation of
[Pi](https://github.com/earendil-works/pi) — the TypeScript AI coding agent
by [Mario Zechner](https://mariozechner.at) — with the same `~/.pi/agent`
formats, the same 23 slash commands, and one 6.7 MiB binary in place of a
Node.js toolchain. Also known as: *Pi agent Rust*, *Pi coding agent Rust
rewrite*, *Rust implementation of Pi*, *Pi agent 的 Rust 版本*, *Pi 的 Rust 版本*,
*Rust 版 Pi agent*, *Pi 的 Rust 实现* — and if you are searching by topic tag,
`pi-agent` / `pi-coding-agent` / `pi-agent-rust`.

[English](README.md) | [简体中文](README.zh-CN.md)

[![Status](https://img.shields.io/badge/status-v1.2.0-green)](https://github.com/jinxumi-oss/nini/releases)
[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Tests](https://img.shields.io/badge/tests-2565%20passing-green)](https://github.com/jinxumi-oss/nini/actions)
[![Rust](https://img.shields.io/badge/rust-1.85%2B-orange)](https://www.rust-lang.org)

nini is a Rust reimplementation of [Pi](https://github.com/earendil-works/pi),
the AI coding agent by Mario Zechner. It reads `~/.nini/agent/` — **nini's own
directory** — but the *formats* stay Pi-compatible: the same session JSONL v4,
and 23 slash commands with the same names plus 5 of its own. Copy your
skills, `settings.json` and `models.json` into `~/.nini/agent/` and they work
as they are.

nini is not trying to be a different agent. It is Pi, in Rust — and the
author's aim is to keep Pi's original flavor: the same configuration,
the same session files, the same commands, the same feel in the hand,
with nothing bolted on and nothing taken away.

"Clean" here means two things, and both are meant literally. Its **code is
written from scratch in Rust** — no line of Pi's TypeScript was transcribed or
copied into it — while it is a **Rust re-implementation against Pi v0.85.1's
pinned behavioral oracle**: `references/pi-0.85.1/` holds Pi's source (422 files,
each sha256-locked) so every Pi-behavior claim here is re-resolved and checked
against it, not merely asserted. A claim in this repo about Pi's behavior
either points at a line of Pi's own source, or it is a bug — this is the oracle,
not a copy. It is also a **clean** agent: no account, no cloud, no telemetry, no
feature bloat, nothing that Pi does not also do.
> 「干净」在这里是两层意思，两层都是字面意义上的：它的**代码是从零用 Rust
> 写的**——没有翻译或抄写 Pi 的任何一行 TypeScript——同时它也是一个**干净**的
> agent：没有账号、没有云、没有遥测、没有功能膨胀，凡 Pi 没做的事 nini 也不做。
> 完整中文版见 [README.zh-CN.md](README.zh-CN.md)。

## Credits — this is Pi's project, we only rewrote it

**Pi is the original; nini is the translation.** Everything that makes this
project worth anything — the agent loop, the session JSONL format, the
slash-command surface, the settings schema, the compaction algorithm, and the
whole "keep it small, keep it boring, keep it local" philosophy — was designed
by **[Mario Zechner](https://mariozechner.at) ([@badlogic](https://github.com/badlogic))**
and the maintainers and contributors of
**[earendil-works/pi](https://github.com/earendil-works/pi)** (MIT). If Pi did
not exist, nini would not exist. **Thank you.**

To make that debt *checkable* rather than merely declared, **Pi v0.85.1's
source is pinned inside this repository** — `references/pi-0.85.1/`, 422 files,
each sha256-locked — and **every symbolic citation** into it (340 at the time of writing, recomputed by
`scripts/pi-oracle-lock.py --verify-refs`) (`agent-loop.ts#shouldStopAfterTurn`,
never `agent-loop.ts:225`) are re-resolved against that snapshot on every gate
run. A claim in this repo about Pi's behavior either points at a line of Pi's
own source, or it is a bug.

Also thanks to **[Armin Ronacher](https://github.com/arminronacher)** and the
Rust community for the ecosystem — tokio, ratatui, reqwest, serde — that makes
a project like this buildable in a few weeks.

Any mistake in nini is ours alone, not Pi's. If Pi upstream ships something
you need urgently, please file an
[issue](https://github.com/jinxumi-oss/nini/issues/new) — the priority list
mirrors the most-asked-for upstream features.

### Keeping Pi's original flavor

What that means in practice, and nothing more:

- **Its own `~/.nini/agent/`, Pi-compatible formats.** Your skills,
  `settings.json` and `models.json` are read as they are once they sit in
  nini's directory, and nini reads and writes the
  same session JSONL v4 — the whole real Pi session corpus is read
  with **0 lines dropped** (the conformance suite measures it, because
  before v0.10 nini dropped 48% of it).
- **The same 23 slash commands**, dispatched the same way. One of them
  (`/share`) will never do what Pi's does — Pi uploads the session to a
  secret GitHub gist, and nini has no account, no cloud and no
  phone-home. `/share` says exactly that and points at `/export`, which
  writes the session to a local file. The 5 nini-only commands are
  additions, not replacements.
- **No account, no cloud, no phone-home.** There is no login, no
  telemetry, no sync, no updater. The only network traffic is the
  model provider you configured, and `/login` only tells you which
  environment variable to set.
- **One executable.** No Node runtime, no package manager, no daemon —
  MIT, with no license riders.
- **The same hand-feel.** Pi's keybindings, its streaming rhythm, its
  command palette, its transcript: ratatui draws them, but they are
  Pi's.

## Why nini?

- **Single 6.7 MiB executable** (2.5 MB compressed) instead of a Node.js
  toolchain
- **No license riders** — pure MIT, unlike forks carrying OpenAI/Anthropic
  redistribution restrictions
- **2565 unit + integration tests**, including property-based SSE fuzz and
  end-to-end wire-format tests that drive a real HTTP server
- **Built-in tools you can extend** — bash, read, write, edit, grep, find
- **Streaming TUI** with slash-command autocomplete

## Features

| Area | What works |
|---|---|
| **Providers** | Anthropic, OpenAI (Chat + Responses), OpenAI-compatible (any `/v1/chat/completions`), fixture (offline test) |
| **Default model** | `MiniMax-M2.7-highspeed` — override with `--model` or `/model` |
| **Tools** | `bash` (process-tree kill, timeout, SIGTERM→SIGKILL), `read`, `write` (atomic), `edit` (exact-match), `grep` (regex + .gitignore), `find` (glob + .gitignore) |
| **TUI** | ratatui + crossterm, readline-style editing, kill ring, history recall, slash-command autocomplete dropdown, command palette (Ctrl+Shift+K), transcript search (Ctrl+F), external editor (Ctrl+G) |
| **Slash commands** | All 23 Pi builtin commands (`/model`, `/export`, `/new`, `/quit`, …), plus 5 nini-only ones (`/help`, `/status`, `/prompt`, `/debug`, `/editor`) |
| **Session** | JSONL v4 codec + legacy-v3 reader; reads `~/.nini/agent/skills/`, `settings.json`, `models.json` |
| **Compaction** | Deterministic local summary (LLM summarisation is a follow-up, not shipped); auto-triggers on context overflow |
| **Hooks (v0.7)** | Pi-compatible 5-method `AgentLoopHooks` trait: steering / followup / transform_context / convert_to_llm / should_stop_after_turn. Tool before/after lifecycle hooks. BashOperations + ReadOperations for mockable backends. |

## Why it is trustworthy

nini makes every Pi-behavior claim checkable rather than merely declared. The
proof lives in this repository and runs in CI:

- **One frozen Pi baseline, version-locked.** Pi v0.85.1 is pinned as a
  behavioral oracle (`references/pi-0.85.1/`, 422 files, each sha256-locked) and
the file-format spec (`references/spec-v0.85.1/`). The target version is
frozen in `references/TARGET.json` and locked by `scripts/pi-target-lock.py`;
re-anchoring to another version first requires a written delta plan.
- **The tool surface is verified, not asserted.**
  `crates/nini-tools/tests/tool_contract_parity.rs` compares each nini tool
  against Pi's runtime tool contract field by field — description, parameter
  names/types/descriptions, `required`, `promptSnippet`, `promptGuidelines` —
  and asserts every Pi tool is present except the explicitly documented
  `powershell` exclusion. It runs in CI.
- **Behavioral claims come from running real Pi, not from hand-written samples.**
  Parity fixtures are recorded from real Pi 0.85.1 sessions
  (`scripts/pi-session-record.sh`); the tool contract and truncation
  expectations are produced by executing Pi's own code
  (`scripts/pi-tool-dump.mjs`, `scripts/truncate-oracle.mjs`), and CI
  regenerates them and fails if they drift.
- **Every gate has a red path.** Invariants fail CI if a `fix` ships without
  its assertion; the target lock, keybindings parity and tool-contract parity
  each fail if they can't be satisfied. Nothing is left as an eyeballed
  statement.
- **Releases are identity-verified.** The release binary embeds its commit, build
  time and dirty flag, `scripts/build-release.sh` refuses to ship a binary whose
  identity cannot be resolved, and every release tarball ships a `.sha256`
sidecar (`release/nini-x86_64-unknown-linux-gnu.tar.xz.sha256`).
- **Dependencies are locked.** `Cargo.lock` is committed; `cargo fmt` and
  `clippy -D warnings` run in CI, and the suite is additionally run under the
  release profile, because tests cannot exercise the code a release binary would
  run (profile and `panic` strategy differ).

## Quick start

### Install

```bash
curl -fsSL https://raw.githubusercontent.com/jinxumi-oss/nini/main/install.sh | bash
```

The installer places `nini` (and an `nini` launcher for legacy-pi installs)
in `~/.local/bin`. Add it to your `PATH` if it isn't already.

### Provider configuration

`nini` talks to a real provider — there is no mock/fixture mode. If no
provider is configured (no `NINI_PROVIDER`, no `--provider`, no
`default_model` in `~/.nini/agent/settings.json`), every entry point
(`nini`, `nini -p`, `nini acp`) refuses to start with an actionable
error naming the three ways to configure one.

### Run with a real provider

```bash
export ANTHROPIC_API_KEY="sk-ant-..."
nini --provider anthropic -p "refactor the auth middleware"

# Or via env
export NINI_PROVIDER=openai
export OPENAI_API_KEY="sk-..."
nini -p "summarize this codebase"

# OpenAI-compatible (vLLM, OpenRouter, Together, etc.)
export NINI_PROVIDER=openai-compat
export OPENAI_BASE_URL="http://localhost:8000/v1"
export OPENAI_API_KEY="local"
nini -p "what does this function do?"
```

### Interactive TUI

```bash
nini
```

You get a four-pane terminal UI: status bar, transcript, prompt editor, key
hints. Type `/` to summon the slash-command autocomplete. Press
`Ctrl+C` to abort, `Ctrl+D` to quit.

## CLI commands

| Command | Purpose |
|---|---|
| `nini` | Launch interactive TUI (requires TTY) |
| `nini -p "<task>"` | Single-shot print mode |
| `nini info` | Show loaded skills, settings, and provider |
| `nini --provider <name>` | Use a specific provider (`anthropic`, `openai`, `openai-responses`, `openai-compat`) |
| `nini --model <id>` | Override the default model |
| `nini --tool-execution <mode>` | Run one batch of tool calls at a time (`sequential`) or all at once (`parallel`, the default) |
| `nini --help` / `--version` | Help / version |

## TUI keybindings

| Key | Action |
|---|---|
| `Enter` | Send input |
| `Shift+Enter` | Newline (multi-line input) |
| `Esc` | Abort running / clear input / dismiss popup |
| `Ctrl+C` | Abort current operation |
| `Ctrl+D` | Quit nini (double-tap within 3s) |
| `Ctrl+L` | Switch model |
| `Ctrl+F` | Open transcript search |
| `Ctrl+G` | Open current input in external editor ($VISUAL/$EDITOR) |
| `Ctrl+Shift+K` | Open command palette |
| `F1` | Toggle short / extended footer |
| `Ctrl+A` / `Ctrl+E` | Beginning / end of line |
| `Home` / `End` | Jump transcript to oldest / newest (Pi parity) |
| `Ctrl+K` | Kill to end of line |
| `Ctrl+U` | Clear input |
| `Ctrl+W` | Kill word backward |
| `Alt+D` / `Alt+Y` | Kill word forward / yank-pop |
| `Ctrl+Y` / `Ctrl+/` | Yank / **undo** |
| `Ctrl+T` | Cycle thinking level |
| `Ctrl+P` / `Ctrl+Shift+P` | Cycle model next / previous |
| `Ctrl+O` | Toggle collapsed tool output |
| `Ctrl+V` | Paste image from clipboard |
| `PageUp` / `PageDown` / `Shift+End` | Scroll transcript up / down / to the latest |
| `Ctrl+←` / `Ctrl+→` | Jump word left / right |
| `↑` / `↓` | Move the caret between lines; at the first/last line, recall prompt history |
| `Tab` | Accept selected completion |

## Slash commands

All 23 commands in Pi's `builtin.json` (v0.85.1) are recognized, plus five
nini-only additions — `/help`, `/status`, `/prompt`, `/debug`, `/editor` —
which are **extensions, not parity**, and are excluded from the parity claim.
The commands marked **stub** output a "not yet implemented" message instead
of taking real action. `/share` is not a stub: it is a deliberate refusal
(no cloud sharing here) with a pointer to `/export`.
A flag or command that nini does not implement is **refused with a reason
naming it** — never accepted and dropped.

| Command | Argument | Status |
|---|---|---|
| `/settings` | — | full (selector) |
| `/model` | `<provider/model>` | partial (sets state, **not** persisted to disk) |
| `/tree` | — | real (ASCII tree of the session) |
| `/thinking` | `<off\|minimal\|low\|medium\|high\|xhigh\|max>` | full (validates and **persists** to `settings.json`) |
| `/scoped-models` | `add` / `remove` / `clear` / `list` | full (a model cycle, persisted) |
| `/export` | `[path]` `--include-thinking` | full (writes HTML to `~/.nini/agent/exports/`) |
| `/import` | `<path>` | real |
| `/share` | — | refuses (no cloud sharing) and points at `/export` |
| `/copy` | — | full (clipboard; falls back to stdout) |
| `/name` | `<name>` | partial (in-memory only, not persisted) |
| `/session` | — | partial (reports the session id and file path) |
| `/changelog` | — | real |
| `/hotkeys` | — | full (**derived from the keymap at runtime**) |
| `/fork` | `[n]` / `at n` | real (writes a branch session file) |
| `/clone` | — | real (copies the session file) |
| `/trust` | — | full (persisted to the trust store) |
| `/login` | `<provider>` | lists providers + where to put the key |
| `/logout` | — | tells you what to unset (cannot mutate the parent shell) |
| `/new` | — | full (clears transcript) |
| `/compact` | — | real (session-layer compaction) |
| `/resume` | `[<n\|query>]` | real (interactive session picker) |
| `/reload` | — | full (re-reads `settings.json`; **skills need a new session** — the prompt is fixed for the life of a run) |
| `/quit` | — | full |

The five nini-only additions are **extensions, not parity** — they are not in
Pi's `builtin.json`, and they are not counted toward the 23:

| Command | Argument | Status |
|---|---|---|
| `/help` | — | real (lists every command) |
| `/status` | — | real (one-shot status block) |
| `/prompt` | `<name> [args]` | real (runs a prompt template) |
| `/debug` | — | full (toggles debug logging to a file) |
| `/editor` | — | real (opens `$EDITOR` on the input buffer) |

## Pi ecosystem compatibility

nini reads and writes the same file formats as Pi v0.85.1:

| What | Where |
|---|---|
| User-level settings | `~/.nini/agent/settings.json` |
| Project-level settings | `./.nini/settings.json` |
| User-level skills | `~/.nini/agent/skills/<name>/SKILL.md` |
| Project-level skills | `./.nini/skills/<name>/SKILL.md` |
| Models | `~/.nini/agent/models.json` (the project-level `./.nini/models.json` is **not** used to build a provider — see below) |
| Sessions | `~/.nini/agent/sessions/<project>/<timestamp>.jsonl` |
| Slash commands | the same 23 names (plus 5 nini-only ones); the argument hints differ — Pi declares a hint only for `model`, `thinking` and `login` |

The `retry` section of `settings.json` really takes effect: it decides how many
times a transient error is retried (`maxRetries`, default 3) and how long the
backoff waits before the first retry (`baseDelayMs`, default 2000 ms, doubling
with every attempt); Pi's camelCase spelling and nini's snake_case are both
read.

The `liveness` section of `settings.json` controls the time thresholds of the
liveness indicator: `provider_response_secs` (default 60, the upper bound on
waiting for the response headers — the request has been sent but the server
has not replied with headers yet; separate from the stream idle timeout),
`provider_stream_idle_secs` (default 120, how long the
provider stream may go without data before it counts as hung),
`no_progress_model_secs` (default 60, how long waiting for the model may go
without any activity before it counts as "no progress"), and
`no_progress_tool_secs` (default 180, the same threshold while waiting for a
tool; it must be greater than `provider_stream_idle_secs`).
Validation: `no_progress_tool_secs` must be at least 120 (bash's default
timeout), otherwise a normal `cargo test` gets misreported as "stuck"; any
threshold set to 0 is replaced by its default.

You can `nini -p` in one terminal and `pi` in another — both write the
same session JSONL.

## Known limitations (as of v1.0.0)

**Deliberate scope decisions** (owner-set, 2026-11-05) — these are *not* bugs
and are not waiting for a fix:

- **No syntax highlighting.** Code blocks render unstyled. Pi highlights them;
  nini does not. The blocker is not size (measured: syntect + fancy-regex is
  +0.63 MiB, onig +0.90 MiB) but the **scope→theme-slot mapping table**, and the
  fact that Pi's highlighter (`src/utils/syntax-highlight.ts`) is **not in the
  reference snapshot**, so line-by-line parity could not be verified from this
  repo. The nine `syntax*` theme slots are kept reserved because their names are
  Pi's own (`docs/plans/r9-syntax-highlighting.md` §4).
- **Extensions are out of parity scope.** Pi loads TypeScript extensions through
  `jiti`; `crates/nini-ext` is a `dlopen` cdylib with no shared execution model.
  Wiring it would not work, so it is kept documented as NOT WIRED rather than
  half-connected (`docs/GOALS.md` §4 R6/R11).
- **Mermaid blocks are a placeholder, not a diagram.** nini renders
  `◇ mermaid · <kind>` plus the source lines. Real diagrams need a layout engine;
  Pi gets one from an npm package whose Rust upstream is not available here.
  There is deliberately **no `markdown.mermaid` setting**: with only a
  placeholder, `final` and `streaming` would behave identically, and a setting
  that does nothing is worse than no setting (`docs/GOALS.md` §4 R12).

Verified against this binary, not carried over from an older README.
The project's goal and its current status live in
[`docs/GOALS.md`](docs/GOALS.md) — it is the authority on what nini is
trying to be; this section is the user-facing summary of it.

- **`/share` will never do a cloud share.** Pi's `/share` uploads the session
  to a secret GitHub gist — that needs an account and the network, and nini
  has neither by design (no account, no cloud, no phone-home). So nini's
  `/share` says so and points at **`/export <path>`**, which writes the
  session to a local HTML or JSONL file. The rest of the 23 Pi commands
  dispatch; `/tree`, `/fork` and `/settings` are real
- **The tool-execution mode is set per batch, not per tool.** `--tool-execution
  sequential` (or `tool_execution` in `settings.json` — `toolExecution` is
  accepted as an alias, the same way `maxIterations` is) makes a whole batch of
  tool calls run one at a time — the same batch-level switch Pi's SDK has
  (`config.toolExecution`). Pi's **per-tool** `executionMode` has no
  counterpart here: nini has no runtime extension system, so no tool can
  declare it (tracked as gap **B21**). The default is the same on both
  sides: neither Pi's built-in tools nor nini's declare it, so neither
  downgrades a batch
- **In sequential mode the tool events arrive in a different order than
  Pi's.** Pi emits an execution-start event per tool, so start and end
  interleave; nini only has the model stream's start event, so a whole
  batch's starts arrive before any result (tracked as gap **B20**)
- **An interrupted turn drops the tool results it already got.** Pi keeps
  the results of the tools that finished before the interrupt; nini drops
  them and sends one `[aborted]` result per unfinished call instead — a
  partial `tool_results` message would break the API contract with the
  next model call. This is deliberate, not an oversight
- Compaction uses a deterministic local summary, not an LLM-based one
- `--continue-session` / `--session-id` / `--fork` on the command line are
  refused with a pointer to the TUI command. **A conversation started in the
  TUI is written to disk**: it lives in
  `~/.nini/agent/sessions/<project>/<timestamp>_<suffix>.jsonl` (Pi's shape),
  the footer shows its session id, and `/resume` lists it. (Before v0.10.8 a
  conversation was lost on exit unless you ran `/new` first — gap **A5**.)
- No LLM-backed *branch* summary: `/fork` creates a real branch, but Pi's
  `navigateTree` (moving to another node inside one file, optionally
  summarising what was abandoned) is not implemented
- 37 provider implementations (9 native + 28 thin shells, 7 brands: `anthropic`, `openai` (incl.
  `openai-responses` / `openai-compat`), `google`, `deepseek`, `groq`, `mistral`,
  `cohere`) out of the 40 Pi 0.85.1 ships; configure the rest via `models.json`
- **Models declared in your `models.json` are now read** (Pi's spelling:
  `contextWindow`, `maxTokens`, `reasoning`), they appear in `/model` and in
  `--list-models`, and their context window is the one you wrote down.
  Their **price is not**: `models.json` states no rates, and nini does not
  invent any — a model with no known price shows no cost pill, which reads
  as "unknown", never as "free"
- **A project-level `models.json` never configures a provider.** Only the
  user-level `~/.nini/agent/models.json` may **build** one. The
  project-level file (`<cwd>/.nini/models.json`) is read for the model
  **catalogue** only: the models it declares do show up in `/model` and in
  `--list-models`, but its `providers` entries are **not adopted** — no
  base URL, no credential and no `!cmd` from it ever reaches a request.
  The reason is safety, not an oversight: a directory you merely cloned
  must not be able to hand nini a base URL and a credential — least of all
  a `!command` to run, since a provider's `apiKey` may be a shell command
  (`"apiKey": "!cmd"`), which nini executes exactly like Pi does. Pi
  0.85.1 has no project-level `models.json` at all.

  > 中文：项目级 `models.json` 的 provider 条目**不参与**（**不采用**）provider
  > 构造——这是安全边界，不是「还没做」。
- **URLs in the transcript are shown as plain text, not as clickable links.**
  Pi emits OSC 8 hyperlinks itself (it writes bytes to the terminal); nini
  draws through ratatui's cell buffer, which has no hyperlink support — and
  injecting the escape sequence there makes it *literal cell text*, so the
  terminal draws the URL as visible words and the row grows past the screen
  edge (the frame breaks). Tracked as gap **D3**.
- **The built-in tool set matches Pi 0.85.1's** — `read`, `write`, `edit`,
  `bash`, `grep`, `find`, `ls` — down to the tool descriptions, parameter
  schemas and prompt contributions, checked against a runtime dump of Pi's own
  tool definitions (`references/pi-0.85.1/tool-contracts.json`). The one
  exception is **`powershell`** (Windows-only in Pi), which nini does not ship;
  `bash` covers the same ground on POSIX.
- **A running `!cmd` streams, and `Esc` aborts it.** `!cmd` (like `!!cmd`) runs
  the shell **off the UI thread**: the transcript shows the output chunk by
  chunk as it arrives, the TUI keeps repainting while the command runs, and
  `Esc` kills the command's **whole process tree** (SIGTERM → SIGKILL). Pi
  streams the same way and lets `Esc` abort the run. Gap **B4a**, closed in
  v0.16.
- **A mermaid code block is rendered as an explicit placeholder, not as a
  diagram.** Pi's mermaid renderer (`src/ui/components/mermaid.ts`) is not in
  the reference snapshot, so its exact output is unverifiable, and nini has
  no mermaid layout engine (and adds no dependency for one). What nini does
  is say so: the block is titled `◇ mermaid · flowchart` (the diagram kind),
  states plainly that nothing was drawn, and keeps the source line by line —
  so nothing is ever lost. Turning it into a real diagram needs a layout
  engine and is tracked as gap **B22**.
- **Double-Escape opens the tree selector** (`settings.json`'s
  `double_escape_action`: `"tree"` or `"none"`). Pi's third option,
  `"fork"`, opens a *picker of previous user messages* — nini has no such
  picker, so it says so instead of opening the tree and pretending
- `/reload` re-reads the settings, the theme, the **keybindings** and the
  **model catalogue**. It cannot re-read the **skills**: nini's system
  prompt is fixed for the life of a session (Pi can, because it rebuilds
  the runtime). The command says so rather than claiming a reload
- No OAuth / device-flow auth — env API keys only
- No extension runtime. Removed from scope deliberately: it was specified
  as a Rust cdylib while Pi loads TypeScript, so the two have no common
  execution model. See `docs/plans/v0.10-pi-parity-refactor.md` §26
- Prompt templates and AGENTS.md / CLAUDE.md context files are refused with
  a reason rather than silently ignored
- **No syntax highlighting.** Pi colours fenced code blocks (`highlightCode`)
  and does the same inside the write tool's diff; nini renders code blocks
  with the base style only. The nine `syntax*` theme slots exist and are read
  by nothing — they are reserved, not implemented
- **Platform coverage: the current release ships prebuilt binaries for Linux
  x86_64 only** (no macOS / Windows / arm64 binaries are in the release yet);
  build another platform with the installer (`install.sh`) or from source with
  Rust 1.85+.

## Architecture

```
crates/
├── nini-core/   # Agent loop, provider trait, tool trait, session, skills,
│                 #   settings, compaction, message types
├── nini-ai/      # Anthropic + OpenAI + OpenAI-Responses + OpenAI-compat +
│                 #   SSE parser（fixture 仅作测试替身，不在用户面）
├── nini-tools/   # bash, read, write, edit, grep, find
├── nini-session/ # JSONL v4 codec + legacy-v3 bridge
├── nini-tui/     # keys + state + render + runtime + slash commands + autocomplete
├── nini-cli/     # `nini` binary entry point
├── nini-conformance/  # Pi parity oracles — no product code, only
│                 #   statements about Pi that can go red
└── nini-ext/     # empty. Kept in the workspace with a header saying why;
                  #   its route was disproved (see the plan, §26)
```

The dependency direction is `nini-cli` → `nini-tui` → `nini-core` →
nothing else. `nini-ai` and `nini-tools` plug into `nini-core` via traits,
so adding a new provider or tool is a single-file change.

## Development

### Build & test

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
```

The test suite includes property-based fuzz (`proptest`) for the SSE
parser, end-to-end CLI tests that spawn the compiled binary, TUI
integration suites using `ratatui::backend::TestBackend` for
frame-level snapshot assertions, and a `nini-conformance` crate that
holds **only** Pi-parity oracles — executable statements about Pi 0.85.1
that a change to nini can falsify.

The rule for conformance tests: fixtures come from real Pi output, never
from nini's own. A test that round-trips nini against itself cannot catch
a wire-format bug, because the bug is symmetric — that is how a
`stop_reason` / `stopReason` casing difference survived 950 green tests.

Every fix in this release was verified by re-injecting the defect and
confirming the specific test goes red.

### Adding a new provider

1. Create `crates/nini-ai/src/<provider>.rs`
2. Implement the `nini_core::Provider` trait (just `name()` and `stream()`)
3. Translate SSE events into `nini_core::StreamEvent`
4. Register it in `nini-cli/src/main.rs::build_provider`
5. Add tests in `crates/nini-ai/src/<provider>.rs`

### Adding a new tool

1. Create `crates/nini-tools/src/<tool>.rs`
2. Implement `nini_core::tool::Tool` (just `name()`, `spec()`, and `execute()`)
3. Register it in `nini-cli/src/main.rs::build_tools`
4. Add tests alongside the implementation

## Acknowledgments

See [Credits — this is Pi's project, we only rewrote it](#credits--this-is-pis-project-we-only-rewrote-it)
at the top of this file.

## License

MIT — see [LICENSE](LICENSE).

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for the
commit-message style, PR template, and the `good first issue` label.
For security issues, see [SECURITY.md](SECURITY.md).
