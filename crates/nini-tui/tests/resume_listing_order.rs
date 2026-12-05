//! The listing's ordering — the one property `/resume <n>` depends on.
//!
//! `/resume 3` and the picker's third row have to be the same session, so the
//! two read their order from one function (`picker_order`), which itself is
//! the listing order (`session_paths`) re-shaped into the tree.
//!
//! The listing is also the expensive half of `/resume`: one bounded metadata
//! read per session file. It runs on several threads (4330 sessions on a real
//! directory: 646 ms → 218 ms), and the chunks are joined back in order **for
//! this test's property** — a reordered chunk would renumber every session.

use nini_tui::selectors::session::{picker_order, session_paths};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nini-listing-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// One session file, with an mtime that fixes its place in the listing.
fn seed(dir: &Path, i: usize) {
    let path = dir.join(format!("agent/sessions/proj/row-{i:03}.jsonl"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body = format!(
        "{{\"type\":\"session\",\"version\":3,\"id\":\"u_row_{i}\",\
         \"timestamp\":\"2026-01-01T00:00:00.000Z\",\"cwd\":\"/tmp/proj\"}}\n\
         {{\"type\":\"message\",\"id\":\"m1\",\"parentId\":null,\
         \"timestamp\":\"2026-01-01T00:00:01.000Z\",\
         \"message\":{{\"role\":\"user\",\"content\":\"row {i}\",\
         \"timestamp\":1767225601000}}}}\n"
    );
    std::fs::write(&path, body).unwrap();
    let when = SystemTime::now() - Duration::from_secs(10_000 - i as u64);
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(when).unwrap();
}

/// Without forks the tree order **is** the listing order.
#[test]
fn a_fork_free_listing_keeps_its_order() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("order");
    std::env::set_var("NINI_AGENT_DIR", dir.join("agent"));
    // Above the parallel-read threshold in `rows_for` (64 files).
    for i in 0..120 {
        seed(&dir, i);
    }

    let paths = session_paths();
    assert_eq!(paths.len(), 120, "every session file is listed");
    assert_eq!(
        picker_order(),
        paths,
        "the picker's order and the listing's order diverged — `/resume <n>` \
         and the picker would number different sessions"
    );
    assert_eq!(picker_order(), picker_order(), "the listing is not stable");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The listing is newest-first when nothing else distinguishes the rows.
#[test]
fn the_listing_is_newest_first() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("newest");
    std::env::set_var("NINI_AGENT_DIR", dir.join("agent"));
    for i in 0..5 {
        seed(&dir, i);
    }

    let paths = session_paths();
    let names: Vec<String> = paths
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    // `seed(i)` sets the mtime to `now - (10_000 - i)`: the highest index is
    // the newest file, so it has to be first.
    assert_eq!(
        names,
        vec![
            "row-004.jsonl",
            "row-003.jsonl",
            "row-002.jsonl",
            "row-001.jsonl",
            "row-000.jsonl"
        ],
        "the newest session must be listed first: {names:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
