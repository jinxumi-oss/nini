//! Regression: `--fallback-keys` must reach the OpenAI-compatible
//! providers, not only `anthropic`.
//!
//! # The gap this file exists for
//!
//! `nini_ai::fallback::FallbackProvider` is **provider-agnostic**: it holds
//! a `Vec<Arc<dyn Provider>>` and tries the next one when a key gets a
//! retryable verdict (429 among them — `fallback.rs`, `is_retryable`).
//! But only the **anthropic** branch of `provider_factory` ever built one.
//! Every OpenAI-compatible path — the built-in `openai` /
//! `openai-compat`, the thin shells, and the `openai-completions`
//! providers a user's `models.json` declares — dropped `--fallback-keys`
//! on the floor. That was a **wiring omission**, not a missing ability.
//!
//! It matters because the upstream limit is **per key**: the same key
//! that answers 199 requests in a row gets
//! `429 request frequency limit exceeded (code 11210)` when 25 requests
//! run concurrently, and the gateway sends no `Retry-After` to wait on.
//! The next key is the way out.
//!
//! # What is asserted here
//!
//! 1. the **behaviour**: a 429 from the primary key's endpoint is
//!    answered by the next key's endpoint — two real mock servers, a
//!    real stream, the real credential on each request;
//! 2. the **wiring**: every OpenAI-compatible construction point in
//!    `provider_factory.rs` builds its chain through the shared helper;
//! 3. the **help text** no longer claims the flags are anthropic-only.
//!
//! The second half of the wiring was still missing: the `anthropic-messages`
//! and `openai-responses` dialects, and the built-in `google` / `deepseek` /
//! `groq` / `mistral` / `cohere` providers, each had a construction point of
//! their own — and each of them dropped `--fallback-keys` on the floor. The
//! rate limit is **per key**, so a provider that ignores the flag cannot get
//! out of a 429.

use futures_util::StreamExt;
use nini_cli::provider_factory::build_provider;
use nini_core::provider::{ContentBlock, Message, Provider, Request, Role, StreamEvent};
use nini_core::settings::ModelsJson;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The factory's source: the wiring assertions read it.
///
/// nini-cli's bin target does not link its lib target, but both are the
/// **same source file** — so this is the code that ships, not a copy.
const FACTORY: &str = include_str!("../src/provider_factory.rs");
/// The CLI's source: the help-text assertion reads it.
const MAIN: &str = include_str!("../src/main.rs");

/// The text between two markers (the markers themselves are excluded).
fn section(src: &str, start: &str, end: &str) -> String {
    let from = src
        .find(start)
        .unwrap_or_else(|| panic!("the source does not contain {start:?}"));
    let rest = &src[from + start.len()..];
    let to = rest
        .find(end)
        .unwrap_or_else(|| panic!("{end:?} does not follow {start:?}"));
    rest[..to].to_string()
}

/// The source with every run of whitespace collapsed into one space.
///
/// The wiring assertions below read the source, not the AST, so they
/// must not depend on how `rustfmt` happens to break a line.
fn flat(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut space = false;
    for ch in src.chars() {
        if ch.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(ch);
    }
    out
}

/// A minimal request.
fn a_request(model: &str) -> Request {
    Request {
        model: model.to_string(),
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "hi".to_string(),
            }],
            timestamp: 0,
        }],
        tools: Vec::new(),
        max_tokens: Some(64),
        temperature: None,
        system: None,
        reasoning: None,
    }
}

/// A mock server that answers every POST with `status` and a body that
/// reads like the upstream's rate-limit answer.
async fn mock_with_status(status: u16) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(status)
                .set_body_string("request frequency limit exceeded (code 11210)"),
        )
        .mount(&server)
        .await;
    server
}

/// A mock server that answers every POST with an OpenAI-style SSE body
/// carrying `text`.
async fn mock_with_text(text: &str) -> MockServer {
    let chunks = [
        r#"{"choices":[{"delta":{"role":"assistant"},"finish_reason":"","index":0}],"usage":null}"#,
        &format!(
            r#"{{"choices":[{{"delta":{{"content":"{text}"}},"finish_reason":"","index":0}}]}}"#
        ),
        r#"{"choices":[{"delta":{},"finish_reason":"stop","index":0}],"usage":{"prompt_tokens":9,"completion_tokens":3}}"#,
    ];
    let mut body = String::new();
    for chunk in chunks {
        body.push_str("data: ");
        body.push_str(chunk);
        body.push_str("\n\n");
    }
    body.push_str("data: [DONE]\n\n");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    server
}

/// The credential a request carried, if any.
fn authorization(request: &wiremock::Request) -> Option<String> {
    request
        .headers
        .get("authorization")
        .map(|value| value.to_str().unwrap_or_default().to_string())
}

/// The credential an Anthropic-shaped request carried, if any.
///
/// Anthropic sends the key in `x-api-key`, not in `Authorization`.
fn x_api_key(request: &wiremock::Request) -> Option<String> {
    request
        .headers
        .get("x-api-key")
        .map(|value| value.to_str().unwrap_or_default().to_string())
}

/// A mock server that answers every POST with an Anthropic-shaped SSE
/// body carrying `text`.
///
/// The Anthropic dialect reports the end of the answer with a
/// `message_delta` event — that is the one the provider layer turns into
/// `MessageStop`, so a body without it would look like a broken stream.
async fn mock_with_anthropic_text(text: &str) -> MockServer {
    let chunks = [
        r#"{"type":"message_start","message":{"id":"msg_1","model":"claude-test"}}"#.to_string(),
        format!(
            r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{text}"}}}}"#
        ),
        r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":9,"output_tokens":3}}"#.to_string(),
    ];
    let mut body = String::new();
    for chunk in chunks {
        body.push_str("data: ");
        body.push_str(&chunk);
        body.push_str("\n\n");
    }

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    server
}

/// A mock server that answers every POST with an OpenAI **Responses**
/// shaped SSE body carrying `text`.
///
/// The Responses dialect is not the chat-completions one: its text
/// arrives as a `response.output_text.delta` event and the answer ends
/// with `response.completed` — that is the one the provider layer turns
/// into `MessageStop`.
async fn mock_with_responses_text(text: &str) -> MockServer {
    let chunks = [
        r#"{"type":"response.created","response":{"id":"resp_1","model":"gpt-test"}}"#.to_string(),
        format!(r#"{{"type":"response.output_text.delta","item_id":"msg_1","delta":"{text}"}}"#),
        r#"{"type":"response.completed","response":{"id":"resp_1","status":"completed","usage":{"input_tokens":9,"output_tokens":3}}}"#.to_string(),
    ];
    let mut body = String::new();
    for chunk in chunks {
        body.push_str("data: ");
        body.push_str(&chunk);
        body.push_str("\n\n");
    }

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    server
}

/// The text a provider streamed, and the errors it produced.
async fn drain(provider: &std::sync::Arc<dyn Provider>, model: &str) -> (String, Vec<String>) {
    let mut stream = Box::pin(provider.stream(a_request(model)));
    let mut text = String::new();
    let mut errors = Vec::new();
    while let Some(event) = stream.next().await {
        match event {
            Ok(StreamEvent::TextDelta { text: chunk }) => text.push_str(&chunk),
            Ok(_) => {}
            Err(err) => errors.push(err.to_string()),
        }
    }
    (text, errors)
}

// ---------------------------------------------------------------------------
// 1. The behaviour: 429 on one key, the answer from the next
// ---------------------------------------------------------------------------

/// The user's path: a provider the `models.json` declares, spoken to
/// with the OpenAI-compatible dialect.
///
/// The primary endpoint refuses (429 — the upstream's rate-limit
/// answer), the fallback endpoint answers. The user must get the
/// fallback's text, and each request must carry **its own** key.
#[tokio::test]
async fn a_429_on_the_primary_key_is_answered_by_the_next_key() {
    let primary = mock_with_status(429).await;
    let secondary = mock_with_text("the second key answered").await;

    let models: ModelsJson = serde_json::from_str(&format!(
        r#"{{
  "providers": {{
    "xfyun": {{
      "baseUrl": "{base}",
      "apiKey": "primary-key",
      "api": "openai-completions",
      "models": [{{"id": "spark"}}]
    }}
  }}
}}"#,
        base = primary.uri()
    ))
    .expect("the models.json parses");

    let provider = build_provider(
        "xfyun",
        Vec::new(),
        &["second-key".to_string()],
        &[secondary.uri()],
        None,
        Some(&models),
    )
    .expect("the provider builds");

    let (text, errors) = drain(&provider, "spark").await;
    assert_eq!(
        text, "the second key answered",
        "the 429 must send the request to the next key; errors so far: {errors:?}"
    );

    let primary_requests = primary.received_requests().await.expect("requests");
    assert_eq!(
        primary_requests.len(),
        1,
        "the primary key must be tried first"
    );
    assert_eq!(
        authorization(&primary_requests[0]).as_deref(),
        Some("Bearer primary-key"),
        "the first request must carry the primary key"
    );

    let secondary_requests = secondary.received_requests().await.expect("requests");
    assert_eq!(
        secondary_requests.len(),
        1,
        "the next key must answer exactly once"
    );
    assert_eq!(
        authorization(&secondary_requests[0]).as_deref(),
        Some("Bearer second-key"),
        "the second request must carry the **next** key"
    );
}

/// The same rotation on the built-in `openai-compat` path — the branch
/// that reads `OPENAI_BASE_URL` for the primary and `--fallback-base-urls`
/// for the others.
#[tokio::test]
async fn the_built_in_openai_compat_path_rotates_to_the_next_key() {
    let primary = mock_with_status(429).await;
    let secondary = mock_with_text("built-in path answered").await;

    // The primary base URL comes from the environment, so the whole
    // construction happens under the environment lock — and the lock is
    // released before the request goes out (the provider has the base URL
    // baked in by then).
    let provider = {
        let _guard = nini_core::paths::env_lock();
        let saved = std::env::var("OPENAI_BASE_URL").ok();
        std::env::set_var("OPENAI_BASE_URL", primary.uri());
        let built = build_provider(
            "openai-compat",
            Vec::new(),
            &["second-key".to_string()],
            &[secondary.uri()],
            Some("primary-key"),
            None,
        )
        .expect("the provider builds");
        match saved {
            Some(value) => std::env::set_var("OPENAI_BASE_URL", value),
            None => std::env::remove_var("OPENAI_BASE_URL"),
        }
        built
    };

    let (text, errors) = drain(&provider, "test-model").await;
    assert_eq!(
        text, "built-in path answered",
        "the 429 must send the request to the next key; errors so far: {errors:?}"
    );

    let primary_requests = primary.received_requests().await.expect("requests");
    assert_eq!(primary_requests.len(), 1, "the primary key is tried first");
    assert_eq!(
        authorization(&primary_requests[0]).as_deref(),
        Some("Bearer primary-key"),
        "the first request must carry the primary key"
    );

    let secondary_requests = secondary.received_requests().await.expect("requests");
    assert_eq!(secondary_requests.len(), 1, "the next key answers once");
    assert_eq!(
        authorization(&secondary_requests[0]).as_deref(),
        Some("Bearer second-key"),
        "the second request must carry the **next** key"
    );
}

// ---------------------------------------------------------------------------
// 2. The wiring: every OpenAI-compatible construction point
// ---------------------------------------------------------------------------

/// The `models.json` path — the one the user's own provider takes.
#[test]
fn the_models_json_path_builds_its_chain_through_the_shared_helper() {
    let builder = section(
        FACTORY,
        "fn build_models_json_provider(",
        "/// v0.9.0: resolve the API key for a provider.",
    );
    assert!(
        builder.contains("fallback_keys") && builder.contains("fallback_base_urls"),
        "the models.json path must receive the fallback keys and their base URLs"
    );

    let branch = section(
        FACTORY,
        "\"openai-completions\" => {",
        "\"anthropic-messages\" => {",
    );
    assert!(
        branch.contains("with_fallback_keys"),
        "the openai-completions branch must build its chain through the shared helper"
    );
}

/// The built-in `openai` / `openai-compat` branches.
#[test]
fn the_built_in_openai_branches_build_their_chain_too() {
    let openai = section(FACTORY, "\"openai\" => {", "\"openai-responses\" => {");
    assert!(
        openai.contains("with_fallback_keys"),
        "the built-in openai branch must build its chain through the shared helper"
    );

    let compat = section(
        FACTORY,
        "\"openai-compat\" => {",
        "\"google\" if api_key_override",
    );
    assert!(
        compat.contains("with_fallback_keys"),
        "the built-in openai-compat branch must build its chain through the shared helper"
    );
}

/// The thin shells (the `openai-completions` ones among them).
#[test]
fn the_thin_shell_path_builds_its_chain_through_the_shared_helper() {
    let shell = section(FACTORY, "fn build_thin_shell(", "fn known_provider_ids()");
    assert!(
        shell.contains("with_fallback_keys"),
        "the thin-shell path must build its chain through the shared helper"
    );
}

/// The helper is the one place the chain is assembled — and it is the
/// `FallbackProvider` that does the trying.
#[test]
fn the_shared_helper_wraps_the_chain_in_the_fallback_provider() {
    let helper = section(
        FACTORY,
        "fn with_fallback_keys<F>(",
        "/// Anthropic-specific helper",
    );
    assert!(
        helper.contains("FallbackProvider::new"),
        "the chain must be a FallbackProvider — that is what tries the next key"
    );
}

// ---------------------------------------------------------------------------
// 3. The help text
// ---------------------------------------------------------------------------

/// `--fallback-keys` must not claim it is anthropic-only any more: the
/// sentence was true when it was written and false after the wiring.
#[test]
fn the_fallback_keys_help_text_no_longer_claims_anthropic_only() {
    assert!(
        !MAIN.contains("Currently only honored by the `anthropic` provider."),
        "the help text must not claim the flag is anthropic-only"
    );

    let help = section(
        MAIN,
        "/// Comma-separated secondary API key(s)",
        "fallback_keys: Vec<String>,",
    );
    assert!(
        help.contains("openai-completions") && help.contains("models.json"),
        "the help text must say which providers honour the flag; got: {help}"
    );
}

// ---------------------------------------------------------------------------
// 4. The wiring that was still missing: the other dialects and providers
// ---------------------------------------------------------------------------

/// The built-in branches of `build_provider` — the `match` on the
/// provider name.
fn built_in_branches() -> String {
    section(
        FACTORY,
        "pub fn build_provider(",
        "/// Build the primary provider plus one provider per fallback key,",
    )
}

/// The `models.json` dialects that were not wired yet: the Anthropic one.
#[test]
fn the_models_json_anthropic_branch_builds_its_chain_through_the_shared_helper() {
    let branch = section(
        FACTORY,
        "\"anthropic-messages\" => {",
        "\"openai-responses\" => {",
    );
    assert!(
        branch.contains("with_fallback_keys"),
        "the anthropic-messages branch must build its chain through the shared helper"
    );
    assert!(
        branch.contains("fallback_keys") && branch.contains("fallback_base_urls"),
        "the anthropic-messages branch must hand the fallback chain to the helper"
    );
}

/// The built-in `openai-responses` branch (the `Responses` dialect).
#[test]
fn the_built_in_openai_responses_branch_builds_its_chain_too() {
    let branch = section(
        &built_in_branches(),
        "\"openai-responses\" => {",
        "\"openai-compat\" => {",
    );
    assert!(
        branch.contains("with_fallback_keys"),
        "the built-in openai-responses branch must build its chain through the shared helper"
    );
}

/// The built-in providers that each have a base URL of their own: `google`
/// (both of its branches), `deepseek`, `groq`, `mistral` and `cohere`.
#[test]
fn the_built_in_google_and_its_friends_build_their_chains_too() {
    let builtins = built_in_branches();

    // google, with `--api-key` on the command line: its own branch.
    let google_override = section(
        &builtins,
        "\"google\" if api_key_override",
        "\"google\" => build_with_optional_base_url(",
    );
    assert!(
        google_override.contains("with_fallback_keys"),
        "the google branch (with --api-key) must build its chain through the shared helper"
    );

    // google, without `--api-key`: the shared constructor takes the chain.
    let google = section(
        &builtins,
        "\"google\" => build_with_optional_base_url(",
        "\"deepseek\" => {",
    );
    assert!(
        google.contains("fallback_keys") && google.contains("fallback_base_urls"),
        "the google branch must hand the fallback chain to the shared constructor"
    );

    // ... and the shared constructor is the one that assembles the chain.
    let shared = section(
        FACTORY,
        "fn build_with_optional_base_url<F, G, P>(",
        "/// Construct an `AnthropicProvider` with optional base URL override.",
    );
    assert!(
        shared.contains("with_fallback_keys"),
        "the shared constructor must build the chain through the shared helper"
    );

    for (name, end) in [
        ("deepseek", "\"groq\" => {"),
        ("groq", "\"mistral\" => {"),
        ("mistral", "\"cohere\" => {"),
        ("cohere", "other => {"),
    ] {
        let branch = section(&builtins, &format!("\"{name}\" => {{"), end);
        assert!(
            branch.contains("with_fallback_keys"),
            "the built-in {name} branch must build its chain through the shared helper"
        );
    }
}

/// The thin shells that speak the other two dialects.
#[test]
fn the_thin_shell_anthropic_and_responses_branches_build_their_chains_too() {
    let shell = section(FACTORY, "fn build_thin_shell(", "fn known_provider_ids()");

    let anthropic = section(
        &shell,
        "API_ANTHROPIC_MESSAGES => Ok(",
        "API_OPENAI_RESPONSES => Ok(",
    );
    assert!(
        anthropic.contains("with_fallback_keys"),
        "the thin-shell anthropic branch must build its chain through the shared helper"
    );

    let responses = section(
        &shell,
        "API_OPENAI_RESPONSES => Ok(",
        "other => anyhow::bail!",
    );
    assert!(
        responses.contains("with_fallback_keys"),
        "the thin-shell openai-responses branch must build its chain through the shared helper"
    );
}

// ---------------------------------------------------------------------------
// 5. The behaviour on the Anthropic dialect
// ---------------------------------------------------------------------------

/// The same rotation on the `anthropic-messages` dialect a user's
/// `models.json` declares — the branch that was not wired.
///
/// The primary endpoint refuses with 429 (the upstream's rate-limit
/// answer), the fallback endpoint answers. Each request must carry
/// **its own** key.
#[tokio::test]
async fn a_429_on_the_primary_anthropic_key_is_answered_by_the_next_key() {
    let primary = mock_with_status(429).await;
    let secondary = mock_with_anthropic_text("the second anthropic key answered").await;

    let models: ModelsJson = serde_json::from_str(&format!(
        r#"{{
  "providers": {{
    "my-anthropic": {{
      "baseUrl": "{base}",
      "apiKey": "primary-key",
      "api": "anthropic-messages",
      "models": [{{"id": "claude-test"}}]
    }}
  }}
}}"#,
        base = primary.uri()
    ))
    .expect("the models.json parses");

    let provider = build_provider(
        "my-anthropic",
        Vec::new(),
        &["second-key".to_string()],
        &[secondary.uri()],
        None,
        Some(&models),
    )
    .expect("the provider builds");

    let (text, errors) = drain(&provider, "claude-test").await;
    assert_eq!(
        text, "the second anthropic key answered",
        "the 429 must send the request to the next key; errors so far: {errors:?}"
    );

    let primary_requests = primary.received_requests().await.expect("requests");
    assert_eq!(
        primary_requests.len(),
        1,
        "the primary key must be tried first"
    );
    assert_eq!(
        x_api_key(&primary_requests[0]).as_deref(),
        Some("primary-key"),
        "the first request must carry the primary key"
    );

    let secondary_requests = secondary.received_requests().await.expect("requests");
    assert_eq!(
        secondary_requests.len(),
        1,
        "the next key must answer exactly once"
    );
    assert_eq!(
        x_api_key(&secondary_requests[0]).as_deref(),
        Some("second-key"),
        "the second request must carry the **next** key"
    );
}

// ---------------------------------------------------------------------------
// 6. The last two wiring gaps: the models.json `openai-responses`
//    dialect, and the base URL layer of the built-in `openai-responses`
// ---------------------------------------------------------------------------

/// The `models.json` `openai-responses` dialect — the branch that was
/// still not wired: it built a single provider and dropped
/// `--fallback-keys` on the floor.
#[test]
fn the_models_json_openai_responses_branch_builds_its_chain_through_the_shared_helper() {
    let branch = section(
        FACTORY,
        "\"openai-responses\" => {",
        "other => Err(ModelsJsonProviderError {",
    );
    assert!(
        branch.contains("with_fallback_keys"),
        "the models.json openai-responses branch must build its chain through the shared helper"
    );
    assert!(
        branch.contains("fallback_keys") && branch.contains("fallback_base_urls"),
        "the models.json openai-responses branch must hand the fallback chain to the helper"
    );
    assert!(
        branch.contains("OpenAiResponsesProvider::new"),
        "the branch must build the Responses dialect, not another one"
    );
    // The file's own configuration (headers / authHeader / model
    // overrides) must survive the rotation — one provider per key.
    for builder in ["with_headers", "with_auth_header", "with_model_overrides"] {
        assert!(
            branch.contains(builder),
            "the models.json openai-responses branch must keep {builder} on every key"
        );
    }
}

/// The built-in `openai-responses` has **no** base URL layer.
///
/// `BUILTINS` says so (`base_env: None`), so there is no `*_BASE_URL`
/// to read and `--fallback-base-urls` has nothing to override: the
/// branch passes no primary base and the chain only rotates the
/// credentials. The help text must say exactly that — it is the only
/// place the user can learn it.
#[test]
fn the_built_in_openai_responses_has_no_base_url_layer_and_the_help_text_says_so() {
    // 1. The table: the built-in reads no `*_BASE_URL`.
    let builtins = section(
        FACTORY,
        "const BUILTINS: &[(&str, Builtin)] = &[",
        "fn base_url_env_var(",
    );
    let entry = section(&builtins, "\"openai-responses\",", "\"openai-compat\",");
    assert!(
        entry.contains("base_env: None"),
        "the built-in openai-responses must have no base URL environment layer; got: {entry}"
    );

    // 2. The branch: no primary base, and the base is never unwrapped
    //    (a `None` primary base must not be unwrapped by mistake).
    let branch = section(
        &built_in_branches(),
        "\"openai-responses\" => {",
        "\"openai-compat\" => {",
    );
    let flat_branch = flat(&branch);
    assert!(
        flat_branch.contains("with_fallback_keys( &key, None, fallback_keys, fallback_base_urls,"),
        "the built-in openai-responses branch must pass no primary base URL; got: {flat_branch}"
    );
    assert!(
        flat_branch.contains("|k, base|")
            && flat_branch.contains("Some(base) => provider.with_base_url(base.to_string())"),
        "the built-in openai-responses branch has no primary base URL, but an explicitly \
         requested fallback base URL must still be honoured; got: {flat_branch}"
    );

    // 3. The help text: base URL overrides only reach the providers
    //    that have a base URL layer, and it names the one that has not.
    let help = section(
        MAIN,
        "/// Comma-separated base URLs aligned with",
        "fallback_base_urls: Vec<String>,",
    );
    assert!(
        help.contains("openai-responses"),
        "the help text must name the built-in openai-responses as a provider without a base URL \
         layer; got: {help}"
    );
    assert!(
        help.contains("base URL layer"),
        "the help text must say that the override only reaches the providers that have a base URL \
         layer; got: {help}"
    );
}

/// The same rotation on the `openai-responses` dialect a user's
/// `models.json` declares.
///
/// The primary endpoint refuses with 429 (the upstream's rate-limit
/// answer), the fallback endpoint answers. Each request must carry
/// **its own** key.
#[tokio::test]
async fn a_429_on_the_primary_responses_key_is_answered_by_the_next_key() {
    let primary = mock_with_status(429).await;
    let secondary = mock_with_responses_text("the second responses key answered").await;

    let models: ModelsJson = serde_json::from_str(&format!(
        r#"{{
  "providers": {{
    "my-responses": {{
      "baseUrl": "{base}",
      "apiKey": "primary-key",
      "api": "openai-responses",
      "models": [{{"id": "gpt-test"}}]
    }}
  }}
}}"#,
        base = primary.uri()
    ))
    .expect("the models.json parses");

    let provider = build_provider(
        "my-responses",
        Vec::new(),
        &["second-key".to_string()],
        &[secondary.uri()],
        None,
        Some(&models),
    )
    .expect("the provider builds");

    let (text, errors) = drain(&provider, "gpt-test").await;
    assert_eq!(
        text, "the second responses key answered",
        "the 429 must send the request to the next key; errors so far: {errors:?}"
    );

    let primary_requests = primary.received_requests().await.expect("requests");
    assert_eq!(
        primary_requests.len(),
        1,
        "the primary key must be tried first"
    );
    assert_eq!(
        authorization(&primary_requests[0]).as_deref(),
        Some("Bearer primary-key"),
        "the first request must carry the primary key"
    );

    let secondary_requests = secondary.received_requests().await.expect("requests");
    assert_eq!(
        secondary_requests.len(),
        1,
        "the next key must answer exactly once"
    );
    assert_eq!(
        authorization(&secondary_requests[0]).as_deref(),
        Some("Bearer second-key"),
        "the second request must carry the **next** key"
    );
}
