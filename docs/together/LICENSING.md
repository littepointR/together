# Together 许可证与代码移植规范

## 总体许可

- Together 的全部原创与修改代码一律采用 **GPL-3.0-only**（见根目录 [LICENSE](../../LICENSE)），并受上游 Oink 的 [附加条款](../../LICENSE-ADDITIONAL-TERMS.md) 约束：
  - **§7(b)**：再分发或修改版本必须在法律声明中保留对原项目名称 **Oink** 的署名。
  - **§7(c)**：修改版本必须显著标明已修改，不得冒充原版 Oink（参见 [MODIFICATIONS.md](../../MODIFICATIONS.md) 与 [NOTICE](../../NOTICE)）。
  - **§7(e)**：不得使用 **Oink** 的名义背书或推广衍生产品。
- 上游各项目许可状态：
  - **Oink**：`GPL-3.0-only` + 附加条款
  - **CrossDesk**：`GPL-3.0-only`（以仓库 `LICENSE` 文件为准）
  - **MiniRTC**：`LGPL-3.0-only`（合入 Together 后依据 LGPL v3 第 2(b) / 4 条按 `GPL-3.0-only` 传递）

## 移植代码文件头模板

凡参考或移植自 CrossDesk 或 MiniRTC 的 Rust 源文件，必须在文件顶部放置如下注释头：

```rust
// SPDX-License-Identifier: GPL-3.0-only
// Portions ported from <CrossDesk|MiniRTC> (<url>, commit <hash>, <file path>),
// Copyright (c) <原作者>, licensed <GPL-3.0-only|LGPL-3.0-only>. Modified for Together.
```

同时必须在 [ACKNOWLEDGEMENTS.md](../../ACKNOWLEDGEMENTS.md) 登记所移植的源文件与原仓库路径。

## 特殊第三方组件限制

1. **WebRTC 派生代码（BSD + PATENTS）**
   - MiniRTC 中源自 WebRTC 的文件（如 `src/common`、`src/qos`、部分 `src/rtp` / `src/rtcp`、`h264_bitstream_parser.*`）受 WebRTC BSD 3-Clause 许可证与 Google 专利授权（`thirdparty/webrtc/LICENSE` 与 `thirdparty/webrtc/PATENTS`）约束。
   - 若移植或借鉴其中算法与实现，**必须同时保留 WebRTC 的 BSD 许可证文本与 `PATENTS` 声明**，并在 `NOTICE` / `THIRD_PARTY_LICENSES.md` 中同步记录。

2. **NVIDIA SDK samples（禁止移植）**
   - MiniRTC 中 `src/media/nvcodec` 下的 NVIDIA SDK sample 代码及其头文件（`thirdparty/nvcodec/interface`）受 NVIDIA 专有 SDK EULA 约束，与 GPL-3.0 不兼容。
   - **严禁将 `src/media/nvcodec` 或 NVIDIA SDK samples 移植入 Together**。Windows 硬件编码优先使用操作系统自带的 Media Foundation（WMF），后续如需 GPU 硬件加速只允许调用公共系统 API 或 GPL 兼容的接口绑定。
