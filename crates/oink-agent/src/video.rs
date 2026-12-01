// SPDX-License-Identifier: GPL-3.0-only

//! 跨设备屏幕查看会话编排（`oink-agent` 与 `together-video` 胶水层）。

use std::collections::{HashMap, VecDeque};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};
use std::thread::JoinHandle as ThreadHandle;
use std::time::{Duration, Instant};

use oink_foundation::DeviceId;
use oink_network::link::ModulePort;
use oink_protocol::v1::dto::{VideoCodecKind, VideoStopReason};
use serde::{Deserialize, Serialize};
use together_video::{
    CaptureSource, ReceiverConfig, RemoteWindowSpec, RenderSink, SenderConfig, VideoActivateWindowSpec, VideoError,
    VideoOpenWindowSpec, VideoReceiver, VideoSender, VideoWindowListRequestSpec, VideoWindowListSpec, WindowGeometry,
    wire::{
        VideoChunkSpec, VideoCloseSpec, VideoFeedbackSpec, VideoOpenSpec, VideoReadySpec, VideoResizeSpec,
        VideoThumbnailRequestSpec, VideoThumbnailSpec, VideoWireMessage,
    },
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::api::{ApiError, ApiEvent, ApiResult, DeviceKey};
use crate::node::{Node, lock};
use crate::streams::{StreamModule, video::VideoStreams};

/// 屏幕查看会话生命周期阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenViewPhase {
    Connecting,
    Streaming,
    Stopped,
    Failed,
}

/// 远端可切换与可单独投射的应用窗口信息。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteWindowEntry {
    pub window_id: u32,
    pub app_name: String,
    pub title: String,
    pub width: u16,
    pub height: u16,
}

/// 单个远端屏幕查看会话状态（通过 `AgentApi::screen_views` 与 `ApiEvent::ScreenViewsChanged` 暴露）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenViewSession {
    pub session_id: u32,
    pub peer: DeviceKey,
    pub peer_name: String,
    pub display_id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    pub phase: ScreenViewPhase,
    pub frames_decoded: u64,
    pub error: Option<String>,
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default)]
    pub portal_active: bool,
}

fn default_max_width() -> u16 {
    1920
}
fn default_max_height() -> u16 {
    1080
}
fn default_fps() -> u8 {
    30
}

/// 打开远端屏幕查看会话的请求参数。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenScreenViewParams {
    pub peer: DeviceKey,
    #[serde(default)]
    pub display_id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    #[serde(default = "default_max_width")]
    pub max_width: u16,
    #[serde(default = "default_max_height")]
    pub max_height: u16,
    #[serde(default = "default_fps")]
    pub fps: u8,
}

#[derive(Debug)]
enum VideoCommand {
    Open {
        session_id: u32,
        peer: DeviceId,
        peer_name: String,
        display_id: u32,
        window_id: Option<u32>,
        max_width: u16,
        max_height: u16,
        fps: u8,
    },
    Close {
        session_id: u32,
    },
    WindowClosed {
        peer: DeviceId,
        session_id: u32,
    },
    Focus {
        session_id: u32,
    },
    SetFullscreen {
        session_id: u32,
        fullscreen: bool,
    },
    WindowGeometryChanged {
        session_id: u32,
        geometry: WindowGeometry,
    },
    RequestThumbnails {
        peers: Vec<DeviceId>,
        max_width: u16,
        max_height: u16,
    },
    RequestWindows {
        peers: Vec<DeviceId>,
    },
    ActivateRemoteWindow {
        peer: DeviceId,
        window_id: u32,
    },
}

/// 已缓存的对端实况预览缩略图（JPEG + 预乘 BGRA）。
#[derive(Clone)]
pub(crate) struct CachedThumbnail {
    pub width: u16,
    pub height: u16,
    pub captured_at_ms: u64,
    pub jpeg: Vec<u8>,
    pub bgra: Arc<[u32]>,
}

impl std::fmt::Debug for CachedThumbnail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedThumbnail")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("captured_at_ms", &self.captured_at_ms)
            .field("jpeg_bytes", &self.jpeg.len())
            .finish()
    }
}

struct ViewerRecord {
    session_id: u32,
    peer: DeviceId,
    peer_name: String,
    display_id: u32,
    window_id: Option<u32>,
    window_title: Option<String>,
    width: u16,
    height: u16,
    fps: u8,
    phase: ScreenViewPhase,
    frames_decoded: Arc<AtomicU64>,
    error: Option<String>,
    fullscreen: bool,
    geometry: Option<WindowGeometry>,
}

impl ViewerRecord {
    fn snapshot(&self, active_portal: Option<u32>) -> ScreenViewSession {
        ScreenViewSession {
            session_id: self.session_id,
            peer: self.peer.into(),
            peer_name: self.peer_name.clone(),
            display_id: self.display_id,
            window_id: self.window_id,
            window_title: self.window_title.clone(),
            width: self.width,
            height: self.height,
            fps: self.fps,
            phase: self.phase,
            frames_decoded: self.frames_decoded.load(Ordering::Acquire),
            error: self.error.clone(),
            fullscreen: self.fullscreen || self.geometry.is_some_and(|g| g.fullscreen),
            portal_active: active_portal == Some(self.session_id),
        }
    }
}

#[derive(Default)]
struct SharedTable {
    viewers: Vec<ViewerRecord>,
    commands: VecDeque<VideoCommand>,
    thumbnails: HashMap<DeviceId, CachedThumbnail>,
    remote_windows: HashMap<DeviceId, Vec<RemoteWindowEntry>>,
}

/// 挂在 `node::Inner` 上的跨设备视频查看共享状态。
#[derive(Debug)]
pub(crate) struct State {
    table: Mutex<SharedTable>,
    next_session_id: AtomicU32,
    thumbnail_seq: AtomicU64,
    last_activated_window: AtomicU32,
    wake: Arc<tokio::sync::Notify>,
}

impl std::fmt::Debug for SharedTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedTable")
            .field("viewer_count", &self.viewers.len())
            .field("pending_commands", &self.commands.len())
            .field("thumbnail_count", &self.thumbnails.len())
            .field("remote_window_peers", &self.remote_windows.len())
            .finish()
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            table: Mutex::default(),
            next_session_id: AtomicU32::new(1),
            thumbnail_seq: AtomicU64::new(0),
            last_activated_window: AtomicU32::new(0),
            wake: Arc::new(tokio::sync::Notify::new()),
        }
    }
}

impl State {
    /// 关闭前清理状态并唤醒任务循环。
    pub(crate) fn shutdown(&self) {
        let mut t = lock(&self.table);
        t.commands.clear();
        t.viewers.clear();
        t.thumbnails.clear();
        t.remote_windows.clear();
        drop(t);
        self.wake.notify_one();
    }
}

/// 读取最近缓存的对端低帧率实况缩略图。
pub(crate) fn thumbnail_for(node: &Node, peer: DeviceId) -> Option<CachedThumbnail> {
    lock(&node.inner.video.table).thumbnails.get(&peer).cloned()
}

/// 查询已缓存的某台对端设备顶层窗口列表。
pub(crate) fn remote_windows_for(node: &Node, peer: DeviceId) -> Vec<RemoteWindowEntry> {
    lock(&node.inner.video.table)
        .remote_windows
        .get(&peer)
        .cloned()
        .unwrap_or_default()
}

/// 向在线对端请求刷新其可切换顶层窗口列表（`0x1409`）。
pub(crate) fn request_remote_windows(node: &Node, peers: Vec<DeviceId>) {
    if peers.is_empty() {
        return;
    }
    let mut t = lock(&node.inner.video.table);
    t.commands.push_back(VideoCommand::RequestWindows { peers });
    drop(t);
    node.inner.video.wake.notify_one();
}

/// 通知对端激活指定窗口（`0x140c`）。
pub(crate) fn activate_remote_window(node: &Node, peer: DeviceId, window_id: u32) -> ApiResult<()> {
    if peer == node.id() {
        return together_video::activate_window(window_id)
            .map_err(|e| ApiError::InvalidArgument { message: e.to_string() });
    }
    let group = node.link_config()?;
    if !group.members().members.iter().any(|m| m.device == peer) {
        return Err(ApiError::NotFound {
            message: "未在当前设备组中找到目标设备".into(),
        });
    }
    let mut t = lock(&node.inner.video.table);
    t.commands
        .push_back(VideoCommand::ActivateRemoteWindow { peer, window_id });
    drop(t);
    node.inner.video.wake.notify_one();
    Ok(())
}

/// 测试辅助：读取本节点最近一次收到的远端窗口激活 ID（无原生界面模式）。
#[cfg(test)]
pub(crate) fn last_activated_window_for_test(node: &Node) -> u32 {
    node.inner.video.last_activated_window.load(Ordering::Acquire)
}

/// 向在线对端发送低帧率缩略图刷新请求（由任务切换器打开期间调用）。
pub(crate) fn request_thumbnails(node: &Node, peers: Vec<DeviceId>) {
    if peers.is_empty() {
        return;
    }
    let mut t = lock(&node.inner.video.table);
    t.commands.push_back(VideoCommand::RequestThumbnails {
        peers,
        max_width: 320,
        max_height: 180,
    });
    drop(t);
    node.inner.video.wake.notify_one();
}

/// 将指定屏幕查看会话窗口前置（必要时取消最小化并切换到其 Space）且将 `I0` 输入切入其投射传送门。
pub(crate) fn focus_view_and_portal(node: &Node, session_id: u32) -> ApiResult<()> {
    let found = {
        let mut t = lock(&node.inner.video.table);
        if let Some(rec) = t.viewers.iter_mut().find(|v| {
            v.session_id == session_id && matches!(v.phase, ScreenViewPhase::Connecting | ScreenViewPhase::Streaming)
        }) {
            if let Some(geom) = rec.geometry.as_mut() {
                geom.active = true;
            }
            t.commands.push_back(VideoCommand::Focus { session_id });
            true
        } else {
            false
        }
    };
    if !found {
        return Err(ApiError::NotFound {
            message: format!("未找到屏幕查看会话 {session_id}"),
        });
    }
    sync_projected_portals(node);
    if let Some(input) = node.inner.input.get() {
        input.focus_projected_portal(session_id);
    }
    node.inner.video.wake.notify_one();
    emit_views(node);
    Ok(())
}

fn active_portal_id(node: &Node) -> Option<u32> {
    node.inner
        .input
        .get()
        .and_then(|input| input.status().active_projected_portal)
}

/// 查询当前活跃或失败的屏幕查看会话列表。
pub(crate) fn views(node: &Node) -> Vec<ScreenViewSession> {
    let active = active_portal_id(node);
    let t = lock(&node.inner.video.table);
    t.viewers.iter().map(|v| v.snapshot(active)).collect()
}

fn emit_views(node: &Node) {
    let snapshot = views(node);
    node.emit(ApiEvent::ScreenViewsChanged(snapshot));
}

fn sync_projected_portals(node: &Node) {
    let portals = {
        let t = lock(&node.inner.video.table);
        t.viewers
            .iter()
            .filter(|v| v.phase == ScreenViewPhase::Streaming)
            .filter_map(|v| {
                let g = v.geometry?;
                if !g.width.is_finite() || !g.height.is_finite() || g.width <= 0.0 || g.height <= 0.0 {
                    return None;
                }
                let container = oink_foundation::Rect::new(g.x, g.y, g.width, g.height);
                let local_viewport = if v.width > 0 && v.height > 0 {
                    oink_display::portal::aspect_fit_rect(container, f64::from(v.width), f64::from(v.height))
                } else {
                    container
                };
                Some(oink_routing::ProjectedPortal {
                    session_id: v.session_id,
                    target_device: v.peer,
                    target_display: None,
                    target_display_id: v.display_id,
                    local_viewport,
                    active: g.active,
                    fullscreen: v.fullscreen || g.fullscreen,
                })
            })
            .collect::<Vec<_>>()
    };
    if let Some(input) = node.inner.input.get() {
        input.set_projected_portals(portals);
    }
}

/// 打开指定在线对端设备的屏幕查看窗口（若该设备与显示器已有活动会话，则直接前置该窗口）。
pub(crate) fn open_view(node: &Node, params: OpenScreenViewParams) -> ApiResult<ScreenViewSession> {
    let peer = params.peer.0;
    if peer == node.id() {
        return Err(ApiError::InvalidArgument {
            message: "不能查看本机屏幕".into(),
        });
    }
    let group = node.link_config()?;
    if !group.members().members.iter().any(|m| m.device == peer) {
        return Err(ApiError::NotFound {
            message: "未在当前设备组中找到目标设备".into(),
        });
    }
    let peer_name = node.device_name(peer);

    let link_entry = node
        .links()
        .ok()
        .and_then(|l| l.links().by_peer(peer).map(|e| e.agreement.clone()));
    let config_agreement = group.peer_agreement(peer);
    let agreement_present = link_entry.is_some() || config_agreement.is_some();
    if !agreement_present {
        return Err(ApiError::Unavailable {
            message: "目标设备当前未连线".into(),
        });
    }
    let video_supported = link_entry.as_ref().is_some_and(|a| a.contains("together.video/1"))
        || config_agreement
            .as_ref()
            .is_some_and(|a| a.contains("together.video/1"));
    if !video_supported {
        return Err(ApiError::Unsupported {
            message: "目标设备不支持视频投射协议 (together.video/1)".into(),
        });
    }

    let target_window_id = params.window_id.filter(|&w| w != 0);
    if target_window_id.is_some() {
        let windows_supported = link_entry.as_ref().is_some_and(|a| a.contains("together.windows/1"))
            || config_agreement
                .as_ref()
                .is_some_and(|a| a.contains("together.windows/1"));
        if !windows_supported {
            return Err(ApiError::Unsupported {
                message: "目标设备不支持跨设备窗口查看协议 (together.windows/1)".into(),
            });
        }
    }

    let max_width = params.max_width.clamp(320, 3840);
    let max_height = params.max_height.clamp(240, 2160);
    let fps = params.fps.clamp(5, 60);

    {
        let mut t = lock(&node.inner.video.table);
        if let Some(existing) = t.viewers.iter().find(|v| {
            v.peer == peer
                && v.display_id == params.display_id
                && v.window_id == target_window_id
                && matches!(v.phase, ScreenViewPhase::Connecting | ScreenViewPhase::Streaming)
        }) {
            let sid = existing.session_id;
            let snap = existing.snapshot(active_portal_id(node));
            t.commands.push_back(VideoCommand::Focus { session_id: sid });
            drop(t);
            node.inner.video.wake.notify_one();
            return Ok(snap);
        }
        // 移除该设备先前残留的 failed 记录，开启全新会话。
        t.viewers
            .retain(|v| !(v.peer == peer && v.display_id == params.display_id && v.window_id == target_window_id));

        let session_id = node.inner.video.next_session_id.fetch_add(1, Ordering::Relaxed);
        let record = ViewerRecord {
            session_id,
            peer,
            peer_name: peer_name.clone(),
            display_id: params.display_id,
            window_id: target_window_id,
            window_title: params.window_title.clone(),
            width: 0,
            height: 0,
            fps,
            phase: ScreenViewPhase::Connecting,
            frames_decoded: Arc::new(AtomicU64::new(0)),
            error: None,
            fullscreen: false,
            geometry: None,
        };
        let snap = record.snapshot(active_portal_id(node));
        t.viewers.push(record);
        t.commands.push_back(VideoCommand::Open {
            session_id,
            peer,
            peer_name,
            display_id: params.display_id,
            window_id: target_window_id,
            max_width,
            max_height,
            fps,
        });
        drop(t);
        node.inner.video.wake.notify_one();
        emit_views(node);
        Ok(snap)
    }
}

/// 关闭指定屏幕查看会话。
pub(crate) fn close_view(node: &Node, session_id: u32) -> ApiResult<()> {
    let mut t = lock(&node.inner.video.table);
    let pos = t
        .viewers
        .iter()
        .position(|v| v.session_id == session_id)
        .ok_or_else(|| ApiError::NotFound {
            message: format!("未找到屏幕查看会话 {session_id}"),
        })?;
    t.viewers.remove(pos);
    t.commands.push_back(VideoCommand::Close { session_id });
    drop(t);
    sync_projected_portals(node);
    node.inner.video.wake.notify_one();
    emit_views(node);
    Ok(())
}

/// 切换指定屏幕查看会话的全屏状态。
pub(crate) fn set_view_fullscreen(node: &Node, session_id: u32, fullscreen: bool) -> ApiResult<ScreenViewSession> {
    let active = active_portal_id(node);
    let snap = {
        let mut t = lock(&node.inner.video.table);
        let rec = t
            .viewers
            .iter_mut()
            .find(|v| v.session_id == session_id)
            .ok_or_else(|| ApiError::NotFound {
                message: format!("未找到屏幕查看会话 {session_id}"),
            })?;
        rec.fullscreen = fullscreen;
        if let Some(geom) = rec.geometry.as_mut() {
            geom.fullscreen = fullscreen;
        }
        let snap = rec.snapshot(active);
        t.commands
            .push_back(VideoCommand::SetFullscreen { session_id, fullscreen });
        snap
    };
    sync_projected_portals(node);
    node.inner.video.wake.notify_one();
    emit_views(node);
    Ok(snap)
}

/// 测试辅助：为 headless 查看会话注入窗口几何坐标并立即同步投射传送门。
#[cfg(test)]
pub(crate) fn set_portal_geometry_for_test(
    node: &Node,
    session_id: u32,
    geometry: Option<WindowGeometry>,
) -> ApiResult<()> {
    {
        let mut t = lock(&node.inner.video.table);
        let rec = t
            .viewers
            .iter_mut()
            .find(|v| v.session_id == session_id)
            .ok_or_else(|| ApiError::NotFound {
                message: format!("未找到屏幕查看会话 {session_id}"),
            })?;
        rec.geometry = geometry;
        rec.fullscreen = geometry.is_some_and(|g| g.fullscreen);
    }
    sync_projected_portals(node);
    emit_views(node);
    Ok(())
}

enum SenderControl {
    RequestKeyframe,
    Feedback(VideoFeedbackSpec),
    Resize(VideoResizeSpec),
    Stop,
}

enum SenderEvent {
    Chunks {
        peer: DeviceId,
        session_id: u32,
        chunks: Vec<VideoChunkSpec>,
    },
    Failed {
        peer: DeviceId,
        session_id: u32,
        reason: VideoStopReason,
    },
    ThumbnailReady {
        peer: DeviceId,
        spec: VideoThumbnailSpec,
    },
    WindowListReady {
        peer: DeviceId,
        spec: VideoWindowListSpec,
    },
}

struct OutgoingSession {
    session_id: u32,
    stop: Arc<AtomicBool>,
    ctrl_tx: std::sync::mpsc::Sender<SenderControl>,
    thread: Option<ThreadHandle<()>>,
}

impl OutgoingSession {
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.ctrl_tx.send(SenderControl::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = std::thread::Builder::new()
                .name("together-video-join".into())
                .spawn(move || {
                    let _ = thread.join();
                });
        }
    }
}

impl Drop for OutgoingSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct IncomingSession {
    session_id: u32,
    peer: DeviceId,
    peer_name: String,
    window_title: Option<String>,
    width: u16,
    height: u16,
    receiver: Option<VideoReceiver>,
}

/// 启动 `together.video/1` 后台会话运行时。
pub(crate) fn start(node: Node, port: ModulePort, native_surfaces: bool) -> anyhow::Result<JoinHandle<()>> {
    let links = node.links()?;
    let group = node.link_config()?;
    let mut port = port;
    let mut streams = VideoStreams::new(links, group.clone());
    let wake = streams.wake();
    let mut changes = group.subscribe();
    let mut stop = node.stop_receiver();
    let app_wake = Arc::clone(&node.inner.video.wake);

    Ok(tokio::spawn(async move {
        let (tx_events, mut rx_events) = mpsc::channel::<SenderEvent>(64);
        let mut outgoing: HashMap<DeviceId, OutgoingSession> = HashMap::new();
        let mut incoming: HashMap<(DeviceId, u32), IncomingSession> = HashMap::new();
        let mut thumb_last_reply: HashMap<DeviceId, Instant> = HashMap::new();

        loop {
            let deadline = streams.deadline();
            tokio::select! {
                _ = stop.changed() => break,
                _ = wait_until(deadline) => {},
                _ = wake.notified() => {},
                _ = app_wake.notified() => {},
                Some(ev) = rx_events.recv() => {
                    handle_sender_event(&mut streams, &mut outgoing, ev, Instant::now());
                }
                change = changes.next() => match change {
                    Some(crate::config_module::ConfigChange::Facts { device, capabilities_changed }) => {
                        streams.facts_changed(device, capabilities_changed);
                    }
                    Some(crate::config_module::ConfigChange::State { .. }) => {
                        let paused = group.applied().paused;
                        streams.pause_changed(paused);
                        if paused {
                            stop_all_sessions(&node, &mut streams, &mut outgoing, &mut incoming, VideoStopReason::UserRequested);
                        }
                    }
                    Some(_) => {}
                    None => break,
                },
                event = port.next() => match event {
                    Some(oink_network::link::ModuleEvent::LinkReady { link, peer }) => streams.link_ready(link, peer),
                    Some(oink_network::link::ModuleEvent::LinkLost { link, peer, reason }) => streams.link_lost(link, peer, reason),
                    Some(oink_network::link::ModuleEvent::Inbound(s)) => streams.inbound(s),
                    Some(oink_network::link::ModuleEvent::InboundLow(op)) => streams.inbound_low(*op),
                    Some(oink_network::link::ModuleEvent::StreamClosed { stream, reason }) => streams.stream_closed(stream, reason),
                    Some(oink_network::link::ModuleEvent::PathChanged { .. })
                    | Some(oink_network::link::ModuleEvent::ProtocolViolation { .. }) => {}
                    None => break,
                }
            }

            let now = Instant::now();

            // 1. 清理断链对端的会话。
            for lost_peer in streams.take_lost_peers() {
                if let Some(mut tx) = outgoing.remove(&lost_peer) {
                    tx.shutdown();
                }
                let keys: Vec<_> = incoming.keys().filter(|(p, _)| *p == lost_peer).copied().collect();
                for k in keys {
                    incoming.remove(&k);
                }
                update_viewers_on_peer_lost(&node, lost_peer);
            }
            streams.take_closed_streams();

            // 2. 处理来自 API / 原生窗口回调的本地命令。
            let commands = {
                let mut t = lock(&node.inner.video.table);
                t.commands.drain(..).collect::<Vec<_>>()
            };
            for cmd in commands {
                handle_local_command(&node, &mut streams, &mut incoming, cmd, now);
            }

            // 3. 处理收到的对端协议消息。
            for (peer, msg) in streams.poll(now) {
                handle_inbound_message(
                    &node,
                    &mut streams,
                    &mut outgoing,
                    &mut incoming,
                    &mut thumb_last_reply,
                    &tx_events,
                    native_surfaces,
                    peer,
                    msg,
                    now,
                );
            }
        }

        for (_, mut tx) in outgoing.drain() {
            tx.shutdown();
        }
        incoming.clear();
    }))
}

async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
        None => std::future::pending::<()>().await,
    }
}

fn handle_sender_event(
    streams: &mut VideoStreams,
    outgoing: &mut HashMap<DeviceId, OutgoingSession>,
    event: SenderEvent,
    now: Instant,
) {
    match event {
        SenderEvent::Chunks {
            peer,
            session_id,
            chunks,
        } => {
            let Some(out) = outgoing.get(&peer).filter(|o| o.session_id == session_id) else {
                return;
            };
            for chunk in chunks {
                if let Ok(msg) = chunk.to_protocol_message()
                    && let Err(err) = streams.send(peer, &msg, now)
                {
                    tracing::warn!(?peer, session_id, ?err, "dropping video chunk due to send error");
                    if matches!(err, oink_network::link::PostError::Full) {
                        let _ = out.ctrl_tx.send(SenderControl::RequestKeyframe);
                    }
                    break;
                }
            }
        }
        SenderEvent::Failed {
            peer,
            session_id,
            reason,
        } => {
            if outgoing.get(&peer).is_some_and(|o| o.session_id == session_id) {
                tracing::warn!(?peer, session_id, ?reason, "video sender failed; closing remote view");
                if let Some(mut tx) = outgoing.remove(&peer) {
                    tx.shutdown();
                }
                if let Ok(msg) = (VideoCloseSpec { session_id, reason }).to_protocol_message() {
                    let _ = streams.send(peer, &msg, now);
                }
            }
        }
        SenderEvent::ThumbnailReady { peer, spec } => {
            if !streams.is_paused()
                && streams.supports_thumbnails(peer)
                && let Ok(msg) = spec.to_protocol_message()
            {
                let _ = streams.send(peer, &msg, now);
            }
        }
        SenderEvent::WindowListReady { peer, spec } => {
            if !streams.is_paused()
                && streams.supports_windows(peer)
                && let Ok(msg) = spec.to_protocol_message()
            {
                let _ = streams.send(peer, &msg, now);
            }
        }
    }
}

fn stop_all_sessions(
    node: &Node,
    streams: &mut VideoStreams,
    outgoing: &mut HashMap<DeviceId, OutgoingSession>,
    incoming: &mut HashMap<(DeviceId, u32), IncomingSession>,
    reason: VideoStopReason,
) {
    let now = Instant::now();
    for (peer, mut tx) in outgoing.drain() {
        let session_id = tx.session_id;
        tx.shutdown();
        if let Ok(msg) = (VideoCloseSpec { session_id, reason }).to_protocol_message() {
            let _ = streams.send(peer, &msg, now);
        }
    }
    let closed_keys: Vec<_> = incoming.keys().copied().collect();
    incoming.clear();
    if !closed_keys.is_empty() {
        let mut t = lock(&node.inner.video.table);
        t.viewers.clear();
        drop(t);
        sync_projected_portals(node);
        emit_views(node);
    }
}

fn update_viewers_on_peer_lost(node: &Node, peer: DeviceId) {
    let changed = {
        let mut t = lock(&node.inner.video.table);
        let before = t.viewers.len();
        t.viewers.retain(|v| v.peer != peer);
        t.thumbnails.remove(&peer);
        t.remote_windows.remove(&peer);
        t.viewers.len() != before
    };
    if changed {
        sync_projected_portals(node);
        emit_views(node);
    }
}

fn handle_local_command(
    node: &Node,
    streams: &mut VideoStreams,
    incoming: &mut HashMap<(DeviceId, u32), IncomingSession>,
    cmd: VideoCommand,
    now: Instant,
) {
    match cmd {
        VideoCommand::Open {
            session_id,
            peer,
            peer_name,
            display_id,
            window_id,
            max_width,
            max_height,
            fps,
        } => {
            let window_title = {
                let t = lock(&node.inner.video.table);
                t.viewers
                    .iter()
                    .find(|v| v.session_id == session_id)
                    .and_then(|v| v.window_title.clone())
            };
            let msg_res = if let Some(wid) = window_id {
                (VideoOpenWindowSpec {
                    session_id,
                    window_id: wid,
                    max_width,
                    max_height,
                    fps,
                    codec: VideoCodecKind::H264,
                })
                .to_protocol_message()
            } else {
                (VideoOpenSpec {
                    session_id,
                    display_id,
                    max_width,
                    max_height,
                    fps,
                    codec: VideoCodecKind::H264,
                })
                .to_protocol_message()
            };
            match msg_res.map(|m| streams.send(peer, &m, now)) {
                Ok(Ok(())) => {
                    tracing::info!(?peer, session_id, ?window_id, "sent VideoOpen/VideoOpenWindow");
                    incoming.insert(
                        (peer, session_id),
                        IncomingSession {
                            session_id,
                            peer,
                            peer_name,
                            window_title,
                            width: 0,
                            height: 0,
                            receiver: None,
                        },
                    );
                }
                Ok(Err(err)) => {
                    mark_viewer_failed(node, session_id, format!("发送打开屏幕请求失败：{err:?}"));
                }
                Err(err) => {
                    mark_viewer_failed(node, session_id, format!("构造打开屏幕消息失败：{err}"));
                }
            }
        }
        VideoCommand::Close { session_id } => {
            if let Some((key, _session)) = incoming
                .iter()
                .find(|((_, sid), _)| *sid == session_id)
                .map(|(k, _)| (*k, ()))
                && let Some(session) = incoming.remove(&key)
                && let Ok(msg) = (VideoCloseSpec {
                    session_id: session.session_id,
                    reason: VideoStopReason::ViewerClosed,
                })
                .to_protocol_message()
            {
                let _ = streams.send(session.peer, &msg, now);
            }
        }
        VideoCommand::WindowClosed { peer, session_id } => {
            incoming.remove(&(peer, session_id));
            let changed = {
                let mut t = lock(&node.inner.video.table);
                let before = t.viewers.len();
                t.viewers.retain(|v| v.session_id != session_id);
                t.viewers.len() != before
            };
            if changed {
                sync_projected_portals(node);
                emit_views(node);
            }
            if let Ok(msg) = (VideoCloseSpec {
                session_id,
                reason: VideoStopReason::ViewerClosed,
            })
            .to_protocol_message()
            {
                let _ = streams.send(peer, &msg, now);
            }
        }
        VideoCommand::Focus { session_id } => {
            if let Some(session) = incoming.values().find(|s| s.session_id == session_id)
                && let Some(rx) = &session.receiver
            {
                rx.focus();
            }
        }
        VideoCommand::SetFullscreen { session_id, fullscreen } => {
            if let Some(session) = incoming.values().find(|s| s.session_id == session_id)
                && let Some(rx) = &session.receiver
            {
                rx.set_fullscreen(fullscreen);
            }
        }
        VideoCommand::WindowGeometryChanged { session_id, geometry } => {
            let changed = {
                let mut t = lock(&node.inner.video.table);
                if let Some(rec) = t.viewers.iter_mut().find(|v| v.session_id == session_id) {
                    rec.geometry = Some(geometry);
                    rec.fullscreen = geometry.fullscreen;
                    true
                } else {
                    false
                }
            };
            if changed {
                sync_projected_portals(node);
                emit_views(node);
            }
        }
        VideoCommand::RequestThumbnails {
            peers,
            max_width,
            max_height,
        } => {
            if streams.is_paused() {
                return;
            }
            for peer in peers {
                if streams.supports_thumbnails(peer)
                    && let Ok(msg) = (VideoThumbnailRequestSpec {
                        display_id: 0,
                        max_width,
                        max_height,
                    })
                    .to_protocol_message()
                {
                    let _ = streams.send(peer, &msg, now);
                }
            }
        }
        VideoCommand::RequestWindows { peers } => {
            if streams.is_paused() {
                return;
            }
            for peer in peers {
                if streams.supports_windows(peer)
                    && let Ok(msg) = (VideoWindowListRequestSpec { max_entries: 32 }).to_protocol_message()
                {
                    let _ = streams.send(peer, &msg, now);
                }
            }
        }
        VideoCommand::ActivateRemoteWindow { peer, window_id } => {
            if streams.is_paused() || !streams.supports_windows(peer) {
                return;
            }
            if let Ok(msg) = (VideoActivateWindowSpec { window_id }).to_protocol_message() {
                let _ = streams.send(peer, &msg, now);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn start_outgoing_sender(
    streams: &mut VideoStreams,
    outgoing: &mut HashMap<DeviceId, OutgoingSession>,
    tx_events: &mpsc::Sender<SenderEvent>,
    native_surfaces: bool,
    peer: DeviceId,
    session_id: u32,
    display_id: u32,
    window_id: Option<u32>,
    max_width: u16,
    max_height: u16,
    fps: u8,
    now: Instant,
) {
    if streams.is_paused() {
        if let Ok(close) = (VideoCloseSpec {
            session_id,
            reason: VideoStopReason::UserRequested,
        })
        .to_protocol_message()
        {
            let _ = streams.send(peer, &close, now);
        }
        return;
    }
    if std::env::var_os("OINK_VIDEO_FORCE_PERMISSION_DENIED").is_some_and(|v| v == "1") {
        tracing::warn!(?peer, session_id, "forcing video permission denied for test");
        if let Ok(msg) = (VideoCloseSpec {
            session_id,
            reason: VideoStopReason::PermissionDenied,
        })
        .to_protocol_message()
        {
            let _ = streams.send(peer, &msg, now);
        }
        return;
    }
    if let Some(mut old) = outgoing.remove(&peer) {
        old.shutdown();
    }
    let fallback_synthetic = std::env::var_os("OINK_VIDEO_FALLBACK_SYNTHETIC").is_some_and(|v| v == "1");
    let source = if native_surfaces {
        if cfg!(target_os = "macos") && !together_video::preflight_permission() {
            if fallback_synthetic {
                tracing::info!(
                    ?peer,
                    session_id,
                    "screen recording ungranted; using synthetic fallback source"
                );
                CaptureSource::Synthetic {
                    width: u32::from(max_width.clamp(320, 1920)),
                    height: u32::from(max_height.clamp(240, 1080)),
                    fps: fps.clamp(5, 60),
                }
            } else {
                static MAC_SCREEN_PROMPTED: AtomicBool = AtomicBool::new(false);
                if !MAC_SCREEN_PROMPTED.swap(true, Ordering::AcqRel) {
                    let _ = std::thread::Builder::new()
                        .name("together-screen-perm".into())
                        .spawn(|| {
                            let _ = together_video::request_permission();
                        });
                }
                tracing::warn!(
                    ?peer,
                    session_id,
                    "screen recording permission denied; rejecting VideoOpen"
                );
                if let Ok(msg) = (VideoCloseSpec {
                    session_id,
                    reason: VideoStopReason::PermissionDenied,
                })
                .to_protocol_message()
                {
                    let _ = streams.send(peer, &msg, now);
                }
                return;
            }
        } else {
            CaptureSource::ScreenCaptureKit
        }
    } else {
        CaptureSource::Synthetic {
            width: u32::from(max_width.clamp(320, 1280)),
            height: u32::from(max_height.clamp(240, 720)),
            fps: fps.clamp(5, 60),
        }
    };
    let cfg = SenderConfig {
        session_id,
        display_id,
        window_id,
        max_width: max_width.clamp(320, 3840),
        max_height: max_height.clamp(240, 2160),
        fps: fps.clamp(5, 60),
        bitrate_bps: 6_000_000,
        min_bitrate_bps: 1_000_000,
        max_bitrate_bps: 16_000_000,
        source,
    };
    match VideoSender::start(cfg) {
        Ok(sender) => {
            let (width, height) = sender.actual_dimensions();
            tracing::info!(
                ?peer,
                session_id,
                display_id = sender.actual_display_id(),
                width,
                height,
                fps = sender.fps(),
                "started VideoSender; sending VideoReady"
            );
            let ready = VideoReadySpec {
                session_id,
                display_id: sender.actual_display_id(),
                width,
                height,
                fps: sender.fps(),
                codec: VideoCodecKind::H264,
            };
            if let Ok(msg) = ready.to_protocol_message() {
                let _ = streams.send(peer, &msg, now);
            }
            let stop = Arc::new(AtomicBool::new(false));
            let stop_thread = Arc::clone(&stop);
            let (ctrl_tx, ctrl_rx) = std::sync::mpsc::channel();
            let ev_tx = tx_events.clone();
            let thread = std::thread::Builder::new()
                .name(format!("together-video-tx-{session_id}"))
                .spawn(move || run_sender_thread(peer, session_id, sender, stop_thread, ctrl_rx, ev_tx))
                .ok();
            outgoing.insert(
                peer,
                OutgoingSession {
                    session_id,
                    stop,
                    ctrl_tx,
                    thread,
                },
            );
        }
        Err(err) => {
            tracing::warn!(?peer, session_id, %err, "VideoSender::start failed");
            let reason = match err {
                VideoError::PermissionDenied => VideoStopReason::PermissionDenied,
                VideoError::Unsupported => VideoStopReason::Unsupported,
                VideoError::Capture(_) => VideoStopReason::CaptureUnavailable,
                _ => VideoStopReason::InternalError,
            };
            if let Ok(msg) = (VideoCloseSpec { session_id, reason }).to_protocol_message() {
                let _ = streams.send(peer, &msg, now);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_inbound_message(
    node: &Node,
    streams: &mut VideoStreams,
    outgoing: &mut HashMap<DeviceId, OutgoingSession>,
    incoming: &mut HashMap<(DeviceId, u32), IncomingSession>,
    thumb_last_reply: &mut HashMap<DeviceId, Instant>,
    tx_events: &mpsc::Sender<SenderEvent>,
    native_surfaces: bool,
    peer: DeviceId,
    msg: VideoWireMessage,
    now: Instant,
) {
    match msg {
        VideoWireMessage::Open(req) => {
            tracing::info!(
                ?peer,
                session_id = req.session_id,
                paused = streams.is_paused(),
                "received VideoOpen"
            );
            start_outgoing_sender(
                streams,
                outgoing,
                tx_events,
                native_surfaces,
                peer,
                req.session_id,
                req.display_id,
                None,
                req.max_width,
                req.max_height,
                req.fps,
                now,
            );
        }
        VideoWireMessage::OpenWindow(req) => {
            tracing::info!(
                ?peer,
                session_id = req.session_id,
                window_id = req.window_id,
                "received VideoOpenWindow"
            );
            start_outgoing_sender(
                streams,
                outgoing,
                tx_events,
                native_surfaces,
                peer,
                req.session_id,
                0,
                Some(req.window_id),
                req.max_width,
                req.max_height,
                req.fps,
                now,
            );
        }
        VideoWireMessage::Ready(ready) => {
            tracing::info!(
                ?peer,
                session_id = ready.session_id,
                width = ready.width,
                height = ready.height,
                "received VideoReady"
            );
            let Some(session) = incoming.get_mut(&(peer, ready.session_id)) else {
                return;
            };
            let (win_w, win_h) = clamp_window_pt(ready.width, ready.height);
            let close_node = node.clone();
            let geom_node = node.clone();
            let sid = ready.session_id;
            let title = match session.window_title.as_deref() {
                Some(t) if !t.is_empty() => format!("{} ({t}) — Together", session.peer_name),
                _ => format!("{} — Together", session.peer_name),
            };
            let receiver_res = VideoReceiver::new_with_callbacks(
                ReceiverConfig {
                    session_id: sid,
                    title,
                    width_pt: win_w,
                    height_pt: win_h,
                    render_sink: if native_surfaces {
                        RenderSink::Window
                    } else {
                        RenderSink::Headless
                    },
                    ..Default::default()
                },
                move || {
                    let mut t = lock(&close_node.inner.video.table);
                    t.commands
                        .push_back(VideoCommand::WindowClosed { peer, session_id: sid });
                    drop(t);
                    close_node.inner.video.wake.notify_one();
                },
                move |geometry| {
                    let mut t = lock(&geom_node.inner.video.table);
                    t.commands.push_back(VideoCommand::WindowGeometryChanged {
                        session_id: sid,
                        geometry,
                    });
                    drop(t);
                    geom_node.inner.video.wake.notify_one();
                },
            );
            match receiver_res {
                Ok(rx) => {
                    let initial_geom = rx.window_geometry();
                    session.width = ready.width;
                    session.height = ready.height;
                    session.receiver = Some(rx);
                    {
                        let mut t = lock(&node.inner.video.table);
                        if let Some(rec) = t.viewers.iter_mut().find(|v| v.session_id == sid) {
                            rec.display_id = ready.display_id;
                            rec.width = ready.width;
                            rec.height = ready.height;
                            rec.fps = ready.fps;
                            rec.phase = ScreenViewPhase::Streaming;
                            rec.error = None;
                            if let Some(g) = initial_geom {
                                rec.geometry = Some(g);
                                rec.fullscreen = g.fullscreen;
                            }
                        }
                    }
                    sync_projected_portals(node);
                    emit_views(node);
                }
                Err(err) => {
                    tracing::warn!(?peer, session_id = ready.session_id, %err, "VideoReceiver initialization failed");
                    incoming.remove(&(peer, ready.session_id));
                    mark_viewer_failed(node, ready.session_id, err.to_string());
                    if let Ok(close) = (VideoCloseSpec {
                        session_id: ready.session_id,
                        reason: VideoStopReason::InternalError,
                    })
                    .to_protocol_message()
                    {
                        let _ = streams.send(peer, &close, now);
                    }
                }
            }
        }
        VideoWireMessage::Close(close) => {
            tracing::info!(?peer, session_id = close.session_id, reason = ?close.reason, "received VideoClose");
            if outgoing.get(&peer).is_some_and(|o| o.session_id == close.session_id)
                && let Some(mut tx) = outgoing.remove(&peer)
            {
                tx.shutdown();
            }
            if incoming.remove(&(peer, close.session_id)).is_some() {
                if close.reason == VideoStopReason::ViewerClosed || close.reason == VideoStopReason::UserRequested {
                    let mut t = lock(&node.inner.video.table);
                    t.viewers.retain(|v| v.session_id != close.session_id);
                    drop(t);
                    sync_projected_portals(node);
                    emit_views(node);
                } else {
                    mark_viewer_failed(node, close.session_id, format_stop_reason(close.reason));
                }
            }
        }
        VideoWireMessage::Chunk(chunk) => {
            let sid = chunk.session_id;
            let Some(session) = incoming.get_mut(&(peer, sid)) else {
                return;
            };
            let Some(receiver) = session.receiver.as_mut() else {
                return;
            };
            match receiver.push_chunk(&chunk, now) {
                Ok(outcome) => {
                    if outcome.decoded_frame {
                        let count = receiver.frames_decoded();
                        let t = lock(&node.inner.video.table);
                        if let Some(rec) = t.viewers.iter().find(|v| v.session_id == sid) {
                            rec.frames_decoded.store(count, Ordering::Release);
                        }
                    }
                    if outcome.request_keyframe
                        && let Ok(msg) = VideoWireMessage::request_keyframe_message(sid)
                    {
                        let _ = streams.send(peer, &msg, now);
                    }
                    if let Some(fb) = outcome.feedback
                        && let Ok(msg) = fb.to_protocol_message()
                    {
                        let _ = streams.send(peer, &msg, now);
                    }
                }
                Err(err) => {
                    tracing::warn!(?peer, session_id = sid, %err, "video receive error");
                    if let Ok(msg) = VideoWireMessage::request_keyframe_message(sid) {
                        let _ = streams.send(peer, &msg, now);
                    }
                }
            }
        }
        VideoWireMessage::Feedback(fb) => {
            if let Some(out) = outgoing.get(&peer)
                && out.session_id == fb.session_id
            {
                let _ = out.ctrl_tx.send(SenderControl::Feedback(fb));
            }
        }
        VideoWireMessage::RequestKeyframe { session_id } => {
            if let Some(out) = outgoing.get(&peer)
                && out.session_id == session_id
            {
                let _ = out.ctrl_tx.send(SenderControl::RequestKeyframe);
            }
        }
        VideoWireMessage::Resize(resize) => {
            if let Some(out) = outgoing.get(&peer)
                && out.session_id == resize.session_id
            {
                let _ = out.ctrl_tx.send(SenderControl::Resize(resize.clone()));
            }
            if let Some(session) = incoming.get_mut(&(peer, resize.session_id))
                && let Some(rx) = &session.receiver
            {
                let (win_w, win_h) = clamp_window_pt(resize.width, resize.height);
                rx.set_content_size(win_w, win_h);
            }
        }
        VideoWireMessage::ThumbnailRequest(req) => {
            if streams.is_paused() || !streams.supports_thumbnails(peer) {
                return;
            }
            if thumb_last_reply
                .get(&peer)
                .is_some_and(|t| now.saturating_duration_since(*t) < Duration::from_millis(200))
            {
                return;
            }
            thumb_last_reply.insert(peer, now);
            let max_w = req.max_width.clamp(120, 480);
            let max_h = req.max_height.clamp(68, 270);
            let display_id = req.display_id;
            let seq = node.inner.video.thumbnail_seq.fetch_add(1, Ordering::Relaxed);
            let ev_tx = tx_events.clone();
            let use_native = native_surfaces && node.native_services_enabled();
            let fallback_synthetic = std::env::var_os("OINK_VIDEO_FALLBACK_SYNTHETIC").is_some_and(|v| v == "1");
            node.inner.rt.spawn_blocking(move || {
                let encoded = if use_native {
                    match together_video::thumbnail::capture_live_jpeg_thumbnail(display_id, max_w, max_h) {
                        Ok(None) if fallback_synthetic => {
                            together_video::thumbnail::synthetic_jpeg_thumbnail(max_w, max_h, seq).map(Some)
                        }
                        other => other,
                    }
                } else {
                    together_video::thumbnail::synthetic_jpeg_thumbnail(max_w, max_h, seq).map(Some)
                };
                if let Ok(Some((width, height, jpeg))) = encoded {
                    let captured_at_ms = crate::layout_sync::now_ms();
                    let _ = ev_tx.blocking_send(SenderEvent::ThumbnailReady {
                        peer,
                        spec: VideoThumbnailSpec {
                            display_id,
                            width,
                            height,
                            captured_at_ms,
                            jpeg,
                        },
                    });
                }
            });
        }
        VideoWireMessage::Thumbnail(spec) => {
            let node = node.clone();
            node.inner.rt.clone().spawn_blocking(move || {
                let Ok((w, h, bgra)) = together_video::thumbnail::decode_jpeg_premul_bgra(&spec.jpeg, 320, 200) else {
                    return;
                };
                {
                    let mut t = lock(&node.inner.video.table);
                    t.thumbnails.insert(
                        peer,
                        CachedThumbnail {
                            width: w,
                            height: h,
                            captured_at_ms: spec.captured_at_ms,
                            jpeg: spec.jpeg,
                            bgra: Arc::from(bgra),
                        },
                    );
                }
                crate::switcher::on_thumbnail_updated(&node, peer);
            });
        }
        VideoWireMessage::WindowListRequest(req) => {
            if streams.is_paused() || !streams.supports_windows(peer) {
                return;
            }
            let max_entries = usize::from(req.max_entries.clamp(1, 64));
            let use_native = native_surfaces && node.native_services_enabled();
            let ev_tx = tx_events.clone();
            node.inner.rt.spawn_blocking(move || {
                let windows = if use_native {
                    together_video::list_windows()
                        .unwrap_or_default()
                        .into_iter()
                        .take(max_entries)
                        .map(|w| RemoteWindowSpec {
                            window_id: w.window_id,
                            app_name: w.app_name,
                            title: w.title,
                            width: u16::try_from(w.width).unwrap_or(u16::MAX),
                            height: u16::try_from(w.height).unwrap_or(u16::MAX),
                        })
                        .collect()
                } else {
                    vec![
                        RemoteWindowSpec {
                            window_id: 101,
                            app_name: "Terminal".into(),
                            title: "zsh — 120×36".into(),
                            width: 1280,
                            height: 760,
                        },
                        RemoteWindowSpec {
                            window_id: 102,
                            app_name: "Code".into(),
                            title: "together — main.rs".into(),
                            width: 1440,
                            height: 900,
                        },
                    ]
                    .into_iter()
                    .take(max_entries)
                    .collect()
                };
                let _ = ev_tx.blocking_send(SenderEvent::WindowListReady {
                    peer,
                    spec: VideoWindowListSpec { windows },
                });
            });
        }
        VideoWireMessage::WindowList(spec) => {
            let entries: Vec<RemoteWindowEntry> = spec
                .windows
                .into_iter()
                .map(|w| RemoteWindowEntry {
                    window_id: w.window_id,
                    app_name: w.app_name,
                    title: w.title,
                    width: w.width,
                    height: w.height,
                })
                .collect();
            {
                let mut t = lock(&node.inner.video.table);
                t.remote_windows.insert(peer, entries.clone());
            }
            node.emit(ApiEvent::RemoteWindowsChanged {
                peer: peer.into(),
                windows: entries,
            });
            crate::switcher::on_windows_updated(node, peer);
        }
        VideoWireMessage::ActivateWindow(req) => {
            node.inner
                .video
                .last_activated_window
                .store(req.window_id, Ordering::Release);
            if native_surfaces && node.native_services_enabled() {
                let wid = req.window_id;
                node.inner.rt.spawn_blocking(move || {
                    let _ = together_video::activate_window(wid);
                });
            }
        }
    }
}

fn format_stop_reason(reason: VideoStopReason) -> String {
    match reason {
        VideoStopReason::PermissionDenied => {
            "对端未授予「屏幕录制」权限，请在对端 Together 设置或系统隐私设置中开启屏幕录制".to_owned()
        }
        VideoStopReason::CaptureUnavailable => "对端屏幕或窗口采集不可用".to_owned(),
        VideoStopReason::Unsupported => "对端当前环境不支持视频硬编解码或采集".to_owned(),
        VideoStopReason::InternalError => "对端视频编码或传输异常中断".to_owned(),
        other => format!("对端停止投屏（{other:?}）"),
    }
}

fn mark_viewer_failed(node: &Node, session_id: u32, error: String) {
    let mut t = lock(&node.inner.video.table);
    if let Some(rec) = t.viewers.iter_mut().find(|v| v.session_id == session_id) {
        rec.phase = ScreenViewPhase::Failed;
        rec.error = Some(error);
    }
    drop(t);
    sync_projected_portals(node);
    emit_views(node);
}

fn clamp_window_pt(width: u16, height: u16) -> (u32, u32) {
    let w = f64::from(width.max(320));
    let h = f64::from(height.max(240));
    let scale = f64::min(1.0, f64::min(1280.0 / w, 800.0 / h));
    (
        ((w * scale).round() as u32).max(320),
        ((h * scale).round() as u32).max(240),
    )
}

fn run_sender_thread(
    peer: DeviceId,
    session_id: u32,
    mut sender: VideoSender,
    stop: Arc<AtomicBool>,
    ctrl_rx: std::sync::mpsc::Receiver<SenderControl>,
    ev_tx: mpsc::Sender<SenderEvent>,
) {
    while !stop.load(Ordering::Acquire) {
        while let Ok(ctrl) = ctrl_rx.try_recv() {
            match ctrl {
                SenderControl::RequestKeyframe => sender.request_keyframe(),
                SenderControl::Feedback(fb) => {
                    let _ = sender.apply_feedback(&fb, Instant::now());
                }
                SenderControl::Resize(r) => {
                    let _ = sender.resize(r.width, r.height, r.fps);
                }
                SenderControl::Stop => {
                    sender.stop();
                    return;
                }
            }
        }
        match sender.poll_chunks(Duration::from_millis(20)) {
            Ok(chunks) => {
                if !chunks.is_empty()
                    && ev_tx
                        .blocking_send(SenderEvent::Chunks {
                            peer,
                            session_id,
                            chunks,
                        })
                        .is_err()
                {
                    break;
                }
            }
            Err(err) => {
                tracing::warn!(?peer, session_id, %err, "video sender exited");
                let _ = ev_tx.blocking_send(SenderEvent::Failed {
                    peer,
                    session_id,
                    reason: VideoStopReason::InternalError,
                });
                break;
            }
        }
    }
    sender.stop();
}
