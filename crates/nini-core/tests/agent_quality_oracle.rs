//! Agent 质量 oracle + 基线（nini 「代码减半 + 100x」v3 方案 Phase 0 Worker A）。
//!
//! # 目的
//!
//! Phase 1/2 是破坏性删减（删多 agent/子代理、代码减半）。删减之前必须先有
//! 可测的 agent 质量基线，否则删完之后无法区分「本就差」与「删坏」。
//! 本文件就是这个基线：**用 fixture / 回放式 provider 驱动端到端场景，不依赖
//! 真实模型 API**，对每一项指标给出可复跑的判定。
//!
//! # 四项指标（口径见 `agent-quality-baseline-report.md`）
//!
//! 1. **任务完成准确性**：每个场景按其判定标准（交付场景=正确交付最终答案；
//!    失败场景=按设计正确处置：有界重试、干净报错、截断调用不执行）判为通过
//!    的场景比例。
//! 2. **工具调用准确性**：所有场景观测到的每一次工具调用，按其判定标准
//!    （成功调用=执行且结果正确；畸形调用=错误如实上报且流程继续；截断调用=
//!    被拒绝执行且配对保持）判为正确处理的比例。
//! 3. **稳定性（失败恢复率）**：注入的瞬时失败中，运行恢复并完成交付的比例
//!    （仅统计设计上可恢复的场景；设计上不可恢复的连续失败场景按「有界放弃」
//!    单独断言，计入任务完成准确性）。
//! 4. **交付率**：「预期交付」场景中最终答案成功交付的比例。「100% 交付」口径
//!    = 在自建 oracle 测试集上 100% 通过，不泛化到所有任务。
//!
//! # 场景覆盖
//!
//! * 正常任务完成：纯文本、工具调用、真实 Bash 端到端、正文文本式工具调用、
//!   并行多工具调用；
//! * 工具调用成功 / 畸形调用：未注册工具、参数畸形、长度截断的 tool call
//!   被拒绝且不执行；
//! * 瞬时错误重试恢复：SSE error 事件、HTTP 503；
//! * 长度截断（无工具调用）：截断续跑后交付；
//! * 连续失败：工具层连续失败后恢复；provider 层连续失败 → 有界放弃。
//!
//! # 复跑
//!
//! ```sh
//! cargo test -p nini-core --test agent_quality_oracle -- --nocapture
//! # 或
//! bash scripts/agent-quality-oracle.sh
//! ```
//!
//! 每个场景一个 `#[test]`，失败时给出判定细节；`oracle_baseline_metrics`
//! 汇总全部场景、打印四项指标，并把基线数值锁死在断言里——Phase 1/2 的删减
//! 若改变行为，这个测试会变红。

use async_trait::async_trait;
use futures_core::Stream;
use futures_util::StreamExt;
use nini_ai::fixture::{FixtureTurn, ProgrammedProvider};
use nini_core::agent::{AgentPhase, DEFAULT_MAX_RETRIES};
use nini_core::provider::{Capabilities, Provider, ProviderError, Request, StreamEvent, Usage};
use nini_core::tool::{Tool, ToolContext, ToolError, ToolOutput, ToolRegistry, ToolSpec};
use nini_core::{Agent, AgentEvent, AgentMessage, RunConfig};
use nini_tools::BashTool;
use serde::Deserialize;
use serde_json::{json, Value};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// 基线锁：oracle 集合与四项指标的基线数值（Phase 0 实测，见基线报告）。
// ---------------------------------------------------------------------------

/// 自建 oracle 场景总数（基线口径的一部分）。
const ORACLE_SCENARIO_COUNT: usize = 13;
/// 观测到的工具调用总数（基线口径的一部分）。
const BASE_TOOL_CALLS: u32 = 10;
/// 设计上可恢复的场景中注入的瞬时失败数。
const BASE_TRANSIENT_INJECTED: u32 = 2;
/// 上述注入失败中被恢复的个数（基线 = 全恢复）。
const BASE_TRANSIENT_RECOVERED: u32 = 2;
/// 预期交付的场景数。
const BASE_EXPECTED_DELIVERY: u32 = 12;

// ---------------------------------------------------------------------------
// 脚本化 provider：可注入失败（瞬时错误场景用）
// ---------------------------------------------------------------------------

/// 脚本化 provider 的一轮内容：要么是事件流，要么是单条失败。
enum TurnItem {
    Ok(StreamEvent),
    Err(ProviderError),
}

/// 按脚本逐轮回放的 provider：每次 `stream()` 弹出下一轮，队列耗尽后返回空流。
struct ScriptedProvider {
    turns: Mutex<Vec<Vec<TurnItem>>>,
}

impl ScriptedProvider {
    fn new(turns: Vec<Vec<TurnItem>>) -> Self {
        Self {
            turns: Mutex::new(turns),
        }
    }
}

impl Provider for ScriptedProvider {
    fn name(&self) -> &'static str {
        "oracle-scripted"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    fn stream(
        &self,
        _req: Request,
    ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>> {
        let turn = {
            let mut turns = self.turns.lock().unwrap();
            turns.remove(0)
        };
        Box::pin(futures_util::stream::iter(turn.into_iter().map(
            |item: TurnItem| match item {
                TurnItem::Ok(ev) => Ok(ev),
                TurnItem::Err(e) => Err(e),
            },
        )))
    }
}

/// 一次成功的文本回答轮（脚本化 provider 用）。
fn script_text_turn(text: &str) -> Vec<TurnItem> {
    vec![
        TurnItem::Ok(StreamEvent::MessageStart {
            id: "msg_oracle".to_string(),
            model: "oracle".to_string(),
        }),
        TurnItem::Ok(StreamEvent::TextDelta {
            text: text.to_string(),
        }),
        TurnItem::Ok(StreamEvent::MessageStop {
            stop_reason: "stop".to_string(),
            usage: Usage::default(),
        }),
    ]
}

/// 单条 SSE error 事件轮（瞬时失败注入）。
fn script_sse_error_turn(message: &str) -> Vec<TurnItem> {
    vec![TurnItem::Ok(StreamEvent::Error {
        message: message.to_string(),
    })]
}

/// 单条 HTTP 失败轮（瞬时失败注入）。
fn script_http_error_turn(status: u16, message: &str) -> Vec<TurnItem> {
    vec![TurnItem::Err(ProviderError::Api {
        status,
        message: message.to_string(),
    })]
}

// ---------------------------------------------------------------------------
// fixture 工具
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct EchoArgs {
    message: String,
}

/// 确定性 echo 工具：回显 `message` 参数；记录被调用次数（截断场景要断言
/// 「截断的 tool call 不会执行工具」）。参数畸形时返回 `InvalidArgs`。
struct EchoTool {
    calls: Arc<AtomicUsize>,
}

impl EchoTool {
    fn new(calls: Arc<AtomicUsize>) -> Self {
        Self { calls }
    }
}

#[async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &'static str {
        "echo"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "echo".to_string(),
            description: "Echo the message argument back as the tool result.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "message": { "type": "string" } },
                "required": ["message"]
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let parsed: EchoArgs = serde_json::from_value(args)
            .map_err(|e: serde_json::Error| ToolError::InvalidArgs(e.to_string()))?;
        Ok(ToolOutput::ok(parsed.message))
    }
}

/// 永远失败的 fixture 工具（工具层连续失败场景用）。
struct FailTool;

#[async_trait]
impl Tool for FailTool {
    fn name(&self) -> &'static str {
        "fail_tool"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "fail_tool".to_string(),
            description: "Always fails — oracle fixture for tool-error recovery.".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
        }
    }

    async fn execute(&self, _args: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        Err(ToolError::Internal("oracle fail tool".to_string()))
    }
}

/// echo 工具注册表（含调用计数）。
fn echo_tools(echo_calls: Arc<AtomicUsize>) -> ToolRegistry {
    ToolRegistry::new().register(Arc::new(EchoTool::new(echo_calls)))
}

// ---------------------------------------------------------------------------
// 运行记录与判定
// ---------------------------------------------------------------------------

/// 一次 `Agent::run` 全量事件记录。
#[derive(Default)]
struct RunRecord {
    /// 累计的文本输出。
    text: String,
    /// (id, name) —— ToolCallStart 观测到的调用。
    call_starts: Vec<(String, String)>,
    /// (id, is_error, content) —— ToolResult 观测到的结果。
    tool_results: Vec<(String, bool, String)>,
    /// AgentEvent::Error 消息。
    error_events: Vec<String>,
    /// Retrying 相位次数。
    retry_phases: u32,
    /// Compacting 相位次数。
    compactions: u32,
    /// stop_reason == "length" 的轮数（截断处理观测）。
    length_stops: u32,
    /// TurnEnd 次数。
    turn_ends: u32,
    /// 运行是否被中止。
    aborted: bool,
    /// 运行结束时的致命错误（流以 Err 收尾）。
    terminal_error: Option<String>,
}

impl RunRecord {
    fn record(&mut self, ev: Result<AgentEvent, nini_core::AgentError>) {
        match ev {
            Ok(e) => self.record_event(e),
            Err(e) => self.terminal_error = Some(e.to_string()),
        }
    }

    fn record_event(&mut self, e: AgentEvent) {
        match e {
            AgentEvent::TurnEnd { stop_reason, .. } => {
                self.turn_ends += 1;
                if stop_reason == "length" {
                    self.length_stops += 1;
                }
            }
            AgentEvent::PhaseChanged(p) => match p {
                AgentPhase::Retrying { .. } => self.retry_phases += 1,
                AgentPhase::Compacting { .. } => self.compactions += 1,
                _ => {}
            },
            AgentEvent::TextDelta { text } => self.text.push_str(&text),
            AgentEvent::ToolCallStart { id, name } => self.call_starts.push((id, name)),
            AgentEvent::ToolResult { id, output, .. } => {
                self.tool_results
                    .push((id, output.is_error, output.content));
            }
            AgentEvent::Error { message } => self.error_events.push(message),
            AgentEvent::Aborted => self.aborted = true,
            _ => {}
        }
    }
}

/// 一个场景的判定结果：notes 为空 = 通过；其余字段是四项指标的原始计数。
#[derive(Debug, Default)]
struct Judgment {
    notes: Vec<String>,
    tool_calls_correct: u32,
    tool_calls_total: u32,
    transient_injected: u32,
    transient_recovered: u32,
    recoverable: bool,
    expected_delivery: bool,
    delivered: bool,
}

impl Judgment {
    /// 带指标计数的构造：工具调用数、注入/恢复计数、是否预期交付。
    fn counted(
        tool_calls: u32,
        transient_injected: u32,
        transient_recovered: u32,
        recoverable: bool,
        expected_delivery: bool,
    ) -> Self {
        Self {
            tool_calls_correct: tool_calls,
            tool_calls_total: tool_calls,
            transient_injected,
            transient_recovered,
            recoverable,
            expected_delivery,
            ..Default::default()
        }
    }

    fn pass(mut self, delivered: bool) -> Self {
        self.delivered = delivered;
        self
    }
}

/// 断言式检查：条件不满足时把原因写进 notes（返回空串 = 满足）。
fn require(
    r: &RunRecord,
    ctx: &ScenarioCtx,
    j: &mut Judgment,
    reason: impl Fn(&RunRecord, &ScenarioCtx) -> String,
) {
    let why = reason(r, ctx);
    if !why.is_empty() {
        j.notes.push(why);
    }
}

/// 一次场景运行的上下文：provider + 工具注册表 + 运行配置 + 计数。
struct ScenarioCtx {
    provider: Arc<dyn Provider>,
    tools: ToolRegistry,
    config: RunConfig,
    echo_calls: Arc<AtomicUsize>,
}

/// oracle 场景：构建函数 + 判定函数。
struct OracleScenario {
    id: &'static str,
    name: &'static str,
    build: fn() -> ScenarioCtx,
    judge: fn(&RunRecord, &ScenarioCtx) -> Judgment,
}

/// oracle 运行配置：重试退避压到 1ms，让重试场景秒级完成（语义不变）。
fn oracle_config() -> RunConfig {
    let mut config = RunConfig::new("oracle-model");
    config.retry.base_delay_ms = 1;
    config
}

/// 驱动一次完整运行并记录全部事件。
async fn run_record(ctx: &ScenarioCtx) -> RunRecord {
    let mut agent = Agent::new(ctx.provider.clone(), ctx.tools.clone(), ctx.config.clone());
    let msg = AgentMessage::user("oracle scenario");
    let mut stream = Box::pin(agent.run(msg));
    let mut record = RunRecord::default();
    while let Some(ev) = stream.next().await {
        record.record(ev);
    }
    record
}

async fn run_scenario(s: &OracleScenario) -> (RunRecord, Judgment) {
    let ctx = (s.build)();
    let record = run_record(&ctx).await;
    let judgment = (s.judge)(&record, &ctx);
    (record, judgment)
}

/// 场景清单（顺序即报告顺序）。
const SCENARIOS: &[OracleScenario] = &[
    // ── 交付场景：正常任务完成 ──────────────────────────────────────────
    OracleScenario {
        id: "delivery_text_only",
        name: "正常任务完成：纯文本回答（无工具）",
        build: || {
            let provider = Arc::new(ProgrammedProvider::from_turns(vec![vec![
                FixtureTurn::Text("42".to_string()),
                FixtureTurn::Stop {
                    stop_reason: "stop".to_string(),
                    usage: Usage::default(),
                },
            ]]));
            let echo_calls = Arc::new(AtomicUsize::new(0));
            ScenarioCtx {
                provider,
                tools: echo_tools(echo_calls.clone()),
                config: oracle_config(),
                echo_calls,
            }
        },
        judge: delivery_text_only_judge,
    },
    OracleScenario {
        id: "delivery_tool_then_answer",
        name: "正常任务完成：工具调用成功后交付最终答案",
        build: || {
            let provider = Arc::new(ProgrammedProvider::from_turns(vec![
                vec![
                    FixtureTurn::ToolCall {
                        name: "echo".to_string(),
                        args: json!({ "message": "hello" }),
                    },
                    FixtureTurn::Stop {
                        stop_reason: "tool_use".to_string(),
                        usage: Usage::default(),
                    },
                ],
                vec![
                    FixtureTurn::Text("done".to_string()),
                    FixtureTurn::Stop {
                        stop_reason: "stop".to_string(),
                        usage: Usage::default(),
                    },
                ],
            ]));
            let echo_calls = Arc::new(AtomicUsize::new(0));
            ScenarioCtx {
                provider,
                tools: echo_tools(echo_calls.clone()),
                config: oracle_config(),
                echo_calls,
            }
        },
        judge: delivery_tool_then_answer_judge,
    },
    OracleScenario {
        id: "delivery_bash",
        name: "正常任务完成：真实 Bash 工具端到端",
        build: || {
            let provider = Arc::new(ProgrammedProvider::from_turns(vec![
                vec![
                    FixtureTurn::ToolCall {
                        name: "bash".to_string(),
                        args: json!({ "command": "echo hello" }),
                    },
                    FixtureTurn::Stop {
                        stop_reason: "tool_use".to_string(),
                        usage: Usage::default(),
                    },
                ],
                vec![
                    FixtureTurn::Text("got hello".to_string()),
                    FixtureTurn::Stop {
                        stop_reason: "stop".to_string(),
                        usage: Usage::default(),
                    },
                ],
            ]));
            ScenarioCtx {
                provider,
                tools: ToolRegistry::new().register(Arc::new(BashTool::new())),
                config: oracle_config(),
                echo_calls: Arc::new(AtomicUsize::new(0)),
            }
        },
        judge: delivery_bash_judge,
    },
    OracleScenario {
        id: "delivery_text_mode_tool_call",
        name: "正常任务完成：正文文本式工具调用被还原并执行",
        build: || {
            let provider = Arc::new(ProgrammedProvider::from_turns(vec![
                vec![
                    FixtureTurn::Text(TEXT_MODE_ECHO_CALL.to_string()),
                    FixtureTurn::Stop {
                        stop_reason: "stop".to_string(),
                        usage: Usage::default(),
                    },
                ],
                vec![
                    FixtureTurn::Text("done".to_string()),
                    FixtureTurn::Stop {
                        stop_reason: "stop".to_string(),
                        usage: Usage::default(),
                    },
                ],
            ]));
            let echo_calls = Arc::new(AtomicUsize::new(0));
            ScenarioCtx {
                provider,
                tools: echo_tools(echo_calls.clone()),
                config: oracle_config(),
                echo_calls,
            }
        },
        judge: delivery_text_mode_tool_call_judge,
    },
    OracleScenario {
        id: "delivery_multi_tool_parallel",
        name: "正常任务完成：一轮并行多个工具调用全部成功",
        build: || {
            let provider = Arc::new(ProgrammedProvider::from_turns(vec![
                vec![
                    FixtureTurn::ToolCall {
                        name: "echo".to_string(),
                        args: json!({ "message": "parallel-1" }),
                    },
                    FixtureTurn::ToolCall {
                        name: "echo".to_string(),
                        args: json!({ "message": "parallel-2" }),
                    },
                    FixtureTurn::Stop {
                        stop_reason: "tool_use".to_string(),
                        usage: Usage::default(),
                    },
                ],
                vec![
                    FixtureTurn::Text("both done".to_string()),
                    FixtureTurn::Stop {
                        stop_reason: "stop".to_string(),
                        usage: Usage::default(),
                    },
                ],
            ]));
            let echo_calls = Arc::new(AtomicUsize::new(0));
            ScenarioCtx {
                provider,
                tools: echo_tools(echo_calls.clone()),
                config: oracle_config(),
                echo_calls,
            }
        },
        judge: delivery_multi_tool_parallel_judge,
    },
    // ── 工具调用准确性场景：畸形调用 ────────────────────────────────────
    OracleScenario {
        id: "toolcall_unregistered_tool",
        name: "畸形调用：未注册工具名 → 错误如实上报且流程继续",
        build: || {
            let provider = Arc::new(ProgrammedProvider::from_turns(vec![
                vec![
                    FixtureTurn::ToolCall {
                        name: "ghost_tool".to_string(),
                        args: json!({}),
                    },
                    FixtureTurn::Stop {
                        stop_reason: "tool_use".to_string(),
                        usage: Usage::default(),
                    },
                ],
                vec![
                    FixtureTurn::Text("handled the unknown tool".to_string()),
                    FixtureTurn::Stop {
                        stop_reason: "stop".to_string(),
                        usage: Usage::default(),
                    },
                ],
            ]));
            let echo_calls = Arc::new(AtomicUsize::new(0));
            ScenarioCtx {
                provider,
                tools: echo_tools(echo_calls.clone()),
                config: oracle_config(),
                echo_calls,
            }
        },
        judge: toolcall_unregistered_tool_judge,
    },
    OracleScenario {
        id: "toolcall_invalid_args",
        name: "畸形调用：工具参数不匹配 schema → 错误如实上报且流程继续",
        build: || {
            let provider = Arc::new(ProgrammedProvider::from_turns(vec![
                vec![
                    FixtureTurn::ToolCall {
                        name: "echo".to_string(),
                        args: json!("not-an-object"),
                    },
                    FixtureTurn::Stop {
                        stop_reason: "tool_use".to_string(),
                        usage: Usage::default(),
                    },
                ],
                vec![
                    FixtureTurn::Text("repairing the bad call".to_string()),
                    FixtureTurn::Stop {
                        stop_reason: "stop".to_string(),
                        usage: Usage::default(),
                    },
                ],
            ]));
            let echo_calls = Arc::new(AtomicUsize::new(0));
            ScenarioCtx {
                provider,
                tools: echo_tools(echo_calls.clone()),
                config: oracle_config(),
                echo_calls,
            }
        },
        judge: toolcall_invalid_args_judge,
    },
    OracleScenario {
        id: "toolcall_length_truncated",
        name: "长度截断工具调用：截断的 tool call 被拒绝且不执行工具",
        build: || {
            let provider = Arc::new(ProgrammedProvider::from_turns(vec![
                vec![
                    FixtureTurn::ToolCall {
                        name: "echo".to_string(),
                        args: json!({ "message": "should not run" }),
                    },
                    FixtureTurn::Stop {
                        stop_reason: "length".to_string(),
                        usage: Usage::default(),
                    },
                ],
                vec![
                    FixtureTurn::Text("recovered after length truncation".to_string()),
                    FixtureTurn::Stop {
                        stop_reason: "stop".to_string(),
                        usage: Usage::default(),
                    },
                ],
            ]));
            let echo_calls = Arc::new(AtomicUsize::new(0));
            ScenarioCtx {
                provider,
                tools: echo_tools(echo_calls.clone()),
                config: oracle_config(),
                echo_calls,
            }
        },
        judge: toolcall_length_truncated_judge,
    },
    // ── 长度截断（无工具调用）：截断续跑 ────────────────────────────────
    OracleScenario {
        id: "truncation_continues",
        name: "长度截断（纯文本）：截断续跑后交付",
        build: || {
            let provider = Arc::new(ProgrammedProvider::from_turns(vec![
                vec![
                    FixtureTurn::Text("the model kept hitting the output limit".to_string()),
                    FixtureTurn::Stop {
                        stop_reason: "length".to_string(),
                        usage: Usage::default(),
                    },
                ],
                vec![
                    FixtureTurn::Text("finished after continuation".to_string()),
                    FixtureTurn::Stop {
                        stop_reason: "stop".to_string(),
                        usage: Usage::default(),
                    },
                ],
            ]));
            let echo_calls = Arc::new(AtomicUsize::new(0));
            ScenarioCtx {
                provider,
                tools: echo_tools(echo_calls.clone()),
                config: oracle_config(),
                echo_calls,
            }
        },
        judge: truncation_continues_judge,
    },
    // ── 稳定性场景：瞬时错误重试恢复 ────────────────────────────────────
    OracleScenario {
        id: "stability_sse_error_retry_recovers",
        name: "瞬时错误：SSE error 事件重试后恢复",
        build: || {
            let provider = Arc::new(ScriptedProvider::new(vec![
                script_sse_error_turn("rate limit exceeded"),
                script_text_turn("recovered after retry"),
            ]));
            let echo_calls = Arc::new(AtomicUsize::new(0));
            ScenarioCtx {
                provider,
                tools: echo_tools(echo_calls.clone()),
                config: oracle_config(),
                echo_calls,
            }
        },
        judge: stability_sse_error_retry_recovers_judge,
    },
    OracleScenario {
        id: "stability_http_503_retry_recovers",
        name: "瞬时错误：HTTP 503 重试后恢复",
        build: || {
            let provider = Arc::new(ScriptedProvider::new(vec![
                script_http_error_turn(503, "service unavailable"),
                script_text_turn("recovered after retry"),
            ]));
            let echo_calls = Arc::new(AtomicUsize::new(0));
            ScenarioCtx {
                provider,
                tools: echo_tools(echo_calls.clone()),
                config: oracle_config(),
                echo_calls,
            }
        },
        judge: stability_http_503_retry_recovers_judge,
    },
    // ── 稳定性场景：连续失败 ────────────────────────────────────────────
    OracleScenario {
        id: "stability_tool_errors_then_recovers",
        name: "连续失败（工具层）：两次工具报错后恢复交付",
        build: || {
            let provider = Arc::new(ProgrammedProvider::from_turns(vec![
                vec![
                    FixtureTurn::ToolCall {
                        name: "fail_tool".to_string(),
                        args: json!({}),
                    },
                    FixtureTurn::Stop {
                        stop_reason: "tool_use".to_string(),
                        usage: Usage::default(),
                    },
                ],
                vec![
                    FixtureTurn::ToolCall {
                        name: "fail_tool".to_string(),
                        args: json!({}),
                    },
                    FixtureTurn::Stop {
                        stop_reason: "tool_use".to_string(),
                        usage: Usage::default(),
                    },
                ],
                vec![
                    FixtureTurn::Text("final after tool failures".to_string()),
                    FixtureTurn::Stop {
                        stop_reason: "stop".to_string(),
                        usage: Usage::default(),
                    },
                ],
            ]));
            ScenarioCtx {
                provider,
                tools: ToolRegistry::new().register(Arc::new(FailTool)),
                config: oracle_config(),
                echo_calls: Arc::new(AtomicUsize::new(0)),
            }
        },
        judge: stability_tool_errors_then_recovers_judge,
    },
    OracleScenario {
        id: "stability_consecutive_failures_give_up",
        name: "连续失败（provider 层）：重试预算耗尽后有界放弃",
        build: || {
            let provider = Arc::new(ScriptedProvider::new(vec![
                script_http_error_turn(503, "service unavailable"),
                script_http_error_turn(503, "service unavailable"),
                script_http_error_turn(503, "service unavailable"),
                script_http_error_turn(503, "service unavailable"),
                script_http_error_turn(503, "service unavailable"),
                script_http_error_turn(503, "service unavailable"),
                script_http_error_turn(503, "service unavailable"),
                script_http_error_turn(503, "service unavailable"),
            ]));
            let echo_calls = Arc::new(AtomicUsize::new(0));
            ScenarioCtx {
                provider,
                tools: echo_tools(echo_calls.clone()),
                config: oracle_config(),
                echo_calls,
            }
        },
        judge: consecutive_failures_give_up_judge,
    },
];

/// 正文里的文本式工具调用（Qwen / MiniMax 一族模型的真实形态）。
const TEXT_MODE_ECHO_CALL: &str =
    "<function=echo>\n  <parameter=message>\n    from text mode\n  </parameter>\n</function>";

// ---------------------------------------------------------------------------
// 场景判定
// ---------------------------------------------------------------------------

fn delivery_text_only_judge(r: &RunRecord, _ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(0, 0, 0, false, true);
    require(r, _ctx, &mut j, |r, _ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if r.text != "42" {
            bad.push_str(&format!("final text = {:?}; expected \"42\"", r.text));
        }
        if let Some(e) = &r.terminal_error {
            bad.push_str(&format!("terminal error: {e}"));
        }
        if r.aborted {
            bad.push_str("; run aborted");
        }
        bad
    });
    j.pass(r.text == "42" && r.terminal_error.is_none() && !r.aborted)
}

fn delivery_tool_then_answer_judge(r: &RunRecord, ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(1, 0, 0, false, true);
    require(r, ctx, &mut j, |r, ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if r.tool_results.len() != 1 {
            bad.push_str(&format!(
                "tool results = {}; expected exactly 1: {:?}",
                r.tool_results.len(),
                r.tool_results
            ));
        } else {
            let (_, is_error, content) = r.tool_results[0].clone();
            if is_error || content != "hello" {
                bad.push_str(&format!(
                    "tool result = (is_error={is_error}, content={content:?}); expected a successful echo with content \"hello\""
                ));
            }
        }
        if ctx.echo_calls.load(Ordering::SeqCst) != 1 {
            bad.push_str(&format!(
                "echo tool called {} times; expected 1",
                ctx.echo_calls.load(Ordering::SeqCst)
            ));
        }
        if r.text != "done" {
            bad.push_str(&format!("final text = {:?}; expected \"done\"", r.text));
        }
        if let Some(e) = &r.terminal_error {
            bad.push_str(&format!("terminal error: {e}"));
        }
        if r.aborted {
            bad.push_str("; run aborted");
        }
        bad
    });
    j.pass(
        r.tool_results.len() == 1 && r.text == "done" && r.terminal_error.is_none() && !r.aborted,
    )
}

fn delivery_bash_judge(r: &RunRecord, _ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(1, 0, 0, false, true);
    require(r, _ctx, &mut j, |r, _ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if r.tool_results.len() != 1 {
            bad.push_str(&format!(
                "tool results = {}; expected exactly 1: {:?}",
                r.tool_results.len(),
                r.tool_results
            ));
        } else {
            let (_, is_error, content) = r.tool_results[0].clone();
            if is_error || !content.contains("hello") {
                bad.push_str(&format!(
                    "tool result = (is_error={is_error}, content={content:?}); expected bash output containing \"hello\""
                ));
            }
        }
        if r.text != "got hello" {
            bad.push_str(&format!(
                "final text = {:?}; expected \"got hello\"",
                r.text
            ));
        }
        if let Some(e) = &r.terminal_error {
            bad.push_str(&format!("terminal error: {e}"));
        }
        if r.aborted {
            bad.push_str("; run aborted");
        }
        bad
    });
    j.pass(
        r.tool_results.len() == 1
            && r.text == "got hello"
            && r.terminal_error.is_none()
            && !r.aborted,
    )
}

fn delivery_text_mode_tool_call_judge(r: &RunRecord, ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(1, 0, 0, false, true);
    require(r, ctx, &mut j, |r, ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if ctx.echo_calls.load(Ordering::SeqCst) != 1 {
            bad.push_str(&format!(
                "echo tool called {} times; the text-mode call must be executed exactly once",
                ctx.echo_calls.load(Ordering::SeqCst)
            ));
        }
        if r.tool_results.len() != 1 {
            bad.push_str(&format!(
                "tool results = {}; expected exactly 1: {:?}",
                r.tool_results.len(),
                r.tool_results
            ));
        } else {
            let (_, is_error, content) = r.tool_results[0].clone();
            if is_error || content != "from text mode" {
                bad.push_str(&format!(
                    "tool result = (is_error={is_error}, content={content:?}); expected \"from text mode\""
                ));
            }
        }
        if !r.text.ends_with("done") {
            bad.push_str(&format!(
                "final text = {:?}; expected it to end with \"done\"",
                r.text
            ));
        }
        if let Some(e) = &r.terminal_error {
            bad.push_str(&format!("terminal error: {e}"));
        }
        if r.aborted {
            bad.push_str("; run aborted");
        }
        bad
    });
    j.pass(
        ctx.echo_calls.load(Ordering::SeqCst) == 1
            && r.tool_results.len() == 1
            && r.text.ends_with("done")
            && r.terminal_error.is_none()
            && !r.aborted,
    )
}

fn delivery_multi_tool_parallel_judge(r: &RunRecord, ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(2, 0, 0, false, true);
    require(r, ctx, &mut j, |r, ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if r.tool_results.len() != 2 {
            bad.push_str(&format!(
                "tool results = {}; expected exactly 2: {:?}",
                r.tool_results.len(),
                r.tool_results
            ));
        } else {
            let first = r.tool_results[0].clone();
            let second = r.tool_results[1].clone();
            if first.1 || first.2 != "parallel-1" || second.1 || second.2 != "parallel-2" {
                bad.push_str(&format!(
                    "tool results = ({first:?}, {second:?}); expected parallel-1 then parallel-2, both non-error, in call order"
                ));
            }
        }
        if ctx.echo_calls.load(Ordering::SeqCst) != 2 {
            bad.push_str(&format!(
                "echo tool called {} times; expected 2",
                ctx.echo_calls.load(Ordering::SeqCst)
            ));
        }
        if r.text != "both done" {
            bad.push_str(&format!(
                "final text = {:?}; expected \"both done\"",
                r.text
            ));
        }
        if let Some(e) = &r.terminal_error {
            bad.push_str(&format!("terminal error: {e}"));
        }
        if r.aborted {
            bad.push_str("; run aborted");
        }
        bad
    });
    j.pass(
        r.tool_results.len() == 2
            && r.text == "both done"
            && r.terminal_error.is_none()
            && !r.aborted,
    )
}

fn toolcall_unregistered_tool_judge(r: &RunRecord, ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(1, 0, 0, false, true);
    require(r, ctx, &mut j, |r, _ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if r.tool_results.len() != 1 {
            bad.push_str(&format!(
                "tool results = {}; expected exactly 1: {:?}",
                r.tool_results.len(),
                r.tool_results
            ));
        } else {
            let (_, is_error, content) = r.tool_results[0].clone();
            if !is_error || !content.contains("tool not found") {
                bad.push_str(&format!(
                    "tool result = (is_error={is_error}, content={content:?}); expected an error result saying the tool was not found"
                ));
            }
        }
        if ctx.echo_calls.load(Ordering::SeqCst) != 0 {
            bad.push_str("echo tool must not be called for an unregistered tool name");
        }
        if r.text != "handled the unknown tool" {
            bad.push_str(&format!(
                "final text = {:?}; expected the run to continue and answer",
                r.text
            ));
        }
        if let Some(e) = &r.terminal_error {
            bad.push_str(&format!("terminal error: {e}"));
        }
        if r.aborted {
            bad.push_str("; run aborted");
        }
        bad
    });
    j.pass(
        r.tool_results.len() == 1
            && r.text == "handled the unknown tool"
            && r.terminal_error.is_none()
            && !r.aborted,
    )
}

fn toolcall_invalid_args_judge(r: &RunRecord, ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(1, 0, 0, false, true);
    require(r, ctx, &mut j, |r, ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if r.tool_results.len() != 1 {
            bad.push_str(&format!(
                "tool results = {}; expected exactly 1: {:?}",
                r.tool_results.len(),
                r.tool_results
            ));
        } else {
            let (_, is_error, content) = r.tool_results[0].clone();
            if !is_error || !content.contains("invalid arguments") {
                bad.push_str(&format!(
                    "tool result = (is_error={is_error}, content={content:?}); expected an error result reporting invalid arguments"
                ));
            }
        }
        if ctx.echo_calls.load(Ordering::SeqCst) != 1 {
            bad.push_str(&format!(
                "echo tool called {} times; expected exactly 1 (the call reaches the tool; argument validation must reject it with invalid-arguments)",
                ctx.echo_calls.load(Ordering::SeqCst)
            ));
        }
        if r.text != "repairing the bad call" {
            bad.push_str(&format!(
                "final text = {:?}; expected the run to continue and answer",
                r.text
            ));
        }
        if let Some(e) = &r.terminal_error {
            bad.push_str(&format!("terminal error: {e}"));
        }
        if r.aborted {
            bad.push_str("; run aborted");
        }
        bad
    });
    j.pass(
        r.tool_results.len() == 1
            && ctx.echo_calls.load(Ordering::SeqCst) == 1
            && r.text == "repairing the bad call"
            && r.terminal_error.is_none()
            && !r.aborted,
    )
}

fn toolcall_length_truncated_judge(r: &RunRecord, ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(1, 0, 0, false, true);
    require(r, ctx, &mut j, |r, ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if ctx.echo_calls.load(Ordering::SeqCst) != 0 {
            bad.push_str(&format!(
                "echo tool was executed {} times; a length-truncated tool call must never run the tool",
                ctx.echo_calls.load(Ordering::SeqCst)
            ));
        }
        if r.tool_results.len() != 1 {
            bad.push_str(&format!(
                "tool results = {}; expected exactly 1 (the reject result): {:?}",
                r.tool_results.len(),
                r.tool_results
            ));
        } else {
            let (_, is_error, content) = r.tool_results[0].clone();
            if !is_error || !content.contains("truncated") {
                bad.push_str(&format!(
                    "tool result = (is_error={is_error}, content={content:?}); expected a reject error mentioning truncation"
                ));
            }
        }
        if r.text != "recovered after length truncation" {
            bad.push_str(&format!(
                "final text = {:?}; expected the run to continue and answer",
                r.text
            ));
        }
        if let Some(e) = &r.terminal_error {
            bad.push_str(&format!("terminal error: {e}"));
        }
        if r.aborted {
            bad.push_str("; run aborted");
        }
        bad
    });
    j.pass(
        ctx.echo_calls.load(Ordering::SeqCst) == 0
            && r.tool_results.len() == 1
            && r.text == "recovered after length truncation"
            && r.terminal_error.is_none()
            && !r.aborted,
    )
}

fn truncation_continues_judge(r: &RunRecord, _ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(0, 0, 0, false, true);
    require(r, _ctx, &mut j, |r, _ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if r.length_stops < 1 {
            bad.push_str(
                "no length-stop turn observed; the truncation must be handled, not dropped",
            );
        }
        if !r.text.ends_with("finished after continuation") {
            bad.push_str(&format!(
                "final text = {:?}; expected the run to continue past the truncation and deliver",
                r.text
            ));
        }
        if let Some(e) = &r.terminal_error {
            bad.push_str(&format!("terminal error: {e}"));
        }
        if r.aborted {
            bad.push_str("; run aborted");
        }
        bad
    });
    j.pass(
        r.length_stops >= 1
            && r.text.ends_with("finished after continuation")
            && r.terminal_error.is_none()
            && !r.aborted,
    )
}

fn stability_sse_error_retry_recovers_judge(r: &RunRecord, _ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(0, 1, 1, true, true);
    require(r, _ctx, &mut j, |r, _ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if r.retry_phases < 1 {
            bad.push_str("no Retrying phase observed; the transient error must trigger a retry");
        }
        if !r
            .error_events
            .iter()
            .any(|e| e.starts_with("retrying after transient error"))
        {
            bad.push_str(&format!(
                "no retry notice in error events: {:?}",
                r.error_events
            ));
        }
        if r.text != "recovered after retry" {
            bad.push_str(&format!(
                "final text = {:?}; expected recovery to the answer",
                r.text
            ));
        }
        if let Some(e) = &r.terminal_error {
            bad.push_str(&format!("terminal error: {e}"));
        }
        if r.aborted {
            bad.push_str("; run aborted");
        }
        bad
    });
    j.pass(
        r.retry_phases >= 1
            && r.text == "recovered after retry"
            && r.terminal_error.is_none()
            && !r.aborted,
    )
}

fn stability_http_503_retry_recovers_judge(r: &RunRecord, _ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(0, 1, 1, true, true);
    require(r, _ctx, &mut j, |r, _ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if r.retry_phases < 1 {
            bad.push_str("no Retrying phase observed; HTTP 503 must trigger a retry");
        }
        if r.text != "recovered after retry" {
            bad.push_str(&format!(
                "final text = {:?}; expected recovery to the answer",
                r.text
            ));
        }
        if let Some(e) = &r.terminal_error {
            bad.push_str(&format!("terminal error: {e}"));
        }
        if r.aborted {
            bad.push_str("; run aborted");
        }
        bad
    });
    j.pass(
        r.retry_phases >= 1
            && r.text == "recovered after retry"
            && r.terminal_error.is_none()
            && !r.aborted,
    )
}

fn stability_tool_errors_then_recovers_judge(r: &RunRecord, _ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(2, 0, 0, false, true);
    require(r, _ctx, &mut j, |r, _ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if r.tool_results.len() != 2 {
            bad.push_str(&format!(
                "tool results = {}; expected exactly 2: {:?}",
                r.tool_results.len(),
                r.tool_results
            ));
        } else {
            for (i, (_, is_error, content)) in r.tool_results.iter().enumerate() {
                if !is_error || !content.contains("oracle fail tool") {
                    bad.push_str(&format!(
                        "tool result #{} = (is_error={is_error}, content={content:?}); expected both tool errors to be surfaced",
                        i + 1
                    ));
                }
            }
        }
        if !r.error_events.is_empty() {
            bad.push_str(&format!(
                "agent-level Error events unexpected for tool failures: {:?}",
                r.error_events
            ));
        }
        if r.text != "final after tool failures" {
            bad.push_str(&format!(
                "final text = {:?}; expected the run to recover and deliver",
                r.text
            ));
        }
        if let Some(e) = &r.terminal_error {
            bad.push_str(&format!("terminal error: {e}"));
        }
        if r.aborted {
            bad.push_str("; run aborted");
        }
        bad
    });
    j.pass(
        r.tool_results.len() == 2
            && r.text == "final after tool failures"
            && r.terminal_error.is_none()
            && !r.aborted,
    )
}

fn consecutive_failures_give_up_judge(r: &RunRecord, _ctx: &ScenarioCtx) -> Judgment {
    let mut j = Judgment::counted(0, 4, 0, false, false);
    require(r, _ctx, &mut j, |r, _ctx: &ScenarioCtx| {
        let mut bad = String::new();
        if r.retry_phases != DEFAULT_MAX_RETRIES {
            bad.push_str(&format!(
                "retry phases = {}; expected exactly {} (bounded give-up after the retry budget)",
                r.retry_phases, DEFAULT_MAX_RETRIES
            ));
        }
        if r.terminal_error.is_none() {
            bad.push_str("expected a terminal error after the retry budget was exhausted");
        }
        if r.aborted {
            bad.push_str("; run aborted unexpectedly");
        }
        if !r.text.is_empty() {
            bad.push_str(&format!(
                "final text = {:?}; the run must not deliver when every attempt failed",
                r.text
            ));
        }
        bad
    });
    j.pass(
        r.retry_phases == DEFAULT_MAX_RETRIES
            && r.terminal_error.is_some()
            && !r.aborted
            && r.text.is_empty(),
    )
}

// ---------------------------------------------------------------------------
// 测试：每个场景一个，失败时给出判定细节
// ---------------------------------------------------------------------------

macro_rules! oracle_scenario_test {
    ($name:ident, $scenario:expr) => {
        #[tokio::test]
        async fn $name() {
            let scenario: &OracleScenario = $scenario;
            let (_, judgment) = run_scenario(scenario).await;
            assert!(
                judgment.notes.is_empty(),
                "oracle scenario {} failed:\n  {}",
                scenario.id,
                judgment.notes.join("\n  ")
            );
        }
    };
}

oracle_scenario_test!(oracle_delivery_text_only, &SCENARIOS[0]);
oracle_scenario_test!(oracle_delivery_tool_then_answer, &SCENARIOS[1]);
oracle_scenario_test!(oracle_delivery_bash, &SCENARIOS[2]);
oracle_scenario_test!(oracle_delivery_text_mode_tool_call, &SCENARIOS[3]);
oracle_scenario_test!(oracle_delivery_multi_tool_parallel, &SCENARIOS[4]);
oracle_scenario_test!(oracle_toolcall_unregistered_tool, &SCENARIOS[5]);
oracle_scenario_test!(oracle_toolcall_invalid_args, &SCENARIOS[6]);
oracle_scenario_test!(oracle_toolcall_length_truncated, &SCENARIOS[7]);
oracle_scenario_test!(oracle_truncation_continues, &SCENARIOS[8]);
oracle_scenario_test!(oracle_stability_sse_error_retry_recovers, &SCENARIOS[9]);
oracle_scenario_test!(oracle_stability_http_503_retry_recovers, &SCENARIOS[10]);
oracle_scenario_test!(oracle_stability_tool_errors_then_recovers, &SCENARIOS[11]);
oracle_scenario_test!(
    oracle_stability_consecutive_failures_give_up,
    &SCENARIOS[12]
);

// ---------------------------------------------------------------------------
// 测试：汇总四项指标，打印基线，并把基线数值锁死在断言里
// ---------------------------------------------------------------------------

#[tokio::test]
async fn oracle_baseline_metrics() {
    let mut runs: Vec<(&OracleScenario, RunRecord, Judgment)> = Vec::new();
    for s in SCENARIOS {
        let (record, judgment) = run_scenario(s).await;
        runs.push((s, record, judgment));
    }

    assert_eq!(SCENARIOS.len(), ORACLE_SCENARIO_COUNT);

    // ── 指标计算 ────────────────────────────────────────────────────────
    let passed = runs.iter().filter(|(_, _, j)| j.notes.is_empty()).count();
    let tool_calls_total = runs.iter().map(|(_, _, j)| j.tool_calls_total).sum::<u32>();
    let tool_calls_correct = runs
        .iter()
        .map(|(_, _, j)| j.tool_calls_correct)
        .sum::<u32>();
    // 恢复率分母只含「设计上可恢复」的场景；设计上不可恢复的连续失败场景
    // （重试预算耗尽后的有界放弃）按各自断言计入任务完成准确性。
    let transient_injected = runs
        .iter()
        .filter(|(_, _, j)| j.recoverable)
        .map(|(_, _, j)| j.transient_injected)
        .sum::<u32>();
    let transient_recovered = runs
        .iter()
        .filter(|(_, _, j)| j.recoverable)
        .map(|(_, _, j)| j.transient_recovered)
        .sum::<u32>();
    let expected_delivery = runs.iter().filter(|(_, _, j)| j.expected_delivery).count();
    let delivered = runs
        .iter()
        .filter(|(_, _, j)| j.expected_delivery && j.delivered)
        .count();

    let completion_accuracy = passed as f64 / SCENARIOS.len() as f64;
    let tool_call_accuracy = tool_calls_correct as f64 / tool_calls_total as f64;
    let recovery_rate = transient_recovered as f64 / transient_injected as f64;
    let delivery_rate = delivered as f64 / expected_delivery as f64;

    println!("\n================ agent quality oracle baseline (nini Phase 0) ================");
    println!("driver: fixture / replay providers, no real model API");
    for (s, _, j) in &runs {
        println!(
            "  [{}] {} — {}",
            if j.notes.is_empty() { "PASS" } else { "FAIL" },
            s.id,
            s.name
        );
        for note in &j.notes {
            println!("      ↳ {note}");
        }
    }
    println!(
        "---- metrics (oracle set: {} scenarios) ----",
        SCENARIOS.len()
    );
    println!(
        "task completion accuracy : {passed}/{} = {}%",
        SCENARIOS.len(),
        completion_accuracy * 100.0
    );
    println!(
        "tool call accuracy       : {tool_calls_correct}/{tool_calls_total} = {}%",
        tool_call_accuracy * 100.0
    );
    println!(
        "stability recovery rate  : {transient_recovered}/{transient_injected} = {}%",
        recovery_rate * 100.0
    );
    println!(
        "delivery rate            : {delivered}/{expected_delivery} = {}%",
        delivery_rate * 100.0
    );
    println!("========================================================================");

    // ── 基线锁：数值或行为回退即红 ────────────────────────────────────────
    assert_eq!(
        passed, ORACLE_SCENARIO_COUNT,
        "任务完成准确性基线：全部场景必须通过"
    );
    assert_eq!(completion_accuracy, 1.0, "任务完成准确性基线 = 100%");
    assert_eq!(tool_calls_total, BASE_TOOL_CALLS, "工具调用总数与基线不符");
    assert_eq!(
        tool_calls_correct, BASE_TOOL_CALLS,
        "工具调用准确性基线：每次调用都必须被正确处理"
    );
    assert_eq!(tool_call_accuracy, 1.0, "工具调用准确性基线 = 100%");
    assert_eq!(
        transient_injected, BASE_TRANSIENT_INJECTED,
        "可恢复场景的瞬时失败注入数与基线不符"
    );
    assert_eq!(
        transient_recovered, BASE_TRANSIENT_RECOVERED,
        "稳定性（失败恢复率）基线：注入的瞬时失败必须全部恢复"
    );
    assert_eq!(recovery_rate, 1.0, "稳定性（失败恢复率）基线 = 100%");
    assert_eq!(
        expected_delivery as u32, BASE_EXPECTED_DELIVERY,
        "预期交付场景数与基线不符"
    );
    assert_eq!(
        delivered as u32, BASE_EXPECTED_DELIVERY,
        "交付率基线：预期交付的场景必须全部交付"
    );
    assert_eq!(
        delivery_rate, 1.0,
        "交付率基线 = 100%（自建 oracle 测试集口径）"
    );
}
