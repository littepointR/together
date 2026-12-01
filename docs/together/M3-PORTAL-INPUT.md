# M3 投射模式统一输入（窗口即传送门）记录

> 对应计划：[ROADMAP.md](ROADMAP.md) M3 阶段 · 架构总览：[ARCHITECTURE.md](ARCHITECTURE.md)

## 1. 核心目标与单通道铁律

Together 严格遵守单通道输入铁律：**投射窗口（`VideoWindow`）不引入任何独立键鼠控制协议或旁路注入线程**。本机光标进入或激活在线对端设备的投射画面区域后，`oink-routing::Router` 通过 Oink 已有的唯一 `I0` 有序输入通道发送 `ControlMsg::FocusEnter` / `MovePointerEnter` 与 `InputMotion` / `InputKey` / `InputButton` / `InputScroll`，并在本机通过 `Disposition::Swallow` 与 `CaptureMode::Remote` 屏蔽重复事件；剪贴板（`B0`）、音频（`M0`）与拖拽状态保持原链路正常工作。

## 2. 坐标几何与原生窗口观测（`oink-display::portal`、`together-render` & `together-video`）

- **`crates/oink-display/src/portal.rs`**：
  - 定义 `ProjectedPortal { session_id, target_device, target_display, target_display_id, local_viewport, active, fullscreen }`。
  - 实现 `aspect_fit_rect`：精确匹配 `AVLayerVideoGravityResizeAspect` 的居中黑边（letterbox / pillarbox）裁切，使仅真实画面内容区域作为有效输入传送门。
  - 实现 `clamp_half_open`、`map_viewport_to_remote`、`map_remote_to_viewport` 与 `resolve_target_display`：确保所有边界映射到对端显示器的半开区间 `[x, right) × [y, bottom)` 内，既能触及 `0..width-1` / `0..height-1` 任意边缘像素，又不会因局部移动误触对端的物理边缘传送门。
- **`crates/together-render` & `crates/together-video`**：
  - 导出跨平台 `WindowGeometry`（内容区在主屏左上角 Quartz 坐标系的 `x, y, width, height` 与 `active` / `fullscreen` 状态）。
  - macOS 原生层（`native/render.m`）开启 `NSWindowCollectionBehaviorFullScreenPrimary`，通过 `NSWindowDelegate` 与 `NSApplicationDidBecomeActiveNotification` / `DidResignActiveNotification` 实时回调 `on_geometry`，用独立 `geom_lock` 缓存供跨线程无锁阻塞读取，并新增 `VideoWindow::set_fullscreen(bool)` 与 `VideoReceiver::set_fullscreen(bool)`。

## 3. 统一输入路由状态机（`crates/oink-routing/src/router/projected_portal.rs`）

- **进入与点击重入**：
  - 窗口化模式下，当 `holder == me` 且允许离开时，光标滑入激活的 `ProjectedPortal.local_viewport` 立即触发 `hand_off_with_entry`，并将视口局部坐标精确映射到对端屏幕，返回 `Disposition::Swallow`。
  - 对仅在逻辑布局中隐藏物理跨屏（`device_hidden = true` / `screen_hidden = true`）的对端主机，自动复用 `ControlMsg::MovePointerEnter`（`0x1301`）完成显式投射传送门进入。
- **视平面精确缩放与防越界**：
  - 处于投射传送门控制期间，`local_motion` 将窗口内步进转换为远端目标屏绝对点对应的参考平面增量（`to_plane(remote_next) - to_plane(remote_cur)` 并抵消 `remote_pointer_gain`），经 `I0` 精确 1:1 驱动远端光标。
- **窗口化无缝脱离、拖拽锁定与全屏逃生**：
  - 窗口化且无按键阻塞时，光标移出 `local_viewport` 边界即刻 `reclaim_focus(exit_pos)` 无缝回到本机桌面对应点。
  - 按住鼠标键拖放（`ButtonHandoff::Block`）或处于全屏模式（`fullscreen: true`）或锁定状态时，光标锁定在视口边界内；用户按住逃生键（`lock_escape`，默认 `Alt` / `Option`）滑出边界或触发 `return_pointer_home()` 即可安全释放并记忆 `portal_escaped_session` 防误回吸，点击视口内可立即重新激活远端输入。
  - 窗口失活、最小化或关闭时自动收回本机焦点并确保已按下键随 `target` 正常释放。

## 4. 服务编排与桌面端交互（`oink-agent` & `apps/oink`）

- **`oink-agent`**：
  - 新增 `InputCommand::ProjectedPortals`、`InputThread::set_projected_portals` 与 `InputStatus::active_projected_portal`。
  - 扩展 `ScreenViewSession`（`fullscreen` / `portal_active`）与 `AgentApi::set_screen_view_fullscreen`（`Request::SetScreenViewFullscreen`）。
  - `video.rs` 的 `sync_projected_portals` 将原生窗口几何（或无头测试几何）与远端视频宽高比合成 `ProjectedPortal` 列表，实时同步给输入线程。
- **`apps/oink`**：
  - `DeviceMenu.tsx` 与 `App.tsx` 为正在查看的远端设备增加「全屏查看屏幕 / 退出全屏查看」上下文菜单动作，并补全中、英、日、韩四语本地化条目与 Vitest 单元测试。

## 5. 验证结果

1. **`oink-display` 与 `oink-routing` 单元测试**：
   - `oink-display::portal` 覆盖 16:9/16:10 letterbox 与 4:3/16:9 pillarbox、半开边界四角落点、双向映射往返及目标显示器匹配。
   - `oink-routing::router::projected_portal` 覆盖窗口化 2x 缩放与无缝脱离、按住左键边界锁定、全屏 `lock_escape` 逃生与点击重入、窗口失活焦点回收及隐藏物理屏幕 `MovePointerEnter` 进入（`4/4` 通过）。
2. **`oink-agent` 双节点真实 QUIC 集成测试**（`crates/oink-agent/src/video_nodes_tests.rs`）：
   - `projected_portal_routes_input_and_clipboard_over_quic_and_escapes_cleanly` 验证：真实 QUIC 配对与 `640×360@30fps` 视频建流后，经投射窗口进入控制远端、视口坐标比例映射、键盘/鼠标点击单走 `I0` 通道注入且本机 `Swallow`、控制期间 `B0` 剪贴板正常同步、全屏防误出 + `return_pointer_home` 召回、窗口化边界无缝退出全流程通过。
3. **前端与全仓回归**：`typecheck`、`vitest`（`107` 文件 / `1579` 用例）、工作区 Rust 测试与 `clippy` 全部通过（全量结果见本次提交验证记录）。
