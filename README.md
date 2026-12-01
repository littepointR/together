# Together

**多台电脑像一台：键鼠共享 + 屏幕投射 + 任务切换式切换显示。**

Together 基于 [Oink](https://github.com/oinkvm/oink)（P2P 跨平台软件 KVM）深度演化而来，并参考 [CrossDesk](https://github.com/kunkundi/crossdesk) 与 [MiniRTC](https://github.com/kunkundi/minirtc) 的屏幕采集、硬件编解码与低延迟实时传输设计，旨在将多台 macOS 与 Windows 设备融合成一套统一的工作空间。

> [!IMPORTANT]
> Together 是基于 Oink 修改的独立衍生开源项目，**并非 Oink 官方产品**，与 Oink 原作者及团队没有官方隶属关系。

## 当前状态（M0）

目前仓库处于 **M0（Fork 与隔离基线）** 阶段：

- 功能上等同于 Oink v0.3.7 的局域网键鼠、触摸板、剪贴板、文件拖拽与音频共享，已完成运行期身份隔离（Bundle ID、mDNS 服务名 `_together._udp`、ALPN `together-wire/1` 与 `together-low/1`、默认端口 `47490`、数据与日志目录、Windows 服务与注册表标识），可与本机或局域网中的原版 Oink 共存而不冲突。
- 已切断上游在线自动更新、赞助拉取与默认遥测上报通道。
- 视频屏幕投射与跨设备任务切换器将在 **M1–M6** 逐步实现，详见 [架构设计](docs/together/ARCHITECTURE.md) 与 [开发路线图](docs/together/ROADMAP.md)。

## 文档导航

- [英文说明 (README.en.md)](README.en.md)
- [系统架构设计](docs/together/ARCHITECTURE.md)
- [开发路线图](docs/together/ROADMAP.md)
- [许可证与移植规范](docs/together/LICENSING.md)
- [品牌与标识隔离清单](docs/together/rebrand-inventory.md)
- [上游版本与同步指南](UPSTREAM.md)
- [修改记录](MODIFICATIONS.md)
- [致谢](ACKNOWLEDGEMENTS.md)
- [Oink 原版文档存档](docs/upstream/oink/README.zh-CN.md)

## 从源码构建与测试

依赖环境：

- Rust 工具链：由 [rust-toolchain.toml](rust-toolchain.toml) 锁定（`1.99.0`，含 `rustfmt`、`clippy`）
- Node.js 与 npm：参考 [package.json](package.json)（`engines` 为 Node `24.14.1` / npm `11.11.0`；若本机小版本不同可使用 `--engine-strict=false`）
- macOS 14.2+ 或 Windows 10 (1809+) / Windows 11

常用检查命令：

```bash
# Rust 工作区检查与核心单元测试
cargo check --workspace --all-targets
cargo test -p oink-protocol -p oink-network -p oink-foundation -p oink-update -p oink-routing -p oink-display -p oink-autostart

# 前端依赖、类型检查与单元测试
npm ci --engine-strict=false
npm run -w apps/oink typecheck
npm run -w apps/oink test

# 打包与身份校验测试（Python）
python3 -m unittest discover -s packaging/tests -p 'test_macos_content.py' -v
```

> 提示：在同一台 Mac 上测试运行 Together 前，请先退出可能正在运行的原版 `Oink.app`，避免系统级输入捕获（Event Tap）相互竞争。

## 致谢

- **[Oink](https://github.com/oinkvm/oink)**（by Hachiwii）：本项目的代码主干，提供了高质量的 P2P 组网、输入状态机、布局模型、跨设备剪贴板/文件拖拽与音频传输实现。
- **[CrossDesk](https://github.com/kunkundi/crossdesk)**（by kunkundi）：为屏幕采集（ScreenCaptureKit / WGC / DXGI）与远程桌面窗口交互体验提供了重要参考。
- **[MiniRTC](https://github.com/kunkundi/minirtc)**（by kunkundi）：为低延迟硬件编解码（VideoToolbox / Media Foundation）、拥塞控制与前向纠错提供了重要参考。
- **[oink-ui](https://github.com/oinkvm/oink-ui)**：桌面端界面组件库。

完整版本记录与致谢细节见 [ACKNOWLEDGEMENTS.md](ACKNOWLEDGEMENTS.md)。

## 许可证

Together 新增与修改部分以 [GPL-3.0-only](LICENSE) 发布，并继续遵守上游 Oink 的 [附加条款](LICENSE-ADDITIONAL-TERMS.md)（保留署名、显著标明修改、不使用 Oink 名义推广衍生产品）。第三方依赖声明见 [NOTICE](NOTICE) 与 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。
