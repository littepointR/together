# 修改记录 / Modifications

依据 **GNU GPL v3 第 5(a) 条** 与上游 Oink [附加条款](LICENSE-ADDITIONAL-TERMS.md) **第 7(c) 条**，本文件记录 Together 相对于上游 Oink（commit `3e663a654b328193cef072972d4f26e32846cd09`）所作的修改。

> Together 是基于 Oink 修改的衍生项目，并非 Oink 官方产品。

## 2026-12-01（M0：Fork、身份隔离、切断联网服务与文档）

1. **隔离应用与构建身份（`packaging/identity.json` 及关联脚本/源码）**
   - 产品名称改为 `Together`，主 Bundle ID 改为 `io.github.littepointr.together`（UI/Agent/FileProvider/AudioPlugin/App Group 等子标识同步替换前缀）。
   - mDNS 发现服务名改为 `_together._udp`，QUIC ALPN 改为 `together-wire/1` 与 `together-low/1`，默认传输端口由 `47470`/`47471` 改为 `47490`/`47491`。
   - 数据、缓存与日志目录改为 `Together` / `together` / `io.github.littepointr.together`；macOS 卸载与安装包校验路径由 `Oink.app` 改为 `Together.app`，File Provider 域改为 `together-files`；Windows 服务名改为 `TogetherInput`、注册表根改为 `Software\Together`、生成新的 MSI UpgradeCode `8ADCD46F-97A0-44D8-83C3-3FD559E3E4BE`。
   - 同步更新 `.signpath/artifact-configurations/windows-msi-v1.xml`、`crates/oink-protocol/tests/fixtures/v1/{schema.json,manifest.json}` 中的协议标签与校验摘要，并使用公开 RFC 8032 测试密钥重签 `crates/oink-update/tests/fixtures/catalog-v2/` 测试夹具中的 `product` 字段。
   - 保留 `oink-*` crate 名、二进制名、Windows 剪贴板格式名前缀、`team_id` (`893V37X2CW`) 与代码内部符号名，原因详见 [docs/together/rebrand-inventory.md](docs/together/rebrand-inventory.md)。

2. **切断上游在线服务**
   - `crates/oink-update/src/lib.rs` 新增 `ONLINE_UPDATES_ENABLED = false`，并在 `crates/oink-update/src/trust.rs` 的 `mac_enabled()` 与 `compiled()` 非 `test-feed` 路径短路返回禁用/`NotConfigured`。
   - `packaging/update-trust.json` 将 `windows[0].enabled` 与 `mac.enabled` 设为 `false`，`repository` 改为 `littepointR/together`，`sources` 改为 `["https://littepointr.github.io"]`；保留的旧公钥处于未启用状态（将来若启用在线更新，**必须**替换为 Together 自己的 Ed25519 密钥对）。
   - `crates/oink-update/src/feed.rs` 将默认 origin 占位符改为 `https://github.com/littepointR/together/releases`。
   - `apps/oink/src-tauri/src/sponsor.rs` 的 `SponsorList::start()` 改为直接写入 `Some(None)`，不再发起任何网络请求；`apps/oink/src/App.tsx` 向 `<PromoArea>` 传入 `sponsor={false}` 隐藏上游赞助按钮。
   - 确认 `crates/oink-telemetry/src/transport.rs` 无硬编码 DSN，默认不上报任何崩溃或性能数据。

3. **用户可见品牌与隐私/关于界面**
   - 更新根目录 `Cargo.toml` 的 `repository`、`apps/oink/src-tauri/tauri.conf.json`、`apps/oink/src-tauri/Info.plist`、`packaging/macos/localizations.py`、`apps/oink/src-tauri/locales/native-menu.json`、`apps/oink/src/i18n/problems.ts`。
   - 在 `apps/oink/src/i18n/messages/{en,ja,ko}.ts` 仅更新翻译取值中的产品名为 `Together`（保留全部上游 key 与 `Oink Microphone` 驱动显示名不变），并在 `apps/oink/src/i18n/index.ts` 对 `zh-Hans` 做显示期产品名替换（保留关于页"基于 Oink 修改"声明原文）。
   - 更新 `apps/oink/src/window/AboutWindow.tsx` 仓库链接、版权声明与新增声明（"基于 Oink 修改，并非 Oink 官方产品；参考了 CrossDesk 与 MiniRTC" + 上游链接按钮）。
   - 改写 `PRIVACY.md` 并更新 `Onboarding.tsx`、`SettingsPage.tsx`、`UpdatePreferences.tsx`、`StartupPanel.tsx`、`Upgrade.tsx`、`PromoArea.tsx` 中的项目/发布/隐私链接。

4. **致谢、许可证与设计文档**
   - 将原 Oink README 归档至 `docs/upstream/oink/`；新增 `README.md`、`README.en.md`、`ACKNOWLEDGEMENTS.md`、`MODIFICATIONS.md`、`UPSTREAM.md`、`AGENTS.md` 及 `docs/together/{LICENSING,rebrand-inventory,ARCHITECTURE,ROADMAP}.md`，并在 `NOTICE` 顶部补充衍生声明。

## 2026-12-01（M1–M6：低延迟屏幕投射、统一输入传送门、任务切换器、Windows 对等与虚拟显示器）

1. **新增 Together 原生媒体与虚拟显示器 Crates（`crates/together-*`）**
   - `crates/together-media`：零拷贝帧描述符、NV12/BGRA 缓冲池、`FrameTiming` 时延埋点。
   - `crates/together-capture`：macOS ScreenCaptureKit（支持显示器与 `SCContentFilter` 单窗口采集、TCC 安全的 `CGWindowListCopyWindowInfo` 窗口枚举与激活）及 Windows WGC（含单窗口 `CreateForWindow`）+ DXGI Desktop Duplication 回退。
   - `crates/together-codec`：macOS VideoToolbox（低延迟 `VTCompressionSession` / `VTDecompressionSession`）及 Windows Media Foundation 硬件 MFT 低延迟 H.264 编解码器。
   - `crates/together-render`：macOS `winit` + Metal `CAMetalLayer` 与 Windows Win32 Per-Monitor-V2 + D3D11 `VideoProcessor` `SwapChain` 独立投影窗口渲染器，并向 `oink-agent` 暴露实时 `WindowGeometry`。
   - `crates/together-loopback`：本机零网络回环端到端演示工具与延迟验证基线。
   - `crates/together-video`：基于 Oink QUIC 可靠流与非阻塞数据报/发送队列的流式编排（H.264 分片/重组、动态码率退避、`<= 12 KiB` 低帧率 JPEG 实况缩略图编码/解码与远端窗口协调）。
   - `crates/together-virtual-display`：无显示器扩展（Headless Virtual Display）控制层——macOS `CGVirtualDisplay` 运行时创建/热插拔卸载，Windows `\\.\TogetherIddCx` IddCx 驱动控制面与支持探测。

2. **扩展协议、空间模型、输入路由与顶层 HUD（保留全部 `oink-*` crate 名）**
   - `crates/oink-protocol`：在 `v1` 协议新增 `StreamKind::Video = 16`（`V0`）及 `"together.video/1"`、`together.video.thumbnails/1`、`together.windows/1` 消息（`0x1400..=0x140c`）与测试夹具。
   - `crates/oink-display` & `crates/oink-routing`：新增 `portal` 统一输入映射、"窗口即传送门"跨空间指针进出（含全屏边界锁定）、单一 `I0` 通道防双倍事件约束，以及 `Ctrl+Alt+Tab` 按住循环 / 松开提交 / `Shift` 反向 / `Escape` 取消状态机。
   - `crates/oink-locator`：新增平台顶层跨设备任务切换器原生 HUD（macOS `NSPanel` / Windows Layered `Popup`）。
   - `crates/oink-agent`：集成 `video` / `switcher` / `virtual_display` 模块、JSON-RPC/CLI/UI API 与双节点真实 QUIC 集成测试。

3. **桌面前端与文档（`apps/oink` & `docs/together/`）**
   - `apps/oink` 接入设备卡片"查看屏幕"、投射全屏/缩放切换、`TaskSwitcherOverlay` 实况缩略图与远端窗口卡片、虚拟显示器开关与分辨率管理及多语言文案。
   - 新增 `docs/together/{M1-LOOPBACK,M2-STREAMING,M3-PORTAL-INPUT,M4-TASK-SWITCHER,M5-WINDOWS,M6-VIRTUAL-DISPLAY-AND-WINDOWS}.md` 设计与验证文档，并同步更新 `ACKNOWLEDGEMENTS.md`。
