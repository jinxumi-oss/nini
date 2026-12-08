//! CLI 入口：非交互执行六岗工作流（U2，真实运行路径）。
//!
//! 与 TUI 的 `/workflow` 完全同一套接线：按岗位构造 provider
//! （`agent_roles` 单一真源）+ workflow 工具集 + 共享 provider 兜底，
//! 驱动 `WorkflowEngine::run_pipeline_with_provider`。
//!
//! 退出码（供 cron / uap-trigger 识别）：
//! `0`=Completed，`1`=Failed，`2`=Stopped（需人工介入）。

use std::path::Path;
use std::process::exit;

use nini_core::workflow::{WorkflowConfig, WorkflowEngine, WorkflowResult, WorkflowTier};

/// 非交互执行工作流闭环。真实模型路径：不带 mock 旗标，
/// 岗位 provider 全部从 `~/.nini/agent/models.json` 按岗位构造。
pub(crate) async fn run_workflow(
    task: &str,
    requirement: &str,
    work_dir: &Path,
    tier: WorkflowTier,
) {
    // 契约：--requirement 支持 <text> 或 @file（读文件全文）。
    let requirement = if requirement.starts_with('@') {
        match std::fs::read_to_string(&requirement[1..]) {
            Ok(text) => text,
            Err(e) => {
                eprintln!(
                    "[workflow] 错误：无法读取需求文件 {}：{e}",
                    &requirement[1..]
                );
                std::process::exit(1);
            }
        }
    } else {
        requirement.to_string()
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let user_models = nini_core::settings::load_user_models_json();

    // 共享 provider = 主力模型（与 TUI 启动同一条解析规则：
    // 显式旗标优先，其次 settings.default_model。workflow 子命令不带
    // --provider/--model，传空串即「未指定」，回落 settings；解析不到
    // 则报错退出，绝不静默 mock（fixture 是显式 opt-in，不是缺配置的
    // 兜底）。
    let mut cfg = crate::app::AppConfig::for_tool_selection();
    let settings = nini_core::settings::load_settings(&cwd);
    let (provider_name, model_name) =
        crate::app::resolve_startup_backend("", crate::DEFAULT_MODEL, &settings);
    if provider_name.is_empty() {
        eprintln!(
            "[workflow] 错误：{}",
            crate::app::unconfigured_provider_error()
        );
        std::process::exit(1);
    }
    cfg.provider = provider_name;
    cfg.model = model_name;

    let (workflow_provider, provider_error) = match crate::app::build_provider_or_fallback(
        &cfg, Vec::new(), &user_models
    ) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("[workflow] 错误：共享 provider 构造失败，中止并报错：{e}");
            std::process::exit(1);
        }
    };
    if let Some(e) = provider_error {
        eprintln!("[workflow] 警告：共享 provider 构造回落：{e}");
    }

    // 按岗位构造 provider：每岗连各自的模型服务（scout/planner/verifier →
    // 讯飞 spark-x2.6-4b，gate → 讯飞 spark-x2.6，worker → 本地 8793）。
    // 构造失败的岗位回落共享 provider 并在 stderr 说明（build_role_providers 内部）。
    let role_providers = crate::app::build_role_providers(&user_models, &workflow_provider);

    let tools = crate::tool_registry::build_workflow_tools(&cfg, &cwd);

    let mut config = WorkflowConfig::from_path(work_dir);
    config.enable_scout = true;
    config.tier = tier;
    config.workspace_sentry = true;
    config.max_revise_rounds = 1;

    let engine = WorkflowEngine::new(config);
    let result = engine
        .run_pipeline_with_provider(task, &requirement, role_providers, tools)
        .await;

    match result {
        WorkflowResult::Completed(msg) => {
            println!("[workflow] Completed: {msg}");
            println!(
                "[workflow] 产物目录: {}/{}（requirement/facts/plan/changes/verify/report）",
                work_dir.display(),
                task
            );
            exit(0);
        }
        WorkflowResult::Stopped(msg) => {
            println!("[workflow] Stopped（需人工介入）: {msg}");
            exit(2);
        }
        WorkflowResult::Failed(msg) => {
            eprintln!("[workflow] Failed: {msg}");
            exit(1);
        }
    }
}
