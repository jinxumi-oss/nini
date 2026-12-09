//! `vision` tool: 把图片发给本地视觉模型（Qwen3VL-4B，llama.cpp OpenAI 兼容端点），
//! 取回视觉事实描述。
//!
//! 这是调研/验收岗位（scout / verifier）的感知通道：视觉模型**只描述事实**，
//! 判断与决策交给主模型（见 `agent_roles.rs` 的「感知与推理分离」原则）。
//!
//! 端点与模型来自环境变量（**运行时标准**；默认值与 provider 注册表的 `local-vision` 条目一致）：
//!   - `VISION_BASE_URL`（默认 `http://127.0.0.1:8790/v1`）
//!   - `VISION_MODEL`（默认 `Qwen3VL-4B-Instruct-Q4_K_M.gguf`）
//!   - `VISION_API_KEY`（可选；llama.cpp 本地服务不鉴权）
//!
//! 双路径收敛口径：运行时标准是本处 `VISION_*` 环境变量；
//! `agent_roles.rs` 中 ROLE_CONFIGS 的 `vision_provider/vision_model` 字段是
//! **声明性真源**，只声明「哪些岗位可用视觉」，不承载端点/模型取值
//!（见 docs/plans/role-config-alignment-decision.md）。

use async_trait::async_trait;
use nini_core::tool::*;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Instant;
use tokio::fs;

const DEFAULT_VISION_BASE_URL: &str = "http://127.0.0.1:8790/v1";
const DEFAULT_VISION_MODEL: &str = "Qwen3VL-4B-Instruct-Q4_K_M.gguf";
const VISION_TIMEOUT_SECS: u64 = 120;
/// 视觉描述的输出上限（视觉事实清单不需要长篇）。
const VISION_MAX_TOKENS: u32 = 2048;

#[derive(Debug, Deserialize)]
struct VisionArgs {
    /// 图片文件路径（相对路径按工作目录解析）。
    path: String,
    /// 可选：针对图片要确认的具体问题。缺省时要求描述全部可见事实。
    #[serde(default)]
    question: Option<String>,
}

pub struct VisionTool {
    base_url: String,
    model: String,
    api_key: Option<String>,
}

impl VisionTool {
    pub fn new() -> Self {
        Self {
            base_url: std::env::var("VISION_BASE_URL")
                .unwrap_or_else(|_| DEFAULT_VISION_BASE_URL.to_string()),
            model: std::env::var("VISION_MODEL")
                .unwrap_or_else(|_| DEFAULT_VISION_MODEL.to_string()),
            api_key: std::env::var("VISION_API_KEY").ok(),
        }
    }

    /// 测试注入：显式指定端点/模型/密钥。
    pub fn with_config(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: Option<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            model: model.into(),
            api_key,
        }
    }

    fn mime_type(path: &Path) -> Option<&'static str> {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("png") => Some("image/png"),
            Some("jpg") | Some("jpeg") => Some("image/jpeg"),
            Some("webp") => Some("image/webp"),
            Some("gif") => Some("image/gif"),
            Some("bmp") => Some("image/bmp"),
            _ => None,
        }
    }
}

impl Default for VisionTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for VisionTool {
    fn name(&self) -> &'static str {
        "vision"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().to_string(),
            description: "把本地图片发给视觉模型，取回图片中可直接读到的事实描述（文字、数值、状态、图表等）。\
                          视觉模型只描述事实，不做推断；需要判断时把视觉事实交给主模型。".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "图片文件路径（相对路径按工作目录解析）"
                    },
                    "question": {
                        "type": "string",
                        "description": "可选：针对图片要确认的具体问题"
                    }
                },
                "required": ["path"]
            }),
        }
    }

    fn system_prompt_contribution(&self) -> Option<ToolSystemPrompt> {
        Some(ToolSystemPrompt {
            snippet: "vision：把图片发给本地视觉模型并取回事实描述（只描述，不判断）。".to_string(),
            guidelines: vec![
                "传图片的本地路径；视觉模型只返回它直接看到的事实。".to_string(),
                "不要让它做判断或决策——拿到视觉事实后由你整理/核对。".to_string(),
            ],
        })
    }

    async fn execute(&self, args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        let started = Instant::now();
        let parsed: VisionArgs = serde_json::from_value(args)
            .map_err(|e| ToolError::InvalidArgs(format!("vision 参数解析失败: {e}")))?;

        let path = Path::new(&parsed.path);
        let full = if path.is_absolute() {
            path.to_path_buf()
        } else {
            ctx.cwd.join(path)
        };
        let Some(mime) = Self::mime_type(&full) else {
            return Err(ToolError::InvalidArgs(format!(
                "不支持的图片格式: {}（支持 png/jpg/jpeg/webp/gif/bmp）",
                parsed.path
            )));
        };
        let bytes = fs::read(&full)
            .await
            .map_err(|e| ToolError::Io(format!("读取图片失败 {}: {e}", full.display())))?;
        if bytes.is_empty() {
            return Err(ToolError::Io(format!("图片文件为空: {}", full.display())));
        }

        let text = match &parsed.question {
            Some(q) if !q.trim().is_empty() => format!(
                "请只回答关于这张图片的问题：{}\n只描述图中能直接看到的事实，不要推断。",
                q.trim()
            ),
            _ => "请列出这张图片中能直接读到的全部事实（文字、数值、状态、图表数据等），\
                  每条注明在图中的位置。只描述事实，不要推断或补充。"
                .to_string(),
        };

        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let mut body = json!({
            "model": self.model,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": text},
                    {"type": "image_url", "image_url": {"url": format!("data:{mime};base64,{}", base64_encode(&bytes))}}
                ]
            }],
            "max_tokens": VISION_MAX_TOKENS,
            "temperature": 0,
        });
        // 本地 llama.cpp 端点认 enable_thinking=false（模板开关，变量名必须是 enable_thinking）。
        body["chat_template_kwargs"] = json!({"enable_thinking": false, "thinking": false});

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(VISION_TIMEOUT_SECS))
            .build()
            .map_err(|e| ToolError::Internal(format!("构建 HTTP 客户端失败: {e}")))?;
        let mut req = client.post(&url).json(&body);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }
        let resp = req.send().await.map_err(|e| {
            ToolError::Internal(format!(
                "视觉服务请求失败（{}）：{e}（确认视觉服务已启动）",
                self.base_url
            ))
        })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body_text = resp.text().await.unwrap_or_default();
            return Err(ToolError::Internal(format!(
                "视觉服务返回 {status}：{}",
                body_text.chars().take(300).collect::<String>()
            )));
        }
        let v: Value = resp
            .json()
            .await
            .map_err(|e| ToolError::Internal(format!("视觉服务响应解析失败: {e}")))?;
        let content = v
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or("（视觉服务未返回内容）")
            .to_string();

        Ok(ToolOutput {
            content,
            is_error: false,
            details: Some(json!({
                "model": self.model,
                "image_bytes": bytes.len(),
                "mime": mime,
            })),
            duration_ms: started.elapsed().as_millis() as u64,
            terminate: false,
        })
    }
}

/// 标准 base64 编码（无依赖实现，避免为一个工具引入新 crate）。
fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[((b0 & 0x03) << 4 | b1 >> 4) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((b1 & 0x0F) << 2 | b2 >> 6) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encode_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn mime_type_recognizes_images() {
        assert_eq!(VisionTool::mime_type(Path::new("a.PNG")), Some("image/png"));
        assert_eq!(
            VisionTool::mime_type(Path::new("a.jpg")),
            Some("image/jpeg")
        );
        assert_eq!(
            VisionTool::mime_type(Path::new("a.webp")),
            Some("image/webp")
        );
        assert_eq!(VisionTool::mime_type(Path::new("a.txt")), None);
        assert_eq!(VisionTool::mime_type(Path::new("a")), None);
    }

    /// E2E：对真实视觉服务（8790）调用 vision 工具。
    ///
    /// 服务未启动时跳过（CI 与未部署环境不应因此失败）；服务在时必须
    /// 走完 base64 → HTTP → 解析的完整代码路径并拿到事实描述。
    #[tokio::test]
    async fn vision_e2e_against_local_service() {
        let probe = reqwest::Client::new()
            .get("http://127.0.0.1:8790/health")
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await;
        let service_up = probe.map(|r| r.status().is_success()).unwrap_or(false);
        if !service_up {
            eprintln!("视觉服务 8790 未启动，跳过 E2E");
            return;
        }

        // 1x1 红色 PNG（已知合法 base64）。
        let png_b64 =
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let png_bytes = base64_decode(png_b64).expect("测试 PNG 解码成功");
        let dir = std::env::temp_dir().join("nini-vision-e2e");
        std::fs::create_dir_all(&dir).unwrap();
        let img_path = dir.join("pixel.png");
        std::fs::write(&img_path, &png_bytes).unwrap();

        let tool = VisionTool::with_config(
            "http://127.0.0.1:8790/v1",
            "Qwen3VL-4B-Instruct-Q4_K_M.gguf",
            None,
        );
        let out = tool
            .execute(
                serde_json::json!({"path": img_path.to_string_lossy()}),
                nini_core::tool::ToolContext::default(),
            )
            .await
            .expect("vision 工具执行成功");
        assert!(!out.is_error, "工具不应报错");
        assert!(!out.content.trim().is_empty(), "应返回视觉描述");
        eprintln!(
            "视觉服务返回: {}",
            out.content.chars().take(120).collect::<String>()
        );
    }
}

/// 测试用 base64 解码（与编码互逆，校验编码实现正确性）。
#[cfg(test)]
fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let alpha = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut inv = [-1i8; 128];
    for (i, &c) in alpha.iter().enumerate() {
        inv[c as usize] = i as i8;
    }
    let bytes: Vec<u8> = s
        .bytes()
        .filter(|b| *b != b'=' && inv[*b as usize] >= 0)
        .collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let v: u32 = chunk
            .iter()
            .enumerate()
            .map(|(i, b)| (inv[*b as usize] as u32) << (18 - 6 * i))
            .sum();
        out.push((v >> 16) as u8);
        if chunk.len() > 2 {
            out.push((v >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(v as u8);
        }
    }
    Some(out)
}
