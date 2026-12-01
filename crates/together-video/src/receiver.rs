// SPDX-License-Identifier: GPL-3.0-only

//! 视频接收会话：分片重装、硬件 H.264 解码、原生窗口渲染与周期性反馈。

#[cfg(any(target_os = "macos", windows))]
use std::time::Duration;

use crate::wire::VideoFeedbackSpec;
#[cfg(any(target_os = "macos", windows))]
use crate::{congestion::recommend_bitrate_bps, wire::FrameReassembler};

/// 接收端画面输出目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderSink {
    /// 打开原生低延迟 `together-render` 窗口显示画面。
    Window,
    /// 仅执行硬件 H.264 解码与校验，不打开 AppKit 窗口（用于单元测试和跨节点压测）。
    Headless,
}

/// 视频接收会话配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiverConfig {
    pub session_id: u32,
    pub title: String,
    pub width_pt: u32,
    pub height_pt: u32,
    pub initial_bitrate_bps: u32,
    pub min_bitrate_bps: u32,
    pub max_bitrate_bps: u32,
    pub render_sink: RenderSink,
}

impl Default for ReceiverConfig {
    fn default() -> Self {
        Self {
            session_id: 1,
            title: "Together".to_owned(),
            width_pt: 960,
            height_pt: 540,
            initial_bitrate_bps: 6_000_000,
            min_bitrate_bps: 1_000_000,
            max_bitrate_bps: 16_000_000,
            render_sink: RenderSink::Window,
        }
    }
}

/// 推入分片后的单步状态变化。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReceiveOutcome {
    /// 本次推入是否成功解码出一帧新图像。
    pub decoded_frame: bool,
    /// 若达到反馈周期，则返回发给发送端的拥塞控制反馈。
    pub feedback: Option<VideoFeedbackSpec>,
    /// 若因丢片或缺少 SPS/PPS 导致解码停滞，则应请求发送端立即补发关键帧。
    pub request_keyframe: bool,
    /// 最新已解码帧的像素宽高。
    pub dimensions: Option<(u32, u32)>,
}

#[cfg(any(target_os = "macos", windows))]
const FEEDBACK_FRAME_INTERVAL: u64 = 15;
#[cfg(any(target_os = "macos", windows))]
const FEEDBACK_TIME_INTERVAL: Duration = Duration::from_millis(500);

#[cfg(any(target_os = "macos", windows))]
mod platform {
    use std::fmt;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    };
    use std::time::Instant;

    use together_codec::{CodecError, DecodedFrame, H264Decoder};
    use together_render::{VideoWindow, WindowGeometry};

    use super::{
        FEEDBACK_FRAME_INTERVAL, FEEDBACK_TIME_INTERVAL, FrameReassembler, ReceiveOutcome, ReceiverConfig, RenderSink,
        recommend_bitrate_bps,
    };
    use crate::{
        VideoError,
        wire::{VideoChunkSpec, VideoFeedbackSpec},
    };

    struct SharedDecodeState {
        frames_decoded: AtomicU64,
        last_width: AtomicU32,
        last_height: AtomicU32,
        need_keyframe: AtomicBool,
    }

    /// macOS 视频接收端实例。
    pub struct VideoReceiver {
        session_id: u32,
        min_bitrate_bps: u32,
        max_bitrate_bps: u32,
        current_bitrate_bps: u32,
        reassembler: FrameReassembler,
        decoder: H264Decoder,
        window: Option<Arc<VideoWindow>>,
        window_closed: Arc<AtomicBool>,
        shared: Arc<SharedDecodeState>,
        last_frame_id: u64,
        frames_since_feedback: u64,
        last_feedback_at: Option<Instant>,
    }

    impl fmt::Debug for VideoReceiver {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("VideoReceiver")
                .field("session_id", &self.session_id)
                .field("frames_decoded", &self.frames_decoded())
                .field("dimensions", &self.last_dimensions())
                .field("window_closed", &self.is_window_closed())
                .finish()
        }
    }

    impl VideoReceiver {
        /// 初始化硬件解码器与可选原生渲染窗口。
        pub fn new(config: ReceiverConfig, on_close: impl FnMut() + Send + 'static) -> Result<Self, VideoError> {
            Self::new_with_callbacks(config, on_close, |_| {})
        }

        /// 初始化硬件解码器与可选原生渲染窗口，同时接收窗口几何与焦点变化回调。
        pub fn new_with_callbacks(
            config: ReceiverConfig,
            mut on_close: impl FnMut() + Send + 'static,
            on_geometry: impl FnMut(WindowGeometry) + Send + 'static,
        ) -> Result<Self, VideoError> {
            let window_closed = Arc::new(AtomicBool::new(false));
            let closed_cb = Arc::clone(&window_closed);
            let window = match config.render_sink {
                RenderSink::Window => {
                    let win = VideoWindow::new_with_callbacks(
                        &config.title,
                        config.width_pt.max(160),
                        config.height_pt.max(120),
                        move || {
                            closed_cb.store(true, Ordering::Release);
                            on_close();
                        },
                        on_geometry,
                    )?;
                    Some(Arc::new(win))
                }
                RenderSink::Headless => None,
            };

            let shared = Arc::new(SharedDecodeState {
                frames_decoded: AtomicU64::new(0),
                last_width: AtomicU32::new(0),
                last_height: AtomicU32::new(0),
                need_keyframe: AtomicBool::new(false),
            });

            let shared_cb = Arc::clone(&shared);
            let window_cb = window.clone();
            let decoder = H264Decoder::new(move |res: Result<DecodedFrame, CodecError>| match res {
                Ok(frame) => {
                    shared_cb.last_width.store(frame.buffer.width(), Ordering::Release);
                    shared_cb.last_height.store(frame.buffer.height(), Ordering::Release);
                    if let Some(win) = window_cb.as_ref() {
                        win.enqueue(&frame.buffer, frame.pts_ns);
                    }
                    shared_cb.frames_decoded.fetch_add(1, Ordering::Release);
                }
                Err(CodecError::NeedKeyframe) => {
                    shared_cb.need_keyframe.store(true, Ordering::Release);
                }
                Err(err) => {
                    tracing::debug!(%err, "H.264 decode callback error");
                    shared_cb.need_keyframe.store(true, Ordering::Release);
                }
            })?;

            Ok(Self {
                session_id: config.session_id,
                min_bitrate_bps: config.min_bitrate_bps,
                max_bitrate_bps: config.max_bitrate_bps,
                current_bitrate_bps: config
                    .initial_bitrate_bps
                    .clamp(config.min_bitrate_bps, config.max_bitrate_bps),
                reassembler: FrameReassembler::new(),
                decoder,
                window,
                window_closed,
                shared,
                last_frame_id: 0,
                frames_since_feedback: 0,
                last_feedback_at: None,
            })
        }

        /// 将收到的 `VideoChunkSpec` 推入重装器和硬件解码器。
        pub fn push_chunk(&mut self, chunk: &VideoChunkSpec, now: Instant) -> Result<ReceiveOutcome, VideoError> {
            let mut outcome = ReceiveOutcome::default();
            let output = self.reassembler.push(chunk)?;
            if output.dropped_incomplete {
                outcome.request_keyframe = true;
            }
            if let Some(frame) = output.frame {
                let before = self.frames_decoded();
                match self.decoder.decode(&frame.data, frame.pts_ns) {
                    Ok(()) => {}
                    Err(CodecError::NeedKeyframe) => {
                        outcome.request_keyframe = true;
                    }
                    Err(err) => {
                        tracing::debug!(%err, frame_id = frame.frame_id, "decode failed; requesting keyframe");
                        outcome.request_keyframe = true;
                    }
                }
                if self.shared.need_keyframe.swap(false, Ordering::AcqRel) {
                    outcome.request_keyframe = true;
                }
                let after = self.frames_decoded();
                outcome.decoded_frame = after > before;
                self.last_frame_id = frame.frame_id;
                if outcome.decoded_frame {
                    self.frames_since_feedback += 1;
                    outcome.dimensions = self.last_dimensions();
                    let time_due = self
                        .last_feedback_at
                        .is_none_or(|prev| now.saturating_duration_since(prev) >= FEEDBACK_TIME_INTERVAL);
                    if self.frames_since_feedback >= FEEDBACK_FRAME_INTERVAL || time_due {
                        let target = recommend_bitrate_bps(
                            0,
                            self.min_bitrate_bps,
                            self.max_bitrate_bps,
                            self.current_bitrate_bps,
                        );
                        self.current_bitrate_bps = target;
                        self.frames_since_feedback = 0;
                        self.last_feedback_at = Some(now);
                        outcome.feedback = Some(VideoFeedbackSpec {
                            session_id: self.session_id,
                            acked_frame_id: self.last_frame_id,
                            target_bitrate_bps: target,
                            queue_depth: 0,
                        });
                    }
                }
            }
            Ok(outcome)
        }

        /// 已成功解码的帧总数。
        pub fn frames_decoded(&self) -> u64 {
            self.shared.frames_decoded.load(Ordering::Acquire)
        }

        /// 最新解码帧宽高；尚未解码成功前返回 `None`。
        pub fn last_dimensions(&self) -> Option<(u32, u32)> {
            let w = self.shared.last_width.load(Ordering::Acquire);
            let h = self.shared.last_height.load(Ordering::Acquire);
            (w > 0 && h > 0).then_some((w, h))
        }

        /// 原生窗口是否已由用户关闭。
        pub fn is_window_closed(&self) -> bool {
            self.window_closed.load(Ordering::Acquire)
        }

        /// 将渲染窗口前置并获取焦点（Headless 模式为空操作）。
        pub fn focus(&self) {
            if let Some(win) = &self.window {
                win.focus();
            }
        }

        /// 更新渲染窗口逻辑尺寸（Headless 模式为空操作）。
        pub fn set_content_size(&self, width_pt: u32, height_pt: u32) {
            if let Some(win) = &self.window {
                win.set_content_size(width_pt, height_pt);
            }
        }

        /// 切换原生窗口全屏 Space 状态（Headless 模式为空操作）。
        pub fn set_fullscreen(&self, fullscreen: bool) {
            if let Some(win) = &self.window {
                win.set_fullscreen(fullscreen);
            }
        }

        /// 读取原生窗口当前内容区几何信息（Headless 模式返回 `None`）。
        pub fn window_geometry(&self) -> Option<WindowGeometry> {
            self.window.as_ref().and_then(|win| win.geometry())
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use std::time::Instant;

    use super::{ReceiveOutcome, ReceiverConfig};
    use crate::{VideoError, WindowGeometry, wire::VideoChunkSpec};

    /// 非 macOS 平台上的接收端占位实现（将在 M5 接入 Windows 解码与渲染）。
    #[derive(Debug)]
    pub struct VideoReceiver;

    impl VideoReceiver {
        /// 初始化接收端（当前平台尚未实现）。
        pub fn new(_config: ReceiverConfig, _on_close: impl FnMut() + Send + 'static) -> Result<Self, VideoError> {
            Err(VideoError::Unsupported)
        }
        pub fn new_with_callbacks(
            _config: ReceiverConfig,
            _on_close: impl FnMut() + Send + 'static,
            _on_geometry: impl FnMut(WindowGeometry) + Send + 'static,
        ) -> Result<Self, VideoError> {
            Err(VideoError::Unsupported)
        }
        pub fn push_chunk(&mut self, _chunk: &VideoChunkSpec, _now: Instant) -> Result<ReceiveOutcome, VideoError> {
            Err(VideoError::Unsupported)
        }
        pub fn frames_decoded(&self) -> u64 {
            0
        }
        pub fn last_dimensions(&self) -> Option<(u32, u32)> {
            None
        }
        pub fn is_window_closed(&self) -> bool {
            false
        }
        pub fn focus(&self) {}
        pub fn set_content_size(&self, _width_pt: u32, _height_pt: u32) {}
        pub fn set_fullscreen(&self, _fullscreen: bool) {}
        pub fn window_geometry(&self) -> Option<WindowGeometry> {
            None
        }
    }
}

pub use platform::VideoReceiver;
