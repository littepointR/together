# M5 — Windows 平台媒体管线对齐与跨 OS 互投

## 目标与定位

M5 在 `crates/together-*` 与 `together-loopback` 补齐原生 Windows（`windows = "0.62"`）采集、硬编解码与 D3D11 原生渲染后端，使 **macOS ↔ Windows** 双向屏幕投射、统一输入传送门（M3）与跨设备任务切换器（M4）在协议与体验上实现完全对齐。

## 模块实现清单

### 1. NV12 共享像素帧与缩放（`crates/together-media/src/nv12.rs`）

- 在 Windows 下以 `Nv12Buffer` / `Nv12BufferPool` 对外导出为与 macOS 同名的 `PixelBuffer` / `PixelBufferPool`（FourCC `'420v'` = `0x3432_3076`）。
- 实现 BT.709 VideoRange `from_bgra32_scaled`（WGC/DXGI 采屏 `B8G8R8A8` 下采样转紧凑 NV12）、`from_nv12_planes`（WMF 解码带 stride 输出拷入）、`to_rgb24_scaled`（缩略图 JPEG 编码与 D3D11 软件回退）、`fill_test_pattern` 与 `luma_mean`。
- `Nv12BufferPool` 依据 `Arc::strong_count == 1` 复用空闲帧内存，避免高帧率编码热路径反复分配大块堆栈内存。

### 2. Windows 屏幕采集（`crates/together-capture/src/windows.rs`）

- 枚举显示器：`EnumDisplayMonitors` + `GetMonitorInfoW(MONITORINFOEXW)` + `EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS)` + `GetDpiForMonitor(MDT_EFFECTIVE_DPI)`，为每块显示器生成稳定 `id`、物理分辨率与 DPI 逻辑尺寸。
- **主采集路径（Windows Graphics Capture, WGC）**：通过 `IGraphicsCaptureItemInterop::CreateForMonitor` + `CreateDirect3D11DeviceFromDXGIDevice` + `Direct3D11CaptureFramePool::CreateFreeThreaded(B8G8R8A8UIntNormalized)` 捕获帧纹理，使用可复用 `D3D11_USAGE_STAGING` 纹理回读并缩放为偶尺寸 NV12。
- **自动回退路径（DXGI Desktop Duplication）**：当环境不支持 WGC（如旧版系统或隔离桌面）时自动匹配 `IDXGIOutput1::DuplicateOutput`，处理 `DXGI_ERROR_WAIT_TIMEOUT` 与 `DXGI_ERROR_ACCESS_LOST`（模式切换/UAC 恢复），保证持续可用。

### 3. Windows Media Foundation 低延迟 H.264 编解码（`crates/together-codec/src/windows/`）

- 通过 `MFTEnumEx` 优先挑选 `MFT_ENUM_FLAG_HARDWARE`（Intel QSV / AMD VCE / NVIDIANVENC 系统注册的 MFT），在无硬件或允许回退时自动回落系统 `SYNCMFT` / `ASYNCMFT`，并统一解锁 `MF_TRANSFORM_ASYNC_UNLOCK`。
- 严格遵守 [LICENSING.md](LICENSING.md)：仅调用操作系统内置 Windows Media Foundation 公共 COM/MF API，未引入任何 NVIDIA SDK sample（`nvcodec`）代码。
- **编码器（`encoder.rs`）**：通过 `ICodecAPI` 配置 `CODECAPI_AVLowLatencyMode = true`、`CODECAPI_AVEncMPVDefaultBPictureCount = 0`（零 B 帧重排）与 `CODECAPI_AVEncCommonMeanBitRate`，支持运行期动态码率（`set_bitrate`）与强制 IDR 关键帧（`CODECAPI_AVEncVideoForceKeyFrame`），并在 IDR 前自动兜底拼接缓存 SPS/PPS。
- **解码器（`decoder.rs`）**：与 macOS `VideoToolbox` 解码器保持一致的 `CodecError::NeedKeyframe` 启动契约——必须收到带 SPS/PPS 的关键帧后再初始化 `MFT_CATEGORY_VIDEO_DECODER`，并自动处理 `MF_E_TRANSFORM_STREAM_CHANGE` 输出步长重协商。

### 4. Win32 + D3D11 Flip-Model 渲染窗口（`crates/together-render/src/windows.rs`）

- 启用线程级 `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`，为每路视频查看会话建立独立的 Win32 窗口与消息泵线程，创建 `DXGI_SWAP_EFFECT_FLIP_DISCARD` 交换链。
- 优先使用 `ID3D11VideoDevice` + `ID3D11VideoContext::VideoProcessorBlt` 将 `DXGI_FORMAT_NV12` 帧直接在 GPU 侧按等比缩放渲染至后台缓冲；若虚拟显卡不支持 `ID3D11VideoDevice`，自动回退至 BGRA `UpdateSubresource` + `CopySubresourceRegion`。
- 支持 `WM_MOVE` / `WM_SIZE` / `WM_ACTIVATE` / `WM_DPICHANGED` 实时广播 `WindowGeometry`（与 `oink-display::portal` 坐标模型兼容），以及 `focus`（最小化恢复与前景激活）、`set_content_size` 和无闪烁无边框全屏切换。

### 5. 统一启用跨平台会话流水线

- `together-video`（`sender.rs`、`receiver.rs`、`thumbnail.rs`）与 `together-loopback` 统一放开 `#[cfg(any(target_os = "macos", windows))]`，Mac 发送 ↔ Windows 接收 与 Windows 发送 ↔ Mac 接收 共用同一套 `together.video/1` / `together.video.thumbnails/1` 线协议与 `ProjectedPortal` 传送门输入。

## 验证方法与结果

- **Windows 目标全量交叉编译检查（本机 macOS 执行）**：
  ```sh
  CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_FEATURE_PURE=1 cargo check \
    -p together-media -p together-codec -p together-capture -p together-render \
    -p together-video -p together-loopback -p oink-protocol -p oink-display \
    -p oink-routing -p oink-locator --target x86_64-pc-windows-msvc
  ```
- **Windows 真机实测说明**：真机 `D3D11CreateDevice` / WGC / DXGI / Media Foundation 硬编解码吞吐与延时需在 Windows 10/11 物理或带 GPU 宿主环境运行 `cargo run -p together-loopback -- --source synthetic` / `--source screen` 验证。
