// SPDX-License-Identifier: GPL-3.0-only

//! `StreamKind::Video` (`V0`, `together.video/1`) 的 `oink-network` 流所有者。

pub const KINDS: &[StreamKind] = &[StreamKind::Video];

use std::{collections::HashMap, sync::Arc, time::Instant};

use oink_foundation::DeviceId;
use oink_network::link::{
    InboundLow, InboundStream, LinkId, LinkLayer, LinkLost, PostError, QueueSpec, RecvStream, SendStream, StreamClosed,
    StreamDir, StreamId,
};
use oink_protocol::{
    frame::{StreamCode, StreamKind},
    v1::{self, Message},
};
use together_video::wire::VideoWireMessage;

use super::{
    StreamModule,
    machine::{Admit, Failure, InboundOrdinal, Step, StreamMachine},
};
use crate::config_module::ConfigModule;

#[derive(Debug)]
struct Peer {
    link: LinkId,
    machine: StreamMachine,
    ordinal: InboundOrdinal,
    tx: Option<SendStream>,
    rx: Option<RecvStream>,
    wanted: bool,
    supported: bool,
}

/// `StreamKind::Video` 模块的普通线程拥有者；仅通过有界发送队列与 `oink-network` 交互。
#[derive(Debug)]
pub struct VideoStreams {
    links: LinkLayer,
    config: ConfigModule,
    wake: Arc<tokio::sync::Notify>,
    peers: HashMap<DeviceId, Peer>,
    paused: bool,
    lost_peers: Vec<DeviceId>,
    closed_streams: Vec<(DeviceId, StreamId)>,
}

impl VideoStreams {
    /// 创建视频流管理器。
    pub fn new(links: LinkLayer, config: ConfigModule) -> Self {
        let paused = config.applied().paused;
        Self {
            links,
            config,
            wake: Arc::new(tokio::sync::Notify::new()),
            peers: HashMap::new(),
            paused,
            lost_peers: Vec::new(),
            closed_streams: Vec::new(),
        }
    }

    /// 供 `tokio::select!` 监听的唤醒器。
    pub fn wake(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.wake)
    }

    /// 查询当前是否暂停。
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// 检查对端是否协商支持 `together.video/1`。
    pub fn supported(&self, peer: DeviceId) -> bool {
        self.links
            .links()
            .by_peer(peer)
            .is_some_and(|entry| entry.agreement.contains("together.video/1"))
            || self
                .config
                .peer_agreement(peer)
                .is_some_and(|agreement| agreement.contains("together.video/1"))
    }

    /// 检查对端是否协商支持低帧率任务切换缩略图扩展（`together.video.thumbnails/1`）。
    pub fn supports_thumbnails(&self, peer: DeviceId) -> bool {
        self.supported(peer)
            && (self
                .links
                .links()
                .by_peer(peer)
                .is_some_and(|entry| entry.agreement.contains("together.video.thumbnails/1"))
                || self
                    .config
                    .peer_agreement(peer)
                    .is_some_and(|agreement| agreement.contains("together.video.thumbnails/1")))
    }

    /// 检查对端是否协商支持跨设备窗口枚举与单窗口投射（`together.windows/1`）。
    pub fn supports_windows(&self, peer: DeviceId) -> bool {
        self.supported(peer)
            && (self
                .links
                .links()
                .by_peer(peer)
                .is_some_and(|entry| entry.agreement.contains("together.windows/1"))
                || self
                    .config
                    .peer_agreement(peer)
                    .is_some_and(|agreement| agreement.contains("together.windows/1")))
    }

    /// 获取并清空最近断链的对端设备列表。
    pub fn take_lost_peers(&mut self) -> Vec<DeviceId> {
        std::mem::take(&mut self.lost_peers)
    }

    /// 获取并清空最近关闭的流标识列表。
    pub fn take_closed_streams(&mut self) -> Vec<(DeviceId, StreamId)> {
        std::mem::take(&mut self.closed_streams)
    }

    /// 返回下一次重试打开流的时间截止点。
    pub fn deadline(&self) -> Option<Instant> {
        self.peers.values().filter_map(|p| p.machine.deadline()).min()
    }

    fn advance(&mut self, peer: DeviceId, now: Instant) {
        let Some(state) = self.peers.get_mut(&peer) else {
            return;
        };
        let allowed = state.supported && !self.paused;
        let step = state.machine.poll(allowed, state.wanted, now);
        self.step(peer, step, now);
    }

    fn step(&mut self, peer: DeviceId, step: Step, now: Instant) {
        let Some(state) = self.peers.get_mut(&peer) else {
            return;
        };
        let open = match step {
            Step::Nothing => return,
            Step::Close(_) => None,
            Step::Open(tag) | Step::Reopen { open: tag, .. } => Some(tag),
        };
        if let Some(tx) = state.tx.take() {
            tracing::debug!(?peer, stream = ?tx.id(), "closing Video stream");
            self.links.close_stream(tx.id(), StreamCode::None);
        }
        let Some(tag) = open else {
            return;
        };
        let opened = self.links.open_stream(
            state.link,
            StreamKind::Video.priority(),
            tag,
            QueueSpec::reliable(StreamKind::Video).0,
            None,
        );
        let Ok((tx, _packets)) = opened else {
            state.machine.poll(false, state.wanted, now);
            return;
        };
        tracing::debug!(?peer, stream = ?tx.id(), "opening Video stream");
        state.tx = Some(tx);
    }

    /// 向指定对端发送一条 `together.video/1` 线消息；首次使用按需建流。
    pub fn send(&mut self, peer: DeviceId, message: &Message, now: Instant) -> Result<(), PostError> {
        let supported = self.supported(peer);
        if let Some(state) = self.peers.get_mut(&peer) {
            state.supported = supported;
            state.wanted = true;
        } else {
            return Err(PostError::Closed);
        }
        self.advance(peer, now);
        let bytes = v1::frame::encode(message, v1::limits::RELIABLE_FRAME).map_err(|_| PostError::TooLarge)?;
        let state = self.peers.get_mut(&peer).ok_or(PostError::Closed)?;
        let result = state.tx.as_ref().ok_or(PostError::Closed)?.post(bytes);
        if matches!(result, Err(PostError::Closed)) {
            let step = state.machine.failed(Failure::Peer(StreamCode::None), now);
            self.step(peer, step, now);
        }
        result
    }

    /// 轮询所有活跃对端的入站视频控制/分片消息。
    pub fn poll(&mut self, now: Instant) -> Vec<(DeviceId, VideoWireMessage)> {
        let peers: Vec<_> = self.peers.keys().copied().collect();
        let mut delivered = Vec::new();
        for peer in peers {
            self.advance(peer, now);
            let mut invalid = None;
            let state = self.peers.get_mut(&peer).unwrap();
            if let Some(rx) = state.rx.as_mut() {
                while let Ok(Some(bytes)) = rx.take() {
                    let message = match super::wire::decode(&self.links, state.link, StreamKind::Video, &bytes, |m| {
                        match VideoWireMessage::from_protocol_message(&m)? {
                            Some(parsed) => Ok(parsed),
                            None => Err(v1::ErrorCode::UnsupportedValue.into()),
                        }
                    }) {
                        Ok(msg) => msg,
                        Err(code) => {
                            invalid = Some((rx.id(), code));
                            break;
                        }
                    };
                    delivered.push((peer, message));
                }
            }
            if let Some((stream, code)) = invalid {
                delivered.retain(|(source, _)| *source != peer);
                self.links.close_stream(stream, code);
                self.stream_closed(stream, StreamClosed::Local);
            }
        }
        delivered
    }
}

impl StreamModule for VideoStreams {
    const KINDS: &'static [StreamKind] = KINDS;

    fn link_ready(&mut self, link: LinkId, peer: DeviceId) {
        let supported = self.supported(peer);
        tracing::debug!(?peer, ?link, supported, "VideoStreams link_ready");
        if self.peers.get(&peer).is_some_and(|p| p.link != link) {
            self.peers.remove(&peer);
        }
        let state = self.peers.entry(peer).or_insert_with(|| Peer {
            link,
            machine: StreamMachine::new(StreamKind::Video),
            ordinal: InboundOrdinal::default(),
            tx: None,
            rx: None,
            wanted: false,
            supported,
        });
        state.supported = supported;
    }

    fn link_lost(&mut self, link: LinkId, peer: DeviceId, _reason: LinkLost) {
        if self.peers.get(&peer).is_none_or(|p| p.link != link) {
            return;
        }
        let state = self.peers.remove(&peer).unwrap();
        if let Some(rx) = state.rx {
            self.closed_streams.push((peer, rx.id()));
        }
        if let Some(tx) = state.tx {
            self.closed_streams.push((peer, tx.id()));
        }
        self.lost_peers.push(peer);
    }

    fn inbound(&mut self, stream: InboundStream) {
        let supported = self.supported(stream.peer);
        let Some(state) = self.peers.get_mut(&stream.peer).filter(|p| p.link == stream.link) else {
            tracing::debug!(peer = ?stream.peer, link = ?stream.link, "VideoStreams inbound rejected NotReady");
            stream.reject(StreamCode::NotReady);
            return;
        };
        state.supported = supported;
        if !state.supported || stream.tag.kind != StreamKind::Video {
            tracing::debug!(peer = ?stream.peer, supported = state.supported, kind = ?stream.tag.kind, "VideoStreams inbound rejected Unsupported");
            stream.reject(StreamCode::Unsupported);
            return;
        }
        if matches!(state.ordinal.admit(stream.tag.ordinal), Admit::Stale) {
            stream.reject(StreamCode::StaleOrdinal);
            return;
        }
        if let Some(old) = state.rx.take() {
            self.links.close_stream(old.id(), StreamCode::None);
            self.closed_streams.push((stream.peer, old.id()));
        }
        let (mut rx, _) = stream.accept(
            QueueSpec::reliable(StreamKind::Video).1,
            QueueSpec::datagram(StreamKind::Video),
        );
        let wake = Arc::clone(&self.wake);
        rx.set_wake(Arc::new(move || wake.notify_one()));
        self.wake.notify_one();
        state.rx = Some(rx);
    }

    fn inbound_low(&mut self, mut operation: InboundLow) {
        operation.stream.cancel();
    }

    fn stream_closed(&mut self, stream: StreamId, reason: StreamClosed) {
        let Some((peer, state)) = self.peers.iter_mut().find(|(_, p)| p.link == stream.link) else {
            return;
        };
        let peer = *peer;
        match stream.dir {
            StreamDir::In if state.rx.as_ref().is_some_and(|s| s.id() == stream) => {
                state.rx = None;
                self.closed_streams.push((peer, stream));
            }
            StreamDir::Out if state.tx.as_ref().is_some_and(|s| s.id() == stream) => {
                state.tx = None;
                self.closed_streams.push((peer, stream));
                let failure = match reason {
                    StreamClosed::Peer(code) => Failure::Peer(code),
                    StreamClosed::Local | StreamClosed::LinkLost => return,
                };
                let now = Instant::now();
                let step = state.machine.failed(failure, now);
                self.step(peer, step, now);
            }
            _ => {}
        }
    }

    fn pause_changed(&mut self, paused: bool) {
        self.paused = paused;
        let now = Instant::now();
        let peers: Vec<_> = self.peers.keys().copied().collect();
        for peer in peers {
            self.advance(peer, now);
        }
        self.wake.notify_one();
    }

    fn facts_changed(&mut self, peer: DeviceId, capabilities_changed: bool) {
        if !capabilities_changed {
            return;
        }
        let supported = self.supported(peer);
        if let Some(state) = self.peers.get_mut(&peer) {
            state.supported = supported;
            state.machine.capabilities_changed();
        }
        self.advance(peer, Instant::now());
    }
}

impl Drop for VideoStreams {
    fn drop(&mut self) {
        for peer in self.peers.values_mut() {
            if let Some(tx) = peer.tx.take() {
                self.links.close_stream(tx.id(), StreamCode::None);
            }
            if let Some(rx) = peer.rx.take() {
                self.links.close_stream(rx.id(), StreamCode::None);
            }
        }
    }
}
