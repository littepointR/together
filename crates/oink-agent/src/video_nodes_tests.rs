// SPDX-License-Identifier: GPL-3.0-only

//! 双节点真实 QUIC 链路上的跨设备屏幕查看（`together.video/1` / `ScreenView` API）集成测试。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::api::{AgentApi, ApiError, ApiEvent, DeviceKey, OpenScreenViewParams, ScreenViewPhase};
use crate::node::{Node, NodeOptions};
use crate::snapshot_tests::common;
use oink_foundation::display::DisplayInfo;
use oink_foundation::{DeviceId, Point, Rect, Size};
use oink_test_support::clipboard::FakeClipboard;
use oink_test_support::input::FakeInput;

fn display(key: &str) -> DisplayInfo {
    DisplayInfo {
        key: key.into(),
        name: key.to_owned(),
        bounds: Rect::new(0.0, 0.0, 1600.0, 1000.0),
        pixel_width: 1600,
        pixel_height: 1000,
        reference_extent: Some(Size::new(400.0 / 686.0, 250.0 / 686.0)),
        rotation_deg: 0,
        is_primary: true,
        is_builtin: false,
        is_virtual: false,
    }
}

struct Dev {
    node: Node,
    _dir: tempfile::TempDir,
}

async fn start(name: &str) -> Dev {
    let dir = tempfile::tempdir().unwrap();
    let input = FakeInput::new();
    input.set_cursor(Point::new(800.0, 500.0));
    let clip = Arc::new(FakeClipboard::new());
    let node = Node::start(NodeOptions {
        net: oink_test_support::network_config(dir.path().into(), name, 0),
        input: Arc::new(input),
        displays: vec![display(name)],
        display_backend: None,
        clipboard: Some(clip),
        mode_switch_in_callback: true,
        capture_reports_key_repeat: false,
        cursor_trail: false,
    })
    .await
    .unwrap();
    Dev { node, _dir: dir }
}

async fn api<T: Send + 'static>(n: &Node, f: impl FnOnce(&Node) -> T + Send + 'static) -> T {
    let n = n.clone();
    tokio::task::spawn_blocking(move || f(&n)).await.unwrap()
}

#[test]
fn open_screen_view_rejects_self_and_unknown_device() {
    crate::test_watchdog::run(
        module_path!(),
        "open_screen_view_rejects_self_and_unknown_device",
        Some(4),
        async {
            let a = start("view-err-a").await;
            let self_err = api(&a.node, move |n| {
                n.open_screen_view(OpenScreenViewParams {
                    peer: n.id().into(),
                    display_id: 0,
                    max_width: 640,
                    max_height: 360,
                    fps: 30,
                })
            })
            .await
            .unwrap_err();
            assert!(matches!(self_err, ApiError::InvalidArgument { .. }), "{self_err:?}");

            let missing_err = api(&a.node, |n| {
                n.open_screen_view(OpenScreenViewParams {
                    peer: DeviceKey(DeviceId([0x77; 32])),
                    display_id: 0,
                    max_width: 640,
                    max_height: 360,
                    fps: 30,
                })
            })
            .await
            .unwrap_err();
            assert!(matches!(missing_err, ApiError::NotFound { .. }), "{missing_err:?}");
            a.node.shutdown().await;
        },
    );
}

#[cfg(target_os = "macos")]
#[test]
fn two_nodes_stream_synthetic_h264_over_quic_and_close_cleanly() {
    crate::test_watchdog::run(
        module_path!(),
        "two_nodes_stream_synthetic_h264_over_quic_and_close_cleanly",
        Some(6),
        async {
            let a = start("video-viewer").await;
            let b = start("video-host").await;
            common::pair(&a.node, &b.node).await;

            let events = Arc::new(Mutex::new(Vec::new()));
            let events_sink = Arc::clone(&events);
            let sub = a.node.subscribe(Arc::new(move |ev| {
                if let ApiEvent::ScreenViewsChanged(views) = ev {
                    events_sink.lock().unwrap().push(views.clone());
                }
            }));

            let b_key: DeviceKey = b.node.id().into();
            let started = Instant::now();
            let opened = api(&a.node, move |n| {
                n.open_screen_view(OpenScreenViewParams {
                    peer: b_key,
                    display_id: 0,
                    max_width: 640,
                    max_height: 360,
                    fps: 30,
                })
            })
            .await
            .expect("open screen view");
            assert_eq!(opened.phase, ScreenViewPhase::Connecting);

            let deadline = Instant::now() + Duration::from_secs(5);
            let mut streaming_snapshot = None;
            let mut last_views = Vec::new();
            while Instant::now() < deadline {
                let views = a.node.screen_views().unwrap();
                last_views = views.clone();
                if let Some(v) = views
                    .into_iter()
                    .find(|v| v.session_id == opened.session_id && v.phase == ScreenViewPhase::Streaming && v.frames_decoded >= 10)
                {
                    streaming_snapshot = Some(v);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let elapsed = started.elapsed();
            let streaming = streaming_snapshot.unwrap_or_else(|| {
                panic!(
                    "timed out waiting for 10 decoded H.264 frames over QUIC; last_views={last_views:?}, events={:?}",
                    events.lock().unwrap()
                )
            });
            println!(
                "M2 two-node QUIC H.264: session={}, {}x{} @ {}fps, decoded={} frames in {:?}",
                streaming.session_id,
                streaming.width,
                streaming.height,
                streaming.fps,
                streaming.frames_decoded,
                elapsed
            );
            assert_eq!((streaming.width, streaming.height), (640, 360));
            assert!(streaming.frames_decoded >= 10);

            // 重复打开同一设备/显示器应复用同一个会话而不新建流。
            let second = api(&a.node, move |n| {
                n.open_screen_view(OpenScreenViewParams {
                    peer: b_key,
                    display_id: 0,
                    max_width: 640,
                    max_height: 360,
                    fps: 30,
                })
            })
            .await
            .expect("re-open/focus existing screen view");
            assert_eq!(second.session_id, opened.session_id);

            api(&a.node, move |n| n.close_screen_view(opened.session_id))
                .await
                .expect("close screen view");
            assert!(a.node.screen_views().unwrap().is_empty());
            assert!(
                !events.lock().unwrap().is_empty(),
                "expected ScreenViewsChanged events"
            );

            a.node.unsubscribe(sub);
            a.node.shutdown().await;
            b.node.shutdown().await;
        },
    );
}
