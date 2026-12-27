// 提示词包 hybrid 作用域：全局启用列表存 global/prompt-pack-scope.json
// { "globalPackIds": [有序 id...] }，与每朋友 config.promptPacks 并存。
// 注入顺序：全局（按序）→ 每朋友（按序）；同包两域重复只注入一次（每朋友域定位）。
// 全局域不进单朋友分享包（share_pack 白名单本就不带作用域）。

use serde_json::{json, Value};
use std::fs;

use crate::store::paths;

pub fn load_global_pack_ids() -> Vec<String> {
    let path = paths::prompt_pack_scope_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    value
        .get("globalPackIds")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default()
}

pub fn save_global_pack_ids(ids: &[String]) -> Result<Vec<String>, String> {
    // 去重保序
    let mut seen = std::collections::HashSet::new();
    let cleaned: Vec<String> = ids
        .iter()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty() && seen.insert(id.clone()))
        .collect();
    let path = paths::prompt_pack_scope_path();
    let text = json!({ "globalPackIds": cleaned }).to_string();
    fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(cleaned)
}

/// 合并注入顺序：全局在前、每朋友在后；同包重复时保留每朋友域位置（去掉全局那份）。
pub fn merge_pack_ids(global: &[String], friend: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in global {
        if !friend.contains(id) && !out.contains(id) {
            out.push(id.clone());
        }
    }
    for id in friend {
        if !out.contains(id) {
            out.push(id.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_global_then_friend_dedup_friend_position() {
        let global = vec!["g1".to_string(), "shared".to_string(), "g2".to_string()];
        let friend = vec!["f1".to_string(), "shared".to_string()];
        assert_eq!(merge_pack_ids(&global, &friend), vec!["g1", "g2", "f1", "shared"]);
    }
}
