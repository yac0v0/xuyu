// 桌面记忆接线层（移植第 1 批）：算法真源 = crates/xuyu-core（与手机共用
// NMAFC 三层 + B 标题卡/标题优先注入/supersede/AI 自述分级），存储 =
// crates/xuyu-store-json（桌面现行 JSON 文件树 persona/raw/compressed，
// 目录名走 paths::safe_id 单射编码）。本文件只做壳层适配：
// - 显式 friend_id 全链路（record_for/context_with_budgets_for/flush_for），
//   绝不调用 core 的全局 current 路径（set_character/record/context），
//   两朋友并发发送不串话（桌面 P0-4 口径不回退）；
// - core MemoryContext（含 core_anchors 标题卡）映射到 stubs::MemoryContext，
//   chat_engine 真正注入锚点段，非死代码；
// - 预算设置键 memory.token_budget / memory.summary_token_budget
//   （与手机同名，settings.json 扁平键；默认 600/200，钳制 200–2000 / 0–1000）。
// 旧桌面 1805 行本地 memory 实现已删除，行为以 core 为准；旧数据文件
// 形状兼容（Entry title/method/tokens 增量字段，旧版读新文件忽略未知字段，
// 已核旧 Entry 无 deny_unknown_fields）。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use crate::engine::stubs::{MemoryContext, MemoryStub};
use crate::store::paths::safe_id;

pub use xuyu_core::memory::{
    current_turn, fit_budget, layer_name, DreamReport, Entry, Hit, RawMessage, SessionMemory,
    RAW_MAX, RELEVANT_CHAR_CAP, TAU_ACTIVE, TAU_CORE, TAU_EPHEMERAL,
};

/// 桌面记忆门面：内部即 core Memory + JSON 存储适配。
pub struct Memory {
    inner: xuyu_core::memory::Memory,
}

impl Default for Memory {
    fn default() -> Self {
        // paths 未初始化时退到系统临时目录，绝不写项目内 data/。
        let base = if crate::store::paths::is_initialized() {
            crate::store::paths::memory_dir()
        } else {
            std::env::temp_dir().join("moli-min-memory")
        };
        Self::with_base(base)
    }
}

impl Memory {
    /// base = memory 根目录（其下每朋友一个 safe_id 编码目录）。
    pub fn with_base(base: PathBuf) -> Self {
        let store = Arc::new(xuyu_store_json::JsonFileMemoryStore::with_memory_root(
            base, safe_id,
        ));
        Self {
            inner: xuyu_core::memory::Memory::with_store(store),
        }
    }

    pub fn set_embedder(&self, embedder: xuyu_core::memory::Embedder) {
        self.inner.set_embedder(embedder);
    }

    pub fn embed(&self, text: &str) -> Vec<f32> {
        self.inner.embed(text)
    }

    pub fn mutate_session<F, R>(&self, id: &str, f: F) -> R
    where
        F: FnOnce(&mut SessionMemory) -> R,
    {
        self.inner.mutate_session(id, f)
    }

    pub fn set_persona(&self, id: &str, content: &str) {
        if !content.trim().is_empty() {
            self.inner.set_persona(id, content);
        }
    }

    pub fn record(&self, friend_id: &str, role: &str, content: &str) {
        self.inner.record_for(friend_id, role, content);
    }

    pub fn retrieve(&self, friend_id: &str, query: &str) -> (Vec<Hit>, String) {
        self.inner.retrieve_for(friend_id, query)
    }

    pub fn context(&self, friend_id: &str, query: &str) -> MemoryContext {
        let (budget, summary_budget) = if crate::store::paths::is_initialized() {
            budgets_from_settings(&crate::store::json_store::get_settings())
        } else {
            (xuyu_core::memory::TOKEN_BUDGET, xuyu_core::memory::SUMMARY_TOKEN_BUDGET)
        };
        self.context_with_budgets(friend_id, query, budget, summary_budget)
    }

    pub fn context_with_budgets(&self, friend_id: &str, query: &str, budget: usize, summary_budget: usize) -> MemoryContext {
        let ctx = self.inner.context_with_budgets_for(friend_id, query, budget, summary_budget);
        MemoryContext {
            core_anchors: ctx.core_anchors,
            relevant_memories: ctx.relevant_memories,
            summaries: ctx.summaries,
            recent_messages: ctx.recent_messages,
        }
    }

    pub fn flush(&self, friend_id: &str) {
        self.inner.flush_for(friend_id);
    }

    /// 外部直写数据目录（删朋友/导入备份）后淘汰缓存，防旧记忆复活回盘。
    pub fn invalidate_session(&self, id: &str) {
        self.inner.invalidate_session(id);
    }

    pub fn raw_len(&self, id: &str) -> usize {
        self.inner.raw_len(id)
    }

    pub fn summaries(&self, id: &str) -> Vec<Entry> {
        self.inner.summaries(id)
    }

    pub fn memories(&self, id: &str) -> Vec<Entry> {
        self.inner.memories(id)
    }

    pub fn original(&self, id: &str, src_id: i64) -> Option<RawMessage> {
        self.inner.original(id, src_id)
    }

    pub fn locate_compressed(&self, id: &str, src_id: i64) -> Option<(usize, Entry)> {
        self.inner.locate_compressed(id, src_id)
    }

    pub fn compressed_ids(&self, id: &str) -> BTreeMap<i64, (usize, i64, i64)> {
        self.inner.compressed_ids(id)
    }

    pub fn candidates(&self, id: &str, query_terms: &BTreeSet<String>) -> HashSet<String> {
        self.inner.candidates(id, query_terms)
    }

    pub fn dream_report(&self, id: &str) -> DreamReport {
        self.inner.dream_report(id)
    }
}

/// 记忆预算设置解析（与手机 parse_token_budget 同口径）：三层默认 600 钳 200–2000，
/// 摘要默认 200 钳 0–1000（0=不注入摘要）。值可为数字或数字字符串，坏值回默认。
pub fn parse_token_budget(raw: Option<&serde_json::Value>) -> usize {
    parse_budget(raw, xuyu_core::memory::TOKEN_BUDGET, 200, 2000)
}
pub fn parse_summary_token_budget(raw: Option<&serde_json::Value>) -> usize {
    parse_budget(raw, xuyu_core::memory::SUMMARY_TOKEN_BUDGET, 0, 1000)
}
fn parse_budget(raw: Option<&serde_json::Value>, default: usize, min: i64, max: i64) -> usize {
    let n = match raw {
        Some(serde_json::Value::Number(n)) => n.as_i64(),
        Some(serde_json::Value::String(t)) => t.trim().parse::<i64>().ok(),
        _ => None,
    };
    match n {
        Some(v) => v.clamp(min, max) as usize,
        None => default,
    }
}
pub fn budgets_from_settings(settings: &serde_json::Value) -> (usize, usize) {
    (
        parse_token_budget(settings.get("memory.token_budget")),
        parse_summary_token_budget(settings.get("memory.summary_token_budget")),
    )
}

impl MemoryStub for Memory {
    fn add_message(&self, friend_id: &str, role: &str, content: &str) {
        self.record(friend_id, role, content);
    }

    fn get_context(&self, friend_id: &str, query: &str) -> MemoryContext {
        self.context(friend_id, query)
    }

    fn save(&self, friend_id: &str) {
        self.flush(friend_id);
    }

    fn set_persona(&self, friend_id: &str, persona: &str) {
        Memory::set_persona(self, friend_id, persona);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xuyu-desktop-memory-wire-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 接线实证：桌面门面走 core B 全链——颜色 supersede、标题卡锚点、
    /// 落盘到 safe_id 目录、新实例重载后旧值不注入。
    #[test]
    fn desktop_facade_runs_core_b_memory_end_to_end() {
        let base = temp_dir("b");
        let memory = Memory::with_base(base.clone());
        memory.set_persona("charA", "你是小语，住在海边小镇。");
        memory.record("charA", "user", "我最喜欢的颜色是粉色。");
        memory.record("charA", "user", "我最喜欢的颜色是灰色。");
        memory.record("charA", "assistant", "说说我自己吧，我的生日是三月五日。");
        memory.flush("charA");
        // 目录名经 safe_id 编码（大写 A -> ~u 前缀），布局为现行 JSON 树。
        let dirs: Vec<String> = fs::read_dir(&base)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(dirs.len(), 1, "每朋友一个目录: {dirs:?}");
        assert_ne!(dirs[0], "charA", "目录名须经 safe_id 编码");
        assert!(base.join(&dirs[0]).join("text/compressed.json").exists());

        let memory2 = Memory::with_base(base);
        let ctx = memory2.context("charA", "我最喜欢什么颜色？你的生日是哪天？");
        let injected = format!(
            "{:?}{:?}",
            ctx.core_anchors, ctx.relevant_memories
        );
        assert!(injected.contains("灰色"), "新颜色须注入: {injected}");
        assert!(!injected.contains("粉色"), "旧颜色不得注入: {injected}");
        assert!(injected.contains("三月五日"), "AI 自述生日须注入: {injected}");
        assert!(
            memory2
                .memories("charA")
                .iter()
                .any(|e| e.is_superseded() && e.c.contains("粉色")),
            "旧颜色 superseded 保留可查"
        );
    }

    /// 隔离：两朋友显式 id 写入互不串（无全局 current）。
    #[test]
    fn desktop_facade_isolates_friends() {
        let base = temp_dir("iso");
        let memory = Memory::with_base(base);
        memory.record("alpha", "user", "我生日是3月7日");
        memory.record("beta", "user", "我生日是9月9日");
        let a = memory.context("alpha", "还记得我生日吗");
        let injected = format!("{:?}{:?}", a.core_anchors, a.relevant_memories);
        assert!(injected.contains("3月7日"), "{injected}");
        assert!(!injected.contains("9月9日"), "不得串 beta: {injected}");
    }
    #[test]
    fn memory_budget_settings_keys_parse_and_clamp() {
        assert_eq!(budgets_from_settings(&serde_json::json!({})), (600, 200));
        assert_eq!(budgets_from_settings(&serde_json::json!({"memory.token_budget": 2000, "memory.summary_token_budget": 0})), (2000, 0));
        assert_eq!(budgets_from_settings(&serde_json::json!({"memory.token_budget": 99999, "memory.summary_token_budget": -5})), (2000, 0));
        assert_eq!(budgets_from_settings(&serde_json::json!({"memory.token_budget": "300", "memory.summary_token_budget": "bad"})), (300, 200));
        assert_eq!(budgets_from_settings(&serde_json::json!({"memory.token_budget": 10})), (200, 200));
    }
}
