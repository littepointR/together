# M4 任务切换式切换器（Task Switcher）设计与验证记录

## 1. 目标与核心体验

M4 将 Oink 的多设备输入路由（M0/M3）、壁纸/权限基础设施与 Together 的实时视频投射管线（M1/M2/M3）串联为一个类似系统 `Cmd+Tab` / `Alt+Tab` 的**跨设备全局任务切换器**。无论当前焦点在本机、远程物理主机还是全屏投射窗口中，用户都可以通过默认全局快捷键 `Ctrl+Alt+Tab`：

1. **按住循环切换**：按住组合键中的修饰键并反复点按 `Tab`（或方向键 `←/→/↑/↓`；按住 `Shift` 反向切换），在不将任何 `Tab`/`Arrow`/`Escape` 按键泄露到远端主机、也不触发目标机桌面系统菜单的前提下浏览所有在线设备。
2. **低帧率按需实况缩略图**：切换器打开期间（约 `1 Hz` 刷新，关闭立即停止），通过 `together.video/1` 上的扩展能力 `together.video.thumbnails/1` 按需拉取 `<= 12 KiB` 的紧凑 JPEG 预览缩略图；若对端未授予系统录屏权限或尚无实况帧，自动无缝回退到已同步的桌面壁纸缩略图或极简显示器占位卡片（永不弹出系统录屏授权弹窗）。
3. **松开修饰键即刻跳转（物理 / 投射 / 本机三态统一）**：
   - **本机（Local）**：触发 `ReturnPointerHome`，退出远程物理焦点或投射传送门回到本机。
   - **物理模式设备（Physical / Direct KVM）**：触发 `MovePointerTo(device)`，将全局输入焦点切换至目标物理主机，并在路由中清理 `portal_cursor`。
   - **投射模式设备（Projected / Fullscreen View）**：存在活跃 `ScreenView` 时，通过 `focus_view_and_portal(session_id)` 同时完成原生窗口前置/取消最小化/切换全屏 Space（`VideoWindow::focus`）与 `Router::activate_projected_portal(session_id)`，让鼠标与键盘立刻通过单一 `I0` 通道接管该投射桌面。

---

## 2. 协议、核心模块与界面实现

### 2.1 线协议与低帧率缩略图管线
- **`crates/oink-protocol`**：
  - 在 `crates/oink-protocol/src/v1/dto/video.rs` 新增 `VideoThumbnailRequest`（`0x1407`）与 `VideoThumbnail`（`0x1408`，JPEG 负载上限 `12288` 字节，无需分片即可随单条可靠帧投递），绑定 `StreamKind::Video = 16`（`V0`）并新增可选协商能力 `"together.video.thumbnails/1"`。
  - 已运行 `cargo run -p oink-test-support --features=protocol --bin v1-fixtures -- --append-compatible` 生成向后兼容黄金向量并更新 `manifest.json` / `schema.json`。
- **`crates/together-media` & `crates/together-video`**：
  - `together-media/native/media.m` 新增 `together_pb_to_rgb24_scaled`（BT.709 NV12→RGB24 等比缩放），Rust 侧暴露 `PixelBuffer::to_rgb24_scaled` 与无权限/测试用确定性生成函数 `synthetic_rgb24_thumbnail`。
  - `crates/together-video/src/thumbnail.rs` 实现 `fit_dimensions`、`encode_rgb24_jpeg`（`q=65 -> q=40 -> 2x Triangle` 自适应降质降采样，保证 `<= 12 KiB`）、`decode_jpeg_premul_bgra`（直接输出 `0xAARRGGBB` 预乘像素给 `oink-locator`），以及基于 `CGPreflightScreenCaptureAccess` 无弹窗守卫的 `capture_live_jpeg_thumbnail`。
  - `crates/together-render/native/render.m` 在 `together_render_window_focus` 中加入 Dock 最小化自动还原（`isMiniaturized -> deminiaturize:`）。

### 2.2 路由状态机与防卡键保证（`crates/oink-routing`）
- `crates/oink-routing/src/hotkey.rs` 新增 `matching_binding` 与 `matching_task_switcher_reverse`（当 `task_switcher` 本身不含 `Shift` 时，按住额外 `Shift` 可直接向后打开/步进）。
- `crates/oink-routing/src/router/task_switcher.rs` 与 `router.rs` / `mouse_hotkeys.rs`：
  - 新增 `StatusEvent::TaskSwitcher(TaskSwitcherEvent::{Step { reverse }, Commit, Cancel})`。
  - 当激活 `SwitcherHold` 状态时：触发键、`ArrowRight/Down`、`ArrowLeft/Up`、`Shift`、`Enter/Space`、`Escape` 一律记入 `Target::Dropped` 并遮蔽系统菜单激活，不会泄放到远程设备；此前已按下的修饰键保留原始目标并在物理抬起时按原目标正常发送 `Key { pressed: false }`；当 `hold.mods` 中的所有修饰键都物理松开时自动发出 `Commit`。
  - `crates/oink-routing/src/router/projected_portal.rs` 新增 `Router::activate_projected_portal(session_id)`；`focus_lock.rs` 在切换至物理节点时清理 `portal_cursor`。

### 2.3 跨平台原生 HUD 叠加层（`crates/oink-locator/src/switcher/`）
- 在 `crates/oink-locator/src/switcher/{mod.rs,raster.rs,macos.rs,windows.rs}` 实现 `SwitcherOverlay` 与纯 Rust 抗锯齿卡片光栅化器：
  - 支持至多 5 张居中窗口卡片（随选中项平滑滑动窗口）、实时缩略图宽高比居中剪裁绘制、模式徽标（`LOCAL` / `KVM` / `PROJECTED` / `FULLSCREEN`）与主题强调色选中环。
  - macOS 使用非激活顶层 `TogetherTaskSwitcherPanel`（`CanJoinAllSpaces | FullScreenAuxiliary | Stationary | IgnoresCycle`），可浮于全屏 Space 之上；Windows 侧实现 `WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_TRANSPARENT` + `UpdateLayeredWindow`。

### 2.4 `oink-agent` 与 `apps/oink` 集成
- `crates/oink-agent/src/switcher.rs` 聚合在线成员按组顺序（`device_order`）、视频查看会话状态（`Physical` vs `Projected`）、低帧率实况缩略图与壁纸降级缩略图；通过 `AgentApi::{task_switcher_state, task_switcher_step, task_switcher_commit, task_switcher_cancel}`、`ApiEvent::TaskSwitcherChanged` 与 `HotkeyAction::TaskSwitcher`（默认 `Ctrl+Alt+Tab` 启用）暴露给 UI 和 CLI。
- `apps/oink/src/switcher/TaskSwitcherOverlay.tsx` 提供可在主界面内点击跳转或 Esc 取消的同步交互视图；`apps/oink/src/settings/Shortcuts.tsx` 支持「打开设备切换器」快捷键自定义并修复了按住修饰键录制 `Tab` 组合键时被焦点切换拦截的问题；同步补全中/英/日/韩四语国际化翻译。

---

## 3. 验证清单与实测结论

- `oink-protocol`：`cargo test -p oink-protocol` 全套契约、黄金向量、schema 兼容性校验全部通过。
- `together-media` / `together-video` / `together-render`：全部单元与合成回环测试通过，含 NV12→RGB24 缩放、`<= 12 KiB` 自适应 JPEG 编码与 BGRA 解码验证。
- `oink-routing`：`cargo test -p oink-routing --no-fail-fast` 通过 `465/465` 库单元测试与 `3/3` 集成测试，覆盖远程聚焦下按住 `Ctrl+Alt+Tab`、`Shift+Tab` 反向、`Arrow` 步进、`Escape` 取消、松键自动提交及零卡键断言。
- `oink-locator`：`cargo test -p oink-locator`（`65/65` 通过）及 `--target x86_64-pc-windows-msvc` 纯静态检查通过。
- `oink-agent`：`video_nodes_tests::task_switcher_cycles_physical_and_projected_devices_with_live_thumbnails_and_clean_modifiers` 双节点真实 QUIC 集成测试通过，完整覆盖物理模式切换、`0x1407`/`0x1408` JPEG 缩略图拉取、回切本机与零卡键校验、`ScreenView` 开启后的投射模式识别与一键激活 + `I0` 键盘转发、`Escape` 取消不破坏现有投射会话、再切回本机退出传送门全流程。
- 前端与全仓：工作区全量 Rust 测试、`oink-ui` 测试、`clippy --workspace --all-targets -- -D warnings`、Windows 跨平台编译检查、`apps/oink` `typecheck` + `vitest` 与 Python `packaging/tests` 全部通过（见提交验证记录）。
