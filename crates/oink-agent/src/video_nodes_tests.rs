// SPDX-License-Identifier: GPL-3.0-only

//! 双节点真实 QUIC 链路上的跨设备屏幕查看（`together.video/1` / `ScreenView` API）与投射传送门集成测试。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::api::{AgentApi, ApiError, ApiEvent, DeviceKey, OpenScreenViewParams, ScreenViewPhase, TaskSwitcherMode};
use crate::node::{Node, NodeOptions};
use crate::snapshot_tests::common;
use oink_clipboard::{ClipData, Sensitivity};
use oink_foundation::display::DisplayInfo;
use oink_foundation::input::{
    CaptureMode, CapturedEvent, Disposition, InjectEvent, InputEvent, KeyCode, MouseButton, SourceKind,
};
use oink_foundation::{DeviceId, Point, Rect, Size};
use oink_input::InputBackend;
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
    input: FakeInput,
    clipboard: Arc<FakeClipboard>,
    _dir: tempfile::TempDir,
}

async fn start(name: &str) -> Dev {
    let dir = tempfile::tempdir().unwrap();
    let input = FakeInput::new();
    input.set_cursor(Point::new(50.0, 50.0));
    let clip = Arc::new(FakeClipboard::new());
    let node = Node::start(NodeOptions {
        net: oink_test_support::network_config(dir.path().into(), name, 0),
        input: Arc::new(input.clone()),
        displays: vec![display(name)],
        display_backend: None,
        clipboard: Some(clip.clone()),
        mode_switch_in_callback: true,
        capture_reports_key_repeat: false,
        cursor_trail: false,
    })
    .await
    .unwrap();
    Dev {
        node,
        input,
        clipboard: clip,
        _dir: dir,
    }
}

async fn api<T: Send + 'static>(n: &Node, f: impl FnOnce(&Node) -> T + Send + 'static) -> T {
    let n = n.clone();
    tokio::task::spawn_blocking(move || f(&n)).await.unwrap()
}

async fn wait_for(what: &str, secs: f64, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while !f() {
        if Instant::now() >= end {
            panic!("timed out waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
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
                    window_id: None,
                    window_title: None,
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
                    window_id: None,
                    window_title: None,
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
                    window_id: None,
                    window_title: None,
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
                if let Some(v) = views.into_iter().find(|v| {
                    v.session_id == opened.session_id && v.phase == ScreenViewPhase::Streaming && v.frames_decoded >= 10
                }) {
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
                    window_id: None,
                    window_title: None,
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
            assert!(!events.lock().unwrap().is_empty(), "expected ScreenViewsChanged events");

            a.node.unsubscribe(sub);
            a.node.shutdown().await;
            b.node.shutdown().await;
        },
    );
}

#[cfg(target_os = "macos")]
#[test]
fn projected_portal_routes_input_and_clipboard_over_quic_and_escapes_cleanly() {
    crate::test_watchdog::run(
        module_path!(),
        "projected_portal_routes_input_and_clipboard_over_quic_and_escapes_cleanly",
        Some(10),
        async {
            let viewer = start("portal-viewer").await;
            let host = start("portal-host").await;
            common::pair(&viewer.node, &host.node).await;

            // Open 640x360 stream so viewer enters Streaming phase over QUIC.
            let host_key: DeviceKey = host.node.id().into();
            let opened = api(&viewer.node, move |n| {
                n.open_screen_view(OpenScreenViewParams {
                    peer: host_key,
                    display_id: 0,
                    window_id: None,
                    window_title: None,
                    max_width: 640,
                    max_height: 360,
                    fps: 30,
                })
            })
            .await
            .expect("open screen view");

            wait_for("streaming video session", 5.0, || {
                viewer.node.screen_views().unwrap_or_default().iter().any(|v| {
                    v.session_id == opened.session_id && v.phase == ScreenViewPhase::Streaming && v.frames_decoded >= 5
                })
            })
            .await;

            // Install 16:9 windowed portal at (200, 150, 800, 450) matching 640x360 stream.
            crate::video::set_portal_geometry_for_test(
                &viewer.node,
                opened.session_id,
                Some(together_video::WindowGeometry {
                    x: 200.0,
                    y: 150.0,
                    width: 800.0,
                    height: 450.0,
                    active: true,
                    fullscreen: false,
                }),
            )
            .expect("set portal geometry");
            tokio::time::sleep(Duration::from_millis(60)).await;

            // Slide cursor from (50, 50) into portal center (600, 375) => remote center (800, 500).
            let disp = viewer.input.feed(&CapturedEvent {
                event: InputEvent::PointerDelta { dx: 550.0, dy: 325.0 },
                source: SourceKind::Mouse,
                physical: true,
                time_us: 1_000,
                cursor: Some(Point::new(600.0, 375.0)),
            });
            assert_eq!(disp, Disposition::Swallow);

            wait_for("focus handoff via projected portal", 3.0, || {
                viewer.node.focus().is_some_and(|f| f.device == host_key)
                    && host.node.focus().is_some_and(|f| f.device == host_key)
                    && matches!(viewer.input.mode(), Some(CaptureMode::Remote { .. }))
            })
            .await;

            wait_for("remote cursor lands at display center (800, 500)", 3.0, || {
                let p = host.input.cursor_position().unwrap();
                (p.x - 800.0).abs() < 2.0 && (p.y - 500.0).abs() < 2.0
            })
            .await;

            // Move inside portal (+200, +112.5) = +25% of (800, 450) => remote (+400, +250) = (1200, 750).
            let d_move = viewer.input.feed(&CapturedEvent {
                event: InputEvent::PointerDelta { dx: 200.0, dy: 112.5 },
                source: SourceKind::Mouse,
                physical: true,
                time_us: 2_000,
                cursor: None,
            });
            assert_eq!(d_move, Disposition::Swallow);
            wait_for("scaled motion reaches remote (1200, 750)", 3.0, || {
                let p = host.input.cursor_position().unwrap();
                (p.x - 1200.0).abs() < 3.0 && (p.y - 750.0).abs() < 3.0
            })
            .await;

            // Keyboard and mouse click inside portal forward over single I0 channel and swallow locally.
            host.input.take_injected();
            for pressed in [true, false] {
                assert_eq!(
                    viewer.input.feed(&CapturedEvent {
                        event: InputEvent::Key {
                            code: KeyCode::keyboard(0x04),
                            pressed,
                        },
                        source: SourceKind::Keyboard,
                        physical: true,
                        time_us: 3_000 + u64::from(!pressed),
                        cursor: None,
                    }),
                    Disposition::Swallow
                );
                assert_eq!(
                    viewer.input.feed(&CapturedEvent {
                        event: InputEvent::Button {
                            button: MouseButton::Left,
                            pressed,
                        },
                        source: SourceKind::Mouse,
                        physical: true,
                        time_us: 4_000 + u64::from(!pressed),
                        cursor: None,
                    }),
                    Disposition::Swallow
                );
            }
            wait_for("I0 injected key & button on host", 3.0, || {
                let evs = host.input.injected();
                evs.contains(&InjectEvent::Key {
                    code: KeyCode::keyboard(0x04),
                    pressed: true,
                }) && evs.contains(&InjectEvent::Key {
                    code: KeyCode::keyboard(0x04),
                    pressed: false,
                }) && evs.contains(&InjectEvent::Button {
                    button: MouseButton::Left,
                    pressed: true,
                }) && evs.contains(&InjectEvent::Button {
                    button: MouseButton::Left,
                    pressed: false,
                })
            })
            .await;

            // Clipboard sync (B0) remains operational while portal controls host.
            host.clipboard.copy(
                vec![ClipData::Text("portal-clipboard-sync".into())],
                Sensitivity::Normal,
            );
            wait_for("clipboard B0 sync during projected portal", 3.0, || {
                viewer.clipboard.items() == vec![ClipData::Text("portal-clipboard-sync".into())]
            })
            .await;

            // Switch viewer portal to fullscreen -> edge push without escape stays confined,
            // then explicit return_pointer_home releases focus back to viewer.
            let updated = api(&viewer.node, move |n| {
                n.set_screen_view_fullscreen(opened.session_id, true)
            })
            .await
            .expect("enable fullscreen");
            assert!(updated.fullscreen);
            crate::video::set_portal_geometry_for_test(
                &viewer.node,
                opened.session_id,
                Some(together_video::WindowGeometry {
                    x: 0.0,
                    y: 0.0,
                    width: 1600.0,
                    height: 1000.0,
                    active: true,
                    fullscreen: true,
                }),
            )
            .expect("set fullscreen geometry");
            tokio::time::sleep(Duration::from_millis(60)).await;

            assert_eq!(
                viewer.input.feed(&CapturedEvent {
                    event: InputEvent::PointerDelta { dx: -5000.0, dy: 0.0 },
                    source: SourceKind::Mouse,
                    physical: true,
                    time_us: 5_000,
                    cursor: None,
                }),
                Disposition::Swallow
            );
            tokio::time::sleep(Duration::from_millis(40)).await;
            assert_eq!(viewer.node.focus().unwrap().device, host_key);

            api(&viewer.node, |n| n.return_pointer_home())
                .await
                .expect("return pointer home");
            let viewer_key: DeviceKey = viewer.node.id().into();
            wait_for("return_pointer_home exits fullscreen portal", 3.0, || {
                viewer.node.focus().is_some_and(|f| f.device == viewer_key)
                    && viewer.input.mode() == Some(CaptureMode::Local)
            })
            .await;

            // Restore windowed portal, slide in, then slide past border for seamless exit.
            crate::video::set_portal_geometry_for_test(
                &viewer.node,
                opened.session_id,
                Some(together_video::WindowGeometry {
                    x: 200.0,
                    y: 150.0,
                    width: 800.0,
                    height: 450.0,
                    active: true,
                    fullscreen: false,
                }),
            )
            .expect("restore windowed geometry");
            tokio::time::sleep(Duration::from_millis(60)).await;

            // Move outside the escaped viewport first to clear `portal_escaped_session`.
            assert_eq!(
                viewer.input.feed(&CapturedEvent {
                    event: InputEvent::PointerDelta { dx: -700.0, dy: -300.0 },
                    source: SourceKind::Mouse,
                    physical: true,
                    time_us: 5_500,
                    cursor: Some(Point::new(100.0, 200.0)),
                }),
                Disposition::Pass
            );

            assert_eq!(
                viewer.input.feed(&CapturedEvent {
                    event: InputEvent::PointerDelta { dx: 150.0, dy: 0.0 },
                    source: SourceKind::Mouse,
                    physical: true,
                    time_us: 6_000,
                    cursor: Some(Point::new(250.0, 200.0)),
                }),
                Disposition::Swallow
            );
            wait_for("re-entered windowed portal", 3.0, || {
                viewer.node.focus().is_some_and(|f| f.device == host_key)
            })
            .await;

            assert_eq!(
                viewer.input.feed(&CapturedEvent {
                    event: InputEvent::PointerDelta { dx: -100.0, dy: 0.0 },
                    source: SourceKind::Mouse,
                    physical: true,
                    time_us: 7_000,
                    cursor: None,
                }),
                Disposition::Swallow
            );
            wait_for("windowed portal seamless exit restores viewer cursor", 3.0, || {
                viewer.node.focus().is_some_and(|f| f.device == viewer_key)
                    && viewer.input.mode() == Some(CaptureMode::Local)
                    && (viewer.input.cursor_position().unwrap().x - 150.0).abs() < 2.0
            })
            .await;

            api(&viewer.node, move |n| n.close_screen_view(opened.session_id))
                .await
                .expect("close screen view");
            viewer.node.shutdown().await;
            host.node.shutdown().await;
        },
    );
}

#[cfg(target_os = "macos")]
#[test]
fn task_switcher_cycles_physical_and_projected_devices_with_live_thumbnails_and_clean_modifiers() {
    crate::test_watchdog::run(
        module_path!(),
        "task_switcher_cycles_physical_and_projected_devices_with_live_thumbnails_and_clean_modifiers",
        Some(12),
        async {
            let viewer = start("switcher-viewer").await;
            let host = start("switcher-host").await;
            common::pair(&viewer.node, &host.node).await;

            let viewer_key: DeviceKey = viewer.node.id().into();
            let host_key: DeviceKey = host.node.id().into();

            wait_for("both devices online in switcher roster", 5.0, || {
                viewer
                    .node
                    .task_switcher_state()
                    .is_ok_and(|s| s.items.len() == 2 && viewer.node.focus().is_some())
            })
            .await;

            let feed_key = |input: &FakeInput, code: KeyCode, pressed: bool, time_us: u64| {
                input.feed(&CapturedEvent {
                    event: InputEvent::Key { code, pressed },
                    source: SourceKind::Keyboard,
                    physical: true,
                    time_us,
                    cursor: None,
                })
            };

            let ctrl = KeyCode::LEFT_CTRL;
            let alt = KeyCode::LEFT_ALT;
            let shift = KeyCode::LEFT_SHIFT;
            let tab = KeyCode::keyboard(0x2B);

            // Phase A: Physical mode cycling + live 0x1407/0x1408 JPEG thumbnail + clean modifier release.
            feed_key(&viewer.input, ctrl, true, 100);
            feed_key(&viewer.input, alt, true, 110);
            assert_eq!(feed_key(&viewer.input, tab, true, 120), Disposition::Swallow);
            assert_eq!(feed_key(&viewer.input, tab, false, 130), Disposition::Swallow);

            wait_for(
                "task switcher open with physical peer and live JPEG thumbnail",
                3.0,
                || {
                    viewer.node.task_switcher_state().is_ok_and(|s| {
                        s.open
                            && s.items.get(s.selected).is_some_and(|item| {
                                item.device == host_key
                                    && item.mode == TaskSwitcherMode::Physical
                                    && item
                                        .thumbnail
                                        .as_deref()
                                        .is_some_and(|t| t.starts_with("data:image/jpeg;base64,"))
                            })
                    })
                },
            )
            .await;

            host.input.take_injected();
            feed_key(&viewer.input, alt, false, 140);
            feed_key(&viewer.input, ctrl, false, 150);

            wait_for("releasing modifiers commits jump to physical host", 3.0, || {
                viewer.node.task_switcher_state().is_ok_and(|s| !s.open)
                    && viewer.node.focus().is_some_and(|f| f.device == host_key)
                    && host.node.focus().is_some_and(|f| f.device == host_key)
            })
            .await;

            let host_injected = host.input.take_injected();
            assert!(
                !host_injected
                    .iter()
                    .any(|ev| matches!(ev, InjectEvent::Key { code, .. } if *code == tab)),
                "trigger key Tab must never leak to host: {host_injected:?}"
            );

            // Phase B: Switcher steps reverse cleanly back to Local (self) while focus is on Physical host.
            feed_key(&viewer.input, ctrl, true, 200);
            feed_key(&viewer.input, alt, true, 210);
            feed_key(&viewer.input, shift, true, 215);
            assert_eq!(feed_key(&viewer.input, tab, true, 220), Disposition::Swallow);
            assert_eq!(feed_key(&viewer.input, tab, false, 230), Disposition::Swallow);
            feed_key(&viewer.input, shift, false, 235);
            wait_for("switcher selects local device", 3.0, || {
                viewer
                    .node
                    .task_switcher_state()
                    .is_ok_and(|s| s.open && s.items.get(s.selected).is_some_and(|i| i.device == viewer_key))
            })
            .await;
            feed_key(&viewer.input, alt, false, 240);
            feed_key(&viewer.input, ctrl, false, 250);
            wait_for("switcher returns focus to local device", 3.0, || {
                viewer.node.task_switcher_state().is_ok_and(|s| !s.open)
                    && viewer.node.focus().is_some_and(|f| f.device == viewer_key)
                    && viewer.input.mode() == Some(CaptureMode::Local)
            })
            .await;
            let host_after_release = host.input.take_injected();
            for modifier in [ctrl, alt] {
                let downs = host_after_release
                    .iter()
                    .filter(|ev| matches!(ev, InjectEvent::Key { code, pressed: true } if *code == modifier))
                    .count();
                let ups = host_after_release
                    .iter()
                    .filter(|ev| matches!(ev, InjectEvent::Key { code, pressed: false } if *code == modifier))
                    .count();
                assert_eq!(
                    downs, ups,
                    "stuck modifier {modifier:?} on host: {host_after_release:?}"
                );
            }

            // Phase C: Open ScreenView so host enters Projected mode in the switcher.
            let opened = api(&viewer.node, move |n| {
                n.open_screen_view(OpenScreenViewParams {
                    peer: host_key,
                    display_id: 0,
                    window_id: None,
                    window_title: None,
                    max_width: 640,
                    max_height: 360,
                    fps: 30,
                })
            })
            .await
            .expect("open screen view");

            wait_for("streaming video session for projected switcher", 5.0, || {
                viewer.node.screen_views().unwrap_or_default().iter().any(|v| {
                    v.session_id == opened.session_id && v.phase == ScreenViewPhase::Streaming && v.frames_decoded >= 3
                })
            })
            .await;

            crate::video::set_portal_geometry_for_test(
                &viewer.node,
                opened.session_id,
                Some(together_video::WindowGeometry {
                    x: 200.0,
                    y: 150.0,
                    width: 640.0,
                    height: 360.0,
                    active: false,
                    fullscreen: false,
                }),
            )
            .expect("set portal geometry");
            tokio::time::sleep(Duration::from_millis(60)).await;

            feed_key(&viewer.input, ctrl, true, 300);
            feed_key(&viewer.input, alt, true, 310);
            feed_key(&viewer.input, tab, true, 320);
            feed_key(&viewer.input, tab, false, 330);
            wait_for("switcher sees host in Projected mode", 3.0, || {
                viewer.node.task_switcher_state().is_ok_and(|s| {
                    s.open
                        && s.items.get(s.selected).is_some_and(|item| {
                            item.device == host_key
                                && item.mode == TaskSwitcherMode::Projected
                                && item.session_id == Some(opened.session_id)
                        })
                })
            })
            .await;

            // Reverse step with Shift+Tab back to Local, then forward back to Projected host.
            feed_key(&viewer.input, shift, true, 340);
            feed_key(&viewer.input, tab, true, 350);
            feed_key(&viewer.input, tab, false, 360);
            feed_key(&viewer.input, shift, false, 370);
            wait_for("Shift+Tab reverses switcher selection to viewer", 3.0, || {
                viewer
                    .node
                    .task_switcher_state()
                    .is_ok_and(|s| s.open && s.items.get(s.selected).is_some_and(|i| i.device == viewer_key))
            })
            .await;

            feed_key(&viewer.input, tab, true, 380);
            feed_key(&viewer.input, tab, false, 390);
            wait_for("Tab steps forward again to projected host", 3.0, || {
                viewer
                    .node
                    .task_switcher_state()
                    .is_ok_and(|s| s.open && s.items.get(s.selected).is_some_and(|i| i.device == host_key))
            })
            .await;

            feed_key(&viewer.input, alt, false, 400);
            feed_key(&viewer.input, ctrl, false, 410);
            wait_for(
                "committing projected item activates portal and focuses host",
                3.0,
                || {
                    viewer.node.task_switcher_state().is_ok_and(|s| !s.open)
                        && viewer
                            .node
                            .screen_views()
                            .unwrap_or_default()
                            .iter()
                            .any(|v| v.session_id == opened.session_id && v.portal_active)
                        && viewer.node.focus().is_some_and(|f| f.device == host_key)
                },
            )
            .await;

            // Keypress inside projected portal forwards over I0.
            host.input.take_injected();
            assert_eq!(
                feed_key(&viewer.input, KeyCode::keyboard(0x04), true, 420),
                Disposition::Swallow
            );
            assert_eq!(
                feed_key(&viewer.input, KeyCode::keyboard(0x04), false, 430),
                Disposition::Swallow
            );
            wait_for("key arrives on host through activated portal", 3.0, || {
                host.input
                    .take_injected()
                    .into_iter()
                    .any(|ev| matches!(ev, InjectEvent::Key { code, pressed: true } if code == KeyCode::keyboard(0x04)))
            })
            .await;

            // Escape cancels switcher without disrupting active projected portal.
            feed_key(&viewer.input, ctrl, true, 440);
            feed_key(&viewer.input, alt, true, 450);
            feed_key(&viewer.input, tab, true, 460);
            feed_key(&viewer.input, tab, false, 470);
            wait_for("switcher reopens while projected portal active", 3.0, || {
                viewer.node.task_switcher_state().is_ok_and(|s| s.open)
            })
            .await;
            assert_eq!(
                feed_key(&viewer.input, KeyCode::ESCAPE, true, 480),
                Disposition::Swallow
            );
            assert_eq!(
                feed_key(&viewer.input, KeyCode::ESCAPE, false, 490),
                Disposition::Swallow
            );
            feed_key(&viewer.input, alt, false, 500);
            feed_key(&viewer.input, ctrl, false, 510);
            wait_for("Escape cancels switcher and keeps projected portal active", 3.0, || {
                viewer.node.task_switcher_state().is_ok_and(|s| !s.open)
                    && viewer
                        .node
                        .screen_views()
                        .unwrap_or_default()
                        .iter()
                        .any(|v| v.session_id == opened.session_id && v.portal_active)
            })
            .await;

            // Switching back to Local exits projected portal cleanly.
            feed_key(&viewer.input, ctrl, true, 520);
            feed_key(&viewer.input, alt, true, 530);
            feed_key(&viewer.input, shift, true, 535);
            feed_key(&viewer.input, tab, true, 540);
            feed_key(&viewer.input, tab, false, 550);
            feed_key(&viewer.input, shift, false, 555);
            wait_for("switcher selects local to exit portal", 3.0, || {
                viewer
                    .node
                    .task_switcher_state()
                    .is_ok_and(|s| s.open && s.items.get(s.selected).is_some_and(|i| i.device == viewer_key))
            })
            .await;
            feed_key(&viewer.input, alt, false, 560);
            feed_key(&viewer.input, ctrl, false, 570);
            wait_for("portal exited cleanly back to local device", 3.0, || {
                viewer.node.focus().is_some_and(|f| f.device == viewer_key)
                    && viewer.input.mode() == Some(CaptureMode::Local)
                    && viewer
                        .node
                        .screen_views()
                        .unwrap_or_default()
                        .iter()
                        .all(|v| !v.portal_active)
            })
            .await;

            api(&viewer.node, move |n| n.close_screen_view(opened.session_id))
                .await
                .expect("close screen view");
            viewer.node.shutdown().await;
            host.node.shutdown().await;
        },
    );
}

#[test]
fn virtual_display_lifecycle_creates_lists_and_removes_simulated_displays() {
    crate::test_watchdog::run(
        module_path!(),
        "virtual_display_lifecycle_creates_lists_and_removes_simulated_displays",
        Some(10),
        async {
            let host = start("vd-host").await;

            let initial = host.node.virtual_displays().expect("query initial virtual displays");
            assert!(initial.support.supported);
            assert!(initial.displays.is_empty());

            let created = api(&host.node, move |n| {
                n.create_virtual_display(crate::api::CreateVirtualDisplayParams {
                    name: Some("Headless 4K".into()),
                    width: Some(1920),
                    height: Some(1080),
                    refresh_hz: Some(60),
                    hidpi: Some(true),
                })
            })
            .await
            .expect("create simulated virtual display");
            assert_eq!(created.displays.len(), 1);
            let vd_id = created.displays[0].id;
            assert_eq!(created.displays[0].name, "Headless 4K");

            let after_remove = api(&host.node, move |n| n.remove_virtual_display(vd_id))
                .await
                .expect("remove simulated virtual display");
            assert!(after_remove.displays.is_empty());

            host.node.shutdown().await;
        },
    );
}

#[cfg(target_os = "macos")]
#[test]
fn remote_window_enumeration_single_window_stream_and_task_switcher_window_activation() {
    crate::test_watchdog::run(
        module_path!(),
        "remote_window_enumeration_single_window_stream_and_task_switcher_window_activation",
        Some(12),
        async {
            let viewer = start("win-viewer").await;
            let host = start("win-host").await;
            common::pair(&viewer.node, &host.node).await;
            let host_key: DeviceKey = host.node.id().into();

            api(&viewer.node, move |n| n.refresh_remote_windows(host_key))
                .await
                .expect("request remote windows");
            wait_for("viewer receives remote windows list from host", 5.0, || {
                viewer
                    .node
                    .remote_windows(host_key)
                    .is_ok_and(|wins| wins.iter().any(|w| w.window_id == 101))
            })
            .await;

            // Task Switcher surfaces Window items alongside physical/projected cards.
            let opened_sw = api(&viewer.node, move |n| n.task_switcher_step(false))
                .await
                .expect("step switcher");
            let win_idx = opened_sw
                .items
                .iter()
                .position(|i| i.mode == TaskSwitcherMode::Window && i.window_id == Some(101))
                .expect("expected remote window 101 in task switcher");

            let committed = api(&viewer.node, move |n| n.task_switcher_commit(Some(win_idx)))
                .await
                .expect("commit window switcher item");
            assert!(!committed.open);

            wait_for(
                "host received VideoActivateWindow 101 and streams window frames",
                8.0,
                || {
                    crate::video::last_activated_window_for_test(&host.node) == 101
                        && viewer.node.screen_views().unwrap_or_default().iter().any(|v| {
                            v.peer == host_key
                                && v.window_id == Some(101)
                                && v.phase == ScreenViewPhase::Streaming
                                && v.frames_decoded >= 4
                        })
                },
            )
            .await;

            let sid = viewer
                .node
                .screen_views()
                .unwrap()
                .into_iter()
                .find(|v| v.window_id == Some(101))
                .expect("single-window session")
                .session_id;
            api(&viewer.node, move |n| n.close_screen_view(sid))
                .await
                .expect("close single-window view");

            viewer.node.shutdown().await;
            host.node.shutdown().await;
        },
    );
}
