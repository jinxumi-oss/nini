//! nini Phase-0 efficiency profiling harness (forensic only — no optimization).
//!
//! Runs synthetic loads against the five main paths and emits machine-readable
//! `RESULT|...` lines on stdout:
//!
//!   agent   — agent main loop (crates/nini-core/src/agent.rs)
//!   tui     — TUI rendering (crates/nini-tui render_frame hot path)
//!   tools   — tool execution (crates/nini-tools bash/read/write/edit)
//!   stream  — provider streaming (fixture stream + SSE parse + real HTTP SSE)
//!   session — session JSONL codec (crates/nini-session)
//!
//! Usage: nini-prof [scenario|all]

use std::io::BufWriter;
use std::io::Write;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use futures_util::StreamExt;
use nini_core::provider::{
    Capabilities, ContentBlock, Message, Provider, ProviderError, Request, Role, StreamEvent,
    Usage,
};
use nini_core::tool::{ToolContext, ToolRegistry};
use nini_core::{Agent, RunConfig};
use nini_session::{Codec, Session, SessionHeader};
use nini_tools::{BashTool, EditTool, ReadTool, WriteTool};

// ---------------------------------------------------------------- stats

fn collect_us(iters: usize, mut f: impl FnMut()) -> Vec<f64> {
    let mut v = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        f();
        v.push(t0.elapsed().as_nanos() as f64 / 1000.0);
    }
    v
}

fn report(out: &mut impl Write, name: &str, samples: &[f64], info: &str) {
    let mut v = samples.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = v.len();
    let mean = v.iter().sum::<f64>() / n as f64;
    let line = format!(
        "RESULT|{name}|mean_us={mean:.1}|median_us={:.1}|min_us={:.1}|max_us={:.1}|iters={n}|{info}",
        v[n / 2],
        v[0],
        v[n - 1]
    );
    let _ = writeln!(out, "{line}");
}

fn mk_ctx(cwd: &Path) -> ToolContext {
    ToolContext {
        cwd: cwd.to_path_buf(),
        ..ToolContext::default()
    }
}

// ---------------------------------------------------------------- fixture provider

/// Stateful fixture: replays `script[i % len]` on the i-th provider call.
/// Lets one agent `run()` span several loop iterations (tool turn + final
/// text turn) with zero network and zero artificial delay.
struct ScriptedFixture {
    script: Vec<Vec<StreamEvent>>,
    calls: AtomicUsize,
}

impl ScriptedFixture {
    fn new(script: Vec<Vec<StreamEvent>>) -> Self {
        Self {
            script,
            calls: AtomicUsize::new(0),
        }
    }

    fn event_stream(events: Vec<StreamEvent>) -> Pin<Box<dyn futures_util::Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>> {
        Box::pin(async_stream::stream! {
            for e in events {
                yield Ok::<_, ProviderError>(e);
            }
        })
    }
}

impl Provider for ScriptedFixture {
    fn name(&self) -> &'static str {
        "scripted-fixture"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }
    fn stream(
        &self,
        _req: Request,
    ) -> Pin<Box<dyn futures_util::Stream<Item = Result<StreamEvent, ProviderError>> + Send + 'static>>
    {
        let i = self.calls.fetch_add(1, Ordering::SeqCst) % self.script.len();
        Self::event_stream(self.script[i].clone())
    }
}

fn msg_start(id: &str) -> StreamEvent {
    StreamEvent::MessageStart {
        id: id.to_string(),
        model: "fixture".to_string(),
    }
}
fn text_stop() -> StreamEvent {
    StreamEvent::MessageStop {
        stop_reason: "end_turn".to_string(),
        usage: Usage::default(),
    }
}
fn tool_use_stop() -> StreamEvent {
    StreamEvent::MessageStop {
        stop_reason: "tool_use".to_string(),
        usage: Usage::default(),
    }
}

fn text_turn(text: &str) -> Vec<StreamEvent> {
    vec![msg_start("m0"), StreamEvent::TextDelta { text: text.to_string() }, text_stop()]
}

fn bash_tool_turn(command: &str) -> Vec<StreamEvent> {
    vec![
        msg_start("m0"),
        StreamEvent::ToolCallStart {
            id: "toolu_0".to_string(),
            name: "bash".to_string(),
        },
        StreamEvent::ToolCallDelta {
            id: "toolu_0".to_string(),
            input_json_delta: serde_json::json!({"command": command}).to_string(),
        },
        StreamEvent::ToolCallStop {
            id: "toolu_0".to_string(),
            input_json: serde_json::json!({"command": command}),
        },
        tool_use_stop(),
    ]
}

// ---------------------------------------------------------------- scenario: agent

fn hist_messages(n: usize) -> Vec<Message> {
    (0..n)
        .map(|i| {
            let role = if i % 2 == 0 { Role::User } else { Role::Assistant };
            Message {
                role,
                content: vec![ContentBlock::Text {
                    text: format!("history message number {i} with some filler text to be realistic"),
                }],
                timestamp: i as i64,
            }
        })
        .collect()
}

async fn consume_run(agent: &mut Agent, user_msg: Message) {
    let mut stream = agent.run(user_msg);
    while stream.next().await.is_some() {}
}

async fn scenario_agent(out: &mut impl Write) {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().to_path_buf();
    let tools = ToolRegistry::new()
        .register(Arc::new(BashTool::new()))
        .register(Arc::new(ReadTool::new()))
        .register(Arc::new(WriteTool::new()))
        .register(Arc::new(EditTool::new()));

    let mut cfg = RunConfig::new("fixture-model");
    cfg.tool_context = mk_ctx(&cwd);

    // --- Case 1: pure loop iteration (no tool call), varying history size ---
    for hist in [0usize, 20, 100, 500] {
        let provider = Arc::new(ScriptedFixture::new(vec![text_turn("ok")]));
        let mut agent = Agent::new(provider, tools.clone(), cfg.clone());
        if hist > 0 {
            agent.seed(hist_messages(hist));
        }
        let iters = 200usize;
        let mut samples = Vec::with_capacity(iters);
        for _ in 0..iters {
            let t0 = Instant::now();
            consume_run(&mut agent, Message {
                role: Role::User,
                content: vec![ContentBlock::Text { text: "go".to_string() }],
                timestamp: 0,
            })
            .await;
            samples.push(t0.elapsed().as_nanos() as f64 / 1000.0);
        }
        report(out, &format!("agent.turn_no_tool_hist{hist}"), &samples, "");
    }

    // --- Case 2: iteration with one bash tool call (script: tool turn then text turn) ---
    for hist in [0usize, 100] {
        let provider = Arc::new(ScriptedFixture::new(vec![
            bash_tool_turn("echo hi"),
            text_turn("done"),
        ]));
        let mut agent = Agent::new(provider, tools.clone(), cfg.clone());
        if hist > 0 {
            agent.seed(hist_messages(hist));
        }
        let iters = 100usize;
        let mut samples = Vec::with_capacity(iters);
        for _ in 0..iters {
            let t0 = Instant::now();
            consume_run(&mut agent, Message {
                role: Role::User,
                content: vec![ContentBlock::Text { text: "go".to_string() }],
                timestamp: 0,
            })
            .await;
            samples.push(t0.elapsed().as_nanos() as f64 / 1000.0);
        }
        report(
            out,
            &format!("agent.turn_bash_tool_hist{hist}"),
            &samples,
            "1 provider tool turn + 1 tool exec + 1 final text turn per run",
        );
    }

    // --- Case 3: request build cost alone (deep-copy history + tool specs) ---
    for hist in [20usize, 100, 500] {
        let messages = hist_messages(hist);
        let specs = tools.specs();
        let samples = collect_us(500, || {
            let _req = nini_core::agent::build_request_for_test(&cfg, &messages, &specs);
        });
        report(out, &format!("agent.request_build_hist{hist}"), &samples, "build_request deep copy");
    }

    // --- Case 4: stream consumption overhead (K text deltas in one turn) ---
    for k in [500usize, 5000] {
        let mut events = vec![msg_start("m0")];
        for i in 0..k {
            events.push(StreamEvent::TextDelta {
                text: format!("tok{i} "),
            });
        }
        events.push(text_stop());
        let provider = Arc::new(ScriptedFixture::new(vec![events.clone()]));
        let mut agent = Agent::new(provider, tools.clone(), cfg.clone());
        let t0 = Instant::now();
        consume_run(&mut agent, Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: "go".to_string() }],
            timestamp: 0,
        })
        .await;
        let total_us = t0.elapsed().as_nanos() as f64 / 1000.0;
        let line = format!(
            "RESULT|agent.stream_deltas_k{k}|total_us={total_us:.1}|per_delta_us={:.2}|info=one turn, fixture, no network",
            total_us / k as f64
        );
        let _ = writeln!(out, "{line}");
    }
}

// ---------------------------------------------------------------- scenario: tui

fn scenario_tui(out: &mut impl Write) {
    use nini_tui::render::render_frame;
    use nini_tui::state::{AppState, RunMode, TranscriptLine};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn build_state(n: usize) -> AppState {
        let mut state = AppState::default();
        state.run_state.mode = RunMode::Editing;
        let mut lines: Vec<TranscriptLine> = Vec::with_capacity(n);
        for i in 0..n {
            match i % 5 {
                0 => lines.push(TranscriptLine::User(format!("user prompt {i}"))),
                1 => lines.push(TranscriptLine::AssistantText(format!(
                    "## Section {i}\n\nSome **markdown** text with `code` and a list:\n\n- item a\n- item b {i}\n\n```rust\nfn f() {{ println!(\"{i}\"); }}\n```"
                ))),
                2 => lines.push(TranscriptLine::ToolCall {
                    id: format!("t{i}"),
                    name: "bash".to_string(),
                    args: format!("{{\"command\": \"ls -la {i}\"}}"),
                    collapsed: false,
                }),
                3 => lines.push(TranscriptLine::ToolResult {
                    id: format!("t{i}"),
                    name: "bash".to_string(),
                    ok: true,
                    content: format!("total output line {i}\nsecond line\nthird line"),
                    collapsed: false,
                    duration_ms: Some(4),
                }),
                _ => lines.push(TranscriptLine::Divider),
            }
        }
        Arc::make_mut(&mut state.transcript_state).lines = lines;
        state
    }

    for (w, h) in [(80u32, 24u32), (160, 40)] {
        for n in [100usize, 500, 2000] {
            let state = build_state(n);
            let backend = TestBackend::new(w as u16, h as u16);
            let mut terminal = Terminal::new(backend).unwrap();

            // warm-up
            for _ in 0..5 {
                terminal.draw(|f| render_frame(f, &state)).unwrap();
            }
            let iters = 100usize;
            let mut samples = Vec::with_capacity(iters);
            for _ in 0..iters {
                let t0 = Instant::now();
                terminal.draw(|f| render_frame(f, &state)).unwrap();
                samples.push(t0.elapsed().as_nanos() as f64 / 1000.0);
            }
            report(
                out,
                &format!("tui.frame_steady_{w}x{h}_lines{n}"),
                &samples,
                "unchanged state, cache warm",
            );

            // streaming: last assistant line grows every frame
            let mut state = build_state(n);
            {
                let lines = &mut Arc::make_mut(&mut state.transcript_state).lines;
                lines.push(TranscriptLine::AssistantText("streaming ".to_string()));
            }
            let backend = TestBackend::new(w as u16, h as u16);
            let mut terminal = Terminal::new(backend).unwrap();
            for i in 0..5 {
                let lines = &mut Arc::make_mut(&mut state.transcript_state).lines;
                let last = lines.len() - 1;
                if let Some(TranscriptLine::AssistantText(s)) = lines.get_mut(last) {
                    s.push_str(&format!("chunk{i} "));
                }
                terminal.draw(|f| render_frame(f, &state)).unwrap();
            }
            let iters = 100usize;
            let mut samples = Vec::with_capacity(iters);
            for i in 0..iters {
                let t0 = Instant::now();
                let lines = &mut Arc::make_mut(&mut state.transcript_state).lines;
                let last = lines.len() - 1;
                if let Some(TranscriptLine::AssistantText(s)) = lines.get_mut(last) {
                    s.push_str(&format!("chunk{i} "));
                }
                terminal.draw(|f| render_frame(f, &state)).unwrap();
                samples.push(t0.elapsed().as_nanos() as f64 / 1000.0);
            }
            report(
                out,
                &format!("tui.frame_streaming_{w}x{h}_lines{n}"),
                &samples,
                "last line grows each frame (markdown re-parse)",
            );
        }
    }
}

// ---------------------------------------------------------------- scenario: tools

async fn scenario_tools(out: &mut impl Write) {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().to_path_buf();
    let ctx = mk_ctx(&cwd);
    let registry = ToolRegistry::new()
        .register(Arc::new(BashTool::new()))
        .register(Arc::new(ReadTool::new()))
        .register(Arc::new(WriteTool::new()))
        .register(Arc::new(EditTool::new()));

    // fixture files
    let small = cwd.join("small.txt");
    std::fs::write(&small, (0..100).map(|i| format!("hello world line {i}\n")).collect::<String>()).unwrap(); // ~1.6KB
    let med = cwd.join("med.txt");
    let med_content = "line of text content {}\n".repeat(2000); // ~44KB
    std::fs::write(&med, med_content).unwrap();
    let big = cwd.join("big.txt");
    std::fs::write(&big, "line of text content {}\n".repeat(30000)).unwrap(); // ~660KB

    let bash = registry.get("bash").unwrap();
    let read = registry.get("read").unwrap();
    let write = registry.get("write").unwrap();
    let edit = registry.get("edit").unwrap();

    let cases: Vec<(&str, Arc<dyn nini_core::tool::Tool>, serde_json::Value)> = vec![
        ("bash_echo", bash.clone(), serde_json::json!({"command": "echo hello"})),
        ("bash_ls", bash.clone(), serde_json::json!({"command": "ls -la"})),
        ("read_1k", read.clone(), serde_json::json!({"path": small.display().to_string()})),
        ("read_44k", read.clone(), serde_json::json!({"path": med.display().to_string()})),
        ("read_660k", read.clone(), serde_json::json!({"path": big.display().to_string()})),
        ("write_10k", write.clone(), serde_json::json!({"path": cwd.join("w10k.txt").display().to_string(), "content": "x".repeat(10 * 1024)})),
        ("write_100k", write.clone(), serde_json::json!({"path": cwd.join("w100k.txt").display().to_string(), "content": "x".repeat(100 * 1024)})),
        ("edit_small", edit.clone(), serde_json::json!({"path": small.display().to_string(), "edits": [{"oldText": "hello world line 0", "newText": "replaced"}]})),
        ("edit_med", edit.clone(), serde_json::json!({"path": med.display().to_string(), "edits": [{"oldText": "line of text content 42", "newText": "replaced"}]})),
    ];

    for (name, tool, args) in cases {
        let iters = if name.starts_with("bash") { 200 } else { 300 };
        let mut samples = Vec::with_capacity(iters);
        for _ in 0..iters {
            let t0 = Instant::now();
            let out = tool.execute(args.clone(), ctx.clone()).await;
            samples.push(t0.elapsed().as_nanos() as f64 / 1000.0);
            if name.starts_with("edit") {
                let content = out.as_ref().map(|o| o.content.clone()).unwrap_or_else(|e| format!("ERR {e}"));
                assert!(!content.starts_with("edit failed"), "edit {name}: {content}");
            }
        }
        report(out, &format!("tools.{name}"), &samples, "direct Tool::execute, tempdir cwd");
    }

    // registry dispatch overhead: get + clone Arc (no execute)
    let samples = collect_us(1000, || {
        let _ = registry.get("bash");
    });
    report(out, "tools.registry_get", &samples, "ToolRegistry::get only");

    let samples = collect_us(200, || {
        let _ = registry.specs();
    });
    report(out, "tools.registry_specs", &samples, "specs() build for 4 tools");
}

// ---------------------------------------------------------------- scenario: stream

async fn scenario_stream(out: &mut impl Write) {
    use nini_ai::sse::SseParser;

    // --- D1: fixture stream, bare consumption (no agent loop) ---
    for k in [2000usize, 20000] {
        let mut events = vec![msg_start("m0")];
        for i in 0..k {
            events.push(StreamEvent::TextDelta { text: format!("tok{i} ") });
        }
        events.push(text_stop());
        let provider = Arc::new(ScriptedFixture::new(vec![events]));
        let mut samples = Vec::new();
        let iters = 10usize;
        for _ in 0..iters {
            let mut stream = provider.stream(Request {
                model: "fixture".to_string(),
                messages: vec![],
                tools: vec![],
                max_tokens: None,
                temperature: None,
                system: None,
                reasoning: None,
            });
            let t0 = Instant::now();
            while stream.next().await.is_some() {}
            let total_us = t0.elapsed().as_nanos() as f64 / 1000.0;
            samples.push(total_us);
        }
        let mean = samples.iter().sum::<f64>() / samples.len() as f64;
        let line = format!(
            "RESULT|stream.fixture_bare_k{k}|mean_us={mean:.1}|per_delta_us={:.3}|iters={}",
            mean / k as f64,
            iters
        );
        let _ = writeln!(out, "{line}");
    }

    // --- D2: SSE parser, OpenAI-style chunks, fed in small byte chunks ---
    for chunk_size in [64usize, 512] {
        let per_evt = "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"tok\"},\"finish_reason\":null}]}\n\n".to_string();
        let total_events = 20000usize;
        let mut samples = Vec::new();
        for _ in 0..10 {
            let mut parser = SseParser::new();
            let mut buf = String::new();
            for _ in 0..total_events {
                buf.push_str(&per_evt);
            }
            let bytes = buf.as_bytes().to_vec();
            let t0 = Instant::now();
            let mut got = 0usize;
            for off in (0..bytes.len()).step_by(chunk_size) {
                let end = (off + chunk_size).min(bytes.len());
                let evs = parser.feed(&bytes[off..end]).unwrap();
                got += evs.len();
            }
            let _ = parser.flush();
            let total_us = t0.elapsed().as_nanos() as f64 / 1000.0;
            samples.push(total_us);
            assert_eq!(got, total_events);
        }
        let mean = samples.iter().sum::<f64>() / samples.len() as f64;
        let mb = per_evt.len() as f64 * total_events as f64 / 1e6;
        let line = format!(
            "RESULT|stream.sse_parse_chunk{chunk_size}|mean_us={mean:.1}|per_event_us={:.3}|mb_per_s={:.1}|events={}",
            mean / total_events as f64,
            mb / (mean / 1e6),
            total_events
        );
        let _ = writeln!(out, "{line}");
    }

    // --- D3: real HTTP SSE path via OpenAiProvider against a local mock server ---
    {
        use nini_ai::openai::OpenAiProvider;

        const CHUNKS: usize = 5000;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                tokio::spawn(async move {
                    // read request head
                    let mut head = [0u8; 4096];
                    let mut filled = 0;
                    loop {
                        let n = sock.read(&mut head[filled..]).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        filled += n;
                        if head[..filled].windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                        if filled >= head.len() {
                            return;
                        }
                    }
                    let mut resp = String::from(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                    );
                    for i in 0..CHUNKS {
                        resp.push_str(&format!(
                            "data: {{\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"tok{i}\"}}}}]}}\n\n"
                        ));
                    }
                    resp.push_str("data: [DONE]\n\n");
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let provider = OpenAiProvider::new("test-key").with_base_url(format!("http://127.0.0.1:{port}/v1"));
        let mut samples = Vec::new();
        for _ in 0..10 {
            let mut stream = provider.stream(Request {
                model: "fixture-model".to_string(),
                messages: vec![],
                tools: vec![],
                max_tokens: Some(1024),
                temperature: None,
                system: None,
                reasoning: None,
            });
            let t0 = Instant::now();
            let mut n_events = 0usize;
            while let Some(ev) = stream.next().await {
                if ev.is_ok() {
                    n_events += 1;
                }
            }
            let total_us = t0.elapsed().as_nanos() as f64 / 1000.0;
            samples.push(total_us);
            assert!(n_events > CHUNKS / 2, "expected many events, got {n_events}");
        }
        server.abort();
        let mean = samples.iter().sum::<f64>() / samples.len() as f64;
        let line = format!(
            "RESULT|stream.http_sse_local|mean_us={mean:.1}|per_chunk_us={:.3}|chunks={CHUNKS}|iters={}",
            mean / CHUNKS as f64,
            samples.len()
        );
        let _ = writeln!(out, "{line}");
    }
}

// ---------------------------------------------------------------- scenario: session

fn session_entries(n: usize) -> Vec<nini_core::entries::SessionEntry> {
    use nini_core::entries::{
        AgentMessage as EntryAgentMessage, SessionEntry, SessionMessageEntry,
    };
    (0..n)
        .map(|i| {
            let user_json = serde_json::json!({
                "role": "user",
                "content": "user message {i}: please help me with this task, here is some context text",
                "timestamp": 1_700_000_000_000 + i as i64 * 1000,
            });
            let user: EntryAgentMessage = serde_json::from_str(
                &serde_json::to_string(&user_json).unwrap(),
            )
            .unwrap();
            let assistant_json = serde_json::json!({
                "role": "assistant",
                "content": [
                    {"type": "text", "text": format!(
                        "assistant reply {i}: here is a longer response with some explanation and details for the user"
                    )}
                ],
                "api": "openai",
                "provider": "openai",
                "model": "fixture-model",
                "usage": {"input": 10, "output": 20},
                "stopReason": "stop",
                "timestamp": 1_700_000_000_000 + i as i64 * 1000,
            });
            let assistant: EntryAgentMessage = serde_json::from_str(
                &serde_json::to_string(&assistant_json).unwrap(),
            )
            .unwrap();
            SessionEntry::Message(SessionMessageEntry {
                id: format!("e{i}"),
                parent_id: if i == 0 { None } else { Some(format!("e{}", i - 1)) },
                timestamp: "2026-01-01T00:00:00.000Z".to_string(),
                message: if i % 2 == 0 { user } else { assistant },
            })
        })
        .collect()
}

async fn scenario_session(out: &mut impl Write) {
    use nini_core::entries::SessionEntry;

    for n in [100usize, 1000, 5000] {
        let entries = session_entries(n);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");

        // full atomic write
        let codec = Codec::new(&path);
        let session = Session {
            header: SessionHeader::new("/tmp"),
            entries: entries.clone(),
            skipped_lines: 0,
        };
        let samples = collect_us(if n >= 5000 { 20 } else { 50 }, || {
            let _ = codec.write(&session);
        });
        report(out, &format!("session.write_full_n{n}"), &samples, "atomic full rewrite");

        // append single entry
        let samples = collect_us(200, || {
            let _ = codec.append(&entries[0]);
        });
        report(out, &format!("session.append_one_n{n}"), &samples, "single-entry append");

        // full read
        let samples = collect_us(if n >= 5000 { 20 } else { 50 }, || {
            let _s = codec.read();
        });
        report(out, &format!("session.read_full_n{n}"), &samples, "parse whole JSONL");

        // pure serde breakdown
        let samples = collect_us(50, || {
            for e in &entries {
                let _ = serde_json::to_string(e);
            }
        });
        let per = samples.iter().sum::<f64>() / samples.len() as f64 / n as f64;
        let line = format!(
            "RESULT|session.serde_serialize_n{n}|per_entry_us={per:.2}|info=serde_json::to_string only"
        );
        let _ = writeln!(out, "{line}");

        let text: String = entries
            .iter()
            .map(|e| serde_json::to_string(e).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        let samples = collect_us(20, || {
            for line in text.lines() {
                let _: SessionEntry = serde_json::from_str(line).unwrap();
            }
        });
        let per = samples.iter().sum::<f64>() / samples.len() as f64 / n as f64;
        let line = format!(
            "RESULT|session.serde_deserialize_n{n}|per_entry_us={per:.2}|info=serde_json::from_str only"
        );
        let _ = writeln!(out, "{line}");

        let size_kb = std::fs::metadata(&path).map(|m| m.len() as f64 / 1024.0).unwrap_or(0.0);
        let line = format!("RESULT|session.file_size_n{n}|kb={size_kb:.1}");
        let _ = writeln!(out, "{line}");
    }
}

// ---------------------------------------------------------------- main

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let scenario = args.first().map(|s| s.as_str()).unwrap_or("all");
    let profile_tag = std::env::var("NINI_PROF_PROFILE").unwrap_or_else(|_| "unknown".to_string());

    let mut out = BufWriter::new(std::io::stdout());
    let _ = writeln!(out, "RESULT|meta|profile={profile_tag}|scenario={scenario}");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();

    match scenario {
        "agent" => rt.block_on(scenario_agent(&mut out)),
        "tui" => scenario_tui(&mut out),
        "tools" => rt.block_on(scenario_tools(&mut out)),
        "stream" => rt.block_on(scenario_stream(&mut out)),
        "session" => rt.block_on(scenario_session(&mut out)),
        "all" => {
            rt.block_on(scenario_agent(&mut out));
            scenario_tui(&mut out);
            rt.block_on(scenario_tools(&mut out));
            rt.block_on(scenario_stream(&mut out));
            rt.block_on(scenario_session(&mut out));
        }
        other => {
            let _ = writeln!(
                out,
                "RESULT|meta|error=unknown scenario {other}; choices: agent tui tools stream session all"
            );
        }
    }
    let _ = out.flush();
}
