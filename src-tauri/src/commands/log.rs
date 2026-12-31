// log:append / log:export —— 全局详细日志落盘与导出（设置页「导出日志」）。
use serde_json::{json, Value};
use tauri::AppHandle;
use tauri_plugin_dialog::DialogExt;

use crate::store::{app_log, paths};

#[tauri::command]
pub async fn log_append(params: Value) -> Result<Value, String> {
    let lines: Vec<String> = params
        .get("lines")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .take(500)
                .collect()
        })
        .unwrap_or_default();
    let written = tokio::task::spawn_blocking(move || {
        app_log::append_lines(&paths::logs_dir(), &lines)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(json!({ "written": written }))
}

#[tauri::command]
pub async fn log_export(app: AppHandle, params: Value) -> Result<Value, String> {
    let header = params
        .get("header")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let text = tokio::task::spawn_blocking(move || {
        app_log::build_export(&paths::logs_dir(), &header)
    })
    .await
    .map_err(|e| e.to_string())?;
    let file_name = format!(
        "絮语日志-{}.log",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    );
    let (sender, receiver) =
        tokio::sync::oneshot::channel::<Option<tauri_plugin_dialog::FilePath>>();
    app.dialog()
        .file()
        .set_title("导出诊断日志（密钥已打码）")
        .set_file_name(file_name)
        .add_filter("日志文件", &["log", "txt"])
        .save_file(move |chosen| {
            let _ = sender.send(chosen);
        });
    let chosen = receiver
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "已取消导出".to_string())?;
    let path = chosen
        .into_path()
        .map_err(|e| format!("导出路径无效：{e}"))?;
    std::fs::write(&path, text).map_err(|e| format!("写入日志失败：{e}"))?;
    app_log::log_rust("info", "log", "exported", "");
    Ok(json!({ "path": path.to_string_lossy() }))
}
