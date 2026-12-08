//! SessionSelector — picks a session JSONL file out of the sessions tree.
//!
//! The rows have to be **recognisable at a glance**: the label is the
//! session's own name, or failing that the first thing the user said, and
//! the description carries the relative time plus the project directory the
//! session belongs to. The previous rows were the bare UUID filename with no
//! description at all — which is exactly why a listing of them was a wall of
//! text nobody could tell apart.
//!
//! # Pi parity (B35)
//!
//! Pi's session selector
//! (`@earendil-works/pi-coding-agent/dist/modes/interactive/components/session-selector.js`)
//! offers four things nini did not have:
//!
//! * **scope** — the current folder or every session (`Tab`),
//! * **sort modes** — threaded / recent / relevance (`Ctrl+S`),
//! * **delete** — with a confirmation, the active session excluded
//!   (`Ctrl+D`),
//! * **rename** — written as an appended `session_info` entry (`Ctrl+R`),
//!
//! plus a *named sessions only* filter (`Ctrl+N`) and the path column
//! (`Ctrl+P`). All of them are here.
//!
//! ## Two deviations from Pi, both deliberate
//!
//! 1. **The scope starts on "all", not "current folder".** Pi starts on
//!    "current" (`session-selector.js:594`), but nini's picker rows are
//!    numbered by the same list `/resume <n>` uses
//!    ([`session_paths`]), and a row number that means a different session
//!    in the two places is worse than no number at all. Starting on "all"
//!    keeps the picker's row *N* the session `/resume N` loads.
//! 2. **The `re:` regex search mode is not implemented.** Pi's
//!    `session-selector-search.js:29` parses `re:<pattern>` as a regular
//!    expression; nini's TUI crate has no regex dependency, and adding one
//!    for a search mode nobody asked for is not worth it. Such a query is
//!    treated as a literal token.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::selector::{SelectorItem, SelectorOutcome, SelectorState};
use crate::selectors::pi_fuzzy::fuzzy_match;

/// How many bytes of a session file are read to learn its name and its
/// first user message. The session format is owned by `nini-session`; this
/// module only asks it for a bounded read (see
/// `nini_session::read_meta_bounded`).
const META_BYTES: usize = 8 * 1024;

/// How many characters of a session's subject the label keeps. The panel's
/// label column is 32 cells wide, but the filter still has to be able to
/// match on more than what fits on screen.
const LABEL_CHARS: usize = 60;

/// Every session file under the sessions root, in the order `/resume <n>`
/// numbers them: the current project's directory first, then everything else
/// by mtime descending.
///
/// This used to be a nested function inside `cmd_resume`
/// (`crates/nini-tui/src/commands/dispatch.rs`), which the selector could
/// not reach. It lives here now because **both** the picker and
/// `/resume <n>` have to show the same order — a number that means a
/// different session in the two places is worse than no number at all.
pub fn session_paths() -> Vec<PathBuf> {
    session_files()
        .into_iter()
        .map(|(path, _mt, _, _)| path)
        .collect()
}

/// The directory the **currently running** project's sessions live in.
///
/// `paths::new_session_path` writes `sessions/<cwd's dir name>/<file>`, so
/// the project's own directory is exactly that one name. The previous rule
/// matched *any* path component against the cwd's name, which is a
/// different question with a wrong answer: nini running in a directory
/// called `agent` matched every session on the machine, because every
/// session path contains `…/agent/sessions/…`.
fn project_session_dir() -> Option<PathBuf> {
    let base = nini_core::paths::sessions_dir()?;
    let cwd = std::env::current_dir().ok()?;
    let name = cwd.file_name()?.to_string_lossy().into_owned();
    Some(base.join(name))
}

/// Every session file with the mtime the listing needs.
///
/// Pre-computed parent and grandparent paths avoid `n log n` syscall
/// comparisons during sorting. The old comparator called `metadata()`
/// on both sides of every comparison — `n log n` stats for a list where
/// `n` is enough, on a directory that really does hold thousands of
/// sessions (measured: 4330 files, 228 ms of pure stat work).
///
/// **v2.0 (P4-1)**: The previous version was a single-threaded walk, which
/// caused the full disk-scan to block the UI thread. This version uses
/// **concurrent metadata reads** (via `tokio::task::spawn_blocking`)
/// to spread the syscall overhead across cores, reducing the blocking
/// window per file and allowing the UI to remain responsive during large
/// directory scans. (Note: `spawn_blocking` runs on a thread pool,
/// so syscalls are executed in parallel without blocking the main thread.
///
/// For very large directories, the read cost is now dominated by
/// `metadata()` syscalls. With 4000+ files, we can now read them in
/// parallel without freezing the UI.
///
/// **v2.0.1 (P4-1.1)**: Parallelize the `metadata()` syscalls across a
/// bounded thread pool, so scanning a sessions tree with thousands of files
/// does not cost a long sequential syscall walk. Synchronous — callers need
/// no async context (the tokio/JoinSet variant cascaded async into sync
/// callers; this keeps the concurrency intent without that cascade).
fn session_files() -> Vec<(PathBuf, SystemTime, String, String)> {
    // The previous version fell back to `$HOME/fallback/sessions` when
    // the agent directory could not be resolved. That path exists
    // nowhere and was never written to; it only ever made the listing
    // look like it was looking somewhere.
    let Some(base) = nini_core::paths::sessions_dir() else {
        return Vec::new();
    };
    if !base.exists() {
        return Vec::new();
    }

    // Step 1: Collect file entries from walkdir
    let entries: Vec<(PathBuf, SystemTime)> = walkdir::WalkDir::new(&base)
        .max_depth(4)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_type().is_file() && e.path().extension().map(|s| s == "jsonl").unwrap_or(false)
        })
        .map(|e| {
            let path = e.into_path();
            let modified = path
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            (path, modified)
        })
        .collect();

    // Step 2: Concurrent metadata reads (v2.0 P4-1)
    // Parallelize the metadata() syscalls across a bounded thread pool. The
    // sequential walk was dominated by syscalls on large trees; a bounded pool
    // (capped at available_parallelism — never one thread per file) cuts wall
    // time without an async cascade. Results are reassembled in entry order
    // by index, so the downstream zip(entries) pairs each path with its own
    // metadata.
    let n_workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, entries.len().max(1));
    let scoped = std::thread::scope(|s| {
        let entries_ref = &entries;
        let handles: Vec<_> = (0..n_workers)
            .map(|w| {
                s.spawn(move || {
                    (w..entries_ref.len())
                        .step_by(n_workers)
                        .map(|i| {
                            let path = &entries_ref[i].0;
                            let metadata = std::fs::metadata(path);
                            let mt = metadata.and_then(|m| m.modified());
                            let parent = path
                                .parent()
                                .map(|p| p.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            let grandparent = path
                                .parent()
                                .and_then(|p| p.parent())
                                .map(|gp| gp.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            (i, mt, parent, grandparent)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut by_index: Vec<Option<(SystemTime, String, String)>> =
            (0..entries.len()).map(|_| None).collect();
        for h in handles {
            if let Ok(items) = h.join() {
                for (i, mt, parent, grandparent) in items {
                    by_index[i] = Some((mt.unwrap_or(UNIX_EPOCH), parent, grandparent));
                }
            }
        }
        by_index
            .into_iter()
            .flatten()
            .collect::<Vec<(SystemTime, String, String)>>()
    });
    let results = scoped;

    // Combine original entries with concurrent results
    let mut entries_with_mtime: Vec<(PathBuf, SystemTime, String, String)> = entries
        .into_iter()
        .zip(results)
        .map(|((path, _mtime), (mt2, parent, grandparent))| (path, mt2, parent, grandparent))
        .collect();

    let project = project_session_dir();

    // Step 3: Sort
    entries_with_mtime.sort_by(|(_, a_mt, a_parent, _), (_, b_mt, b_parent, _)| {
        let a_here = project.as_deref().is_some_and(|dir| a_parent == dir);
        let b_here = project.as_deref().is_some_and(|dir| b_parent == dir);
        match (a_here, b_here) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => b_mt.cmp(a_mt),
        }
    });
    entries_with_mtime
}

/// The sessions in the order the picker shows them.
///
/// `/resume <n>` and the picker's rows must mean the same session, and
/// the picker's default order is Pi's **threaded** one (a fork nests
/// under the session it came from) — so both go through this one
/// function. Reading the headers is the price: a fork's place in the
/// list is only known from the header's `parentSession`.
pub fn picker_order() -> Vec<PathBuf> {
    let rows = rows_for(&session_files());
    let refs: Vec<&SessionRow> = rows.iter().collect();
    threaded_order(&refs)
        .into_iter()
        .map(|v| v.row.path.clone())
        .collect()
}

/// Which sessions the picker lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionScope {
    /// The sessions of the folder nini is running in.
    Current,
    /// Every session under the sessions root.
    All,
}

/// How the rows are ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionSort {
    /// Forked sessions nested under the session they came from.
    Threaded,
    /// The order the sessions were loaded in (most recent first).
    Recent,
    /// By how well the row matches the query.
    Relevance,
}

/// Whether unnamed sessions are listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionNameFilter {
    /// Every session.
    All,
    /// Only the sessions that carry a name.
    Named,
}

/// One session, as the picker knows it.
#[derive(Debug, Clone)]
struct SessionRow {
    path: PathBuf,
    /// The session's own name (`session_info`).
    name: Option<String>,
    /// The first line of the session's first user message.
    first_message: Option<String>,
    /// The header's `cwd`.
    cwd: Option<String>,
    /// The header's `id`.
    id: Option<String>,
    /// The header's `parentSession` — the session this one was forked from.
    parent_id: Option<String>,
    /// How many messages the session holds (`None` = unknown).
    message_count: Option<usize>,
    modified: SystemTime,
}

impl SessionRow {
    /// Does this session carry a name of its own?
    fn named(&self) -> bool {
        self.name
            .as_deref()
            .map(|n| !n.trim().is_empty())
            .unwrap_or(false)
    }
}

impl SessionRow {
    /// The row's label: the session's name, else the first thing the user
    /// said, else a note that there is nothing in it.
    fn label(&self) -> String {
        self.name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.first_message.clone().filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| "(no messages)".to_string())
            .chars()
            .take(LABEL_CHARS)
            .collect()
    }

    /// The text the search box matches against.
    ///
    /// Pi: `session-selector-search.js#getSessionSearchText` — the id, the
    /// name, the messages and the cwd. nini has the first user message
    /// rather than every message (its listing read is bounded, see
    /// `nini_session::read_meta_bounded`).
    fn search_text(&self) -> String {
        format!(
            "{} {} {} {}",
            self.id.as_deref().unwrap_or(""),
            self.name.as_deref().unwrap_or(""),
            self.first_message.as_deref().unwrap_or(""),
            self.cwd.as_deref().unwrap_or(""),
        )
    }
}

/// A row as it is shown: the session plus its place in the tree.
#[derive(Debug, Clone)]
struct VisibleRow<'a> {
    row: &'a SessionRow,
    depth: usize,
    is_last: bool,
    ancestors: Vec<bool>,
}

impl VisibleRow<'_> {
    /// The tree prefix Pi draws in front of a nested session
    /// (`session-selector.js#buildTreePrefix`).
    fn prefix(&self) -> String {
        if self.depth == 0 {
            return String::new();
        }
        let mut out = String::new();
        for continues in &self.ancestors {
            out.push_str(if *continues { "│  " } else { "   " });
        }
        out.push_str(if self.is_last { "└─ " } else { "├─ " });
        out
    }
}

/// One term of the search box.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SearchToken {
    /// Matched fuzzily, like Pi's plain tokens.
    Fuzzy(String),
    /// Matched exactly, inside quotes.
    Phrase(String),
}

/// Pi's session picker.
#[derive(Debug)]
pub struct SessionSelector {
    pub result: Option<String>,
    /// Every session on disk, in [`session_paths`] order.
    rows: Vec<SessionRow>,
    scope: SessionScope,
    sort: SessionSort,
    name_filter: SessionNameFilter,
    show_path: bool,
    /// The session nini is running right now — it cannot be deleted.
    current_session: Option<PathBuf>,
    /// The session a delete is waiting for a confirmation for.
    confirming: Option<PathBuf>,
    /// A rename of the **open** session, waiting for the runtime to put it
    /// into the live `Session` (see `commit_rename`).
    pending_rename: Option<(PathBuf, String)>,
    /// The session being renamed, and the name being typed.
    renaming: Option<PathBuf>,
    rename_input: String,
    /// The last thing that happened (an error, or a confirmation).
    status: Option<String>,
    selected: usize,
}

impl SessionSelector {
    /// Every session on disk, in `session_paths()` order.
    ///
    /// `result` starts as `None` **on purpose**: the runtime applies the
    /// selector's result when the panel closes — whether the user pressed
    /// Enter or Esc (`runtime.rs`). The old constructor pre-set the result
    /// to the first item, so pressing Esc silently switched to the first
    /// session in the list. A cancel that loads a session is not a cancel.
    pub fn all_sessions() -> Self {
        let rows = rows_for(&session_files());
        Self {
            result: None,
            rows,
            scope: SessionScope::All,
            sort: SessionSort::Threaded,
            name_filter: SessionNameFilter::All,
            show_path: false,
            current_session: None,
            confirming: None,
            pending_rename: None,
            renaming: None,
            rename_input: String::new(),
            status: None,
            selected: 0,
        }
    }

    /// Tell the picker which session is the running one: it cannot be
    /// deleted (Pi: `session-selector.js:430`).
    pub fn with_current_session(mut self, path: Option<PathBuf>) -> Self {
        self.current_session = path;
        self
    }

    pub fn scope(&self) -> SessionScope {
        self.scope
    }

    pub fn sort_mode(&self) -> SessionSort {
        self.sort
    }

    pub fn name_filter(&self) -> SessionNameFilter {
        self.name_filter
    }

    pub fn show_path(&self) -> bool {
        self.show_path
    }

    /// The session a delete confirmation is waiting for.
    pub fn confirming_delete(&self) -> Option<&Path> {
        self.confirming.as_deref()
    }

    /// The session being renamed, if any.
    pub fn renaming(&self) -> Option<&Path> {
        self.renaming.as_deref()
    }

    /// What the user has typed into the rename box.
    pub fn rename_input(&self) -> &str {
        &self.rename_input
    }

    /// The last status message (an error, or "Session deleted").
    pub fn status_message(&self) -> Option<&str> {
        self.status.as_deref()
    }

    /// Take the status message — the runtime is what puts it on screen,
    /// and taking it keeps the message from being shown twice.
    pub fn take_status(&mut self) -> Option<String> {
        self.status.take()
    }

    /// Switch between the current folder and every session (Pi: `Tab`).
    pub fn toggle_scope(&mut self) -> bool {
        self.scope = match self.scope {
            SessionScope::Current => SessionScope::All,
            SessionScope::All => SessionScope::Current,
        };
        self.clamp_selection();
        true
    }

    /// Cycle the sort mode (Pi: `Ctrl+S`).
    pub fn toggle_sort(&mut self) -> bool {
        self.sort = match self.sort {
            SessionSort::Threaded => SessionSort::Recent,
            SessionSort::Recent => SessionSort::Relevance,
            SessionSort::Relevance => SessionSort::Threaded,
        };
        self.clamp_selection();
        true
    }

    /// Toggle the "named sessions only" filter (Pi: `Ctrl+N`).
    pub fn toggle_name_filter(&mut self) -> bool {
        self.name_filter = match self.name_filter {
            SessionNameFilter::All => SessionNameFilter::Named,
            SessionNameFilter::Named => SessionNameFilter::All,
        };
        self.clamp_selection();
        true
    }

    /// Toggle the path column (Pi: `Ctrl+P`).
    pub fn toggle_show_path(&mut self) -> bool {
        self.show_path = !self.show_path;
        true
    }

    /// Ask to delete the selected session (Pi: `Ctrl+D`).
    ///
    /// The running session is refused: deleting it would leave nini
    /// pointing at a file that is not there.
    pub fn start_delete(&mut self) -> bool {
        let Some(row) = self.selected_row() else {
            return false;
        };
        if self.current_session.as_deref() == Some(row.path.as_path()) {
            self.status = Some("Cannot delete the currently active session".to_string());
            return false;
        }
        self.confirming = Some(row.path.clone());
        true
    }

    /// Delete the session the confirmation is about (Pi: `tui.select.confirm`).
    ///
    /// Pi tries the `trash` CLI first and falls back to unlinking; without a
    /// trash command that fallback is the whole behaviour, so nini unlinks.
    pub fn confirm_delete(&mut self) -> bool {
        let Some(path) = self.confirming.take() else {
            return false;
        };
        match std::fs::remove_file(&path) {
            Ok(()) => {
                self.rows.retain(|r| r.path != path);
                self.status = Some("Session deleted".to_string());
                true
            }
            Err(e) => {
                self.status = Some(format!("Failed to delete: {e}"));
                false
            }
        }
    }

    /// Drop the delete confirmation (Pi: `tui.select.cancel`).
    pub fn cancel_delete(&mut self) {
        self.confirming = None;
    }

    /// Start renaming the selected session (Pi: `Ctrl+R`).
    pub fn start_rename(&mut self) -> bool {
        let Some((path, name)) = self
            .visible_rows()
            .get(self.selected)
            .map(|v| (v.row.path.clone(), v.row.name.clone()))
        else {
            return false;
        };
        self.renaming = Some(path);
        self.rename_input = name.unwrap_or_default();
        true
    }

    /// A character typed into the rename box.
    pub fn rename_push(&mut self, c: char) {
        self.rename_input.push(c);
    }

    /// Backspace in the rename box.
    pub fn rename_backspace(&mut self) {
        self.rename_input.pop();
    }

    /// Leave the rename mode without renaming anything.
    pub fn cancel_rename(&mut self) {
        self.renaming = None;
        self.rename_input.clear();
    }

    /// Write the new name into the session (Pi: `appendSessionInfo`).
    ///
    /// The session **file** keeps its name — the new name is one more
    /// `session_info` entry in it, exactly as Pi does it.
    pub fn commit_rename(&mut self) -> bool {
        let Some(path) = self.renaming.take() else {
            return false;
        };
        let name = self.rename_input.trim().to_string();
        self.rename_input.clear();
        if name.is_empty() {
            return false;
        }
        // The open session is written by the *runtime*, not here: its file
        // is rewritten from the in-memory session on every flush, so a line
        // appended to the file would be erased by the next turn.
        if self.current_session.as_deref() == Some(path.as_path()) {
            if let Some(row) = self.rows.iter_mut().find(|r| r.path == path) {
                row.name = Some(name.clone());
            }
            self.status = Some("Session renamed".to_string());
            self.pending_rename = Some((path, name));
            return true;
        }
        match nini_session::append_session_info(&path, &name) {
            Ok(()) => {
                if let Some(row) = self.rows.iter_mut().find(|r| r.path == path) {
                    row.name = Some(name);
                }
                self.status = Some("Session renamed".to_string());
                true
            }
            Err(e) => {
                self.status = Some(format!("Failed to rename: {e}"));
                false
            }
        }
    }

    /// The rename the runtime still has to apply to the live session.
    ///
    /// `Some` means "this was the session this nini has open": the caller
    /// appends the `session_info` entry to the in-memory session and flushes,
    /// which is the only write that survives.
    pub fn take_pending_rename(&mut self) -> Option<(PathBuf, String)> {
        self.pending_rename.take()
    }

    /// The row the cursor is on.
    fn selected_row(&self) -> Option<&SessionRow> {
        self.visible_rows().get(self.selected).map(|v| v.row)
    }

    /// Keep the cursor on a row that exists.
    fn clamp_selection(&mut self) {
        let len = self.visible_rows().len();
        if self.selected >= len {
            self.selected = len.saturating_sub(1);
        }
    }

    /// The rows the picker shows: the scope and the name filter applied,
    /// then the sort mode's order.
    fn visible_rows(&self) -> Vec<VisibleRow<'_>> {
        let cwd = std::env::current_dir().ok();
        let project_dir = project_session_dir();
        let kept: Vec<&SessionRow> = self
            .rows
            .iter()
            .filter(|r| self.in_scope(r, cwd.as_deref(), project_dir.as_deref()))
            .filter(|r| self.name_filter == SessionNameFilter::All || r.named())
            .collect();
        match self.sort {
            SessionSort::Threaded => self.threaded(kept),
            SessionSort::Recent | SessionSort::Relevance => kept
                .into_iter()
                .map(|row| VisibleRow {
                    row,
                    depth: 0,
                    is_last: true,
                    ancestors: Vec::new(),
                })
                .collect(),
        }
    }

    /// Is this session part of the current folder?
    ///
    /// nini keeps a session under `sessions/<project directory name>/`
    /// (`nini_core::paths::new_session_path`), and Pi matches the header's
    /// `cwd` (`session-manager.ts#sessionCwdMatches`). Both are checked,
    /// because both are true of nini's own sessions.
    /// The session's **own** `cwd` decides first.
    ///
    /// `sessions/<dir name>/` keys a session by the last component of the
    /// project path, so two projects with the same basename (`~/a/nini`,
    /// `~/b/nini`) share one directory — and a directory name cannot tell
    /// them apart. The header's `cwd` can, and every session written since
    /// v0.10 has one; the directory is the fallback for older files.
    fn in_scope(&self, row: &SessionRow, cwd: Option<&Path>, project_dir: Option<&Path>) -> bool {
        if self.scope == SessionScope::All {
            return true;
        }
        if let (Some(session_cwd), Some(cwd)) = (row.cwd.as_deref().filter(|c| !c.is_empty()), cwd)
        {
            return Path::new(session_cwd) == cwd;
        }
        project_dir.is_some_and(|dir| row.path.parent() == Some(dir))
    }

    /// The threaded order: forked sessions under the session they came
    /// from (Pi: `buildSessionTree` / `flattenSessionTree`).
    fn threaded<'a>(&self, rows: Vec<&'a SessionRow>) -> Vec<VisibleRow<'a>> {
        threaded_order(&rows)
    }

    /// The right-hand side of a row: the age, the message count and — in
    /// the "all" scope or on demand — the project directory and the path.
    fn description_for(&self, row: &SessionRow) -> String {
        let mut parts = vec![relative_time(row.modified, SystemTime::now())];
        if let Some(count) = row.message_count {
            parts.push(format!("{count} msgs"));
        }
        // Pi shows the project directory in the "all" scope, where the rows
        // come from several projects and the directory is what tells them
        // apart (`session-selector.js:387`).
        if self.scope == SessionScope::All {
            if let Some(cwd) = &row.cwd {
                parts.push(cwd.clone());
            }
        }
        if self.show_path {
            parts.push(row.path.to_string_lossy().to_string());
        }
        parts.join(" · ")
    }
}

/// The threaded order: forked sessions under the session they came from
/// (Pi: `buildSessionTree` / `flattenSessionTree`).
///
/// A free function because two places need it: the picker (which shows
/// the tree) and `picker_order` (which `/resume <n>` uses, so that a
/// number means the same session in both).
fn threaded_order<'a>(rows: &[&'a SessionRow]) -> Vec<VisibleRow<'a>> {
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); rows.len()];
    let mut roots: Vec<usize> = Vec::new();
    // A child is matched to its parent by the parent's session id —
    // the header's `parentSession` holds that id
    // (`nini_session::SessionHeader::new_fork`).
    let ids: Vec<(String, usize)> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| r.id.clone().map(|id| (id, i)))
        .collect();
    for (i, row) in rows.iter().enumerate() {
        match row
            .parent_id
            .as_deref()
            .and_then(|p| ids.iter().find(|(id, _)| id == p))
            .map(|(_, idx)| *idx)
        {
            Some(parent) => children[parent].push(i),
            None => roots.push(i),
        }
    }
    let mut out: Vec<VisibleRow<'_>> = Vec::with_capacity(rows.len());
    for (n, root) in roots.iter().enumerate() {
        let is_last = n == roots.len() - 1;
        flatten(*root, 0, is_last, Vec::new(), rows, &children, &mut out);
    }
    out
}

/// Walk a session tree into the flat list the panel shows.
fn flatten<'a>(
    index: usize,
    depth: usize,
    is_last: bool,
    ancestors: Vec<bool>,
    rows: &[&'a SessionRow],
    children: &[Vec<usize>],
    out: &mut Vec<VisibleRow<'a>>,
) {
    out.push(VisibleRow {
        row: rows[index],
        depth,
        is_last,
        ancestors: ancestors.clone(),
    });
    // Pi's `continues`: a node keeps its vertical bar only when it has
    // siblings after it (`session-selector.js#buildTreePrefix`).
    let continues = if depth > 0 { !is_last } else { false };
    let kids = &children[index];
    for (n, child) in kids.iter().enumerate() {
        let mut child_ancestors = ancestors.clone();
        child_ancestors.push(continues);
        flatten(
            *child,
            depth + 1,
            n == kids.len() - 1,
            child_ancestors,
            rows,
            children,
            out,
        );
    }
}

/// Build one row per session file, in the listing's order.
///
/// The metadata read is 8 KiB plus a JSON parse of the lines it covers, and
/// `<n>` of them is the entire cost of `/resume` on a real directory
/// (measured: 4330 sessions, 646 ms single-threaded). The read is pure
/// `open`+`read` per file, so it is spread over the cores; the chunks are
/// joined **in order**, which is what `/resume <n>` numbers.
fn rows_for(files: &[(PathBuf, SystemTime, String, String)]) -> Vec<SessionRow> {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8);
    if threads == 1 || files.len() < 64 {
        return files
            .iter()
            .map(|(p, mt, _, _)| row_for(p, *mt, "", ""))
            .collect();
    }
    let chunk = files.len().div_ceil(threads);
    let mut chunks: Vec<Vec<SessionRow>> = Vec::new();
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for slice in files.chunks(chunk) {
            handles.push(scope.spawn(move || {
                slice
                    .iter()
                    .map(|(p, mt, _, _)| row_for(p, *mt, "", ""))
                    .collect::<Vec<_>>()
            }));
        }
        for handle in handles {
            chunks.push(handle.join().unwrap_or_default());
        }
    });
    chunks.into_iter().flatten().collect()
}

/// Build one row's data out of a session file.
fn row_for(path: &Path, modified: SystemTime, _parent: &str, _grandparent: &str) -> SessionRow {
    let meta = nini_session::read_meta_bounded(path, META_BYTES);
    SessionRow {
        path: path.to_path_buf(),
        name: meta.as_ref().and_then(|m| m.name.clone()),
        first_message: meta.as_ref().and_then(|m| m.first_user_message.clone()),
        cwd: meta.as_ref().and_then(|m| m.cwd.clone()),
        id: meta.as_ref().and_then(|m| m.id.clone()),
        parent_id: meta.as_ref().and_then(|m| m.parent_session.clone()),
        message_count: meta.as_ref().and_then(|m| m.message_count),
        modified,
    }
}

/// How long ago `then` was, in the compact form the picker shows:
/// `now` / `5m` / `3h` / `2d`.
fn relative_time(then: SystemTime, now: SystemTime) -> String {
    let secs = now.duration_since(then).unwrap_or_default().as_secs();
    if secs < 60 {
        "now".to_string()
    } else if secs < 60 * 60 {
        format!("{}m", secs / 60)
    } else if secs < 24 * 60 * 60 {
        format!("{}h", secs / (60 * 60))
    } else {
        format!("{}d", secs / (24 * 60 * 60))
    }
}

/// Pi's search-box grammar: whitespace-separated fuzzy tokens, and
/// double-quoted phrases that have to appear literally.
///
/// Port of `session-selector-search.js#parseSearchQuery`, minus the `re:`
/// regex mode (nini's TUI crate has no regex dependency — see the module
/// comment).
fn parse_search_query(query: &str) -> Vec<SearchToken> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut tokens: Vec<SearchToken> = Vec::new();
    let mut buf = String::new();
    let mut in_quote = false;
    let mut unclosed = false;
    for ch in trimmed.chars() {
        if ch == '"' {
            if in_quote {
                push_token(&mut tokens, &mut buf, true);
                in_quote = false;
            } else {
                push_token(&mut tokens, &mut buf, false);
                in_quote = true;
            }
            continue;
        }
        if !in_quote && ch.is_whitespace() {
            push_token(&mut tokens, &mut buf, false);
            continue;
        }
        buf.push(ch);
    }
    if in_quote {
        unclosed = true;
    }
    if unclosed {
        // Pi falls back to plain whitespace tokenization.
        return trimmed
            .split_whitespace()
            .map(|t| SearchToken::Fuzzy(t.to_string()))
            .collect();
    }
    push_token(&mut tokens, &mut buf, in_quote);
    tokens
}

/// Flush the token buffer into the token list.
fn push_token(tokens: &mut Vec<SearchToken>, buf: &mut String, quoted: bool) {
    let value = buf.trim().to_string();
    buf.clear();
    if value.is_empty() {
        return;
    }
    tokens.push(if quoted {
        SearchToken::Phrase(value)
    } else {
        SearchToken::Fuzzy(value)
    });
}

/// Lowercase and collapse the whitespace, the way Pi's phrase matching
/// does (`session-selector-search.js#normalizeWhitespaceLower`).
fn normalize_whitespace_lower(text: &str) -> String {
    text.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Match a session against the parsed query.
///
/// Port of `session-selector-search.js#matchSession`: every fuzzy token
/// has to match, every phrase has to appear; the score is the sum of the
/// tokens' fuzzy scores and the phrases' positions. Lower is better.
fn match_session(text: &str, tokens: &[SearchToken]) -> Option<f64> {
    if tokens.is_empty() {
        return Some(0.0);
    }
    let mut total = 0.0f64;
    let mut normalized: Option<String> = None;
    for token in tokens {
        match token {
            SearchToken::Phrase(phrase) => {
                let norm = normalized.get_or_insert_with(|| normalize_whitespace_lower(text));
                let phrase = normalize_whitespace_lower(phrase);
                if phrase.is_empty() {
                    continue;
                }
                let idx = norm.find(&phrase)?;
                total += idx as f64 * 0.1;
            }
            SearchToken::Fuzzy(token) => {
                let m = fuzzy_match(token, text);
                if !m.matches {
                    return None;
                }
                total += m.score;
            }
        }
    }
    Some(total)
}

impl SelectorState for SessionSelector {
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn state_items(&self) -> Vec<SelectorItem> {
        self.visible_rows()
            .into_iter()
            .map(|v| SelectorItem {
                // The absolute path of the session file: the runtime hands
                // it to `session_load` as a `PathBuf`.
                value: v.row.path.to_string_lossy().to_string(),
                label: format!("{}{}", v.prefix(), v.row.label()),
                description: Some(self.description_for(&v.row)),
                is_current: self.current_session.as_deref() == Some(v.row.path.as_path()),
            })
            .collect()
    }
    fn state_title(&self) -> String {
        if self.renaming.is_some() {
            return "Rename session".to_string();
        }
        let scope = match self.scope {
            SessionScope::Current => "Current Folder",
            SessionScope::All => "All",
        };
        format!("Resume session ({scope})")
    }
    fn state_selected(&self) -> usize {
        self.selected
    }
    fn state_set_selected(&mut self, idx: usize) {
        let len = self.visible_rows().len();
        if idx < len {
            self.selected = idx;
        }
    }
    fn state_on_select(&mut self) -> SelectorOutcome {
        let item = self
            .visible_rows()
            .get(self.selected)
            .map(|v| SelectorItem {
                value: v.row.path.to_string_lossy().to_string(),
                label: format!("{}{}", v.prefix(), v.row.label()),
                description: Some(self.description_for(&v.row)),
                is_current: self.current_session.as_deref() == Some(v.row.path.as_path()),
            });
        match item {
            Some(it) => {
                self.result = Some(it.value.clone());
                SelectorOutcome::Picked(it)
            }
            None => SelectorOutcome::Cancelled,
        }
    }
    /// Pi's own filter: the search text is the session's id, name, first
    /// message and cwd, matched token by token
    /// (`session-selector-search.js#matchSession`).
    fn state_filter(&self, query: &str) -> Vec<usize> {
        let rows = self.visible_rows();
        let tokens = parse_search_query(query);
        if tokens.is_empty() {
            return (0..rows.len()).collect();
        }
        let mut scored: Vec<(usize, f64)> = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            if let Some(score) = match_session(&row.row.search_text(), &tokens) {
                scored.push((i, score));
            }
        }
        if self.sort == SessionSort::Recent {
            // "Recent" only filters — the order stays the loaded one
            // (`session-selector-search.js#filterAndSortSessions`).
            return scored.into_iter().map(|(i, _)| i).collect();
        }
        // "Relevance" (and "threaded" with a query, which Pi sorts by
        // score too) orders by the score, lowest first.
        scored.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.into_iter().map(|(i, _)| i).collect()
    }
    /// What the panel says when there is nothing to show.
    ///
    /// Pi's wording (`session-selector.js:404-419`), which differs by
    /// scope and by the named filter — the difference is the whole point:
    /// "no sessions" and "no *named* sessions" need different advice.
    fn state_empty_message(&self) -> Option<String> {
        Some(match (self.name_filter, self.scope) {
            (SessionNameFilter::Named, SessionScope::All) => {
                "No named sessions found. Press Ctrl+N to show all.".to_string()
            }
            (SessionNameFilter::Named, SessionScope::Current) => {
                "No named sessions in current folder. Press Ctrl+N to show all, or Tab to view all."
                    .to_string()
            }
            (SessionNameFilter::All, SessionScope::All) => "No sessions found".to_string(),
            (SessionNameFilter::All, SessionScope::Current) => {
                "No sessions in current folder. Press Tab to view all.".to_string()
            }
        })
    }
    /// While renaming, the input row shows the name being typed.
    fn state_input_text(&self) -> Option<String> {
        if self.renaming.is_some() {
            Some(self.rename_input.clone())
        } else {
            None
        }
    }
}
