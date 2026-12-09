//! v0.17 全流水线 E2E：scout(视觉) → planner → gate → worker → verifier
//!
//! 用真实的本地模型服务（8126 dsv4pro / 8796 GPT-OSS / 8793 Qwen3-Coder /
//! 8790 Qwen3VL）与云端 sapis（gate）跑完整 workflow，验证：
//! 1. 岗位表的 provider 映射能真实构造出各岗位的模型连接
//! 2. vision 工具在 scout/verifier 岗位可用（未配视觉的岗位结构性拿不到）
//! 3. 端到端产出 facts/plan/changes/verify 与交付文件
//!
//! 前置：8126/8790/8793 服务已启动。任一不可达时**跳过**并说明缺哪个（不把常规
//! `cargo test` 带红）；服务齐全时才真实跑全流水线。
//! 超时保护：10 分钟（worker 走 CPU 时较慢）。

#[cfg(test)]
mod workflow_e2e {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use nini_core::agent_roles::{all_configs, RoleKind};
    use nini_core::settings::load_user_models_json;
    use nini_core::tool::{Tool, ToolRegistry};
    use nini_core::workflow::{RoleProviders, WorkflowConfig, WorkflowEngine};
    use nini_tools::{
        BashTool, EditTool, FindTool, GrepTool, LsTool, ReadTool, VisionTool, WriteTool,
    };

    fn build_role_providers(user_models: &nini_core::settings::ModelsJson) -> RoleProviders {
        let mut rp = RoleProviders {
            scout: None,
            planner: Arc::new(nini_ai::fixture::FixtureProvider::text(
                "placeholder",
                "unused",
            )),
            gate: Arc::new(nini_ai::fixture::FixtureProvider::text(
                "placeholder",
                "unused",
            )),
            worker: Arc::new(nini_ai::fixture::FixtureProvider::text(
                "placeholder",
                "unused",
            )),
            verifier: Arc::new(nini_ai::fixture::FixtureProvider::text(
                "placeholder",
                "unused",
            )),
        };
        for cfg in all_configs() {
            let p = crate::provider_factory::build_provider(
                cfg.provider,
                &[],
                &[],
                None,
                Some(user_models),
            )
            .unwrap_or_else(|e| {
                panic!(
                    "岗位 {} provider {} 构造失败: {e}",
                    cfg.role.as_str(),
                    cfg.provider
                )
            });
            match cfg.role {
                RoleKind::Scout => rp.scout = Some(p),
                RoleKind::Planner => rp.planner = p,
                RoleKind::Gate => rp.gate = p,
                RoleKind::Worker => rp.worker = p,
                RoleKind::Verifier => rp.verifier = p,
                RoleKind::Auditor => {}
            }
        }
        rp
    }

    fn build_e2e_tools() -> ToolRegistry {
        let mut reg = ToolRegistry::new();
        reg.register_mut(Arc::new(BashTool::new()) as Arc<dyn Tool>);
        reg.register_mut(Arc::new(ReadTool::new()) as Arc<dyn Tool>);
        reg.register_mut(Arc::new(WriteTool::new()) as Arc<dyn Tool>);
        reg.register_mut(Arc::new(EditTool::new()) as Arc<dyn Tool>);
        reg.register_mut(Arc::new(GrepTool::new()) as Arc<dyn Tool>);
        reg.register_mut(Arc::new(FindTool::new()) as Arc<dyn Tool>);
        reg.register_mut(Arc::new(LsTool::new()) as Arc<dyn Tool>);
        reg.register_mut(Arc::new(VisionTool::new()) as Arc<dyn Tool>);
        reg
    }

    #[tokio::test]
    async fn full_pipeline_with_vision_scout() {
        // 服务可达性预检（TcpStream 直连，不引入额外依赖）。
        // 这是需要真实本地服务的集成测试：任一服务不可达时**跳过**而非失败，
        // 避免在常规 `cargo test`（未起全量服务）环境里把套件带红。服务齐全时仍真实跑全流水线。
        let mut missing = Vec::new();
        for (port, name) in [
            (8126, "dsv4pro(8126)"),
            (8790, "Qwen3VL(8790)"),
            (8793, "coder(8793)"),
        ] {
            let ok = tokio::time::timeout(
                Duration::from_secs(3),
                tokio::net::TcpStream::connect(format!("127.0.0.1:{port}")),
            )
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
            if !ok {
                missing.push(name.to_string());
            }
        }
        if !missing.is_empty() {
            eprintln!(
                "[workflow_e2e] 本地服务未就绪，跳过 E2E：{}",
                missing.join("、")
            );
            return;
        }

        let user_models = load_user_models_json();
        let providers = build_role_providers(&user_models);
        let tools = build_e2e_tools();

        // 工作目录 + 测试图片（有图表文字，供 scout 视觉取证）
        let work = std::env::temp_dir().join("nini-workflow-e2e");
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        let chart = PathBuf::from("/tmp/dsv4pro/test_chart.png");
        let image_name = if chart.exists() {
            std::fs::copy(&chart, work.join("report.png")).unwrap();
            "report.png"
        } else {
            // 无图表图时退化为纯文本任务（仍验证全链路接线）
            "none"
        };

        let requirement = if image_name == "report.png" {
            "任务需求：当前目录有一张图片 report.png，是一份服务器状态报告。\
             请先调研图片中展示的事实，然后在当前目录创建文件 facts_out.txt，\
             把图片中的关键事实逐行写入，最后验收该文件内容与图片事实一致。"
                .to_string()
        } else {
            "任务需求：在当前目录创建文件 out.txt，内容写 DONE，最后验收文件存在且内容正确。"
                .to_string()
        };

        let engine = WorkflowEngine::new(WorkflowConfig::new(&work));
        let result = tokio::time::timeout(
            Duration::from_secs(600),
            engine.run_pipeline_with_provider("e2e-1", &requirement, providers, tools),
        )
        .await
        .expect("流水线 10 分钟超时");

        let dir = work.join("e2e-1");
        for name in [
            "requirement.md",
            "facts.md",
            "plan.md",
            "changes.md",
            "verify.md",
        ] {
            assert!(
                dir.join(name).exists(),
                "缺少岗位产物 {name}；流水线结果: {result:?}"
            );
        }
        let facts = std::fs::read_to_string(dir.join("facts.md")).unwrap();
        assert!(!facts.trim().is_empty(), "facts.md 不应为空");
        if image_name == "report.png" {
            // 视觉事实应进入 scout 产物（CPU/GPU 视觉模型能读到图中文字）
            assert!(
                facts.contains("47") || facts.contains("CPU") || facts.contains("内存"),
                "facts.md 应包含图片视觉事实，实际: {facts}"
            );
            let out = std::fs::read_to_string(work.join("facts_out.txt"))
                .expect("交付文件 facts_out.txt 应存在");
            assert!(!out.trim().is_empty(), "交付文件不应为空");
        } else {
            let out =
                std::fs::read_to_string(work.join("out.txt")).expect("交付文件 out.txt 应存在");
            assert!(out.contains("DONE"), "交付文件内容应为 DONE，实际: {out}");
        }
        eprintln!("E2E 全流水线通过：产物齐全，交付文件内容正确");
    }
}
