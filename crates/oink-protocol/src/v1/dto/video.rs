// SPDX-License-Identifier: GPL-3.0-only

//! Video streaming negotiation, frame chunking, and congestion feedback DTOs (`together.video/1`).

use super::*;
use crate::v1::schema::{no_validation, open_enum, wire_map};

open_enum!(VideoCodecKind {
    H264 = 1,
});

open_enum!(VideoStopReason {
    UserRequested = 0,
    ViewerClosed = 1,
    PermissionDenied = 2,
    CaptureUnavailable = 3,
    Unsupported = 4,
    Busy = 5,
    InternalError = 6,
});

wire_map!(VideoOpen, no_validation, {
    1 => session_id: u32 = required;
    2 => display_id: u32 = required;
    3 => max_width: u16 = required;
    4 => max_height: u16 = required;
    5 => fps: u8 = required;
    6 => codec: VideoCodecKind = required;
});

wire_map!(VideoReady, no_validation, {
    1 => session_id: u32 = required;
    2 => display_id: u32 = required;
    3 => width: u16 = required;
    4 => height: u16 = required;
    5 => fps: u8 = required;
    6 => codec: VideoCodecKind = required;
});

wire_map!(VideoClose, no_validation, {
    1 => session_id: u32 = required;
    2 => reason: VideoStopReason = required;
});

wire_map!(VideoChunk, no_validation, {
    1 => session_id: u32 = required;
    2 => frame_id: u64 = required;
    3 => pts_ns: u64 = required;
    4 => keyframe: bool = required;
    5 => chunk_index: u16 = required;
    6 => chunk_count: u16 = required;
    7 => payload: Bytes<12288> = required;
});

wire_map!(VideoFeedback, no_validation, {
    1 => session_id: u32 = required;
    2 => acked_frame_id: u64 = required;
    3 => target_bitrate_bps: u32 = required;
    4 => queue_depth: u16 = required;
});

wire_map!(VideoRequestKeyframe, no_validation, {
    1 => session_id: u32 = required;
});

wire_map!(VideoResize, no_validation, {
    1 => session_id: u32 = required;
    2 => width: u16 = required;
    3 => height: u16 = required;
    4 => fps: u8 = required;
});

wire_map!(VideoThumbnailRequest, no_validation, {
    1 => display_id: u32 = required;
    2 => max_width: u16 = required;
    3 => max_height: u16 = required;
});

wire_map!(VideoThumbnail, no_validation, {
    1 => display_id: u32 = required;
    2 => width: u16 = required;
    3 => height: u16 = required;
    4 => captured_at_ms: u64 = required;
    5 => jpeg: Bytes<12288> = required;
});

wire_map!(RemoteWindowInfo, no_validation, {
    1 => window_id: u32 = required;
    2 => app_name: Text<128> = required;
    3 => title: Text<256> = required;
    4 => width: u16 = required;
    5 => height: u16 = required;
});

wire_map!(VideoWindowListRequest, no_validation, {
    1 => max_entries: u16 = required;
});

wire_map!(VideoWindowList, no_validation, {
    1 => windows: List<RemoteWindowInfo, 64> = required;
});

wire_map!(VideoOpenWindow, no_validation, {
    1 => session_id: u32 = required;
    2 => window_id: u32 = required;
    3 => max_width: u16 = required;
    4 => max_height: u16 = required;
    5 => fps: u8 = required;
    6 => codec: VideoCodecKind = required;
});

wire_map!(VideoActivateWindow, no_validation, {
    1 => window_id: u32 = required;
});
