// SPDX-License-Identifier: GPL-3.0-only

//! 跨设备任务切换器编排器（连接 `oink-routing` 按住循环事件、`oink-locator::switcher` 顶层 HUD、
//! `video` 低帧率实况缩略图与 `AgentApi` 状态同步）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::Engine;
use oink_foundation::DeviceId;
use oink_foundation::Rect;
use oink_locator::switcher::{SwitcherCard, SwitcherOverlay, SwitcherThumbnail, SwitcherView};
use oink_routing::{TaskSwitcherEvent, router};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;

use crate::api::{ApiError, ApiEvent, ApiResult, DeviceKey};
use crate::node::{Node, lock};
use crate::threads::input::InputCommand;
use crate::video::ScreenViewPhase;

/// 设备或窗口在任务切换器中的当前交互形态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskSwitcherMode {
    Local,
    Physical,
    Projected,
    Window,
}

/// 任务切换器中的单个设备或窗口条目（前后端共享 DTO）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSwitcherItem {
    pub device: DeviceKey,
    pub name: String,
    pub mode: TaskSwitcherMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
}

/// 任务切换器完整快照。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSwitcherState {
    pub open: bool,
    pub selected: usize,
    pub items: Vec<TaskSwitcherItem>,
}

#[derive(Default)]
struct InnerState {
    open: bool,
    selected: usize,
    items: Vec<TaskSwitcherItem>,
    wallpaper_cache: HashMap<DeviceId, (String, SwitcherThumbnail)>,
    refresh_task: Option<JoinHandle<()>>,
}

/// 挂在 `node::Inner` 上的任务切换器运行时状态。
#[derive(Default)]
pub(crate) struct State {
    surface: OnceLock<SwitcherOverlay>,
    inner: Mutex<InnerState>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwitcherState").finish_non_exhaustive()
    }
}

impl State {
    pub(crate) fn shutdown(&self) {
        let mut s = lock(&self.inner);
        s.open = false;
        s.selected = 0;
        s.items.clear();
        if let Some(task) = s.refresh_task.take() {
            task.abort();
        }
        drop(s);
        if let Some(surface) = self.surface.get() {
            surface.hide();
            surface.shutdown();
        }
    }
}

fn overlay(node: &Node) -> Option<&SwitcherOverlay> {
    if !node.inner.native_surfaces {
        return None;
    }
    Some(node.inner.switcher.surface.get_or_init(|| {
        SwitcherOverlay::platform().expect("task switcher overlay thread available when native surfaces enabled")
    }))
}

fn focused_device_and_portal(node: &Node) -> (DeviceId, Option<u32>) {
    let me = node.id();
    let views = crate::video::views(node);
    if let Some(active) = views.iter().find(|v| v.portal_active) {
        return (active.peer.0, Some(active.session_id));
    }
    let holder = node
        .input_status()
        .ok()
        .and_then(|s| s.group_focus.holder)
        .unwrap_or(me);
    (holder, None)
}

fn encode_jpeg_data_url(jpeg: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD;
    format!("data:image/jpeg;base64,{}", b64.encode(jpeg))
}

fn resolve_thumbnail_data(
    node: &Node,
    device: DeviceId,
    wallpaper_cache: &mut HashMap<DeviceId, (String, SwitcherThumbnail)>,
) -> (Option<String>, Option<SwitcherThumbnail>) {
    if let Some(live) = crate::video::thumbnail_for(node, device) {
        let thumb = SwitcherThumbnail {
            width: live.width,
            height: live.height,
            pixels: live.bgra,
        };
        return (Some(encode_jpeg_data_url(&live.jpeg)), Some(thumb));
    }
    if let Some((rev, jpeg)) = crate::wallpaper::primary_jpeg(node, device) {
        let thumb = if let Some((cached_rev, cached_thumb)) = wallpaper_cache.get(&device)
            && *cached_rev == rev
        {
            Some(cached_thumb.clone())
        } else if let Ok((w, h, bgra)) = together_video::thumbnail::decode_jpeg_premul_bgra(&jpeg, 320, 200) {
            let built = SwitcherThumbnail {
                width: w,
                height: h,
                pixels: Arc::from(bgra),
            };
            wallpaper_cache.insert(device, (rev, built.clone()));
            Some(built)
        } else {
            None
        };
        return (Some(encode_jpeg_data_url(&jpeg)), thumb);
    }
    (None, None)
}

fn build_roster_with_thumbs(
    node: &Node,
    wallpaper_cache: &mut HashMap<DeviceId, (String, SwitcherThumbnail)>,
) -> (Vec<TaskSwitcherItem>, Vec<Option<SwitcherThumbnail>>) {
    let Ok(group) = node.link_config() else {
        return (Vec::new(), Vec::new());
    };
    let applied = group.applied();
    let mut members: Vec<_> = group
        .members()
        .members
        .iter()
        .filter(|m| m.is_self || m.online)
        .cloned()
        .collect();
    // 始终将本机（Local）排在首位，其余在线设备按拓扑顺序紧随其后，应用窗口卡片追加在末尾，
    // 确保从物理/投射设备反向（Shift+Tab）可稳定直达本机，从本机正向（Tab）直达首台远端设备。
    members.sort_by_key(|m| (!m.is_self, oink_network::device_order::sort_key(&applied.device_order, m.device)));

    let views = crate::video::views(node);
    let (focused_dev, active_portal_sid) = focused_device_and_portal(node);

    let mut items = Vec::with_capacity(members.len());
    let mut thumbs = Vec::with_capacity(members.len());
    let mut window_items = Vec::new();
    let mut window_thumbs = Vec::new();
    for m in members {
        let peer_id = m.device;
        let peer_name = m.name.clone();
        let (mode, session_id, fullscreen) = if m.is_self {
            (TaskSwitcherMode::Local, None, false)
        } else if let Some(view) = views
            .iter()
            .find(|v| {
                v.peer.0 == peer_id
                    && v.window_id.is_none()
                    && active_portal_sid.is_some_and(|sid| sid == v.session_id)
                    && matches!(v.phase, ScreenViewPhase::Connecting | ScreenViewPhase::Streaming)
            })
            .or_else(|| {
                views.iter().find(|v| {
                    v.peer.0 == peer_id
                        && v.window_id.is_none()
                        && matches!(v.phase, ScreenViewPhase::Connecting | ScreenViewPhase::Streaming)
                })
            })
        {
            (TaskSwitcherMode::Projected, Some(view.session_id), view.fullscreen)
        } else {
            (TaskSwitcherMode::Physical, None, false)
        };
        let focused = peer_id == focused_dev && active_portal_sid.is_none_or(|sid| session_id == Some(sid));
        let (data_url, bgra) = resolve_thumbnail_data(node, peer_id, wallpaper_cache);
        items.push(TaskSwitcherItem {
            device: peer_id.into(),
            name: peer_name.clone(),
            mode,
            session_id,
            window_id: None,
            app_name: None,
            fullscreen,
            focused,
            thumbnail: data_url.clone(),
        });
        thumbs.push(bgra.clone());

        if !m.is_self {
            for win in crate::video::remote_windows_for(node, peer_id).into_iter().take(2) {
                let win_view = views.iter().find(|v| {
                    v.peer.0 == peer_id
                        && v.window_id == Some(win.window_id)
                        && matches!(v.phase, ScreenViewPhase::Connecting | ScreenViewPhase::Streaming)
                });
                let win_session = win_view.map(|v| v.session_id);
                let win_focused = win_session.is_some() && active_portal_sid == win_session;
                window_items.push(TaskSwitcherItem {
                    device: peer_id.into(),
                    name: win.title,
                    mode: TaskSwitcherMode::Window,
                    session_id: win_session,
                    window_id: Some(win.window_id),
                    app_name: Some(format!("{} · {}", win.app_name, peer_name)),
                    fullscreen: win_view.is_some_and(|v| v.fullscreen),
                    focused: win_focused,
                    thumbnail: data_url.clone(),
                });
                window_thumbs.push(bgra.clone());
            }
        }
    }
    items.extend(window_items);
    thumbs.extend(window_thumbs);
    (items, thumbs)
}

fn mode_badge(item: &TaskSwitcherItem) -> String {
    match item.mode {
        TaskSwitcherMode::Local => "LOCAL".into(),
        TaskSwitcherMode::Physical => "KVM".into(),
        TaskSwitcherMode::Projected if item.fullscreen => "FULLSCREEN".into(),
        TaskSwitcherMode::Projected => "PROJECTED".into(),
        TaskSwitcherMode::Window => "WINDOW".into(),
    }
}

fn primary_display_geometry(node: &Node) -> (Rect, f64) {
    let displays = node
        .inner
        .display_backend
        .as_ref()
        .and_then(|b| b.displays().ok())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| node.inner.initial_displays.clone());
    let primary = displays.iter().find(|d| d.is_primary).or_else(|| displays.first());
    if let Some(d) = primary {
        (d.bounds, d.pixels_per_unit().max(1.0))
    } else {
        (Rect::new(0.0, 0.0, 1440.0, 900.0), 1.0)
    }
}

fn present_overlay(node: &Node, state: &TaskSwitcherState, thumbs: &[Option<SwitcherThumbnail>]) {
    let Some(surface) = overlay(node) else {
        return;
    };
    if !state.open || state.items.is_empty() {
        surface.hide();
        return;
    }
    let (screen, ppu) = primary_display_geometry(node);
    let dark = node.inner.system_dark.load(std::sync::atomic::Ordering::Acquire);
    let settings = node.settings();
    let accent = settings.theme_accent.resolved(settings.theme_mode, dark).rgb();
    let cards = state
        .items
        .iter()
        .zip(thumbs.iter())
        .map(|(item, thumb)| SwitcherCard {
            name: item.name.clone(),
            mode_badge: mode_badge(item),
            active: item.focused,
            thumbnail: thumb.clone(),
        })
        .collect();
    surface.update(SwitcherView {
        cards,
        selected: state.selected,
        footer_hint: "RELEASE TO SWITCH".into(),
        screen,
        pixels_per_unit: ppu,
        dark,
        accent,
    });
}

fn hide_overlay_and_abort_refresh(node: &Node, s: &mut InnerState) {
    if let Some(task) = s.refresh_task.take() {
        task.abort();
    }
    if let Some(surface) = overlay(node) {
        surface.hide();
    }
}

fn spawn_thumbnail_refresh_loop(node: &Node) -> JoinHandle<()> {
    let node = node.clone();
    node.inner.rt.clone().spawn(async move {
        let mut windows_requested = false;
        for _tick in 0..15u8 {
            let peers = {
                let s = lock(&node.inner.switcher.inner);
                if !s.open {
                    return;
                }
                let mut list: Vec<DeviceId> = s
                    .items
                    .iter()
                    .map(|i| i.device.0)
                    .filter(|d| *d != node.id())
                    .collect();
                list.sort_unstable();
                list.dedup();
                list
            };
            if !peers.is_empty() {
                crate::video::request_thumbnails(&node, peers.clone());
                if !windows_requested {
                    crate::video::request_remote_windows(&node, peers);
                    windows_requested = true;
                }
            }
            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
    })
}

/// 查询当前任务切换器快照。
pub(crate) fn state(node: &Node) -> TaskSwitcherState {
    let mut s = lock(&node.inner.switcher.inner);
    if !s.open {
        let mut cache = std::mem::take(&mut s.wallpaper_cache);
        let (items, _) = build_roster_with_thumbs(node, &mut cache);
        s.wallpaper_cache = cache;
        return TaskSwitcherState {
            open: false,
            selected: items.iter().position(|i| i.focused).unwrap_or(0),
            items,
        };
    }
    TaskSwitcherState {
        open: true,
        selected: s.selected.min(s.items.len().saturating_sub(1)),
        items: s.items.clone(),
    }
}

/// 打开或步进任务切换器（`reverse = true` 时向后循环）。
pub(crate) fn step(node: &Node, reverse: bool) -> TaskSwitcherState {
    let (snapshot, thumbs) = {
        let mut s = lock(&node.inner.switcher.inner);
        let mut cache = std::mem::take(&mut s.wallpaper_cache);
        let (items, thumbs) = build_roster_with_thumbs(node, &mut cache);
        s.wallpaper_cache = cache;
        if items.is_empty() {
            s.open = false;
            s.selected = 0;
            s.items.clear();
            hide_overlay_and_abort_refresh(node, &mut s);
            return TaskSwitcherState::default();
        }
        let len = items.len();
        let next_idx = if !s.open {
            let base = items.iter().position(|i| i.focused).unwrap_or(0);
            if len == 1 {
                0
            } else if reverse {
                (base + len - 1) % len
            } else {
                (base + 1) % len
            }
        } else {
            let cur = s.selected.min(len - 1);
            if reverse {
                (cur + len - 1) % len
            } else {
                (cur + 1) % len
            }
        };
        let was_open = s.open;
        s.open = true;
        s.selected = next_idx;
        s.items = items.clone();
        if !was_open {
            if let Some(old) = s.refresh_task.take() {
                old.abort();
            }
            s.refresh_task = Some(spawn_thumbnail_refresh_loop(node));
        }
        (
            TaskSwitcherState {
                open: true,
                selected: next_idx,
                items,
            },
            thumbs,
        )
    };
    present_overlay(node, &snapshot, &thumbs);
    node.emit(ApiEvent::TaskSwitcherChanged(snapshot.clone()));
    snapshot
}

fn activate_item(node: &Node, item: &TaskSwitcherItem) -> ApiResult<()> {
    match item.mode {
        TaskSwitcherMode::Local => {
            if let Ok(input) = node.input_thread() {
                input.send(InputCommand::ReturnPointerHome);
            }
            Ok(())
        }
        TaskSwitcherMode::Physical => {
            if let Ok(input) = node.input_thread() {
                input.send(InputCommand::MovePointerTo(item.device.0));
            }
            Ok(())
        }
        TaskSwitcherMode::Projected => {
            if let Some(sid) = item.session_id {
                crate::video::focus_view_and_portal(node, sid)
            } else if let Ok(input) = node.input_thread() {
                input.send(InputCommand::MovePointerTo(item.device.0));
                Ok(())
            } else {
                Err(ApiError::Unavailable {
                    message: "输入线程不可用".into(),
                })
            }
        }
        TaskSwitcherMode::Window => {
            if let Some(sid) = item.session_id {
                crate::video::focus_view_and_portal(node, sid)
            } else if let Some(wid) = item.window_id {
                let _ = crate::video::activate_remote_window(node, item.device.0, wid);
                crate::video::open_view(
                    node,
                    crate::video::OpenScreenViewParams {
                        peer: item.device,
                        display_id: 0,
                        window_id: Some(wid),
                        window_title: Some(item.name.clone()),
                        max_width: 1920,
                        max_height: 1080,
                        fps: 30,
                    },
                )
                .map(|_| ())
            } else if let Ok(input) = node.input_thread() {
                input.send(InputCommand::MovePointerTo(item.device.0));
                Ok(())
            } else {
                Err(ApiError::Unavailable {
                    message: "输入线程不可用".into(),
                })
            }
        }
    }
}

/// 提交切换（切换到指定索引或当前选中的物理/投射设备）并关闭切换器。
pub(crate) fn commit(node: &Node, index: Option<usize>) -> TaskSwitcherState {
    let (chosen, snapshot) = {
        let mut s = lock(&node.inner.switcher.inner);
        if s.items.is_empty() || (!s.open && index.is_none()) {
            let cur_items = s.items.clone();
            s.open = false;
            hide_overlay_and_abort_refresh(node, &mut s);
            return TaskSwitcherState {
                open: false,
                selected: 0,
                items: cur_items,
            };
        }
        if s.items.is_empty() {
            let mut cache = std::mem::take(&mut s.wallpaper_cache);
            let (items, _) = build_roster_with_thumbs(node, &mut cache);
            s.wallpaper_cache = cache;
            s.items = items;
        }
        let target_idx = index.unwrap_or(s.selected).min(s.items.len().saturating_sub(1));
        let chosen = s.items.get(target_idx).cloned();
        s.open = false;
        s.selected = target_idx;
        hide_overlay_and_abort_refresh(node, &mut s);
        let snap = TaskSwitcherState {
            open: false,
            selected: target_idx,
            items: s.items.clone(),
        };
        (chosen, snap)
    };
    if let Some(item) = chosen
        && let Err(e) = activate_item(node, &item)
    {
        tracing::debug!(?e, "task switcher activation returned error");
    }
    node.emit(ApiEvent::TaskSwitcherChanged(snapshot.clone()));
    snapshot
}

/// 取消切换并隐藏面板。
pub(crate) fn cancel(node: &Node) -> TaskSwitcherState {
    let (was_open, snapshot) = {
        let mut s = lock(&node.inner.switcher.inner);
        let was_open = s.open;
        s.open = false;
        hide_overlay_and_abort_refresh(node, &mut s);
        (
            was_open,
            TaskSwitcherState {
                open: false,
                selected: s.selected.min(s.items.len().saturating_sub(1)),
                items: s.items.clone(),
            },
        )
    };
    if was_open {
        node.emit(ApiEvent::TaskSwitcherChanged(snapshot.clone()));
    }
    snapshot
}

/// 响应 `oink-routing` 发出的键盘按住循环控制事件。
pub(crate) fn on_router_event(node: &Node, event: TaskSwitcherEvent) {
    match event {
        TaskSwitcherEvent::Step { reverse } => {
            let _ = step(node, reverse);
        }
        TaskSwitcherEvent::Commit => {
            let _ = commit(node, None);
        }
        TaskSwitcherEvent::Cancel => {
            let _ = cancel(node);
        }
    }
}

/// 通过 CLI 或单次快捷键动作直接向下一台（支持物理/投射）步进并提交。
pub(crate) fn step_and_commit_once(node: &Node) {
    let _ = step(node, false);
    let _ = commit(node, None);
}

/// 当对端推送了新的低帧率实况缩略图时，若切换器正在打开，则实时重绘叠加层与 UI 列表。
pub(crate) fn on_thumbnail_updated(node: &Node, _peer: DeviceId) {
    refresh_open_overlay(node);
}

/// 当对端同步了新的可切换应用窗口列表时，若切换器正在打开，则实时刷新窗口卡片。
pub(crate) fn on_windows_updated(node: &Node, _peer: DeviceId) {
    refresh_open_overlay(node);
}

fn refresh_open_overlay(node: &Node) {
    let Some((snapshot, thumbs)) = ({
        let mut s = lock(&node.inner.switcher.inner);
        if !s.open {
            None
        } else {
            let mut cache = std::mem::take(&mut s.wallpaper_cache);
            let (items, thumbs) = build_roster_with_thumbs(node, &mut cache);
            s.wallpaper_cache = cache;
            let selected = s.selected.min(items.len().saturating_sub(1));
            s.items = items.clone();
            s.selected = selected;
            Some((
                TaskSwitcherState {
                    open: true,
                    selected,
                    items,
                },
                thumbs,
            ))
        }
    }) else {
        return;
    };
    present_overlay(node, &snapshot, &thumbs);
    node.emit(ApiEvent::TaskSwitcherChanged(snapshot));
}

/// 引用 `router::TaskSwitcherEvent` 以便编译器保持导入清洁。
#[allow(dead_code)]
fn _keep_import(_: router::TaskSwitcherEvent) {}
