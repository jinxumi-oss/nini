//! 临时调试：按引擎完全相同的路径跑 scout 阶段，捕获事件与最终文本。
#[cfg(test)]
mod scout_debug {
    use std::sync::Arc;

    use nini_core::agent_roles::RoleKind;
    use nini_core::settings::load_user_models_json;
    use nini_core::tool::{Tool, ToolRegistry};
    use nini_core::workflow::{build_role_agent, run_role};
    use nini_tools::{
        BashTool, EditTool, FindTool, GrepTool, LsTool, ReadTool, VisionTool, WriteTool,
    };

    #[tokio::test]
    async fn scout_stage_debug() {
        // 与 planner_debug 同型：手动调试探针，非单元测试，会真实调用岗位配置的模型
        // （当前 scout = 本地 dsv4pro DeepSeek-V4-Pro-4B，provider 取自 agent_roles 单一真源）。
        // 只在显式开启（NINI_RUN_DEBUG_PROBES=1）时运行，否则跳过，避免常规套件
        // 被 build_provider 的 exit(2) 或真实模型调用阻塞。
        //
        // 闸门必须在文件准备**之前**：/tmp/dsv4pro/test_chart.png 是本机特有的
        // 路径，无条件复制会让没有该文件的机器（如 CI）在探针根本没打算运行时
        // 就 panic（NotFound）。
        if std::env::var_os("NINI_RUN_DEBUG_PROBES").is_none() {
            eprintln!("[scout_debug] 未开启 NINI_RUN_DEBUG_PROBES，跳过探针");
            return;
        }
        // 建工作目录并放入 report.png（与引擎 E2E 相同的布局）
        let work = std::env::temp_dir().join("nini-scout-debug");
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::copy("/tmp/dsv4pro/test_chart.png", work.join("report.png")).unwrap();
        std::env::set_current_dir(&work).unwrap();
        let user_models = load_user_models_json();
        let scout_cfg = nini_core::agent_roles::get(RoleKind::Scout).expect("scout 岗位配置");
        let provider = crate::provider_factory::build_provider(
            scout_cfg.provider,
            &[],
            &[],
            None,
            Some(&user_models),
        )
        .expect("scout 岗位 provider 构造");

        let mut reg = ToolRegistry::new();
        for t in [
            Arc::new(BashTool::new()) as Arc<dyn Tool>,
            Arc::new(ReadTool::new()) as Arc<dyn Tool>,
            Arc::new(WriteTool::new()) as Arc<dyn Tool>,
            Arc::new(EditTool::new()) as Arc<dyn Tool>,
            Arc::new(GrepTool::new()) as Arc<dyn Tool>,
            Arc::new(FindTool::new()) as Arc<dyn Tool>,
            Arc::new(LsTool::new()) as Arc<dyn Tool>,
            Arc::new(VisionTool::new()) as Arc<dyn Tool>,
        ] {
            reg.register_mut(t);
        }

        let mut scout = build_role_agent(
            RoleKind::Scout,
            provider,
            reg,
            &std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        )
        .expect("scout agent 构建");

        let requirement = "任务需求：当前目录有一张图片 report.png，是一份服务器状态报告。\
             请先调研图片中展示的事实，然后在当前目录创建文件 facts_out.txt，\
             把图片中的关键事实逐行写入，最后验收该文件内容与图片事实一致。";
        let prompt = format!(
            "任务需求：\n{}\n\n请调研相关事实，整理成可核验的事实清单。输出 markdown。",
            requirement
        );

        let out = run_role(&mut scout, nini_core::workflow::Stage::Scout, &prompt).await;
        eprintln!("=== scout 阶段结果 ===");
        eprintln!("ok={} error={:?}", out.is_ok(), out.error());
        eprintln!("=== 最终文本 ===\n{}", out.text);
        eprintln!("=== 文本长度: {} 字符 ===", out.text.len());
    }
}
