//! 临时调试：按引擎路径跑 planner 阶段，确认系统提示词是否生效。
#[cfg(test)]
mod planner_debug {
    use std::sync::Arc;

    use nini_core::agent_roles::RoleKind;
    use nini_core::settings::load_user_models_json;
    use nini_core::tool::{Tool, ToolRegistry};
    use nini_core::workflow::{build_role_agent, run_role};
    use nini_tools::{
        BashTool, EditTool, FindTool, GrepTool, LsTool, ReadTool, VisionTool, WriteTool,
    };

    #[tokio::test]
    async fn planner_stage_debug() {
        // 本测试是手动调试探针，不是单元测试：会真实调用岗位配置的模型
        // （当前 planner = 本地 dsv4pro DeepSeek-V4-Pro-4B，provider 取自 agent_roles 单一真源）。
        // 只在显式开启（NINI_RUN_DEBUG_PROBES=1）时运行，否则跳过。这样常规
        // `cargo test` 既不会因 build_provider 对未知 provider process::exit(2)
        // （同套件 provider_factory 沙箱测试会竞争污染 NINI_AGENT_DIR）带崩二进制，
        // 也不会在干净环境下真去调模型长时间阻塞。
        if std::env::var_os("NINI_RUN_DEBUG_PROBES").is_none() {
            eprintln!("[planner_debug] 未开启 NINI_RUN_DEBUG_PROBES，跳过探针");
            return;
        }
        let user_models = load_user_models_json();
        let planner_cfg = nini_core::agent_roles::get(RoleKind::Planner).expect("planner 岗位配置");
        let provider = crate::provider_factory::build_provider(
            planner_cfg.provider,
            &[],
            &[],
            None,
            Some(&user_models),
        )
        .expect("planner 岗位 provider 构造");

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

        let mut planner = build_role_agent(
            RoleKind::Planner,
            provider,
            reg,
            &std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        )
        .expect("planner agent 构建");

        let requirement = "任务需求：当前目录有一张图片 report.png，是一份服务器状态报告。\
             请先调研图片中展示的事实，然后在当前目录创建文件 facts_out.txt，\
             把图片中的关键事实逐行写入，最后验收该文件内容与图片事实一致。";
        let facts = "# 服务器状态报告事实清单\n- 标题：SERVER STATUS REPORT\n- CPU load: 47%\n- Memory: 16.2 GB / 32 GB\n- Uptime: 1\n- Bar 1~Bar 5";
        let prompt = format!(
            "任务需求：\n{}\n\n调研事实：\n{}\n\n请制定计划，把计划分解为最小单元。严格使用规定格式输出。",
            requirement, facts
        );

        let out = run_role(&mut planner, nini_core::workflow::Stage::Planner, &prompt).await;
        eprintln!("=== planner 阶段结果 ===");
        eprintln!("ok={} error={:?}", out.is_ok(), out.error());
        eprintln!("=== 最终文本 ===\n{}", out.text);
    }
}
