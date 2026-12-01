# AGENTS.md — Together 开发约定

本仓库基于 Oink fork 而来，正从 M0 向跨设备屏幕投射与任务切换式切换器（M1–M6）演进。后续 Agent 在本仓库工作时请遵守以下约定：

1. **新增 Crate 命名**
   - 所有 Together 原创或移植实现的新 crate 统一放在 `crates/together-*`（如 `together-capture`、`together-codec`、`together-video`），与保留的上游 `oink-*` crate 明确区分。
   - 不要重命名现有的 `oink-*` crate 或内部二进制名（原因见 [UPSTREAM.md](UPSTREAM.md)）。

2. **移植规范与许可证头**
   - 参考或移植 CrossDesk / MiniRTC 代码时，**必须**先阅读 [docs/together/LICENSING.md](docs/together/LICENSING.md)。
   - 新文件一律使用 `SPDX-License-Identifier: GPL-3.0-only`；凡移植自 CrossDesk 或 MiniRTC 的代码必须在文件顶部添加规定的来源/版权/原许可证头，并在 [ACKNOWLEDGEMENTS.md](ACKNOWLEDGEMENTS.md) 登记具体路径。
   - **禁止移植** MiniRTC 中受 NVIDIA SDK EULA 约束的 `nvcodec` sample 代码；涉及 WebRTC 派生代码必须保留 BSD 与 PATENTS 声明。

3. **禁止破坏隔离边界与开启上游服务**
   - 不得恢复 `com.hachiwii.oink`、`_oink._udp`、`oink-wire/1`、`oink-low/1`、`47470` 或上游在线更新/赞助/遥测地址。
   - 在与已安装 `Oink.app` 同一台 Mac 上做端到端或输入捕获测试前，先退出 `Oink.app`，以免 Event Tap 冲突。

4. **Git 操作约束**
   - 仅在本地提交（commit），**不要执行 `git push`**，除非用户明确要求。

5. **前端环境说明**
   - 本地若未安装精确的 `24.14.1` Node 版本，使用 Node 24（如 `~/.nvm/versions/node/v24.12.0/bin`）并加 `--engine-strict=false` 执行 npm 命令，不要修改 `.npmrc` 或 `package.json` 的 `engines`。
