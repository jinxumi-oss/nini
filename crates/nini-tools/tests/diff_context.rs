//! 回归测试：`edit` 工具返回的 diff 只应包含变更点附近的上下文，
//! 不得把整个文件当上下文倾倒出来（那会淹没 transcript）。
//!
//! 复现产物（来自真实会话）：对 1500+ 行的文件做一次小改动，
//! `render_unified(old, new, 3)` 返回了 1500+ 行——整个原文件都以
//! 上下文行出现。根因是 `collapse_to_hunks` 的纯上下文分支把
//! **每一行**上下文都 push 进结果，而不是只保留变更点附近的
//! `context` 行。

use nini_core::tool::{Tool, ToolContext};
use nini_tools::diff::render_unified;
use nini_tools::EditTool;

/// 构造 `n` 行内容，末尾带换行。
fn lines_of(n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        s.push_str(&format!("line {i}\n"));
    }
    s
}

#[test]
fn a_small_change_does_not_dump_the_whole_file() {
    let old = lines_of(1500);
    let mut new_lines: Vec<String> = old.lines().map(|s| s.to_string()).collect();
    new_lines.insert(1000, "INSERTED A".into());
    new_lines.insert(1001, "INSERTED B".into());
    let new = new_lines.join("\n") + "\n";

    let diff = render_unified(&old, &new, 3);
    let diff_lines: Vec<&str> = diff.lines().collect();

    // 3 行前文 + 2 行新增 + 3 行后文 = 8 行（+ 首个变更前的 `…` 分隔符）。
    assert!(
        diff_lines.len() <= 10,
        "diff 不应倾倒整个文件，实际 {} 行（前 3 行：{:?}）",
        diff_lines.len(),
        &diff_lines[..diff_lines.len().min(3)]
    );
    assert!(
        diff_lines.iter().any(|l| *l == "+INSERTED A"),
        "diff 必须包含新增行，实际：{diff}"
    );
    assert!(
        diff_lines.iter().any(|l| *l == "+INSERTED B"),
        "diff 必须包含新增行，实际：{diff}"
    );
}

#[test]
fn context_around_the_change_is_kept() {
    let old = lines_of(1500);
    let mut new_lines: Vec<String> = old.lines().map(|s| s.to_string()).collect();
    new_lines.insert(1000, "INSERTED A".into());
    let new = new_lines.join("\n") + "\n";

    let diff = render_unified(&old, &new, 3);
    // 变更点前后各 3 行上下文都在。
    assert!(diff.contains(" line 997\n"), "缺变更前上下文：{diff}");
    assert!(diff.contains(" line 999\n"), "缺变更前上下文：{diff}");
    assert!(diff.contains(" line 1000\n"), "缺变更后上下文：{diff}");
    assert!(diff.ends_with(" line 1002"), "缺变更后上下文：{diff}");
    // 变更点之前的行不再出现。
    assert!(!diff.contains(" line 500\n"), "变更点之前的行不该出现");
    assert!(!diff.contains(" line 0\n"), "变更点之前的行不该出现");
}

/// 端到端：`edit` 工具返回给 transcript 的内容不得倾倒整个文件。
///
/// 这是用户实际看到的症状：一次小改动，工具结果把整个源文件回显出来，
/// 真正的 `+`/`-` 行被挤到末尾，transcript 被淹没。
#[tokio::test(flavor = "current_thread")]
async fn the_edit_tool_result_does_not_echo_the_whole_file() {
    let dir = std::env::temp_dir().join(format!(
        "nini-diff-context-e2e-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("big.rs");
    std::fs::write(&path, lines_of(1500)).unwrap();

    let out = EditTool::new()
        .execute(
            serde_json::json!({
                "path": "big.rs",
                "edits": [{"oldText": "line 1000", "newText": "line 1000 EDITED"}]
            }),
            ToolContext {
                cwd: dir.clone(),
                ..Default::default()
            },
        )
        .await
        .expect("edit 应当成功");

    let content = out.content;
    let n = content.lines().count();
    assert!(
        n <= 12,
        "edit 工具结果不应回显整个文件，实际 {n} 行：\n{content}"
    );
    assert!(
        content.contains("-line 1000"),
        "结果应包含删除行：\n{content}"
    );
    assert!(
        content.contains("+line 1000 EDITED"),
        "结果应包含新增行：\n{content}"
    );
    // 文件本身确实被改了（内容正确，只有显示有问题）。
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains("line 1000 EDITED"));

    let _ = std::fs::remove_dir_all(&dir);
}
