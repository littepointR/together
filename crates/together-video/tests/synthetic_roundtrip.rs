// SPDX-License-Identifier: GPL-3.0-only

use std::time::{Duration, Instant};

use oink_protocol::v1::{
    self,
    dto::{VideoCodecKind, VideoStopReason},
};
use together_media::EncodedFrame;
use together_video::{
    BitrateController, FrameReassembler, MAX_CHUNK_PAYLOAD, VideoChunkSpec, VideoCloseSpec, VideoFeedbackSpec,
    VideoOpenSpec, VideoReadySpec, VideoResizeSpec, VideoWireMessage,
};

#[test]
fn wire_messages_roundtrip_through_v1_reliable_frames() {
    let cases = vec![
        VideoWireMessage::Open(VideoOpenSpec {
            session_id: 42,
            display_id: 7,
            max_width: 1920,
            max_height: 1080,
            fps: 60,
            codec: VideoCodecKind::H264,
        }),
        VideoWireMessage::Ready(VideoReadySpec {
            session_id: 42,
            display_id: 7,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: VideoCodecKind::H264,
        }),
        VideoWireMessage::Close(VideoCloseSpec {
            session_id: 42,
            reason: VideoStopReason::ViewerClosed,
        }),
        VideoWireMessage::Chunk(VideoChunkSpec {
            session_id: 42,
            frame_id: 99,
            pts_ns: 123_456_789,
            keyframe: true,
            chunk_index: 0,
            chunk_count: 1,
            payload: vec![0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f],
        }),
        VideoWireMessage::Feedback(VideoFeedbackSpec {
            session_id: 42,
            acked_frame_id: 98,
            target_bitrate_bps: 4_500_000,
            queue_depth: 2,
        }),
        VideoWireMessage::RequestKeyframe { session_id: 42 },
        VideoWireMessage::Resize(VideoResizeSpec {
            session_id: 42,
            width: 1280,
            height: 720,
            fps: 30,
        }),
    ];

    for msg in cases {
        let proto = msg.to_protocol_message().expect("to proto");
        let encoded = v1::frame::encode(&proto, v1::limits::RELIABLE_FRAME).expect("encode v1");
        let decoded = v1::frame::OpaqueFrame::parse_exact(&encoded, v1::limits::RELIABLE_FRAME)
            .expect("parse v1")
            .decode()
            .expect("decode v1");
        let back = VideoWireMessage::from_protocol_message(&decoded)
            .expect("validate video msg")
            .expect("recognized video variant");
        assert_eq!(back, msg);
    }
}

#[test]
fn reassembler_recovers_and_requests_keyframe_when_incomplete_frame_drops() {
    let payload_len = MAX_CHUNK_PAYLOAD * 2 + 123;
    let payload: Vec<u8> = (0..payload_len).map(|i| (i & 0xff) as u8).collect();
    let frame1 = EncodedFrame {
        data: payload.clone(),
        keyframe: true,
        pts_ns: 1_000,
        encoded_ns: 1_000,
    };
    let chunks1 = together_video::wire::split_encoded_frame(1, 1, &frame1).unwrap();
    assert_eq!(chunks1.len(), 3);

    let mut reassembler = FrameReassembler::new();
    // 推送第 1 帧的第 0 片，故意缺失第 1、2 片，直接推送第 2 帧第 0 片。
    let first = reassembler.push(&chunks1[0]).unwrap();
    assert!(first.frame.is_none());
    assert!(!first.dropped_incomplete);

    let frame2 = EncodedFrame {
        data: vec![0, 0, 0, 1, 0x65, 1, 2, 3],
        keyframe: true,
        pts_ns: 2_000,
        encoded_ns: 2_000,
    };
    let chunks2 = together_video::wire::split_encoded_frame(1, 2, &frame2).unwrap();
    let second = reassembler.push(&chunks2[0]).unwrap();
    assert!(second.dropped_incomplete);
    let assembled = second.frame.expect("completed frame 2");
    assert_eq!(assembled.frame_id, 2);
    assert_eq!(assembled.data, frame2.data);
}

#[test]
fn bitrate_controller_scales_down_on_congestion_and_recovers_on_clear_queue() {
    let t0 = Instant::now();
    let mut ctrl = BitrateController::new(8_000_000, 1_000_000, 16_000_000);
    let congested = VideoFeedbackSpec {
        session_id: 1,
        acked_frame_id: 10,
        target_bitrate_bps: 6_000_000,
        queue_depth: 5,
    };
    let reduced = ctrl.on_feedback(&congested, t0).expect("must reduce bitrate");
    assert_eq!(reduced, 6_000_000);

    // 冷却窗口未满前不会立即爬升。
    let clear = VideoFeedbackSpec {
        session_id: 1,
        acked_frame_id: 15,
        target_bitrate_bps: 12_000_000,
        queue_depth: 0,
    };
    assert!(ctrl.on_feedback(&clear, t0 + Duration::from_millis(100)).is_none());

    let raised = ctrl
        .on_feedback(&clear, t0 + Duration::from_millis(600))
        .expect("should ramp up after cooldown");
    assert_eq!(raised, 6_900_000);
}

#[cfg(target_os = "macos")]
#[test]
fn synthetic_sender_and_headless_receiver_decode_15_frames_end_to_end() {
    use together_video::{CaptureSource, ReceiverConfig, RenderSink, SenderConfig, VideoReceiver, VideoSender};

    let mut sender = VideoSender::start(SenderConfig {
        session_id: 77,
        display_id: 0,
        window_id: None,
        max_width: 640,
        max_height: 360,
        fps: 30,
        bitrate_bps: 2_500_000,
        min_bitrate_bps: 500_000,
        max_bitrate_bps: 8_000_000,
        source: CaptureSource::Synthetic {
            width: 640,
            height: 360,
            fps: 30,
        },
    })
    .expect("start synthetic sender");

    assert_eq!(sender.actual_dimensions(), (640, 360));

    let mut receiver = VideoReceiver::new(
        ReceiverConfig {
            session_id: 77,
            title: "Synthetic Test".into(),
            width_pt: 640,
            height_pt: 360,
            initial_bitrate_bps: 2_500_000,
            min_bitrate_bps: 500_000,
            max_bitrate_bps: 8_000_000,
            render_sink: RenderSink::Headless,
        },
        || {},
    )
    .expect("create headless receiver");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut chunk_count = 0usize;
    while receiver.frames_decoded() < 15 && Instant::now() < deadline {
        let chunks = sender.poll_chunks(Duration::from_millis(40)).expect("poll sender");
        for chunk in chunks {
            chunk_count += 1;
            let proto = chunk.to_protocol_message().expect("to proto");
            let encoded = v1::frame::encode(&proto, v1::limits::RELIABLE_FRAME).expect("encode");
            let decoded = v1::frame::OpaqueFrame::parse_exact(&encoded, v1::limits::RELIABLE_FRAME)
                .expect("parse")
                .decode()
                .expect("decode");
            let VideoWireMessage::Chunk(wire_chunk) =
                VideoWireMessage::from_protocol_message(&decoded).unwrap().unwrap()
            else {
                panic!("expected VideoChunk");
            };
            let outcome = receiver.push_chunk(&wire_chunk, Instant::now()).expect("push chunk");
            if outcome.request_keyframe {
                sender.request_keyframe();
            }
            if let Some(fb) = &outcome.feedback {
                let _ = sender.apply_feedback(fb, Instant::now());
            }
        }
    }

    assert!(chunk_count >= 15);
    assert!(
        receiver.frames_decoded() >= 15,
        "decoded {} frames",
        receiver.frames_decoded()
    );
    assert_eq!(receiver.last_dimensions(), Some((640, 360)));
    sender.stop();
}
