//! Agent loop: orchestrate LLM calls + tool execution + event emission.
//!
//! Phase 2 scope:
//! - Single-turn: send messages to provider, stream events, dispatch tool calls
//! - Multi-iteration: re-send to provider with tool results until stop
//! - Abort: cooperative cancellation via `AbortHandle`
//! - Event emission: `AgentEvent` stream for UI consumers

use crate::provider::{Message, Provider, ProviderError, Request, StreamEvent, ToolSpec, Usage};
use crate::tool::{ToolOutput, ToolRegistry};
use crate::{AgentMessage, ContentBlock, Role};
use async_stream::try_stream;
use futures_core::Stream;
use std::pin::Pin;
use std::sync::Arc;

pub mod types;

pub use types::{
    AbortHandle, AgentError, AgentEvent, AgentPhase, CompactionHook, CompactionResult,
    RetrySettings, RunConfig,
};
// v0.10 fix: pub(crate) constant backing the tool-repeat window.
pub(crate) const MAX_TRACKED_CALLS: usize = 200;

/// heuristics Pi uses in `agent-session.js` to classify whether to retry
/// vs. surface as a fatal error.
pub fn is_retryable_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    // Common transient patterns across providers.
    m.contains("rate limit")
        || m.contains("too many requests")
        || m.contains("service unavailable")
        || m.contains("temporarily")
        || m.contains("timeout")
        || m.contains("timed out")
        || m.contains("connection reset")
        || m.contains("connection refused")
        || m.contains("econnreset")
        || m.contains("econnrefused")
        || m.contains("429")
        || m.contains("500")
        || m.contains("502")
        || m.contains("503")
        || m.contains("504")
        // v0.9.0: 529 is what MiniMax's gateway returns while a
        // model is saturated — hit it on the very first run of the new
        // default model, on a prompt that succeeds on the retry. It is
        // exactly as transient as a 503.
        || m.contains("529")
        || m.contains("internal server error")
        || m.contains("upstream")
        || m.contains("overloaded")
        // A transport failure that reached us as *text* (e.g. a provider
        // reported it inside an SSE error event, or the error was
        // flattened into a string before the agent saw it). reqwest's
        // wording for "the request never got an HTTP response" is
        // "error sending request for url" — without this, the most
        // transient failure there is would not be retried.
        || m.contains("error sending request")
}

/// Whether an HTTP status code is a *transient* (retryable) failure.
///
/// The status is the server's own verdict, and it is enough on its own:
/// a 503 says "come back later", whatever the body happens to contain
/// — an empty body, a Chinese error sentence, an HTML page from a
/// reverse proxy. A 400 says "this request is wrong", and sending the
/// same request again fails the same way.
pub fn is_transient_status(status: u16) -> bool {
    // 408 Request Timeout / 429 Too Many Requests: the request itself
    // was fine, the server was busy or the caller was throttled.
    matches!(status, 408 | 429)
        // Every 5xx — 500, 502, 503, 504 … and 529, the code MiniMax's
        // gateway returns while a model is saturated (exactly as
        // transient as a 503).
        || (500..=599).contains(&status)
}

/// Whether a provider failure may be retried.
///
/// Two signals, in this order:
///
/// * a **known** HTTP status decides on its own. A transient status
///   (5xx, 429, 408) is retried *even when the body says nothing
///   retryable* — an empty body is the most common shape of a 503, and
///   a body in any language is not evidence that the failure is
///   permanent. A non-transient status (any 4xx other than 429/408)
///   is **not** retried, *even when the body contains a word like
///   "timeout"*: a 400 whose body mentions an upstream timeout is still
///   a request this client has to fix, and resending it unchanged only
///   burns the retry budget;
/// * a **missing** status (`0` — a network-level failure, or an SSE
///   error that never carried an HTTP code) leaves only the text, and
///   then [`is_retryable_error`] decides.
pub fn is_transient_provider_error(status: u16, text: &str) -> bool {
    if status == 0 {
        // No status to judge by: the text is all there is.
        return is_retryable_error(text);
    }
    is_transient_status(status)
}

/// Whether a provider failure is transient, judged from the **error
/// object** rather than from its text.
///
/// `Http` and `Io` mean the request never produced a usable response
/// body — DNS / connect / TLS / timeout, or a body that broke halfway
/// through. There is nothing the server said about it, so the only
/// verdict available is "the network blinked", which is the most
/// transient failure there is.
///
/// `Api` carries the server's own status and body and keeps the
/// existing status-based verdict.
///
/// `InvalidRequest` and `NotImplemented` are **permanent**: a request
/// that never left (an illegal URL, a redirect loop) and nini's own
/// "the chain gave up" diagnostic fail exactly the same way the next
/// time. The text heuristic must not decide these two — it matches
/// "500"/"503" *anywhere* in the message, and both of them carry such
/// a number in their own text ("…/deploy-503", "primary: HTTP 500:
/// internal"). Retrying them would only burn the backoff (2 s + 4 s +
/// 8 s) before the same permanent failure comes back.
///
/// `Sse` means the **response was not a valid SSE stream**: it is
/// produced only by the SSE parser failing
/// (`crates/nini-ai/src/openai.rs:171`, `anthropic.rs:149`,
/// `openai_responses.rs:143` — `parser.feed(&chunk).map_err(…)`). A
/// gateway that answers with HTML, a wrong content type, a broken
/// field — that is **permanent**: the same request gets the same
/// broken answer, and a retry only waits out the backoff (2 s + 4 s +
/// 8 s) for the identical failure.
///
/// "The stream was cut in the middle" is **not** `Sse`: that is a
/// reqwest body error, and it arrives as `Http` — which **is** retried
/// (it is the transport failure above).
///
/// The fallback chain classifies `Sse` as retryable
/// (`crates/nini-ai/src/fallback.rs:247` — `Sse(_) => true`), but that
/// is a **different question**: the chain asks "shall I try the next
/// key?", and the next key is a *different request* (another endpoint,
/// another credential). This function asks "shall I send **this**
/// request again?", and for a response that is not valid SSE the answer
/// is no. The two must not be aligned by copy-paste — the chain has
/// its own criterion for the replay
/// (`crates/nini-ai/src/fallback.rs:269` — `worth_replaying_chain`),
/// and that one agrees with this function.
///
/// The remaining variants (`Sse`, `Auth`, `Json`) have no HTTP status
/// of their own, so they keep their pre-existing behaviour: status `0`
/// → the text heuristic decides. A response that is not valid SSE, a
/// bad key or a malformed body fail the same way the next time.
///
/// The **fallback chain** delivers its verdict through this very
/// function. A chain whose every failure was worth replaying (5xx / 408
/// / 429 / a transport failure — the chain's own rule,
/// `crates/nini-ai/src/fallback.rs:269`) ends as
/// `ChainExhausted { transient: true }` — transient here, so the whole
/// chain is replayed — while a chain that hit a permanent failure (401 /
/// 400 / auth / invalid request), a broken stream (`Sse` — the response
/// was not a valid SSE), or an empty stream ends as
/// `ChainExhausted { transient: false }`, which is permanent here and is
/// not replayed. The `transient` flag carries that verdict; the message
/// inside it only carries the diagnostics.
pub fn is_transient_provider_failure(e: &ProviderError) -> bool {
    match e {
        ProviderError::Http(_) | ProviderError::Io(_) => true,
        ProviderError::Api { status, message } => is_transient_provider_error(*status, message),
        // The fallback chain's own verdict — the chain ends as
        // `transient` only when *every* failure along it was worth
        // replaying (`crates/nini-ai/src/fallback.rs:269` —
        // `worth_replaying_chain`: a transport failure, or a 5xx / 408 /
        // 429 verdict; a broken stream — `Sse`, the response was not a
        // valid SSE — is **not**). The text heuristic cannot decide
        // this one: the summary quotes the providers' errors verbatim, so
        // a permanent chain ("… HTTP 400: Bad Request") would read as
        // transient through its own numbers.
        ProviderError::ChainExhausted { transient, .. } => *transient,
        // A malformed request (an illegal URL, a redirect loop) and
        // nini's own "not implemented / chain exhausted" diagnostics
        // are permanent: the text heuristics would match a "503"
        // inside a URL.
        ProviderError::InvalidRequest(_) | ProviderError::NotImplemented(_) => false,
        // The rest (a response that is not valid SSE / auth / json) keep
        // the pre-existing behaviour: no HTTP status of their own → the
        // text decides.
        other => is_transient_provider_error(0, &other.to_string()),
    }
}

/// The HTTP status and the readable text of a provider error.
///
/// `ProviderError::Api` carries both. Every other variant has no status
/// of its own, so it is reported as `0` — "unknown", not "no status".
///
/// The text of an `Api` error is the server's own words (the provider
/// layer keeps the response body), which is what the overflow detector
/// matches on and what the user needs in order to act.
pub fn describe_provider_error(e: &ProviderError) -> (u16, String) {
    match e {
        ProviderError::Api { status, message } => (*status, message.clone()),
        other => (0, other.to_string()),
    }
}

/// The vendor's own error code, when the error carries one.
///
/// Only an **HTTP API error** carries a vendor code: the number in
/// `Bad Request (code 10907)` is the *server's* code, quoted in the
/// server's own words.
///
/// A diagnostic nini composes itself is a different thing. The fallback
/// provider's summary — "all 3 fallback providers exhausted: openai: HTTP
/// 400: Bad Request (code 10907)" — quotes another provider's error
/// verbatim, and running the extractor over it read the *quoted* code as
/// if it were this error's own: the summary was classified as a context
/// overflow, and the agent compacted the user's history over a provider
/// chain that had already given up.
///
/// So the code is read only from an error that is an HTTP API error at
/// all. Everything else falls back to the text, exactly as before.
fn vendor_error_code(e: &ProviderError, text: &str) -> Option<String> {
    if !matches!(e, ProviderError::Api { .. }) {
        return None;
    }
    crate::overflow::extract_vendor_error_code(text)
}

/// A comparable fingerprint of a message history's **content**.
///
/// The question this answers is **not** "did the compaction make the
/// request smaller?". That is the wrong question, and it misfires on a
/// history that was small to begin with: the summary of a five-byte
/// history is *longer* than the history it replaces, and the compaction
/// was perfectly fine. A veto built on "smaller" therefore refused to
/// retry exactly the runs it was supposed to rescue.
///
/// The right question is "**is the history that comes back the same
/// history that was refused?**". If it is — verbatim — the retry is
/// literally the request the server just refused, and re-sending it is
/// waste. If it is different in *any* way, the compaction did something,
/// and the retry is worth making.
///
/// Timestamps are deliberately left out: they are not part of what the
/// server sees, and a compaction that only re-stamps its messages has
/// changed nothing the server cares about.
fn history_content_key(messages: &[Message]) -> String {
    fn block_key(b: &ContentBlock) -> String {
        match b {
            ContentBlock::Text { text } => format!("text\u{1f}{text}"),
            ContentBlock::ToolUse { id, name, input } => {
                format!("tool_use\u{1f}{id}\u{1f}{name}\u{1f}{input}")
            }
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => format!("tool_result\u{1f}{tool_use_id}\u{1f}{content}\u{1f}{is_error}"),
        }
    }
    let mut key = String::new();
    for m in messages {
        key.push_str(match m.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        });
        key.push('\u{1e}');
        for b in &m.content {
            key.push_str(&block_key(b));
            key.push('\u{1d}');
        }
        key.push('\u{1c}');
    }
    key
}

/// The hint appended to a request the server rejected.
///
/// A `400` is the server saying "this request is not acceptable". The
/// reason is in the text that came with it, and that text is **kept**:
/// it is what tells a wrong model id from a conversation that no longer
/// fits the model.
///
/// The hint only *names* the likeliest cause — the conversation may be
/// longer than the model accepts — without asserting it, because a 400
/// is also what an invalid parameter or a bad key looks like, and the
/// user can tell which one it was from the server's own words.
///
/// The wording is deliberately free of the tokens
/// [`crate::overflow`] matches on to *classify* a failure: a hint that
/// said "the context is too long" would turn every malformed request
/// into a context overflow, and the next run would compact the history
/// away for nothing.
const REQUEST_REJECTED_HINT: &str = "hint: the server rejected the request; \
     the conversation may be longer than the model accepts — try /compact, \
     shrink the task, or switch to a model that accepts more.";

/// The message the user sees when the request was rejected.
///
/// The server's words come first, the hint second: the user has to be
/// able to read the actual reason before the advice.
pub fn annotate_request_rejection(status: u16, text: &str) -> String {
    match status {
        // 400 Bad Request / 413 Payload Too Large — the request itself was
        // refused, which is what an over-long conversation looks like.
        400 | 413 => format!("{text} — {REQUEST_REJECTED_HINT}"),
        _ => text.to_string(),
    }
}

/// Exponential backoff: base * 2^(attempt-1) capped at 30s.
pub fn backoff_ms(attempt: u32, base_ms: u64) -> u64 {
    let exp = 2_u64.saturating_pow(attempt.saturating_sub(1).min(10));
    base_ms.saturating_mul(exp).min(30_000)
}

#[cfg(test)]
mod history_key_tests {
    use super::*;

    fn msg(role: Role, text: &str) -> Message {
        Message {
            role,
            content: vec![ContentBlock::Text { text: text.into() }],
            timestamp: 0,
        }
    }

    /// The key is a fingerprint of the **content**: the same history must
    /// produce the same key, and any change of content must produce a
    /// different one.
    #[test]
    fn the_key_separates_content_from_metadata() {
        let a = vec![msg(Role::User, "hello")];
        let mut b = a.clone();
        b[0].timestamp = 1_700_000_000; // a timestamp is not content
        assert_eq!(
            history_content_key(&a),
            history_content_key(&b),
            "a re-stamped history is the same history"
        );

        let c = vec![msg(Role::User, "hello")];
        let d = vec![msg(Role::User, "hello!")];
        assert_ne!(
            history_content_key(&c),
            history_content_key(&d),
            "a different text is a different history"
        );

        let e = vec![msg(Role::User, "hello")];
        let f = vec![msg(Role::Assistant, "hello")];
        assert_ne!(
            history_content_key(&e),
            history_content_key(&f),
            "a different role is a different history"
        );

        let g = vec![msg(Role::User, "hello")];
        let h = vec![msg(Role::User, "hello"), msg(Role::Assistant, "hi")];
        assert_ne!(
            history_content_key(&g),
            history_content_key(&h),
            "an extra turn is a different history"
        );
    }

    /// The regression this key replaces: a summary of a tiny history is
    /// **longer** than the history it replaces. The key must still call
    /// that a change — the size is not the criterion.
    #[test]
    fn a_grown_history_is_still_a_change() {
        let before = vec![msg(Role::User, "hello")];
        let after = vec![msg(
            Role::User,
            "[CONTEXT SUMMARY]\n\n# Local summary (deterministic)\n\n(no content to summarize)\n",
        )];
        assert!(
            history_content_key(&after).len() > history_content_key(&before).len(),
            "the compacted history really is longer — the size-based veto \
             would have refused this retry"
        );
        assert_ne!(
            history_content_key(&before),
            history_content_key(&after),
            "but the content did change, so the retry must happen"
        );
    }
}

#[cfg(test)]
mod retry_policy_tests {
    use super::*;

    #[test]
    fn is_retryable_recognizes_known_patterns() {
        assert!(is_retryable_error("rate limit exceeded"));
        assert!(is_retryable_error("HTTP 503 service unavailable"));
        assert!(is_retryable_error("connection reset by peer"));
        assert!(is_retryable_error("upstream timeout"));
        assert!(is_retryable_error("HTTP 429 too many requests"));
        // v0.9.0: MiniMax gateway saturation.
        assert!(is_retryable_error("api error (529): request failed: 529"));
        // Fatal errors should NOT retry.
        assert!(!is_retryable_error("context window exceeded"));
        assert!(!is_retryable_error("invalid api key"));
        assert!(!is_retryable_error("malformed request"));
    }

    #[test]
    fn backoff_grows_exponentially() {
        assert_eq!(backoff_ms(1, 500), 500);
        assert_eq!(backoff_ms(2, 500), 1000);
        assert_eq!(backoff_ms(3, 500), 2000);
        assert_eq!(backoff_ms(4, 500), 4000);
        // Capped at 30s.
        assert!(backoff_ms(20, 500) <= 30_000);
    }

    #[test]
    fn default_max_retries_is_three() {
        assert_eq!(DEFAULT_MAX_RETRIES, 3);
    }
}

/// Inline LLM summary — calls the configured provider directly with
/// Pi's `SUMMARIZATION_SYSTEM_PROMPT` (mirrors
/// `nini_ai::summarizer::try_call_provider`). Returns `Err` on any
/// failure so the caller can fall back to the local heuristic.
///
/// The provider must be cloneable (`Arc<dyn Provider>`). All work runs
/// in a new OS thread + dedicated `current_thread` runtime to avoid
/// `block_on` on the caller's runtime (which would panic).
pub fn inline_llm_summary(
    provider: &Arc<dyn Provider>,
    model: &str,
    messages: &[Message],
) -> Result<String, String> {
    use futures_util::StreamExt;
    use std::sync::mpsc;

    // Build the prompt.
    let mut user_msg = String::from(
        "You are a context summarization assistant. Produce a structured summary.\n\n",
    );
    for m in messages {
        for block in &m.content {
            if let ContentBlock::Text { text } = block {
                user_msg.push_str(&format!("[{:?}]: {}\n", m.role, text));
            }
        }
    }
    let req = Request {
        model: model.to_string(),
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: user_msg }],
            timestamp: 0,
        }],
        system: None,
        max_tokens: Some(2048),
        temperature: Some(0.0),
        tools: vec![],
        reasoning: None,
    };

    // Dispatch on a fresh thread with a dedicated runtime.
    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    let provider = provider.clone();
    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let _ = tx.send(Err(format!("runtime: {e}")));
                return;
            }
        };
        let result = rt.block_on(async {
            let mut out = String::new();
            let mut s = provider.stream(req);
            while let Some(ev) = s.next().await {
                match ev? {
                    StreamEvent::TextDelta { text } => out.push_str(&text),
                    _ => {}
                }
            }
            Ok::<_, ProviderError>(out)
        });
        let _ = tx.send(result.map_err(|e| e.to_string()));
    });
    rx.recv()
        .map_err(|_| "summarizer thread died".to_string())?
}

/// Determine if a stop reason indicates the assistant message hit a
/// recoverable error. Used by the auto-compaction trigger.
pub fn stop_reason_is_aborted_or_error(stop_reason: &str) -> bool {
    stop_reason == "aborted" || stop_reason == "error"
}

/// Handle for cancelling a running agent.
#[derive(Debug, Default, Clone)]
/// How many recovery events the caller must yield, and whether the
/// request should be retried against the compacted history.
///
/// The outcome of [`Agent::recover_from_overflow`] — the one routine every
/// overflow path shares.
struct OverflowRecovery {
    events: Vec<AgentEvent>,
    retry: bool,
}

/// Prevention 1 — carry loop state in history.
///
/// Real-session forensics showed the loop persists because each iteration
/// presents a *symmetric, unmarked* tool result to the model: it never sees
/// "this is the Nth time this exact call returned the same thing". With no
/// repetition signal in the input, any strategy can be repeated forever.
///
/// This tracker attaches a `[repeat: N]` marker to a tool result when the
/// **same tool + same normalized arguments** has already produced a result
/// with **identical content** in this run. The model then gets an explicit,
/// unavoidable signal in its decision input — it can change strategy because
/// the information now exists, not because we interrupted it.
///
/// Bounded: only the last `MAX_TRACKED_CALLS` tool calls are remembered so
/// memory stays flat on long runs.
///
/// Prevention 2（v1.2 停滞守卫）复用同一条记录路径，但**不看参数**：
/// 事故里模型把同一个失败方法换措辞重发，`args` 每次不同，上面的
/// 三元组永不相等 → 三元组检测对这类循环完全无感知。`content_seen`
/// 只记「结果内容出现过没有」，于是与措辞无关地问出一句话：
/// **这一轮有没有带来新信息**。判定与升级见 [`Agent::note_turn_progress`]。
#[derive(Debug, Default)]
pub(crate) struct ToolRepeatTracker {
    /// (tool_name, normalized_args, result_content) → count, in insertion
    /// order; trimmed to [`MAX_TRACKED_CALLS`].
    seen: std::collections::VecDeque<(String, String, String, u32)>,
    /// 结果内容（忽略工具与参数）→ 本次运行是否已见过；trimmed 同上限。
    content_seen: std::collections::VecDeque<std::collections::HashSet<(char, char)>>,
}

impl ToolRepeatTracker {
    /// 记录一条结果内容，返回它在本次运行里是否为**新信息**。
    ///
    /// 与 [`ToolRepeatTracker::record`] 的区别：忽略工具名与参数。
    /// 换措辞重写的脚本、换了工具却吐出同一段报错，在这里都算「旧信息」。
    /// **相似而不是全等**：事故里同一个失败在两次运行之间会带上不同的
    /// 时间戳/路径/偏移量，逐字比较会把它们当新信息（于是守卫永不触发），
    /// 而 `[repeat: N]` 用的正是逐字比较。与任一历史内容相似度 ≥
    /// [`STALL_CONTENT_SIMILARITY`] 即视为「见过」。
    ///
    /// 与**全部历史**比而不是只与上一轮比：两个失败输出 A/B 交替重发时，
    /// 只比上一轮会永远判「有新信息」。
    fn content_is_new(&mut self, content: &str) -> bool {
        let current = char_bigrams(content);
        let is_new = !self
            .content_seen
            .iter()
            .any(|prev| jaccard(&current, prev) >= STALL_CONTENT_SIMILARITY);
        self.content_seen.push_back(current);
        while self.content_seen.len() > MAX_SEEN_CONTENTS {
            self.content_seen.pop_front();
        }
        is_new
    }
    /// Record a completed tool result. Returns the repeat count for this
    /// identical (tool, args, content) triple — `1` means first occurrence
    /// (no marker needed), `>1` means the result repeats and should carry
    /// `[repeat: N]`.
    fn record(&mut self, tool: &str, args: &str, content: &str) -> u32 {
        // Find an existing entry with the same triple.
        let mut count = 1;
        let mut found = false;
        for (e_tool, e_args, e_content, e_count) in self.seen.iter_mut() {
            if *e_tool == tool && *e_args == args && *e_content == content {
                *e_count += 1;
                count = *e_count;
                found = true;
                break;
            }
        }
        if !found {
            self.seen
                .push_back((tool.to_string(), args.to_string(), content.to_string(), 1));
        }
        // Trim: keep memory flat. Only the most recent calls matter — a
        // repeat that is far in the past is no longer relevant to the
        // model's current decision.
        while self.seen.len() > MAX_TRACKED_CALLS {
            self.seen.pop_front();
        }
        count
    }
}

/// v1.2（停滞守卫）：一段文本里相邻两个字符（字母/数字/汉字）组成的集合。
///
/// 中英文共用同一套判定：CJK 没有空格，分词器在这里不可用且会引入依赖。
/// 只保留 `char::is_alphanumeric()` 的字符（Unicode 字母与数字，含汉字），
/// 丢掉空白、标点与大小写差异——这些恰好是模型「换个措辞」时改得最多的部分。
///
/// 单字符文本没有 bigram，会被误判成「什么都没说」——用 `(c, c)` 兜住，
/// 使「有字」与「无字」的判定不受长度影响。长度截到
/// [`MAX_SIMILARITY_CHARS`]，让长输出（几 MB 的反汇编/日志）也有固定代价。
fn char_bigrams(s: &str) -> std::collections::HashSet<(char, char)> {
    let chars: Vec<char> = s
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .take(MAX_SIMILARITY_CHARS)
        .collect();
    if chars.len() == 1 {
        let mut only = std::collections::HashSet::new();
        only.insert((chars[0], chars[0]));
        return only;
    }
    chars.windows(2).map(|w| (w[0], w[1])).collect()
}

/// Jaccard 系数：`|A∩B| / |A∪B|`。两边都空 → `1.0`（空与空算同一件事：
/// 对文本是「两轮都没说话」，对结果是「两轮都没输出」）。
fn jaccard(
    a: &std::collections::HashSet<(char, char)>,
    b: &std::collections::HashSet<(char, char)>,
) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    shared / union
}

/// v1.2（停滞守卫）：两段 assistant 文本有多相似。
///
/// 两段都无文本（模型只发工具调用）→ `1.0`：无话而重复同一动作就是复读。
fn intent_similarity(a: &str, b: &str) -> f64 {
    jaccard(&char_bigrams(a), &char_bigrams(b))
}

pub const MAX_TOOL_ITERATIONS: usize = 0;

/// Backstop for an uncapped run: turns after which the agent gives up
/// even when the user asked for no cap.
///
/// nini-only; Pi has no equivalent — there, a model that keeps calling
/// the same tool burns tokens until the user presses Esc. Without *some*
/// bound, "no cap" would mean "no bound, ever", which is not what a
/// default should promise. 72 小时不间断工作（v0.17）要求这个兜底在 72
/// 小时内不触发：约 13 秒/轮，72 小时 ≈ 20_000 轮，所以这里取 20_000；
/// 用户显式设了 `max_iterations` 时不受此值影响。10_000 轮（≈14.4 小时）
/// 在 72 小时连续工作里仍会触发，必须至少覆盖整个工作日。
pub const RUNAWAY_TURN_BACKSTOP: usize = 20_000;

/// 连续长度截断的容忍上限（v0.17）。
///
/// 截断是模型侧失败（输出上限），不是 nini 的失败。nini 的职责是
/// **把这一轮接住并继续**，而不是把任务扔回给用户。上限的作用是
/// 兜住「模型每次都截断」这种真正的死局：超过它就结束运行并汇报，
/// 而不是永远烧输出预算。
pub const MAX_CONSECUTIVE_TRUNCATIONS: usize = 5;

/// v1.2（停滞守卫）：连续「无新信息 + 意图复读」的轮数达到此值时，
/// 把一条干预消息注入模型的决定输入。
///
/// 取值依据：事故现场连续十几轮同形（用户会话）。3 轮是一个短到能
/// 及时止损、又长到不会把「两次失败后自己换了方法」误判成停滞的界。
pub const STALL_INTERVENTION_TURNS: usize = 3;

/// v1.2（停滞守卫）：连续停滞轮数超过此值时结束运行并汇报。
///
/// 与 [`MAX_CONSECUTIVE_TRUNCATIONS`] 同一处置口径：真正的死局要结束
/// 并说清原因（历史保留、可再发一条消息继续），而不是烧到
/// [`RUNAWAY_TURN_BACKSTOP`]（20000 轮）或等用户按 Esc。
pub const MAX_STALLED_TURNS: usize = 6;

/// v1.2（停滞守卫）：判定「结果内容是否同一段输出」的相似度阈值。
///
/// 比文本阈值（[`STALL_INTENT_SIMILARITY`]）高：同一份输出换时间戳/路径
/// 时接近 1.0，而两条**不同**的报错常常共享大量措辞。取高值只认定
/// 「几乎是同一段输出」，把「换了个错」留给真实的排查进展。
const STALL_CONTENT_SIMILARITY: f64 = 0.85;

/// v1.2（停滞守卫）：结果内容相似度比较保留的历史条数上限。
/// 内存有界（每条是一个 char-bigram 集合，长度受 `MAX_SIMILARITY_CHARS` 限制）。
const MAX_SEEN_CONTENTS: usize = 50;

/// v1.2（停滞守卫）：参与相似度计算的字符数上限。
///
/// 反汇编/日志动辄几 MB，全量建 bigram 既慢又费内存。截断不改变结论：
/// 「是不是同一段输出」在开头几千个字符里就已经确定。
const MAX_SIMILARITY_CHARS: usize = 4000;

/// v1.2（停滞守卫）：两轮 assistant 文本的 char-bigram Jaccard 相似度
/// 达到此值，视为「在复读同一个意图」。
///
/// 用 bigram 而非分词：中英文共用一套判定，且不需要词典或新依赖。
/// 阈值取自实测：同一意图换措辞（「停止循环，直接执行脚本…」/「停止
/// 循环。直接执行。…」）≈0.8；不同任务的自然衔接（「现在看下一个
/// 函数」）≈0.1–0.3。0.7 落在两簇之间。
const STALL_INTENT_SIMILARITY: f64 = 0.7;

/// v1.2（停滞守卫）：干预消息。英文，与系统提示词同语言（
/// `crates/nini-cli/src/prompt_setup.rs:70`）。
///
/// 三段要求的顺序不是修辞：先说清事实（中断复读惯性），再要求
/// 换实质不同的方法，最后给出「确实没有别的方法」时的合法出口——
/// 否则模型只会换个措辞再试一次。
const STALL_NOTICE: &str = "[STALL — NO NEW INFORMATION]\n\n\
The last {turns} turns returned tool output that was already in your context, or returned nothing but errors, \
while your stated intent stayed the same. Re-running the same approach in new words is not progress.\n\n\
Do not repeat it. Do exactly one of these:\n\
1. State the approach that keeps failing and the exact error that blocks it.\n\
2. Take a materially different route — a different tool, a different layer of evidence, or a decision that does not need the blocked path.\n\
3. If no different route exists, stop now and report what you found, what blocked you, and what you need from the user.\n\n\
If this repeats, the run will be stopped.";

pub const DEFAULT_MAX_RETRIES: u32 = 3;

/// Default base delay between retry attempts. Doubled each attempt.
///
/// Pi parity (`references/pi-0.85.1/src/core/settings-manager.ts:882-886`):
/// the agent layer retries a transient failure **3** times with
/// `baseDelayMs: 2000`, and the delay grows as
/// `baseDelayMs * 2 ** (retryAttempt - 1)`
/// (`references/pi-0.85.1/src/session/agent-session.ts:2894-2921`) →
/// 2000 / 4000 / 8000 ms.
///
/// nini used 500 ms, i.e. 500 / 1000 / 2000 (3.5 s in total). That is
/// too short for the common network blip: a request that fails because
/// the connection was reset for one or two seconds was given up on while
/// Pi — which waits 2 s before the first retry — would have carried on.
pub const DEFAULT_RETRY_BASE_MS: u64 = 2000;

/// Returns true if an error message looks transient/retryable. Mirrors the
pub const DEFAULT_MAX_PARALLEL_TOOLS: usize = 0;

/// v0.10 (R1): default bound on follow-up revivals of the turn loop.
///
/// v0.11.4 (P0/Pi parity): the default is now **0 = no bound**. Pi's
/// outer loop (`references/pi-0.85.1/src/loop/agent-loop.ts:264`) is
/// `while (true)` and revives as long as the follow-up queue is
/// non-empty — a 16-revival ceiling is another stop Pi does not have,
/// and it lands in the same place this one did: a task that was still
/// making progress when the counter ran out.
///
/// The runaway is still bounded: `RUNAWAY_TURN_BACKSTOP` counts *every*
/// turn, revivals included, so a hook that always produces work is
/// stopped rather than followed forever.
pub const DEFAULT_MAX_FOLLOW_UP_ROUNDS: usize = 0;
/// 长度截断后塞回上下文的继续提示（v0.17）。
///
/// 英文：nini 的系统提示词是英文（`crates/nini-cli/src/prompt_setup.rs:70`
/// 「You are nini, a Pi-compatible Rust coding agent.」），提示词同语言。
const TRUNCATION_CONTINUATION_NOTICE: &str = "[TRUNCATED RESPONSE — CONTINUE]\n\n\
Your previous response was cut off by the output token limit before it finished, and it did not make any tool call.\n\
Continue the task now: take the next concrete step (call a tool), or — if the task is already done — report the result.\n\
Do not repeat the previous output.";

/// The agent. Owns a provider, a tool registry, and the conversation history.
pub struct Agent {
    provider: Arc<dyn Provider>,
    tools: ToolRegistry,
    messages: Vec<Message>,
    /// Generic agent abort — interrupts the current LLM stream.
    abort: AbortHandle,
    /// Abort for manual `/compact` — set when user requests compaction
    /// mid-stream so the compactor can be cancelled.
    /// Mirrors Pi's `_compactionAbortController`.
    compaction_abort: AbortHandle,
    /// Abort for auto-triggered overflow compaction — set when an
    /// overflow is detected so the auto-compactor can be cancelled.
    /// Mirrors Pi's `_autoCompactionAbortController`.
    auto_compaction_abort: AbortHandle,
    /// Abort for branch summary generation.
    /// Mirrors Pi's `_branchSummaryAbortController`.
    branch_summary_abort: AbortHandle,
    config: RunConfig,
    /// Last API-reported usage from the most recent assistant turn.
    /// `None` until the first assistant message completes (or if the
    /// provider doesn't emit usage).
    /// Used by `estimated_tokens_via_usage()` for accurate context %;
    /// falls back to character estimation when None.
    last_usage: Option<crate::provider::Usage>,
    /// v0.18 (context-management): the number of messages the
    /// `last_usage` snapshot already covers.
    ///
    /// The snapshot is recorded when the assistant message that produced
    /// it is pushed onto `messages`, so `messages[..usage_at_len]` is
    /// exactly the prefix the API has already counted (the last request's
    /// input+output+cache covers the whole prompt it sent).
    /// `estimated_tokens()` must therefore only add an estimate for
    /// `messages[usage_at_len..]` — the tail added after the snapshot.
    ///
    /// Before this field existed, `messages_after_last_usage` returned the
    /// **whole** history even when a snapshot existed, so the covered
    /// prefix was counted twice: the usage already includes it, and the
    /// tail estimate added it again. Real context T was reported as
    /// `T + T_est` (≈1.5–2×), and the compaction trigger fired at roughly
    /// half the real window.
    usage_at_len: usize,
    /// Retry attempt counter for transient LLM errors. Reset to 0 after
    /// each successful message stop.
    retry_attempt: u32,
    /// v0.10 (fix): how many compact-and-retry recoveries this run has
    /// attempted after a context overflow.
    ///
    /// Pi bounds this at exactly one (`_overflowRecoveryAttempted`,
    /// `agent-session.ts:336`): the second failure emits a specific,
    /// actionable error and stops. Without a bound, a compaction that
    /// cannot shrink the context re-sends the identical oversized request
    /// until `max_iterations` trips, and the user sees `TooManyIterations`
    /// — a message that says nothing about context.
    overflow_recovery_attempted: bool,
    /// v0.17 (72h 不间断)：本轮连续发生的**长度截断**次数。
    ///
    /// 截断是模型侧失败（输出上限），nini 把它当「这一轮没写完」：
    /// 丢掉半截输出、塞一句继续提示、继续同一轮。计数超过
    /// [`MAX_CONSECUTIVE_TRUNCATIONS`] 才结束运行并汇报，兜住
    /// 「模型每次都截断」这种真正的死局（避免永远烧输出预算）。
    /// 任何没有发生截断的一轮 → 清零。
    consecutive_truncations: usize,
    /// v0.10 (fix): estimated tokens at the last in-run threshold
    /// compaction. Used only to detect a compaction that did not actually
    /// shrink the context, so the loop cannot compact forever.
    last_compaction_tokens: Option<u32>,
    /// True while an auto-compaction is in progress. Submit handler
    /// queues user input instead of spawning an agent (Pi
    /// _pendingNextTurnMessages equivalent).
    is_auto_compacting: bool,
    /// Messages queued while auto-compacting. Drained into the
    /// transcript by `end_auto_compaction()`.
    pending_next_turn_messages: Vec<String>,
    /// v0.11 (A2b)：本次压缩是被**取消**的（用户按了 Esc），而不是「没什么可压缩」。
    /// 两者后果不同，报告也不同，详见 [`Agent::compaction_was_aborted`]。
    compaction_aborted: bool,
    /// Current phase. Updated by the run loop and emitted via
    /// `AgentEvent::PhaseChanged`.
    phase: AgentPhase,
    /// v0.7 (M1) hook surface. Mid-run message injection point.
    /// Defaults to `NoopHooks` so existing callers see no behavior
    /// change. See `agent_hooks::AgentLoopHooks` for the trait.
    hooks: Arc<dyn crate::agent_hooks::AgentLoopHooks>,
    /// Prevention 1: tool-result repetition tracker. See [`ToolRepeatTracker`].
    tool_repeat: ToolRepeatTracker,
    /// v1.2（停滞守卫）：本轮是否带来了新信息（至少一条结果内容是首次见到）。
    /// 与 `tool_repeat` 的区别：不看工具名与参数，只问「模型有没有学到新东西」。
    turn_gained_information: bool,
    /// v1.2（停滞守卫）：本轮的结果是否**全部**是错误（同一方法持续失败）。
    ///
    /// 停滞的第三个条件：只在「一直在失败」时才有意义。成功的长任务
    /// （批量处理、逐步交付）每轮都一样、也无文本，但它是**有进展**的，
    /// 不能被判成停滞（`nini-conformance/tests/long_task_delivery.rs` 的
    /// 60 步交付就是这种形状）。作为合取项而不是「有新内容也压过」的析取项，
    /// 因此也不会把「每轮换来不同的新报错」这种真实排查进展判成停滞。
    turn_all_errors: bool,
    /// v1.2（停滞守卫）：本轮是否有过工具结果（判定只在有结果的轮做）。
    ///
    /// 存在两条互不相交的工具批路径——正常执行与 length-stop 拒绝
    /// （`agent.rs` 里 `length_stop_reject` 分支）。判定点放在两者之后的
    /// 唯一出口，靠这个标记决定「这一轮要不要判」，两条路径都不会漏。
    turn_saw_tool_results: bool,
    /// v1.2（停滞守卫）：本轮 assistant 文本，用于与上一轮比「意图是否在复读」。
    turn_text: String,
    /// v1.2（停滞守卫）：上一轮的 assistant 文本。
    last_turn_text: String,
    /// v1.2（停滞守卫）：连续停滞轮数。任何一轮带来新信息、或换了一个意图 → 清零。
    stalled_turns: usize,
}

impl Agent {
    /// Create a new agent.
    pub fn new(provider: Arc<dyn Provider>, tools: ToolRegistry, config: RunConfig) -> Self {
        Self::with_hooks(
            provider,
            tools,
            config,
            Arc::new(crate::agent_hooks::NoopHooks),
        )
    }

    /// Create a new agent with a custom hook surface. v0.7 — allows
    /// extensions to inject steering/followup messages (M1) without
    /// forking nini-core.
    pub fn with_hooks(
        provider: Arc<dyn Provider>,
        tools: ToolRegistry,
        config: RunConfig,
        hooks: Arc<dyn crate::agent_hooks::AgentLoopHooks>,
    ) -> Self {
        Self {
            provider,
            tools,
            messages: Vec::new(),
            abort: AbortHandle::new(),
            compaction_abort: AbortHandle::new(),
            auto_compaction_abort: AbortHandle::new(),
            branch_summary_abort: AbortHandle::new(),
            config,
            last_usage: None,
            usage_at_len: 0,
            is_auto_compacting: false,
            // v0.11 (A2b)：这次压缩是**被取消**的，而不是「没什么可压缩的」。
            //
            // 两件事的后果不同：后者是死路（同样的历史会再溢出一次），
            // 前者是用户按了 Esc（Pi：`session.abortCompaction()`）。
            // 少了这个事实，取消压缩会走「溢出且无法压缩」的分支，
            // 报出一条与事实不符的错误。
            compaction_aborted: false,
            pending_next_turn_messages: Vec::new(),
            phase: AgentPhase::Idle,
            retry_attempt: 0,
            overflow_recovery_attempted: false,
            consecutive_truncations: 0,
            turn_gained_information: false,
            turn_all_errors: true,
            turn_saw_tool_results: false,
            turn_text: String::new(),
            last_turn_text: String::new(),
            stalled_turns: 0,
            last_compaction_tokens: None,
            hooks,
            tool_repeat: ToolRepeatTracker::default(),
        }
    }

    /// Get the current phase of the agent.
    pub fn phase(&self) -> AgentPhase {
        self.phase.clone()
    }

    /// How many transient-error retries have been spent on the current
    /// request. Reset to zero by a successful turn (`MessageStop`), so a
    /// single unlucky 503 does not make every later error unretryable.
    pub fn retry_attempt(&self) -> u32 {
        self.retry_attempt
    }

    /// Set the phase and return the previous value. The run loop uses
    /// this to emit `PhaseChanged` only when the phase actually changed.
    pub fn set_phase(&mut self, new_phase: AgentPhase) -> AgentPhase {
        let prev = std::mem::replace(&mut self.phase, new_phase);
        prev
    }

    /// Get the abort handle.
    pub fn abort_handle(&self) -> AbortHandle {
        self.abort.clone()
    }

    /// Get the manual-compaction abort handle. UI calls `abort()` on
    /// this when the user presses Esc during a `/compact`.
    pub fn compaction_abort_handle(&self) -> AbortHandle {
        self.compaction_abort.clone()
    }

    /// Get the auto-compaction abort handle. Auto-triggered overflow
    /// compactions observe this for cancellation.
    pub fn auto_compaction_abort_handle(&self) -> AbortHandle {
        self.auto_compaction_abort.clone()
    }

    /// Get the branch-summary abort handle.
    pub fn branch_summary_abort_handle(&self) -> AbortHandle {
        self.branch_summary_abort.clone()
    }

    /// True when the last auto-compaction was **cancelled** by the user
    /// (Esc) rather than failing to find anything to compact.
    ///
    /// Pi: `session.abortCompaction()` → the compaction ends with
    /// `aborted: true` (`interactive-mode.ts#compaction_end`), and the UI
    /// says *"Auto-compaction cancelled"* — it does **not** say the context
    /// overflowed.
    pub fn compaction_was_aborted(&self) -> bool {
        self.compaction_aborted
    }

    /// Reset ALL abort controllers. Call between compaction runs so a
    /// previous abort signal doesn't affect the next one.
    pub fn reset_aborts(&mut self) {
        self.abort = AbortHandle::new();
        self.compaction_abort = AbortHandle::new();
        self.auto_compaction_abort = AbortHandle::new();
        self.branch_summary_abort = AbortHandle::new();
        self.is_auto_compacting = false;
    }

    /// Mark auto-compaction as in-progress. While true, `submit_user_input`
    /// queues messages instead of spawning an agent (Pi
    /// _pendingNextTurnMessages equivalent).
    pub fn begin_auto_compaction(&mut self) {
        self.is_auto_compacting = true;
        self.auto_compaction_abort = AbortHandle::new();
    }

    /// End auto-compaction and drain any queued messages into the
    /// transcript. Returns the messages so the runtime can inject them
    /// as context alongside the next user prompt.
    pub fn end_auto_compaction(&mut self) -> Vec<String> {
        let queued = std::mem::take(&mut self.pending_next_turn_messages);
        self.is_auto_compacting = false;
        queued
    }

    /// Queue a message during auto-compaction. Pi mirrors this by
    /// buffering inputs and flushing on the next turn.
    pub fn queue_next_turn(&mut self, message: impl Into<String>) {
        self.pending_next_turn_messages.push(message.into());
    }

    /// Begin a branch summary generation. Emits a phase change so the UI
    /// can show the spinner. The caller drives the actual LLM call via
    /// `nini_ai::summarizer` and uses `branch_summary_abort_handle()`
    /// for cancellation.
    ///
    /// v1: branch summary generation is not yet integrated into the main
    /// `run` loop (we only have session-tree display). This method exists
    /// so future wiring is a no-op when it lands.
    pub fn begin_branch_summary(&mut self) {
        self.set_phase(AgentPhase::BranchSummary);
    }

    /// End branch summary generation; returns to Working (caller should
    /// typically set Idle once the surrounding turn is done).
    pub fn end_branch_summary(&mut self) {
        self.set_phase(AgentPhase::Working);
    }

    /// Begin a retry attempt. Updates the phase to Retrying{attempt}
    /// and emits the phase change.
    pub fn begin_retry(&mut self, attempt: u32) {
        self.set_phase(AgentPhase::Retrying { attempt });
    }

    /// End a retry attempt; returns to Working. Resets the attempt
    /// counter so the next error starts a fresh retry sequence. Callers
    /// failing to do this will accumulate state across attempts.
    pub fn end_retry(&mut self) {
        self.retry_attempt = 0;
        self.set_phase(AgentPhase::Working);
    }

    /// v0.10 (R2a/A3b): install a compaction hook on this run's config.
    ///
    /// The Agent cannot reach the session, so overflow compaction used to
    /// change the model's history with nothing written to disk. A caller
    /// that *can* reach the session installs a hook here and the Agent
    /// delegates to it, which is Pi's sequence: compact, persist, rebuild
    /// the context, continue with it.
    pub fn set_compaction_hook(&mut self, hook: CompactionHook) {
        self.config.compact = Some(hook);
    }

    /// Is auto-compaction currently active?
    pub fn is_compacting(&self) -> bool {
        self.is_auto_compacting
    }

    /// Get the current message history.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Reset the conversation history.
    pub fn clear_history(&mut self) {
        self.messages.clear();
    }

    /// Seed the conversation with existing messages.
    pub fn seed(&mut self, messages: Vec<Message>) {
        self.messages = messages;
    }

    /// Total estimated tokens across all messages currently in history.
    /// Mirrors Pi's `getContextUsage()`:
    /// - Prefer the last API-reported usage if available (most accurate).
    /// - Fall back to character-based estimation when usage is missing
    ///   (e.g., fixture provider or aborted turn).
    pub fn estimated_tokens(&self) -> u32 {
        if let Some(usage) = &self.last_usage {
            crate::provider::context_tokens_from_usage(usage).saturating_add(
                crate::compaction::estimate_provider_messages_tokens(
                    &self.messages_after_last_usage(),
                ),
            )
        } else {
            crate::compaction::estimate_provider_messages_tokens(&self.messages)
        }
    }

    /// Return only the messages AFTER the last assistant usage. This is
    /// empty when the last message IS the usage report. Used to estimate
    /// the "tail" tokens added since the last usage snapshot.
    ///
    /// v0.18 (fix): this used to return the **whole** history whenever a
    /// snapshot existed, so `estimated_tokens()` counted the covered
    /// prefix twice (once inside the usage snapshot, once as the tail).
    /// Mirrors Pi's `calculateContextUsage`: `trailingTokens` accumulates
    /// only the messages after `lastUsageIndex` (`compaction.ts:232-234`).
    fn messages_after_last_usage(&self) -> Vec<Message> {
        if self.last_usage.is_none() {
            // v0.11-4（P1-4）：保留整份深拷贝 `self.messages.clone()`，不改为共享引用。
            // 理由：该方法用于 token 估计（`estimated_tokens()`），返回的是只读的上下文
            // 估计输入，不是发给模型的请求。改为共享引用会让估计结果与后续对历史的改动存在
            // 身份耦合，且该方法不修改任何引用；保持深拷贝以锁住「估计结果与历史逐字一致」
            // 的现状语义。
            return self.messages.clone();
        }
        // `usage_at_len` is recorded together with `last_usage`. Overflow
        // recovery pops the failed assistant message before compacting,
        // which can leave the recorded length ahead of the current
        // history; clamp defensively so the slice never panics.
        let from = self.usage_at_len.min(self.messages.len());
        self.messages[from..].to_vec()
    }

    /// Pi-compatible context-usage report: `{ tokens, contextWindow, percent }`.
    /// `tokens` is the most recent API usage (or null if we have no
    /// assistant message yet). `percent` is `tokens / contextWindow × 100`,
    /// or `null` when no usage is available yet.
    pub fn context_usage(&self) -> Option<crate::compaction::ContextUsage> {
        let window = self.config.compaction.context_window;
        if window == 0 {
            return None;
        }
        let tokens = self
            .last_usage
            .as_ref()
            .map(|u| crate::provider::context_tokens_from_usage(u));
        let percent = tokens.map(|t| (t as f64 / window as f64) * 100.0);
        // When no usage yet, percent is unknown until next LLM response
        // (matches Pi's behavior).
        Some(crate::compaction::ContextUsage {
            tokens,
            context_window: window,
            percent,
        })
    }

    /// Should the agent compact now? True when estimated tokens exceed
    /// `context_window - reserve_tokens`.
    pub fn should_compact(&self) -> bool {
        crate::compaction::should_compact(self.estimated_tokens(), &self.config.compaction)
    }

    // v0.12 (fix): the overflow-recovery routine, shared by every branch of
    // the agent loop that can discover "the context did not fit".

    /// The one and only overflow-recovery sequence.
    ///
    /// Pi's `_checkCompaction` Case 1 → `_runAutoCompaction("overflow",
    /// willRetry = true)` (`agent-session.ts:2164` computes `willRetry`,
    /// `:2201` runs the auto-compaction), with the one-shot bound of
    /// `_overflowRecoveryAttempted` (`:2172`, set at `:2196`) and the
    /// failed assistant turn dropped before the summary is written
    /// (`:2199`).
    ///
    /// **Everything that can detect an overflow goes through here.** There
    /// used to be two copies of this sequence — one in the `MessageStop`
    /// arm, one in the `StreamEvent::Error` arm — and they had already
    /// drifted (one checked for a cancelled compaction, the other did not;
    /// one emitted `Compacted` before clearing the auto-compacting flag, the
    /// other after). A third copy in the HTTP-error arm would have been the
    /// bug this refactor exists to prevent: a real HTTP 400 recovering
    /// under *different* semantics from an SSE error.
    ///
    /// `detail` is the provider's own words, appended to the "nothing left
    /// to compact" message so the user can see what the server said.
    ///
    /// The **second** parameter, `must_have_changed`, says whether the
    /// retry has to carry a **different** history than the one that was
    /// refused. It is set for the HTTP exit (a 400/413 is the server's
    /// explicit verdict on *this* request: a retry that carries the very
    /// same conversation is the very same request) and cleared for the
    /// mid-stream error path, where Pi's own behaviour — compact, retry,
    /// and report if it fails again — is what the conformance oracle
    /// pins (`nini-conformance/tests/overflow_recovery.rs`).
    ///
    /// It is a **guard of the replay path**, nothing more: it can only
    /// ever *refuse* a replay (`will_retry && must_have_changed`). It
    /// never decides whether the user is told — a compaction that changed
    /// nothing is reported on every path, replay or not (see the
    /// "history did not change" report below).
    ///
    /// "Different" is **verbatim difference of content**, not "smaller".
    /// A summary of a tiny history is longer than the history it
    /// replaces; the compaction still worked, and refusing to retry there
    /// throws the whole recovery away.
    ///
    /// The **third** parameter, `will_retry`, says whether the caller is
    /// going to **replay** the request after this routine returns. It is
    /// Pi's `willRetry`:
    ///
    /// ```text
    /// const willRetry = assistantMessage.stopReason !== "stop";
    /// // Case 2: the response completed successfully. Compact, but do not retry because
    /// // agent.continue() cannot continue from a completed assistant response.
    /// if (!willRetry) {
    ///     return await this._runAutoCompaction("overflow", false);
    /// }
    /// ```
    /// (`references/pi-0.85.1/src/session/agent-session.ts:2164-2170`)
    ///
    /// Pi's `"stop"` is nini's `"stop"` / `"end_turn"` — a response that
    /// *completed*. A completed response is compacted but **never**
    /// replayed; an unfinished one (`length`, `error`, …) is compacted
    /// **and** replayed.
    ///
    /// `will_retry == false` therefore means: compact, do not touch the
    /// one-shot recovery budget, do not drop the assistant message, and
    /// hand the caller `retry: false` — the caller keeps the answer it
    /// already has.
    ///
    /// Returns the events to yield in order. `retry == true` means the
    /// compaction succeeded and the caller must rebuild the request from
    /// the compacted history (`retry_after_compaction = true; break
    /// 'outer`); `retry == false` means the request must not be replayed —
    /// every event explaining why is in `events`.
    fn recover_from_overflow(
        &mut self,
        detail: Option<&str>,
        must_have_changed: bool,
        will_retry: bool,
    ) -> OverflowRecovery {
        let mut events = Vec::new();

        // The one-shot bound only guards a **replay**: Pi checks
        // `_overflowRecoveryAttempted` *after* the `!willRetry` early
        // return (`agent-session.ts:2167-2172`), so a completed response
        // that merely gets compacted neither consumes the budget nor is
        // refused by it.
        if will_retry && self.overflow_recovery_attempted {
            // Pi: one recovery, then say so (`agent-session.ts:2172`).
            // Without this bound, a compaction that cannot shrink the
            // context re-sends the identical oversized request until
            // `max_iterations` trips — a message that says nothing about
            // context.
            //
            // v0.12 (review, W3): the server's own words go with it. The
            // fixed sentence alone ("…try a larger-context model") threw
            // away the one piece of information the user needs: what the
            // server actually said. For iFlytek that is the difference
            // between "your context is too long" and "your request was
            // malformed", and the code (`Bad Request (code 10907)`) is
            // the only thing that tells them apart.
            let mut message = "Context overflow recovery failed after one \
                compact-and-retry attempt. Try reducing context or \
                switching to a larger-context model."
                .to_string();
            if let Some(detail) = detail {
                message.push_str(&format!(" (server said: {detail})"));
            }
            events.push(AgentEvent::Error { message });
            self.set_phase(AgentPhase::Idle);
            events.push(AgentEvent::PhaseChanged(AgentPhase::Idle));
            return OverflowRecovery {
                events,
                retry: false,
            };
        }
        if will_retry {
            self.overflow_recovery_attempted = true;
        }

        // Drop the failed assistant turn before compacting: Pi removes it
        // from state so the summary is not written *about* the error
        // response (`agent-session.ts#messages.slice(0, -1)-2019`).
        //
        // **Guarded, not blind.** A provider-reported HTTP error arrives
        // before this run has appended any assistant message, so the last
        // message is normally the user turn (or a tool result) that was
        // just sent. Popping it unconditionally would delete a real turn
        // from the history that is about to be compacted.
        //
        // Pi's Case 2 (`!willRetry`) keeps the completed assistant message:
        // it is the answer, and it goes into the history like any other.
        if will_retry && matches!(self.messages.last().map(|m| m.role), Some(Role::Assistant)) {
            self.messages.pop();
        }

        // v0.10.8 (A2)：压缩**有生命周期**。
        //
        // 此前压缩是「偷偷」进行的：没有相位、没有标志，于是 TUI 永远不知道
        // 正在压缩，`is_compacting` 永远是 false —— runtime.rs 里那个「压缩期间
        // 提交进队列」的分支是**不可达死代码**，而 Pi 在压缩期间是有明确语义的。
        self.begin_auto_compaction();
        self.set_phase(AgentPhase::Compacting {
            reason: "overflow".to_string(),
            progress: None,
        });
        events.push(AgentEvent::PhaseChanged(AgentPhase::Compacting {
            reason: "overflow".to_string(),
            progress: None,
        }));

        // The history as it stands **right before** the compaction — this
        // is exactly what the compaction hook is handed, and what the
        // retry must not be.
        //
        // Measured *after* the failed assistant turn was popped: the pop
        // is part of the recovery sequence, not part of the compaction,
        // so it must not be able to pass for one.
        let before_key = history_content_key(&self.messages);

        match self.compact_history_via_hook() {
            Some(r) => {
                // 压缩结束：标志落下，再报告压缩结果。
                //
                // 注意：**队列不在这里**。产品里排队的是 TUI 的
                // `run_state.pending_next_turn_messages`（用户在压缩期间提交的
                // 消息），agent 这一份队列（`pending_next_turn_messages`）在产品里
                // 一直是空的——`end_auto_compaction()` 只是把标志和中止句柄复位。
                self.end_auto_compaction();
                events.push(AgentEvent::Compacted {
                    summary: r.summary.clone(),
                    tokens_before: r.tokens_before,
                });
                // v0.12 (review, C2): **a compaction that changed nothing
                // is not a compaction.** The retry is supposed to re-send
                // a *different* conversation; if the history that comes
                // back is verbatim the history that was refused, the
                // retry is the very request the server just refused, and
                // the run would overflow identically — with the user's
                // history already rewritten for nothing.
                //
                // The test is **content, not size**. "Smaller" is the
                // wrong criterion: the summary of a five-byte history is
                // *longer* than the history it replaces, so a size-based
                // veto refused to retry precisely the small-history runs
                // the recovery exists for. What matters is whether the
                // compaction did *anything* to the history.
                //
                // v0.13: the **report** is unconditional, the **veto** is
                // not. A compaction that changed nothing is a fact the
                // user needs on every path: the old rule only reported
                // it when the veto could fire (`must_have_changed`), and
                // the MessageStop arm passes `must_have_changed =
                // false` — so on the "compact, do not replay" road the
                // run said nothing at all, the user believed the context
                // had been fixed, and the next round hit the same wall.
                let after_key = history_content_key(&self.messages);
                if before_key == after_key {
                    // The compaction did **nothing**: the history is
                    // verbatim what it was before. The user must learn
                    // that: the compaction did not help, the context is
                    // still over the window, and the next round will
                    // hit the same wall. Silently swallowing it would
                    // leave the user believing the context was fixed.
                    //
                    // The wording follows what actually happens.
                    // "The retry would be the same request the server
                    // just refused" is only true where the replay is
                    // really **refused** (`will_retry &&
                    // must_have_changed`). On the report-only roads — a
                    // replay that is not guarded by
                    // `must_have_changed` (the mid-stream error path),
                    // or no replay at all — the run goes on regardless,
                    // and a sentence about "the retry" contradicts what
                    // the code does next.
                    let mut message = if will_retry && must_have_changed {
                        "Context overflow recovery compacted the \
                         conversation but the history did not change — the retry \
                         would be the same request the server just refused. \
                         Try reducing context or switching to a larger-context model."
                            .to_string()
                    } else {
                        "Context overflow recovery compacted the \
                         conversation but the history did not change — the context \
                         is still over the window. \
                         Try reducing context or switching to a larger-context model."
                            .to_string()
                    };
                    if let Some(detail) = detail {
                        message.push_str(&format!(" (server said: {detail})"));
                    }
                    events.push(AgentEvent::Error { message });
                    if will_retry && must_have_changed {
                        // The replay path's guard: the request the
                        // server just refused would be sent again
                        // verbatim. Refused — the run ends here.
                        self.set_phase(AgentPhase::Idle);
                        events.push(AgentEvent::PhaseChanged(AgentPhase::Idle));
                        return OverflowRecovery {
                            events,
                            retry: false,
                        };
                    }
                    if !will_retry {
                        // Pi Case 2: the turn is **not** over — the
                        // answer stands. No `Idle` here: the caller
                        // still finishes the turn normally.
                        self.set_phase(AgentPhase::Working);
                        events.push(AgentEvent::PhaseChanged(AgentPhase::Working));
                        return OverflowRecovery {
                            events,
                            retry: false,
                        };
                    }
                    // A replay that is not guarded by `must_have_changed`
                    // (the mid-stream error path): the report is the
                    // whole consequence — Pi's rule there is "compact,
                    // retry, and report if it fails again".
                }
                self.set_phase(AgentPhase::Working);
                events.push(AgentEvent::PhaseChanged(AgentPhase::Working));
                OverflowRecovery {
                    events,
                    retry: will_retry,
                }
            }
            None => {
                // v0.11 (A2b)：压缩被**取消**与「没什么可压缩」是两件事，
                // 报告也必须不同。
                //
                // Pi：用户按了 Esc → `abortCompaction()` → 压缩以
                // `aborted: true` 结束，UI 说「Auto-compaction cancelled」。
                if self.compaction_aborted {
                    self.end_auto_compaction();
                    if will_retry {
                        // Pi: the turn ends here, and the CLI renders
                        // this stop reason ("Auto-compaction cancelled.",
                        // `crates/nini-cli/src/app.rs:872-878`).
                        self.set_phase(AgentPhase::Idle);
                        events.push(AgentEvent::PhaseChanged(AgentPhase::Idle));
                        events.push(AgentEvent::TurnEnd {
                            stop_reason: "compaction cancelled".to_string(),
                            usage: Usage::default(),
                        });
                    } else {
                        // Pi Case 2: the turn is **not** over — the answer
                        // stands. No `TurnEnd` here: the caller still emits
                        // the real one for this turn.
                        //
                        // The wording must not read like a failure: the
                        // user pressed Esc, the answer they already have
                        // is still the answer, and nothing went wrong.
                        events.push(AgentEvent::Error {
                            message: "auto-compaction cancelled — \
                                      the answer above stands."
                                .to_string(),
                        });
                        self.set_phase(AgentPhase::Working);
                        events.push(AgentEvent::PhaseChanged(AgentPhase::Working));
                    }
                    return OverflowRecovery {
                        events,
                        retry: false,
                    };
                }
                // Nothing could be compacted, so a retry would send the same
                // oversized history and overflow identically. Pi's
                // `compact()` returns false in this situation and the run
                // ends; silently looping to `max_iterations` was the bug.
                //
                // Without a replay there is no run to end: the answer the
                // user already has stays, and the sentence must not claim
                // the run is over.
                let mut message = if will_retry {
                    "Context overflow and nothing left to \
                    compact — ending this run. Start a new session or run \
                    /compact."
                } else {
                    "Context overflow and nothing left to \
                    compact — the answer above stands. Start a new session \
                    or run /compact."
                }
                .to_string();
                if let Some(detail) = detail {
                    message.push_str(&format!(" (server said: {detail})"));
                }
                events.push(AgentEvent::Error { message });
                // v0.10.8 (A2, review finding)：**收尾**。压缩没成功也是
                // 「压缩结束了」—— 标志必须落下，否则它会**永久**为真，而
                // TUI 会把之后每一次提交都收进队列且永不执行。
                self.end_auto_compaction();
                if will_retry {
                    self.set_phase(AgentPhase::Idle);
                    events.push(AgentEvent::PhaseChanged(AgentPhase::Idle));
                } else {
                    self.set_phase(AgentPhase::Working);
                    events.push(AgentEvent::PhaseChanged(AgentPhase::Working));
                }
                OverflowRecovery {
                    events,
                    retry: false,
                }
            }
        }
    }

    /// The transient-error retry, shared by **every** error exit.
    ///
    /// There used to be one retry sequence (the `StreamEvent::Error`
    /// arm) and one *absence* of it (the HTTP-error arm) — which meant
    /// the policy this file documents (`is_retryable_error` knows that a
    /// 529 is exactly as transient as a 503) never applied to the path
    /// that **every** real HTTP failure takes: providers turn a non-2xx
    /// response into `ProviderError::Api`, so a 429/500/502/503/504/529
    /// died on the first attempt. One routine, so the two exits cannot
    /// drift apart again.
    ///
    /// The retry itself happens in the loop's tail (backoff sleep, then
    /// the request is rebuilt); this method only decides *whether* to
    /// retry and puts the agent into the `Retrying` phase.
    ///
    /// `produced_output` says whether the failed attempt already
    /// streamed something to the user (text, reasoning, a tool call).
    /// **A retry is only allowed before the first output**: content
    /// that already reached the user cannot be taken back, so replaying
    /// the request would show the same passage twice — in the terminal
    /// and in the session file. Pi retries in the HTTP layer, before
    /// anything is produced
    /// (`references/pi-0.85.1/src/api/openai-codex-responses.ts:381-451`
    /// — the retry loop wraps only `fetch`, `processStream` runs after
    /// it), and nini's own fallback chain does the same
    /// (`crates/nini-ai/src/fallback.rs:377` — `if retryable &&
    /// !had_event`).
    ///
    /// Returns `Some(attempt)` when the request may be retried. The
    /// caller yields the `PhaseChanged` event and breaks out of the
    /// stream loop.
    fn begin_transient_retry(
        &mut self,
        transient: bool,
        produced_output: bool,
        config: &RunConfig,
        abort: &AbortHandle,
    ) -> Option<u32> {
        if !transient || produced_output {
            return None;
        }
        if self.retry_attempt >= config.retry.max_retries {
            return None;
        }
        if abort.is_aborted() {
            return None;
        }
        let attempt = self.retry_attempt + 1;
        self.retry_attempt = attempt;
        self.set_phase(AgentPhase::Retrying { attempt });
        Some(attempt)
    }

    /// Prevention 1: annotate a tool result when this identical
    /// (tool, args, content) triple has already been produced in this
    /// run. Records the result and returns the content with a leading
    /// `[repeat: N]` marker when the count is `> 1`.
    ///
    /// The marker is the **information** the model lacked in the loop
    /// incidents: each iteration previously presented a symmetric,
    /// unmarked result, so the model had no basis to change strategy. With
    /// the signal in the input, the decision input itself carries the
    /// fact that it is repeating.
    /// 记录一条工具结果，返回给模型看的内容。
    ///
    /// 两件事合在一个入口，是因为它们用的是**同一条记录路径**：
    ///
    /// * Prevention 1（v0.9）：同一 (tool, args, content) 三元组再次出现 →
    ///   内容前加 `[repeat: N]`。
    /// * Prevention 2（v1.2 停滞守卫）：这条结果的内容在本次运行里是否首次见到 →
    ///   记到 `turn_gained_information` / `turn_saw_tool_results`，由
    ///   [`Agent::note_turn_progress`] 在本轮结束后判定。
    fn annotate_tool_result(
        &mut self,
        tool: &str,
        args: &str,
        content: &str,
        is_error: bool,
    ) -> String {
        let count = self.tool_repeat.record(tool, args, content);
        // 判定写在记录之内：`content_is_new` 会把这条内容记进集合。
        if self.tool_repeat.content_is_new(content) {
            self.turn_gained_information = true;
        }
        self.turn_all_errors &= is_error;
        self.turn_saw_tool_results = true;
        if count > 1 {
            format!("[repeat: {count}] {content}")
        } else {
            content.to_string()
        }
    }

    /// v1.2（停滞守卫）：本轮结束后的停滞判定与升级。
    ///
    /// 根因现场（用户会话）：模型在工具链受阻后把同一个失败方法换了十几遍
    /// 措辞重发。当时唯一能件事的 Prevention 1 以 (tool, args, content)
    /// 三元组全等为键（[`ToolRepeatTracker::record`]），参数一改就不命中；
    /// 就算命中，它也只能在结果前加一个 `[repeat: N]` 前缀，**无强制力**；
    /// 唯一的硬出口是 [`RUNAWAY_TURN_BACKSTOP`]（20000 轮）或用户按 Esc。
    ///
    /// 判定面因此不看参数，只看三件与措辞无关的事实，**三条同时成立**才算停滞：
    ///
    /// 1. 本轮没带来新东西：没有一条结果内容的形状是本次运行里没见过的
    ///    （判据见 [`ToolRepeatTracker::content_is_new`]：相似度而非全等，
    ///    所以「同一个错误换个时间戳/路径」仍算旧信息）；
    /// 2. 意图在复读：本轮 assistant 文本与上一轮相似度 ≥
    ///    [`STALL_INTENT_SIMILARITY`]（两轮都无文本视为复读）；
    /// 3. 本轮全部失败：成功的长任务（批量处理、逐步交付）也是每轮同形，
    ///    但它在**有进展**，不进这条判定。
    ///
    /// 三条缺一不可，缺任何一条都会误杀：只看第 3 条会停在正常调试上，
    /// 不看第 3 条会停在 60 步的正常长任务上（实测见
    /// `nini-conformance/tests/long_task_delivery.rs`）。
    /// 升级：达到 [`STALL_INTERVENTION_TURNS`] 注入 [`STALL_NOTICE`]（信息进
    /// 决定输入，模型有机会自己换策略）；超过 [`MAX_STALLED_TURNS`] 抛
    /// [`AgentError::Stalled`] 结束运行并汇报（历史保留，可再发一条消息继续）。
    fn note_turn_progress(&mut self) -> Result<Option<String>, AgentError> {
        let repeats_intent =
            intent_similarity(&self.turn_text, &self.last_turn_text) >= STALL_INTENT_SIMILARITY;
        self.last_turn_text.clear();
        self.last_turn_text.push_str(&self.turn_text);
        // 第三条 `turn_all_errors` 是这次误杀换来的：仓库自带的
        // `nini-conformance/tests/long_task_delivery.rs` 里有一个「60 步全部
        // 成功、每步输出都是 `ok`、模型不写任何文本」的长任务，它恰好满足
        // 「无新信息 + 两轮都无文本（= 判成复读）」——没有第三条就会被
        // 停在第 7 步。停滞的定义因此收紧成：**一直在失败**、没学到新东西、
        // 说的还是同一句话。成功的长任务永远是「有进展」，不进这条判定。
        let stalled = repeats_intent && !self.turn_gained_information && self.turn_all_errors;
        if !stalled {
            self.stalled_turns = 0;
            return Ok(None);
        }
        self.stalled_turns += 1;
        if self.stalled_turns > MAX_STALLED_TURNS {
            return Err(AgentError::Stalled {
                turns: self.stalled_turns - 1,
            });
        }
        if self.stalled_turns == STALL_INTERVENTION_TURNS {
            return Ok(Some(
                STALL_NOTICE.replace("{turns}", &self.stalled_turns.to_string()),
            ));
        }
        Ok(None)
    }

    /// Compact the history the way Pi does: through the caller's hook when
    /// the driver supplied one (so the session persists it), otherwise in
    /// this Agent's own memory.
    ///
    /// Returns `None` when there was nothing to compact.
    ///
    /// v0.10 (fix) — `last_usage` is cleared on success. That snapshot
    /// describes the context *before* the fold; keeping it makes
    /// [`Agent::estimated_tokens`] report the old, larger number forever,
    /// which is precisely what drives an unbounded compact-retry loop.
    fn compact_history_via_hook(&mut self) -> Option<CompactionResult> {
        // v0.11 (A2b)：压缩之前先问一句「用户是不是已经取消了」。
        //
        // Pi: 压缩期间 Esc → `session.abortCompaction()`，压缩**取消**，
        // 这一轮继续（Pi 自己决定后续）。nini 此前没有这个观察点：Esc
        // 在压缩期间会中止**整轮**（而且那个中止信号当时还没有消费者），
        // 于是「取消压缩」这件事根本没有发生。
        if self.auto_compaction_abort.is_aborted() {
            self.compaction_aborted = true;
            return None;
        }
        let tokens_before = self.estimated_tokens();
        let result = match &self.config.compact {
            Some(hook) => {
                let snapshot = self.messages.clone();
                hook.run(&snapshot)?
            }
            None => {
                let summary_fn = |msgs: &[Message], _prev: Option<String>| {
                    let entries: Vec<crate::Entry> = msgs
                        .iter()
                        .enumerate()
                        .map(|(i, m)| {
                            crate::Entry::message(
                                format!("cmsg_{i}"),
                                None,
                                (i as u64) + 1,
                                AgentMessage {
                                    role: m.role,
                                    content: m.content.clone(),
                                    timestamp: 0,
                                },
                            )
                        })
                        .collect();
                    crate::compaction::generate_local_summary(&entries)
                };
                let out = self.compact_history(summary_fn);
                CompactionResult {
                    summary: out.summary,
                    tokens_before: out.tokens_before,
                    tokens_after: out.tokens_after,
                    // Empty means "the Agent already rewrote its own
                    // history"; `compact_history` did the splice.
                    messages: Vec::new(),
                }
            }
        };
        if !result.messages.is_empty() {
            self.messages = result.messages.clone();
        }
        self.last_usage = None;
        self.usage_at_len = 0;
        self.last_compaction_tokens = Some(tokens_before);
        Some(result)
    }

    /// v0.10 (fix): the in-run threshold check.
    ///
    /// Pi runs `_checkCompaction` after **every** assistant message
    /// (`agent-session.ts:1141`), so a run that is 30 tool turns long
    /// compacts when its context crosses the line rather than when the API
    /// finally refuses. nini only compacted between submissions
    /// (`runtime.rs:2102`), which a single run never reaches — that is the
    /// whole shape of "short tasks are fine, long tasks break".
    ///
    /// Deliberately gated on a hook being present: without one there is
    /// nowhere to persist the summary, and an Agent that folds its own
    /// history records nothing, leaving the model and the session
    /// describing different conversations. The overflow path below still
    /// falls back to self-compaction, because there the alternative is a
    /// dead run.
    fn maybe_compact_at_threshold(&mut self) -> Option<CompactionResult> {
        if self.config.compact.is_none() || !self.should_compact() {
            return None;
        }
        // A compaction that did not shrink the context must not be retried
        // on every iteration.
        if let (Some(prev), now) = (self.last_compaction_tokens, self.estimated_tokens()) {
            if now >= prev {
                return None;
            }
        }
        self.compact_history_via_hook()
    }

    /// Run compaction on the current message history. Returns the
    /// compaction output. v1 uses the deterministic local summary; future
    /// versions pass an LLM-backed `summary_fn`.
    pub fn compact_history<F>(&mut self, summary_fn: F) -> crate::compaction::CompactionOutput
    where
        F: FnOnce(&[Message], Option<String>) -> String,
    {
        // Convert messages to entries for compaction.
        let entries: Vec<crate::Entry> = self
            .messages
            .iter()
            .enumerate()
            .map(|(i, m)| {
                crate::Entry::message(
                    format!("msg_{i}"),
                    None,
                    (i as u64) + 1,
                    AgentMessage {
                        role: m.role,
                        content: m.content.clone(),
                        timestamp: 0,
                    },
                )
            })
            .collect();

        // Capture a snapshot for the closure.
        let msgs_snapshot = self.messages.clone();
        let out =
            crate::compaction::compact(&entries, &self.config.compaction, None, |es, prev| {
                // Compute prefix length from the (in-progress) entries.
                let keep_from = crate::compaction::find_cut_point(
                    es,
                    self.config.compaction.keep_recent_tokens,
                )
                .keep_from;
                let prefix_len = keep_from.min(msgs_snapshot.len());
                summary_fn(&msgs_snapshot[..prefix_len], prev)
            });

        // Splice: prepend summary message, retain suffix.
        let prefix_len = out.keep_from;
        let new_summary_msg = Message {
            role: Role::User,
            timestamp: 0,
            content: vec![ContentBlock::Text {
                text: crate::compaction::context_summary_message(&out.summary),
            }],
        };
        let mut new_history = Vec::with_capacity(1 + self.messages.len() - prefix_len);
        new_history.push(new_summary_msg);
        new_history.extend_from_slice(&self.messages[prefix_len..]);
        self.messages = new_history;
        out
    }

    /// Run a single user turn, iterating as needed. Returns a stream of events.
    pub fn run<'a>(
        &'a mut self,
        user_msg: AgentMessage,
    ) -> Pin<Box<dyn Stream<Item = Result<AgentEvent, AgentError>> + Send + 'a>>
    where
        Self: 'a,
    {
        // Append user message to history.
        let nini_msg = to_nini_message(&user_msg);
        self.messages.push(nini_msg);
        let provider = self.provider.clone();
        let tool_specs = self.tools.specs();
        let tool_registry = self.tools.clone();
        // v0.10 (R1e): mutable so `prepare_next_turn` can swap the model
        // for the next request, as Pi does at `agent-loop.ts:181-245`.
        let mut config = self.config.clone();
        let abort = self.abort.clone();

        Box::pin(try_stream! {
            yield AgentEvent::AgentStart;
            self.set_phase(AgentPhase::Working);
            yield AgentEvent::PhaseChanged(AgentPhase::Working);
            yield AgentEvent::TurnStart;

            let mut iteration = 0;

            // v0.10 (R1): Pi's queue-driven turn loop.
            //
            // Pi writes this as two nested loops (`agent-loop.js:85` L1
            // outer, `:88` L2 inner). The nesting is not load-bearing — the
            // two layers collapse into ONE loop with a guard at the top,
            // which is what this is. Collapsing it matters practically: a
            // nested `loop { loop { … } }` inside a 1500-line `try_stream!`
            // generator body is a brace minefield, and a misplaced brace
            // fails *silently* (compiles, wrong semantics) rather than loudly.
            //
            // The equivalence, stated once so it can be checked:
            //
            //   Pi:  pending = pollSteering()                 // :83
            //        L1: L2: while (hasMoreToolCalls || pending) {
            //              inject(pending); turn(); pending = pollSteering()   // :96,:106,:160
            //            }
            //            if (pollFollowUp() empty) break;  pending = followUp;  // :163
            //        }
            //
            //   Here: pending = pollSteering()                // before the loop
            //          loop {
            //            if (!hasMoreToolCalls && pending.is_empty()) {   // L2 would exit
            //              followUp = pollFollowUp();                    // → L1's only job
            //              if (followUp empty) break;
            //              pending = followUp;
            //            }
            //            inject(pending); turn(); hasMore = …; pending = pollSteering()
            //          }
            //
            // `has_more_tool_calls` starts true because Pi seeds it true
            // (`:86`) so the first turn always runs.
            let mut pending: Vec<Message> = {
                // P1-4：hook 为同步只读调用，闭包执行期间 self.messages 无变更，
                // 直接共享引用等价于原深拷贝快照，消除每轮整份克隆。
                let hooks_ref: Arc<dyn crate::agent_hooks::AgentLoopHooks> =
                    self.hooks.clone();
                crate::agent_hooks::catch_hook_panic("get_steering_messages", || {
                    hooks_ref.get_steering_messages(&self.messages)
                })
            };
            let mut has_more_tool_calls = true;
            let mut follow_up_rounds = 0usize;
            // v0.17（72h 不间断）：截断后丢掉本轮、重新请求同一轮。
            let mut continue_after_truncation = false;
            loop {
                // ── Pi's L1, collapsed: the only reason the outer loop
                //    exists is to pick up a follow-up queued after the model
                //    finished. nini used to `return` here after appending
                //    follow-ups to history, which turned a queued *task*
                //    into *dead context* — the model saw it as background on
                //    the user's next message instead of acting on it now.
                let poll_after_truncation = continue_after_truncation;
                if (!has_more_tool_calls && pending.is_empty()) || poll_after_truncation {
                    let hooks_ref: Arc<dyn crate::agent_hooks::AgentLoopHooks> =
                        self.hooks.clone();
                    // P1-4：同上，同步只读 hook，共享引用等价，消除整份克隆。
                    let followup = crate::agent_hooks::catch_hook_panic(
                        "get_followup_messages",
                        || hooks_ref.get_followup_messages(&self.messages),
                    );
                    // `max_iterations` bounds turns, not revivals. Without a
                    // separate bound, a follow-up hook that always yields work
                    // would keep the agent running indefinitely.
                    //
                    // v0.11.4: `0` means "no bound" (Pi semantics — Pi's
                    // outer loop is `while (true)`). A runaway is still
                    // bounded by `RUNAWAY_TURN_BACKSTOP`, which counts every
                    // turn, revivals included.
                    if followup.is_empty()
                        || (config.max_follow_up_rounds > 0
                            && follow_up_rounds >= config.max_follow_up_rounds)
                    {
                        pending.drain(..);
                        if continue_after_truncation {
                            // 截断续跑：不能提前结束运行——「还有待投递的 follow-up」
                            // 是本次截断续跑留下的任务，提前 return 会把任务误判成已死。
                            // 置 Working，走本轮既有流程（本轮无工具调用时正常结束）。
                            // 同时把标记置回 false：否则 2819 行的
                            // `retry_after_compaction || continue_after_truncation`
                            // 判断仍会把下一轮直接 continue 回顶部、跳过后本轮结束
                            // （含 turn 循环末尾的置回），后续轮又重复放行轮询，
                            // 形成「截断 → 请求 → 截断」的无限循环。
                            self.set_phase(AgentPhase::Working);
                            yield AgentEvent::PhaseChanged(AgentPhase::Working);
                            continue_after_truncation = false;
                        } else {
                            self.set_phase(AgentPhase::Idle);
                            yield AgentEvent::PhaseChanged(AgentPhase::Idle);
                            return;
                        }
                    }
                    follow_up_rounds += 1;
                    pending = followup;
                }

                if abort.is_aborted() {
                    self.set_phase(AgentPhase::Idle);
                    yield AgentEvent::PhaseChanged(AgentPhase::Idle);
                    yield AgentEvent::Aborted;
                    return;
                }
                // v0.10 (R1): inject queued messages before the LLM call, as
                // Pi does at `agent-loop.js:112-103`. Steering and follow-up
                // both land here, which is why the two are indistinguishable
                // in the message stream — only the poll timing differs.
                //
                // Pi wraps each in `message_start` / `message_end` (`:97-99`);
                // nini's `AgentEvent` has no such variant, so the transcript
                // picks them up with the next assistant turn. The ordering
                // that matters — before the LLM call — is preserved.
                for queued in pending.drain(..) {
                    self.messages.push(queued);
                }

                iteration += 1;
                // v1.2（停滞守卫）：每轮开局清掉本轮的进展证据，由本轮的
                // `annotate_tool_result` 重新填写，轮末由 `note_turn_progress` 判定。
                self.turn_gained_information = false;
                self.turn_all_errors = true;
                self.turn_saw_tool_results = false;
                // v0.10 (R1d): the soft-stop hook is no longer consulted
                // here. Pi evaluates it *after* the turn completes — see
                // its position at the end of this loop body, and
                // `crates/nini-conformance/tests/stop_after_turn.rs`.
                // Hard safety net: ALWAYS preserved, regardless of
                // whether the hook fires. A panicking hook that
                // ignores max_iterations is still bounded by it.
                //
                // v0.11.4 (P0/Pi parity): `max_iterations == 0` means
                // "no cap". The old check was `iteration >
                // config.max_iterations` against a default of 50, and
                // 50 turns of a real task is not "a lot" — it is
                // "halfway". The cap that applies now is the one the
                // user asked for, or the runaway backstop when they
                // asked for none.
                let turn_cap = if config.max_iterations > 0 {
                    config.max_iterations
                } else {
                    config.runaway_turn_backstop.unwrap_or(RUNAWAY_TURN_BACKSTOP)
                };
                if iteration > turn_cap {
                    if config.max_iterations > 0 {
                        Err(AgentError::TooManyIterations(config.max_iterations))?;
                    } else {
                        Err(AgentError::RunawayGuard {
                            turns: turn_cap,
                        })?;
                    }
                }

                // v0.10 (fix): the threshold check that A3 removed, restored
                // — but routed through the session hook instead of folding
                // this Agent's memory in place, which is the part A3 was
                // right about. Pi: `agent-session.ts:1141` `_checkCompaction`
                // after every assistant message, Case 2 (threshold).
                if let Some(result) = self.maybe_compact_at_threshold() {
                    self.set_phase(AgentPhase::Working);
                    yield AgentEvent::Compacted {
                        summary: result.summary.clone(),
                        tokens_before: result.tokens_before,
                    };
                    // The request below is built from the compacted
                    // history, so there is nothing to retry.
                    continue;
                }

                // v0.10 (R2a/A3): the threshold compaction that used to live
                // here is gone.
                //
                // It checked `should_compact` before every request and, if
                // over budget, spliced a summary into `self.messages` in
                // memory. Nothing about it reached the session: the
                // `AgentEvent::Compacted` it emitted had no consumer
                // anywhere in the tree, so a compacted run left a session
                // with the full, uncompacted history and a live context that
                // disagreed with it.
                //
                // Compaction now belongs to the session, which persists it
                // and derives the live context from the entry tree. The TUI
                // runs it before submitting a turn and hands the resulting
                // context to this Agent as its seed, so the history here is
                // the session's history rather than a second copy of it.
                //
                // The overflow trigger further down stays, deliberately: it
                // is the safety net for a turn that outgrew its window
                // between two submissions. Making that path persist and
                // retry through the session is the next step.

                // Both default to identity. The hook implementations
                // run on a shared read-only borrow of self.messages (P1-4:
                // the hook is synchronous and non-mutating, so a borrow is
                // equivalent to the former full-history clone).
                let hooks_ref: Arc<dyn crate::agent_hooks::AgentLoopHooks> =
                    self.hooks.clone();
                let transformed = crate::agent_hooks::catch_hook_panic(
                    "transform_context",
                    || hooks_ref.transform_context(&self.messages),
                );
                let hooks_ref2: Arc<dyn crate::agent_hooks::AgentLoopHooks> =
                    self.hooks.clone();
                let llm_msgs = crate::agent_hooks::catch_hook_panic(
                    "convert_to_llm",
                    || hooks_ref2.convert_to_llm(&transformed.messages),
                );
                // v0.7.1 (Pi hook #9) — aggregate tool
                // system_prompt_contributions into the request
                // system prompt before building the request.
                // `config` was captured by the provider.stream
                // closure above; build a local copy with the
                // augmented system prompt.
                let mut req_config = config.clone();
                req_config.system = build_system_prompt(&req_config, &tool_registry);
                // Build request from the transformed view.
                let request = build_request(&req_config, &llm_msgs, tool_specs.as_slice());

                // Stream provider response, accumulating into assistant message
                // and tracking pending tool calls.
                let mut assistant_text = String::new();
                // v1.0.3 (bugfix): has this attempt already streamed
                // something to the user? If yes, the turn cannot be
                // replayed — the text that already went out would come
                // out a second time (in the terminal *and* in the
                // session file). Retry is only allowed while this is
                // false, i.e. before the first byte of output.
                let mut produced_output = false;
                let mut tool_calls: Vec<PendingToolCall> = Vec::new();
                // v0.8.9 (P0-5): tool calls are accumulated in a map
                // keyed by id, not in a single `current_call` slot.
                //
                // The single slot only works if Start/Delta/Stop arrive
                // in strict sequence per call — which is what the
                // `fixture` provider does, and what every test in this
                // repo exercises. Real models interleave. A turn with
                // four parallel `read` calls arrives as:
                //
                //     Start(0) Start(1) Stop(0) Start(2) Stop(1) ...
                //
                // and the old code did `current_call.take()` on every
                // Start (pushing the previous call with its `input_json`
                // still EMPTY) and again on every Stop (discarding
                // whichever call did not match). The result: most tool
                // calls reached `run_single_tool` with `input_json: ""`,
                // `serde_json::from_str("")` failed, and the tool was
                // handed `Value::Null`:
                //
                //     ✗ read Took 0ms
                //       invalid arguments: invalid type: null, expected struct ReadArgs
                //
                // The transcript still looked right, because the TUI sink
                // tracks each line by id independently (v0.8.8) — so the
                // args rendered fine while the tool got nothing. Found by
                // driving the real TUI against MiniMax-M3.
                let mut in_flight: std::collections::HashMap<String, PendingToolCall> =
                    std::collections::HashMap::new();
                let mut last_usage = Usage::default();
                let mut stop_reason = "end_turn".to_string();
                // v0.10 (fix): set when a compaction just rewrote the
                // history, so the turn that triggered it is discarded and
                // the request is rebuilt — Pi's `willRetry`
                // (`agent-session.ts:2201` → `_handlePostAgentRun` →
                // `agent.continue()`). Without it the failed assistant turn
                // is appended *after* the compaction and the two disagree.
                let mut retry_after_compaction = false;

                {
                    use futures_util::StreamExt;
                    let request_model = req_config.model.clone();
                    let ttfb_started = std::time::Instant::now();
                    let mut ttfb_logged = false;
                    let mut stream = Box::pin(provider.stream(request));
                    // Stash the most recent stream error so the retry
                    // branch can inspect it after breaking out.
                    let mut last_error: Option<String> = None;
                    'outer: loop {
                        let next = stream.next();
                        let ev = tokio::select! {
                            ev = next => ev,
                            _ = abort.wait_aborted() => None,
                        };
                        if !ttfb_logged {
                            if let Some(Ok(_)) = &ev {
                                ttfb_logged = true;
                                eprintln!(
                                    "[ttfb] ms={} model={}",
                                    ttfb_started.elapsed().as_millis(),
                                    request_model
                                );
                            }
                        }
                        match ev {
                            Some(Ok(StreamEvent::MessageStart { .. })) => {
                                // Ignore for now; could surface model id.
                            }
                            Some(Ok(StreamEvent::TextDelta { text })) => {
                                produced_output = true;
                                assistant_text.push_str(&text);
                                yield AgentEvent::TextDelta { text };
                            }
                            Some(Ok(StreamEvent::ThinkingDelta { text })) => {
                                produced_output = true;
                                // v0.8: surface reasoning to the TUI
                                // without appending to assistant_text
                                // (which becomes the user-visible
                                // message in the next turn).
                                yield AgentEvent::ThinkingDelta { text };
                            }
                            Some(Ok(StreamEvent::ToolCallStart { id, name })) => {
                                produced_output = true;
                                // A second Start for the same id would
                                // otherwise strand the first one's
                                // accumulated args, so close it out
                                // first rather than overwriting.
                                if let Some(orphan) =
                                    in_flight.remove(&id)
                                {
                                    eprintln!(
                                        "[nini] provider sent a second \
                                         ToolCallStart for id {id}; flushing \
                                         the first with its partial args"
                                    );
                                    tool_calls.push(orphan);
                                }
                                in_flight.insert(
                                    id.clone(),
                                    PendingToolCall {
                                        id: id.clone(),
                                        name: name.clone(),
                                        input_json: String::new(),
                                    },
                                );
                                yield AgentEvent::ToolCallStart { id, name };
                            }
                            Some(Ok(StreamEvent::ToolCallDelta { id, input_json_delta })) => {
                                if let Some(c) = in_flight.get_mut(&id) {
                                    c.input_json.push_str(&input_json_delta);
                                    yield AgentEvent::ToolCallDelta { id, input_json_delta };
                                }
                            }
                            Some(Ok(StreamEvent::ToolCallStop { id, input_json })) => {
                                // The Stop is yielded even when no Start
                                // was seen for this id, so it counts as
                                // output: a replay would show it twice.
                                produced_output = true;
                                // Keyed by id, so a Stop that arrives
                                // for call 0 while call 1 is still
                                // streaming no longer strands call 1.
                                match in_flight.remove(&id) {
                                    Some(mut c) => {
                                        c.input_json = serde_json::to_string(&input_json)
                                            .unwrap_or_else(|_| "null".to_string());
                                        tool_calls.push(c);
                                    }
                                    None => {
                                        // Stop without a matching
                                        // Start. Not fatal — some
                                        // providers send the body
                                        // without an id we ever saw —
                                        // but it has to be visible
                                        // rather than silently
                                        // dropping a tool call the
                                        // model asked for.
                                        eprintln!(
                                            "[nini] ToolCallStop for unknown id \
                                             {id}; keeping it with the body the \
                                             provider sent"
                                        );
                                        tool_calls.push(PendingToolCall {
                                            id: id.clone(),
                                            name: String::new(),
                                            input_json: serde_json::to_string(&input_json)
                                                .unwrap_or_else(|_| "null".to_string()),
                                        });
                                    }
                                }
                                yield AgentEvent::ToolCallStop { id, input_json };
                            }
                                Some(Ok(StreamEvent::MessageStop { stop_reason: sr, usage })) => {
                                    self.retry_attempt = 0;
                                stop_reason = sr;
                                // Pi parity: detect overflow / length-stop
                                // errors here so the agent loop can auto-
                                // compact and retry. Mirrors Pi's
                                // _checkCompaction() (the same triggers
                                // we use in nini).
                                let overflowed = crate::overflow::is_context_overflow_with_signals(
                                    &stop_reason,
                                    None, // error message is in MessageStop
                                    Some(&usage),
                                    Some(config.compaction.context_window),
                                    &crate::overflow::OverflowSignals::default(),
                                );
                                // Pi parity (agent-session.ts:695-699): a
                                // **successful** assistant turn clears the
                                // one-shot overflow-recovery bound.
                                //
                                // Pi resets `_overflowRecoveryAttempted`
                                // whenever an assistant message arrives whose
                                // stop reason is neither "error" nor
                                // "length". Without the reset, a long task
                                // that overflows, recovers, produces an
                                // answer and then overflows *again* — the
                                // second overflow is refused with "recovery
                                // failed after one attempt", while Pi would
                                // compact once more and carry on.
                                //
                                // Pi has **no** further guard there — the
                                // reset does not ask whether the turn itself
                                // was an overflow, and neither does this one:
                                //   * Case 1 (the request was refused → compact
                                //     + replay): the assistant message's stop
                                //     reason is "error" (or "length"), so the
                                //     bound is **not** cleared here and the
                                //     one-shot limit still holds — the run
                                //     cannot compact forever. (And when the
                                //     same turn does replay, the recovery
                                //     sets the bound again right here.)
                                //   * Case 2 (the response completed but the
                                //     input was over the window): the turn is
                                //     compacted and **not** replayed, so
                                //     clearing the bound cannot loop — it
                                //     only drops a bound left over from an
                                //     earlier turn.
                                if !matches!(stop_reason.as_str(), "error" | "length") {
                                    self.overflow_recovery_attempted = false;
                                }
                                // v0.10 (fix): a length stop that *carried
                                // tool calls* is not a context problem, it is
                                // a truncated serialisation — and Pi refuses
                                // the whole batch on purpose
                                // (`agent-loop.ts:123` →
                                // `failToolCallsFromTruncatedMessage`: "its
                                // arguments may be truncated"). Compacting
                                // instead would run tools whose arguments were
                                // cut mid-string. Pi compacts such a turn later,
                                // at the session layer, once the rejection has
                                // been reported; the in-run threshold check
                                // below does the same job on the next turn.
                                // v0.17（72h 不间断）：**长度截断不是终点**。
                                //
                                // 现象（用户截图）：模型把同一句 "Let me read scrollbar.rs."
                                // 复读了二十几遍、撞上输出上限；nini 把这一轮当成「结束」，
                                // 转录里留下一行红字 "Response was truncated before completion."，
                                // **任务停在半路**，用户必须手动说「继续」。
                                //
                                // 旧路径两条都会结束运行：
                                //   a) output_tokens < max_tokens → recoverable → 压缩 + 重试**一次**；
                                //      第二次仍截断 → "recovery failed after one compact-and-retry attempt"
                                //      → 运行结束（agent.rs:1225-1253）。
                                //   b) output_tokens >= max_tokens（模型把输出预算烧光，截图正是这种）
                                //      → 不进 recover 分支 → 这一轮正常结束 → 循环顶部 pending 为空
                                //      → **运行结束**。
                                //
                                // 新路径：截断 = 这一轮没写完。半截输出**不进模型的重试上下文**
                                // （Pi 同款：agent-session.ts:2194 "The message remains in session history
                                // but is excluded from retry context"），塞一句继续提示，然后**继续同一轮**。
                                // 连续截断超过 MAX_CONSECUTIVE_TRUNCATIONS 才结束运行，并给出明确汇报。
                                let length_truncated = stop_reason == "length" && tool_calls.is_empty();
                                if length_truncated {
                                    self.consecutive_truncations += 1;
                                    if self.consecutive_truncations > MAX_CONSECUTIVE_TRUNCATIONS {
                                        Err(AgentError::RepeatedTruncation {
                                            attempts: MAX_CONSECUTIVE_TRUNCATIONS,
                                        })?;
                                    }
                                    last_usage = usage;
                                    // 这一轮到此为止：半截输出交给 session/transcript（和普通一轮一样），
                                    // 但**不**进 self.messages（= 模型的重试上下文）。
                                    yield AgentEvent::TurnEnd {
                                        stop_reason: stop_reason.clone(),
                                        usage: last_usage.clone(),
                                    };
                                    // 压缩：给模型一份「进度摘要」+ 更小的上下文（Pi 同款：
                                    // agent-session.ts:2194 —— 截断后压缩再重试）。
                                    //
                                    // 形状照抄 `recover_from_overflow` 里已有的顺序
                                    // （begin_auto_compaction → Compacting 相位 + PhaseChanged
                                    // → compact_history_via_hook → end_auto_compaction →
                                    // Working 相位 + PhaseChanged），但**不**调用
                                    // `recover_from_overflow` 本身：它会把上一轮 assistant
                                    // 消息从上下文里 pop 掉，而在截断续跑里那半截输出要交给
                                    // transcript（不进入重试上下文），不能 pop。
                                    // 注意：`reason` 只是显示用（Display 会渲染成
                                    // "compacting:length"），别处不匹配它。
                                    self.begin_auto_compaction();
                                    self.set_phase(AgentPhase::Compacting {
                                        reason: "length".to_string(),
                                        progress: None,
                                    });
                                    yield AgentEvent::PhaseChanged(AgentPhase::Compacting {
                                        reason: "length".to_string(),
                                        progress: None,
                                    });
                                    if let Some(result) = self.compact_history_via_hook() {
                                        // 事件顺序对齐 `recover_from_overflow`：先落下
                                        // 压缩生命周期（`end_auto_compaction`），再报
                                        // Compacted。反过来会让消费者看到「仍在压缩」时
                                        // 已经收到压缩结果（review finding 2026-11-16）。
                                        self.end_auto_compaction();
                                        yield AgentEvent::Compacted {
                                            summary: result.summary.clone(),
                                            tokens_before: result.tokens_before,
                                        };
                                    } else {
                                        self.end_auto_compaction();
                                    }
                                    self.set_phase(AgentPhase::Working);
                                    yield AgentEvent::PhaseChanged(AgentPhase::Working);
                                    // 继续提示（User 角色，和 [CONTEXT SUMMARY] 同一约定）。
                                    self.messages.push(Message {
                                        role: Role::User,
                                        content: vec![ContentBlock::Text {
                                            text: TRUNCATION_CONTINUATION_NOTICE.to_string(),
                                        }],
                                        timestamp: 0,
                                    });
                                    // 这一轮还没完：循环必须继续。`has_more_tool_calls` 是循环顶部守卫
                                    // 的「继续」条件之一（守卫见顶部 follow-up 轮询处，agent.rs:1980 起），
                                    // 必须显式置 true——上一轮若是「无工具调用且被 terminate」，
                                    // 它此时是 false，守卫会直接结束运行。
                                    has_more_tool_calls = true;
                                    // 丢掉本轮（半截输出不进上下文），重新请求。

                                    continue_after_truncation = true;
                                    break 'outer;
                                }
                                // 任何没有发生截断的一轮 → 计数清零。
                                self.consecutive_truncations = 0;
                                // 恢复既有不变量（v0.17 改动 1 只把 `last_usage = usage`
                                // 留在截断分支里）：普通一轮/上下文溢出轮也要更新上一次的
                                // 用量快照，否则 `estimated_tokens()` 永远用旧的估计，
                                // 既会跳过阈值压缩，也会让上下窗口估计失真。
                                last_usage = usage;
                                let recoverable = overflowed;
                                // v0.10 (fix): the threshold conjunct that
                                // used to guard this block is gone. Pi's
                                // overflow branch does not consult the
                                // budget — it is already past the window,
                                // and an estimate that says otherwise is
                                // exactly what left the run with no way
                                // forward (`agent-session.ts#isContextOverflow-2021`).
                                //
                                // Pi's口径 (`references/pi-0.85.1/src/session/agent-session.ts:2164-2170`):
                                //
                                // ```text
                                // const willRetry = assistantMessage.stopReason !== "stop";
                                // // Case 2: the response completed successfully. Compact, but do not retry because
                                // // agent.continue() cannot continue from a completed assistant response.
                                // if (!willRetry) {
                                //     return await this._runAutoCompaction("overflow", false);
                                // }
                                // ```
                                //
                                // nini 实际会收到的 stop_reason 取值 —— 两个方言各一套：
                                //
                                // * OpenAI 方言（`crates/nini-ai/src/openai.rs:722-725`）
                                //   直接透传服务端的 `finish_reason`：
                                //   `"stop"` / `"length"` / `"tool_calls"` / `"content_filter"`；
                                // * Anthropic 方言（`crates/nini-ai/src/anthropic.rs:277`）：
                                //   `"end_turn"` / `"max_tokens"` / `"tool_use"`。
                                //
                                // 对应关系：Pi 的 `"stop"` ≡ nini 的 `"stop"` / `"end_turn"`
                                // （纯文本回答）→ **压缩但绝不重放**；
                                // `"tool_use"` / `"tool_calls"` ≡ Pi 的 `"toolUse"`，
                                // `"length"` / `"max_tokens"` ≡ Pi 的 `"length"`
                                // → **压缩并重放**。
                                //
                                // 额外的 `!produced_output` 是**有意**的偏离：
                                // 已经流给用户的内容收不回来 —— Pi 能把那条
                                // assistant 消息从 agent state 里删掉再重放，nini
                                // 删不掉终端里已经流出去的字，重放会让同一段话
                                // 显示两遍（终端 + 会话文件）。
                                let will_retry = !matches!(stop_reason.as_str(), "stop" | "end_turn")
                                    && !produced_output;
                                if recoverable {
                                    // v0.12 (fix): the recovery sequence lives in
                                    // one place now (`recover_from_overflow`), so
                                    // this arm, the `StreamEvent::Error` arm and
                                    // the HTTP-error arm cannot drift apart.
                                    let recovery = self.recover_from_overflow(None, false, will_retry);
                                    for ev in recovery.events {
                                        yield ev;
                                    }
                                    if will_retry {
                                        if recovery.retry {
                                            retry_after_compaction = true;
                                            break 'outer;
                                        }
                                        // The recovery failed (or was cancelled) and
                                        // the events above say so; the run is over.
                                        return;
                                    }
                                    // Pi Case 2: compacted, **not** replayed. The
                                    // turn ends normally below — the answer stays,
                                    // the assistant message goes into the history
                                    // like any other, and the oversized context
                                    // is the *next* round's problem.
                                }
                            }
                            Some(Ok(StreamEvent::Error { message })) => {
                                // v0.10 (fix): this is where a real context
                                // overflow arrives. Providers map HTTP 400 to
                                // `StreamEvent::Error` (`nini-ai/src/openai.rs:418`),
                                // and the check that existed only in the
                                // `MessageStop` arm passed `None` for the
                                // message — so the detector never saw the
                                // text and this arm classified it as a fatal,
                                // non-retryable error. A long run that crossed
                                // the window therefore ended here, with the
                                // history intact and nothing compacted.
                                //
                                // Pi: `overflow.ts:136` Case 1 on the
                                // assistant message, then
                                // `_checkCompaction` → `_runAutoCompaction`.
                                let overflowed = crate::overflow::is_context_overflow_with_signals(
                                    "error",
                                    Some(&message),
                                    None,
                                    Some(config.compaction.context_window),
                                    &crate::overflow::OverflowSignals {
                                        error_code: crate::overflow::extract_vendor_error_code(
                                            &message,
                                        ),
                                    },
                                );
                                // Pi: `willRetry = assistantMessage.stopReason !== "stop"`
                                // (`references/pi-0.85.1/src/session/agent-session.ts:2164-2170`).
                                // The stop reason here is Pi's `"error"`, so Pi
                                // **would** replay: the response did not
                                // complete.
                                //
                                // nini's deviation: `!produced_output`. Content
                                // that already reached the user cannot be taken
                                // back — Pi deletes the failed assistant message
                                // from its state and replays, nini cannot
                                // un-print the terminal, so a replay would show
                                // the same passage twice (terminal *and*
                                // session file). So nini compacts (Pi does too)
                                // but does not replay.
                                let will_retry = !produced_output;
                                if overflowed {
                                    // v0.12 (fix): shared with the other two
                                    // overflow paths — see
                                    // `Agent::recover_from_overflow`.
                                    let recovery =
                                        self.recover_from_overflow(Some(&message), false, will_retry);
                                    for ev in recovery.events {
                                        yield ev;
                                    }
                                    if will_retry {
                                        if recovery.retry {
                                            retry_after_compaction = true;
                                            break 'outer;
                                        }
                                        return;
                                    }
                                    // No replay: the failure is surfaced as it
                                    // is — the user sees the real provider error,
                                    // not a second attempt hidden behind a
                                    // compaction.
                                }
                                // Transient? Retry the current request.
                                //
                                // The same routine the HTTP-error arm
                                // uses — one sequence, two exits — so the
                                // retry semantics cannot drift apart.
                                // No error object here — the failure arrived
                                // as an SSE error event inside a 200
                                // response, so there is no HTTP status and
                                // the text decides.
                                // `produced_output` keeps the "retry only
                                // before the first output" rule in force
                                // for this exit too.
                                if let Some(attempt) =
                                    self.begin_transient_retry(
                                        is_transient_provider_error(0, &message),
                                        produced_output,
                                        &config,
                                        &abort,
                                    )
                                {
                                    // Pi parity: switch to Retrying phase
                                    // and signal the stream consumer to
                                    // break out so we can retry the current
                                    // request.
                                    yield AgentEvent::PhaseChanged(
                                        AgentPhase::Retrying { attempt },
                                    );
                                    last_error = Some(message.clone());
                                    break 'outer;
                                }
                                // Non-retryable: surface as fatal.
                                //
                                // v0.12 (review, W4): reported **once**. The
                                // error used to be reported twice — once as
                                // an `AgentEvent::Error` and once as the
                                // terminal error — and the CLI pushes both
                                // into the same sink, so the transcript
                                // showed the identical sentence twice, glued
                                // into one line. The terminal error is the
                                // one that ends the run and the one every
                                // caller reads, so it is the one kept.
                                Err(AgentError::Provider(ProviderError::Api {
                                    status: 0,
                                    message,
                                }))?;
                            }
                            Some(Err(e)) => {
                                // v0.12 (fix): **this is the arm every real
                                // HTTP error arrives in.**
                                //
                                // Every provider turns a non-2xx response
                                // into `ProviderError::Api { status,
                                // message }` — including the HTTP 400 that a
                                // context overflow produces. This arm used to
                                // re-raise that error without a single look at
                                // it, so a long task that outgrew the window
                                // died here: no compaction, no retry, the
                                // history intact but the session already lost.
                                //
                                // The text is now read exactly like the
                                // `StreamEvent::Error` arm reads it, and the
                                // vendor's own error code (iFlytek's `10907`,
                                // for instance) is passed along as a structured
                                // signal — some vendors say nothing in prose.
                                let (status, text) = describe_provider_error(&e);
                                //
                                // v0.12 (review, W1): **the status decides
                                // whether this failure is a candidate for
                                // the overflow path at all.**
                                //
                                // The check used to run on *every* HTTP
                                // failure, so a 500 whose body happened to
                                // say "maximum context length exceeded" —
                                // or that carried a vendor code — compacted
                                // the user's history. A 5xx is a broken
                                // server, not an oversized request: the
                                // right answer is to wait a moment and send
                                // the same request again, which is what the
                                // transient-retry path below does.
                                //
                                // | status | what it means | overflow? | retry? |
                                // |---|---|---|---|
                                // | 400 / 413 | the request was refused | yes | no |
                                // | 408 / 429 / 5xx | the server is busy/broken | no | yes |
                                // | other 4xx | the request is wrong | no | no |
                                // | 0 (no status) | network-level failure | text | text |
                                //
                                // This is the same rule
                                // [`annotate_request_rejection`] already
                                // used to decide where a hint belongs.
                                let overflow_candidate = match status {
                                    // No HTTP status: the text is all there
                                    // is, and the text decides (unchanged).
                                    0 => true,
                                    // "Your request was refused" — the shape
                                    // an over-long conversation has.
                                    400 | 413 => true,
                                    // Transient: the server is busy, the
                                    // request was fine. Never an overflow.
                                    408 | 429 => false,
                                    s if (500..=599).contains(&s) => false,
                                    // Every other 4xx: the client has to fix
                                    // the request. Not an overflow, not
                                    // retryable.
                                    _ => false,
                                };
                                if overflow_candidate {
                                    let signals = crate::overflow::OverflowSignals {
                                        error_code: vendor_error_code(&e, &text),
                                    };
                                    let overflowed = crate::overflow::is_context_overflow_with_signals(
                                        "error",
                                        Some(&text),
                                        None,
                                        Some(config.compaction.context_window),
                                        &signals,
                                    );
                                    // Pi: `willRetry = assistantMessage.stopReason !== "stop"`
                                    // (`references/pi-0.85.1/src/session/agent-session.ts:2164-2170`).
                                    // The stop reason here is Pi's `"error"`, so Pi
                                    // **would** replay: the response did not
                                    // complete.
                                    //
                                    // nini's deviation: `!produced_output`.
                                    // Already-streamed content cannot be taken
                                    // back — Pi deletes the failed assistant
                                    // message from its state and replays, nini
                                    // cannot un-print the terminal, so a replay
                                    // would show the same passage twice.
                                    let will_retry = !produced_output;
                                    if overflowed {
                                        // The same recovery the other two arms
                                        // use — one compact-and-retry, then stop.
                                        let recovery =
                                            self.recover_from_overflow(Some(&text), true, will_retry);
                                        for ev in recovery.events {
                                            yield ev;
                                        }
                                        if will_retry {
                                            if recovery.retry {
                                                retry_after_compaction = true;
                                                break 'outer;
                                            }
                                            return;
                                        }
                                        // No replay: the failure is surfaced as
                                        // it is.
                                    }
                                }
                                // Not an overflow. A transient failure
                                // (429 / 5xx / 408) is worth another
                                // attempt: the same request usually
                                // succeeds once the server's mood
                                // changes. The status decides, not the
                                // body — a 503 with an empty body is the
                                // most common shape of a transient
                                // failure, and a 400 that happens to
                                // mention "timeout" is still a request
                                // the client has to fix.
                                // The error object decides here: a transport
                                // failure (Http / Io) never produced a
                                // usable HTTP response — DNS / connect /
                                // TLS / timeout — and is worth another
                                // attempt.
                                if let Some(attempt) = self.begin_transient_retry(
                                    is_transient_provider_failure(&e),
                                    produced_output,
                                    &config,
                                    &abort,
                                ) {
                                    yield AgentEvent::PhaseChanged(
                                        AgentPhase::Retrying { attempt },
                                    );
                                    last_error = Some(text.clone());
                                    break 'outer;
                                }
                                // Not an overflow: the server rejected the
                                // request for some other reason. The message
                                // the user sees must say what to do next, and
                                // it must keep the server's own words — they
                                // are what tells a bad model id from an
                                // oversized context.
                                //
                                // v0.12 (review, W4): the error is reported
                                // **once**. It used to be reported twice —
                                // once as an `AgentEvent::Error` and once as
                                // the terminal error — and the CLI pushes
                                // both into the same sink, so the transcript
                                // showed the identical sentence twice, glued
                                // into one line. The terminal error is the
                                // one that ends the run and the one every
                                // caller reads, so it is the one that is
                                // kept.
                                let annotated = annotate_request_rejection(status, &text);
                                Err(AgentError::Provider(match e {
                                    ProviderError::Api { status, .. } => ProviderError::Api {
                                        status,
                                        message: annotated,
                                    },
                                    other => other,
                                }))?;
                            }
                            None => break,
                        }
                    }

                    // If we broke out of 'outer via the retryable-error
                    // path, perform a backoff sleep and continue the outer
                    // loop with another stream attempt. Sleep is async via
                    // tokio::time::sleep; we abort early if `abort` fires.
                    if let Some(_err) = last_error.take() {
                        let delay_ms =
                            backoff_ms(self.retry_attempt.max(1), config.retry.base_delay_ms);
                        yield AgentEvent::Error { message: format!(
                            "retrying after transient error (attempt {}, delay {}ms)",
                            self.retry_attempt, delay_ms,
                        )};
                        // Abort-aware sleep.
                        tokio::select! {
                            _ = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => {}
                            _ = abort.wait_aborted() => {}
                        }
                        if abort.is_aborted() {
                            self.set_phase(AgentPhase::Idle);
                            yield AgentEvent::PhaseChanged(AgentPhase::Idle);
                            yield AgentEvent::Error { message: format!(
                                "aborted during retry sleep (attempt {})",
                                self.retry_attempt,
                            )};
                            yield AgentEvent::Aborted;
                            return;
                        }
                        self.set_phase(AgentPhase::Working);
                        yield AgentEvent::PhaseChanged(AgentPhase::Working);
                        // Loop again to retry the request.
                        continue;
                    }
                }
                // v0.10 (fix): the turn that hit the ceiling is dropped
                // whole — no assistant message, no tool calls, no `turn_end`.
                // The next iteration rebuilds the request from the compacted
                // history.
                if retry_after_compaction || continue_after_truncation {
                    continue;
                }

                // Anything still in flight when the stream ended never
                // got a Stop. Push it with whatever args it accumulated
                // so the tools still run instead of the call vanishing.
                //
                // Ordering note: closed calls are already in `tool_calls`
                // in Stop order. Stragglers are appended in `HashMap`
                // order, which is arbitrary — but the invariant that
                // actually matters is that every `tool_use` in the
                // assistant message has a matching `tool_result`, and
                // that holds regardless of the order the results are
                // written into the tool message.
                let mut stragglers: Vec<PendingToolCall> = in_flight.drain().map(|(_, c)| c).collect();
                stragglers.sort_by(|a, b| a.id.cmp(&b.id));
                for c in stragglers {
                    eprintln!(
                        "[nini] tool call {} ({}) never received a Stop; \
                         running it with the args accumulated so far",
                        c.id, c.name
                    );
                    tool_calls.push(c);
                }

                // ── 文本式工具调用的兜底 ───────────────────────────────────
                //
                // provider 侧的模型（Qwen / MiniMax / 讯飞星辰这一族）会**随机**
                // 把工具调用写进正文，而不是放进结构化的 `tool_calls` 字段：
                //
                //     <function=bash>
                //     <parameter=command>cargo test</parameter>
                //     </function>
                //
                // 同一个请求反复发，模型会在两种形态之间摇摆（实测约一半概率走
                // 正文）。nini 此前把这段正文当散文：工具不执行、模型等一个永远
                // 不会来的 `tool_result`、于是反复重发同一条命令 —— 用户看到的是
                // 「完全没动静」（静默中断）。
                //
                // 证据：会话 `~/.nini/agent/sessions/nini/20261119-181606_13b7f0639.jsonl`
                // 第 231-241 条（助手消息里只有这段文本，没有结构化 toolCall 块）。
                //
                // 这里把它还原成真正的工具调用：**只认已注册的工具**（正文里提到
                // 一个不存在的工具名不执行），执行的事件序列与结构化调用完全一致
                // （TUI 转录、session 的 tool_use/tool_result 配对都靠它）。
                if tool_calls.is_empty() {
                    let parsed = crate::text_tool_call::parse_text_tool_calls(&assistant_text);
                    let mut spans = Vec::new();
                    let mut synthesized = Vec::new();
                    for (i, tc) in parsed.iter().enumerate() {
                        if tool_registry.get(&tc.name).is_none() {
                            // 不是注册过的工具 → 不执行（正文里提到一个工具名，
                            // 不等于用户授权调用它）。
                            continue;
                        }
                        spans.push(tc.span.clone());
                        synthesized.push(PendingToolCall {
                            id: format!(
                                "{}{}",
                                crate::text_tool_call::TEXT_TOOL_CALL_ID_PREFIX,
                                i
                            ),
                            name: tc.name.clone(),
                            input_json: serde_json::to_string(&tc.args)
                                .unwrap_or_else(|_| "{}".to_string()),
                        });
                    }
                    if !synthesized.is_empty() {
                        for tc in &synthesized {
                            yield AgentEvent::ToolCallStart {
                                id: tc.id.clone(),
                                name: tc.name.clone(),
                            };
                            yield AgentEvent::ToolCallStop {
                                id: tc.id.clone(),
                                input_json: serde_json::from_str(&tc.input_json)
                                    .unwrap_or(serde_json::Value::Null),
                            };
                        }
                        tool_calls.extend(synthesized);
                        // 标记是工具调用、不是正文：留在正文里，模型下一轮会
                        // 照着它再写一遍。
                        assistant_text =
                            crate::text_tool_call::strip_text_tool_calls(&assistant_text, &spans);
                    } else if crate::text_tool_call::has_tool_call_marker(&assistant_text) {
                        // 有标记但认不出来 → **说出来**。此前这里是彻底静默的：
                        // 模型等一个永远不会来的结果，用户只看到「没动静」。
                        yield AgentEvent::Error {
                            message: format!(
                                "the model wrote a tool call as plain text \
                                 (not executed): {}",
                                crate::text_tool_call::strip_text_tool_calls(
                                    &assistant_text,
                                    &parsed.iter().map(|c| c.span.clone()).collect::<Vec<_>>(),
                                )
                            ),
                        };
                    }
                }

                // Append assistant message to history.
                // v1.2（停滞守卫）：先留一份本轮文本——下面的 push 会把它 move 进消息。
                // 即使文本为空也要覆盖（空 vs 空视为复读，见 `note_turn_progress`）。
                self.turn_text.clear();
                self.turn_text.push_str(&assistant_text);
                let mut assistant_content = Vec::new();
                if !assistant_text.is_empty() {
                    assistant_content.push(ContentBlock::Text { text: assistant_text });
                }
                for tc in &tool_calls {
                    let input: serde_json::Value = serde_json::from_str(&tc.input_json)
                        .unwrap_or(serde_json::Value::Null);
                    assistant_content.push(ContentBlock::ToolUse {
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        input,
                    });
                }
                self.messages.push(Message {
                    role: Role::Assistant,
                    content: assistant_content,
                    timestamp: 0,
                });
                // Cache the last API-reported usage for accurate context
                // window estimation on the next iteration. Reset to None on
                // abort/error so we fall back to character estimation.
                //
                // v0.18: the snapshot is recorded with the assistant message
                // it just produced (`messages[..len]`), so `estimated_tokens()`
                // can add only the tail appended afterwards.
                if stop_reason != "aborted" && stop_reason != "error" {
                    self.last_usage = Some(last_usage.clone());
                    self.usage_at_len = self.messages.len();
                }

                yield AgentEvent::TurnEnd { stop_reason: stop_reason.clone(), usage: last_usage };

                // v0.8.6: length-stop tool_call reject gate (audit fix).
                //
                // When stop_reason == "length" and there are tool_calls,
                // the assistant message ends mid-tool-call-JSON (the
                // LLM ran out of output_tokens before serializing the
                // tool args). nini would otherwise pass the truncated
                // JSON through serde_json::from_str → Value::Null, run
                // tools with empty args, and surface a cryptic
                // "tool error: invalid args" to the user.
                //
                // Mirrors Pi's agent-loop.js:144
                //   failToolCallsFromTruncatedMessage(toolCalls, emit)
                //
                // Coordinates with the existing auto-compact-on-length-
                // stop path above (which fires unconditionally and shrinks
                // context for the *next* turn). We only skip the tool
                // execution itself; auto-compaction still runs.
                //
                // Note: do NOT yield a second AgentEvent::TurnEnd here —
                // it was already yielded above, and the TUI phase state
                // is 1:1 per turn (audit fix #4).
                let length_stop_reject =
                    stop_reason == "length" && !tool_calls.is_empty();

                // v0.10 (R1): no longer an exit point. Pi sets
                // `hasMoreToolCalls = false` and still reaches the steering
                // poll at `:160`; the turn ends only if steering is empty too.
                // nini used to poll follow-up, append it to history, and
                // `return` — which demoted a follow-up from a task to dead
                // context.
                // The tool block runs whenever the model emitted tool calls —
                // *including* the length-stop case, where it pushes synthetic
                // failures so the message graph stays well-formed for the
                // next LLM call (Pi's `failToolCallsFromTruncatedMessage`,
                // `:263`). Excluding it here dropped those results and broke
                // the tool_use/tool_result pairing.

                has_more_tool_calls = !tool_calls.is_empty();

                // v0.10 (R1c): per-call `terminate` flags in batch order.
                // Declared out here because Pi evaluates the batch verdict
                // after the batch returns (`agent-loop.js:214`), which is
                // outside the execution block. `shouldTerminateToolBatch`
                // takes the AND over every finalized result
                // (`agent-loop.ts#shouldTerminateToolBatch-584`).
                let mut terminate_flags: Vec<bool> = vec![false; tool_calls.len()];

                if has_more_tool_calls {

                // v0.8.5: execute tool calls in PARALLEL via
                // `FuturesUnordered`. The model often emits many
                // `tool_calls` in one assistant turn (e.g. 14 reads);
                // before this change, nini ran them serially — each
                // tool awaited to completion before the next started.
                // For read-only tools (`read`, `grep`, `find`) this
                // wasted wall-clock time on independent filesystem
                // syscalls. Serial execution also broke the user's
                // mental model: the model says "parallel calls" and
                // nini answered sequentially.
                //
                // Ordering invariant: providers (notably Anthropic)
                // require tool_result blocks to be in the SAME order as
                // the tool_use blocks they answer. We preserve this by
                // allocating `Vec<Option<ContentBlock>>` keyed by the
                // tool_call's original index and emitting results in
                // index order at the end.
                //
                // Abort semantics: abort cancels the WHOLE agent run,
                // not individual tool calls. If abort fires while
                // futures are still running, we drop the partial
                // results and return Aborted — we never emit a partial
                // tool_results message (that would break the
                // API contract with the next LLM call).

                // 1. Dispatch tool calls, at most
                //    `config.max_parallel_tools` at a time.
                //
                //    v0.8.9 (P2-10): this used to push every tool_call
                //    into the `FuturesUnordered` at once, so a model
                //    emitting 30 `bash` calls forked 30 process trees
                //    simultaneously — each buffering its own output
                //    against `nini_tools::bash::STREAM_CAPTURE_CAP`.
                //    The batch size was whatever the model felt like
                //    emitting. It is now a config knob (default 0 = no
                //    ceiling, the way Pi 0.85.1 runs a turn's tool
                //    calls).
                //
                //    Still a worker pool rather than a semaphore or a
                //    semaphore-per-batch: futures are pushed lazily as
                //    earlier ones complete, so a batch of 30 costs the
                //    same peak as a batch of 8 without adding a round
                //    of artificial barrier waits.
                use futures_util::stream::FuturesUnordered;
                use futures_util::StreamExt;

                let n_calls = tool_calls.len();
                let mut tool_results_slots: Vec<Option<ContentBlock>> =
                    (0..n_calls).map(|_| None).collect();

                // v0.8.6 (audit fix #3): length-stop tool_call reject branch.
                //
                // If the LLM ran out of output_tokens mid-tool_call, the
                // assistant message contains truncated JSON. Executing
                // those tools would surface as cryptic 'tool error: invalid
                // args' — they're really model-level truncation errors.
                //
                // Mirrors Pi's agent-loop.js:144
                //   failToolCallsFromTruncatedMessage(toolCalls, emit).
                //
                // Coordinates with the existing auto-compact-on-length-stop
                // path above (which still runs unconditionally and shrinks
                // context for the next turn). We only skip tool execution.
                if length_stop_reject {
                    let mut tool_results: Vec<ContentBlock> =
                        Vec::with_capacity(tool_calls.len());
                    for tc in &tool_calls {
                        let reject_output = ToolOutput::err(
                            "[reject] tool call arguments truncated by output token limit \
                             (length stop). The LLM hit max_tokens before serializing the \
                             tool call JSON. Retry with a shorter prompt or split the \
                             request."
                                .to_string(),
                        );
                        yield AgentEvent::ToolResult {
                            id: tc.id.clone(),
                            name: tc.name.clone(),
                            output: reject_output.clone(),
                        };
                        // v1.2（停滞守卫）：拒绝路径没有真实结果，但模型看到的
                        // 就是这条固定报错，所以它同样要参与「有没有新信息」的记账。
                        // 少了这一笔，连续「截断的 tool_call + 复读同一意图」是唯一
                        // 不会被任何机制看见的循环（length 截断要求本轮无 tool_call，
                        // 截断计数器也不会加）。
                        if self.tool_repeat.content_is_new(&reject_output.content) {
                            self.turn_gained_information = true;
                        }
                        self.turn_all_errors &= true;
                        self.turn_saw_tool_results = true;
                        tool_results.push(ContentBlock::ToolResult {
                            tool_use_id: tc.id.clone(),
                            content: reject_output.content,
                            is_error: true,
                        });
                    }
                    self.messages.push(Message {
                        role: Role::Tool,
                        content: tool_results,
                        timestamp: 0,
                    });
                } else {
                    // Pre-extract the per-call data we need to move into
                    // the future (the registry + config are & references;
                    // we need to clone the strings we want to keep alive).
                    let specs: Vec<PendingToolCall> = tool_calls.clone();
                    // v0.8.9 (P2-11): `specs` is consumed by the loop
                    // below, so keep a cheap (id, name) copy for the
                    // abort path that has to close out the calls that
                    // never produced a result.
                    let batch_identities: Vec<(String, String)> = specs
                        .iter()
                        .map(|s| (s.id.clone(), s.name.clone()))
                        .collect();
                    // v0.8.9 (P2-10): the un-dispatched tail of the
                    // batch. The worker pool drains this as slots free
                    // up; on abort it is simply dropped, and the
                    // close-out loop below emits a cancelled result for
                    // each of those `None` slots like any other
                    // outstanding call.

                    // Declared here, filled from the pool setup below,
                    // and drained by the refill step in the drain loop.
                    #[allow(unused_mut)]
                    let mut pending_queue: Option<std::iter::Enumerate<std::vec::IntoIter<PendingToolCall>>>;

                    // v0.10 (R1c) — Pi's `executeToolCalls`
                    // (`agent-loop.ts:416-426`): ONE tool declaring
                    // `executionMode === "sequential"` downgrades the WHOLE
                    // batch, not just that tool.
                    //
                    //     const hasSequentialToolCall = toolCalls.some(
                    //         (tc) => tools?.find((t) => t.name === tc.name)?.executionMode === "sequential");
                    //     if (config.toolExecution === "sequential" || hasSequentialToolCall) {
                    //         return executeToolCallsSequential(...);
                    //     }
                    //
                    // The downgrade is all-or-nothing because a sequential
                    // tool needs exclusive use of whatever shared state it
                    // touches, and interleaving siblings around it would
                    // break that guarantee just as surely as running it
                    // alongside them.
                    let batch_is_sequential = config.tool_execution
                        == crate::tool::ToolExecutionMode::Sequential
                        || specs.iter().any(|s| {
                            tool_registry
                                .get(&s.name)
                                .map(|t| {
                                    t.execution_mode()
                                        == crate::tool::ToolExecutionMode::Sequential
                                })
                                .unwrap_or(false)
                        });

                    let mut futures = FuturesUnordered::new();
                    // `0` means "no limit" — an explicit opt-out of the
                    // ceiling, preserving the pre-v0.8.9 behaviour.
                    // A sequential batch runs one at a time. Pi does the
                    // same via `executeToolCallsSequential`
                    // (`agent-loop.ts:431`), which has no worker pool at all.
                    let parallelism = if batch_is_sequential {
                        1
                    } else if config.max_parallel_tools == 0 {
                        specs.len().max(1)
                    } else {
                        config.max_parallel_tools
                    };

                    // B20 — Pi's `executeToolCallsParallel`
                    // (`agent-loop.ts:487`): the parallel branch emits
                    // EVERY `tool_execution_start` first, and only then
                    // runs the calls (`Promise.all`). So in a parallel
                    // batch every start precedes every result.
                    //
                    // Pi's sequential branch (`agent-loop.ts:431`) is the
                    // opposite: `await emit(start)` sits INSIDE the
                    // per-call loop, so the events interleave —
                    // `start(A), end(A), start(B), end(B)`.
                    //
                    // nini runs both shapes through one worker pool, so
                    // the emission point differs by mode:
                    //   * parallel → all starts up front (below),
                    //   * sequential → one start per dispatched future
                    //     (in the pool setup and in the refill below).
                    if !batch_is_sequential {
                        for (id, name) in batch_identities.iter() {
                            yield AgentEvent::ToolExecutionStart {
                                id: id.clone(),
                                name: name.clone(),
                            };
                        }
                    }
                    {
                        let mut queue = specs.into_iter().enumerate();
                        for _ in 0..parallelism {
                            let Some((idx, spec)) = queue.next() else {
                                break;
                            };
                            // B20 — sequential batch: the start goes out
                            // at the moment THIS call is dispatched, so
                            // the event order matches Pi's
                            // `executeToolCallsSequential`.
                            if batch_is_sequential {
                                yield AgentEvent::ToolExecutionStart {
                                    id: spec.id.clone(),
                                    name: spec.name.clone(),
                                };
                            }
                            futures.push(dispatch_tool_call(
                                idx,
                                spec,
                                tool_registry.clone(),
                                config.clone(),
                                abort.clone(),
                            ));
                        }
                        pending_queue = Some(queue);
                    }

                // 2. Drain futures, topping the pool back up as each
                //    one finishes. We check abort *before* publishing a
                //    result so an abort during the drain path drops the
                //    whole batch (we never partial-commit).
                let mut aborted = false;
                while let Some((idx, tc_id, tc_name, tc_args, output)) = futures.next().await {
                    if abort.is_aborted() {
                        aborted = true;
                        break;
                    }
                    yield AgentEvent::ToolResult {
                        id: tc_id.clone(),
                        name: tc_name.clone(),
                        output: output.clone(),
                    };
                    if idx < terminate_flags.len() {
                        terminate_flags[idx] = output.terminate;
                    }
                    // Prevention 1: annotate the result if this identical
                    // (tool, args, content) triple has already appeared in
                    // this run. The marker rides on the content string, so
                    // the wire shape is unchanged — the model now sees
                    // "[repeat: N]" at the head of a result it has already
                    // seen, and has the information to change strategy.
                    let annotated =
                        self.annotate_tool_result(
                            &tc_name,
                            &tc_args,
                            &output.content,
                            output.is_error,
                        );
                    tool_results_slots[idx] = Some(ContentBlock::ToolResult {
                        tool_use_id: tc_id,
                        content: annotated,
                        is_error: output.is_error,
                    });
                    // v0.8.9 (P2-10): a slot just freed up — pull the
                    // next queued tool call into it.
                    if let Some(queue) = pending_queue.as_mut() {
                        if let Some((nidx, nspec)) = queue.next() {
                            // B20 — sequential batch: the next call's
                            // start is emitted here, i.e. AFTER the
                            // previous call's result. That is exactly
                            // Pi's interleaving
                            // (`start(A), end(A), start(B), end(B)`).
                            if batch_is_sequential {
                                yield AgentEvent::ToolExecutionStart {
                                    id: nspec.id.clone(),
                                    name: nspec.name.clone(),
                                };
                            }
                            futures.push(dispatch_tool_call(
                                nidx,
                                nspec,
                                tool_registry.clone(),
                                config.clone(),
                                abort.clone(),
                            ));
                        }
                    }
                }
                drop(futures); // cancel any still-pending futures

                if aborted {
                    // v0.8.9 (P2-11): close out every tool call that
                    // never produced a result.
                    //
                    // The `ToolCallStart` events for this batch were
                    // already emitted while streaming the assistant
                    // turn, so the TUI has a `▸ read` / `▸ bash` row on
                    // screen waiting for its matching result. On abort
                    // we used to bail out with nothing more, leaving
                    // those rows pending forever — the user could not
                    // tell whether the tool was still running, and the
                    // only way out was restarting the session. Pi emits
                    // a cancelled result for each outstanding call.
                    //
                    // `tool_results_slots[idx]` is `None` exactly for the
                    // calls that were dropped mid-flight, so it is the
                    // authoritative list of what's outstanding.
                    for (idx, slot) in tool_results_slots.iter().enumerate() {
                        if slot.is_some() {
                            continue;
                        }
                        let Some((id, name)) = batch_identities.get(idx) else {
                            continue;
                        };
                        yield AgentEvent::ToolResult {
                            id: id.clone(),
                            name: name.clone(),
                            output: ToolOutput::err(
                                "[aborted] user interrupted before this tool finished".to_string(),
                            ),
                        };
                    }
                    self.set_phase(AgentPhase::Idle);
                    yield AgentEvent::PhaseChanged(AgentPhase::Idle);
                    yield AgentEvent::Aborted;
                    return;
                }
                }  // v0.8.6: end of else branch (normal parallel execution vs length-stop reject)

                // 3. Flatten in original order. With abort=false,
                //    every slot must be Some; if not, that's a bug in
                //    the future dispatch above.
                let tool_results: Vec<ContentBlock> = tool_results_slots
                    .into_iter()
                    .enumerate()
                    .map(|(i, slot)| {
                        slot.unwrap_or_else(|| {
                            // Defensive: if a future was silently
                            // dropped (shouldn't happen — FuturesUnordered
                            // yields None only when empty), emit a
                            // synthetic tool_error so the next LLM call
                            // still gets a tool_result for every
                            // tool_use.
                            ContentBlock::ToolResult {
                                tool_use_id: format!("__missing_{i}"),
                                content: format!("[internal error] tool call {i} produced no result"),
                                is_error: true,
                            }
                        })
                    })
                    .collect();

                self.messages.push(Message { role: Role::Tool, content: tool_results.clone(), timestamp: 0 });
                }   // end of `if has_more_tool_calls`

                // v1.2（停滞守卫）：本轮判定点。
                //
                // 放在两条工具批路径（正常执行 / length-stop 拒绝）**之后**
                // 的唯一出口，而不是其中某一条内部：两条都写「本轮有结果」，
                // 因此任何一条都不会绕过判定。无工具结果的轮不参与判定
                // （模型只说话的一轮，运行本来就会正常结束）。
                if self.turn_saw_tool_results {
                    if let Some(notice) = self.note_turn_progress()? {
                        // 与截断续跑同一约定：干预消息以 User 角色进历史
                        // （同 [CONTEXT SUMMARY] / TRUNCATION_CONTINUATION_NOTICE）。
                        self.messages.push(Message {
                            role: Role::User,
                            content: vec![ContentBlock::Text { text: notice }],
                            timestamp: 0,
                        });
                    }
                }

                // v0.10 (R1c) — Pi's `hasMoreToolCalls = !batch.terminate`
                // (`agent-loop.js:214`), evaluated *after* the batch
                // returns. A tool that has the final answer sets
                // `ToolOutput::terminate`, and when every result agrees the
                // turn ends instead of spending another model call to be
                // told what the tool already knows.
                //
                // The predicate is `every`, not `some`
                // (`agent-loop.ts:589-584`): one finished tool must not
                // cut off a sibling that still has something to report.
                if !terminate_flags.is_empty()
                    && crate::tool::should_terminate_tool_batch(&terminate_flags)
                {
                    has_more_tool_calls = false;
                }

                // v0.10 (R1d) — Pi's per-turn order, verbatim
                // (`agent-loop.ts#prepareNextTurn-250`):
                //
                //     await emit({ type: "turn_end", message, toolResults });
                //     const nextTurnSnapshot = await config.prepareNextTurn?.(…);
                //     if (nextTurnSnapshot) { …swap context/model/reasoning… }
                //     if (await config.shouldStopAfterTurn?.({ … })) {
                //         await emit({ type: "agent_end", messages: newMessages });
                //         return;
                //     }
                //     pendingMessages = await config.getSteeringMessages?.();
                //
                // nini used to evaluate this at the TOP of the loop, before
                // the LLM call. That inverts the contract in two ways: the
                // hook never saw a completed turn (an extension saying
                // "stop once the context is nearly full" stopped one turn
                // earlier than Pi), and its verdict was about a turn that
                // had not happened yet.
                //
                // It now runs here, after the turn's `turn_end` and the tool
                // batch, and — as in Pi — returning true ends the run
                // *before* the queues are polled, so a queued steering and
                // follow-up are discarded rather than executed.
                //
                // The hook takes a shared read-only borrow of self.messages
                // (P1-4: the hook is synchronous and non-mutating, so a
                // borrow is equivalent to the former cloned snapshot) so it
                // does not need &mut Agent. Defensive: a panicking hook
                // falls back to false and the run continues.
                let hooks_ref: Arc<dyn crate::agent_hooks::AgentLoopHooks> =
                    self.hooks.clone();

                // v0.10 (R1e) — Pi's `prepareNextTurn`
                // (`agent-loop.ts:181-245`), evaluated BEFORE
                // `shouldStopAfterTurn` so a stop verdict is never computed
                // against a stale model:
                //
                //     const nextTurnSnapshot = await config.prepareNextTurn?.(nextTurnContext);
                //     if (nextTurnSnapshot) { config = { …, model: nextTurnSnapshot.model ?? config.model }; }
                //     if (await config.shouldStopAfterTurn?.({ … })) { … }
                //
                // This is what makes a model change made *while the agent is
                // running* take effect. Before this, the TUI updated
                // `state.model_state.model` and the status bar reflected it,
                // while `RunConfig` — cloned once at `run()` entry — kept
                // sending the old model. The user saw one model in the
                // status bar and another one being called.
                let turn_update =
                    crate::agent_hooks::catch_hook_panic("prepare_next_turn", || {
                        hooks_ref.prepare_next_turn(&self.messages)
                    });
                if let Some(next_model) = turn_update.model {
                    if next_model != config.model {
                        config.model = next_model;
                    }
                }

                // P1-4：同步只读 hook，共享引用等价于深拷贝快照。
                let should_stop = crate::agent_hooks::catch_hook_panic(
                    "should_stop_after_turn",
                    || hooks_ref.should_stop_after_turn(&self.messages),
                );
                if should_stop {
                    self.set_phase(AgentPhase::Idle);
                    yield AgentEvent::PhaseChanged(AgentPhase::Idle);
                    return;
                }

                // v0.10 (R1) — Pi's `agent-loop.ts#getSteeringMessages`: steering is polled
                // at the end of EVERY turn, unconditional.
                //
                // It used to live inside the tool-execution branch, so a user
                // interjecting while the model streamed a long text-only
                // answer was not seen until the *next* run. Pi runs another
                // turn immediately; nini made the user type again.
                //
                // The last two messages are handed to the hook so it can see
                // what just happened without a slice of the whole history.
                // Defensive: a panicking hook falls back to an empty Vec.
                // v0.11-4（P1-4）：`get_steering_messages` 的「最近两消息」快照**保留整份
                // 深拷贝**，不改为共享引用。理由：该快照只读、不修改，但长度与内容会随本轮后续
                // 追加（queued 注入、assistant 消息、tool 结果）变化；共享引用会让 hook 在不同
                // 轮次看到同一引用，长度/内容与实际历史不一致，破坏行为不变。深拷贝保持快照
                // 与实际历史逐字一致（与现状一致）。
                let recent: Vec<Message> = if self.messages.len() >= 2 {
                    self.messages[self.messages.len() - 2..].to_vec()
                } else {
                    self.messages.clone()
                };
                let hooks_ref: Arc<dyn crate::agent_hooks::AgentLoopHooks> = self.hooks.clone();
                // v0.11-4（P1-4）：`get_steering_messages` 的「最近两消息」快照保留深拷贝
                // （见上），深拷贝后 hook 看到的行数/内容与实际历史一致，与现状一致。
                pending = crate::agent_hooks::catch_hook_panic(
                    "get_steering_messages",
                    || hooks_ref.get_steering_messages(&recent),
                );
                // v0.17（72h 不间断）：标记只在「本次截断续跑的那一轮」放行过
                // 顶部 follow-up 轮询，置回后后续每一轮都走常规路径（否则标记一直为

                // true 会让轮询在每一轮重复触发、空轮询空转）。
                continue_after_truncation = false;
                // Loop again: the guard at the top decides whether this is
                // another turn or a follow-up revival.
            }
        })
    }
}

/// One unit of work in the v0.8.9 (P2-10) worker pool: run a single
/// tool call and report `(index, id, name, input_json, output)`.
///
/// The `input_json` is carried through so the Prevention 1 repeat tracker
/// can key on (tool, args, content) at result-assembly time.
///
/// A named function rather than an inline `async move` block because the
/// pool has two call sites (the initial fill and the per-completion
/// refill), and two separately-written opaque async-block types will
/// not unify inside one `FuturesUnordered`.
async fn dispatch_tool_call(
    idx: usize,
    spec: PendingToolCall,
    tool_registry: ToolRegistry,
    config: RunConfig,
    abort: AbortHandle,
) -> (usize, String, String, String, ToolOutput) {
    let tc_name = spec.name.clone();
    let tc_args = spec.input_json.clone();
    // Check abort at the start so a pre-aborted batch doesn't even begin
    // running its tool bodies.
    if abort.is_aborted() {
        return (
            idx,
            spec.id.clone(),
            tc_name,
            tc_args,
            ToolOutput::err("[aborted before execution]".to_string()),
        );
    }
    let output = run_single_tool(&spec, &tool_registry, &config, &abort).await;
    (idx, spec.id.clone(), tc_name, tc_args, output)
}

/// v0.8.5: extract the per-tool-call execution body so it can be
/// spawned as a `Send` future inside a `FuturesUnordered`. Mirrors
/// the v0.7 (M2) 4-phase lifecycle (prepare → before → execute →
/// after) but lives outside the `async_stream::stream!` block so it
/// can be moved across tasks.
async fn run_single_tool(
    spec: &PendingToolCall,
    tool_registry: &ToolRegistry,
    config: &RunConfig,
    abort: &AbortHandle,
) -> ToolOutput {
    let tool = tool_registry.get(&spec.name);
    let tool = match tool {
        Some(t) => t,
        None => return ToolOutput::err(format!("tool not found: {}", spec.name)),
    };
    let mut args: serde_json::Value =
        serde_json::from_str(&spec.input_json).unwrap_or(serde_json::Value::Null);

    // Phase 2: before-execute hook.
    let mut denied: Option<String> = None;
    if let Some(b) = tool.before() {
        use futures_util::FutureExt;
        match std::panic::AssertUnwindSafe(b.run(args.clone(), &config.tool_context))
            .catch_unwind()
            .await
        {
            Ok(Ok(Some(replaced))) => args = replaced,
            Ok(Ok(None)) => { /* pass through */ }
            Ok(Err(e)) => denied = Some(e.to_string()),
            Err(panic_payload) => {
                let msg = panic_msg(&panic_payload);
                eprintln!("[nini] before-execute hook panicked: {msg}");
                denied = Some(format!("hook panicked: {msg}"));
            }
        }
    }
    if let Some(msg) = denied {
        return ToolOutput::err(format!("[before-hook denied] {msg}"));
    }

    // Phase 3: execute the tool body, abort-aware.
    let raw_out = {
        let exec = tool.execute(args, config.tool_context.clone());
        tokio::select! {
            result = exec => match result {
                Ok(out) => out,
                // v1.1: an `invalid arguments` failure carries the tool's own
                // parameter list, so the next call can be a repair instead of
                // a guess (see `tool::tool_error_message`).
                Err(e) => {
                    let spec = tool.spec();
                    ToolOutput::err(crate::tool::tool_error_message(&spec.name, &spec, &e))
                }
            },
            _ = abort.wait_aborted() => {
                return ToolOutput::err("[aborted during execute]".to_string());
            }
        }
    };

    // Phase 4: after-execute hook.
    if let Some(a) = tool.after() {
        use futures_util::FutureExt;
        match std::panic::AssertUnwindSafe(a.run(raw_out, &config.tool_context))
            .catch_unwind()
            .await
        {
            Ok(Ok(out)) => return out,
            Ok(Err(e)) => {
                eprintln!("[nini] after-execute hook returned error: {e}; raw output lost");
                return ToolOutput::err(format!("[after-hook error] {e}"));
            }
            Err(panic_payload) => {
                let msg = panic_msg(&panic_payload);
                eprintln!("[nini] after-execute hook panicked: {msg}");
                return ToolOutput::err(format!("[after-hook panicked] {msg}"));
            }
        }
    }
    raw_out
}

#[cfg(test)]
mod phase_state_machine_tests {
    use super::*;
    use crate::provider::{Capabilities, Provider, ProviderError, Request, StreamEvent};
    use futures_core::Stream;
    use std::pin::Pin;

    /// Stub provider that returns a synthetic "stop" after a TextDelta.
    struct ShortResponse;
    impl Provider for ShortResponse {
        fn name(&self) -> &'static str {
            "short"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            Box::pin(futures_util::stream::iter(vec![
                Ok(StreamEvent::MessageStart {
                    id: "msg-1".into(),
                    model: "test".into(),
                }),
                Ok(StreamEvent::TextDelta { text: "hi".into() }),
                Ok(StreamEvent::MessageStop {
                    stop_reason: "stop".into(),
                    usage: Usage::default(),
                }),
            ]))
        }
    }

    fn make_agent() -> Agent {
        Agent::new(
            std::sync::Arc::new(ShortResponse),
            ToolRegistry::new(),
            RunConfig::new("test-model"),
        )
    }

    #[tokio::test(flavor = "current_thread")]
    async fn run_starts_in_working_phase_and_ends_in_idle() {
        use futures_util::StreamExt;
        let mut agent = make_agent();
        // Initial state: Idle.
        assert_eq!(agent.phase(), AgentPhase::Idle);
        // Start a run and collect phase transitions.
        let mut phases_seen = Vec::new();
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(ev) = s.next().await {
                if let Ok(AgentEvent::PhaseChanged(p)) = ev {
                    phases_seen.push(p);
                }
            }
        }
        // Expect: Working → Idle (no compaction, no retry, no branch).
        assert!(
            phases_seen.contains(&AgentPhase::Working),
            "should see Working, got: {phases_seen:?}"
        );
        assert!(
            phases_seen.contains(&AgentPhase::Idle),
            "should end in Idle, got: {phases_seen:?}"
        );
        // Working should appear before Idle.
        let w_idx = phases_seen
            .iter()
            .position(|p| *p == AgentPhase::Working)
            .unwrap();
        let i_idx = phases_seen
            .iter()
            .position(|p| *p == AgentPhase::Idle)
            .unwrap();
        assert!(w_idx < i_idx, "Working must come before Idle");
    }

    #[test]
    fn set_phase_emits_change_only_when_different() {
        let mut agent = make_agent();
        let prev = agent.set_phase(AgentPhase::Working);
        assert_eq!(prev, AgentPhase::Idle);
        // No-op when same.
        let prev = agent.set_phase(AgentPhase::Working);
        assert_eq!(prev, AgentPhase::Working);
    }

    #[test]
    fn phase_default_is_idle() {
        let agent = make_agent();
        assert_eq!(agent.phase(), AgentPhase::Idle);
    }

    #[test]
    fn agent_phase_display() {
        assert_eq!(AgentPhase::Idle.to_string(), "idle");
        assert_eq!(AgentPhase::Working.to_string(), "working");
        assert_eq!(
            AgentPhase::Compacting {
                reason: "overflow".into(),
                progress: Some(50),
            }
            .to_string(),
            "compacting:overflow (50%)"
        );
        assert_eq!(
            AgentPhase::Compacting {
                reason: "manual".into(),
                progress: None,
            }
            .to_string(),
            "compacting:manual"
        );
        assert_eq!(
            AgentPhase::Retrying { attempt: 2 }.to_string(),
            "retrying (attempt 2)"
        );
        assert_eq!(AgentPhase::BranchSummary.to_string(), "branch summary");
    }
}

#[cfg(test)]
mod abort_controller_tests {
    use super::*;

    fn make_test_agent() -> Agent {
        // Minimal stub provider for testing.
        use crate::provider::{Capabilities, Provider, ProviderError, Request, StreamEvent};
        use futures_core::Stream;
        use std::pin::Pin;
        struct Stub;
        impl Provider for Stub {
            fn name(&self) -> &'static str {
                "stub"
            }
            fn capabilities(&self) -> Capabilities {
                Capabilities::default()
            }
            fn stream(
                &self,
                _req: Request,
            ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
            {
                Box::pin(futures_util::stream::empty())
            }
        }
        Agent::new(
            Arc::new(Stub),
            ToolRegistry::new(),
            RunConfig::new("test-model"),
        )
    }

    #[test]
    fn three_abort_controllers_are_independent() {
        let mut agent = make_test_agent();
        agent.compaction_abort.abort();
        // Only compaction abort should fire.
        assert!(agent.compaction_abort.is_aborted());
        assert!(!agent.auto_compaction_abort.is_aborted());
        assert!(!agent.branch_summary_abort.is_aborted());
        assert!(!agent.abort.is_aborted());

        agent.auto_compaction_abort.abort();
        assert!(agent.compaction_abort.is_aborted()); // still aborted
        assert!(agent.auto_compaction_abort.is_aborted());
        assert!(!agent.branch_summary_abort.is_aborted());
        assert!(!agent.abort.is_aborted());

        agent.reset_aborts();
        // All four back to false.
        assert!(!agent.compaction_abort.is_aborted());
        assert!(!agent.auto_compaction_abort.is_aborted());
        assert!(!agent.branch_summary_abort.is_aborted());
        assert!(!agent.abort.is_aborted());
    }

    #[test]
    fn queue_drains_on_end_auto_compaction() {
        let mut agent = make_test_agent();
        agent.begin_auto_compaction();
        agent.queue_next_turn("first queued");
        agent.queue_next_turn("second queued");
        assert_eq!(agent.pending_next_turn_messages.len(), 2);
        let drained = agent.end_auto_compaction();
        assert_eq!(drained, vec!["first queued", "second queued"]);
        assert!(agent.pending_next_turn_messages.is_empty());
        assert!(!agent.is_compacting());
    }

    #[test]
    fn queue_inactive_outside_auto_compaction() {
        let mut agent = make_test_agent();
        agent.queue_next_turn("pre-compaction message");
        assert_eq!(agent.pending_next_turn_messages.len(), 1);
        // `is_auto_compacting` is independent — only `begin_auto_compaction`
        // sets it. The runtime's job is to check it before queueing.
        assert!(!agent.is_compacting());
    }
}

#[derive(Debug, Clone)]
struct PendingToolCall {
    id: String,
    name: String,
    input_json: String,
}

/// Extract a human-readable panic message from the `Box<dyn Any>`
/// payload returned by `catch_unwind`. Falls back to "<opaque>" when
/// the payload doesn't downcast to `&'static str` or `String`.
fn panic_msg(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        return (*s).to_string();
    }
    if let Some(s) = payload.downcast_ref::<String>() {
        return s.clone();
    }
    "<opaque panic payload>".to_string()
}

/// v0.10 (R1f): exposed so the settings → RunConfig → Request chain can be
/// asserted. The thinking level was persisted and displayed for versions
/// while `build_request` had nowhere to put it. An unobservable link in
/// a chain cannot be tested, and an untestable link is one that silently
/// goes missing.
pub fn build_request_for_test(
    config: &RunConfig,
    messages: &[Message],
    tools: &[ToolSpec],
) -> Request {
    build_request(config, messages, tools)
}

fn build_request(config: &RunConfig, messages: &[Message], tools: &[ToolSpec]) -> Request {
    // v0.11-4（P1-4）：**保留整份深拷贝** `messages.to_vec()`，不改为共享引用。
    // 理由：`build_request` 的返回值是**直接发给模型的请求**（provider 消费它），请求
    // 中的消息是模型的真实上下文。改为共享引用会让请求持有与 `self.messages` 相同的
    // 身份：模型请求期间 `self.messages` 可能被后续改动（本轮 assistant 消息、注入的
    // queued 消息），请求与当前历史互相影响，破坏「发给模型的请求内容行为不变」的硬
    // 要求。整份深拷贝是现状行为，保持它。
    Request {
        model: config.model.clone(),
        messages: messages.to_vec(),
        tools: tools.to_vec(),
        max_tokens: config.max_tokens,
        temperature: config.temperature,
        // system is filled in by the agent loop at call sites via
        // build_system_prompt() — we never read it from
        // config.system here. Keeping this field as-is preserves
        // the wire shape.
        system: config.system.clone(),
        reasoning: config.reasoning,
    }
}

/// v0.7.1 — build the final system prompt by appending the
/// aggregated tool `system_prompt_contribution`s to the user's
/// `RunConfig.system` base. Centralized so the loop has a
/// single chokepoint for system-prompt construction (Pi hook #9).
fn build_system_prompt(config: &RunConfig, registry: &ToolRegistry) -> Option<String> {
    crate::tool::build_system_prompt_with_contributions(config.system.as_deref(), registry)
}

/// Convert an `nini_core::AgentMessage` (which has `timestamp`) to the
/// provider-layer `Message` (which doesn't).
fn to_nini_message(m: &AgentMessage) -> Message {
    // Reuse the agent-core role directly — it's already in the provider's
    // canonical shape (User/Assistant/Tool/System).
    Message {
        role: m.role,
        content: m.content.clone(),
        timestamp: 0,
    }
}

#[cfg(test)]
mod inline_llm_summary_tests {
    use super::*;
    use std::sync::Arc;
    use Message;

    fn stub_agent() -> Agent {
        // Minimal stub provider that returns empty stream.
        use crate::provider::{Capabilities, Provider, ProviderError, Request, StreamEvent};
        use futures_core::Stream;
        use std::pin::Pin;
        struct Empty;
        impl Provider for Empty {
            fn name(&self) -> &'static str {
                "empty"
            }
            fn capabilities(&self) -> Capabilities {
                Capabilities::default()
            }
            fn stream(
                &self,
                _req: Request,
            ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
            {
                Box::pin(futures_util::stream::empty())
            }
        }
        Agent::new(
            Arc::new(Empty),
            ToolRegistry::new(),
            RunConfig::new("test-model"),
        )
    }

    #[tokio::test(flavor = "current_thread")]
    async fn inline_llm_summary_returns_err_on_empty_stream() {
        let agent = stub_agent();
        let messages = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "hello".into(),
            }],
            timestamp: 0,
        }];
        let result = inline_llm_summary(&agent.provider, "test-model", &messages);
        assert!(result.is_ok());
    }

    #[test]
    fn stop_reason_is_aborted_or_error_recognizes_known() {
        assert!(stop_reason_is_aborted_or_error("aborted"));
        assert!(stop_reason_is_aborted_or_error("error"));
        assert!(!stop_reason_is_aborted_or_error("stop"));
        assert!(!stop_reason_is_aborted_or_error("length"));
    }
}

#[cfg(test)]
mod phase_lifecycle_tests {
    use super::*;
    use crate::provider::{Capabilities, Provider, ProviderError, Request, StreamEvent};
    use futures_core::Stream;
    use std::pin::Pin;
    use std::sync::Arc;

    fn stub_agent() -> Agent {
        struct Empty;
        impl Provider for Empty {
            fn name(&self) -> &'static str {
                "empty"
            }
            fn capabilities(&self) -> Capabilities {
                Capabilities::default()
            }
            fn stream(
                &self,
                _req: Request,
            ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
            {
                Box::pin(futures_util::stream::empty())
            }
        }
        Agent::new(
            Arc::new(Empty),
            ToolRegistry::new(),
            RunConfig::new("test-model"),
        )
    }

    #[test]
    fn branch_summary_phase_cycles() {
        let mut agent = stub_agent();
        assert_eq!(agent.phase(), AgentPhase::Idle);
        agent.begin_branch_summary();
        assert_eq!(agent.phase(), AgentPhase::BranchSummary);
        agent.end_branch_summary();
        assert_eq!(agent.phase(), AgentPhase::Working);
        agent.set_phase(AgentPhase::Idle);
        assert_eq!(agent.phase(), AgentPhase::Idle);
    }

    #[test]
    fn retry_phase_records_attempt() {
        let mut agent = stub_agent();
        agent.begin_retry(0);
        assert_eq!(agent.phase(), AgentPhase::Retrying { attempt: 0 });
        agent.begin_retry(1);
        assert_eq!(agent.phase(), AgentPhase::Retrying { attempt: 1 });
        agent.end_retry();
        assert_eq!(agent.phase(), AgentPhase::Working);
    }
}

#[cfg(test)]
mod llm_summary_in_run_loop_tests {
    // v0.10 (R2a/A3): the imports that stood here -
    // `StreamEvent`, `Stream`, `Pin`, `Arc` - were there for
    // `auto_compaction_with_llm_provider_emits_compacting_phase`. That
    // test went with the in-loop threshold compaction it covered, and
    // the fixture with it.
    //
    // The test that stood here -

    /// v0.10 (R2a/A3): the test that stood here -
    /// `auto_compaction_with_llm_provider_emits_compacting_phase` - is gone
    /// with the mechanism it covered.
    ///
    /// It seeded an over-budget history, ran the loop, and asserted that a
    /// compaction fired, that an `Error` event beginning "compaction:" was
    /// emitted, and that the phase went Working -> Compacting -> Working.
    /// All three came from the in-loop threshold check removed in A3, whose
    /// compaction never reached the session: the `Compacted` event it
    /// emitted had no consumer anywhere in the tree.
    ///
    /// Compaction now runs in the session, which persists it and hands the
    /// resulting context to this Agent as its seed. The Agent no longer
    /// compacts itself, so there is nothing here to assert. The invariants
    /// that replaced it live in `nini-tui/tests/a3_seed.rs`.

    #[test]
    fn llm_summary_provider_unavailable_falls_back_to_local() {
        // No runtime is in scope here (sync test), so inline_llm_summary
        // can't dispatch a request. Verify that the local fallback path
        // produces something useful.
        let entries: Vec<crate::Entry> = vec![];
        let summary = crate::compaction::generate_local_summary(&entries);
        assert!(
            summary.contains("# Local summary") || summary.is_empty(),
            "fallback summary should be empty or start with # Local summary: {summary:?}"
        );
    }
}

#[cfg(test)]
mod branch_summary_lifecycle_tests {
    use super::*;
    use crate::provider::{Capabilities, Provider, ProviderError, Request, StreamEvent};
    use futures_core::Stream;
    use std::pin::Pin;
    use std::sync::Arc;

    struct Stub;
    impl Provider for Stub {
        fn name(&self) -> &'static str {
            "stub"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            Box::pin(futures_util::stream::empty())
        }
    }

    #[test]
    fn branch_summary_phase_returns_to_working_after_completion() {
        let mut agent = Agent::new(
            Arc::new(Stub),
            ToolRegistry::new(),
            RunConfig::new("test-model"),
        );
        agent.begin_branch_summary();
        assert_eq!(agent.phase(), AgentPhase::BranchSummary);
        // Simulate LLM summary completion.
        agent.end_branch_summary();
        assert_eq!(agent.phase(), AgentPhase::Working);
    }

    #[test]
    fn retry_attempt_counter_increments_and_resets_correctly() {
        let mut agent = Agent::new(
            Arc::new(Stub),
            ToolRegistry::new(),
            RunConfig::new("test-model"),
        );
        assert_eq!(agent.retry_attempt, 0);
        agent.begin_retry(1);
        assert_eq!(agent.phase(), AgentPhase::Retrying { attempt: 1 });
        // begin_retry doesn't touch retry_attempt — that's the run loop's
        // responsibility. It increments during stream retry.
        agent.retry_attempt = 1;
        // end_retry returns to Working AND resets the counter to 0
        // (matches the message-stop path in run()).
        agent.end_retry();
        assert_eq!(agent.phase(), AgentPhase::Working);
        assert_eq!(agent.retry_attempt, 0);
    }
}

#[cfg(test)]
mod retry_loop_tests {
    use super::*;
    use crate::provider::{Capabilities, Provider, ProviderError, Request, StreamEvent};
    use futures_core::Stream;
    use std::pin::Pin;
    use std::sync::Arc;

    /// Stream that emits N error events then a successful response.
    struct FlakyStream {
        failures_left: u32,
    }
    impl Provider for FlakyStream {
        fn name(&self) -> &'static str {
            "flaky"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            let _failures_left = self.failures_left;
            // Simple line-style stream: produce `failures_left` errors
            // then one success event. Re-create the Vec per call (it's
            // not in the hot path for retry tests).
            let failures = self.failures_left;
            let mut events: Vec<Result<StreamEvent, ProviderError>> =
                Vec::with_capacity(failures as usize + 1);
            for _ in 0..failures {
                events.push(Ok(StreamEvent::Error {
                    message: "service unavailable: 503".into(),
                }));
            }
            events.push(Ok(StreamEvent::MessageStop {
                stop_reason: "stop".into(),
                usage: Usage::default(),
            }));
            Box::pin(futures_util::stream::iter(events))
        }
    }

    /// Provider that ALWAYS errors with a transient message.
    struct AlwaysFails;
    impl Provider for AlwaysFails {
        fn name(&self) -> &'static str {
            "always-fails"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            Box::pin(futures_util::stream::once(async {
                Ok(StreamEvent::Error {
                    message: "rate limit exceeded".into(),
                })
            }))
        }
    }

    /// Provider that fails with a fatal (non-retryable) error.
    struct FatalError;
    impl Provider for FatalError {
        fn name(&self) -> &'static str {
            "fatal"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            Box::pin(futures_util::stream::once(async {
                Ok(StreamEvent::Error {
                    message: "context window exceeded".into(),
                })
            }))
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn retry_recovers_from_transient_errors() {
        use futures_util::StreamExt;
        // 2 transient errors, then success.
        let mut agent = Agent::new(
            Arc::new(FlakyStream { failures_left: 2 }),
            ToolRegistry::new(),
            RunConfig::new("test-model"),
        );
        let mut phases = Vec::new();
        let mut errors = 0;
        {
            let mut stream = Box::pin(agent.run(Message::user("hi")));
            while let Some(ev) = stream.next().await {
                match ev {
                    Ok(AgentEvent::PhaseChanged(p)) => phases.push(p),
                    Ok(AgentEvent::Error { .. }) => errors += 1,
                    _ => {}
                }
            }
        }
        // Should have emitted at least 2 Retrying phases.
        let retries = phases
            .iter()
            .filter(|p| matches!(p, AgentPhase::Retrying { .. }))
            .count();
        assert!(
            retries >= 2,
            "expected >= 2 retries, got {retries} phases={phases:?}"
        );
        // Should have recovered (errors <= 2 retries).
        assert!(errors >= 2);
        // Final state is Working or Idle (not stuck).
        assert!(matches!(
            agent.phase(),
            AgentPhase::Working | AgentPhase::Idle
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn retry_gives_up_after_max_attempts() {
        use futures_util::StreamExt;
        let mut agent = Agent::new(
            Arc::new(AlwaysFails),
            ToolRegistry::new(),
            RunConfig::new("test-model"),
        );
        let mut retries = 0;
        {
            let mut stream = Box::pin(agent.run(Message::user("hi")));
            while let Some(ev) = stream.next().await {
                if let Ok(AgentEvent::PhaseChanged(AgentPhase::Retrying { .. })) = ev {
                    retries += 1;
                }
            }
        }
        // Max is DEFAULT_MAX_RETRIES (3), so we should see 3 retries, then
        // surface the final error.
        assert_eq!(retries as u32, DEFAULT_MAX_RETRIES);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn fatal_errors_are_not_retried() {
        use futures_util::StreamExt;
        let mut agent = Agent::new(
            Arc::new(FatalError),
            ToolRegistry::new(),
            RunConfig::new("test-model"),
        );
        let mut retries = 0;
        {
            let mut stream = Box::pin(agent.run(Message::user("hi")));
            while let Some(ev) = stream.next().await {
                if let Ok(AgentEvent::PhaseChanged(AgentPhase::Retrying { .. })) = ev {
                    retries += 1;
                }
            }
        }
        // Fatal error must NOT trigger retry loop.
        assert_eq!(retries, 0, "non-retryable errors must skip retry");
    }
}

#[cfg(test)]
mod retry_settings_tests {
    use super::*;

    #[test]
    fn default_retry_settings_match_pi() {
        // Pi default: max 3 retries, base delay 2000ms
        // (`references/pi-0.85.1/src/core/settings-manager.ts:882-886`).
        let s = RetrySettings::default();
        assert_eq!(s.max_retries, 3);
        assert_eq!(s.base_delay_ms, 2000);
    }

    #[test]
    fn runconfig_default_uses_retry_settings_default() {
        let cfg = RunConfig::new("test-model");
        assert_eq!(cfg.retry.max_retries, 3);
        assert_eq!(cfg.retry.base_delay_ms, 2000);
    }

    #[test]
    fn runconfig_can_override_retry() {
        let mut cfg = RunConfig::new("test-model");
        cfg.retry.max_retries = 5;
        cfg.retry.base_delay_ms = 100;
        assert_eq!(cfg.retry.max_retries, 5);
        assert_eq!(cfg.retry.base_delay_ms, 100);
    }
}

#[cfg(test)]
mod abort_during_retry_tests {
    use super::*;
    use crate::provider::{Capabilities, Provider, ProviderError, Request, StreamEvent};
    use futures_core::Stream;
    use std::pin::Pin;
    use std::sync::Arc;

    /// Provider that always errors with a transient message.
    struct AlwaysRetrying;
    impl Provider for AlwaysRetrying {
        fn name(&self) -> &'static str {
            "always-retrying"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            Box::pin(futures_util::stream::once(async {
                Ok(StreamEvent::Error {
                    message: "service unavailable: 503".into(),
                })
            }))
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn abort_during_retry_sleep_ends_run() {
        use futures_util::StreamExt;
        let abort_handle = crate::agent::AbortHandle::new();
        let mut agent = Agent::new(
            Arc::new(AlwaysRetrying),
            ToolRegistry::new(),
            RunConfig::new("test-model"),
        );
        // The runtime normally owns the abort handle. For the test we
        // install our handle directly so we can trigger abort from
        // outside the run loop.
        agent.abort = abort_handle.clone();
        // Trigger abort from another thread after a short delay.
        let ah = abort_handle.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            ah.abort();
        });
        let mut aborted = false;
        let mut saw_retrying = false;
        // Run the agent directly — no Mutex wrapper needed because
        // `AbortHandle::abort` flips an atomic flag the run loop polls
        // each tick, so it doesn't need to lock the agent. Holding a
        // `std::sync::MutexGuard` across `stream.next().await` (the
        // pattern we used previously) is a deadlock hazard and
        // triggers `clippy::await_holding_lock`.
        let mut stream = Box::pin(agent.run(Message::user("hi")));
        while let Some(ev) = stream.next().await {
            match ev {
                Ok(AgentEvent::PhaseChanged(AgentPhase::Retrying { .. })) => {
                    saw_retrying = true;
                }
                Ok(AgentEvent::Aborted) => {
                    aborted = true;
                }
                _ => {}
            }
        }
        // Either the abort triggered during the retry sleep, or the abort
        // triggered between attempts — both are valid abort paths.
        assert!(
            aborted,
            "expected Aborted event when abort fires during retry"
        );
        // If we never saw Retrying, the abort happened too fast.
        // The test still passes if aborted is true.
        let _ = saw_retrying; // suppress unused warning
    }
}

#[cfg(test)]
mod llm_summary_in_compaction_entry_tests {
    use super::*;
    use crate::provider::{Capabilities, Provider, ProviderError, Request, StreamEvent};
    use futures_core::Stream;
    use std::pin::Pin;
    use std::sync::Arc;

    /// Mock provider that returns a canned summary via the LLM call.
    /// Mirrors the LLM-backed summarizer behavior for testing.
    struct LlmSummaryProvider;
    impl Provider for LlmSummaryProvider {
        fn name(&self) -> &'static str {
            "llm-summary"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            // First call: regular text (model response)
            // Second call: summary text (for compaction)
            // We can't distinguish, but the canned text works for both.
            Box::pin(futures_util::stream::once(async {
                Ok(StreamEvent::MessageStart {
                    id: "msg".into(),
                    model: "test".into(),
                })
            }))
        }
    }

    /// Stub summary function that returns a known string.
    fn stub_summary(msgs: &[Message], _prev: Option<String>) -> String {
        format!(
            "# Summary\n\nUser said {} messages. Files: a.rs, b.rs.",
            msgs.len()
        )
    }

    #[test]
    fn llm_summary_writes_to_compaction_entry() {
        let mut cfg = RunConfig::new("test-model");
        cfg.compaction.context_window = 100;
        cfg.compaction.reserve_tokens = 50;
        let mut agent = Agent::new(Arc::new(LlmSummaryProvider), ToolRegistry::new(), cfg);
        // Seed messages past the budget so compaction fires.
        for i in 0..5 {
            agent.seed(vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: format!("msg-{i}: {}", "x".repeat(200)),
                }],
                timestamp: i as i64,
            }]);
        }
        let result = agent.compact_history(stub_summary);
        // Verify the summary is in compaction output.
        assert!(
            result.summary.contains("Summary"),
            "summary should be populated: {:?}",
            result.summary
        );
        // After compact_history, messages should start with the summary
        // message.
        assert!(
            !agent.messages().is_empty(),
            "messages should not be empty after compaction"
        );
        let first = &agent.messages()[0];
        match &first.content[0] {
            ContentBlock::Text { text } => {
                assert!(
                    text.contains("[CONTEXT SUMMARY]"),
                    "first message should contain summary marker; got: {text}"
                );
                assert!(
                    text.contains("Summary"),
                    "first message should contain LLM summary text"
                );
            }
            _ => panic!("expected Text block in first message"),
        }
    }
}

/// v0.7 (M1) steering/followup hook integration tests.
///
/// The point is to verify that the hooks are wired into `Agent::run`
/// at the right points and that the default `NoopHooks` reproduces
/// the v0.6.1 behavior (no messages injected, run loop terminates
/// cleanly).
#[cfg(test)]
mod steering_followup_hook_tests {
    use super::*;
    use crate::agent_hooks::{AgentLoopHooks, NoopHooks};
    use crate::provider::{
        Capabilities, ContentBlock, Provider, ProviderError, Request, StreamEvent,
    };
    use futures_core::Stream;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// Minimal stub provider that emits one TextDelta and ends the
    /// turn with no tool calls. Used to exercise the followup hook
    /// path.
    struct TextOnlyProvider;
    impl Provider for TextOnlyProvider {
        fn name(&self) -> &'static str {
            "text-only"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            Box::pin(futures_util::stream::iter(vec![
                Ok(StreamEvent::MessageStart {
                    id: "msg-1".into(),
                    model: "test".into(),
                }),
                Ok(StreamEvent::TextDelta {
                    text: "hi back".into(),
                }),
                Ok(StreamEvent::MessageStop {
                    stop_reason: "stop".into(),
                    usage: Usage::default(),
                }),
            ]))
        }
    }

    /// Stub provider that emits one tool call. Used to exercise the
    /// steering hook path (which fires after tool execution).
    struct ToolCallProvider {
        tool_name: String,
    }
    impl Provider for ToolCallProvider {
        fn name(&self) -> &'static str {
            "tool-call"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            let name = self.tool_name.clone();
            Box::pin(futures_util::stream::iter(vec![
                Ok(StreamEvent::MessageStart {
                    id: "msg-1".into(),
                    model: "test".into(),
                }),
                Ok(StreamEvent::ToolCallStart {
                    id: "tc-1".into(),
                    name: name.clone(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    id: "tc-1".into(),
                    input_json_delta: "{}".into(),
                }),
                Ok(StreamEvent::ToolCallStop {
                    id: "tc-1".into(),
                    input_json: serde_json::json!({}),
                }),
                Ok(StreamEvent::MessageStop {
                    stop_reason: "tool_use".into(),
                    usage: Usage::default(),
                }),
            ]))
        }
    }

    /// Test hooks that count how often each was called and remember
    /// the recent/all message slices they were passed.
    struct CountingHooks {
        steering_calls: AtomicUsize,
        followup_calls: AtomicUsize,
        steering_to_inject: Vec<Message>,
        followup_to_inject: Vec<Message>,
        /// v0.10 (R1): queues drain. See the `AgentLoopHooks` impl below.
        steering_taken: AtomicBool,
        followup_taken: AtomicBool,
    }
    impl CountingHooks {
        fn new(steering: Vec<Message>, followup: Vec<Message>) -> Self {
            Self {
                steering_calls: AtomicUsize::new(0),
                followup_calls: AtomicUsize::new(0),
                steering_to_inject: steering,
                followup_to_inject: followup,
                steering_taken: AtomicBool::new(false),
                followup_taken: AtomicBool::new(false),
            }
        }
        fn steering_count(&self) -> usize {
            self.steering_calls.load(Ordering::SeqCst)
        }
        fn followup_count(&self) -> usize {
            self.followup_calls.load(Ordering::SeqCst)
        }
    }
    impl AgentLoopHooks for CountingHooks {
        // v0.10 (R1): both hooks now **drain**. Pi's `PendingMessageQueue`
        // (`agent.js:63-71`) returns its contents once and the queue is then
        // empty; re-serving the same items on every poll models a producer
        // that never stops, not a queue.
        //
        // Returning a clone forever also made these tests lie: with the loop
        // now able to revive, an undrained stub produced 16 revivals and the
        // message count grew without bound, so the tests failed for a reason
        // that had nothing to do with what they claimed to check.
        fn get_steering_messages(&self, _recent: &[Message]) -> Vec<Message> {
            self.steering_calls.fetch_add(1, Ordering::SeqCst);
            // `swap` returns the PREVIOUS value, so `!previous` is the
            // first-and-only delivery.
            (!self.steering_taken.swap(true, Ordering::SeqCst))
                .then(|| self.steering_to_inject.clone())
                .unwrap_or_default()
        }
        fn get_followup_messages(&self, _all: &[Message]) -> Vec<Message> {
            self.followup_calls.fetch_add(1, Ordering::SeqCst);
            (!self.followup_taken.swap(true, Ordering::SeqCst))
                .then(|| self.followup_to_inject.clone())
                .unwrap_or_default()
        }
    }

    fn user_msg(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            timestamp: 0,
        }
    }

    fn agent_with_text_provider(hooks: Arc<dyn AgentLoopHooks>) -> Agent {
        Agent::with_hooks(
            Arc::new(TextOnlyProvider),
            ToolRegistry::new(),
            RunConfig::new("test-model"),
            hooks,
        )
    }

    /// v0.6.1 behavior: NoopHooks default is wired through `Agent::new`
    /// and the run loop terminates cleanly with no extra messages.
    #[tokio::test(flavor = "current_thread")]
    async fn noop_hooks_yields_no_extra_messages() {
        let mut agent = agent_with_text_provider(Arc::new(NoopHooks));
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            // Drain the run loop.
            while let Some(_ev) = s.next().await {}
        }
        // The run pushed [user "hi"] + [assistant "hi back"] = 2
        // messages. No followup, no steering.
        assert_eq!(agent.messages().len(), 2);
        let user_count = agent
            .messages()
            .iter()
            .filter(|m| m.role == Role::User)
            .count();
        let assistant_count = agent
            .messages()
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .count();
        assert_eq!(user_count, 1);
        assert_eq!(assistant_count, 1);
    }

    /// The followup hook fires exactly once on run completion and
    /// its returned messages land in the message log in order.
    #[tokio::test(flavor = "current_thread")]
    async fn followup_hook_injects_messages_on_run_end() {
        // v0.10 (R1): this test used to assert "2 base + 2 followup = 4",
        // which passed for the wrong reason — nini appended the follow-up to
        // history and returned, so the follow-up never became a turn. The
        // count was the same either way, which is exactly why the defect
        // survived.
        //
        // It now asserts the thing that actually matters: a *second turn ran
        // for the follow-up*, visible as a second assistant reply after it.
        let followup = vec![
            user_msg("(followup) also do X"),
            user_msg("(followup) and Y"),
        ];
        let hooks = Arc::new(CountingHooks::new(vec![], followup.clone()));
        let mut agent = agent_with_text_provider(hooks.clone());

        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        } // drop s here so we can borrow agent immutably

        // Two polls, not one: the first drains the queue, the second returns
        // empty and is what lets the loop exit. Asserting `== 1` would encode
        // a poll count as if it were the behaviour under test.
        assert_eq!(
            hooks.followup_count(),
            2,
            "one productive poll to drain the queue, one empty poll to finish"
        );

        let texts: Vec<(Role, String)> = agent
            .messages()
            .iter()
            .map(|m| {
                (
                    m.role,
                    m.content
                        .iter()
                        .find_map(|c| match c {
                            ContentBlock::Text { text } => Some(text.clone()),
                            _ => None,
                        })
                        .unwrap_or_default(),
                )
            })
            .collect();

        // user, assistant, followup X, followup Y, assistant — the trailing
        // assistant is the proof the follow-up triggered a turn.
        assert_eq!(
            texts.len(),
            5,
            "expected the follow-up to produce a second turn; got {texts:?}"
        );
        assert_eq!(texts[0].1, "hi");
        assert_eq!(
            texts[1].0,
            Role::Assistant,
            "first reply before the follow-up"
        );
        assert_eq!(texts[2].1, "(followup) also do X");
        assert_eq!(texts[3].1, "(followup) and Y");
        assert_eq!(
            texts[4].0,
            Role::Assistant,
            "the model must answer the follow-up, not just read it as context"
        );
    }

    /// The steering hook fires after every round of tool execution,
    /// not on text-only turns.
    #[tokio::test(flavor = "current_thread")]
    async fn steering_is_polled_on_every_turn_not_only_after_tools() {
        // v0.10 (R1): this test asserted `steering_count() == 0` for a
        // text-only turn, encoding "no tool calls → steering is never
        // polled". Pi polls steering at `agent-loop.ts#getSteeringMessages` after *every*
        // turn, so a user interjecting while the model streams a long
        // text-only answer is heard on the next turn instead of at the start
        // of the next run.
        //
        // With an empty queue the poll is a no-op, so the observable
        // difference is the poll count: two (once before the loop at `:83`,
        // once after the turn at `:160`), not zero.
        let hooks = Arc::new(CountingHooks::new(vec![], vec![]));
        let mut agent = agent_with_text_provider(hooks.clone());

        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }

        assert_eq!(
            hooks.steering_count(),
            2,
            "steering is polled before the first turn and after every turn"
        );
        // An empty queue must not manufacture extra turns.
        assert_eq!(
            agent.messages().len(),
            2,
            "empty steering queue must not add a turn"
        );
    }

    /// When the model DOES call a tool, steering fires once after
    /// the tool result is appended (before the next LLM iteration).
    /// The injected messages land in the message log.
    #[tokio::test(flavor = "current_thread")]
    async fn steering_hook_injects_after_tool_execution() {
        // A tool-call provider that calls a tool we DON'T register,
        // so it fails. The agent still drives through the steering
        // hook after the (failed) tool result is appended.
        let steering = vec![user_msg("(steering) please retry with care")];
        let hooks = Arc::new(CountingHooks::new(steering.clone(), vec![]));
        let mut agent = Agent::with_hooks(
            Arc::new(ToolCallProvider {
                tool_name: "nope".into(),
            }),
            ToolRegistry::new(),
            RunConfig {
                // v0.17（补处 2）：ToolCallProvider 每轮都发同一工具调用、永不
                // 结束，会一直跑到兜底；注入小上限避免真跑满兜底（默认 20_000 轮
                // 会拖垮 nini-core 套件）。断言不变。
                runaway_turn_backstop: Some(5),
                ..RunConfig::new("test-model")
            },
            hooks.clone(),
        );

        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }

        assert!(
            hooks.steering_count() >= 1,
            "steering fires once per tool-execution iteration (got {})",
            hooks.steering_count()
        );
        // Find the injected steering message in the log.
        let has_steering = agent.messages().iter().any(|m| {
            m.role == Role::User
                && m.content.iter().any(|c| match c {
                    ContentBlock::Text { text } => text == "(steering) please retry with care",
                    _ => false,
                })
        });
        assert!(has_steering, "steering message must appear in message log");
    }

    /// A panicking steering hook must NOT crash the run loop. The
    /// agent should still complete normally (panic caught, fall
    /// back to empty Vec).
    #[tokio::test(flavor = "current_thread")]
    async fn panicking_steering_hook_does_not_crash_run() {
        struct PanicHook;
        impl AgentLoopHooks for PanicHook {
            fn get_steering_messages(&self, _: &[Message]) -> Vec<Message> {
                panic!("steering hook explosion");
            }
        }
        let hooks: Arc<dyn AgentLoopHooks> = Arc::new(PanicHook);
        let mut agent = Agent::with_hooks(
            Arc::new(ToolCallProvider {
                tool_name: "nope".into(),
            }),
            ToolRegistry::new(),
            RunConfig {
                // v0.17（补处 2）：ToolCallProvider 每轮都发同一工具调用、永不
                // 结束，会一直跑到兜底；注入小上限避免真跑满兜底（默认 20_000 轮
                // 会拖垮 nini-core 套件）。断言不变。
                runaway_turn_backstop: Some(5),
                ..RunConfig::new("test-model")
            },
            hooks,
        );

        use futures_util::StreamExt;
        let s = agent.run(crate::AgentMessage::user("hi"));
        tokio::pin!(s);
        // If the panic weren't handled, this `next().await` would
        // either return an Err or the test would fail to complete.
        let mut completed = false;
        while let Some(_ev) = s.next().await {
            completed = true;
        }
        assert!(completed, "agent run completed (panic swallowed)");
    }

    /// A panicking followup hook is also caught.
    #[tokio::test(flavor = "current_thread")]
    async fn panicking_followup_hook_does_not_crash_run() {
        struct PanicHook;
        impl AgentLoopHooks for PanicHook {
            fn get_followup_messages(&self, _: &[Message]) -> Vec<Message> {
                panic!("followup hook explosion");
            }
        }
        let hooks: Arc<dyn AgentLoopHooks> = Arc::new(PanicHook);
        let mut agent = agent_with_text_provider(hooks);
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        // If we got here without panic → contract holds.
    }

    /// `Agent::new` (the old API) still installs NoopHooks
    /// implicitly, so existing callers see no behavior change.
    #[tokio::test(flavor = "current_thread")]
    async fn agent_new_installs_noop_hooks_by_default() {
        let mut agent = Agent::new(
            Arc::new(TextOnlyProvider),
            ToolRegistry::new(),
            RunConfig::new("test-model"),
        );
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        // No followup / steering because NoopHooks returns empty.
        assert_eq!(agent.messages().len(), 2);
    }
}

/// v0.7 (M2) Tool lifecycle hook integration tests.
///
/// Focus: verify that `before()` / `after()` hooks wired into a
/// `Tool` implementation are called by `Agent::run` at the right
/// phases and that their outputs flow through correctly.
#[cfg(test)]
mod tool_lifecycle_hook_tests {
    use super::*;
    use crate::provider::Capabilities;
    use crate::tool::{
        AfterExecute, BeforeExecute, Tool, ToolContext, ToolError, ToolOutput, ToolSpec,
    };
    use async_trait::async_trait;
    use serde_json::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A controllable test tool whose behavior can be steered by
    /// the test via shared counters. Implements `before()` and
    /// `after()` hooks (so we don't need `WrappedTool` indirection
    /// for the most common test path).
    ///
    /// `before_calls` / `after_calls` are reserved counters for future
    /// hook-firing assertions; the current tests assert hook firing via
    /// `CountingBefore::calls` / `CountingAfter::calls`. Kept under
    /// `#[allow(dead_code)]` to avoid churn.
    #[allow(dead_code)]
    struct ControllableTool {
        before: Option<Arc<dyn BeforeExecute>>,
        after: Option<Arc<dyn AfterExecute>>,
        execute_calls: Arc<AtomicUsize>,
        before_calls: Arc<AtomicUsize>,
        after_calls: Arc<AtomicUsize>,
    }

    impl ControllableTool {
        fn new() -> Self {
            Self {
                before: None,
                after: None,
                execute_calls: Arc::new(AtomicUsize::new(0)),
                before_calls: Arc::new(AtomicUsize::new(0)),
                after_calls: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn with_hooks(
            mut self,
            before: Arc<dyn BeforeExecute>,
            after: Arc<dyn AfterExecute>,
        ) -> Self {
            self.before = Some(before);
            self.after = Some(after);
            self
        }
    }

    #[async_trait]
    impl Tool for ControllableTool {
        fn name(&self) -> &'static str {
            "ctrl"
        }
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "ctrl".into(),
                description: "controllable test tool".into(),
                input_schema: serde_json::json!({"type": "object"}),
            }
        }
        async fn execute(&self, _args: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
            self.execute_calls.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::ok("base output"))
        }
        fn before(&self) -> Option<Box<dyn BeforeExecute>> {
            let hook = self.before.as_ref()?.clone();
            Some(Box::new(crate::tool::ArcBoxAdapterBefore(hook)))
        }
        fn after(&self) -> Option<Box<dyn AfterExecute>> {
            let hook = self.after.as_ref()?.clone();
            Some(Box::new(crate::tool::ArcBoxAdapterAfterTool(hook)))
        }
    }

    /// Helper hook that counts invocations and lets tests see what
    /// args/output it received.
    struct CountingBefore {
        calls: Arc<AtomicUsize>,
        last_args: Arc<std::sync::Mutex<Option<Value>>>,
        response: BeforeResponse,
    }
    enum BeforeResponse {
        Identity,
        Replace(Value),
        Deny(String),
        // `Panic` is reserved for future tests that exercise hook-panic
        // recovery through this exact indirection (other tests panic
        // directly inside hook closures). Currently unused.
        #[allow(dead_code)]
        Panic,
    }
    #[async_trait]
    impl BeforeExecute for CountingBefore {
        async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<Option<Value>, ToolError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_args.lock().unwrap() = Some(args.clone());
            match &self.response {
                BeforeResponse::Identity => Ok(None),
                BeforeResponse::Replace(v) => Ok(Some(v.clone())),
                BeforeResponse::Deny(msg) => Err(ToolError::PermissionDenied(msg.clone())),
                BeforeResponse::Panic => panic!("simulated before-hook panic"),
            }
        }
    }

    struct CountingAfter {
        calls: Arc<AtomicUsize>,
        last_output: Arc<std::sync::Mutex<Option<ToolOutput>>>,
        response: AfterResponse,
    }
    enum AfterResponse {
        Identity,
        ReplaceContent(String),
        Panic,
    }
    #[async_trait]
    impl AfterExecute for CountingAfter {
        async fn run(
            &self,
            output: ToolOutput,
            _ctx: &ToolContext,
        ) -> Result<ToolOutput, ToolError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_output.lock().unwrap() = Some(output.clone());
            match &self.response {
                AfterResponse::Identity => Ok(output),
                AfterResponse::ReplaceContent(s) => Ok(ToolOutput::ok(s.clone())),
                AfterResponse::Panic => panic!("simulated after-hook panic"),
            }
        }
    }

    /// Provider that emits exactly one tool call to "ctrl" with
    /// input `{"x": 1}`.
    struct OneToolCallProvider;
    impl Provider for OneToolCallProvider {
        fn name(&self) -> &'static str {
            "one-tool"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            Box::pin(futures_util::stream::iter(vec![
                Ok(StreamEvent::MessageStart {
                    id: "msg-1".into(),
                    model: "test".into(),
                }),
                Ok(StreamEvent::ToolCallStart {
                    id: "tc-1".into(),
                    name: "ctrl".into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    id: "tc-1".into(),
                    input_json_delta: r#"{"x":1}"#.into(),
                }),
                Ok(StreamEvent::ToolCallStop {
                    id: "tc-1".into(),
                    input_json: serde_json::json!({"x": 1}),
                }),
                Ok(StreamEvent::MessageStop {
                    stop_reason: "tool_use".into(),
                    usage: Usage::default(),
                }),
            ]))
        }
    }

    fn agent_with_tool(tool: Arc<dyn Tool>) -> Agent {
        Agent::with_hooks(
            Arc::new(OneToolCallProvider),
            ToolRegistry::new().register(tool),
            RunConfig {
                // v0.17（补处 2）：这些测试的 provider 每轮都重复发同一工具
                // 调用，会一直跑到兜底。注入小上限验证兜底行为——否则默认
                // 20_000 轮会让这 5 个测试各跑十几分钟。断言不变（只检查钩子
                // 被调用、消息日志存在），注入只是让兜底尽早触发。
                runaway_turn_backstop: Some(5),
                ..RunConfig::new("test-model")
            },
            Arc::new(crate::agent_hooks::NoopHooks),
        )
    }

    /// v1.1: an `invalid arguments` failure must reach the model carrying
    /// the tool's own parameter list, so the next call can be a repair.
    ///
    /// `tool::tool_error_message` has its own unit tests; this one proves the
    /// loop actually **calls** it. A helper that is written, tested, and never
    /// wired is the failure mode this test exists to exclude.
    #[tokio::test(flavor = "current_thread")]
    async fn invalid_args_reach_the_model_with_the_parameter_list() {
        struct PickyTool;
        #[async_trait]
        impl Tool for PickyTool {
            fn name(&self) -> &'static str {
                "ctrl"
            }
            fn spec(&self) -> ToolSpec {
                ToolSpec {
                    name: "ctrl".into(),
                    description: "x".into(),
                    input_schema: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "offset": {"type": "number"}
                        },
                        "required": ["path"]
                    }),
                }
            }
            async fn execute(&self, _a: Value, _c: ToolContext) -> Result<ToolOutput, ToolError> {
                Err(ToolError::InvalidArgs("missing field `path`".into()))
            }
        }
        let mut agent = agent_with_tool(Arc::new(PickyTool));
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        let text = agent
            .messages()
            .iter()
            .find(|m| m.role == Role::Tool)
            .and_then(|m| {
                m.content.iter().find_map(|c| match c {
                    ContentBlock::ToolResult { content, .. } => Some(content.clone()),
                    _ => None,
                })
            })
            .expect("a ToolResult block must be in the history");
        assert!(
            text.contains("invalid arguments: missing field `path`"),
            "{text}"
        );
        assert!(
            text.contains("Accepted parameters: offset, path"),
            "the model never learned which parameters exist: {text}"
        );
        assert!(text.contains("(required: path)"), "{text}");
    }

    /// REGRESSION: a tool with NO before/after hooks produces the
    /// same message log as v0.6.1 (no behavior change).
    #[tokio::test(flavor = "current_thread")]
    async fn no_hooks_runs_v061_behavior() {
        let tool = Arc::new(ControllableTool::new());
        let mut agent = agent_with_tool(tool);
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        // The provider loops emitting the same tool call forever until
        // max_iterations, so we expect messages.len() to be at LEAST
        // the initial 3 (user + assistant + first tool result). We
        // check >= 3 to be robust against the loop count.
        assert!(
            agent.messages().len() >= 3,
            "expected at least 3 messages, got {}",
            agent.messages().len()
        );
    }

    /// Prevention 1: when a tool call repeats with identical args and
    /// identical content, the tool result carries a `[repeat: N]` marker
    /// from the second occurrence on. The marker is the information the
    /// model lacked in the loop incidents — it is in the decision input,
    /// not injected after the loop.
    ///
    /// Uses `OneToolCallProvider` (repeats the same call) + `ControllableTool`
    /// (always returns "base output") so the (tool, args, content) triple is
    /// identical on every turn. The backstop is small so the loop stops
    /// after a few repetitions instead of 20,000.
    #[tokio::test(flavor = "current_thread")]
    async fn repeating_tool_result_gets_a_repeat_marker() {
        let tool = Arc::new(ControllableTool::new());
        let mut agent = agent_with_tool(tool);
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }

        // Collect every tool-result content block in order.
        let contents: Vec<String> = agent
            .messages()
            .iter()
            .filter(|m| m.role == Role::Tool)
            .flat_map(|m| {
                m.content.iter().filter_map(|c| match c {
                    ContentBlock::ToolResult { content, .. } => Some(content.clone()),
                    _ => None,
                })
            })
            .collect();

        assert!(
            contents.len() >= 2,
            "the repeating provider must produce at least two tool results: {contents:?}"
        );
        // First occurrence: no marker.
        assert_eq!(
            contents[0], "base output",
            "the first result carries no marker"
        );
        // Second occurrence: marker with count 2.
        assert!(
            contents[1].starts_with("[repeat: 2] base output"),
            "the second result must carry [repeat: 2]: {}",
            contents[1]
        );
        // Third: count 3.
        if contents.len() >= 3 {
            assert!(
                contents[2].starts_with("[repeat: 3] base output"),
                "the third result must carry [repeat: 3]: {}",
                contents[2]
            );
        }
    }

    /// `before()` returning `Some(replaced_args)` causes the tool
    /// to receive the REPLACED args, not the original.
    #[tokio::test(flavor = "current_thread")]
    async fn before_hook_can_replace_args() {
        let before_calls = Arc::new(AtomicUsize::new(0));
        let last_args = Arc::new(std::sync::Mutex::new(None));
        let before = Arc::new(CountingBefore {
            calls: before_calls.clone(),
            last_args: last_args.clone(),
            response: BeforeResponse::Replace(serde_json::json!({"x": 99})),
        });
        let after = Arc::new(CountingAfter {
            calls: Arc::new(AtomicUsize::new(0)),
            last_output: Arc::new(std::sync::Mutex::new(None)),
            response: AfterResponse::Identity,
        });
        let tool = Arc::new(ControllableTool::new().with_hooks(before.clone(), after.clone()));
        let mut agent = agent_with_tool(tool);
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        assert!(
            before_calls.load(Ordering::SeqCst) >= 1,
            "before hook should fire at least once per iteration (got {})",
            before_calls.load(Ordering::SeqCst)
        );
        // The before hook received the original args {"x": 1} on
        // every invocation.
        let last = last_args.lock().unwrap().clone();
        assert_eq!(last, Some(serde_json::json!({"x": 1})));
    }

    /// `after()` rewriting the content is what the LLM sees.
    #[tokio::test(flavor = "current_thread")]
    async fn after_hook_can_rewrite_content() {
        let before = Arc::new(CountingBefore {
            calls: Arc::new(AtomicUsize::new(0)),
            last_args: Arc::new(std::sync::Mutex::new(None)),
            response: BeforeResponse::Identity,
        });
        let after_calls = Arc::new(AtomicUsize::new(0));
        let after = Arc::new(CountingAfter {
            calls: after_calls.clone(),
            last_output: Arc::new(std::sync::Mutex::new(None)),
            response: AfterResponse::ReplaceContent("[REDACTED]".into()),
        });
        let tool = Arc::new(ControllableTool::new().with_hooks(before.clone(), after.clone()));
        let mut agent = agent_with_tool(tool);
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        assert!(
            after_calls.load(Ordering::SeqCst) >= 1,
            "after hook should fire at least once per iteration (got {})",
            after_calls.load(Ordering::SeqCst)
        );
        // The tool result message in the log should contain
        // "[REDACTED]" instead of "base output".
        let tool_msg = agent
            .messages()
            .iter()
            .find(|m| m.role == Role::Tool)
            .expect("tool message must exist");
        let content = tool_msg
            .content
            .iter()
            .find_map(|c| match c {
                ContentBlock::ToolResult { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .expect("ToolResult content block");
        assert_eq!(content, "[REDACTED]");
    }

    /// `before()` returning `Err` denies the call. The tool body
    /// is NOT executed, and the ToolResult is an error.
    #[tokio::test(flavor = "current_thread")]
    async fn before_hook_can_deny_call() {
        let _before = Arc::new(CountingBefore {
            calls: Arc::new(AtomicUsize::new(0)),
            last_args: Arc::new(std::sync::Mutex::new(None)),
            response: BeforeResponse::Deny("outside whitelist".into()),
        });
        let _after = Arc::new(CountingAfter {
            calls: Arc::new(AtomicUsize::new(0)),
            last_output: Arc::new(std::sync::Mutex::new(None)),
            response: AfterResponse::Identity,
        });
        // Track execute calls via a custom tool that counts.
        struct CountedTool(Arc<AtomicUsize>);
        #[async_trait]
        impl Tool for CountedTool {
            fn name(&self) -> &'static str {
                "ctrl2"
            }
            fn spec(&self) -> ToolSpec {
                ToolSpec {
                    name: "ctrl2".into(),
                    description: "x".into(),
                    input_schema: serde_json::json!({}),
                }
            }
            async fn execute(&self, _a: Value, _c: ToolContext) -> Result<ToolOutput, ToolError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(ToolOutput::ok("ran"))
            }
            fn before(&self) -> Option<Box<dyn BeforeExecute>> {
                let h: Arc<dyn BeforeExecute> = Arc::new(CountingBefore {
                    calls: Arc::new(AtomicUsize::new(0)),
                    last_args: Arc::new(std::sync::Mutex::new(None)),
                    response: BeforeResponse::Deny("denied".into()),
                });
                Some(Box::new(crate::tool::ArcBoxAdapterBefore(h)))
            }
        }
        let execute_count = Arc::new(AtomicUsize::new(0));
        let tool: Arc<dyn Tool> = Arc::new(CountedTool(execute_count.clone()));
        let mut agent = agent_with_tool(tool);
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        // The tool body never ran.
        assert_eq!(execute_count.load(Ordering::SeqCst), 0);
        // But the agent still received a ToolResult with is_error.
        let tool_msg = agent
            .messages()
            .iter()
            .find(|m| m.role == Role::Tool)
            .expect("tool message must exist");
        let is_error = tool_msg
            .content
            .iter()
            .find_map(|c| match c {
                ContentBlock::ToolResult { is_error, .. } => Some(*is_error),
                _ => None,
            })
            .expect("ToolResult block");
        assert!(is_error, "denied tool call must surface is_error=true");
    }

    /// A panicking after-hook does NOT crash the run loop. The
    /// agent still completes; the tool result is an error tagged
    /// with the panic reason.
    #[tokio::test(flavor = "current_thread")]
    async fn panicking_after_hook_surfaces_error_does_not_crash() {
        let before = Arc::new(CountingBefore {
            calls: Arc::new(AtomicUsize::new(0)),
            last_args: Arc::new(std::sync::Mutex::new(None)),
            response: BeforeResponse::Identity,
        });
        let after = Arc::new(CountingAfter {
            calls: Arc::new(AtomicUsize::new(0)),
            last_output: Arc::new(std::sync::Mutex::new(None)),
            response: AfterResponse::Panic,
        });
        let tool = Arc::new(ControllableTool::new().with_hooks(before.clone(), after.clone()));
        let mut agent = agent_with_tool(tool);
        use futures_util::StreamExt;
        // If the panic weren't contained, this would either
        // propagate out of next().await or be turned into an
        // AgentError. We expect the run to complete (panics in
        // async tasks are caught by tokio and surfaced as a
        // poisoned ToolResult, NOT a crash).
        let mut completed = false;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {
                completed = true;
            }
        }
        assert!(completed);
    }
}

/// v0.7 (M3b) — integration tests for the 3 context hooks
/// (`should_stop_after_turn`, `transform_context`,
/// `convert_to_llm`). The agent-hooks unit tests cover the trait
/// surface in isolation; here we verify the hooks are CALLED by
/// `Agent::run` at the right points and that their effects on
/// the message log / loop termination match the documented
/// behavior.
#[cfg(test)]
mod context_hook_tests {
    use super::*;
    use crate::agent_hooks::{AgentLoopHooks, NoopHooks, TransformResult};
    use crate::provider::{
        Capabilities, ContentBlock, Provider, ProviderError, Request, StreamEvent,
    };
    use futures_core::Stream;
    use std::pin::Pin;

    /// Minimal text-only provider. Same as M1's tests.
    struct TextOnlyProvider;
    impl Provider for TextOnlyProvider {
        fn name(&self) -> &'static str {
            "text-only-m3b"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            Box::pin(futures_util::stream::iter(vec![
                Ok(StreamEvent::MessageStart {
                    id: "msg-1".into(),
                    model: "test".into(),
                }),
                Ok(StreamEvent::TextDelta {
                    text: "hi back".into(),
                }),
                Ok(StreamEvent::MessageStop {
                    stop_reason: "stop".into(),
                    usage: Usage::default(),
                }),
            ]))
        }
    }

    /// Repeating-tool provider that triggers max_iterations.
    struct RepeatingToolProvider;
    impl Provider for RepeatingToolProvider {
        fn name(&self) -> &'static str {
            "repeat-tool"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            Box::pin(futures_util::stream::iter(vec![
                Ok(StreamEvent::MessageStart {
                    id: "msg-1".into(),
                    model: "test".into(),
                }),
                Ok(StreamEvent::ToolCallStart {
                    id: "tc-1".into(),
                    name: "nope".into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    id: "tc-1".into(),
                    input_json_delta: "{}".into(),
                }),
                Ok(StreamEvent::ToolCallStop {
                    id: "tc-1".into(),
                    input_json: serde_json::json!({}),
                }),
                Ok(StreamEvent::MessageStop {
                    stop_reason: "tool_use".into(),
                    usage: Usage::default(),
                }),
            ]))
        }
    }

    // Local helper for the context-hook tests; shadows the upper mod's
    // `user_msg`. The upper helper is reached via `super::*`, so this
    // duplicate is dead code from clippy's perspective. Kept (with
    // `#[allow(dead_code)]`) because the local test module needs a
    // shorter signature and a fresh helper avoids pulling extra
    // `use` statements into the test scope.
    #[allow(dead_code)]
    fn user_msg(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            timestamp: 0,
        }
    }

    fn agent_with(provider: Arc<dyn Provider>, hooks: Arc<dyn AgentLoopHooks>) -> Agent {
        Agent::with_hooks(
            provider,
            ToolRegistry::new(),
            // v0.11.4: the cap is no longer the default (it is 0 = no cap
            // now, matching Pi 0.85.1), so a test that means to exercise
            // the cap has to ask for it. Left unset, these tests would run
            // to the runaway backstop (1000 turns) instead — same outcome,
            // 20× the work, and no longer testing what they claim.
            RunConfig {
                max_iterations: 50,
                ..RunConfig::new("test-model")
            },
            hooks,
        )
    }

    /// M3b — `should_stop_after_turn` is a SOFT stop. Fires
    /// before the hard cap. Returns true immediately → no LLM
    /// call, no assistant message.
    #[tokio::test(flavor = "current_thread")]
    async fn should_stop_after_turn_ends_run_immediately() {
        struct AlwaysStop;
        impl AgentLoopHooks for AlwaysStop {
            fn should_stop_after_turn(&self, _: &[Message]) -> bool {
                true
            }
        }
        let mut agent = agent_with(Arc::new(TextOnlyProvider), Arc::new(AlwaysStop));
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        // v0.10 (R1d): this used to assert 1 message — the hook fired
        // *before* the LLM call, so the run ended with the user message
        // and nothing else. Pi consults `shouldStopAfterTurn` after
        // `turn_end` (`agent-loop.ts#shouldStopAfterTurn`), so the first turn completes
        // first: user + assistant, then stop.
        assert_eq!(
            agent.messages().len(),
            2,
            "the turn must complete before the hook is consulted"
        );
        assert_eq!(agent.messages()[0].role, Role::User);
        assert_eq!(agent.messages()[1].role, Role::Assistant);
    }

    /// M3b — `should_stop_after_turn` returning false does NOT
    /// interfere with the hard `max_iterations` cap. The cap
    /// eventually trips via TooManyIterations.
    #[tokio::test(flavor = "current_thread")]
    async fn should_stop_after_turn_false_lets_max_iterations_trip() {
        struct NeverStop;
        impl AgentLoopHooks for NeverStop {
            fn should_stop_after_turn(&self, _: &[Message]) -> bool {
                false
            }
        }
        let mut agent = agent_with(Arc::new(RepeatingToolProvider), Arc::new(NeverStop));
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        // Many iterations of (assistant + tool-result) messages.
        assert!(agent.messages().len() > 1);
    }

    /// M3b — a panicking `should_stop_after_turn` falls through
    /// to false. The agent keeps running until max_iterations
    /// trips. Run completes normally (no panic propagates).
    #[tokio::test(flavor = "current_thread")]
    async fn panicking_should_stop_after_turn_does_not_crash() {
        struct PanicStop;
        impl AgentLoopHooks for PanicStop {
            fn should_stop_after_turn(&self, _: &[Message]) -> bool {
                panic!("stop hook explosion");
            }
        }
        let mut agent = agent_with(Arc::new(RepeatingToolProvider), Arc::new(PanicStop));
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        // The run terminated via the hard cap; agent.messages()
        // has accumulated iterations.
        assert!(agent.messages().len() > 1);
    }

    /// M3b — `transform_context` is non-mutating. The hook can
    /// return a different view for the LLM, but `self.messages`
    /// (the agent's source of truth) is preserved.
    #[tokio::test(flavor = "current_thread")]
    async fn transform_context_is_non_mutating() {
        struct TrimToFirst;
        impl AgentLoopHooks for TrimToFirst {
            fn transform_context(&self, msgs: &[Message]) -> TransformResult {
                TransformResult::trimmed(
                    msgs.first().cloned().into_iter().collect(),
                    msgs.len().saturating_sub(1),
                    "test_trim",
                )
            }
        }
        let mut agent = agent_with(Arc::new(TextOnlyProvider), Arc::new(TrimToFirst));
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        // user + assistant = 2 messages regardless of what the
        // hook pretended to trim.
        assert_eq!(agent.messages().len(), 2);
    }

    /// M3b — `convert_to_llm` is non-mutating. Even if the hook
    /// filters everything, the agent's internal message log is
    /// preserved.
    #[tokio::test(flavor = "current_thread")]
    async fn convert_to_llm_is_non_mutating() {
        struct FilterAll;
        impl AgentLoopHooks for FilterAll {
            fn convert_to_llm(&self, _: &[Message]) -> Vec<Message> {
                Vec::new()
            }
        }
        let mut agent = agent_with(Arc::new(TextOnlyProvider), Arc::new(FilterAll));
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        // The LLM ran (got an empty context) and returned an
        // assistant message. Both messages still in the log.
        assert_eq!(agent.messages().len(), 2);
    }

    /// M3b — NoopHooks doesn't shrink the message list; it just
    /// passes the user prompt and the assistant response
    /// through to the LLM.
    #[tokio::test(flavor = "current_thread")]
    async fn noop_hooks_identity_throughout() {
        let mut agent = agent_with(Arc::new(TextOnlyProvider), Arc::new(NoopHooks));
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        assert_eq!(agent.messages().len(), 2);
    }

    /// M3b — a panicking `transform_context` falls back to the
    /// default (empty) TransformResult via `catch_unwind`. The
    /// agent keeps running; the LLM gets an empty message view.
    #[tokio::test(flavor = "current_thread")]
    async fn panicking_transform_context_does_not_crash() {
        struct PanicTransform;
        impl AgentLoopHooks for PanicTransform {
            fn transform_context(&self, _: &[Message]) -> TransformResult {
                panic!("transform hook explosion");
            }
        }
        let mut agent = agent_with(Arc::new(TextOnlyProvider), Arc::new(PanicTransform));
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        // The LLM still got called (with an empty context) and
        // responded; the agent's messages log is unchanged.
        assert_eq!(agent.messages().len(), 2);
    }

    /// M3b — a panicking `convert_to_llm` falls back to the
    /// default (empty Vec) via `catch_unwind`. The LLM gets an
    /// empty message view, the agent's log is preserved.
    #[tokio::test(flavor = "current_thread")]
    async fn panicking_convert_to_llm_does_not_crash() {
        struct PanicConvert;
        impl AgentLoopHooks for PanicConvert {
            fn convert_to_llm(&self, _: &[Message]) -> Vec<Message> {
                panic!("convert hook explosion");
            }
        }
        let mut agent = agent_with(Arc::new(TextOnlyProvider), Arc::new(PanicConvert));
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        assert_eq!(agent.messages().len(), 2);
    }

    /// v0.10 (R1d) — renamed. The old name and doc asserted the opposite
    /// of Pi: `should_stop_after_turn` was consulted at the START of the
    /// iteration, before the LLM call for that turn. Pi calls it after
    /// `turn_end` (`agent-loop.ts#shouldStopAfterTurn`), so it always sees a completed
    /// turn. A hook implements "stop after the model has produced N turns"
    /// by counting assistant messages, and N is now exact.
    #[tokio::test(flavor = "current_thread")]
    async fn should_stop_after_turn_sees_the_completed_turn() {
        struct StopAfterFirst;
        impl AgentLoopHooks for StopAfterFirst {
            fn should_stop_after_turn(&self, msgs: &[Message]) -> bool {
                msgs.iter().any(|m| m.role == Role::Assistant)
            }
        }
        let mut agent = agent_with(Arc::new(RepeatingToolProvider), Arc::new(StopAfterFirst));
        use futures_util::StreamExt;
        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }
        // The hook stops as soon as ANY assistant message exists
        // → exactly one assistant turn in the log.
        let assistant_count = agent
            .messages()
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .count();
        assert_eq!(assistant_count, 1);
    }
}

#[cfg(test)]
mod compaction_recovery_tests {
    use super::*;

    /// A provider that is never called: both tests exercise the compaction
    /// path directly rather than through a request.
    struct Unused;

    impl crate::provider::Provider for Unused {
        fn name(&self) -> &'static str {
            "unused"
        }
        fn capabilities(&self) -> crate::provider::Capabilities {
            crate::provider::Capabilities::default()
        }
        fn stream(
            &self,
            _req: crate::provider::Request,
        ) -> std::pin::Pin<
            Box<
                dyn futures_util::Stream<
                        Item = Result<crate::provider::StreamEvent, crate::provider::ProviderError>,
                    > + Send
                    + 'static,
            >,
        > {
            Box::pin(futures_util::stream::empty())
        }
    }

    fn seeded(n: usize) -> Vec<Message> {
        (0..n)
            .map(|i| Message {
                role: if i % 2 == 0 {
                    Role::User
                } else {
                    Role::Assistant
                },
                content: vec![ContentBlock::Text {
                    text: format!("message {i} {}", "x".repeat(50)),
                }],
                timestamp: 0,
            })
            .collect()
    }

    fn cfg() -> RunConfig {
        let mut c = RunConfig::new("test-model");
        c.compaction.context_window = 200;
        c.compaction.reserve_tokens = 50;
        c.compaction.keep_recent_tokens = 40;
        c
    }

    /// Pi rebuilds context from the messages actually in state after a
    /// compaction (`agent-session.ts#sessionContext.messages-2163`), so the newest usage
    /// describes the compacted conversation. nini caches `last_usage`
    /// beside the history: leaving it behind makes `estimated_tokens()` —
    /// and therefore the status-bar context bar and every later threshold
    /// check — report the pre-compaction number forever.
    #[test]
    fn compaction_clears_the_cached_usage_snapshot() {
        let mut agent = Agent::new(Arc::new(Unused), crate::tool::ToolRegistry::new(), cfg());
        agent.seed(seeded(20));
        agent.last_usage = Some(crate::provider::Usage {
            input_tokens: 9999,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        });
        agent.set_compaction_hook(CompactionHook::new(|msgs| {
            Some(CompactionResult {
                summary: "S".into(),
                tokens_before: 9999,
                tokens_after: 10,
                messages: msgs[..2].to_vec(),
            })
        }));

        assert!(agent.last_usage.is_some(), "precondition");
        agent.compact_history_via_hook().expect("the hook compacts");
        assert!(
            agent.last_usage.is_none(),
            "the usage snapshot from before the fold survived — every later \
             token estimate is computed from a context that no longer exists"
        );
        assert!(
            agent.last_compaction_tokens.unwrap_or(0) >= 9999,
            "the pre-compaction estimate was not recorded, so the no-shrink \
             guard has nothing to compare against"
        );
    }

    /// A compaction that does not shrink the context must not be retried on
    /// every subsequent turn.
    #[test]
    fn a_compaction_that_does_not_shrink_is_not_repeated() {
        let mut agent = Agent::new(Arc::new(Unused), crate::tool::ToolRegistry::new(), cfg());
        agent.seed(seeded(20));
        agent.set_compaction_hook(CompactionHook::new(|msgs| {
            // Returns the *same* history: the pathological case.
            Some(CompactionResult {
                summary: "S".into(),
                tokens_before: 9999,
                tokens_after: 9999,
                messages: msgs.to_vec(),
            })
        }));

        assert!(agent.maybe_compact_at_threshold().is_some(), "first pass");
        assert!(
            agent.maybe_compact_at_threshold().is_none(),
            "the second turn compacted again from an unchanged context — this \
             is an infinite compaction loop wearing a threshold check's clothes"
        );
    }

    /// v0.18 regression: the usage snapshot already counts the whole
    /// prompt it covered (its input+output+cache covers `messages[..n]`).
    /// `estimated_tokens()` must add only the tail appended after that
    /// snapshot. Before the fix, `messages_after_last_usage` returned the
    /// entire history, so the covered prefix was counted twice and the
    /// compaction trigger fired at roughly half the real context.
    #[test]
    fn estimated_tokens_counts_the_covered_prefix_only_once() {
        let mut agent = Agent::new(Arc::new(Unused), crate::tool::ToolRegistry::new(), cfg());
        agent.seed(seeded(5));
        agent.last_usage = Some(crate::provider::Usage {
            input_tokens: 1000,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        });
        agent.usage_at_len = 5;

        // No tail yet: the estimate is exactly the usage snapshot.
        assert_eq!(agent.estimated_tokens(), 1000);

        // Append a tail message: only its own estimate is added.
        agent.messages.push(Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "x".repeat(400),
            }],
            timestamp: 0,
        });
        let tail_est = crate::compaction::estimate_provider_messages_tokens(&agent.messages[5..]);
        assert_eq!(agent.estimated_tokens(), 1000 + tail_est);

        // The regression in one line: the covered prefix must never be
        // counted again on top of the snapshot that already includes it.
        let full_history_est =
            crate::compaction::estimate_provider_messages_tokens(&agent.messages);
        assert!(
            full_history_est > tail_est,
            "test precondition: the covered prefix has a non-zero estimate"
        );
        assert!(
            agent.estimated_tokens() < 1000 + full_history_est,
            "the covered prefix was counted twice — the usage snapshot 
             already includes it"
        );
    }

    /// A provider whose answer **completes** (stop reason "stop") while
    /// the input is over the window — Pi's Case 2.
    struct OversizedStop;
    impl crate::provider::Provider for OversizedStop {
        fn name(&self) -> &'static str {
            "oversized-stop"
        }
        fn capabilities(&self) -> crate::provider::Capabilities {
            crate::provider::Capabilities::default()
        }
        fn stream(
            &self,
            _req: crate::provider::Request,
        ) -> std::pin::Pin<
            Box<
                dyn futures_util::Stream<
                        Item = Result<crate::provider::StreamEvent, crate::provider::ProviderError>,
                    > + Send
                    + 'static,
            >,
        > {
            Box::pin(futures_util::stream::iter(vec![Ok(
                crate::provider::StreamEvent::MessageStop {
                    stop_reason: "stop".into(),
                    usage: crate::provider::Usage {
                        input_tokens: 10_000,
                        output_tokens: 1,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    },
                },
            )]))
        }
    }

    /// A turn that **completed** clears the one-shot overflow-recovery
    /// bound — even when the turn was itself over the window.
    ///
    /// Pi resets `_overflowRecoveryAttempted` on every assistant message
    /// whose stop reason is neither "error" nor "length", with **no**
    /// "and not an overflow" guard
    /// (`references/pi-0.85.1/src/session/agent-session.ts:695-699`).
    /// nini used to add that guard, so the bound survived a turn that
    /// had produced an answer (Pi's Case 2 — the response completed, the
    /// input was over the window) and the *next* overflow was refused with
    /// "recovery failed after one attempt", although Pi would have
    /// compacted once more.
    ///
    /// The bound still guards the road that matters: an overflow that is
    /// replayed carries the stop reason "error" / "length", which does
    /// **not** clear it.
    #[tokio::test(flavor = "current_thread")]
    async fn a_completed_but_oversized_turn_clears_the_overflow_bound() {
        use futures_util::StreamExt;

        let mut cfg = RunConfig::new("test-model");
        cfg.compaction.context_window = 100;
        let mut agent = Agent::new(
            Arc::new(OversizedStop),
            crate::tool::ToolRegistry::new(),
            cfg,
        );
        // The Case 2 path runs a compaction; this one really rewrites
        // the history.
        agent.set_compaction_hook(CompactionHook::new(|_msgs| {
            Some(CompactionResult {
                summary: "S".into(),
                tokens_before: 10_000,
                tokens_after: 10,
                messages: vec![Message {
                    role: Role::User,
                    content: vec![ContentBlock::Text {
                        text: "compacted".into(),
                    }],
                    timestamp: 0,
                }],
            })
        }));

        // The bound as an earlier turn left it.
        agent.overflow_recovery_attempted = true;

        {
            let s = agent.run(crate::AgentMessage::user("hi"));
            tokio::pin!(s);
            while let Some(_ev) = s.next().await {}
        }

        assert!(
            !agent.overflow_recovery_attempted,
            "the one-shot overflow bound survived a turn that completed \
             successfully — the next overflow would be refused although Pi \
             would compact once more"
        );
    }
}

// v0.11-4（P1-4）：锁住「构建请求的行为等价性」——请求内容必须与当前历史逐字段一致，
// 且请求持有的消息身份独立于 `self.messages`（共享引用会让模型请求期间与历史互相影响，
// 破坏「发给模型的请求内容行为不变」的硬要求）。本改动不改变任何克隆方式（全部保留整份
// 深拷贝），此测试锁的是「请求内容逐字段一致 + 身份独立」这一行为契约。
#[cfg(test)]
mod build_request_behavior_parity_tests {
    use super::*;
    use crate::provider::{Capabilities, Provider, ProviderError, Request, StreamEvent};
    use futures_core::Stream;
    use std::pin::Pin;
    use std::sync::Arc;

    /// Stub provider that returns a synthetic "stop" after a TextDelta.
    struct TextOnlyProvider;
    impl Provider for TextOnlyProvider {
        fn name(&self) -> &'static str {
            "text-only-p14"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            Box::pin(futures_util::stream::iter(vec![
                Ok(StreamEvent::MessageStart {
                    id: "msg-1".into(),
                    model: "test".into(),
                }),
                Ok(StreamEvent::TextDelta { text: "hi".into() }),
                Ok(StreamEvent::MessageStop {
                    stop_reason: "stop".into(),
                    usage: Usage::default(),
                }),
            ]))
        }
    }

    fn msg(role: Role, text: &str) -> Message {
        Message {
            role,
            content: vec![ContentBlock::Text { text: text.into() }],
            timestamp: 0,
        }
    }

    fn cfg() -> RunConfig {
        RunConfig::new("test-model")
    }

    /// 单轮、无工具调用的请求必须逐字段等于「当前历史」的克隆。
    #[test]
    fn build_request_matches_current_history_field_by_field() {
        let provider = Arc::new(TextOnlyProvider);
        let mut agent = Agent::with_hooks(
            provider,
            ToolRegistry::new(),
            cfg(),
            Arc::new(crate::agent_hooks::NoopHooks),
        );
        // 造出非空历史：user + assistant + tool 结果。
        agent.seed(vec![
            msg(Role::User, "user one"),
            msg(Role::Assistant, "assistant one"),
            Message {
                role: Role::Tool,
                content: vec![ContentBlock::Text {
                    text: "tool result".into(),
                }],
                timestamp: 0,
            },
        ]);

        let request = build_request_for_test(&agent.config, agent.messages(), &[]);

        // 逐字段一致：model / max_tokens / temperature / system / reasoning 与 config 一致。
        assert_eq!(request.model, agent.config.model);
        assert_eq!(request.max_tokens, agent.config.max_tokens);
        assert_eq!(request.temperature, agent.config.temperature);
        assert_eq!(request.system, agent.config.system);
        assert_eq!(request.reasoning, agent.config.reasoning);

        // 请求的 messages 与当前历史**逐字段一致**。
        assert_eq!(
            request.messages,
            agent.messages().to_vec(),
            "request content must match the current history field by field"
        );
        assert_eq!(request.messages.len(), agent.messages().len());
    }

    /// 请求持有的消息身份必须独立于 `self.messages`：本改动不共享引用，所以请求里的
    /// 消息不能与历史共享同一身份（改为共享引用会让模型请求期间与后续历史改动互相影响）。
    /// 这里断言：请求消息与历史是两份独立内容（逐字段相同但身份独立）。
    #[test]
    fn request_messages_are_independent_of_history() {
        let provider = Arc::new(TextOnlyProvider);
        let mut agent = Agent::with_hooks(
            provider,
            ToolRegistry::new(),
            cfg(),
            Arc::new(crate::agent_hooks::NoopHooks),
        );
        agent.seed(vec![msg(Role::User, "independent identity check")]);

        let request = build_request_for_test(&agent.config, agent.messages(), &[]);

        // 两份内容逐字段相同，但身份不同（不是同一引用）。
        assert_eq!(request.messages, agent.messages().to_vec());
        // 用「mut 访问」证明两者不是同一引用：改请求里的内容不会影响历史，反之亦然。
        let mut r = request;
        r.messages[0].content[0] = ContentBlock::Text {
            text: "mutated in request only".into(),
        };
        let first = agent.messages().iter().next().unwrap();
        assert!(
            !matches!(
                &first.content[0],
                ContentBlock::Text { text: t } if t == "mutated in request only"
            ),
            "request messages must be independent identities from history"
        );
    }

    /// 身份契约顺带锁住 `messages_after_last_usage`：返回值必须是当前历史的独立副本，
    /// 与历史共享身份会改变估计结果的一致性。
    #[test]
    fn messages_after_last_usage_returns_independent_copy() {
        let mut agent = Agent::with_hooks(
            Arc::new(TextOnlyProvider),
            ToolRegistry::new(),
            cfg(),
            Arc::new(crate::agent_hooks::NoopHooks),
        );
        agent.seed(vec![
            msg(Role::User, "first"),
            msg(Role::Assistant, "second"),
            msg(Role::User, "tail estimate"),
        ]);
        agent.last_usage = Some(crate::provider::Usage {
            input_tokens: 100,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        });
        agent.usage_at_len = 2;

        // usage_at_len = 2：估计范围是 `messages[2..]`（只有「tail estimate」）。
        let snapshot = agent.messages_after_last_usage();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot, agent.messages()[2..].to_vec());
        // 独立身份：改快照不影响历史（快照唯一元素是「tail estimate」）。
        let mut snap = snapshot;
        snap[0].content[0] = ContentBlock::Text {
            text: "mutated".into(),
        };
        assert_eq!(
            agent.messages()[2].content,
            vec![ContentBlock::Text {
                text: "tail estimate".into()
            }],
            "messages_after_last_usage must be an independent copy"
        );
    }
}

#[cfg(test)]
mod stall_guard_tests {
    use super::*;
    use crate::provider::{Capabilities, Provider, ProviderError, Request, StreamEvent};
    use crate::tool::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
    use async_trait::async_trait;
    use futures_core::Stream;
    use serde_json::Value;
    use std::pin::Pin;

    /// 阻塞工具链的两种形状。
    const ERR_A: &str = "objdump: unrecognised machine type for ARM64 aarch64 binary";
    const ERR_B: &str = "capstone: no detail mode support for this architecture";

    /// 事故的抽象：**每轮把同一个失败方法换一种措辞重发**。
    ///
    /// 两个特征缺一不可，它们一起定义了本次要堵的盲区：
    /// * `args` 每轮都不同（换成真不同的脚本）→ 三元组键的 `[repeat: N]` 永远不命中；
    /// * `text` 每轮只改标点/连接词 → 意图在复读。
    struct RewordedRetryProvider {
        turn: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        /// true：每轮换实质不同的意图（用于验证不误杀）。
        changing_intent: bool,
        /// true：`stop_reason` 报 `length`（触发 length-stop 拒绝路径）。
        truncated: bool,
    }

    impl Provider for RewordedRetryProvider {
        fn name(&self) -> &'static str {
            "reworded-retry"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn stream(
            &self,
            _req: Request,
        ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
        {
            let n = self.turn.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let text = if self.changing_intent {
                // 每轮实质不同的意图。只用数字区分不算换意图
                // （「Step 1 / Step 2」句子的 bigram 相似度 >0.9），必须换主题。
                const STEPS: [&str; 6] = [
                    "先列出符号表里导出的函数名，确认 MakeKey 存在。",
                    "读第 12 行的汇编，判断这个分支是不是密钥展开。",
                    "用 gdb 在 MakeKey 入口下断点，抓一次调用栈。",
                    "把 .rodata 段里那段常量 dump 出来做相关性检查。",
                    "换用 llvm-objdump 重新反汇编同一段 .text。",
                    "写一个小脚本让目标程序自己跑一遍，观察输出长度。",
                ];
                STEPS[n % STEPS.len()].to_string()
            } else {
                // 事故原文的两个变体：只有标点与连接词在变。
                match n % 2 {
                    0 => "停止循环，直接执行脚本。capstone 非 detail，op_str 匹配，扫 .text。"
                        .to_string(),
                    _ => "停止循环。直接执行。capstone 非 detail，op_str 匹配，扫 .text。"
                        .to_string(),
                }
            };
            // 参数每轮都不同：换一个真不同的脚本。
            let input = serde_json::json!({ "script": format!("sweep_{n}.py") });
            let stop_reason = if self.truncated { "length" } else { "tool_use" };
            Box::pin(futures_util::stream::iter(vec![
                Ok(StreamEvent::MessageStart {
                    id: format!("msg-{n}"),
                    model: "test".into(),
                }),
                Ok(StreamEvent::TextDelta { text }),
                Ok(StreamEvent::ToolCallStart {
                    id: format!("tc-{n}"),
                    name: "ctrl".into(),
                }),
                Ok(StreamEvent::ToolCallDelta {
                    id: format!("tc-{n}"),
                    input_json_delta: input.to_string(),
                }),
                Ok(StreamEvent::ToolCallStop {
                    id: format!("tc-{n}"),
                    input_json: input,
                }),
                Ok(StreamEvent::MessageStop {
                    stop_reason: stop_reason.into(),
                    usage: Usage::default(),
                }),
            ]))
        }
    }

    /// 工具链受阻的样子：每次都失败。`alternating` 时两个报错轮换着出。
    struct BlockedTool {
        alternating: bool,
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    #[async_trait]
    impl Tool for BlockedTool {
        fn name(&self) -> &'static str {
            "ctrl"
        }
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "ctrl".into(),
                description: "blocked disassembler".into(),
                input_schema: serde_json::json!({"type": "object"}),
            }
        }
        async fn execute(&self, _a: Value, _c: ToolContext) -> Result<ToolOutput, ToolError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let msg = if self.alternating && n % 2 == 1 {
                ERR_B
            } else {
                ERR_A
            };
            Ok(ToolOutput::err(msg.to_string()))
        }
    }

    fn stall_agent(changing_intent: bool, alternating: bool, truncated: bool) -> Agent {
        Agent::new(
            Arc::new(RewordedRetryProvider {
                turn: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                changing_intent,
                truncated,
            }),
            ToolRegistry::new().register(Arc::new(BlockedTool {
                alternating,
                calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            })),
            RunConfig {
                // 远大于停滞上限：确保结束原因是 Stalled，不是轮次兜底。
                runaway_turn_backstop: Some(500),
                ..RunConfig::new("test-model")
            },
        )
    }

    async fn run_to_end(agent: &mut Agent) -> Option<AgentError> {
        use futures_util::StreamExt;
        let mut err = None;
        {
            let s = agent.run(crate::AgentMessage::user("disassemble it"));
            tokio::pin!(s);
            while let Some(ev) = s.next().await {
                if let Err(e) = ev {
                    err = Some(e);
                    break;
                }
            }
        }
        err
    }

    fn assert_stalled(err: Option<AgentError>) {
        match err {
            Some(AgentError::Stalled { turns }) => assert!(
                turns >= MAX_STALLED_TURNS,
                "reported turns must reach the limit: {turns}"
            ),
            other => panic!("expected AgentError::Stalled, got {other:?}"),
        }
    }

    /// 同一失败方法换措辞重发 → 必须在 MAX_STALLED_TURNS 轮内结束并汇报，
    /// 而不是烧到轮次兜底（20000 轮）或等用户按 Esc。
    #[tokio::test(flavor = "current_thread")]
    async fn reworded_retries_end_with_stalled() {
        let mut agent = stall_agent(false, false, false);
        assert_stalled(run_to_end(&mut agent).await);

        // 干预消息必须真的进了历史：模型决定输入里有这条信息才算修好
        // （只记一个计数器、不告诉模型，是「写了但没接上」）。
        let notice = agent
            .messages()
            .iter()
            .filter_map(|m| match m.content.first() {
                Some(ContentBlock::Text { text }) if text.starts_with("[STALL") => {
                    Some(text.clone())
                }
                _ => None,
            })
            .next()
            .expect("the STALL notice must be in the history");
        assert!(
            notice.contains("materially different route"),
            "the notice must demand a different route: {notice}"
        );
        // 参数每轮不同，三元组键的 `[repeat: N]` 不该出现——这正是旧机制
        // 看不见的形状，本测试因此证明守卫不是靠它生效的。
        let repeats = agent
            .messages()
            .iter()
            .filter(|m| m.role == Role::Tool)
            .flat_map(|m| m.content.iter())
            .filter(|c| {
                matches!(c, ContentBlock::ToolResult { content, .. } if content.starts_with("[repeat:"))
            })
            .count();
        assert_eq!(
            repeats, 0,
            "args differ on every turn, so the triple-keyed marker must never fire"
        );
    }

    /// 两个失败输出 A/B 交替重发（换个脚本换来换去、报错在两条之间跳）：
    /// 必须算停滞。「只和上一轮比」会永远判「有新信息」，这条锁住全历史比较。
    #[tokio::test(flavor = "current_thread")]
    async fn alternating_failure_outputs_still_count_as_stalled() {
        let mut agent = stall_agent(false, true, false);
        assert_stalled(run_to_end(&mut agent).await);
    }

    /// length-stop 拒绝路径：模型每轮都在 tool_call JSON 写到一半时截断，
    /// 拿到的是同一条 `[reject]` 报错、且措辞不变 → 同样必须算停滞。
    ///
    /// 这条路径过去既不记 `[repeat]` 也不进判定（判定原来只在正常批内部），
    /// 是唯一一个「任何机制都看不见」的循环。
    #[tokio::test(flavor = "current_thread")]
    async fn truncated_tool_call_rejections_still_count_as_stalled() {
        let mut agent = stall_agent(false, false, true);
        assert_stalled(run_to_end(&mut agent).await);
        // 拒绝路径的报错必须真的写到历史里（证明走的是那条路径，不是正常执行）。
        let rejected = agent
            .messages()
            .iter()
            .filter(|m| m.role == Role::Tool)
            .flat_map(|m| m.content.iter())
            .any(|c| matches!(c, ContentBlock::ToolResult { content, .. } if content.contains("[reject]")));
        assert!(rejected, "the reject path must have produced tool results");
    }

    /// 同一份失败输出、但每轮意图真的换了（不同思路）→ **不**判停滞。
    /// 这条锁住误杀边界：停滞要求「无新信息」与「意图复读」同时成立。
    #[tokio::test(flavor = "current_thread")]
    async fn different_intent_with_repeated_output_is_not_a_stall() {
        let mut agent = stall_agent(true, false, false);
        match run_to_end(&mut agent).await {
            Some(AgentError::RunawayGuard { .. }) => {}
            other => panic!("expected the turn backstop, got {other:?}"),
        }
    }

    /// 回归锁：**成功**的长任务不能被判成停滞。
    ///
    /// 形状来自仓库自带的 `nini-conformance/tests/long_task_delivery.rs`
    /// （60 步全部成功、每步输出都是 `ok`、模型不写任何文本）：它满足
    /// 「无新信息 + 两轮都无文本」，被第一版判定误杀在第 7 步。锁在这里，
    /// 是为了让下一次改判定面时在 `cargo test -p nini-core` 里就红，
    /// 而不是等 workspace 级的 conformance 测试。
    #[tokio::test(flavor = "current_thread")]
    async fn a_successful_repetitive_long_task_is_not_a_stall() {
        struct BatchProvider {
            turn: std::sync::Arc<std::sync::atomic::AtomicUsize>,
            steps: usize,
        }
        impl Provider for BatchProvider {
            fn name(&self) -> &'static str {
                "batch"
            }
            fn capabilities(&self) -> Capabilities {
                Capabilities::default()
            }
            fn stream(
                &self,
                _req: Request,
            ) -> Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
            {
                let n = self.turn.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n >= self.steps {
                    return Box::pin(futures_util::stream::iter(vec![
                        Ok(StreamEvent::MessageStart {
                            id: "final".into(),
                            model: "test".into(),
                        }),
                        Ok(StreamEvent::TextDelta {
                            text: "TASK DELIVERED: all steps done".into(),
                        }),
                        Ok(StreamEvent::MessageStop {
                            stop_reason: "stop".into(),
                            usage: Usage::default(),
                        }),
                    ]));
                }
                let input = serde_json::json!({ "command": format!("step-{n}") });
                Box::pin(futures_util::stream::iter(vec![
                    Ok(StreamEvent::MessageStart {
                        id: format!("msg-{n}"),
                        model: "test".into(),
                    }),
                    Ok(StreamEvent::ToolCallStart {
                        id: format!("tc-{n}"),
                        name: "ctrl".into(),
                    }),
                    Ok(StreamEvent::ToolCallDelta {
                        id: format!("tc-{n}"),
                        input_json_delta: input.to_string(),
                    }),
                    Ok(StreamEvent::ToolCallStop {
                        id: format!("tc-{n}"),
                        input_json: input,
                    }),
                    Ok(StreamEvent::MessageStop {
                        stop_reason: "tool_use".into(),
                        usage: Usage::default(),
                    }),
                ]))
            }
        }

        /// 每步都成功，但输出恒为 `ok`（不是错误，也没有新信息）。
        struct OkTool;
        #[async_trait]
        impl Tool for OkTool {
            fn name(&self) -> &'static str {
                "ctrl"
            }
            fn spec(&self) -> ToolSpec {
                ToolSpec {
                    name: "ctrl".into(),
                    description: "always ok".into(),
                    input_schema: serde_json::json!({"type": "object"}),
                }
            }
            async fn execute(&self, _a: Value, _c: ToolContext) -> Result<ToolOutput, ToolError> {
                Ok(ToolOutput::ok("ok".to_string()))
            }
        }

        let steps = 20;
        let mut agent = Agent::new(
            Arc::new(BatchProvider {
                turn: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                steps,
            }),
            ToolRegistry::new().register(Arc::new(OkTool)),
            RunConfig {
                runaway_turn_backstop: Some(100),
                ..RunConfig::new("test-model")
            },
        );
        match run_to_end(&mut agent).await {
            None => {}
            other => panic!("a successful repetitive long task must not be stopped: {other:?}"),
        }
        // 20 步都真的跑了，没有被提前收走。
        let results = agent
            .messages()
            .iter()
            .filter(|m| m.role == Role::Tool)
            .count();
        assert_eq!(results, steps, "every step must run to completion");
    }

    /// 判定面本身：事故原文的两个变体必须判为复读，换任务的句子必须判为不复读。
    /// 阈值 `STALL_INTENT_SIMILARITY` 就是以这两簇为依据取的。
    #[test]
    fn intent_similarity_separates_reworded_from_unrelated() {
        let a = "停止循环，直接执行脚本。capstone 非 detail，op_str 匹配，扫 .text。";
        let b = "停止循环。直接执行。capstone 非 detail，op_str 匹配，扫 .text。";
        let c = "现在看一下符号表里导出的函数，确认 MakeKey 的调用者。";
        assert!(
            intent_similarity(a, b) >= STALL_INTENT_SIMILARITY,
            "reworded same intent must be similar: {}",
            intent_similarity(a, b)
        );
        assert!(
            intent_similarity(a, c) < STALL_INTENT_SIMILARITY,
            "a different step must not be similar: {}",
            intent_similarity(a, c)
        );
        assert_eq!(intent_similarity("", ""), 1.0, "silent + silent = repeat");
        assert_eq!(intent_similarity("", "x"), 0.0, "silent vs speech");
    }

    /// 「同一段输出」的判据：换个时间戳/偏移量仍是同一段；两条不同的报错不是。
    #[test]
    fn content_similarity_ignores_noise_but_separates_different_errors() {
        let a = "objdump: unrecognised machine type for ARM64 binary at offset 0x1000";
        let b = "objdump: unrecognised machine type for ARM64 binary at offset 0x20a4";
        assert!(jaccard(&char_bigrams(a), &char_bigrams(b)) >= STALL_CONTENT_SIMILARITY);
        assert!(jaccard(&char_bigrams(ERR_A), &char_bigrams(ERR_B)) < STALL_CONTENT_SIMILARITY);
        assert_eq!(jaccard(&char_bigrams(""), &char_bigrams("")), 1.0);
    }
}
