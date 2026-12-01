# Together M1 本地回环采集与硬编解码原型

本文档说明 Together M1 阶段在 macOS 上构建的本地「采集 / 合成帧 → VideoToolbox H.264 硬编码 → VideoToolbox H.264 硬解码 → 原生层渲染」回环管线。

## 1. Crate 分层与 C ABI 边界

为与保留的上游 `oink-*` crate 隔离，M1 新增五个工作区 crate，全部原生 Objective-C 胶水代码统一采用 `build.rs` + `cc`（`-fobjc-arc -std=c11 -mmacosx-version-min=14.2`）编译并通过窄 C ABI 暴露给 Rust（非 macOS 目标由 `#[cfg(not(target_os = "macos"))]` 桩代码返回 `Unsupported`）：

| Crate | 职责 | 原生系统框架与 C ABI 边界 |
|---|---|---|
| `crates/together-media` | 共享视频帧原语与高精度单调时钟 | `native/media.m`（CoreVideo / CoreFoundation / IOSurface / Foundation）：`CLOCK_UPTIME_RAW` 单调时钟、`together_mach_to_ns`、NV12 (`'420v'`) `CVPixelBufferRef` / `CVPixelBufferPoolRef` 分配、测试图样填充与 Y 平面亮度均值采样。 |
| `crates/together-codec` | 低延迟 H.264 硬件编解码与纯 Rust NAL 工具 | `native/vt_encoder.m`、`vt_decoder.m`（VideoToolbox / CoreMedia / CoreVideo）：零重排 (`AllowFrameReordering=NO`) 实时编码、默认请求 `EnableHardwareAcceleratedVideoEncoder` 与 `EnableLowLatencyRateControl`（创建失败且非强制时回退去掉低延迟再试；仅当 `require_hardware = true` 时附加 `RequireHardwareAcceleratedVideoEncoder`）、`ConstrainedHigh_AutoLevel`，AVCC ↔ Annex-B 转换及动态分辨率重建解码会话。 |
| `crates/together-capture` | macOS ScreenCaptureKit 屏幕采集 | `native/sck_capture.m`（ScreenCaptureKit / CoreMedia / CoreVideo / CoreGraphics / AppKit）：权限预检 `CGPreflightScreenCaptureAccess`（未授权直接快速返回 `PermissionDenied` 且不触发弹窗）、活跃显示器枚举、`SCStream` NV12 输出与 `stopped` 回调安全排空。 |
| `crates/together-render` | 原生视频渲染窗口 | `native/render.m`（AppKit / AVFoundation / CoreMedia / QuartzCore）：`NSWindow` 托管 `AVSampleBufferDisplayLayer`（`AVLayerVideoGravityResizeAspect`），通过 `CMVideoFormatDescriptionCreateForImageBuffer` + `DisplayImmediately` 提交解码帧。 |
| `crates/together-loopback` | 本地端到端压测与统计 CLI | 纯 Rust 编排多阶段有界通道（`sync_channel(2)` 控背压丢帧 + `sync_channel(8)` 编码传输），按帧 `pts_ns` 统计各阶段 nearest-rank p50/p95/p99/max 延迟与进程 RSS 增长，输出表格与 JSON 报告。 |

> **FFI 回调安全约束**：Rust 闭包以 `Box<Mutex<Box<dyn FnMut(...) + Send>>>` 传入原生侧，所有 `extern "C"` 跳板使用 `std::panic::catch_unwind` 防跨 ABI 展开；各原生句柄在 `Drop` 时先停止/失效、阻塞排空原生派发队列，返回后才释放回调上下文 `Box`。

## 2. `together-loopback` CLI 用法

```bash
# 查看帮助
cargo run --release -p together-loopback -- --help

# 合成帧压测（无窗口）并校验性能门槛
cargo run --release -p together-loopback -- \
  --source synthetic --no-window --width 1920 --height 1080 --fps 60 \
  --duration-secs 20 --assert --report m1-synth-1080p60.json

# 带原生 AVSampleBufferDisplayLayer 窗口预览运行 5 秒
cargo run --release -p together-loopback -- \
  --source synthetic --width 1920 --height 1080 --duration-secs 5
```

常用参数说明：
- `--source synthetic|screen`：帧源类型（默认 `synthetic`）。
- `--display <id>`：指定显示器 ID（仅 `screen` 模式，默认主显示器）。
- `--width <W> --height <H>`：像素宽高（`synthetic` 默认 `1920x1080`；`screen` 默认目标显示器原生像素分辨率）。
- `--fps <N>`：目标帧率（默认 `60`）。
- `--bitrate-mbps <F>`：目标平均码率（默认按 `width * height * fps * 0.1` 自动计算）。
- `--duration-secs <N>`：运行时长秒数（默认 `20`，前 `1s` 作为热身期不计入统计）。
- `--no-window`：无窗口模式（跳过原生渲染）。
- `--report <path>`：输出 JSON 格式完整报告。
- `--assert`：检验门槛（有效帧率 ≥ 95% 目标帧率、热身后丢帧率 ≤ 1%、`pipeline p95` ≤ `--max-p95-ms`、RSS 增长 ≤ 30 MB），任一不达标退出码 `2`。
- `--max-p95-ms <F>`：流水线 P95 延迟阈值（默认 `16` ms）。
- `--request-permission`：显式调用 `CGRequestScreenCaptureAccess()` 请求录屏权限并退出。

## 3. 实测基准数据（Apple M4 / macOS 27.2.1）

以下数据均直接来自 `--source synthetic --no-window --fps 60 --duration-secs 20 --assert` 生成的 JSON 报告（前 1 秒为热身期不计入统计；`hardware_encoder: true` 判定优先查询 `UsingHardwareAcceleratedVideoEncoder`，当 Apple Silicon 低延迟路径返回 `-12900` 不支持该属性时回退检查 `EncoderID` 是否包含 `.rtvc` / `.ave` / `.gva`，实测 `EncoderID` 为 `com.apple.videotoolbox.videoencoder.h264.rtvc`）：

| 分辨率 | 统计窗口 | 有效帧率 | 源帧 / 丢弃 / 解码 | 平均码率 | 关键帧数 | `queue` p50 / p95 | `encode` p50 / p95 | `decode` p50 / p95 | `pipeline` p50 / p95 / p99 / max | RSS 起始 → 结束（增长） |
|---|---|---|---|---|---|---|---|---|---|---|
| **1920×1080** | `19.27s` | `59.99 fps` | `1156` / `0` / `1156` (`0.00%`) | `0.40 Mbps` | `2` | `0.015 / 0.025 ms` | `6.452 / 7.152 ms` | `1.612 / 1.965 ms` | `8.082 / 9.072 / 9.559 / 10.860 ms` | `36.19 → 36.72 MB` (`+0.53 MB`) |
| **2560×1664** | `19.22s` | `59.98 fps` | `1153` / `0` / `1153` (`0.00%`) | `0.73 Mbps` | `2` | `0.005 / 0.014 ms` | `8.596 / 9.443 ms` | `1.801 / 2.504 ms` | `10.402 / 11.946 / 12.326 / 12.810 ms` | `50.58 → 51.02 MB` (`+0.44 MB`) |

> **说明**：合成测试图样为纯平色块亮条，可压缩性极高，因此实测平均码率（`0.40 Mbps` / `0.73 Mbps`）远低于目标码率上限，不能代表真实桌面纹理的码率占用；真实桌面码率需在用户手工授权录屏权限后运行 `--source screen` 实测。

此外，在开启原生窗口模式下运行 1920×1080 @ 60fps（5 秒，`--source synthetic --width 1920 --height 1080 --duration-secs 5`）实测：有效帧率 `59.90 fps`、`265/265` 渲染（窗口累计入队 `301` 帧）、`pipeline p95 = 9.351 ms`、`render_enqueue p50 / p95 = 0.167 / 0.304 ms`、RSS `90.9 → 90.9 MB`（`+0.0 MB`）。

## 4. 手动验证真实屏幕采集（macOS）

因命令行终端默认未开启「录屏与系统录音」权限，自动化环境不会主动弹窗触发 TCC 授权。完成授权后可按如下步骤实测真实屏幕采集链路：

1. 先运行 `cargo run --release -p together-loopback -- --request-permission`，或在「系统设置 → 隐私与安全性 → 录屏与系统录音」中手动勾选你使用的终端应用（如 Terminal / iTerm2 / VS Code）。
2. 执行带窗实时采集与编解码回环验证（建议运行时在屏幕上滚动页面或拖动窗口以产生动态画面变化）：
   ```bash
   cargo run --release -p together-loopback -- --source screen --duration-secs 30 --assert
   ```
3. 如需同时运行被忽略的真实采屏集成测试：
   ```bash
   cargo test -p together-capture -- --ignored
   ```

## 5. 已知限制

- **静止画面帧率**：macOS ScreenCaptureKit 为事件驱动模型，当屏幕内容完全静止时不会下发新帧，此时 `--source screen` 的统计帧率会随画面活动度变化。
- **编码格式单一**：M1 仅实现 H.264 硬件编解码与 Annex-B 封装，未包含 HEVC/AV1 或跨机传输分片。
- **渲染时间戳边界**：`render_enqueue` 记录的是向 `AVSampleBufferDisplayLayer.sampleBufferRenderer` 入队完成的时间，不包含硬件合成器到屏幕 VSync 扫描输出的实际显示延迟。
- **Windows 尚未实现**：`together-capture`、`together-codec` 与 `together-render` 在非 macOS 平台上目前仅提供返回 `Unsupported` 的编译占位，Windows WGC / WMF / D3D11 实现规划于 M5 阶段。
