# 插件手册桌面 对齐附录（第 3 批 stage）

真源手册：同目录 `PLUGIN-DEVELOPMENT.md`（手机 1.0.27 接口冻结版原文，
1.0.28–1.0.31 未见接口面变更声明；入仓前仍须逐版核对 plugin.rs 白名单，
此项未验）。桌面共用同一手册，不另写一套；本附录只记桌面差异与对齐动作。

## 格式差异（同后缀异格式，禁止继续同名异义）

| 项 | 手机（真源） | 桌面 2.2.15 现状 | 对齐动作 |
|---|---|---|---|
| 清单文件 | `manifest.json` | `plugin.json` | 桌面改读 `manifest.json`；旧包双读过渡并标 `desktop-legacy`（stage `plugin_trust::parse_manifest`） |
| 类型字段 | `kind`: theme/prompt/emoji | `type`: theme/prompt/sticker-pack | `sticker-pack→emoji` 显式映射，未知 type 拒绝，禁止静默当 theme |
| 内容签名 | SHA-256（除 manifest 全条目） | 无 | 桌面按手机口径验签；旧包签名不认（trust 恒 unverified） |
| 信任三级 | official/verified/unverified + 官方钉扎表 | 无（author=local 仅本地标记） | 桌面内置同钉扎表（liquid-glass 1.2.2 / gold-bubbles 1.0.1），后端唯一判定，前端只展示徽标 |
| 受限模式 | 非 official 禁高风险挂点+禁自动更新；unverified 挂点全不注入 | 无挂点体系 | 桌面挂点落地时同口径；在此之前至少禁自动更新+徽标明示 |
| 市场条目 | previewUrl(https)+author+sha256+size 必填，详情先看权限再装 | registry 降级链，预览/作者不强制 | 条目校验同 stage `validate_registry_entry`，缺预览图/作者拒绝展示 |
| 详情页 | 预览图+作者+权限+信任徽标 | 插件中心已有预览雏形 | 补作者+徽标+受限说明（文案同手机 plugin-trust.ts） |

## 不变式（两端一致，写进桌面手册页）

- 插件适配项目、禁止为插件改项目；例外仅接口 bug/安全/用户点头的大版本扩接口。
- 声明式 only：无脚本/网络/任意 CSS/HTML/JS；C 能力插件用户已否决，两端不做。
- author/name 自声明与市场字段永不提升信任等级；自签名只证明未篡改，不等于官方审核。
- 改官方包内容/manifest 必须重算 signature + 官方摘要，同步 registry size/sha256 与 Release 附件。
- 插件包进市场不进项目本体（用户 2026-12-24）；发布页不出现插件市场内容（同日令）。
