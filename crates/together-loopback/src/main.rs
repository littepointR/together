// SPDX-License-Identifier: GPL-3.0-only

mod stats;

use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceKind {
    Synthetic,
    Screen,
}

impl SourceKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Synthetic => "synthetic",
            Self::Screen => "screen",
        }
    }
}

#[derive(Debug, Clone)]
struct CliArgs {
    source: SourceKind,
    display_id: Option<u32>,
    width: Option<u32>,
    height: Option<u32>,
    fps: u32,
    bitrate_mbps: Option<f64>,
    duration_secs: u64,
    no_window: bool,
    report: Option<PathBuf>,
    assert_thresholds: bool,
    max_p95_ms: f64,
    request_permission: bool,
}

impl Default for CliArgs {
    fn default() -> Self {
        Self {
            source: SourceKind::Synthetic,
            display_id: None,
            width: None,
            height: None,
            fps: 60,
            bitrate_mbps: None,
            duration_secs: 20,
            no_window: false,
            report: None,
            assert_thresholds: false,
            max_p95_ms: 16.0,
            request_permission: false,
        }
    }
}

fn print_help() {
    println!(
        "\
together-loopback — Together M1 本地采集-编解码-渲染回环压测工具

用法:
  together-loopback [选项]

选项:
  --source screen|synthetic   帧源类型（默认: synthetic）
  --display <id>              屏幕采集目标显示器 ID（默认主显示器）
  --width <W>                 输出/合成像素宽度（synthetic 默认 1920）
  --height <H>                输出/合成像素高度（synthetic 默认 1080）
  --fps <N>                   目标帧率（默认: 60）
  --bitrate-mbps <F>          目标码率（Mbps，默认按分辨率与帧率自动计算）
  --duration-secs <N>         压测时长（秒，默认: 20）
  --no-window                 无窗口模式（跳过原生显示层渲染）
  --report <path>             将 JSON 统计报告写入指定路径
  --assert                    校验性能门槛（不达标退出码 2）
  --max-p95-ms <F>            流水线 P95 延迟阈值 ms（默认: 16）
  --request-permission        显式向系统请求录屏权限并退出
  --help                      显示此帮助信息"
    );
}

fn parse_args() -> Result<Option<CliArgs>, String> {
    let mut cfg = CliArgs::default();
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                print_help();
                return Ok(None);
            }
            "--source" => {
                let v = args.next().ok_or("--source 缺少参数")?;
                cfg.source = match v.as_str() {
                    "synthetic" => SourceKind::Synthetic,
                    "screen" => SourceKind::Screen,
                    _ => return Err(format!("不支持的 --source 值: {v}（可选: synthetic|screen）")),
                };
            }
            "--display" => {
                let v = args.next().ok_or("--display 缺少参数")?;
                cfg.display_id = Some(v.parse().map_err(|e| format!("无效的 --display: {e}"))?);
            }
            "--width" => {
                let v = args.next().ok_or("--width 缺少参数")?;
                cfg.width = Some(v.parse().map_err(|e| format!("无效的 --width: {e}"))?);
            }
            "--height" => {
                let v = args.next().ok_or("--height 缺少参数")?;
                cfg.height = Some(v.parse().map_err(|e| format!("无效的 --height: {e}"))?);
            }
            "--fps" => {
                let v = args.next().ok_or("--fps 缺少参数")?;
                cfg.fps = v.parse().map_err(|e| format!("无效的 --fps: {e}"))?;
            }
            "--bitrate-mbps" => {
                let v = args.next().ok_or("--bitrate-mbps 缺少参数")?;
                cfg.bitrate_mbps = Some(v.parse().map_err(|e| format!("无效的 --bitrate-mbps: {e}"))?);
            }
            "--duration-secs" => {
                let v = args.next().ok_or("--duration-secs 缺少参数")?;
                cfg.duration_secs = v.parse().map_err(|e| format!("无效的 --duration-secs: {e}"))?;
            }
            "--no-window" => cfg.no_window = true,
            "--report" => {
                let v = args.next().ok_or("--report 缺少参数")?;
                cfg.report = Some(PathBuf::from(v));
            }
            "--assert" => cfg.assert_thresholds = true,
            "--max-p95-ms" => {
                let v = args.next().ok_or("--max-p95-ms 缺少参数")?;
                cfg.max_p95_ms = v.parse().map_err(|e| format!("无效的 --max-p95-ms: {e}"))?;
            }
            "--request-permission" => cfg.request_permission = true,
            other => return Err(format!("未知参数: {other}")),
        }
    }

    if cfg.fps == 0 {
        return Err("--fps 必须大于 0".into());
    }
    if cfg.duration_secs == 0 {
        return Err("--duration-secs 必须大于 0".into());
    }
    Ok(Some(cfg))
}

#[cfg(any(target_os = "macos", windows))]
mod runner {
    use std::collections::HashMap;
    #[cfg(target_os = "macos")]
    use std::process::Command;
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::mpsc::{TrySendError, sync_channel};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use together_capture::{CaptureConfig, ScreenCapture, list_displays, preflight_permission, request_permission};
    use together_codec::{EncoderConfig, H264Decoder, H264Encoder};
    use together_media::{EncodedFrame, PixelBuffer, PixelBufferPool, now_ns};
    use together_render::{VideoWindow, app};

    use crate::stats::{FrameTimes, LatencyBreakdown, LatencyStats, LoopbackReport};
    use crate::{CliArgs, SourceKind};

    struct QueuedFrame {
        buffer: PixelBuffer,
        display_ns: u64,
        pts_ns: i64,
    }

    fn sample_rss_mb() -> Option<f64> {
        #[cfg(target_os = "macos")]
        {
            let pid = std::process::id().to_string();
            let out = Command::new("ps").args(["-o", "rss=", "-p", &pid]).output().ok()?;
            if !out.status.success() {
                return None;
            }
            let kb: f64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
            Some(kb / 1024.0)
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    fn resolve_dimensions(args: &CliArgs) -> Result<(u32, u32), String> {
        match args.source {
            SourceKind::Synthetic => Ok((args.width.unwrap_or(1920), args.height.unwrap_or(1080))),
            SourceKind::Screen => {
                if let (Some(w), Some(h)) = (args.width, args.height) {
                    return Ok((w, h));
                }
                let displays = list_displays().map_err(|e| format!("枚举显示器失败: {e}"))?;
                let target = if let Some(id) = args.display_id {
                    displays.into_iter().find(|d| d.id == id)
                } else {
                    displays.into_iter().find(|d| d.is_main)
                }
                .ok_or_else(|| "未找到目标显示器".to_string())?;
                Ok((
                    args.width.unwrap_or(target.pixel_width),
                    args.height.unwrap_or(target.pixel_height),
                ))
            }
        }
    }

    fn compute_window_points(w_px: u32, h_px: u32) -> (u32, u32) {
        let target_w = ((w_px as f64) / 2.0).min(1280.0);
        let scale = (target_w / (w_px.max(1) as f64)).min(1.0);
        let w_pt = ((w_px as f64) * scale).round().max(320.0) as u32;
        let h_pt = ((h_px as f64) * scale).round().max(180.0) as u32;
        (w_pt, h_pt)
    }

    fn run_pipeline(
        args: CliArgs,
        width: u32,
        height: u32,
        window: Option<Arc<VideoWindow>>,
        stop_flag: Arc<AtomicBool>,
    ) -> Result<LoopbackReport, String> {
        let mut enc_cfg = EncoderConfig::new(width, height, args.fps);
        if let Some(mbps) = args.bitrate_mbps {
            if !mbps.is_finite() || mbps <= 0.0 {
                return Err("--bitrate-mbps 必须大于 0".into());
            }
            enc_cfg.bitrate_bps = (mbps * 1_000_000.0).round() as u32;
        }
        let target_bitrate_bps = enc_cfg.bitrate_bps;

        let start_ns = now_ns();
        let warmup_end_ns = start_ns + 1_000_000_000;

        let frames_map = Arc::new(Mutex::new(HashMap::<i64, FrameTimes>::new()));
        let source_frames = Arc::new(AtomicU64::new(0));
        let dropped_before_encode = Arc::new(AtomicU64::new(0));
        let last_pts = Arc::new(AtomicU64::new(0));

        let (src_tx, src_rx) = sync_channel::<QueuedFrame>(2);
        let (enc_tx, enc_rx) = sync_channel::<EncodedFrame>(8);

        let frames_enc_cb = Arc::clone(&frames_map);
        let encoder = H264Encoder::new(enc_cfg, move |res| match res {
            Ok(frame) => {
                if let Ok(mut map) = frames_enc_cb.lock()
                    && let Some(entry) = map.get_mut(&frame.pts_ns)
                {
                    entry.encoded_ns = Some(frame.encoded_ns);
                    entry.bytes = frame.data.len();
                    entry.keyframe = frame.keyframe;
                }
                let _ = enc_tx.send(frame);
            }
            Err(err) => {
                tracing::error!(%err, "VideoToolbox encode error");
            }
        })
        .map_err(|e| format!("初始化 VideoToolbox 编码器失败: {e}"))?;

        let hardware_encoder = encoder.is_hardware();
        let encoder = Arc::new(encoder);

        let frames_dec_cb = Arc::clone(&frames_map);
        let win_dec = window.clone();
        let mut decoder = H264Decoder::new(move |res| match res {
            Ok(decoded) => {
                let mut rendered_ns = None;
                if let Some(w) = win_dec.as_ref() {
                    w.enqueue(&decoded.buffer, decoded.pts_ns);
                    rendered_ns = Some(now_ns());
                }
                if let Ok(mut map) = frames_dec_cb.lock()
                    && let Some(entry) = map.get_mut(&decoded.pts_ns)
                {
                    entry.decoded_ns = Some(decoded.decoded_ns);
                    entry.rendered_ns = rendered_ns;
                }
            }
            Err(err) => {
                tracing::error!(%err, "VideoToolbox decode error");
            }
        })
        .map_err(|e| format!("初始化 VideoToolbox 解码器失败: {e}"))?;

        let dec_thread = thread::Builder::new()
            .name("together-dec".into())
            .spawn(move || {
                while let Ok(frame) = enc_rx.recv() {
                    if let Err(err) = decoder.decode(&frame.data, frame.pts_ns) {
                        tracing::error!(%err, pts_ns = frame.pts_ns, "decode failed");
                    }
                }
                drop(decoder);
            })
            .map_err(|e| format!("启动解码线程失败: {e}"))?;

        let enc_for_thread = Arc::clone(&encoder);
        let frames_for_enc = Arc::clone(&frames_map);
        let enc_thread = thread::Builder::new()
            .name("together-enc".into())
            .spawn(move || {
                while let Ok(q) = src_rx.recv() {
                    let submit_ns = now_ns();
                    if q.display_ns >= warmup_end_ns
                        && let Ok(mut map) = frames_for_enc.lock()
                        && let Some(entry) = map.get_mut(&q.pts_ns)
                    {
                        entry.submit_ns = Some(submit_ns);
                    }
                    if let Err(err) = enc_for_thread.encode(&q.buffer, q.pts_ns, false) {
                        tracing::error!(%err, "encode submission failed");
                    }
                }
                if let Err(err) = enc_for_thread.flush() {
                    tracing::error!(%err, "encoder flush failed");
                }
                drop(enc_for_thread);
            })
            .map_err(|e| format!("启动编码线程失败: {e}"))?;
        // 仅保留编码线程与 main/run_pipeline 中的强引用，待下面 `enc_thread.join()` 前释放本函数引用以关闭 `enc_rx`。
        drop(encoder);

        // 启动采集或合成源
        let mut synth_thread = None;
        let mut screen_capture = None;

        match args.source {
            SourceKind::Synthetic => {
                let pool = PixelBufferPool::new(width, height)
                    .ok_or_else(|| format!("创建 {width}x{height} NV12 PixelBufferPool 失败"))?;
                let stop_src = Arc::clone(&stop_flag);
                let map_src = Arc::clone(&frames_map);
                let cnt_src = Arc::clone(&source_frames);
                let drop_src = Arc::clone(&dropped_before_encode);
                let last_pts_src = Arc::clone(&last_pts);
                let fps = args.fps;

                let handle = thread::Builder::new()
                    .name("together-synth".into())
                    .spawn(move || {
                        let start_inst = Instant::now();
                        let interval_ns = 1_000_000_000u64 / u64::from(fps);
                        let mut idx: u64 = 0;

                        while !stop_src.load(Ordering::Acquire) {
                            let target_elapsed = Duration::from_nanos(idx.saturating_mul(interval_ns));
                            let elapsed = start_inst.elapsed();
                            if target_elapsed > elapsed {
                                let rem = target_elapsed - elapsed;
                                if rem > Duration::from_millis(2) {
                                    thread::sleep(rem - Duration::from_millis(1));
                                }
                                while start_inst.elapsed() < target_elapsed && !stop_src.load(Ordering::Acquire) {
                                    std::hint::spin_loop();
                                }
                            }
                            if stop_src.load(Ordering::Acquire) {
                                break;
                            }

                            let Some(pb) = pool.get() else {
                                break;
                            };
                            pb.fill_test_pattern(idx);
                            let display_ns = now_ns();
                            let prev = last_pts_src.load(Ordering::Relaxed);
                            let unique_ns = display_ns.max(prev.saturating_add(1));
                            last_pts_src.store(unique_ns, Ordering::Relaxed);
                            let pts_ns = unique_ns as i64;

                            let measured = display_ns >= warmup_end_ns;
                            if measured {
                                cnt_src.fetch_add(1, Ordering::Relaxed);
                                if let Ok(mut map) = map_src.lock() {
                                    map.insert(
                                        pts_ns,
                                        FrameTimes {
                                            display_ns,
                                            received_ns: display_ns,
                                            submit_ns: None,
                                            encoded_ns: None,
                                            decoded_ns: None,
                                            rendered_ns: None,
                                            bytes: 0,
                                            keyframe: false,
                                        },
                                    );
                                }
                            }

                            match src_tx.try_send(QueuedFrame {
                                buffer: pb,
                                display_ns,
                                pts_ns,
                            }) {
                                Ok(()) => {}
                                Err(TrySendError::Full(_)) => {
                                    if measured {
                                        drop_src.fetch_add(1, Ordering::Relaxed);
                                        if let Ok(mut map) = map_src.lock() {
                                            map.remove(&pts_ns);
                                        }
                                    }
                                }
                                Err(TrySendError::Disconnected(_)) => break,
                            }
                            idx = idx.saturating_add(1);
                        }
                    })
                    .map_err(|e| format!("启动合成源线程失败: {e}"))?;
                synth_thread = Some(handle);
            }
            SourceKind::Screen => {
                let map_src = Arc::clone(&frames_map);
                let cnt_src = Arc::clone(&source_frames);
                let drop_src = Arc::clone(&dropped_before_encode);
                let last_pts_src = Arc::clone(&last_pts);
                let cap_cfg = CaptureConfig {
                    display_id: args.display_id,
                    width: Some(width),
                    height: Some(height),
                    fps: args.fps,
                    ..Default::default()
                };
                let cap = ScreenCapture::start(cap_cfg, move |frame| {
                    let display_ns = if frame.display_time_ns > 0 {
                        frame.display_time_ns
                    } else {
                        frame.received_ns
                    };
                    let prev = last_pts_src.load(Ordering::Relaxed);
                    let unique_ns = frame.received_ns.max(prev.saturating_add(1));
                    last_pts_src.store(unique_ns, Ordering::Relaxed);
                    let pts_ns = unique_ns as i64;

                    let measured = frame.received_ns >= warmup_end_ns;
                    if measured {
                        cnt_src.fetch_add(1, Ordering::Relaxed);
                        if let Ok(mut map) = map_src.lock() {
                            map.insert(
                                pts_ns,
                                FrameTimes {
                                    display_ns,
                                    received_ns: frame.received_ns,
                                    submit_ns: None,
                                    encoded_ns: None,
                                    decoded_ns: None,
                                    rendered_ns: None,
                                    bytes: 0,
                                    keyframe: false,
                                },
                            );
                        }
                    }

                    match src_tx.try_send(QueuedFrame {
                        buffer: frame.buffer,
                        display_ns: frame.received_ns,
                        pts_ns,
                    }) {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => {
                            if measured {
                                drop_src.fetch_add(1, Ordering::Relaxed);
                                if let Ok(mut map) = map_src.lock() {
                                    map.remove(&pts_ns);
                                }
                            }
                        }
                        Err(TrySendError::Disconnected(_)) => {}
                    }
                })
                .map_err(|e| format!("启动 ScreenCapture 失败: {e}"))?;
                screen_capture = Some(cap);
            }
        }

        let start_inst = Instant::now();
        let deadline = start_inst + Duration::from_secs(args.duration_secs);
        let rss_sample_at = start_inst
            + if args.duration_secs >= 2 {
                Duration::from_secs(2)
            } else {
                Duration::from_secs(1)
            };
        let mut rss_start_mb: Option<f64> = None;

        while Instant::now() < deadline && !stop_flag.load(Ordering::Acquire) {
            if rss_start_mb.is_none() && Instant::now() >= rss_sample_at {
                rss_start_mb = sample_rss_mb();
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            thread::sleep(rem.min(Duration::from_millis(25)));
        }
        if rss_start_mb.is_none() {
            rss_start_mb = sample_rss_mb();
        }
        let rss_end_mb = sample_rss_mb();
        stop_flag.store(true, Ordering::Release);

        // 先停止数据源，销毁/关闭 `src_tx`，使编码线程自然完成并 flush
        if let Some(cap) = screen_capture.take() {
            cap.stop();
        }
        if let Some(handle) = synth_thread.take() {
            let _ = handle.join();
        }
        let stop_ns = now_ns();
        let _ = enc_thread.join();
        let _ = dec_thread.join();

        let map = frames_map.lock().map_err(|_| "stats lock poisoned".to_string())?;
        let mut capture_ns = Vec::new();
        let mut queue_ns = Vec::new();
        let mut encode_ns = Vec::new();
        let mut decode_ns = Vec::new();
        let mut pipeline_ns = Vec::new();
        let mut total_ns = Vec::new();
        let mut render_enqueue_ns = Vec::new();

        let mut encoded_frames = 0u64;
        let mut decoded_frames = 0u64;
        let mut rendered_frames = 0u64;
        let mut total_bytes = 0u64;
        let mut keyframe_count = 0u64;

        for f in map.values() {
            if let Some(sub) = f.submit_ns {
                queue_ns.push(sub.saturating_sub(f.received_ns));
                if args.source == SourceKind::Screen && f.received_ns >= f.display_ns {
                    capture_ns.push(f.received_ns.saturating_sub(f.display_ns));
                }
            }
            if let (Some(sub), Some(enc)) = (f.submit_ns, f.encoded_ns) {
                encoded_frames += 1;
                total_bytes += f.bytes as u64;
                if f.keyframe {
                    keyframe_count += 1;
                }
                encode_ns.push(enc.saturating_sub(sub));
            }
            if let (Some(enc), Some(dec)) = (f.encoded_ns, f.decoded_ns) {
                decoded_frames += 1;
                decode_ns.push(dec.saturating_sub(enc));
                pipeline_ns.push(dec.saturating_sub(f.received_ns));
                total_ns.push(dec.saturating_sub(f.display_ns));
            }
            if let (Some(dec), Some(ren)) = (f.decoded_ns, f.rendered_ns) {
                rendered_frames += 1;
                render_enqueue_ns.push(ren.saturating_sub(dec));
            }
        }

        let measured_secs = (stop_ns.saturating_sub(warmup_end_ns) as f64 / 1_000_000_000.0).max(0.001);
        let src_cnt = source_frames.load(Ordering::Relaxed);
        let drop_cnt = dropped_before_encode.load(Ordering::Relaxed);
        let drop_ratio = if src_cnt > 0 {
            (drop_cnt as f64) / (src_cnt as f64)
        } else {
            0.0
        };
        let effective_fps = (decoded_frames as f64) / measured_secs;
        let avg_bitrate_mbps = ((total_bytes as f64) * 8.0) / measured_secs / 1_000_000.0;
        let window_frames_enqueued = window.as_ref().map_or(0, |w| w.frames_enqueued());
        let rss_growth_mb = match (rss_start_mb, rss_end_mb) {
            (Some(s), Some(e)) => Some(e - s),
            _ => None,
        };

        Ok(LoopbackReport {
            source: args.source.as_str().to_string(),
            width,
            height,
            target_fps: args.fps,
            target_bitrate_bps,
            duration_secs: args.duration_secs,
            measured_secs,
            windowed: window.is_some(),
            source_frames: src_cnt,
            dropped_before_encode: drop_cnt,
            encoded_frames,
            decoded_frames,
            rendered_frames,
            window_frames_enqueued,
            drop_ratio,
            effective_fps,
            avg_bitrate_mbps,
            keyframe_count,
            hardware_encoder,
            rss_start_mb,
            rss_end_mb,
            rss_growth_mb,
            latency_ms: LatencyBreakdown {
                capture: LatencyStats::from_ns(&mut capture_ns),
                queue: LatencyStats::from_ns(&mut queue_ns),
                encode: LatencyStats::from_ns(&mut encode_ns),
                decode: LatencyStats::from_ns(&mut decode_ns),
                pipeline: LatencyStats::from_ns(&mut pipeline_ns),
                total: LatencyStats::from_ns(&mut total_ns),
                render_enqueue: LatencyStats::from_ns(&mut render_enqueue_ns),
            },
        })
    }

    fn print_summary(r: &LoopbackReport) {
        println!("================ Together M1 Loopback 报告 ================");
        println!(
            "源: {} | 分辨率: {}x{} | 目标帧率: {} fps | 目标码率: {:.2} Mbps | 窗口: {}",
            r.source,
            r.width,
            r.height,
            r.target_fps,
            (r.target_bitrate_bps as f64) / 1_000_000.0,
            if r.windowed { "开启" } else { "关闭" }
        );
        println!(
            "统计窗口: {:.2}s | 硬件编码: {} | 关键帧数: {}",
            r.measured_secs, r.hardware_encoder, r.keyframe_count
        );
        println!(
            "帧数统计: 源帧={} 丢弃={} ({:.2}%) 编码={} 解码={} 渲染={} (窗口入队总计={})",
            r.source_frames,
            r.dropped_before_encode,
            r.drop_ratio * 100.0,
            r.encoded_frames,
            r.decoded_frames,
            r.rendered_frames,
            r.window_frames_enqueued
        );
        println!(
            "吞吐性能: 有效帧率={:.2} fps | 平均码率={:.2} Mbps",
            r.effective_fps, r.avg_bitrate_mbps
        );
        if let (Some(s), Some(e), Some(g)) = (r.rss_start_mb, r.rss_end_mb, r.rss_growth_mb) {
            println!("内存占用: 起始(热身后)={s:.1} MB 结束={e:.1} MB 增长={g:+.1} MB");
        }
        println!("延迟分布 (ms): 阶段            N      p50      p95      p99      max");
        let rows: [(&str, &Option<LatencyStats>); 7] = [
            ("capture", &r.latency_ms.capture),
            ("queue", &r.latency_ms.queue),
            ("encode", &r.latency_ms.encode),
            ("decode", &r.latency_ms.decode),
            ("pipeline", &r.latency_ms.pipeline),
            ("total", &r.latency_ms.total),
            ("render_enqueue", &r.latency_ms.render_enqueue),
        ];
        for (name, opt) in rows {
            if let Some(s) = opt {
                println!(
                    "  {:14} {:>6} {:>8.3} {:>8.3} {:>8.3} {:>8.3}",
                    name, s.count, s.p50_ms, s.p95_ms, s.p99_ms, s.max_ms
                );
            }
        }
        println!("===========================================================");
    }

    pub fn run(args: CliArgs) -> ExitCode {
        if args.request_permission {
            let granted = request_permission();
            println!("录屏权限请求结果: {}", if granted { "已授权" } else { "未授权" });
            return if granted { ExitCode::SUCCESS } else { ExitCode::from(3) };
        }

        if args.source == SourceKind::Screen && !preflight_permission() {
            eprintln!(
                "错误：当前终端进程尚未获得 macOS「录屏与系统录音」权限。\n\
                 请前往「系统设置 -> 隐私与安全性 -> 录屏与系统录音」为当前终端应用授权后重试，\n\
                 或携带 --request-permission 重新运行以触发系统授权弹窗。"
            );
            return ExitCode::from(3);
        }

        let (width, height) = match resolve_dimensions(&args) {
            Ok(dims) => dims,
            Err(err) => {
                eprintln!("错误：{err}");
                return ExitCode::FAILURE;
            }
        };

        let stop_flag = Arc::new(AtomicBool::new(false));
        let report_res = if args.no_window {
            run_pipeline(args.clone(), width, height, None, Arc::clone(&stop_flag))
        } else {
            app::init();
            let (w_pt, h_pt) = compute_window_points(width, height);
            let close_stop = Arc::clone(&stop_flag);
            let window = match VideoWindow::new(
                &format!("Together Loopback ({width}x{height}@{})", args.fps),
                w_pt,
                h_pt,
                move || {
                    close_stop.store(true, Ordering::Release);
                    app::stop();
                },
            ) {
                Ok(w) => Arc::new(w),
                Err(err) => {
                    eprintln!("创建原生渲染窗口失败: {err}");
                    return ExitCode::FAILURE;
                }
            };

            let win_pipe = Arc::clone(&window);
            let stop_pipe = Arc::clone(&stop_flag);
            let args_pipe = args.clone();
            let handle = thread::Builder::new().name("together-loopback".into()).spawn(move || {
                let res = run_pipeline(args_pipe, width, height, Some(win_pipe), stop_pipe);
                app::stop();
                res
            });
            let handle = match handle {
                Ok(h) => h,
                Err(err) => {
                    eprintln!("启动管线线程失败: {err}");
                    return ExitCode::FAILURE;
                }
            };

            app::run();
            stop_flag.store(true, Ordering::Release);
            let res = match handle.join() {
                Ok(r) => r,
                Err(_) => Err("管线线程异常终止".into()),
            };
            drop(window);
            res
        };

        let report = match report_res {
            Ok(r) => r,
            Err(err) => {
                eprintln!("回环运行失败: {err}");
                return ExitCode::FAILURE;
            }
        };

        print_summary(&report);

        if let Some(path) = &args.report {
            match serde_json::to_string_pretty(&report) {
                Ok(json) => {
                    if let Err(err) = std::fs::write(path, json) {
                        eprintln!("写入报告 {} 失败: {err}", path.display());
                        return ExitCode::FAILURE;
                    }
                }
                Err(err) => {
                    eprintln!("序列化报告失败: {err}");
                    return ExitCode::FAILURE;
                }
            }
        }

        if args.assert_thresholds {
            let mut failures = Vec::new();
            let min_fps = 0.95 * f64::from(args.fps);
            if report.effective_fps < min_fps {
                failures.push(format!(
                    "有效帧率不达标: {:.2} fps < {:.2} fps (0.95 * {})",
                    report.effective_fps, min_fps, args.fps
                ));
            }
            if report.drop_ratio > 0.01 {
                failures.push(format!("丢帧率超限: {:.2}% > 1.00%", report.drop_ratio * 100.0));
            }
            match &report.latency_ms.pipeline {
                Some(p) if p.p95_ms > args.max_p95_ms => {
                    failures.push(format!(
                        "pipeline p95 超限: {:.3} ms > {:.3} ms",
                        p.p95_ms, args.max_p95_ms
                    ));
                }
                None => failures.push("缺少 pipeline 延迟样本".into()),
                _ => {}
            }
            if let Some(growth) = report.rss_growth_mb
                && growth > 30.0
            {
                failures.push(format!("RSS 内存增长超限: {growth:.1} MB > 30.0 MB"));
            }

            if !failures.is_empty() {
                for msg in &failures {
                    eprintln!("断言失败: {msg}");
                }
                return ExitCode::from(2);
            }
        }

        ExitCode::SUCCESS
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod unsupported {
    use std::process::ExitCode;

    use crate::CliArgs;

    pub fn run(_args: CliArgs) -> ExitCode {
        eprintln!("together-loopback 当前仅支持 macOS（M5 将扩展至 Windows）");
        ExitCode::FAILURE
    }
}

fn main() -> ExitCode {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();

    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => return ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("参数错误: {err}");
            return ExitCode::FAILURE;
        }
    };

    #[cfg(any(target_os = "macos", windows))]
    {
        runner::run(args)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        unsupported::run(args)
    }
}
