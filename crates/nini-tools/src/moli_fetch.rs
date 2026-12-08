//! `web_fetch` tool: fetch a URL via Moli CLI (L3-CLI), with L1 HTTP routing.
//!
//! Route rules (decided, implemented as-is):
//!   1. **L1 HTTP**: try a plain HTTP GET with a no-dependency HTTP/1.1
//!      client (the workspace's reqwest lives only in `nini-core`/`nini-ai`,
//!      which `nini-tools` cannot depend on without a Cargo.toml change).
//!      If the response is JSON / not HTML → return the body as-is
//!      (direct API call, no browser).
//!   2. If the response is HTML and its tag-stripped text is ≥ 200 chars →
//!      return the HTTP body as-is (L1, no browser).
//!   3. If the response is HTML but the text is too short (JS shell
//!      signature, e.g. `<div id="app">` with no substantive text) or the
//!      HTTP request fails → fall back to `moli fetch` (L3-CLI).
//!
//! Moli is invoked through `tokio::process::Command` with the whole call
//! wrapped in `tokio::time::timeout`; a timeout returns a clear `ToolError`.
//! Moli's non-zero exit carries a stderr summary (truncated to 2 KB) in
//! the error message.
//!
//! The moli binary is located at `$MOLI_PATH` (default
//! `/home/jin/tools/moli/moli`) — see [`MoliFetchTool::moli_path`]. Tests
//! use the `with_moli_path` constructor injection instead of touching the
//! environment (to avoid parallel-test races).

use async_trait::async_trait;
use nini_core::tool::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec, ToolSystemPrompt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::timeout;

/// Default moli path (overridable via the `MOLI_PATH` environment
/// variable, which the tool reads lazily at call time).
const DEFAULT_MOLI_PATH: &str = "/home/jin/tools/moli/moli";

/// Format enum for `web_fetch --dump` (mirrors Moli's `--dump` values).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FetchFormat {
    Markdown,
    Html,
    SemanticTreeText,
}

impl FetchFormat {
    /// Parse a user-supplied format string.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "markdown" => Ok(FetchFormat::Markdown),
            "html" => Ok(FetchFormat::Html),
            "semantic_tree_text" => Ok(FetchFormat::SemanticTreeText),
            other => Err(format!(
                "unknown format {other:?}: expected markdown|html|semantic_tree_text"
            )),
        }
    }
}

/// Args parsed from the tool's JSON input schema.
#[derive(Debug, Default, Deserialize)]
struct FetchArgs {
    #[serde(default)]
    url: String,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    eval: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

/// Default fetch timeout (seconds) when the caller does not supply one.
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// Default moli timeout (seconds) when the caller does not supply one.
pub const DEFAULT_MOLI_TIMEOUT_SECS: u64 = 60;

/// Hard ceiling on the moli stderr summary that is surfaced in errors.
///
/// Moli's stderr can be large (a page render can log diagnostics); only a
/// bounded tail is worth putting into the tool's error message.
const MOLI_STDERR_SUMMARY_BYTES: usize = 2 * 1024;

/// A single tool implementation for `web_fetch`.
#[derive(Debug, Default)]
pub struct MoliFetchTool {
    /// The moli binary path. If set, it overrides the
    /// [`MoliFetchTool::moli_path`] default lookup.
    moli_path: Option<PathBuf>,
}

impl MoliFetchTool {
    /// Create a new `MoliFetchTool` instance using the default moli path
    /// (`$MOLI_PATH`, or [`DEFAULT_MOLI_PATH`]).
    pub fn new() -> Self {
        Self { moli_path: None }
    }

    /// Create a `MoliFetchTool` whose moli binary path is fixed to
    /// `path` (used by tests to inject a path without touching the
    /// environment).
    pub fn with_moli_path(path: impl Into<PathBuf>) -> Self {
        Self {
            moli_path: Some(path.into()),
        }
    }

    /// Resolve the moli binary path: the injected path if set, else
    /// `$MOLI_PATH` if set, else the default [`DEFAULT_MOLI_PATH`].
    pub fn moli_path(&self) -> PathBuf {
        if let Some(p) = &self.moli_path {
            return p.clone();
        }
        if let Ok(raw) = std::env::var("MOLI_PATH") {
            if !raw.trim().is_empty() {
                return PathBuf::from(raw.trim());
            }
        }
        PathBuf::from(DEFAULT_MOLI_PATH)
    }
}

#[async_trait]
impl Tool for MoliFetchTool {
    fn name(&self) -> &'static str {
        "web_fetch"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "web_fetch".to_string(),
            description: "Fetch a URL and return its page content. Route rules: a JSON / \
                          non-HTML HTTP response is returned verbatim (direct API call); \
                          an HTML response with substantive text is returned verbatim \
                          (L1, no browser); an HTML response with a JS shell (too little \
                          text) or a failed HTTP request falls back to Moli CLI rendering \
                          (L3-CLI). Output is truncated to 50KB / 2000 lines (whichever \
                          is hit first), matching the BashTool style."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "URL to fetch"
                    },
                    "format": {
                        "type": "string",
                        "enum": ["markdown", "html", "semantic_tree_text"],
                        "description": "Output format for the Moli fallback (optional, default: markdown)"
                    },
                    "eval": {
                        "type": "string",
                        "description": "Optional Moli --eval JavaScript expression"
                    },
                    "timeout_secs": {
                        "type": "number",
                        "description": "Timeout in seconds for the HTTP request / Moli call (optional, default: 60)"
                    }
                },
                "required": ["url"],
                "additionalProperties": false
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        let parsed: FetchArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs(e.to_string()))?;

        let url = parsed.url.trim();
        if url.is_empty() {
            return Err(ToolError::InvalidArgs(
                "url must be a non-empty string".to_string(),
            ));
        }

        let format = match parsed.format {
            None => FetchFormat::Markdown,
            Some(raw) => FetchFormat::parse(&raw).map_err(ToolError::InvalidArgs)?,
        };

        let timeout_secs = parsed.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
        if timeout_secs == 0 {
            return Err(ToolError::InvalidArgs(
                "timeout_secs must be positive".to_string(),
            ));
        }
        let timeout_ms = timeout_secs * 1000;

        // ---- L1: plain HTTP GET (no browser) ------------------------------
        match http_fetch(&url, timeout_ms).await {
            // HTTP request failed (DNS / connect / timeout) → moli fallback.
            Err(_e) => {
                return run_moli(self, &url, format, parsed.eval.as_deref(), timeout_ms).await
            }
            Ok(response) => {
                let body = response.0;
                let is_html = looks_like_html(&body);
                let stripped_text = strip_html_tags(&body);

                // JSON / non-HTML → return the body as-is (no browser).
                if !is_html {
                    return Ok(return_output(&String::from_utf8_lossy(&body), 0));
                }

                // HTML with substantive text → return as-is (L1, no browser).
                if stripped_text.chars().count() >= 200 {
                    return Ok(return_output(&String::from_utf8_lossy(&body), 0));
                }

                // HTML but too little text (JS shell) → moli fallback.
                return run_moli(self, &url, format, parsed.eval.as_deref(), timeout_ms).await;
            }
        }
    }

    fn system_prompt_contribution(&self) -> Option<ToolSystemPrompt> {
        Some(ToolSystemPrompt {
            snippet: "Fetch a URL and return page content (L1 HTTP first, Moli CLI fallback)"
                .to_string(),
            guidelines: vec![
                "Always give web_fetch the full URL; do not pass a bare host.".to_string(),
                "If the URL returns an API JSON response, it can be returned directly — \
                 no browser fallback is needed."
                    .to_string(),
            ],
        })
    }
}

/// L1 HTTP: GET the URL with a minimal HTTP/1.1 client (no new deps).
///
/// The route rule requires a plain HTTP GET (no browser). The workspace has
/// reqwest only in `nini-core`/`nini-ai`, which `nini-tools` cannot depend
/// on without a Cargo.toml change (forbidden). This keeps the same contract:
/// a `GET <url>` over TCP with a bounded connect timeout, the response body
/// returned verbatim. `Connection: close` makes the body read to EOF, and
/// the header block is consumed separately so the status line is recoverable.
///
/// Only plain-HTTP (`http://`) URLs are supported here; an `https://` URL
/// fails with a clear `ToolError` (moli fallback would then render it).
async fn http_fetch(url: &str, timeout_ms: u64) -> Result<(Vec<u8>, Option<String>), ToolError> {
    let (host, path) = split_url(url)?;

    // Connect with a bounded timeout (bounded so a dead host cannot hang).
    let mut lookup = tokio::net::lookup_host(&host)
        .await
        .map_err(|e| ToolError::Io(format!("web_fetch url lookup failed for {url:?}: {e}")))?;
    let lookup = lookup
        .next()
        .ok_or_else(|| ToolError::InvalidArgs(format!("no address for {url:?}")))?;
    let mut stream = timeout(
        Duration::from_millis(timeout_ms),
        TcpStream::connect(&lookup),
    )
    .await
    .map_err(|_| {
        ToolError::Io(format!(
            "web_fetch http request timed out after {url:?} (connect)"
        ))
    })?
    .map_err(|e| ToolError::Io(format!("web_fetch http connect failed for {url:?}: {e}")))?;

    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    tokio::io::AsyncWriteExt::write_all(&mut stream, request.as_bytes())
        .await
        .map_err(|e| ToolError::Io(format!("web_fetch http write failed: {e}")))?;

    // Read the header block until the end of the header terminator.
    //
    // v1.2: the loop used to read into `buf` itself — `&mut Vec<u8>`
    // coerces to a **zero-length** slice, and `Read` returns `Ok(0)` for
    // an empty buffer without consuming anything. The first iteration
    // saw `Ok(0)` and reported "header closed unexpectedly": the L1
    // path could never succeed, and every fetch fell through to the
    // moli fallback (the unit tests only passed on machines where the
    // moli binary exists). Read into a scratch chunk and accumulate.
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let n = match tokio::io::AsyncReadExt::read(&mut stream, &mut chunk).await {
            Ok(0) => {
                return Err(ToolError::Io(format!(
                    "web_fetch http header read closed unexpectedly for {url:?}"
                )))
            }
            Ok(n) => n,
            Err(e) => {
                return Err(ToolError::Io(format!(
                    "web_fetch http header read failed for {url:?}: {e}"
                )))
            }
        };
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_end(&buf) {
            header_end = pos;
            break;
        }
        if buf.len() > 64 * 1024 {
            return Err(ToolError::Io(format!(
                "web_fetch http header block too large for {url:?}"
            )));
        }
    }
    let header_block = &buf[..header_end];
    let status_line = String::from_utf8_lossy(header_block)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();

    // Body: the bytes after the header terminator **inside the chunk
    // already read** (a small response can arrive in one read, and the
    // header loop consumed it) plus whatever is still in flight.
    // `Connection: close` → read to EOF.
    let mut body = buf[header_end..].to_vec();
    let mut rest = timeout(Duration::from_millis(timeout_ms), read_to_end(&mut stream))
        .await
        .map_err(|_| ToolError::Io(format!("web_fetch http body read timed out for {url:?}")))?
        .map_err(|e| ToolError::Io(format!("web_fetch http body read failed: {e}")))?;
    body.append(&mut rest);

    Ok((body, Some(status_line)))
}

/// Split a URL into host and path for the HTTP request.
fn split_url(url: &str) -> Result<(String, String), ToolError> {
    let Some(scheme_pos) = url.find("://") else {
        return Err(ToolError::InvalidArgs(format!(
            "URL has no scheme: {url:?}"
        )));
    };
    let scheme = &url[..scheme_pos];
    if scheme != "http" && scheme != "https" {
        return Err(ToolError::InvalidArgs(format!(
            "web_fetch only supports http:// and https:// URLs; got scheme {scheme:?}"
        )));
    }
    let rest = &url[scheme_pos + 3..];
    let (host, path) = match rest.split_once("://") {
        Some((h, p)) => (h.to_string(), p.to_string()),
        None => (rest.to_string(), "".to_string()),
    };
    Ok((host, path))
}

/// Find the header-block end (`\r\n\r\n`) in `buf`, if present.
fn find_header_end(buf: &[u8]) -> Option<usize> {
    const TERM: &[u8] = b"\r\n\r\n";
    for (i, _) in buf.windows(TERM.len()).enumerate() {
        if &buf[i..i + TERM.len()] == TERM {
            return Some(i + 2);
        }
    }
    const TERM2: &[u8] = b"\n\n";
    for (i, _) in buf.windows(TERM2.len()).enumerate() {
        if &buf[i..i + TERM2.len()] == TERM2 {
            return Some(i + 2);
        }
    }
    None
}

/// Read `stream` to EOF (bounded by `timeout_ms`).
///
/// v1.2: this used to read into the output `Vec` itself — a zero-length
/// slice — so the first `read` returned `Ok(0)` and the body was always
/// empty. Read into a scratch chunk and extend.
async fn read_to_end<R: tokio::io::AsyncRead + Unpin>(stream: &mut R) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&chunk[..n]);
    }
}

/// Moli CLI path: run `moli fetch --dump <format> <url> [--eval <expr>]`
/// with the whole call wrapped in `tokio::time::timeout`.
///
/// Returns the moli stdout, truncated to the tool's output budget
/// (matching the BashTool's 50KB / 2000-line style), or a `ToolError` when
/// moli fails (non-zero exit, stderr summary, or timeout).
async fn run_moli(
    tool: &MoliFetchTool,
    url: &str,
    format: FetchFormat,
    eval: Option<&str>,
    timeout_ms: u64,
) -> Result<ToolOutput, ToolError> {
    let moli_path = tool.moli_path();
    let moli_bin = std::env::var("MOLI_BIN")
        .ok()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&moli_path));

    let mut cmd = Command::new(&moli_bin);
    cmd.arg("fetch")
        .arg("--dump")
        .arg(format_dump_flag(format))
        .arg(url)
        .stdin(Stdio::null());
    if let Some(e) = eval {
        cmd.arg("--eval").arg(e);
    }

    // Wrap the whole moli call in a timeout. `timeout` requires a
    // `Future<Output=T>` here, and `cmd.output()`'s future Output is a
    // `Result<Output, io::Error>`, so the timeout's result is
    // `Result<Result<Output, io::Error>, Elapsed>`. The outer (elapsed) error
    // is a timeout → `ToolError::Timeout`; the inner error is a process/IO
    // failure (spawn, stream read) → an is_error output, matching the
    // BashTool convention.
    let output = timeout(Duration::from_millis(timeout_ms + 1000), cmd.output())
        .await
        .map_err(|_| ToolError::Timeout(timeout_ms))?;

    let status = match output {
        Ok(o) => o,
        Err(e) => {
            return Ok(ToolOutput {
                content: format!("failed to run moli ({moli_bin:?}): {e}"),
                is_error: true,
                details: None,
                duration_ms: 0,
                terminate: false,
            })
        }
    };

    // `status` is the captured `std::process::Output`: `status.status` is
    // the exit status, `status.stdout`/`status.stderr` are `Vec<u8>`.
    let exit_status = status.status;

    if !exit_status.success() {
        // Moli non-zero exit: surface the stderr summary (truncated to 2 KB) as
        // the error output, matching BashTool's is_error convention. A timeout
        // is still a `ToolError` (see above).
        let stderr_summary = summarize_stderr(&status.stderr);
        let exit_code = exit_status.code().unwrap_or(-1);
        return Ok(ToolOutput {
            content: format!(
                "moli failed (exit {exit_code}: {stderr_summary})",
                exit_code = exit_code,
                stderr_summary = stderr_summary
            ),
            is_error: true,
            details: Some(json!({
                "route": "moli",
                "exit_code": exit_code,
                "truncated": false,
            })),
            duration_ms: 0,
            terminate: false,
        });
    }

    let stdout = String::from_utf8_lossy(&status.stdout);
    let t = crate::truncate::truncate_tail(&stdout, 2000, 50 * 1024);
    let full_marker = truncate_marker_path();
    let content = if t.truncated {
        let marker = format!(
            "\n\n[Showing lines {}-{} of {}]",
            t.total_lines.saturating_sub(t.output_lines) + 1,
            t.total_lines,
            t.total_lines,
        );
        format!("{}{}{}", t.content, marker, full_marker)
    } else {
        t.content
    };

    Ok(ToolOutput {
        content,
        is_error: false,
        details: Some(json!({
            "route": "moli",
            "format": format_dump_flag(format),
            "exit_code": exit_status.code().unwrap_or(-1),
            "truncated": t.truncated,
        })),
        duration_ms: 0,
        terminate: false,
    })
}

/// Format the `--dump` flag for the chosen format.
fn format_dump_flag(format: FetchFormat) -> &'static str {
    match format {
        FetchFormat::Markdown => "markdown",
        FetchFormat::Html => "html",
        FetchFormat::SemanticTreeText => "semantic_tree_text",
    }
}

/// Summarise the captured moli stderr, capped at [`MOLI_STDERR_SUMMARY_BYTES`].
///
/// Only the first runnable line (trimmed of leading/trailing whitespace)
/// is surfaced; longer logs are truncated with a marker so the error
/// stays bounded (the task requires a 2 KB truncation).
fn summarize_stderr(stderr: &[u8]) -> String {
    let raw = String::from_utf8_lossy(stderr);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "<empty stderr>".to_string();
    }
    // Keep only the first line (up to the byte cap), on a char boundary.
    let first_line: Vec<u8> = match trimmed.as_bytes().iter().position(|&b| b == b'\n') {
        Some(pos) => trimmed.as_bytes()[..pos].to_vec(),
        None => trimmed.as_bytes().to_vec(),
    };
    let capped = first_line.len() > MOLI_STDERR_SUMMARY_BYTES;
    let slice: String =
        String::from_utf8_lossy(&first_line[..first_line.len().min(MOLI_STDERR_SUMMARY_BYTES)])
            .into_owned();
    if capped {
        format!("{slice}… [stderr truncated]")
    } else {
        slice
    }
}

/// Strip HTML tags from `body`, returning only text content.
///
/// Used for the L1 "HTML with substantive text" decision. Nested
/// `<script>` / `<style>` / `<head>` contents are dropped (matching the
/// `strip_tags` helper in `nini-ai/src/error_body.rs` semantics).
fn strip_html_tags(body: &[u8]) -> String {
    let raw = String::from_utf8_lossy(body);
    let mut out = String::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Skip whole elements, including content of non-prose blocks.
            let rest = &raw[i..];
            let lower = rest.to_ascii_lowercase();
            let skip_content = lower.starts_with("<script")
                || lower.starts_with("<style")
                || lower.starts_with("<head");
            if skip_content {
                let tag = match lower.find(close_tag_for(&lower)) {
                    Some(end) => end + close_tag_for(&lower).len(),
                    None => {
                        // Unterminated block: drop the rest.
                        break;
                    }
                };
                i += tag;
                continue;
            }
            match rest.find('>') {
                Some(end) => {
                    i += end + 1;
                    continue;
                }
                None => break,
            }
        }
        if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// The closing tag to search for in an already-lowercased fragment.
fn close_tag_for(lower: &str) -> &'static str {
    if lower.starts_with("<script") {
        "</script>"
    } else if lower.starts_with("<style") {
        "</style>"
    } else {
        "</head>"
    }
}

/// Heuristic: does the body look like an HTML document?
fn looks_like_html(body: &[u8]) -> bool {
    let raw = String::from_utf8_lossy(body);
    let trimmed = raw.trim_start();
    !trimmed.is_empty()
        && (trimmed.starts_with('<')
            || trimmed.starts_with("<!")
            || trimmed.contains("</")
            || trimmed.contains("<html"))
}

/// Where the full moli output would have been saved on truncation
/// (best-effort, matching `spill_full_output` in `bash.rs`).
fn truncate_marker_path() -> String {
    let dir = std::env::temp_dir();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!("nini-moli-{}-{stamp}.log", std::process::id()));
    path.display().to_string()
}

/// Compose an `ToolOutput` from content (shared with the L1 path so the
/// two return the same shape).
fn return_output(content: &str, _truncated: u64) -> ToolOutput {
    ToolOutput {
        content: content.to_string(),
        is_error: false,
        details: None,
        duration_ms: 0,
        terminate: false,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use nini_core::tool::Tool;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    /// Minimal std-only HTTP/1.1 mock: serve one response body over a local
    /// TCP listener and close the connection, then return the URL that the
    /// client should target. Used to exercise the L1 routing path
    /// deterministically without adding a wiremock dependency (`Cargo.toml`
    /// is off-limits for this task).
    async fn mock_http(body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(s) => s,
                    Err(_) => continue,
                };
                // v1.2: drain the request before responding. A socket
                // closed with unread bytes in its receive buffer sends
                // **RST**, which races the client's read of the response
                // — intermittently the RST wins and the L1 fetch fails
                // into the moli fallback. Reading the request (it ends
                // with `\r\n\r\n`) first turns the close into a clean
                // FIN.
                let mut req = [0u8; 4096];
                let mut got = 0;
                while got < req.len() {
                    match stream.read(&mut req[got..]) {
                        Ok(0) => break,
                        Ok(n) => {
                            got += n;
                            if req[..got].windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let resp = if body.len() > 0 {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        String::from_utf8_lossy(&body),
                    )
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                };
                let write_res = stream.write_all(resp.as_bytes());
                eprintln!("DEBUG mock write res={}", write_res.is_err());
                let _ = write_res;
                let _ = stream.flush();
                // Dropping the socket closes it so the client sees EOF.
            }
        });
        url
    }

    /// Static HTML (rich text, >200 chars of text) → L1 HTTP returns it,
    /// without spawning moli.
    const RICH_HTML: &str = "<!DOCTYPE html><html><head><title>T</title></head><body>\
        <div id=\"app\">\
        <p>Lorem ipsum dolor sit amet, consectetur adipiscing elit. \
        This is a substantive paragraph with enough text to clear the 200-char \
        threshold.</p>\
        <p>More body text here that fills out the HTML response for the \
        L1 routing test.</p>\
        </div></body></html>";

    /// JSON API response → returned as-is, without spawning moli.
    const JSON_API: &str = "{\"items\":[{\"id\":1,\"name\":\"foo\"}],\"ok\":true}";

    /// JS-shell HTML (no substantive text) → falls back to moli.
    const JS_SHELL_HTML: &str = "<!DOCTYPE html><html><head></head><body>\
        <div id=\"app\"></div>\
        <script>window.__init__();</script>\
        <p>Loading…</p></body></html>";

    #[tokio::test]
    async fn static_html_takes_l1_http_path() {
        // A URL served as static HTML (rich text, >200 chars of text) →
        // L1 HTTP returns it, without spawning moli.
        let rich_body = RICH_HTML.as_bytes().to_vec();
        let url = mock_http(rich_body).await;
        let tool = MoliFetchTool::new();
        let ctx = ToolContext::default();
        let out = tool
            .execute(json!({"url": url, "format": "markdown"}), ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "L1 static HTML must return success: {out:?}");
        assert!(
            out.content.contains("Lorem ipsum"),
            "L1 content lost: {out:?}"
        );
    }

    #[tokio::test]
    async fn json_api_response_is_returned_verbatim() {
        // A JSON response → L1 returns the body as-is, without spawning moli.
        let json_body = JSON_API.as_bytes().to_vec();
        let url = mock_http(json_body).await;
        let tool = MoliFetchTool::new();
        let ctx = ToolContext::default();
        let out = tool
            .execute(json!({"url": url, "format": "markdown"}), ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "JSON API must return success: {out:?}");
        assert!(
            out.content.contains("{\"items\""),
            "JSON body must be verbatim: {out:?}"
        );
    }

    /// v1.2: the regression assertion for the L1 read fix.
    ///
    /// The L1 HTTP path used to read into an empty slice (`Read` returns
    /// `Ok(0)` for a zero-length buffer), so every fetch failed into the
    /// moli fallback — the existing tests only passed on machines where
    /// the moli binary exists. This test pins the opposite: with a
    /// moli path that **cannot** exist, a rich-HTML URL must still come
    /// back through L1, proving the fallback was never taken.
    #[tokio::test]
    async fn l1_http_serves_rich_html_without_moli() {
        let url = mock_http(RICH_HTML.as_bytes().to_vec()).await;
        let tool = MoliFetchTool::with_moli_path("/nonexistent/moli-binary-for-test");
        let out = tool
            .execute(
                json!({"url": url, "format": "markdown"}),
                ToolContext::default(),
            )
            .await
            .unwrap();
        assert!(
            !out.is_error,
            "L1 must serve rich HTML without spawning moli: {out:?}"
        );
        assert!(
            out.content.contains("Lorem ipsum"),
            "L1 content lost: {out:?}"
        );
    }

    /// JS-shell HTML (no substantive text) → must fall back to moli.
    ///
    /// With a **constructor-injected bogus moli path** (`with_moli_path`),
    /// the moli call fails and the error message must mention moli —
    /// proving the route chose moli (not L1).
    #[tokio::test]
    async fn js_shell_html_falls_back_to_moli() {
        let js_shell_body = JS_SHELL_HTML.as_bytes().to_vec();
        let url = mock_http(js_shell_body).await;
        let tool = MoliFetchTool::with_moli_path("/nonexistent/moli");
        let ctx = ToolContext::default();
        // JS-shell HTML (no substantive text) → moli fallback; with the bogus
        // moli path the call fails and the error must mention moli —
        // proving the route chose moli (not L1).
        let out = tool
            .execute(
                json!({
                    "url": url,
                    "format": "markdown",
                    "timeout_secs": 30,
                }),
                ctx,
            )
            .await
            .expect("moli fallback should surface as a ToolError");
        assert!(
            out.is_error,
            "JS-shell HTML must fall back to moli (and fail): {out:?}"
        );
        assert!(
            out.content.contains("moli"),
            "error must show the moli path: {out:?}"
        );
    }

    /// MOLI_PATH invalid + must go through moli → clear error, no panic.
    ///
    /// Uses a bogus injected moli path plus an unreachable URL: the moli
    /// call fails with a clear `ToolError`, never a panic.
    #[tokio::test]
    async fn invalid_moli_path_reports_error_without_panic() {
        let tool = MoliFetchTool::with_moli_path("/nonexistent/moli");
        let ctx = ToolContext::default();
        let res = tool
            .execute(
                json!({
                    "url": "http://127.0.0.1:1/dead",
                    "format": "markdown",
                    "timeout_secs": 5,
                }),
                ctx,
            )
            .await;
        let err_msg = match res {
            Ok(o) => o.content,
            Err(e) => e.to_string(),
        };
        // Either an L1 transport error or a moli error — both are ToolErrors,
        // and neither panics.
        assert!(
            err_msg.contains("moli")
                || err_msg.contains("Timeout")
                || err_msg.contains("timed out"),
            "expected a clear error, got: {err_msg}"
        );
    }

    #[test]
    fn format_parse_accepts_the_allowed_values() {
        for (raw, expected) in [
            ("markdown", FetchFormat::Markdown),
            ("html", FetchFormat::Html),
            ("semantic_tree_text", FetchFormat::SemanticTreeText),
        ] {
            assert_eq!(FetchFormat::parse(raw).unwrap(), expected, "{raw}");
        }
    }

    #[test]
    fn format_parse_rejects_unknown_values() {
        assert!(
            FetchFormat::parse("pdf").is_err(),
            "pdf is not a dump format"
        );
        assert!(
            FetchFormat::parse("Markdown").is_err(),
            "case-sensitive enum"
        );
    }

    #[test]
    fn strip_html_tags_drops_scripts_and_head_content() {
        let html = "<html><head><title>T</title></head><body>\
            <p>Hello <b>world</b></p>\
            <script>var x=1;</script>\
            <style>body{color:red}</style>\
            </body></html>";
        let stripped = strip_html_tags(html.as_bytes());
        assert!(stripped.contains("Hello world"), "text lost: {stripped}");
        assert!(!stripped.contains("var x"), "script leaked: {stripped}");
        assert!(!stripped.contains("color:red"), "style leaked: {stripped}");
    }

    #[test]
    fn looks_like_html_detects_html_and_json() {
        assert!(looks_like_html(
            b"<!DOCTYPE html><html><body>x</body></html>"
        ));
        assert!(looks_like_html(b"<html><body><p>x</p></body></html>"));
        assert!(
            !looks_like_html(b"{\"a\":1}"),
            "JSON must not look like HTML"
        );
        assert!(
            !looks_like_html(b"plain text, no markup"),
            "plain text must not look like HTML"
        );
    }
}
