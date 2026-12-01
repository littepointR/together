# M6 — 无显示器虚拟显示与跨设备窗口级任务切换器

## 目标与定位

M6 完成 Together 路线的最终核心闭环：
1. **无物理显示器支持（Headless Virtual Display）**：当被控主机处于无外接显示器或合盖（clamshell）休眠前态时，通过原生虚拟显示器维持高分辨率 Retina / Per-Monitor-V2 DPI 输出，确保投射与键鼠坐标系连续稳定。
2. **跨设备窗口级枚举、单窗口隔离推流与任务切换**：各在线节点安全枚举顶层应用窗口并在 `together.windows/1` 上同步至任务切换器与右键菜单，支持一键激活远端窗口或打开单窗口独立视频投射会话。

## 核心设计清单

### 1. 虚拟显示器抽象层（`crates/together-virtual-display`）

- **`VirtualDisplaySpec` / `VirtualDisplay`（RAII 热插拔）**：支持 `640..=7680` × `480..=4320` 偶像素规格与 `15..=240 Hz` 刷新率校验，释放对象（`Drop`）时自动热拔出虚拟显示器。
- **macOS 后端（`native/virtual_display.m`）**：基于公共系统运行时动态解析 `CGVirtualDisplayDescriptor` / `CGVirtualDisplay` / `CGVirtualDisplayMode` / `CGVirtualDisplaySettings`，支持 Retina HiDPI 双倍像素缓冲配置；当运行环境缺少权限或系统禁止创建时返回 `VirtualDisplayError::PermissionOrEntitlement` 而不崩溃。
- **Windows 后端（`src/windows.rs`）**：通过 `CreateFileW` 探测伴生 UMDF2 驱动设备接口 `\\.\TogetherIddCx`，已安装时下发 `IOCTL_TOGETHER_VD_PLUG` / `IOCTL_TOGETHER_VD_UNPLUG` 控制包；未安装时向前端清晰上报 `VirtualDisplayError::DriverNotInstalled` 与探测状态。
- **`oink-agent` 管理协调（`crates/oink-agent/src/virtual_display.rs`）**：暴露 `AgentApi::{virtual_displays, create_virtual_display, remove_virtual_display}` 与 `ApiEvent::VirtualDisplaysChanged`（无原生表面/测试环境下自动使用 `Simulated` 虚拟显示器验证生命周期而不扰动宿主机桌面拓扑）。

### 2. 跨平台窗口枚举、激活与单窗口隔离采屏（`crates/together-capture`）

- **`CapturableWindow` / `list_windows()` / `activate_window(window_id)`**：
  - **macOS**：`list_windows()` 使用 `CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID)`，**全程不触发 Screen Recording 系统授权弹窗**；`activate_window` 通过 `kCGWindowOwnerPID` 唤醒对应 `NSRunningApplication`。
  - **Windows**：`EnumWindows` 过滤不可见、工具栏、UWP cloaked 隐藏与本进程窗口，通过 `DwmGetWindowAttribute(DWMWA_CLOAKED)`、`GetWindowTextW` 与 `QueryFullProcessImageNameW` 构建最多 64 条窗口列表；`activate_window` 通过 `IsIconic` + `SW_RESTORE` + `SetForegroundWindow` 前置目标窗口。
- **单窗口独立采集（`CaptureConfig::window_id`）**：
  - macOS 使用 `[[SCContentFilter alloc] initWithDesktopIndependentWindow:target_window]` 仅采集目标应用窗口画面（屏蔽桌面与其它窗口干扰）。
  - Windows WGC 使用 `IGraphicsCaptureItemInterop::CreateForWindow(HWND)` 仅捕获目标窗口内容。

### 3. 线协议扩展 `"together.windows/1"`（`oink-protocol` v1 & `together-video`）

在保持已冻结 `VideoOpen`（`0x1400`）向后兼容的前提下，于 `StreamKind::Video = 16` 追加如下受选装能力 `"together.windows/1"` 保护的消息：

| Type ID | 消息名称 | 语义说明 |
|---|---|---|
| `0x1409` | `VideoWindowListRequest` | 请求对端枚举当前可见顶层窗口（上限 `max_entries`） |
| `0x140a` | `VideoWindowList` | 返回最多 64 项 `RemoteWindowInfo`（`window_id` / `app_name` / `title` / 宽高） |
| `0x140b` | `VideoOpenWindow` | 打开指定 `window_id` 的单窗口低延迟 H.264 视频会话 |
| `0x140c` | `VideoActivateWindow` | 通知对端激活并将指定 `window_id` 置于前景 |

### 4. 任务切换器与前端交互（`oink-agent/src/{video.rs,switcher.rs}` & `apps/oink`）

- **`TaskSwitcherMode::Window`**：打开 `Ctrl+Alt+Tab` 任务切换器时同步下发 `0x1409` 刷新远端窗口列表，并在每个在线对端设备卡后追加最多 2 个顶层窗口条目（显示应用名称副标题与「应用窗口 / `WINDOW`」徽标）。选中提交后向对端发送 `VideoActivateWindow` 并打开/前置该单窗口的 `ScreenView` 与 `ProjectedPortal` 传送门。
- **设备右键菜单入口（`apps/oink/src/devices/DeviceMenu.tsx`）**：
  - 本机菜单新增 **「添加虚拟显示器 / 移除虚拟显示器」**。
  - 在线对端菜单新增 **「查看应用窗口」** 子菜单（含「刷新窗口列表」与逐窗口直达投射按钮）。

## 自动化验证

1. `crates/together-virtual-display`：规格合法性校验与 `probe_support()` 安全探测；macOS 与 `x86_64-pc-windows-msvc` 交叉编译通过。
2. `crates/together-capture`：`list_windows()` 无 TCC 弹窗枚举校验（macOS & Windows `x86_64-pc-windows-msvc`）。
3. `crates/oink-protocol`：`v1-fixtures -- --append-compatible` 兼容扩展登记与全套协议校验通过。
4. `crates/together-video`：`0x1409..=0x140c` 往返编码测试与 `SenderConfig::window_id` 单窗口发送端逻辑通过。
5. `crates/oink-agent`：`virtual_display_lifecycle_creates_lists_and_removes_simulated_displays` 与 `remote_window_enumeration_single_window_stream_and_task_switcher_window_activation`（真实双节点 QUIC `0x1409`/`0x140a`/`0x140b`/`0x140c` 全闭环）通过。
6. `apps/oink`：`TaskSwitcherOverlay.test.tsx` 与全量 Vitest / TypeScript 类型检查 + `packaging/tests` 通过。
