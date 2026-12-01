# Together 开发路线图（Roadmap）

| 里程碑 | 目标与交付物 | 关键验证标准 |
|---|---|---|
| **M0（已完成）** | **Fork 建库、身份隔离与文档基线**<br>• 保留完整 Oink 上游历史建立独立仓库<br>• 全仓隔离 Bundle ID、ALPN、mDNS、端口、数据目录与 Windows 服务标识<br>• 切断上游在线更新/赞助/默认遥测<br>• 完成致谢、许可证移植规范、Inventory、架构与路线图文档 | • 与原版 `Oink.app` 同机/同网完全隔离<br>• Rust `check`/`test`/`clippy`、前端 `typecheck`/`vitest`、Python 打包校验全部通过<br>• 残留标识 `rg` 审计可逐条解释 |
| **M1（已完成）** | **macOS 本地回环管线**<br>• 新增 `together-media`、`together-capture`（ScreenCaptureKit）、`together-codec`（VideoToolbox H.264 硬编解码）、`together-render`（`AVSampleBufferDisplayLayer` 原生窗口）与 `together-loopback` 压测 CLI<br>• 完成合成源 1080p60 / 2560×1664@60 与带窗本地采集-编码-解码-渲染链路闭环实测（详见 [M1-LOOPBACK.md](M1-LOOPBACK.md)） | • 本地 1080p/60fps（pipeline p95 `9.07 ms`）与 Retina `2560×1664`/60fps（pipeline p95 `11.95 ms`）零丢帧稳定运行，RSS 增长 ≤ 0.6 MB<br>• `ScreenCaptureKit` 真实录屏需用户在终端授权限后按指南手工验证 |
| **M2** | **跨设备局域网视频传输（macOS ↔ macOS）**<br>• 新建 `together-video` 会话与流控，在 `oink-protocol` v1 扩展 `Video*` 消息<br>• 复用 Oink QUIC 链路在两台 Mac 间推流<br>• 设备卡片新增"查看屏幕"入口打开原生视频窗口 | • 两台 Mac 经现有配对/组网发现即可查看远端屏幕<br>• 网络波动时支持 IDR 请求与码率自适应 |
| **M3** | **投射模式统一输入（窗口即传送门）**<br>• 将投射窗口接入 `oink-display` 布局模型与 `oink-routing` 状态机<br>• 窗口内坐标映射到远端屏幕，支持全屏/窗口化无缝捕获、释放与逃生键 | • 光标划入或聚焦投射窗口后键鼠直接操控远端（仅走 Oink `I0` 通道，无双通道冲突）<br>• 剪贴板/音频/拖拽保持正常工作 |
| **M4** | **任务切换式切换器（Task Switcher）**<br>• 基于 `oink-routing::hotkey` 与 `oink-locator` 构建全局快捷切换面板与低帧率缩略图预览<br>• 物理模式触发焦点跳转，投射模式触发全屏 Space / 窗口前置切换 | • 单组快捷键可在多台物理/投射设备间快速循环切换并保持输入状态与防卡键正确 |
| **M5** | **Windows 平台对齐**<br>• `together-capture` 补齐 WGC / DXGI 实现，`together-codec` 补齐 Media Foundation (WMF) 硬编解码，新增 D3D11 原生渲染<br>• 验证 Mac ↔ Windows 双向投射与输入缩放/DPI 映射 | • macOS 与 Windows 双向互投、键鼠输入与任务切换器体验一致 |
| **M6** | **无显示器支持与跨设备窗口级切换**<br>• 集成 macOS `CGVirtualDisplay` 与 Windows IddCx 虚拟显示器<br>• 各节点上报窗口列表（`CGWindowList` / `EnumWindows`），实现跨设备窗口级任务切换与单窗口裁剪流 | • 无外接显示器主机合盖/无头状态下保持高分辨率流畅投射<br>• 全局切换器可直接按远端应用窗口切换焦点或独立显示 |
