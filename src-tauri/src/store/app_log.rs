//! 全局详细日志的本地文件层：app_data/logs/app.log（+ app.log.1 轮转段）。
//! 前端中央日志器（lib/appLog.ts）批量把已打码的行送来，这里落盘前再用
//! export_scan::redact_text 打码一遍；导出时读两段拼头部、整体再打码。
//! Rust 侧事件（启动/组装/记忆/用量/网络错误）经 log_rust 同路落盘。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::export_scan::redact_text;
use super::paths;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LINE_CHARS: usize = 4000;

pub fn log_path(dir: &Path) -> PathBuf {
    dir.join("app.log")
}

fn rotated_path(dir: &Path) -> PathBuf {
    dir.join("app.log.1")
}

/// 追加日志行：逐行打码 + 截断；文件超 2MB 先轮转到 app.log.1（覆盖旧段）。
pub fn append_lines(dir: &Path, lines: &[String]) -> Result<usize, String> {
    if lines.is_empty() {
        return Ok(0);
    }
    fs::create_dir_all(dir).map_err(|e| format!("日志目录创建失败：{e}"))?;
    let path = log_path(dir);
    if fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > MAX_LOG_BYTES {
        let _ = fs::remove_file(rotated_path(dir));
        let _ = fs::rename(&path, rotated_path(dir));
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("日志文件打开失败：{e}"))?;
    let mut written = 0usize;
    for line in lines {
        let clipped: String = line.chars().take(MAX_LINE_CHARS).collect();
        let safe = redact_text(&clipped.replace(['\r', '\n'], " "));
        writeln!(file, "{safe}").map_err(|e| format!("日志写入失败：{e}"))?;
        written += 1;
    }
    Ok(written)
}

/// 组装导出文本：头部 + 轮转段 + 当前段，整体再打码（导出双重打码的第二重）。
pub fn build_export(dir: &Path, header: &str) -> String {
    let mut parts: Vec<String> = vec![
        "絮语 Xuyu 诊断日志".to_string(),
        format!("导出时间: {}", chrono::Local::now().to_rfc3339()),
    ];
    if !header.trim().is_empty() {
        parts.push(header.trim().to_string());
    }
    parts.push("说明: 日志不含聊天/人设/记忆全文，密钥已打码。".to_string());
    parts.push("---".to_string());
    for path in [rotated_path(dir), log_path(dir)] {
        if let Ok(text) = fs::read_to_string(&path) {
            if !text.trim().is_empty() {
                parts.push(text.trim_end().to_string());
            }
        }
    }
    redact_text(&parts.join("\n"))
}

/// Rust 侧记一条：与前端同格式 [时间] [级别] [模块] 事件 详情。失败静默，
/// 日志绝不拖垮业务路径。detail 只放量级/元数据，不放全文与密钥。
pub fn log_rust(level: &str, module: &str, event: &str, detail: &str) {
    // 未绑定 app_data_dir（单元测试）时不落盘，避免污染仓库 data/。
    if !paths::is_initialized() {
        return;
    }
    let line = format!(
        "[{}] [{}] [{}] {}{}",
        chrono::Local::now().to_rfc3339(),
        level.to_ascii_uppercase(),
        module,
        event,
        if detail.is_empty() {
            String::new()
        } else {
            format!(" {detail}")
        }
    );
    let _ = append_lines(&paths::logs_dir(), &[line]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("xuyu-applog-{name}-{stamp}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn append_and_export_contain_modules_without_plain_key() {
        let dir = temp_dir("basic");
        let fake = "sk-fakefakefakefake1234";
        let lines = vec![
            "[t] [INFO] [app] startup {\"version\":\"2.2.18\"}".to_string(),
            "[t] [INFO] [import] backup-imported {\"written\":3}".to_string(),
            "[t] [INFO] [chat] assemble {\"personaEstTokens\":120}".to_string(),
            "[t] [INFO] [usage] token-usage {\"totalTokens\":42}".to_string(),
            format!("[t] [ERROR] [network] chat-failed api_key={fake}"),
            "[t] [INFO] [plugin] installed {\"id\":\"p1\"}".to_string(),
            "[t] [INFO] [memory] injected {\"coreAnchors\":2}".to_string(),
        ];
        assert_eq!(append_lines(&dir, &lines).unwrap(), 7);
        let on_disk = fs::read_to_string(log_path(&dir)).unwrap();
        assert!(!on_disk.contains(fake), "落盘明文 key: {on_disk}");
        let export = build_export(&dir, "版本: 2.2.18");
        for module in ["[app]", "[import]", "[chat]", "[usage]", "[network]", "[plugin]", "[memory]"] {
            assert!(export.contains(module), "导出缺 {module}: {export}");
        }
        assert!(!export.contains(fake), "导出明文 key: {export}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_redacts_preexisting_plain_key_in_file() {
        // 模拟旧版本/手工塞进文件的明文：导出时第二重打码必须兜住。
        let dir = temp_dir("legacy");
        fs::write(
            log_path(&dir),
            "[t] [ERROR] [network] old api_key=sk-fakefakefakefake1234\n",
        )
        .unwrap();
        let export = build_export(&dir, "");
        assert!(!export.contains("sk-fakefakefakefake1234"), "{export}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotates_when_oversized() {
        let dir = temp_dir("rotate");
        fs::write(log_path(&dir), vec![b'x'; (MAX_LOG_BYTES + 1) as usize]).unwrap();
        append_lines(&dir, &["[t] [INFO] [app] after-rotate".to_string()]).unwrap();
        assert!(rotated_path(&dir).exists());
        assert!(fs::read_to_string(log_path(&dir))
            .unwrap()
            .contains("after-rotate"));
        let _ = fs::remove_dir_all(&dir);
    }
}
