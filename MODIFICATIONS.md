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
