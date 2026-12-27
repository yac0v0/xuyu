//! 插件信任三级/预览图作者对齐（手机 plugin.rs + plugin-trust.ts 同口径）：
//! - official：完整性签名有效且官方摘要命中内置钉扎表（author/name 自声明
//!   与市场字段永不提升等级）；verified：内容完整性校验通过非官方（哈希可重算，不是作者签名，徽标不得称已签名）；unverified：未签名/
//!   签名无效/落盘篡改。非 official 一律受限：禁高风险挂点、禁自动/批量
//!   更新；unverified 全部挂点不注入。手动逐包安装/更新仍允许。
//! - 内容签名 = SHA-256(按名排序的「名字+0+内容+0」拼接，不含 manifest.json)。
//! - 桌面旧格式 plugin.json+type 与手机 manifest.json+kind 同后缀 .xuyu-plugin
//!   异格式（方案第 0 批待定版）：本模块双读并标注 format，禁止同名异义静默
//!   互装——桌面包在手机口径下 trust 恒 unverified 且 kind 映射须显式。
//! - 市场条目必须有预览图（https）+ 作者，详情先看权限再装（用户 2026-12-24）。
use serde::{Deserialize, Serialize};
use sha2::Digest;

pub fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

/// 官方钉扎表：与手机 1.0.31 同表（liquid-glass 1.2.2 / gold-bubbles 1.0.1）。
/// 改包内容/manifest 必须重算 signature + 摘要并同步 registry 与 Release。
pub const OFFICIAL_SIGNATURE_PINS: &[&str] = &[
    "2fca02da251ff717c50ce4df7c9c64328c1fd8f4d9dcecedf836a25b078dfce5",
    "43a262a16817678ce830f17d25786b8ac81dc4e978068dd58a67f0ac56970da3",
];

pub const HIGH_RISK_SLOTS: [&str; 6] = [
    "tabbar.slot",
    "topbar.slot",
    "message.actions",
    "settings.plugins",
    "market.theme-packs",
    "market.prompt-packs",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginTrust {
    Official,
    Verified,
    Unverified,
}
impl PluginTrust {
    pub fn badge(&self) -> &'static str {
        match self {
            Self::Official => "官方",
            Self::Verified => "完整性校验 · 受限",
            Self::Unverified => "未签名 · 受限",
        }
    }
    pub fn restricted(&self) -> bool {
        *self != Self::Official
    }
    pub fn auto_update_allowed(&self) -> bool {
        *self == Self::Official
    }
    pub fn slot_allowed(&self, slot: &str) -> bool {
        match self {
            Self::Official => true,
            Self::Verified => !HIGH_RISK_SLOTS.contains(&slot),
            Self::Unverified => false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginUiEntry {
    pub slot: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub action: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginVariant {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub asset: String,
    #[serde(default)]
    pub text_color: String,
}

/// 手机口径 manifest（manifest.json + kind）。桌面 plugin.json+type 经
/// `parse_manifest` 映射进来并标 format="desktop-legacy"。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifest {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub ui: Vec<PluginUiEntry>,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub variants: Vec<PluginVariant>,
    /// "mobile" | "desktop-legacy"，不进官方摘要（摘要字段集与手机一致）。
    #[serde(skip)]
    pub format: String,
}

/// 双格式解析：先认 manifest.json（手机），再认 plugin.json（桌面旧）。
/// 桌面 type→kind 映射：theme→theme、prompt→prompt、sticker-pack→emoji；
/// 未知 type 保留原值并由校验拒绝，禁止静默当 theme 装。
pub fn parse_manifest(entries: &[(String, Vec<u8>)]) -> Result<PluginManifest, String> {
    if let Some((_, data)) = entries.iter().find(|(n, _)| n == "manifest.json") {
        let mut m: PluginManifest =
            serde_json::from_slice(data).map_err(|e| format!("manifest.json 解析失败: {e}"))?;
        m.format = "mobile".into();
        return Ok(m);
    }
    if let Some((_, data)) = entries.iter().find(|(n, _)| n == "plugin.json") {
        let v: serde_json::Value =
            serde_json::from_slice(data).map_err(|e| format!("plugin.json 解析失败: {e}"))?;
        let get = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let kind = match get("type").as_str() {
            "theme" => "theme",
            "prompt" => "prompt",
            "sticker-pack" | "sticker" | "emoji" => "emoji",
            other => other,
        }
        .to_string();
        return Ok(PluginManifest {
            id: get("id"),
            name: get("name"),
            version: get("version"),
            kind,
            author: get("author"),
            description: get("description"),
            signature: get("signature"),
            format: "desktop-legacy".into(),
            ..Default::default()
        });
    }
    Err("插件包缺 manifest.json / plugin.json".into())
}

pub fn package_signature(entries: &[(String, Vec<u8>)]) -> String {
    let mut items: Vec<&(String, Vec<u8>)> =
        entries.iter().filter(|(n, _)| n != "manifest.json").collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let mut h = sha2::Sha256::new();
    for (name, data) in items {
        h.update(name.as_bytes());
        h.update([0u8]);
        h.update(data);
        h.update([0u8]);
    }
    hex(&h.finalize())
}

pub fn verify_signature(manifest: &PluginManifest, entries: &[(String, Vec<u8>)]) -> bool {
    // 桌面旧包签名口径未与手机对齐前不认签名（防同名异义误判 verified）。
    manifest.format == "mobile"
        && !manifest.signature.is_empty()
        && manifest.signature == package_signature(entries)
}

/// 官方摘要：字段集/分隔与手机 official_digest 逐字一致。
pub fn official_digest(m: &PluginManifest) -> String {
    let mut h = sha2::Sha256::new();
    fn field(h: &mut sha2::Sha256, v: &str) {
        h.update(v.as_bytes());
        h.update([0u8]);
    }
    for v in [&m.id, &m.name, &m.version, &m.kind, &m.author, &m.description, &m.scope, &m.signature] {
        field(&mut h, v);
    }
    for p in &m.permissions {
        field(&mut h, p);
    }
    h.update([1u8]);
    for e in &m.ui {
        for v in [&e.slot, &e.label, &e.icon, &e.action] {
            field(&mut h, v);
        }
    }
    h.update([2u8]);
    for v in &m.variants {
        for f in [&v.id, &v.name, &v.asset, &v.text_color] {
            field(&mut h, f);
        }
    }
    hex(&h.finalize())
}

pub fn classify_trust(manifest: &PluginManifest, signature_valid: bool) -> PluginTrust {
    classify_trust_with_pins(manifest, signature_valid, OFFICIAL_SIGNATURE_PINS)
}

pub fn classify_trust_with_pins(m: &PluginManifest, signature_valid: bool, pins: &[&str]) -> PluginTrust {
    if !signature_valid {
        return PluginTrust::Unverified;
    }
    if pins.contains(&official_digest(m).as_str()) {
        PluginTrust::Official
    } else {
        PluginTrust::Verified
    }
}

pub fn blocked_slots(m: &PluginManifest, trust: PluginTrust) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in &m.ui {
        if !trust.slot_allowed(&e.slot) && !out.contains(&e.slot) {
            out.push(e.slot.clone());
        }
    }
    out
}

/// 市场 registry 条目校验：预览图（https）+ 作者必填，sha256/size 必填，
/// kind 只认 theme/prompt/emoji。缺预览图/作者整条拒绝上架展示。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryEntry {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub download_url: String,
    #[serde(default)]
    pub preview_url: String,
    #[serde(default)]
    pub sha256: String,
}

pub fn validate_registry_entry(e: &RegistryEntry) -> Result<(), String> {
    if e.id.is_empty() || e.name.is_empty() || e.version.is_empty() {
        return Err(format!("registry 条目缺 id/name/version：{}", e.id));
    }
    if !["theme", "prompt", "emoji"].contains(&e.kind.as_str()) {
        return Err(format!("registry 条目 {} kind 非法：{}", e.id, e.kind));
    }
    if e.author.trim().is_empty() {
        return Err(format!("registry 条目 {} 缺作者，拒绝展示", e.id));
    }
    if !e.preview_url.starts_with("https://") {
        return Err(format!("registry 条目 {} 缺 https 预览图，拒绝展示", e.id));
    }
    if !e.download_url.starts_with("https://") || e.size == 0 {
        return Err(format!("registry 条目 {} 下载地址/大小非法", e.id));
    }
    if e.sha256.len() != 64 || !e.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("registry 条目 {} sha256 非法", e.id));
    }
    Ok(())
}

/// 详情页展示模型：预览图+作者+权限+信任徽标，装前先看（两端同口径）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDetailView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: String,
    pub author: String,
    pub preview_url: String,
    pub permissions: Vec<String>,
    pub trust: PluginTrust,
    pub trust_badge: &'static str,
    pub restricted: bool,
    pub auto_update_allowed: bool,
    pub blocked_slots: Vec<String>,
}

pub fn detail_view(entry: &RegistryEntry, manifest: &PluginManifest, entries: &[(String, Vec<u8>)]) -> PluginDetailView {
    let trust = classify_from_entries(manifest, entries);
    PluginDetailView {
        id: entry.id.clone(),
        name: entry.name.clone(),
        version: entry.version.clone(),
        kind: entry.kind.clone(),
        author: entry.author.clone(),
        preview_url: entry.preview_url.clone(),
        permissions: entry.permissions.clone(),
        trust,
        trust_badge: trust.badge(),
        restricted: trust.restricted(),
        auto_update_allowed: trust.auto_update_allowed(),
        blocked_slots: blocked_slots(manifest, trust),
    }
}

/// 信任判定入口：内部重算签名，调用方不传 bool（防传错越级，审计 P1-1）。
pub fn classify_from_entries(manifest: &PluginManifest, entries: &[(String, Vec<u8>)]) -> PluginTrust {
    classify_trust(manifest, verify_signature(manifest, entries))
}

/// registry 条目与包内 manifest 对账（审计 P1-2）：id/version/kind/author
/// 不一致整包拒绝，防市场条目冒充作者挂任意包。桌面旧包 kind 映射后比对。
pub fn validate_registry_matches_manifest(e: &RegistryEntry, m: &PluginManifest) -> Result<(), String> {
    if e.id != m.id || e.version != m.version || e.kind != m.kind {
        return Err(format!(
            "市场条目与插件包不一致（条目 {}/{}/{}，包内 {}/{}/{}），拒绝安装",
            e.id, e.version, e.kind, m.id, m.version, m.kind));
    }
    if !m.author.trim().is_empty() && e.author.trim() != m.author.trim() {
        return Err(format!("市场条目作者与插件包作者不一致（{} ≠ {}），拒绝安装", e.author, m.author));
    }
    Ok(())
}

/// 下载字节与 registry 条目对账：sha256+size 不符拒装。
pub fn verify_download(entry: &RegistryEntry, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() as u64 != entry.size {
        return Err(format!("插件包大小与市场条目不符（{} ≠ {}），拒绝安装", bytes.len(), entry.size));
    }
    if hex(&sha2::Sha256::digest(bytes)) != entry.sha256.to_ascii_lowercase() {
        return Err("插件包 sha256 与市场条目不符，拒绝安装".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(format: &str) -> PluginManifest {
        PluginManifest { id: "p1".into(), name: "包".into(), version: "1.0.0".into(),
            kind: "theme".into(), author: "作者甲".into(), format: format.into(), ..Default::default() }
    }

    #[test]
    fn trust_levels_and_badge_wording() {
        let entries = vec![("manifest.json".to_string(), b"{}".to_vec()),
                           ("theme.json".to_string(), b"{}".to_vec())];
        let mut m = manifest("mobile");
        assert_eq!(classify_from_entries(&m, &entries), PluginTrust::Unverified);
        m.signature = package_signature(&entries);
        assert_eq!(classify_from_entries(&m, &entries), PluginTrust::Verified);
        assert_eq!(PluginTrust::Verified.badge(), "完整性校验 · 受限");
        assert!(!PluginTrust::Verified.auto_update_allowed());
        assert!(!PluginTrust::Verified.slot_allowed("message.actions"));
        assert!(!PluginTrust::Unverified.slot_allowed("chat.bubble"));
        // 官方钉扎：摘要命中才 official
        let pin = official_digest(&m);
        assert_eq!(classify_trust_with_pins(&m, true, &[&pin]), PluginTrust::Official);
        // 桌面旧包签名不认
        let mut legacy = manifest("desktop-legacy");
        legacy.signature = package_signature(&entries);
        assert_eq!(classify_from_entries(&legacy, &entries), PluginTrust::Unverified);
    }

    #[test]
    fn parse_dual_format_and_registry_checks() {
        let desktop = vec![("plugin.json".to_string(),
            r#"{"id":"d1","name":"old","version":"1","type":"sticker-pack","author":"a"}"#.as_bytes().to_vec())];
        let m = parse_manifest(&desktop).unwrap();
        assert_eq!((m.format.as_str(), m.kind.as_str()), ("desktop-legacy", "emoji"));
        let entry = RegistryEntry { id: "p1".into(), name: "包".into(), version: "1.0.0".into(),
            kind: "theme".into(), author: "作者甲".into(), description: String::new(),
            permissions: vec![], size: 3, download_url: "https://x.example/p.zip".into(),
            preview_url: "https://x.example/p.png".into(),
            sha256: hex(&sha2::Sha256::digest(b"abc")) };
        validate_registry_entry(&entry).unwrap();
        validate_registry_matches_manifest(&entry, &manifest("mobile")).unwrap();
        verify_download(&entry, b"abc").unwrap();
        assert!(verify_download(&entry, b"abd").is_err());
        let mut bad = entry.clone(); bad.author = "冒充者".into();
        assert!(validate_registry_matches_manifest(&bad, &manifest("mobile")).is_err());
        let mut no_preview = entry.clone(); no_preview.preview_url = String::new();
        assert!(validate_registry_entry(&no_preview).is_err());
    }
}
