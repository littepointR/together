// SPDX-License-Identifier: GPL-3.0-only

//! `together.video/1` 线协议转换与视频帧分片重装。

use oink_protocol::v1::{
    self, Message, RawMap,
    dto::{
        VideoChunk, VideoClose, VideoCodecKind, VideoFeedback, VideoOpen, VideoReady, VideoRequestKeyframe,
        VideoResize, VideoStopReason, VideoThumbnail, VideoThumbnailRequest,
    },
    schema::{Bytes, WireDto, WireValue},
};
use together_media::EncodedFrame;

use crate::VideoError;

/// 单个 `VideoChunk` 消息允许携带的最大 Annex-B 载荷字节数（配合 CBOR 头远小于 `MAX_RELIABLE_MESSAGE = 16384`）。
pub const MAX_CHUNK_PAYLOAD: usize = 12 * 1024;

/// 单帧重装允许的最大 Annex-B 字节数（2 MiB 防御上限）。
pub const MAX_ASSEMBLED_FRAME_BYTES: usize = 2 * 1024 * 1024;

/// 打开远端视频流的请求参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoOpenSpec {
    pub session_id: u32,
    pub display_id: u32,
    pub max_width: u16,
    pub max_height: u16,
    pub fps: u8,
    pub codec: VideoCodecKind,
}

/// 远端视频流就绪通知。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoReadySpec {
    pub session_id: u32,
    pub display_id: u32,
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    pub codec: VideoCodecKind,
}

/// 关闭视频流通知。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoCloseSpec {
    pub session_id: u32,
    pub reason: VideoStopReason,
}

/// 单个编码视频帧分片。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoChunkSpec {
    pub session_id: u32,
    pub frame_id: u64,
    pub pts_ns: u64,
    pub keyframe: bool,
    pub chunk_index: u16,
    pub chunk_count: u16,
    pub payload: Vec<u8>,
}

/// 接收端拥塞与确认反馈。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFeedbackSpec {
    pub session_id: u32,
    pub acked_frame_id: u64,
    pub target_bitrate_bps: u32,
    pub queue_depth: u16,
}

/// 动态分辨率或帧率调整通知。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoResizeSpec {
    pub session_id: u32,
    pub width: u16,
    pub height: u16,
    pub fps: u8,
}

/// 低帧率设备预览缩略图请求（`0x1407`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoThumbnailRequestSpec {
    pub display_id: u32,
    pub max_width: u16,
    pub max_height: u16,
}

/// 低帧率设备预览缩略图响应（`0x1408`）。
#[derive(Clone, PartialEq, Eq)]
pub struct VideoThumbnailSpec {
    pub display_id: u32,
    pub width: u16,
    pub height: u16,
    pub captured_at_ms: u64,
    pub jpeg: Vec<u8>,
}

impl std::fmt::Debug for VideoThumbnailSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoThumbnailSpec")
            .field("display_id", &self.display_id)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("captured_at_ms", &self.captured_at_ms)
            .field("jpeg_bytes", &self.jpeg.len())
            .finish()
    }
}

/// 解析后的类型化 `together.video/1` 线协议消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoWireMessage {
    Open(VideoOpenSpec),
    Ready(VideoReadySpec),
    Close(VideoCloseSpec),
    Chunk(VideoChunkSpec),
    Feedback(VideoFeedbackSpec),
    RequestKeyframe { session_id: u32 },
    Resize(VideoResizeSpec),
    ThumbnailRequest(VideoThumbnailRequestSpec),
    Thumbnail(VideoThumbnailSpec),
}

fn proto_err(e: impl std::fmt::Display) -> VideoError {
    VideoError::Protocol(e.to_string())
}

impl VideoOpenSpec {
    /// 转换为 `oink_protocol::v1::Message`。
    pub fn to_protocol_message(&self) -> Result<Message, VideoError> {
        let raw: RawMap = [
            (1, self.session_id.write()),
            (2, self.display_id.write()),
            (3, self.max_width.write()),
            (4, self.max_height.write()),
            (5, self.fps.write()),
            (6, self.codec.write()),
        ]
        .into();
        Ok(Message::VideoOpen(VideoOpen::from_raw(raw).map_err(proto_err)?))
    }

    /// 从 DTO 解析。
    pub fn from_dto(dto: &VideoOpen) -> Result<Self, VideoError> {
        Ok(Self {
            session_id: dto.session_id().map_err(proto_err)?,
            display_id: dto.display_id().map_err(proto_err)?,
            max_width: dto.max_width().map_err(proto_err)?,
            max_height: dto.max_height().map_err(proto_err)?,
            fps: dto.fps().map_err(proto_err)?,
            codec: dto.codec().map_err(proto_err)?,
        })
    }
}

impl VideoReadySpec {
    /// 转换为 `oink_protocol::v1::Message`。
    pub fn to_protocol_message(&self) -> Result<Message, VideoError> {
        let raw: RawMap = [
            (1, self.session_id.write()),
            (2, self.display_id.write()),
            (3, self.width.write()),
            (4, self.height.write()),
            (5, self.fps.write()),
            (6, self.codec.write()),
        ]
        .into();
        Ok(Message::VideoReady(VideoReady::from_raw(raw).map_err(proto_err)?))
    }

    /// 从 DTO 解析。
    pub fn from_dto(dto: &VideoReady) -> Result<Self, VideoError> {
        Ok(Self {
            session_id: dto.session_id().map_err(proto_err)?,
            display_id: dto.display_id().map_err(proto_err)?,
            width: dto.width().map_err(proto_err)?,
            height: dto.height().map_err(proto_err)?,
            fps: dto.fps().map_err(proto_err)?,
            codec: dto.codec().map_err(proto_err)?,
        })
    }
}

impl VideoCloseSpec {
    /// 转换为 `oink_protocol::v1::Message`。
    pub fn to_protocol_message(&self) -> Result<Message, VideoError> {
        let raw: RawMap = [(1, self.session_id.write()), (2, self.reason.write())].into();
        Ok(Message::VideoClose(VideoClose::from_raw(raw).map_err(proto_err)?))
    }

    /// 从 DTO 解析。
    pub fn from_dto(dto: &VideoClose) -> Result<Self, VideoError> {
        Ok(Self {
            session_id: dto.session_id().map_err(proto_err)?,
            reason: dto.reason().map_err(proto_err)?,
        })
    }
}

impl VideoChunkSpec {
    /// 转换为 `oink_protocol::v1::Message`。
    pub fn to_protocol_message(&self) -> Result<Message, VideoError> {
        if self.payload.len() > MAX_CHUNK_PAYLOAD {
            return Err(VideoError::InvalidFrame(format!(
                "chunk payload {} exceeds {MAX_CHUNK_PAYLOAD}",
                self.payload.len()
            )));
        }
        let raw: RawMap = [
            (1, self.session_id.write()),
            (2, self.frame_id.write()),
            (3, self.pts_ns.write()),
            (4, self.keyframe.write()),
            (5, self.chunk_index.write()),
            (6, self.chunk_count.write()),
            (7, Bytes::<12288>(self.payload.clone()).write()),
        ]
        .into();
        Ok(Message::VideoChunk(VideoChunk::from_raw(raw).map_err(proto_err)?))
    }

    /// 从 DTO 解析。
    pub fn from_dto(dto: &VideoChunk) -> Result<Self, VideoError> {
        Ok(Self {
            session_id: dto.session_id().map_err(proto_err)?,
            frame_id: dto.frame_id().map_err(proto_err)?,
            pts_ns: dto.pts_ns().map_err(proto_err)?,
            keyframe: dto.keyframe().map_err(proto_err)?,
            chunk_index: dto.chunk_index().map_err(proto_err)?,
            chunk_count: dto.chunk_count().map_err(proto_err)?,
            payload: dto.payload().map_err(proto_err)?.0,
        })
    }
}

impl VideoFeedbackSpec {
    /// 转换为 `oink_protocol::v1::Message`。
    pub fn to_protocol_message(&self) -> Result<Message, VideoError> {
        let raw: RawMap = [
            (1, self.session_id.write()),
            (2, self.acked_frame_id.write()),
            (3, self.target_bitrate_bps.write()),
            (4, self.queue_depth.write()),
        ]
        .into();
        Ok(Message::VideoFeedback(VideoFeedback::from_raw(raw).map_err(proto_err)?))
    }

    /// 从 DTO 解析。
    pub fn from_dto(dto: &VideoFeedback) -> Result<Self, VideoError> {
        Ok(Self {
            session_id: dto.session_id().map_err(proto_err)?,
            acked_frame_id: dto.acked_frame_id().map_err(proto_err)?,
            target_bitrate_bps: dto.target_bitrate_bps().map_err(proto_err)?,
            queue_depth: dto.queue_depth().map_err(proto_err)?,
        })
    }
}

impl VideoResizeSpec {
    /// 转换为 `oink_protocol::v1::Message`。
    pub fn to_protocol_message(&self) -> Result<Message, VideoError> {
        let raw: RawMap = [
            (1, self.session_id.write()),
            (2, self.width.write()),
            (3, self.height.write()),
            (4, self.fps.write()),
        ]
        .into();
        Ok(Message::VideoResize(VideoResize::from_raw(raw).map_err(proto_err)?))
    }

    /// 从 DTO 解析。
    pub fn from_dto(dto: &VideoResize) -> Result<Self, VideoError> {
        Ok(Self {
            session_id: dto.session_id().map_err(proto_err)?,
            width: dto.width().map_err(proto_err)?,
            height: dto.height().map_err(proto_err)?,
            fps: dto.fps().map_err(proto_err)?,
        })
    }
}

impl VideoThumbnailRequestSpec {
    /// 转换为 `oink_protocol::v1::Message`。
    pub fn to_protocol_message(&self) -> Result<Message, VideoError> {
        let raw: RawMap = [
            (1, self.display_id.write()),
            (2, self.max_width.write()),
            (3, self.max_height.write()),
        ]
        .into();
        Ok(Message::VideoThumbnailRequest(
            VideoThumbnailRequest::from_raw(raw).map_err(proto_err)?,
        ))
    }

    /// 从 DTO 解析。
    pub fn from_dto(dto: &VideoThumbnailRequest) -> Result<Self, VideoError> {
        Ok(Self {
            display_id: dto.display_id().map_err(proto_err)?,
            max_width: dto.max_width().map_err(proto_err)?,
            max_height: dto.max_height().map_err(proto_err)?,
        })
    }
}

impl VideoThumbnailSpec {
    /// 转换为 `oink_protocol::v1::Message`。
    pub fn to_protocol_message(&self) -> Result<Message, VideoError> {
        if self.jpeg.len() > MAX_CHUNK_PAYLOAD {
            return Err(VideoError::InvalidFrame(format!(
                "thumbnail payload {} exceeds {MAX_CHUNK_PAYLOAD}",
                self.jpeg.len()
            )));
        }
        let raw: RawMap = [
            (1, self.display_id.write()),
            (2, self.width.write()),
            (3, self.height.write()),
            (4, self.captured_at_ms.write()),
            (5, Bytes::<12288>(self.jpeg.clone()).write()),
        ]
        .into();
        Ok(Message::VideoThumbnail(
            VideoThumbnail::from_raw(raw).map_err(proto_err)?,
        ))
    }

    /// 从 DTO 解析。
    pub fn from_dto(dto: &VideoThumbnail) -> Result<Self, VideoError> {
        Ok(Self {
            display_id: dto.display_id().map_err(proto_err)?,
            width: dto.width().map_err(proto_err)?,
            height: dto.height().map_err(proto_err)?,
            captured_at_ms: dto.captured_at_ms().map_err(proto_err)?,
            jpeg: dto.jpeg().map_err(proto_err)?.0,
        })
    }
}

impl VideoWireMessage {
    /// 构造关键帧请求消息。
    pub fn request_keyframe_message(session_id: u32) -> Result<Message, VideoError> {
        let raw: RawMap = [(1, session_id.write())].into();
        Ok(Message::VideoRequestKeyframe(
            VideoRequestKeyframe::from_raw(raw).map_err(proto_err)?,
        ))
    }

    /// 转换为 `oink_protocol::v1::Message`。
    pub fn to_protocol_message(&self) -> Result<Message, VideoError> {
        match self {
            Self::Open(v) => v.to_protocol_message(),
            Self::Ready(v) => v.to_protocol_message(),
            Self::Close(v) => v.to_protocol_message(),
            Self::Chunk(v) => v.to_protocol_message(),
            Self::Feedback(v) => v.to_protocol_message(),
            Self::RequestKeyframe { session_id } => Self::request_keyframe_message(*session_id),
            Self::Resize(v) => v.to_protocol_message(),
            Self::ThumbnailRequest(v) => v.to_protocol_message(),
            Self::Thumbnail(v) => v.to_protocol_message(),
        }
    }

    /// 从 `oink_protocol::v1::Message` 解析；若属于其他流的消息则返 `Ok(None)`。
    pub fn from_protocol_message(msg: &Message) -> Result<Option<Self>, v1::Error> {
        match msg {
            Message::VideoOpen(dto) => Ok(Some(Self::Open(
                VideoOpenSpec::from_dto(dto).map_err(|_| v1::ErrorCode::MalformedFrame)?,
            ))),
            Message::VideoReady(dto) => Ok(Some(Self::Ready(
                VideoReadySpec::from_dto(dto).map_err(|_| v1::ErrorCode::MalformedFrame)?,
            ))),
            Message::VideoClose(dto) => Ok(Some(Self::Close(
                VideoCloseSpec::from_dto(dto).map_err(|_| v1::ErrorCode::MalformedFrame)?,
            ))),
            Message::VideoChunk(dto) => Ok(Some(Self::Chunk(
                VideoChunkSpec::from_dto(dto).map_err(|_| v1::ErrorCode::MalformedFrame)?,
            ))),
            Message::VideoFeedback(dto) => Ok(Some(Self::Feedback(
                VideoFeedbackSpec::from_dto(dto).map_err(|_| v1::ErrorCode::MalformedFrame)?,
            ))),
            Message::VideoRequestKeyframe(dto) => Ok(Some(Self::RequestKeyframe {
                session_id: dto.session_id()?,
            })),
            Message::VideoResize(dto) => Ok(Some(Self::Resize(
                VideoResizeSpec::from_dto(dto).map_err(|_| v1::ErrorCode::MalformedFrame)?,
            ))),
            Message::VideoThumbnailRequest(dto) => Ok(Some(Self::ThumbnailRequest(
                VideoThumbnailRequestSpec::from_dto(dto).map_err(|_| v1::ErrorCode::MalformedFrame)?,
            ))),
            Message::VideoThumbnail(dto) => Ok(Some(Self::Thumbnail(
                VideoThumbnailSpec::from_dto(dto).map_err(|_| v1::ErrorCode::MalformedFrame)?,
            ))),
            _ => Ok(None),
        }
    }
}

/// 将一帧编码后的 Annex-B 数据按 [`MAX_CHUNK_PAYLOAD`] 切片为 `VideoChunkSpec` 序列。
pub fn split_encoded_frame(
    session_id: u32,
    frame_id: u64,
    frame: &EncodedFrame,
) -> Result<Vec<VideoChunkSpec>, VideoError> {
    if frame.data.is_empty() {
        return Err(VideoError::InvalidFrame("cannot split empty encoded frame".into()));
    }
    if frame.data.len() > MAX_ASSEMBLED_FRAME_BYTES {
        return Err(VideoError::InvalidFrame(format!(
            "encoded frame size {} exceeds {MAX_ASSEMBLED_FRAME_BYTES}",
            frame.data.len()
        )));
    }
    let slices: Vec<&[u8]> = frame.data.chunks(MAX_CHUNK_PAYLOAD).collect();
    let chunk_count = u16::try_from(slices.len())
        .map_err(|_| VideoError::InvalidFrame("encoded frame chunk count overflow".into()))?;
    let pts_ns = u64::try_from(frame.pts_ns.max(0)).unwrap_or(0);

    Ok(slices
        .into_iter()
        .enumerate()
        .map(|(index, slice)| VideoChunkSpec {
            session_id,
            frame_id,
            pts_ns,
            keyframe: frame.keyframe,
            chunk_index: index as u16,
            chunk_count,
            payload: slice.to_vec(),
        })
        .collect())
}

/// 重装完成的一帧 Annex-B 视频数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledFrame {
    pub session_id: u32,
    pub frame_id: u64,
    pub pts_ns: i64,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

/// [`FrameReassembler::push`] 的输出结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReassemblyOutput {
    /// 若本分片恰好完成当前帧重组，则返回完整帧。
    pub frame: Option<AssembledFrame>,
    /// 若中途丢失未完成帧的后续分片，则建议接收端立即请求关键帧以恢复解码状态。
    pub dropped_incomplete: bool,
}

#[derive(Debug)]
struct ActiveFrame {
    session_id: u32,
    frame_id: u64,
    pts_ns: u64,
    keyframe: bool,
    chunks: Vec<Option<Vec<u8>>>,
    received: usize,
    total_bytes: usize,
}

/// 单流有损保护型分片重装器。
#[derive(Debug, Default)]
pub struct FrameReassembler {
    active: Option<ActiveFrame>,
    last_completed_frame_id: Option<u64>,
}

impl FrameReassembler {
    /// 创建分片重装器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 清空在途未完成帧状态。
    pub fn reset(&mut self) {
        self.active = None;
    }

    /// 推入一个分片；当全部分片收齐时返回完整帧。
    pub fn push(&mut self, chunk: &VideoChunkSpec) -> Result<ReassemblyOutput, VideoError> {
        if chunk.chunk_count == 0 {
            return Err(VideoError::InvalidFrame("chunk_count must be > 0".into()));
        }
        if chunk.chunk_index >= chunk.chunk_count {
            return Err(VideoError::InvalidFrame(format!(
                "chunk_index {} out of range ({})",
                chunk.chunk_index, chunk.chunk_count
            )));
        }
        if chunk.payload.len() > MAX_CHUNK_PAYLOAD {
            return Err(VideoError::InvalidFrame(format!(
                "chunk payload {} exceeds {MAX_CHUNK_PAYLOAD}",
                chunk.payload.len()
            )));
        }
        if self.last_completed_frame_id.is_some_and(|done| chunk.frame_id <= done) {
            return Ok(ReassemblyOutput {
                frame: None,
                dropped_incomplete: false,
            });
        }

        let mut dropped_incomplete = false;
        let replace = match &self.active {
            None => true,
            Some(cur) if chunk.frame_id < cur.frame_id => {
                return Ok(ReassemblyOutput {
                    frame: None,
                    dropped_incomplete: false,
                });
            }
            Some(cur) if chunk.frame_id > cur.frame_id => {
                dropped_incomplete = true;
                true
            }
            Some(cur)
                if cur.chunks.len() != usize::from(chunk.chunk_count)
                    || cur.session_id != chunk.session_id
                    || cur.keyframe != chunk.keyframe =>
            {
                return Err(VideoError::InvalidFrame(
                    "inconsistent metadata across chunks of the same frame".into(),
                ));
            }
            Some(_) => false,
        };

        if replace {
            self.active = Some(ActiveFrame {
                session_id: chunk.session_id,
                frame_id: chunk.frame_id,
                pts_ns: chunk.pts_ns,
                keyframe: chunk.keyframe,
                chunks: vec![None; usize::from(chunk.chunk_count)],
                received: 0,
                total_bytes: 0,
            });
        }

        let Some(active) = self.active.as_mut() else {
            return Ok(ReassemblyOutput {
                frame: None,
                dropped_incomplete,
            });
        };

        let idx = usize::from(chunk.chunk_index);
        if active.chunks[idx].is_some() {
            return Ok(ReassemblyOutput {
                frame: None,
                dropped_incomplete,
            });
        }

        let next_bytes = active.total_bytes.saturating_add(chunk.payload.len());
        if next_bytes > MAX_ASSEMBLED_FRAME_BYTES {
            self.active = None;
            return Err(VideoError::InvalidFrame(format!(
                "reassembled frame exceeds {MAX_ASSEMBLED_FRAME_BYTES} bytes"
            )));
        }
        active.total_bytes = next_bytes;
        active.chunks[idx] = Some(chunk.payload.clone());
        active.received += 1;

        if active.received == active.chunks.len() {
            let done = self.active.take().unwrap();
            self.last_completed_frame_id = Some(done.frame_id);
            let mut data = Vec::with_capacity(done.total_bytes);
            for part in done.chunks.into_iter().flatten() {
                data.extend_from_slice(&part);
            }
            return Ok(ReassemblyOutput {
                frame: Some(AssembledFrame {
                    session_id: done.session_id,
                    frame_id: done.frame_id,
                    pts_ns: i64::try_from(done.pts_ns).unwrap_or(i64::MAX),
                    keyframe: done.keyframe,
                    data,
                }),
                dropped_incomplete,
            });
        }

        Ok(ReassemblyOutput {
            frame: None,
            dropped_incomplete,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_messages_roundtrip_and_reject_oversized_payload() {
        let req = VideoWireMessage::ThumbnailRequest(VideoThumbnailRequestSpec {
            display_id: 2,
            max_width: 320,
            max_height: 180,
        });
        let wire = req.to_protocol_message().expect("encode thumbnail request");
        assert_eq!(VideoWireMessage::from_protocol_message(&wire).unwrap(), Some(req));

        let thumb = VideoWireMessage::Thumbnail(VideoThumbnailSpec {
            display_id: 2,
            width: 320,
            height: 180,
            captured_at_ms: 1_700_000_000_123,
            jpeg: vec![0xFF, 0xD8, 0xFF, 0xD9],
        });
        let wire = thumb.to_protocol_message().expect("encode thumbnail");
        assert_eq!(VideoWireMessage::from_protocol_message(&wire).unwrap(), Some(thumb));

        let too_big = VideoThumbnailSpec {
            display_id: 0,
            width: 320,
            height: 180,
            captured_at_ms: 1,
            jpeg: vec![0xAB; MAX_CHUNK_PAYLOAD + 1],
        };
        assert!(matches!(
            too_big.to_protocol_message(),
            Err(VideoError::InvalidFrame(_))
        ));
    }
}
