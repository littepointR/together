# Together 品牌与身份隔离清单（Rebrand Inventory）

本清单记录所有产品身份、网络标识、在线服务、构建/发布配置与用户可见文案的处置状态。

## 一、已隔离 / 已修改项

| 标识类别 | 位置 | 旧值 | 新值 | 状态 |
|---|---|---|---|---|
| 产品名称 | `packaging/identity.json`、`tauri.conf.json`、`Info.plist`、`localizations.py`、`native-menu.json` | `Oink` | `Together` | 已改 |
| 主 Bundle ID 与子组件 ID | `packaging/identity.json`、全仓 Rust/Swift/ObjC/C++/PS1/Python/TS | `com.hachiwii.oink`（及 `.ui`/`.agent`/`.fileprovider`/`.files`/`.findersync`/`.auto-unlock`/`.microphone.*` 等） | `io.github.littepointr.together`（及对应后缀） | 已改 |
| 仓库与组织名 | `Cargo.toml`、`packaging/identity.json`、`packaging/update-trust.json`、前端链接、更新脚本 | `oinkvm/oink` | `littepointR/together` | 已改 |
| mDNS 服务类型 | `packaging/identity.json`、`crates/oink-protocol/src/v1/mod.rs`、`permissions.m`、`builtin.rs` | `_oink._udp` | `_together._udp` | 已改 |
| QUIC / Low ALPN | `crates/oink-protocol/src/v1/mod.rs`、`crates/oink-network/src/tls.rs` | `oink-wire/1`、`oink-low/1` | `together-wire/1`、`together-low/1` | 已改 |
| 默认监听与信标端口 | `crates/oink-network/src/config.rs`、`apps/oink/src/pairing/data.ts`、IPC 与前端/Rust 测试 | `47470` / `47471`（及 `ipc.rs` 测试区间 `47470..=47489`） | `47490` / `47491`（及 `47490..=47509`） | 已改 |
| 协议 v1 Schema 标签快照 | `crates/oink-protocol/tests/fixtures/v1/{schema.json,manifest.json}` | 旧 `quic_alpn`/`low_alpn`/`discovery_service` 字节与 `schema_sha256` | 按 Together ALPN/mDNS 更新 `labels` 与 `schema_sha256`（全部 `.hex` 向量保持冻结不变） | 已改 |
| 数据 / 缓存 / 日志目录 | `packaging/identity.json`、`crates/oink-foundation/src/paths.rs`、`uninstall.rs`、`Uninstall.swift` | `Application Support/Oink`、`Caches/com.hachiwii.oink`、`Logs/Oink`、`LOCALAPPDATA\Oink`、Linux `oink` | `Application Support/Together`、`Caches/io.github.littepointr.together`、`Logs/Together`、`LOCALAPPDATA\Together`、Linux `together` | 已改 |
| macOS 应用与 File Provider 域 | `packaging/identity.json`、`packaging/macos/*`、`crates/oink-agent/src/{backend,file_provider,update,microphone_plugin}*`、`crates/oink-clipboard/src/macos/file_provider*`、`apps/file-provider/*`、`uninstall.rs` | `Oink.app`、`oink-files`、`Oink File Provider` | `Together.app`、`together-files`、`Together File Provider` | 已改 |
| macOS 剪贴板防回环标记 | `crates/oink-foundation/src/clipboard_marker.rs`、`crates/oink-clipboard/src/formats.rs` | `com.hachiwii.oink.clip` / `com.hachiwii.oink.` | `io.github.littepointr.together.clip` / `io.github.littepointr.together.` | 已改 |
| Windows 服务、注册表与 MSI UpgradeCode | `packaging/identity.json`、`crates/oink-winsvc/*`、`crates/oink-agent/*`、`crates/oink-input/*`、`crates/oink-autostart/*`、`crates/oink-credential-provider/*`、`packaging/windows/*`、`apps/oink/src/i18n/problems.ts` | `OinkInput`、`OinkInputWindow`、`Software\Oink`、`4D39E4BE-6792-4CD6-B344-A5E95A270EA6` | `TogetherInput`、`TogetherInputWindow`、`Software\Together`、`8ADCD46F-97A0-44D8-83C3-3FD559E3E4BE` | 已改（注：Windows 原生代码与 WiX 仅做文本替换，未在 Windows 环境编译验证） |
| SignPath MSI 配置 | `.signpath/artifact-configurations/windows-msi-v1.xml` | `Oink-*-windows-x64.msi` / `application/Oink` | `Together-*-windows-x64.msi` / `application/Together` | 已改（由 `build-support/identity.py` 重新生成） |
| 在线更新配置与开关 | `packaging/update-trust.json`、`crates/oink-update/src/{lib,trust,feed}.rs` | `enabled: true`、`https://updates.oink.hachiwii.com` | `ONLINE_UPDATES_ENABLED = false`、`enabled: false`、`sources: ["https://littepointr.github.io"]`、feed 占位 `https://github.com/littepointR/together/releases` | 已改（非 `test-feed` 构建短路禁用；`trust.rs` 保留旧公钥但未启用） |
| 更新目录测试夹具 | `crates/oink-update/tests/fixtures/catalog-v2/*.manifest.json` | `"product":"com.hachiwii.oink"` | `"product":"io.github.littepointr.together"`（使用公开 RFC 8032 测试种子重新签名） | 已改 |
| 赞助网络请求与标题栏入口 | `apps/oink/src-tauri/src/sponsor.rs`、`apps/oink/src/App.tsx` | 启动请求 `https://oink.hachiwii.com/sponsor/list.json`；标题栏显示赞助按钮 | `SponsorList::start()` 直接返回 `Some(None)` 不发请求；`App.tsx` 传 `sponsor={false}` | 已改 |
| 关于页、隐私声明与前端文案 | `AboutWindow.tsx`、`PRIVACY.md`、`Onboarding.tsx`、`SettingsPage.tsx`、`i18n/index.ts`、`i18n/messages/{en,ja,ko}.ts`、`i18n/problems.ts` | `Oink` 链接与品牌文案 | 改为 `Together` 与 `littepointR/together`，关于页增加基于 Oink 与参考 CrossDesk/MiniRTC 声明；`zh-Hans` 于显示期替换产品名 | 已改 |

## 二、刻意保留项（含原因与后续计划）

| 标识 | 位置 | 当前值 | 状态 |
|---|---|---|---|
| Apple Team ID | `packaging/identity.json` (`macos.team_id`)、`apps/file-provider/Shared.swift`、`apps/audio-plugin/*.sh`、`crates/oink-agent/src/{auto_unlock/macos.rs,microphone_plugin.rs}`、`native/local-update.m` | `893V37X2CW` | **保留** · 校验脚本与签名测试要求非空且一致的 Team ID；正式发布签名时必须替换为 Together 自己的 Apple Team ID。 |
| 在线更新公钥 | `packaging/update-trust.json` (`public_key`) | `YMu4Z...` / `GXJBp...` | **保留** · 当前所有线上更新入口已短路禁用（`enabled: false` 与 `ONLINE_UPDATES_ENABLED = false`），公钥不会生效；未来启用自动更新前**必须**更换为 Together 自有 Ed25519 密钥。 |
| 上游发布基础设施中的旧域名 | `build-support/update/{feed.py,feed_site.py,mac-appcast.py,README.md}`、`build-support/update/deploy.py`（第二条目）、`packaging/tests/{test_feed_site.py,test_feed_v2.py,test_macos_content.py}`、`crates/oink-agent/src/update/online/tests.rs:552` | `updates.oink.hachiwii.com` | **保留** · 属于上游 Oink GitHub Pages 发布流工具与负向/手动网络测试夹具，Together 不启用该发布站，保留以维持上游构建测试兼容。 |
| 赞助解析器单元测试夹具 | `apps/oink/src-tauri/src/sponsor.rs`（`#[cfg_attr(not(test), allow(dead_code))] const URL` 及 `mod tests`）、`apps/oink/src-tauri/tests/fixtures/sponsor-manifest.json` | `https://oink.hachiwii.com/sponsor/...` | **保留** · 运行时 `SponsorList::start()` 已切断所有网络请求；保留仅用于校验解析与安全策略单元测试。 |
| 协议 v1 hex 夹具中的偶然子串 | `crates/oink-protocol/tests/fixtures/v1/{dto-Representation-url-mac.hex,manifest.json}` | `6874747073`（ASCII `https` 的十六进制编码恰好包含 `47470`） | **保留** · 并非端口号 `47470`，而是 `https` 字节编码的偶然子串，属于冻结协议夹具。 |
| Windows 剪贴板格式名前缀 | `crates/oink-foundation/src/clipboard_marker.rs` (`MARKER_WINDOWS = "Oink Clip"`) | `Oink Clip` | **保留** · 暂不改变 Windows 剪贴板内部格式名，避免跨版本剪贴板解析测试改动过大（待后续评估是否改为 `Together Clip`）。 |
| 电源断言自过滤二进制名 | `crates/oink-input/src/power.rs`、`crates/oink-winsvc/src/platform/power.rs` | `oink` / `oink-agent` / `oink-service` | **保留** · 仅用于过滤本产品自身电源断言，同机误匹配只会导致忽略关联电源持锁，方向无害；待二进制改名时同步调整。 |
| 虚拟麦克风驱动显示名 | `apps/audio-plugin/src/Driver.cpp`、`Info.plist.in`、`crates/oink-audio/src/microphone/{capture,macos}.rs`、`apps/oink/src/settings/VirtualMicrophone.tsx` | `Oink Microphone` / `OinkMicrophone` | **保留** · 不改名驱动硬件显示名称与 `.driver` 内部二进制（Bundle ID 与 Device UIDs 已隔离为 `io.github.littepointr.together.microphone.*`）。 |
| Crate 名、二进制名与环境变量 | 全仓 `crates/oink-*`、`oink` / `oink-agent` / `oink-backend` 等可执行文件名、`OINK_*` 环境变量、`packaging/identity.json` (`binaries.*`, `metadata_file`, `app_group_key`, `file_provider_bundle/class`) | `oink-*`、`OinkFileProvider`、`OinkAppGroup`、`OINK_HOME` 等 | **保留** · 保留上游 crate 与符号名以履行署名义务并降低 `upstream` 合并冲突；新开发模块统一采用 `together-*` 前缀。 |
| Wordmark 文本与 Rust/ObjC 用户可见文案 | `apps/oink/src/window/AboutWindow.tsx` 中的 `Wordmark`、托盘菜单与对话框（`native_menu.rs`、`native_controls.rs`、`startup-alert.m`、`app.rs`、`shell.rs`、`crates/oink-agent`、错误提示等） | 原手绘 `oink` 词标路径与用户可见 `"Oink"` 字符串 | 已改（`Wordmark` 改为 SVG 文本 `Together`；Rust/ObjC 用户可见字符串与 `native_menu` 回归测试已更新为 `Together`；`zh-Hans` 源 key 仍在显示期由 `i18n/index.ts` 替换） |
| 应用图标原画资源 | `apps/oink/src-tauri/icons/*`（`appicon-macos.svg`、`appicon-windows.svg`、`icon.icns`、`icon.ico`、PNG 图标集） | 原 Oink 图标图形 | **保留** · 替换需重绘图标并同步重新生成 `.icns`/`.ico` 及第三方/自有资源清单（`licenses/native-inventory.json`），留待后续独立视觉改版。 |
| 钥匙串标签、音频聚合设备与输入/防回环内部标识 | `crates/oink-agent/src/auto_unlock/macos.rs`（`Oink local auto-unlock`）、`crates/oink-audio/native/macos.m`（`Oink system audio` 等聚合设备名）、`crates/oink-input`（电源/活动断言名、`b"Oink"` FourCC、Win32 类名）、`crates/oink-clipboard/src/formats.rs`（`starts_with("Oink")`）、`placeholders.rs`（`.Oink-prepared-*`）、`crash_report.rs` | `Oink*` 内部识别符号 | **保留** · 钥匙串匹配、跨进程/剪贴板回环过滤、崩溃归因及占位目录依赖精确标识匹配，保持稳定以避免破坏既有状态与测试。 |
| Windows 服务、安装路径与运行标识 | `crates/oink-winsvc/*`、`crates/oink-autostart/src/windows.rs`、`windows_permissions/native.rs`、`crates/oink-input/src/windows/mouse_keys.rs`、`crates/oink-audio/src/windows.rs`、`crates/oink-agent/src/paste_file.rs`、`crates/oink-credential-provider/ipc.hpp`、`packaging/windows/*` | `Program Files\Oink`、`ProgramData\Oink`、`VALUE_NAME = w!("Oink")`、防火墙规则名、管道/事件/互斥体、任务名与 Credential Provider / PasteMenu CLSID | 已改为 `Together` 与独立 GUID/内核对象名（允许与已安装的原版 `Oink` 共存；`oink-agent/src/ipc/transport/windows.rs`、`instance.rs` 等跨进程本地测试管道/窗口类名仍保留） |
| 第三方组件名称 | `apps/oink/src/` 中的 `OinkProvider`、`useOink`、`oink-ui` | `oink-ui` npm 包导出符号 | **保留** · 上游 UI 组件库导出标识符。 |
| 本机开发环境备注 | `package.json` (`engines` 24.14.1) vs 本机 Node `v24.12.0` / npm `11.7.0` | `.npmrc` (`engine-strict=true`) | **保留** · 不改上游 `engines`/`.npmrc`，执行 npm 脚本时使用 `--engine-strict=false`。 |
