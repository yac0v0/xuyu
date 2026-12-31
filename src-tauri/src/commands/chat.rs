// chat:send / chat:history / chat:export + ping
// 流式推送事件名保持原始通道名 "chat:chunk"。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Window};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::{mpsc, Notify};

use crate::engine::chat_engine::{ChatEngine, SendParams, StreamEvent};
use crate::engine::humanizer::Rng;
use crate::engine::splitter;
use crate::store::json_store;
use crate::store::sticker_store;

fn message_id() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut rng = Rng::new();
    let alphabet = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let suffix: String = (0..6)
        .map(|_| {
            let index = (rng.next_f64() * alphabet.len() as f64) as usize;
            alphabet[index.min(alphabet.len() - 1)] as char
        })
        .collect();
    format!("msg_{}_{}", millis, suffix)
}

#[tauri::command]
pub async fn ping() -> String {
    "pong".to_string()
}

/// {characterId} 读取；{characterId, messages} 写入。
#[tauri::command]
pub async fn chat_history(params: Value) -> Result<Value, String> {
    let character_id = params
        .get("characterId")
        .and_then(Value::as_str)
        .unwrap_or("default");
    match params.get("messages") {
        Some(messages) => {
            // 审计修复：messages 不是数组时原先按空数组落盘，一次参数写错就把整段历史清空。
            let values: Vec<Value> = messages
                .as_array()
                .cloned()
                .ok_or_else(|| "messages 必须是数组".to_string())?;
            json_store::save_history(character_id, &values)?;
            Ok(json!(true))
        }
        None => Ok(Value::Array(json_store::load_history(character_id))),
    }
}

/// 打字节奏三档（设置「打字速度」，前端以 typingPace 传入）：
/// standard=拟人节奏 100–300ms/段（默认），fast=30–80ms/段，instant=不等待整段直出。
/// 未知值一律按 standard 处理：前端传参出错时不改变默认手感。
fn pace_delay_range(pace: &str) -> Option<(u64, u64)> {
    match pace {
        "instant" => None,
        "fast" => Some((30, 80)),
        _ => Some((100, 300)),
    }
}

/// 把引擎发来的 StreamEvent 按真人打字节奏投递给前端。
///
/// 关键顺序约束（P0 修复）：`is_last` 事件必须是 emitted 序列的最后一个。
/// 收到它之前要先冲刷 buffer 残留，否则残留会以 `is_last=false` 落在 END 之后，
/// 前端会把消息状态从 `sent` 回退成 `sending`，且 replace 模式下内容重复一遍。
///
/// `delay_range=None` 供即时模式与回归测试关闭打字节奏，逻辑与生产完全一致。
async fn deliver_stream<F>(
    mut rx: mpsc::UnboundedReceiver<StreamEvent>,
    emit_id: String,
    mut emit: F,
    delay_range: Option<(u64, u64)>,
) where
    F: FnMut(StreamEvent),
{
    let mut buffer = String::new();
    let mut index = 0usize;
    let mut rng = Rng::new();

    while let Some(event) = rx.recv().await {
        // 思考过程增量 / 首字信号直接透传：不进正文缓冲、不套打字节奏（模型思考不是打字）
        if event.reasoning.is_some() || event.first_token.is_some() {
            emit(event);
            continue;
        }
        if event.is_last {
            // 先冲刷残留正文，再投递 END —— END 永远最后
            if !buffer.is_empty() {
                let chunk = StreamEvent {
                    chunk_id: emit_id.clone(),
                    content: std::mem::take(&mut buffer),
                    index,
                    total: 1,
                    is_last: false,
                    replace: None,
                    usage: None,
                    reasoning: None,
                    first_token: None,
                };
                emit(chunk);
            }
            emit(event);
            break;
        }

        buffer.push_str(&event.content);
        loop {
            let point = splitter::find_split_point(&buffer);
            if point == 0 {
                break;
            }
            let part: String = buffer.chars().take(point).collect();
            let byte_end = buffer
                .char_indices()
                .nth(point - 1)
                .map(|(offset, ch)| offset + ch.len_utf8())
                .unwrap_or(buffer.len());
            buffer = buffer[byte_end..].to_string();
            let chunk = StreamEvent {
                chunk_id: emit_id.clone(),
                content: part,
                index,
                total: 1,
                is_last: false,
                replace: None,
                usage: None,
                reasoning: None,
                first_token: None,
            };
            index += 1;
            emit(chunk);
            if let Some((lo, hi)) = delay_range {
                let delay = lo as f64 + rng.next_f64() * (hi.saturating_sub(lo)) as f64;
                tokio::time::sleep(Duration::from_millis(delay as u64)).await;
            }
        }
    }
}

/// 进程级单例引擎。
/// 审计修复：原先每次 chat_send 都 `ChatEngine::default()`，`recent_replies`（跨轮防复读）
/// 与记忆/情感的内存索引都是全新的，导致「上一轮说过什么」永远为空，质检的重复检测形同虚设，
/// 每条消息还要把所有 JSON 重新读一遍。
static ENGINE: OnceLock<ChatEngine> = OnceLock::new();

fn shared_engine() -> &'static ChatEngine {
    ENGINE.get_or_init(ChatEngine::default)
}

/// A5：per-friend 并发锁——同一个朋友同时只跑一轮生成（记忆/情感/历史
/// 都是按朋友隔离的状态，并发两轮会互相踩）；不同朋友互不阻塞。
static FRIEND_LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();

fn friend_lock(character_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let map = FRIEND_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(character_id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// A5：停止生成——每个朋友当前一轮的取消令牌。chat_stop 置位+唤醒，
/// chat_send 的 select 立刻丢弃引擎 future（HTTP 流随之断开，不再烧 token）。
struct CancelToken {
    stopped: AtomicBool,
    notify: Notify,
}

static CANCEL_TOKENS: OnceLock<Mutex<HashMap<String, Arc<CancelToken>>>> = OnceLock::new();

fn register_cancel(character_id: &str) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken {
        stopped: AtomicBool::new(false),
        notify: Notify::new(),
    });
    let map = CANCEL_TOKENS.get_or_init(|| Mutex::new(HashMap::new()));
    map.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(character_id.to_string(), token.clone());
    token
}

fn unregister_cancel(character_id: &str, token: &Arc<CancelToken>) {
    let map = CANCEL_TOKENS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    if guard
        .get(character_id)
        .map(|current| Arc::ptr_eq(current, token))
        .unwrap_or(false)
    {
        guard.remove(character_id);
    }
}

/// 停止某个朋友正在进行的生成。没有进行中的生成时返回 false，不报错。
#[tauri::command]
pub async fn chat_stop(params: Value) -> Result<Value, String> {
    let character_id = params
        .get("characterId")
        .and_then(Value::as_str)
        .unwrap_or("default");
    let map = CANCEL_TOKENS.get_or_init(|| Mutex::new(HashMap::new()));
    let token = map
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(character_id)
        .cloned();
    match token {
        Some(token) => {
            token.stopped.store(true, Ordering::SeqCst);
            token.notify.notify_waiters();
            Ok(json!({ "stopped": true }))
        }
        None => Ok(json!({ "stopped": false })),
    }
}

#[tauri::command]
pub async fn chat_send(window: Window, params: Value) -> Result<Value, String> {
    let id = message_id();
    let engine = shared_engine();
    let send_params = SendParams::from_value(&params, id.clone())?;
    let (tx, rx) = mpsc::unbounded_channel::<StreamEvent>();
    let emit_window = window.clone();
    let emit_id = id.clone();

    // 打字速度三档由前端设置传入（typingPace），缺省保持拟人节奏
    let delay_range = pace_delay_range(
        params
            .get("typingPace")
            .and_then(Value::as_str)
            .unwrap_or("standard"),
    );

    // A5：同朋友串行（排队等上一轮结束），不同朋友并行。
    let character_id = params
        .get("characterId")
        .and_then(Value::as_str)
        .unwrap_or("default")
        .to_string();
    let lock = friend_lock(&character_id);
    let _guard = lock.lock().await;
    let cancel = register_cancel(&character_id);

    let engine_future = engine.send_stream(send_params, tx);
    let deliver_future = deliver_stream(
        rx,
        emit_id,
        move |chunk| {
            let _ = emit_window.emit("chat:chunk", &chunk);
        },
        delay_range,
    );

    // A5：停止生成——取消时丢弃引擎+投递 future（HTTP 流断开），
    // 补发 END 让前端把已流出的部分落定为 sent，不留 sending 僵尸态。
    let run = async { tokio::join!(engine_future, deliver_future) };
    // 轮询取消标志（50ms）：比 Notify 的唤醒时序更不容易丢信号，
    // 停止按钮的体感延迟可忽略。
    let wait_cancel = async {
        while !cancel.stopped.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let outcome = tokio::select! {
        biased;
        _ = wait_cancel => None,
        joined = run => Some(joined),
    };
    unregister_cancel(&character_id, &cancel);
    let (result, ()) = match outcome {
        Some(joined) => joined,
        None => {
            let end = StreamEvent {
                chunk_id: id.clone(),
                content: String::new(),
                index: 0,
                total: 1,
                is_last: true,
                replace: None,
                usage: None,
                reasoning: None,
                first_token: None,
            };
            let _ = window.emit("chat:chunk", &end);
            return Ok(json!({
                "id": id,
                "content": "",
                "chunks": [],
                "stopped": true,
                "model": params.get("model").and_then(Value::as_str).unwrap_or("")
            }));
        }
    };
    let content = result?;

    // 1.5.0 表情包：回复完成后按情绪/场景词打分挑一张贴纸跟发（总开关+频率三档控制，
    // 纯文本检索、随机去重、无命中就不发）。独立 emoji 事件，复用前端既有处理分支。
    if let Some(sticker) = sticker_store::pick_for_text(&content, &mut Rng::new()) {
        sticker_store::touch_usage(&sticker.id);
        let payload = serde_json::json!({
            "chunkId": format!("emoji_{}_{}", id, sticker.id),
            "emoji": true,
            "emojiId": sticker.id,
            "emojiName": sticker.name,
            "emojiFilePath": sticker_store::data_url_of(&sticker.id).unwrap_or_default(),
            "characterId": params.get("characterId").and_then(Value::as_str).unwrap_or("default"),
            "content": "",
            "index": 0,
            "total": 1,
            "isLast": true
        });
        let _ = window.emit("chat:chunk", &payload);
    }

    Ok(json!({
        "id": id,
        "content": content,
        "chunks": [content],
        "model": params.get("model").and_then(Value::as_str).unwrap_or("")
    }))
}

/// 导出时只保留真正的文本消息，跳过碰一碰 / 表情 / 红包这些本地事件占位。
/// 旧版只过滤 pat，导致 "[emoji:xxx]"、"我: [表情包]" 这类占位正文一起被导出。
fn is_exportable_text(message: &Value) -> bool {
    !matches!(
        message.get("type").and_then(Value::as_str).unwrap_or("text"),
        "pat" | "emoji" | "red_packet"
    )
}

#[tauri::command]
pub async fn chat_export(app: AppHandle, params: Value) -> Result<String, String> {
    let character_id = params
        .get("characterId")
        .and_then(Value::as_str)
        .unwrap_or("default");
    let format = params
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("txt");
    let ext = if format == "json" { "json" } else { "txt" };
    let messages = json_store::load_history(character_id);

    let content = if format == "json" {
        serde_json::to_string_pretty(&messages).map_err(|error| error.to_string())?
    } else {
        messages
            .iter()
            .filter(|message| is_exportable_text(message))
            .map(|message| {
                let role = if message.get("role").and_then(Value::as_str) == Some("user") {
                    "我"
                } else {
                    "AI"
                };
                let text = message.get("content").and_then(Value::as_str).unwrap_or("");
                format!("{}: {}", role, text)
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };

    let (sender, receiver) =
        tokio::sync::oneshot::channel::<Option<tauri_plugin_dialog::FilePath>>();
    app.dialog()
        .file()
        .set_title("导出聊天记录")
        .set_file_name(format!("聊天记录_{}.{}", character_id, ext))
        .add_filter("聊天记录", &[ext])
        .save_file(move |chosen| {
            let _ = sender.send(chosen);
        });

    let chosen = receiver
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "已取消导出".to_string())?;
    let path = chosen
        .into_path()
        .map_err(|error| format!("导出路径无效: {}", error))?;
    tokio::fs::write(&path, content)
        .await
        .map_err(|error| format!("导出失败: {}", error))?;
    Ok(path.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn ev(content: &str, is_last: bool, replace: Option<bool>) -> StreamEvent {
        StreamEvent {
            chunk_id: "e2e".to_string(),
            content: content.to_string(),
            index: 0,
            total: 1,
            is_last,
            replace,
            usage: None,
            reasoning: None,
            first_token: None,
        }
    }

    fn ev_reasoning(text: &str) -> StreamEvent {
        StreamEvent {
            chunk_id: "e2e".to_string(),
            content: String::new(),
            index: 0,
            total: 1,
            is_last: false,
            replace: None,
            usage: None,
            reasoning: Some(text.to_string()),
            first_token: None,
        }
    }

    fn ev_first_token() -> StreamEvent {
        StreamEvent {
            chunk_id: "e2e".to_string(),
            content: String::new(),
            index: 0,
            total: 1,
            is_last: false,
            replace: None,
            usage: None,
            reasoning: None,
            first_token: Some(true),
        }
    }

    async fn run(events: Vec<StreamEvent>) -> Vec<StreamEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        for event in events {
            let _ = tx.send(event);
        }
        drop(tx);
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = captured.clone();
        deliver_stream(
            rx,
            "e2e".to_string(),
            move |chunk| {
                sink.lock().unwrap().push(chunk);
            },
            None,
        )
        .await;
        let result = captured.lock().unwrap().clone();
        result
    }

    /// 复刻前端 handleChunk 的合并逻辑：replace 覆盖全文，否则追加；
    /// isLast=true 时状态 sent，否则 sending。
    fn frontend_state(out: &[StreamEvent]) -> (String, bool) {
        let mut content = String::new();
        let mut sent = false;
        for event in out {
            if event.replace.unwrap_or(false) {
                content = event.content.clone();
                sent = event.is_last;
            } else {
                content.push_str(&event.content);
                if event.is_last {
                    sent = true;
                }
            }
        }
        (content, sent)
    }

    #[tokio::test]
    async fn end_event_is_always_last_and_residual_flushed_first() {
        let full = "你好呀，今天怎么样？";
        let mut events: Vec<StreamEvent> = full
            .chars()
            .map(|c| ev(&c.to_string(), false, None))
            .collect();
        events.push(ev("", true, Some(false)));

        let out = run(events).await;
        assert_eq!(out.last().unwrap().is_last, true, "END 必须是最后一个事件");
        assert!(
            !out[..out.len() - 1].iter().any(|event| event.is_last),
            "END 之前不得出现 is_last=true"
        );
        let (content, sent) = frontend_state(&out);
        assert_eq!(content, full, "正文不得丢失或重复");
        assert!(sent, "最终状态必须是 sent，不得卡在 sending");
    }

    #[tokio::test]
    async fn replace_end_does_not_duplicate_residual() {
        let full = "你好呀，今天怎么样？";
        let mut events: Vec<StreamEvent> = full
            .chars()
            .map(|c| ev(&c.to_string(), false, None))
            .collect();
        events.push(ev(full, true, Some(true)));

        let out = run(events).await;
        let last = out.last().unwrap();
        assert_eq!(last.is_last, true);
        assert_eq!(last.replace, Some(true));
        let (content, sent) = frontend_state(&out);
        assert_eq!(content, full, "replace 后不得被残留二次追加");
        assert!(sent);
    }

    #[tokio::test]
    async fn template_multipart_preserves_order() {
        let events = vec![
            ev("A。", false, None),
            ev("B。", false, None),
            ev("C。", true, Some(false)),
        ];

        let out = run(events).await;
        let rendered: String = out.iter().map(|event| event.content.as_str()).collect();
        assert_eq!(rendered, "A。B。C。", "分片顺序不得倒置为 C。A。B。");
        assert_eq!(out.last().unwrap().is_last, true);
    }

    /// 思考过程（豆包 reasoning_content）直接透传：不进正文缓冲、不改正文，
    /// 且 END 仍然最后。
    #[tokio::test]
    async fn reasoning_passthrough_does_not_touch_content() {
        let events = vec![
            ev_reasoning("想一想"),
            ev("你", false, None),
            ev_reasoning("再想想"),
            ev("好", false, None),
            ev("", true, Some(false)),
        ];

        let out = run(events).await;
        let reasoning: String = out
            .iter()
            .filter_map(|event| event.reasoning.as_deref())
            .collect();
        assert_eq!(reasoning, "想一想再想想", "思考过程不得丢失或并入正文");
        let (content, sent) = frontend_state(&out);
        assert_eq!(content, "你好", "正文不得混入思考过程");
        assert!(sent);
        assert_eq!(out.last().unwrap().is_last, true);
    }

    /// 导出只保留文本消息：碰一碰 / 表情 / 红包这些本地事件占位必须被跳过。
    #[test]
    fn export_skips_event_messages() {
        assert!(is_exportable_text(&serde_json::json!({
            "role": "user", "content": "你好"
        })));
        assert!(!is_exportable_text(&serde_json::json!({
            "role": "assistant", "content": "[emoji:1]", "type": "emoji"
        })));
        assert!(!is_exportable_text(&serde_json::json!({
            "role": "user", "content": "", "type": "pat"
        })));
        assert!(!is_exportable_text(&serde_json::json!({
            "role": "assistant", "content": "", "type": "red_packet"
        })));
    }

    /// 2.1.3：首字信号不进正文缓冲、不受打字节奏延迟，且出现在第一个正文分片之前。
    /// 前端靠它在「AI 思考完吐第一个字」的瞬间播提示音。
    #[tokio::test]
    async fn first_token_passthrough_reaches_frontend_before_content() {
        let events = vec![
            ev_reasoning("想一想"),
            ev_first_token(),
            ev("你", false, None),
            ev("好", false, None),
            ev("", true, Some(false)),
        ];

        let out = run(events).await;
        let first_token_pos = out
            .iter()
            .position(|event| event.first_token == Some(true))
            .expect("首字信号必须透传");
        let first_content_pos = out
            .iter()
            .position(|event| !event.content.is_empty())
            .expect("正文必须透传");
        assert!(
            first_token_pos < first_content_pos,
            "首字信号必须先于第一个正文分片到达"
        );
        assert!(out.last().unwrap().is_last, "END 必须是最后一个事件");
        let (content, sent) = frontend_state(&out);
        assert_eq!(content, "你好");
        assert!(sent);
    }

    /// 打字速度三档映射：标准 100–300ms/段、快 30–80ms/段、即时不等待，未知值按标准兜底。
    #[test]
    fn pace_delay_range_maps_three_modes() {
        assert_eq!(pace_delay_range("standard"), Some((100, 300)));
        assert_eq!(pace_delay_range("fast"), Some((30, 80)));
        assert_eq!(pace_delay_range("instant"), None);
        assert_eq!(
            pace_delay_range("whatever"),
            Some((100, 300)),
            "未知档位按 standard 兜底"
        );
    }

    /// 打字节奏分支（delay_range=Some）不得改变投递顺序与完整性。
    /// 用 (0,0) 让 sleep 立即返回，覆盖此前测试全走 None 时触不到的延迟分支。
    #[tokio::test]
    async fn paced_delivery_preserves_order_and_completeness() {
        let events = vec![
            ev("A。", false, None),
            ev("B。", false, None),
            ev("C。", true, Some(false)),
        ];
        let (tx, rx) = mpsc::unbounded_channel();
        for event in events {
            let _ = tx.send(event);
        }
        drop(tx);
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = captured.clone();
        deliver_stream(
            rx,
            "e2e".to_string(),
            move |chunk| {
                sink.lock().unwrap().push(chunk);
            },
            Some((0, 0)),
        )
        .await;
        let out = captured.lock().unwrap().clone();
        let rendered: String = out.iter().map(|event| event.content.as_str()).collect();
        assert_eq!(rendered, "A。B。C。", "分片顺序与内容不得受打字节奏影响");
        assert_eq!(out.last().unwrap().is_last, true);
    }

    /// A5：同一朋友同一把锁、不同朋友不同锁；取消令牌注册/注销/停止语义。
    #[tokio::test]
    async fn per_friend_lock_and_cancel_token() {
        let a1 = friend_lock("friend-a5-a");
        let a2 = friend_lock("friend-a5-a");
        let b = friend_lock("friend-a5-b");
        assert!(Arc::ptr_eq(&a1, &a2), "同一朋友必须同一把锁");
        assert!(!Arc::ptr_eq(&a1, &b), "不同朋友不得共用锁");
        // 持锁期间同朋友第二轮拿不到锁，不同朋友立刻拿到
        let _guard = a1.lock().await;
        assert!(a2.try_lock().is_err());
        assert!(b.try_lock().is_ok());

        // 无进行中生成时停止返回 false 不报错
        let idle = chat_stop(json!({ "characterId": "friend-a5-idle" })).await.unwrap();
        assert_eq!(idle["stopped"], false);
        // 注册后停止置位，注销后旧令牌不影响新一轮
        let token = register_cancel("friend-a5-a");
        assert!(!token.stopped.load(Ordering::SeqCst));
        let stopped = chat_stop(json!({ "characterId": "friend-a5-a" })).await.unwrap();
        assert_eq!(stopped["stopped"], true);
        assert!(token.stopped.load(Ordering::SeqCst));
        unregister_cancel("friend-a5-a", &token);
        let again = chat_stop(json!({ "characterId": "friend-a5-a" })).await.unwrap();
        assert_eq!(again["stopped"], false);
    }
}
