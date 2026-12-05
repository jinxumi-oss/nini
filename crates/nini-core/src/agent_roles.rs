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
//! - **主模型**（`sapis` / mimo-v2.6-flash、`xfyun-maas` / spark-x2.6-4b）接收视觉事实，
//!   负责**思考、判断、决策、下达下一步**。
//!
//! # 模型与岗位分配
//!
//! | 岗位 | 主模型 | 思考档位 | 视觉 |
//! |---|---|---|---|
//! | scout | DeepSeek-V4-Pro-Qwen3.5-4B（本地） | Off | ✅ 必配（获取事实） |
//! | planner | DeepSeek-V4-Pro-Qwen3.5-4B（本地） | Off | ❌ |
//! | gate | spark-x2.6（xfyun-maas） | high | ❌ **明确不配** |
//! | worker | Qwen3-Coder-30B（本地） | Off | ⚙️ 按需 |
//! | verifier | DeepSeek-V4-Pro-Qwen3.5-4B（本地） | Off | ✅ 必配（确认事实） |
//! | auditor | mimo-v2.6-flash（sapis） | medium | ❌ |
//!
//! 分配逻辑：调研/规划/验收三岗位用本地 DeepSeek-V4-Pro-Qwen3.5-4B（实测：思考必须关，
//! 否则思考循环吃光预算产出空结果）；编码岗用本地 Qwen3-Coder-30B；gate 用 xfyun 的
//! spark-x2.6（强推理，管对抗性方向审查）；auditor 用 mimo-v2.6-flash；视觉管「看」。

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
    /// 视觉模型的 provider id（`vision_enabled` 为 true 时有效）。
    pub vision_provider: Option<&'static str>,
    /// 视觉模型 id（`vision_enabled` 为 true 时有效）。
    pub vision_model: Option<&'static str>,
    /// 职责：这个岗位做什么。
    pub duty: &'static str,
    /// 边界：这个岗位**不做什么**，防止越界。
    pub boundary: &'static str,
}

/// 讯飞星火 MaaS provider id（Anthropic 兼容端点，轻量模型仍在用）。
pub const PROVIDER_XFYUN: &str = "xfyun";
/// 本地视觉模型 provider id（llama.cpp OpenAI 兼容端点）。
pub const PROVIDER_LOCAL_VISION: &str = "local-vision";
/// SAPIS 聚合端点 provider id（在 `~/.nini/agent/models.json` 中声明）。
pub const PROVIDER_SAPIS: &str = "sapis";
/// 本地调研/规划/验收岗 provider id（llama.cpp OpenAI 兼容端点，端口 8126）。
pub const PROVIDER_LOCAL_DSV4PRO: &str = "local-dsv4pro";
/// 本地编码岗 provider id（llama.cpp OpenAI 兼容端点，端口 8793）。
pub const PROVIDER_LOCAL_CODER: &str = "local-coder";

/// 强推理主模型：SAPIS 聚合端点的 mimo-v2.6-flash，做"想和判"。
pub const MODEL_MIMO_V26_FLASH: &str = "mimo-v2.6-flash";
/// 讯飞星火主模型：spark-x2.6（强推理，gate 岗对抗性方向审查用）。
pub const MODEL_SPARK_X26: &str = "spark-x2.6";
/// 本地视觉模型（Qwen3-VL-4B，只描述事实）。
pub const MODEL_QWEN3_VL_4B: &str = "Qwen3VL-4B-Instruct-Q4_K_M.gguf";

/// 本地调研/规划/验收岗主模型：DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic。
pub const MODEL_DSV4PRO_4B: &str = "DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic";
/// 本地编码岗模型：Qwen3-Coder-30B-A3B-Instruct。
pub const MODEL_QWEN3_CODER_30B: &str = "Qwen3-Coder-30B-A3B-Instruct";

/// 六个岗位的配置表 —— **单一真源**。
pub static ROLE_CONFIGS: &[RoleConfig] = &[
    // ─── scout：调研取证，配视觉 ───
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
    // ─── planner：规划，不配视觉 ───
    RoleConfig {
        role: RoleKind::Planner,
        provider: PROVIDER_LOCAL_DSV4PRO,
        model: MODEL_DSV4PRO_4B,
        thinking: ThinkingLevel::Off,
        vision_enabled: false,
        vision_provider: None,
        vision_model: None,
        duty: "依据事实制定计划，把计划分解为最小单元，标注依赖、文件互斥、可并行性。",
        boundary: "不执行变更，不审方向（审方向是 gate 的职责），不做验收。",
    },
    // ─── gate：计划审查，明确不配视觉 ───
    RoleConfig {
        role: RoleKind::Gate,
        provider: PROVIDER_XFYUN,
        model: MODEL_SPARK_X26,
        thinking: ThinkingLevel::High,
        vision_enabled: false,
        vision_provider: None,
        vision_model: None,
        duty: "只对计划负责：审方向是否被事实支撑、计划是否相称、分解是否最小、依赖标注是否成立。宁严勿宽，有疑就停。",
        boundary: "不审代码、不审交付物、不用视觉。结构校验（依赖/文件互斥/最小性的形式）由确定性内核做，gate 不做过载。",
    },
    // ─── worker：执行，视觉按需 ───
    RoleConfig {
        role: RoleKind::Worker,
        provider: PROVIDER_LOCAL_CODER,
        model: MODEL_QWEN3_CODER_30B,
        thinking: ThinkingLevel::Off,
        vision_enabled: false,
        vision_provider: Some(PROVIDER_LOCAL_VISION),
        vision_model: Some(MODEL_QWEN3_VL_4B),
        duty: "执行分给自己的最小单元：改自己负责的文件，跑断言，报告结果。视觉操作型任务（如 UI 自动化）按需调视觉。",
        boundary: "不越界改别的单元的文件，不审计划，不做最终验收。",
    },
    // ─── verifier：验收，配视觉 ───
    RoleConfig {
        role: RoleKind::Verifier,
        provider: PROVIDER_LOCAL_DSV4PRO,
        model: MODEL_DSV4PRO_4B,
        thinking: ThinkingLevel::Off,
        vision_enabled: true,
        vision_provider: Some(PROVIDER_LOCAL_VISION),
        vision_model: Some(MODEL_QWEN3_VL_4B),
        duty: "调用视觉确认事实（端到端/回归/破坏），依据需求验收标准判断是否符合需求。",
        boundary: "不重复审计划，不执行变更。只做确认做对，不做执行。",
    },
    // ─── auditor：深度审计，按需，不配视觉 ───
    RoleConfig {
        role: RoleKind::Auditor,
        provider: PROVIDER_SAPIS,
        model: MODEL_MIMO_V26_FLASH,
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
        // 想和判的岗位中，auditor 仍用强模型 mimo-v2.6-flash；
        // gate 已切换到 xfyun spark-x2.6（见 gate_uses_xfyun_spark_high_thinking），
        // planner 已切换到本地 DeepSeek-V4-Pro-Qwen3.5-4B。
        let c = get(RoleKind::Auditor).expect("配置存在");
        assert_eq!(
            c.model, MODEL_MIMO_V26_FLASH,
            "auditor 是判断岗，应配强模型 mimo-v2.6-flash"
        );
    }

    #[test]
    fn local_model_for_scout_planner_verifier() {
        // 调研/规划/验收三岗位用本地 DeepSeek-V4-Pro-Qwen3.5-4B，思考关闭。
        for role in [RoleKind::Scout, RoleKind::Planner, RoleKind::Verifier] {
            let c = get(role).expect("配置存在");
            assert_eq!(
                c.provider, PROVIDER_LOCAL_DSV4PRO,
                "岗位 {:?} 应走本地 local-dsv4pro provider",
                role
            );
            assert_eq!(
                c.model, MODEL_DSV4PRO_4B,
                "岗位 {:?} 应配本地 DeepSeek-V4-Pro-Qwen3.5-4B",
                role
            );
            assert_eq!(
                c.thinking, ThinkingLevel::Off,
                "岗位 {:?} 思考必须关闭（实测思考循环会吃光预算）",
                role
            );
        }
    }

    #[test]
    fn local_coder_for_worker() {
        // 编码岗用本地 Qwen3-Coder-30B，思考关闭。
        let c = get(RoleKind::Worker).expect("配置存在");
        assert_eq!(c.provider, PROVIDER_LOCAL_CODER, "worker 应走本地 local-coder provider");
        assert_eq!(c.model, MODEL_QWEN3_CODER_30B, "worker 应配本地 Qwen3-Coder-30B");
        assert_eq!(c.thinking, ThinkingLevel::Off, "worker 思考必须关闭");
    }

    #[test]
    fn gate_uses_xfyun_spark_high_thinking() {
        // gate 是决策中枢：用 xfyun spark-x2.6（强推理）+ 最高思考档位做对抗。
        let gate = get(RoleKind::Gate).expect("gate 配置存在");
        assert_eq!(gate.provider, PROVIDER_XFYUN, "gate 应走 xfyun provider");
        assert_eq!(gate.model, MODEL_SPARK_X26, "gate 应配 spark-x2.6");
        assert_eq!(gate.thinking, ThinkingLevel::High, "gate 应配最高思考档位");
        assert!(!gate.vision_enabled, "gate 不能配视觉");
    }

    #[test]
    fn auditor_still_uses_mimo() {
        // auditor 未在本轮调整范围，保持 sapis/mimo-v2.6-flash。
        let c = get(RoleKind::Auditor).expect("配置存在");
        assert_eq!(c.provider, PROVIDER_SAPIS, "auditor 应保持 sapis provider");
        assert_eq!(c.model, MODEL_MIMO_V26_FLASH, "auditor 应保持 mimo-v2.6-flash");
    }
}
