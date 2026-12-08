//! nini — Pi-compatible Rust coding agent (CLI entry point)
//!
//! Modes:
//! - `nini` launch interactive TUI (Phase 5)
//! - `nini -p "..."` single-shot print mode (no session)
//! - `nini demo [task]` scripted autonomous demo (no API key needed)
//! - `nini info` show loaded skills/settings

use anyhow::Result;
use clap::{Parser, Subcommand};
use nini_core::settings::load_settings;

pub mod startup_ui;

// v0.8.2: split from main.rs into focused submodules. The order of
// `mod` declarations matters because some types cross-reference
// (`provider_factory` uses `tool_registry`, `app` uses everything).
pub(crate) mod acp;
pub(crate) mod app;
pub(crate) mod demo;
pub(crate) mod info;
pub(crate) mod prompt_setup;
pub(crate) mod provider_factory;
pub(crate) mod subagent;
pub(crate) mod tool_registry;

#[cfg(test)]
mod planner_debug;
mod scout_debug;
mod workflow_cmd;
mod workflow_e2e;

/// What the build was made of: profile, source, dirt, and when.
///
/// Four facts, because each one has a way of being wrong that only shows
/// up later:
///
/// - **profile** — `release` and `debug` are not the same program. The
///   release profile sets `panic = "abort"`, so the three `catch_unwind`
///   guards in `nini-tui` (clipboard, render-cache lock, signal handler)
///   are inert in the binary we ship and active in the one the 1428 tests
///   run. Without the profile in this line, both binaries claim the same
///   commit and the difference is invisible.
/// - **commit** — which source, because `~/.local/bin/nini` is a symlink
///   into `target/` and used to sit eight fixes behind the tree.
/// - **`+dirty`** — a commit id otherwise reads as "exactly this".
/// - **time** — `target/release/nini` outlives its own build by days, and
///   this is the only line that says so.
///
/// All three git-derived values come from `build.rs`; an explicit
/// environment variable still wins, for vendored builds.
fn build_identity() -> String {
    let commit = option_env!("NINI_BUILD_COMMIT").unwrap_or("unknown");
    let when = option_env!("NINI_BUILD_TIME").unwrap_or("unknown");
    let profile = option_env!("NINI_BUILD_PROFILE").unwrap_or("unknown");
    let dirty = option_env!("NINI_BUILD_DIRTY").unwrap_or("false");
    let suffix = if dirty == "true" { " +dirty" } else { "" };
    format!("{commit}{suffix} ({when}) [{profile}]")
}

/// What `nini --version` prints.
///
/// Pi's is `pi-coding-agent 0.84.2` — package name and version, nothing
/// more, and it ships from npm so there is no build to identify. nini is
/// built from a checkout and can go stale, so it says more.
///
/// Leaks one short string, once, when clap builds its command. `--version`
/// is the only caller.
fn version_line() -> &'static str {
    Box::leak(
        // No leading "nini": clap prints the program name itself, and the
        // first version of this line read `nini nini 0.9.1`. The profile
        // rides in `build_identity`, once, at the end — so the two
        // binaries differ in exactly one place rather than two.
        format!("{} - {}", env!("CARGO_PKG_VERSION"), build_identity()).into_boxed_str(),
    )
}

#[derive(Parser, Debug)]
#[command(
    name = "nini",
    about = "Pi-compatible Rust coding agent",
    version = version_line()
)]
struct Args {
    #[command(subcommand)]
    cmd: Option<Cmd>,

    /// Single-shot print mode (no session persistence).
    #[arg(short = 'p', long = "print")]
    print: Option<String>,

    /// Provider name (`fixture | anthropic | openai | openai-responses | openai-compat | xfyun-maas | local-vision`).
    ///
    /// `fixture`（脚本模拟的 mock）是**显式 opt-in**：只有用户点名要它
    /// （`--provider fixture` 或 `NINI_PROVIDER=fixture`）才生效。留空时
    /// nini 从 settings 文件（`~/.nini/agent/settings.json` 的
    /// `default_model` 或 `provider`）解析真实 provider；解析不到就**明确
    /// 报错**并给出配置指引，绝不静默跑 mock。
    #[arg(long, env = "NINI_PROVIDER", default_value = "")]
    provider: String,

    /// Model identifier.
    ///
    /// v0.9.0: was `test-model`, a placeholder that only makes sense
    /// for the fixture provider — so `nini --provider openai-compat`
    /// without `--model` sent a model id no server has heard of and got
    /// a 404. The default is now a real model:
    /// `MiniMax-M2.7-highspeed`.
    ///
    /// `NINI_MODEL` mirrors `NINI_PROVIDER`: the provider is chosen by
    /// the environment when the flag is absent, and so is the model.
    /// Without it there was no way to make a bare `nini` talk to a
    /// user's own provider — the flag default always won over the
    /// settings file, and the environment was the only layer left.
    #[arg(long, env = "NINI_MODEL", default_value = DEFAULT_MODEL)]
    model: String,

    /// Comma-separated secondary API key(s) for automatic fallback.
    /// When the primary provider returns a transient error (HTTP 5xx,
    /// 429, network), the request is retried against the next key.
    ///
    /// Honored by `anthropic`, by the built-in `openai` / `openai-compat` /
    /// `openai-responses` / `google` / `deepseek` / `groq` / `mistral` /
    /// `cohere`, by the thin shells, and by every provider a `models.json`
    /// declares — `openai-completions`, `anthropic-messages`,
    /// `openai-responses`, whatever dialect it speaks.
    #[arg(long, env = "NINI_FALLBACK_KEYS", value_delimiter = ',')]
    fallback_keys: Vec<String>,

    /// Comma-separated base URLs aligned with `--fallback-keys`. Empty
    /// entries reuse the primary provider's base URL.
    ///
    /// Only the providers that **have** a base URL layer take these: the
    /// built-in `openai` / `openai-compat` / `google` / `deepseek` /
    /// `groq` / `mistral` / `cohere` (their `*_BASE_URL`), the thin shells
    /// (their `{ID}_BASE_URL`) and the providers a `models.json` declares
    /// (their `baseUrl`). The built-in `openai-responses` has **no** base
    /// URL layer — it reads no `*_BASE_URL` at all and always talks to
    /// its built-in host — so for it only the credentials rotate.
    #[arg(long, env = "NINI_FALLBACK_BASE_URLS", value_delimiter = ',')]
    fallback_base_urls: Vec<String>,

    /// Continue the most recent session. Finds the latest .jsonl file in
    /// ~/.nini/agent/sessions/<cwd>/ and loads it.
    #[arg(long, conflicts_with = "session_id")]
    continue_session: bool,

    /// Resume a specific session by filename (not full path).
    /// Example: `--session 20250915-143022-abc123.jsonl`
    #[arg(long, value_name = "SESSION_FILE")]
    session_id: Option<String>,

    /// Skip session persistence (ephemeral).
    #[arg(long)]
    no_session: bool,

    /// Set the session display name.
    #[arg(short = 'n', long)]
    name: Option<String>,

    /// Fork a specific session file (creates a new branch from a past point).
    #[arg(long, value_name = "SESSION_FILE")]
    fork: Option<String>,

    /// Override the directory used for session storage.
    #[arg(long)]
    session_dir: Option<String>,

    /// API key (overrides env vars).
    #[arg(long)]
    api_key: Option<String>,

    /// Override the system prompt.
    #[arg(long)]
    system_prompt: Option<String>,

    /// Append text (or file contents with @ prefix) to the system prompt.
    /// Can be used multiple times.
    #[arg(long, value_delimiter = '\n')]
    append_system_prompt: Vec<String>,

    /// Thinking level: off, minimal, low, medium, high, xhigh, max.
    #[arg(long)]
    thinking: Option<String>,

    /// TUI mode: regular or fullscreen.
    #[arg(long, value_parser = ["regular", "fullscreen"])]
    pub tui_mode: Option<String>,

    /// List available models (optionally filter by search term).
    #[arg(long, num_args = 0..=1, default_missing_value = "")]
    list_models: Option<String>,

    /// Comma-separated allowlist of tool names to enable.
    #[arg(short = 't', long, value_delimiter = ',')]
    tools: Vec<String>,

    /// Comma-separated denylist of tool names to disable.
    #[arg(long, value_delimiter = ',')]
    exclude_tools: Vec<String>,

    /// Disable all tools by default.
    #[arg(long)]
    no_tools: bool,

    /// Disable built-in tools (keep extension/custom tools enabled).
    #[arg(long)]
    no_builtin_tools: bool,

    /// Project trust: `--approve` trusts this run's directory for project
    /// AGENTS.md files.
    #[arg(short = 'a', long)]
    approve: bool,

    /// Disable network calls (force offline mode).
    #[arg(long)]
    offline: bool,

    /// Verbose startup (overrides quietStartup setting).
    #[arg(long)]
    verbose: bool,

    /// Turn cap for one agent run. 0 = no cap (default, Pi semantics).
    ///
    /// v0.11.4: nini used to stop at 50 turns and truncate long tasks
    /// before they delivered. The default is now uncapped; this flag is
    /// how a ceiling is put back.
    #[arg(long, value_name = "N")]
    max_iterations: Option<usize>,

    /// Ceiling on tool calls running at once. 0 = no ceiling (default).
    ///
    /// v0.14: Pi 0.85.1 runs a turn's tool calls all at once, so the
    /// default is no ceiling. This flag is how a ceiling is put back —
    /// nini's own knob, Pi has no counterpart.
    #[arg(long, value_name = "N")]
    max_parallel_tools: Option<usize>,

    /// Execution mode for one turn's tool calls: `parallel` or `sequential`.
    ///
    /// v0.15: `sequential` runs a turn's tool calls one at a time.
    /// The default is `parallel`, which is how a turn runs when nobody
    /// says otherwise.
    ///
    /// nini's own knob: Pi 0.85.1's CLI has no such flag. The same
    /// switch exists in Pi's SDK, under the name `toolExecution`.
    #[arg(long, value_name = "MODE", value_parser = validate_tool_execution)]
    tool_execution: Option<String>,

    /// Not supported. nini renders the export from the TUI's transcript,
    /// which takes no path; `/export` always writes to the exports
    /// directory (see `--help` output of `/export`).
    #[arg(long)]
    export: Option<String>,

    /// Load a skill file or directory (can be used multiple times).
    /// Overrides automatic skill discovery.
    #[arg(long, value_delimiter = ',')]
    skill: Vec<String>,

    /// Disable skill discovery.
    #[arg(long)]
    no_skills: bool,

    /// Load a prompt template file or directory.
    #[arg(long)]
    prompt_template: Option<String>,

    /// Disable prompt template discovery.
    #[arg(long)]
    no_prompt_templates: bool,

    /// Load a theme file or directory.
    #[arg(long)]
    theme_file: Option<String>,

    /// Set the theme by name (must match a loaded theme).
    #[arg(long, value_name = "NAME")]
    use_theme: Option<String>,

    /// Disable theme discovery.
    #[arg(long)]
    no_themes: bool,

    /// Load an extension (path or name) (can be used multiple times).
    #[arg(long, value_delimiter = ',')]
    extension: Vec<String>,

    /// Disable extension discovery.
    #[arg(long)]
    no_extensions: bool,

    /// Disable AGENTS.md context files (global rules).
    #[arg(long)]
    no_context_files: bool,

    /// Additional global-rule file(s) to inject, beyond the discovered
    /// AGENTS.md files. May be repeated.
    #[arg(long, value_delimiter = ',')]
    context_file: Vec<String>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Run an autonomous demo task (no API key needed).
    Demo { task: Option<String> },
    /// Show loaded skills and settings.
    Info,
    /// Serve the Agent Client Protocol on stdio (Orca's chat surface).
    Acp,
    /// 非交互执行六岗工作流（scout → planner → gate → worker → verifier → 交付）。
    Workflow {
        /// 任务 id（产物子目录名）。
        task: Option<String>,
        /// 需求原文（必填）。
        #[arg(long, value_name = "TEXT")]
        requirement: Option<String>,
        /// 工作目录（默认系统临时目录 /nini-workflow）。
        #[arg(long, value_name = "DIR")]
        work_dir: Option<String>,
        /// 档位：minimal/standard/full（默认 standard）。
        #[arg(long, value_name = "TIER")]
        tier: Option<String>,
    },
}

/// Built-in model catalog for `nini --list-models` (fallback when
/// models.json is missing).
#[allow(dead_code)]
/// v0.9.0: default model.
///
/// Was `test-model` — a placeholder that only means anything to the
/// `fixture` provider, so `nini --provider openai-compat` without an
/// explicit `--model` sent a model id no server has ever heard of and
/// came back 404.
///
/// v0.10.9: `MiniMax-M2.7-highspeed`. It is a real, fast model — and,
/// more to the point, it is the model the operator's `models.json`
/// declares (under the gateway provider that serves it), so the default
/// is a model that actually exists on the other side of the connection
/// instead of one nini has to hope for.
///
/// The id is sent to the provider as-is: nini does not qualify it with a
/// provider prefix, because the provider is chosen separately
/// (`--provider` / `NINI_PROVIDER`) and a prefix would make the id a
/// *different* id to every server that is not the one it was written for.
///
/// Override with `--model` or `/model`.
pub const DEFAULT_MODEL: &str = "MiniMax-M2.7-highspeed";

/// The built-in model catalogue for `nini --list-models` is **gone**.
///
/// It was dead code with a promise attached: the comment said it was the
/// fallback for `--list-models`, and nothing read it. The shipped catalog
/// (`nini-core`) is the real catalogue; the user's `models.json` adds to
/// it. Keeping a second, hand-written list of models next to the
/// generated one is how two answers to one question get written down —
/// so `--list-models` now prints what the installation can actually
/// reach, and only that.
///
/// The `AppConfig` for this invocation, assembled from the parsed flags.
///
/// v0.14: this function exists because the wiring it holds was untested
/// **end to end**. `--max-parallel-tools` was parsed, advertised in
/// `--help`, and could be dropped between `Args` and `AppConfig` without a
/// single test turning red — a contract test checked that the flag was
/// *accepted* (exit code 0), and nothing checked that the *value* went
/// anywhere. "Accepted" and "applied" are different properties, and only
/// the first one was pinned.
///
/// The execution modes `--tool-execution` accepts.
///
/// One table, so the flag's *validation* and the flag's *meaning* cannot
/// drift apart: a value the parser accepts is a value the run honours,
/// and a value the parser refuses never reaches the run at all.
const TOOL_EXECUTION_MODES: [(&str, nini_core::tool::ToolExecutionMode); 2] = [
    ("parallel", nini_core::tool::ToolExecutionMode::Parallel),
    ("sequential", nini_core::tool::ToolExecutionMode::Sequential),
];

/// The mode a `--tool-execution` value means.
fn tool_execution_mode(raw: &str) -> Option<nini_core::tool::ToolExecutionMode> {
    TOOL_EXECUTION_MODES
        .iter()
        .find(|(name, _)| *name == raw)
        .map(|(_, mode)| *mode)
}

/// clap's value check for `--tool-execution`.
///
/// The error names the legal values, the way `--max-iterations`'s own
/// error names what it wanted: a user who typed `sequential` and got
/// "invalid value" learns nothing, and a user who typed `seqential`
/// learns nothing either unless the two spellings are named.
fn validate_tool_execution(raw: &str) -> Result<String, String> {
    if tool_execution_mode(raw).is_some() {
        Ok(raw.to_string())
    } else {
        Err(format!(
            "expected one of {}",
            TOOL_EXECUTION_MODES
                .iter()
                .map(|(name, _)| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

/// The provider and the model the ACP surface talks to.
///
/// The CLI's `--provider` is **unset** when the user did not choose one —
/// it is never a placeholder that silently runs a mock: `fixture` is
/// opt-in, requested only by naming it. `--model` defaults to
/// `MiniMax-M2.7-highspeed` (a model only the operator's gateway serves).
/// An ACP session has to do real work, so an unset provider is resolved
/// from the settings file, and one that resolves to nothing refuses to
/// start (see `app::resolve_startup_backend` and the unconfigured error it
/// feeds).
///
/// The rule itself lives in `app::resolve_startup_backend` — shared with the
/// TUI startup, so one rule, one place, and the ACP path cannot drift from
/// the TUI. What only exists here is the ACP-side detail of which settings
/// file is read.
fn acp_backend(cli_provider: &str, cli_model: &str) -> (String, String) {
    let cwd = std::env::current_dir().unwrap_or_default();
    let settings = load_settings(&cwd);
    app::resolve_startup_backend(cli_provider, cli_model, &settings)
}

/// One function means one place where the flags become the config the run
/// actually uses, and a test that can reach that place.
fn app_config_from_args(args: &Args) -> app::AppConfig {
    // Start from the value every "flag not typed" case produces, then let
    // the flags that *were* typed overwrite it.
    let mut cfg = app::AppConfig::for_tool_selection();
    cfg.provider = args.provider.clone();
    cfg.model = args.model.clone();
    cfg.fallback_keys = args.fallback_keys.clone();
    cfg.fallback_base_urls = args.fallback_base_urls.clone();
    cfg.tools = args.tools.clone();
    cfg.exclude_tools = args.exclude_tools.clone();
    cfg.no_tools = args.no_tools;
    cfg.no_builtin_tools = args.no_builtin_tools;
    // v0.10: `--theme-file` and `--use-theme` are the same field.
    // Pi treats a theme value containing a slash as a path, so a file
    // argument and a name argument converge on one value. An explicit
    // file wins.
    cfg.use_theme = args.theme_file.clone().or_else(|| args.use_theme.clone());
    cfg.api_key = args.api_key.clone();
    cfg.no_skills = args.no_skills;
    cfg.system_prompt = args.system_prompt.clone();
    cfg.append_system_prompt =
        (!args.append_system_prompt.is_empty()).then(|| args.append_system_prompt.join("\n\n"));
    cfg.skill_paths = args.skill.iter().map(std::path::PathBuf::from).collect();
    cfg.no_context_files = args.no_context_files;
    cfg.context_file_paths = args
        .context_file
        .iter()
        .map(std::path::PathBuf::from)
        .collect();
    cfg.trusted = args.approve;
    cfg.thinking = args.thinking.clone();
    cfg.max_iterations = args.max_iterations;
    cfg.max_parallel_tools = args.max_parallel_tools;
    // v0.15: the flag's spelling has already been checked by clap, so
    // this lookup cannot fail for a value that got this far.
    cfg.tool_execution = args.tool_execution.as_deref().and_then(tool_execution_mode);
    cfg.verbose = args.verbose;
    cfg
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    // 存活指示器的阈值：进程启动时解析一次，之后 provider 层与 TUI 层
    // 都从 nini_core::liveness 这同一处读。
    //
    // cwd 用的是进程当前目录（与下面 `--list-models` 分支里读 models.json
    // 时用的是同一个来源），不引入第二套 cwd。
    {
        let cwd = std::env::current_dir().unwrap_or_default();
        let settings = nini_core::settings::load_settings(&cwd);
        nini_core::liveness::set_liveness_settings(settings.liveness_settings());
    }
    // 阈值配错了当场说清楚：**只有非 TUI 模式**走 stderr —— TUI 模式由
    // nini-tui 把同一份警告推进转录（见 nini-tui 的 AppState::with_settings），
    // 两边都打就是同一句话说两遍。
    //
    // 判据是「这一轮会不会开 TUI」：`--print` 与子命令都是一次性输出，
    // 没有转录可写；其余走 TUI。
    if args.print.is_some() || args.cmd.is_some() {
        for warning in nini_core::liveness::liveness_warnings() {
            eprintln!("nini: {warning}");
        }
    }
    // Built before the destructure below: the config is a view of the
    // parsed flags, so it has to be taken while `args` is still whole.
    let cli_cfg = app_config_from_args(&args);
    let Args {
        cmd,
        print,
        provider,
        model,
        fallback_keys,
        fallback_base_urls,
        continue_session,
        session_id,
        no_session,
        name,
        fork,
        session_dir,
        api_key,
        tui_mode,
        list_models,
        verbose,
        offline,
        export,
        prompt_template,
        no_prompt_templates,
        no_themes,
        extension,
        no_extensions,
        ..
    } = args;

    // v0.9.0 introduced the honest-refusal mechanism for flags nini does
    // not implement; v0.10 replaced the single blanket sentence with one
    // reason per flag.
    //
    // The blanket version said *"TUI session persistence is not implemented
    // yet"* about `--offline`, `--no-context-files` and `--theme-file`
    // among others — none of which has anything to do with sessions. A user
    // who typed `--theme-file x.json` and was told their session
    // persistence was unimplemented learns nothing except that the message
    // is not about their flag. Silence is worse than either; a wrong reason
    // is only slightly better than silence and no better than silence once
    // the user has learned to distrust it.
    //
    // Every refusal below states (a) what the flag would have done and
    // (b) what to do instead, or that the feature is not planned. Each is
    // a fact about this binary, not a guess.
    let mut refused: Vec<String> = Vec::new();
    let mut refuse = |flag: &str, why: String| refused.push(format!("{flag} — {why}"));

    // Session flags. These *do* belong to one gap: the CLI predates the
    // TUI's session layer, which exists now but is not wired to these.
    if continue_session {
        refuse(
            "--continue-session",
            "resume the previous session; use `nini --resume` inside the TUI".into(),
        );
    }
    if session_id.is_some() {
        refuse(
            "--session-id",
            "open one session by id; use `/resume` inside the TUI".into(),
        );
    }
    if no_session {
        // Harmless: sessions are always persisted, so this is the default.
        refuse(
            "--no-session",
            "already the default behaviour; nothing to do".into(),
        );
    }
    if name.is_some() {
        refuse(
            "--name",
            "name the session; use `/name` inside the TUI".into(),
        );
    }
    if fork.is_some() {
        refuse(
            "--fork",
            "fork the session; use `/fork` inside the TUI".into(),
        );
    }
    if session_dir.is_some() {
        refuse(
            "--session-dir",
            "choose where sessions are stored; set NINI_AGENT_DIR instead".into(),
        );
    }
    // `--export <path>` used to be destructured as `_` here: accepted,
    // advertised in `--help` as *"Export the session to HTML at this path
    // and exit"*, and dropped on the floor. Measured, not suspected:
    // `nini --export /tmp/x.html -p hello` exited 0, `/tmp/x.html` did not
    // exist, and the HTML landed in `~/.nini/agent/exports/` instead.
    //
    // The reason is structural, and worth stating rather than paraphrasing:
    // `cmd_export` renders `state.transcript_state.lines` and writes to
    // `paths::exports_dir()`. It never reads the path it was handed, so
    // there is nothing to forward the argument to. Exporting from rendered
    // UI state cannot honour a destination — or run headless at all.
    if export.is_some() {
        refuse(
            "--export",
            "export the transcript to a path you choose; `/export` inside the TUI \
             writes to the exports directory (set NINI_AGENT_DIR to move it)"
                .into(),
        );
    }
    // `--tui-mode` is a real Pi flag — `pi --help` lists
    // `--tui-mode <mode>  TUI mode: regular (default) or fullscreen` — and
    // nini advertised it without implementing it. Found by the coverage test
    // below, which asks a different question from the other tests here:
    // *is every advertised flag either used or refused?* rather than *did
    // anyone remember to list this one?*
    //
    // Note this is NOT `settings.fullscreenScrollbar`, which nini does
    // implement (`nini-tui/src/scrollbar.rs`); that is the scrollbar's mode
    // inside the regular layout, not a second layout.
    if tui_mode.is_some() {
        refuse(
            "--tui-mode",
            "choose Pi's fullscreen TUI layout; nini ships only the regular one \
             (the fullscreen scrollbar is a separate setting, and it is supported)"
                .into(),
        );
    }

    // Feature flags with no implementation behind them. Each says what is
    // actually missing, which is the thing a user could otherwise spend an
    // hour guessing at.
    if offline {
        refuse(
            "--offline",
            "no network calls. Every provider path makes them; use the `fixture` provider to run without a network".into(),
        );
    }
    if prompt_template.is_some() {
        refuse(
            "--prompt-template",
            "prompt templates are a Pi feature with no nini implementation".into(),
        );
    }
    if no_prompt_templates {
        refuse(
            "--no-prompt-templates",
            "there are no prompt templates to disable".into(),
        );
    }
    if no_themes {
        refuse(
            "--no-themes",
            "nini loads themes/<name>.json on demand but does not enumerate \
             them; pick one with --use-theme <name> instead"
                .into(),
        );
    }
    if !extension.is_empty() {
        refuse(
            "--extension",
            "the extension runtime was removed from scope: it was specified as a Rust cdylib and Pi loads TypeScript, so no amount of wiring would have connected them (docs/plans/v0.10 §26)".into(),
        );
    }
    if no_extensions {
        refuse(
            "--no-extensions",
            "no extensions are loaded, so there is nothing to disable".into(),
        );
    }

    if !refused.is_empty() {
        eprintln!("[nini] {} flag(s) accepted but not applied:", refused.len());
        for line in &refused {
            eprintln!("[nini]   {line}");
        }
    }

    // Once, before any entry point: a subscriber installed after the first
    // request cannot explain the request that failed.
    app::init_logging(verbose);

    match cmd {
        Some(Cmd::Demo { task }) => {
            let task = task.unwrap_or_else(|| "find TODOs and fix them".to_string());
            demo::run_demo(
                &task,
                &provider,
                &model,
                &fallback_keys,
                &fallback_base_urls,
                api_key.as_deref(),
                &cli_cfg,
            )
            .await
        }
        Some(Cmd::Info) => info::run_info().await,
        Some(Cmd::Acp) => {
            // The ACP surface talks to a real model, so the provider and the
            // model are resolved the way the TUI resolves them: the command
            // line first, then the settings file. `fixture` is opt-in — an
            // unresolved provider (nothing on the command line, nothing in
            // the settings) must not reach the ACP session as a silent
            // mock.
            let (acp_provider, acp_model) = acp_backend(&provider, &model);
            if acp_provider.is_empty() {
                return Err(app::unconfigured_provider_error());
            }
            acp::run_acp(&acp_provider, &acp_model, cli_cfg).await
        }
        Some(Cmd::Workflow {
            task,
            requirement,
            work_dir,
            tier,
        }) => {
            let req = requirement
                .as_deref()
                .expect("nini workflow 需要 --requirement <TEXT>");
            let wd = work_dir
                .as_deref()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("nini-workflow"));
            let tier = match tier.as_deref() {
                Some("minimal") => nini_core::workflow::WorkflowTier::Minimal,
                Some("full") => nini_core::workflow::WorkflowTier::Full,
                _ => nini_core::workflow::WorkflowTier::Standard,
            };
            Ok(workflow_cmd::run_workflow(
                task.as_deref().unwrap_or("wf-close-loop"),
                req,
                &wd,
                tier,
            )
            .await)
        }
        _ if list_models.is_some() => {
            // Build runtime from models.json or fall back to defaults.
            let cwd = std::env::current_dir().unwrap_or_default();
            let mj = nini_core::settings::load_models_json(&cwd);
            // v0.13: Pi warns about a `models.json` it could not use,
            // and so does nini — same heading, same sentences. Only the
            // **user-level** file is warned about: the project-level one
            // is a catalogue, and a provider in it is never composed.
            let (user_models, load_error) = nini_core::settings::load_user_models_json_reporting();
            let mut warnings = provider_factory::models_json_warnings(&user_models);
            // A file that could not be read or parsed is Pi's own error
            // (`model-config.js:226/233`), and it comes first: the
            // entries in it are not the problem, the file is.
            if let Some(load_error) = load_error {
                warnings.insert(0, load_error);
            }
            if !warnings.is_empty() {
                eprintln!(
                    "Warning: errors loading models.json:\n{}",
                    warnings.join("\n\n")
                );
            }
            // The shipped catalog carries the model metadata; `models.json`
            // is configuration and only overrides what it actually states.
            let mut runtime = nini_core::model_runtime::ModelRuntime::with_defaults();
            nini_core::model_runtime::merge_user_overrides(&mut runtime, &mj);
            // The models the user's `models.json` declares that the
            // shipped catalog does not have. They are models this
            // installation can reach, so a list of what can be reached
            // that omits them is not that list.
            for spec in nini_core::model_runtime::user_model_specs(&mj) {
                runtime.add(spec);
            }
            let filter = list_models.as_deref().unwrap_or("");
            for m in nini_core::model_runtime::resolve_pattern(&runtime, filter) {
                println!("{}", m.id);
            }
            Ok(())
        }
        None if print.is_some() => {
            demo::run_print(
                print.as_deref().unwrap(),
                &provider,
                &model,
                &fallback_keys,
                &fallback_base_urls,
                api_key.as_deref(),
                &cli_cfg,
            )
            .await
        }
        None => app::run_tui(cli_cfg).await,
    }
}

/// v0.14: the flag's **effect**, not just its existence.
///
/// `--max-parallel-tools` was parsed, advertised in `--help`, and could be
/// dropped on the way to `RunConfig` without a single test turning red: the
/// contract test checked that the flag was *accepted* (exit code 0), and the
/// unit test checked `AppConfig → RunConfig` with a hand-built `AppConfig`.
/// The hop in between — clap → `Args` → `AppConfig` — was untested, and it
/// is exactly the hop where a value goes to die.
///
/// These tests walk the whole way: the command line, through clap, into the
/// config, into the `RunConfig`, and — where it matters — into the
/// **measured** peak concurrency of a real run.
#[cfg(test)]
mod cli_wiring_tests {
    use super::*;
    use async_trait::async_trait;
    use futures_util::StreamExt;
    use nini_ai::fixture::{FixtureTurn, ProgrammedProvider};
    use nini_core::tool::{Tool, ToolContext, ToolError, ToolOutput, ToolRegistry, ToolSpec};
    use nini_core::{AgentMessage, Provider, RunConfig};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    /// How many tool calls the scripted turn asks for.
    const CALLS: usize = 8;

    /// The CLI's table of modes and the **settings file's** parser must
    /// accept the same words and mean the same thing.
    ///
    /// The comment above `TOOL_EXECUTION_MODES` says "one table, so the
    /// flag's validation and the flag's meaning cannot drift apart" — and
    /// that was true only of the flag. The *settings* key goes through
    /// serde (`#[serde(rename_all = "lowercase")]` on `ToolExecutionMode`),
    /// so the table and serde were two independent truths: a table entry
    /// spelled `"Parallel"` would be accepted by the flag and refused by
    /// the settings file, and nothing would notice.
    ///
    /// So: every name the table accepts must parse to the same mode
    /// through serde, and serde must not accept anything the table does
    /// not.
    #[test]
    fn the_cli_table_and_the_settings_parser_agree() {
        for (name, mode) in TOOL_EXECUTION_MODES.iter() {
            let parsed: nini_core::tool::ToolExecutionMode =
                serde_json::from_str(&format!("\"{name}\""))
                    .unwrap_or_else(|e| panic!("serde must accept the CLI's `{name}`: {e}"));
            assert_eq!(
                parsed, *mode,
                "the CLI's `{name}` and serde's reading of it must mean the same mode"
            );
        }
        // And the other direction: the two names the flag accepts are the
        // only ones the settings file accepts.
        for name in ["parallel", "sequential"] {
            assert!(
                TOOL_EXECUTION_MODES.iter().any(|(n, _)| *n == name),
                "the CLI must accept `{name}` too — the settings file does"
            );
        }
        for refused in ["Parallel", "SEQUENTIAL", "seq", ""] {
            assert!(
                tool_execution_mode(refused).is_none(),
                "the CLI must refuse `{refused}`"
            );
            assert!(
                serde_json::from_str::<nini_core::tool::ToolExecutionMode>(&format!(
                    "\"{refused}\""
                ))
                .is_err(),
                "serde must refuse `{refused}` too — otherwise the two parsers disagree"
            );
        }
    }

    /// A tool that reports how many of its own bodies were in flight at the
    /// same time. "All N calls finished" cannot tell "N ran at once" from
    /// "3 ran at once and 5 queued".
    struct ProbeTool {
        live: Arc<AtomicU32>,
        peak: Arc<AtomicU32>,
    }

    impl ProbeTool {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                live: Arc::new(AtomicU32::new(0)),
                peak: Arc::new(AtomicU32::new(0)),
            })
        }
    }

    #[async_trait]
    impl Tool for ProbeTool {
        fn name(&self) -> &'static str {
            "probe"
        }

        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "probe".to_string(),
                description: "Records peak concurrency (test only).".to_string(),
                input_schema: json!({"type": "object"}),
            }
        }

        async fn execute(&self, _args: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
            let now = self.live.fetch_add(1, Ordering::SeqCst) + 1;
            let mut peak = self.peak.load(Ordering::SeqCst);
            while now > peak {
                match self
                    .peak
                    .compare_exchange(peak, now, Ordering::SeqCst, Ordering::SeqCst)
                {
                    Ok(_) => break,
                    Err(actual) => peak = actual,
                }
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
            self.live.fetch_sub(1, Ordering::SeqCst);
            Ok(ToolOutput::ok("probe done".to_string()))
        }
    }

    /// Parse a command line the way the binary does.
    fn args_from(argv: &[&str]) -> Args {
        let mut full = vec!["nini"];
        full.extend_from_slice(argv);
        Args::try_parse_from(full).expect("these flags parse")
    }

    /// A provider whose first turn asks for `calls` tool calls.
    fn provider_with(calls: usize) -> Arc<dyn Provider> {
        let mut turn0: Vec<FixtureTurn> = Vec::with_capacity(calls + 1);
        for i in 0..calls {
            turn0.push(FixtureTurn::ToolCall {
                name: "probe".to_string(),
                args: json!({"label": format!("c{i}")}),
            });
        }
        turn0.push(FixtureTurn::Stop {
            stop_reason: "tool_use".to_string(),
            usage: nini_core::ProviderUsage::default(),
        });
        let turn1 = vec![FixtureTurn::Stop {
            stop_reason: "end_turn".to_string(),
            usage: nini_core::ProviderUsage::default(),
        }];
        Arc::new(ProgrammedProvider::from_turns(vec![turn0, turn1]))
    }

    /// The `RunConfig` the command line and the settings file produce,
    /// through the same assembly the binary uses.
    fn run_config_for(argv: &[&str], settings: &nini_core::settings::Settings) -> RunConfig {
        let args = args_from(argv);
        let cfg = app_config_from_args(&args);
        let (run_cfg, _) = app::build_tui_run_config(
            settings,
            std::path::Path::new("/tmp"),
            &ToolRegistry::new(),
            &cfg,
        );
        run_cfg
    }

    /// Run one scripted turn and report the tool's own peak concurrency.
    async fn peak_with(run_cfg: RunConfig) -> u32 {
        let probe = ProbeTool::new();
        let peak = probe.peak.clone();
        let tools = ToolRegistry::new().register(probe as Arc<dyn Tool>);
        let mut agent = nini_core::Agent::new(provider_with(CALLS), tools, run_cfg);
        let mut stream = Box::pin(agent.run(AgentMessage::user("go")));
        while let Some(ev) = stream.next().await {
            let _ = ev.expect("agent stream error");
        }
        peak.load(Ordering::SeqCst)
    }

    /// v0.15: the mode the user typed has to arrive.
    ///
    /// Two hops, two assertions: clap parsed it, the config carries it.
    /// The value is a `ToolExecutionMode` by the time the config has it,
    /// so the flag cannot be "accepted but dropped" the way a value
    /// carried in a `String` could be.
    #[test]
    fn the_tool_execution_flag_reaches_the_app_config() {
        let args = args_from(&["--tool-execution", "sequential"]);
        assert_eq!(
            args.tool_execution.as_deref(),
            Some("sequential"),
            "clap did not keep the mode the user typed"
        );
        let cfg = app_config_from_args(&args);
        assert_eq!(
            cfg.tool_execution,
            Some(nini_core::tool::ToolExecutionMode::Sequential),
            "the mode did not survive `Args` → `AppConfig`"
        );

        let args = args_from(&["--tool-execution", "parallel"]);
        let cfg = app_config_from_args(&args);
        assert_eq!(
            cfg.tool_execution,
            Some(nini_core::tool::ToolExecutionMode::Parallel),
            "`--tool-execution parallel` did not survive `Args` → `AppConfig`"
        );
    }

    /// v0.15: no flag means no override — the settings file and then the
    /// default decide. A flag that defaulted to a value would make the
    /// settings file unreachable, and the settings file is the more
    /// persistent of the two.
    #[test]
    fn no_tool_execution_flag_means_no_override() {
        let args = args_from(&[]);
        assert_eq!(
            args.tool_execution, None,
            "clap invented a mode out of nothing"
        );
        let cfg = app_config_from_args(&args);
        assert_eq!(
            cfg.tool_execution, None,
            "the config invented a mode the command line did not give"
        );
    }

    /// v0.15: an unknown mode is refused at parse time, and the message
    /// names the flag and the legal values.
    ///
    /// A message that only says "invalid value" leaves the user with
    /// nothing to type next time.
    #[test]
    fn an_unknown_tool_execution_mode_is_refused_with_the_legal_values() {
        let err = Args::try_parse_from(["nini", "--tool-execution", "bogus"])
            .expect_err("an unknown mode must not parse");
        let message = err.to_string();
        assert!(
            message.contains("tool-execution"),
            "the error does not name the flag: {message}"
        );
        assert!(
            message.contains("parallel") && message.contains("sequential"),
            "the error does not name the legal values: {message}"
        );
    }

    /// v0.15: the mode has to arrive in the `RunConfig` too.
    #[test]
    fn the_tool_execution_flag_reaches_the_run_config() {
        let run_cfg = run_config_for(
            &["--tool-execution", "sequential"],
            &nini_core::settings::Settings::default(),
        );
        assert_eq!(
            run_cfg.tool_execution,
            nini_core::tool::ToolExecutionMode::Sequential,
            "the mode did not reach the `RunConfig`"
        );
    }

    /// v0.15: the settings file may set the mode, and the command line
    /// beats it.
    ///
    /// The command line was typed for this invocation; the file is the
    /// standing default. Same order as every other knob in nini.
    #[test]
    fn the_tool_execution_flag_beats_the_settings_file() {
        let mut settings = nini_core::settings::Settings::default();
        settings.tool_execution = Some(nini_core::tool::ToolExecutionMode::Sequential);

        let run_cfg = run_config_for(&["--tool-execution", "parallel"], &settings);
        assert_eq!(
            run_cfg.tool_execution,
            nini_core::tool::ToolExecutionMode::Parallel,
            "the flag did not beat the settings file"
        );

        let run_cfg = run_config_for(&[], &settings);
        assert_eq!(
            run_cfg.tool_execution,
            nini_core::tool::ToolExecutionMode::Sequential,
            "the settings file's mode was not applied"
        );
    }

    /// v0.15: the settings file alone must reach **both** assembly
    /// doors.
    ///
    /// The TUI and the `nini demo` / `nini -p` entry (the two share one
    /// `assemble_run_config`) are two doors into the same `RunConfig`. A
    /// mode that reaches one and dies in the other is a mode that
    /// behaves differently depending on how nini was started — the exact
    /// failure this repo already paid for once with the tool-concurrency
    /// ceiling.
    #[test]
    fn the_settings_file_reaches_both_assembly_doors() {
        let mut settings = nini_core::settings::Settings::default();
        settings.tool_execution = Some(nini_core::tool::ToolExecutionMode::Sequential);

        // The command line says nothing.
        let args = args_from(&[]);
        let cfg = app_config_from_args(&args);

        // Door 1: the TUI.
        let (tui_cfg, _) = app::build_tui_run_config(
            &settings,
            std::path::Path::new("/tmp"),
            &ToolRegistry::new(),
            &cfg,
        );
        assert_eq!(
            tui_cfg.tool_execution,
            nini_core::tool::ToolExecutionMode::Sequential,
            "the TUI door dropped the settings file's execution mode"
        );

        // Door 2: `nini demo` / `nini -p` — one shared assembly
        // function (`assemble_run_config`).
        assert_eq!(
            crate::demo::demo_run_config(&cfg, &settings, "test-model", String::new())
                .tool_execution,
            nini_core::tool::ToolExecutionMode::Sequential,
            "the `nini demo` door (shared `assemble_run_config`) dropped the settings file's execution mode"
        );

        assert_eq!(
            crate::demo::print_run_config(&cfg, &settings, "test-model", String::new())
                .tool_execution,
            nini_core::tool::ToolExecutionMode::Sequential,
            "the `nini -p` door (shared `assemble_run_config`) dropped the settings file's execution mode"
        );
    }

    /// v0.14: the value the user typed has to arrive.
    ///
    /// Three hops, three assertions: clap parsed it, the config carries it,
    /// the `RunConfig` carries it. The middle hop is the one that was
    /// missing — a value that clap parsed and the config then dropped
    /// passes every other test in the repository.
    #[test]
    fn the_max_parallel_tools_flag_reaches_the_run_config() {
        let args = args_from(&["--max-parallel-tools", "3"]);
        assert_eq!(
            args.max_parallel_tools,
            Some(3),
            "clap did not parse the flag's value"
        );
        let cfg = app_config_from_args(&args);
        assert_eq!(
            cfg.max_parallel_tools,
            Some(3),
            "the flag's value did not survive `Args` → `AppConfig`"
        );
        let settings = nini_core::settings::Settings::default();
        let (run_cfg, _) = app::build_tui_run_config(
            &settings,
            std::path::Path::new("/tmp"),
            &ToolRegistry::new(),
            &cfg,
        );
        assert_eq!(
            run_cfg.max_parallel_tools, 3,
            "the flag's value did not reach the `RunConfig`"
        );
    }

    /// v0.14: a ceiling of 3 must actually cap the concurrency at 3.
    ///
    /// Not "the number is 3 somewhere in the config" — the tool measures
    /// its own in-flight bodies, so this is the number of tool calls that
    /// really ran at the same time.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_max_parallel_tools_flag_really_caps_the_concurrency() {
        let run_cfg = run_config_for(
            &["--max-parallel-tools", "3"],
            &nini_core::settings::Settings::default(),
        );
        assert_eq!(run_cfg.max_parallel_tools, 3);
        let peak = peak_with(run_cfg).await;
        assert_eq!(
            peak, 3,
            "the ceiling of 3 did not hold — peak concurrency was {peak}"
        );
    }

    /// v0.14: `0` means "no ceiling", the same spelling `--max-iterations`
    /// uses. It must not be read as "a ceiling of zero" (nothing would run)
    /// nor as "unset" (the default is 0 anyway, but the point is that the
    /// flag is *applied*).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_max_parallel_tools_flag_zero_means_no_ceiling() {
        let run_cfg = run_config_for(
            &["--max-parallel-tools", "0"],
            &nini_core::settings::Settings::default(),
        );
        assert_eq!(run_cfg.max_parallel_tools, 0);
        let peak = peak_with(run_cfg).await;
        assert_eq!(
            peak, CALLS as u32,
            "0 must mean 'no ceiling' — all {CALLS} calls should run at once, \
             but peak concurrency was {peak}"
        );
    }

    /// v0.14: the two ceilings are independent (owner ruling: no coupling).
    /// A turn cap says nothing about how many tools one turn may run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_two_ceilings_do_not_interfere() {
        let run_cfg = run_config_for(
            &["--max-parallel-tools", "3", "--max-iterations", "5"],
            &nini_core::settings::Settings::default(),
        );
        assert_eq!(
            run_cfg.max_parallel_tools, 3,
            "--max-iterations changed the tool ceiling"
        );
        assert_eq!(run_cfg.max_iterations, 5);
        let peak = peak_with(run_cfg).await;
        assert_eq!(
            peak, 3,
            "--max-iterations changed the observed concurrency — peak was {peak}"
        );
    }

    /// v0.14: the settings file may say `0` explicitly, and that means
    /// "no ceiling" — it must not be read as "the key is absent" (which
    /// would fall back to the default) and it must not be confused with a
    /// missing value.
    #[test]
    fn a_settings_file_may_say_zero_explicitly() {
        let mut settings = nini_core::settings::Settings::default();
        settings.max_parallel_tools = Some(0);

        // No flag: the file speaks.
        let run_cfg = run_config_for(&[], &settings);
        assert_eq!(
            run_cfg.max_parallel_tools, 0,
            "an explicit `0` in the settings file was not applied"
        );

        // A flag still wins over the file.
        let run_cfg = run_config_for(&["--max-parallel-tools", "4"], &settings);
        assert_eq!(
            run_cfg.max_parallel_tools, 4,
            "the flag did not beat the settings file"
        );
    }

    /// v1.0.3: the `retry` block of `settings.json` has to reach the
    /// `RunConfig`.
    ///
    /// nini parsed the block (`nini_core::settings::RetrySettings`) and
    /// nobody ever handed it to the agent — the block was decoration.
    /// Pi reads it from the same place (`settings-manager.ts:882-886`).
    ///
    /// The keys nini's parser knows are `max_retries` / `base_delay_ms`
    /// (`nini_core::settings::RetrySettings`); Pi's camelCase spelling
    /// (`maxRetries` / `baseDelayMs`) is accepted as an **alias** — both
    /// spellings are read (the snake_case one is canonical).
    #[test]
    fn the_settings_file_retry_block_reaches_the_run_config() {
        let mut settings = nini_core::settings::Settings::default();
        settings.retry = Some(nini_core::settings::RetrySettings {
            max_retries: Some(5),
            base_delay_ms: Some(100),
        });

        let run_cfg = run_config_for(&[], &settings);
        assert_eq!(
            run_cfg.retry.max_retries, 5,
            "the settings file's `max_retries` did not reach the `RunConfig`"
        );
        assert_eq!(
            run_cfg.retry.base_delay_ms, 100,
            "the settings file's `base_delay_ms` did not reach the `RunConfig`"
        );
    }

    /// v1.0.3: no `retry` block means the defaults — Pi's
    /// (`maxRetries ?? 3`, `baseDelayMs ?? 2000`) and nini's.
    #[test]
    fn no_retry_block_in_the_settings_file_means_the_defaults() {
        let settings = nini_core::settings::Settings::default();
        assert!(settings.retry.is_none(), "the default must carry no block");

        let run_cfg = run_config_for(&[], &settings);
        assert_eq!(
            run_cfg.retry.max_retries,
            nini_core::agent::DEFAULT_MAX_RETRIES,
            "the default number of retries was not used"
        );
        assert_eq!(
            run_cfg.retry.base_delay_ms,
            nini_core::agent::DEFAULT_RETRY_BASE_MS,
            "the default retry delay was not used"
        );
    }

    /// v1.0.3: an *empty* block, and a half-filled one, fall back per
    /// field — a block that names only `max_retries` must not silently
    /// zero the delay.
    #[test]
    fn an_empty_or_half_filled_retry_block_falls_back_per_field() {
        let mut settings = nini_core::settings::Settings::default();
        settings.retry = Some(nini_core::settings::RetrySettings {
            max_retries: None,
            base_delay_ms: None,
        });

        let run_cfg = run_config_for(&[], &settings);
        assert_eq!(
            run_cfg.retry.max_retries,
            nini_core::agent::DEFAULT_MAX_RETRIES,
            "an empty `retry` block did not fall back to the default"
        );
        assert_eq!(
            run_cfg.retry.base_delay_ms,
            nini_core::agent::DEFAULT_RETRY_BASE_MS,
            "an empty `retry` block did not fall back to the default"
        );

        // Half filled: the named field is applied, the unnamed one falls
        // back — the two are independent.
        settings.retry = Some(nini_core::settings::RetrySettings {
            max_retries: Some(5),
            base_delay_ms: None,
        });
        let run_cfg = run_config_for(&[], &settings);
        assert_eq!(
            run_cfg.retry.max_retries, 5,
            "the named field was not applied"
        );
        assert_eq!(
            run_cfg.retry.base_delay_ms,
            nini_core::agent::DEFAULT_RETRY_BASE_MS,
            "the unnamed field did not fall back to the default"
        );
    }

    /// v1.0.3: the `retry` block has to reach **both** assembly
    /// doors — the same drift the tool-concurrency ceiling already paid
    /// for once (a limit in the TUI, nothing in `-p`).
    ///
    /// There are **two** assembly paths, not three: the TUI's own
    /// `build_tui_run_config`, and the `assemble_run_config` that
    /// `nini demo` (`demo_run_config`) and `nini -p`
    /// (`print_run_config`) share.
    #[test]
    fn the_settings_file_retry_block_reaches_both_assembly_doors() {
        let mut settings = nini_core::settings::Settings::default();
        settings.retry = Some(nini_core::settings::RetrySettings {
            max_retries: Some(5),
            base_delay_ms: Some(100),
        });

        let args = args_from(&[]);
        let cfg = app_config_from_args(&args);

        // Door 1: the TUI.
        let (tui_cfg, _) = app::build_tui_run_config(
            &settings,
            std::path::Path::new("/tmp"),
            &ToolRegistry::new(),
            &cfg,
        );
        assert_eq!(
            tui_cfg.retry.max_retries, 5,
            "the TUI door dropped the settings file's retry policy"
        );
        assert_eq!(
            tui_cfg.retry.base_delay_ms, 100,
            "the TUI door dropped the settings file's retry policy"
        );

        // Door 2: `nini demo` / `nini -p` — one shared assembly
        // function (`assemble_run_config`).
        let demo_cfg = crate::demo::demo_run_config(&cfg, &settings, "test-model", String::new());
        assert_eq!(
            demo_cfg.retry.max_retries, 5,
            "the `nini demo` door (shared `assemble_run_config`) dropped the settings file's retry policy"
        );
        assert_eq!(
            demo_cfg.retry.base_delay_ms, 100,
            "the `nini demo` door (shared `assemble_run_config`) dropped the settings file's retry policy"
        );

        let print_cfg = crate::demo::print_run_config(&cfg, &settings, "test-model", String::new());
        assert_eq!(
            print_cfg.retry.max_retries, 5,
            "the `nini -p` door (shared `assemble_run_config`) dropped the settings file's retry policy"
        );
        assert_eq!(
            print_cfg.retry.base_delay_ms, 100,
            "the `nini -p` door (shared `assemble_run_config`) dropped the settings file's retry policy"
        );
    }
}
