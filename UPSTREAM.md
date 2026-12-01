# 上游版本与同步指南 / Upstream Tracking

## 固定的上游参考基准（M0）

| 仓库 | Remote / URL | 基准 Commit | 用途 |
|---|---|---|---|
| **Oink** | `upstream` (`https://github.com/oinkvm/oink.git`) | `3e663a654b328193cef072972d4f26e32846cd09` | 代码主干（完整历史保留在 `main` 分支） |
| **CrossDesk** | `https://github.com/kunkundi/crossdesk.git` | `cc2ca42098e8746444861beabdebfde8bba3d542` | 屏幕采集与远程桌面交互参考（不直接引入其代码库） |
| **MiniRTC** | `https://github.com/kunkundi/minirtc.git` | `eb20825de6b58335d9e5a14981efc252c6749dec` | 硬件编解码、拥塞控制与 FEC 参考（不直接引入其代码库） |

## 同步上游 Oink 的标准流程

```bash
git fetch upstream
git checkout main
git merge upstream/main
```

合并后请重点审查并保留 Together 的隔离与切断改动，典型高冲突/需核对文件：

1. **身份与网络隔离**：`packaging/identity.json`、`crates/oink-protocol/src/v1/mod.rs`（ALPN 与 mDNS）、`crates/oink-network/src/config.rs`（端口 `47490`）、`crates/oink-foundation/src/paths.rs`（数据目录）。
2. **协议快照**：`crates/oink-protocol/tests/fixtures/v1/{schema.json,manifest.json}`（`labels` 需重新对齐 Together 的 ALPN/mDNS）。
3. **联网服务开关**：`crates/oink-update/src/{lib,trust,feed}.rs`、`packaging/update-trust.json`、`apps/oink/src-tauri/src/sponsor.rs`、`apps/oink/src/App.tsx`。
4. **品牌与本地化**：`apps/oink/src-tauri/{tauri.conf.json,Info.plist,locales/native-menu.json}`、`apps/oink/src/i18n/{index.ts,problems.ts,messages/*}`、`apps/oink/src/window/AboutWindow.tsx`。

每次从上游同步后，务必复跑 M0 的 `rg` 审计命令及 `cargo test` / 前端 `vitest` / `packaging/tests`，并将变更摘要补充到 `MODIFICATIONS.md`。

## 为什么保留 `oink-*` crate 名与二进制名

1. **履行署名义务**：Oink 附加条款 §7(b) 要求保留对原项目名称的署名；保留内部 `oink-*` crate 名与模块路径是最清晰的技术署名方式。
2. **降低合并上游成本**：约 40 万行 Rust 代码中存在大量内部引用、测试夹具与构建脚本（`build-support/`、`packaging/`），保留 crate 名与内部可执行文件名可在 `git merge upstream/main` 时大幅减少无意义冲突。
3. **隔离边界清晰**：真正决定设备互认、数据存放与系统服务隔离的是 Bundle ID、ALPN、mDNS 服务名、端口、数据目录、Windows 服务名与注册表路径（这些已全部隔离）；未来新增的 Together 专属模块则统一使用 `together-*` crate 命名，与上游材料天然区分。
