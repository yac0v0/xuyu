//! 絮语共同引擎 core（移植第 1 批 stage，A 分步）。
//!
//! 定位：桌面（ya-chang/xuyu）与手机（ya-chang/xuyumob）共用的纯逻辑层——
//! 记忆（NMAFC 三层 + B 标题卡/标题优先注入/supersede/AI 自述分级）、
//! 上下文组装、上下文占用估算，以及采样/拆条/拟人/意图/质检/情绪识别。
//!
//! 边界（硬规则，合并时不得破坏）：
//! - 本 crate **零存储、零网络、零平台**依赖：不引 rusqlite/reqwest/tauri，
//!   不读文件、不读时钟时区（时间标签由壳层格式化后传入，见 assembly）。
//! - 存储各留适配：手机 = SQLite（现有 db::memory_store::SqliteMemoryStore），
//!   桌面 = JSON 文件（stage 的 xuyu-store-json），都实现 memory::MemoryStore。
//! - 网络（router/providers）与情绪持久化（emotion 的文件落盘）暂不进 core，
//!   第 2 批口径对齐时再议；recognizer（纯识别）已进。
//!
//! 来源：memory/sampling/splitter/humanizer/intent/quality/recognizer 逐字拷自
//! 手机 1.0.31（proactivity/xuyu-1.0.30/repo）crates/xuyu-engine/src/engine/，
//! 仅改模块路径 crate::engine:: → crate::，且 memory::est_tokens 改 pub
//! （组装/占用与记忆预算共用同一估算口径，消灭 chat_engine 里的第二份拷贝）。
//! assembly 为新抽的纯函数，逐段标签/顺序/占用口径与手机
//! chat_engine::build_system_prompt 一致（见 assembly.rs 头注释）。

pub mod assembly;
pub mod humanizer;
pub mod intent;
pub mod memory;
pub mod quality;
pub mod recognizer;
pub mod sampling;
pub mod splitter;

use serde::{Deserialize, Serialize};

/// 情绪状态（原 engine/mod.rs，桌面 stubs::EmotionalState 同构）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmotionalState {
    pub happiness: f64,
    pub sadness: f64,
    pub anger: f64,
    pub anxiety: f64,
    pub affection: f64,
    pub intimacy: f64,
    pub trust: f64,
    pub energy: f64,
    pub miss_level: f64,
    pub patience: f64,
    pub current_mood: String,
}

impl Default for EmotionalState {
    fn default() -> Self {
        Self {
            happiness: 70.0,
            sadness: 10.0,
            anger: 0.0,
            anxiety: 5.0,
            affection: 50.0,
            intimacy: 30.0,
            trust: 40.0,
            energy: 80.0,
            miss_level: 20.0,
            patience: 80.0,
            current_mood: "happy".to_string(),
        }
    }
}

/// 记忆检索注入上下文（原 engine/mod.rs；B 标题优先注入的产物形状）。
/// core_anchors = 锚点标题卡（命中展开的锚点移入 relevant 全文），
/// relevant_memories = 展开全文 1–3 条 + 其余活跃/临时标题卡，
/// summaries = 滚动摘要（独立预算），recent_messages 仅供壳层参考不注入。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryContext {
    #[serde(default)]
    pub core_anchors: Vec<String>,
    pub relevant_memories: Vec<String>,
    pub summaries: Vec<String>,
    pub recent_messages: Vec<String>,
}
