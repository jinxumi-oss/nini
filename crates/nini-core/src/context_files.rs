//! Global and project context files (global rules).
//!
//! nini reads two kinds of context files and injects their contents into the
//! system prompt, mirroring Pi's `ResourceLoader.getAgentsFiles()` →
//! `buildSystemPrompt` `contextFiles` path
//! (`references/pi-0.85.1/src/session/agent-session.ts:1086`,
//! `references/spec-v0.85.1/system-prompt/system-prompt.ts:55-63`).
//!
//! **nini's rules are nini's own.** The user-level file lives in nini's own
//! agent directory (`~/.nini/agent/AGENTS.md`, or `$NINI_AGENT_DIR`), not
//! in Pi's `~/.pi/agent/AGENTS.md`. Two agents sharing one rule file is the
//! same channel mistake the `paths` module exists to prevent; the content
//! format stays compatible, the location does not.
//!
//! Search paths, lowest priority first:
//!
//! 1. **User-level**: `~/.nini/agent/AGENTS.md` (`paths::agent_file`).
//!    This is the user's own global rule; it loads unconditionally — it is
//!    not a project-trust decision, because the user wrote it for nini.
//! 2. **Project-level**: every `AGENTS.md` from `cwd` up to the nearest
//!    `.nini` project boundary. The **nearest** file to the working
//!    directory wins: rules are scoped to the directory they sit in, and a
//!    nested directory's rule replaces (not stacks with) its ancestors'.
//!
//! `CLAUDE.md` is not searched: it is Claude's filename, and nini's rule
//! file is `AGENTS.md`. Pi reads both because Pi is the compatibility
//! channel; nini is not, and picking up another agent's file by default is
//! the dependency the `paths` module draws a line against.

use std::path::{Path, PathBuf};

/// The filename of a context-file / global-rule document.
pub const CONTEXT_FILE_NAME: &str = "AGENTS.md";

/// One context file that will be injected into the system prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextFile {
    /// Absolute path of the file, as found.
    pub path: PathBuf,
    /// File contents, verbatim.
    pub content: String,
}

/// Result of loading context files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadContextFilesResult {
    /// Files to inject, **user-level first** (lowest priority first), then
    /// project-level from the outermost ancestor to the working directory.
    pub files: Vec<ContextFile>,
    /// Files that existed but could not be read. Never fatal.
    pub errors: Vec<String>,
}

/// Read every context file nini will inject for a working directory.
///
/// The result is ordered so that the caller can inject the whole list
/// without further sorting: user-level rules first, then project-level
/// rules outermost → innermost, with the innermost (nearest to `cwd`)
/// last, i.e. reading last and therefore winning in the prompt.
pub fn load_context_files(cwd: &Path) -> LoadContextFilesResult {
    load_context_files_from(crate::paths::agent_file(CONTEXT_FILE_NAME), cwd, None)
}

/// As [`load_context_files`], but with an explicit user-level file path.
///
/// Exposed for tests, which cannot race on the process-global
/// `NINI_AGENT_DIR` the way the production wrapper does.
pub fn load_context_files_with_user_file(
    user_file: Option<&Path>,
    cwd: &Path,
    boundary: Option<&Path>,
) -> LoadContextFilesResult {
    load_context_files_from(user_file.map(PathBuf::from), cwd, boundary)
}

fn load_context_files_from(
    user_file: Option<PathBuf>,
    cwd: &Path,
    boundary: Option<&Path>,
) -> LoadContextFilesResult {
    let mut result = LoadContextFilesResult::default();

    // 1. User-level global rule. Loads unconditionally: the user wrote it
    //    in nini's own directory on purpose.
    if let Some(user_path) = user_file {
        match read_text(&user_path) {
            Ok(content) => result.files.push(ContextFile {
                path: user_path,
                content,
            }),
            Err(e) => result.errors.push(format!("{}: {e}", user_path.display())),
        }
    }

    // 2. Project-level rules, nearest-to-cwd wins. Walk from cwd upward,
    //    collecting every AGENTS.md; the innermost file is injected last.
    let mut project_files: Vec<(PathBuf, String)> = Vec::new();
    for dir in ancestor_dirs(cwd, boundary) {
        let candidate = dir.join(CONTEXT_FILE_NAME);
        match read_text(&candidate) {
            Ok(content) => project_files.push((candidate, content)),
            Err(_) => {} // missing is the normal case; only read errors are recorded
        }
    }
    // The walk yields innermost first; reverse so the injection order is
    // outermost → innermost and the innermost rule reads last.
    for (path, content) in project_files.into_iter().rev() {
        result.files.push(ContextFile { path, content });
    }

    result
}

/// Read a file as UTF-8 text, mapping the failure kinds that matter here.
fn read_text(path: &Path) -> std::io::Result<String> {
    std::fs::read_to_string(path)
}

/// Every directory from `cwd` upward, **inclusive**, stopping before
/// `boundary` when given.
///
/// Yields the working directory itself first, then each parent, so the
/// caller sees the nearest file first.
fn ancestor_dirs(cwd: &Path, boundary: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut cur = Some(cwd);
    while let Some(dir) = cur {
        if let Some(boundary) = boundary {
            if dir == boundary {
                break;
            }
        }
        out.push(dir.to_path_buf());
        cur = dir.parent();
    }
    out
}

/// Render the context files the way Pi injects them into the system prompt
/// (`references/spec-v0.85.1/system-prompt/system-prompt.ts:55-63`):
/// one `<project_instructions path="…">` block per file inside a
/// `<project_context>` envelope.
///
/// Returns `""` when there are no files, so callers can append the result
/// unconditionally.
pub fn format_context_files_for_prompt(files: &[ContextFile]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut s = String::from("\n\n<project_context>\n\n");
    s.push_str("Project-specific instructions and guidelines:\n\n");
    for file in files {
        let path = file.path.display().to_string();
        s.push_str(&format!(
            "<project_instructions path=\"{path}\">\n{}\n</project_instructions>\n\n",
            file.content
        ));
    }
    s.push_str("</project_context>\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// A fresh temp tree root for one test.
    struct TempTree(PathBuf);
    impl TempTree {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "nini-context-files-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn no_files_produces_empty_prompt_block() {
        assert_eq!(format_context_files_for_prompt(&[]), "");
    }

    #[test]
    fn prompt_block_has_pi_shape() {
        let files = vec![ContextFile {
            path: PathBuf::from("/x/AGENTS.md"),
            content: "rule one".into(),
        }];
        let out = format_context_files_for_prompt(&files);
        assert!(out.starts_with("\n\n<project_context>\n\n"));
        assert!(out.contains(
            "<project_instructions path=\"/x/AGENTS.md\">\nrule one\n</project_instructions>"
        ));
        assert!(out.ends_with("</project_context>\n"));
    }

    #[test]
    fn user_level_file_loads_and_comes_first() {
        let tmp = TempTree::new("user");
        let user_file = tmp.path().join(CONTEXT_FILE_NAME);
        write(&user_file, "global rule");
        let root = tmp.path().join("proj-root");
        let cwd = root.join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        let result = load_context_files_with_user_file(
            Some(&user_file),
            &cwd,
            Some(&root),
        );
        assert_eq!(result.files.len(), 1);
        assert_eq!(result.files[0].content, "global rule");
        assert_eq!(result.files[0].path, user_file);
    }

    #[test]
    fn project_walk_stops_at_boundary() {
        // cwd = tmp/a/b, boundary = tmp: only tmp/a/b/AGENTS.md is found,
        // tmp/AGENTS.md is outside the boundary.
        let tmp = TempTree::new("boundary");
        let cwd = tmp.path().join("a").join("b");
        write(&cwd.join(CONTEXT_FILE_NAME), "inner");
        write(&tmp.path().join(CONTEXT_FILE_NAME), "outer-outside-boundary");
        let result =
            load_context_files_with_user_file(None, &cwd, Some(tmp.path()));
        assert_eq!(result.files.len(), 1, "boundary must stop the walk");
        assert_eq!(result.files[0].content, "inner");
    }

    #[test]
    fn nearest_project_file_is_injected_last() {
        let tmp = TempTree::new("order");
        let cwd = tmp.path().join("proj");
        write(&cwd.join(CONTEXT_FILE_NAME), "inner");
        write(&tmp.path().join(CONTEXT_FILE_NAME), "outer");
        let result = load_context_files_with_user_file(None, &cwd, None);
        assert_eq!(result.files.len(), 2);
        // outer first, inner last (inner wins when read last).
        assert_eq!(result.files[0].content, "outer");
        assert_eq!(result.files[1].content, "inner");
    }

    #[test]
    fn user_file_comes_before_project_files() {
        let tmp = TempTree::new("order-user");
        let user_file = tmp.path().join("user-AGENTS.md");
        write(&user_file, "GLOBAL");
        let root = tmp.path().join("root");
        let cwd = root.join("proj");
        write(&cwd.join(CONTEXT_FILE_NAME), "PROJECT");
        let result =
            load_context_files_with_user_file(Some(&user_file), &cwd, Some(&root));
        assert_eq!(result.files.len(), 2);
        // user-level is first (lowest priority), project last (wins).
        assert_eq!(result.files[0].content, "GLOBAL");
        assert_eq!(result.files[1].content, "PROJECT");
    }

    #[test]
    fn unreadable_user_file_records_error_not_fatal() {
        let tmp = TempTree::new("bad-user");
        let bad = tmp.path().join(CONTEXT_FILE_NAME);
        std::fs::create_dir_all(&bad).unwrap(); // a directory, not a file
        let root = tmp.path().join("root");
        let cwd = root.join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        let result =
            load_context_files_with_user_file(Some(&bad), &cwd, Some(&root));
        assert!(!result.errors.is_empty());
        assert!(result.errors[0].contains("AGENTS.md"));
        assert!(result.files.is_empty());
    }
}
