// ModelRouter.ts → router.rs
// OpenAI 兼容 SSE 流式解析：reqwest 流式读取 → 按 data: 行切分 → [DONE] 结束。
// 2.2.13：去掉「失败/空响应静默换兜底台词」语义——失败就是失败，返回 Err 由前端说人话。

use futures_util::StreamExt;
use reqwest::Client;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::Duration;

use crate::engine::sampling::SamplingParams;
use crate::store::models;

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub messages: Vec<Value>,
    pub provider: String,
    pub model: String,
    pub temperature: f64,
    pub max_tokens: u64,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub sampling: SamplingParams,
    pub reasoning_effort: Option<String>,
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// 兼容用户把完整端点粘进来的情况：`.../v1/chat/completions` 再去拼一次路径
/// 会变成 `.../chat/completions/chat/completions`，服务商只会回 404。
fn normalize_base_url(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    let stripped = trimmed
        .strip_suffix("/chat/completions")
        .unwrap_or(trimmed);
    stripped.trim_end_matches('/').to_string()
}

fn endpoint(request: &ChatRequest) -> Result<(String, String), String> {
    // 与 TS 版一致：调用方传入的 apiKey/baseUrl 优先。
    // 自定义中转站（custom）只填 baseUrl、不填 key 也必须可用（本地网关常免密），
    // 因此「只要显式给了 baseUrl」就走直连，不再查全局 provider 表。
    let explicit_base = request.base_url.clone().filter(|value| !value.is_empty());
    let explicit_key = request.api_key.clone().filter(|value| !value.is_empty());
    let (base_url, api_key) = match explicit_base {
        Some(base) => (base, explicit_key.unwrap_or_default()),
        None => {
            let provider = models::get_provider(&request.provider)?;
            (
                provider.base_url,
                explicit_key.unwrap_or(provider.api_key),
            )
        }
    };
    Ok((
        format!("{}/chat/completions", normalize_base_url(&base_url)),
        api_key,
    ))
}

fn request_body(request: &ChatRequest, stream: bool) -> Value {
    request_body_with_usage(request, stream, true)
}

fn request_body_with_usage(request: &ChatRequest, stream: bool, include_usage: bool) -> Value {
    let mut body = json!({
        "model": request.model,
        "messages": request.messages,
        "temperature": request.temperature,
        "top_p": round2(request.sampling.top_p),
        "max_tokens": request.max_tokens,
        "frequency_penalty": request.sampling.frequency_penalty,
        "presence_penalty": request.sampling.presence_penalty,
        "stream": stream
    });
    // 思考档位：仅 DeepSeek 系带 reasoning_effort（none=关，默认）；非法值归一 none。
    if request.model.to_lowercase().contains("deepseek") {
        let effort = match request.reasoning_effort.as_deref() {
            Some(e @ ("low" | "high" | "max")) => e,
            _ => "none",
        };
        body["reasoning_effort"] = json!(effort);
    }
    if stream && include_usage {
        // Token 只认 API usage：流式必须显式请求商家回传 usage。
        body["stream_options"] = json!({ "include_usage": true });
    }
    body
}

fn client() -> Result<Client, String> {
    Client::builder()
        // A4：连接阶段单独限时——地址填错/被墙时 10 秒内报错，
        // 不再等满 300 秒总超时才告诉用户连不上。
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|error| error.to_string())
}

/// A4：429 / 5xx 是可重试的临时故障（限流、网关抖动），其余状态码重试无意义。
fn is_retryable_status(status: u16) -> bool {
    status == 429 || (500..=599).contains(&status)
}

/// A4：指数退避 0.5s → 1s → 2s（上限 8s）；商家给了 Retry-After 就听商家的（上限 10s，
/// 防商家回一个离谱值把界面挂死）。
fn retry_delay(attempt: u32, retry_after_secs: Option<u64>) -> Duration {
    if let Some(secs) = retry_after_secs {
        return Duration::from_secs(secs.min(10));
    }
    let millis = 500u64.saturating_mul(1u64 << attempt.min(4)).min(8_000);
    Duration::from_millis(millis)
}

const MAX_SEND_ATTEMPTS: u32 = 3;

fn retry_after_secs(response: &reqwest::Response) -> Option<u64> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
}

/// A1：增量 UTF-8 解码器。SSE 的网络分片可以在任意字节处切开，
/// 一个汉字/emoji 的多字节序列经常被劈成两半；旧实现对每片单独
/// from_utf8_lossy，劈开的字符会变成 � 且永远拼不回来。
/// 这里把未凑齐的尾巴留在字节缓冲里，等下一片到了再一起解。
#[derive(Default)]
struct Utf8StreamDecoder {
    pending: Vec<u8>,
}

impl Utf8StreamDecoder {
    fn push(&mut self, chunk: &[u8]) -> String {
        self.pending.extend_from_slice(chunk);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(text) => {
                    out.push_str(text);
                    self.pending.clear();
                    break;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    if valid > 0 {
                        // valid_up_to 保证这段是合法 UTF-8
                        out.push_str(unsafe { std::str::from_utf8_unchecked(&self.pending[..valid]) });
                    }
                    match error.error_len() {
                        // 真正的非法字节：输出替换符并跳过，继续解后面的
                        Some(len) => {
                            out.push('\u{fffd}');
                            self.pending.drain(..valid + len);
                        }
                        // 只是尾巴没凑齐：留着等下一片
                        None => {
                            self.pending.drain(..valid);
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    /// 流结束时把残留尾巴冲出来（截断的多字节序列按替换符处理，不丢整行）。
    fn finish(&mut self) -> String {
        let rest = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        rest
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    /// 缓存命中（只进占用明细，不进气泡主数）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
}

fn parse_usage(value: &Value) -> Option<TokenUsage> {
    let usage = value.get("usage")?;
    let prompt = usage
        .get("prompt_tokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion = usage
        .get("completion_tokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(prompt + completion);
    if prompt == 0 && completion == 0 && total == 0 {
        return None;
    }
    let cached = usage
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .or_else(|| usage.get("prompt_cache_hit_tokens"))
        .or_else(|| usage.get("cached_tokens"))
        .and_then(Value::as_u64);
    Some(TokenUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: total,
        cached_tokens: cached,
    })
}

/// 一个模型流增量：正文 或 思考过程。
/// 豆包/火山方舟、DeepSeek-R1 等思考模型会先吐 `reasoning_content`（工作痕迹），
/// 正文才走 `content`；两者必须分开透传，否则思考过程会被拼进正文或整段丢弃。
#[derive(Debug, Clone, PartialEq)]
pub enum ModelDelta {
    Content(String),
    Reasoning(String),
}

/// 解析一行 SSE 文本；返回 (正文增量, 思考增量, 是否收到 [DONE], token 用量)。
/// 商家之间格式有差异：有的带 `data:` 前缀，有的在末尾补 `\r`，一律容忍。
fn parse_sse_line(line: &str) -> (Option<String>, Option<String>, bool, Option<TokenUsage>) {
    let Some(data) = line.trim().strip_prefix("data:") else {
        return (None, None, false, None);
    };
    let data = data.trim();
    if data.is_empty() {
        return (None, None, false, None);
    }
    if data == "[DONE]" {
        return (None, None, true, None);
    }
    let Ok(parsed) = serde_json::from_str::<Value>(data) else {
        return (None, None, false, None);
    };
    let usage = parse_usage(&parsed);
    let delta = parsed
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("delta"));
    let content = delta
        .and_then(|delta| delta.get("content"))
        .and_then(Value::as_str)
        .filter(|delta| !delta.is_empty())
        .map(|delta| delta.to_string());
    // 思考过程：豆包/火山方舟用 reasoning_content，个别商家用 reasoning
    let reasoning = delta
        .and_then(|delta| {
            delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
        })
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(|text| text.to_string());
    (content, reasoning, false, usage)
}

/// 流式调用：每解析出一个增量就通过 tx 推送（正文与思考过程分开），
/// 返回完整正文与 token 用量。
/// 用量只认服务商回传的 usage；没有回传就是没有，前端不估算冒充。
pub async fn chat_stream(
    request: &ChatRequest,
    tx: UnboundedSender<ModelDelta>,
) -> Result<(String, Option<TokenUsage>), String> {
    let (url, api_key) = endpoint(request)?;
    // 本地中转站（custom）常免密，只填 baseUrl 不填 key；此时不发 Authorization，
    // 避免个别严格网关对 "Bearer " 空头直接拒绝。这里与 provider_models/probe 保持一致。
    let send_once = |include_usage: bool| {
        let mut builder = client()
            .expect("client")
            .post(url.clone())
            .header("Content-Type", "application/json");
        if !api_key.is_empty() {
            builder = builder.header("Authorization", format!("Bearer {}", api_key));
        }
        builder.json(&request_body_with_usage(request, true, include_usage)).send()
    };
    // A4：首包到达前的 429/5xx/连接失败自动退避重试（此时还没吐任何增量，
    // 重发不会让用户看到重复内容）；流一旦开始就不再重试。
    let mut include_usage = true;
    let mut attempt = 0u32;
    let response = loop {
        attempt += 1;
        let sent = send_once(include_usage).await;
        let resp = match sent {
            Ok(resp) => resp,
            Err(error) => {
                if attempt < MAX_SEND_ATTEMPTS && (error.is_connect() || error.is_timeout()) {
                    tokio::time::sleep(retry_delay(attempt - 1, None)).await;
                    continue;
                }
                return Err(format!("API 调用失败: {}", error));
            }
        };
        if resp.status().as_u16() == 400 && include_usage {
            // 个别商家不支持 stream_options 直接 400：去掉后重试一次（用量缺失也不估算）。
            let text = resp.text().await.unwrap_or_default();
            if text.contains("stream_options") || text.contains("include_usage") {
                include_usage = false;
                continue;
            }
            return Err(format!("API 调用失败: 400 {}", text));
        }
        if is_retryable_status(resp.status().as_u16()) && attempt < MAX_SEND_ATTEMPTS {
            let delay = retry_delay(attempt - 1, retry_after_secs(&resp));
            tokio::time::sleep(delay).await;
            continue;
        }
        break resp;
    };
    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        return Err(format!("API 调用失败: {} {}", status, text));
    }

    let mut stream = response.bytes_stream();
    let mut decoder = Utf8StreamDecoder::default();
    let mut buffer = String::new();
    let mut full_content = String::new();
    let mut usage: Option<TokenUsage> = None;
    let mut done = false;

    while !done {
        let item = match stream.next().await {
            Some(item) => item.map_err(|error| format!("流式读取失败: {}", error))?,
            None => break,
        };
        // A1：字节缓冲增量解码，多字节字符被分片劈开也不会变 �
        buffer.push_str(&decoder.push(&item));

        while let Some(index) = buffer.find('\n') {
            let line: String = buffer[..index].to_string();
            buffer.drain(..=index);
            let (delta, reasoning, finished, line_usage) = parse_sse_line(&line);
            if let Some(line_usage) = line_usage {
                usage = Some(line_usage);
            }
            if finished {
                done = true;
                break;
            }
            if let Some(reasoning) = reasoning {
                let _ = tx.send(ModelDelta::Reasoning(reasoning));
            }
            if let Some(delta) = delta {
                full_content.push_str(&delta);
                let _ = tx.send(ModelDelta::Content(delta));
            }
        }
    }

    // 审计修复：流的最后一行常常没有结尾换行（有的商家连 [DONE] 都不带 \n），
    // 原实现直接丢掉残留 buffer，最后一段正文会整段丢失。
    buffer.push_str(&decoder.finish());
    if !done && !buffer.trim().is_empty() {
        let (delta, reasoning, _, line_usage) = parse_sse_line(&buffer);
        if let Some(line_usage) = line_usage {
            usage = Some(line_usage);
        }
        if let Some(reasoning) = reasoning {
            let _ = tx.send(ModelDelta::Reasoning(reasoning));
        }
        if let Some(delta) = delta {
            full_content.push_str(&delta);
            let _ = tx.send(ModelDelta::Content(delta));
        }
    }

    // 2.2.13：模型返回空正文不再静默替换为随机兜底——直接报错让前端提示
    // 「可能触发内容审核 / 额度不足」，用户能知道发生了什么并重试。
    if full_content.is_empty() {
        return Err("模型返回为空（可能触发内容审核、额度不足，或该模型不支持当前接口）".to_string());
    }
    Ok((full_content, usage))
}

/// 非流式调用：失败/空正文一律返回 Err（不再用随机兜底回复掩盖故障）。
pub async fn chat(request: &ChatRequest) -> Result<String, String> {
    let (url, api_key) = endpoint(request)?;
    // A4：与流式一致，429/5xx/连接失败退避重试，最多 3 次尝试。
    let mut attempt = 0u32;
    let response = loop {
        attempt += 1;
        let mut builder = client()?
            .post(url.clone())
            .header("Content-Type", "application/json");
        if !api_key.is_empty() {
            builder = builder.header("Authorization", format!("Bearer {}", api_key));
        }
        match builder.json(&request_body(request, false)).send().await {
            Ok(resp) => {
                if is_retryable_status(resp.status().as_u16()) && attempt < MAX_SEND_ATTEMPTS {
                    let delay = retry_delay(attempt - 1, retry_after_secs(&resp));
                    tokio::time::sleep(delay).await;
                    continue;
                }
                break resp;
            }
            Err(error) => {
                if attempt < MAX_SEND_ATTEMPTS && (error.is_connect() || error.is_timeout()) {
                    tokio::time::sleep(retry_delay(attempt - 1, None)).await;
                    continue;
                }
                return Err(format!("API 调用失败: {}", error));
            }
        }
    };

    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        return Err(format!("API 调用失败: {} {}", status, text));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|error| format!("响应解析失败: {}", error))?;
    let content = body
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if content.is_empty() {
        return Err("模型返回为空（可能触发内容审核、额度不足，或该模型不支持当前接口）".to_string());
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::sampling::SamplingParams;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn sse_stream_parses_deltas_and_done() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 8192];
            let _ = socket.read(&mut request).await.unwrap();
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"你\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"好\"}}]}\n\ndata: [DONE]\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ModelDelta>();
        let request = ChatRequest {
            messages: vec![json!({ "role": "user", "content": "hi" })],
            provider: "custom".to_string(),
            model: "mock".to_string(),
            temperature: 0.7,
            max_tokens: 64,
            api_key: Some("test".to_string()),
            base_url: Some(format!("http://{}", address)),
            sampling: SamplingParams {
                temperature: 0.7,
                top_p: 0.9,
                frequency_penalty: 0.0,
                presence_penalty: 0.0,
            },
            reasoning_effort: None,
        };
        let (full, _usage) = chat_stream(&request, tx).await.unwrap();
        let mut deltas = Vec::new();
        while let Ok(delta) = rx.try_recv() {
            deltas.push(delta);
        }
        assert_eq!(
            deltas,
            vec![ModelDelta::Content("你".into()), ModelDelta::Content("好".into())]
        );
        assert_eq!(full, "你好");
    }

    #[test]
    fn base_url_tolerates_full_endpoint() {
        assert_eq!(normalize_base_url("https://a.com/v1"), "https://a.com/v1");
        assert_eq!(normalize_base_url("https://a.com/v1/"), "https://a.com/v1");
        assert_eq!(
            normalize_base_url("https://a.com/v1/chat/completions"),
            "https://a.com/v1"
        );
        assert_eq!(
            normalize_base_url(" https://a.com/v1/chat/completions/ "),
            "https://a.com/v1"
        );
    }

    #[test]
    fn sse_line_parser_tolerates_crlf_and_plain_text() {
        let (delta, reasoning, done, usage) =
            parse_sse_line("data: {\"choices\":[{\"delta\":{\"content\":\"末\"}}]}\r");
        assert_eq!(delta.as_deref(), Some("末"));
        assert!(reasoning.is_none());
        assert!(!done);
        assert!(usage.is_none());

        let (delta, _, done, _) = parse_sse_line("data: [DONE]\r");
        assert!(delta.is_none());
        assert!(done);

        assert_eq!(parse_sse_line(": keep-alive").0, None);
        assert_eq!(parse_sse_line("data: not-json").0, None);
    }

    /// 豆包等思考模型的 reasoning_content 是「工作痕迹」，必须与正文分开透传，
    /// 不能拼进正文（原先被整段丢弃，思考过程在前台完全看不到）。
    #[test]
    fn sse_line_parser_keeps_reasoning_separate_from_content() {
        let (content, reasoning, done, _) = parse_sse_line(
            r#"data: {"choices":[{"delta":{"reasoning_content":"想一想…","content":"你好"}}]}"#,
        );
        assert_eq!(content.as_deref(), Some("你好"));
        assert_eq!(reasoning.as_deref(), Some("想一想…"));
        assert!(!done);

        // 只有思考、正文为空的片段也要能识别
        let (content, reasoning, _, _) =
            parse_sse_line(r#"data: {"choices":[{"delta":{"reasoning_content":"继续想"}}]}"#);
        assert!(content.is_none());
        assert_eq!(reasoning.as_deref(), Some("继续想"));

        // 个别商家用 reasoning 字段名
        let (_, reasoning, _, _) =
            parse_sse_line(r#"data: {"choices":[{"delta":{"reasoning":"另一种叫法"}}]}"#);
        assert_eq!(reasoning.as_deref(), Some("另一种叫法"));
    }

    #[test]
    fn sse_line_parser_reads_usage_chunk() {
        let (delta, _, done, usage) = parse_sse_line(
            r#"data: {"choices":[],"usage":{"prompt_tokens":120,"completion_tokens":30,"total_tokens":150}}"#,
        );
        assert!(delta.is_none());
        assert!(!done);
        let usage = usage.unwrap();
        assert_eq!(usage.prompt_tokens, 120);
        assert_eq!(usage.completion_tokens, 30);
        assert_eq!(usage.total_tokens, 150);
    }

    /// 审计回归：最后一行没有结尾换行时，残留 buffer 必须补解析，
    /// 否则末段正文（有时整条回复）会丢。
    #[tokio::test]
    async fn sse_stream_flushes_trailing_line_without_newline() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 8192];
            let _ = socket.read(&mut request).await.unwrap();
            // 结尾故意不带 \n，也没有 [DONE]
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"前半\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"后半\"}}]}";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ModelDelta>();
        let request = ChatRequest {
            messages: vec![json!({ "role": "user", "content": "hi" })],
            provider: "custom".to_string(),
            model: "mock".to_string(),
            temperature: 0.7,
            max_tokens: 64,
            api_key: Some("test".to_string()),
            base_url: Some(format!("http://{}", address)),
            sampling: SamplingParams {
                temperature: 0.7,
                top_p: 0.9,
                frequency_penalty: 0.0,
                presence_penalty: 0.0,
            },
            reasoning_effort: None,
        };
        let (full, _usage) = chat_stream(&request, tx).await.unwrap();
        let mut deltas = Vec::new();
        while let Ok(delta) = rx.try_recv() {
            deltas.push(delta);
        }
        assert_eq!(
            deltas,
            vec![ModelDelta::Content("前半".into()), ModelDelta::Content("后半".into())]
        );
        assert_eq!(full, "前半后半");
    }

    #[test]
    fn reasoning_effort_only_for_deepseek_default_none() {
        let mut req = ChatRequest {
            messages: vec![], provider: "deepseek".into(), model: "deepseek-chat".into(),
            temperature: 0.7, max_tokens: 64, api_key: None, base_url: None,
            sampling: SamplingParams { temperature: 0.7, top_p: 0.9, frequency_penalty: 0.0, presence_penalty: 0.0 },
            reasoning_effort: None,
        };
        assert_eq!(request_body(&req, true)["reasoning_effort"], "none");
        req.reasoning_effort = Some("max".into());
        assert_eq!(request_body(&req, true)["reasoning_effort"], "max");
        req.reasoning_effort = Some("bogus".into());
        assert_eq!(request_body(&req, true)["reasoning_effort"], "none");
        req.model = "gpt-4o".into(); req.reasoning_effort = Some("max".into());
        assert!(request_body(&req, true).get("reasoning_effort").is_none());
    }

    /// A1 回归：任意字节边界切开多字节字符，拼回来必须与原文一字不差、无 �。
    #[test]
    fn utf8_decoder_survives_every_split_point() {
        let text = "絮语你好🌸世界——café";
        let bytes = text.as_bytes();
        for split in 0..=bytes.len() {
            let mut decoder = Utf8StreamDecoder::default();
            let mut out = decoder.push(&bytes[..split]);
            out.push_str(&decoder.push(&bytes[split..]));
            out.push_str(&decoder.finish());
            assert_eq!(out, text, "split at {split}");
        }
        // 逐字节喂
        let mut decoder = Utf8StreamDecoder::default();
        let mut out = String::new();
        for byte in bytes {
            out.push_str(&decoder.push(&[*byte]));
        }
        out.push_str(&decoder.finish());
        assert_eq!(out, text);
        // 真正的非法字节只替换它自己，后面的正常文本不受影响
        let mut decoder = Utf8StreamDecoder::default();
        let out = decoder.push(&[0xff, b'a', 0xe4, 0xbd, b'b']);
        assert_eq!(out, "\u{fffd}a\u{fffd}b");
    }

    fn test_request(address: std::net::SocketAddr) -> ChatRequest {
        ChatRequest {
            messages: vec![json!({ "role": "user", "content": "hi" })],
            provider: "custom".to_string(),
            model: "mock".to_string(),
            temperature: 0.7,
            max_tokens: 64,
            api_key: Some("test".to_string()),
            base_url: Some(format!("http://{}", address)),
            sampling: SamplingParams {
                temperature: 0.7,
                top_p: 0.9,
                frequency_penalty: 0.0,
                presence_penalty: 0.0,
            },
            reasoning_effort: None,
        }
    }

    /// A1 回归（真网络分片）：服务端逐字节写 SSE，中文增量不能出现 �。
    #[tokio::test]
    async fn sse_stream_survives_one_byte_network_chunks() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 8192];
            let _ = socket.read(&mut request).await.unwrap();
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"絮语🌸\"}}]}\n\ndata: [DONE]\n\n";
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            for byte in body.as_bytes() {
                socket.write_all(&[*byte]).await.unwrap();
                socket.flush().await.unwrap();
            }
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ModelDelta>();
        let (full, _usage) = chat_stream(&test_request(address), tx).await.unwrap();
        assert_eq!(full, "絮语🌸");
        assert!(!full.contains('\u{fffd}'));
        let mut deltas = Vec::new();
        while let Ok(delta) = rx.try_recv() {
            deltas.push(delta);
        }
        assert_eq!(deltas, vec![ModelDelta::Content("絮语🌸".into())]);
    }

    /// A4 回归：429（带 Retry-After: 0）后自动重试并成功；500 连错两次第三次成功。
    #[tokio::test]
    async fn stream_retries_on_429_and_5xx() {
        for (fail_status, fail_times) in [(429u16, 1usize), (503, 2)] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move {
                for round in 0..=fail_times {
                    let Ok((mut socket, _)) = listener.accept().await else { return };
                    let mut request = vec![0u8; 8192];
                    let _ = socket.read(&mut request).await;
                    if round < fail_times {
                        let resp = format!(
                            "HTTP/1.1 {} Error\r\nRetry-After: 0\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{{}}",
                            fail_status
                        );
                        let _ = socket.write_all(resp.as_bytes()).await;
                    } else {
                        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"好\"}}]}\n\ndata: [DONE]\n\n";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = socket.write_all(resp.as_bytes()).await;
                    }
                }
            });
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<ModelDelta>();
            let (full, _usage) = chat_stream(&test_request(address), tx).await.unwrap();
            assert_eq!(full, "好", "status {fail_status}");
        }
        // 退避曲线与 Retry-After 上限
        assert_eq!(retry_delay(0, None), Duration::from_millis(500));
        assert_eq!(retry_delay(1, None), Duration::from_millis(1000));
        assert_eq!(retry_delay(9, None), Duration::from_millis(8000));
        assert_eq!(retry_delay(0, Some(3)), Duration::from_secs(3));
        assert_eq!(retry_delay(0, Some(999)), Duration::from_secs(10));
        assert!(is_retryable_status(429) && is_retryable_status(500) && is_retryable_status(599));
        assert!(!is_retryable_status(400) && !is_retryable_status(401) && !is_retryable_status(404));
    }
}
