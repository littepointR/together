// SPDX-License-Identifier: GPL-3.0-only

//! Together 跨设备实时屏幕视频会话管理（发送端采集编码、分片重装、AIMD 拥塞控制与接收端解码渲染）。

pub mod congestion;
pub mod receiver;
pub mod sender;
pub mod thumbnail;
pub mod wire;

use thiserror::Error;
use together_capture::CaptureError;
use together_codec::CodecError;
use together_render::RenderError;

/// 视频会话错误类型。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VideoError {
    /// 当前平台尚不支持原生视频采集或硬件编解码。
    #[error("video streaming is unsupported on this platform")]
    Unsupported,
    /// 未授予系统屏幕录制权限。
    #[error("screen recording permission denied")]
    PermissionDenied,
    /// 屏幕采集错误。
    #[error("capture error: {0}")]
    Capture(#[from] CaptureError),
    /// 编解码错误。
    #[error("codec error: {0}")]
    Codec(#[from] CodecError),
    /// 渲染窗口错误。
    #[error("render error: {0}")]
    Render(#[from] RenderError),
    /// 线协议编解码或校验失败。
    #[error("protocol error: {0}")]
    Protocol(String),
    /// 视频分片重装或帧校验失败。
    #[error("invalid video frame: {0}")]
    InvalidFrame(String),
    /// 视频会话已关闭。
    #[error("video session closed")]
    Closed,
}

pub use congestion::BitrateController;
pub use receiver::{ReceiveOutcome, ReceiverConfig, RenderSink, VideoReceiver};
pub use sender::{CaptureSource, SenderConfig, VideoSender};
pub use together_capture::{CapturableWindow, activate_window, list_windows, preflight_permission, request_permission};
pub use together_render::WindowGeometry;
pub use wire::{
    AssembledFrame, FrameReassembler, MAX_ASSEMBLED_FRAME_BYTES, MAX_CHUNK_PAYLOAD, RemoteWindowSpec,
    VideoActivateWindowSpec, VideoChunkSpec, VideoCloseSpec, VideoFeedbackSpec, VideoOpenSpec, VideoOpenWindowSpec,
    VideoReadySpec, VideoResizeSpec, VideoThumbnailRequestSpec, VideoThumbnailSpec, VideoWindowListRequestSpec,
    VideoWindowListSpec, VideoWireMessage,
};
