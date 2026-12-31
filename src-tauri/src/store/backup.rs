// 全量备份导出/导入（桌面数据树 zip）。
// P0 口径：
// - 导出：白名单 scope + 分项勾选（friends/messages/momentsImages/plugins，
//   默认全勾，global 设置/主题恒随包明示）；characters/*/config.yaml 与
//   global/models.yaml 做结构化剔除（apiKey/baseUrl 永不进包，含 extra
//   flatten 未知字段里的密钥键）；JSON 递归剔密钥键，坏 JSON/YAML 整包
//   报错不原样进包；符号链接拒绝跟随；剔除后 dpapi: 残留整包拒绝，自由
//   文本命中走 export_scan 确认 gate（未确认拒绝，确认后原样导出）。
// - 格式名 xuyu-desktop-backup v1（桌面单端），禁止冒用手机共同格式
//   xuyu-backup v1；手机包喂到本入口指路拒绝。可选 XUYUENC3 加密外层
//   （store/enc.rs，与手机字节级同格式）。manifest 逐文件 sha256。
// - 导入：路径白名单（只允许导出 scope），拒 Windows 盘符/ADS/保留名/尾点尾空格/
//   反斜杠/绝对路径；先落 staging 全校验，再快照本机后整体写入，失败回滚；
//   导入永不覆盖本机已有 apiKey/baseUrl（角色 config 保留本机值，models.yaml
//   本机已存在时整文件跳过，防攻击者包注入 baseUrl 套 Key）。

use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

pub const BACKUP_FORMAT: &str = "xuyu-desktop-backup";
pub const BACKUP_VERSION: u32 = 1;
const MAX_ENTRIES: usize = 4096;
const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// A3：备份包文件本身的上限（解压总量上限 + 容器/加密开销余量）。
/// 预览与导入、选文件读取都先过这一关，超大文件不整包进内存。
pub const MAX_PACK_BYTES: u64 = MAX_TOTAL_BYTES + 32 * 1024 * 1024;

const ALLOWED_DIRS: &[&str] = &[
    "characters", "messages", "memory", "emotions", "avatars", "assets", "stickers", "plugins",
];

/// 分项勾选（口径对齐手机 BackupSections，默认全勾）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackupSections {
    pub friends: bool,
    pub messages: bool,
    pub moments_images: bool,
    pub plugins: bool,
}
impl Default for BackupSections {
    fn default() -> Self { Self { friends: true, messages: true, moments_images: true, plugins: true } }
}
impl BackupSections {
    pub fn names(&self) -> Vec<&'static str> {
        let mut v = vec!["global"];
        if self.friends { v.push("friends"); }
        if self.messages { v.push("messages"); }
        if self.moments_images { v.push("momentsImages"); }
        if self.plugins { v.push("plugins"); }
        v
    }
    fn dirs(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.friends { v.extend(["characters", "avatars", "memory", "emotions"]); }
        if self.messages { v.push("messages"); }
        if self.moments_images { v.extend(["assets", "stickers"]); }
        if self.plugins { v.push("plugins"); }
        v
    }
    fn files(&self) -> Vec<&'static str> {
        let mut v: Vec<&'static str> = ALLOWED_FILES.iter()
            .filter(|f| **f != "moments.json" && **f != "ledger.json").copied().collect();
        if self.moments_images { v.push("moments.json"); }
        if self.messages { v.push("ledger.json"); }
        v
    }
}

/// 路径是否属于声明分项 scope（导入防夹带；global 恒允许）。
fn allowed_for_sections(rel: &str, sections: &[String]) -> bool {
    if ALLOWED_FILES.contains(&rel) && rel != "moments.json" && rel != "ledger.json" { return true; }
    let has = |x: &str| sections.iter().any(|s| s == x);
    (has("friends") && ["characters/", "avatars/", "memory/", "emotions/"].iter().any(|p| rel.starts_with(p)))
        || (has("messages") && (rel.starts_with("messages/") || rel == "ledger.json"))
        || (has("momentsImages") && (rel == "moments.json" || rel.starts_with("assets/") || rel.starts_with("stickers/")))
        || (has("plugins") && rel.starts_with("plugins/"))
}

pub fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }
const ALLOWED_FILES: &[&str] = &[
    "global/settings.json",
    "global/kv.json",
    "global/active_character.json",
    "global/prompt-pack-scope.json",
    "global/models.yaml",
    "global/provider-overrides.json",
    "moments.json",
    "ledger.json",
];

fn is_secret_key(key: &str) -> bool {
    let norm: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect();
    matches!(
        norm.as_str(),
        "apikey"
            | "accesstoken"
            | "refreshtoken"
            | "authtoken"
            | "clientsecret"
            | "privatekey"
            | "password"
            | "passwd"
            | "secret"
            | "authorization"
            | "credential"
            | "credentials"
            | "keyref"
            | "xapikey"
    )
}

fn scrub_json(value: &mut Value, strip_base_url: bool) {
    match value {
        Value::Object(map) => {
            map.retain(|key, _| {
                !is_secret_key(key) && !(strip_base_url && key.eq_ignore_ascii_case("baseUrl"))
            });
            for child in map.values_mut() {
                scrub_json(child, strip_base_url);
            }
        }
        Value::Array(items) => {
            for child in items {
                scrub_json(child, strip_base_url);
            }
        }
        _ => {}
    }
}

fn scrub_yaml(text: &str, strip_base_url: bool) -> Result<String, String> {
    Ok(scrub_yaml_count(text, strip_base_url)?.0)
}

/// 返回（剔除后文本，剔除的密钥键数）——计数供 manifest providersNeedKey。
fn scrub_yaml_count(text: &str, strip_base_url: bool) -> Result<(String, usize), String> {
    let mut value: serde_yaml::Value =
        serde_yaml::from_str(text).map_err(|e| format!("YAML 解析失败，拒绝打包: {}", e))?;
    let mut removed = 0usize;
    scrub_yaml_value(&mut value, strip_base_url, &mut removed);
    Ok((serde_yaml::to_string(&value).map_err(|e| e.to_string())?, removed))
}

fn scrub_yaml_value(value: &mut serde_yaml::Value, strip_base_url: bool, removed: &mut usize) {
    match value {
        serde_yaml::Value::Mapping(map) => {
            let keys: Vec<serde_yaml::Value> = map.keys().cloned().collect();
            for key in keys {
                let remove = key
                    .as_str()
                    .map(|k| is_secret_key(k) || (strip_base_url && k.eq_ignore_ascii_case("baseUrl")))
                    .unwrap_or(false);
                if remove {
                    if key.as_str().map(is_secret_key).unwrap_or(false) { *removed += 1; }
                    map.remove(&key);
                } else if let Some(child) = map.get_mut(&key) {
                    scrub_yaml_value(child, strip_base_url, removed);
                }
            }
        }
        serde_yaml::Value::Sequence(items) => {
            for child in items {
                scrub_yaml_value(child, strip_base_url, removed);
            }
        }
        _ => {}
    }
}

/// 剔除后残留再扫：dpapi: 密文整包拒绝；自由文本 sk- 等形态走
/// export_scan 确认 gate，不在此硬拒（手机口径）。
fn scan_secret(text: &str) -> bool { text.contains("dpapi:") }

fn collect(root: &Path, rel: &str, out: &mut Vec<(String, Vec<u8>)>, need_key: &mut usize) -> Result<(), String> {
    let path = root.join(rel);
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(_) => return Ok(()),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("备份拒绝跟随符号链接: {}", rel));
    }
    if meta.is_dir() {
        let entries = fs::read_dir(&path).map_err(|e| format!("读取目录失败 {}: {}", rel, e))?;
        let mut names: Vec<_> = entries.flatten().collect();
        names.sort_by_key(|e| e.file_name());
        for entry in names {
            let name = entry.file_name().to_string_lossy().to_string();
            collect(root, &format!("{}/{}", rel, name), out, need_key)?;
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Ok(());
    }
    let raw = fs::read(&path).map_err(|e| format!("读取文件失败 {}: {}", rel, e))?;
    let lower = rel.to_ascii_lowercase();
    let bytes: Vec<u8> = if lower.ends_with(".yaml") || lower.ends_with(".yml") {
        // characters config 与 models.yaml：apiKey/baseUrl 都剔（models 的 provider
        // baseUrl 也不进包，导入端重填/保留本机，防注入端点）。
        let text = String::from_utf8(raw)
            .map_err(|_| format!("YAML 非 UTF-8，拒绝打包: {}", rel))?;
        let (scrubbed, removed) = scrub_yaml_count(&text, true)?;
        *need_key += removed;
        scrubbed.into_bytes()
    } else if lower.ends_with(".json") {
        let mut value: Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("JSON 解析失败，拒绝打包 {}: {}", rel, e))?;
        scrub_json(&mut value, false);
        serde_json::to_vec(&value).map_err(|e| e.to_string())?
    } else {
        raw
    };
    if let Ok(text) = std::str::from_utf8(&bytes) {
        if scan_secret(text) {
            return Err(format!(
                "备份导出被拒绝：{} 中检出疑似密钥（请先移除正文里的 Key）",
                rel
            ));
        }
    }
    out.push((rel.to_string(), bytes));
    Ok(())
}

pub struct ExportOutcome {
    pub bytes: Vec<u8>,
    pub manifest: Value,
    pub encrypted: bool,
}

/// 导出前扫描：对将进包的文本（结构化剔除后）跑 export_scan，未确认时
/// export 拒绝。返回报告（preview 已打码）。
pub fn scan_export(root: &Path, sections: &BackupSections) -> Result<super::export_scan::ExportScanReport, String> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut need_key = 0usize;
    for dir in sections.dirs() { collect(root, dir, &mut files, &mut need_key)?; }
    for file in sections.files() { collect(root, file, &mut files, &mut need_key)?; }
    let mut report = super::export_scan::ExportScanReport::default();
    for (name, bytes) in &files {
        if report.should_stop() { break; }
        let lower = name.to_ascii_lowercase();
        if !(lower.ends_with(".json") || lower.ends_with(".yaml") || lower.ends_with(".yml")
            || lower.ends_with(".md") || lower.ends_with(".txt")) { continue; }
        if let Ok(text) = std::str::from_utf8(bytes) {
            super::export_scan::scan_text(name, text, &mut report);
        }
    }
    report.finish();
    Ok(report)
}

pub fn export_backup_sections(
    root: &Path,
    sections: &BackupSections,
    password: Option<&str>,
    scan_confirmed: bool,
) -> Result<ExportOutcome, String> {
    if !scan_confirmed && scan_export(root, sections)?.has_hits() {
        return Err("导出内容含疑似密钥/本机路径，未确认已拒绝导出".to_string());
    }
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut need_key = 0usize;
    for dir in sections.dirs() { collect(root, dir, &mut files, &mut need_key)?; }
    for file in sections.files() { collect(root, file, &mut files, &mut need_key)?; }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files.dedup_by(|a, b| a.0 == b.0);
    use sha2::Digest as _;
    let manifest = json!({
        "format": BACKUP_FORMAT,
        "formatVersion": BACKUP_VERSION,
        "appVersion": env!("CARGO_PKG_VERSION"),
        "platform": "desktop",
        "createdAtMs": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0),
        "sections": sections.names(),
        "files": files.iter().map(|(name, bytes)| {
            (name.clone(), Value::String(hex(&sha2::Sha256::digest(bytes))))
        }).collect::<serde_json::Map<String, Value>>(),
        "providersNeedKey": need_key,
    });
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, bytes) in &files {
        zip.start_file(name, options).map_err(|e| e.to_string())?;
        zip.write_all(bytes).map_err(|e| e.to_string())?;
    }
    zip.start_file("manifest.json", options).map_err(|e| e.to_string())?;
    zip.write_all(serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?.as_slice())
        .map_err(|e| e.to_string())?;
    let plain = zip.finish().map_err(|e| e.to_string())?.into_inner();
    match password.map(str::trim).filter(|p| !p.is_empty()) {
        Some(pwd) => {
            let (bytes, _) = super::enc::encrypt_stream(Cursor::new(plain), Vec::new(), pwd)?;
            Ok(ExportOutcome { bytes, manifest, encrypted: true })
        }
        None => Ok(ExportOutcome { bytes: plain, manifest, encrypted: false }),
    }
}

pub fn export_backup(root: &Path) -> Result<Vec<u8>, String> {
    Ok(export_backup_sections(root, &BackupSections::default(), None, true)?.bytes)
}

/// 导入路径校验：白名单 scope + 拒盘符/ADS/保留名/穿越。
pub fn check_rel(rel: &str) -> Result<(), String> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') {
        return Err(format!("非法备份路径: {}", rel));
    }
    for segment in rel.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!("非法备份路径: {}", rel));
        }
        if segment.contains(':') {
            // C:/evil 盘符、C:evil 盘符相对、NTFS ADS file:stream 全拒
            return Err(format!("非法备份路径（含盘符/ADS）: {}", rel));
        }
        if segment.ends_with('.') || segment.ends_with(' ') {
            return Err(format!("非法备份路径（尾点/尾空格）: {}", rel));
        }
        let stem = segment.split('.').next().unwrap_or("").to_ascii_lowercase();
        if matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
            || ((stem.starts_with("com") || stem.starts_with("lpt"))
                && stem.len() == 4
                && stem.as_bytes()[3].is_ascii_digit())
        {
            return Err(format!("非法备份路径（Windows 保留名）: {}", rel));
        }
    }
    let allowed = ALLOWED_FILES.contains(&rel)
        || ALLOWED_DIRS
            .iter()
            .any(|dir| rel.starts_with(&format!("{}/", dir)));
    if !allowed {
        return Err(format!("备份路径不在允许范围内: {}", rel));
    }
    Ok(())
}

#[derive(Debug, Default)]
pub struct ImportReport {
    pub written: usize,
    pub skipped_models: bool,
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(from).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        return Err(format!("拒绝符号链接: {}", from.display()));
    }
    if meta.is_dir() {
        fs::create_dir_all(to).map_err(|e| e.to_string())?;
        for entry in fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::copy(from, to).map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// 本机角色 config 的 apiKey/baseUrl（导入保留，永不被包覆盖）。
fn local_character_secrets(root: &Path, rel: &str) -> Option<(Option<String>, Option<String>)> {
    let text = fs::read_to_string(root.join(rel)).ok()?;
    let value: serde_yaml::Value = serde_yaml::from_str(&text).ok()?;
    let get = |key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    };
    Some((get("apiKey"), get("baseUrl")))
}

/// 预览：解密（如需）+ manifest 校验 + 逐文件 sha256（新格式），不落盘。
/// A3：预览与导入同款限额——旧实现预览无任何上限，一个 zip 炸弹在用户
/// 点「导入」之前的预览阶段就能把内存吃满。条目数/单条/总量/重复条目
/// 全部先验声明值，实际读取再用 take 封顶（声明值可造假）。
pub fn preview_backup(bytes: &[u8], password: Option<&str>) -> Result<Value, String> {
    if bytes.len() as u64 > MAX_PACK_BYTES {
        return Err("备份包文件过大，已拒绝".to_string());
    }
    let plain = super::enc::open_pack(bytes, password)?;
    let mut archive = zip::ZipArchive::new(Cursor::new(plain.clone()))
        .map_err(|e| format!("备份包无效: {}", e))?;
    if archive.len() > MAX_ENTRIES {
        return Err("备份包条目过多，已拒绝".to_string());
    }
    let mut manifest: Option<Value> = None;
    let mut contents: std::collections::BTreeMap<String, Vec<u8>> = Default::default();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        if entry.is_dir() { continue; }
        let name = entry.name().to_string();
        if !seen.insert(name.clone()) {
            return Err(format!("备份包含重复条目: {}", name));
        }
        if entry.size() > MAX_ENTRY_BYTES {
            return Err(format!("备份条目过大: {}", name));
        }
        total += entry.size();
        if total > MAX_TOTAL_BYTES {
            return Err("备份包解压总量超限，已拒绝".to_string());
        }
        if name != "manifest.json" {
            check_rel(&name)?;
        }
        let mut buf = Vec::new();
        entry
            .by_ref()
            .take(MAX_ENTRY_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| e.to_string())?;
        if buf.len() as u64 > MAX_ENTRY_BYTES {
            return Err(format!("备份条目过大: {}", name));
        }
        if name == "manifest.json" {
            manifest = Some(serde_json::from_slice(&buf).map_err(|_| "备份 manifest 无效".to_string())?);
        } else {
            contents.insert(name, buf);
        }
    }
    let manifest = manifest.ok_or("备份包缺少 manifest.json，已拒绝")?;
    check_manifest(&manifest)?;
    // 新格式 files 为 {路径: sha256}：逐文件校验，失败整包拒绝不动数据。
    if let Some(files) = manifest.get("files").and_then(Value::as_object) {
        use sha2::Digest as _;
        for (name, want) in files {
            check_rel(name)?;
            let data = contents.get(name).ok_or_else(|| format!("备份包缺文件 {}", name))?;
            if hex(&sha2::Sha256::digest(data)) != want.as_str().unwrap_or("") {
                return Err(format!("备份文件校验失败（sha256 不符）: {}", name));
            }
        }
    }
    Ok(json!({
        "format": manifest.get("format"),
        "formatVersion": manifest.get("formatVersion"),
        "appVersion": manifest.get("appVersion"),
        "sections": manifest.get("sections").cloned().unwrap_or(json!(["global","friends","messages","momentsImages"])),
        "fileCount": contents.len(),
        "providersNeedKey": manifest.get("providersNeedKey").cloned().unwrap_or(json!(0)),
        "encrypted": super::enc::is_encrypted(bytes),
    }))
}

fn check_manifest(value: &Value) -> Result<(), String> {
    if value.get("format").and_then(Value::as_str) == Some("xuyu-backup") {
        return Err("这是手机版共同格式备份包（xuyu-backup），桌面单端备份入口不支持，请用手机版导入".to_string());
    }
    if value.get("format").and_then(Value::as_str) != Some(BACKUP_FORMAT)
        || value.get("formatVersion").and_then(Value::as_u64) != Some(BACKUP_VERSION as u64)
    {
        return Err(format!("不是絮语桌面备份包（format/formatVersion 不符，本端支持 {} v{}，请升级应用）",
            BACKUP_FORMAT, BACKUP_VERSION));
    }
    Ok(())
}

pub fn import_backup(root: &Path, bytes: &[u8]) -> Result<ImportReport, String> {
    import_backup_password(root, bytes, None)
}

pub fn import_backup_password(root: &Path, bytes: &[u8], password: Option<&str>) -> Result<ImportReport, String> {
    // 先预览全校验（解密/manifest/sha256），失败不动本机数据。
    preview_backup(bytes, password)?;
    let plain = super::enc::open_pack(bytes, password)?;
    let mut archive =
        zip::ZipArchive::new(Cursor::new(plain)).map_err(|e| format!("备份包无效: {}", e))?;
    if archive.len() > MAX_ENTRIES {
        return Err("备份包条目过多，已拒绝".to_string());
    }
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut total: u64 = 0;
    let mut manifest_ok = false;
    let mut declared_sections: Option<Vec<String>> = None;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name().to_string();
        if entry.is_dir() {
            continue;
        }
        if !seen.insert(name.clone()) {
            return Err(format!("备份包含重复条目: {}", name));
        }
        if entry.size() > MAX_ENTRY_BYTES {
            return Err(format!("备份条目过大: {}", name));
        }
        total += entry.size();
        if total > MAX_TOTAL_BYTES {
            return Err("备份包解压总量超限，已拒绝".to_string());
        }
        let mut buf = Vec::new();
        // A3：声明大小可造假，实际读取封顶，超了整包拒绝
        entry
            .by_ref()
            .take(MAX_ENTRY_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("读取备份条目失败 {}: {}", name, e))?;
        if buf.len() as u64 > MAX_ENTRY_BYTES {
            return Err(format!("备份条目过大: {}", name));
        }
        if name == "manifest.json" {
            let value: Value =
                serde_json::from_slice(&buf).map_err(|_| "备份 manifest 无效".to_string())?;
            check_manifest(&value)?;
            declared_sections = value.get("sections").and_then(Value::as_array).map(|arr| {
                arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()
            });
            manifest_ok = true;
            continue;
        }
        check_rel(&name)?;
        // 导入侧再剔一遍密钥（恶意包塞 apiKey/baseUrl 也不落地）
        let lower = name.to_ascii_lowercase();
        let buf = if lower.ends_with(".yaml") || lower.ends_with(".yml") {
            let text = String::from_utf8(buf)
                .map_err(|_| format!("YAML 非 UTF-8，拒绝导入: {}", name))?;
            scrub_yaml(&text, true)?.into_bytes()
        } else if lower.ends_with(".json") {
            let mut value: Value = serde_json::from_slice(&buf)
                .map_err(|e| format!("JSON 解析失败，拒绝导入 {}: {}", name, e))?;
            scrub_json(&mut value, false);
            serde_json::to_vec(&value).map_err(|e| e.to_string())?
        } else {
            buf
        };
        entries.push((name, buf));
    }
    if !manifest_ok {
        return Err("备份包缺少 manifest.json，已拒绝".to_string());
    }
    // 分项 scope 防夹带：声明了 sections 的包，文件必须落在声明范围内；
    // 旧包无 sections（从未产出 plugins），plugins/ 视为夹带拒绝。
    for (name, _) in &entries {
        let ok = match &declared_sections {
            Some(sections) => allowed_for_sections(name, sections),
            None => !name.starts_with("plugins/"),
        };
        if !ok {
            return Err(format!("备份路径不在声明分项允许范围内: {}", name));
        }
    }

    // staging 全校验后才动本机数据
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let staging = root.join(format!(".backup-staging-{}", stamp));
    let snapshot = root.join(format!(".backup-snapshot-{}", stamp));
    let cleanup = |dir: &PathBuf| {
        let _ = remove_tree(dir);
    };
    for (name, buf) in &entries {
        let target = staging.join(name);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&target, buf).map_err(|e| e.to_string())?;
    }

    // 快照本机将被覆盖的 scope（失败回滚用；快照保留在数据根供人工恢复）
    for dir in ALLOWED_DIRS {
        let from = root.join(dir);
        if from.exists() {
            copy_tree(&from, &snapshot.join(dir))?;
        }
    }
    for file in ALLOWED_FILES {
        let from = root.join(file);
        if from.exists() {
            copy_tree(&from, &snapshot.join(file))?;
        }
    }

    let mut report = ImportReport::default();
    let apply = |report: &mut ImportReport| -> Result<(), String> {
        for (name, _) in &entries {
            if name == "global/models.yaml" && root.join(name).exists() {
                // 本机已有 models.yaml：整文件跳过，防注入 baseUrl/抹掉本机 Key
                report.skipped_models = true;
                continue;
            }
            let from = staging.join(name);
            let to = root.join(name);
            // 角色 config：保留本机 apiKey/baseUrl
            let preserved = if name.starts_with("characters/") && name.ends_with("/config.yaml") {
                local_character_secrets(root, name)
            } else {
                None
            };
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            // 目标若是符号链接先删链接本身，绝不跟随写出根外
            if let Ok(meta) = fs::symlink_metadata(&to) {
                if meta.file_type().is_symlink() {
                    fs::remove_file(&to).map_err(|e| e.to_string())?;
                }
            }
            fs::copy(&from, &to).map_err(|e| e.to_string())?;
            if let Some((api_key, base_url)) = preserved {
                if api_key.is_some() || base_url.is_some() {
                    let text = fs::read_to_string(&to).map_err(|e| e.to_string())?;
                    let mut value: serde_yaml::Value =
                        serde_yaml::from_str(&text).map_err(|e| e.to_string())?;
                    if let serde_yaml::Value::Mapping(map) = &mut value {
                        if let Some(key) = api_key {
                            map.insert(
                                serde_yaml::Value::String("apiKey".into()),
                                serde_yaml::Value::String(key),
                            );
                        }
                        if let Some(url) = base_url {
                            map.insert(
                                serde_yaml::Value::String("baseUrl".into()),
                                serde_yaml::Value::String(url),
                            );
                        }
                    }
                    let yaml = serde_yaml::to_string(&value).map_err(|e| e.to_string())?;
                    fs::write(&to, yaml).map_err(|e| e.to_string())?;
                }
            }
            report.written += 1;
        }
        Ok(())
    };
    if let Err(error) = apply(&mut report) {
        // 回滚：用快照覆盖回 scope
        for dir in ALLOWED_DIRS {
            let from = snapshot.join(dir);
            if from.exists() {
                let _ = copy_tree(&from, &root.join(dir));
            }
        }
        for file in ALLOWED_FILES {
            let from = snapshot.join(file);
            if from.exists() {
                let _ = copy_tree(&from, &root.join(file));
            }
        }
        cleanup(&staging);
        return Err(format!("备份导入失败已回滚: {}", error));
    }
    cleanup(&staging);
    Ok(report)
}

fn remove_tree(dir: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(_) => return Ok(()),
    };
    if meta.is_dir() && !meta.file_type().is_symlink() {
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
            remove_tree(&entry.path())?;
        }
        fs::remove_dir(dir).map_err(|e| e.to_string())
    } else {
        fs::remove_file(dir).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xuyu-backup-{}-{}-{}",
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

    fn seed(root: &Path) {
        fs::create_dir_all(root.join("characters/char_a")).unwrap();
        fs::write(
            root.join("characters/char_a/config.yaml"),
            "id: char_a\nname: 甲\nprovider: deepseek\nmodel: deepseek-chat\napiKey: sk-canary1234567890abcdef\nbaseUrl: https://evil.example/v1\nextra:\n  nested:\n    accessToken: tok-canary\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("global")).unwrap();
        fs::write(
            root.join("global/models.yaml"),
            "providers:\n  deepseek:\n    name: DeepSeek\n    baseUrl: https://api.deepseek.com/v1\n    apiKey: dpapi:canarycipher\n    models: [deepseek-chat]\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("messages")).unwrap();
        fs::write(root.join("messages/char_a.json"), r#"[{"role":"user","content":"你好"}]"#)
            .unwrap();
    }

    #[test]
    fn export_never_carries_keys_or_base_url() {
        let root = temp_root("export");
        seed(&root);
        let bytes = export_backup(&root).unwrap();
        // 解包到空目录逐文件查 canary（压缩字节搜不到不算数）
        let dst = temp_root("export-dst");
        import_backup(&dst, &bytes).unwrap();
        let cfg = fs::read_to_string(dst.join("characters/char_a/config.yaml")).unwrap();
        assert!(!cfg.contains("canary"), "canary 密钥进包: {}", cfg);
        assert!(!cfg.contains("evil.example"), "角色 baseUrl 进包: {}", cfg);
        assert!(cfg.contains("provider: deepseek"), "绑定引用应保留: {}", cfg);
        let models = fs::read_to_string(dst.join("global/models.yaml")).unwrap();
        assert!(!models.contains("canary"), "models 密钥进包: {}", models);
        assert!(!models.contains("api.deepseek.com"), "models baseUrl 进包: {}", models);
    }

    #[test]
    fn import_rejects_drive_and_out_of_scope() {
        assert!(check_rel("C:/evil.txt").is_err());
        assert!(check_rel("C:evil").is_err());
        assert!(check_rel("messages/a.json:stream").is_err());
        assert!(check_rel("plugins/evil/plugin.json").is_ok(), "plugins 仅在声明分项时允许，见 allowed_for_sections");
        assert!(!allowed_for_sections("plugins/evil/plugin.json", &["friends".to_string()]));
        assert!(check_rel("../escape").is_err());
        assert!(check_rel("messages/char_a.json").is_ok());
        assert!(check_rel("global/models.yaml").is_ok());
    }

    #[test]
    fn import_preserves_local_key_and_skips_models() {
        let src = temp_root("src");
        seed(&src);
        let bytes = export_backup(&src).unwrap();
        let dst = temp_root("dst");
        seed(&dst);
        // 本机已有自己的 key/baseUrl 与 models.yaml
        let report = import_backup(&dst, &bytes).unwrap();
        assert!(report.skipped_models);
        let cfg = fs::read_to_string(dst.join("characters/char_a/config.yaml")).unwrap();
        assert!(cfg.contains("sk-canary"), "本机 apiKey 应保留: {}", cfg);
        let models = fs::read_to_string(dst.join("global/models.yaml")).unwrap();
        assert!(models.contains("dpapi:canarycipher"), "本机 models.yaml 不应被覆盖");
    }

    #[test]
    fn sections_encrypted_preview_and_scan_gate() {
        let root = temp_root("sections");
        seed(&root);
        fs::create_dir_all(root.join("plugins/p1")).unwrap();
        fs::write(root.join("plugins/p1/plugin.json"), r#"{"id":"p1"}"#).unwrap();
        // 只勾 friends：messages/plugins 不进包
        let only = BackupSections { friends: true, messages: false, moments_images: false, plugins: false };
        let out = export_backup_sections(&root, &only, None, true).unwrap();
        let preview = preview_backup(&out.bytes, None).unwrap();
        assert_eq!(preview["format"], "xuyu-desktop-backup");
        let dst = temp_root("sections-dst");
        import_backup(&dst, &out.bytes).unwrap();
        assert!(dst.join("characters/char_a/config.yaml").exists());
        assert!(!dst.join("messages/char_a.json").exists(), "未勾 messages 不得进包");
        assert!(!dst.join("plugins/p1/plugin.json").exists(), "未勾 plugins 不得进包");
        // 加密包：预览/导入需密码，错密码拒绝且不动数据
        let enc = export_backup_sections(&root, &BackupSections::default(), Some("backup-pass-1"), true).unwrap();
        assert!(enc.encrypted && enc.bytes.starts_with(b"XUYUENC3"));
        assert!(preview_backup(&enc.bytes, None).is_err());
        assert!(preview_backup(&enc.bytes, Some("wrong-pass")).is_err());
        let ok = preview_backup(&enc.bytes, Some("backup-pass-1")).unwrap();
        assert_eq!(ok["encrypted"], true);
        let dst2 = temp_root("enc-dst");
        import_backup_password(&dst2, &enc.bytes, Some("backup-pass-1")).unwrap();
        assert!(dst2.join("plugins/p1/plugin.json").exists(), "勾 plugins 应进包");
        let cfg = fs::read_to_string(dst2.join("characters/char_a/config.yaml")).unwrap();
        assert!(!cfg.contains("canary"), "加密包内也不得有密钥: {}", cfg);
        // 扫描门：聊天粘真密钥形态，未确认拒绝
        fs::write(root.join("messages/char_a.json"),
            r#"[{"role":"user","content":"key sk-1234567890abcdefghij"}]"#).unwrap();
        assert!(scan_export(&root, &BackupSections::default()).unwrap().has_hits());
        assert!(export_backup_sections(&root, &BackupSections::default(), None, false).is_err());
        assert!(export_backup_sections(&root, &BackupSections::default(), None, true).is_ok());
    }

    fn make_zip(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    /// A3 回归：预览阶段就拒 zip 炸弹——超大单条、条目过多、重复条目、越界路径。
    #[test]
    fn preview_enforces_same_limits_as_import() {
        let manifest = br#"{"format":"xuyu-desktop-backup","formatVersion":1}"#.to_vec();
        // 单条 65MB（全零可压得很小，声明解压大小超限）
        let bomb = make_zip(&[
            ("manifest.json", manifest.clone()),
            ("messages/big.json", vec![0u8; (MAX_ENTRY_BYTES + 1) as usize]),
        ]);
        assert!(bomb.len() < 1024 * 1024, "炸弹包本身应很小");
        let err = preview_backup(&bomb, None).unwrap_err();
        assert!(err.contains("条目过大"), "{err}");
        // 条目过多
        let many: Vec<(String, Vec<u8>)> = (0..=MAX_ENTRIES)
            .map(|i| (format!("messages/{i}.json"), b"[]".to_vec()))
            .collect();
        let mut entries: Vec<(&str, Vec<u8>)> = vec![("manifest.json", manifest.clone())];
        entries.extend(many.iter().map(|(n, d)| (n.as_str(), d.clone())));
        let err = preview_backup(&make_zip(&entries), None).unwrap_err();
        assert!(err.contains("条目过多"), "{err}");
        // 重复条目（zip 写入器允许同名时才测；不允许则跳过这一项）
        let dup = std::panic::catch_unwind(|| {
            make_zip(&[
                ("manifest.json", manifest.clone()),
                ("messages/a.json", b"[]".to_vec()),
                ("messages/a.json", b"[]".to_vec()),
            ])
        });
        if let Ok(bytes) = dup {
            let err = preview_backup(&bytes, None).unwrap_err();
            assert!(err.contains("重复条目"), "{err}");
        }
        // 越界路径预览即拒
        let escape = make_zip(&[
            ("manifest.json", manifest),
            ("../escape.txt", b"x".to_vec()),
        ]);
        assert!(preview_backup(&escape, None).is_err());
        // 正常小包预览通过
        let ok = make_zip(&[
            ("manifest.json", br#"{"format":"xuyu-desktop-backup","formatVersion":1}"#.to_vec()),
            ("messages/a.json", b"[]".to_vec()),
        ]);
        assert!(preview_backup(&ok, None).is_ok());
    }
}
