//! 多智能体岗位配置 —— 三模型六岗位的**单一真源**。
//!
//! # 为什么在这里
//!
//! 六个岗位（scout / planner / gate / worker / verifier / auditor）的
//! 模型分配、思考档位、是否配视觉、职责边界，集中在这一张表里声明。
//! 编排器、校验内核、CLI 都从这里读，**避免"改一处忘另一处"的双来源漂移**。
//!
//! # 核心原则：感知与推理分离
//!
//! - **视觉模型**（`local-vision` / Qwen3-VL-4B）**只描述事实，不思考、不判断、
//!   不做决策**。它是感知通道，输出视觉事实，传递给主模型。
//! - **主模型**（主力调研/规划走本地 `local-dsv4pro`，gate/审计走云端 `sapis`，
//!   执行走本地 `local-gptoss`，验收走本地 `local-coder`）接收视觉事实，
//!   负责**思考、判断、决策、下达下一步**。
//!
//! # 模型与岗位分配
//!
//! | 岗位 | 主模型 | 思考档位 | 视觉 |
//! |---|---|---|---|
//! | scout | DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic（local-dsv4pro） | off | ✅ 必配（获取事实） |
//! | planner | DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic（local-dsv4pro） | high | ❌ |
//! | gate | glm-5.3-flash（sapis） | high | ❌ **明确不配** |
//! | worker | openai_gpt-oss-20b-MXFP4（local-gptoss） | off | ⚙️ 按需 |
//! | verifier | Qwen3-Coder-30B-A3B-Instruct（local-coder） | off | ✅ 必配（确认事实） |
//! | auditor | glm-5.3-flash（sapis） | medium | ❌ |
//!
//! 分配逻辑：调研/规划（主力）用本地 `local-dsv4pro` 的
//! DeepSeek-V4-Pro-4B —— scout 思考档位 off（严格输出契约的取证岗，实测：
//! high 思考在真实工具上下文下发生结论性漂移），planner 思考档位 high
//!（主力管「思考」，与 settings.json `default_thinking_level=high` 一致，
//! 直测两档均合规）；gate/auditor 用云端 `sapis` 的 glm-5.3-flash（gate 为对抗审查中枢，
//! 继承原 gate 最高档位 high；auditor 继承原深度审计定位，按需触发，档位 medium）；
//! 执行（worker）用本地 `local-gptoss` 的 GPT-OSS-20b，思考 off；验收（verifier）用
//! 本地 `local-coder` 的 Qwen3-Coder-30B，思考 off；视觉管「看」（scout/verifier 必配，
//! worker 按需声明）。xfyun / spark 系列保留为云端兜底，不分配任何岗位（见下方常量）。

use crate::provider::ThinkingLevel;

/// 岗位种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoleKind {
    /// 调研：调用视觉获取事实，整理可核验事实清单。
    Scout,
    /// 规划：计划 + 分解最小单元（标注依赖、文件互斥、可并行性）。
    Planner,
    /// 计划审查：**只对计划负责**，审方向是否被事实支撑、是否相称。**不配视觉。**
    Gate,
    /// 执行：执行分给自己的最小单元，改自己的文件。视觉操作型任务按需调视觉。
    Worker,
    /// 验收：调用视觉确认事实，判断是否符合需求。
    Verifier,
    /// 深度审计：按需触发，高风险/不可逆/核心模块。
    Auditor,
}

impl RoleKind {
    /// 岗位名（与计划文档、产物文件名一致）。
    pub fn as_str(self) -> &'static str {
        match self {
            RoleKind::Scout => "scout",
            RoleKind::Planner => "planner",
            RoleKind::Gate => "gate",
            RoleKind::Worker => "worker",
            RoleKind::Verifier => "verifier",
            RoleKind::Auditor => "auditor",
        }
    }

    /// 所有岗位，按工作流执行顺序排列。
    pub fn all() -> &'static [RoleKind] {
        &[
            RoleKind::Scout,
            RoleKind::Planner,
            RoleKind::Gate,
            RoleKind::Worker,
            RoleKind::Verifier,
            RoleKind::Auditor,
        ]
    }
}

/// 一个岗位的完整配置。
#[derive(Debug, Clone)]
pub struct RoleConfig {
    /// 岗位种类。
    pub role: RoleKind,
    /// 主模型的 provider id（如 `xfyun-maas`）。
    pub provider: &'static str,
    /// 主模型 id（如 `mimo-v2.6-flash`、`spark-x2.6-4b`）。
    pub model: &'static str,
    /// 思考档位。视觉模型本身不思考，这里指主模型的思考深度。
    pub thinking: ThinkingLevel,
    /// 是否配视觉感知通道。
    /// `true` 时，该岗位可调用视觉模型获取事实，再由主模型思考。
    pub vision_enabled: bool,
    /// 视觉模型的 provider id。**声明性真源**：声明该岗位可用的视觉通道
    ///（必配岗为 `true`，worker 按需声明保留此字段）。
    /// 运行时标准是 VisionTool 的 `VISION_*` 环境变量（见 vision.rs 模块头）。
    pub vision_provider: Option<&'static str>,
    /// 视觉模型 id。与 `vision_provider` 同口径：声明性真源，运行时取环境变量。
    pub vision_model: Option<&'static str>,
    /// 职责：这个岗位做什么。
    pub duty: &'static str,
    /// 边界：这个岗位**不做什么**，防止越界。
    pub boundary: &'static str,
}

/// 讯飞星火 MaaS provider id（Anthropic 兼容端点）。**云端兜底**，不分配任何岗位。
pub const PROVIDER_XFYUN: &str = "xfyun";
/// 本地视觉模型 provider id（llama.cpp OpenAI 兼容端点）。
pub const PROVIDER_LOCAL_VISION: &str = "local-vision";
/// SAPIS 聚合端点 provider id（在 `~/.nini/agent/models.json` 中声明；分配给 gate/auditor 岗）。
pub const PROVIDER_SAPIS: &str = "sapis";
/// 本地主力岗（调研/规划）provider id（llama.cpp OpenAI 兼容端点，端口 8126；分配给 scout/planner 岗）。
pub const PROVIDER_LOCAL_DSV4PRO: &str = "local-dsv4pro";
/// 本地执行岗（worker）provider id（llama.cpp OpenAI 兼容端点，端口 8796）。
pub const PROVIDER_LOCAL_GPTOSS: &str = "local-gptoss";
/// 本地验收岗（verifier）provider id（llama.cpp OpenAI 兼容端点，端口 8793）。
pub const PROVIDER_LOCAL_CODER: &str = "local-coder";

/// 强推理主模型：讯飞星火 spark-x2.6。**云端兜底**，不分配任何岗位。
pub const MODEL_SPARK_X26: &str = "spark-x2.6";
/// 讯飞星火 4B 模型：spark-x2.6-4b。**云端兜底**，不分配任何岗位。
pub const MODEL_SPARK_X26_4B: &str = "spark-x2.6-4b";
/// 本地视觉模型（Qwen3-VL-4B，只描述事实）。
pub const MODEL_QWEN3_VL_4B: &str = "Qwen3VL-4B-Instruct-Q4_K_M.gguf";

/// 本地主力岗主模型：DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic（scout/planner）。
pub const MODEL_DSV4PRO_4B: &str = "DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic";
/// 本地执行岗模型：openai_gpt-oss-20b-MXFP4（worker）。
pub const MODEL_GPT_OSS_20B: &str = "openai_gpt-oss-20b-MXFP4";
/// 本地验收岗模型：Qwen3-Coder-30B-A3B-Instruct（verifier）。
pub const MODEL_QWEN3_CODER_30B: &str = "Qwen3-Coder-30B-A3B-Instruct";
/// 云端审查模型：glm-5.3-flash（sapis；分配给 gate/auditor 岗）。
pub const MODEL_GLM_53_FLASH: &str = "glm-5.3-flash";

/// 六个岗位的配置表 —— **单一真源**。
pub static ROLE_CONFIGS: &[RoleConfig] = &[
    // ─── scout：调研取证，配视觉（主力岗，本地 dsv4pro）───
    // 思考档位理由：scout 是严格输出契约的取证岗；实测 high 思考在真实工具上下文下
    // 发生结论性漂移（把只读工具边界误当环境事实，输出可行性结论，污染 planner 输入），
    // 故思考 Off —— 关思考提升契约遵守度（与表内 spark-4b 思考关的实测注释同逻辑）。
    RoleConfig {
        role: RoleKind::Scout,
        provider: PROVIDER_LOCAL_DSV4PRO,
        model: MODEL_DSV4PRO_4B,
        thinking: ThinkingLevel::Off,
        vision_enabled: true,
        vision_provider: Some(PROVIDER_LOCAL_VISION),
        vision_model: Some(MODEL_QWEN3_VL_4B),
        duty: "调用视觉（截图/摄像头）获取第一手事实，整理成可核验事实清单（含视觉事实），输出 facts。",
        boundary: "不做计划判断，不执行变更，不审代码。只产出事实，判断交给主模型。",
    },
    // ─── planner：规划，不配视觉（主力岗，本地 dsv4pro）───
    RoleConfig {
        role: RoleKind::Planner,
        provider: PROVIDER_LOCAL_DSV4PRO,
        model: MODEL_DSV4PRO_4B,
        thinking: ThinkingLevel::High,
        vision_enabled: false,
        vision_provider: None,
        vision_model: None,
        duty: "依据事实制定计划，把计划分解为最小单元，标注依赖、文件互斥、可并行性。",
        boundary: "不执行变更，不审方向（审方向是 gate 的职责），不做验收。",
    },
    // ─── gate：计划审查，明确不配视觉（云端 sapis glm-5.3-flash）───
    // 思考档位理由：gate 是对抗审查中枢（继承原 gate 最高档位定位），
    // glm-5.3-flash 为云端推理型 flash 模型、无本地显存约束，维持最高档 high。
    RoleConfig {
        role: RoleKind::Gate,
        provider: PROVIDER_SAPIS,
        model: MODEL_GLM_53_FLASH,
        thinking: ThinkingLevel::High,
        vision_enabled: false,
        vision_provider: None,
        vision_model: None,
        duty: "只对计划负责：审方向是否被事实支撑、计划是否相称、分解是否最小、依赖标注是否成立。宁严勿宽，有疑就停。",
        boundary: "不审代码、不审交付物、不用视觉。结构校验（依赖/文件互斥/最小性的形式）由确定性内核做，gate 不做过载。",
    },
    // ─── worker：执行，视觉按需声明（本地 GPT-OSS）───
    RoleConfig {
        role: RoleKind::Worker,
        provider: PROVIDER_LOCAL_GPTOSS,
        model: MODEL_GPT_OSS_20B,
        thinking: ThinkingLevel::Off,
        vision_enabled: false,
        vision_provider: Some(PROVIDER_LOCAL_VISION),
        vision_model: Some(MODEL_QWEN3_VL_4B),
        duty: "执行分给自己的最小单元：改自己负责的文件，跑断言，报告结果。视觉操作型任务（如 UI 自动化）按需调视觉。",
        boundary: "不越界改别的单元的文件，不审计划，不做最终验收。",
    },
    // ─── verifier：验收，配视觉（本地 Qwen3-Coder）───
    RoleConfig {
        role: RoleKind::Verifier,
        provider: PROVIDER_LOCAL_CODER,
        model: MODEL_QWEN3_CODER_30B,
        thinking: ThinkingLevel::Off,
        vision_enabled: true,
        vision_provider: Some(PROVIDER_LOCAL_VISION),
        vision_model: Some(MODEL_QWEN3_VL_4B),
        duty: "调用视觉确认事实（端到端/回归/破坏），依据需求验收标准判断是否符合需求。",
        boundary: "不重复审计划，不执行变更。只做确认做对，不做执行。",
    },
    // ─── auditor：深度审计，按需，不配视觉（云端 sapis glm-5.3-flash）───
    // 思考档位理由：auditor 继承原 auditor 深度审计定位、按需触发，
    // medium 档足够支撑全量取证 + 判断；flash 按 token 计费，high 会放大按需调用成本。
    RoleConfig {
        role: RoleKind::Auditor,
        provider: PROVIDER_SAPIS,
        model: MODEL_GLM_53_FLASH,
        thinking: ThinkingLevel::Medium,
        vision_enabled: false,
        vision_provider: None,
        vision_model: None,
        duty: "按需触发深度审计：高风险/不可逆/核心模块，全量取证 + 判断。",
        boundary: "不常跑，不重复 verifier 的常规验收，不做计划方向审查。",
    },
];

/// 按岗位取配置。
pub fn get(role: RoleKind) -> Option<&'static RoleConfig> {
    ROLE_CONFIGS.iter().find(|c| c.role == role)
}

/// 该岗位是否配视觉感知通道。
pub fn vision_enabled(role: RoleKind) -> bool {
    get(role).map(|c| c.vision_enabled).unwrap_or(false)
}

/// 返回配置表，供编排器遍历。
pub fn all_configs() -> &'static [RoleConfig] {
    ROLE_CONFIGS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_role_has_a_config() {
        for role in RoleKind::all() {
            assert!(get(*role).is_some(), "岗位 {:?} 缺少配置", role);
        }
    }

    #[test]
    fn role_names_are_unique_and_non_empty() {
        let mut names: Vec<&'static str> = ROLE_CONFIGS.iter().map(|c| c.role.as_str()).collect();
        let before = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(before, names.len(), "岗位名重复");
        for n in names {
            assert!(!n.is_empty(), "岗位名为空");
        }
    }

    #[test]
    fn gate_never_has_vision() {
        // 核心约束：gate 明确不配视觉，只对计划文本负责。
        let gate = get(RoleKind::Gate).expect("gate 配置存在");
        assert!(!gate.vision_enabled, "gate 不能配视觉");
        assert!(gate.vision_provider.is_none(), "gate 不能有视觉 provider");
        assert!(gate.vision_model.is_none(), "gate 不能有视觉模型");
    }

    #[test]
    fn vision_configs_have_both_provider_and_model() {
        // 配视觉的岗位，视觉 provider 和模型必须齐全。
        for c in ROLE_CONFIGS {
            if c.vision_enabled {
                assert!(
                    c.vision_provider.is_some(),
                    "{} 配了视觉但缺视觉 provider",
                    c.role.as_str()
                );
                assert!(
                    c.vision_model.is_some(),
                    "{} 配了视觉但缺视觉模型",
                    c.role.as_str()
                );
            }
        }
    }

    #[test]
    fn strong_model_for_auditor_role() {
        // 想和判的岗位中，auditor 用云端 sapis 的 glm-5.3-flash（深度审计）；
        // gate 同用 glm-5.3-flash（见 gate_uses_sapis_glm_high_thinking），
        // 调研/规划主力岗用本地 dsv4pro（见 dsv4pro_for_scout_planner）。
        let c = get(RoleKind::Auditor).expect("配置存在");
        assert_eq!(
            c.provider, PROVIDER_SAPIS,
            "auditor 是判断岗，应走云端 sapis provider"
        );
        assert_eq!(
            c.model, MODEL_GLM_53_FLASH,
            "auditor 是判断岗，应配云端 glm-5.3-flash"
        );
    }

    #[test]
    fn dsv4pro_for_scout_planner() {
        // 调研/规划（主力）用本地 local-dsv4pro 的 DeepSeek-V4-Pro-4B。
        for role in [RoleKind::Scout, RoleKind::Planner] {
            let c = get(role).expect("配置存在");
            assert_eq!(
                c.provider, PROVIDER_LOCAL_DSV4PRO,
                "岗位 {:?} 应走本地 local-dsv4pro provider",
                role
            );
            assert_eq!(
                c.model, MODEL_DSV4PRO_4B,
                "岗位 {:?} 应配本地 dsv4pro 主力模型",
                role
            );
        }
    }

    #[test]
    fn scout_thinking_off_for_contract_obedience() {
        // scout 是严格输出契约的取证岗，思考必须关闭：实测 high 思考在真实工具
        // 上下文下发生结论性漂移（把只读工具边界误当环境事实、输出可行性结论，
        // 污染 planner 输入），关思考提升契约遵守度。
        let c = get(RoleKind::Scout).expect("配置存在");
        assert_eq!(
            c.thinking,
            ThinkingLevel::Off,
            "scout 思考必须关闭（严格输出契约的取证岗，high 实测漂移）"
        );
    }

    #[test]
    fn planner_keeps_high_thinking() {
        // planner 保持 high 不动：直测开/关思考均能产出合规计划，
        // 真实复跑的失败是 scout 事实污染的下游，planner 本身无问题。
        let c = get(RoleKind::Planner).expect("配置存在");
        assert_eq!(
            c.thinking,
            ThinkingLevel::High,
            "planner 保持 high（主力管思考，直测两档均合规）"
        );
    }

    #[test]
    fn local_gptoss_for_worker() {
        // 执行岗用本地 GPT-OSS-20b，思考关闭；视觉字段按声明保留（按需，运行时标准是环境变量）。
        let c = get(RoleKind::Worker).expect("配置存在");
        assert_eq!(
            c.provider, PROVIDER_LOCAL_GPTOSS,
            "worker 应走本地 local-gptoss provider"
        );
        assert_eq!(c.model, MODEL_GPT_OSS_20B, "worker 应配本地 GPT-OSS-20b");
        assert_eq!(c.thinking, ThinkingLevel::Off, "worker 思考必须关闭");
        assert!(!c.vision_enabled, "worker 视觉为按需声明，不默认启用");
        assert!(
            c.vision_provider.is_some(),
            "worker 按需视觉的字段声明必须保留"
        );
        assert!(
            c.vision_model.is_some(),
            "worker 按需视觉的字段声明必须保留"
        );
    }

    #[test]
    fn local_coder_for_verifier() {
        // 验收岗用本地 Qwen3-Coder-30B，思考关闭。
        let c = get(RoleKind::Verifier).expect("配置存在");
        assert_eq!(
            c.provider, PROVIDER_LOCAL_CODER,
            "verifier 应走本地 local-coder provider"
        );
        assert_eq!(
            c.model, MODEL_QWEN3_CODER_30B,
            "verifier 应配本地 Qwen3-Coder-30B"
        );
        assert_eq!(c.thinking, ThinkingLevel::Off, "verifier 思考必须关闭");
    }

    #[test]
    fn gate_uses_sapis_glm_high_thinking() {
        // gate 是决策中枢：用云端 sapis glm-5.3-flash（强推理）+ 最高思考档位做对抗。
        let gate = get(RoleKind::Gate).expect("gate 配置存在");
        assert_eq!(gate.provider, PROVIDER_SAPIS, "gate 应走 sapis provider");
        assert_eq!(gate.model, MODEL_GLM_53_FLASH, "gate 应配 glm-5.3-flash");
        assert_eq!(gate.thinking, ThinkingLevel::High, "gate 应配最高思考档位");
        assert!(!gate.vision_enabled, "gate 不能配视觉");
    }

    #[test]
    fn auditor_uses_sapis_glm_medium_thinking() {
        // auditor 深度审计用云端 sapis glm-5.3-flash（继承原深度审计定位，按需触发，档位 medium）。
        let c = get(RoleKind::Auditor).expect("配置存在");
        assert_eq!(c.provider, PROVIDER_SAPIS, "auditor 应走 sapis provider");
        assert_eq!(c.model, MODEL_GLM_53_FLASH, "auditor 应配 glm-5.3-flash");
        assert_eq!(
            c.thinking,
            ThinkingLevel::Medium,
            "auditor 按需深度审计，档位应为 medium"
        );
        assert!(!c.vision_enabled, "auditor 不配视觉");
    }
}
