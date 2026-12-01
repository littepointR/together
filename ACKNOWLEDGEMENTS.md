# 致谢 / Acknowledgements

Together 的实现建立在以下优秀开源项目的基础与参考之上，谨向所有原作者与贡献者致以诚挚谢意。

## 核心上游与参考项目

| 项目 | 仓库地址 | 作者 / 维护者 | 参考基准 Commit | 许可证 | 在 Together 中的角色 |
|---|---|---|---|---|---|
| **Oink** | https://github.com/oinkvm/oink | Hachiwii | `3e663a654b328193cef072972d4f26e32846cd09` | GPL-3.0-only + [附加条款](LICENSE-ADDITIONAL-TERMS.md) | **代码主干**：提供 P2P 发现与加密组网（QUIC）、输入捕获/注入与防卡键状态机、显示器布局与传送门模型、剪贴板/拖拽文件共享与音频路由。 |
| **CrossDesk** | https://github.com/kunkundi/crossdesk | kunkundi | `cc2ca42098e8746444861beabdebfde8bba3d542` | GPL-3.0-only | **屏幕采集与桌面体验参考**：macOS ScreenCaptureKit（`screen_capturer_sck_impl.mm`）、Windows WGC/DXGI 采集与远程桌面渲染交互参考。 |
| **MiniRTC** | https://github.com/kunkundi/minirtc | kunkundi | `eb20825de6b58335d9e5a14981efc252c6749dec` | LGPL-3.0-only（结合后按 GPL-3.0-only 传递；见下方第三方约束） | **媒体编码与传输参考**：VideoToolbox（`video_toolbox_encoder.mm` / `video_toolbox_decoder.mm`）、WMF（`wmf_video_encoder.cpp`）硬编解码，以及拥塞控制（`qos/`）、FEC（`fec/`）与发送节奏控制（`paced_sender/`）。 |
| **oink-ui** | https://github.com/oinkvm/oink-ui | Hachiwii | `1.0.11`（npm） | GPL-3.0-only（见 `third-party-licenses.json`） | 桌面端 React 界面基础组件与主题 Token。 |

## 支持上游作者

- 如果 Oink 的基础能力帮助到了你，欢迎前往支持 Oink 原作者：https://ko-fi.com/hachiwii
- Together 已在应用中移除启动时的远程赞助弹窗拉取请求，原版赞助说明可参见上游仓库。

## M1 原生媒体管线设计参考（原创实现，未直接复制代码）

以下 Together 新增文件在系统 API 选用、编码参数策略与线程生命周期设计上参考了对应上游实现（所有代码均为从零编写，并在各文件头部标注）：

| Together 文件 | 参考对象与文件 | 参考 Commit | 许可范围说明 |
|---|---|---|---|
| `crates/together-capture/src/lib.rs`<br>`crates/together-capture/native/sck_capture.m` | CrossDesk `apps/desktop/src/platform/macos/screen_capturer/screen_capturer_sck_impl.mm` | `cc2ca42098e8746444861beabdebfde8bba3d542` | 仅借鉴 `SCStream` 启动超时、`SCFrameStatusComplete` 过滤与停止排空策略（CrossDesk 该文件包含 WebRTC BSD 声明，Together 未复制其代码）。 |
| `crates/together-codec/src/macos/encoder.rs`<br>`crates/together-codec/native/vt_encoder.m` | MiniRTC `src/media/video/encode/video_toolbox/video_toolbox_encoder.mm` | `eb20825de6b58335d9e5a14981efc252c6749dec` | 仅参考 `VTCompressionSession` 硬件/低延迟规格尝试顺序与低延迟属性集。 |
| `crates/together-codec/src/macos/decoder.rs`<br>`crates/together-codec/native/vt_decoder.m` | MiniRTC `src/media/video/decode/video_toolbox/video_toolbox_decoder.mm` | `eb20825de6b58335d9e5a14981efc252c6749dec` | 仅参考 `VTDecompressionSession` 参数集变化重建会话与异步帧等待流程。 |
| `crates/together-capture/src/windows.rs` | CrossDesk `apps/desktop/src/platform/windows/screen_capturer/screen_capturer_wgc.cpp`<br>`apps/desktop/src/platform/windows/screen_capturer/screen_capturer_dxgi.cpp` | `cc2ca42098e8746444861beabdebfde8bba3d542` | 仅借鉴 Windows Graphics Capture（WGC）会话/帧池配置与 DXGI Desktop Duplication 回退边界（Together 从零以 `windows = "0.62"` 重写）。 |
| `crates/together-codec/src/windows/mod.rs`<br>`crates/together-codec/src/windows/encoder.rs`<br>`crates/together-codec/src/windows/decoder.rs` | MiniRTC `src/media/video/encode/wmf/wmf_video_encoder.cpp` | `eb20825de6b58335d9e5a14981efc252c6749dec` | 仅参考 Media Foundation 硬件 MFT 枚举、`ICodecAPI` 低延迟零 B 帧参数顺序；严格未使用任何 NVIDIA SDK sample（`nvcodec`）代码。 |

## 重要许可说明（MiniRTC 参考范围约束）

- MiniRTC 仓库中的 WebRTC 派生文件（`src/common`、`src/qos`、部分 RTP/RTCP 与 `h264_bitstream_parser.*`）受 WebRTC BSD 许可证与专利授权条款（`thirdparty/webrtc/LICENSE` 与 `thirdparty/webrtc/PATENTS`）约束；如在后续里程碑中移植相关逻辑，必须在代码中保留完整声明。
- MiniRTC 中的 NVIDIA SDK samples（`src/media/nvcodec`）受 NVIDIA SDK 专有 EULA 约束，**禁止移植**至 Together。
- 具体移植规范与文件头模板见 [docs/together/LICENSING.md](docs/together/LICENSING.md)。
