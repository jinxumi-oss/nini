//! v0.8.2: App factory + TUI bootstrap.
//!
//! The default `nini` (no subcommand) entry path. Owns:
//!   * first-run detection (`startup_ui::*`)
//!   * Settings loading + --use-theme override
//!   * Provider construction + fallback to ProgrammedProvider
//!   * Tool registry construction + CLI filtering
//!   * RunConfig assembly
//!   * AgentDriver closure (the `Arc::new(move |user_msg, sink, done| {...})`
//!     that the TUI runtime invokes on each user input)
//!
//! Extracted from `main.rs` because:
//!   1. It contains the largest single closure in the codebase (~220 LOC)
//!   2. It's the only entry with a runtime-effect (TUI vs. demo vs. -p)
//!   3. Future entry modes (e.g., REPL without TUI) can reuse most of this

//! invariant: 83a6871
use std::sync::Arc;

use std::io::IsTerminal;

use anyhow::Result;
use futures_util::StreamExt;
use nini_core::provider::Provider;
use nini_core::settings::load_settings;
use nini_core::skills::load_skills;
use nini_core::{Agent, AgentEvent, RunConfig};

use crate::startup_ui;
use crate::{prompt_setup, provider_factory, tool_registry};

/// Configuration for the TUI bootstrap. Holds the CLI args that
/// `main()` would have inlined before extraction.
pub(crate) struct AppConfig {
    pub provider: String,
    pub model: String,
    pub fallback_keys: Vec<String>,
    pub fallback_base_urls: Vec<String>,
    pub tools: Vec<String>,
    pub exclude_tools: Vec<String>,
    pub no_tools: bool,
    pub no_builtin_tools: bool,
    pub use_theme: Option<String>,
    /// v0.9.0: the `--api-key` flag. It was dropped in `main.rs`
    /// (`api_key: _`), which made the help text "API key (overrides env
    /// vars)" false — verified by hand: `--api-key wrong` succeeded when
    /// the env var was right, and `--api-key correct` failed with
    /// "OPENAI_API_KEY required" when it was not.
    pub api_key: Option<String>,
    /// v0.9.2 (P0-3 A-class): the `--no-skills` flag. It was also
    /// dropped in `main.rs` (`no_skills: _`), and `--help` advertises it
    /// as "Disable skill loading". Wired in the same change that started
    /// actually *injecting* skills, because a new always-on feature with
    /// no working opt-out is not shippable.
    pub no_skills: bool,
    /// v0.10 (P0-3 B-class): `--system-prompt`. Replaces the base prompt;
    /// skills and tool descriptions still land on top, as in Pi's
    /// `buildSystemPrompt` (`system-prompt.ts:46-68`).
    pub system_prompt: Option<String>,
    /// v0.10: `--append-system-prompt`. Added to whatever base is in force.
    pub append_system_prompt: Option<String>,
    /// v0.10: `--skill <paths>`. *Overrides* discovery, per its help text.
    pub skill_paths: Vec<std::path::PathBuf>,
    /// v0.10: `--thinking <level>`. Beats the settings file, as in Pi
    /// (`main.ts:487`: "Explicit --thinking still takes precedence").
    pub thinking: Option<String>,
    /// v0.11.4: `--max-iterations <N>`. Turn cap for one run; `None`
    /// means "take it from settings, else no cap".
    ///
    /// The cap used to be a hard-coded 50 that Pi 0.85.1 does not have,
    /// and it truncated long tasks before they delivered.
    pub max_iterations: Option<usize>,
    /// v0.14: `--max-parallel-tools <N>`. Ceiling on tool calls running
    /// at once; `None` means "take it from settings, else no ceiling".
    ///
    /// The default is no ceiling — Pi 0.85.1 runs a turn's tool calls all
    /// at once — and this flag is how a user puts one back. nini's own
    /// knob; Pi has no counterpart.
    pub max_parallel_tools: Option<usize>,
    /// v0.15: `--tool-execution <MODE>`. The batch-level tool execution
    /// mode; `None` means "take it from settings, else the default".
    ///
    /// The default is `parallel`, the way a turn's tool calls run when
    /// nobody says otherwise. `sequential` runs them one at a time.
    ///
    /// nini's own knob in the sense that Pi 0.85.1's CLI has no such
    /// flag — the same switch exists in Pi's **SDK**
    /// (`config.toolExecution`, decided in
    /// `references/pi-0.85.1/src/loop/agent-loop.ts:420`), and Pi's CLI
    /// never passes it.
    pub tool_execution: Option<nini_core::tool::ToolExecutionMode>,
    /// v0.10: `--verbose`. Consumed once by `init_logging` at the top of
    /// `main`, before any entry point runs; kept here so the flag that
    /// produced it and the config that carried it stay in one struct.
    #[allow(dead_code)]
    pub verbose: bool,
    /// v0.16: `--no-context-files`. Skips AGENTS.md global-rule loading.
    pub no_context_files: bool,
    /// v0.16: `--context-file <path>` (repeatable). Extra rule files to
    /// inject, appended after the discovered files.
    pub context_file_paths: Vec<std::path::PathBuf>,
    /// v0.16: was the project trusted for this run (`--approve`)? Gates
    /// project-level AGENTS.md files.
    pub trusted: bool,
}

impl AppConfig {
    /// The subset of the config that tool assembly actually reads.
    ///
    /// v0.10 (fix): `nini -p` and `nini demo` need a config to pass to
    /// `build_run_tools`, but not the model/prompt fields. Naming the
    /// ignored ones here keeps the struct's growth from turning every
    /// call site into a place where a tool flag can be forgotten.
    pub(crate) fn for_tool_selection() -> Self {
        Self {
            provider: String::new(),
            model: String::new(),
            fallback_keys: Vec::new(),
            fallback_base_urls: Vec::new(),
            tools: Vec::new(),
            exclude_tools: Vec::new(),
            no_tools: false,
            no_builtin_tools: false,
            use_theme: None,
            api_key: None,
            no_skills: false,
            system_prompt: None,
            append_system_prompt: None,
            skill_paths: Vec::new(),
            thinking: None,
            max_iterations: None,
            max_parallel_tools: None,
            tool_execution: None,
            verbose: false,
            no_context_files: false,
            context_file_paths: Vec::new(),
            trusted: false,
        }
    }

    /// The batch-level tool execution mode for this run.
    ///
    /// v0.15 (审查修正): this used to be written out **twice** — once in
    /// the TUI door (`build_tui_run_config`) and once in the
    /// `demo`/`-p` door (`demo::assemble_run_config`) — and the very same
    /// round wrote in its own comments that copying the wiring is how
    /// "the TUI has it, `-p` does not" happens. Two copies of one rule
    /// are two facts waiting to disagree.
    ///
    /// One function, one rule: **CLI > settings > default**, and the
    /// default is `parallel` — the way a turn runs when nobody declared
    /// anything about it.
    pub(crate) fn resolved_tool_execution(
        &self,
        settings: &nini_core::settings::Settings,
    ) -> nini_core::tool::ToolExecutionMode {
        self.tool_execution
            .or(settings.tool_execution)
            .unwrap_or(nini_core::tool::ToolExecutionMode::default())
    }
}

/// Build the `RunConfig` (model + system prompt) for a TUI session,
/// plus the number of skills the prompt actually carries.
///
/// v0.9.2 (P0-1): extracted from `run_tui` purely so it is unit-testable.
/// The system-prompt assembly used to be inlined into an `async fn` that
/// requires a TTY, so **no test could reach it** — which is exactly how
/// the skills block shipped passing `""` while the status bar advertised
/// "loaded N skills" to the user.
///
/// Returning the count alongside the config is deliberate: the status bar
/// renders "loaded N skills", so the number the user sees and the number
/// the model receives must come from the *same* `load_skills` call.
/// Deriving them separately leaves two chances to disagree — the exact bug
/// class this release exists to remove.
///
/// `no_skills` mirrors `--no-skills`.
/// v0.10 (fix): the tool set a run will actually use.
///
/// Two things happen here, in this order, and the order is the point:
///
/// 1. the CLI filters (`--tools`, `--exclude-tools`, `--no-tools`,
///    `--no-builtin-tools`) decide *which* tools exist;
/// 2. the project-trust gate wraps *those* — installed after, so it cannot
///    guard a tool the run will not use, and installed here rather than
///    inside `build_tools` so an extension that registers its own tool
///    cannot arrive ungated.
///
/// Extracted as a function so the sequence can be asserted. The gate was
/// missing from production entirely while every one of its own unit tests
/// passed; an assembly that lives inline in `run_tui` cannot be tested,
/// which is the same seam problem v0.9.2 (P0-1) had to solve for skills.
pub(crate) fn build_run_tools(
    cfg: &AppConfig,
    cwd: &std::path::Path,
) -> nini_core::tool::ToolRegistry {
    nini_core::trust_gate::apply_project_trust(
        tool_registry::filter_tools(
            tool_registry::build_tools(),
            &cfg.tools,
            &cfg.exclude_tools,
            cfg.no_tools,
            cfg.no_builtin_tools,
        ),
        cwd,
    )
}

/// Load the context files (global rules) for one run, applying the CLI
/// switches.
///
/// - `--no-context-files` skips discovery entirely.
/// - `--context-file <path>` appends extra rule files after the discovered
///   ones (same override semantics as `--skill`).
///
/// The project-level walk is gated by the trust decision: a project's
/// `AGENTS.md` is only loaded when the run was approved (`--approve`) or
/// the trust store already has this cwd at `Trusted`. The user-level
/// global rule (`~/.nini/agent/AGENTS.md`) is the user's own file for nini
/// and loads unconditionally — it is not a per-project trust decision.
///
/// Returns `(files to inject, diagnostics, read errors)`.
pub(crate) fn load_context_files_for_run(
    cwd: &std::path::Path,
    trusted: bool,
    cfg: &AppConfig,
) -> (
    Vec<nini_core::context_files::ContextFile>,
    Vec<String>,
    Vec<String>,
) {
    if cfg.no_context_files {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let mut result = nini_core::context_files::load_context_files(cwd);
    // Project-level files are a trust decision: without `--approve`, keep
    // them only when the trust store has this cwd at `Trusted`.
    if !trusted && !project_cwd_is_trusted(cwd) {
        let agent_dir = nini_core::paths::agent_dir();
        result.files.retain(|f| {
            f.path
                .parent()
                .is_some_and(|p| Some(p) == agent_dir.as_deref())
        });
    }
    // Explicit `--context-file` paths are always injected, whatever the
    // trust decision: the user named them on the command line.
    let mut diagnostics = Vec::new();
    for p in &cfg.context_file_paths {
        match std::fs::read_to_string(p) {
            Ok(content) => {
                result.files.push(nini_core::context_files::ContextFile {
                    path: p.clone(),
                    content,
                });
                diagnostics.push(format!("{} (explicit)", p.display()));
            }
            Err(e) => result.errors.push(format!("{}: {e}", p.display())),
        }
    }
    diagnostics.extend(
        result
            .files
            .iter()
            .map(|f| f.path.display().to_string())
            .collect::<Vec<_>>(),
    );
    (result.files, diagnostics, result.errors)
}

/// The trust store's decision for this cwd. A missing or malformed store
/// is not a grant: only an explicit `Trusted` level counts.
fn project_cwd_is_trusted(cwd: &std::path::Path) -> bool {
    let Some(store_path) = nini_core::project_trust::ProjectTrustStore::default_path() else {
        return false;
    };
    let Ok(store) = nini_core::project_trust::ProjectTrustStore::load(&store_path) else {
        return false;
    };
    matches!(
        store.get_for_cwd(cwd.to_string_lossy().as_ref()).level,
        nini_core::project_trust::TrustLevel::Trusted
    )
}

/// The startup diagnostics for the skills that were loaded.
///
/// Pi reports the resources it had to skip, and the ones it could not
/// load, in one block (`references/pi-0.85.1/src/ui/interactive-mode.ts:1589`,
/// `formatDiagnostics`). nini's skills loader used to drop the loser of a
/// name collision **silently**; the loader now reports it
/// (`nini_core::skills::SkillCollision`), and this function turns it into
/// the shape Pi prints.
///
/// The mapping lives on the CLI side because the dependency runs the
/// other way: `nini-core` must not depend on `nini-tui`.
pub(crate) fn startup_skill_diagnostics(
    skills: &nini_core::skills::LoadSkillsResult,
) -> Vec<nini_tui::tmux_setup::ResourceDiagnostic> {
    let mut out: Vec<nini_tui::tmux_setup::ResourceDiagnostic> = Vec::new();
    for c in &skills.collisions {
        out.push(nini_tui::tmux_setup::ResourceDiagnostic::Collision {
            kind: nini_tui::tmux_setup::ResourceKind::Skill,
            name: c.name.clone(),
            winner: c.winner.clone(),
            loser: c.loser.clone(),
        });
    }
    for e in &skills.errors {
        out.push(nini_tui::tmux_setup::ResourceDiagnostic::Load {
            kind: nini_tui::tmux_setup::ResourceKind::Skill,
            severity: nini_tui::tmux_setup::DiagnosticSeverity::Error,
            path: None,
            message: e.clone(),
        });
    }
    out
}

/// Print the startup diagnostics to stderr.
///
/// This runs **before** the TUI starts, so stderr is still the user's
/// terminal — Pi prints its startup diagnostics the same way. Nothing is
/// printed when there is nothing to say: an empty block is not a block.
pub(crate) fn report_startup_diagnostics(skills: &nini_core::skills::LoadSkillsResult) {
    let text = nini_tui::tmux_setup::format_diagnostics(&startup_skill_diagnostics(skills));
    if text.is_empty() {
        return;
    }
    // The header on a line of its own, and the block verbatim: the
    // block's first line is indented (`  "name" collision (skill):`), and
    // a `[nini] ` prefix in front of it would break that alignment.
    eprintln!("[nini] startup diagnostics:");
    eprintln!("{text}");
}

/// The `max_tokens` ceiling for the selected model, from the user's
/// `models.json` in Pi's spelling
/// (`models.json` → `providers[].models[].maxTokens`), falling back to
/// `RunConfig::new`'s default `8192` when the model declares none.
///
/// v0.16 (max_tokens): the request used to always carry `8192`, and a
/// model whose ceiling `models.json` states was capped at that number
/// even though Pi composes the request from the model definition
/// (`provider-composer.js:73`) — so a model whose real ceiling bites first
/// reached nini's overflow/compaction path on the wrong ceiling, and the
/// compact-and-retry it gets was not consistent with Pi. Aligning the
/// request's `max_tokens` with the model's own ceiling makes the mechanism
/// match Pi; `8192` stays the fallback for a model that declares none.
pub(crate) fn model_max_tokens(
    user_models: &nini_core::settings::ModelsJson,
    provider: &str,
    model: &str,
) -> Option<u32> {
    // The selected model is `provider/model` (the TUI and the single-shot
    // entries carry it qualified) or a bare model id — resolve to the
    // `provider/model` id `user_model_specs` keys its entries under, so a
    // bare id resolves against the matching provider.
    let full = if model.contains('/') {
        model.to_string()
    } else {
        format!("{provider}/{model}")
    };
    nini_core::model_runtime::user_model_specs(user_models)
        .into_iter()
        .find(|spec| spec.id == full)
        .map(|spec| spec.max_tokens)
}

pub(crate) fn build_tui_run_config(
    settings: &nini_core::settings::Settings,
    cwd: &std::path::Path,
    tools: &nini_core::tool::ToolRegistry,
    cfg: &AppConfig,
) -> (RunConfig, usize) {
    let cfg_model = if !cfg.model.is_empty() {
        cfg.model.clone()
    } else {
        prompt_setup::model_for_cfg(settings)
    };
    // v0.9.2 (P0-1): this used to be `let skills_prompt = "";`.
    let (skills_prompt, skills_in_prompt) = if cfg.no_skills {
        (String::new(), 0)
    } else if !cfg.skill_paths.is_empty() {
        // `--help`: "Overrides automatic skill discovery." A user naming one
        // directory gets that directory — appending it to the discovered set
        // would make the flag unable to narrow anything, which is the only
        // reason to reach for it.
        let skills = nini_core::skills::load_skills_from_paths(&cfg.skill_paths);
        // D1: the skills that lost a name collision, and the ones that
        // could not be loaded, are reported at startup — the same text
        // Pi's `formatDiagnostics` produces for the resources it loads.
        report_startup_diagnostics(&skills);
        let n = skills.skills.len();
        (
            nini_core::skills::format_skills_for_prompt(&skills.skills),
            n,
        )
    } else {
        let skills = load_skills(cwd);
        report_startup_diagnostics(&skills);
        let n = skills.skills.len();
        (
            nini_core::skills::format_skills_for_prompt(&skills.skills),
            n,
        )
    };
    // v0.16: global rules / context files. Same diagnostic style as the
    // skills above — the files that were loaded are reported at startup,
    // and the number the user sees is the number the prompt carries.
    let (context_files, _context_diagnostics, context_errors) =
        load_context_files_for_run(cwd, cfg.trusted, cfg);
    for err in &context_errors {
        eprintln!("[nini] context file: {err}");
    }
    // The request's `max_tokens` ceiling is the selected model's own
    // `maxTokens` from the user's `models.json`, not a hardcoded 8192
    // (Pi composes the request from the model definition).
    let user_models = nini_core::settings::load_user_models_json();
    let model_ceiling = model_max_tokens(&user_models, &cfg.provider, &cfg_model);

    let config = RunConfig {
        model: cfg_model.clone(),
        system: Some(prompt_setup::settings_to_system_prompt_with(
            settings,
            cwd,
            tools,
            &skills_prompt,
            &context_files,
            cfg.system_prompt.as_deref(),
            cfg.append_system_prompt.as_deref(),
        )),
        // v0.10 (R1f): hand the persisted thinking level to the provider.
        // `Request` had no field for it, so nothing was transmitted.
        //
        // The comment here used to claim `settings.thinking_level` "has
        // been written and read back since v0.8". It had not: `/thinking`
        // wrote `default_thinking_level`, this read `thinking_level`, and
        // nothing in production ever assigned the latter. Both spellings
        // are accepted, since Pi's own file uses `defaultThinkingLevel`.
        // `None` (unset / unparseable) leaves the field out of the body
        // entirely, which is what Pi does when `reasoning` is absent.
        // The command line beats the file: it was typed for this
        // invocation. Pi orders it the same way (`main.ts:487`).
        reasoning: cfg
            .thinking
            .as_deref()
            .and_then(|l| l.parse::<nini_core::provider::ThinkingLevel>().ok())
            .or_else(|| {
                settings
                    .default_thinking_level
                    .as_deref()
                    .or(settings.thinking_level.as_deref())
                    .and_then(|l| l.parse::<nini_core::provider::ThinkingLevel>().ok())
            }),
        // v0.11.4 (P0/Pi parity): the turn cap. The command line beats
        // the settings file (it was typed for this invocation), and the
        // fallback is "no cap" — Pi 0.85.1 has no turn limit, and nini's
        // old default of 50 truncated long tasks before they delivered.
        max_iterations: cfg
            .max_iterations
            .or(settings.max_iterations)
            .unwrap_or(nini_core::agent::MAX_TOOL_ITERATIONS),
        // v0.14: the same shape as the turn cap above — the command line
        // beats the settings file (it was typed for this invocation), and
        // the fallback is "no ceiling", which is what Pi 0.85.1 does.
        max_parallel_tools: cfg
            .max_parallel_tools
            .or(settings.max_parallel_tools)
            .unwrap_or(nini_core::agent::DEFAULT_MAX_PARALLEL_TOOLS),
        // v0.15: the batch-level tool execution mode. Same shape as the
        // turn cap above — the command line beats the settings file,
        // and the fallback is `parallel`, which is how both sides run
        // a turn nobody declared anything about. The rule itself lives
        // in `AppConfig::resolved_tool_execution`, shared with the
        // `demo`/`-p` door so the two cannot drift apart.
        tool_execution: cfg.resolved_tool_execution(settings),
        // v1.0.3: the retry policy the settings file declares. Pi reads it
        // from the same place (`settings-manager.ts:882-886`); nini parsed
        // `settings.json`'s `retry` block but never handed it to the agent,
        // so the block was decoration.
        retry: nini_core::agent::RetrySettings {
            max_retries: settings
                .retry
                .as_ref()
                .and_then(|r| r.max_retries)
                .unwrap_or(nini_core::agent::DEFAULT_MAX_RETRIES),
            base_delay_ms: settings
                .retry
                .as_ref()
                .and_then(|r| r.base_delay_ms)
                .unwrap_or(nini_core::agent::DEFAULT_RETRY_BASE_MS),
        },
        // v0.16 (max_tokens): the model's own ceiling from models.json
        // (see `model_max_tokens`). Falls back to `RunConfig::new`'s 8192
        // when the model declares none.
        max_tokens: Some(model_ceiling.unwrap_or(8192)),
        ..RunConfig::new(cfg_model)
    };
    (config, skills_in_prompt)
}

/// Construct an `App` from CLI config and launch the TUI.
///
/// Returns `Ok(())` on clean exit (Ctrl+C, Ctrl+D, /quit) or an
/// error if initialization fails (e.g., unknown provider).
/// Install logging.
///
/// v0.10: called once from `main` before any entry point runs. It used to
/// live inside `run_tui`, which meant `nini -p …` and `nini demo` — the
/// entry points CI uses — initialised no subscriber at all, so `--verbose`
/// produced nothing there. The same shape as the tool-policy gap: wired for
/// one entry point, invisible for the others.
pub(crate) fn init_logging(verbose: bool) {
    match nini_core::logging::log_path() {
        None => {
            if verbose {
                eprintln!(
                    "[nini] --verbose has nowhere to log: no agent directory \
                     (HOME and NINI_AGENT_DIR are both unset)"
                );
            }
        }
        Some(path) => {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let file = match std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                Ok(f) => f,
                Err(e) => {
                    if verbose {
                        eprintln!("[nini] cannot open {}: {e}", path.display());
                    }
                    return;
                }
            };
            // The subscriber is installed once, statically, at DEBUG.
            // `/debug` does not rebuild it — it gates whether the *call
            // sites* emit the fine-grained events at all
            // (`if logging::is_debug() { tracing::debug!(…) }`).
            //
            // The alternative, a dynamic `EnvFilter`/`filter_fn` driven by
            // the same flag, would put the switch in the filter rather than
            // at the emit site: the flag would then decide what is
            // recordable, which is a different claim from "the user asked
            // for more detail", and it would need the filter-reload
            // machinery threaded through every construction site.
            //
            // `MakeWriter` wants `&mut File`, hence the lock inside a
            // wrapper. A poisoned lock discards the line: logging must never
            // be the thing that fails.
            struct Sink(std::sync::Mutex<std::fs::File>);
            // `MakeWriter` is implemented for `Arc<W>` when `&W: Write`, so
            // the impl belongs on the reference, not the value.
            impl std::io::Write for &Sink {
                fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                    match self.0.lock() {
                        Ok(mut f) => f.write(buf),
                        Err(_) => Ok(buf.len()),
                    }
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    match self.0.lock() {
                        Ok(mut f) => f.flush(),
                        Err(_) => Ok(()),
                    }
                }
            }
            let _ = tracing_subscriber::fmt()
                .with_writer(std::sync::Arc::new(Sink(std::sync::Mutex::new(file))))
                .with_ansi(false)
                .with_max_level(tracing::Level::DEBUG)
                .try_init();
            if verbose {
                nini_core::logging::set_debug(true);
                tracing::debug!("--verbose: logging to {}", path.display());
            }
        }
    }
}

/// Wait for an abort signal; never returns if there is none.
///
/// v0.11 (N5)：没有信号时必须**永远等下去**（而不是立刻返回），
/// 否则 `tokio::select!` 会在每一轮事件上无谓地醒一次。
async fn wait_signal(signal: Option<&nini_core::abort_signal::AbortSignal>) {
    match signal {
        Some(sig) => sig.wait().await,
        None => std::future::pending().await,
    }
}

/// provider 未配置时的统一报错——**可操作**，一次说清三种配法。
///
/// 各入口（TUI、`-p`、ACP、workflow）共用同一条文案：用户在任何入口遇到
/// 它，学到的都是同样三条出路。fixture（mock）不在其中——它是显式
/// opt-in，不是「缺配置」的兜底。
pub(crate) fn unconfigured_provider_error() -> anyhow::Error {
    anyhow::anyhow!(
        "nini: 未配置 provider。请设置 NINI_PROVIDER 环境变量、传 --provider <name>，\
        或在 ~/.nini/agent/settings.json 设 default_model（如 \"xfyun/spark-x2.6\"）。\
        fixture 模拟模式需显式 --provider fixture。"
    )
}

/// 启动后端解析 —— 「主力模型与 provider 从哪来」的**单一规则**。
///
/// ACP 路径（main.rs 的 `acp_backend`）与 TUI 启动共用本规则，避免同一条
/// 规则写两处、改一处忘另一处。settings 文件的 `default_model` 是
/// `provider/model`（nini 自己的 `/model` 就是这么写的），provider 是斜杠
/// 前的半边；模型半边按原样发上线路，单模型 provider 会拒绝带前缀的形式。
/// 显式 `--provider` / `--model`（或 `NINI_PROVIDER` / `NINI_MODEL`，clap 折进
/// 同一对字段）永远优先。
///
/// fixture（mock）是**显式 opt-in**：`cli_provider == "fixture"` 表示用户
/// 点名要模拟，保留 fixture；`cli_provider` 为空串表示**未指定**，从
/// settings 解析。解析后仍无 provider 时返回**空串**（unconfigured），由
/// 调用方判空报错——绝不静默兜底成 fixture。
pub(crate) fn resolve_startup_backend(
    cli_provider: &str,
    cli_model: &str,
    settings: &nini_core::settings::Settings,
) -> (String, String) {
    let chosen = settings
        .default_model
        .as_deref()
        .or(settings.model.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let (settings_provider, settings_model) = match chosen.as_deref() {
        Some(qualified) => match qualified.split_once('/') {
            Some((provider, model)) => (provider.to_string(), model.to_string()),
            None => (String::new(), qualified.to_string()),
        },
        None => (String::new(), String::new()),
    };

    let provider = if cli_provider.is_empty() {
        // 未指定：settings 决定。settings 也没有 → 空串（unconfigured），
        // 这是给调用方的明确信号，不是「悄悄用 fixture」。
        if !settings_provider.is_empty() {
            settings_provider
        } else if let Some(provider) = settings.provider.as_deref().filter(|p| !p.is_empty()) {
            provider.to_string()
        } else {
            String::new()
        }
    } else {
        // 显式请求。`fixture` 是 opt-in：点名要模拟就是真的要模拟，
        // 优先于 settings，而不是被当作「用户没选」而覆盖。
        cli_provider.to_string()
    };

    let model = if cli_model != crate::DEFAULT_MODEL {
        cli_model.to_string()
    } else if !settings_model.is_empty() {
        settings_model
    } else {
        cli_model.to_string()
    };

    (provider, model)
}

/// Build the provider, or fall back to the scripted fixture — and say
/// so.
///
/// The fallback exists so the TUI still starts (a user can still read
/// the screen, still use `/help`). What it must not do is *pretend*:
/// the error used to be discarded, and the status bar went on naming
/// the provider the user asked for while the app was talking to a
/// fixture with no scripted turns. The user's message went into the
/// transcript and nothing came back — no reply, no error, no way to
/// tell that the provider never started.
///
/// So the reason travels with the provider, and the TUI shows it.
///
/// v1.3: fixture 兜底是**显式 opt-in** —— 只有 `cfg.provider ==
/// "fixture"`（用户点名要模拟）时才成立。真实 provider 构建失败直接
/// 返回错误并带原始原因：拿空脚本 fixture 冒充「TUI 照常启动」，正是
/// 本版要消灭的静默 mock。
pub(crate) fn build_provider_or_fallback(
    cfg: &AppConfig,
    scripted_turns: Vec<Vec<nini_ai::fixture::FixtureTurn>>,
    user_models: &nini_core::settings::ModelsJson,
) -> Result<(Arc<dyn Provider>, Option<String>)> {
    match provider_factory::build_provider(
        &cfg.provider,
        scripted_turns,
        &cfg.fallback_keys,
        &cfg.fallback_base_urls,
        cfg.api_key.as_deref(),
        Some(user_models),
    ) {
        Ok(p) => Ok((p, None)),
        Err(e) => {
            // v0.13: a `models.json` that does not configure the
            // provider the user asked for is **not** papered over with a
            // fixture. The reason the user needs is the reason they are
            // missing, and a fixture would hide it behind a screen that
            // looks alive.
            if let Some(models_error) =
                e.downcast_ref::<provider_factory::ModelsJsonProviderError>()
            {
                // The sentence the user reads is Pi's; the **reason** is
                // nini's own, because the TUI is nini's own surface and
                // Pi has no equivalent. The CLI path deliberately does
                // not do this: there, nini's output has to match Pi's
                // word for word.
                if let Some(cause) = &models_error.cause {
                    return Err(anyhow::anyhow!(
                        "{}\n{}",
                        models_error.detail,
                        cause.message(&format!("API key for provider \"{}\"", cfg.provider))
                    ));
                }
                return Err(e);
            }
            // v1.3: fixture 兜底仅在**显式请求**（`cfg.provider ==
            // "fixture"`）时成立；真实 provider 构建失败 → 直接报错，
            // 原始原因随错误带出，绝不静默回落到空脚本 mock。
            if cfg.provider == "fixture" {
                let fallback = Arc::new(nini_ai::fixture::ProgrammedProvider::from_turns(
                    std::env::var("NINI_TUI_FIXTURE_TURNS")
                        .ok()
                        .and_then(|raw| provider_factory::parse_scripted_turns(&raw))
                        .unwrap_or_default(),
                )) as Arc<dyn Provider>;
                Ok((fallback, Some(e.to_string())))
            } else {
                Err(anyhow::anyhow!(
                    "nini: 无法启动 provider `{}`：{e}",
                    cfg.provider
                ))
            }
        }
    }
}

/// v0.10 (R1e) / v0.11 (A4): the hook implementation the product ships.
///
/// It lives at **module scope** (it used to be defined inside
/// `run_tui`) so that it can be unit-tested without standing up the
/// whole TUI bootstrap.
///
/// The sink is handed to the driver per run, so the hook reads the
/// current selection on each completed turn.
pub(crate) struct LiveConfigHooks {
    sink: nini_tui::runtime::AgentSink,
}

impl LiveConfigHooks {
    pub(crate) fn new(sink: nini_tui::runtime::AgentSink) -> Self {
        Self { sink }
    }
}

impl nini_core::agent_hooks::AgentLoopHooks for LiveConfigHooks {
    /// v0.10.1 (M1) / v0.11 (A4): hand the agent whatever the user typed
    /// while a turn was running.
    ///
    /// v0.10's R1 work built the consumer — `agent.rs` polls this at the
    /// top of every iteration and injects what it returns before the next
    /// model call (`agent-loop.ts#runAgentLoop`) — and never built a producer.
    /// `LiveConfigHooks` was the only hook implementation in the product
    /// and implemented only `prepare_next_turn`, so the poll always came
    /// back empty: a message submitted mid-run had nowhere to go.
    ///
    /// v0.11 (A4) splits that single queue into two (Pi:
    /// `agent-session.ts#_steeringMessages` / `agent-session.ts#_followUpMessages`).
    /// The **steer** queue is the one Enter feeds: the message is injected
    /// before the next model call of the *current* run. Pi:
    /// `interactive-mode.ts#setupEditorSubmitHandler` → `prompt(text,
    /// { streamingBehavior: "steer" })`.
    ///
    /// The drain itself lives in the TUI (`nini_tui::runtime::take_steer_messages`),
    /// because the delivery writes the **session** (the transcript already
    /// showed the message when it was queued) — the same write the rest of
    /// the runtime does.
    fn get_steering_messages(
        &self,
        _recent: &[nini_core::provider::Message],
    ) -> Vec<nini_core::provider::Message> {
        let shared = self.sink.state();
        let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
        nini_tui::runtime::take_steer_messages(&mut g)
    }

    /// v0.11 (A4): the **followUp** producer.
    ///
    /// `nini-core`'s `AgentLoopHooks` has had `get_followup_messages` since
    /// v0.7 (`crates/nini-core/src/agent_hooks.rs`), and `agent.rs` polls it
    /// when the agent is about to stop — but nini-cli **never implemented
    /// it**, so the poll always came back empty and nini had no followUp
    /// semantics at all: Alt+Enter queued a message that nobody ever ran.
    ///
    /// Pi: `interactive-mode.ts#handleFollowUp` → `prompt(text,
    /// { streamingBehavior: "followUp" })`; the loop takes it at wrap-up and
    /// **continues in the same run** (`agent-loop.ts#runAgentLoop`).
    /// `agent.rs`'s `max_follow_up_rounds` is the brake.
    fn get_followup_messages(
        &self,
        _all: &[nini_core::provider::Message],
    ) -> Vec<nini_core::provider::Message> {
        let shared = self.sink.state();
        let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
        nini_tui::runtime::take_followup_messages(&mut g)
    }

    fn prepare_next_turn(
        &self,
        _messages: &[nini_core::provider::Message],
    ) -> nini_core::agent_hooks::TurnUpdate {
        nini_core::agent_hooks::TurnUpdate {
            model: self.sink.current_model(),
        }
    }
}

pub(crate) async fn run_tui(mut cfg: AppConfig) -> Result<()> {
    use nini_tui::runtime::AgentDriver;

    // First run.
    //
    // This used to read `$HOME` itself and hand the *home* directory to
    // functions that wanted the agent directory, so it both ignored
    // `NINI_AGENT_DIR` and looked at the wrong level of the tree. It also
    // could not do anything: `needs_first_time_setup` returned `false` and
    // `init_agent_dir` returned `Ok(())`.
    let agent_dir = nini_core::paths::agent_dir();
    if startup_ui::needs_first_time_setup(agent_dir.as_deref()) {
        if let Some(dir) = agent_dir.as_deref() {
            if let Err(e) = startup_ui::init_agent_dir(dir) {
                eprintln!("[nini] first run: could not create {}: {e}", dir.display());
            }
        }
    }
    let overridden = std::env::var_os(nini_core::paths::ENV_AGENT_DIR).is_some();
    if let Some(notice) = startup_ui::first_run_notice(agent_dir.as_deref(), overridden) {
        eprintln!("[nini] {notice}");
    }

    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let mut settings = load_settings(&cwd);
    if let Some(t) = cfg.use_theme.as_deref() {
        settings.theme = Some(t.to_string());
    }

    // v1.2: 主力模型单一真源 —— `settings.default_model`。此前只有 ACP 路径
    // （`acp_backend`）读它，TUI 启动从不读：`/model` 切换会把模型写回这个字段
    // （见 nini-tui runtime.rs），启动却没人读，裸启回退到内置占位默认。现在两个
    // 入口共用 `resolve_startup_backend` 同一条规则：显式 `--provider`/`--model`
    // 优先，否则取 `default_model` 的 provider/model 两半。
    //
    // v1.3: 解析不到 provider（命令行没给、settings 也没有）时**报错退出**，
    // 绝不静默落入 fixture mock——fixture 是显式 opt-in，不是缺配置的兜底。
    let (resolved_provider, resolved_model) =
        resolve_startup_backend(&cfg.provider, &cfg.model, &settings);
    if resolved_provider.is_empty() {
        return Err(unconfigured_provider_error());
    }
    cfg.provider = resolved_provider;
    cfg.model = resolved_model;

    // v1.2: the no-TTY fallback goes **first**, before anything that can
    // exit the process on its own (provider build, role-provider build) —
    // see `no_tty_fallback`.
    no_tty_fallback(&cfg.provider);

    let scripted_turns = std::env::var("NINI_TUI_FIXTURE_TURNS")
        .ok()
        .and_then(|raw| provider_factory::parse_scripted_turns(&raw))
        .unwrap_or_default();

    // Provider — fall back to ProgrammedProvider on build error so the
    // TUI still has *something* to talk to.
    //
    // The error used to be dropped (`unwrap_or_else(|_| …)`), and that
    // made the TUI lie: the status bar said `(openai-compat)
    // MiniMax-M3.1-Flash-Preview` while the app was talking to a
    // fixture provider with no scripted turns. The user's message went
    // into the transcript and **nothing came back** — no reply, no
    // error, no way to tell that the provider never started. Measured
    // end to end: `nini` without `OPENAI_API_KEY` is exactly that
    // silence.
    //
    // So the error is kept, and the TUI says so: a notice in the
    // transcript, and a status bar that names the fallback.
    // v0.13: only the **user-level** `models.json` configures a
    // provider. The project-level file is a catalogue, not a
    // configuration.
    let user_models = nini_core::settings::load_user_models_json();
    let (shared_provider, provider_error): (Arc<dyn Provider>, Option<String>) =
        build_provider_or_fallback(&cfg, scripted_turns, &user_models)?;

    let shared_tools = build_run_tools(&cfg, &cwd);

    // v0.9.2 (P0-1): `build_tui_run_config` injects the skills block and
    // returns how many it advertised, so the status bar and the prompt
    // cannot disagree. This directory used to be read three times per
    // startup (v0.5 loaded once and threw the result away); now once.
    let (shared_cfg, skills_in_prompt) = build_tui_run_config(&settings, &cwd, &shared_tools, &cfg);

    // v1.1: `task` — the delegation tool. It is added **per run**, inside the
    // driver below, not here: the model a child must run is the one the user
    // has selected *now* (`/model` may have moved since startup), and only
    // the per-run `AgentSink` knows it. The same door serves the TUI and `-p`
    // (see `demo::run_print` / `acp::build_session`) — a capability that
    // exists in one entry and evaporates in another is the bug this file has
    // fixed twice before.
    let subagent_allowed = crate::subagent::allowed(&cfg);

    // v0.10 (R1e): a hook that re-syncs the live model into the loop.
    //
    // Pi does this from its session layer
    // (`agent-session.ts#_installAgentNextTurnRefresh-554`, `_installAgentNextTurnRefresh`): before
    // every provider request it re-reads `agent.state.model` and pushes it
    // into the loop via `prepareNextTurn`. That is the mechanism behind a
    // model change taking effect *mid-run*.
    //
    // nini needed the same bridge because `RunConfig` is cloned once at
    // `run()` entry: the TUI updated `model_state.model` and the status bar
    // showed the new model, while every request kept going to the old one.
    // v0.16: clone the provider + tools for the workflow context before the
    // `move` closure takes ownership of the originals.
    let workflow_provider = shared_provider.clone();
    // v0.17: workflow 工具集 = 内置八件套 + vision（调研/验收岗的感知通道）。
    // 视觉工具不进主循环工具集，其岗位边界在 build_role_agent 里结构性过滤。
    let workflow_tools = crate::tool_registry::build_workflow_tools(&cfg, &cwd);

    // v0.17: build per-role providers from the ROLE_CONFIGS table.
    let role_providers = build_role_providers(&user_models, &workflow_provider);

    let agent_driver: AgentDriver = Arc::new(move |user_msg, seed, sink, done| {
        let provider = shared_provider.clone();
        let mut tools = shared_tools.clone();
        let cfg = shared_cfg.clone();
        if subagent_allowed {
            let live: crate::subagent::ModelResolver = {
                let sink = sink.clone();
                Arc::new(move || sink.current_model())
            };
            crate::subagent::add_tool(&mut tools, provider.clone(), &cfg, Some(live));
        }
        // v0.10 (R1e): the hooks travel with the sink the runtime just
        // handed us, so the running loop can see model changes.
        let mut agent = Agent::with_hooks(
            provider,
            tools,
            cfg,
            std::sync::Arc::new(LiveConfigHooks::new(sink.clone())),
        );
        // v0.10 (R2a/A3): start from the session's live context rather than
        // from nothing. The Agent is built fresh per run, so without this
        // the model saw only the current turn while the session held the
        // whole conversation - and a compaction recorded there had no effect
        // on the next request.
        if !seed.is_empty() {
            agent.seed(seed);
        }

        // v0.10 (R2a/A3b): overflow compaction goes through the session.
        //
        // Without this the Agent compacted its own memory on overflow and
        // recorded nothing, so that was the one case where the model's
        // context changed with no trace on disk. The sink is the only
        // handle the driver gets per run, and it carries the session.
        agent.set_compaction_hook({
            let shared = sink.state();
            nini_core::CompactionHook::new(move |_messages| {
                let keep = {
                    let g = shared.lock().ok()?;
                    g.model_state.settings_snapshot.keep_recent_tokens
                };
                let mut g = shared.lock().ok()?;
                let report = g.session_compact(keep)?;
                let messages = g.session_context_messages();
                drop(g);
                Some(nini_core::CompactionResult {
                    summary: report.summary,
                    tokens_before: report.tokens_before,
                    tokens_after: 0,
                    messages,
                })
            })
        });
        tokio::spawn(async move {
            // v0.11 (N5)：这一轮的中止信号。
            //
            // 此前**没有人读它**：Esc 在 TUI 里 `notify_waiters()`，而驱动
            // 这一侧根本不看，于是「aborted」只是一个状态字符串，模型继续
            // 往下写。现在驱动在这里等它，收到就中止 agent。
            let abort_signal = {
                let shared = sink.state();
                let g = shared.lock().unwrap_or_else(|e| e.into_inner());
                g.run_state.abort_signal.clone()
            };
            let compaction_signal = {
                let shared = sink.state();
                let g = shared.lock().unwrap_or_else(|e| e.into_inner());
                g.run_state.abort_compaction_signal.clone()
            };
            // 句柄在 stream 之前取：`agent.run()` 借用了 agent，而
            // `abort_handle()` 是独立的一份拷贝。
            let abort_handle = agent.abort_handle();
            let compaction_abort_handle = agent.auto_compaction_abort_handle();
            let mut stream = Box::pin(agent.run(nini_core::AgentMessage::user(user_msg.clone())));
            let mut aborted = false;
            loop {
                let ev = if aborted {
                    // 已经中止：只把 agent 剩下的收尾事件读完。
                    stream.next().await
                } else {
                    tokio::select! {
                        ev = stream.next() => ev,
                        _ = wait_signal(abort_signal.as_deref()) => {
                            // v0.11 (N5)：整轮中止。
                            abort_handle.abort();
                            aborted = true;
                            continue;
                        }
                        _ = wait_signal(compaction_signal.as_deref()) => {
                            // v0.11 (A2b)：**只**取消压缩，整轮继续。
                            //
                            // Pi：压缩期间的 Esc → `session.abortCompaction()`。
                            compaction_abort_handle.abort();
                            continue;
                        }
                    }
                };
                let Some(ev) = ev else { break };
                {
                    let lite = match ev {
                        Ok(AgentEvent::TextDelta { text }) => {
                            nini_tui::runtime::AgentEventLite::TextDelta(text)
                        }
                        Ok(AgentEvent::ThinkingDelta { text }) => {
                            nini_tui::runtime::AgentEventLite::ThinkingDelta(text)
                        }
                        Ok(AgentEvent::ToolCallStart { id, name }) => {
                            nini_tui::runtime::AgentEventLite::ToolCallStart { id, name }
                        }
                        // B20 — "the tool is running now". Distinct from
                        // `ToolCallStart` above, which only says "the
                        // model asked for this". Pi publishes the same
                        // two moments
                        // (`references/pi-0.85.1/src/loop/agent-loop.ts:431` / `:487`).
                        Ok(AgentEvent::ToolExecutionStart { id, name }) => {
                            nini_tui::runtime::AgentEventLite::ToolExecutionStart { id, name }
                        }
                        Ok(AgentEvent::ToolCallStop { id, input_json }) => {
                            nini_tui::runtime::AgentEventLite::ToolCallStop {
                                id,
                                args: input_json.to_string(),
                            }
                        }
                        Ok(AgentEvent::ToolResult { id, name, output }) => {
                            nini_tui::runtime::AgentEventLite::ToolResult {
                                id,
                                name,
                                ok: !output.is_error,
                                content: output.content,
                                details: None,
                                duration_ms: output.duration_ms,
                            }
                        }
                        Ok(AgentEvent::TurnEnd { stop_reason, usage }) => {
                            // v0.10 (R2e): tokens only. The cost used to be
                            // computed here and sent as a third field, which
                            // made it a constant nobody could check; the TUI
                            // prices it against the selected model instead.
                            sink.push(nini_tui::runtime::AgentEventLite::Usage(
                                usage.input_tokens,
                                usage.output_tokens,
                                usage.cache_read_tokens,
                                usage.cache_write_tokens,
                            ));
                            // v0.8.4 (ux-001, pi-parity): surface non-success
                            // stop reasons at the end of the assistant turn.
                            // Pi's `AssistantMessageComponent` shows "Response
                            // was truncated before completion." / "Operation
                            // aborted" / "Error: …" — same idea, one-line
                            // notice rendered in `error` colour so the user
                            // immediately sees the turn did not complete
                            // normally. `end_turn` / `tool_use` are the happy
                            // path so we don't emit anything.
                            match stop_reason.as_str() {
                                "length" => {
                                    sink.push(nini_tui::runtime::AgentEventLite::StopReason(
                                        "Response was truncated before completion.".to_string(),
                                    ))
                                }
                                "aborted" => {
                                    sink.push(nini_tui::runtime::AgentEventLite::StopReason(
                                        "Operation aborted.".to_string(),
                                    ))
                                }
                                // v0.11 (A2b)：Pi 的原文是「Auto-compaction cancelled」
                                // （`interactive-mode.ts#compaction_end`）。
                                "compaction cancelled" => {
                                    sink.push(nini_tui::runtime::AgentEventLite::StopReason(
                                        "Auto-compaction cancelled.".to_string(),
                                    ))
                                }
                                "error" => {
                                    sink.push(nini_tui::runtime::AgentEventLite::StopReason(
                                        "Error during generation.".to_string(),
                                    ))
                                }
                                _ => {}
                            }
                            nini_tui::runtime::AgentEventLite::TurnEnd
                        }
                        Ok(AgentEvent::Error { message }) => {
                            nini_tui::runtime::AgentEventLite::Error(message)
                        }
                        Ok(AgentEvent::PhaseChanged(phase)) => {
                            // v0.10.8 (A2)：传**稳定的机器标签**，而不是 Display。
                            // TUI 用它判断「是否在压缩」；Display 是给人看的，
                            // 格式一变就会静默失效（review finding）。
                            nini_tui::runtime::AgentEventLite::PhaseChanged(phase.tag().to_string())
                        }
                        // 存活指示器：被 Esc 中止的一轮此前落到 `Ok(_) => continue`
                        // 被静默吞掉，转录里没有任何痕迹。显式桥接成
                        // `AgentEventLite::Aborted`，让 TUI 能复位相位并在
                        // 转录里留下一行可见记录。
                        Ok(AgentEvent::Aborted) => nini_tui::runtime::AgentEventLite::Aborted,
                        Ok(_) => continue,
                        Err(e) => {
                            // v0.8.4 (bugfix): a provider error was
                            // previously swallowed by `Err(_) => continue`,
                            // which left the transcript stuck in
                            // Running with no visible feedback. Most often
                            // this is an upstream rate limit (HTTP 429)
                            // or a transport error during stream; either
                            // way the user needs to see *something*. Push
                            // the error to the sink so it lands in the
                            // transcript, then fall through so the loop
                            // exits after this single error (no point
                            // polling a stream that's already errored).
                            //
                            // `TurnFailed`, not `Error`: `Error` is the
                            // *transient notice* event ("retrying after a
                            // transient error") and is transcript-only —
                            // it never reaches the session file. This arm
                            // is the **terminal** failure of the turn — any
                            // run-level `Err(AgentError)`: the provider's
                            // retry budget exhausted (HTTP 429 and
                            // friends), a non-retryable provider error, or
                            // the turn/iteration budget running out — so it
                            // must go through `TurnFailed`: the only event
                            // that writes the failed turn into the session
                            // file (`stopReason=error` + `errorMessage`), so a
                            // resumed session shows the failure instead of
                            // silently losing the turn.
                            eprintln!("[nini] agent stream error: {e}");
                            nini_tui::runtime::AgentEventLite::TurnFailed(e.to_string())
                        }
                    };
                    sink.push(lite);
                }
            }
            sink.push(nini_tui::runtime::AgentEventLite::Done);
            done.notify_waiters();
        })
    });

    run_tui_bootstrap(
        agent_driver,
        &cfg,
        skills_in_prompt,
        provider_error,
        workflow_provider,
        workflow_tools,
        role_providers,
    )
    .await
}

/// v0.17：按岗位构造 provider。
///
/// 每个岗位的 provider 按 `agent_roles::ROLE_CONFIGS` 表里的 `provider` id
/// 通过 `provider_factory::build_provider` 构造（调研/规划/验收走本地 8126，
/// 编码岗走本地 8793）。构造失败的岗位回落到共享 provider，并在 stderr
/// 说明原因——不静默吞掉，避免岗位静默走错模型。
pub(crate) fn build_role_providers(
    user_models: &nini_core::settings::ModelsJson,
    fallback: &Arc<dyn Provider>,
) -> nini_core::workflow::RoleProviders {
    use nini_core::agent_roles::{all_configs, RoleKind};

    let mut rp = nini_core::workflow::RoleProviders {
        scout: None,
        planner: fallback.clone(),
        gate: fallback.clone(),
        worker: fallback.clone(),
        verifier: fallback.clone(),
    };
    for cfg in all_configs() {
        match provider_factory::build_provider(
            cfg.provider,
            Vec::new(),
            &[],
            &[],
            None,
            Some(user_models),
        ) {
            Ok(p) => match cfg.role {
                RoleKind::Scout => rp.scout = Some(p),
                RoleKind::Planner => rp.planner = p,
                RoleKind::Gate => rp.gate = p,
                RoleKind::Worker => rp.worker = p,
                RoleKind::Verifier => rp.verifier = p,
                RoleKind::Auditor => {}
            },
            Err(e) => {
                eprintln!(
                    "nini: 岗位 {} 的 provider（{}）构造失败（{}），回落到共享 provider",
                    cfg.role.as_str(), cfg.provider, e
                );
            }
        }
    }
    rp
}

/// The no-TTY fallback: print the usage and exit 2.
///
/// v1.2: this check must run **before** anything that can exit the
/// process on its own. `build_role_providers` constructs the per-role
/// providers from `~/.nini/agent/models.json`, and `build_provider`'s
/// unknown-provider branch `exit(2)`s directly — on a machine whose
/// `models.json` does not declare the role providers (a fresh CI
/// runner, a new user), the TUI died with "unknown provider: xfyun"
/// before ever reaching this fallback. The terminal is a property of the
/// environment, so it is checked first: with no TTY, the no-TTY message
/// is the honest answer whatever the provider configuration says.
fn no_tty_fallback(provider: &str) {
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        return;
    }
    // v0.10.8 (D2): this banner used to hardcode **v0.4.0** — while the
    // binary was actually 0.10.8. A self-report that contradicts the
    // facts is a distortion (GOALS T4).
    eprintln!(
        "nini {} — Pi-compatible Rust coding agent",
        env!("CARGO_PKG_VERSION")
    );
    eprintln!();
    eprintln!("(no TTY detected — interactive TUI unavailable in this env)");
    eprintln!();
    eprintln!("Usage:");
    eprintln!("  nini -p \"<task>\"              single-shot (no session)");
    eprintln!("  nini demo [task]             scripted autonomous demo");
    eprintln!("  nini info                    show loaded skills/settings");
    eprintln!();
    eprintln!("Provider: {provider} (override with NINI_PROVIDER env or --provider)");
    std::process::exit(2);
}

/// Run the TUI itself with the given `AgentDriver`. This is the part
/// that requires a real TTY; if there isn't one, we print the
/// "no TTY detected" help and exit 2.
async fn run_tui_bootstrap(
    agent_driver: nini_tui::runtime::AgentDriver,
    cfg: &AppConfig,
    // v0.9.2 (P0-1): how many skills the system prompt actually carries.
    // Passed in rather than recomputed so the status bar cannot drift
    // from the prompt (see the comment at the use site).
    skills_in_prompt: usize,
    // Why the real provider could not be started, if it could not.
    // The TUI has to say it out loud: a silent fallback is a user who
    // waits for an answer that will never come.
    provider_error: Option<String>,
    // v0.16: the provider and tools the workflow engine needs. Injected
    // into WorkflowContext so /workflow can spawn the multi-agent pipeline.
    workflow_provider: std::sync::Arc<dyn Provider>,
    workflow_tools: nini_core::tool::ToolRegistry,
    // v0.17: per-role providers (scout/planner/verifier/worker each may point
    // at a different local model service).
    role_providers: nini_core::workflow::RoleProviders,
) -> Result<()> {
    use nini_tui::run as run_tui_inner;

    // v1.2: the second line of defense — `run_tui` already checked the
    // terminal before anything that could exit on its own (see
    // `no_tty_fallback`); this one stays as the last gate before the TUI
    // actually takes over the screen.
    no_tty_fallback(&cfg.provider);

    // v0.8.8 (tool-identity): pass cfg.model as initial_model so the
    // status bar reflects the user's `--model` flag (was hardcoded
    // to "test-model" in v0.7.x). cli/cli.rs's bootstrap closure also
    // sets model_state.model which keeps things consistent.
    run_tui_inner(
        |state| {
            let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            let dir = cwd.clone();
            state.set_status_bar_metadata(Some(dir.clone()), nini_core::git::git_branch(&dir));
            state.start_session(&cwd);
            // The models the user's own `models.json` declares. They are
            // not in the shipped catalog (which covers the providers nini
            // implements natively), but they are real — the model nini is
            // pointed at by default usually arrives this way — so their
            // context window is the user's own number and the `/model`
            // selector has to offer them.
            let models_json = nini_core::settings::load_models_json(&cwd);
            state.model_state.user_models =
                nini_core::model_runtime::user_model_specs(&models_json);
            // v0.8.1: surface the provider name in the status bar
            // (Pi-style `(provider) model`). Helps users tell which
            // backend is active.
            if !cfg.provider.is_empty() {
                state.model_state.provider = Some(cfg.provider.clone());
            }
            // The provider could not be built: say so, in the
            // transcript and in the status bar. The status bar is the
            // part the user reads while waiting, so it must not claim
            // a backend that is not there.
            if let Some(error) = &provider_error {
                state.provider_fallback_reason = Some(error.clone());
                state.push_notice(format!(
                    "provider '{}' could not be started: {error}. Falling back to the \
                     scripted fixture provider — replies will not come from a model.",
                    cfg.provider
                ));
                state.model_state.provider = Some("fixture (fallback)".to_string());
                state.model_state.model = "no model".to_string();
            }
            // Seed initial thinking level from settings.
            // Reads the field `/thinking` actually writes. This read
            // `thinking_level`, which nothing wrote, so the status bar
            // started every session at "off" no matter what was saved.
            let saved = nini_core::settings::load_settings(&cwd);
            // 设置**路径**与**快照**：/reload、/settings 的显示、主题持久化
            // 三件事都依赖它们。
            //
            // 此前生产路径上 `settings_path` 恒为 None、快照永远是默认值：
            // 于是 /reload 永远回答 "no settings file to reload"，/settings
            // 显示的是编造值（model "(unset)"、theme "dark"），写进磁盘的
            // 主题下次启动也不会保留。
            if let Some(path) = nini_core::settings::user_settings_path() {
                state.model_state.settings_path = Some(path.clone());
                state.model_state.settings_snapshot =
                    nini_tui::settings::SettingsManager::load_from_disk(path).get();
            }
            if let Some(t) = saved.default_thinking_level.or(saved.thinking_level) {
                state.model_state.thinking_level = Some(t);
            }
            // v0.10: `settings.fullscreenScrollbar`, matching Pi's
            // `getFullscreenScrollbar()` (`settings-manager.ts:1151`).
            // Seeded here for the same reason as the thinking level: the
            // setting exists, the renderer needs it, and nothing else is a
            // place where both are in scope. Unset means Pi's default,
            // `auto`.
            state.ui_state.fullscreen_scrollbar = nini_tui::scrollbar::ScrollbarMode::from_setting(
                saved.fullscreen_scrollbar.as_deref(),
            );
            // v0.9.2 (P0-1): this used to call `load_skills` a THIRD
            // time (the v0.5 version loaded once and threw the result
            // away; `build_tui_run_config` loads again). Three
            // independent reads of the same directory is three chances
            // for the status bar and the system prompt to disagree —
            // which is precisely the bug this release is about.
            //
            // Use the count computed once in `build_tui_run_config`'s
            // call site, and respect `--no-skills`. Reporting
            // "loaded N skills" while the prompt carries none is the
            // same lie in a new place.
            if skills_in_prompt > 0 {
                state.run_state.status =
                    format!("loaded {skills_in_prompt} skills — type to begin");
            }
            // v0.16: seed the workflow context so /workflow can spawn the
            // multi-agent pipeline with the same provider and tools.
            state.workflow_ctx.provider = Some(workflow_provider.clone());
            state.workflow_ctx.tools = workflow_tools.clone();
            // v0.17: seed per-role providers so each workflow role talks to its
            // own configured model service.
            state.workflow_ctx.role_providers = Some(role_providers.clone());
        },
        agent_driver,
        &cfg.model,
        cfg.verbose,
    )
    .await
}

#[cfg(test)]
/// Shared by the skills tests and the flag-wiring tests.
///
/// `load_skills` reads `$HOME/.nini/agent/skills`, so any test that touches
/// it must serialise against every other test that does — two suites with
/// two locks would be two suites that could interleave.
pub(crate) mod p0_1_skills_tests_support {
    /// 进程级环境锁 —— **唯一一把**，见 `nini_core::paths::env_lock()`。
    /// 这里不再自己定义一把：那正是 2026-11-07 修掉的 flake 的成因
    /// （`provider_factory` 另有一把，两把互不排斥）。
    pub(crate) fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        nini_core::paths::env_lock()
    }

    /// Point HOME (and the agent directory) at a scratch directory.
    pub(crate) fn isolate_home(root: &std::path::Path) {
        unsafe {
            std::env::set_var("HOME", root);
            std::env::set_var("NINI_AGENT_DIR", root.join(".nini").join("agent"));
        }
    }

    /// Create `<root>/.nini/skills/<name>/SKILL.md` and return `<root>`.
    pub(crate) fn make_project_with_skill(
        root: &std::path::Path,
        name: &str,
        desc: &str,
    ) -> std::path::PathBuf {
        let dir = root.join(".nini").join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {desc}\n---\n\nbody\n"),
        )
        .unwrap();
        root.to_path_buf()
    }
}

#[cfg(test)]
mod p0_1_skills_tests {
    //! v0.9.2 (P0-1) — "the TUI told the user it loaded their skills, then
    //! built a system prompt containing none of them."
    //!
    //! Why this needed its own seam: the assembly lived inside `run_tui`,
    //! an `async fn` behind a TTY. 937 tests, 0 clippy warnings, and the
    //! user-visible status bar still said "loaded N skills" while the
    //! model had never heard of them.

    use super::p0_1_skills_tests_support::*;
    use super::*;
    use std::path::PathBuf;

    fn base_config() -> AppConfig {
        AppConfig {
            provider: String::new(),
            model: "test-model".to_string(),
            fallback_keys: vec![],
            fallback_base_urls: vec![],
            tools: vec![],
            exclude_tools: vec![],
            no_tools: false,
            no_builtin_tools: false,
            use_theme: None,
            api_key: None,
            no_skills: false,
            system_prompt: None,
            append_system_prompt: None,
            skill_paths: Vec::new(),
            thinking: None,
            max_iterations: None,
            max_parallel_tools: None,
            tool_execution: None,
            verbose: false,
            no_context_files: false,
            context_file_paths: Vec::new(),
            trusted: false,
        }
    }

    /// Create `<root>/.pi/skills/<name>/SKILL.md` and return `root`.
    fn make_project_with_skill(tmp: &std::path::Path, name: &str, desc: &str) -> PathBuf {
        let dir = tmp.join(".nini").join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {desc}\n---\n\nbody text\n"),
        )
        .unwrap();
        tmp.to_path_buf()
    }

    /// Point `$HOME` at an empty temp dir so the developer's real
    /// `~/.nini/agent/skills` cannot leak into the test.
    fn isolate_home(tmp: &std::path::Path) {
        let home = tmp.join("fake-home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("HOME", &home);
    }

    fn system_of(t: (RunConfig, usize)) -> String {
        t.0.system.unwrap_or_default()
    }

    /// The count the status bar will render, as reported by the same
    /// call that built the prompt.
    fn advertised_count(t: (RunConfig, usize)) -> usize {
        t.1
    }

    // ---------------------------------------------------------------
    // The regression itself.
    // ---------------------------------------------------------------

    #[test]
    fn tui_system_prompt_actually_contains_the_skills_block() {
        let _g = env_guard();
        let tmp = tempfile::tempdir().unwrap();
        isolate_home(tmp.path());
        let cwd = make_project_with_skill(tmp.path(), "p0-one-skill", "does a p0 one thing");

        let settings = load_settings(&cwd);
        let tools = tool_registry::build_tools();
        let cfg = build_tui_run_config(&settings, &cwd, &tools, &base_config());
        let system = system_of(cfg);

        assert!(
            system.contains("<available_skills>"),
            "system prompt has no skills block at all.\n--- got ---\n{system}"
        );
        assert!(
            system.contains("p0-one-skill"),
            "the skill name the status bar advertised is absent from the system prompt.\n--- got ---\n{system}"
        );
        assert!(
            system.contains("does a p0 one thing"),
            "skill description missing from the system prompt.\n--- got ---\n{system}"
        );
        // The model needs the path so it can `read` the skill.
        assert!(
            system.contains("SKILL.md"),
            "skills are advertised without a <location>, so the model cannot load them.\n--- got ---\n{system}"
        );
    }

    /// The status bar says "loaded N skills". If this count and the
    /// prompt disagree, we are lying to the user in one place while
    /// lying to the model in another.
    #[test]
    fn skills_visible_to_user_match_skills_in_prompt() {
        let _g = env_guard();
        let tmp = tempfile::tempdir().unwrap();
        isolate_home(tmp.path());
        let cwd = make_project_with_skill(tmp.path(), "alpha-skill", "first");
        make_project_with_skill(tmp.path(), "beta-skill", "second");

        let loaded = load_skills(&cwd);
        let settings = load_settings(&cwd);
        let tools = tool_registry::build_tools();
        let system = system_of(build_tui_run_config(
            &settings,
            &cwd,
            &tools,
            &base_config(),
        ));

        for s in &loaded.skills {
            assert!(
                system.contains(&s.name),
                "status bar advertises skill {:?} but the prompt omits it",
                s.name
            );
        }
        assert!(
            loaded.skills.len() >= 2,
            "fixture should have produced >=2 skills, got {:?}",
            loaded.skills.iter().map(|s| &s.name).collect::<Vec<_>>()
        );
    }

    // ---------------------------------------------------------------
    // The opt-out (--no-skills, P0-3 A-class) must actually work.
    // ---------------------------------------------------------------

    #[test]
    fn no_skills_flag_suppresses_the_block() {
        let _g = env_guard();
        let tmp = tempfile::tempdir().unwrap();
        isolate_home(tmp.path());
        let cwd = make_project_with_skill(tmp.path(), "suppressed-skill", "should not appear");

        let settings = load_settings(&cwd);
        let tools = tool_registry::build_tools();
        let mut cfg = base_config();
        cfg.no_skills = true;
        let system = system_of(build_tui_run_config(&settings, &cwd, &tools, &cfg));

        assert!(
            !system.contains("<available_skills>"),
            "--no-skills did not suppress the skills block.\n--- got ---\n{system}"
        );
        assert!(
            !system.contains("suppressed-skill"),
            "--no-skills leaked a skill name into the prompt.\n--- got ---\n{system}"
        );
    }

    // ---------------------------------------------------------------
    // Guard: do not regress the rest of the prompt while fixing this.
    // ---------------------------------------------------------------

    #[test]
    fn skills_fix_preserves_the_working_directory_hint() {
        let _g = env_guard();
        let tmp = tempfile::tempdir().unwrap();
        isolate_home(tmp.path());
        let cwd = make_project_with_skill(tmp.path(), "cwd-hint-skill", "x");

        let settings = load_settings(&cwd);
        let tools = tool_registry::build_tools();
        let system = system_of(build_tui_run_config(
            &settings,
            &cwd,
            &tools,
            &base_config(),
        ));

        // v0.8.5 added this because models otherwise guessed absolute
        // paths and the explicit-path tools failed.
        assert!(
            system.contains(&cwd.display().to_string()),
            "the working-directory hint disappeared.\n--- got ---\n{system}"
        );
    }

    #[test]
    fn empty_project_yields_no_skills_block_and_no_panic() {
        let _g = env_guard();
        let tmp = tempfile::tempdir().unwrap();
        isolate_home(tmp.path());
        let cwd = tmp.path().join("empty");
        std::fs::create_dir_all(&cwd).unwrap();

        let settings = load_settings(&cwd);
        let tools = tool_registry::build_tools();
        let system = system_of(build_tui_run_config(
            &settings,
            &cwd,
            &tools,
            &base_config(),
        ));

        assert!(!system.contains("<available_skills>"));
        assert!(system.contains("You are nini"));
    }

    /// v0.9.2 (P0-1) follow-up, found while implementing the fix.
    ///
    /// The v0.9.1 fix would have introduced a *new* instance of the very
    /// bug it was fixing: `--no-skills` suppressed the prompt, but the
    /// status bar still computed its own count and announced
    /// "loaded N skills". Two sources of truth, one of them lying.
    ///
    /// This asserts the invariant directly: the number the status bar
    /// reports and the number of skills the prompt carries must be the
    /// same number, in both flag states.
    #[test]
    fn status_bar_count_and_prompt_contents_agree_under_both_flag_states() {
        let _g = env_guard();
        let tmp = tempfile::tempdir().unwrap();
        isolate_home(tmp.path());
        let cwd = make_project_with_skill(tmp.path(), "agree-a", "a");
        make_project_with_skill(tmp.path(), "agree-b", "b");
        make_project_with_skill(tmp.path(), "agree-c", "c");

        let settings = load_settings(&cwd);
        let tools = tool_registry::build_tools();
        let on_disk = load_skills(&cwd).skills.len();
        assert!(on_disk >= 3);

        // --- flag OFF: status bar count == prompt count == on-disk count
        let t_on = build_tui_run_config(&settings, &cwd, &tools, &base_config());
        let in_prompt = system_of(t_on.clone()).matches("<skill>").count();
        assert_eq!(
            in_prompt, on_disk,
            "prompt advertises {in_prompt} skills, {on_disk} exist on disk"
        );
        // `advertised_count` is the exact value run_tui hands to the
        // status bar, so this compares the two real production outputs
        // rather than two literals. (An earlier draft of this test wrote
        // `let status_count = on_disk;` and asserted it equalled
        // `in_prompt` — a tautology that would stay green no matter how
        // broken the code under test became.)
        assert_eq!(
            advertised_count(t_on.clone()),
            in_prompt,
            "status bar count and prompt contents disagree with skills enabled"
        );
        assert_eq!(advertised_count(t_on), on_disk);

        // --- flag ON: BOTH must be zero. Reporting "loaded 3 skills"
        //     while the prompt carries none is the same lie, relocated.
        let mut cfg = base_config();
        cfg.no_skills = true;
        let t_off = build_tui_run_config(&settings, &cwd, &tools, &cfg);
        assert_eq!(
            system_of(t_off.clone()).matches("<skill>").count(),
            0,
            "--no-skills still advertised skills"
        );
        // Because the count is 0, the status-bar branch
        // `if skills_in_prompt > 0` is skipped and the message never
        // renders at all.
        assert_eq!(advertised_count(t_off.clone()), 0);
        assert_eq!(
            advertised_count(t_off),
            system_of(build_tui_run_config(&settings, &cwd, &tools, &cfg))
                .matches("<skill>")
                .count(),
            "status bar count and prompt contents disagree under --no-skills"
        );
    }
}

#[cfg(test)]
mod trust_wiring_tests {
    //! v0.10 (fix) — the trust gate existed, `/trust` existed, and nothing
    //! in a real run ever consulted the gate.
    //!
    //! This module asserts the *assembly*, not the gate. The gate itself is
    //! covered in `nini-core/tests/trust_gate.rs`; what only exists here is
    //! the fact that the run's tools are the gated ones. A test that built
    //! its own registry would have passed against a binary that never called
    //! `apply_project_trust` at all.

    use super::*;

    fn cfg() -> AppConfig {
        AppConfig {
            provider: "fixture".into(),
            model: "test-model".into(),
            fallback_keys: Vec::new(),
            fallback_base_urls: Vec::new(),
            tools: Vec::new(),
            exclude_tools: Vec::new(),
            no_tools: false,
            no_builtin_tools: false,
            use_theme: None,
            api_key: None,
            no_skills: false,
            system_prompt: None,
            append_system_prompt: None,
            skill_paths: Vec::new(),
            thinking: None,
            max_iterations: None,
            max_parallel_tools: None,
            tool_execution: None,
            verbose: false,
            no_context_files: false,
            context_file_paths: Vec::new(),
            trusted: false,
        }
    }

    #[test]
    fn the_run_tools_carry_a_before_hook() {
        let tools = build_run_tools(&cfg(), std::path::Path::new("/tmp"));
        let mut gated = 0;
        let mut total = 0;
        for t in tools.tools() {
            total += 1;
            if t.before().is_some() {
                gated += 1;
            }
        }
        assert_eq!(total, 8, "the eight built-ins should survive the filters");
        assert_eq!(
            gated, total,
            "{gated}/{total} tools carry the trust gate — a run built from \
             these tools would not enforce `/trust`"
        );
    }

    /// The filters run first, so the gate is installed on exactly the tools
    /// the run will use — no more (guarding tools that never run) and no
    /// fewer.
    #[test]
    fn the_gate_follows_the_cli_filters() {
        let mut c = cfg();
        c.exclude_tools = vec!["bash".into(), "write".into()];
        let tools = build_run_tools(&c, std::path::Path::new("/tmp"));
        let names: Vec<String> = tools.tools().map(|t| t.name().to_string()).collect();
        assert_eq!(names.len(), 6, "exclusions were not applied: {names:?}");
        for n in &names {
            assert!(
                !n.contains("bash") && !n.contains("write"),
                "excluded tool survived: {names:?}"
            );
        }
        for t in tools.tools() {
            assert!(t.before().is_some(), "{} is ungated", t.name());
        }
    }

    /// `apply_project_trust` returns the registry untouched when there is no
    /// agent directory at all (a tarball install, a CI sandbox). That path
    /// must not panic and must not drop tools.
    #[test]
    fn a_missing_agent_directory_still_yields_working_tools() {
        let tools = build_run_tools(&cfg(), std::path::Path::new("/tmp"));
        assert_eq!(tools.tools().count(), 8);
    }
}

#[cfg(test)]
mod print_mode_tool_tests {
    //! v0.10 (fix) — `nini -p` and `nini demo` called
    //! `tool_registry::build_tools()` directly.
    //!
    //! Two consequences, both invisible from the TUI:
    //!
    //! 1. `--tools`, `--exclude-tools`, `--no-tools` and `--no-builtin-tools`
    //!    were accepted, documented in `--help`, and applied to nothing.
    //!    `nini --no-tools -p "…"` still gave the model six tools.
    //! 2. The project trust gate, installed in the TUI path, was absent —
    //!    so a directory the user marked untrusted could still be written by
    //!    every scripted and CI invocation.
    //!
    //! These assert the *shared* assembly, which is the point: one function
    //! builds the tool set for every entry point, so the next entry point
    //! cannot quietly get a different one.

    use super::*;

    fn cfg_with(exclude: &[&str]) -> AppConfig {
        let mut c = AppConfig::for_tool_selection();
        c.exclude_tools = exclude.iter().map(|s| s.to_string()).collect();
        c
    }

    #[test]
    fn print_mode_honours_exclude_tools() {
        let tools = build_run_tools(&cfg_with(&["bash"]), std::path::Path::new("/tmp"));
        let names: Vec<String> = tools.tools().map(|t| t.name().to_string()).collect();
        assert!(
            !names.iter().any(|n| n == "bash"),
            "`nini --exclude-tools bash -p …` still had bash: {names:?}"
        );
        assert_eq!(names.len(), 7);
    }

    #[test]
    fn print_mode_honours_no_tools() {
        let mut c = AppConfig::for_tool_selection();
        c.no_tools = true;
        let tools = build_run_tools(&c, std::path::Path::new("/tmp"));
        assert_eq!(tools.tools().count(), 0, "`--no-tools` still had tools");
    }

    #[test]
    fn print_mode_carries_the_trust_gate_like_the_tui() {
        let tools = build_run_tools(&cfg_with(&[]), std::path::Path::new("/tmp"));
        for t in tools.tools() {
            assert!(
                t.before().is_some(),
                "{} is ungated in the -p path",
                t.name()
            );
        }
    }

    /// The constructor exists so the two callers cannot drift apart; this is
    /// the property that makes it worth having.
    #[test]
    fn the_default_tool_config_excludes_nothing() {
        let c = AppConfig::for_tool_selection();
        assert!(c.tools.is_empty() && c.exclude_tools.is_empty());
        assert!(!c.no_tools && !c.no_builtin_tools);
        assert_eq!(
            build_run_tools(&c, std::path::Path::new("/tmp"))
                .tools()
                .count(),
            8
        );
    }
}

#[cfg(test)]
mod subagent_install_tests {
    //! v1.1 — the `task` tool is registered by `subagent::install`, not by
    //! `build_tools()`, because it needs a provider. That makes it the one
    //! tool whose CLI filtering could silently not apply — the exact bug
    //! `print_mode_tool_tests` exists to catch for the built-ins. Same four
    //! switches, same meaning.
    use super::*;
    use std::sync::Arc;

    fn tools_after_install(c: &AppConfig) -> Vec<String> {
        let mut tools = build_run_tools(c, std::path::Path::new("/tmp"));
        let provider: Arc<dyn nini_core::provider::Provider> =
            Arc::new(nini_ai::fixture::FixtureProvider::text("echo", "x"));
        let base = nini_core::RunConfig::new("echo");
        crate::subagent::install(&mut tools, c, provider, &base);
        tools.tools().map(|t| t.name().to_string()).collect()
    }

    #[test]
    fn the_default_run_can_delegate() {
        let names = tools_after_install(&AppConfig::for_tool_selection());
        assert!(
            names.contains(&"task".to_string()),
            "missing task: {names:?}"
        );
        assert_eq!(names.len(), 9, "the eight built-ins plus task: {names:?}");
    }

    #[test]
    fn exclude_tools_drops_task() {
        let mut c = AppConfig::for_tool_selection();
        c.exclude_tools = vec!["task".into()];
        let names = tools_after_install(&c);
        assert!(!names.contains(&"task".to_string()), "excluded: {names:?}");
    }

    #[test]
    fn an_allowlist_that_omits_task_leaves_it_out() {
        let mut c = AppConfig::for_tool_selection();
        c.tools = vec!["bash".into()];
        assert_eq!(tools_after_install(&c), vec!["bash".to_string()]);
    }

    #[test]
    fn no_tools_and_no_builtins_stay_honoured() {
        let mut no_tools = AppConfig::for_tool_selection();
        no_tools.no_tools = true;
        assert!(tools_after_install(&no_tools).is_empty());

        let mut no_builtin = AppConfig::for_tool_selection();
        no_builtin.no_builtin_tools = true;
        assert!(tools_after_install(&no_builtin).is_empty());
    }
}

#[cfg(test)]
/// 这条不变量:**整个测试二进制只有一把环境锁**。
///
/// `std::env::set_var` / `remove_var` 不是线程安全的。同一个二进制里如果有两把
/// **互不排斥**的锁，两个 suite 就能同时改同一个环境块——一个在重建 environ，
/// 另一个在读 `NINI_AGENT_DIR`，读到的是一次撕裂的中间态。
///
/// 症状不是「被测代码算错了」，而是**邻居在它读配置的那一刻改了环境**
/// （2026-11-07 实测：`demo` 的 `max_tokens` 测试偶发拿到 8192，而不是
/// `models.json` 里声明的 32768）。
///
/// 判据：拿着这里的守卫时，另一个线程去拿 `provider_factory` 的守卫必须
/// **拿不到**——因为它们是同一把锁。
mod env_lock_is_one_lock_tests {
    #[test]
    fn the_two_env_guards_are_the_same_lock() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let held = super::p0_1_skills_tests_support::env_guard();
        std::thread::spawn(move || {
            let _other = crate::provider_factory::env_guard();
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300))
                .is_err(),
            "两把不同的锁：provider_factory 的 env_guard 没被 app 的 env_guard 挡住——\
             环境变量的读写不是线程安全的，两个 suite 会同时改环境块"
        );
        drop(held);
        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok(),
            "释放之后另一个线程应该能拿到锁"
        );
    }
}

#[cfg(test)]
mod cli_flag_wiring_tests {
    //! v0.10: five flags were accepted, documented in `--help`, and dropped at
    //! the CLI boundary.
    //!
    //! `prompt_setup.rs` has unit tests for the assembler's behaviour — that
    //! a custom prompt replaces the base, that an append lands after it. All
    //! of them passed while the flags were discarded, because the assembler
    //! was never handed anything to do. These tests are about the wiring: the
    //! values reach the assembler at all.

    use super::super::app::p0_1_skills_tests_support::*;
    use super::*;

    fn cfg_with_system(custom: Option<&str>, append: Option<&str>) -> AppConfig {
        let mut c = AppConfig::for_tool_selection();
        c.system_prompt = custom.map(str::to_string);
        c.append_system_prompt = append.map(str::to_string);
        c
    }

    fn system_of(cfg: &AppConfig) -> String {
        let settings = nini_core::settings::Settings::default();
        let (run_cfg, _) = build_tui_run_config(
            &settings,
            std::path::Path::new("/tmp"),
            &nini_core::tool::ToolRegistry::new(),
            cfg,
        );
        run_cfg.system.unwrap_or_default()
    }

    #[test]
    fn system_prompt_reaches_the_run_config() {
        let system = system_of(&cfg_with_system(Some("CUSTOM-BASE"), None));
        assert!(
            system.contains("CUSTOM-BASE"),
            "--system-prompt never reached the prompt: {system}"
        );
        assert!(
            !system.contains("You are nini, a Pi-compatible Rust coding agent."),
            "the default base is still being sent alongside the custom one"
        );
    }

    #[test]
    fn append_system_prompt_reaches_the_run_config() {
        let system = system_of(&cfg_with_system(None, Some("APPEND-ONLY")));
        assert!(
            system.contains("APPEND-ONLY"),
            "--append-system-prompt never reached the prompt: {system}"
        );
        assert!(
            system.contains("You are nini, a Pi-compatible Rust coding agent."),
            "an append must not replace the base"
        );
    }

    /// `--thinking` beats the settings file. Pi orders it the same way
    /// (`main.ts:487`: "Explicit --thinking still takes precedence"), and a
    /// user who typed it wants it for this run.
    #[test]
    fn thinking_on_the_command_line_beats_the_settings_file() {
        let mut settings = nini_core::settings::Settings::default();
        settings.default_thinking_level = Some("low".into());

        let mut cfg = AppConfig::for_tool_selection();
        cfg.thinking = Some("high".into());
        let (run_cfg, _) = build_tui_run_config(
            &settings,
            std::path::Path::new("/tmp"),
            &nini_core::tool::ToolRegistry::new(),
            &cfg,
        );
        assert_eq!(
            run_cfg.reasoning,
            Some(nini_core::provider::ThinkingLevel::High),
            "the settings file won over the flag"
        );

        // With no flag the file still applies.
        let (from_file, _) = build_tui_run_config(
            &settings,
            std::path::Path::new("/tmp"),
            &nini_core::tool::ToolRegistry::new(),
            &AppConfig::for_tool_selection(),
        );
        assert_eq!(
            from_file.reasoning,
            Some(nini_core::provider::ThinkingLevel::Low)
        );
    }

    /// `--max-parallel-tools` beats the settings file, and the fallback
    /// when neither says anything is "no ceiling" — the way Pi 0.85.1 runs
    /// a turn's tool calls.
    #[test]
    fn max_parallel_tools_on_the_command_line_beats_the_settings_file() {
        let mut settings = nini_core::settings::Settings::default();
        settings.max_parallel_tools = Some(4);

        let mut cfg = AppConfig::for_tool_selection();
        cfg.max_parallel_tools = Some(2);
        let (run_cfg, _) = build_tui_run_config(
            &settings,
            std::path::Path::new("/tmp"),
            &nini_core::tool::ToolRegistry::new(),
            &cfg,
        );
        assert_eq!(
            run_cfg.max_parallel_tools, 2,
            "the settings file won over the flag"
        );

        // With no flag the file still applies.
        let (from_file, _) = build_tui_run_config(
            &settings,
            std::path::Path::new("/tmp"),
            &nini_core::tool::ToolRegistry::new(),
            &AppConfig::for_tool_selection(),
        );
        assert_eq!(from_file.max_parallel_tools, 4);

        // With neither, there is no ceiling — the same fallback
        // `--max-iterations` uses.
        let empty = nini_core::settings::Settings::default();
        let (from_nothing, _) = build_tui_run_config(
            &empty,
            std::path::Path::new("/tmp"),
            &nini_core::tool::ToolRegistry::new(),
            &AppConfig::for_tool_selection(),
        );
        assert_eq!(
            from_nothing.max_parallel_tools, 0,
            "the default ceiling must be 'no ceiling', not 8"
        );
    }

    /// `--skill` *overrides* discovery, as its help text says. This is the
    /// only reason to reach for the flag: narrowing.
    #[test]
    fn skill_paths_override_automatic_discovery() {
        let _g = env_guard();
        let tmp = tempfile::tempdir().unwrap();
        isolate_home(tmp.path());
        let cwd = make_project_with_skill(tmp.path(), "discovered", "found automatically");

        // Discovery alone finds the project skill.
        let (auto_cfg, auto_n) = build_tui_run_config(
            &nini_core::settings::Settings::default(),
            &cwd,
            &nini_core::tool::ToolRegistry::new(),
            &AppConfig::for_tool_selection(),
        );
        assert_eq!(auto_n, 1);
        assert!(auto_cfg.system.unwrap().contains("discovered"));

        // Naming a different directory replaces it.
        let other = tmp.path().join("other-skills");
        let one = other.join("named");
        std::fs::create_dir_all(&one).unwrap();
        std::fs::write(
            one.join("SKILL.md"),
            "---\nname: named\ndescription: chosen by flag\n---\n\nbody\n",
        )
        .unwrap();

        let mut cfg = AppConfig::for_tool_selection();
        cfg.skill_paths = vec![other];
        let (flag_cfg, flag_n) = build_tui_run_config(
            &nini_core::settings::Settings::default(),
            &cwd,
            &nini_core::tool::ToolRegistry::new(),
            &cfg,
        );
        assert_eq!(flag_n, 1, "--skill did not override discovery");
        let system = flag_cfg.system.unwrap();
        assert!(system.contains("named"), "{system}");
        assert!(
            !system.contains("discovered"),
            "the discovered skill survived an explicit --skill: {system}"
        );
    }
}

#[cfg(test)]
mod provider_fallback_tests {
    use super::*;

    fn cfg_with(provider: &str) -> AppConfig {
        AppConfig {
            provider: provider.to_string(),
            model: "MiniMax-M3.1-Flash-Preview".to_string(),
            fallback_keys: Vec::new(),
            fallback_base_urls: Vec::new(),
            tools: Vec::new(),
            exclude_tools: Vec::new(),
            no_tools: false,
            no_builtin_tools: false,
            use_theme: None,
            api_key: None,
            no_skills: false,
            system_prompt: None,
            append_system_prompt: None,
            skill_paths: Vec::new(),
            thinking: None,
            max_iterations: None,
            max_parallel_tools: None,
            tool_execution: None,
            verbose: false,
            no_context_files: false,
            trusted: false,
            context_file_paths: Vec::new(),
        }
    }

    /// A provider that cannot be started must say so.
    ///
    /// The failure used to be dropped, and the TUI went on claiming a
    /// backend that was not there: the user typed a message, the
    /// transcript showed it, and nothing ever came back. Silence is
    /// the worst possible error report, because the user cannot tell
    /// "the model is slow" from "the model is not there".
    /// v1.3: a real provider that cannot be built is now a **hard
    /// error**, not a silent fallback to a scripted fixture.
    ///
    /// The old behaviour papered the failure over with an empty-script
    /// `ProgrammedProvider` so "the TUI still starts" — which meant a
    /// user who forgot their key got a screen that looked alive while the
    /// agent silently mocked. From v1.3 the failure is returned and the
    /// original reason travels with it.
    #[test]
    fn a_provider_that_cannot_be_started_is_reported() {
        // The user's own `models.json` must not decide this test's
        // verdict: the agent directory is an empty sandbox.
        let _guard = nini_core::paths::agent_lock();
        let user_models = nini_core::settings::load_user_models_json();
        let mut cfg = cfg_with("openai-compat");
        // An empty key never resolves: the provider cannot be built.
        cfg.api_key = Some(String::new());
        let err = match build_provider_or_fallback(&cfg, Vec::new(), &user_models) {
            Ok(_) => panic!(
                "a real provider that cannot be built must error, not fall back to a fixture"
            ),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(
            !msg.trim().is_empty(),
            "the reason must say what went wrong, not just that something did"
        );
        assert!(
            msg.contains("openai-compat"),
            "the error must name the provider that failed: {msg}"
        );
    }

    /// The other half: a provider that *can* be started reports no
    /// error, so the TUI does not cry wolf.
    ///
    /// v1.3: this is the **opt-in fixture** path — `cfg.provider ==
    /// "fixture"` is the only case allowed to build a scripted mock, and
    /// it builds cleanly, so there is no fallback notice.
    #[test]
    fn a_provider_that_starts_reports_no_error() {
        let _guard = nini_core::paths::agent_lock();
        let user_models = nini_core::settings::load_user_models_json();
        let cfg = cfg_with("fixture");
        let (_provider, error) = build_provider_or_fallback(&cfg, Vec::new(), &user_models)
            .expect("a provider that starts is not an error");
        assert!(
            error.is_none(),
            "a working provider must not produce a fallback notice: {error:?}"
        );
    }
}

/// v0.11 (A4)：钩子**各取各的队列**。
///
/// Pi: `agent-session.ts#_steeringMessages` 与
/// `agent-session.ts#_followUpMessages` 是**两个**队列，
/// `agent-loop.ts#runAgentLoop` 在循环里分别取它们。
///
/// 这两条断言守着**生产代码里最容易错的一处**：`LiveConfigHooks` 有两个
/// 消费者（`get_steering_messages` / `get_followup_messages`），它们各自
/// 排空自己的队列。一旦两个实现写反了——比如两个都取 steer——那么
/// Alt+Enter 排进去的消息**永远没人取**：用户按了 Alt+Enter，agent 做完
/// 当前的活就停了，那条「做完这个再做那个」从来没有发生过，而且**没有
/// 任何报错**。
///
/// 另一头（队列的**生产**侧）在 `crates/nini-tui/tests/queue_routing.rs`。
#[cfg(test)]
mod queue_hook_tests {
    use super::*;
    use nini_core::agent_hooks::AgentLoopHooks;
    use nini_tui::runtime::{shared_state, AgentSink, SharedState};
    use nini_tui::state::AppState;

    /// 一个两条队列里各有一条消息的钩子。
    fn hooks_with_both_queues() -> (LiveConfigHooks, SharedState) {
        let mut g = AppState::new("test-model");
        g.run_state
            .pending_steer_messages
            .push("steer me".to_string());
        g.run_state
            .pending_followup_messages
            .push("later".to_string());
        let shared = shared_state(g);
        let (tx, _rx) = tokio::sync::watch::channel(false);
        let hooks = LiveConfigHooks::new(AgentSink::new(shared.clone(), tx));
        (hooks, shared)
    }

    fn text_of(msg: &nini_core::provider::Message) -> String {
        msg.content
            .iter()
            .filter_map(|b| match b {
                nini_core::provider::ContentBlock::Text { text } => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    /// steering 钩子只取 steer 队列。
    ///
    /// Pi: `agent-session.ts#_steeringMessages`。
    #[test]
    fn the_steering_hook_takes_the_steer_queue_only() {
        let (hooks, shared) = hooks_with_both_queues();

        let messages = hooks.get_steering_messages(&[]);
        assert_eq!(messages.len(), 1, "steer 队列里有一条");
        assert!(
            text_of(&messages[0]).contains("steer me"),
            "取出来的必须是 steer 那条：{:?}",
            text_of(&messages[0])
        );

        let g = shared.lock().unwrap();
        assert!(
            g.run_state.pending_steer_messages.is_empty(),
            "取完的 steer 队列必须空"
        );
        assert_eq!(
            g.run_state.pending_followup_messages,
            vec!["later".to_string()],
            "steering 钩子不得取走 followUp 队列——那是 followUp 钩子的活"
        );
    }

    /// followUp 钩子只取 followUp 队列。
    ///
    /// Pi: `agent-session.ts#_followUpMessages`。
    #[test]
    fn the_followup_hook_takes_the_followup_queue_only() {
        let (hooks, shared) = hooks_with_both_queues();

        let messages = hooks.get_followup_messages(&[]);
        assert_eq!(messages.len(), 1, "followUp 队列里有一条");
        assert!(
            text_of(&messages[0]).contains("later"),
            "取出来的必须是 followUp 那条：{:?}",
            text_of(&messages[0])
        );

        let g = shared.lock().unwrap();
        assert!(
            g.run_state.pending_followup_messages.is_empty(),
            "取完的 followUp 队列必须空"
        );
        assert_eq!(
            g.run_state.pending_steer_messages,
            vec!["steer me".to_string()],
            "followUp 钩子不得取走 steer 队列——那是 steering 钩子的活"
        );
    }
}

/// v0.16 (max_tokens): the two RunConfig assembly doors take the selected
/// model's `maxTokens` from the user's `models.json`, with `8192` as the
/// fallback — so the compact+retry path fires at the model's own ceiling
/// (Pi parity) instead of a hardcoded 8192.
///
/// These tests walk the door: a Pi-style `models.json` in the agent
/// directory is planted, the assembly runs, and the resulting `RunConfig`
/// must carry the declared ceiling — or `8192` when nothing declares one.
#[cfg(test)]
mod max_tokens_tests {
    use super::p0_1_skills_tests_support::{env_guard, isolate_home};
    use super::*;
    use std::io::Write;
    use std::path::Path;

    /// A Pi-style `models.json`: one model per provider, each declaring a
    /// `maxTokens`. A model nobody declares is deliberately absent.
    fn pi_models_json() -> &'static str {
        r#"{
  "providers": {
    "gw": {
      "baseUrl": "http://127.0.0.1:9877/v1",
      "api": "openai-completions",
      "models": [
        { "id": "gw/big", "maxTokens": 32768 },
        { "id": "gw/tiny", "maxTokens": 1024 }
      ]
    },
    "acme": { "models": [ { "id": "acme/other", "maxTokens": 81920 } ] }
  }
}"#
    }

    /// Point the agent directory at `<root>` and plant the Pi-style file.
    fn plant_models_json(root: &Path) {
        isolate_home(root);
        let agent = root.join(".nini").join("agent");
        std::fs::create_dir_all(&agent).unwrap();
        let mut f = std::fs::File::create(agent.join("models.json")).unwrap();
        f.write_all(pi_models_json().as_bytes()).unwrap();
    }

    #[test]
    fn the_tui_run_config_takes_the_selected_model_max_tokens() {
        let _g = env_guard();
        let tmp = tempfile::tempdir().unwrap();
        plant_models_json(tmp.path());
        let cwd = tmp.path();
        let settings = load_settings(&cwd);
        let tools = nini_core::tool::ToolRegistry::new();

        // The model's own ceiling wins, qualified or bare.
        for model in ["gw/big", "big"] {
            let mut cfg = AppConfig::for_tool_selection();
            cfg.provider = "gw".into();
            cfg.model = model.to_string();
            let (run_cfg, _) = build_tui_run_config(&settings, &cwd, &tools, &cfg);
            assert_eq!(
                run_cfg.max_tokens,
                Some(32_768),
                "the TUI run config must carry the selected model's maxTokens, \
         not the default, for model={model}"
            );
        }

        // Another provider's model is not this one: it must not win.
        let mut cfg = AppConfig::for_tool_selection();
        cfg.provider = "acme".into();
        cfg.model = "other".into();
        let (run_cfg, _) = build_tui_run_config(&settings, &cwd, &tools, &cfg);
        assert_eq!(
            run_cfg.max_tokens,
            Some(81_920),
            "the wrong provider's model must not win"
        );

        // Fallback: a model the user did not declare keeps `RunConfig`'s
        // 8192 — the plan's口径 is to keep that fallback, not drop it.
        let mut cfg = AppConfig::for_tool_selection();
        cfg.provider = "gw".into();
        cfg.model = "gw/undeclared".into();
        let (run_cfg, _) = build_tui_run_config(&settings, &cwd, &tools, &cfg);
        assert_eq!(
            run_cfg.max_tokens,
            Some(8192),
            "an undeclared model must fall back to 8192"
        );
    }
}

/// v0.16 — context files / global rules: the trust gate and the CLI switches.
///
/// The user-level rule always loads; the project-level rule only loads when
/// the run is trusted. `--no-context-files` kills both; `--context-file`
/// injects regardless of trust.
#[cfg(test)]
mod context_files_tests {
    use super::p0_1_skills_tests_support::{env_guard, isolate_home};
    use super::*;

    fn write(path: &std::path::Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// A fresh scratch root for one test, with HOME/agent dir pointed at
    /// it. The global env lock is held for the whole test.
    fn isolated(tag: &str) -> (std::sync::MutexGuard<'static, ()>, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("nini-cf-tests-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let g = env_guard();
        isolate_home(&root);
        (g, root)
    }

    /// The user-level global rule loads with no approval and no trust store.
    #[test]
    fn user_level_global_rule_loads_without_trust() {
        let (_g, root) = isolated("user-rule");
        let agent = std::path::PathBuf::from(std::env::var("NINI_AGENT_DIR").unwrap());
        write(&agent.join("AGENTS.md"), "GLOBAL-RULE");
        let cwd = root.join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        let cfg = AppConfig::for_tool_selection();
        let (files, _diag, errors) = load_context_files_for_run(&cwd, false, &cfg);
        assert!(errors.is_empty(), "errors: {errors:?}");
        assert_eq!(files.len(), 1, "only the user-level rule should load");
        assert_eq!(files[0].content, "GLOBAL-RULE");
    }

    /// A project AGENTS.md is withheld without `--approve`, even when the
    /// user-level rule is present.
    #[test]
    fn project_rule_is_withheld_without_approve() {
        let (_g, root) = isolated("proj-rule");
        let agent = std::path::PathBuf::from(std::env::var("NINI_AGENT_DIR").unwrap());
        write(&agent.join("AGENTS.md"), "GLOBAL-RULE");
        let cwd = root.join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        write(&cwd.join("AGENTS.md"), "PROJECT-RULE");
        let cfg = AppConfig::for_tool_selection();
        let (files, _diag, _errors) = load_context_files_for_run(&cwd, false, &cfg);
        assert_eq!(
            files.len(),
            1,
            "project rule must be withheld without trust"
        );
        assert_eq!(files[0].content, "GLOBAL-RULE");
    }

    /// `--approve` lets the project rule through.
    #[test]
    fn project_rule_loads_with_approve() {
        let (_g, root) = isolated("proj-approved");
        let agent = std::path::PathBuf::from(std::env::var("NINI_AGENT_DIR").unwrap());
        write(&agent.join("AGENTS.md"), "GLOBAL-RULE");
        let cwd = root.join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        write(&cwd.join("AGENTS.md"), "PROJECT-RULE");
        let mut cfg = AppConfig::for_tool_selection();
        cfg.trusted = true;
        let (files, _diag, _errors) = load_context_files_for_run(&cwd, true, &cfg);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].content, "GLOBAL-RULE");
        assert_eq!(files[1].content, "PROJECT-RULE");
    }

    /// `--no-context-files` disables everything.
    #[test]
    fn no_context_files_disables_everything() {
        let (_g, root) = isolated("disabled");
        let agent = std::path::PathBuf::from(std::env::var("NINI_AGENT_DIR").unwrap());
        write(&agent.join("AGENTS.md"), "GLOBAL-RULE");
        let cwd = root.join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        write(&cwd.join("AGENTS.md"), "PROJECT-RULE");
        let mut cfg = AppConfig::for_tool_selection();
        cfg.no_context_files = true;
        cfg.trusted = true;
        let (files, _diag, errors) = load_context_files_for_run(&cwd, true, &cfg);
        assert!(files.is_empty());
        assert!(errors.is_empty());
    }

    /// `--context-file` injects a named file regardless of trust.
    #[test]
    fn explicit_context_file_injects_regardless_of_trust() {
        let (_g, root) = isolated("explicit");
        let extra = root.join("extra-rules.md");
        write(&extra, "EXTRA-RULE");
        let cwd = root.join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        let mut cfg = AppConfig::for_tool_selection();
        cfg.context_file_paths.push(extra.clone());
        let (files, diag, _errors) = load_context_files_for_run(&cwd, false, &cfg);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].content, "EXTRA-RULE");
        assert!(diag.iter().any(|d| d.contains("(explicit)")));
    }
}

#[cfg(test)]
mod startup_backend_tests {
    //! v1.2: `settings.default_model` 是主力模型的单一真源，TUI 启动必须与
    //! ACP 路径用同一条规则解析它。此前该字段在 TUI 里只写不读（`/model`
    //! 切换会写回它），裸启动回退到内置占位默认。
    //!
    //! v1.3（fixture 显式 opt-in）：fixture（mock）只能由用户**显式请求**
    //! （`--provider fixture` / `NINI_PROVIDER=fixture`）生效；未指定且
    //! settings 无 provider 时返回**空串**（unconfigured），由调用方报错，
    //! 绝不静默 mock。
    //!
    //! 本模块锁规则本身：显式参数优先，未指定回落 `default_model` 两半，
    //! 解析不到 → unconfigured。

    use super::resolve_startup_backend;
    use crate::DEFAULT_MODEL;
    use nini_core::settings::Settings;

    fn settings_with(default_model: Option<&str>) -> Settings {
        Settings {
            default_model: default_model.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn explicit_flags_beat_default_model() {
        // 用户本次的问题场景：带显式 --provider/--model 启动时，
        // settings 里的主力模型不得覆盖它。
        let s = settings_with(Some(
            "local-dsv4pro/DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic",
        ));
        let (p, m) = resolve_startup_backend("xfyun", "spark-x2.6", &s);
        assert_eq!(p, "xfyun");
        assert_eq!(m, "spark-x2.6");
    }

    #[test]
    fn defaults_take_default_model_halves() {
        // 裸启动（cli_provider 未指定）：provider/model 两半都取自 default_model。
        let s = settings_with(Some(
            "local-dsv4pro/DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic",
        ));
        let (p, m) = resolve_startup_backend("", DEFAULT_MODEL, &s);
        assert_eq!(p, "local-dsv4pro");
        assert_eq!(m, "DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic");
    }

    #[test]
    fn no_default_model_is_unconfigured() {
        // 未指定 provider 且 settings 无配置 → unconfigured（空串），
        // 不是静默 fixture。
        let s = settings_with(None);
        let (p, m) = resolve_startup_backend("", DEFAULT_MODEL, &s);
        assert_eq!(p, "");
        assert_eq!(m, DEFAULT_MODEL);
    }

    #[test]
    fn bare_model_id_leaves_provider_unconfigured() {
        // default_model 不带斜杠：只换模型，provider 仍 unconfigured。
        let s = settings_with(Some("mimo-v2.6-flash"));
        let (p, m) = resolve_startup_backend("", DEFAULT_MODEL, &s);
        assert_eq!(p, "");
        assert_eq!(m, "mimo-v2.6-flash");
    }

    #[test]
    fn explicit_provider_with_default_model_model() {
        // 显式 provider + 默认模型：provider 用 cli 的，模型用 settings 的。
        let s = settings_with(Some(
            "local-dsv4pro/DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic",
        ));
        let (p, m) = resolve_startup_backend("xfyun", DEFAULT_MODEL, &s);
        assert_eq!(p, "xfyun");
        assert_eq!(m, "DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic");
    }

    #[test]
    fn blank_default_model_is_ignored() {
        // 空白 default_model 视同无配置：未指定 provider → unconfigured。
        let s = settings_with(Some("   "));
        let (p, m) = resolve_startup_backend("", DEFAULT_MODEL, &s);
        assert_eq!(p, "");
        assert_eq!(m, DEFAULT_MODEL);
    }

    #[test]
    fn explicit_fixture_is_opt_in_and_beats_settings() {
        // 显式 --provider fixture：mock 是用户点名要的，settings 不得覆盖。
        let s = settings_with(Some("xfyun/spark-x2.6"));
        let (p, m) = resolve_startup_backend("fixture", DEFAULT_MODEL, &s);
        assert_eq!(p, "fixture");
        assert_eq!(m, "spark-x2.6");
    }

    #[test]
    fn empty_cli_provider_takes_settings_provider_field() {
        // 未指定时，settings 的独立 `provider` 字段也是解析来源之一。
        let mut s = settings_with(None);
        s.provider = Some("xfyun".to_string());
        let (p, m) = resolve_startup_backend("", DEFAULT_MODEL, &s);
        assert_eq!(p, "xfyun");
        assert_eq!(m, DEFAULT_MODEL);
    }

    #[test]
    fn explicit_real_provider_is_kept_without_settings() {
        // 显式真实 provider 在 settings 无任何配置时依然保留，
        // 不会被解析成 unconfigured。
        let s = settings_with(None);
        let (p, m) = resolve_startup_backend("xfyun", "spark-x2.6", &s);
        assert_eq!(p, "xfyun");
        assert_eq!(m, "spark-x2.6");
    }
}
