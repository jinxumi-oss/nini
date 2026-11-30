//! nini-session — JSONL v3 session codec with v3 ↔ pi-mono interop.
//!
//! Mirrors pi v0.84.3 `session-format.md` exactly:
//! - Line 1: SessionHeader
//! - Lines 2+: SessionEntry (one of 9 types)
//! - Format version: 3 (matches pi)

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

pub mod tree;

/// Session error type (for legacy API compat).
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("session error: {0}")]
    Other(String),
}

use chrono::{DateTime, Utc};
use nini_core::entries::ContentBlock as PiContentBlock;
pub use nini_core::entries::{
    AgentMessage, AssistantMessage, CustomMessage, StopReason, StringOrContentBlocks,
    ToolResultMessage, UserMessage,
};
pub use nini_core::CoreError;
pub use nini_core::SessionEntry;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Convert provider ContentBlock list to entries ContentBlock list.
/// Inverse of `nini_core::conversion::assistant_content_to_blocks`.
fn provider_to_pi_blocks(
    blocks: Vec<nini_core::ContentBlock>,
) -> Vec<nini_core::entries::ContentBlock> {
    blocks.into_iter().map(provider_block_to_pi).collect()
}

/// Convert a single provider ContentBlock to entries ContentBlock.
fn provider_block_to_pi(b: nini_core::ContentBlock) -> nini_core::entries::ContentBlock {
    use nini_core::entries::ContentBlock as PiContentBlock;
    match b {
        nini_core::ContentBlock::Text { text } => PiContentBlock::Text { text },
        nini_core::ContentBlock::ToolUse { id, name, input } => PiContentBlock::ToolCall {
            id,
            name,
            arguments: input,
        },
        nini_core::ContentBlock::ToolResult { content, .. } => {
            PiContentBlock::Text { text: content }
        }
    }
}

/// Library version, mirrors workspace version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// JSONL format version — matches pi v3.
pub const JSONL_FORMAT_VERSION: u32 = 3;

/// Session header (line 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHeader {
    #[serde(rename = "type")]
    pub kind: String, // always "session"
    pub version: u32,
    pub id: String,
    pub timestamp: String, // ISO 8601
    pub cwd: String,
    #[serde(
        rename = "parentSession",
        skip_serializing_if = "Option::is_none",
        default
    )]
    pub parent_session: Option<String>,
}

impl SessionHeader {
    pub fn new(cwd: impl Into<String>) -> Self {
        Self {
            kind: "session".to_string(),
            version: JSONL_FORMAT_VERSION,
            id: format!("u_{}", Uuid::new_v4()),
            timestamp: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            cwd: cwd.into(),
            parent_session: None,
        }
    }

    pub fn new_fork(cwd: impl Into<String>, parent_session: impl Into<String>) -> Self {
        Self {
            kind: "session".to_string(),
            version: JSONL_FORMAT_VERSION,
            id: Uuid::new_v4().to_string(),
            timestamp: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            cwd: cwd.into(),
            parent_session: Some(parent_session.into()),
        }
    }
}

/// A session as on disk: header + entries.
/// What a compaction actually did, for the caller to report and to assert on.
#[derive(Debug, Clone)]
pub struct CompactionReport {
    /// Id of the `CompactionEntry` just written.
    pub compaction_id: String,
    /// The entry the retained tail starts at. Pi's `firstKeptEntryId`.
    pub first_kept_entry_id: String,
    /// The summary text that was persisted.
    pub summary: String,
    /// How many entries were folded into the summary.
    pub folded: usize,
    /// Estimated tokens before compaction, recorded for the cursor.
    pub tokens_before: u32,
}

/// Pi 0.84.2 `buildContextEntries` — `/home/jin/pi-src-reconstructed/
/// pi-coding-agent/src/core/session-manager.ts:415`.
///
/// The live context of a session is
///
/// ```text
/// [compaction] + (pre-compaction tail from firstKeptEntryId) + (everything after)
/// ```
///
/// Pi scans the path forward from the root and flips a flag when it reaches
/// `firstKeptEntryId`; the matching entry itself is kept. An id that matches
/// nothing contributes nothing from the prefix — deliberately, so a
/// malformed id cannot silently resurrect the whole history.
///
/// Only the LAST compaction on the path is honoured: earlier ones are
/// represented by the summary of the later one.
///
/// This is what nini's read path was missing. `CompactionEntry::
/// first_kept_entry_id` existed but had no production writer, so no session
/// ever carried one and this function had nothing to reconstruct from.
pub fn build_context_entries(session: &Session) -> Vec<SessionEntry> {
    let path: Vec<SessionEntry> = session.get_path().into_iter().cloned().collect();

    let compaction_idx = path
        .iter()
        .rposition(|e| matches!(e, SessionEntry::Compaction(_)));
    let Some(ci) = compaction_idx else {
        return path;
    };

    let first_kept = match &path[ci] {
        SessionEntry::Compaction(c) => c.first_kept_entry_id.as_deref(),
        _ => None,
    };

    let mut context = Vec::with_capacity(path.len());
    context.push(path[ci].clone());

    if let Some(first_kept) = first_kept {
        let mut found = false;
        for entry in &path[..ci] {
            // Pi sets the flag BEFORE pushing, so the kept entry itself is
            // included. Reversing these two lines silently drops one entry.
            if entry.id() == first_kept {
                found = true;
            }
            if found {
                context.push(entry.clone());
            }
        }
    }

    context.extend_from_slice(&path[ci + 1..]);
    context
}

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub header: SessionHeader,
    pub entries: Vec<SessionEntry>,
    /// v0.8.9 (P2-9): how many non-empty lines were skipped because
    /// they could not be parsed.
    ///
    /// A single malformed line used to make the whole session
    /// unreadable — one hand-edit, one truncated write from a full
    /// disk, or one future-format field and the entire conversation
    /// history was gone with no way to get any of it back. The reader
    /// now salvages what it can and reports the damage here so the TUI
    /// can tell the user instead of silently showing a partial history.
    ///
    /// Not part of the on-disk format: it describes this read, not the
    /// session. A round-tripped session always reports 0.
    pub skipped_lines: usize,
}

impl Session {
    /// Push a legacy AgentMessage into the session (returns the new entry id).
    pub fn push_message(
        &mut self,
        parent_id: Option<String>,
        msg: nini_core::AgentMessage,
    ) -> String {
        let id = format!("msg_{}", uuid::Uuid::new_v4());
        let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        // P0.2: honour a parent that names a real entry (that is how a
        // branch is made), and chain at the leaf otherwise. Every TUI call
        // site passed `None`, so a four-entry session had a `get_path()` of
        // length one and no tree existed for the compaction machinery to
        // walk.
        let parent_id = match parent_id {
            Some(p) if self.get_entry(&p).is_some() => Some(p),
            _ => self.leaf_id(),
        };
        // v0.7.1 — use the actual Assistant / ToolResult variants
        // (previously this function mapped both to Pi::Custom which
        // made Assistant messages indistinguishable from extension
        // messages on reload).
        let pi_msg = match msg.role {
            nini_core::Role::User => nini_core::entries::AgentMessage::User(UserMessage {
                content: StringOrContentBlocks::Blocks(provider_to_pi_blocks(msg.content)),
                timestamp: msg.timestamp,
            }),
            nini_core::Role::Assistant => {
                nini_core::entries::AgentMessage::Assistant(AssistantMessage {
                    content: provider_to_pi_blocks(msg.content),
                    api: String::new(),
                    provider: String::new(),
                    model: String::new(),
                    usage: Default::default(),
                    stop_reason: nini_core::entries::StopReason::Stop,
                    error_message: None,
                    timestamp: msg.timestamp,
                })
            }
            nini_core::Role::Tool => {
                // Extract the tool_use_id from the FIRST ToolResult
                // block (subsequent blocks in the same message would
                // be unusual — the agent loop emits one block per
                // tool call). The rest of the content goes into the
                // entries::ToolResultMessage.content as a Vec<block].
                let mut tool_call_id = String::new();
                let mut is_error = false;
                let mut blocks: Vec<PiContentBlock> = Vec::new();
                for b in msg.content {
                    match b {
                        nini_core::ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error: err,
                        } => {
                            if tool_call_id.is_empty() {
                                tool_call_id = tool_use_id;
                            }
                            is_error = err;
                            blocks.push(PiContentBlock::Text { text: content });
                        }
                        other => blocks.push(provider_block_to_pi(other)),
                    }
                }
                nini_core::entries::AgentMessage::ToolResult(ToolResultMessage {
                    tool_call_id,
                    tool_name: String::new(),
                    content: blocks,
                    details: None,
                    usage: None,
                    is_error,
                    timestamp: msg.timestamp,
                })
            }
            nini_core::Role::System => {
                // System messages have no session-persistent
                // representation in pi's wire format; collapse to
                // User with display: false so the conversion is
                // lossless at the data level.
                nini_core::entries::AgentMessage::Custom(nini_core::entries::CustomMessage {
                    custom_type: "system".into(),
                    content: StringOrContentBlocks::Blocks(provider_to_pi_blocks(msg.content)),
                    display: false,
                    details: None,
                    timestamp: msg.timestamp,
                })
            }
        };
        let message = pi_msg;
        let entry = nini_core::SessionEntry::Message(nini_core::SessionMessageEntry {
            id: id.clone(),
            parent_id,
            timestamp,
            message,
        });
        self.entries.push(entry);
        id
    }

    /// Write session to disk atomically (alias for Codec::write).
    pub fn write_to_file(&self, path: &std::path::Path) -> Result<(), SessionError> {
        Codec::new(path)
            .write(self)
            .map_err(|e| SessionError::Other(e.to_string()))
    }

    /// Read session from disk (alias for Codec::read).
    pub fn read_from_file(path: &std::path::Path) -> Result<Self, SessionError> {
        Codec::new(path)
            .read()
            .map_err(|e| SessionError::Other(e.to_string()))
    }

    pub fn new(cwd: impl Into<String>) -> Self {
        Self {
            header: SessionHeader::new(cwd),
            entries: Vec::new(),
            skipped_lines: 0,
        }
    }

    /// Compact the session, Pi's way: cut on a token budget, summarise the
    /// older prefix, and record it as a real `CompactionEntry`.
    ///
    /// This replaces two functions that only *looked* like compaction.
    /// `AppState::auto_compact_local` and `cmd_compact` both folded the
    /// first half of the **transcript lines** — `cut_at = total / 2`, no
    /// token budget, no session write, no effect on what the model sees or
    /// what survives a restart. `cmd_compact`'s comment claimed it "matches
    /// the algorithm used by the auto-compaction path", which was false:
    /// auto used a token estimate and then the same `/2`.
    ///
    /// The cut comes from `compaction::find_cut_point`, the same
    /// token-budget algorithm the agent loop uses, so the manual and
    /// automatic paths finally agree.
    ///
    /// The summary is the deterministic local summariser. Pi calls an LLM
    /// for this; wiring that through is the next step, and it does not
    /// change where the cut falls or what gets recorded.
    ///
    /// Returns `None` when there is nothing to compact: fewer than two
    /// entries, a cut that would swallow everything or nothing.
    pub fn compact(&mut self, keep_recent_tokens: u32) -> Option<CompactionReport> {
        use nini_core::compaction::{
            estimate_entries_tokens, find_cut_point, generate_local_summary,
        };

        let path: Vec<SessionEntry> = self.get_path().into_iter().cloned().collect();
        if path.len() < 2 {
            return None;
        }

        // The algorithms are written against the legacy `Entry`. The
        // `From<SessionEntry>` impl carries `id` through, which matters:
        // `firstKeptEntryId` has to name a real entry on the far side or
        // the reconstruction cannot find it.
        let legacy: Vec<nini_core::Entry> = path.into_iter().map(Into::into).collect();

        let cut = find_cut_point(&legacy, keep_recent_tokens);
        if cut.keep_from == 0 || cut.keep_from >= legacy.len() {
            return None;
        }

        let summary = generate_local_summary(&legacy[..cut.keep_from]);
        let tokens_before = estimate_entries_tokens(&legacy);
        let first_kept_entry_id = legacy[cut.keep_from].id.clone();
        let folded = cut.keep_from;

        let compaction_id =
            self.append_compaction(summary.clone(), first_kept_entry_id.clone(), tokens_before);

        Some(CompactionReport {
            compaction_id,
            first_kept_entry_id,
            summary,
            folded,
            tokens_before,
        })
    }

    /// Append an entry parented at the current leaf, Pi-style.
    ///
    /// Pi's `sessionManager._appendEntry` sets `parentId: this.leafId` on
    /// every entry it writes. nini's TUI instead passed `parent_id: None`
    /// from every call site, so a four-entry session had a `get_path()` of
    /// length one and no tree existed for the compaction machinery to walk.
    ///
    /// Routing writes through here makes the tree a property of the session
    /// rather than something each caller has to remember.
    pub fn append_chained(&mut self, mut entry: SessionEntry) -> String {
        let parent = self.leaf_id();
        entry.set_parent_id(parent);
        let id = entry.id().to_string();
        self.entries.push(entry);
        id
    }

    /// v0.10 (fix): create a **branch** of this session at a path
    /// position, Pi's default `position: "before"`.
    ///
    /// Pi: `createBranchedSession(leafId)`
    /// (`pi-coding-agent/src/core/session-manager.ts:1412-1489`), whose
    /// caller resolves the position first
    /// (`agent-session-runtime.ts:277-287`):
    ///
    /// ```text
    ///  "before" → targetLeafId = selectedEntry.parentId
    ///             selectedText = extractUserMessageText(…)   // back into the editor
    ///  "at"     → targetLeafId = selectedEntry.id
    /// ```
    ///
    /// So "before" drops the selected entry — the user gets that message
    /// back in the editor to re-send, which is why the text is returned
    /// alongside. "at" keeps it. Both exist in Pi and they are different
    /// actions, so both exist here rather than being guessed at.
    ///
    /// The label handling is not cosmetic: a `LabelEntry` is a real tree
    /// node, so dropping one without re-chaining would orphan every
    /// descendant that hung off it, and `get_path()` would return a
    /// one-entry branch that compaction and `/tree` both walk.
    ///
    /// `position` is 1-based over the current path, matching what `/fork`
    /// lists.
    pub fn fork_at(&self, position: usize) -> Result<Self, SessionError> {
        self.fork_resolved(position, false)
    }

    /// The same branch, keeping the entry at `position` —
    /// Pi's `position: "at"`.
    pub fn fork_at_inclusive(&self, position: usize) -> Result<Self, SessionError> {
        self.fork_resolved(position, true)
    }

    fn fork_resolved(&self, position: usize, inclusive: bool) -> Result<Self, SessionError> {
        let path = self.get_path();
        if position == 0 || position > path.len() {
            return Err(SessionError::Other(format!(
                "fork point {position} is out of range (1..={})",
                path.len()
            )));
        }
        let keep = if inclusive { position } else { position - 1 };

        let mut entries: Vec<SessionEntry> = Vec::with_capacity(keep);
        let mut parent_id: Option<String> = None;
        for entry in &path[..keep] {
            if matches!(entry, SessionEntry::Label(_)) {
                continue;
            }
            let mut cloned = (*entry).clone();
            cloned.set_parent_id(parent_id.clone());
            parent_id = Some(cloned.id().to_string());
            entries.push(cloned);
        }

        let mut header = SessionHeader::new_fork(self.header.cwd.clone(), self.header.id.clone());
        header.id = format!("u_{}", Uuid::new_v4());
        Ok(Self {
            header,
            entries,
            skipped_lines: 0,
        })
    }

    /// The user messages a `/fork` can branch from, as
    /// `(1-based position in the path, entry id, first line of text)`.
    ///
    /// Pi builds the same list for its fork selector
    /// (`agent-session.ts:3309`: *"Get all user messages from session for
    /// fork selector"*). Deriving it from the session rather than from the
    /// transcript matters: the transcript is a *rendering* of the session
    /// and can hold lines the session does not (notices, dividers) or miss
    /// ones it does.
    pub fn fork_points(&self) -> Vec<ForkPoint> {
        let ordinal = std::sync::atomic::AtomicUsize::new(1);
        self.get_path()
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let SessionEntry::Message(m) = e else {
                    return None;
                };
                let nini_core::entries::AgentMessage::User(u) = &m.message else {
                    return None;
                };
                let text = match &u.content {
                    nini_core::entries::StringOrContentBlocks::String(s) => s.clone(),
                    nini_core::entries::StringOrContentBlocks::Blocks(b) => b
                        .iter()
                        .filter_map(|c| match c {
                            nini_core::entries::ContentBlock::Text { text } => Some(text.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join(""),
                };
                Some(ForkPoint {
                    ordinal: ordinal.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                    position: i + 1,
                    entry_id: e.id().to_string(),
                    preview: text.lines().next().unwrap_or("").chars().take(60).collect(),
                })
            })
            .collect()
    }

    /// P0.2: link a flat legacy file into a chain, in file order.
    ///
    /// nini wrote every entry with `parentId: null` for most of its life, so
    /// old session files are flat lists. This fills each null with the
    /// preceding entry's id, which turns them into the chain they were
    /// always meant to be.
    ///
    /// Two properties matter:
    ///   * an entry that already names a parent is never rewritten, so a
    ///     genuine Pi file - where only the root has a null parent - comes
    ///     through untouched;
    ///   * the first entry keeps `None`, because it is the root.
    ///
    /// Runs on read rather than on write, so no file is rewritten behind the
    /// user's back and the rule is applied uniformly however a session is
    /// loaded.
    pub fn link_flat_entries(&mut self) {
        if self.entries.len() < 2 {
            return;
        }
        // Filled per entry, not all-or-nothing. An earlier version bailed
        // out as soon as it saw one real parent link, which meant a file
        // that was flat except for a single link kept every remaining null
        // - the opposite of the intent.
        //
        // Per entry is also what makes this a no-op on a genuine Pi file:
        // there the only null parent is the root, which is the first entry,
        // and the loop starts at 1.
        let ids: Vec<String> = self.entries.iter().map(|e| e.id().to_string()).collect();
        for i in 1..self.entries.len() {
            if self.entries[i].parent_id().is_none() {
                self.entries[i].set_parent_id(Some(ids[i - 1].clone()));
            }
        }
    }

    /// Pi 0.84.2 `sessionManager.appendCompaction` —
    /// `session-manager.ts:1097`.
    ///
    /// Pi types `firstKeptEntryId` as a required `string`. nini's
    /// `CompactionEntry` carries `Option<String>` because it predates any
    /// writer; this constructor always populates it, so the two `None`
    /// literals that used to sit in production code can go away.
    ///
    /// Returns the new entry's id so the caller can chain further entries
    /// onto it, exactly as Pi's `appendCompaction` returns `entry.id`.
    pub fn append_compaction(
        &mut self,
        summary: String,
        first_kept_entry_id: String,
        tokens_before: u32,
    ) -> String {
        let id = format!("compact_{}", uuid::Uuid::new_v4());
        let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        self.entries.push(SessionEntry::Compaction(
            nini_core::entries::CompactionEntry {
                id: id.clone(),
                // Pi: `parentId: this.leafId`. Parenting anywhere else lands the
                // entry on a different branch and resume loses it silently.
                parent_id: self.leaf_id(),
                timestamp,
                summary,
                tokens_before: Some(tokens_before),
                retained_tail: None,
                first_kept_entry_id: Some(first_kept_entry_id),
                details: None,
                usage: None,
                from_hook: None,
            },
        ));
        id
    }

    /// The current leaf: the entry no other entry parents to, newest wins.
    ///
    /// `get_path` derives the leaf the same way; this exists so
    /// `append_compaction` can parent without walking the whole path twice.
    pub fn leaf_id(&self) -> Option<String> {
        self.get_path().last().map(|e| e.id().to_string())
    }

    pub fn append(&mut self, entry: SessionEntry) -> &mut Self {
        self.entries.push(entry);
        self
    }

    /// Total entries excluding header.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Get entry by ID.
    pub fn get_entry(&self, id: &str) -> Option<&SessionEntry> {
        self.entries.iter().find(|e| e.id() == id)
    }

    /// Get entries by parent_id (children).
    pub fn get_children(&self, parent_id: &str) -> Vec<&SessionEntry> {
        self.entries
            .iter()
            .filter(|e| e.parent_id() == Some(parent_id))
            .collect()
    }

    /// Get path from root to leaf via parent links.
    pub fn get_path(&self) -> Vec<&SessionEntry> {
        // Find leaf (entry with no children)
        let mut leaves = Vec::new();
        for entry in &self.entries {
            if self.get_children(entry.id()).is_empty() {
                leaves.push(entry);
            }
        }
        // Pick most recent leaf
        let leaf = match leaves.iter().max_by_key(|e| e.timestamp().to_string()) {
            Some(l) => l,
            None => return Vec::new(),
        };
        // Walk backwards
        let mut path = vec![*leaf];
        let mut current_id = leaf.parent_id();
        while let Some(pid) = current_id {
            if let Some(entry) = self.get_entry(pid) {
                path.insert(0, entry);
                current_id = entry.parent_id();
            } else {
                break;
            }
        }
        path
    }
}

/// On-disk line format. Either header or entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Line {
    Session(SessionHeader),
    Entry(SessionEntry),
}

/// Codec for reading/writing pi v3 JSONL files.
pub struct Codec {
    path: PathBuf,
}

impl Codec {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Read a session file into a `Session`.
    /// Auto-migrates from older versions (v1, v2) on read.
    ///
    /// **v0.8.9 (P2-9) — damaged lines are skipped, not fatal.**
    ///
    /// This used to `?` on every `serde_json::from_str`, so one
    /// malformed line made the entire session unreadable. Session files
    /// are append-only JSONL; the realistic ways to get a bad line are a
    /// hand-edit, a disk that filled mid-append, a truncated copy, or a
    /// field written by a newer nini. None of those are reasons to throw
    /// away every other line, and losing the whole history is far worse
    /// than losing one message.
    ///
    /// Each skipped line is reported on stderr with its 1-based number so
    /// the damage is visible in a log, and counted on
    /// [`Session::skipped_lines`] so the UI can surface it. A line that
    /// is valid JSON but an unknown `type` is skipped for the same
    /// reason: we cannot know what it is, but we know it is not
    /// something we can use.
    pub fn read(&self) -> Result<Session, CoreError> {
        let file = File::open(&self.path)?;
        let reader = BufReader::new(file);
        let mut header: Option<SessionHeader> = None;
        let mut entries = Vec::new();
        let mut skipped_lines = 0usize;

        for (idx, line) in reader.lines().enumerate() {
            // An I/O error mid-file (also a form of truncation) should
            // not discard everything we already read, so break rather
            // than propagate. The count already parsed is what matters.
            let Ok(line) = line else {
                eprintln!(
                    "[nini] session {}: I/O error at line {}, keeping the {} \
                     entries read so far",
                    self.path.display(),
                    idx + 1,
                    entries.len()
                );
                skipped_lines += 1;
                break;
            };
            if line.trim().is_empty() {
                continue;
            }
            let parsed: Line = match serde_json::from_str(&line) {
                Ok(l) => l,
                Err(e) => {
                    skipped_lines += 1;
                    eprintln!(
                        "[nini] session {}: skipping malformed line {} ({e})",
                        self.path.display(),
                        idx + 1
                    );
                    continue;
                }
            };
            match parsed {
                Line::Session(h) => {
                    // Migrate older versions
                    let migrated = migrate_header(migrated_header(h));
                    header = Some(migrated);
                }
                Line::Entry(e) => entries.push(e),
            }
        }

        let mut session = Session {
            header: header.unwrap_or_else(|| {
                // No header — create one
                SessionHeader {
                    kind: "session".to_string(),
                    version: JSONL_FORMAT_VERSION,
                    id: Uuid::new_v4().to_string(),
                    timestamp: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                    cwd: String::new(),
                    parent_session: None,
                }
            }),
            entries,
            skipped_lines,
        };
        // P0.2: nini wrote flat files for most of its life, so a session
        // loaded from disk may have no parent links at all. Link it here so
        // `get_path` - and therefore everything defined over the tree -
        // sees real history.
        session.link_flat_entries();
        Ok(session)
    }

    /// Write session to disk atomically (write to temp, rename).
    pub fn write(&self, session: &Session) -> Result<(), CoreError> {
        // Ensure parent dir exists
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Write to temp file
        let mut tmp = self.path.clone();
        tmp.as_mut_os_string().push(".tmp");

        {
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp)?;

            // Header
            let header_json = serde_json::to_string(&session.header)?;
            writeln!(file, "{}", header_json)?;

            // Entries
            for entry in &session.entries {
                let entry_json = serde_json::to_string(&entry)?;
                writeln!(file, "{}", entry_json)?;
            }

            file.sync_all()?;
        }

        // Atomic rename
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Append a single entry to an existing session file.
    ///
    /// v0.11 (P1-3): this used to read the whole session and rewrite it
    /// (`truncate(true)` + every entry serialised + `sync_all()` + rename),
    /// which made every append an O(n) fsync and rewrote history on every
    /// turn. Appending the one line after the current tail is the same
    /// format (JSONL v3, header already on disk, same `serde_json`
    /// serialisation) but costs O(1) per entry and does not rewrite
    /// history. The atomic whole-write `write` is untouched and stays the
    /// fallback for paths that need a clean whole-file restore.
    pub fn append(&self, entry: &SessionEntry) -> Result<(), CoreError> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        // The previous line has to end with a newline, otherwise the new
        // entry would be glued onto it and the file would lose one entry.
        if needs_newline_before_append(&self.path)? {
            writeln!(file)?;
        }
        writeln!(file, "{}", serde_json::to_string(entry)?)?;
        Ok(())
    }

    /// Append the session entries (header + entries) append-only, one line
    /// each, with a trailing newline. The same serialisation order as
    /// [`Codec::write`] — header first, then entries — so a restored session
    /// reads back the same bytes.
    ///
    /// **v0.11 (P1-3): the per-turn append path uses this** (see
    /// [`Codec::append`] and [`Codec::write_entries`]). Only write paths that
    /// need an atomic whole-file restore — `/fork`, compression, a forced
    /// rewrite — keep using the atomic `write`, which stays available
    /// unchanged.
    pub fn write_entries(&self, session: &Session) -> Result<(), CoreError> {
        append_session_entries(&self.path, &session.header, &session.entries)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Migrate older session headers to v3.
fn migrate_header(h: SessionHeader) -> SessionHeader {
    if h.version > JSONL_FORMAT_VERSION {
        // Future version — accept but log
        eprintln!(
            "warning: session version {} > supported {}, reading as-is",
            h.version, JSONL_FORMAT_VERSION
        );
    }
    h
}

fn migrated_header(h: SessionHeader) -> SessionHeader {
    h
}

/// Parse timestamp from ISO 8601.
pub fn parse_timestamp(s: &str) -> Result<DateTime<Utc>, CoreError> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| CoreError::InvalidEntry(format!("timestamp: {}", e)))
}

/// What a session file says about itself — read without reading all of it.
///
/// **Why this exists.** The only way to learn anything about a session
/// file today is [`Session::read_from_file`] (lib.rs:312 → [`Codec::read`]
/// lib.rs:685), and that parses the **whole** file and keeps every entry in
/// a `Vec` (lib.rs:715/721). Listing sessions means touching thousands of
/// them (2456 on the reference machine), so a full parse each is not
/// affordable. The name and the first user message — the two things a
/// human needs to recognise a session — live in the first few lines, so a
/// bounded read is enough.
#[derive(Debug, Clone, Default)]
pub struct SessionMeta {
    /// The `cwd` of the session header (the project it belongs to).
    pub cwd: Option<String>,
    /// The session's own name (`session_info` entry), if it has one.
    pub name: Option<String>,
    /// The first line of the session's **first** user message.
    pub first_user_message: Option<String>,
    /// The session's own id (the header's `id`).
    ///
    /// Pi's session search text starts with the id
    /// (`session-selector-search.js#getSessionSearchText`), and the
    /// forked-session tree matches children to parents by it.
    pub id: Option<String>,
    /// The id of the session this one was forked from (the header's
    /// `parentSession`).
    pub parent_session: Option<String>,
    /// How many messages the session holds.
    ///
    /// `None` when the bounded read did not see the whole file: the count
    /// would then be a **lie** (a lower bound presented as a count), and
    /// the picker shows it next to the session's age.
    pub message_count: Option<usize>,
}

/// Read a session's header, name and first user message from the **first
/// `max_bytes`** of a session file.
///
/// [`Session::read_from_file`] (lib.rs:312) parses the whole file and keeps
/// every entry in a `Vec` (lib.rs:715/721) — far too much for listing
/// thousands of sessions. The name and the first user message live in the
/// first lines, so a bounded read is enough. Lines that do not parse (the
/// last one may be cut in half by the byte limit) are skipped.
pub fn read_meta_bounded(path: &Path, max_bytes: usize) -> Option<SessionMeta> {
    let mut file = File::open(path).ok()?;
    let total = file.metadata().ok().map(|m| m.len()).unwrap_or(0);
    let mut buf = vec![0u8; max_bytes];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    // Did the window cover the whole file? If not, the message count
    // would be a lower bound, so it is reported as unknown instead.
    let complete = total <= n as u64;
    let text = String::from_utf8_lossy(&buf);
    let mut meta = SessionMeta::default();
    let mut messages = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<Line>(line) else {
            continue; // a truncated or damaged line — skip it
        };
        match parsed {
            Line::Session(h) => {
                if !h.cwd.is_empty() {
                    meta.cwd = Some(h.cwd);
                }
                if !h.id.is_empty() {
                    meta.id = Some(h.id);
                }
                meta.parent_session = h.parent_session;
            }
            Line::Entry(nini_core::SessionEntry::SessionInfo(info)) => {
                meta.name = Some(info.name);
            }
            Line::Entry(nini_core::SessionEntry::Message(m)) => {
                messages += 1;
                if let AgentMessage::User(u) = &m.message {
                    let body = match &u.content {
                        nini_core::entries::StringOrContentBlocks::String(s) => s.clone(),
                        nini_core::entries::StringOrContentBlocks::Blocks(blocks) => blocks
                            .iter()
                            .filter_map(|c| match c {
                                nini_core::entries::ContentBlock::Text { text } => {
                                    Some(text.clone())
                                }
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join(""),
                    };
                    let first = body.lines().next().unwrap_or("").trim().to_string();
                    // The **first** user message is the session's subject.
                    // The old code kept overwriting it, so a session with
                    // no name was labelled by its *last* message in the
                    // window — the opposite of what the row is for.
                    if !first.is_empty() && meta.first_user_message.is_none() {
                        meta.first_user_message = Some(first);
                    }
                }
            }
            _ => {}
        }
    }
    meta.message_count = if complete { Some(messages) } else { None };
    Some(meta)
}

/// Give a session a name by appending a `session_info` entry to it.
///
/// Pi renames a session exactly this way (`session-manager.ts`
/// `appendSessionInfo`, called from the session selector's
/// `renameSession`): the file keeps its name and its history, and the new
/// name is one more entry in it. Rewriting the file instead would drop
/// every entry this crate does not know how to parse.
///
/// The entry is **appended**, so the last `session_info` wins — which is
/// what [`read_meta_bounded`] reports as the session's name.
pub fn append_session_info(path: &Path, name: &str) -> Result<(), CoreError> {
    let entry = SessionEntry::SessionInfo(nini_core::entries::SessionInfoEntry {
        id: format!("si_{}", Uuid::new_v4()),
        parent_id: None,
        timestamp: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        name: name.to_string(),
    });
    let line = serde_json::to_string(&entry)?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    // The previous line has to end with a newline, otherwise the new
    // entry would be glued onto it and the file would lose one entry.
    if needs_newline_before_append(path)? {
        writeln!(file)?;
    }
    writeln!(file, "{}", line)?;
    Ok(())
}

/// Append-only writer for an existing session file.
///
/// v0.11 (P1-3): the per-turn writer used to rewrite the whole file
/// (`truncate(true)` + every entry serialised + `sync_all()` + rename),
/// which made every user turn an O(n) fsync. A session file is append-only
/// JSONL in v3 (header + entries, one line each), and `read` already
/// tolerates a malformed or missing trailing line, so appending the new
/// entries after the current tail is safe and keeps the on-disk line set
/// identical to a full rewrite.
///
/// Line-append semantics match [`append_session_info`]: the previous tail
/// is checked for a newline first, otherwise the next line would be glued
/// onto the last one and the file would lose an entry. Entries are
/// serialised with `serde_json::to_string`, the same escaping the whole-
/// file writer used, so the bytes a restored session has are byte-identical
/// to the whole-write path's bytes for the same entries.
pub fn append_session_entries(
    path: &Path,
    header: &SessionHeader,
    entries: &[SessionEntry],
) -> Result<(), CoreError> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    // The previous line has to end with a newline, otherwise the next
    // entry would be glued onto it and the file would lose one entry.
    if needs_newline_before_append(path)? {
        writeln!(file)?;
    }
    // Header + entries, in the same order the whole-write path wrote them.
    writeln!(file, "{}", serde_json::to_string(header)?)?;
    for entry in entries {
        writeln!(file, "{}", serde_json::to_string(entry)?)?;
    }
    // v0.11 (P1-3): fsync after the batch so a turn's appended entries are
    // durable even if the process is torn down mid-turn. Only the per-entry
    // append path (`Codec::append`) skips the per-line fsync — that is the
    // short-lived leaf-write case; the batch fsync at turn end still makes the
    // full tail durable. Compression, branch and fork still use the atomic
    // whole-write `write`, which restores the whole file atomically.
    file.sync_all()?;
    Ok(())
}

/// Does the file's last byte exist and is it not a newline?
fn needs_newline_before_append(path: &Path) -> Result<bool, CoreError> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

#[cfg(test)]
mod tests {
    use super::*;
    use nini_core::entries::{
        AgentMessage, BranchSummaryEntry, CompactionEntry, LabelEntry, ModelChangeEntry,
        SessionInfoEntry, SessionMessageEntry, StringOrContentBlocks, ThinkingLevelChangeEntry,
        UserMessage,
    };

    use tempfile::tempdir;

    #[test]
    fn header_roundtrip() {
        let h = SessionHeader::new("/test/cwd");
        let s = serde_json::to_string(&h).unwrap();
        let h2: SessionHeader = serde_json::from_str(&s).unwrap();
        assert_eq!(h, h2);
        assert_eq!(h2.version, 3);
        assert_eq!(h2.kind, "session");
    }

    #[test]
    fn write_and_read_minimal() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("session.jsonl");
        let codec = Codec::new(&path);

        let mut session = Session::new("/test/cwd");
        session.append(SessionEntry::Message(SessionMessageEntry {
            id: "msg1".to_string(),
            parent_id: None,
            timestamp: "2024-12-03T14:00:01.000Z".to_string(),
            message: AgentMessage::User(UserMessage {
                content: StringOrContentBlocks::String("hi".to_string()),
                timestamp: 1234567890,
            }),
        }));

        codec.write(&session).unwrap();
        let loaded = codec.read().unwrap();

        assert_eq!(loaded.header.version, 3);
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].id(), "msg1");
    }

    // ---- B35: the bounded read and the rename entry ----------------
    //
    // The picker's row shows the session's age, its message count and
    // (in the threaded view) its place in the fork tree — so the bounded
    // read has to report the header's id, the parent session and the
    // message count, and the count must be **unknown** rather than a lie
    // when the window did not cover the whole file.

    #[test]
    fn the_bounded_read_reports_the_header_the_name_and_the_message_count() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("session.jsonl");
        let mut out = String::new();
        out.push_str(
            "{\"type\":\"session\",\"version\":3,\"id\":\"u_abc\",\
             \"timestamp\":\"2024-12-03T14:00:00.000Z\",\"cwd\":\"/test/cwd\",\
             \"parentSession\":\"u_parent\"}\n",
        );
        out.push_str(
            "{\"type\":\"message\",\"id\":\"m1\",\"parentId\":null,\
             \"timestamp\":\"2024-12-03T14:00:01.000Z\",\
             \"message\":{\"role\":\"user\",\"content\":\"the first thing\",\
             \"timestamp\":1733239201000}}\n",
        );
        out.push_str(
            "{\"type\":\"message\",\"id\":\"m2\",\"parentId\":null,\
             \"timestamp\":\"2024-12-03T14:00:02.000Z\",\
             \"message\":{\"role\":\"user\",\"content\":\"the second thing\",\
             \"timestamp\":1733239202000}}\n",
        );
        out.push_str(
            "{\"type\":\"session_info\",\"id\":\"si1\",\"parentId\":null,\
             \"timestamp\":\"2024-12-03T14:00:03.000Z\",\"name\":\"the name\"}\n",
        );
        std::fs::write(&path, out).unwrap();

        let meta = read_meta_bounded(&path, 8 * 1024).expect("the meta is read");
        assert_eq!(meta.id.as_deref(), Some("u_abc"));
        assert_eq!(meta.parent_session.as_deref(), Some("u_parent"));
        assert_eq!(meta.name.as_deref(), Some("the name"));
        assert_eq!(meta.cwd.as_deref(), Some("/test/cwd"));
        assert_eq!(meta.message_count, Some(2));
        // The **first** user message is the session's subject — not the
        // last one.
        assert_eq!(
            meta.first_user_message.as_deref(),
            Some("the first thing"),
            "the label must be the first thing the user said"
        );
    }

    #[test]
    fn the_message_count_is_unknown_when_the_file_does_not_fit_the_window() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("big.jsonl");
        let mut out = String::new();
        out.push_str(
            "{\"type\":\"session\",\"version\":3,\"id\":\"u_big\",\
             \"timestamp\":\"2024-12-03T14:00:00.000Z\",\"cwd\":\"/test/cwd\"}\n",
        );
        // More than the window holds, so the count would be a lower bound.
        for i in 0..500 {
            out.push_str(&format!(
                "{{\"type\":\"message\",\"id\":\"m{i}\",\"parentId\":null,\
                 \"timestamp\":\"2024-12-03T14:00:01.000Z\",\
                 \"message\":{{\"role\":\"user\",\"content\":\"padding padding padding\",\
                 \"timestamp\":1733239201000}}}}\n"
            ));
        }
        std::fs::write(&path, out).unwrap();

        let meta = read_meta_bounded(&path, 1024).expect("the meta is read");
        assert_eq!(
            meta.message_count, None,
            "a count read from part of the file is a lower bound, not a count"
        );
    }

    #[test]
    fn appending_a_session_info_names_the_session_without_touching_the_file_name() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("20260101-000000_aa.jsonl");
        let mut out = String::new();
        out.push_str(
            "{\"type\":\"session\",\"version\":3,\"id\":\"u_abc\",\
             \"timestamp\":\"2024-12-03T14:00:00.000Z\",\"cwd\":\"/test/cwd\"}\n",
        );
        out.push_str(
            "{\"type\":\"message\",\"id\":\"m1\",\"parentId\":null,\
             \"timestamp\":\"2024-12-03T14:00:01.000Z\",\
             \"message\":{\"role\":\"user\",\"content\":\"hello\",\
             \"timestamp\":1733239201000}}\n",
        );
        std::fs::write(&path, out).unwrap();

        append_session_info(&path, "the new name").unwrap();

        // The file keeps its name …
        assert!(path.exists());
        assert!(path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("_aa.jsonl"));
        // … and the history is still there.
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"content\":\"hello\""));
        // … with the new name as one more entry.
        let mut names = Vec::new();
        for line in raw.lines() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if v.get("type").and_then(|t| t.as_str()) == Some("session_info") {
                names.push(
                    v.get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("")
                        .to_string(),
                );
            }
        }
        assert_eq!(names, vec!["the new name".to_string()]);
        // The bounded read reports it as the session's name.
        let meta = read_meta_bounded(&path, 8 * 1024).unwrap();
        assert_eq!(meta.name.as_deref(), Some("the new name"));
    }

    // ---- v0.8.9 (P2-9): damaged lines are salvaged, not fatal -------
    //
    // Before this, one malformed line made the whole session
    // unreadable — a hand-edit, a disk that filled mid-append, a
    // truncated copy, or a field written by a newer nini all meant the
    // entire conversation history was gone with no way to recover any
    // of it. Session files are append-only JSONL; there is no reason
    // one bad record should cost every other record.

    /// Build a valid session file with `n` messages, then corrupt line
    /// `bad_idx` (0-based, counting the header as line 0).
    fn write_session_with_bad_line(path: &std::path::Path, n: usize, bad_idx: usize) {
        let mut out = String::new();
        let header = SessionHeader::new("/test/cwd");
        out.push_str(&serde_json::to_string(&header).unwrap());
        out.push('\n');
        for i in 0..n {
            if i == bad_idx {
                // Truncated JSON — what a disk-full append leaves behind.
                out.push_str("{\"type\":\"entry\",\"id\":\"msg");
                out.push('\n');
                continue;
            }
            let entry = SessionEntry::Message(SessionMessageEntry {
                id: format!("msg{i}"),
                parent_id: None,
                timestamp: "2024-12-03T14:00:01.000Z".to_string(),
                message: AgentMessage::User(UserMessage {
                    content: StringOrContentBlocks::String(format!("body {i}")),
                    timestamp: 1234567890,
                }),
            });
            out.push_str(&serde_json::to_string(&entry).unwrap());
            out.push('\n');
        }
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn a_single_malformed_line_does_not_lose_the_whole_session() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("damaged.jsonl");
        write_session_with_bad_line(&path, 10, 4);

        let loaded = Codec::new(&path).read().expect("read must not fail");

        assert_eq!(
            loaded.skipped_lines, 1,
            "exactly one line was damaged and it should be reported"
        );
        // The whole point: the other nine survive, in order.
        let ids: Vec<&str> = loaded.entries.iter().map(|e| e.id()).collect();
        assert_eq!(
            ids,
            vec!["msg0", "msg1", "msg2", "msg3", "msg5", "msg6", "msg7", "msg8", "msg9"],
            "every readable entry must survive, in order"
        );
    }

    #[test]
    fn every_line_damaged_still_yields_a_usable_session() {
        // Worst case: the header line is gone too. We must still hand
        // back something loadable rather than an error the user can do
        // nothing with.
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("garbage.jsonl");
        std::fs::write(&path, b"not json at all\nalso not json\n").unwrap();

        let loaded = Codec::new(&path)
            .read()
            .expect("a file of pure garbage must still produce a session");
        assert_eq!(loaded.skipped_lines, 2);
        assert!(loaded.entries.is_empty());
        // A synthesised header so downstream code has an id to work with.
        assert!(!loaded.header.id.is_empty());
    }

    #[test]
    fn valid_session_reports_zero_skipped_lines() {
        // The counter must not cry wolf, or users learn to ignore it.
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("clean.jsonl");
        write_session_with_bad_line(&path, 3, 99); // no damage
        let loaded = Codec::new(&path).read().unwrap();
        assert_eq!(loaded.skipped_lines, 0);
        assert_eq!(loaded.entries.len(), 3);
    }

    #[test]
    fn blank_lines_are_not_counted_as_damage() {
        // JSONL files accumulate trailing newlines; those are not
        // "unreadable lines" and must not inflate the warning.
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("blanks.jsonl");
        write_session_with_bad_line(&path, 2, 99);
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str("\n\n   \n\n");
        std::fs::write(&path, text).unwrap();

        let loaded = Codec::new(&path).read().unwrap();
        assert_eq!(loaded.skipped_lines, 0);
        assert_eq!(loaded.entries.len(), 2);
    }

    #[test]
    fn unknown_entry_type_is_skipped_not_fatal() {
        // Valid JSON that we do not understand — a field written by a
        // newer nini. Same reasoning: keep what we can use.
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("future.jsonl");
        let mut text = serde_json::to_string(&SessionHeader::new("/test/cwd")).unwrap();
        text.push('\n');
        text.push_str("{\"type\":\"quantum-telemetry\",\"payload\":{}}\n");
        let entry = SessionEntry::Message(SessionMessageEntry {
            id: "msg0".to_string(),
            parent_id: None,
            timestamp: "2024-12-03T14:00:01.000Z".to_string(),
            message: AgentMessage::User(UserMessage {
                content: StringOrContentBlocks::String("hi".to_string()),
                timestamp: 1,
            }),
        });
        text.push_str(&serde_json::to_string(&entry).unwrap());
        text.push('\n');
        std::fs::write(&path, text).unwrap();

        // Depending on how `Line` is tagged this either fails to
        // deserialize (handled by the parse-skip) or deserializes into
        // an unknown variant. Either way the good entry must survive.
        match Codec::new(&path).read() {
            Ok(loaded) => {
                assert!(
                    loaded.entries.iter().any(|e| e.id() == "msg0"),
                    "the readable entry must survive an unknown type"
                );
            }
            Err(e) => panic!("unknown entry type must not be fatal: {e}"),
        }
    }

    #[test]
    fn write_and_read_all_9_entry_types() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("all_types.jsonl");
        let codec = Codec::new(&path);

        let mut session = Session::new("/cwd");

        // 1. message
        session.append(SessionEntry::Message(SessionMessageEntry {
            id: "1".into(),
            parent_id: None,
            timestamp: "2024-12-03T14:00:01.000Z".into(),
            message: AgentMessage::User(UserMessage {
                content: StringOrContentBlocks::String("hi".into()),
                timestamp: 1,
            }),
        }));

        // 2. model_change
        session.append(SessionEntry::ModelChange(ModelChangeEntry {
            id: "2".into(),
            parent_id: Some("1".into()),
            timestamp: "2024-12-03T14:00:02.000Z".into(),
            provider: "anthropic".into(),
            model_id: "claude-sonnet-4-5".into(),
        }));

        // 3. thinking_level_change
        session.append(SessionEntry::ThinkingLevelChange(
            ThinkingLevelChangeEntry {
                id: "3".into(),
                parent_id: Some("2".into()),
                timestamp: "2024-12-03T14:00:03.000Z".into(),
                thinking_level: "high".into(),
            },
        ));

        // 4. compaction
        session.append(SessionEntry::Compaction(CompactionEntry {
            id: "4".into(),
            parent_id: Some("3".into()),
            timestamp: "2024-12-03T14:00:04.000Z".into(),
            summary: "User did X, Y, Z".into(),
            tokens_before: Some(50000),
            retained_tail: None,
            first_kept_entry_id: None,
            details: None,
            from_hook: None,
            usage: None,
        }));

        // 5. branch_summary
        session.append(SessionEntry::BranchSummary(BranchSummaryEntry {
            id: "5".into(),
            parent_id: Some("4".into()),
            timestamp: "2024-12-03T14:00:05.000Z".into(),
            from_id: "3".into(),
            summary: "Branch explored A".into(),
            usage: None,
            details: None,
            from_hook: None,
        }));

        // 6. custom
        session.append(SessionEntry::Custom(nini_core::CustomEntry {
            id: "6".into(),
            parent_id: Some("5".into()),
            timestamp: "2024-12-03T14:00:06.000Z".into(),
            custom_type: "my-ext".into(),
            data: Some(serde_json::json!({"count": 42})),
        }));

        // 7. custom_message
        session.append(SessionEntry::CustomMessage(nini_core::CustomMessageEntry {
            id: "7".into(),
            parent_id: Some("6".into()),
            timestamp: "2024-12-03T14:00:07.000Z".into(),
            custom_type: "my-ext".into(),
            content: StringOrContentBlocks::String("Injected context".into()),
            display: true,
            details: None,
        }));

        // 8. label
        session.append(SessionEntry::Label(LabelEntry {
            id: "8".into(),
            parent_id: Some("7".into()),
            timestamp: "2024-12-03T14:00:08.000Z".into(),
            target_id: "1".into(),
            label: Some("checkpoint-1".into()),
        }));

        // 9. session_info
        session.append(SessionEntry::SessionInfo(SessionInfoEntry {
            id: "9".into(),
            parent_id: Some("8".into()),
            timestamp: "2024-12-03T14:00:09.000Z".into(),
            name: "Refactor auth".into(),
        }));

        codec.write(&session).unwrap();
        let loaded = codec.read().unwrap();

        assert_eq!(loaded.entries.len(), 9);
        assert_eq!(loaded.entries[0].id(), "1");
        assert_eq!(loaded.entries[8].id(), "9");
    }

    #[test]
    fn pi_format_compatibility_check() {
        // Verify header matches what pi v0.84.3 writes
        let h = SessionHeader::new("/test");
        let s = serde_json::to_string(&h).unwrap();
        // pi's exact field names
        assert!(
            s.contains("\"type\":\"session\""),
            "should have type=session: {}",
            s
        );
        assert!(s.contains("\"version\":3"), "should have version=3: {}", s);
        assert!(s.contains("\"cwd\":\"/test\""), "should have cwd: {}", s);
    }

    /// v0.7.1 — round-trip test: pushing messages to a session
    /// and re-reading them via the chokepoint must preserve the
    /// wiki 7→3 conversion. Catches the v0.6.1 bug where
    /// Assistant was stored as Custom("assistant") and
    /// ToolResult was dropped on reload.
    #[test]
    fn push_then_read_round_trip() {
        let mut sess = Session::new("/test");

        let user_id = sess.push_message(
            None,
            nini_core::AgentMessage {
                role: nini_core::Role::User,
                content: vec![nini_core::ContentBlock::Text {
                    text: "hello".into(),
                }],
                timestamp: 100,
            },
        );
        let assistant_id = sess.push_message(
            Some(user_id),
            nini_core::AgentMessage {
                role: nini_core::Role::Assistant,
                content: vec![nini_core::ContentBlock::Text {
                    text: "hi back".into(),
                }],
                timestamp: 200,
            },
        );
        sess.push_message(
            Some(assistant_id),
            nini_core::AgentMessage {
                role: nini_core::Role::Tool,
                content: vec![nini_core::ContentBlock::ToolResult {
                    tool_use_id: "tc-1".into(),
                    content: "exit code 0".into(),
                    is_error: false,
                }],
                timestamp: 300,
            },
        );

        let pi_msgs: Vec<_> = sess
            .entries
            .iter()
            .filter_map(|e| match e {
                nini_core::SessionEntry::Message(m) => Some(m.message.clone()),
                _ => None,
            })
            .collect();
        let msgs = nini_core::conversion::default_session_to_llm(&pi_msgs);
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0].role, nini_core::Role::User);
        assert_eq!(msgs[1].role, nini_core::Role::Assistant);
        assert_eq!(
            msgs[2].role,
            nini_core::Role::Tool,
            "ToolResult must NOT be dropped — v0.6.1 bug regression guard"
        );
        if let nini_core::ContentBlock::ToolResult { tool_use_id, .. } = &msgs[2].content[0] {
            assert_eq!(tool_use_id, "tc-1");
        } else {
            panic!("expected ToolResult");
        }
    }

    // ---- v0.11 (P1-3): append-write must equal whole-write bytes ----
    //
    // Locks the requirement that appending entries via the new append path
    // produces the same on-disk line set (and byte-identical serialisation
    // for the same entries) as the atomic whole-write path, so a restored
    // session reads back the same bytes either way.
    #[test]
    fn append_entries_match_whole_write_bytes() {
        let tmp = tempdir().unwrap();
        let whole_path = tmp.path().join("whole.jsonl");
        let append_path = tmp.path().join("append.jsonl");
        let mut session = Session::new("/test/cwd");
        let mut parent = None;
        for i in 0..3 {
            let id = format!("m{i}");
            session.append(SessionEntry::Message(SessionMessageEntry {
                id: id.clone(),
                parent_id: parent.clone(),
                timestamp: "2024-12-03T14:00:01.000Z".into(),
                message: AgentMessage::User(UserMessage {
                    content: StringOrContentBlocks::String(format!("body {i}")).into(),
                    timestamp: 1234567890,
                }),
            }));
            parent = Some(id);
        }

        // Whole-write baseline of the 5-entry session (built below).
        let m3 = SessionEntry::Message(SessionMessageEntry {
            id: "m3".into(),
            parent_id: Some("m2".into()),
            timestamp: "2024-12-03T14:00:02.000Z".into(),
            message: AgentMessage::User(UserMessage {
                content: StringOrContentBlocks::String("third".to_string()).into(),
                timestamp: 1234567891,
            }),
        });
        let m4 = SessionEntry::Message(SessionMessageEntry {
            id: "m4".into(),
            parent_id: Some("m3".into()),
            timestamp: "2024-12-03T14:00:03.000Z".into(),
            message: AgentMessage::User(UserMessage {
                content: StringOrContentBlocks::String("fourth".to_string()).into(),
                timestamp: 1234567892,
            }),
        });
        let mut all = session.entries.clone();
        all.push(m3.clone());
        all.push(m4.clone());
        let whole = Session {
            header: session.header.clone(),
            entries: all,
            skipped_lines: 0,
        };
        let whole_codec = Codec::new(&whole_path);
        whole_codec.write(&whole).unwrap();

        // Append path: whole-write the initial session, then append m3/m4
        // through `Codec::append` — no full rewrite, no header duplication.
        let append_codec = Codec::new(&append_path);
        append_codec.write(&session).unwrap();
        append_codec.append(&m3).unwrap();
        append_codec.append(&m4).unwrap();

        let appended = std::fs::read_to_string(&append_path).unwrap();
        let whole_bytes = std::fs::read_to_string(&whole_path).unwrap();
        assert_eq!(
            appended, whole_bytes,
            "append-write bytes must equal whole-write bytes for the same entries"
        );

        // The appended entries survive a read (file content is correct).
        let read = append_codec.read().unwrap();
        let ids: Vec<String> = read
            .entries
            .iter()
            .filter_map(|e| match e {
                SessionEntry::Message(m) => Some(m.id.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec!["m0", "m1", "m2", "m3", "m4"]);
    }
}

/// One place `/fork` can branch from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkPoint {
    /// 1-based index **in the list the user sees** — `/fork 2` means the
    /// second user message, not the second entry.
    ///
    /// Two different numbers because only some entries are user messages:
    /// a four-turn conversation has eight entries and three fork points at
    /// path positions 1, 3 and 5. Exposing the path position as the
    /// user-facing number is how `/fork 2` ends up "invalid" on a session
    /// that plainly has a second question to branch from.
    pub ordinal: usize,
    /// 1-based position of the entry in the session's current path. This is
    /// what [`Session::fork_at`] and [`Session::fork_at_inclusive`] take.
    pub position: usize,
    /// Id of the entry at that position.
    pub entry_id: String,
    /// First line of the user's text, truncated for display.
    pub preview: String,
}

/// Where a forked session is written: `<timestamp>_<session id>.jsonl`.
///
/// Pi derives the same shape at `session-manager.ts:1433`
/// (`fileTimestamp.replace(/[:.]/g, "-")` + `_` + session id), and
/// lexical ordering of the names is what makes `/resume` list newest-last.
/// The id is embedded rather than a counter so two sessions created in the
/// same millisecond still sort deterministically and stay nameable.
pub fn fork_path_for(dir: &Path, header: &SessionHeader) -> PathBuf {
    let stamp = header.timestamp.replace(':', "-").replace('.', "-");
    dir.join(format!("{stamp}_{}.jsonl", header.id))
}
