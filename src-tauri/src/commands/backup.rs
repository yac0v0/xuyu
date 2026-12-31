// backup:scan / backup:export / backup:preview / backup:import
// prompt-pack-scope:get / prompt-pack-scope:set
// 第3批接线：分项勾选 + 导出扫描确认 gate + 可选 XUYUENC3 加密 +
// 导入预览（manifest/sha256 全校验后才落盘，快照回滚在 store::backup）。
use serde_json::{json, Value};
use tauri::AppHandle;
use tauri_plugin_dialog::DialogExt;

use crate::store::{backup, paths, prompt_scope};

fn sections_from(params: &Value) -> backup::BackupSections {
    let s = params.get("sections");
    let get = |k: &str| s.and_then(|v| v.get(k)).and_then(Value::as_bool).unwrap_or(true);
    backup::BackupSections {
        friends: get("friends"),
        messages: get("messages"),
        moments_images: get("momentsImages"),
        plugins: get("plugins"),
    }
}

fn password_from(params: &Value) -> Option<String> {
    params
        .get("password")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
}

#[tauri::command]
pub async fn backup_scan(params: Value) -> Result<Value, String> {
    let sections = sections_from(&params);
    let report = tokio::task::spawn_blocking(move || backup::scan_export(&paths::base(), &sections))
        .await
        .map_err(|e| e.to_string())??;
    Ok(json!({
        "total": report.total,
        "truncated": report.truncated,
        "findings": report.findings.iter().map(|f| json!({
            "kind": f.kind, "label": f.label, "source": f.source,
            "preview": f.preview, "count": f.count,
        })).collect::<Vec<_>>(),
    }))
}

#[tauri::command]
pub async fn backup_export(app: AppHandle, params: Value) -> Result<Value, String> {
    let sections = sections_from(&params);
    let password = password_from(&params);
    let scan_confirmed = params
        .get("scanConfirmed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let outcome = tokio::task::spawn_blocking(move || {
        backup::export_backup_sections(
            &paths::base(),
            &sections,
            password.as_deref(),
            scan_confirmed,
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    let encrypted = outcome.encrypted;
    let (sender, receiver) = tokio::sync::oneshot::channel::<Option<tauri_plugin_dialog::FilePath>>();
    let mut dialog = app
        .dialog()
        .file()
        .set_title("导出备份（不含 API Key）")
        .set_file_name(if encrypted {
            "絮语备份.xuyuenc"
        } else {
            "絮语备份.xuyu-backup.zip"
        });
    dialog = if encrypted {
        dialog.add_filter("絮语加密备份", &["xuyuenc"])
    } else {
        dialog.add_filter("絮语备份", &["zip"])
    };
    dialog.save_file(move |chosen| {
        let _ = sender.send(chosen);
    });
    let chosen = receiver
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "已取消导出".to_string())?;
    let path = chosen.into_path().map_err(|e| format!("导出路径无效：{}", e))?;
    std::fs::write(&path, &outcome.bytes).map_err(|e| format!("写入备份失败：{}", e))?;
    Ok(json!({
        "path": path.to_string_lossy(),
        "encrypted": encrypted,
        "providersNeedKey": outcome.manifest.get("providersNeedKey"),
        "sections": outcome.manifest.get("sections"),
    }))
}

async fn pick_backup_file(app: &AppHandle) -> Result<Vec<u8>, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel::<Option<tauri_plugin_dialog::FilePath>>();
    app.dialog()
        .file()
        .set_title("选择絮语备份包")
        .add_filter("絮语备份", &["zip", "xuyuenc"])
        .pick_file(move |chosen| {
            let _ = sender.send(chosen);
        });
    let chosen = receiver
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "已取消".to_string())?;
    let path = chosen.into_path().map_err(|e| format!("备份路径无效：{}", e))?;
    // A3：先看文件大小再读，超大文件不整包进内存
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if size > backup::MAX_PACK_BYTES {
        return Err("备份包文件过大，已拒绝".to_string());
    }
    std::fs::read(&path).map_err(|e| format!("读取备份失败：{}", e))
}

#[tauri::command]
pub async fn backup_preview(app: AppHandle, params: Value) -> Result<Value, String> {
    let bytes = pick_backup_file(&app).await?;
    let password = password_from(&params);
    tokio::task::spawn_blocking(move || backup::preview_backup(&bytes, password.as_deref()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn backup_import(app: AppHandle, params: Value) -> Result<Value, String> {
    let bytes = pick_backup_file(&app).await?;
    let password = password_from(&params);
    let report = tokio::task::spawn_blocking(move || {
        backup::import_backup_password(&paths::base(), &bytes, password.as_deref())
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(json!({ "written": report.written, "skippedModels": report.skipped_models }))
}

#[tauri::command]
pub async fn prompt_pack_scope_get() -> Result<Value, String> {
    Ok(json!({ "globalPackIds": prompt_scope::load_global_pack_ids() }))
}

#[tauri::command]
pub async fn prompt_pack_scope_set(params: Value) -> Result<Value, String> {
    let ids: Vec<String> = params
        .get("globalPackIds")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();
    let saved = prompt_scope::save_global_pack_ids(&ids)?;
    Ok(json!({ "globalPackIds": saved }))
}
