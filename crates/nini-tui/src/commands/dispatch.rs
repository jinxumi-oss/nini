//! v0.8.3: Dispatch + per-command implementation helpers.
//!
//! invariant: fe56543d —— 声明本文件守住了哪几条历史不变量。
//! invariant: cc2e35ff —— 同一批修复里的「不许谎报字节数」。
//! 该标注让 scripts/invariants.py 认出这些断言；词法重叠看不出它们，
//! 真正的证据是 docs/invariant-verification.md 里的注入-观察记录。
//!
//! `dispatch()` is the public entry — it routes `CommandId` to the
//! matching `cmd_xxx()` private helper below. Each helper is a pure
//! function over `&mut AppState` (and optionally `&mut SettingsManager`
//! for commands that persist). Each helper has unit tests in this
//! module.

use crate::commands::{build_status_lines, render_transcript_html};
use crate::settings::SettingsManager;
use crate::state::{AppState, RunMode, TranscriptLine};
use std::sync::Arc;

use super::registry::CommandId;
use super::result::CommandResult;

/// Dispatch a slash command. Pure function — mutates `state` in place.
///
/// `args` is the raw input after the command name (whitespace-trimmed).
/// For commands without an `argument_hint`, `args` should be empty.
/// `settings` is used for commands that persist to ~/.nini/agent/settings.json
/// (e.g., /model, /thinking). Pass `&mut SettingsManager::default()` if persistence
/// is not needed.
pub fn dispatch(
    state: &mut AppState,
    settings: &mut SettingsManager,
    id: CommandId,
    args: &str,
) -> CommandResult {
    let args = args.trim();
    match id {
        CommandId::Settings => cmd_settings(state, settings, args),
        CommandId::Model => cmd_model(state, settings, args),
        CommandId::Tree => cmd_tree(state, settings, args),
        CommandId::Thinking => cmd_thinking(state, settings, args),
        CommandId::ScopedModels => cmd_scoped_models(state, settings, args),
        CommandId::Export => cmd_export(state, settings, args),
        CommandId::Import => cmd_import(state, settings, args),
        CommandId::Copy => cmd_copy(state, settings, args),
        CommandId::Name => cmd_name(state, settings, args),
        CommandId::Session => cmd_session(state, settings, args),
        CommandId::Changelog => cmd_changelog(state, settings, args),
        CommandId::Fork => cmd_fork(state, settings, args),
        CommandId::Clone => cmd_clone(state, settings, args),
        CommandId::Trust => cmd_trust(state, settings, args),
        CommandId::Login => cmd_login(state, settings, args),
        CommandId::Logout => cmd_logout(state, settings, args),
        CommandId::New => cmd_new(state, settings, args),
        CommandId::Compact => cmd_compact(state, settings, args),
        CommandId::Resume => cmd_resume(state, settings, args),
        CommandId::Prompt => cmd_prompt(state, settings, args),
        CommandId::Reload => cmd_reload(state, settings, args),
        CommandId::Quit => cmd_quit(state, settings, args),
        CommandId::Help => cmd_help(state, settings, args),
        CommandId::Debug => cmd_debug(state, settings, args),
        CommandId::Status => cmd_status(state, settings, args),
        CommandId::Editor => cmd_editor(state, settings, args),
        CommandId::Hotkeys => cmd_hotkeys(state, settings, args),
        CommandId::Share => cmd_share(state, settings, args),
        // `/workflow` 是异步长任务（多岗位模型调用），由 runtime 的 Enter
        // 路径拦截后 spawn 到后台执行，不走同步 dispatch。这里仅作占位，
        // 防止 match 不穷尽；若走到这里说明调用点漏了拦截。
        CommandId::Workflow => {
            CommandResult::error("/workflow 需要异步执行，请在输入框提交（而非直接调用 dispatch）")
        }
    }
}

// =================================================================
// Per-command implementations (one fn per CommandId arm)
// =================================================================

fn cmd_settings(
    state: &mut AppState,
    _settings: &mut SettingsManager,
    _args: &str,
) -> CommandResult {
    // Display current settings (mock until real settings UI is wired).
    let lines = vec![
        "Settings (read-only)".to_string(),
        format!("  model:     {}", state.model_state.model),
        format!(
            "  session:   {}",
            state
                .session_state
                .session_id
                .as_deref()
                .unwrap_or("(none)")
        ),
        format!("  status:    {:?}", state.run_state.mode),
    ];
    CommandResult::output(lines)
}

fn cmd_model(state: &mut AppState, settings: &mut SettingsManager, args: &str) -> CommandResult {
    // /model <provider/model> — set the model for the next turn.
    if args.is_empty() {
        return CommandResult::output(vec![
            "Usage: /model <provider/model>".to_string(),
            format!("Current model: {}", state.model_state.model),
        ]);
    }
    // `set_model` (not a direct assignment) so that the provider
    // fallback stays visible: with no provider, the model name is a
    // lie, and `/model` must not make the status bar look normal
    // again.
    state.set_model(args);
    settings.set_default_model(args);
    state.push_assistant(format!("(model set to {})", args));
    state.push_divider();
    CommandResult::output(vec![format!("model → {args}")])
}

fn cmd_tree(state: &mut AppState, _settings: &mut SettingsManager, _args: &str) -> CommandResult {
    // /tree — print the session tree (or build one from the
    // current session if no tree is persisted).
    //
    // Pi's /tree opens an interactive picker; nini v1 renders
    // an ASCII tree in the transcript (the runtime can promote
    // it to a selector when the picker lands).
    use nini_session::tree::SessionTree;
    // Read the current session file (if any) and build a tree
    // from its entries. Fall back to an empty tree if there's
    // no session yet.
    let entries: Vec<nini_core::entries::SessionEntry> =
        if let Some(path) = &state.session_state.session_path {
            let raw = std::fs::read_to_string(path).unwrap_or_default();
            raw.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        } else {
            Vec::new()
        };
    let tree = SessionTree::from_entries(&entries);
    let main_path = tree.main_path();
    let mut out: Vec<String> = Vec::new();
    out.push(format!(
        "session tree: {} entries, main path: {} nodes",
        tree.len(),
        main_path.len()
    ));
    if main_path.is_empty() {
        out.push("(empty — use /new to start a session)".to_string());
    } else {
        for (i, id) in main_path.iter().enumerate() {
            // This asked the tree two questions - the node's path to its
            // root, and whether it has descendants - and then answered
            // both with `map(|_| String::new())`. The label came out empty
            // every time and was discarded on the next line regardless.
            // What is worth showing beside a spine node is whether the
            // conversation forked there.
            let branches = tree.descendants(id).len();
            let label = match branches {
                0 => String::new(),
                1 => "  (1 branch)".to_string(),
                n => format!("  ({n} branches)"),
            };
            out.push(format!("  {:>3}. {id}{label}", i + 1));
        }
        // Show non-main branches (descendants of nodes not in the main path).
        let in_main: std::collections::HashSet<&String> = main_path.iter().collect();
        let mut branch_count = 0;
        // Walk the whole tree once from the root of the spine and list only
        // the nodes that leave it. Iterating `descendants` of every spine
        // node separately re-visits each node once per ancestor, so the
        // same branch was counted as many times as it was deep.
        let mut printed: std::collections::HashSet<String> = std::collections::HashSet::new();
        let spine_roots: Vec<String> = tree
            .roots()
            .iter()
            .filter(|r| in_main.contains(*r))
            .cloned()
            .collect();
        for root in &spine_roots {
            for node in tree.descendants(root) {
                if in_main.contains(&node) {
                    // On the spine: already listed above, with its branch
                    // count.
                    continue;
                }
                if printed.insert(node.clone()) {
                    branch_count += 1;
                    out.push(format!("       └─ {node} (branch {branch_count})"));
                }
            }
        }
        if branch_count == 0 {
            out.push("(no branches — current session is linear)".to_string());
        }
    }
    state.push_assistant(format!("[tree] {} entries, {} branches", tree.len(), {
        let mc = tree.main_path().len();
        if mc > 0 {
            tree.len().saturating_sub(mc).to_string()
        } else {
            "0".to_string()
        }
    }));
    state.push_divider();
    CommandResult::output(out)
}

fn cmd_thinking(state: &mut AppState, settings: &mut SettingsManager, args: &str) -> CommandResult {
    // /thinking <off|minimal|low|medium|high|xhigh|max>
    let valid = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
    if args.is_empty() || !valid.contains(&args) {
        return CommandResult::output(vec![format!("Usage: /thinking <{}>", valid.join("|"))]);
    }
    settings.set_default_thinking_level(args);
    // Written but never flushed, so `/thinking high` was gone the moment
    // nini exited. `settings` here is the manager the runtime loaded from
    // the real file, so flushing keeps the user's other settings.
    if let Err(e) = settings.flush() {
        state.push_assistant(format!("(thinking level set for this session only: {e})"));
        state.push_divider();
        return CommandResult::output(vec![format!("thinking → {args} (not saved)")]);
    }
    state.push_assistant(format!("(thinking level: {args})"));
    state.push_divider();
    CommandResult::output(vec![format!("thinking → {args}")])
}

fn cmd_scoped_models(
    state: &mut AppState,
    settings: &mut SettingsManager,
    args: &str,
) -> CommandResult {
    // /scoped-models [add|remove <model>|list|clear]
    // Mirrors Pi's per-model scoped-models config. Lets the user
    // curate which models are eligible for Ctrl+P cycling. The
    // cycle list lives in `state.model_state.models_cycle`.
    let parts: Vec<&str> = args.split_whitespace().collect();
    let sub = parts.first().copied().unwrap_or("list");
    match sub {
        "add" if parts.len() >= 2 => {
            let m = parts[1].to_string();
            if !state.model_state.models_cycle.iter().any(|x| x == &m) {
                state.model_state.models_cycle.push(m.clone());
            }
            let _ = settings.flush(); // persist after cycle change
            state.push_assistant(format!("[scoped-models] added {m}"));
            state.push_divider();
            let mut out = vec![
                format!("added {m} to cycle"),
                format!("cycle ({} models):", state.model_state.models_cycle.len()),
            ];
            for cm in &state.model_state.models_cycle {
                out.push(format!("  - {cm}"));
            }
            CommandResult::output(out)
        }
        "remove" if parts.len() >= 2 => {
            let m = parts[1];
            let before = state.model_state.models_cycle.len();
            state.model_state.models_cycle.retain(|x| x != m);
            let removed = before - state.model_state.models_cycle.len();
            let _ = settings.flush();
            state.push_assistant(format!("[scoped-models] removed {} model(s)", removed));
            state.push_divider();
            CommandResult::output(vec![format!("removed {removed} matching {m}")])
        }
        "clear" => {
            state.model_state.models_cycle.clear();
            state.model_state.models_cycle_idx = None;
            let _ = settings.flush();
            state.push_assistant("[scoped-models] cleared all".to_string());
            state.push_divider();
            CommandResult::output(vec!["cleared cycle".to_string()])
        }
        _ => {
            // list (default)
            let mut out: Vec<String> = vec![
                format!(
                    "Ctrl+P cycling scope ({} models)",
                    state.model_state.models_cycle.len()
                ),
                "".to_string(),
            ];
            if state.model_state.models_cycle.is_empty() {
                out.push("(empty — use `/scoped-models add <model>`)".to_string());
                out.push(String::new());
                out.push("Examples:".to_string());
                out.push("  /scoped-models add anthropic/claude-opus-4-7".to_string());
                out.push("  /scoped-models add openai/gpt-5".to_string());
                out.push("  /scoped-models clear".to_string());
            } else {
                for (i, m) in state.model_state.models_cycle.iter().enumerate() {
                    let marker = if Some(i) == state.model_state.models_cycle_idx {
                        "→ "
                    } else {
                        "  "
                    };
                    out.push(format!("{marker}{m}"));
                }
            }
            CommandResult::output(out)
        }
    }
}

fn cmd_export(state: &mut AppState, _settings: &mut SettingsManager, args: &str) -> CommandResult {
    // v0.10.8 (B1b)：**认路径**。
    //
    // Pi 的 `/export` 描述明写「(HTML default, or specify path: .html/.jsonl)」，
    // 而 nini 此前**声明了这个参数却完全不用它**（签名是 `_args`）——用户看到
    // 提示以为能指定文件，实际上文件总被丢进 exports 目录。
    // 「声明了参数但实现不用」正是差距 B1b 记的那一类。
    //
    // 现在：给了路径就写到那个路径（.html 写 HTML，.jsonl 写会话 JSONL）；
    // 没给路径就保持原样（exports 目录 + HTML）。
    //
    // v0.16：**认 `--include-thinking`**。
    //
    // 导出器里那句注释写着「Users can re-export with --include-thinking if
    // they want it」——**而这个 flag 从来不存在**（全仓 grep `include-thinking`
    // 只命中那条注释自己）。于是：注释在承诺一个用户敲不出来的选项，而导出
    // 物**永远**丢掉 thinking 内容。Pi 0.85.1 的导出**保留** thinking。
    //
    // 现在 flag 真的存在：`/export --include-thinking`（可以与路径同时给，
    // 顺序随意）。
    let mut include_thinking = false;
    let mut requested = String::new();
    for token in args.split_whitespace() {
        if token == "--include-thinking" {
            include_thinking = true;
        } else if requested.is_empty() {
            requested = token.to_string();
        } else {
            // 第二个非 flag 参数：多出来的路径没有意义（Pi 的 `/export` 也只
            // 认一个路径），说清楚比默默丢掉好。
            return CommandResult::output(vec![format!(
                "(unexpected extra argument `{token}` — /export takes one path and \
                 the flag --include-thinking)"
            )]);
        }
    }
    let requested = requested.as_str();
    if !requested.is_empty() {
        let target = std::path::PathBuf::from(requested);
        let ext = target
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match ext.as_str() {
            "html" | "htm" => {
                let html = render_transcript_html(&state.transcript_state.lines, include_thinking);
                return match std::fs::write(&target, html) {
                    Ok(()) => CommandResult::output(vec![format!(
                        "exported transcript to {}",
                        target.display()
                    )]),
                    Err(e) => CommandResult::output(vec![format!(
                        "(failed to write {}: {e})",
                        target.display()
                    )]),
                };
            }
            "jsonl" => {
                // 会话 JSONL：Pi 的会话格式（nini 写的就是它）。
                let Some(session) = state.session_state.session.as_ref() else {
                    return CommandResult::output(vec![
                        "(no session to export — the session is not recorded)".to_string(),
                    ]);
                };
                let snapshot = crate::state::lock_session(session).clone();
                return match snapshot.write_to_file(&target) {
                    Ok(()) => CommandResult::output(vec![format!(
                        "exported session to {}",
                        target.display()
                    )]),
                    Err(e) => CommandResult::output(vec![format!(
                        "(failed to write {}: {e})",
                        target.display()
                    )]),
                };
            }
            _ => {
                return CommandResult::output(vec![format!(
                    "(unsupported export target `{requested}` — use .html or .jsonl)"
                )]);
            }
        }
    }

    // A minimal HTML snapshot of the transcript, into the agent directory.
    let html = render_transcript_html(&state.transcript_state.lines, include_thinking);
    let dir = nini_core::paths::exports_dir();
    let path = match dir {
        Some(d) => {
            let _ = std::fs::create_dir_all(&d);
            // Filename: session-{ts_us}-{pid}-{tid}.html
            // Microsecond + pid + tid ensures parallel-safe unique
            // filenames even when two threads write in the
            // same microsecond (cargo test --test-threads>1).
            let ts = chrono::Utc::now().format("%Y%m%d-%H%M%S-%6f");
            let pid = std::process::id();
            // Use a thread-id fallback: std::thread::current().id()
            // returns a non-Hash ThreadId; format its debug repr
            // (e.g. "ThreadId(N)") which is process-unique.
            let tid = format!("{:?}", std::thread::current().id())
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect::<String>();
            let p = d.join(format!("session-{ts}-{pid}-t{tid}.html"));
            if std::fs::write(&p, &html).is_ok() {
                p.display().to_string()
            } else {
                format!("(failed to write {})", p.display())
            }
        }
        None => format!(
            "(no session directory — set {} or HOME — skipped)",
            nini_core::paths::ENV_AGENT_DIR
        ),
    };
    state.push_assistant(format!("(exported session to {path})"));
    state.push_divider();
    let mut out = vec![format!("export → {path}")];
    // `/export <path>` silently dropped its path argument. That is the same
    // defect as `--export <path>` in the CLI, and the fix is the same: say so.
    // A user who typed a path and got no file will look in the wrong place,
    // then in their shell history, then conclude nini lost the export.
    if !args.trim().is_empty() {
        let dest = nini_core::paths::exports_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| "(no session directory)".to_string());
        out.push(format!(
            "note: the path argument `{}` is not honoured — /export renders the \
             transcript and always writes to {dest} (the CLI's --export is refused \
             for the same reason)",
            args.trim()
        ));
    }
    CommandResult::output(out)
}

fn cmd_import(state: &mut AppState, _settings: &mut SettingsManager, args: &str) -> CommandResult {
    // /import <path-to-jsonl>
    // Reads a Pi-compatible JSONL session file, parses each
    // entry, and starts a new in-memory session from it. The
    // current transcript is replaced with the imported
    // transcript (capped at 1000 lines to avoid OOM).
    use nini_core::entries::SessionEntry as SE;
    let path_str = args.trim();
    if path_str.is_empty() {
        return CommandResult::output(vec![
            "import <path-to-jsonl> — load a Pi-compatible session file".to_string(),
            "examples:".to_string(),
            // The second example is the one that matters. The first was
            // changed from `~/.pi/...` to `~/.nini/...` by a blanket
            // string replace in R3, which made it self-referential:
            // importing a session from the directory it is already in.
            // Reading a Pi-written session is exactly what the unchanged
            // JSONL schema is for, and this line was its only in-product
            // documentation.
            "  /import ~/.pi/agent/sessions/<project>/20260101-120000-abcd.jsonl".to_string(),
            "  /import ./my-session.jsonl".to_string(),
        ]);
    }
    let path = std::path::PathBuf::from(path_str);
    let raw = match std::fs::read_to_string(&path) {
        Ok(r) => r,
        Err(e) => {
            return CommandResult::output(vec![format!("import: read failed: {e}")]);
        }
    };
    let mut entries: Vec<SE> = Vec::new();
    let mut skipped = 0usize;
    for (i, line) in raw.lines().enumerate() {
        if i >= 1000 {
            skipped += 1;
            continue;
        }
        match serde_json::from_str::<SE>(line) {
            Ok(e) => entries.push(e),
            Err(_) => skipped += 1,
        }
    }
    let mut out = vec![format!(
        "imported {} entries from {} (skipped {skipped} malformed)",
        entries.len(),
        path.display()
    )];
    // Find a session-info entry (carries session name) and set
    // the session id + path. nini's JSONL v3 format doesn't have
    // a SessionHeader variant; metadata is in SessionInfo entries.
    if let Some(info) = entries.iter().find_map(|e| match e {
        SE::SessionInfo(i) => Some(i),
        _ => None,
    }) {
        state.session_state.session_id = Some(info.id.clone());
        out.push(format!("session name: {}", info.name));
    }
    // Populate transcript from message entries.
    use nini_core::entries::StringOrContentBlocks;
    let mut new_transcript = Vec::new();
    for e in entries.iter() {
        let SE::Message(m) = e else { continue };
        match &m.message {
            nini_core::entries::AgentMessage::User(u) => {
                let text = match &u.content {
                    StringOrContentBlocks::String(s) => s.clone(),
                    StringOrContentBlocks::Blocks(bl) => bl
                        .iter()
                        .filter_map(|b| match b {
                            nini_core::entries::ContentBlock::Text { text } => Some(text.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join(""),
                };
                new_transcript.push(TranscriptLine::User(text));
            }
            nini_core::entries::AgentMessage::Assistant(a) => {
                let text = a
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        nini_core::entries::ContentBlock::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("");
                if !text.is_empty() {
                    new_transcript.push(TranscriptLine::AssistantText(text));
                }
            }
            _ => {}
        }
    }
    let imported_count = new_transcript.len();
    Arc::make_mut(&mut state.transcript_state).lines = new_transcript;
    state.run_state.tokens = Default::default();
    state.push_assistant(format!(
        "[import] {} transcript entries ({} skipped)",
        imported_count, skipped
    ));
    state.push_divider();
    out.push(format!("transcript: {imported_count} entries"));
    CommandResult::output(out)
}

/// What a `/copy` attempt actually achieved.
///
/// v0.9.2 (P0-4): extracted so both branches are unit-testable without a
/// real clipboard. CI has none, which is exactly why the old unconditional
/// `Ok(())` stub survived 937 green tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyOutcome {
    /// The text really is on the system clipboard.
    Clipboard { bytes: usize },
    /// No clipboard was reachable, so the text went into the transcript
    /// instead — the only place a reader can see it that the TUI owns.
    Transcript { bytes: usize, reason: String },
}

/// Map a clipboard attempt onto what we can honestly claim.
fn classify_copy(msg: &str, res: Result<(), String>) -> CopyOutcome {
    match res {
        Ok(()) => CopyOutcome::Clipboard { bytes: msg.len() },
        Err(reason) => CopyOutcome::Transcript {
            bytes: msg.len(),
            reason,
        },
    }
}

/// How much of a fallback message the transcript gets.
///
/// A notice is a row, not a document: the reader can see the beginning
/// of the answer and is told where the rest is.
const NOTICE_MAX_CHARS: usize = 400;

/// The message as a notice may show it: the head, cut at a character
/// boundary, with a pointer to the rest.
fn truncate_for_notice(msg: &str) -> String {
    if msg.chars().count() <= NOTICE_MAX_CHARS {
        return msg.to_string();
    }
    let cut: String = msg.chars().take(NOTICE_MAX_CHARS).collect();
    format!(
        "{cut}\n… ({} more characters — the full text is in /export)",
        msg.chars().count() - NOTICE_MAX_CHARS
    )
}

/// What to say when the clipboard could not be reached.
///
/// Every word of it has to be true. It used to say "copied 3482 bytes to
/// the transcript" — 3482 being the length of the *source* message,
/// while the transcript received a truncated copy of it — and to point
/// at `/export` for the full text, which is only true because the
/// assistant's own turn is in the transcript anyway.
fn copy_fallback_message(reason: &str) -> String {
    format!(
        "(clipboard unavailable: {reason}) — the message is in the transcript above; \
         the full text is in /export"
    )
}

fn cmd_copy(state: &mut AppState, _settings: &mut SettingsManager, _args: &str) -> CommandResult {
    // Copy the last assistant message to the system clipboard.
    // If no clipboard is reachable (headless, no $DISPLAY), print to
    // stdout instead and SAY SO — v0.9.2 (P0-4) fixed this reporting a
    // copy that never happened.
    let last_assistant = state
        .transcript_state
        .lines
        .iter()
        .rev()
        .find_map(|l| match l {
            TranscriptLine::AssistantText(s) => Some(s.clone()),
            _ => None,
        });
    match last_assistant {
        Some(msg) => match classify_copy(&msg, crate::clipboard::copy(&msg)) {
            CopyOutcome::Clipboard { bytes } => {
                CommandResult::output(vec![format!("(copied {bytes} bytes to clipboard)")])
            }
            CopyOutcome::Transcript { bytes, reason } => {
                // Fallback: put the text where the reader can see it.
                // It used to be `println!`, which writes to stdout —
                // the alternate screen the TUI is painting — so the
                // message landed on top of the frame and read as
                // garbage. A transcript notice says what it is.
                //
                // The reason is surfaced verbatim so a Wayland-permissions
                // failure is distinguishable from a headless run.
                //
                // The text is **truncated**: a 200 KB answer would be
                // 200 KB of transcript — every line rendered, indexed
                // for search, and written into the HTML export, for a
                // fallback whose whole purpose is to show the user
                // something they can copy from somewhere better.
                state.push_notice(truncate_for_notice(&msg));
                // What is true, and nothing more: the clipboard was not
                // reachable, the head of the message is in the notice
                // above, and the whole message is in the transcript (the
                // assistant's own turn) and in `/export`.
                //
                // It used to say "copied N bytes to the transcript" — N
                // being the length of the *source* message, while the
                // transcript got a truncated copy of it. A byte count
                // that describes something else is a lie in a
                // diagnostic.
                let _ = bytes;
                CommandResult::output(vec![copy_fallback_message(&reason)])
            }
        },
        None => CommandResult::output(vec!["(no assistant message to copy)".to_string()]),
    }
}

fn cmd_name(state: &mut AppState, _settings: &mut SettingsManager, args: &str) -> CommandResult {
    if args.is_empty() {
        return CommandResult::output(vec!["Usage: /name <session name>".to_string()]);
    }
    // v1: store in status. Real impl persists via session metadata.
    state.run_state.status = format!("name: {args}");
    state.push_assistant(format!("(session name: {args})"));
    state.push_divider();
    CommandResult::output(vec![format!("name → {args}")])
}

fn cmd_session(
    state: &mut AppState,
    _settings: &mut SettingsManager,
    _args: &str,
) -> CommandResult {
    let lines = vec![
        format!(
            "session_id: {} ({})",
            state
                .session_state
                .session_id
                .as_deref()
                .unwrap_or("(none)"),
            state
                .session_state
                .session_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "no file".to_string()),
        ),
        format!("model:      {}", state.model_state.model),
        format!("mode:       {:?}", state.run_state.mode),
        format!("transcript: {} lines", state.transcript_state.lines.len()),
        format!(
            "tokens:     in={} out={}",
            state.run_state.tokens.input, state.run_state.tokens.output
        ),
    ];
    CommandResult::output(lines)
}

fn cmd_changelog(
    state: &mut AppState,
    _settings: &mut SettingsManager,
    _args: &str,
) -> CommandResult {
    // Read the project CHANGELOG.md and return the [Unreleased]
    // section plus the latest released version's section. Falls
    // back to a one-line note if the file is missing.
    let path = std::path::Path::new("CHANGELOG.md");
    let body = std::fs::read_to_string(path).unwrap_or_else(|_| {
        "(changelog — CHANGELOG.md not found in current directory)".to_string()
    });
    let mut lines: Vec<String> = Vec::new();
    let mut current_section: Option<String> = None;
    let mut section_count = 0usize;
    // Emit: the file header (first 6 lines) + [Unreleased] + last
    // released version. Cap at 80 lines to avoid flooding the
    // transcript with the full history.
    for line in body.lines().take(6) {
        lines.push(line.to_string());
    }
    for line in body.lines() {
        if line.starts_with("## [") {
            if section_count >= 2 {
                break;
            }
            current_section = Some(line.to_string());
            lines.push(String::new()); // separator
            lines.push(line.to_string());
            section_count += 1;
        } else if current_section.is_some() {
            lines.push(line.to_string());
            if lines.len() > 80 {
                lines.push("…(truncated)".to_string());
                break;
            }
        }
    }
    if lines.is_empty() {
        lines.push("(changelog empty)".to_string());
    }
    // Echo into transcript so the user can scroll back.
    for l in &lines {
        if !l.is_empty() {
            state.push_assistant(format!("[changelog] {l}"));
        }
    }
    state.push_divider();
    CommandResult::output(lines)
}

/// 把 fork 出来的分支写成新的 session 文件，**并切过去**。
///
/// `/fork` 与 `/clone` 共用这一条链路：写文件 → `state.session_load(path)`。
/// 之前 `/clone` 只复制了一份 JSONL 却没有切换当前会话（产物有了，当前
/// 会话还在原地），用户还得自己 `/resume` —— 做了一半。
fn write_branch_and_load(
    state: &mut AppState,
    forked: &nini_session::Session,
) -> Result<std::path::PathBuf, String> {
    let parent_path = state.session_state.session_path.clone();
    let dir = nini_core::paths::sessions_dir().or_else(|| {
        parent_path
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    });
    let Some(dir) = dir else {
        return Err("no session directory — this session was never persisted".to_string());
    };
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = nini_session::fork_path_for(&dir, &forked.header);
    forked.write_to_file(&path).map_err(|e| e.to_string())?;
    state
        .session_load(path.clone())
        .map_err(|e| e.to_string())?;
    Ok(path)
}

fn cmd_fork(state: &mut AppState, _settings: &mut SettingsManager, args: &str) -> CommandResult {
    // /fork [n]
    //
    // v0.10 (fix): this used to copy `transcript_state.lines[..cut_at]`
    // into a local variable and print how many entries it kept. No session
    // was created, no entry tree was touched, and the "branch" existed only
    // as the text of one line in the current transcript. Consequences:
    //
    //   * the branch could not be resumed — there was no file;
    //   * `/tree` had nothing to draw, because nothing branched;
    //   * the 585 lines in `branch_summary.rs` had no caller.
    //
    // Pi: `agent-session-runtime.ts:262` → `createBranchedSession(leafId)`
    // (`session-manager.ts:1412`), which writes a *new session file* whose
    // entries are the retained path, re-chained, under a header naming its
    // parent — and then replaces the live runtime with it.
    //
    // The fork points are read from the **session**, not the transcript:
    // the transcript is a rendering and can hold lines the session does not
    // (notices, dividers) or miss ones it does.
    let Some(session) = state.session_state.session.clone() else {
        return CommandResult::output(vec![
            "(fork: no active session — start one with /new first)".to_string(),
        ]);
    };

    let points = {
        // v0.10 (fix): was `try_lock` with a "(fork: the session is busy)"
        // message. The lock is never busy for longer than one append now
        // that the flush thread does its IO outside the critical section,
        // so the message could only ever have been a lie told to a user
        // mid-command.
        crate::state::lock_session(&session).fork_points()
    };

    // `/fork at N` keeps the N-th message (Pi's `position: "at"`);
    // plain `/fork N` branches before it and hands the text back, which is
    // Pi's default (`agent-session-runtime.ts:277-287`).
    // `at 2` is the inclusive form; the exact string `at` is the prefix of
    // a malformed invocation (`/fork at` with no index) and must fall
    // through to the listing rather than silently branching at nothing.
    let inclusive = args.trim() == "at 0" || args.trim().starts_with("at ");
    let selector = args
        .trim()
        .strip_prefix("at")
        .map(str::trim)
        .unwrap_or_else(|| args.trim());

    if selector.is_empty() {
        let mut out = vec![format!(
            "Fork points ({} user messages{}):",
            points.len(),
            if inclusive {
                ", keeping the chosen one"
            } else {
                ""
            }
        )];
        for p in &points {
            out.push(format!("  {}. \"{}\"", p.ordinal, p.preview));
        }
        out.push("(pass an index like /fork 2, or /fork at 2 to keep it)".to_string());
        return CommandResult::output(out);
    }

    let Ok(n) = selector.parse::<usize>() else {
        return CommandResult::output(vec![format!(
            "fork: '{}' is not a number — pass an index like /fork 2",
            selector
        )]);
    };
    // `n` is the number in the list the user just read, so it selects by
    // ordinal; the path position it maps to is what actually gets forked.
    let Some(point) = points.iter().find(|p| p.ordinal == n) else {
        return CommandResult::output(vec![format!(
            "fork: invalid index {n} (expected 1..={})",
            points.len()
        )]);
    };

    let forked = {
        let guard = crate::state::lock_session(&session);
        if inclusive {
            guard.fork_at_inclusive(point.position)
        } else {
            guard.fork_at(point.position)
        }
    };
    let forked = match forked {
        Ok(f) => f,
        Err(e) => {
            return CommandResult::output(vec![format!("(fork failed: {e})")]);
        }
    };

    // Pi writes the fork immediately when the retained path already contains
    // an assistant message, and defers otherwise (`session-manager.ts:1482`)
    // so a branch with no model output yet does not leave a header-only
    // file behind.
    let has_assistant = forked.entries.iter().any(|e| {
        matches!(
            e,
            nini_core::SessionEntry::Message(m)
                if matches!(m.message, nini_core::entries::AgentMessage::Assistant(_))
        )
    });
    // Without an assistant turn there is nothing yet worth listing, and
    // `session_load` on an empty branch would show an empty transcript.
    let _ = has_assistant;

    // 写分支文件 → 切过去（与 `/clone` 同一条链路）。
    match write_branch_and_load(state, &forked) {
        Ok(path) => {
            let mut out = vec![format!(
                "forked at user msg #{n} (\"{}\") — {} entries kept",
                point.preview,
                forked.entries.len()
            )];
            out.push(format!("new session: {}", path.display()));
            if !inclusive {
                out.push(format!(
                    "the message is back in the transcript history of the new \
                     branch; /resume lists both sessions"
                ));
            }
            CommandResult::output(out)
        }
        Err(e) => CommandResult::output(vec![format!("(fork failed: {e})")]),
    }
}

fn cmd_clone(state: &mut AppState, _settings: &mut SettingsManager, _args: &str) -> CommandResult {
    // /clone —— 对齐 Pi 的 `handleCloneCommand`
    // （references/pi-0.85.1/src/ui/interactive-mode.ts:5186）：
    //
    //   1. `getLeafId()` —— 取 session 树的**叶子**；没有就
    //      `showStatus("Nothing to clone yet")`；
    //   2. `runtimeHost.fork(leafId, { position: "at" })`；
    //   3. `editor.setText("")` —— **清空编辑器**；
    //   4. `showStatus("Cloned to new session")`。
    //
    // 之前 nini 的 `/clone` 只把 JSONL 复制一份就结束了：产物有了，
    // **当前会话没有切过去**，用户还得自己 `/resume` —— 做了一半。
    // 现在走的是与 `/fork` 同一条链路：fork-at-leaf → 写分支文件 →
    // `session_load` 切过去。
    let Some(session) = state.session_state.session.clone() else {
        return CommandResult::output(vec![
            "(clone: no active session — start one with /new first)".to_string(),
        ]);
    };

    // 叶子：session 树里最新那条 entry（`nini_session::tree::SessionTree`）。
    // nini 的 fork API 只能在**主链**上切，所以叶子若不在主链上
    // （会话里分过叉），退回主链自己的叶子。
    let (leaf_id, position) = {
        let guard = crate::state::lock_session(&session);
        let tree = nini_session::tree::SessionTree::from_entries(&guard.entries);
        let leaf_id = tree.main_path().last().cloned();
        let path = guard.get_path();
        let position = leaf_id
            .as_ref()
            .and_then(|id| path.iter().position(|e| e.id() == id))
            .map(|i| i + 1)
            .unwrap_or(path.len());
        (leaf_id, position)
    };
    if leaf_id.is_none() || position == 0 {
        return CommandResult::output(vec![
            "(clone: nothing to clone yet — this session has no entries)".to_string(),
        ]);
    }

    // fork-at-leaf：保留到叶子为止的整条链（Pi 的 `position: "at"`）。
    let forked = {
        let guard = crate::state::lock_session(&session);
        guard.fork_at_inclusive(position)
    };
    let forked = match forked {
        Ok(f) => f,
        Err(e) => return CommandResult::output(vec![format!("(clone failed: {e})")]),
    };

    // 写分支文件 → 切过去（当前会话变成新 session）。
    let new_path = match write_branch_and_load(state, &forked) {
        Ok(p) => p,
        Err(e) => return CommandResult::output(vec![format!("(clone failed: {e})")]),
    };

    // Pi: `editor.setText("")` —— clone 之后编辑器是空的。
    state.input.clear();

    // `session_load` 会按新会话重建 transcript，所以这条提示要放在切换之后。
    state.push_notice(format!("[clone] → {}", new_path.display()));
    state.push_divider();
    CommandResult::output(vec![
        "cloned to new session".to_string(),
        format!("new session: {}", new_path.display()),
    ])
}

fn cmd_trust(state: &mut AppState, _settings: &mut SettingsManager, args: &str) -> CommandResult {
    // /trust [trusted|distrust|ask|list|clear]
    // Persists a TrustDecision for the current working directory
    // in `~/.nini/agent/trust.json` (Pi-compatible).
    //
    // **Without an argument, `/trust` opens the trust selector** — the
    // same shape Pi has (`interactive-mode.ts#showTrustSelector`, wired
    // at `interactive-mode.ts#setupEditorSubmitHandler`'s `text === "/trust"`
    // arm). `selectors/trust.rs` already existed but nothing ever called
    // it: the command layer answered the no-argument case by *silently
    // marking the cwd trusted* (`sub = "trusted"` was the fallback), so a
    // user who typed `/trust` to look at their trust level got a
    // decision written instead of a question asked.
    //
    // The argument forms keep working exactly as before.
    if args.trim().is_empty() {
        state.push_assistant("(opening trust selector...)".to_string());
        state.push_divider();
        state.run_state.status = "open_selector:trust".to_string();
        return CommandResult::output(vec!["(opening trust selector...)".to_string()]);
    }
    use nini_core::project_trust::{ProjectTrustStore, TrustDecision};
    let parts: Vec<&str> = args.split_whitespace().collect();
    let sub = parts.first().copied().unwrap_or("trusted");
    let cwd = match std::env::current_dir() {
        Ok(p) => p.display().to_string(),
        Err(_) => "(unknown)".to_string(),
    };
    let store_path = ProjectTrustStore::default_path();
    let mut store = store_path
        .as_ref()
        .and_then(|p| ProjectTrustStore::load(p).ok())
        .unwrap_or_default();
    let decision = match sub {
        "trusted" | "trust" => Some(TrustDecision::Trusted),
        "distrust" | "distrusted" | "no" => Some(TrustDecision::Distrusted),
        "ask" => Some(TrustDecision::Ask),
        "list" => None,
        "clear" | "remove" => {
            store.clear(&cwd);
            if let Some(p) = &store_path {
                let _ = store.save(p);
            }
            state.push_assistant(format!("[trust] cleared cwd={cwd}"));
            state.push_divider();
            return CommandResult::output(vec![format!("cleared trust for {cwd}")]);
        }
        _ => None,
    };
    let mut out: Vec<String> = Vec::new();
    if let Some(d) = decision {
        store.set(&cwd, d);
        if let Some(p) = &store_path {
            if let Err(e) = store.save(p) {
                out.push(format!("(warning: save failed: {e})"));
            }
        } else {
            out.push("(warning: trust store path unavailable)".to_string());
        }
        let label = match d {
            TrustDecision::Trusted => "trusted",
            TrustDecision::Distrusted => "distrusted",
            TrustDecision::Ask => "ask each time",
            TrustDecision::Never => "never",
        };
        out.push(format!("cwd: {cwd}"));
        out.push(format!("decision: {label}"));
        state.push_assistant(format!("[trust] cwd={cwd} → {label}"));
    } else {
        // list (default)
        out.push(format!("Trust store (cwd: {cwd})"));
        match store.get(&cwd) {
            Some(d) => {
                let label = match d {
                    TrustDecision::Trusted => "trusted",
                    TrustDecision::Distrusted => "distrusted",
                    TrustDecision::Ask => "ask",
                    TrustDecision::Never => "never",
                };
                out.push(format!("  current: {label}"));
            }
            None => out.push("  current: (unset — defaults to ask)".to_string()),
        }
        out.push(String::new());
        out.push("usage:".to_string());
        out.push("  /trust             mark cwd as trusted".to_string());
        out.push("  /trust distrust    mark cwd as distrusted".to_string());
        out.push("  /trust ask         prompt every time".to_string());
        out.push("  /trust clear       remove trust decision".to_string());
    }
    state.push_divider();
    CommandResult::output(out)
}

fn cmd_login(_state: &mut AppState, _settings: &mut SettingsManager, args: &str) -> CommandResult {
    // /login <provider>
    // nini v1 doesn't run an OAuth/device-flow inside the TUI
    // (matching the README guidance to use env-var credentials).
    // Instead, /login prints the env var the user should set,
    // and verifies (without exposing the value) whether the
    // current shell has it.
    let provider_arg = args.trim().to_lowercase();
    // **清单来自 `nini_ai::provider_registry`**（R11）：这里原来写死了 10 个
    // provider，其中 `together` 在 `provider_factory` 里根本构造不出来 ——
    // 命令面在教用户用一个二进制会拒绝的名字。清单与实现同源，才不会再次漂移。
    let known: Vec<(&'static str, &'static str)> = nini_ai::provider_registry::all()
        .map(|e| (e.id, e.api_key_env))
        .collect();
    let matched: Vec<(&'static str, &'static str)> = if provider_arg.is_empty() {
        known.iter().map(|x| *x).collect()
    } else {
        known
            .iter()
            .filter(|(name, _)| *name == provider_arg.as_str())
            .map(|x| *x)
            .collect()
    };
    let mut out: Vec<String> = Vec::new();
    if matched.is_empty() {
        out.push(format!("login: unknown provider {provider_arg:?}"));
        out.push("known providers:".to_string());
        for (name, env) in &known {
            out.push(format!("  {name} → {env}"));
        }
    } else {
        out.push("nini v1 uses environment variables for credentials.".to_string());
        out.push(String::new());
        for (name, env) in &matched {
            let present = std::env::var_os(env)
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            let status = if present { "✓ set" } else { "✗ not set" };
            out.push(format!("{name}: {env}  {status}"));
        }
        // 有些 provider 还差一个 base URL —— 密钥之外必须给地址。
        for (name, _) in &matched {
            let Some(entry) = nini_ai::provider_registry::find(name) else {
                continue;
            };
            if !entry.needs_custom_base_url {
                continue;
            }
            // `openai-compat` 读的是 `OPENAI_BASE_URL`；其余按注册表的约定
            // `{PROVIDER}_BASE_URL`（也可写进 `models.json`）。
            let base_env = if entry.id == "openai-compat" {
                "OPENAI_BASE_URL".to_string()
            } else {
                format!("{}_BASE_URL", entry.id.to_uppercase().replace('-', "_"))
            };
            out.push(format!(
                "{name} also needs a base URL: set {base_env} (or put it in models.json)"
            ));
        }
        out.push(String::new());
        out.push("To set a credential, exit nini and run:".to_string());
        out.push("  export ANTHROPIC_API_KEY=sk-ant-...".to_string());
        out.push("then re-launch nini.".to_string());
    }
    CommandResult::output(out)
}

fn cmd_logout(state: &mut AppState, _settings: &mut SettingsManager, args: &str) -> CommandResult {
    // /logout [provider]
    //
    // v0.9.2 (P0-5): this USED TO claim to remove credentials. It only
    // ever called `std::env::var_os(env).is_some()` and then reported
    // "credentials unset in this session" — nothing was ever unset.
    //
    // The tempting one-liner here is `std::env::remove_var`. Do not do
    // it: the TUI is a multi-threaded tokio runtime, and `remove_var`
    // racing another thread's `var_os` is undefined behaviour, not just
    // a style problem. (On edition 2024 the compiler rejects it outright,
    // which is why the temptation is easy to fall for when the code is
    // moved to a newer edition.)
    //
    // What nini CAN do honestly: detect which keys are set and hand the
    // user the exact shell command to unset them. That is what this
    // does now.
    let provider_arg = args.trim();
    // 清单来自 `nini_ai::provider_registry`（与 `/login` 同源，R11）——
    // 之前这里写死的 10 个 provider 早于实现，会漂移。
    let known: Vec<(&'static str, &'static str)> = nini_ai::provider_registry::all()
        .map(|e| (e.id, e.api_key_env))
        .collect();
    // `openai` / `openai-responses` / `openai-compat` all map to the same
    // variable. v0.9.2 (P0-5): dedupe, or a bare `/logout` printed
    // "OPENAI_API_KEY" three times.
    let to_check: Vec<&str> = if provider_arg.is_empty() {
        let mut seen = std::collections::BTreeSet::new();
        known
            .iter()
            .map(|(_, env)| *env)
            .filter(|env| seen.insert(*env))
            .collect()
    } else {
        let p = provider_arg.to_lowercase();
        let mut seen = std::collections::BTreeSet::new();
        known
            .iter()
            .filter(|(name, _)| *name == p.as_str())
            .map(|(_, env)| *env)
            .filter(|env| seen.insert(*env))
            .collect()
    };
    if to_check.is_empty() {
        return CommandResult::output(vec![
            format!("logout: unknown provider {provider_arg:?}"),
            format!(
                "known: {}",
                known
                    .iter()
                    .map(|(name, _)| *name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ]);
    }
    let mut present: Vec<&str> = Vec::new();
    let mut already: Vec<&str> = Vec::new();
    for env in &to_check {
        // Presence check only. Note this reads nini's OWN environment,
        // which is the environment it was launched with.
        if std::env::var_os(env).is_some() {
            present.push(env);
        } else {
            already.push(env);
        }
    }

    let mut out = Vec::new();
    if present.is_empty() {
        out.push("no credentials set in nini's environment".to_string());
        out.push(String::new());
        out.push("nini reads API keys from environment variables and cannot".to_string());
        out.push("modify the environment of the shell that started it.".to_string());
    } else {
        out.push(format!(
            "nini cannot unset credentials in your shell ({} found).",
            present.len()
        ));
        out.push("Run this in the shell that launched nini, then restart nini:".to_string());
        out.push(String::new());
        for env in &present {
            out.push(format!("  unset {env}"));
        }
        out.push(String::new());
        out.push("(if you exported it in a profile, remove it there too)".to_string());
    }
    if !already.is_empty() {
        out.push(String::new());
        out.push(format!("already unset: {}", already.join(", ")));
    }
    state.push_assistant(format!(
        "[logout] present={}, already-unset={}",
        present.len(),
        already.len()
    ));
    state.push_divider();
    CommandResult::output(out)
}

fn cmd_new(state: &mut AppState, _settings: &mut SettingsManager, _args: &str) -> CommandResult {
    // Clear the transcript and create a fresh session.
    let prev_len = state.transcript_state.lines.len();
    // v0.8.9 (P1-5): reset the viewport along with the content — a
    // stale `scroll_offset` renders the fresh transcript as an empty
    // box until the user scrolls all the way back down.
    let ts = Arc::make_mut(&mut state.transcript_state);
    ts.lines.clear();
    ts.reset_view();
    // v0.8.9 (perf): the new session reuses the same line indices.
    state.invalidate_item_counts();
    state.run_state.tokens = Default::default();

    // Session file path: <agent dir>/sessions/<project>/<timestamp>_<suffix>.jsonl
    //
    // v0.10.8 (A5)：与**启动时**用的是同一个 helper（`paths::new_session_path`），
    // 否则 `/new` 与启动会造出两种命名的文件，`/resume` 的排序就乱了。
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    match nini_core::paths::new_session_path(&cwd) {
        Some(path) => state.session_init(path),
        // No `HOME` and no `NINI_AGENT_DIR`: run the conversation, record
        // nothing, and say so. The previous `unwrap_or_else(|| ".")` wrote
        // `./.nini/agent/sessions/...` into the user's project.
        None => {
            state.session_init_ephemeral();
            state.push_assistant(format!(
                "(not recorded — set {} to give nini a place to keep sessions)",
                nini_core::paths::ENV_AGENT_DIR
            ));
        }
    }

    state.push_assistant("(started new session)".to_string());
    state.push_divider();
    CommandResult::output(vec![format!(
        "new: cleared {} lines, session {}",
        prev_len,
        state.session_state.session_id.as_deref().unwrap_or("?")
    )])
}

fn cmd_compact(state: &mut AppState, settings: &mut SettingsManager, _args: &str) -> CommandResult {
    // A2: this used to drain the first half of the *transcript lines* at
    // `total / 2`, synthesise a numbered list of line previews, and put
    // that back into the transcript. No session write, no token budget, and
    // nothing the model would ever see - and its comment claimed it
    // "matches the algorithm used by the auto-compaction path", which it
    // did not. The same comment described the cut as `find_cut_point`,
    // which was never called from here.
    let keep = settings.get().keep_recent_tokens;
    match state.session_compact(keep) {
        Some(r) => {
            state.session_flush();
            CommandResult::output(vec![format!(
                "compacted: folded {} entries into a summary \
                 ({} tokens before); context now starts at {}",
                r.folded, r.tokens_before, r.first_kept_entry_id
            )])
        }
        None => CommandResult::output(vec![
            "compact: nothing to compact (session too small)".to_string()
        ]),
    }
}

fn cmd_resume(state: &mut AppState, _settings: &mut SettingsManager, args: &str) -> CommandResult {
    // /resume [n|query] — load a session by its number, or open the
    // interactive session picker.
    //
    // The picker and `/resume <n>` share one ordering
    // (`selectors::session::picker_order`), so a row number in the
    // picker and a number typed here mean the same session. It is Pi's
    // threaded order, not the raw listing: a fork sits under the session
    // it came from, and the number has to count the rows the user sees.
    //
    // "Looks like a number" is the test, not "parses as one": `/resume
    // 99999999999999999999` does not fit in a `usize`, and it used to
    // fall through to the picker, where it prefilled a filter that
    // matches nothing and never said the index was out of range. Same
    // for `/resume -1`. A number the user typed is an index they meant.
    let arg = args.trim();
    let numeric = !arg.is_empty()
        && (arg.chars().all(|c| c.is_ascii_digit())
            || (arg.len() > 1
                && (arg.starts_with('-') || arg.starts_with('+'))
                && arg[1..].chars().all(|c| c.is_ascii_digit())));
    if numeric {
        let entries = crate::selectors::session::picker_order();
        if entries.is_empty() {
            state.push_notice("No sessions found — they live in ~/.nini/agent/sessions/");
            return CommandResult::output(vec![]);
        }
        // A number that does not fit a `usize` is out of range by
        // definition, so it lands on the same branch as `0`.
        let idx = arg.parse::<usize>().unwrap_or(0);
        if idx == 0 || idx > entries.len() {
            // A notice, not a `CommandResult::error`: an error line is
            // rendered as `[command error] …` and written into the
            // session file by the runtime, and "there is no session 99"
            // is information, not a failure.
            state.push_notice(format!(
                "Invalid index {arg}. Available: 1–{}",
                entries.len()
            ));
            return CommandResult::output(vec![]);
        }
        let path = entries[idx - 1].clone();
        if let Err(e) = state.session_load(path.clone()) {
            return CommandResult::error(format!("Failed to load session: {e}"));
        }
        // v0.16 fix: the transcript is rebuilt *by* `session_load` — from
        // the session's live context, not its raw entries — and nothing
        // more is needed here. This command used to rebuild the transcript
        // by hand from `guard.entries`: it cleared the transcript and then
        // re-pushed every user/assistant message through `push_user` /
        // `push_assistant`, which
        //
        //   * kept only `ContentBlock::Text` blocks, so tool calls, tool
        //     results and bash executions vanished from the screen while
        //     staying in the session (a coding session resumed as prose),
        //   * was a strictly worse copy of what `session_load` had
        //     already built from the live context (the hand-built loop
        //     knew nothing of bash executions, failed turns or
        //     compaction summaries) — and it *overwrote* the good
        //     transcript with it, and
        //   * wrote the `(loaded session ...)` confirmation into the
        //     session as well, so it came back on the next `/resume` of
        //     this file as a phantom assistant turn.
        //
        // One block caused all three defects; deleting it is the fix,
        // not rewriting it.
        let session_id = state.session_state.session_id.clone().unwrap_or_default();
        // v0.8.9 (P2-9): say so when the history has a hole in it. The
        // reader is deliberately tolerant of malformed lines, but
        // tolerance the user cannot see is its own kind of lie — a
        // silently shorter history reads as "that is all there was".
        let skipped = state.session_state.skipped_lines_on_load;
        if skipped > 0 {
            state.push_stop_notice(format!(
                "skipped {skipped} unreadable line(s) in this session file — \
                 the history above has gaps"
            ));
        }
        // R: a `Notice`, not `push_assistant_raw` — the confirmation is
        // the TUI talking, and v0.10.3's rule is that such a line must
        // never be mistaken for a model message in the export or the
        // search index. `push_assistant_raw` keeps it out of the session
        // file but still glues it onto the last assistant text of the
        // loaded history (same-turn merging), so it becomes part of a
        // model message on screen and in `/export`. A `Notice` is its
        // own row and never touches the session.
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        state.push_notice(format!("(loaded session {session_id} from {file_name})"));
        state.push_divider();
        // **No output line.** The old `Resumed: <file>` line was returned
        // as `CommandOutcome::Output`, and the runtime writes every
        // output line with `push_assistant` — which appends it to the
        // session file as an assistant message. That is the same defect
        // B26 fixed for the confirmation line, one line further down:
        // the file the user just resumed came back carrying a fake
        // assistant turn saying "Resumed: …".
        return CommandResult::output(vec![]);
    }

    // `/resume` or `/resume <query>` — open the interactive session picker.
    //
    // **Why the listing branch is gone.** It used to print up to 50 lines
    // of `N: <uuid>.jsonl [38762 bytes, …]` and return them as
    // `CommandOutcome::Output`. Two things were wrong with that: the rows
    // identified nothing (a UUID filename says which *file*, not which
    // *conversation*), and the runtime writes every output line with
    // `push_assistant`, which appends it to the session file — so the
    // listing was stored in the session as if the assistant had said it,
    // and came back on the next resume. Pi's `/resume` opens the picker
    // and never prints a listing
    // (interactive-mode.ts#showSessionSelector).
    //
    // The query rides in the status string: `open_selector:session?<query>`;
    // the runtime splits it off and prefills the filter box (`runtime.rs`).
    // `/resume <query>` therefore **changed meaning**: it used to print a
    // filtered listing, it now opens the picker with the filter pre-filled
    // (Pi's behaviour).
    //
    // **This command returns no output lines and never an error.** Every
    // user-visible word it produces goes through `state.push_notice`,
    // which is transcript-only — so the runtime's `push_assistant` loop
    // has nothing to write and the listing cannot reach the session file.
    state.push_notice("(opening session selector...)".to_string());
    let query = args.trim();
    state.run_state.status = if query.is_empty() {
        "open_selector:session".to_string()
    } else {
        format!("open_selector:session?{query}")
    };
    CommandResult::output(vec![])
}

fn cmd_prompt(state: &mut AppState, _settings: &mut SettingsManager, args: &str) -> CommandResult {
    // /prompt <name> [args...]
    // Loads user-defined prompt templates from `.pi/prompts/` and
    // `~/.nini/agent/prompts/`, then substitutes $1, $@, $ARGUMENTS
    // placeholders with positional / quoted args.
    let cwd = std::env::current_dir().ok();
    let cwd = match cwd.as_ref() {
        Some(c) => c.clone(),
        None => {
            return CommandResult::output(vec!["(prompt: cannot determine cwd)".to_string()]);
        }
    };
    let args_trimmed = args.trim();
    if args_trimmed.is_empty() {
        return CommandResult::output(vec![
            "Usage: /prompt <name> [args...]".to_string(),
            "(prompt templates load from .nini/prompts/ and ~/.nini/agent/prompts/)".to_string(),
        ]);
    }
    // Split into template-name + remaining args via shell-style
    // quoting (matches Pi's parseCommandArgs).
    let name_tpl_args = nini_core::prompt_template::parse_command_args(args_trimmed);
    let (name, tpl_args) = match name_tpl_args.split_first() {
        Some((n, rest)) => (n.clone(), rest.to_vec()),
        None => {
            return CommandResult::output(vec!["(prompt: empty arguments)".to_string()]);
        }
    };

    // Load templates from user + project dirs.
    let paths: Vec<std::path::PathBuf> = vec![
        nini_core::prompt_template::user_prompts_dir().unwrap_or_default(),
        nini_core::prompt_template::project_prompts_dir(&cwd).unwrap_or_default(),
    ];
    let load_result = nini_core::prompt_template::load_prompt_templates(&paths);
    let template = load_result
        .templates
        .iter()
        .find(|t| t.name == name)
        .cloned();
    let template = match template {
        Some(t) => t,
        None => {
            let names: Vec<String> = load_result
                .templates
                .iter()
                .map(|t| format!("  /{}: {}", t.name, t.description))
                .collect();
            let mut out = vec![format!("/prompt: template not found: '{name}'")];
            if !names.is_empty() {
                out.push(String::new());
                out.push("Available templates:".to_string());
                out.extend(names);
            } else {
                out.push("(no templates in .nini/prompts/ or ~/.nini/agent/prompts/)".to_string());
            }
            return CommandResult::output(out);
        }
    };

    // Apply args. Pi uses parseCommandArgs to handle quoting;
    // we delegate to the same parser for consistency.
    let final_prompt = nini_core::prompt_template::format_invocation(&template, &tpl_args);
    // Inject as a user message in the transcript.
    state.push_user(final_prompt.clone());
    state.push_divider();
    let mut out = vec![format!(
        "/prompt {}: {} ({} args)",
        template.name,
        template.description,
        tpl_args.len()
    )];
    if !load_result.diagnostics.is_empty() {
        out.push(String::new());
        out.push("(diagnostics)".to_string());
        for d in &load_result.diagnostics {
            out.push(format!("  - {:?}", d.message));
        }
    }
    CommandResult::output(out)
}

fn cmd_reload(state: &mut AppState, _settings: &mut SettingsManager, _args: &str) -> CommandResult {
    // Reload what can actually change mid-session.
    let cwd = std::env::current_dir().ok();
    let mut out: Vec<String> = Vec::new();
    // v0.10: this counted the skills on disk and threw the count away.
    // The skills a session carries live in the system prompt the CLI built
    // at startup, so counting them changes nothing the model can see — the
    // command reported a reload that did not happen.
    //
    // The honest reload is: re-read the settings from the same path they
    // were loaded from, resolve the theme again, re-derive the context
    // window (a model catalogue lookup, so a settings edit can change it),
    // and say what actually changed. Skills cannot be reloaded without a
    // new session — the prompt is fixed for the life of a run — so they are
    // reported as requiring a restart rather than claimed to be reloaded.
    let before_theme = state.model_state.settings_snapshot.theme.clone();
    let before_window = state.run_state.context_window;
    let before_model = state.model_state.model.clone();
    // 存活阈值的「改前值」= 当前生效的那份（RunState 里拷着的那份）。
    let before_model_secs = state.run_state.no_progress_model_secs;
    let before_tool_secs = state.run_state.no_progress_tool_secs;

    if let Some(path) = state.model_state.settings_path.clone() {
        if !path.exists() {
            out.push(format!("no settings file at {}", path.display()));
        } else {
            let reloaded = SettingsManager::load_from_disk(path.clone());
            state.model_state.settings_snapshot = reloaded.get();
            // The context window is derived from the catalogue for the
            // selected model, so a settings edit can move it even when the
            // model did not change.
            state.refresh_context_window();
            out.push(format!("reloaded settings from {}", path.display()));
        }
    } else {
        out.push("no settings file to reload".to_string());
    }

    let after = state.model_state.settings_snapshot.clone();
    if after.theme != before_theme {
        out.push(format!(
            "theme: {} → {} (applies on the next draw)",
            before_theme, after.theme
        ));
    }
    if state.run_state.context_window != before_window {
        out.push(format!(
            "context window: {before_window} → {}",
            state.run_state.context_window
        ));
    }

    // 存活阈值：nini-tui 自己的 SettingsManager 不认识 `liveness` 段，
    // 所以这里用 nini-core 的解析器重读一次（用户级 + 项目级 settings.json），
    // 写回进程全局，再拷进 RunState —— 否则改完 settings.json 再 /reload
    // 界面阈值不变。
    let lv =
        nini_core::settings::load_settings(cwd.as_deref().unwrap_or(std::path::Path::new(".")))
            .liveness_settings();
    nini_core::liveness::set_liveness_settings(lv);
    // 写进 RunState 的是**清洗后**的生效值（0 是非法值：0 会让无进展告警
    // 立刻触发）。`set_liveness_settings` 内部已清洗，所以从全局读回来 ——
    // 这也是 `/status` 显示的那个值，否则界面说 60s、界面却按 0s 跑。
    let effective = nini_core::liveness::liveness_settings();
    state.run_state.no_progress_model_secs = effective.no_progress_model_secs;
    state.run_state.no_progress_tool_secs = effective.no_progress_tool_secs;

    // 只有真的变了才说变了：一个阈值没动，就不报它。
    let mut liveness_changed: Vec<String> = Vec::new();
    if before_model_secs != effective.no_progress_model_secs {
        liveness_changed.push(format!(
            "模型 {before_model_secs}s → {}s",
            effective.no_progress_model_secs
        ));
    }
    if before_tool_secs != effective.no_progress_tool_secs {
        liveness_changed.push(format!(
            "工具 {before_tool_secs}s → {}s",
            effective.no_progress_tool_secs
        ));
    }
    if !liveness_changed.is_empty() {
        out.push(format!("存活阈值: {}", liveness_changed.join(", ")));
    }

    // v0.11 (B3)：**键位**与**模型目录**也重新读一遍。
    //
    // Pi 的 `/reload` 重载的是 settings + 资源装载器（skills / prompts /
    // themes / AGENTS.md）+ 键位（`interactive-mode.ts#handleReloadCommand`
    // → `keybindings.reload()`）。nini 能诚实重载的是前两类里不需要重建
    // 会话的部分：settings（已有）、键位、模型目录。
    //
    // 键位此前是**进程级缓存**（`OnceLock`），所以 `/reload` 根本改不了它——
    // 这正是差距 B3 说的「范围远小于 Pi」。
    let keybindings = crate::runtime::reload_user_overrides();
    out.push(format!(
        "keybindings: {keybindings} user override(s) in effect"
    ));

    // 模型目录：用户自己的 `models.json` 声明的模型（v0.10.9 起可见）。
    let cwd_path = cwd.clone().unwrap_or_else(|| std::path::PathBuf::from("."));
    let models_json = nini_core::settings::load_models_json(&cwd_path);
    let user_models = nini_core::model_runtime::user_model_specs(&models_json);
    out.push(format!("models: {} from models.json", user_models.len()));
    state.model_state.user_models = user_models;
    // The model is deliberately *not* switched here. `RunConfig` is cloned
    // once per run, so changing it mid-session would leave the status bar
    // and the provider disagreeing until the next prompt — the same class
    // of bug R1e fixed for the TUI's own model selector.
    let _ = before_model;

    let on_disk = cwd
        .as_deref()
        .map(|c| nini_core::skills::load_skills(c).skills.len())
        .unwrap_or(0);
    // v0.11 (B3)：说得**更准**——Pi 的 `/reload` 会重建运行时，所以 skills
    // 在 Pi 里**能**热重载；nini 不能，因为系统提示词在会话开始时就固定了。
    // 「不能」要说成「不能」，写成「已重载」就是谎报（GOALS T4）。
    out.push(format!(
        "skills: {on_disk} on disk (not reloaded — nini's system prompt is fixed for this session; Pi can reload it because it rebuilds the runtime; restart nini to pick them up)"
    ));

    if out.len() == 1 {
        out.push("nothing changed".to_string());
    }
    state.push_assistant(format!("(reload: {})", out.join("; ")));
    state.push_divider();
    CommandResult::output(out)
}

fn cmd_quit(state: &mut AppState, _settings: &mut SettingsManager, _args: &str) -> CommandResult {
    state.run_state.mode = RunMode::Quitting;
    CommandResult::quit()
}

fn cmd_help(state: &mut AppState, _settings: &mut SettingsManager, _args: &str) -> CommandResult {
    // Open the help overlay via the selector-open status flag.
    // The overlay itself lives in the TUI runtime / selector
    // infrastructure (F014 in the plan wires a polished version).
    state.run_state.status = "open_selector:help".to_string();
    CommandResult::output(vec![
        "Type /<tab> to see all commands; F1 toggles extended hints.".to_string(),
    ])
}

fn cmd_debug(state: &mut AppState, _settings: &mut SettingsManager, _args: &str) -> CommandResult {
    // v0.10: this used to flip `ui_state.debug_logging` and print a
    // confirmation. Nothing read the field, `tracing` was initialised
    // nowhere, and `--verbose` was dropped at the CLI boundary — so the one
    // diagnostic action the product documented produced no diagnostic
    // output.
    //
    // v0.10.2: the source of truth is the global switch, not the field.
    // It used to be `!state.ui_state.debug_logging`, which means the two
    // copies could disagree: the CLI sets the global via `--verbose`
    // (`nini-cli/src/app.rs`) while the field stays at its `AppState::new`
    // default, so the first `/debug` after a `--verbose` run would have
    // switched the flag *off*. Two sources of truth is the same defect as
    // two copies of a hint table — and here it also made a test flaky,
    // because a second `AppState` in the same process could write the
    // global out from under the first one's expectation.
    //
    // The field is still updated: the renderer and `/status` read it, and
    // keeping it in step with the switch it mirrors is the point.
    let new_state = !nini_core::logging::is_debug();
    state.ui_state.debug_logging = new_state;
    nini_core::logging::set_debug(new_state);

    let mut out = vec![format!(
        "debug logging: {}",
        if new_state { "on" } else { "off" }
    )];
    match nini_core::logging::log_path() {
        Some(p) => {
            out.push(format!("log: {}", p.display()));
            out.push("tail -f that file; it also takes effect immediately".to_string());
        }
        None => out.push(
            "no agent directory, so there is nowhere to log (set HOME or NINI_AGENT_DIR)"
                .to_string(),
        ),
    }
    if new_state {
        tracing::debug!("/debug: debug logging enabled");
    }
    CommandResult::output(out)
}

fn cmd_status(state: &mut AppState, _settings: &mut SettingsManager, _args: &str) -> CommandResult {
    // Render a one-shot status block into the transcript. Matches
    // Pi's `/status` semantics: a snapshot, not a live view.
    let mut lines = build_status_lines(state);
    // 存活阈值：显示的是**进程当前生效值**，不是 settings.json 里写的值 ——
    // 非法值（例如 0）已经被 nini-core 换成默认值，用户看到的必须是真的在跑的值。
    let lv = nini_core::liveness::liveness_settings();
    lines.push("存活阈值:".to_string());
    lines.push(format!(
        "  provider 响应头超时: {}s",
        lv.provider_response_secs
    ));
    lines.push(format!(
        "  provider 流空闲超时: {}s",
        lv.provider_stream_idle_secs
    ));
    lines.push(format!("  等模型无进展: {}s", lv.no_progress_model_secs));
    lines.push(format!("  等工具无进展: {}s", lv.no_progress_tool_secs));
    // 阈值配错了要**当场**说清楚，而不是等它咬人。
    for warning in nini_core::liveness::liveness_warnings() {
        lines.push(format!("⚠ {warning}"));
    }
    CommandResult::output(lines)
}

fn cmd_editor(state: &mut AppState, _settings: &mut SettingsManager, _args: &str) -> CommandResult {
    // Open the current input in $VISUAL / $EDITOR / nano.
    // Synchronous from the dispatcher's POV; the actual spawn is
    // handled by the runtime (which has access to the file
    // handles). We just signal it here via the dedicated flag
    // (not via state.run_state.status, which is a transient message
    // surface that gets cleared after each frame).
    state.run_state.pending_external_editor = true;
    state.run_state.status = "Opening editor…".to_string();
    CommandResult::output(vec!["Opening editor…".to_string()])
}

fn cmd_hotkeys(
    state: &mut AppState,
    _settings: &mut SettingsManager,
    _args: &str,
) -> CommandResult {
    // v0.8.4 restored this from a stub so it works as a textual fallback
    // for F1. It then shipped a hand-written table that had drifted from
    // `default_keymap()`: it advertised `Ctrl+Z` (never bound — undo is
    // `Ctrl+/`), `Alt+Backspace` (never bound), `Ctrl+E` (never bound),
    // and `Alt+D kill to end` when the binding is kill-word-forward.
    //
    // The same defect appeared in three independent copies — the four
    // footer branches, this table, and the README — and all three
    // disagreed with each other. Three copies of one fact is three
    // places to rot, so this one is now *derived*: it reads the keymap,
    // so it cannot claim a key the TUI does not have.
    //
    // v0.10.2. `tests/hotkeys_match_keymap.rs` pins the invariant.
    let _ = state;

    /// Render a normalized key the way a user would name it.
    ///
    /// Three details this got wrong in the first draft, all found by
    /// `slash_command_e2e` asserting on `Ctrl+C`:
    ///
    /// 1. Characters render **uppercase** (`Ctrl+c` is not how anyone
    ///    writes a key, and `tests/hotkeys_match_keymap.rs` compares
    ///    against the same convention).
    /// 2. Modifiers are tested with `contains`, not `==`. `Ctrl+Shift+P`
    ///    has `CTRL | SHIFT` as one value, so `== CTRL` is false and the
    ///    chord would have been printed as a bare `Shift+P`.
    /// 3. Order is Shift, Ctrl, Alt — the order people say them in.
    fn key_label(key: &crate::keys::Key) -> String {
        use crate::keys::{KeyCode, KeyModifiers};
        let mut s = String::new();
        if key.modifiers.contains(KeyModifiers::SHIFT) {
            s.push_str("Shift+");
        }
        if key.modifiers.contains(KeyModifiers::CTRL) {
            s.push_str("Ctrl+");
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            s.push_str("Alt+");
        }
        let base = match key.code {
            KeyCode::Char(c) => c.to_uppercase().collect::<String>(),
            KeyCode::Esc => "Esc".to_string(),
            KeyCode::Enter => "Enter".to_string(),
            KeyCode::Backspace => "Backspace".to_string(),
            KeyCode::Tab => "Tab".to_string(),
            KeyCode::Delete => "Delete".to_string(),
            KeyCode::Left => "Left".to_string(),
            KeyCode::Right => "Right".to_string(),
            KeyCode::Up => "Up".to_string(),
            KeyCode::Down => "Down".to_string(),
            KeyCode::Home => "Home".to_string(),
            KeyCode::End => "End".to_string(),
            KeyCode::PageUp => "PageUp".to_string(),
            KeyCode::PageDown => "PageDown".to_string(),
            KeyCode::F(n) => format!("F{n}"),
            other => format!("{other:?}"),
        };
        s.push_str(&base);
        s
    }

    /// What the action does, in the user's vocabulary.
    fn action_label(a: crate::keys::KeyAction) -> &'static str {
        use crate::keys::KeyAction::*;
        match a {
            Submit => "send input",
            Newline => "insert newline",
            FollowUp => "queue a follow-up message",
            // Pi 的 `app.message.dequeue`：把排队的消息取回输入框。
            DequeueMessages => "restore queued messages to the editor",
            Abort => "abort the run / dismiss overlay",
            Quit => "quit (press twice)",
            MoveLeft => "cursor left",
            MoveRight => "cursor right",
            MoveUp => "move cursor up, else recall previous prompt",
            MoveDown => "move cursor down, else recall next prompt",
            MoveLineStart => "beginning of line",
            MoveLineEnd => "end of line",
            MoveWordLeft => "word left",
            MoveWordRight => "word right",
            Backspace => "delete character backward",
            Delete => "delete character forward",
            KillToLineStart => "delete to line start",
            KillToLineEnd => "delete to line end",
            KillWordBackward => "kill word backward",
            KillWordForward => "kill word forward",
            Yank => "yank",
            YankPop => "yank-pop",
            Undo => "undo",
            SwitchModel => "switch model",
            CycleModelNext => "cycle model +",
            CycleModelPrev => "cycle model -",
            CycleThinkingNext => "thinking level +",
            CycleThinkingPrev => "thinking level -",
            ShowHelp => "toggle extended keymap",
            ClearInput => "clear input",
            PasteImage => "paste image from clipboard",
            AcceptCompletionOrInsertTab => "accept completion / insert tab",
            ScrollUp => "scroll transcript up",
            ScrollDown => "scroll transcript down",
            ScrollToTop => "scroll transcript to the oldest message",
            ScrollToBottom => "scroll transcript to the latest message",
            LineUp => "scroll transcript up one line",
            LineDown => "scroll transcript down one line",
            HalfPageUp => "scroll transcript up half a page",
            HalfPageDown => "scroll transcript down half a page",
            ToggleCollapse => "toggle collapsed tool output",
            OpenSearch => "search the transcript",
            OpenCommandPalette => "open the command palette",
            OpenExternalEditor => "edit input in $EDITOR",
            CopyLastAssistant => "copy last response",
            Suspend => "suspend to background",
            // Pi 的会话选择器动作（`app.session.*`）——只在 `/resume` 的
            // 浮层里生效，所以标签里写明「in the session picker」。
            ToggleSessionScope => "switch scope (current folder / all) — in the session picker",
            ToggleSessionSort => {
                "cycle sort mode (threaded / recent / relevance) — in the session picker"
            }
            ToggleSessionNamedFilter => "toggle named-sessions filter — in the session picker",
            ToggleSessionPath => "toggle the session path column — in the session picker",
            RenameSession => "rename the selected session — in the session picker",
            DeleteSession => "delete the selected session — in the session picker",
            DeleteSessionNoninvasive => {
                "delete the selected session when the filter is empty — in the session picker"
            }
            Noop => "(no binding)",
            other => {
                // A new action must not silently vanish from /hotkeys.
                let _ = other;
                "?"
            }
        }
    }

    let keymap = crate::keys::default_keymap();
    let width = keymap
        .iter()
        .map(|b| key_label(&b.key).len())
        .max()
        .unwrap_or(0)
        .max(10);

    // No footer block: a first draft added "Esc dismiss overlay / abort",
    // "F1 toggle", "Enter / Tab accept" below the table. Every one of
    // those keys is already in the table, and duplicating a fact is how
    // the two copies drifted apart in the first place. It also pushed the
    // output to 45 lines, four more than a 50-row frame can show.
    let mut lines = vec![
        "Key bindings (nini TUI)".to_string(),
        format!("{} bindings — derived from the keymap", keymap.len()),
        String::new(),
    ];
    for b in &keymap {
        let label = key_label(&b.key);
        lines.push(format!("  {label:<width$}  {}", action_label(b.action)));
    }
    CommandResult::output(lines)
}

/// What `/share` says, as a pure function so it can be asserted on.
///
/// v0.15 (B10): the old text was `"share: not yet implemented"` — a
/// sentence about a *release plan*, and a misleading one. Pi's
/// `/share` uploads the session to a **secret GitHub gist** (or to
/// Radius), which needs an account and the network; nini's rule is
/// "no account, no cloud, no phone-home" (`README.md`), so nini will
/// **never** do that. "Not yet implemented" told the reader a cloud
/// share was merely unfinished — it is a decision, not a gap.
///
/// So the message says what is true (there is no cloud sharing here)
/// and points at what nini does have: `/export <path>`, which writes
/// a local HTML or JSONL file.
fn share_message() -> String {
    "(no cloud sharing here — nini has no account, no cloud, no phone-home) — \
     use `/export <path>` to write a local HTML or JSONL file"
        .to_string()
}

fn cmd_share(state: &mut AppState, _settings: &mut SettingsManager, _args: &str) -> CommandResult {
    let _ = state;
    CommandResult::output(vec![share_message()])
}

#[cfg(test)]
mod honesty_tests {
    //! v0.9.2 — regression tests for the two P0 "reported success but did
    //! nothing" commands. Both shipped through 937 green tests, because
    //! neither had a testable seam. These add one.

    use super::*;

    // ----------------------------------------------------------------
    // P0-4: /copy
    // ----------------------------------------------------------------

    /// The fallback message must not claim things that did not happen.
    #[test]
    fn the_copy_fallback_message_says_only_what_is_true() {
        let msg = copy_fallback_message("clipboard unavailable: no DISPLAY");
        assert!(
            msg.contains("clipboard unavailable"),
            "the message must say what failed: {msg}"
        );
        assert!(
            !msg.contains("copied"),
            "nothing was copied — the message must not say so: {msg}"
        );
        assert!(
            !msg.contains("bytes"),
            "no byte count describes what happened — the transcript got a \
             truncated notice, not the message: {msg}"
        );
        assert!(
            msg.contains("/export"),
            "the message must say where the full text is: {msg}"
        );
    }

    /// A fallback notice is a row, not a document.
    ///
    /// The whole answer used to go into the transcript: every line
    /// rendered, every line indexed for search, every line in the HTML
    /// export — for a fallback whose job is to show the reader
    /// something they can copy from somewhere better.
    #[test]
    fn a_copy_fallback_notice_is_truncated() {
        let long = "x".repeat(NOTICE_MAX_CHARS * 3);
        let notice = truncate_for_notice(&long);
        assert!(
            notice.chars().count() < long.chars().count(),
            "the notice must be shorter than the message it announces"
        );
        assert!(
            notice.contains("/export"),
            "the notice must say where the full text is: {notice}"
        );
        // The head of the message is what the reader needs.
        assert!(
            notice.starts_with("xxxx"),
            "the notice must start with the message: {notice}"
        );
    }

    /// A short message is shown whole — truncation is for the long ones.
    #[test]
    fn a_short_copy_fallback_notice_is_not_truncated() {
        let short = "a short answer";
        assert_eq!(truncate_for_notice(short), short);
    }

    /// The cut is at a character boundary: a CJK message must not end
    /// in half a character (the terminal would draw a replacement
    /// glyph — the very defect this whole exercise is about).
    #[test]
    fn a_copy_fallback_notice_cuts_at_a_character_boundary() {
        let cjk = "汉字测试".repeat(NOTICE_MAX_CHARS);
        let notice = truncate_for_notice(&cjk);
        let head: String = notice.chars().take_while(|c| *c != '\n').collect();
        assert!(
            !head.contains('\u{fffd}'),
            "the cut must not produce a replacement character"
        );
        assert!(
            cjk.starts_with(&head),
            "the notice must be the head of the message"
        );
    }

    #[test]
    fn copy_success_is_only_claimed_when_copy_really_succeeded() {
        let out = classify_copy("hello", Ok(()));
        assert_eq!(out, CopyOutcome::Clipboard { bytes: 5 });
    }

    #[test]
    fn copy_failure_is_never_reported_as_copied_to_clipboard() {
        let out = classify_copy("hello", Err("clipboard unavailable: no DISPLAY".into()));
        match out {
            CopyOutcome::Transcript { bytes, ref reason } => {
                assert_eq!(bytes, 5);
                assert!(reason.contains("clipboard"));
            }
            other => {
                panic!("a failed copy must NOT be reported as a clipboard success; got {other:?}")
            }
        }
    }

    /// The exact stub this replaces was `copy(_s) -> Ok(())`. Nothing in
    /// CI can tell a real clipboard from a fake one, so the only guard we
    /// can install is on the *classification*: a caller-supplied Err must
    /// never be laundered into a success message.
    #[test]
    fn copy_never_launders_an_error_into_success() {
        for reason in ["clipboard unavailable", "clipboard write failed", ""] {
            let out = classify_copy("data", Err(reason.into()));
            assert!(
                matches!(out, CopyOutcome::Transcript { .. }),
                "Err({reason:?}) was laundered into a clipboard success"
            );
        }
    }

    // ----------------------------------------------------------------
    // P0-5: /logout
    // ----------------------------------------------------------------

    fn logout_lines(state: &mut AppState, args: &str) -> Vec<String> {
        let mut settings = SettingsManager::default();
        let r = dispatch(state, &mut settings, CommandId::Logout, args);
        assert!(r.error.is_none(), "/logout errored: {:?}", r.error);
        match r.outcome {
            crate::commands::CommandOutcome::Output(l) => l,
            other => panic!("expected Output, got {other:?}"),
        }
    }

    /// The regression: v0.9.1 printed "credentials unset in this session"
    /// after doing nothing at all. The word "unset" in the imperative
    /// sense must not come back.
    #[test]
    fn logout_never_claims_to_have_unset_anything() {
        let mut state = AppState::new("test-model");
        let lines = logout_lines(&mut state, "anthropic");
        let blob = lines.join("\n");
        for forbidden in ["removed", "credentials unset in this session"] {
            assert!(
                !blob.contains(forbidden),
                "/logout must not claim {forbidden:?}; output was:\n{blob}"
            );
        }
    }

    /// `openai` / `openai-responses` / `openai-compat` all map to
    /// `OPENAI_API_KEY`. A bare `/logout` used to list it three times.
    #[test]
    fn logout_dedupes_env_vars_across_provider_aliases() {
        let mut state = AppState::new("test-model");
        let lines = logout_lines(&mut state, "");
        let joined = lines.join("\n");
        // Whatever the answer, a given variable may be named at most
        // once per `unset` line. Count occurrences of the alias target
        // appearing as a standalone listed command.
        let unset_lines: Vec<&String> = lines
            .iter()
            .filter(|l| l.trim_start().starts_with("unset "))
            .collect();
        let mut seen = std::collections::BTreeSet::new();
        for l in &unset_lines {
            let var = l.trim().trim_start_matches("unset ").trim();
            assert!(seen.insert(var), "duplicate `unset {var}` line: {l:?}");
        }
        // And it must never exceed the number of distinct known vars (7).
        assert!(
            unset_lines.len() <= 7,
            "at most 7 distinct env vars are known, got {}: {joined:?}",
            unset_lines.len()
        );
    }

    #[test]
    fn logout_rejects_unknown_provider() {
        let mut state = AppState::new("test-model");
        let lines = logout_lines(&mut state, "not-a-provider");
        assert!(lines[0].contains("unknown provider"), "{lines:?}");
    }

    // ----------------------------------------------------------------
    // B10: /share
    // ----------------------------------------------------------------

    /// v0.15 (B10): `/share` used to answer "share: not yet
    /// implemented" — a sentence about a release plan, and a wrong one.
    /// Pi's `/share` uploads the session to a secret GitHub gist, which
    /// needs an account and the network; nini will never do that. The
    /// message must say what is true and point at what exists.
    #[test]
    fn the_share_message_points_at_the_local_export() {
        let msg = share_message();
        assert!(
            msg.contains("/export"),
            "the message must point at the local export: {msg}"
        );
        assert!(
            !msg.contains("not yet implemented"),
            "a cloud share is a decision, not an unfinished feature: {msg}"
        );
        for forbidden in ["gist", "http", "upload"] {
            assert!(
                !msg.contains(forbidden),
                "the message must not claim a cloud destination ({forbidden}): {msg}"
            );
        }
    }

    /// The same guarantee, but through the dispatcher: `/share` must
    /// not come back as an error either — it is not a failure, it is a
    /// pointer to the local export.
    #[test]
    fn the_share_command_returns_a_pointer_not_an_error() {
        let mut state = AppState::new("test-model");
        let mut settings = SettingsManager::default();
        let r = dispatch(&mut state, &mut settings, CommandId::Share, "");
        assert!(
            r.error.is_none(),
            "/share must not error out: {:?}",
            r.error
        );
        match r.outcome {
            crate::commands::CommandOutcome::Output(lines) => {
                let blob = lines.join("\n");
                assert!(
                    blob.contains("/export"),
                    "the output must point at the local export: {blob}"
                );
                assert!(
                    !blob.contains("not yet implemented"),
                    "the output must not say 'not yet implemented': {blob}"
                );
            }
            other => panic!("expected Output, got {other:?}"),
        }
    }

    // ----------------------------------------------------------------
    // /reload：存活阈值必须真的重读 settings.json
    // ----------------------------------------------------------------

    /// 用户改完 settings.json 里的 `liveness` 段再 `/reload`，阈值必须
    /// **立刻生效**。
    ///
    /// 缺口：nini-tui 自己那套 `SettingsManager` 不认识 `liveness` 段，
    /// 所以 `/reload` 重读的是一份**没有**存活阈值的 settings —— 界面上的
    /// 阈值纹丝不动，用户以为自己改了没用。
    ///
    /// 隔离：项目级 `.nini/settings.json` 写在临时目录里，进程 cwd 临时指
    /// 过去（项目级覆盖用户级，所以碰不到开发者自己的
    /// `~/.nini/agent/settings.json`）。
    #[test]
    fn a_reload_applies_the_new_liveness_thresholds() {
        // 进程级全局：一把锁把改它的测试串起来（cargo 并行跑测试，
        // 两个测试各改各的全局会互相踩）。
        let _guard = LIVENESS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let nini_dir = tmp.path().join(".nini");
        std::fs::create_dir_all(&nini_dir).unwrap();
        std::fs::write(
            nini_dir.join("settings.json"),
            r#"{"liveness":{"no_progress_model_secs":7,"no_progress_tool_secs":9}}"#,
        )
        .unwrap();

        // 进程全局的存活阈值：先摆成默认值，测完摆回去（全局是进程级的）。
        let saved = nini_core::liveness::liveness_settings();
        nini_core::liveness::set_liveness_settings(nini_core::liveness::LivenessSettings::default());

        let orig_cwd = std::env::current_dir().ok();
        std::env::set_current_dir(tmp.path()).unwrap();

        let mut state = AppState::new("test-model");
        let mut settings = SettingsManager::default();
        let r = dispatch(&mut state, &mut settings, CommandId::Reload, "");

        if let Some(orig) = orig_cwd {
            let _ = std::env::set_current_dir(&orig);
        }
        nini_core::liveness::set_liveness_settings(saved);

        assert_eq!(
            state.run_state.no_progress_model_secs, 7,
            "/reload 之后，等模型的存活阈值必须是新 settings.json 里的值"
        );
        assert_eq!(
            state.run_state.no_progress_tool_secs, 9,
            "/reload 之后，等工具的存活阈值必须是新 settings.json 里的值"
        );
        match r.outcome {
            crate::commands::CommandOutcome::Output(lines) => {
                let blob = lines.join("\n");
                assert!(
                    blob.contains("存活阈值"),
                    "/reload 必须说出阈值变了多少: {blob}"
                );
            }
            other => panic!("expected Output, got {other:?}"),
        }
    }

    // ----------------------------------------------------------------
    // /status：存活阈值必须看得见
    // ----------------------------------------------------------------

    /// 进程级全局（存活阈值）的锁：见上面 `/reload` 那个测试的说明。
    static LIVENESS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// `/status` 必须列出**当前生效**的四个阈值。
    ///
    /// 缺口：阈值能配了，但配成多少**无处可查** —— 用户改完 settings.json
    /// 只能靠猜。这里显示的是进程当前生效值（非法值已被 nini-core 换掉），
    /// 所以看到的数字就是真的在跑的数字。
    ///
    /// 用一组**非默认**的阈值：默认值也能靠硬编码蒙混过关，只有非默认值
    /// 才能证明这一段读的是进程全局。
    #[test]
    fn the_status_shows_the_liveness_thresholds_in_effect() {
        let _guard = LIVENESS_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // 进程全局的存活阈值：先摆成上面那组，测完摆回去（全局是进程级的）。
        let saved = nini_core::liveness::liveness_settings();
        nini_core::liveness::set_liveness_settings(nini_core::liveness::LivenessSettings {
            provider_response_secs: 61,
            provider_stream_idle_secs: 121,
            no_progress_model_secs: 62,
            // 小于 bash 的 120s 超时 → nini-core 的校验会给出警告（若有）。
            no_progress_tool_secs: 30,
        });

        let mut state = AppState::new("test-model");
        let mut settings = SettingsManager::default();
        let r = dispatch(&mut state, &mut settings, CommandId::Status, "");

        let warnings = nini_core::liveness::liveness_warnings();
        nini_core::liveness::set_liveness_settings(saved);

        match r.outcome {
            crate::commands::CommandOutcome::Output(lines) => {
                let blob = lines.join("\n");
                assert!(
                    blob.contains("存活阈值"),
                    "/status 必须列出存活阈值: {blob}"
                );
                for (key, secs) in [
                    ("provider 响应头超时", 61),
                    ("provider 流空闲超时", 121),
                    ("等模型无进展", 62),
                    ("等工具无进展", 30),
                ] {
                    let want = format!("{key}: {secs}s");
                    assert!(
                        blob.contains(&want),
                        "/status 必须显示生效的阈值 {want:?}: {blob}"
                    );
                }
                // 校验警告（若有）必须逐条以 "⚠ " 出现在阈值段后面。
                // 警告文本由 nini-core 决定，这里只保证"一条都不漏"。
                for warning in &warnings {
                    let want = format!("⚠ {warning}");
                    assert!(
                        blob.contains(&want),
                        "/status 必须显示校验警告 {want:?}: {blob}"
                    );
                }
            }
            other => panic!("expected Output, got {other:?}"),
        }
    }
}
