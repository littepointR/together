# M2 跨设备局域网视频传输记录（`macOS ↔ macOS`）

> 对应计划：[ROADMAP.md](ROADMAP.md) M2 阶段 · 架构总览：[ARCHITECTURE.md](ARCHITECTURE.md)

## 1. 协议扩展（`oink-protocol` v1 & `oink-network`）

| 项目 | 分配值 | 说明 |
|---|---|---|
| 流类型（`StreamKind`） | `Video = 16`（`V0`，Normal 优先级） | 可靠传输（`reliable = true`），双向共用一个按需打开的单向 QUIC 流 |
| 协商能力（Capability） | `"together.video/1"` | 向后兼容追加能力；未协商该能力的对端直接返回不支持错误 |
| 消息族（Message IDs） | `0x1400..=0x1406` | `VideoOpen` / `VideoReady` / `VideoClose` / `VideoChunk` / `VideoFeedback` / `VideoRequestKeyframe` / `VideoResize` |
| 单片载荷上限 | `12 KiB`（`Bytes<12288>`） | 确保单帧 CBOR 编码后严格低于 `MAX_RELIABLE_MESSAGE = 16384` |
| 单帧重装防御上限 | `2 MiB` | `FrameReassembler` 对乱序/缺片旧帧自动丢弃并请求 IDR 关键帧 |

为支持 `StreamKind::Video = 16`，同时将 `oink-network` 中 `LinkLayer` 的模块端口注册位掩码由 `AtomicU16` 拓宽为 `AtomicU32`，并为 `StreamKind::Video` 配置 `QueueSpec::reliable(128, 128)` 有界队列。兼容向量通过 `v1-fixtures --features protocol -- --append-compatible` 增量生成，`schema.json` 与既有冻结向量均通过兼容性检查。

## 2. 会话与拥塞控制（`crates/together-video` & `crates/together-render`）

- **`together-render`**：在 macOS 原生窗口层（`native/render.m` / `src/lib.rs`）新增 `VideoWindow::focus()` 与 `VideoWindow::set_content_size(w_pt, h_pt)`，并在窗口创建/前置时激活应用窗口。
- **`together-video`**：
  - `wire.rs`：实现 `together.video/1` 线消息与 `oink_protocol::v1::Message` 的双向转换、Annex-B 码流分片（`split_encoded_frame`）与有损保护重装（`FrameReassembler`）。
  - `congestion.rs`：实现 AIMD 自适应码率控制器 `BitrateController`（高队列深度 `>= 4` 时 0.75x 乘性回退，零队列积压且满足 500ms 冷却窗时 +15% 温和爬升，变更幅度 ≥ 10% 时动态调节编码器比特率）。
  - `sender.rs`：`VideoSender` 支持 `CaptureSource::ScreenCaptureKit`（受 `CGPreflightScreenCaptureAccess` 无弹窗预检保护）与 `CaptureSource::Synthetic`，内建 `VideoToolbox` H.264 硬编码与动态分辨率重构。
  - `receiver.rs`：`VideoReceiver` 支持 `RenderSink::Window`（原生 `VideoWindow`）与 `RenderSink::Headless`，解码错误或丢片时自动上报 `VideoRequestKeyframe`，每 15 帧或 500ms 回传 `VideoFeedbackSpec`。

## 3. 服务集成与界面入口（`oink-agent` & `apps/oink`）

- **`oink-agent`**：
  - 新增 `streams/video.rs`（`VideoStreams`，遵循 `obeys_pause = true` 与 `OpenWhen::FirstUse` 策略，并通过 `LinkLayer` 实时读取协商协议位避免与配置端口竞态）。
  - 新增 `video.rs` 运行时任务，管理本端观看会话与远端推流线程（每会话独立编码线程，空闲零开销），并向 `AgentApi` 暴露 `screen_views` / `open_screen_view` / `close_screen_view` 与 `ApiEvent::ScreenViewsChanged` 事件。
- **桌面前端（`apps/oink`）**：
  - 在设备状态存储（`store.ts`）订阅 `screen_views_changed`。
  - 在在线对端设备卡片（`.dev__view-screen`）与右键/托盘上下文菜单加入「查看屏幕 / 关闭屏幕查看」开关，并补齐中、英、日、韩四语翻译。

## 4. 实测验证结果

1. **`together-video` 合成回环集成测试**（`crates/together-video/tests/synthetic_roundtrip.rs`）：
   - 全量 `Video*` 7 种协议消息经 `v1::frame` 编解码无损往返；`FrameReassembler` 丢片后可正确触发关键帧请求并恢复重组；`BitrateController` 拥塞降码率与队列清空回升按预期动作。
   - macOS `CaptureSource::Synthetic` (`640×360 @ 30fps`) 经 VideoToolbox H.264 编码 + 分片线协议传输 + `RenderSink::Headless` 解码测试，4 项测试全部通过（总耗时 `1.31s`，端到端成功解码 `>= 15` 帧）。
2. **`oink-agent` 双节点真实 QUIC 集成测试**（`crates/oink-agent/src/video_nodes_tests.rs`）：
   - 两台本地隔离 `Node` 经真实 QUIC 配对建链后调用 `open_screen_view`：在 **`1.225s`** 内完成协商并端到端解码 **10 帧** `640×360 @ 30fps` 合成 H.264 视频流；重复打开同一对端保持幂等复用原会话；调用 `close_screen_view` 后会话与流完整清理。
   - **真实物理屏幕约束**：实机 `ScreenCaptureKit` + `AVSampleBufferDisplayLayer` 桌面弹窗渲染路径受 macOS 录屏 TCC 权限保护，在自动化测试中以 `Synthetic + Headless` 验证完整 QUIC/协议/硬件编解码管线；真实物理显示器互投留待用户授权限后实机端到端复验。
