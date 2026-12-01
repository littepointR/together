# Together 系统架构设计（Architecture）

Together 的核心设计目标是：**将 Oink 的 P2P 控制/输入/剪贴板/音频底座与 CrossDesk/MiniRTC 风格的低延迟屏幕视频投射深度融合，使多台电脑在交互与显示上像一台电脑一样工作，并通过全局任务切换器实现一键切换。**

## 1. 总体架构图

```mermaid
flowchart LR
    subgraph Local["本机（Controller / Viewer）"]
        UI["Tauri UI + 原生视频图层<br/>(AVSampleBufferDisplayLayer / D3D11)"]
        Switch["任务切换器 Overlay<br/>(oink-routing::hotkey + oink-locator)"]
        Router["oink-routing<br/>(统一输入路由与状态机)"]
        Layout["oink-display<br/>(物理屏幕 + 投射窗口传送门)"]
        Agent["oink-agent<br/>(协调控制面与媒体面)"]
        VDec["together-codec (Decoder)<br/>VideoToolbox / WMF"]
        VNetLocal["together-video (Receiver)"]
    end

    subgraph Transport["Oink P2P QUIC 传输层 (oink-network + oink-protocol v1)"]
        Ctrl["控制流: Video* 控制消息<br/>(oink-protocol v1 registry)"]
        Media["媒体流: 每帧单向 QUIC 流 + 超时 reset<br/>(后续可选 Datagram + FEC)"]
        Input["I0 输入流 / B0 剪贴板 / M0 音频"]
    end

    subgraph Remote["远端节点（Physical 或 Projected）"]
        VNetRem["together-video (Sender)"]
        VEnc["together-codec (Encoder)<br/>VideoToolbox / WMF (无 B 帧)"]
        VCap["together-capture<br/>ScreenCaptureKit / WGC+DXGI"]
        VirtDisp["虚拟显示器 (无头设备)<br/>CGVirtualDisplay / IddCx"]
        Inj["oink-input (远端事件注入)"]
    end

    VCap --> VEnc --> VNetRem --> Media --> VNetLocal --> VDec --> UI
    VirtDisp -. 提供虚拟输出 .- VCap
    Router --> Input --> Inj
    Layout --> Router
    Switch --> Layout
    Switch --> UI
    Agent <--> Ctrl
```

## 2. 两种设备工作模式与统一输入模型

Together 在统一布局中支持两种设备模式，遵循一条铁律：**同一时刻只能有一个输入通道向目标设备注入键鼠事件，避免重复注入与焦点撕裂。**

1. **物理模式（Physical Mode，继承 Oink 原有能力）**
   - 远端设备拥有自己的物理显示器，通过 `oink-display` 的屏幕排列与边缘传送门（`crates/oink-display/src/projection.rs`）建立邻接关系。
   - 鼠标越过物理屏幕边缘进入目标设备；键鼠、触摸板、剪贴板、文件拖拽、音频均由 Oink 原有通道承载。

   - **投射模式（Projected Mode，已在 M3 完成统一输入闭环）**
     - 远端设备（尤其是无物理显示器或合盖主机）的屏幕画面通过视频流投射到本机的原生窗口或独立全屏 Space 中。
     - 该投射窗口通过 `oink-display::portal` 计算有效画面区域并作为虚拟"传送门"同步给 `oink-routing`：当本机光标进入投射窗口或由全屏/任务切换器聚焦到该设备时，`oink-routing` 将指针与键盘状态路由到该远端设备，**继续使用 Oink 已有的 `I0` 输入协议与 `oink-input` 远端注入**，并将窗口局部坐标线性映射为远端屏幕坐标；窗口失活/移出边界或触发 `lock_escape` 后安全收回本机焦点。
   - **不引入** CrossDesk 的控制输入通道，彻底消除双通道冲突；剪贴板、文件拖拽与音频同样完全复用 Oink 现有通道。

## 3. 新增 Rust Crate 分层（`crates/together-*`）

为清晰隔离新材料与上游 `oink-*` 代码，视频管线按职责拆分为如下独立 crate；macOS 原生集成采用与 `oink-audio` 一致的模式——Objective-C 胶水代码置于各 crate 的 `native/` 目录，通过 `build.rs` + `cc` 编译并经窄 C ABI 暴露给 Rust：

1. **`crates/together-media`（共享帧原语与高精度时钟）**
   - **macOS**：封装 `CLOCK_UPTIME_RAW` 单调时钟、`mach_timebase_info` 时间戳换算、`CVPixelBuffer` (`'420v'` NV12 + IOSurface + Metal 兼容) 与 `CVPixelBufferPool`，供采集、编解码与渲染零拷贝传递。
   - **Windows**（已在 M5 完成）：提供共享 `Nv12Buffer` / `Nv12BufferPool` 与 BT.709 BGRA↔NV12↔RGB24 转换，直接对接 WGC/DXGI 采屏、Media Foundation 编解码与 D3D11 `VideoProcessorBlt` 渲染。

2. **`crates/together-capture`（跨平台屏幕采集）**
   - **macOS**：基于原生 `native/sck_capture.m` 封装 `ScreenCaptureKit`（`SCStream`）采集单显示器 NV12 帧（`CVPixelBuffer`），设计参考 CrossDesk `apps/desktop/src/platform/macos/screen_capturer/screen_capturer_sck_impl.mm`；含 `CGPreflightScreenCaptureAccess` 无弹窗预检与安全停止队列排空。
   - **Windows**（已在 M5 完成）：基于 `windows` crate 封装 Windows Graphics Capture（WGC）与 DXGI Desktop Duplication 自动回退，并结合 `GetDpiForMonitor` 提供 Per-Monitor-V2 DPI 显示器枚举，设计参考 CrossDesk `apps/desktop/src/platform/windows/screen_capturer/screen_capturer_wgc.cpp` 与 `screen_capturer_dxgi.cpp`。

3. **`crates/together-codec`（低延迟 H.264 硬件编解码）**
   - **macOS**：基于原生 `native/vt_encoder.m` / `native/vt_decoder.m` 封装 VideoToolbox（`VTCompressionSession` / `VTDecompressionSession`），设计参考 MiniRTC `minirtc/src/media/video/encode/video_toolbox/video_toolbox_encoder.mm` 与 `decode/video_toolbox/video_toolbox_decoder.mm`，内置纯 Rust H.264 Annex-B / AVCC 拆包工具。
   - **Windows**（已在 M5 完成）：封装 Media Foundation（WMF）硬件/系统 H.264 MFT（`MFTEnumEx` + `ICodecAPI` 低延迟参数），设计参考 MiniRTC `minirtc/src/media/video/encode/wmf/wmf_video_encoder.cpp`。
   - 强制低延迟参数：禁用 B 帧（zero-reorder）、支持实时动态码率调整与按需请求 IDR 关键帧（PLI/FIR）。

4. **`crates/together-render` 与 `crates/together-loopback`（原生渲染与本地回环压测）**
   - **`together-render`**：macOS 通过 `native/render.m` 构建托管 `AVSampleBufferDisplayLayer` 的原生 `NSWindow`；Windows（已在 M5 完成）使用 Win32 Per-Monitor-V2 窗口 + D3D11 Flip-Discard SwapChain（优先 `ID3D11VideoDevice` GPU NV12 转换，自动回退 BGRA）直接呈现硬解帧并实时报告 `WindowGeometry`。
   - **`together-loopback`**：跨平台（macOS / Windows）本地「合成源/屏幕采集 → 编码 → 解码 → 原生渲染」端到端回环压测与延迟统计 CLI（详见 [M1-LOOPBACK.md](M1-LOOPBACK.md) 与 [M5-WINDOWS.md](M5-WINDOWS.md)）。

5. **`crates/together-video`（会话、控制信令与实时传输，已在 M2 完成）**
   - 负责视频会话生命周期、`together.video/1` 协商转换（`0x1400..=0x1406`）、`12 KiB` 分片与有损保护重装、以及基于队列深度的 AIMD 码率自适应（`BitrateController`）。
   - **流与控制复用**：在 `oink-protocol` v1 registry 中分配 `StreamKind::Video = 16`（`V0` 可靠流），复用 `oink-network` 已建立的加密 QUIC 链路，由 `oink-agent` 的 `VideoStreams` 所有者与 `video.rs` 运行时协同管理。
   - **发送与解码架构**：发送端支持 `ScreenCaptureKit` 与测试用 `Synthetic` 源并每会话独立编码线程运行，接收端直连 `together-render` 的 `VideoWindow` 或测试用 `Headless` 解码校验器。

## 4. 原生渲染、任务切换器与长期能力

- **原生视频渲染（不走 WebView）**：
  - macOS 使用 `AVSampleBufferDisplayLayer` 或 `CAMetalLayer`（参考 CrossDesk `metal_video_renderer.mm`）挂载在原生视图上，避免图像拷贝进 Tauri WebView。
  - Windows 使用 D3D11 SwapChain 直接呈现硬解输出的纹理。
- **跨设备任务切换器（Task Switcher，已在 M4 完成）**：
  - 复用 `oink-routing::hotkey` 的按住修饰键循环/松键提交/防卡键状态机（默认 `Ctrl+Alt+Tab`）、`together.video.thumbnails/1`（`0x1407`/`0x1408`）按需 `1 Hz` 实况缩略图（回退同步壁纸）与 `oink-locator::switcher` 顶层透明 HUD（以及 `apps/oink` `TaskSwitcherOverlay`），在全屏 Space 之上弹出系统级切换面板。
  - 选中**本机**：`ReturnPointerHome` 清洁撤回至本机桌面；选中**物理模式设备**：通过 `MovePointerTo` 直接将键鼠焦点切换过去；选中**投射模式设备**：同时前置/还原对应原生 `VideoWindow` 并触发 `Router::activate_projected_portal`，使输入立刻进入投射传送门。
- **无显示器设备支持（已在 M6 完成）**：新增 `crates/together-virtual-display`，macOS 侧利用 `CGVirtualDisplay`（支持 Retina HiDPI），Windows 侧配套 IddCx 虚拟显示器驱动控制接口（`\\.\TogetherIddCx`），确保无物理屏幕主机也能以原生高分辨率和 DPI 比例稳定采屏。
- **跨设备窗口级切换与单窗口投射（已在 M6 完成）**：各端无弹窗上报本地顶层窗口列表（macOS `CGWindowListCopyWindowInfo` / Windows `EnumWindows`），经 `together.windows/1`（`0x1409..=0x140c`）汇总至任务切换器 `TaskSwitcherMode::Window` 与右键子菜单；选中远端窗口时自动激活目标窗口或发起单窗口独立流式投射（`SCContentFilter` 独立窗口 / WGC `CreateForWindow`）。
