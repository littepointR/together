// SPDX-License-Identifier: GPL-3.0-only

//! 视频发送会话：采集（ScreenCaptureKit / 合成测试图）、硬件 H.264 编码与分片发送。

#[cfg(any(target_os = "macos", windows))]
use crate::BitrateController;

/// 发送端视频源选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    /// 使用系统原生屏幕采集（macOS ScreenCaptureKit，遵循 `preflight_permission` 无弹窗约束）。
    ScreenCaptureKit,
    /// 使用合成 NV12 测试图（不依赖系统录屏权限，用于跨节点测试与 CI 验证）。
    Synthetic { width: u32, height: u32, fps: u8 },
}

/// 视频发送会话配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SenderConfig {
    pub session_id: u32,
    /// 目标显示器 ID；`0` 表示主显示器。
    pub display_id: u32,
    /// 可选单窗口采集 ID；非零时按独立应用窗口采集并忽略 `display_id`。
    pub window_id: Option<u32>,
    pub max_width: u16,
    pub max_height: u16,
    pub fps: u8,
    pub bitrate_bps: u32,
    pub min_bitrate_bps: u32,
    pub max_bitrate_bps: u32,
    pub source: CaptureSource,
}

impl Default for SenderConfig {
    fn default() -> Self {
        Self {
            session_id: 1,
            display_id: 0,
            window_id: None,
            max_width: 1920,
            max_height: 1080,
            fps: 30,
            bitrate_bps: 6_000_000,
            min_bitrate_bps: 1_000_000,
            max_bitrate_bps: 16_000_000,
            source: CaptureSource::ScreenCaptureKit,
        }
    }
}

/// 计算适应目标上界的偶数像素宽高并保持原始宽高比。
pub fn fit_even_dimensions(src_w: u32, src_h: u32, max_w: u16, max_h: u16) -> (u16, u16) {
    let src_w = src_w.max(2);
    let src_h = src_h.max(2);
    let max_w = u32::from(max_w.max(2));
    let max_h = u32::from(max_h.max(2));
    let scale = f64::min(
        1.0,
        f64::min(f64::from(max_w) / f64::from(src_w), f64::from(max_h) / f64::from(src_h)),
    );
    let w = ((f64::from(src_w) * scale).round() as u32).clamp(2, max_w) & !1;
    let h = ((f64::from(src_h) * scale).round() as u32).clamp(2, max_h) & !1;
    (w.max(2) as u16, h.max(2) as u16)
}

#[cfg(any(target_os = "macos", windows))]
mod platform {
    use std::fmt;
    use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
    use std::time::{Duration, Instant};

    use together_capture::{
        CaptureConfig, CaptureError, CapturedFrame, ScreenCapture, list_displays, list_windows, preflight_permission,
    };
    use together_codec::{CodecError, EncoderConfig, H264Encoder};
    use together_media::{EncodedFrame, PixelBuffer, PixelBufferPool, now_ns};

    use super::{BitrateController, CaptureSource, SenderConfig, fit_even_dimensions};
    use crate::{
        VideoError,
        wire::{VideoChunkSpec, VideoFeedbackSpec, split_encoded_frame},
    };

    enum SourceDriver {
        ScreenCapture {
            capture: ScreenCapture,
            frames: Receiver<CapturedFrame>,
        },
        Synthetic {
            pool: PixelBufferPool,
            next_tick: Option<Instant>,
        },
    }

    /// macOS 视频发送端实例。
    pub struct VideoSender {
        session_id: u32,
        actual_display_id: u32,
        width: u16,
        height: u16,
        fps: u8,
        max_width: u16,
        max_height: u16,
        source_kind: CaptureSource,
        source_w: u32,
        source_h: u32,
        driver: SourceDriver,
        encoder: H264Encoder,
        encoded_rx: Receiver<Result<EncodedFrame, CodecError>>,
        encoded_tx: SyncSender<Result<EncodedFrame, CodecError>>,
        bitrate: BitrateController,
        last_frame: Option<PixelBuffer>,
        last_sent_at: Option<Instant>,
        next_frame_id: u64,
        sequence: u64,
        pending_keyframe: bool,
    }

    impl fmt::Debug for VideoSender {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("VideoSender")
                .field("session_id", &self.session_id)
                .field("display_id", &self.actual_display_id)
                .field("width", &self.width)
                .field("height", &self.height)
                .field("fps", &self.fps)
                .field("frames_sent", &self.next_frame_id.saturating_sub(1))
                .finish()
        }
    }

    impl VideoSender {
        /// 启动视频发送会话：验证权限/显示尺寸、初始化硬件 H.264 编码器与采集源。
        pub fn start(config: SenderConfig) -> Result<Self, VideoError> {
            let fps = config.fps.clamp(1, 120);
            let bitrate = BitrateController::new(config.bitrate_bps, config.min_bitrate_bps, config.max_bitrate_bps);
            let (encoded_tx, encoded_rx) = mpsc::sync_channel(16);

            match config.source {
                CaptureSource::ScreenCaptureKit => {
                    if !preflight_permission() {
                        return Err(VideoError::PermissionDenied);
                    }
                    let (actual_display_id, source_w, source_h, target_window) =
                        if let Some(wid) = config.window_id.filter(|&w| w != 0) {
                            let win_dims = list_windows()
                                .ok()
                                .and_then(|wins| wins.into_iter().find(|w| w.window_id == wid))
                                .map(|w| (w.width.max(2), w.height.max(2)))
                                .unwrap_or((u32::from(config.max_width), u32::from(config.max_height)));
                            (0u32, win_dims.0, win_dims.1, Some(wid))
                        } else {
                            let displays = list_displays()?;
                            let target = if config.display_id == 0 {
                                displays.iter().find(|d| d.is_main).or_else(|| displays.first())
                            } else {
                                displays.iter().find(|d| d.id == config.display_id)
                            }
                            .ok_or(CaptureError::DisplayNotFound)?;
                            (target.id, target.pixel_width, target.pixel_height, None)
                        };

                    let (width, height) = fit_even_dimensions(source_w, source_h, config.max_width, config.max_height);
                    let encoder = build_encoder(width, height, fps, bitrate.current_bps(), encoded_tx.clone())?;
                    let (frame_tx, frame_rx) = mpsc::sync_channel(2);
                    let capture = ScreenCapture::start(
                        CaptureConfig {
                            display_id: target_window.is_none().then_some(actual_display_id),
                            window_id: target_window,
                            width: Some(u32::from(width)),
                            height: Some(u32::from(height)),
                            fps: u32::from(fps),
                            queue_depth: 3,
                            show_cursor: true,
                            exclude_self: true,
                        },
                        move |frame| {
                            let _ = frame_tx.try_send(frame);
                        },
                    )?;

                    Ok(Self {
                        session_id: config.session_id,
                        actual_display_id,
                        width,
                        height,
                        fps,
                        max_width: config.max_width,
                        max_height: config.max_height,
                        source_kind: config.source,
                        source_w,
                        source_h,
                        driver: SourceDriver::ScreenCapture {
                            capture,
                            frames: frame_rx,
                        },
                        encoder,
                        encoded_rx,
                        encoded_tx,
                        bitrate,
                        last_frame: None,
                        last_sent_at: None,
                        next_frame_id: 1,
                        sequence: 0,
                        pending_keyframe: true,
                    })
                }
                CaptureSource::Synthetic {
                    width,
                    height,
                    fps: src_fps,
                } => {
                    let fps = src_fps.max(1).min(fps).max(1);
                    let (out_w, out_h) = fit_even_dimensions(width, height, config.max_width, config.max_height);
                    let pool = PixelBufferPool::new(u32::from(out_w), u32::from(out_h))
                        .ok_or_else(|| VideoError::InvalidFrame("failed to create NV12 pool".into()))?;
                    let encoder = build_encoder(out_w, out_h, fps, bitrate.current_bps(), encoded_tx.clone())?;
                    Ok(Self {
                        session_id: config.session_id,
                        actual_display_id: config.display_id,
                        width: out_w,
                        height: out_h,
                        fps,
                        max_width: config.max_width,
                        max_height: config.max_height,
                        source_kind: config.source,
                        source_w: width,
                        source_h: height,
                        driver: SourceDriver::Synthetic { pool, next_tick: None },
                        encoder,
                        encoded_rx,
                        encoded_tx,
                        bitrate,
                        last_frame: None,
                        last_sent_at: None,
                        next_frame_id: 1,
                        sequence: 0,
                        pending_keyframe: true,
                    })
                }
            }
        }

        /// 当前生效的输出像素宽高。
        pub fn actual_dimensions(&self) -> (u16, u16) {
            (self.width, self.height)
        }

        /// 当前生效显示器 ID。
        pub fn actual_display_id(&self) -> u32 {
            self.actual_display_id
        }

        /// 当前生效帧率。
        pub fn fps(&self) -> u8 {
            self.fps
        }

        /// 已生成的视频帧计数。
        pub fn frames_sent(&self) -> u64 {
            self.next_frame_id.saturating_sub(1)
        }

        /// 标记下一帧必须生成 IDR 关键帧（含 SPS/PPS）。
        pub fn request_keyframe(&mut self) {
            self.pending_keyframe = true;
        }

        /// 应用接收端反馈调整编码器目标码率；若变更则返回新码率。
        pub fn apply_feedback(
            &mut self,
            feedback: &VideoFeedbackSpec,
            now: Instant,
        ) -> Result<Option<u32>, VideoError> {
            if let Some(new_bps) = self.bitrate.on_feedback(feedback, now) {
                self.encoder.set_bitrate(new_bps)?;
                return Ok(Some(new_bps));
            }
            Ok(None)
        }

        /// 动态调整编码分辨率/帧率；需要重建硬件编码器并立即补发关键帧。
        pub fn resize(&mut self, width: u16, height: u16, fps: u8) -> Result<(), VideoError> {
            let (new_w, new_h) = fit_even_dimensions(self.source_w, self.source_h, width.max(2), height.max(2));
            let new_fps = fps.clamp(1, 120);
            self.max_width = width;
            self.max_height = height;
            if new_w == self.width && new_h == self.height && new_fps == self.fps {
                return Ok(());
            }
            let _ = self.encoder.flush();
            self.width = new_w;
            self.height = new_h;
            self.fps = new_fps;
            self.encoder = build_encoder(
                new_w,
                new_h,
                new_fps,
                self.bitrate.current_bps(),
                self.encoded_tx.clone(),
            )?;
            if let SourceDriver::Synthetic { pool, next_tick } = &mut self.driver {
                *pool = PixelBufferPool::new(u32::from(new_w), u32::from(new_h))
                    .ok_or_else(|| VideoError::InvalidFrame("failed to recreate NV12 pool".into()))?;
                *next_tick = None;
            }
            self.pending_keyframe = true;
            Ok(())
        }

        /// 等待下一帧（或合成节拍）完成采集、硬件编码并返回待发送的分片列表。
        pub fn poll_chunks(&mut self, timeout: Duration) -> Result<Vec<VideoChunkSpec>, VideoError> {
            match &mut self.driver {
                SourceDriver::ScreenCapture { frames, .. } => {
                    let latest = match frames.recv_timeout(timeout) {
                        Ok(first) => {
                            let mut latest = first;
                            while let Ok(newer) = frames.try_recv() {
                                latest = newer;
                            }
                            self.last_frame = Some(latest.buffer.clone());
                            self.last_sent_at = Some(Instant::now());
                            Some((latest.buffer, i64::try_from(latest.received_ns).unwrap_or(i64::MAX)))
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let should_repeat = self.last_frame.is_some()
                                && (self.pending_keyframe
                                    || self
                                        .last_sent_at
                                        .is_none_or(|t| t.elapsed() >= Duration::from_millis(500)));
                            if should_repeat {
                                self.last_sent_at = Some(Instant::now());
                                self.last_frame
                                    .clone()
                                    .map(|pb| (pb, i64::try_from(now_ns()).unwrap_or(i64::MAX)))
                            } else {
                                None
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => return Err(VideoError::Closed),
                    };
                    if let Some((pb, pts_ns)) = latest {
                        let force_key = std::mem::take(&mut self.pending_keyframe);
                        self.encoder.encode(&pb, pts_ns, force_key)?;
                        self.drain_encoded_with_wait(Duration::from_millis(8))
                    } else {
                        self.drain_encoded()
                    }
                }
                SourceDriver::Synthetic { pool, next_tick } => {
                    let interval = Duration::from_secs_f64(1.0 / f64::from(self.fps.max(1)));
                    let now = Instant::now();
                    if let Some(target) = *next_tick
                        && target > now
                    {
                        let remaining = target - now;
                        if remaining > timeout {
                            std::thread::sleep(timeout);
                            return self.drain_encoded();
                        }
                        std::thread::sleep(remaining);
                    }
                    *next_tick = Some(Instant::now() + interval);

                    let pb = pool
                        .get()
                        .ok_or_else(|| VideoError::InvalidFrame("failed to allocate synthetic NV12 buffer".into()))?;
                    pb.fill_test_pattern(self.sequence);
                    self.sequence = self.sequence.wrapping_add(1);
                    let force_key = std::mem::take(&mut self.pending_keyframe);
                    let pts_ns = i64::try_from(now_ns()).unwrap_or(i64::MAX);
                    self.encoder.encode(&pb, pts_ns, force_key)?;
                    let _ = self.encoder.flush();
                    self.drain_encoded_with_wait(Duration::from_millis(10))
                }
            }
        }

        fn drain_encoded(&mut self) -> Result<Vec<VideoChunkSpec>, VideoError> {
            let mut out = Vec::new();
            loop {
                match self.encoded_rx.try_recv() {
                    Ok(Ok(frame)) => {
                        let frame_id = self.next_frame_id;
                        self.next_frame_id += 1;
                        out.extend(split_encoded_frame(self.session_id, frame_id, &frame)?);
                    }
                    Ok(Err(e)) => return Err(VideoError::Codec(e)),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Err(VideoError::Closed),
                }
            }
            Ok(out)
        }

        fn drain_encoded_with_wait(&mut self, wait: Duration) -> Result<Vec<VideoChunkSpec>, VideoError> {
            let mut out = self.drain_encoded()?;
            if out.is_empty() {
                if let Ok(item) = self.encoded_rx.recv_timeout(wait) {
                    let frame = item?;
                    let frame_id = self.next_frame_id;
                    self.next_frame_id += 1;
                    out.extend(split_encoded_frame(self.session_id, frame_id, &frame)?);
                }
                out.extend(self.drain_encoded()?);
            }
            Ok(out)
        }

        /// 显式停止采集并冲刷编码器。
        pub fn stop(mut self) {
            if let SourceDriver::ScreenCapture { capture, .. } = std::mem::replace(
                &mut self.driver,
                SourceDriver::Synthetic {
                    pool: PixelBufferPool::new(2, 2).expect("2x2 cleanup pool"),
                    next_tick: None,
                },
            ) {
                capture.stop();
            }
            let _ = self.encoder.flush();
            let _ = (&self.source_kind, self.max_width, self.max_height);
        }
    }

    fn build_encoder(
        width: u16,
        height: u16,
        fps: u8,
        bitrate_bps: u32,
        tx: SyncSender<Result<EncodedFrame, CodecError>>,
    ) -> Result<H264Encoder, VideoError> {
        let mut enc_cfg = EncoderConfig::new(u32::from(width), u32::from(height), u32::from(fps));
        enc_cfg.bitrate_bps = bitrate_bps;
        Ok(H264Encoder::new(enc_cfg, move |res| {
            let _ = tx.try_send(res);
        })?)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use std::time::{Duration, Instant};

    use super::SenderConfig;
    use crate::{
        VideoError,
        wire::{VideoChunkSpec, VideoFeedbackSpec},
    };

    /// 非 macOS/Windows 平台上的发送端占位实现。
    #[derive(Debug)]
    pub struct VideoSender;

    impl VideoSender {
        /// 启动发送会话（当前平台尚未实现）。
        pub fn start(_config: SenderConfig) -> Result<Self, VideoError> {
            Err(VideoError::Unsupported)
        }
        pub fn actual_dimensions(&self) -> (u16, u16) {
            (0, 0)
        }
        pub fn actual_display_id(&self) -> u32 {
            0
        }
        pub fn fps(&self) -> u8 {
            0
        }
        pub fn frames_sent(&self) -> u64 {
            0
        }
        pub fn request_keyframe(&mut self) {}
        pub fn apply_feedback(
            &mut self,
            _feedback: &VideoFeedbackSpec,
            _now: Instant,
        ) -> Result<Option<u32>, VideoError> {
            Err(VideoError::Unsupported)
        }
        pub fn resize(&mut self, _width: u16, _height: u16, _fps: u8) -> Result<(), VideoError> {
            Err(VideoError::Unsupported)
        }
        pub fn poll_chunks(&mut self, _timeout: Duration) -> Result<Vec<VideoChunkSpec>, VideoError> {
            Err(VideoError::Unsupported)
        }
        pub fn stop(self) {}
    }
}

pub use platform::VideoSender;
